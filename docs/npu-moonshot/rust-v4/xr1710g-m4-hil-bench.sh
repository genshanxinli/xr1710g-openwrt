#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
#
# XR1710G Wave 9 (M4) Tiered RAM-Only Full-Stack HIL Benchmark & Pre-Silicon Verification Suite.
#
# HARD SAFETY INVARIANTS:
#   1. ZERO Flash writes: never invokes sysupgrade, mtd, ubiupdatevol, ubimkvol, ubirmvol,
#      dd to /dev/mtd* or /dev/ubi*, fw_setenv, or `uci commit`.
#   2. Serialized live router access via global flock `/tmp/xr1710g-live-probe.lock`.
#   3. Host default route guard: verifies host default route exclusively traverses `wlan0`
#      both BEFORE and AFTER execution; never modifies host network or ufw.
#   4. Automatic cleanup trap: kills temporary host probe flows, restores any temporary
#      test qdisc, restarts `xr-ai-qos` if stopped for A/B testing, and removes local temp files.
#
# Modes:
#   --dry-run                  Offline syntax, mock command, and safety validation (no SSH)
#   --audit-flash-safety       Self-audit this script for forbidden Flash/UCI-commit tokens
#   --tier smoke               30 s static baseline (+20 MiB MemTotal >= 1,920,000 kB, IRQ
#                              airoha-soe/CPU2 purity, dual-core NDBG H2+H5, 992-60 Genl
#                              GET_STATS, ai-qos self-test, nct7802 fan/thermal health)
#   --tier active              5 min loaded acceptance using quantitative probes ONLY:
#                              992-60 live PPE reweight_ok delta + 0-loss probe flow (>=24 pkts,
#                              Contract 2 gate_pkts=16), WAN wire tcpdump ECN CE capture (optional
#                              --ecn-bidir reverse check for 996-07 hw_dscp_valid), offloaded XFRM
#                              packet counters, LRO 8-ring counters, tc class ceil check, H2/H5
#                              token counters, flent RRUL ai-qos ON vs OFF p99. Missing => SKIP/INCOMPLETE.
#     --require-sta            Fail with explicit non-zero INCOMPLETE (rc=3) if no Wi-Fi 7 STA
#                              is associated (prevents false green in release pipelines)
#     --ecn-bidir              Also verify reverse-direction WAN->LAN ECN CE preservation in active[2]
#   --tier x1-reboot-check     Single cold/warm reboot acceptance gate: PCIe0/PCIe2 link up,
#                              mt7996e enumeration, 3 APs up (phy0.{0,1,2}-ap0), 8/8 harts
#                              state=1 traps=0, qdma-irq-affinity active, dmesg clean.
#   --tier soak [--hours N | --minutes M]
#                              Long-soak periodic sampling (default 24 h, or --minutes 30 for
#                              30-min gate, 60 s interval) with hard pass/fail thresholds:
#                              MemAvailable drop <=15% & >=256 MiB, Slab growth <=64 MiB,
#                              xr-npud RSS growth <=32 MiB, nct7802 temp <85 C & fan healthy,
#                              8-hart traps=0, zero new dmesg Oops/BUG/WARNING/Call Trace/AER/0xdead2117.
#
# Exit codes:
#   0 = PASS
#   1 = FAIL (hard assertion or safety guard violated)
#   2 = Usage / argument error
#   3 = INCOMPLETE (e.g., --require-sta set but no associated STA found)

set -euo pipefail

ROUTER_HOST="${XR_HIL_ROUTER:-root@192.168.1.1}"
SSH_OPTS="${XR_HIL_SSH_OPTS:--o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null}"
LOCK_FILE="${XR_HIL_LOCK:-/tmp/xr1710g-live-probe.lock}"
HOST_DEFAULT_DEV="${XR_HIL_HOST_DEFAULT_DEV:-wlan0}"
MEMTOTAL_MIN_KB="${XR_HIL_MEMTOTAL_MIN_KB:-1920000}"

DRY_RUN=0
AUDIT_SAFETY=0
TIER="smoke"
REQUIRE_STA=0
ECN_BIDIR="${XR_HIL_ECN_BIDIR:-0}"
ACTIVE1_PROBE_PKTS="${XR_HIL_ACTIVE1_PROBE_PKTS:-24}"
SOAK_HOURS=24
SOAK_MINUTES=""
SOAK_INTERVAL_SEC="${XR_HIL_SOAK_INTERVAL_SEC:-60}"
SOAK_MEM_DROP_MAX_PCT="${XR_HIL_SOAK_MEM_DROP_MAX_PCT:-15}"
SOAK_MEM_MIN_KB="${XR_HIL_SOAK_MEM_MIN_KB:-262144}"
SOAK_SLAB_GROWTH_MAX_KB="${XR_HIL_SOAK_SLAB_GROWTH_MAX_KB:-65536}"
SOAK_RSS_GROWTH_MAX_KB="${XR_HIL_SOAK_RSS_GROWTH_MAX_KB:-32768}"
SOAK_TEMP_MAX_MC="${XR_HIL_SOAK_TEMP_MAX_MC:-85000}"
POST_ROUTE_CHECKED=0
LIVE_SESSION_STARTED=0

PASS_CNT=0
FAIL_CNT=0
SKIP_CNT=0
INCOMPLETE_CNT=0
TEMP_QDISC_APPLIED=0
TEMP_FLOW_PIDS=""
TEMP_LOCAL_DIR=""
AIQOS_STOPPED=0
ECN_BIDIR_NFT_ACTIVE=0
ECN_BIDIR_ECHO_PID=""

# Host-side LAN probe namespace (so probe flows really transit the DUT's
# forwarding/PPE path instead of terminating on the host's own gateway).
PROBE_NS="${XR_HIL_PROBE_NS:-xr1710g_hil_probe}"
PROBE_LAN_IF="${XR_HIL_PROBE_LAN_IF:-enp44s0}"
PROBE_NS_ACTIVE=0
PROBE_MV=""
PROBE_LINK_KIND=""
PROBE_CLIENT_IP=""
PROBE_RWAN=""
PROBE_IPERF_PID=""

usage() {
	sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
	case "$1" in
	--dry-run)
		DRY_RUN=1; shift ;;
	--audit-flash-safety)
		AUDIT_SAFETY=1; shift ;;
	--tier)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		TIER="$2"; shift 2 ;;
	--require-sta)
		REQUIRE_STA=1; shift ;;
	--ecn-bidir)
		ECN_BIDIR=1; shift ;;
	--hours)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		SOAK_HOURS="$2"; shift 2 ;;
	--minutes)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		SOAK_MINUTES="$2"; shift 2 ;;
	--router)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		ROUTER_HOST="$2"; shift 2 ;;
	-h|--help)
		usage; exit 0 ;;
	*)
		echo "ERROR: unknown argument: $1" >&2
		usage >&2
		exit 2 ;;
	esac
done

case "$TIER" in
smoke|active|soak|x1-reboot-check) ;;
*)
	echo "ERROR: invalid --tier '$TIER' (expected smoke|active|soak|x1-reboot-check)" >&2
	exit 2 ;;
esac

case "$SOAK_HOURS" in
''|*[!0-9]*)
	echo "ERROR: --hours must be a positive integer (got '$SOAK_HOURS')" >&2
	exit 2 ;;
esac

if [ -n "$SOAK_MINUTES" ]; then
	case "$SOAK_MINUTES" in
	''|*[!0-9]*|0)
		echo "ERROR: --minutes must be a positive integer (got '$SOAK_MINUTES')" >&2
		exit 2 ;;
	esac
fi

case "$ACTIVE1_PROBE_PKTS" in
''|*[!0-9]*) ACTIVE1_PROBE_PKTS=24 ;;
esac
[ "$ACTIVE1_PROBE_PKTS" -lt 24 ] && ACTIVE1_PROBE_PKTS=24

pass() { PASS_CNT=$((PASS_CNT + 1)); printf '  [PASS] %s\n' "$*"; }
fail() { FAIL_CNT=$((FAIL_CNT + 1)); printf '  [FAIL] %s\n' "$*"; }
skip() { SKIP_CNT=$((SKIP_CNT + 1)); printf '  [SKIP] %s\n' "$*"; }
incomplete() { INCOMPLETE_CNT=$((INCOMPLETE_CNT + 1)); printf '  [INCOMPLETE] %s\n' "$*"; }
info() { printf '  [INFO] %s\n' "$*"; }

is_uint() {
	case "${1:-}" in
	''|*[!0-9]*) return 1 ;;
	esac
	return 0
}

is_ipv4() {
	printf '%s' "${1:-}" | grep -Eq '^([0-9]{1,3}\.){3}[0-9]{1,3}$'
}

esc_re() {
	printf '%s' "${1:-}" | sed 's/\./\\./g'
}

# IPv4 default gateway of the router WAN (used to generate genuinely WAN-bound probes).
wan_gateway() {
	rsh_exec 'ip -4 route show default dev wan 2>/dev/null | awk "{for(i=1;i<=NF;i++) if(\$i==\"via\"){print \$(i+1); exit}}"' 2>/dev/null || true
}

# Host-side LAN probe namespace: traffic sourced from a LAN address behind
# the router so packets really traverse the DUT forwarding/PPE path (not just
# host wlan0 -> its own default gateway).  Requires passwordless sudo.
probe_host_lan_ip() {
	rsh_exec 'ip -4 -o addr show dev br-lan 2>/dev/null | awk "{split(\$4,a,\"/\"); print a[1]; exit}"' 2>/dev/null || true
}

probe_ns_setup() {
	local gw_ip
	[ "$DRY_RUN" -eq 1 ] && return 0
	[ "$PROBE_NS_ACTIVE" -eq 1 ] && return 0
	command -v sudo >/dev/null 2>&1 || return 1
	sudo -n true 2>/dev/null || return 1
	gw_ip="$(probe_host_lan_ip)"
	is_ipv4 "${gw_ip:-}" || return 1
	# Probe client must use a distinct address from the router LAN IP.
	PROBE_CLIENT_IP="$(printf '%s' "$gw_ip" | awk -F. '{print $1"."$2"."$3".250"}')"
	[ "$PROBE_CLIENT_IP" != "$gw_ip" ] || return 1
	[ -d "/sys/class/net/$PROBE_LAN_IF" ] || return 1
	sudo -n ip netns del "$PROBE_NS" 2>/dev/null || true
	PROBE_MV="xrhil$$"
	sudo -n ip link del "$PROBE_MV" 2>/dev/null || true
	sudo -n ip netns add "$PROBE_NS" 2>/dev/null || return 1
	# Mark active immediately so any later failure still tears the netns down.
	PROBE_NS_ACTIVE=1
	# Prefer ipvlan mode l2: shares the parent NIC's native MAC so no promiscuous
	# mode is needed (avoids yt6801 RX filter drops and extra power/CPU overhead).
	if sudo -n ip link add "$PROBE_MV" link "$PROBE_LAN_IF" type ipvlan mode l2 2>/dev/null; then
		PROBE_LINK_KIND="ipvlan"
	else
		info "probe_ns_setup: ipvlan mode l2 unavailable on $PROBE_LAN_IF; falling back to macvlan mode bridge (NICs without macvlan RX filter programming may drop frames)"
		sudo -n ip link add "$PROBE_MV" link "$PROBE_LAN_IF" type macvlan mode bridge 2>/dev/null || {
			probe_ns_teardown
			return 1
		}
		PROBE_LINK_KIND="macvlan"
	fi
	sudo -n ip link set "$PROBE_MV" netns "$PROBE_NS" 2>/dev/null || { probe_ns_teardown; return 1; }
	sudo -n ip netns exec "$PROBE_NS" ip link set lo up 2>/dev/null || true
	sudo -n ip netns exec "$PROBE_NS" ip link set "$PROBE_MV" up 2>/dev/null || true
	sudo -n ip netns exec "$PROBE_NS" ip addr add "$PROBE_CLIENT_IP/24" dev "$PROBE_MV" 2>/dev/null || { probe_ns_teardown; return 1; }
	sudo -n ip netns exec "$PROBE_NS" ip route add default via "$gw_ip" dev "$PROBE_MV" 2>/dev/null || { probe_ns_teardown; return 1; }
	info "probe_ns_setup: ready ($PROBE_NS via $PROBE_LINK_KIND, ${PROBE_CLIENT_IP}/24 on $PROBE_LAN_IF)"
	return 0
}

probe_ns_teardown() {
	[ "$PROBE_NS_ACTIVE" -eq 1 ] || return 0
	sudo -n ip netns del "$PROBE_NS" 2>/dev/null || true
	PROBE_NS_ACTIVE=0
	PROBE_LINK_KIND=""
}

# Terminate a background helper launched via `sudo -n ip netns exec` cleanly:
# SIGTERM the wrapper PID, wait up to 1 s, and before escalating to SIGKILL
# signal matching inner PID(s) directly inside $PROBE_NS (since sudo(8) does
# not relay SIGKILL). Then sweep any remaining matching orphan in $PROBE_NS
# with SIGTERM and a symmetric 0.2 s settle window.
kill_netns_helper_pid() {
	local pid="${1:-}" match_pat="${2:-}"
	if [ -n "$pid" ]; then
		sudo -n kill -TERM "$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
		local _w=0
		while [ "$_w" -lt 10 ] && { sudo -n kill -0 "$pid" 2>/dev/null || kill -0 "$pid" 2>/dev/null; }; do
			sleep 0.1
			_w=$((_w + 1))
		done
		if sudo -n kill -0 "$pid" 2>/dev/null || kill -0 "$pid" 2>/dev/null; then
			if [ "$PROBE_NS_ACTIVE" -eq 1 ] && [ -n "$match_pat" ]; then
				local _kp _kcmd
				for _kp in $(sudo -n ip netns pids "$PROBE_NS" 2>/dev/null || true); do
					_kcmd="$(tr '\0' ' ' <"/proc/$_kp/cmdline" 2>/dev/null || true)"
					case "$_kcmd" in
						*"$match_pat"*)
							sudo -n kill -KILL "$_kp" 2>/dev/null || true
							;;
					esac
				done
			fi
			sudo -n kill -KILL "$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null || true
		fi
		wait "$pid" 2>/dev/null || true
	fi
	if [ "$PROBE_NS_ACTIVE" -eq 1 ] && [ -n "$match_pat" ]; then
		local _p _cmd _killed=0
		for _p in $(sudo -n ip netns pids "$PROBE_NS" 2>/dev/null || true); do
			_cmd="$(tr '\0' ' ' <"/proc/$_p/cmdline" 2>/dev/null || true)"
			case "$_cmd" in
				*"$match_pat"*)
					sudo -n kill -TERM "$_p" 2>/dev/null || true
					_killed=1
					;;
			esac
		done
		if [ "$_killed" -eq 1 ]; then
			sleep 0.2
		fi
	fi
}

# Read the monotonic kernel timestamp ([sec.usec]) of the last dmesg line so
# incremental scans stay immune to ring-buffer wraps or earlier boot noise.
dmesg_tail_ts() {
	local ts="" ts_rc=0
	ts="$(rsh_exec 'dmesg | awk "/^\[[ ]*[0-9]+\.[0-9]+\]/{s=\$0; sub(/^\[[ ]*/,\"\",s); sub(/\].*/,\"\",s); ts=s} END{printf \"%.6f\\n\", ts+0}"' 2>/dev/null | tr -cd '0-9.')" || ts_rc=$?
	if [ "$ts_rc" -ne 0 ] || [ -z "$ts" ]; then
		info "dmesg_tail_ts: failed to capture baseline dmesg timestamp (rc=${ts_rc}, output='${ts:-}'), falling back to 0.000000" >&2
		printf '0.000000\n'
		return 1
	fi
	printf '%s\n' "$ts"
}

# Print up to 10 dmesg lines strictly newer than base_ts matching regex.
# Returns 0 on successful scan (empty stdout means 0 matches); non-zero on SSH/dmesg/awk/grep error.
dmesg_new_match() {
	local base_ts="${1:-0.000000}" pattern="$2" out="" rc=0
	out="$(rsh_exec "dmesg_out=\$(dmesg) || exit 11; filtered=\$(printf '%s\n' \"\$dmesg_out\" | awk -v base=\"$base_ts\" '/^\\[[ ]*[0-9]+\\.[0-9]+\\]/{s=\$0; sub(/^\\[[ ]*/,\"\",s); sub(/\\].*/,\"\",s); if ((s+0) > (base+0)) print \$0}') || exit 12; matched=\$(printf '%s\n' \"\$filtered\" | grep -E '$pattern'); grc=\$?; if [ \"\$grc\" -eq 0 ]; then printf '%s\n' \"\$matched\" | head -n 10; elif [ \"\$grc\" -ne 1 ]; then exit 13; fi; exit 0" 2>/dev/null)" || rc=$?
	if [ "$rc" -ne 0 ]; then
		return "$rc"
	fi
	[ -n "$out" ] && printf '%s\n' "$out"
	return 0
}

# Cleanup helper for temporary --ecn-bidir UDP echo server and DUT nft rules.
ecn_bidir_cleanup() {
	kill_netns_helper_pid "${ECN_BIDIR_ECHO_PID:-}" "${PROBE_CLIENT_IP:+xr1710g-ecn-echo ${PROBE_CLIENT_IP}:9998}"
	ECN_BIDIR_ECHO_PID=""
	if [ "$ECN_BIDIR_NFT_ACTIVE" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
		rsh_exec 'nft delete table ip xr_hil_ecn_nat 2>/dev/null || true; for h in $(nft -a list chain inet fw4 forward 2>/dev/null | awk "/xr_hil_ecn_bidir/ && \$(NF-1)==\"handle\" && \$NF ~ /^[0-9]+\$/ {print \$NF}"); do nft delete rule inet fw4 forward handle "$h" 2>/dev/null || true; done' >/dev/null 2>&1 || true
		ECN_BIDIR_NFT_ACTIVE=0
	fi
}

# Host-side UDP burst (requires python3). Optional TOS value is set as-is so ECN CE
# (low 2 bits = 0x3) can be marked for the wire-capture probe.  When a probe
# namespace is active the burst is sourced from inside it.
host_udp_burst() {
	local dst="$1" port="$2" count="$3" tos="${4:-}"
	command -v python3 >/dev/null 2>&1 || return 2
	local py='
import socket, sys, time
dst, port, count = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
tos_s = sys.argv[4]
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
if tos_s:
    s.setsockopt(socket.IPPROTO_IP, socket.IP_TOS, int(tos_s, 0))
payload = b"xr1710g-hil-probe" * 48
for _ in range(count):
    try:
        s.sendto(payload, (dst, port))
    except OSError:
        pass
    time.sleep(0.01)
'
	if [ "$PROBE_NS_ACTIVE" -eq 1 ]; then
		sudo -n ip netns exec "$PROBE_NS" python3 -c "$py" "$dst" "$port" "$count" "$tos"
	else
		python3 -c "$py" "$dst" "$port" "$count" "$tos"
	fi
}

# Send a UDP flow from the probe namespace for N seconds so the flow transits
# the DUT and is eligible for PPE bind / Genl reweight.
probe_ns_udp_flow() {
	local dst="$1" port="$2" seconds="$3" tos="${4:-}"
	[ "$PROBE_NS_ACTIVE" -eq 1 ] || return 1
	command -v sudo >/dev/null 2>&1 || return 1
	sudo -n ip netns exec "$PROBE_NS" python3 - "$dst" "$port" "$seconds" "$tos" <<'PY' &
import socket, sys, time
dst, port, secs, tos_s = sys.argv[1], int(sys.argv[2]), float(sys.argv[3]), sys.argv[4]
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
if tos_s:
    s.setsockopt(socket.IPPROTO_IP, socket.IP_TOS, int(tos_s, 0))
payload = b"xr1710g-hil-flow-probe" * 16
t0 = time.time()
while time.time() - t0 < secs:
    try:
        s.sendto(payload, (dst, port))
    except OSError:
        pass
    time.sleep(0.005)
PY
	TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
}

# Parse ping statistics regardless of locale ("received", "已接收", ...).
ping_received_loss() {
	local f="$1"
	python3 - "$f" <<'PY'
import re, sys
try:
    txt = open(sys.argv[1], encoding="utf-8", errors="replace").read()
except OSError:
    print("-1 -1"); raise SystemExit
m = re.search(r'(\d+)\s+(?:packets\s+)?transmitted', txt)
if not m:
    m = re.search(r'(?:transmitted|已发送)[^0-9]*(\d+)', txt)
sent = int(m.group(1)) if m else -1
# English "20 packets transmitted, 20 received, 0% packet loss" and Chinese
# "已接收 20" both put the count before/after the keyword; never let the
# regex capture the "0%" of the packet-loss clause.
m = re.search(r'(\d+)\s+(?:packets\s+)?received\b', txt)
if not m:
    m = re.search(r'(?:received|已接收)[^0-9]*(\d+)(?!\s*%)', txt)
recv = int(m.group(1)) if m else -1
if sent < 0:
    m = re.search(r'(\d+)\s*(?:packets\s+)?transmitted', txt)
    sent = int(m.group(1)) if m else -1
print(f"{sent} {recv}")
PY
}

# Extract a numeric field from `airoha_npu/telemetry` lines like `rro_drop[5]: 123`.
telemetry_field() {
	printf '%s\n' "$1" | awk -v k="$2:" '$1==k {print $2; exit}'
}

# Extract a `key: number` field from the first token_info block matching
# `/sys/kernel/debug/ieee80211/phy*/mt76/token_info`.
token_info_sum() {
	printf '%s\n' "$1" | sed -n 's/^[[:space:]]*token_count:[[:space:]]*\([0-9][0-9]*\).*/\1/p' | awk '{s+=$1} END{print s+0}'
}

# Measure p99 ping RTT (ms) from the probe netns to the router LAN IP while a
# forwarded UDP load runs through the DUT.  Locale-agnostic parser.
probe_latency_p99() {
	local gw="$1" dst="$2" seconds="$3"
	local plog
	plog="$TEMP_LOCAL_DIR/ab_ping_$$.log"
	sudo -n ip netns exec "$PROBE_NS" ping -c $((seconds * 10)) -i 0.1 "$dst" >"$plog" 2>&1 &
	local pp=$!
	probe_ns_udp_flow "$gw" 9999 "$seconds" 0
	wait "$pp" 2>/dev/null || true
	python3 - "$plog" <<'PY'
import re, sys
try:
    txt = open(sys.argv[1], encoding="utf-8", errors="replace").read()
except OSError:
    raise SystemExit
vals = [float(x) for x in re.findall(r'(?:time|时间)=([0-9.]+)\s*(?:ms|毫秒)', txt)]
if not vals:
    raise SystemExit
vals.sort()
idx = max(0, min(len(vals) - 1, int(__import__("math").ceil(0.99 * len(vals))) - 1))
print("%.3f" % vals[idx])
PY
}

# Measure p99 ping RTT (ms) from the probe netns to the router LAN IP while
# the host drives real TCP saturation through the router forward path
# (host -> router WAN -> DNAT -> iperf3 server inside the probe netns).
probe_loaded_p99() {
	local rwan="$1" dst="$2" seconds="$3"
	local plog clog pp
	plog="$TEMP_LOCAL_DIR/ab_load_ping_$$.log"
	clog="$TEMP_LOCAL_DIR/ab_load_iperf_$$.log"
	command -v iperf3 >/dev/null 2>&1 || { echo ""; return 0; }
	sudo -n ip netns exec "$PROBE_NS" ping -c $((seconds * 10)) -i 0.1 "$dst" >"$plog" 2>&1 &
	pp=$!
	iperf3 -c "$rwan" -p 5201 -P 4 -t "$seconds" >"$clog" 2>&1 &
	local ip_pid=$! ip_rc=0
	wait "$ip_pid" 2>/dev/null || ip_rc=$?
	wait "$pp" 2>/dev/null || true
	# Refuse to report an idle p99 as "loaded": require iperf3 to succeed and
	# actually transfer data through the router forward path.
	if [ "$ip_rc" -ne 0 ] || ! grep -Eq 'sender|receiver' "$clog" || ! grep -Eq '[1-9][0-9]*(\.0+)? [KMG]?Bytes' "$clog"; then
		echo ""; return 1
	fi
	python3 - "$plog" <<'PY'
import re, sys
try:
    txt = open(sys.argv[1], encoding="utf-8", errors="replace").read()
except OSError:
    raise SystemExit
vals = [float(x) for x in re.findall(r'(?:time|时间)=([0-9.]+)\s*(?:ms|毫秒)', txt)]
if not vals:
    raise SystemExit
vals.sort()
idx = max(0, min(len(vals) - 1, int(__import__("math").ceil(0.99 * len(vals))) - 1))
print("%.3f" % vals[idx])
PY
}

# Remove any ephemeral xr_hil_loaded_ab (or matching legacy untagged) rule from
# inet fw4 forward so repeated calls or aborted runs leave zero duplicates.
probe_loaded_del_fw_rule() {
	is_ipv4 "${PROBE_CLIENT_IP:-}" || return 0
	local ip_re="${PROBE_CLIENT_IP//./\\.}" rcmd
	rcmd=$(cat <<EOF
for h in \$(nft -a list chain inet fw4 forward 2>/dev/null | awk '
	(/xr_hil_loaded_ab/ || /iifname "wan" ip daddr ${ip_re} tcp dport 5201 accept/) && \$(NF-1) == "handle" && \$NF ~ /^[0-9]+\$/ {
		print \$NF
	}'); do
	nft delete rule inet fw4 forward handle "\$h" 2>/dev/null || true
done
EOF
)
	rsh_exec "$rcmd" >/dev/null 2>&1 || true
}

# Idempotently place the ephemeral accept rule tagged with
# comment "xr_hil_loaded_ab" into inet fw4 forward AFTER the last
# `flow add @ft` rule so WAN->LAN traffic enters hardware flow offload on the
# same path as production. Falls back to `insert` when no `flow add @ft` rule
# exists (e.g. flow offload disabled after `xr-ai-qos stop`).
probe_loaded_ensure_fw_rule() {
	is_ipv4 "${PROBE_CLIENT_IP:-}" || return 1
	probe_loaded_del_fw_rule
	local rcmd
	rcmd=$(cat <<EOF
fh=\$(nft -a list chain inet fw4 forward 2>/dev/null | awk '/flow add @ft/ && \$(NF-1) == "handle" && \$NF ~ /^[0-9]+\$/ { h = \$NF } END { print h }')
if [ -n "\$fh" ]; then
	nft add rule inet fw4 forward position "\$fh" iifname wan ip daddr ${PROBE_CLIENT_IP} tcp dport 5201 accept comment '"xr_hil_loaded_ab"'
else
	nft insert rule inet fw4 forward iifname wan ip daddr ${PROBE_CLIENT_IP} tcp dport 5201 accept comment '"xr_hil_loaded_ab"'
fi
EOF
)
	rsh_exec "$rcmd" >/dev/null 2>&1
}

# Read current heartbeat_ns from /var/run/xr-ai-qos/status.json (0 if absent).
aiqos_read_heartbeat() {
	[ "$DRY_RUN" -eq 0 ] || { echo "0"; return 0; }
	local hb
	hb="$(rsh_exec 'sed -n "s/.*\"heartbeat_ns\":[[:space:]]*\([0-9][0-9]*\).*/\1/p" /var/run/xr-ai-qos/status.json 2>/dev/null | head -n1' 2>/dev/null | tr -cd '0-9' || true)"
	printf '%s\n' "${hb:-0}"
}

# Bounded host-side readiness wait after `/etc/init.d/xr-ai-qos start` (or
# before active[7/7] Round 1). Avoids racing asynchronous procd launch and
# xr-npud's init_htb_tree() teardown/rebuild of wan qdisc.
# Router-side commands stay strictly POSIX (no grep -m1, no fractional sleep).
wait_aiqos_ready() {
	[ "$DRY_RUN" -eq 0 ] || return 0
	local timeout_s="${1:-15}" prev_hb="${2:-}"
	local max_tries=$((timeout_s * 2)) try=0 state hb
	while [ "$try" -lt "$max_tries" ]; do
		state="$(rsh_exec '
			pidof xr-npud >/dev/null 2>&1 || { echo "nopid"; exit 0; }
			qdma="$(uci -q get xr-ai-qos.main.qdma_shaping 2>/dev/null)"
			if [ "$qdma" != "0" ]; then
				tc qdisc show dev wan 2>/dev/null | grep -Eq "qdisc htb 1:.*offload" || { echo "nohtb"; exit 0; }
			fi
			hb="$(sed -n "s/.*\"heartbeat_ns\":[[:space:]]*\([0-9][0-9]*\).*/\1/p" /var/run/xr-ai-qos/status.json 2>/dev/null | head -n1)"
			echo "ok:${hb:-0}"
		' 2>/dev/null | tr -d '\r\n' || true)"
		case "$state" in
			ok:*)
				hb="${state#ok:}"
				if printf '%s' "$hb" | grep -Eq '^[1-9][0-9]*$' && { [ -z "$prev_hb" ] || [ "$prev_hb" = "0" ] || [ "$hb" != "$prev_hb" ]; }; then
					sleep 2
					return 0
				fi
				;;
		esac
		sleep 0.5
		try=$((try + 1))
	done
	info "wait_aiqos_ready: timed out after ${timeout_s}s (last='${state:-empty}', prev_hb='${prev_hb:-}')"
	return 1
}

# Bounded host-side wait after `/etc/init.d/xr-ai-qos stop` until wan qdisc
# returns to non-HTB (or timeout expires), avoiding torn-down qdisc transients.
wait_aiqos_stopped() {
	[ "$DRY_RUN" -eq 0 ] || return 0
	local timeout_s="${1:-10}"
	local max_tries=$((timeout_s * 2)) try=0 state
	while [ "$try" -lt "$max_tries" ]; do
		state="$(rsh_exec '
			if tc qdisc show dev wan 2>/dev/null | grep -Eq "qdisc htb 1:"; then
				echo "busy"
			else
				echo "stopped"
			fi
		' 2>/dev/null | tr -d '\r\n' || true)"
		if [ "$state" = "stopped" ]; then
			sleep 1
			return 0
		fi
		sleep 0.5
		try=$((try + 1))
	done
	info "wait_aiqos_stopped: timed out after ${timeout_s}s (last='${state:-empty}')"
	return 1
}

# Temporary DNAT + forward accept so the host can drive routed TCP saturation
# into an iperf3 server inside the probe netns (192.168.1.250:5201).
probe_loaded_setup() {
	local rwan
	rwan="$(rsh_exec 'ip -4 -o addr show dev wan 2>/dev/null | awk "{split(\$4,a,\"/\"); print a[1]; exit}"' 2>/dev/null | tr -d '[:space:]')"
	is_ipv4 "${rwan:-}" || return 1
	PROBE_RWAN="$rwan"
	probe_ns_setup || return 1
	rsh_exec 'nft delete table ip xr_hil_nat 2>/dev/null || true; nft add table ip xr_hil_nat; nft add chain ip xr_hil_nat prerouting "{ type nat hook prerouting priority dstnat - 10; policy accept; }"; nft add rule ip xr_hil_nat prerouting iifname wan tcp dport 5201 dnat to '"$PROBE_CLIENT_IP"':5201' >/dev/null 2>&1 || return 1
	if ! probe_loaded_ensure_fw_rule; then
		probe_loaded_teardown
		return 1
	fi
	sudo -n ip netns exec "$PROBE_NS" iperf3 -s -B "$PROBE_CLIENT_IP" -p 5201 >/dev/null 2>&1 &
	PROBE_IPERF_PID=$!
	sleep 1
	return 0
}

probe_loaded_teardown() {
	kill_netns_helper_pid "${PROBE_IPERF_PID:-}" "${PROBE_CLIENT_IP:+iperf3 -s -B ${PROBE_CLIENT_IP} -p 5201}"
	PROBE_IPERF_PID=""
	if [ -n "${PROBE_CLIENT_IP:-}" ]; then
		probe_loaded_del_fw_rule
		rsh_exec 'nft delete table ip xr_hil_nat 2>/dev/null || true' >/dev/null 2>&1 || true
	fi
}

# Parse the 99th percentile of flent's RRUL `Ping` series from a JSON result.
rrul_p99() {
	local f="$1"
	command -v python3 >/dev/null 2>&1 || return 2
	python3 - "$f" <<'PY'
import json, math, sys
try:
    with open(sys.argv[1], "r", encoding="utf-8") as fh:
        doc = json.load(fh)
except Exception:
    sys.exit(2)
vals = []
series = doc.get("series", {}) if isinstance(doc, dict) else {}
if isinstance(series, dict):
    for key, ser in series.items():
        if "ping" not in str(key).lower() or not isinstance(ser, dict):
            continue
        data = ser.get("data")
        if not isinstance(data, list):
            continue
        for row in data:
            if isinstance(row, (list, tuple)) and len(row) >= 2:
                try:
                    vals.append(float(row[1]))
                except (TypeError, ValueError):
                    pass
if not vals:
    sys.exit(2)
vals.sort()
idx = max(0, min(len(vals) - 1, int(math.ceil(0.99 * len(vals))) - 1))
print(f"{vals[idx]:.3f}")
PY
}

# ---------------------------------------------------------------------------
# Flash-safety static self-audit (scans executable code lines only; excludes
# comments so documentation of forbidden commands does not self-trigger).
# ---------------------------------------------------------------------------
run_audit_flash_safety() {
	local self="$0" hits
	echo "== Flash & Persistent-Write Safety Audit ($self) =="
	# Construct forbidden regex via concatenation so this line itself stays clean.
	local pat_sys="sys""upgrade"
	local pat_mtd="\bmtd\b"
	local pat_ubi="ubi""updatevol|ubi""mkvol|ubi""rmvol|ubi""rsvol|ubi""format"
	local pat_erase="flash_""erase"
	local pat_fw="fw_""setenv"
	local pat_uci="uci[[:space:]]+(-q[[:space:]]+)?com""mit"
	local pat_dd="dd.*(/dev/mmcblk|/dev/mtd|/dev/ubi)|of=/dev/(mmcblk|mtd|ubi)"
	local full_pat="(${pat_sys}|${pat_mtd}|${pat_ubi}|${pat_erase}|${pat_fw}|${pat_uci}|${pat_dd})"

	hits="$(awk '
		/^[[:space:]]*#/ { next }
		/pat_sys=|pat_mtd=|pat_ubi=|pat_erase=|pat_fw=|pat_uci=|pat_dd=/ { next }
		{ print NR ":" $0 }
	' "$self" | grep -E "$full_pat" || true)"

	if [ -n "$hits" ]; then
		fail "Forbidden persistent Flash / UCI-commit token detected:"
		printf '%s\n' "$hits" | sed 's/^/    /'
		return 1
	fi
	pass "0 Flash-write commands and 0 persistent uci-commit calls in executable code"
	return 0
}

# ---------------------------------------------------------------------------
# Host default route guard (must stay exclusively on wlan0 before & after).
# ---------------------------------------------------------------------------
check_host_default_route() {
	local phase="$1" routes dev_count non_wlan
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "host default route guard ($phase): dry-run mock verified ($HOST_DEFAULT_DEV only)"
		return 0
	fi
	if ! command -v ip >/dev/null 2>&1; then
		fail "host default route guard ($phase): 'ip' command not found"
		return 1
	fi
	routes="$(ip -4 route show default 2>/dev/null || true)"
	if [ -z "$routes" ]; then
		fail "host default route guard ($phase): no IPv4 default route found"
		return 1
	fi
	dev_count="$(printf '%s\n' "$routes" | wc -l | tr -d '[:space:]')"
	non_wlan="$(printf '%s\n' "$routes" | grep -Ev "dev ${HOST_DEFAULT_DEV}([[:space:]]|$)" || true)"
	if [ "$dev_count" -ne 1 ] || [ -n "$non_wlan" ]; then
		fail "host default route guard ($phase): default route not exclusively on $HOST_DEFAULT_DEV ($routes)"
		return 1
	fi
	pass "host default route guard ($phase): sole default route via $HOST_DEFAULT_DEV"
	return 0
}

# ---------------------------------------------------------------------------
# Remote command wrapper (RAM-only read/ephemeral commands; mocked in dry-run).
# ---------------------------------------------------------------------------
rsh_exec() {
	local cmd="$1"
	if [ "$DRY_RUN" -eq 1 ]; then
		printf 'DRY_RUN_MOCK_OK: %s\n' "$cmd"
		return 0
	fi
	# shellcheck disable=SC2086
	ssh $SSH_OPTS "$ROUTER_HOST" "$cmd"
}

cleanup() {
	local rc=$? p route_rc=0
	trap - EXIT INT TERM
	for p in $TEMP_FLOW_PIDS; do
		kill "$p" 2>/dev/null || true
	done
	if [ "$AIQOS_STOPPED" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
		rsh_exec '/etc/init.d/xr-ai-qos start >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
	fi
	if [ "$TEMP_QDISC_APPLIED" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
		rsh_exec 'tc qdisc replace dev wan root handle 8001: mq 2>/dev/null || true; /etc/init.d/xr-net-tuning reload 2>/dev/null || true' >/dev/null 2>&1 || true
	fi
	ecn_bidir_cleanup 2>/dev/null || true
	if [ -n "$TEMP_LOCAL_DIR" ]; then
		rm -rf "$TEMP_LOCAL_DIR" 2>/dev/null || true
	fi
	probe_loaded_teardown 2>/dev/null || true
	probe_ns_teardown 2>/dev/null || true
	if [ "$DRY_RUN" -eq 0 ] && [ "$LIVE_SESSION_STARTED" -eq 1 ] && [ "$POST_ROUTE_CHECKED" -eq 0 ]; then
		if ! check_host_default_route "post-run-cleanup"; then
			echo "ERROR: host default route guard failed during cleanup (must remain exclusively $HOST_DEFAULT_DEV)" >&2
			route_rc=1
		fi
	fi
	if [ "$route_rc" -ne 0 ] && [ "$rc" -eq 0 ]; then
		exit 1
	fi
	exit "$rc"
}
trap cleanup EXIT INT TERM

# ---------------------------------------------------------------------------
# Tier 1: Smoke (30 s static baseline)
# ---------------------------------------------------------------------------
run_tier_smoke() {
	echo "== Tier: SMOKE (30 s RAM-only Static Baseline) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "smoke[1/7]: MemTotal >= ${MEMTOTAL_MIN_KB} kB (+20 MiB DTS reclaim mock)"
		pass "smoke[2/7]: IRQ affinity airoha-soe->CPU3, TX bank1(.1/.5)->CPU3, CPU2 pure 1fc00000.pcie (mock)"
		pass "smoke[3/7]: Dual-core NPU NDBG H2(ETXF) + H5(ETX1) active, 8/8 harts traps=0 (mock)"
		pass "smoke[4/7]: 992-60 Generic Netlink airoha_ppe CMD_GET_STATS reachable (mock)"
		pass "smoke[5/7]: xr-box ai-qos self-test PASS (mock)"
		pass "smoke[6/7]: nct7802 hardware thermal/fan loop active (EN7581_I2C2_RST intact, mock)"
		pass "smoke[7/7]: /sys/fs/bpf/tc/globals pinned microtree maps present (mock)"
		return 0
	fi

	local mem_kb irq_dump ndbg_out ppe_sum aiqos_out fan_out
	mem_kb="$(rsh_exec "awk '/^MemTotal:/{print \$2}' /proc/meminfo" 2>/dev/null || echo 0)"
	if [ "${mem_kb:-0}" -ge "$MEMTOTAL_MIN_KB" ]; then
		pass "smoke[1/7]: MemTotal=${mem_kb} kB >= ${MEMTOTAL_MIN_KB} kB (+20 MiB DTS reclaim verified)"
	else
		fail "smoke[1/7]: MemTotal=${mem_kb} kB < ${MEMTOTAL_MIN_KB} kB"
	fi

	irq_dump="$(rsh_exec 'for i in $(awk "/airoha-soe|1fc00000\.pcie|airoha_eth/{gsub(/:/,\"\",\$1); print \$1}" /proc/interrupts); do printf "%s:%s:%s\n" "$i" "$(cat /proc/irq/$i/smp_affinity_list 2>/dev/null)" "$(awk -v id="$i:" "\$1==id{print \$NF}" /proc/interrupts)"; done' 2>/dev/null || true)"
	if printf '%s\n' "$irq_dump" | grep -Eq ':3:.*airoha-soe' &&
	   printf '%s\n' "$irq_dump" | grep -Eq ':2:.*1fc00000\.pcie' &&
	   ! printf '%s\n' "$irq_dump" | grep -Ev '1fc00000\.pcie|mt7996e' | grep -Eq ':2:'; then
		pass "smoke[2/7]: IRQ affinity airoha-soe->CPU3 and CPU2 dedicated to 1fc00000.pcie"
	else
		fail "smoke[2/7]: IRQ affinity mismatch ($irq_dump)"
	fi

	ndbg_out="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/ndbg 2>/dev/null || xr-box ctl show 2>/dev/null || true')"
	if printf '%s\n' "$ndbg_out" | grep -Eq 'ETX1|H5Work' &&
	   ! printf '%s\n' "$ndbg_out" | grep -Eq 'traps=[1-9]'; then
		pass "smoke[3/7]: Dual-core NPU NDBG (H2 ETXF + H5 ETX1) active with traps=0"
	else
		fail "smoke[3/7]: NDBG missing ETX1/H5 counters or traps!=0"
	fi

	ppe_sum="$(rsh_exec 'cat /sys/kernel/debug/ppe/summary 2>/dev/null || true')"
	if printf '%s\n' "$ppe_sum" | grep -q 'reweight_ok' &&
	   printf '%s\n' "$ppe_sum" | grep -q 'migrate_host_ok'; then
		pass "smoke[4/7]: 992-60 Generic Netlink airoha_ppe stats exposed in /sys/kernel/debug/ppe/summary"
	else
		fail "smoke[4/7]: 992-60 PPE summary stats missing"
	fi

	aiqos_out="$(rsh_exec 'xr-box ai-qos self-test 2>&1 || true')"
	if printf '%s\n' "$aiqos_out" | grep -Eiq 'pass|ok'; then
		pass "smoke[5/7]: xr-box ai-qos self-test passed"
	else
		fail "smoke[5/7]: xr-box ai-qos self-test failed ($aiqos_out)"
	fi

	fan_out="$(rsh_exec 'for d in /sys/class/hwmon/hwmon*; do [ "$(cat "$d/name" 2>/dev/null)" = "nct7802" ] && echo "found:$(cat "$d/pwm1_enable" 2>/dev/null):$(cat "$d/fan1_input" 2>/dev/null)"; done' 2>/dev/null || true)"
	if printf '%s\n' "$fan_out" | grep -Eq '^found:[12]:[1-9]'; then
		pass "smoke[6/7]: nct7802 hardware thermal/fan loop healthy ($fan_out)"
	else
		fail "smoke[6/7]: nct7802 hwmon missing or fan stopped ($fan_out)"
	fi

	if rsh_exec '[ -e /sys/fs/bpf/tc/globals/xr_aiqos_cfg ] && [ -e /sys/fs/bpf/tc/globals/xr_model_nodes ]' 2>/dev/null; then
		pass "smoke[7/7]: TC-BPF microtree pinned maps present under /sys/fs/bpf/tc/globals/"
	else
		skip "smoke[7/7]: TC-BPF microtree maps not pinned yet (ai-qos disabled in default RAM image)"
	fi

	# Read-only observability line for idle AQM/MIB13 state (does not alter 9/9 count).
	local aqm_obs
	aqm_obs="$(rsh_exec '
		if [ -f /var/run/xr-ai-qos/status.json ]; then
			mib13="$(sed -n "s/.*\"mib13\":[[:space:]]*\"\([^\"]*\)\".*/\1/p" /var/run/xr-ai-qos/status.json 2>/dev/null | head -n1)"
			cong="$(sed -n "s/.*\"aqm_congested\":[[:space:]]*\([a-zA-Z0-9]*\).*/\1/p" /var/run/xr-ai-qos/status.json 2>/dev/null | head -n1)"
			printf "mib13=%s aqm_congested=%s\n" "${mib13:-unknown}" "${cong:-unknown}"
		fi
	' 2>/dev/null | tr -d '\r' || true)"
	if [ -n "$aqm_obs" ]; then
		info "smoke[obs]: xr-ai-qos status.json ${aqm_obs}"
	fi
}

# ---------------------------------------------------------------------------
# Tier 2: Active (5 min loaded acceptance + 5 hardware pre-validation gates)
# ---------------------------------------------------------------------------
run_tier_active() {
	echo "== Tier: ACTIVE (5 min Loaded Acceptance & Silicon Pre-Validation) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "active[1/7]: 992-60 live PPE flow reweight_ok >= 1 with zero flow tear (mock)"
		if [ "$ECN_BIDIR" -eq 1 ]; then
			pass "active[2/7]: IB2_DSCP wire ECN CE(11) true bidir UDP echo + dual-direction PPE BND probe (ipvlan mode l2, mock)"
		else
			pass "active[2/7]: IB2_DSCP wire ECN CE(11) preservation probe (ipvlan mode l2, mock)"
		fi
		pass "active[3/7]: SOE RX10 real IPsec encrypt/decrypt self-check + RCU grace esp-hw-offload restore (mock)"
		pass "active[4/7]: QDMA1 WAN LRO 8-ring (rings 23..30, no ring 31 blackhole) check (mock)"
		pass "active[5/7]: 10G HTB ceil borrowing & 64 KiB token bucket verification (mock)"
		if [ "$REQUIRE_STA" -eq 1 ]; then
			pass "active[6/7]: --require-sta gate verified (dry-run mock STA present; live enforces rc=3 on absent STA)"
		else
			pass "active[6/7]: NPU H2+H5 dual-core concurrent token conservation & RRO_BAND2 check (mock)"
		fi
		pass "active[7/7]: RRUL loaded ai-qos ON vs OFF p99 RTT comparison (mock)"
		return 0
	fi

	# Prerequisites for quantitative active probes: local temp dir + router LAN IP.
	router_ip="${ROUTER_HOST#*@}"
	if [ -z "$TEMP_LOCAL_DIR" ]; then
		TEMP_LOCAL_DIR="$(mktemp -d "${TMPDIR:-/tmp}/xr1710g-hil.XXXXXX" 2>/dev/null || true)"
	fi
	if [ -z "$TEMP_LOCAL_DIR" ]; then
		incomplete "active[live]: cannot create local temp dir; all live active probes unmeasured"
		return 0
	fi

	# 1. Live PPE 992-60 reweight_ok delta under a real forwarded LAN->WAN flow.
	local rw_before rw_after enabled dry_run gw ping_log psent precv gate_rules
	rw_before="$(rsh_exec "awk '/reweight_ok/{print \$2}' /sys/kernel/debug/ppe/summary 2>/dev/null | head -n1" 2>/dev/null || true)"
	enabled="$(rsh_exec 'uci -q get xr-ai-qos.main.enabled 2>/dev/null' 2>/dev/null || true)"
	dry_run="$(rsh_exec 'uci -q get xr-ai-qos.main.dry_run 2>/dev/null' 2>/dev/null || true)"
	gw="$(wan_gateway | tr -d '[:space:]')"
	if ! is_uint "$rw_before"; then
		incomplete "active[1/7]: PPE summary reweight_ok counter unavailable (got '${rw_before:-}')"
	elif [ "$enabled" != "1" ] || [ "$dry_run" != "0" ]; then
		incomplete "active[1/7]: xr-ai-qos not live (enabled='${enabled:-}', dry_run='${dry_run:-}'); cannot verify live reweight_ok delta"
	elif ! is_ipv4 "$gw"; then
		incomplete "active[1/7]: no IPv4 WAN default gateway; cannot generate WAN-bound probe flow"
	elif ! command -v ping >/dev/null 2>&1 || ! command -v python3 >/dev/null 2>&1; then
		incomplete "active[1/7]: host ping/python3 missing; cannot generate probe flow"
	elif ! probe_ns_setup; then
		incomplete "active[1/7]: cannot create host LAN probe netns (needs passwordless sudo and $PROBE_LAN_IF); forwarded probe flow unmeasured"
	else
		gate_rules="$(rsh_exec 'nft list table inet fw4 2>/dev/null || true' 2>/dev/null || true)"
		if ! printf '%s\n' "$gate_rules" | grep -Eq 'mark & 0x(2|6)0000000'; then
			fail "active[1/7]: fw4 flow-offload delay gate (meta mark & 0x20000000 or 0x60000000) is absent; PPE binds flows before br-lan TC-BPF classification so Genl reweight can never match"
		else
			# Contract 2: gate_pkts=16 -> probe burst must send >= 24 packets.
			ping_log="$TEMP_LOCAL_DIR/ping-active1.log"
			sudo -n ip netns exec "$PROBE_NS" ping -c "$ACTIVE1_PROBE_PKTS" -i 0.2 "$router_ip" >"$ping_log" 2>&1 &
			TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
			probe_ns_udp_flow "$gw" 9999 7 0
			wait "$!" 2>/dev/null || true
			rw_after="$(rsh_exec "awk '/reweight_ok/{print \$2}' /sys/kernel/debug/ppe/summary 2>/dev/null | head -n1" 2>/dev/null || true)"
			read -r psent precv < <(ping_received_loss "$ping_log")
			if ! is_uint "$rw_after"; then
				incomplete "active[1/7]: reweight_ok counter unavailable after probe"
			elif [ "${psent:-0}" -lt "$ACTIVE1_PROBE_PKTS" ] || [ "${precv:-0}" -ne "${psent:-0}" ]; then
				fail "active[1/7]: probe flow suffered packet loss during 992-60 live reweight (sent=${psent:-?} recv=${precv:-?}, required>=${ACTIVE1_PROBE_PKTS})"
			elif [ "$rw_after" -gt "$rw_before" ]; then
				pass "active[1/7]: PPE 992-60 live reweight_ok delta=$((rw_after - rw_before)) (before=${rw_before}, after=${rw_after}); forwarded probe flow ${precv}/${psent} (>=24 pkts, Contract 2 gate_pkts=16) 0% loss"
			else
				fail "active[1/7]: reweight_ok did not advance (before=${rw_before}, after=${rw_after}) under live ai-qos + forwarded UDP load"
			fi
		fi
	fi

	# 2. IB2_DSCP wire ECN CE(0x3) preservation probe: forwarded LAN->WAN flow
	# captured on the host uplink with AF_PACKET (router tcpdump not required).
	local cap tos_count bad_ecn ce_ok hex cap_pid host_wan_ip cap_py
	if ! command -v python3 >/dev/null 2>&1; then
		incomplete "active[2/7]: host python3 missing; cannot generate ECN CE probe packets"
	elif ! is_ipv4 "$gw"; then
		incomplete "active[2/7]: no IPv4 WAN default gateway for ECN probe"
	elif ! probe_ns_setup; then
		incomplete "active[2/7]: cannot create host LAN probe netns (needs passwordless sudo and $PROBE_LAN_IF); ECN preservation unmeasured"
	else
		host_wan_ip="$(ip -4 -o addr show dev "$HOST_DEFAULT_DEV" 2>/dev/null | awk '{split($4,a,"/"); print a[1]; exit}')"
		if ! is_ipv4 "${host_wan_ip:-}"; then
			incomplete "active[2/7]: host $HOST_DEFAULT_DEV has no IPv4 address; cannot capture forwarded probe on host uplink"
		else
			cap="$TEMP_LOCAL_DIR/ecn-capture.txt"
			cap_py='
import socket, struct, sys, time
dev, want_dst, want_port, out, dur = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], float(sys.argv[5])
dst_ip = socket.inet_aton(want_dst)
s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.ntohs(0x0003))
s.bind((dev, 0)); s.settimeout(0.3)
t0 = time.time(); tos_list = []
while time.time() - t0 < dur:
    try: frame, addr = s.recvfrom(4096)
    except socket.timeout: continue
    if addr[2] == socket.PACKET_OUTGOING or len(frame) < 42: continue
    if struct.unpack("!H", frame[12:14])[0] != 0x0800: continue
    ip = frame[14:]
    ihl = (ip[0] & 0xf) * 4
    if ip[9] != 17 or ip[16:20] != dst_ip: continue
    udp = ip[ihl:]
    if len(udp) < 4: continue
    if want_port > 0 and struct.unpack("!H", udp[2:4])[0] != want_port: continue
    if want_port < 0 and struct.unpack("!H", udp[0:2])[0] != -want_port: continue
    tos_list.append(ip[1])
open(out, "w").write("total=%d ce_ok=%d sample=%s\n" % (len(tos_list), sum(1 for t in tos_list if (t & 3) == 3), [hex(t) for t in tos_list[:10]]))
'
			sudo -n python3 -c "$cap_py" "$HOST_DEFAULT_DEV" "$host_wan_ip" 9999 "$cap" 5 &
			cap_pid=$!
			TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $cap_pid"
			sleep 0.5
			probe_ns_udp_flow "$host_wan_ip" 9999 3 0x03
			wait "$cap_pid" 2>/dev/null || true
			if [ ! -s "$cap" ]; then
				incomplete "active[2/7]: no forwarded WAN capture observed on $HOST_DEFAULT_DEV; ECN preservation unmeasured"
			else
				tos_count="$(sed -n 's/.*total=\([0-9]*\).*/\1/p' "$cap" | head -1)"
				ce_ok="$(sed -n 's/.*ce_ok=\([0-9]*\).*/\1/p' "$cap" | head -1)"
				bad_ecn=$(( ${tos_count:-0} - ${ce_ok:-0} ))
				if [ "${tos_count:-0}" -lt 5 ]; then
					incomplete "active[2/7]: too few forwarded packets captured (total=${tos_count:-0}); ECN preservation unmeasured"
				elif [ "$bad_ecn" -gt 0 ]; then
					fail "active[2/7]: ECN CE bits stripped on $bad_ecn/$tos_count forwarded WAN packets (PPE IB2_DSCP rewrite regression): $(cat "$cap")"
				elif [ "$ECN_BIDIR" -eq 1 ]; then
					# True bidirectional ECN CE preservation check for 996-07
					# hw_dscp_valid: install temporary RAM-only DNAT + forward
					# accept on DUT, run a lightweight UDP echo server inside
					# PROBE_NS (IP_TOS=0xbb), and send/recv on host wlan0
					# (IP_TOS=0x6b) so conntrack reaches ESTABLISHED and PPE
					# creates hardware BND entries in BOTH directions.
					local rev_cap rep_cap echo_stats cli_stats ppe_entries
					local rev_total rev_ce rev_bad rep_total rep_ce rep_bad
					local rev_pid rep_pid rev_rwan echo_py bidir_send_py
					local cli_sent cli_recvd cli_sport echo_replied
					local ppe_w2l_bnd ppe_l2w_bnd ppe_unb_hits
					rev_cap="$TEMP_LOCAL_DIR/ecn-rev-capture.txt"
					rep_cap="$TEMP_LOCAL_DIR/ecn-reply-capture.txt"
					echo_stats="$TEMP_LOCAL_DIR/ecn-echo-stats.txt"
					cli_stats="$TEMP_LOCAL_DIR/ecn-client-stats.txt"
					rev_rwan="$(rsh_exec "ip -4 -o addr show dev wan 2>/dev/null | awk '{split(\$4,a,\"/\"); print a[1]; exit}'" 2>/dev/null | tr -d '[:space:]' || true)"
					if ! is_ipv4 "${rev_rwan:-}"; then
						incomplete "active[2/7]: forward ECN OK ($ce_ok/$tos_count) but DUT wan has no IPv4 address for bidirectional WAN<->LAN echo (--ecn-bidir)"
					else
						ECN_BIDIR_NFT_ACTIVE=1
						if ! rsh_exec "nft delete table ip xr_hil_ecn_nat 2>/dev/null || true; nft add table ip xr_hil_ecn_nat && nft 'add chain ip xr_hil_ecn_nat prerouting { type nat hook prerouting priority dstnat; policy accept; }' && nft add rule ip xr_hil_ecn_nat prerouting iifname wan udp dport 9998 dnat to ${PROBE_CLIENT_IP}:9998 && nft insert rule inet fw4 forward iifname wan ip daddr ${PROBE_CLIENT_IP} udp dport 9998 accept comment '\"xr_hil_ecn_bidir\"'" >/dev/null 2>&1; then
							ecn_bidir_cleanup
							incomplete "active[2/7]: forward ECN OK ($ce_ok/$tos_count) but failed to install temporary WAN->LAN DNAT rule on DUT (--ecn-bidir)"
						else
							echo_py='
import os, signal, socket, sys, time
tag, bind_ip, port, tos_s, dur, out = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], float(sys.argv[5]), sys.argv[6]
stop = False
def _stop(_sig, _frm):
    global stop
    stop = True
signal.signal(signal.SIGTERM, _stop)
signal.signal(signal.SIGINT, _stop)
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.IPPROTO_IP, socket.IP_TOS, int(tos_s, 0))
s.bind((bind_ip, port))
s.settimeout(0.25)
t0 = time.time()
replied = 0
try:
    while not stop and time.time() - t0 < dur:
        try:
            data, addr = s.recvfrom(2048)
        except socket.timeout:
            continue
        except OSError:
            break
        try:
            s.sendto(data, addr)
            replied += 1
        except OSError:
            pass
finally:
    try:
        tmp = out + ".tmp"
        with open(tmp, "w") as fh:
            fh.write(f"replied={replied}\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, out)
    except OSError:
        pass
    try:
        s.close()
    except OSError:
        pass
'
							bidir_send_py='
import socket, sys, time
src_ip, pref_sport, dst_ip, dst_port, tos_s, dur, out = sys.argv[1], int(sys.argv[2]), sys.argv[3], int(sys.argv[4]), sys.argv[5], float(sys.argv[6]), sys.argv[7]
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.setsockopt(socket.IPPROTO_IP, socket.IP_TOS, int(tos_s, 0))
try:
    s.bind((src_ip, pref_sport))
except OSError:
    s.bind((src_ip, 0))
sport = s.getsockname()[1]
s.setblocking(False)
t0 = time.time()
payload = b"xr1710g-ecn-bidir-probe"
sent = 0
recvd = 0
while time.time() - t0 < dur:
    try:
        s.sendto(payload, (dst_ip, dst_port))
        sent += 1
    except OSError:
        pass
    while True:
        try:
            s.recvfrom(2048)
            recvd += 1
        except (BlockingIOError, InterruptedError):
            break
        except OSError:
            break
    time.sleep(0.007)
t_drain = time.time() + 0.3
while time.time() < t_drain:
    try:
        s.recvfrom(2048)
        recvd += 1
    except (BlockingIOError, InterruptedError):
        time.sleep(0.01)
    except OSError:
        break
open(out, "w").write(f"sent={sent} recvd={recvd} sport={sport}\n")
'
							sudo -n ip netns exec "$PROBE_NS" python3 -c "$echo_py" "xr1710g-ecn-echo ${PROBE_CLIENT_IP}:9998" "$PROBE_CLIENT_IP" 9998 0xbb 6 "$echo_stats" &
							ECN_BIDIR_ECHO_PID=$!
							TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $ECN_BIDIR_ECHO_PID"
							sudo -n ip netns exec "$PROBE_NS" python3 -c "$cap_py" "$PROBE_MV" "$PROBE_CLIENT_IP" 9998 "$rev_cap" 5 &
							rev_pid=$!
							TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $rev_pid"
							sudo -n python3 -c "$cap_py" "$HOST_DEFAULT_DEV" "$host_wan_ip" -9998 "$rep_cap" 5 &
							rep_pid=$!
							TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $rep_pid"
							sleep 0.4
							python3 -c "$bidir_send_py" "$host_wan_ip" 44444 "$rev_rwan" 9998 0x6b 3 "$cli_stats"
							# Snapshot PPE hardware table while both directions are still bound.
							ppe_entries="$(rsh_exec 'cat /sys/kernel/debug/ppe/entries 2>/dev/null || true' 2>/dev/null || true)"
							wait "$rev_pid" 2>/dev/null || true
							wait "$rep_pid" 2>/dev/null || true
							ecn_bidir_cleanup
							cli_sent="$([ -s "$cli_stats" ] && sed -n 's/.*sent=\([0-9]*\).*/\1/p' "$cli_stats" 2>/dev/null | head -1 || true)"
							cli_recvd="$([ -s "$cli_stats" ] && sed -n 's/.*recvd=\([0-9]*\).*/\1/p' "$cli_stats" 2>/dev/null | head -1 || true)"
							cli_sport="$([ -s "$cli_stats" ] && sed -n 's/.*sport=\([0-9]*\).*/\1/p' "$cli_stats" 2>/dev/null | head -1 || true)"
							echo_replied="$([ -s "$echo_stats" ] && sed -n 's/.*replied=\([0-9]*\).*/\1/p' "$echo_stats" 2>/dev/null | head -1 || true)"
							if [ ! -s "$rev_cap" ] || [ ! -s "$rep_cap" ]; then
								incomplete "active[2/7]: forward ECN OK ($ce_ok/$tos_count) but bidirectional capture empty (rev_file=$([ -s "$rev_cap" ] && echo ok || echo empty), rep_file=$([ -s "$rep_cap" ] && echo ok || echo empty), echo_replied=${echo_replied:-0}, cli_recvd=${cli_recvd:-0}; --ecn-bidir)"
							else
								rev_total="$(sed -n 's/.*total=\([0-9]*\).*/\1/p' "$rev_cap" | head -1)"
								rev_ce="$(sed -n 's/.*ce_ok=\([0-9]*\).*/\1/p' "$rev_cap" | head -1)"
								rev_bad=$(( ${rev_total:-0} - ${rev_ce:-0} ))
								rep_total="$(sed -n 's/.*total=\([0-9]*\).*/\1/p' "$rep_cap" | head -1)"
								rep_ce="$(sed -n 's/.*ce_ok=\([0-9]*\).*/\1/p' "$rep_cap" | head -1)"
								rep_bad=$(( ${rep_total:-0} - ${rep_ce:-0} ))
								ppe_w2l_bnd=0
								ppe_l2w_bnd=0
								ppe_unb_hits=0
								if [ -n "$ppe_entries" ] && [ -n "${cli_sport:-}" ]; then
									local re_host_ip re_rwan_ip re_probe_ip
									re_host_ip="$(esc_re "$host_wan_ip")"
									re_rwan_ip="$(esc_re "$rev_rwan")"
									re_probe_ip="$(esc_re "$PROBE_CLIENT_IP")"
									ppe_w2l_bnd="$(printf '%s\n' "$ppe_entries" | grep -cE " BND .* (orig=${re_host_ip}:${cli_sport}->${re_rwan_ip}:9998|new=${re_host_ip}:${cli_sport}->${re_probe_ip}:9998)" 2>/dev/null || true)"
									ppe_l2w_bnd="$(printf '%s\n' "$ppe_entries" | grep -cE " BND .* (orig=${re_probe_ip}:9998->${re_host_ip}:${cli_sport}|new=${re_rwan_ip}:9998->${re_host_ip}:${cli_sport})" 2>/dev/null || true)"
									ppe_unb_hits="$(printf '%s\n' "$ppe_entries" | grep -cE " UNB .*(orig=|new=|->)(${re_host_ip}:${cli_sport}|${re_probe_ip}:9998|${re_rwan_ip}:9998)" 2>/dev/null || true)"
								fi
								if [ "${rev_total:-0}" -lt 5 ]; then
									incomplete "active[2/7]: forward ECN OK ($ce_ok/$tos_count) but reverse WAN->LAN echo sample too small (total=${rev_total:-0})"
								elif [ "$rev_bad" -gt 0 ]; then
									fail "active[2/7]: reverse WAN->LAN ECN CE stripped on $rev_bad/$rev_total packets (996-07 hw_dscp_valid regression): $(cat "$rev_cap")"
								elif [ "${rep_total:-0}" -lt 5 ] || [ "${cli_recvd:-0}" -lt 5 ]; then
									incomplete "active[2/7]: forward ECN OK ($ce_ok/$tos_count) and WAN->LAN OK ($rev_ce/$rev_total), but LAN->WAN echo reply sample too small (rep_total=${rep_total:-0}, cli_recvd=${cli_recvd:-0}, echo_replied=${echo_replied:-0})"
								elif [ "$rep_bad" -gt 0 ]; then
									fail "active[2/7]: LAN->WAN echo reply ECN CE stripped on $rep_bad/$rep_total packets: $(cat "$rep_cap")"
								elif [ -z "$ppe_entries" ]; then
									incomplete "active[2/7]: bidirectional ECN CE preserved (fwd $ce_ok/$tos_count, rev $rev_ce/$rev_total, reply $rep_ce/$rep_total) but /sys/kernel/debug/ppe/entries unreadable; cannot prove PPE hardware BND (--ecn-bidir)"
								elif [ "${ppe_w2l_bnd:-0}" -lt 1 ] || [ "${ppe_l2w_bnd:-0}" -lt 1 ]; then
									incomplete "active[2/7]: bidirectional ECN CE packets OK (rev $rev_ce/$rev_total, reply $rep_ce/$rep_total) but PPE hardware BND missing (wan2lan_bnd=${ppe_w2l_bnd:-0}, lan2wan_bnd=${ppe_l2w_bnd:-0}, unb_hits=${ppe_unb_hits:-0}); flow stayed on slow path — refusing false PASS (--ecn-bidir)"
								else
									pass "active[2/7]: true bidirectional ECN CE preserved with dual-direction PPE BND (fwd $ce_ok/$tos_count, wan2lan $rev_ce/$rev_total, lan2wan $rep_ce/$rep_total, cli ${cli_recvd}/${cli_sent:-0}, bnd w2l=${ppe_w2l_bnd} l2w=${ppe_l2w_bnd})"
								fi
							fi
						fi
					fi
				else
					pass "active[2/7]: forwarded WAN capture preserved ECN CE bits on $ce_ok/$tos_count packets (DSCP rewritten by classifier is expected; $(cat "$cap"))"
				fi
			fi
		fi
	fi

	# 3. SOE RX10: ephemeral offloaded ESP SA + real encrypted traffic in both
	# directions (host <-> router WAN).  Normal completions arrive via QDMA RX
	# (the airoha-soe IRQ carries only error/sequence events), so the proof is
	# the offloaded xfrm SA lifetime counter advancing.
	local soe_xfrm off_out off_in rwan hip soe_key spi_out=0x1001 spi_in=0x1002
	local in_before in_after in_delta
	rwan="$(rsh_exec 'ip -4 -o addr show dev wan 2>/dev/null | awk "{split(\$4,a,\"/\"); print a[1]; exit}"' 2>/dev/null | tr -d '[:space:]')"
	hip="$(ip -4 -o addr show dev "$HOST_DEFAULT_DEV" 2>/dev/null | awk '{split($4,a,"/"); print a[1]; exit}')"
	if ! is_ipv4 "${rwan:-}" || ! is_ipv4 "${hip:-}"; then
		incomplete "active[3/7]: router WAN or host $HOST_DEFAULT_DEV IPv4 address unavailable; SOE RX10 unmeasured"
	elif ! command -v sudo >/dev/null 2>&1 || ! sudo -n true 2>/dev/null; then
		incomplete "active[3/7]: passwordless sudo required to program host xfrm probe SAs"
	elif ! rsh_exec 'command -v xr-box >/dev/null 2>&1 && [ -d /sys/class/net/wan ]' >/dev/null 2>&1; then
		incomplete "active[3/7]: router xr-box or wan netdev missing; SOE RX10 unmeasured"
	else
		local esp_orig_state esp_restore_res esp_final_state soe_dmesg_base_ts soe_dmesg_bad
		local soe_dmesg_base_rc=0 soe_dmesg_rc=0
		local soe_probe_status="incomplete" soe_probe_msg=""
		esp_orig_state="$(rsh_exec 'ethtool -k wan 2>/dev/null | sed -n "s/^[[:space:]]*esp-hw-offload:[[:space:]]*\([a-z]*\).*/\1/p" | head -n1' 2>/dev/null | tr -d '[:space:]' || true)"
		soe_dmesg_base_ts="$(dmesg_tail_ts)" || soe_dmesg_base_rc=$?
		if [ "$soe_dmesg_base_rc" -ne 0 ]; then
			info "active[3/7]: failed to capture dmesg baseline timestamp (rc=${soe_dmesg_base_rc}); incremental dmesg check invalid"
		fi
		soe_key="0x$(python3 -c 'import secrets; print(secrets.token_hex(20))')"
		rsh_exec "printf '%s\n' '$soe_key' > /tmp/soe.key; xr-box soe-ipsec rollback >/dev/null 2>&1 || true; ethtool -K wan esp-hw-offload on >/dev/null 2>&1 || true; xr-box soe-ipsec install --dev wan --local $rwan --remote $hip --spi-out $spi_out --spi-in $spi_in --key-file /tmp/soe.key" >/dev/null 2>&1 || true
		sudo -n ip xfrm state add src "$hip" dst "$rwan" proto esp spi "$spi_in" mode tunnel aead 'rfc4106(gcm(aes))' "$soe_key" 128 2>/dev/null || true
		sudo -n ip xfrm state add src "$rwan" dst "$hip" proto esp spi "$spi_out" mode tunnel aead 'rfc4106(gcm(aes))' "$soe_key" 128 2>/dev/null || true
		sudo -n ip xfrm policy add src "$hip/32" dst "$rwan/32" dir out tmpl src "$hip" dst "$rwan" proto esp spi "$spi_in" mode tunnel 2>/dev/null || true
		sudo -n ip xfrm policy add src "$rwan/32" dst "$hip/32" dir in tmpl src "$rwan" dst "$hip" proto esp spi "$spi_out" mode tunnel 2>/dev/null || true
		rsh_exec "while hs=\$(nft -a list chain inet fw4 input 2>/dev/null | sed -n 's/.*ip saddr $hip ip protocol \(esp\|icmp\) accept.*# handle \([0-9][0-9]*\).*/\2/p'); do for h in \$hs; do nft delete rule inet fw4 input handle \"\$h\" 2>/dev/null || break; done; [ -z \"\$hs\" ] && break; done; nft insert rule inet fw4 input iifname wan ip saddr $hip ip protocol esp accept; nft insert rule inet fw4 input iifname wan ip saddr $hip ip protocol icmp accept" >/dev/null 2>&1 || true
		soe_xfrm="$(rsh_exec 'ip -s xfrm state list nokeys 2>/dev/null || true' 2>/dev/null || true)"
		in_before="$(printf '%s\n' "$soe_xfrm" | awk '/crypto offload parameters:.*dir in/{f=1} /crypto offload parameters:.*dir out/{f=0} f && match($0, /[0-9]+\(packets\)/){v=substr($0, RSTART, RLENGTH); gsub(/\(packets\)/, "", v); print v; exit}')"
		ping -c 5 -i 0.1 -W 1 "$rwan" >/dev/null 2>&1 || true
		sleep 1
		soe_xfrm="$(rsh_exec 'ip -s xfrm state list nokeys 2>/dev/null || true' 2>/dev/null || true)"
		off_out="$(printf '%s\n' "$soe_xfrm" | grep -cE 'crypto offload parameters:.*dir out' 2>/dev/null || true)"
		off_in="$(printf '%s\n' "$soe_xfrm" | grep -cE 'crypto offload parameters:.*dir in' 2>/dev/null || true)"
		in_after="$(printf '%s\n' "$soe_xfrm" | awk '/crypto offload parameters:.*dir in/{f=1} /crypto offload parameters:.*dir out/{f=0} f && match($0, /[0-9]+\(packets\)/){v=substr($0, RSTART, RLENGTH); gsub(/\(packets\)/, "", v); print v; exit}' || true)"
		if [ "${off_out:-0}" -lt 1 ] || [ "${off_in:-0}" -lt 1 ]; then
			soe_probe_status="fail"
			soe_probe_msg="SOE xfrm state lacks packet-offload SAs (out=${off_out:-0}, in=${off_in:-0})"
		elif ! is_uint "${in_before:-}" || ! is_uint "${in_after:-}"; then
			soe_probe_status="incomplete"
			soe_probe_msg="xfrm SA packet counters unavailable (before='${in_before:-}', after='${in_after:-}')"
		else
			in_delta=$((in_after - in_before))
			if [ "$in_delta" -gt 0 ]; then
				soe_probe_status="pass"
				soe_probe_msg="offload SAs out=$off_out in=$off_in, inbound SA packets ${in_before}->${in_after}, delta=$in_delta"
			else
				soe_probe_status="incomplete"
				soe_probe_msg="offloaded inbound SA counter did not advance during encrypted traffic (before=${in_before}, after=${in_after}); RX10 not exercised"
			fi
		fi
		rsh_exec 'xr-box soe-ipsec rollback >/dev/null 2>&1 || true; rm -f /tmp/soe.key' >/dev/null 2>&1 || true
		# Only restore esp-hw-offload to off if it was originally off.
		# After rollback, airoha_soe decrements soe_xfrm_state_count in an async
		# RCU callback (xdo_dev_state_free). Run the fractional sleep grace wait
		# and retry loop on the host side because OpenWrt BusyBox defaults to
		# BUSYBOX_DEFAULT_FLOAT_DURATION=n (no fractional sleep). Use POSIX sed
		# instead of grep -m1 on the router.
		local esp_restored=1
		esp_final_state="${esp_orig_state:-unknown}"
		if [ "$esp_orig_state" = "off" ]; then
			local esp_try esp_line
			esp_restored=0
			sleep 0.25
			esp_line=""
			for esp_try in 1 2 3 4 5 6 7 8 9 10; do
				esp_line="$(rsh_exec '
					line="$(ethtool -k wan 2>/dev/null | sed -n "/^[[:space:]]*esp-hw-offload:/{p;q;}")"
					case "$line" in
						*"esp-hw-offload: off"*)
							printf "%s\n" "$line"
							exit 0
							;;
						*"on [requested off]"*)
							ethtool -K wan esp-hw-offload on >/dev/null 2>&1 || true
							ethtool -K wan esp-hw-offload off >/dev/null 2>&1 || true
							;;
						*)
							ethtool -K wan esp-hw-offload off >/dev/null 2>&1 || true
							;;
					esac
					ethtool -k wan 2>/dev/null | sed -n "/^[[:space:]]*esp-hw-offload:/{p;q;}"
				' 2>/dev/null | tr -d '\r' | tail -n1 || true)"
				case "$esp_line" in
					*"esp-hw-offload: off"*)
						esp_restored=1
						esp_final_state="off"
						break
						;;
				esac
				[ "$esp_try" -lt 10 ] && sleep 0.2
			done
			esp_restore_res="$([ "$esp_restored" -eq 1 ] && echo "RESTORED_OFF" || echo "STILL:${esp_line:-unknown}")"
			if [ "$esp_restore_res" != "RESTORED_OFF" ]; then
				esp_final_state="${esp_line:-unknown}"
				info "active[3/7]: esp-hw-offload restore warning (${esp_restore_res:-unknown})"
			fi
		fi
		soe_dmesg_bad=""
		if [ "$soe_dmesg_base_rc" -eq 0 ]; then
			soe_dmesg_bad="$(dmesg_new_match "$soe_dmesg_base_ts" 'failed.*-16|Oops|BUG:|WARNING:|Call Trace')" || soe_dmesg_rc=$?
		fi
		rsh_exec "while hs=\$(nft -a list chain inet fw4 input 2>/dev/null | sed -n 's/.*ip saddr $hip ip protocol \(esp\|icmp\) accept.*# handle \([0-9][0-9]*\).*/\2/p'); do for h in \$hs; do nft delete rule inet fw4 input handle \"\$h\" 2>/dev/null || break; done; [ -z \"\$hs\" ] && break; done" >/dev/null 2>&1 || true
		sudo -n ip xfrm policy delete src "$rwan/32" dst "$hip/32" dir in 2>/dev/null || true
		sudo -n ip xfrm policy delete src "$hip/32" dst "$rwan/32" dir out 2>/dev/null || true
		sudo -n ip xfrm state delete src "$rwan" dst "$hip" proto esp spi "$spi_out" 2>/dev/null || true
		sudo -n ip xfrm state delete src "$hip" dst "$rwan" proto esp spi "$spi_in" 2>/dev/null || true
		local esp_restore_note=""
		if [ "$esp_orig_state" = "off" ] && [ "$esp_restored" -ne 1 ]; then
			esp_restore_note="; esp-hw-offload failed to restore off (${esp_restore_res})"
		fi
		if [ "$soe_probe_status" = "fail" ]; then
			fail "active[3/7]: ${soe_probe_msg}${esp_restore_note}${soe_dmesg_bad:+; new_dmesg_err=$(printf '%s' "$soe_dmesg_bad" | tr '\n' '; ')}"
		elif [ "$esp_orig_state" = "off" ] && [ "$esp_restored" -ne 1 ]; then
			fail "active[3/7]: ${soe_probe_msg}; esp-hw-offload failed to restore off (${esp_restore_res})${soe_dmesg_bad:+; new_dmesg_err=$(printf '%s' "$soe_dmesg_bad" | tr '\n' '; ')}"
		elif [ -n "$soe_dmesg_bad" ]; then
			fail "active[3/7]: ${soe_probe_msg}; new kernel error(s) in dmesg since t=${soe_dmesg_base_ts}s: $(printf '%s' "$soe_dmesg_bad" | tr '\n' '; ')"
		elif [ "$soe_probe_status" = "incomplete" ]; then
			incomplete "active[3/7]: ${soe_probe_msg}"
		elif [ "$soe_dmesg_base_rc" -ne 0 ]; then
			incomplete "active[3/7]: ${soe_probe_msg}, but dmesg baseline capture failed (rc=${soe_dmesg_base_rc}); cannot certify new_dmesg_err=0"
		elif [ "$soe_dmesg_rc" -ne 0 ]; then
			incomplete "active[3/7]: ${soe_probe_msg}, but dmesg scan failed (rc=${soe_dmesg_rc}); cannot certify new_dmesg_err=0"
		elif [ "$esp_orig_state" != "off" ] && [ "$esp_orig_state" != "on" ]; then
			incomplete "active[3/7]: ${soe_probe_msg}, but original esp-hw-offload state unknown (final=${esp_final_state})"
		else
			pass "active[3/7]: SOE RX10 offload exercised (${soe_probe_msg}, esp-hw-offload=${esp_final_state}, new_dmesg_err=0)"
		fi
	fi

	# 4. QDMA1 WAN LRO 8-ring check: enable LRO ephemerally if off, then verify
	# the driver's lro_enabled / lro_ring_count counters and restore state.
	local lro_state lro_was_on ring_dump lro_en lro_rings
	lro_state="$(rsh_exec 'ethtool -k wan 2>/dev/null | sed -n "s/^[[:space:]]*large-receive-offload:[[:space:]]*\([a-z]*\).*/\1/p" | head -n1' 2>/dev/null || true)"
	lro_was_on=0
	[ "$lro_state" = "on" ] && lro_was_on=1
	if [ "$lro_was_on" -eq 0 ]; then
		rsh_exec 'ethtool -K wan lro on 2>/dev/null' >/dev/null 2>&1 || true
		lro_state="$(rsh_exec 'ethtool -k wan 2>/dev/null | sed -n "s/^[[:space:]]*large-receive-offload:[[:space:]]*\([a-z]*\).*/\1/p" | head -n1' 2>/dev/null || true)"
	fi
	if [ "$lro_state" != "on" ]; then
		incomplete "active[4/7]: WAN LRO state is '${lro_state:-unknown}' after enable attempt; 8-ring verification unmeasured"
	else
		ring_dump="$(rsh_exec 'ethtool -S wan 2>/dev/null || true' 2>/dev/null || true)"
		lro_en="$(printf '%s\n' "$ring_dump" | sed -n 's/^[[:space:]]*lro_enabled:[[:space:]]*\([0-9]*\).*/\1/p' | head -n1)"
		lro_rings="$(printf '%s\n' "$ring_dump" | sed -n 's/^[[:space:]]*lro_ring_count:[[:space:]]*\([0-9]*\).*/\1/p' | head -n1)"
		if [ -z "$lro_rings" ]; then
			incomplete "active[4/7]: driver exposes no lro_ring_count counter; cannot verify 8-ring allocation non-destructively"
		elif [ "${lro_en:-0}" = "1" ] && [ "$lro_rings" = "8" ]; then
			pass "active[4/7]: QDMA1 WAN LRO active with 8 rings allocated (lro_enabled=$lro_en lro_ring_count=$lro_rings)"
		else
			fail "active[4/7]: unexpected LRO state (lro_enabled=${lro_en:-?} lro_ring_count=$lro_rings, expected enabled=1 rings=8)"
		fi
	fi
	if [ "$lro_was_on" -eq 0 ]; then
		rsh_exec 'ethtool -K wan lro off 2>/dev/null' >/dev/null 2>&1 || true
	fi

	# 5. 10G HTB ceil & offload verification on the live fused HTB tree
	# (class 1:2 is updated in place and restored immediately).
	local htb_show htb_root
	htb_root="$(rsh_exec 'tc qdisc show dev wan 2>/dev/null | head -n1' 2>/dev/null || true)"
	if ! printf '%s\n' "$htb_root" | grep -q 'qdisc htb 1:.*offload'; then
		incomplete "active[5/7]: fused HTB root qdisc (htb 1: offload) not present on wan; 10G ceil unmeasured"
	else
		TEMP_QDISC_APPLIED=1
		local htb_restore_mbit htb_orig_show htb_orig_rate htb_orig_ceil
		htb_restore_mbit="$(rsh_exec 'uci -q get xr-ai-qos.main.wan_up_mbit 2>/dev/null' 2>/dev/null | tr -cd "0-9")"
		[ -n "$htb_restore_mbit" ] || htb_restore_mbit=1000
		htb_orig_show="$(rsh_exec 'tc class show dev wan 2>/dev/null | grep -E "class htb 1:2 " | head -n1' 2>/dev/null || true)"
		htb_orig_rate="$(printf '%s\n' "$htb_orig_show" | sed -n 's/.* rate \([^ ]*\).*/\1/p')"
		htb_orig_ceil="$(printf '%s\n' "$htb_orig_show" | sed -n 's/.* ceil \([^ ]*\).*/\1/p')"
		[ -n "$htb_orig_rate" ] || htb_orig_rate="${htb_restore_mbit}mbit"
		[ -n "$htb_orig_ceil" ] || htb_orig_ceil="${htb_restore_mbit}mbit"
		if rsh_exec 'tc class replace dev wan parent 1: classid 1:2 htb rate 2500mbit ceil 10000mbit quantum 65536' >/dev/null 2>&1; then
			htb_show="$(rsh_exec 'tc class show dev wan 2>/dev/null || true' 2>/dev/null || true)"
			if rsh_exec "tc class replace dev wan parent 1: classid 1:2 htb rate $htb_orig_rate ceil $htb_orig_ceil quantum 65536" >/dev/null 2>&1; then
				TEMP_QDISC_APPLIED=0
			fi
			if printf '%s\n' "$htb_show" | grep -Eq 'class htb 1:2 .*ceil (10Gbit|10000Mbit)'; then
				pass "active[5/7]: 10G HTB offload + class 1:2 ceil verified via tc class show and restored"
			else
				fail "active[5/7]: tc class show did not report class 1:2 ceil 10Gbit (got: $(printf '%s' "$htb_show" | head -n1))"
			fi
		else
			TEMP_QDISC_APPLIED=0
			fail "active[5/7]: 10G HTB offload ceil apply failed"
		fi
	fi

	# 6. Wi-Fi 7 STA association & NPU H2+H5 dual-core token conservation (quantitative).
	local sta_cnt ndbg_out tel_before tel_after tok_info tok_after_dump
	local kicks_before kicks_after rep_before rep_after full_before full_after
	local tok_sum_before tok_sum_after active_cnt range_cnt npu_q_cnt
	sta_cnt="$(rsh_exec 'for dev in $(iw dev 2>/dev/null | awk "\$1==\"Interface\"{print \$2}"); do iw dev "$dev" station dump 2>/dev/null | grep -c "^Station "; done | awk "{s+=\$1} END{print s+0}"' 2>/dev/null || echo 0)"
	if [ "${sta_cnt:-0}" -lt 1 ]; then
		if [ "$REQUIRE_STA" -eq 1 ]; then
			incomplete "active[6/7]: --require-sta enabled but 0 Wi-Fi STAs associated (refusing false PASS)"
		else
			skip "active[6/7]: 0 Wi-Fi STAs associated; pass --require-sta to enforce non-zero INCOMPLETE"
		fi
	else
		ndbg_out="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/ndbg 2>/dev/null || true' 2>/dev/null || true)"
		tel_before="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/telemetry 2>/dev/null || true' 2>/dev/null || true)"
		tok_info="$(rsh_exec 'for f in /sys/kernel/debug/ieee80211/phy*/mt76/token_info; do [ -r "$f" ] || continue; echo "== $f"; cat "$f"; done' 2>/dev/null || true)"
		if ! printf '%s\n' "$ndbg_out" | grep -Eq 'traps='; then
			incomplete "active[6/7]: NPU NDBG unavailable; cannot verify H2/H5 token conservation"
		elif printf '%s\n' "$ndbg_out" | grep -Eq 'traps=[1-9][0-9]*'; then
			fail "active[6/7]: NPU NDBG reports traps != 0 under STA load"
		elif ! printf '%s\n' "$tel_before" | grep -q 'rro_drop\[5\]:'; then
			incomplete "active[6/7]: NPU telemetry missing rro_drop[5..7] counters; token conservation unmeasured"
		elif ! printf '%s\n' "$tok_info" | grep -Eq 'status:[[:space:]]*active'; then
			incomplete "active[6/7]: mt76 token_info unavailable/inactive; H2+H5 token conservation unmeasured"
		else
			kicks_before="$(telemetry_field "$tel_before" "rro_drop[5]")"
			rep_before="$(telemetry_field "$tel_before" "rro_drop[6]")"
			full_before="$(telemetry_field "$tel_before" "rro_drop[2]")"
			tok_sum_before="$(token_info_sum "$tok_info")"
			if ! is_uint "$kicks_before" || ! is_uint "$rep_before" || ! is_uint "$full_before"; then
				incomplete "active[6/7]: telemetry counters incomplete; token conservation unmeasured"
			else
				local sta_mac sta_ip sta_ping_dst
				sta_mac="$(rsh_exec 'iw dev 2>/dev/null | awk "\$1==\"Interface\"{print \$2}" | while read -r d; do iw dev "$d" station dump 2>/dev/null | awk "/^Station /{print \$2; exit}"; done | head -n1' 2>/dev/null | tr -d "[:space:]")"
				sta_ip=""
				if [ -n "$sta_mac" ]; then
					sta_ip="$(rsh_exec 'ip -4 neigh show dev br-lan 2>/dev/null' 2>/dev/null | grep -iF "$sta_mac" | awk '$1 ~ /^[0-9]+\./ {print $1; exit}')"
				fi
				sta_ping_dst="${sta_ip:-$router_ip}"
				ping -I "$PROBE_LAN_IF" -c 30 -i 0.1 -W 1 "$sta_ping_dst" >"$TEMP_LOCAL_DIR/ping-active6.log" 2>&1 &
				TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
				sleep 6
				tel_after="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/telemetry 2>/dev/null || true' 2>/dev/null || true)"
				tok_after_dump="$(rsh_exec 'for f in /sys/kernel/debug/ieee80211/phy*/mt76/token_info; do [ -r "$f" ] || continue; echo "== $f"; cat "$f"; done' 2>/dev/null || true)"
				kicks_after="$(telemetry_field "$tel_after" "rro_drop[5]")"
				rep_after="$(telemetry_field "$tel_after" "rro_drop[6]")"
				full_after="$(telemetry_field "$tel_after" "rro_drop[2]")"
				tok_sum_after="$(token_info_sum "$tok_after_dump")"
				active_cnt="$(printf '%s\n' "$tok_after_dump" | grep -c 'status:[[:space:]]*active' 2>/dev/null || true)"
				range_cnt="$(printf '%s\n' "$tok_after_dump" | grep -c 'hw_token_range:[[:space:]]*0 - 8191' 2>/dev/null || true)"
				npu_q_cnt="$(printf '%s\n' "$tok_after_dump" | grep -cE 'band [12]  \|    npu \|' 2>/dev/null || true)"
				if ! is_uint "$kicks_after" || ! is_uint "$rep_after" || ! is_uint "$full_after"; then
					incomplete "active[6/7]: telemetry counters incomplete after probe"
				elif [ "$kicks_after" -le "$kicks_before" ] && [ "$rep_after" -le "$rep_before" ]; then
					incomplete "active[6/7]: no H2/H5 TX activity observed during probe; token conservation unmeasured"
				elif [ "$full_after" -ne "$full_before" ]; then
					fail "active[6/7]: tx_ring_full advanced during burst (${full_before} -> ${full_after})"
				elif [ "${active_cnt:-0}" -lt 1 ] || [ "${range_cnt:-0}" -lt 1 ]; then
					incomplete "active[6/7]: token_info active/hw_token_range 0-8191 missing (active=${active_cnt:-0}, range=${range_cnt:-0})"
				elif [ "${npu_q_cnt:-0}" -lt 2 ]; then
					incomplete "active[6/7]: token_info band 1/2 npu TX queues missing (npu_queues=${npu_q_cnt:-0})"
				elif [ "$tok_sum_after" -gt "$tok_sum_before" ]; then
					fail "active[6/7]: in-flight SW token_count grew (${tok_sum_before} -> ${tok_sum_after}) after burst; token leak"
				else
					pass "active[6/7]: ${sta_cnt} STA(s); H2/H5 TX counters advanced (kicks ${kicks_before}->${kicks_after}, txdone ${rep_before}->${rep_after}), 0 ring-full delta, token_info active on ${active_cnt} radios, token_count ${tok_sum_before}->${tok_sum_after}"
				fi
			fi
		fi
	fi

	# 7. RRUL loaded ai-qos ON vs OFF p99 RTT comparison: requires flent + real JSON p99.
	local on_json off_json p99_on p99_off ab_used=0
	if ! command -v flent >/dev/null 2>&1; then
		if ! command -v python3 >/dev/null 2>&1; then
			incomplete "active[7/7]: flent and host python3 missing; p99 ON/OFF A/B unmeasurable"
		elif [ "$enabled" != "1" ] || [ "$dry_run" != "0" ]; then
			incomplete "active[7/7]: xr-ai-qos not live (enabled='${enabled:-}', dry_run='${dry_run:-}'); ON/OFF A/B not runnable"
		elif ! rsh_exec '[ -x /etc/init.d/xr-ai-qos ]' >/dev/null 2>&1; then
			incomplete "active[7/7]: router /etc/init.d/xr-ai-qos missing; cannot toggle ON/OFF"
		elif ! probe_loaded_setup; then
			incomplete "active[7/7]: flent absent and cannot create routed saturation probe netns; p99 ON/OFF A/B unmeasurable"
		else
			ab_used=1
			# 3 alternating ON/OFF rounds under real TCP saturation through the
			# router forward path (host -> WAN -> DNAT -> LAN netns iperf3);
			# compare medians so one noisy p99 sample cannot flip the verdict.
			local -a on_samples=() off_samples=()
			local r prev_hb="" ready_timeout=0 ready_timeout_reason=""
			if ! wait_aiqos_ready 15 ""; then
				ready_timeout=1
				ready_timeout_reason="pre-round1"
			else
				for r in 1 2 3; do
					on_samples+=("$(probe_loaded_p99 "$PROBE_RWAN" "$router_ip" 3 || true)")
					rsh_exec '/etc/init.d/xr-ai-qos stop >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
					AIQOS_STOPPED=1
					wait_aiqos_stopped 10 || true
					probe_loaded_ensure_fw_rule || true
					off_samples+=("$(probe_loaded_p99 "$PROBE_RWAN" "$router_ip" 3 || true)")
					prev_hb="$(aiqos_read_heartbeat)"
					rsh_exec '/etc/init.d/xr-ai-qos start >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
					AIQOS_STOPPED=0
					if ! wait_aiqos_ready 15 "$prev_hb"; then
						ready_timeout=1
						ready_timeout_reason="round-${r}-restart"
						break
					fi
					probe_loaded_ensure_fw_rule || true
				done
			fi
			probe_loaded_teardown
			if [ "$ready_timeout" -eq 1 ]; then
				incomplete "active[7/7]: xr-ai-qos did not become ready within 15s (${ready_timeout_reason}); on=[${on_samples[*]}] off=[${off_samples[*]}]"
			else
				p99_on="$(printf '%s\n' "${on_samples[@]}" | grep -E '^[0-9]+(\.[0-9]+)?$' | sort -n | awk '{a[NR]=$1} END{if(NR)print a[int((NR+1)/2)]}' || true)"
				p99_off="$(printf '%s\n' "${off_samples[@]}" | grep -E '^[0-9]+(\.[0-9]+)?$' | sort -n | awk '{a[NR]=$1} END{if(NR)print a[int((NR+1)/2)]}' || true)"
			fi
			if [ "$ready_timeout" -eq 1 ]; then
				: # already reported incomplete above
			elif ! printf '%s' "$p99_on" | grep -Eq '^[0-9]+(\.[0-9]+)?$' || ! printf '%s' "$p99_off" | grep -Eq '^[0-9]+(\.[0-9]+)?$'; then
				incomplete "active[7/7]: ping-under-load p99 samples missing (on='${on_samples[*]}' off='${off_samples[*]}')"
			elif awk -v on="$p99_on" -v off="$p99_off" 'BEGIN{tol=(off*0.25); if(tol<0.5)tol=0.5; exit !(on <= off + tol)}'; then
				pass "active[7/7]: ping-under-routed-TCP-saturation median p99 ai-qos ON=${p99_on} ms vs OFF=${p99_off} ms (3-round alternating, max(0.5ms,25%) noise band; flent absent fallback; on=[${on_samples[*]}] off=[${off_samples[*]}])"
			else
				fail "active[7/7]: ping-under-routed-TCP-saturation median p99 ai-qos ON=${p99_on} ms worse than OFF=${p99_off} ms beyond noise band (on=[${on_samples[*]}] off=[${off_samples[*]}])"
			fi
		fi
	fi
	if [ "$ab_used" -eq 1 ]; then
		: # fallback probe already reported pass/fail/incomplete
	elif ! command -v flent >/dev/null 2>&1; then
		incomplete "active[7/7]: flent not installed on host; RRUL p99 ON/OFF A/B unmeasurable"
	elif ! command -v python3 >/dev/null 2>&1; then
		incomplete "active[7/7]: host python3 missing; cannot parse RRUL JSON p99"
	elif [ "$enabled" != "1" ] || [ "$dry_run" != "0" ]; then
		incomplete "active[7/7]: xr-ai-qos not live (enabled='${enabled:-}', dry_run='${dry_run:-}'); ON/OFF A/B not runnable"
	elif ! rsh_exec '[ -x /etc/init.d/xr-ai-qos ]' >/dev/null 2>&1; then
		incomplete "active[7/7]: router /etc/init.d/xr-ai-qos missing; cannot toggle ON/OFF"
	else
		on_json="$TEMP_LOCAL_DIR/rrul-on.json"
		off_json="$TEMP_LOCAL_DIR/rrul-off.json"
		if ! flent rrul -H "$router_ip" -l 15 -o "$on_json" >"$TEMP_LOCAL_DIR/flent-on.log" 2>&1; then
			incomplete "active[7/7]: flent RRUL ON run failed (missing netserver/peer?); p99 unmeasured"
		else
			p99_on="$(rrul_p99 "$on_json" 2>/dev/null || true)"
			rsh_exec '/etc/init.d/xr-ai-qos stop >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
			AIQOS_STOPPED=1
			sleep 2
			if ! flent rrul -H "$router_ip" -l 15 -o "$off_json" >"$TEMP_LOCAL_DIR/flent-off.log" 2>&1; then
				rsh_exec '/etc/init.d/xr-ai-qos start >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
				AIQOS_STOPPED=0
				incomplete "active[7/7]: flent RRUL OFF run failed; p99 unmeasured"
			else
				p99_off="$(rrul_p99 "$off_json" 2>/dev/null || true)"
				rsh_exec '/etc/init.d/xr-ai-qos start >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
				AIQOS_STOPPED=0
				sleep 1
				if ! printf '%s' "$p99_on" | grep -Eq '^[0-9]+(\.[0-9]+)?$' || ! printf '%s' "$p99_off" | grep -Eq '^[0-9]+(\.[0-9]+)?$'; then
					incomplete "active[7/7]: RRUL JSON lacked Ping p99 samples (on='${p99_on:-}', off='${p99_off:-}')"
				elif awk -v on="$p99_on" -v off="$p99_off" 'BEGIN{exit !(on <= off)}'; then
					pass "active[7/7]: RRUL p99 ai-qos ON=${p99_on} ms <= OFF=${p99_off} ms"
				else
					fail "active[7/7]: RRUL p99 ai-qos ON=${p99_on} ms worse than OFF=${p99_off} ms"
				fi
			fi
		fi
	fi
}

# ---------------------------------------------------------------------------
# Tier X1: Single cold/warm reboot acceptance check (PCIe + Wi-Fi + NPU + IRQ + dmesg)
# ---------------------------------------------------------------------------
run_tier_x1_reboot_check() {
	echo "== Tier: X1-REBOOT-CHECK (Single Cold/Warm Boot Acceptance Gate) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "x1[1/6]: PCIe0 (1fc00000.pcie / 0000:01:00.0) & PCIe2 (1fc40000.pcie / 0002:01:00.0) link up (mock)"
		pass "x1[2/6]: mt7996e PCIe driver enumerated (mock)"
		pass "x1[3/6]: 3 Wi-Fi AP interfaces UP (phy0.0-ap0, phy0.1-ap0, phy0.2-ap0) (mock)"
		pass "x1[4/6]: NPU 8/8 harts state=1 and traps=0 (mock)"
		pass "x1[5/6]: qdma-irq-affinity active (CPU0/1/2/3 topology verified, mock)"
		pass "x1[6/6]: dmesg clean (0 PCIe link down / -110 / 0xdead2117 / Oops / BUG / Call Trace, mock)"
		return 0
	fi

	local pcie_out mt_out ap_out sh_out ndbg_out irq_out dmesg_bad
	pcie_out="$(rsh_exec '
		for dev in 0000:01:00.0 0002:01:00.0; do
			p="/sys/bus/pci/devices/$dev"
			if [ -d "$p" ]; then
				printf "%s:ven=%s:dev=%s:spd=%s:wid=%s\n" "$dev" \
					"$(cat "$p/vendor" 2>/dev/null)" "$(cat "$p/device" 2>/dev/null)" \
					"$(cat "$p/current_link_speed" 2>/dev/null)" "$(cat "$p/current_link_width" 2>/dev/null)"
			else
				printf "%s:MISSING\n" "$dev"
			fi
		done
	' 2>/dev/null || true)"
	if printf '%s\n' "$pcie_out" | grep -q '^0000:01:00.0:ven=0x14c3:' &&
	   printf '%s\n' "$pcie_out" | grep -q '^0002:01:00.0:ven=0x14c3:'; then
		pass "x1[1/6]: PCIe0 (1fc00000.pcie) & PCIe2 (1fc40000.pcie) links up ($(printf '%s' "$pcie_out" | tr '\n' ' '))"
	else
		fail "x1[1/6]: PCIe link/enumeration failure ($pcie_out)"
	fi

	mt_out="$(rsh_exec '[ -d /sys/bus/pci/drivers/mt7996e/0000:01:00.0 ] && iw dev 2>/dev/null | grep -c "type AP" || echo 0' 2>/dev/null || echo 0)"
	if is_uint "${mt_out:-}" && [ "${mt_out:-0}" -ge 3 ]; then
		pass "x1[2/6]: mt7996e bound to 0000:01:00.0 with ${mt_out} AP interfaces"
	else
		fail "x1[2/6]: mt7996e driver not bound or AP count < 3 (got '${mt_out:-}')"
	fi

	ap_out="$(rsh_exec '
		ok=0
		for ap in phy0.0-ap0 phy0.1-ap0 phy0.2-ap0; do
			st="$(ip -o link show dev "$ap" 2>/dev/null | grep -o "<[^>]*>" | head -n1)"
			printf "%s=%s " "$ap" "${st:-MISSING}"
			printf "%s" "$st" | grep -q "UP" && ok=$((ok + 1))
		done
		printf "UP_CNT=%d\n" "$ok"
	' 2>/dev/null || true)"
	if printf '%s\n' "$ap_out" | grep -q 'UP_CNT=3'; then
		pass "x1[3/6]: 3/3 Wi-Fi APs UP ($ap_out)"
	else
		fail "x1[3/6]: expected 3/3 APs UP (got: $ap_out)"
	fi

	sh_out="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/selfheal 2>/dev/null || true' 2>/dev/null || true)"
	ndbg_out="$(rsh_exec 'cat /sys/kernel/debug/airoha_npu/ndbg 2>/dev/null || true' 2>/dev/null || true)"
	local harts_up traps_bad
	harts_up="$(printf '%s\n' "$sh_out" | grep -cE '^hart[0-7]: state=1 .*trap_valid=0' 2>/dev/null || true)"
	traps_bad="$(printf '%s\n' "$ndbg_out" | grep -cE 'traps=[1-9]' 2>/dev/null || true)"
	if [ "${harts_up:-0}" -eq 8 ] && [ "${traps_bad:-0}" -eq 0 ]; then
		pass "x1[4/6]: NPU 8/8 harts state=1 trap_valid=0 traps=0"
	else
		fail "x1[4/6]: NPU hart health degraded (state1_ok=${harts_up:-0}/8, ndbg_traps_lines=${traps_bad:-0})"
	fi

	local irq_rc=0 irq_try
	irq_out=""
	for irq_try in 1 2; do
		irq_rc=0
		irq_out="$(rsh_exec 'for i in $(awk "/airoha-soe|1fc00000\.pcie|1fc40000\.pcie|airoha_eth\.0|airoha_eth\.4|mt76-npu\.0/{gsub(/:/,\"\",\$1); print \$1}" /proc/interrupts); do printf "%s:%s:%s\n" "$i" "$(cat /proc/irq/$i/smp_affinity_list 2>/dev/null)" "$(awk -v id="$i:" "\$1==id{print \$NF}" /proc/interrupts)"; done' 2>/dev/null)" || irq_rc=$?
		if [ "$irq_rc" -eq 0 ] && [ -n "$irq_out" ]; then
			break
		fi
		if [ "$irq_try" -eq 1 ]; then
			sleep 1
		fi
	done
	if [ "$irq_rc" -ne 0 ]; then
		local irq_snip
		irq_snip="$(printf '%s' "$irq_out" | tr '\n' ' ' | cut -c1-120)"
		incomplete "x1[5/6]: SSH command failed while reading qdma-irq-affinity (ssh_rc=${irq_rc}, retried once${irq_snip:+, partial='${irq_snip}'})"
	elif [ -z "$irq_out" ]; then
		incomplete "x1[5/6]: empty qdma-irq-affinity output (ssh_rc=${irq_rc}, retried once)"
	elif printf '%s\n' "$irq_out" | grep -Eq ':2:.*1fc00000\.pcie' &&
	     printf '%s\n' "$irq_out" | grep -Eq ':3:.*airoha-soe' &&
	     printf '%s\n' "$irq_out" | grep -Eq ':0:.*airoha_eth\.0' &&
	     printf '%s\n' "$irq_out" | grep -Eq ':1:.*airoha_eth\.4' &&
	     printf '%s\n' "$irq_out" | grep -Eq ':1:.*mt76-npu\.0'; then
		pass "x1[5/6]: qdma-irq-affinity active across CPU0/1/2/3"
	else
		fail "x1[5/6]: qdma-irq-affinity mismatch ($irq_out)"
	fi

	dmesg_bad="$(rsh_exec 'dmesg | grep -E "PCIe link down|link down|-110|0xdead2117|Oops|BUG:|Call Trace" | head -n 10 || true' 2>/dev/null || true)"
	if [ -z "$dmesg_bad" ]; then
		pass "x1[6/6]: dmesg clean (0 PCIe link down / -110 / 0xdead2117 / Oops / BUG / Call Trace)"
	else
		fail "x1[6/6]: dmesg contains fatal boot error(s): $(printf '%s' "$dmesg_bad" | tr '\n' '; ')"
	fi
}

# ---------------------------------------------------------------------------
# Tier 3: Soak (default 24 h or --minutes 30, 60 s periodic telemetry & leak/thermal guard)
# ---------------------------------------------------------------------------
run_tier_soak() {
	local total_sec total_samples label
	if [ -n "$SOAK_MINUTES" ]; then
		total_sec=$((SOAK_MINUTES * 60))
		label="${SOAK_MINUTES}m"
	else
		total_sec=$((SOAK_HOURS * 3600))
		label="${SOAK_HOURS}h"
	fi
	total_samples=$((total_sec / SOAK_INTERVAL_SEC + 1))
	[ "$total_samples" -gt 1 ] || total_samples=2
	echo "== Tier: SOAK (${label}, interval=${SOAK_INTERVAL_SEC}s, samples=${total_samples}) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "soak[dry-run]: validated ${label} schedule (${total_samples} samples; gates: MemAvail drop<=${SOAK_MEM_DROP_MAX_PCT}% & >=${SOAK_MEM_MIN_KB}kB, Slab+ <=${SOAK_SLAB_GROWTH_MAX_KB}kB, RSS+ <=${SOAK_RSS_GROWTH_MAX_KB}kB, temp<${SOAK_TEMP_MAX_MC}mC, traps=0, dmesg clean)"
		return 0
	fi

	local s=1 snap mem_avail slab_kb sunrec_kb rss_kb temp_mc fan_rpm pwm_en
	local first_mem="" first_slab="" first_rss="" last_mem="" last_slab="" last_rss="" max_temp=0
	local dmesg_base_ts dmesg_new_bad soak_aborted=0
	# Record the monotonic kernel timestamp ([sec.usec]) of the last existing
	# dmesg line so ring-buffer wrap during 24h soak never hides new faults.
	local dmesg_base_rc=0 dmesg_scan_rc=0
	dmesg_base_ts="$(dmesg_tail_ts)" || dmesg_base_rc=$?
	if [ "$dmesg_base_rc" -ne 0 ]; then
		info "soak: failed to capture dmesg baseline timestamp (rc=${dmesg_base_rc}); falling back to 0.000000"
	fi

	while [ "$s" -le "$total_samples" ]; do
		snap="$(rsh_exec '
			ma=$(awk "/^MemAvailable:/{print \$2}" /proc/meminfo 2>/dev/null)
			sl=$(awk "/^Slab:/{print \$2}" /proc/meminfo 2>/dev/null)
			su=$(awk "/^SUnreclaim:/{print \$2}" /proc/meminfo 2>/dev/null)
			pid=$(pidof xr-npud 2>/dev/null | awk "{print \$1}")
			rss=0
			[ -n "$pid" ] && rss=$(awk "/^VmRSS:/{print \$2}" "/proc/$pid/status" 2>/dev/null || echo 0)
			tp=""; fan=""; pwm=""
			for d in /sys/class/hwmon/hwmon*; do
				if [ "$(cat "$d/name" 2>/dev/null)" = "nct7802" ]; then
					tp=$(cat "$d/temp1_input" 2>/dev/null)
					fan=$(cat "$d/fan1_input" 2>/dev/null)
					pwm=$(cat "$d/pwm1_enable" 2>/dev/null)
					break
				fi
			done
			printf "MemAvailable=%s Slab=%s SUnreclaim=%s rss=%s temp_mc=%s fan_rpm=%s pwm_en=%s\n" \
				"${ma:-0}" "${sl:-0}" "${su:-0}" "${rss:-0}" "${tp:-MISSING}" "${fan:-MISSING}" "${pwm:-MISSING}"
		' 2>/dev/null || true)"
		info "soak sample ${s}/${total_samples}: ${snap}"

		mem_avail="$(printf '%s\n' "$snap" | sed -n 's/.*MemAvailable=\([0-9]*\).*/\1/p')"
		slab_kb="$(printf '%s\n' "$snap" | sed -n 's/.*Slab=\([0-9]*\).*/\1/p')"
		rss_kb="$(printf '%s\n' "$snap" | sed -n 's/.*rss=\([0-9]*\).*/\1/p')"
		temp_mc="$(printf '%s\n' "$snap" | sed -n 's/.*temp_mc=\([^ ]*\).*/\1/p')"
		fan_rpm="$(printf '%s\n' "$snap" | sed -n 's/.*fan_rpm=\([^ ]*\).*/\1/p')"
		pwm_en="$(printf '%s\n' "$snap" | sed -n 's/.*pwm_en=\([^ ]*\).*/\1/p')"

		if ! is_uint "${mem_avail:-}" || ! is_uint "${slab_kb:-}" || ! is_uint "${rss_kb:-}"; then
			fail "soak sample ${s}: malformed memory telemetry ($snap)"
			soak_aborted=1; break
		fi
		[ -n "$first_mem" ] || { first_mem="$mem_avail"; first_slab="$slab_kb"; first_rss="$rss_kb"; }
		last_mem="$mem_avail"; last_slab="$slab_kb"; last_rss="$rss_kb"

		if [ "$mem_avail" -lt "$SOAK_MEM_MIN_KB" ]; then
			fail "soak sample ${s}: MemAvailable=${mem_avail} kB < ${SOAK_MEM_MIN_KB} kB (256 MiB floor)"
			soak_aborted=1; break
		fi
		if ! is_uint "${temp_mc:-}" || ! is_uint "${fan_rpm:-}" || [ "${fan_rpm:-0}" -lt 1 ] || { [ "$pwm_en" != "1" ] && [ "$pwm_en" != "2" ]; }; then
			fail "soak sample ${s}: nct7802 thermal/fan control missing or stopped (temp_mc=${temp_mc:-?} fan_rpm=${fan_rpm:-?} pwm_en=${pwm_en:-?})"
			soak_aborted=1; break
		fi
		[ "$temp_mc" -gt "$max_temp" ] && max_temp="$temp_mc"
		if [ "$temp_mc" -ge "$SOAK_TEMP_MAX_MC" ]; then
			fail "soak sample ${s}: nct7802 over-temperature ${temp_mc} mC >= ${SOAK_TEMP_MAX_MC} mC"
			soak_aborted=1; break
		fi
		if rsh_exec 'grep -Eq "traps=[1-9]" /sys/kernel/debug/airoha_npu/ndbg 2>/dev/null'; then
			fail "soak sample ${s}: NPU traps != 0"
			soak_aborted=1; break
		fi
		dmesg_scan_rc=0
		dmesg_new_bad="$(dmesg_new_match "$dmesg_base_ts" 'Oops|BUG:|WARNING:|Call Trace|AER|0xdead2117')" || dmesg_scan_rc=$?
		if [ "$dmesg_scan_rc" -ne 0 ]; then
			incomplete "soak sample ${s}: dmesg scan failed (rc=${dmesg_scan_rc})"
			soak_aborted=1; break
		elif [ -n "$dmesg_new_bad" ]; then
			fail "soak sample ${s}: new kernel fault(s) in dmesg: $(printf '%s' "$dmesg_new_bad" | tr '\n' '; ')"
			soak_aborted=1; break
		fi
		[ "$s" -lt "$total_samples" ] && sleep "$SOAK_INTERVAL_SEC"
		s=$((s + 1))
	done

	if [ "$soak_aborted" -eq 1 ]; then
		return 0
	fi

	# Endpoint quantitative drift checks (first vs last sample)
	local mem_drop_kb=0 mem_drop_pct=0 slab_growth_kb=0 rss_growth_kb=0
	if [ "$first_mem" -gt "$last_mem" ]; then
		mem_drop_kb=$((first_mem - last_mem))
		if [ "$first_mem" -gt 0 ]; then
			mem_drop_pct=$((mem_drop_kb * 100 / first_mem))
		fi
	fi
	[ "$last_slab" -gt "$first_slab" ] && slab_growth_kb=$((last_slab - first_slab))
	[ "$last_rss" -gt "$first_rss" ] && rss_growth_kb=$((last_rss - first_rss))

	if [ "$mem_drop_pct" -gt "$SOAK_MEM_DROP_MAX_PCT" ]; then
		fail "soak: MemAvailable net drop ${mem_drop_pct}% (${first_mem}->${last_mem} kB) > ${SOAK_MEM_DROP_MAX_PCT}%"
	else
		pass "soak[mem]: MemAvailable ${first_mem}->${last_mem} kB (drop=${mem_drop_pct}% <= ${SOAK_MEM_DROP_MAX_PCT}%, floor >= ${SOAK_MEM_MIN_KB} kB)"
	fi
	if [ "$slab_growth_kb" -gt "$SOAK_SLAB_GROWTH_MAX_KB" ]; then
		fail "soak: Slab net growth +${slab_growth_kb} kB (${first_slab}->${last_slab} kB) > ${SOAK_SLAB_GROWTH_MAX_KB} kB"
	else
		pass "soak[slab]: Slab ${first_slab}->${last_slab} kB (growth=+${slab_growth_kb} kB <= ${SOAK_SLAB_GROWTH_MAX_KB} kB)"
	fi
	if [ "$rss_growth_kb" -gt "$SOAK_RSS_GROWTH_MAX_KB" ]; then
		fail "soak: xr-npud RSS net growth +${rss_growth_kb} kB (${first_rss}->${last_rss} kB) > ${SOAK_RSS_GROWTH_MAX_KB} kB"
	else
		pass "soak[rss]: xr-npud RSS ${first_rss}->${last_rss} kB (growth=+${rss_growth_kb} kB <= ${SOAK_RSS_GROWTH_MAX_KB} kB)"
	fi

	dmesg_scan_rc=0
	dmesg_new_bad="$(dmesg_new_match "$dmesg_base_ts" 'Oops|BUG:|WARNING:|Call Trace|AER|0xdead2117')" || dmesg_scan_rc=$?
	if [ "$dmesg_base_rc" -ne 0 ]; then
		incomplete "soak[dmesg]: dmesg baseline capture failed (rc=${dmesg_base_rc}); cannot certify 0 new faults"
	elif [ "$dmesg_scan_rc" -ne 0 ]; then
		incomplete "soak[dmesg]: dmesg scan failed (rc=${dmesg_scan_rc}, base_ts=${dmesg_base_ts})"
	elif [ -n "$dmesg_new_bad" ]; then
		fail "soak[dmesg]: new kernel fault(s) during soak: $(printf '%s' "$dmesg_new_bad" | tr '\n' '; ')"
	else
		pass "soak[dmesg]: 0 new Oops/BUG/WARNING/Call Trace/AER/0xdead2117 since t=${dmesg_base_ts}s (max nct7802 temp=${max_temp} mC < ${SOAK_TEMP_MAX_MC} mC)"
	fi
}

# ---------------------------------------------------------------------------
# Main entrypoint with global flock serialization for live runs
# ---------------------------------------------------------------------------
main() {
	if [ "$AUDIT_SAFETY" -eq 1 ]; then
		run_audit_flash_safety
		if [ "$DRY_RUN" -eq 0 ] && [ "${XR_HIL_ALLOW_LIVE:-0}" != "1" ]; then
			echo "RESULT: PASS (audit-only; pass --dry-run or XR_HIL_ALLOW_LIVE=1 to execute tier)"
			exit 0
		fi
	fi

	if [ "$DRY_RUN" -eq 0 ]; then
		LIVE_SESSION_STARTED=1
		exec 8>"$LOCK_FILE"
		flock -w 30 8 || { echo "ERROR: could not acquire $LOCK_FILE" >&2; exit 1; }
	fi

	check_host_default_route "pre-run"

	case "$TIER" in
	smoke)           run_tier_smoke ;;
	active)          run_tier_smoke; run_tier_active ;;
	soak)            run_tier_smoke; run_tier_soak ;;
	x1-reboot-check) run_tier_x1_reboot_check ;;
	esac

	check_host_default_route "post-run"
	POST_ROUTE_CHECKED=1

	printf '\nHIL Summary (tier=%s, dry_run=%s): pass=%d fail=%d skip=%d incomplete=%d\n' \
		"$TIER" "$DRY_RUN" "$PASS_CNT" "$FAIL_CNT" "$SKIP_CNT" "$INCOMPLETE_CNT"

	if [ "$FAIL_CNT" -gt 0 ]; then
		echo "RESULT: FAIL"
		exit 1
	fi
	if [ "$INCOMPLETE_CNT" -gt 0 ]; then
		echo "RESULT: INCOMPLETE"
		exit 3
	fi
	echo "RESULT: PASS"
	exit 0
}

main
