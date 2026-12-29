#!/usr/bin/env python3
"""NexusMuxer unified local subtitle OCR runner.

Decodes Blu-ray PGS (.sup) and DVD VobSub (.idx/.sub) bitmap subtitles directly
in pure Python (NumPy + Pillow) and converts them to UTF-8 SubRip (.srt) using
one of three strictly local engines:
  - paddle      : PP-OCRv5 Mobile ONNX (DirectML GPU or CPU, zero OpenCV)
  - tesseract   : Bundled Tesseract 5 LSTM CLI (multi-threaded CPU)
  - vision_llm  : Optional local GLM-OCR 0.9B Q8_0 via managed llama-server.exe

Emits `PROGRESS: <pct>%` lines on stdout for NexusMuxer supervisor parsing and
commits the final SRT atomically via a `.part.srt` temporary file.
"""

from __future__ import annotations

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
import io
import json
import os
from pathlib import Path
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
from typing import Dict, List, Optional, Sequence, Tuple
import urllib.error
import urllib.request

# Ensure sibling `pylibs/` directory is importable under embedded Python.
_SCRIPT_DIR = Path(__file__).resolve().parent
_PYLIBS_DIR = _SCRIPT_DIR / "pylibs"
if _PYLIBS_DIR.is_dir() and str(_PYLIBS_DIR) not in sys.path:
    sys.path.insert(0, str(_PYLIBS_DIR))

import numpy as np  # noqa: E402
from PIL import Image  # noqa: E402

CREATE_NO_WINDOW = 0x08000000 if os.name == "nt" else 0
DEFAULT_VLM_PROMPT = (
    "Text Recognition: Transcribe only the exact {language} subtitle text shown "
    "in this image. Preserve line breaks. Wrap italicized text in <i>...</i>. "
    "Output only the subtitle text."
)

LANGUAGE_HUMAN_NAMES: Dict[str, str] = {
    "eng": "English",
    "ita": "Italian",
    "fra": "French",
    "fre": "French",
    "deu": "German",
    "ger": "German",
    "spa": "Spanish",
    "por": "Portuguese",
    "nld": "Dutch",
    "dut": "Dutch",
    "pol": "Polish",
    "rus": "Russian",
    "ukr": "Ukrainian",
    "bel": "Belarusian",
    "bul": "Bulgarian",
    "srp": "Serbian",
    "ces": "Czech",
    "cze": "Czech",
    "slk": "Slovak",
    "hun": "Hungarian",
    "ron": "Romanian",
    "tur": "Turkish",
    "swe": "Swedish",
    "nor": "Norwegian",
    "dan": "Danish",
    "fin": "Finnish",
    "ell": "Greek",
    "gre": "Greek",
    "jpn": "Japanese",
    "kor": "Korean",
    "chi_sim": "Simplified Chinese",
    "chi_tra": "Traditional Chinese",
    "zho": "Chinese",
    "ara": "Arabic",
    "heb": "Hebrew",
    "hin": "Hindi",
    "tha": "Thai",
    "vie": "Vietnamese",
}

CYRILLIC_LANGS = {"rus", "ukr", "bel", "bul", "srp", "mkd", "kaz"}
CJK_LANGS = {"chi_sim", "chi_tra", "zho", "chi", "jpn", "kor"}


@dataclass
class SubtitleCue:
    start_ms: int
    end_ms: int
    rgba: np.ndarray  # H x W x 4 uint8
    canvas_w: int
    canvas_h: int
    x: int
    y: int
    forced: bool = False


def log_info(msg: str) -> None:
    print(f"[nexmux-ocr] {msg}", file=sys.stderr, flush=True)


def emit_progress(done: int, total: int, last_pct: float) -> float:
    if total <= 0:
        return last_pct
    pct = min(99.9, (done / total) * 100.0)
    if done == total or pct - last_pct >= 0.5:
        print(f"PROGRESS: {pct:.1f}%", flush=True)
        return pct
    return last_pct


def format_srt_timestamp(ms: int) -> str:
    ms = max(0, int(ms))
    hours, rem = divmod(ms, 3_600_000)
    minutes, rem = divmod(rem, 60_000)
    seconds, millis = divmod(rem, 1_000)
    return f"{hours:02d}:{minutes:02d}:{seconds:02d},{millis:03d}"


def detect_assa_alignment(cue: SubtitleCue) -> Optional[str]:
    h, w = cue.rgba.shape[:2]
    cw = max(1, cue.canvas_w)
    ch = max(1, cue.canvas_h)
    cx = cue.x + (w / 2.0)
    cy = cue.y + (h / 2.0)

    # Horizontal bucket: 1=left, 2=center, 3=right
    rx = cx / cw
    if rx < 0.34:
        col = 1
    elif rx > 0.66:
        col = 3
    else:
        col = 2

    # Vertical bucket: bottom (0), middle (3), top (6)
    ry = cy / ch
    if ry < 0.35:
        row = 6
    elif ry < 0.65:
        row = 3
    else:
        row = 0

    num = row + col
    if num == 2:
        # Bottom center is default; omit redundant tag.
        return None
    return f"{{\\an{num}}}"


# ---------------------------------------------------------------------------
# Color conversion & Blu-ray PGS (.sup) decoder
# ---------------------------------------------------------------------------

def ycbcr_palette_to_rgba(entries: Dict[int, Tuple[int, int, int, int]], hd: bool = True) -> np.ndarray:
    lut = np.zeros((256, 4), dtype=np.uint8)
    for idx, (y, cr, cb, a) in entries.items():
        if not (0 <= idx < 256):
            continue
        if a == 0:
            lut[idx] = (0, 0, 0, 0)
            continue
        yf = float(y)
        cbf = float(cb) - 128.0
        crf = float(cr) - 128.0
        if hd:
            # BT.709 limited-range studio swing
            ys = (yf - 16.0) * 1.16438356
            r = ys + 1.79274107 * crf
            g = ys - 0.21324861 * cbf - 0.53290933 * crf
            b = ys + 2.11240179 * cbf
        else:
            # BT.601 limited-range studio swing
            ys = (yf - 16.0) * 1.16438356
            r = ys + 1.59602678 * crf
            g = ys - 0.39176229 * cbf - 0.81296765 * crf
            b = ys + 2.01723214 * cbf
        lut[idx, 0] = int(np.clip(round(r), 0, 255))
        lut[idx, 1] = int(np.clip(round(g), 0, 255))
        lut[idx, 2] = int(np.clip(round(b), 0, 255))
        lut[idx, 3] = int(np.clip(a, 0, 255))
    return lut


def decode_pgs_rle(rle: bytes, width: int, height: int) -> np.ndarray:
    total = width * height
    out = np.zeros(total, dtype=np.uint8)
    pos = 0
    row_start = 0
    row = 0
    n = len(rle)
    i = 0

    while i < n and row < height:
        b = rle[i]
        i += 1
        if b != 0:
            if pos < total:
                out[pos] = b
                pos += 1
            continue
        if i >= n:
            break
        flag = rle[i]
        i += 1
        if flag == 0:
            row += 1
            row_start = row * width
            pos = row_start
            continue
        mode = flag & 0xC0
        if mode == 0x00:
            length = flag & 0x3F
            color = 0
        elif mode == 0x40:
            if i >= n:
                break
            length = ((flag & 0x3F) << 8) | rle[i]
            i += 1
            color = 0
        elif mode == 0x80:
            if i >= n:
                break
            length = flag & 0x3F
            color = rle[i]
            i += 1
        else:
            if i + 1 >= n:
                break
            length = ((flag & 0x3F) << 8) | rle[i]
            color = rle[i + 1]
            i += 2
        if length > 0 and pos < total:
            end = min(pos + length, total)
            if color != 0:
                out[pos:end] = color
            pos = end

    return out.reshape((height, width))


def _crop_non_empty_rgba(
    rgba: np.ndarray, origin_x: int, origin_y: int
) -> Optional[Tuple[np.ndarray, int, int]]:
    alpha = rgba[:, :, 3]
    ys, xs = np.nonzero(alpha > 16)
    if ys.size == 0:
        return None
    y0, y1 = int(ys.min()), int(ys.max()) + 1
    x0, x1 = int(xs.min()), int(xs.max()) + 1
    # Require a minimal visible area to skip blank/noise frames.
    if (x1 - x0) < 3 or (y1 - y0) < 3:
        return None
    return rgba[y0:y1, x0:x1].copy(), origin_x + x0, origin_y + y0


def decode_pgs_sup(path: Path) -> List[SubtitleCue]:
    data = path.read_bytes()
    n = len(data)
    offset = 0

    palettes: Dict[int, Dict[int, Tuple[int, int, int, int]]] = {}
    objects: Dict[int, Tuple[int, int, np.ndarray]] = {}
    obj_buffers: Dict[int, Tuple[int, int, int, bytearray]] = {}

    # Current display set state
    ds_pts_ms = 0
    ds_width = 1920
    ds_height = 1080
    ds_palette_id = 0
    ds_has_pcs = False
    ds_objects: List[Tuple[int, int, int, bool, Optional[Tuple[int, int, int, int]]]] = []

    cues: List[SubtitleCue] = []
    open_cue: Optional[SubtitleCue] = None

    def flush_display_set() -> None:
        nonlocal open_cue, ds_has_pcs, ds_objects
        if not ds_has_pcs:
            return
        ds_has_pcs = False

        if not ds_objects:
            if open_cue is not None:
                open_cue.end_ms = max(open_cue.start_ms + 100, ds_pts_ms)
                cues.append(open_cue)
                open_cue = None
            return

        pal_entries = palettes.get(ds_palette_id)
        if not pal_entries:
            return
        hd = ds_width >= 1280 or ds_height >= 720
        lut = ycbcr_palette_to_rgba(pal_entries, hd=hd)

        rendered_parts: List[Tuple[int, int, np.ndarray, bool]] = []
        min_x, min_y = ds_width, ds_height
        max_x, max_y = 0, 0
        any_forced = False

        for oid, ox, oy, forced, crop in ds_objects:
            obj = objects.get(oid)
            if obj is None:
                continue
            ow, oh, idxs = obj
            sub_rgba = lut[idxs]
            if crop is not None:
                cx, cy, cw, ch = crop
                cx0 = max(0, min(ow, cx))
                cy0 = max(0, min(oh, cy))
                cx1 = max(cx0, min(ow, cx + cw))
                cy1 = max(cy0, min(oh, cy + ch))
                sub_rgba = sub_rgba[cy0:cy1, cx0:cx1]
            if sub_rgba.size == 0:
                continue
            cropped = _crop_non_empty_rgba(sub_rgba, ox, oy)
            if cropped is None:
                continue
            part_rgba, px, py = cropped
            ph, pw = part_rgba.shape[:2]
            rendered_parts.append((px, py, part_rgba, forced))
            min_x = min(min_x, px)
            min_y = min(min_y, py)
            max_x = max(max_x, px + pw)
            max_y = max(max_y, py + ph)
            if forced:
                any_forced = True

        ds_objects = []

        if not rendered_parts:
            if open_cue is not None:
                open_cue.end_ms = max(open_cue.start_ms + 100, ds_pts_ms)
                cues.append(open_cue)
                open_cue = None
            return

        # Close previous cue when a new visual subtitle appears.
        if open_cue is not None:
            open_cue.end_ms = max(open_cue.start_ms + 100, ds_pts_ms)
            cues.append(open_cue)
            open_cue = None

        comp_w = max(1, max_x - min_x)
        comp_h = max(1, max_y - min_y)
        canvas = np.zeros((comp_h, comp_w, 4), dtype=np.uint8)
        for px, py, part_rgba, _ in rendered_parts:
            ph, pw = part_rgba.shape[:2]
            dx = px - min_x
            dy = py - min_y
            dst = canvas[dy:dy + ph, dx:dx + pw]
            src_a = part_rgba[:, :, 3:4].astype(np.float32) / 255.0
            dst_a = dst[:, :, 3:4].astype(np.float32) / 255.0
            out_a = src_a + dst_a * (1.0 - src_a)
            safe_a = np.where(out_a > 1e-5, out_a, 1.0)
            out_rgb = (
                part_rgba[:, :, :3].astype(np.float32) * src_a
                + dst[:, :, :3].astype(np.float32) * dst_a * (1.0 - src_a)
            ) / safe_a
            dst[:, :, :3] = np.clip(np.round(out_rgb), 0, 255).astype(np.uint8)
            dst[:, :, 3:4] = np.clip(np.round(out_a * 255.0), 0, 255).astype(np.uint8)

        open_cue = SubtitleCue(
            start_ms=ds_pts_ms,
            end_ms=ds_pts_ms + 4000,
            rgba=canvas,
            canvas_w=ds_width,
            canvas_h=ds_height,
            x=min_x,
            y=min_y,
            forced=any_forced,
        )

    while offset + 13 <= n:
        if data[offset:offset + 2] != b"PG":
            nxt = data.find(b"PG", offset + 1)
            if nxt == -1:
                break
            offset = nxt
            continue

        pts_90k = struct.unpack_from(">I", data, offset + 2)[0]
        seg_type = data[offset + 10]
        seg_size = struct.unpack_from(">H", data, offset + 11)[0]
        payload_start = offset + 13
        payload_end = payload_start + seg_size
        if payload_end > n:
            break
        payload = data[payload_start:payload_end]
        offset = payload_end

        pts_ms = int(pts_90k / 90.0)

        if seg_type == 0x16 and seg_size >= 11:
            # Presentation Composition Segment (PCS)
            ds_pts_ms = pts_ms
            ds_width, ds_height = struct.unpack_from(">HH", payload, 0)
            comp_state = payload[7]
            ds_palette_id = payload[9]
            num_objs = payload[10]
            # Epoch start (0x80) or acquisition point resets prior display-set objects cleanly.
            if comp_state == 0x80:
                palettes.clear()
                objects.clear()
                obj_buffers.clear()
            ds_objects = []
            pos = 11
            for _ in range(num_objs):
                if pos + 8 > seg_size:
                    break
                oid = struct.unpack_from(">H", payload, pos)[0]
                flags = payload[pos + 3]
                ox, oy = struct.unpack_from(">HH", payload, pos + 4)
                pos += 8
                forced = bool(flags & 0x40)
                cropped = bool(flags & 0x80)
                crop_rect: Optional[Tuple[int, int, int, int]] = None
                if cropped and pos + 8 <= seg_size:
                    crop_rect = struct.unpack_from(">HHHH", payload, pos)
                    pos += 8
                ds_objects.append((oid, ox, oy, forced, crop_rect))
            ds_has_pcs = True

        elif seg_type == 0x14 and seg_size >= 2:
            # Palette Definition Segment (PDS)
            pid = payload[0]
            pal = palettes.setdefault(pid, {})
            pos = 2
            while pos + 5 <= seg_size:
                entry_id, y, cr, cb, alpha = payload[pos:pos + 5]
                pal[entry_id] = (y, cr, cb, alpha)
                pos += 5

        elif seg_type == 0x15 and seg_size >= 4:
            # Object Definition Segment (ODS)
            oid = struct.unpack_from(">H", payload, 0)[0]
            seq_flag = payload[3]
            is_first = bool(seq_flag & 0x80)
            is_last = bool(seq_flag & 0x40)
            if is_first:
                if seg_size < 11:
                    continue
                obj_data_len = (payload[4] << 16) | (payload[5] << 8) | payload[6]
                ow, oh = struct.unpack_from(">HH", payload, 7)
                rle_part = bytearray(payload[11:])
                if ow > 0 and oh > 0 and ow <= 4096 and oh <= 4096:
                    obj_buffers[oid] = (ow, oh, obj_data_len, rle_part)
            else:
                buf = obj_buffers.get(oid)
                if buf is not None:
                    buf[3].extend(payload[4:])
            if is_last:
                buf = obj_buffers.pop(oid, None)
                if buf is not None:
                    ow, oh, _, rle_part = buf
                    objects[oid] = (ow, oh, decode_pgs_rle(bytes(rle_part), ow, oh))

        elif seg_type == 0x80:
            # END of display set
            flush_display_set()

    if open_cue is not None:
        open_cue.end_ms = max(open_cue.start_ms + 1000, open_cue.start_ms + 4000)
        cues.append(open_cue)

    return cues


# ---------------------------------------------------------------------------
# DVD VobSub (.idx + .sub) decoder
# ---------------------------------------------------------------------------

def _parse_idx_timestamp_ms(ts: str) -> int:
    m = re.match(r"(\d+):(\d+):(\d+):(\d+)", ts.strip())
    if not m:
        return 0
    hh, mm, ss, ms = map(int, m.groups())
    return ((hh * 60 + mm) * 60 + ss) * 1000 + ms


def _extract_spu_from_sub(sub_data: bytes, start_pos: int, end_pos: int) -> bytes:
    """Reassembles an MPEG-2 PS private_stream_1 (0xBD) SPU packet."""
    pos = start_pos
    end_pos = min(end_pos, len(sub_data))
    spu = bytearray()
    target_len: Optional[int] = None

    while pos + 6 <= end_pos:
        if sub_data[pos:pos + 3] != b"\x00\x00\x01":
            nxt = sub_data.find(b"\x00\x00\x01", pos + 1, end_pos)
            if nxt == -1:
                break
            pos = nxt
            continue
        stream_id = sub_data[pos + 3]
        if stream_id == 0xBA:
            # Pack header
            if pos + 14 > end_pos:
                break
            stuffing = sub_data[pos + 13] & 0x07
            pos += 14 + stuffing
            continue
        pes_len = struct.unpack_from(">H", sub_data, pos + 4)[0]
        pes_end = pos + 6 + pes_len
        if pes_end > end_pos or pes_len == 0:
            break
        if stream_id == 0xBD and pos + 9 <= pes_end:
            hdr_len = sub_data[pos + 8]
            payload_start = pos + 9 + hdr_len + 1  # skip substream id (0x20..0x3F)
            if payload_start < pes_end:
                chunk = sub_data[payload_start:pes_end]
                spu.extend(chunk)
                if target_len is None and len(spu) >= 2:
                    target_len = struct.unpack_from(">H", spu, 0)[0]
                if target_len is not None and len(spu) >= target_len:
                    return bytes(spu[:target_len])
        pos = pes_end
    return bytes(spu)


def _decode_vobsub_spu(
    spu: bytes, palette: List[Tuple[int, int, int]], canvas_w: int, canvas_h: int
) -> Optional[Tuple[np.ndarray, int, int, int]]:
    if len(spu) < 4:
        return None
    spu_size, dcsq_offset = struct.unpack_from(">HH", spu, 0)
    if dcsq_offset >= len(spu) or dcsq_offset < 4:
        return None

    colors = [0, 1, 2, 3]
    alphas = [0, 15, 15, 15]
    x1, x2, y1, y2 = 0, 0, 0, 0
    px_top, px_bot = 4, 4
    duration_ms = 0

    pos = dcsq_offset
    visited = set()
    while pos + 4 <= len(spu) and pos not in visited:
        visited.add(pos)
        stm, next_pos = struct.unpack_from(">HH", spu, pos)
        cpos = pos + 4
        while cpos < len(spu):
            cmd = spu[cpos]
            cpos += 1
            if cmd == 0xFF:
                break
            elif cmd in (0x00, 0x01):
                continue
            elif cmd == 0x02:
                # STP_DSP
                if stm > 0:
                    duration_ms = int((stm * 1024.0) / 90.0)
            elif cmd == 0x03 and cpos + 2 <= len(spu):
                b0, b1 = spu[cpos], spu[cpos + 1]
                cpos += 2
                colors = [b1 & 0x0F, b1 >> 4, b0 & 0x0F, b0 >> 4]
            elif cmd == 0x04 and cpos + 2 <= len(spu):
                b0, b1 = spu[cpos], spu[cpos + 1]
                cpos += 2
                alphas = [
                    (b1 & 0x0F) * 17,
                    (b1 >> 4) * 17,
                    (b0 & 0x0F) * 17,
                    (b0 >> 4) * 17,
                ]
            elif cmd == 0x05 and cpos + 6 <= len(spu):
                d = spu[cpos:cpos + 6]
                cpos += 6
                x1 = (d[0] << 4) | (d[1] >> 4)
                x2 = ((d[1] & 0x0F) << 8) | d[2]
                y1 = (d[3] << 4) | (d[4] >> 4)
                y2 = ((d[4] & 0x0F) << 8) | d[5]
            elif cmd == 0x06 and cpos + 4 <= len(spu):
                px_top, px_bot = struct.unpack_from(">HH", spu, cpos)
                cpos += 4
            else:
                break
        if next_pos == pos:
            break
        pos = next_pos

    width = x2 - x1 + 1
    height = y2 - y1 + 1
    if width <= 2 or height <= 2 or width > 2048 or height > 2048:
        return None

    img_idx = np.zeros((height, width), dtype=np.uint8)

    def decode_field(byte_offset: int, start_row: int) -> None:
        bit_pos = byte_offset * 8
        max_bit = min(dcsq_offset, len(spu)) * 8

        def read_nibble() -> int:
            nonlocal bit_pos
            if bit_pos + 4 > max_bit:
                return 0
            byte = spu[bit_pos >> 3]
            val = (byte >> 4) if (bit_pos & 4) == 0 else (byte & 0x0F)
            bit_pos += 4
            return val

        row = start_row
        while row < height and bit_pos < max_bit:
            col = 0
            while col < width and bit_pos < max_bit:
                v = read_nibble()
                if v < 0x04:
                    v = (v << 4) | read_nibble()
                    if v < 0x10:
                        v = (v << 4) | read_nibble()
                        if v < 0x40:
                            v = (v << 4) | read_nibble()
                count = v >> 2
                color = v & 0x03
                if count == 0:
                    count = width - col
                end_col = min(width, col + count)
                img_idx[row, col:end_col] = color
                col = end_col
            if bit_pos & 4:
                bit_pos += 4
            row += 2

    decode_field(px_top, 0)
    decode_field(px_bot, 1)

    lut = np.zeros((4, 4), dtype=np.uint8)
    for i in range(4):
        c_idx = colors[i] % max(1, len(palette))
        r, g, b = palette[c_idx]
        lut[i] = (r, g, b, alphas[i])
    rgba = lut[img_idx]
    cropped = _crop_non_empty_rgba(rgba, x1, y1)
    if cropped is None:
        return None
    part_rgba, px, py = cropped
    return part_rgba, px, py, duration_ms


def decode_vobsub_idx(idx_path: Path) -> List[SubtitleCue]:
    sub_path = idx_path.with_suffix(".sub")
    if not sub_path.is_file():
        raise FileNotFoundError(f"VobSub .sub file missing beside {idx_path}")

    canvas_w, canvas_h = 720, 576
    palette: List[Tuple[int, int, int]] = [(255, 255, 255)] * 16
    entries: List[Tuple[int, int]] = []

    for raw_line in idx_path.read_text(encoding="utf-8", errors="ignore").splitlines():
        line = raw_line.strip()
        if line.lower().startswith("size:"):
            m = re.search(r"(\d+)\s*x\s*(\d+)", line)
            if m:
                canvas_w, canvas_h = int(m.group(1)), int(m.group(2))
        elif line.lower().startswith("palette:"):
            hexes = re.findall(r"[0-9a-fA-F]{6}", line)
            if hexes:
                palette = [
                    (int(h[0:2], 16), int(h[2:4], 16), int(h[4:6], 16))
                    for h in hexes
                ]
        elif line.lower().startswith("timestamp:"):
            m = re.search(r"timestamp:\s*([0-9:]+).*filepos:\s*([0-9a-fA-F]+)", line, re.I)
            if m:
                ts_ms = _parse_idx_timestamp_ms(m.group(1))
                filepos = int(m.group(2), 16)
                entries.append((ts_ms, filepos))

    sub_data = sub_path.read_bytes()
    cues: List[SubtitleCue] = []
    for idx, (ts_ms, fpos) in enumerate(entries):
        next_pos = entries[idx + 1][1] if idx + 1 < len(entries) else len(sub_data)
        next_ts = entries[idx + 1][0] if idx + 1 < len(entries) else ts_ms + 4000
        spu = _extract_spu_from_sub(sub_data, fpos, next_pos)
        if not spu:
            continue
        decoded = _decode_vobsub_spu(spu, palette, canvas_w, canvas_h)
        if decoded is None:
            continue
        part_rgba, px, py, spu_dur_ms = decoded
        if spu_dur_ms > 0:
            end_ms = ts_ms + spu_dur_ms
        else:
            end_ms = max(ts_ms + 500, min(ts_ms + 6000, next_ts - 20))
        cues.append(
            SubtitleCue(
                start_ms=ts_ms,
                end_ms=end_ms,
                rgba=part_rgba,
                canvas_w=canvas_w,
                canvas_h=canvas_h,
                x=px,
                y=py,
            )
        )
    return cues


# ---------------------------------------------------------------------------
# Image preprocessing & italic detection
# ---------------------------------------------------------------------------

def preprocess_cue_image(rgba: np.ndarray, isolate_colors: bool, pad: int = 24) -> Tuple[Image.Image, Optional[np.ndarray]]:
    """Returns (PIL RGB image ready for OCR, optional boolean glyph mask)."""
    alpha = rgba[:, :, 3]
    rgb = rgba[:, :, :3].astype(np.float32)
    luma = 0.2126 * rgb[:, :, 0] + 0.7152 * rgb[:, :, 1] + 0.0722 * rgb[:, :, 2]

    if isolate_colors:
        opaque = alpha >= 80
        if np.any(opaque):
            high = float(np.percentile(luma[opaque], 95))
            # Keep bright glyph interiors while dropping dark outlines/shadows.
            thresh = max(90.0, high * 0.58)
            glyph = (alpha >= 80) & (luma >= thresh)
            # Fallback if subtitle text is dark-on-light or unusually dim.
            if int(glyph.sum()) < max(12, int(opaque.sum() * 0.08)):
                glyph = alpha >= 120
        else:
            glyph = alpha >= 64

        h, w = glyph.shape
        out = np.full((h + pad * 2, w + pad * 2, 3), 255, dtype=np.uint8)
        canvas_slice = out[pad:pad + h, pad:pad + w]
        canvas_slice[glyph] = (0, 0, 0)
        return Image.fromarray(out, mode="RGB"), glyph

    # Non-isolated mode: composite onto clean black background then invert
    # if overall text is bright, keeping anti-aliased edges intact.
    h, w = alpha.shape
    a = (alpha.astype(np.float32) / 255.0)[:, :, None]
    bg = np.zeros((h + pad * 2, w + pad * 2, 3), dtype=np.uint8)
    comp = np.clip(np.round(rgb * a), 0, 255).astype(np.uint8)
    bg[pad:pad + h, pad:pad + w] = comp
    return Image.fromarray(bg, mode="RGB"), (alpha >= 120)


def is_likely_italic(glyph_mask: Optional[np.ndarray]) -> bool:
    """Estimates horizontal shear slant on isolated glyph pixels."""
    if glyph_mask is None:
        return False
    ys, xs = np.nonzero(glyph_mask)
    if ys.size < 80:
        return False
    h, w = glyph_mask.shape
    if h < 14 or w < 24:
        return False

    # Measure vertical edge sharpness variance when shearing right by +k*y.
    # Italic subtitles slope forward (top leans right), so shearing bottom-right
    # (negative top shift) sharpens vertical column projections.
    def col_energy(slope: float) -> float:
        shifted_x = np.round(xs.astype(np.float32) + slope * (ys.astype(np.float32) - h * 0.5)).astype(np.int32)
        shifted_x = shifted_x - shifted_x.min()
        bins = np.bincount(shifted_x)
        return float(np.sum(bins.astype(np.float64) ** 2))

    # Focus on a single line band if multiple lines exist.
    row_counts = glyph_mask.sum(axis=1)
    active = row_counts > 0
    if not np.any(active):
        return False
    e0 = col_energy(0.0)
    e_pos = max(col_energy(0.18), col_energy(0.24), col_energy(0.30))
    e_neg = max(col_energy(-0.18), col_energy(-0.24))
    # Require a clear preference for italic shear over upright and opposite slant.
    return e_pos > e0 * 1.12 and e_pos > e_neg * 1.18


def maybe_wrap_italic(text: str, glyph_mask: Optional[np.ndarray], check_italic: bool) -> str:
    text = text.strip()
    if not text or not check_italic or "<i>" in text.lower():
        return text
    if is_likely_italic(glyph_mask):
        lines = [f"<i>{ln}</i>" if ln.strip() else ln for ln in text.splitlines()]
        return "\n".join(lines)
    return text


# ---------------------------------------------------------------------------
# Engine 1: PaddleOCR (PP-OCRv5 Mobile ONNX via onnxruntime-directml)
# ---------------------------------------------------------------------------

def _select_paddle_rec_model(models_dir: Path, lang: str) -> Tuple[Path, Optional[Path]]:
    l = (lang or "eng").lower().strip()
    if l in ("eng", "en"):
        candidates = ["en_PP-OCRv5_rec_mobile.onnx", "latin_PP-OCRv5_rec_mobile.onnx"]
    elif l in CYRILLIC_LANGS:
        candidates = ["eslav_PP-OCRv5_rec_mobile.onnx", "cyrillic_PP-OCRv5_rec_mobile.onnx", "latin_PP-OCRv5_rec_mobile.onnx"]
    elif l in CJK_LANGS:
        candidates = ["ch_PP-OCRv5_rec_mobile.onnx", "latin_PP-OCRv5_rec_mobile.onnx"]
    else:
        candidates = ["latin_PP-OCRv5_rec_mobile.onnx", "en_PP-OCRv5_rec_mobile.onnx"]

    for name in candidates:
        p = models_dir / name
        if p.is_file():
            dict_candidates = [
                models_dir / f"{p.stem}_dict.txt",
                models_dir / f"{name.replace('.onnx', '')}.txt",
            ]
            dict_path = next((d for d in dict_candidates if d.is_file()), None)
            return p, dict_path
    raise FileNotFoundError(f"No compatible PP-OCRv5 recognition ONNX model found in {models_dir}")


def _load_rec_charset(session, dict_path: Optional[Path]) -> List[str]:
    meta = session.get_modelmeta().custom_metadata_map or {}
    if "character" in meta and meta["character"]:
        chars = meta["character"].splitlines()
    elif dict_path is not None and dict_path.is_file():
        chars = dict_path.read_text(encoding="utf-8", errors="ignore").splitlines()
    else:
        raise RuntimeError(
            "PP-OCRv5 recognition model has no embedded 'character' metadata and no companion *_dict.txt file."
        )
    # Index 0 is CTC blank token; append trailing space if missing.
    if chars and chars[-1] != " ":
        chars.append(" ")
    return ["<blank>"] + chars


def _connected_components_boxes(mask: np.ndarray, min_area: int = 16) -> List[Tuple[int, int, int, int]]:
    """Fast pure-NumPy/iterative flood-fill bounding box extraction."""
    h, w = mask.shape
    visited = np.zeros((h, w), dtype=np.bool_)
    ys, xs = np.nonzero(mask)
    boxes: List[Tuple[int, int, int, int]] = []
    for sy, sx in zip(ys.tolist(), xs.tolist()):
        if visited[sy, sx]:
            continue
        stack = [(sy, sx)]
        visited[sy, sx] = True
        min_x = max_x = sx
        min_y = max_y = sy
        area = 0
        while stack:
            cy, cx = stack.pop()
            area += 1
            if cx < min_x:
                min_x = cx
            elif cx > max_x:
                max_x = cx
            if cy < min_y:
                min_y = cy
            elif cy > max_y:
                max_y = cy
            for ny, nx in ((cy - 1, cx), (cy + 1, cx), (cy, cx - 1), (cy, cx + 1)):
                if 0 <= ny < h and 0 <= nx < w and mask[ny, nx] and not visited[ny, nx]:
                    visited[ny, nx] = True
                    stack.append((ny, nx))
        if area >= min_area and (max_x - min_x) >= 3 and (max_y - min_y) >= 3:
            boxes.append((min_x, min_y, max_x + 1, max_y + 1))
    return boxes


def _merge_row_boxes(boxes: List[Tuple[int, int, int, int]]) -> List[Tuple[int, int, int, int]]:
    """Groups adjacent text detections on the same subtitle row and sorts top->bottom."""
    if not boxes:
        return []
    boxes_sorted = sorted(boxes, key=lambda b: ((b[1] + b[3]) * 0.5, b[0]))
    rows: List[List[Tuple[int, int, int, int]]] = []
    for box in boxes_sorted:
        cy = (box[1] + box[3]) * 0.5
        bh = max(1, box[3] - box[1])
        placed = False
        for row in rows:
            ry = sum((b[1] + b[3]) * 0.5 for b in row) / len(row)
            rh = sum(max(1, b[3] - b[1]) for b in row) / len(row)
            if abs(cy - ry) < max(bh, rh) * 0.55:
                row.append(box)
                placed = True
                break
        if not placed:
            rows.append([box])

    ordered: List[Tuple[int, int, int, int]] = []
    for row in rows:
        row.sort(key=lambda b: b[0])
        ordered.extend(row)
    return ordered


def _unclip_box(
    box: Tuple[int, int, int, int], img_w: int, img_h: int, ratio: float = 1.6
) -> Tuple[int, int, int, int]:
    x0, y0, x1, y1 = box
    bw = max(1.0, float(x1 - x0))
    bh = max(1.0, float(y1 - y0))
    area = bw * bh
    perim = 2.0 * (bw + bh)
    dist = (area * ratio) / perim
    nx0 = max(0, int(np.floor(x0 - dist)))
    ny0 = max(0, int(np.floor(y0 - dist * 0.85)))
    nx1 = min(img_w, int(np.ceil(x1 + dist)))
    ny1 = min(img_h, int(np.ceil(y1 + dist * 0.85)))
    return nx0, ny0, nx1, ny1


def run_paddle_ocr(
    cues: List[SubtitleCue],
    models_dir: Path,
    lang: str,
    provider_mode: str,
    det_thresh: float,
    min_conf: float,
    isolate_colors: bool,
    auto_assa: bool,
) -> List[str]:
    import onnxruntime as ort

    available = ort.get_available_providers()
    if provider_mode == "cpu":
        providers = ["CPUExecutionProvider"]
    elif provider_mode == "directml":
        if "DmlExecutionProvider" in available:
            providers = ["DmlExecutionProvider", "CPUExecutionProvider"]
        else:
            log_info("DirectML ExecutionProvider unavailable; falling back to CPUExecutionProvider.")
            providers = ["CPUExecutionProvider"]
    else:
        providers = [p for p in ("DmlExecutionProvider", "CPUExecutionProvider") if p in available]
        if not providers:
            providers = ["CPUExecutionProvider"]

    det_path = models_dir / "ch_PP-OCRv5_det_mobile.onnx"
    if not det_path.is_file():
        raise FileNotFoundError(f"PP-OCRv5 detection model not found: {det_path}")
    rec_path, dict_path = _select_paddle_rec_model(models_dir, lang)

    log_info(f"PaddleOCR ONNX providers={providers} det={det_path.name} rec={rec_path.name}")
    sess_opts = ort.SessionOptions()
    sess_opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    # DirectML prefers sequential execution mode for stability across GPUs.
    if "DmlExecutionProvider" in providers:
        sess_opts.enable_mem_pattern = False
        sess_opts.execution_mode = ort.ExecutionMode.ORT_SEQUENTIAL

    det_sess = ort.InferenceSession(str(det_path), sess_options=sess_opts, providers=providers)
    rec_sess = ort.InferenceSession(str(rec_path), sess_options=sess_opts, providers=providers)
    det_input_name = det_sess.get_inputs()[0].name
    rec_input_name = rec_sess.get_inputs()[0].name
    charset = _load_rec_charset(rec_sess, dict_path)

    mean = np.array([0.485, 0.456, 0.406], dtype=np.float32).reshape(1, 1, 3)
    std = np.array([0.229, 0.224, 0.225], dtype=np.float32).reshape(1, 1, 3)

    def detect_lines(pil_img: Image.Image) -> List[Tuple[int, int, int, int]]:
        iw, ih = pil_img.size
        # Keep subtitle images high-resolution while clamping to multiples of 32.
        scale = min(1.0, 1280.0 / max(iw, ih))
        rw = max(32, int(round((iw * scale) / 32.0)) * 32)
        rh = max(32, int(round((ih * scale) / 32.0)) * 32)
        resized = pil_img.resize((rw, rh), Image.Resampling.BILINEAR)
        arr = np.asarray(resized, dtype=np.float32) / 255.0
        inp = ((arr - mean) / std).transpose(2, 0, 1)[None, ...]
        prob = det_sess.run(None, {det_input_name: inp})[0][0, 0]
        # Downsample slightly for blazing-fast pure-NumPy flood fill when huge.
        mask = prob >= det_thresh
        raw_boxes = _connected_components_boxes(mask, min_area=18)
        sx = iw / float(rw)
        sy = ih / float(rh)
        mapped = [
            _unclip_box(
                (int(b[0] * sx), int(b[1] * sy), int(b[2] * sx), int(b[3] * sy)),
                iw,
                ih,
                ratio=1.55,
            )
            for b in raw_boxes
        ]
        # Drop boxes fully swallowed inside larger boxes and order by reading line.
        if not mapped:
            return [(0, 0, iw, ih)]
        return _merge_row_boxes(mapped)

    def recognize_crop(crop_img: Image.Image) -> Tuple[str, float]:
        cw, ch = crop_img.size
        if cw < 4 or ch < 4:
            return "", 0.0
        target_h = 48
        target_w = max(32, min(1600, int(round(cw * (target_h / float(ch))))))
        resized = crop_img.resize((target_w, target_h), Image.Resampling.BICUBIC)
        arr = (np.asarray(resized, dtype=np.float32) / 255.0 - 0.5) / 0.5
        inp = arr.transpose(2, 0, 1)[None, ...]
        probs = rec_sess.run(None, {rec_input_name: inp})[0][0]  # T x C
        ids = probs.argmax(axis=1)
        scores = probs.max(axis=1)
        chars: List[str] = []
        conf_vals: List[float] = []
        prev = -1
        num_chars = len(charset)
        for idx, sc in zip(ids.tolist(), scores.tolist()):
            if idx != 0 and idx != prev and idx < num_chars:
                chars.append(charset[idx])
                conf_vals.append(float(sc))
            prev = idx
        if not conf_vals:
            return "", 0.0
        return "".join(chars).strip(), sum(conf_vals) / len(conf_vals)

    results: List[str] = []
    total = len(cues)
    last_pct = -1.0

    for i, cue in enumerate(cues, start=1):
        img, mask = preprocess_cue_image(cue.rgba, isolate_colors=isolate_colors, pad=20)
        boxes = detect_lines(img)
        # Group boxes back into visual lines by vertical overlap.
        lines_out: List[List[str]] = []
        row_centers: List[float] = []
        row_heights: List[float] = []
        for x0, y0, x1, y1 in boxes:
            text, conf = recognize_crop(img.crop((x0, y0, x1, y1)))
            if not text or conf < min_conf:
                continue
            cy = (y0 + y1) * 0.5
            bh = max(1.0, float(y1 - y0))
            if lines_out and abs(cy - row_centers[-1]) < max(bh, row_heights[-1]) * 0.55:
                lines_out[-1].append(text)
            else:
                lines_out.append([text])
                row_centers.append(cy)
                row_heights.append(bh)

        merged = "\n".join(" ".join(parts).strip() for parts in lines_out if parts).strip()
        merged = maybe_wrap_italic(merged, mask, check_italic=True)
        if auto_assa and merged:
            tag = detect_assa_alignment(cue)
            if tag:
                merged = f"{tag}{merged}"
        results.append(merged)
        last_pct = emit_progress(i, total, last_pct)

    return results


# ---------------------------------------------------------------------------
# Engine 2: Bundled Tesseract 5 LSTM CLI
# ---------------------------------------------------------------------------

def _resolve_tesseract_lang(tessdata_dir: Path, lang: str) -> str:
    l = (lang or "eng").strip().lower()
    if (tessdata_dir / f"{l}.traineddata").is_file():
        return l
    alias = {
        "fre": "fra",
        "ger": "deu",
        "dut": "nld",
        "cze": "ces",
        "gre": "ell",
        "chi": "chi_sim",
        "zho": "chi_sim",
    }.get(l)
    if alias and (tessdata_dir / f"{alias}.traineddata").is_file():
        return alias
    if (tessdata_dir / "eng.traineddata").is_file():
        log_info(f"Tesseract traineddata '{l}.traineddata' missing in {tessdata_dir}; falling back to 'eng'.")
        return "eng"
    raise FileNotFoundError(f"No usable .traineddata found in {tessdata_dir}")


def run_tesseract_ocr(
    cues: List[SubtitleCue],
    tesseract_bin: Path,
    tessdata_dir: Path,
    lang: str,
    psm: Optional[int],
    isolate_colors: bool,
    auto_assa: bool,
) -> List[str]:
    eff_lang = _resolve_tesseract_lang(tessdata_dir, lang)
    eff_psm = str(psm if psm is not None else 6)
    workers = max(1, min(os.cpu_count() or 4, 8))
    log_info(f"Tesseract 5 workers={workers} lang={eff_lang} psm={eff_psm} tessdata={tessdata_dir}")

    results = [""] * len(cues)
    total = len(cues)
    done = 0
    last_pct = -1.0

    with tempfile.TemporaryDirectory(prefix="nexmux_tess_") as tmp:
        tmp_dir = Path(tmp)

        def ocr_one(idx: int, cue: SubtitleCue) -> Tuple[int, str]:
            img, mask = preprocess_cue_image(cue.rgba, isolate_colors=isolate_colors, pad=24)
            png_path = tmp_dir / f"cue_{idx:06d}.png"
            img.save(png_path, format="PNG")
            cmd = [
                str(tesseract_bin),
                str(png_path),
                "stdout",
                "--tessdata-dir",
                str(tessdata_dir),
                "-l",
                eff_lang,
                "--psm",
                eff_psm,
                "--oem",
                "1",
            ]
            proc = subprocess.run(
                cmd,
                capture_output=True,
                creationflags=CREATE_NO_WINDOW,
                timeout=30,
            )
            try:
                png_path.unlink(missing_ok=True)
            except OSError:
                pass
            if proc.returncode != 0:
                return idx, ""
            txt = proc.stdout.decode("utf-8", errors="ignore").replace("\x0c", "").strip()
            txt = "\n".join(ln.strip() for ln in txt.splitlines() if ln.strip())
            txt = maybe_wrap_italic(txt, mask, check_italic=True)
            if auto_assa and txt:
                tag = detect_assa_alignment(cue)
                if tag:
                    txt = f"{tag}{txt}"
            return idx, txt

        with ThreadPoolExecutor(max_workers=workers) as pool:
            futs = [pool.submit(ocr_one, i, cue) for i, cue in enumerate(cues)]
            for fut in as_completed(futs):
                idx, txt = fut.result()
                results[idx] = txt
                done += 1
                last_pct = emit_progress(done, total, last_pct)

    return results


# ---------------------------------------------------------------------------
# Engine 3: Local Vision-LLM (GLM-OCR 0.9B Q8_0 via managed llama-server.exe)
# ---------------------------------------------------------------------------

def _pick_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def _wait_llama_health(port: int, proc: subprocess.Popen, timeout_sec: float = 90.0) -> bool:
    url = f"http://127.0.0.1:{port}/health"
    deadline = time.monotonic() + timeout_sec
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return False
        try:
            with urllib.request.urlopen(url, timeout=2.0) as resp:
                if resp.status == 200:
                    return True
        except Exception:
            time.sleep(0.35)
    return False


def _clean_vlm_output(raw: str) -> str:
    txt = raw.strip()
    if txt.startswith("```") and txt.endswith("```"):
        lines = txt.splitlines()
        if len(lines) >= 2:
            txt = "\n".join(lines[1:-1]).strip()
    return "\n".join(ln.strip() for ln in txt.splitlines() if ln.strip())


def _spawn_llama_server(
    server_exe: Path,
    model_path: Path,
    mmproj_path: Path,
    port: int,
    ngl: int,
) -> subprocess.Popen:
    cmd = [
        str(server_exe),
        "-m",
        str(model_path),
        "--mmproj",
        str(mmproj_path),
        "--host",
        "127.0.0.1",
        "--port",
        str(port),
        "--ctx-size",
        "2048",
        "--no-webui",
        "-ngl",
        str(ngl),
    ]
    return subprocess.Popen(
        cmd,
        cwd=str(server_exe.parent),
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=CREATE_NO_WINDOW,
    )


def run_vision_llm_ocr(
    cues: List[SubtitleCue],
    vlm_dir: Path,
    lang: str,
    accel: str,
    temperature: float,
    custom_prompt: Optional[str],
    isolate_colors: bool,
    auto_assa: bool,
) -> List[str]:
    server_exe = vlm_dir / "bin" / "llama-server.exe"
    model_path = vlm_dir / "GLM-OCR-Q8_0.gguf"
    mmproj_path = vlm_dir / "mmproj-GLM-OCR-Q8_0.gguf"
    for req in (server_exe, model_path, mmproj_path):
        if not req.is_file():
            raise FileNotFoundError(f"Vision-LLM add-on file missing: {req}")

    human_lang = LANGUAGE_HUMAN_NAMES.get((lang or "eng").lower().strip(), lang or "English")
    prompt_tpl = custom_prompt.strip() if custom_prompt and custom_prompt.strip() else DEFAULT_VLM_PROMPT
    prompt_text = prompt_tpl.replace("{language}", human_lang)

    port = _pick_loopback_port()
    attempts: List[int] = [0] if accel == "cpu" else [99, 0] if accel == "auto" else [99]
    proc: Optional[subprocess.Popen] = None

    for ngl in attempts:
        log_info(f"Starting local llama-server (port={port}, ngl={ngl})...")
        proc = _spawn_llama_server(server_exe, model_path, mmproj_path, port, ngl)
        if _wait_llama_health(port, proc, timeout_sec=90.0):
            break
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except Exception:
            try:
                proc.kill()
            except Exception:
                pass
        proc = None

    if proc is None:
        raise RuntimeError("Failed to start local llama-server for Vision-LLM OCR.")

    endpoint = f"http://127.0.0.1:{port}/v1/chat/completions"
    results: List[str] = []
    total = len(cues)
    last_pct = -1.0

    try:
        for i, cue in enumerate(cues, start=1):
            img, _ = preprocess_cue_image(cue.rgba, isolate_colors=isolate_colors, pad=24)
            buf = io.BytesIO()
            img.save(buf, format="PNG")
            b64 = base64.b64encode(buf.getvalue()).decode("ascii")
            payload = {
                "model": "GLM-OCR",
                "temperature": max(0.0, min(0.5, float(temperature))),
                "max_tokens": 256,
                "messages": [
                    {
                        "role": "user",
                        "content": [
                            {"type": "text", "text": prompt_text},
                            {
                                "type": "image_url",
                                "image_url": {"url": f"data:image/png;base64,{b64}"},
                            },
                        ],
                    }
                ],
            }
            req = urllib.request.Request(
                endpoint,
                data=json.dumps(payload).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            txt = ""
            try:
                with urllib.request.urlopen(req, timeout=120.0) as resp:
                    body = json.loads(resp.read().decode("utf-8"))
                    txt = _clean_vlm_output(body["choices"][0]["message"]["content"])
            except Exception as exc:
                log_info(f"Cue #{i} Vision-LLM request error: {exc}")
                txt = ""

            if auto_assa and txt:
                tag = detect_assa_alignment(cue)
                if tag:
                    txt = f"{tag}{txt}"
            results.append(txt)
            last_pct = emit_progress(i, total, last_pct)
    finally:
        try:
            proc.terminate()
            proc.wait(timeout=5)
        except Exception:
            try:
                proc.kill()
            except Exception:
                pass

    return results


# ---------------------------------------------------------------------------
# SRT writer & CLI entry point
# ---------------------------------------------------------------------------

def write_srt_atomic(output_path: Path, cues: Sequence[SubtitleCue], texts: Sequence[str]) -> None:
    output_path.parent.mkdir(parents=True, exist_ok=True)
    part_path = output_path.with_name(f"{output_path.stem}.part{output_path.suffix}")
    lines: List[str] = []
    idx = 1
    for cue, text in zip(cues, texts):
        cleaned = (text or "").strip()
        if not cleaned:
            continue
        lines.append(str(idx))
        lines.append(f"{format_srt_timestamp(cue.start_ms)} --> {format_srt_timestamp(cue.end_ms)}")
        lines.append(cleaned)
        lines.append("")
        idx += 1
    content = "\r\n".join(lines)
    if content and not content.endswith("\r\n"):
        content += "\r\n"
    part_path.write_text(content, encoding="utf-8", newline="")
    os.replace(part_path, output_path)


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="NexusMuxer unified local subtitle OCR runner")
    p.add_argument("--input", required=True, type=Path, help="Input .sup (PGS) or .idx (VobSub)")
    p.add_argument("--output", required=True, type=Path, help="Output UTF-8 .srt path")
    p.add_argument("--engine", required=True, choices=["paddle", "tesseract", "vision_llm"])
    p.add_argument("--lang", default="eng", help="ISO 639-2 language code (e.g. ita, eng)")
    iso = p.add_mutually_exclusive_group()
    iso.add_argument("--isolate-colors", dest="isolate_colors", action="store_true", default=True)
    iso.add_argument("--no-isolate-colors", dest="isolate_colors", action="store_false")
    p.add_argument("--auto-assa-alignment", action="store_true", default=False)

    # PaddleOCR options
    p.add_argument("--paddle-models-dir", type=Path, default=None)
    p.add_argument("--paddle-provider", choices=["auto", "directml", "cpu"], default="auto")
    p.add_argument("--det-thresh", type=float, default=0.30)
    p.add_argument("--min-conf", type=float, default=0.70)

    # Tesseract 5 options
    p.add_argument("--tesseract-bin", type=Path, default=None)
    p.add_argument("--tessdata-dir", type=Path, default=None)
    p.add_argument("--psm", type=int, default=None)

    # Vision-LLM options
    p.add_argument("--vlm-dir", type=Path, default=None)
    p.add_argument("--vlm-accel", choices=["auto", "vulkan", "cpu"], default="auto")
    p.add_argument("--vlm-temp", type=float, default=0.0)
    p.add_argument("--vlm-prompt", type=str, default=None)
    return p.parse_args(argv)


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    in_path: Path = args.input
    out_path: Path = args.output

    if not in_path.is_file():
        log_info(f"Input subtitle file not found: {in_path}")
        return 2

    ext = in_path.suffix.lower()
    if ext == ".sup":
        cues = decode_pgs_sup(in_path)
    elif ext == ".idx":
        cues = decode_vobsub_idx(in_path)
    else:
        log_info(f"Unsupported subtitle bitmap extension: {ext} (expected .sup or .idx)")
        return 2

    log_info(f"Decoded {len(cues)} subtitle cues from {in_path.name} (engine={args.engine}, lang={args.lang})")
    if not cues:
        write_srt_atomic(out_path, [], [])
        print("PROGRESS: 100.0%", flush=True)
        return 0

    if args.engine == "paddle":
        models_dir = args.paddle_models_dir or (_SCRIPT_DIR / "models")
        texts = run_paddle_ocr(
            cues=cues,
            models_dir=models_dir,
            lang=args.lang,
            provider_mode=args.paddle_provider,
            det_thresh=max(0.10, min(0.60, args.det_thresh)),
            min_conf=max(0.50, min(0.95, args.min_conf)),
            isolate_colors=args.isolate_colors,
            auto_assa=args.auto_assa_alignment,
        )
    elif args.engine == "tesseract":
        if not args.tesseract_bin or not args.tessdata_dir:
            log_info("--tesseract-bin and --tessdata-dir are required for engine=tesseract")
            return 2
        texts = run_tesseract_ocr(
            cues=cues,
            tesseract_bin=args.tesseract_bin,
            tessdata_dir=args.tessdata_dir,
            lang=args.lang,
            psm=args.psm,
            isolate_colors=args.isolate_colors,
            auto_assa=args.auto_assa_alignment,
        )
    else:
        if not args.vlm_dir:
            log_info("--vlm-dir is required for engine=vision_llm")
            return 2
        texts = run_vision_llm_ocr(
            cues=cues,
            vlm_dir=args.vlm_dir,
            lang=args.lang,
            accel=args.vlm_accel,
            temperature=args.vlm_temp,
            custom_prompt=args.vlm_prompt,
            isolate_colors=args.isolate_colors,
            auto_assa=args.auto_assa_alignment,
        )

    write_srt_atomic(out_path, cues, texts)
    print("PROGRESS: 100.0%", flush=True)
    log_info(f"Wrote SRT: {out_path} ({sum(1 for t in texts if t.strip())} non-empty cues)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
