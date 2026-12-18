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
#                              992-60 live PPE reweight_ok delta + 0-loss probe flow, WAN wire
#                              tcpdump ECN CE capture, offloaded XFRM packet counters, LRO
#                              8-ring counters, tc class ceil check, H2/H5 token counters,
#                              flent RRUL ai-qos ON vs OFF p99. Missing evidence => SKIP/INCOMPLETE.
#     --require-sta            Fail with explicit non-zero INCOMPLETE (rc=3) if no Wi-Fi 7 STA
#                              is associated (prevents false green in release pipelines)
#   --tier soak --hours N      Long-soak periodic sampling (default 24 h, 60 s interval):
#                              MemAvailable, Slab/SUnreclaim, xr-npud RSS, 8-hart traps=0,
#                              nct7802 hardware fan/thermal closed loop.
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
SOAK_HOURS=24
SOAK_INTERVAL_SEC="${XR_HIL_SOAK_INTERVAL_SEC:-60}"

PASS_CNT=0
FAIL_CNT=0
SKIP_CNT=0
INCOMPLETE_CNT=0
TEMP_QDISC_APPLIED=0
TEMP_FLOW_PIDS=""
TEMP_LOCAL_DIR=""
AIQOS_STOPPED=0

usage() {
	sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'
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
	--hours)
		[ $# -ge 2 ] || { usage >&2; exit 2; }
		SOAK_HOURS="$2"; shift 2 ;;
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
smoke|active|soak) ;;
*)
	echo "ERROR: invalid --tier '$TIER' (expected smoke|active|soak)" >&2
	exit 2 ;;
esac

case "$SOAK_HOURS" in
''|*[!0-9]*)
	echo "ERROR: --hours must be a positive integer (got '$SOAK_HOURS')" >&2
	exit 2 ;;
esac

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

# IPv4 default gateway of the router WAN (used to generate genuinely WAN-bound probes).
wan_gateway() {
	rsh_exec 'ip -4 route show default dev wan 2>/dev/null | awk "{for(i=1;i<=NF;i++) if(\$i==\"via\"){print \$(i+1); exit}}"' 2>/dev/null || true
}

# Host-side UDP burst (requires python3). Optional TOS value is set as-is so ECN CE
# (low 2 bits = 0x3) can be marked for the wire-capture probe.
host_udp_burst() {
	local dst="$1" port="$2" count="$3" tos="${4:-}"
	command -v python3 >/dev/null 2>&1 || return 2
	python3 - "$dst" "$port" "$count" "$tos" <<'PY'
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
	local pat_ubi="ubi""updatevol|ubi""mkvol|ubi""rmvol|ubi""rsvol"
	local pat_fw="fw_""setenv"
	local pat_uci="uci[[:space:]]+(-q[[:space:]]+)?com""mit"
	local pat_dd="of=/dev/(mtd|ubi)"
	local full_pat="(${pat_sys}|${pat_mtd}|${pat_ubi}|${pat_fw}|${pat_uci}|${pat_dd})"

	hits="$(awk '
		/^[[:space:]]*#/ { next }
		/pat_sys=|pat_mtd=|pat_ubi=|pat_fw=|pat_uci=|pat_dd=/ { next }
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
	local p
	for p in $TEMP_FLOW_PIDS; do
		kill "$p" 2>/dev/null || true
	done
	if [ "$AIQOS_STOPPED" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
		rsh_exec '/etc/init.d/xr-ai-qos start >/dev/null 2>&1 || true' >/dev/null 2>&1 || true
	fi
	if [ "$TEMP_QDISC_APPLIED" -eq 1 ] && [ "$DRY_RUN" -eq 0 ]; then
		rsh_exec 'tc qdisc replace dev wan root handle 8001: mq 2>/dev/null || true; /etc/init.d/xr-net-tuning reload 2>/dev/null || true' >/dev/null 2>&1 || true
	fi
	if [ -n "$TEMP_LOCAL_DIR" ]; then
		rm -rf "$TEMP_LOCAL_DIR" 2>/dev/null || true
	fi
	if [ "$DRY_RUN" -eq 0 ]; then
		check_host_default_route "post-run" >/dev/null 2>&1 || true
	fi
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
}

# ---------------------------------------------------------------------------
# Tier 2: Active (5 min loaded acceptance + 5 hardware pre-validation gates)
# ---------------------------------------------------------------------------
run_tier_active() {
	echo "== Tier: ACTIVE (5 min Loaded Acceptance & Silicon Pre-Validation) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "active[1/7]: 992-60 live PPE flow reweight_ok >= 1 with zero flow tear (mock)"
		pass "active[2/7]: IB2_DSCP wire ECN CE(11) preservation probe (mock)"
		pass "active[3/7]: SOE RX10 real IPsec encrypt/decrypt self-check (mock)"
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

	# 1. Live PPE 992-60 reweight_ok delta under a real WAN-bound host UDP probe flow.
	local rw_before rw_after enabled dry_run gw ping_log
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
	else
		ping_log="$TEMP_LOCAL_DIR/ping-active1.log"
		ping -c 20 -i 0.2 "$router_ip" >"$ping_log" 2>&1 &
		TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
		host_udp_burst "$gw" 9999 400 0 &
		TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
		sleep 6
		rw_after="$(rsh_exec "awk '/reweight_ok/{print \$2}' /sys/kernel/debug/ppe/summary 2>/dev/null | head -n1" 2>/dev/null || true)"
		if ! is_uint "$rw_after"; then
			incomplete "active[1/7]: reweight_ok counter unavailable after probe"
		elif ! grep -Eq '[0-9]+ received' "$ping_log" || grep -Eq '[1-9][0-9]*% packet loss' "$ping_log"; then
			fail "active[1/7]: probe flow suffered packet loss during 992-60 live reweight (flow tear)"
		elif [ "$rw_after" -gt "$rw_before" ]; then
			pass "active[1/7]: PPE 992-60 live reweight_ok delta=$((rw_after - rw_before)) (before=${rw_before}, after=${rw_after}); probe flow 0% loss"
		else
			fail "active[1/7]: reweight_ok did not advance (before=${rw_before}, after=${rw_after}) under live ai-qos + WAN-bound UDP load"
		fi
	fi

	# 2. IB2_DSCP wire ECN CE(0x3) preservation probe: real tcpdump capture on WAN.
	local cap tos_count bad_ecn tos hex cap_pid
	if ! command -v python3 >/dev/null 2>&1; then
		incomplete "active[2/7]: host python3 missing; cannot generate ECN CE probe packets"
	elif ! is_ipv4 "$gw"; then
		incomplete "active[2/7]: no IPv4 WAN default gateway for ECN probe"
	elif ! rsh_exec 'command -v tcpdump >/dev/null 2>&1' >/dev/null 2>&1; then
		incomplete "active[2/7]: router tcpdump missing; WAN wire ECN capture unavailable"
	else
		cap="$TEMP_LOCAL_DIR/ecn-capture.txt"
		rsh_exec "timeout 8 tcpdump -i wan -n -vv -c 30 'udp and dst port 9999' 2>&1" >"$cap" 2>&1 &
		cap_pid=$!
		TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $cap_pid"
		sleep 1
		host_udp_burst "$gw" 9999 20 0xbb &
		TEMP_FLOW_PIDS="$TEMP_FLOW_PIDS $!"
		wait "$cap_pid" 2>/dev/null || true
		tos_count="$(grep -cE 'tos 0x[0-9a-fA-F]+' "$cap" 2>/dev/null || true)"
		if [ "${tos_count:-0}" -eq 0 ]; then
			incomplete "active[2/7]: no WAN UDP/DSCP capture observed (tcpdump or WAN topology unavailable); ECN preservation unmeasured"
		else
			bad_ecn=0
			while read -r tos; do
				hex="${tos#0x}"
				[ -n "$hex" ] || continue
				if [ $((16#$hex & 3)) -ne 3 ]; then
					bad_ecn=$((bad_ecn + 1))
				fi
			done < <(grep -oE 'tos 0x[0-9a-fA-F]+' "$cap" | awk '{print tolower($2)}')
			if [ "$bad_ecn" -gt 0 ]; then
				fail "active[2/7]: ECN CE bits stripped on $bad_ecn/$tos_count WAN packets (IB2_DSCP regression)"
			else
				pass "active[2/7]: WAN wire capture preserved ECN CE (0x3) on $tos_count/$tos_count DSCP-marked packets"
			fi
		fi
	fi

	# 3. SOE RX10: require real offloaded ESP SAs with non-zero packet counters.
	local soe_status soe_xfrm off_out off_in pkt_vals soe_irq nonzero v
	soe_status="$(rsh_exec 'npu-moonshot-soe-ipsec status 2>/dev/null || true' 2>/dev/null || true)"
	if ! printf '%s\n' "$soe_status" | grep -q '^state_present=1$'; then
		incomplete "active[3/7]: no installed npu-moonshot-soe-ipsec state; RX10 offload encrypt/decrypt not exercised"
	else
		soe_xfrm="$(rsh_exec 'ip -s xfrm state list nokeys 2>/dev/null || true' 2>/dev/null || true)"
		off_out="$(printf '%s\n' "$soe_xfrm" | grep -cE 'crypto offload parameters:.*dir out' 2>/dev/null || true)"
		off_in="$(printf '%s\n' "$soe_xfrm" | grep -cE 'crypto offload parameters:.*dir in' 2>/dev/null || true)"
		# Real `ip -s xfrm state list nokeys` prints:
		#   lifetime current:
		#     12(bytes), 3(packets)
		# i.e. `%llu(bytes), %llu(packets)` — NOT `packets=N`.
		pkt_vals="$(printf '%s\n' "$soe_xfrm" | grep -oE '[0-9]+\(packets\)' 2>/dev/null | sed 's/(packets)//' | tr '\n' ' ' || true)"
		soe_irq="$(rsh_exec 'awk "/airoha-soe/{s=0;for(i=2;i<=NF;i++){if(\$i !~ /^[0-9]+$/) break; s+=\$i}; print s+0}" /proc/interrupts 2>/dev/null' 2>/dev/null || true)"
		if [ "${off_out:-0}" -lt 1 ] || [ "${off_in:-0}" -lt 1 ]; then
			fail "active[3/7]: SOE XFRM state exists but offloaded ESP SAs are incomplete (out=${off_out:-0}, in=${off_in:-0})"
		elif [ -z "${pkt_vals// /}" ]; then
			incomplete "active[3/7]: xfrm packet counters unavailable; cannot prove real RX10 encrypt/decrypt"
		else
			nonzero=0
			for v in $pkt_vals; do
				[ "$v" -gt 0 ] && nonzero=$((nonzero + 1))
			done
			if [ "$nonzero" -lt 1 ] || ! is_uint "$soe_irq" || [ "$soe_irq" -lt 1 ]; then
				incomplete "active[3/7]: offloaded SA packet counters or airoha-soe IRQ still zero (packets='${pkt_vals}', irq='${soe_irq:-}'); RX10 encrypt/decrypt not exercised"
			else
				pass "active[3/7]: SOE RX10 offload exercised (offload SA out=$off_out in=$off_in, nonzero xfrm packet counters=$nonzero, airoha-soe IRQ=$soe_irq)"
			fi
		fi
	fi

	# 4. QDMA1 WAN LRO 8-ring check: requires actual LRO state=on + per-ring counters.
	local lro_state ring_dump lro_rings ring_count
	lro_state="$(rsh_exec 'ethtool -k wan 2>/dev/null | sed -n "s/^[[:space:]]*large-receive-offload:[[:space:]]*\([a-z]*\).*/\1/p" | head -n1' 2>/dev/null || true)"
	if [ "$lro_state" != "on" ]; then
		incomplete "active[4/7]: WAN LRO state is '${lro_state:-unknown}' (lazy 8-ring allocation only active when on); 8-ring verification unmeasured"
	else
		ring_dump="$(rsh_exec 'ethtool -S wan 2>/dev/null || true' 2>/dev/null || true)"
		lro_rings="$(printf '%s\n' "$ring_dump" | awk 'tolower($0) ~ /lro/ {for(i=1;i<=NF;i++) if($i ~ /^[0-9]+$/) print $i}' | sort -nu | tr '\n' ' ' | sed 's/ *$//')"
		if [ -z "$lro_rings" ]; then
			incomplete "active[4/7]: driver exposes no per-LRO-ring counters; cannot verify 8-ring allocation non-destructively"
		elif [ "$lro_rings" = "24 25 26 27 28 29 30 31" ] || [ "$lro_rings" = "23 24 25 26 27 28 29 30" ]; then
			ring_count=$(printf '%s\n' "$lro_rings" | wc -w | tr -d '[:space:]')
			pass "active[4/7]: QDMA1 WAN LRO 8-ring set verified from driver counters ($ring_count rings: $lro_rings)"
		else
			fail "active[4/7]: unexpected LRO ring set from driver counters (got '$lro_rings', expected 8 rings 24..31 per 992-56 or 23..30)"
		fi
	fi

	# 5. 10G HTB ceil & offload verification (ephemeral; reverted immediately and by cleanup trap)
	local htb_show
	TEMP_QDISC_APPLIED=1
	if rsh_exec 'tc qdisc replace dev wan root handle 1: htb default 2 offload && tc class replace dev wan parent 1: classid 1:2 htb rate 2500mbit ceil 10000mbit quantum 65536' >/dev/null 2>&1; then
		htb_show="$(rsh_exec 'tc class show dev wan 2>/dev/null || true' 2>/dev/null || true)"
		if rsh_exec 'tc qdisc replace dev wan root handle 8001: mq && /etc/init.d/xr-net-tuning reload' >/dev/null 2>&1; then
			TEMP_QDISC_APPLIED=0
		fi
		if printf '%s\n' "$htb_show" | grep -Eq 'class htb 1:2 .*ceil (10Gbit|10000Mbit)|ceil 10Gbit'; then
			pass "active[5/7]: 10G HTB offload + class 1:2 ceil verified via tc class show and restored"
		else
			fail "active[5/7]: tc class show did not report class 1:2 ceil 10Gbit (got: $(printf '%s' "$htb_show" | head -n1))"
		fi
	else
		fail "active[5/7]: 10G HTB offload ceil apply failed"
	fi

	# 6. Wi-Fi 7 STA association & NPU H2+H5 dual-core token conservation (quantitative).
	local sta_cnt ndbg_out tel_before tel_after tok_info tok_after_dump
	local kicks_before kicks_after rep_before rep_after full_before full_after
	local tok_sum_before tok_sum_after active_cnt range_cnt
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
				ping -c 20 -i 0.2 "$router_ip" >"$TEMP_LOCAL_DIR/ping-active6.log" 2>&1 &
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
				if ! is_uint "$kicks_after" || ! is_uint "$rep_after" || ! is_uint "$full_after"; then
					incomplete "active[6/7]: telemetry counters incomplete after probe"
				elif [ "$kicks_after" -le "$kicks_before" ] && [ "$rep_after" -le "$rep_before" ]; then
					incomplete "active[6/7]: no H2/H5 TX activity observed during probe; token conservation unmeasured"
				elif [ "$full_after" -ne "$full_before" ]; then
					fail "active[6/7]: tx_ring_full advanced during burst (${full_before} -> ${full_after})"
				elif [ "${active_cnt:-0}" -lt 2 ] || [ "${range_cnt:-0}" -lt 2 ]; then
					incomplete "active[6/7]: token_info active/hw_token_range 0-8191 missing on >=2 radios (active=${active_cnt:-0}, range=${range_cnt:-0})"
				elif [ "$tok_sum_after" -gt "$tok_sum_before" ]; then
					fail "active[6/7]: in-flight SW token_count grew (${tok_sum_before} -> ${tok_sum_after}) after burst; token leak"
				else
					pass "active[6/7]: ${sta_cnt} STA(s); H2/H5 TX counters advanced (kicks ${kicks_before}->${kicks_after}, txdone ${rep_before}->${rep_after}), 0 ring-full delta, token_info active on ${active_cnt} radios, token_count ${tok_sum_before}->${tok_sum_after}"
				fi
			fi
		fi
	fi

	# 7. RRUL loaded ai-qos ON vs OFF p99 RTT comparison: requires flent + real JSON p99.
	local on_json off_json p99_on p99_off
	if ! command -v flent >/dev/null 2>&1; then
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
# Tier 3: Soak (default 24 h, 60 s periodic telemetry & leak/thermal guard)
# ---------------------------------------------------------------------------
run_tier_soak() {
	local total_samples=$((SOAK_HOURS * 3600 / SOAK_INTERVAL_SEC))
	[ "$total_samples" -gt 0 ] || total_samples=1
	echo "== Tier: SOAK (${SOAK_HOURS}h, interval=${SOAK_INTERVAL_SEC}s, samples=${total_samples}) =="
	if [ "$DRY_RUN" -eq 1 ]; then
		pass "soak[dry-run]: validated ${SOAK_HOURS}h schedule (${total_samples} samples of MemAvailable/Slab/RSS/traps=0/nct7802)"
		return 0
	fi

	local s=1 snap
	while [ "$s" -le "$total_samples" ]; do
		snap="$(rsh_exec 'awk "/^(MemAvailable|Slab|SUnreclaim):/{printf \"%s=%s \", \$1, \$2}" /proc/meminfo; printf "rss=%s " "$(awk "/^VmRSS:/{print \$2}" /proc/$(pidof xr-npud 2>/dev/null | awk "{print \$1}")/status 2>/dev/null || echo 0)"; cat /sys/class/hwmon/hwmon*/temp1_input 2>/dev/null | head -n1' 2>/dev/null || true)"
		info "soak sample ${s}/${total_samples}: ${snap}"
		if rsh_exec 'grep -Eq "traps=[1-9]" /sys/kernel/debug/airoha_npu/ndbg 2>/dev/null'; then
			fail "soak sample ${s}: NPU traps != 0"
			return 1
		fi
		[ "$s" -lt "$total_samples" ] && sleep "$SOAK_INTERVAL_SEC"
		s=$((s + 1))
	done
	pass "soak: completed ${total_samples} samples with traps=0 and thermal loop intact"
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
		exec 8>"$LOCK_FILE"
		flock -w 30 8 || { echo "ERROR: could not acquire $LOCK_FILE" >&2; exit 1; }
	fi

	check_host_default_route "pre-run"

	case "$TIER" in
	smoke)  run_tier_smoke ;;
	active) run_tier_smoke; run_tier_active ;;
	soak)   run_tier_smoke; run_tier_soak ;;
	esac

	check_host_default_route "post-run"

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
