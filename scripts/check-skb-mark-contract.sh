#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
#
# Silicon Ceiling Wave 1 (W1-03 / CANON-069):
# Cross-repo read-only static guard for skb->mark 32-bit orthogonal contract v2.
#
# Usage:
#   check-skb-mark-contract.sh [--repo-root <dir>] [--skip-ce-drift] [--self-test]

set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
SKIP_CE_DRIFT=0
SELF_TEST=0

while [ $# -gt 0 ]; do
	case "$1" in
	--repo-root)
		[ $# -ge 2 ] || { echo "FAIL: --repo-root requires a path" >&2; exit 2; }
		REPO_ROOT="$2"
		shift 2
		;;
	--skip-ce-drift)
		SKIP_CE_DRIFT=1
		shift
		;;
	--self-test)
		SELF_TEST=1
		shift
		;;
	-h|--help)
		echo "Usage: $0 [--repo-root <dir>] [--skip-ce-drift] [--self-test]"
		exit 0
		;;
	*)
		echo "FAIL: unknown argument: $1" >&2
		exit 2
		;;
	esac
done

fail() {
	echo "FAIL: $*" >&2
	exit 1
}

require_file() {
	[ ! -L "$1" ] || fail "refusing symlinked required file: $1"
	[ -f "$1" ] || fail "missing required file: $1"
}

require_grep() {
	file="$1"
	pattern="$2"
	label="$3"
	grep -Eq -- "$pattern" "$file" || fail "$label (pattern '$pattern' not found in $file)"
}

# Emit only active added lines of a unified diff: skip the '+++' file header,
# strip trailing '//' comments and drop comment-only lines (C block/line
# comments, ucode '//' comments).  Patch commit messages and removed ('-')
# context lines are never considered, so a retained prose mention of
# 0x40000000 / 0x20000000 / "meta secpath exists" can no longer mask a code
# regression.
patch_added_code() {
	grep -E '^\+' "$1" | grep -Ev '^\+\+\+' | \
		sed -e 's@//.*@@' | \
		grep -Ev '^\+[[:space:]]*(\*|/\*|//|$)' || true
}

# Header static-assert body anchors: a tampered assertion body such as
# `... == 0U || 1U` (tautology) must fail closed, so each of the 16 contract
# v2 assertions is anchored by its exact normalized expression line(s).
require_hdr_assert() {
	hdr="$1"
	label="$2"
	shift 2
	norm_hdr="$(norm_file "$hdr")"
	for expr in "$@"; do
		printf '%s\n' "$norm_hdr" | grep -Fqx -- "$expr" || \
			fail "$label (exact assertion line missing in $hdr: $expr)"
	done
}

# Emit source lines with comments stripped (block comments on one line and
# trailing '//' comments), so comment prose cannot satisfy a code anchor.
code_lines() {
	sed -e 's@/\*.*\*/@@' -e 's@//.*@@' "$1" | \
		grep -Ev '^[[:space:]]*(\*|/\*|//)' || true
}

# Normalize each line: trim ends and collapse internal whitespace runs to one
# space so anchors are stable across tab/space alignment changes (newlines
# are preserved: sed processes line by line).
norm_ws() {
	sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' -e 's/[[:space:]][[:space:]]*/ /g'
}

# Added code lines with the leading '+' removed and whitespace normalized,
# for exact full-line anchoring of patch hunks.
patch_added_code_norm() {
	patch_added_code "$1" | sed -e 's/^+//' | norm_ws
}

norm_file() {
	norm_ws < "$1"
}

require_norm_count() {
	file="$1"
	line="$2"
	want="$3"
	label="$4"
	got="$(patch_added_code_norm "$file" | grep -Fxc -- "$line" || true)"
	[ "$got" -eq "$want" ] || \
		fail "$label (got=$got want=$want in added code of $file: $line)"
}

require_hex_multiset() {
	file="$1"
	want="$2"
	label="$3"
	got="$(patch_added_code "$file" | grep -oE '0x[0-9A-Fa-f]{8}' | \
		sort | uniq -c | awk '{ print $2 "=" $1 }' | \
		tr '\n' ' ' | sed -e 's/[[:space:]]*$//')"
	[ "$got" = "$want" ] || fail "$label (got: $got; want: $want)"
}

check_repo() {
	root="$1"

	hdr="$root/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_event.h"
	bpf="$root/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_cls.bpf.c"
	p996="$root/target/linux/airoha/patches-7.4/996-11-net-netfilter-xfrm-admission-mask-offload-gate-bits.patch"
	fw004="$root/package/network/config/firewall4/patches/004-firewall4-add-dae-flow-offload-mark-exemption.patch"
	fw005="$root/package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch"
	xr_plugin="$root/package/utils/xr-box/src/crates/xr-box/src/plugin.rs"
	xr_dae="$root/package/utils/xr-box/src/crates/xr-box/src/dae_guard.rs"
	aiqos_init="$root/target/linux/airoha/an7581/base-files/etc/init.d/xr-ai-qos"
	etc_cfg="$root/target/linux/airoha/an7581/base-files/etc/config"

	require_file "$hdr"
	require_file "$bpf"
	require_file "$p996"
	require_file "$fw004"
	require_file "$fw005"
	require_file "$xr_plugin"
	require_file "$xr_dae"
	require_file "$aiqos_init"
	[ -d "$etc_cfg" ] || fail "missing required directory: $etc_cfg"

	# 1. xr1710g_flow_event.h: full contract v2 macros + _Static_assert
	require_grep "$hdr" '^#define[[:space:]]+XR_AI_QOS_READY_MARK[[:space:]]+0x20000000U([[:space:]]|$)' "XR_AI_QOS_READY_MARK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_AI_QOS_READY[[:space:]]+0x20000000U([[:space:]]|$)' "XR_SKB_MARK_AI_QOS_READY drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_DAE_OFFLOAD[[:space:]]+0x40000000U([[:space:]]|$)' "XR_SKB_MARK_DAE_OFFLOAD drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_ELEPHANT_LEGACY[[:space:]]+0x80000000U([[:space:]]|$)' "XR_SKB_MARK_ELEPHANT_LEGACY drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_GATE_STRIP_MASK[[:space:]]+0x60000000U([[:space:]]|$)' "XR_SKB_MARK_GATE_STRIP_MASK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_DAE_CONFLICT_MASK[[:space:]]+0xA0000000U([[:space:]]|$)' "XR_SKB_MARK_DAE_CONFLICT_MASK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_ACTIVE_MASK[[:space:]]+0xE0000000U([[:space:]]|$)' "XR_SKB_MARK_ACTIVE_MASK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_V2_EXT_SOE[[:space:]]+0x10000000U([[:space:]]|$)' "XR_SKB_MARK_V2_EXT_SOE drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_V2_EXT_SANDBOX[[:space:]]+0x08000000U([[:space:]]|$)' "XR_SKB_MARK_V2_EXT_SANDBOX drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_V2_EXT_MASK[[:space:]]+0x1F000000U([[:space:]]|$)' "XR_SKB_MARK_V2_EXT_MASK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_POLICY_ROUTE_MASK[[:space:]]+0x00FF0000U([[:space:]]|$)' "XR_SKB_MARK_POLICY_ROUTE_MASK drift"
	require_grep "$hdr" '^#define[[:space:]]+XR_SKB_MARK_LOCAL_FREE_MASK[[:space:]]+0x0000FFFFU([[:space:]]|$)' "XR_SKB_MARK_LOCAL_FREE_MASK drift"
	require_grep "$hdr" '^_Static_assert\(sizeof\(struct xr_flow_event\)[[:space:]]*==[[:space:]]*192,' "xr_flow_event ABI assertion missing"
	require_grep "$hdr" '^[[:space:]]*0xFFFFFFFFU,' "32-bit partition assertion missing"
	count_sa="$(grep -Ec '^_Static_assert\(' "$hdr" || true)"
	[ "$count_sa" -ge 23 ] || fail "xr1710g_flow_event.h _Static_assert count regression (got=$count_sa want>=23)"
	require_hdr_assert "$hdr" "assert: AI alias" \
		'_Static_assert(XR_AI_QOS_READY_MARK == XR_SKB_MARK_AI_QOS_READY,'
	require_hdr_assert "$hdr" "assert: AI & DAE disjoint" \
		'_Static_assert((XR_SKB_MARK_AI_QOS_READY & XR_SKB_MARK_DAE_OFFLOAD) == 0U,'
	require_hdr_assert "$hdr" "assert: AI & ELEPHANT disjoint" \
		'_Static_assert((XR_SKB_MARK_AI_QOS_READY & XR_SKB_MARK_ELEPHANT_LEGACY) == 0U,'
	require_hdr_assert "$hdr" "assert: DAE & ELEPHANT disjoint" \
		'_Static_assert((XR_SKB_MARK_DAE_OFFLOAD & XR_SKB_MARK_ELEPHANT_LEGACY) == 0U,'
	require_hdr_assert "$hdr" "assert: ACTIVE & V2_EXT disjoint" \
		'_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_V2_EXT_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: ACTIVE & POLICY_ROUTE disjoint" \
		'_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_POLICY_ROUTE_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: ACTIVE & LOCAL_FREE disjoint" \
		'_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: V2_EXT & POLICY_ROUTE disjoint" \
		'_Static_assert((XR_SKB_MARK_V2_EXT_MASK & XR_SKB_MARK_POLICY_ROUTE_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: V2_EXT & LOCAL_FREE disjoint" \
		'_Static_assert((XR_SKB_MARK_V2_EXT_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: POLICY_ROUTE & LOCAL_FREE disjoint" \
		'_Static_assert((XR_SKB_MARK_POLICY_ROUTE_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,'
	require_hdr_assert "$hdr" "assert: 32-bit partition" \
		'_Static_assert((XR_SKB_MARK_ACTIVE_MASK | XR_SKB_MARK_V2_EXT_MASK |' \
		'XR_SKB_MARK_POLICY_ROUTE_MASK | XR_SKB_MARK_LOCAL_FREE_MASK) ==' \
		'0xFFFFFFFFU,'
	require_hdr_assert "$hdr" "assert: ACTIVE union" \
		'_Static_assert(XR_SKB_MARK_ACTIVE_MASK ==' \
		'(XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_DAE_OFFLOAD |' \
		'XR_SKB_MARK_ELEPHANT_LEGACY),'
	require_hdr_assert "$hdr" "assert: GATE_STRIP union" \
		'_Static_assert(XR_SKB_MARK_GATE_STRIP_MASK ==' \
		'(XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_DAE_OFFLOAD),'
	require_hdr_assert "$hdr" "assert: DAE_CONFLICT union" \
		'_Static_assert(XR_SKB_MARK_DAE_CONFLICT_MASK ==' \
		'(XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_ELEPHANT_LEGACY),'
	require_hdr_assert "$hdr" "assert: V2_EXT reserved disjoint" \
		'_Static_assert((XR_SKB_MARK_V2_EXT_SOE & XR_SKB_MARK_V2_EXT_SANDBOX) == 0U,'
	require_hdr_assert "$hdr" "assert: V2_EXT reserved in band" \
		'_Static_assert(((XR_SKB_MARK_V2_EXT_SOE | XR_SKB_MARK_V2_EXT_SANDBOX) &' \
		'~XR_SKB_MARK_V2_EXT_MASK) == 0U,'

	# 2. xr1710g_flow_cls.bpf.c: XR_FLOW_MARK == 0x80000000U, no 0x40000000 or low-bit mark touch
	require_grep "$bpf" '^#define[[:space:]]+XR_FLOW_MARK[[:space:]]+0x80000000U([[:space:]]|$)' "XR_FLOW_MARK drift"
	bpf_mark_lines="$(code_lines "$bpf" | grep 'skb->mark' || true)"
	[ -n "$bpf_mark_lines" ] || fail "no skb->mark write found in $bpf"
	# Only the two existing write macros are allowed, and each line must be a
	# single whole statement (full-line anchor, one 'skb->mark' per line): a
	# second write appended on the same line must fail closed.
	if printf '%s\n' "$bpf_mark_lines" | \
		grep -Ev '^[[:space:]]*skb->mark[[:space:]]*\|=[[:space:]]*(XR_AI_QOS_READY_MARK|XR_FLOW_MARK)[[:space:]]*;[[:space:]]*$' >/dev/null; then
		fail "unexpected skb->mark write in $bpf (only one whole-line |= XR_AI_QOS_READY_MARK / |= XR_FLOW_MARK statement allowed)"
	fi
	if printf '%s\n' "$bpf_mark_lines" | awk '{ if (gsub(/skb->mark/, "&") != 1) { bad = 1 } } END { exit bad }'; then
		:
	else
		fail "multiple skb->mark writes on one line in $bpf"
	fi
	bpf_ai_count="$(printf '%s\n' "$bpf_mark_lines" | grep -c 'skb->mark[[:space:]]*|=[[:space:]]*XR_AI_QOS_READY_MARK' || true)"
	bpf_flow_count="$(printf '%s\n' "$bpf_mark_lines" | grep -c 'skb->mark[[:space:]]*|=[[:space:]]*XR_FLOW_MARK' || true)"
	bpf_line_count="$(printf '%s\n' "$bpf_mark_lines" | grep -c . || true)"
	[ "$bpf_ai_count" -eq 4 ] || \
		fail "expected 4 skb->mark |= XR_AI_QOS_READY_MARK writes in $bpf (got=$bpf_ai_count)"
	[ "$bpf_flow_count" -eq 1 ] || \
		fail "expected 1 skb->mark |= XR_FLOW_MARK write in $bpf (got=$bpf_flow_count)"
	[ "$bpf_line_count" -eq 5 ] || \
		fail "expected exactly 5 skb->mark write lines in $bpf (got=$bpf_line_count)"
	if code_lines "$bpf" | grep -q '0x40000000'; then
		fail "forbidden 0x40000000 reference in $bpf"
	fi
	bad_hex="$(code_lines "$bpf" | grep -E '0x[0-9A-Fa-f]{8}' | \
		grep -Ev '^#define[[:space:]]+XR_FLOW_MARK[[:space:]]+0x80000000U([[:space:]]|$)' || true)"
	[ -z "$bad_hex" ] || fail "unexpected 32-bit mark constant in $bpf: $bad_hex"

	# 3. 996-11 patch: both definitions exact 0x60000000U, and all four
	#    gate-bit stripping sites present in added code.
	count_996_exact="$(grep -Ec '^\+#define[[:space:]]+NF_FLOW_OFFLOAD_GATE_MARK_MASK[[:space:]]+0x60000000U([[:space:]]|$)' "$p996" || true)"
	count_996_total="$(grep -Ec '^\+#define[[:space:]]+NF_FLOW_OFFLOAD_GATE_MARK_MASK[[:space:]]+' "$p996" || true)"
	[ "$count_996_exact" -eq 2 ] && [ "$count_996_total" -eq 2 ] || \
		fail "996-11 NF_FLOW_OFFLOAD_GATE_MARK_MASK mismatch (exact=$count_996_exact total=$count_996_total)"
	count_996_strip="$(patch_added_code "$p996" | grep -Ec '~NF_FLOW_OFFLOAD_GATE_MARK_MASK' || true)"
	[ "$count_996_strip" -ge 4 ] || \
		fail "996-11 gate-bit strip sites missing (got=$count_996_strip want>=4)"

	# 4. firewall4 patches 004 & 005: exact per-site / per-field anchors in
	#    added code only (single-field or single-clause drift must fail closed).
	require_hex_multiset "$fw004" \
		"0x06110000=1 0x40000000=8 0xFFFFFFFF=1" \
		"fw4 004 32-bit constant multiset drift"
	require_norm_count "$fw004" \
		'let mask = this.default_option("dae_offload_mask") ?? "0x40000000";' 1 \
		"fw4 004 dae_offload_mask default drift"
	require_norm_count "$fw004" \
		'let mark = this.default_option("dae_offload_mark") ?? "0x40000000";' 1 \
		"fw4 004 dae_offload_mark default drift"
	require_norm_count "$fw004" 'mask = "0x40000000";' 1 \
		"fw4 004 regex fallback mask drift"
	require_norm_count "$fw004" 'mark = "0x40000000";' 1 \
		"fw4 004 regex fallback mark drift"
	require_norm_count "$fw004" 'nmask = 0x40000000;' 1 \
		"fw4 004 zero-mask fallback nmask drift"
	require_norm_count "$fw004" 'nmark = 0x40000000;' 1 \
		"fw4 004 zero-mask fallback nmark drift"
	require_norm_count "$fw004" 'dae_offload_mark: [ "string", "0x40000000" ],' 1 \
		"fw4 004 config default dae_offload_mark drift"
	require_norm_count "$fw004" 'dae_offload_mask: [ "string", "0x40000000" ],' 1 \
		"fw4 004 config default dae_offload_mask drift"
	require_norm_count "$fw004" \
		'meta l4proto { tcp, udp } meta mark & {{ dae_offload_match.mask }} == {{ dae_offload_match.mark }} flow offload @ft;' 2 \
		"fw4 004 meta mark gated flow offload rule drift"
	require_norm_count "$fw004" \
		'meta l4proto { tcp, udp } ct mark & {{ dae_offload_match.mask }} == {{ dae_offload_match.mark }} flow offload @ft;' 2 \
		"fw4 004 ct mark gated flow offload rule drift"
	require_norm_count "$fw004" 'meta l4proto { tcp, udp } flow offload @ft;' 2 \
		"fw4 004 unconditional flow offload fallback drift"
	require_norm_count "$fw004" 'if (!this.default_option("dae_guard"))' 1 \
		"fw4 004 dae_guard option check drift"
	require_norm_count "$fw004" 'if (!match(mask, /^0x[0-9a-fA-F]{1,8}$/))' 1 \
		"fw4 004 mask validation drift"
	require_norm_count "$fw004" 'if (!match(mark, /^0x[0-9a-fA-F]{1,8}$/))' 1 \
		"fw4 004 mark validation drift"
	require_norm_count "$fw004" 'let nmask = +mask;' 1 \
		"fw4 004 nmask parse drift"
	require_norm_count "$fw004" 'let nmark = +mark;' 1 \
		"fw4 004 nmark parse drift"
	require_norm_count "$fw004" \
		'if (nmask == 0 || (nmark & (0xFFFFFFFF ^ nmask)) != 0) {' 1 \
		"fw4 004 zero-mask/mark-outside-mask guard drift"
	require_norm_count "$fw004" \
		'return { mask: this.hex(nmask), mark: this.hex(nmark) };' 1 \
		"fw4 004 return object drift"
	require_norm_count "$fw004" 'dae_guard: [ "bool", "0" ],' 1 \
		"fw4 004 dae_guard config default drift"
	require_norm_count "$fw004" 'dae_l2_intercept: [ "bool", "0" ],' 1 \
		"fw4 004 dae_l2_intercept config default drift"

	require_hex_multiset "$fw005" \
		"0x20000000=9 0x40000000=4 0x80000000=1 0xA0000000=2" \
		"fw4 005 32-bit constant multiset drift"
	require_norm_count "$fw005" \
		'} else if ((nmask & 0xA0000000) != 0 || (nmark & 0xA0000000) != 0) {' 1 \
		"fw4 005 conflict mask clause drift"
	require_norm_count "$fw005" 'nmask = 0x40000000;' 1 \
		"fw4 005 conflict fallback nmask drift"
	require_norm_count "$fw005" 'nmark = 0x40000000;' 1 \
		"fw4 005 conflict fallback nmark drift"
	require_norm_count "$fw005" 'mask: "0x20000000",' 1 \
		"fw4 005 AI-only gate mask drift"
	require_norm_count "$fw005" 'mark: "0x20000000",' 1 \
		"fw4 005 AI-only gate mark drift"
	require_norm_count "$fw005" 'ai_mask: "0x20000000",' 2 \
		"fw4 005 ai_mask drift"
	require_norm_count "$fw005" 'ai_mark: "0x20000000"' 2 \
		"fw4 005 ai_mark drift"
	require_norm_count "$fw005" 'soe_exempt: true,' 3 \
		"fw4 005 soe_exempt return field drift"
	require_norm_count "$fw005" 'let nmask = (+dae.mask) | 0x20000000;' 1 \
		"fw4 005 combined nmask drift"
	require_norm_count "$fw005" 'let nmark = (+dae.mark) | 0x20000000;' 1 \
		"fw4 005 combined nmark drift"
	require_norm_count "$fw005" \
		'if (!fs.access("/var/run/xr1710g-flow-cls.state") ||' 1 \
		"fw4 005 flow-cls state liveness guard drift"
	require_norm_count "$fw005" \
		'!fs.access("/sys/fs/bpf/tc/globals/xr_aiqos_cfg"))' 1 \
		"fw4 005 xr_aiqos_cfg pin liveness guard drift"
	require_norm_count "$fw005" \
		'meta secpath exists meta l4proto { tcp, udp } flow offload @ft;' 1 \
		"fw4 005 SOE secpath exemption rule drift"
	require_norm_count "$fw005" \
		'{% if (offload_gate.soe_exempt): %}' 1 \
		"fw4 005 SOE exempt branch guard drift"
	require_norm_count "$fw005" \
		'meta mark & {{ bridge_offload_gate.mask }} == {{ bridge_offload_gate.mark }} meta l4proto { tcp, udp } flow offload @ft;' 1 \
		"fw4 005 bridge gated rule drift"
	require_norm_count "$fw005" \
		'meta mark & {{ bridge_offload_gate.ai_mask }} == {{ bridge_offload_gate.ai_mark }} ct mark & {{ bridge_offload_gate.dae_ct_mask }} == {{ bridge_offload_gate.dae_ct_mark }} meta l4proto { tcp, udp } flow offload @ft;' 1 \
		"fw4 005 bridge combined rule drift"
	require_norm_count "$fw005" \
		'meta l4proto { tcp, udp } ct mark & {{ bridge_offload_gate.dae_ct_mask }} == {{ bridge_offload_gate.dae_ct_mark }} flow offload @ft;' 1 \
		"fw4 005 bridge ct-mark rule drift"
	require_norm_count "$fw005" \
		'meta mark & {{ offload_gate.mask }} == {{ offload_gate.mark }} meta l4proto { tcp, udp } flow offload @ft;' 1 \
		"fw4 005 inet gated rule drift"
	require_norm_count "$fw005" \
		'meta mark & {{ offload_gate.ai_mask }} == {{ offload_gate.ai_mark }} ct mark & {{ offload_gate.dae_ct_mask }} == {{ offload_gate.dae_ct_mark }} meta l4proto { tcp, udp } flow offload @ft;' 1 \
		"fw4 005 inet combined rule drift"
	require_norm_count "$fw005" \
		'meta l4proto { tcp, udp } ct mark & {{ offload_gate.dae_ct_mask }} == {{ offload_gate.dae_ct_mark }} flow offload @ft;' 1 \
		"fw4 005 inet ct-mark rule drift"
	require_norm_count "$fw005" 'if (this.default_option("ai_qos_gate"))' 1 \
		"fw4 005 ai_qos_gate option check drift"
	require_norm_count "$fw005" \
		'if (s.enabled === "1" && s.ai_qos_gate === "1")' 1 \
		"fw4 005 xr-ai-qos auto-gate condition drift"
	require_norm_count "$fw005" \
		'let ai_gate = bridge ? false : this.ai_qos_gate_enabled();' 1 \
		"fw4 005 bridge AI-gate exclusion drift"
	require_norm_count "$fw005" 'if (!dae && !ai_gate)' 1 \
		"fw4 005 no-gate early return drift"
	require_norm_count "$fw005" 'if (dae && !ai_gate) {' 1 \
		"fw4 005 DAE-only branch drift"
	require_norm_count "$fw005" 'if (!dae && ai_gate) {' 1 \
		"fw4 005 AI-only branch drift"
	require_norm_count "$fw005" 'mask: dae.mask,' 1 \
		"fw4 005 DAE-only mask field drift"
	require_norm_count "$fw005" 'mark: dae.mark,' 1 \
		"fw4 005 DAE-only mark field drift"
	require_norm_count "$fw005" 'dae_ct_mask: dae.mask,' 2 \
		"fw4 005 dae_ct_mask field drift"
	require_norm_count "$fw005" 'dae_ct_mark: dae.mark,' 2 \
		"fw4 005 dae_ct_mark field drift"
	require_norm_count "$fw005" 'ai_mask: null,' 1 \
		"fw4 005 DAE-only ai_mask null drift"
	require_norm_count "$fw005" 'ai_mark: null' 1 \
		"fw4 005 DAE-only ai_mark null drift"
	require_norm_count "$fw005" 'dae_ct_mask: null,' 1 \
		"fw4 005 AI-only dae_ct_mask null drift"
	require_norm_count "$fw005" 'dae_ct_mark: null,' 1 \
		"fw4 005 AI-only dae_ct_mark null drift"
	require_norm_count "$fw005" 'mask: this.hex(nmask),' 1 \
		"fw4 005 combined return mask drift"
	require_norm_count "$fw005" 'mark: this.hex(nmark),' 1 \
		"fw4 005 combined return mark drift"

	# 5. xr-box plugin.rs & dae_guard.rs
	require_grep "$xr_plugin" '^const[[:space:]]+DEFAULT_DAE_MARK_HEX:[[:space:]]*&str[[:space:]]*=[[:space:]]*"0x40000000";' "plugin.rs DEFAULT_DAE_MARK_HEX drift"
	require_grep "$xr_plugin" '^const[[:space:]]+DEFAULT_DAE_MARK:[[:space:]]*u32[[:space:]]*=[[:space:]]*0x4000_0000;' "plugin.rs DEFAULT_DAE_MARK drift"
	require_grep "$xr_plugin" '^const[[:space:]]+AI_QOS_MARK:[[:space:]]*u32[[:space:]]*=[[:space:]]*0x2000_0000;' "plugin.rs AI_QOS_MARK drift"
	require_grep "$xr_plugin" '^const[[:space:]]+AI_QOS_MARK_HEX:[[:space:]]*&str[[:space:]]*=[[:space:]]*"0x20000000";' "plugin.rs AI_QOS_MARK_HEX drift"
	require_grep "$xr_dae" '^pub[[:space:]]+const[[:space:]]+DAE_OFFLOAD_MARK:[[:space:]]*&str[[:space:]]*=[[:space:]]*"0x40000000";' "dae_guard.rs DAE_OFFLOAD_MARK drift"
	require_grep "$xr_dae" '^pub[[:space:]]+const[[:space:]]+DAE_OFFLOAD_MASK:[[:space:]]*&str[[:space:]]*=[[:space:]]*"0x40000000";' "dae_guard.rs DAE_OFFLOAD_MASK drift"
	require_grep "$xr_dae" '^pub[[:space:]]+const[[:space:]]+DAE_RESERVED_MARK_BITS:[[:space:]]*u32[[:space:]]*=[[:space:]]*0x2000_0000[[:space:]]*\|[[:space:]]*0x8000_0000;' "dae_guard.rs DAE_RESERVED_MARK_BITS drift"

	# 6. etc/init.d/xr-ai-qos & etc/config/*
	aiqos_code="$(grep -Ev '^[[:space:]]*#' "$aiqos_init")"
	printf '%s\n' "$aiqos_code" | norm_ws | \
		grep -Fqx -- '[ $(( mask & 0x20000000 )) -ne 0 ] && [ $(( mark & 0x20000000 )) -ne 0 ]' || \
		fail "xr-ai-qos init missing full mask/mark 0x20000000 check"
	aiqos_hex="$(printf '%s\n' "$aiqos_code" | grep -oE '0x[0-9A-Fa-f]{8}' | \
		sort | uniq -c | awk '{ print $2 "=" $1 }' | \
		tr '\n' ' ' | sed -e 's/[[:space:]]*$//')"
	[ "$aiqos_hex" = "0x20000000=2" ] || \
		fail "xr-ai-qos init 32-bit constant drift (got: $aiqos_hex; want: 0x20000000=2)"
	if grep -Ern '^[[:space:]]*(option|list)[[:space:]]+([A-Za-z0-9_-]*[_-])?(mark|fwmark)([_-][A-Za-z0-9_-]*)?([[:space:]]|$)' "$etc_cfg" >/dev/null 2>&1; then
		fail "unexpected implicit mark/fwmark option in $etc_cfg"
	fi

	# 7. check-no-ce-drift.sh (S4-01 gate)
	if [ "$SKIP_CE_DRIFT" -eq 0 ]; then
		ce_script="$root/scripts/check-no-ce-drift.sh"
		[ -x "$ce_script" ] || fail "missing executable $ce_script"
		"$ce_script" >/dev/null || fail "check-no-ce-drift.sh failed"
	fi
}

run_self_test() {
	tmp_base="$(mktemp -d "${TMPDIR:-/var/tmp}/skb_mark_selftest.XXXXXX")"
	trap 'rm -rf -- "$tmp_base"' EXIT INT TERM HUP

	make_fixture() {
		dst="$1"
		mkdir -p \
			"$dst/package/network/utils/xr1710g-flow-classifier/src" \
			"$dst/target/linux/airoha/patches-7.4" \
			"$dst/package/network/config/firewall4/patches" \
			"$dst/package/utils/xr-box/src/crates/xr-box/src" \
			"$dst/target/linux/airoha/an7581/base-files/etc/init.d" \
			"$dst/target/linux/airoha/an7581/base-files/etc/config"
		cp "$REPO_ROOT/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_event.h" \
		   "$dst/package/network/utils/xr1710g-flow-classifier/src/"
		cp "$REPO_ROOT/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_cls.bpf.c" \
		   "$dst/package/network/utils/xr1710g-flow-classifier/src/"
		cp "$REPO_ROOT/target/linux/airoha/patches-7.4/996-11-net-netfilter-xfrm-admission-mask-offload-gate-bits.patch" \
		   "$dst/target/linux/airoha/patches-7.4/"
		cp "$REPO_ROOT/package/network/config/firewall4/patches/004-firewall4-add-dae-flow-offload-mark-exemption.patch" \
		   "$dst/package/network/config/firewall4/patches/"
		cp "$REPO_ROOT/package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch" \
		   "$dst/package/network/config/firewall4/patches/"
		cp "$REPO_ROOT/package/utils/xr-box/src/crates/xr-box/src/plugin.rs" \
		   "$dst/package/utils/xr-box/src/crates/xr-box/src/"
		cp "$REPO_ROOT/package/utils/xr-box/src/crates/xr-box/src/dae_guard.rs" \
		   "$dst/package/utils/xr-box/src/crates/xr-box/src/"
		cp "$REPO_ROOT/target/linux/airoha/an7581/base-files/etc/init.d/xr-ai-qos" \
		   "$dst/target/linux/airoha/an7581/base-files/etc/init.d/"
		cp -r "$REPO_ROOT/target/linux/airoha/an7581/base-files/etc/config/." \
		   "$dst/target/linux/airoha/an7581/base-files/etc/config/"
	}

	expect_fail() {
		name="$1"
		fixture="$2"
		if "$0" --repo-root "$fixture" --skip-ce-drift >/dev/null 2>&1; then
			fail "self-test case $name unexpectedly passed"
		fi
	}

	fw004_rel="package/network/config/firewall4/patches/004-firewall4-add-dae-flow-offload-mark-exemption.patch"
	fw005_rel="package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch"
	bpf_rel="package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_cls.bpf.c"
	p996_rel="target/linux/airoha/patches-7.4/996-11-net-netfilter-xfrm-admission-mask-offload-gate-bits.patch"

	# Baseline fixture must pass
	f_ok="$tmp_base/ok"
	make_fixture "$f_ok"
	"$0" --repo-root "$f_ok" --skip-ce-drift >/dev/null || fail "self-test baseline fixture failed"

	# Case 1: 996-11 mutated to 0xE0000000U
	f1="$tmp_base/t1_996"
	make_fixture "$f1"
	sed -i 's/0x60000000U/0xE0000000U/g' "$f1/$p996_rel"
	expect_fail "1 (996-11 drift)" "$f1"

	# Case 2: fw4/005 missing 0xA0000000 conflict mask
	f2="$tmp_base/t2_fw005"
	make_fixture "$f2"
	sed -i 's/0xA0000000/0x00000000/g' "$f2/$fw005_rel"
	expect_fail "2 (fw4/005 conflict mask removed)" "$f2"

	# Case 3: implicit option mark in etc/config/firewall
	f3="$tmp_base/t3_cfgmark"
	make_fixture "$f3"
	printf "config rule\n\toption mark '0x20000000'\n" > "$f3/target/linux/airoha/an7581/base-files/etc/config/firewall"
	expect_fail "3 (etc/config/firewall mark injection)" "$f3"

	# Case 4: missing source file xr1710g_flow_event.h
	f4="$tmp_base/t4_missing"
	make_fixture "$f4"
	rm -f "$f4/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_event.h"
	expect_fail "4 (missing xr1710g_flow_event.h)" "$f4"

	# Case A: fw4/005 nft SOE rule deleted, commit prose retained
	fA="$tmp_base/tA_fw005_soe"
	make_fixture "$fA"
	grep -v '^+.*meta secpath exists' "$fA/$fw005_rel" > "$fA/p.tmp"
	mv "$fA/p.tmp" "$fA/$fw005_rel"
	expect_fail "A (fw4/005 SOE rule removed, prose kept)" "$fA"

	# Case B: fw4/005 added code 0x20000000 zeroed, comment line retains token
	fB="$tmp_base/tB_fw005_ai"
	make_fixture "$fB"
	sed -i '/^+/ s/0x20000000/0x00000000/g' "$fB/$fw005_rel"
	printf '+// 0x20000000 ready mark\n' >> "$fB/$fw005_rel"
	expect_fail "B (fw4/005 AI mark zeroed, comment kept)" "$fB"

	# Case H: fw4/004 added code 0x40000000 shifted, commit prose retained
	fH="$tmp_base/tH_fw004_dae"
	make_fixture "$fH"
	sed -i '/^+/ s/0x40000000/0x40000001/g' "$fH/$fw004_rel"
	expect_fail "H (fw4/004 DAE default shifted, prose kept)" "$fH"

	# Case E: BPF hot path writes DAE bit via new macro
	fE="$tmp_base/tE_bpf_write"
	make_fixture "$fE"
	awk '{ print } /skb->mark \|= XR_AI_QOS_READY_MARK;/ { print "\t\tskb->mark |= XR_SKB_MARK_DAE_OFFLOAD;" }' \
		"$fE/$bpf_rel" > "$fE/b.tmp"
	mv "$fE/b.tmp" "$fE/$bpf_rel"
	expect_fail "E (BPF hot path writes XR_SKB_MARK_DAE_OFFLOAD)" "$fE"

	# Case G: 996-11 one gate-bit strip site deleted, defines retained
	fG="$tmp_base/tG_996_strip"
	make_fixture "$fG"
	grep -v '^+.*~NF_FLOW_OFFLOAD_GATE_MARK_MASK' "$fG/$p996_rel" > "$fG/p.tmp"
	mv "$fG/p.tmp" "$fG/$p996_rel"
	expect_fail "G (996-11 strip site removed, defines kept)" "$fG"

	# Case F1: fw4/005 AI-only gate mark single-field zeroed
	fF1="$tmp_base/tF1_fw005_mark"
	make_fixture "$fF1"
	sed -i '/^+/ s/^\(+[[:space:]]*mark: \)"0x20000000",$/\1"0x00000000",/' "$fF1/$fw005_rel"
	expect_fail "F1 (fw4/005 AI gate mark single field zeroed)" "$fF1"

	# Case F2: fw4/005 combined nmark clause changed, nmask retained
	fF2="$tmp_base/tF2_fw005_nmark"
	make_fixture "$fF2"
	sed -i '/^+/ s/let nmark = (+dae.mark) | 0x20000000;/let nmark = (+dae.mark) | 0x40000000;/' "$fF2/$fw005_rel"
	expect_fail "F2 (fw4/005 combined nmark clause drift)" "$fF2"

	# Case F3: fw4/005 ai_mark fields zeroed
	fF3="$tmp_base/tF3_fw005_aimark"
	make_fixture "$fF3"
	sed -i '/^+/ s/ai_mark: "0x20000000"/ai_mark: "0x00000000"/g' "$fF3/$fw005_rel"
	expect_fail "F3 (fw4/005 ai_mark fields zeroed)" "$fF3"

	# Case F4: fw4/004 single default mask line drifted
	fF4="$tmp_base/tF4_fw004_mask"
	make_fixture "$fF4"
	sed -i '/dae_offload_mask") ??/ s/0x40000000/0x40000001/' "$fF4/$fw004_rel"
	expect_fail "F4 (fw4/004 default mask single line drift)" "$fF4"

	# Case F5: fw4/005 conflict nmask clause changed, nmark clause retained
	fF5="$tmp_base/tF5_fw005_conflict"
	make_fixture "$fF5"
	sed -i '/^+/ s/(nmask & 0xA0000000)/(nmask \& 0xA0000001)/' "$fF5/$fw005_rel"
	expect_fail "F5 (fw4/005 conflict nmask clause drift)" "$fF5"

	# Case F5b: fw4/005 conflict nmask clause weakened to 0x80000000
	fF5b="$tmp_base/tF5b_fw005_conflict"
	make_fixture "$fF5b"
	sed -i '/^+/ s/(nmask & 0xA0000000)/(nmask \& 0x80000000)/' "$fF5b/$fw005_rel"
	expect_fail "F5b (fw4/005 conflict nmask weakened)" "$fF5b"

	# Case F6: fw4/005 all soe_exempt: true return fields deleted
	fF6="$tmp_base/tF6_fw005_soe"
	make_fixture "$fF6"
	grep -v '^+[[:space:]]*soe_exempt: true,' "$fF6/$fw005_rel" > "$fF6/p.tmp"
	mv "$fF6/p.tmp" "$fF6/$fw005_rel"
	expect_fail "F6 (fw4/005 soe_exempt fields removed)" "$fF6"

	# Case F7: xr-ai-qos mark clause changed to 0x40000000, mask clause retained
	fF7="$tmp_base/tF7_aiqos_mark"
	make_fixture "$fF7"
	sed -i 's/mark & 0x20000000/mark \& 0x40000000/' "$fF7/target/linux/airoha/an7581/base-files/etc/init.d/xr-ai-qos"
	expect_fail "F7 (xr-ai-qos mark clause drift)" "$fF7"

	# Case F8: plugin.rs DEFAULT_DAE_MARK_HEX drifted, u32 constant retained
	fF8="$tmp_base/tF8_plugin_hex"
	make_fixture "$fF8"
	sed -i 's/^const DEFAULT_DAE_MARK_HEX: &str = "0x40000000";/const DEFAULT_DAE_MARK_HEX: \&str = "0x40000001";/' \
		"$fF8/package/utils/xr-box/src/crates/xr-box/src/plugin.rs"
	expect_fail "F8 (plugin.rs DEFAULT_DAE_MARK_HEX drift)" "$fF8"

	# Case F9: fw4/005 dual-liveness guard weakened from || to &&
	fF9="$tmp_base/tF9_fw005_liveness"
	make_fixture "$fF9"
	sed -i '/^+/ s|xr1710g-flow-cls.state") \|\||xr1710g-flow-cls.state") \&\&|' "$fF9/$fw005_rel"
	expect_fail "F9 (fw4/005 dual-liveness || weakened to &&)" "$fF9"

	# Case F10: BPF same-line second skb->mark write appended to hot path
	fF10="$tmp_base/tF10_bpf_sameline"
	make_fixture "$fF10"
	sed -i 's/^\(\t*skb->mark |= XR_AI_QOS_READY_MARK;\)$/\1 skb->mark |= XR_SKB_MARK_DAE_OFFLOAD;/' "$fF10/$bpf_rel"
	expect_fail "F10 (BPF same-line second skb->mark write)" "$fF10"

	# Case F11: header static-assert body tautologized
	fF11="$tmp_base/tF11_hdr_assert"
	make_fixture "$fF11"
	sed -i 's/^_Static_assert((XR_SKB_MARK_AI_QOS_READY & XR_SKB_MARK_DAE_OFFLOAD) == 0U,$/_Static_assert((XR_SKB_MARK_AI_QOS_READY \& XR_SKB_MARK_DAE_OFFLOAD) == 0U || 1U,/' \
		"$fF11/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_event.h"
	expect_fail "F11 (header static-assert body tautology)" "$fF11"

	# Case F12: BPF write line removed (count regression)
	fF12="$tmp_base/tF12_bpf_missing"
	make_fixture "$fF12"
	grep -v 'skb->mark |= XR_FLOW_MARK;' "$fF12/$bpf_rel" > "$fF12/b.tmp"
	mv "$fF12/b.tmp" "$fF12/$bpf_rel"
	expect_fail "F12 (BPF skb->mark |= XR_FLOW_MARK write removed)" "$fF12"

	rm -rf -- "$tmp_base"
	trap - EXIT INT TERM HUP
	echo "PASS: check-skb-mark-contract.sh --self-test (1 baseline + 22 negative tamper cases)"
}

if [ "$SELF_TEST" -eq 1 ]; then
	run_self_test
	exit 0
fi

check_repo "$REPO_ROOT"
echo "PASS: skb->mark 32-bit contract v2 verified across all sources"
