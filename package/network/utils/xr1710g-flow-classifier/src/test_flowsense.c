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
	assert(sizeof(struct xr_aiqos_cfg) == 32);
	assert(sizeof(struct xr_tree_node) == 16);
	assert(sizeof(struct xr_host_key) == 20);
	assert(sizeof(struct xr_host_action) == 16);
	assert(sizeof(struct xr_host_stats) == 64);
	assert(sizeof(struct xr_flow_metrics) == 64);
	assert(offsetof(struct xr_host_stats, last_seen_ns) == 48);
	assert(XR_AI_QOS_READY_MARK == 0x20000000U);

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
	printf("test_flowsense: all 11 test suites passed\n");
	return 0;
}
