# XR1710G Wave 8 三阶段合拢与 RAM-only 真机验收报告

- **日期**：2026-12-18（2026-12-19 Round 3 X3 实证诚实度校准；2026-12-20 R3 变基补丁重编号对齐）
- **基线提交**：`127888aa29e1114e276d5af099102b682804115b`（主仓 `/home/lishujun/projects/xr1710g-npu-moonshot`，分支 `exp/npu-moonshot-phase0`）
- **安全边界**：全程 **严格 RAM-only**（U-Boot `run boot_httpd` 加载至 `0x89000000`，**零 Flash 写**）；宿主机 `wlan0` 默认路由与防火墙规则全程零改动；未触碰 `EN7581_USB_HOST_P1_U3_PHY_RST`（HL-07）；未执行 `git push` 或修改 `xr1710g-openwrt` 主仓。
- **架构目标裁决**：**方案 2（第一目标，极限满血）真机实测 PASS，未触发任何方案 1 降级判据**；运行时由内核只读 `plan2_health` debugfs（`0051`）+ 独立脚本 `xr1710g-wifi-plan-watchdog` 只读告警并输出人工切换指引（`xr-npud` 不承担该执行，**无自动热切**）；R3 重基版 `plan1-fallback/` 位于 `work-parallel/r3-converge-agent5-mt76-plan2-c3/PATCHES/plan1-fallback/`（已完成 rebase 与零冲突验证，实机刷机回归待硬件阶段）。

---

## 1. 六路合拢选型与四处跨路接缝闭合

| 阶段 | 选定基线版本 | 核心内容 | 跨路接缝与实机修复 |
|---|---|---|---|
| **Wave 8-A** | Agent 4（R2 闭环）+ Agent 5（阶段 A/B）+ Agent 1 **`-direct`**（R2 PASS，放弃 R1 0x80 headroom 错位版） | M1 Wi-Fi RX → `TDMA_TX_RING0` → PPE 零 CPU 直通、`MIB30` bit 2 旁路、无锁 `WIFI_FORCE_TO_CPU`、800 MHz `StaQ`/`TLM` 校准、ABI v2 四层打通、54 MiB DTS 预留内存瘦身、SWIOTLB 2 MiB、1.35 GHz Boost、统一 IRQ 拓扑、分域 RPS、NCT7802 硬件自动、fw4 正向 mark 白名单、`xr-cgroup2`、纯 AP supplicant 抑制 | **Seam 1**：四层统一扩宽 `MIB30_VALID_FLAGS_MASK` `0x3 → 0x7`（纳入 bit 2 `WIFI_RX_PPE_BYPASS`），刷新 K2 `SHA256SUMS`。<br>**Seam 2**：`xr-box/src/npud.rs:167` 默认 `MIB13` `0x0001_000B → 0x0001_0019`。<br>**构建修复**：`package/devel/perf/Makefile` 增加 `NO_RUST=1` 闭合 Linux 7.4 perf Rust 测试交叉编译失败。<br>**3 项实机捕获修复**：① `xr-net-tuning` 将默认 `mq 0:` 先升 `handle 8001: mq` 再替子队列为 `fq_codel`（32/32 生效）；② `supplicant.uc` 空配置且 `wpa_supplicant` 未运行时直返，消除纯 AP 启动 90s 阻塞与 `SUPPLICANT_START_FAILED`；③ `xr-cgroup2` / `wifi-supplicant-guard` 去重消除 syslog 刷屏。 |
| **Wave 8-B** | Agent 3（R4 PASS，`992-53..57`）+ Agent 6（R6 PASS，Stage 1 `993-01..28` / `994-01` / `mt76/0042` / `mtd2-ab-slot` + Stage 2 `995-01` / FlowSense v2） | 双 PPE（`PPE1+PPE2`）、32 通道 QDMA HTB/ETS、`WRR4+SP4`、TX IRQ Bank 分流、懒分配 LRO、PSE CDM4 128 页、双向 DSCP、RTL8261BE rate-matching、SOE IPsec 硬件卸载、SNFI（单 IO JEDEC-ID `pass_mask=0xff` 不可判别，Round 3 安全回退 66.6 MHz + 1 s 有界轮询并删死 IRQ completion 代码）、`mtd2 A/B`（`manual-via-flash-gate`：`xr1710g-ab-backup snapshot && arm`，`platform.sh` 仅非阻塞提示，U-Boot `boot_ab_fallback` 以重编部署新 chainloader 为前提）、AF_XDP 零拷贝、FlowSense v2 BPF + RingBuf | **Seam 3**：手工调和 `993-14/16/25` 共 10 处上下文 hunk（`35/35` 补丁 0 reject / 0 fuzz）；统一 `airoha_qdma_lro_en_mask(qdma)` / `airoha_qdma_is_lro_qid(qdma, qid)` / `airoha_qdma_is_lro_queue(q)` 消除编译错与 SOE ring 10 碰撞；`airoha_qdma_apply_rx_irq_bank_masks()` 按 `q_rx[i].ndesc` 过滤防止未分配懒 LRO 环触发误中断。<br>**`.config` 拦截**：恢复被 `kmod-ipsec4-offload` 依赖拉降为 `=m` 的 `kmod-airoha-eth=y` / `kmod-dsa-mt7530-mmio=y`（连同 `kmod-ipsec/ipsec4/ipsec4-offload=y`），并开启 `CONFIG_KERNEL_XDP_SOCKETS=y` 避免覆盖 `CONFIG_XDP_SOCKETS=y`。 |
| **Wave 8-C** | Agent 2 **Round 1（方案 2 主目标）** + Agent 5 阶段 C **`dts-03`**（SOE 验证后关停闲置 540 MHz EIP-93） | 2.4G 退回 Host DMA Ring 21（PCIe2），6G（TX0 Ring 18）/ 5G（TX1 Ring 19）独占 PCIe0 Gen3×2、TX0 环深 `512 → 1024`、Buffer SRAM 毛回收 `22,016 B`（Type 1 扩容 `+8,192 B` 后净下降 `13,824 B`，实机 `487,008 -> 473,184 B`）、修正 PCIe Inbound Window 16 KiB 越界、NPU 物理 Token 上限 8,192、`dts-03` 禁用 `crypto@1fb70000` 并断言 `EN7581_CRYPTO_RST` | **Seam 4（P0）**：`zeroos-npu-rs/crates/npu-qos-aqm/src/sta_q.rs::STA_Q_TOKENS` 从 `13_312` 收缩为 `8_192`。<br>清理测试模块 2 处未使用导入告警（`bufid.rs` `BTreeSet`、`n1-sim-tests/src/lib.rs` `TX_JUMBO_PAIRS`）。 |

---

## 2. 离线构建与门禁实测

| 门禁 / 构建项 | 结果 | 关键实测指标 |
|---|---|---|
| `zeroos-npu-rs` `cargo test --workspace --offline` | **PASS（0 warnings）** | 39 个测试目标全绿 |
| `SYNC_OPENWRT=1 bash zeroos-npu-rs/scripts/build_dual_mode.sh` | **PASS** | `nputx1` `rv32.bin` SHA-256 `f95383c1221296e207f8e5677d846b734d21a8f454d80c931f869754aad0d3d3` |
| `python3 zeroos-npu-rs/ci/check_npu_gates.py --strict-wave3-hot` | **PASS（7/7）** | `RV32A=0`、`panic/fmt=0`、`hot_div/rem=0/0`、`max_hot_frame=128 B`、`nputx1 hot cg=18,044 B`（低于基线 `18,428 B`）、`14/14 forbid(unsafe)`、C11/M5 ABI PASS |
| `ci/e2e-wire-tests` | **16/16 PASS** | U1 ↔ K2 ↔ N0 全线协议通过 |
| `airoha-npu-ctl-rust` `SHA256SUMS` + `host-tests` + Kbuild | **PASS（0 warnings）** | `Module.symvers` 含 `airoha_npu_ctl_abi_version EXPORT_SYMBOL_GPL` |
| `xr-box` `RUSTFLAGS="-D warnings" cargo test/build --offline` | **PASS（0 warnings）** | Agent 4 + Agent 5 + Seam 1/2 合并全绿 |
| `npu-moonshot/tests/smoke.sh` | **173/173 PASS** | 零回归 |
| FlowSense v2 宿主机单测 (`Makefile.hosttest`) | **PASS（`-Werror`）** | `test_flowsense: all tests passed` |
| OpenWrt 全量 `make -j24`（无 `IGNORE_ERRORS`） | **PASS（0 errors）** | 内核 + `mt76`（`0042..0044`）+ `perf` + `uboot-airoha` + `xr1710g-flow-classifier-2.0-r1.apk` + initramfs `.itb`（14 MiB）全绿 |

---

## 3. 真机 RAM-only 分阶段实测结果

日志文件（宿主机易失 `/tmp/xr1710g-hil-tftp/`）：
- `serial-w8a-boot.log`、`wave8a-hil-probe.log`
- `serial-w8b-boot.log`、`wave8b-hil-probe.log`
- `serial-w8c-plan2-boot.log`、`wave8c-plan2-hil-probe.log`

| 验证项 | 结果 | 实机关键证据 |
|---|---|---|
| **54 MiB DTS 回收 (`dts-01`)** | **PASS** | `MemTotal`: `1,854,180 kB → 1,909,368 kB`（**+55,188 kB ≈ +53.9 MiB**）；`/proc/iomem` 零重叠 |
| **SWIOTLB 瘦身 (`config-01`)** | **PASS** | `software IO TLB: SWIOTLB bounce buffer size adjusted to 2MB`，`io_tlb_nslabs = 1024` |
| **4×A53 1.35 GHz Boost** | **PASS** | `scaling_max_freq = scaling_cur_freq = 1350000`，`boost = 1` |
| **统一 IRQ / 分域 RPS / `wan` `fq_codel`** | **PASS** | `IRQ 16 (1fc00000.pcie)` CPU2 独占、`IRQ 40 (mt76-npu.0)` 迁至 CPU1；`cpu/lan2/wan` `rps=3`、`phy*-ap*` `rps=c`；`wan` `mq 8001:` 下 **32/32 `fq_codel`**；`lan3/lan4` `rx-udp-gro-forwarding: on` |
| **NCT7802 硬件自动 / `xr-cgroup2` / 纯 AP** | **PASS** | `nct7802 pwm1_enable=2`（827 RPM, 29.25 °C）；`xr-cgroup2 selfcheck` 11/11 PASS；`wait_for_supplicant=0`、`wpa_supplicant=0`、三频 AP 快速拉起 |
| **控制面 ABI v2 & `MIB30` & `MIB13`** | **PASS** | `xr-box ctl info`: `abi=v2 caps=0x0000001f rmask=0x7f13a000 wmask=0x404ca000 healthy=true`；`MIB13=0xA5010019`（无虚假 `bridge-l4s: unlinked`，且明确标注 `DpArena` / `L4S` 无数据面消费者、未接线）；`MIB30` 热切 `0x56320004`/`0x56320005`/`0x56320001`/`0` 全部成功，`0x56320008` 保留位被拒 |
| **双 PPE & 32ch QDMA HTB/ETS & 懒 LRO** | **PASS** | `/sys/kernel/debug/ppe/summary`: `ppe0_en=1, ppe1_en=1, sram_entries=16384` + 4 项 refuse 计数；`wan` 上 `htb 1:` + `1:5`/`1:20` + `ets 5: offloaded` 全部成功；`qdma_default_wrr8=N`、`qdma_tx_irq_bank1=Y`、`pse_cdm4_rsv_pages=128`、`symmetric_dscp=Y`；懒 LRO `on/off` 零告警 |
| **SOE IPsec 硬件卸载 (`993-01..28`)** | **PASS** | `ethtool -K wan esp-hw-offload on` 后，实机成功安装出向与入向 `rfc4106(gcm(aes))` `mode packet` 硬件 SA（`SOE_OUT_SA_INSTALL_OK` + `SOE_IN_SA_INSTALL_OK`）；注：正常加解密完成走 QDMA RX，`/proc/interrupts` 中 `airoha-soe`（IRQ 31）仅报错误/序号事件，实机计数常为 `0` |
| **`dts-03` 关停闲置 540 MHz EIP-93** | **PASS** | `crypto@1fb70000` DT 状态 `disabled`，`dmesg` 0 次 EIP-93 探测 |
| **SNFI 100 MHz SIDLY (`994-01`)** | **降级安全回退（66.6 MHz）** | Wave 8 曾打印 `SNFI calibrated at 100000000 Hz: SIDLY phase=4 (pass_mask=0xff, window=8, id=efaa2300)`；但单 IO JEDEC-ID 探测在 `pass_mask=0xff` 时无法判别采样窗口，Round 3 驱动改为打印告警并**安全回退 66.6 MHz（`AIROHA_SNAND_SAFE_CLK_HZ`）**，回退失败则报错拒绝以未校准频率运行；保留 Dual-RX DMA 零拷贝 + 1 s 有界轮询，已删除未接线的 IRQ completion 死代码 |
| **AF_XDP 零拷贝 (`995-01`) & FlowSense v2** | **PASS** | `CONFIG_XDP_SOCKETS=y`（`airoha_netdev_xsk_wakeup` 就绪）；`xr1710g_flow_cls.o` JIT 加载并 pin `xr_flow_stats`/`xr_flow_events`；`xr1710g-flowsense-ringbuf`（1.8 MB RSS）运行并创建 `events.ndjson`/`flow.sock` |
| **Wave 8-C 方案 2（5G+6G 独占 PCIe0）** | **PASS（无需降级方案 1）** | `band 0` `dma/1024`（`0xd8450` PCIe2 Ring 21）、`band 1` `npu/1024`（`0xd4430 -> 0x1e80a020` PCIe0 Ring 19）、`band 2` `npu/1024`（`0xd4420 -> 0x1e806020` PCIe0 Ring 18）、`0xd7030 = 0x00107d01`；三频（2.4G + 5G + 6G 320 MHz SAE）齐开运行，Ring 18/19/21 指针全部推进对齐（`CIDX == DIDX == 0x16`），`rro_drop[3](TX0)=22`、`rro_drop[4](TX1)=22`、`rro_drop[1](TXFREE)=44`（44/44 HW Token 全回收），`token_count=0/16384`（SW Token 零泄漏），`8/8 harts traps=0`、`lost_total=0`、零 `CmpltTO`/AER |

---

## 4. 待决策项与下一步（M4 / 落盘）

1. **高负载三频客户端实测（待补测）**：当前已完成方案 2 无 STA 关联下的三频硬件环/寄存器/闭源 WA Token 回收实证；M1 Wi-Fi 上行 `PPE_WIFI_BUF_FREE > 0` 当前为**仿真验证通过 + 真机待真实 STA 流量复测**（且当前 `992-48 ndbg` debugfs / `xr-box ctl pmu` 均不暴露 `H1PpeTxEnq(76)/H1PpeTxKicks(77)`）；后续接入手机/Wi-Fi 7 终端复测高吞吐并发，若运行时内核只读 `plan2_health` debugfs + 独立脚本 `xr1710g-wifi-plan-watchdog` 告警触发降级判据（`xr-npud` 不承担该执行，无自动热切），可按人工指引回退至 R3 重基版 `work-parallel/r3-converge-agent5-mt76-plan2-c3/PATCHES/plan1-fallback/`（当前已完成 rebase/零冲突验证，实机刷机回归待硬件阶段）。
2. **本地提交与双仓同步（`EXTERNAL / 只读兄仓待用户协调同步`）**：当前 Wave 8/9 全量改动保留在 `xr1710g-npu-moonshot` 主仓；只读兄仓 `xr1710g-openwrt` 的 `.config` 漂移明确标记为 **`EXTERNAL / 待用户协调同步`**（`verify-xr1710g-dotconfig.sh` 已区分主仓 PASS 与兄仓 EXTERNAL 漂移）。
3. **M4（Wave 9）启动条件已就绪**：双核无锁 Wi-Fi TX（Hart 2 + Hart 5，静态 Token 切分 `0..4095 / 4096..8191`，绝不动 Hart 7）、Data SRAM 16 KiB 热状态搬迁、ARM64 `xr-npud` 纯 Rust Micro-ML AI QoS 闭环（消费 FlowSense v2 `flow.sock`）。
4. **R3 变基补丁重编号对齐（Linux `7.4-rc7` / `mt76 2026-12-17`）**：
   - **内核 `7.4-rc7`（`target/linux/airoha/patches-7.4/`）**：主线新增 `996-05`（PPPoE Egress MTU，`438d2f6399`）；Round 1–3 补丁顺延为 **`996-06..12`**（`996-06` Round 1 审计修复、`996-07` flowtable DSCP/ECN `hw_dscp_valid`、`996-08` PCS eye monitor、`996-09` SNFI Round 1 加固、`996-10` Lane 1 Round 3 upd_mem/SOE/DS-Lite/XSK、`996-11` Lane 1 XFRM 门控掩码 `0x60000000U`、`996-12` Lane 2 SNFI Round 3 安全回退 66.6 MHz/MMIO/删死 IRQ），另补 **`996-13`** `noalloc` 有界循环修复。
   - **`mt76` `2026-12-17`（`package/kernel/mt76/patches/`）**：主线占用 **`0046..0050`**，Plan 2 只读 `plan2_health` 遥测补丁由原 `0046` 顺延为 **`0051`**。
