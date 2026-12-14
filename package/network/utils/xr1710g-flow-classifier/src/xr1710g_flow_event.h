/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _XR1710G_FLOW_EVENT_H
#define _XR1710G_FLOW_EVENT_H

#include <linux/types.h>

#define XR_FLOW_EVT_ELEPHANT	1

struct xr_flow_event {
	__u64 ts_ns;
	__u64 bytes;
	__u64 packets;
	__be32 saddr;
	__be32 daddr;
	__be16 sport;
	__be16 dport;
	__u8 family;
	__u8 proto;
	__u8 event_type;
	__u8 pad;
};

#endif /* _XR1710G_FLOW_EVENT_H */
