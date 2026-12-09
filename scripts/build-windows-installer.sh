#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

VERSION="$(awk -F'"' '/^version = "/ { print $2; exit }' Cargo.toml)"
CACHE_DIR="$ROOT_DIR/target/windows-installer-cache"
DIST_WIN="$ROOT_DIR/dist/windows"
FFMPEG_CACHE="$CACHE_DIR/ffmpeg.exe"
INNO_DIR="$CACHE_DIR/inno"
WINE_PREFIX="$CACHE_DIR/wineprefix"

FFMPEG_URL_PRIMARY="https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"
FFMPEG_URL_FALLBACK="https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"
INNO_URL="https://github.com/jrsoftware/issrc/releases/download/is-6_7_4/innosetup-6.7.4.exe"

mkdir -p "$CACHE_DIR" "$DIST_WIN"

echo "==> [1/4] Compilando ShareDesk v${VERSION} para Windows x64..."
if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    echo "Error: falta el compilador cruzado MinGW-w64 (x86_64-w64-mingw32-gcc)."
    echo "Instálalo en Arch Linux con: sudo pacman -S --needed mingw-w64-gcc"
    exit 1
fi

rustup target list --installed | grep -q x86_64-pc-windows-gnu || rustup target add x86_64-pc-windows-gnu

if ! cargo build --release --target x86_64-pc-windows-gnu --bins --offline; then
    cargo build --release --target x86_64-pc-windows-gnu --bins
fi

cp -f target/x86_64-pc-windows-gnu/release/sharedesk.exe "$DIST_WIN/sharedesk.exe"
cp -f target/x86_64-pc-windows-gnu/release/sharedesk-server.exe "$DIST_WIN/sharedesk-server.exe"

echo "==> [2/4] Preparando FFmpeg estático x64 (todo incluido, sin DLLs externas)..."
if [[ -n "${FFMPEG_EXE:-}" && -f "$FFMPEG_EXE" ]]; then
    cp -f "$FFMPEG_EXE" "$FFMPEG_CACHE"
elif [[ ! -f "$FFMPEG_CACHE" ]]; then
    FFMPEG_ZIP="$CACHE_DIR/ffmpeg-win64.zip"
    rm -f "$FFMPEG_ZIP"
    echo "    Descargando FFmpeg Windows x64 estático..."
    if ! curl -fL --retry 3 --connect-timeout 20 "$FFMPEG_URL_PRIMARY" -o "$FFMPEG_ZIP"; then
        echo "    Fuente primaria no disponible; usando espejo BtbN/FFmpeg-Builds..."
        curl -fL --retry 3 --connect-timeout 20 "$FFMPEG_URL_FALLBACK" -o "$FFMPEG_ZIP"
    fi
    FFMPEG_MEMBER="$(unzip -Z1 "$FFMPEG_ZIP" | grep -E '/bin/ffmpeg\.exe$' | head -n 1)"
    if [[ -z "$FFMPEG_MEMBER" ]]; then
        echo "Error: no se encontró bin/ffmpeg.exe dentro de $FFMPEG_ZIP"
        exit 1
    fi
    unzip -p "$FFMPEG_ZIP" "$FFMPEG_MEMBER" > "$FFMPEG_CACHE"
    rm -f "$FFMPEG_ZIP"
fi

cp -f "$FFMPEG_CACHE" "$DIST_WIN/ffmpeg.exe"

echo "==> [3/4] Preparando Inno Setup 6..."
ISCC_CMD=()
if command -v iscc >/dev/null 2>&1; then
    ISCC_CMD=(iscc)
else
    if ! command -v wine >/dev/null 2>&1; then
        echo "Error: se requiere 'wine' (o 'iscc' nativo) para compilar el instalador Windows desde Linux."
        echo "Instálalo en Arch Linux con: sudo pacman -S --needed wine"
        exit 1
    fi

    if [[ ! -f "$INNO_DIR/ISCC.exe" ]]; then
        INNO_SETUP_EXE="$CACHE_DIR/innosetup.exe"
        echo "    Descargando Inno Setup 6..."
        curl -fL --retry 3 --connect-timeout 20 "$INNO_URL" -o "$INNO_SETUP_EXE"

        mkdir -p "$INNO_DIR" "$WINE_PREFIX"
        WINE_XDG="${XDG_RUNTIME_DIR:-/tmp/sharedesk-wine-runtime}"
        mkdir -p "$WINE_XDG"
        chmod 700 "$WINE_XDG" 2>/dev/null || true

        if command -v innoextract >/dev/null 2>&1; then
            echo "    Extrayendo Inno Setup 6 con innoextract..."
            INNO_TMP="$CACHE_DIR/inno-extract"
            rm -rf "$INNO_TMP"
            innoextract -d "$INNO_TMP" "$INNO_SETUP_EXE" >/dev/null
            cp -rf "$INNO_TMP/app/." "$INNO_DIR/"
            rm -rf "$INNO_TMP"
        else
            INNO_WIN_DIR="Z:$(printf '%s' "$INNO_DIR" | tr '/' '\\')"
            echo "    Instalando Inno Setup 6 en caché local ($INNO_DIR)..."
            XDG_RUNTIME_DIR="$WINE_XDG" WINEDEBUG=-all WINEPREFIX="$WINE_PREFIX" wineboot --init || true
            XDG_RUNTIME_DIR="$WINE_XDG" WINEPREFIX="$WINE_PREFIX" wineserver -w || true
            XDG_RUNTIME_DIR="$WINE_XDG" WINEDEBUG=-all WINEPREFIX="$WINE_PREFIX" wine "$INNO_SETUP_EXE" \
                /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- /CURRENTUSER \
                /NOICONS "/DIR=$INNO_WIN_DIR" || true
        fi
        rm -f "$INNO_SETUP_EXE"

        if [[ ! -f "$INNO_DIR/ISCC.exe" ]]; then
            echo "Error: no se pudo extraer ISCC.exe en $INNO_DIR"
            echo "Consejo: en sesiones Linux sin servidor gráfico instala 'innoextract' (sudo pacman -S innoextract)."
            exit 1
        fi
    fi

    WINE_XDG="${XDG_RUNTIME_DIR:-/tmp/sharedesk-wine-runtime}"
    mkdir -p "$WINE_XDG"
    chmod 700 "$WINE_XDG" 2>/dev/null || true
    ISCC_CMD=(env "XDG_RUNTIME_DIR=$WINE_XDG" WINEDEBUG=-all "WINEPREFIX=$WINE_PREFIX" wine "$INNO_DIR/ISCC.exe")
fi

echo "==> [4/4] Generando instalador dist/ShareDesk-Setup-${VERSION}-x64.exe..."
"${ISCC_CMD[@]}" "/DAppVersion=${VERSION}" "packaging/windows/sharedesk.iss"

OUT_EXE="$ROOT_DIR/dist/ShareDesk-Setup-${VERSION}-x64.exe"
if [[ ! -f "$OUT_EXE" ]]; then
    echo "Error: no se generó el instalador esperado en $OUT_EXE"
    exit 1
fi

echo ""
echo "Instalador todo-en-uno generado correctamente:"
ls -lh "$OUT_EXE"
sha256sum "$OUT_EXE"
