#!/usr/bin/env bash
set -euo pipefail

if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
    echo "Error: falta el compilador cruzado MinGW-w64 (x86_64-w64-mingw32-gcc)."
    echo "Instálalo en Arch Linux con:"
    echo "  sudo pacman -S --needed mingw-w64-gcc"
    exit 1
fi

rustup target list --installed | grep -q x86_64-pc-windows-gnu || rustup target add x86_64-pc-windows-gnu

cargo build --release --target x86_64-pc-windows-gnu --bins --offline

mkdir -p dist/windows
cp target/x86_64-pc-windows-gnu/release/sharedesk.exe dist/windows/
cp target/x86_64-pc-windows-gnu/release/sharedesk-server.exe dist/windows/

echo ""
echo "Binarios de Windows generados correctamente en dist/windows/:"
ls -lh dist/windows/

