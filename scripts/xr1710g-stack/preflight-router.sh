#!/bin/sh
# XR1710G Read-Only Router Preflight Audit
# Usage:
#   Run directly on router: sh preflight-router.sh
#   Or from host over SSH:  ssh root@192.168.111.1 'sh -s' < scripts/xr1710g-stack/preflight-router.sh

set -eu

KVER="$(uname -r)"
ARCH="$(uname -m)"

printf '=== XR1710G Router Preflight Audit ===\n'
printf 'Kernel : %s (%s)\n' "$KVER" "$ARCH"
if [ -r /etc/openwrt_release ]; then
	. /etc/openwrt_release
	printf 'Release: %s | Target: %s | Arch: %s\n' \
		"${DISTRIB_RELEASE:-unknown}" \
		"${DISTRIB_TARGET:-unknown}" \
		"${DISTRIB_ARCH:-unknown}"
fi

printf '\n--- 1. Memory & Storage (/overlay) ---\n'
free -m 2>/dev/null || cat /proc/meminfo | head -n 5
df -h / /overlay /tmp 2>/dev/null || df -h

printf '\n--- 2. AN7581 PPE/NPU & Flow Offload Status ---\n'
if command -v uci >/dev/null 2>&1; then
	printf 'firewall.defaults.flow_offloading    = %s\n' "$(uci -q get firewall.@defaults[0].flow_offloading || printf unset)"
	printf 'firewall.defaults.flow_offloading_hw = %s\n' "$(uci -q get firewall.@defaults[0].flow_offloading_hw || printf unset)"
fi
if command -v nft >/dev/null 2>&1; then
	nft list flowtables 2>/dev/null | head -n 20 || true
fi
for ppe_path in /sys/kernel/debug/ppe0/entries /sys/kernel/debug/airoha/ppe /sys/kernel/debug/mtk_ppe/entries; do
	if [ -r "$ppe_path" ]; then
		PPE_CNT="$(wc -l < "$ppe_path" 2>/dev/null || printf 0)"
		printf 'PPE debugfs (%s): %s lines\n' "$ppe_path" "$PPE_CNT"
	fi
done

printf '\n--- 3. dae eBPF & BTF Readiness ---\n'
CFG_CMD=""
if [ -r /proc/config.gz ] && command -v zcat >/dev/null 2>&1; then
	CFG_CMD="zcat /proc/config.gz"
elif [ -r "/boot/config-$KVER" ]; then
	CFG_CMD="cat /boot/config-$KVER"
fi

if [ -n "$CFG_CMD" ]; then
	MISSING=0
	for opt in CONFIG_BPF CONFIG_BPF_SYSCALL CONFIG_BPF_JIT CONFIG_CGROUPS \
		CONFIG_CGROUP_BPF CONFIG_KPROBES CONFIG_KPROBE_EVENTS \
		CONFIG_BPF_EVENTS CONFIG_BPF_STREAM_PARSER \
		CONFIG_NET_INGRESS CONFIG_NET_EGRESS; do
		VAL="$($CFG_CMD | grep -E "^${opt}=" || true)"
		if [ -n "$VAL" ]; then
			printf '  [OK]   %s\n' "$VAL"
		else
			printf '  [MISS] %s\n' "$opt"
			MISSING=$((MISSING + 1))
		fi
	done
	printf 'Missing required built-in kernel options for dae: %d\n' "$MISSING"
else
	printf '  [WARN] /proc/config.gz not available; cannot inspect built-in kconfig.\n'
fi

if [ -r /sys/kernel/btf/vmlinux ]; then
	printf '  [OK]   In-kernel BTF present: /sys/kernel/btf/vmlinux\n'
elif [ -r "/usr/lib/debug/boot/vmlinux-$KVER" ]; then
	printf '  [OK]   External BTF present: /usr/lib/debug/boot/vmlinux-%s\n' "$KVER"
elif [ -r /usr/lib/debug/boot/vmlinux ]; then
	printf '  [OK]   External BTF present: /usr/lib/debug/boot/vmlinux\n'
else
	printf '  [MISS] No BTF found (/sys/kernel/btf/vmlinux or /usr/lib/debug/boot/vmlinux-%s)\n' "$KVER"
fi

printf '\n--- 4. Key Kernel Modules ---\n'
for mod in veth tun wireguard cls_bpf sch_ingress nf_flow_table; do
	if lsmod 2>/dev/null | grep -q "^${mod}[[:space:]]" || [ -d "/sys/module/${mod}" ]; then
		printf '  [LOADED]  %s\n' "$mod"
	else
		printf '  [ABSENT]  %s\n' "$mod"
	fi
done

printf '\n--- 5. Installed Stack Components ---\n'
for bin in dae wg easytier-core tailscale smartdns lucky banip-service.sh; do
	if command -v "$bin" >/dev/null 2>&1; then
		printf '  [FOUND]   %s -> %s\n' "$bin" "$(command -v "$bin")"
	else
		printf '  [NONE]    %s\n' "$bin"
	fi
done

printf '\nPreflight audit complete (read-only).\n'
