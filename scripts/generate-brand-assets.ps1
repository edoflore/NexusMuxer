<#
.SYNOPSIS
    Generates all NexusMuxer brand icons (super-square / squircle), multi-resolution
    Windows .ico, Tauri icon bundle, GUI logo/favicon, and black-and-silver Inno Setup
    installer graphics from assets\source-logo.jpg using .NET System.Drawing (no Python needed).
#>
[CmdletBinding()]
param(
    [string]$SourceImage = "",
    [string]$AppVersion = "1.0",
    [switch]$WizardBackOnly,
    [switch]$WizardSmallOnly
)

$ErrorActionPreference = "Stop"

$RootDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    Split-Path -Parent $PSScriptRoot
} else {
    (Get-Location).Path
}

if ([string]::IsNullOrWhiteSpace($SourceImage)) {
    $SourceImage = Join-Path $RootDir "assets\source-logo.jpg"
}
if (-not (Test-Path $SourceImage)) {
    throw "Source logo image not found: $SourceImage"
}

$AssetsDir = Join-Path $RootDir "assets"
$PngDir = Join-Path $AssetsDir "png"
$TauriIconsAssetsDir = Join-Path $AssetsDir "tauri-icons"
$TauriIconsGuiDir = Join-Path $RootDir "gui\src-tauri\icons"
$GuiAssetsDir = Join-Path $RootDir "gui\src\assets"
$GuiPublicDir = Join-Path $RootDir "gui\public"

foreach ($d in @($PngDir, $TauriIconsAssetsDir, $TauriIconsGuiDir, $GuiAssetsDir, $GuiPublicDir)) {
    if (-not (Test-Path $d)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
}

$CSharpSource = @'
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.IO;
using System.Runtime.InteropServices;

public static class NexusBrandRenderer
{
    private const double SquircleExponent = 4.8;

    private static byte ClampByte(double v)
    {
        if (v < 0.0) return 0;
        if (v > 255.0) return 255;
        return (byte)Math.Round(v);
    }

    private static double Clamp01(double v)
    {
        if (v < 0.0) return 0.0;
        if (v > 1.0) return 1.0;
        return v;
    }

    // Crops the non-black metallic origami mark and lifts near-black JPEG noise to clean alpha.
    public static Bitmap ExtractMetallicLogo(string sourcePath)
    {
        using (var raw = new Bitmap(sourcePath))
        {
            var src = new Bitmap(raw.Width, raw.Height, PixelFormat.Format32bppArgb);
            using (var g = Graphics.FromImage(src))
            {
                g.DrawImage(raw, 0, 0, raw.Width, raw.Height);
            }

            var rect = new Rectangle(0, 0, src.Width, src.Height);
            var data = src.LockBits(rect, ImageLockMode.ReadWrite, PixelFormat.Format32bppArgb);
            int bytes = Math.Abs(data.Stride) * src.Height;
            byte[] buf = new byte[bytes];
            Marshal.Copy(data.Scan0, buf, 0, bytes);

            int minX = src.Width, minY = src.Height, maxX = -1, maxY = -1;
            int stride = data.Stride;

            for (int y = 0; y < src.Height; y++)
            {
                int row = y * stride;
                for (int x = 0; x < src.Width; x++)
                {
                    int idx = row + x * 4;
                    byte b = buf[idx];
                    byte gC = buf[idx + 1];
                    byte r = buf[idx + 2];
                    int maxC = Math.Max(r, Math.Max(gC, b));

                    if (maxC > 18)
                    {
                        if (x < minX) minX = x;
                        if (x > maxX) maxX = x;
                        if (y < minY) minY = y;
                        if (y > maxY) maxY = y;
                    }

                    // Smooth luminance alpha ramp so pure black background disappears cleanly.
                    double a;
                    if (maxC <= 6)
                    {
                        a = 0.0;
                    }
                    else if (maxC < 26)
                    {
                        a = (maxC - 6) / 20.0;
                    }
                    else
                    {
                        a = 1.0;
                    }

                    if (a > 0.0 && a < 1.0)
                    {
                        // Compensate brightness slightly for clean premultiply-free blending.
                        double inv = 1.0 / Math.Max(a, 0.2);
                        buf[idx] = ClampByte(b * Math.Min(inv, 1.3));
                        buf[idx + 1] = ClampByte(gC * Math.Min(inv, 1.3));
                        buf[idx + 2] = ClampByte(r * Math.Min(inv, 1.3));
                    }
                    buf[idx + 3] = ClampByte(a * 255.0);
                }
            }

            Marshal.Copy(buf, 0, data.Scan0, bytes);
            src.UnlockBits(data);

            if (maxX <= minX || maxY <= minY)
            {
                return src;
            }

            int pad = (int)Math.Round(Math.Max(maxX - minX, maxY - minY) * 0.015);
            int cx0 = Math.Max(0, minX - pad);
            int cy0 = Math.Max(0, minY - pad);
            int cx1 = Math.Min(src.Width - 1, maxX + pad);
            int cy1 = Math.Min(src.Height - 1, maxY + pad);
            int cw = cx1 - cx0 + 1;
            int ch = cy1 - cy0 + 1;

            var cropped = new Bitmap(cw, ch, PixelFormat.Format32bppArgb);
            using (var g = Graphics.FromImage(cropped))
            {
                g.CompositingMode = CompositingMode.SourceCopy;
                g.DrawImage(src, new Rectangle(0, 0, cw, ch), new Rectangle(cx0, cy0, cw, ch), GraphicsUnit.Pixel);
            }
            src.Dispose();
            return cropped;
        }
    }

    // Builds a high-contrast monochrome silver silhouette version strictly for 16x16 visibility.
    private static Bitmap BuildMonoOverlay(Bitmap metallicLogo)
    {
        var mono = new Bitmap(metallicLogo.Width, metallicLogo.Height, PixelFormat.Format32bppArgb);
        var rect = new Rectangle(0, 0, metallicLogo.Width, metallicLogo.Height);
        var srcData = metallicLogo.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        var dstData = mono.LockBits(rect, ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);

        int bytes = Math.Abs(srcData.Stride) * metallicLogo.Height;
        byte[] sBuf = new byte[bytes];
        byte[] dBuf = new byte[bytes];
        Marshal.Copy(srcData.Scan0, sBuf, 0, bytes);

        int w = metallicLogo.Width;
        int h = metallicLogo.Height;
        int stride = srcData.Stride;

        for (int y = 0; y < h; y++)
        {
            int row = y * stride;
            for (int x = 0; x < w; x++)
            {
                int idx = row + x * 4;
                byte a = sBuf[idx + 3];
                if (a < 28) continue;

                // Bright uniform silver-white silhouette for tiny 16px views.
                double lum = (0.299 * sBuf[idx + 2] + 0.587 * sBuf[idx + 1] + 0.114 * sBuf[idx]) / 255.0;
                double boost = Clamp01(0.76 + 0.24 * lum);
                dBuf[idx] = ClampByte(244.0 * boost);
                dBuf[idx + 1] = ClampByte(241.0 * boost);
                dBuf[idx + 2] = ClampByte(238.0 * boost);
                dBuf[idx + 3] = ClampByte(Math.Min(255.0, a * 1.45));
            }
        }

        Marshal.Copy(dBuf, 0, dstData.Scan0, bytes);
        metallicLogo.UnlockBits(srcData);
        mono.UnlockBits(dstData);
        return mono;
    }

    private static double SuperDist(double nx, double ny)
    {
        return Math.Pow(Math.Pow(Math.Abs(nx), SquircleExponent) + Math.Pow(Math.Abs(ny), SquircleExponent), 1.0 / SquircleExponent);
    }

    private static Bitmap ApplyUnsharpMask(Bitmap src, double amount)
    {
        int w = src.Width;
        int h = src.Height;
        var outBmp = new Bitmap(w, h, PixelFormat.Format32bppArgb);
        var rect = new Rectangle(0, 0, w, h);
        var sData = src.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
        var dData = outBmp.LockBits(rect, ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
        int stride = sData.Stride;
        byte[] sBuf = new byte[Math.Abs(stride) * h];
        byte[] dBuf = new byte[Math.Abs(stride) * h];
        Marshal.Copy(sData.Scan0, sBuf, 0, sBuf.Length);

        for (int y = 0; y < h; y++)
        {
            for (int x = 0; x < w; x++)
            {
                int idx = y * stride + x * 4;
                byte a = sBuf[idx + 3];
                if (x == 0 || y == 0 || x == w - 1 || y == h - 1 || a < 200)
                {
                    dBuf[idx] = sBuf[idx];
                    dBuf[idx + 1] = sBuf[idx + 1];
                    dBuf[idx + 2] = sBuf[idx + 2];
                    dBuf[idx + 3] = a;
                    continue;
                }
                for (int c = 0; c < 3; c++)
                {
                    double center = sBuf[idx + c];
                    double neighbors = (
                        sBuf[(y - 1) * stride + x * 4 + c] +
                        sBuf[(y + 1) * stride + x * 4 + c] +
                        sBuf[y * stride + (x - 1) * 4 + c] +
                        sBuf[y * stride + (x + 1) * 4 + c]
                    ) * 0.25;
                    double sharpened = center + (center - neighbors) * amount;
                    dBuf[idx + c] = ClampByte(sharpened);
                }
                dBuf[idx + 3] = a;
            }
        }

        Marshal.Copy(dBuf, 0, dData.Scan0, dBuf.Length);
        src.UnlockBits(sData);
        outBmp.UnlockBits(dData);
        return outBmp;
    }

    public static Bitmap RenderSquircleIcon(Bitmap metallicLogo, int size, bool monochrome)
    {
        // Render base squircle + silver bevel directly at high resolution with 4x4 AA on edges.
        int workSize = size <= 32 ? size * 4 : size;
        var baseBmp = new Bitmap(size, size, PixelFormat.Format32bppArgb);
        var bRect = new Rectangle(0, 0, size, size);
        var bData = baseBmp.LockBits(bRect, ImageLockMode.WriteOnly, PixelFormat.Format32bppArgb);
        int stride = bData.Stride;
        byte[] buf = new byte[Math.Abs(stride) * size];

        double margin = size >= 64 ? size * 0.025 : size * 0.02;
        double half = size * 0.5;
        double outerR = half - margin;
        double rimThickness = size <= 16 ? 0.75 : (size <= 24 ? 1.0 : (size <= 48 ? 1.3 : Math.Max(1.8, size * 0.024)));
        int aa = size <= 64 ? 4 : 3;

        for (int y = 0; y < size; y++)
        {
            for (int x = 0; x < size; x++)
            {
                double sumA = 0.0, sumR = 0.0, sumG = 0.0, sumB = 0.0;
                int samples = aa * aa;

                for (int sy = 0; sy < aa; sy++)
                {
                    double py = y + (sy + 0.5) / aa;
                    double ny = (py - half) / outerR;

                    for (int sx = 0; sx < aa; sx++)
                    {
                        double px = x + (sx + 0.5) / aa;
                        double nx = (px - half) / outerR;
                        double d = SuperDist(nx, ny);
                        if (d > 1.0) continue;

                        double pxDistFromEdge = (1.0 - d) * outerR;
                        double diag = Clamp01((nx + ny + 2.0) * 0.25); // 0 top-left, 1 bottom-right

                        double r, gC, b;
                        if (pxDistFromEdge < rimThickness)
                        {
                            // Metallic silver bevel rim (bright top-left, cool slate bottom-right).
                            double rimHighlight = Math.Pow(1.0 - diag, 0.85);
                            double innerFade = 0.86 + 0.14 * Clamp01(pxDistFromEdge / rimThickness);
                            r = (66.0 + 138.0 * rimHighlight) * innerFade;
                            gC = (72.0 + 142.0 * rimHighlight) * innerFade;
                            b = (82.0 + 146.0 * rimHighlight) * innerFade;
                        }
                        else
                        {
                            // Deep obsidian brushed charcoal gradient inside the super-square.
                            double sheen = Math.Pow(1.0 - diag, 1.35);
                            double radGlow = Math.Max(0.0, 1.0 - Math.Sqrt(nx * nx + ny * ny) * 1.15);
                            r = 5.0 + 16.0 * sheen + 10.0 * radGlow;
                            gC = 6.0 + 18.0 * sheen + 11.0 * radGlow;
                            b = 9.0 + 22.0 * sheen + 14.0 * radGlow;
                        }

                        sumR += r;
                        sumG += gC;
                        sumB += b;
                        sumA += 1.0;
                    }
                }

                int idx = y * stride + x * 4;
                if (sumA > 0.0)
                {
                    buf[idx] = ClampByte(sumB / sumA);
                    buf[idx + 1] = ClampByte(sumG / sumA);
                    buf[idx + 2] = ClampByte(sumR / sumA);
                    buf[idx + 3] = ClampByte((sumA / samples) * 255.0);
                }
            }
        }

        Marshal.Copy(buf, 0, bData.Scan0, buf.Length);
        baseBmp.UnlockBits(bData);

        // Draw centered logo overlay onto the squircle.
        double insetRatio = monochrome ? 0.14 : (size <= 32 ? 0.11 : 0.145);
        double maxW = size * (1.0 - insetRatio * 2.0);
        double maxH = size * (1.0 - insetRatio * 2.0);
        double scale = Math.Min(maxW / metallicLogo.Width, maxH / metallicLogo.Height);
        float drawW = (float)(metallicLogo.Width * scale);
        float drawH = (float)(metallicLogo.Height * scale);
        float drawX = (float)((size - drawW) * 0.5);
        float drawY = (float)((size - drawH) * 0.5);

        Bitmap overlay = monochrome ? BuildMonoOverlay(metallicLogo) : metallicLogo;
        try
        {
            using (var g = Graphics.FromImage(baseBmp))
            {
                g.CompositingMode = CompositingMode.SourceOver;
                g.CompositingQuality = CompositingQuality.HighQuality;
                g.InterpolationMode = InterpolationMode.HighQualityBicubic;
                g.SmoothingMode = SmoothingMode.HighQuality;
                g.PixelOffsetMode = PixelOffsetMode.HighQuality;

                g.DrawImage(overlay, new RectangleF(drawX, drawY, drawW, drawH));
            }
        }
        finally
        {
            if (monochrome) overlay.Dispose();
        }

        if (monochrome && size == 16)
        {
            var sharp = ApplyUnsharpMask(baseBmp, 0.65);
            baseBmp.Dispose();
            return sharp;
        }
        if (!monochrome && (size == 24 || size == 32 || size == 48))
        {
            double amt = size == 24 ? 0.55 : (size == 32 ? 0.45 : 0.25);
            var sharp = ApplyUnsharpMask(baseBmp, amt);
            baseBmp.Dispose();
            return sharp;
        }

        return baseBmp;
    }

    public static void SavePng(Bitmap bmp, string path)
    {
        bmp.Save(path, ImageFormat.Png);
    }

    public static void SaveBmp24(Bitmap bmp, string path)
    {
        using (var b24 = new Bitmap(bmp.Width, bmp.Height, PixelFormat.Format24bppRgb))
        using (var g = Graphics.FromImage(b24))
        {
            g.Clear(Color.FromArgb(10, 11, 14));
            g.DrawImage(bmp, 0, 0, bmp.Width, bmp.Height);
            b24.Save(path, ImageFormat.Bmp);
        }
    }

    private static byte[] EncodeDibEntry(Bitmap bmp)
    {
        int w = bmp.Width;
        int h = bmp.Height;
        int andRowStride = ((w + 31) / 32) * 4;
        int xorSize = w * h * 4;
        int andSize = andRowStride * h;
        int totalSize = 40 + xorSize + andSize;

        using (var ms = new MemoryStream(totalSize))
        using (var bw = new BinaryWriter(ms))
        {
            // BITMAPINFOHEADER
            bw.Write((uint)40);
            bw.Write(w);
            bw.Write(h * 2); // doubled height for XOR + AND mask
            bw.Write((ushort)1);
            bw.Write((ushort)32);
            bw.Write((uint)0); // BI_RGB
            bw.Write((uint)(xorSize + andSize));
            bw.Write(0);
            bw.Write(0);
            bw.Write((uint)0);
            bw.Write((uint)0);

            var rect = new Rectangle(0, 0, w, h);
            var data = bmp.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format32bppArgb);
            byte[] src = new byte[Math.Abs(data.Stride) * h];
            Marshal.Copy(data.Scan0, src, 0, src.Length);
            bmp.UnlockBits(data);

            // XOR bitmap bottom-up BGRA
            for (int y = h - 1; y >= 0; y--)
            {
                bw.Write(src, y * data.Stride, w * 4);
            }

            // AND mask bottom-up (1 bit = transparent when alpha == 0)
            for (int y = h - 1; y >= 0; y--)
            {
                byte[] maskRow = new byte[andRowStride];
                for (int x = 0; x < w; x++)
                {
                    byte a = src[y * data.Stride + x * 4 + 3];
                    if (a < 16)
                    {
                        maskRow[x / 8] |= (byte)(0x80 >> (x % 8));
                    }
                }
                bw.Write(maskRow);
            }

            return ms.ToArray();
        }
    }

    private static byte[] EncodePngEntry(Bitmap bmp)
    {
        using (var ms = new MemoryStream())
        {
            bmp.Save(ms, ImageFormat.Png);
            return ms.ToArray();
        }
    }

    public static void SaveMultiResIco(List<Bitmap> layers, string path)
    {
        var payloads = new List<byte[]>(layers.Count);
        foreach (var bmp in layers)
        {
            if (bmp.Width >= 256)
                payloads.Add(EncodePngEntry(bmp));
            else
                payloads.Add(EncodeDibEntry(bmp));
        }

        using (var fs = new FileStream(path, FileMode.Create, FileAccess.Write))
        using (var bw = new BinaryWriter(fs))
        {
            bw.Write((ushort)0); // reserved
            bw.Write((ushort)1); // ICO type
            bw.Write((ushort)layers.Count);

            int offset = 6 + layers.Count * 16;
            for (int i = 0; i < layers.Count; i++)
            {
                var bmp = layers[i];
                byte wByte = bmp.Width >= 256 ? (byte)0 : (byte)bmp.Width;
                byte hByte = bmp.Height >= 256 ? (byte)0 : (byte)bmp.Height;
                bw.Write(wByte);
                bw.Write(hByte);
                bw.Write((byte)0); // palette colors
                bw.Write((byte)0); // reserved
                bw.Write((ushort)1); // color planes
                bw.Write((ushort)32); // bits per pixel
                bw.Write((uint)payloads[i].Length);
                bw.Write((uint)offset);
                offset += payloads[i].Length;
            }

            foreach (var p in payloads)
            {
                bw.Write(p);
            }
        }
    }

    public static Bitmap RenderWizardLarge(Bitmap logoSquircle, int width, int height, string versionLabel)
    {
        var bmp = new Bitmap(width, height, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.HighQuality;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.TextRenderingHint = TextRenderingHint.ClearTypeGridFit;

            var fullRect = new Rectangle(0, 0, width, height);
            using (var bgBrush = new LinearGradientBrush(
                fullRect,
                Color.FromArgb(6, 7, 10),
                Color.FromArgb(14, 17, 23),
                LinearGradientMode.Vertical))
            {
                var cb = new ColorBlend(4);
                cb.Colors = new[]
                {
                    Color.FromArgb(5, 6, 8),
                    Color.FromArgb(13, 16, 22),
                    Color.FromArgb(10, 12, 17),
                    Color.FromArgb(5, 6, 9)
                };
                cb.Positions = new[] { 0.0f, 0.36f, 0.72f, 1.0f };
                bgBrush.InterpolationColors = cb;
                g.FillRectangle(bgBrush, fullRect);
            }

            // Subtle geometric silver facets echoing the origami silhouette.
            using (var facetPen = new Pen(Color.FromArgb(30, 195, 205, 222), 1.0f))
            {
                g.DrawLine(facetPen, -20, height * 0.14f, width * 0.82f, height * 0.42f);
                g.DrawLine(facetPen, width * 0.82f, height * 0.42f, width * 0.25f, height * 0.76f);
                g.DrawLine(facetPen, width + 10, height * 0.28f, width * 0.35f, height * 0.62f);
            }
            using (var facetFill = new SolidBrush(Color.FromArgb(10, 210, 220, 235)))
            {
                var poly = new[]
                {
                    new PointF(0, height * 0.56f),
                    new PointF(width * 0.92f, height * 0.32f),
                    new PointF(width, height * 0.34f),
                    new PointF(width, height * 0.52f),
                    new PointF(0, height * 0.74f)
                };
                g.FillPolygon(facetFill, poly);
            }

            // Soft radial metallic glow behind the centered logo.
            float logoSize = width * 0.62f;
            float logoX = (width - logoSize) * 0.5f;
            float logoY = height * 0.20f;
            using (var path = new GraphicsPath())
            {
                float glowR = logoSize * 1.15f;
                path.AddEllipse(
                    logoX + logoSize * 0.5f - glowR,
                    logoY + logoSize * 0.5f - glowR,
                    glowR * 2f,
                    glowR * 2f);
                using (var pgb = new PathGradientBrush(path))
                {
                    pgb.CenterColor = Color.FromArgb(46, 200, 212, 230);
                    pgb.SurroundColors = new[] { Color.FromArgb(0, 10, 12, 16) };
                    g.FillPath(pgb, path);
                }
            }

            g.DrawImage(logoSquircle, logoX, logoY, logoSize, logoSize);

            // Title and subtitle in brushed silver.
            using (var sf = new StringFormat { Alignment = StringAlignment.Center })
            {
                float titleY = logoY + logoSize + height * 0.065f;
                float fontSizeTitle = width * 0.088f;
                using (var titleFont = new Font("Segoe UI", fontSizeTitle, FontStyle.Bold, GraphicsUnit.Pixel))
                using (var titleBrush = new LinearGradientBrush(
                    new RectangleF(0, titleY, width, fontSizeTitle * 1.4f),
                    Color.FromArgb(245, 248, 252),
                    Color.FromArgb(165, 174, 190),
                    LinearGradientMode.Vertical))
                {
                    g.DrawString("NEXUSMUXER", titleFont, titleBrush, width * 0.5f, titleY, sf);
                }

                float lineY = titleY + fontSizeTitle * 1.55f;
                float lineHalfW = width * 0.22f;
                using (var divBrush = new LinearGradientBrush(
                    new RectangleF(width * 0.5f - lineHalfW, lineY, lineHalfW * 2f, 2f),
                    Color.FromArgb(30, 180, 190, 205),
                    Color.FromArgb(200, 210, 225, 240),
                    LinearGradientMode.Horizontal))
                {
                    var blend = new ColorBlend(3);
                    blend.Colors = new[]
                    {
                        Color.FromArgb(0, 180, 190, 205),
                        Color.FromArgb(210, 210, 220, 235),
                        Color.FromArgb(0, 180, 190, 205)
                    };
                    blend.Positions = new[] { 0.0f, 0.5f, 1.0f };
                    divBrush.InterpolationColors = blend;
                    g.FillRectangle(divBrush, width * 0.5f - lineHalfW, lineY, lineHalfW * 2f, Math.Max(1.0f, height * 0.0025f));
                }

                float subY = lineY + height * 0.025f;
                float fontSizeSub = width * 0.044f;
                using (var subFont = new Font("Segoe UI", fontSizeSub, FontStyle.Regular, GraphicsUnit.Pixel))
                using (var subBrush = new SolidBrush(Color.FromArgb(172, 182, 198)))
                {
                    g.DrawString("v" + versionLabel + "  |  WINDOWS x64", subFont, subBrush, width * 0.5f, subY, sf);
                }

                float footerY = height * 0.875f;
                float fontSizeFoot = width * 0.036f;
                using (var footFont = new Font("Segoe UI", fontSizeFoot, FontStyle.Regular, GraphicsUnit.Pixel))
                using (var footBrush = new SolidBrush(Color.FromArgb(128, 138, 154)))
                {
                    g.DrawString("MEDIA MUXING ENGINE", footFont, footBrush, width * 0.5f, footerY, sf);
                }
                using (var authorFont = new Font("Segoe UI", fontSizeFoot * 0.92f, FontStyle.Regular, GraphicsUnit.Pixel))
                using (var authorBrush = new SolidBrush(Color.FromArgb(96, 105, 120)))
                {
                    g.DrawString("Edoardo Flore", authorFont, authorBrush, width * 0.5f, footerY + fontSizeFoot * 1.65f, sf);
                }
            }

            // Crisp metallic hairline border on right edge separating sidebar from dark wizard page.
            using (var edgeBrush = new LinearGradientBrush(
                new Rectangle(width - 2, 0, 2, height),
                Color.FromArgb(40, 180, 190, 206),
                Color.FromArgb(150, 190, 200, 215),
                LinearGradientMode.Vertical))
            {
                var eb = new ColorBlend(3);
                eb.Colors = new[]
                {
                    Color.FromArgb(50, 170, 180, 196),
                    Color.FromArgb(190, 200, 210, 224),
                    Color.FromArgb(45, 160, 170, 186)
                };
                eb.Positions = new[] { 0.0f, 0.5f, 1.0f };
                edgeBrush.InterpolationColors = eb;
                g.FillRectangle(edgeBrush, width - 2, 0, 2, height);
            }
        }
        return bmp;
    }

    public static Bitmap RenderWizardSmall(Bitmap logoSquircle, int width, int height)
    {
        var bmp = new Bitmap(width, height, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp))
        {
            g.CompositingMode = CompositingMode.SourceOver;
            g.CompositingQuality = CompositingQuality.HighQuality;
            g.SmoothingMode = SmoothingMode.HighQuality;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            g.Clear(Color.Transparent);

            float iconSize = Math.Min(width, height) * 0.84f;
            float x = (width - iconSize) * 0.5f;
            float y = (height - iconSize) * 0.5f;
            g.DrawImage(logoSquircle, x, y, iconSize, iconSize);
        }
        return bmp;
    }

    public static Bitmap RenderWizardBack(Bitmap metallicLogo, int width, int height)
    {
        var bmp = new Bitmap(width, height, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = SmoothingMode.HighQuality;
            g.InterpolationMode = InterpolationMode.HighQualityBicubic;

            var rect = new Rectangle(0, 0, width, height);
            using (var bgBrush = new LinearGradientBrush(
                rect,
                Color.FromArgb(10, 11, 14),
                Color.FromArgb(15, 17, 22),
                LinearGradientMode.BackwardDiagonal))
            {
                g.FillRectangle(bgBrush, rect);
            }

            // Ultra-subtle diagonal silver lines + watermarked origami mark on the bottom-left
            // so wizard text and right-aligned action buttons remain 100% unobstructed.
            using (var linePen = new Pen(Color.FromArgb(18, 195, 206, 224), 1.0f))
            {
                g.DrawLine(linePen, 0, height * 0.34f, width * 0.48f, height);
                g.DrawLine(linePen, 0, height * 0.54f, width * 0.32f, height);
            }

            float wmSize = height * 0.68f;
            double scale = wmSize / Math.Max(metallicLogo.Width, metallicLogo.Height);
            float dw = (float)(metallicLogo.Width * scale);
            float dh = (float)(metallicLogo.Height * scale);
            float dx = -dw * 0.14f;
            float dy = height - dh * 0.80f;

            var cm = new ColorMatrix();
            cm.Matrix33 = 0.065f; // ultra-subtle silver watermark
            using (var ia = new ImageAttributes())
            {
                ia.SetColorMatrix(cm, ColorMatrixFlag.Default, ColorAdjustType.Bitmap);
                g.DrawImage(
                    metallicLogo,
                    new Rectangle((int)dx, (int)dy, (int)dw, (int)dh),
                    0, 0, metallicLogo.Width, metallicLogo.Height,
                    GraphicsUnit.Pixel,
                    ia);
            }
        }
        return bmp;
    }
}
'@

Add-Type -TypeDefinition $CSharpSource -ReferencedAssemblies "System.Drawing"

Write-Host "==> Extracting metallic origami mark from $SourceImage" -ForegroundColor Cyan
$MetallicLogo = [NexusBrandRenderer]::ExtractMetallicLogo($SourceImage)

if ($WizardBackOnly) {
    Write-Host "==> Generating installer background watermark (assets\wizard-back.png)" -ForegroundColor Cyan
    $WizBack = [NexusBrandRenderer]::RenderWizardBack($MetallicLogo, 1000, 700)
    [NexusBrandRenderer]::SavePng($WizBack, (Join-Path $AssetsDir "wizard-back.png"))
    $WizBack.Dispose()
    $MetallicLogo.Dispose()
    Write-Host "`nInstaller background assets\wizard-back.png generated successfully!" -ForegroundColor Green
    return
}

if ($WizardSmallOnly) {
    Write-Host "==> Generating transparent small wizard logo (assets\wizard-small.*)" -ForegroundColor Cyan
    $Icon256 = [NexusBrandRenderer]::RenderSquircleIcon($MetallicLogo, 256, $false)
    $Icon128 = [NexusBrandRenderer]::RenderSquircleIcon($MetallicLogo, 128, $false)
    $WizSmallPng = [NexusBrandRenderer]::RenderWizardSmall($Icon256, 116, 116)
    $WizSmall2x = [NexusBrandRenderer]::RenderWizardSmall($Icon256, 110, 116)
    $WizSmall1x = [NexusBrandRenderer]::RenderWizardSmall($Icon128, 55, 58)
    [NexusBrandRenderer]::SavePng($WizSmallPng, (Join-Path $AssetsDir "wizard-small.png"))
    [NexusBrandRenderer]::SaveBmp24($WizSmall2x, (Join-Path $AssetsDir "wizard-small@2x.bmp"))
    [NexusBrandRenderer]::SaveBmp24($WizSmall1x, (Join-Path $AssetsDir "wizard-small.bmp"))
    $WizSmallPng.Dispose()
    $WizSmall2x.Dispose()
    $WizSmall1x.Dispose()
    $Icon256.Dispose()
    $Icon128.Dispose()
    $MetallicLogo.Dispose()
    Write-Host "`nSmall wizard logo assets\wizard-small.* generated successfully!" -ForegroundColor Green
    return
}

$Icons = @{}
$AllSizes = @(16, 24, 30, 32, 44, 48, 50, 64, 71, 89, 107, 128, 142, 150, 256, 284, 310, 512, 1024)

foreach ($sz in $AllSizes) {
    $useMono = ($sz -eq 16)
    Write-Host ("    Rendering {0}x{0} squircle ({1})" -f $sz, $(if ($useMono) { "monochrome" } else { "original metallic" })) -ForegroundColor DarkGray
    $Icons[$sz] = [NexusBrandRenderer]::RenderSquircleIcon($MetallicLogo, $sz, $useMono)
}

Write-Host "==> Writing assets\png\nexusmuxer-*.png" -ForegroundColor Cyan
foreach ($sz in @(16, 24, 32, 48, 64, 128, 256, 512, 1024)) {
    [NexusBrandRenderer]::SavePng($Icons[$sz], (Join-Path $PngDir "nexusmuxer-$sz.png"))
}

Write-Host "==> Writing 7-layer Windows ICO (16 mono + 24/32/48/64/128/256 original metallic)" -ForegroundColor Cyan
$IcoLayers = New-Object 'System.Collections.Generic.List[System.Drawing.Bitmap]'
foreach ($sz in @(16, 24, 32, 48, 64, 128, 256)) {
    $IcoLayers.Add($Icons[$sz])
}
$MainIcoPath = Join-Path $AssetsDir "nexusmuxer.ico"
[NexusBrandRenderer]::SaveMultiResIco($IcoLayers, $MainIcoPath)

Write-Host "==> Syncing Tauri icon folders and GUI assets" -ForegroundColor Cyan
foreach ($destDir in @($TauriIconsAssetsDir, $TauriIconsGuiDir)) {
    Copy-Item -Path $MainIcoPath -Destination (Join-Path $destDir "icon.ico") -Force
    [NexusBrandRenderer]::SavePng($Icons[32], (Join-Path $destDir "32x32.png"))
    [NexusBrandRenderer]::SavePng($Icons[128], (Join-Path $destDir "128x128.png"))
    [NexusBrandRenderer]::SavePng($Icons[256], (Join-Path $destDir "128x128@2x.png"))
    [NexusBrandRenderer]::SavePng($Icons[512], (Join-Path $destDir "icon.png"))
    [NexusBrandRenderer]::SavePng($Icons[30], (Join-Path $destDir "Square30x30Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[44], (Join-Path $destDir "Square44x44Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[71], (Join-Path $destDir "Square71x71Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[89], (Join-Path $destDir "Square89x89Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[107], (Join-Path $destDir "Square107x107Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[142], (Join-Path $destDir "Square142x142Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[150], (Join-Path $destDir "Square150x150Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[284], (Join-Path $destDir "Square284x284Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[310], (Join-Path $destDir "Square310x310Logo.png"))
    [NexusBrandRenderer]::SavePng($Icons[50], (Join-Path $destDir "StoreLogo.png"))
}

[NexusBrandRenderer]::SavePng($Icons[128], (Join-Path $GuiAssetsDir "logo.png"))
[NexusBrandRenderer]::SavePng($Icons[32], (Join-Path $GuiPublicDir "favicon.png"))

Write-Host "==> Generating black-and-silver Inno Setup installer graphics" -ForegroundColor Cyan
$WizLarge2x = [NexusBrandRenderer]::RenderWizardLarge($Icons[256], 328, 628, $AppVersion)
$WizLarge1x = [NexusBrandRenderer]::RenderWizardLarge($Icons[256], 164, 314, $AppVersion)
[NexusBrandRenderer]::SavePng($WizLarge2x, (Join-Path $AssetsDir "wizard-large.png"))
[NexusBrandRenderer]::SaveBmp24($WizLarge2x, (Join-Path $AssetsDir "wizard-large@2x.bmp"))
[NexusBrandRenderer]::SaveBmp24($WizLarge1x, (Join-Path $AssetsDir "wizard-large.bmp"))

$WizSmallPng = [NexusBrandRenderer]::RenderWizardSmall($Icons[256], 116, 116)
$WizSmall2x = [NexusBrandRenderer]::RenderWizardSmall($Icons[256], 110, 116)
$WizSmall1x = [NexusBrandRenderer]::RenderWizardSmall($Icons[128], 55, 58)
[NexusBrandRenderer]::SavePng($WizSmallPng, (Join-Path $AssetsDir "wizard-small.png"))
[NexusBrandRenderer]::SaveBmp24($WizSmall2x, (Join-Path $AssetsDir "wizard-small@2x.bmp"))
[NexusBrandRenderer]::SaveBmp24($WizSmall1x, (Join-Path $AssetsDir "wizard-small.bmp"))

$WizBack = [NexusBrandRenderer]::RenderWizardBack($MetallicLogo, 1000, 700)
[NexusBrandRenderer]::SavePng($WizBack, (Join-Path $AssetsDir "wizard-back.png"))

$WizLarge2x.Dispose()
$WizLarge1x.Dispose()
$WizSmallPng.Dispose()
$WizSmall2x.Dispose()
$WizSmall1x.Dispose()
$WizBack.Dispose()
foreach ($k in $Icons.Keys) { $Icons[$k].Dispose() }
$MetallicLogo.Dispose()

Write-Host "`nAll NexusMuxer v$AppVersion brand and installer assets generated successfully!" -ForegroundColor Green
