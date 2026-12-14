// SPDX-License-Identifier: GPL-2.0-only
/*
 * XR-23: tc-bpf elephant/mouse flow classifier for the AN7581 (XR1710G).
 *
 * Attached as a clsact direct-action filter, this program keeps a small
 * LRU-hashed 5-tuple table of per-flow byte counts:
 *
 *  - elephant flows (bytes > XR_FLOW_ELEPHANT_BYTES) get skb->mark set to
 *    XR_FLOW_MARK (a reserved high bit by default, so it cannot collide with
 *    the low fwmark values mwan3 and firewall4 use) so the PPE / flow-offload
 *    path can take them;
 *  - mouse / interactive flows are left entirely untouched, so CAKE or any
 *    software QoS path still sees them unmarked.
 *
 * skb->priority is not written unless the build defines XR_FLOW_SET_PRIORITY.
 * On the AN7581 the TX priority also selects the hardware TX QoS queue
 * (priority % 8, patches 915-02/992-27) and disables hash-based TX queue
 * sharding, so a fixed priority would pin every elephant flow to one queue.
 * The DSCP hint is therefore an explicit opt-in bench knob.
 *
 * Only plain IPv4 TCP/UDP is parsed.  ARP, IPv6, IP fragments and non-TCP /
 * non-UDP traffic are passed through without a lookup.  The table key is the
 * exact 5-tuple as seen on the wire, so the two directions of a connection
 * are accounted separately.
 *
 * The byte threshold, mark and DSCP are compile-time knobs (see the package
 * Makefile) because iproute2 tc attaches the object without a userspace map
 * loader; UCI only controls where and how the object is attached.
 */

#include <linux/bpf.h>
#include <linux/pkt_cls.h>
#include <linux/if_ether.h>
#include <linux/ip.h>
#include <linux/in.h>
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

#ifdef XR_FLOW_SET_PRIORITY
#ifndef XR_FLOW_DSCP
#define XR_FLOW_DSCP 8
#endif
#endif

/* UAPI <linux/ip.h> has no fragment-flag names; these are the IPv4
 * frag_off bit definitions from RFC 791. */
#define XR_IP_MF	0x2000
#define XR_IP_OFFSET	0x1fff

/* A 5-tuple key.  family/proto/pad keep the key word-aligned and leave room
 * for an IPv6 variant without changing the layout of the IPv4 fields. */
struct xr_flow_key {
	__u8 family;
	__u8 proto;
	__u8 pad[2];
	__be32 saddr;
	__be32 daddr;
	__be16 sport;
	__be16 dport;
};

struct xr_flow_stat {
	__u64 bytes;
	__u64 packets;
	__u64 last_seen_ns;
	__u8 promoted;
	__u8 pad[7];
};

struct {
	__uint(type, BPF_MAP_TYPE_LRU_HASH);
	__uint(max_entries, 16384);
	__type(key, struct xr_flow_key);
	__type(value, struct xr_flow_stat);
} xr_flow_stats SEC(".maps");

struct {
	__uint(type, BPF_MAP_TYPE_RINGBUF);
	__uint(max_entries, 64 * 1024);
} xr_flow_events SEC(".maps");

static __always_inline int xr_account(struct __sk_buff *skb,
				      const struct xr_flow_key *key)
{
	struct xr_flow_stat *stat;

	stat = bpf_map_lookup_elem(&xr_flow_stats, key);
	if (!stat) {
		struct xr_flow_stat fresh = {
			.bytes = skb->len,
			.packets = 1,
		};

		fresh.last_seen_ns = bpf_ktime_get_ns();
		bpf_map_update_elem(&xr_flow_stats, key, &fresh, BPF_ANY);
		/* The first packet of a flow cannot be classified yet. */
		return TC_ACT_OK;
	}

	__sync_fetch_and_add(&stat->bytes, skb->len);
	__sync_fetch_and_add(&stat->packets, 1);
	stat->last_seen_ns = bpf_ktime_get_ns();

	if (stat->bytes > XR_FLOW_ELEPHANT_BYTES) {
		skb->mark = XR_FLOW_MARK;
#ifdef XR_FLOW_SET_PRIORITY
		/* Opt-in only: on AN7581 this also picks the HW TX queue. */
		skb->priority = (XR_FLOW_DSCP & 0x3f) << 2;
#endif
		if (!stat->promoted) {
			struct xr_flow_event *evt;

			stat->promoted = 1;
			evt = bpf_ringbuf_reserve(&xr_flow_events,
						  sizeof(*evt), 0);
			if (evt) {
				evt->ts_ns = stat->last_seen_ns;
				evt->bytes = stat->bytes;
				evt->packets = stat->packets;
				evt->saddr = key->saddr;
				evt->daddr = key->daddr;
				evt->sport = key->sport;
				evt->dport = key->dport;
				evt->family = key->family;
				evt->proto = key->proto;
				evt->event_type = XR_FLOW_EVT_ELEPHANT;
				evt->pad = 0;
				bpf_ringbuf_submit(evt, 0);
			}
		}
	}

	return TC_ACT_OK;
}

SEC("classifier")
int xr1710g_flow_cls(struct __sk_buff *skb)
{
	void *data_end = (void *)(long)skb->data_end;
	void *data = (void *)(long)skb->data;
	struct xr_flow_key key = {};
	struct ethhdr *eth = data;
	struct iphdr *iph;
	__be16 sport;
	__be16 dport;

	if ((void *)(eth + 1) > data_end)
		return TC_ACT_OK;

	if (eth->h_proto != bpf_htons(ETH_P_IP))
		return TC_ACT_OK;

	iph = (void *)(eth + 1);
	if ((void *)(iph + 1) > data_end)
		return TC_ACT_OK;

	if (iph->version != 4 || iph->ihl != 5)
		return TC_ACT_OK;

	if (iph->frag_off & bpf_htons(XR_IP_MF | XR_IP_OFFSET))
		return TC_ACT_OK;

	if (iph->protocol == IPPROTO_TCP) {
		struct tcphdr *th = (void *)(iph + 1);

		if ((void *)(th + 1) > data_end)
			return TC_ACT_OK;
		sport = th->source;
		dport = th->dest;
	} else if (iph->protocol == IPPROTO_UDP) {
		struct udphdr *uh = (void *)(iph + 1);

		if ((void *)(uh + 1) > data_end)
			return TC_ACT_OK;
		sport = uh->source;
		dport = uh->dest;
	} else {
		return TC_ACT_OK;
	}

	key.family = 4;
	key.proto = iph->protocol;
	key.saddr = iph->saddr;
	key.daddr = iph->daddr;
	key.sport = sport;
	key.dport = dport;

	return xr_account(skb, &key);
}

char xr_flow_cls_license[] SEC("license") = "GPL";
