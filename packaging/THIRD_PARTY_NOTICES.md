# NexusMuxer (NexMux) v1.8.0 - Third-Party Open-Source Notices

NexusMuxer distributes unmodified external command-line tools inside the isolated `tools/`
directory (and Microsoft Visual C++ Redistributable x64 for Windows runtime support).
Each component remains subject to its own license listed below.

Full license texts and the Written Offer for Corresponding Source Code are bundled in
the `licenses/` directory (`GPL-3.0.txt`, `GPL-2.0.txt`, `LGPL-2.1.txt`, `Apache-2.0.txt`,
`MIT.txt`, `BSD-2-Clause.txt`, `SOURCE_OFFER.txt`).

## Bundled Open-Source Tools (Pinned Versions in v1.8.0)

1. **FFmpeg & FFprobe** (BtbN Win64 GPL Shared Build, `n9.1-7-gb19b76de55`)
   - License: GNU General Public License v3.0 (`licenses/GPL-3.0.txt`)
   - Project: https://ffmpeg.org/ | https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/tag/autobuild-2026-11-30-12-45

2. **MKVToolNix** (`mkvmerge`, `mkvextract`, `mkvpropedit`, version `104.0`)
   - License: GNU General Public License v2.0 (`licenses/GPL-2.0.txt`)
   - Project: https://mkvtoolnix.download/ | https://mkvtoolnix.download/sources/mkvtoolnix-104.0.tar.xz

3. **GPAC / MP4Box** (minimal standalone build from `v26.07.0`, `MP4Box_only|x64`, isolated in `tools/gpac/`)
   - License: GNU Lesser General Public License v2.1 (`licenses/LGPL-2.1.txt`)
   - Project: https://gpac.io/ | https://github.com/gpac/gpac/archive/refs/tags/v26.07.0.tar.gz

4. **dovi_tool** (`quietvoid`, version `2.3.4`)
   - License: MIT License (`licenses/MIT.txt`)
   - Project: https://github.com/quietvoid/dovi_tool/releases/tag/2.3.4

5. **hdr10plus_tool** (`quietvoid`, version `1.7.2`)
   - License: MIT License (`licenses/MIT.txt`)
   - Project: https://github.com/quietvoid/hdr10plus_tool/releases/tag/1.7.2

6. **tsMuxeR** (`justdan96/tsMuxer`, version `nightly-2024-06-06-02-00-53`)
   - License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
   - Project: https://github.com/justdan96/tsMuxer/releases/tag/nightly-2024-06-06-02-00-53

7. **MediaInfo CLI** (`MediaArea.net`, version `26.12`)
   - License: BSD 2-Clause License (`licenses/BSD-2-Clause.txt`)
   - Project: https://mediaarea.net/en/MediaInfo

8. **NVEncC64** (`rigaya/NVEnc`, version `9.44`, isolated in `tools/nvencc/`)
   - License: MIT License (`licenses/MIT.txt`)
   - Project: https://github.com/rigaya/NVEnc/releases/tag/9.44

9. **QSVEncC64** (`rigaya/QSVEnc`, version `8.40`, isolated in `tools/qsvencc/`)
   - License: MIT License (`licenses/MIT.txt`)
   - Project: https://github.com/rigaya/QSVEnc/releases/tag/8.40

10. **VCEEncC64** (`rigaya/VCEEnc`, version `9.25`, isolated in `tools/vceencc/`)
    - License: MIT License (`licenses/MIT.txt`)
    - Project: https://github.com/rigaya/VCEEnc/releases/tag/9.25

11. **SubtitleEdit CLI / SeConv** (version `v5.4.0`, isolated in `tools/subtitleedit/`)
    - License: GNU General Public License v3.0 (`licenses/GPL-3.0.txt`)
    - Project: https://github.com/SubtitleEdit/subtitleedit/releases/tag/v5.4.0

12. **Python Embeddable (Windows x64)** (version `3.12.10`, isolated in `tools/vs/`)
    - License: Python Software Foundation License v2 (`PSF-2.0`)
    - Project: https://www.python.org/downloads/release/python-31210/ | https://www.python.org/ftp/python/3.12.10/Python-3.12.10.tar.xz

13. **VapourSynth Portable** (version `R82`, isolated in `tools/vs/Lib/site-packages/`)
    - License: GNU Lesser General Public License v2.1 (`licenses/LGPL-2.1.txt`)
    - Project: https://www.vapoursynth.com/ | https://github.com/vapoursynth/vapoursynth/archive/refs/tags/R82.tar.gz

14. **felbaker** (`bbeny123/felbaker`, version `1.0.0`, isolated in `tools/vs/plugins/`)
    - License: GNU General Public License v3.0 (`licenses/GPL-3.0.txt`)
    - Project: https://github.com/bbeny123/felbaker/releases/tag/1.0.0

15. **FFMS2** (`FFMS/ffms2`, version `5.0`, isolated in `tools/vs/plugins/`)
    - License: GNU General Public License v3.0 (`licenses/GPL-3.0.txt`)
    - Project: https://github.com/FFMS/ffms2/releases/tag/5.0

16. **Tesseract OCR 5** (Official Windows x64 `5.5.6.20261219` + `tessdata_fast` core languages, isolated in `tools/tesseract/`)
    - License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
    - Project: https://github.com/tesseract-ocr/tesseract | https://github.com/tesseract-ocr/tesseract/releases/tag/5.5.6

17. **SubtitleEdit OCR Dictionaries** (version `v5.4.0`, isolated in `tools/subtitleedit/Dictionaries/`)
    - License: GNU General Public License v3.0 (`licenses/GPL-3.0.txt`)
    - Project: https://github.com/SubtitleEdit/subtitleedit/tree/v5.4.0/Dictionaries

18. **PaddleOCR PP-OCRv5 Mobile ONNX Models** (via `RapidAI/RapidOCR` v3.10.0, isolated in `tools/ocr/models/`)
    - License: Apache License 2.0 (`licenses/Apache-2.0.txt`)
    - Project: https://github.com/PaddlePaddle/PaddleOCR | https://github.com/RapidAI/RapidOCR

19. **ONNX Runtime DirectML & Python OCR Libraries** (`onnxruntime-directml` 1.24.4, `numpy` 2.6.0, `pillow` 13.0.0, isolated in `tools/ocr/pylibs/`)
    - Licenses: MIT License (ONNX Runtime), BSD-3-Clause (NumPy), HPND (Pillow)
    - Projects: https://github.com/microsoft/onnxruntime | https://numpy.org/ | https://python-pillow.org/

## Optional On-Demand Add-on (Downloaded Only Upon User Request)

20. **AI Vision-LLM OCR Add-on** (`ggml-org/llama.cpp` `b13791` Windows Vulkan + `ggml-org/GLM-OCR-GGUF` `GLM-OCR 0.9B Q8_0`)
    - Licenses: MIT License (`licenses/MIT.txt`) for both `llama.cpp` and `GLM-OCR`
    - Projects: https://github.com/ggml-org/llama.cpp | https://huggingface.co/ggml-org/GLM-OCR-GGUF

## Linked Open-Source Rust Libraries

21. **dolby_vision** (`quietvoid/dovi_tool` crate, version `3.4.0`)
    - License: MIT License (`licenses/MIT.txt`)
    - Project: https://crates.io/crates/dolby_vision

## Windows Runtime Redistributable

22. **Microsoft Visual C++ 2015-2022 Redistributable (x64)**
    - Distributed unmodified (`vc_redist.x64.exe`) and installed silently if missing on target Windows systems.
    - Subject to Microsoft Software License Terms for Microsoft Visual Studio.

## Written Offer for Corresponding Source Code (GPL / LGPL)

In accordance with GPLv2 Section 3(b), GPLv3 Section 6(b), and LGPLv2.1 Section 6(a),
the corresponding source code for all GPL/LGPL binaries distributed with NexusMuxer is
available from the upstream source links listed above and is covered by our formal
three-year written offer in `licenses/SOURCE_OFFER.txt`.
