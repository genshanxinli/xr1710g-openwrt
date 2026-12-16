# XR1710G Rust-v4 RAM-Only HIL 真机实测报告

- **目标设备**: Gemtek XR1710G (Airoha AN7581GT 4×Cortex-A53 + 8×RV32IMC NPU + MT7996E Wi-Fi 7)
- **测试模式**: **严格 RAM-Only**（Stage 2 OpenWrt U-Boot `run boot_tftp` 加载 initramfs 至内存 `0x89000000`；`ZeroOS-NPU-rs` 双模式固件临时热加载至 `/lib/firmware/airoha/` tmpfs 并通过 `/sys/kernel/debug/airoha_npu/reload` 切换）
- **Flash 写入**: **0 次**（测试前后 Flash 系统保持 `Linux OpenWrt 7.4-rc4 #0 SMP PREEMPT Sun Dec 13 17:06:34 2026 aarch64` 不变）
- **实测日期**: 2026-12-16

---

## 1. 实测门禁总览（`gates.tsv` + 扩展实测）

| 检查项 / Gate | 状态 | 关键实测数据与证据 |
|---|---|---|
| `PREFLIGHT` (RAM-only 环境) | **PASS** | `volatile_tmp=/tmp/xr1710g-hil-live`，`initramfs` rootfs 仅在内存 |
| RAM-Only TFTP 启动 (`uboot_tftp_boot.py`) | **PASS** | Stage 1 (`ECNT>`) 自动链式加载 Stage 2 (`U-Boot>`) -> `run boot_tftp` -> `Linux OpenWrt 7.4-rc4 #0 SMP PREEMPT Tue Dec 15 14:56:38 2026 aarch64`；`mt7996e` 正常探测 (`HW/SW Version: 0x8a108a10`, `NPU version: 0.8`) |
| `/proc/meminfo` vs C 基线 | **PASS** | C 基线 `MemTotal=1,854,508 kB` (`Slab=47,288 kB`)；Rust RAM 启动后 `MemTotal=1,854,116 kB`（**`-392 KiB`**，远低于 `<= 1 MiB` 门限），`Slab=35,768 kB` |
| `K1-G2/G3/G4/G6` (`xr1710g_silicon_probe_rust.ko`) | **PASS** | 模块加载成功，`/sys/kernel/debug/xr1710g_silicon_probe/status` 可读，连续 5 次 `rmmod`/`insmod` 无 Oops / Call Trace |
| `K2-G3-DEV` (`/dev/airoha-npu-ctl`) | **PASS** | `crw------- 1 root root 10, 257`，连续 3 次 `rmmod`/`insmod` 清洁；`/sys/kernel/debug/airoha_npu_ctl/status` 正常 (`abi_version=1`, `mib_read_mask=0x3f13a000`, `mib_write_mask=0x004ca000`) |
| `K2-G3-XRBOX` (`xr-box`) | **PASS** | `--version`、`ctl info`、`ctl status` (`healthy=true, caps=0x0000001f`)、`ctl aot` (`ndbg_prefix=GBDN`)、`ctl aqm set en sta-ecn` (`mib13=0xA5010009`) 均成功；越权负向测试 `mib get 0` 与 `mib get 23` 被 ABI v1 白名单拒绝 |
| `K2-G3-CGROUP2` (`xr-cgroup2`) | **PASS** | `selfcheck_ok` |
| `N1-NPUTX0` (`ZeroOS-NPU-rs 0.1.0 nputx0`) | **PASS** | 热重载耗时 `351 ms` (`ok=1 fail=0`)；`NPU fw version: 7.8`、`mt7996e NPU version: 7.8`、`phy0 L1 SER recovery completed`；`ndbg` 8 个 Hart 全部活跃且 `traps=0, mails=174`；`token_info` `status: active` (`hw_token_range: 0-8191`, `sw_token_range: 8192-24575`) |
| `N1-NPUTX1` (`ZeroOS-NPU-rs 0.1.0 nputx1`) | **PASS** | 热重载成功 (`last_recovery_ms: 342`, `recovery_ok: 2`, `recovery_fail: 0`, `wdt_events: 0`)；`ndbg` `version: ZeroOS-NPU-rs 0.1.0 nputx1`，8 个 Hart 全部活跃（`beat=8,370..2,623,633`），`traps=0, mails=174`；`token_info` `status: active` |
| 30s 稳定性 + 双向往返切换 (`nputx1->nputx0->nputx1`) | **PASS** | `nputx1` 持续运行 >30s 后 `dmesg` **零** PCIe AER / `CmpltTO` / `bus hung` / `WDT` / `Oops`；随后往返切换 `nputx0 -> nputx1`（`last_recovery_ms: 344`）均一次完成，`traps=0` |
| `G9-DMA-POOL` (`xr1710g-dma-pool-probe.sh`, 10s) | **PASS** | `nslabs=1024, hiwater=0, used_pct=0.0000, full_events=0` |
| `G10-CGROUP2` (`xr-cgroup2 metrics`, 10s) | **PASS** | `cpu=0.000000, rss_mib=0.000` |
| `XR-CERT-INPUT` | **PASS** | Fail-closed `xr-cert-metrics.log` 与 `xr-cert-input.json` 正常生成（未连接外部 `iperf3` 压测项保持 `UNMEASURED`） |
| `N2-B0` / `N2-B1-B7` | **SKIP** | 外部吞吐压测基准（未提供 `BENCH_B0_CMD` 与 `/tmp/bench_b1_b7.py`） |
| **Flash 未被修改证明** | **PASS** | 重启回 Flash 后 `ssh root@192.168.111.1 uname -a` 仍为 `Sun Dec 13 17:06:34 2026` |

---

## 2. 实测期间定位并修复的真机问题

在首次真机实测过程中暴露并闭环修复了以下真实硬件交互缺陷（修复后全部通过主机 `cargo test`、`build_dual_mode.sh`、`check_npu_gates.py` 及真机复测）：

1. **AN7581 NPU 硬件复位与核使能顺序 (`zeroos-npu-rs/crates/npu-firmware/src/main.rs`)**
   - Hart 0 必须在访问 `HW_MUTEX` 与 `MBOX` 之前完成 `NPU_SCU_RSTCTRL1 (0x1EC1_1834)` 脉冲复位与 `NPU_THREAD_ENABLE (0x1EC0_0F00)` 核使能。
2. **Eagle Buffer SRAM 描述符与 RRO v3 初始化缺失 (`npu-wifi-init`, `npu-eagle-wifi`, `npu-firmware`)**
   - `WaitDramBaNodeAddr` 补齐 `msdu_pg_pages_base` 赋值；`WaitDesc` 补齐 `RX0`/`RX1`/`RX2`/`MSDU_PG0..2`/`IND_CMD0`（`gen=7` 空环哨兵 `0xE000_0000`）/`TXDONE0` 描述符初始化；`WaitRxdescBase` 为 TX 环 `5/6/7` 写入 `0x8000_0000`；`WaitInodeTxrxRegAddr` `sub_id 0/1/3` 初始化 `0xFF` 签名字节，`sub_id 6` 重置池，`sub_id 7` 清零队列头。
   - `RxBufIdPool` 容量修正为 `RX_BUFID_SRAM_CAPACITY = 12_282` 以严格适配 Block 138 (`0x6000` B)，消除与 `STA_Q41` 的 12 B 越界；`Erfl` 支持非 2 的幂环长 `1536`（RX0）并增加无效 `DIDX` 防护；`Hart 1` 增加实机 RRO v3 `poll_batch_rro_v3` 路径，并按 `init_done && !hw_stopped` 门控 Hart 1–4 轮询。
3. **Hart 0 Mailbox `MBQ_CTRL3` 提前轮询 TOCTOU 竞态 (`zeroos-npu-rs/crates/npu-firmware/src/main.rs`)**
   - Linux `airoha_npu.c` 先写 `MBQ_CTRL3` 再写 `MBQ_CTRL2` 触发 `MBOX_INT_STS`。移除对 `MBQ_CTRL3` 的提前轮询、仅依据 `MBOX_INT_STS` 服务邮箱后，彻底消除了二次热重载 `txrx addr2` 返回 `-EINVAL (-22)` 与随后触发 PCIe AER `CmpltTO` 的问题。
4. **HIL 脚本辅助修复 (`tools/npu-re/xr1710g-dma-pool-probe.sh`, `tools/npu-re/xr1710g-hil-verify.sh`)**
   - 修复无 `phy0/mt76/npu_stats` 时非零退出的问题，以及 `stage_g9` 中 `io_tlb_nslabs` / `io_tlb_used_hiwater` 同行正则解析错位的问题。

---

## 3. 日志与产物路径

- **C 基线快照**: `docs/npu-moonshot/rust-v4/hil-logs/c-baseline/`
- **串口 TFTP 启动日志**: `docs/npu-moonshot/rust-v4/hil-logs/serial-boot-final.log`
- **干净 Rust 启动快照**: `docs/npu-moonshot/rust-v4/hil-logs/rust-boot/`
- **完整 HIL 实测日志与门禁结果**: `docs/npu-moonshot/rust-v4/hil-logs/live/`
  - `gates.tsv`、`hil-verify.log`、`extra-checks.log`
  - `ndbg-nputx0.log`、`ndbg-nputx1.log`、`stats-nputx0.log`、`stats-nputx1.log`
  - `n1-nputx0-token_info.log`、`n1-nputx1-token_info.log`、`g9-dma-pool.log`、`g10-cgroup2-metrics.log`
- **Flash 未被修改证明**: `docs/npu-moonshot/rust-v4/hil-logs/flash-untouched-proof.log`
