# Build Doc2Excel from the Rust code base, either edition:
#   powershell -ExecutionPolicy Bypass -File rust\build.ps1 -Version 1.1.0 [-Edition public|internal]
#   public   = "Doc2Excel"     (Excel only)
#   internal = "Doc2Excel Pro" (Excel + SmartAcc DynaMod + AI ERP; cargo feature "pro")
# Output: dist\Doc2Excel.exe (one file: OCR models, ONNX Runtime, PDFium and
# the page are inside) and, if NSIS is installed, dist\Doc2Excel-Setup-<ver>.exe
# from the same installer\doc2excel.nsi the Python builds use.
#
# -Release marks the build as a release (only the release workflow passes it).
# Without it the exe is a development build: title "... (dev)", and its own
# settings, keys and documents (%LOCALAPPDATA%\<id>-dev, Credential Manager
# <id>-dev:<KEY>), so a test build never takes or leaves the real ones.
param(
    [string]$Version = "0.0.0",
    [ValidateSet("public", "internal")][string]$Edition = "public",
    [switch]$Release
)
Set-Location $PSScriptRoot
if ($Version -notmatch '^\d+(\.\d+){1,3}$') { Write-Host "Bad -Version '$Version' (expected e.g. 1.1.0)"; exit 1 }
# Identity per edition: must match edition.rs (folders, lock, uninstall key, shortcut name).
$ed = @{ public   = @{ id = "Doc2ExcelApp"; name = "Doc2Excel";     features = @() };
         internal = @{ id = "Doc2Excel";    name = "Doc2Excel Pro"; features = @("--features", "pro") } }[$Edition]
powershell -ExecutionPolicy Bypass -File fetch-pdfium.ps1
if ($LASTEXITCODE -ne 0) { Write-Host "PDFium download FAILED"; exit 1 }
powershell -ExecutionPolicy Bypass -File fetch-onnxruntime.ps1
if ($LASTEXITCODE -ne 0) { Write-Host "ONNX Runtime download FAILED"; exit 1 }
Write-Host "Edition: $Edition ($($ed.name))"
$channel = if ($Release) { "release" } else { "dev" }
Write-Host "Channel: $channel"
$env:D2X_VERSION = $Version
$env:D2X_CHANNEL = $channel
cargo build --release --locked @($ed.features)
$code = $LASTEXITCODE
Remove-Item Env:\D2X_VERSION, Env:\D2X_CHANNEL
if ($code -ne 0) { Write-Host "Build FAILED ($code)"; exit $code }
$root = Split-Path $PSScriptRoot -Parent
New-Item -ItemType Directory -Force "$root\dist" | Out-Null
Copy-Item target\release\Doc2Excel.exe "$root\dist\Doc2Excel.exe" -Force
Copy-Item "$root\.env.example" "$root\dist\.env.example" -Force
# The exe needs the Visual C++ runtime (the static ONNX Runtime library is
# built against it; there is no static-CRT build of it). Many PCs have no
# VC++ Redistributable, so ship its DLLs next to the exe ("app-local"
# deployment): Windows loads them from the exe's folder first.
$vcrt = @("msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll")
$crtDir = $null
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
    $vs = & $vswhere -latest -products * -property installationPath
    if ($vs) {
        $crtDir = Get-ChildItem "$vs\VC\Redist\MSVC\*\x64\Microsoft.VC14*.CRT" -Directory -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
}
if (-not $crtDir) { $crtDir = "$env:SystemRoot\System32" }  # same redistributable files
foreach ($dll in $vcrt) {
    if (-not (Test-Path "$crtDir\$dll")) { Write-Host "VC++ runtime $dll not found in $crtDir"; exit 1 }
    Copy-Item "$crtDir\$dll" "$root\dist\$dll" -Force
}
Write-Host "VC++ runtime DLLs from $crtDir"
$ver = (& "$root\dist\Doc2Excel.exe" --version | Out-String).Trim()
if ($ver -ne $Version) { Write-Host "Built exe reports version '$ver', expected '$Version'"; exit 1 }
$ch = (& "$root\dist\Doc2Excel.exe" --channel | Out-String).Trim()
if ($ch -ne $channel) { Write-Host "Built exe reports channel '$ch', expected '$channel'"; exit 1 }
Write-Host "Built: $(Resolve-Path $root\dist\Doc2Excel.exe) ($([math]::Round((Get-Item $root\dist\Doc2Excel.exe).Length / 1MB, 1)) MB)"
$nsis = Get-Command makensis -ErrorAction SilentlyContinue
if (-not $nsis -and (Test-Path "${env:ProgramFiles(x86)}\NSIS\makensis.exe")) { $nsis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe" }
if ($nsis) {
    Set-Location $root
    & $nsis /V2 "/DVERSION=$Version" "/DAPP_ID=$($ed.id)" "/DAPP_NAME=$($ed.name)" /DVCRT installer\doc2excel.nsi
    if ($LASTEXITCODE -ne 0) { Write-Host "Installer FAILED ($LASTEXITCODE)"; exit $LASTEXITCODE }
    Write-Host "Installer: $(Resolve-Path dist\Doc2Excel-Setup-$Version.exe)"
} else {
    Write-Host "NSIS not found: skipped the installer (winget install NSIS.NSIS)"
}
