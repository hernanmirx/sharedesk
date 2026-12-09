# Genera el instalador todo-en-uno de Windows (ShareDesk-Setup-<version>-x64.exe)
# Incluye sharedesk.exe + ffmpeg.exe estático x64 (sin dependencias externas).
# Requisitos en Windows: Rust (cargo) e Inno Setup 6 (ISCC.exe).
# Uso:
#   .\scripts\build-windows-installer.ps1

$ErrorActionPreference = "Stop"

$RootDir = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $RootDir

$CargoToml = Get-Content (Join-Path $RootDir "Cargo.toml") -Raw
if ($CargoToml -match 'version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    throw "No se pudo leer la versión desde Cargo.toml"
}

$CacheDir = Join-Path $RootDir "target\windows-installer-cache"
$DistWin = Join-Path $RootDir "dist\windows"
$FfmpegCache = Join-Path $CacheDir "ffmpeg.exe"

New-Item -ItemType Directory -Force -Path $CacheDir | Out-Null
New-Item -ItemType Directory -Force -Path $DistWin | Out-Null

Write-Host "==> [1/3] Compilando ShareDesk v$Version (release)..." -ForegroundColor Cyan
cargo build --release --bins

Copy-Item -Force "target\release\sharedesk.exe" (Join-Path $DistWin "sharedesk.exe")
Copy-Item -Force "target\release\sharedesk-server.exe" (Join-Path $DistWin "sharedesk-server.exe")

Write-Host "==> [2/3] Preparando FFmpeg estático x64..." -ForegroundColor Cyan
if (-not (Test-Path $FfmpegCache)) {
    $FfmpegZip = Join-Path $CacheDir "ffmpeg-win64.zip"
    $ExtractDir = Join-Path $CacheDir "ffmpeg-extract"
    Remove-Item -Force -ErrorAction SilentlyContinue $FfmpegZip
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $ExtractDir

    $Urls = @(
        "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
        "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
    )
    $Downloaded = $false
    foreach ($Url in $Urls) {
        try {
            Write-Host "    Descargando $Url ..."
            Invoke-WebRequest -Uri $Url -OutFile $FfmpegZip -UseBasicParsing
            $Downloaded = $true
            break
        } catch {
            Write-Warning "Falló la descarga desde $Url : $_"
        }
    }
    if (-not $Downloaded) {
        throw "No se pudo descargar FFmpeg estático para Windows."
    }

    Expand-Archive -Path $FfmpegZip -DestinationPath $ExtractDir -Force
    $FoundFfmpeg = Get-ChildItem -Path $ExtractDir -Recurse -Filter "ffmpeg.exe" | Select-Object -First 1
    if (-not $FoundFfmpeg) {
        throw "No se encontró ffmpeg.exe dentro del archivo descargado."
    }
    Copy-Item -Force $FoundFfmpeg.FullName $FfmpegCache
    Remove-Item -Force $FfmpegZip
    Remove-Item -Recurse -Force $ExtractDir
}

Copy-Item -Force $FfmpegCache (Join-Path $DistWin "ffmpeg.exe")

Write-Host "==> [3/3] Compilando instalador con Inno Setup 6..." -ForegroundColor Cyan
$Iscc = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $Iscc) {
    $Candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    $Iscc = $Candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
}
if (-not $Iscc) {
    throw "No se encontró Inno Setup 6 (ISCC.exe). Instálalo con: winget install JRSoftware.InnoSetup"
}

& $Iscc "/DAppVersion=$Version" "packaging\windows\sharedesk.iss"
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe finalizó con código $LASTEXITCODE"
}

$OutExe = Join-Path $RootDir "dist\ShareDesk-Setup-$Version-x64.exe"
Write-Host ""
Write-Host "Instalador todo-en-uno generado correctamente:" -ForegroundColor Green
Get-Item $OutExe | Format-Table Name, Length, LastWriteTime -AutoSize
Get-FileHash $OutExe -Algorithm SHA256
