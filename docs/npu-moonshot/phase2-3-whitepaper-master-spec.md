# AN7581 NPU Phase 2–3 Whitepaper Master Specification

- Status: **AUTHORITATIVE / ZERO-CONFLICT**
- Scope: AN7581, 8-hart, 480 KiB Buffer SRAM, 64 KiB Data SRAM, 2 MiB DRAM window
- Variants: `EAGLE=1` (`AN7581 + MT7996 + MT7996_EAGLE`, native RRO v3) and `EAGLE=0` (KITE, `AN7581 + MT7996`)
- Inputs reconciled: `.npu-moonshot-tmp/wave3-research/r01-*.md` … `r10-*.md`
- Rule: this document supersedes conflicting addresses/sizes/MIB numbers in r01–r10. No C source is changed by this document.
- AN7583/AN7552 paths not explicitly listed here remain unchanged; AN7583 has 6 harts and no Hart 6/7, AN7552 has 2 harts.

---

## 0. Conflict Resolution Register (authoritative decisions)

| ID | Conflict | Reports | Authoritative decision |
|---|---|---|---|
| C01 | `NPU_MIB(13)` used by both AQM and fault injection | r03, r05 | MIB13 = AQM/L4S. MIB14 = B6 fault injection. W3 selfheal/eMLSR control = MIB15/16. |
| C02 | Tunnel MIB22..26 vs FastTable MIB22..27 vs stock MIB23 | r04, r06, r03 | MIB23 is stock-reserved (stock writes `0x4321`). Tunnel = 22,24,25,26,27. FastTable = 17,18,19,20,28,29. |
| C03 | FastTable `type 139` in Buffer SRAM vs no Buffer SRAM room | r06, r01 | FastTable is a fixed 16 KiB Data SRAM slab at `0x3E90A400..0x3E90E3FF`. No Buffer SRAM type 139. |
| C04 | Token→wcid map in DRAM `0x6800` (r03) vs reuse of `type 28` high 14 bits (r01) | r01, r03 | Reuse `type 28` (`0x6800`) high 14 bits for wcid; low 2 bits remain `tx_buf_state`. No DRAM token map. `type 28` size unchanged. |
| C05 | Tunnel extension `type 140` = `0x4000` (64 tpl + 256 flows) vs SRAM budget | r04, r01 | Shrink `type 140` to `0x1E00`: 32 templates ×192 B (`0x1800`) + 96 flows ×16 B (`0x600`). Fits with 4 KiB guard. |
| C06 | KITE `type 41` AQM | r01, r03 | KITE has no NPU TX path; `type 41` is **not** allocated when `EAGLE=0`. Only `HAS_AQM_STA_7581` (`AN7581 && WIFI_EAGLE && HAS_NPU_WIFI_TX`) allocates it. |
| C07 | Data SRAM top window claimed by r01/r05/r06/r07 simultaneously | r01, r05, r06, r07 | Unified top window in §1.2. eMLSR compact 256 slots + wcid map; r01 MLO table retired/merged into eMLSR table; telemetry rings and TR-471 page moved to fixed DRAM window `0x841A0000`. |
| C08 | eMLSR 1024×32 B table vs 34 KiB top window | r05 | AN7581 uses compact 256-slot eMLSR table (8 KiB) + `wcid_to_slot[1024]` (1 KiB). Host maps wcid→slot; token→wcid from `type 28`. Slot 255 is reserved on the host and never allocated because `0xFF` is the untracked-map sentinel; usable host slots are 0..254. |
| C09 | r07 telemetry 28 KiB in Data SRAM | r07 | `TLM_CTL` 1 KiB + `TLM_LANE` 4 KiB stay in Data SRAM; `TLM_RING` 16 KiB and `TR471` 4 KiB move to DRAM `0x841A0000..0x841A4FFF` (uncached alias `0x441A...`). |
| C10 | Hart 4 used by AQM/L4S vs Eagle refill | r03 | Hart 4 remains `eagle_rx_refill_loop` in `EAGLE=1`; IDLE in `EAGLE=0`. Hart 5 owns Bridge Ch 1/2 L4S + Ch 3 frag + Ch 4 ext tunnel + Ch 5 ACL/proxy FastTable. |
| C11 | BYPASS candidate Hart 5/6 vs Hart 5 now critical | r05 | AN7581 BYPASS whitelist = **Hart 6 only**. Hart 5/7 are critical: stall reports `NONBYPASSABLE` and escalates to host WDT full-cluster reload. |
| C12 | FastTable mailbox queue 5 slot 6 vs Operator queue 6 slot 6 | r06, r09 | Disjoint: FastTable = queue 5 / func 6; AOT Operator = queue 6 / func 6. Both only on AN7581. |
| C13 | B2 rewrite4 mailbox id 9 vs tunnel ext id 9/10 | r08, r04 | Tunnel func ids 9=`ext_tpl`, 10=`ext_flow`; B2 `TUNNEL_CMD_REWRITE4` moves to id **11**. |
| C14 | PPPoE 2-byte offset claim | r08 | Claimed shift `0x32/0x36 → 0x34/0x38` is rejected by source/byte layout: Session ID is `desc+0x30/0x34`, Length is `desc+0x32/0x36`. Keep offsets; add short-packet bounds guard and regression test. |
| C15 | r05 main P1 table vs AN7581 | r05 | r05 1024×32 direct table applies only to AN7583. AN7581 uses compact 256-slot scheme in §1.2. |
| C16 | r02 `npu_barrier()` is compiler-only | r02 | Mandatory fix: `npu_fence()` emits RISC-V `fence`; all DMA/ring publication points use `npu_fence()`. |

---

## 1. Unified Memory Map

All addresses are byte addresses. `NPU_SRAM_BASE = 0x3E800000` (Buffer SRAM, 480 KiB). `DATA_SRAM_BASE = 0x3E900000` (64 KiB). DRAM window = `0x84000000..0x841FFFFF`.

### 1.1 Buffer SRAM (480 KiB) — `EAGLE=1` final layout

Feature macros assumed enabled: `HAS_AQM_STA_7581` (type 41) and `HAS_TUNNEL_EXT` (type 140). If a feature is disabled, its type is omitted and the following blocks keep their relative order; the static envelope constants in §1.5 cover all four combinations.

| # | addr_type | Offset | Size | End (exclusive) | Purpose |
|---:|---:|---:|---:|---:|---|
| 1 | 138 | `0x000000` | `0x06000` | `0x006000` | bufid pool 12288×u16 |
| 2 | 18 | `0x006000` | `0x06800` | `0x00C800` | tx token ring 13312×u16 |
| 3 | 28 | `0x00C800` | `0x06800` | `0x013000` | tx buffer state; high 14 bit = wcid, low 2 bit = state |
| 4 | 29 | `0x013000` | `0x01000` | `0x014000` | tdma rx ids |
| 5 | 1 | `0x014000` | `0x1D040` | `0x031040` | PCIe descriptor block (MT7996_EAGLE compact bound) |
| 6 | 11 | `0x031040` | `0x00078` | `0x0310B8` | common counter |
| 7 | 10 | `0x0310C0` | `0x003E8` | `0x0314A8` | 2.4G counter |
| 8 | 9 | `0x0314C0` | `0x003E8` | `0x0318A8` | 5G counter |
| 9 | 30 | `0x0318C0` | `0x00100` | `0x0319C0` | reserved block |
| 10 | 25 | `0x0319C0` | `0x00040` | `0x031A00` | indirect cmd state |
| 11 | 31 | `0x031A00` | `0x00601` | `0x032001` | rx sync bitmap 12288/8+1 |
| 12 | 22 | `0x032020` | `0x01008` | `0x033028` | ICV error table |
| 13 | 26 | `0x033040` | `0x00010` | `0x033050` | MSDU page id pool |
| 14 | 132 | `0x033060` | `0x10000` | `0x043060` | TDMA TX ring |
| 15 | 133 | `0x043060` | `0x10000` | `0x053060` | TDMA RX ring |
| 16 | 129 | `0x053060` | `0x13FFF` | `0x06705F` | bridge packet/header area |
| 17 | 2 | `0x067060` | `0x01800` | `0x068860` | band0 full-frame queue |
| 18 | 14 | `0x068860` | `0x00600` | `0x068E60` | band0 multi-seg queue |
| 19 | 3 | `0x068E60` | `0x01800` | `0x06A660` | band1 full-frame queue |
| 20 | 15 | `0x06A660` | `0x00600` | `0x06AC60` | band1 multi-seg queue |
| 21 | 16 | `0x06AC60` | `0x02000` | `0x06CC60` | band0 host TX staging |
| 22 | 17 | `0x06CC60` | `0x02000` | `0x06EC60` | band1 host TX staging |
| 23 | 23 | `0x06EC60` | `0x00400` | `0x06F060` | txdone token ids |
| 24 | 41 | `0x06F060` | `0x06000` | `0x075060` | compact STA-QLimit: sent `0x800`, done `0x800`, aqm `0x3000`, probe `0x2000` |
| 25 | 140 | `0x075060` | `0x01E00` | `0x076E60` | tunnel ext: 32×192 B templates `+0x0000`, 96×16 B flows `+0x1800` |

- EAGLE=1 used (runtime, both features): `0x076E60` = 487,008 B.
- EAGLE=1 free before guard: `0x78000 - 0x76E60 = 0x11A0` = 4,512 B.
- 4 KiB runtime guard: `0x076E60..0x077E60`; residual spare = `0x1A0` = 416 B.
- `type 28` overlay rule: `state_u16 & 0x0003` = tx buffer state; `(state_u16 >> 2) & 0x3FFF` = wcid (`0..1023`, sentinel `0x3FFF`). Only `sta_q_init()` writes the high bits; `np_skb_tx_force_reset()` preserves them.
- `type 41` layout: `+0x0000 sent[1024] u16 (0x800)`, `+0x0800 done[1024] u16 (0x800)`, `+0x1000 aqm[1024]×12 B (0x3000)`, `+0x4000 probe[1024]×8 B (0x2000)`.
- `type 140` layout: `+0x0000 32×192 B` templates (`0x1800`), `+0x1800 96×16 B` flows (`0x600`).
- `type 1` compact bound `0x1D040` is valid **only** for `MT7996_EAGLE` (`EAGLE_TX_RING_ENTRIES_BAND(b)` = 512/1024). Non-`MT7996_EAGLE` eagle variants (e.g. MT7992) keep `type 1 = 0x220C0` and use the stock `0x765A0` envelope; they must not use the EAGLE=1 compact table above and are outside this AN7581 EAGLE=1/KITE freeze.

#### EAGLE=1 feature combinations

| Build flags | Runtime used | Table envelope (`lo+hi+ext`, 32 B aligned) | Envelope + 4 KiB guard | Spare after guard |
|---|---:|---:|---:|---:|
| `AQM=0, EXT=0` | `0x06F060` | `0x06F0A0` | `0x0700A0` | `0x7F60` |
| `AQM=1, EXT=0` | `0x075060` | `0x0750A0` | `0x0760A0` | `0x1F60` |
| `AQM=0, EXT=1` | `0x070E60` | `0x070EA0` | `0x071EA0` | `0x6160` |
| `AQM=1, EXT=1` | `0x076E60` | `0x076EA0` | `0x077EA0` | `0x0160` |

Authoritative invariant for every row: `SRAM_ENVELOPE_MAX + 0x1000 <= 0x78000`; the `AQM=1, EXT=1` row is the binding worst case (envelope spare `0x1160`, after guard `0x0160`; runtime spare after guard `0x01A0`).

### 1.2 Buffer SRAM — `EAGLE=0` (KITE) final layout

KITE baseline 20 blocks are frozen (no type 41). Only optional `type 140` (`HAS_TUNNEL_EXT`) is appended at the aligned baseline end.

| # | addr_type | Offset | Size | End | Purpose |
|---:|---:|---:|---:|---:|---|
| 1 | 138 | `0x000000` | `0x02BC0` | `0x002BC0` | software bufid pool 5600×u16 |
| 2 | 132 | `0x002BC0` | `0x08000` | `0x00ABC0` | TDMA TX ring |
| 3 | 1 | `0x00ABC0` | `0x0C040` | `0x016C00` | PCIe descriptor block |
| 4 | 4 | `0x016C00` | `0x11940` | `0x028540` | BA node pool |
| 5 | 12 | `0x028540` | `0x00FA0` | `0x0294E0` | reorder primary |
| 6 | 13 | `0x0294E0` | `0x02710` | `0x02BBF0` | reorder secondary |
| 7 | 11 | `0x02BC00` | `0x00078` | `0x02BC78` | common counter |
| 8 | 129 | `0x02BC80` | `0x13FFF` | `0x03FC7F` | bridge |
| 9 | 8 | `0x03FC80` | `0x08340` | `0x047FC0` | band0 ba_table |
| 10 | 6 | `0x047FC0` | `0x00C04` | `0x048BC4` | band0 rxd bufid |
| 11 | 3 | `0x048BE0` | `0x01020` | `0x049C00` | band0 pinode ring |
| 12 | 15 | `0x049C00` | `0x00600` | `0x04A200` | band0 rxnode ring |
| 13 | 21 | `0x04A200` | `0x06400` | `0x050600` | pipeline queue |
| 14 | 10 | `0x050600` | `0x003E8` | `0x0509E8` | band0 counter |
| 15 | 20 | `0x050A00` | `0x00400` | `0x050E00` | band0 wcid counter |
| 16 | 7 | `0x050E00` | `0x08340` | `0x059140` | band1 ba_table |
| 17 | 2 | `0x059140` | `0x02020` | `0x05B160` | band1 pinode ring |
| 18 | 14 | `0x05B160` | `0x00600` | `0x05B760` | band1 rxnode ring |
| 19 | 9 | `0x05B760` | `0x003E8` | `0x05BB48` | band1 counter |
| 20 | 19 | `0x05BB60` | `0x00400` | `0x05BF60` | band1 wcid counter |
| 21 | 140 | `0x05BF60` | `0x01E00` | `0x05DD60` | optional tunnel ext (only if `HAS_TUNNEL_EXT`) |

- EAGLE=0 baseline runtime: `0x05BF60` = 376,672 B; envelope `0x05D020`.
- EAGLE=0 + EXT runtime: `0x05DD60`; envelope `0x05EE20`; +4 KiB guard `0x05FE20 <= 0x78000`; spare `0x181E0`.

### 1.3 Data SRAM (64 KiB: `0x3E900000..0x3E90FFFF`)

| Start | End (exclusive) | Size | Region / owner | Notes |
|---|---:|---:|---:|---|
| `0x3E900000` | `0x3E903D98` (EAGLE) / `0x3E903D44` (KITE) | — | `.data + .bss` | current build; must stay below `0x3E904000` |
| `0x3E903D98` | `0x3E904000` | `0x268` (EAGLE) | slack | no new persistent arrays |
| `0x3E904000` | `0x3E906000` | `0x2000` | `OP_SCRATCH` (Hart6/operator) | 8 KiB; host `0x1E904000` |
| `0x3E906000` | `0x3E906800` | `0x0800` | guard | zeroed, never allocated |
| `0x3E906800` | `0x3E907800` | `0x1000` | NDBG layout 1 | unchanged; host offset `0x6800` |
| `0x3E907800` | `0x3E908000` | `0x0800` | W3 control (`struct w3_sh`) | magic `0x57334831`, version 1 |
| `0x3E908000` | `0x3E90A000` | `0x2000` | eMLSR compact table | 256 × 32 B, indexed by slot |
| `0x3E90A000` | `0x3E90A400` | `0x0400` | `wcid_to_slot[1024]` | u8; `0xFF` = untracked |
| `0x3E90A400` | `0x3E90E400` | `0x4000` | FastTable slab | 16 KiB: 256 B `ft_hdr` + v4/v6 buckets |
| `0x3E90E400` | `0x3E90E800` | `0x0400` | `TLM_CTL` | telemetry header/ring descriptors/aggregates |
| `0x3E90E800` | `0x3E90F800` | `0x1000` | `TLM_LANE` | 16 lanes × 256 B |
| `0x3E90F800` | `0x3E90FA00` | `0x0200` | L4S per-port/per-queue state | 2 ports × state + 4×16 queue samples |
| `0x3E90FA00` | `0x3E910000` | `0x0600` | guard | must remain zero |

- `OP_SCRATCH` offsets (`0x3E904000 + off`): `0x0000 OP_CTRL` (64 B), `0x0040 OP_MBOX` (64 B), `0x0080 OP_SLOT[4]` (4×32 B), `0x0100 OP_CTX` (0x140), `0x0240 OP_RESULT` (64 B), `0x0280 OP_TRAP` (64 B), `0x0300 OP_SAVE` (256 B), `0x0400 OP_STACK` (4 KiB, top `0x3E905400`), `0x1400 OP_EVT` (512 B), `0x1600 OP_WORK` (1 KiB), `0x1A00 OP_MARK` (1 KiB), `0x1E00 OP_GUARD` (512 B); end `0x3E906000`.
- eMLSR entry (32 B): host-owned `host_ctl`, `host_meta`, `host_ba_epoch`, `host_ba_state`; firmware-owned `fw_sent`, `fw_done`, `fw_state`, `fw_progress`. The host never clears the firmware-owned words and only reuses an unarmed slot whose firmware state is idle. `host_ctl[23:8]` carries the 16-bit host generation; STALL/CLEAR events echo it in `rec->b` together with the MLD index in `rec->b[27:16]`.
- `w3_emlsr` slot index = `wcid_to_slot[wcid]`; `type 28` supplies token→wcid. Host allocates only slots 0..254; slot 255 is never armed.
- `TLM_CTL` contains `ring[16]` descriptors pointing to DRAM `TLM_RING_BASE`; no ring storage in Data SRAM.
- TR-471 control page is **not** in Data SRAM; see §1.4.

### 1.4 DRAM map (`0x84000000..0x841FFFFF`, 2 MiB)

| Start | End (exclusive) | Size | Region | Access / notes |
|---|---:|---:|---:|---|
| `0x84000000` | `__image_end` (~`0x8400D000`) | — | `.text + .rodata`, loaded `npu_rv32.bin` | cached |
| `__stack_base` | `__stack7` (~`0x8402CF60`) | 8×`0x4000` | per-hart stacks | 16 KiB/hart |
| `0x84180000` | `0x841A0000` | `0x20000` | AOT operator slots 0..3 | 4 × 32 KiB; NPU cached `0x84180000`, uncached `0x44180000`; host physical `0x84180000` |
| `0x841A0000` | `0x841A4000` | `0x4000` | `TLM_RING` | 16 lanes × 64 records × 16 B; uncached alias `0x441A0000` |
| `0x841A4000` | `0x841A5000` | `0x1000` | `TR471` control page | magic `0x54523731` (`TR71`); uncached alias `0x441A4000`; host debugfs `tr471` is 0600 and accepts `start [key=value ...]`, `stop`, `clear` (writes/validates config then bumps `cmd_gen` only when `ack_gen` has caught up) |
| `0x841A5000` | `0x84200000` | `0x5B000` | reserved/guard | no v1 allocation |

- AOT slot format: `0x0000 op_slot_hdr` (128 B), `0x0080 OPVF cert` (128 B), `0x0100 code` (max `0x6F00`), `0x7000 rodata` (max `0x1000`); slot CRC covers `[0x0000,0x007C)` + `[0x0080,0x8000)`.
- Host must reserve `0x84180000..0x841A4FFF` out of Linux buddy/page-cache and provide NPU uncached alias mappings. No Flash writes; RAM-only HIL only.
- Linker/runtime assertions: `__stack7 <= 0x84180000`; `OP_SLOT_END == 0x841A0000`; `TLM_RING_BASE == 0x841A0000`; `TR471_BASE == 0x841A4000`; `TR471_BASE + 0x1000 <= 0x84200000`.

### 1.5 Compile-time / linker assertions

#### `link.ld`

```ld
/* Data SRAM fixed regions */
ASSERT(__bss_end < 0x3E904000, "globals overlap operator scratch");
.op_scratch (NOLOAD) 0x3E904000 : {
    __op_scratch_start = .;
    . += 0x2000;
    __op_scratch_end = .;
} > SRAM
ASSERT(__op_scratch_start == 0x3E904000, "op scratch base changed");
ASSERT(__op_scratch_end <= __ndbg_base, "op scratch overlaps NDBG");

.sram_priv (NOLOAD) 0x3E907800 : {
    __sram_priv_start = .;
    . += 0x8800;
    __sram_priv_end = .;
} > SRAM
ASSERT(__sram_priv_start == 0x3E907800, "private SRAM must follow NDBG");
ASSERT(__sram_priv_end == 0x3E910000, "private SRAM must end at 64K SRAM end");

/* DRAM AOT slots / telemetry guard */
ASSERT(__stack7 <= 0x84180000, "stacks overlap AOT operator slots");
```

#### `npu_sram.c` / headers

```c
#define SRAM_BASE        0x3E800000u
#if defined(AN7581)
#define SRAM_SIZE        0x78000u
#elif defined(AN7583)
#define SRAM_SIZE        0x80000u
#elif defined(AN7552)
#define SRAM_SIZE        0x40000u
#endif
#define SRAM_GUARD       0x1000u

#if defined(AN7581) && defined(WIFI_EAGLE)
  #if defined(HAS_AQM_STA_7581) && defined(HAS_TUNNEL_EXT)
    #define SRAM_ENVELOPE_MAX 0x76EA0u
  #elif defined(HAS_AQM_STA_7581)
    #define SRAM_ENVELOPE_MAX 0x750A0u
  #elif defined(HAS_TUNNEL_EXT)
    #define SRAM_ENVELOPE_MAX 0x70EA0u
  #else
    #define SRAM_ENVELOPE_MAX 0x6F0A0u
  #endif
#elif defined(AN7581) && defined(WIFI_KITE)
  #if defined(HAS_TUNNEL_EXT)
    #define SRAM_ENVELOPE_MAX 0x5EE20u
  #else
    #define SRAM_ENVELOPE_MAX 0x5D020u
  #endif
#else
  #define SRAM_ENVELOPE_MAX 0u
#endif

_Static_assert(SRAM_ENVELOPE_MAX + SRAM_GUARD <= 0x78000u,
               "Buffer SRAM envelope + 4KB guard exceeds 0x78000");

#if defined(AN7581) && defined(WIFI_EAGLE)
_Static_assert(0x1D040u == 118848u, "type 1 compact bound mismatch");
_Static_assert(0x1E00u  == 7680u,   "type 140 reduced bound mismatch");
_Static_assert(0x6000u  == 24576u,  "type 41 compact bound mismatch");
#endif
```

- `sram_buf_alloc()` capacity check uses `limit = SRAM_SIZE - SRAM_GUARD`; `if (aligned > limit || size > limit - aligned) return SRAM_ERROR_ADDR;`.
- `type 140` size table entry is added under `HAS_TUNNEL_EXT`; `type 41` under `HAS_AQM_STA_7581` only; no `type 139`.
- `sram_buf_init()` must not clear NDBG counters; `sram_allocs` must equal resident block count after the init-order fix (BUG-04).

#### Data SRAM fixed constants (header assertions)

```c
#define OP_SCRATCH_BASE   0x3E904000u
#define OP_SCRATCH_END    0x3E906000u
#define NDBG_BASE_FIXED   0x3E906800u
#define NDBG_END_FIXED    0x3E907800u
#define W3_BASE           0x3E907800u
#define EMLSR_TABLE_BASE  0x3E908000u
#define WCID_SLOT_BASE    0x3E90A000u
#define FASTTAB_BASE      0x3E90A400u
#define TLM_CTL_BASE      0x3E90E400u
#define TLM_LANE_BASE     0x3E90E800u
#define L4S_STATE_BASE    0x3E90F800u
#define SRAM_PRIV_END     0x3E910000u
_Static_assert(W3_BASE == NDBG_END_FIXED, "W3 must follow NDBG");
_Static_assert(EMLSR_TABLE_BASE + 256u * 32u == WCID_SLOT_BASE, "eMLSR table size");
_Static_assert(WCID_SLOT_BASE + 1024u == FASTTAB_BASE, "wcid map size");
_Static_assert(FASTTAB_BASE + 0x4000u == TLM_CTL_BASE, "fasttable size");
_Static_assert(TLM_CTL_BASE + 0x400u == TLM_LANE_BASE, "TLM_CTL size");
_Static_assert(TLM_LANE_BASE + 16u * 256u == L4S_STATE_BASE, "TLM_LANE size");
_Static_assert(L4S_STATE_BASE + 0x200u <= SRAM_PRIV_END, "L4S state overflow");
```

---

## 2. Unified `NPU_MIB(0..31)` and Mailbox Allocation

MIB address formula: `NPU_MIB(n) = 0x1EC0C140 + 4*n`.

### 2.1 MIB register table (0..31)

| MIB | Address | Owner / direction | Status / meaning |
|---:|---:|---|---|
| 0 | `0x1EC0C140` | Stock firmware | Boot sentinel `ALL_FF`; do not reuse. |
| 1 | `0x1EC0C144` | Telemetry host→NPU (reserved) | `TLM_DOORBELL` (optional; v1 authoritative control is `TLM_CTL` in SRAM). |
| 2 | `0x1EC0C148` | Telemetry NPU→host (reserved) | `TLM_ACK`. |
| 3 | `0x1EC0C14C` | TR-471 host→NPU (reserved) | `TR471_DOORBELL` (v1 control page is DRAM `TR471`). |
| 4 | `0x1EC0C150` | TR-471 NPU→host (reserved) | `TR471_ACK`. |
| 5 | `0x1EC0C154` | AOT eBPF ABI v2 (reserved) | `AOT_OP_CMD` (v1 authoritative control = mailbox queue 6/func 6). |
| 6 | `0x1EC0C158` | AOT eBPF ABI v2 (reserved) | `AOT_OP_ACK`. |
| 7 | `0x1EC0C15C` | Reserved | Must not be allocated without spec update. |
| 8 | `0x1EC0C160` | Reserved (stock alias only) | Existing `NPU_MIB8` alias, unused. |
| 9 | `0x1EC0C164` | Reserved (stock alias only) | Existing `NPU_MIB9` alias, unused. |
| 10 | `0x1EC0C168` | Host→firmware | Stock fw DRAM address. |
| 11 | `0x1EC0C16C` | Host→firmware | Stock `0x40000`. |
| 12 | `0x1EC0C170` | Host→firmware | Stock sim mode (`sim_mode_flag`). |
| 13 | `0x1EC0C174` | AQM/L4S host→firmware | **AQM/L4S runtime switch**; magic `0xA5`, epoch, flags. |
| 14 | `0x1EC0C178` | B6 fault inject host→firmware | **FaultInject**; magic `0xB600`, mode/target/duration. |
| 15 | `0x1EC0C17C` | W3 selfheal/eMLSR host→firmware | `W3_SELFHEAL_CTL` (arm/clear/policy/doorbell; v1 uses W3 shared page too). |
| 16 | `0x1EC0C180` | W3 status NPU→host | `W3_SELFHEAL_STATUS` (bypass_mask low 8 harts, W3 flags/version). |
| 17 | `0x1EC0C184` | FastTable NPU→host (RO) | `FT_CAP`: `0x4654` magic, version, max cap (16). |
| 18 | `0x1EC0C188` | FastTable host→NPU | `FT_CMD_PHYS`: 64 B host DRAM command block physical address (64 B aligned). |
| 19 | `0x1EC0C18C` | FastTable host→NPU | `FT_DOORBELL`: nonzero seq, write last. |
| 20 | `0x1EC0C190` | FastTable NPU→host | `FT_ACK`: completed seq. |
| 21 | `0x1EC0C194` | Stock host/firmware | printf gate; do not reuse. |
| 22 | `0x1EC0C198` | Tunnel ext host→firmware | `TUN_CMD`: APPLY/FLUSH, magic `0xA5`, generation, opcode, feature mask. |
| 23 | `0x1EC0C19C` | **Stock-reserved** | Stock writes `0x4321`; **never use**. |
| 24 | `0x1EC0C1A0` | Tunnel ext firmware→host (RO) | `TUN_CAP`: magic `0xE4`, version, features, topology. |
| 25 | `0x1EC0C1A4` | Tunnel Hart5 ACK | `TUN_ACK5`: magic `0xAC`, generation, state, error, feature mask. |
| 26 | `0x1EC0C1A8` | Tunnel Hart7 ACK | `TUN_ACK7` (AN7581). |
| 27 | `0x1EC0C1AC` | Tunnel Hart0 ACK | `TUN_ACK0` (AN7583 legacy; reserved on AN7581). |
| 28 | `0x1EC0C1B0` | FastTable NPU→host (RO) | `FT_STATE`: enabled/cookie/keys/direct flags + generation. |
| 29 | `0x1EC0C1B4` | FastTable NPU→host (RO) | `FT_COUNTERS`: drops[31:16], hits[15:0]. |
| 30 | `0x1EC0C1B8` | Reserved | Future extension; keep zero. |
| 31 | `0x1EC0C1BC` | Stock firmware | `INIT_COMPLETE`; do not reuse. |

### 2.2 MIB payload layouts (authoritative)

- **MIB13 AQM** (`NPU_MIB_AQM`): `[31:24] magic 0xA5`, `[23:16] epoch`, `[15:8] reserved 0`, `[7:0] flags`: bit0 `EN`, bit1 `BRIDGE_L4S`, bit2 `STA_DROP`, bit3 `STA_ECN`, bit4 `CLASSIC_ECN`, bit5 `DEBUG`. Snapshot by double-read + `npu_rmb()`/`npu_fence()`.
- **MIB14 FaultInject**: `[31:16] magic 0xB600`, `[15:12] mode` (1=STALL_SAFE, 2=TRAP_ILLEGAL, 3=TRAP_STALL), `[11:8] target hart` (6 bypassable; 5 report-only), `[7:0] duration` in 100 ms units (0=immediate). Host debugfs `fault_inject` is root-only and only exists when `w3_fault_inject=1`/test build.
- **MIB15/16 W3**: `W3_SELFHEAL_CTL`: magic `0x5733`, bit0 arm, bit1 clear-events, bit2 strict-lossless-policy; `W3_SELFHEAL_STATUS`: read-only `bypass_mask` low byte + W3 flags/version. W3 events still use the W3 shared ring and Q8 notify.
- **MIB22 Tunnel cmd**: `[31:24] magic 0xA5`, `[23:16] generation`, `[15:12] version 1`, `[11:8] opcode` (0 APPLY, 1 FLUSH), `[7:0] feature mask`: bit0 `EXT_EN`, bit1 MAPT, bit2 DSLITE, bit3 SIXRD, bit4 GRE, bit5 GENEVE, bit6 QINQ, bit7 CH3_FRAG (default on). `TUN_CAP` (MIB24): `[31:24] magic 0xE4`, `[23:16] version 1`, `[15:8] supported feature mask`, `[7:4] topology` (1=AN7581). ACK MIB25/26/27: `[31:24] magic 0xAC`, `[23:16] generation`, `[15:12] state`, `[11:8] error`, `[7:0] effective mask`.
- **MIB17..20,28,29 FastTable**: `FT_CAP = (0x4654<<16)|(version<<8)|cap_kb`; `FT_DOORBELL/FT_ACK` 32-bit seq; `FT_STATE` flags bit0 ENABLED, bit1 COOKIE_GATE, bit2 KEYS_VALID, bit3 DIRECT_OK, `[31:8] generation`; `FT_COUNTERS` snapshot.

### 2.3 Mailbox (hardware queue / function slot) allocation

Formula: `MBQ_CTRLx(q) = 0x1EC0C030 + 0x10*q + (0/4/8/12)`; queue `q` interrupts Hart `q`; PLIC source `8+q`.

| Transport | Queue / Hart | Func slot | Protocol | Notes |
|---|---:|---:|---|---|
| WiFi config/status | 0..7 per hart | 0 | stock `MFUNC_WIFI` | unchanged |
| Tunnel legacy | 7 / Hart7 (AN7581) | 1 | stock tunnel mailbox; func table ids 0..8 | unchanged; Hart7 |
| Config (kite/eagle) | per hart | 4 | stock config | unchanged |
| HWNAT/PPE | Hart0 | 5 | stock HWNAT | unchanged |
| DBA | 5 / Hart5 (AN7583 only) | 3 | stock DBA | not built on AN7581 |
| FastTable control | 5 / Hart5 | 6 | 64 B `ft_cmd` in host DRAM; func slot 6 | only `HAS_PROXY_FASTTAB` AN7581 |
| AOT operator | 6 / Hart6 | 6 | 64 B `op_mail_req`; `CTRL1=64`, `CTRL3=(6<<11)|1`; completion in `OP_MBOX.done_seq` | only `HAS_OPERATOR` AN7581 |
| Host notify | 8 (notify) | 2 + ext bit10 | `CTRL3=(2<<11)|BIT(10)`; `CTRL0=(0x5733<<16)|(ring<<8)|(hart<<4)|core`; `CTRL1=(slot<<16)|len`; `CTRL2++` | W3 event ring, slot 0..11 |
| Tunnel ext | tunnel func table ids 9,10,11 | 1 | id9 `ext_tpl`, id10 `ext_flow`, id11 `rewrite4` | r08 rewrite4 moved from 9 to 11 |

Tunnel func table ids: `0..8` legacy; `9 = tunnel_mail_ext_tpl`, `10 = tunnel_mail_ext_flow`, `11 = TUNNEL_CMD_REWRITE4`. `tunnel_func_table` has 12 entries only when `HAS_TUNNEL_EXT`; otherwise stays 10 entries and ids 9/10/11 return 0.

FastTable mailbox return code is 3-bit `ret & 7`: 0 OK, 1 BADARG, 2 NOSPC, 3 NOTFOUND, 4 BUSY, 5 DISABLED, 6 UNSUP, 7 EIO. Full status is in `ft_cmd.status`.

---

## 3. Unified 8-Hart Dispatch Matrix (AN7581, Hart 0..7)

| Hart | `EAGLE=1` (MT7996_EAGLE) | `EAGLE=0` (KITE) | Critical? | Watchdog / BYPASS policy |
|---:|---|---|---|---|
| 0 | `npu_init` → `core0_main`: `tdma_init`, all Buffer SRAM allocs (type 129, optional 140, 41), fixed Data SRAM table init, publish `layout_ready`; then `w3_hart0_poll()` 50 ms single-hart watchdog + BYPASS isolation + debug service | same init/watchdog | Yes (watchdog host; self-stall only host WDT reload) | Hosts 50 ms W3 tick; scans harts 1..7; no printf/mutex in monitor path. |
| 1 | `eagle_rxdmad_loop()` | `kite_core1_loop()` | Yes | Report only; never BYPASS. |
| 2 | timer ISR + `eagle_tx_fast_path()` + per-STA AQM/ECN hooks (`sta_q_drop`, `sta_q_sent_tok`, mark/drop) | timer ISR + `kite_core2_loop()` | Yes | Report only. |
| 3 | `eagle_core3_loop()`: host adaptor in-ring + `eagle_txdone_poll()` + `sta_q_done_tok()` | `kite_node_drain_loop()` | Yes | Report only. |
| 4 | `eagle_rx_refill_loop()` (rx ring + MSDU page refill; unchanged) | `core4_main()` returns → `npu_dbg_idle()` (IDLE) | Yes (Eagle) / idle | Report only; no AQM/L4S work. |
| 5 | Unified bridge worker: **Ch1/2 L4S/DualPI2**, **Ch3 E4 frag/reasm**, **Ch4 4-Patch ext tunnel**, **Ch5 ACL/proxy FastTable**; bounded round-robin per pass | same | Yes (L4S/frag/fasttab/tunnel) | Report-only (`NONBYPASSABLE` on stall); no BYPASS. |
| 6 | Unified Hart6 loop: **Telemetry aggregator** (`TLM_CTL`/`TLM_LANE`/`TLM_RING`) + **AOT eBPF sandbox** (`OP_WORK`, `OP_CTX`, timer1 cycle watchdog, fallback ARM) | same (operator still available if `HAS_OPERATOR`) | No (AOT fallback to ARM; telemetry degradable) | **Only AN7581 BYPASS candidate**. Safe-point gate; `fault_inject` target 6. |
| 7 | Bridge **Ch7** legacy tunnel + **TR-471/RFC2544** generator (explicit test-mode arbitration; non-test frames abort test, never dropped) | same | Yes | Report only; no L4S here (moved to Hart5). |

### 3.1 Hart 5 service scheduling (fixed order, bounded batches)

1. Wait `layout_ready`/bridge ready (Core0 publication). Register PLIC source `8+5=13` for mailbox q5.
2. Per pass: `npu_dbg_poll()` → service FastTable MIB/mailbox (O(1) commands) → poll Ch5 FastTable ingress (bounded 32 pkts) → Ch3 frag/reasm (bounded 32 desc) → Ch4 ext tunnel (bounded 32 desc) → Ch1/2 L4S (bounded 32 pkts/port). Checkpoint `w3_bypass_gate` is not applicable (Hart5 non-bypassable) but safe-point flag is maintained for diagnostics.
3. Ch1/2 L4S only Hart5 writes egress (`0x1EC12100+32*ch`); Hart7 never calls `l4s_ecn_process()`.
4. Ch3/Ch4/Ch5 credit and deferred state are per-channel/per-owner; no sharing with Hart7 Ch7. Ch7 legacy uses its own `bridge_chan_ctx`.

### 3.2 Hart 6 service scheduling

- Telemetry aggregator: bounded lane scan (16 lanes, drain budget 16 records/lane), publish `agg_epoch`.
- Operator sandbox: process at most one `OP_WORK` entry per pass after telemetry; per-packet watchdog:
  - cooperative `mcycle` checks at AOT code segments;
  - non-cooperative Timer1/PLIC source 19 backstop;
  - abort/timeout/fault returns `FALLBACK_ARM`, never drops/consumes packet.
- Hart 0 BYPASS of Hart6: target hart enters `BYP` park at safe point; AOT/telemetry stop; ARM slow path handles traffic.
- Fault injection target Hart6 only for bypass path; target Hart5 is allowed only to test `NONBYPASSABLE` reporting.

### 3.3 Hart 0 50 ms watchdog / BYPASS

- `w3_tick_cycles = 50 * cpu_clock_get() * 1000`; `mcycle` wrap-safe signed delta.
- Tick overrun >5 ticks → `overrun++`, reset baselines (no false BYPASS).
- Non-bypassable harts: 1,2,3,4,5,7 (EAGLE=1; Hart4 critical; in KITE Hart4 is idle but still report-only by policy unless explicitly reclassified).
- BYPASS whitelist AN7581: `{6}` only.
- Safety preconditions for BYPASS: target not in ISR, `safe==1`, not in shared commit/lock, valid loop tag. Otherwise `NONBYPASSABLE` → host full-cluster reload.
- BYPASS is sticky until host reload; late recovery hits `w3_bypass_gate()` and parks.

---

## 4. Explicit Bug Fixes

| Bug | Location | Symptom / conflict | Authoritative fix | Gate |
|---|---|---|---|---|
| BUG-01 | `npu_tunnel.c: pppoe_len_patch()` | r08 claims 2-byte offset error (`0x32/0x36`) and proposes `0x34/0x38`. Source byte layout: desc 32 B + Ethernet 14 B + PPPoE header (ver/type+code 2 B, session 2 B, length 2 B): Session ID `0x30/0x34`, Length `0x32/0x36`. | **Do not shift offsets.** Keep `PATCH(0x32)`/`PATCH(0x36)`. Add short-packet bounds guard (`len < 0x34` plain / `len < 0x38` VLAN → return 0) and regression test asserting writing Length preserves Session ID at `0x30/0x34`. | PPPoE host unit test + HIL 2000 B frag test. |
| BUG-02 | `npu_l4s.c: l4s_ecn_process()/l4s_ecn_mark()` | Marks Not-ECT packets CE; IPv4 TOS change does not update IPv4 header checksum; shared global per-port counters; unbounded credit spin; descriptor cleared before credit wait. | Parse ECN codepoint: only ECT(0)/ECT(1) marked; Not-ECT never CE (drop only under overload); IPv4 incremental checksum update; per-port state; bounded credit wait before touching descriptor; remove duplicate `d[4]` write; return processed count. Hart5 only. | `test_phase3_aqm_gates.py` ECN/checksum/lock tests + HIL. |
| BUG-03 | `npu_tunnel.c: tunnel_mail_store_hdr/store_srv6/frag_mtu/map_info`, new ext tpl/flow handlers | Missing index/count bounds; host could overwrite beyond templates/flow tables. | `store_hdr`: idx<20, cnt>=59; `store_srv6`: idx<=7, len<=128, cnt>=10+len; `frag_mtu`: idx<4, cnt>=16; `map_info`: 4-byte aligned/nonzero and bounded; ext: 32 tpl/96 flow, template len<=64, patch off<=0x3fff and off+2<=seg.len, max 4 patches, `keep_len+drop_len<=0xffff`, valid magic/op/flags. Reject with old table unchanged. | Host unit tests + ELF/source gate. |
| BUG-04 | `npu_main.c`/`npu_bridge.c`/`npu_tunnel.c`: `npu_bridge_buf_init()` race | Hart7 calls `npu_bridge_buf_init()` in `tunnel_offload_loop()` while Hart0 runs `tdma_init()`/`sram_buf_init()`; race yields `sram_allocs=24` vs 23 resident blocks, possible type129 address drift. | Remove `npu_bridge_buf_init()` from `tunnel_offload_loop()` and all duplicate paths. Core0 performs `tdma_init()` → WiFi SRAM allocs → type129 → optional type140 → type41 (Eagle) → fixed Data SRAM init; then publishes `layout_ready`. Hart5/7 wait for ready; `npu_bridge_buf_init()` if called again only reprograms registers when type129 exists. Assert `sram_allocs == resident block count`. | `test_phase3_sram_budget.py` + boot log `sram_allocs` equality. |
| BUG-05 | `npu_internal.h: npu_barrier()` | Compiler-only barrier (`asm volatile("")`), no RISC-V `fence`; unsafe at DMA/ring/D-cache publication. | Add `npu_fence()` emitting `fence rw,rw` (or `fence`); convert all DMA/ring publication points (`host_out_*`, `bridge_dma_copy`, `eagle_rx_ring_sweep`, ring index writes, descriptor commits). Keep `npu_barrier()` only for compiler ordering. | Disassembly gate for `0x0ff0000f` at sites; source scan. |
| BUG-06 | `npu_wifi_eagle_dp.c` `HAS_ID_BATCH` refill path | Batch refill replaced scalar refill but omitted `eagle_sync_set(old)/eagle_sync_clr(new)`; `HAS_EAGLE_SYNC` bitmap goes stale. | Restore sync bitmap updates in batched path; add dependency check `#if HAS_ASYNC_COPY && !HAS_ID_BATCH #error`. | Unit oracle test for 12288-entry bitmap wrap. |
| BUG-07 | `npu_mbox.c: mbox_notify_host()` | Ignores `hw_mutex_lock_pri()` return; busy-waits 30 ms in ISR; Q8 notify can overwrite unacked event. | Add non-blocking `mbox_notify_try()`: try-lock check return, Q8 ext format, no busy wait, defer when Q8 unacked; existing `mbox_notify_host()` keeps compatibility path. | Source/unit gate + HIL Q8 event test. |
| BUG-08 | `npu_bridge.c: npu_bridge_egress()` | Per-packet `npu_printf()` on credit fail; TR-471/Hart5 fast paths cannot use. | Add silent `npu_bridge_try_egress()` returning error; existing function logs only in compatibility path. | Disassembly/source gate no per-packet print. |

Also mandatory from r04: fix all callers that ignore `tunnel_seg()` return values; implement plan-then-commit with per-channel credit reservation and 4-patch cap.

---

## 5. Disjoint File Ownership Matrix (parallel implementation)

All new firmware modules live under `.npu-moonshot-tmp/ClankerNPU/`; lead reserves the integration files. Each owner must not edit another owner's files; exported interfaces are frozen before parallel work.

| Track / Owner | Exclusive files | Deliverable |
|---|---|---|
| **INT (lead, final clean pass)** | `npu_config.h`, `npu_internal.h`, `npu_main.c`, `npu_sram.c`, `npu_regs.h`, `npu_mbox.c`, `npu_dbg.c`, `npu_globals.c`, `npu_wifi.c`, `link.ld`, `Makefile` | Feature macros, MIB aliases, core dispatch/init order, SRAM tables/assertions, linker assertions, build options, final integration and regression. |
| **W3** | `npu_w3.c`, `npu_w3.h`, `npu_wifi_rx.c`, `npu_dba.c` | Hart0 50 ms watchdog, safe-point protocol, BYPASS state machine, W3 notify ring/Q8 ext, fault inject MIB14, eMLSR compact table scan/events, safe points/gates in rx/DBA. |
| **AOT-FW** | `npu_aqm.c`, `npu_aqm.h`, `npu_l4s.c`, `npu_sta_q.c`, `npu_wifi_eagle_dp.c`, `npu_wifi_eagle.c`, `npu_wifi_bufid.c`, `npu_hostadpt.c`, `npu_tdma.c`, `npu_wifi.h` | AQM/L4S MIB13, compact type41, `type28` overlay, L4S Hart5 worker logic, per-STA hooks, microarch flags/fences/sync fixes. (Interface headers `npu_aqm.h`, `npu_l4s.h` if added.) |
| **FT** | `npu_fasttab.c`, `npu_fasttab.h` | 16 KiB Data SRAM hash table, SipHash SYN-cookie, ACL/DIRECT classification, MIB17..20/28/29 protocol, queue5/func6 handler, Hart5 poll API. |
| **TUN** | `npu_tunnel.c`, `npu_bridge.c`, `npu_tunnel_ext.c`, `npu_tunnel_ext.h` | Single bridge init, Ch3 frag/reasm, Ch4 ext 4-Patch plan/commit, per-channel credit contexts, tunnel mailbox bounds, PPPoE regression, silent `try_egress`. |
| **TLM** | `npu_tlm.c`, `npu_tlm.h` | `TLM_CTL`/`TLM_LANE`, lane/ring SPSC, Hart6 aggregator API, drop-reason/hist/watermark helpers, init/magic publication. |
| **TR** | `npu_tr471.c` | TR-471/RFC2544 control page, Hart7 test state machine, template/outstanding/hist stats, test-channel RX hook, abort/stop/DMA lifetime. |
| **OP-FW** | `npu_op.c`, `npu_op_entry.S`, `npu_op_abi.h` | AOT sandbox trap vector, `op_enter/op_abort_leave`, mailbox q6/func6 fast copy, timer1 calibration/watchdog, LOAD/SWAP/ROLLBACK/UNLOAD, `OP_WORK` dispatcher, ABI static asserts. |
| **AOT-TOOL** | `tools/npu-aot/**` (`include/npu_op_abi.h`, verifier, codegen, rv32 encoder, container/CRC, CLI, tests) | Python stdlib Mini-eBPF verifier + RV32IM codegen + slot builder; golden objdump/VM tests. |
| **KERN-W3** | `target/linux/airoha/patches-7.4/992-48-*.patch`, new `992-49-net-airoha-npu-add-w3-selfheal-and-emlsr.patch` | `ndbg` mtval/ra/sp output, W3/Q8 event notifier, debugfs `selfheal`/`fault_inject`/`emlsr`, reload/inject mutex, MIB15/16; preserves layout 1. |
| **KERN-TLM** | new `target/linux/airoha/patches-7.4/992-50-net-airoha-npu-add-telemetry-tr471-debugfs.patch`, mt76 patches `package/kernel/mt76/patches/0040-*` … | debugfs `telemetry`/`hist`/`tr471` with recovery_mutex trylock, DRAM busy/read guards; mt7996 eMLSR event/BA observer/reroute hooks. |
| **BENCH** | `tools/npu-re/bench_b1_b7.py`, `tools/npu-re/test_phase3_whitepaper_gates.py` | B1–B7 A/B interleaved HIL framework, manifest/SHA/RAM-only/Flash-zero guards, structured SKIP/runbook, offline unit suite. |
| **OPENWRT** | `package/utils/npu-moonshot/**` (new package: `files/usr/sbin/*`, `files/etc/init.d/*`, `files/usr/share/npu-moonshot/*`, `Makefile`) | dae Path A config/guard scripts, SOE Path B precheck/install/rollback scripts, firmware/telemetry helper scripts; runtime-only by default (firewall UCI staged in RAM, `--persist` is the explicit Flash-backed overlay commit), no mtd/firmware partition writes, no `/home/lishujun/projects/xr1710g-openwrt` access. |

### 5.1 Integration order (single writer per file)

1. Freeze ABI/interface headers: `npu_aqm.h`, `npu_w3.h`, `npu_tlm.h`, `npu_fasttab.h`, `npu_tunnel_ext.h`, `npu_op_abi.h`, plus MIB/W3/DRAM constants in `npu_internal.h` (INT).
2. Land INT skeleton: feature macros (`HAS_AQM_MIB`, `HAS_AQM_BRIDGE_L4S`, `HAS_AQM_STA_7581`, `HAS_TUNNEL_EXT`, `HAS_PROXY_FASTTAB`, `HAS_TELEMETRY`, `HAS_W3_SELFHEAL`, `HAS_W3_P1`, `HAS_OPERATOR`, `HAS_TR471_TEST`), Makefile source list/options, link.ld sections/asserts, npu_sram.c tables/assertions.
3. Parallel owners implement their files; compile only their objects with the frozen headers.
4. INT integration pass: wire core0 init order/`layout_ready`, hart5/6/7 loops, MIB/mailbox registration, trap fixes, NDBG symbols, remove duplicate `npu_bridge_buf_init()`, enable `npu_fence()`.
5. Offline gates first: `test_phase3_sram_budget.py`, `test_phase3_aqm_gates.py`, `test_phase3_whitepaper_gates.py`, `tools/npu-aot` tests; then build matrix `EAGLE=1` and `EAGLE=0` with no new warnings.
6. HIL (RAM-only): confirm `sram_allocs` equals resident count, `sram_used` matches table, MIB13/14/22-29, Hart5 Ch1–5, Hart6 telemetry+AOT, Hart7 Ch7+TR471, Hart0 watchdog/BYPASS, and B6 fault-injection sequence.
