# XR1710G `ZeroOS-NPU-rs` Wave 5 六路去重修复派发包（基于 6 路全量红队审查汇总）

> **Wave 5 全量审查去重总账**（来自 `work-parallel/wave5-audit-agent{1..6}/AUDIT-REPORT.md`）：
> 6 路独立红队审查共报 P0=12 / P1=26 / P2=26，经交叉去重与真伪核验后收敛为以下**实质独立缺陷**（多路同时命中的问题已合并归口，**6 路修复严格零文件重叠**）：
>
> 1. **多路共同命中的核心 P0/P1**：
>    - `tlm.rs` 写 cached DRAM `0x841A_xxxx` 且无 `0xFC0` writeback + Ring Record 格式不一致（Auditor 1/2/4 命中）→ **归口 Fix Agent 1**
>    - `tunnel.rs` 生产路径调旧 `poll_mib_cmd` 把 v1 `APPLY` 误判为 `FLUSH` + `MIB24` `0xE4110003` vs `0xE401FF10`（Auditor 2/5/6 命中）→ **归口 Fix Agent 2**（调用方接线由 Fix Agent 1/5 同步）
>    - `fasttab.rs` `FT_CMD_WIN` 越界 `0xFC2` 失效 + `FT_ACK` 乱序发布 + 与 `ClankerNPU`/`npu-abi-spec` ABI 分叉（Auditor 1/2/5/6 命中）→ **归口 Fix Agent 2**
>    - `tr471.rs` `poll()` 未轮询控制页 `cmd_gen != ack_gen` 且无发包/模板范围检查（Auditor 2/5/6 命中）→ **归口 Fix Agent 2**
>    - `handlers_set.rs` + `npu-mbox-abi` `eagle_dma_addr_in_range` 过宽放行 NPU 固件/栈/Data SRAM（Auditor 5 P0-3）、`id 9/10` 缺 uncached 规范化（Auditor 1 P1-2）、Ring 11 静默丢弃（Auditor 2 P1-1）、`sta_q41` 未全表清零（Auditor 3 P1-4）→ **归口 Fix Agent 3**
>    - `operator.rs` / `op_sandbox.rs` / `op_entry.S` AOT 沙箱 TOCTOU/指令白名单/PLIC 源 14 丢失/MIE 1-insn 窗口（Auditor 4/5 命中）→ **Fix Agent 1 (`operator.rs`) + Fix Agent 5 (`op_sandbox.rs`/`op_entry.S`)**
>    - `bufid.rs` `RxBufIdPool::free_batch` 缺容量上界 + `hart1_erxd.rs` RRO v3.0/v3.1/mseg[1] 孤儿段 + `hart3_ec3l.rs` `hdr==0xFFFF_FFFF`/DMA 校验 + 外提函数栈帧 `>128 B`（Auditor 1/3/5/6 命中）→ **归口 Fix Agent 4**
>    - `an7581-npu-hal` `UncachedDmaSlice::doorbell`/`CachedDmaSlot` soundness + `dma_copy` 超时 + `main.rs` L1 SER 静默前置/Hart 0 接线/`rro_tbl_gen` 静默/解耦 `hart_id` + `ec3l_poll_txdone_body` 栈帧（Auditor 1/3/4/5/6 命中）→ **归口 Fix Agent 5**
>    - `ci/check_npu_gates.py` 传递调用图栈帧/I-Cache 盲区 + `add sp` + 陈旧 ELF + `npu-firmware` 门禁 + `asm_equiv.rs` 诚实度 + `SimBus` D-Cache/Mutex 保真度 + `cycle_model.rs`（Auditor 4/6 命中）→ **归口 Fix Agent 6**

---

## 0. 六路防冲突与强制验证铁律

1. **主仓绝对只读**：严禁修改 `/home/lishujun/projects/xr1710g-npu-moonshot/` 下的任何文件，严禁执行 `git add / commit / checkout / reset`；严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash。
2. **严格零重叠目录**：第 `N` 路仅可写入 `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent<N>-<slug>/`，将主仓 `zeroos-npu-rs/`（不含 `target/`）复制到该目录 `ws/` 下修改、编译并验证。
3. **补丁规范**：`PATCHES/wave5-fix-agent<N>-*.patch` 必须以 `zeroos-npu-rs/` 为根（`a/crates/...`、`a/ci/...`、`a/scripts/...`），严禁修改归属范围以外的文件。如涉及跨路联动（如 `n23-sim-tests` 旧测试同步、`main.rs` 接线），按各 Prompt 指示在 `REPORT.md` 写明精确合拢表，不在本路越权修改。
4. **必须通过 DSH Subagent 独立审查**：每路修复完成后必须调用 `dsh-subagent`（`reasoningEffort: "max"`）逐条对照对应的 Wave 5 审计条目审查，直到 **0 P0 / 0 P1 且 DSH 终审 PASS**，且 `ws/` 内 `cargo test`、`build_dual_mode.sh`、`check_npu_gates.py --strict-wave3-hot` 全绿。

---

## Prompt 1 · Wave 5 Fix Agent 1：`npu-supervisor` & `npu-runtime`（TLM / W3 / eMLSR / AOT 校验）

```text
你是 Wave 5 Fix Agent 1（`npu-supervisor` 与 `npu-runtime` 缺陷清零主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent1-supervisor-runtime/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件（禁止越权改其他 Crate）：
  - `crates/npu-supervisor/src/`（`tlm.rs`, `w3.rs`, `emlsr.rs`, `operator.rs`, `dp_arena.rs`, `lib.rs`）
  - `crates/npu-runtime/src/lib.rs`

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P0] `tlm.rs` Cached DRAM 写入与 Ring Record 错位（Auditor 1 P0-1 / Auditor 2 P0-3 / Auditor 4 P1-1）**：
   - 将 `tlm.rs:119-271` 全部 `TLM_CTL_PHYS`/`TLM_LANE_PHYS`/`TLM_RING_BASE` 读写切换为 uncached 别名（`regs::TLM_CTL_BASE` `0x441A_B400`、`regs::TLM_LANE_BASE` `0x441A_B800`、`regs::TLM_RING_BASE - regs::NPU_ADDR_MASK` `0x441A_0000`），保留 `fence_rw()`；
   - 将 4-word Ring Record 对齐 `ClankerNPU/npu_tlm.c` & `airoha_npu.c:2411-2429`：`{ts_cycle, (lane << 24) | (meta & 0x00FF_FFFF), a, b}`，并正确维护 `head`/`tail`/`ring_lost`（同步核对 `n23-sim-tests` 兼容性，若需更新旧断言请在 `REPORT.md` 列出精准行号，优先保持既有公开方法签名不破坏编通）。
2. **[P0] `operator.rs` AOT 算子加载安全加固（Auditor 5 P0-2）**：
   - 废除或修补 legacy `load_and_verify_slot()`（`operator.rs:232-243`），确保校验覆盖完整 `code + rodata`；
   - 对 `load_and_verify_opa2_slot()` 消除 TOCTOU：校验前先把 slot 镜像拷贝到 NPU 私有不可被 Host 改写的缓冲再做 CRC32/OPVF/静态指令白名单校验（新增 RV32IMC 指令解码器，禁止 CSR/特权/`ecall`/`ebreak`/`mret`/`wfi`/非对齐或越界系统访存指令）；校验全部通过后再写入执行区并 `fence_rw()`。
3. **[P1] `w3.rs` 并发、初始化残留与黑匣子撕裂（Auditor 1 P1-3 / Auditor 5 P1-6, P2-2 / Auditor 6 P1-1）**：
   - `flush_q8_batch()`（`w3.rs:660-673`）在写 `MBQ_NOTIFY` 前必须获取 `MBOX_NOTIFY_MUTEX_ID (30)`（`try_lock`）并在 `MBQ_CTRL2` 前后加 `fence_rw()`；
   - `W3Supervisor::init` 显式清零 `self.harts` 与 `self.bypass_mask`（修复 `#A5-02` 残留）；
   - `capture_blackbox()` 先清零 `T6_BLACKBOX_MAGIC` + `fence_rw()`，写完所有 payload 后再 `fence_rw()` 并最后写入 `T6_BLACKBOX_MAGIC`；
   - `handle_mib15()` 拒绝含未知/保留位的控制字（fail-closed）并提供显式清除 `W3_F_INJECT` 的机制。
4. **[P1] `emlsr.rs` `0xFF` 哨兵别名（Auditor 5 P1-1）**：
   - `scan_tick()` 中将 `if slot >= EMLSR_SLOTS` 改为 `if slot == 0xFF || slot >= EMLSR_SLOTS`（统一 `WCID_SLOT_INVALID = 0xFF`）。
5. **[P1] `npu-runtime/src/lib.rs` 切换 ClankerNPU v1 Tunnel 接口（Auditor 2 P0-1 / Auditor 5 P1-7 / Auditor 6 P0-4）**：
   - 注意：本路不修改 `npu-tunnel-acl`，若 `tunnel.rs` 的 `poll_mib_cmd_clanker_v1` 已存在，请将 `npu-runtime/src/lib.rs:267, 302` 切换为调用 `poll_mib_cmd_clanker_v1`（若参数不同则在 `REPORT.md` 写明与 Fix Agent 2 的接口对齐点并确保 `ws/` 全绿）。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 补齐回归单测 → cargo test --workspace --exclude npu-firmware + build_dual_mode.sh + check_npu_gates.py --strict-wave3-hot → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent1-supervisor-runtime.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## Prompt 2 · Wave 5 Fix Agent 2：`npu-tunnel-acl`、`npu-ppe-bridge`、`npu-mbox-sram`（线协议对齐 & DMA 安全边界）

```text
你是 Wave 5 Fix Agent 2（`npu-tunnel-acl` + `npu-ppe-bridge` + `npu-mbox-sram` 缺陷清零主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent2-tunnel-fasttab-tr471-ppe/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件（禁止越权改其他 Crate，如 `n23-sim-tests` 在 `ws/` 外不动或仅记录交接表）：
  - `crates/npu-tunnel-acl/src/`（`tunnel.rs`, `fasttab.rs`, `tr471.rs`, `lib.rs`）
  - `crates/npu-ppe-bridge/src/`（`ppe.rs`, `hostadpt.rs`, `tdma.rs`, `bridge.rs`, `lib.rs`）
  - `crates/npu-mbox-sram/src/`（`ndbg.rs`, `mbox_hw.rs`, `lib.rs` 等）

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P0] `tunnel.rs` 线协议对齐 ClankerNPU v1（Auditor 2 P0-1 / Auditor 5 P1-7 / Auditor 6 P0-4）**：
   - 将 `publish_cap()` 位域与 `TUN_MIB_FEAT_*` 对齐 `ClankerNPU/npu_tunnel_ext.c:405` 与 `npu_internal.h:984-991`（`0xE401FF10`、`CH3_FRAG = 1 << 7`、`MAPT = 1 << 1`）；
   - 将 `poll_mib_cmd_clanker_v1` 逻辑提升为默认 `poll_mib_cmd` 唯一实现（`[15:12]=version(1)`, `[11:8]=op(0=APPLY,1=FLUSH)`, `[7:0]=req`，ACK 含 `state/err`，fail-closed 拒绝未知 op 与不支持位）。
2. **[P0] `fasttab.rs` `FT_CMD_WIN` D-Cache 失效越界 + `FT_ACK` 序 + ClankerNPU ABI 对齐（Auditor 1 P1-1 / Auditor 2 P0-2 / Auditor 5 P0-1 / Auditor 6 P0-4）**：
   - **安全首修（P0）**：`cmd_phys_ok()` 严格收窄至 `FT_CMD_WIN`（`0x8414_0000..0x8418_0000`，校验 `phys + 64 <= FT_CMD_WIN_END`），严禁在 `.text`/栈/`.dram_bss` 触发 `0xFC2` `dcache_inv_range`；
   - **发布序（P1）**：`poll_mib` 必须按 `表项写入 -> sync_window_header -> sync_mibs -> fence_rw() -> NPU_MIB_FT_ACK` 严格顺序发布；
   - **ClankerNPU ABI 全面切换**：按 `ClankerNPU/npu_fasttab.h` 与 `npu_fasttab.c` 对齐 `FT_HDR_MAGIC = 0x4654_3100`、`MIB17 = 0x4654_0110`、`MIB29 = (drops << 16) | (hits & 0xFFFF)`、`MIB28 = (gen << 8) | (flags & 0xFF)`、`MIB20 = seq` + 回写 `ft_cmd` `status/result/arg0..2`、64B `ft_cmd`（`u16 version; u16 opcode` + CIDR `1..12`）、20 B V6 slot、V4 `VALID = 1 << 10`、uncached 读命令块。
   - **重要交接说明**：因 `crates/n23-sim-tests/` 归属 Agent 6，切换后在 `ws/` 测试时若仅 `n23-sim-tests` 旧断言报错，请在 `REPORT.md` 给出 `n23-sim-tests` 精确逐行同步补丁表供 Phase-Merge 与 Agent 6 联合合拢（本路可先在 `npu-tunnel-acl` 内建黄金字节流单测验证 100% 通过！）。
3. **[P0] `tr471.rs` 主机命令轮询接线 + 硬件发包能力 + 模板边界校验（Auditor 2 P0-4 / Auditor 5 P1-5 / Auditor 6 P0-4）**：
   - 在 `Tr471Engine::poll()` 入口实现 `cmd_gen != ack_gen` 轮询，读取控制页 `cmd` 与 `0x040..0x080` 配置调用 `handle_command()` 并回写 `ack_gen` 与状态；
   - 为 `Tr471Engine` 增加实际 Bridge/TDMA egress 发送接口（如 `poll_with_egress` 保留 `poll` 向后兼容），对接 `ClankerNPU/npu_tr471.c:695-712` 发包路径；
   - 强化 `validate_cfg()`：校验 `tmpl_addr` 落在合法 Host 共享 DRAM（`< 0xC000_0000`、排除 NPU 私有 DRAM/SRAM/MMIO）且 `tmpl_addr.checked_add(tmpl_len)` 不溢出不越界。
4. **[P1/P2] `ppe.rs` / `hostadpt.rs` / `tdma.rs` / `ndbg.rs` 边界与原子序**：
   - `ppe.rs:842-856` `handle_hwnat_api`：校验 `(data & 0x3FFF_FFFF) <= (0x4000_0000 - 80)` 且排除 NPU 私有区，防止 `src + 76` 跨 `0x8000_0000` 回绕；
   - `hostadpt.rs` `dst_buf` 在 `dma_copy` 前校验非 0、非 `0xFFFF_FFFF` 且不落 NPU 私有区；`tdma.rs:110` 读 `dma_idx` 拦截 `u32::MAX`；
   - `ndbg.rs:488-493`（原子/或保护策略标注）与 `ndbg.rs:521-532`（`trace` 改为先写 payload -> `wmb()` -> 更新 `HART_TRACE_WR`）。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 补齐黄金字节流单测 → cargo test -p npu-tunnel-acl -p npu-ppe-bridge -p npu-mbox-sram + build_dual_mode.sh + check_npu_gates.py --strict-wave3-hot → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent2-tunnel-fasttab-tr471-ppe.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## Prompt 3 · Wave 5 Fix Agent 3：`npu-mbox-abi`、`npu-wifi-init`、`npu-wifi-hooks`、`npu-qos-aqm`（DMA 白名单 & SER/Ring11/AQM）

```text
你是 Wave 5 Fix Agent 3（`npu-mbox-abi` + `npu-wifi-init` + `npu-wifi-hooks` + `npu-qos-aqm` 缺陷清零主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent3-wifi-init-mbox-abi-aqm/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件：
  - `crates/npu-mbox-abi/src/lib.rs`
  - `crates/npu-wifi-init/src/` 与 `tests/mt7996_handshake.rs`
  - `crates/npu-wifi-hooks/src/lib.rs`
  - `crates/npu-qos-aqm/src/`

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P0] 彻底修复 `eagle_dma_addr_in_range` 过宽放行固件与 Data SRAM 漏洞（Auditor 5 P0-3）**：
   - 将 `npu-mbox-abi/src/lib.rs:115-117` 改造为带长度的严格白名单校验 `eagle_dma_addr_in_range(addr, len)`（保留旧 1-arg 包装为严格最小长度或同步更新 `handlers_set.rs` 全部调用点传入精确清零/写入跨度，如 Ring 5/6/7 的 128–256 KiB 与 `WaitInodeTxrxRegAddr` id 0/1 的 64 KiB / 8 KiB）：
   - 显式排除：NPU 固件/栈/私有 DRAM 保留区（`0x8400_0000..0x8420_0000` 及其 uncached 别名 `0x4400_0000..0x4420_0000`）、Buffer SRAM（`0x3E80_0000..0x3E88_0000`）、Data SRAM（`0x3E90_0000..0x3E90_8000`）以及非 Host DRAM 区间（`< 0x8000_0000` 的外设 MMIO，除合法已知 uncached DRAM 别名外），且校验 `addr.checked_add(len)` 不跨区不溢出；
   - 在 `mt7996_handshake.rs` 补充对抗性负例测试（传入 `0x8400_0000`、`0x4400_0000`、`0x3E90_0000` 必须拒绝并返回错误）。
2. **[P1] `handlers_set.rs:900-913` `id 9/10` `tdma_rx_desc_base` uncached 规范化（Auditor 1 P1-2）**：
   - 接收 `arg0` 时先经严格地址校验，再统一规范化为 uncached 别名（`((arg0 & 0x3FFF_FFFF) | 0x4000_0000)`），彻底消除 Hart 2 无 `0xFC2` 的 cached 脏读。
3. **[P1] `handlers_set.rs:656` 停止丢弃 Ring 11 (`EAGLE_RING_TXDONE1`, MT7992 Band 1)（Auditor 2 P1-1）**：
   - 将 `match` 改为支持 `10 | 11 | 12`，按 `ClankerNPU/npu_wifi_eagle.c:500-506` 映射 `11 | 12` 至 Band 1 对应 TX 空间基址，并补充 Ring 11 回归测试。
4. **[P1] `sta_q41`（24 KiB Buffer SRAM type 41）冷启动与 `sub_id=6` 全表清零（Auditor 3 P1-4）**：
   - 在 `npu-qos-aqm::StaQEngine` 新增 `init_all(hal, sta_q41_base)`（清零完整 24 KiB `0x6000` 字节）；
   - 在 `WifiInitContext::init_hardware_pools()`（含首次冷启动与 `sub_id=6` 复位）调用 `init_all`，并在 `npu-qos-aqm/src/lib.rs` 修正“zero per-frame multiply/divide”注释为“zero per-frame divide/modulo (hardware `mul` only)”（Auditor 2 P2-4）。
5. **[P1] 分离“纯暂停恢复”与“全量重置” + `WaitTokenIdSize` 并发保护（Auditor 3 P1-1, P1-2）**：
   - 为 `WifiInitContext` 新增独立 `reinit_gen: u32`（仅在 `sub_id=6`/`7` 或完整硬件重配时递增），`WaitInodeStopAction(0)` 与无 `sub_id=6` 的 `sub_id=2` 恢复路径**不得**触发 `reset_states()`，防止软硬 Ring 索引失步；
   - `WaitTokenIdSize`（`handlers_set.rs:248-264`）若处于激活态未停止（`!self.hw_stopped && self.init_done`），拒绝在线破坏性重建池（或要求先停机）。
6. **[P2] `npu-wifi-hooks` 统一路径与 `WaitNpuInfo`/`WaitArhtChipInfo` 对齐（Auditor 2 P2-1/2/3 / Auditor 6 P0-3）**：
   - `MmioEagleHal` 覆写 `dcache_wb_inv_line_0xfc0` 并为 `dma_copy` 增加 `4096` 次有界超时与 `0xFFFF_FFFF` 检查；
   - 将 `npu-wifi-hooks` 中 `hot_hart1_erxd` 统一至 `poll_batch_rro_v3`（与固件一致，消除路径分叉）；
   - 对齐 `handlers_get.rs` `WaitNpuInfo(0/1/2)` 与 `handlers_set.rs` `WaitArhtChipInfo`（`msg[9] == 0xFFFF_FFFF` + 6-word 保存，保持 `id=3` 不变）。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 单测 → cargo test --workspace --exclude npu-firmware + build_dual_mode.sh + check_npu_gates.py --strict-wave3-hot → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent3-wifi-init-mbox-abi-aqm.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## Prompt 4 · Wave 5 Fix Agent 4：`npu-eagle-wifi`（数据面并发/边界/栈帧全修）

```text
你是 Wave 5 Fix Agent 4（`npu-eagle-wifi` 数据面全缺陷清零主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent4-eagle-wifi-datapath/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件：仅 `crates/npu-eagle-wifi/`（`src/` 全部文件与 `tests/erxd_erfl_hardening.rs`）。

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P1] `bufid.rs` `RxBufIdPool::free_batch` 缺容量上界 + 内部栅栏（Auditor 1 P2-2 / Auditor 5 P1-4 / Auditor 6 P1-1）**：
   - 在 `RxBufIdPool::free_batch()` 循环内增加 `if (id as u32) >= self.capacity { continue; }`（记录异常计数），阻断非法 `buf_id` 入池；
   - 在 `bufid.rs` 池环形槽位读写与 `HEAD_OFF`/`TAIL_OFF` 之间补全 `CacheOps` release/acquire 栅栏（注：保持原有无需额外 `CacheOps` 的公开方法或以泛型参数扩展，不破坏既有调用方编译）。
2. **[P1] `hart1_erxd.rs` `v3_rxd_frame` `mseg[1]` 孤儿段 + `process_rro_v3_cmd` 预算/校验 + v3.0 一致性（Auditor 1 P2-1 / Auditor 3 P1-5, P2-4 / Auditor 5 P1-2）**：
   - 将 `v3_rxd_frame` 多段推送改为**单次持 `EAGLE_TXQ` 锁原子预检查**：确认 `mseg[1]` 连续 `count` 个槽位空闲后再全部写入，不足则一次释放全部 `seg_bufid[0..count]`，彻底消灭无 `last_bit` 孤儿段；
   - `process_rro_v3_cmd`：为 `next_phys` 链遍历设置跳数/总 RXD 预算上限（防环死锁），并在每次解引用 `cur_phys`/`next_phys` 前校验 4B/128B 对齐、非 `0`、非 `0xFFFF_FFFF` 及合法 DMA 地址窗口；
   - `msdu_pg_owner_wait` 返回 `bool`（超时跳过并告警，不双重释放）；`buf_id >= RX_BUFID_COUNT` 且处于 `chaining` 时中止多段链并释放已暂存段；
   - 为 v3.0 `process_msdu_page` 补齐 `to_uncached_addr()`、`rmb()`、`fence_rw()` 与地址校验。
3. **[P1] `hart3_ec3l.rs` `hdr == 0xFFFF_FFFF` 与 `pkt_phys`/`dst_buf` DMA 白名单校验（Auditor 1 P2-4 / Auditor 3 P1-6 / Auditor 5 P1-3）**：
   - `poll_txdone` 遇 `hdr == 0xFFFF_FFFF` 立即置 `defer_retry = true` 并 `break`（记录故障计数，禁止静默推进 `txdone_idx` 丢失 Host SW token）；`packed == 0xFFFF_FFFF` 改为 `continue`（与 C `npu_wifi_eagle_dp.c:1855` 一致）；
   - `drain_host_in`、`host_ring_submit`、`host_out_chain` 执行 `dma_copy` 前对 `pkt_phys` 与 `dst_buf` 实施严格 DMA 白名单校验（非 0、非 `0xFFFF_FFFF`、对齐、不落 NPU 私有 DRAM/SRAM/MMIO、`checked_add(len)` 不越界）。
4. **[P1/P2] 消除热路径被调函数 `> 128 B` 栈帧（Auditor 4 P2-4 / Auditor 6 P0-1）**：
   - 用 `llvm-objdump -d` 实测并压缩 `Ec3lState::drain_out_queues`（`192 B -> <= 128 B`）、`Ec3lState::process_txdone_report_buffered`（`160 B -> <= 128 B`）、`ErflState::refill_rx_ring_fill`（`144 B -> <= 128 B`）的栈帧（将罕见分支/大临时结构体拆分或精简局部变量）；
   - 为 `hart4_erfl.rs` `refill_pg_ring` 与 `hart2_etxf.rs` `refresh_tx_didx` 统一加上 `(raw_didx & 0xFFFF) >= size` 异常值拦截；确保 `hart2_etxf.rs` `td_mode=2` 也强制走 uncached 别名读 TDMA 描述符（防 `id 9/10` 物理地址污染）。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 单测 → cargo test -p npu-eagle-wifi + build_dual_mode.sh + check_npu_gates.py --strict-wave3-hot + llvm-objdump 栈帧验证 → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent4-eagle-wifi-datapath.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## Prompt 5 · Wave 5 Fix Agent 5：`an7581-npu-hal`、`npu-hal-iface`、`npu-firmware`（TCB Soundness / 沙箱 / 8-Hart 并发）

```text
你是 Wave 5 Fix Agent 5（`an7581-npu-hal` + `npu-hal-iface` + `npu-firmware` TCB 与固件核心清零主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent5-hal-firmware-tcb-boot/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件：
  - `crates/an7581-npu-hal/`（`src/lib.rs`, `asm/hot_kernels.S`, `tests/asm_equiv.rs`）
  - `crates/npu-hal-iface/src/lib.rs`
  - `crates/npu-firmware/`（`Cargo.toml`, `link.ld`, `asm/`, `src/{main.rs, boot.rs, op_sandbox.rs}`）

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P1] TCB `an7581-npu-hal` 安全封装 Soundness 修复（Auditor 4 P1-2 / Auditor 5 P1-9）**：
   - 修复 `UncachedDmaSlice::doorbell` 任意 MMIO 写漏洞：改为 `unsafe fn` 或绑定至构造时已验证的白名单 HIF/Doorbell 寄存器句柄并校验 4B 对齐；
   - 收紧 `UncachedDmaSlice::try_new` 与 `CachedDmaSlot::try_new` 合法窗口，显式排除 NPU 私有区（`[0x8400_0000, __stack7)`、`.dram_bss` `0x841B_0000..0x8420_0000` 及其 `0x44xx_xxxx` 别名）防止 safe 调用触发 `0xFC2` 破坏当前栈帧或固件；
   - 在 `asm_equiv.rs` 顶部修正注释，诚实注明宿主机 `cargo test` 下测试的是 Rust 参考模型与接口，真机汇编需 RV32IMC 目标/QEMU 验证（Auditor 6 P0-2）。
2. **[P0] `op_sandbox.rs` / `op_entry.S` / `boot.rs` 沙箱与 Trap 加固（Auditor 4 P2-2, P2-3 / Auditor 5 P0-2）**：
   - `op_sandbox.rs`：进入沙箱前保存当前 PLIC 使能掩码，退出时显式恢复 `OP_PLIC_SRC_MBOX`（14），防止单次运行后 MBOX 中断永久失能；
   - `op_entry.S`：在 `op_trap_vector` abort 返回 `mret` 前清除 `mstatus.MPIE`（`li t0, 0x80; csrc mstatus, t0`），消灭 `op_abort_leave` 1 指令中断重入窗口；
   - `boot.rs` & `op_sandbox.rs`：`npu_trap_dispatch` 与 `decide_op_trap` 优先判断 `(mcause & 0x8000_0000) != 0` 异步中断，禁止非 MEI 异步中断落入同步指令步进。
3. **[P1] `main.rs` 8-Hart 并发、L1 SER 静默前置、Hart 0 控制面接线与 `dma_copy` 超时（Auditor 3 P1-1..3, P1-7, P2-1, P2-3 / Auditor 4 P2-1, P2-4）**：
   - `wait_wifi_harts_quiescent()` 返回 `bool`；超时未静默时严禁覆写 `(*cluster).wifi.inner` 与恢复 `WIFI_ACTIVE=1`，记录故障并上报 W3；
   - 在 `rro_tbl_gen` 更新分支前，若 `wifi_is_active()` 为真，先静默 Hart 1（`set_wifi_active(false)` + `wait_wifi_harts_quiescent()`），`copy_words_8w` + `fence_rw()` 后再恢复；
   - 配合 Agent 3 的 `reinit_gen`（若本路尚无 `reinit_gen` 字段，在 `REPORT.md` 写明合拢联动表），确保纯暂停恢复不误调 `reset_states()`；
   - 解耦 `mbox_idx` 与 `hart_id`：`DynHartHal` 恒传真实 `hart_id: 0`，`mbox_isr` 使用显式 `mbox_idx` 参数；
   - 在 `run_hart0()` 接入 `w3.sync_mib30_v2(&hal)`、`emlsr.scan_tick(&hal, &mut w3)`、真实 `tlm.summary_totals()` 传入 `hart0_poll_with_tlm`，并在 `run_hart6` / `run_hart5/7` 接入新 `tunnel` / `tr471`（保持 `npu-firmware` 编译与 `main.rs` 可测逻辑整洁）；
   - 为 `an7581-npu-hal` 与 `main.rs` 的 `dma_copy` 增加 `4096` 次有界超时与 `0xFFFF_FFFF` 防护；
   - 压缩 `HotEagleWifiHooks::ec3l_poll_txdone_body` 栈帧（`176 B -> <= 128 B`），且保持 `an7581-npu-hal` `LOC <= 600`、`unsafe <= 38`、`asm <= 148`。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 单测（恢复并跑通 boot/op_sandbox 宿主机测试）→ cargo test --workspace --exclude npu-firmware + build_dual_mode.sh + check_npu_gates.py --strict-wave3-hot + llvm-objdump → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent5-hal-firmware-tcb-boot.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## Prompt 6 · Wave 5 Fix Agent 6：`ci/`、`scripts/`、`n1-sim-tests`、`n23-sim-tests`（门禁防绕过 + 硅片仿真保真度）

```text
你是 Wave 5 Fix Agent 6（`ci/` + `scripts/` + `n1-sim-tests` + `n23-sim-tests` 门禁诚实度与仿真保真度主程）。请严格遵守隔离纪律与 DSH 审查要求，全程使用中文汇报。

### 1. 工作目录与禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-fix-agent6-gates-sim-qemu-tests/`
- 严禁修改主仓、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。将 `zeroos-npu-rs/`（不含 `target/`）复制到 `ws/` 修改验证。
- 严格归属文件：
  - `ci/`（`check_npu_gates.py`, `test_check_npu_gates.py`, `m5-abi-check/` 等）
  - `scripts/build_dual_mode.sh`
  - `crates/n1-sim-tests/`、`crates/n23-sim-tests/`

### 2. 必须全部修复的 Wave 5 审查缺陷
1. **[P0/P1] 堵死 `ci/check_npu_gates.py` 全部门禁漏洞（Auditor 4 P2-4 / Auditor 6 P0-1, P1-2, P2-2）**：
   - **传递热路径栈帧与代码量门禁**：`audit_hot_path_frames()` 必须沿热路径传递调用图检查全部非冷路径可达被调函数（含 `.text.hart3`），在 `--strict-wave3-hot` 下报告全传递闭包内超 `128 B` 的函数及传递总大小；注意在当前未合拢 Agent 4/5 的局部 `ws/` 中，先以 `test_check_npu_gates.py` 单测全面验证新逻辑（如新规则会报告现存 `192/176/160/144 B`，在 `REPORT.md` 标明合拢后须清零，默认门禁或新增 `--strict-wave5-cg` 标志保持 `ws/` 可通过）；
   - **全局栈帧正则漏洞**：动态栈检测正则补充 `add sp, sp, reg`，并按函数累加多条 prologue `addi sp, sp, -X`；
   - **陈旧 ELF 检查**：校验 `dist/*/npu-firmware.elf` 的 mtime 不早于 `crates/` 源码及 `link.ld`；
   - **`npu-firmware` TCB 阈值**：为 `npu-firmware` 增加 `unsafe` 与 `.S` LOC 硬性上限（基于实测 65 unsafe / 332 gate-LOC 设合理防膨胀上限如 `<= 70` / `<= 360`）；
   - **门禁单测无副作用**：修复 `ci/test_check_npu_gates.py`（使用临时输出目录或 mock 路径），严禁跑单测时污染覆写 `dist/`！
2. **[P1] `SimBus` / `SimBusHal` 硅片保真度升级（Auditor 6 P1-1, P1-3）**：
   - 在 `n1-sim-tests::SimBus` 增加：**D-Cache 脏/有效行状态跟踪器**（可选/测试启用：写 cached 地址未 `0xFC0` 刷回或读 DMA 未 `0xFC2` 失效时报错）与 **`HW_MUTEX` `hart % 4` 端口归属与 `id < 32` 越界拒绝**；
   - 取消 `chaos_n1.rs:240-242` (`#A1-01`) 与 `chaos_wave3.rs:409-412` (`#A5-02`) 的绕过注释：若 Agent 4/1 尚未合入当前 `ws/`，请在 `ws/` 中新增对应严格回归测试或准备好零绕过补丁（并把跨路同步清单写入 `REPORT.md`）。
3. **[P1] `cycle_model.rs` 诚实度修复（Auditor 6 P1-4）**：
   - 修复死指标 `taken_branches`（在分支跳转处真实递增并测试），在 `CycleSimHal` 覆写 `dcache_wb_inv_line_0xfc0`（计真实 `50+` 周期写回而非退化为 12 周期 fence）；
   - 新增一档**全特性真实负载基准**（开启 ECN/L4S + 多段/Host 队列），与极简下界基准并列输出并清晰标注适用范围，不再用下界冒充硅片满载极限。
4. **[P2] `m5-abi-check` 覆盖扩展与 `n23-sim-tests` 同步准备（Auditor 6 P2-1, P0-4）**：
   - 扩展 `mt7996_npu_abi_check.c` 覆盖更多 `WLAN_FUNC_SET_*`/`GET_*` 与 `npu-abi-spec` 头文件一致性；
   - 准备 `n23-sim-tests` 对齐 `ClankerNPU` FastTable / Tunnel / TLM Layout 1 的兼容/迁移验证（并与 Fix Agent 2 报告里的精确行号交叉核对）。

### 3. 收敛与交付
执行 **2~4 轮** `修复 + 测试 → cargo test --workspace --exclude npu-firmware + python3 -m unittest ci/test_check_npu_gates.py + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查` 直到 **0 P0/P1 且 PASS**。
交付：`PATCHES/wave5-fix-agent6-gates-sim-qemu-tests.patch`、`AUDIT-LOG.md`、`BENCH-AND-GATES.md`、`REPORT.md`。
```

---

## 派发与回收方式
1. 分别将 **Prompt 1 ~ Prompt 6** 发给 6 个新开的 Gemini 网页会话（Neon 任务模式 + @DSH MCP Server）。
2. 6 路全部完工并经 DSH Subagent 终审 PASS 后，把每路的工作目录、`REPORT.md` 路径与审查结论发回给我，我来完成 **Wave 5 六路合拢与全量门禁验收**，随后再为你生成 **Wave 6 全量终极复审提示词**。
