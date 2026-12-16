# XR1710G 全机 Rust 化终极工程蓝图（v4.1 · 宿主机实证与审查修订版）

> **硬件与仓库基线**：Gemtek XR1710G（Airoha AN7581GT 4×Cortex-A53 配置上限 1.35 GHz turbo / 启动默认 1.2 GHz · 2 GiB DDR4 · 8×RV32IMAC NPU@~800 MHz，软件目标禁 RV32A 运行于 `RV32IMC+Zicsr+Zifencei` · MT7996E Wi-Fi 7 双 HIF PCIe0/2 · 双 10G RTL8261BE · Linux 7.4-rc4 OpenWrt），基线 `HEAD = 651269fe70`（`exp/npu-moonshot-phase0`，本地领先上游 8 个提交，无已跟踪文件修改）。  
> **版本演进与证据纪律**：本蓝图在 v4.0 基础上，完整吸纳 [xr1710g-rust-v4-master-blueprint.review.md](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/xr1710g-rust-v4-master-blueprint.review.md) 全部 8 项阻断项（A1–A8）与逐行核验修订，同时整合 [xr1710g-xnr3-refactor-v3.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/xnr3/xr1710g-xnr3-refactor-v3.md) 与 [xr1710g-npu-refactor-v3.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/refactor-v3/xr1710g-npu-refactor-v3.md)。全文严格区分 **[宿主机编译实证]**、**[外部 RFC / 同族推算]** 与 **[待上机 HIL 门禁]**，不混写现状与设计目标。  
> **执行顺序**：先审蓝图再改仓库；审批通过后按 **`Stage K1 → Stage K2 / N0 → U1 / N1 → N2 → N3 / U2`**（与 §6 DAG 严格一致）推进，全程 **RAM-only（0 Flash 写入）** 与 **1 秒热回滚**。

---

## 0. v4.1 架构总纲与宿主机实证依据

### 0.1 宿主机交叉编译试水硬数据（与待上机边界）

在独立 `scratch` 内核副本（btrfs 分区）上完成 Linux 7.4-rc4 `CONFIG_RUST=y` 宿主机交叉编译与模块链接验证（**注：本次试水仅做宿主机编译与链接，未在真机加载或跑功能；所有运行态与吞吐验收均归入 Stage K1–N3 HIL 门禁**）：

| 验证项 | 宿主机实证数据 | 边界说明与架构裁决 |
|---|---|---|
| **工具链与编译链路** | OpenWrt 既有 **GCC 15.3.0** + `rustc 1.99.1` + `bindgen 0.73.2` + `staging_dir/host/llvm-bpf/lib/libclang.so.22.1.3` 通过 `make rustavailable`；开启 `CONFIG_RUST=y` 后近全量重编（**`1,911` 个 C 对象 + `21` 个 Rust 对象**）耗时 **105 s（24 核）**，**无需切换 Clang 内核** | `CONFIG_KERNEL_RUST=y` 确认为 **Stage K1 可落地底座**；保持 `CONFIG_CC_IS_GCC=y`（运行态 ABI 一致性待 K1 真机复核） |
| **镜像与内存增量** | `Image`：`40,286,216 B → 40,812,552 B`（净增 **`+526,336 B = +514.0 KiB ≈ 0.50 MiB`**）；`vmlinux` alloc 段净增 **`+537,720 B = +525.1 KiB`**（`.text +252.0 KiB`、`.rodata +124.0 KiB`、`__ksymtab* +86.8 KiB`、`.rela.dyn +56.2 KiB`、`.altinstructions +2.6 KiB`、`.bss +2.0 KiB`） | 相对 v3 保守**预算分母 `1,822 MiB`**（源于 W1700K 推算，XR1710G 真实 `MemTotal` 待 HIL `/proc/meminfo` 实测）占约 **`0.028%`**；Stage K1 将在完整 OpenWrt 镜像上复测（门禁 `<= 640 KiB`） |
| **Rust `.ko` 与 `mt76` 编译兼容** | 6 个官方 sample + 2 个自研链路验证原型编通：[xr1710g_silicon_probe_rs.rs](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/scratch/probe-rs/xr1710g_silicon_probe_rs.rs)（`8,386 B` 源码 → **`17,408 B = 17.0 KiB`** `.ko`，0 warning）与 [airoha_npu_ctl_rs.rs](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/scratch/npu-ctl-rs/airoha_npu_ctl_rs.rs)（**`13,568 B = 13.25 KiB`** `.ko`，纯内存 shadow 原型）；对着 `CONFIG_RUST=y` 重编 `mt76.ko`/`mt76-connac-lib.ko`/`mt7996e.ko`（**`303,824 B = 296.7 KiB`**）0 编译错误/编译告警，保留 3 条既有 `modpost: missing MODULE_DESCRIPTION()` 警告 | 诊断探针与 NPU 受控通道落地为独立 Rust `.ko`（原型缺口在 §1.2 与 §2 补齐）；`mt76` 运行态零回归待 K1 真机 HIL 验证 |
| **Linux 7.4 `rust/kernel/` API 边界** | 已就绪安全抽象：`debugfs`/`miscdevice`/`ioctl`/`uaccess`/`configfs`/`fwctl`/`platform`/`pci`/`dma::Coherent`/`workqueue`/`pwm`/`i2c`/`net::phy`/`tracepoint`/`kunit`。**缺失项**：① [netlink.rs](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/scratch/linux-7.4-rc4-rust/rust/kernel/net/netlink.rs#L7) 仅支持组播（无 `doit`/`dumpit`）；② `cred.rs` 无 `capable()` 封装（但 `bindings_generated.rs` 有原始 `pub fn capable`）；③ 无 `notifier_block` 抽象；④ `ieee80211_hw`/`cfg80211`/`dma_map_single`/`airoha_npu` 均为 **0 绑定**，`net_device` 虽有原始绑定（`bindings_generated.rs:30589`），但 `rust/kernel/` 无 `net_device`/`sk_buff`/`napi`/`page_pool` 安全高级抽象 | ① 受控通道定型为 **`miscdevice+ioctl` + `netlink multicast` + `debugfs`**，并按真实 API 补齐 C 原语与 `workqueue` 桥；② `mt7996`/`mt76`/`airoha_eth`/`airoha_ppe` 维持上游 C（M5） |

### 0.2 全机四层架构总图

```mermaid
flowchart TB
  subgraph L4["Layer 4: OpenWrt 用户态 & AOT 构建层 (100% #![forbid(unsafe_code)] Rust)"]
    XRBOX["xr-box 单多调用静态二进制: xr-npud / npu-moonshot-ctl / xr-irq / xr-pcs / xr-fan / xr-hotplug"]
    XOC["xoc + xr-cert: 衔接 tools/npu-aot/ 补签名发布链与 Zero-CPU Certificate 签发"]
  end

  subgraph ABI["四端唯一事实来源: npu-abi-spec (#![no_std] #![forbid(unsafe_code)] 0 外部依赖)"]
    SPEC["ABI v1 现役: Mailbox 34/11 + PPE HWNAT + W3/eMLSR + 现役白名单 MIB + ioctl 契约\nABI v2 目标(N2/N3): Q8 聚合 + MIB30 + DP_Arena"]
    CGEN["编译期输出 airoha_npu_abi_gen.h (全量 C11 _Static_assert sizeof/offsetof)"]
    SPEC --> CGEN
  end

  subgraph L3["Layer 3: Linux 7.4-rc4 控制与诊断面 (原生 Rust .ko)"]
    PROBE["xr1710g_silicon_probe_rust.ko (编译期 HL-07+对齐证明 + RAII nofault debugfs)"]
    CTL["airoha_npu_ctl_rust.ko (miscdevice+ioctl + workqueue/netlink multicast + debugfs)"]
  end

  subgraph L2["Layer 2: Linux 7.4-rc4 稳定数据面底座 (上游 C · M5 黄金分割)"]
    MAC["mac80211 / cfg80211 / hostapd (上游 C)"]
    MT["mt7996e + mt76 (上游 C + 3 层补丁治理 + 12->16 MiB 低窗池评估[外部RFC])"]
    ETH["airoha_eth.c + airoha_ppe.c + airoha_npu.c 底座 (+ <=160 LOC 导出原语)"]
    MAC --> MT --> ETH
  end

  subgraph L1["Layer 1: AN7581 8x NPU 固件 (全量纯 Rust · ZeroOS-NPU-rs · 11-Crate Workspace)"]
    NPU_SAFE["8 业务 Crate + npu-abi-spec = 9 个 #![forbid(unsafe_code)] Crate"]
    NPU_TCB["冻结 TCB: an7581-npu-hal (<=650 LOC) + npu-firmware (link.ld + crt0/op_entry/新拆 trap.S)"]
    NPU_SAFE --> NPU_TCB
  end

  HW["硅片与外设: AN7581GT + MT7996E (WM+WA+DSP 3.20 MiB, 含 rom_patch 3.24 MiB) + 双 PPE 16K + 480 KiB Buffer SRAM + 32 KiB 可链接 Data SRAM"]

  XRBOX <== "/dev/airoha-npu-ctl ioctl + netlink 组播 + debugfs" ==> CTL
  CTL <== "调用 <=160 LOC EXPORT_SYMBOL_GPL 原语" ==> ETH
  SPEC -. "直接 Cargo 依赖" .-> XRBOX
  SPEC -. "Build/Prepare 同步源码 -> mod abi_spec;" .-> CTL
  SPEC -. "直接 Cargo 依赖" .-> NPU_SAFE
  CGEN -. "编译期字节级锁死" .-> MT
  CGEN -. "编译期字节级锁死" .-> ETH
  ETH <== "Mailbox v1 兼容 / v2 批量环(目标)" ==> NPU_SAFE
  NPU_TCB <== "PCIe0/2 窗口 + TDMA + Bridge + HW Mutex" ==> HW
```

### 0.3 全机模块语言归属与 `unsafe` 预算总表

| 归属层 | 组件 | 目标语言 | `unsafe` 硬上限（目标预算） | 阶段 |
|---|---|---|---|---|
| **Layer 3** | OpenWrt `CONFIG_KERNEL_RUST=y` 基础设施 | OpenWrt/Kbuild | 0（上游 `kernel` crate） | **Stage K1（首战）** |
| **Layer 3** | `xr1710g_silicon_probe_rust.ko`（包 `xr1710g-silicon-probe-rust`） | **Rust `.ko`** | `policy` 子模块 `#[forbid(unsafe_code)]`；TCB 仅 3 条 `unsafe`（`ioremap`/`nofault`/`iounmap`） | **Stage K1（首战）** |
| **Layer 3** | `airoha_npu_ctl_rust.ko`（包 `airoha-npu-ctl-rust`） | **Rust `.ko`** | `ctl_core` 与 `abi_spec` 均 `#[forbid(unsafe_code)]`；TCB `<= 120 LOC` 胶水（`misc` 注册 + `capable` + `notifier` 桥 + C 原语 FFI） | **Stage K2** |
| **ABI** | `npu-abi-spec`（四端契约 + C 头文件生成器） | **纯 Rust** | **0 `unsafe`**（`#![no_std]` + `#![forbid(unsafe_code)]`，0 外部依赖） | **Stage N0** |
| **Layer 1** | `ZeroOS-NPU-rs`（11-Crate Workspace，替换 28 活跃 C 模块） | **全量纯 Rust** | 8 业务 Crate + `npu-abi-spec` 共 **9 个 0 `unsafe` Crate**；冻结 TCB `an7581-npu-hal <= 650 LOC`（`<= 55 unsafe`）+ `npu-firmware` 汇编（`crt0.S`/`npu_op_entry.S`/新拆 `trap.S`） | **Stage N0–N3** |
| **Layer 2** | `mt7996e` / `mt76` / `mac80211` / `airoha_eth` / `airoha_ppe` / `airoha_npu` 底座 | **上游 C（M5）** | 紧贴上游，不造万行级自研无线 FFI 债；`airoha_npu.c` 控制面导出原语 `<= 160 LOC` | **Stage K2 / N1–N3** |
| **Layer 4** | `xr-box`（收编 **`4,362 LOC`** 现役 shell）+ `xoc` + `xr-cert` | **纯 Rust** | **0 `unsafe`**（`#![forbid(unsafe_code)]`），`RUST_PREFER_DYNAMIC:=0` 静态链接 | **Stage U1–U2** |
| **低优/不动** | [xr1710g_flow_cls.bpf.c](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_cls.bpf.c)（174 LOC）/ `RTL8261BE` PHY / PWM 底层驱动 | 保持现役 C | 0 改动（BPF 用户态现役 shell 加载器可按需由 `xr-box` 接管） | P3 按需 |

---

## 1. Stage K1（第一落地主战）：OpenWrt 内核 Rust 打通 + `xr1710g_silicon_probe_rust` 上机实测

> **阶段定位**：最小风险、最快拿到真机 HIL 证据的“先锋桥头堡”。不改任何数据面驱动、不刷 Flash，把 OpenWrt 内核 Rust 正式链路与首个编译期安全证明 Rust `.ko` 送上 XR1710G 真机。

### 1.1 OpenWrt 构建链路精确变更（修复 A1）

本仓 [Config.in](file:///home/lishujun/projects/xr1710g-npu-moonshot/toolchain/Config.in#L334-L441)（内核 Rust 块 [L419-L441](file:///home/lishujun/projects/xr1710g-npu-moonshot/toolchain/Config.in#L419-L441)）、[kernel.mk](file:///home/lishujun/projects/xr1710g-npu-moonshot/include/kernel.mk#L137-L145)、[rust-values.mk](file:///home/lishujun/projects/xr1710g-npu-moonshot/include/rust-values.mk)、[tools/rust/Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/rust/Makefile#L123-L194) 与 [tools/bindgen/Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/bindgen/Makefile) 已内置完整内核 Rust 支持。正式启用必须满足以下完整最小配置：

1. **`.config` 完整最小集合（关键修复：`RUST_TOOLCHAINOPTS` 门控）**：
   - `CONFIG_DEVEL=y`（当前 `.config:410` 已启用）
   - **`CONFIG_RUST_TOOLCHAINOPTS=y`**（当前 `.config:446` 未启用；缺失会导致 `oldconfig` 丢弃 `RUST_TOOLCHAIN_HOST`/`KERNEL_RUST`/`BUILD_BINDGEN` 并回落 `RUST_TOOLCHAIN_NONE`）
   - `CONFIG_RUST_TOOLCHAIN_HOST=y`（复用宿主机已装精确同版 `rustc 1.99.1`，`CONFIG_RUST_TOOLCHAIN_HOST_PATH=""` 自动取 `PATH` sysroot）
   - `CONFIG_KERNEL_RUST=y`、`CONFIG_BUILD_BINDGEN=y`、`CONFIG_RUST_PANIC_IMMEDIATE_ABORT=y`、`CONFIG_RUST_PREFER_DYNAMIC=y`（全局默认；单包如 `xr-box` 通过 `RUST_PREFER_DYNAMIC:=0` 独立覆写为静态链接）
   - 保持既有 `CONFIG_USE_LLVM_BUILD=y`（`.config:450`，复用 `staging_dir/host/llvm-bpf/lib/libclang.so.22.1.3`）
2. **`dl/` 预置与确定性校验**：
   - 即使在 `CONFIG_RUST_TOOLCHAIN_HOST=y` 模式下，[tools/rust/Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/rust/Makefile#L123-L140) 仍会解包 `rust-src` 与 `llvm-tools`。为避开 `static.rust-lang.org` 慢网阻塞，预置以下精确文件并走 OpenWrt 原生 SHA256 校验：
     - `dl/rust-src-1.99.1.tar.xz`
     - `dl/llvm-tools-1.99.1-x86_64-unknown-linux-gnu.tar.xz`
     - `dl/bindgen-cli-0.73.2-vendor.tar.zst`
3. **合规钩子检查**：
   - 确保 `$(TOPDIR)` 及所有上级目录均不存在 **`.cargo/config`** 或 **`.cargo/config.toml`**（完整满足 [tools/rust/Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/rust/Makefile#L48-L58) `Host/CheckCargoConfig` 钩子）。
4. **AN7581 内核配置变更（[config-7.4](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/airoha/an7581/config-7.4#L394)）**：
   - 删除过期行 `CONFIG_RUSTC_LLVM_MAJOR_VERSION=0`；
   - 显式设置 `CONFIG_RUST=y`（`CONFIG_RUST_OVERFLOW_CHECKS=y` 已在 [generic/config-7.4](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/generic/config-7.4#L6221) 默认打开）；
   - **严禁启用**：`CONFIG_DEVMEM`、`CONFIG_RUST_KERNEL_DOCTESTS`、`CONFIG_RUST_DEBUG_ASSERTIONS`、`CONFIG_SAMPLES_RUST`；
   - **保持 GCC 15.3.0（`CONFIG_CC_IS_GCC=y`）不变**。

### 1.2 `xr1710g-silicon-probe-rust` 落地设计（修复 A2 与对齐断言）

对标现役 268 LOC C 实现 [xr1710g_silicon_probe.c](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/xr1710g-silicon-probe/src/xr1710g_silicon_probe.c) 与 [Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/xr1710g-silicon-probe/Makefile)，遵循仓库 OpenWrt `-rust` 命名惯例（对齐 [netdevices.mk](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/linux/modules/netdevices.mk#L403-L421) `phy-ax88796b-rust`），新增并行包 `package/kernel/xr1710g-silicon-probe-rust`（保留旧 C 包直至真机验证通过）：

- **修正原型与契约的两处缺口（落地前必改）**：
  1. **DebugFS 目录名对齐 C 版**：scratch 原型 [xr1710g_silicon_probe_rs.rs](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/scratch/probe-rs/xr1710g_silicon_probe_rs.rs#L245) 使用了 `Dir::new(c"xr1710g_silicon_probe_rs")`；正式包必须改为 **`Dir::new(c"xr1710g_silicon_probe")`**，确保路径 100% 匹配 `/sys/kernel/debug/xr1710g_silicon_probe/status`；
  2. **补齐 4 B 对齐编译期断言**：scratch 原型 `const _` 块仅断言了 HL-07 禁区不重叠与 `offset + 4 <= window`；正式包必须补充 **`assert!(b.regs[j].offset % 4 == 0)`**；
  3. **与旧 C 包互斥规则**：因 C/Rust 两版共享同一 debugfs 目录路径，不可同时加载——在包定义中添加 `CONFLICTS:=kmod-xr1710g-silicon-probe`（并在 bench 流程中要求 `rmmod` 旧模块后再 `insmod` 新模块）。
- **其他保持不变的约束**：
  - 模块参数 `allow_raw`（`bool`，默认 `false`），无 `AUTOLOAD`，仅手工 `insmod` 且仅在读取 debugfs 时采样；
  - `#[forbid(unsafe_code)] mod policy` 静态证明 5 个 HL-07 禁区（`0x1fbf0000..0x1fbf0800`、`0x1fbf8000..0x1fbf8300`、`0x1fa5a000..0x1fa5d000`、`0x1fbe3400..0x1fbe3500`、`0x1fc00000..0x1fc80000`）交集为空；
  - `ReadOnlyWindow` RAII 只读封装不暴露写方法、`Drop` 必调 `iounmap()`，全模块仅 3 处 `unsafe`；
  - OpenWrt 包要点：`DEPENDS:=@TARGET_airoha_an7581 @KERNEL_RUST`，`KCONFIG:=CONFIG_DEBUG_FS CONFIG_RUST`，`Kbuild` 为 `obj-m := xr1710g_silicon_probe_rust.o`。

### 1.3 Stage K1 退出门禁（K1-G1 ~ K1-G6）

| 门禁 | 量化标准与验证方法 |
|---|---|
| **K1-G1 全量编译通过** | 完整 OpenWrt 编译（`tools/rust`、`tools/bindgen`、`kernel`、`mt76`/`mt7996e`、`airoha_eth`、`xr1710g-silicon-probe-rust`）exit 0；Rust 0 警告，C 0 新增警告（`mt76` 既有 3 条 `modpost: missing MODULE_DESCRIPTION()` 单独记录） |
| **K1-G2 体积与内存复测** | **完整 OpenWrt `Image`** 相对 C 基线净增 `<= 640 KiB`；上机实测 `/proc/meminfo` `MemTotal` 相对 C 基线变化 `<= 1 MiB`（并记录 XR1710G 真实 `MemTotal` 基线值） |
| **K1-G3 基线业务无损 [HIL]** | RAM-only TFTP 启动后，三频 Wi-Fi 7（2.4G/5G/6G）、双 10G PHY、现有 NPU offload 实测与 C 基线等价，0 PCIe AER / 0 oops |
| **K1-G4 探针真机等价 [HIL]** | `insmod xr1710g_silicon_probe_rust.ko` → `cat /sys/kernel/debug/xr1710g_silicon_probe/status`：SOE `0x1fbfa000` 读数与 C 版逐寄存器一致，HSDMA/GDMA 默认 `skipped`，`rmmod` 后 dentry 清理且无映射泄漏 |
| **K1-G5 编译期负面测试** | 负面用例分别改指 `0x1fc00000`（PCIe 禁区）、`offset = 0x200`（越窗）、`offset = 0x002`（非 4 B 对齐），3 项均必须在编译期报错拒绝通过 |
| **K1-G6 回滚演练 [HIL]** | `rmmod` Rust 版后可无痛加载原 C 版 `.ko`；关闭 `CONFIG_KERNEL_RUST` 可一键回退 C-only 镜像 |

---

## 2. Stage K2：纯 Rust 受控 NPU 通道 `airoha_npu_ctl_rust.ko`（修复 A3 与 A4）

> **原型边界说明**：`scratch` 原型 [airoha_npu_ctl_rs.rs](file:///home/lishujun/.gemini/antigravity/brain/a4a12ad6-5fb0-40d3-9e5a-1c7de971a8b9/scratch/npu-ctl-rs/airoha_npu_ctl_rs.rs)（`13.25 KiB` `.ko`，设备名 `/dev/airoha-npu-ctl-rs`）仅验证了 Linux 7.4 `miscdevice + ioctl + UserSlice + debugfs` 编译链路，内部仅用内存 shadow 数组，**尚未接入 `airoha_npu.c` 原语、`CAP_NET_ADMIN`、CRC32/version/generation 或宿主机单测**。以下为 Stage K2 正式落地规格。

### 2.1 三通道极简协议面与权限设计

| 通道 | 内核 Rust 抽象与路径 | 职责 | 权限与安全护栏 |
|---|---|---|---|
| **命令与事务面** | `kernel::miscdevice` + `ioctl` + `uaccess::UserSlice`（`/dev/airoha-npu-ctl`） | 读写白名单 MIB、发送受限 Mailbox 命令、写入受控 FastTable/AOT DRAM 槽位、读取白名单只读遥测/黑匣子窗口 | 在 **`open()` 入口与所有写类 `ioctl()`** 通过 TCB 封装调用 `bindings::capable(CAP_NET_ADMIN)`（非特权直接返回 `-EPERM`）；定长 `#[repr(C)]` 结构 + `magic`/`version`/`generation`/`crc32` 校验全在 `#[forbid(unsafe_code)] mod ctl_core` |
| **异步事件面** | `kernel::net::netlink`（multicast group `airoha-npu-evt`）+ `kernel::workqueue` | 经 C notifier 桥订阅 `airoha_npu_register_{wdt,event}_notifier`（`blocking_notifier_call_chain`），投递至 `workqueue` 解耦锁序后再向用户态组播 WDT/W3/eMLSR/Hart6 事件（Q8 聚合待 N2/N3 固件实现后接入） | 零轮询唤醒用户态，clean 档唤醒频次目标 `= 0` |
| **只读观测面** | `kernel::debugfs`（`/sys/kernel/debug/airoha_npu_ctl/`） | 导出只读协议版本、命令/拒绝计数、最近一次 MIB/事件摘要 | 严禁通过 debugfs 开放任何写寄存器或写 DRAM 入口 |

### 2.2 精确 MIB 白名单（对齐现役 [npu_regs.h](file:///home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/npu_regs.h#L19-L62)）

- **C 层与 Rust `ctl_core` 双层强制拒绝**：`MIB0`/`MIB8..12`/`MIB21`（启动与配置寄存器）、`MIB14`（B6 故障注入，生产默认禁用）、`MIB23`（stock 保留，永不触碰）；
- **ABI v1 现役白名单**：
  - **只读（R）**：`MIB13, 15, 16, 17, 20, 24, 25, 26, 27(legacy RO), 28, 29`；
  - **受控写（W）**：`MIB13`（强制高字节 `0xA5` magic + 保留位 0 + 全字段掩码校验）、`MIB15`（W3 self-heal ctl）、`MIB18`（FT cmd phys）、`MIB19`（FT doorbell）、`MIB22`（tunnel ext cmd）；
- **ABI v2 预留（当前固件未定义，待 N2/N3 协商启用）**：`MIB30`（`DP_Arena`/扩展控制，v1 模式下拒绝读写）。

### 2.3 `airoha_npu.c` 完整最小导出原语（诚实预算：`<= 160 LOC` C diff）

现役 [airoha_npu.c](file:///home/lishujun/projects/xr1710g-npu-moonshot/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/airoha_npu.c#L1579-L1686) 已导出 7 个符号，但 `airoha_npu_get(dev)` 要求调用方拥有带 `airoha,npu` phandle 的 DT 设备（独立 miscdevice 不具备）。因此 Stage K2 在 `airoha_npu.c` 补充 **5 类极薄 `EXPORT_SYMBOL_GPL` 原语**（零改动 PPE/Wi-Fi 热路径，总 C diff 预算 **`<= 160 LOC`**）：

1. **独立生命周期获取/释放**：`struct airoha_npu *airoha_npu_ctl_get(void)` / `void airoha_npu_ctl_put(struct airoha_npu *npu)` —— 通过 mutex 保护的已 probe NPU 实例指针 + `try_module_get(THIS_MODULE)` + `get_device(npu->dev)`，卸载时对称释放；
2. **双层白名单 MIB 读写**：`int airoha_npu_ctl_mib_rw(struct airoha_npu *npu, u32 mib_idx, bool write, u32 *val)` —— 在 C 侧亦强制检查读写白名单位图后再经 `npu->regmap` 访问；
3. **受限 Mailbox 发送**：`int airoha_npu_ctl_send_msg(struct airoha_npu *npu, int func_id, void *req, u32 req_len, void *rsp, u32 rsp_len, gfp_t gfp)` —— 包装 `static __airoha_npu_send_msg`，硬限制载荷 `<= 256 B`；
4. **窗口白名单受控 DRAM 读写**（沿用 `airoha_npu_emlsr_dram_ptr` 的 `priv->fw_res` 越界检查，绝不开放整块 10 MiB `fw_res`）：
   - `int airoha_npu_ctl_dram_copy_ro(struct airoha_npu *npu, enum airoha_npu_ro_win win, u32 off, void *dst, size_t len)` —— 仅允许读 TLM ring（`0x841A0000..0x841A4000`）、TR-471 页（`0x841A4000..0x841A5000`）、共享状态窗（`0x841A5000..0x841ACA00`）与 NDBG 只读区；
   - `int airoha_npu_ctl_dram_write_slot(struct airoha_npu *npu, enum airoha_npu_wr_win win, u32 off, const void *src, size_t len)` —— 仅允许写 64 B 对齐的 FastTable 命令槽（位于 `0x84000000..0x841FFFFF` 专属区且严格避开固件 `.text`/栈）与 AOT 槽位（`0x84180000..0x841A0000`），以及 ABI v2 协商后的 `DP_Arena`；
5. **Notifier 回调桥**：极薄 C/FFI 适配器向既有 `airoha_npu_register_{wdt,event}_notifier` 注册回调，将 `(event_type, payload)` 投递给 Rust `workqueue` 广播。

### 2.4 `npu-abi-spec` 在 Kbuild 中的零魔改接入路径（修复 A4）

Linux 7.4-rc4 的 `scripts/Makefile.build` 仅提供单 crate `%.rs -> %.o` 规则，不支持 Cargo 式 `--extern` 链接外部 crate，但原生支持单 crate 多模块文件（如内核内 `drivers/android/binder/`）。落地机制如下：

- `npu-abi-spec` 从 N0 起严格保持 **`#![no_std]`、`#![forbid(unsafe_code)]` 且零第三方 crate 依赖（仅依赖 `core`）**；
- `package/kernel/airoha-npu-ctl-rust/Makefile` 在 `Build/Prepare` 阶段将 `zeroos-npu-rs/crates/npu-abi-spec/src/` 原样同步到 `$(PKG_BUILD_DIR)/abi_spec/` 并校验 SHA256 与工作区源码逐字节一致；
- `airoha_npu_ctl_rust.rs` 直接通过 `#[forbid(unsafe_code)] mod abi_spec;` 编译该模块树——无需改动任何内核 Kbuild 规则即可实现真正的四端单源。

### 2.5 Stage K2 退出门禁

- **K2-G1**：`ctl_core` + `abi_spec` 在宿主机跑通 100% 单元测试（覆盖 MIB 读写白名单/黑名单、MIB13 全字段掩码与坏 magic、坏 CRC32、超长载荷、越界 DRAM 窗口）；
- **K2-G2**：`airoha_npu.c` 新增 C diff `<= 160 LOC` 且 0 改动 PPE/Wi-Fi 热路径；`airoha_npu_ctl_rust.ko` Rust unsafe TCB `<= 120 LOC`；
- **K2-G3 [HIL]**：`CONFIG_DEVMEM=n`；真机 RAM-only 测试非特权用户 `open("/dev/airoha-npu-ctl")` 返回 `-EPERM`；`CAP_NET_ADMIN` 读取白名单 MIB、写受控槽位并经 netlink 组播收到 WDT/event 通知。

---

## 3. Stage N0–N3（核心主战）：AN7581 NPU 固件全量纯 Rust 重写（`ZeroOS-NPU-rs`）

### 3.1 精确代码盘点与死代码剔除口径

实核 `.npu-moonshot-tmp/ClankerNPU/` 与 `AN7581_MT7996_eagle` 构建产物：
- 现役 `ClankerNPU` 纯 C/H/S 为 **`29,620 LOC`**（计入 `Makefile` 117 行 + `link.ld` 129 行共 `29,866 LOC`），全树共 **`550` 条 `#if*`** 预处理条件指令；
- 其中 5 个 KITE/AN7583/非 Eagle 文件（`npu_dba.c` 2,178 + `npu_wifi_rx.c` 939 + `npu_wifi_kite.c` 605 + `npu_wifi_ba.c` 380 + `npu_wifi_fwd.c` 350）合计 **`4,452 LOC`**，在最终 `--gc-sections` 链接后的 Eagle 镜像中为 0 字节（对象级残留的 `npu_wifi_rx.o` 16 B 与 `npu_wifi_fwd.o` 512 B `.bss` 均被链接器丢弃）；
- XR1710G 单平台实际需重写 **28 个有链接代码的活跃 C 模块**（不含 data-only 的 `npu_globals`；实编总 `.text = 84,602 B`）+ **现役 2 个汇编文件**（`crt0.S` 139 行 + `npu_op_entry.S` 279 行，有效非空行约 335 行；现役 trap 逻辑位于 `npu_main.c` / `npu_op_entry.S`）。

### 3.2 11-Crate Workspace 布局（统一计数口径与 Hart 归属）

共 **11 个 Crate** = **`npu-abi-spec` + 8 个业务 Crate（合计 9 个 `#![forbid(unsafe_code)]`）** + **`an7581-npu-hal`（唯一冻结 Rust TCB）** + **`npu-firmware`（顶层镜像组装）**：

```text
zeroos-npu-rs/
├── Cargo.toml                     # opt-level="z", lto="fat", panic="abort", codegen-units=1
├── .cargo/config.toml             # target = "riscv32imc-unknown-none-elf", rustflags = ["-C", "target-feature=+zicsr,+zifencei"]
├── crates/
│   ├── npu-abi-spec/              # [1/9 #![forbid(unsafe_code)]] #![no_std] 0 外部依赖：四端唯一真相源 + C _Static_assert 生成器
│   ├── npu-sram/                  # [2/9 #![forbid(unsafe_code)]] 25 块 Buffer SRAM(487,008 B) + 32K Data SRAM + 2M DRAM 编译期布局证明
│   ├── npu-mbox-abi/              # [3/9 #![forbid(unsafe_code)]] 34 SET / 11 GET Wi-Fi Mbox + PPE HWNAT + 现役 MIB(+目标 N2/N3 Q8/MIB30)
│   ├── npu-ppe-bridge/            # [4/9 #![forbid(unsafe_code)]] PPE FOE 16K + Bridge 8ch 4-Patch + TDMA + Host Adaptor
│   ├── npu-qos-aqm/               # [5/9 #![forbid(unsafe_code)]] AN7581 紧凑 24 KiB STA-QLimit/AQM(type 41) + L4S ECN
│   ├── npu-eagle-wifi/            # [6/9 #![forbid(unsafe_code)]] Hart1 ERXD / Hart2 ETXF / Hart3 EC3L / Hart4 ERFL / eMLSR / BufID
│   ├── npu-tunnel-acl/            # [7/9 #![forbid(unsafe_code)]] Hart5/7 隧道 + 扩展隧道(type 140)/分片 + FastTable 16K SipHash + Hart7 TR-471
│   ├── npu-supervisor/            # [8/9 #![forbid(unsafe_code)]] Hart0 W3 50ms 自愈 + Hart6 operator/BYPASS/TLM/AOT(+目标 DP_Arena，0 运行时 AI)
│   ├── npu-runtime/               # [9/9 #![forbid(unsafe_code)]] 8-Hart 确定性静态主循环与中断分发
│   ├── an7581-npu-hal/            # [10/11 唯一冻结 Rust TCB: <= 650 LOC, <= 55 unsafe] MMIO/CSR/Fence/0xFC2/HwMutex/DmaRing
│   └── npu-firmware/              # [11/11 顶层镜像组装] #![no_std] #![no_main] + link.ld + asm/{crt0.S, npu_op_entry.S, trap.S(新拆设计)}
└── host-tests/npu-sim-tests/      # #![forbid(unsafe_code)] x86_64 8-Hart 软件总线仿真 + vs ClankerNPU 差分 + proptest
```

### 3.3 `an7581-npu-hal` 六条 Soundness 铁律（修复 A5）

1. **8-Hart 编译期独占劈分（`HartContext<const H: u8>`）**：每核只持有编译期合法的外设与 Ring 切片，跨核误写他人队列直接编译报错；
2. **HW Mutex 编译期防别名 + 防重入（`HwMutex<const ID: u8, const HART_MASK: u8, T>`）**：[platform.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/docs/platform.md) 记录硬件 hart 字段仅 2 bit（Hart4–7 别名 Hart0–3），故用 `const assert!` 禁止 `HART_MASK` 同余置位；`HartLockToken<H>` 独占可变借用从语法层封死同核重入；`Drop` 自动 `fence + HW_MUTEX_REL`；
3. **带边界证明的 MMIO（`HifMmioBase<const HIF: u8>`）**：来自宿主 Mailbox 的 MT7996 HIF 基址必经非零、4 B 对齐、HIF0/HIF1 窗口范围校验，防止非法地址引发 PCIe AER `CmpltTO`；
4. **`fence` 与厂商 `0xFC2` D-Cache 失效指令类型化**：`UncachedDmaSlice` 自动处理 uncached 映射与门铃前 `fence`；`CachedDmaSlot<N>` 仅经 `.invalidate_and_read()` 执行 64 B 行步进 `.insn i 0x73, 0, x0, {addr}, -62` + `fence`；
5. **软件 ISA 约束：禁用 RV32A + 显式开启 `zicsr`/`zifencei`（修复 A5）**：[platform.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/docs/platform.md#L132) 实录硅片为 `RV32IMAC`（但 AMO/LR 在 uncached DRAM alias 会 fault），且 Rust 内置 `riscv32imc-unknown-none-elf` 的 `features` 仅含 `+m,+c,+forced-atomics`（缺 CSR/FENCE.I 扩展）。因此 N0 必须显式配置 **`-C target-feature=+zicsr,+zifencei`**（或等价自定义 target JSON）以支持 `mcycle`/`mhartid`/`mstatus` 等 CSR，并**新增独立 CI `objdump` 扫描门禁**断言目标 ELF 中 `amo*`/`lr.w`/`sc.w` = 0；
6. **S0 热路径 `0 panic` + `.text.hot <= 8,192 B`**：2 的幂掩码/受限索引消除越界检查，`#[panic_handler]` 为 2 指令 trap（0 `core::fmt` 进入 `.rodata`）；N0 **新增 CI 符号表门禁**强制断言热路径对 `core::panicking::*` 与 `core::fmt::*` 引用 = 0（现役 C 固件 `.text.hot = 3,052 B`，phase2 门禁已有 `HOT_TEXT_LIMIT=8192`，但无 panic 符号扫描）。

### 3.4 双模 ABI、内存收紧（修复 A8）与四阶段 NPU 迁移（N0 → N3）

- **`abi-v1-compat`（N0/N1 默认）**：100% 兼容现役 `airoha_npu.c` + `mt7996/npu.c`，可 drop-in 替换 `en7581_MT7996_npu_{rv32,data}.bin` 做 1 秒热切换 A/B 对比；
- **`abi-v2-ext`（N2/N3 协商启用，以下均为待实现目标而非现状）**：补齐 `tlm_sample()` 生产者通路（现役零调用、live `rx=0`）、DRAM 批量命令环、Q8 事件聚合（`>= 64` 条或 `>= 10 ms`，现役 `npu_w3.h` 仅有未使用 `coalesce` 字段）、`MIB30` 与 `DP_Arena`（`0x84040000..0x84140000`），并经 `airoha_npu_ctl_rust.ko` 唤醒休眠的 AN7581 紧凑 AQM（`type 41`）、FastTable（`16 KiB`）与 `tunnel_ext`（`type 140`）；
- **链接脚本收紧交付项（修复 A8）**：现役 [link.ld](file:///home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/link.ld#L59) 已断言 `__bss_end < 0x3E904000`（AN7581 phase3）与 `__bss_end + 0x1000 <= 0x3E907800`（`.sram_priv` 止于 `0x3E908000`），但 [link.ld](file:///home/lishujun/projects/xr1710g-npu-moonshot/.npu-moonshot-tmp/ClankerNPU/link.ld#L122-L123) 与 [test_phase3_whitepaper_gates.py](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/test_phase3_whitepaper_gates.py#L187-L188) 仍只断言 DRAM `<= 0x84180000`（当前实值 `__image_end = 0x8401743c`、`__stack7 = 0x84037440` 满足新界但无硬断言）。**N0 明确交付**：在 `link.ld` 新增 `ASSERT(__stack7 <= 0x84040000)` 与 `ASSERT(__image_end <= 0x84040000)`，并同步更新 `test_phase3_whitepaper_gates.py`。

| 阶段 | 交付内容 | 硬门禁 |
|---|---|---|
| **N0（1 周）** | `npu-abi-spec`（生成 `airoha_npu_abi_gen.h`）+ `npu-sram` + `npu-mbox-abi` + 最小 `an7581-npu-hal`（含 `+zicsr,+zifencei`）+ `link.ld` 收紧 `<= 0x84040000` + LLVM vs GCC `.text.hot` 8 KiB I-Cache 实测 | 过 [test_phase2_eagle_gates.py](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/test_phase2_eagle_gates.py)（26 tests）+ **新增 CI 脚本**（`.text.hot <= 8,192 B`、0 RV32A、0 `core::panicking`、`<= 0x84040000`） |
| **N1（2–3 周）** | `npu-eagle-wifi` + `npu-qos-aqm`（0 `unsafe`），双轨替换 `ClankerNPU` Eagle 核心 | 先过 `NPUTX=0`（Gate 2C）再过 `NPUTX=1`（Gate 3）[HIL]；H2 `<= 1,194 cycles/帧`（**[同族推算/待 HIL]**：AN7583/MT7993 延迟型 AQM，600 kpps@800 MHz 占 89.55%，S0 `<= 90%`）；0 PCIe AER |
| **N2（3–4 周）** | `npu-ppe-bridge` + `npu-tunnel-acl`（含 Hart7 TR-471 / 隧道 / 分片 / FastTable，0 `unsafe`）；接通 `tlm_sample()` 生产者与 `abi-v2-ext` | Buffer SRAM 精确 `487,008 B`（余 `4,512 B`，扣 4 KiB guard 余 `416 B`）；B0（ZC0）与 B1–B7（`bench_b1_b7.py`）10G 消融及 B4 压测全绿 [HIL] |
| **N3（2–3 周）** | `npu-supervisor` + `npu-runtime` + `npu-firmware`，**彻底移除 C 固件依赖**，产出 100% 纯 Rust 自举镜像 | 过更新后的 [test_phase3_whitepaper_gates.py](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/test_phase3_whitepaper_gates.py) + 72 h soak [HIL] + Hart6 BYPASS [HIL] + `xr-cert` 签发 Zero-CPU Certificate |

---

## 4. MT7996 与稳定数据面底座（M5 黄金分割 · 修复 A6 与补丁分组）

宿主机 `bindings_generated.rs` 核验确认 `ieee80211_hw`、`cfg80211`、`dma_map_single`、`airoha_npu` 均为 **0 绑定**，且 `rust/kernel/` 尚无 `net_device`/`sk_buff`/`napi`/`page_pool` 安全高级抽象；稳态 Wi-Fi 数据面在 NPU+PPE 闭环，因此 **MT7996 + `mt76` + `mac80211` + `airoha_eth` + `airoha_ppe` 维持上游 C**，落地三项精准治理：

1. **三端 ABI 编译期锁死**：将 `npu-abi-spec` 生成的 `airoha_npu_abi_gen.h`（全量 C11 `_Static_assert(sizeof/offsetof)`）接入 `mt7996/npu.c` 与 `airoha_npu.c`，彻底终结静默偏移错配；
2. **`package/kernel/mt76/patches/`（实核 30 补丁 / 7,322 行）三层瘦身治理**：
   - *Layer 1 上游回推层*：
     - 硬件韧性与锁安全：`0028`/`0030`/`0039`/`0041`（PCIe AER / `bus_hung` 熔断 / L1 SER）、`0029`（TXWI/beacon/NPU RCU 锁修复）；
     - TX 回收与射频/温控/统计：`0005`/`0006`（TX free 部分批次完成与丢失 token 回收）、`0003`（MCU station 统计）、`0022`（OF thermal zones）、`0036`/`0037`（EHT 速率控制与 320 MHz BF 回退）；
   - *Layer 2 NPU 协同层*：收敛至 `mt7996/npu.c` 最小边界；注：`0034` 新增的 `npu_bypass_5g_with_6g` 模块参数**默认 `false`（opt-in）**，不显式打开不影响现役卸载，待 N1/N3 根治原固件问题后 HIL 评估卸载该权宜补丁；
   - *Layer 3 2 GiB 低窗 DMA 性能治理（修复 A6）*：现役 [an7581.dtsi](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/airoha/dts/an7581.dtsi#L63-L69) 的 `npu_dma`（12 MiB）是 `shared-dma-pool`（`no-map`），内核走 `dma_init_coherent_memory()` **bitmap 分配器**（非 `gen_pool`）。步骤：① 先在 XR1710G 上实测 `npu_dma` coherent pool 实际分配水位与 SWIOTLB bounce 真值；② 再以 **[外部 RFC 证据 `[B]` / 待本机 HIL 验证目标]** 评估上游 RFC 方案（外部 W1700K/EN7581 RFC 测试显示 `mt76` 约占 `10.7 MiB`、16 MiB 池落 `0xbf000000–0xbfffffff`、可消除约 22% host-path Wi-Fi TX SWIOTLB 掉速）；③ **前提锁定**：`MemTotal` 净减 `4 MiB` **仅在将现有 12 MiB `npu_dma` 原地替换扩容为 16 MiB 时成立**（若保留 12 MiB 并另加 16 MiB 池则会净减 16 MiB）。
3. **远期观察项**：待未来 Linux 上游具备原生 `kernel::net` 与流式 DMA 安全抽象后，再评估 `mt7996/npu.c` Rust 化（不纳入当前阶段承诺）。

---

## 5. Stage U1–U2：OpenWrt 用户态纯 Rust `xr-box` 与离线工具链（修复 A7 与静态链接冲突）

### 5.1 现役用户态 shell 债实核清单（总计 `4,362 LOC`）

| 现役资产 | 实测规模 | 现况与痛点 | `xr-box` / 离线工具对应目标 |
|---|---:|---|---|
| [package/utils/npu-moonshot/](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/npu-moonshot/) 四件套（`npu-moonshot-ctl` 1,258 + `npu-moonshot-soe-ipsec` 901 + `npu-moonshot-dae-guard` 668 + `common.sh` 266） | **3,093 LOC** | 高频 `$()` 子进程调用，缺强类型状态机与原子回滚 | `xr-box ctl` / `xr-box npud`（直连 `/dev/airoha-npu-ctl` + netlink 组播，0 shell fork） |
| `target/linux/airoha/an7581/base-files/etc/init.d/` 三脚本：`qdma-irq-affinity`（273，一次性启动脚本）、`pcs-carrier-recover`（186，开机延迟 180 s 后最多重试 2 次即退出的后台恢复脚本）、`airoha_fan`（24，procd 包装，实际轮询在 C `airoha-fan-monitor`） | **483 LOC** | 逻辑分散在 shell 与独立小工具间，错误处理与可观测性不统一 | `xr-box irq` / `xr-box pcs` / `xr-box fan`（统一收编为单二进制子命令） |
| `base-files/etc/hotplug.d/{firewall,ieee80211,iface,net}/*`（**精确 10 个脚本**） | **786 LOC** | 接口/网卡事件风暴时反复拉起多级 subshell | `xr-box hotplug`（单进程毫秒级收口） |
| [tools/npu-aot/](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-aot/) 与 `tools/npu-re/` | Python | `tools/npu-aot/` 已有 verifier/容器/SHA-256/CRC32 与离线测试，缺的是密码学签名发布链与自动化证书工具 | `xoc`（补齐密码学签名发布链）+ `xr-cert`（新建 Zero-CPU Certificate JSON 签发器） |

> [!NOTE]
> 现有 [xr1710g_flow_cls.bpf.c](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/network/utils/xr1710g-flow-classifier/src/xr1710g_flow_cls.bpf.c) 仅 **174 LOC**（内核 BPF 程序维持不动），其用户态现役为 shell init 加载器（148 LOC），可按需在 U2 纳入 `xr-box`。

### 5.2 `xr-box` 工程规格与 cgroup2 落地步骤（修复 A7 与 `RUST_PREFER_DYNAMIC` 冲突）

- **静态无依赖构建**：全局 `#![forbid(unsafe_code)]`；`package/utils/xr-box/Makefile` 显式声明 **`RUST_PREFER_DYNAMIC:=0`**（利用 [rust-values.mk](file:///home/lishujun/projects/xr1710g-npu-moonshot/include/rust-values.mk#L233-L236) 的单包覆写机制，消除与全局 `CONFIG_RUST_PREFER_DYNAMIC=y` 引入 `libstd-rust` 依赖的矛盾），配合 `CONFIG_RUST_PANIC_IMMEDIATE_ABORT=y` + LTO 实现单多调用静态二进制、0 额外运行时依赖；
- **cgroup2 挂载与切片落地（U1 新增显式交付）**：本仓 `.config` 已开启 `CONFIG_KERNEL_CGROUPS=y`（含 `PIDS`/`CPUACCT`/`SCHED`/`BPF`），但 OpenWrt 默认不挂载 cgroup2 亦无切片。Stage U1 显式交付 `xr-cgroup2` 启动脚本挂载 `/sys/fs/cgroup`（v2 unified）并创建 `ctl.slice` 与 `obs.slice`；
- **`xr-npud` 资源目标（显式标注为 U1 新设计目标，待 HIL 实测）**：常驻 RSS `< 8 MiB`、clean 档占空比 `< 0.001 CPU-s/s`（作为既有 v3 clean 档整机 4 核预算 `U_cp <= 0.008 CPU-s/s` / `I_task >= 99.8%` 的子预算；注：既有 `live2_head.txt` 的 `99.884%` 为 7.5 h 含 boot/iperf/hostapd 的低负载均值，clean 基线须在 U1 独立复测）；
- 实现 `plan → diff → apply → health-probe → auto-rollback` 策略闭环，消费 `airoha_npu_ctl_rust.ko` 组播事件自动抓取黑匣子快照。

---

## 6. 端到端联合路线图与总验收门禁（G0–G12）

```mermaid
flowchart LR
  K1["Stage K1 (3-5 天)\nOpenWrt CONFIG_RUST_TOOLCHAINOPTS+HOST+KERNEL_RUST\n+ xr1710g_silicon_probe_rust 上机 HIL"] --> K2["Stage K2 (1-2 周)\nairoha_npu.c <=160 LOC 原语\n+ airoha_npu_ctl_rust.ko"]
  K1 --> N0["Stage N0 (1 周)\nnpu-abi-spec 四端契约 + +zicsr,+zifencei\n+ link.ld <=0x84040000 + 8K I-Cache 闸门"]
  K2 --> U1["Stage U1 (1-2 周)\ncgroup2/slice + xr-box 骨架\n+ xr-npud 接管 npu-moonshot-ctl"]
  N0 --> N1["Stage N1 (2-3 周)\nnpu-eagle-wifi + npu-qos-aqm\nNPUTX=0/1 HIL A/B"]
  N1 --> N2["Stage N2 (3-4 周)\nnpu-ppe-bridge + npu-tunnel-acl(含 TR-471)\n10G 消融 + 接通 TLM/AQM/FastTable"]
  U1 --> N2
  N2 --> N3["Stage N3 + U2 (2-3 周)\n全量纯 Rust 自举 NPU 固件\n+ xoc 签名链 + xr-cert + 72 h soak"]
```

### 全栈总门禁清单（G0–G12，区分现状与待建目标）

| 编号 | 门禁要求 | 现状与验收手段 |
|---|---|---|
| **G0** | 诚实 `0 unsafe` 分层：8 NPU 业务 crate + `npu-abi-spec`（共 9 个）+ `xr-box`/`xoc`/`xr-cert` 全量 `#![forbid(unsafe_code)]`；`an7581-npu-hal <= 650 LOC`（`<= 55 unsafe`）；内核 Rust 业务子模块 `#[forbid(unsafe_code)]`（探针 TCB 3 行 unsafe，ctl TCB `<= 120 LOC`） | **[目标门禁]** `cargo-geiger` + Kbuild 编译门禁 |
| **G1** | 完整 OpenWrt `CONFIG_KERNEL_RUST=y` 构建 `Image` 增量 `<= 640 KiB`；`mt7996e.ko` 0 新增告警且真机零回归 | **[K1 复测 + HIL]** 全量编包 + `modinfo` + RAM-only 实测（注：scratch 实测为 +514.0 KiB） |
| **G2** | `xr1710g_silicon_probe_rust.ko` 目录名 `/sys/kernel/debug/xr1710g_silicon_probe/status` 与 `offset % 4 == 0` 断言齐备；编译期 HL-07 证明生效且真机读数等价 C 版 | **[K1 落地 + HIL]** 3 类负面编译测试 + UART-bench 真机对比 |
| **G3** | `CONFIG_DEVMEM=n`；`airoha_npu_ctl_rust.ko` C+Rust 双层白名单、`MIB13` `0xA5`+全掩码、CRC32、`CAP_NET_ADMIN`（`open()` + 写 `ioctl`）、窗口白名单 DRAM 读写 100% 拦截非法访问 | **[K2 新建 + HIL]** 宿主机单测 + 真机权限/异常 `ioctl` 测试 |
| **G4** | `npu-abi-spec` 四端单源：OpenWrt `Build/Prepare` 同步 `abi_spec` SHA256 一致；`airoha_npu_abi_gen.h` 全量 C11 `_Static_assert` 注入 `mt7996/npu.c` 与 `airoha_npu.c` 零报错 | **[N0/K2 新建]** CI 跨语言构建与哈希一致性校验 |
| **G5** | NPU 目标 `riscv32imc-unknown-none-elf` + `-C target-feature=+zicsr,+zifencei`，0 条 RV32A（`amo*`/`lr.w`/`sc.w`）指令 | **[N0 新增 CI]** `objdump` 自动扫描门禁（现役 phase2/3 脚本尚无此检查） |
| **G6** | `.text.hot <= 8,192 B`（现役 C 实测 `3,052 B`）且 S0 热路径 0 `core::panicking`/`core::fmt` 引用 | **[N0 新增 CI]** ELF section + 符号表扫描门禁 |
| **G7** | 内存铁律：Data SRAM `__bss_end < 0x3E904000` 且 `__bss_end + 0x1000 <= 0x3E907800`（`.sram_priv` 止于 `0x3E908000`）；Buffer SRAM `487,008 B`（+4 KiB guard 余 `416 B`）；DRAM 收紧 `__stack7/__image_end <= 0x84040000` | **[N0 收紧]** `npu-sram` 编译期断言 + 更新 `link.ld` 与 `test_phase3_whitepaper_gates.py` |
| **G8** | HW Mutex 编译期封死 `hart % 4` 别名与同核重入；`HifMmioBase` 阻断非法 HIF 地址 | **[N0/N1 实现]** Rust 类型系统 + `const assert!` |
| **G9** | 性能目标：H2 `<= 1,194 cycles/帧`（**[同族推算/待 HIL]**，600 kpps@800 MHz，S0 `<= 90%`）；B0/B1 10G 线速；验证 `npu_dma` 12→16 MiB 原地替换扩容是否消除外部 RFC 报告的 ~22% SWIOTLB 掉速 | **[待 HIL 实测]** 真机 `mcycle` + iperf3/B0–B7 2×2 消融 + coherent pool 统计 |
| **G10** | 0 运行时 AI；U1 落地 cgroup2 挂载与 `ctl.slice`/`obs.slice`；`xr-npud` clean 档 `< 0.001 CPU-s/s`、RSS `< 8 MiB`（服务整机 `U_cp <= 0.008` / `I_task >= 99.8%`） | **[U1 新目标 + HIL]** `perf` + cgroup2 计数 + 独立 clean 基线复测 |
| **G11** | 全程 RAM-only（0 Flash 写入），每阶段具备 1 秒热回滚至基线镜像/固件能力 | **[HIL]** 实机回滚演练记录 |
| **G12** | 72 h soak 0 WDT / 0 PCIe AER / 0 SRAM 泄漏，通过扩展后的 [test_phase3_whitepaper_gates.py](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/test_phase3_whitepaper_gates.py)，由新建 `xr-cert` 签发 Zero-CPU Certificate | **[N3/U2 目标 + HIL]** 实机 72 h 压测日志 + 签名 JSON |

---

## 7. 动工前确认项（确认后立即执行 Stage K1）

当前主仓库 `/home/lishujun/projects/xr1710g-npu-moonshot` **无已跟踪文件修改**（保留既有 4 个未跟踪目录 `docs/npu-moonshot/{refactor-v2,refactor-v3,reviews,xnr3}/`，本地分支 `exp/npu-moonshot-phase0` 领先上游 8 个提交）。请确认以下 3 项后启动 **Stage K1**：

1. **蓝图归档路径**：是否同意将本 v4.1 终稿归档至 `docs/npu-moonshot/rust-v4/xr1710g-rust-v4.1-master-blueprint.md`（保留历史 `xnr3`/`refactor-v3` 目录不动）？
2. **探针包命名与过渡方式**：是否同意遵循 OpenWrt 惯例并行新增 **`package/kernel/xr1710g-silicon-probe-rust`**（与现役 C 包共享 `/sys/kernel/debug/xr1710g_silicon_probe/status` 并以 `CONFLICTS` 声明互斥，待 RAM-only HIL 等价性通过后再决定下线 C 包）？
3. **OpenWrt Rust 工具链模式**：是否采用 **`CONFIG_RUST_TOOLCHAINOPTS=y` + `CONFIG_RUST_TOOLCHAIN_HOST=y`**（复用本机 `rustc 1.99.1` 并经镜像预置 SHA256 校验后的 `rust-src`/`llvm-tools`/`bindgen-cli` 压缩包）？
