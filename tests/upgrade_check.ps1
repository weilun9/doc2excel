# Upgrade check, run by the release workflow before anything is published:
# the user's settings and API keys must survive updating from the previous
# release, and must not depend on the folder the exe runs from.
#
#   1. install the PREVIOUS release, save a test key + settings through its
#      own Settings API (works for any older version, old layout or new)
#   2. install the NEW build over it
#   3. the new app must report the new version, the "release" channel, the
#      settings and the key, and keep its settings in the per-user file
#   4. a copy of the new exe in another folder must see the same settings/key
#
# It installs/uninstalls Doc2Excel and deletes the test keys, so it refuses to
# run outside CI unless -Force is given (it would replace your own install).
#
#   pwsh tests\upgrade_check.ps1 -NewSetup dist\Doc2Excel-Setup-1.6.0.exe -Version 1.6.0 `
#        -AppId Doc2Excel -Repo weilun9/doc2excel [-PrevSetup old-setup.exe]
param(
    [Parameter(Mandatory)][string]$NewSetup,
    [Parameter(Mandatory)][string]$Version,
    [string]$AppId = "Doc2Excel",
    [string]$Repo = "weilun9/doc2excel",
    [string]$PrevSetup = "",
    [int]$Port = 18777,
    [switch]$Force
)
$ErrorActionPreference = "Stop"
if (-not $env:CI -and -not $Force) { throw "upgrade_check.ps1 replaces the installed $AppId; run it on CI or pass -Force" }
$dir = "$env:LOCALAPPDATA\Programs\$AppId"
$work = Join-Path ([IO.Path]::GetTempPath()) "d2x-upgrade-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
$tag = [guid]::NewGuid().ToString("N").Substring(0, 10)
$testKey = "sk-upgrade-$tag"
$testModel = "upgrade-model-$tag"
$failures = @()
function Fail($msg) { Write-Host "FAIL  $msg"; $script:failures += $msg }
function Pass($msg) { Write-Host "PASS  $msg" }

function Stop-App { Get-Process Doc2Excel -ErrorAction SilentlyContinue | Stop-Process -Force; Start-Sleep 1 }
function Install($setup) {
    $p = Start-Process $setup -ArgumentList "/S" -PassThru; $p.WaitForExit()
    if ($p.ExitCode -ne 0) { throw "installer $setup failed ($($p.ExitCode))" }
}
# Start <exe> --server-only on $port and return the per-launch API key header.
function Start-Server($exe, $port) {
    $env:D2X_SERVER_PORT = "$port"
    $p = Start-Process $exe -ArgumentList "--server-only" -PassThru -WindowStyle Hidden
    Remove-Item Env:\D2X_SERVER_PORT
    for ($i = 0; $i -lt 60; $i++) {
        Start-Sleep 1
        if ($p.HasExited) { throw "$exe --server-only exited ($($p.ExitCode))" }
        try {
            $r = Invoke-WebRequest "http://127.0.0.1:$port/" -UseBasicParsing -TimeoutSec 2
            $k = [regex]::Match($r.Content, 'd2x-key" content="([^"]+)"').Groups[1].Value
            if ($k) { return @{ "X-D2X-Key" = $k } }
        } catch {}
    }
    throw "$exe did not start serving on $port"
}
function Api($port, $h, $path, $body = $null) {
    if ($null -eq $body) { return Invoke-RestMethod "http://127.0.0.1:$port$path" -Headers $h }
    return Invoke-RestMethod "http://127.0.0.1:$port$path" -Method Post -Headers $h -ContentType "application/json" `
        -Body ($body | ConvertTo-Json -Compress)
}
function Remove-TestKeys {
    foreach ($t in @("${AppId}:LLM_API_KEY", "${AppId}:LLM_API_KEY:$dir")) { cmdkey /delete:$t 2>$null | Out-Null }
}

try {
    # ---- clean start (CI runner): no install, no per-user settings, no test keys
    Stop-App
    if (Test-Path "$dir\Uninstall.exe") { $u = Start-Process "$dir\Uninstall.exe" -ArgumentList "/S", "_?=$dir" -PassThru; $u.WaitForExit() }
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    Remove-Item -Force "$env:LOCALAPPDATA\$AppId\settings.env" -ErrorAction SilentlyContinue
    Remove-TestKeys

    # ---- 1. previous release
    if (-not $PrevSetup) {
        $prevTag = (gh release list --repo $Repo --limit 20 --json tagName,isDraft,isPrerelease |
            ConvertFrom-Json | Where-Object { -not $_.isDraft -and -not $_.isPrerelease -and $_.tagName -ne "v$Version" } |
            Select-Object -First 1).tagName
        if (-not $prevTag) { Write-Host "No earlier release of ${Repo}: upgrade check skipped"; exit 0 }
        gh release download $prevTag --repo $Repo -p "Doc2Excel-Setup-*.exe" -D $work --clobber
        if ($LASTEXITCODE) { throw "could not download $prevTag" }
        $PrevSetup = (Get-ChildItem $work -Filter "Doc2Excel-Setup-*.exe" | Select-Object -First 1).FullName
        Write-Host "Previous release: $prevTag"
    }
    Install $PrevSetup
    $h = Start-Server "$dir\Doc2Excel.exe" $Port
    $prevVer = (Api $Port $h "/api/state").version
    $s = Api $Port $h "/api/settings" @{ LLM_API_KEY = $testKey; LLM_MODEL = $testModel; UI_LANG = "en" }
    if (-not $s.LLM_API_KEY_SET) { throw "previous version $prevVer did not store the test key" }
    Write-Host "Previous version ${prevVer}: test key + settings saved"
    Stop-App

    # ---- 2. upgrade
    Install $NewSetup
    $reg = (Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$AppId").DisplayVersion
    if ($reg -eq $Version) { Pass "installed version is $Version" } else { Fail "installed version is $reg, expected $Version" }

    # ---- 3. new app keeps everything
    $h = Start-Server "$dir\Doc2Excel.exe" $Port
    $st = Api $Port $h "/api/state"
    if ($st.version -eq $Version) { Pass "app reports $Version" } else { Fail "app reports $($st.version), expected $Version" }
    if ($st.channel -eq "release") { Pass "release build" } else { Fail "channel is '$($st.channel)', expected release" }
    $s = Api $Port $h "/api/settings"
    if ($s.LLM_API_KEY_SET) { Pass "API key kept across the update" } else { Fail "API key LOST by the update" }
    if ($s.LLM_MODEL -eq $testModel) { Pass "settings kept across the update" } else { Fail "LLM_MODEL is '$($s.LLM_MODEL)', expected $testModel" }
    if ($s.UI_LANG -eq "en") { Pass "language kept" } else { Fail "UI_LANG is '$($s.UI_LANG)', expected en" }
    $want = "$env:LOCALAPPDATA\$AppId\settings.env"
    if ($s.ENV_PATH -ieq $want) { Pass "settings in the per-user file" } else { Fail "settings file is $($s.ENV_PATH), expected $want" }
    Stop-App

    # ---- 4. same settings from any folder (a copied / portable exe)
    $copy = Join-Path $work "portable"
    New-Item -ItemType Directory -Force $copy | Out-Null
    Get-ChildItem $dir -File | Where-Object { $_.Name -ne "Uninstall.exe" -and $_.Name -ne ".env" } | Copy-Item -Destination $copy
    $h = Start-Server "$copy\Doc2Excel.exe" ($Port + 1)
    $s = Api ($Port + 1) $h "/api/settings"
    if ($s.LLM_API_KEY_SET -and $s.LLM_MODEL -eq $testModel) { Pass "a copy in another folder sees the same settings and key" }
    else { Fail "a copy in another folder does not see the settings (key set: $($s.LLM_API_KEY_SET), model: $($s.LLM_MODEL))" }
    Stop-App
} finally {
    Stop-App
    if (Test-Path "$dir\Uninstall.exe") { $u = Start-Process "$dir\Uninstall.exe" -ArgumentList "/S", "_?=$dir" -PassThru; $u.WaitForExit() }
    Remove-Item -Recurse -Force $dir, $work -ErrorAction SilentlyContinue
    Remove-Item -Force "$env:LOCALAPPDATA\$AppId\settings.env" -ErrorAction SilentlyContinue
    Remove-TestKeys
}
if ($failures.Count) { Write-Host "`nUPGRADE CHECK FAILED: $($failures.Count) problem(s)"; exit 1 }
Write-Host "`nupgrade check OK"
exit 0  # not the exit code of the last cleanup command (cmdkey /delete of a key that never existed)
