// SPDX-License-Identifier: GPL-2.0-only
/*
 * Host-side unit tests for Wave 9 M4 FlowSense & Pre-PPE-Bind TC-BPF micro-tree:
 *   - Contract C ABI _Static_assert size & layout verification;
 *   - 6-class WRR4 classification (default rule tree + 8-tree xr_model_nodes);
 *   - QUIC full-packet & high-rate anti-false-positive guardrails;
 *   - Per-host demote_to_bulk & max_dscp caps;
 *   - Delay-gate watchdog Fail-Open behavior;
 *   - IPv4 TOS & IPv6 TC DSCP rewrite with strict 2-bit ECN preservation;
 *   - Bounded rotating NDJSON log, --no-log mode, epoll idle client accept,
 *     and EAGAIN backpressure without disconnecting the client.
 *
 * Build and run with:
 *   make -f Makefile.hosttest && ./test_flowsense
 */

#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include "xr1710g_flow_event.h"
#include "xr1710g_microtree.h"
#include "xr1710g_flowsense_output.h"

static void fill_event(struct xr_flow_event *e, __u8 family, __u8 proto)
{
	memset(e, 0, sizeof(*e));
	e->magic = XR_FLOW_EVENT_MAGIC;
	e->version = XR_FLOW_EVENT_VERSION;
	e->event_type = XR_FLOW_EVT_EARLY_16;
	e->ts_ns = 123456789ULL;
	e->first_seen_ns = 1000ULL;
	e->last_seen_ns = 123456789ULL;
	e->packets = 16;
	e->bytes = 16000;
	e->len_sum = 16 * 1000;
	e->len_sq_sum = 16 * 1000ULL * 1000ULL;
	e->iat_sum_ns = 15 * 5000ULL;
	e->iat_min_ns = 3000;
	e->iat_max_ns = 7000;
	e->len_min = 60;
	e->len_max = 1500;
	e->fwd_packets = 10;
	e->rev_packets = 6;
	e->fwd_bytes = 10000;
	e->rev_bytes = 6000;
	e->family = family;
	e->proto = proto;
	e->init_dir = XR_FLOW_DIR_FWD;
	e->vlan_count = 2;
	e->vlan_tci[0] = 100;
	e->vlan_tci[1] = 200;
	e->pppoe_sid = 0x1234;
	e->flags = XR_FLOW_FLAG_VLAN | XR_FLOW_FLAG_PPPOE;
	e->sample_packets = 16;
	e->len_hist[0] = 2;
	e->len_hist[1] = 3;
	e->len_hist[2] = 4;
	e->len_hist[3] = 7;
	e->dscp = 46;
	if (family == 4) {
		inet_pton(AF_INET, "192.0.2.10", &e->saddr[0]);
		inet_pton(AF_INET, "198.51.100.20", &e->daddr[0]);
		e->sport = htons(12345);
		e->dport = htons(443);
	} else {
		inet_pton(AF_INET6, "2001:db8::1", e->saddr);
		inet_pton(AF_INET6, "2001:db8::2", e->daddr);
		e->sport = htons(5000);
		e->dport = htons(51820);
	}
}

static void test_abi_contract_c(void)
{
	assert(sizeof(struct xr_flow_event) == 192);
	assert(offsetof(struct xr_flow_event, tail) == 188);
	assert(sizeof(struct xr_aiqos_cfg) == 48);
	assert(XR_AIQOS_CFG_VERSION == 3U);
	assert(offsetof(struct xr_aiqos_cfg, htb_major) == 24);
	assert(offsetof(struct xr_aiqos_cfg, lan_v6_prefix_len) == 28);
	assert(offsetof(struct xr_aiqos_cfg, lan_net) == 32);
	assert(offsetof(struct xr_aiqos_cfg, lan_mask) == 36);
	assert(offsetof(struct xr_aiqos_cfg, lan_v6_prefix) == 40);
	assert(XR_AIQOS_DEFAULT_GATE_PKTS == 16U);
	assert(XR_AIQOS_FLAG_SUPPRESS_RINGBUF == (1U << 5));
	assert((XR_AIQOS_ACTIVE_FLAGS_MASK & XR_AIQOS_FLAG_SUPPRESS_RINGBUF) == 0U);
	assert(XR_FLOW_KEY_SIZE == 48U);
	assert(sizeof(struct xr_tree_node) == 16);
	assert(sizeof(struct xr_host_key) == 20);
	assert(sizeof(struct xr_host_action) == 16);
	assert(sizeof(struct xr_host_stats) == 64);
	assert(sizeof(struct xr_flow_metrics) == 64);
	assert(offsetof(struct xr_host_stats, last_seen_ns) == 48);
	assert(XR_AI_QOS_READY_MARK == 0x20000000U);
	assert(XR_SKB_MARK_AI_QOS_READY == XR_AI_QOS_READY_MARK);
	assert(XR_SKB_MARK_DAE_OFFLOAD == 0x40000000U);
	assert(XR_SKB_MARK_ELEPHANT_LEGACY == 0x80000000U);
	assert(XR_SKB_MARK_GATE_STRIP_MASK == 0x60000000U);
	assert(XR_SKB_MARK_DAE_CONFLICT_MASK == 0xA0000000U);
	assert(XR_SKB_MARK_ACTIVE_MASK == 0xE0000000U);
	assert(XR_SKB_MARK_V2_EXT_SOE == 0x10000000U);
	assert(XR_SKB_MARK_V2_EXT_SANDBOX == 0x08000000U);
	assert(XR_SKB_MARK_V2_EXT_MASK == 0x1F000000U);
	assert(XR_SKB_MARK_POLICY_ROUTE_MASK == 0x00FF0000U);
	assert(XR_SKB_MARK_LOCAL_FREE_MASK == 0x0000FFFFU);
	assert((XR_SKB_MARK_ACTIVE_MASK | XR_SKB_MARK_V2_EXT_MASK |
		XR_SKB_MARK_POLICY_ROUTE_MASK | XR_SKB_MARK_LOCAL_FREE_MASK) ==
	       0xFFFFFFFFU);

	/* Canonical 6-class WRR4 DSCP mapping */
	assert(xr_class_to_dscp(XR_AIQOS_CLS_REALTIME) == 46);
	assert(xr_class_to_dscp(XR_AIQOS_CLS_CONTROL) == 34);
	assert(xr_class_to_dscp(XR_AIQOS_CLS_PROXY) == 26);
	assert(xr_class_to_dscp(XR_AIQOS_CLS_VIDEO) == 18);
	assert(xr_class_to_dscp(XR_AIQOS_CLS_DEFAULT) == 0);
	assert(xr_class_to_dscp(XR_AIQOS_CLS_BULK) == 8);
}

static void test_microtree_6classes_and_guardrails(void)
{
	struct xr_flow_feat_in fin;
	__s32 feat[XR_AIQOS_NUM_FEATURES];
	struct xr_cls_result res;
	struct xr_tree_node model[XR_AIQOS_MAX_MODEL_NODES];

	/* 1. Deterministic DNS/NTP/EF/CS6 rules */
	assert(xr_check_deterministic_rule(17, 54321, 53, 0, 72, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
	assert(xr_check_deterministic_rule(17, 123, 55000, 0, 90, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
	/* M3: first-packet GRO/LRO >32KiB control flow must NOT enter Q6 SP */
	assert(xr_check_deterministic_rule(17, 54321, 53, 0, 40000, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
	assert(xr_check_deterministic_rule(17, 123, 55000, 0, 40000, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
	assert(xr_check_deterministic_rule(6, 12345, 22, 48, 40000, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
	assert(xr_check_deterministic_rule(6, 12345, 22, 48, 96, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
	assert(xr_check_deterministic_rule(17, 40000, 27015, 46, 120, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);
	/* Spoofed EF on large UDP or TCP packet must NOT enter SP Q7 */
	assert(xr_check_deterministic_rule(17, 40000, 443, 46, 1400, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
	assert(xr_check_deterministic_rule(6, 40000, 443, 46, 1200, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* M1: demote-only SP guardrail re-check (both in-window and out-of-window pkt #17+) */
	{
		__u8 cls = XR_AIQOS_CLS_REALTIME, dscp = XR_AIQOS_DSCP_REALTIME;
		__u16 hist_quic[4] = { 2, 0, 2, 4 };
		__u16 hist_small16[4] = { 16, 0, 0, 0 };

		xr_recheck_sp_guardrail(17, 8 * 1200, 8, 0, hist_quic, 1, 7,
					9600, 1200, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_VIDEO && dscp == 18);

		cls = XR_AIQOS_CLS_REALTIME;
		dscp = XR_AIQOS_DSCP_REALTIME;
		xr_recheck_sp_guardrail(17, 8 * 1200, 8, 0, hist_quic, 4, 4,
					9600, 1200, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_PROXY && dscp == 26);

		/*
		 * Out-of-window integration case: 16x100B EF UDP packets stay in Q7 SP,
		 * then packet #17 arrives with 1400B (bytes=3000 < 16384, hist still all-small).
		 * Must immediately demote out of Q7 SP on packet #17!
		 */
		cls = XR_AIQOS_CLS_REALTIME;
		dscp = XR_AIQOS_DSCP_REALTIME;
		xr_recheck_sp_guardrail(17, 16 * 100, 16, 15 * 15000000ULL,
					hist_small16, 2, 14,
					1600, 100, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_REALTIME && dscp == 46);
		xr_recheck_sp_guardrail(17, 16 * 100, 16, 15 * 15000000ULL,
					hist_small16, 2, 14,
					3000, 1400, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_VIDEO && dscp == 18);

		/* m1: cumulative bytes > 16384 on long-lived low-rate VoIP/gaming
		 * must NOT demote Q7 SP; high sampled byte rate (>256 KB/s) must. */
		cls = XR_AIQOS_CLS_REALTIME;
		dscp = XR_AIQOS_DSCP_REALTIME;
		xr_recheck_sp_guardrail(17, 16 * 100, 16, 15 * 15000000ULL,
					hist_small16, 8, 8, 50000, 100,
					&cls, &dscp);
		assert(cls == XR_AIQOS_CLS_REALTIME && dscp == 46);
		cls = XR_AIQOS_CLS_REALTIME;
		dscp = XR_AIQOS_DSCP_REALTIME;
		xr_recheck_sp_guardrail(17, 16 * 100, 16, 15 * 100000ULL,
					hist_small16, 8, 8, 1600, 100,
					&cls, &dscp);
		assert(cls == XR_AIQOS_CLS_PROXY && dscp == 26);

		cls = XR_AIQOS_CLS_CONTROL;
		dscp = XR_AIQOS_DSCP_CONTROL;
		xr_recheck_sp_guardrail(6, 8 * 200, 8, 0, hist_quic, 4, 4,
					40000, 200, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_PROXY && dscp == 26);

		/* Out-of-window large packet on Control class 1 demotes immediately */
		cls = XR_AIQOS_CLS_CONTROL;
		dscp = XR_AIQOS_DSCP_CONTROL;
		xr_recheck_sp_guardrail(6, 16 * 100, 16, 0, hist_small16, 8, 8,
					3000, 1400, &cls, &dscp);
		assert(cls == XR_AIQOS_CLS_PROXY && dscp == 26);
	}

	/* Userspace HASH GC expiry helper & full sweep engine integration tests */
	assert(xr_flow_stat_should_gc(100ULL * 1000000000ULL, 30ULL * 1000000000ULL,
				      60ULL * 1000000000ULL) == 1);
	assert(xr_flow_stat_should_gc(80ULL * 1000000000ULL, 30ULL * 1000000000ULL,
				      60ULL * 1000000000ULL) == 0);
	assert(xr_flow_stat_should_gc(20ULL * 1000000000ULL, 30ULL * 1000000000ULL,
				      60ULL * 1000000000ULL) == 0);
	assert(xr_flow_stat_should_gc(100ULL * 1000000000ULL, 0ULL,
				      60ULL * 1000000000ULL) == 0);

	/* B3: verify xr_host_key.family constants match AF_INET/AF_INET6 & 992-60 */
	assert(XR_AF_INET == 2U && XR_AF_INET6 == 10U);

	/* 2. RealtimeGamingVoip: small symmetric steady UDP + Agent 5 & Prompt 4 feature parity */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 17;
	fin.sample_packets = 8;
	fin.bytes = 8 * 110;
	fin.len_sum = 8 * 110;
	/* 4 packets of 100B + 4 packets of 120B => mean=110, var=100, std=10 */
	fin.len_sq_sum = 4ULL * 100 * 100 + 4ULL * 120 * 120;
	fin.first_pkt_len = 100;
	fin.len_min = 100;
	fin.len_max = 120;
	fin.len_hist[0] = 7;
	fin.len_hist[1] = 1;
	fin.fwd_packets = 4;
	fin.rev_packets = 4;
	fin.fwd_bytes = 440;
	fin.rev_bytes = 440;
	fin.iat_sum_ns = 7 * 15000000ULL; /* 15 ms */
	fin.iat_min_ns = 14000000ULL;
	fin.iat_max_ns = 16000000ULL;
	xr_extract_features(&fin, feat);
	assert(feat[XR_FEAT_PROTO] == 17);
	assert(feat[XR_FEAT_LEN_MEAN] == 110);
	assert(feat[XR_FEAT_LEN_STD] == 10);
	assert(feat[XR_FEAT_LEN_MIN] == 100);
	assert(feat[XR_FEAT_LEN_MAX] == 120);
	assert(feat[XR_FEAT_LEN_SPAN] == 20);
	assert(feat[XR_FEAT_HIST_SMALL_PM] == 875);
	assert(feat[XR_FEAT_HIST_MED_PM] == 125);
	assert(feat[XR_FEAT_PKT_SYM_PM] == 1000);
	assert(feat[XR_FEAT_BYTE_ASYM_PM] == 0);
	assert(feat[XR_FEAT_FIRST_PKT_LEN] == 100);
	assert(feat[XR_FEAT_LEN_BIMODAL_PM] == 0);
	xr_default_rule_classify(feat, 40000, 27015, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);
	/* m1: large cumulative bytes alone (same low sampled rate) must not demote */
	xr_apply_guardrails(feat, 50000ULL, &res);
	assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);
	/* m1: high sampled byte rate (>256 KB/s) demotes class 0 to class 2 */
	feat[XR_FEAT_IAT_MEAN_US] = 100;
	res.class_id = XR_AIQOS_CLS_REALTIME;
	res.dscp = XR_AIQOS_DSCP_REALTIME;
	xr_apply_guardrails(feat, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
	feat[XR_FEAT_IAT_MEAN_US] = 15000;

	/* Prompt 4 bimodal feature verification: 50% <=128B + 50% >1024B => bimodal=1000 */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 6;
	fin.sample_packets = 8;
	fin.first_pkt_len = 64;
	fin.len_hist[0] = 4;
	fin.len_hist[3] = 4;
	xr_extract_features(&fin, feat);
	assert(feat[XR_FEAT_FIRST_PKT_LEN] == 64);
	assert(feat[XR_FEAT_LEN_BIMODAL_PM] == 1000);

	/* 3. InteractiveControl: small SSH / TCP control */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 6;
	fin.sample_packets = 8;
	fin.bytes = 8 * 96;
	fin.len_sum = 8 * 96;
	fin.len_sq_sum = 8ULL * 96 * 96;
	fin.len_min = 64;
	fin.len_max = 180;
	fin.len_hist[0] = 6;
	fin.len_hist[1] = 2;
	fin.fwd_packets = 4;
	fin.rev_packets = 4;
	fin.fwd_bytes = 384;
	fin.rev_bytes = 384;
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 51234, 22, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);

	/* 4. InteractiveProxy / Cloud Gaming: medium bidirectional UDP (NEVER SP!) */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 17;
	fin.sample_packets = 8;
	fin.bytes = 8 * 600;
	fin.len_sum = 8 * 600;
	fin.len_sq_sum = 8ULL * 600 * 600;
	fin.len_min = 120;
	fin.len_max = 1200;
	fin.len_hist[0] = 2;
	fin.len_hist[1] = 2;
	fin.len_hist[2] = 2;
	fin.len_hist[3] = 2;
	fin.fwd_packets = 3;
	fin.rev_packets = 5;
	fin.fwd_bytes = 1200;
	fin.rev_bytes = 3600;
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 50000, 443, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* 5. StreamingVideo / QUIC video: large UDP asymmetric (NOT Bulk, NOT SP!) */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 17;
	fin.sample_packets = 8;
	fin.bytes = 8 * 1050;
	fin.len_sum = 8 * 1050;
	fin.len_sq_sum = 8ULL * 1050 * 1050;
	fin.len_min = 90;
	fin.len_max = 1350;
	fin.len_hist[0] = 2;
	fin.len_hist[2] = 2;
	fin.len_hist[3] = 4;
	fin.fwd_packets = 2;
	fin.rev_packets = 6;
	fin.fwd_bytes = 180;
	fin.rev_bytes = 8220;
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 51000, 443, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

	/* m2: high-MTU asymmetric QUIC video must stay VIDEO, not BULK */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 17;
	fin.sample_packets = 8;
	fin.bytes = 8 * 900;
	fin.len_sum = 8 * 900;
	fin.len_sq_sum = 8ULL * 900 * 900;
	fin.len_min = 80;
	fin.len_max = 1300;
	fin.len_hist[0] = 1;
	fin.len_hist[2] = 1;
	fin.len_hist[3] = 6; /* h_mtu=750 >= 600 */
	fin.fwd_packets = 1;
	fin.rev_packets = 7;
	fin.fwd_bytes = 100;
	fin.rev_bytes = 7100; /* byte_asym=972 >= 700 */
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 51000, 443, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

	/* m2: high-MTU asymmetric cloud gaming (symmetric pkt count) -> PROXY, not BULK */
	fin.fwd_packets = 3;
	fin.rev_packets = 5; /* pkt_sym=600 >= 350, len_mean=900 */
	fin.fwd_bytes = 900;
	fin.rev_bytes = 6300; /* byte_asym=750 >= 700 */
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 50000, 443, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* 6. BulkElephant: MTU-dominated asymmetric download */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 6;
	fin.sample_packets = 8;
	fin.bytes = 12000;
	fin.len_sum = 12000;
	fin.len_sq_sum = 8ULL * 1500 * 1500;
	fin.len_min = 66;
	fin.len_max = 1500;
	fin.len_hist[0] = 1;
	fin.len_hist[3] = 7; /* 875‰ MTU */
	fin.fwd_packets = 1;
	fin.rev_packets = 7;
	fin.fwd_bytes = 66;
	fin.rev_bytes = 11934;
	xr_extract_features(&fin, feat);
	xr_default_rule_classify(feat, 52000, 443, fin.bytes, &res);
	assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);

	/* 7. Loaded xr_model_nodes ensemble + QUIC anti-false-positive guardrail */
	memset(model, 0, sizeof(model));
	/* Tree 0 aggressively votes REALTIME (0) for everything */
	model[0].is_leaf = 1;
	model[0].leaf_class = XR_AIQOS_CLS_REALTIME;
	model[0].leaf_dscp = 46;
	model[0].confidence_pm = 1000;

	/* Feed an asymmetric QUIC full-packet UDP flow (hist_mtu_pm + hist_large_pm = 750 >= 400) */
	memset(&fin, 0, sizeof(fin));
	fin.proto = 17;
	fin.sample_packets = 8;
	fin.bytes = 8 * 1200;
	fin.len_sum = 8 * 1200;
	fin.len_sq_sum = 8ULL * 1200 * 1200;
	fin.len_min = 100;
	fin.len_max = 1350;
	fin.len_hist[0] = 2;
	fin.len_hist[2] = 2;
	fin.len_hist[3] = 4;
	fin.fwd_packets = 1;
	fin.rev_packets = 7; /* pkt_sym_pm = 142 < 500 */
	fin.fwd_bytes = 200;
	fin.rev_bytes = 9400;
	xr_extract_features(&fin, feat);
	assert(xr_eval_model_array(model, feat, fin.bytes, &res) == 1);
	/* Guardrail MUST block class 0 (Q7 SP) and demote asymmetric QUIC to VIDEO (3, AF21) */
	assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

	/* Symmetric QUIC/proxy full-packet UDP flow -> demote to PROXY (2, AF31, WRR Q3, NEVER SP) */
	fin.fwd_packets = 3;
	fin.rev_packets = 5; /* pkt_sym_pm = 600 >= 500 */
	xr_extract_features(&fin, feat);
	assert(xr_eval_model_array(model, feat, fin.bytes, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* 8. Host action overrides (max_dscp and demote_to_bulk) */
	{
		struct xr_host_action act = {};

		res.class_id = XR_AIQOS_CLS_REALTIME;
		res.dscp = 46;
		act.max_dscp = 26;
		xr_apply_host_action(&act, &res);
		assert(res.dscp == 26);

		act.flags = XR_HOST_FLAG_DEMOTE_TO_BULK;
		xr_apply_host_action(&act, &res);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);
	}
}

static void test_failopen_watchdog(void)
{
	struct xr_aiqos_cfg cfg = {};

	/* Disabled gate -> fail-open (not active) */
	assert(xr_gate_is_active(&cfg, 1000000000ULL) == 0);

	/* Gate enabled but heartbeat_ns == 0 -> fail-open */
	cfg.flags = XR_AIQOS_FLAG_ENABLE_GATE;
	cfg.watchdog_ms = 10000;
	cfg.heartbeat_ns = 0;
	assert(xr_gate_is_active(&cfg, 1000000000ULL) == 0);

	/* Fresh heartbeat within 10 s -> gate active */
	cfg.heartbeat_ns = 1000000000ULL;
	assert(xr_gate_is_active(&cfg, 1000000000ULL + 5000000000ULL) == 1);
	assert(xr_gate_is_active(&cfg, 1000000000ULL + 10000000000ULL) == 1);

	/* Expired heartbeat (> 10 s) -> fail-open */
	assert(xr_gate_is_active(&cfg, 1000000000ULL + 10000000001ULL) == 0);

	/* Minor cross-CPU monotonic skew (heartbeat_ns slightly ahead) -> active */
	assert(xr_gate_is_active(&cfg, 999999000ULL) == 1);
}

static void test_ecn_preservation(void)
{
	__u8 ecn;
	static const __u8 dscps[] = { 0, 8, 18, 26, 34, 46, 63 };
	size_t i;

	for (ecn = 0; ecn < 4; ecn++) {
		for (i = 0; i < sizeof(dscps); i++) {
			__u8 old_tos = (__u8)((10U << 2) | ecn);
			__u8 new_tos = xr_ipv4_tos_with_dscp(old_tos, dscps[i]);
			__u8 old_b0, old_b1, new_b0, new_b1;
			__u8 got_dscp, got_ecn, got_ver, got_fl;

			/* IPv4 TOS: DSCP updated, 2-bit ECN strictly preserved */
			assert((new_tos & 0x03U) == ecn);
			assert(((new_tos >> 2) & 0x3fU) == dscps[i]);

			/* IPv6 TC: version=6, flow_label_hi=0xa, ECN=ecn */
			old_b0 = (__u8)((6U << 4) | 0x03U);
			old_b1 = (__u8)((0x02U << 6) | (ecn << 4) | 0x0aU);
			xr_ipv6_tc_with_dscp(old_b0, old_b1, dscps[i],
					     &new_b0, &new_b1);
			got_ver = (new_b0 >> 4) & 0x0fU;
			got_dscp = ((new_b0 & 0x0fU) << 2) | ((new_b1 >> 6) & 0x03U);
			got_ecn = (new_b1 >> 4) & 0x03U;
			got_fl = new_b1 & 0x0fU;
			assert(got_ver == 6U);
			assert(got_dscp == dscps[i]);
			assert(got_ecn == ecn);
			assert(got_fl == 0x0aU);
		}
	}
}

static void test_json_v4(void)
{
	struct xr_flow_event e;
	char buf[XR_FLOWSENSE_JSON_MAX];
	int n;

	fill_event(&e, 4, 6);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0);
	assert(strstr(buf, "\"type\":\"early_16\"") != NULL);
	assert(strstr(buf, "\"saddr\":\"192.0.2.10\"") != NULL);
	assert(strstr(buf, "\"daddr\":\"198.51.100.20\"") != NULL);
	assert(strstr(buf, "\"sport\":12345") != NULL);
	assert(strstr(buf, "\"dport\":443") != NULL);
	assert(strstr(buf, "\"len\":{\"min\":60,\"max\":1500") != NULL);
	assert(strstr(buf, "\"hist\":[2,3,4,7]") != NULL);
	assert(strstr(buf, "\"mean\":1000") != NULL);
	assert(strstr(buf, "\"dscp\":46") != NULL);
	assert(strstr(buf, "\"mean\":5000") != NULL);
	assert(strstr(buf, "\"sample_packets\":16") != NULL);
	assert(strstr(buf, "\"vlan_tci\":[100,200]") != NULL);
	assert(strstr(buf, "\"pppoe_sid\":4660") != NULL);
	assert(buf[n - 1] == '\n');
	assert(strlen(buf) == (size_t)n);

	/* Truncated buffer must fail cleanly instead of overrunning. */
	assert(xr_flow_event_to_json(&e, buf, 16) == -ENOSPC);
	/* Bad magic/version rejected. */
	e.magic = 0;
	assert(xr_flow_event_to_json(&e, buf, sizeof(buf)) == -EINVAL);
}

static void test_json_v6(void)
{
	struct xr_flow_event e;
	char buf[XR_FLOWSENSE_JSON_MAX];
	int n;

	fill_event(&e, 6, 17);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0);
	assert(strstr(buf, "\"family\":6") != NULL);
	assert(strstr(buf, "\"proto_name\":\"udp\"") != NULL);
	assert(strstr(buf, "\"saddr\":\"2001:db8::1\"") != NULL);
	assert(strstr(buf, "\"daddr\":\"2001:db8::2\"") != NULL);
	assert(strstr(buf, "\"sport\":5000") != NULL);
	assert(strstr(buf, "\"dport\":51820") != NULL);
}

static size_t file_size(const char *path)
{
	struct stat st;

	if (stat(path, &st) != 0)
		return 0;
	return (size_t)st.st_size;
}

static void test_bounded_log_rotation(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-log",
		.max_log_bytes = 4096,
		.max_log_files = 3,
	};
	struct xr_flow_event e;
	char path[256];
	int i;

	fill_event(&e, 4, 6);
	system("rm -rf /tmp/xr-flow-test-log");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);
	xr_flowsense_output_close_socket(&out);

	for (i = 0; i < 400; i++)
		assert(xr_flowsense_publish(&out, &e) > 0);

	snprintf(path, sizeof(path), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_LOG_NAME);
	assert(file_size(path) > 0 && file_size(path) <= cfg.max_log_bytes);
	for (i = 1; i < (int)cfg.max_log_files; i++) {
		snprintf(path, sizeof(path), "%s/%s.%d", cfg.run_dir,
			 XR_FLOWSENSE_LOG_NAME, i);
		assert(file_size(path) > 0 && file_size(path) <= cfg.max_log_bytes);
	}
	snprintf(path, sizeof(path), "%s/%s.%u", cfg.run_dir,
		 XR_FLOWSENSE_LOG_NAME, cfg.max_log_files);
	{
		struct stat st_extra;
		assert(stat(path, &st_extra) != 0);
	}

	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-log");
}

static void test_socket_stream_and_nolog(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-sock",
		.max_log_bytes = 1024 * 1024,
		.max_log_files = 2,
		.no_log = true,
	};
	struct xr_flow_event e;
	struct sockaddr_un addr;
	struct epoll_event ev = {}, ready;
	char rx1[XR_FLOWSENSE_JSON_MAX], rx2[XR_FLOWSENSE_JSON_MAX];
	char logpath[256];
	int cfd1, cfd2, epfd, lfd;
	ssize_t n1, n2;

	fill_event(&e, 4, 17);
	system("rm -rf /tmp/xr-flow-test-sock");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);

	lfd = xr_flowsense_listen_fd(&out);
	assert(lfd >= 0);

	/* Verify epoll wakes on listen_fd immediately during idle period */
	epfd = epoll_create1(EPOLL_CLOEXEC);
	assert(epfd >= 0);
	ev.events = EPOLLIN;
	ev.data.fd = lfd;
	assert(epoll_ctl(epfd, EPOLL_CTL_ADD, lfd, &ev) == 0);

	cfd1 = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	cfd2 = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	assert(cfd1 >= 0 && cfd2 >= 0);
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	snprintf(addr.sun_path, sizeof(addr.sun_path), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_SOCKET_NAME);
	assert(connect(cfd1, (struct sockaddr *)&addr, sizeof(addr)) == 0);
	assert(connect(cfd2, (struct sockaddr *)&addr, sizeof(addr)) == 0);

	assert(epoll_wait(epfd, &ready, 1, 500) == 1);
	assert(ready.data.fd == lfd);
	xr_flowsense_accept_clients(&out);
	assert(out.sock.clients[0] >= 0 && out.sock.clients[1] >= 0);

	assert(xr_flowsense_publish(&out, &e) > 0);
	n1 = recv(cfd1, rx1, sizeof(rx1) - 1, 0);
	n2 = recv(cfd2, rx2, sizeof(rx2) - 1, 0);
	assert(n1 > 0 && n2 == n1);
	rx1[n1] = '\0';
	rx2[n2] = '\0';
	assert(strcmp(rx1, rx2) == 0);
	assert(strstr(rx1, "\"type\":\"early_16\"") != NULL);
	assert(strstr(rx1, "\"sport\":12345") != NULL);

	/* --no-log must not create events.ndjson */
	snprintf(logpath, sizeof(logpath), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_LOG_NAME);
	assert(file_size(logpath) == 0);

	close(epfd);
	close(cfd1);
	close(cfd2);
	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-sock");
}

static void test_socket_eagain_no_kick(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-eagain",
		.no_log = true,
	};
	struct xr_flow_event e;
	struct sockaddr_un addr;
	char drain[4096];
	int cfd, sndbuf = 4096, rcvbuf = 4096, i;
	ssize_t n;

	fill_event(&e, 4, 6);
	system("rm -rf /tmp/xr-flow-test-eagain");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);

	cfd = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	assert(cfd >= 0);
	setsockopt(cfd, SOL_SOCKET, SO_RCVBUF, &rcvbuf, sizeof(rcvbuf));
	memset(&addr, 0, sizeof(addr));
	addr.sun_family = AF_UNIX;
	snprintf(addr.sun_path, sizeof(addr.sun_path), "%s/%s", cfg.run_dir,
		 XR_FLOWSENSE_SOCKET_NAME);
	assert(connect(cfd, (struct sockaddr *)&addr, sizeof(addr)) == 0);

	xr_flowsense_accept_clients(&out);
	assert(out.sock.clients[0] >= 0);
	setsockopt(out.sock.clients[0], SOL_SOCKET, SO_SNDBUF, &sndbuf,
		   sizeof(sndbuf));

	/* Flood without reading until client buffer saturates and hits EAGAIN */
	for (i = 0; i < 400; i++) {
		assert(xr_flowsense_publish(&out, &e) > 0);
		if (out.sock.client_drops[0] > 0)
			break;
	}

	/* Client must STILL be connected and have per-client drops recorded */
	assert(out.sock.client_drops[0] > 0);
	assert(out.sock.clients[0] >= 0);

	/* Drain client buffer, then verify subsequent event still arrives */
	while (recv(cfd, drain, sizeof(drain), MSG_DONTWAIT) > 0)
		;
	e.sport = htons(42424);
	assert(xr_flowsense_publish(&out, &e) > 0);
	n = recv(cfd, drain, sizeof(drain) - 1, 0);
	assert(n > 0);
	drain[n] = '\0';
	assert(strstr(drain, "\"sport\":42424") != NULL);

	close(cfd);
	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-eagain");
}

static void test_invalid_event(void)
{
	struct xr_flowsense_output out;
	struct xr_flowsense_config cfg = {
		.run_dir = "/tmp/xr-flow-test-invalid",
		.max_log_bytes = 4096,
		.max_log_files = 2,
	};
	struct xr_flow_event e;

	fill_event(&e, 4, 6);
	e.magic = 0xdeadbeef;
	system("rm -rf /tmp/xr-flow-test-invalid");
	assert(xr_flowsense_output_open(&out, &cfg) == 0);
	assert(xr_flowsense_publish(&out, &e) == -EINVAL);
	assert(out.events == 0);
	xr_flowsense_output_close(&out);
	system("rm -rf /tmp/xr-flow-test-invalid");
}

struct mock_gc_entry {
	__u32 key;
	__u64 last_seen_ns;
	int present;
};

struct mock_gc_table {
	struct mock_gc_entry entries[8];
	int n;
	int last_next_key;
	int order_violations;
};

static int mock_gc_get_next_key(void *ctx, const void *cur_key, void *next_key)
{
	struct mock_gc_table *t = ctx;
	int i, start = 0;

	if (cur_key) {
		__u32 ck;

		memcpy(&ck, cur_key, sizeof(ck));
		t->last_next_key = (int)ck;
		for (i = 0; i < t->n; i++) {
			if (t->entries[i].present && t->entries[i].key == ck) {
				start = i + 1;
				break;
			}
		}
		if (i == t->n)
			start = t->n;
	}
	for (i = start; i < t->n; i++) {
		if (t->entries[i].present) {
			memcpy(next_key, &t->entries[i].key, sizeof(__u32));
			return 0;
		}
	}
	return -1;
}

static int mock_gc_lookup_last_seen(void *ctx, const void *key,
				    __u64 *last_seen_ns)
{
	struct mock_gc_table *t = ctx;
	__u32 k;
	int i;

	memcpy(&k, key, sizeof(k));
	for (i = 0; i < t->n; i++) {
		if (t->entries[i].present && t->entries[i].key == k) {
			*last_seen_ns = t->entries[i].last_seen_ns;
			return 0;
		}
	}
	return -1;
}

static int mock_gc_delete_key(void *ctx, const void *key)
{
	struct mock_gc_table *t = ctx;
	__u32 k;
	int i;

	memcpy(&k, key, sizeof(k));
	/* Verify get_next_key(k) was called BEFORE delete_key(k) */
	if (t->last_next_key != (int)k)
		t->order_violations++;
	for (i = 0; i < t->n; i++) {
		if (t->entries[i].present && t->entries[i].key == k) {
			t->entries[i].present = 0;
			return 0;
		}
	}
	return -1;
}

static void mock_gc_copy_key(void *dst, const void *src, __u32 key_size)
{
	memcpy(dst, src, key_size);
}

static void test_hash_gc_sweep_mock(void)
{
	static const struct xr_gc_ops ops = {
		.get_next_key = mock_gc_get_next_key,
		.lookup_last_seen = mock_gc_lookup_last_seen,
		.delete_key = mock_gc_delete_key,
		.copy_key = mock_gc_copy_key,
	};
	const __u64 sec = 1000000000ULL;
	struct mock_gc_table tbl;
	__u32 cur_k = 0, next_k = 0;
	__u64 base_idle = 60ULL * sec;
	__u64 cur_idle = base_idle;
	__u32 del;

	memset(&tbl, 0, sizeof(tbl));
	tbl.n = 6;
	/* k=1 expired (70s), k=2 active (20s), k=3..5 active (20s), k=6 jitter (now < last) */
	tbl.entries[0] = (struct mock_gc_entry){ 1, 30ULL * sec, 1 };
	tbl.entries[1] = (struct mock_gc_entry){ 2, 80ULL * sec, 1 };
	tbl.entries[2] = (struct mock_gc_entry){ 3, 80ULL * sec, 1 };
	tbl.entries[3] = (struct mock_gc_entry){ 4, 80ULL * sec, 1 };
	tbl.entries[4] = (struct mock_gc_entry){ 5, 80ULL * sec, 1 };
	tbl.entries[5] = (struct mock_gc_entry){ 6, 105ULL * sec, 1 };

	/* Sweep 1 at t=100s with max_entries=6: k=1 deleted, 5 active (>75% of 6) => tighten to 15s */
	del = xr_gc_run_sweep(&ops, &tbl, &cur_k, &next_k, sizeof(__u32), 6,
			      100ULL * sec, base_idle, &cur_idle);
	assert(del == 1);
	assert(tbl.order_violations == 0);
	assert(tbl.entries[0].present == 0);
	assert(tbl.entries[1].present == 1 && tbl.entries[5].present == 1);
	assert(cur_idle == 15ULL * sec);

	/* Sweep 2 at t=100s with tightened 15s timeout: k=2..5 (age 20s >= 15s) deleted, k=6 jitter kept */
	del = xr_gc_run_sweep(&ops, &tbl, &cur_k, &next_k, sizeof(__u32), 6,
			      100ULL * sec, base_idle, &cur_idle);
	assert(del == 4);
	assert(tbl.order_violations == 0);
	assert(tbl.entries[5].present == 1);
	/* Only 1 active (<= 75% of 6) => idle restored to 60s */
	assert(cur_idle == base_idle);
}

static void test_lan_subnet_matching(void)
{
	struct xr_aiqos_cfg cfg = {};
	__be32 addr[4] = {};

	/* Fallback (cfg unset): RFC1918 / CGNAT / ULA match; public rejected */
	inet_pton(AF_INET, "192.168.10.5", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 1);
	inet_pton(AF_INET, "10.0.0.2", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 1);
	inet_pton(AF_INET, "172.20.1.9", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 1);
	inet_pton(AF_INET, "100.64.1.2", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 1);
	inet_pton(AF_INET, "8.8.8.8", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 0);

	/* Explicit IPv4 LAN subnet overrides RFC1918 fallback (supports custom/public LANs) */
	inet_pton(AF_INET, "203.0.113.0", &cfg.lan_net);
	inet_pton(AF_INET, "255.255.255.0", &cfg.lan_mask);
	inet_pton(AF_INET, "203.0.113.42", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 1);
	inet_pton(AF_INET, "192.168.10.5", &addr[0]);
	assert(xr_is_lan_host(&cfg, 4, addr) == 0);

	/* IPv6 GUA /64 prefix + ULA/LL fallback */
	memset(addr, 0, sizeof(addr));
	inet_pton(AF_INET6, "2001:db8:abcd:1::1234", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 0);
	inet_pton(AF_INET6, "2001:db8:abcd:1::", addr);
	cfg.lan_v6_prefix[0] = addr[0];
	cfg.lan_v6_prefix[1] = addr[1];
	cfg.lan_v6_prefix_len = 64;
	inet_pton(AF_INET6, "2001:db8:abcd:1::9999", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 1);
	inet_pton(AF_INET6, "2001:db8:abcd:2::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 0);
	inet_pton(AF_INET6, "fd12:3456:789a::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 1);

	/* m7: constant-mask fast paths for /60, /56, /48, /32 */
	cfg.lan_v6_prefix_len = 60;
	inet_pton(AF_INET6, "2001:db8:abcd:f::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 1);
	inet_pton(AF_INET6, "2001:db8:abcd:10::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 0);

	cfg.lan_v6_prefix_len = 56;
	inet_pton(AF_INET6, "2001:db8:abcd:ff::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 1);
	inet_pton(AF_INET6, "2001:db8:abce:0::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 0);

	cfg.lan_v6_prefix_len = 48;
	inet_pton(AF_INET6, "2001:db8:abcd:ffff::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 1);
	inet_pton(AF_INET6, "2001:db8:abce::1", addr);
	assert(xr_is_lan_host(&cfg, 6, addr) == 0);

	/* M4: xr_select_lan_host_ip must never fall back to blind WAN peer selection */
	{
		struct xr_aiqos_cfg empty_cfg = {};
		__be32 s4[4] = {}, d4[4] = {}, out[4] = {};

		/* Configured LAN overrides regardless of direction */
		inet_pton(AF_INET, "8.8.8.8", &s4[0]);
		inet_pton(AF_INET, "203.0.113.42", &d4[0]);
		assert(xr_select_lan_host_ip(&cfg, 4, s4, d4, 443, 54321, out) == 1);
		assert(out[0] == d4[0]);

		/* Public<->Public with ephemeral ports & unset LAN: return 0 (no WAN pollution) */
		inet_pton(AF_INET, "1.1.1.1", &s4[0]);
		inet_pton(AF_INET, "8.8.8.8", &d4[0]);
		assert(xr_select_lan_host_ip(&empty_cfg, 4, s4, d4, 51000, 52000, out) == 0);

		/* Public<->Public with well-known server port hint picks client side */
		assert(xr_select_lan_host_ip(&empty_cfg, 4, s4, d4, 443, 54321, out) == 1);
		assert(out[0] == d4[0]);
		assert(xr_select_lan_host_ip(&empty_cfg, 4, s4, d4, 54321, 443, out) == 1);
		assert(out[0] == s4[0]);

		/* Unconfigured IPv6 GUA<->GUA with ephemeral ports returns 0 */
		memset(s4, 0, sizeof(s4));
		memset(d4, 0, sizeof(d4));
		inet_pton(AF_INET6, "2606:4700:4700::1111", s4);
		inet_pton(AF_INET6, "2001:4860:4860::8888", d4);
		assert(xr_select_lan_host_ip(&empty_cfg, 6, s4, d4, 51000, 52000, out) == 0);
	}
}

static void test_ready_mark_and_gate_semantics(void)
{
	/* M1/B2/A2: ENABLE_GATE holds READY mark until total_packets >= gate_pkts even for deterministic rules */
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 1, 16) == 0);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 15, 16) == 0);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 16, 16) == 1);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 0, 16, 16) == 0);

	/* Watchdog fail-open (gate_active=0) releases READY immediately even when ENABLE_GATE is set */
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 0, 0, 1, 16) == 1);

	/* B2: DRY_RUN + ENABLE_GATE still enforces gate_pkts holding and fail-open */
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_DRY_RUN | XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 1, 16) == 0);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_DRY_RUN | XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 16, 16) == 1);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_DRY_RUN | XR_AIQOS_FLAG_ENABLE_GATE, 0, 0, 1, 16) == 1);

	/* Custom gate_pkts=8 honored */
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 7, 8) == 0);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_ENABLE_GATE, 1, 1, 8, 8) == 1);

	/* When ENABLE_GATE is off (e.g. ai_qos_gate=0), READY mark is immediate */
	assert(xr_should_set_ready_mark(0, 1, 0, 1, 16) == 1);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_DRY_RUN, 1, 0, 1, 16) == 1);
	assert(xr_should_set_ready_mark(XR_AIQOS_FLAG_SUPPRESS_RINGBUF, 1, 0, 1, 16) == 1);
}

static void test_cross_language_differential_vectors(void)
{
	/*
	 * F12 shared differential vectors mirrored 1:1 in xr-box/src/micro_ml.rs
	 * (cross_language_guardrail_vectors_match_c_microtree).
	 */
	struct xr_tree_node force_rt[XR_AIQOS_MAX_MODEL_NODES];
	struct xr_tree_node force_ctrl[XR_AIQOS_MAX_MODEL_NODES];
	struct xr_cls_result res;
	__s32 feat[XR_AIQOS_NUM_FEATURES];

	memset(force_rt, 0, sizeof(force_rt));
	force_rt[0].is_leaf = 1;
	force_rt[0].leaf_class = XR_AIQOS_CLS_REALTIME;
	force_rt[0].leaf_dscp = XR_AIQOS_DSCP_REALTIME;
	force_rt[0].confidence_pm = 1000;

	memset(force_ctrl, 0, sizeof(force_ctrl));
	force_ctrl[0].is_leaf = 1;
	force_ctrl[0].leaf_class = XR_AIQOS_CLS_CONTROL;
	force_ctrl[0].leaf_dscp = XR_AIQOS_DSCP_CONTROL;
	force_ctrl[0].confidence_pm = 1000;

	/* V1: Legit small symmetric steady UDP VoIP -> stays REALTIME (0, EF 46) */
	memset(feat, 0, sizeof(feat));
	feat[XR_FEAT_PROTO] = 17;
	feat[XR_FEAT_LEN_MEAN] = 120;
	feat[XR_FEAT_HIST_SMALL_PM] = 900;
	feat[XR_FEAT_IAT_MEAN_US] = 20000;
	feat[XR_FEAT_PKT_SYM_PM] = 900;
	assert(xr_eval_model_array(force_rt, feat, 64000ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);

	/* V2: QUIC asymmetric large-MTU UDP (even with byte_asym=900, hist_mtu=750) -> VIDEO (3, 18), NEVER Bulk */
	memset(feat, 0, sizeof(feat));
	feat[XR_FEAT_PROTO] = 17;
	feat[XR_FEAT_LEN_MEAN] = 1250;
	feat[XR_FEAT_HIST_LARGE_PM] = 125;
	feat[XR_FEAT_HIST_MTU_PM] = 750;
	feat[XR_FEAT_IAT_MEAN_US] = 2000;
	feat[XR_FEAT_PKT_SYM_PM] = 200;
	feat[XR_FEAT_BYTE_ASYM_PM] = 900;
	assert(xr_eval_model_array(force_rt, feat, 2000000ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

	/* V3: QUIC symmetric large-MTU UDP (pkt_sym=500) -> PROXY (2, 26) */
	feat[XR_FEAT_PKT_SYM_PM] = 500;
	assert(xr_eval_model_array(force_rt, feat, 100000ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* V4: QUIC boundary pkt_sym=499 -> VIDEO (3, 18) */
	feat[XR_FEAT_PKT_SYM_PM] = 499;
	assert(xr_eval_model_array(force_rt, feat, 100000ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

	/* V5: Realtime with len_mean=401 -> demoted to PROXY (2, 26) */
	memset(feat, 0, sizeof(feat));
	feat[XR_FEAT_PROTO] = 17;
	feat[XR_FEAT_LEN_MEAN] = 401;
	feat[XR_FEAT_IAT_MEAN_US] = 20000;
	feat[XR_FEAT_PKT_SYM_PM] = 900;
	assert(xr_eval_model_array(force_rt, feat, 6400ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* V6: Realtime with high packet rate (iat_mean_us=999 < 1000) -> demoted to PROXY (2, 26) */
	feat[XR_FEAT_LEN_MEAN] = 120;
	feat[XR_FEAT_IAT_MEAN_US] = 999;
	assert(xr_eval_model_array(force_rt, feat, 6400ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* V7: Control with bytes=32768 -> stays CONTROL (1, 34); bytes=32769 -> demoted to PROXY (2, 26) */
	memset(feat, 0, sizeof(feat));
	feat[XR_FEAT_PROTO] = 6;
	feat[XR_FEAT_LEN_MEAN] = 120;
	assert(xr_eval_model_array(force_ctrl, feat, 32768ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
	assert(xr_eval_model_array(force_ctrl, feat, 32769ULL, &res) == 1);
	assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

	/* V8..V20: M5 full-pipeline deterministic + guardrail parity with Rust predict_forest() */
	{
		__u16 hist_small[4] = { 16, 0, 0, 0 };
		__u16 hist_large[4] = { 0, 0, 8, 8 };

		/* V8/V9: DNS small -> CONTROL (1, 34); jumbo 1400B -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 54321, 53, 0, 120, 120,
					     120, 1, 0, hist_small, 1, 0, 120, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		assert(xr_eval_flow_pipeline(force_rt, 17, 54321, 53, 0, 1400, 1400,
					     1400, 1, 0, hist_large, 1, 0, 1400, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V10: NTP small -> CONTROL; bytes > 32768 -> PROXY */
		assert(xr_eval_flow_pipeline(force_rt, 17, 123, 55000, 0, 90, 90,
					     90, 1, 0, hist_small, 1, 0, 90, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		assert(xr_eval_flow_pipeline(force_rt, 17, 123, 55000, 0, 90, 90,
					     90 * 16, 16, 15 * 10000000ULL, hist_small, 8, 8,
					     40000, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V11/V12: CS6 (dscp=48) small -> CONTROL; 1200B -> PROXY */
		assert(xr_eval_flow_pipeline(force_rt, 6, 51234, 22, 48, 96, 96,
					     96, 1, 0, hist_small, 1, 0, 96, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		assert(xr_eval_flow_pipeline(force_rt, 6, 51234, 22, 48, 1200, 1200,
					     1200, 1, 0, hist_large, 1, 0, 1200, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V13: EF (dscp=46) small UDP (<=400B) -> REALTIME (0, 46) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 120, 120,
					     16 * 120, 16, 15 * 15000000ULL, hist_small,
					     8, 8, 1920, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);

		/* V14: EF UDP first-pkt 120B then 1400B, asymmetric (2:14) -> VIDEO (3, 18) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 120, 1400,
					     16 * 120, 16, 15 * 15000000ULL, hist_small,
					     2, 14, 3000, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

		/* V15: EF UDP first-pkt 120B then 1400B, symmetric (8:8) -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 120, 1400,
					     16 * 120, 16, 15 * 15000000ULL, hist_small,
					     8, 8, 3000, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V16: EF UDP first-pkt large 600B, asymmetric (2:14) -> VIDEO (3, 18) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 600, 600,
					     16 * 600, 16, 15 * 15000000ULL, hist_large,
					     2, 14, 9600, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

		/* V17: EF UDP first-pkt large 1400B, symmetric (8:8) -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 1400, 1400,
					     16 * 1400, 16, 15 * 15000000ULL, hist_large,
					     8, 8, 22400, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V18: EF UDP first-pkt 450B then 600B, asymmetric (2:14) -> VIDEO (3, 18) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 450, 600,
					     16 * 500, 16, 15 * 15000000ULL, hist_small,
					     2, 14, 8000, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

		/* V19: EF UDP mid-size 450B (401..512), asymmetric (2:14) -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46, 450, 450,
					     16 * 450, 16, 15 * 15000000ULL, hist_small,
					     2, 14, 7200, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V20: EF TCP (proto=6) large 600B, asymmetric (2:14) -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 6, 40000, 443, 46, 600, 600,
					     16 * 600, 16, 15 * 15000000ULL, hist_large,
					     2, 14, 9600, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V23: DNS (dport=53) + EF (dscp=46) jumbo 1400B asymmetric UDP -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 53, 46, 1400, 1400,
					     16 * 1400, 16, 15 * 15000000ULL, hist_large,
					     2, 14, 22400, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V24: NTP (sport=123) + EF (dscp=46) jumbo 1025B asymmetric UDP -> PROXY (2, 26) */
		assert(xr_eval_flow_pipeline(force_rt, 17, 123, 50000, 46, 1025, 1025,
					     16 * 1025, 16, 15 * 15000000ULL, hist_large,
					     2, 14, 16400, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V25/V26: Sub-microsecond IAT (500ns, 999ns, 1us) EF UDP -> PROXY; 1000us -> REALTIME */
		{
			struct xr_flow_feat_in fin;
			__s32 sub_feat[XR_AIQOS_NUM_FEATURES];
			const __u64 per_pkt_ns[4] = { 500ULL, 999ULL, 1000ULL, 1000000ULL };
			const __u8 exp_cls[4] = {
				XR_AIQOS_CLS_PROXY, XR_AIQOS_CLS_PROXY,
				XR_AIQOS_CLS_PROXY, XR_AIQOS_CLS_REALTIME
			};
			const __u8 exp_dscp[4] = { 26, 26, 26, 46 };
			int k;

			for (k = 0; k < 4; k++) {
				memset(&fin, 0, sizeof(fin));
				fin.proto = 17;
				fin.sample_packets = 16;
				fin.len_sum = 16 * 120;
				fin.len_sq_sum = 16 * 120 * 120;
				fin.len_min = 120;
				fin.len_max = 120;
				fin.len_hist[0] = 16;
				fin.iat_sum_ns = 15ULL * per_pkt_ns[k];
				fin.iat_min_ns = per_pkt_ns[k];
				fin.iat_max_ns = per_pkt_ns[k];
				fin.fwd_packets = 8;
				fin.rev_packets = 8;
				fin.fwd_bytes = 960;
				fin.rev_bytes = 960;
				xr_extract_features(&fin, sub_feat);
				if (k < 3)
					assert(sub_feat[XR_FEAT_IAT_MEAN_US] == 1);
				else
					assert(sub_feat[XR_FEAT_IAT_MEAN_US] == 1000);
				assert(xr_eval_flow_pipeline(force_rt, 17, 40000, 27015, 46,
							     120, 120, 16 * 120, 16,
							     fin.iat_sum_ns, hist_small,
							     8, 8, 1920, sub_feat, &res) == 1);
				assert(res.class_id == exp_cls[k] && res.dscp == exp_dscp[k]);
			}
		}
	}

	/* V21/V22: Full 6-class coverage (DefaultMixed=4 and BulkElephant=5) mirrored 1:1 in Rust */
	{
		struct xr_tree_node force_def[XR_AIQOS_MAX_MODEL_NODES];
		struct xr_tree_node force_bulk[XR_AIQOS_MAX_MODEL_NODES];

		memset(force_def, 0, sizeof(force_def));
		force_def[0].is_leaf = 1;
		force_def[0].leaf_class = XR_AIQOS_CLS_DEFAULT;
		force_def[0].leaf_dscp = XR_AIQOS_DSCP_DEFAULT;
		force_def[0].confidence_pm = 700;
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 6;
		feat[XR_FEAT_LEN_MEAN] = 500;
		assert(xr_eval_model_array(force_def, feat, 4000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_DEFAULT && res.dscp == 0);

		memset(force_bulk, 0, sizeof(force_bulk));
		force_bulk[0].is_leaf = 1;
		force_bulk[0].leaf_class = XR_AIQOS_CLS_BULK;
		force_bulk[0].leaf_dscp = XR_AIQOS_DSCP_BULK;
		force_bulk[0].confidence_pm = 920;
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 6;
		feat[XR_FEAT_LEN_MEAN] = 1450;
		feat[XR_FEAT_HIST_MTU_PM] = 900;
		feat[XR_FEAT_BYTE_ASYM_PM] = 950;
		assert(xr_eval_model_array(force_bulk, feat, 1500000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);
	}

	/*
	 * V27..V35: W3-18 (CANON-067) Micro-Tree V2 cross-language differential vectors
	 * mirrored 1:1 in xr-box/src/micro_ml.rs (both 8-tree builtin V2 forest and
	 * default rule tree).
	 */
	{
		struct xr_tree_node v2[XR_AIQOS_MAX_MODEL_NODES];
		__u16 hist_quic_bulk[4] = { 1, 0, 1, 14 };
		__u32 i;

		memset(v2, 0, sizeof(v2));
		for (i = 0; i < XR_AIQOS_MAX_MODEL_NODES; i++) {
			v2[i].is_leaf = 1;
			v2[i].leaf_class = XR_AIQOS_CLS_DEFAULT;
			v2[i].leaf_dscp = XR_AIQOS_DSCP_DEFAULT;
		}
		/* Tree 0 */
		v2[0] = (struct xr_tree_node){ .feat_idx = XR_FEAT_PROTO, .threshold = 16, .left_idx = 1, .right_idx = 2 };
		v2[1] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 260, .left_idx = 4, .right_idx = 5 };
		v2[2] = (struct xr_tree_node){ .feat_idx = XR_FEAT_HIST_MTU_PM, .threshold = 150, .left_idx = 3, .right_idx = 6 };
		v2[3] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 320, .left_idx = 7, .right_idx = 5 };
		v2[4] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_CONTROL, .leaf_dscp = 34, .confidence_pm = 820 };
		v2[5] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_DEFAULT, .leaf_dscp = 0, .confidence_pm = 550 };
		v2[6] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 780 };
		v2[7] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_REALTIME, .leaf_dscp = 46, .confidence_pm = 880 };
		/* Tree 1 */
		v2[8] = (struct xr_tree_node){ .feat_idx = XR_FEAT_HIST_MTU_PM, .threshold = 650, .left_idx = 1, .right_idx = 2 };
		v2[9] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 950, .left_idx = 3, .right_idx = 4 };
		v2[10] = (struct xr_tree_node){ .feat_idx = XR_FEAT_BYTE_ASYM_PM, .threshold = 650, .left_idx = 5, .right_idx = 6 };
		v2[11] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_DEFAULT, .leaf_dscp = 0, .confidence_pm = 520 };
		v2[12] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 760 };
		v2[13] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 720 };
		v2[14] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 920 };
		/* Tree 2 */
		v2[16] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MAX, .threshold = 320, .left_idx = 1, .right_idx = 2 };
		v2[17] = (struct xr_tree_node){ .feat_idx = XR_FEAT_PROTO, .threshold = 16, .left_idx = 4, .right_idx = 3 };
		v2[18] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_DEFAULT, .leaf_dscp = 0, .confidence_pm = 500 };
		v2[19] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_REALTIME, .leaf_dscp = 46, .confidence_pm = 740 };
		v2[20] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_CONTROL, .leaf_dscp = 34, .confidence_pm = 900 };
		/* Tree 3 */
		v2[24] = (struct xr_tree_node){ .feat_idx = XR_FEAT_PKT_SYM_PM, .threshold = 450, .left_idx = 1, .right_idx = 2 };
		v2[25] = (struct xr_tree_node){ .feat_idx = XR_FEAT_HIST_MTU_PM, .threshold = 700, .left_idx = 3, .right_idx = 4 };
		v2[26] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 300, .left_idx = 5, .right_idx = 6 };
		v2[27] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 720 };
		v2[28] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 880 };
		v2[29] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_REALTIME, .leaf_dscp = 46, .confidence_pm = 840 };
		v2[30] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_PROXY, .leaf_dscp = 26, .confidence_pm = 860 };
		/* Tree 4 */
		v2[32] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 650, .left_idx = 1, .right_idx = 2 };
		v2[33] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 260, .left_idx = 3, .right_idx = 4 };
		v2[34] = (struct xr_tree_node){ .feat_idx = XR_FEAT_IAT_MEAN_US, .threshold = 1200, .left_idx = 5, .right_idx = 6 };
		v2[35] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_CONTROL, .leaf_dscp = 34, .confidence_pm = 760 };
		v2[36] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_PROXY, .leaf_dscp = 26, .confidence_pm = 820 };
		v2[37] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 890 };
		v2[38] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 850 };
		/* Tree 5 (V2): QUIC/HTTP3 Bulk vs Cloud Gaming / VoIP */
		v2[40] = (struct xr_tree_node){ .feat_idx = XR_FEAT_PROTO, .threshold = 16, .left_idx = 1, .right_idx = 2 };
		v2[41] = (struct xr_tree_node){ .feat_idx = XR_FEAT_BYTE_ASYM_PM, .threshold = 750, .left_idx = 5, .right_idx = 6 };
		v2[42] = (struct xr_tree_node){ .feat_idx = XR_FEAT_IAT_MEAN_US, .threshold = 800, .left_idx = 3, .right_idx = 4 };
		v2[43] = (struct xr_tree_node){ .feat_idx = XR_FEAT_HIST_MTU_PM, .threshold = 699, .left_idx = 5, .right_idx = 6 };
		v2[44] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 250, .left_idx = 7, .right_idx = 5 };
		v2[45] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_PROXY, .leaf_dscp = 26, .confidence_pm = 810 };
		v2[46] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 900 };
		v2[47] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_REALTIME, .leaf_dscp = 46, .confidence_pm = 830 };
		/* Tree 6 */
		v2[48] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_SPAN, .threshold = 700, .left_idx = 1, .right_idx = 2 };
		v2[49] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 260, .left_idx = 3, .right_idx = 4 };
		v2[50] = (struct xr_tree_node){ .feat_idx = XR_FEAT_BYTE_ASYM_PM, .threshold = 720, .left_idx = 5, .right_idx = 6 };
		v2[51] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_CONTROL, .leaf_dscp = 34, .confidence_pm = 800 };
		v2[52] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_DEFAULT, .leaf_dscp = 0, .confidence_pm = 540 };
		v2[53] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_PROXY, .leaf_dscp = 26, .confidence_pm = 870 };
		v2[54] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 820 };
		/* Tree 7 */
		v2[56] = (struct xr_tree_node){ .feat_idx = XR_FEAT_IAT_MEAN_US, .threshold = 800, .left_idx = 1, .right_idx = 2 };
		v2[57] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 1050, .left_idx = 3, .right_idx = 4 };
		v2[58] = (struct xr_tree_node){ .feat_idx = XR_FEAT_LEN_MEAN, .threshold = 280, .left_idx = 5, .right_idx = 6 };
		v2[59] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_PROXY, .leaf_dscp = 26, .confidence_pm = 720 };
		v2[60] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_BULK, .leaf_dscp = 8, .confidence_pm = 930 };
		v2[61] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_REALTIME, .leaf_dscp = 46, .confidence_pm = 850 };
		v2[62] = (struct xr_tree_node){ .is_leaf = 1, .leaf_class = XR_AIQOS_CLS_VIDEO, .leaf_dscp = 18, .confidence_pm = 780 };

		/* V27: QUIC/HTTP3 large download -> BULK (5, 8) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 17;
		feat[XR_FEAT_LEN_MEAN] = 1333;
		feat[XR_FEAT_LEN_MAX] = 1380;
		feat[XR_FEAT_LEN_SPAN] = 1300;
		feat[XR_FEAT_HIST_LARGE_PM] = 62;
		feat[XR_FEAT_HIST_MTU_PM] = 875;
		feat[XR_FEAT_IAT_MEAN_US] = 150;
		feat[XR_FEAT_IAT_JITTER_PM] = 400;
		feat[XR_FEAT_PKT_SYM_PM] = 66;
		feat[XR_FEAT_BYTE_ASYM_PM] = 980;
		assert(xr_eval_model_array(v2, feat, 2000000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);
		xr_default_rule_classify(feat, 50000, 443, 2000000ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);

		/* V28: QUIC streaming video -> VIDEO (3, 18) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 17;
		feat[XR_FEAT_LEN_MEAN] = 1200;
		feat[XR_FEAT_LEN_MAX] = 1350;
		feat[XR_FEAT_LEN_SPAN] = 1270;
		feat[XR_FEAT_HIST_LARGE_PM] = 250;
		feat[XR_FEAT_HIST_MTU_PM] = 625;
		feat[XR_FEAT_IAT_MEAN_US] = 4000;
		feat[XR_FEAT_IAT_JITTER_PM] = 400;
		feat[XR_FEAT_PKT_SYM_PM] = 230;
		feat[XR_FEAT_BYTE_ASYM_PM] = 937;
		assert(xr_eval_model_array(v2, feat, 19200ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);
		xr_default_rule_classify(feat, 50000, 443, 19200ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

		/* V29: Cloud gaming low-jitter UDP -> PROXY (2, 26) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 17;
		feat[XR_FEAT_LEN_MEAN] = 900;
		feat[XR_FEAT_LEN_MAX] = 1350;
		feat[XR_FEAT_LEN_SPAN] = 1230;
		feat[XR_FEAT_HIST_LARGE_PM] = 437;
		feat[XR_FEAT_HIST_MTU_PM] = 312;
		feat[XR_FEAT_IAT_MEAN_US] = 8000;
		feat[XR_FEAT_IAT_JITTER_PM] = 200;
		feat[XR_FEAT_PKT_SYM_PM] = 600;
		feat[XR_FEAT_BYTE_ASYM_PM] = 444;
		assert(xr_eval_model_array(v2, feat, 14400ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
		xr_default_rule_classify(feat, 50000, 47998, 14400ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V30: WebRTC audio -> REALTIME (0, 46) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 17;
		feat[XR_FEAT_LEN_MEAN] = 180;
		feat[XR_FEAT_LEN_MAX] = 200;
		feat[XR_FEAT_LEN_SPAN] = 40;
		feat[XR_FEAT_HIST_MED_PM] = 1000;
		feat[XR_FEAT_IAT_MEAN_US] = 20000;
		feat[XR_FEAT_IAT_JITTER_PM] = 200;
		feat[XR_FEAT_PKT_SYM_PM] = 1000;
		feat[XR_FEAT_BYTE_ASYM_PM] = 0;
		assert(xr_eval_model_array(v2, feat, 2880ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);
		xr_default_rule_classify(feat, 50000, 3478, 2880ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_REALTIME && res.dscp == 46);

		/* V31: High-rate spoofed EF QUIC -> demoted non-SP VIDEO (3, 18) */
		assert(xr_eval_flow_pipeline(v2, 17, 50000, 443, 46, 1380, 1380,
					     16 * 1350, 16, 15 * 150000ULL, hist_quic_bulk,
					     2, 14, 22000ULL, feat, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_VIDEO && res.dscp == 18);

		/* V32: Interactive SSH (22) & Interactive RDP (3389) <= 32 KiB -> CONTROL (1, 34) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 6;
		feat[XR_FEAT_LEN_MEAN] = 120;
		feat[XR_FEAT_LEN_MAX] = 160;
		feat[XR_FEAT_LEN_SPAN] = 96;
		feat[XR_FEAT_HIST_SMALL_PM] = 875;
		feat[XR_FEAT_IAT_MEAN_US] = 30000;
		feat[XR_FEAT_PKT_SYM_PM] = 1000;
		feat[XR_FEAT_BYTE_ASYM_PM] = 125;
		assert(xr_eval_model_array(v2, feat, 1920ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		xr_default_rule_classify(feat, 50000, 22, 1920ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);

		/* V33a: High-byte SSH > 32 KiB -> demoted to PROXY (2, 26) */
		assert(xr_eval_model_array(v2, feat, 40000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
		xr_default_rule_classify(feat, 50000, 22, 40000ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V32b/V33b: Interactive RDP (3389) <= 32 KiB -> CONTROL; > 32 KiB -> PROXY */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 6;
		feat[XR_FEAT_LEN_MEAN] = 220;
		feat[XR_FEAT_LEN_MAX] = 300;
		feat[XR_FEAT_LEN_SPAN] = 240;
		feat[XR_FEAT_HIST_SMALL_PM] = 500;
		feat[XR_FEAT_HIST_MED_PM] = 500;
		feat[XR_FEAT_IAT_MEAN_US] = 25000;
		feat[XR_FEAT_PKT_SYM_PM] = 800;
		feat[XR_FEAT_BYTE_ASYM_PM] = 200;
		assert(xr_eval_model_array(v2, feat, 3520ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		xr_default_rule_classify(feat, 50000, 3389, 3520ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_CONTROL && res.dscp == 34);
		assert(xr_eval_model_array(v2, feat, 40000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);
		xr_default_rule_classify(feat, 50000, 3389, 40000ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_PROXY && res.dscp == 26);

		/* V34: PT TCP elephant (51413) -> BULK (5, 8) */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 6;
		feat[XR_FEAT_LEN_MEAN] = 1450;
		feat[XR_FEAT_LEN_MAX] = 1500;
		feat[XR_FEAT_LEN_SPAN] = 1434;
		feat[XR_FEAT_HIST_MTU_PM] = 937;
		feat[XR_FEAT_IAT_MEAN_US] = 120;
		feat[XR_FEAT_PKT_SYM_PM] = 66;
		feat[XR_FEAT_BYTE_ASYM_PM] = 980;
		assert(xr_eval_model_array(v2, feat, 1740000ULL, &res) == 1);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);
		xr_default_rule_classify(feat, 50000, 51413, 1740000ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_BULK && res.dscp == 8);

		/* V35: High-jitter UDP small packet (jitter=2000 > 1500) -> DEFAULT (4, 0), NOT SP */
		memset(feat, 0, sizeof(feat));
		feat[XR_FEAT_PROTO] = 17;
		feat[XR_FEAT_LEN_MEAN] = 180;
		feat[XR_FEAT_IAT_MEAN_US] = 20000;
		feat[XR_FEAT_IAT_JITTER_PM] = 2000;
		feat[XR_FEAT_PKT_SYM_PM] = 1000;
		xr_default_rule_classify(feat, 50000, 3478, 2880ULL, &res);
		assert(res.class_id == XR_AIQOS_CLS_DEFAULT && res.dscp == 0);
	}
}

static void test_l2_vlan_pppoe_key_isolation(void)
{
	__u16 vlan_tci = 0xFFFF, inner_tci = 0xFFFF, pppoe_sid = 0xFFFF, pad = 0xFFFF;
	__u16 raw[2] = { 0, 0 };

	/* 1. Untagged non-PPPoE -> all L2 key fields zero */
	xr_pack_l2_flow_key(0, raw, 0, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 0 && inner_tci == 0 && pppoe_sid == 0 && pad == 0);

	/* 2. Single VLAN: PCP/DEI asymmetry (PCP=3 vs PCP=5 DEI=1) must map to same 12-bit VID */
	raw[0] = (3U << 13) | 100U;
	xr_pack_l2_flow_key(1, raw, 0, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 100U && inner_tci == 0U && pppoe_sid == 0U && pad == 0U);
	raw[0] = (5U << 13) | (1U << 12) | 100U;
	xr_pack_l2_flow_key(1, raw, 0, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 100U && inner_tci == 0U);

	/* 3. Different VIDs isolate flows */
	raw[0] = (5U << 13) | 200U;
	xr_pack_l2_flow_key(1, raw, 0, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 200U);

	/* 4. QinQ (e.g. hw-stripped outer VLAN + inner VLAN) + PPPoE session ID */
	raw[0] = (7U << 13) | 10U;
	raw[1] = (2U << 13) | (1U << 12) | 300U;
	xr_pack_l2_flow_key(2, raw, 0x1234U, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 10U && inner_tci == 300U && pppoe_sid == 0x1234U && pad == 0U);

	/* 5. Distinct PPPoE session IDs on identical QinQ isolate flows */
	xr_pack_l2_flow_key(2, raw, 0x5678U, &vlan_tci, &inner_tci, &pppoe_sid, &pad);
	assert(vlan_tci == 10U && inner_tci == 300U && pppoe_sid == 0x5678U && pad == 0U);
}

static void test_anomaly_fingerprint_and_immune_wall(void)
{
	struct xr_flow_event e;
	struct xr_anomaly_verdict v;
	char buf[XR_FLOWSENSE_JSON_MAX];
	int n;

	/* Null safety */
	assert(xr_detect_anomaly_fingerprint(NULL, &v) == XR_ANOM_NONE);
	assert(xr_detect_anomaly_fingerprint(&e, NULL) == XR_ANOM_NONE);
	assert(xr_immune_wall_decide(NULL, 100, 0, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_NONE);

	/* 1. SYN Flood detection: TCP, rev=0, fwd>=8, len_mean<=80, 0<iat<=2000us */
	fill_event(&e, 4, 6);
	e.sample_packets = 16;
	e.packets = 16;
	e.fwd_packets = 16;
	e.rev_packets = 0;
	e.len_sum = 16 * 60;
	e.iat_sum_ns = 15 * 500000ULL; /* 500 us */
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_SYN_FLOOD);
	assert(v.kind == XR_ANOM_SYN_FLOOD && v.len_mean == 60 && v.iat_mean_us == 500);
	assert(strcmp(xr_anomaly_kind_name(v.kind), "syn_flood") == 0);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0 && strstr(buf, "\"anomaly\":\"syn_flood\"") != NULL);
	/* ENOSPC truncation check with anomaly field */
	assert(xr_flow_event_to_json(&e, buf, (size_t)n) == -ENOSPC);

	/* 2. UDP Amplification Storm: UDP, rev=0, fwd>=8, len_mean>=512, 0<iat<=5000us */
	fill_event(&e, 4, 17);
	e.sport = htons(53);
	e.dport = htons(45000);
	e.sample_packets = 10;
	e.packets = 10;
	e.fwd_packets = 10;
	e.rev_packets = 0;
	e.len_sum = 10 * 1200;
	e.iat_sum_ns = 9 * 1000000ULL; /* 1000 us */
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_UDP_AMP_STORM);
	assert(v.kind == XR_ANOM_UDP_AMP_STORM && v.len_mean == 1200 && v.iat_mean_us == 1000);
	assert(strcmp(xr_anomaly_kind_name(v.kind), "udp_amp") == 0);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0 && strstr(buf, "\"anomaly\":\"udp_amp\"") != NULL);

	/* 3. Small-Packet Flood: UDP (or TCP 81..128B), rev=0, fwd>=12, len_mean<=128, 0<iat<=500us */
	fill_event(&e, 4, 17);
	e.sample_packets = 16;
	e.packets = 16;
	e.fwd_packets = 16;
	e.rev_packets = 0;
	e.len_sum = 16 * 64;
	e.iat_sum_ns = 15 * 200000ULL; /* 200 us */
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_SMALL_PKT_FLOOD);
	assert(v.kind == XR_ANOM_SMALL_PKT_FLOOD && v.len_mean == 64 && v.iat_mean_us == 200);
	assert(strcmp(xr_anomaly_kind_name(v.kind), "small_pkt_flood") == 0);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0 && strstr(buf, "\"anomaly\":\"small_pkt_flood\"") != NULL);

	/* Sub-microsecond IAT (500ns -> floored to 1us) still triggers small-pkt flood */
	e.iat_sum_ns = 15 * 500ULL;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_SMALL_PKT_FLOOD);
	assert(v.iat_mean_us == 1U);

	/* 4. Anti-false-positive guardrails */
	/* 4a. Bidirectional Gaming/VoIP UDP (rev_packets > 0, iat >= 2000us) -> NONE */
	fill_event(&e, 4, 17);
	e.sample_packets = 16;
	e.fwd_packets = 8;
	e.rev_packets = 8;
	e.len_sum = 16 * 100;
	e.iat_sum_ns = 15 * 15000000ULL; /* 15 ms */
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);
	n = xr_flow_event_to_json(&e, buf, sizeof(buf));
	assert(n > 0 && strstr(buf, "\"anomaly\":\"none\"") != NULL);

	/* 4b. Normal DNS/NTP control flow (bidirectional or low-pkt) -> NONE */
	fill_event(&e, 4, 17);
	e.sport = htons(53000);
	e.dport = htons(53);
	e.sample_packets = 2;
	e.fwd_packets = 1;
	e.rev_packets = 1;
	e.len_sum = 2 * 72;
	e.iat_sum_ns = 1 * 2000000ULL;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);
	/* Unanswered low-packet DNS retry (fwd=4 < 8) -> NONE */
	e.sample_packets = 4;
	e.fwd_packets = 4;
	e.rev_packets = 0;
	e.len_sum = 4 * 72;
	e.iat_sum_ns = 3 * 100000ULL;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);

	/* 4c. Normal bulk TCP download with reverse ACKs -> NONE */
	fill_event(&e, 4, 6);
	e.sample_packets = 16;
	e.fwd_packets = 14;
	e.rev_packets = 2;
	e.len_sum = 16 * 1400;
	e.iat_sum_ns = 15 * 100000ULL;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);

	/* 4d. Zero IAT (iat_sum_ns == 0) -> NONE */
	fill_event(&e, 4, 6);
	e.sample_packets = 16;
	e.fwd_packets = 16;
	e.rev_packets = 0;
	e.len_sum = 16 * 60;
	e.iat_sum_ns = 0;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);

	/* 4e. Zero mean length (len_sum == 0) -> NONE */
	fill_event(&e, 4, 6);
	e.sample_packets = 16;
	e.fwd_packets = 16;
	e.rev_packets = 0;
	e.len_sum = 0;
	e.iat_sum_ns = 15 * 400000ULL;
	assert(xr_detect_anomaly_fingerprint(&e, &v) == XR_ANOM_NONE);

	/* 5. PPE 16K independent aging waterline protection & blackhole quota */
	assert(xr_ppe_waterline_state(0) == XR_PPE_WATERLINE_OK);
	assert(xr_ppe_waterline_state(799) == XR_PPE_WATERLINE_OK);
	assert(xr_ppe_waterline_state(800) == XR_PPE_WATERLINE_WARN);
	assert(xr_ppe_waterline_state(899) == XR_PPE_WATERLINE_WARN);
	assert(xr_ppe_waterline_state(900) == XR_PPE_WATERLINE_CRIT);
	assert(xr_ppe_waterline_state(1000) == XR_PPE_WATERLINE_CRIT);

	v.kind = XR_ANOM_SYN_FLOOD;
	/* ok (<800): allows up to max_blackholes (256) */
	assert(xr_immune_wall_decide(&v, 500, 0, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE);
	assert(xr_immune_wall_decide(&v, 799, 255, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE);
	assert(xr_immune_wall_decide(&v, 799, 256, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_LOG_ONLY);
	/* warn (800..899): tightens quota to max/4 capped at 64 */
	assert(xr_immune_wall_decide(&v, 800, 63, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE);
	assert(xr_immune_wall_decide(&v, 800, 64, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_LOG_ONLY);
	assert(xr_immune_wall_decide(&v, 899, 64, 512) == XR_IMMUNE_ACT_LOG_ONLY);
	assert(xr_immune_wall_decide(&v, 899, 63, 512) ==
	       XR_IMMUNE_ACT_BLACKHOLE_CANDIDATE);
	/* crit (>=900): immediately refuses new PPE blackhole entries */
	assert(xr_immune_wall_decide(&v, 900, 0, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_LOG_ONLY);
	assert(xr_immune_wall_decide(&v, 1000, 0, XR_IMMUNE_MAX_BLACKHOLE_ENTRIES) ==
	       XR_IMMUNE_ACT_LOG_ONLY);
	/* max_blackholes == 0 -> LOG_ONLY */
	assert(xr_immune_wall_decide(&v, 100, 0, 0) == XR_IMMUNE_ACT_LOG_ONLY);

	/* 6. PPE summary reader (valid, clamp, missing, symlink, malformed, truncated) + counter */
	{
		char dir_tpl[] = "/tmp/xr-flow-test-immune-XXXXXX";
		char *dir = mkdtemp(dir_tpl);
		char summary_path[256], link_path[256];
		unsigned int pm = 999U;
		FILE *fp;
		struct xr_flowsense_output out;
		struct xr_flowsense_config cfg = {
			.run_dir = dir,
			.no_log = true,
			.ppe_summary_path = summary_path,
		};

		assert(dir != NULL);
		snprintf(summary_path, sizeof(summary_path), "%s/summary", dir);
		snprintf(link_path, sizeof(link_path), "%s/summary.lnk", dir);

		/* Missing file -> try_read -ENOENT, wrapper Fail-Open 0 */
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == -ENOENT);
		assert(xr_flowsense_read_ppe_util_permille(summary_path) == 0U);

		/* Valid debugfs-style summary file */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fprintf(fp, "sram_entries: 16384\n"
			    "sram_util_permille: 850\n"
			    "waterline_state: warn\n");
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == 0);
		assert(pm == 850U);
		assert(xr_flowsense_read_ppe_util_permille(summary_path) == 850U);

		/* Out-of-range (>1000) clamped to 1000 */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fprintf(fp, "sram_util_permille: 1500\n");
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == 0);
		assert(pm == 1000U);

		/* Negative value rejected (-EINVAL -> Fail-Open 0) */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fprintf(fp, "sram_util_permille: -50\n");
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == -EINVAL);
		assert(xr_flowsense_read_ppe_util_permille(summary_path) == 0U);

		/* Trailing garbage (850abc) rejected (-EINVAL -> Fail-Open 0) */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fprintf(fp, "sram_util_permille: 850abc\n");
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == -EINVAL);
		assert(xr_flowsense_read_ppe_util_permille(summary_path) == 0U);

		/* Empty / missing-key file rejected (-ENOENT -> Fail-Open 0) */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == -ENOENT);

		/* 4096-byte truncated boundary line rejected (-EMSGSIZE -> Fail-Open 0) */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		{
			size_t i;

			for (i = 0; i < 4073; i++)
				fputc(i == 4072 ? '\n' : 'x', fp);
			fprintf(fp, "sram_util_permille: 999\n");
		}
		fclose(fp);
		assert(xr_flowsense_try_read_ppe_util_permille(summary_path, &pm) == -EMSGSIZE);
		assert(xr_flowsense_read_ppe_util_permille(summary_path) == 0U);

		/* Restore valid summary for symlink & open tests */
		fp = fopen(summary_path, "w");
		assert(fp != NULL);
		fprintf(fp, "sram_util_permille: 850\n");
		fclose(fp);

		/* Symlink must be refused (-ELOOP -> Fail-Open 0) */
		assert(symlink(summary_path, link_path) == 0);
		assert(xr_flowsense_try_read_ppe_util_permille(link_path, &pm) == -ELOOP);
		assert(xr_flowsense_read_ppe_util_permille(link_path) == 0U);

		/* Publish increments anomaly_events only on anomalous flows */
		assert(xr_flowsense_output_open(&out, &cfg) == 0);
		assert(strcmp(out.ppe_summary_path, summary_path) == 0);
		fill_event(&e, 4, 6);
		e.sample_packets = 16;
		e.fwd_packets = 10;
		e.rev_packets = 6;
		assert(xr_flowsense_publish(&out, &e) > 0);
		assert(out.events == 1 && out.anomaly_events == 0);

		e.fwd_packets = 16;
		e.rev_packets = 0;
		e.len_sum = 16 * 60;
		e.iat_sum_ns = 15 * 400000ULL;
		assert(xr_flowsense_publish(&out, &e) > 0);
		assert(out.events == 2 && out.anomaly_events == 1);

		xr_flowsense_output_close(&out);
		unlink(link_path);
		unlink(summary_path);
		rmdir(dir);
	}
}

int main(void)
{
	test_abi_contract_c();
	test_microtree_6classes_and_guardrails();
	test_failopen_watchdog();
	test_ecn_preservation();
	test_json_v4();
	test_json_v6();
	test_bounded_log_rotation();
	test_socket_stream_and_nolog();
	test_socket_eagain_no_kick();
	test_invalid_event();
	test_hash_gc_sweep_mock();
	test_lan_subnet_matching();
	test_ready_mark_and_gate_semantics();
	test_cross_language_differential_vectors();
	test_l2_vlan_pppoe_key_isolation();
	test_anomaly_fingerprint_and_immune_wall();
	printf("test_flowsense: all 16 test suites passed\n");
	return 0;
}
