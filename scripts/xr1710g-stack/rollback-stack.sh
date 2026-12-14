#!/bin/sh
# XR1710G Overlay Stack Safe Rollback Script
# Stops stack daemons, cleans TC/eBPF dae hooks, restores pre-deploy /etc/config snapshot,
# and preserves Wi-Fi/LAN SSH management access.

set -eu

BACKUP_DIR="/etc/xr1710g-stack-backup"

log() {
	printf '[xr1710g-rollback] %s\n' "$1"
}

for svc in dae easytier tailscale smartdns lucky banip; do
	if [ -x "/etc/init.d/$svc" ]; then
		log "Stopping and disabling $svc..."
		"/etc/init.d/$svc" stop 2>/dev/null || true
		"/etc/init.d/$svc" disable 2>/dev/null || true
	fi
done

# Ensure no stray dae0 veth or TC hooks linger after dae stop
if command -v ip >/dev/null 2>&1; then
	ip link show dae0 >/dev/null 2>&1 && ip link del dae0 2>/dev/null || true
fi

if [ -d "$BACKUP_DIR/config" ]; then
	log "Restoring /etc/config from $BACKUP_DIR/config..."
	cp -a "$BACKUP_DIR/config/." /etc/config/
fi

if [ -f "$BACKUP_DIR/sysupgrade.conf.orig" ]; then
	cp -a "$BACKUP_DIR/sysupgrade.conf.orig" /etc/sysupgrade.conf
fi

log "Reloading firewall and dnsmasq..."
/etc/init.d/firewall restart 2>/dev/null || true
/etc/init.d/dnsmasq restart 2>/dev/null || true

log "Rollback complete. Verify LAN/Wi-Fi connectivity and PPE offload with bench-ppe-offload.sh."
