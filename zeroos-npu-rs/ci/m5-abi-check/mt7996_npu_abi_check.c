/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Wave 2 Neon 6 — M5 mt7996/npu.c C11 _Static_assert Cross-Check Stub
 *
 * Simultaneously includes:
 *   1. Main-repo single-source generated ABI header:
 *      zeroos-npu-rs/generated/airoha_npu_abi_gen.h
 *   2. Active OpenWrt mt76/mt7996 kernel headers:
 *      linux/soc/airoha/airoha_offload.h  (via mt7996/mt7996.h)
 *      mt7996/mt7996.h
 *
 * Cross-checks sizeof, offsetof, and enum discriminants across the Rust N0
 * single-source ABI and the C mt7996/airoha_offload kernel driver headers.
 */

#include "mt7996/mt7996.h"
#include "airoha_npu_abi_gen.h"

/* -------------------------------------------------------------------------
 * 1. RX / TX DMA Descriptor Layout Parity (airoha_offload.h vs N0 gen.h)
 * ------------------------------------------------------------------------- */
_Static_assert(sizeof(struct airoha_npu_rx_dma_desc) ==
	       sizeof(struct airoha_abi_rx_dma_desc),
	       "RX DMA desc sizeof mismatch between mt76/airoha_offload.h and N0");
_Static_assert(offsetof(struct airoha_npu_rx_dma_desc, ctrl) ==
	       offsetof(struct airoha_abi_rx_dma_desc, ctrl),
	       "rx_dma_desc.ctrl offset mismatch");
_Static_assert(offsetof(struct airoha_npu_rx_dma_desc, info) ==
	       offsetof(struct airoha_abi_rx_dma_desc, info),
	       "rx_dma_desc.info offset mismatch");
_Static_assert(offsetof(struct airoha_npu_rx_dma_desc, data) ==
	       offsetof(struct airoha_abi_rx_dma_desc, data),
	       "rx_dma_desc.data offset mismatch");
_Static_assert(offsetof(struct airoha_npu_rx_dma_desc, addr) ==
	       offsetof(struct airoha_abi_rx_dma_desc, addr),
	       "rx_dma_desc.addr offset mismatch");
_Static_assert(offsetof(struct airoha_npu_rx_dma_desc, rsv) ==
	       offsetof(struct airoha_abi_rx_dma_desc, rsv),
	       "rx_dma_desc.rsv offset mismatch");

_Static_assert(NPU_TXWI_LEN == 192u, "NPU_TXWI_LEN must be 192");
_Static_assert(NPU_NUM_CORES == 8u, "NPU_NUM_CORES must be 8");
_Static_assert(sizeof(struct airoha_npu_tx_dma_desc) ==
	       sizeof(struct airoha_abi_tx_dma_desc),
	       "TX DMA desc sizeof mismatch between mt76/airoha_offload.h and N0");
_Static_assert(offsetof(struct airoha_npu_tx_dma_desc, ctrl) ==
	       offsetof(struct airoha_abi_tx_dma_desc, ctrl),
	       "tx_dma_desc.ctrl offset mismatch");
_Static_assert(offsetof(struct airoha_npu_tx_dma_desc, addr) ==
	       offsetof(struct airoha_abi_tx_dma_desc, addr),
	       "tx_dma_desc.addr offset mismatch");
_Static_assert(offsetof(struct airoha_npu_tx_dma_desc, rsv) ==
	       offsetof(struct airoha_abi_tx_dma_desc, rsv),
	       "tx_dma_desc.rsv offset mismatch");
_Static_assert(offsetof(struct airoha_npu_tx_dma_desc, txwi) ==
	       offsetof(struct airoha_abi_tx_dma_desc, txwi),
	       "tx_dma_desc.txwi offset mismatch");

/* -------------------------------------------------------------------------
 * 2. NPU W3/Q8 Event Payload Parity:
 *    mt7996_npu_emlsr_event (mt7996.h) == airoha_npu_event (airoha_offload.h)
 *                                      == airoha_abi_npu_event (N0 gen.h)
 * ------------------------------------------------------------------------- */
_Static_assert(sizeof(struct mt7996_npu_emlsr_event) ==
	       sizeof(struct airoha_abi_npu_event),
	       "mt7996_npu_emlsr_event sizeof mismatch vs N0");
_Static_assert(sizeof(struct airoha_npu_event) ==
	       sizeof(struct airoha_abi_npu_event),
	       "airoha_npu_event sizeof mismatch vs N0");

#define CHECK_NPU_EVT_FIELD(field)                                            \
	_Static_assert(offsetof(struct mt7996_npu_emlsr_event, field) ==      \
		       offsetof(struct airoha_abi_npu_event, field),          \
		       "mt7996_npu_emlsr_event." #field " offset mismatch");  \
	_Static_assert(offsetof(struct airoha_npu_event, field) ==            \
		       offsetof(struct airoha_abi_npu_event, field),          \
		       "airoha_npu_event." #field " offset mismatch")

CHECK_NPU_EVT_FIELD(type);
CHECK_NPU_EVT_FIELD(seq);
CHECK_NPU_EVT_FIELD(hart);
CHECK_NPU_EVT_FIELD(state);
CHECK_NPU_EVT_FIELD(wcid);
CHECK_NPU_EVT_FIELD(link_id);
CHECK_NPU_EVT_FIELD(band);
CHECK_NPU_EVT_FIELD(reason);
CHECK_NPU_EVT_FIELD(gen);
CHECK_NPU_EVT_FIELD(mld);
CHECK_NPU_EVT_FIELD(flags);
CHECK_NPU_EVT_FIELD(bypass_mask);
CHECK_NPU_EVT_FIELD(tx_inflight);
CHECK_NPU_EVT_FIELD(tx_done_delta);
CHECK_NPU_EVT_FIELD(ba_epoch);
CHECK_NPU_EVT_FIELD(stall_ticks);
CHECK_NPU_EVT_FIELD(mcause);
CHECK_NPU_EVT_FIELD(mepc);
CHECK_NPU_EVT_FIELD(mtval);
CHECK_NPU_EVT_FIELD(ra);
CHECK_NPU_EVT_FIELD(sp);
CHECK_NPU_EVT_FIELD(live_pc);
CHECK_NPU_EVT_FIELD(live_sp);
#undef CHECK_NPU_EVT_FIELD

/* -------------------------------------------------------------------------
 * 3. Wi-Fi Mailbox 34 SET / 11 GET Command Discriminants
 * ------------------------------------------------------------------------- */
_Static_assert(WLAN_FUNC_SET_WAIT_PCIE_ADDR == 0, "WLAN SET[0] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DESC == 1, "WLAN SET[1] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_NPU_INIT_DONE == 2, "WLAN SET[2] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DEL_STA == 6, "WLAN SET[6] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_FAST_FLAG == 17, "WLAN SET[17] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_RING_PCIE_ADDR == 19, "WLAN SET[19] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_BUF_SPACE_HW_BASE == 21, "WLAN SET[21] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_RX_RING_FOR_TXDONE_HW_BASE == 22, "WLAN SET[22] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TOKEN_ID_SIZE == 33, "WLAN SET[33] count mismatch");

_Static_assert(WLAN_FUNC_GET_WAIT_NPU_INFO == 0, "WLAN GET[0] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_RXDESC_BASE == 4, "WLAN GET[4] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_NPU_VERSION == 10, "WLAN GET[10] count mismatch");

/* -------------------------------------------------------------------------
 * 4. Controlled RO / WR DRAM Window Enum Parity (airoha_offload.h vs N0)
 * ------------------------------------------------------------------------- */
#if (IS_BUILTIN(CONFIG_NET_AIROHA_NPU) || IS_MODULE(CONFIG_NET_AIROHA_NPU))
_Static_assert((int)AIROHA_NPU_RO_TLM_RING == (int)AIROHA_RO_TLM_RING,
	       "RO_TLM_RING enum mismatch");
_Static_assert((int)AIROHA_NPU_RO_TR471 == (int)AIROHA_RO_TR471,
	       "RO_TR471 enum mismatch");
_Static_assert((int)AIROHA_NPU_RO_SHARED_STATE == (int)AIROHA_RO_SHARED_STATE,
	       "RO_SHARED_STATE enum mismatch");
_Static_assert((int)AIROHA_NPU_RO_NDBG == (int)AIROHA_RO_NDBG,
	       "RO_NDBG enum mismatch");

_Static_assert((int)AIROHA_NPU_WR_FASTTAB_CMD == (int)AIROHA_WR_FASTTABLE_CMD,
	       "WR_FASTTABLE_CMD enum mismatch");
_Static_assert((int)AIROHA_NPU_WR_AOT_SLOT == (int)AIROHA_WR_AOT_SLOT,
	       "WR_AOT_SLOT enum mismatch");
_Static_assert((int)AIROHA_NPU_WR_DP_ARENA_V2 == (int)AIROHA_WR_DP_ARENA_V2,
	       "WR_DP_ARENA_V2 enum mismatch");
#endif

/* Keep translation unit non-empty under strict ISO C11 */
extern int xr1710g_m5_abi_check_tu_anchor;
