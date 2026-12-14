#!/bin/sh
# XR1710G AN7581 PPE/NPU Hardware Offload & Latency Telemetry Collector
# Run before and after enabling stack components to verify zero regression on hardware offload.
#
# Usage:
#   sh bench-ppe-offload.sh [label] [ping_target]

set -eu

LABEL="${1:-baseline}"
PING_TARGET="${2:-223.5.5.5}"

printf '=== XR1710G PPE/NPU Offload & Latency Snapshot [%s] ===\n' "$LABEL"
printf 'Timestamp : %s\n' "$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null || printf unknown)"
printf 'Load Avg  : %s\n' "$(cat /proc/loadavg)"

printf '\n--- Memory & Overlay ---\n'
free -m 2>/dev/null || true
df -h /overlay 2>/dev/null || true

printf '\n--- CPU SoftIRQ Snapshot (/proc/stat) ---\n'
grep '^cpu ' /proc/stat

printf '\n--- nftables Flowtable & Hardware Offload ---\n'
if command -v nft >/dev/null 2>&1; then
	nft list flowtables 2>/dev/null || true
fi
for ppe_path in /sys/kernel/debug/ppe0/entries /sys/kernel/debug/airoha/ppe /sys/kernel/debug/mtk_ppe/entries; do
	if [ -r "$ppe_path" ]; then
		BND="$(grep -c 'BND' "$ppe_path" 2>/dev/null || printf 0)"
		TOT="$(wc -l < "$ppe_path" 2>/dev/null || printf 0)"
		printf 'PPE (%s): total=%s bound=%s\n' "$ppe_path" "$TOT" "$BND"
	fi
done

printf '\n--- Active Stack Processes ---\n'
for proc in dae easytier-core tailscaled smartdns lucky; do
	if pgrep -x "$proc" >/dev/null 2>&1; then
		printf '  [RUNNING] %s\n' "$proc"
	else
		printf '  [STOPPED] %s\n' "$proc"
	fi
done

printf '\n--- Ping Latency Probe (%s, 10 packets) ---\n' "$PING_TARGET"
ping -c 10 -W 2 "$PING_TARGET" 2>/dev/null | tail -n 3 || printf 'Ping probe failed.\n'
