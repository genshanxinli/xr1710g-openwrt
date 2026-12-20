#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# Offline syntax and behavioural smoke test for the npu-moonshot package.
# Uses only temporary fixtures and fake PATH commands; no hardware, XFRM,
# UCI, nftables, debugfs or router Flash is touched.

set -u

SCRIPT_PATH="$(readlink -f "$0" 2>/dev/null || printf '%s' "$0")"
PKG_DIR=$(CDPATH= cd -- "$(dirname -- "$SCRIPT_PATH")/.." && pwd)
DAE="$PKG_DIR/files/usr/sbin/npu-moonshot-dae-guard"
SOE="$PKG_DIR/files/usr/sbin/npu-moonshot-soe-ipsec"
CTL="$PKG_DIR/files/usr/sbin/npu-moonshot-ctl"
LIB="$PKG_DIR/files/usr/share/npu-moonshot/common.sh"
MAKEFILE="$PKG_DIR/Makefile"
export NPU_MOONSHOT_LIB="$LIB"

# SMOKE_MODE controls whether Mode A [rust-xr-box] runs in addition to the
# shared legacy-shell fixtures:
#   both (default, or auto) = Mode B [legacy-shell] + Mode A [rust-xr-box]
#   legacy                  = Mode B [legacy-shell] only (skip Mode A)
SMOKE_MODE="${SMOKE_MODE:-both}"
case "$SMOKE_MODE" in
both|auto|legacy) ;;
*)
	printf 'smoke: invalid SMOKE_MODE=%s (supported: both, auto, legacy)\n' "$SMOKE_MODE" >&2
	exit 2
	;;
esac
CURRENT_TRACK="legacy-shell"
RUST_PASS=0
RUST_FAIL=0
LEGACY_PASS=0
LEGACY_FAIL=0
RUST_STATUS="skipped"
LEGACY_STATUS="skipped"

BASE=$(mktemp -d "${TMPDIR:-/tmp}/npu-moonshot-smoke.XXXXXX") ||
	{
		printf 'smoke: cannot create temp dir\n' >&2
		exit 1
	}
OUT="$BASE/out"
ERR="$BASE/err"
PASS=0
FAIL=0

cleanup() {
	rm -rf "$BASE"
}
trap cleanup 0 1 2 15

ok() {
	PASS=$((PASS + 1))
	if [ "$CURRENT_TRACK" = "rust-xr-box" ]; then
		RUST_PASS=$((RUST_PASS + 1))
	else
		LEGACY_PASS=$((LEGACY_PASS + 1))
	fi
	printf 'PASS [%s]: %s\n' "$CURRENT_TRACK" "$1"
}

bad() {
	FAIL=$((FAIL + 1))
	if [ "$CURRENT_TRACK" = "rust-xr-box" ]; then
		RUST_FAIL=$((RUST_FAIL + 1))
	else
		LEGACY_FAIL=$((LEGACY_FAIL + 1))
	fi
	printf 'FAIL [%s]: %s\n' "$CURRENT_TRACK" "$1"
	if [ -s "$ERR" ]; then
		sed 's/^/  stderr: /' "$ERR" | head -n 8
	fi
	if [ -s "$OUT" ]; then
		sed 's/^/  stdout: /' "$OUT" | head -n 12
	fi
}

run_ok() {
	smoke_desc=$1
	shift
	if "$@" >"$OUT" 2>"$ERR"; then
		ok "$smoke_desc"
		return 0
	fi
	bad "$smoke_desc"
	return 1
}

run_fail() {
	smoke_desc=$1
	shift
	if "$@" >"$OUT" 2>"$ERR"; then
		bad "$smoke_desc (expected nonzero exit)"
		return 1
	fi
	ok "$smoke_desc"
	return 0
}

assert_grep() {
	smoke_desc=$1
	smoke_pattern=$2
	smoke_file=$3
	if grep -Fq -- "$smoke_pattern" "$smoke_file"; then
		ok "$smoke_desc"
	else
		bad "$smoke_desc (missing: $smoke_pattern in $smoke_file)"
	fi
}

assert_not_grep() {
	smoke_desc=$1
	smoke_pattern=$2
	smoke_file=$3
	if grep -Fq -- "$smoke_pattern" "$smoke_file"; then
		bad "$smoke_desc (unexpected: $smoke_pattern in $smoke_file)"
	else
		ok "$smoke_desc"
	fi
}

assert_eq() {
	smoke_desc=$1
	smoke_expected=$2
	smoke_actual=$3
	if [ "$smoke_expected" = "$smoke_actual" ]; then
		ok "$smoke_desc"
	else
		bad "$smoke_desc (expected '$smoke_expected', got '$smoke_actual')"
	fi
}

gen_hex() {
	awk -v n="$1" 'BEGIN { for (i = 0; i < n; i++) printf "%x", i % 16; printf "\n" }' >"$2"
}

mkdir -p "$BASE"

# ---------------------------------------------------------------------------
# 1. Syntax and packaging checks
# ---------------------------------------------------------------------------
for smoke_file in "$DAE" "$SOE" "$CTL" "$LIB" "$0"; do
	if sh -n "$smoke_file" >"$OUT" 2>"$ERR"; then
		ok "sh -n $(basename "$smoke_file")"
	else
		bad "sh -n $(basename "$smoke_file")"
	fi
done

if command -v shellcheck >/dev/null 2>&1; then
	for smoke_file in "$DAE" "$SOE" "$CTL" "$LIB"; do
		if shellcheck -x -s sh "$smoke_file" >"$OUT" 2>"$ERR"; then
			ok "shellcheck $(basename "$smoke_file")"
		else
			bad "shellcheck $(basename "$smoke_file")"
		fi
	done
else
	printf 'SKIP: shellcheck is not installed\n'
fi

for smoke_file in "$DAE" "$SOE" "$CTL"; do
	if [ -x "$smoke_file" ]; then
		ok "executable bit $(basename "$smoke_file")"
	else
		bad "executable bit $(basename "$smoke_file")"
	fi
done

if grep -q 'PKGARCH:=all' "$MAKEFILE"; then
	ok "Makefile declares PKGARCH:=all"
else
	bad "Makefile declares PKGARCH:=all"
fi
if grep -q 'BuildPackage,npu-moonshot' "$MAKEFILE"; then
	ok "Makefile registers npu-moonshot package"
else
	bad "Makefile registers npu-moonshot package"
fi
if grep -q 'npu-moonshot-ctl' "$MAKEFILE" &&
	grep -q 'npu-moonshot-soe-ipsec' "$MAKEFILE" &&
	grep -q 'npu-moonshot-dae-guard' "$MAKEFILE"; then
	ok "Makefile installs all three legacy helpers"
else
	bad "Makefile installs all three legacy helpers"
fi
if grep -q '$(1)/usr/share/npu-moonshot/legacy' "$MAKEFILE"; then
	ok "Makefile installs legacy helpers under /usr/share/npu-moonshot/legacy (F30)"
else
	bad "Makefile installs legacy helpers under /usr/share/npu-moonshot/legacy (F30)"
fi
if grep -q '$(1)/usr/sbin' "$MAKEFILE"; then
	bad "Makefile must not install into /usr/sbin (collides with xr-box symlinks)"
else
	ok "Makefile has zero /usr/sbin path collision with xr-box"
fi
LEGACY_STATUS="ran"

# ---------------------------------------------------------------------------
# 2. Common shell library
# ---------------------------------------------------------------------------
# shellcheck source=../files/usr/share/npu-moonshot/common.sh
. "$LIB"

assert_eq "normalize IPv4 /24 masks host bits" "203.0.113.0/24" \
	"$(npu_normalize_cidr 203.0.113.77/24)"
assert_eq "normalize bare IPv4 to /32" "198.51.100.10/32" \
	"$(npu_normalize_cidr 198.51.100.10)"
assert_eq "IPv4 round-trip" "203.0.113.77" \
	"$(npu_int_to_ipv4 "$(npu_ipv4_to_int 203.0.113.77)")"
if npu_normalize_cidr 300.1.1.1/24 >/dev/null 2>&1; then
	bad "invalid IPv4 rejected"
else
	ok "invalid IPv4 rejected"
fi
gen_hex 72 "$BASE/key-common"
chmod 600 "$BASE/key-common"
assert_eq "hex key reader accepts 36-byte GCM key" "0x$(cat "$BASE/key-common")" \
	"$(npu_read_hex_key "$BASE/key-common")"

# ---------------------------------------------------------------------------
# 3. Path A: dae-guard
# ---------------------------------------------------------------------------
run_ok "dae-guard --help" "$DAE" --help
assert_grep "dae-guard help mentions hotplug guard" "hotplug" "$OUT"

BIN_DAE="$BASE/bin-dae"
SYS_DAE="$BASE/root-dae"
mkdir -p "$BIN_DAE" \
	"$SYS_DAE/tmp/sysinfo" \
	"$SYS_DAE/sys/class/net/br-lan" \
	"$SYS_DAE/sys/class/net/pppoe-wan" \
	"$SYS_DAE/sys/kernel/debug/ppe" \
	"$SYS_DAE/etc/hotplug.d/firewall" \
	"$SYS_DAE/etc/hotplug.d/iface" \
	"$SYS_DAE/etc/dae"
printf 'gemtek,xr1710g-ubi\n' >"$SYS_DAE/tmp/sysinfo/board_name"
printf 'global {\n    lan_interface: br-lan\n}\n' >"$SYS_DAE/etc/dae/config.dae"
: >"$SYS_DAE/etc/hotplug.d/firewall/54-pppoe-flowtable"
: >"$SYS_DAE/etc/hotplug.d/iface/54-pppoe-flowtable"
printf 'summary: ok\n' >"$SYS_DAE/sys/kernel/debug/ppe/summary"

cat >"$BIN_DAE/uci" <<'EOF'
#!/bin/sh
[ "${1:-}" = "-q" ] && shift
[ "${1:-}" = "get" ] || exit 1
case "${2:-}" in
'firewall.@defaults[0].flow_offloading') echo 1 ;;
'firewall.@defaults[0].flow_offloading_hw') echo 1 ;;
'firewall.@defaults[0].bridge_flow_offloading') echo 1 ;;
'firewall.pppoe_flowtable.path') echo /etc/hotplug.d/firewall/54-pppoe-flowtable ;;
'firewall.pppoe_flowtable.enabled') echo 1 ;;
*) exit 1 ;;
esac
EOF
cat >"$BIN_DAE/nft" <<'EOF'
#!/bin/sh
if [ "$*" = "list flowtable inet fw4 ft" ]; then
	cat <<'NFT'
table inet fw4 {
	flowtable ft {
		hook ingress priority filter
		devices = { wan, pppoe-wan }
		flags offload
	}
}
NFT
	exit 0
fi
exit 1
EOF
cat >"$BIN_DAE/tc" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "qdisc" ]; then
	if [ "${FAKE_SHAPER:-0}" = "1" ]; then
		echo "qdisc cake 8001: dev ${4:-dev} root"
		exit 0
	fi
	echo "qdisc noqueue 0: dev ${4:-dev} root"
	echo "qdisc clsact 8001: dev ${4:-dev} parent ffff:fff1"
	exit 0
fi
if [ "${1:-}" = "filter" ]; then
	echo "filter protocol all pref 49152 bpf chain 0"
	echo "  handle 0x1 bpf"
	exit 0
fi
exit 0
EOF
printf '#!/bin/sh\nif [ "${1:-}" = "dae" ]; then echo 4242; exit 0; fi\nexit 1\n' >"$BIN_DAE/pidof"
printf '#!/bin/sh\nexit 0\n' >"$BIN_DAE/logger"
chmod +x "$BIN_DAE/uci" "$BIN_DAE/nft" "$BIN_DAE/tc" "$BIN_DAE/pidof" "$BIN_DAE/logger"

run_ok "dae-guard strict check passes on healthy fixture" \
	env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" \
	"$DAE" check --lan br-lan --wan pppoe-wan --strict
assert_grep "dae-guard check reports flowtable WAN membership" \
	"PASS: flowtable ft includes WAN device pppoe-wan" "$OUT"
assert_grep "dae-guard check reports no software shaper" \
	"PASS: no blocking shaper qdisc observed on br-lan" "$OUT"

run_fail "dae-guard fails when a shaper qdisc is present" \
	env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" FAKE_SHAPER=1 \
	"$DAE" check --lan br-lan --wan pppoe-wan
assert_grep "dae-guard identifies the shaper fallback" \
	"FAIL: software shaper on br-lan" "$OUT"

run_ok "dae-guard hotplug guard accepts present PPPoE device" \
	env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" ACTION=ifup INTERFACE=wan \
	"$DAE" hotplug --wan pppoe-wan

run_ok "dae-guard status reports flowtable devices" \
	env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" \
	"$DAE" status
assert_grep "dae-guard status lists pppoe-wan" "flowtable_devices=wan,pppoe-wan" "$OUT"

BIN_DAE_EN="$BASE/bin-dae-en"
SYS_DAE_EN="$BASE/root-dae-en"
UCI_LOG="$BASE/dae-uci.log"
UCI_PATH="$BASE/dae-uci-path"
mkdir -p "$BIN_DAE_EN" "$SYS_DAE_EN/tmp/sysinfo"
printf 'gemtek,xr1710g-ubi\n' >"$SYS_DAE_EN/tmp/sysinfo/board_name"
cat >"$BIN_DAE_EN/uci" <<'EOF'
#!/bin/sh
[ "${1:-}" = "-q" ] && shift
case "${1:-}" in
get)
	case "${2:-}" in
	'firewall.@defaults[0].flow_offloading') echo 1 ;;
	'firewall.@defaults[0].flow_offloading_hw') echo 1 ;;
	'firewall.@defaults[0].bridge_flow_offloading') echo 1 ;;
	firewall.pppoe_flowtable.path)
		if [ -f "${FAKE_UCI_PATH:?}" ]; then cat "$FAKE_UCI_PATH"; fi ;;
	firewall.pppoe_flowtable.enabled) echo 1 ;;
	*) exit 1 ;;
	esac
	;;
set)
	printf 'set %s\n' "${2:-}" >>"${FAKE_UCI_LOG:?}"
	case "${2:-}" in
	firewall.pppoe_flowtable.path=*)
		printf '%s\n' "${2#*=}" >"$FAKE_UCI_PATH" ;;
	esac
	;;
commit)
	printf 'commit %s\n' "${2:-}" >>"${FAKE_UCI_LOG:?}"
	;;
*) exit 1 ;;
esac
EOF
cat >"$BIN_DAE_EN/id" <<'EOF'
#!/bin/sh
echo 0
EOF
chmod +x "$BIN_DAE_EN/uci" "$BIN_DAE_EN/id"

: >"$UCI_LOG"
rm -f "$UCI_PATH"
run_ok "dae-guard enable stages firewall UCI in RAM" \
	env NPU_SYSROOT="$SYS_DAE_EN" PATH="$BIN_DAE_EN:$BIN_DAE:$PATH" \
	FAKE_UCI_LOG="$UCI_LOG" FAKE_UCI_PATH="$UCI_PATH" \
	"$DAE" enable --no-reload
assert_grep "dae-guard enable sets flow_offloading_hw" \
	"set firewall.@defaults[0].flow_offloading_hw=1" "$UCI_LOG"
assert_not_grep "dae-guard enable default does not commit UCI" \
	"commit" "$UCI_LOG"

: >"$UCI_LOG"
run_ok "dae-guard enable --persist commits firewall UCI" \
	env NPU_SYSROOT="$SYS_DAE_EN" PATH="$BIN_DAE_EN:$BIN_DAE:$PATH" \
	FAKE_UCI_LOG="$UCI_LOG" FAKE_UCI_PATH="$UCI_PATH" \
	"$DAE" enable --no-reload --persist
assert_grep "dae-guard enable --persist commits firewall" \
	"commit firewall" "$UCI_LOG"

: >"$UCI_LOG"
run_ok "dae-guard disable stages firewall UCI in RAM" \
	env NPU_SYSROOT="$SYS_DAE_EN" PATH="$BIN_DAE_EN:$BIN_DAE:$PATH" \
	FAKE_UCI_LOG="$UCI_LOG" FAKE_UCI_PATH="$UCI_PATH" \
	"$DAE" disable --no-reload
assert_grep "dae-guard disable clears flow_offloading_hw" \
	"set firewall.@defaults[0].flow_offloading_hw=0" "$UCI_LOG"
assert_not_grep "dae-guard disable default does not commit UCI" \
	"commit" "$UCI_LOG"

: >"$UCI_LOG"
run_ok "dae-guard disable --persist commits firewall UCI" \
	env NPU_SYSROOT="$SYS_DAE_EN" PATH="$BIN_DAE_EN:$BIN_DAE:$PATH" \
	FAKE_UCI_LOG="$UCI_LOG" FAKE_UCI_PATH="$UCI_PATH" \
	"$DAE" disable --no-reload --persist
assert_grep "dae-guard disable --persist commits firewall" \
	"commit firewall" "$UCI_LOG"

printf '/etc/hotplug.d/firewall/99-custom\n' >"$UCI_PATH"
: >"$UCI_LOG"
run_fail "dae-guard enable rejects operator-managed PPPoE include" \
	env NPU_SYSROOT="$SYS_DAE_EN" PATH="$BIN_DAE_EN:$BIN_DAE:$PATH" \
	FAKE_UCI_LOG="$UCI_LOG" FAKE_UCI_PATH="$UCI_PATH" \
	"$DAE" enable --no-reload
assert_grep "dae-guard enable reports PPPoE path conflict" \
	"operator-managed" "$ERR"
assert_not_grep "dae-guard enable conflict applies no UCI changes" \
	"set " "$UCI_LOG"

# ---------------------------------------------------------------------------
# 4. Path B: SOE IPv4 ESP offload
# ---------------------------------------------------------------------------
run_ok "soe-ipsec --help" "$SOE" --help
assert_grep "soe-ipsec help documents fixed NAT-T" "fixed RFC 3948 ESP-in-UDP" "$OUT"

BIN_SOE="$BASE/bin-soe"
SYS_SOE="$BASE/root-soe"
KEY_OUT="$BASE/key-out"
KEY_IN="$BASE/key-in"
CBC_KEY="$BASE/key-cbc"
CBC_AUTH="$BASE/key-auth"
mkdir -p "$BIN_SOE" "$SYS_SOE/sys/class/net/wan" "$SYS_SOE/sys/module/esp4_offload" \
	"$SYS_SOE/sys/module/nf_flow_table" "$SYS_SOE/sys/module/nf_flow_table_inet" \
	"$SYS_SOE/sys/firmware/devicetree/base/soe@1fbfa000"
printf 'airoha,en7581-soe\0' >"$SYS_SOE/sys/firmware/devicetree/base/soe@1fbfa000/compatible"
gen_hex 72 "$KEY_OUT"
gen_hex 72 "$KEY_IN"
gen_hex 64 "$CBC_KEY"
gen_hex 64 "$CBC_AUTH"
chmod 600 "$KEY_OUT" "$KEY_IN" "$CBC_KEY" "$CBC_AUTH"

cat >"$BIN_SOE/ip" <<'EOF'
#!/bin/sh
case "$*" in
"xfrm state help")
	echo "Usage: ip xfrm state ... [ offload [ crypto | packet ] dev DEV dir DIR ]"
	exit 0
	;;
"xfrm state list"*|"xfrm policy list"*)
	exit 0
	;;
"-4 route show default")
	echo "default via 192.0.2.1 dev wan"
	exit 0
	;;
esac
exit 0
EOF
cat >"$BIN_SOE/ethtool" <<'EOF'
#!/bin/sh
case "${1:-}" in
-k)
	echo "Features for ${2:-wan}:"
	echo "esp-hw-offload: on"
	exit 0
	;;
-K) exit 0 ;;
esac
exit 0
EOF
chmod +x "$BIN_SOE/ip" "$BIN_SOE/ethtool"

run_ok "soe-ipsec precheck passes on fixture" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" precheck \
	--dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN"
assert_grep "soe-ipsec precheck finds SOE DT node" \
	"PASS: SOE DT node 0x1fbfa000 (0x268) present" "$OUT"

if run_ok "soe-ipsec install --dry-run renders NAT-T commands" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" --dry-run install \
	--dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN" --nat-t; then
	assert_grep "dry-run emits outbound packet offload" \
		"offload packet dev wan dir out" "$OUT"
	assert_grep "dry-run emits inbound packet offload" \
		"offload packet dev wan dir in" "$OUT"
	assert_grep "dry-run uses replay-window 0 on outbound SA" \
		"dst 198.51.100.20 proto esp spi 0x00000100 mode tunnel replay-window 0" "$OUT"
	assert_grep "dry-run uses requested replay-window on inbound SA" \
		"dst 192.0.2.10 proto esp spi 0x00000200 mode tunnel replay-window 64" "$OUT"
	assert_grep "dry-run emits fixed NAT-T encapsulation" \
		"encap espinudp 4500 4500 0.0.0.0" "$OUT"
	assert_grep "dry-run emits outbound offload policy" \
		"xfrm policy add src 10.0.0.0/24 dst 10.1.0.0/24 dir out" "$OUT"
	assert_grep "dry-run leaves inbound policy in software" \
		"xfrm policy add src 10.1.0.0/24 dst 10.0.0.0/24 dir in tmpl src 198.51.100.20 dst 192.0.2.10 proto esp mode tunnel" "$OUT"
	assert_not_grep "dry-run redacts key material" "$(cat "$KEY_OUT")" "$OUT"
	if [ -e "$SYS_SOE/var/run/npu-moonshot/soe-ipsec.state" ]; then
		bad "soe-ipsec dry-run leaves no state file"
	else
		ok "soe-ipsec dry-run leaves no state file"
	fi
fi

run_ok "soe-ipsec CBC mode dry-run renders authenc parameters" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" --dry-run install \
	--dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--alg cbc --auth-alg sha256 --key-out-file "$CBC_KEY" \
	--key-in-file "$CBC_KEY" --auth-key-out-file "$CBC_AUTH" \
	--auth-key-in-file "$CBC_AUTH"
assert_grep "CBC dry-run emits auth-trunc + cbc(aes)" \
	"auth-trunc hmac(sha256) 0x<redacted> 128 enc cbc(aes) 0x<redacted>" "$OUT"

run_fail "soe-ipsec rejects replay-window 32" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" precheck \
	--dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN" --replay-window 32

run_fail "soe-ipsec rejects pppoe-wan binding" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" precheck \
	--dev pppoe-wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN"
assert_grep "soe-ipsec explains PPPoE binding rejection" \
	"not a supported SOE binding" "$ERR"

gen_hex 32 "$BASE/key-short"
run_fail "soe-ipsec rejects short GCM key" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" precheck \
	--dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$BASE/key-short" --key-in-file "$KEY_IN"

SOE_STATE_DIR="$SYS_SOE/var/run/npu-moonshot"
mkdir -p "$SOE_STATE_DIR"
cat >"$SOE_STATE_DIR/soe-ipsec.state" <<'EOF'
VERSION=1
DEV=wan
LOCAL_IP=192.0.2.10
REMOTE_IP=198.51.100.20
SPI_OUT=0x00000100
SPI_IN=0x00000200
TS_LOCAL=10.0.0.0/24
TS_REMOTE=10.1.0.0/24
ALG=gcm
REPLAY_WINDOW=64
NAT_T=0
EOF
chmod 600 "$SOE_STATE_DIR/soe-ipsec.state"
run_ok "soe-ipsec rollback --dry-run uses saved state" \
	env NPU_SYSROOT="$SYS_SOE" PATH="$BIN_SOE:$PATH" "$SOE" --dry-run rollback
assert_grep "rollback removes outbound policy first" \
	"xfrm policy delete src 10.0.0.0/24 dst 10.1.0.0/24 dir out" "$OUT"
assert_grep "rollback removes both ESP SAs" \
	"xfrm state delete src 198.51.100.20 dst 192.0.2.10 proto esp spi 0x00000200" "$OUT"

# Execute the real install/rollback transaction against a stateful fake ip.
BIN_SOE_EXEC="$BASE/bin-soe-exec"
SYS_SOE_EXEC="$BASE/root-soe-exec"
XFRM_DIR="$BASE/xfrm-install"
mkdir -p "$BIN_SOE_EXEC" "$XFRM_DIR"
cp -R "$SYS_SOE" "$SYS_SOE_EXEC"
rm -rf "$SYS_SOE_EXEC/var"
cp "$BIN_SOE/ethtool" "$BIN_SOE_EXEC/ethtool"
printf '#!/bin/sh\necho 0\n' >"$BIN_SOE_EXEC/id"
cat >"$BIN_SOE_EXEC/ip" <<'EOF'
#!/bin/sh
[ "${1:-}" = "-s" ] && shift
state_dir="${FAKE_XFRM_DIR:?}"
states="$state_dir/states"
policies="$state_dir/policies"
[ -f "$states" ] || : >"$states"
[ -f "$policies" ] || : >"$policies"
case "${1:-} ${2:-} ${3:-}" in
"xfrm state help")
	echo "Usage: ip xfrm state ... [ offload [ crypto | packet ] dev DEV dir DIR ]"
	exit 0
	;;
"xfrm state add")
	shift 3
	src=""
	dst=""
	spi=""
	dev=""
	dir=""
	while [ $# -gt 0 ]; do
		case "$1" in
		src) src="$2"; shift 2 ;;
		dst) dst="$2"; shift 2 ;;
		spi) spi="$2"; shift 2 ;;
		dev) dev="$2"; shift 2 ;;
		dir) dir="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	if [ "${FAKE_XFRM_FAIL_ADD_SPI:-}" = "$spi" ]; then
		echo "RTNETLINK answers: Operation not supported" >&2
		exit 1
	fi
	printf '%s|%s|%s|%s|%s\n' "$src" "$dst" "$spi" "$dev" "$dir" >>"$states"
	exit 0
	;;
"xfrm state delete")
	shift 3
	src=""
	dst=""
	spi=""
	while [ $# -gt 0 ]; do
		case "$1" in
		src) src="$2"; shift 2 ;;
		dst) dst="$2"; shift 2 ;;
		spi) spi="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	before=$(wc -l <"$states" | tr -d '[:space:]')
	awk -F'|' -v s="$src" -v d="$dst" -v p="$spi" \
		'!($1 == s && $2 == d && $3 == p) { print }' "$states" >"$states.tmp"
	mv "$states.tmp" "$states"
	after=$(wc -l <"$states" | tr -d '[:space:]')
	if [ "$after" -eq "$before" ]; then
		echo "RTNETLINK answers: No such file or directory" >&2
		exit 2
	fi
	exit 0
	;;
"xfrm state list")
	shift 3
	src=""
	dst=""
	spi=""
	while [ $# -gt 0 ]; do
		case "$1" in
		src) src="$2"; shift 2 ;;
		dst) dst="$2"; shift 2 ;;
		spi) spi="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	while IFS='|' read -r s d p dev dir; do
		[ -n "$s" ] || continue
		[ -z "$src" ] || [ "$src" = "$s" ] || continue
		[ -z "$dst" ] || [ "$dst" = "$d" ] || continue
		[ -z "$spi" ] || [ "$spi" = "$p" ] || continue
		printf 'src %s dst %s\n' "$s" "$d"
		printf '    proto esp spi %s mode tunnel\n' "$p"
		printf '    crypto offload parameters: dev %s dir %s mode packet\n' "$dev" "$dir"
	done <"$states"
	exit 0
	;;
"xfrm policy add")
	shift 3
	src=""
	dst=""
	dir=""
	dev=""
	offload=0
	seen_tmpl=0
	while [ $# -gt 0 ]; do
		case "$1" in
		tmpl) seen_tmpl=1; shift ;;
		src)
			[ "$seen_tmpl" = "0" ] && [ -z "$src" ] && src="$2"
			shift 2
			;;
		dst)
			[ "$seen_tmpl" = "0" ] && [ -z "$dst" ] && dst="$2"
			shift 2
			;;
		dir)
			[ "$seen_tmpl" = "0" ] && dir="$2"
			shift 2
			;;
		offload) offload=1; shift ;;
		dev) dev="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	if [ "${FAKE_XFRM_FAIL_POLICY_DIR:-}" = "$dir" ]; then
		echo "RTNETLINK answers: Operation not supported" >&2
		exit 1
	fi
	printf '%s|%s|%s|%s|%s\n' "$src" "$dst" "$dir" "$offload" "$dev" >>"$policies"
	exit 0
	;;
"xfrm policy delete")
	shift 3
	src=""
	dst=""
	dir=""
	while [ $# -gt 0 ]; do
		case "$1" in
		src) src="$2"; shift 2 ;;
		dst) dst="$2"; shift 2 ;;
		dir) dir="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	before=$(wc -l <"$policies" | tr -d '[:space:]')
	awk -F'|' -v s="$src" -v d="$dst" -v x="$dir" \
		'!($1 == s && $2 == d && $3 == x) { print }' "$policies" >"$policies.tmp"
	mv "$policies.tmp" "$policies"
	after=$(wc -l <"$policies" | tr -d '[:space:]')
	if [ "$after" -eq "$before" ]; then
		echo "RTNETLINK answers: No such file or directory" >&2
		exit 2
	fi
	exit 0
	;;
"xfrm policy list")
	shift 3
	src=""
	dst=""
	dir=""
	while [ $# -gt 0 ]; do
		case "$1" in
		src) src="$2"; shift 2 ;;
		dst) dst="$2"; shift 2 ;;
		dir) dir="$2"; shift 2 ;;
		*) shift ;;
		esac
	done
	while IFS='|' read -r s d x off dev; do
		[ -n "$s" ] || continue
		[ -z "$src" ] || [ "$src" = "$s" ] || continue
		[ -z "$dst" ] || [ "$dst" = "$d" ] || continue
		[ -z "$dir" ] || [ "$dir" = "$x" ] || continue
		printf 'src %s dst %s\n' "$s" "$d"
		printf '    dir %s priority 0 ptype main\n' "$x"
		printf '    tmpl src 192.0.2.10 dst 198.51.100.20 proto esp reqid 0 mode tunnel\n'
		if [ "$off" = "1" ]; then
			printf '    crypto offload parameters: dev %s  mode packet\n' "$dev"
		fi
	done <"$policies"
	exit 0
	;;
"-4 route show default")
	echo "default via 192.0.2.1 dev wan"
	exit 0
	;;
esac
exit 1
EOF
chmod +x "$BIN_SOE_EXEC/id" "$BIN_SOE_EXEC/ip"

run_ok "soe-ipsec install commits SAs and policies transactionally" \
	env NPU_SYSROOT="$SYS_SOE_EXEC" PATH="$BIN_SOE_EXEC:$PATH" FAKE_XFRM_DIR="$XFRM_DIR" \
	"$SOE" install --dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN" --nat-t
assert_grep "install verifies outbound offload" "outbound SA 0x00000100 is packet-offloaded" "$OUT"
assert_grep "install verifies inbound offload" "inbound SA 0x00000200 is packet-offloaded" "$OUT"
assert_eq "install created two SAs" "2" "$(wc -l <"$XFRM_DIR/states" | tr -d '[:space:]')"
assert_eq "install created two policies" "2" "$(wc -l <"$XFRM_DIR/policies" | tr -d '[:space:]')"
assert_grep "outbound policy has offload bit" "10.0.0.0/24|10.1.0.0/24|out|1|wan" "$XFRM_DIR/policies"
assert_grep "inbound policy stays software" "10.1.0.0/24|10.0.0.0/24|in|0|" "$XFRM_DIR/policies"
assert_not_grep "state file never stores key material" "$(cat "$KEY_OUT")" \
	"$SYS_SOE_EXEC/var/run/npu-moonshot/soe-ipsec.state"
run_ok "soe-ipsec status shows saved state and hidden-key XFRM" \
	env NPU_SYSROOT="$SYS_SOE_EXEC" PATH="$BIN_SOE_EXEC:$PATH" FAKE_XFRM_DIR="$XFRM_DIR" \
	"$SOE" status
assert_grep "status shows saved SPI" "SPI_OUT=0x00000100" "$OUT"
assert_grep "status shows offload state without keys" \
	"crypto offload parameters: dev wan dir out mode packet" "$OUT"
run_ok "soe-ipsec rollback removes SAs, policies and state file" \
	env NPU_SYSROOT="$SYS_SOE_EXEC" PATH="$BIN_SOE_EXEC:$PATH" FAKE_XFRM_DIR="$XFRM_DIR" \
	"$SOE" rollback
assert_eq "rollback removed all SAs" "0" "$(wc -l <"$XFRM_DIR/states" | tr -d '[:space:]')"
assert_eq "rollback removed all policies" "0" "$(wc -l <"$XFRM_DIR/policies" | tr -d '[:space:]')"
if [ -e "$SYS_SOE_EXEC/var/run/npu-moonshot/soe-ipsec.state" ]; then
	bad "rollback removed state file"
else
	ok "rollback removed state file"
fi
run_ok "soe-ipsec rollback is idempotent with no state file" \
	env NPU_SYSROOT="$SYS_SOE_EXEC" PATH="$BIN_SOE_EXEC:$PATH" FAKE_XFRM_DIR="$XFRM_DIR" \
	"$SOE" rollback

SYS_SOE_FAIL="$BASE/root-soe-fail"
XFRM_FAIL_DIR="$BASE/xfrm-fail"
mkdir -p "$XFRM_FAIL_DIR"
cp -R "$SYS_SOE" "$SYS_SOE_FAIL"
rm -rf "$SYS_SOE_FAIL/var"
run_fail "soe-ipsec rolls back partial install on inbound SA failure" \
	env NPU_SYSROOT="$SYS_SOE_FAIL" PATH="$BIN_SOE_EXEC:$PATH" \
	FAKE_XFRM_DIR="$XFRM_FAIL_DIR" FAKE_XFRM_FAIL_ADD_SPI=0x00000200 \
	"$SOE" install --dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
	--ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
	--key-out-file "$KEY_OUT" --key-in-file "$KEY_IN"
assert_eq "failed install left no SAs" "0" "$(wc -l <"$XFRM_FAIL_DIR/states" | tr -d '[:space:]')"
assert_eq "failed install left no policies" "0" "$(wc -l <"$XFRM_FAIL_DIR/policies" | tr -d '[:space:]')"
if [ -e "$SYS_SOE_FAIL/var/run/npu-moonshot/soe-ipsec.state" ]; then
	bad "failed install left no state file"
else
	ok "failed install left no state file"
fi

# ---------------------------------------------------------------------------
# 5. Unified control helper
# ---------------------------------------------------------------------------
run_ok "ctl --help" "$CTL" --help
assert_grep "ctl help documents AOT transport" "NPU_MOONSHOT_AOT_TRANSPORT" "$OUT"

BIN_CTL="$BASE/bin-ctl"
SYS_CTL="$BASE/root-ctl"
DBG="$BASE/debugfs"
mkdir -p "$BIN_CTL" "$SYS_CTL" "$DBG/airoha_npu"
printf 'telemetry: NTEL layout=1\npackets: rx=42 tx=7\n' >"$DBG/airoha_npu/telemetry"
printf 'hist: unit=us samples=12\nbucket[0] 0..1: 3\n' >"$DBG/airoha_npu/hist"
printf 'tr471: TR71 layout=1 state=idle\nresult: frame_loss_ppm=0\n' >"$DBG/airoha_npu/tr471"
printf 'selfheal: W3SH bypass_mask=0x00\noperator: ready-for-test\n' >"$DBG/airoha_npu/selfheal"
printf 'emlsr: armed=0\n' >"$DBG/airoha_npu/emlsr"
printf 'operator: state=IDLE active_slot=0\n' >"$DBG/airoha_npu/operator"
: >"$DBG/airoha_npu/fault_inject"
cat >"$BIN_CTL/id" <<'EOF'
#!/bin/sh
echo 0
EOF
cat >"$BIN_CTL/mib-helper" <<'EOF'
#!/bin/sh
state="${FAKE_MIB_FILE:?}"
if [ "${1:-}" = "read" ] && [ "${2:-}" = "13" ]; then
	if [ -f "$state" ]; then cat "$state"; else echo 0x00000000; fi
	exit 0
fi
if [ "${1:-}" = "write" ] && [ "${2:-}" = "13" ]; then
	printf '%s\n' "$3" >"$state"
	exit 0
fi
exit 2
EOF
chmod +x "$BIN_CTL/id" "$BIN_CTL/mib-helper"

run_ok "ctl telemetry reads debugfs" \
	"$CTL" --debugfs "$DBG" telemetry
assert_grep "ctl telemetry output intact" "packets: rx=42 tx=7" "$OUT"
run_ok "ctl hist reads debugfs" "$CTL" --debugfs "$DBG" hist
assert_grep "ctl hist output intact" "samples=12" "$OUT"
run_ok "ctl show emits section headers" "$CTL" --debugfs "$DBG" show
assert_grep "ctl show includes telemetry header" "===== telemetry" "$OUT"
assert_grep "ctl show includes emlsr header" "===== emlsr" "$OUT"
run_ok "ctl list reports nodes" "$CTL" --debugfs "$DBG" list
assert_grep "ctl list reports fault_inject readable" "fault_inject" "$OUT"
run_fail "ctl read fails cleanly for missing debugfs node" \
	"$CTL" --debugfs "$BASE/no-such-debugfs" telemetry
assert_grep "ctl missing-node error is explicit" "debugfs node not available" "$ERR"

run_ok "ctl tr471 reads state" "$CTL" --debugfs "$DBG" tr471
assert_grep "ctl tr471 output intact" "frame_loss_ppm=0" "$OUT"
run_ok "ctl tr471 write --dry-run does not mutate" \
	"$CTL" --debugfs "$DBG" --dry-run tr471 clear
assert_grep "ctl tr471 dry-run reports action" 'dry-run: write "clear"' "$OUT"
assert_grep "ctl tr471 dry-run leaves node content" "state=idle" "$DBG/airoha_npu/tr471"
run_ok "ctl tr471 dry-run works without debugfs node" \
	"$CTL" --debugfs "$BASE/no-such-debugfs" --dry-run tr471 clear
assert_grep "ctl tr471 dry-run missing node reports action" \
	'dry-run: write "clear"' "$OUT"
run_ok "ctl tr471 start forwards validated configuration" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" tr471 start mode=1 frame_len=64 count=10 \
	rate_pps=100 burst=1 test_id=1 channel=0 tmpl_addr=0x1000 tmpl_len=64 \
	seq_off=14
assert_eq "tr471 start debugfs content" \
	"start mode=1 frame_len=64 count=10 rate_pps=100 burst=1 test_id=1 channel=0 tmpl_addr=4096 tmpl_len=64 seq_off=14" \
	"$(cat "$DBG/airoha_npu/tr471")"
run_ok "ctl tr471 clear writes through privileged path" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" tr471 clear
assert_eq "tr471 debugfs content" "clear" "$(cat "$DBG/airoha_npu/tr471")"

MIB_FILE="$BASE/mib13.word"
run_ok "ctl aqm on writes MIB13 epoch 1 EN" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm on
assert_eq "MIB13 on word is 0xA5010001" "0xA5010001" "$(cat "$MIB_FILE")"
run_ok "ctl aqm status decodes MIB13" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm status
assert_grep "AQM status valid" "valid=1" "$OUT"
assert_grep "AQM status flags" 'flags_set="EN"' "$OUT"
assert_grep "AQM status enabled" "enabled=1" "$OUT"
run_ok "ctl aqm flags sets full flag list and bumps epoch" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm flags BRIDGE_L4S,STA_ECN,EN
assert_eq "MIB13 flags/epoch word is 0xA502000B" "0xA502000B" "$(cat "$MIB_FILE")"
run_ok "ctl aqm on preserves flags when already enabled" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm on
assert_eq "idempotent aqm on leaves word unchanged" "0xA502000B" "$(cat "$MIB_FILE")"
assert_grep "idempotent aqm on reports no write needed" "no write needed" "$OUT"
run_ok "ctl aqm off clears EN preserving other flags" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm off
assert_eq "MIB13 off word is 0xA503000A" "0xA503000A" "$(cat "$MIB_FILE")"
run_fail "ctl aqm rejects unknown flags" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" aqm flags BOGUS
assert_eq "unknown AQM flags do not mutate MIB13" "0xA503000A" "$(cat "$MIB_FILE")"
run_ok "ctl aqm --dry-run reports epoch plan without writing" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" NPU_MOONSHOT_MIB_HELPER="$BIN_CTL/mib-helper" \
	FAKE_MIB_FILE="$MIB_FILE" "$CTL" --debugfs "$DBG" --dry-run aqm flags DEBUG
assert_grep "AQM dry-run shows target epoch 4" "0xA5040020" "$OUT"
assert_eq "AQM dry-run leaves MIB13 unchanged" "0xA503000A" "$(cat "$MIB_FILE")"

run_ok "ctl fault-inject writes valid MIB14 request" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject 6 stall 500
assert_eq "fault_inject debugfs content" "6 stall 500" "$(cat "$DBG/airoha_npu/fault_inject")"
run_ok "ctl fault-inject maps trap-stall" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject 5 trap-stall 0
assert_eq "fault_inject trap_stall encoding token" "5 trap_stall 0" "$(cat "$DBG/airoha_npu/fault_inject")"
run_ok "ctl fault-inject clear writes 0" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject clear
assert_eq "fault_inject clear content" "0" "$(cat "$DBG/airoha_npu/fault_inject")"
run_fail "ctl fault-inject rejects non-whitelisted hart" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject 4 stall 0
run_ok "ctl fault-inject accepts sub-100ms duration for kernel rounding" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject 6 stall 550
assert_eq "fault_inject passes millisecond duration to debugfs" "6 stall 550" \
	"$(cat "$DBG/airoha_npu/fault_inject")"
run_fail "ctl fault-inject rejects duration above 25500 ms" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	"$CTL" --debugfs "$DBG" fault-inject 6 stall 25501

run_ok "ctl aot status reads operator debugfs" \
	"$CTL" --debugfs "$DBG" aot status
assert_grep "AOT status source" "operator: state=IDLE active_slot=0" "$OUT"
run_ok "ctl status reports transports and nodes" \
	"$CTL" --debugfs "$DBG" status
assert_grep "ctl status debugfs path" "debugfs=$DBG" "$OUT"

BANIP_DUMP="$BASE/banip.txt"
cat >"$BANIP_DUMP" <<'EOF'
table inet banIP {
	set allowlist {
		type ipv4_addr
		flags interval
		auto-merge
		elements = { 203.0.113.77 }
	}
	set feed4 {
		type ipv4_addr
		flags interval
		auto-merge
		elements = { 198.51.100.0/24, 192.0.2.10, 198.51.100.0/24 }
	}
	set combined {
		type ether_addr . ipv4_addr
		flags interval
		elements = { aa:bb:cc:dd:ee:ff . 203.0.113.0/24 }
	}
	set feed6 {
		type ipv6_addr
		elements = { 2001:db8::/32 }
	}
	set ranges4 {
		type ipv4_addr
		flags interval
		elements = { 10.0.0.1-10.0.0.10 }
	}
	chain _inbound {
		ip saddr != @allowlist counter packets 0 bytes 0 accept
		ip saddr @feed4 counter packets 0 bytes 0 drop
		ether saddr . ip saddr @combined counter packets 0 bytes 0 drop
		ip saddr @feed6 counter packets 0 bytes 0 drop
		ip saddr @ranges4 counter packets 0 bytes 0 drop
	}
	chain _outbound {
		ip daddr @feed4 counter packets 0 bytes 0 goto _reject
	}
}
EOF

run_ok "ctl ft sync banIP dry-run emits validated plan" \
	"$CTL" --debugfs "$DBG" ft sync --banip-dump "$BANIP_DUMP" --dry-run
assert_grep "plan starts with set-enabled 0" "set-enabled 0" "$OUT"
assert_grep "plan clears DIRECT trust bit" "set-direct 0" "$OUT"
assert_grep "plan flushes table" "flush 0" "$OUT"
assert_grep "plan imports acl_src /24" "insert v4 acl_src 24 198.51.100.0" "$OUT"
assert_grep "plan imports bare IP as /32" "insert v4 acl_src 32 192.0.2.10" "$OUT"
assert_grep "plan imports acl_dst /24" "insert v4 acl_dst 24 198.51.100.0" "$OUT"
assert_grep "plan imports compound ether+IPv4 element" "insert v4 acl_src 24 203.0.113.0" "$OUT"
assert_grep "plan enables table last" "set-enabled 1" "$OUT"
assert_not_grep "banIP allowlist is not loaded as ACL drop" "203.0.113.77" "$OUT"
assert_grep "banIP summary reports deduplicated total" "total=5" "$ERR"

run_fail "ft sync rejects direct CIDRs without --allow-direct" \
	"$CTL" --debugfs "$DBG" ft sync --cidr direct:203.0.113.0/24 --dry-run
assert_grep "direct refusal explains coverage gate" "--allow-direct" "$ERR"

run_fail "ft sync refuses --allow-direct with skipped banIP entries" \
	"$CTL" --debugfs "$DBG" ft sync --banip-dump "$BANIP_DUMP" \
	--cidr direct:203.0.113.0/24 --allow-direct --dry-run
assert_grep "skipped banIP entries block DIRECT trust" "ACL would be incomplete" "$ERR"

run_ok "ft sync plan gates DIRECT on explicit allow and EN insertion" \
	"$CTL" --debugfs "$DBG" ft sync \
	--cidr acl_src:198.51.100.0/24 --cidr direct:203.0.113.0/24 \
	--allow-direct --dry-run
assert_grep "explicit direct plan sets trust bit" "set-direct 1" "$OUT"
assert_grep "explicit direct plan loads direct CIDR" "insert v4 direct 24 203.0.113.0" "$OUT"

run_fail "ft sync enforces max-entries capacity" \
	"$CTL" --debugfs "$DBG" ft sync --banip-dump "$BANIP_DUMP" --max-entries 3 --dry-run
assert_grep "capacity failure names ENOSPC" "ENOSPC" "$ERR"

CIDR_LENS="$BASE/cidr-lens"
: >"$CIDR_LENS"
smoke_i=9
while [ "$smoke_i" -le 17 ]; do
	printf 'acl_src 10.0.0.0/%s\n' "$smoke_i" >>"$CIDR_LENS"
	smoke_i=$((smoke_i + 1))
done
run_fail "ft sync enforces 8 prefix lengths per domain" \
	"$CTL" --debugfs "$DBG" ft sync --cidr-file "$CIDR_LENS" --dry-run
assert_grep "prefix-length failure is explicit" "prefix-length limit exceeded" "$ERR"

run_fail "ft sync rejects malformed CIDR" \
	"$CTL" --debugfs "$DBG" ft sync --cidr 999.1.1.0/24 --dry-run

TRANSPORT="$BASE/ft-transport"
cat >"$TRANSPORT" <<'EOF'
#!/bin/sh
log="${FAKE_FT_LOG:?}"
printf '%s\n' "$*" >>"$log"
if [ "${1:-}" = "info" ]; then
	echo "mock-fasttab version=1"
	exit 0
fi
if [ "${1:-}" = "stats" ]; then
	echo "hits=0 drops=0"
	exit 0
fi
if [ "${FAKE_FT_FAIL_OP:-}" = "${1:-}" ]; then
	exit 7
fi
exit 0
EOF
chmod +x "$TRANSPORT"
FT_LOG="$BASE/ft.log"

run_ok "ft sync applies plan through transport" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" \
	FAKE_FT_LOG="$FT_LOG" "$CTL" --debugfs "$DBG" ft sync \
	--banip-dump "$BANIP_DUMP" --transport "$TRANSPORT"
assert_grep "transport probed with info" "info" "$FT_LOG"
assert_grep "transport received flush 0" "flush 0" "$FT_LOG"
assert_grep "transport received ACL_SRC insert" \
	"insert v4 acl_src 24 198.51.100.0" "$FT_LOG"
assert_grep "transport received ACL_DST insert" \
	"insert v4 acl_dst 24 198.51.100.0" "$FT_LOG"
assert_eq "transport last command enables table" "set-enabled 1" "$(tail -n 1 "$FT_LOG")"
assert_not_grep "transport plan does not enable DIRECT without direct entries" \
	"set-direct 1" "$FT_LOG"

FT_FAIL_LOG="$BASE/ft-fail.log"
run_fail "ft sync fails closed on transport error" \
	env PATH="$BIN_CTL:$PATH" NPU_SYSROOT="$SYS_CTL" FAKE_FT_LOG="$FT_FAIL_LOG" \
	FAKE_FT_FAIL_OP=insert "$CTL" --debugfs "$DBG" ft sync \
	--banip-dump "$BANIP_DUMP" --transport "$TRANSPORT"
assert_eq "transport failure ends with fail-closed set-enabled 0" \
	"set-enabled 0" "$(tail -n 1 "$FT_FAIL_LOG")"

run_ok "ft status queries transport info and stats" \
	env FAKE_FT_LOG="$FT_LOG" "$CTL" --debugfs "$DBG" ft status --transport "$TRANSPORT"
assert_grep "ft status prints info" "mock-fasttab version=1" "$OUT"
assert_grep "ft status prints stats" "hits=0 drops=0" "$OUT"

# ---------------------------------------------------------------------------
# 6. Wave 9 M4 HIL bench safety & DTS hardware exclusion guards
# ---------------------------------------------------------------------------
REPO_ROOT="${XR1710G_REPO_ROOT:-$(CDPATH= cd -- "$PKG_DIR/../../.." && pwd)}"
M4_HIL_BENCH="$REPO_ROOT/docs/npu-moonshot/rust-v4/xr1710g-m4-hil-bench.sh"
XR1710G_DTS="$REPO_ROOT/target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts"

if [ -f "$M4_HIL_BENCH" ]; then
	run_ok "Wave 9 M4 HIL bench syntax check (bash -n)" bash -n "$M4_HIL_BENCH"
	run_ok "Wave 9 M4 HIL bench --dry-run --audit-flash-safety" \
		bash "$M4_HIL_BENCH" --dry-run --audit-flash-safety
	assert_grep "M4 HIL bench flash-safety passes" \
		"0 Flash-write commands and 0 persistent uci-commit calls" "$OUT"
	run_ok "Wave 9 M4 HIL bench active --dry-run --require-sta" \
		bash "$M4_HIL_BENCH" --dry-run --tier active --require-sta
else
	bad "Wave 9 M4 HIL bench script missing: $M4_HIL_BENCH"
fi

if [ -f "$XR1710G_DTS" ]; then
	# Ensure EN7581_I2C2_RST (i2c0 / nct7802 fan/thermal) and HL-07 (USB P1 U3 PHY) are NEVER asserted.
	ASSERT_BLOCK="$(awk '/airoha,assert-resets/{f=1} f{print} f && /;/{f=0}' "$XR1710G_DTS")"
	case "$ASSERT_BLOCK" in
	*EN7581_I2C2_RST*)
		bad "DTS must NEVER assert EN7581_I2C2_RST (kills i2c0/nct7802 fan controller)" ;;
	*)
		ok "DTS assert-resets excludes EN7581_I2C2_RST" ;;
	esac
	case "$ASSERT_BLOCK" in
	*EN7581_USB_HOST_P1_U3_PHY_RST*)
		bad "DTS must NEVER assert EN7581_USB_HOST_P1_U3_PHY_RST (HL-07 PCIe2 PHY)" ;;
	*)
		ok "DTS assert-resets excludes EN7581_USB_HOST_P1_U3_PHY_RST (HL-07)" ;;
	esac
	assert_grep "DTS documents EN7581_I2C2_RST permanent exclusion" "EN7581_I2C2_RST" "$XR1710G_DTS"
	assert_grep "DTS board-local npu_txpkt 16 MiB reclaim" "0x1000000" "$XR1710G_DTS"
	assert_grep "DTS board-local npu_pkt 24 MiB reclaim" "0x1800000" "$XR1710G_DTS"
else
	bad "XR1710G board DTS missing: $XR1710G_DTS"
fi

# ---------------------------------------------------------------------------
# 7. Mode A: Deployed Rust xr-box multi-call contract verification (F30)
# ---------------------------------------------------------------------------
detect_xr_box_bin() {
	if [ -n "${XR_BOX_BIN:-}" ] && [ -x "${XR_BOX_BIN}" ]; then
		printf '%s\n' "$XR_BOX_BIN"
		return 0
	fi
	smoke_dir="$REPO_ROOT"
	smoke_depth=0
	while [ "$smoke_depth" -le 5 ] && [ -n "$smoke_dir" ]; do
		for smoke_cand in \
			"$smoke_dir/package/utils/xr-box/src/target/release/xr-box" \
			"$smoke_dir/package/utils/xr-box/src/target/debug/xr-box"; do
			if [ -x "$smoke_cand" ]; then
				printf '%s\n' "$smoke_cand"
				return 0
			fi
		done
		[ "$smoke_dir" = "/" ] && break
		smoke_dir="$(dirname "$smoke_dir")"
		smoke_depth=$((smoke_depth + 1))
	done
	if command -v xr-box >/dev/null 2>&1; then
		command -v xr-box
		return 0
	fi
	return 1
}

if [ "$SMOKE_MODE" = "both" ] || [ "$SMOKE_MODE" = "auto" ]; then
	CURRENT_TRACK="rust-xr-box"
	DETECTED_XR_BOX="$(detect_xr_box_bin 2>/dev/null || true)"
	if [ -n "$DETECTED_XR_BOX" ] && [ -x "$DETECTED_XR_BOX" ]; then
		RUST_STATUS="ran($DETECTED_XR_BOX)"
		printf '\n== Mode A [rust-xr-box]: deployed Rust xr-box contract (%s) ==\n' "$DETECTED_XR_BOX"
		XR_LINK_DIR="$BASE/xr-box-links"
		mkdir -p "$XR_LINK_DIR" "$SYS_DAE/proc/4242"
		printf 'dae\n' >"$SYS_DAE/proc/4242/comm"
		ln -sf "$DETECTED_XR_BOX" "$XR_LINK_DIR/npu-moonshot-ctl"
		ln -sf "$DETECTED_XR_BOX" "$XR_LINK_DIR/npu-moonshot-dae-guard"
		ln -sf "$DETECTED_XR_BOX" "$XR_LINK_DIR/npu-moonshot-soe-ipsec"

		run_ok "xr-box --help lists ctl/dae-guard/soe-ipsec applets" "$DETECTED_XR_BOX" --help
		assert_grep "xr-box advertises npu-moonshot-ctl" "npu-moonshot-ctl" "$OUT"
		assert_grep "xr-box advertises npu-moonshot-dae-guard" "npu-moonshot-dae-guard" "$OUT"
		assert_grep "xr-box advertises npu-moonshot-soe-ipsec" "npu-moonshot-soe-ipsec" "$OUT"

		run_ok "argv[0]=npu-moonshot-ctl --mock-transport --dry-run status" \
			"$XR_LINK_DIR/npu-moonshot-ctl" --mock-transport --debugfs "$DBG" --dry-run status

		run_ok "argv[0]=npu-moonshot-dae-guard strict check passes on healthy fixture" \
			env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" \
			"$XR_LINK_DIR/npu-moonshot-dae-guard" check --lan br-lan --wan pppoe-wan --strict
		run_fail "argv[0]=npu-moonshot-dae-guard fails when shaper qdisc is present" \
			env NPU_SYSROOT="$SYS_DAE" PATH="$BIN_DAE:$PATH" FAKE_SHAPER=1 \
			"$XR_LINK_DIR/npu-moonshot-dae-guard" check --lan br-lan --wan pppoe-wan

		run_ok "argv[0]=npu-moonshot-soe-ipsec status reports state contract" \
			"$XR_LINK_DIR/npu-moonshot-soe-ipsec" status
		assert_grep "xr-box soe-ipsec status prints state_file" "state_file=" "$OUT"
		assert_grep "xr-box soe-ipsec status prints state_present" "state_present=" "$OUT"

		run_ok "xr-box ai-qos self-test passes offline" "$DETECTED_XR_BOX" ai-qos self-test
		assert_grep "xr-box ai-qos self-test reports PASS" "PASS" "$OUT"
	else
		RUST_STATUS="skipped(no-host-xr-box-bin)"
		printf '\nSKIP [rust-xr-box]: host xr-box binary not found (set XR_BOX_BIN=/path/to/xr-box to run Mode A)\n'
	fi
fi

printf '\nSmoke summary (targets: rust-xr-box=%s, legacy-shell=%s): pass=%s fail=%s (rust_pass=%s rust_fail=%s legacy_pass=%s legacy_fail=%s)\n' \
	"$RUST_STATUS" "$LEGACY_STATUS" "$PASS" "$FAIL" "$RUST_PASS" "$RUST_FAIL" "$LEGACY_PASS" "$LEGACY_FAIL"
[ "$FAIL" -eq 0 ]
