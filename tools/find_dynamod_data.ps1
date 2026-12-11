# Find where SmartAcc DynaMod keeps its stock / barcode data on this PC.
# READ-ONLY: changes nothing, writes only the report. Run in PowerShell:
#   irm https://raw.githubusercontent.com/weilun9/doc2excel/main/tools/find_dynamod_data.ps1 | iex
# Report: Desktop\dynamod-data-report.txt. Passwords found in config files are
# replaced by *** before anything is printed.
$ErrorActionPreference = "Continue"
$ProgressPreference = "SilentlyContinue"
$root = "C:\SmartAcc"
$report = Join-Path ([Environment]::GetFolderPath("Desktop")) "dynamod-data-report.txt"
$out = New-Object System.Collections.Generic.List[string]
function Say($s) { Write-Host $s; $out.Add([string]$s) }
function Mask($s) {
    $s = $s -replace '(?i)((password|pwd|pass)\s*[=:]\s*)("[^"]*"|''[^'']*''|[^;"''<>\s]+)', '$1***'
    # <add key="DbPassword" value="..."/> and <setting name="pwd"><value>...</value>
    $s = $s -replace '(?i)((key|name)\s*=\s*"[^"]*(pass|pwd)[^"]*"\s+value\s*=\s*")[^"]*', '$1***'
    $s -replace '(?i)(<(password|pwd|pass)[^>]*>)[^<]*', '$1***'
}

# A registry value as it may be shown: plain paths / versions / words only.
# Values under keys that look like connection or login settings, and values
# that look encoded (SmartSQL keeps its connection in scrambled values), are
# never printed: only their length.
function RegShow($keyPath, $name, $value) {
    $v = "$value"
    $secretKey = $keyPath -match '(?i)section|connect|login|logon|server|database|credential|auth|user|pass|pwd'
    $plain = $v -match '^[\w\s.,:\\/()+-]*$'
    if ($secretKey -or -not $plain -or $name -match '(?i)pass|pwd|key|secret|token') { return "<hidden, $($v.Length) chars>" }
    return $v.Substring(0, [Math]::Min(200, $v.Length))
}

Say "=== DynaMod data search, $env:COMPUTERNAME, $(Get-Date -Format 'yyyy-MM-dd HH:mm') ==="

# ---- 1. the DynaMod folder
Say "`n--- 1. $root ---"
if (Test-Path $root) {
    Get-ChildItem $root -Directory -ErrorAction SilentlyContinue | ForEach-Object {
        $files = Get-ChildItem $_.FullName -Recurse -File -ErrorAction SilentlyContinue
        Say ("{0,-45} {1,8:N1} MB  {2,6} files" -f $_.Name, (($files | Measure-Object Length -Sum).Sum / 1MB), $files.Count)
    }
    $all = Get-ChildItem $root -Recurse -File -ErrorAction SilentlyContinue
    Say "File types (top 15):"
    $all | Group-Object { $_.Extension.ToLower() } | Sort-Object { ($_.Group | Measure-Object Length -Sum).Sum } -Descending |
        Select-Object -First 15 | ForEach-Object { Say ("  {0,-10} {1,6} files {2,9:N1} MB" -f $_.Name, $_.Count, (($_.Group | Measure-Object Length -Sum).Sum / 1MB)) }
    Say "Database-like files:"
    $all | Where-Object { $_.Extension -match '^\.(mdf|ldf|ndf|bak|db|db3|sqlite|sdf|mdb|accdb|fdb|gdb|dbf|dat|ib)$' } |
        Sort-Object Length -Descending | Select-Object -First 40 |
        ForEach-Object { Say ("  {0,9:N1} MB  {1}  {2}" -f ($_.Length / 1MB), $_.LastWriteTime.ToString("yyyy-MM-dd"), $_.FullName) }
} else { Say "$root not found" }

# ---- 2. connection settings in DynaMod's config files
Say "`n--- 2. Connection settings (passwords masked) ---"
if (Test-Path $root) {
    $cfg = Get-ChildItem $root -Recurse -File -Include *.config, *.ini, *.xml, *.json, *.udl, *.cfg, *.conf, *.txt -ErrorAction SilentlyContinue |
        Where-Object { $_.Length -lt 2MB }
    $hits = $cfg | Select-String -Pattern 'Data Source\s*=|Server\s*=|Initial Catalog|Database\s*=|Provider\s*=|Integrated Security|Trusted_Connection|User ID|Uid\s*=|connectionString' -ErrorAction SilentlyContinue
    if ($hits) { $hits | Select-Object -First 40 | ForEach-Object { Say ("  {0}:{1}: {2}" -f $_.Path, $_.LineNumber, (Mask $_.Line.Trim()).Substring(0, [Math]::Min(300, (Mask $_.Line.Trim()).Length))) } }
    else { Say "  no connection strings in text config files" }
}
foreach ($k in "HKCU:\Software\SmartAcc", "HKLM:\SOFTWARE\SmartAcc", "HKLM:\SOFTWARE\WOW6432Node\SmartAcc", "HKCU:\Software\Smart Accounting") {
    if (Test-Path $k) {
        Say "  registry $k :"
        Get-ChildItem $k -Recurse -ErrorAction SilentlyContinue | ForEach-Object {
            $p = $_; (Get-ItemProperty $p.PSPath -ErrorAction SilentlyContinue).PSObject.Properties |
                Where-Object { $_.Name -notmatch '^PS' } | ForEach-Object { Say ("    {0}\{1} = {2}" -f $p.PSChildName, $_.Name, (RegShow $p.Name $_.Name $_.Value)) }
        }
    }
}

# ---- 3. database servers on this PC
Say "`n--- 3. Database services ---"
Get-Service -ErrorAction SilentlyContinue | Where-Object { $_.Name -match 'MSSQL|SQL|Firebird|MySQL|postgres|Sybase|Anywhere|Pervasive|Advantage|Smart' } |
    ForEach-Object { Say ("  {0,-30} {1,-8} {2}" -f $_.Name, $_.Status, $_.DisplayName) }
$instances = @()
$ik = "HKLM:\SOFTWARE\Microsoft\Microsoft SQL Server\Instance Names\SQL"
if (Test-Path $ik) {
    (Get-ItemProperty $ik).PSObject.Properties | Where-Object { $_.Name -notmatch '^PS' } | ForEach-Object {
        $id = $_.Value
        $setup = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Microsoft SQL Server\$id\Setup" -ErrorAction SilentlyContinue
        $instances += $_.Name
        Say ("  SQL Server instance {0} ({1}), version {2}, data folder {3}" -f $_.Name, $id, $setup.Version, $setup.SQLDataRoot)
        if ($setup.SQLDataRoot -and (Test-Path "$($setup.SQLDataRoot)\DATA")) {
            Get-ChildItem "$($setup.SQLDataRoot)\DATA" -Filter *.mdf -ErrorAction SilentlyContinue | Where-Object { $_.Name -notmatch '^(master|model|msdb|tempdb|mssqlsystemresource|model_)' } |
                ForEach-Object { Say ("      {0,9:N1} MB  {1}" -f ($_.Length / 1MB), $_.Name) }
        }
    }
} else { Say "  no SQL Server instances registered" }
$sqlPorts = Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Where-Object { (Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue).Name -match 'sqlservr' }
$sqlPorts | ForEach-Object { Say "  sqlservr listening on port $($_.LocalPort)" }

# ---- 3a. network services on this PC (on DynaMod's server: its app server and SQL Server)
Say "`n--- 3a. Programs listening on the network ---"
$seenProc = @{}
Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Sort-Object LocalPort -Unique | ForEach-Object {
    $proc = Get-Process -Id $_.OwningProcess -ErrorAction SilentlyContinue
    $path = $proc.Path
    $interesting = $_.LocalPort -in 8000, 1433, 1434 -or $path -match '(?i)smart|dynamod|sqlservr|ims'
    if ($interesting) {
        Say ("  port {0,-6} {1,-28} {2}" -f $_.LocalPort, $proc.Name, $path)
        if ($path -and -not $seenProc.ContainsKey($path)) { $seenProc[$path] = 1 }
    }
}
Get-CimInstance Win32_Service -ErrorAction SilentlyContinue | Where-Object { $_.PathName -match '(?i)smart|dynamod|ims' -or $_.Name -match '(?i)smart|dynamod' } |
    ForEach-Object { Say ("  service {0} ({1}) {2}: {3}" -f $_.Name, $_.DisplayName, $_.State, $_.PathName) }
# connection settings next to those programs (outside C:\SmartAcc too)
foreach ($exe in $seenProc.Keys) {
    $dir = Split-Path $exe -Parent
    if ($dir -match '(?i)\\Windows\\|Microsoft SQL Server') { continue }
    Say "  settings next to $exe :"
    Get-ChildItem $dir -File -ErrorAction SilentlyContinue | Where-Object { $_.Extension -match '^\.(config|ini|xml|json|udl|cfg|conf)$' -and $_.Length -lt 2MB } |
        Select-String -Pattern '(?i)data source|server\s*=|initial catalog|database\s*=|connectionstring|user id|uid\s*=|https?://|\bport\b' -ErrorAction SilentlyContinue |
        Select-Object -First 25 | ForEach-Object { $l = Mask $_.Line.Trim(); Say ("    {0}:{1}: {2}" -f $_.Filename, $_.LineNumber, $l.Substring(0, [Math]::Min(250, $l.Length))) }
}

# ---- 3b. where DynaMod connects (the database is often on another PC)
Say "`n--- 3b. Where DynaMod connects (DynaMod must be open and logged in) ---"
$remote = @()
$apps = Get-Process -ErrorAction SilentlyContinue | Where-Object {
    $_.Path -like "$root\*" -or $_.Name -match '(?i)dynamod|smartacc|smart.?ims'
}
if (-not $apps) { Say "  DynaMod is not running: open it, log in, then run this again for this part" }
foreach ($p in $apps) {
    Say "  process $($p.Name) (pid $($p.Id)) $($p.Path)"
    Get-NetTCPConnection -OwningProcess $p.Id -State Established -ErrorAction SilentlyContinue |
        Where-Object { $_.RemoteAddress -notmatch '^(127\.|::1|0\.0\.0\.0)' } | Sort-Object RemoteAddress, RemotePort -Unique |
        ForEach-Object {
            $name = try { [Net.Dns]::GetHostEntry($_.RemoteAddress).HostName } catch { "" }
            Say ("    -> {0}:{1}  {2}" -f $_.RemoteAddress, $_.RemotePort, $name)
            $remote += [pscustomobject]@{ ip = $_.RemoteAddress; port = $_.RemotePort }
        }
}
Say "  ODBC data sources:"
try { Get-OdbcDsn -ErrorAction Stop | ForEach-Object { Say ("    {0} ({1}, {2}) {3}" -f $_.Name, $_.DsnType, $_.DriverName, (Mask (($_.Attribute.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join '; '))) } }
catch { Say "    (none or not readable)" }
Say "  Settings folders of SmartAcc / DynaMod in the user profile:"
foreach ($base in $env:APPDATA, $env:LOCALAPPDATA, $env:ProgramData) {
    Get-ChildItem $base -Directory -ErrorAction SilentlyContinue | Where-Object { $_.Name -match '(?i)smart|dynamod' } | ForEach-Object {
        Say "    $($_.FullName)"
        Get-ChildItem $_.FullName -Recurse -File -ErrorAction SilentlyContinue | Where-Object { $_.Length -lt 2MB } | Select-Object -First 200 |
            Select-String -Pattern '(?i)server|host|database|catalog|data ?source|\bip\b|port' -ErrorAction SilentlyContinue | Select-Object -First 20 |
            ForEach-Object { $l = Mask $_.Line.Trim(); Say ("      {0}:{1}: {2}" -f $_.Path, $_.LineNumber, $l.Substring(0, [Math]::Min(200, $l.Length))) }
    }
}
# (Every search under $root checks it exists first: in Windows PowerShell,
# Get-ChildItem -Recurse on a missing folder searches the WHOLE drive for its name.)
$hasRoot = Test-Path $root
Say "  Looser search in $root\*.config / *.xml (server, host, database, port):"
$(if ($hasRoot) { Get-ChildItem $root -Recurse -File -Include *.config, *.xml, *.ini -ErrorAction SilentlyContinue }) | Where-Object { $_.Length -lt 2MB } |
    Select-String -Pattern '(?i)(server|host|database|catalog|datasource|\bport\b)\s*[=:>"]' -ErrorAction SilentlyContinue | Select-Object -First 30 |
    ForEach-Object { $l = Mask $_.Line.Trim(); Say ("    {0}:{1}: {2}" -f $_.Path, $_.LineNumber, $l.Substring(0, [Math]::Min(200, $l.Length))) }
Say "  Registry keys named Smart / DynaMod:"
foreach ($hive in "HKCU:\Software", "HKLM:\SOFTWARE\WOW6432Node", "HKLM:\SOFTWARE") {
    Get-ChildItem $hive -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -match '(?i)smart|dynamod' } | ForEach-Object {
        # grid column layouts (DBGrid Setting) say nothing about the connection: skipped
        Get-ChildItem $_.PSPath -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.Name -notmatch '(?i)grid setting' } | Select-Object -First 50 | ForEach-Object {
            $k = $_; (Get-ItemProperty $k.PSPath -ErrorAction SilentlyContinue).PSObject.Properties | Where-Object { $_.Name -notmatch '^PS' } |
                Select-Object -First 15 | ForEach-Object { Say ("    {0} : {1} = {2}" -f ($k.Name -replace '^HKEY_[A-Z_]+\\', ''), $_.Name, (RegShow $k.Name $_.Name $_.Value)) }
        }
    }
}
Say "  Largest .sql files (first line only):"
$(if ($hasRoot) { Get-ChildItem $root -Recurse -File -Filter *.sql -ErrorAction SilentlyContinue }) | Sort-Object Length -Descending | Select-Object -First 8 | ForEach-Object {
    $first = (Get-Content $_.FullName -TotalCount 5 -ErrorAction SilentlyContinue | Where-Object { $_.Trim() } | Select-Object -First 1)
    if ($first) { $first = $first.Trim() } else { $first = "" }
    Say ("    {0,8:N1} MB  {1}  | {2}" -f ($_.Length / 1MB), $_.FullName.Replace("$root\", ""), (Mask $first).Substring(0, [Math]::Min(120, (Mask $first).Length)))
}

# ---- 3c. watch DynaMod's network for a while (it may connect only per request)
Say "`n--- 3c. DynaMod network for 60 seconds ---"
$watch = @{}
if ($apps) {
    Write-Host "`n>>> Now use DynaMod for a minute: open Stock Maintenance and search a few items, open a supplier invoice. <<<`n" -ForegroundColor Yellow
    $ids = @($apps | ForEach-Object { $_.Id })
    for ($i = 0; $i -lt 30; $i++) {
        # every state: a short request leaves TIME_WAIT / CLOSE_WAIT entries behind
        Get-NetTCPConnection -ErrorAction SilentlyContinue | Where-Object { $ids -contains $_.OwningProcess -and $_.RemoteAddress -notmatch '^(127\.|::1$|0\.0\.0\.0|::$)' } |
            ForEach-Object { $watch["$($_.RemoteAddress)|$($_.RemotePort)"] = $_.State }
        Start-Sleep 2
        if ($i % 5 -eq 0) { Write-Host "  watching... $(60 - 2 * $i) s left, $($watch.Count) address(es) seen" }
    }
    foreach ($k in $watch.Keys) {
        $ip, $port = $k -split '\|'
        $name = try { [Net.Dns]::GetHostEntry($ip).HostName } catch { "" }
        Say ("  -> {0}:{1}  {2}  (state {3})" -f $ip, $port, $name, $watch[$k])
        $remote += [pscustomobject]@{ ip = $ip; port = [int]$port }
    }
    if (-not $watch.Count) { Say "  no network connection from DynaMod in 60 s (database on this PC via shared memory, or not used meanwhile)" }
} else { Say "  skipped: DynaMod is not running" }
Say "  Host names this PC looked up recently (DNS cache, common Microsoft/Google names left out):"
try {
    Get-DnsClientCache -ErrorAction Stop | Where-Object { $_.Type -in 1, 28 -and $_.Entry -notmatch '(?i)microsoft|windows|msft|office|live\.com|bing|azure|msedge|google|gstatic|youtube|apple|icloud|akamai|cloudflare|github|whatsapp|facebook|wpad|localhost' } |
        Sort-Object Entry -Unique | Select-Object -First 40 | ForEach-Object { Say ("    {0}  ->  {1}" -f $_.Entry, $_.Data) }
} catch { Say "    (DNS cache not readable)" }
Say "  Web / service addresses in DynaMod's .config files:"
if ($hasRoot) {
    Get-ChildItem "$root\DynaMod" -File -Filter *.config -ErrorAction SilentlyContinue | ForEach-Object {
        Select-String -Path $_.FullName -Pattern '(?i)https?://|endpoint|address=|baseurl|serviceuri|\burl\b' -ErrorAction SilentlyContinue | Select-Object -First 15 |
            ForEach-Object { $l = Mask $_.Line.Trim(); Say ("    {0}:{1}: {2}" -f $_.Filename, $_.LineNumber, $l.Substring(0, [Math]::Min(200, $l.Length))) }
    }
}

# ---- 3d. DynaMod's server, seen from here: SQL Server reachable? what is its app port?
$serverIps = @($remote | ForEach-Object { $_.ip } | Sort-Object -Unique)
if ($serverIps) { Say "`n--- 3d. DynaMod's server, probed from this PC (connect and look only) ---" }
foreach ($ip in $serverIps) {
    foreach ($port in 1433, 1434, 8000) {
        $c = New-Object Net.Sockets.TcpClient
        $ok = try { $c.ConnectAsync($ip, $port).Wait(2000) -and $c.Connected } catch { $false }
        $c.Close()
        Say ("  {0} TCP {1,-5} {2}" -f $ip, $port, $(if ($ok) { "open" } else { "closed / filtered" }))
    }
    # SQL Server Browser (UDP 1434): which instances, on which TCP ports
    try {
        $u = New-Object Net.Sockets.UdpClient
        $u.Client.ReceiveTimeout = 2000
        $u.Connect($ip, 1434)
        [void]$u.Send([byte[]](0x02), 1)
        $ep = New-Object Net.IPEndPoint([Net.IPAddress]::Any, 0)
        $resp = [Text.Encoding]::ASCII.GetString($u.Receive([ref]$ep), 3)
        $u.Close()
        foreach ($inst in ($resp -split ';;' | Where-Object { $_ -match 'InstanceName' })) {
            $f = @{}; $parts = $inst.Trim(';') -split ';'
            for ($j = 0; $j -lt $parts.Count - 1; $j += 2) { $f[$parts[$j]] = $parts[$j + 1] }
            Say ("  SQL Server instance {0}\{1}  version {2}  tcp port {3}" -f $f.ServerName, $f.InstanceName, $f.Version, $f.tcp)
            if ($f.tcp) { $remote += [pscustomobject]@{ ip = $ip; port = [int]$f.tcp; sql = $true } }
        }
    } catch { Say "  SQL Server Browser (UDP 1434): no answer" }
    # what the app server on 8000 says to a plain web request
    try {
        $r = Invoke-WebRequest "http://${ip}:8000/" -UseBasicParsing -TimeoutSec 4 -ErrorAction Stop
        Say ("  http://{0}:8000/ -> {1}, Server: {2}, {3}" -f $ip, $r.StatusCode, $r.Headers["Server"], ($r.Content -replace '\s+', ' ').Substring(0, [Math]::Min(150, $r.Content.Length)))
    } catch {
        $resp = $_.Exception.Response
        if ($resp) { Say ("  http://{0}:8000/ -> {1} {2}, Server: {3}" -f $ip, [int]$resp.StatusCode, $resp.StatusDescription, $resp.Headers["Server"]) }
        else { Say "  http://${ip}:8000/ -> not a web server ($($_.Exception.Message))" }
    }
}

# ---- 4. tables holding barcodes (structure only + 5 sample rows)
Say "`n--- 4. Tables with barcode / stock columns (Windows login, read-only) ---"
Add-Type -AssemblyName System.Data
$servers = @($instances | ForEach-Object { if ($_ -eq "MSSQLSERVER") { "localhost" } else { "localhost\$_" } })
# the SQL Servers found on DynaMod's server (not its app port 8000, which is no SQL Server)
$servers += @($remote | Where-Object { $_.sql -or $_.port -eq 1433 } | ForEach-Object { "$($_.ip),$($_.port)" } | Sort-Object -Unique)
if (-not $servers) { $servers = @("localhost\SQLEXPRESS", "localhost") }
foreach ($srv in $servers) {
    $cs = "Server=$srv;Integrated Security=true;Connect Timeout=5;Application Name=Doc2Excel-find-data"
    $cn = New-Object System.Data.SqlClient.SqlConnection $cs
    try { $cn.Open() } catch {
        $why = if ($_.Exception.InnerException) { $_.Exception.InnerException.Message } else { $_.Exception.Message }
        Say "  ${srv}: cannot log in with Windows account ($why)"; continue
    }
    function Q($sql) { $cmd = $cn.CreateCommand(); $cmd.CommandText = $sql; $cmd.CommandTimeout = 30; $t = New-Object System.Data.DataTable; $t.Load($cmd.ExecuteReader()); ,$t }
    $dbs = (Q "SELECT name FROM sys.databases WHERE database_id > 4 AND state = 0 ORDER BY name").Rows | ForEach-Object { $_.name }
    Say "  ${srv}: databases: $($dbs -join ', ')"
    foreach ($db in $dbs) {
        try {
            $cols = Q "SELECT c.TABLE_NAME t, c.COLUMN_NAME c, c.DATA_TYPE d FROM [$db].INFORMATION_SCHEMA.COLUMNS c
                       WHERE c.COLUMN_NAME LIKE '%barcode%' OR c.COLUMN_NAME LIKE '%bar_code%' OR c.COLUMN_NAME LIKE '%ean%'
                          OR c.COLUMN_NAME LIKE '%upc%' OR c.COLUMN_NAME LIKE 'stock%id%' OR c.COLUMN_NAME LIKE '%stockcode%'
                          OR c.COLUMN_NAME LIKE '%itemcode%' OR c.COLUMN_NAME LIKE '%sku%' ORDER BY c.TABLE_NAME"
        } catch { Say "    [$db] no access: $($_.Exception.Message)"; continue }
        if ($cols.Rows.Count -eq 0) { continue }
        Say "    [$db]"
        $byTable = $cols.Rows | Group-Object t
        $ranked = @()
        foreach ($g in $byTable) {
            $n = try { (Q "SELECT SUM(p.rows) n FROM [$db].sys.partitions p JOIN [$db].sys.tables tb ON tb.object_id = p.object_id WHERE tb.name = '$($g.Name)' AND p.index_id IN (0,1)").Rows[0].n } catch { "?" }
            Say ("      {0,-40} {1,8} rows   columns: {2}" -f $g.Name, $n, (($g.Group | ForEach-Object { "$($_.c) ($($_.d))" }) -join ', '))
            $score = ($g.Group | Where-Object { $_.c -match '(?i)bar' }).Count * 10 + [int]("0$n" -replace '\D', '').Length
            $ranked += [pscustomobject]@{ table = $g.Name; score = $score; cols = $g.Group }
        }
        $best = $ranked | Where-Object { $_.cols.c -match '(?i)bar' } | Sort-Object score -Descending | Select-Object -First 1
        if ($best) {
            Say "      sample (5 rows) of $($best.table):"
            try {
                $s = Q "SELECT TOP 5 * FROM [$db].dbo.[$($best.table)]"
                $names = $s.Columns | ForEach-Object { $_.ColumnName } | Select-Object -First 12
                Say ("        " + ($names -join ' | '))
                foreach ($r in $s.Rows) { Say ("        " + (($names | ForEach-Object { "$($r[$_])".Trim() }) -join ' | ')) }
            } catch { Say "        (cannot read rows: $($_.Exception.Message))" }
        }
    }
    $cn.Close()
}
$out | Set-Content $report -Encoding UTF8
Write-Host "`nReport saved: $report"
