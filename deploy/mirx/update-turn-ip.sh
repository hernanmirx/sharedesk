#!/usr/bin/env bash
# Actualiza automáticamente la IP pública dinámica en /etc/turnserver/turnserver.conf
# y reinicia coturn solo si cambió (evita fallos "ICE: failed" desde 4G cuando el ISP rota la IP).
# Uso en cron o systemd timer cada 10 min:
#   sudo /ruta/a/update-turn-ip.sh 192.168.1.59

set -euo pipefail

LAN_IP="${1:-192.168.1.59}"
CONF="/etc/turnserver/turnserver.conf"

PUB_IP="$(curl -4 -fsSL --max-time 8 https://api.ipify.org || curl -4 -fsSL --max-time 8 https://ifconfig.me)"
if [[ ! "$PUB_IP" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "No se pudo obtener una IPv4 pública válida." >&2
    exit 1
fi

EXPECTED="external-ip=${PUB_IP}/${LAN_IP}"
if grep -q "^${EXPECTED}$" "$CONF"; then
    exit 0
fi

sed -i -E "s|^external-ip=.*|${EXPECTED}|" "$CONF"
systemctl restart coturn
echo "coturn actualizado a ${EXPECTED} y reiniciado."

