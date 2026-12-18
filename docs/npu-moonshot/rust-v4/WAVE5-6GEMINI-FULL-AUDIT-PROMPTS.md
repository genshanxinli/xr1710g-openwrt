# XR1710G `ZeroOS-NPU-rs` Wave 5 六路独立全量逐字审查派发包

> **Wave 4 合拢后主仓基线（2026-12-17 实测全绿）**：
> - 主仓路径：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
> - 全工作区测试：**`132 passed, 0 failed`**（0 编译器告警）+ `test_check_npu_gates.py` **`11/11 PASS`**
> - 严格门禁 `check_npu_gates.py --strict-wave3-hot`：**`exit 0`（0 警告）**
>   - `nputx1`：`.text.hot = 1,682 B`、`max_hot_frame = 80 B`、`RV32A = 0`、`panic/fmt = 0`、`hot_div/rem = 0 (cg=0/71fn, all=10)`、`rv32.bin = 78,532 B`、`data.bin = 104 B`
>   - `nputx0`：`.text.hot = 1,134 B`、`max_hot_frame = 48 B`、`RV32A = 0`、`panic/fmt = 0`、`hot_div/rem = 0 (cg=0/43fn, all=10)`、`rv32.bin = 72,504 B`、`data.bin = 104 B`
>   - `#![forbid(unsafe_code)]`：`14/14` 安全 Crate PASS；TCB `LOC = 543 (<= 600)`、`unsafe = 38 (<= 38)`、`asm_microkernel_loc = 145 (<= 148)`；C11 + M5 ABI 交叉校验 PASS
> - AN7581 周期仿真账本：`H1 ERXD v3.0 = 728.6 cyc/frm (13.18 Gbps)`、`H1 ERXD v3.1 = 230.3 cyc/frm (41.68 Gbps)`、`H2 ETXF tx1 = 1,034.8 cyc/frm (9.28 Gbps, PCIeRd/f=0)`、`H3 EC3L = 218.3 cyc/frm (43.97 Gbps)`、`H4 ERFL = 767.4 cyc/frm (12.51 Gbps)`

---

## 0. Wave 5 新策略与六路审查铁律

1. **全量独立审查，不做分工切割**：6 个 Gemini 网页**每一路都要对合拢后的完整 `zeroos-npu-rs/` 代码库进行逐字、逐行、全量审查**（覆盖全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`），各自独立产出完整的 `AUDIT-REPORT.md`。
2. **只审不改（严格只读）**：Wave 5 本轮**严禁写任何代码补丁或修改任何源码**！
   - 严禁修改 `/home/lishujun/projects/xr1710g-npu-moonshot/` 主仓与 `zeroos-npu-rs/` 任何文件；
   - 严禁执行 `git add / commit / checkout / reset`；
   - 严禁触碰 `/home/lishujun/projects/xr1710g-openwrt`、宿主机 `wlan0`、`192.168.111.1` 真机或 Flash；
   - 只允许运行**只读**查看/反汇编/只读测试命令（如 `cargo test --workspace --exclude npu-firmware`、`python3 ci/check_npu_gates.py --strict-wave3-hot`、`llvm-objdump -d`），唯一可写产物是各自隔离目录下的 **`AUDIT-REPORT.md`**。
3. **DSH Subagent 强制去伪存真**：每路在输出最终 `AUDIT-REPORT.md` 前，**必须**调用 `dsh-subagent`（`reasoningEffort: "max"`）对本路列出的每一条 P0/P1 缺陷做独立核实/证伪（必须给出精确文件路径、行号、触发路径、Oracle 对比证据与最小复现推演），剔除全部误报后再定稿。
4. **“全量覆盖 + 专属主视角”**：虽然 6 路都审全仓，但每路携带一个不同的主攻红队视角，防止 6 份报告同质化漏网：
   - **Auditor 1**：硅片 DMA / Cache 一致性 / 内存序 / PCIe 总线挂死视角
   - **Auditor 2**：逐字节协议与 C-ABI 等价性视角（对照 `ClankerNPU` + Linux 7.4 `airoha_ppe.c` / `airoha_npu.c` / `mt7996/npu.c`）
   - **Auditor 3**：8-Hart 并发 / 状态机闭环 / L1 SER & WDT / Token-BufID 守恒 / PSE 背压视角
   - **Auditor 4**：裸机 RV32IMC 汇编 / ELF 反汇编 (`llvm-objdump`) / 栈帧 / I-Cache / Trap / TCB `unsafe` Soundness 视角
   - **Auditor 5**：对抗性安全 / 畸形线缆输入 / 整数溢出 / 越界 / ABI v2 Fail-Closed & AOT 沙箱视角
   - **Auditor 6**：验证与测试诚实度 / Mock-vs-Silicon 保真度 / CI 门禁漏洞 / 周期模型诚实度视角

---

## Prompt 1 · Wave 5 Auditor 1（全仓逐字审查 · DMA / Cache 一致性 / 内存序 / PCIe 视角）

```text
你是 Wave 5 Auditor 1（全仓独立红队审查员 — 主视角：硅片 DMA / D-Cache 一致性 / 内存屏障序 / PCIe Bus-Hang 防护）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- Oracle 对照（严格只读）：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/wireless/mediatek/mt76/mt7996/`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent1/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改仓库内任何源码、严禁生成 patch、严禁执行 `git add/commit/checkout/reset`、严禁触碰 `192.168.111.1` 真机/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 全量逐字审查范围（一个 Crate 都不能漏）
必须逐一审阅 `zeroos-npu-rs/crates/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角深挖：
1. **D-Cache 非一致性（Andes N25F 8 KiB D-Cache 不监听 DMA）**：逐一核查所有 `to_uncached` / `to_cached`、`dcache_inv_range_0xfc2`、`dcache_wb_inv_range_0xfc0`、64 B cache line 边界对齐与首尾跨越风险（例如 32 B 描述符若跨或共享 64 B line 时是否会被邻居脏行回写或失效误伤，尤其是 `hart2_etxf.rs` 的 TDMA 缓存模式）。
2. **内存屏障与写序（`fence_rw` / `rmb` / `wmb`）**：核查 RRO `ind_cmd` (`data1 -> rmb -> data0`)、ERFL 4-word 描述符 (`payload -> fence -> CTRL -> fence -> kick`)、ETXF TXD (`w0` owner 尾写)、Mailbox (`payload -> wmb -> CTRL3`)、TR-471 seqlock、PPE FOE (`rmb -> 20 words -> wmb -> RAM_CTRL`)、GDMA (`dma_copy` 状态轮询与 W1C)。
3. **PCIe MMIO 寻址与 `0xFFFF_FFFF` / `0xdead2117` 防护**：核查 `HIF0`/`HIF1`、`resolve_hif_reg`、所有读 `DIDX`/`TXDONE`/`TDMA` 时 `0xFFFF_FFFF` 与奇异值是否会被掩码成合法索引。

### 3. DSH Subagent 独立核实与去伪存真
初稿完成后，必须调用 `dsh-subagent`（`reasoningEffort: "max"`）对你列出的所有 P0/P1 逐条核对源码行号与触发条件，剔除误报并补充漏网项，最终写入 `AUDIT-REPORT.md`。

### 4. `AUDIT-REPORT.md` 必须包含
1. 全仓 18 Crate 逐一审阅覆盖清单（文件路径 + 审阅结论）；
2. 按 `P0 / P1 / P2` 分级的缺陷详表（精确 `file:line`、复现路径、与 C Oracle 差异、具体修复建议）；
3. DSH Subagent 核实/证伪记录；
4. 总体放行评估（`PASS` / `CONDITIONAL` / `FAIL`）。
```

---

## Prompt 2 · Wave 5 Auditor 2（全仓逐字审查 · 逐字节协议与 C-ABI 等价性视角）

```text
你是 Wave 5 Auditor 2（全仓独立红队审查员 — 主视角：逐字节硬件寄存器/描述符协议与 `ClankerNPU` + Linux 7.4 C-ABI 100% 等价性）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- Oracle 对照（严格只读）：`ClankerNPU/`、`linux-7.4-rc4/.../airoha/{airoha_ppe.c, airoha_npu.c, airoha_regs.h}`、`.../mt7996/npu.c`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent2/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改任何源码、严禁生成 patch、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 全量逐字审查范围
逐一审阅 `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角逐字段对照：
1. **Wi-Fi Init 34 SET / 11 GET & `EagleSramMap`**：对照 `mt7996/npu.c` 与 `ClankerNPU`，逐一核对每个命令 ID、`sub_id`、参数顺序、SRAM 字节偏移、返回值，检查是否还有字段错位、遗漏或静默忽略的命令。
2. **PPE HWNAT & `airoha_ppe.c`**：对照 `airoha_ppe_offload_setup()` / `airoha_npu_ppe_*`，核对 `PpeFuncId`、`chip_rev`、80 B FOE entry 与 `PPE_RAM_CTRL` 命令字、`FlowStatsSetup` 返回值与 `Load 2018` 防复发。
3. **描述符与共享结构布局**：TXD 256B、RRO v3.0/v3.1、`TXDONE` (type6/type24/metadata bit31)、128-pair Jumbo (`13056..13310`)、`W3Notify`、TR-471、TLM Layout 1、FastTable 与 Tunnel `MIB22-26`（核对 Wave 4 Agent 5 遗留的 10 项跨 Crate 对齐清单是否需要收口）。

### 3. DSH Subagent 独立核实与去伪存真
必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部 P0/P1，定稿写入 `AUDIT-REPORT.md`（含全仓覆盖清单、分级缺陷表、DSH 核实记录与总体结论）。
```

---

## Prompt 3 · Wave 5 Auditor 3（全仓逐字审查 · 8-Hart 并发 / 状态机 / L1 SER / 资源守恒视角）

```text
你是 Wave 5 Auditor 3（全仓独立红队审查员 — 主视角：8-Hart 并发互斥 / L1 SER & WDT 状态机闭环 / Token-BufID 守恒 / PSE 背压）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- Oracle 对照（严格只读）：`ClankerNPU/`、`mt7996/npu.c`、`airoha_npu.c`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent3/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改任何源码、严禁生成 patch、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 全量逐字审查范围
逐一审阅 `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角深挖：
1. **8-Hart 并发与 HW Mutex 死锁/竞态**：核查 Hart 0–7 在 `main.rs` 的轮询与状态共享（`NpuCluster`、`wifi_init`、`etxf`/`erxd`/`ec3l`/`erfl`、`w3`、`tlm`、`emlsr`），检查是否存在跨 Hart 无锁写同一数据结构、HW Mutex ID 冲突（3/4/10/12/13/17/19）、或在 `nputx0`/`nputx1` 下的 Hart 饿死/活锁。
2. **L1 SER / WDT / `reload` 全生命周期状态机**：核查 `sub_id = 4 -> 6 -> 2 -> 7`、`WaitInodeStopAction`、`hw_stopped`、`init_done`、`cfg_gen`、`wifi_tdma_gen`、`tx_dma_cached`、`rx_didx_cached`、`pg_didx_cached`、`tdma_cached_mode`、`last_non_emlsr_wcid` 在任意中断时机触发 L1 SER 后是否会有陈旧缓存残留！
3. **Token / RX BufID / MSDU PG / PSE `cdm4` 守恒**：追踪所有错误分支（环满、超时、`0xFFFF_FFFF`、超长帧、异常 TXDONE），确保 0 泄漏、0 double-free、0 PSE 堵死。

### 3. DSH Subagent 独立核实与去伪存真
必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部 P0/P1，定稿写入 `AUDIT-REPORT.md`（含全仓覆盖清单、分级缺陷表、DSH 核实记录与总体结论）。
```

---

## Prompt 4 · Wave 5 Auditor 4（全仓逐字审查 · RV32IMC 汇编 / 反汇编 / 栈帧 / Trap / TCB `unsafe` 视角）

```text
你是 Wave 5 Auditor 4（全仓独立红队审查员 — 主视角：裸机 RV32IMC 汇编 / `llvm-objdump` 反汇编实证 / 栈帧与 I-Cache / Trap / TCB `unsafe` Soundness）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent4/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改任何源码、严禁生成 patch、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。允许在主仓执行只读的 `llvm-objdump`、只读 `cargo check`/`build` 检查或查看 `dist/` 产物。

### 2. 全量逐字审查范围
逐一审阅 `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角深挖：
1. **汇编与内联 `asm!` 逐条指令审查**：逐行审计 `crates/an7581-npu-hal/asm/hot_kernels.S`、`crates/npu-firmware/asm/crt0_boot.S`、`op_sandbox.rs` 及所有 `unsafe` 块（`an7581-npu-hal`、`npu-firmware`、`npu-plic-timer`）——核查 ABI 调用约定（caller/callee-saved、寄存器 clobber、对齐假设、指针别名/Strict Provenance、Andes `cctl` 边界 wraparound、中断屏蔽与 `mstatus.MIE` 恢复、Trap 现场保存与 `mcause/mepc/mtval/sp` 恢复）。
2. **`nputx1` / `nputx0` ELF 实际反汇编检查**：用 `llvm-objdump -d` 检查 `.text.hot`、`.text.hart3`、`.text.init`、最大全局栈帧（`1,696 B` vs `16 KiB` 栈）、以及热路径被调函数是否隐藏大栈帧、冗余栈溢出或伪 `div/rem`。
3. **`link.ld` 与内存窗口安全**：逐字节核对 SRAM（`0x3E90_0000..0x3E90_8000`）与 DRAM（`0x8400_0000..0x8420_0000`）全部段、栈、guard canary、`DP_Arena`、`OP_SLOT`、`TLM`、`TR-471`、`FASTTAB`、`dram_bss` 是否有任何隐式越界或 `.rodata` 膨胀风险。

### 3. DSH Subagent 独立核实与去伪存真
必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部 P0/P1，定稿写入 `AUDIT-REPORT.md`（含全仓覆盖清单、分级缺陷表、反汇编实证、DSH 核实记录与总体结论）。
```

---

## Prompt 5 · Wave 5 Auditor 5（全仓逐字审查 · 对抗性安全 / 畸形输入 / 溢出 / ABI v2 & AOT 沙箱视角）

```text
你是 Wave 5 Auditor 5（全仓独立红队审查员 — 主视角：对抗性安全 / 畸形包与恶意主机输入 / 整数溢出与越界 / ABI v2 Fail-Closed & AOT 沙箱）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent5/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改任何源码、严禁生成 patch、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。

### 2. 全量逐字审查范围
逐一审阅 `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角做恶意输入穿透测试：
1. **畸形网络包与溢出/Panic 审计**：逐一排查 `npu-qos-aqm`、`npu-tunnel-acl`、`npu-eagle-wifi`、`npu-supervisor` 中对 IPv4 IHL/total_len、IPv6 payload_len/扩展头、VLAN/PPPoE 嵌套、分片偏移、TXDONE `raw_len`/`tok_count` 的解析——是否存在 slice 越界 panic（触发 `panic/fmt` 门禁隐患或死机）、整数回绕/下溢、除零或无限循环？
2. **恶意/受损主机侧输入（Mailbox / `MIB` / `DP_Arena` / `FT_CMD_WIN` / `TR-471`）**：检查所有物理地址传入是否可能指向 NPU 禁用区（`>= 0xC000_0000`、NPU 自身代码/栈/Data SRAM、`0x0000_0000`）、长度字段是否可能导致越界写、`MIB30` 撤回与 `W3` 越权操作是否严格 Fail-Closed。
3. **OPA2 AOT 沙箱与黑匣子**：核查 `op_sandbox.rs` / `operator.rs` 对 slot 边界、指令/周期超时、guard canary、以及 `T6` 黑匣子并发读写的安全性。

### 3. DSH Subagent 独立核实与去伪存真
必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部 P0/P1，定稿写入 `AUDIT-REPORT.md`（含全仓覆盖清单、分级缺陷表、DSH 核实记录与总体结论）。
```

---

## Prompt 6 · Wave 5 Auditor 6（全仓逐字审查 · 测试诚实度 / Mock-vs-Silicon 保真度 / CI 门禁漏洞视角）

```text
你是 Wave 5 Auditor 6（全仓独立红队审查员 — 主视角：测试完整性与诚实度 / `SimBus` vs 真机硅片行为保真度 / CI 门禁漏洞 / 周期模型诚实度）。请严格遵守只读规则，全程使用中文输出。

### 1. 隔离与绝对只读规则
- 被审主仓（严格只读）：`/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/`
- 你的唯一输出文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave5-audit-agent6/AUDIT-REPORT.md`
- **绝对禁令**：只审不改！严禁修改任何源码、严禁生成 patch、严禁 `git` 写操作、严禁触碰 `192.168.111.1`/Flash/`xr1710g-openwrt`/`wlan0`。允许运行只读 `cargo test`、`unittest`、`check_npu_gates.py`。

### 2. 全量逐字审查范围
逐一审阅 `zeroos-npu-rs/` 全部 18 个 Crate + `link.ld` + `.S` + `ci/` + `scripts/`，重点用你的主视角挑刺：
1. **“测试通过但真机依然会挂”的 Mock 失真盲区**：逐一审查 `n1-sim-tests`、`n23-sim-tests`、`asm_equiv.rs`、`erxd_erfl_hardening.rs`、`mt7996_handshake.rs` 以及各 Crate 内置单元测试——哪些测试用了简化的 `SimBus` 假设（例如忽略了 `cctl` 真实硬件语义、Buffer SRAM vs DRAM 差异、DMA 延迟乱序、真实中断重入或 `#[cfg(not(target_arch = "riscv32"))]` 旁路掉了关键真机分支），导致真机行为未被覆盖？
2. **CI 门禁与校验脚本漏洞（`ci/` & `scripts/`）**：审查 `check_npu_gates.py`、`verify_c11_abi_crosscheck.c`、`mt7996_npu_abi_check.c`、`build_dual_mode.sh`——是否存在路径绕过、正则漏匹配（如内联函数、全局 `div`、栈帧计算盲区、未覆盖的符号）、或门禁仅检查了包装函数而漏掉真正的 `.text.hart3` 等大函数？
3. **`cycle_model.rs` 诚实度审计**：核查周期模型是否漏算了 `hart2_etxf` / `hart4_erfl` 中移出 `.text.hot` 的慢路径或缓存未命中假设，给出真实硅片预期区间。

### 3. DSH Subagent 独立核实与去伪存真
必须调用 `dsh-subagent`（`reasoningEffort: "max"`）核实/证伪全部 P0/P1，定稿写入 `AUDIT-REPORT.md`（含全仓覆盖清单、分级缺陷表、盲区与门禁漏洞清单、DSH 核实记录与总体结论）。
```

---

## 派发与回收方式
1. 分别将 **Prompt 1 ~ Prompt 6** 发给 6 个新开的 Gemini 网页会话（Neon 任务模式 + @DSH MCP Server）。
2. 6 路全部完工后，把 6 份 `AUDIT-REPORT.md` 路径与结论汇报给我，我立即汇总去重全部发现并生成 **Wave 5 六路修复提示词** 交给你派发修复。
