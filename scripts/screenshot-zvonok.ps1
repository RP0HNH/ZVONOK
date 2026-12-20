# Скриншот окна ZVONOK (dist-экземпляр) без кликов.
param([string]$out = 'term-font.png')
Add-Type -AssemblyName Microsoft.VisualBasic
Add-Type -AssemblyName System.Windows.Forms,System.Drawing
$p = Get-Process zvonok -ErrorAction Stop | Where-Object { $_.Path -like '*dist\ZVONOK-portable*' } | Select-Object -First 1
if (-not $p) { throw "dist-экземпляр не найден" }
[Microsoft.VisualBasic.Interaction]::AppActivate($p.Id)
Start-Sleep -Milliseconds 1200
$b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
$bmp.Save("$PSScriptRoot\..\docs\screenshots\$out")
$g.Dispose(); $bmp.Dispose()
Write-Output "SCREENSHOT=saved"
