# v3 · NPU 算力重分配报告（去 AI 后）

> 裁决优先级：本报告与 `../refactor-v3/xr1710g-npu-refactor-v3.md` 冲突时，以主方案为准。
> 范围：仅 NPU 侧（8×RV32IMAC @800 MHz、EAGLE=1）及其 SRAM/DRAM 分区；host 侧 AI 去留由 v3 综合裁决。
> 基线：`xr1710g-npu-refactor-v2.md`（下称 v2）；证据来自 v2、`r2/r2b/r3b`、当前 `ClankerNPU` 源码、DTS 与 `live2` 实机日志。
> 标签：【已核实】本仓库/实机；【强推算】由实测量与成本模型推导；【待实测】需 HIL。未单独标注的周期数均为【强推算】，须 HIL 复核。
> 硬约束：4×A53@1.35 GHz、2 GB；NPU 无 MMU/FPU/NEON/加密扩展；仅低 1 GiB 窗可寻址；Buffer SRAM 25 块 487,008/491,520 B；Data SRAM 仅低 32 KiB 且已满；>2 MiB 取指未证；64B/10G=14.881 Mpps，8 Hart 合计仅约 430 发射槽/包（v2 §1.1 L44–55、§1.2 L59–63、§1.3 L65–78）。

---

## 1. 总裁决

1. **去 AI 的真实回收不是“释放一个 Hart”。** 当前固件里没有任何 AI 代码（grep `ai_hdr/ai_result/inference` 0 命中）【已核实】，AI 只存在于 v2 设计文本。因此今天回收 0 cycles、0 字节；v3 得到的是**取消未来预算占用**：Hart6 ≤10% 弹性片（80 M cycles/s）、1 MiB Arena、MIB30、≤4 KiB 推理热代码、OP_SCRATCH 8 KiB 的 AI 分时权（v2 §6.4 L375–383、§6.5 L427–432、§6.6 L508、§7.1 L563）。80 M/s 仅等于单个 Hart 的 10%、8 Hart 总发射槽的 1.25%（6.4 G/s）——不要按“多了 8 个核”叙事。
2. **新用途只接受“事件化/批量化/采样化”**，筛选判据四条：输出有真实消费者；S0 关键路径保持原样；不复制 PPE/CPU 已有能力；每个服务有预算、开关、降级与回滚。任何“为了利用率而常驻”的周期占用都不采纳。
3. **Hart 绑定不动**（v2 §6.4 L378–383）。H6 只接 S2 确定性服务（时基、采样调度、事件聚合、告警、压缩）；ACL/L4S/分片/隧道的执行仍在 H2/H5，遥测采集仍是各 Hart 自己的 TLM lane，H6 只做聚合与发布；H6 被 BYPASS 时 DP 全停，数据面与原始 TLM lane 不受影响。
4. **H2 已接近饱和，禁止新增每帧工作；64B 10G 线速的逐包转发仍由 PPE FOE 直通，NPU 只在 Wi-Fi/异常路径做轻量处理**（v2 §1.3 L76–78）。同族实测 LAN→WiFi 1,039–1,194 cycles/帧，延迟型 AQM 下上限约 600 kpps；600 kpps×1,194=716 M cycles/s=89.5% Hart2【强推算，XR1710G 待实测】。只允许“每批读一次”的状态读取；每帧分支/MMIO 的新增一律不做。
5. **Buffer SRAM / Data SRAM 新增预算 = 0**（v2 §6.5 L389–406）。一切新状态进入 1 MiB Arena 或既有 DRAM 共享窗。
6. **1 MiB Arena 留在 NPU 域，改造为数据面环形/状态区**（精确布局见 §5.1）；它位于 `npu_binary` no-map 内，单独还给 Linux 需拆 DTS 三段，v3 不做（§5.4）。
7. **MIB30 从 AI 门铃改为 DP 命令字**；MIB5/6 继续归 AOT，MIB7/8/9 保持预留，MIB23/31 不碰（§5.3）。
8. **N6 64 MiB `npu_page` 取消**（§5.5）。当前 DTS 本就没有该节点【已核实】，取消 = 不新增；Linux 继续把这 64 MiB 当普通低 1 GiB 内存/DMA32 页使用。
9. **>2 MiB 取指/8 MiB 数据区不再是 v3 前提**：去 AI 后 NPU 全部窗口止于 `0x841ACA00`，E1 从 P0 降为 P1 信息项；v3 不依赖、不承诺。
10. **ZC0 不变**：稳态已建流每包 0 指令/0 唤醒/0 中断/0 skb；所有新服务都在 NPU 内，host 只低频排空环（≤2 Hz），IRQ 目标 ≤100/s（v2 §3.1 L119、§9.2 B0 L842）。

**直接归零（NPU 侧）**

| 能力 | 原规划位置 | 处置 |
|---|---|---|
| A/B/C 级 NPU 推理、MVP-1/2/3 的 NPU 模型 | Hart6 弹性片 | 全零；host 侧同类模型由 v3 另行裁决 |
| 1 MiB A/B AI Arena、`ai_hdr`、结果页、A/B SWAP | `0x84040000–0x84140000` | 回收为 DP_Arena（§5.1） |
| AI 预算治理器、AI chunk 调度、AI 专用看门狗 | Hart6 pass | 删除；预算并入 DP 上限 |
| MIB30 `AI_DOORBELL/STATUS` | MIB30 | 改 DP 命令字（§5.3） |
| 共享推理 kernel（≤4 KiB `.text.hot`） | 热代码段 | 回收为 DP 代码，不扩 text |
| 特征 schema / AI deadline / AI 遥测分类 | TLM / Bank 头 | 删除；16 lane 回到数据面与控制面 |
| eMLSR/QoS/扫描/健康预测的 AI 版本、N4、M2 的 NPU 闭环 | Hart6 / AOT | 全零；相同目标改用规则/AOT（§4-#8） |

**保留并强化**：AOT eBPF 沙箱与 verifier（不再与 AI 抢槽）、TLM 16 lane+环、TR-471/RFC2544、W3 自愈与 eMLSR 观测（非 AI）、ACL FastTable、L4S/AQM/STA-QLimit、Bridge 4-Patch/分片/隧道、Wi-Fi RX/TX/refill/TX Done、Host Adaptor、Mailbox/Q8 命令面。

---

## 2. 现状基线（只列决定重分配的增量事实）

> 本节除“约 10.7 MiB 被 mt76 占用”为【强推算】外，其余布局/容量事实为【已核实】（v2/实机/DTS）；所有占用率与每帧成本为【待实测】或以同族实测为基础的【强推算】。

| 项 | 事实 | 证据 |
|---|---|---|
| Hart | EAGLE 8 Hart 全部有循环：`W3H0/ERXD/ETXF/EC3L/ERFL/HAR5/OPR6/TUNL`；H4 承担 RX refill，不是空闲核；H6 是唯一 BYPASS 候选 | `live2_npu.txt`；v2 §6.4 L365–376 |
| Buffer SRAM | 25 块、487,008/491,520 B（99.08%），余 4,512 B；扣 4 KiB 守卫后 416 B | `live2_npu.txt`；v2 §6.5 L389 |
| Data SRAM | 物理 64 KiB，高 32 KiB 是低 32 KiB 别名；低 32 KiB = `.data+.bss`≈15.9 KiB+OP 8 KiB+NDBG 4 KiB+W3 2 KiB+guards，已满 | v2 §6.5 L394–406 |
| DRAM 2 MiB 窗 | 当前 image_end=`0x8401743c`（95,292 B）、8×16 KiB 栈至 `0x84037440`、栈后空隙 35,776 B、Arena `0x84040000–0x84140000`、256 KiB 护栏、AOT 128 KiB、TLM 20 KiB、共享窗 30.5 KiB、尾部 333.5 KiB 护栏 | v2 §6.5 L408–425；v3 主报告 §1 L62 校正 |
| `npu_binary` | DTS 10 MiB（`0x84000000–0x84A00000`）；固件链接/驱动 `max_size=0x200000`；8 MiB 尾部未证 | DTS `an7581.dtsi:38–41`、驱动 `:33`；v2 §1.1 L51 |
| `npu_dma` | 12 MiB；约 10.7 MiB 被 mt76 环/RRO/TXD 占用，余约 1.3 MiB，待本机复核 | v2 §1.1 L51、§6.5 L423 |
| 空 MIB/定时器 | MIB30/7/8/9 空；MIB5/6 归 AOT；MIB23/31 stock；Timer2/3 空闲 | v2 §1.1 L53、§6.6 L508；r2 §1.1 L49–52 |
| 实机负载 | `packets rx=0`、`traps=0`、`wdt=0`、`tdma_tx_full=0`；无压测基线；NDBG 的 beat 是循环次数，不是占用率 | `live2_npu.txt` |

**瓶颈排序（v3 分配的依据）**

1. **H2（S0 TX 快路径）**：每帧 1,039/1,128/1,194 cycles（AQM 关/帧限/延迟限），同族实测上限约 690（1,039）与 600（1,194）kpps，帧限 1,128 介于两者之间；延迟型 AQM 下已用 89.5% Hart2【同族实测+强推算】。这是已测量的最紧 NPU 预算。
2. **H5（S1 统一 worker）**：FastTable+L4S+Ch3 分片+Ch4 扩展隧道在一个循环内轮转，`delay_us(1)`；任一子项放大都会推高尾延迟（v2 §6.4 L374；`npu_main.c:398–419`）。【待实测】
3. **SRAM 零余量**：Buffer 416 B、Data 约 0–2 KiB 可信余量；任何“顺手加表”都会触发分配断言或启动失败。
4. **H6 的 AI+AOT 尾**：AOT 单作业上限 120k cycles、默认 8k；AI 若按设计占 10% 会挤压遥测。去 AI 后这两项解除竞争，但 H6 仍须给 AOT 让路。
5. **观测盲区**：NPU 的逐帧视野仅覆盖经过 NPU 的 Wi-Fi 侧帧（H1 RXDMAD、H2 TDMA-rx、H3 Host Adaptor）；PPE 直通的 WiFi→LAN/有线↔有线帧不经过 NPU。所有采样/QUIC/分片方案必须按这个覆盖面评估，不要按“全网全流量”叙事。

---

## 3. Hart / 表 / 内存预算表

### 3.1 去 AI 后逐 Hart 职责与预算

| Hart | EAGLE 现职责 | 去 AI 后新增（仅此） | 预算/硬上限 | 关键路径 · 故障域 · 降级 |
|---:|---|---|---|---|
| 0 | W3 50 ms 巡检、BYPASS 仲裁、PPE return ISR（PLIC95） | 无新增；保留 ≥20% 余量给 ISR 突发 | 新增 0；ISR 预留 ≥160 M/s | 监督路径；H0 卡死由 host WDT 处理；不接数据面新活 |
| 1 | RXDMAD、Wi-Fi RX 主路径 | 采样环 #0 写者（每帧递减计数、到点采 1 帧；无锁 SPSC） | 采样 ≤500 帧/s/ Hart；被采样帧 ≤300 cycles；含计数器摊薄 ≤2.5 cycles/pkt；B1 显示 H1 占用 ≥80% 则关闭 | S0；新增越界/陷阱 → 整簇 reload；`SAMPLE_EN=0` 走零开销编译分支 |
| 2 | TX 快路径、STA-QLimit/AQM | WQ 目标每批读一次（2 次 uncached load/批）；采样环 #1 每批最多 1 帧 | 基线 1,039–1,194 cycles/帧，上限 90%；**每帧新增 ≤5 cycles**（1,194+5=1,199，600 kpps 下 89.9%）；批读 ≤190 cycles/128 帧 | S0；绝不做逐帧 MMIO/锁；WQ 失效回固定阈值，采样可关 |
| 3 | Host Adaptor in/out、TX Done、token | N2 批处理（cached 描述符+IDX 1/8–16+异步 copy）；Airtime 解析（P2/条件，字段验证后才启用） | 基线 168 cycles/token、270–315 cycles/帧；批处理净省 150–190；airtime +40–60/token | S0；一致性回归即回退逐帧 IDX；airtime 字段缺失置 `AIRTIME_UNSUP` |
| 4 | RX refill | 无新增 | 新增 0 | S0；不动 |
| 5 | L4S、Ch3 分片、Ch4 扩展隧道、ACL FastTable | 多槽重组（Arena 64 KiB）；隧道 credit 每 8 帧读一次；采样环 #3（慢路径/异常） | 分片 100–150 cycles/片；批处理省约 35 cycles/帧；采样 ≤500/s | S1；失败回单槽/逐帧 credit；“分片转发出错”计数不静默 |
| 6 | 遥测聚合 + AOT + AI（删除） | DP 调度：1 kHz 时基、事件环单写者、WQ 1 ms 采样、告警 10–500 ms、1 Hz 聚合 | DP 总 ≤80 M/s（10% Hart6，即 AI 腾出的全部预算）；单 chunk ≤4,000 cycles；初期承诺 ≤3 M/s | S2/BYPASS；被 park 时 DP 全停、原始 TLM lane 仍可读；`DP_EN=0` 时每 pass 一次分支（≈0） |
| 7 | 传统隧道 + TR-471 | 自源探测/测试帧调度（仅测试模式）；隧道批处理同 H5 | 自源 60–300 cycles/帧，≤100 帧/s；批处理省约 35 cycles/帧 | S1；测试模式与业务流仲裁；失败回 TR-471 现有路径 |
| 合计 | 8×800 M = 6.4 G cycles/s | — | 新增承诺 ≤3 M/s@1 Mpps Wi-Fi（0.047%），其余回收预算不分配、留作 S0/S1 溢出与 AOT 突发 | 不以“占满”作为验收 |

### 3.2 表与内存账本

| 资源 | 位置/大小 | 现状/预算 | 瓶颈与 v3 动作 |
|---|---|---|---|
| PPE FOE ×2 | 硬件 16K×2 | 0-CPU 转发底座 | 不动；NPU 对 FOE 零 MMIO 写（仍 P1 研究） |
| Bridge 8 通道 | Ch0–7 | Ch1/2 L4S、Ch3 分片、Ch4 扩展隧道、Ch5 FastTable、Ch7 隧道；Ch0/6 空闲 | 冻结通道所有权；自源用 Ch6 仅测试 |
| FastTable | DRAM `0x841A7400` 16 KiB | 16 KiB、4-way、三域 ACL/DIRECT/SYN-cookie | 保留；老化候选表放 Arena（§4-#14） |
| type41 STA-Q | Buffer SRAM 24 KiB | 每 wcid sent/done/aqm/probe | 0 新增字段；H2 饱和时这张表保持只读 |
| type140 隧道扩展 | Buffer SRAM 7.5 KiB | 贴线塞入 | 0 新增；扩展状态进 Arena/DRAM |
| eMLSR+wcid | DRAM 8 KiB+4 KiB | 256×32 B + 1024×4 B | 保留非 AI 观测；不扩 |
| TLM | DRAM 16 KiB 环 + 1 KiB CTL + 4 KiB LANE + 0.5 KiB L4S | 16 lane×64×16 B；16 B 记录 | 保留；事件/采样另建环，TLM 语义保持 |
| AOT | DRAM 128 KiB（4×32 KiB） | eBPF 专用 | 去 AI 后独占 OP_SCRATCH 8 KiB；不缩槽 |
| AI Arena | `0x84040000–0x84140000` 1 MiB | v2 设计；固件未用 | 改 DP_Arena（§5.1） |
| Buffer SRAM | 480 KiB | 487,008 B 已用，4,512 B 余（守卫后 416 B） | **新增 0**；任何新表都必须证明回收无损 |
| Data SRAM | 32 KiB 可用 | 已满 | **新增 0** |
| `npu_binary` 尾部 | `0x84200000–0x84A00000` 8 MiB | 未用、>2 MiB 取指未证 | v3 不依赖；E1 降为 P1 信息项 |
| `npu_dma` 余量 | 约 1.3 MiB | mt76 占用约 10.7 MiB | 不当作模型/环区；待本机复核 |
| N6 `npu_page` | 64 MiB @`0xBC000000` | DTS 无此节点 | 取消（§5.5） |

---

## 4. 新用途逐项评审与优先级（P0 首版 / P1 紧随 / P2 条件）

| # | 候选 | 收益 | 成本（NPU 侧） | 与 PPE/CPU 重复 | P | 验证与裁决 |
|---:|---|---|---|---|:---:|---|
| 1 | **扩展采样 pcap/记录环（N2 拆分）** | 96 B 头记录（18 B 元数据+78 B L2–L4 头，无载荷）；4 个单写者子环各 1,024 条；按 wcid/len/reason/时基定位尾延迟与丢包；host 2 Hz 排空 | 每样本读 2 行×50 miss+24 loads≈250–300 cycles；24 posted stores；4 子环 384 KiB；host 排空 768 KiB/s≈0.1% 单核 | 否：PPE 无抓包，CPU 看不到卸载帧；不是全包 pcap | **P0** | D2：TR-471+真实 pcap 回放；2,000 rec/s、lost<1%、H1 含计数器摊薄≤2.5 c/pkt、字段与 host 抓包一致≥99.9% |
| 2 | **统一时间戳** | 修 u32 `mcycle` 5.37 s 回绕；每 Hart 本地 epoch+记录 2 B；H6 Timer2 1 kHz 全局锚；host `ktime` 一次校准；跨端排队时延可算 | +2–5 cycles/记录；Timer2 ISR≈200 cycles/ms=0.2 M/s；DP_HDR 16 B 锚 | 否：host 逐包打时戳要中断，违背 ZC0 | **P0** | D3：60 s 漂移 <1 ms/min；跨回绕排序正确；sync 请求 1 Hz 不丢 |
| 3 | **带内事件环（传输层）** | 2,048×64 B 事件环（H6 单写者）；按 type/sev/wcid/seq 关联采样记录；Q8 仅在 ≥阈值或 ≥10 ms 通知一次 | ≤20 cycles/事件；≤1k 事件/s；128 KiB；Q8 ≤10/s | 部分：TLM 只做计数；事件/因果层不重复；host logd 只做动作 | **P0** | D4：事件 lost=0@1k/s、Q8≤10/s、IRQ≤100/s |
| 4 | **队列水位闭环** | 读 `0x1FB55100/04` 等 selector 得到 chip 队列水位（host 看不到）；自适应 STA-QLimit/L4S 目标；压 p99 尾巴 | H6 扫 8 selector/1 ms≈320 k/s；H2/H5 每批 2 loads≈1.5 c/frame；状态 8 KiB | 不重复执行层：STA-QLimit 执行、本项只改目标；host qdisc 对卸载流无效 | **P1** | D5：selector 语义扫描→自适应 vs 固定 100；B3 p99 −10%、额外丢包 0；失败回固定阈值 |
| 5 | **多流分片重组** | 单槽→64 槽（96 B/槽+48 KiB 页池），修多流交织覆盖与长尾 | 100–150 cycles/分片（仅分片）；Arena 64 KiB | 否：仅 PPE 分到 Ch3 的分片；PPE 直通分片不经 NPU | **P1（条件）** | D7：先证 PPE 真会交织+Ch3 在轮询；64 流交错全重组、无乱序；失败回单槽并计数 |
| 6 | **QUIC 可见状态** | 短头 DCID 明文；4k×64 B 流状态；只做首包/采样/慢路径，给 host 筛“可疑流” | 40–70 cycles 哈希+2 次 uncached load；256 KiB；仅 H5 路径 | 不重复判决：NPU 只筛，host 用 2 GB 做 L7/IPS（r2b N3） | **P2** | 离线 DCID 解析 100%；上机采样与 host 抓包比对；H5 占用退化即停 |
| 7 | **自源探测/测试帧** | 去掉 ARM 周期 keepalive/探测唤醒；TR-471 已证 NPU 可自造帧；测试模式可闭环 | 60–300 cycles/帧；模板 4×2 KiB+4 KiB 完成环+4 KiB 预留=16 KiB | 否；但生产控制帧 `type=0` 语义待实测 | **P1** | 仅测试/探测先上线；Ch6 发 64 B 自定义 ethertype，host 双口抓包；生产控制帧另做 4 组矩阵 |
| 8 | **AOT 策略/热表** | AI 删除后用 eBPF 规则/状态机替代“模型建议”；AOT 4×32 KiB 与 verifier 全保留；失败回 ARM | AOT 单作业 ≤120k cycles、默认 8k；预算计入 H6；无新内存 | 部分：host nft/eBPF 也能判；仅“帧不到 host/动作必须内联”时用 | **P1** | 槽 CRC/verifier + 影子 24 h；策略误判率与静态规则对比；超时回 ARM 不丢包 |
| 9 | **按帧 airtime 公平** | txdone 报告若含 RATE/AIRTIME，可按 wcid 记 airtime debt，暴露给芯片/PPE 调度；NPU 侧只做计量 | H3 每报告 +40–60 cycles；1024×8 B debt 表（TLM_AGG 保留子区）；H2 的逐帧顺序保持 | 部分：真正的 per-STA 排序权在芯片/PPE；NPU 只提供公平输入 | **P2** | D8：dump 1,000 条报告核字段；字段缺失即止；公平输入与 host `iw` 对账 |
| 10 | **隧道批处理** | 每 8 帧一次 credit 读（40 cycles），省 40×7/8≈35 cycles/帧；降 H5/H7 占用，抬隧道卸载上限 | 代码复杂度；排序/信用记账断言；无新内存 | 否；与逐帧 plan-then-commit 语义一致 | **P1** | D7：TR-471 隧道帧 1–5 kpps，cycles/帧 −25%；包数守恒、无乱序；失败回逐帧 |
| 11 | **主机批处理（N2）** | 描述符 cached 别名+IDX 1/8–16+异步 copy：270–315→约 120–165 cycles/帧，抬 Host Adaptor 上限 | 每次 64 B 行失效；一致性风险；无新内存 | 否：Host Adaptor 是 NPU 独有出口 | **P0** | D6：0.5→3 Mpps 阶梯；同丢包率 pps +30% 或 −100 cycles/帧；DMA 回读错即回退 |
| 12 | **遥测阈值告警（判定层）** | 丢包/水位/eMLSR/tunnel 错误在 NPU 内实时判阈，带迟滞状态机，host 只收状态变化；替代原 AI 告警 | 10–100 ms 一拍，≤30 cycles/拍；状态 1–4 KiB | 部分：host 也能判，但需采样/唤醒；NPU 做“快路径+去抖” | **P1** | 与 #3 同一 D4；MIB14 注入下告警 ≤1 拍、误报 0、事件速率有上限 |
| 13 | **可靠遥测压缩/聚合** | 1 Hz A/B summary+CRC32，host 字节 −4×；原始环保留 2 s 供取证 | H6 读 64 KiB/批≈0.6 M/s；96 KiB；CRC 1 Hz 32k cycles/s | 部分：host 有 2 GB 可聚合；只有 host 排空 >1% 单核才做 | **P2** | D9：host 排空 CPU A/B；压缩后 CRC 全过、关键事件不丢；否则停 |
| 14 | **流表老化预取** | 不做“预取”：8 KiB D-cache 装不下 16 KiB FastTable，随机 lookup 无预测源；只保留 1,024×24 B 老化候选表（快表满时淘汰） | 扫描 24 KiB/10 Hz≈0.3 M/s；Arena 32 KiB | 部分：PPE FOE 有自己老化；NPU 只服务 FastTable | **P2** | D9：满表淘汰 A/B；命中率不降；预取实验不做 |
| 15 | **热路径预取** | 默认不做：顺序核阻塞 load，预取要独立 ALU 窗口才有效；可能反抢 D-cache | 每帧多 1 load=7–95 cycles；风险大于收益 | 否，但收益不稳 | **P2（实验）** | 先由 C4/HPM 证明 load-stall 主导，再试 1–2 处；预期 0–5%，无收益即删 |
| 16 | **第二源地址/分片** | 第二源地址属 PPE NAPT/策略域；NPU 只在下发 4-Patch 常量模板时支持主备，无逐包收益；分片见 #5 | 模板更新在控制面；无逐包成本 | 是：PPE/策略编译器负责 | **P2** | 仅在 WAN 主备切换演练中验证模板切换；不进入数据面新工作 |

**优先级汇总**：P0 = #1 采样、#2 时基、#3 事件传输、#11 主机批处理；P1 = #4、#5、#7、#8、#10、#12；P2 = #6、#9、#13、#14、#15、#16。P0 四项合计初期 NPU 负载 ≤3 M cycles/s@1 Mpps Wi-Fi（0.047% 总算力）；2 Mpps 时 H1 计数器开销约 5 M/s，另计。不是“填满 AI 预算”。

**“带内”的口径**：这里指“与采样记录同序号、同时基的 NPU 侧事件”，不是 IETF INT 逐包插头。4-Patch 只能写常量，加长帧或重算校验和都不做（v2 §4.3 L218）；逐包 INT 头会破坏 PPE/QDMA 的长度假设，本报告不做。

---

## 5. Arena / MIB30 / N6 裁决

### 5.1 DP_Arena 精确布局（`0x84040000–0x84140000`，1,048,576 B）

| 偏移 | 结束 | 大小 | 区域 | 写者/读者 · 内容 |
|---|---:|---:|---|---|
| `+0x000000` | `+0x001000` | 4 KiB | `DP_HDR` | host 写配置/校准，NPU 写状态；magic `DPR3`、ver/CRC/gen、5 个环描述符（4 个采样子环+事件环，head/tail/lost/gen 各 16 B）、服务状态、lost/deadline 计数 |
| `+0x001000` | `+0x061000` | 384 KiB | `SAMPLE_RING` | 4 个单写者子环各 96 KiB：RX(H1)/LAN_TX(H2)/HOST_TX(H3)/SLOW(H5)，各 1,024×96 B；无跨 Hart 原子 |
| `+0x061000` | `+0x081000` | 128 KiB | `EVENT_RING` | H6 单写者 2,048×64 B：type/sev/wcid/seq/ts/a..d；阈值/Q8 只在 H6 发布 |
| `+0x081000` | `+0x0C1000` | 256 KiB | `FLOW_COLD` | H5 单写者 4,096×64 B：QUIC/五元组冷状态；仅采样/首包/慢路径 |
| `+0x0C1000` | `+0x0D1000` | 64 KiB | `REASM` | H5：64 槽×96 B（6,144 B）+48 KiB 1 KiB 页池+10 KiB 槽扩展/守卫 |
| `+0x0D1000` | `+0x0D3000` | 8 KiB | `WQ_STATE` | H6 写 A/B 快照+gen；H2/H5 每批 2 loads 读取；2 KiB 视图+6 KiB 历史 |
| `+0x0D3000` | `+0x0DB000` | 32 KiB | `AGING` | FastTable 老化候选 1,024×24 B+8 KiB 保留；10 Hz 扫描，满表才用 |
| `+0x0DB000` | `+0x0DF000` | 16 KiB | `SELF_SRC` | 4×2 KiB 探测/测试模板+4 KiB 完成环+4 KiB 预留；仅测试/自源，生产可置 0 |
| `+0x0DF000` | `+0x0F7000` | 96 KiB | `TLM_AGG` | 2×32 KiB A/B summary+16 KiB 直方图+16 KiB 保留（airtime 启用时取 8 KiB 作 debt 表）；1 Hz 换版、CRC32 |
| `+0x0F7000` | `+0x0FF000` | 32 KiB | `GUARD/RSV` | 不分配；未来区域扩展 |
| `+0x0FF000` | `+0x100000` | 4 KiB | `GUARD` | 编译期断言上界；越界即中止启动 |

**边界**：左侧 `0x84037440–0x84040000`（35,776 B）继续作栈/代码增长护栏；右侧 `0x84140000–0x84180000`（256 KiB）护栏不动；AOT `0x84180000`、TLM `0x841A0000`、共享窗 `0x841A5000–0x841ACA00` 一字不动；`0x841ACA00–0x84200000` 333.5 KiB 尾部继续当护栏。DP_Arena 全部落在 2 MiB 窗内，可达性由栈/AOT 两端实际使用间接证明【强证据】。

**未启用区域的处置**：`FLOW_COLD`（QUIC，P2）、`AGING`（P2）、`TLM_AGG`（P2）、`SELF_SRC`（仅测试）若连续 30 天没有消费者，分别回退为采样/重组扩展、guard 或事件环扩展；不允许“预留但从不读写”冒充利用率（§6.1 busywork 判据④）。

### 5.2 访问与一致性规则

- **单写者**：每个子环只允许一个 Hart 写；跨 Hart 状态一律 A/B 快照或只读，禁用无锁多写。
- **发布**：记录用 `0x4xxxxxxx` 非缓存别名写（posted store≈1 cycle），写后 `fence rw,rw`，再推进 `tail`；host 读 `tail`、拷记录、推进 `head`。禁止对环用 cached 写后依赖隐式回写。
- **读包**：采样读帧头走 cached alias `0x8xxxxxxx`，只 `0xFC2` 失效芯片写的 64 B 行；不失效可能含 dirty 的栈/全局行。
- **host 映射**：DP_HDR/环由驱动 `ioremap` 映射，禁用 kmalloc 指针与普通 cacheable 映射；host 写配置后 `wmb()`，再写 MIB30。
- **校验**：DP_HDR 有 magic/version/CRClen/generation；任一不符，固件把整块当未启用（零风险降级）；host 驱动同规则。
- **无原子**：RV32 AMO/LR 在非缓存 DRAM 上会 fault（`platform.md:140`）；所有环计数是“单写者+单读者”的普通 u32，不做跨 Hart 原子自增。
- **容量**：采样 4×1,024 条@≤2,000 rec/s 总速率≈2 s 窗口；事件 2,048 条@≤1 k/s≈2 s；host 2 Hz/1 Hz 排空即可，环满 drop-new+lost++，绝不覆盖未读记录。

### 5.3 MIB30：AI 门铃 → DP 命令字

| 位 | 名称 | 方向/含义 |
|---|---|---|
| 0 | `DP_EN` | host→fw 总开关；0 时 DP 代码走零开销分支，Arena 不读写 |
| 1–2 | `SAMPLE_EN` / `EVENT_EN` | 采样/事件环开关 |
| 3–4 | `WQ_EN` / `ALARM_EN` | 水位闭环/告警开关 |
| 5–6 | `AGG_EN` / `AIRTIME_EN` | 聚合/公平开关（airtime 需字段验证） |
| 7 | `TS_SYNC_REQ` | host 写 1 请求时基校准；fw 处理后置 `DP_HDR.status.TS_SYNC_DONE`，MIB30 保持只读 |
| 8–15 | `GEN8` | DP_HDR.generation 低 8 位；不匹配则 fw 忽略本次配置 |
| 16–23 | 保留 | 0 |
| 24–31 | 保留 | 0 |

MIB30 只做 host→fw 命令，状态全部在 DP_HDR（避免 MIB 读改写竞态）；MIB5/6 的 AOT ABI 不变；MIB7/8/9 继续空置；MIB23/31 不碰。host 改配置的顺序是：写 DP_HDR 配置块+CRC → `fence` → 写 MIB30（含 GEN8）→ 轮询 DP_HDR.status ≤10 ms。

### 5.4 1 MiB 是否还给 Linux：精确结论

- **不还给 Linux；单独释放也不做**：Arena 位于 `npu_binary` 的 no-map 区内部，左邻活动栈顶 `0x84037440`、右邻 AOT/TLM；要单独释放，必须把 `npu_binary` 拆成前后两个 reserved 节点（中间 1 MiB 变普通内存）、同步改 `link.ld`/驱动映射/固件布局，收益仅 1 MiB（≈0.05% MemTotal≈1,866 MiB），风险落在 boot 路径。v3 不做。
- **唯一干净的“还内存”对象是 `npu_binary` 尾部 8 MiB**（`0x84200000–0x84A00000`）：v3 不再需要 >2 MiB 后，可把 DTS `reg` 由 `0xa00000` 收到 `0x300000`，释放 7 MiB（≈0.4% MemTotal）；MIB10 在 +2 MiB 仍位于 3 MiB 窗口内，无需重定向。若收到 2 MiB，则 MIB10 落到窗口外，必须重定向，故不纳入 v3。前置：①固件/链接 ≤2 MiB；②所有 NPU 窗口 <`0x84200000`；③证明固件不使用 `0x84300000–0x849FFFFF`；④驱动映射同步；⑤DTS 可回滚。**v3 不做**，列为 P2 可选项（需 boot 级验证）。
- **如果 DP 服务全部关闭 30 天**：把 Arena 整块改回 guard/rsv 并在 `link.ld` 断言，不拆 DTS、不声称“还给 Linux”。有效字节门禁见 §6。

### 5.5 N6 `npu_page` 64 MiB：取消

- 当前 DTS 没有 `npu_page` 节点【已核实】；取消 = 不新增，`npu_dma` 的 `alloc-ranges` 保持 `0x91000000+0x2F000000` 到 `0xC0000000`，不做 64 MiB no-map。
- 理由：AI 删除后，N6 的消费者只剩事件/遥测/特征镜像；这些在 DP_Arena 的 384+128+96 KiB 内已有确定位置，NPU 侧没有 64 MiB 级消费者；低 1 GiB 预留率保持约 17.8%（182 MiB/1 GiB），而不是 N6 的 24.0%；64 MiB 留给 host 工作集，比“锁死 DMA 页”更符合“有效利用”。
- 若未来确需 host-pinned 大环：优先 host page cache 的 64–128 MiB 归档环（NPU 只出采样/汇总），或 N1 8–16 MiB pinned 状态页；重新启用 N6 的前置仍是 `有效字节/预留≥10%/60s`、`allocstall` 不超基线 2×、低窗预留 <30%（r2b §7.5 L271–277）。
- 释放动作：没有。64 MiB 今天本来就是 Linux 可用的低 1 GiB 内存；验证点只需 `/proc/meminfo` 的 `MemTotal` 与基线一致、`/proc/zoneinfo` 的 DMA32 `free/min` 不减少、DTB 中不存在 `npu-page` 节点。

---

## 6. 利用率定义与实验矩阵

### 6.1 新定义（替代“NPU busy%”）

| 指标 | 定义 | 门禁 |
|---|---|---|
| `U_eff(h)` | 该 Hart 每秒“有消费者”的服务周期/800 M；用服务入口 `mcycle` 环绕+微基准标定，不含 poll/delay/spin | S0 ≤90%，S1 ≤80%，H6 DP ≤10% |
| `U_slot(h)` | `800 M / pps_h`，即该 Hart 每帧可用发射槽 | 新增服务 ≤0.2×`U_slot`；H2 每帧 ≤5 cycles |
| `U_dp` | H6 DP 服务总周期/800 M | ≤10%（80 M/s，即 AI 腾出的上限）；单 chunk ≤4,000 cycles；初期 ≤3 M/s |
| `M_bypass` | H6 最长连续占用/50 ms W3 tick；BYPASS 后 DP 停止时间 | 最长 ≤1 tick；故障注入后 ≤1 tick 停 DP |
| `D_deg` | 各服务 degrade 计数（sample_lost/event_lost/deadline_miss/WQ_stale/gen_mismatch/CRC_fail） | sample_lost<1%、event_lost=0@1k/s、deadline<0.1% |
| `E_pkt`/`T_soc` | 同吞吐墙插功率、SoC 温度 | ≤基线+0.5 W、≤基线+2 ℃，且低于降频门限 |
| **真实有用负载** | 输出在 2 s 内被 host 消费，且进入 B0/B3/B11 报告或触发一次动作 | 见下 |

**“busywork”判据（任一即停）**：①环/汇总 24 h 内没有被 host 读取；②服务输出对任何门禁或动作无影响；③计数与 PPE/TLM 重复且无新因果；④有效字节/区域/60 s <1%（采样/事件区要求 ≥10%）；⑤为了“利用率”保留的周期扫描/预取/常驻轮询。**NPU 空转不是缺陷；无消费者的占用才是缺陷。**

### 6.2 压测 profile、测量点、阈值与回滚

| ID | Profile / 方法 | 测量点 | 通过阈值 | 回滚开关 |
|---|---|---|---|---|
| D0 | 去 AI 审计：构建符号/Arena 内容/MIB30 语义/功耗 A/B | `grep ai_*`、`link.ld` 断言、DP_HDR、墙插 | 0 AI 符号；Arena 全在 DP 布局；同吞吐功耗 ≤基线+0.5 W | 不适用（纯审计，无固件开关） |
| D1 | B0/B1 基线：关/开 FOE、开/关 NPU；Wi-Fi RX/LAN→Wi-Fi 饱和 | `perf stat`、TLM lane、每 Hart `mcycle`、IRQ/s | `c_base≥5,000`、`c_dp≤0.05`；H2/H5 占用可测（误差<5%） | 回滚固件 A/B（RAM-only） |
| D2 | 采样环：TR-471 帧+真实 pcap 回放，N=6..12 阶梯 | 每样本 cycles、rec/s、lost、host 排空 CPU、字段比对 | 2,000 rec/s、lost<1%、H1 含计数器摊薄≤2.5 c/pkt、比对≥99.9% | `SAMPLE_EN=0` / 编译关闭 |
| D3 | 时基：连读 6 s 跨回绕；60 s host `ktime` 对比 | `ts_cycle/epoch`、漂移、sync 往返 | 漂移<1 ms/min；排序 0 错；TS_LOST=0 | `TS_SYNC_REQ` 停用，host 展开 raw |
| D4 | 事件/告警：0.5→1k 事件/s、MIB14 注入 Hart6 stall | lost、Q8/s、IRQ/s、告警延迟 | event_lost=0@1k/s、Q8≤10/s、IRQ≤100/s、告警≤1 拍 | `EVENT_EN/ALARM_EN=0` |
| D5 | 水位闭环：selector 0..31 扫描；iperf 单向饱和；自适应 vs 固定 100 | selector 语义、p99、丢包、H6 320 k/s | p99 −10%、额外丢包 0、H2 每帧 ≤5 cycles | `WQ_EN=0` 回固定阈值 |
| D6 | 主机批处理：0.5→3 Mpps 阶梯；cached 描述符/IDX 1/8 vs 现状 | pps、270–315 cycles/帧、DMA 状态/回读 | 同丢包 pps +30% 或 −100 c/帧；回读 0 错 | 构建开关回逐帧 IDX |
| D7 | 隧道/分片：TR-471 1–5 kpps；2 条交错分片流；64 槽 A/B | cycles/帧、重组成功、乱序、包数守恒 | 隧道 −25% cycles；64/64 重组、0 乱序；包数误差<0.1% | 回单槽/逐帧 credit |
| D8 | airtime：dump 1,000 条 txdone 报告；2 STA 非对称 | RATE/AIRTIME 字段、公平指数、p99 | 字段 100% 可解；公平改善且 p99 不退化 | `AIRTIME_EN=0` 回帧公平 |
| D9 | 72 h soak：全 DP 开；host 2 Hz/1 Hz 排空；功耗/温度；有效字节审计 | U_eff、lost、deadline、功率、温度、消费率 | 72 h 0 WDT/SRAM 泄漏；DP 指标全过；无消费服务自动停 | `DP_EN=0` 全局；逐服务位回滚 |
| D10 | QUIC 可见状态（P2）：短头 DCID 采样；H5 慢路径 | 解析命中、H5 占用、host 抓包比对 | DCID 解析 100%；H5 退化即停 | `QUIC_EN=0`；仅采样启用 |
| D11 | 遥测聚合/老化（P2）：1 Hz summary+CRC；满表淘汰 A/B | host 排空字节、CRC、FastTable 命中 | 字节 −4×；CRC 全过、关键事件不丢；命中率不降 | `AGG_EN=0`；回原始环/不扫描 |
| D12 | 自源探测/AOT 策略（P1）：测试帧+ingress eBPF 影子 | 双口抓包、verifier、影子 24 h、超时回退 | 自源帧可解析；AOT 影子误判不高于规则；超时回 ARM 不丢包 | `SELF_SRC_EN=0`；AOT 槽禁用/回 ARM |

**门禁分段**：P1 = D0–D7、D9、D12；P2 = D8、D10、D11。P1 退出不等待 P2 项；P2 不阻塞 P1。

**测量点固定**：NPU 侧 `mcycle/minstret`、服务入口/出口、NDBG 计数、TLM lane、DP_HDR/D_deg；host 侧 `perf stat -a -e cycles,instructions,context-switches`、`/proc/interrupts`、`/proc/uptime`、`/proc/meminfo`、墙插功率、SoC 温度。**NDBG beat 只证明循环活着，不等于占用率。**

---

## 7. 风险、降级、回滚

| 风险 | 影响 | 降级/回滚 |
|---|---|---|
| S0 采样/分支推高 H1/H2 占用 | 吞吐/尾延迟下降 | 采样只在批边界决策；H2 每帧 ≤5 cycles；超限自动 `SAMPLE_EN=0` |
| 环多写者/无原子导致撕裂 | 记录损坏 | 只允许单写者子环；跨 Hart 用 A/B 快照；DP_HDR CRC/gen 校验失败即停 |
| Host Adaptor cached 描述符一致性回归（历史 mailbox DMA 方向 bug） | 丢帧/回读 0 | 构建开关回逐帧 IDX+非缓存描述符；D6 先 A/B |
| H6 BYPASS 停在 DP 任务中 | 采样/告警中断 | DP chunk ≤4k；W3 park 后清 `DP_RUNNING`；原始 TLM 仍可读；数据面不受影响 |
| 分片表满/重组失败 | 长尾丢包 | 回单槽；能直通则直通，否则上送 host；`NC_TUN_REASM` 计数，不静默覆盖 |
| Airtime 字段不存在 | 白耗 H3 周期 | `AIRTIME_UNSUP` 状态位；回 STA-QLimit 帧公平 |
| 事件环满/Q8 阻塞（BUG-07 类） | 丢事件或卡 H6 | drop-new+lost；Q8 非阻塞、10/s 上限；host 1 Hz 轮询兜底 |
| DP_Arena 越界/踩 AOT/TLM | 启动失败/数据损坏 | `link.ld` 断言 + DP_HDR magic/CRC；不符即整块禁用；RAM-only 回滚 |
| 回收预算被“为利用率”重新填满 | busywork、功耗/尾延迟恶化 | §6.1 消费率门禁；任何 24 h 无消费者的服务停用 |
| 温度/功耗不降反升 | 与目标相反 | 同吞吐 ≤+0.5 W、≤+2 ℃；超出即停 DP/降采样率 |

---

## 8. 对 v3 综合的明确建议

1. **采纳 §1 的裁决**：v3 删除 v2 §6.4 的 AI 弹性片、§6.5 的 1 MiB A/B AI Arena、§6.6 的 MIB30 AI 语义、§7 的 NPU 本地 AI 与 MVP-1/2/3、§8 的 M2 NPU 闭环；B8 中“NPU AI 指标”整段替换为“无 NPU AI + DP 有效利用率”。
2. **在 XNR 服务清单新增 DP 服务**：`dp_timebase`、`dp_sampler`、`dp_events`、`dp_wq`、`dp_reasm`、`dp_alarm`、`dp_agg`；除 `dp_reasm`（S1/H5）与主机批处理（S0/H3）外全部 S2/H6；每项声明 hart、内存、预算、看门狗、回退。
3. **Hart 表只改 H6 一行**：`OPR6 = 遥测聚合 + AOT + DP`；H0/H1/H2/H3/H4/H5/H7 职责不变。明确写入“H6 不接管 ACL/L4S/分片/隧道执行，也不成为遥测唯一采集点（各 Hart TLM lane 为主，H6 只聚合）；BYPASS 时 DP 全停”。
4. **内存章替换**：AI Arena→DP_Arena（§5.1 表），Buffer/Data SRAM 仍“新增 0”，N6 从 P2 可选改为“取消”，64 MiB 继续归 Linux；`npu_binary` 尾部 8 MiB 只列 P2 可选缩容，首版不启用。
5. **ABI 章替换**：MIB30=DP 命令字（§5.3）；状态进 DP_HDR；MIB5/6 AOT 不变；MIB7/8/9 空置；MIB23/31 不碰。命令面仍走“DRAM 命令环+单 doorbell”，Q8 只做阈值通知。
6. **验收矩阵增量**：B0/ZC0 门禁不变；新增 **B11 NPU 有效利用率/无 busywork 审计**；B8 改为“AI 已移除、无 NPU 模型”；B10 内存门禁按 v3 重定（page cache=min(F,256)，A/B 保留余量，C 为 opt-in 97% 档；N6 未预留，64 MiB 留给 host 工作集）；DP 服务另立 D0–D12 实验门禁（§6.2）。
7. **路线图**：P0 先做“去 AI 清理 + DP v1（时基/采样/事件）+ 主机批处理 A/B”；P1 再做 WQ/重组/自源/AOT/隧道/告警；P2 做 QUIC/airtime/聚合/老化；热路径预取与第二源地址不进入 v3。E1（>2 MiB）降为 P1 信息项，不再阻塞任何交付。
8. **不要写进 v3 的叙事**：去 AI 释放了 1 MiB 给 Linux；NPU 利用率因此大幅提高；NPU 接管 ACL/L4S；64 MiB `npu_page` 提升内存利用率；NPU 可做 AI/LLM/TLS。**可写的叙事**：去 AI 取消了一个 10% Hart6 预算与 1 MiB 设计预留；这 1 MiB 改为确定性数据面环/状态；64 MiB 不锁死，留给页缓存；NPU 有效周期可测、可回滚、无 busywork。
