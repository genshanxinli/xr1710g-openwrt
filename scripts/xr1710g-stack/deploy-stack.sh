#!/bin/sh
# XR1710G High-Performance Overlay Stack Deployer
# Stack: dae + WireGuard + EasyTier + Tailscale + SmartDNS + Lucky + banIP
# Design: Preserves AN7581 NPU/PPE hardware flow offloading and Wi-Fi SSH reachability.
#
# Usage (run on router after copying scripts/xr1710g-stack/ to /tmp/xr1710g-stack):
#   sh /tmp/xr1710g-stack/deploy-stack.sh [--only dae|wireguard|easytier|tailscale|smartdns|lucky|banip|all]

set -eu

SCRIPT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
CFG_DIR="$SCRIPT_DIR/configs"
BACKUP_DIR="/etc/xr1710g-stack-backup"
TARGET="all"

while [ $# -gt 0 ]; do
	case "$1" in
		--only)
			shift
			TARGET="${1:-all}"
			;;
		-h|--help)
			printf 'Usage: %s [--only dae|wireguard|easytier|tailscale|smartdns|lucky|banip|all]\n' "$0"
			exit 0
			;;
		*)
			printf 'Unknown argument: %s\n' "$1" >&2
			exit 1
			;;
	esac
	shift
done

log() {
	printf '[xr1710g-stack] %s\n' "$1"
}

snapshot_configs() {
	if [ ! -d "$BACKUP_DIR/config" ]; then
		log "Creating pre-deploy /etc/config snapshot at $BACKUP_DIR/config"
		mkdir -p "$BACKUP_DIR"
		cp -a /etc/config "$BACKUP_DIR/config"
		if [ -f /etc/sysupgrade.conf ]; then
			cp -a /etc/sysupgrade.conf "$BACKUP_DIR/sysupgrade.conf.orig"
		fi
	fi
}

update_sysupgrade_conf() {
	if [ ! -f "$CFG_DIR/sysupgrade.conf.append" ]; then
		return 0
	fi
	touch /etc/sysupgrade.conf
	while IFS= read -r line; do
		case "$line" in
			''|\#*) continue ;;
		esac
		if ! grep -Fxq "$line" /etc/sysupgrade.conf; then
			printf '%s\n' "$line" >> /etc/sysupgrade.conf
		fi
	done < "$CFG_DIR/sysupgrade.conf.append"
	log "Updated /etc/sysupgrade.conf persistence entries."
}

pkg_install() {
	if command -v apk >/dev/null 2>&1; then
		apk add "$@"
	elif command -v opkg >/dev/null 2>&1; then
		opkg install "$@"
	else
		log "ERROR: Neither apk nor opkg found."
		return 1
	fi
}

pkg_update() {
	if command -v apk >/dev/null 2>&1; then
		apk update
	elif command -v opkg >/dev/null 2>&1; then
		opkg update
	fi
}

install_dae() {
	log "Deploying dae (eBPF transparent proxy, PPE-preserving)..."
	if command -v apk >/dev/null 2>&1; then
		mkdir -p /etc/apk/keys /etc/apk/repositories.d
		if [ ! -f /etc/apk/keys/daeuniverse.pem ]; then
			wget -qO /etc/apk/keys/daeuniverse.pem https://openwrt.daeuniverse.org/public-key.pem || \
				log "WARN: Failed to download daeuniverse public-key.pem; check internet access."
		fi
		if [ -r /etc/openwrt_release ]; then
			. /etc/openwrt_release
			ARCH_PKG="${DISTRIB_ARCH:-aarch64_cortex-a53}"
			cat > /etc/apk/repositories.d/daeuniverse.list <<EOF
@daeuniverse https://openwrt.daeuniverse.org/25.12/packages/${ARCH_PKG}/packages.adb
EOF
		fi
		apk update || true
		apk add dae@daeuniverse luci-app-dae@daeuniverse v2ray-geoip v2ray-geosite || \
			log "WARN: apk add dae failed (check kernel BTF / feed reachability)."
	fi

	mkdir -p /etc/dae
	if [ ! -f /etc/dae/config.dae ] && [ -f "$CFG_DIR/dae/config.dae.template" ]; then
		cp "$CFG_DIR/dae/config.dae.template" /etc/dae/config.dae
		chmod 600 /etc/dae/config.dae
		log "Installed PPE-safe /etc/dae/config.dae template (chmod 600)."
	fi

	# Keep dae disabled until user inserts subscription & verifies BTF (Wi-Fi SSH safety!)
	if command -v uci >/dev/null 2>&1 && [ -f /etc/config/dae ]; then
		uci set dae.config.enabled='0'
		uci set dae.config.config_file='/etc/dae/config.dae'
		uci commit dae
	fi

	if command -v dae >/dev/null 2>&1 && [ -f /etc/dae/config.dae ]; then
		dae validate -c /etc/dae/config.dae || log "WARN: dae validate reported missing assets or subscription."
	fi
	log "dae installed in SAFE mode (enabled=0). Edit /etc/dae/config.dae, verify BTF, then start."
}

install_wireguard() {
	log "Verifying native kernel WireGuard..."
	pkg_install kmod-wireguard wireguard-tools luci-proto-wireguard || \
		log "WARN: WireGuard packages already built-in or feed unavailable."
}

install_easytier() {
	log "Deploying EasyTier (Rust Mesh VPN)..."
	mkdir -p /etc/easytier
	if [ ! -f /etc/easytier/config.toml ] && [ -f "$CFG_DIR/easytier/config.toml.template" ]; then
		cp "$CFG_DIR/easytier/config.toml.template" /etc/easytier/config.toml
		chmod 600 /etc/easytier/config.toml
	fi

	if [ ! -x /usr/bin/easytier-core ]; then
		log "Fetching latest EasyTier aarch64 release..."
		ET_URL="https://github.com/EasyTier/EasyTier/releases/latest/download/easytier-linux-aarch64.zip"
		TMP_ET="/tmp/easytier-dl"
		mkdir -p "$TMP_ET"
		if wget -qO "$TMP_ET/easytier.zip" "$ET_URL" && command -v unzip >/dev/null 2>&1; then
			unzip -qo "$TMP_ET/easytier.zip" -d "$TMP_ET"
			find "$TMP_ET" -name easytier-core -exec cp {} /usr/bin/easytier-core \;
			find "$TMP_ET" -name easytier-cli -exec cp {} /usr/bin/easytier-cli \;
			chmod +x /usr/bin/easytier-core /usr/bin/easytier-cli 2>/dev/null || true
		else
			log "WARN: Could not auto-download/unzip EasyTier; place easytier-core in /usr/bin/."
		fi
		rm -rf "$TMP_ET"
	fi

	cat > /etc/init.d/easytier <<'EOF'
#!/bin/sh /etc/rc.common
START=95
STOP=10
USE_PROCD=1

start_service() {
	[ -x /usr/bin/easytier-core ] || return 0
	[ -f /etc/easytier/config.toml ] || return 0
	grep -q 'replace-with-your-mesh-name' /etc/easytier/config.toml && return 0

	procd_open_instance
	procd_set_param command /usr/bin/easytier-core -c /etc/easytier/config.toml
	procd_set_param respawn 3600 5 5
	procd_set_param stdout 1
	procd_set_param stderr 1
	procd_close_instance
}
EOF
	chmod +x /etc/init.d/easytier
	/etc/init.d/easytier enable || true
	log "EasyTier ready. Edit /etc/easytier/config.toml then run /etc/init.d/easytier start."
}

install_tailscale() {
	log "Deploying Tailscale (PPE/fw4 coexistence mode)..."
	pkg_install tailscale || log "WARN: tailscale package install failed; check OpenWrt packages feed."
	mkdir -p /etc/tailscale
	if command -v uci >/dev/null 2>&1 && [ -f /etc/config/tailscale ]; then
		uci set tailscale.settings.state_file='/etc/tailscale/tailscaled.state'
		uci commit tailscale
	fi
	log "Tailscale installed. Recommended login command to preserve fw4 flowtable & dae:"
	log "  tailscale up --advertise-routes=192.168.111.0/24 --accept-dns=false --netfilter-mode=nodivert"
}

install_smartdns() {
	log "Deploying SmartDNS (C-based, memory-only cache, port 5353)..."
	pkg_install smartdns luci-app-smartdns || log "WARN: smartdns install failed."
	mkdir -p /etc/smartdns
	if [ -f "$CFG_DIR/smartdns/smartdns.conf.template" ]; then
		cp "$CFG_DIR/smartdns/smartdns.conf.template" /etc/smartdns/smartdns.conf
	fi
	if [ -x /etc/init.d/smartdns ]; then
		/etc/init.d/smartdns enable || true
		/etc/init.d/smartdns restart || true
	fi
}

install_lucky() {
	log "Deploying Lucky (DDNS + STUN + SSL + reverse proxy)..."
	mkdir -p /etc/config/lucky.daji
	if [ ! -x /usr/bin/lucky ]; then
		LUCKY_VER="2.26.1"
		LUCKY_URL="https://github.com/gdy666/lucky/releases/download/v${LUCKY_VER}/lucky_${LUCKY_VER}_Linux_arm64.tar.gz"
		TMP_LK="/tmp/lucky-dl"
		mkdir -p "$TMP_LK"
		if wget -qO "$TMP_LK/lucky.tar.gz" "$LUCKY_URL"; then
			tar -xzf "$TMP_LK/lucky.tar.gz" -C "$TMP_LK"
			find "$TMP_LK" -name lucky -type f -exec cp {} /usr/bin/lucky \;
			chmod +x /usr/bin/lucky 2>/dev/null || true
		else
			log "WARN: Could not download Lucky v${LUCKY_VER}; place arm64 binary in /usr/bin/lucky."
		fi
		rm -rf "$TMP_LK"
	fi

	cat > /etc/init.d/lucky <<'EOF'
#!/bin/sh /etc/rc.common
START=96
STOP=10
USE_PROCD=1

start_service() {
	[ -x /usr/bin/lucky ] || return 0
	mkdir -p /etc/config/lucky.daji
	procd_open_instance
	procd_set_param command /usr/bin/lucky -cd /etc/config/lucky.daji
	procd_set_param respawn 3600 5 5
	procd_set_param stdout 1
	procd_set_param stderr 1
	procd_close_instance
}
EOF
	chmod +x /etc/init.d/lucky
	/etc/init.d/lucky enable || true
	log "Lucky installed (default Web UI port 16601 on LAN). Start with /etc/init.d/lucky start."
}

install_banip() {
	log "Deploying banIP (pure nftables Set blocking, zero PPE penalty)..."
	pkg_install banip luci-app-banip || log "WARN: banip install failed."
	if command -v uci >/dev/null 2>&1 && [ -f /etc/config/banip ]; then
		uci set banip.global.ban_enabled='1'
		uci set banip.global.ban_nftpriority='-100'
		uci commit banip
	fi
	if [ -x /etc/init.d/banip ]; then
		/etc/init.d/banip enable || true
	fi
}

snapshot_configs
pkg_update || true

case "$TARGET" in
	all)
		install_wireguard
		install_smartdns
		install_banip
		install_lucky
		install_easytier
		install_tailscale
		install_dae
		;;
	dae) install_dae ;;
	wireguard) install_wireguard ;;
	easytier) install_easytier ;;
	tailscale) install_tailscale ;;
	smartdns) install_smartdns ;;
	lucky) install_lucky ;;
	banip) install_banip ;;
	*)
		log "ERROR: Unknown target '$TARGET'"
		exit 1
		;;
esac

update_sysupgrade_conf
log "Deployment finished safely. Run bench-ppe-offload.sh to verify AN7581 PPE/NPU offload."
