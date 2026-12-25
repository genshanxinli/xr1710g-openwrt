/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _XR1710G_FLOW_EVENT_H
#define _XR1710G_FLOW_EVENT_H

#include <linux/types.h>

#define XR_FLOW_EVENT_MAGIC	0x58465246U	/* "XFRF" */
#define XR_FLOW_EVENT_VERSION	2U

/* Event types.  EARLY_8/EARLY_16 are emitted once after the first 8/16
 * packets so that M4 Micro-ML can classify a flow long before PPE hardware
 * binds it (16 packets versus the legacy 1 MiB byte threshold).
 * XR_FLOW_EVT_ELEPHANT keeps the legacy promotion event.
 */
#define XR_FLOW_EVT_ELEPHANT	1U
#define XR_FLOW_EVT_EARLY_8	2U
#define XR_FLOW_EVT_EARLY_16	3U

#ifndef XR_FLOW_EARLY_PACKETS
#define XR_FLOW_EARLY_PACKETS	8U
#endif
#ifndef XR_FLOW_SAMPLE_PACKETS
#define XR_FLOW_SAMPLE_PACKETS	16U
#endif
#define XR_FLOW_MAX_VLAN	2
#define XR_FLOW_MAX_IPV6_EXT	3
#define XR_FLOW_LEN_HIST_BINS	4

#define XR_FLOW_FLAG_IPV6	(1U << 0)
#define XR_FLOW_FLAG_VLAN	(1U << 1)
#define XR_FLOW_FLAG_PPPOE	(1U << 2)

/* Direction relative to the canonical (lexicographically smaller) 5-tuple
 * stored in the flow map: FWD is the canonical tuple, REV its reverse.
 * init_dir records which side sent the first packet of the flow.
 */
#define XR_FLOW_DIR_FWD	0U
#define XR_FLOW_DIR_REV	1U

/*
 * Wave 9 M4 Contract C: Pre-PPE-Bind TC-BPF micro-tree & 6-class WRR4 ABI.
 *
 * Orthogonal skb->mark release bit:
 *   0x20000000 = XR_AI_QOS_READY_MARK (this package / AI QoS delay-gate)
 *   0x40000000 = dae direct-bypass mark
 *   0x60000000 = combined when both dae_guard=1 and ai_qos_gate=1
 *   0x80000000 = legacy XR_FLOW_MARK elephant bit
 */
#define XR_AI_QOS_READY_MARK		0x20000000U

/*
 * Silicon Ceiling Wave 1 (W1-03 / CANON-069): skb->mark 32-bit orthogonal
 * contract v2.  Single source of truth shared across TC-BPF, kernel patch
 * 996-11, firewall4 patches 004/005, xr-box, and xr-ai-qos init scripts.
 *
 *   BIT 31     (0x80000000U): XR_SKB_MARK_ELEPHANT_LEGACY   (default off)
 *   BIT 30     (0x40000000U): XR_SKB_MARK_DAE_OFFLOAD       (dae direct-bypass)
 *   BIT 29     (0x20000000U): XR_SKB_MARK_AI_QOS_READY      (AI QoS delay-gate)
 *   BIT 24..28 (0x1F000000U): XR_SKB_MARK_V2_EXT_MASK       (reserved v2 ext)
 *     BIT 28   (0x10000000U): XR_SKB_MARK_V2_EXT_SOE        (reserved, unused)
 *     BIT 27   (0x08000000U): XR_SKB_MARK_V2_EXT_SANDBOX    (reserved, unused)
 *   BIT 16..23 (0x00FF0000U): XR_SKB_MARK_POLICY_ROUTE_MASK (policy routing)
 *   BIT 0..15  (0x0000FFFFU): XR_SKB_MARK_LOCAL_FREE_MASK   (local fwmark free)
 */
#define XR_SKB_MARK_AI_QOS_READY	0x20000000U	/* BIT 29 */
#define XR_SKB_MARK_DAE_OFFLOAD		0x40000000U	/* BIT 30 */
#define XR_SKB_MARK_ELEPHANT_LEGACY	0x80000000U	/* BIT 31 */
#define XR_SKB_MARK_GATE_STRIP_MASK	0x60000000U	/* BIT 29 | BIT 30 (996-11) */
#define XR_SKB_MARK_DAE_CONFLICT_MASK	0xA0000000U	/* BIT 29 | BIT 31 (fw4/xr-box) */
#define XR_SKB_MARK_ACTIVE_MASK		0xE0000000U	/* BIT 29..31 */
#define XR_SKB_MARK_V2_EXT_SOE		0x10000000U	/* BIT 28 (reserved) */
#define XR_SKB_MARK_V2_EXT_SANDBOX	0x08000000U	/* BIT 27 (reserved) */
#define XR_SKB_MARK_V2_EXT_MASK		0x1F000000U	/* BIT 24..28 */
#define XR_SKB_MARK_POLICY_ROUTE_MASK	0x00FF0000U	/* BIT 16..23 */
#define XR_SKB_MARK_LOCAL_FREE_MASK	0x0000FFFFU	/* BIT 0..15 */

/* 6-class WRR4-aligned traffic classes (Proxy/Video NEVER enter SP Q4..Q7) */
#define XR_AIQOS_CLS_REALTIME		0U	/* Q7 SP,  DSCP 46 (EF)   */
#define XR_AIQOS_CLS_CONTROL		1U	/* Q6 SP,  DSCP 34 (AF41) */
#define XR_AIQOS_CLS_PROXY		2U	/* Q3 WRR, DSCP 26 (AF31) */
#define XR_AIQOS_CLS_VIDEO		3U	/* Q2 WRR, DSCP 18 (AF21) */
#define XR_AIQOS_CLS_DEFAULT		4U	/* Q1 WRR, DSCP  0 (CS0)  */
#define XR_AIQOS_CLS_BULK		5U	/* Q0 WRR, DSCP  8 (CS1)  */
#define XR_AIQOS_NUM_CLASSES		6U

#define XR_AIQOS_DSCP_REALTIME		46U	/* EF   */
#define XR_AIQOS_DSCP_CONTROL		34U	/* AF41 */
#define XR_AIQOS_DSCP_PROXY		26U	/* AF31 */
#define XR_AIQOS_DSCP_VIDEO		18U	/* AF21 */
#define XR_AIQOS_DSCP_DEFAULT		0U	/* CS0  */
#define XR_AIQOS_DSCP_BULK		8U	/* CS1  */

/* xr_aiqos_cfg constants (v3: 48 B with LAN IPv4/IPv6 subnet fields) */
#define XR_AIQOS_CFG_VERSION		3U
#define XR_AIQOS_FLAG_ENABLE_DSCP	(1U << 0)
#define XR_AIQOS_FLAG_ENABLE_GATE	(1U << 1)
#define XR_AIQOS_FLAG_ENABLE_HOST_CHAN	(1U << 2)
#define XR_AIQOS_FLAG_ELEPHANT_MARK	(1U << 3) /* opt-in legacy BIT(31) elephant mark */
#define XR_AIQOS_FLAG_DRY_RUN		(1U << 4) /* classify + telemetry only, no DSCP/chan mutation */
#define XR_AIQOS_FLAG_SUPPRESS_RINGBUF	(1U << 5) /* skip xr_emit_event when no RingBuf consumer socket exists */
#define XR_AIQOS_ACTIVE_FLAGS_MASK	(XR_AIQOS_FLAG_ENABLE_DSCP | \
					 XR_AIQOS_FLAG_ENABLE_GATE | \
					 XR_AIQOS_FLAG_ENABLE_HOST_CHAN | \
					 XR_AIQOS_FLAG_DRY_RUN)
#define XR_AIQOS_DEFAULT_GATE_PKTS	16U
#define XR_AIQOS_DEFAULT_WATCHDOG_MS	10000U
#define XR_AIQOS_DEFAULT_HTB_MAJOR	1U
#define XR_FLOW_KEY_SIZE		48U

/* xr_model_nodes constants: 8 trees x 8 nodes (depth <= 3) */
#define XR_AIQOS_NUM_TREES		8U
#define XR_AIQOS_NODES_PER_TREE		8U
#define XR_AIQOS_MAX_MODEL_NODES	64U
/*
 * 0..13 are 1:1 index-compatible with Agent 5 micro_ml.rs;
 * 14..15 retain Prompt 4 required window features (first_pkt_len, len_bimodal_pm)
 * without shifting any Agent 5 feature index.
 */
#define XR_AIQOS_NUM_FEATURES		16U

/* Feature indices (0..13 aligned with Agent 5 micro_ml.rs; 14..15 Prompt 4 ext) */
#define XR_FEAT_PROTO			0U	/* 6=TCP, 17=UDP */
#define XR_FEAT_LEN_MEAN		1U	/* len_sum / spkts (bytes, window) */
#define XR_FEAT_LEN_STD			2U	/* floor(sqrt(mean_sq - len_mean^2)) */
#define XR_FEAT_LEN_MIN			3U	/* len_min (bytes) */
#define XR_FEAT_LEN_MAX			4U	/* len_max (bytes) */
#define XR_FEAT_LEN_SPAN		5U	/* len_max - len_min (bytes) */
#define XR_FEAT_HIST_SMALL_PM		6U	/* len_hist[0] <=128 B, per-mille 0..1000 */
#define XR_FEAT_HIST_MED_PM		7U	/* len_hist[1] 129..512 B, per-mille */
#define XR_FEAT_HIST_LARGE_PM		8U	/* len_hist[2] 513..1024 B, per-mille */
#define XR_FEAT_HIST_MTU_PM		9U	/* len_hist[3] >1024 B, per-mille */
#define XR_FEAT_IAT_MEAN_US		10U	/* (iat_sum_ns / iat_n) / 1000 */
#define XR_FEAT_IAT_JITTER_PM		11U	/* (iat_max - iat_min) * 1000 / max(iat_mean, 1) */
#define XR_FEAT_PKT_SYM_PM		12U	/* min(fwd,rev) * 1000 / max(max(fwd,rev), 1) */
#define XR_FEAT_BYTE_ASYM_PM		13U	/* |fwd-rev| * 1000 / max(fwd+rev, 1) */
#define XR_FEAT_FIRST_PKT_LEN		14U	/* first_pkt_len (bytes, Prompt 4) */
#define XR_FEAT_LEN_BIMODAL_PM		15U	/* 2*min(small, large+mtu), 0..1000 (Prompt 4) */

/* Offset of last_seen_ns inside kernel struct xr_flow_stat (for userspace HASH GC) */
#define XR_FLOW_STAT_LAST_SEEN_OFF	32U

/* Address family constants for xr_host_key.family (aligned with AF_INET/AF_INET6 & 992-60) */
#define XR_AF_INET			2U
#define XR_AF_INET6			10U

/* xr_host_action flags */
#define XR_HOST_FLAG_HEAVY_BULKER	(1U << 0)
#define XR_HOST_FLAG_DEMOTE_TO_BULK	(1U << 1)

/*
 * Flow feature event shared by the tc-bpf producer and the userspace
 * consumer.  All addresses use the 128-bit layout; IPv4 addresses occupy
 * saddr[0]/daddr[0] and the remaining words are zero.  len_* and len_hist
 * cover the packets in the sampling window (sample_packets, at most
 * XR_FLOW_SAMPLE_PACKETS); min values are valid once sample_packets > 1.
 * fwd/rev counters likewise describe the sampling window, while
 * packets/bytes are cumulative flow counters.
 */
struct xr_flow_event {
	__u32 magic;
	__u16 version;
	__u16 event_type;
	__u64 ts_ns;
	__u64 first_seen_ns;
	__u64 last_seen_ns;
	__u64 packets;
	__u64 bytes;
	__u64 len_sum;
	__u64 len_sq_sum;
	__u64 iat_sum_ns;
	__u64 iat_min_ns;
	__u64 iat_max_ns;
	__u32 len_min;
	__u32 len_max;
	__u32 fwd_packets;
	__u32 rev_packets;
	__u64 fwd_bytes;
	__u64 rev_bytes;
	__be32 saddr[4];
	__be32 daddr[4];
	__be16 sport;
	__be16 dport;
	__u8 family;
	__u8 proto;
	__u8 init_dir;
	__u8 vlan_count;
	__u16 vlan_tci[2];
	__u16 pppoe_sid;
	__u16 len_hist[XR_FLOW_LEN_HIST_BINS];
	__u8 dscp;
	__u8 pad8;
	__u16 flags;
	__u16 pad16;
	__u32 sample_packets;
	__u32 pad32;
	__u8 tail[4];
};

/* Pinned map 1: /sys/fs/bpf/tc/globals/xr_aiqos_cfg (ARRAY, 1 entry, 48 B)
 * First 32 bytes (version..htb_major + lan_v6_prefix_len at offset 28) stay
 * strictly ABI-compatible with v2 32 B prefix; tail bytes 32..47 carry the
 * real LAN IPv4/IPv6 subnet configured from OpenWrt UCI (zero = fallback to
 * RFC1918/CGNAT/ULA). */
struct xr_aiqos_cfg {
	__u32 version;
	__u32 flags;
	__u32 gate_pkts;
	__u32 watchdog_ms;
	__u64 heartbeat_ns;
	__u32 htb_major;
	__u32 lan_v6_prefix_len;	/* 0 = unset (fallback ULA/link-local), 1..64 = active prefix bits */
	__be32 lan_net;			/* network-order IPv4 LAN network (0 = unset) */
	__be32 lan_mask;		/* network-order IPv4 LAN mask (0 = unset) */
	__be32 lan_v6_prefix[2];	/* network-order top 64 bits of IPv6 LAN prefix */
};

/* Pinned map 2: /sys/fs/bpf/tc/globals/xr_model_nodes (ARRAY, 64 entries, 16 B) */
struct xr_tree_node {
	__s32 threshold;
	__u8 feat_idx;
	__u8 is_leaf;
	__u8 left_idx;
	__u8 right_idx;
	__u8 leaf_class;
	__u8 leaf_dscp;
	__u16 confidence_pm;
	__u32 reserved;
};

/* Pinned map 3/4 key: LAN host IP (family: AF_INET=2, AF_INET6=10; 20 B) */
struct xr_host_key {
	__u8 family;
	__u8 pad[3];
	__be32 ip[4];
};

/* Pinned map 3 value: /sys/fs/bpf/tc/globals/xr_host_chan_map (HASH, 256, 16 B) */
struct xr_host_action {
	__u8 wan_chan;
	__u8 flags;
	__u8 max_dscp;
	__u8 pad;
	__u32 reserved[3];
};

/* Pinned map 4 value: /sys/fs/bpf/tc/globals/xr_host_stats_map (LRU_HASH, 256, 64 B) */
struct xr_host_stats {
	__u64 total_bytes;
	__u64 total_pkts;
	__u32 active_flows;
	__u32 class_flows[XR_AIQOS_NUM_CLASSES];
	__u32 pad;
	__u64 last_seen_ns;
	__u64 reserved;
};

/* Pinned map 5 value: /sys/fs/bpf/tc/globals/xr_flow_metrics (PERCPU_ARRAY, 1, 64 B) */
struct xr_flow_metrics {
	__u64 pkts_seen;
	__u64 classified;
	__u64 dscp_rewrites;
	__u64 gated_held;
	__u64 failopen_bypass;
	__u64 rb_emitted;
	__u64 rb_drops;
	__u64 reserved;
};

/* Compile-time ABI size assertions (Wave 9 M4 Contract C / R3) */
_Static_assert(sizeof(struct xr_flow_event) == 192,
	       "xr_flow_event must remain 192 bytes");
_Static_assert(sizeof(struct xr_aiqos_cfg) == 48,
	       "xr_aiqos_cfg must be 48 bytes");
_Static_assert(sizeof(struct xr_tree_node) == 16,
	       "xr_tree_node must be 16 bytes");
_Static_assert(sizeof(struct xr_host_key) == 20,
	       "xr_host_key must be 20 bytes");
_Static_assert(sizeof(struct xr_host_action) == 16,
	       "xr_host_action must be 16 bytes");
_Static_assert(sizeof(struct xr_host_stats) == 64,
	       "xr_host_stats must be 64 bytes");
_Static_assert(sizeof(struct xr_flow_metrics) == 64,
	       "xr_flow_metrics must be 64 bytes");

/* Compile-time skb->mark 32-bit orthogonal contract v2 assertions (W1-03) */
_Static_assert(XR_AI_QOS_READY_MARK == XR_SKB_MARK_AI_QOS_READY,
	       "XR_AI_QOS_READY_MARK must match XR_SKB_MARK_AI_QOS_READY");
_Static_assert((XR_SKB_MARK_AI_QOS_READY & XR_SKB_MARK_DAE_OFFLOAD) == 0U,
	       "AI_QOS_READY and DAE_OFFLOAD mark bits must be disjoint");
_Static_assert((XR_SKB_MARK_AI_QOS_READY & XR_SKB_MARK_ELEPHANT_LEGACY) == 0U,
	       "AI_QOS_READY and ELEPHANT_LEGACY mark bits must be disjoint");
_Static_assert((XR_SKB_MARK_DAE_OFFLOAD & XR_SKB_MARK_ELEPHANT_LEGACY) == 0U,
	       "DAE_OFFLOAD and ELEPHANT_LEGACY mark bits must be disjoint");
_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_V2_EXT_MASK) == 0U,
	       "ACTIVE and V2_EXT mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_POLICY_ROUTE_MASK) == 0U,
	       "ACTIVE and POLICY_ROUTE mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_ACTIVE_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,
	       "ACTIVE and LOCAL_FREE mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_V2_EXT_MASK & XR_SKB_MARK_POLICY_ROUTE_MASK) == 0U,
	       "V2_EXT and POLICY_ROUTE mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_V2_EXT_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,
	       "V2_EXT and LOCAL_FREE mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_POLICY_ROUTE_MASK & XR_SKB_MARK_LOCAL_FREE_MASK) == 0U,
	       "POLICY_ROUTE and LOCAL_FREE mark bands must be disjoint");
_Static_assert((XR_SKB_MARK_ACTIVE_MASK | XR_SKB_MARK_V2_EXT_MASK |
		XR_SKB_MARK_POLICY_ROUTE_MASK | XR_SKB_MARK_LOCAL_FREE_MASK) ==
	       0xFFFFFFFFU,
	       "skb->mark v2 bands must partition all 32 bits with no gaps");
_Static_assert(XR_SKB_MARK_ACTIVE_MASK ==
	       (XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_DAE_OFFLOAD |
		XR_SKB_MARK_ELEPHANT_LEGACY),
	       "ACTIVE_MASK must equal union of AI_QOS, DAE, and ELEPHANT bits");
_Static_assert(XR_SKB_MARK_GATE_STRIP_MASK ==
	       (XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_DAE_OFFLOAD),
	       "GATE_STRIP_MASK must equal AI_QOS | DAE (aligned with 996-11)");
_Static_assert(XR_SKB_MARK_DAE_CONFLICT_MASK ==
	       (XR_SKB_MARK_AI_QOS_READY | XR_SKB_MARK_ELEPHANT_LEGACY),
	       "DAE_CONFLICT_MASK must equal AI_QOS | ELEPHANT (aligned with fw4/005)");
_Static_assert((XR_SKB_MARK_V2_EXT_SOE & XR_SKB_MARK_V2_EXT_SANDBOX) == 0U,
	       "V2_EXT_SOE and V2_EXT_SANDBOX reserved bits must be disjoint");
_Static_assert(((XR_SKB_MARK_V2_EXT_SOE | XR_SKB_MARK_V2_EXT_SANDBOX) &
		~XR_SKB_MARK_V2_EXT_MASK) == 0U,
	       "V2_EXT reserved bits must reside within XR_SKB_MARK_V2_EXT_MASK");

#endif /* _XR1710G_FLOW_EVENT_H */
