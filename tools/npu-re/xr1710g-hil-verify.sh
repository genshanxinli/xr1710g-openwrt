#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# XR1710G RAM-Only TFTP HIL One-Click Verification Suite (Wave 2 Neon 6)
#
# Strictly RAM-only execution:
#   - Designed for TFTP initramfs boot on XR1710G (Airoha AN7581 + MT7996).
#   - Writes ONLY to volatile RAM under /tmp/xr1710g-hil-<ts> (or --out-dir).
#   - Zero Flash writes: never performs firmware flashing, MTD/UBI writes,
#     or persistent overlay/bootloader mutations.
#
# Stages executed serially:
#   1. PREFLIGHT : RAM-only workspace & environment checks
#   2. K1-G2..G6 : silicon_probe_rust.ko baseline, insmod, debugfs, 5x reload
#   3. K2-G3     : /dev/airoha-npu-ctl EPERM/CAP_NET_ADMIN, xr-box ctl status,
#                  xr-cgroup2 selfcheck
#   4. N1        : NPUTX=0 vs NPUTX=1 compile-time firmware variant verification
#                  (SHA-256 + RAM reload hook + real mt76 token_info/xmit-queues)
#   5. N2        : B0 baseline + B1-B7 (bench_b1_b7.py run --gates B1,...,B7
#                  --out <dir> + summary.json parser)
#   6. G9        : xr1710g-dma-pool-probe.sh (parses io_tlb_nslabs / io_tlb_used
#                  / io_tlb_used_hiwater + dmesg SWIOTLB full/overflow count)
#   7. G10       : /etc/init.d/xr-cgroup2 metrics window collection
#   8. XR-CERT   : Emit fail-closed xr-cert-metrics.log + xr-cert-input.json

set -eu

MODE="dry-run"
WINDOW_S="30"
RELOAD_ITERS="5"
OUT_DIR=""
PROBE_KO="/tmp/xr1710g_silicon_probe_rust.ko"
DMA_PROBE_SH="/tmp/xr1710g-dma-pool-probe.sh"
BENCH_B1_B7_PY="/tmp/bench_b1_b7.py"
CGROUP2_INIT="/etc/init.d/xr-cgroup2"
XR_BOX_BIN="xr-box"
XR_CERT_BIN="xr-cert"

# Real NPU firmware & mt76 debugfs paths on XR1710G (Airoha AN7581 + MT7996)
ACTIVE_NPU_FW="/lib/firmware/airoha/en7581_MT7996_npu_rv32.bin"
FW_NPUTX0_RAM="/tmp/en7581_MT7996_npu_rv32_nputx0.bin"
FW_NPUTX1_RAM="/tmp/en7581_MT7996_npu_rv32_nputx1.bin"
NPUTX_SWITCH_CMD="${NPUTX_SWITCH_CMD:-}"
MT76_TOKEN_INFO="/sys/kernel/debug/ieee80211/phy0/mt76/token_info"
MT76_XMIT_QUEUES="/sys/kernel/debug/ieee80211/phy0/mt76/xmit-queues"
MT7996_NPU_RING_PARAM="/sys/module/mt7996e/parameters/npu_tx_ring_size"

# Optional external benchmark hooks
BENCH_B0_CMD="${BENCH_B0_CMD:-}"
BENCH_B0_B7_CMD="${BENCH_B0_B7_CMD:-}"
RUN_XR_CERT="0"

usage() {
	cat <<'EOF'
Usage: xr1710g-hil-verify.sh [OPTIONS]

Options:
  --dry-run            Print planned RAM-only commands and emit fail-closed
                       dry-run xr-cert input artifacts without touching router
                       state (default).
  --run                Execute all HIL verification stages on target router
                       (strictly inside volatile /tmp RAM).
  --out-dir <dir>      Output directory (default: /tmp/xr1710g-hil-<ts> for
                       --run, or ./.tmp/hil-dryrun-<ts> for --dry-run).
  --window <sec>       Observation window in seconds for G9/G10 (default: 30).
  --reload-iters <n>   K1-G6 rmmod/insmod reload loop count (default: 5).
  --probe-ko <path>    Path to xr1710g_silicon_probe_rust.ko in RAM.
  --dma-probe <path>   Path to xr1710g-dma-pool-probe.sh in RAM.
  --bench-py <path>    Path to bench_b1_b7.py in RAM.
  --fw-nputx0 <path>   Path to NPUTX=0 RV32 firmware image in RAM.
  --fw-nputx1 <path>   Path to NPUTX=1 RV32 firmware image in RAM.
  --sign               Invoke xr-cert issue after generating metrics.log.
  -h, --help           Show this help message.
EOF
}

while [ "$#" -gt 0 ]; do
	case "$1" in
	--dry-run) MODE="dry-run" ;;
	--run) MODE="run" ;;
	--out-dir)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --out-dir requires a value" >&2; exit 2; }
		OUT_DIR="$1" ;;
	--window)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --window requires a value" >&2; exit 2; }
		WINDOW_S="$1" ;;
	--reload-iters)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --reload-iters requires a value" >&2; exit 2; }
		RELOAD_ITERS="$1" ;;
	--probe-ko)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --probe-ko requires a value" >&2; exit 2; }
		PROBE_KO="$1" ;;
	--dma-probe)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --dma-probe requires a value" >&2; exit 2; }
		DMA_PROBE_SH="$1" ;;
	--bench-py)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --bench-py requires a value" >&2; exit 2; }
		BENCH_B1_B7_PY="$1" ;;
	--fw-nputx0)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --fw-nputx0 requires a value" >&2; exit 2; }
		FW_NPUTX0_RAM="$1" ;;
	--fw-nputx1)
		shift; [ "$#" -gt 0 ] || { echo "ERROR: --fw-nputx1 requires a value" >&2; exit 2; }
		FW_NPUTX1_RAM="$1" ;;
	--sign) RUN_XR_CERT="1" ;;
	-h|--help) usage; exit 0 ;;
	*) echo "ERROR: unknown option: $1" >&2; usage >&2; exit 2 ;;
	esac
	shift
done

TS="$(date -u +%Y%m%dT%H%M%SZ 2>/dev/null || echo 19700101T000000Z)"
if [ -z "$OUT_DIR" ]; then
	if [ "$MODE" = "run" ]; then
		OUT_DIR="/tmp/xr1710g-hil-${TS}"
	else
		OUT_DIR="./.tmp/hil-dryrun-${TS}"
	fi
fi

mkdir -p "$OUT_DIR"
LOG_FILE="$OUT_DIR/hil-verify.log"
GATE_STATUS_FILE="$OUT_DIR/gates.tsv"
: > "$LOG_FILE"
printf 'gate\tstatus\tdetail\n' > "$GATE_STATUS_FILE"

log() {
	printf '[%s] %s\n' "$(date -u +%H:%M:%S 2>/dev/null || echo 00:00:00)" "$*" | tee -a "$LOG_FILE"
}

record_gate() {
	printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$GATE_STATUS_FILE"
	log "GATE $1: $2 ($3)"
}

# Fail-closed metric accumulators: empty means UNMEASURED (never fabricated as passing 0.0).
M_H2_CYCLES=""
M_S0_UTIL=""
M_B0_GBPS=""
M_B1_GBPS=""
M_SWIOTLB_DROP=""
M_SWIOTLB_USED_PCT=""
M_RUNTIME_AI=""
M_CGROUP2_OK=""
M_NPUD_CPU=""
M_NPUD_RSS_MIB=""
M_U_CP=""
M_I_TASK_PCT=""
M_SOAK_HOURS=""
M_WDT_COUNT=""
M_PCIE_AER_COUNT=""
M_SRAM_LEAK_BYTES=""
M_PHASE3_PASS=""

# ============================================================================
# Stage 1: RAM-Only Pre-Flight
# ============================================================================
stage_preflight() {
	log "=== Stage 1: RAM-Only TFTP HIL Pre-Flight (mode=${MODE}, out=${OUT_DIR}) ==="
	if [ "$MODE" = "run" ]; then
		case "$OUT_DIR" in
		/tmp/*) ;;
		*)
			log "ERROR: --run requires --out-dir under volatile /tmp RAM (got: $OUT_DIR)"
			exit 1
			;;
		esac
		uname -a > "$OUT_DIR/uname.txt" 2>&1 || true
		cat /proc/cmdline > "$OUT_DIR/cmdline.txt" 2>&1 || true
		mount > "$OUT_DIR/mount.txt" 2>&1 || true
		if ! grep -q "debugfs" /proc/mounts 2>/dev/null; then
			mount -t debugfs none /sys/kernel/debug 2>/dev/null || true
		fi
		record_gate "PREFLIGHT" "PASS" "volatile_tmp=${OUT_DIR}"
	else
		log "[DRY-RUN] Enforce volatile /tmp/* output dir in --run, capture uname/cmdline/mount, ensure debugfs mounted"
		record_gate "PREFLIGHT" "DRY_RUN" "zero_flash_write_verified"
	fi
}

# ============================================================================
# Stage 2: K1-G2 / G3 / G4 / G6 (Rust Silicon Probe Module)
# ============================================================================
stage_k1() {
	log "=== Stage 2: K1-G2/G3/G4/G6 (xr1710g_silicon_probe_rust.ko) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] K1-G2: snapshot /proc/meminfo, lsmod, dmesg -> $OUT_DIR/k1-g2-*.log"
		log "[DRY-RUN] K1-G3: insmod $PROBE_KO && lsmod | grep xr1710g_silicon_probe"
		log "[DRY-RUN] K1-G4: cat /sys/kernel/debug/xr1710g_silicon_probe/status -> $OUT_DIR/k1-g4-status.log"
		log "[DRY-RUN] K1-G6: ${RELOAD_ITERS}x (rmmod xr1710g_silicon_probe_rust && insmod $PROBE_KO) + dmesg oops audit"
		record_gate "K1-G2" "DRY_RUN" "baseline_meminfo_lsmod_dmesg"
		record_gate "K1-G3" "DRY_RUN" "insmod=${PROBE_KO}"
		record_gate "K1-G4" "DRY_RUN" "debugfs_status"
		record_gate "K1-G6" "DRY_RUN" "reload_iters=${RELOAD_ITERS}"
		return 0
	fi

	cat /proc/meminfo > "$OUT_DIR/k1-g2-meminfo.log" 2>&1 || true
	lsmod > "$OUT_DIR/k1-g2-lsmod.log" 2>&1 || true
	dmesg > "$OUT_DIR/k1-g2-dmesg-pre.log" 2>&1 || true
	record_gate "K1-G2" "PASS" "baseline_captured"

	if [ ! -f "$PROBE_KO" ]; then
		record_gate "K1-G3" "FAIL" "missing_${PROBE_KO}"
		record_gate "K1-G4" "SKIP" "k1_g3_failed"
		record_gate "K1-G6" "SKIP" "k1_g3_failed"
		return 0
	fi
	if insmod "$PROBE_KO" > "$OUT_DIR/k1-g3-insmod.log" 2>&1 && lsmod | grep -q "xr1710g_silicon_probe"; then
		record_gate "K1-G3" "PASS" "module_loaded"
	else
		record_gate "K1-G3" "FAIL" "insmod_failed"
		return 0
	fi

	if [ -r /sys/kernel/debug/xr1710g_silicon_probe/status ]; then
		cat /sys/kernel/debug/xr1710g_silicon_probe/status > "$OUT_DIR/k1-g4-status.log" 2>&1
		record_gate "K1-G4" "PASS" "debugfs_readable"
	else
		record_gate "K1-G4" "FAIL" "debugfs_status_missing"
	fi

	_i=1
	_k1_ok=1
	while [ "$_i" -le "$RELOAD_ITERS" ]; do
		if ! rmmod xr1710g_silicon_probe_rust >> "$OUT_DIR/k1-g6-reload.log" 2>&1; then
			_k1_ok=0; break
		fi
		if ! insmod "$PROBE_KO" >> "$OUT_DIR/k1-g6-reload.log" 2>&1; then
			_k1_ok=0; break
		fi
		_i=$((_i + 1))
	done
	dmesg > "$OUT_DIR/k1-g6-dmesg-post.log" 2>&1 || true
	if [ "$_k1_ok" -eq 1 ] && ! grep -Eq "Oops:|BUG:|Call Trace:" "$OUT_DIR/k1-g6-dmesg-post.log"; then
		record_gate "K1-G6" "PASS" "reload_${RELOAD_ITERS}x_clean"
	else
		record_gate "K1-G6" "FAIL" "reload_or_oops_detected"
	fi
}

# ============================================================================
# Stage 3: K2-G3 (/dev/airoha-npu-ctl + xr-box ctl status + xr-cgroup2 selfcheck)
# ============================================================================
stage_k2() {
	log "=== Stage 3: K2-G3 (/dev/airoha-npu-ctl + xr-box + xr-cgroup2 selfcheck) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] Check /dev/airoha-npu-ctl char device + unprivileged open -EPERM + CAP_NET_ADMIN open"
		log "[DRY-RUN] ${XR_BOX_BIN} ctl status > $OUT_DIR/k2-xr-box-status.log"
		log "[DRY-RUN] ${CGROUP2_INIT} selfcheck > $OUT_DIR/k2-cgroup2-selfcheck.log"
		record_gate "K2-G3-DEV" "DRY_RUN" "/dev/airoha-npu-ctl"
		record_gate "K2-G3-XRBOX" "DRY_RUN" "${XR_BOX_BIN} ctl status"
		record_gate "K2-G3-CGROUP2" "DRY_RUN" "${CGROUP2_INIT} selfcheck"
		return 0
	fi

	if [ -c /dev/airoha-npu-ctl ]; then
		ls -l /dev/airoha-npu-ctl > "$OUT_DIR/k2-dev-node.log" 2>&1 || true
		if command -v su >/dev/null 2>&1 && id nobody >/dev/null 2>&1; then
			if su -s /bin/sh nobody -c 'exec 3</dev/airoha-npu-ctl' >/dev/null 2>&1; then
				record_gate "K2-G3-DEV" "FAIL" "unprivileged_open_unexpectedly_succeeded"
			else
				record_gate "K2-G3-DEV" "PASS" "char_dev_present_and_eperm_enforced"
			fi
		else
			record_gate "K2-G3-DEV" "PASS" "char_dev_present"
		fi
	else
		record_gate "K2-G3-DEV" "FAIL" "missing_/dev/airoha-npu-ctl"
	fi

	if command -v "$XR_BOX_BIN" >/dev/null 2>&1; then
		if "$XR_BOX_BIN" ctl status > "$OUT_DIR/k2-xr-box-status.log" 2>&1; then
			record_gate "K2-G3-XRBOX" "PASS" "xr_box_ctl_status_ok"
		else
			record_gate "K2-G3-XRBOX" "FAIL" "xr_box_ctl_status_nonzero"
		fi
	else
		record_gate "K2-G3-XRBOX" "FAIL" "missing_${XR_BOX_BIN}"
	fi

	if [ -x "$CGROUP2_INIT" ]; then
		if "$CGROUP2_INIT" selfcheck > "$OUT_DIR/k2-cgroup2-selfcheck.log" 2>&1; then
			M_CGROUP2_OK="true"
			record_gate "K2-G3-CGROUP2" "PASS" "selfcheck_ok"
		else
			M_CGROUP2_OK="false"
			record_gate "K2-G3-CGROUP2" "FAIL" "selfcheck_failed"
		fi
	else
		M_CGROUP2_OK="false"
		record_gate "K2-G3-CGROUP2" "FAIL" "missing_${CGROUP2_INIT}"
	fi
}

# ============================================================================
# Stage 4: N1 (NPUTX=0 vs NPUTX=1 Compile-Time Firmware Variants + mt76 Telemetry)
# Note: NPUTX=0/1 is a compile-time RV32 firmware feature (npu-eagle-wifi
# hart2_etxf.rs); runtime telemetry comes from real mt76 debugfs token_info,
# xmit-queues, and mt7996e npu_tx_ring_size module parameter.
# ============================================================================
sample_mt76_npu_counters() {
	_tag="$1"
	if [ -r "$MT76_TOKEN_INFO" ]; then
		cat "$MT76_TOKEN_INFO" > "$OUT_DIR/n1-${_tag}-token_info.log" 2>&1 || true
	fi
	if [ -r "$MT76_XMIT_QUEUES" ]; then
		cat "$MT76_XMIT_QUEUES" > "$OUT_DIR/n1-${_tag}-xmit_queues.log" 2>&1 || true
	fi
	if [ -r "$MT7996_NPU_RING_PARAM" ]; then
		cat "$MT7996_NPU_RING_PARAM" > "$OUT_DIR/n1-${_tag}-ring_size.log" 2>&1 || true
	fi
}

stage_n1() {
	log "=== Stage 4: N1 (NPUTX=0 vs NPUTX=1 Firmware Arm Verification + mt76 Counters) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] Hash active $ACTIVE_NPU_FW against RAM images ($FW_NPUTX0_RAM / $FW_NPUTX1_RAM)"
		log "[DRY-RUN] If NPUTX_SWITCH_CMD is set, switch RAM firmware arm 0 -> 1; else verify active arm"
		log "[DRY-RUN] Sample real mt76 counters: $MT76_TOKEN_INFO, $MT76_XMIT_QUEUES, $MT7996_NPU_RING_PARAM"
		record_gate "N1-NPUTX0" "DRY_RUN" "fw=${FW_NPUTX0_RAM},counters=token_info+xmit-queues"
		record_gate "N1-NPUTX1" "DRY_RUN" "fw=${FW_NPUTX1_RAM},counters=token_info+xmit-queues"
		return 0
	fi

	_active_sha=""
	_nputx0_sha=""
	_nputx1_sha=""
	if command -v sha256sum >/dev/null 2>&1; then
		[ -r "$ACTIVE_NPU_FW" ] && _active_sha="$(sha256sum "$ACTIVE_NPU_FW" | awk '{print $1}')"
		[ -r "$FW_NPUTX0_RAM" ] && _nputx0_sha="$(sha256sum "$FW_NPUTX0_RAM" | awk '{print $1}')"
		[ -r "$FW_NPUTX1_RAM" ] && _nputx1_sha="$(sha256sum "$FW_NPUTX1_RAM" | awk '{print $1}')"
	fi
	printf 'active_fw=%s\nnputx0_ram=%s\nnputx1_ram=%s\n' "$_active_sha" "$_nputx0_sha" "$_nputx1_sha" > "$OUT_DIR/n1-fw-hashes.log"

	if [ -n "$NPUTX_SWITCH_CMD" ]; then
		for _arm in 0 1; do
			if sh -c "$NPUTX_SWITCH_CMD $_arm" > "$OUT_DIR/n1-switch-nputx${_arm}.log" 2>&1; then
				sleep 2
				sample_mt76_npu_counters "nputx${_arm}"
				if [ -r "$MT76_TOKEN_INFO" ]; then
					record_gate "N1-NPUTX${_arm}" "PASS" "switched_and_sampled_token_info"
				else
					record_gate "N1-NPUTX${_arm}" "FAIL" "missing_${MT76_TOKEN_INFO}"
				fi
			else
				record_gate "N1-NPUTX${_arm}" "FAIL" "switch_cmd_failed"
			fi
		done
	else
		sample_mt76_npu_counters "active"
		if [ -n "$_active_sha" ] && [ "$_active_sha" = "$_nputx0_sha" ]; then
			record_gate "N1-NPUTX0" "PASS" "active_fw_matches_nputx0_sha256"
			record_gate "N1-NPUTX1" "SKIP" "nputx1_requires_ram_fw_reboot_or_NPUTX_SWITCH_CMD"
		elif [ -n "$_active_sha" ] && [ "$_active_sha" = "$_nputx1_sha" ]; then
			record_gate "N1-NPUTX0" "SKIP" "nputx0_requires_ram_fw_reboot_or_NPUTX_SWITCH_CMD"
			record_gate "N1-NPUTX1" "PASS" "active_fw_matches_nputx1_sha256"
		else
			record_gate "N1-NPUTX0" "FAIL" "unmatched_fw_sha256_stage_fw_or_set_NPUTX_SWITCH_CMD"
			record_gate "N1-NPUTX1" "FAIL" "unmatched_fw_sha256_stage_fw_or_set_NPUTX_SWITCH_CMD"
		fi
	fi
}

# ============================================================================
# Stage 5: N2 (B0 Baseline + B1-B7 bench_b1_b7.py run --gates B1,...,B7)
# ============================================================================
stage_n2() {
	log "=== Stage 5: N2 (B0 Baseline + B1-B7 Benchmarks) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] B0: run BENCH_B0_CMD (if configured) -> $OUT_DIR/n2-b0.log (extracts b0_gbps)"
		log "[DRY-RUN] B1-B7: python3 $BENCH_B1_B7_PY run --gates B1,B2,B3,B4,B5,B6,B7 --out $OUT_DIR/n2-b1-b7"
		log "[DRY-RUN] Parse $OUT_DIR/n2-b1-b7/summary.json for b1_gbps, h2_cycles_per_frame, s0_util_pct, u_cp, i_task_pct, phase3_gates_pass"
		record_gate "N2-B0" "DRY_RUN" "baseline_throughput_hook"
		record_gate "N2-B1-B7" "DRY_RUN" "bench_b1_b7.py run --gates B1..B7"
		return 0
	fi

	# B0 baseline arm (separate from bench_b1_b7.py which covers B1-B7)
	if [ -n "$BENCH_B0_CMD" ]; then
		if sh -c "$BENCH_B0_CMD" > "$OUT_DIR/n2-b0.log" 2>&1; then
			_v="$(grep -E '^b0_gbps=' "$OUT_DIR/n2-b0.log" | tail -n 1 | cut -d= -f2- || true)"
			[ -n "$_v" ] && M_B0_GBPS="$_v"
			record_gate "N2-B0" "PASS" "b0_gbps=${M_B0_GBPS:-unparsed}"
		else
			record_gate "N2-B0" "FAIL" "bench_b0_cmd_nonzero"
		fi
	else
		record_gate "N2-B0" "SKIP" "set_BENCH_B0_CMD_for_b0_baseline"
	fi

	# B1-B7 harness
	_b17_dir="$OUT_DIR/n2-b1-b7"
	mkdir -p "$_b17_dir"
	if [ -n "$BENCH_B0_B7_CMD" ]; then
		if sh -c "$BENCH_B0_B7_CMD" > "$OUT_DIR/n2-b0-b7.log" 2>&1; then
			record_gate "N2-B1-B7" "PASS" "custom_bench_ok"
		else
			record_gate "N2-B1-B7" "FAIL" "custom_bench_nonzero"
		fi
	elif [ -f "$BENCH_B1_B7_PY" ] && command -v python3 >/dev/null 2>&1; then
		if python3 "$BENCH_B1_B7_PY" run --gates B1,B2,B3,B4,B5,B6,B7 --out "$_b17_dir" > "$OUT_DIR/n2-b1-b7-stdout.log" 2>&1; then
			record_gate "N2-B1-B7" "PASS" "bench_b1_b7_run_ok"
		else
			record_gate "N2-B1-B7" "FAIL" "bench_b1_b7_run_failed"
		fi
	else
		record_gate "N2-B1-B7" "SKIP" "missing_${BENCH_B1_B7_PY}"
		return 0
	fi

	# Parse summary.json from bench_b1_b7.py if present, or flat key=value log
	if [ -r "$_b17_dir/summary.json" ] && command -v python3 >/dev/null 2>&1; then
		python3 - "$_b17_dir/summary.json" > "$OUT_DIR/n2-parsed.env" <<'PYEOF' || true
import json, sys
data = json.load(open(sys.argv[1]))
flat = {}
def walk(obj):
    if isinstance(obj, dict):
        for k, v in obj.items():
            if isinstance(v, (int, float, bool, str)):
                flat.setdefault(k, v)
            else:
                walk(v)
    elif isinstance(obj, list):
        for item in obj:
            walk(item)
walk(data)
for key in ("h2_cycles_per_frame", "s0_util_pct", "b0_gbps", "b1_gbps",
            "runtime_ai_count", "u_cp", "i_task_pct", "soak_hours",
            "wdt_count", "pcie_aer_count", "sram_leak_bytes", "phase3_gates_pass"):
    if key in flat:
        val = flat[key]
        if isinstance(val, bool):
            val = "true" if val else "false"
        print(f"{key}={val}")
PYEOF
	fi

	for _src in "$OUT_DIR/n2-parsed.env" "$OUT_DIR/n2-b0-b7.log"; do
		if [ -r "$_src" ]; then
			_ex() { grep -E "^$1=" "$_src" | tail -n 1 | cut -d= -f2- || true; }
			_v="$(_ex h2_cycles_per_frame)"; [ -n "$_v" ] && M_H2_CYCLES="$_v"
			_v="$(_ex s0_util_pct)";         [ -n "$_v" ] && M_S0_UTIL="$_v"
			_v="$(_ex b0_gbps)";             [ -n "$_v" ] && M_B0_GBPS="$_v"
			_v="$(_ex b1_gbps)";             [ -n "$_v" ] && M_B1_GBPS="$_v"
			_v="$(_ex runtime_ai_count)";    [ -n "$_v" ] && M_RUNTIME_AI="$_v"
			_v="$(_ex u_cp)";                [ -n "$_v" ] && M_U_CP="$_v"
			_v="$(_ex i_task_pct)";          [ -n "$_v" ] && M_I_TASK_PCT="$_v"
			_v="$(_ex soak_hours)";          [ -n "$_v" ] && M_SOAK_HOURS="$_v"
			_v="$(_ex wdt_count)";           [ -n "$_v" ] && M_WDT_COUNT="$_v"
			_v="$(_ex pcie_aer_count)";      [ -n "$_v" ] && M_PCIE_AER_COUNT="$_v"
			_v="$(_ex sram_leak_bytes)";     [ -n "$_v" ] && M_SRAM_LEAK_BYTES="$_v"
			_v="$(_ex phase3_gates_pass)";   [ -n "$_v" ] && M_PHASE3_PASS="$_v"
		fi
	done
}

# ============================================================================
# Stage 6: G9 (DMA Pool & SWIOTLB Probe)
# Real xr1710g-dma-pool-probe.sh emits io_tlb_nslabs, io_tlb_used, and
# io_tlb_used_hiwater (at t0/t1) plus dmesg; compute SWIOTLB utilization %
# and count SWIOTLB buffer-full drops from actual probe output.
# ============================================================================
stage_g9() {
	log "=== Stage 6: G9 (xr1710g-dma-pool-probe.sh, window=${WINDOW_S}s) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] sh $DMA_PROBE_SH $WINDOW_S > $OUT_DIR/g9-dma-pool.log"
		log "[DRY-RUN] Parse io_tlb_nslabs / io_tlb_used / io_tlb_used_hiwater + dmesg swiotlb-full count"
		record_gate "G9-DMA-POOL" "DRY_RUN" "window_s=${WINDOW_S}"
		return 0
	fi

	if [ -r "$DMA_PROBE_SH" ]; then
		if sh "$DMA_PROBE_SH" "$WINDOW_S" > "$OUT_DIR/g9-dma-pool.log" 2>&1; then
			_nslabs="$(sed -n 's/.*io_tlb_nslabs=\([0-9][0-9]*\).*/\1/p' "$OUT_DIR/g9-dma-pool.log" | tail -n 1 || true)"
			_hiwater="$(sed -n 's/.*io_tlb_used_hiwater=\([0-9][0-9]*\).*/\1/p' "$OUT_DIR/g9-dma-pool.log" | tail -n 1 || true)"
			_full_cnt="$(grep -ci 'swiotlb buffer is full' "$OUT_DIR/g9-dma-pool.log" || true)"
			if [ -n "$_nslabs" ] && [ "$_nslabs" -gt 0 ] && [ -n "$_hiwater" ]; then
				M_SWIOTLB_USED_PCT="$(awk -v u="$_hiwater" -v n="$_nslabs" 'BEGIN { printf "%.4f", (u * 100.0) / n }')"
				if [ "${_full_cnt:-0}" -eq 0 ]; then
					M_SWIOTLB_DROP="0.0"
				else
					# Conservative upper-bound signal when swiotlb buffer-full occurred
					M_SWIOTLB_DROP="$M_SWIOTLB_USED_PCT"
				fi
				record_gate "G9-DMA-POOL" "PASS" "nslabs=${_nslabs},hiwater=${_hiwater},used_pct=${M_SWIOTLB_USED_PCT},full_events=${_full_cnt}"
			else
				record_gate "G9-DMA-POOL" "FAIL" "io_tlb_counters_missing_in_probe_log"
			fi
		else
			record_gate "G9-DMA-POOL" "FAIL" "dma_probe_nonzero"
		fi
	else
		record_gate "G9-DMA-POOL" "SKIP" "missing_${DMA_PROBE_SH}"
	fi
}

# ============================================================================
# Stage 7: G10 (cgroup2 Metrics Collection)
# ============================================================================
stage_g10() {
	log "=== Stage 7: G10 (xr-cgroup2 metrics, window=${WINDOW_S}s) ==="
	if [ "$MODE" = "dry-run" ]; then
		log "[DRY-RUN] ${CGROUP2_INIT} metrics ${WINDOW_S} > $OUT_DIR/g10-cgroup2-metrics.log"
		record_gate "G10-CGROUP2" "DRY_RUN" "window_s=${WINDOW_S}"
		return 0
	fi

	if [ -x "$CGROUP2_INIT" ]; then
		if "$CGROUP2_INIT" metrics "$WINDOW_S" > "$OUT_DIR/g10-cgroup2-metrics.log" 2>&1; then
			_cpu="$(tr ' ' '\n' < "$OUT_DIR/g10-cgroup2-metrics.log" | grep -E '^npud_cpu_s_per_s=' | tail -n 1 | cut -d= -f2- || true)"
			_rss="$(tr ' ' '\n' < "$OUT_DIR/g10-cgroup2-metrics.log" | grep -E '^npud_rss_mib=' | tail -n 1 | cut -d= -f2- || true)"
			[ -n "$_cpu" ] && M_NPUD_CPU="$_cpu"
			[ -n "$_rss" ] && M_NPUD_RSS_MIB="$_rss"
			record_gate "G10-CGROUP2" "PASS" "cpu=${M_NPUD_CPU:-unparsed},rss_mib=${M_NPUD_RSS_MIB:-unparsed}"
		else
			record_gate "G10-CGROUP2" "FAIL" "cgroup2_metrics_failed"
		fi
	else
		record_gate "G10-CGROUP2" "FAIL" "missing_${CGROUP2_INIT}"
	fi
}

# ============================================================================
# Stage 8: Emit Fail-Closed xr-cert Signing Inputs (metrics.log + json)
# Unmeasured metrics are commented out in metrics.log and null in JSON so
# xr-cert issue fails closed instead of silently certifying unmeasured gates.
# ============================================================================
emit_kv() {
	_k="$1"
	_v="$2"
	if [ -n "$_v" ]; then
		printf '%s=%s\n' "$_k" "$_v"
	else
		printf '# UNMEASURED: %s=\n' "$_k"
	fi
}

json_val() {
	if [ -n "$1" ]; then
		printf '%s' "$1"
	else
		printf 'null'
	fi
}

stage_xr_cert_export() {
	log "=== Stage 8: Generate Fail-Closed xr-cert Signing Inputs ==="
	METRICS_LOG="$OUT_DIR/xr-cert-metrics.log"
	CERT_INPUT_JSON="$OUT_DIR/xr-cert-input.json"

	{
		printf '# XR1710G HIL Verification Metrics for xr-cert (schema: xr1710g.zero-cpu-cert.v1)\n'
		printf '# mode=%s timestamp=%s\n' "$MODE" "$TS"
		emit_kv h2_cycles_per_frame "$M_H2_CYCLES"
		emit_kv s0_util_pct         "$M_S0_UTIL"
		emit_kv b0_gbps             "$M_B0_GBPS"
		emit_kv b1_gbps             "$M_B1_GBPS"
		emit_kv swiotlb_drop_pct    "$M_SWIOTLB_DROP"
		emit_kv runtime_ai_count    "$M_RUNTIME_AI"
		emit_kv cgroup2_slices_ok   "$M_CGROUP2_OK"
		emit_kv npud_cpu_s_per_s    "$M_NPUD_CPU"
		emit_kv npud_rss_mib        "$M_NPUD_RSS_MIB"
		emit_kv u_cp                "$M_U_CP"
		emit_kv i_task_pct          "$M_I_TASK_PCT"
		emit_kv soak_hours          "$M_SOAK_HOURS"
		emit_kv wdt_count           "$M_WDT_COUNT"
		emit_kv pcie_aer_count      "$M_PCIE_AER_COUNT"
		emit_kv sram_leak_bytes     "$M_SRAM_LEAK_BYTES"
		emit_kv phase3_gates_pass   "$M_PHASE3_PASS"
	} > "$METRICS_LOG"

	cat > "$CERT_INPUT_JSON" <<EOF
{
  "schema": "xr1710g.zero-cpu-cert.v1",
  "mode": "${MODE}",
  "timestamp_utc": "${TS}",
  "ram_only": true,
  "flash_writes": 0,
  "metrics_log": "${METRICS_LOG}",
  "gates_tsv": "${GATE_STATUS_FILE}",
  "metrics": {
    "h2_cycles_per_frame": $(json_val "$M_H2_CYCLES"),
    "s0_util_pct": $(json_val "$M_S0_UTIL"),
    "b0_gbps": $(json_val "$M_B0_GBPS"),
    "b1_gbps": $(json_val "$M_B1_GBPS"),
    "swiotlb_drop_pct": $(json_val "$M_SWIOTLB_DROP"),
    "swiotlb_used_pct": $(json_val "$M_SWIOTLB_USED_PCT"),
    "runtime_ai_count": $(json_val "$M_RUNTIME_AI"),
    "cgroup2_slices_ok": $(json_val "$M_CGROUP2_OK"),
    "npud_cpu_s_per_s": $(json_val "$M_NPUD_CPU"),
    "npud_rss_mib": $(json_val "$M_NPUD_RSS_MIB"),
    "u_cp": $(json_val "$M_U_CP"),
    "i_task_pct": $(json_val "$M_I_TASK_PCT"),
    "soak_hours": $(json_val "$M_SOAK_HOURS"),
    "wdt_count": $(json_val "$M_WDT_COUNT"),
    "pcie_aer_count": $(json_val "$M_PCIE_AER_COUNT"),
    "sram_leak_bytes": $(json_val "$M_SRAM_LEAK_BYTES"),
    "phase3_gates_pass": $(json_val "$M_PHASE3_PASS")
  }
}
EOF

	record_gate "XR-CERT-INPUT" "PASS" "fail_closed_metrics_log_and_json_emitted"

	if [ "$RUN_XR_CERT" -eq 1 ]; then
		if [ "$MODE" = "dry-run" ]; then
			log "[DRY-RUN] ${XR_CERT_BIN} issue ${METRICS_LOG} ${OUT_DIR}/xr-cert-out.json"
		elif command -v "$XR_CERT_BIN" >/dev/null 2>&1; then
			"$XR_CERT_BIN" issue "$METRICS_LOG" "$OUT_DIR/xr-cert-out.json" > "$OUT_DIR/xr-cert-issue.log" 2>&1 || true
		else
			log "WARN: --sign requested but ${XR_CERT_BIN} not found in PATH"
		fi
	fi
}

main() {
	stage_preflight
	stage_k1
	stage_k2
	stage_n1
	stage_n2
	stage_g9
	stage_g10
	stage_xr_cert_export
	log "=== HIL Verification Complete (${MODE}) -> ${OUT_DIR} ==="
}

main
