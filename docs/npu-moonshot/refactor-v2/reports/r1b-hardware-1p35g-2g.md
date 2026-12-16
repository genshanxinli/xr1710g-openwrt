# R1b · 4×Cortex-A53@1.35 GHz + 2 GB DRAM 条件下的再评估

> 前置硬条件（运维给定，本轮作为事实基线）：**主控 4×Cortex-A53，默认上限 1.35 GHz（stock 1.2 GHz；1.4 GHz 仅单核/应力测试后可用）**；**DRAM 2 GB**。
> 本报告只回答一件事：在这个条件下，r1（`r1-landscape.md`，58 个方案）里哪些"相对 CPU 基线"的结论要改判，以及 2 GB 带来哪些**新**利用面。
> 标记：**【已核实】**= 本仓库源码/配置/DTS/日志可直查；**【强推算】**= 由已核实常数按明确假设推导；**【待实测】**= 需实机一次测量才能定论；**【推测】**= 无代码/无数据。
> 延续缩写：`FW/` = `.npu-moonshot-tmp/ClankerNPU/`；`SPEC` = `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`；`LIVE` = `.npu-moonshot-tmp/live2_npu.txt`；`KCFG` = `build_dir/.../linux-7.4-rc4/.config`；`DTS` = `target/linux/airoha/dts/an7581.dtsi`。

## 0. 结论速览

1. **1.35 GHz 的 A53 单核在标量/向量/加密上就比一个 NPU hart 强约 1.5–3×，FP32/INT8 SIMD 更是无法比较（NPU 无 FPU、无向量）。** 因此 r1 里"收益"一列必须重读为**"省掉 A53 的 skb/中断/拷贝周期"**，而不是"NPU 算得更快"。
2. **改判集中在"载荷类"工作**：TLS/IPsec 载荷、WireGuard、压缩、向量/小模型、全量流表、全量抓包——全部留在 A53；NPU 只保留"帧还在 WiFi 芯片队列里、A53 根本看不见"的那一段（RRO/TX Done/L4S/AQM/eMLSR/4-Patch/Ch3 分片/线速采样）。**r1 的数据面归属基本不变，算力类归属几乎全部反转。**
3. **2 GB 只扩大 host 可用面**（可用 ≈1.93 GB，扣 72 MB 预留），**NPU 侧容量一点没变**：可寻址仍 `0x80000000–0xBFFFFFFF`（1 GB），固件窗 2 MB（另有 8 MB 预留余量），`npu-dma` 池 12 MB 且 mt76 的环/RRO/TXD 已吃掉 ~10.7 MiB → 真正可给 NPU 做表的空间约 **9 MB**。
4. 五条新机会全部建立在"**host 存得多、算得动；NPU 只做不透明段**"的分工上。收益最确定的是 O1（AI 网关/流式交互 + L4S/eMLSR）与 O2（host 千万条 + NPU 9 MB 热片）。
5. 三个反例正好是 r1 中"看起来像算力"的条目：**载荷加密、全量大表/抓包/容器、本地小模型与通用计算**——迁到 NPU 只会更慢、更难维护。
6. **2 GB 的"拉满"必须拉在可回收内存上**：NPU 契约区（22 MB：固件窗 10 + DMA 池 12）是封闭的，剩下 1976 MB 全归 Linux；正确水位是 `MemAvailable 250–300 MB`、page cache 900–1100 MB、硬占用 602–952 MB（三档见 §9），**零 swap、零 ZRAM、零周期性 drop_caches**。

## 1. 新基线事实（只列可信项）

| 项 | 事实 | 证据 / 标记 |
|---|---|---|
| CPU 拓扑 | 4×`arm,cortex-a53`，`cpu_opp_table` 共享，L2 `0x80000`=512 KiB、64 B 行、unified | `DTS:101-162` 【已核实】 |
| OPP 档位 | 500–1400 MHz，50 MHz 一档；**1250/1300/1350/1400 均标 `turbo-mode`** | `DTS:258-282` 【已核实】 |
| 频率策略 | `CONFIG_CPU_FREQ_DEFAULT_GOV_PERFORMANCE=y`（跑在策略允许的最高档） | `KCFG:605` 【已核实】 |
| 实际上限 1.35 GHz | 运维给定；DTS 只标 turbo，具体封顶在板级策略/热约束，本仓库无代码级 1.35 常量 | 【已核实·运维】＋`KCFG:605` |
| DRAM | 2 GB；预留 atf 2 MB、npu_binary 10 MB、ramoops 64 KiB、qdma0 32 MB、qdma1 16 MB、npu-dma 12 MB | `DTS:33-69` 【已核实】 |
| 内存可用 | ≈2048 − 72 = **1,976 MB ≈ 1.93 GB** 给 Linux | 【强推算】 |
| 页/VA | 4 KiB 页、`VA_BITS=39`、THP 关闭、ZRAM/ZSWAP 关闭 | `KCFG:715,451,906,1776,864` 【已核实】 |
| 时间片 | `CONFIG_HZ=250`（tick 4 ms） | `KCFG:464` 【已核实】 |
| 加密能力 | `AES_ARM64_NEON_BLK=y`、`AES_ARM64_BS=y`、`GHASH_ARM64_CE=m`、`AES_ARM64_CE_BLK=m`、`LIB_CHACHA_ARCH=y`、`LIB_POLY1305_ARCH=y`（arm64 上即 NEON/ARMv8 实现） | `KCFG:4118-4125,4200-4208` 【已核实】 |
| 主机 AQM | `FQ_CODEL=y`、`CAKE=m`、`DUALPI2=m` | `KCFG:1262,1263,1270` 【已核实】 |
| BPF | `BPF_SYSCALL=y`、`BPF_JIT=y`，**`XDP_SOCKETS` 未开** | `KCFG:124-126,981` 【已核实】 |
| 容器 | `CGROUPS/NAMESPACES/USER_NS/OVERLAY_FS=y`；feed 里有 docker/dockerd/podman，但 **`.config` 全未选**（tcpdump/banip/tailscale 同样未选） | `KCFG:198,225,230,3736`；`.config:7043-7045,7225`；`feeds/packages/utils/{docker, dockerd, podman}` 【已核实】 |

## 2. 重算：A53@1.35 GHz vs NPU@800 MHz

**估算假设（全部写明，便于复核/推翻）**
- A53 2.3 DMIPS/MHz/核（公开常数，编译器敏感）→ 4×1.35 GHz×2.3 ≈ **12.4 kDMIPS**。
- A53 FP/ASIMD **每核每周期搬 128 bit**：可发两条 64-bit（D-form）或一条 128-bit（Q-form）操作（LLVM AArch64 模型修正说明）→ FP32 FMA ≈ 4 lane/cycle = **8 FLOP/cycle/核**。
- A53 无 ARMv8.2 `SDOT/i8mm`，INT8 点积需 `vmull/vpadal` 合成 → 乐观 4 int8-MAC/cycle/核。
- AES-256-GCM 走 CE ≈ 7.2 cycles/byte @1 GHz（第三方实测 A53 数据，含 IPsec 场景）→ 按频率线性折算。
- ChaCha20-Poly1305 走 NEON/ARMv8 asm 估算 ≈ 4 cycles/byte（chacha ~2.5 + poly ~1.5）。
- NPU 常数沿用 r1：ALU 1、SRAM 载入 10、MMIO 40、非缓存 DRAM 73、PCIe 寄存器 1460 周期；主频 800 MHz（`LIVE:15`）；无 FPU/SIMD。
- DRAM 带宽未知，统一按 **10 GB/s** 工作假设（【待实测】）。

| 指标 | 4×A53 @1.35 GHz | 8×RV32IMAC @800 MHz | 比值 / 说明 | 标记 |
|---|---|---|---|---|
| 聚合标称频率 | 5.4 GHz | 6.4 GHz | 频率高 18%，但 IPC 差一个数量级 | 【已核实】 |
| 整数标量（峰值） | ≈8.1 G ops/s（按 1.5 IPC/核） | ≈6.4 G ops/s（1 条/周期/核） | 峰值接近；**实际受访存支配时 A53 反超 5–10×** | 【强推算】 |
| Dhrystone | ≈12.4 kDMIPS | 无公开 DMIPS；按 1 op/cycle 估 ≈1.3 kDMIPS 级 | A53 ≈ 10× | 【强推算】 |
| FP32 峰值 | ≈43 GFLOPS（8 FLOP/cycle×4×1.35 G） | **0（无 FPU）** | 不可比 | 【强推算】 |
| INT8 点积 | ≈21.6 GOPS 峰值；实际 8–12 GOPS | ≈6.4 GMAC 峰值；实测受限 **≈0.6 GOPS**（每载入 10 周期） | A53 ≈ **15–20×** | 【强推算】 |
| AES-256-GCM | CE：≈254 MB/s/核 → 4 核 ≈1 GB/s；**无 CE（仅 NEON）≈100 MB/s/核** | 无 AES 指令，纯软 <10 MB/s 级 | A53 完胜 | 【强推算】/CE 是否暴露【待实测】 |
| ChaCha20-Poly1305 | ≈340–400 MB/s/核（NEON+ARMv8 asm） | 无 | A53 ≈ 2.5–3 Gbps/核（WG 实测通常 1.5–2 Gbps/核） | 【强推算】 |
| 缓存 | L1 32+32 KiB/核（A53 典型）+ **共享 L2 512 KiB** | 每 hart 8 KiB I-cache + 8 KiB D-cache，**无一致性** | A53 的 L2 可装下 512 KiB 热表 | 【已核实】(`DTS:157-162`；`FW/docs/platform.md:158`) |
| 每包预算 | 1 Mpps@1 核 = **1350 cycles/pkt** | 1 Mpps@1 hart = **800 cycles/pkt** | A53 多 69% 周期且无 10 周期载入惩罚 | 【强推算】 |
| 实测转发速率 | flowtable 命中约 0.5–1 µs/pkt/核 → **1–2 Mpps/核**，4 核 2–4 Mpps（受 qdisc/软中断限制） | 实测 AQM 关时 ≈690 kpps/核（1194 cycles/frame 开启 AQM 后 ≈600 kpps） | 单核 **A53 ≈ 1.5–3× NPU hart**；整机相近 | 【强推算】+AN7583 实测 |
| 内存拷贝 | NEON `memcpy` ≈ 1 周期/字节级（≈1.3 GB/s/核） | GDMA 实测 1500 B=4760 周期 ≈ **250 MB/s**（单引擎串行） | A53 ≈ 5× | 【已核实】(`FW/docs/dma.md:82-94`) |
| 每包固定开销 | 每包必付 skb/NAPI/软中断 | **描述符驻留路径为 0** | NPU 的唯一结构性优势 | 【已核实】 |

**由此得出的判据（比"算力对比"更有用）**
- 迁移到 NPU 的**充分理由只有三条**：(a) 帧在该路径上**根本不到 host**（WiFi 芯片队列/PPE 返回 FIFO/TDMA）；(b) 能**避免拷贝**（4-Patch、描述符交还）；(c) 需要**芯片私有状态**（TX Done/RRO 会话/BA 窗口/ICV 表）。
- 仅仅"想省 CPU"的**载荷类**工作不该迁：A53 单核在这场比较里更宽、更快。

## 3. r1 归属矩阵更新（58 方案按类归并 + 逐条改判）

### 3.1 按类归属（12 类）

| 类 | r1 归属 | 1.35 GHz + 2 GB 下归属 | 变化原因 | 标记 |
|---|---|---|---|---|
| A Wi-Fi RX/TX/RRO/BA/MLO/eMLSR | NPU | **NPU（不变）** | 描述符驻留，host 不可见；A53 无法替代 | 【已核实】 |
| B 隧道/PPPoE/分片 | NPU | **NPU（头）+ A53（载荷）** | 4-Patch/Ch3 仍是 NPU 独有；隧道内加密/压缩回 A53 | 【已核实】+【强推算】 |
| C 流表/ACL/QoS/AQM/L4S | PPE+NPU | **PPE 全量流表 + NPU AQM/L4S + host 兜底** | AQM/L4S 因帧不过 host 而更关键；全量 ACL 改由 host/nftables 承载 | 【强推算】 |
| D 遥测/TR-471 | NPU | **NPU 采样 + host 存储/分析** | 2 GB 让 host 能存 GB 级时序；NPU 只出 µs 级样本 | 【强推算】 |
| E 控制面/Mailbox | NPU | **NPU（不变）** | 只有 NPU 能读写自身 MIB/环 | 【已核实】 |
| F 可编程数据面 | NPU AOT | **降级：host eBPF/XDP 为主，AOT 仅覆盖"不上送"的帧** | A53 JIT + 512 KiB L2 表达力远超 1024 指令/256 B 包头的沙箱 | 【强推算】 |
| G 安全/加密协同 | SOE+ARM | **SOE+A53（NEON/CE）；NPU 只做外层头与 ICV** | NPU 无 AES/SHA | 【已核实】 |
| H AI/ML | NPU 弱 | **host（≈3.5 tok/s 的 0.5B 级模型）**；NPU 不适用 | 见 §5-表：A53 有真实可用带宽 | 【强推算】 |
| I 通用计算/协处理 | NPU 部分 | **host 为主**（memcpy/hash/压缩），NPU 只做"描述符搬运"而非"数据计算" | A53 拷贝快 ~5×、哈希有 NEON | 【强推算】 |
| J 调试/自愈/可观测 | NPU | **NPU（不变）** | 只有 NPU 能观测自己 | 【已核实】 |
| K 非常规 | 混合 | **混合**：BMC/RFC2544 仍 NPU；容器/RAG 归 host | 与算力无关的部分不变 | 【推测】/【强推算】 |
| L 范式 | NPU | **L1/L2 保留；L3 降级；L5 部分转 host** | 同 F/I | 【强推算】 |

### 3.2 逐条改判（r1 中被"1.35 GHz + 2 GB"直接推翻/削弱的条目）

| r1 编号 | 原结论 | 改判 | 依据 |
|---|---|---|---|
| A1/A2/A3（RX 主路径） | 强 | **不变（强）** | 免拷贝+免 skb，与 A53 算力无关 |
| A4（host→WiFi TX） | 中 | **中，且"host 侧已经不慢"** | 主机 TX 若走协议栈，A53 1.35 GHz 足够；NPU 价值仅剩免拷贝 |
| A5（TxDone 缓存读） | 强 | **强（不变）**，仍是最干净的周期收益 | −24%~−26% 实测 |
| A7/A8（eMLSR） | 中 | **升为中强** | A53 侧 mt76 只能"事后补救"，NPU 能"当场发现" |
| A9（Wi-Fi→host 慢路径） | 强 | **弱化**：HDMA 单引擎 ≈2.9 Mpps 上限，A53 直接收包在小流量下更省事 | `FW/docs/dma.md:82-94` |
| B1/B2/B6（4-Patch/PPPoE） | 强 | **不变（强）** | 零拷贝改写，A53 必须付 skb 改写 |
| B5（Ch3 分片） | 中 | **不变（中）**；但"分片后是否还要重算校验和"应交给 A53 判定 | 头改写 vs 载荷计算边界 |
| C1（PPE FOE） | 强 | **不变（强）**，且更关键：A53 的 4 核要留给加密/AI | PPE 不占 CPU |
| C2/C3（L4S/STA-QLimit） | 强 | **升为最强**：帧根本不到 host，host qdisc（fq_codel/dualpi2）对它们完全无效 | `KCFG:1262,1270` 与 r1 §0-7 |
| C5（FastTable 16 KiB ACL） | 中 | **降级为"热片"**：全量 banIP/ACL 放 host（2 GB 可用），NPU 只放 ~9 MB 热片 | 见 §4 容量算术 |
| D1/D2（TR-471/遥测环） | 中 | **升为中强**：A53 无法 10G 线速全量抓包（见 §4 pcap 算术） | 【强推算】 |
| F1–F3（AOT 算子） | 中 | **降为低-中**：仅覆盖"不上送 host 的帧"，其余用 eBPF/XDP | `KCFG:124-126`；`XDP_SOCKETS` 未开需补 |
| G2（NPU 头 + SOE 载荷） | 中 | **中**，且把"载荷"明确划给 A53/SOE | SOE 0 MMIO 命中 |
| G3（SYN-cookie 前置） | 中 | **中**：仅在 >4 Mpps 洪泛时必要；常态攻击量 A53 可挡 | 【强推算】 |
| H1（NPU 小模型旁路） | 弱 | **不适用**；同等工作 A53 快 15–20× | §2 表 |
| I1/I2（GDMA 搬运/校验和） | 强 | **降级**：数据在 host 内存里时，A53 NEON 拷贝快 ~5× | §2 表 |
| L3（eBPF→RV32 AOT） | 中 | **中低**：host eBPF 已是更宽的表达面 | 同上 |

## 4. 2 GB 的新利用面（严格区分 host 可用 / NPU 可用）

### 4.1 容量算术

| 资源 | host 可用 | NPU 可用 | 说明 | 标记 |
|---|---|---|---|---|
| DRAM 总量 | ≈1.93 GB（扣 72 MB 预留） | **仅 `0x80000000–0xBFFFFFFF` = 1 GB 窗**，且高半区地址会别名回低 1 GB | `DTS:62` | 【已核实】 |
| 固件窗 | 不可用（`no-map`） | `0x84000000` 起：**2 MB 实际使用 + 8 MB 预留余量**（`npu_binary` 共 10 MB） | `DTS:38-41`；`SPEC:145-158` | 【已核实】 |
| `npu-dma` 池 | 不可用（`no-map`） | 12 MB，其中 mt76 环/RRO/TXD **≈10.7 MiB** → 余 ≈1.3 MB | 上游 RFC 实测 | 【强推算】 |
| NPU 可做表的空间 | — | **≈9 MB**（8 MB 预留余量 + ~1.3 MB 池余量） | 4-way 桶 + 256 B 头后：v4 8 B 槽 ≈ **90 万条**；v6 20 B 槽 ≈ **38 万条** | 【强推算】 |
| pcap 环形缓冲 | 256 MB → 10 Gbps 下 **0.2 s**、1 Gbps 下 2 s、100 Mbps 下 20 s | 不可（无文件系统/无块设备） | 因此"长窗口"只能靠 NPU 采样 + host 存储 | 【强推算】 |
| 遥测/时序库 | 512 MB → 10 Gbps 采样 1/64 时可存 **≈26 s 全量等价 / 29 min 采样等价** | `TLM_RING` 16 KiB（1024 记录） | 两级分工 | 【强推算】 |
| 本地小模型 | Qwen2.5-0.5B Q4_K_M ≈400 MB 权重 + ≈200 MB 运行时 ≈**600 MB** | 0 | 同架构实测（4×A53@1.512 GHz、1.9 GB）：prompt 7.9 tok/s、生成 **3.9 tok/s** | 【强推算】（折算 1.35 GHz ≈3.5 tok/s） |
| 容器 | 1 个 Debian 级 ≈120–300 MB + overlay upper；dockerd/containerd ≈150–200 MB RSS | 0 | 当前构建全未选；无 swap/ZRAM，OOM 风险真实 | 【已核实】+【强推算】 |
| banIP 级大表（host） | 1,000 万 v4 条 ≈80 MB；1,000 万 v6 /64 ≈200 MB | 热片 9 MB | host 全量 + NPU 热片是唯一现实组合 | 【强推算】 |

### 4.2 "host 可用 ≠ NPU 可用"的三条硬边界
1. **地址**：NPU 只认 `0x80000000–0xBFFFFFFF`；2 GB 板上 `kmalloc` 很容易落在 `0xC0000000+`，NPU 读到的是别名（同址不同内容）。所有 NPU 侧缓冲必须来自 `npu-dma` 池或固件预留窗。
2. **映射**：`npu-dma` 是 `no-map` 的 coherent 池，host 不能直接当普通内存用；反过来说，host 的大页 cache/pcap 页对 NPU 永久不可见。
3. **容量**：`npu-dma` 12 MB 的 ~10.7 MiB 已被 mt76 环占据，**"12 MB 表"是错觉**，真实余量 ≈1.3 MB；真正可扩的是 `npu_binary` 预留的 8 MB 余量（需 host 侧新增映射与生命周期管理）。

## 5. 五条新的高价值机会（1.35 GHz + 2 GB 专属）

| 编号 | 机会 | 机制与分工 | 预期收益 | 代价/门槛 | 标记 |
|---|---|---|---|---|---|
| **O1** | **AI 网关/流式交互的"最后一公里"保障** | A53 跑本地小模型或云端 AI 网关（SSE/流式 token）；NPU 用 L4S(Ch1/2)+STA-QLimit+eMLSR 停滞检测保证交互流 p99，替代 host qdisc（后者对卸载帧完全失效） | 交互流 p99 从 90–130 ms 级压到 20–35 ms 级（AN7583 同机制实测 94→31 ms） | 需 C2/C3 在 AN7581 先跑通；`type41` 24 KB 已贴 SRAM 上限 | 【强推算】 |
| **O2** | **分层大表：host 千万条 + NPU ≈9 MB 热片** | host 维护 banIP/ACL/域名后缀全量（80–200 MB）；NPU 用 8 MB 预留余量放 v4/v6 热桶（≈90 万/38 万条），MIB17–20 增量下发 + 双缓冲切换 | 攻击/直连流量在 4–10 Mpps 下不进 A53；A53 只剩首包与 L7 | 需新增 `npu_binary` 余量映射与一致性协议；热片换入换出策略未验证 | 【强推算】 |
| **O3** | **NPU 线速采样 + host GB 级全量存储** | NPU 按 1/N 抽样写 µs 时间戳环（16 KiB→host 拉取），host 存 512 MB 时序/pcap；A53 只做离线分析 | 获得 **分钟–小时级** 尾延迟/丢包归因；A53 全量抓包在 10 Gbps 只有 0.2 s 窗口 | 采样偏差需标定；host 无 tcpdump 需补包 | 【强推算】 |
| **O4** | **"头归 NPU、载荷归 A53"的解耦流水** | NPU：4-Patch 外层改写 + Ch3 分片 + PPPoE/VLAN（纯头部）；A53：TLS/QUIC/WG 载荷（NEON/CE）。二者以"帧已带正确 L2/L3 外套"为契约 | A53 不再为重封装付 skb 改写；NPU 不再被要求做它做不了的加密 | 契约与错误路径（分片后校验和/ICV）需定案 | 【已核实】机制/【待实测】收益 |
| **O5** | **NPU 当"时间源+采样器"，host 当"证据库"** | NPU 的 `TLM` µs 时间戳 + TR-471 发包 + W3 事件环 → host 长期归档，支撑 B5/B6 的 24–72 h 回归 | 把"24 h 零卡死/零泄漏"从口号变成可复查数据；A53 不再需要自建高精度探针 | 需 `debugfs telemetry/tr471`（`K/992-50`）先落地 | 【已有 PoC】+【待实测】 |

## 6. 三个不应迁移的反例

| 编号 | 反例 | 为什么不该迁到 NPU | 归属 | 标记 |
|---|---|---|---|---|
| **X1** | **载荷加密**（TLS 记录层、WireGuard、ChaCha20-Poly1305、压缩） | NPU 无 AES/SHA/向量，0.6 G int-op/s；A53 有 NEON AES-BS（≈100 MB/s/核）与 CE（≈254 MB/s/核）、ChaCha/Poly1305 ARCH 实现 | **A53（或 SOE）** | 【已核实】(`KCFG:4118-4125,4200-4208`) |
| **X2** | **全量大表 / 全量抓包 / 容器 / 本地 RAG** | NPU 可见仅 1 GB 窗、可用表空间 ≈9 MB、固件窗 2 MB；这些负载需要 GB 级内存与文件系统 | **host（2 GB）** | 【已核实】+【强推算】 |
| **X3** | **本地小模型推理与通用计算**（llama.cpp、memcpy、哈希批处理） | A53 INT8 ≈15–20× NPU、FP32 无可比、拷贝快 ~5×；NPU 只有"免拷贝"优势 | **host** | 【强推算】+A53 实测 3.9 tok/s 折算 |

> 补充反例（口径类）：**不要把"AF_XDP 已具备"当既有事实**——当前内核 `XDP_SOCKETS` 未开（`KCFG:981`），r1/白皮书里"AF_XDP 路径"在本构建中不成立，需先开配置再谈。

## 7. 待实测清单（决定本报告哪几条能从"强推算"升级为"已核实"）

1. `/proc/cpuinfo` 是否暴露 `aes/pmull/sha1/sha2/crc32` → 决定 X1 是 254 还是 100 MB/s/核（CE vs 仅 NEON）。
2. 单核实测：`iperf3` 单流 + `top` 求 1 Mpps 下的 cycles/pkt，与 1350 周期预算对齐（现只有 AN7583 的 NPU 侧数字）。
3. LPDDR 实测带宽（`mbw`/`stream`）→ 修正 §2 的 10 GB/s 假设与 O3 的采样率。
4. AN7581 上 `type41`(24 KB) + FastTable 16 KiB + 8 MB 预留余量同时启用后的 `sram_used` 与 72 h 水位（r1 未决问题 2 的延伸）。
5. pcap/遥测在 2 GB 下的真实可用页缓存（含 4 KiB 页 + THP 关闭带来的碎片）。
6. `dualpi2`/`cake` 模块装载后 host qdisc 对**未卸载**流量的实际尾延迟（用于界定 O1 的边界）。

## 8. 证据索引（本轮新增/复用的关键项）

| 来源 | 用途 |
|---|---|
| `DTS:33-69,101-162,258-282` | 预留内存、4×A53 节点、L2 512 KiB、OPP 与 turbo 档 |
| `KCFG:124-126,451,464,605,715,864,906,981,1262-1270,1776,3736,4118-4125,4200-4208` | JIT/XDP、VA/页大小、tick、governor、AQM、ZRAM/ZSWAP/THP、容器能力、ARM64 加密实现 |
| `.config:7043-7045,7225`；`feeds/packages/utils/*` | docker/dockerd/podman 存在但未选 |
| `docs/npu-moonshot/refactor-v2/reports/r1-landscape.md` | r1 的 58 方案编号、HP/成熟度基线 |
| `FW/docs/{platform,dma,wifi-eagle}.md`；`SPEC:71-88,145-158` | NPU 周期模型、GDMA 250 MB/s、SRAM/DRAM 预算 |
| `LIVE:15` | NPU 遥测实报 800 MHz |
| 外部：LLVM AArch64 A53 模型（128 bit/cycle、两 D-form 或一 Q-form）；A53 AES-256-GCM 7.2 c/B@1GHz；A53 2.3 DMIPS/MHz；4×A53@1.512 GHz + 1.9 GB 的 llama.cpp Qwen2.5-0.5B 实测（prompt 7.9、生成 3.9 tok/s、RSS ≈600 MB）；EN7581 NPU 1 GiB 窗 + mt76 占 ~10.7 MiB 的 net-next RFC | §2/§4 的推算依据 |

## 9. 2 GB 的"拉满"版图与目标水位（追加硬要求）

> 原则：**能拉满的只有"可回收内存"**；不可回收部分必须有硬上限。任何"占满 2 GB"的写法都必须先回答"OOM 时牺牲谁"。

### 9.1 三区版图（先说清哪一半放什么、能不能强制）

| 地址区 | 容量 | host 可用 | NPU 可用 | 放什么 | 能否强制 |
|---|---:|---:|---:|---|---|
| **low 1 GB** `0x80000000–0xBFFFFFFF` | 1024 MB | **≈952 MB**（扣 72 MB 预留） | **仅 22 MB 契约区**（`npu_binary` 10 + `npu-dma` 12），扣 mt76 后实际可支配 ≈**9.3 MB** | 契约区：固件窗/环/热片表；其余：conntrack、nftables set、skb、pcap 环（放 low 无坏处） | 契约区可强制（`no-map` + coherent 池）；**page cache 无法强制落哪一半**（内核自由分配） |
| **high 1 GB** `0xC0000000–0xFFFFFFFF` | 1024 MB | **1024 MB** | **0（NPU 读到的是低 1 GB 别名，必须视为不可用）** | page cache：模型权重、容器镜像层、RAG 索引、pcap/遥测归档、普通匿名页 | 无需强制：天然隔离（NPU 永不应访问） |
| 合计 | 2048 MB | **1976 MB** | 9.3 MB 可支配 | — | — |

**结论性判断**：所谓"low 1 GB 给 NPU 的 pinned 区"其实只有 **22 MB**（且 10.7 MB 已被 mt76 环占用），**不是 512 MB**。把 low 1 GB 空出来给 NPU 是伪需求——NPU 只认 `npu-dma` 池与 `npu_binary` 窗，其余 low 内存它即便"看得到"也没有契约。

### 9.2 NPU 契约区内的分配（22 MB 怎么切）

| 分区 | 容量 | 用途 | 备注 |
|---|---:|---|---|
| `npu_binary` 已用 | 2 MB | `.text`+`.rodata`+8×16 KiB 栈 + AOT 槽（`0x84180000` 4×32 KiB）+ 遥测/TR-471（`0x841A0000`） | `SPEC:145-158` 【已核实】 |
| `npu_binary` 余量 | **8 MB** | 热片表（O2）：v4 8 B 槽≈90 万条 / v6 20 B 槽≈38 万条；或扩 AOT 槽 | 需新增 host 映射与生命周期 【强推算】 |
| `npu-dma` 池 | 12 MB | mt76 环/RRO/TXD ≈10.7 MiB + **余 ≈1.3 MB** | 余量给 FastTable 增量/TR471 模板 【强推算】 |
| 若需更大热片 | +16 MB | 新增 `npu-tbl` `no-map` 池（仍在 low 1 GB），热片 9.3→25 MB ≈ 250 万 v4 条 | 代价：host 可用 1976→1960 MB 【推测】 |

### 9.3 三档预算（每档都留出 MemAvailable，不追"free=0"）

| 项 | A 纯路由+遥测 | B +AI 网关/本地模型 | C +容器/RAG | 可回收 | 硬上限 |
|---|---:|---:|---:|---|---|
| 预留 `no-map`（含 NPU 22） | 72 | 72 | 72 | 否 | 固定 |
| 内核 + 模块 | 70 | 70 | 70 | 部分 | — |
| 常驻服务（netifd/hostapd/wpad/dnsmasq/nft/ubus/ssh/luci） | 120 | 120 | 120 | 否 | — |
| conntrack（上限 262,144 流） | 80 | 80 | 80 | 否 | **不超过 262k 流**（>100 万流会吃 GB 级） |
| nftables set（banIP 500 万条） | 60 | 60 | 60 | 否 | 硬上限 200 MB |
| pcap/遥测固定环（vmalloc） | 192 | 192 | 192 | 否 | 硬上限 256 MB，环形丢最旧 |
| 其它 slab/skb/网络缓冲 | 80 | 80 | 80 | 部分 | — |
| llama.cpp 运行时 RSS（KV+compute） | 0 | 200 | 200 | 否 | 上下文 ≤2048 token |
| 容器 RSS（dockerd+containerd+shim+应用） | 0 | 0 | 150 | 否 | 硬上限 300 MB |
| 模型权重 mmap（0.5B Q4_K_M） | 0 | 400 | 400 | **是**（page cache） | 单模型 ≤700 MB |
| RAG 索引 mmap | 0 | 0 | 150 | **是**（page cache） | ≤400 MB |
| 容器 upper dirty | 0 | 0 | 50 | 是 | ≤100 MB（`dirty_ratio` 收紧） |
| **不可回收小计**（70+120+80+60+192+80 / +200 / +150） | **602** | **802** | **952** | — | — |
| **MemAvailable 目标** | **300** | **300** | **250** | — | 黄线 200 / 红线 150 |
| **page cache 余额** | **≈1074** | **≈874**（含模型 400） | **≈774**（含模型 400+RAG 150+upper 50） | 是 | — |
| 报表"used"占比 | 85% | 85% | 87% | 其中 774–1074 MB 可回收 | 健康 |

> 读法：`free` 里"used 85–87%"是正确的"拉满"，因为其中绝大部分是**可回收** page cache；真正的风险指标是**不可回收小计（602/802/952）**与 `MemAvailable`，不是 `used`。

### 9.4 "利用率高但数据面不退化"的验收口径

| 门禁 | 阈值 | 采集 |
|---|---|---|
| `MemAvailable` | A/B ≥300 MB，C ≥250 MB；30 s 内不得 <200 MB | `/proc/meminfo` 1 Hz |
| OOM | `oom_kill` 增量 **= 0**（72 h） | `/proc/vmstat` |
| 回收停顿 | `allocstall_normal`/`allocstall_dma32` **= 0**；`pgsteal_direct` **= 0** | `/proc/vmstat` |
| 抖动 | 稳态 `pgmajfault` < 50/s；`workingset_refault` < 1%/min | `/proc/vmstat` |
| kswapd | 唤醒 < 1/s 且不连续 3 s 满载 | `/proc/vmstat` `pgscan_kswapd` |
| 数据面 | B1 吞吐 ≥ 基线 −2%；B2 MLO 吞吐 ≥ 基线 −3%；B3 p99 ≤ 基线 +5% | `tools/npu-re/bench_b1_b7.py` |
| NPU 侧 | `sram_used` 不变（487,008）、`tlm lost_total=0`、`wdt_events=0`、`recovery_ok` 不增、`tdma_tx_full=0` | `debugfs airoha_npu/ndbg`、`telemetry` |
| Flash | 除日志轮转外 **ubi 写扇区增量 = 0**；无 swap 设备 | `/sys/block/ubi0/stat`、`/proc/swaps` |
| CPU | 4 核合计 idle ≥30%（1.35 GHz）；单核 >85% 的持续时长占比 <5% | `/proc/stat` |
| 长稳 | 72 h 无重启、无 OOM、pcap 环溢出率 <1% | 回归报告 |

**分级处置（不得靠"无脑占满"）**
- **绿**：维持；每 6 h 记录一次水位基线。
- **黄**（`MemAvailable` 200–300 且持续 60 s）：先缩可回收者顺序 = 容器 upper → RAG 索引 → 模型上下文；**只允许一次** `echo 3 > /proc/sys/vm/drop_caches` 并记入日志（之后仍黄则减配，不再重复 drop）。
- **红**（<150 且 30 s）：停容器/卸模型/降 conntrack 至 131k，写入告警（串口/日志，不写 Flash）。

### 9.5 反模式清单（这些"拉满"一定会把数据面拖死）

1. **建 swap 文件/分区**：UBI 擦写磨损 + 触碰 `HL-02/HL-08` 红线；且 4×A53 上的 swap I/O 会直接顶掉软中断。
2. **开 ZRAM**：当前内核未编译（`KCFG:1776`）；即便重编，压缩会与数据面抢 4 核，且无 THP 时收益有限。
3. **周期性 `drop_caches`**：会打掉模型权重与 pcap 热区，制造 `pgmajfault` 尖峰。
4. **conntrack 无限扩张**：>262k 流后每流 ~300 B，1 M 流即 ~300 MB 不可回收。
5. **pcap 环动态增长**：必须固定环 + 丢最旧 + 溢出计数，否则被突发流量吃穿。
6. **把 page cache 固定在 low 1 GB"留给 NPU"**：既做不到（内核不提供该控制），也无意义（NPU 只用契约区那 22 MB）。
7. **让容器 `--memory` 限制贴近实际用量**：会触发直接回收（`pgsteal_direct`）与数据面抖动；容器上限应 ≥ 实际 1.5×。

### 9.6 与 NPU 分工的一句话结论

**NPU 侧能"拉满"的只有 9.3 MB（8 MB 预留余量 + 1.3 MB 池余量），host 侧能"拉满"的是 1976 MB 中的可回收部分（900–1100 MB page cache）。** 因此本轮的"2 GB 充分利用"= 把热表/采样/时间戳压进 NPU 的 9.3 MB，把全量数据、索引、模型、容器、归档放进 host 的可回收 page cache，并用 §9.4 的门禁证明数据面没有因此退化。
