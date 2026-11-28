# Build the public edition ("Doc2Excel") from the Rust code base:
#   powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Version 1.1.0
# Output: dist\Doc2Excel.exe (one file: OCR models, ONNX Runtime, PDFium and
# the page are inside) and, if NSIS is installed, dist\Doc2Excel-Setup-<ver>.exe
# from the same installer\doc2excel.nsi the Python builds use.
param([string]$Version = "0.0.0")
Set-Location $PSScriptRoot
if ($Version -notmatch '^\d+(\.\d+){1,3}$') { Write-Host "Bad -Version '$Version' (expected e.g. 1.1.0)"; exit 1 }
powershell -ExecutionPolicy Bypass -File fetch-pdfium.ps1
if ($LASTEXITCODE -ne 0) { Write-Host "PDFium download FAILED"; exit 1 }
$env:D2X_VERSION = $Version
cargo build --release --locked
$code = $LASTEXITCODE
Remove-Item Env:\D2X_VERSION
if ($code -ne 0) { Write-Host "Build FAILED ($code)"; exit $code }
$root = Split-Path $PSScriptRoot -Parent
New-Item -ItemType Directory -Force "$root\dist" | Out-Null
Copy-Item target\release\Doc2Excel.exe "$root\dist\Doc2Excel.exe" -Force
Copy-Item "$root\.env.example" "$root\dist\.env.example" -Force
$ver = (& "$root\dist\Doc2Excel.exe" --version | Out-String).Trim()
if ($ver -ne $Version) { Write-Host "Built exe reports version '$ver', expected '$Version'"; exit 1 }
Write-Host "Built: $(Resolve-Path $root\dist\Doc2Excel.exe) ($([math]::Round((Get-Item $root\dist\Doc2Excel.exe).Length / 1MB, 1)) MB)"
$nsis = Get-Command makensis -ErrorAction SilentlyContinue
if (-not $nsis -and (Test-Path "${env:ProgramFiles(x86)}\NSIS\makensis.exe")) { $nsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe" }
if ($nsis) {
    Set-Location $root
    & $nsis /V2 "/DVERSION=$Version" "/DAPP_ID=Doc2ExcelApp" "/DAPP_NAME=Doc2Excel" installer\doc2excel.nsi
    if ($LASTEXITCODE -ne 0) { Write-Host "Installer FAILED ($LASTEXITCODE)"; exit $LASTEXITCODE }
    Write-Host "Installer: $(Resolve-Path dist\Doc2Excel-Setup-$Version.exe)"
} else {
    Write-Host "NSIS not found: skipped the installer (winget install NSIS.NSIS)"
}
