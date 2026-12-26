<#
.SYNOPSIS
  Erstellt die Bastion-Wiederherstellungsumgebung (WinPE).

.DESCRIPTION
  Fehlen das Windows ADK oder das WinPE-Add-on, lädt das Skript sie bei Microsoft herunter und installiert sie.
  Es gelten die Lizenzbedingungen von Microsoft (https://learn.microsoft.com/windows-hardware/get-started/adk-install).
  Ausführen in einer PowerShell als Administrator.

  Treiber für gängige Netzwerkkarten und Intel VMD kommen von Microsoft, dazu die Netzwerk- und
  Plattentreiber dieses PCs. Weitere lassen sich mit -Drivers angeben.

  Ergebnis in -Out:
    winpe.wim                  für die Wiederherstellung im laufenden Betrieb und für PXE
    winpe-bcd, winpe-boot.sdi  Startdateien für PXE
    bastion-rescue-winpe.iso   für USB-Stick (z. B. mit Rufus schreiben) oder virtuelle Maschinen

  Wird -Out auf <Serverdaten>\rescue gesetzt, stehen die Dateien sofort im Server bereit.

.EXAMPLE
  .\build.ps1 -Server https://backup01:8443 -Fingerprint 7cca21... -Agent ..\..\dist\windows-amd64\bastion-agent.exe -Out C:\ProgramData\BastionServer\rescue
#>
param(
    [Parameter(Mandatory)] [string]$Server,
    [Parameter(Mandatory)] [string]$Fingerprint,
    [Parameter(Mandatory)] [string]$Agent,
    [string]$Out = ".\out",
    [string]$Keyboard = "0407:00000407",
    [string]$Drivers = ""
)
$ErrorActionPreference = 'Stop'
$adk = "${env:ProgramFiles(x86)}\Windows Kits\10\Assessment and Deployment Kit"
$peRoot = "$adk\Windows Preinstallation Environment"
$pe = "$peRoot\amd64"

# Downloads a Microsoft installer and runs it without questions
function Install-Kit([string]$Name, [string]$Url, [string]$Feature) {
    Write-Host "Installiere $Name (Download von Microsoft, dauert einige Minuten)"
    $exe = Join-Path $env:TEMP "bastion-$Feature.exe"
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    try { Invoke-WebRequest -UseBasicParsing $Url -OutFile $exe }
    catch { throw "$Name lässt sich nicht herunterladen. Dieser PC braucht dafür Internet. ($_)" }
    $sig = Get-AuthenticodeSignature $exe
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        Remove-Item $exe -Force
        throw "$Name ist nicht gültig von Microsoft signiert"
    }
    $p = Start-Process $exe -ArgumentList '/quiet', '/norestart', '/ceip', 'off', '/features', "OptionId.$Feature" -Wait -PassThru
    Remove-Item $exe -Force -ErrorAction SilentlyContinue
    if ($p.ExitCode -notin 0, 3010) { throw "Installation von $Name fehlgeschlagen (Code $($p.ExitCode))" }
}
# From the Microsoft Update Catalog: name, SHA-256, address
$standard = @(
    'Intel I217 bis I219|b4d8f496796667bfedc2fe196485904b37cfa0b3242b259c13ffa1e65cfe7fcf|d/msdownload/update/driver/drvs/2026/10/ed9e2c55-ef69-4fd2-b58b-3d6a285e5e33_5a1c4f057b2fb26735579312e1cb773ded31cc9f.cab'
    'Intel I219 ab 2023|17a1dac97b178fc315d45459c348976c340bb80ca0761c3e50fac24a05ba96dd|d/msdownload/update/driver/drvs/2026/10/421ed92b-dc28-432c-9c80-630e3fdee7f4_2e290f3596a939cae61ca8fff83108644d50060d.cab'
    'Intel I225, I226 und Killer|7abdc0ebcf2b7c9b3809d0336e265dabc038c020b6d4a40d43ed8de1d1bff70f|c/msdownload/update/driver/drvs/2026/12/285abd66-6ec3-4f37-90d3-a47b89127382_e89f420c6713225bc8872336cfa31adf6681dce6.cab'
    'Realtek 1 GBit|e6cb34f14ff3365036f2ad2e1d26bb03a986a00d41c868d3a78853230e7dbd6f|d/msdownload/update/driver/drvs/2026/01/16270d4d-ca9d-4fb6-a0f4-e4354f3f98bb_63e362b5d90631a42779ff2986cd9e92eb2dc96f.cab'
    'Realtek 2,5 GBit|c00651e0cf58960227868d0857faf41fd85dabb508ccb132ccca8b6d39655c07|d/msdownload/update/driver/drvs/2026/12/de8bf1f3-64cb-42a4-8ad2-cbfc4f0cb3a4_dbebbfb1e45a106d91687d7947a1f7706afc8799.cab'
    'Realtek 5 GBit|74f135f7b3e0bfc603b876908934eaa52e45c100fda321af7bfc83cdc2d792c0|d/msdownload/update/driver/drvs/2026/12/36c59ca8-9706-4414-8639-bba9339ffba8_2d748c9cc48d78bfe32a7382c6f80a25b1c78a1d.cab'
    'Realtek USB 1 GBit|9f80157e554449fef8de9d6e7ed3573bc76551d14aa274f9cd540739099346ce|d/msdownload/update/driver/drvs/2026/06/22322636-c646-4ff2-aa3b-a8c9ead23edd_bcb8ca26676c360c54ec54eabfad70333ec4ac3e.cab'
    'Realtek USB 2,5 GBit|af47e3793c3e153ee830ef6df1fcf191576e2cef8ade7814404194b7080b142e|c/msdownload/update/driver/drvs/2026/06/5b661289-325a-47a7-b458-8568e3b276f6_1c09510ef6e827fce7078fd008e76face168f940.cab'
    'Intel VMD und RST (Platten)|f0f87084260d26feb912983d9c5a0dcf65facf85690d0248415caff7ad3565c7|c/msdownload/update/driver/drvs/2026/08/083ffa01-8fe0-446d-85bd-33113ca55354_9b3bc1cade7d9e2282c64478424ba5eb690ed7aa.cab'
    'Intel VMD 11. Generation|913a94e9e292ea984f9150d093456ff8595e6cf4aea3943801a5f2801781e00d|c/msdownload/update/driver/drvs/2025/02/9ef121be-ce9e-452c-a6dc-6d20b15fb7a1_98f9769d22bff8ad475a7d1f790a7e1bc7fc784e.cab'
)
function Get-StandardDrivers([string]$Dir) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $ProgressPreference = 'SilentlyContinue'
    $n = 0
    foreach ($d in $standard) {
        $name, $hash, $path = $d -split '\|'
        $n++
        $to = Join-Path $Dir "standard$n"
        New-Item -ItemType Directory -Force $to | Out-Null
        try {
            Invoke-WebRequest -UseBasicParsing "https://catalog.s.download.windowsupdate.com/$path" -OutFile "$to.cab"
            if ((Get-FileHash "$to.cab" -Algorithm SHA256).Hash -ne $hash) { throw 'Prüfsumme falsch' }
            expand.exe -F:* "$to.cab" $to | Out-Null
            if ($LASTEXITCODE -ne 0) { throw 'Entpacken fehlgeschlagen' }
            Write-Host "  $name"
        } catch {
            Remove-Item $to -Recurse -Force
            Write-Warning "Treiber $name fehlt ($_)"
        }
        Remove-Item "$to.cab" -Force -ErrorAction SilentlyContinue
    }
}
# Network and storage drivers this PC did not get with Windows itself
function Get-OwnDrivers([string]$Dir) {
    $all = Get-CimInstance Win32_PnPSignedDriver -ErrorAction SilentlyContinue |
        Where-Object { $_.DeviceClass -in 'NET', 'SCSIADAPTER', 'HDC' -and $_.InfName -like 'oem*.inf' -and $_.DeviceID -match '^(PCI|USB)\\' }
    foreach ($d in $all | Sort-Object InfName -Unique) {
        $to = Join-Path $Dir ($d.InfName -replace '\.inf$')
        New-Item -ItemType Directory -Force $to | Out-Null
        pnputil.exe /export-driver $d.InfName $to | Out-Null
        if ($LASTEXITCODE -eq 0) { Write-Host "  $($d.DeviceName)" } else { Write-Warning "Treiber $($d.DeviceName) ließ sich nicht übernehmen" }
    }
}
# ADK 10.1.26100: runs on Windows 10, 11 and Server
if (-not (Test-Path "$adk\Deployment Tools\DandISetEnv.bat")) {
    Install-Kit 'Windows ADK' 'https://go.microsoft.com/fwlink/?linkid=2289980' 'DeploymentTools'
}
if (-not (Test-Path "$pe\en-us\winpe.wim")) {
    Install-Kit 'WinPE-Add-on' 'https://go.microsoft.com/fwlink/?linkid=2289981' 'WindowsPreinstallationEnvironment'
}
if (-not (Test-Path "$pe\en-us\winpe.wim")) { throw "WinPE-Add-on des Windows ADK nicht gefunden ($pe)" }
if (-not (Test-Path $Agent)) { throw "Agent-Programm nicht gefunden: $Agent" }

# copype fails on long or 8.3 temp paths, so use a short folder
$work = Join-Path "$env:SystemDrive\" "BastionPE-$(Get-Random)"
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path

Write-Host "Kopiere WinPE nach $work"
cmd /c "`"$adk\Deployment Tools\DandISetEnv.bat`" && copype amd64 `"$work`"" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "copype fehlgeschlagen" }
$mount = "$work\mount"
$wim = "$work\media\sources\boot.wim"

Write-Host "Binde boot.wim ein"
dism /Mount-Image /ImageFile:"$wim" /Index:1 /MountDir:"$mount" /Quiet
if ($LASTEXITCODE -ne 0) { throw "DISM Mount fehlgeschlagen" }
try {
    # Optional packages: PowerShell and WMI for diagnosis in the console, SecureStartup
    # to unlock BitLocker drives. Failures only produce a warning.
    $failed = @()
    foreach ($p in 'WinPE-WMI', 'WinPE-NetFX', 'WinPE-Scripting', 'WinPE-PowerShell', 'WinPE-StorageWMI', 'WinPE-DismCmdlets', 'WinPE-EnhancedStorage', 'WinPE-SecureStartup') {
        Write-Host "  Paket $p"
        dism /Image:"$mount" /Add-Package /PackagePath:"$pe\WinPE_OCs\$p.cab" /Quiet | Out-Null
        if ($LASTEXITCODE -ne 0) { $failed += $p; continue }
        # The texts must match the language of the image (copype: English). Without
        # them manage-bde ends without a message.
        dism /Image:"$mount" /Add-Package /PackagePath:"$pe\WinPE_OCs\en-us\${p}_en-us.cab" /Quiet | Out-Null
        if ($LASTEXITCODE -ne 0) { $failed += "$p (en-us)" }
    }
    if ($failed) {
        Write-Warning ("Optionale WinPE-Pakete nicht hinzugefügt: " + ($failed -join ', ') +
            ". Bastion funktioniert trotzdem, kann ohne WinPE-SecureStartup aber keine BitLocker-Laufwerke sichern. (Häufige Ursache: Ausführung in einer eingeschränkten Umgebung, die das Laden von Registry-Hives verhindert – Skript in einer normalen Administrator-PowerShell starten.)")
    }
    $collected = "$work\treiber"
    New-Item -ItemType Directory -Force $collected | Out-Null
    Write-Host "Treiber von Microsoft"
    Get-StandardDrivers $collected
    Write-Host "Treiber dieses PCs"
    Get-OwnDrivers $collected
    if (Get-ChildItem $collected -Recurse -Filter *.inf) {
        dism /Image:"$mount" /Add-Driver /Driver:"$collected" /Recurse /Quiet | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Warning "Nicht alle Treiber konnten hinzugefügt werden" }
    }
    if ($Drivers) {
        Write-Host "  Treiber aus $Drivers"
        dism /Image:"$mount" /Add-Driver /Driver:"$Drivers" /Recurse /ForceUnsigned /Quiet | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Warning "Treiber konnten nicht hinzugefügt werden" }
    }
    # Room for a newer agent from the server
    dism /Image:"$mount" /Set-ScratchSpace:512 /Quiet | Out-Null
    dism /Image:"$mount" /Set-InputLocale:$Keyboard /Quiet | Out-Null
    if ($LASTEXITCODE -ne 0) { Write-Warning "Tastaturlayout nicht im Abbild gesetzt; startnet.cmd setzt es beim Start (wpeutil SetKeyboardLayout)" }

    # German keyboard: the layout file must be in the image
    if (-not (Test-Path "$mount\Windows\System32\kbdgr.dll")) {
        throw "kbdgr.dll (deutsches Tastaturlayout) fehlt im WinPE-Abbild"
    }
    # Bastion background instead of the default black one
    $bg = Join-Path $PSScriptRoot "winpe.jpg"
    if (Test-Path $bg) {
        $dst = "$mount\Windows\System32\winpe.jpg"
        takeown /f $dst | Out-Null
        icacls $dst /grant "*S-1-5-32-544:F" | Out-Null
        Copy-Item $bg $dst -Force
    }

    New-Item -ItemType Directory -Force "$mount\bastion" | Out-Null
    Copy-Item $Agent "$mount\bastion\bastion-agent.exe"
    @{ server = $Server; fingerprint = $Fingerprint } | ConvertTo-Json | Set-Content "$mount\bastion\rescue.json" -Encoding ascii
    @"
@echo off
wpeinit
wpeutil UpdateBootInfo
wpeutil SetKeyboardLayout $Keyboard >nul 2>&1
powercfg /s 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c >nul 2>&1
title Bastion Rettungssystem
color 1F
mode con cols=120 lines=40 >nul 2>&1
X:\bastion\bastion-agent.exe rescue --auto
echo.
echo Bastion beendet. Eingabeaufforderung fuer Diagnose (wpeutil reboot = Neustart).
cmd /k
"@ | Set-Content "$mount\Windows\System32\startnet.cmd" -Encoding ascii
} catch {
    dism /Unmount-Image /MountDir:"$mount" /Discard /Quiet | Out-Null
    throw
}
Write-Host "Speichere boot.wim"
dism /Unmount-Image /MountDir:"$mount" /Commit /Quiet
if ($LASTEXITCODE -ne 0) { throw "DISM Unmount fehlgeschlagen" }

Copy-Item $wim "$Out\winpe.wim" -Force
# wimboot (PXE) needs the boot configuration and the RAM disk image as well
Copy-Item "$work\media\Boot\BCD" "$Out\winpe-bcd" -Force -ErrorAction Stop
Copy-Item "$work\media\Boot\boot.sdi" "$Out\winpe-boot.sdi" -Force -ErrorAction Stop
Write-Host "Erzeuge ISO"
# Unattended boot in generation 1 and 2 VMs.
# the folder is called bootbins since the ADK for Windows 11 24H2
$bins = if (Test-Path "$work\bootbins") { "$work\bootbins" } else { "$work\fwfiles" }
$noPrompt = "$bins\efisys_noprompt.bin"
if (!(Test-Path $noPrompt)) {
    $noPrompt = "$adk\Deployment Tools\amd64\Oscdimg\efisys_noprompt.bin"
}
Copy-Item $noPrompt "$bins\efisys.bin" -Force -ErrorAction Stop
Remove-Item "$work\media\Boot\bootfix.bin" -Force -ErrorAction SilentlyContinue
# MakeWinPEMedia (oscdimg) writes its progress to stderr. Redirected inside cmd,
# so a caller running with $ErrorActionPreference = 'Stop' is not aborted by it;
# the exit code decides.
cmd /c "`"$adk\Deployment Tools\DandISetEnv.bat`" && MakeWinPEMedia /ISO /F `"$work`" `"$Out\bastion-rescue-winpe.iso`" 2>&1" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "MakeWinPEMedia fehlgeschlagen (Code $LASTEXITCODE)" }
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
Write-Host "Fertig:"
Get-ChildItem "$Out\winpe.wim", "$Out\bastion-rescue-winpe.iso" | Format-Table Name, @{n = 'MB'; e = { [math]::Round($_.Length / 1MB) } }
