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
                Where-Object { $_.Name -notmatch '^PS' } | ForEach-Object { Say ("    {0}\{1} = {2}" -f $p.PSChildName, $_.Name, (Mask "$($_.Name)=$($_.Value)").Split('=', 2)[1]) }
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

# ---- 4. tables holding barcodes (structure only + 5 sample rows)
Say "`n--- 4. Tables with barcode / stock columns (Windows login, read-only) ---"
Add-Type -AssemblyName System.Data
$servers = @($instances | ForEach-Object { if ($_ -eq "MSSQLSERVER") { "localhost" } else { "localhost\$_" } })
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
