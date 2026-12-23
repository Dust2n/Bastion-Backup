# Sichert auf einem Windows-Rechner einen Ordner mit allem, was NTFS kann, und
# spielt ihn zurück. Go und Rust lesen dabei gegenseitig ihre Exportdateien.
# Als Administrator: windowstest.ps1 -Rust bastion-agent.exe -Go go-agent.exe -GoZurueck go-restore.exe
param([string]$Rust, [string]$Go, [string]$GoZurueck, [string]$Ordner = "$env:SystemDrive\bastion-test-$PID")
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$env:BASTION_FILE_PASSPHRASE = 'Nur-fuer-den-Test'
$uhr = [Diagnostics.Stopwatch]::StartNew()
function Schritt($t) { '[{0,5:n1} s] {1}' -f $uhr.Elapsed.TotalSeconds, $t }
function Aufruf($exe, [string[]]$a) {
    $ErrorActionPreference = 'Continue'
    $out = & $exe @a 2>&1 | % { "$_" }
    if ($LASTEXITCODE) { throw "$(Split-Path $exe -Leaf) $($a[0]): $($out -join "`n")" }
    $out
}

# Eine Zeile je Eintrag mit allem, was gleich bleiben muss
function Bestand($wurzel) {
    $wurzel = (Get-Item $wurzel).FullName
    $lang = '\\?\' + $wurzel
    $alle = @(Get-Item -LiteralPath $lang) + @(Get-ChildItem -LiteralPath $lang -Recurse -Force)
    foreach ($e in $alle) {
        $name = $e.FullName.Substring($lang.Length)
        $verweis = [bool]($e.Attributes -band [IO.FileAttributes]::ReparsePoint)
        # Archivbit und Indexbit setzt Windows selbst, Go lässt Gepacktes ungepackt
        $attr = [int]$e.Attributes -band 0x4207
        $acl = (New-Object Security.AccessControl.DirectorySecurity).GetSecurityDescriptorSddlForm('All')
        $acl = [IO.File]::GetAccessControl($e.FullName).GetSecurityDescriptorSddlForm('Owner,Group,Access')
        $inhalt = if ($verweis) { ($e.Target -join '|') } elseif ($e.PSIsContainer) { '' } else {
            $s = @(Get-Item -LiteralPath $e.FullName -Stream * -Force | ? Stream -ne ':$DATA' | % {
                $_.Stream + '=' + [Convert]::ToBase64String([byte[]](Get-Content -LiteralPath $e.FullName -Stream $_.Stream -Encoding Byte -ReadCount 0))
            })
            "$($e.Length) $((Get-FileHash -LiteralPath $e.FullName).Hash) $($s -join ' ')"
        }
        # Im Verzeichnis selbst stehen Zeiten verspätet. Die von Verweisen setzt der Go-Agent nicht
        $zeit = if ($verweis) { '' } else { "$([IO.File]::GetLastWriteTimeUtc($e.FullName).Ticks) $($e.CreationTimeUtc.Ticks)" }
        "$name|$('{0:x}' -f $attr)|$zeit|$acl|$inhalt"
    }
}
# Ohne Rechte bleibt auch der Zielordner selbst, wie er ist
function OhneRechte($zeilen) { $zeilen | ? { $_[0] -ne '|' } | % { $t = $_ -split '\|', 5; "$($t[0])|$($t[1])|$($t[2])|$($t[4])" } }
function Gleich($was, $a, $b, [switch]$ohneRechte) {
    if ($ohneRechte) { $a = OhneRechte $a; $b = OhneRechte $b }
    $d = @(Compare-Object $a $b | sort { ($_.InputObject -split '\|')[0] })
    if ($d) { throw "$was unterscheidet sich:`n" + (($d | select -First 12 | % { "$($_.SideIndicator) $($_.InputObject)" }) -join "`n") }
}

try {
    $q = "$Ordner\quelle"
    New-Item -ItemType Directory "$q\Ordner mit Ümläut\leer" -Force | Out-Null
    $zufall = New-Object byte[] 5MB; (New-Object Random 7).NextBytes($zufall)
    [IO.File]::WriteAllBytes("$q\gross.bin", $zufall)
    [IO.File]::WriteAllBytes("$q\leer.txt", @())
    Set-Content "$q\Ordner mit Ümläut\日本.txt" 'Text' -Encoding UTF8
    [IO.File]::WriteAllText("$q\mit-strom.txt", 'sichtbar'); cmd.exe /c "echo Herkunft>""$q\mit-strom.txt:Zone.Identifier"""
    [IO.File]::WriteAllText("$q\punkte.txt", 'x'); (Get-Item "$q\punkte.txt").Attributes = 'Hidden,ReadOnly,System'
    New-Item -ItemType HardLink "$q\zweiter-name.bin" -Target "$q\gross.bin" | Out-Null
    New-Item -ItemType Junction "$q\sprung" -Target "$q\Ordner mit Ümläut" | Out-Null
    cmd.exe /c "mklink ""$q\verweis.txt"" leer.txt" | Out-Null
    [IO.File]::WriteAllText("$q\gepackt.txt", 'abc' * 100000); compact.exe /c "$q\gepackt.txt" | Out-Null
    fsutil.exe file createnew "$q\loecher.dat" 60000000 | Out-Null
    fsutil.exe sparse setflag "$q\loecher.dat"; fsutil.exe sparse setrange "$q\loecher.dat" 0 60000000
    $f = [IO.File]::OpenWrite("$q\loecher.dat"); $f.Position = 40000000; $f.Write($zufall, 0, 100000); $f.Close()
    icacls.exe "$q\gross.bin" /inheritance:r /grant '*S-1-5-18:F' '*S-1-5-32-544:F' '*S-1-5-11:R' | Out-Null
    icacls.exe "$q\Ordner mit Ümläut" /deny '*S-1-5-7:(OI)(CI)W' | Out-Null
    icacls.exe "$q\leer.txt" /setowner '*S-1-5-18' | Out-Null
    $tief = "\\?\$q"; 1..12 | % { $tief += '\' + ('langer-name-' * 2) + $_; [IO.Directory]::CreateDirectory($tief) | Out-Null }
    [IO.File]::WriteAllText("$tief\unten.txt", 'tief')
    (Get-Item "$q\Ordner mit Ümläut").LastWriteTimeUtc = '2001-02-03T04:05:06Z'
    $soll = Bestand $q
    Schritt "$($soll.Count) Einträge angelegt"

    $exe = @{ Rust = $Rust; Go = $Go }
    foreach ($a in 'Rust', 'Go') {
        $aus = "$Ordner\von-$a"
        New-Item -ItemType Directory $aus | Out-Null
        Aufruf $exe[$a] @('backup-file', '--to', $aus, '--path', $q) | Out-Null
        $datei = (Get-ChildItem "$aus\*.bastion").FullName
        if ((Get-Item $datei).Length -gt 20MB) { throw "Löcher wurden mitgesichert: $((Get-Item $datei).Length) Byte" }
        foreach ($b in 'Rust', 'Go') {
            Aufruf $exe[$b] @('check-file', $datei) | Out-Null
            foreach ($voll in $true, $false) {
                $ziel = "$Ordner\$a-$b-$voll"
                if ($b -eq 'Rust') { Aufruf $Rust (@('restore-file', $datei, '--to', $ziel) + @(if ($voll) { '--full' })) | Out-Null }
                elseif ($voll) { Aufruf $GoZurueck @($datei, $ziel, "alle-Rechte") | Out-Null } else { continue }
                Gleich "$a gesichert, $b zurückgespielt" $soll (Bestand $ziel) -ohneRechte:(!$voll)
                if ($b -eq 'Rust') {
                    if ((fsutil.exe hardlink list "$ziel\gross.bin").Count -ne 2) { throw 'Harter Link fehlt' }
                    if ((fsutil.exe sparse queryflag "$ziel\loecher.dat") -match 'NOT|nicht') { throw 'Datei ohne Löcher' }
                    if (!((Get-Item "$ziel\gepackt.txt").Attributes -band 0x800)) { throw 'Datei nicht mehr gepackt' }
                }
            }
            Schritt "$a gesichert, $b geprüft und zurückgespielt"
        }
    }

    # Über Vorhandenes, auch wenn eine Datei gerade benutzt wird
    $ziel = "$Ordner\Rust-Rust-True"; $datei = (Get-ChildItem "$Ordner\von-Rust\*.bastion").FullName
    [IO.File]::WriteAllText("$ziel\gepackt.txt", 'verändert')
    $offen = [IO.File]::Open("$ziel\gross.bin", 'Open', 'Read', 'Read, Delete')
    $sitzung = 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager'
    $vorher = (Get-ItemProperty $sitzung).PendingFileRenameOperations
    try { $aus = Aufruf $Rust @('restore-file', $datei, '--to', $ziel, '--full') } finally {
        $offen.Close()
        if ($vorher) { Set-ItemProperty $sitzung PendingFileRenameOperations $vorher } else { Remove-ItemProperty $sitzung PendingFileRenameOperations -ErrorAction Ignore }
    }
    # Die benutzte Datei liegt daneben und ersetzt die alte beim Neustart
    if ((Get-FileHash "$ziel\bastion-neu-0.tmp").Hash -ne (Get-FileHash "$q\gross.bin").Hash) { throw 'Neue Fassung fehlt' }
    Remove-Item "$ziel\bastion-neu-0.tmp"
    if ("$aus" -notlike '*Neustart*') { throw "Kein Hinweis auf den Neustart: $aus" }
    Gleich 'Überschrieben' ($soll | select -Skip 1) (Bestand $ziel | select -Skip 1) # die Zeit des Zielordners änderte gerade der Test
    if (Get-ChildItem -LiteralPath "\\?\$ziel" -Recurse -Force -Filter '*bastion-tmp*') { throw 'Hilfsdatei liegen geblieben' }
    Schritt 'Vorhandenes ersetzt, eine benutzte Datei für den Neustart vorgemerkt'
    Schritt 'Fertig, alles bestanden'
} catch { "FEHLER: $_"; $_.ScriptStackTrace; exit 1 } finally {
    if (Test-Path $Ordner) { $ErrorActionPreference = 'Continue'; cmd.exe /c "rd /s /q ""\\?\$Ordner"" 2>nul" }
}
