param([Parameter(Mandatory)][string]$OutputDirectory)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore, WindowsBase
$assets = Join-Path (Split-Path $PSScriptRoot) 'assets'
[void][System.IO.Directory]::CreateDirectory($OutputDirectory)

# The shared brand assets use filled paths and one rounded rectangle.
function Write-BrandImage($File, $Width, $Height, $Output, $Ink) {
    [xml]$svg = Get-Content -Raw -LiteralPath (Join-Path $assets $File)
    $bounds = $svg.svg.viewBox.Split(' ')
    $visual = New-Object Windows.Media.DrawingVisual
    $dc = $visual.RenderOpen()
    $dc.PushTransform([Windows.Media.ScaleTransform]::new($Width / [double]$bounds[2], $Height / [double]$bounds[3]))
    $rect = $svg.SelectSingleNode('//*[local-name()="rect"]')
    if ($rect) {
        $brush = [Windows.Media.BrushConverter]::new().ConvertFromString($rect.fill)
        $dc.DrawRoundedRectangle($brush, $null, [Windows.Rect]::new(0,0,$rect.width,$rect.height), $rect.rx, $rect.rx)
    }
    foreach ($path in $svg.SelectNodes('//*[local-name()="path"]')) {
        $fill = if ($Ink) { $Ink } else { $path.ParentNode.fill }
        $brush = [Windows.Media.BrushConverter]::new().ConvertFromString($fill)
        $dc.DrawGeometry($brush, $null, [Windows.Media.Geometry]::Parse($path.d))
    }
    $dc.Pop()
    $dc.Close()
    $bitmap = [Windows.Media.Imaging.RenderTargetBitmap]::new($Width,$Height,96,96,[Windows.Media.PixelFormats]::Pbgra32)
    $bitmap.Render($visual)
    $encoder = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
    $stream = [IO.File]::Create((Join-Path $OutputDirectory $Output))
    try { $encoder.Save($stream) } finally { $stream.Dispose() }
}
Write-BrandImage 'wordmark.svg' 290 81 'wordmark.png' $null
Write-BrandImage 'wordmark.svg' 290 81 'wordmark-light-ink.png' '#ffffff'
Write-BrandImage 'icon.svg' 128 128 'icon.png' $null
$icon = [IO.File]::ReadAllBytes((Join-Path $OutputDirectory 'icon.png'))
$writer = [IO.BinaryWriter]::new([IO.File]::Create((Join-Path $OutputDirectory 'Noise.ico')))
try {
    $writer.Write([byte[]](0,0,1,0,1,0,128,128,0,0,1,0,32,0))
    $writer.Write([int]$icon.Length)
    $writer.Write([int]22)
    $writer.Write($icon)
} finally { $writer.Dispose() }
