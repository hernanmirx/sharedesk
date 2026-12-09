# Script Administrador para instalar ShareDesk como Servicio de Windows (LocalSystem)
# Permite ver y desbloquear la pantalla de bloqueo de Windows 10/11 en cualquier momento.
# Uso (PowerShell como Administrador):
#   .\install-windows-service.ps1

$ErrorActionPreference = "Stop"

$SourceExe = Join-Path $PSScriptRoot "sharedesk.exe"
if (-not (Test-Path $SourceExe)) {
    $SourceExe = Join-Path $PSScriptRoot "..\dist\windows\sharedesk.exe"
}
if (-not (Test-Path $SourceExe)) {
    throw "No se encontró sharedesk.exe junto al script ni en dist\windows\sharedesk.exe"
}

$TargetDir = Join-Path $env:ProgramData "ShareDesk"
New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
icacls.exe "$TargetDir" /grant "*S-1-5-32-545:(OI)(CI)M" | Out-Null

sc.exe stop ShareDeskHost 2>$null | Out-Null
Start-Sleep -Milliseconds 600

$TargetExe = Join-Path $TargetDir "sharedesk.exe"
Copy-Item -Force $SourceExe $TargetExe

$SourceFfmpeg = Join-Path (Split-Path $SourceExe) "ffmpeg.exe"
if (Test-Path $SourceFfmpeg) {
    Copy-Item -Force $SourceFfmpeg (Join-Path $TargetDir "ffmpeg.exe")
}

$UserCfgDir = Join-Path $env:APPDATA "sharedesk\ShareDesk\config"
if (Test-Path (Join-Path $UserCfgDir "config.json")) {
    Copy-Item -Force (Join-Path $UserCfgDir "config.json") (Join-Path $TargetDir "config.json")
}
if (Test-Path (Join-Path $UserCfgDir "identity.json")) {
    Copy-Item -Force (Join-Path $UserCfgDir "identity.json") (Join-Path $TargetDir "identity.json")
}

sc.exe delete ShareDeskHost 2>$null | Out-Null
Start-Sleep -Milliseconds 400

sc.exe create ShareDeskHost binPath= "`"$TargetExe`" --windows-service" start= auto DisplayName= "ShareDesk Remote Desktop Host"
sc.exe failure ShareDeskHost reset= 60 actions= restart/3000/restart/3000/restart/3000
sc.exe start ShareDeskHost

Write-Host "Servicio ShareDeskHost instalado e iniciado correctamente (acceso activo 24/7 incluso con pantalla bloqueada)." -ForegroundColor Green

