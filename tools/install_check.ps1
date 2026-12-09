# Install the latest Doc2Excel Pro on this PC and write a diagnostic report.
# Run in PowerShell on the PC (no admin needed):
#   irm https://raw.githubusercontent.com/weilun9/doc2excel/main/tools/install_check.ps1 | iex
# The report is saved on the Desktop as doc2excel-report.txt (no keys or
# documents in it: settings names only, key values never).
$ErrorActionPreference = "Continue"
$ProgressPreference = "SilentlyContinue"
$repo = "weilun9/doc2excel"
$dir = "$env:LOCALAPPDATA\Programs\Doc2Excel"
$report = Join-Path ([Environment]::GetFolderPath("Desktop")) "doc2excel-report.txt"
$out = New-Object System.Collections.Generic.List[string]
function Say($s) { Write-Host $s; $out.Add($s) }

Add-Type @"
using System; using System.Runtime.InteropServices;
public static class D2xCpu { [DllImport("kernel32.dll")] public static extern bool IsProcessorFeaturePresent(uint f); }
"@
$os = Get-CimInstance Win32_OperatingSystem
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$gpu = (Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) (driver $($_.DriverVersion))" }) -join "; "
Say "=== Doc2Excel install check, $(Get-Date -Format 'yyyy-MM-dd HH:mm') ==="
Say "Windows: $($os.Caption) $($os.Version), 64-bit: $([Environment]::Is64BitOperatingSystem)"
Say "CPU: $($cpu.Name)"
Say "  SSE4.2: $([D2xCpu]::IsProcessorFeaturePresent(38))  AVX: $([D2xCpu]::IsProcessorFeaturePresent(39))  AVX2: $([D2xCpu]::IsProcessorFeaturePresent(40))"
Say "RAM: $([math]::Round($os.TotalVisibleMemorySize / 1MB, 1)) GB   GPU: $gpu"
$wv = (Get-ItemProperty "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}",
       "HKCU:\Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" -ErrorAction SilentlyContinue | Select-Object -First 1).pv
Say "WebView2 runtime: $(if ($wv) { $wv } else { 'NOT INSTALLED' })"
$old = (Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Doc2Excel" -ErrorAction SilentlyContinue).DisplayVersion
Say "Installed before: $(if ($old) { $old } else { 'none' })"

# ---- download + install the latest release
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $rel = Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest" -Headers @{ "User-Agent" = "Doc2Excel-install-check" }
    $asset = $rel.assets | Where-Object { $_.name -like "Doc2Excel-Setup-*.exe" } | Select-Object -First 1
    $setup = Join-Path $env:TEMP $asset.name
    Say "Latest: $($rel.tag_name), downloading $($asset.name) ($([math]::Round($asset.size / 1MB, 1)) MB)"
    Invoke-WebRequest $asset.browser_download_url -OutFile $setup -UseBasicParsing
    $hash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    if ($asset.digest -and $asset.digest -ne "sha256:$hash") { throw "download damaged (sha256 mismatch)" }
    Get-Process Doc2Excel -ErrorAction SilentlyContinue | Stop-Process -Force
    $p = Start-Process $setup -ArgumentList "/S" -PassThru; $p.WaitForExit()
    $now = (Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Doc2Excel" -ErrorAction SilentlyContinue).DisplayVersion
    Say "Install: exit $($p.ExitCode), installed version now $now"
} catch { Say "Install FAILED: $_" }

# ---- start it and watch
$logFile = "$env:LOCALAPPDATA\Doc2Excel\doc2excel.log"
$logStart = (Get-Item $logFile -ErrorAction SilentlyContinue).Length
$t0 = Get-Date
if (Test-Path "$dir\Doc2Excel.exe") {
    $ver = (& "$dir\Doc2Excel.exe" --version 2>&1 | Out-String).Trim()
    Say "Exe --version: '$ver'"
    $app = Start-Process "$dir\Doc2Excel.exe" -PassThru
    $state = $null
    for ($i = 0; $i -lt 45; $i++) {
        Start-Sleep 1
        if ($app.HasExited) { Say "App EXITED after $i s, exit code $($app.ExitCode) (0x$('{0:X8}' -f $app.ExitCode))"; break }
        if (-not $state) {
            try {
                $r = Invoke-WebRequest "http://127.0.0.1:8765/" -UseBasicParsing -TimeoutSec 2
                $k = [regex]::Match($r.Content, 'd2x-key" content="([^"]+)"').Groups[1].Value
                $state = Invoke-RestMethod "http://127.0.0.1:8765/api/state" -Headers @{ "X-D2X-Key" = $k }
                $set = Invoke-RestMethod "http://127.0.0.1:8765/api/settings" -Headers @{ "X-D2X-Key" = $k }
                Say "Server answers after $i s: version $($state.version), channel $($state.channel), OCR $($state.ocr_engine), AI $($state.ai_mode)"
                Say "Settings file: $($set.ENV_PATH)   keys set: LLM=$($set.LLM_API_KEY_SET) VISION=$($set.VISION_API_KEY_SET) ERP=$($set.ERP_TOKEN_SET)"
            } catch {}
        }
    }
    $w = Get-Process Doc2Excel -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowTitle } | Select-Object -First 1
    Say "Window: $(if ($w) { "'$($w.MainWindowTitle)', responding: $($w.Responding)" } else { 'none' })"
    if (-not $state) { Say "Server: did NOT answer within 45 s" }
} else { Say "Doc2Excel.exe not found in $dir" }

# ---- crashes and log
Say "--- Windows error reports for Doc2Excel since the start ---"
Get-WinEvent -FilterHashtable @{ LogName = "Application"; StartTime = $t0.AddMinutes(-1) } -ErrorAction SilentlyContinue |
    Where-Object { $_.Id -in 1000, 1001, 1026 -and $_.Message -match "Doc2Excel|msedgewebview2" } | Select-Object -First 6 |
    ForEach-Object { Say "[$($_.Id)] $(($_.Message -split "`n" | Select-Object -First 12) -join ' | ')" }
Say "--- app log (new lines) ---"
if (Test-Path $logFile) {
    $fs = [IO.File]::Open($logFile, "Open", "Read", "ReadWrite"); if ($logStart) { [void]$fs.Seek($logStart, "Begin") }
    $txt = (New-Object IO.StreamReader($fs)).ReadToEnd(); $fs.Close()
    ($txt -split "`n" | Where-Object { $_ -notmatch '" 200 |" 304 ' } | Select-Object -Last 40) | ForEach-Object { Say $_ }
}
$out | Set-Content $report -Encoding UTF8
Write-Host "`nReport saved: $report"
