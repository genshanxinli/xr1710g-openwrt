# Phase 2 Native Eagle RRO (AN7581 + MT7996E) Status & Gate 5B Runbook

- **Branch**: `exp/npu-moonshot-phase0` (worktree `/home/lishujun/projects/xr1710g-npu-moonshot`)
- **Status**: **Gate 0–5A PASSED** (RAM-only HIL verified); **Gate 5B (real Wi-Fi 7 client throughput) deferred** until a Wi-Fi 7 client is available.
- **Packaging Policy**: `package/firmware/clanker-npu/files/*` remains frozen at **Phase 1c KITE** (`PKG_VERSION:=2026.12.14~735529c`, `PKG_RELEASE:=4`) until Gate 5B passes end-to-end.

## 1. Patch Series (`tools/npu-re/patches/clanker-npu/`)

| # | File | Bytes | SHA-256 | Scope |
|---|---|---:|---|---|
| 0001 | `0001-an7581-kite-hot-text-id-batch-and-tdma-sram-opt.patch` | 8,198 | `7bdc65c1e46fcc04489aa2214fcb3bd37c8db866b09b704ce03b930fc00e6bbc` | Phase 1 AN7581 KITE `.text.hot`, ID batch, TDMA SRAM opt |
| 0002 | `0002-an7581-kite-linux74-mt7996-mbox-compat.patch` | 4,410 | `eb7c1888a0f3bf4732eec9bf3930632797aa82a08f82969f69768901c74fe7da` | Linux 7.4 `mt7996e` mailbox compat for KITE |
| 0003 | `0003-an7581-mt7996-eagle-config-and-linux74-abi.patch` | 7,557 | `7d27bed2494783bd31c7f9da018426d0ddde453342d6717bc899e616ef011428` | `AN7581_MT7996_eagle` build target & Linux 7.4 ABI tables |
| 0004 | `0004-an7581-mt7996-eagle-platform-dual-hif-triband.patch` | 37,839 | `e5ebe1be2cf6c81d340d183a46279d150b3787d7d61882e0a465f286d6bb9a10` | Dual-HIF (PCIe0+PCIe2) windows & tri-band ring support |
| 0005 | `0005-an7581-mt7996-eagle-rro-datapath-and-gates.patch` | 12,517 | `8d6c6d5418d0240d93571dd8e47fd773ec4f78288242986f1bdb62b2b2365037` | Native Eagle RRO datapath & safety gates |
| 0006 | `0006-an7581-mt7996-eagle-gate3-tx-ring-depth-and-dma-bounds.patch` | 8,960 | `5b883b3fab14ef0a209702248118ebdc77b590b01ffa472e4ee70b3df8831ca7` | Gate 3 (`NPUTX=1`) per-band TX ring depth (512/1024) & DMA bounds |
| 0007 | `0007-an7581-mt7996-eagle-gate4-rro-v3-ind-and-msdu-pg.patch` | 14,864 | `9d4c325ba09aa5cf17fcee5ca9ebaa0405851dfebe73adbffcd4db6ca969bbf5` | Gate 4 RRO v3 8B IND consumer, 3x MSDU PG refill, `DEL_STA`/re-init fixes |
| 0008 | `0008-an7581-mt7996-eagle-gate5-msdu-pg-mutex-and-barriers.patch` | 5,112 | `b1632b3d076cf324a206fd1b3e2623afbfa9e35864b74a69c03305d966c62289` | Gate 5A HW mutex 19 for MSDU PG pool, desc write barriers, `ring==15` stock `0.8` parity, `eagle_rro_state == 3` guard on hart4 |

## 2. Verified Milestones & Hardware Evidence

- **Offline Regression Suite**: `tools/npu-re/test_phase2_eagle_gates.py` **26/26 PASS** (`0.92s`), covering ELF symbols, `.text.hot` budget, 480 KiB Buffer SRAM & 64 KiB Data SRAM budgets, Linux 7.4 mailbox manifest, Dual-HIF address windows, Gate 3 TX ring bounds, Gate 4 RRO v3 8B IND & 3x MSDU PG, and Gate 5A mutex/barrier/ring-15 parity.
- **4-Target Build Matrix**: `AN7581 MT7996 EAGLE=1 NPUTX=1`, `EAGLE=1 NPUTX=0`, `EAGLE=0 NPUTX=1`, and `AN7581 MT7992 NPUTX=1` all compile cleanly with `clang --target=riscv32-unknown-elf` + `ld.lld`.
- **Gate 5A Verified Binaries (`AN7581_MT7996_eagle NPUTX=1`)**:
  - `en7581_MT7996_npu_rv32.bin` (`53,079 B`): `5d0eba114f62b8f2552e598012cd2cfdcfc340a89cf3362e2423ca80250b6ece`
  - `en7581_MT7996_npu_data.bin` (`312 B`): `996a5c169e62678be85decde0f163d26f347294b4e4a3c7547731d507ad34588`
- **Gate 5A v3 RAM-Only HIL Results** (Gemtek XR1710G, Linux `7.4-rc4`, dual-HIF MT7996E):
  - Tri-band + Wi-Fi 7 MLO AP (`ap-mld0`: 2.4G ch6 20 MHz + 5G ch149 80 MHz + 6G ch37 320 MHz) brought up cleanly.
  - **6/6 hot-reloads passed** (initial reload `591 ms` + **5/5 consecutive hot-reloads** under live MLO + tri-band AP in `582–584 ms`, `recovery_ok=6`, `recovery_fail=0`).
  - **30s sustained soak**: all 8 harts ticking, `mails=174`, `isr=0`, `traps=0`, `wdt_events=0`, `sram_allocs=24`, `sram_used=484704`, `tdma_tx_full=0`, zero PCIe AER / CmpltTO / `bus_hung`, `token_info` shows `NPU Offload: active` with all per-band TX queues drained (`queued=0`), WFDMA MSDU PG/RX1/TXDONE rings advancing behind DMA, thermals normal (CPU `37.4°C`, 2G/5G/6G `38/30/37°C`).

## 3. Reproducible Build & Offline Test

```bash
# Build 4-target matrix (requires clang, ld.lld, llvm-objcopy, llvm-size and rv32_builtins.o)
for cfg in "AN7581 MT7996 1 0" "AN7581 MT7996 0 1" "AN7581 MT7992 0 1" "AN7581 MT7996 1 1"; do
  set -- $cfg
  make -C .npu-moonshot-tmp/ClankerNPU SOC=$1 WIFI=$2 EAGLE=$3 NPUTX=$4 clean
  make -C .npu-moonshot-tmp/ClankerNPU SOC=$1 WIFI=$2 EAGLE=$3 NPUTX=$4 \
    CC="clang --target=riscv32-unknown-elf" LD=ld.lld OBJCOPY=llvm-objcopy SIZE=llvm-size \
    LIBGCC="$PWD/.npu-moonshot-tmp/rv32_builtins.o"
done

# Run offline verification gates
python3 -m unittest -v tools/npu-re/test_phase2_eagle_gates.py
```

## 4. Gate 5B Runbook (When a Wi-Fi 7 Client Is Available)

1. Boot clean RAM-only `initramfs` (do not touch Flash) and atomically push `en7581_MT7996_npu_{rv32,data}.bin` (`NPUTX=1`) to `/lib/firmware/airoha/` (`*.tmp && mv`).
2. Trigger `echo 1 > /sys/kernel/debug/airoha_npu/reload`, verify `NPU fw version: 7.8` and `recovery_fail: 0`.
3. Enable 2.4G/5G/6G + `mlo0` (`SSID=OpenWrt-MLO`, `WPA3-SAE`, `key=12345678`) and run `wifi reload`.
4. Connect a Wi-Fi 7 client to `OpenWrt-MLO` (static IPv4 `192.168.1.50/24`, gw `192.168.1.1` on minimal `initramfs` without `dnsmasq`, or IPv6 via `odhcpd`), and run bidirectional TCP/UDP `iperf3` between client and LAN host (`192.168.1.2`, Gigabit/2.5G wired).
5. **Promotion Criteria** to switch `package/firmware/clanker-npu/files/*` from Phase 1c KITE to Phase 2 Eagle (`PKG_RELEASE:=5`):
   - Bidirectional multi-stream throughput sustained for >= 60s with 0 traps, 0 WDT, 0 PCIe AER/CmpltTO, 0 token leak (`token_info` returns to idle baseline), and `iw dev ap-mld0 station dump` confirming active MLO links;
   - 1x mid-traffic or post-traffic hot-reload recovers cleanly (`recovery_fail=0`) and client resumes traffic.
