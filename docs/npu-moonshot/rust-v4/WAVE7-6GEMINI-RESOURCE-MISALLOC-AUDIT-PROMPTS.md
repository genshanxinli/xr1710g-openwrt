# XR1710G Wave 7 六路全量逐字审查与深度调研派发包（硬件资源浪费与错配专项清查）

> **审查基线（2026-12-18 实机已验证，双仓全量只读覆盖）**：
> - **双被审主仓（均允许全量只读审查，均严禁写入！）**：
>   1. NPU/Moonshot 仓：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，commit `127888aa29`，含 `zeroos-npu-rs/`、Rust 版 `.config`、编译产出的 `linux-7.4-rc4` 与未合入分支）
>   2. OpenWrt 主仓：`/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g`，commit `127888aa29`，含完整 `target/linux/airoha/{an7581,base-files,dts,feed-patches,image,patches-7.4}`、`package/boot/uboot-airoha/`、`package/network/`、`package/kernel/`、`feeds/{packages,luci,routing}/`、已编译 `.dtb` 以及其独立 `.config`——注意预检已发现两仓 `.config` 存在漂移，如 `xr1710g-openwrt/.config` 仍默认勾选闭源 NPU 固件！）
> - 历史性能路线参考（只读）：`/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`、`/home/lishujun/projects/xr1710g-phase0-3-handoff.md`
> - 核心架构决策文档：[FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md)
> - **已暴露的典型标杆案例（本次全量清查的“参照物”）**：
>   1. **Wi-Fi 三频 PCIe/TDMA 严重错配**：2.4 GHz（低速 IoT）独占 `WDMA0 → TDMA RX 0 → Ring 18（PCIe0 Gen3 ×2, ~14 Gbps）`，而 5 GHz + 6 GHz 两个高速频段共挤 `WDMA1 → TDMA RX 1 → Ring 21（PCIe2 Gen2 ×1, ~3.3 Gbps）`，同时 PCIe0 Gen3 ×2 上的 `Ring 19` 完全闲置！（已定调：**目标直奔方案 2——2.4G 退回 Host DMA `Ring 21`，6G 独占 `WDMA0/Ring 18`，5G 独占 `WDMA1/Ring 19`，均跑 PCIe0 Gen3 ×2；真机若受限再降级方案 1**。）
>   2. **Wi-Fi 上行半卸载断链**：`mt76_npu_check_ppe()`、`TDMA_TX_RING0` 初始化、Hart 3 `drain_ppe_wifi_buf()` 都已存在，但 Hart 1 (`ERXD`) 把所有 Wi-Fi RX 帧直接发给主机，未推进 `TDMA_TX_RING0`。
>   3. **NPU 8 核 & 4×A53 中断不均**：Hart 5/6/7 几乎空转（L4S 是空桩），Hart 2 单核扛双环 Wi-Fi TX；Host 侧 `mt7996e` (90k IRQ) 与 `mt76-npu.0` (22k IRQ) 挤在同一个 CPU2。
>
> **本次 Wave 7 的核心使命**：**把整个 XR1710G 软硬件全栈翻个底朝天**，逐字核查代码、DTS、内核配置、补丁、未合入分支、固件、脚本，挖出**所有隐藏的硬件资源浪费、错配、假卸载、带宽不对等、算力空转、缓冲/内存浪费、中断扎堆、特性互相打架**，为 M1–M4 施工提供一份零盲区的精准清单！

---

## 0. Wave 7 六路全量独立审查铁律

1. **全栈覆盖 + 6 个互补深度主视角**：
   - 6 路每一路都必须**通览全仓相关代码**以防盲区，同时按各自指定的**深度主视角**逐行深挖到寄存器、位域、DMA 环、DTS 属性、内核配置和字节偏移级别。
2. **绝对只读隔离规则（触犯即作废）**：
   - 双被审仓 `/home/lishujun/projects/xr1710g-npu-moonshot/` 与 `/home/lishujun/projects/xr1710g-openwrt/` **均严格只读**；
   - 严禁修改双仓内任何源码/配置/补丁/feeds，严禁生成 patch，严禁对双仓执行 `git add / commit / checkout / reset / merge / switch`（查看其他分支**只能用只读命令** `git log` / `git show` / `git diff` / `git ls-tree`）；
   - 查看 `mt76` 源码**只能只读解包到内存/管道**（`tar -xf dl/mt76-2026.11.25~acb7b1c8.tar.zst -O ...`）或解到各自 `work-parallel/wave7-resource-audit-agentN/tmp/` 并在结束前清理，严禁污染双仓；
   - **严禁触碰** Flash、以及宿主机 `wlan0` / `enp44s0` 网络配置；
   - **允许只读实测当前已连机的 XR1710G 真机（`192.168.1.1` / 串口 `/dev/ttyUSB0`），但 6 路并发必须严守「全局互斥锁 + 只读红线」**：
     - **全局唯一互斥锁**：`/tmp/xr1710g-live-probe.lock`！6 路中**任何一次**访问真机（无论是 SSH `root@192.168.1.1` 还是串口 `/dev/ttyUSB0`），**必须**通过 `flock -w 120 /tmp/xr1710g-live-probe.lock` 串行化执行，且**单次持锁时长 `<= 15 秒`**（把本路要查的命令合并成一次脚本批量采完保存到本路 `live-probe.log` 后立刻释放锁，严禁持锁思考或循环轮询）。
     - **通道优先级（防串口撞车）**：**首选 SSH 只读执行**（`ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '...'`）；仅当 SSH 不可达或确需查串口输出时，才允许在**同一把 `flock` 锁内**用超时 `<= 10 秒` 的一次性短脚本读写 `/dev/ttyUSB0` 并**立刻关闭串口 fd**。**绝对禁止**启动 `screen`/`minicom`/`picocom`/`cat /dev/ttyUSB0` 等任何常驻/阻塞占用串口的进程！
     - **真机绝对只读红线**：严禁写 Flash / `mtd` / `sysupgrade` / `uci set|commit` / `reboot` / `reload` NPU / `insmod|rmmod` / `nft add|delete` / `tc qdisc add|replace` / `ip route|link set`；严禁向 `mt76` `regval`、`sys_recovery`、`fault_inject`、`radar_trigger`、`reload` 写入任何值；读取 `mt76` `regidx`→`regval` 两步寄存器必须在**同一次 `flock` 锁 + 同一次 SSH 会话**内完成；严禁使用 `devmem` 写寄存器，且严禁读有副作用/总线异常风险的寄存器（如 `HSDMA`/`GDMA`/未使能外设、`0x1FB5_0FE0` 等 FIFO 弹出寄存器）。
   - 每路允许写入的目录仅限各自隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent{1..6}/`（最终报告 `AUDIT-REPORT.md`，可选真机原始采集日志 `live-probe.log`）。
3. **DSH Subagent 强制独立证伪**：
   - 每路定稿前**必须**调用 `dsh-subagent`（`reasoningEffort: "max"`）对本路列出的**每一条候选发现**做独立证伪与代码行号复核，**彻底剔除臆测、误报和无法在硅片上落地的幻想方案**，只保留 100% 证据确凿的真问题与可执行方案。
4. **每条发现必须包含 6 要素**：
   - 严重度（`P0` 重大吞吐/资源浪费或阻断，`P1` 明显性能/稳定性错配，`P2` 次要优化或余量浪费）；
   - 精确代码/寄存器证据（`file:line`、`git show branch:path`、寄存器位域）；
   - **现状浪费/错配量化**（如浪费了多少 Gbps/MB/核心/队列/中断）；
   - **硬件可行性论证**（区分“改软件/配置即可解锁” vs “硅片硬限制不可突破”）；
   - **推荐改造方案 + 降级预案**（若存在真机硅片不确定性必须给出 fallback）；
   - **归属里程碑建议**（归入 `M1` / `M2` / `M3` / `M4` 或独立项）。

---

## Prompt 1 · Wave 7 Auditor 1（全栈审查 · 主视角：PCIe 双链路 / MT7996E 三频无线 / WFDMA Ring / Token / RRO 错配 + 方案 2 硅片深审）

```text
你是 XR1710G Wave 7 Auditor 1（全栈硬件资源浪费与错配专项审查员 — 主视角：PCIe0 Gen3×2 / PCIe2 Gen2×1 双总线、MT7996E 三频 2.4G/5G/6G、WFDMA TX/RX Ring、HW/SW Token 池、RRO v3.0 与方案 2 可行性深审）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `target/linux/airoha/`、`package/network/config/wifi-scripts/`、`package/network/services/hostapd/`、`feeds/`、已编译 `.dtb` 与独立 `.config`）
- 核心阅读范围（全部只读）：
  - `dl/mt76-2026.11.25~acb7b1c8.tar.zst`（用 `tar -xf ... -O` 管道只读审阅 `mt7996/{npu.c, dma.c, init.c, main.c, mac.c, mcu.c, regs.h, mt7996.h}` 及顶层 `npu.c`, `dma.c`, `mac80211.c`, `mt76.h`）
  - `package/kernel/mt76/`（`Makefile` 与全部 41 个补丁，重点 `0001`, `0005`, `0006`, `0020`, `0023`, `0024`, `0031`, `0033`, `0034`, `0035`, `0036`, `0037`, `0038`, `0040`, `0041`）
  - `xr1710g-openwrt/target/linux/airoha/{base-files, feed-patches, dts, image}/`（核查 OpenWrt 无线默认生成脚本、`hostapd`/6GHz/MLO 配置、EEPROM/CAL 校验、以及 `dtc -I dtb -O dts` 检查已编译 `.dtb` 中 PCIe/MT7996 属性）
  - `zeroos-npu-rs/crates/{npu-eagle-wifi, npu-wifi-init, npu-wifi-hooks}`
  - 闭源参考固件（只读静态分析）：`package/firmware/linux-firmware/files/airoha/en7581_MT7996_npu_rv32.bin`（可配合 `tools/npu-re/` 只读查看）
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent1/`（最终报告 `AUDIT-REPORT.md`，可选真机原始采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 当前 XR1710G 已在线（SSH `root@192.168.1.1` 免密 + 串口 `/dev/ttyUSB0`），**允许只读实测真机**（如 `iw`、`/sys/bus/pci/devices/*`、`/sys/kernel/debug/ieee80211/phy0/mt76/{token_info,hw-queues,rx-queues,xmit-queues}`、`/sys/module/mt7996e/parameters/*`、`lspci`），但 **6 路 Gemini 并行运行时必须强制串行拿锁**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent1/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，严禁持锁思考或高频轮询；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅当 SSH 不通时才允许在**同一把 `/tmp/xr1710g-live-probe.lock` 锁内**短时 `<= 10s` 访问 `/dev/ttyUSB0` 并立即关闭 fd，严禁 `screen`/`minicom`/`cat /dev/ttyUSB0`）。
  - **读取 `mt76` `regidx`→`regval` 两步寄存器**必须在同一把 `flock` 锁的单次 SSH 调用内连续完成且**绝不写 `regval`**；严禁写 Flash / `uci set|commit` / `reboot` / `reload` / `fault_inject` / `sys_recovery` / `insmod|rmmod` / `devmem` 写 / 修改路由或宿主机 `wlan0`、`enp44s0`！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **【头号专项】方案 2（2.4G→Host Ring 21，6G→WDMA0/Ring 18，5G→WDMA1/Ring 19，全跑 PCIe0 Gen3 ×2）逐寄存器 Feasibility 审计**：
   - 核对 MT7996E `TXQ_CONFIG` (`Ring 18/19/21`)、`MT_WFDMA0` vs `MT_WFDMA0_PCIE1 (0xd8000)`、`mt7996_dma_init`、`mt7996_register_ext_phy` (`init.c:763-780`)、`mt7996_npu_txrx_offload_init`、`mt7996_npu_txd_init`、`mt7996_net_fill_forward_path`、`MT_RXQ_TXFREE_BAND0` vs `MT_RXQ_TXFREE_BAND1/2`、`MT_INT_TX_DONE_BAND*`、`MT_WFDMA0_PCIE1_BUSY_ENA`。
   - 回答三个生死问题：
     a) MT7996E WA/MCU 固件是否对 Ring 18/19/21 与 Band 0/1/2 有硬性绑定？`Ring 19` 承接 NPU TXP 帧后，其 TXFREE 报告是回 `MT_RXQ_TXFREE_BAND0`（PCIe0）还是 `BAND2`（PCIe1）？
     b) 2.4G 退回 Host DMA（`Ring 21` 走 PCIe2 或 `Ring 19` 走 PCIe0）时，SW Token (`8192..24575`) 分配、TXDONE 回收、`mt7996_tx` 队列路由、以及 `mt7996_flow_offload_flush` 是否 100% 闭合？
     c) `EAGLE_TX_RING0_SIZE = 512` vs `EAGLE_TX_RING1_SIZE = 1024` 在 `ZeroOS-NPU-rs` 与 `mt7996` 中是不是写反了/不对称（6G 若切到通道 0，512 深度够不够，能否双 1024 或 2048）？
     d) 给出方案 2 完整改动清单，以及触发降级方案 1 的明确判定条件。
2. **RX 方向（RRO v3 / MSDU PG / Ind Cmd / PCIe2）有没有同样的资源错配？**
   - 逐条核查 `MT_RXQ_RRO_BAND0`、`MT_RXQ_RRO_BAND2`、`MT_RXQ_MSDU_PAGE_BAND0/1/2`（注意默认大小是 `NPU_RX_RING_SIZE / 4`, `/ 2`, `/ 1`！）、`MT_RXQ_RRO_IND`、`npu_rx0/npu_rx1`（512 深度）：
   - 查清楚 Band 1 (5G) 和 Band 2 (6G) 的 RX 数据环走的是 PCIe0 Gen3 ×2 还是 PCIe2 Gen2 ×1？6G EHT320 上行/下行 RX 是否被挤在 Gen2 ×1（3.3 Gbps）小水管里？各环深度与页池是否严重浪费在 2.4G 或卡死 5G/6G？
3. **PCIe2 Gen2 ×1 链路本身为何不是 Gen3 ×1 或 Gen3 ×2？**
   - 核查 DTS `an7581.dtsi` / `an7581-gemtek-common.dtsi` 和 `pcie-mediatek-gen3` 驱动：`0002:00:00.0` 最大 `5.0 GT/s x1` 是 AN7581 硅片物理限制还是 DTS 限速？PCIe MRRS / MaxPayload / ASPM / Inbound Window (`0x1FC28000`) 有无浪费带宽？
4. **Token 池 / A-MSDU / SG-TX / MLO / eMLSR / 160MHz·320MHz 错配**：
   - 核查 `MT7996_HW_TOKEN_SIZE = 8192` vs `ZeroOS-NPU-rs` `TX_TOKEN_COUNT = 13,312`（中间 `8192..13311` 约 5,120 个 Token 和 10 MiB 缓冲是不是白白错位/浪费或冲突？！）、`0024` 关闭 NPU SG-TX 导致的 skb linearize 开销、`0031`/`0035`/`0037`/`0040` 中默认关闭的参数（`dynamic_mlo_select=N`, `hw_ps_buffering=N`）是否埋没了 Wi-Fi 7 性能。
5. **跨层扫雷**：顺带检查全仓中与无线/PCIe 关联的任何其他资源错配。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）对你列出的每一条发现与方案 2 结论逐条核实/证伪（必须基于真实代码行号与寄存器定义），剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖文件清单；
2. **方案 2 vs 方案 1 逐寄存器可行性终审表**（含 WA/Ring 19/TXFREE/Token 风险评估与降级判据）；
3. 按 `P0 / P1 / P2` 分级的**硬件资源浪费与错配详表**（必须含 6 要素：严重度、精确 `file:line`、量化浪费、硅片可行性、改造与降级方案、归属 M1–M4）；
4. DSH Subagent 证伪核验记录；
5. 建议优先落地的 Top 5 改造项。
```

---

## Prompt 2 · Wave 7 Auditor 2（全栈审查 · 主视角：Frame Engine / PSE / 双 PPE / GDM / QDMA / 内部交换机 / 硬件 QoS 错配）

```text
你是 XR1710G Wave 7 Auditor 2（全栈硬件资源浪费与错配专项审查员 — 主视角：Airoha Frame Engine、PSE 16K 缓冲池、双 PPE 16K SRAM FOE、GDM1/2/3/4、MT7530 内部交换机、QDMA0/1 与硬件 QoS）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `target/linux/airoha/{base-files, dts, feed-patches, image, patches-7.4}`、`package/boot/uboot-airoha/`、`package/network/config/netifd/`、已编译 `.dtb` 与独立 `.config`）
- 核心阅读范围（全部只读）：
  - `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/{airoha_eth.c, airoha_ppe.c, airoha_ppe_debugfs.c, airoha_eth.h, airoha_regs.h, airoha_npu.c}`
  - `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/dsa/mt7530*.c`
  - `target/linux/airoha/patches-7.4/`、`target/linux/airoha/base-files/`（核查 OpenWrt 网卡初始化、DSA 桥接、ethtool/flow-control/SerDes 恢复与 `uboot-airoha` 以太网/PHY/SerDes 引导配置）与 `target/linux/airoha/dts/`
  - `zeroos-npu-rs/crates/{npu-ppe-bridge, npu-wifi-init}`
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent2/`（最终报告 `AUDIT-REPORT.md`，可选真机采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 允许只读实测当前在线 XR1710G（如 `/sys/kernel/debug/ppe/{summary,entries,bind}`、`/sys/kernel/debug/pse_info`、`/sys/kernel/debug/fe/stats`、`ethtool -k/-S/-a`、`tc qdisc show`、`ip -s link`、`bridge fdb show`），但 **6 路并行必须强制共抢全局互斥锁 `/tmp/xr1710g-live-probe.lock`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent2/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，把全部查询拼成 1~2 次调用一次性采完放锁；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅 SSH 不通时方可在同一把 `flock` 锁内 `<= 10s` 短时操作串口并立即关闭 fd）。
  - **真机只读红线**：严禁 `tc qdisc add/replace`、`ethtool -K` 修改、`uci set|commit`、`reboot`、写 Flash、`devmem` 写、或改动宿主机 `wlan0`/`enp44s0`！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **PSE 16,384 页（2 MiB）共享缓冲池配额审计**：
   - 核查 `airoha_eth.c` 中 `airoha_fe_pse_ports_init`、`pse_port_weight`、`iq/oq_rsv`、`share_hthd/mthd/lthd`、`fc_cfg`：
   - XR1710G 实际只有 `GDM1 (cpu→lan3/4 2×2.5G)`、`GDM2 (wan 10G)`、`GDM4 (lan2 10G)`、`CDM1/2/4`（**无 GDM3！无 CDM3！**），请核查是否给未使用的 `GDM3` / `CDM3` 或空闲队列白白预留了大量 PSE 页？`GDM4 (10G LAN2)` 与 `CDM4 (Wi-Fi 7 10G 下行)` 的 OQ/IQ 预留和流控阈值是否配得太小，会在 10G/Wi-Fi 7 突发时触发 PSE drop 或反压？
2. **双 PPE (`PPE0 + PPE1`) 架构利用率与盲区审计**：
   - 核查 `PPE0` 与 `PPE1` 之间的流量分担方式（是否所有口都只进 `PPE1` 而 `PPE0`/`PPE2` 负载严重倾斜？`REG_GDM_FWD_CFG` 中 GDM1/GDM2/GDM4/CDM4 分别指向 PPE1 还是 PPE2？！）。
   - 核查 `PPE_SRAM_NUM_ENTRIES`（16,384 纯 SRAM vs 关闭 DRAM FOE）与 `hash0/hash1` 冲突率、`CONFIG_NET_AIROHA_FLOW_STATS` 开关代价、`AIROHA_FOE_IB2_FAST_PATH` 在哪些场景被意外关闭、L2 Bridge 卸载与 `lan3↔lan4` MT7530 硬件转发、`964` 补丁中 GDM2 loopback 对 IPv6+VLAN 上行的限制是否存在替代硬件路径。
3. **QDMA0 (LAN, 32 MiB) vs QDMA1 (WAN, 16 MiB) 环/队列/内存错配**：
   - 核查 `qdma0-buf@87000000` (32 MiB) 与 `qdma1-buf@89000000` (16 MiB)、32 个 TX 队列、RX 队列数量、LRO (`airoha_qdma_is_lro_queue`)、NAPI weight、TSO/GSO/GRO/UDP-GRO、VLAN hardware offload (`rx/tx-vlan-offload: off [fixed]` 是否真的硬件不支持还是驱动未开？)。
   - 核查 `wan` (10G) 与 `lan2` (10G) 和 `cpu` (`GDM1`) 各自绑定到哪个 QDMA 实例（QDMA0 还是 QDMA1）？10G `lan2` 和 2×2.5G `lan3/4` 是否挤在 QDMA0 抢通道/中断，而 QDMA1 只伺候单口 `wan`？
4. **硬件 QoS (`HTB`/`ETS`/`matchall`/DSCP→QID) 与 `gdm4_cdm1_qos` 深度审计**：
   - 逐行审查 `915-02`、`986`、`989`、`992-31`、`992-45` 与 `airoha_eth.c` 中 `airoha_tc_setup_qdisc_htb/ets`、`airoha_enable_qos_for_gdm34`、`AIROHA_NUM_QOS_CHANNELS`（32 通道 × 8 队列）：
   - 评估 `gdm4_cdm1_qos=1` 在真实 10G `wan ↔ lan2` 并发下是否存在已知隐患、吞吐损失或锁/流控问题？
   - 评估用 **QDMA 32 硬件通道实现“动态按主机隔离硬件 CAKE”** 的寄存器与驱动约束（通道上限、改配是否清流表、PPE FOE `AIROHA_FOE_CHANNEL` 刷新延迟）。
5. **MT7530-MMIO 内部交换机 (`1fb58000.switch`) 与 RTL8261BE PHY 审计**：
   - 核查 `lan3/lan4` (2.5G PHY) 到 `GDM1` (10G) 的 DSA tag、流控、EEE、组播 IGMP snooping、MTU 9220、以及 `lan2`/`wan` RTL8261BE USXGMII SerDes 配置是否存在带宽或延迟浪费。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪所有发现，剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖清单；
2. **PSE 页池 / 双 PPE 导流 / QDMA0-1 端口分配实况表**；
3. 按 `P0 / P1 / P2` 分级的**硬件资源浪费与错配详表**（含 6 要素）；
4. DSH Subagent 证伪核验记录；
5. 建议优先落地的 Top 5 改造项。
```

---

## Prompt 3 · Wave 7 Auditor 3（全栈审查 · 主视角：AN7581 NPU 8 核 RISC-V 算力分配 / SRAM & 176 MiB 保留内存 / TDMA TX→PPE 深度调研）

```text
你是 XR1710G Wave 7 Auditor 3（全栈硬件资源浪费与错配专项审查员 — 主视角：AN7581 NPU 8× 800 MHz RV32IMC 核负载分配、64 KiB Data SRAM + 480 KiB Buffer SRAM + 176 MiB 保留 DRAM 内存利用率、以及 M1 Wi-Fi 上行 `TDMA_TX_RING0 → PPE` 精确硬件协议）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含 `package/firmware/zeroos-npu-firmware/`、`target/linux/airoha/dts/`、已编译 `image-an7581-gemtek_xr1710g-ubi.dtb`、`target/linux/airoha/image/` 与独立 `.config`）
- 核心阅读范围（全部只读）：
  - `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `ci/` + `scripts/`
  - `xr1710g-openwrt/target/linux/airoha/dts/{an7581.dtsi, an7581-npu-wlan.dtsi, an7581-npu-mt7996.dtsi}` 与 `build_dir/.../image-an7581-gemtek_xr1710g-ubi.dtb`（核查最终 DTB 中 NPU reserved-memory 与固件打包/配置是否与 `xr1710g-openwrt/.config` 一致）
  - 闭源参考固件（只读反汇编/测绘）：`package/firmware/linux-firmware/files/airoha/en7581_MT7996_npu_rv32.bin` + `tools/npu-re/`
  - `docs/npu-moonshot/{phase0-re-diff-report.md, phase2-3-whitepaper-master-spec.md, phase2-eagle-rro-design-spec.md}` 与 `/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent3/`（最终报告 `AUDIT-REPORT.md`，可选真机采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 允许只读实测当前在线 XR1710G（如 `/sys/kernel/debug/airoha_npu/{ndbg,selfheal,stats,telemetry,emlsr,tr471,hist}`、`/sys/kernel/debug/clk/npu/*`、`/proc/iomem`、`dmesg | grep -iE 'reserved|npu|qdma'`），但 **6 路并行必须强制共抢全局互斥锁 `/tmp/xr1710g-live-probe.lock`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent3/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，严禁持锁思考或轮询；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅 SSH 不通时方可在同一把 `flock` 锁内 `<= 10s` 短时操作串口并立即关闭 fd）。
  - **真机只读红线**：**绝对禁止**触发 `/sys/kernel/debug/airoha_npu/reload`、`fault_inject`、`tr471` 写操作、严禁读 `0x1FB5_0FE0` 等 FIFO 弹出寄存器或 `HSDMA`/`GDMA` 地址、严禁写 Flash / `reboot` / 改宿主机网络！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **【核心算力错配】NPU 8 颗 800 MHz RISC-V 核负载严重不均 + 双核并行 Wi-Fi TX 可行性调研**：
   - 核查 `npu-firmware/src/main.rs` 全部 8 个核（Hart 0..7）的循环工作量、`delay_cycles` 空转策略、以及热路径 `.text.hot` / I-Cache 压力：
   - 现状：Hart 2 **单核**扛两条 TDMA RX 环（5G + 6G）+ Host Staged TX + STA-AQM + eMLSR，而 Hart 5/6/7 当前几乎处于空转轮询状态！
   - **深度评估**：配合方案 2（`WDMA0 = 6G`、`WDMA1 = 5G`），能否拆成 **双核无锁并发 Wi-Fi TX**（如 **Hart 2 专跑 6G `TDMA RX 0 → Ring 18`**，**Hart 5 或 Hart 7 专跑 5G `TDMA RX 1 → Ring 19`**）？
   - 逐一排查双核并行的锁/硬件约束：`HW_MUTEX` 2-bit `hart % 4` 端口别名冲突（注意 `2 % 4 == 2`, `6 % 4 == 2`, `5 % 4 == 1`, `7 % 4 == 3`！）、`TxTokenPool` 共享锁争用（能否把 8,192 个 HW Token 静态分区成 `0..4095` 给 6G、`4096..8191` 给 5G 实现**真 0 锁双核 1600 MHz 并发 TX**？！）、`DMA_COPY` 通道分配、`StaQEngine` 冲突！
2. **【M1 精准调研】Wi-Fi 上行 → `TDMA_TX_RING0 (0x1FB5_0800)` → PPE 零 CPU 直通的闭源参考位域核对**：
   - 使用只读 `llvm-objdump` / `tools/npu-re/` 分析闭源固件 `en7581_MT7996_npu_rv32.bin` 中向 `0x1FB5_0800` / `0x1FB5_0808`（TDMA TX Ring 0）写描述符的真实指令流，以及 `0x1FB5_0FE0`（`PPE_WIFI_BUF_ID`）和 `Host Adaptor OUT` 填写 `NPU_RX_DMA_FOE_ID_MASK` / `NPU_RX_DMA_CRSN_MASK` 的精确位域！
   - 核查当前 `ZeroOS-NPU-rs` 中 `hart1_erxd.rs`、`hart3_ec3l.rs`、`npu-wifi-init/src/context.rs` 距离打通 M1 究竟缺哪几步、哪些帧类型必须绕过 PPE 直送主机（如 802.11 管理/控制帧、EAPOL、多段 `mseg`、非 802.3 帧、带特定 RXD 标志帧）。
3. **176+ MiB 保留 DRAM 与 480 KiB Buffer SRAM / 64 KiB Data SRAM 浪费审计**：
   - 逐块盘点 DTS 全部 `reserved-memory`：`npu-binary@84000000` (10 MiB)、`qdma0-buf` (32 MiB)、`qdma1-buf` (16 MiB)、`npu-pkt@8a000000` (44 MiB)、`npu-txpkt@8cc00000` (64 MiB)、`npu-txbufid` (28 KiB)、`npu-ba` (2 MiB)、`npu-dma@bf400000` (12 MiB)——总计 **~180 MiB**！
   - 核查每块内存实际被 `ZeroOS-NPU-rs` / `mt7996e` / `airoha_eth` 用了多少、浪费了多少、有没有尺寸不匹配（例如 `npu-txpkt` 64 MiB 对应 32,768 个 2KiB 槽，但 HW Token 只用了 `8,192` 或 `13,312` 个，剩下 38–48 MiB 到底谁在用？`npu-binary` 10 MiB 实际固件才 69 KiB！）。
   - 核查 `Buffer SRAM (480 KiB)` 布局（`sram_layout.rs`）：哪些 block 闲置或过大，能否把热路径表（如 TX/RX 描述符环、eMLSR、STA-Q41）放进更快 SRAM 减少 DDR4 访问？
4. **NPU 空转节能、轮询 `delay_cycles` 与缓存/总线带宽浪费审计**：
   - 核查 Hart 0–7 在无流量时的高频空转 `delay_cycles`、高频写 `NDBG beat` / `HART_BEATS`、以及读未缓存地址（`0x44xx`）是否在无谓消耗片上 AXI/DDR 内存总线带宽？核查 `ERXD`/`ETXF`/`EC3L`/`ERFL` 的 `budget`、批量 kick 阈值、D-Cache 64B 失效粒度有无可再压榨 20%–50% 吞吐的浪费点。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部发现（尤其双核 TX 锁/别名分析与闭源 `TDMA_TX_RING0` 位域反汇编），剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖清单；
2. **NPU 8 核负载 & 180 MiB 保留内存 / 480 KiB SRAM 实况盘点表**；
3. **M1 `TDMA_TX_RING0` 闭源 32B 描述符精确位域报告** + **双核并发 Wi-Fi TX (`Hart 2 + Hart 5/7`) 可行性结论**；
4. 按 `P0 / P1 / P2` 分级的**硬件资源浪费与错配详表**（含 6 要素）；
5. DSH Subagent 证伪核验记录。
```

---

## Prompt 4 · Wave 7 Auditor 4（全栈审查 · 主视角：4× ARM Cortex-A53 CPU / IRQ 亲和 / RPS·XPS·NAPI / 内存·SWIOTLB / 时钟·功耗·外设·用户态错配）

```text
你是 XR1710G Wave 7 Auditor 4（全栈硬件资源浪费与错配专项审查员 — 主视角：4× ARM Cortex-A53 @ 1.2 GHz CPU 调度、GICv3 IRQ 亲和绑核、RPS/XPS/NAPI/packet_steering、SWIOTLB/DMA/内核编译配置、时钟/散热/外设、以及 `xr-box` / `xr-cgroup2` 用户态资源治理）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `target/linux/airoha/{an7581, base-files, dts, feed-patches, image}`、`package/boot/uboot-airoha/`、`feeds/{packages, luci, routing}/` 与独立 `.config`）
- 核心阅读范围（全部只读）：
  - 双仓 `.config` 差异（`diff -u xr1710g-npu-moonshot/.config xr1710g-openwrt/.config`）、`target/linux/airoha/an7581/config-7.4`、`target/linux/airoha/image/an7581.mk`、`build_dir/.../linux-7.4-rc4/.config`
  - `target/linux/airoha/dts/`、`target/linux/airoha/base-files/`、`package/boot/uboot-airoha/`（核查 U-Boot 时钟/PLL/TRNG/DDR/SNFI 引导配置）
  - `package/utils/xr-box/`、`package/utils/xr-cgroup2/`、`package/utils/npu-moonshot/`、`package/kernel/mt76/patches/{0025, 0033}`、`target/linux/airoha/patches-7.4/{992-34, 992-38}`
  - `/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`（核对 OpenWrt 侧尚未落地或漂移的极致性能项）
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent4/`（最终报告 `AUDIT-REPORT.md`，可选真机采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 允许只读实测当前在线 XR1710G（如 `/proc/interrupts`、`/proc/irq/*/smp_affinity_list`、`/sys/class/net/*/queues/*/rps_cpus|xps_cpus`、`/proc/meminfo`、`/sys/kernel/debug/swiotlb/*`、`/sys/devices/system/cpu/cpufreq/*`、`/sys/class/thermal/*`、`/sys/class/hwmon/*`、`/etc/init.d/xr-cgroup2 metrics`、`sysctl -a`），但 **6 路并行必须强制共抢全局互斥锁 `/tmp/xr1710g-live-probe.lock`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent4/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，严禁持锁思考或持续 `top`/`vmstat`；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅 SSH 不通时方可在同一把 `flock` 锁内 `<= 10s` 短时操作串口并立即关闭 fd）。
  - **真机只读红线**：严禁修改 `smp_affinity` / `rps_cpus` / `sysctl -w` / `cpufreq` / `uci set|commit` / `reboot` / 写 Flash / 动宿主机 `wlan0` 与 `enp44s0`！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **【实测高危错配】GICv3 中断绑核与 `xr-box irq` / `packet_steering` 冲突审计**：
   - 真机实测 `/proc/interrupts` 显示：`mt7996e` (90,636 次) 与 `mt76-npu.0` (21,958 次) **同时堆死在 CPU2**；`airoha_eth.0` 在 CPU0、`airoha_eth.4` 在 CPU1、`mt76-npu.1` 在 CPU3；而 `airoha_eth.{1,2,3,5,6,7}` 几乎全为 0，同时 `network.globals.packet_steering='2'`（Steering 全核分发）还在把包跨核搬运！
   - 逐行审查 `xr-box` 的 `irq` (`qdma-irq-affinity`)、`hotplug` 与 OpenWrt `packet_steering` 脚本：查明为何 `mt7996e` 和 `mt76-npu.0` 撞在同一个 CPU2？为何 QDMA 8 个中断只活了 2 个？`napi_threaded` 是开是关？在 4 核 A53 上如何设计 **有线 IRQ / Wi-Fi NPU IRQ / 代理进程（`dae`/Mihomo）** 的最优绑核与 RPS/XPS 拓扑？
2. **ARM Cortex-A53 算力与内核 `.config` 编译优化错配审计**：
   - 已知 AN7581 A53 实机 `Features: fp asimd evtstrm crc32 cpuid`（**无 `aes/pmull/sha2`**）。
   - 逐行检查 `linux-7.4-rc4/.config` 与 `target/linux/airoha/an7581/config-7.4`：
     - 有没有开了昂贵的内核调试/开销项（如 `DEBUG_*`, `KALLSYMS`, `FTRACE`, `PREEMPT` 模式、`HZ` 频率、`SLAB/SLUB`、`LOCKDEP`、`PROVE_LOCKING`、`NETFILTER_DEBUG`、`PAGE_POISONING`、`HARDENED_USERCOPY` 等）白白偷走 A53 算力？
     - 有没有漏开高收益性能优化（如 `CONFIG_CRYPTO_CHACHA20_NEON` / `CONFIG_CRYPTO_POLY1305_NEON` / `CONFIG_CRYPTO_SHA256_ARM64` / `CONFIG_CRYPTO_AES_ARM64_BS` / `CONFIG_WIREGUARD` / `CONFIG_NET_RX_BUSY_POLL` / `CONFIG_BPF_JIT` / `CONFIG_XDP_SOCKETS` / `CONFIG_LTO` 等）？
     - **CPU 频率 / OPP 表 / 热管理 / 风扇曲线**：检查 `an7581.dtsi` 的 `cpufreq` OPP 最高频率是不是 1.2 GHz（有无更高安全频点或降频过早问题），以及 `xr-box fan` 与 `nct7802` 热区策略是否合理？
3. **DMA / SWIOTLB / 2 GiB 内存分配错配审计**：
   - 检查 `SWIOTLB` 2 MiB、PCIe/Ethernet/NPU 的 DMA mask（是否存在意外走 SWIOTLB bounce buffer 的风险？）、`min_free_kbytes`、`rmem/wmem` TCP 缓冲、BBR + `fq` 在 32 队列 `mq` 上每个队列 `limit 10000p` 的潜在内存占用与缓冲膨胀风险。
4. **未引出外设 / 冗余模块 / 用户态守护进程审计**：
   - 检查 DTS 中除了已断言复位的 `EMMC` 和 `USB_HOST_P0` 之外，还有哪些芯片外设/时钟/电源域（如 `pcie1`、多余串口/SPI/I2C/PON/VoIP/DMA 引擎、多余内核模块）在白白耗电、占 IRQ 或占内存？
   - 核查 `xr-cgroup2` CPU/内存限额、`xr-npud` 采样频率与资源占用、`hostapd`/`dnsmasq` 隔离与调度优先级有无资源错配。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部发现，剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖清单；
2. **4×A53 IRQ/RPS/XPS 现状冲突图 + 推荐最优绑核方案**；
3. **内核 `.config` 性能浪费/漏开对照表**；
4. 按 `P0 / P1 / P2` 分级的**资源浪费与错配详表**（含 6 要素）；
5. DSH Subagent 证伪核验记录。
```

---

## Prompt 5 · Wave 7 Auditor 5（全栈审查 · 主视角：SOE IPsec + EIP-93 加密硬件 + 未合入分支 `phase5b/5c` + 代理/隧道/存储加速错配）

```text
你是 XR1710G Wave 7 Auditor 5（全栈硬件资源浪费与错配专项审查员 — 主视角：EN7581 SOE `0x1fbfa000`、EIP-93 `0x1fb70000`、全部未合入分支 `phase5b-soe-ipsec` / `phase5c-af-xdp-ebpf` / `phase5a-plus-wifi-crypto` / `phase5c-snfi-100mhz` / `phase5c-mtd2-ab-slot`、以及代理/隧道/加密加速路径）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `feeds/{packages, luci, routing}/` 下的 `strongswan` / `sing-box` / `sqm-scripts` / 加密工具、以及 `target/linux/airoha/feed-patches/` 与 `.config`）
- **查看未合入分支的唯一合法方式**：只允许使用只读 `git log` / `git show` / `git diff` / `git ls-tree` / `git merge-tree --write-tree`！**绝对禁止**对双仓执行 `git checkout` / `git switch` / `git merge` / `git reset` / `git apply`！
- 核心阅读范围（全部只读）：
  - 分支 `phase5b-soe-ipsec` 全部补丁（`993-01..28`、`mt76 0039`、`kmod-ipsec-offload`）
  - 分支 `phase5c-af-xdp-ebpf` 全部改动（`995-01` AF_XDP 零拷贝、`xr1710g-flow-classifier` eBPF RingBuf）
  - 分支 `phase5a-plus-wifi-crypto`、`phase5c-snfi-100mhz`、`phase5c-mtd2-ab-slot`
  - `xr1710g-openwrt/feeds/packages/net/{strongswan, sing-box}`、`target/linux/airoha/feed-patches/`、双仓 `.config` 中 crypto/xfrm/wireguard/ebpf/bpf/tls/proxy 编译项
  - 主干 `crypto_hw_eip93` 驱动与 DTS 配置（`an7581-gemtek_xr1710g-ubi.dts:56-62`）、`package/utils/npu-moonshot/files/usr/sbin/{npu-moonshot-soe-ipsec, npu-moonshot-dae-guard}`、`package/utils/xr-box/`、`package/kernel/xr1710g-silicon-probe-rust/`
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent5/`（最终报告 `AUDIT-REPORT.md`，可选真机采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 允许只读实测当前在线 XR1710G（如 `/proc/crypto`、`lsmod`、`dmesg | grep -iE 'eip|crypto|soe|xfrm'`、`nft list ruleset`、`uci show firewall`、`cat /sys/kernel/debug/xr1710g_silicon_probe/status` 若已加载——**注意严禁自行 `insmod`/`rmmod`！**），但 **6 路并行必须强制共抢全局互斥锁 `/tmp/xr1710g-live-probe.lock`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent5/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，严禁持锁思考；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅 SSH 不通时方可在同一把 `flock` 锁内 `<= 10s` 短时操作串口并立即关闭 fd）。
  - **真机只读红线**：严禁 `insmod`/`rmmod`、严禁 `ip xfrm state|policy add`、严禁 `devmem` 读未使能外设或写寄存器、严禁 `nft`/`uci` 修改、严禁写 Flash / `reboot` / 动宿主机网络！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **【M2 核心预审】`phase5b-soe-ipsec` 合入风险与能力解锁深挖**：
   - 虽然 `git merge-tree` 文件级 0 冲突，但请逐一检查 `993-01..28` 补丁在当前 `target/linux/airoha/patches-7.4/`（已打到 `992-52`）及 `package/kernel/mt76/patches/`（已打到 `0041`！）上的 **quilt 补丁上下文兼容性**（特别注意 `phase5b-soe-ipsec` 里的 `mt76 0039` 与主干现有的 `0039-wifi-mt76-mt7996-guard-l1-ser-mac-work-and-log-bus-hung.patch` 是否编号/内容撞车！！）。
   - 核查 `SOE (0x1fbfa000)` 驱动中列出的限制（仅 IPoE、无 PPPoE、无 `xfrmi`/mark、无 IPv6 外层、仅 tunnel 模式）：哪些是 **EN7581 硅片硬限制**，哪些只是 **软件驱动保守门禁（可安全扩展以更好配合分流/PPPoE）**？
   - 核查 SOE 驱动与当前 `ZeroOS-NPU-rs`、双 PPE 16K SRAM FOE、`bridge_flow_offloading`、`992-44` DS-Lite/6RD 是否存在 FOE 槽位/标志位（如 `AIROHA_FOE_HOP0..3`）冲突？
2. **EIP-93 (`crypto@1fb70000`) 资源浪费与反优化审查**：
   - 当前 `crypto_hw_eip93` 已加载，且 `CONFIG_CRYPTO_DEV_EIP93_GENERIC_SW_MAX_LEN=256`, `AES_128_SW_MAX_LEN=512`，`priority=1500` 高于 `neonbs (250)`。
   - 请核查：`EIP-93` 实际硬件吞吐是多少？对于 `512 B ~ 1500 B` 的包，`EIP-93` 到底比 4× A53 NEON 快还是**反而更慢/单引擎瓶颈**？启用 `EIP-93` 是否与 `SOE` 争夺时钟/复位/总线？它在当前系统里除了占位外到底有哪些真实受益者？
3. **【M2 + AI QoS 核心预审】`phase5c-af-xdp-ebpf` 合入与架构兼容性审计**：
   - 逐行审查 `995-01-net-airoha-add-af-xdp-xsk-zero-copy.patch`（核查 `airoha_eth.c` 与当前 `992-41` native XDP、`992-45` `gdm4_cdm1_qos`、LRO、DSA 端口的冲突与限制）——如果开了 AF_XDP 或 XDP，会不会把 PPE 卸载或 LRO 干废？
   - 逐行审查 `xr1710g-flow-classifier` eBPF RingBuf FlowSense：它挂在哪个 hook（TC / XDP / cgroup）？对 PPE 硬件流表卸载（特别是 `dae` DIRECT 路径和 `fw4 flowtable`）有没有隐性干扰？能否直接作为 M4 **Micro-ML AI QoS** 的零拷贝特征源？
4. **代理 / VPN / 隧道全链路加速错配审查**：
   - 检查 `npu-moonshot-dae-guard` 与 `xr-box dae-guard`：在 `bridge_flow_offloading='1'`、`flow_offloading_hw='1'`、Wi-Fi 上行直通 PPE（M1）全部开启后，**`dae` 透明代理会不会被 L2 bridge flowtable 或 M1 Wi-Fi RX→PPE 直接绕过导致代理失效**？！（**极其关键的潜在 P0 架构冲突！必须查透！**）
   - 检查 `phase5c-snfi-100mhz` / `phase5a-plus-wifi-crypto` / `phase5c-mtd2-ab-slot` 还有哪些被遗忘但高价值的硬件能力未合入。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪全部发现（含补丁撞车、SOE/PPE 位域冲突、与 `dae` 透明代理绕过风险），剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖清单（含各未合入分支只读审阅情况）；
2. **M2 合入冲突预警清单（补丁编号/上下文/FOE 位域）** + **`dae` 与 M1/Bridge-PPE 兼容性定论**；
3. 按 `P0 / P1 / P2` 分级的**硬件资源浪费、错配与合入陷阱详表**（含 6 要素）；
4. DSH Subagent 证伪核验记录。
```

---

## Prompt 6 · Wave 7 Auditor 6（全栈审查 · 主视角：硬件 CAKE / Micro-ML AI QoS / 控制面 ABI v2 / 防火墙流表 / AQM·L4S·FastTable 全链路断链与错配）

```text
你是 XR1710G Wave 7 Auditor 6（全栈硬件资源浪费与错配专项审查员 — 主视角：硬件 QoS/CAKE、NPU AQM/L4S/FastTable/AOT 断链、ABI v1→v2、`fw4`/`nftables` 流表退化条件、以及纯 Rust Micro-ML AI QoS 闭环架构可行性）。全程中文输出，严格只读。

### 1. 隔离与绝对只读铁律
- 被审双仓（均严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `package/network/config/firewall4/`、`package/network/config/qosify/`、`feeds/packages/net/sqm-scripts/`、`feeds/luci/`、`target/linux/airoha/{base-files, feed-patches}/` 与独立 `.config`）
- 核心阅读范围（全部只读）：
  - `zeroos-npu-rs/crates/{npu-qos-aqm, npu-tunnel-acl, npu-supervisor, npu-abi-spec, npu-firmware, npu-runtime}`
  - `package/kernel/airoha-npu-ctl-rust/`、`package/utils/xr-box/`、`package/utils/npu-moonshot/`
  - `xr1710g-openwrt/package/network/config/{firewall4, qosify}/`、`xr1710g-openwrt/feeds/packages/net/sqm-scripts/`、`xr1710g-openwrt/target/linux/airoha/{base-files, feed-patches}/`、`target/linux/airoha/patches-7.4/{915-01, 915-02, 961, 962, 963, 964, 986, 989, 992-31, 992-44, 992-45}`
  - `docs/npu-moonshot/rust-v4/{xr1710g-rust-v4.1-master-blueprint.md, FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md}` 与 `/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`
- 唯一允许写入的目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave7-resource-audit-agent6/`（最终报告 `AUDIT-REPORT.md`，可选真机采集日志 `live-probe.log`）
- **真机只读采样与 6 路防并发冲突铁律（必守！）**：
  - 允许只读实测当前在线 XR1710G（如 `xr-box ctl info|status|aqm status|aot status`、`/sys/kernel/debug/airoha_npu_ctl/status`、`nft list ruleset`、`uci show firewall`、`uci show qosify`、`tc qdisc show`、`tc filter show`、`/proc/net/nf_conntrack`），但 **6 路并行必须强制共抢全局互斥锁 `/tmp/xr1710g-live-probe.lock`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null root@192.168.1.1 '<本路全部只读查询一次性打包>' > work-parallel/wave7-resource-audit-agent6/live-probe.log
    ```
  - **单次持锁 `<= 15 秒`**，严禁持锁思考；**优先 SSH，严禁常驻打开 `/dev/ttyUSB0`**（仅 SSH 不通时方可在同一把 `flock` 锁内 `<= 10s` 短时操作串口并立即关闭 fd）。
  - **真机只读红线**：严禁运行 `xr-box ctl mib set` / `aqm set` / `aot load|unload` / `tr471` 写操作、严禁改 `uci` / `nft` / `tc`、严禁写 Flash / `reboot` / 动宿主机网络！
- **双仓绝对禁令**：严禁修改 `xr1710g-npu-moonshot` 或 `xr1710g-openwrt` 任何文件、严禁写 patch、严禁 `git` 写操作！

### 2. 必查深度清单（逐字核查，同时扫全栈找其他错配）
1. **“已开启但实际空转/断链”的假功能大排查**：
   - 逐项核对：
     a) `xr-box ctl aqm status` 显示 `mib13=0xA501000B (en,bridge-l4s,sta-ecn)`，但 `npu-firmware/src/main.rs:1216` 的 `l4s_poll_bridge_ch12` 实际是空桩！而 `npu-firmware/Cargo.toml` 甚至没依赖 `npu-qos-aqm`！请查清把 `L4sEngine` 真正接入 Bridge CH1/2 需要哪些 FE/PPE 导流寄存器（**关键问题：AN7581 硬件上怎么把有线流量引入 NPU Bridge CH1/2？还是必须由 PPE/FE 特殊端口导流？如果没配导流，就算接了 `L4sEngine` 依然收不到一个包！**）。
     b) Hart 2 `StaQEngine`（Wi-Fi STA-QLimit + ECN）：核查实机上 `sta_q41_base`、`buf_state_base`、`aqm_mode` 是否真的在运行时被非零初始化并生效，还是因为某个地址为 0 或阈值错配而从未触发？
     c) Hart 5 `FastTable`（16 KiB ACL + SYN-Cookie）与 `Tunnel`、Hart 6 `OPA2 AOT`（4 slot）、Hart 7 `TR-471`：哪些具备真实硅片包通路，哪些缺少 FE/PPE 入口而无法看到过境报文？
     d) `airoha_npu_ctl_rust`（当前 ABI v1）与 `zeroos-npu-rs`（`NPU_BOOT_DATA.abi_version = 2`！）存在**主从 ABI 版本不对齐**！盘点升级到 ABI v2（开放 `MIB30` + 1 MiB `DP_Arena`）需要改动的精确文件与安全边界（防止破坏 K2 白名单安全门禁）。
2. **`fw4` / `nftables` / `PPE` 流表隐性回退与 QoS 打架排查**：
   - 逐行审查 `firewall4` 补丁、`54-pppoe-flowtable`、`915-01/02`、`986`、`992-31`、`961/962/963/964`：
   - 核查：哪些常见家用流量/配置会**静默退回软件转发**（如 `fullcone` 开启时是否破坏 PPE 卸载？`qosify` 开启哪怕只打 DSCP 标记、不限速时，会不会被 `986` 误伤踢出 PPE？PPPoE + IPv6 + VLAN、组播 IPTV、ICMP/QUIC 首包、UDP 双向流建表阈值、bridge flowtable 与 Wi-Fi roaming）？
   - 核查：`992-31` 把 `(dsfield >> 5) & 0x7` 映射到 `QID 0..7`，在未配置 `tc qdisc ets/htb` 时，硬件 `QID 0..7` 到底有没有优先级差别（还是默认 WRR 同权重，导致 DSCP 映射白干）？
3. **「纯 Rust 硬件 CAKE + Micro-ML AI QoS」架构可行性与错配评估**：
   - 核查在 XR1710G 上落地 **QDMA 32 通道动态主机隔离 + 硬件 HTB/ETS + NPU COBALT/L4S + 纯 Rust 整数化 GBDT/INT8 MLP（消费 eBPF FlowSense RingBuf → 输出 `nft`/DSCP/QID 与 QDMA 通道）** 的完整数据流：
   - 找出所有可能的瓶颈或冲突（例如：改流表优先级是否要刷新已有 PPE FOE 条目？Hart 6 OPA2 AOT 算子沙箱目前能否读到真实流量统计，还是应该让 Micro-ML 推理跑在 `xr-npud` 用户态仅做流首包/周期决策、把硬件执行留给 PPE/QDMA/Hart 2/5？）。

### 3. DSH Subagent 强制独立证伪
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪全部发现（特别核实 Bridge CH1/2 的真实硬件导流路径、`StaQEngine` 实机基址与 `986` 补丁边界），剔除误报后再定稿写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 审查覆盖清单；
2. **假卸载 / 空转模块 / ABI v1-v2 断链清查总表**；
3. **硬件 CAKE + Micro-ML AI QoS 闭环可行性与避坑架构图（ASCII）**；
4. 按 `P0 / P1 / P2` 分级的**资源浪费、错配与断链详表**（含 6 要素）；
5. DSH Subagent 证伪核验记录。
```
