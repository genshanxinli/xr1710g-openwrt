# XR1710G Rust 化项目 · Wave 2 六路并行任务提示词（ZeroOS-NPU-rs 真机可启动全量等价性）

> **派发前提**：Phase-Merge 已完成，主仓单一真源 `zeroos-npu-rs/` 与 OpenWrt K1/K2/U1/U2/M5 已全部编译绿灯。
> **通用隔离硬规（所有 6 路必须严格遵守）**：
> 1. **唯一写入范围**：只能写入各自指定的 `work-parallel/wave2-agentN-*/` 目录；**严禁**修改主仓任何已有文件（包括 `zeroos-npu-rs/`、`package/`、`target/`、`.config`）、**严禁**运行 OpenWrt `make`、**严禁**执行任何 `git` 写操作、**严禁**触碰 `rustup` 或在 `~/` 与主仓根目录创建 `.cargo/config*`。
> 2. **宿主机 `/tmp` 满载保护**：宿主机 `/tmp` tmpfs 可用空间极少，**严禁**把 `TMPDIR` 或 `CARGO_TARGET_DIR` 放进 `/tmp`；请统一在各自工作目录内建 `.tmp/` 与 `.target/`（例如 `export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"`），并发严格限制 `-j2`。
> 3. **独立审查闭环**：每路完成代码与测试后，必须通过 `@DSH MCP Server` 派发只读独立 DSH subagent 逐行审查源码、交叉编译与测试结果；若有阻塞项必须修复并复验直至 `PASS`，最后将审查结论写入各自 `REPORT.md`。

---

## Neon 1（Wave 2）：HAL 底层汇编、Hart 6 AOT 沙箱跳转、PLIC & Timer 驱动

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 1（HAL 底层汇编与中断/定时器负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent1-hal-asm/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、.npu-moonshot-tmp/、package/、target/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/{an7581-npu-hal,npu-hal-iface,npu-firmware}/
- 现役 C/汇编对标源码：/home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/{crt0.S,npu_op_entry.S,npu_plic.c,npu_timer.c,npu_globals.c}

【任务目标】
在 work-parallel/wave2-agent1-hal-asm/ 下建立独立 Rust 包（引用只读 path = "../../zeroos-npu-rs/crates/npu-hal-iface" 等），交付可无缝合入 zeroos-npu-rs 的底层 HAL 模块，严格对齐 ClankerNPU AN7581 硬件行为：
1. `asm_boot.rs`（对标 `crt0.S`）：
   - 8 核栈指针按 `__stack0 + hart * 0x4000` 分配、`.data` 只读检查、`__bss_start..__bss_end` 由 Hart 0 清零 + `NPU_BSS_READY (0xB007D00E)` 屏障、`mtvec` 指向统一机器态 trap 向量（`.option norvc` 4 字节对齐）。
2. `op_sandbox.rs`（对标 `npu_op_entry.S`）：
   - 实现 `OperatorSandboxHook`（来自 `npu-supervisor`），在 `OP_SAVE_BASE (0x3E904300)` 保存 callee-saved 寄存器、`mcycle` 计时、切换至 `OP_SANDBOX_STACK (0x3E905400)` 调用 AOT 槽位入口；若触发异常则由 trap 向量通过 `mscratch` 切回 `OP_TRAP_STACK_TOP (0x3E905000)` 并安全返回 `OperatorFault::SandboxTrapped`。
3. `plic_timer.rs`（对标 `npu_plic.c` & `npu_timer.c`）：
   - 仅使用 AN7581 实际存在的 4 个硬件定时器（`npu_globals.c`：`irq={18,19,20,21}`, `clr={16,17,18,21}`, `bit={0,1,2,5}`, `reg={0x1EC10108, 0x1EC10110, 0x1EC10118, 0x1EC10130}`）；实现 PLIC 使能/优先级/claim/complete（`0x0C20_0004`）。
4. **TCB 红线控制**：新增纯 Rust/ASM 代码合并进 `an7581-npu-hal` 时，必须保证 `an7581-npu-hal` 总行数仍 <= 650 LOC、unsafe <= 55（如需将汇编拆分到独立 `.S` 或 `npu-firmware/src/boot.rs`，请在 REPORT.md 明确给出拆分边界与审计计数）。

【验收门禁】
1. `cargo test -j2`（宿主机覆盖 timer 查表、OP_SAVE 偏移常量、PLIC claim/complete 模拟）全部 PASS。
2. `cargo build --target riscv32imc-unknown-none-elf --release -j2`（携带 `-C target-feature=+zicsr,+zifencei`）编译 0 警告；`/usr/bin/llvm-objdump -d` 确认 RV32A = 0、panic/fmt = 0。
3. 派发独立只读 DSH subagent 审查全部代码与构建输出，修复所有发现后在 `REPORT.md` 写明审查结论与合并指南。
```

---

## Neon 2（Wave 2）：硬件 Mailbox ISR、NDBG 诊断区与 Buffer SRAM 分配器

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 2（Mailbox ISR、NDBG 与 Buffer SRAM 负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent2-mbox-sram/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、.npu-moonshot-tmp/、package/、target/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/{npu-hal-iface,npu-abi-spec,npu-sram,npu-mbox-abi}/
- 现役 C 对标源码：/home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/{npu_mbox.c,npu_dbg.c,npu_sram.c,npu_regs.h}

【任务目标】
在 work-parallel/wave2-agent2-mbox-sram/ 下实现 3 个纯 Rust `#![no_std]` + `#![forbid(unsafe_code)]` + 0 外部依赖模块及配套单测：
1. `mbox_hw.rs`（对标 `npu_mbox.c`）：
   - 硬件队列 `MBQ_CTRL0..3(q)` 初始化、`mbox_isr(src)` 硬件读入 + 路由分发至 `npu-mbox-abi` 解码器 + 写回响应缓冲区与 `DONE_BIT`/`STATUS` + `mbox_notify_try` / `mbox_notify_host`（含 `MFUNC_NOTIFY` 2 级与超时保护）。
2. `ndbg.rs`（对标 `npu_dbg.c`）：
   - 映射 `NDBG_BASE_FIXED (0x3E906800, 4 KiB)` 结构体写接口，供 Hart 0..7 上报心跳、Wi-Fi/LAN 计数、错误计数，并与 K2 `RoWindow::NdbgRo` 只读窗口布局 100% 对齐。
3. `sram_alloc.rs`（对标 `npu_sram.c`）：
   - 基于 `npu-sram` 编译期已验证的 25 块 / 5 区域（`487,008 B` / `491,520 B`）表，实现确定性无碎片 Buffer SRAM 块分配/归还与 `const` 越界/重叠/4 KiB guard 保护断言。

【验收门禁】
1. 顶层严格声明 `#![no_std]` 与 `#![forbid(unsafe_code)]`，0 第三方依赖。
2. `cargo test -j2` 覆盖 Mailbox ISR 全双工回环、NDBG 偏移、SRAM 25 块满额分配与越界拒绝，100% PASS。
3. `cargo build --target riscv32imc-unknown-none-elf --release -j2`（`+zicsr,+zifencei`）0 警告，`/usr/bin/llvm-objdump` 验证 RV32A = 0、panic/fmt = 0。
4. 派发独立只读 DSH subagent 审查并闭环修复，输出 `REPORT.md`。
```

---

## Neon 3（Wave 2）：Eagle DP 4 项 C-ABI 精准对齐修复（对照 `ClankerNPU` 真机布局）

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 3（Eagle Datapath C-ABI 精准对齐负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent3-eagle-abi-align/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、.npu-moonshot-tmp/、package/、target/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/{npu-eagle-wifi,npu-qos-aqm,npu-hal-iface,n1-sim-tests}/
- Neon 4 原报告 §6.1 遗留清单：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/agent4-n1-eagle-aqm/REPORT.md
- 现役 C 真相源：/home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/{npu_wifi_eagle_dp.c,npu_l4s.c,npu_wifi.h}

【任务目标】
将 `zeroos-npu-rs/crates/npu-eagle-wifi` 与 `npu-qos-aqm` 复制到你的工作区并完成 Neon 4 登记的全部 4 项真机 C-ABI 精确对齐（保持 `#![no_std]` + `#![forbid(unsafe_code)]` + 0 外部依赖）：
1. **Hart2 `eagle_tx_ring_fill_fast` 256 B TXD 布局**：严格对齐 `npu_wifi_eagle_dp.c:194-205`（`txd = base + (cpu << 8)`、`+32 = (tok<<16)|0x80`、`+36 = (((w0>>14)&0x7FF)<<8) | ((w2>>24)&0x7F) | 0x1000000`、`+40 = buf`、`+64 = len`，以及 `desc` 写 `(txd & 0x3FFFFFFF)|0x80000000`、`desc+8 = buf`、`fence`、`desc+4 = EAGLE_TX_DESC_CTRL`）。
2. **Hart3 `drain_host_in`**：从 `64 B` 扩展为严格 `EAGLE_TXD_BYTES = 76 B`（19 个 `u32`）。
3. **RX / TDMA / TXDONE / PG 环 doorbell 语义**：逐一核对 `npu_wifi_eagle_dp.c` 中每个环的 `CIDX` / `kick` 寄存器语义（区分 next index 与 last-processed index）并完全对齐。
4. **L4S 512 B 共享窗偏移 `0x2C / 0x30 / 0x34`**：严格对齐 `npu_l4s.c` 中的 `log_phase / win_pkts / win_marks` 偏移与读写语义（不再使用自定义占位名）。
5. 新增对应的 C-ABI 黄金向量单测（与 `ClankerNPU` 源码逐字节对照）。

【验收门禁】
1. `cargo test -j2` 全通过（包含新加 4 项 C-ABI 对齐测试，0 警告）。
2. `riscv32imc-unknown-none-elf --release`（`+zicsr,+zifencei`）编译 0 警告；`.text.hot` 体积仍 `< 8,192 B`，RV32A = 0，div/rem = 0，panic/fmt = 0。
3. 派发独立只读 DSH subagent 核对每一行偏移并与 `ClankerNPU` 源码比对，修复全部意见后输出 `REPORT.md`。
```

---

## Neon 4（Wave 2）：Eagle Wi-Fi Init & 主机 34 SET / 11 GET Mailbox 实装

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 4（Eagle Wi-Fi Init & 主机握手实装负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent4-wifi-init/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、.npu-moonshot-tmp/、package/、target/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/{npu-hal-iface,npu-abi-spec,npu-mbox-abi,npu-eagle-wifi}/
- 现役 C 对标源码：/home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/{npu_wifi_init.c,npu_wifi.c,npu_wifi_eagle.c,npu_eagle_gate.h}

【任务目标】
在 work-parallel/wave2-agent4-wifi-init/ 下实现 `#![no_std]` + `#![forbid(unsafe_code)]` 的 `npu-wifi-init` 模块，将 `npu-mbox-abi` 的 34 SET / 11 GET 状态机真正连接到 Eagle Wi-Fi 硬件环初始化与运行期状态：
1. 实现 `WifiInitContext`：
   - 接收并校验 `WaitPcieAddr`、`WaitDesc`、`WaitTxRingPcieAddr`、`WaitTxBufSpaceHwBase`、`WaitRxRingForTxdoneHwBase`、`WaitFastInit` 等全部启动序列命令，落地配置 `EtxfConfig` / `ErxdConfig` / `Ec3lConfig` / `ErflConfig` 与 `TxTokenPool` / `RxBufIdPool` / `MsduPgPool`。
   - 严格通过 `npu_mbox_abi::{eagle_gate_addr_ok, eagle_gate_ring_ok, eagle_dma_addr_in_range}` 校验所有 HIF/DMA 参数，非法参数原子拒绝不污染环状态。
2. 实现运行期 GET 查询（读出真实计数/状态指针）与 `WlanSetCmd::AirohaNpuSetEmlsr` / `AirohaNpuSetApm` / `WaitBaWin` 等控制命令对运行态表的更新。
3. 编写模拟 Linux `mt7996/npu.c` 完整启动握手序列（从上电到 `NpuReady`）的宿主机测试。

【验收门禁】
1. 严格 `#![no_std]`、`#![forbid(unsafe_code)]`、0 第三方依赖。
2. `cargo test -j2` 覆盖全量 34 SET / 11 GET 启动握手与非法地址/环号拒绝测试，100% PASS。
3. RV32IMC `--release` 编译 0 警告，RV32A = 0、panic/fmt = 0。
4. 派发独立只读 DSH subagent 审查并闭环修复，输出 `REPORT.md`。
```

---

## Neon 5（Wave 2）：完整 8-Hart `npu-firmware` 镜像打包与双模式（`NPUTX=0/1`）CI 门禁

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 5（8-Hart 全量固件装配与双模式打包负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent5-fw-pkg/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、package/firmware/、target/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/
- 现役固件打包参考：/home/lishujun/projects/xr1710g-npu-moonshot/package/firmware/clanker-npu/Makefile 与 .npu-moonshot-tmp/ClankerNPU/Makefile

【任务目标】
在 work-parallel/wave2-agent5-fw-pkg/ 下基于主仓 `zeroos-npu-rs/` 构建**全量 8-Hart 接线版** `npu-firmware`（将 `npu-runtime` 的 `Neon4WifiHooks` 真正绑定到 `npu-eagle-wifi` Hart 1–4 实作，将 `NpuRuntime::step_current_hart` 接到 8 核主循环）并交付 OpenWrt 固件包骨架：
1. 实现 Cargo feature `nputx0`（对应 `-DEAGLE_NO_TX_PUSH`）与默认 `nputx1`，分别生成：
   - `en7581_MT7996_npu_rv32.bin`（`llvm-objcopy -O binary -j .text -j .rodata`）
   - `en7581_MT7996_npu_data.bin`（`llvm-objcopy -O binary -j .data`）
   （注意：用热路径入口 shim 标 `#[link_section = ".text.hot"]` 将 `npu-eagle-wifi` S0 热点收拢进 `.text.hot`。）
2. 编写 OpenWrt 固件包 `pkg/zeroos-npu-firmware/Makefile`（`PROVIDES:=airoha-en7581-mt7996-npu-firmware`、`CONFLICTS:=airoha-en7581-mt7996-npu-firmware airoha-en7581-mt7996-clanker-npu-firmware`，默认 opt-in 不破坏现有默认 rootfs）。
3. 扩充 `check_npu_gates.py` 验证 `nputx0` 与 `nputx1` 两套 ELF + `.bin`：
   - RV32A = 0、panic/fmt = 0、div/rem = 0（热路径）
   - `.text.hot <= 8,192 B`
   - `__image_end <= 0x84040000`、`__stack7 <= 0x84040000`
   - `__bss_end + 0x1000 <= 0x3E907800`
   - `.data` 非空或按 `npu_data.bin` 对齐校验

【验收门禁】
1. `nputx0` 与 `nputx1` 双模式 RV32IMC `--release` 编译 0 警告，CI 门禁全 PASS，输出精确字节数表。
2. `cargo test -j2` 全 PASS。
3. 派发独立只读 DSH subagent 审查并闭环修复，输出 `REPORT.md`。
```

---

## Neon 6（Wave 2）：全栈协议回放测试、M5 `mt7996` C11 硬锁接入与 RAM-only HIL 一键验证包

```text
你是 XR1710G Rust 化项目 Wave 2 的 Neon 6（全栈集成验证与 HIL 工具链负责人）。

【唯一工作目录与隔离红线】
- 只能写入：/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave2-agent6-hil-suite/
- 严禁修改主仓任何文件（包括 zeroos-npu-rs/、package/、docs/、.config），严禁执行 OpenWrt make 或 git 写操作。
- 宿主机 /tmp 空间紧张，构建请务必设置：
  mkdir -p .tmp .target && export TMPDIR="$PWD/.tmp" CARGO_TARGET_DIR="$PWD/.target"
  并发限制：cargo test / build 一律使用 -j2。

【只读参考源码】
- 主仓统一工作区：/home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/
- K2 驱动：/home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/airoha-npu-ctl-rust/src/
- U1 `xr-box`：/home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-box/src/
- 工具链：/home/lishujun/projects/xr1710g-npu-moonshot/tools/xr-rust-tools/
- `mt76` 源码：/home/lishujun/projects/xr1710g-npu-moonshot/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/mt76-2026.11.25~acb7b1c8/

【任务目标】
在 work-parallel/wave2-agent6-hil-suite/ 下交付三项端到端验证资产：
1. **U1 <-> K2 <-> N0 协议回放测试（`e2e-wire-tests`）**：
   - 从真实 `xr-box` `transport.rs` 的 `build_*_frame`（以及 `CtlMibReq` / `CtlInfoRsp` 编码）生成真实字节流，直接喂给 K2 `ctl_core.rs` + N0 `npu-abi-spec` 解码校验（覆盖 `GET_INFO`/`GET_MIB`/`SET_MIB`/`SEND_MSG`/`DRAM_READ`/`DRAM_WRITE` 全部 6 个命令及畸形/越界/CRC 篡改负向用例）。
2. **M5 `mt7996/npu.c` C11 `_Static_assert` 交叉校验桩**：
   - 编写独立 C11 校验测试，同时 `#include` 主仓 `zeroos-npu-rs/generated/airoha_npu_abi_gen.h` 与 `mt76` 头文件（`mt7996/mt7996.h` / `npu.h`），用 `aarch64-openwrt-linux-musl-gcc -std=c11 -Wall -Wextra -Werror -fsyntax-only` 验证零错配，并给出一键接入补丁草案。
3. **RAM-only TFTP HIL 一键验证脚本包（0 Flash 写入）**：
   - 生成面向真机的 `hil/xr1710g-hil-verify.sh`（严格 dry-run / 路由器 RAM `/tmp` 运行）：串行覆盖 K1-G2/G3/G4/G6、K2-G3（`/dev/airoha-npu-ctl` + `xr-box ctl status` + `xr-cgroup2 selfcheck`）、N1 `NPUTX=0/1`、N2 B0–B7、G9 `xr1710g-dma-pool-probe.sh`、G10 cgroup2 指标采集与 `xr-cert` 签发输入 JSON 生成。

【验收门禁】
1. `e2e-wire-tests` `cargo test -j2` 100% PASS。
2. `aarch64-openwrt-linux-musl-gcc -std=c11 -Wall -Wextra -Werror -fsyntax-only` 交叉校验 exit 0。
3. `sh -n hil/xr1710g-hil-verify.sh` 通过且无任何 `sysupgrade` / `mtd write` / Flash 写命令。
4. 派发独立只读 DSH subagent 审查并闭环修复，输出 `REPORT.md`。
```
