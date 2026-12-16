/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * C11 cross-verification harness:
 * Compares generated/airoha_npu_abi_gen.h (emitted from Rust crates/npu-abi-spec)
 * directly against ClankerNPU firmware C headers (npu_w3.h, npu_tlm.h,
 * npu_fasttab.h, npu_aqm.h) and airoha_offload.h wire layouts using
 * aarch64-openwrt-linux-musl-gcc -std=c11 -Wall -Wextra -Werror -fsyntax-only.
 */

#include <stddef.h>
#include <stdint.h>

#include "../generated/airoha_npu_abi_gen.h"

/* Directly include live ClankerNPU C headers (read-only via -I) with AN7581+MT7996 config */
#define AN7581 1
#define MT7996 1
#define MT7996_EAGLE 1
#undef NULL
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wint-to-pointer-cast"
#pragma GCC diagnostic ignored "-Wpointer-to-int-cast"
#include "npu_internal.h"
#include "npu_w3.h"
#include "npu_tlm.h"
#include "npu_fasttab.h"
#include "npu_aqm.h"
#pragma GCC diagnostic pop

/* ---- W3 / eMLSR exact ABI cross-check against ClankerNPU/npu_w3.h ---- */
_Static_assert(sizeof(struct airoha_abi_w3_header) == sizeof(struct w3_header), "w3_header size");
_Static_assert(sizeof(struct airoha_abi_w3_hart) == sizeof(struct w3_hart), "w3_hart size");
_Static_assert(sizeof(struct airoha_abi_w3_ring_ctl) == sizeof(struct w3_ring_ctl), "w3_ring_ctl size");
_Static_assert(sizeof(struct airoha_abi_w3_notify) == sizeof(struct w3_notify), "w3_notify size");
_Static_assert(sizeof(struct airoha_abi_w3_inject) == sizeof(struct w3_inject), "w3_inject size");
_Static_assert(sizeof(struct airoha_abi_w3_sh) == sizeof(struct w3_sh), "w3_sh size");
_Static_assert(offsetof(struct airoha_abi_w3_sh, hs) == offsetof(struct w3_sh, hs), "w3_sh.hs");
_Static_assert(offsetof(struct airoha_abi_w3_sh, ring) == offsetof(struct w3_sh, ring), "w3_sh.ring");
_Static_assert(offsetof(struct airoha_abi_w3_sh, rec) == offsetof(struct w3_sh, rec), "w3_sh.rec");
_Static_assert(offsetof(struct airoha_abi_w3_sh, active_mask) == offsetof(struct w3_sh, active_mask), "w3_sh.active_mask");
_Static_assert(offsetof(struct airoha_abi_w3_sh, inject) == offsetof(struct w3_sh, inject), "w3_sh.inject");
_Static_assert(offsetof(struct airoha_abi_w3_sh, stats) == offsetof(struct w3_sh, stats), "w3_sh.stats");
_Static_assert(sizeof(struct airoha_abi_w3_emlsr_entry) == sizeof(struct w3_emlsr_entry), "w3_emlsr_entry size");

/* ---- Telemetry exact ABI cross-check against ClankerNPU/npu_tlm.h ---- */
_Static_assert(sizeof(struct airoha_abi_tlm_u64) == sizeof(struct tlm_u64), "tlm_u64 size");
_Static_assert(sizeof(struct airoha_abi_tlm_ring_desc) == sizeof(struct tlm_ring_desc), "tlm_ring_desc size");
_Static_assert(sizeof(struct airoha_abi_tlm_rec) == sizeof(struct tlm_rec), "tlm_rec size");
_Static_assert(sizeof(struct airoha_abi_tlm_lane) == sizeof(struct tlm_lane), "tlm_lane size");
_Static_assert(sizeof(struct airoha_abi_tlm_ctl) == sizeof(struct tlm_ctl), "tlm_ctl size");
_Static_assert(offsetof(struct airoha_abi_tlm_ctl, rx_pkts) == offsetof(struct tlm_ctl, rx_pkts), "tlm_ctl.rx_pkts");
_Static_assert(offsetof(struct airoha_abi_tlm_ctl, drop) == offsetof(struct tlm_ctl, drop), "tlm_ctl.drop");
_Static_assert(offsetof(struct airoha_abi_tlm_ctl, hist) == offsetof(struct tlm_ctl, hist), "tlm_ctl.hist");
_Static_assert(offsetof(struct airoha_abi_tlm_ctl, ring) == offsetof(struct tlm_ctl, ring), "tlm_ctl.ring");

/* ---- FastTable exact ABI cross-check against ClankerNPU/npu_fasttab.h ---- */
_Static_assert(sizeof(struct airoha_abi_ft_hdr) == sizeof(struct ft_hdr), "ft_hdr size");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, flags) == offsetof(struct ft_hdr, flags), "ft_hdr.flags");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, v4_lens) == offsetof(struct ft_hdr, v4_lens), "ft_hdr.v4_lens");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, v4_n) == offsetof(struct ft_hdr, v4_n), "ft_hdr.v4_n");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, v6_lens) == offsetof(struct ft_hdr, v6_lens), "ft_hdr.v6_lens");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, v6_n) == offsetof(struct ft_hdr, v6_n), "ft_hdr.v6_n");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, v4_pct) == offsetof(struct ft_hdr, v4_pct), "ft_hdr.v4_pct");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, key_cur) == offsetof(struct ft_hdr, key_cur), "ft_hdr.key_cur");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, key_prev) == offsetof(struct ft_hdr, key_prev), "ft_hdr.key_prev");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, key_gen) == offsetof(struct ft_hdr, key_gen), "ft_hdr.key_gen");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, counters) == offsetof(struct ft_hdr, counters), "ft_hdr.counters");
_Static_assert(offsetof(struct airoha_abi_ft_hdr, reserved) == offsetof(struct ft_hdr, reserved), "ft_hdr.reserved");
_Static_assert(sizeof(struct airoha_abi_ft_v4_slot) == sizeof(struct ft_v4_slot), "ft_v4_slot size");
_Static_assert(sizeof(struct airoha_abi_ft_v6_slot) == sizeof(struct ft_v6_slot), "ft_v6_slot size");
_Static_assert(sizeof(struct airoha_abi_ft_cmd) == sizeof(struct ft_cmd), "ft_cmd size");

/* ---- L4S / AQM exact ABI cross-check against ClankerNPU/npu_aqm.h ---- */
_Static_assert(sizeof(struct airoha_abi_l4s_port_state) == sizeof(struct l4s_port_state), "l4s_port_state size");
_Static_assert(sizeof(struct airoha_abi_l4s_qsample) == sizeof(struct l4s_qsample), "l4s_qsample size");
_Static_assert(AIROHA_NPU_AQM_MIB_MAGIC == AQM_MIB_MAGIC, "AQM_MIB_MAGIC mismatch");
_Static_assert(AIROHA_NPU_AQM_MIB_RSV_MASK == 0x0000FFC0u, "AQM_MIB_RSV_MASK mismatch");

/* ---- Live Linux 7.4-rc4 airoha_offload.h direct include cross-check ---- */
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-parameter"
#include <linux/soc/airoha/airoha_offload.h>
#pragma GCC diagnostic pop

_Static_assert(sizeof(struct airoha_abi_rx_dma_desc) == sizeof(struct airoha_npu_rx_dma_desc), "rx_dma_desc size");
_Static_assert(offsetof(struct airoha_abi_rx_dma_desc, ctrl) == offsetof(struct airoha_npu_rx_dma_desc, ctrl), "rx_dma_desc.ctrl");
_Static_assert(offsetof(struct airoha_abi_rx_dma_desc, info) == offsetof(struct airoha_npu_rx_dma_desc, info), "rx_dma_desc.info");
_Static_assert(offsetof(struct airoha_abi_rx_dma_desc, data) == offsetof(struct airoha_npu_rx_dma_desc, data), "rx_dma_desc.data");
_Static_assert(offsetof(struct airoha_abi_rx_dma_desc, addr) == offsetof(struct airoha_npu_rx_dma_desc, addr), "rx_dma_desc.addr");
_Static_assert(offsetof(struct airoha_abi_rx_dma_desc, rsv) == offsetof(struct airoha_npu_rx_dma_desc, rsv), "rx_dma_desc.rsv");
_Static_assert(sizeof(struct airoha_abi_tx_dma_desc) == sizeof(struct airoha_npu_tx_dma_desc), "tx_dma_desc size");
_Static_assert(offsetof(struct airoha_abi_tx_dma_desc, ctrl) == offsetof(struct airoha_npu_tx_dma_desc, ctrl), "tx_dma_desc.ctrl");
_Static_assert(offsetof(struct airoha_abi_tx_dma_desc, addr) == offsetof(struct airoha_npu_tx_dma_desc, addr), "tx_dma_desc.addr");
_Static_assert(offsetof(struct airoha_abi_tx_dma_desc, rsv) == offsetof(struct airoha_npu_tx_dma_desc, rsv), "tx_dma_desc.rsv");
_Static_assert(offsetof(struct airoha_abi_tx_dma_desc, txwi) == offsetof(struct airoha_npu_tx_dma_desc, txwi), "tx_dma_desc.txwi");
_Static_assert(sizeof(struct airoha_abi_npu_event) == sizeof(struct airoha_npu_event), "airoha_npu_event size");
_Static_assert(offsetof(struct airoha_abi_npu_event, type) == offsetof(struct airoha_npu_event, type), "airoha_npu_event.type");
_Static_assert(offsetof(struct airoha_abi_npu_event, seq) == offsetof(struct airoha_npu_event, seq), "airoha_npu_event.seq");
_Static_assert(offsetof(struct airoha_abi_npu_event, wcid) == offsetof(struct airoha_npu_event, wcid), "airoha_npu_event.wcid");
_Static_assert(offsetof(struct airoha_abi_npu_event, live_sp) == offsetof(struct airoha_npu_event, live_sp), "airoha_npu_event.live_sp");
