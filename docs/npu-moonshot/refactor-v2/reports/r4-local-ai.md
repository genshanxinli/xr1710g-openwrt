# R4 · XR1710G 端侧本地 AI 可行性与部署架构（AN7581 8×RV32IMC NPU）

> 范围：只在 `/home/lishujun/projects/xr1710g-npu-moonshot` 内只读审计 + 本文件写入。所有数字给推导/区间/假设，并标注
> 【已核实】（仓库源码/文档/DTS/HIL 日志直接证据）、【强推算】（由已核实参数按公式导出）、【待实测】、【推测】。
> 前提（lead 2026-12-16 补充）：实机 `EAGLE=1` 固件 Buffer SRAM 已用 487,008/491,520 B、Data SRAM 近满；AOT 槽在
> `0x84180000..0x841A0000`（4×32 KiB）；AI 权重首版 arena 暂定 `0x84040000..0x84100000`（768 KiB，待确认）；DTS
> `npu_binary` 预留 10 MiB（`0xa00000`），但固件仅声明 2 MiB 窗口，窗口外可用性【待实测】，不进首版预算。

## 0. 结论摘要（TL;DR）

1. **算力定性**【强推算】：8×RV32IMC 的 INT8 硬顶是每核约 2 cycles/MAC（无 SIMD、无 MAC 单元、单发射），即
   **0.5 MAC/cycle/核**；650 MHz 下 **单核 0.19–0.33 GMAC/s、八核合计 1.5 GMAC/s 量级**（保守 0.65、乐观 2.6）。这不是
   8 TOPS 级 NPU，差距 2500–16000 倍（§1.4）。
2. **可持续 AI 预算**【强推算】：只有 Hart 6（AOT/遥测）可跑推理，25–50% duty 下 **46–93 MMAC/s**；相当于
   **每小时 1.7×10^11 次 MAC**。任何“每秒每包都推理”的设计在物理上不成立（§1.4、§2.4）。
3. **内存定性**【已核实】：片上 544 KiB 已近满（Buffer 剩 4.5–6.8 KiB、Data SRAM 剩约 0.6 KiB），**权重只能放 DRAM**。
   首版 768 KiB arena 可装 **≤750 K 个 INT8 参数**；2 MiB 窗口内 AI 可及上限约 **1.31 MiB**（`0x841A5000` 以上 364 KiB
   是 TLM/TR471 guard，不计）；10 MiB 扩展另算。
   权重必须走 **cached alias**（`(pa&0x3fffffff)|0x80000000`），uncached alias 带宽只有 27–36 MB/s，比中等模型所需
   低 5–7 倍（§1.6）。
4. **分级结论**：A 级（≤50 KiB、≤20 万 MAC、常驻）与 B 级（≤768 KiB、≤5000 万 MAC、事件触发）能落在 NPU；
   **C 级（>768 KiB 或 >5000 万 MAC/次）应放 A53（NEON，1.4 GHz，比单 Hart 快 5–16 倍）；D 级（LLM/大视觉/视频生成/
   完整 Transformer/FP32 训练）明确不做**（§2）。
5. **Top 3 MVP**：① eMLSR 链路停滞预测（GBDT 3.8 KiB，20 Hz）；② 扫描/SYN 洪泛早期检测（LR+HLL，<5 KiB，10 ms 决策）；
   ③ QoS 尾延迟预测驱动 STA-QLimit（树模型 64 B，10 ms）。三者都**复用已有 SRAM 特征**，不新增 ARM 拷贝（§5）。
6. **真实定位**：这是“**极低功耗、始终在线、数据面就近的微型推理旁路**”，价值来自**省 ARM 唤醒**与**把控制决策放回
   数据面**，不来自吞吐。凡是“密集矩阵、每包线速、像素级、需要 FP32”的活，都该交给 A53 或不做（§6）。

---

## 1. 硬约束与预算

### 1.1 已核实硬件事实（证据表）

| 项 | 值 | 证据 |
|---|---|---|
| ISA | RV32IMAC（含 A）+ Zicsr/Zifencei，仅 M 态；无 F/D、无 Zb*、无 SIMD/DSP、custom-0..3 为空；`rdcycle` 陷入，须用 `mcycle`；AMO/LR 在 uncached alias 上 fault | `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:126-160` |
| 规模 | 8 Hart（0–7）、32 个硬件互斥锁、PLIC 192 源 | 白皮书 §1；`docs/memory.md`、`npu_regs.h` |
| NPU 主频 | PLL 选择 2 bit + 分频 `(reg&7)+1`，基值 **{800,750,720,600} MHz** → 可达 75–800 MHz；固件启动打印 `core freq at %d MHz` | `npu_timer.c:122-128`；`patches-7.4/600-10-clk-...patch`（`npu7581_base[]`）；`npu_main.c:704` |
| Buffer SRAM | 480 KiB `0x3E800000`；EAGLE=1 运行 487,008 B（HIL 日志 484,704 B）→ 余 **4.5–6.8 KiB** | 白皮书 §4.2；`wave3-research/r09-phase3-aot-ebpf-abiv2.md`（`gate5a_v3.log`） |
| Data SRAM | 64 KiB `0x3E900000`，master spec 已排到 `0x3E90FA00` + 1.5 KiB guard → 余 **≈0.6 KiB** | `phase2-3-whitepaper-master-spec.md` §1.3 |
| DRAM 窗口 | `link.ld` 2 MiB `0x84000000..0x841FFFFF`；`__image_end=0x8400CF57`、`__stack7=0x8402CF60`；AOT 槽 128 KiB；TLM_RING 16 KiB + TR471 4 KiB | `r09 §1.3`、`r09 §2.1`、master spec §1.4 |
| 缓存 | 每 Hart **I$ 8 KiB / D$ 8 KiB**，64 B 行，write-back/write-allocate，**不监听 DMA/uncached 写**；vendor 行操作 `0xFC0/0xFC2` | `docs/platform.md:141-160`、`r02-microarch-opt.md:49-58` |
| 访问别名 | cached=`(pa&0x3fffffff)|0x80000000`；uncached=`(pa&0x3fffffff)|0x40000000`；`0x84040000` 的 cached 与物理同值 | `r09 §1.2 A8`、`npu_op.c:162-170` |
| 周期成本（AN7552@800MHz 实测） | ALU 1；taken branch 5；SRAM/D-cached 栈 load **10**；MMIO 40；uncached DRAM load **73**（另一处 80–95）；PCIe 1460；`0x8xxxxxxx` 命中 **7**、顺序 miss **50** | `docs/platform.md:90-125`、`:152-160` |
| AOT 引擎 | 4×32 KiB 槽；code≤0x6F00(27.75 KiB)+rodata≤4 KiB；8 KiB `OP_SCRATCH`；沙箱栈 4 KiB；单次 watchdog 默认 8000、硬顶 120000 cycles；Mini-eBPF 限 1024 insn/循环深度 4/迭代 256/包 256 B | `npu_op.c`、`npu_op_abi.h:58-66,70-115` |
| Hart 角色 | Hart6=AOT+遥测且**唯一 BYPASS 候选**；Hart1/2/3/5/7 为 critical；KITE 下 Hart4 空闲 | master spec §3 |

### 1.2 INT8 MAC/cycle 推导（无 SIMD 的代价）

INT8 MAC 在 RV32IMC 上没有一条指令能完成：没有 8-bit 乘加、没有点积、没有 SIMD。按“指令数/MAC”推算：

| 实现方式 | 每 MAC 指令构成 | 指令/MAC | cycles/MAC | 说明 |
|---|---|---:|---:|---|
| 朴素逐字节 | `lb+lb+mul+add` + 循环摊薄 0.5 | 4.5 | **8–10** | SRAM load 10 cycles、back-to-back uncached load 不重叠 |
| 16-bit 双 lane 打包 | 2 MAC / (2 `lw`+1 `mul`+1 `add`+1 mask) | 2.5 | **3–4.5** | 32-bit 乘的低 16 位恰好是一个 lane 的无污染积；高 half 含交叉项，须掩码 |
| 全展开 + 4 累加器 + 权重常驻 D$ | 2 `lw`+1 `mul`(2 MAC)+2 `add`+循环 0 | 2 | **2–3** | 需要权重 ≤4–6 KiB 常驻、无分支 |
| **ISA 硬顶**【强推算】 | 每个 MAC 至少 1 次 `mul`（单发射 1 mul/cycle）+ 摊薄 load/add | ≥1.5–2 | **≥2** | 即 **≤0.5 MAC/cycle/核**，与实现无关 |

结论：**保守 c=8、中性 c=3.5、乐观 c=2（=硬顶）** cycles/MAC。三档都按“纯计算”计，未含 I$/D$ miss。

### 1.3 主频敏感性表（MAC/s）

公式：`MAC/s(核) = f × 1e6 / c`；八核 = 8×。f 取 500/650/800 MHz（650 为 600/720/750/800 档之间的插值，
500 为悲观外推，源码可达下界是 600/1..8，最低 75 MHz）。

| f (MHz) | c=8 保守（MMAC/s/核） | c=3.5 中性 | c=2 乐观 | 八核 保守/中性/乐观（GMAC/s） | Hart6 25–50% duty 中性（MMAC/s） |
|---:|---:|---:|---:|---:|---:|
| 500 | 62.5 | 143 | 250 | 0.50 / 1.14 / 2.00 | 36–72 |
| 650 | 81 | 186 | 325 | 0.65 / 1.49 / 2.60 | 46–93 |
| 800 | 100 | 229 | 400 | 0.80 / 1.83 / 3.20 | 57–114 |

- 【强推算】每核中性 0.19 GMAC/s@650 MHz；八核合计 1.5 GMAC/s，但**八核不可能都用于 AI**（§2.4），工程可用的是
  **单 Hart 的 0.19 GMAC/s 与 25–50% duty 的 46–93 MMAC/s**。
- 【待实测】主频与 c 两因子各自带 ±33% 与 2.3× 误差带，最终以 §6 的微基准为准。

### 1.4 为什么不能拿 8 核当 8 TOPS NPU

1. **指令账**：8 TOPS = 8×10^12 MAC/s。本机硬顶 = 0.5 MAC/cycle × 800 MHz × 8 = **3.2 GMAC/s**（若把乘与加算两次
   operation 也仅 6.4 GOP/s）。差距 **2500–16000 倍**（乐观 3.2 GMAC/s 对保守 0.5 GMAC/s）；即便“1 TOPS”也差 300–2000 倍。
2. **周期账**：10 Gbps/64 B = 14.88 Mpps；650 MHz 下单 Hart 每个包只有 **43.7 cycles**，整簇 349 cycles（【强推算】：
   `f/pps`）。一次 2.3 K-MAC 的小 MLP（64-32-8）在中性档要 8,064 cycles ≈ **单核 184 个包、整簇 23 个包**的预算。
   所以“每包推理”在 64 B 线速下不存在可行解。
3. **对照公开数据**：Arm Ethos-U55 是 **32–256 MAC/cycle** 的真 NPU（500 MHz 对应 32–256 GOPs，见
   <https://documentation-service.arm.com/static/6821edae8f79851ff2c3e485?token=>）；本机整簇硬顶 8×0.5 =
   **4 MAC/cycle**（工程可用只有 1 个 Hart，即 0.25–0.5 MAC/cycle），**比最小配置低 8–16 倍、比最大配置低 64–1024 倍**。
   2026 年一颗 100 MHz、16 MAC 单元的 RV32IMC+加速器 MCU 是 1.6 GMAC/s（<https://zenodo.org/records/22657507>），
   与本机整簇同量级——说明本机更接近“带 8 个标量核的 MCU 集群”而不是“NPU”。
4. **共享代价**：这 8 个核同时要跑 Wi-Fi RX/BA 重排、TX Done、Bridge/L4S/隧道、遥测、TR-471。AI 只能吃**空转片**，
   且 Hart6 的算力被 AOT 与遥测共享（§4.4）。

### 1.5 内存预算：片上放不下权重，DRAM 放多少

| 区域 | 容量 | AI 可用 | 依据 |
|---|---:|---:|---|
| Buffer SRAM（EAGLE=1） | 491,520 B | **0 B**（余 4.5–6.8 KiB，属 guard 红线） | 白皮书 §4.2、r09 §1.3 |
| Data SRAM | 65,536 B | **0 B**（余 0.6 KiB）；仅 `OP_SCRATCH` 8 KiB 可作推理状态 | master spec §1.3 |
| DRAM 2 MiB 窗口 | 2,097,152 B | 镜像 53 KiB + 栈 128 KiB + AOT 128 KiB + TLM/TR471 20 KiB + 尾部 guard 364 KiB 后 **≈1.31 MiB** 可给 AI | r09 §1.3、master spec §1.4 |
| └ AI arena（首版） | **768 KiB** `0x84040000..0x84100000` | 权重 + manifest | lead 约束（待确认） |
| └ `0x84100000..0x84180000` | 512 KiB | 首版留空/扩展 | 同上 |
| └ 10 MiB 预留 `npu_binary` | 10,485,760 B | **不进首版预算** | `dts/an7581.dtsi:38-42` |

模型容量公式（INT8 对称量化）：
`weights_B ≈ params × 1 + 4×(conv 层通道数 + linear 层输出数)`；
`arena_needed = weights + manifest(≤4 KiB) + calib(≤2 KiB) + 对齐损耗(<1%)`。

- 首版 768 KiB：**≤750 K 参数 INT8**（768 KiB 减去 16 KiB 元数据，减 1% 对齐）。例：128 维 embedding + 2 层 512 宽 MLP
  （128×512+512×512+512×10 ≈ 33 万参数）约 330 KiB，可放两份（active/standby）。
- 2 MiB 窗口内的 AI 可及上限：arena（768 KiB）+ 512 KiB 余量 + 栈后空隙约 76 KiB ≈ **1.31 MiB / ≤1.35 M 参数**；
  若再借 AOT 槽（不建议，会失去热加载/回滚）可到 1.44 MiB。
- 4-bit 权重可翻倍到 1.5 M 参数，但 RV32 无字节解包指令，解包本身要 +2–3 指令/MAC【待实测】；首版不做。
- **片上 SRAM 装模型的唯一现实位置是 `OP_SCRATCH` 8 KiB**：只够激活/量化参数，不够权重。若未来把 TDMA TX 环从
  64 KiB 压到 16–32 KiB（KITE 构建余 96 KiB），可再要 4–8 KiB 放“最热权重页”，但那是 Phase 2 之后的事。

### 1.6 权重读取带宽与缓存（本报告最关键的工程约束）

- cached alias 顺序 miss：64 B/50 cycles = **1.28 B/cycle** → 650 MHz 下 **≈832 MB/s**；uncached alias：4 B/73–95 cycles
  = 0.042–0.055 B/cycle → **27–36 MB/s**【强推算，基于 platform.md 实测值】。
- 中性档每个 MAC 需要 1 个新权重字节（bs=1），即 186 M 权重字节/s = **186 MB/s**：cached 路径有 4.5× 余量，
  uncached 路径**差 5–7 倍**。→ **权重必须走 cached alias；arena 必须在模型激活期间保持只读**（D$ 不监听 host 写）。
- D$ 只有 8 KiB：常驻集合 = 权重页 + 激活 + 栈 + 描述符。工程上**权重热页 ≤4–6 KiB** 才能跑在 c≈3.5；更大的权重按
  64 B 行流式取，每次推理重复付费：`T_stream(cycles) = bytes / 1.28`。64 KiB 模型 ≈ **51.2 K cycles ≈ 79 µs@650**，
  相对其计算量（64 K MAC × 3.5 = 224 K cycles = 345 µs）是 +23% 开销，可接受；1 Hz 以上频率仍只占 Hart6 的零头。
- I$ 同样 8 KiB：推理热循环（内积 + 激活）**必须 ≤4 KiB**。代码更大就按行从 DRAM 取指（≈50 cycles/64 B），会把
  c 从 3.5 推到 8 以上。→ 首版采用“**共享内核 + 每模型描述符表**”结构（§4.2），而不是给每个模型生成大段代码。

### 1.7 实时性、抖动、功耗、可靠性

- **实时性**：AOT 单次工作硬顶 120,000 cycles = **185 µs@650**；默认预算 8,000 cycles = **12.3 µs**。A 级（≤2.3 K MAC）
  能进默认预算；B 级必须**分片（chunk）**（§4.2）。事件触发的控制决策应排在 10–50 ms 节拍上，而不是包路径上。
- **抖动**【强推算】：D$/I$ miss 每次 50 cycles；64 KiB 权重重流带来 ~79 µs 的整段抖动；与 timer1 中断（PLIC 19）、
  mailbox（PLIC 14）共享 Hart6，最坏抖动 ≈ 单 chunk + 一次 IRQ 服务 ≈ 20–100 µs。对 10–50 ms 级控制无影响；对
  “每包 <10 µs”类需求不成立。
- **功耗**【推测/待实测】：无整机功耗数据。若整簇 800 MHz 为 0.1–0.3 W 量级（未证实），单 Hart 占 1/8 ≈ **12–40 mW**；
  这正好是“始终在线旁路”的目标区间，但必须实测（§6）。ARM 侧一次唤醒（softirq + 调度 + cache 冷启动）通常远高于
  几十毫秒的 Hart6 推理，这是本方案唯一的经济性论据。
- **可靠性**【已核实机制】：Hart6 是唯一 BYPASS 候选；AOT fault/timeout → `FALLBACK_ARM`，**不消费/不丢包**；
  BYPASS 粘滞到 host reload。所以“模型坏了”最多让 AI 与遥测停摆，不影响转发。必须额外保证：AI **不得**持有任何
  硬件互斥锁、不得 printf、不得在 trap 路径执行、不得改 `OP_SAVE`。

### 1.8 与 A53 的分工（为什么密集矩阵归 ARM）

- A53 4 核、DTS OPP 到 **1.4 GHz**（turbo ≥1.25 GHz 档，`dts/an7581.dtsi:175-283`）；NEON 128-bit，ARMv8.0 **无 SDOT/UDOT**，
  int8 需 `VMULL.S8` 后加宽累加（BLIS 报告：A53 单发射 NEON、`VMLAL.U8` 不存在，见
  <https://www.cs.utexas.edu/~flame/BLISRetreat2017/slides/Marat_BLIS_Retreat_2017.pdf>）。
- 【强推算】A53 每核 ≈ **2.7–4 MAC/cycle**（8 lane 乘 + 1–2 条加宽/累加），1.4 GHz 下 3.8–5.6 GMAC/s 理论、**1–3 GMAC/s 实测量级**；
  4 核 **4–12 GMAC/s**，是本机整簇（1.5 GMAC/s）的 **3–8 倍**，是单 Hart 的 **5–16 倍**。
- 结论：**吞吐型模型归 A53**（`XNNPACK`/TFLite int8 现成）；NPU 只做“**低频、常驻、数据面就近、省唤醒**”的微型推理。
  两者不是替代关系，是分工关系。

---

## 2. 模型可行域分级

### 2.1 时延公式与量级表

`T_us = MACs × c / f_MHz`（c=cycles/MAC）。中性 c=3.5：

| MAC/次 | cycles | @500 MHz | @650 MHz | @800 MHz |
|---:|---:|---:|---:|---:|
| 100 | 350 | 0.7 µs | 0.5 µs | 0.4 µs |
| 1 K | 3.5 K | 7 µs | 5.4 µs | 4.4 µs |
| 4 K | 14 K | 28 µs | 21.5 µs | 17.5 µs |
| 20 K | 70 K | 140 µs | 108 µs | 87.5 µs |
| 100 K | 350 K | 700 µs | 538 µs | 438 µs |
| 500 K | 1.75 M | 3.5 ms | 2.7 ms | 2.2 ms |
| 2 M | 7 M | 14 ms | 10.8 ms | 8.8 ms |
| 10 M | 35 M | 70 ms | 54 ms | 44 ms |
| 50 M | 175 M | 350 ms | 269 ms | 219 ms |

保守档 ×2.3、乐观档 ×0.57；再叠加 §1.6 的流式取权（每 64 KiB +79 µs@650）。

### 2.2 分级表

| 级 | 规模/MAC 上限 | 典型模型（含参数量估算） | 放置（代码/权重/激活/栈） | 推理位置与频率 | 常驻? |
|---|---|---|---|---|---|
| **A** | 权重 ≤50 KiB、≤20 万 MAC、T≈0.5–1 ms | GBDT 32 树/深 4（480 节点×8 B=3.8 KiB，MAC≈128 次比较）；LR 12 特征（48 B）；MLP 64-32-8（2.25 KiB/2.3 K MAC）；HMM 8 状态×16 符号（0.5 KiB）；微型 1D-CNN（4–16 KiB/5–20 K MAC）；自编码器 16-8-4（0.3 KiB/0.6 K MAC）；Bloom/Count-Min（4 KiB，8 次位操作）；LUT/FSM | 代码：共享内核 `.text`（热段 ≤4 KiB）或 AOT 槽 rodata 描述符表（1–4 KiB）；权重：arena 首页 4–16 KiB（D$ 常驻）；激活：`OP_SCRATCH` ≤4 KiB；栈：沙箱 4 KiB | **v1：Hart6（AOT 余量）**，10–100 Hz 或事件触发；模型固化为常量后可下沉到 Hart5 现有轮询（P2，需 pass 预算证明） | **是** |
| **B** | 权重 50 KiB–768 KiB、≤5000 万 MAC、T≤270 ms | 量化 1D/2D 小 CNN（64–256 KiB / 2–20 M MAC）；时序 TC-NN/GRU(小)（100–300 KiB，注意 GRU 每权重 3 次 MAC）；embedding 表（128×2048=256 KiB / 0.26 M MAC）；树集成 1–4 K 树（32–128 KiB）；轻量 GNN（**不推荐**：指针追逐 + 无随机访存加速） | 权重：arena 流式（cached）；代码：共享内核 + 描述符表；激活：arena 或 `OP_SCRATCH`；栈 4 KiB | Hart6 分片作业，1–20 Hz，单 chunk ≤4 K cycles | 是（暂存），需 chunking |
| **C** | 权重 >768 KiB 或 >5000 万 MAC/次，或需要 >1 GB/s 特征流 | 标准 MobileNet/EfficientNet-lite（3–5 M 参数、300–600 M MAC）；ResNet-18（11 M/1.8 G MAC）；任何 >1 M 参数模型 | **A53 用户态**（TFLite int8/XNNPACK，1–3 GMAC/s/核）；权重在 Linux DRAM（GB 级） | ARM，事件/秒级；NPU 只供特征 | 否 |
| **D** | 不适用 | LLM（≥10^8 参数/≥10^9 MAC/token）；大视觉/检测/分割；实时视频生成；完整 Transformer（注意力 O(N²) + softmax/LayerNorm 需 exp/FP32）；任何 FP32 训练或需动态 shape/指针结构的图模型 | —— | 云或不做 | 否 |

> 注：任务书写的 C 级门槛“>2 MB 或 >数十 M MAC”与本机 768 KiB arena 冲突时，**取更严的 768 KiB**；2 MiB 窗口是
> 地址空间上限，不是可用权重上限（镜像/栈/AOT/TLM 已占约 400 KiB）。

### 2.3 内存放置规则（硬性）

1. **权重永不放 SRAM**（片上剩余 4.5–6.8 KiB + 0.6 KiB 都是 guard 红线）；唯一下沉选项是 P2 的 4–8 KiB 热页。
2. **代码热段 ≤4 KiB**（I$ 8 KiB）；生成代码禁止 libm/soft-float/`printf`/堆；全部静态数组。
3. **激活 ≤4 KiB 留在 `OP_SCRATCH`/沙箱栈**（D$ 命中）；更大激活放 arena（cached，按行付费）。
4. **输入特征不落 DRAM**：从 `type 41`/eMLSR 表/`TLM_LANE`/MIB 直接读 SRAM（10 cycles/load），避免拷贝与一致性维护。
5. 模型只读：激活期间 host 不得写 arena；换模型必须先 `AI_SEAL` + 按 64 B 行 invalidate 全 arena。

### 2.4 与 8 Hart 数据面的调度（不牺牲丢包与尾延迟）

- **v1 只占用 Hart 6**（AOT + 遥测），它是唯一 BYPASS 候选；Hart1/2/3/7 是线速关键核，Hart5 承担 L4S/分片/隧道/FastTable
  （critical），Hart4 在 KITE 下空闲、在 EAGLE=1 下是 rx refill（critical）。→ v1 **禁止**在 Hart 1/2/3/4/5/7 上加任何 AI 轮询。
  “把已定型的 A 级模型内联进 Hart5 现有轮询”是 **P2**，前提是先证明该 pass 的周期预算不变（Hart5 目标 <150 cycles/pkt）。
- **Hart6 内的仲裁顺序**：`W3 gate → 遥测（有界 16 lane）→ AOT OP_WORK（1 条）→ AI（1 个 chunk，≤4 K cycles）`。
  有 OP_WORK 待处理时 AI 让路；AI 每 pass 最多 1 个 chunk，**不阻塞下一 pass**。
- **时间片而非抢占**：A 级模型直接编译进数据面轮询（零调度开销）；B 级用 chunk 状态机跨 pass 执行，单 chunk ≤4 K cycles
  （6.2 µs@650），作业总时延 = chunks × 6.2 µs，超时即中止并回退默认策略。
- **不并行跨 Hart**：每 Hart 私有 D$，多核跑同一模型要 8 份权重流量（§1.6 已证 compute-bound 之外还增加锁抖动）；
  收益 ≤2×，工程上不做【强推算/推测】。
- **红线指标**：B1（10G 线速时 ARM CPU ≤ 闭源）、B3（p99 游戏流）、B5（eMLSR 24h 零卡死）在 AI 开启后**不得退化**；
  任何 W3 overrun/BYPASS 事件优先关闭 AI（`ai_advise_mask=0`）。

---

## 3. 可落地工作清单（14 项，按“价值 × 可行性”排序）

> 所有条目的**训练都在主机侧离线**（x86 采集 HIL 日志/合成 pcap → Python 训练 → 量化 → 打包），**推理都在 NPU**（除注明）。
> “CPU 增量为 0”指：特征来自 NPU 已维护的 SRAM 表/MIB，推理在 Hart6 空转片，动作走已有 ACL/队列/事件路径；
> 唯一新增 ARM 工作是模型装载与 debugfs 读取（分钟级、非周期性）。

| # | 场景（级别） | 特征源（NPU 侧具体结构） | 输出 → 数据面消费 | 训练 → 推理位置/频率 | 时延预算 | 主要失败模式 → 退挽 | CPU 为何不增加 |
|---:|---|---|---|---|---|---|---|
| 1 | **eMLSR 链路停滞预测**（A，GBDT 3.8 KiB） | `eMLSR[256]` 的 `fw_sent/fw_done/fw_progress/fw_state`；`type 28` token→wcid；`type 41` sent/done；`host_meta`（`0040` 的 50 ms observer 写 link/band/gen/PS/BA 水位；rate/RSSI 需再扩 2 字段） | eMLSR 表 `fw_state=STALL` → W3/Q8 事件 → `mt7996` reroute + `mt7996_npu_flush_flows()` | 主机离线 ROC 训练 → Hart6，20 Hz（与 BA observer 同拍） | <5 µs/次；检出领先 ≥50 ms | 误报导致无谓切链/丢流 → 双阈值 + 连续 2 拍确认 + 仅对新流生效（在飞包不动） | 特征全在 SRAM，事件路径已存在（`0040`/`992-49`） |
| 2 | **扫描/SYN 洪泛早期检测**（A/B，LR 12 特征 + HLL 4 KiB） | FastTable 解析出的 5 元组、每源 PPS、SYN/ACK 比、目的端口直方图、HLL 基数、first-seen 速率（Hart5 Ch5 现成解析） | FastTable `drop`/SYN-cookie gate（MIB17..20/28/29）；与静态规则 **AND** 才生效 | 主机合成 pcap + HIL → **v1：Hart6 读聚合桶打分**，10 ms 节拍；P2：内联 Hart5 | 1–2 µs/打分；决策节拍 10 ms | 合法突发被误杀 → 每源贡献上限 + 额外丢弃 ≤1%/s + 静态 allow-list 优先 | 解析已在慢路径；打分只吃聚合桶 |
| 3 | **QoS 尾延迟预测 → STA-QLimit/ECN**（A，树 64 B） | `type 41` `probe[1024]×8 B`（延迟桶）、sent−done 缺口、token 水位、`L4S qsample`（4×16） | `sta_q` 的 `limit` ±2、ECN 预标记概率（有界） | 主机 HIL → **v1：Hart6**，10 ms/活跃 STA；P2：固化进 Hart5 | <1 µs/STA | 预测偏低 → 队列反涨 → 只允许 ±2 步进 + 观测窗口回滚 | 复用现有 AQM 状态机，只改参数 |
| 4 | **故障预测与自愈诊断**（A，LR/树） | NDBG 心跳/`trap_cnt`/mutex 争用、`sram_allocs`、E3 BufferID 泄漏计数、TLM drop reason 24 槽、`ctrl->fallback_count` | W3 策略升级（BYPASS/告警）、Q8 事件、TR-471 中止 | 主机 HIL 日志 → Hart0/6，1 Hz | 10 ms 级 | 误判触发 BYPASS → 只在“连续 N 拍同向”时建议，执行仍归 Hart0 策略 | 计数器本来就在维护 |
| 5 | **信道/干扰识别与 rate hint**（B，小型 1D-CNN/树） | 每 band RSSI/NF、ack-fail/重传、CCA busy（`mt76` survey，需扩 `host_meta` 每 50 ms 带 3–4 个量化值）、MCS 直方图 | mailbox 建议 rate idx / 带宽 → `mt7996`（只作 hint，不直接写硬件 rc） | 主机离线 → Hart6，1–5 Hz | <2 ms | 建议振荡 → 变化率限幅 + 只在驱动未处于扫描/切换时生效 | 无逐包成本；hint 每 200 ms 一次 |
| 6 | **应用分类辅助**（B，小型 CNN/树集成） | 首 N 包长/方向/IAF、端口、TLS record 长度分布（不解密） | `mark`/队列 weight/`OP_ACTION_MARK` 等价路径 | 主机标注 pcap → Hart6，每流前 8 包 | <1 ms/流 | 误分类 → 默认 QoS 兜底；模型只调 ±1 队列档 | 只在前 N 包（非每包） |
| 7 | **日志/遥测压缩与异常检测**（A，自编码器/LR） | `TLM_LANE` 16×256 B、24 drop slot、16 hist bucket、`TLM_RING` | 压缩记录 + 异常位 → host `debugfs telemetry` 读取量下降 | 主机离线 → Hart6，1 Hz | 5 ms/批 | 压缩丢关键信息 → 保留原始 ring 双份 | 减少而非增加 ARM 轮询 |
| 8 | **设备指纹与异常流量**（B，embedding+LR） | 每站包长分布直方图、IAF、TLS/HTTP 头长、DHCP 选项哈希、OUI | 信任分 → ACL 隔离/VLAN/限速 | 主机离线 → Hart6，0.2–1 Hz | <2 ms/站 | 指纹漂移（OS 更新）→ 周期重训 + 分数平滑 + 人工白名单 | 统计已在 per-STA 计数块 |
| 9 | **NAT/流表替换策略**（A，LR/价值函数） | FastTable 命中计数/年龄/表项类型、PPE FOE 命中率（经 telemetry 汇总） | FastTable 直连缓存 eviction 优先级 / 建议 host 调 `nf_flow_table` 超时 | 主机离线 → **v1：Hart6**，1 Hz；P2：内联 Hart5 | 10 µs/批 | 淘汰热流 → 双队列（protected/evictable）+ 命中率反馈 | 表本来就在 NPU |
| 10 | **射频环境感知/存在检测**（B，需 CSI 前提） | **前提：CSI 是否有导出通道**【待实测】；无 CSI 时退化为 每链 RSSI 方差 + CCA + rx byte 率 | 事件 → HA/自动化（灯/空调），不参与转发 | 主机 → Hart6，5–10 Hz | 20 ms | 无 CSI 时准确率不足 → 明确不发布该功能 | 只读统计 |
| 11 | **能效调度建议**（A/B） | 队列水位、PPS、温度、Hart 空闲率 | **仅建议**给 host（NPU 时钟由 SCU/驱动控制），不自治降频 | 主机 → Hart6，1 Hz | 100 ms | 误降频导致丢包 → 只建议不执行 + 上下限 | 建议走 MIB，不动数据面 |
| 12 | **TR-471/压测异常判定**（A，树/LR） | `TR471` 页 RTT 直方图、lost/dup/late/ooo、window_stall | 测试结论标签 → host debugfs 读 | 主机 → **v1：Hart6 只读 TR471 页**，1 Hz；测试状态机仍在 Hart7 | 10 ms | 误判导致测试中止 → 只标注不中止 | 测试流量路径本来就在 NPU |
| 13 | **固件配置风险评分**（A，规则+LR 混合） | UCI 配置摘要（host 一次性传入 ≤1 KiB）+ 拓扑 | 启动时提示/审计日志 | 主机 → Hart6，一次性 | 50 ms | 训练样本极少 → 以规则为主，模型只做排序 | 一次性 |
| 14 | **访客网络信任评分**（B） | 首次入网 DHCP/NDP 行为、包长分布、DNS 查询熵 | VLAN/ACL/限速档 | 主机 → Hart6，0.1 Hz | 秒级 | 误隔离 → 三段式（观察/限速/隔离）+ 人工解除 | 统计现成 |

**通用退挽原则**：AI 输出只允许在静态策略附近做**有界微调**（队列 ±2、额外丢弃 ≤1%/s、rate hint ±1 档、只降级新流），
且必须存在“模型关闭 = 回到现有确定性策略”的开关（MIB bit 或 `ai_advise_mask`）。任何“模型拥有绝对否决权”的设计不采纳。

---

## 4. 端侧 AI 部署架构

### 4.1 离线：训练 → 量化 → 编译 → 打包 → 签名 → 版本化

1. **训练**（主机，Python）：scikit-learn（树/LR）或 PyTorch（CNN/MLP）；输入特征用 HIL 采集的真实分布，按天切分 train/val。
2. **量化**：树/LR → 定点（特征 `int16`、阈值 `int32`、分数 `int16`，Q8.8）；NN → **PTQ 优先、QAT 兜底**，per-channel 对称
   INT8，激活 `int8` + `int32` 累加，ReLU/ReLU6；softmax/sigmoid 用 **256 项 LUT**（禁 `exp`）。校准集 ≥2 K 样本，
   用“最小化 KL / 端点 MSE”选 scale；量化后必须回测精度（掉点阈值写进 manifest）。
3. **编译**（`tools/npu-ai/`，Python stdlib + 模板）：
   - 生成**共享内核调用序列**：`matmul_i8`, `conv1d_dw_i8`, `conv2d_dw_i8`, `add_i8`, `relu_i8`, `maxpool`, `softmax_lut`,
     `tree_walk`, `hash_probe`；
   - 每模型只产出**描述符表**（层类型/权重偏移/尺寸/scale/stride/激活）≤4 KiB，放 AOT 槽 rodata；内核编译进固件 `.text`
     （热段 ≤4 KiB，`__attribute__((section(".text.hot")))`）；
   - 位置无关、无重定位、无 libc；`-O2 -fno-builtin -march=rv32imc`；RV32IM 编码（v1 不压 C 指令，理由同 r09）。
4. **打包**：`ai_model` 容器 = `ai_hdr(128 B) + layer table + weights(arena 对齐 64 B) + calib + build_id + crc32 + sha256`；
   `ai_hdr` 复用 `op_slot_hdr` 字段语义（magic `"AI01"`, `abi_major/minor`, `program_id`, `generation`, `fw_version_min`,
   `code_off/size`, `rodata_off/size`, `entry`, `max_cycles`, `crc32`），新增 `weight_off/size`, `feat_abi_id`, `model_class`。
5. **签名与版本化**：容器由构建密钥签名（OpenWrt 侧已有 `key-build` 体系），host 侧验签后才写入 arena；NPU 只验
   **crc32 + generation/epoch**（不做非对称验签，见 §4.5）。版本三元组 `(model_id, generation, feat_abi_id)` 与
   主机的 `ai_load` 工具、debugfs 输出同源，anti-rollback 由 host 维护单调 generation。

### 4.2 运行时：内存布局、槽位、无堆、watchdog、降级

| 区域 | 地址 / 大小 | 内容 | 访问方式 |
|---|---|---|---|
| 模型代码/描述符 | AOT 槽 0 `0x84180000`（复用 `LOAD/SWAP/ROLLBACK`/CRC） | `ai_hdr` + layer table（≤4 KiB rodata） | I$ 取指（cached） |
| 权重 arena | `0x84040000..0x84100000`（768 KiB） | 0x0000 manifest/calib 4 KiB；0x1000..0xFF000 权重；0xFF000 统计/漂移 4 KiB | **cached alias** 顺序读 |
| 推理状态 | `OP_SCRATCH` 8 KiB（`0x3E904000`） | job 状态机、特征暂存、结果页（与 AOT 时分复用） | SRAM，10 cycles |
| 沙箱栈 | `0x3E904400..0x3E905400`（4 KiB） | 推理调用栈 | D$ 常驻 |
| 共享内核 | `.text`（`0x8400xxxx`） | 内积/深度卷积/池化/LUT/树走查（热段 ≤4 KiB） | I$ |
| 特征源 | `type 41`、`eMLSR[256]`、`TLM_LANE`、MIB | 只读扫描（有界切片，64 站/pass） | SRAM |

- **无堆**：所有缓冲编译期/装载期确定；arena 用 manifest 固定偏移；无 `malloc`、无变长数组、无递归（树深度上限编译期已知）。
- **两级装载**：①`AI_LOAD_MANIFEST` 校验容器头/ABI/`fw_version_min`/签名状态（host 侧已验）；②`AI_LOAD_WEIGHTS(seq, off, len, crc)`
  分页写入 arena；③`AI_SEAL` 逐 64 B 行 `0xFC2` invalidate 全 arena + `fence` + 校验 crc32 → `READY`；④`AI_SWAP/ENABLE`
  复用现有 active/standby/rollback 语义。
- **watchdog**：复用 `op_enter` 的 timer1（PLIC 19）+ `mcycle` 双保险；**新增 chunk 预算**：每 chunk ≤4,000 cycles，
  在每个层边界检查 `mcycle`；作业总预算 `max_cycles ≤ 120,000`，超时 → `abort` → 输出“保持上一拍”或“默认策略”。
- **降级三级**：`FULL`（模型+全部特征）→ `DEGRADE`（特征降采样/半精度表/跳过非关键层，输出仍有效）→ `OFF`（静态策略）。
  触发条件：`fallback_count` 连续 N 次、`mcycle` 超时率 >1%、arena crc 失败、host 显式关闭。
- **结果语义**（新增，不复用包动作）：`ai_result{ model_id, generation, score(int16), class(u8), conf(u8), action_hint,
  deadline_miss, cycles }` 写 `OP_SCRATCH` 结果页；**不返回 `DROP/PASS`**（避免模型直接决定包生死）。

### 4.3 与主机 Linux 的接口

- **控制面**：复用硬件 mailbox **queue 6 / func 6** 的 `op_mail_req` 不能表达“页偏移+长度+CRC”，因此新增
  **`ai_cmd` 64 B 命令块**（host DRAM，物理地址写 **MIB5**，doorbell 递增写 **MIB6**）——MIB5/6 在 master spec 中正是
  为 AOT ABI v2 预留的空位（§2.1 表 5/6 行），不与 tunnel/AQM/FastTable 冲突。命令：`LOAD_MANIFEST(0x10)`、
  `LOAD_WEIGHTS(0x11)`、`SEAL(0x12)`、`START(0x13)`、`STOP(0x14)`、`STATUS(0x15)`、`FEAT_SNAPSHOT(0x16)`、`SELFTEST(0x17)`。
- **数据面特征**：两条通道——(a) **NPU 内部特征**（首选，零拷贝：Hart5/6 从 SRAM 表算）；(b) **host 投递特征向量**
  （复用 `OP_WORK` 环，把 `op_pkt_ctx.pkt[256]` 当 `feat_vec[256]`，语义由 `flags` 区分）。禁止“每包把统计拷进 DRAM”。
- **遥测共享**：特征/分数/漂移统计写 arena 末 4 KiB（host 只读），debugfs `/sys/kernel/debug/airoha_npu/ai/{status,
  manifest, hist, drift, selftest}`（0400；`ai_load` 0600 仅 initramfs/测试构建），读取走 `mutex_trylock` + 边界校验，
  与 `992-50` 的 telemetry/tr471 同风格。
- **模型热加载**：`STOP → SWAP → SEAL → START`，全程 <200 ms（768 KiB 写 + invalidate + crc，见 §4.5 成本）；失败自动回滚 standby。
- **ABI 冻结**：`ai_hdr`/`ai_cmd`/`ai_result`/`feat_abi_id` 进 `npu_op_abi.h` 同目录新头 `npu_ai_abi.h`，静态断言尺寸/偏移；
  Python 侧 `tools/npu-ai/npu_ai/abi.py` 镜像并单测交叉校验（沿用 r09 做法）。

### 4.4 与数据面 Hart 的隔离与优先级

- **只跑 Hart 6**：独立 `op_trap_vector`、不取硬件锁、不 printf、不调 `mbox_notify_host()`；结果由 host 轮询。
- **W3 安全点**：Hart6 是唯一 BYPASS 候选；AI 长作业在 chunk 边界检查 `w3_bypass_gate(6)`，被 BYPASS 即 park（粘滞到 reload）。
- **仲裁**：每 pass `遥测(≤16 lane) → OP_WORK(≤1) → AI chunk(≤4 K cycles)`；OP_WORK 非空时 AI 让路；AI 不得跨 pass 占用。
- **通信**：AI 与 Hart4/5 之间只通过 `OP_SCRATCH` 的结果页 + SRAM 表的**只读**访问；写权限仍归原 owner（`type 41` 由
  Hart2/4 写，AI 只读），避免无锁竞争与 false sharing（64 B 对齐分 bank）。

### 4.5 安全

| 威胁 | 现实性 | 措施 | 残余风险 |
|---|---|---|---|
| 模型篡改（Flash/OTA/中间人） | 高 | 容器签名（host 验签）+ NPU crc32 + generation 单调 + standby 回滚 | 拿到 root 的攻击者可绕过 host 验签直接写 arena → 需 secure boot（本机未证实） |
| 模型被替换为“永远 DROP” | 中 | 输出**有界**（额外丢弃 ≤1%/s、队列 ±2、只降级新流）；静态策略优先 | 仍需人工审计模型 |
| 对抗样本（刻意构造流量骗过检测） | 高 | 特征裁剪/归一化、鲁棒统计（直方图中位数而非均值）、双阈值 + 迟滞、静态规则独立生效、漂移监控 | 检测类模型天然可被规避，不能作为唯一门禁 |
| 特征投毒（用流量拉偏 EMA/直方图） | 高 | 每源贡献上限、按 /24 聚合、慢/快双时间尺度、异常样本隔离训练 | 慢速低频投毒难防 |
| 模型/特征泄露 | 低 | 无敏感数据；特征只含统计量 | —— |
| 推理拖垮数据面（拒绝服务自身） | 中 | chunk 预算 + BYPASS + 超时计数自动 OFF | 遥测同时停摆（可接受） |

校验成本【强推算，待实测】：现有 `op_crc32_update()` 是逐位实现（8 次迭代/字节，约 30 cycles/byte）→ 768 KiB ≈
23.6 M cycles ≈ **36 ms@650**；表驱动（1 KiB 表入 D$）约 4–6 cycles/byte ≈ **5–7 ms**；SHA-256 软实现 15–30
cycles/byte ≈ **18–37 ms**。装载期可接受，**不可放进推理循环**。

### 4.6 现有 `npu_op.c` AOT 思路可复用性

| 能力 | 结论 | 说明 |
|---|---|---|
| 沙箱入口 `op_enter/op_abort_leave`、trap 恢复、`OP_SAVE` | **直接复用** | 寄存器保存/恢复、fault→abort 已完备；只需新增 `a2=ai_job` 传参 |
| timer1 + `mcycle` 双 watchdog | **复用 + 扩展** | 新增 per-chunk 预算与“作业总预算”，`OP_MAX_CYCLES` 保持 120 K 不变 |
| 槽校验/CRC/`LOAD/SWAP/ROLLBACK/UNLOAD` | **复用** | 槽仍放描述符表；`AI_SEAL` 复用同一 CRC 算法 |
| `OP_WORK` 环、结果页、`OP_CTRL/OP_MBOX` | **复用（语义扩展）** | `pkt[256]` 当特征向量；结果页换成 `ai_result`（新增 magic，旧字段不动） |
| 32 KiB 槽 + 4 KiB rodata + 8 KiB scratch | **不够** | 768 KiB 权重必须外置 arena（新 ABI），scratch 只够激活 |
| Mini-eBPF profile（1024 insn / 循环深度 4 / 256 B 包） | **不可复用** | NN 描述符表不是 eBPF：需要新 `verifier_profile=0x00010002`（结构为“层表 + 有界循环由编译器保证”，不做通用验证器） |
| 包动作返回（DROP/PASS/REDIRECT/MARK） | **不可复用** | AI 返回分数/建议，不决定包生死（§4.2） |
| 单次 ≤120 K cycles、每次 1 个 work | **需替代** | B 级模型必须 chunk 化状态机；否则 269 ms 的模型永远跑不完 |

**若最终判定不可复用**（例如层表方案被证明无法表达 CNN）：替代方案是 **“NPU 只做特征与门限，模型跑 A53”**——
即在 NPU 侧输出 16–64 维量化特征向量（每 10–50 ms 一次，≤2 KiB），由 ARM 上的 TFLite int8 做推理。这条退路必须
始终可用（MVP-0 基线），它保证项目即使 NPU 推理失败也有可交付价值。

**需要哪些新指令？答案是没有。** ISA 是硬硅片（无 F/D、无 MAC、无 SIMD、custom opcode 为空），任何“新指令”都不存在；
能做的新东西只有三层：(a) **ABI/协议**（`ai_hdr`/`ai_cmd`/`ai_result`/`feat_abi_id` 与新 verifier profile）；
(b) **编译器层 SWAR**（16-bit lane 打包、4 累加器展开、权重常驻 D$ 的循环变换）；(c) **查表**（激活/LUT 乘、softmax LUT，
1 KiB 表放 D$）。三者都不改变硬件，只改变数据布局与代码形状。

---

## 5. 三个“首个可落地 MVP”

| | MVP-1 eMLSR 停滞预测 | MVP-2 扫描/SYN 早期检测 | MVP-3 QoS 尾延迟 → QLimit |
|---|---|---|---|
| 模型/规模 | GBDT 32 树/深 4：480 节点×8 B=3.8 KiB；MAC≈128 比较；备选 LR 12 特征 48 B | LR 12 特征（64 B）+ Count-Min/HLL 4 KiB | 16 节点树或 4 特征 LR（64 B） |
| 特征 | `eMLSR[256]` 四字 + `type 41` sent/done + `host_meta` rate/RSSI/PS | 每源 PPS、SYN 比、目的端口直方图、HLL 基数、first-seen | `probe[1024]` 延迟桶、sent−done 缺口、token 水位、L4S qsample |
| 放置 | 权重 arena 首页 4 KiB（D$ 常驻）；描述符表 slot0 rodata 1 KiB；状态 `OP_SCRATCH` | 权重 64 B 编入 `.rodata`；HLL/CM 4 KiB 在 `OP_SCRATCH`；解析复用 Hart5 Ch5 | 权重 64 B 编入 `.rodata`；状态复用 `type 41`/`L4S_STATE` |
| 推理位置/频率 | Hart6，20 Hz（与 50 ms BA observer 同拍），每次扫 64/256 槽 | v1 Hart6 读 Hart5 聚合桶，10 ms 打分；P2 内联 Hart5 | v1 Hart6，10 ms/活跃 STA（≤256）；P2 固化进 Hart5 |
| 预期指标（相对基线，不编造绝对值） | 比“仅 TX-Done 判据”提前 ≥50 ms 检出；B5 24 h 零永久卡死；误报 <5%/link-hour | 50 个 SYN 内标记 ≥90% 扫描源；1 Mpps SYN 下 ARM 管理面可用 | B3 p99 不退化；理想 ≥10% 改善；额外丢弃 ≤0.1% |
| 验证实验 | HIL 日志离线 ROC → 开/关 A/B + `MIB14` fault-inject（mode1 target6）验证 BYPASS | TR-471 自生成流量 + pcap 回放 + 合法突发误报注入 | B3 快/慢 STA 组合 A/B interleaved，≥3 轮 |
| 回滚 | 关闭 → 回 W3 TX-Done 判据；`fallback_count` 超阈自动 OFF | 关闭 → 回静态 rate-limit + SYN-cookie | 关闭 → 回静态 QLimit 常量（MIB13 disable） |

**MVP-0（必备基线，不计入三个）**：同一模型在 A53（TFLite int8/XNNPACK）上跑，测 CPU%、延迟、功耗。只有 MVP-0 证明
“ARM 唤醒成本 > NPU 推理成本”时，MVP-1..3 才有意义；否则直接把模型放 ARM 更简单。

---

## 6. 真实定位、待实测与参考

### 6.1 定位（诚实结论）

- 这不是通用 GPU/NPU，而是 **“极低功耗、始终在线、数据面就近的微型推理旁路”**：单 Hart 0.19 GMAC/s、8 KiB D$、
  0 片上权重空间。
- **值得做**的条件（全部满足才立项）：① 每个事件省掉 ≥1 次 ARM 唤醒/softirq；② 特征已在 NPU SRAM；③ 时延 ≤1 ms
  且抖动有界；④ 决策是**建议/有界微调**，存在确定性兜底；⑤ 模型 ≤64 KiB、≤10 万 MAC（更大的 B 级只在该决策
  **必须**留在数据面、且无法接受 ARM 往返时才考虑）。
- **不值得做**：密集矩阵吞吐（归 A53 NEON，快 5–16 倍/核）、每包线速分类（64 B 10G 每核仅 43.7 cycles/包）、
  FP32/softmax 重的模型、任何 >768 KiB 或 >5000 万 MAC/次的模型、视频/LLM。
- 一句话：**NPU 的 AI 价值 = 把“控制面的小判断”从 ARM 拿回数据面，并在 ARM 睡眠时仍然在线；不是把算力做大。**

### 6.2 最关键的 3 个待实测项

1. **主频与真实 c/MAC、权重带宽**：读启动日志 `core freq at N MHz`（`npu_main.c:704`，PLL `0x1FA201FC`），再在 Hart6 跑
   1 K/8 K/64 K-MAC 微基准，用 `mcycle` 差值测 c（预期 2–10）与 cached/uncached 流式带宽（预期 832 MB/s vs 27–36 MB/s）。
   这一个实验决定本报告所有 ±33% 与 2.3× 的误差带。
2. **AI arena 768 KiB 的 NPU 可访问性/一致性/带宽**：host 写 → `0xFC2` 逐行 invalidate → NPU cached 读，验证不串数据、
   不触发 bypass；同时确认 `0x84040000..0x84100000` 不与 Linux buddy/`npu_binary` 保留区冲突（当前 2 MiB 窗口声明 vs
   DTS 10 MiB 预留的差异必须实测）。
3. **Hart6 长作业分片与 watchdog**：timer1 校准精度（`npu_op.c` 已用 200 K tick 标定）、chunk 边界开销、BYPASS 期间遥测
   停摆对 B6/B7 指标的影响；以及 `OP_SCRATCH` 与 AOT `OP_WORK` 时分复用的最坏时延。

（次要待实测：10 MiB 预留的 NPU 可达性；整机功耗增量；crc32/SHA-256 装载成本；4-bit 权重解包成本；CSI 数据源是否存在。）

### 6.3 参考

- 白皮书：`/home/lishujun/.dsh/attachments/.../xr1710g_nextgen_npu_firmware_blueprint.md`（§1、§4.2、§5）
- `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md` §1.3/§1.4/§3（Data SRAM/DRAM 布局、Hart 分工）
- `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:90-160`（ISA/缓存/周期成本）；`docs/memory.md`（地址与缓存）
- `.npu-moonshot-tmp/ClankerNPU/npu_op.c`、`npu_op_abi.h`、`npu_op_entry.S`（AOT 沙箱/watchdog/槽 ABI）
- `.npu-moonshot-tmp/wave3-research/r09-phase3-aot-ebpf-abiv2.md`（槽/scratch 预算与实测占用）
- `target/linux/airoha/dts/an7581.dtsi`（CPU OPP 1.4 GHz、`npu_binary` 10 MiB）；`dts/an7581-npu-wlan.dtsi`（`npu_pkt` 44 MiB）
- `package/kernel/mt76/patches/0040-mt7996-emlsr-npu-stall-hooks.patch`、`target/linux/airoha/patches-7.4/992-49/992-50`
- Arm Ethos-U55 规格：<https://documentation-service.arm.com/static/6821edae8f79851ff2c3e485?token=>
- MLPerf Tiny（<1 M 参数模型为常态）：<https://mlcommons.org/benchmarks/inference-tiny/>
- Cortex-A53 NEON int8 实现约束（BLIS 报告）：<https://www.cs.utexas.edu/~flame/BLISRetreat2017/slides/Marat_BLIS_Retreat_2017.pdf>
- RV32IMC + 16 MAC 加速器 MCU（1.6 GMAC/s@100 MHz 对照）：<https://zenodo.org/records/22657507>
