#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Read-only XR1710G dual-repo .config drift / closed-firmware fallback checker.
#
# Checks that the main `xr1710g-openwrt` tree selects the ZeroOS-NPU-rs firmware
# provider (never the closed `airoha-en7581-mt7996-npu-firmware` package) and
# the Rust control-plane stack, and classifies every .config difference against
# the experimental `xr1710g-npu-moonshot` tree.
#
# This script NEVER writes to either repository. It only reads:
#   <repo>/.config
#   <repo>/target/linux/airoha/image/an7581.mk
#   <repo>/package/firmware/zeroos-npu-firmware/Makefile
#
# Usage:
#   verify-xr1710g-dotconfig.sh [--moonshot DIR] [--openwrt DIR] [--strict-diff] [--strict-openwrt]
#
# Exit status:
#   0 = moonshot (main repo) critical invariants all PASS (sibling openwrt drift
#       is reported as EXTERNAL / 待用户协调 unless --strict-openwrt is set);
#   1 = moonshot critical invariant FAIL (or sibling drift under --strict-openwrt);
#   2 = usage / missing file error.

set -u

MOONSHOT="${MOONSHOT_REPO:-/home/lishujun/projects/xr1710g-npu-moonshot}"
OPENWRT="${OPENWRT_REPO:-/home/lishujun/projects/xr1710g-openwrt}"
STRICT_DIFF=0
STRICT_OPENWRT=0

usage() {
	sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
	case "$1" in
	--moonshot)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		MOONSHOT=$2; shift 2 ;;
	--openwrt)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		OPENWRT=$2; shift 2 ;;
	--strict-diff)
		STRICT_DIFF=1; shift ;;
	--strict-openwrt)
		STRICT_OPENWRT=1; shift ;;
	-h|--help)
		usage; exit 0 ;;
	*)
		echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
	esac
done

MOONSHOT_FAIL=0
OPENWRT_DRIFT=0
WARN=0
pass() { printf '  [PASS] %s\n' "$*"; }
fail() { printf '  [FAIL] %s\n' "$*"; MOONSHOT_FAIL=$((MOONSHOT_FAIL + 1)); }
ext_drift() {
	if [ "$STRICT_OPENWRT" -eq 1 ]; then
		printf '  [FAIL/EXTERNAL] %s\n' "$*"
	else
		printf '  [EXTERNAL] %s\n' "$*"
	fi
	OPENWRT_DRIFT=$((OPENWRT_DRIFT + 1))
}
warn() { printf '  [WARN] %s\n' "$*"; WARN=$((WARN + 1)); }
info() { printf '  [INFO] %s\n' "$*"; }

for repo in "$MOONSHOT" "$OPENWRT"; do
	if [ ! -f "$repo/.config" ]; then
		echo "missing $repo/.config (set --moonshot/--openwrt)" >&2
		exit 2
	fi
done
[ -d "$OPENWRT/target/linux/airoha/image" ] || [ -d "$OPENWRT/target/linux" ] || {
	echo "not an OpenWrt tree: $OPENWRT" >&2; exit 2; }

# cfg_get <file> <key>: prints y/m/n (n == explicit "is not set"), "unset", or value.
# Later lines win, matching Kconfig last-assignment semantics (a defconfig
# fragment appended to .config overrides the earlier selection).
cfg_get() {
	awk -v k="$2" '
		$0 == "# " k " is not set" { val="n"; found=1; next }
		index($0, k "=") == 1 { val=substr($0, length(k) + 2); found=1; next }
		END { if (found) print val; else print "unset" }
	' "$1"
}

# Critical keys that must hold in BOTH trees. "n" requires an explicit
# "# CONFIG_... is not set" line so Kconfig defaults (DEFAULT_<pkg>) can never
# silently re-select the closed firmware package.
CRITICAL_KEYS=(
	"CONFIG_RUST_TOOLCHAINOPTS=y"
	"CONFIG_RUST_TOOLCHAIN_HOST=y"
	"CONFIG_RUST_PREFER_DYNAMIC=y"
	"CONFIG_RUST_PANIC_IMMEDIATE_ABORT=y"
	"CONFIG_KERNEL_RUST=y"
	"CONFIG_BUILD_BINDGEN=y"
	"CONFIG_USE_CBINDGEN=y"
	"CONFIG_USE_CORROSION=y"
	"CONFIG_USE_RUST_HOST=y"
	"CONFIG_USE_RUST_TOOLCHAIN=y"
	"CONFIG_PACKAGE_airoha-en7581-mt7996-zeroos-npu-firmware=y"
	"CONFIG_PACKAGE_airoha-en7581-mt7996-npu-firmware=n"
	"CONFIG_PACKAGE_airoha-en7581-mt7996-clanker-npu-firmware=n"
	"CONFIG_ZEROOS_NPU_NPUTX0=n"
	"CONFIG_PACKAGE_kmod-airoha-npu=y"
	"CONFIG_PACKAGE_kmod-airoha-npu-ctl-rust=y"
	"CONFIG_PACKAGE_xr-box=y"
	"CONFIG_PACKAGE_xr-cgroup2=y"
	"CONFIG_PACKAGE_xr1710g-flow-classifier=y"
	"CONFIG_KERNEL_SWAP=n"
	"CONFIG_KERNEL_ARM64_BRBE=n"
	"CONFIG_KERNEL_XDP_SOCKETS=y"
	"CONFIG_PACKAGE_kmod-airoha-eth=y"
	"CONFIG_PACKAGE_kmod-dsa-mt7530-mmio=y"
	"CONFIG_PACKAGE_kmod-ipsec=y"
	"CONFIG_PACKAGE_kmod-ipsec4=y"
	"CONFIG_PACKAGE_kmod-ipsec4-offload=y"
)

check_critical() { # <repo> <label> <mode: main|external>
	local repo=$1 label=$2 mode=$3 spec key want got
	for spec in "${CRITICAL_KEYS[@]}"; do
		key=${spec%=*}
		want=${spec##*=}
		got=$(cfg_get "$repo/.config" "$key")
		if [ "$got" = "$want" ]; then
			pass "$label: $key=$got"
		elif [ "$mode" = "external" ]; then
			ext_drift "$label (sibling read-only): $key expected '$want' but found '$got'"
		else
			fail "$label: $key expected '$want' but found '$got'"
		fi
	done
}

echo "== 1. Critical selection invariants (ZeroOS-NPU-rs provider + Rust stack) =="
check_critical "$MOONSHOT" "moonshot" "main"
check_critical "$OPENWRT" "openwrt" "external"

echo
echo "== 2. Device-package / PROVIDES resolution (closed firmware fallback guard) =="
for repo in "$MOONSHOT" "$OPENWRT"; do
	label=$(basename "$repo")
	mode="main"
	[ "$repo" = "$OPENWRT" ] && mode="external"
	mk="$repo/target/linux/airoha/image/an7581.mk"
	zk="$repo/package/firmware/zeroos-npu-firmware/Makefile"
	if [ -f "$mk" ]; then
		block=$(awk '/^define Device\/gemtek_xr1710g-ubi/{f=1} f{print} f&&/^endef/{exit}' "$mk")
		if printf '%s\n' "$block" | grep -q 'airoha-en7581-mt7996-npu-firmware'; then
			pass "$label: an7581.mk xr1710g device requests provider capability airoha-en7581-mt7996-npu-firmware"
		elif [ "$mode" = "external" ]; then
			ext_drift "$label: an7581.mk xr1710g device no longer requests the NPU firmware provider"
		else
			fail "$label: an7581.mk xr1710g device no longer requests the NPU firmware provider"
		fi
		if printf '%s\n' "$block" | grep -q 'airoha-en7581-mt7996-zeroos-npu-firmware'; then
			warn "$label: an7581.mk hardcodes zeroos package name; capability name is preferable"
		else
			pass "$label: an7581.mk references capability name, not a hardcoded provider"
		fi
	else
		if [ "$mode" = "external" ]; then ext_drift "$label: missing $mk"; else fail "$label: missing $mk"; fi
	fi
	if [ -f "$zk" ]; then
		if grep -q '^  PROVIDES:=.*airoha-en7581-mt7996-npu-firmware' "$zk"; then
			pass "$label: zeroos-npu-firmware PROVIDES airoha-en7581-mt7996-npu-firmware"
		elif [ "$mode" = "external" ]; then
			ext_drift "$label: zeroos-npu-firmware lost its PROVIDES declaration"
		else
			fail "$label: zeroos-npu-firmware lost its PROVIDES declaration"
		fi
		if grep -q '^  CONFLICTS:=.*airoha-en7581-mt7996-npu-firmware' "$zk" && \
		   grep -q '^  CONFLICTS:=.*airoha-en7581-mt7996-clanker-npu-firmware' "$zk"; then
			pass "$label: zeroos-npu-firmware CONFLICTS with closed + clanker firmware"
		elif [ "$mode" = "external" ]; then
			ext_drift "$label: zeroos-npu-firmware CONFLICTS guard missing"
		else
			fail "$label: zeroos-npu-firmware CONFLICTS guard missing"
		fi
	else
		if [ "$mode" = "external" ]; then ext_drift "$label: missing $zk"; else fail "$label: missing $zk"; fi
	fi
	# The capability default must resolve to the selected provider, never to a
	# selected closed package (the explicit n above already guarantees that).
	def=$(cfg_get "$repo/.config" "CONFIG_DEFAULT_airoha-en7581-mt7996-npu-firmware")
	closed=$(cfg_get "$repo/.config" "CONFIG_PACKAGE_airoha-en7581-mt7996-npu-firmware")
	if [ "$def" = "y" ] && [ "$closed" = "n" ]; then
		pass "$label: DEFAULT_airoha-en7581-mt7996-npu-firmware=y resolves to ZeroOS provider (closed package explicitly unset)"
	elif [ "$def" = "y" ] && [ "$closed" = "y" ]; then
		if [ "$mode" = "external" ]; then
			ext_drift "$label: closed firmware package is explicitly selected together with DEFAULT=y"
		else
			fail "$label: closed firmware package is explicitly selected together with DEFAULT=y"
		fi
	else
		info "$label: DEFAULT_airoha-en7581-mt7996-npu-firmware=$def closed=$closed"
	fi
done

echo
echo "== 3. Full .config difference classification (moonshot vs openwrt) =="

declare -A MCFG OCFG
load_cfg() { # <file> <assoc-name>
	local file=$1
	local -n map=$2
	local line key val
	while IFS= read -r line; do
		case "$line" in
		"# CONFIG_"*" is not set")
			key=${line#\# }
			key=${key% is not set}
			map[$key]=n ;;
		CONFIG_*"="*)
			key=${line%%=*}
			val=${line#*=}
			map[$key]=$val ;;
		esac
	done < "$file"
}
load_cfg "$MOONSHOT/.config" MCFG
load_cfg "$OPENWRT/.config" OCFG

# Keys known to differ only because the two trees carry different feeds /
# optional packages or y-vs-m policy. Critical keys are checked above and are
# never allowed to differ silently.
is_allowed_diff() {
	case "$1" in
	CONFIG_PACKAGE_libatomic|CONFIG_PACKAGE_libiperf3|CONFIG_PACKAGE_ip-full|\
	CONFIG_PACKAGE_iperf3|CONFIG_PACKAGE_kmod-xr1710g-silicon-probe|\
	CONFIG_PACKAGE_kmod-xr1710g-silicon-probe-rust|CONFIG_PACKAGE_kmod-phy-ax88796b-rust|\
	CONFIG_PACKAGE_npu-moonshot|CONFIG_PACKAGE_libstd-rust|CONFIG_PACKAGE_rust|\
	CONFIG_PACKAGE_luci-app-clamav|CONFIG_PACKAGE_clamav|CONFIG_PACKAGE_freshclam|\
	CONFIG_PACKAGE_aardvark-dns|CONFIG_PACKAGE_netavark|CONFIG_PACKAGE_arp-whisper|\
	CONFIG_PACKAGE_eza|CONFIG_PACKAGE_librespeed-cli-rust|CONFIG_PACKAGE_lsd|\
	CONFIG_PACKAGE_podman|CONFIG_PACKAGE_procs|CONFIG_PACKAGE_ripgrep|\
	CONFIG_PACKAGE_yggdrasil-jumper|CONFIG_RUST_TOOLCHAIN_BUILD|\
	CONFIG_RUST_TOOLCHAIN_HOST_PATH|CONFIG_RUST_TOOLCHAIN_NONE|\
	CONFIG_RUST_TOOLCHAIN_PREBUILT|CONFIG_PACKAGE_kmod-nft-xfrm|\
	CONFIG_PACKAGE_kmod-wireguard|CONFIG_PACKAGE_kmod-xfrm-interface|\
	CONFIG_PACKAGE_kmod-crypto-acompress|CONFIG_PACKAGE_kmod-crypto-cbc|\
	CONFIG_PACKAGE_kmod-crypto-deflate|CONFIG_PACKAGE_kmod-crypto-echainiv|\
	CONFIG_PACKAGE_kmod-ipsec6-offload|CONFIG_PACKAGE_kmod-iptunnel4|\
	CONFIG_PACKAGE_kmod-lib-zlib-deflate|CONFIG_PACKAGE_kmod-lib-zlib-inflate|\
	CONFIG_PACKAGE_kmod-xdp-sockets-diag|CONFIG_PACKAGE_kmod-crypto-hw-eip93)
		return 0 ;;
	esac
	return 1
}

is_critical_key() {
	local k=$1 spec
	for spec in "${CRITICAL_KEYS[@]}"; do
		[ "${spec%=*}" = "$k" ] && return 0
	done
	return 1
}

# Union of keys, sorted, so output is stable.
mapfile -t ALLKEYS < <(
	{ printf '%s\n' "${!MCFG[@]}"; printf '%s\n' "${!OCFG[@]}"; } | sort -u
)

diff_count=0
unexpected=0
for key in "${ALLKEYS[@]}"; do
	mv=${MCFG[$key]-unset}
	ov=${OCFG[$key]-unset}
	[ "$mv" = "$ov" ] && continue
	diff_count=$((diff_count + 1))
	if is_critical_key "$key"; then
		ext_drift "critical drift: $key moonshot=$mv openwrt=$ov"
	elif is_allowed_diff "$key"; then
		info "expected feed/policy drift: $key moonshot=$mv openwrt=$ov"
	else
		unexpected=$((unexpected + 1))
		if [ "$STRICT_DIFF" -eq 1 ]; then
			ext_drift "unlisted config drift: $key moonshot=$mv openwrt=$ov"
		else
			warn "unlisted config drift: $key moonshot=$mv openwrt=$ov"
		fi
	fi
done
echo "  differing keys: $diff_count (unlisted: $unexpected)"

echo
echo "== 4. Summary =="
if [ "$MOONSHOT_FAIL" -eq 0 ]; then
	echo "  MOONSHOT (main repo): PASS (${#CRITICAL_KEYS[@]}/${#CRITICAL_KEYS[@]} critical keys + PROVIDES/CONFLICTS verified)"
else
	echo "  MOONSHOT (main repo): FAIL ($MOONSHOT_FAIL critical failure(s))"
fi
if [ "$OPENWRT_DRIFT" -eq 0 ]; then
	echo "  OPENWRT  (sibling):   PASS (0 critical drift vs moonshot)"
else
	echo "  OPENWRT  (sibling):   EXTERNAL/待用户协调 ($OPENWRT_DRIFT critical/strict drift finding(s); sibling repo is read-only — apply docs/npu-moonshot/rust-v4/xr1710g-rust-v4.defconfig.fragment + make defconfig when coordinating sync)"
fi

echo
if [ "$MOONSHOT_FAIL" -ne 0 ]; then
	echo "RESULT: FAIL — xr1710g-npu-moonshot failed critical ZeroOS-NPU-rs / Rust control-plane invariants."
	exit 1
fi
if [ "$STRICT_OPENWRT" -eq 1 ] && [ "$OPENWRT_DRIFT" -ne 0 ]; then
	echo "RESULT: FAIL (--strict-openwrt) — sibling xr1710g-openwrt has $OPENWRT_DRIFT unresolved drift item(s)."
	exit 1
fi
if [ "$OPENWRT_DRIFT" -ne 0 ]; then
	echo "RESULT: PASS (moonshot) / EXTERNAL (openwrt sibling drift=$OPENWRT_DRIFT, 待用户协调)"
else
	echo "RESULT: PASS — both trees select the ZeroOS-NPU-rs firmware provider and Rust control plane; openwrt cannot silently fall back to closed firmware."
fi
[ "$WARN" -eq 0 ] || echo "NOTE: $WARN warning(s); re-run with --strict-openwrt --strict-diff after coordinating sibling sync."
exit 0
