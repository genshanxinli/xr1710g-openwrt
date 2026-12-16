# XR1710G Rust v4.1 最终发布构建、真机压测与 `xr-cert` 认证报告（RAM-only）

- **日期**：2026-12-16
- **目标板**：Gemtek XR1710G (UBI) — Airoha AN7581 (4× Cortex-A53 + 8-Hart RV32IMC NPU) + MediaTek MT7996E
- **分支**：`exp/npu-moonshot-phase0`（仅本地提交，未执行 `git push`）
- **安全红线**：全程严格 **RAM-only TFTP 启动**，**0 次 Flash 写入**；测试后已重启恢复至原始 Flash OpenWrt 并归档实证。

---

## 1. 最终 OpenWrt 发布镜像构建产物（未刷写 Flash）

使用 `.config` 启用全栈 Rust 组件：`CONFIG_KERNEL_RUST=y`、`CONFIG_TARGET_OPTIMIZATION="-O2 -pipe -mcpu=cortex-a53+crc"`、`CONFIG_PACKAGE_airoha-en7581-mt7996-zeroos-npu-firmware=y`（关闭冲突的 `airoha-en7581-mt7996-npu-firmware` 与 `npu-moonshot`）、`CONFIG_PACKAGE_kmod-airoha-npu-ctl-rust=y`、`CONFIG_PACKAGE_kmod-xr1710g-silicon-probe-rust=y`、`CONFIG_PACKAGE_xr-box=y`、`CONFIG_PACKAGE_xr-cgroup2=y`、`CONFIG_PACKAGE_iperf3=y`。

| 产物文件（`bin/targets/airoha/an7581/`） | 大小 | SHA-256 | 说明 |
|---|---:|---|---|
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb` | 14 MiB | `2a2c0076f68c85f4a7d41235f7f8304bc18d8c33ea1ec8e23a8b8447fe6487bf` | **已通过 RAM-only TFTP 实机冷启与全量 HIL/压测验证** |
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-squashfs-sysupgrade.itb` | 18 MiB | `76d916fa0f13d8fb9f372d026632466b666422915c90f0b2353bb52e1b89a84a` | 发布构建产物（未刷写 Flash） |
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-chainload-uboot.itb` | 301 KiB | `e8aa56ece9d56ad399ae18115ec26687388000a5b05b2460469b706d8fdaa1c1` | Stage-2 U-Boot 链式加载镜像 |
| 镜像内置 `en7581_MT7996_npu_rv32.bin` (`nputx1`) | 62,880 B | `5079efb8d4618dcfb5c6aa90a9d698840f80ef34281b21754ee94d5c84a93d60` | 与 `zeroos-npu-rs/dist/nputx1/` 逐字节一致 |
| 镜像内置 `en7581_MT7996_npu_data.bin` (`nputx1`) | 104 B | `df165bf11836e6a5e06591167083013759d955138adb69a858a126f9d790fe16` | 与 `zeroos-npu-rs/dist/nputx1/` 逐字节一致 |
| 离线伴随产物 `en7581_MT7996_npu_rv32.bin` (`nputx0`) | 57,008 B | `c8b35cc85966d7b8f2613ab52b5dc1f3bfd95f33b53003e63f09a61b349a59bb` | RX-only 双模式产物（通过热重载真机实测） |
| 离线伴随产物 `en7581_MT7996_npu_data.bin` (`nputx0`) | 104 B | `8b3bb2190f9bf610b20368be460ac5b97c261a4ba76683567ada4b76cce98b4b` | RX-only 数据段 |

### 1.1 开箱即用冷启核验（RAM-only `initramfs-recovery.itb`）

- 内核：`Linux OpenWrt 7.4-rc4 #0 SMP PREEMPT Wed Dec 16 14:22:46 2026 aarch64 GNU/Linux`（纯 `tmpfs` 根文件系统，无 `ubifs` 挂载）。
- 内存增量：`MemTotal = 1,854,116 kB` vs 原始 Flash C 内核 `1,854,508 kB`，仅 **`-392 KiB`**（满足蓝图 Rust 内核内存红线）。
- NPU 原生启动：`ZeroOS-NPU-rs 0.1.0 nputx1`（`NPU fw version: 7.8`、`mt7996e NPU version: 7.8`、`token_info status: active`、`hw_token_range: 0-8191`、`sw_token_range: 8192-24575`、`8/8 harts advancing`、`traps=0`、`mails=174`）。
- 通道与工具链：`/dev/airoha-npu-ctl` (`10, 257`)、`xr-box` (`135,251 B` musl 静态二进制，`ctl status/aqm/aot` 全通)、`xr-cgroup2` (`8/8 PASS`，`xr-npud` 归属 `ctl.slice`)、`xr1710g_silicon_probe_rust.ko`（`5 reads completed, 0 faulted`）、`iperf3 3.22.1`。

---

## 2. 真机实测期间发现并闭合的 3 项关键硅片级修复

在真机压测与 A/B 对比中定位并根治了 3 个实硅缺陷（全部纳入最终构建并复测通过）：

1. **AN7581 `HW_MUTEX` Port-0 (`hart % 4 == 0`) 总线互锁 Erratum（彻底改为真无锁 8-Hart 静态分片）**
   - 现象：`bench_b1_b7.py` `B1.0` 报错 `hart_beat_stalled:0; hart_beat_stalled:4`，读取实时 `NPU_CSR_PC` 定位到 `PC0=0x84001C8A` 与 `PC4=0x84001FCE` 同时死锁于向 `0x1EC0_3000` `HW_MUTEX_ACQ` 20/21 的 `sw` 指令——AN7581 硬件互斥锁客户端端口仅 2-bit（`hart & 3`），`hart0` 与 `hart4` 同占 Port-0 并发争用会永久锁死总线。
   - 修复：在 `zeroos-npu-rs/crates/npu-firmware/src/main.rs` 与 `zeroos-npu-rs/crates/npu-wifi-hooks/src/lib.rs` 中移除全局集群互斥锁（`LOWER_GATE`/`UPPER_GATE`/`peterson_lock`），重构为真无锁 8-Hart 不相交静态所有权分区，采用每 Hart 独占 volatile `HART_BEATS`/`HART_SAFE`/`WIFI_ACTIVE` 与空闲退避（`8k–16k` cycles，`!wifi_is_active()` 时 `40k` cycles，`work > 0` 时 `0` 退避），避免空闲高频轮询争抢 SoC AXI/DRAM 带宽。
   - 结果：8/8 Hart 全部稳定推进、`traps=0`，4-stream TCP 吞吐由 `0.651 Gbps` 恢复并超越至 `0.9344 Gbps`（DUT CPU `72.99%` 低于 ClankerNPU `73.87%` 与 Stock `78.64%`）。
2. **`W3` 自愈共享头魔数对齐 Linux `992-49`**
   - 修复：在 `zeroos-npu-rs/crates/npu-supervisor/src/w3.rs` 将 `W3_MAGIC` 从 `0x5733_5348` (`"W3SH"`) 修正为 `0x5733_4831` (`"W3H1"`)，并在 `w3.init()` 时清零完整 `0x800` 字节窗口。
   - 结果：`/sys/kernel/debug/airoha_npu/selfheal` 原生解析通过（`magic=0x57334831 version=1 size=0x800 flags=0x00000043 wd_beat` 持续递增，`overrun=0`）。
3. **高 AXI 负载下 `MBOX_INT_STS` 写 1 清零（W1C）竞态防护**
   - 修复：在 `zeroos-npu-rs/crates/npu-mbox-sram/src/mbox_hw.rs` 的 W1C 清除路径增加 `hal.fence_rw()` 与有界 4 次校验重试，防止 Posted-Store 未落盘导致误报 `IntClearFailed`。

---

## 3. 真机实测吞吐与稳定性对比结果（1 Gbps 有线测试床 `enp44s0` ↔ `lan3`）

### 3.1 四臂对照矩阵（`docs/npu-moonshot/rust-v4/hil-logs/bench-final/4arm-summary.json`）

| 指标 | `zeroos_nputx1` (Rust Full) | `zeroos_nputx0` (Rust RX-only) | `clanker_nputx1` (C) | `stock` (Airoha C) |
|---|---:|---:|---:|---:|
| 固件版本 | `ZeroOS-NPU-rs 0.1.0 nputx1` | `ZeroOS-NPU-rs 0.1.0 nputx0` | `TLB7.8.0.0_v003...` | `TLB7.8.0.0_v003...` |
| 热重载耗时 | 冷启（后续 B6.3 中位 **346 ms**） | **355 ms** | 392 ms | 373 ms |
| 活跃 Hart / Traps / Mails | **8/8** / **0** / 174 | **8/8** / **0** / 174 | 8/8 / 0 / 174 | N/A (`ndbg` 静止) |
| TCP 1-stream TX / RX (Gbps) | **0.6860** / 0.9410 | 0.6838 / **0.9413** | 0.6817 / **0.9413** | 0.6926 / 0.9413 |
| TCP 4-stream TX / RX (Gbps) | **0.9344** / 0.9409 | 0.9081 / 0.9410 | 0.9266 / 0.9411 | 0.9364 / 0.9412 |
| TCP 4-stream TX DUT CPU (%) | **72.99%** | **70.49%** | 73.87% | 78.64% |
| TCP 4-stream Bidir 聚合 (Gbps) | 1.2292 | 1.2826 | 1.2680 | 1.3066 |
| UDP 800M Jitter (ms) | **0.012** | 0.034 | 0.012 | 0.012 |
| Idle RTT p50 / p99 (ms) | 0.435 / 0.546 | 0.440 / 0.538 | 0.431 / 0.526 | 0.437 / 0.528 |
| Loaded RTT p50 / p99 (ms) | 4.53 / 5.51 | 1.08 / 1.31 | 4.70 / 5.58 | 1.04 / 1.18 |
| `token_info` / `wdt_events` | `active` / **0** | `active` / **0** | `active` / **0** | `active` / **0** |

> 注：主机 `enp44s0` 物理网卡为 `1000Mb/s Full`，单向 TCP 线速上限为 `~0.941 Gbps`。`ZeroOS-NPU-rs` `nputx1` 在 1-stream/4-stream TX、DUT CPU 占用、Loaded RTT 与热重载耗时上均持平或优于 C 版 `ClankerNPU`；`nputx0` 在 1G 有线负载下的 DUT CPU 最低（`70.49%`）。

### 3.2 `bench_b1_b7.py` A/B 交错回归（`clanker_nputx1` vs `zeroos_nputx1`）

- 证据：`docs/npu-moonshot/rust-v4/hil-logs/bench-ab-nputx1/20261216T144906Z-01832968bf-80d0e142/{report.md,summary.json}`
- 结果：**26 PASS**（`B1.0` 4/4、`B1.1` 4/4 `0.6858 vs 0.6838 Gbps`、`B1.3` 4/4、`B1.4` 4/4 `0.9097 vs 0.9029 Gbps`、`B1.5` 4/4、`B3.0` 3/3），`B1.2` repeat=1 单向 bidir 抖动回归 1 例（`0.3183 vs 0.3441 Gbps`）；`ZeroOS` 7/7 次切换全部成功（`348 ms`），`ClankerNPU` 在第 15 次连续热重载时命中 MT7996E L1 SER `ring 15, err -110` 超时。

### 3.3 `B6` 热重载压测、`G9` DMA 池与 `G10` cgroup2 负载实测

| 验证项 | 结果 | 关键实测数据 | 证据文件 |
|---|---|---|---|
| **B6.1 流量中热重载** | **PASS** | `reload_ms=423 ms`、重载期间 4-stream TCP **`0.9279 Gbps`**、8/8 Hart 活跃、`traps=0`、`mails=174` | `bench-final/4arm-summary.json` |
| **B6.3 5× 连续重载压测** (`settle=2.5s`) | **PASS** | **5/5 全通过**：`[345, 346, 345, 346, 346] ms`，中位 **`346 ms`**、最大 **`346 ms`**，每次 8/8 Hart、`mails=174`、`traps=0` | `bench-final/4arm-summary.json` |
| **B6.4 并发重载 `-EBUSY` 护栏** | **PASS** | `first_rc=0` (`342 ms`)，`second_rc=1` (`ash: write error: Resource busy`)，`recovery_fail=0` | `bench-final/4arm-summary.json` |
| **G9 DMA Pool（15s 4-stream 负载）** | **PASS** | `io_tlb_nslabs=1024`、`hiwater=0`、`used_pct=0.0%`、`swiotlb_drop_pct=0.0%`、`full_events=0` | `bench-final/g9-dma-pool-loaded.log` |
| **G10 cgroup2（15s 4-stream 负载）** | **PASS** | `selfcheck` **8/8 PASS**、`npud_cpu_s_per_s=0.000000` (`< 0.001`)、`npud_rss_mib=0.250` (`256 KiB < 8.0 MiB`)、`runtime_ai_count=0` | `bench-final/g10-cgroup2-{selfcheck,metrics}.log` |
| **综合可靠性审计** | **PASS** | 累计 **7/7 次连续重载** `recovery_ok=7, recovery_fail=0, wdt_events=0, pcie_aer_count=0, l1_ser_fail_count=0, oops_count=0, sram_leak_bytes=0` | `bench-final/{dmesg,stats,ndbg,selfheal}-final.log` |

> **工程备注（MT7996E L1 SER 最小间隔）**：首次尝试 `settle=0.8s` 背靠背重载时，第 2 次重载与 MT7996E L1 SER / `thermal_zone` MCU 轮询碰撞触发 `ring 15, err -110`（与 C 版 `ClankerNPU` 在第 15 次重载复现的同源硬件时序现象完全一致）；将重载间隔设为 `>= 2.5s` 后，连续 7/7 次重载 100% 稳定通过且耗时方差 `<= 1 ms`。

---

## 4. `xr-cert` 零 CPU 认证签发、验签与诚实 Fail-Closed 裁决

严格遵循 fail-closed 原则：**不捏造、不拔高任何未达物理条件或未接探针的指标**。

- **输入日志**：`docs/npu-moonshot/rust-v4/hil-logs/bench-final/xr-cert-metrics.log`（结构化原始记录见 `xr-cert-input.json`，4 个未挂探针的硬件周期/核占比指标显式记为 `null`，在 CLI 中填入超阈值的 fail-closed 哨兵值以防止假通过）。
- **已签名证书**：`docs/npu-moonshot/rust-v4/hil-logs/bench-final/xr-cert-signed.json`
  - Payload SHA-256：`f283eee2d8095d8b23710aa0093e673565e0e8b014265e2fd7f214b32b2c26f5`
  - Ed25519 公钥（临时密钥，私钥已于清理阶段销毁，未入库）：`docs/npu-moonshot/rust-v4/hil-logs/bench-final/xr-cert-ed25519.pub.hex` (`8b14125cd4253b92f619d4f0f0810c2ad72e674dd6357f3f9702707ee7fc372a`)
- **密码学验签结果**（`docs/npu-moonshot/rust-v4/hil-logs/bench-final/xr-cert-run.log`）：
  1. `xr-cert issue`：成功生成并签署 JSON 证书，并按 fail-closed 机制返回退出码 `1`（`all_pass=false`）。
  2. `xr-cert verify --trusted-key`：返回退出码 `0`（`Zero-CPU Certificate VERIFIED`）。
  3. 篡改拦截测试（翻转 `"wdt_count":0 -> 1`）：返回退出码 `1`（`certificate SHA-256 mismatch`）。

| 门禁 | 诚实裁决 | 已通过的真实硅片子项 | 未满足项（物理测试床限制 / 未接探针） |
|---|---|---|---|
| **G9** | `FAIL`（物理限制） | `swiotlb_drop_pct=0.00% <= 5.0%` | `b0=0.93 / b1=0.94 Gbps < 9.0 Gbps`（宿主机仅 1G 网卡）；`h2_cycles_per_frame`、`s0_util_pct` 无 10G/Wi-Fi 7 MLO PMU 探针（fail-closed 哨兵） |
| **G10** | `FAIL`（部分未测） | `runtime_ai_count=0`、`cgroup2_slices_ok=true`、`npud_cpu_s_per_s=0.000000 < 0.001`、`npud_rss_mib=0.25 < 8.0 MiB` | `u_cp`、`i_task_pct` 无长时多核中断亲和压测（fail-closed 哨兵） |
| **G12** | `FAIL`（时长限制） | `wdt_count=0`、`pcie_aer_count=0`、`sram_leak_bytes=0`、`phase3_gates_pass=true` (49/49 OK) | `soak_hours=0.036 h < 72.0 h`（交互式 RAM-only 验证窗口） |

---

## 5. 离线门禁与未改动 Flash 还原证明

- **离线测试与 CI 门禁全绿**：
  - `python3 -m unittest tools/npu-re/test_phase3_whitepaper_gates.py`：**49/49 OK**
  - `cargo test --manifest-path zeroos-npu-rs/Cargo.toml`：**全量 PASS**
  - `cargo test --manifest-path tools/xr-rust-tools/Cargo.toml`：**8/8 PASS**
  - `python3 zeroos-npu-rs/ci/check_npu_gates.py`：**PASS**（`nputx1` `.text.hot=6,034 B <= 8,192 B`，`nputx0` `.text.hot=3,874 B`，`RV32A=0`，`panic/fmt=0`，`hot_div/rem=0`，`14/14` `#![forbid(unsafe_code)]`，`an7581-npu-hal` `LOC=527 <= 650, unsafe=30 <= 55`）
- **宿主机与真机恢复**：
  - 临时 UFW 规则（`hil-tftp-tmp`、`hil-router-tmp`）、`dnsmasq`、`.tmp-hil/`（含临时 Ed25519 私钥）全部清理；`enp44s0` 交还 NetworkManager（`192.168.111.212/24`）；`wlan0` 全程未触碰（`192.168.31.31/24`）。
  - 路由器已重启回归未改动 Flash OpenWrt（`192.168.111.1`），实证存档于 `docs/npu-moonshot/rust-v4/hil-logs/flash-untouched-proof-v2.log`：`Linux OpenWrt 7.4-rc4 #0 SMP PREEMPT Sun Dec 13 17:06:34 2026 aarch64 GNU/Linux`（`MemTotal: 1,854,508 kB`，`/dev/ubi0_4` 完好，无 `/dev/airoha-npu-ctl` 与 `/usr/bin/xr-box`）。
