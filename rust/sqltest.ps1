# Sichert Datenbanken eines SQL Servers, während mehrere Verbindungen pausenlos
# schreiben, und hängt die zurückgespielten Dateien als neue Datenbank an.
# Als Administrator: sqltest.ps1 -Agent bastion-agent.exe [-Instanz .\SQLEXPRESS] [-Zweites E:\]
# Auf -Zweites (anderes Laufwerk) liegt das Protokoll einer zweiten Datenbank.
# Nur für Wegwerf-Rechner: Datenbanken und Ordner des Tests bleiben liegen.
param([string]$Agent, [string]$Instanz = '.\SQLEXPRESS', [string]$Zweites, [int]$Runden = 3, [int]$Schreiber = 6,
    [string]$Ordner = "$env:SystemDrive\bastion-sql-$PID")
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:BASTION_FILE_PASSPHRASE = 'Nur-fuer-den-Test'
$uhr = [Diagnostics.Stopwatch]::StartNew()
$verbindung = "Server=$Instanz;Integrated Security=true;Encrypt=false;Connect Timeout=30;Pooling=false"
function Schritt($t) { '[{0,5:n1} s] {1}' -f $uhr.Elapsed.TotalSeconds, $t }
function Aufruf($exe, [string[]]$a) {
    $ErrorActionPreference = 'Continue'
    $out = & $exe @a 2>&1 | % { "$_" }
    if ($LASTEXITCODE) { throw "$(Split-Path $exe -Leaf) $($a[0]): $($out -join "`n")" }
    $out
}
function Sql($befehl, $db = 'master') {
    $c = New-Object Data.SqlClient.SqlConnection "$verbindung;Database=$db"
    $c.Open()
    try {
        $k = $c.CreateCommand(); $k.CommandText = $befehl; $k.CommandTimeout = 600
        $t = New-Object Data.DataTable; $t.Load($k.ExecuteReader()); $t.Rows
    } finally { $c.Close() }
}

# Jede Transaktion schreibt in beide Tabellen. Halbe Transaktionen fallen so auf
$last = {
    param($verbindung, $db, $nr, $stand)
    $c = New-Object Data.SqlClient.SqlConnection "$verbindung;Database=$db"
    $daten = New-Object byte[] 4000; $zufall = New-Object Random $nr; $n = 0
    try {
        $c.Open()
        while (!$stand.Ende) {
            if ($stand.Pause) { Start-Sleep -Milliseconds 50; continue }
            $n++; $zufall.NextBytes($daten)
            $t = $c.BeginTransaction()
            foreach ($tab in 'a', 'b') {
                $k = $c.CreateCommand(); $k.Transaction = $t
                $k.CommandText = "insert $tab (wer, n, daten, pruef) values (@w, @n, @d, checksum(@d))"
                [void]$k.Parameters.AddWithValue('@w', $nr); [void]$k.Parameters.AddWithValue('@n', $n); [void]$k.Parameters.AddWithValue('@d', $daten)
                [void]$k.ExecuteNonQuery()
            }
            $t.Commit(); $stand["$db$nr"] = $n
        }
    } catch { $stand["Fehler$db$nr"] = "$_" } finally { $c.Close() }
}
function Stand {
    $s = $stand.Clone()
    $f = @($s.Keys -like 'Fehler*')
    if ($f) { throw "Schreiben gescheitert: $($s[$f[0]])" }
    $s
}

# Spielt zurück, hängt die Dateien als Datenbank an und prüft jede Transaktion
function Zurueck($r, $aus, $vorher, $nachher) {
    $ziel = "$Ordner\neu$r"
    Aufruf $Agent @('restore-file', (Get-ChildItem "$aus\*.bastion").FullName, '--to', $ziel, '--full') | Out-Null
    icacls.exe $ziel /grant "NT SERVICE\${dienst}:(OI)(CI)F" /T | Out-Null
    foreach ($db in $dbs) {
        $neu = "${db}_neu$r"
        $dateien = @(Get-ChildItem $ziel -Recurse -Include "$db.mdf", "$db.ldf" | % { "(filename='$($_.FullName)')" })
        if ($dateien.Count -ne 2) { throw "${db}: $($dateien.Count) statt 2 Dateien zurück" }
        Sql "create database [$neu] on $($dateien -join ', ') for attach"
        $fehler = @(Sql "dbcc checkdb ([$neu]) with no_infomsgs, tableresults")
        if ($fehler) { throw "$db ist beschädigt: $($fehler[0].MessageText)" }
        $halb = (Sql 'select count(*) x from a full join b on a.wer=b.wer and a.n=b.n where a.n is null or b.n is null or a.pruef<>b.pruef or a.pruef<>checksum(a.daten) or b.pruef<>checksum(b.daten)' $neu).x
        if ($halb) { throw "${db}: $halb halbe oder falsche Transaktionen" }
        $zeilen = 0
        foreach ($z in Sql 'select wer, max(n) m, count(*) c from a group by wer' $neu) {
            $k = "$db$($z.wer)"; $zeilen += $z.c
            if ($z.m -ne $z.c) { throw "${db}: Lücke bei Schreiber $($z.wer)" }
            if ($z.m -lt $vorher[$k] -or $z.m -gt $nachher[$k] + 1) { throw "${db}: Schreiber $($z.wer) steht bei $($z.m), erwartet $($vorher[$k]) bis $($nachher[$k])" }
        }
        Schritt "${r}, ${db}: $zeilen Transaktionen vollständig, Datenbank fehlerfrei"
    }
}

$dienst = if ($Instanz -match '\\(.+)$') { "MSSQL`$$($Matches[1])" } else { 'MSSQLSERVER' }
$stand = [hashtable]::Synchronized(@{ Ende = $false; Pause = $false })
$laeufer = @(); $orte = @($Ordner); $dbs = @("bastion_eins_$PID")
if ($Zweites) { $dbs += "bastion_zwei_$PID"; $orte += Join-Path $Zweites (Split-Path $Ordner -Leaf) }
try {
    Start-Service $dienst, SQLWriter
    foreach ($o in $orte) {
        New-Item -ItemType Directory "$o\daten" -Force | Out-Null
        icacls.exe $o /grant "NT SERVICE\${dienst}:(OI)(CI)F" | Out-Null
    }
    foreach ($db in $dbs) {
        $log = if ($db -like 'bastion_zwei*') { $orte[1] } else { $Ordner }
        Sql "create database [$db] on (name=d, filename='$Ordner\daten\$db.mdf', size=64MB, filegrowth=64MB) log on (name=l, filename='$log\daten\$db.ldf', size=64MB, filegrowth=64MB)"
        Sql "alter database [$db] set recovery full"
        foreach ($t in 'a', 'b') { Sql "create table $t (wer int, n int, daten varbinary(4000), pruef int, primary key (wer, n))" $db }
        # Erst nach einem vollen Backup führt SQL Server das Protokoll wirklich fort
        Sql "backup database [$db] to disk='NUL'"
        foreach ($nr in 1..$Schreiber) {
            $p = [PowerShell]::Create().AddScript($last).AddArgument($verbindung).AddArgument($db).AddArgument($nr).AddArgument($stand)
            $laeufer += @{ P = $p; H = $p.BeginInvoke() }
        }
    }
    Start-Sleep 10
    Schritt "$(((Stand).Values | ? { $_ -is [int] } | measure -Sum).Sum) Transaktionen in 10 s geschrieben"

    $wege = @(foreach ($o in $orte) { '--path'; "$o\daten" })
    foreach ($r in 1..$Runden) {
        $aus = "$Ordner\aus$r"; New-Item -ItemType Directory $aus | Out-Null
        $stand.Pause = $false; Start-Sleep 5; $vorher = Stand
        $text = Aufruf $Agent (@('backup-file', '--to', $aus) + $wege)
        $nachher = Stand; $stand.Pause = $true
        if ("$text" -notlike '*anwendungskonsistent*' -or "$text" -like '*Warnung*') { throw "Nicht anwendungskonsistent:`n$($text -join "`n")" }
        Zurueck $r $aus $vorher $nachher
    }

    # SQL Server bleibt mitten im Schreiben stehen. Das Backup muss warnen, und die
    # Datenbanken müssen daraus starten wie nach einem Stromausfall. Dauert gut 10 Minuten
    Add-Type -Namespace Bastion -Name Prozess -MemberDefinition '[DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr h); [DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr h);'
    $sql = Get-Process -Id (Get-CimInstance Win32_Service -Filter "Name='$dienst'").ProcessId
    $aus = "$Ordner\aus-haengt"; New-Item -ItemType Directory $aus | Out-Null
    $stand.Pause = $false; Start-Sleep 5; Stand | Out-Null
    [void][Bastion.Prozess]::NtSuspendProcess($sql.Handle)
    try {
        Start-Sleep 2; $steht = $stand.Clone() # bis hierhin hat SQL Server bestätigt
        $text = Aufruf $Agent (@('backup-file', '--to', $aus) + $wege)
    } finally { $stand.Ende = $true; [void][Bastion.Prozess]::NtResumeProcess($sql.Handle) }
    if ("$text" -notlike '*Warnung*absturzkonsistent*' -or "$text" -like '*anwendungskonsistent*') { throw "Keine Warnung, obwohl SQL Server nicht antwortete:`n$($text -join "`n")" }
    $text -like '*Warnung*'
    Schritt 'SQL Server antwortet nicht: Backup warnt'
    Zurueck 'haengt' $aus $steht $steht
    Schritt 'Fertig, alles bestanden'
} catch { "FEHLER: $_"; $_.ScriptStackTrace; exit 1 } finally {
    $stand.Ende = $true
    foreach ($l in $laeufer) { [void]$l.P.EndInvoke($l.H); $l.P.Dispose() }
}
