#!/usr/bin/env bash
# Configura captura DRM/KMS dedicada + /dev/uinput en Linux (Wayland KDE/GNOME y X11)
# para ver e interactuar con la pantalla de bloqueo REAL del sistema operativo sin modificar /usr/bin/ffmpeg global.
# Uso:
#   sudo ./scripts/enable-linux-lockscreen.sh

set -euo pipefail

if [ "$(id -u)" -ne 0 ]; then
    echo "Ejecutando con sudo..."
    exec sudo "$0" "$@"
fi

TARGET_USER="${SUDO_USER:-${USER:-}}"
FFMPEG_BIN="$(command -v ffmpeg || true)"
if [ -z "$FFMPEG_BIN" ]; then
    echo "Error: ffmpeg no está instalado en el PATH." >&2
    exit 1
fi
if ! command -v setcap >/dev/null 2>&1; then
    echo "Error: setcap (libcap) no está instalado." >&2
    exit 1
fi

install -d -m 0755 /usr/local/lib/sharedesk
cp -f "$FFMPEG_BIN" /usr/local/lib/sharedesk/ffmpeg-kms
if getent group video >/dev/null 2>&1; then
    chown root:video /usr/local/lib/sharedesk/ffmpeg-kms
    chmod 0750 /usr/local/lib/sharedesk/ffmpeg-kms
else
    chmod 0755 /usr/local/lib/sharedesk/ffmpeg-kms
fi
setcap cap_sys_admin+ep /usr/local/lib/sharedesk/ffmpeg-kms

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [ -f "$ROOT_DIR/packaging/linux/99-sharedesk-uinput.rules" ]; then
    cp -f "$ROOT_DIR/packaging/linux/99-sharedesk-uinput.rules" /etc/udev/rules.d/99-sharedesk-uinput.rules
    udevadm control --reload-rules || true
    udevadm trigger || true
fi

if [ -n "$TARGET_USER" ] && [ "$TARGET_USER" != "root" ]; then
    getent group input >/dev/null 2>&1 && usermod -aG input "$TARGET_USER" || true
    getent group video >/dev/null 2>&1 && usermod -aG video "$TARGET_USER" || true
fi

echo "Listo: captura de pantalla de bloqueo REAL (Linux KMS) y /dev/uinput habilitados en /usr/local/lib/sharedesk/ffmpeg-kms."

