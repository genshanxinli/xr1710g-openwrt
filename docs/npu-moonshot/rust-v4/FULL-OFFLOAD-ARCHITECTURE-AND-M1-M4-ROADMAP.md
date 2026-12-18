# XR1710G 全链路硬件加速打通总蓝图与 M1–M4 修订版路线图（Wave 7 实证校准版）

> **基线提交**：`127888aa29`（`exp/npu-moonshot-phase0` & `xr1710g`，工作区干净，未 `git push`）
> **修订日期**：2026-12-18（基于 Wave 7 六路全栈独立审查 + 6 路 DSH Subagent 证伪核验全量校准）
> **安全边界**：开发与验证阶段**严格 RAM-only（TFTP initramfs 实测）**，严禁写 Flash，严禁破坏宿主机 `wlan0`（`Xiaomi-5151515`）网络，严禁未经确认执行 `git push` 或删分支。

---

## 1. Wave 7 六路审查去重总结论（68 原始项 → 45 唯一实证项，含 8 项多路独立交叉命中）

### 1.1 多路独立交叉命中的 8 大核心事实
1. **双仓 `.config` 漂移（Lane 3 + Lane 4 + Lane 5 三路命中）**：`xr1710g-openwrt/.config` 仍选闭源 `airoha-en7581-mt7996-npu-firmware=y`、`# CONFIG_RUST_TOOLCHAINOPTS is not set`，丢失 Rust 控制面（`xr-box`/`xr-cgroup2`/`kmod-airoha-npu-ctl-rust`），且主仓 `.config:74` 与 `an7581.mk` 仍声明闭源默认包。
2. **QDMA 硬件 32 通道被截断为 4 通道（浪费 87.5%）+ HTB 叶子折回 Channel 0 缺陷（Lane 2 + Lane 6 两路命中）**：硬件 5-bit 全链路支持 32 通道 × 8 队列，`airoha_eth.h:31-32` 锁死 `4`，且 `opt->qid = 32 + channel` 经 `% 32` 后 `qid / 8 == 0` 导致 Channel 1–3 CPU 发包限速全部折回 Channel 0。
3. **NPU Hart 5/6/7 三核 100% 空转（浪费 37.5% NPU 算力）（Lane 3 + Lane 6 两路命中）**：累计空转 7.46 亿心跳；`l4s_poll_bridge_ch12` 为占位探测函数、`fasttab.classify()` 与 `tr471.rx_hook()` 均为 0 调用、Hart 6 OPA2 沙箱硬编码 64B 假上下文且禁止 MMIO/SRAM/DRAM。
4. **NPU 预留 DRAM（66–76 MiB）+ TX Token Buffer SRAM（精确 `22,016 B`）失配（Lane 1 + Lane 3 两路命中）**：`MT7996_HW_TOKEN_SIZE = 8192` vs 固件预留 `13,312` Token，闲置 `22,016 B` Buffer SRAM（当前总余量仅 `416 B`）及 `66–76 MiB` 物理 DRAM（首期保守可安全回收 **54 MiB**）。
5. **双 PPE `UPDMEM`/`DFT_CPORT`/`htb_destroy` 三重缺陷 + `gdm4_cdm1_qos` 未就绪（Lane 2 + Lane 6 两路命中）**：PPE1 独扛全部 LAN+Wi-Fi，PPE2 仅扛 WAN 且漏写 `UPDMEM` 与 GDM4 `DFT_CPORT`，`airoha_tc_htb_destroy` 漏调 `airoha_disable_qos_for_gdm34`。
6. **QDMA 8 路 IRQ 6 路闲置 + CPU2 硬中断 95.4% 碰撞（Lane 2 + Lane 4 两路命中）**：QDMA TX 全部钉死 Bank 0；`1fc00000.pcie (mt7996e)` 与 `mt76-npu.0` 双双绑死 CPU2；`xr-box/src/irq.rs` 缺失 `parent_pcie_irq()` 迁移逻辑。
7. **`992-44` 6RD 卸载被 `airoha_ppe_hw_init()` 清零 `PPE_FLOW_CFG_IP6_6RD_MASK` 自相矛盾（Lane 2 + Lane 6 两路命中）**。
8. **`xr1710g-flow-classifier`（eBPF FlowSense）存在 PPE 绑定后 1 MiB 观测盲区、仅支持纯 IPv4 及 `skb->mark =` 覆写冲突（Lane 5 + Lane 6 两路命中）**。

### 1.2 Wave 7 触发的 5 项重大架构修订（纠正旧路线假设）
1. **彻底否决“在 Hart 6 OPA2 上跑 AI QoS”**：OPA2 静态验证器硬禁 MMIO/SRAM/DRAM 且上下文为 64B 假数据 → **M4 Micro-ML（纯 Rust 整数 GBDT / INT8 MLP）固定部署在主机 ARM64 `xr-npud`**，采用「eBPF 首 8–16 包早期特征 + 绑定后统计/原地 FOE 改权」双阶段闭环。
2. **彻底否决“有线流量经 CDM3 绕道 NPU Hart 5 做 L4S”**：有线强绕 NPU 会破坏 PPE 10G SRAM Fast Path → **立即清除假状态 `MIB13.BRIDGE_L4S`**，有线拥塞控制走 **QDMA 硬件 HTB/ETS + WRED**，并将空闲 **Hart 5（`5 % 4 == 1`，零 `HW_MUTEX` 别名冲突，`DMA ch 2`）** 预留盘活为 **M4 双核 1600 MHz 并发 Wi-Fi TX 第二核心**（严禁用 Hart 7，因 `7 % 4 == 3` 与 Hart 3 共享锁 bank）。
3. **新增立等可取的高回报热修（前置进 Wave 8）**：
   - 修复 `cpufreq-tuning` 漏读 `scaling_boost_frequencies` → **立刻释放 4×A53 `1.35 GHz`（+12.5% 已验证算力）**；
   - 修复 `TLM_DEFAULT_CLOCK_HZ` `1 GHz → 800 MHz`（消除 20% 延迟/吞吐统计误差）；
   - 激活 Hart 2 `StaQEngine`（开 `STA_DROP | CLASSIC_ECN`、限额 `8192→256..512`、按 800 MHz 校准 tick、修 `probe[wcid]` Hart 2↔3 跨核竞态）；
   - 修复 `992-31` 默认全等权 WRR8（初始化 `REG_CHAN_QOS_MODE` 为 `WRR4+SP4` 并避免无标记 CPU 包随机 hash 污染高优队列）。
4. **M2 合入严格串行顺序与排雷**：
   - `phase5b-soe-ipsec` (`993-01..28` + `mt76/0039→0042`) 与 `phase5c-af-xdp-ebpf` (`995-01`) 存在 **quilt 硬冲突**，且 `995-01` 含 3 个 P0 缺陷 → **先合 `993-*` + `994-01` (SNFI 100 MHz) + `mtd2-ab-slot`（回滚安全网），再基于新 `airoha_eth.{c,h}` 重写并修复 `995-01`**；`phase5a-plus-wifi-crypto` 已由 PR #463 合入，直接归档。
   - M2 合入 SOE 后默认关闭闲置 540 MHz `EIP-93`（或降权修 Bug）。
5. **跨路权衡统一裁决**：
   - `CONFIG_NET_AIROHA_FLOW_STATS`：M1–M3 默认关闭（保留满血 16,384 SRAM FOE）；M4 开启 AI QoS 时提供可选 8K SRAM + 硬件流统计模式。
   - 默认队列：`wan` 先切 `fq_codel`（避开 `986` 且消除 `fq limit 10000p` 膨胀），M3 硬件 HTB/ETS 启用后由硬件队列接管；`lan3/lan4` 补齐 `rx-udp-gro-forwarding`。

---

## 2. 已锁定架构决策：2.4G 退回 Host DMA，双 NPU 通道专供 5G + 6G（Wave 7 逐寄存器核验版）

- **第一目标：方案 2（极限满血）**：
  - `2.4 GHz (Band 0)`：退出 PPE/NPU 下行卸载（`mt7996_net_fill_forward_path` 返回 `-EOPNOTSUPP`，显式禁 `MT_NPU_Q_TX`），改走普通 Host DMA **`Ring 21`**（PCIe2 Gen2 ×1, `0xd8450`，SW Token `8192..24575`）；
  - `6 GHz (Band 2)`：独占 **`WDMA0 → TDMA RX 0 → NPU TX 0 → Ring 18`**（PCIe0 Gen3 ×2, `0xd4420`，深度 **1024**，显式覆写 `npu_qid = 0`）；
  - `5 GHz (Band 1)`：独占 **`WDMA1 → TDMA RX 1 → NPU TX 1 → Ring 19`**（PCIe0 Gen3 ×2, `0xd4430`，深度 **1024**）；
  - **2 项硅片前置硬阻塞（已由 Lane 1 证实，必同步落地）**：
    1. `mt76/dma.c:691, 743` 必须由设备级 `mt76_npu_device_active(dev)` 改为队列级 **`mt76_queue_is_npu_tx(q)`**；
    2. 重排 `ZeroOS-NPU-rs` `MT7996_RING_DESC_OFFSETS` 将 `tx1` 移入 `PCIE0_WIN`（并消除现网 `EAGLE_RX1_WIN` 越界 16 KiB 历史 Bug），收缩未用 TX Token 回收 **`22,016 B` Buffer SRAM**，将 `EAGLE_TX_RING0_SIZE` + `mt7996_npu_hw_init` `band0` TXD 同步由 512 扩至 **1024**。
- **量化降级判据（触发任一条即切方案 1）**：
  1. 5G 打流 10s 内 PCIe0 `Ring 19` `CIDX` 推进但 `DIDX` 停摆 > 500 ms 或触发 PCIe AER/`CmpltTO`；
  2. 5G NPU 卸载发包后 `MT_RXQ_TXFREE_BAND0`（Ring 9）未回收 HW Token，30s 内 `tx_token_pool` 单调耗尽；
  3. 2.4G Host DMA `Ring 21` 出现 SW Token 泄漏或 Beacon/管理帧异常，且切回方案 1 后消失。
- **保底降级：方案 1（稳妥回退）**：
  - `2.4 GHz → Host DMA Ring 19`；`6 GHz → WDMA0/Ring 18 (PCIe0 Gen3×2, 1024)`；`5 GHz → WDMA1/Ring 21 (PCIe2 Gen2×1, 1024)`；`MT_WFDMA_HOST_CONFIG` 清 `BAND0_PCIE1` 置 `BAND1_PCIE1`；`EAGLE_RX1_WIN` 修正为 `0x8020`。

---

## 3. 修订后施工路线图（Wave 8 六路并行开发 → 分阶段 RAM-only 合拢实测）

| 阶段 | 施工内容 | 对应 Wave 8 派发路 | 实机验收门禁（全部严格 RAM-only） |
| :--- | :--- | :--- | :--- |
| **Wave 8-A（热修 + M1 + ABI v2）** | ① `cpufreq-tuning` 解锁 1.35G + IRQ 解绑 + `xr-box`/`xr-cgroup2` 修复；② M1 Wi-Fi 上行 `TDMA_TX_RING0 → PPE` 零 CPU 直通 + `StaQEngine` 校准 + `TLM 800 MHz` + 清假 L4S；③ ABI v2 四层打通 + 双仓 `.config` 同步 + 保守 54 MiB DTS 瘦身 | Agent 1 + Agent 4 + Agent 5 | 4×A53 跑满 1.35 GHz；CPU2 不再与 `mt76-npu.0` 撞核；Wi-Fi 上行命中 PPE `PPE_WIFI_BUF_FREE > 0` 且 CPU 趋近 0%；`xr-box ctl info` 显示 `abi=v2`；7/7 Wave 6 门禁全绿 |
| **Wave 8-B（双 PPE/QDMA 底座 + M2 分支合拢）** | ① 双 PPE `UPDMEM`/`DFT_CPORT`/`htb_destroy`/`6RD` 修复 + QDMA 32 通道解锁 & HTB leaf 折回修复 + 默认 `WRR4+SP4` + `915-01` 双向 DSCP + TX IRQ 迁出 Bank 0 + LRO 按需 + `rtl8261be` PAUSE；② 串行合入 `993-*` SOE IPsec（+ `mt76/0042`）+ `994-01` SNFI 100 MHz + `mtd2-ab-slot` + 重写修复版 `995-01` AF_XDP & IPv4/IPv6 首 16 包 FlowSense | Agent 3 + Agent 6 | 内核 7.4 全套 quilt 零冲突编译；SOE IPsec AES-GCM 硬件卸载通过；QDMA HTB/ETS 多通道生效且 `992-31` 优先级实测生效；SNFI 100 MHz SIDLY 校准 PASS |
| **Wave 8-C（M3 方案 2 优先/降级方案 1 + 6G）** | 优先部署 **方案 2**（2.4G Host Ring 21、6G WDMA0/Ring 18、5G WDMA1/Ring 19，双 1024 深度）；合规/屏蔽域解锁 5G `EHT160` + 6G `EHT320` + `mlo0`；如触发降级判据自动切方案 1 | Agent 2 | 2.4G/5G/6G 三频同时打流零 Token 泄漏、零 `CmpltTO`、5G+6G 并发无 HOL 崩速 |
| **M4（后续演进）** | 双核并发 Wi-Fi TX（`Hart 2 + Hart 5` + Token 静态分区 + `Data SRAM` 热态迁移）+ 主机 ARM64 `xr-npud` 纯 Rust Micro-ML AI QoS 闭环（eBPF 首 16 包 + FOE 统计/原地改权 + QDMA 32 通道动态主机隔离） | Wave 9 专项 | 全链路 10G + Wi-Fi 7 + AI 硬件 QoS 长稳压测 |
