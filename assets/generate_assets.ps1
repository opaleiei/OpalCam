Add-Type -AssemblyName System.Drawing

$assetsDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not (Test-Path $assetsDir)) { New-Item -ItemType Directory -Path $assetsDir -Force | Out-Null }

# 1. Generate opalcam_256.png (Clean white & orange camera body matching user's reference)
$bmp = New-Object System.Drawing.Bitmap(256, 256, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$g.Clear([System.Drawing.Color]::Transparent)

# Soft drop shadow under camera body
$shadowBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(55, 0, 0, 0))
$g.FillRectangle($shadowBrush, 18, 46, 224, 178)

# Top-right shutter button
$shutterBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 240, 242, 245))
$shutterPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 195, 200, 208), 2)
$g.FillRectangle($shutterBrush, 166, 28, 54, 14)
$g.DrawRectangle($shutterPen, 166, 28, 54, 14)

# Main white camera body with subtle light gradient
$bodyRect = New-Object System.Drawing.Rectangle(14, 40, 224, 178)
$bodyBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.Point(14, 40)),
    (New-Object System.Drawing.Point(238, 218)),
    [System.Drawing.Color]::FromArgb(255, 255, 255, 255),
    [System.Drawing.Color]::FromArgb(255, 240, 242, 246)
)
$g.FillRectangle($bodyBrush, $bodyRect)
$bodyPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 192, 196, 204), 3)
$g.DrawRectangle($bodyPen, $bodyRect)

# Top-left viewfinder rectangle
$vfRect = New-Object System.Drawing.Rectangle(30, 56, 62, 24)
$vfBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.Point(30, 56)),
    (New-Object System.Drawing.Point(30, 80)),
    [System.Drawing.Color]::FromArgb(255, 232, 235, 240),
    [System.Drawing.Color]::FromArgb(255, 248, 249, 251)
)
$g.FillRectangle($vfBrush, $vfRect)
$vfPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 185, 190, 198), 2)
$g.DrawRectangle($vfPen, $vfRect)

# Right vertical orange-amber grip bar
$gripRect = New-Object System.Drawing.Rectangle(182, 86, 32, 112)
$gripBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.Point(182, 86)),
    (New-Object System.Drawing.Point(214, 198)),
    [System.Drawing.Color]::FromArgb(255, 250, 128, 36),
    [System.Drawing.Color]::FromArgb(255, 230, 96, 18)
)
$g.FillRectangle($gripBrush, $gripRect)

# Main lens outer shadow & concentric white rings
$lensShadow = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(42, 0, 0, 0))
$g.FillEllipse($lensShadow, 37, 88, 122, 122)

$ringOuterBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 246, 247, 249))
$ringOuterPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 204, 208, 214), 2.5)
$g.FillEllipse($ringOuterBrush, 35, 84, 122, 122)
$g.DrawEllipse($ringOuterPen, 35, 84, 122, 122)

$ringMidBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 255, 255, 255))
$ringMidPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 214, 218, 224), 2.5)
$g.FillEllipse($ringMidBrush, 47, 96, 98, 98)
$g.DrawEllipse($ringMidPen, 47, 96, 98, 98)

# Main vibrant orange-amber lens core
$lensBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.Point(62, 111)),
    (New-Object System.Drawing.Point(130, 179)),
    [System.Drawing.Color]::FromArgb(255, 255, 138, 42),
    [System.Drawing.Color]::FromArgb(255, 228, 92, 16)
)
$g.FillEllipse($lensBrush, 62, 111, 68, 68)
$lensRimPen = New-Object System.Drawing.Pen([System.Drawing.Color]::FromArgb(255, 200, 78, 12), 2)
$g.DrawEllipse($lensRimPen, 62, 111, 68, 68)

# Small upper-right circular orange indicator/flash
$g.FillEllipse($lensShadow, 120, 74, 38, 38)
$g.FillEllipse($ringMidBrush, 118, 70, 38, 38)
$g.DrawEllipse($ringOuterPen, 118, 70, 38, 38)
$g.FillEllipse($lensBrush, 125, 77, 24, 24)

$g.Dispose()
$pngPath = Join-Path $assetsDir "opalcam_256.png"
$bmp.Save($pngPath, [System.Drawing.Imaging.ImageFormat]::Png)

# 2. Generate multi-size opalcam.ico via ImageMagick
$icoPath = Join-Path $assetsDir "opalcam.ico"
$magick = "C:\Program Files\ImageMagick-7.1.2-Q16-HDRI\magick.exe"
if (Test-Path $magick) {
    & $magick $pngPath -define icon:auto-resize=256,48,32,16 $icoPath
    if ($LASTEXITCODE -ne 0) { throw "magick icon generation failed" }
} else {
    throw "magick.exe not found at $magick"
}

# 3. Generate WiX Banner BMP (493x58, 24-bit BMP - white background on left/text area, icon on right)
$banner = New-Object System.Drawing.Bitmap(493, 58, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$gb = [System.Drawing.Graphics]::FromImage($banner)
$gb.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$gb.Clear([System.Drawing.Color]::White)
$accentStrip = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 240, 110, 28))
$gb.FillRectangle($accentStrip, 0, 55, 493, 3)
$gb.DrawImage($bmp, 440, 6, 44, 44)
$gb.Dispose()
$bannerPath = Join-Path $assetsDir "banner.bmp"
$banner.Save($bannerPath, [System.Drawing.Imaging.ImageFormat]::Bmp)
$banner.Dispose()

# 4. Generate WiX Dialog BMP (493x312, 24-bit BMP - left 164px dark slate graphic, right 329px pure white for WiX text)
$dialog = New-Object System.Drawing.Bitmap(493, 312, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
$gd = [System.Drawing.Graphics]::FromImage($dialog)
$gd.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
$gd.Clear([System.Drawing.Color]::White)
$leftBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush(
    (New-Object System.Drawing.Point(0, 0)),
    (New-Object System.Drawing.Point(164, 312)),
    [System.Drawing.Color]::FromArgb(255, 34, 38, 46),
    [System.Drawing.Color]::FromArgb(255, 58, 44, 34)
)
$gd.FillRectangle($leftBrush, 0, 0, 164, 312)
$divBrush = New-Object System.Drawing.SolidBrush([System.Drawing.Color]::FromArgb(255, 240, 110, 28))
$gd.FillRectangle($divBrush, 162, 0, 2, 312)
$gd.DrawImage($bmp, 28, 74, 108, 108)
$font = New-Object System.Drawing.Font("Segoe UI", 12, [System.Drawing.FontStyle]::Bold)
$sf = New-Object System.Drawing.StringFormat
$sf.Alignment = [System.Drawing.StringAlignment]::Center
$gd.DrawString("OpalCam", $font, [System.Drawing.Brushes]::White, 82, 194, $sf)
$fontSub = New-Object System.Drawing.Font("Segoe UI", 8.5, [System.Drawing.FontStyle]::Regular)
$gd.DrawString("Free Screen Recorder", $fontSub, [System.Drawing.Brushes]::LightGray, 82, 218, $sf)
$gd.Dispose()
$dialogPath = Join-Path $assetsDir "dialog.bmp"
$dialog.Save($dialogPath, [System.Drawing.Imaging.ImageFormat]::Bmp)
$dialog.Dispose()
$bmp.Dispose()

Write-Host "oCam-style assets generated successfully in $assetsDir"
