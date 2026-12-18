# XR1710G Wave 8 六路并行实现与修复派发包（全链路硬件加速打通 · 零重叠隔离版）

> **合拢基线（2026-12-18）**：
> - 主仓路径：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0` @ `127888aa29`，与 `/home/lishujun/projects/xr1710g-openwrt` `xr1710g` 同步）
> - 架构总纲与 Wave 7 证伪结论：[FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md)
> - Wave 7 六路原始审计报告：`work-parallel/wave7-resource-audit-agent{1..6}/AUDIT-REPORT.md`

---

## 0. Wave 8 六路并行施工铁律（必守，违者拒收）

1. **严格隔离边界（绝对不改主仓、不碰真机）**：
   - 主仓 `/home/lishujun/projects/xr1710g-npu-moonshot` 与 `/home/lishujun/projects/xr1710g-openwrt` **全程严格只读**！严禁直接修改主仓文件、严禁对双仓执行 `git add / commit / checkout / reset / merge / switch`！
   - 严禁触碰 XR1710G 真机（`192.168.1.1` / `/dev/ttyUSB0`）、Flash、宿主机 `wlan0` / `enp44s0` 网络！（合拢后的 RAM-only 真机验证由协调者统一分阶段执行。）
   - 每路只允许在各自隔离目录 `work-parallel/wave8-fix-agent{1..6}-<slug>/` 内作业（可复制所需子目录或使用独立隔离副本编译/跑单测，最终产出干净的 `PATCHES/*.patch` + `REPORT.md` + `HANDOFF.md` 跨路接缝说明）。
2. **文件与补丁编号零重叠矩阵（防合拢冲突）**：
   - **Agent 1**：`zeroos-npu-rs/crates/{npu-eagle-wifi, npu-qos-aqm, npu-supervisor, npu-firmware}`（**禁止改动** `hart2_etxf.rs:28-32` `EAGLE_TX_RING0_SIZE`、`npu-sram`、`npu-wifi-init`、`npu-abi-spec`）
   - **Agent 2**：`package/kernel/mt76/patches/`（编号 **`0043..0046`**，分 `plan2/` 与 `plan1-fallback/` 两套独立补丁）+ `zeroos-npu-rs/crates/{npu-sram, npu-wifi-init}` + 单独微型补丁修改 `hart2_etxf.rs:28-32`（`EAGLE_TX_RING0_SIZE: 512 → 1024`）
   - **Agent 3**：`target/linux/airoha/patches-7.4/`（编号 **`992-53..992-57`**，触及 `airoha_eth.{c,h}`、`airoha_ppe.c`、`airoha_regs.h`、`nft_flow_offload.c`、`realtek_main.c`；**禁止改动** `airoha_npu.c` 与 `993-*`）
   - **Agent 4**：`target/linux/airoha/an7581/base-files/` + `package/utils/xr-box/src/crates/xr-box/src/{irq.rs, fan.rs, dae_guard.rs}` + `package/utils/xr-cgroup2/` + `package/network/config/firewall4/`（**禁止改动** `xr-box` 的 `abi.rs`、`transport.rs`、`ctl.rs`）
   - **Agent 5**：`zeroos-npu-rs/crates/npu-abi-spec/` + `package/kernel/airoha-npu-ctl-rust/` + `target/linux/airoha/patches-7.4/992-58-*`（仅 `airoha_npu.c`）+ `package/utils/xr-box/src/crates/xr-box/src/{abi.rs, transport.rs, ctl.rs}` + DTS/内核 `.config` 与双仓 `.config` 同步补丁
   - **Agent 6**：M2 分支整备：`993-*`（SOE IPsec，保留原序号）、`package/kernel/mt76/patches/0042-*`（原 `0039` 重编号）、`994-01`（SNFI 100 MHz）、`995-01`（基于 `993-14/16` 重写修复版 AF_XDP）、`package/network/utils/xr1710g-flow-classifier/`（IPv4/IPv6 首 16 包 FlowSense）与 `mtd2-ab-slot` 整备补丁
3. **DSH Subagent 强制独立代码审查闭环**：
   - 每路完成后，**必须**调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查所有 `PATCHES/*.patch`、单测结果与安全/性能门禁；若有 Blocker/Major 必须修完并复审至 **PASS**，将审查结论写入 `REPORT.md`。
4. **严格门禁要求**：
   - 凡涉及 `zeroos-npu-rs/` 的路（Agent 1/2/5）：必须通过全部 `cargo test --workspace` 与 `python3 ci/check_npu_gates.py --strict-wave3-hot`（`RV32A=0`, `panic=0`, `hot_div/rem=0`, `.text.hot <= 6,144 B`, `cg_max <= 128 B`, `14/14 #![forbid(unsafe_code)]`, TCB 不超标）。
   - 凡涉及 `xr-box` / `airoha-npu-ctl-rust` 的路（Agent 4/5）：必须 `cargo test` 全绿、0 警告、不降级 K2 白名单安全门禁。
   - 凡涉及内核/mt76 补丁的路（Agent 2/3/5/6）：必须在隔离副本验证补丁对 `linux-7.4-rc4` / `mt76` 源码 **0 reject / 0 fuzz** 干净应用（并尽量验证语法/编译通过）。

---

## Prompt 1 · Wave 8 Agent 1（M1 核心：NPU Wi-Fi 上行 `TDMA_TX_RING0 → PPE` 直通 + `StaQEngine` 校准/修竞态 + 遥测 800 MHz + 假 L4S 清理）

```text
你是 XR1710G Wave 8 Agent 1（M1 核心实现者：打通 NPU Wi-Fi 上行 `TDMA_TX_RING0 → PPE` 零 CPU 直通，并闭合 Wave 7 在 `npu-eagle-wifi` / `npu-qos-aqm` / `npu-supervisor` / `npu-firmware` 中发现的 P0/P1 缺陷）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁直接修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent1-m1-wifi-rx-ppe-aqm/`
  - 请先复制 `zeroos-npu-rs/` 到你的隔离目录内修改、编译与跑全套门禁，完成后导出干净补丁至 `PATCHES/*.patch`，并写 `REPORT.md` 与 `HANDOFF.md`。
- **允许修改的 Crate（严格限定，防与 Agent 2/5 冲突）**：
  - `zeroos-npu-rs/crates/npu-eagle-wifi/`（**禁止修改** `hart2_etxf.rs:28-32` 的 `EAGLE_TX_RING0_SIZE`/`EAGLE_TX_RING1_SIZE` 常量，留给 Agent 2）
  - `zeroos-npu-rs/crates/npu-qos-aqm/`
  - `zeroos-npu-rs/crates/npu-supervisor/`
  - `zeroos-npu-rs/crates/npu-firmware/`
  - `zeroos-npu-rs/crates/n1-sim-tests/`、`zeroos-npu-rs/crates/n23-sim-tests/`（新增回归测试）
- **禁止修改**：`npu-sram`、`npu-wifi-init`、`npu-abi-spec`、`an7581-npu-hal`、任何内核/OpenWrt 文件；严禁触碰真机 `192.168.1.1` / `/dev/ttyUSB0` / Flash / `xr1710g-openwrt` / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent3/AUDIT-REPORT.md`（§3.1 闭源 `TDMA_TX_RING0` 精确位域与 P0-1/P1-1/P1-4/P2-1/P2-2）
  - `work-parallel/wave7-resource-audit-agent6/AUDIT-REPORT.md`（P0-1/P0-2/P1-1）

### 2. 必须实现的 6 项核心任务
1. **【M1 核心 · P0】打通 Hart 1 (`ERXD`) Wi-Fi 上行 → `TDMA_TX_RING0 (0x1FB5_0800)` → PPE 零 CPU 直通**：
   - 在 `ErxdConfig` 中增加 `tdma_tx_ring_base: u32`（`type 132` Buffer SRAM，由 `main.rs` 从 `wifi_init` 透传）及运行期可控开关（默认开启，且可通过 MIB bit 一键旁路回退全走 `txq[1]`）；
   - 在 `hart1_erxd.rs::v3_rxd_frame` 中，对**同时满足完整过滤条件**的单段 802.3 帧（`!self.chaining && (info & 1) == 0 && (info & 2) != 0` 且无 RXD 错误/无 `wifi_force_to_cpu`/无 `(dw2 & 0x80)` 强制上送标志），按闭源实证位域提交至 `TDMA_TX_RING0`：
     - `raw_len = (info >> 3) & 0x3FFF`，`hdr_off = (info >> 16) & 0xFE`，`eth_len = raw_len.saturating_sub(hdr_off)`（非法长度直接回退 `txq[1]`）；
     - `pkt_addr = eagle_buf_uncached(cfg.rx_pkt_buf_base, buf_id) + 0x80 + hdr_off`；若 `eth_len < 60`，对 `pkt_addr + eth_len..60` 零填充；
     - 检查环余量 `(didx - cidx - 1) & 0x7FF > 9` 且 `desc[1]` bit 31 (`DDONE`) == 1（环满或未就绪时**安全回退到 `txq[1]`，绝不丢包或卡死**）；
     - 严格写序：`desc[4] (+0x10) = 0x8000_0000 | ((buf_id as u32) << 14)`、`desc[2] (+0x08) = (pkt_addr & 0x3FFF_FFFF) | 0x8000_0000` → **`fence_rw()`** → `desc[1] (+0x04) = eth_len.max(60) & 0xFFFF`（清 bit 31 交硬件；保留预置 `desc[5] = 0x7F40_87FF`）→ **`fence_rw()`** → 批量踢 `0x1FB5_0808` (`TDMA_TX_CIDX0`)；
   - 核对 `hart3_ec3l.rs::drain_ppe_wifi_buf` 与 `host_ring_submit` 的 `foe_id`/`crsn` 位域（`w1 = (foe_id & 0xFFFF) | ((crsn & 0x1F) << 16) | ((fwd_type & 0x3F) << 26)`），并新增 SimBus 端到端单测覆盖：① PPE 命中（`PPE_WIFI_BUF_FREE` 零主机中断直回收）；② PPE 未命中（带 `foe_id`/`crsn` 经 `txq[0]` → Host-Out 上送）；③ 非 802.3/多段/错误帧/短包 `<60 B`/环满安全回退。
   - **严守热路径约束**：`hart1_erxd` 新增逻辑不得引入乘除/panic/超 128B 栈帧或爆 `.text.hot` 预算（冷路径加 `#[inline(never)]`）。
2. **【P1】修复 `StaQEngine` 跨核竞态 + 800 MHz 时钟校准 + 合理默认限额**：
   - 修复 `npu-qos-aqm/src/sta_q.rs` 中 Hart 2 (`record_sent_inner`) 与 Hart 3 (`record_done_tok_inner`) 并发读写 `probe[wcid].tokts` 的竞态（改为单写者/分离 slot 或原子发布顺序，且 0 RV32A、0 `unsafe`）；
   - 将 `STA_Q_DEFAULT_LIMIT` 从 `8192` 下调至 `512`（防单慢 STA 耗尽全池）；
   - 按 AN7581 NPU 实机 **800 MHz**（`65536 / 800 MHz = 81.92 us/tick`）校准 `STA_Q_DEFAULT_DELAY_TICKS=122`、`INTERVAL_TICKS=1220`、`L4S_STEP_TICKS=12`（替换旧 720 MHz 估算）；
   - 同步更新 `MIB13` 默认初始化标志：清除假开启的 `BRIDGE_L4S` (bit 1)，默认开启 `EN | STA_ECN | CLASSIC_ECN`（`STA_DROP` 可配置开关）。
3. **【P1】修正 `TLM_DEFAULT_CLOCK_HZ` (`1 GHz → 800 MHz`)**：
   - 修改 `npu-supervisor/src/tlm.rs:24,232` 默认时钟为 `800_000_000` Hz（或从 `CycleCounter::cpu_clock_mhz()` 动态派生），消除 20% 时间误差。
4. **【P0/P2】清理假 L4S 轮询 + 节流空转核 + 修复 `ETXF` 每轮双扫 `drain_host_staged`**：
   - 在 `npu-firmware/src/main.rs` 中移除 Hart 5 无效的 `l4s_poll_bridge_ch12` 占位轮询（保留 `L4S_STATE_BASE` 清晰初始化注释，不误报激活）；
   - 修复 `main.rs:635-639` 与 `hart2_etxf.rs:875` 每轮 Hart 2 重复 2 次调用 `drain_host_staged` 的冗余（改为按 `band` 处理或每轮只扫 1 次）；
   - 为空闲控制核（Hart 0/5/6/7）的 `NdbgWindow::beat` 增加计数分频（如每 64 轮刷一次，确保远小于 W3 看门狗阈值）并采用退避 `delay_cycles`（有事件立即归零），降低无谓总线争用。
5. **【P2】死代码卫生**：将未链接进 ELF 的旧版 `hart1_erxd.rs::poll_batch` 标注 `#[cfg(test)]`。
6. **在 `HANDOFF.md` 写清接缝**：写明 Agent 2 在 `npu-wifi-init` 中将 `sram.tdma_tx_ring_base` 传入 `ErxdConfig` 的字段名（或在 `main.rs` 直接通过 `wifi_init` 读取），确保合拢零冲突。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离副本中执行并确认全绿：
  - `cargo test --workspace`（全量通过 + 新增 M1/StaQ/TLM 回归单测）
  - 交叉编译 `nputx1` & `nputx0` 并执行 `python3 ci/check_npu_gates.py --strict-wave3-hot`（7/7 门禁全 PASS，关注 `.text.hot <= 6,144 B`、`cg <= 18,432 B`、`cg_max <= 128 B`、`RV32A=0`、`panic=0`、`FW_UNSAFE <= 70`）
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查 `PATCHES/*.patch` 与测试日志，若有 Blocker/Major 全部修复复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent1-m1-wifi-rx-ppe-aqm/PATCHES/*.patch`（干净可 `git apply` 到 commit `127888aa29`）
- `work-parallel/wave8-fix-agent1-m1-wifi-rx-ppe-aqm/REPORT.md`（改动清单、门禁指标前后对比、单测日志、DSH 审查结论）
- `work-parallel/wave8-fix-agent1-m1-wifi-rx-ppe-aqm/HANDOFF.md`（与 Agent 2/5 合拢接缝清单）
```

---

## Prompt 2 · Wave 8 Agent 2（M3 核心：方案 2 双 PCIe0 Gen3×2 5G/6G 独占 + 方案 1 保底补丁 + NPU Inbound Window 重排与 `22,016 B` SRAM 扩容）

```text
你是 XR1710G Wave 8 Agent 2（M3 无线硬件通道重映射实现者：按用户决策以「方案 2（极限满血）」为第一目标实现 2.4G 退回 Host DMA + 6G/5G 双独占 PCIe0 Gen3×2 NPU 通道，同时产出一键可切换的「方案 1 保底降级补丁」，并修复 NPU PCIe Inbound Window 越界 16 KiB 与 TX0 环深 512→1024 扩容）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁直接修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent2-m3-wifi-plan2/`
- **允许覆盖范围（严格零重叠）**：
  - `package/kernel/mt76/patches/`（新补丁编号严格从 **`0043`** 起步，留出 `0042` 给 Agent 6 的 SOE mt76 回调补丁！请使用 `dl/mt76-2026.11.25~acb7b1c8.tar.zst` 解包到你的隔离 `tmp/` 中按序打完 `0001..0041` 后生成并验证 0 fuzz 补丁！）
  - `zeroos-npu-rs/crates/npu-sram/`
  - `zeroos-npu-rs/crates/npu-wifi-init/`（含 `tests/mt7996_handshake.rs`）
  - 极小独立补丁：`zeroos-npu-rs/crates/npu-eagle-wifi/src/hart2_etxf.rs` **仅限 L28-32**（`EAGLE_TX_RING0_SIZE: 512 → 1024`）及对应 `bufid.rs` 常量（如收缩 13,312→8,192 时），严禁触碰 Agent 1 负责的 `hart1_erxd.rs` / `hart3_ec3l.rs` / `main.rs`！
- **禁止修改**：主仓任何文件、真机 `192.168.1.1` / `/dev/ttyUSB0` / Flash / `xr1710g-openwrt` / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent1/AUDIT-REPORT.md`（全文，尤其是 §2.2 / §2.3 / §2.4 全部 6 处隐藏坑、P0-1/P0-2/P1-2/P1-3/P1-4）
  - `docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md`

### 2. 必须实现的 4 项核心任务
1. **【P0-2 前置必改 · 方案 1/2 通用】`mt76/dma.c` 队列级 NPU 判定**：
   - 补丁 `0043-wifi-mt76-use-per-queue-npu-tx-check.patch`：将 `mt76/dma.c:691, 743` 的设备级 `mt76_npu_device_active(dev)` 改为队列级 `mt76_queue_is_npu_tx(q)`，使退回普通 Host DMA 的 2.4G 队列原生走 `mt76_dma_add_buf` + SW Token + 原生 SG-TX（无需 `skb_linearize`），NPU 队列保持 `0024` 线性化安全护栏。
2. **【P0-1 第一目标】方案 2 完整 `mt7996` 驱动补丁（`PATCHES/plan2/0044-wifi-mt76-mt7996-plan2-5g6g-pcie0-npu-remap.patch`）**：
   - 逐项闭合 Auditor 1 §2.3 全部改动：
     - `mt7996/dma.c`：`TXQ_CONFIG`（NPU+HIF2）映射为 `0→MT7996_TXQ_BAND2 (Ring 21, 2.4G Host DMA)`、`1→MT7996_TXQ_BAND1 (Ring 19, 5G NPU TX1 @ PCIe0)`、`2→MT7996_TXQ_BAND0 (Ring 18, 6G NPU TX0 @ PCIe0)`；`MT_WFDMA_HOST_CONFIG` 保持 `PDMA_BAND | BAND0_PCIE1`；
     - `mt7996/dma.c` + `mt7996/init.c`：`mt7996_init_tx_queues` 显式禁用 2.4G (`phys[0]`) 的 `MT_NPU_Q_TX`，为 6G (`phys[2]`) 解除与 5G (`phys[1]`) 共享 `q_tx[0]` 并显式覆写 `npu_qid = 0` 独立分配 Ring 18（深度 **1024**），为 5G (`phys[1]`) 分配 Ring 19（深度 **1024**）；
     - `mt7996/npu.c`：`mt7996_npu_txrx_offload_init` `msg 0 → Ring 18 (0xd4420)`、`msg 2 → Ring 19 (0xd4430，不加 hif1_ofs)`；`mt7996_npu_txd_init` 正确回写 `phys[2]` (Ring 18) 与 `phys[1]` (Ring 19)；`mt7996_npu_hw_init` 将 `band0`（6G `tx0`）TXD buffer 从 512 扩至 **1024**；
     - `mt7996/main.c`：`mt7996_net_fill_forward_path` 中 `MT_BAND0` 返回 `-EOPNOTSUPP`，`MT_BAND2 → wdma_idx = 0`，`MT_BAND1 → wdma_idx = 1`；
     - 保留 `MT_RXQ_TXFREE_BAND2`（Ring 7）不裁剪，便于真机验证 2.4G SW Token 回收路径。
3. **【保底降级】方案 1 完整 `mt7996` 降级补丁（`PATCHES/plan1-fallback/0044-wifi-mt76-mt7996-plan1-5g6g-npu-remap.patch`）**：
   - `2.4G → Host DMA Ring 19`，`6G → WDMA0/Ring 18 (PCIe0, 1024)`，`5G → WDMA1/Ring 21 (PCIe2, 1024)`；
   - `MT_WFDMA_HOST_CONFIG` 清 `BAND0_PCIE1`/`BAND2_PCIE1` 并置 `BAND1_PCIE1 (BIT21)`；
   - 保持与方案 2 同一补丁号 `0044`，合拢时可通过选 `plan2/` 或 `plan1-fallback/` 一键切换！
4. **【P0-2 + P1-2 + P1-3】`ZeroOS-NPU-rs` Buffer SRAM `22,016 B` 回收 + `tx0` 扩容至 1024 + PCIe Inbound Window 重排**：
   - 产出两套清晰对齐的 NPU 侧补丁（`PATCHES/plan2/npu-*.patch` 与 `PATCHES/plan1-fallback/npu-*.patch`）：
     - **路线 A 收缩未激活 TX Token SRAM**：配合 `HW_TOKEN_SIZE = 8192`，精确收缩 `type 18`（`0x6800→0x4020`，省 `10,208 B`）、`type 28`（`0x6800→0x4000`，省 `10,240 B`）、`type 31`（省 `1,568 B`，或保留最小非空安全占位并注明余量），合计释放约 **21.5 KiB Buffer SRAM**（打破 416 B 死锁！）；
     - 扩容 `type 1`（`PCIE_DESC_BLOCK`）+8 KiB，平移后续 SRAM 块与 `const` 断言，将 `EAGLE_TX_RING_ENTRIES` 升级为 **`[1024, 1024]`**（同步微补丁改 `hart2_etxf.rs` `EAGLE_TX_RING0_SIZE = 1024`）；
     - **方案 2 窗口重排**：重排 `MT7996_RING_DESC_OFFSETS` 使 `rx0, tx0, tx1, pg0..2, ind` 连续归属 `PCIE0_WIN`，仅 `rx1` (`RRO_BAND2`) 单独归属 `PCIE2_WIN`，并根除现网 `EAGLE_RX1_WIN` 越界 16 KiB 历史 Bug；
     - **方案 1 窗口修正**：仅修正 `EAGLE_RX1_WIN` 消除 16 KiB 越界并保留 `tx1` 在 `PCIE2_WIN`；
     - 同步更新全部 `const` 断言与 `npu-wifi-init/tests/mt7996_handshake.rs` 测试。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离目录中验证：
  - `mt76` 补丁 `0043` + `plan2/0044` 和 `0043` + `plan1-fallback/0044` 均对打完 `0001..0041` 的 `mt76` 源码 **0 reject / 0 fuzz** 应用通过；
  - `zeroos-npu-rs` 在 `plan2` 与 `plan1-fallback` 两套补丁下均通过 `cargo test --workspace` 与 `python3 ci/check_npu_gates.py --strict-wave3-hot`（7/7 全绿！）；
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行核查两套补丁寄存器偏移、窗口边界、TXD 缓冲大小与 `mt76` 队列标志，复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent2-m3-wifi-plan2/PATCHES/{common,plan2,plan1-fallback}/*.patch`
- `work-parallel/wave8-fix-agent2-m3-wifi-plan2/REPORT.md`（含方案 2/1 真机验收与降级检查表 + DSH 审查结论）
- `work-parallel/wave8-fix-agent2-m3-wifi-plan2/HANDOFF.md`（与 Agent 1/6 合拢接缝说明）
```

---

## Prompt 3 · Wave 8 Agent 3（Frame Engine / 双 PPE / QDMA 32 通道硬件 QoS / IRQ Bank / LRO / RTL8261BE 全套内核修复）

```text
你是 XR1710G Wave 8 Agent 3（Frame Engine / 双 PPE / QDMA 硬件 QoS 底座修复者：一次性闭合 Auditor 2 与 Auditor 6 共同确认的 `airoha_eth` / `airoha_ppe` / `nft_flow_offload` / `realtek_main` 全部高危架构缺陷，夯实 10G 硬件 QoS 与双 PPE 负载均衡底座）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁直接修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent3-fe-ppe-qdma-qos/`
- **允许覆盖范围（严格零重叠）**：
  - 仅产出面向 `target/linux/airoha/patches-7.4/` 的新内核补丁，编号严格限定为 **`992-53` .. `992-57`**（基于当前已打完 `992-52` 的 `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4` 源码只读复制到隔离目录生成并验证 0 fuzz 补丁！）；
  - 允许触及的内核源文件：`drivers/net/ethernet/airoha/{airoha_eth.c, airoha_eth.h, airoha_ppe.c, airoha_ppe_debugfs.c, airoha_regs.h}`、`net/netfilter/nft_flow_offload.c`、`drivers/net/phy/realtek/realtek_main.c`；
  - **绝对禁止触及**：`airoha_npu.c`（留给 Agent 5 的 `992-58`）、`993-*` SOE（留给 Agent 6）、`zeroos-npu-rs/`、DTS、用户态文件；严禁触碰真机 / Flash / `xr1710g-openwrt` / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent2/AUDIT-REPORT.md`（P0-1/P0-2/P0-3/P1-1/P1-2/P1-3/P2-1/P2-4/P2-5）
  - `work-parallel/wave7-resource-audit-agent6/AUDIT-REPORT.md`（P0-4/P0-5/P1-2/P1-3）

### 2. 必须实现的 5 份内核补丁（`992-53` .. `992-57`，按功能清晰拆分）
1. **`992-53-net-airoha-fix-dual-ppe-updmem-cport-6rd-and-htb-cleanup.patch`（P0-2 + P1-3）**：
   - 修复 `airoha_ppe_init_upd_mem()`：循环 `0..eth->soc->num_ppe` 同步编程 PPE1 与 PPE2 的 `REG_UPDMEM_*`；
   - 修复 `airoha_ppe_set_cpu_port()` 初始化及 `airoha_enable_qos_for_gdm34()` 的 `gdm4_cdm1_qos` 分支：为 PPE2 补齐 GDM4 `DFT_CPORT`；
   - 修复 `airoha_tc_htb_destroy()`：清理前调用 `airoha_disable_qos_for_gdm34()` 消除死代码与状态滞留；
   - 新增模块参数 `gdm4_ppe2`（默认 `0` 安全，开启后允许将 10G `lan2` GDM4 导流至 PPE2 均衡双 PPE 16K SRAM）；
   - 修复 `airoha_ppe_hw_init()` (`airoha_ppe.c:238-239`) 无条件清零 `PPE_FLOW_CFG_IP6_6RD_MASK` 的矛盾（改为保留/置位），并暴露 `ppe_bind_rate`、`ppe_bnd_age_tcp/udp` 模块参数（默认保持 `0x1e` / `60s`），将 `dual_window_ms` 默认值优化至 `3000` ms，并在 `ppe/summary` 增加拒卸载原因计数（`refuse_shaper`/`refuse_vlan_v6`/`refuse_l2_dual`/`refuse_8021ad`）。
2. **`992-54-net-airoha-fix-htb-leaf-mapping-enable-32ch-and-default-qos-sched.patch`（P0-1 + P0-4 + P0-5 + P2-4）**：
   - **立即修复真 Bug**：修正 `airoha_tc_htb_alloc_leaf_queue()` / `airoha_dev_xmit()` 中 `opt->qid = 32 + channel` 经 `% 32` 折回 `chan 0` 的映射缺陷，并对 `classid` 通道碰撞返回 `-EEXIST`/`-EINVAL`；
   - **释放 32 硬件通道**：将 `AIROHA_NUM_QOS_CHANNELS` 扩展至 `32`（解耦 `q_tx` 环数与 32 硬件 QoS 通道，避免 `q_tx[256]` 内存膨胀；核查并安全复用 `REG_CNTR_CFG` 硬件计数器槽位，超出硬件计数槽时仅启用硬件调度/整形），解除非 DSA 端口写死单一 `port->id % 4` 通道限制；
   - **让 `992-31` QID 0..7 默认生效**：在 `airoha_qdma_init_qos()` 中配置默认通道调度模式为 `TC_SCH_WRR4`（Q0..3 WRR + Q4..7 SP 严格优先，写入合理 WRR 权重，并支持通过模块参数回退 `TC_SCH_WRR8`），并在开启硬件 QoS 优先级时避免 `airoha_tx_hash_key` 将无标记 CPU 包随机散列污染高优 SP 队列（改映射至 `QID 0`）；
   - **QoS 策略即时生效**：在 `TC_HTB_CREATE`/`TC_HTB_DESTROY` 与 `gdm4_cdm1_qos` 切换时按端口触发 PPE FOE 失效（避免存量长连接永久绕过新整形器）。
3. **`992-55-net-netfilter-flowtable-propagate-bidirectional-dscp.patch`（P1-2）**：
   - 扩展 `915-01`（`net/netfilter/nft_flow_offload.c`）：支持双向（`dir` 与 `!dir`）DSCP 捕获/从 `ct->mark` 或对称规则继承写入 `tuple->dscp` 与 `dscp_valid = 1`，消除反方向 PPE FOE `QID` 恒为 0 的缺陷。
4. **`992-56-net-airoha-split-qdma-tx-irq-bank-lazy-lro-and-pse-tuning.patch`（P0-3 + P1-1 + P1-2）**：
   - 将 QDMA `INT_TX_MASK` 从 `irq_banks[0]` 迁出至独立 `irq_banks[1]`（可通过模块参数回退 Bank 0），硬件解耦 RX 默认环与 TX 完成中断；
   - 将 QDMA1 LRO 8 环（`3.875 MiB` 16 KiB `page_pool`）改为延迟按需分配（仅在 `ethtool -K <dev> lro on` 时初始化分配，关闭时回收释放）；
   - 扩展 `airoha_ppe_debugfs.c` `pse_info` 覆盖 Port 10 (`CDM5`)、显式初始化 `CDM3 q7`，并支持提升 `CDM4 q0..1` 静态预留至 128 页（通过安全配置可回退）。
5. **`992-57-net-phy-realtek-add-rtl8261be-rate-matching.patch`（P1-3）**：
   - 在 `drivers/net/phy/realtek/realtek_main.c` 中为 RTL8261BE 补齐 `.get_rate_matching`（参照同文件 RTL822xB 实现，USXGMII/XFI 模式返回 `RATE_MATCH_PAUSE`）并在 `rtl826x_read_status` 中同步更新 `phydev->rate_matching`。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离内核源码副本上按序 `patch --dry-run` / `patch` 验证 `992-53..992-57` 全部 **0 reject / 0 fuzz**，并尽可能使用主仓交叉工具链对触及的 `.o` 文件（`airoha_eth.o`, `airoha_ppe.o`, `airoha_ppe_debugfs.o`, `nft_flow_offload.o`, `realtek_main.o`）做编译验证（0 错误、0 新增告警）！
- 特别记录在 `HANDOFF.md` 中：`992-53/54/56` 改动了 `airoha_eth.{c,h}` 与 `airoha_ppe.c` 哪些函数签名/行区，供合拢阶段与 Agent 6 的 `993-*`（SOE）衔接核对！
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查全部 5 份补丁（重点核查锁序、RCU、`ppe_lock`、DMA 释放与内存泄漏、寄存器位域），复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent3-fe-ppe-qdma-qos/PATCHES/992-53..57-*.patch`
- `work-parallel/wave8-fix-agent3-fe-ppe-qdma-qos/REPORT.md`（含编译校验日志与 DSH 审查结论）
- `work-parallel/wave8-fix-agent3-fe-ppe-qdma-qos/HANDOFF.md`（与 Agent 6 `993-*` 的精确行区接缝说明）
```

---

## Prompt 4 · Wave 8 Agent 4（4×A53 1.35 GHz 解锁 + IRQ/RPS 冲突清零 + `xr-box` `irq/fan/dae-guard` 修复 + `xr-cgroup2` + `fw4` 护航）

```text
你是 XR1710G Wave 8 Agent 4（ARM 4×A53 系统治理与控制面修复者：释放被锁死的 1.35 GHz +12.5% 算力、彻底消除 CPU2 95.4% 硬中断撞核、修复 `xr-box` 的 `irq`/`fan`/`dae-guard` 三大退化、扩展 `xr-cgroup2` 隔离，并闭合 `dae` 与 `fw4`/M1 的条件性绕过风险）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁直接修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent4-cpu-irq-xrbox-fw4/`
- **允许覆盖范围（严格零重叠）**：
  - `target/linux/airoha/an7581/base-files/`（`cpufreq-tuning`、`qdma-irq-affinity`、`53_packet-steering`、`64_xr1710g-service-hardening`、新增热插拔/网络调优脚本）
  - `package/utils/xr-box/src/crates/xr-box/src/{irq.rs, fan.rs, dae_guard.rs}`（**严禁修改** `abi.rs`、`transport.rs`、`ctl.rs`，留给 Agent 5！）
  - `package/utils/xr-cgroup2/`
  - `package/network/config/firewall4/`（仅 `dae` mark 豁免/重载协调补丁）
  - `package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-dae-guard`（同步规则协调）
- **禁止修改**：`zeroos-npu-rs/`、内核 C 补丁、DTS、`.config`、`xr-box/{abi,transport}.rs`；严禁触碰真机 / Flash / `xr1710g-openwrt` / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent4/AUDIT-REPORT.md`（P0-1/P0-2/P1-1/P1-2/P1-3/P2-2/P2-5）
  - `work-parallel/wave7-resource-audit-agent5/AUDIT-REPORT.md`（P0-2/P1-1）
  - `work-parallel/wave7-resource-audit-agent2/AUDIT-REPORT.md`（P2-2）
  - `work-parallel/wave7-resource-audit-agent6/AUDIT-REPORT.md`（P2-2）

### 2. 必须实现的 5 项核心任务
1. **【P0-1 立释 +12.5% 算力】修复 `cpufreq-tuning` 漏读 `scaling_boost_frequencies`**：
   - 修改 `target/linux/airoha/an7581/base-files/etc/init.d/cpufreq-tuning:19-30`：`freq_available()` 在 `boost=1` 时合并读取 `scaling_available_frequencies` 与 `scaling_boost_frequencies`，确保 `max_freq='1350000'` 正确写入 `scaling_max_freq`；保留 UCI `boost='0'` / `max_freq='1200000'` 一键回退；补充 Shell 单测验证（模拟 sysfs 目录验证 1350000 命中与非法频点回退）。
2. **【P0-2 + P1-1】彻底消除 CPU2 95.4% 硬中断撞核 + 补齐 `xr-box/src/irq.rs` 父 PCIe IRQ 迁移 + 分域 RPS**：
   - 更新 `qdma-irq-affinity` 与 `package/utils/xr-box/src/crates/xr-box/src/irq.rs` 对齐统一拓扑：
     - **CPU0**：`airoha_eth.0` (QDMA0 RX Bank0)、`airoha_eth.2`；
     - **CPU1**：`airoha_eth.4` (QDMA1 RX Bank0)、`airoha_eth.1` (QDMA0 TX Bank1)、`airoha_eth.5` (QDMA1 TX Bank1)、**`mt76-npu.0`（从 CPU2 迁出！）**；
     - **CPU2**：**独占** `1fc00000.pcie`（IRQ 15，承载 `mt7996e` MSI）；
     - **CPU3**：`mt76-npu.1`、`1fc40000.pcie`（IRQ 16）、`1fb70000.crypto`、`airoha_eth.3/7`；
   - 在 `xr-box/src/irq.rs` 完整补齐 `unmovable_msi_functions()` / `parent_pcie_irq()` 逻辑（匹配内核补丁 `992-35`）与 Rust 单元测试（验证不会让 `mt7996e` 滞留 CPU0）；
   - 将默认 RPS 策略收敛为**有线/无线分域**（`cpu`/`lan2`/`wan` 限定 CPU0-1 `rps_cpus=3`，`phy0.*-ap0` 限定 CPU2-3 `rps_cpus=c`，保留 `uci` 一键恢复全核）。
3. **【P1-2】重构 `xr-box/src/fan.rs` 对齐 `nct7802` 硬件自动温控**：
   - 对齐 `airoha-fan-monitor.c` 的 `nct7802` 硬件自动模式（`pwm1_enable=2` + `pwm1_auto_point*` 5 点曲线 `40/50/60/70/80°C -> 54/69/95/199/255` + 9 路传感器 CPU/PHY/Wi-Fi 前馈 + 保留停转拉满保护），严禁在 `pwm1_enable=2` 下盲写冲突的原始 `pwm1`，补齐 Rust 单元测试。
4. **【P0-2 + P1-1】修复 `xr-box/src/dae_guard.rs` 并闭合 `dae` + `fw4`/M1 条件性代理绕过**：
   - 修复 `dae_guard.rs:65` 错误路径 `/sys/kernel/debug/airoha_ppe/entries` → `/sys/kernel/debug/ppe/entries`（并兼容解析 `/sys/kernel/debug/ppe/summary`）；
   - 在 `dae_guard.rs` 的 `run_check` 补齐 `dae` PID、`tc clsact`、实时 `nft` 与 UCI 检查，在 `enable` 补齐 `firewall.pppoe_flowtable.*` 配置；
   - 在 `dae-guard` 与 `fw4` 协作规则中：为 `dae` 运行态提供 `ct mark` / `meta mark` 条件豁免（防止未定性/规则重载流被无条件 `flow add @ft` 锁死 PPE），重载 `dae` 规则时自动清理 `conntrack` / 刷新受影响流，并在开启 L2 透明拦截需求时自动协调 `bridge_flow_offloading=0`。
5. **【P1-3 + P2-2】扩展 `xr-cgroup2` 隔离 + 清理死代码 + 网口 `rx-udp-gro-forwarding` / `wan` `fq_codel`**：
   - 在 `xr-cgroup2` 增设 `wifi-ctl.slice`（`hostapd`, `cpuset.cpus=0-1`, `cpu.weight=200`）与 `sys-ctl.slice`（`dnsmasq`/`ntpd`/`uhttpd`, `cpuset.cpus=0`）；
   - 清理 `64_xr1710g-service-hardening` 中不可达的 `zram` 死分支；纯 AP 无 STA 配置下提供按需不拉起 `wpa_supplicant` 选项；
   - 通过热插拔/启动脚本统一为 `lan3`/`lan4` 开启 `rx-udp-gro-forwarding`，并将默认 `wan` CPU 路径子队列由 `fq (limit 10000p)` 调优为 `fq_codel`（不触发 `986` 拒卸载）及将 `rmem_default`/`wmem_default` 调至合理值 `512 KiB`。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离副本中运行：
  - `cargo test`（`xr-box` 全套单测 + 新增 `irq`/`fan`/`dae_guard` 单测，0 告警）
  - `shellcheck` / `sh -n` + 模拟 sysfs/uci 脚本单测验证 `cpufreq-tuning`、`qdma-irq-affinity`、`xr-cgroup2`、`npu-moonshot-dae-guard`
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查全部补丁与单测，复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent4-cpu-irq-xrbox-fw4/PATCHES/*.patch`
- `work-parallel/wave8-fix-agent4-cpu-irq-xrbox-fw4/REPORT.md`
- `work-parallel/wave8-fix-agent4-cpu-irq-xrbox-fw4/HANDOFF.md`
```

---

## Prompt 5 · Wave 8 Agent 5（ABI v1→v2 四层打通 + 双仓 `.config` 同步 + 54 MiB 保留 DRAM 瘦身 + 内核/DTS 冗余清理）

```text
你是 XR1710G Wave 8 Agent 5（控制面 ABI v2 与平台资源瘦身实现者：打通 `npu-abi-spec` / `airoha-npu-ctl-rust` / `airoha_npu.c` / `xr-box` 四层 ABI v2 断链，消除双仓 `.config` 漂移，并落地保守可回退的 54 MiB NPU 保留 DRAM 瘦身与内核/DTS 冗余裁剪）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 双被审主仓（均严格只读，严禁直接修改或执行任何 `git` 写操作）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
  - `/home/lishujun/projects/xr1710g-openwrt`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent5-abiv2-dts-config/`
- **允许覆盖范围（严格零重叠）**：
  - `zeroos-npu-rs/crates/npu-abi-spec/`
  - `package/kernel/airoha-npu-ctl-rust/`（含 `src/abi_spec/` 与 `SHA256SUMS` 同步！）
  - `target/linux/airoha/patches-7.4/992-58-net-airoha-npu-enable-ctl-abi-v2-mib30-and-dp-arena.patch`（**仅修改 `drivers/net/ethernet/airoha/airoha_npu.c`**，绝不碰 `airoha_eth.c`/`airoha_ppe.c`！）
  - `package/utils/xr-box/src/crates/xr-box/src/{abi.rs, transport.rs, ctl.rs}`（**仅限 ABI v2 协商与 `aqm status` 诚实展示 `bridge-l4s: unlinked`，绝不碰 Agent 4 的 `irq.rs`/`fan.rs`/`dae_guard.rs`！**）
  - `target/linux/airoha/dts/{an7581.dtsi, an7581-npu-wlan.dtsi, an7581-gemtek_xr1710g-ubi.dts}` 独立补丁（按功能拆成独立小补丁，方便分批上机验证！）
  - `target/linux/airoha/an7581/config-7.4` 清理补丁 + 双仓 `.config` 同步 defconfig fragment（`docs/npu-moonshot/rust-v4/xr1710g-rust-v4.defconfig.fragment` 或补丁）
- **禁止修改**：主仓任何文件、真机 / Flash / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent6/AUDIT-REPORT.md`（P0-1/P0-3）
  - `work-parallel/wave7-resource-audit-agent3/AUDIT-REPORT.md`（P0-2/P1-3）
  - `work-parallel/wave7-resource-audit-agent4/AUDIT-REPORT.md`（P2-2/P2-3/P2-4/P2-5/P2-7）
  - `work-parallel/wave7-resource-audit-agent5/AUDIT-REPORT.md`（P1-3/P1-6）

### 2. 必须实现的 5 项核心任务
1. **【P0-3】控制面 ABI v1 → v2 四层无降级安全打通**：
   - **规范层（`npu-abi-spec` + `airoha-npu-ctl-rust/src/abi_spec/` + `SHA256SUMS`）**：定义 `CTL_ABI_VERSION_V2 = 2`（向下兼容 v1 请求），仅精确放开 **`BIT(30)` (`MIB30`)** 读写（带魔数/掩码校验，绝不放开其他黑名单/保留 MIB），允许在协商到 v2 时访问 `WrWindow::DpArenaV2`（`0x8404_0000..0x8414_0000`, 1 MiB, 64B 对齐）；
   - **内核 C 桥接层（`992-58` 改 `airoha_npu.c`）**：`NPU_CTL_MIB_RD/WR_MASK` 仅精确加入 `BIT(30)`；实现 `airoha_npu_ctl_dram_write_slot` 对 `AIROHA_NPU_WR_DP_ARENA_V2` 的边界/对齐/范围强校验写入（替换原 `-EOPNOTSUPP`）；
   - **内核 Rust 控制面（`airoha-npu-ctl-rust`）**：在 `GetInfo` 中根据固件 `NPU_BOOT_DATA.abi_version`（或实际协商能力）动态回报 `abi_version = 2`（保持兼容 v1 客户端），传入 `allow_v2 = true` 并完整保留 `CAP_NET_ADMIN` + `CtlHeader` CRC32 + 全部 K2 白名单安全门禁；
   - **用户态 `xr-box`（`abi.rs`/`transport.rs`/`ctl.rs`）**：支持自动协商 v2（兼容 v1 降级），并在 `xr-box ctl aqm status` 中对 `bridge-l4s` 如实标注 `unlinked`（闭合 Auditor 6 P0-1 的控制面误报）。
2. **【P0-2 保守首期回收 54 MiB DRAM】DTS 预留内存瘦身独立补丁**：
   - 生成独立可回退补丁 `dts-01-reclaim-54m-npu-reserved-memory.patch`：`npu-binary` `10 → 4 MiB`（省 6 MiB）、`npu-pkt` `44 → 28 MiB`（省 16 MiB，高于 12,288×2K=24 MiB 安全余量）、`npu-txpkt` `64 → 32 MiB`（省 32 MiB，高于 13,312×2K=26 MiB 最大兼容余量）；保持 `npu-ba` (2 MiB) 与 `npu-dma` (12 MiB) 不动，严格满足 `< 0xC000_0000` 与对齐约束。
3. **【P1-3 + P2-3】DTS 未用外设 Reset 门控（分批安全补丁）+ EIP-93 可选禁用补丁**：
   - 独立补丁 `dts-02-gate-unused-audio-serial-resets.patch`：在 `an7581-gemtek_xr1710g-ubi.dts:53` 分两批注释标注并加入经核实存在的宏 **`EN7581_PCM1_RST`、`EN7581_PCM2_ZSI_ISI_RST`、`EN7581_I2S_RST`**（绝对严守 HL-07，**严禁碰 `EN7581_USB_HOST_P1_U3_PHY_RST`！**）；
   - 独立补丁 `dts-03-disable-eip93-after-soe.patch`（供 M2 合入 SOE 后选用）：恢复 `crypto@1fb70000` `status = "disabled"` 与 `EN7581_CRYPTO_RST` 省 540 MHz 时钟；同时附带独立小补丁修复上游 `eip93-cipher.c:204` `AES_KEYSIZE_128` 恒真 Bug（备选保留 EIP-93 时使用）。
4. **【P2-2 + P2-4 + P2-5】内核 `config-7.4` 精准清理补丁**：
   - 关闭无 eMMC 板型无效的 `CONFIG_MMC*` 与无 CE 指令的 `CONFIG_CRYPTO_AES_ARM64_CE_*`；
   - 将 `CONFIG_SWIOTLB_DEFAULT_SIZE_MB` 由 `64` 对齐为 `2`；
   - 开启高收益项：`CONFIG_UCLAMP_TASK=y`、`CONFIG_BPF_JIT_ALWAYS_ON=y`；将 `CONFIG_WIREGUARD=m`、`CONFIG_XFRM_INTERFACE=m`、`CONFIG_NFT_XFRM=m` 加入推荐模块配置（不加载零开销）；**绝对不碰** ARM64 强选项（`FRAME_POINTER`/`SWIOTLB`/`DMA_BOUNCE_UNALIGNED_KMALLOC`）。
5. **【P1-3/P1-6/P2-7 三路命中】双仓 `.config` 同步方案与校验脚本**：
   - 核对 `xr1710g-npu-moonshot/.config` 与 `xr1710g-openwrt/.config` 全部差异以及 `target/linux/airoha/image/an7581.mk` 默认包声明，生成最小可复用的 `defconfig.fragment` 与只读差异校验脚本，确保 `xr1710g-openwrt` 主仓不会静默退回闭源固件。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离副本验证：
  - `zeroos-npu-rs` 中 `npu-abi-spec` 全部单测 PASS（覆盖 v1 兼容、v2 `MIB30` 白名单、`DP_Arena` 边界/越界拒绝、黑名单仍拒绝）；
  - `airoha-npu-ctl-rust` `SHA256SUMS` 校验 PASS、host 单测 PASS；
  - `xr-box` `cargo test` 全绿；
  - `992-58` 对 `airoha_npu.c` **0 reject / 0 fuzz**，DTS 补丁通过 `cpp`/`dtc` 语法与宏名校验（确认 `EN7581_PCM2_ZSI_ISI_RST` 正确解析）；
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查 K2 安全边界、ABI v2 兼容性与 DTS 地址区间，复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent5-abiv2-dts-config/PATCHES/*.patch`
- `work-parallel/wave8-fix-agent5-abiv2-dts-config/REPORT.md`
- `work-parallel/wave8-fix-agent5-abiv2-dts-config/HANDOFF.md`
```

---

## Prompt 6 · Wave 8 Agent 6（M2 分支整备与排雷：SOE IPsec `993-*` + `mt76/0042` + SNFI 100 MHz `994-01` + `mtd2-ab-slot` + 重写修复版 `995-01` AF_XDP & IPv4/IPv6 首 16 包 FlowSense）

```text
你是 XR1710G Wave 8 Agent 6（M2 未合入分支整备与排雷工程师：将 `phase5b-soe-ipsec`、`phase5c-snfi-100mhz`、`phase5c-mtd2-ab-slot` 与 `phase5c-af-xdp-ebpf` 整备为干净、零冲突、已修复全部 P0/P1 缺陷的 M2 独立补丁包，为 M2 硬件 IPsec 与 M4 Micro-ML AI QoS 扫清全部合入障碍）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，**绝对禁止** `git checkout`/`merge`/`switch`/`reset`/`add`/`commit`！读取未合入分支只允许用 `git show` / `git diff` / `git archive` 到你的隔离目录！）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `127888aa29`）
- 你的专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave8-fix-agent6-m2-branches/`
- **允许产出范围（严格零重叠）**：
  - 全部产物仅写入你的隔离目录 `PATCHES/`：`stage1-soe-snfi-ab/`（`993-01..28`、`mt76/0042`、`994-01`、`mtd2-ab-slot`、`kmod-ipsec-offload`）与 `stage2-afxdp-flowsense/`（基于 `993-14/16` 重写修复的 `995-01` + 升级版 `xr1710g-flow-classifier`）；
  - 严禁修改主仓、严禁触碰真机 / Flash / `xr1710g-openwrt` / 宿主机网络。
- **必读参考（只读）**：
  - `work-parallel/wave7-resource-audit-agent5/AUDIT-REPORT.md`（P0-1/P0-3/P1-2/P1-4/P1-5/P2-1/P2-2/P2-3/P2-4）
  - `work-parallel/wave7-resource-audit-agent6/AUDIT-REPORT.md`（P1-4 与 §3 Micro-ML 早期特征要求）

### 2. 必须实现的 5 项核心任务
1. **【Stage 1a · SOE IPsec 整备】`phase5b-soe-ipsec` 干净打包 + `mt76/0039 → 0042` 重编号**：
   - 提取 `phase5b-soe-ipsec` 的 `993-01..28`、`target/linux/airoha/dts/an7581.dtsi`、`config-7.4`、`package/kernel/linux/modules/{netdevices,netsupport}.mk`；
   - 将原 `package/kernel/mt76/patches/0039-wifi-mt76-distinguish-flowtable-callbacks.patch` 重编号为 **`0042-wifi-mt76-distinguish-flowtable-callbacks.patch`**（彻底消除与主干 `0039` 撞号，同时不占用 Agent 2 的 `0043..`）；
   - 验证 `993-01..28` 对当前 `linux-7.4-rc4`（已含 `992-52`）**全部 0 reject / 0 fuzz**，并对照 Auditor 5 P1-4 记录 SOE SA 启用 `copy-dscp`（内层→外层 DSCP 继承）的推荐配置，以便出向 ESP 报文可在 WAN QDMA 外层继续享硬件 ETS 队列优先。
2. **【Stage 1b · 存储与回滚安全网】`phase5c-snfi-100mhz` (`994-01`) + `phase5c-mtd2-ab-slot` 干净打包**：
   - 提取 `994-01-spi-airoha-snfi-add-100mhz-sidly-calibration-and-irq.patch` 并验证在 `993-*` 之上 12/12 hunks 0 reject / 0 fuzz；
   - 提取 `phase5c-mtd2-ab-slot` 的 U-Boot `bootlimit=3` + `xr1710g-bootcount`/`xr1710g-ab-backup` 补丁并核查与当前 `HEAD` 零冲突。
3. **【Stage 2a · P0-1 + P0-3 彻底修复】基于 `993-14/16` 重写并修复 `995-01` AF_XDP 零拷贝补丁**：
   - 在隔离副本中**先应用 `993-01..28`**，再基于最新的三参数 `airoha_qdma_rx_process` 和新 `struct airoha_queue` 彻底 rebase 并重写 `995-01-net-airoha-add-af-xdp-xsk-zero-copy.patch`，同时修复 Auditor 5 P0-3 全部 3 个真 Bug：
     1. **`XDP_TX` 不再静默丢包**：实现正确的 XSK `XDP_TX` 发送路径（或按内核标准安全回退/拒绝不支持动作并在加载期明示，绝不落入 `XDP_DROP` 静默丢包）；
     2. **`XDP_PASS` 补齐条件 PPE 重插路径**：在 `airoha_qdma_rx_process_xsk` 构造 `skb` 后，读取描述符 `msg1` 补齐 `skb_set_hash` 并在 `reason == PPE_CPU_REASON_HIT_UNBIND_RATE_REACHED` 时调用 `airoha_ppe_check_skb()`；
     3. **修复 `airoha_qdma_xsk_tx_drain` TX 描述符**：不再硬编码 `txq 0`，按队列号映射 TXQ，补齐 `QDMA_ETH_TXMSG_QUEUE_MASK`、`NBOQ`、`METER`、`SP_TAG` 字段，兼容 `992-45` 与 `993-*`。
4. **【Stage 2b · P1-2 + P1-4 彻底修复】升级 `xr1710g-flow-classifier`（eBPF FlowSense）为 M4 Micro-ML 合格特征源**：
   - 修复 `xr1710g_flow_cls.bpf.c` 全部 4 大缺陷：
     1. `skb->mark = XR_FLOW_MARK` 改为 **`skb->mark |= XR_FLOW_MARK`**（使用独立不冲突高位 bit，绝不覆写 `dae`/`fw4`/`mwan3` 低位 mark）；
     2. 补齐 **802.1Q VLAN（单/双层）、PPPoE Session (`0x8864`)、以及 IPv6** 报文头解析（有界循环，满足 eBPF 验证器）；
     3. 解决 PPE 绑定后 1 MiB 盲区：改为 **首 `8..16` 包早期特征采样**（在 `xr1710g_flow_event.h` 扩展包长均值/平方和或直方图、最小/最大/均值 IAT、上下行包数与字节比、协议/端口），流到达 `N=16` 包前即送 RingBuf 完成早期分类，不再死等 1 MiB；
     4. 用户态消费端改为有界环形日志/Unix Socket 流式输出，替换每次覆写单个 `/var/run/flowsense-ringbuf/events.json`。
5. **在 `HANDOFF.md` 写明与 Agent 3 的合拢对接表**：
   - 明确列出 `993-14/16/25` 与 `995-01` 触及 `airoha_eth.{c,h}` / `airoha_ppe.c` 的精确函数，指导协调者在合并 Agent 3 (`992-53..57`) 后如何最小化调整上下文顺序。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离内核源码副本上验证完整串行叠加顺序：`linux-7.4-rc4 (已含 992-52)` → `993-01..28` → `994-01` → 重写版 `995-01` **全部 0 reject / 0 fuzz**；对 `mt76/0042` 验证 0 fuzz；对 `xr1710g-flow-classifier` 用 `clang -target bpf` / 宿主编译验证无报错无警告！
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行核查 `995-01` 三项 P0 修复、eBPF 验证器边界安全（无越界读/循环有界）与 `993-*` 叠加完整性，复审至 **PASS**。

### 4. 交付物
- `work-parallel/wave8-fix-agent6-m2-branches/PATCHES/{stage1-soe-snfi-ab,stage2-afxdp-flowsense}/*.patch`
- `work-parallel/wave8-fix-agent6-m2-branches/REPORT.md`（含补丁叠加实测日志、eBPF 编译检查与 DSH 审查结论）
- `work-parallel/wave8-fix-agent6-m2-branches/HANDOFF.md`
```
