// SPDX-License-Identifier: GPL-2.0-only
/*
 * XR-23 / Wave 9 M4 FlowSense + Pre-PPE-Bind TC-BPF fixed-point micro-tree
 * for the AN7581 (XR1710G).
 *
 * Attached on br-lan (clsact ingress + egress, single attachment point seeing
 * pre-NAT LAN IPs across 2.4G/5G/6G Wi-Fi and wired lan2/3/4 with zero
 * multi-port double counting):
 *  - Zero kernel BTF / CO-RE kfuncs, zero CONFIG_NF_CONNTRACK_ACCT;
 *  - Per-flow bpf_spin_lock eliminates 4x Cortex-A53 SMP stat tearing;
 *  - Collects window features over packets 1..gate_pkts-1, runs an 8-tree
 *    depth<=3 fixed-point micro-tree (hot-updatable via xr_model_nodes,
 *    with safe built-in WRR4 default rules and QUIC anti-false-positive
 *    guardrails) at packet gate_pkts; deterministic DNS/NTP/EF/CS6 flows
 *    record their class early while still respecting gate_pkts before
 *    releasing XR_AI_QOS_READY_MARK so EARLY_16 sampling is never truncated;
 *  - Rewrites IPv4 TOS / IPv6 TC upper 6-bit DSCP in place while strictly
 *    preserving the lower 2-bit ECN field;
 *  - Applies per-host isolation from xr_host_chan_map (DSCP cap / demote /
 *    unified 992-59 skb->priority = (htb_major << 16) | wan_chan) and
 *    records per-LAN-host counters in xr_host_stats_map;
 *  - Sets orthogonal skb->mark bit XR_AI_QOS_READY_MARK (0x20000000) once
 *    classified, or unconditionally when gate is disabled or userspace
 *    watchdog heartbeat expires (100% Fail-Open).
 */

#include <linux/bpf.h>
#include <linux/pkt_cls.h>
#include <linux/if_ether.h>
#include <linux/ip.h>
#include <linux/ipv6.h>
#include <linux/in.h>
#include <linux/in6.h>
#include <linux/tcp.h>
#include <linux/udp.h>

#include <bpf/bpf_helpers.h>
#include <bpf/bpf_endian.h>

#include "xr1710g_flow_event.h"
#include "xr1710g_microtree.h"

#ifndef XR_FLOW_ELEPHANT_BYTES
#define XR_FLOW_ELEPHANT_BYTES (1024 * 1024)
#endif

#ifndef XR_FLOW_MARK
#define XR_FLOW_MARK 0x80000000U
#endif

_Static_assert(XR_FLOW_MARK == XR_SKB_MARK_ELEPHANT_LEGACY,
	       "XR_FLOW_MARK must match XR_SKB_MARK_ELEPHANT_LEGACY");
_Static_assert(XR_AI_QOS_READY_MARK == XR_SKB_MARK_AI_QOS_READY,
	       "XR_AI_QOS_READY_MARK must match XR_SKB_MARK_AI_QOS_READY");

#ifndef XR_FLOW_EARLY_PACKETS
#define XR_FLOW_EARLY_PACKETS 8
#endif

#ifndef XR_FLOW_SAMPLE_PACKETS
#define XR_FLOW_SAMPLE_PACKETS 16
#endif

#ifdef XR_FLOW_SET_PRIORITY
#ifndef XR_FLOW_DSCP
#define XR_FLOW_DSCP 8
#endif
#endif

#define XR_IP_MF	0x2000
#define XR_IP_OFFSET	0x1fff

#define XR_PPP_IP	0x0021
#define XR_PPP_IPV6	0x0057

#define XR_EMIT_EARLY8		(1U << 0)
#define XR_EMIT_EARLY16		(1U << 1)
#define XR_EMIT_ELEPHANT	(1U << 2)

struct xr_vlan_hdr {
	__be16 h_vlan_TCI;
	__be16 h_vlan_encapsulated_proto;
} __attribute__((packed));

struct xr_pppoe_hdr {
	__u8 ver_type;
	__u8 code;
	__be16 sid;
	__be16 payload_len;
} __attribute__((packed));

struct xr_ipv6_opt_hdr {
	__u8 nexthdr;
	__u8 hdrlen;
} __attribute__((packed));

struct xr_flow_key {
	__u8 family;
	__u8 proto;
	__u16 pad;
	__be32 saddr[4];
	__be32 daddr[4];
	__be16 sport;
	__be16 dport;
	__u16 vlan_tci;
	__u16 inner_vlan_tci;
	__u16 pppoe_sid;
	__u16 l2_pad;
};

_Static_assert(sizeof(struct xr_flow_key) == XR_FLOW_KEY_SIZE,
	       "xr_flow_key must be 48 bytes");

struct xr_l2_info {
	__u16 vlan_tci[2];
	__u16 pppoe_sid;
	__u8 vlan_count;
	__u8 dscp;
	__u16 flags;
	__u16 l3_off;
	__u8 l3_b0;
	__u8 l3_b1;
};

struct xr_flow_stat {
	struct bpf_spin_lock lock;
	__u32 pad_lock;
	__u64 bytes;
	__u64 packets;
	__u64 first_seen_ns;
	__u64 last_seen_ns;
	__u64 len_sum;
	__u64 len_sq_sum;
	__u64 iat_sum_ns;
	__u64 iat_min_ns;
	__u64 iat_max_ns;
	__u32 first_pkt_len;
	__u32 len_min;
	__u32 len_max;
	__u32 fwd_packets;
	__u32 rev_packets;
	__u64 fwd_bytes;
	__u64 rev_bytes;
	__u16 vlan_tci[2];
	__u16 pppoe_sid;
	__u16 len_hist[XR_FLOW_LEN_HIST_BINS];
	__u32 sample_packets;
	__u8 family;
	__u8 proto;
	__u8 init_dir;
	__u8 vlan_count;
	__u8 dscp;
	__u8 classified;
	__u8 cls_id;
	__u8 cls_dscp;
	__u8 sampled8;
	__u8 sampled16;
	__u8 promoted;
	__u8 pad_byte;
	__u16 flags;
	__u16 pad16;
};

_Static_assert(offsetof(struct xr_flow_stat, last_seen_ns) ==
	       XR_FLOW_STAT_LAST_SEEN_OFF,
	       "xr_flow_stat.last_seen_ns offset mismatch for userspace GC");
_Static_assert(sizeof(struct xr_flow_feat_in) == sizeof(struct xr_flow_stat) - 8U,
	       "xr_flow_feat_in must mirror xr_flow_stat after the spinlock");

/* Compact lock-free snapshot copied out of xr_flow_stat before unlocking.
 * Fields mirror xr_flow_stat after the 8-byte spinlock header. */
struct xr_stat_snap {
	struct xr_flow_feat_in fin;
};

/* Compact parameter bundle keeping every BPF subprog <= 5 register args */
struct xr_pkt_ctx {
	struct xr_flow_key key;
	struct xr_host_key hkey;
	struct xr_l2_info l2;
	__u64 now;
	__u64 total_packets;
	__u8 dir;
	__u8 classified;
	__u8 just_classified;
	__u8 is_new_flow;
	__u8 host_valid;
	__u8 pad[3];
	struct xr_cls_result cls;
};

/*
 * Core flow state map (pinned under /sys/fs/bpf/tc/globals/).
 * Uses BPF_MAP_TYPE_HASH (not LRU_HASH) because Linux map_check_btf()
 * restricts BPF_SPIN_LOCK values to HASH/RHASH/ARRAY/STORAGE maps.
 */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 16384);
	__type(key, struct xr_flow_key);
	__type(value, struct xr_flow_stat);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_flow_stats SEC(".maps");

/* Pinned map 6: 256 KiB RingBuf (192 B xr_flow_event, 100% forward-compatible) */
struct {
	__uint(type, BPF_MAP_TYPE_RINGBUF);
	__uint(max_entries, 256 * 1024);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_flow_events SEC(".maps");

/* Pinned map 1: AI QoS runtime config & watchdog heartbeat (48 B) */
struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, struct xr_aiqos_cfg);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_aiqos_cfg SEC(".maps");

/* Pinned map 2: 8 trees x 8 nodes fixed-point model (64 x 16 B) */
struct {
	__uint(type, BPF_MAP_TYPE_ARRAY);
	__uint(max_entries, XR_AIQOS_MAX_MODEL_NODES);
	__type(key, __u32);
	__type(value, struct xr_tree_node);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_model_nodes SEC(".maps");

/* Pinned map 3: Per-LAN-host QDMA channel & DSCP policy (256 entries) */
struct {
	__uint(type, BPF_MAP_TYPE_HASH);
	__uint(max_entries, 256);
	__type(key, struct xr_host_key);
	__type(value, struct xr_host_action);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_host_chan_map SEC(".maps");

/* Pinned map 4: Per-LAN-host traffic & class telemetry (256 entries) */
struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 256);
	__type(key, struct xr_host_key);
	__type(value, struct xr_host_stats);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_host_stats_map SEC(".maps");

/* Pinned map 5: Lock-free per-CPU metrics (64 B) */
struct {
	__uint(type, BPF_MAP_TYPE_PERCPU_ARRAY);
	__uint(max_entries, 1);
	__type(key, __u32);
	__type(value, struct xr_flow_metrics);
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_flow_metrics SEC(".maps");

static __always_inline __u32 xr_len_bin(__u32 len)
{
	if (len <= 128)
		return 0;
	if (len <= 512)
		return 1;
	if (len <= 1024)
		return 2;
	return 3;
}

static __always_inline void xr_hist_inc(__u16 *hist, __u32 len)
{
	hist[xr_len_bin(len) & 3U]++;
}

static __always_inline int xr_key_cmp_rev(const struct xr_flow_key *k)
{
	int i;

#pragma clang loop unroll(disable)
	for (i = 0; i < 4; i++) {
		if (k->saddr[i] != k->daddr[i])
			return k->saddr[i] < k->daddr[i] ? -1 : 1;
	}
	if (k->sport != k->dport)
		return k->sport < k->dport ? -1 : 1;
	return 0;
}

/*
 * Non-skb helper subprograms are global (BTF_FUNC_GLOBAL) so Linux 7.4's
 * verifier checks each subprogram once in do_check_subprogs() instead of
 * re-verifying it under every caller state.  With CONFIG_DEBUG_INFO_BTF=n,
 * btf_prepare_func_args() maps generic struct pointers to
 * ARG_PTR_TO_MEM | PTR_MAYBE_NULL using only the ELF .BTF section, so every
 * pointer argument must be null-checked before dereference.
 */
__attribute__((__noinline__, minsize))
void xr_emit_event(const struct xr_flow_key *key,
		   const struct xr_stat_snap *snap,
		   struct xr_flow_metrics *m,
		   __u16 event_type)
{
	struct xr_flow_event *evt;

	if (!key || !snap)
		return;

	evt = bpf_ringbuf_reserve(&xr_flow_events, sizeof(*evt), 0);
	if (!evt) {
		if (m)
			m->rb_drops++;
		return;
	}

	evt->magic = XR_FLOW_EVENT_MAGIC;
	evt->version = XR_FLOW_EVENT_VERSION;
	evt->event_type = event_type;
	evt->ts_ns = snap->fin.last_seen_ns;
	evt->first_seen_ns = snap->fin.first_seen_ns;
	evt->last_seen_ns = snap->fin.last_seen_ns;
	evt->packets = snap->fin.packets;
	evt->bytes = snap->fin.bytes;
	evt->len_sum = snap->fin.len_sum;
	evt->len_sq_sum = snap->fin.len_sq_sum;
	evt->iat_sum_ns = snap->fin.iat_sum_ns;
	evt->iat_min_ns = snap->fin.iat_min_ns == ~0ULL ? 0 : snap->fin.iat_min_ns;
	evt->iat_max_ns = snap->fin.iat_max_ns;
	evt->len_min = snap->fin.len_min;
	evt->len_max = snap->fin.len_max;
	evt->fwd_packets = snap->fin.fwd_packets;
	evt->rev_packets = snap->fin.rev_packets;
	evt->fwd_bytes = snap->fin.fwd_bytes;
	evt->rev_bytes = snap->fin.rev_bytes;
	__builtin_memcpy(evt->saddr, key->saddr, sizeof(evt->saddr));
	__builtin_memcpy(evt->daddr, key->daddr, sizeof(evt->daddr));
	evt->sport = key->sport;
	evt->dport = key->dport;
	evt->family = key->family;
	evt->proto = key->proto;
	evt->init_dir = snap->fin.init_dir;
	evt->vlan_count = snap->fin.vlan_count;
	evt->vlan_tci[0] = snap->fin.vlan_tci[0];
	evt->vlan_tci[1] = snap->fin.vlan_tci[1];
	evt->pppoe_sid = snap->fin.pppoe_sid;
	__builtin_memcpy(evt->len_hist, snap->fin.len_hist, sizeof(evt->len_hist));
	evt->dscp = snap->fin.dscp;
	evt->pad8 = 0;
	evt->flags = snap->fin.flags;
	evt->pad16 = 0;
	evt->sample_packets = snap->fin.sample_packets;
	evt->pad32 = 0;
	evt->tail[0] = 0;
	evt->tail[1] = 0;
	evt->tail[2] = 0;
	evt->tail[3] = 0;

	bpf_ringbuf_submit(evt, 0);
	if (m)
		m->rb_emitted++;
}

/*
 * Evaluate 8 depth<=3 trees from xr_model_nodes map via bpf_loop() so the
 * Linux 7.4 verifier checks one tree callback instead of exploding across an
 * 8 x 4 nested loop stack (prevents -E2BIG / 1,000,000 insn overrun).
 * Zero float, zero kernel BTF requirement (BPF_FUNC_loop=181 is compiled in
 * with CONFIG_BPF_SYSCALL=y), and inlined by verifier bpf_optimize_bpf_loop().
 * Returns 1 if model is loaded and produced a vote; 0 if xr_model_nodes is
 * all-zero (caller falls back to default rules).
 */
struct xr_tree_eval_ctx {
	__s32 feat[XR_AIQOS_NUM_FEATURES];
	__u32 votes[XR_AIQOS_NUM_CLASSES];
};

static long xr_eval_one_tree_cb(__u32 t, void *ctx)
{
	struct xr_tree_eval_ctx *ectx = ctx;
	__u32 base = (t & (XR_AIQOS_NUM_TREES - 1U)) * XR_AIQOS_NODES_PER_TREE;
	__u32 cur = 0;
	__u32 d;

#pragma clang loop unroll(disable)
	for (d = 0; d < 4; d++) {
		__u32 idx = base + (cur & 7U);
		struct xr_tree_node *n =
			bpf_map_lookup_elem(&xr_model_nodes, &idx);
		__u8 fidx;

		if (!n)
			return 0;
		if (!n->is_leaf && !n->left_idx && !n->right_idx)
			return 0;

		if (n->is_leaf || d == 3) {
			__u8 c = n->leaf_class;
			__u32 w = n->confidence_pm ? n->confidence_pm : 1U;

			if (c >= XR_AIQOS_NUM_CLASSES)
				c = XR_AIQOS_CLS_DEFAULT;
			/* c is clamped to 0..5; clang-22 lowers this switch to a
			 * bounded indexed write into ectx->votes[c]. */
			switch (c) {
			case 0: ectx->votes[0] += w; break;
			case 1: ectx->votes[1] += w; break;
			case 2: ectx->votes[2] += w; break;
			case 3: ectx->votes[3] += w; break;
			case 4: ectx->votes[4] += w; break;
			default: ectx->votes[5] += w; break;
			}
			return 0;
		}

		fidx = n->feat_idx;
		if (fidx >= XR_AIQOS_NUM_FEATURES)
			fidx = 0;
		if (ectx->feat[fidx & (XR_AIQOS_NUM_FEATURES - 1U)] <= n->threshold)
			cur = n->left_idx;
		else
			cur = n->right_idx;
	}
	return 0;
}

static __always_inline int xr_eval_model_map(struct xr_tree_eval_ctx *ectx,
					     struct xr_cls_result *res)
{
	__u32 t, best_cls = XR_AIQOS_CLS_DEFAULT, best_score = 0;

	/* Constant nr_loops=8 (<= BPF_MAX_LOOPS) with flags=0 cannot fail;
	 * if zero votes are produced (empty map), !best_score falls back safely. */
	bpf_loop(XR_AIQOS_NUM_TREES, xr_eval_one_tree_cb, ectx, 0);

	/* Tie-breaking aligned with Agent 5 micro_ml.rs: lowest class index wins */
#pragma clang loop unroll(disable)
	for (t = 0; t < XR_AIQOS_NUM_CLASSES; t++) {
		if (ectx->votes[t] > best_score) {
			best_score = ectx->votes[t];
			best_cls = t;
		}
	}

	if (!best_score)
		return 0;

	res->class_id = (__u8)best_cls;
	return 1;
}

__attribute__((__noinline__, minsize))
void xr_classify_snapshot(const struct xr_flow_key *key,
			  const struct xr_stat_snap *snap,
			  struct xr_cls_result *res)
{
	struct xr_tree_eval_ctx ectx = {};

	if (!key || !snap || !res)
		return;

	xr_extract_features(&snap->fin, ectx.feat);

	if (!xr_eval_model_map(&ectx, res)) {
		xr_default_rule_classify_raw(ectx.feat, bpf_ntohs(key->sport),
					     bpf_ntohs(key->dport), res);
	}
	xr_apply_guardrails(ectx.feat, snap->fin.bytes, res);
}

static __always_inline int xr_rewrite_dscp(struct __sk_buff *skb,
					   __u8 family,
					   const struct xr_l2_info *l2,
					   __u8 new_dscp)
{
	__u32 l3_off = l2->l3_off;

	if (l3_off < ETH_HLEN || l3_off > 48)
		return 0;

	if (family == 4) {
		__u8 old_tos = l2->l3_b1;
		__u8 new_tos = xr_ipv4_tos_with_dscp(old_tos, new_dscp);
		__be16 old_w, new_w;

		if (new_tos == old_tos)
			return 0;

		old_w = bpf_htons(((__u16)l2->l3_b0 << 8) | old_tos);
		new_w = bpf_htons(((__u16)l2->l3_b0 << 8) | new_tos);
		if (bpf_l3_csum_replace(skb, l3_off + offsetof(struct iphdr, check),
					old_w, new_w, 2) < 0)
			return 0;
		if (bpf_skb_store_bytes(skb, l3_off + offsetof(struct iphdr, tos),
					&new_tos, 1, 0) < 0)
			return 0;
		return 1;
	}

	if (family == 6) {
		__u8 hdr2[2];

		xr_ipv6_tc_with_dscp(l2->l3_b0, l2->l3_b1, new_dscp,
				     &hdr2[0], &hdr2[1]);
		if (hdr2[0] == l2->l3_b0 && hdr2[1] == l2->l3_b1)
			return 0;
		if (bpf_skb_store_bytes(skb, l3_off, hdr2, 2, 0) < 0)
			return 0;
		return 1;
	}

	return 0;
}

__attribute__((__noinline__, minsize))
int xr_build_lan_host_key(const struct xr_aiqos_cfg *cfg,
			  const struct xr_flow_key *orig_key,
			  struct xr_host_key *hkey)
{
	if (!orig_key || !hkey)
		return 0;

	/*
	 * Contract C / 992-60: xr_host_key.family uses AF_INET=2 / AF_INET6=10.
	 * Never fall back to bare `ingress_ifindex != ifindex`; use explicit
	 * LAN subnet / RFC1918 / ULA matching + well-known server port hints,
	 * returning 0 when neither side can be safely attributed as LAN.
	 */
	if (!xr_select_lan_host_ip(cfg, orig_key->family,
				   orig_key->saddr, orig_key->daddr,
				   bpf_ntohs(orig_key->sport),
				   bpf_ntohs(orig_key->dport),
				   hkey->ip))
		return 0;

	hkey->family = orig_key->family == 4U ? XR_AF_INET : XR_AF_INET6;
	hkey->pad[0] = 0;
	hkey->pad[1] = 0;
	hkey->pad[2] = 0;
	return 1;
}

__attribute__((__noinline__, minsize))
void xr_update_host_stats(const struct xr_pkt_ctx *pctx,
			  __u64 pkt_len)
{
	struct xr_host_stats *hs;
	__u8 cls_id;

	if (!pctx)
		return;

	cls_id = pctx->cls.class_id;

	hs = bpf_map_lookup_elem(&xr_host_stats_map, &pctx->hkey);
	if (!hs) {
		struct xr_host_stats fresh = {};

		fresh.total_bytes = pkt_len;
		fresh.total_pkts = 1;
		fresh.active_flows = 1;
		if (pctx->just_classified && cls_id < XR_AIQOS_NUM_CLASSES)
			fresh.class_flows[cls_id] = 1;
		fresh.last_seen_ns = pctx->now;
		bpf_map_update_elem(&xr_host_stats_map, &pctx->hkey, &fresh,
				    BPF_NOEXIST);
		return;
	}

	__sync_fetch_and_add(&hs->total_bytes, pkt_len);
	__sync_fetch_and_add(&hs->total_pkts, 1);
	if (pctx->is_new_flow)
		__sync_fetch_and_add(&hs->active_flows, 1);
	if (pctx->just_classified && cls_id < XR_AIQOS_NUM_CLASSES)
		__sync_fetch_and_add(&hs->class_flows[cls_id], 1);
	hs->last_seen_ns = pctx->now;
}

__attribute__((__noinline__, minsize))
int xr_insert_new_flow(const struct xr_pkt_ctx *pctx,
		       __u64 len)
{
	struct xr_flow_stat fresh = {};

	if (!pctx)
		return -1;

	fresh.bytes = len;
	fresh.packets = 1;
	fresh.first_seen_ns = pctx->now;
	fresh.last_seen_ns = pctx->now;
	fresh.len_sum = len;
	fresh.len_sq_sum = len * len;
	fresh.first_pkt_len = (__u32)len;
	fresh.len_min = (__u32)len;
	fresh.len_max = (__u32)len;
	fresh.sample_packets = 1;
	fresh.iat_min_ns = ~0ULL;
	fresh.family = pctx->key.family;
	fresh.proto = pctx->key.proto;
	fresh.init_dir = pctx->dir;
	fresh.vlan_tci[0] = pctx->l2.vlan_tci[0];
	fresh.vlan_tci[1] = pctx->l2.vlan_tci[1];
	fresh.pppoe_sid = pctx->l2.pppoe_sid;
	fresh.vlan_count = pctx->l2.vlan_count;
	fresh.dscp = pctx->l2.dscp;
	fresh.classified = pctx->classified;
	fresh.cls_id = pctx->cls.class_id;
	fresh.cls_dscp = pctx->cls.dscp;
	fresh.flags = pctx->l2.flags;
	xr_hist_inc(fresh.len_hist, (__u32)len);
	if (pctx->dir == XR_FLOW_DIR_FWD) {
		fresh.fwd_packets = 1;
		fresh.fwd_bytes = len;
	} else {
		fresh.rev_packets = 1;
		fresh.rev_bytes = len;
	}

	return bpf_map_update_elem(&xr_flow_stats, &pctx->key, &fresh,
				   BPF_NOEXIST);
}

static __attribute__((__noinline__, minsize)) void xr_apply_post_cls(struct __sk_buff *skb,
					 struct xr_pkt_ctx *pctx,
					 const struct xr_aiqos_cfg *cfg,
					 struct xr_flow_metrics *m)
{
	struct xr_host_action *act = NULL;
	__u32 flags = cfg ? cfg->flags : 0U;
	int dry_run = (flags & XR_AIQOS_FLAG_DRY_RUN) != 0U;
	__u32 gate_pkts = (cfg && cfg->gate_pkts >= 2U && cfg->gate_pkts <= 32U) ?
			  cfg->gate_pkts : XR_AIQOS_DEFAULT_GATE_PKTS;
	int gate_active;

	if (!(flags & XR_AIQOS_ACTIVE_FLAGS_MASK)) {
		skb->mark |= XR_AI_QOS_READY_MARK;
		return;
	}

	gate_active = xr_gate_is_active(cfg, pctx->now);

	/* Watchdog fail-open: stop DSCP/priority mutation and immediately pass gate */
	if ((flags & XR_AIQOS_FLAG_ENABLE_GATE) && !gate_active) {
		skb->mark |= XR_AI_QOS_READY_MARK;
		if (m)
			m->failopen_bypass++;
		return;
	}

	if (pctx->host_valid)
		xr_update_host_stats(pctx, skb->len);

	if (!dry_run && pctx->host_valid &&
	    (flags & (XR_AIQOS_FLAG_ENABLE_DSCP | XR_AIQOS_FLAG_ENABLE_HOST_CHAN)))
		act = bpf_map_lookup_elem(&xr_host_chan_map, &pctx->hkey);

	if (!dry_run && pctx->classified) {
		if (act)
			xr_apply_host_action(act, &pctx->cls);

		if (flags & XR_AIQOS_FLAG_ENABLE_DSCP) {
			if (xr_rewrite_dscp(skb, pctx->key.family, &pctx->l2,
					    pctx->cls.dscp)) {
				if (m)
					m->dscp_rewrites++;
			}
		}
	}

	if (!dry_run && (flags & XR_AIQOS_FLAG_ENABLE_HOST_CHAN) && act &&
	    act->wan_chan > 0U && act->wan_chan < 32U) {
		__u32 maj = (cfg && cfg->htb_major) ?
			    cfg->htb_major : XR_AIQOS_DEFAULT_HTB_MAJOR;
		skb->priority = (maj << 16) | act->wan_chan;
	}

	if (xr_should_set_ready_mark(flags, gate_active, pctx->classified,
				     pctx->total_packets, gate_pkts))
		skb->mark |= XR_AI_QOS_READY_MARK;
	else if (m)
		m->gated_held++;
}

static __attribute__((__noinline__, minsize)) int xr_account_existing(struct __sk_buff *skb,
					  struct xr_pkt_ctx *pctx,
					  struct xr_flow_stat *stat,
					  struct xr_aiqos_cfg *cfg,
					  struct xr_flow_metrics *m)
{
	struct xr_stat_snap snap;
	__u64 len = skb->len;
	__u32 gate_pkts;
	__u32 emit_mask = 0;
	int need_classify = 0;
	int is_elephant = 0;

	gate_pkts = (cfg && cfg->gate_pkts >= 2U && cfg->gate_pkts <= 32U) ?
		    cfg->gate_pkts : XR_AIQOS_DEFAULT_GATE_PKTS;

	/*
	 * Critical section protected by bpf_spin_lock: ZERO BPF helper calls
	 * inside!  Updates SMP-shared stats atomically and copies a snapshot
	 * if classification or RingBuf emission is needed.
	 */
	bpf_spin_lock(&stat->lock);
	{
		__u64 prev_last = stat->last_seen_ns;
		__u64 delta = pctx->now > prev_last ?
			      (pctx->now - prev_last) : 0ULL;
		__u64 total_packets = ++stat->packets;

		stat->bytes += len;
		stat->last_seen_ns = pctx->now;
		stat->dscp = pctx->l2.dscp;

		if (total_packets <= XR_FLOW_SAMPLE_PACKETS) {
			stat->sample_packets++;
			stat->len_sum += len;
			stat->len_sq_sum += len * len;
			if ((__u32)len < stat->len_min)
				stat->len_min = (__u32)len;
			if ((__u32)len > stat->len_max)
				stat->len_max = (__u32)len;
			xr_hist_inc(stat->len_hist, (__u32)len);

			if (delta) {
				stat->iat_sum_ns += delta;
				if (delta < stat->iat_min_ns)
					stat->iat_min_ns = delta;
				if (delta > stat->iat_max_ns)
					stat->iat_max_ns = delta;
			}

			if (pctx->dir == XR_FLOW_DIR_FWD) {
				stat->fwd_packets++;
				stat->fwd_bytes += len;
			} else {
				stat->rev_packets++;
				stat->rev_bytes += len;
			}
		}

		if (total_packets >= XR_FLOW_EARLY_PACKETS && !stat->sampled8) {
			stat->sampled8 = 1;
			emit_mask |= XR_EMIT_EARLY8;
		}
		if (total_packets >= XR_FLOW_SAMPLE_PACKETS && !stat->sampled16) {
			stat->sampled16 = 1;
			emit_mask |= XR_EMIT_EARLY16;
		}
		if (stat->bytes > XR_FLOW_ELEPHANT_BYTES) {
			is_elephant = 1;
			if (!stat->promoted) {
				stat->promoted = 1;
				emit_mask |= XR_EMIT_ELEPHANT;
			}
		}

		if (cfg && (cfg->flags & XR_AIQOS_ACTIVE_FLAGS_MASK) &&
		    !stat->classified && total_packets >= gate_pkts) {
			need_classify = 1;
		} else if (cfg && (cfg->flags & XR_AIQOS_ACTIVE_FLAGS_MASK) &&
			   stat->classified &&
			   (stat->cls_id <= XR_AIQOS_CLS_CONTROL ||
			    (pctx->l2.dscp == 46U &&
			     !xr_is_ctrl_rule(bpf_ntohs(pctx->key.sport),
					      bpf_ntohs(pctx->key.dport),
					      pctx->l2.dscp) &&
			     stat->cls_id == XR_AIQOS_CLS_PROXY))) {
			__u32 eff_len_max = (__u32)len > stat->len_max ?
					    (__u32)len : stat->len_max;

			/* M1: demote-only SP/EF guardrail re-check inside spinlock (0 helpers) */
			xr_recheck_sp_guardrail(pctx->key.proto, stat->len_sum,
						stat->sample_packets,
						stat->iat_sum_ns,
						stat->len_hist,
						stat->fwd_packets,
						stat->rev_packets,
						stat->bytes,
						eff_len_max,
						&stat->cls_id,
						&stat->cls_dscp);
		}

		pctx->total_packets = total_packets;
		pctx->classified = stat->classified;
		pctx->cls.class_id = stat->cls_id;
		pctx->cls.dscp = stat->cls_dscp;

		if (emit_mask || need_classify) {
			__builtin_memcpy(&snap.fin, &stat->bytes,
					 sizeof(snap.fin));
		}
	}
	bpf_spin_unlock(&stat->lock);

	/* Run micro-tree outside spinlock (needs bpf_map_lookup_elem) */
	if (need_classify) {
		xr_classify_snapshot(&pctx->key, &snap, &pctx->cls);
		bpf_spin_lock(&stat->lock);
		if (!stat->classified) {
			stat->classified = 1;
			stat->cls_id = pctx->cls.class_id;
			stat->cls_dscp = pctx->cls.dscp;
			pctx->just_classified = 1;
		} else {
			pctx->cls.class_id = stat->cls_id;
			pctx->cls.dscp = stat->cls_dscp;
		}
		pctx->classified = 1;
		bpf_spin_unlock(&stat->lock);

		if (pctx->just_classified && m)
			m->classified++;
	}

	if (is_elephant && cfg && (cfg->flags & XR_AIQOS_FLAG_ELEPHANT_MARK)) {
		skb->mark |= XR_FLOW_MARK;
#ifdef XR_FLOW_SET_PRIORITY
		skb->priority = (XR_FLOW_DSCP & 0x3f) << 2;
#endif
	}

	if (emit_mask && !(cfg && (cfg->flags & XR_AIQOS_FLAG_SUPPRESS_RINGBUF))) {
		__u32 bit;

#pragma clang loop unroll(disable)
		for (bit = 0; bit < 3; bit++) {
			if (emit_mask & (1U << bit)) {
				__u16 et = bit == 0 ? XR_FLOW_EVT_EARLY_8 :
					   bit == 1 ? XR_FLOW_EVT_EARLY_16 :
						      XR_FLOW_EVT_ELEPHANT;
				xr_emit_event(&pctx->key, &snap, m, et);
			}
		}
	}

	xr_apply_post_cls(skb, pctx, cfg, m);
	return TC_ACT_OK;
}

static __always_inline int xr_parse_packet(struct __sk_buff *skb,
					   struct xr_flow_key *key,
					   struct xr_l2_info *l2)
{
	void *data_end = (void *)(long)skb->data_end;
	void *data = (void *)(long)skb->data;
	struct ethhdr *eth = data;
	__be16 proto;
	void *ptr;
	__u16 l3_off = ETH_HLEN;
	int i;

	if ((void *)(eth + 1) > data_end)
		return 0;

	proto = eth->h_proto;
	ptr = eth + 1;

	/* Hardware-offloaded outer VLAN tag stripped from payload into skb metadata */
	if (skb->vlan_present) {
		l2->vlan_tci[0] = (__u16)skb->vlan_tci;
		l2->vlan_count = 1;
		l2->flags |= XR_FLOW_FLAG_VLAN;
	}

#pragma clang loop unroll(disable)
	for (i = 0; i < XR_FLOW_MAX_VLAN; i++) {
		struct xr_vlan_hdr *vh;

		if (proto != bpf_htons(ETH_P_8021Q) &&
		    proto != bpf_htons(ETH_P_8021AD))
			break;
		vh = ptr;
		if ((void *)(vh + 1) > data_end)
			return 0;
		if (l2->vlan_count == 0) {
			l2->vlan_tci[0] = bpf_ntohs(vh->h_vlan_TCI);
			l2->vlan_count = 1;
		} else if (l2->vlan_count == 1) {
			l2->vlan_tci[1] = bpf_ntohs(vh->h_vlan_TCI);
			l2->vlan_count = 2;
		}
		proto = vh->h_vlan_encapsulated_proto;
		ptr = vh + 1;
		l3_off += sizeof(*vh);
	}
	if (l2->vlan_count)
		l2->flags |= XR_FLOW_FLAG_VLAN;

	if (proto == bpf_htons(ETH_P_PPP_SES)) {
		struct xr_pppoe_hdr *ph = ptr;
		__be16 *ppp_proto;

		if ((void *)(ph + 1) > data_end)
			return 0;
		if (ph->ver_type != 0x11 || ph->code != 0)
			return 0;
		ppp_proto = (void *)(ph + 1);
		if ((void *)(ppp_proto + 1) > data_end)
			return 0;
		if (*ppp_proto == bpf_htons(XR_PPP_IP))
			proto = bpf_htons(ETH_P_IP);
		else if (*ppp_proto == bpf_htons(XR_PPP_IPV6))
			proto = bpf_htons(ETH_P_IPV6);
		else
			return 0;
		l2->pppoe_sid = bpf_ntohs(ph->sid);
		l2->flags |= XR_FLOW_FLAG_PPPOE;
		ptr = ppp_proto + 1;
		l3_off += sizeof(*ph) + sizeof(*ppp_proto);
	}

	l2->l3_off = l3_off;

	void *l4_ptr;
	__u8 l4_proto;

	if (proto == bpf_htons(ETH_P_IP)) {
		struct iphdr *iph = ptr;
		__u8 *raw = ptr;

		if ((void *)(iph + 1) > data_end)
			return 0;
		if (iph->version != 4 || iph->ihl < 5 || iph->ihl > 15)
			return 0;
		if (iph->frag_off & bpf_htons(XR_IP_MF | XR_IP_OFFSET))
			return 0;

		l4_ptr = (void *)iph + (__u32)iph->ihl * 4;
		if (l4_ptr > data_end)
			return 0;

		key->family = 4;
		l4_proto = iph->protocol;
		key->saddr[0] = iph->saddr;
		key->daddr[0] = iph->daddr;
		l2->l3_b0 = raw[0];
		l2->l3_b1 = raw[1];
		l2->dscp = (iph->tos >> 2) & 0x3f;
	} else if (proto == bpf_htons(ETH_P_IPV6)) {
		struct ipv6hdr *ip6h = ptr;
		__u8 *raw = ptr;
		void *nh = ip6h + 1;
		__u8 nexthdr;

		if ((void *)(ip6h + 1) > data_end)
			return 0;
		if (ip6h->version != 6)
			return 0;

		key->family = 6;
		__builtin_memcpy(key->saddr, &ip6h->saddr, 16);
		__builtin_memcpy(key->daddr, &ip6h->daddr, 16);
		l2->l3_b0 = raw[0];
		l2->l3_b1 = raw[1];
		l2->dscp = (((__u32)ip6h->priority << 2) |
			    (ip6h->flow_lbl[0] >> 6)) & 0x3f;
		l2->flags |= XR_FLOW_FLAG_IPV6;

		nexthdr = ip6h->nexthdr;
#pragma clang loop unroll(disable)
		for (i = 0; i < XR_FLOW_MAX_IPV6_EXT; i++) {
			if (nexthdr != IPPROTO_HOPOPTS &&
			    nexthdr != IPPROTO_ROUTING &&
			    nexthdr != IPPROTO_DSTOPTS)
				break;
			{
				struct xr_ipv6_opt_hdr *opt = nh;
				__u32 ext_len;

				if ((void *)(opt + 1) > data_end)
					return 0;
				ext_len = ((__u32)opt->hdrlen + 1) * 8;
				if (ext_len > 256 || nh + ext_len > data_end)
					return 0;
				nexthdr = opt->nexthdr;
				nh = nh + ext_len;
			}
		}
		if (nexthdr == IPPROTO_FRAGMENT)
			return 0;

		l4_proto = nexthdr;
		l4_ptr = nh;
	} else {
		return 0;
	}

	key->proto = l4_proto;
	if (l4_proto == IPPROTO_TCP) {
		if (l4_ptr + sizeof(struct tcphdr) > data_end)
			return 0;
	} else if (l4_proto == IPPROTO_UDP) {
		if (l4_ptr + sizeof(struct udphdr) > data_end)
			return 0;
	} else {
		return 0;
	}
	{
		const __be16 *ports = l4_ptr;

		key->sport = ports[0];
		key->dport = ports[1];
	}
	/* Isolate flows across VLANs (12-bit VID only so PCP asymmetry never splits a flow)
	 * and PPPoE sessions. */
	xr_pack_l2_flow_key(l2->vlan_count, l2->vlan_tci, l2->pppoe_sid,
			    &key->vlan_tci, &key->inner_vlan_tci,
			    &key->pppoe_sid, &key->l2_pad);
	return 1;
}

SEC("classifier")
__attribute__((minsize))
int xr1710g_flow_cls(struct __sk_buff *skb)
{
	struct xr_pkt_ctx pctx = {};
	struct xr_flow_stat *stat;
	struct xr_aiqos_cfg *cfg;
	struct xr_flow_metrics *m;
	__u32 zero = 0;

	if (!xr_parse_packet(skb, &pctx.key, &pctx.l2))
		return TC_ACT_OK;

	m = bpf_map_lookup_elem(&xr_flow_metrics, &zero);
	if (m)
		m->pkts_seen++;

	cfg = bpf_map_lookup_elem(&xr_aiqos_cfg, &zero);

	/* Extract LAN-side host IP before canonicalising key in place */
	pctx.host_valid = (__u8)xr_build_lan_host_key(cfg, &pctx.key, &pctx.hkey);

	if (xr_key_cmp_rev(&pctx.key) <= 0) {
		pctx.dir = XR_FLOW_DIR_FWD;
	} else {
		__u32 tmp;
		__be16 ptmp;
		int i;

#pragma clang loop unroll(disable)
		for (i = 0; i < 4; i++) {
			tmp = pctx.key.saddr[i];
			pctx.key.saddr[i] = pctx.key.daddr[i];
			pctx.key.daddr[i] = tmp;
		}
		ptmp = pctx.key.sport;
		pctx.key.sport = pctx.key.dport;
		pctx.key.dport = ptmp;
		pctx.dir = XR_FLOW_DIR_REV;
	}

	pctx.now = bpf_ktime_get_ns();
	stat = bpf_map_lookup_elem(&xr_flow_stats, &pctx.key);
	if (!stat) {
		pctx.is_new_flow = 1;
		pctx.total_packets = 1;
		pctx.cls.class_id = XR_AIQOS_CLS_DEFAULT;
		pctx.cls.dscp = XR_AIQOS_DSCP_DEFAULT;

		if (cfg && (cfg->flags & XR_AIQOS_ACTIVE_FLAGS_MASK)) {
			if (xr_check_deterministic_rule(
				    pctx.key.proto,
				    bpf_ntohs(pctx.key.sport),
				    bpf_ntohs(pctx.key.dport),
				    pctx.l2.dscp, skb->len, &pctx.cls)) {
				pctx.classified = 1;
				pctx.just_classified = 1;
				if (m)
					m->classified++;
			}
		}

		if (xr_insert_new_flow(&pctx, skb->len) < 0) {
			/* Map full (16k active flows): fail-open so PPE offload never stalls */
			skb->mark |= XR_AI_QOS_READY_MARK;
			if (m)
				m->failopen_bypass++;
			return TC_ACT_OK;
		}
		xr_apply_post_cls(skb, &pctx, cfg, m);
		return TC_ACT_OK;
	}

	return xr_account_existing(skb, &pctx, stat, cfg, m);
}

char xr_flow_cls_license[] SEC("license") = "GPL";
