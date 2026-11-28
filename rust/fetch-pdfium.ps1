# Downloads the PDFium build that pdfium-render's "pdfium_8125" API expects
# (bblanchon/pdfium-binaries, Apache-2.0/BSD) into vendor/pdfium. The exe
# embeds pdfium.dll and unpacks it on first use, so the app stays one file.
$ErrorActionPreference = "Stop"
$tag = "chromium/8125"
$dir = Join-Path $PSScriptRoot "vendor\pdfium"
if (Test-Path (Join-Path $dir "bin\pdfium.dll")) { Write-Host "pdfium present"; exit 0 }
New-Item -ItemType Directory -Force $dir | Out-Null
$tgz = Join-Path $dir "pdfium-win-x64.tgz"
$url = "https://github.com/bblanchon/pdfium-binaries/releases/download/$tag/pdfium-win-x64.tgz"
Invoke-WebRequest -Uri $url -OutFile $tgz -UseBasicParsing
& (Join-Path $env:SystemRoot "System32\tar.exe") -xzf $tgz -C $dir   # Windows' own tar, not Git's
Remove-Item $tgz
if (-not (Test-Path (Join-Path $dir "bin\pdfium.dll"))) { throw "pdfium.dll missing after download" }
Write-Host "pdfium $tag -> $dir"
