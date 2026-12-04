# =============================================================================
# Reglas MikroTik RouterOS para https://sharedesk.mirx.com.ar
# Ajusta 192.168.1.59 si la IP fija LAN de tu servidor casero es otra.
# =============================================================================

# 1. (Solo si tu IP pública es dinámica) Activar DDNS gratuito de MikroTik:
#    Luego ejecuta `/ip cloud print` para ver tu `dns-name` (ej. xxxxx.sn.mynetname.net)
#    y crea un registro CNAME en Hostinger: sharedesk -> xxxxx.sn.mynetname.net
/ip cloud set ddns-enabled=yes

# 2. Port Forwarding (dst-nat) hacia tu servidor casero Linux
/ip firewall nat
add chain=dstnat in-interface-list=WAN protocol=tcp dst-port=80,443 \
    action=dst-nat to-addresses=192.168.1.59 comment="ShareDesk Caddy HTTPS/WSS"
add chain=dstnat in-interface-list=WAN protocol=udp dst-port=3478,49152-49252 \
    action=dst-nat to-addresses=192.168.1.59 comment="ShareDesk coturn STUN/TURN UDP"
add chain=dstnat in-interface-list=WAN protocol=tcp dst-port=3478 \
    action=dst-nat to-addresses=192.168.1.59 comment="ShareDesk coturn TURN TCP"

# 3. DNS estático interno: permite que las PCs DENTRO de tu casa usen
#    https://sharedesk.mirx.com.ar conectando directo por LAN sin Hairpin NAT
/ip dns static
add name=sharedesk.mirx.com.ar address=192.168.1.59 comment="ShareDesk LAN directo"

