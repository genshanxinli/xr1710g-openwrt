#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
#
# XR1710G Low-Window DMA Coherent Pool (dma_init_coherent_memory bitmap)
# and SWIOTLB Bounce Probe Script (Stage M5 / G9 HIL pre-check).
# Read-only: performs zero Flash or config writes.

set -eu

WINDOW_SECS="${1:-10}"
DEBUGFS="${DEBUGFS_DIR:-/sys/kernel/debug}"

echo "=== XR1710G DMA Coherent Pool & SWIOTLB Probe ==="
echo "timestamp=$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)"
echo "board=$(cat /tmp/sysinfo/board_name 2>/dev/null || echo unknown)"

echo "--- 1. /proc/meminfo MemTotal / MemAvailable ---"
grep -E '^(MemTotal|MemFree|MemAvailable|CmaTotal|CmaFree):' /proc/meminfo 2>/dev/null || true

echo "--- 2. Reserved Memory (npu-dma coherent bitmap pool) ---"
if [ -d /sys/firmware/devicetree/base/reserved-memory ]; then
	ls -1 /sys/firmware/devicetree/base/reserved-memory | grep -iE 'npu|qdma|ramoops|atf' || true
fi
dmesg 2>/dev/null | grep -iE 'OF: reserved mem|npu-dma|npu_dma|coherent|swiotlb' | tail -n 30 || true

echo "--- 3. SWIOTLB Snapshot (t=0) ---"
SWIO_DIR="$DEBUGFS/swiotlb"
if [ -d "$SWIO_DIR" ]; then
	NSLABS="$(cat "$SWIO_DIR/io_tlb_nslabs" 2>/dev/null || echo n/a)"
	USED0="$(cat "$SWIO_DIR/io_tlb_used" 2>/dev/null || echo 0)"
	HIWATER0="$(cat "$SWIO_DIR/io_tlb_used_hiwater" 2>/dev/null || echo n/a)"
	echo "t0: io_tlb_nslabs=$NSLABS io_tlb_used=$USED0 io_tlb_used_hiwater=$HIWATER0"
	sleep "$WINDOW_SECS"
	USED1="$(cat "$SWIO_DIR/io_tlb_used" 2>/dev/null || echo 0)"
	HIWATER1="$(cat "$SWIO_DIR/io_tlb_used_hiwater" 2>/dev/null || echo n/a)"
	echo "t1(+${WINDOW_SECS}s): io_tlb_used=$USED1 io_tlb_used_hiwater=$HIWATER1 delta=$((USED1 - USED0))"
else
	echo "WARN: $SWIO_DIR not present (mount debugfs or check CONFIG_SWIOTLB)"
fi

echo "--- 4. DMA-API Debugfs (if enabled) ---"
if [ -d "$DEBUGFS/dma-api" ]; then
	for f in num_errors min_free_entries num_free_entries; do
		[ -r "$DEBUGFS/dma-api/$f" ] && echo "$f=$(cat "$DEBUGFS/dma-api/$f")"
	done
else
	echo "INFO: $DEBUGFS/dma-api absent (normal for production kernel)"
fi

echo "--- 5. mt7996 NPU/Token Debugfs Counters ---"
for phy in /sys/kernel/debug/ieee80211/phy*; do
	[ -d "$phy/mt76" ] || continue
	echo "phy=$(basename "$phy")"
	for node in xmit-queues npu_stats; do
		[ -r "$phy/mt76/$node" ] && { echo "  [$node]"; head -n 10 "$phy/mt76/$node"; } || true
	done
done
