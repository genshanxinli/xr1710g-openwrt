# Phase 1 Hardware-in-the-Loop (HIL) Verification Report — Gemtek XR1710G

- **Target Hardware**: Gemtek XR1710G (`Airoha AN7581GT` 8-core RV32IMC NPU, `480 KB` Buffer SRAM + `64 KB` Data SRAM, `MT7996E` Wi-Fi 7, dual 10G `RTL8261BE`)
- **Host Kernel**: OpenWrt Linux `7.4-rc4` (`#0 SMP PREEMPT Mon Dec 14 16:31:55 2026 aarch64`), booted strictly in RAM-only initramfs (`openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb`, `12,059,462 B`) via U-Boot 2026.07 `httpd` (zero Flash writes)
- **Branch**: `exp/npu-moonshot-phase0`

## 1. Kernel Hot-Reload & NDBG Telemetry (`992-48`)

Patch `target/linux/airoha/patches-7.4/992-48-net-airoha-npu-add-debugfs-reload-and-ndbg.patch` extracts `airoha_npu_reload_cluster()` from `airoha_npu_wdt_work()` and exposes:
- `/sys/kernel/debug/airoha_npu/reload` (`0200`): live NPU firmware hot-reload + `mt7996e` L1 SER recovery without rebooting or touching Flash.
- `/sys/kernel/debug/airoha_npu/ndbg` (`0444`): decodes the ClankerNPU `NDBG` telemetry page at `priv->base + 0x6800` (version string, SRAM usage, `tdma_tx_full`, and per-hart `loop`, `beat`, `isr`, `mails`, `last`, `traps`, `mcause`, `mepc`).

### Stock Firmware Baseline (`0.8`)
- Hot-reload #1: `NPU firmware reload completed in 379 ms (ok=1 fail=0)`, `mt7996e: NPU version: 0.8`, `phy0 L1 SER recovery completed.`
- Hot-reload #2: `NPU firmware reload completed in 370 ms (ok=2 fail=0)`, `wdt_events: 0`
- `/sys/kernel/debug/airoha_npu/ndbg`: `ndbg: not present (magic=0x1192262b)`

## 2. Live ClankerNPU Phase 1 Verification & Root-Cause Fixes

### 2.1 Phase 1a -> Linux 7.4 Mailbox ABI Discovery (`0002`)
The first live hot-reload of ClankerNPU (`0001` only) booted all 8 RV32IMC harts (`magic: NDBG (0x4e444247)`, `version: TLB7.8.0.0_v003.MT7996.735529c-dirty`, `traps=0`) and immediately exposed a Linux 7.4 ABI mismatch:
- `airoha_npu_boot_cluster()` failed with `-22` (`-EINVAL`) because Linux 7.4 `WLAN_FUNC_GET_WAIT_NPU_VERSION` is slot `10`, while upstream ClankerNPU `get_wait_func_table` only had `10` slots (`0..9`).
- `mt7996/npu.c` also calls `WLAN_FUNC_SET_WAIT_TOKEN_ID_SIZE` (slot `33`), while upstream `set_wait_func_table` only had `31` slots (`0..30`).

Fix implemented in `tools/npu-re/patches/clanker-npu/0002-an7581-kite-linux74-mt7996-mbox-compat.patch`:
- Extended `WIFI_KITE` `get_wait_func_table[11]` (slot `10 = wifi_mail_get_npu_version`, returning `(7u << 16) | 8u` = `7.8`) and `set_wait_func_table[34]` (slots `30..33` matching Linux 7.4 `airoha_offload.h`).

### 2.2 Phase 1b Live Hot-Reload Result (`263 ms`, Full `mt7996e` L1 SER)
Staged on live XR1710G (`/lib/firmware/airoha/`):
- `en7581_MT7996_npu_rv32.bin` (`53,231 B`, SHA-256 `1af8e06ba82e7b300cf22fc30647974b4da9d7ac109d192624a0488f286e06cb`)
- `en7581_MT7996_npu_data.bin` (`312 B`, SHA-256 `c149d711eb08b88ce63b0a3b0dc5920d38422e42c0ec699301b25ca77946b0cb`)

Observed live kernel & NDBG output:
```text
[  974.883927] airoha-npu 1e900000.npu: NPU fw version: 7.8
[  974.885341] mt7996e 0000:01:00.0: phy0 L1 SER recovery start.
[  974.928980] mt7996e 0000:01:00.0: NPU version: 7.8
[  974.936429] mt7996e 0000:01:00.0: phy0 L1 SER recovery completed.
[  974.936472] mt7996e 0000:01:00.0: NPU WDT L1 SER recovery completed
[  974.936482] airoha-npu 1e900000.npu: NPU firmware reload completed in 263 ms (ok=3 fail=1)
```
```text
magic: NDBG (0x4e444247) layout: 1 size: 0x1000 harts: 8
version: TLB7.8.0.0_v003.MT7996.735529c-dirty
sram_allocs: 17 sram_used: 364864 tdma_tx_full: 0
hart0: loop=IDLE beat=2753119 isr=0 mails=174 last=0x00000001 traps=1 mcause=0x00000007 mepc=0x840060d6
hart1: loop=KRX1 beat=203944168 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart2: loop=KRX2 beat=67112438 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart3: loop=KNOD beat=66295630 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart4..6: loop=IDLE beat=2766583 traps=0
hart7: loop=TUNL beat=155318182 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
```
- **Hot-reload latency**: `263 ms` (vs `370–379 ms` on stock `0.8`, `-29%` faster).
- **WDT stability**: `wdt_events: 0`, `core0_wdt..core7_wdt: 0`, `tdma_tx_full: 0`.
- **Buffer SRAM usage**: `364,864 B` allocated (`17` blocks) out of `491,520 B` (`126,656 B` live free headroom).

### 2.3 Trap Root-Cause (`mepc=0x840060d6`) & Phase 1c Null Guard
`llvm-addr2line` / `llvm-objdump` mapped `mepc=0x840060d6` (`mcause=0x7`, Store access fault) directly to `npu_set_pcie_base()` (`sw a2, 0x8(s0)`):
- `mt7996/npu.c:541` sends `mt76_npu_send_msg(npu, 15, WLAN_FUNC_SET_WAIT_PCIE_ADDR, 0, GFP_KERNEL)` (`EAGLE_RING_ALL=15`, `addr=0`).
- `WIFI_KITE`'s `npu_set_pcie_base(0, 15)` dereferenced `*(u32 *)(0 + 8) = 1535`.
- **Fixed in `0002` (Phase 1c, `PKG_RELEASE:=4`)**: guarded `if (addr)` before `*(u32 *)(addr + 8) = 1535;` in `npu_wifi_init.c`.
- Final Phase 1c binaries:
  - `en7581_MT7996_npu_rv32.bin`: `53,255 B`, SHA-256 `8911478bf3d499b9e6c50bea33267c3ffbe629ad00d6df560b26d4dc05a71724`
  - `en7581_MT7996_npu_data.bin`: `312 B`, SHA-256 `2a365765c5987f97f459b85edd21c5abac60e18820229d1b6a1774f4cefc0b7e`
  - Linker usage: `DRAM 53,264 B / 2 MB (2.54%)`, `Data SRAM 16,228 B / 64 KB (24.76%)`, Buffer SRAM headroom `110,560 B` (`107.97 KB`).

## 3. Experimental `WIFI_EAGLE` Probe & Phase 2 Scope

A live probe switching `AN7581_MT7996` to ClankerNPU's `WIFI_EAGLE` (MT7992 Bellwether RRO path) confirmed:
- All 8 harts booted with `traps=0`, `sram_allocs=21`, `sram_used=466,208 B`, `mails=200`, `hart3=EC3L`, `hart4=ERFL`, `hart7=TUNL`.
- However, `hart1` (`eagle_rxdmad_loop`) and `hart2` (`eagle_tx_fast_path`) stalled (`beat=0`) and triggered PCIe AER `CmpltTO` on `0000:00:00.0` (`MT7996E` HIF1) and `0002:00:00.0` (`MT7996E` HIF2), leaving `mt7996e` MMIO hung (`NPU re-init after L1 SER failed: -5`).
- **Phase 2 Requirement**: Bringing up native Eagle RRO Wi-Fi 7 offload for `MT7996` on `AN7581` requires reverse-engineering the stock `en7581_MT7996_npu_rv32.bin` dual-HIF PCIe0+PCIe2 MMIO windows and tri-band WFDMA ring offsets before enabling `WIFI_EAGLE` on `MT7996`.

## 4. Offline Gate Results
- `python3 tools/npu-re/test_phase1_gates.py -v`: `2/2 OK`
- `python3 tools/npu-re/test_npu_re.py -v`: `2/2 OK`
- `python3 scripts/check-uboot-ubi.py`: `OK`
