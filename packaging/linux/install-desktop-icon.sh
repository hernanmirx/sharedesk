#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
APP_DIR="${HOME}/.local/share/applications"

mkdir -p "$ICON_DIR" "$APP_DIR"
cp "$SCRIPT_DIR/sharedesk.png" "$ICON_DIR/sharedesk.png"
cp "$SCRIPT_DIR/sharedesk.desktop" "$APP_DIR/sharedesk.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" || true
fi

echo "Ícono y lanzador de ShareDesk instalados en $APP_DIR y $ICON_DIR"

