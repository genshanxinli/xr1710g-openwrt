# M5 `mt76` 30-Patch Governance Ledger & Low-Window DMA Plan (XR1710G)

> **Scope**: Exhaustive audit of all **30 patches (7,322 lines total)** in `package/kernel/mt76/patches/` (baseline `HEAD = 651269fe70`), organized into the M5 three-layer slimming roadmap (Blueprint §4, fixing Review A6).  
> **Evidence Discipline**: Every external W1700K/EN7581 RFC figure (`10.7 MiB` `mt76` coherent footprint, `16 MiB` pool at `0xbf000000–0xbfffffff`, `~22%` host-path Wi-Fi TX SWIOTLB throughput recovery) is explicitly tagged **`[B]` (External RFC Evidence, pending XR1710G HIL verification)**.

---

## 1. Executive Summary & Layer Breakdown

| Governance Layer | Patch Count | Total Lines | % of Patchset | Action Plan |
|---|---:|---:|---:|---|
| **Layer 1: Upstream Pushback** (HW resilience/AER/SER, RCU `0029`, TX reclaim `0005/0006`, thermal `0022`, RF/stats/EHT) | **14** | **4,219** | 57.6% | Upstream to `linux-wireless` / `openwrt/mt76`; drop locally as commits merge |
| **Layer 2: NPU Coordination** (`mt7996/npu.c` + WDT/eMLSR/RRO/SG/bypass boundary) | **16** | **3,103** | 42.4% | Converge into `mt7996/npu.c` + `airoha_npu_abi_gen.h` `_Static_assert`; retire workarounds after N1/N3 |
| **Layer 3: Low-Window DMA Governance** (`an7581.dtsi` `npu_dma` 12→16 MiB in-place) | *(DTS + HIL)* | *(17-line DTS diff)* | — | Measure real XR1710G coherent bitmap & SWIOTLB first, then HIL-verify in-place 12→16 MiB |
| **Total Verified** | **30** | **7,322** | **100.0%** | Verified line-for-line against `package/kernel/mt76/patches/` |

---

## 2. Complete 30-Patch Governance Ledger (7,322 Lines Verified)

### 2.1 Layer 1 — Upstream Pushback Layer (14 Patches / 4,219 Lines)

#### A. Hardware Resilience, PCIe AER & RCU Lock Safety (5 Patches / 2,491 Lines)
| Patch | Lines (+/−) | Files Touched | Technical Summary & Slimming Action |
|---|---:|---|---|
| `0028-wifi-mt76-mt7996-add-pcie-aer-err-handler-and-bus-hung-guard.patch` | 997 (+531/−49) | `mt7996/{init,mac,mcu,mmio,mt7996.h,pci}.c`, `util.c` | PCIe AER error callbacks + `bus_hung` circuit breaker. Split into generic `mt76` AER/dead-bus series for upstream. |
| `0029-wifi-mt76-mt7996-fix-rcu-locking-in-txwi-and-update-beacons.patch` | 341 (+92/−26) | `mt7996/{mac,mcu,mt7996.h,npu}.c`, `npu.c` | **RCU lock safety fix** in TXWI lookup, beacon update, and NPU dereferences. High-priority upstream bugfix (pure correctness). |
| `0030-wifi-mt76-mt7996-fix-aer-dead-bus-and-bounded-reset.patch` | 858 (+361/−73) | `mt7996/{init,mac,mcu,mmio,mt7996.h,pci}.c` | Root Port `CmpltTO` handling, dead-bus detection, bounded reset retries. Fold with `0028`/`0039`/`0041` into clean upstream AER series. |
| `0039-wifi-mt76-mt7996-guard-l1-ser-mac-work-and-log-bus-hung.patch` | 112 (+39/−13) | `mt7996/{mac,main,mmio}.c` | Guards `mac_work` during L1 SER and logs confirmed bus-hung events. Fold into AER/L1 SER upstream series. |
| `0041-wifi-mt76-mt7996-avoid-spurious-dead-val-on-ap-bringup.patch` | 183 (+47/−29) | `mt7996/{mmio,mac,npu}.c` | Prevents false-positive `0xffffffff` dead-val trigger during AP bringup. Fold into AER/bus-hung series. |

#### B. TX Token Reclaim & IRQ Scheduling (3 Patches / 416 Lines)
| Patch | Lines (+/−) | Files Touched | Technical Summary & Slimming Action |
|---|---:|---|---|
| `0005-wifi-mt76-mt7996-finish-partial-txfree-batches.patch` | 73 (+13/−5) | `mt7996/mac.c` | **TX reclaim**: finishes partial `txfree` batches instead of stranding completions. Ready for direct upstream submission. |
| `0006-wifi-mt76-reclaim-lost-txfree-tokens.patch` | 309 (+138/−2) | `mt76.h`, `mt7996/{mac,mt7996.h}`, `tx.c`, `dma.c`, `npu.c` | **TX reclaim**: periodic/timeout reclamation of lost `txfree` tokens preventing TX queue exhaustion. Upstream candidate (split NPU hook out). |
| `0025-wifi-mt76-mt7996-streamline-irq-tasklet-scheduling.patch` | 34 (+6/−3) | `mt7996/mt7996.h` | Streamlines `irq_enable` tasklet scheduling to reduce host softirq overhead. Direct upstream micro-optimization. |

#### C. Thermal, RF Power Limits, EHT Rate Control & Station Statistics (6 Patches / 1,312 Lines)
| Patch | Lines (+/−) | Files Touched | Technical Summary & Slimming Action |
|---|---:|---|---|
| `0003-wifi-mt76-mt7996-replace-direct-WTBL-access-with-MCU-for-station-statistics.patch` | 523 (+211/−150) | `mt76_connac_mcu.h`, `mt7996/{mac,main,mcu,mcu.h,mt7996.h}` | Replaces unsafe direct WTBL MMIO reads with MCU station stats query. Upstream candidate. |
| `0010-enable-firmware-txpower-limit.patch` | 508 (+357/−22) | `eeprom.c`, `mt7996/{init,main,mcu,mt7996.h}` | Enables firmware TX power limit tables per regulatory domain. Upstream to OpenWrt `mt76`. |
| `0011-refresh-power-limits-on-txpower-changes.patch` | 107 (+72/−2) | `mt7996/main.c` | Refreshes firmware power limits when `txpower` changes (pairs with `0010`). |
| `0022-wifi-mt76-mt7996-register-of-thermal-zones.patch` | 86 (+38/−1) | `mt7996/{init,mt7996.h}` | **Thermal**: registers per-band OF thermal zones for fan/thermal governance (`xr-box fan`). Clean upstream patch. |
| `0036-wifi-mt76-mt7996-advertise-eht-to-firmware-rate-control.patch` | 37 (+3/−0) | `mt7996/mcu.c` | Advertises EHT (802.11be) capabilities to firmware rate control. Trivial upstream fix. |
| `0037-wifi-mt76-mt7996-fill-160mhz-bf-fallback-for-eht-320.patch` | 51 (+11/−2) | `mt7996/mcu.c` | Populates 160 MHz beamforming fallback for EHT 320 MHz channels. Trivial upstream fix. |

### 2.2 Layer 2 — NPU Coordination Layer (16 Patches / 3,103 Lines)

All 16 patches below touch the Airoha AN7581 NPU offload boundary and should be converged behind `mt7996/npu.c` + `airoha_npu_abi_gen.h` (`_Static_assert` ABI lock):

| Patch | Lines (+/−) | Files Touched | NPU Boundary Role & Retirement Criteria |
|---|---:|---|---|
| `0001-wifi-mt76-mt7996-add-token-and-NPU-debugfs-counters.patch` | 114 (+72/−0) | `mt7996/debugfs.c` | Exposes token & NPU counters in debugfs. Keep (minimal read-only observability). |
| `0008-wifi-mt76-mt7996-restart-the-NPU-on-a-full-chip-reset.patch` | 220 (+101/−7) | `mt7996/{mac,mt7996.h,npu}.c` | Restarts NPU cleanly on full Wi-Fi chip reset. Keep in `mt7996/npu.c`. |
| `0017-wifi-mt76-mt7996-notify-the-NPU-when-a-station-is-removed.patch` | 101 (+40/−0) | `mt7996/{main,mt7996.h,npu}.c` | Notifies NPU on STA removal to avoid stale WCID/BufID entries. Keep; lock via `airoha_npu_abi_gen.h`. |
| `0020-wifi-mt76-mt7996-reject-a-zero-NPU-ring-base.patch` | 224 (+83/−50) | `mt7996/npu.c` | Rejects zero DMA ring base passed to NPU (prevents PCIe AER `CmpltTO`). Keep. |
| `0021-wifi-mt76-mt7996-escalate-L1-SER-on-NPU-init-failure.patch` | 71 (+17/−2) | `mt7996/mac.c` | Escalates to L1 SER if NPU init fails. Keep. |
| `0023-wifi-mt76-mt7996-check-npu-init-and-guard-rro-msdu-pg.patch` | 101 (+35/−12) | `mt7996/{init,pci}.c` | Checks `mt76_npu_init()` return & guards RRO `msdu_pg` on MT7996. Keep. |
| `0024-wifi-mt76-gate-npu-sg-tx-and-preserve-linearize-safety.patch` | 128 (+39/−4) | `dma.c`, `mt76.h`, `npu.c` | Gates NPU `frag_list` SG TX behind off-by-default `npu_sg_tx` param. Keep until N2 SG verified. |
| `0026-wifi-mt76-mt7996-gate-mcu-sta-queries-and-npu-stats.patch` | 81 (+26/−7) | `mt7996/{mac,main}.c` | Gates periodic MCU STA queries and enables NPU STA stats. Keep (reduces host CPU). |
| `0027-wifi-mt76-mt7996-hook-airoha-npu-wdt-recovery.patch` | 250 (+129/−1) | `airoha_offload.h`, `mt7996/{init,mt7996.h,npu}.c` | Hooks Airoha NPU WDT recovery notifier chain. Keep; bridges to `airoha_npu_ctl_rust.ko`. |
| `0031-wifi-mt76-mt7996-dynamic-mlo-and-ring-param.patch` | 278 (+129/−6) | `mt7996/{dma,init,mac,mt7996.h,npu}.c` | Opt-in TX ring depth & dynamic MLO link selection. Keep (opt-in). |
| `0032-wifi-mt76-mt7996-use-l1-ser-for-npu-wdt-recovery.patch` | 284 (+104/−7) | `mt7996/{mac,mt7996.h,npu,pci}.c` | Uses L1 SER for NPU WDT recovery and restores HIF1 on HIF2 AER. Keep. |
| `0033-wifi-mt76-mix-npu-flow-hash-for-rps.patch` | 41 (+2/−1) | `npu.c` | Mixes NPU flow index into RPS hash. Keep (2-line perf win). |
| **`0034-wifi-mt76-mt7996-bypass-npu-for-5g-when-6g-sta-active.patch`** | **310 (+149/−1)** | `mt7996/{mmio,mt7996.h,mac,main,init}.c` | **IMPORTANT**: Adds `bool npu_bypass_5g_with_6g` (`module_param(..., 0644)`) which **defaults to `false` (opt-in)** and does NOT alter stock offload unless explicitly enabled. **Retirement target**: evaluate removal after Stage N1/N3 `ZeroOS-NPU-rs` root-causes the legacy firmware 5G/6G contention. |
| `0035-wifi-mt76-mt7996-add-hw-ps-buffering-param-for-emlsr.patch` | 80 (+18/−1) | `mt7996/{mmio,mt7996.h,mcu}.c` | Adds `hw_ps_buffering` param to guard eMLSR MLO TX stall. Re-evaluate after N1/N3. |
| `0038-wifi-mt76-keep-NPU-RRO-data-on-original-RX-queue.patch` | 33 (+2/−1) | `mac80211.c` | Keeps NPU RRO data on original RX queue. Keep (2-line correctness fix). |
| `0040-mt7996-emlsr-npu-stall-hooks.patch` | 787 (+590/−2) | `mt7996/{mt7996.h,main,mac,npu}.c` | eMLSR NPU stall observer & reroute hooks. Re-evaluate & slim after N1 `npu-eagle-wifi` + N3 soak. |

**Exact Sum Verification**:
- Layer 1 (14 patches): `997 + 341 + 858 + 112 + 183 + 73 + 309 + 34 + 523 + 508 + 107 + 86 + 37 + 51 = 4,219 lines` (57.6%)
- Layer 2 (16 patches): `114 + 220 + 101 + 224 + 71 + 101 + 128 + 81 + 250 + 278 + 284 + 41 + 310 + 80 + 33 + 787 = 3,103 lines` (42.4%)
- **Grand Total**: `4,219 + 3,103 = 7,322 lines` across **30 patches** (100% match).

---

## 3. Layer 3 — 2 GiB Low-Window DMA Governance (Fixes Review A6)

### 3.1 Allocator Architecture Fact Check (Bitmap vs `gen_pool`)
In `target/linux/airoha/dts/an7581.dtsi:63-69`:
```dts
/* AN7581 NPU V2 aliases DRAM >= 0xc0000000 into 0x80000000..0xbfffffff */
npu_dma: npu-dma {
	compatible = "shared-dma-pool";
	no-map;
	size = <0x0 0xc00000>;
	alignment = <0x0 0x100000>;
	alloc-ranges = <0x0 0x91000000 0x0 0x2f000000>;
};
```
Because `npu_dma` uses `compatible = "shared-dma-pool"` + `no-map` (bound via `memory-region = <&npu_binary>, <&npu_dma>` in `an7581.dtsi:1003` and `an7581-npu-wlan.dtsi:36`), Linux invokes `rmem_dma_device_init()` -> **`dma_init_coherent_memory()`** (`kernel/dma/coherent.c`), which manages the pool with a **page-granularity bitmap allocator (`struct dma_coherent_mem { unsigned long *bitmap; int size; }`)**, **NOT** `gen_pool`.

### 3.2 Step 1 — XR1710G Coherent Pool Watermark + SWIOTLB Bounce Collection Script
Before altering any DTS size, run `scripts/xr1710g-dma-pool-probe.sh` on XR1710G under baseline idle and 3-band Wi-Fi 7 load to record:
1. Reserved memory physical base & size of `npu-dma` (`/sys/firmware/devicetree/base/reserved-memory/npu-dma` + `dmesg`);
2. Per-device coherent allocation watermark via `/sys/kernel/debug/dma-api/` (if enabled in bench kernel) and `mt76` queue/token debugfs;
3. SWIOTLB slab usage and bounce counters (`/sys/kernel/debug/swiotlb/io_tlb_used`, `io_tlb_used_hiwater`, `io_tlb_nslabs`, plus delta across 60 s iperf3 host-path TX/RX);
4. Baseline `/proc/meminfo` `MemTotal`.

### 3.3 Step 2 — External RFC Evidence `[B]` & In-Place 12 MiB → 16 MiB Expansion Precondition
- **External W1700K/EN7581 RFC Evidence `[B]`** *(NOT yet measured on XR1710G; target for Stage G9 HIL)*:
  - External RFC reports `mt76` coherent allocations consume `~10.7 MiB` `[B]`, approaching the 12 MiB ceiling;
  - Placing a **`16 MiB` (`0x1000000`)** low-window pool at **`0xbf000000–0xbfffffff`** `[B]` eliminated **`~22%` host-path Wi-Fi TX throughput drop** `[B]` caused by SWIOTLB bounce buffers above `0xc0000000`.
- **Mandatory `MemTotal` Budget Precondition**:
  - Net `MemTotal` reduction is **`-4 MiB`** **ONLY IF** the existing `12 MiB` (`0xc00000`) `npu_dma` node is **replaced/expanded in-place to `16 MiB` (`0x1000000`)**.
  - Keeping the 12 MiB `npu_dma` node AND adding a second 16 MiB pool would cost `-16 MiB` `MemTotal` and is **explicitly rejected**.

### 3.4 DTS Diff Draft (`scripts/an7581-npu-dma-16m.dts.patch`)
```diff
--- a/target/linux/airoha/dts/an7581.dtsi
+++ b/target/linux/airoha/dts/an7581.dtsi
@@ -63,7 +63,11 @@
 		/* AN7581 NPU V2 aliases DRAM >= 0xc0000000 into 0x80000000..0xbfffffff */
 		npu_dma: npu-dma {
 			compatible = "shared-dma-pool";
 			no-map;
-			size = <0x0 0xc00000>;
+			/*
+			 * In-place 12 MiB -> 16 MiB expansion (net MemTotal delta = -4 MiB).
+			 * External W1700K RFC [B] reports ~10.7 MiB mt76 usage & ~22% SWIOTLB
+			 * host-TX recovery with 16 MiB at 0xbf000000..0xbfffffff; HIL-gated on XR1710G.
+			 */
+			size = <0x0 0x1000000>;
 			alignment = <0x0 0x100000>;
 			alloc-ranges = <0x0 0x91000000 0x0 0x2f000000>;
 		};
```
*(Optional pinned-address variant for A/B HIL testing `[B]`: replace `size`/`alloc-ranges` with `reg = <0x0 0xbf000000 0x0 0x1000000>;` after confirming no overlap with U-Boot/ATF/ramoops on XR1710G.)*

### 3.5 HIL Verification Matrix (Stage G9)

| Test Case | Configuration | Metrics to Record on XR1710G | Pass / Decision Criterion |
|---|---|---|---|
| **HIL-DMA-0 (Baseline)** | Stock `npu_dma = 12 MiB` | `MemTotal`, `npu-dma` base/size, `io_tlb_used` peak, SWIOTLB bounce delta (60 s host-TX), 5G/6G iperf3 TCP/UDP | Establishes XR1710G real `MemTotal` & SWIOTLB baseline |
| **HIL-DMA-1 (In-Place 16 MiB)** | `npu_dma = 16 MiB` in-place (dynamic `alloc-ranges`) | Same as HIL-DMA-0 + `dmesg` zero `dma_alloc_coherent` fallback | `MemTotal` delta `= -4 MiB ± 64 KiB`; SWIOTLB bounce delta drops toward 0; measure real host-TX gain vs external `[B]` `~22%` |
| **HIL-DMA-2 (Pinned `0xbf000000` `[B]`)** | `npu_dma` pinned `reg = <0x0 0xbf000000 0x0 0x1000000>` | Boot stability (RAM-only TFTP), 0 PCIe AER, coherent bitmap peak | Adopt only if HIL-DMA-1 shows fragmentation or placement variance |
| **HIL-DMA-3 (Rollback)** | Revert DTS to 12 MiB | RAM-only TFTP boot | 1-second rollback verified, `MemTotal` restored |
