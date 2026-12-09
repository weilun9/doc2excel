# Downloads Microsoft's official ONNX Runtime for Windows x64 (MIT) into
# vendor/onnxruntime. The exe embeds onnxruntime.dll and loads it at run time
# (ort feature "load-dynamic"), so the app stays one file.
#
# Why not the static library the `ort` crate can download: that build is
# compiled for AVX CPUs, so the app crashed at start-up (0xC000001D, illegal
# instruction) on CPUs without AVX, e.g. Intel Pentium G3260. Microsoft's
# build chooses AVX/AVX2/AVX-512 kernels at run time and runs on SSE-only CPUs.
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ver = "1.31.1"
$sha = "5869e26bb25314375f2d5ef1877e3ea06b1543d6c710e6e4a1ec2f7177ab4b2c"
$dir = Join-Path $PSScriptRoot "vendor\onnxruntime"
$dll = Join-Path $dir "onnxruntime.dll"
$stamp = Join-Path $dir "version.txt"
if ((Test-Path $dll) -and (Test-Path $stamp) -and ((Get-Content $stamp -Raw).Trim() -eq $ver)) { Write-Host "onnxruntime $ver present"; exit 0 }
New-Item -ItemType Directory -Force $dir | Out-Null
$name = "onnxruntime-win-x64-$ver"
$zip = Join-Path $dir "$name.zip"
Invoke-WebRequest -Uri "https://github.com/microsoft/onnxruntime/releases/download/v$ver/$name.zip" -OutFile $zip -UseBasicParsing
$got = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
if ($got -ne $sha) { Remove-Item $zip; throw "onnxruntime $ver download damaged: sha256 $got, expected $sha" }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$z = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    $entry = $z.Entries | Where-Object { $_.FullName -eq "$name/lib/onnxruntime.dll" }
    if (-not $entry) { throw "onnxruntime.dll not found in $name.zip" }
    [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dll, $true)
    $lic = $z.Entries | Where-Object { $_.FullName -eq "$name/LICENSE" }
    if ($lic) { [IO.Compression.ZipFileExtensions]::ExtractToFile($lic, (Join-Path $dir "LICENSE"), $true) }
} finally { $z.Dispose() }
Remove-Item $zip
Set-Content $stamp $ver
Write-Host "onnxruntime $ver -> $dll ($([math]::Round((Get-Item $dll).Length / 1MB, 1)) MB)"
