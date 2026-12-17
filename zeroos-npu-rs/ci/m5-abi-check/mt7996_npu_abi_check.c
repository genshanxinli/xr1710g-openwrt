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
#ifdef HAVE_MT7996_EMLSR_EVENT
_Static_assert(sizeof(struct mt7996_npu_emlsr_event) ==
	       sizeof(struct airoha_abi_npu_event),
	       "mt7996_npu_emlsr_event sizeof mismatch vs N0");
#endif
_Static_assert(sizeof(struct airoha_npu_event) ==
	       sizeof(struct airoha_abi_npu_event),
	       "airoha_npu_event sizeof mismatch vs N0");

#ifdef HAVE_MT7996_EMLSR_EVENT
#define CHECK_NPU_EVT_FIELD(field)                                            \
	_Static_assert(offsetof(struct mt7996_npu_emlsr_event, field) ==      \
		       offsetof(struct airoha_abi_npu_event, field),          \
		       "mt7996_npu_emlsr_event." #field " offset mismatch");  \
	_Static_assert(offsetof(struct airoha_npu_event, field) ==            \
		       offsetof(struct airoha_abi_npu_event, field),          \
		       "airoha_npu_event." #field " offset mismatch")
#else
#define CHECK_NPU_EVT_FIELD(field)                                            \
	_Static_assert(offsetof(struct airoha_npu_event, field) ==            \
		       offsetof(struct airoha_abi_npu_event, field),          \
		       "airoha_npu_event." #field " offset mismatch")
#endif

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
 * 3. Wi-Fi Mailbox ALL 34 SET (0..33) / ALL 11 GET (0..10) Discriminants
 *    (Wave 5: expanded from 9+3 to 100% 34/34 SET + 11/11 GET parity)
 * ------------------------------------------------------------------------- */
_Static_assert(WLAN_FUNC_SET_WAIT_PCIE_ADDR == 0, "WLAN SET[0] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DESC == 1, "WLAN SET[1] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_NPU_INIT_DONE == 2, "WLAN SET[2] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TRAN_TO_CPU == 3, "WLAN SET[3] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_BA_WIN_SIZE == 4, "WLAN SET[4] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DRIVER_MODEL == 5, "WLAN SET[5] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DEL_STA == 6, "WLAN SET[6] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_DRAM_BA_NODE_ADDR == 7, "WLAN SET[7] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_PKT_BUF_ADDR == 8, "WLAN SET[8] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_IS_TEST_NOBA == 9, "WLAN SET[9] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_FLUSHONE_TIMEOUT == 10, "WLAN SET[10] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_FLUSHALL_TIMEOUT == 11, "WLAN SET[11] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_IS_FORCE_TO_CPU == 12, "WLAN SET[12] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_PCIE_STATE == 13, "WLAN SET[13] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_PCIE_PORT_TYPE == 14, "WLAN SET[14] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_ERROR_RETRY_TIMES == 15, "WLAN SET[15] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_BAR_INFO == 16, "WLAN SET[16] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_FAST_FLAG == 17, "WLAN SET[17] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_NPU_BAND0_ONCPU == 18, "WLAN SET[18] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_RING_PCIE_ADDR == 19, "WLAN SET[19] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_DESC_HW_BASE == 20, "WLAN SET[20] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_BUF_SPACE_HW_BASE == 21, "WLAN SET[21] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_RX_RING_FOR_TXDONE_HW_BASE == 22, "WLAN SET[22] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_PKT_BUF_ADDR == 23, "WLAN SET[23] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_INODE_TXRX_REG_ADDR == 24, "WLAN SET[24] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_INODE_DEBUG_FLAG == 25, "WLAN SET[25] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_INODE_HW_CFG_INFO == 26, "WLAN SET[26] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_INODE_STOP_ACTION == 27, "WLAN SET[27] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_INODE_PCIE_SWAP == 28, "WLAN SET[28] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_RATELIMIT_CTRL == 29, "WLAN SET[29] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_HWNAT_INIT == 30, "WLAN SET[30] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_ARHT_CHIP_INFO == 31, "WLAN SET[31] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TX_BUF_CHECK_ADDR == 32, "WLAN SET[32] mismatch");
_Static_assert(WLAN_FUNC_SET_WAIT_TOKEN_ID_SIZE == 33, "WLAN SET[33] mismatch");

_Static_assert(WLAN_FUNC_GET_WAIT_NPU_INFO == 0, "WLAN GET[0] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_LAST_RATE == 1, "WLAN GET[1] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_COUNTER == 2, "WLAN GET[2] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_DBG_COUNTER == 3, "WLAN GET[3] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_RXDESC_BASE == 4, "WLAN GET[4] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_WCID_DBG_COUNTER == 5, "WLAN GET[5] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_DMA_ADDR == 6, "WLAN GET[6] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_RING_SIZE == 7, "WLAN GET[7] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_NPU_SUPPORT_MAP == 8, "WLAN GET[8] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_MDC_LOCK_ADDRESS == 9, "WLAN GET[9] mismatch");
_Static_assert(WLAN_FUNC_GET_WAIT_NPU_VERSION == 10, "WLAN GET[10] mismatch");

/* -------------------------------------------------------------------------
 * 3b. npu-abi-spec Generated Header Wire-Format Parity (FastTable / TLM / W3 / L4S)
 * ------------------------------------------------------------------------- */
_Static_assert(sizeof(struct airoha_abi_ft_hdr) == 256u, "ft_hdr must be 256 B");
_Static_assert(sizeof(struct airoha_abi_ft_v4_slot) == 8u, "ft_v4_slot must be 8 B");
_Static_assert(sizeof(struct airoha_abi_ft_v6_slot) == 20u, "ft_v6_slot must be 20 B");
_Static_assert(sizeof(struct airoha_abi_ft_cmd) == 64u, "ft_cmd must be 64 B");
_Static_assert(offsetof(struct airoha_abi_ft_cmd, version) == 4u, "ft_cmd.version offset");
_Static_assert(offsetof(struct airoha_abi_ft_cmd, opcode) == 6u, "ft_cmd.opcode offset");
_Static_assert(sizeof(struct airoha_abi_tlm_rec) == 16u, "tlm_rec must be 16 B");
_Static_assert(offsetof(struct airoha_abi_tlm_rec, ts_cycle) == 0u, "tlm_rec.ts_cycle");
_Static_assert(offsetof(struct airoha_abi_tlm_rec, meta) == 4u, "tlm_rec.meta");
_Static_assert(sizeof(struct airoha_abi_tlm_ctl) == 1024u, "tlm_ctl must be 1024 B");
_Static_assert(sizeof(struct airoha_abi_w3_emlsr_entry) == 32u, "w3_emlsr_entry must be 32 B");
_Static_assert(sizeof(struct airoha_abi_l4s_port_state) == 224u, "l4s_port_state must be 224 B");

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
