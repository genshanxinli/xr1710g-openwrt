# XR1710G `ZeroOS-NPU-rs` Wave 4 六路并发精雕与极限打磨派发包

> **基准状态（Wave 3 合拢后主仓基线）**：
> - 主仓路径：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
> - 全工作区测试：**`115 passed, 0 failed`**
> - 双模式门禁：`nputx1 .text.hot = 2,926 B`、`nputx0 .text.hot = 1,380 B`、`RV32A = 0`、`panic/fmt = 0`、`hot_div/rem = 0`、`14/14` 安全 Crate `#![forbid(unsafe_code)]`、TCB `LOC = 641 (<= 650)` / `unsafe = 38 (<= 55)` / `asm_microkernel_loc = 146 (<= 150)`
> - AN7581 周期仿真基线：`H1 ERXD v3.0 = 878.6 cyc/frm`、`H1 ERXD v3.1 = 230.3 cyc/frm`、`H2 ETXF tx1 = 1,554.2 cyc/frm`（DRAM `1,360.0`）、`H3 EC3L = 258.8 cyc/frm`、`H4 ERFL = 952.3 cyc/frm`
>
> **Wave 4 必须清零的未尽项与打磨目标**：
> 1. **清零全部 `--strict-wave3-hot` 栈帧告警**：将 `poll_hart2_etxf_disjoint`（`208 B`）与 `poll_hart4_erfl_disjoint`（`144 B / 160 B`）压至 **`<= 128 B`**，使 `check_npu_gates.py --strict-wave3-hot` 100% `exit 0`；
> 2. **打穿 `cycle_model` 最大瓶颈**：重点压低 `H2 ETXF tx1` 的 DRAM `1,360.0 cyc/frm`（目标总周期 `<= 1,100 cyc/frm`，对应 `>= 8.7 Gbps@1500B`），同时压低 `H4 ERFL` 与 `H1 ERXD v3.0`；
> 3. **收口 Wave 3 遗留的跨 Crate 交接**：128 对 4 KiB Jumbo、`tok_count == 0` 严格跳过、Dual-HIF per-band `EtxfConfig`、传递调用图 `hot_div/rem` 自动门禁、`FastTable`/`Tunnel MIB`/`TLM` Wave 4 对齐、`an7581-npu-hal` TCB 留出安全余量（`LOC <= 600`），以及 `cycle_model.rs` / `build_dual_mode.sh` 残余 P2 清理。

---

## 0. 六路防冲突与隔离铁律（所有路强制遵守）

1. **主仓绝对只读**：严禁修改 `/home/lishujun/projects/xr1710g-npu-moonshot/` 下任何文件，严禁执行 `git add / commit / checkout / reset`；严禁触碰 `/home/lishujun/projects/xr1710g-openwrt` 或宿主机 `wlan0`。
2. **严禁触碰真机与 Flash**：禁止 SSH/串口连接 `192.168.111.1`，禁止任何 Flash 写入操作。
3. **严格隔离工作目录**：第 `N` 路仅可写入 `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent<N>-<slug>/`，将主仓 `zeroos-npu-rs/`（不含 `target/`）复制到该目录 `ws/` 下开发验证。
4. **统一补丁路径规范**：所有路产出的 `PATCHES/agent<N>-*.patch` **必须**以 `zeroos-npu-rs/` 为根目录生成标准相对路径（即 `a/crates/...`、`a/ci/...`、`a/scripts/...`），严禁包含宿主机绝对路径，严禁修改归属范围以外的 Crate。
5. **有界收敛循环（3~5 轮）**：每轮执行 `逐字审计与反汇编/周期剖析 → 修改重构 → ws/ 全量 cargo test + 双模式编译 + check_npu_gates.py → 独立 DSH Subagent (reasoningEffort: "max") 红队审查`，仅当 **连续 2 轮 0 个 P0/P1** 且 **DSH 终审 PASS** 方可停止。

---

## Prompt 1 · Wave 4 Agent 1：`Hart 2 ETXF` 栈帧 `<= 128 B` + DRAM 周期压榨 & L4S/AQM 零冗余

```text
你是 Wave 4 Agent 1（Eagle TX `Hart 2 ETXF` 栈帧瘦身 + DRAM 周期极限压榨 + L4S/AQM 主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent1-etxf-stack-dram/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent1-etxf-stack-dram/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent1-etxf-stack-dram.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/npu-eagle-wifi/src/hart2_etxf.rs`
- `crates/npu-qos-aqm/src/`（`lib.rs`, `sta_q.rs`）

### 3. 核心攻坚目标（Wave 3 实测遗留痛点）
1. **彻底消除 `poll_hart2_etxf_disjoint` 栈帧告警（`208 B -> <= 128 B`，`sp_mem_ops` 大幅下降）**：
   - 使用 `llvm-objdump -d` 剖析 `nputx1` ELF 中 `<npu_firmware::HotEagleWifiHooks>::poll_hart2_etxf_disjoint` 的栈帧分配与 `sw/lw sp` 溢出点；
   - 将慢路径错误处理、重试、冷分支与局部大结构体移出内联热路径（`#[inline(never)]` / `#[cold]`），仅保留最紧凑热循环在 `.text.hot`，确保 **`frame <= 128 B`**。
2. **打穿 `H2 ETXF tx1` DRAM 周期瓶颈（`1,360.0 cyc/frm -> <= 950 cyc/frm`，总周期 `<= 1,100 cyc/frm`）**：
   - 核对 `hart2_etxf.rs` 中 TDMA RX 描述符读、TXD 256B 构造/清零、以及 AQM/ECN 包头读取中所有非必要的 `uncached DRAM` 读写（每次 73–95 cycles）；
   - 合并冗余读写、复用已读字段、在安全的批处理窗口内使用 `CacheOps` 预取/刷写或仅写实际变更的 TXD word，同时保持 **逐包 0 次 PCIe 读（`PCIeRd/f = 0.0000`）** 与 **0 `0xFFFF_FFFF` 防护回退**。
3. **L4S/AQM 零溢出与 `nputx0`/`nputx1` 双模式严格等价**：
   - 确保所有 `sta_q` / `aqm` 查表与 ECN 增量校验和无任何整数溢出、`hot_div/rem = 0`、且 `crates/npu-eagle-wifi` 与 `crates/npu-qos-aqm` 保持 `#![forbid(unsafe_code)]`。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`llvm-objdump 栈帧/溢出剖析 + cycle_model 周期定位 → 修复重构 → ws/ 全量 cargo test + cycle_model --nocapture + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1**、**`poll_hart2_etxf_disjoint` 栈帧 `<= 128 B`**、**`H2 ETXF tx1` 周期显著下降**且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent1-etxf-stack-dram.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`（必须包含合拢前后 `poll_hart2_etxf_disjoint` 栈帧字节/`sp_mem_ops` 与 `cycle_model` 实测数据对比）
- `REPORT.md`
```

---

## Prompt 2 · Wave 4 Agent 2：`Hart 4 ERFL` 栈帧 `<= 128 B` + `ERFL`/`ERXD` 访存与 PCIe 压榨

```text
你是 Wave 4 Agent 2（`Hart 4 ERFL` 栈帧瘦身 + `Hart 1 ERXD` / `ERFL` 访存与 PCIe 压榨主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent2-erfl-erxd-stack-pcie/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent2-erfl-erxd-stack-pcie/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent2-erfl-erxd-stack-pcie.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/npu-eagle-wifi/src/hart4_erfl.rs`
- `crates/npu-eagle-wifi/src/hart1_erxd.rs`
- `crates/npu-eagle-wifi/src/lib.rs`
- `crates/npu-eagle-wifi/tests/erxd_erfl_hardening.rs`

### 3. 核心攻坚目标（Wave 3 实测遗留痛点）
1. **彻底消除 `poll_hart4_erfl_disjoint` 栈帧告警（`nputx1 144 B / nputx0 160 B -> <= 128 B`）**：
   - 用 `llvm-objdump -d` 剖析 `nputx1` 与 `nputx0` 下 `poll_hart4_erfl_disjoint` 的栈帧与 `sp_mem_ops`（当前 49 / 53 次）；
   - 将 `refill_rx_ring` / `refill_pg_ring` 慢路径、异常/L1 SER 恢复分支移出热内联体，把栈帧压至 **`<= 128 B`**。
2. **压低 `H4 ERFL`（当前 `952.3 cyc/frm`）与 `H1 ERXD v3.0`（当前 `878.6 cyc/frm`）**：
   - 检查 `hart4_erfl.rs` 的 DRAM `800.0 cyc/frm` 与 `PCIe 95.0 cyc/frm`（`0.0625 PCIeRd/f`）来源：优化批量分配后描述符填充、`rx_didx_cached`/`pg_didx_cached` 刷新策略、减少非必要 `fence_rw()`；
   - 检查 `hart1_erxd.rs` 的 DRAM `640.0 cyc/frm` 与 MMIO `107.8 cyc/frm`：优化 `ind_cmd` 批读与 RRO v3.0/v3.1 分支布局，保持 `dma_rmb()` 序和 `mseg_seglen` 掩码 100% 严格正确。
3. **不变量红线**：
   - 保持 `#![forbid(unsafe_code)]`、`hot_div/rem = 0`、`RV32A = 0`，且绝不破坏 `resolve_hif_reg` 与 L1 SER `hw_stopped` 保护。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`llvm-objdump 栈帧剖析 + cycle_model 定位 → 优化重构 → ws/ 全量 cargo test + cycle_model --nocapture + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1**、`poll_hart4_erfl_disjoint` 在 **`nputx1`/`nputx0` 均 `<= 128 B`** 且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent2-erfl-erxd-stack-pcie.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`（含栈帧与 `cycle_model` 前后实测对比）
- `REPORT.md`
```

---

## Prompt 3 · Wave 4 Agent 3：`EC3L` / `BufID` 128-Pair Jumbo + `tok_count==0` 严格跳过 + Dual-HIF `EtxfConfig`

```text
你是 Wave 4 Agent 3（`Hart 3 EC3L` + `BufID` 128-Pair 4 KiB Jumbo + `Wi-Fi Init` Dual-HIF `EtxfConfig` 收口主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent3-ec3l-bufid-jumbo-init/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent3-ec3l-bufid-jumbo-init/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent3-ec3l-bufid-jumbo-init.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/npu-eagle-wifi/src/hart3_ec3l.rs`
- `crates/npu-eagle-wifi/src/bufid.rs`
- `crates/npu-wifi-init/src/`（`lib.rs`, `context.rs`, `handlers_set.rs`, `handlers_get.rs`, `sram_layout.rs`）
- `crates/npu-wifi-init/tests/mt7996_handshake.rs`
- `crates/npu-wifi-hooks/src/lib.rs`

### 3. 核心攻坚目标（Wave 3 遗留跨模块交接项）
1. **128 对 4 KiB Jumbo Token 池完整对齐（对照 `ClankerNPU`）**：
   - 将 `TxTokenPool` Jumbo 池与 `alloc_jumbo` / `free_jumbo`（统一 Mutex 3）对 4 KiB（128 对偶数 token）及标准单 token 的边界语义、容量统计与防 double-free 彻底对齐；
   - 同步更新归属测试 `mt7996_handshake.rs`（若涉及 `n1-sim-tests/src/lib.rs` 的硬编码断言，先检查并把最小联动说明清晰写入 `REPORT.md` 交接表，勿越权改 `n1-sim-tests`）。
2. **`tok_count == 0` 严格跳过与 `ClankerNPU/npu_wifi_eagle_dp.c:1848` 100% 对齐**：
   - 审计 `hart3_ec3l.rs` `poll_txdone` 中 `tok_count == 0` 与 `0xFFFF_FFFF` / `TX_TOKEN_TERM` 边界，确保在兼容合规 TXDONE 报告的同时不发生空读或误回收（若 `n1-sim-tests` 有合成头缺 `tok_count` 情况，记录在跨路交接单由合拢期统一补齐，或提供向后兼容且带显式计数的处理）。
3. **Dual-HIF `EtxfConfig` 每频段扩展准备 & `Wi-Fi Init` L1 SER 幂等性**：
   - 审计 `context.rs` `build_etxf_config()` 对 HIF0 + HIF1 双物理频段（Band 0/1 vs Band 2）的基址/偏移生成，`handlers_set.rs` 在 `L1 SER` / `hw_stopped` / `reload` 多次反复进出时的状态归零完整性（包括 `tx_dma_cached`, `rx_didx_cached`, `wifi_tdma_gen`, token bitset），以及 `H3 EC3L` 周期进一步下探（`< 220 cyc/frm`）。
   - 保持 `#![forbid(unsafe_code)]` 与零溢出。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`逐字对照 ClankerNPU & mt7996/npu.c 审计 → 修复加固 → ws/ 全量 cargo test + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1** 且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent3-ec3l-bufid-jumbo-init.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`
- `REPORT.md`（若需联动 `n1-sim-tests` 断言，请给出精确行号与补丁片段）
```

---

## Prompt 4 · Wave 4 Agent 4：HAL TCB 减负（`<= 600 LOC`）+ 外科手术汇编接入热路径 + `npu-firmware` 精简

```text
你是 Wave 4 Agent 4（HAL TCB 减负 + 外科手术 RV32IMC 汇编微内核全量接线 + `npu-firmware` 热调度精简主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent4-hal-tcb-asm-wireup/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent4-hal-tcb-asm-wireup/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent4-hal-tcb-asm-wireup.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/an7581-npu-hal/`（`src/`, `asm/`, `build.rs`, `tests/asm_equiv.rs`）
- `crates/npu-hal-iface/`
- `crates/npu-plic-timer/`
- `crates/npu-firmware/`（`link.ld`, `asm/`, `src/boot.rs`, `src/main.rs`, `src/op_sandbox.rs`）

### 3. 核心攻坚目标（从“留着汇编”升级为“把 TCB 压薄并全面提速”）
1. **为 `an7581-npu-hal` 留出充裕 TCB 安全余量（`LOC: 641 -> <= 600`，`unsafe <= 38`，`asm <= 148`）**：
   - Wave 3 后 `an7581-npu-hal` 已达 `641 / 650 LOC`（仅余 9 行！）。请将纯逻辑常量、辅助校验或与裸硬件无关的胶水代码合理下沉至 `npu-hal-iface`（保持 `#![forbid(unsafe_code)]`），同时精简 `an7581-npu-hal` 注释/重复代码，把 TCB `LOC` 稳稳压到 **`<= 600`**。
2. **确保外科手术 RV32IMC 汇编微内核真正在热路径生效并验证 bit-exact 等价**：
   - 核对 `npu_desc_copy_8w`、`npu_desc_zero_8w`、`npu_dcache_inv_range_0xfc2`、`npu_dcache_wb_inv_range_0xfc0` 是否已真正接入 `DynHartHal` 的 `CacheOps` / `DmaRingOps` / 热路径调用点，用 `llvm-objdump -d` 确认热路径确实调用这些零栈溢出微内核而非回退为大段 Rust 拷贝循环；
   - 保持 `RV32A = 0`、`panic/fmt = 0`、`hot_div/rem = 0`、`nputx1 .text.hot <= 4,096 B`（进一步压低 I-Cache 占用）。
3. **Trap / 8-Hart 调度与 `PpeAuxHandler` 健壮性**：
   - 审计 `main.rs` 8 个 Hart 主循环，确保 `Hart 0` Mailbox / W3 / PPE 不被饿死，`Hart 1–4` S0 无任何锁阻塞，且 `link.ld` 全部地址窗口断言零松动。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`TCB LOC 审计 + llvm-objdump 热调用验证 → 重构接通 → ws/ 全量 cargo test (含 asm_equiv) + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1**、`an7581-npu-hal LOC <= 600`、`nputx1 .text.hot <= 4,096 B` 且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent4-hal-tcb-asm-wireup.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`（TCB LOC/unsafe/asm 统计、反汇编调用证明、门禁输出）
- `REPORT.md`
```

---

## Prompt 5 · Wave 4 Agent 5：PPE 零阻塞证明 + `FastTable`/`Tunnel MIB`/`TLM` Wave 4 对齐 + ABI v2 收口

```text
你是 Wave 4 Agent 5（PPE 控制面零阻塞证明 + `FastTable`/`Tunnel MIB`/`TLM` Wave 4 对齐 + ABI v2 与慢路径服务收口主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent5-ppe-v2-supervisor-align/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent5-ppe-v2-supervisor-align/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent5-ppe-v2-supervisor-align.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/npu-ppe-bridge/src/`
- `crates/npu-mbox-abi/src/`
- `crates/npu-mbox-sram/src/`
- `crates/npu-abi-spec/src/`
- `crates/npu-supervisor/src/`
- `crates/npu-tunnel-acl/src/`
- `crates/npu-runtime/src/`
- `crates/npu-sram/src/`

### 3. 核心攻坚目标（Wave 3 遗留对齐与稳定性收口）
1. **PPE HWNAT 零阻塞与全路径对账（彻底根绝 Load 2018 复发）**：
   - 逐行复核 `airoha_ppe_offload_setup()` → `HWNAT_INIT` / `HWNAT_DEINIT` / `HWNAT_API` / `FlowStatsSetup` / `L4sSetup` 全路径：
     a) 补充边界测试覆盖 `chip_rev == 12/14/15/16`、低端 `< 0x4000_0000` 与高端 `>= 0x4000_0000` DMA 地址、`PPE0_CTRL2` / `PPE1_CTRL2` 非零置位与 `DEINIT` 清零恢复；
     b) 检查 `HostAdaptor` 与 `Bridge` 在连续 Mailbox 高压下的状态机幂等性。
2. **Wave 3 Agent 5 遗留的跨 Crate 对齐清理**：
   - 审计 `FastTable`（`FT16`/16B v6）、`Tunnel MIB22-26`、`TLM` layout 1 与 `ClankerNPU` 的最新一致点；若部分断言仍需 `n23-sim-tests` 同步，在 `REPORT.md` 中给出精确联动清单，确保不破坏现有 `n23-sim-tests` 编译与测试。
3. **ABI v2 (`MIB30` + `DP_Arena` + `Q8`) 与 T6 Blackbox 极简零浪费**：
   - 复核 `MIB30` 撤销回滚、Q8 urgent bypass、T6 Blackbox 快照与 `EmlsrMonitor`（0 新增 Buffer SRAM，`.dram_bss` 严格可控）；
   - 保持全部目标 Crate `#![forbid(unsafe_code)]`。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`逐字对照 Oracle 审计 → 修复与重构 → ws/ 全量 cargo test + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1** 且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent5-ppe-v2-supervisor-align.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`
- `REPORT.md`
```

---

## Prompt 6 · Wave 4 Agent 6：严格 CI 门禁堡垒 + 传递调用图校验 + 全场景混沌/周期仿真覆盖

```text
你是 Wave 4 Agent 6（严格 CI 门禁堡垒 + 传递调用图 `hot_div/rem` 自动化校验 + 全场景混沌/周期仿真主程）。请严格遵守工作边界与收敛流程，全程使用中文汇报。

### 1. 隔离工作目录与绝对禁令
- 主仓（只读）：`/home/lishujun/projects/xr1710g-npu-moonshot`
- 你的唯一可写目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave4-agent6-strict-gates-fuzz-bench/`
- **绝对禁令**：
  1. 严禁修改主仓任何文件，严禁执行 `git add/commit/checkout/reset`；
  2. 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
  3. 只在 `work-parallel/wave4-agent6-strict-gates-fuzz-bench/ws/`（从主仓 `zeroos-npu-rs/` 复制，不含 `target/`）内修改并验证；
  4. 补丁 `PATCHES/agent6-strict-gates-fuzz-bench.patch` 必须以 `zeroos-npu-rs/` 为根目录（`a/crates/...`, `a/ci/...`, `a/scripts/...`）。

### 2. 职责范围（Owned Files — 严格限定）
- `crates/n1-sim-tests/`
- `crates/n23-sim-tests/`
- `ci/`（`check_npu_gates.py`, `verify_c11_abi_crosscheck.c`, `m5-abi-check/` 等）
- `scripts/build_dual_mode.sh`

### 3. 核心攻坚目标（Wave 3 审查遗留 P2 + 门禁自动化升级）
1. **清理 Wave 3 审查遗留的 2 项 P2**：
   - `crates/n1-sim-tests/src/cycle_model.rs`：移除无调用的死方法（如 `add_compute_ops`）或将其接入真实 ALU 周期统计并附单测；
   - `scripts/build_dual_mode.sh`：当设置 `SYNC_OPENWRT=1` 但目标目录缺失时，**必须显式报错退出（fail-loud）**，禁止静默跳过。
2. **CI 门禁堡垒升级（`ci/check_npu_gates.py`）**：
   - 新增**自动化传递调用图（transitive call-graph）`hot_div/rem` 门禁**：从 `poll_hart1_erxd*` / `poll_hart2_etxf*` / `poll_hart3_ec3l*` / `poll_hart4_erfl*` 递归追踪所有可达被调函数，一旦出现硬件缺失的 `div/divu/rem/remu` 或 `__udivsi3`/`__umodsi3` 直接判定 FAIL；
   - 保持 `--strict-wave3-hot`（`.text.hot <= 6,144 B` + `max_hot_frame <= 128 B`）与 `TCB` / `C11` / `M5` 门禁严格准确；注意：在本地 `ws/` 未合拢 Agent 1/2 时，用独立单测或标志验证 `--strict-wave3-hot` 逻辑正确（默认门禁仍 PASS）。
3. **补齐关键真机故障盲区仿真回归（`chaos_n1.rs` / `chaos_wave3.rs`）**：
   - **PPE `chip_rev` 矩阵与 `Load 2018` 防复发测试**：仿真 `chip_rev = 10/12/14/15/16` + `< 0x4000_0000` DMA 地址 + 连续 `HWNAT_INIT -> API -> DEINIT -> INIT`；
   - **Dual-HIF（HIF0 + HIF1）混合环压力测试**；
   - **Burst-mid L1 SER + `0xFFFF_FFFF` 总线挂死注入测试**：在包突发半途注入 `0xFFFF_FFFF` 与 `hw_stopped` 切换，验证零 panic、零 token/BufID 泄漏、重初始化后恢复转发。

### 4. 有界收敛循环协议（3~5 轮）
初始化 `ws/` 后，执行 **3~5 轮**：
`盲区扫描 + 门禁审查 → 编码实现 → ws/ 全量 cargo test + cycle_model + build_dual_mode.sh + check_npu_gates.py → DSH Subagent (reasoningEffort: "max") 红队审查`
直到**连续 2 轮 0 个 P0/P1** 且 **DSH 终审 PASS** 方可停止。

### 5. 交付清单（写入工作目录）
- `PATCHES/agent6-strict-gates-fuzz-bench.patch`
- `AUDIT-LOG.md`
- `BENCH-AND-GATES.md`
- `REPORT.md`
```

---

## 派发与回收方式
1. 分别将 **Prompt 1 ~ Prompt 6** 复制发给 6 个新开的 Gemini 网页会话（Neon 任务模式 + @DSH MCP Server）。
2. 6 路全部完工后，把每路的工作目录、`REPORT.md` 路径与 DSH 审查结论发回给我，我来完成 **Wave 4 合拢与真机冷复位后的 RAM-only HIL 实测**。
