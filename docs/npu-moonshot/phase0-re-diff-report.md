# Phase 0 实证报告：闭源固件 MMIO 测绘与开源工具链编译基线

> **执行分支**：`exp/npu-moonshot-phase0`（独立 worktree `/home/lishujun/projects/xr1710g-npu-moonshot`，基于 `origin/xr1710g` `70e119eef0`，零影响主工作区与其他分支）
> **验证日期**：2026-12-14

## 1. 闭源固件 `TLB7.7.0.0_v08` 静态 MMIO 互操作测绘结果

使用 `tools/npu-re/wrap_elf.py` + `llvm-objdump -d --triple=riscv32 --mattr=+m,+c` + `tools/npu-re/extract_mmio.py` 对仓库基线固件 `en7581_MT7996_npu_rv32.bin`（`125,832 B`，SHA-256 `7068a987...`）与 `en7581_MT7996_npu_data.bin`（`3,092 B`）进行静态寄存器访问提取，共解析 **1,304 处 MMIO 引用（234 个唯一寄存器地址）**：

| 子系统 | 地址区间 | 命中次数 / 唯一地址 | 实测首批指令定位（VMA） | 关键架构结论 |
| :--- | :--- | :---: | :--- | :--- |
| **Frame Engine / PPE / QDMA** | `0x1FB50000` / `0x1FB51000` / `0x1FB52000` | `391 + 208 + 17 = 616` | 最高频访问区 | 证实 NPU 深度直连 Frame Engine / PPE 数据面 |
| **CHIP_ID / Variant** | `0x1FB00000` | `359` (5 unique) | `0x1FB00064@8400020E`<br>`0x1FB00284@8400021A` | 精确验证芯片与封装识别入口 |
| **TDMA 引擎** | `0x1EC10000` | `51` | — | Wi-Fi ↔ Frame Engine 核心搬运通道 |
| **NPU Bridge (8 通道)** | `0x1EC12000` | `35` (14 unique) | `0x1EC12008@84001532`<br>`0x1EC12050@840015C8` | 证实 8 通道硬件零拷贝 4-Patch 改写引擎存在 |
| **Host Adaptor** | `0x1EC0D000` | `34` (14 unique) | `0x1EC0D08C@8400FFF8`<br>`0x1EC0D0A0@8400FEA4` | 核实 Host ↔ NPU 环控制基址 |
| **HW Mutex (32 锁)** | `0x1EC03000` | `26` (6 unique) | `0x1EC03000@84004AB8`<br>`0x1EC03180@84004AAA` | 核实硬件互斥锁基址与阻塞获取入口 |
| **Mailbox / MIB** | `0x1EC0C000` | `25` (17 unique) | `0x1EC0C000@84003D86` | 核实控制面邮箱中断状态与掩码寄存器 |
| **PCIe1 Inbound 窗** | `0x1FC28000` | `4` (2 unique) | `0x1FC28030@8400DBA6`<br>`0x1FC28034@8400DBAA` | **关键核实**：AN7581+MT7996 仅访问 PCIe1 窗口（`PCIE0_WIN 0x1FA90000` 为 0 hits） |
| **USB PHY（Erratum E10 区域）** | `0x1FAC0000` | `8` | — | 对应闭源固件 Core 3 封装降电路径 |
| **PLIC 中断控制器** | `0x0C000000–0x0C2FFFFF` | `11` (4 unique) | `0x0C200004@84003168` | 外部中断 Claim/Complete 路径确认 |
| **SOE 内联加解密** | `0x1FBFA000` | **0 hits** | 无直接引用 | **实证定论**：闭源 NPU 固件不直接 MMIO 操作 SOE；SOE 由 ARM/PPE 侧（PR #465）驱动，NPU 通过 PPE/Bridge 间接协同 |

## 2. 开源工具链与仿真/编译实测结果

宿主机已原生具备 LLVM/Clang RV32 交叉工具链（`/usr/bin/clang`、`/usr/bin/ld.lld`、`/usr/bin/llvm-objcopy`、`/usr/bin/llvm-size`），配合新增的 `tools/npu-re/rv32_builtins.c`（提供 `__udivdi3`/`__umoddi3`），无需额外安装 `riscv64-unknown-elf-gcc` 即可零报错编译：

1. **`tools/npu-re/test_npu_re.py`（TDD 单元测试）**：`2/2 OK`（0.025s）。
2. **`ClankerConstruction/LibrANPU` 单元测试（`tests/unit`）**：全部通过（`test_ring` 4/4、`test_pool` 5/5、`test_printf` 2/2、`test_aqm` 7/7，共 **18/18 PASS**）。
3. **`ClankerConstruction/ClankerNPU`（`735529c`）`AN7581 + MT7996` 编译基线**（开启 `NPUDBG=1 PROF=1`）：
   - **DRAM (`.text` + `.rodata`)**：`52,080 B / 2 MB`（**2.48%**），输出 `npu_rv32.bin` = `52,071 B`（SHA-256 `f8687472...`，体量不足闭源的 42%）；
   - **Data SRAM (`.data` + `.bss` @ `0x3E900000`)**：`15,940 B / 64 KB`（**24.32%**），剩余 **48.43 KB** 可用 Data SRAM，顺利通过 `link.ld` 防重叠断言；输出 `npu_data.bin` = `296 B`（SHA-256 `37ed1429...`）。
4. **待补齐项（进入 Task 0.5 / 0.6 前）**：
   - `qemu-system-riscv32` 尚未安装（如需运行 `LibrANPU/tests/qemu/run.sh` 需后续安装）；
   - 实机 HIL（Task 0.6）等待宿主机 `enp44s0 ↔ XR1710G LAN` 网线接通并获串口授权。
