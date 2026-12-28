/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Shared fixed-point feature extraction, 6-class WRR4 mapping, hard guardrails,
 * and built-in default decision tree for XR1710G Wave 9 M4 Pre-PPE-Bind TC-BPF.
 *
 * Included by both xr1710g_flow_cls.bpf.c and host unit tests (test_flowsense.c)
 * so both execute identical pure-integer classification logic.
 */
#ifndef _XR1710G_MICROTREE_H
#define _XR1710G_MICROTREE_H

#include "xr1710g_flow_event.h"

#ifndef XR_INLINE
#define XR_INLINE static __inline__ __attribute__((always_inline))
#endif

struct xr_flow_feat_in {
	/* Field order mirrors struct xr_flow_stat from `bytes` onwards so the
	 * BPF snapshot is a single contiguous copy (no per-field tear risk). */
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

struct xr_cls_result {
	__u8 class_id;
	__u8 dscp;
	__u16 pad;
};

XR_INLINE __u8 xr_class_to_dscp(__u8 class_id)
{
	/* Packed 6-class DSCP table: [0]=46(0x2e), [1]=34(0x22), [2]=26(0x1a),
	 * [3]=18(0x12), [4]=0(0x00), [5]=8(0x08). Branchless & 3 BPF insns. */
	if (class_id >= XR_AIQOS_NUM_CLASSES)
		return XR_AIQOS_DSCP_DEFAULT;
	return (__u8)((0x0800121a222eULL >> ((__u32)class_id * 8U)) & 0x3fU);
}

/* Exact floor(sqrt(var)) for 16-bit packet length variance (0..65535^2), zero div */
XR_INLINE __u32 xr_isqrt_len_var(__u64 var)
{
	__u32 res = 0;
	int bit;

#if defined(__clang__)
#pragma clang loop unroll(disable)
#endif
	for (bit = 15; bit >= 0; bit--) {
		__u32 cand = res | (1U << bit);

		if ((__u64)cand * (__u64)cand <= var)
			res = cand;
	}
	return res;
}

XR_INLINE void xr_extract_features(const struct xr_flow_feat_in *in,
				   __s32 feat[XR_AIQOS_NUM_FEATURES])
{
	__u32 spkts = in->sample_packets ? in->sample_packets : 1U;
	__u64 len_mean = in->len_sum / spkts;
	__u64 mean_sq = in->len_sq_sum / spkts;
	__u64 mean2 = len_mean * len_mean;
	__u64 var = mean_sq > mean2 ? (mean_sq - mean2) : 0ULL;
	__u32 len_std = xr_isqrt_len_var(var);
	__u32 len_span = in->len_max > in->len_min ?
			 (in->len_max - in->len_min) : 0U;
	__u32 hist_sum = (__u32)in->len_hist[0] + (__u32)in->len_hist[1] +
			 (__u32)in->len_hist[2] + (__u32)in->len_hist[3];
	__u32 hden = hist_sum ? hist_sum : 1U;
	__u32 i;
	__u64 iat_mean_ns = 0;
	__u64 iat_mean_us = 0;
	__u64 iat_jitter_pm = 0;
	__u32 min_dir_pkts = in->fwd_packets < in->rev_packets ?
			     in->fwd_packets : in->rev_packets;
	__u32 max_dir_pkts = in->fwd_packets > in->rev_packets ?
			     in->fwd_packets : in->rev_packets;
	__u32 pkt_sym_pm = (min_dir_pkts * 1000U) /
			   (max_dir_pkts ? max_dir_pkts : 1U);
	__u64 tot_dir_bytes = in->fwd_bytes + in->rev_bytes;
	__u64 diff_bytes = in->fwd_bytes >= in->rev_bytes ?
			   (in->fwd_bytes - in->rev_bytes) :
			   (in->rev_bytes - in->fwd_bytes);
	__u64 byte_asym_pm = (diff_bytes * 1000ULL) /
			     (tot_dir_bytes ? tot_dir_bytes : 1ULL);

	if (spkts > 1U) {
		__u64 iat_cnt = spkts - 1U;
		__u64 iat_min = in->iat_min_ns == ~0ULL ? 0ULL : in->iat_min_ns;
		__u64 iat_span = in->iat_max_ns > iat_min ?
				 (in->iat_max_ns - iat_min) : 0ULL;
		__u64 iat_den;

		iat_mean_ns = in->iat_sum_ns / iat_cnt;
		iat_mean_us = iat_mean_ns / 1000ULL;
		if (in->iat_sum_ns > 0ULL && iat_mean_us == 0ULL)
			iat_mean_us = 1ULL;
		if (iat_mean_us > 0x7fffffffULL)
			iat_mean_us = 0x7fffffffULL;
		iat_den = iat_mean_ns ? iat_mean_ns : 1ULL;
		iat_jitter_pm = (iat_span * 1000ULL) / iat_den;
		if (iat_jitter_pm > 0x7fffffffULL)
			iat_jitter_pm = 0x7fffffffULL;
	}

	feat[XR_FEAT_PROTO] = (__s32)in->proto;
	feat[XR_FEAT_LEN_MEAN] = (__s32)len_mean;
	feat[XR_FEAT_LEN_STD] = (__s32)len_std;
	feat[XR_FEAT_LEN_MIN] = (__s32)in->len_min;
	feat[XR_FEAT_LEN_MAX] = (__s32)in->len_max;
	feat[XR_FEAT_LEN_SPAN] = (__s32)len_span;
#if defined(__clang__)
#pragma clang loop unroll(disable)
#endif
	for (i = 0; i < XR_FLOW_LEN_HIST_BINS; i++)
		feat[XR_FEAT_HIST_SMALL_PM + i] =
			(__s32)(((__u32)in->len_hist[i] * 1000U) / hden);
	feat[XR_FEAT_IAT_MEAN_US] = (__s32)iat_mean_us;
	feat[XR_FEAT_IAT_JITTER_PM] = (__s32)iat_jitter_pm;
	feat[XR_FEAT_PKT_SYM_PM] = (__s32)pkt_sym_pm;
	feat[XR_FEAT_BYTE_ASYM_PM] = (__s32)byte_asym_pm;
	feat[XR_FEAT_FIRST_PKT_LEN] = (__s32)in->first_pkt_len;
	{
		__s32 small_pm = feat[XR_FEAT_HIST_SMALL_PM];
		__s32 big_pm = feat[XR_FEAT_HIST_LARGE_PM] +
			       feat[XR_FEAT_HIST_MTU_PM];
		__s32 mn_pm = small_pm < big_pm ? small_pm : big_pm;
		__s32 bimodal = mn_pm * 2;

		if (bimodal > 1000)
			bimodal = 1000;
		feat[XR_FEAT_LEN_BIMODAL_PM] = bimodal;
	}
}

/*
 * Fast deterministic early-classification rules (can fire at packet 1..gate_pkts-1):
 *   - DNS (53) / NTP (123) / existing CS6 (48) -> InteractiveControl (1, AF41),
 *     but a first packet > 1024 B (GRO/LRO jumbo control) is demoted to
 *     InteractiveProxy (2, AF31) instead of entering SP Q6
 *   - Existing EF (46) -> RealtimeGamingVoip (0, EF), blocked if pkt_len > 400
 * All SP results remain subject to demote-only guardrail re-checks on subsequent
 * packets (xr_recheck_sp_guardrail).
 * Returns 1 if matched, 0 otherwise.
 */
XR_INLINE int xr_is_ctrl_rule(__u16 sport_host, __u16 dport_host, __u8 dscp_in)
{
	return (sport_host == 53U || dport_host == 53U ||
		sport_host == 123U || dport_host == 123U ||
		dscp_in == 48U) ? 1 : 0;
}

XR_INLINE int xr_check_deterministic_rule(__u8 proto, __u16 sport_host,
					  __u16 dport_host, __u8 dscp_in,
					  __u32 pkt_len,
					  struct xr_cls_result *res)
{
	(void)proto;

	if (xr_is_ctrl_rule(sport_host, dport_host, dscp_in)) {
		if (pkt_len > 1024U) {
			res->class_id = XR_AIQOS_CLS_PROXY;
			res->dscp = XR_AIQOS_DSCP_PROXY;
		} else {
			res->class_id = XR_AIQOS_CLS_CONTROL;
			res->dscp = XR_AIQOS_DSCP_CONTROL;
		}
		return 1;
	}
	if (dscp_in == 46U) {
		/* Never promote large TCP or UDP (e.g. spoofed QUIC/bulk) into SP Q7 */
		if (pkt_len > 400U) {
			res->class_id = XR_AIQOS_CLS_PROXY;
			res->dscp = XR_AIQOS_DSCP_PROXY;
		} else {
			res->class_id = XR_AIQOS_CLS_REALTIME;
			res->dscp = XR_AIQOS_DSCP_REALTIME;
		}
		return 1;
	}
	return 0;
}

/*
 * Demote-only runtime guardrail for already-classified SP flows (class 0 or 1)
 * and non-DNS/NTP EF (dscp == 46) flows that entered PROXY (class 2) via a
 * >400 B first packet.
 * Runs inside bpf_spin_lock (zero BPF helpers) on EVERY packet (both inside
 * and outside the 16-packet sampling window):
 *   - class 0 (REALTIME): demotes large UDP (>512 B or >=400‰ large/MTU) to
 *     PROXY (symmetric) or VIDEO (asymmetric); demotes >400 B or >1,000 pps
 *     (iat_sum_ns > 0 && iat_sum_ns < 1,000,000 * (spkts - 1)) to PROXY.
 *   - class 1 (CONTROL): demotes >1024 B or >32 KiB to PROXY.
 *   - class 2 (PROXY, invoked only when dscp == 46 && !xr_is_ctrl_rule(...)):
 *     demotes asymmetric large UDP (>512 B or >=400‰ large/MTU) to VIDEO (class 3).
 */
XR_INLINE void xr_recheck_sp_guardrail(__u8 proto, __u64 len_sum,
				       __u32 sample_packets, __u64 iat_sum_ns,
				       const __u16 len_hist[XR_FLOW_LEN_HIST_BINS],
				       __u32 fwd_packets, __u32 rev_packets,
				       __u64 bytes, __u32 pkt_len,
				       __u8 *cls_id, __u8 *cls_dscp)
{
	if (*cls_id == XR_AIQOS_CLS_REALTIME) {
		__u32 spkts = sample_packets ? sample_packets : 1U;
		__u32 lm = (__u32)len_hist[2] + (__u32)len_hist[3];

		/* Zero-division exact equivalents of >=400pm, >=500pm, len_mean>400 */
		if (proto == 17U && (lm * 5U >= spkts * 2U || pkt_len > 512U)) {
			__u32 mn = fwd_packets < rev_packets ?
				   fwd_packets : rev_packets;
			__u32 mx = fwd_packets > rev_packets ?
				   fwd_packets : rev_packets;

			if (mx > 0U && mn * 2U >= mx) {
				*cls_id = XR_AIQOS_CLS_PROXY;
				*cls_dscp = XR_AIQOS_DSCP_PROXY;
			} else {
				*cls_id = XR_AIQOS_CLS_VIDEO;
				*cls_dscp = XR_AIQOS_DSCP_VIDEO;
			}
		} else if (pkt_len > 400U || len_sum >= 401ULL * spkts ||
			   (spkts > 1U && iat_sum_ns > 0ULL &&
			    iat_sum_ns < 1000000ULL * (__u64)(spkts - 1U))) {
			/* Sampled packet rate > 1,000 pps, not cumulative bytes,
			 * so long-lived low-rate VoIP/gaming stays Q7 SP. */
			*cls_id = XR_AIQOS_CLS_PROXY;
			*cls_dscp = XR_AIQOS_DSCP_PROXY;
		}
	} else if (*cls_id == XR_AIQOS_CLS_CONTROL) {
		if (pkt_len > 1024U || bytes > 32768ULL) {
			*cls_id = XR_AIQOS_CLS_PROXY;
			*cls_dscp = XR_AIQOS_DSCP_PROXY;
		}
	} else if (*cls_id == XR_AIQOS_CLS_PROXY) {
		/* EF (dscp=46) flows that entered PROXY via pkt1 >400B still
		 * apply asymmetric large-UDP -> VIDEO demotion once multi-packet
		 * directionality is observed (1:1 with Rust micro_ml.rs). */
		__u32 spkts = sample_packets ? sample_packets : 1U;
		__u32 lm = (__u32)len_hist[2] + (__u32)len_hist[3];

		if (proto == 17U && (lm * 5U >= spkts * 2U || pkt_len > 512U)) {
			__u32 mn = fwd_packets < rev_packets ?
				   fwd_packets : rev_packets;
			__u32 mx = fwd_packets > rev_packets ?
				   fwd_packets : rev_packets;

			if (!(mx > 0U && mn * 2U >= mx)) {
				*cls_id = XR_AIQOS_CLS_VIDEO;
				*cls_dscp = XR_AIQOS_DSCP_VIDEO;
			}
		}
	}
}

/*
 * Pure helper for userspace xr_flow_stats HASH GC: returns 1 if an entry is
 * older than idle_ns on the CLOCK_MONOTONIC domain (tolerant of minor jitter).
 */
XR_INLINE int xr_flow_stat_should_gc(__u64 now_ns, __u64 last_seen_ns,
				     __u64 idle_ns)
{
	if (last_seen_ns == 0ULL || now_ns <= last_seen_ns)
		return 0;
	return (now_ns - last_seen_ns) >= idle_ns ? 1 : 0;
}

#ifndef __bpf__
/*
 * Generic bounded HASH GC sweep engine shared by xr1710g_flowsense_ringbuf.c
 * (real libbpf BPF_F_LOCK callbacks) and host unit tests (mock table).
 * Always advances get_next_key() BEFORE delete_key() so BPF hash iteration
 * never restarts mid-sweep, and tightens cur_idle_ns to base/4 when >75% full.
 */
struct xr_gc_ops {
	int (*get_next_key)(void *ctx, const void *cur_key, void *next_key);
	int (*lookup_last_seen)(void *ctx, const void *key, __u64 *last_seen_ns);
	int (*delete_key)(void *ctx, const void *key);
	void (*copy_key)(void *dst, const void *src, __u32 key_size);
};

XR_INLINE __u32 xr_gc_run_sweep(const struct xr_gc_ops *ops, void *ctx,
				void *cur_key, void *next_key,
				__u32 key_size, __u32 max_entries,
				__u64 now_ns, __u64 base_idle_ns,
				__u64 *cur_idle_ns)
{
	__u32 steps = 0, active = 0, deleted = 0;
	__u32 max_steps = max_entries ? max_entries * 2U : 32768U;
	int have_cur;

	if (!ops || !cur_idle_ns || now_ns == 0ULL)
		return 0;

	have_cur = (ops->get_next_key(ctx, NULL, cur_key) == 0);
	while (have_cur && steps < max_steps) {
		int have_next;
		__u64 last_seen_ns = 0;

		steps++;
		have_next = (ops->get_next_key(ctx, cur_key, next_key) == 0);

		if (ops->lookup_last_seen(ctx, cur_key, &last_seen_ns) == 0) {
			if (xr_flow_stat_should_gc(now_ns, last_seen_ns,
						   *cur_idle_ns)) {
				if (ops->delete_key(ctx, cur_key) == 0)
					deleted++;
			} else {
				active++;
			}
		}

		if (have_next)
			ops->copy_key(cur_key, next_key, key_size);
		have_cur = have_next;
	}

	if (max_entries && active > (max_entries * 3U) / 4U) {
		__u64 tight = base_idle_ns / 4ULL;

		*cur_idle_ns = tight ? tight : 1000000000ULL;
	} else {
		*cur_idle_ns = base_idle_ns;
	}
	return deleted;
}
#endif

/*
 * Hard safety guardrails enforced after both loaded model trees and built-in
 * default rules:
 *   1. QUIC anti-false-positive: UDP && (hist_mtu_pm + hist_large_pm >= 400)
 *      is FORBIDDEN from class 0 (RealtimeGamingVoip / Q7 SP).
 *   2. High-rate Realtime protection: class 0 with len_mean > 400 or sampled
 *      packet rate > 1,000 pps (iat_mean_us < 1000) is auto-demoted to class 2
 *      (InteractiveProxy / Q3 WRR). Cumulative flow bytes are never used, so
 *      long-lived low-rate VoIP/gaming flows are not permanently demoted.
 *   3. High-byte Control protection: class 1 with bytes > 32768 is demoted to
 *      class 2 (InteractiveProxy / Q3 WRR).
 *   4. Always clamp class_id to 0..5 and align DSCP to canonical 6-class table.
 */
XR_INLINE void xr_apply_guardrails(const __s32 feat[XR_AIQOS_NUM_FEATURES],
				   __u64 bytes, struct xr_cls_result *res)
{
	__s32 proto = feat[XR_FEAT_PROTO];
	__s32 len_mean = feat[XR_FEAT_LEN_MEAN];
	__s32 large_mtu_pm = feat[XR_FEAT_HIST_LARGE_PM] +
			     feat[XR_FEAT_HIST_MTU_PM];
	__s32 pkt_sym_pm = feat[XR_FEAT_PKT_SYM_PM];

	if (res->class_id >= XR_AIQOS_NUM_CLASSES)
		res->class_id = XR_AIQOS_CLS_DEFAULT;

	if (res->class_id == XR_AIQOS_CLS_REALTIME) {
		if (proto == 17 && large_mtu_pm >= 400) {
			res->class_id = pkt_sym_pm >= 500 ?
					XR_AIQOS_CLS_PROXY : XR_AIQOS_CLS_VIDEO;
		} else if (len_mean > 400 ||
			   (feat[XR_FEAT_IAT_MEAN_US] > 0 &&
			    feat[XR_FEAT_IAT_MEAN_US] < 1000)) {
			res->class_id = XR_AIQOS_CLS_PROXY;
		}
	} else if (res->class_id == XR_AIQOS_CLS_CONTROL) {
		if (bytes > 32768ULL)
			res->class_id = XR_AIQOS_CLS_PROXY;
	}

	res->dscp = xr_class_to_dscp(res->class_id);
}

/*
 * Built-in safe default rule tree V2 (used when xr_model_nodes is all-zero).
 * Strictly honors the 6-class WRR4 mapping (Proxy/Video stay in WRR Q3/Q2,
 * never SP Q4..Q7) and mirrors Rust `micro_ml::default_rule_classify()` 1:1.
 */
XR_INLINE void xr_default_rule_classify_raw(const __s32 feat[XR_AIQOS_NUM_FEATURES],
					    __u16 sport_host, __u16 dport_host,
					    struct xr_cls_result *res)
{
	__s32 proto = feat[XR_FEAT_PROTO];
	__s32 len_mean = feat[XR_FEAT_LEN_MEAN];
	__s32 h_large = feat[XR_FEAT_HIST_LARGE_PM];
	__s32 h_mtu = feat[XR_FEAT_HIST_MTU_PM];
	__s32 large_mtu_pm = h_large + h_mtu;
	__s32 iat_us = feat[XR_FEAT_IAT_MEAN_US];
	__s32 iat_jitter = feat[XR_FEAT_IAT_JITTER_PM];
	__s32 pkt_sym = feat[XR_FEAT_PKT_SYM_PM];
	__s32 byte_asym = feat[XR_FEAT_BYTE_ASYM_PM];

	/* 1. Small-packet symmetric steady low-jitter UDP -> RealtimeGamingVoip (Q7 SP) */
	if (proto == 17 && len_mean <= 250 && large_mtu_pm < 400 &&
	    pkt_sym >= 400 && iat_us >= 2000 && iat_us <= 100000 &&
	    iat_jitter <= 1500) {
		res->class_id = XR_AIQOS_CLS_REALTIME;
	}
	/* 2. Small interactive TCP (SSH 22 / RDP 3389 / control / handshake) -> Q6 SP
	 *    (bytes > 32 KiB is auto-demoted to Proxy Q3 WRR in xr_apply_guardrails). */
	else if (proto == 6 &&
		 ((len_mean <= 200 && feat[XR_FEAT_LEN_SPAN] <= 450) ||
		  ((sport_host == 22U || dport_host == 22U ||
		    sport_host == 3389U || dport_host == 3389U) &&
		   len_mean <= 300))) {
		res->class_id = XR_AIQOS_CLS_CONTROL;
	}
	/* 3. High-rate full-load QUIC/HTTP3 bulk download or PT UDP -> BulkElephant (Q0 WRR) */
	else if (proto == 17 && h_mtu >= 700 && byte_asym >= 750 &&
		 pkt_sym <= 350 && iat_us > 0 && iat_us <= 800) {
		res->class_id = XR_AIQOS_CLS_BULK;
	}
	/* 4. Interactive proxy / cloud gaming / WebRTC video conf -> Q3 WRR (never SP) */
	else if ((proto == 17 && len_mean > 250 && len_mean <= 950 &&
		  pkt_sym >= 350) ||
		 (proto == 17 && len_mean > 250 && iat_jitter <= 800 &&
		  iat_us >= 4000 && pkt_sym >= 250) ||
		 (proto == 6 && len_mean > 200 && len_mean <= 700 &&
		  pkt_sym >= 500)) {
		res->class_id = XR_AIQOS_CLS_PROXY;
	}
	/* 5. Streaming video / QUIC video -> Q2 WRR (prevents bulk misclassification) */
	else if ((proto == 17 && large_mtu_pm >= 400) ||
		 (proto == 6 && len_mean > 700 && len_mean < 1100 &&
		  byte_asym >= 500)) {
		res->class_id = XR_AIQOS_CLS_VIDEO;
	}
	/* 6. Sustained bulk elephant AFTER proxy/video so high-MTU asymmetric
	 *    QUIC video / cloud gaming is not misclassified as bulk. */
	else if ((h_mtu >= 600 && byte_asym >= 700) ||
		 (len_mean >= 1100 && pkt_sym <= 400 && byte_asym >= 650)) {
		res->class_id = XR_AIQOS_CLS_BULK;
	}
	/* 7. Default mixed baseline -> Q1 WRR */
	else {
		res->class_id = XR_AIQOS_CLS_DEFAULT;
	}
}

XR_INLINE void xr_default_rule_classify(const __s32 feat[XR_AIQOS_NUM_FEATURES],
					__u16 sport_host, __u16 dport_host,
					__u64 bytes,
					struct xr_cls_result *res)
{
	xr_default_rule_classify_raw(feat, sport_host, dport_host, res);
	xr_apply_guardrails(feat, bytes, res);
}

/*
 * Check whether the delay-gate watchdog heartbeat is alive.
 * Returns 1 if gate is active and heartbeat is fresh; 0 for fail-open.
 */
XR_INLINE int xr_gate_is_active(const struct xr_aiqos_cfg *cfg, __u64 now_ns)
{
	__u64 wd_ms;
	__u64 wd_ns;

	if (!(cfg->flags & XR_AIQOS_FLAG_ENABLE_GATE))
		return 0;
	if (cfg->heartbeat_ns == 0ULL)
		return 0;

	wd_ms = cfg->watchdog_ms ? cfg->watchdog_ms : XR_AIQOS_DEFAULT_WATCHDOG_MS;
	wd_ns = wd_ms * 1000000ULL;

	/* Tolerate minor cross-CPU monotonic jitter where heartbeat_ns > now_ns */
	if (now_ns <= cfg->heartbeat_ns)
		return 1;
	return (now_ns - cfg->heartbeat_ns) <= wd_ns ? 1 : 0;
}

/*
 * Apply per-host action overrides (demote_to_bulk / max_dscp cap).
 * max_dscp == 0 means no DSCP cap.
 */
XR_INLINE void xr_apply_host_action(const struct xr_host_action *act,
				    struct xr_cls_result *res)
{
	if (!act)
		return;
	if (act->flags & XR_HOST_FLAG_DEMOTE_TO_BULK) {
		res->class_id = XR_AIQOS_CLS_BULK;
		res->dscp = XR_AIQOS_DSCP_BULK;
		return;
	}
	if (act->max_dscp > 0U && act->max_dscp <= 63U &&
	    res->dscp > act->max_dscp) {
		res->dscp = act->max_dscp;
	}
}

/*
 * Compute new IPv4 TOS byte from old TOS and target DSCP, strictly preserving
 * the lower 2 ECN bits.
 */
XR_INLINE __u8 xr_ipv4_tos_with_dscp(__u8 old_tos, __u8 new_dscp)
{
	return (__u8)((old_tos & 0x03U) | ((new_dscp & 0x3fU) << 2));
}

/*
 * Compute new IPv6 first 2 header bytes from old bytes and target DSCP,
 * strictly preserving version (b0[7:4]), 2-bit ECN (b1[5:4]), and upper 4
 * bits of flow label (b1[3:0]).
 */
XR_INLINE void xr_ipv6_tc_with_dscp(__u8 old_b0, __u8 old_b1, __u8 new_dscp,
				    __u8 *new_b0, __u8 *new_b1)
{
	__u8 d = new_dscp & 0x3fU;

	*new_b0 = (__u8)((old_b0 & 0xf0U) | ((d >> 2) & 0x0fU));
	*new_b1 = (__u8)(((d & 0x03U) << 6) | (old_b1 & 0x3fU));
}

/*
 * Evaluate an 8-tree (depth <= 3) fixed-point ensemble stored in an array of
 * 64 xr_tree_node entries.  Used directly in host unit tests; BPF uses the
 * identical traversal via bpf_map_lookup_elem on xr_model_nodes.
 */
XR_INLINE int xr_eval_model_array(const struct xr_tree_node nodes[XR_AIQOS_MAX_MODEL_NODES],
				  const __s32 feat[XR_AIQOS_NUM_FEATURES],
				  __u64 bytes,
				  struct xr_cls_result *res)
{
	__u32 votes[XR_AIQOS_NUM_CLASSES] = { 0, 0, 0, 0, 0, 0 };
	__u32 t, d, best_cls = XR_AIQOS_CLS_DEFAULT, best_score = 0;
	int any_tree = 0;

	if (!nodes[0].is_leaf && !nodes[0].left_idx && !nodes[0].right_idx &&
	    !nodes[0].threshold && !nodes[0].confidence_pm)
		return 0;

	for (t = 0; t < XR_AIQOS_NUM_TREES; t++) {
		__u32 cur = 0;

		for (d = 0; d < 4; d++) {
			const struct xr_tree_node *n =
				&nodes[t * XR_AIQOS_NODES_PER_TREE + (cur & 7U)];
			__u8 fidx;
			__s32 fval;

			if (!n->is_leaf && !n->left_idx && !n->right_idx &&
			    !n->threshold && !n->confidence_pm)
				break;

			if (n->is_leaf || d == 3) {
				__u8 c = n->leaf_class < XR_AIQOS_NUM_CLASSES ?
					 n->leaf_class : XR_AIQOS_CLS_DEFAULT;
				__u32 w = n->confidence_pm ? n->confidence_pm : 1U;

				votes[c] += w;
				any_tree = 1;
				break;
			}

			fidx = n->feat_idx < XR_AIQOS_NUM_FEATURES ? n->feat_idx : 0U;
			fval = feat[fidx];
			cur = (fval <= n->threshold) ? n->left_idx : n->right_idx;
		}
	}

	if (!any_tree)
		return 0;

	for (t = 0; t < XR_AIQOS_NUM_CLASSES; t++) {
		if (votes[t] > best_score) {
			best_score = votes[t];
			best_cls = t;
		}
	}

	res->class_id = (__u8)best_cls;
	xr_apply_guardrails(feat, bytes, res);
	return 1;
}

XR_INLINE __u32 xr_be32_to_host(__be32 v)
{
#if defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__
	return (__u32)v;
#else
	return __builtin_bswap32((__u32)v);
#endif
}

/*
 * Determine whether an IPv4/IPv6 address belongs to the router's LAN subnet.
 *
 * Precedence:
 *   1. Explicit LAN subnet pushed into xr_aiqos_cfg by userspace (supports
 *      custom / non-RFC1918 IPv4 LANs and GUA IPv6 /64 prefixes).
 *   2. Safe fallback when unset (0): RFC1918 + RFC6598 CGNAT + RFC3927 LL for
 *      IPv4; ULA (fc00::/7) + link-local (fe80::/10) for IPv6.
 */
XR_INLINE int xr_is_lan_host(const struct xr_aiqos_cfg *cfg,
				    __u8 family, const __be32 addr[4])
{
	if (family == 4U || family == XR_AF_INET) {
		__u32 ip;

		if (cfg && cfg->lan_mask != 0U) {
			return ((addr[0] & cfg->lan_mask) ==
				(cfg->lan_net & cfg->lan_mask)) ? 1 : 0;
		}
		ip = xr_be32_to_host(addr[0]);
		if ((ip & 0xFF000000U) == 0x0A000000U) /* 10.0.0.0/8 */
			return 1;
		if ((ip & 0xFFF00000U) == 0xAC100000U) /* 172.16.0.0/12 */
			return 1;
		if ((ip & 0xFFFF0000U) == 0xC0A80000U) /* 192.168.0.0/16 */
			return 1;
		if ((ip & 0xFFC00000U) == 0x64400000U) /* 100.64.0.0/10 */
			return 1;
		if ((ip & 0xFFFF0000U) == 0xA9FE0000U) /* 169.254.0.0/16 */
			return 1;
		return 0;
	}

	if (family == 6U || family == XR_AF_INET6) {
		__u32 w0 = xr_be32_to_host(addr[0]);

		if (cfg && cfg->lan_v6_prefix_len > 0U &&
		    cfg->lan_v6_prefix_len <= 64U) {
			__u64 a64 = ((__u64)w0 << 32) |
				    (__u64)xr_be32_to_host(addr[1]);
			__u64 p64 = ((__u64)xr_be32_to_host(cfg->lan_v6_prefix[0]) << 32) |
				    (__u64)xr_be32_to_host(cfg->lan_v6_prefix[1]);
			__u64 mask;

			/* Constant-mask fast paths for standard IPv6 prefix lengths
			 * avoid variable shifts in BPF verifier range analysis. */
			switch (cfg->lan_v6_prefix_len) {
			case 64U: mask = ~0ULL; break;
			case 60U: mask = 0xFFFFFFFFFFFFFFF0ULL; break;
			case 56U: mask = 0xFFFFFFFFFFFFFF00ULL; break;
			case 48U: mask = 0xFFFFFFFFFFFF0000ULL; break;
			case 32U: mask = 0xFFFFFFFF00000000ULL; break;
			default:
				mask = ~0ULL << ((64U - cfg->lan_v6_prefix_len) & 63U);
				break;
			}
			if ((a64 & mask) == (p64 & mask))
				return 1;
		}
		/* ULA fc00::/7 or Link-Local fe80::/10 */
		if ((w0 & 0xFE000000U) == 0xFC000000U)
			return 1;
		if ((w0 & 0xFFC00000U) == 0xFE800000U)
			return 1;
		return 0;
	}

	return 0;
}

XR_INLINE int xr_is_well_known_server_port(__u16 port_host)
{
	return (port_host == 53U || port_host == 80U || port_host == 123U ||
		port_host == 443U || port_host == 8080U || port_host == 8443U);
}

/*
 * Select the LAN-side host IP without using bare `ingress_ifindex != ifindex`.
 * Order:
 *   1. Explicit LAN subnet / RFC1918 / ULA match on saddr or daddr;
 *   2. If neither matches (e.g. public/GUA LAN without configured prefix),
 *      use client->server port direction hint (ephemeral >= 1024 to well-known);
 *   3. Otherwise return 0 (host_valid = 0) so WAN peers are never misattributed
 *      as LAN hosts in xr_host_stats_map or xr_host_chan_map.
 */
XR_INLINE int xr_select_lan_host_ip(const struct xr_aiqos_cfg *cfg,
				    __u8 family,
				    const __be32 saddr[4],
				    const __be32 daddr[4],
				    __u16 sport_host,
				    __u16 dport_host,
				    __be32 out_ip[4])
{
	const __be32 *picked = 0;

	if (xr_is_lan_host(cfg, family, saddr)) {
		picked = saddr;
	} else if (xr_is_lan_host(cfg, family, daddr)) {
		picked = daddr;
	} else if (xr_is_well_known_server_port(dport_host) && sport_host >= 1024U) {
		picked = saddr;
	} else if (xr_is_well_known_server_port(sport_host) && dport_host >= 1024U) {
		picked = daddr;
	} else {
		return 0;
	}

	out_ip[0] = picked[0];
	out_ip[1] = picked[1];
	out_ip[2] = picked[2];
	out_ip[3] = picked[3];
	return 1;
}

/*
 * Pure gate-release predicate shared by TC-BPF and host tests:
 *  - When ENABLE_GATE is off or watchdog expired (fail-open), release READY.
 *  - When ENABLE_GATE is active (both live and dry_run), release READY only
 *    after the flow is classified AND has reached `gate_pkts` packets so
 *    EARLY_16 sampling is never truncated (including deterministic flows).
 */
XR_INLINE int xr_should_set_ready_mark(__u32 flags, int gate_active,
				       __u8 classified, __u64 total_packets,
				       __u32 gate_pkts)
{
	if (!(flags & XR_AIQOS_FLAG_ENABLE_GATE))
		return 1;
	if (!gate_active)
		return 1;
	return (classified != 0U && total_packets >= (__u64)gate_pkts) ? 1 : 0;
}

/*
 * Pack L2 isolation fields into struct xr_flow_key:
 *  - Masks VLAN TCI to 12-bit VID (& 0x0FFF) so PCP/DEI asymmetry never
 *    splits a bidirectional flow across two hash entries.
 *  - Supports single VLAN (including hardware-stripped skb->vlan_tci) and
 *    QinQ (outer + inner VID) plus PPPoE session ID.
 */
XR_INLINE void xr_pack_l2_flow_key(__u8 vlan_count,
				   const __u16 vlan_tci[2],
				   __u16 pppoe_sid,
				   __u16 *out_vlan_tci,
				   __u16 *out_inner_vlan_tci,
				   __u16 *out_pppoe_sid,
				   __u16 *out_l2_pad)
{
	*out_vlan_tci = vlan_count >= 1U ? (vlan_tci[0] & 0x0FFFU) : 0U;
	*out_inner_vlan_tci = vlan_count >= 2U ? (vlan_tci[1] & 0x0FFFU) : 0U;
	*out_pppoe_sid = pppoe_sid;
	*out_l2_pad = 0U;
}

#ifndef __bpf__
/*
 * Complete C kernel classification pipeline helper for differential testing
 * against Rust `micro_ml::predict_forest()`:
 *   1. Runs `xr_check_deterministic_rule()` on packet 1 (`first_pkt_len`).
 *   2. If matched, applies `xr_recheck_sp_guardrail()` on multi-packet stats
 *      when `class_id <= CONTROL` OR `(dscp_in == 46 && class_id == PROXY)`,
 *      matching `xr1710g_flow_cls.bpf.c` 1:1.
 *   3. Otherwise evaluates `xr_eval_model_array()` with hard guardrails.
 */
XR_INLINE int xr_eval_flow_pipeline(
	const struct xr_tree_node nodes[XR_AIQOS_MAX_MODEL_NODES],
	__u8 proto, __u16 sport_host, __u16 dport_host, __u8 dscp_in,
	__u32 first_pkt_len, __u32 eff_len_max, __u64 len_sum,
	__u32 sample_packets, __u64 iat_sum_ns,
	const __u16 len_hist[XR_FLOW_LEN_HIST_BINS],
	__u32 fwd_packets, __u32 rev_packets, __u64 total_bytes,
	const __s32 feat[XR_AIQOS_NUM_FEATURES],
	struct xr_cls_result *res)
{
	if (xr_check_deterministic_rule(proto, sport_host, dport_host,
					dscp_in, first_pkt_len, res)) {
		if (res->class_id <= XR_AIQOS_CLS_CONTROL ||
		    (dscp_in == 46U &&
		     !xr_is_ctrl_rule(sport_host, dport_host, dscp_in) &&
		     res->class_id == XR_AIQOS_CLS_PROXY)) {
			xr_recheck_sp_guardrail(proto, len_sum, sample_packets,
						iat_sum_ns, len_hist,
						fwd_packets, rev_packets,
						total_bytes, eff_len_max,
						&res->class_id, &res->dscp);
		}
		return 1;
	}
	return xr_eval_model_array(nodes, feat, total_bytes, res);
}

/*
 * Wave 2 (W2-T10 / CANON-032 + SUPER-09): Pure-integer anomaly fingerprint
 * classifier & PPE 16K independent aging waterline immune-wall policy.
 *
 * Strictly userspace (#ifndef __bpf__) so xr1710g_flow_cls.bpf.c retains
 * identical BPF verifier complexity, stack footprint, and 6-class WRR4 logic.
 * Zero floating point, zero XDP/XSKMAP, 100% Fail-Open on userspace exit.
 */
#define XR_ANOM_NONE			0U
#define XR_ANOM_SYN_FLOOD		1U
#define XR_ANOM_UDP_AMP_STORM		2U
#define XR_ANOM_SMALL_PKT_FLOOD		3U

/* Aligned 1:1 with W1-T08 (996-18) AIROHA_PPE_WATERLINE_* thresholds */
#define XR_PPE_WATERLINE_OK		0U	/* util < 800 permille  */
#define XR_PPE_WATERLINE_WARN		1U	/* 800..899 permille    */
#define XR_PPE_WATERLINE_CRIT		2U	/* >= 900 permille      */
#define XR_PPE_WATERLINE_WARN_PM	800U
#define XR_PPE_WATERLINE_CRIT_PM	900U

/* Hard cap: 256 entries (< 1.6% of 16,384 SRAM FoE) */
#define XR_IMMUNE_MAX_BLACKHOLE_ENTRIES	256U
#define XR_IMMUNE_WARN_BLACKHOLE_CAP	64U

#define XR_IMMUNE_ACT_NONE			0U
#define XR_IMMUNE_ACT_LOG_ONLY			1U
#define XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE	2U

struct xr_anomaly_verdict {
	__u8 kind;
	__u8 confidence_pct;
	__u16 pad;
	__u32 len_mean;
	__u32 iat_mean_us;
};

XR_INLINE const char *xr_anomaly_kind_name(__u8 kind)
{
	switch (kind) {
	case XR_ANOM_SYN_FLOOD:
		return "syn_flood";
	case XR_ANOM_UDP_AMP_STORM:
		return "udp_amp";
	case XR_ANOM_SMALL_PKT_FLOOD:
		return "small_pkt_flood";
	case XR_ANOM_NONE:
	default:
		return "none";
	}
}

XR_INLINE __u8 xr_detect_anomaly_fingerprint(const struct xr_flow_event *evt,
					     struct xr_anomaly_verdict *out)
{
	__u64 spkts_u64;
	__u32 spkts;
	__u64 len_mean_u64;
	__u32 len_mean;
	__u64 iat_mean_us_u64 = 0ULL;
	__u32 iat_mean_us = 0U;

	if (!out)
		return XR_ANOM_NONE;
	out->kind = XR_ANOM_NONE;
	out->confidence_pct = 0U;
	out->pad = 0U;
	out->len_mean = 0U;
	out->iat_mean_us = 0U;

	if (!evt)
		return XR_ANOM_NONE;

	spkts_u64 = evt->sample_packets ? (__u64)evt->sample_packets :
					  evt->packets;
	if (spkts_u64 == 0ULL)
		return XR_ANOM_NONE;
	spkts = spkts_u64 > 0xFFFFFFFFULL ? 0xFFFFFFFFU : (__u32)spkts_u64;

	len_mean_u64 = evt->len_sum / (__u64)spkts;
	len_mean = len_mean_u64 > 0xFFFFFFFFULL ? 0xFFFFFFFFU :
						  (__u32)len_mean_u64;
	if (spkts > 1U) {
		__u64 iat_mean_ns = evt->iat_sum_ns / (__u64)(spkts - 1U);

		iat_mean_us_u64 = iat_mean_ns / 1000ULL;
		if (evt->iat_sum_ns > 0ULL && iat_mean_us_u64 == 0ULL)
			iat_mean_us_u64 = 1ULL;
		iat_mean_us = iat_mean_us_u64 > 0xFFFFFFFFULL ?
			      0xFFFFFFFFU : (__u32)iat_mean_us_u64;
	}

	out->len_mean = len_mean;
	out->iat_mean_us = iat_mean_us;

	/*
	 * Anti-false-positive hard guardrails:
	 *   - Any bidirectional flow (rev_packets > 0) is never flagged
	 *     (protects VoIP, gaming, TCP bulk with ACKs, normal DNS/NTP).
	 *   - Low-packet unidirectional bursts (fwd_packets < 8), zero mean
	 *     length (len_mean == 0), or missing IAT (iat_mean_us == 0) are
	 *     never flagged.
	 *   - Note: struct xr_flow_event is ABI-frozen (no TCP flags field),
	 *     so SYN_FLOOD is a pure-integer length + IAT heuristic.
	 */
	if (evt->rev_packets > 0U || evt->fwd_packets < 8U ||
	    len_mean == 0U || iat_mean_us == 0U)
		return XR_ANOM_NONE;

	if (evt->proto == 6U && len_mean <= 80U && iat_mean_us <= 2000U) {
		out->kind = XR_ANOM_SYN_FLOOD;
		out->confidence_pct = 92U;
		return XR_ANOM_SYN_FLOOD;
	}

	if (evt->proto == 17U && len_mean >= 512U && iat_mean_us <= 5000U) {
		out->kind = XR_ANOM_UDP_AMP_STORM;
		out->confidence_pct = 90U;
		return XR_ANOM_UDP_AMP_STORM;
	}

	if (evt->fwd_packets >= 12U && len_mean <= 128U && iat_mean_us <= 500U) {
		out->kind = XR_ANOM_SMALL_PKT_FLOOD;
		out->confidence_pct = 88U;
		return XR_ANOM_SMALL_PKT_FLOOD;
	}

	return XR_ANOM_NONE;
}

XR_INLINE __u8 xr_ppe_waterline_state(__u32 ppe_sram_util_permille)
{
	if (ppe_sram_util_permille >= XR_PPE_WATERLINE_CRIT_PM)
		return XR_PPE_WATERLINE_CRIT;
	if (ppe_sram_util_permille >= XR_PPE_WATERLINE_WARN_PM)
		return XR_PPE_WATERLINE_WARN;
	return XR_PPE_WATERLINE_OK;
}

XR_INLINE __u8 xr_immune_wall_decide(const struct xr_anomaly_verdict *anom,
				     __u32 ppe_sram_util_permille,
				     __u32 active_blackholes,
				     __u32 max_blackholes)
{
	__u8 waterline;

	if (!anom || anom->kind == XR_ANOM_NONE)
		return XR_IMMUNE_ACT_NONE;

	if (max_blackholes == 0U)
		return XR_IMMUNE_ACT_LOG_ONLY;

	waterline = xr_ppe_waterline_state(ppe_sram_util_permille);
	if (waterline == XR_PPE_WATERLINE_CRIT)
		return XR_IMMUNE_ACT_LOG_ONLY;

	if (waterline == XR_PPE_WATERLINE_WARN) {
		__u32 warn_cap = max_blackholes / 4U;

		if (warn_cap > XR_IMMUNE_WARN_BLACKHOLE_CAP)
			warn_cap = XR_IMMUNE_WARN_BLACKHOLE_CAP;
		return active_blackholes < warn_cap ?
		       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE :
		       XR_IMMUNE_ACT_LOG_ONLY;
	}

	return active_blackholes < max_blackholes ?
	       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE :
	       XR_IMMUNE_ACT_LOG_ONLY;
}
#endif

#endif /* _XR1710G_MICROTREE_H */
