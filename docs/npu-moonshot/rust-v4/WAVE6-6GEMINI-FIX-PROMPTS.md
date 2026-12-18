# XR1710G `ZeroOS-NPU-rs` Wave 6 六路去重修复派发包

> **Wave 6 六路全量审查汇总与去重基线（2026-12-17）**：
> - 主仓路径（只读参考）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
> - 原始汇报：Agent 1 (`P0=2/P1=4/P2=5 FAIL`)、Agent 2 (`P0=0/P1=2/P2=5 CONDITIONAL`)、Agent 3 (`P0=2/P1=1/P2=3 FAIL`)、Agent 4 (`P0=1/P1=5/P2=5 FAIL`)、Agent 5 (`P0=2/P1=4/P2=6 FAIL`)、Agent 6 (`P0=0/P1=4/P2=8 CONDITIONAL`)；合计 `P0=7 / P1=20 / P2=32`。
> - **去重后实锤缺陷清单**：**4 项去重 P0 + 13 项去重 P1 + 核心 P2 工程加固**：
>   - **去重 P0**：
>     1. **AOT RV32IMC 静态验证器 Fail-Open 逃逸**（Agent 1 P0-2 / Agent 3 P0-1 / Agent 5 P0-1）
>     2. **AOT 校验后写回共享 DRAM `OP_SLOT_BASE` TOCTOU**（Agent 3 P0-2 / Agent 5 P0-1）
>     3. **TR-471 生产路径调空桩 `Tr471Engine::poll`**（Agent 1 P0-1）
>     4. **`MboxHw` Payload 读写绕过 NPU 私有 DRAM 保护与别名边界回绕**（Agent 5 P0-2）
>     *(注：Agent 4 将热闭包 `18,072 B > 6,144 B` 列为性能 P0，本轮由 Agent 3 + Agent 4 + Agent 5 协同压低至目标)*
>   - **去重 P1**：
>     1. W3 看门狗 `record_hart_beat` 预消费 `last_beat` 误标 `Suspect` 且 `stall_mask` 粘滞（Agent 1 P1-1）
>     2. 跨核并发 `&TlmRing`/`&mut TlmRing` 别名 UB 与 RV32 64-bit 撕裂读（Agent 1 P1-2 / Agent 3 P1-1 / Agent 2 P2-1）
>     3. HostAdaptor `dma_copy` 忽略失败返回值 & payload `align=4` 过严（Agent 1 P1-3 / Agent 2 P2-2 / Agent 5 P2-1）
>     4. 生产 `main.rs` 漏接 Bridge L4S（Agent 2 P1-01）与非 Hart 6 TLM 采样（Agent 1 P1-4）
>     5. 私有 DRAM 排除下界不一致，`FT_CMD_WIN` (`0x0414_0000..0x0418_0000`) 暴露给 PPE/HostAdpt/TR-471（Agent 2 P1-02 / Agent 5 P1-4）
>     6. `hart2_etxf::dispatch_tdma_frame` `pkt_buf` 缺 DMA 白名单（Agent 5 P1-3）
>     7. L1 SER `DONE_BIT` 早于 Quiesce 发回 & `handle_set_desc` 缺活跃态拒绝（Agent 5 P1-1）
>     8. `npu_hw_mutex_lock` 关中断死等无超时与 `0xFFFF_FFFF` 防护（Agent 5 P1-2）
>     9. `CLUSTER_INIT_TEMPLATE` 占 `.rodata` `68,600 B` 挤占 `__stack7` 仅余 `2,736 B`（Agent 6 F-02 / Agent 1 P2-1 / Agent 3 P2-1）
>     10. 热路径传递闭包 `18,072 B` 瘦身（Agent 4 P0-1 & P1-1..5：`CLUSTER_STORAGE` 只读本地化、ECN 拥塞前置+透传 `IpHeaderLoc`、TXDONE 4→1 合并+去 `IntoIter::next`、NDBG 严格每 64 次摊销、`EAGLE_TXQ(10)` 批量提交）
>     11. `ci/check_npu_gates.py` 漏检 `lw sp`/`csrrw sp`、误报 `_start` `1,972 B`、缺 `DP_Arena` 余量下限与调用链总栈深（Agent 6 F-05, F-02）
>     12. `SimBus` D-Cache 审计默认关闭且 `0xFC2` 丢脏行静默放行（Agent 6 F-03）
>     13. `CycleSimBus` 人为 `0xFC0` 循环失真、单 D-Cache 及未计入 `CLUSTER_STORAGE`（Agent 6 F-07 / Agent 4 P1-1）

---

## 0. 全局铁律与跨 Agent 合拢契约（每路必守）

### 0.1 隔离边界与只读红线
- **严禁直接修改 `/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/` 主仓任何文件**；
- **严禁执行 `git add / commit / checkout / reset`**；
- **严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash**；
- 每路必须在各自独立目录 `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent<N>-<slug>/` 中拷贝/软链主仓开展工作，且**只允许修改本路“专属文件清单”中的文件**；
- 交付物必须包含：
  1. `PATCHES/wave6-fix-agent<N>-<slug>.patch`（仅覆盖专属文件，与主仓 `zeroos-npu-rs/` 做 `diff -ruN` 或隔离 git diff）；
  2. `REPORT.md`（修复明细、命令实测数据、DSH Subagent 审查闭环记录、**跨 Agent 合拢交接清单**）。
- **强制 DSH Subagent 独立审查**：每路完成修复与测试后，**必须**调用 `dsh-subagent`（`reasoningEffort: "max"`）审查本路 patch 与 `REPORT.md`，所有 Blocker/Major 全部修复复测至终审 **PASS** 后才能交差。
- **不变量红线**：`#![forbid(unsafe_code)]` 14/14 安全 Crate 不得破戒；`RV32A = 0`；`panic/fmt = 0`；`hot_div/rem = 0`；`cg_max <= 128 B`；TCB 预算（`an7581-npu-hal: LOC<=600, unsafe<=38, asm<=148`；`npu-firmware: unsafe<=70, boot_asm_loc<=360`）。

### 0.2 零冲突文件归属矩阵与跨 Agent 接口契约

| Agent | 专属工作目录 | 专属修改文件（互不重叠） |
|---|---|---|
| **Agent 1** | `work-parallel/wave6-fix-agent1-sandbox-w3-tlm-runtime/` | `crates/npu-supervisor/src/{operator.rs, w3.rs, tlm.rs}`, `crates/npu-runtime/src/lib.rs` |
| **Agent 2** | `work-parallel/wave6-fix-agent2-mbox-init-ppe-tr471/` | `crates/npu-mbox-abi/src/lib.rs`, `crates/npu-mbox-sram/src/mbox_hw.rs`, `crates/npu-wifi-init/src/handlers_set.rs`, `crates/npu-ppe-bridge/src/{ppe.rs, hostadpt.rs, tdma.rs}`, `crates/npu-tunnel-acl/src/tr471.rs` |
| **Agent 3** | `work-parallel/wave6-fix-agent3-eagle-dp-aqm-hotcg/` | `crates/npu-eagle-wifi/src/{hart1_erxd.rs, hart2_etxf.rs, hart3_ec3l.rs, hart4_erfl.rs, gate.rs, lib.rs}`, `crates/npu-qos-aqm/src/{sta_q.rs, ecn.rs, l4s.rs}` |
| **Agent 4** | `work-parallel/wave6-fix-agent4-hal-tcb-asm/` | `crates/an7581-npu-hal/src/lib.rs`, `crates/an7581-npu-hal/asm/hot_kernels.S`, `crates/an7581-npu-hal/tests/asm_equiv.rs` |
| **Agent 5** | `work-parallel/wave6-fix-agent5-firmware-dram-quiesce-wiring/` | `crates/npu-firmware/src/{main.rs, boot.rs, op_sandbox.rs}`, `crates/npu-firmware/link.ld`, `crates/npu-firmware/asm/{crt0_boot.S, op_entry.S}` |
| **Agent 6** | `work-parallel/wave6-fix-agent6-gates-sim-cycle-ci/` | `ci/check_npu_gates.py`, `ci/test_check_npu_gates.py`, `scripts/verify_all.sh`, `crates/n1-sim-tests/src/{lib.rs, chaos_n1.rs, cycle_model.rs}`, `crates/n23-sim-tests/src/{lib.rs, chaos_wave3.rs}` |

> **跨 Agent 契约（合拢时严丝合缝）**：
> 1. **AOT 私有执行槽基址**（Agent 1 & Agent 5）：`OP_EXEC_PRIVATE_BASE: u32 = 0x841D_0000`（4 × 32 KiB = `0x841D_0000..0x841F_0000`，uncached `0x441D_0000..0x441F_0000`）。`link.ld` 断言 `.dram_bss` 结束于 `<= 0x841D_0000`。
> 2. **TLM 无别名快照接口**（Agent 1 & Agent 5）：`TlmRing::read_summary_from_uncached_ctl<H: MmioOps>(hal: &H) -> TlmSummary`（直接按 `TLM_CTL_BASE 0x441A_B400` 奇偶 `agg_epoch` seqlock 读取）。
> 3. **NPU 私有 DRAM 下界**（Agent 2 & Agent 3）：统一为 `0x0414_0000..0x0420_0000`（含 `FT_CMD_WIN` `0x0414_0000..0x0418_0000`）。
> 4. **TR-471 发送入口**（Agent 1 & Agent 5）：统一调用 `tr471.poll_bridge_egress(hal)`。

---

## Prompt 1 · Wave 6 Fix Agent 1（AOT 沙箱防逃逸 / TOCTOU / W3 / TLM / Runtime）

```text
你是 Wave 6 Fix Agent 1，负责修复 `npu-supervisor` 与 `npu-runtime` 的 P0/P1 缺陷。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent1-sandbox-w3-tlm-runtime/`（复制主仓到此目录后再修改）
- **唯一允许修改的文件**：
  - `crates/npu-supervisor/src/operator.rs`
  - `crates/npu-supervisor/src/w3.rs`
  - `crates/npu-supervisor/src/tlm.rs`
  - `crates/npu-runtime/src/lib.rs`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P0] 彻底封堵 `operator.rs` `verify_rv32imc_staged` Fail-Open 沙箱逃逸**：
   - 将访存校验改为严格 **fail-closed 指针来源模型**：初始化 `a0`（`OP_CTX`）与 `sp`（`OP_SANDBOX_STACK`）为显式受控区域标识（不可被算术混叠），禁止将 `reg_const` / 来源状态为 `None`（含经过分支清空 `clear_reg_consts` 或 `LOAD` 指令后的寄存器）用于任何 `LOAD`/`STORE`/`c.lw`/`c.sw`/`c.lwsp`/`c.swsp`；
   - 仅允许经编译期静态证明完全落在 `OP_CTX` 或 `OP_SANDBOX_STACK` 有效范围（且绝不触及 `OP_SAVE` `0x3E90_4300..`）内的常量偏移访存；
   - 补充 2 条负面回归单测：构造 Wave 6 实锤 5 指令逃逸序列（`lui x6, 0x42000` + `beq x0, x0, +4` + `slli x5, x6, 1` + `sw x0, 0(x5)` + `ret`）与 `sw t0, 0x204(a0)` 覆写 `OP_SAVE.ra` 序列，断言均被明确拒绝。
2. **[P0] 消除 `operator.rs` 验证后写回共享 DRAM `OP_SLOT_BASE` 的 TOCTOU**：
   - 定义 `pub const OP_EXEC_PRIVATE_BASE: u32 = 0x841D_0000;`（4 × 32 KiB = `0x841D_0000..0x841F_0000`，uncached `0x441D_0000 + slot * 0x8000`）。
   - `load_and_verify_opa2_slot` 校验通过 `self.staging` 后，禁止写回共享 `OP_SLOT_BASE`（`0x4418_xxxx`），改为写入 `0x441D_0000 + slot * 0x8000`（并维护 cache/I-Cache 一致性 `dcache_wb_inv` + `fence.i` 接口调用）；`poll_tick` 从 `OP_EXEC_PRIVATE_BASE + slot * 0x8000 + entry_offset` 跳转执行。新增单测验证校验后篡改共享 `OP_SLOT_BASE` 不影响私有执行槽指令。
3. **[P1] 修复 `w3.rs` 与 `npu-runtime/src/lib.rs` 心跳预消费与 `W3_MAGIC` 头写**：
   - 分离 `record_hart_beat` 与 `hart0_poll_with_tlm` 对 `last_beat` 的重复消费，确保健康 Hart 1..7 不会每 50ms 被误标 `Suspect(miss=1)`，且一旦触发 `stall_mask` 后恢复能正确清除 `stall_mask`；
   - 将 `W3Supervisor::init()` 改为先写版本/大小/标志并 `fence_rw()`，最后写入 `W3_MAGIC`；补齐 `stall_mask` 置位后恢复清零的单测。
4. **[P1] 修复 `tlm.rs` 跨核并发 `&`/`&mut` UB 与 RV32 64-bit 撕裂读**：
   - 新增 `TlmRing::read_summary_from_uncached_ctl<H: MmioOps>(hal: &H) -> TlmSummary`（或等价名字），通过 `TLM_CTL_BASE (0x441A_B400)` 的奇偶 `agg_epoch` seqlock 协议无别名读取聚合计数器；若 `tlm_sample` 在 Hart 0/1/5/7 使用，需保证无跨核 `&`/`&mut` 别名竞争。
5. **[P0] 修复 `npu-runtime/src/lib.rs:306` TR-471 空桩调用**：
   - 将 `self.tr471.poll(hal)` 替换为 `self.tr471.poll_bridge_egress(hal)`。

### 3. 门禁测试与 DSH Subagent 审查
- 在隔离目录运行：`cargo test -p npu-supervisor -p npu-runtime -p n23-sim-tests`（确保全部通过、0 警告、不违反 `#![forbid(unsafe_code)]`）。
- 必须调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查你的修改至 **PASS**，生成 `PATCHES/wave6-fix-agent1-sandbox-w3-tlm-runtime.patch` 与 `REPORT.md`。
```

---

## Prompt 2 · Wave 6 Fix Agent 2（MboxHw DMA 白名单 / Wi-Fi Init 竞态 / PPE-HostAdpt-TR471 私有区对齐）

```text
你是 Wave 6 Fix Agent 2，负责修复 `npu-mbox-abi`、`npu-mbox-sram`、`npu-wifi-init`、`npu-ppe-bridge` 与 `npu-tunnel-acl` 的 P0/P1/P2 缺陷。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent2-mbox-init-ppe-tr471/`
- **唯一允许修改的文件**：
  - `crates/npu-mbox-abi/src/lib.rs`
  - `crates/npu-mbox-sram/src/mbox_hw.rs`
  - `crates/npu-wifi-init/src/handlers_set.rs`
  - `crates/npu-ppe-bridge/src/{ppe.rs, hostadpt.rs, tdma.rs}`
  - `crates/npu-tunnel-acl/src/tr471.rs`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P0] `mbox_hw.rs` Payload 读写接入全跨度 DMA 白名单**：
   - 在 `MboxHw::read_payload_words` 与 `MboxHw::write_modified_payload_words`（`crates/npu-mbox-sram/src/mbox_hw.rs:331-386`）入口强制调用 `eagle_dma_addr_range_ok(base_ptr, byte_len)`（使用 `checked_mul` 计算 `words * 4`），拒绝一切落入 `< 0x4000_0000`、NPU 私有 DRAM（含 `0x0400_0000..0x0404_0000` 与 `0x0414_0000..0x0420_0000`）或跨越 `0x4000_0000` 别名边界回绕的 `MBQ_CTRL0` 地址，返回明确错误。新增恶意 `MBQ_CTRL0` 指向 `0x8400_0000` / `0x8418_0000` 的回归拒接单测。
2. **[P2] 对齐 `WifiHwDispatcher` 与 `eagle_gate_addr_ok` 边界契约**：
   - `crates/npu-mbox-sram/src/mbox_hw.rs:222-237`：`WaitTxBufSpaceHwBase` 与 `WaitRxRingForTxdoneHwBase` 升级为 `eagle_dma_addr_range_ok(arg0, span)` 完整 span 校验；
   - `crates/npu-mbox-abi/src/lib.rs:101-111`：`eagle_gate_addr_ok` 改为 `addr.checked_add(0x10).map_or(false, |end| end <= hi)` 以覆盖 `DIDX`（`addr + 0xC`）。
3. **[P1] `handlers_set.rs` 活跃态保护、规范化与 RRO `fence_rw()`**：
   - `handle_set_desc`（`416-518` 行）补齐活跃态拒绝保护（`if !self.hw_stopped && self.init_done` 时拒绝热改环描述符）；
   - `sub_id=8`（`936-942` 行）对 `msdu_pg_pages_base` 统一按 `to_dma_phys` 规范化；
   - `784-791` 行清零 `0x2000` 项 `rro_addr_elem` 后补 `hal.fence_rw()`（为 `handle_set` 增加 `CacheOps` 或 `FenceOps` 约束，注意保持 `n23-sim-tests` / `npu-firmware` 兼容性并在 `REPORT.md` 交接清单说明 trait 变更）。
4. **[P1] 统一排除 `FT_CMD_WIN` (`0x0414_0000..0x0420_0000`) 与 HostAdaptor 白名单**：
   - 将 `ppe.rs:850`、`hostadpt.rs:39`、`tr471.rs:71` 的 NPU 私有 DRAM 排除下界统一对齐为 `0x0414_0000`（引用 `npu-sram` 常量或定义统一常量，覆盖 `FT_CMD_WIN`）；
   - 为 `HostAdaptor::try_init`（`hostadpt.rs:87-103`）补全 OUT 环（`512 * 24`）与 IN 环（`sz * 208`）DMA 白名单校验。
5. **[P2] `0xFFFF_FFFF` 总线错误防护**：
   - `ppe.rs:819-829, 888-908` `ppe_tbl_cmd` 与 `tdma.rs:38-66` `bridge_dma_copy` 显式判别 `val == 0xFFFF_FFFF` 并返回 `Err`。

### 3. 门禁测试与 DSH Subagent 审查
- 运行：`cargo test -p npu-mbox-abi -p npu-mbox-sram -p npu-mbox-sram --features rv32-verify -p npu-wifi-init -p npu-ppe-bridge -p npu-tunnel-acl`。
- 调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查至 **PASS**，产出 `PATCHES/wave6-fix-agent2-mbox-init-ppe-tr471.patch` 与 `REPORT.md`（写明任何签名变化供合拢）。
```

---

## Prompt 3 · Wave 6 Fix Agent 3（Eagle 数据面 DMA 白名单 / 错误处理 / ECN 与热闭包瘦身）

```text
你是 Wave 6 Fix Agent 3，负责修复 `npu-eagle-wifi` 与 `npu-qos-aqm` 的 P1/P2 安全、正确性缺陷，并协同压低 H1–H4 热路径传递闭包体积（目标协同主链降到 `<= 6,144 B` 门禁线以内）。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent3-eagle-dp-aqm-hotcg/`
- **唯一允许修改的文件**：
  - `crates/npu-eagle-wifi/src/{hart1_erxd.rs, hart2_etxf.rs, hart3_ec3l.rs, hart4_erfl.rs, gate.rs, lib.rs}`
  - `crates/npu-qos-aqm/src/{sta_q.rs, ecn.rs, l4s.rs}`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P1] `hart3_ec3l.rs` DMA 返回值检查、`align=1`、白名单与 `wmb()`**：
   - `819, 952, 1048` 行三处 `hal.dma_copy(...)` 严禁 `let _ =`：失败时回滚描述符提交/回收已分配 TX token、递增超时计数并返回错误，绝不发布脏描述符；
   - `780, 796, 947, 1026` 行 payload 地址校验对齐参数放宽为 `align = 1`（描述符仍保持 `align = 4`）；
   - `931-933` 行两次 `dma_idx_reg` 写入间补 `hal.wmb()`；
   - `185-221`（`try_init_hostadpt`）与 `558-568`（fallback TXDONE 报告）接入 `gate_dma_range_ok`（排除 `0x0414_0000..0x0420_0000`）。
2. **[P1] `hart2_etxf.rs` `pkt_buf` DMA 白名单**：
   - `693-707, 736-745` 行在调用 `sta_q.check_enqueue_with_ctl`（含 ECN 写回）前，对 `pkt_buf` 执行 `gate_dma_range_ok`（至少覆盖以太/IP 头跨度，失败丢弃并记 `dma_addr_rejects`）。
3. **[P2] `hart1_erxd.rs` 页池泄漏与 legacy 校验**：
   - `805-844` 行 `process_rro_v3_cmd` 在预算耗尽、页跳数超限或 gate 拒绝等异常中止分支，安全回收已归属 SW 的 `msdu_pg_pool` 页；
   - `594-616` 行 legacy `poll_batch` 补全 `elem_base`/`elem_addr` 白名单校验。
4. **[P1] `npu-qos-aqm`（`sta_q.rs`, `ecn.rs`, `l4s.rs`）优化与 uncached 约束**：
   - `sta_q.rs:378-423` 先基于 `above`/`l4s_step_hit`/概率判断是否可能标记 ECN，仅在可能标记时才调用 `classify_ecn`；
   - `ecn.rs` 将 `classify_ecn` 解析得到的 `IpHeaderLoc` 透传给 `try_mark_ce`，消除二次解析与 `locate_ip_header` 双份内联（压缩 `check_enqueue_active` 与 `try_mark_ce` 体积）；
   - `l4s.rs:223-231` 与 `ecn.rs:123, 141` 在读写报文头前强制将 DRAM `pkt_addr` 规范化为 uncached 别名（`to_uncached_addr`）。
5. **[P0/P1] H1–H4 热路径传递闭包极限瘦身（严守 `cg_max <= 128 B`）**：
   - **H3 (`hart3_ec3l.rs`)**：将 4 份重复 TXDONE 解析循环（`report_has_host_tok`、`buffered`、`large`、`no_host`）合并为单一参数化实现；用下标循环消除 `IntoIter<u16, 2>::next` 外联；将冷初始化（`try_init_hostadpt`）标注 `#[cold]`/`#[inline(never)]` 供主循环冷启动调用，压低 `poll_hart3` 闭包；
   - **H4 (`hart4_erfl.rs`)**：删除 `204-205, 218-219` 等处因 `ring_write_cidx` 已自带 `fence_rw()` 而冗余的调用方 `fence_rw()`；
   - **H1 (`hart1_erxd.rs`)**：在 `process_rro_v3_cmd` 引入批量提交 `EAGLE_TXQ(10)` 机制（最多 8 帧取锁一次，保持 `mseg[1]` 原子预留与 `owner` 尾写顺序），并精简热闭包内冷分支与 `memset` 调用；
   - **检查 RV32**：修改后运行 `bash scripts/build_dual_mode.sh`（在你的隔离目录内）+ `python3 ci/check_npu_gates.py --strict-wave3-hot` 并观察 `--strict-wave5-cg` 闭包降幅。

### 3. 门禁测试与 DSH Subagent 审查
- 运行：`cargo test -p npu-eagle-wifi -p npu-qos-aqm -p n1-sim-tests` 及隔离目录门禁验证。
- 调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查至 **PASS**，产出 `PATCHES/wave6-fix-agent3-eagle-dp-aqm-hotcg.patch` 与 `REPORT.md`。
```

---

## Prompt 4 · Wave 6 Fix Agent 4（HAL `npu_hw_mutex_lock` 防死锁与 `.text.hot.asm` 清理）

```text
你是 Wave 6 Fix Agent 4，负责修复 `an7581-npu-hal` 的 P1/P2 缺陷并严守 TCB 预算。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent4-hal-tcb-asm/`
- **唯一允许修改的文件**：
  - `crates/an7581-npu-hal/src/lib.rs`
  - `crates/an7581-npu-hal/asm/hot_kernels.S`
  - `crates/an7581-npu-hal/tests/asm_equiv.rs`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P1] `npu_hw_mutex_lock` 增加有界超时与 `0xFFFF_FFFF` 总线错误检测**：
   - 修改 `crates/an7581-npu-hal/asm/hot_kernels.S:8-28`（及 `src/lib.rs:82-87`）：在 `csrrci` 关中断自旋获取 HW Mutex 时增加有界自旋计数器上限（例如 `65536` 次）及 `t6 == 0xFFFF_FFFF`（`-1`）总线错误快速退出；
   - 超时或读到 `0xFFFF_FFFF` 时立即恢复 `mstatus`（保持中断状态不被破坏）并返回失败/状态码（若保持 `try_lock` 或 `lock -> Result/bool` 签名，需在 `REPORT.md` 明确说明是否向后兼容或提供 `try_lock_bounded` 包装，确保不破坏现有 `HwMutexOps` 调用方）；
   - 注意不引入 `div/rem`、不引入 RV32A、保持极小指令数。
2. **[P2] 清理 `.text.hot.asm` 中 4 个热路径 0 调用函数（184 B）**：
   - 将 `hot_kernels.S:88-147` 中的 `npu_dcache_inv_range_0xfc2`、`npu_dcache_wb_inv_range_0xfc0`、`npu_desc_copy_8w`、`npu_desc_zero_8w` 从 `.section .text.hot.asm` 移至 `.section .text.asm`（`.text.hot.asm` 仅保留实际热调用的 `npu_hw_mutex_lock` 与 `npu_hw_mutex_unlock`）。
3. **TCB 红线与等价测试同步**：
   - 必须保证 `an7581-npu-hal`：`LOC <= 600`、`unsafe <= 38`、`asm_microkernel_loc <= 148`！
   - 同步更新 `crates/an7581-npu-hal/tests/asm_equiv.rs`，新增 `0xFFFF_FFFF` 与超时退出的参考模型验证。

### 3. 门禁测试与 DSH Subagent 审查
- 运行：`cargo test -p an7581-npu-hal` 及隔离目录 `python3 ci/check_npu_gates.py --strict-wave3-hot`。
- 调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查至 **PASS**，产出 `PATCHES/wave6-fix-agent4-hal-tcb-asm.patch` 与 `REPORT.md`。
```

---

## Prompt 5 · Wave 6 Fix Agent 5（`npu-firmware` DRAM 释放 68 KiB / Quiesce 竞态 / TR-471 / L4S / 性能接线）

```text
你是 Wave 6 Fix Agent 5，负责修复 `npu-firmware` 的 P0/P1/P2 缺陷与 `DP_Arena` 余量悬崖。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent5-firmware-dram-quiesce-wiring/`
- **唯一允许修改的文件**：
  - `crates/npu-firmware/src/{main.rs, boot.rs, op_sandbox.rs}`
  - `crates/npu-firmware/link.ld`
  - `crates/npu-firmware/asm/{crt0_boot.S, op_entry.S}`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P1/P2] 废除 `CLUSTER_INIT_TEMPLATE` 释放 `68,600 B` `.rodata` + `link.ld` 栈/私有执行区规范化**：
   - 移除 `main.rs:788` 的 `CLUSTER_INIT_TEMPLATE`（99.58% 为 0）；改为启动时用 `desc_zero_8w_ptr`（或等价 uncached 清零 + `dcache_wb_inv_range_0xfc0`）就地清零 `CLUSTER_STORAGE`，然后仅初始化约 291 B 的非零字段（版本号、魔数、gen 等），直接把 `nputx1` 的 `DP_Arena` headroom 从 `2,736 B` 释放至 **`~71 KiB`**！
   - 在 `link.ld` 中：将 `.stack` 段从 0 字节修正为实际占用 `0x20000`；在 `.dram_bss` 之后、`0x841D_0000..0x841F_0000` 保留 4 × 32 KiB 私有 AOT 执行槽 `OP_EXEC_PRIVATE_BASE = 0x841D_0000` 并加 `ASSERT(__dram_bss_end <= 0x841D_0000)`；确保 `nputx1` 与 `nputx0` 构建全通过。
2. **[P0] 接线 TR-471 真实硬件发送**：
   - `main.rs:1605` 将 `(*rt).tr471.poll(&hal)` 替换为 `(*rt).tr471.poll_bridge_egress(&hal)`。
3. **[P1] 修复 L1 SER `sub_id=4/6` Quiesce 时序竞态**：
   - `main.rs:966-983`：对 `sub_id=4`/`sub_id=6`，必须在回写邮箱 `DONE_BIT` **之前**先执行 `set_wifi_active(false)` 并等待 `wait_wifi_harts_quiescent(hal)` 成功，确认全部数据面 Hart 退出活跃访问后再清空池/状态并写回 `DONE_BIT`；若 quiesce 超时则返回错误状态而非静默成功。
4. **[P1] 修复 W3 心跳预消费与 `rt.tlm` 跨核别名 UB，接入 L4S 与按批 TLM 采样**：
   - `main.rs:1117-1137`：移除 `hart0_poll_with_tlm` 前对 `w3.record_hart_beat` 的重复预消费；
   - `main.rs:1133`：改为通过 `TLM_CTL_BASE (0x441A_B400)` uncached seqlock 读取聚合计数器（对齐 Agent 1 契约，不构建 `&(*rt).tlm` 与 Hart 6 `&mut (*rt).tlm` 别名）；
   - `main.rs:1440-1459`：在 Hart 5 初始化 `L4sEngine`（`L4S_STATE_BASE = 0x441A_C800`）并按有界预算轮询 Bridge Ch1/2 L4S。
5. **[P0/P2] AOT 沙箱控制流与 `EXT_IRQ_HOOK` 清理**：
   - `op_sandbox.rs` / `op_entry.S`：将 `OP_SAVE` 与 `OP_TRAP_STACK` 迁移/隔离使其不可通过 `a0`（`OP_CTX`）正偏移覆写，并对沙箱入口做边界校验；
   - `boot.rs:236`：移除未使用的 `static mut EXT_IRQ_HOOK` 及 dead code，保持 `op_sandbox.rs` 单上下文假设显式断言。
6. **[P1 热路径性能]** 严格按 `acc_iters >= 64` 摊销 `main.rs:1212,1292,1362,1425` 的 NDBG flush（移除 `work > 0` 即刷分支）；将 `try_init_hostadpt` 从 `cold_hart3_host_queues` 每 poll 路径移出至仅初始化/L1 恢复时触发；在 Hart 1..4 仅本地缓存初始化后只读的 `cfg` 字段，减少热循环 Uncached 读开销。
   - **严守 TCB 预算**：`npu-firmware: unsafe <= 70, boot_asm_loc <= 360`。

### 3. 门禁测试与 DSH Subagent 审查
- 运行：`cargo test -p npu-firmware`、`bash scripts/build_dual_mode.sh`（隔离目录）及 `python3 ci/check_npu_gates.py --strict-wave3-hot`。
- 调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查至 **PASS**，产出 `PATCHES/wave6-fix-agent5-firmware-dram-quiesce-wiring.patch` 与 `REPORT.md`（写明 `__stack7` 与 `DP_Arena` 新余量实测值）。
```

---

## Prompt 6 · Wave 6 Fix Agent 6（CI 门禁补漏 / `SimBus` D-Cache 默认强制 / `CycleSimBus` 校准 / 全矩阵脚本）

```text
你是 Wave 6 Fix Agent 6，负责修复 `ci/` 门禁脚本与 `n1-sim-tests` / `n23-sim-tests` 仿真保真度缺陷。请严格遵守隔离与只读红线，全程使用中文汇报。

### 1. 工作目录与文件边界
- 主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的隔离工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave6-fix-agent6-gates-sim-cycle-ci/`
- **唯一允许修改的文件**：
  - `ci/check_npu_gates.py`
  - `ci/test_check_npu_gates.py`
  - `scripts/verify_all.sh`（新建一键全矩阵验收脚本）
  - `crates/n1-sim-tests/src/{lib.rs, chaos_n1.rs, cycle_model.rs}`
  - `crates/n23-sim-tests/src/{lib.rs, chaos_wave3.rs}`
- **绝对禁令**：严禁修改主仓 `zeroos-npu-rs/`、严禁 git 写操作、严禁修改专属清单外文件、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 修复任务清单
1. **[P1] 修复 `ci/check_npu_gates.py` 栈门禁漏检/误报并新增 `DP_Arena` 余量下限**：
   - 增加 `DP_Arena (0x8404_0000) - __stack7 >= 16,384 B` 硬门禁（在未合并 Agent 5 的孤立测试前可在门禁测试中覆盖该逻辑，并给出阈值常量）；
   - 扩展 `DYN_SP_INSN_RE` 覆盖 `lw sp`、`csrrw sp`、`addi sp, reg, imm`（`reg != sp`）、`andi sp, sp, imm`，并显式维护 `crt0_boot.S`/`op_entry.S` 符号白名单；
   - 排除 `auipc sp` + `addi sp, sp, imm` 地址加载展开导致的 `_start` `1,972 B` 误报，并新增基于 ELF 调用图的跨调用链最坏总栈深审计。
2. **[P2] 修复 `ci/check_npu_gates.py` 其余 5 项门禁漏洞并在 `test_check_npu_gates.py` 补单测**：
   - `audit_transitive_hot_divrem`（514-519 行）统一跳过 `.L*` 局部标签（F-01）；
   - Gate 7 校验 `dist/nputx*/SHA256SUMS` 自洽，并新增 `--verify-openwrt-sync` 选项校验 OpenWrt 打包目录同步（F-04）；
   - `check_elf_freshness` 纳管根 `Cargo.toml`、`Cargo.lock`、`.cargo/config.toml`、`scripts/build_dual_mode.sh`、`tools/abi-codegen/`（F-08）；
   - 修复 `strip_rust_comments_and_strings` 支持 Rust 原始字符串 `r#*"..."#*` 与嵌套 `/* /* */ */` 注释，并在热路径检查 `ebreak`/`unimp`（F-09）；
   - 拆分 `div/rem` 门禁输出为硬件 `divu/remu` 与软件 `soft` 独立计数（P2-3）。
3. **[P1] `n1-sim-tests/src/lib.rs` 默认开启 `SimBus` D-Cache 一致性审计**：
   - 将 `SimBus::enable_dcache_coherency` 设为 `Default` 默认开启（仅保留显式 `disable_dcache_coherency_for_test` 给纯逻辑桩）；
   - 在 `on_dcache_inv`（`0xFC2`）路径遇到 `dirty == true` 脏行时立即记录 `DirtyLineInvalidatedWithoutWriteback` 硬违规并使测试失败；逐一确保现有 33 项 `n1-sim-tests` 在开启审计下全部真实通过。
4. **[P1] `n1-sim-tests/src/cycle_model.rs` 真实校准**：
   - 移除 `cycle_model.rs:1076-1079` 在 `poll_batch` 后人为循环调用 `0xFC0` 凑断言的逻辑，按真实 `hart2_etxf.rs:743` uncached DMA 路径重写断言；
   - 将共享 `dcache_tags` 拆分为 8 核独立数组，校准 `CYC_HW_MUTEX_OP` 至真实指令+MMIO 周期，并新增覆盖 `CLUSTER_STORAGE` uncached (`0x441b_xxxx`) 访问的账本测试用例。
5. **[P2] 清理过期注释、增强 `n23-sim-tests` 互斥锁模型与新增 `scripts/verify_all.sh`**：
   - 清理 `chaos_n1.rs:1046` 与 `chaos_wave3.rs:819` 过期 `#[ignore]` 注释；
   - 在 `n23-sim-tests` 将 `Noop*Guard` 升级为带 `hart % 4` 硬件端口争用检测的仿真互斥锁；
   - 新建 `scripts/verify_all.sh` 一键执行 `cargo test --workspace`、`npu-firmware`、`npu-wifi-hooks --no-default-features --features nputx0`、`npu-mbox-sram --features rv32-verify`、`ci/e2e-wire-tests`、`test_check_npu_gates.py` 与 `check_npu_gates.py --strict-wave3-hot`。

### 3. 门禁测试与 DSH Subagent 审查
- 运行：`python3 -m unittest -v ci/test_check_npu_gates.py`、`cargo test -p n1-sim-tests -p n23-sim-tests`、`bash scripts/verify_all.sh`。
- 调用 `dsh-subagent`（`reasoningEffort: "max"`）独立审查至 **PASS**，产出 `PATCHES/wave6-fix-agent6-gates-sim-cycle-ci.patch` 与 `REPORT.md`。
```
