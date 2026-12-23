$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$server = {SERVER}
$fingerprint = {FINGERPRINT}
$agentVersion = {AGENT}
$out = Join-Path $here 'ergebnis'
$zip = Join-Path $here 'bastion-rescue-winpe-upload.zip'
Remove-Item -Recurse -Force $out, $zip -ErrorAction SilentlyContinue
$buildArgs = @{ Server = $server; Fingerprint = $fingerprint; Agent = (Join-Path $here 'bastion-agent.exe'); Out = $out }
$drivers = Join-Path $here 'treiber'
$withDrivers = $false
if ((Test-Path $drivers) -and (Get-ChildItem $drivers -Recurse -Filter *.inf)) {
    $buildArgs.Drivers = $drivers
    $withDrivers = $true
}
& (Join-Path $here 'build.ps1') @buildArgs
[ordered]@{ kind = 'winpe'; server = $server; fingerprint = $fingerprint; agent = $agentVersion
    built = (Get-Date).ToUniversalTime().ToString('o'); drivers = $withDrivers } |
    ConvertTo-Json | Set-Content (Join-Path $out 'bastion-rescue.json') -Encoding ascii
Write-Host "Packe $zip"
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::CreateFromDirectory($out, $zip, [System.IO.Compression.CompressionLevel]::Fastest, $false)
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
Write-Host ""
Write-Host "Fertig: $zip"
Write-Host "In der Bastion-Weboberflaeche unter Verwaltung -> Rettungssysteme hochladen."
