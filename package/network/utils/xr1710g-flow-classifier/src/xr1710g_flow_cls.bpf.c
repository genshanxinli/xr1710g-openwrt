// SPDX-License-Identifier: GPL-2.0-only
/*
 * XR-23 FlowSense: tc-bpf early flow-feature sampler for the AN7581
 * (XR1710G) and the M4 Micro-ML AI QoS control loop.
 *
 * The program is attached as a clsact direct-action filter and keeps a
 * small LRU-hashed, direction-independent 5-tuple table:
 *
 *  - the first 8 and 16 packets of every TCP/UDP flow are summarised into a
 *    feature vector (packet length min/max/sum/square sum/4-bin histogram,
 *    inter-arrival time min/max/sum, forward/reverse packet and byte
 *    counters, DSCP) and sent through a BPF RingBuf.  This happens before
 *    the PPE hardware binds the flow (typically packet 1..30), so the
 *    classifier no longer has to wait for the legacy 1 MiB byte threshold;
 *  - flows above XR_FLOW_ELEPHANT_BYTES still get the reserved high mark
 *    bit ORed into skb->mark.  The bit is deliberately ORed, never
 *    assigned, so dae/fw4/mwan3 low mark bits are preserved;
 *  - the packet parser understands single/double 802.1Q/802.1ad VLAN tags,
 *    PPPoE Session (0x8864) with the PPP IPv4/IPv6 protocol field, IPv4
 *    (variable IHL) and IPv6 (bounded extension-header walk) TCP/UDP.
 *    Every pointer read is bounded before it is dereferenced; unknown or
 *    unsupported traffic is passed untouched.
 *
 * skb->priority is not written unless the build defines XR_FLOW_SET_PRIORITY.
 * On the AN7581 the TX priority also selects the hardware TX QoS queue
 * (priority % 8, patches 915-02/992-27) and disables hash-based TX queue
 * sharding, so a fixed priority would pin every elephant flow to one queue.
 * The DSCP hint is therefore an explicit opt-in bench knob.
 *
 * The byte threshold, mark, sample windows and DSCP are compile-time knobs
 * (see the package Makefile) because iproute2 tc attaches the object without
 * a userspace map loader; UCI only controls where and how the object is
 * attached.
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

#ifndef XR_FLOW_ELEPHANT_BYTES
#define XR_FLOW_ELEPHANT_BYTES (1024 * 1024)
#endif

#ifndef XR_FLOW_MARK
#define XR_FLOW_MARK 0x80000000U
#endif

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

/* UAPI <linux/ip.h> has no fragment-flag names; these are the IPv4
 * frag_off bit definitions from RFC 791. */
#define XR_IP_MF	0x2000
#define XR_IP_OFFSET	0x1fff

#define XR_PPP_IP	0x0021
#define XR_PPP_IPV6	0x0057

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

/* Canonical direction-independent 5-tuple.  IPv4 addresses live in
 * saddr[0]/daddr[0]; the remaining words stay zero.
 */
struct xr_flow_key {
	__u8 family;
	__u8 proto;
	__u16 pad;
	__be32 saddr[4];
	__be32 daddr[4];
	__be16 sport;
	__be16 dport;
};

struct xr_l2_info {
	__u16 vlan_tci[2];
	__u16 pppoe_sid;
	__u8 vlan_count;
	__u8 dscp;
	__u16 flags;
};

struct xr_flow_stat {
	__u64 bytes;
	__u64 packets;
	__u64 first_seen_ns;
	__u64 last_seen_ns;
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
	__u16 vlan_tci[2];
	__u16 pppoe_sid;
	__u16 len_hist[XR_FLOW_LEN_HIST_BINS];
	__u32 sample_packets;
	__u8 family;
	__u8 proto;
	__u8 init_dir;
	__u8 vlan_count;
	__u8 dscp;
	__u8 pad8[3];
	__u32 sampled8;
	__u32 sampled16;
	__u32 promoted;
	__u16 flags;
	__u16 pad16;
};

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 16384);
	__type(key, struct xr_flow_key);
	__type(value, struct xr_flow_stat);
	/* Pin so the ingress and egress tc attachments (direction 'both')
	 * share one flow table and one early-event dedup state.
	 */
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_flow_stats SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_RINGBUF);
	__uint(max_entries, 64 * 1024);
	/* Pin as /sys/fs/bpf/tc/globals/xr_flow_events for the userspace
	 * FlowSense stream consumer.
	 */
	__uint(pinning, LIBBPF_PIN_BY_NAME);
} xr_flow_events SEC(".maps");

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
	__u32 bin = xr_len_bin(len);

	if (bin == 0)
		hist[0]++;
	else if (bin == 1)
		hist[1]++;
	else if (bin == 2)
		hist[2]++;
	else
		hist[3]++;
}

static __always_inline int xr_key_cmp(const struct xr_flow_key *a,
				      const struct xr_flow_key *b)
{
	int i;

	if (a->family != b->family)
		return a->family < b->family ? -1 : 1;
	if (a->proto != b->proto)
		return a->proto < b->proto ? -1 : 1;

#pragma unroll
	for (i = 0; i < 4; i++) {
		if (a->saddr[i] != b->saddr[i])
			return a->saddr[i] < b->saddr[i] ? -1 : 1;
	}
#pragma unroll
	for (i = 0; i < 4; i++) {
		if (a->daddr[i] != b->daddr[i])
			return a->daddr[i] < b->daddr[i] ? -1 : 1;
	}
	if (a->sport != b->sport)
		return a->sport < b->sport ? -1 : 1;
	if (a->dport != b->dport)
		return a->dport < b->dport ? -1 : 1;
	return 0;
}

static __always_inline void xr_emit_event(const struct xr_flow_key *key,
					  const struct xr_flow_stat *stat,
					  __u16 event_type)
{
	struct xr_flow_event *evt;

	evt = bpf_ringbuf_reserve(&xr_flow_events, sizeof(*evt), 0);
	if (!evt)
		return;

	evt->magic = XR_FLOW_EVENT_MAGIC;
	evt->version = XR_FLOW_EVENT_VERSION;
	evt->event_type = event_type;
	evt->ts_ns = stat->last_seen_ns;
	evt->first_seen_ns = stat->first_seen_ns;
	evt->last_seen_ns = stat->last_seen_ns;
	evt->packets = stat->packets;
	evt->bytes = stat->bytes;
	evt->len_sum = stat->len_sum;
	evt->len_sq_sum = stat->len_sq_sum;
	evt->iat_sum_ns = stat->iat_sum_ns;
	evt->iat_min_ns = stat->iat_min_ns == ~0ULL ? 0 : stat->iat_min_ns;
	evt->iat_max_ns = stat->iat_max_ns;
	evt->len_min = stat->len_min;
	evt->len_max = stat->len_max;
	evt->fwd_packets = stat->fwd_packets;
	evt->rev_packets = stat->rev_packets;
	evt->fwd_bytes = stat->fwd_bytes;
	evt->rev_bytes = stat->rev_bytes;
	evt->saddr[0] = key->saddr[0];
	evt->saddr[1] = key->saddr[1];
	evt->saddr[2] = key->saddr[2];
	evt->saddr[3] = key->saddr[3];
	evt->daddr[0] = key->daddr[0];
	evt->daddr[1] = key->daddr[1];
	evt->daddr[2] = key->daddr[2];
	evt->daddr[3] = key->daddr[3];
	evt->sport = key->sport;
	evt->dport = key->dport;
	evt->family = key->family;
	evt->proto = key->proto;
	evt->init_dir = stat->init_dir;
	evt->vlan_count = stat->vlan_count;
	evt->vlan_tci[0] = stat->vlan_tci[0];
	evt->vlan_tci[1] = stat->vlan_tci[1];
	evt->pppoe_sid = stat->pppoe_sid;
	evt->len_hist[0] = stat->len_hist[0];
	evt->len_hist[1] = stat->len_hist[1];
	evt->len_hist[2] = stat->len_hist[2];
	evt->len_hist[3] = stat->len_hist[3];
	evt->dscp = stat->dscp;
	evt->pad8 = 0;
	evt->flags = stat->flags;
	evt->pad16 = 0;
	evt->sample_packets = stat->sample_packets;
	evt->pad32 = 0;

	bpf_ringbuf_submit(evt, 0);
}

static __always_inline int xr_account(struct __sk_buff *skb,
				      const struct xr_flow_key *key,
				      const struct xr_l2_info *l2)
{
	struct xr_flow_key reverse = *key;
	struct xr_flow_key map_key;
	struct xr_flow_stat *stat;
	__u32 addr_tmp;
	__be16 port_tmp;
	__u64 len = skb->len;
	__u64 now, prev_last, delta, old_packets, total_packets;
	__u8 dir;
	int i;

#pragma unroll
	for (i = 0; i < 4; i++) {
		addr_tmp = reverse.saddr[i];
		reverse.saddr[i] = reverse.daddr[i];
		reverse.daddr[i] = addr_tmp;
	}
	port_tmp = reverse.sport;
	reverse.sport = reverse.dport;
	reverse.dport = port_tmp;

	if (xr_key_cmp(key, &reverse) <= 0) {
		map_key = *key;
		dir = XR_FLOW_DIR_FWD;
	} else {
		map_key = reverse;
		dir = XR_FLOW_DIR_REV;
	}

	stat = bpf_map_lookup_elem(&xr_flow_stats, &map_key);
	now = bpf_ktime_get_ns();

	if (!stat) {
		struct xr_flow_stat fresh = {};

		fresh.bytes = len;
		fresh.packets = 1;
		fresh.first_seen_ns = now;
		fresh.last_seen_ns = now;
		fresh.len_sum = len;
		fresh.len_sq_sum = len * len;
		fresh.len_min = len;
		fresh.len_max = len;
		fresh.sample_packets = 1;
		fresh.iat_min_ns = ~0ULL;
		fresh.family = key->family;
		fresh.proto = key->proto;
		fresh.init_dir = dir;
		fresh.vlan_tci[0] = l2->vlan_tci[0];
		fresh.vlan_tci[1] = l2->vlan_tci[1];
		fresh.pppoe_sid = l2->pppoe_sid;
		fresh.vlan_count = l2->vlan_count;
		fresh.dscp = l2->dscp;
		fresh.flags = l2->flags;
		xr_hist_inc(fresh.len_hist, len);
		if (dir == XR_FLOW_DIR_FWD) {
			fresh.fwd_packets = 1;
			fresh.fwd_bytes = len;
		} else {
			fresh.rev_packets = 1;
			fresh.rev_bytes = len;
		}
		bpf_map_update_elem(&xr_flow_stats, &map_key, &fresh, BPF_ANY);
		return TC_ACT_OK;
	}

	prev_last = stat->last_seen_ns;
	delta = now > prev_last ? now - prev_last : 0;
	old_packets = __sync_fetch_and_add(&stat->packets, 1);
	total_packets = old_packets + 1;
	__sync_fetch_and_add(&stat->bytes, len);
	stat->last_seen_ns = now;
	stat->dscp = l2->dscp;

	if (total_packets <= XR_FLOW_SAMPLE_PACKETS) {
		__sync_fetch_and_add(&stat->sample_packets, 1);
		__sync_fetch_and_add(&stat->len_sum, len);
		__sync_fetch_and_add(&stat->len_sq_sum, len * len);
		if (len < stat->len_min)
			stat->len_min = len;
		if (len > stat->len_max)
			stat->len_max = len;
		xr_hist_inc(stat->len_hist, len);

		if (delta) {
			__sync_fetch_and_add(&stat->iat_sum_ns, delta);
			if (delta < stat->iat_min_ns)
				stat->iat_min_ns = delta;
			if (delta > stat->iat_max_ns)
				stat->iat_max_ns = delta;
		}

		if (dir == XR_FLOW_DIR_FWD) {
			__sync_fetch_and_add(&stat->fwd_packets, 1);
			__sync_fetch_and_add(&stat->fwd_bytes, len);
		} else {
			__sync_fetch_and_add(&stat->rev_packets, 1);
			__sync_fetch_and_add(&stat->rev_bytes, len);
		}
	}

	if (total_packets >= XR_FLOW_EARLY_PACKETS &&
	    __sync_bool_compare_and_swap(&stat->sampled8, 0, 1))
		xr_emit_event(&map_key, stat, XR_FLOW_EVT_EARLY_8);
	if (total_packets >= XR_FLOW_SAMPLE_PACKETS &&
	    __sync_bool_compare_and_swap(&stat->sampled16, 0, 1))
		xr_emit_event(&map_key, stat, XR_FLOW_EVT_EARLY_16);

	if (stat->bytes > XR_FLOW_ELEPHANT_BYTES) {
		/* Keep dae/fw4/mwan3 low mark bits intact. */
		skb->mark |= XR_FLOW_MARK;
#ifdef XR_FLOW_SET_PRIORITY
		/* Opt-in only: on AN7581 this also picks the HW TX queue. */
		skb->priority = (XR_FLOW_DSCP & 0x3f) << 2;
#endif
		if (__sync_bool_compare_and_swap(&stat->promoted, 0, 1))
			xr_emit_event(&map_key, stat, XR_FLOW_EVT_ELEPHANT);
	}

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
	int i;

	if ((void *)(eth + 1) > data_end)
		return 0;

	proto = eth->h_proto;
	ptr = eth + 1;

	/* Single or double 802.1Q / 802.1ad tag.  The loop is fully unrolled
	 * and every iteration re-checks the packet boundary.
	 */
#pragma unroll
	for (i = 0; i < XR_FLOW_MAX_VLAN; i++) {
		struct xr_vlan_hdr *vh;

		if (proto != bpf_htons(ETH_P_8021Q) &&
		    proto != bpf_htons(ETH_P_8021AD))
			break;
		vh = ptr;
		if ((void *)(vh + 1) > data_end)
			return 0;
		if (i == 0)
			l2->vlan_tci[0] = bpf_ntohs(vh->h_vlan_TCI);
		else
			l2->vlan_tci[1] = bpf_ntohs(vh->h_vlan_TCI);
		l2->vlan_count++;
		proto = vh->h_vlan_encapsulated_proto;
		ptr = vh + 1;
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
	}

	if (proto == bpf_htons(ETH_P_IP)) {
		struct iphdr *iph = ptr;
		void *l4;

		if ((void *)(iph + 1) > data_end)
			return 0;
		if (iph->version != 4 || iph->ihl < 5 || iph->ihl > 15)
			return 0;
		if (iph->frag_off & bpf_htons(XR_IP_MF | XR_IP_OFFSET))
			return 0;

		l4 = (void *)iph + (__u32)iph->ihl * 4;
		if (l4 > data_end)
			return 0;

		key->family = 4;
		key->proto = iph->protocol;
		key->saddr[0] = iph->saddr;
		key->daddr[0] = iph->daddr;
		l2->dscp = (iph->tos >> 2) & 0x3f;

		if (iph->protocol == IPPROTO_TCP) {
			struct tcphdr *th = l4;

			if ((void *)(th + 1) > data_end)
				return 0;
			key->sport = th->source;
			key->dport = th->dest;
		} else if (iph->protocol == IPPROTO_UDP) {
			struct udphdr *uh = l4;

			if ((void *)(uh + 1) > data_end)
				return 0;
			key->sport = uh->source;
			key->dport = uh->dest;
		} else {
			return 0;
		}
		return 1;
	}

	if (proto == bpf_htons(ETH_P_IPV6)) {
		struct ipv6hdr *ip6h = ptr;
		void *nh = ip6h + 1;
		__u8 nexthdr;

		if ((void *)(ip6h + 1) > data_end)
			return 0;
		if (ip6h->version != 6)
			return 0;

		key->family = 6;
		key->saddr[0] = ip6h->saddr.in6_u.u6_addr32[0];
		key->saddr[1] = ip6h->saddr.in6_u.u6_addr32[1];
		key->saddr[2] = ip6h->saddr.in6_u.u6_addr32[2];
		key->saddr[3] = ip6h->saddr.in6_u.u6_addr32[3];
		key->daddr[0] = ip6h->daddr.in6_u.u6_addr32[0];
		key->daddr[1] = ip6h->daddr.in6_u.u6_addr32[1];
		key->daddr[2] = ip6h->daddr.in6_u.u6_addr32[2];
		key->daddr[3] = ip6h->daddr.in6_u.u6_addr32[3];
		/* DSCP is the upper 6 bits of the IPv6 traffic class. */
		l2->dscp = (((__u32)ip6h->priority << 2) |
			    (ip6h->flow_lbl[0] >> 6)) & 0x3f;
		l2->flags |= XR_FLOW_FLAG_IPV6;

		nexthdr = ip6h->nexthdr;
#pragma unroll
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

		key->proto = nexthdr;
		if (nexthdr == IPPROTO_TCP) {
			struct tcphdr *th = nh;

			if ((void *)(th + 1) > data_end)
				return 0;
			key->sport = th->source;
			key->dport = th->dest;
		} else if (nexthdr == IPPROTO_UDP) {
			struct udphdr *uh = nh;

			if ((void *)(uh + 1) > data_end)
				return 0;
			key->sport = uh->source;
			key->dport = uh->dest;
		} else {
			return 0;
		}
		return 1;
	}

	return 0;
}

SEC("classifier")
int xr1710g_flow_cls(struct __sk_buff *skb)
{
	struct xr_flow_key key = {};
	struct xr_l2_info l2 = {};

	if (!xr_parse_packet(skb, &key, &l2))
		return TC_ACT_OK;

	return xr_account(skb, &key, &l2);
}

char xr_flow_cls_license[] SEC("license") = "GPL";
