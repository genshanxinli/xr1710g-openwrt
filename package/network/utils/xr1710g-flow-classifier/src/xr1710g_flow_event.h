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
};

#endif /* _XR1710G_FLOW_EVENT_H */
