# Boot menu backgrounds of the installer ISO (ADR 0013, "Boot").
#
#   pwsh nixos/artwork/make-splash.ps1
#
# Writes bios-splash.png (syslinux, 800x600: the menu sits at the top, the
# logo below it) and efi-splash.png (GRUB, 1920x1080, stretched to the
# screen: the menu sits on the left, the logo on the right). The logo is the
# one of branding.nix (a hexagonal network around an N), dark on a light
# background: without a GRUB theme the NixOS menu draws black text on the
# image, and the syslinux theme of installer-iso.nix uses dark text too.
# The PNGs are committed, so building the ISO needs no image tools.
Add-Type -AssemblyName System.Drawing

$background = [System.Drawing.Color]::FromArgb(255, 238, 242, 248)
$blue = [System.Drawing.Color]::FromArgb(255, 47, 111, 228)
$dimBlue = [System.Drawing.Color]::FromArgb(255, 140, 170, 230)
$ink = [System.Drawing.Color]::FromArgb(255, 11, 16, 32)

function Draw-Logo($g, [double]$cx, [double]$cy, [double]$r) {
    # Hexagon with flat top and bottom, nodes on the corners and mid-sides.
    $corners = @()
    foreach ($deg in 0, 60, 120, 180, 240, 300) {
        $a = $deg * [Math]::PI / 180
        $corners += , @(($cx + $r * [Math]::Cos($a)), ($cy - $r * [Math]::Sin($a)))
    }
    $line = New-Object System.Drawing.Pen($blue, [float]($r / 28))
    for ($i = 0; $i -lt 6; $i++) {
        $p = $corners[$i]; $q = $corners[($i + 1) % 6]
        $g.DrawLine($line, [float]$p[0], [float]$p[1], [float]$q[0], [float]$q[1])
    }
    # Spokes from the left and right corners outwards (the network).
    $spoke = New-Object System.Drawing.Pen($dimBlue, [float]($r / 36))
    $g.DrawLine($spoke, [float]($cx + $r), [float]$cy, [float]($cx + 1.45 * $r), [float]$cy)
    $g.DrawLine($spoke, [float]($cx - $r), [float]$cy, [float]($cx - 1.45 * $r), [float]$cy)
    $nodeR = $r / 14
    $brush = New-Object System.Drawing.SolidBrush($blue)
    foreach ($p in $corners) {
        $g.FillEllipse($brush, [float]($p[0] - $nodeR), [float]($p[1] - $nodeR), [float](2 * $nodeR), [float](2 * $nodeR))
    }
    foreach ($x in ($cx + 1.45 * $r), ($cx - 1.45 * $r)) {
        $g.FillEllipse($brush, [float]($x - $nodeR), [float]($cy - $nodeR), [float](2 * $nodeR), [float](2 * $nodeR))
    }
    # The N: two bars and a diagonal.
    $w = $r * 0.16; $h = $r * 0.95; $left = $cx - $r * 0.42; $right = $cx + $r * 0.42 - $w; $top = $cy - $h / 2
    $nb = New-Object System.Drawing.SolidBrush($ink)
    $g.FillRectangle($nb, [float]$left, [float]$top, [float]$w, [float]$h)
    $g.FillRectangle($nb, [float]$right, [float]$top, [float]$w, [float]$h)
    $diag = [System.Drawing.PointF[]]@(
        (New-Object System.Drawing.PointF([float]$left, [float]$top)),
        (New-Object System.Drawing.PointF([float]($left + $w * 1.3), [float]$top)),
        (New-Object System.Drawing.PointF([float]($right + $w), [float]($top + $h))),
        (New-Object System.Drawing.PointF([float]($right + $w - $w * 1.3), [float]($top + $h)))
    )
    $g.FillPolygon($nb, $diag)
}

function Write-Splash([string]$path, [int]$width, [int]$height, [double]$cx, [double]$cy, [double]$r) {
    $bmp = New-Object System.Drawing.Bitmap($width, $height)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.TextRenderingHint = [System.Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $g.Clear($background)
    Draw-Logo $g $cx $cy $r
    $font = New-Object System.Drawing.Font("Arial", [float]($r * 0.32), [System.Drawing.FontStyle]::Bold, [System.Drawing.GraphicsUnit]::Pixel)
    $fmt = New-Object System.Drawing.StringFormat
    $fmt.Alignment = [System.Drawing.StringAlignment]::Center
    $g.DrawString("Neurox OS", $font, (New-Object System.Drawing.SolidBrush($ink)), [float]$cx, [float]($cy + $r * 1.12), $fmt)
    $g.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
Write-Splash (Join-Path $dir "bios-splash.png") 800 600 400 340 95
Write-Splash (Join-Path $dir "efi-splash.png") 1920 1080 1480 560 190
