#Requires -Version 7.0
# Rebuild the checked-in application resources on Windows after replacing AppIcon.png.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$assets = Join-Path $PSScriptRoot '../assets'
$source = [Drawing.Bitmap]::new((Join-Path $assets 'AppIcon.png'))
$tile = [Drawing.Bitmap]::new(1024, 1024)
$path = [Drawing.Drawing2D.GraphicsPath]::new()
$texture = [Drawing.TextureBrush]::new($source)
$graphics = [Drawing.Graphics]::FromImage($tile)
try {
    if ($source.Width -ne 1024 -or $source.Height -ne 1024) {
        throw 'Expected a 1024 x 1024 AppIcon.png'
    }
    # Two cubic segments per corner, tangent to the edges and to each other.
    $rotation = [Drawing.Drawing2D.Matrix]::new()
    $rotation.RotateAt(-90, [Drawing.PointF]::new(512, 512))
    for ($i = 0; $i -lt 4; $i++) {
        $path.AddBezier(0, 352, 0, 185, 22, 134, 78, 78)
        $path.AddBezier(78, 78, 134, 22, 185, 0, 352, 0)
        $path.Transform($rotation)
    }
    $rotation.Dispose()
    $path.CloseFigure()
    $graphics.SmoothingMode = 'AntiAlias'
    $graphics.FillPath($texture, $path)
    $tile.Save((Join-Path $assets 'rounded.png'), [Drawing.Imaging.ImageFormat]::Png)

    # PNG-compressed ICO entries. The width and height byte for 256 is zero.
    $sizes = 16, 24, 32, 48, 64, 128, 256
    $ico = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $assets 'pc88air.ico')))
    try {
        $ico.Write([uint16]0)
        $ico.Write([uint16]1)
        $ico.Write([uint16]$sizes.Count)
        $offset = 6 + 16 * $sizes.Count
        foreach ($size in $sizes) {
            $bitmap = [Drawing.Bitmap]::new($size, $size)
            $canvas = [Drawing.Graphics]::FromImage($bitmap)
            $png = [IO.MemoryStream]::new()
            try {
                $canvas.InterpolationMode = 'HighQualityBicubic'
                $canvas.PixelOffsetMode = 'Half'
                $canvas.DrawImage($tile, 0, 0, $size, $size)
                $bitmap.Save($png, [Drawing.Imaging.ImageFormat]::Png)
                if ($size -eq 64) {
                    [IO.File]::WriteAllBytes((Join-Path $assets 'window.png'), $png.ToArray())
                }
                $ico.Write([byte]($size % 256))
                $ico.Write([byte]($size % 256))
                $ico.Write([uint16]0)
                $ico.Write([uint16]1)
                $ico.Write([uint16]32)
                $ico.Write([uint32]$png.Length)
                $ico.Write([uint32]$offset)
                $next = $ico.BaseStream.Position
                $ico.BaseStream.Position = $offset
                $ico.Write($png.ToArray())
                $offset += $png.Length
                $ico.BaseStream.Position = $next
            } finally {
                $png.Dispose()
                $canvas.Dispose()
                $bitmap.Dispose()
            }
        }
    } finally {
        $ico.Dispose()
    }
} finally {
    $graphics.Dispose()
    $texture.Dispose()
    $path.Dispose()
    $tile.Dispose()
    $source.Dispose()
}
