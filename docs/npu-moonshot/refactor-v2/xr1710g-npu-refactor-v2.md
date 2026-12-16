# XR1710G NPU-First 重构方案 v2.0

> **副标题**：Zero-CPU 数据面 · 可编程 NPU 运行时 XNR · 双层 AI（NPU 微型旁路 + 云端 AI 网关）  
> **目标平台**：Gemtek XR1710G（Airoha AN7581GT + MT7996E Wi-Fi 7 + 双 10G RTL8261BE，Linux 7.4-rc4）  
> **日期**：2026-12-16  
> **状态**：方案定稿（设计基线；所有性能数字须经 HIL 验收）  
> **权威性**：本文由五份主报告 + 五份硬件追加报告（`reports/r1…r5`、`r1b…r5b`）、现有源码/实机日志与白皮书交叉审校而成；与子报告冲突之处以本文 §附录 A 裁决为准。  
> **硬件前提**：本文以当前实机运行的 `EAGLE=1` 8-Hart 固件为主基线（`live2_npu.txt`）；`KITE` 作为兼容/回退配置单独说明。

---

## 0. 一页结论

1. **NPU 的定位是“状态化数据面协处理器”，不是通用算力引擎，更不是 8 TOPS AI 加速器。** AN7581 的 8 个 RV32IMAC 核 @ 实机读数 800 MHz，峰值仅 6.4 G 发射槽/s，无 FPU/NEON/向量/加密指令；10G 线速的真正底座是双 PPE FOE（16K 表项）与 QDMA/SOE，NPU 负责 PPE 做不了的逐包状态、头部 4-Patch 改写、AQM/L4S、ACL、遥测、eMLSR 与可编程算子。
2. **把“10 万倍”变成可验收的指标**：只对**当前由 CPU 承担、可硬件化的稳态数据面**定义——同机实测基线 `c_base`（按路径约 2,000–20,000 ARM cycles/pkt：64B 简单 3,000–6,000；256B/1518B 简单 2,000–5,000；+NAT 4,000–8,000；+nft/隧道 10,000–20,000）降到 `c_dp ≤ 0.05 cycles/pkt`；**只有同机实测 `c_base≥5,000` 的路径才承诺 1e5×**（64B 简单转发可能只有 6×10⁴–1.2×10⁵×）。**整机吞吐、整机每焦耳吞吐、通用算力、绝对零指令/零功耗均不承诺 10 万倍**（物理上不成立）。
3. **把“CPU 消耗降为 0”变成不变量**：定义为 **ZC0（Zero CPU Touch per packet）**——稳态已建流路径上，CPU 每包 0 条指令、0 次唤醒、0 次中断、0 次 skb 分配；ARM 只做控制面、首包/异常、管理和云 AI 网关，clean 档目标空闲率 ≥99.8%（实测空载 99.884%；只承诺 ZC0 时最低 99.5%）。绝对“0 条指令/0 功耗”不成立。
4. **重构的核心不是再写几个特性，而是五件事**：  
   ① **硬件优先的分层**（PPE/SOE 做 0-CPU 转发，NPU 只做有状态补充，ARM 做控制面）；  
   ② **XNR 服务运行时 + 统一策略编译器**（把散落的 MIB/Mailbox 特性变成可预算、可观测、可回滚的服务）；  
   ③ **内存纪律**（SRAM 热状态、DRAM 冷状态/模型；EAGLE 的 480 KiB Buffer SRAM 只剩 4,512 B，**禁止再往 SRAM 加表**；新开 1 MiB A/B AI Arena 放 DRAM 空闲区）；  
   ④ **两层 AI**（Hart 6 弹性时间片上的微型本地 AI；A53 上的本地 AI/RAG 与默认关闭、逐级开启的云端 AI 网关）；  
   ⑤ **2 GB 全量有效利用**（按实际 DTS 修正 no-map≈182 MiB；Linux 可见 MemTotal≈1,866 MiB；clean 档 page cache≥933 MiB（≈50%）、MemAvailable≥300 MiB（推荐≥600）、MemFree≤55 MiB；1B Q4 只夜间独占、MemAvailable≥300；不靠 anon/LLM 或 zram 假装“拉满”）。
5. **五项任务的交付映射**：

| 任务 | 最终落点 | 深度证据 |
|---|---|---|
| 1. NPU 利用方案全景 | §4（58 个方案的收敛版） | `reports/r1-landscape.md` |
| 2. 未开发/未发现利用点 | §5（Top 10 + P0 实验） | `reports/r2-unexplored.md` |
| 3. 10 万倍 / 效率 / CPU 归零 | §3、§6、§9（指标重定义 + Zero-CPU 架构） | `reports/r3-extreme.md` |
| 4. 本地 AI 部署到 XR1710G | §7（模型分级 + 三个 MVP） | `reports/r4-local-ai.md` |
| 5. 云端 AI 部署到 XR1710G | §8（AI 网关 + 工作流 + 安全不变量） | `reports/r5-cloud-ai.md` |
| **重构总体方案** | **§6 + §9 + §10** | 本文 |

> **一句话架构**：**硬件优先，NPU 管状态，CPU 管控制，云端管建议；SRAM 放热状态，DRAM 放冷状态与模型；一个策略编译器、一套 ABI、一套可复现验收。**

---

## 1. 事实基线：先校正八个容易错的点

### 1.1 关键硬件/软件事实（以当前树与实机为准）

| 维度 | 事实 | 证据等级 | 出处 |
|---|---|---|---|
| 主控 CPU | **硬性条件：4× Cortex-A53，默认最高 1.35 GHz**（stock 1.2 GHz，boost 默认开）；1.4 GHz OPP 仅单核/经应力测试后，**不作为 4 核持续基线**；共享 L2 512 KiB；内核 250 Hz、THP/ZRAM/ZSWAP 关闭 | 【硬条件 + 已核实】 | `target/linux/airoha/dts/an7581.dtsi`、`etc/config/cpufreq`、`.config`（r1b 核查） |
| DRAM | **硬性条件：2 GB**。DTS `no-map` 预留合计约 **182 MiB**（ATF 2 + `npu_binary` 10 + QDMA0 32 + QDMA1 16 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_ba` 2 + `npu_dma` 12 + 小表）；Linux 可见约 **1.8 GiB**；NPU 只能直接寻址低 1 GiB 窗（`0x80000000–0xBFFFFFFF`），高 1 GiB 的 host 内存需 pinned/reserved 才可能进入 NPU 窗 | 【硬条件 + 已核实 DTS】 | `an7581.dtsi`、`an7581-npu-wlan.dtsi`、`an7581-gemtek-common.dtsi` |
| NPU 核 | 8× RV32IMAC，M 态裸机，无 MMU/FPU/向量/加密扩展；`mcycle/minstret` 可用 | 【已核实】 | `ClankerNPU/docs/platform.md` |
| NPU 主频 | 固件按 PLL 配置位解码得 **800 MHz**（`clock_hz=800000000`，telemetry 同源；`npu_timer.c` 查表 `{800,750,720,600}/div`）；尚未独立标定 | 【实机读数】+【待实测】 | `live2_npu.txt`、`npu_timer.c`（PLL `0x1FA201FC`） |
| Cache | 每 Hart I-cache 8 KiB、D-cache 8 KiB、64 B 行、write-back/write-allocate，**不监听 DMA/非缓存写** | 【已核实】 | `ClankerNPU/docs/platform.md` |
| Buffer SRAM | 480 KiB（491,520 B）；当前 EAGLE 25 块占用 **487,008 B**，余 **4,512 B**；留 4 KiB 守卫后仅 416 B | 【已核实】 | `live2_npu.txt`、`phase2-3-whitepaper-master-spec.md` §1.1 |
| Data SRAM | 物理 64 KiB，但 **高 32 KiB（`0x3E908000..0x3E90FFFF`）别名低 32 KiB**；真正可独立使用只有低 32 KiB，当前已近满（`.data+.bss` ≈15.9 KiB + OP 8 KiB + NDBG 4 KiB + W3 2 KiB + guards） | 【已核实】 | `npu_regs.h` 注释、`link.ld`、`phase2-3-whitepaper-master-spec.md` §1.3（**后者 64 KiB 布局已被当前源码纠正**） |
| DRAM 窗口 | 固件代码/栈当前按 **2 MiB**（`0x84000000–0x841FFFFF`）链接与加载（驱动 `max_size=0x200000`）；DTS 实际预留 `npu_binary` **10 MiB**（`0x84000000–0x849FFFFF`，其中 8 MiB 未用，待 E1 验证）；NPU 数据访问可覆盖 1 GiB 窗口（`0x80000000–0xBFFFFFFF`），WiFi 包缓存即在 `0x8a000000`；`npu_dma` 12 MiB 据上游/强推算约 10.7 MiB 已被 mt76 环/RRO/TXD 占用（余约 1.3 MiB，本机待复核），**不能当作空闲模型池**；**>2 MiB 的取指能力【待实测】** | 【已核实】/【强推算】/【待实测】 | `an7581.dtsi`、`an7581-npu-wlan.dtsi`、`airoha_npu.c.new`、`npu_op.c`、`docs/platform.md`、r1b |
| 互连 | 8 通道 NPU Bridge，每段最多 4 处 16-bit 常量 Patch；Host Adaptor；TDMA TX/RX；双 PPE FOE 共 16K 表项；SOE 由 ARM/PPE 侧驱动，**闭源 NPU 对 SOE 0 次 MMIO** | 【已核实】 | `npu_bridge.c`、`npu_ppe.c`、`phase0-re-diff-report.md` |
| 其他片上资源 | 32 个硬件互斥锁（但 hart 字段仅 2 bit，Hart4–7 别名 0–3）；PLIC 192 源（约 176 未枚举）；4 个定时器（Timer2/3 空）；8 个 per-core Mailbox 队列（q0–q7）+ Q8 通知通道；32 个 MIB（MIB30 空，MIB23/31 被 stock 占用） | 【已核实】 | `ClankerNPU/docs/platform.md`、`phase2-3-whitepaper-master-spec.md` §2 |
| 成本模型（AN7552@800 MHz 同族实测，用作保守推算） | ALU 1；taken branch 5；SRAM/栈 load 10；MMIO read 40；非缓存 DRAM load 73–95；D-cache hit ≈7、顺序 miss ≈50；PCIe 寄存器 read **1460** 周期；GDMA 64 B=280 周期、1500 B=4760 周期（≈250 MB/s，64 B ≈2.9 Mpps） | 【强证据】 | `ClankerNPU/docs/platform.md`、`docs/dma.md` |
| 当前实机状态 | 固件 `TLB7.8.0.0_v003.MT7996.735529c-dirty`；8 Hart 全部有循环：`W3H0/ERXD/ETXF/EC3L/ERFL/HAR5/OPR6/TUNL`；`traps=0`、`tdma_tx_full=0`；`packets rx=0`（**尚无性能压测数据**） | 【已核实】 | `live2_npu.txt` |

### 1.2 当前实机内存与算力约束（决定重构边界）

- **EAGLE=1 8 Hart 全忙**：Hart 0 W3 巡检、Hart 1 RX、Hart 2 TX/AQM、Hart 3 Host/TX Done、Hart 4 RX refill、Hart 5 Bridge/L4S/分片/ACL/扩展隧道、Hart 6 遥测+AOT、Hart 7 传统隧道+TR-471。**不存在“3 个空闲 Hart”**；Hart 4 在 `KITE=0` 时才是 IDLE。新功能只能吃 **Hart 0/6 的弹性余量**；Hart 4 在 EAGLE 是 S0 RX refill，**不要在其上做 P0 侵入实验**；只有 Hart 6 是 W3 BYPASS 白名单（Hart 0 自卡走 host WDT）。
- **Buffer SRAM 无新增空间**：EAGLE 仅余 4,512 B（扣除守卫后 416 B）。任何需要新表的方案必须：放 DRAM、复用既有字段，或先从 TDMA TX/RX 环回收并证明无损。KITE 的约 100 KiB 空闲 SRAM 只在 KITE 配置下成立，不能写进 EAGLE 默认预算。
- **Data SRAM 只有低 32 KiB**：高 32 KiB 是别名，**不是额外 32 KiB**；当前 eMLSR/FastTable/TLM/L4S 等共享表已迁至 DRAM `0x841A5000..0x841AC9FF`（非缓存别名访问，73–95 cycles/word）。不要再用“64 KiB Data SRAM 还有空间”的旧口径做设计。
- **2 GB 是 host 的资源，不是 NPU 的**：NPU 直接可见只有低 1 GiB 窗；现有约 132 MiB NPU/WiFi 池（`npu_binary`+`npu_pkt`+`npu_txpkt`+`npu_ba`+`npu_dma`）已 pinned，不能挪作模型；新增 host-pinned NPU 区需 DTS 预留 + 驱动交接 + HIL（P1）。Host 的 2 GB 主要给 Linux 页缓存、控制面、云端 AI 网关、RAG/索引、遥测/抓包缓冲和可选的 host-local 小模型。
- **CPU 侧不是无限空闲，但明显更强**：A53 1.35 GHz、4 核、NEON、512 KiB L2、2 GB 内存，意味着载荷加密、压缩、大表、RAG、1B 级小模型等“host 擅长”的工作应留在 A53；NPU 只保留“帧根本不到 host、能免拷贝、需要芯片私有状态”的路径。当前没有“CPU idle/每包周期”HIL 基线，所有 10 万倍口径必须从同机 A/B 采样开始。

### 1.3 物理上限（必须写进任何性能承诺）

10 Gbps 线速（含 20 B 前导+IFG）：`pps = 1.25e9 / (L + 20)`。

| 帧长 L | 线速 pps | 单 Hart@800 MHz 每包周期 | 8 Hart 聚合发射槽/包（理论上限） |
|---:|---:|---:|---:|
| 64 B | **14.881 Mpps** | 53.8 | 430 |
| 256 B | **4.529 Mpps** | 176.6 | 1,413 |
| 512 B | 2.350 Mpps | 340.5 | 2,724 |
| 1518 B | **0.813 Mpps** | 984.3 | 7,875 |

- **64 B 10G 不能交给 NPU 做逐包重活**：实测同族单帧成本是数百到上千周期（KITE RX ≈1,660 cycles/frame；Eagle AQM ≈1,039–1,194 cycles/frame；TX Done ≈168 cycles/token；一次 PCIe 读 1,460 周期）。按 1,660 cycles/frame 算，64 B 线速需要 **30.9 个 Hart**，8 核远远不够。64 B/256 B 线速的逐包转发必须由 PPE FOE 硬件直通；NPU 只做轻量状态/异常/计数，或按帧长分层承诺。
- **通用算力与 A53 同数量级、且缺少 NEON**：NPU 峰值 6.4 G 发射槽/s；4×A53 在默认 1.35 GHz、双发射下理论发射槽 ≥10.8 G/s，且 A53 有 128-bit NEON 与 512 KiB L2。8 个 RV32IMAC 核不能从事务吞吐上取代 A53。
- **INT8 AI 硬顶**：RV32IMAC 无 SIMD/MAC 单元，每个 INT8 MAC 至少需要一次 `mul` 加摊薄 load/add，乐观硬顶约 **0.5 MAC/cycle/Hart** → 8 Hart@800 MHz 理论 ≤ **3.2 GMAC/s**（全部核只做 AI 的极端上限）。考虑 load、分支、cache miss 后，单 Hart 实际约 **0.1–0.23 GMAC/s**；4×A53@1.35 GHz + NEON 的 INT8 吞吐估算约 **10.8–21.6 GMAC/s**（不同微基准口径 8–35 GMAC/s，待实测），即使只给 1% CPU 也与 NPU 的 10% AI 预算同量级或更强。**密集矩阵、1B 级模型、RAG embedding 的主算力是 A53，不是 NPU。**

### 1.4 需要纠正的旧口径

| 旧口径 | 正确口径 |
|---|---|
| “8 核 NPU ≈ 8 TOPS / 可以跑 CNN” | 无 FPU/SIMD/MAC 阵列；硬顶 3.2 GMAC/s（全部核只做 AI 的乐观值），实际单 Hart 0.1–0.23 GMAC/s；不能跑密集 CNN/LLM |
| “544 KB SRAM 可随便加表” | Buffer 只剩 4,512 B；Data SRAM 只有低 32 KiB 可用且已满；新状态进 DRAM 或复用 |
| “PPE 直通是 NPU 的功劳” | PPE FOE 是独立硬件，10G 线速的真正来源；必须 2×2 消融分别记账 |
| “NPU 与 ARM 缓存一致” | D-cache 不 snoop DMA/非缓存写；必须 `fence` + 非缓存别名/行失效 |
| “NPU 可以直接驱动 SOE 加密” | 闭源固件对 SOE 0 次 MMIO；SOE 属 ARM/PPE 侧；NPU 既可间接协同，是否可直访待只读探测 |
| “2 MiB 是 NPU 数据硬窗口” | 2 MiB 是固件链接/驱动 `max_size` 软件预算；DTS 预留 10 MiB，NPU 数据面可访问 1 GiB 窗；>2 MiB 取指待实测 |
| “A53 可以持续 1.4 GHz 四核跑” | 默认配置 1.35 GHz 四核；1.4 GHz 是单核/经压力测试后的 turbo OPP，不作为持续基线 |
| “CPU 可以绝对 0 指令/0 功耗” | 只能是 ZC0：稳态数据面每包 0 次 CPU 触碰 + 控制面按需唤醒；Linux/beacon/管理面仍会运行 |

---

## 2. 五项任务的交付索引与结论

| 用户任务 | 核心结论（先看这一段） | 交付位置 |
|---|---|---|
| **1. 超级广泛收集 NPU 所有利用方案** | 已梳理 12 类 58 个方案（A–L）并逐项标注成熟度/资源/门槛；结论：NPU 真正不可替代的价值是 **Bridge 4-Patch 零拷贝改写 + 有状态慢路径/AQM/ACL/遥测/算子**，不是通用计算。 | §4；`reports/r1-landscape.md`（58 方案） |
| **2. 头脑风暴未开发/未发现可利用处** | 找到 20+ 个有硬件/源码依据的新点，Top 10 + 2GB 解锁的 N1–N6 进方案；最值得先做的三件事：**全 Hart PC 采样/HPM 事件标定/PLIC 192 源扫描**、**Mailbox 批量+Q8 事件聚合**、**NPU 自源帧/队列水位闭环**。关键惊喜：**2 MiB 是软件预算，实际可用 DRAM 权重空间≈1.34 MiB（栈后/AOT 前间隙）+ 尾部约 333.5 KiB（341,504 B；共享窗已占约30.5 KiB），>2 MiB 的 8 MiB 预留待实测**。 | §5；`reports/r2-unexplored.md`、`r2b` |
| **3. 性能/效率 10 万倍 + CPU 消耗归零** | 10 万倍只在 **“稳态数据面 CPU 周期/包”** 这一精确定义下成立（`c_dp≤0.05`，基线≥5,000）；整机吞吐/整机效率/通用算力不可能 10 万倍。CPU=0 应实现为 **ZC0 数据面 + clean 档 idle≥99.8%（实测空载 99.884%）+ 控制面按需服务**，不是绝对 0 指令；按实测 4 核合计 H_total≈6.25M，5 Mpps 整机 c_total≈1.3（~3.8×10³×），不是 1e5×。 | §3、§6、§9；`reports/r3-extreme.md`、`r3b` |
| **4. 部署本地 AI 到 XR1710G 端** | 4×A53@1.35 GHz + 2 GB 下，本地 AI 主算力是 A53（NEON 峰值估算 10.8–21.6 GMAC/s，是 NPU 10% 预算数百倍）；NPU 只做 ≤32 KiB/≤100K MAC 的“常驻、数据面就近、确定性”微型旁路。模型分 A（≤32 KiB/≤100K MAC）/B（32–504 KiB/≤5M MAC，事件）/C（A53，含 1B Q4 仅夜间 1–5 tok/s）/D（云/不做）；MVP 先跑 A53 基线，**扫描/SYN 早检是 NPU 不可替代项**。**禁止每包神经推理、NPU 跑 LLM/FP32 大模型**。 | §7；`reports/r4-local-ai.md`、`r4b` |
| **5. 部署云端 AI 到 XR1710G 端** | 三种模式：M1 云端推理+端代理、M2 云训练/蒸馏+NPU 小模型、M3 云产策略+本地 PPE/NPU 执行；2 GB 另解锁 M4 LAN 边缘代理。云端 AI 不能让 CPU 为 0，只能限制在低频异步控制面；默认 **Tier 0 无云**，逐级显式开启；写操作只能 `plan→schema→diff→审批→apply→rollback`。 | §8；`reports/r5-cloud-ai.md`、`r5b` |
| **重构总体方案** | **NPU-First / Zero-CPU 架构**：PPE/SOE 0-CPU 快路径 + NPU 状态化可编程层 + A53 控制/云网关 + Hart 6 弹性 AI；XNR 运行时 + 统一策略编译器 + 1 MiB A/B AI Arena + 14 条安全/可观测不变量。 | §6、§9、§10 |

---

## 3. 把“10 万倍”和“CPU=0”变成可验收指标

### 3.1 指标定义

| 指标 | 定义 | 单位 |
|---|---|---|
| `c_base` | 同一台 XR1710G、同一内核/mt76 补丁集，**关闭 PPE/HWNAT/flow-offload** 的纯 Linux 转发基线，每包 ARM 周期 | cycles/pkt |
| `c_dp` | 稳态数据面每包**可归因** ARM 周期（不含新建流、管理、内核 housekeeping） | cycles/pkt |
| `c_total` | 全部 ARM 周期口径：`c_dp + F·c_flow/pps + H/pps`（`F`=新流/s，`c_flow`=单流 CPU 建流周期，`H`=housekeeping cycles/s） | cycles/pkt |
| `e_pkt` | 每包 CPU 动态能耗（`c_dp · E_cycle`）；**不是整机每包能耗** | J/pkt |
| `W_cpu` | 每包导致的 ARM 唤醒次数/中断次数（目标可测“每 10 万包 ≤1 次”） | wakeups/pkt |
| **ZC0** | 稳态已建流路径上，CPU 每包 0 条指令、0 次唤醒、0 次中断、0 次 skb 分配 | 二值不变量 |
| `U_npu` | NPU 每包占用周期 / 该 Hart 可用周期；用于证明 NPU 没被 AI/异常拖垮 | % |

### 3.2 “10 万倍”指标账本

| 指标 | 10 万倍是否可能 | 精确定义/条件 |
|---|---|---|
| **稳态数据面 `c_dp`** | **可以承诺**（仅此主指标） | `c_base / c_dp ≥ 1e5`；`c_base ≥ 5,000` 且 `c_dp ≤ 0.05`；FOE 命中率 ≥99.9%，低 churn；2×2 消融证明归属 |
| 每包 CPU 动态能耗 `e_pkt` | **条件成立** | 与 `c_dp` 同比例；仅 CPU 动态部分；CPU 静态漏电与整机功耗不含在内 |
| 每包 ARM 唤醒次数 | **可优于 10 万倍** | 从逐包 IRQ/唤醒降到每 10 万包 ≤1 次；批量事件 + 中断合并；必须用 tracepoint 计数 |
| 整机吞吐 | **不可能** | 上限 20 Gbps（双 10G 聚合）与 Wi-Fi 空口；软件基线已接近线速时倍率近 1× |
| 整机每焦耳吞吐 / 整机效率 | **不可能** | 由 PHY/SerDes/Wi-Fi/静态功耗封顶；按 r3 估算绝对上界也只到 ~38×，常见场景约 1×–数倍 |
| 通用算力（Linux/路由/TLS/压缩） | **不可能** | NPU 与 A53 同数量级且无 NEON/MMU/加密；NPU 不是通用 CPU 替代品 |
| 绝对零指令/零功耗 CPU | **不可能** | Linux、beacon、timer、管理面、云网关仍有工作；ZC0 只约束数据面每包路径 |
| 短流/高 churn 的 `c_total` | **不成立** | 每包 CPU 周期 = `c_flow / N_packets_per_flow`；短流（10–100 包）下建流成本主导，10 万倍不存在 |
| 本地 AI 推理吞吐 | **不可能** | NPU 只有 0.1–0.23 GMAC/s/ Hart 量级；A53 NEON 更适合作密集推理 |
| 云端 AI 让 CPU 为 0 | **不成立** | 每次云端调用都需 ARM 做采集/脱敏/TLS/JSON/审计；只能限制在低频控制面 |

### 3.3 代数条件：为什么“CPU 0”不等于“整机 0”

`c_total = c_dp + F·c_flow/pps + H/pps`，其中 **H 必须是 4 核合计的 ARM busy cycles/s**。实测 7.5 h `/proc/uptime` 为 26978.05 s 总时长、107787.25 s idle（`live2_head.txt`）：4 核总容量 107,912.2 CPU-s，busy 124.95 CPU-s，cluster idle 99.884%，折算 **H_total≈6.25 M cycles/s@1.35 GHz**（单核等效 1.56 M；含 boot/iperf/hostapd，是保守上界，仍须压测重测）。r3b 的 1.56 M 是单核等效，代入 `H/pps` 会少算 4×；本文统一用 **H_total≈6.25 M**。

以 `pps=5 Mpps`、`c_flow=20,000`、`H_total=6.25 M`、`c_dp=0.05` 为例，`H/pps=1.25`：

| 新流速率 F | 建流摊薄 cycles/pkt | `c_total`（含 c_dp+H） | 相对 5,000 基线的整机 ARM 倍率 |
|---:|---:|---:|---:|
| 0 flows/s | 0 | **1.30** | ≈3.8×10³ |
| 10 flows/s | 0.040 | **1.34** | ≈3.7×10³ |
| 100 flows/s | 0.400 | **1.70** | ≈2.9×10³ |
| 1,000 flows/s | 4.000 | **5.30** | ≈9.4×10² |
| 10,000 flows/s | 40.0 | **41.3** | ≈121× |

结论：

- **10 万倍只能写在 `c_dp` 上**，不能把建流、housekeeping、管理面算进去后还宣称 10 万倍；按实测 H_total，5 Mpps 即使 F=0，整机 ARM 口径 `c_total≈1.30`，相对 5,000 只有约 **3.8×10³×**；64B 线速（14.88 Mpps）无新流时 H/pps≈0.42、`c_total≈0.47`（约 1.06×10⁴×），仍非 1e5×。整机口径就是 **10³–10⁴×**，不要报 1e5×。
- **1.35 GHz 还意味着简单 1518B 转发可能已接近线速**：`c_base≤6,644` 即可吃满 10G 0.813 Mpps，这类场景整机吞吐收益只有 1×–3×。1e5× 必须限定在 **64B/NAT/隧道/AQM 等 CPU 受限路径**，且要求同机实测 `c_base≥5,000`；不能拿“已线速”的简单大包基线凑倍率。
- 若要让高 churn 也接近目标，必须把建流/装表也交给 NPU/PPE（**NPU 写 FOE 目前是待验证的 P1 研究项，不是既成事实**）。首版 Tier 0 只承诺 **“已知流 + 低 churn”**；`c_total` 按实测 H_total/F 单独报告，不设“5 Mpps 下 c_total≤0.5”这种与实测 H 冲突的门槛。
- **CPU=0 的正确工程表述**：稳态数据面 `c_dp ≤0.05`；clean 档 idle≥99.8%（实测 7.5 h 99.884%）；若只承诺 ZC0 数据面则最低 99.5%；c_total 必须按实测 H_total/F 单独报告；控制面/首包/异常按需唤醒；不宣称“ARM 物理上不执行任何指令”。

### 3.4 Tier 0 / Tier 1 / Tier 2（承诺边界）

| 层级 | 内容 | 验收门槛 |
|---|---|---|
| **Tier 0（写进验收）** | 稳态数据面 `c_dp`；ZC0；2×2 归属；CPU 受限路径（64B/NAT/隧道/AQM，另测 1518B/256B）；低 churn；CPU idle；稳定性 | 同机 `c_base≥5,000` 时 `c_dp≤0.05`（≥10⁵×）；256B+ACL/L4S 允许 `c_dp≤0.10`（按同机基线计算实际倍率）；clean 档 idle≥99.8%（实测 99.884%；只承诺 ZC0 时≥99.5%）；IRQ≤100/s；`c_total` 按实测 H_total/F 单独报告（实测 H_total≈6.25M 时 5 Mpps 约 1.3 cycles/pkt，**不承诺整机 1e5×**；64B 线速无新流约 0.47）；72 h 零 WDT/SRAM 泄漏；同吞吐整机功耗不高于基线+0.5 W |
| **Tier 1（工程收益，按实测报告）** | 吞吐、Wi-Fi 尾延迟、CPU 占用、代理/加密路径 | 1518B 目标 10G 线速；64B 目标由 PPE 直通达到硬件上限（冲刺 14.88 Mpps）；Wi-Fi p99 参考 AN7583 PoC（94–131 ms → 20–31 ms）在 XR1710G 待实测；CPU 满载占用从高位降到 <1%（目标） |
| **Tier 2（禁止写入验收/宣传）** | 整机全部指标 10 万倍；整机效率 10 万倍；ARM 绝对 0 指令/零功耗；NPU 取代 ARM 跑 TLS/路由/文件系统；8 核 NPU 独立扛 10G 64B 全特性；NPU 跑 LLM/大视觉 | 物理/架构上不成立 |

> **功耗口径（r3b 估算，必须墙插实测）**：4×A53@1.35 GHz 动态约 0.35–0.70 W，NPU 增量 0.1–0.3 W，2 GB DDR4 自刷新 +0.02–0.15 W；同吞吐整机净变化估计仅 **−0.5%–−4%，最坏 +0.3%**，不是 −5%–−12%。因此“低功耗/高效率”只能报告实测整机值，不能由“CPU 0”直接推出 1e5×。

### 3.5 度量方法与“防偷换”检查

1. **基线同机实测**：关闭 PPE/HWNAT/flow-offload，固定 pps 与包长，`perf stat -a -e cycles,instructions,cpu-clock,context-switches` 采 60 s ×3 次；用 NIC 与 NPU 双向包计数交叉校验，丢包必须为 0。
2. **计算 `c_dp`**：`c_dp = [(C_load−C_idle)_baseline − (C_load−C_idle)_target] / Δpackets`，或等价地从目标态 `Δcycles/Δpackets` 扣除 housekeeping；同时报告 `c_total` 与 `c_dp`，禁止只报有利口径。
3. **2×2 消融**：`{FOE on/off} × {NPU on/off}` 四象限分别测 `c_pkt`；**PPE 的功劳归 PPE，SOE 的功劳归 SOE，NPU 的功劳归 NPU**，任何一项若无法落象限即判测量错误。
4. **包数守恒**：`in = FOE_hit + NPU + ARM + drop`，误差 <0.1%；NPU telemetry/NFDBG 计数、PPE FOE 计数与 CPU perf 同时采集。
5. **无逐包唤醒证据**：`irq:softirq_entry`、`sched:sched_switch`、`context-switches/s` 与 pps 解耦；`IRQ/s ≤100`；`W_cpu ≤1/10^5 packets`（目标）；mailbox 指令计数不得随 pps 线性增长。
6. **NPU 侧证据**：每 Hart `mcycle/minstret`、NDBG `beat/mails/traps`、telemetry `clock_hz`/lane、AOT/AI 的 `cycles` 结果；不允许只报 CPU 侧。
7. **功耗**：墙插功率计 0.1 W 分辨率，A/B 交错 3×10 min，记录温度；整机功耗与 CPU 域电流分开。
8. **自动负向检查**：若关闭 NPU 后 `c_dp` 仍然很低 → 功劳其实是 PPE；若关闭 FOE 后仍然很低 → 功劳其实是 NPU/测试错误；若基线关闭 offload 后回不到 5,000+ cycles/pkt → 基线不可复现，测试无效。

---

## 4. NPU 利用方案全景（任务 1 收敛版）

> 完整 12 类 58 方案及逐项证据见 `reports/r1-landscape.md`；这里只列影响重构决策的主干。证据等级：**已核实**＝本仓库/实机；**已有 PoC**＝ClankerNPU 或社区在 AN7581/7583 验证；**待实测**＝本树已实现但未 HIL；**推测**。

### 4.1 已成立/可依赖的利用面

| 类别 | 方案 | 机制与定位 | 状态 | 在 v2 中的角色 |
|---|---|---|---|---|
| Wi-Fi RX/TX | KITE RX 分类+BA 重排；EAGLE rxdmad→PPE；TX fast path；TX Done 回收；RX refill | NPU 负责 WiFi 侧逐帧分类、BA 窗口、TDMA/Page 补给；已知流转发仍交 PPE | 已核实/已有 PoC | S0 关键数据面；不改 Hart 绑定；优化批量/缓存行 |
| Wi-Fi 7 MLO | eMLSR 停滞观测、BA 窗口观测、重路由通知；无 BA observer 降级 | Hart0 50 ms 扫描 + W3/Q8 事件 + mt76 reroute | 已有 PoC/待实测 | S1 可靠性服务；AI 只做提前预测 |
| Bridge/隧道 | 8 通道 4-Patch；PPPoE/VLAN 长度改写；VXLAN/SRv6/MAP-T/DS-Lite/6rd；Ch3 分片；扩展模板/rewrite4 | 零拷贝常量改写 + 通道信用 plan-then-commit；4-Patch **只能写常量，不能读改写** | 已核实/已有 PoC | S1 主力；E4 分片黑洞必须补 |
| 流表/ACL/QoS | 双 PPE FOE 16K；HWNAT；L4S/ECN；STA-QLimit/CoDel；FastTable 16 KiB ACL/DIRECT/SYN-cookie | 已知流由 PPE 硬件转发；NPU 在 Bridge 通道做有限状态治理 | 已核实/已有 PoC | **PPE 负责 0-CPU 快路径**；NPU 只做不能硬件化的部分 |
| 遥测/TR-471 | 16 lane×64 记录×16 B 无锁环；直方图/丢包原因/水位；TR-471/RFC2544 发包器 | 零中断遥测；自带测试仪表 | 已有 PoC/待实测 | S2 可观测性；测试模式仲裁 |
| 控制面 | WiFi SET_WAIT/GET_WAIT ABI；8 个 per-core Mailbox q0–q7 + Q8 通知通道；MIB 握手；Q8 事件环；2 µs 退避 | 配置/状态/事件边界；FastTable 已用 DRAM 命令块+seq doorbell | 已核实 | 需批量/合并；禁止逐包中断 |
| 可编程算子 | AOT Mini-eBPF 沙箱：4×32 KiB 槽、≤1024 指令、≤256 B 包头、默认 8000/上限 120000 周期；热加载/回滚/看门狗 | 自定义流识别/策略；失败回退 ARM 不丢包 | 已有 PoC/待实测 | 保留给 eBPF 策略；AI 用独立内置 kernel，不抢 AOT 槽 |
| 自愈/诊断 | NDBG 4 KiB；PC/SP/RA 实时读；Hart0 50 ms 巡检；Hart6 BYPASS；host WDT reload（263–463 ms） | 现场取证、无损恢复、单核降级 | 已核实/已有 PoC | S2；新增全 Hart 采样/锁看门狗 |
| 安全协同 | ICV 错误帧丢弃；FastTable ACL/SYN-cookie；AOT 槽 CRC；SOE IPsec（ARM/PPE 侧） | NPU 做无状态过滤；加密归 SOE/A53；NPU **无** AES/SHA/NEON | 已核实 | 不把 NPU 当加密引擎；SOE 只间接协同 |

### 4.2 可迁移范式（值得吸收）

- **RTC + 非对称 Pipeline**：热路径静态绑定、无锁 SPSC、批量处理、慢速控制解耦——当前 EAGLE Hart 分工已经基本体现，v2 只做服务预算化，不做跨核工作窃取。
- **描述符零拷贝 + 硬件 inline edit**：把 4-Patch 当成“硬件写常量”而非“可编程 ALU”；所有 NAT/TTL/增量校验和等读改写仍留给 PPE/CPU。
- **AOT 可编程数据面**：主机校验+eBPF→RV32IMC AOT，而不是在 480 KiB SRAM 里塞解释器；v2 继续走 AOT，不引入 P4/RMT。
- **Always-on 旁路 MCU**：NPU 作为永远在线的健康/遥测/自愈协处理器；但生产控制帧自源、单 Hart 重启仍是待实测项。

### 4.3 明确不做/证伪

| 说法/方案 | 结论 |
|---|---|
| “8 核 NPU = 8 TOPS / 跑 CNN/LLM” | 无 FPU/向量/MAC 阵列；硬顶 3.2 GMAC/s（全部核），单 Hart 实际 0.1–0.23 GMAC/s；不成立 |
| “把 ChaCha20/AES/TLS 塞进 NPU” | 无 AES/SHA/NEON，纯软仅数十 Mbps；TLS/WireGuard 归 A53，IPsec 归 SOE；**不得声称 NPU 加速 TLS** |
| “NPU 能直接驱动 SOE” | 闭源固件对 `0x1FBF A000` 0 次 MMIO；归属 ARM/PPE，直访待测 |
| “NPU 跑 Linux/路由协议/文件系统” | 无 MMU、无大内存、32-bit 裸机；不成立 |
| “P4/RMT 全可编程流水” | 无 TCAM/多级匹配硬件；不成立 |
| “CSI/波束权值/射频感知” | NPU 无 RSSI/CSI/TSF 解析，CSI 在 WiFi 芯片内部；当前不可行 |
| “NPU 可做 10G 64B 全特性” | 单帧 1,660 cycles → 30.9 Hart；只能 PPE 直通，NPU 仅轻量异常/计数 |
| “Host Adaptor 可把 64B 全送主机” | 单 GDMA 64 B=280 cycles ≈2.9 Mpps，远低于 14.88 Mpps；小包线速不能走 Host Adaptor |
| “4-Patch 可做 TTL 递减/增量校验和” | 4-Patch 只支持常量写，不支持读改写；只能预计算常量对或交 PPE/CPU |

---

## 5. 未开发/未发现的能力与新组合（任务 2）

> 完整 21 个新点、ICE 评分与最小实验见 `reports/r2-unexplored.md`。以下为进入重构方案的 Top 10 及三个 P0 实验；**均需先验证，不代表已实现**。

### 5.1 进入方案的 Top 10

| # | 新点 | 机制/为什么现在值得做 | 资源/约束 | ICE | 阶段 |
|---:|---|---|---|---|---|
| 1 | **Mailbox 批量命令 + Q8 事件聚合** | 把“一命令一中断/一事件一唤醒”改成 DRAM 命令环 + 单 doorbell + tick 聚合；FastTable 已证明 doorbell 模式可行；直接服务 ZC0 | 控制面内存少量；需 `dma_sync`/一致性维护（曾有 mailbox DMA 方向回归） | I4 C3 E3 | **P1** |
| 2 | **全 Hart 连续 PC 采样 + HPM 事件标定 + PLIC 192 源扫描** | 现有剖析器是自采样、单目标；改用空闲 Timer2 在 **Hart6（EAGLE；KITE 才用 Hart4）** 或 Hart0 监督余量驱动（Timer2→Hart 的路由待验证；不行则用 Hart6 pass 周期计数），读 8 Hart PC、`mhpmcounter3/4` 事件、未注册 PLIC 源 | 8×256×4 B 桶放 DRAM；Timer2 空闲；约 0.04% Hart6；采样 ISR 有界、无锁、可被 BYPASS | I4 C4 E4 | **P0** |
| 3 | **NPU 自源帧（Ch6 + 模板段 + 空闲时间片）** | TR-471 已证明 NPU 可自造帧从 Bridge 发出；可推广到不经过 ARM 的主动探测/keepalive/遥测/控制帧，减少 CPU 介入 | 模板 1–2 KiB；60–300 cycles/帧；`type=0` 生产转发语义待实测 | I4 C3 E3 | **P1/P2** |
| 4 | **WiFi TX 队列水位闭环 + 按帧 airtime 公平** | PPE/QDMA 队列水位目前只诊断；改为 per-port/per-AC 水位控制；TxDone 报告若含 rate/airtime，可做真正 airtime 公平（LibrANPU ABI v2 已声明但 v1 未实现） | selector 语义与 token 报告字段待实测；SRAM 无空间，需复用 type41 或 DRAM | I4 C3 E2 | **P1** |
| 5 | **统一单调时基（修 u32 `mcycle` 回绕）** | TLM 记录是 u32 周期，800 MHz 下 5.37 s 回绕；用 Timer2 1 kHz epoch + host 对齐，才能做跨端因果/排队时延/AI 特征 | 每记录 +2 cycles；Timer2 空闲；无 PTP 硬件时戳 | I3 C4 E3 | **P1** |
| 6 | **关键 Hart 的 NPU 自主重启/单核恢复** | 当前关键 Hart 卡死只能 `NONBYPASSABLE` → host 整簇 reload（约 400 ms 断流）；若 `CR_CORE_BOOT`/SCU 支持单 Hart 复位，可在 NPU 内自愈 | 需读寄存器快照、先只在 Hart6 验证；写错 SCU 风险高 | I5 C2 E2 | **P2**（先探测） |
| 7 | **QUIC/五元组流状态表 + 流准入分类** | 现有 FastTable 只到 L3 CIDR；QUIC 短头 DCID 明文可见，可做每流状态/QUIC 可见性；也用于“哪些流值得卸载到 PPE/NPU”的准入判断 | EAGLE 无 SRAM，须放 DRAM；哈希≈40–70 cycles/pkt；只适合采样/首包/慢路径 | I3 C3 E2 | **P2** |
| 8 | **多流并发分片重组（单槽→多槽）** | 当前每通道仅 1 个 v4+1 个 v6 重组槽，多流交织会覆盖；扩容可根治 E4 之后的长尾问题 | EAGLE 无 SRAM；需 DRAM 表/页池；先验证 PPE 分流是否真会交织 | I3 C3 E3 | **P2** |
| 9 | **命令面写窗口白名单 + 生产关闭 NDBG 任意写** | NDBG/UART 当前允许任意 32-bit 写；发布版应限制到 SRAM/DRAM 共享窗并加 magic/长度/generation 校验 | 每命令 +5 cycles；只影响控制面 | I3 C3 E3 | **P0/P1** |
| 10 | **采样 pcap 环（DRAM 尾部）+ 队列水位/丢包原因关联** | 遥测只有 16 B 记录；用 DRAM 尾部（约 333.5 KiB =341,504 B 可用）建 1/N 采样环，带前 96 B 包头，配合 TLM 定位真实丢包 | EAGLE 明确把 `0x841A5000..0x84200000` 当 guard，需先重划分；DMA_COPY SRAM→DRAM 方向待验证 | I3 C4 E3 | **P2** |

> 其他值得保留但优先级低：Bloom 前置过滤（仅 KITE 有空闲 SRAM）、BMGR 通用对象池（语义未证）、TDMA 运行期无损背压（位语义待测）、双频组播零拷贝（纯推测，只做实验）。**KITE 的 100 KiB 空闲 SRAM 不能用于 EAGLE 默认方案**。

### 5.2 2 GB + 1.35 GHz A53 解锁的增量机会（r1b/r2b）

1.35 GHz 4×A53 + 2 GB 改变了“谁算、谁存”的分工：host 在标量/NEON/加密/大表/本地模型上明显强于 NPU；2 GB 让 host 可以持有大表、长时间序列、RAG/索引和小模型。新增机会不是把更多东西塞进 NPU，而是 **host 做重活、NPU 做“不透明段”与热片**：

| 编号 | 新机会 | 机制 | 分工 | 阶段/价值 |
|---|---|---|---|---|
| **N1** | host-pinned NPU 状态页 | 在低 1 GiB 窗内新预留 8/16/32 MiB（1 MiB 对齐）给模型 A/B 权重、事件环、版本栅栏；host 写 B 槽→`gen++`→NPU 读 gen 切换并失效缓存 | host 管内存与模型；NPU 只读/算 | **P1**（P0 只做 E1 写读回环探测）；首版仍用 2 MiB 内 1 MiB A/B，N1 作为 P1 可选扩展 |
| **N2** | 批式导出 + cached 描述符 + 批量 IDX | Host Adaptor 单帧成本 270–315 cycles（两次非缓存描述符读 146–190 + 每帧 40 cycles IDX 写 + DMA）；改 cached 描述符（每 64 B 行失效一次）、每 8–16 帧写一次 IDX、异步复制，并加 96 B 记录环/批量 DMA | NPU 负责采样/描述符；host 负责归档 | **P0/P1**；目标每帧省 150–190 cycles；需实测 DMA_COPY SRAM→DRAM 与 cached 描述符净收益 |
| **N3** | NPU 只出“可疑 16 B”，host 做 L7/IPS 判决 | NPU ≤4k 活跃流轻状态筛选（新流/超速/可疑端口/DNS-TLS 首包）→16 B 事件；host 用 2 GB + 大表 + eBPF/nft/IPS 全量判决 | NPU 只筛不判；host 判与取证 | **P1**；替代 r2 的 A4“NPU 全量 QUIC 流表”，避免用 8 KiB D-cache 硬扛 1M 项表 |
| **N4** | host 训练 + NPU 8 KiB 前向闭环 | host 用 2 GB 存储训练小型整数模型（如健康预测），把 ≤8 KiB 权重放 D-cache 常驻；NPU Hart6 以 100 Hz–1 kHz 前向，输出进 W3 事件环 | host 训练/换版权重；NPU 前向/告警 | **P1**；注意 A53 同模型可能更快，只有“帧不到 host/动作必须内联”时有优势 |
| **N5** | 多环/多租户 Host Adaptor | 2 GB 允许把 Host Adaptor out-ring 从 512 槽加深到 4k–16k，并按租户/AC 分环（若 ring2–7 存在） | host 内存池；NPU 描述符 | **P2**；先验证 ring2–7 存在与 doorbell 语义 |
| **O1** | AI 网关/流式交互的“最后一公里”保障 | A53 跑云端网关或本地小模型；NPU 用 L4S+STA-QLimit+eMLSR 治理交互流队列，弥补 host qdisc 对 WFE 卸载流无效的缺口 | A53 做 AI；NPU 做 QoS | **P1/P2**；需先跑通 C2/C3 |
| **O2** | 分层大表：host 千万条 + NPU 热片 | host 维护 80–200 MB 级 banIP/ACL/域名表；NPU 用 8 MiB 预留余量（待 E1）做 v4/v6 热桶（粗估可放 90 万 v4/38 万 v6，具体取决于槽宽） | host 全量；NPU 热片 | **P2**；依赖 8 MiB 数据区验证与换入换出协议；首版 ACL 仍是 16 KiB/768 条 |
| **O3** | NPU 线速采样 + host 大容量时序/pcap | NPU 只出 µs 级采样/直方图；host 2 GB 存 64–512 MB 环并离线分析（注意 256 MB 环在 10 Gbps 全量抓包下仅约 0.2 s，必须靠采样） | NPU 采样；host 归档/分析 | **P1**；解决“2 GB 但看不清”的问题 |
| **O4** | “头归 NPU、载荷归 A53”解耦 | NPU 做 4-Patch/PPPoE/VLAN/Ch3 分片等纯头部；A53 做 TLS/QUIC/WG 载荷与 NEON 加密 | NPU 头；A53 载荷 | **P1**；以“帧带正确 L2/L3 外套”为契约 |
| **N6** | 64 MiB `npu_page` 低窗顶部预留（P2 可选） | 0xBC000000–0xC0000000：4 KiB hdr + 2×8 MiB 权重 A/B + 12 MiB 特征镜像 + 4 MiB 事件环 + 16 MiB 遥测环 + 2 MiB 队列影子 + ≈13.996 MiB 余量（合计 64 MiB）；DTS no-map，收紧 `npu_dma` alloc-range；交接用 MIB7/8/9，不占 MIB30 | host pinned 页/NPU 消费 | **P2 可选**；需 E1/低窗 DMA 压力/`有效字节/预留≥10%/60s`；未消费即缩容；不进首版 |

**硬判据**：

- **≤100 KiB 的热表放 NPU（SRAM），≥1 MiB 的冷表放 host（2 GB）**：NPU 查 32 B SRAM 表项约 40 cycles（≈50 ns）；同样表项在 uncached DRAM 约 584–760 cycles（≈0.73–0.95 µs）；host 1M 项哈希约 200–350 cycles（≈0.15–0.26 µs，估算）。
- **模型常驻规模规则**：权重 ≤8 KiB 可逐包/毫秒级；≤64 KiB 可约 1 kHz；1 MiB 约 1 kHz 后台（10–100 Hz 合理）；8 MiB 全量遍历约 6.5–8.2 ms（单 Hart ≤100–150 Hz 慢环），**不能做逐包**。
- **A53 才是本机 AI 主算力**：4×1.35 GHz NEON 的 INT8 吞吐估算 10.8–21.6 GMAC/s，是 NPU 10% Hart6 预算（约 22.9 MMAC/s）的数百倍；1B Q4 本地 LLM 只能 1–5 tok/s（带宽/预填受限），仅夜间批处理。NPU 的 AI 价值是确定性/零唤醒/数据面内联，不是吞吐。
- **2 GB 不改变 NPU 地址上限**：NPU 只认低 1 GiB 窗；`npu_dma` 12 MiB 已被 mt76 占用约 10.7 MiB；高层已 pinned 的 `npu_pkt`/`npu_txpkt` 属于 WiFi 池，不能挪作模型。8 MiB 预留与 4–32 MiB 新 reserved node 都需 HIL。

### 5.3 三个立刻可做的 P0 最小实验（RAM-only，可回滚）

1. **E1 · DRAM 2 MiB 越界写读回环**：用 **Hart6（EAGLE 唯一 BYPASS 候选；KITE 才用空闲 Hart4）+ NDBG** 在 `0x84200000/0x849FFFFF` 做写读回环，检查 `trap_cnt/mcause` 与 `TR71` magic 未被踩。结果决定 **AI 权重区能否从 1 MiB 扩到 8 MiB**；失败只触发 Hart6 trap 或 host reload，断电回原厂固件。
2. **E2 · PLIC 192 源 pending 扫描（先只读）**：读 `0x0C001000..` pending 与优先级；若 pending 未实现，再选一个空闲源（如 100）做单源使能+default ISR 观察。目的是发现 176 条未用硬件事件通道。
3. **E3 · `mhpmevent3/4` 事件标定**：在 Hart6（EAGLE；KITE 可用 Hart4）上写 `mhpmevent3=1..31`，跑 4 KiB 步进指针追逐，找 D-cache miss/branch 事件号；无副作用，失败清 `mhpmevent=0`。

### 5.4 “被忽略的硬件组合拳”结论

- **4-Patch + Host Adaptor + 空闲时间片 → 不经过 ARM 的帧**：TR-471 已证明可自源发包；生产控制帧/探测帧/遥测帧是下一步。但 4-Patch 只能写常量，**TTL 递减/校验和增量只能预计算成对常量表或留给 PPE/CPU**。
- **Mailbox 批量 + 事件聚合 → O(命令) 唤醒降为 O(批) + O(tick)**：这是从“CPU 很忙”到“CPU 接近 0”的最直接杠杆；必须配套 DMA 一致性维护。
- **Debug CSR + 定时器 + 看门狗 → 无 CPU 自治恢复**：已实现 Hart0 心跳+Hart6 BYPASS；关键 Hart 的单核重启与锁级归因仍未证实，归 P2。
- **PCIe Inbound 窗 → WiFi 固件与 NPU 直接共享状态**：理论上可把 STA/队列水位页挂到空闲 PCIE2 窗，但跨厂商固件配合无证据，仅作 P2 能力探测，不写进承诺。

---

## 6. 重构总架构：NPU-First / Zero-CPU

### 6.1 八条设计法则

1. **硬件优先（Hardware-first）**：PPE/SOE 能以 0 CPU 完成的事，不让 NPU 做；NPU 能以有界周期完成的事，不让 A53 做。迁移到 NPU 的充分理由只有三条：**帧根本不到 host**、**能避免拷贝/描述符往返**、**需要芯片私有状态**；A53@1.35 GHz + 2 GB 更擅长的载荷加密、压缩、大表、RAG、本地小模型不硬塞 NPU。
2. **ZC0 不变量**：稳态每包路径不允许 CPU 指令、唤醒、中断、skb 分配；所有 CPU 交互必须批量化、序号化、可计量。
3. **SRAM 热、DRAM 冷**：SRAM 只放每包热状态与固定表；新状态/模型权重只进 DRAM。EAGLE 不新增 Buffer SRAM 表。
4. **单一所有者**：每张表/每个 Bridge 通道/每个队列只有一个写 owner；跨域通过只读快照、generation/epoch、无锁 SPSC；禁止双写。
5. **静态预算与可回滚**：无堆、无动态分配、无递归；每个服务有 Hart/周期/内存/批大小/看门狗/回退点；所有表可编译期断言。
6. **AI 只做弹性旁路**：AI/AOT 只在 Hart 6 的弹性时间片运行，永远可被数据面抢占、永远可关闭、永远不直接决定包生死；云端 AI 只产出建议/策略，不进入热路径。
7. **先测量后承诺**：每个性能结论必须有同机 A/B、2×2 归属、包数守恒和功耗测量；没有实测的数字只能标【推算】。
8. **2 GB 全量有效利用**：不把“空闲内存”当成绩——页缓存、RAG/索引、遥测/抓包环、pinned NPU 区和可选本地模型都应进入有效工作集；但必须保留安全余量（clean/1B 维护档均 `MemAvailable≥300 MiB`，clean 推荐≥600；黄线200/红线150仅作紧急降级触发）、无 OOM、无 Flash swap、不牺牲 ZC0/B1/B3。**“拉满”是利用率与稳定性的平衡，不是把 available 压到 0。**

### 6.2 三平面 + 两层 AI 总图

```mermaid
flowchart LR
  subgraph HPLANE["H-Plane：0-CPU 硬件快路径（PPE / QDMA / SOE / TDMA）"]
    NIC["双 10G RTL8261BE / MT7996E Wi-Fi 7"] --> PPE["双 PPE FOE 16K 表项 + QDMA/GDM"]
    PPE -->|"FOE hit：0 ARM / 0 NPU"| OUT["出端口 / Wi-Fi / WAN"]
    PPE <-->|"IPsec/ESP"| SOE["SOE 内联加解密（ARM/PPE 侧）"]
  end

  subgraph NPLANE["N-Plane：有状态 NPU 层（8×RV32IMAC @800MHz）"]
    BR["NPU Bridge 8ch + 4-Patch"]
    S0["S0 关键热路径<br/>Hart1 RX / Hart2 TX+AQM / Hart3 Host+TXDone / Hart4 Refill"]
    S1["S1 受控延迟<br/>Hart5 L4S/分片/ACL/扩展隧道 / Hart7 隧道+TR471"]
    S2["S2 弹性服务<br/>Hart6 遥测 + AOT + 微型 AI"]
    H0["Hart0 W3 巡检 / 自愈 / 遥测控制"]
    BR --> S0
    BR --> S1
    S2 -.-> H0
  end

  subgraph CPLANE["C-Plane：ARM A53 控制面（按需唤醒）"]
    LIN["Linux 7.4 + hostapd/netifd/ubus/UCI"]
    GW["云端 AI 网关 xr-ai-gw（默认关闭，显式开启）"]
    PC["策略编译器 / 模型加载 / 审计"]
  end

  PPE -->|"FOE miss / 异常 / ACL / 分片 / 隧道"| BR
  S1 -->|"回注 PPE / 出端口"| PPE
  S0 -->|"批量事件（非逐包）"| LIN
  S2 -->|"批量事件"| LIN
  LIN -->|"模板 / 策略 / 模型 / 配置"| S1
  LIN --> PC --> GW
  GW -.->|"仅建议/候选策略"| LIN
  CLOUD["云端 LLM/Embedding/训练"] <-->|"HTTPS，事件触发，预算化"| GW
```

**稳态数据流**：

1. **已知流**：NIC/Wi-Fi → PPE FOE 查表 →（可选 NPU Bridge 4-Patch 外层头改写）→ 直接出端口。**ARM 0 周期，NPU 0 周期（或仅硬件计数）。**
2. **需要状态治理的流**：PPE 分流 → Bridge 通道 → S1 Hart5/7 做 L4S/ACL/分片/隧道/遥测 → 回注 PPE；失败走安全回退。
3. **首包/异常**：PPE FOE miss → NPU 轻量分类/缓冲 → 批量上送 ARM 慢路径，或按预授权策略由 NPU/PPE 装表（**P1 待验证**）；ARM 不在逐包路径。
4. **AOT/AI**：Hart 6 在遥测/算子/推理之间弹性分时；输出只写结果页/建议，不阻塞下一 pass。
5. **云端 AI**：ARM 事件驱动 → 去抖/本地筛选 → 脱敏 → 云端推理 → 本地 verifier → 只读建议或经审批的 plan；**永远不进数据包路径**。

### 6.3 功能归属矩阵：哪些必须留在 CPU

| 功能 | 最终归属 | 逐包 ARM 周期 | 理由/边界 |
|---|---|---:|---|
| 已知流 L2 桥接/L3 路由/NAT/PPPoE/VLAN | PPE FOE + QDMA | 0 | 10G 线速的底座；不经过 NPU |
| 已知流 IPsec/ESP | PPE + SOE（ARM/PPE 侧） | 0（只计 SOE 工作） | NPU 无加密；不可把 SOE 功劳记到 NPU |
| 已知流扩展隧道外层/GRE/Geneve/QinQ/4-Patch | PPE + NPU Bridge（或 NPU 模板） | 0（NPU 侧建流时下发模板） | 4-Patch 只写常量；复杂改写仍需 NPU |
| IP 分片/重组（Ch3）、多流并发重组 | NPU Hart5（必要时 DRAM 表） | 0（异常路径） | 当前 E4 黑洞必须补；并发槽位 P2 |
| AQM/L4S/STA-QLimit | NPU Hart2/H5 | 0（NPU 周期） | 只在有队列拥塞/ECT 包时工作；64B 只做轻量动作 |
| ACL/DIRECT/SYN-cookie/FastTable | NPU Hart5（PPE 硬件 ACL 若存在则优先） | 0（NPU 周期） | EAGLE 无 SRAM；DRAM 表；16 KiB 限制 |
| WiFi RX/BA/TX/TX Done/refill | NPU Hart1/2/3/4 | 0 | S0 关键；不可被 AI 抢占 |
| MLO/eMLSR 观测/重路由 | NPU Hart0/2 + mt76 驱动 | 0（事件） | 只改新流路由；在飞包不动；24h HIL 才默认启用 |
| 遥测/TR-471/PC 采样 | NPU Hart6/7 + DRAM ring | 0 | 零中断采集；测试模式与业务流显式仲裁 |
| AOT eBPF 策略 | NPU Hart6 沙箱 | 0（慢路径） | 无 MMU 静态验证；失败 `FALLBACK_ARM` 不丢包 |
| 本地微型 AI（NPU 旁路） | NPU Hart6 弹性时间片 | 0（NPU 周期） | ≤32 KiB/≤100K MAC 的 A 级模型；只在帧不到 host/动作必须内联/需要确定性时用；只做建议/有界微调 |
| 本地 AI 主算力、RAG/embedding、1B 级小模型 | **ARM A53（1.35 GHz ×4，2 GB）** | 按事件/批处理（非数据面） | A53 NEON INT8 估计 10.8–21.6 GMAC/s（峰值），是 NPU 10% 预算的数百倍；1B Q4 约 1–5 tok/s，仅夜间/低载批处理；默认关闭 |
| 全量 ACL/IPS/banIP 大表、RAG 索引、容器、全量抓包/长时序 | **ARM A53 + 2 GB** | 0（不参与转发） | 需要 GB 级内存与文件系统；NPU 只保留 ≤100 KiB 热片/采样；全量 10G 抓包 256 MB 仅约 0.2 s，长窗口靠采样+host 归档 |
| Wi-Fi 管理、EAPOL、hostapd、beacon | **ARM A53** | 不适用 | 需要 802.11 状态机与用户态协议栈 |
| BGP/OSPF/Babel/VRRP、DHCP/DNS、netifd/ubus/UCI | **ARM A53** | 不适用 | 大内存/动态对象/MMU/进程模型 |
| TLS 1.3/QUIC 用户态、WireGuard ChaCha20、代理加密 | **ARM A53** | 不适用 | NPU 无 AES/SHA/NEON/FPU；A53 内核已配置 NEON AES/ChaCha/Poly 实现（CE 可选），EIP-93 是否服务用户态 TLS 待测 |
| 文件系统/OTA/SSH/日志/云 AI 网关 | **ARM A53** | 不适用 | 需要 MMU/页缓存/大内存/TLS |
| 云端 AI 推理/训练 | **云端**；设备只做网关 | 不适用 | 设备端只负责采集、脱敏、编排与本地验证 |

### 6.4 Hart 分工与服务等级（不重排热路径）

**当前实机 EAGLE=1 分工（已核实）**：

| Hart | 当前循环标签 | 角色 | 等级 | 故障策略 |
|---:|---|---|---|---|
| 0 | `W3H0` | 初始化、W3 50 ms 巡检、BYPASS 仲裁、自愈 | S2/Supervisor | 关键监控；自卡由 host WDT 处理 |
| 1 | `ERXD` | Eagle RXDMAD / Wi-Fi RX 主路径 | S0 | 报告不可 BYPASS |
| 2 | `ETXF` | TX fast path + per-STA AQM/ECN 钩子 | S0 | 报告不可 BYPASS |
| 3 | `EC3L` | Host Adaptor in-ring、TX Done 回收、token 结算 | S0 | 报告不可 BYPASS |
| 4 | `ERFL` | Eagle RX refill（KITE 下为 IDLE） | S0（EAGLE） | 报告不可 BYPASS；KITE 空闲可作 AI 备选（P2） |
| 5 | `HAR5` | L4S/分片/扩展隧道/ACL FastTable 统一 worker | S1 | 不可 BYPASS；stall 升级 host reload |
| 6 | `OPR6` | 遥测 + AOT 算子（唯一 BYPASS 候选） | S2 | 可 BYPASS/回退 ARM；v2 增加 AI 弹性片 |
| 7 | `TUNL` | 传统隧道 + TR-471/RFC2544 | S1 | 不可 BYPASS |

**v2 规则**：

- **不改变 EAGLE=1 的 Hart 绑定点**；只增加服务预算、批处理、观测和 AI 弹性片。避免跨 Hart 工作窃取/I-cache 污染。
- **服务等级**：S0（Wi-Fi/转发关键、硬实时）不可被抢占；S1（Bridge/L4S/分片/隧道/ACL）有界批处理；S2（遥测/AOT/AI/TR-471）只吃 S0/S1 剩余时间。S2 故障可降级，S0/S1 故障走 host WDT 恢复。
- **AI 预算治理器**：EAGLE 下 AI 只在 **Hart 6** 运行；默认平均 ≤10% Hart 6 周期（突发 chunk ≤4,000 cycles），可由策略降至 0；当队列水位/p99/丢包/CPU 唤醒超阈时自动 `ai_advise_mask=0`；AI 作业不得持有硬件互斥锁、不得 printf、不得在 trap 路径执行。KITE 配置（Hart4 IDLE、Buffer SRAM 约 100 KiB 空闲）可另行评估专用 AI Hart，但**不纳入首版**。
- **任务顺序**：Hart6 每 pass 固定 `W3 gate → 遥测(≤16 lane) → AOT OP_WORK(≤1) → AI chunk(≤4k cycles)`；OP_WORK 非空时 AI 让路；AI 每 pass 最多 1 个 chunk。

### 6.5 内存重构：SRAM 热状态，DRAM 冷状态/模型

#### Buffer SRAM（480 KiB，`0x3E800000`）

- EAGLE=1：25 块、**487,008 B**，余 **4,512 B**（守卫 4 KiB 后仅 416 B）。**首版不新增任何 Buffer SRAM 类型/表。**
- KITE：envelope `0x5EE20`，约 **100.5 KiB** 空闲；仅在 KITE 配置下可用于实验，不作为 EAGLE 默认预算。
- 若未来必须扩 Buffer 表：只能先从 TDMA TX/RX 环（各 64 KiB）回收并证明无丢包/无延迟退化，或使用 DRAM；这是 Phase 3 的容量实验，不是首版前提。
- 现有 `type41`（24 KiB AQM）和 `type140`（7.5 KiB 隧道扩展）是“贴线塞入”，必须继续保留编译期/运行时断言；不要在其上继续追加字段。

#### Data SRAM（物理 64 KiB，真正可用低 32 KiB）

| 区段 | 大小 | 现状 |
|---|---:|---|
| `.data + .bss` | ≈15.9 KiB | 当前固件，接近上限 |
| `OP_SCRATCH` | 8 KiB | AOT/沙箱/AI 激活共享；时分复用 |
| guard1 | 2 KiB | 不可用 |
| `NDBG` | 4 KiB | 现场调试；布局是接口 |
| `W3` | 2 KiB | 自愈控制页 |
| 合计 | 32 KiB | **已满；不要按“64 KiB 还有 32 KiB”做设计** |

- 高 32 KiB 是低 32 KiB 别名，不可作为独立资源。
- 共享的 eMLSR/FastTable/TLM/L4S 表已在 DRAM `0x841A5000..0x841AC9FF`，NPU 通过非缓存别名 `0x441A5000..` 访问（73–95 cycles/word）。新增冷表一律走 DRAM；只有“每包必读且能放进 D-cache”的数据才考虑 SRAM。

#### DRAM 重构布局（2 MiB 固件窗口内）

| 地址范围 | 大小 | 用途 | 访问/约束 |
|---|---:|---|---|
| `0x84000000..__image_end` | ≈53 KiB，可增长 | `.text + .rodata` 固件代码 | 每 Hart I-cache 8 KiB；热段 ≤4 KiB |
| `__stack0..__stack7` | 8×16 KiB =128 KiB，至 ≈`0x8402D000` | 每 Hart 栈（16 KiB） | 栈顶/镜像末尾须 ≤`0x84040000` |
| `0x84040000..0x840C0000` | 512 KiB | **AI Arena Bank A**：4 KiB header/manifest + ≤504 KiB 权重 + 4 KiB 结果/统计 | cached alias，只读权重；host 换模后按 64 B 行失效 |
| `0x840C0000..0x84140000` | 512 KiB | **AI Arena Bank B**：A/B 备用/回滚/双模型 | 同上；默认 Bank A 活跃，Bank B standby |
| `0x84140000..0x84180000` | 256 KiB | 护栏（代码/栈增长、未来扩展） | 禁止分配 |
| `0x84180000..0x841A0000` | 128 KiB | AOT 4×32 KiB 槽 | 保留给 eBPF 算子；AI 不占用 |
| `0x841A0000..0x841A4000` | 16 KiB | TLM_RING（16 lane×64×16 B） | 非缓存别名 |
| `0x841A4000..0x841A5000` | 4 KiB | TR-471 控制页 | 非缓存别名 |
| `0x841A5000..0x841ACA00` | 31,232 B（30.5 KiB） | eMLSR/wcid/FastTable/TLM_CTL/LANE/L4S 共享窗 | 非缓存别名；**当前已用**，不是空闲 |
| `0x841ACA00..0x84200000` | 341,504 B（333.5 KiB） | 保留/护栏/可选小环形缓冲 | 需新 ABI 与预算才能用；与上一行合计 372,736 B（364 KiB） |
| `0x84200000..0x84A00000` | 8 MiB（DTS `npu_binary` 预留） | **P1 待测扩展区** | 写读回环通过前不纳入预算；取指是否可用待测 |
| 现有 pinned 池（低 1 GiB 窗内） | ≈132 MiB | `npu_pkt` 44 / `npu_txpkt` 64 / `npu_ba` 2 / `npu_dma` 12 / `npu_binary` 10 / `npu_txbufid` | 已 pinned、已使用；**不能挪作模型**；`npu_dma` 约 10.7 MiB 已被 mt76 占用，余约 1.3 MiB |
| 新 host-pinned NPU 状态页（P1，低 1 GiB 窗内） | 8–32 MiB | 模型 A/B 权重、事件环、版本栅栏（N1） | 需新增 reserved-memory + 驱动交接 + HIL；首版不依赖 |
| 高 1 GiB（`0xC0000000–0xFFFFFFFF`） | 可达（host） | 页缓存、RAG、host-local 模型、容器 | NPU 不直接寻址；高半区地址在 NPU 侧会别名，不能把 kmalloc 页直接交给 NPU |

**AI Arena 设计决定（对 r4 的 768 KiB 作升级）**：

- 使用 2 MiB 内由栈顶/AOT 槽两端实际使用推断可用的栈后/AOT 前间隙（P0 读回测试后确认），设为 **1 MiB = Bank A 512 KiB + Bank B 512 KiB**；每 Bank = **4 KiB header/manifest + ≤504 KiB 权重 + 4 KiB 结果/统计**（4+504+4=512 KiB）。`ai_hdr` 含 magic、ABI、generation、权重偏移/长度、特征 schema、阈值、CRC、状态；权重区 ≤504 KiB，支持约 **51.6 万（516,096 B）INT8 参数/Bank**。这比 r4 的 768 KiB 单区更适合 A/B 热切换；仍远小于“大模型”需求，定位不变。
- **共享推理 kernel 放 `.text.hot`（≤4 KiB）**，模型只带描述符/权重；不占用 AOT 槽，也不为每个模型生成大段代码。若某模型必须自定义代码，才使用 AOT 沙箱的独立槽（并接受 32 KiB/120k 周期限制）。
- AI 结果页/漂移统计放 Bank 末尾 4 KiB（不含在权重区 504 KiB 内）；host 只读，NPU 写；不能与权重混放。
- 更换模型：host 验签+写 standby Bank → NPU 按 64 B 行 invalidate → CRC/generation 校验 → 原子 `SWAP`（下一次推理生效）→ 保留旧 Bank 作为回滚。**推理期间 host 不得写活跃 Bank。**

#### 缓存一致性铁律

- 权重/代码走 **cached alias**（`(pa&0x3FFFFFFF)|0x80000000`）；共享控制/遥测走 **uncached alias**（`(pa&0x3FFFFFFF)|0x40000000`）；不要混用。
- D-cache 不监听 host/DMA 写：host 写完只读模型后，NPU 必须对每个 64 B 行执行 `0xFC2` invalidate（或 `0xFC0` 写回+失效，视 dirty 状态）并 `fence`；只对 NPU 不写的行做 invalidate，避免丢 dirty 数据。
- 所有 DMA/环发布点用 `fence rw,rw`；跨 Hart 共享用无锁 SPSC + 64 B 对齐 + generation/seqlock；禁止依赖编译器 barrier（原 BUG-05）。
- 新表/新模型不得使用“堆”或动态大小；所有偏移、长度、CRC、generation 在编译期/加载期校验。

#### 2 GB 全量利用与内存分层（硬性条件）

**先纠正一个关键账本**：按 XR1710G 实际 DTS（含 `an7581-npu-wlan.dtsi`），`no-map` 预留合计约 **182 MiB**——ATF 2 + `npu_binary` 10 + QDMA0 32 + QDMA1 16 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_ba` 2 + `npu_dma` 12 + `npu_txbufid`/ramoops 等≈0.1；因此 Linux 可见约 **1.82 GiB**，不是 1.93 GiB。`npu_dma` 12 MiB 据上游/强推算约 10.7 MiB 已被 mt76 占用，可给 NPU 新表的余量仅约 1.3 MiB（本机待复核）；真正潜在扩展是 `npu_binary` 内 8 MiB 未用区（E1 待测）和低 1 GiB 内的新 pinned node（P1）。子报告中“72 MiB 预留”“1.45–1.65 GiB 模型可用”均漏算了 `npu_pkt/npu_txpkt/npu_ba`，本文按 **182 MiB** 口径修正。

**目标**：2 GB 不闲置——页缓存、RAG 索引、遥测/抓包环、NPU pinned 区、host-local 模型都进入有效工作集；以 Linux 可见 `MemTotal≈1,866 MiB` 为分母，物理分配利用率 `(MemTotal−MemFree)/MemTotal ≥97%`，即 **`MemFree≤55 MiB`**；其余主要是可回收 page cache。同时保持 `MemAvailable` 安全余量与 PSI 低压力。**不是把 `MemAvailable` 压到 0；Linux 会用 page cache 填满空闲内存，低 `MemFree` 是正常的。**

| 分区（MiB，名义） | 日常全开（云 AI 只读 + RAG/索引 + 采样环） | 1B Q4 夜间独占（维护窗口） | 说明 |
|---|---:|---:|---|
| `no-map` 预留（固件/QDMA/NPU/WiFi） | 182 | 182 | 固定不可回收；见上 |
| kernel/驱动 + 基础系统 + 网络状态（conntrack/nft/slab/skb） | ≈430 | ≈400 | Wi-Fi 7 + NPU 偏高；conntrack 封顶约 262k 流、nft set 硬上限 200 MB；pcap/遥测固定环 |
| `xr-ai-gw` + RAG 索引/embedding/缓存/审计（anon + 文件页） | ≈300（硬上限 512） | 40（卸载索引/嵌入） | 索引 ≤128 MiB、响应缓存 32、审计 32、embedding 60–80；索引尽量是只读文件 mmap（可回收），tmpfs 只放近窗 ≤32 MiB |
| Host-local AI（1B Q4 + KV + 运行时） | 0（默认关） | 950（900–1,000） | 仅夜间/维护窗口、exclusive、cgroup 限流；1B RSS 0.9–1.1GB 的机型若取 1.1GB 需再降索引/网关并保证 page cache≥300；1.5B Q4 边界、3B Q4 不成立 |
| 遥测/抓包 host 环 | 64–128 | 64 | 10G 全量 256 MB 仅约 0.2 s；长窗口靠 NPU 采样 + host 归档 |
| 新 NPU host-pinned 状态页（P1） | 16（P1 前为 0） | 16 | 低 1 GiB 窗；首版 0，E1/P1 再启用 |
| 页缓存（page cache，含只读索引/模型文件页） | ≈937 | ≈300–350 | **用 mmap/fadvise(WILLNEED)/vmtouch 预热 RAG/模型/文档；禁止用 drop_caches 制造空闲**；B10 clean 档 page cache≥933 MiB（≈50% MemTotal≈1,866 MiB）；1B 维护档≥300 MiB |
| 空闲/安全余量（MemFree；page cache 是可回收的，不重复计入） | ≤55；`MemAvailable≥300`（推荐≥600）；PSI memory avg10<1% | ≤96；`MemAvailable≥300`；PSI<2% | 无 OOM、无 kswapd/直接回收抖动、无 Flash swap；黄线 200 / 红线 150 仅作紧急降级触发，**不是验收余量** |

**操作规则**：

1. **把 2 GB 变成有效工作集，而不是闲置**：文档/RAG/模型文件放只读层，启动后低优先级预热到 page cache；日志 rollup/索引上限 128 MiB；遥测/抓包环 64–128 MiB；`xr-ai-gw`/host-local AI 用 `memory.high/max` 可回收；临时 `/tmp` 计入 RAM，必须限额。
2. **保护数据面**：`xr-ai-gw`、RAG/embedding、host-local AI 放入独立 cgroup v2（`cpu.max`、`memory.max`、`pids.max`、`io.max`）；路由/驱动关键服务设 `memory.min/low`；CPU 亲和避开网卡/NPU IRQ 核；PSI/`ksoftirqd`/B3 p99 触发自动停后台任务。
3. **不做假容量**：不启用 swap 到 Flash；ZRAM/ZSWAP 当前内核配置为关，首版保持关闭（压缩耗 CPU，会破坏 ZC0）；若未来要做，只能用于冷页且仅维护窗口，不计入 ZC0 数据面。
4. **Host-local AI 只在维护窗口**：1B Q4 `-t 2`、`cpu.max≤50%`、`memory.max≤1400M`、SoC 温度闸门、WAN 空闲 ≥10 min；运行前卸载索引/embedding；结束后恢复。默认关闭，禁止常驻交互式 LLM。
5. **测量**：`/proc/meminfo`、`/proc/pressure/memory`、cgroup `memory.current/events`、`pgscan/pgsteal`、OOM 计数；B10 验收见 §9.2。

**可选 P2 激进档：N6 `npu_page` 64 MiB（只在“拉满”目标下评估）**：

- 位置 `0xBC000000–0xC0000000`（低 1 GiB 窗顶部，与现有节点零重叠）；DTS 加 `no-map` 节点，`npu_dma` 的 `alloc-ranges` 收至 `0xBC000000` 避让；host 必须用 `ioremap/memremap`，不能用 kmalloc 指针。低 1 GiB 预留率约 **24%**（警戒 30%）。
- 内部划分（合计 64 MiB）：`hdr 4 KiB + 2×8 MiB 权重 A/B + 12 MiB 特征镜像 + 4 MiB 事件环 + 16 MiB 遥测环 + 2 MiB 队列影子 + 余量 ≈13.996 MiB`。**核心指标：`有效字节/预留字节 ≥10%/60 s`；<1% 视为无效占用，必须缩容。**
- **MIB 分工**：MIB30 保留给 AI 控制/状态（§6.6/§7.3）；`npu_page` 的基址/大小/generation 用 MIB7/8/9（原保留/未用槽，需同步更新 ABI 冲突表），不与 AI 控制冲突。
- 只作为 P2 选项，首版不依赖；先做 E1 4 MiB/8 MiB 写读回环、DMA32 压力、`tftpboot` 不覆盖检查；若 S2 显示低窗预留 >25–30% 就触发 `allocstall`，退回 32 MiB 或只用现有 1 MiB Arena。**没有真实消费的预留（预留 64 MiB 但 NPU 从不读）是无效“拉满”**。

### 6.6 XNR（XR NPU Runtime）v2：服务化 + 统一策略编译器

当前 Phase 2–3 已把 AQM/L4S、隧道扩展、FastTable、遥测、TR-471、AOT、W3 等做成独立模块，但控制面仍是多个 MIB/Mailbox 协议并存。v2 不推倒重来，而是在其上增加一层**服务运行时与策略编译**，把“能跑”提升为“可预算、可验证、可回滚、可优雅演进”。

**A. 服务清单（编译期静态生成）**

每个服务在构建期声明，工具生成 manifest 与链接断言，运行时不允许自增：

| 字段 | 说明 |
|---|---|
| `service_id/name` | 如 `wifi_rx`、`bridge_l4s`、`acl_fasttab`、`telemetry`、`aot_ops`、`ai_mlo`、`tr471` |
| `class` | S0/S1/S2；决定调度与看门狗策略 |
| `harts` | 固定绑定；EAGLE 下不得动态改绑 |
| `bridge_ch/queues` | 独占的 Bridge 通道/队列；禁止共享写 |
| `memory` | SRAM/DRAM 区间、大小、guard、generation |
| `budget` | 每包/每批最大周期、每 pass 最大描述符数、AI 平均占比、最大 chunk |
| `watchdog/fallback` | W3/PLIC/定时器；超时与错误回退 |
| `owner` | 单一写者；跨服务只读快照 |

**B. 统一策略编译器（`xr-policy` → 产物）**

输入一份版本化的声明式策略（意图/YAML，或 UCI 生成的中间表示），编译器输出并签名：

- PPE/HWNAT 流表与 tunnel 绑定配置；
- NPU 服务 manifest、模板/ACL/FastTable 表项、AQM/L4S 参数；
- AOT 算子容器（经 verifier/CRC/证书）；
- AI 模型 bank 包（若有）与特征 schema；
- 云 AI 网关的策略/工具权限配置。

所有产物带 `policy_generation`；部署走“预检→dry-run→diff→应用→健康探针→自动回滚”。**策略编译器不生成任意机器码/任意写寄存器脚本**，只接受受控模板和白名单字段。

**C. 控制面 ABI 重构**

- **命令面**：从“每条 MIB 命令一次 mailbox 中断”迁移为 **DRAM 命令环 + 单 doorbell**（FastTable 已验证的模式）；命令块 64 B × N，带 magic/version/seq/generation/ordinal/CRC；一次 doorbell 处理一批（默认 16–64 条）；主机按退避轮询 ACK，不再逐命令唤醒。
- **事件面**：NPU→host 的事件先写 DRAM/W3 事件环；仅在“≥64 条或 ≥10 ms”时通过 Q8 发一次通知；事件带 seq/类型/严重度/槽位；ring 满时 drop-oldest 并计数，绝不阻塞数据面。
- **AI 控制**：MIB30（原“保留未来扩展”）改为 `AI_DOORBELL/STATUS`，AI 的 manifest/命令/结果放 Bank 头；MIB5/6 保持 AOT 预留，不抢占；MIB7/8/9 预留给 P2 N6 `npu_page` 的基址/大小/gen。若 AI 需要多字握手，用 Bank 头控制块扩展，不去占 MIB7/8/9；不在实现中偷偷复用 stock 占用位（MIB23/31）。
- **中断合并**：Wi-Fi 管理事件、遥测高水位、mailbox、AI 完成统一进事件环；主机用 `irqaffinity`/cgroup 约束；目标 `IRQ/s ≤100`。GPIO/PCIe/Wi-Fi 事件仍需保留硬件唤醒源，不能为了低中断丢管理事件。
- **Watchdog/回滚**：S2 服务（Hart6）唯一 BYPASS；S0/S1 stall 升级到 host WDT。AOT/AI 任务均有 `mcycle`+timer 双 watchdog；失败返回默认策略，不消费/不丢包。W3 安全点检查必须覆盖所有新增循环。

**D. 迁移顺序**：先为现有服务补 manifest/计数/看门狗（不改行为）→ 再迁命令/事件批量化 → 再启用 AI Bank/云端网关 → 最后做 P1/P2 硬件组合拳（自源帧、单 Hart 重启、>2 MiB 扩展）。**禁止在没有同机基线前重写热路径。**

### 6.7 CPU 零消耗的六条机制

1. **PPE FOE 直通**：已建流完全不经 CPU、不经 NPU；这是 1e5× 的唯一主来源。
2. **4-Patch 零拷贝改写**：建流时下发模板，逐包由硬件写常量；ARM/NPU 无逐包拷贝。
3. **NPU 轻量状态机**：AQM/ACL/遥测/老化用 SRAM 常驻表 + 有界批处理；无动态分配、无 printf、无阻塞锁。
4. **批量命令 + 事件聚合**：Q8 只在事件环非空且达到阈值时通知；禁止逐包 mailbox/通知。
5. **中断合并与唤醒抑制**：IRQ 收敛、NAPI 合并、定时管理合并；目标 IRQ≤100/s、clean 档 CPU idle≥99.8%（实测 99.884%；只承诺 ZC0 时最低 99.5%）。
6. **CPU 作为按需服务处理器**：Linux 进 tickless/deep idle；NPU 独立运行；唤醒源只保留管理/首包/异常/云 AI 请求；CPU 不参与数据面循环。

**深度休眠/自主存活边界**：

- 可做：CPU 深睡，NPU + PPE 维持已建流转发、老化、计数、事件环；ARM 每 100 ms–1 s 唤醒做租约检查；自主存活窗口建议硬上限 **30 s**，超时强制唤醒与 Linux conntrack/FOE 状态对账。
- 不可做：整机 S2RAM/S3（在途 DMA/Wi-Fi 管理帧需 host）；Wi-Fi 关联/EAPOL/beacon 管理不能由 NPU 接管；状态分叉（FOE 老化 vs conntrack）必须靠对账/双代 FOE 解决；对账失败时进入安全回退（仅保留已建流，新流队列/丢弃，绝不写坏表）。

### 6.8 安全、可靠性与回退

**不可协商的不变量**：

- **无 MMU 内存安全**：所有 host 传入地址必须落在白名单窗口并做长度/对齐/溢出校验；AOT 算子必须过 verifier；模型容器必须有 magic/CRC/generation/签名（host 验签，NPU 验 CRC）。
- **无任意写通道**：发布版关闭 NDBG/UART 任意写；调试写口用一次性授权；NDBG/控制命令只允许 SRAM/DRAM 共享窗口，禁止写 `0x1EC00000` 控制段。写窗口白名单按 B8 实现。
- **AI 不掌权**：NPU AI 只输出分数/类别/有界微调；不得直接 DROP/PASS 单包；静态规则始终独立生效；模型失败/超时回退确定性策略。
- **云端不直通**：云端/LLM 输出永远只能进入 `data` 槽；写操作只能 plan→schema→diff→审批/预授权→apply→rollback；无 shell/eval/模板渲染；key 不进 prompt/audit。
- **账本分开**：PPE/SOE/NPU/ARM 的周期与计数分开报告；PPE/SOE 的功劳不能记到 NPU。

**回退表**：

| 触发 | 回退动作 | 最坏影响 |
|---|---|---|
| FOE miss 且异常队列满 | 上送 ARM 慢路径 | 首包延迟增加；不丢已知流 |
| NPU 表/credit 不足 | 不卸载该流，走 PPE 默认/ARM | 该流吞吐下降；不覆盖在用表 |
| Hart6 AOT/AI 超时/Trap | BYPASS/park，遥测/AI 降级 | 该服务停摆；转发不受影响 |
| Hart5/7 stall | `NONBYPASSABLE` → host WDT 整簇 reload | 约 260–460 ms 断流（实测区间），需双代 FOE/租约缓解 |
| Q8 事件未确认/环满 | drop-oldest + 计数；不阻塞数据面 | 丢遥测事件，不丢包 |
| ARM 休眠超过 30 s | 强制唤醒对账；失败进 safe mode | 新流排队/拒绝，旧流保留 |
| SRAM 分配/断言不匹配 | 拒绝启动/拒绝加载，不静默运行 | 启动失败，需回滚固件 |
| 云端断网/模型幻觉 | 本地只读诊断/规则兜底；`abstain` | 云 AI 不可用，转发不受影响 |

---

## 7. 本地 AI：A53 主算力 + NPU Hart 6 微型旁路（任务 4）

> 结论先行：在 4×A53@1.35 GHz + 2 GB 的硬条件下，**本机的本地 AI 主算力是 A53（NEON），不是 NPU**。A53 的 INT8 估算 10.8–21.6 GMAC/s（峰值），是 NPU 10% Hart6 预算（约 22.9 MMAC/s）的数百倍；1B Q4 模型可装进 2 GB 但只有 1–5 tok/s，只能夜间批处理。NPU 的本地 AI 定位是 **“框架内、极低延迟、确定性、省 ARM 唤醒的微型旁路”**：≤32 KiB/≤100K MAC 的决策树、LR、小 MLP、微型 1D-CNN/自编码器；**LLM、FP32、密集 CNN、每包神经推理不属于 NPU**。Host-local AI 与 NPU 旁路是两套预算，必须显式开启、单独计量。

### 7.1 硬边界：算力、缓存与内存

**算力（按实机 800 MHz）**：

- **A53 侧（先比较，再决定是否用 NPU）**：4×1.35 GHz、NEON、512 KiB L2、2 GB；INT8 峰值估算 **10.8–21.6 GMAC/s**（无 SDOT，需 `vmull/vpadal`；强推算），即使只给 1% CPU 也有约 0.11–0.22 GMAC/s，与 NPU 的 10% 预算同量级。A53 单核 1 Mpps 有 1,350 cycles/pkt，NPU 单 Hart 只有 800 cycles/pkt；A53 还无 SRAM load 的 10 周期惩罚。**所以“省 CPU”本身不是把模型放 NPU 的理由。**
- RV32IMAC 无 SIMD/MAC 阵列，INT8 MAC 至少要 1 次 `mul` 加摊薄 load/add，理论硬顶约 **0.5 MAC/cycle/Hart = 3.2 GMAC/s（8 Hart 全部只跑 AI 的乐观上限）**。考虑 load、分支、cache miss，单 Hart 实际约 **0.1–0.23 GMAC/s**。
- EAGLE 下 AI 只能在 **Hart 6 的弹性片**运行，默认平均 **≤10% Hart 6 周期**（约 80 M cycles/s）→ 10–23 MMAC/s（按 8–3.5 cycles/MAC）。突发 chunk ≤4,000 cycles，周期任务 deadline 建议 20 ms；AOT/遥测优先。
- **NPU 10% 预算下的最坏响应**（单次时延 ×10 轮转排队）：1K MAC ≈44 µs、10K ≈0.44 ms、100K ≈4.4 ms、1M ≈43.8 ms。10–50 ms 级控制只有 ≤100K MAC 的模型能保证截止时间。

| 预算/模型规模 | 10% Hart6 预算下估计推理频率（c=8…3.5 cycles/MAC） | 说明 |
|---:|---:|---|
| 1K MAC | 10,000–22,800 次/s | 决策树/逻辑回归/小 MLP，常驻、低延迟 |
| 10K MAC | 1,000–2,280 次/s | 小型 MLP/时序模型；可覆盖 100 STA×10–20 Hz |
| 100K MAC | 100–228 次/s | 事件触发/低频聚合模型 |
| 1M MAC | 10–23 次/s | B 级偏大模型，只适合非实时 |
| 5M MAC | 2–4.6 次/s | B 级上限；仍只适合低频/事件触发 |
| 50M MAC | 0.2–0.46 次/s | 属于 C 级；**不放 NPU，优先 A53** |

**内存（首版 1 MiB A/B AI Arena）**：

- Buffer SRAM 余量 4,512 B（守卫后 416 B）、Data SRAM 低 32 KiB 已满 → **权重不放 SRAM，只放 DRAM**。
- Arena 分 Bank A/B，每 Bank 512 KiB：4 KiB header/manifest + ≤504 KiB 权重 + 4 KiB 结果/统计；约 **≤51.6 万 INT8 参数/Bank**。对 A 级模型（≤32 KiB）和典型 B 级模型足够；C 级（>504 KiB 单镜像权重，或 >5M MAC/次且需 ≥1 Hz）交 A53。
- D-cache 仅 8 KiB、64 B 行、无一致性；cached alias 顺序读约 1.28 B/cycle → **≈1.0 GB/s@800 MHz**；uncached alias 约 34–40 MB/s。**权重必须走 cached alias；host 写完后按 64 B 行 invalidate；推理期间只读。**
- `OP_SCRATCH` 8 KiB 用作激活/job 状态，与 AOT 时分复用；更大的临时区放 Arena 内的 scratch 子区（需在 header 中声明，不能越界）。
- 2 GB host DRAM 让 host 可缓存更多数据/模型，但 **不会增加 NPU 的 1 MiB Arena 或每 Hart 8 KiB D-cache**；按 182 MiB no-map 修正后，2 GB 中可用于 host 模型+KV 的约 **1.34–1.43 GiB（r4b 重算，扣内核/系统/云网关与 page cache 下限）**。**1B 级 Q4：通用 1B 权重 0.52–0.60 GiB、含 KV/运行时 0.58–0.66 GiB；Llama-3.2-1B Q4_K_M 权重约 0.77 GB、RSS 0.9–1.1 GB。1.5B Q4 权重 0.78–0.90 GiB（紧）；3B Q4 权重 1.57–1.78 GiB、含 KV 1.64–1.85 GiB、含运行时 1.73–2.00 GiB，2 GB 上不成立**。若未来 E1 实验证明 8 MiB 预留区可用，可扩 NPU 权重区，但 8M MAC 单次≥35 ms（含取权约43 ms）、10% 预算下约 **1.3–2.9 次/s**，**定位仍是慢环，不是大模型加速器**。

### 7.2 模型可行域分级（以 1 MiB A/B Arena、Hart 6 10% 预算为准）

| 级别 | 规模上限 | 典型模型 | 放置 | 运行方式 | 结论 |
|---|---|---|---|---|---|
| **A** | 权重 ≤32 KiB；≤10 万 MAC；单次 ≤438 µs；常驻 | GBDT 32 树×深 4（≈3.8 KiB，128 次比较）；LR 12 特征；MLP 64-32-8（2.25 KiB）；HMM；微型自编码器；CM/HLL 4 KiB | Bank A/B；AOT 不占用；激活/栈在 OP_SCRATCH 或 Arena scratch | Hart 6，20 Hz–2.3 kHz（取决于 MAC）/事件触发 | **推荐**；只在帧不到 host、动作必须内联或需要确定性时用；常驻、省 ARM 唤醒 |
| **B** | 权重 32–504 KiB；10 万–500 万 MAC | 小型 1D/2D CNN（小通道）、小 GRU、树集成、embedding 表（128×2048=256 KiB） | 权重流式读 cached Arena；chunk 分片；大激活放 Arena | Hart 6，1–20 Hz（5M MAC 时约 2–4.6 inf/s）；单 chunk ≤4K cycles | **有条件**；超过 5M MAC/次或需要 ≥1 Hz 时归 A53 |
| **C** | 单镜像 >504 KiB，或 >500 万 MAC/次且需 ≥1 Hz，或需要 >1 GB/s 特征流 | MobileNet/EfficientNet-lite、ResNet-18、MiniLM embedding、1B/1.5B Q4 LLM（仅后台） | host DRAM（2 GB）；A53 用户态 TFLite/llama.cpp/RAG | A53 4×1.35 GHz NEON；显式开启，cgroup 限流；**不保证 CPU 0** | **归 host-local AI**；详见 §7.6 与 r4b/r5b |
| **D** | 任何需要 FP32/大视觉/实时视频生成/完整 Transformer 训练的模型 | 大视觉、视频生成、通用 LLM 训练 | 云端或专用设备 | 不在 XR1710G NPU | **不做** |

> 2 GB RAM 足够让 **1B Q4“装得下”**（1.5B Q4 很紧，3B Q4 不成立），但不等于“适合交互”：A53 无 SDOT、内存带宽与预填算力有限（1B Q4 生成约 1–5 tok/s，512–1K 上下文预填约 50–200 s），且会持续占用 CPU；任何 host-local LLM 都必须夜间/低载独占运行、默认关闭，不能算进“NPU 本地 AI”，更不能与 ZC0 同时宣称。具体 tok/s 与内存曲线见 r4b/r5b。

### 7.3 端侧 AI 部署架构

```mermaid
flowchart LR
  TRAIN["主机离线训练<br/>PyTorch/TFLite → INT8/表"] --> PACK["npu-ai-pack<br/>签名容器：ai_hdr+weights+calib"]
  PACK --> LOAD["host 验签/写 standby Bank<br/>→ NPU invalidate/CRC/generation"]
  LOAD --> BANKA["Bank A / Bank B<br/>活跃/备用，4 KiB header + ≤504 KiB 权重 + 4 KiB 结果"]
  FEAT["NPU 已有特征源<br/>type41/eMLSR/TLM/FastTable/MIB"] --> KERNEL["共享推理 kernel<br/>.text.hot ≤4 KiB"]
  BANKA --> KERNEL
  KERNEL --> RESULT["ai_result<br/>score/class/conf/action_hint"]
  RESULT --> ACT["有界动作：QLimit ±2 / AQM 参数 / MCS hint / 告警事件"]
  RESULT -.-> HOST["host debugfs/ubus 只读慢采样"]
```

1. **离线训练/量化/编译**：主机侧采集 HIL 日志/合成 pcap/配置特征；树/LR 用定点（特征 int16、阈值 int32、分数 Q8.8）；NN 用 INT8 对称量化（PTQ 优先，QAT 兜底），激活 int8 + int32 累加，sigmoid/softmax 用 256 项 LUT；禁止 libm/soft-float/动态 shape。
2. **打包**：`ai_hdr`（magic/ABI/generation/权重偏移与长度/特征 schema/最大周期/CRC/阈值）+ 权重 + 校准/统计；host 侧验签（OpenWrt/usign/构建密钥），NPU 只验 CRC32 + generation + 长度边界，不在 NPU 上做非对称加密。
3. **运行时**：共享推理 kernel 编进固件 `.text.hot`（≤4 KiB 热段）；模型只带描述符与权重；**不占 AOT 槽**。AOT 槽继续留给 eBPF 算子。若必须自定义算子代码，才走 AOT 沙箱并接受 32 KiB/120k 周期约束。
4. **调度**：Hart 6 每 pass：W3 gate → 遥测 → AOT OP_WORK → AI 至多 1 个 chunk（≤4K cycles）；AI 默认平均 ≤10% Hart6，可在压力下自动降为 0；不得持有硬件锁、不得 printf、不得在 trap 路径执行。长作业分 chunk，deadline 20 ms（周期模型）/ host 指定（后台模型）；超时/错误 → 保持上一拍或回退静态策略。
5. **特征**：首选 NPU 已有的 `type41`、eMLSR 表、`TLM_LANE`、FastTable、MIB 计数器，避免任何 ARM 拷贝；host 只在低频/稀有模型时通过 AI 控制块写入 ≤1 KiB 特征快照，禁止逐包特征搬运。
6. **输出**：只写 `ai_result{model_id, generation, score, class, conf, action_hint, deadline_miss, cycles}`；**不返回 DROP/PASS**；动作只能是有界微调（队列权重/ECN 概率/QLimit ±2/MCS hint/告警），并与静态规则 AND；模型永远没有包的生死权。
7. **装载/回滚**：`STOP → 写 standby Bank → invalidate → CRC/generation → SWAP → 启用`；保留旧 Bank；失败自动 `ROLLBACK`；新模型先影子运行 24 h 一致率/误报率达标才切入。
8. **控制接口**：AI 的 manifest/命令/结果在 Bank header；MIB30 作为门铃/状态（不占用 MIB5/6 的 AOT 预留位，也不复用 MIB23/31）；不改 AOT mailbox ABI。host 以低频命令装载/查询，不逐包通知。

### 7.4 可落地的本地 AI 工作清单

| 优先级 | 工作 | 特征源 | 模型/频率 | 输出与约束 | 风险/退避 |
|---:|---|---|---|---|---|
| 1 | **eMLSR 链路停滞预测** | eMLSR 表（sent/done/progress/state）、type41 sent/done、host_meta（rate/RSSI/PS/BA 水位） | GBDT ≈3.8 KiB，20 Hz，每 50 ms 与 BA observer 同拍 | 提前 ≥50 ms 预测 stall；只影响新流重路由，不动在飞包 | 误报导致无谓切链 → 双阈值+连续 2 拍确认；退回 W3 原判据 |
| 2 | **扫描/SYN 洪泛早期检测** | FastTable 的五元组/每源 PPS/SYN 比/端口直方图/HLL | LR 12 特征 + HLL/Count-Min 4 KiB；10 ms 聚合打分 | 与静态规则 AND 后限速/丢弃；额外丢弃 ≤1%/s | 合法突发误杀 → allowlist + 每源贡献上限；退回静态 rate-limit/SYN-cookie |
| 3 | **QoS 尾延迟预测 → STA-QLimit/ECN** | type41 probe 延迟桶、sent−done 缺口、token 水位、L4S qsample | 16 节点树/4 特征 LR，10 ms/活跃 STA（≤256） | 只允许 QLimit ±2/ECN 概率有界微调 | 预测偏低 → 队列反涨；观测窗口回滚；退回静态 QLimit |
| 4 | **故障预测与自愈诊断** | NDBG 心跳/traps/mutex 争用、sram_allocs、drop 原因、fallback 计数 | LR/树，1 Hz | 只生成告警/建议；BYPASS/恢复仍由 W3 执行 | 误判导致误 BYPASS → 连续 N 拍+仅建议；执行归 Hart0 |
| 5 | **信道/干扰识别与 MCS hint** | 每 band RSSI/NF、ACK 失败/重传、CCA、MCS 直方图（host_meta 每 50 ms 扩展） | 小树/微型 1D-CNN，1–5 Hz | 只给 rate/MCS hint；不直接写硬件 rc | 建议振荡 → 变化率限幅；驱动扫描/切换期不生效 |
| 6 | **应用分类辅助** | 首 N 包长/方向/IAF、端口、TLS 记录长度分布（明文可见） | 小型树/MLP，每流前 8 包，事件触发 | 只调 ±1 队列档/`mark`；默认 QoS 兜底 | 误分类 → 默认队列；模型只做有界建议 |
| 7 | **遥测异常/压缩** | TLM_LANE/TLM_RING、24 drop slot、16 hist bucket | 自编码器/LR，1 Hz 批处理 | 标记异常/压缩记录；原始 ring 保留 | 丢关键信息 → 原始数据双份；只读告警 |
| 8 | **设备指纹/信任评分** | 每站包长分布/IAF/TLS 头长、DHCP/NDP 行为、OUI | embedding+LR，0.2–1 Hz/站 | 信任分 → 访客 VLAN/限速/ACL 建议（需策略确认） | 指纹漂移 → 周期重训+平滑；不自动隔离 |
| 9 | **流准入/淘汰价值函数** | FastTable/PPE 命中、年龄、字节数、首包特征 | 规则/树，首包或 1 Hz；可先用 AOT | 建议哪些流值得卸载/淘汰；不直接改 FOE 老化 | 热流误淘汰 → 双队列 protected/evictable；命中率反馈 |
| 10 | **TR-471/压测异常判定** | TR471 RTT 直方图、lost/dup/late/ooo、window stall | 规则/树，测试模式内 1 Hz | 只标注异常，不中止测试 | 误判 → 仅标注；判定仍归 host/测试脚本 |

**明确不纳入**：CSI/波束权值（NPU 无 CSI 数据源）、实时视频/视觉、LLM、密集 CNN、每包神经网络、需要 FP32 的模型、通过 AI 输出直接决定包生死。

> **1.35 GHz/2 GB 下的首选顺序**：上表 1（eMLSR）与 3（QoS/QLimit）先用 A53 同模型基线（各约 5–15 µs/次与亚毫秒/拍，20 Hz/10 ms 周期下 CPU 占用很小）；只有 B5/B3 证明加载下 host worker 失约、或需要 CPU 深睡/数据面内联确定性时，才把这些模型放 Hart6。**第 2 项（1 Mpps 级扫描/SYN 检测）是 NPU 唯一因数据面位置而不可替代的项。** 其余项先做 A53/规则基线，再按影子对比决定是否值得占 Hart6。

### 7.5 三个首个 MVP（以及不可省的 MVP-0）

| | MVP-1 eMLSR 停滞预测 | MVP-2 扫描/SYN 早期检测 | MVP-3 尾延迟预测→QLimit |
|---|---|---|---|
| 模型 | GBDT 32 树/深 4 ≈3.8 KiB，128 次比较；备选 LR 12 特征 | LR 12 特征 64 B + HLL/CM 4 KiB | 16 节点树或 4 特征 LR（64 B） |
| 特征/放置 | eMLSR 表/type41/host_meta；权重 Bank 首页，激活 OP_SCRATCH | 五元组/端口/每源 PPS；权重/状态放 OP_SCRATCH 或 Arena scratch；解析沿用现有慢路径 | type41 probe/sent−done/L4S；权重 64 B 编入 header/只读区 |
| 首选位置 | **A53 先跑同模型**（5–15 µs/次，20 Hz，CPU 占用可忽略）；仅当 B5 证明满载下 host worker 失约/需 CPU 深睡时，NPU Hart6 兜底 | **NPU Hart6（唯一可行）**：特征和动作都在数据面，A53 无法在 1 Mpps 下逐包复现 | **A53 先跑**（10 ms 批处理，约 0.4% 单核量级）；只有要求 <10 µs 确定性/动作必须内联时 NPU |
| 推理/频率 | A53 基线或 NPU Hart6 20 Hz，扫 64/256 槽 | Hart 6 读聚合桶打分，10 ms 节拍 | A53 基线或 NPU Hart6，10 ms/活跃 STA（≤256） |
| 目标 | 比仅 TX-Done 判据提前 ≥50 ms；B5 24 h 零永久卡死；误报 <5%/link-hour | 50 个 SYN 内标记 ≥90% 扫描源；1 Mpps SYN 下 ARM 管理面可用 | B3 p99 不退化；理想 ≥10% 改善；额外丢弃 ≤0.1% |
| 验证 | 离线 ROC → HIL 开/关 A/B → MIB14 fault-inject（target6）验证 BYPASS | TR-471 自生成 + pcap 回放 + 合法突发误报注入 | B3 快/慢 STA A/B interleaved ≥3 轮 |
| 回滚 | 关闭 → 回 W3 TX-Done 判据；fallback 超阈自动 OFF | 关闭 → 回静态 rate-limit+SYN-cookie | 关闭 → 回静态 QLimit（MIB13 disable） |

**MVP-0（必备，不计入三个 MVP）**：同一模型先在 A53 上跑 TFLite int8/XNNPACK，测 CPU%、延迟、功耗；只有证明“省掉的 ARM 唤醒/softirq 成本 + 数据面确定性收益 > NPU 推理成本 + 调度成本”时，MVP-1/3 才上 NPU 兜底。**MVP-2 是唯一由数据面位置决定必须用 NPU 的项**；其余默认 A53，这是 1.35 GHz/2 GB 条件下更简单也更正确的答案。

### 7.6 A53 1.35 GHz + 2 GB 的“host-local AI”边界

- A53 有 NEON、512 KiB L2、2 GB DRAM，适合 **C 级模型、RAG、embedding/reranker、以及 1B/1.5B Q4 量化 LLM 的夜间/低频批处理**；但无 SDOT、内存带宽/预填算力有限：**1B Q4 生成约 1–5 tok/s（r4b 通用 1B 2.3–4.7，r5b Llama/Gemma 类 1–2；按带宽波动），512–1K 上下文预填约 50–200 s**，交互不可用；**1.5B Q4 仅在 exclusive 且不加载索引时勉强；3B Q4 权重+KV 1.64–1.85 GiB、含运行时 1.73–2.00 GiB，2 GB 上不成立**。本地 RAG 的正确形态是 **A53 检索（BM25/embedding）+ 云端生成**；本地生成只做夜间摘要草稿。
- Host-local AI 与 NPU 本地 AI 的分工：**A53 负责语义/密集计算/GB 级内存（RAG、embedding、1B 夜间批处理）；NPU 负责 ≤32 KiB/≤100K MAC、在包路径内、要求确定性/零唤醒的微型判断**。选型按“单次 MAC、频率、截止时间、特征/动作位置、模型大小”判断：特征/动作都在 NPU 且单次≤100K MAC → NPU；≥10 Hz、≤5M MAC、可接受调度抖动 → A53；>1.5B Q4、长上下文、多用户、交互式 → 云。
- Host-local AI 不属于 ZC0：只要它在推理，CPU 就有占用、功耗上升、可能影响 B1/B3；必须用 cgroup `cpu.max`（建议 ≤50% 单核或 2 核）、`memory.max`（LLM 独占 ≤1400 MiB）、`-t 2`、避开 IRQ 核；默认关闭，仅在 WAN 空闲、温度 <75–80 °C、无 B1/B3 压测、无云端请求时运行；结束后退出进程并释放。**不要为了“内存拉满”而常驻 1B/3B LLM。**
- 本地 embedding：MiniLM-L6 级 int8 约 23 MB 权重、运行时 40–80 MB；A53 每 128-token 窗口约 50–80 ms，10k 分块全量建索引约 10–40 分钟（需构建期预计算/增量更新，禁止开机全量重建）；默认只在低载窗口运行；reranker 交互路径不划算，默认关闭。
- 2 GB DRAM 让 host 可以缓存更多日志/索引/模型，但 NPU 不能直接使用全部 2 GB（只可见 1 GB 数据窗，且要 host pinned/映射）；不要用“2 GB 都是 NPU 的”做设计。完整 2 GB 预算表见 §6.5“2 GB 全量利用与内存分层”。

### 7.7 本地 AI 验收指标

- **功能**：AUC/F1、误报率、漏报率、相对规则基线的提升；必须有 24 h 影子运行与离线标注集。
- **性能**：单次推理 cycles/p99、每 chunk 周期、AI 平均占 Hart6 比例、deadline miss 率；开启 AI 后 B1/B3/B5 不得退化。
- **CPU**：训练/装载在 host（一次性）；运行时 ARM 额外周期 ≤ 事件驱动读取成本；必须证明省掉了至少一次 ARM 唤醒/softirq，否则不上 NPU。
- **资源**：Bank 边界、CRC/generation、SRAM/DRAM 水位、无泄漏；A/B 回滚成功率 100%。
- **安全**：模型签名、特征投毒/对抗样本测试、输出有界性；无直接 DROP/PASS。

---

## 8. 云端 AI：设备端网关与控制面融合（任务 5）

> 结论先行：**云端 AI 不做数据面，也不在 NPU 上运行**。XR1710G 端部署的是一个原生、事件驱动、可预算、可一键关闭的 `xr-ai-gw`（运行在 A53 Linux 用户态），把云端 LLM/Embedding/训练能力安全地接到本地运维、配置、诊断与策略生成上。它不能使 CPU 为 0；它必须被限制在低频控制面，热路径仍由 PPE/NPU 执行。**默认 Tier 0：无云，仅本地规则/检索/只读诊断。**

### 8.1 三种模式 + 2 GB 新增 M4（LAN 边缘代理）

| 维度 | M1 云端推理 + 端代理 | M2 云训练/蒸馏 + 端 NPU 小模型 | M3 云产策略 + 本地执行 |
|---|---|---|---|
| 形态 | `xr-ai-gw` 采集事件→上下文→TLS 调用云端 OpenAI-compatible API；SSE/JSON Schema | 云端/构建机训练微型整数模型→签名→NPU Bank A/B；运行时完全离线 | 云端按小时/天生成结构化策略候选→本地编译/校验→PPE FOE/FastTable/NPU AOT/AQM |
| CPU 角色 | 控制面：采集/脱敏/TLS/JSON/审计；20–60 ms CPU 典型、100–200 ms 最坏（r5 旧上界 0.1–0.3 s；待测） | 装载与事件读取；推理在 NPU | 策略编译/下发；热路径执行 0 CPU |
| NPU 角色 | 只提供遥测/特征；不跑模型 | 执行微型整数模型（A/B 级） | 执行 ACL/AQM/AOT 等策略（以既有 NPU 服务为限） |
| 网络 | 出站 HTTPS，事件触发；默认 ≤6 次/h、硬上限 18 次/h、≤2 并发、30 s 超时 | 周期导出聚合特征/下发模型；可完全离线 | 低频策略窗口；可长期沿用旧策略 |
| 延迟 | 秒级到数十秒；不可进转发/调度决策 | µs–ms（A 级）；B 级秒级 | 分钟–小时生效；数据面 0 影响 |
| 可用性 | 依赖云；断网降级本地只读/规则 | 完全离线 | 离线沿用旧策略；新威胁响应变慢 |
| 主要风险 | 注入、越权、泄密、供应商锁定 | 分布漂移、模型陈旧、误报 | 错误策略直改数据面、自动执行失控 |
| 默认状态 | Tier 1 显式开启（只读） | Tier 0 可启用微型影子模型；模型切换需门禁 | Tier 3 候选模式，默认不自动应用 |

**M4（2 GB/1.35 GHz 解锁，可选）：LAN 边缘推理代理**。XR1710G 对 LAN 设备提供 OpenAI-compatible `/v1/chat/completions`（SSE）：每设备一枚 key、租户=zone（owner/family/guest/iot）、每租户配额、统一多供应商 fallback、响应缓存（键强制 `tenant+salt`）、审计与 429 限流；并发 4；只暴露本机**只读**工具，写工具不对 LAN 暴露（高风险请求返回“需在本机审批”）。默认关闭，Tier 3 opt-in；任何缓存/检索/配额不得跨租户共享，否则一次命中就是数据泄露。

**与 ZC0 的相容条件（必须全部满足）**：

1. 不进每包路径：不注册 Netfilter/BPF/XDP 数据面钩子，不在软中断里发请求；只订阅事件/低频 debugfs 采样。
2. 异步、事件驱动：请求由事件触发（去抖后），UI/转发线程不等它；超时/失败直接放弃。
3. 预算化：请求数、token、并发、CPU cgroup 时间片四重上限；超限即拒。
4. 可完全关闭：`xr_ai.enabled=0` 后 1 s 内停进程、删 socket、撤销出站规则、取消定时器与遥测导出。
5. 执行面归 PPE/NPU：M3 的策略只能编译成受控表项/AOT 算子；M2 的推理只挂事件，不挂每包。

**关于“2 GB RAM + 1.35 GHz”**：内存变大不会改变“云端 AI 调用消耗 CPU”的事实，只让本地检索/缓存/审计/TLS 会话更宽裕，并首次支持“本地知识库 + LAN 边缘代理 + 夜间 1B 批处理”这类 2 GB 才成立的工作。预算修订（r5b）：

- `xr-ai-gw` Tier 1 常驻 **28–48 MB**（目标 32 MB，硬上限 64 MB）；RAG 索引 ≤128 MB、响应/前缀缓存 ≤32 MB、审计 ≤32 MB、可选 embedding 60–80 MB；**opt-in 索引/缓存/嵌入总上限 512 MB**，独立 cgroup。
- 上下文从 2–4K 提到 **≤32 KB（约 8K token）**；交互 Cloud 调用 20–60 ms CPU 典型（最坏 100–200 ms），用连接复用/PSK 避免每次全握手。
- 1B Q4 LLM 只允许 **exclusive 夜间/维护窗口**：内存 0.9–1.1 GB、cgroup `memory.max=1400M`、`cpu.max=50%`、`-t 2`、避开 IRQ 核、温度/WAN 空闲/PSI 闸门；运行前卸载索引/嵌入。**出厂默认关闭，交互式常驻 1B 禁止。**
- 本地 RAG：语料/索引构建期预计算（≤96–128 MB，mmap 只读），设备端只做近窗增量（≤32 MB）；`/tmp` 是 RAM，必须限额；索引/缓存不得写 overlay；**不要用 zram/Flash swap 来“缓解”内存压力**。

### 8.2 `xr-ai-gw` 架构（A53 用户态，非 NPU）

| 层 | 职责 | 明确不做 |
|---|---|---|
| 守护进程 `xr-ai-gw`（C + libubox/ubus + mbedTLS，ucode 做胶水） | 事件、上下文、脱敏、RAG、模型路由、工具层、SSE、预算、审计 | 不碰转发热路径、不做每包处理、不跑 Python 常驻运行时 |
| Linux 内核/驱动 | debugfs 遥测导出、ubus/UCI、nftables、conntrack | 不为 AI 增加 per-packet 钩子 |
| PPE/NPU | 执行已编译策略、ACL/AQM、遥测计数、（M2）微型模型 | 不跑 TLS、不跑 LLM、不跑 FP32 |
| 云端 | 推理、解释、多步工具编排、离线训练/蒸馏 | 不获得设备写权限；不直接下发可执行命令 |

**组件（可独立开关）**：

1. **`evsrc` 事件源**：hostapd/usteer/netifd/dae ubus 事件、logd 增量、debugfs `telemetry/hist/emlsr/selfheal/ndbg` 以 ≤1 Hz 采样、nft/conntrack 计数差；去抖 3 s、同类合并、≤600 事件/min；输出 `event{ts,class,tenant,severity,payload≤4KB}`。
2. **`ctx` 上下文构建与脱敏**：字段白名单 + 结构化指标；MAC→HMAC-SHA256 截断、IPv4 私网映射/公网截断、IPv6 /64 哈希、SSID/BSSID 映射、hostname 类别化；密钥/高熵串命中即整字段丢弃；默认不出网；2 GB 下上下文上限 **≤32 KB**。
3. **`rag` 本地检索 + 可选 `embed`**：BM25/FTS5 打底、向量只对 top-32 重排；索引构建期预计算并随包签名（≤96–128 MB），设备端只增量近窗（≤32 MB），mmap 只读；可选 MiniLM int8 嵌入运行时 60–80 MB（查询 50–80 ms，默认仅低载）；云端 embedding 默认关。
4. **`screen` 本地筛选**：MVP ARM 规则/EWMA/阈值；M2 后迁 NPU AOT/AI；`score<T` 直接本地结论，不上云（省 token 主力）。
5. **`router` 模型路由**：本地/云端、模型档位、供应商 fallback、预算检查、熔断（连续失败 3 次→冷却 10 min）。
6. **`tools` 工具层**：只读（`get_telemetry/get_ndbg/get_hist/get_logs/get_clients/get_flows/list_uci/diff_uci/get_bans`）；写工具（`plan_uci/apply_plan/rollback_plan/ban_ip/unban_ip`）只能由 plan 驱动。
7. **`net` 传输**：mbedTLS 出站、SSE 流式、超时/重试（退避+抖动）、响应 ≤16 KB、证书校验可选 pin。
8. **`audit` 审计**：`/var/log/xr-ai/audit.jsonl` 追加写 + 链式哈希（轮转 8×4 MB =32 MB）；计数器/指标；kill switch。
9. **`proxy` M4 LAN 入口（可选）**：独立监听（仅 LAN、TLS）、每设备 key、租户配额、4 并发、SSE、429；缓存键 `tenant+salt`；仅只读工具。

**关键接口**：

- ubus 对象 `xr.ai`：`ask{tenant,question,scope,budget_hint}`、`status`、`budget.get`、`plan.preview/apply/rollback`、`kill`、`audit.tail`（LuCI/rpcd ACL 限制）。
- Unix socket `/var/run/xr-ai/gw.sock`（0600 root，本地 HTTP/1.1+JSON 或 JSON-RPC 2.0）；CLI `/usr/bin/xr-ai`（`ask/status/budget/plan/approve/rollback/kill`）。
- MCP 可选、不依赖：只读工具可经 MCP server 暴露；工具描述随包签名固定，运行时不可变；外部 agent 调用仍受 capability token + 白名单约束。

**端到端消息流**：

```
hostapd/usteer/dae/nft/logd ──▶ evsrc ──(去抖/合并)──▶ screen
  screen ──score<T──▶ 本地结论（模板+证据 ID），零 token
  screen ──score≥T──▶ ctx（指标快照+≤20 行日志）──▶ redact ──▶ rag(top-3)
  ──▶ router(预算/供应商) ──▶ TLS ──▶ 云端 /v1/chat/completions (SSE)
  ──▶ JSON Schema 校验 ──▶ 本地 verifier 重读证据
       ├─ 只读结论 → LuCI 卡片/ubus 事件
       └─ 写建议 → plan(UCI/nft 操作+diff+前置条件+快照)
                    → 审批(PIN+TOTP) 或窄预授权 → apply → 探针 → 300 s 自动回滚
全程 ──▶ audit.jsonl（request_id/redaction_id/model/token/tool/审批/结果）
```

### 8.3 云端 AI 真正有价值的工作（按价值排序）

| # | 工作 | 输入 | 频率/时延 | 落地/权限 | 失败与降级 |
|---:|---|---|---|---|---|
| 1 | **故障根因分析** | NDBG、telemetry/hist、dmesg 尾部、客户端 RSSI/重传 | 事件驱动，≤6 次/h，≤30 s | 只读 Top-3 原因 + evidence[] | 规则 Top-3 + 原始指标直出 |
| 2 | **自然语言网络诊断** | 用户问题 + 允许的状态快照 | 按需，默认 ≤6 次/h（上限 18），≤15 s | 只读答案 + 证据 | `abstain=true` + 自助步骤 |
| 3 | **配置生成/校验/迁移** | UCI 相关段、意图、设备能力表 | ≤5 次/日，≤60 s | plan + diff，必须审批 | schema/白名单/冲突检查；300 s 回滚 |
| 4 | **安全事件分诊/封禁建议** | nft/banIP 命中、conntrack、dae 拒绝、新 MAC 扫描 | ≤12 次/h，≤10 s | IP/CIDR+TTL 候选；默认人工，窄预授权 | 保护网关/DNS/管理网段；误封率超限退回纯建议 |
| 5 | **QoS/MLO 策略优化** | STA 队列水位、L4S/ECN、eMLSR 计数、双频吞吐 | 日/周，分钟级 | 参数建议，Tier 2 需确认 | B3 A/B 对照；旧参数快照一键还原 |
| 6 | **日志摘要/时间线** | 5–15 min 脱敏日志 | 定时，分钟级 | 只读摘要/聚类 | 可回查原始行；摘要仅作索引 |
| 7 | **固件升级风险评估** | 版本/分区余量/errata/变更日志 | 每次升级，分钟级 | 只读检查清单 | 以硬门禁为准，AI 只解释 |
| 8 | **本地知识库问答** | 仓库 docs/驱动 errata/UCI 语义（本地 RAG） | 按需，≤15 s | 只读 + `doc_id#chunk` 引用 | 无命中即 `abstain` |
| 9 | **云端分析→NPU 小模型闭环（M2）** | 聚合特征/标签/标注 | 周级 | 签名模型，影子 24 h 一致率≥95% 才切换 | 一键 ROLLBACK 到旧 Bank |
| 10 | **压测报告解读** | B1–B7/TR-471 JSON | 每次回归，分钟级 | 只读结论/异常清单 | 数字只能来自输入 |
| 11 | **Wi-Fi 覆盖/信道规划** | 客户端统计/扫描（若有） | 周/月，小时级 | 信道/功率/漫游建议，需确认 | 变更后 24 h 对照；快照回滚 |
| 12 | **访客/家长控制策略** | 客户端清单 + 规则意图 | 低频，分钟级 | UCI/nft plan，需确认 | 回滚 + 到期自动失效 |
| 13 | **多步网络自动化 agent** | 诊断→修复→验证任务 | 低频，分钟级 | 每步独立计划/审批/回滚 | 单步失败即中止并回滚 |
| 14 | **本地 2 GB 扩展工作** | 更大本地 RAG/日志历史/缓存/小模型 fallback | 按需 | 本地只读或需确认；严格 cgroup 限流 | 资源超限即停；不参与 B0/B1/B3 |
| 15 | **LAN 边缘推理代理 M4**（2 GB 解锁） | LAN 设备的 OpenAI-compatible 请求、租户、配额 | 聚合 ≤200 次/h（独立维护档）；4 并发 | 只读工具；写工具不对 LAN 暴露；按租户缓存/审计 | 429 限流；跨租户 403；kill 后 503 |
| 16 | **多日日志趋势/故障回放/容量规划**（2 GB 解锁） | 7 天 rollup（≤10 MB/日）+ 近窗索引 | 夜间批处理，分钟级 | 只读报告；近窗索引 ≤32 MB | 索引失败降级为统计表；不写 Flash |

> 2 GB 内存下可增加“本地知识库/多日趋势、M4 LAN 边缘代理、本地小模型夜间摘要、语义缓存”等工作，但默认仍关闭/限流；一切以不破坏数据面为底线。**所有云端调用合计默认 ≤6 次/h、硬上限 18 次/h**；按实测 4 核合计 H_total≈6.25M，5 Mpps 无云时 c_total 已≈1.30，因此云调用只能在 B0 压测窗口之外运行，且不计入 ZC0/1e5×/c_total 承诺；突发期只做本地规则/缓存（详见 r5b）。

### 8.4 三个核心端到端 MVP + M4

| | MVP-1 只读根因诊断（Tier 1） | MVP-2 安全分诊 + banIP 候选（Tier 1.5/3） | MVP-3 配置变更 plan/审批/回滚（Tier 2） |
|---|---|---|---|
| 触发 | 用户提问或 usteer/hostapd 事件聚合 `score≥70` | nft/banIP 突增、dae 拒绝率异常、新 MAC 扫描 | 用户意图（如“给访客加 2.4G SSID 并限速”） |
| 流程 | 事件→去抖→本地筛查→上下文→云端 1 次→schema→verifier→LuCI 卡片 | 本地阈值→云端分诊→反向探测保护网段→候选→人工/窄预授权→TTL 自动解封 | 意图→云端生成 plan→schema/白名单/冲突检查→PIN+TOTP→ucode 应用→探针→300 s 回滚 |
| 预算 | ≤6 次/h；2.5K in/700 out；CPU ≈20–60 ms（最坏≤0.2 s）；p50 8 s | ≤6 次/h（突发上限12）；2K/500 token；CPU ≈20–60 ms（最坏≤0.2 s） | ≤5 次/日；3K/800 token；CPU ≈20–60 ms（最坏≤0.2 s） |
| 门禁/回滚 | 只读；I1/I3/I4/I7/I9；无写操作 | 默认人工；预授权仅同 /24 重复≥N 且 TTL≤60 min；误封率<0.5% | I2/I10 全量；禁触 mtd/fw_setenv；UCI/网络快照回滚 |

**MVP-4 · M4 LAN 边缘推理代理（Tier 3 opt-in，2 GB 解锁）**：`https://gw.local/v1/chat/completions`（OpenAI 兼容 + SSE）；每设备 key、租户=zone、每租户配额（示例 50k token/日、20 req/h）、4 并发、429；只读本机工具（`get_status/get_logs` 摘要），**不暴露任何写工具**；缓存键 `tenant+salt`；审计按租户切分；跨租户 403。必须先通过缓存/检索/审计/配额四类跨租户渗透测试才可开启。

### 8.5 安全与隐私：代码级不变量（摘要，完整 14 条见 r5/r5b）

| ID | 不变量 | 失败处理 |
|---|---|---|
| I1 | 任何出站必须带 `redaction_id` 且过字段白名单；未脱敏/含禁用字段拒发 | fail-closed，记审计 |
| I2 | 写操作只有 `plan → schema → diff → 审批/预授权 → apply → rollback_timer` 一条路径 | 违反即 abort |
| I3 | 工具调用必须有请求级 capability token（tenant+scope+nonce+TTL），参数 JSON Schema 校验，`additionalProperties=false` | 拒绝并记 `tool_denied` |
| I4 | 模型输出永不执行：无 `eval`/shell/模板渲染/动态加载；只做数据解析 | 代码扫描 + 单测 |
| I5 | 密钥不进 prompt/context/audit 明文；内存副本用后清零 | 单测 + 哨兵 |
| I6 | 默认拒绝出站：域名/端口白名单，daemon 不能访问 LAN 内其他主机 | nft + 启动自检 |
| I7 | 预算先行：请求/token/并发/CPU 计数器发送前检查，达限直接拒；不可被模型/工具修改 | 不可绕过 |
| I8 | `enabled=0` 后 1 s 内无 socket/定时器/遥测导出/出站 | 集成测试 |
| I9 | 不可信数据打 `untrusted` 标签且只进 data 槽；纯数据任务工具集为空 | prompt 组装断言 |
| I10 | 未确认变更 300 s 内自动回滚；快照 apply 前校验可读 | 定时器 + 快照校验 |
| I11 | 审计先写后回 | 顺序断言 |
| I12 | 断网时只读诊断 + 本地检索 + 规则引擎可用 | 断网演练 |
| I13 | 响应/语义缓存键强制 `tenant+salt+prompt_version`；跨租户禁止共享；语义命中仅作参考，写操作必须重新生成过 verifier | 跨租户 403 + 审计；渗透测试 |
| I14 | LAN 侧（M4）永不暴露写工具；每设备 key + 每租户独立预算/审计/检索分片；跨租户上下文/导出禁止 | 403 + 告警；M4 仅在四类渗透测试全过才启用 |

**威胁模型要点**：SSID、DHCP hostname、DNS 名、日志、工具返回值、网页内容都是不可信数据；云端/模型输出也是不可信数据。工具描述视为数据；模型无法在对话中申请新工具；高风险动作（开 WAN 端口、关防火墙、改 DNS/时间、VPN/策略路由、重启/关机、删证书、改 root 密码、写 Flash）永不给模型自动权。Provider key 放 `/etc/xr-ai/secrets/provider.key`（0600 root:root），不进 UCI/argv/env/audit；TLS 由 mbedTLS 在 A53 完成，**绝不声称 NPU 卸载 TLS**；EIP-93 是否可服务用户态 TLS 待实测。

### 8.6 默认部署形态与预算

| Tier | 默认 | 能力 | 开启方式 | 安全门禁 |
|---|---|---|---|---|
| **Tier 0 无云** | ✅ 出厂默认 | 本地规则筛查、本地检索、只读诊断、NPU 微型影子模型 | 默认即此 | 无出站 |
| Tier 1 云端只读 | ⬜ | MVP-1 对话诊断、日志摘要、知识库问答 | `uci set xr_ai.cloud=1` + key | I1/I3/I7/I9，只读工具集 |
| Tier 2 云端写 | ⬜ | MVP-3 配置 plan + 审批 + 回滚 | 再设 `xr_ai.write=1` + PIN/TOTP | I2/I10，高风险动作二次确认 |
| Tier 3 半自动策略 | ⬜ | MVP-2 窄预授权封禁、M2 模型热替换 | 再设 `xr_ai.preauth=<profile>` | 窄类 + TTL + 误封率门槛 + 一键关闭 |
| Tier 3+ M4（独立档） | ⬜ | LAN 边缘推理代理（独立维护/服务窗口） | 单独启用 `xr_ai.lan_gateway=1` + 每设备 key | 租户隔离/配额/只读工具/渗透测试；默认关，不和 B0 压测同开 |

**预算（目标，待 HIL 实测）**：

- 空闲常驻 ≤0.3–0.5% 单核；每事件 ≤0.5 s CPU；单次云调用 **20–60 ms CPU 典型、100–200 ms 最坏**（1.35 GHz + 连接复用；不含等云）；`xr-ai-gw` Tier 1 常驻 **28–48 MB**（目标 32 MB、硬上限 64 MB）；RAG 索引/缓存/embedding 合计 opt-in **≤512 MB**；索引/缓存不进 overlay、不写 Flash。
- 云端：**所有自动调用默认 ≤6 次/h、硬上限 18 次/h**、≤2 并发（M4 独立档 4 并发、≤200 次/h 且仅在维护/服务窗口）、30 s 超时、响应 ≤16 KB、输入 ≤2K token、输出 ≤600 token；每日/每月 token/费用上限；连续失败 3 次熔断 10 min。
- **云 AI 启用时 CPU 不可能为 0**；上述预算只保证它不影响 B0-B7，不能把它算进 ZC0 或 1e5× 指标。
- 内存：`xr-ai-gw` cgroup `memory.high≤256M`、`memory.max≤640M`（RSS 48 + 索引/缓存 ≤512 的折中值；r5b P1=512M/P3=768M，需 HIL 校准）；1B 夜间独占 `memory.max≤1400M`、`cpu.max≤50%`、`-t 2`，运行前卸载索引/embedding；`netifd/hostapd` 等 `oom_score_adj=-900`，`oom.group=1` 只杀 AI 组。

### 8.7 度量（上线前定义基线，上线后每周复盘）

- 诊断准确率 Top-1 ≥70%、Top-3 ≥85%（30–50 例标注集）；MTTR 相对基线 −30%。
- 误封率 <0.5%；数据出网合规率 100%（0 个禁用字段）；写操作回滚演练 100% 成功。
- 云 token 成本（Tier 1 ≤$10/月作为初始预算示例）；CPU：空闲 ≤0.5%、单次云调用 20–60 ms 典型/≤200 ms 最坏、自动调用 ≤6 次/h（上限 18）；RSS 28–48 MB（硬上限64）；离线可用性 100%（只读诊断/检索/规则）；用户干预率 ≤20%。
- 2 GB 内存：clean 档 `MemFree≤55 MiB`、`(MemTotal−MemFree)/MemTotal ≥97%`（MemTotal≈1,866 MiB）、`page cache≥933 MiB`（≈50%）、`MemAvailable≥300 MiB`（推荐≥600）；1B 夜间独占时 `MemAvailable≥300 MiB`、page cache≥300 MiB；`oom_kill=0`、`allocstall_*=0`、`pgsteal_direct=0`。
- **B0/B1/B3/B5 不得因云端 AI 退化**；开启/关闭 A/B 均需记录。

---

## 9. 重构路线图、验收与风险

### 9.1 四阶段路线（以“真值→ZC0→AI→闭环”为序）

| 阶段 | 建议周期 | 核心目标 | 主要交付 | 退出条件（硬门禁） |
|---|---|---|---|---|
| **P0 真值标定** | 1–2 周 | 建立同机基线、测量能力与安全护栏；不改数据面行为 | `bench_b0_zc0`、2×2 消融脚本、PC 采样/HPM/PLIC 扫描、E1 DRAM 越界回环、AI 1 MiB 区读回验证、A53 1.35 GHz/2 GB 内存基线 | 可复现 `c_base`（关 offload）与 `c_dp`（开 PPE/NPU）；E1 结果明确；8 Hart PC/周期采样可用；不写 Flash |
| **P1 XNR / ZC0 核心** | 3–5 周 | 服务清单/预算、批量 mailbox/Q8、CPU 唤醒抑制、AI Arena 预留、1e5× 数据面 | XNR manifest/loader、批量命令环、事件聚合、CPU idle 策略、1 MiB A/B Arena 断言、B0/B10 报告；可选 host-pinned 8–32 MiB 状态页 DTS/驱动原型（N1） | `c_dp ≤ c_base/1e5`（基线≥5,000，CPU 受限路径，低 churn）；clean 档 idle≥99.8%（ZC0 最低 99.5%）；IRQ≤100/s；72 h 零 WDT/SRAM 泄漏 |
| **P2 本地 AI + 只读云 AI** | 4–6 周 | 在不退化数据面的前提下上线微型 AI、A53 同模型基线与云端只读诊断；开始 2 GB cache-heavy 运营档 | 共享推理 kernel、Bank A/B 装载/回滚、A53 MVP-0/1/3 基线、NPU MVP-2、`xr-ai-gw` Tier 0/1、RAG 索引（只读 mmap）、脱敏/审计/kill switch；B10 内存门禁 | 影子 24 h 达标；开启 AI 后 B1/B3/B5 不退化；云 AI 数据出网 0 违规；kill switch 1 s 生效；MemAvailable≥300 MiB 且无 direct reclaim/OOM |
| **P3 闭环与规模化** | 6–8 周 | 云产策略 M3、蒸馏 M2、写审批、M4 LAN 代理、P1/P2 硬件组合拳与 2 GB 激进档 | 策略编译器、配置 plan/审批/回滚、模型蒸馏流水线、按需评估自源帧/单 Hart 重启/>2 MiB 扩展；P2 可选 N6 64 MiB `npu_page`/1B 夜间独占，逐项另立门禁 | 策略写操作 100% 回滚演练；误封率<0.5%；M4 四类跨租户渗透测试全过；N6 评估 `有效字节/预留≥10%/60s` 且低窗预留<30%；扩展项不阻塞前两阶段上线 |

> P1 是“1e5×/ZC0”的主验收阶段；P2/P3 的所有 AI/云端特性都不得回退 P1 的 B0 指标。若 P1 的 `c_base<5,000` 或 FOE 命中率不达标，先修基线/硬件路径，不靠调指标口径凑 10 万倍。

### 9.2 B0–B10 验收矩阵

| 编号 | 场景 | 核心度量 | 验收门槛（相对同机基线） |
|---|---|---|---|
| **B0 ZC0/1e5×** | CPU 受限路径（64B/NAT/隧道/AQM；另测 256B/1518B），WAN↔LAN，低 churn；FOE 命中≥99.9% | `c_base`、`c_dp`、`c_total`、CPU idle、IRQ/s、唤醒/包、2×2 归因 | 同机 `c_base≥5,000` 时 `c_dp≤0.05`（≥1e5×）；256B+ACL/L4S 允许 `c_dp≤0.10` 并报告实际倍率；clean 档 idle≥99.8%（实测99.884%；ZC0 最低 99.5%，不含 opt-in AI/云）；IRQ≤100/s；唤醒≤1/10⁵ 包；`c_total` 如实报告（按实测 4 核合计 H_total≈6.25M：5 Mpps≈1.30 cycles/pkt，64B 线速无新流≈0.47；**不承诺整机 1e5×**）；72 h 稳定 |
| **B1 线速** | 双 10G LAN↔WAN，1518B/64B 双向 | 吞吐、pps、丢包、ARM 占用 | 1518B 达 10G 线速；64B 目标 PPE 直通硬件线速 14.88 Mpps（若 PHY/驱动封顶则记录上限）；ARM 不因数据面增加 |
| **B2 Wi-Fi 7** | 5 GHz EHT160 + 6 GHz EHT320 MLO 满载 | 吞吐、RRO 丢包、TX Done 延迟、6 GHz 聚合 | 吞吐≥闭源基线；RRO 丢包率下降≥50%；无新 MLO 挂死 |
| **B3 尾延迟** | 快/慢 STA 并发 + 游戏 UDP（100B/20ms） | p50/p99/p99.9、UDP 丢包 | p99 较闭源下降≥50%（目标<35 ms），丢包<1.5%；AI/云开启不退化 |
| **B4 流与隧道** | 10 万流新建 + PPPoE/DS-Lite/MAP-T/6in4 | 建流速率、Mailbox 延迟、双 PPE 命中率、CPU | 无抖动；隧道软中断 CPU 下降≥80%；异常不丢包；建流 `c_flow` 与 F 分开报告 |
| **B5 eMLSR** | eMLSR 客户端高频漫游/休眠 24 h | 永久卡死次数、恢复时间、AI 误报 | 0 次永久卡死；若发生 <1 s 自动恢复；AI 开/关 B5 不退化 |
| **B6 稳定性** | 72 h + 故障注入（Hart6 stall、Hart5 stall、CPU 深睡 30 s） | WDT、SRAM 泄漏、恢复时间、事件丢失 | SRAM 零泄漏；Hart6 BYPASS 成功；host reload <2 s（参考实测 263–463 ms）；租约对账成功 |
| **B7 安全/代理** | dae 直连+代理并发、SOE IPsec、WireGuard、FastTable ACL | 吞吐、ARM 占用、p99、丢包 | 直连流量硬件直通；SOE IPsec 多 Gbps 且 ARM<5%；WireGuard 加密仍在 ARM（如实报告）；满载 p99 改善≥40% |
| **B8 本地 AI** | A53 MVP-0/1/3 基线 + NPU MVP-2 旁路 + 其余 NPU 候选影子模式 | 准确率/误报、推理 cycles/p99、AI 占 Hart6、CPU 节省、B1/B3/B5 回归 | 达成各 MVP 指标；B1/B3/B5 不退化；NPU AI 平均≤10% Hart6；deadline miss<1%；MVP-2 证明 A53 无法替代、其余证明优于 A53 基线；回滚成功 100% |
| **B9 云端 AI** | Tier 0/1/2 流程、脱敏哨兵、注入样本、断网、kill switch；M4 仅在单独维护档测试 | 诊断准确率、MTTR、误封率、出网违规、CPU/RSS、回滚、跨租户 | 无禁用字段出网；写操作 100% 回滚演练；kill switch 1 s；自动调用≤6 次/h、上限 18；CPU/RSS 达预算；M4 四类跨租户测试全过；B0/B1/B3/B5 不退化 |
| **B10 内存拉满** | 日常全开（cache-heavy）与 1B 夜间独占两档；stress-ng/OOM 演练 | MemFree/MemAvailable、page cache、PSI、direct reclaim/kswapd/OOM、swap/zram、B1/B3、NPU `sram_used/tlm_lost/wdt` | 物理分配利用率 `(MemTotal−MemFree)/MemTotal ≥97%`（MemTotal≈1,866 MiB，MemFree≤55 MiB）；clean 档 page cache≥933 MiB（≈50% MemTotal）；MemAvailable clean≥300 MiB（推荐≥600）；1B 维护档 `MemAvailable≥300 MiB` 且 page cache≥300 MiB、退出后恢复 clean 门禁；`allocstall_*=0`、`pgsteal_direct=0`、`oom_kill=0`、swap/zram 关闭、稳态 `pgmajfault<50/s`；B1 吞吐≥基线−2%、B3 p99≤基线+5%；NPU 计数不变；UBI 写扇区增量 0 |

### 9.3 立即开跑的 6 件事

1. **冻结当前 EAGLE 基线**：记录 `version/sram_allocs/sram_used/traps`，RAM-only 启动，采样 `c_base`（关 offload）与 `c_dp`（开 PPE/NPU），做 2×2 消融；在此之前不写任何“10 万倍已达成”结论。
2. **补齐测量面**：Hart6 Timer2 1 kHz 全 Hart PC 采样（EAGLE；KITE 才用 Hart4；BYPASS 安全、ISR 有界无锁）、`mhpmcounter3/4` 事件标定、PLIC 192 源 pending 扫描；记录 `/proc/uptime`、`/proc/meminfo`、`/proc/vmstat`、PSI、cgroup memory 事件；把 NDBG/mcycle/telemetry 读数固化进 B0/B10 脚本。
3. **落地 1 MiB A/B AI Arena**：在 `link.ld` 加 `__stack7 <= 0x84040000` 与 Arena 边界断言；host 驱动增加 Arena 映射/校验；用 host 写→NPU invalidate→读回验证缓存一致性。
4. **先改通知面，不改热路径**：把 Q8 事件先聚合到 tick/阈值再通知，禁止逐包 mailbox；清除热路径 `npu_printf`/阻塞锁；用 `IRQ/s` 与唤醒/包证明 ZC0。
5. **并行做两条 AI 基线**：A53 1.35 GHz 上跑 MVP-0（同模型 TFLite int8）；同时搭只读 `xr-ai-gw`（不接云 key，先用本地规则/检索/审计/kill switch），为 P2 做准备。
6. **验证 2 GB 拉满工作点**：按 B10 采集 clean 档 `MemFree/page cache/MemAvailable/PSI`；用只读 mmap/预热把 page cache 填到 ≥933 MiB，确认无 direct reclaim/OOM；跑一次 1B Q4 夜间独占并卸载索引，验证释放后 MemAvailable 恢复 ≥300 MiB、B1/B3 回到基线。

### 9.4 风险登记与未决问题

| 风险/未知 | 影响 | 当前处置 | 需要的数据/实验 |
|---|---|---|---|
| 实际 `c_base` 是否≥5,000 cycles/pkt | 决定 1e5× 是否成立 | 同机、关 offload、固定 pps 实测；不满足就报告真实倍率 | `perf` cycles/pkt ×3 次、不同包长 |
| PPE FOE 命中率与 NPU 能否写 FOE | 高 churn 下 `c_total` 与 Tier0 基础 | 首版只承诺低 churn；NPU 写 FOE 列 P1 研究 | FOE 计数/写表 A/B、老化一致性 |
| 2 MiB 以上取指与 10 MiB DTS 预留 | 是否能把 NPU 权重区扩到 8 MiB | 不进首版；E1 写读回环先测数据区（Hart6），取指另测 | E1 + Hart6 trap 统计 |
| 2 GB RAM 的 NPU 可见 1 GB 窗/pinned 区 | host-pinned 大模型/遥测区可行性 | 仅作 P2；首版用 2 MiB 内 Arena | 物理地址/缓存一致性/带宽实验 |
| AN7581 上 D-cache miss、分支、load 的真实成本 | 影响 AI 推理周期与包预算 | 暂用 AN7552 实测值作保守推算 | Hart6 microbenchmark（1K/8K/64K MAC、cache miss） |
| 1.35 GHz 四核持续功耗/温度与 2 GB 内存压力 | CPU idle 与 host-local AI 预算 | 不采用 1.4 GHz 四核；host AI/RAG 用 cgroup/RSS 限额 | 温度/墙插功耗、CPU idle 驻留、内存压力 |
| Hart5 在 256B+ACL+L4S 下过载 | 数据面尾延迟 | 按帧长分层；ACL 交 PPE 或拆 Hart7；AI 不占 Hart5 | 256B 压测与 Hart5 周期占用 |
| AI 误报/投毒/漂移；云端注入/越权 | 可用性/安全 | 静态规则 AND、有界动作、影子运行、A/B 回滚、I1–I14 | 标注集/红队/断网演练 |
| 2 GB anon 过量（1B LLM+RAG+容器+M4 同开） | OOM/kswapd/direct reclaim，B1/B3 与 ZC0 破功 | 只允许 cache-heavy 或单一维护档；cgroup 限额、温度/WAN/PSI 闸门、卸载索引；B10 门禁 | `/proc/meminfo`、`/proc/vmstat`、PSI、cgroup memory.events、stress-ng |
| 1B 夜间独占/ M4 LAN 代理被默认开启 | 常驻 LLM 占 4 核、M4 租户隔离/缓存泄露 | 默认关闭；1B 仅排他维护窗口；M4 单独档 + 四类跨租户渗透测试；缓存键 tenant+salt | 跨租户、缓存、检索、审计、配额四类测试 |
| 云调用超预算/1B 模型常驻 | CPU idle 下降、B3 p99 恶化、B0 不达标 | 自动调用默认 ≤6/h、硬上限 18/h；B0 压测窗口禁用云/主机 AI；host AI 维护窗口外退出 | 云调用 CPU 实测、B1/B3 A/B |
| 深睡 30 s 后 FOE/conntrack 分叉 | 丢流/错误放行 | 租约对账、双代 FOE；失败仅保留已建流 | 休眠唤醒 + 流老化故障注入 |
| 新增功能触碰 SRAM/Data SRAM 上限 | 覆盖热表/启动失败 | 编译期/运行时断言；新表只进 DRAM；不做“顺手加字段” | 构建门禁 + 72 h 水位 |

**仍待实测的高优先级参数**：① 真实 `c_base`/`c_dp`；② NPU 真实 cycles/pkt 与 800 MHz 独立标定；③ FOE 命中率与 NPU 写 FOE 可行性；④ 1 MiB Arena 读写/缓存一致性；⑤ E1 >2 MiB；⑥ A53 1.35 GHz + 2 GB 下 host-local AI 的真实吞吐与 CPU 代价；⑦ NPU/A53 功耗与温度；⑧ PLIC/HPM/Host Adaptor 未用资源。

### 9.5 禁止写法与红线

- 不写“8 核 NPU 足以扛 10G 64B 全特性”；不写“480 KB SRAM 可随意扩展表”；不写“NPU 替代 ARM 跑 TLS/路由/文件系统”；不写“CPU 绝对 0 指令/零功耗”；不写“整机效率 10 万倍”；不把 PPE/SOE 的功劳记到 NPU；不写“NPU 卸载 TLS”。
- 不把云/LLM 输出直接送进数据面；不让 AI 决定包生死；不在 AI/RAG 运行时宣称 B0/ZC0；不在未实测前把 NPU 写 FOE、8 MiB 扩展、host-pinned 大模型写进承诺。
- 所有 AI/云端默认关闭或只读；所有写操作需计划、校验、审批/预授权、回滚；所有模型/固件需签名/CRC/generation。
- 不用常驻/占满 anon LLM、RAG、容器来冒充“2 GB 拉满”；不用 zram/Flash swap；不在 B0/B1/B3 压测窗口运行 host-local AI、云 AI 或 M4；不预占 256 MiB 却从不读。

---

## 10. 结论：重构后的 XR1710G NPU 方案

**最终方案名称：XR1710G NPU-First / Zero-CPU 架构 v2（XNR）**。它由以下五部分构成：

1. **硬件快路径（PPE/QDMA/SOE）**：已知流 L2/L3/NAT/PPPoE/VLAN/IPsec 由 PPE FOE 与 SOE 0-CPU 完成；这是吞吐与能效的地板，也是 1e5× CPU 周期削减的主来源。
2. **NPU 有状态协处理层（8×RV32IMAC @800 MHz）**：Bridge 8 通道 + 硬件 4-Patch 做零拷贝改写；Hart1/2/3/4 守 WiFi RX/TX/refill/TX Done；Hart5/7 做 L4S/AQM/分片/ACL/隧道/TR-471；Hart6 在弹性时间片做遥测、AOT 与微型 AI；Hart0 负责巡检与自愈。Buffer SRAM 不新增表；Data SRAM 按可用 32 KiB 核算；状态与模型只进 DRAM。
3. **A53 控制面（4×1.35 GHz，2 GB）**：Linux、WiFi 管理、路由/DHCP/DNS/文件系统、TLS/代理加密、云端 AI 网关、策略编译器、模型加载与审计；同时是本机**本地 AI 主算力**（RAG/embedding/1B 夜间批处理，而非 NPU）。CPU 是“按需服务处理器”，不是逐包引擎；稳态数据面 ZC0，clean 档 idle≥99.8%（实测 99.884%；ZC0 最低 99.5%）。
4. **XNR 运行时与统一策略编译器**：服务清单、预算、单一 owner、静态断言、批量 mailbox/doorbell、Q8 事件聚合、AOT 校验、AI Bank A/B、watchdog/fallback；一套 ABI 管理 PPE/NPU/AOT/AI/云策略。
5. **双层 AI**：Hart6 上的微型本地 AI（A 级 ≤32 KiB/≤100K MAC，默认 ≤10% Hart6，只做有界建议/微调）；A53 上的本地 AI/RAG/1B 夜间批处理与 `xr-ai-gw` 云 AI 网关（默认无云，M1/M2/M3/M4 逐级开启，写操作全程计划/审批/回滚）。**1 MiB A/B AI Arena 放 DRAM 空闲区；2 GB RAM 扩展 host 侧缓存/RAG/本地模型，但 NPU 吞吐不因此变成 AI 加速器。**

**成功判据**：

- 同机 A/B 证明已知流、低 churn 的 `c_dp` 从 ≥5,000 cycles/pkt 降到 ≤0.05 cycles/pkt（≥10 万倍，仅此口径），并给出 2×2 归属与包数守恒；`c_total` 如实报告。
- 稳态数据面实现 ZC0：CPU 每包 0 次触碰、IRQ≤100/s、clean 档 idle≥99.8%（实测 99.884%；ZC0 最低 99.5%）；72 h 无 WDT/SRAM 泄漏；故障可回退。
- NPU 本地 AI 只在 Hart6 弹性片运行、A/B 可回滚、对 B1/B3/B5 零退化；A53 本地 AI/RAG 只在低载/夜间维护窗口；云端 AI 默认关闭/只读、I1–I14 不变量通过、写操作 100% 可回滚。
- **2 GB 内存全量有效利用**：物理分配利用率 ≥97%（MemFree≤55 MiB）、clean 档 page cache≥933 MiB（≈50%）、MemAvailable≥300 MiB（推荐≥600；1B 夜间独占≥300），无 OOM/直接回收/kswapd 抖动、无 Flash swap；黄线200/红线150仅作紧急降级触发；不为“拉满”牺牲 ZC0/B1/B3。
- 不把 PPE/SOE/NPU 的工作混记，不把“整机 10 万倍”“绝对 0 CPU”“NPU 跑 LLM/TLS”写进任何验收或宣传。

**用一句话收束用户目标**：把 *可硬件化* 的数据面 CPU 功能全部迁到 PPE/NPU，把 CPU 从逐包路径上拿掉，把 10 万倍严格限定在可证明的 CPU 每包周期/动态能耗指标上；把不能迁的控制面、加密、大模型和云端智能留在 A53/云端，并以 ZC0、预算、签名、看门狗和回滚把它们约束住。这样得到的是 **可证明、可复现、可长期演进的“接近零 CPU 数据面 + 弹性 AI 旁路”**，而不是无法兑现的整机 10 万倍口号。

---

## 附录 A：子报告冲突裁决与最终口径

> 五份子报告是证据与推导来源；本节是最终方案的**权威裁决**。后续实现、PR、宣传口径如与本节冲突，以本节为准。

| # | 子报告冲突/旧口径 | 最终裁决 |
|---:|---|---|
| 1 | **Data SRAM**：r3/r4 仍写 64 KiB 可用；r2 指出高 32 KiB 是别名；蓝图/ master-spec §1.3 按 64 KiB 排版 | **以源码为准：物理 64 KiB，只有低 32 KiB（`0x3E900000..0x3E907FFF`）可独立使用；当前已满（`.data+.bss` ≈15.9 KiB + OP 8 KiB + NDBG 4 KiB + W3 2 KiB + guards）。高 32 KiB 是别名。所有新表/模型只进 DRAM。** 需要更新 master-spec 的 §1.3 及旧文档。 |
| 2 | **AI Arena 大小**：r4 用 `0x84040000..0x84100000` 768 KiB；r2 证明 `0x8402D000..0x84180000` 约 1.34 MiB 无分配 | **升级为 1 MiB A/B Arena**：`0x84040000..0x84140000` = Bank A 512 KiB + Bank B 512 KiB；`0x84140000..0x84180000` 留 256 KiB 护栏。768 KiB 作废。 |
| 3 | **DRAM 新状态空间**：r3 称只能在 `0x841A5000..0x84200000` 372,736 B；r2 指出遗漏了栈后到 AOT 之间的 1.34 MiB 间隙 | **栈后/AOT 前间隙是首版 AI Arena 的位置（1 MiB）；`0x841A5000..0x841ACA00` 已被 eMLSR/FastTable/TLM/L4S 共享窗占用 31,232 B（30.5 KiB），不是空闲；`0x841ACA00..0x84200000` 为 341,504 B（333.5 KiB）留作护栏/未来小缓冲；两段合计 372,736 B（364 KiB）；`0x84200000..0x84A00000` 8 MiB 属于 E1 待测扩展，不进首版预算。** |
| 4 | **Hart4 是否空闲**：r2/r3 部分文字称 Hart4 空闲（KITE）；r1/live2 显示 EAGLE Hart4=ERFL | **当前实机是 EAGLE=1，Hart4 承担 RX refill，不空闲；Hart4 空闲只属于 KITE 配置（实验备选），不写进 EAGLE 默认方案。** 新 AI/扩展只能用 Hart 0/6 的弹性余量，且 AI 只在 Hart6；P0 的 E1/E2/E3 与 PC 采样在 EAGLE 下用 Hart6（BYPASS 安全）或 Hart0 巡检余量，**不得动 EAGLE Hart4**。 |
| 5 | **10G 256B 包率**：曾出现 1.488 Mpps（1G 的值） | **统一为 4.529 Mpps**（含 20 B 开销，`1.25e9/(256+20)`）；64B=14.881、512B=2.350、1518B=0.813 Mpps。 |
| 6 | **1e5× 的范围**：r3 用 `c_dp` 及部分 `c_total` 门槛；r5/正文有时把云 AI/本地 AI 也算入；r3b 指出 1.35 GHz 下简单 1518B 软件转发可能已线速 | **10 万倍只承诺稳态数据面 `c_dp`（同机基线≥5,000，目标≤0.05）及同口径 CPU 动态能耗；必须限定在 64B/NAT/隧道/AQM 等 CPU 受限路径；1518B 简单转发若已线速则只报实测倍率。`c_total`、整机吞吐、整机每焦耳吞吐、通用算力、本地 AI、云端 AI 均不用 10 万倍口径。** |
| 7 | **NPU 写 FOE**：r3 把“NPU 写 FOE”作为 Tier0 成立前提；r2 指出 PPE FOE 写入仍由 host API 主导，NPU 只按主机下发的 80 B 表项写 | **NPU 写 FOE 是 P1 研究项，不是 Tier0 前提。Tier0 只承诺“已知流 + 低 churn”；`c_total` 按实测 H_total/F 报告；高 churn 建流摊销如实报告。** 若 P1 证明 NPU 可安全装表，再扩 Tier0 场景。 |
| 8 | **T0-3 c_total / H 口径**：r3b 把 7.5 h 空载 idle 99.884% 折算成 H≈1.56M（单核等效）；用它代入 `H/pps` 并把 5 Mpps、c_total≤0.5 写成 F≤34（ARM）/229（NPU 3k） | **必须用 4 核合计 H_total≈6.25M（单核等效 1.56M）。5 Mpps 即使 F=0，c_total≈1.30 cycles/pkt（相对 5,000 约 3.8×10³×）；64B 线速无新流约 0.47（约 1.06×10⁴×）；整机口径不承诺 1e5×。** 删除“5 Mpps 下 c_total≤0.5 / F≤34”门槛；c_dp 仍是唯一 1e5× 口径，c_total 按实测 H/F 报告。 |
| 9 | **AI 运行位置**：r4 正文前段允许 A 级模型编译进 Hart4/5 数据面或 Hart5 内联；后段又规定只跑 Hart6；r5 说 M2 跑 Hart6 AOT | **EAGLE 下 v1 只允许 Hart6 弹性片运行 AI；Hart1/2/3/4/5/7 不加 AI 轮询/模型推断。KITE 配置下 Hart4 专用 AI 只作 P2 备选。** Hart5 内联只允许确定性规则/原有 AQM，不允许模型。 |
| 10 | **A53 频率**：r5 引 1.25 GHz，r3 用 1.3/1.4 GHz，r4 用 1.4 GHz | **硬性条件：4×A53 默认最高 1.35 GHz（stock 1.2 GHz，boost 默认开）；1.4 GHz OPP 仅单核/经应力测试后使用，不作为四核持续基线。** 所有估算按 1.35 GHz 重算并标注假设。 |
| 11 | **AI 算力口径**：r1 写“≈0.6 G int-op/s”；r4 写“3.2 GMAC/s 硬顶、单 Hart 0.19–0.23 GMAC/s” | **两者不矛盾，但必须区分**：6.4 G 发射槽/s 是理论峰值；3.2 GMAC/s 是“全部 8 Hart 只做 AI、每 MAC 2 cycles”的硬顶；0.1–0.23 GMAC/s 是单 Hart 现实估计；0.6 G int-op/s 是对 load-heavy 路径的保守 derate。**最终正文用“硬顶/单 Hart 现实/默认 10% Hart6 预算 10–23 MMAC/s”三层口径。** |
| 12 | **AI 控制接口与 AOT 槽**：r4 用 MIB5/6（AOT ABI v2 预留）+ AOT 槽 0 放模型描述符；r5 也沿用 MIB5/6；r2b N6 提 MIB30/8/9 | **AI 不占用 MIB5/6 与 AOT 槽**：模型 header/权重/结果放 Bank A/B；MIB30（原保留）作为 AI doorbell/status；MIB7/8/9 预留给 P2 N6 `npu_page`（基址/大小/gen）；AOT 槽专留 eBPF。不偷偷复用 MIB23/31。 |
| 13 | **模型规模/定位**：r5 M2 写“≤1 KB 权重”；r4 写 768 KiB/≤750K 参数；r4b 给出 A≤32 KiB、B≤512 KiB/≤5M MAC；本方案 1 MiB A/B | **A 级 ≤32 KiB/≤100K MAC；B 级 32–504 KiB/100K–5M MAC；C 级 >504 KiB 或 >5M MAC 且需 ≥1 Hz → A53；D 级云/不做。单 Bank =4 KiB header + ≤504 KiB 权重 + 4 KiB 结果（512 KiB），≈51.6 万 INT8 参数，A/B 两 Bank；“≤1 KB”是典型树/LR 规模，不是上限。** |
| 14 | **2 GB RAM 的归属/用法**：r1b/r4b/r5b 用 72 MiB 预留；用户要求“把内存利用率拉满”；r2b 提议 64 MiB `npu_page`；r3b 主张 cache-heavy | **按实际 DTS 修正 no-map 约 182 MiB（含 npu_pkt/npu_txpkt/npu_ba），Linux 可见约 1.82 GiB（MemTotal≈1,866 MiB）；2 GB 主体给 host 可回收文件页/页缓存（clean 档 page cache≥933 MiB，约 50% MemTotal）+ 有界 anon；NPU 首版只用 2 MiB 内 1 MiB A/B Arena，`npu_page` 64 MiB 是 P2 可选激进档（未用即缩容）。不能把 2 GB 写成 NPU 可用，也不能把 anon/LLM 塞满。** |
| 15 | **“CPU 0”/“云端 AI 0 CPU”**：r3 强调 c_total/housekeeping；r5 明确云端调用耗 CPU | **ZC0 只约束稳态数据面每包路径；clean 档 idle≥99.8%（实测空载 99.884%，4 核合计 H_total≈6.25M cycles/s、单核等效 1.56M），只承诺 ZC0 时最低 99.5%；不是绝对 0 指令。云端 AI 每次调用典型 20–60 ms CPU（最坏 100–200 ms），默认 ≤6 次/h、硬上限 18 次/h，M1/M2 只能在低频控制面，M3 才是执行面 CPU≈0；B0 压测窗口禁用。** |
| 16 | **2 MiB 是硬件窗/10 MiB 摆设**：旧蓝图称 2 MiB 映射区 | **2 MiB 是软件链接/驱动 `max_size` 预算；DTS 预留 10 MiB；数据面可访问 1 GiB 窗；8 MiB 数据区与 >2 MiB 取指均待 E1 实测。** |
| 17 | **“A53 只做控制面，本地 AI 都归 NPU”**：旧方案/任务口气；1.35 GHz + 2 GB 后 r1b/r4b 重估 | **A53 是本机本地 AI 主算力（NEON 峰值估算 10.8–21.6 GMAC/s，是 NPU 10% 预算数百倍）；1B Q4 只在夜间/低载独占跑 1–5 tok/s，1.5B Q4 紧、3B Q4 不成立；MVP-1/3 先跑 A53 基线，只有 MVP-2 由数据面位置决定必须用 NPU。** |
| 18 | **“2 GB 拉满 = 占满 anon/LLM”**：r1b/r3b/r5b 均反对；r4b 给 1B 模型内存 | **有效利用 = page cache-heavy + 有界模型/RAG：clean 档 MemFree≤55 MiB（MemTotal≈1,866 MiB）、page cache≥933 MiB（≈50%）、MemAvailable≥300 MiB（推荐≥600）；1B 夜间独占 `memory.max≤1400M` cgroup、MemAvailable≥300 MiB，且卸载索引/嵌入；无 swap/Flash、无 zram（首版）、无 OOM/direct reclaim。** |
| 19 | **`npu_page`/8 MiB 预留/主机 pinned 容量**：r2b N6 提 64 MiB@0xBC000000；r1b 指出 NPU 契约区仅约22 MiB；r2/r2b 指 8 MiB 待测 | **首版不用 N6、不依赖 8 MiB：只用 2 MiB 内 1 MiB A/B + 现有 2 MiB 内 8 MiB 预留作为 E1 待测。N6 64 MiB 是 P2 可选：4 KiB hdr+16 权重+12 特征+4 事件+16 遥测+2 队列+≈14 余量=64 MiB；需 DTS 新 no-map 节点、收紧 `npu_dma` alloc-range、低窗预留<30%、`有效字节/预留≥10%/60s` 才保留；未消费就缩容。MIB30 归 AI，npu_page 交接用 MIB7/8/9。** |
| 20 | **内存/CPU 预算**：r5 用 8–12 MB RSS、≤20 次/h、0.1–0.3 s; r5b 改 28–48 MB、6–18 次/h、20–60ms; r4b 用 1200M memory.max; r5b 用 1400M | **Tier1 常驻 28–48 MB（硬上限 64 MB）；云调用默认≤6 次/h、硬上限18次/h；`xr-ai-gw` memory.max≤640M（RSS 48 + 索引/缓存 ≤512），1B exclusive memory.max≤1400M；上下文≤32 KB；索引/缓存/embed总上限512 MB；1B 夜间独占与 RAG/容器互斥。** |

---

## 附录 B：证据索引与复用说明

### B.1 五份主报告 + 五份硬件追加报告（保留原文件，不被本文修改）

| 文件 | 内容 | 用法 |
|---|---|---|
| [`reports/r1-landscape.md`](reports/r1-landscape.md) | 12 类 58 个 NPU 利用方案、Z1–Z12 证伪、Top 10 候选 | 方案全景与已核实事实主索引 |
| [`reports/r2-unexplored.md`](reports/r2-unexplored.md) | 21 个未利用点、ICE 表、Top 8、E1–E3 实验、2 MiB 之谜/Data SRAM 32K 证据 | 新机会与内存容量证据；与本文附录 A 裁决配合使用 |
| [`reports/r3-extreme.md`](reports/r3-extreme.md) | 指标公式、线速/主频敏感性、Tier 0/1/2、2×2 消融、参考负载 | 1e5×/ZC0 数学与验收方法；以本文修正的 c_total/AI Arena 为准 |
| [`reports/r4-local-ai.md`](reports/r4-local-ai.md) | INT8 硬顶、模型分级、权重缓存、MVP-0..3、AOT 复用 | 本地 AI 物理边界；以本文 1 MiB A/B、Hart6-only、800 MHz 口径为准 |
| [`reports/r5-cloud-ai.md`](reports/r5-cloud-ai.md) | M1/M2/M3、`xr-ai-gw` 组件、14 项工作、12 条不变量、默认 Tier 0–3 | 云端 AI 网关与安全设计主参考；以本文 1.35 GHz/2 GB 预算修正为准 |
| [`reports/r1b-hardware-1p35g-2g.md`](reports/r1b-hardware-1p35g-2g.md) | 1.35 GHz/2 GB 下 58 方案重估、A53/NPU 对比、2 GB 三区版图与利用率门禁 | A53 载荷/大表/小模型的分工证据；72 MiB 预留在本文修正为 182 MiB |
| [`reports/r2b-hardware-1p35g-2g.md`](reports/r2b-hardware-1p35g-2g.md) | 2 GB 地址分级、N1–N6、Host Adaptor 批量化、64 MiB `npu_page` 激进档、利用指标 | 2 GB/内存拉满与 host-pinned 设计；N6 仅作 P2 可选 |
| [`reports/r3b-hardware-1p35g-2g.md`](reports/r3b-hardware-1p35g-2g.md) | 1.35 GHz `c_base` 重算、实测 idle 99.884%、cache-heavy 内存口径、Tier 重核 | 1e5× 边界、功耗修正；其 H≈1.56M 按单核等效处理，本文改按 4 核合计 H_total≈6.25M 并重算 c_total；72 MiB 预留在本文修正为 182 MiB |
| [`reports/r4b-hardware-1p35g-2g.md`](reports/r4b-hardware-1p35g-2g.md) | A53 本地 LLM 内存/速度、NPU 1 MiB A/B 预算、三方决策树、2 GB 反例 | 本地 AI 分级与 MVP 首选取舍；`memory.max` 以 r5b 最新 1400M 为准 |
| [`reports/r5b-hardware-1p35g-2g.md`](reports/r5b-hardware-1p35g-2g.md) | 28–48 MB 网关 RSS、本地 RAG/embedding、M4 LAN 代理、2 GB 拉满/降级/OOM 防护 | 云端 AI 与 2 GB 内存利用主参考 |

### B.2 本地源码/实机证据

- 白皮书：`/home/lishujun/.dsh/attachments/v1/files/39/39a2b55e…/xr1710g_nextgen_npu_firmware_blueprint.md`（附件只读原件）。
- `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`：EAGLE 内存/邮箱/Hart 权威表（**Data SRAM 64 KiB 与旧布局以当前源码纠正**）。
- `docs/npu-moonshot/phase1-hil-verification-report.md`：热重载 263 ms、ABI/PCIe/trap 修复过程；旧数据仅作历史参考。
- `.npu-moonshot-tmp/live2_npu.txt`：当前实机 NDGB（25 块、487,008 B、`clock_hz=800000000`、8 Hart loop）、telemetry/TR-471 状态。
- `.npu-moonshot-tmp/ClankerNPU/docs/platform.md`：周期成本、ISA、缓存/非缓存别名、D-cache 行操作；`docs/memory.md`、`docs/dma.md`、`docs/wifi-eagle.md`、`docs/tunnel.md`。
- `.npu-moonshot-tmp/ClankerNPU/` 当前源码：`npu_regs.h`（Data SRAM 32K 别名、DRAM 窗口、共享窗）、`link.ld`（2 MiB/32 KiB 断言）、`npu_bridge.c`（4-Patch）、`npu_ppe.c`（16K FOE/HWNAT）、`npu_fasttab.c`、`npu_op.c`（AOT 沙箱）、`npu_tlm.c`、`npu_tr471.c`、`npu_w3.c`、`npu_op_abi.h`。
- `target/linux/airoha/dts/an7581.dtsi`、`an7581-npu-wlan.dtsi`、`an7581-gemtek-common.dtsi`：A53 OPP、`npu_binary` 10 MiB、`npu_pkt` 44 MiB、`npu_txpkt` 64 MiB、`npu_ba` 2 MiB、`npu-dma` 12 MiB；编译后 DTB 中确认 `npu-binary@84000000`、`npu-pkt@8a000000`、`npu-txpkt@8cc00000`、`npu-ba@90c07000` 均存在。
- `.npu-moonshot-tmp/live2_head.txt`：7.5 h `/proc/uptime` 26978.05/107787.25 → 4 核 cluster idle 99.884%，busy 124.95 CPU-s；折算 **4 核合计 H_total≈6.25 M cycles/s@1.35 GHz（单核等效 1.56M）**；作为 housekeeping 基线（含 boot/iperf/hostapd，保守）。
- 内核 `.config`（r1b 核查）：`HZ=250`、THP/ZRAM/ZSWAP 关闭、XDP_SOCKETS 未开、CPU governor performance、AES/ChaCha/Poly ARM64 实现已配置；容器/Docker 等未选（需另开）。
- `target/linux/airoha/an7581/base-files/etc/config/cpufreq`、`etc/init.d/cpufreq-tuning`：1.2/1.35/1.4 GHz 的默认值与安全说明。
- `target/linux/airoha/patches-7.4/992-*.patch`：内核侧恢复/遥测/AOT/AQIM 补丁。
- `docs/npu-moonshot/phase0-re-diff-report.md`：闭源 1,304 处 MMIO/234 唯一地址、SOE 0 命中；用于“SOE 非 NPU 直接能力”的基线证据。

### B.3 关键计算复算

- 10G 线速：`pps = 10e9 / ((L+20)*8)`；64B=14,880,952；256B=4,528,986；512B=2,349,624；1518B=812,744。
- 单 Hart 预算：`B_hart = 800e6 / pps`；64B=53.8，256B=176.6，512B=340.5，1518B=984.3 cycles/pkt；8 Hart 聚合 = 8×。
- 1e5×：`R = c_base / c_dp`；`c_base=5,000, c_dp=0.05 → 1e5`；`c_base=20,000 → 4e5`；`c_base<5,000` 时按实际计算，不得沿用 1e5。
- 整机 cycle 口径：`c_total = c_dp + F·c_flow/pps + H/pps`（H 为 4 核合计）；示例 5 Mpps、c_flow=20,000、H_total=6.25M、c_dp=0.05：F=0 → 1.30 cycles/pkt；F=10 → 1.34；F=100 → 1.70；F=1,000 → 5.30；F=10,000 → 41.3。64B 线速 14.88 Mpps、F=0 时 H/pps≈0.42，c_total≈0.47。
- AI 预算：`Hart6 10% = 80 M cycles/s`；`MAC/s = 80e6 / c`；c=8→10 MMAC/s，c=3.5→22.9 MMAC/s；1K/10K/100K/1M MAC 的每秒次数按此折算。
- AI Arena：`0x84140000 - 0x84040000 = 0x100000 = 1,048,576 B`；Bank A=`0x84040000..0x840C0000`，Bank B=`0x840C0000..0x84140000`；每 Bank =4 KiB header + ≤504 KiB 权重 + 4 KiB 结果/统计。
- 2 GB 账本：no-map≈182 MiB（ATF2+`npu_binary`10+QDMA0 32+QDMA1 16+`npu_pkt`44+`npu_txpkt`64+`npu_ba`2+`npu_dma`12+小表）；Linux 可见≈1,866 MiB；`npu_dma` 12 MiB 约 10.7 MiB 已被 mt76 占用，余约 1.3 MiB。
- 内存“拉满”：`(MemTotal−MemFree)/MemTotal ≥97%`（MemTotal≈1,866 MiB，MemFree≤55 MiB，主要是可回收 page cache）；clean 档 `page cache≥933 MiB`（≈50%）；`MemAvailable≥300 MiB`（推荐≥600；1B 维护档≥300）；黄线200/红线150仅作紧急降级；无 OOM/direct reclaim/kswapd 抖动、无 swap/zram。

> **文档维护规则**：任何新表/模型/接口合入前，先更新本文件附录 A 的裁决并复跑 B0–B10 对应门禁。子报告中的未复核数字不得直接进入宣传口径。
