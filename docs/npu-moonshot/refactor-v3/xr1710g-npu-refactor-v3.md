# XR1710G NPU-First / Zero-CPU 架构 v3.0

> **副标题**：设备端运行时 AI 清零 · 确定性 NPU 数据面服务 · 有效的 CPU/内存利用率  
> **目标平台**：Gemtek XR1710G（Airoha AN7581GT + MT7996E Wi-Fi 7 + 双 10G RTL8261BE，Linux 7.4-rc4）  
> **日期**：2026-12-16  
> **状态**：设计基线（v3.0）；所有性能数字须经 HIL 验收  
> **与 v2 的关系**：v2.0 原文件保留，作为硬件证据与历史方案；本文件对 **AI 取舍、资源重分配、CPU/内存/NPU 利用率、验收矩阵** 作出新裁决。冲突时以本文件为准；硬件事实与 v2 的已核实证据继续有效。  
> **硬件前提**：4×Cortex-A53（默认最高 1.35 GHz）· 2 GB DRAM · 8×RV32IMAC NPU（实机解码 800 MHz）· 当前实机 `EAGLE=1` 的 8 Hart。

---

## 0. 一页结论

1. **设备端运行时 AI 保留 0 项。** NPU 微型模型、Hart6 AI 弹性片、1 MiB AI Arena、A53 本地 LLM/RAG/embedding、`xr-ai-gw`、Tier0–3、M1–M4 全部删除；没有“默认关闭但继续打包”的保留项。离线工程工具不属于设备固件，不进入镜像、内存和验收。
2. **当前源码本来就没有 AI 实现。** `ClankerNPU` 无 `ai_hdr/ai_result/inference/weights/arena` 符号；`MIB30` 未定义；`package/`、`base-files/`、`.config` 无 `xr-ai-gw`、RAG、LLM、M4。故 v3 的“删除”包含两部分：**删除设计承诺与验收项**，以及**用构建断言阻止未来重新长出来**。不虚构“实测省下多少周期/RSS”。
3. **资源不是简单闲置，而是重新分配。** 原 1 MiB AI Arena 改为 NPU 确定性服务区 `DP_Arena`；原 MIB30 AI 门铃改为 DP 命令字；原 Hart6 的 80 M cycles/s AI 预算转为受预算约束的 DP 服务；原主机 AI 预算转给控制面、安全、大表和观测。64 MiB `npu_page` N6 取消，不锁定 64 MiB。
4. **架构仍是 NPU-First / Zero-CPU。** PPE FOE 做 0-CPU 转发；NPU 做状态化补充（4-Patch、L4S/AQM、ACL、分片/隧道、遥测、eMLSR、AOT）；A53 只做控制面。稳态已建流保持 **ZC0**：每包 0 CPU 指令、0 唤醒、0 中断、0 skb。
5. **“提高利用率”以有效工作定义，不以 busy% 定义。** NPU 新增负载只允许事件化、批量化和采样化；H6 DP 硬上限 80 M cycles/s（10% Hart6，即原 AI 腾出的全部预算），初期按真实消费量只承诺 ≤3 M cycles/s。CPU clean 档仍要求 idle≥99.8%，混合档集群非 idle 占比目标 10%，压力档 40% 且留 60% 余量；100% busy 判失败。内存以“真实工作集 + page cache 驻留”证明，不用空闲数字或 tmpfs 充数。
6. **关键口径修正**：no-map 为 **182.09 MiB**；`MemTotal` 不是 2048−182=1866，还要扣内核启动保留（vmemmap 32 + swiotlb 2 + Image 14.23 + 页表/percpu≈3.77），初算 **≈1,814 MiB**，以 `/proc/meminfo` 实测定案。v2 的 `page cache`、PSI、conntrack 默认值、N6/DMA32 论证在本文件修正。
7. **10 万倍仍只适用于 `c_dp`。** `c_total = c_dp + F·c_flow/pps + H/pps`，H 取 4 核合计 H_total≈6.25 M cycles/s。5 Mpps、F=0 时 `c_total≈1.30`；64B 线速时≈0.47；整机不承诺 10 万倍。1.35 GHz 下简单 1518B 转发可能已线速。
8. **成功判据**：AI 清零且无回归；B0–B7 保持；B8 去 AI 断言通过；B9 控制面有效利用率达标；B10 内存三档预算与驻留证明通过；B11 NPU DP 有用周期与无 busywork 审计通过。

> **一句话架构**：**PPE 负责线速，NPU 负责状态，A53 负责控制；设备端无 AI，所有新增占用必须有消费者、有预算、有关闭开关、有回滚点。**

---

## 1. 去 AI 裁决

### 1.1 判定标准

保留一个运行时 AI 功能必须同时满足：

1. 有可量化的设备端收益，且确定性替代方案达不到；
2. 已有实机或可复现实验证据，不是设想；
3. 不新增常驻模型、代理或持续 CPU/内存占用；
4. 不扩大攻击面，默认关闭，1 s 内可停，可一键回滚；
5. 对路由器的核心功能有明确用户价值。

**逐项判定结果：0 项同时满足。** 因此设备端 AI 全部删除，不设“保留候选”。

### 1.2 为什么删：把“作用不大”变成量化理由

| 事实 | 数据 | 证据 |
|---|---|---|
| NPU 微型 AI 从未实现 | 固件无推理符号；`packets rx=0`；Hart6 实机只有遥测+AOT（`OPR6`） | 【已核实】源码与 `live2_npu.txt` |
| NPU AI 的预算规模有限 | Hart6 ≤10% = 80 M cycles/s，仅 8 Hart 总算力的 1.25%；1 MiB A/B 区没有任何消费者 | 【已核实】预算/布局；【待实测】消费方 |
| 唯一宣称“不可替代”的扫描/SYN 早检 | 现有 FastTable 已有 SipHash-2-4 SYN-cookie + 每源 PPS 桶；模型版 0 实机、0 影子运行 | 【已核实】替代机制；【待实测】模型收益 |
| A53 本地 LLM 不实用 | 1B Q4 约 1–5 tok/s（跨报告：r4b 2.3–4.7、r5b 1–2，按机型/线程）；512–1K 上下文预填约 50–200 s；3B Q4 在 2 GB 上算术不成立 | 【强推算】+【待实测】 |
| 本地 LLM 独占代价 | 约 0.9–1.1 GiB anon；一次 100–512 CPU-s，相当于 clean 档 3.5–17.8 小时的 CPU 余量 | 【强推算】 |
| 云端网关常驻代价 | 0.002–0.005 CPU-s/s，已占 clean 档 0.008 的 25–63%；RSS 28–48 MiB；opt-in 索引/缓存上限 512 MiB | 【强推算】基于 v2 预算 |
| 云端网关未实现 | 树内无守护进程、无 `xr_ai` 配置、无端口/密钥/审计目录 | 【已核实】源码与配置 |
| 新增攻击面 | 出站 TLS、供应商密钥、SSE、工具层、租户隔离、缓存键、审批链；对家庭路由器的边际价值未证 | 设计审查 |
| 离线工程 AI | 不随固件发布，不占设备 CPU/内存，不计入产品保留项 | 范围声明 |

**结论**：删除不是“少一个功能”，而是从产品里移除一整套不确定的模型供应链、常驻内存、出站通道和运维负担；用确定性规则、AOT、现有 FastTable/遥测/自愈替代。

### 1.3 删除与防回潮清单

| 层次 | 删除/禁止新增 | 如何确认清干净 | 回滚/保留 |
|---|---|---|---|
| 架构与文档 | v2 §7、§8 的 AI 方案；两处 AI 总图；AI 弹性片；AI 模型分级；M1–M4；B8/B9 的 AI 验收；AI 运行指标 | v3 正文只在“删除/不做”语境出现 AI；v2 原文件保留对照 | v2 保留为历史；重启 AI 研究须另立门，不进入 v3 默认 |
| NPU 固件 | 推理 kernel、权重/结果页、`ai_hdr`、AI 看门狗、AI 分时调度、AI 特征分类 | 搜索 AI 专属符号 `ai_hdr`、`ai_result`、`ai_advise`、`AI_ARENA`、`infer`、`model_weights` 为 0；`DP_Arena`、`DPR3`、`dp_arena` 白名单；`objdump -h` 无 AI 段；MIB30 只有 DP 语义 | 不改变 2 MiB 固件窗口；DP_Arena 断言 |
| DTS/预留内存 | 不新增 AI 节点；不新增 64 MiB `npu_page`；不因 AI 改 `npu_binary` | DTS 编译后无 AI/`npu_page` 节点；无新增 reserved-memory | 10 MiB `npu_binary` 基线保持；缩容仅走 P2 实测 |
| Linux 服务/包 | `xr-ai-gw`、RAG/embedding/LLM 运行时、M4、AI 配置/密钥/审计/服务端口、LuCI AI 卡片 | `package/` 无对应包；镜像内无 `*xr-ai*`、`*xr_ai*`、llama/onnx/tflite 产物；`ubus list` 无 AI 对象；无 AI 监听端口 | 设备侧无回滚项；外部工具不算设备功能 |
| 配置/ABI | `xr_ai` 配置、模型 manifest/签名链、语义缓存键、租户配额、AI 调用预算 | 搜索 `MIB30`、`MIB_AI`、`ai_hdr`、`ai_advise`、`xr_ai`，只允许出现在“DP/空置/禁止 AI”声明 | MIB30 归 DP；MIB5/6 归 AOT；MIB7/8/9 空置 |
| 指标/验收 | B8 本地 AI、B9 云端 AI、MVP-0/1/2/3、AI 准确率/误报率/MTTR/出网审计/租户测试 | 验收脚本无 AI 条目；B8/B9 改为去 AI 与控制面指标；新增 B11 | 旧编号不再沿用“AI”含义，防止误读 |
| 安全/权限 | 云端 AI 脱敏、租户、语义缓存、模型供应链相关条款 | AI 专属安全文档 0 命中；保留“无任意写通道、单一 owner、CRC/generation、失败回退、配置 plan→diff→审批→apply→rollback” | 这些是确定性安全能力，不随 AI 删除 |
| 测试 | AI 影子、离线标注集、模型回放、M4 跨租户 | CI 增加“镜像无 AI 产物”；HIL 报告无 AI 结论 | 未来研究单列，不进默认门禁 |

**必须保留的非 AI 能力**：AOT eBPF 沙箱与 verifier、遥测/TLM/TR-471、ACL/FastTable（含 SYN-cookie）、L4S/AQM/STA-QLimit、eMLSR/W3 自愈、分片/隧道、策略编译器、配置回滚工作流。**AOT 不是 AI**，不随 AI 删除；只删“AI 借用 AOT 槽/让路”的耦合字段。

---

## 2. 事实基线与关键口径

### 2.1 硬约束

- CPU：4×Cortex-A53，默认最高 1.35 GHz；stock 1.2 GHz；1.4 GHz 只在单核/应力测试后记录，不作四核基线。共享 L2 512 KiB；内核 250 Hz；无 swap/ZRAM。
- DRAM：2 GB；NPU 只直接寻址低 1 GiB（`0x80000000–0xBFFFFFFF`）。
- NPU：8×RV32IMAC，M 态裸机，无 MMU/FPU/NEON/加密扩展；I$/D$ 8 KiB、64 B 行、不监听 DMA；主频 800 MHz 来自 PLL 解码与 telemetry 同源，未独立标定。
- EAGLE=1 的 8 Hart：H0 `W3H0`、H1 `ERXD`、H2 `ETXF`、H3 `EC3L`、H4 `ERFL`、H5 `HAR5`、H6 `OPR6`、H7 `TUNL`；H4 不是空闲；H6 是唯一 BYPASS 候选。
- Buffer SRAM：25 块，487,008/491,520 B，余 4,512 B；扣 4 KiB 守卫后 416 B。**新增 0**。
- Data SRAM：物理 64 KiB，高 32 KiB 是低 32 KiB 别名；可用仅低 32 KiB，已满。**新增 0**。
- 精确线速：64B 14.881 Mpps、256B 4.529 Mpps、512B 2.350 Mpps、1518B 0.813 Mpps；64B 下 8 Hart 聚合仅约 430 发射槽/包，64B 线速必须 PPE 直通。

> 缩写：DP=确定性数据面服务（Deterministic Data Plane）；WQ=队列水位；S0/S1/S2 沿用 v2 的服务等级；F=实测可读文件字节。

### 2.2 必须继承的 v2 正确口径

- NPU 是“状态化数据面协处理器”，不是 8 TOPS AI 加速器。PPE/SOE 的功劳归 PPE/SOE，NPU 的功劳只归 NPU。
- 10 万倍只对 `c_dp` 承诺：同机 `c_base≥5,000` 且 `c_dp≤0.05`；`c_total` 按 4 核合计 H_total≈6.25 M cycles/s 如实报告。
- ZC0 是二值不变量，不是“整机绝对零指令”。clean 档 idle≥99.8%（实测 99.884%）；只承诺 ZC0 时最低 99.5%。
- EAGLE 不重排 Hart 绑定；H2 已接近饱和；H5 是统一慢路径 worker；新功能只进 H6 的 S2 或明确验证过的批处理边界。

### 2.3 v3 修正的 v2 口径

| 项目 | v2 写法 | v3 修正 | 证据 |
|---|---|---|---|
| no-map 合计 | ≈182 MiB（“小表≈0.1”） | **182.09 MiB**：静态 170.09 + `npu_dma` 动态 12.00；ramoops 0.06 + txbufid 0.03 | 【已核实】DTB/DTS 逐项相加 |
| Linux 可见内存 | MemTotal≈1,866 MiB | **MemTotal≈1,814 MiB（强推算，须实测）**；2048−182.09=1,865.91 是“交给内核的物理页”，不是 MemTotal | 内核启动保留约 52 MiB；`/proc/meminfo` 定案 |
| `page cache` | 直接用 `Cached≥933` | 用 `Cached−Shmem−Dirty−Writeback`，并以 `mincore` 驻留率≥95% 证明真实工作集；tmpfs 不计成绩 | tmpfs 无 swap 时不可回收 |
| PSI 门禁 | `/proc/pressure/memory` avg10 | 当前内核 `CONFIG_PSI` 未编译；改用 `allocstall_*`、`pgsteal_direct`、`pgscan_kswapd`、ksoftirqd/backlog | 【已核实】内核 `.config` |
| conntrack 上限 | 默认“约 262k” | 内核默认 **65,536**；400k/512k 必须显式 `nf_conntrack_max` 并计入内存 | 【已核实】内核自动计算 |
| N6 64 MiB 理由 | 低窗>25–30% 会打崩 DMA32 | 本内核无 `dma-ranges`，全部 2 GiB 同属单一 ZONE_DMA；N6 的代价只是 MemTotal−64，是否保留按消费者裁决 | 【已核实】内核代码 |
| AI Arena | 1 MiB A/B 权重区 | 改为 **DP_Arena** 确定性环/状态区；优先 NPU 使用，不单独还给 Linux | 位于 `npu_binary` 内 |
| 1 MiB 栈断言 | 已有 `__stack7 <= 0x84180000` | 该断言只防 AOT，不防覆盖 Arena；使用 DP_Arena 前必须加 `__stack7 <= 0x84040000` 与 `__image_end <= 0x84040000` | 当前 EAGLE 构建 `__image_end=0x8401743c`，8×16 KiB 栈顶≈`0x84037440`，仍低于 `0x84040000`；必须加硬断言 |

> **MemTotal 使用规则**：在 `/proc/meminfo` 实测值 X 取得前，所有预算以估算 1,813.91 MiB 编排；实测后只平移 `page cache` 与 `MemFree` 行，其余对象不变。任何验收报告必须写实测 X，不得继续把 1,866 当分母。

---

## 3. NPU：去 AI 后的责任与有效利用

### 3.1 逐 Hart 职责

| Hart | EAGLE 职责（不变） | v3 新增 | 预算/边界 | 降级 |
|---:|---|---|---|---|
| 0 | W3 50 ms 巡检、BYPASS 仲裁、PPE return ISR | 无 | 保留 ≥20% 给 ISR 突发；不接数据面新活 | 自卡走 host WDT |
| 1 | RXDMAD / Wi-Fi RX | 采样子环 RX（到点采 1 帧，无锁 SPSC） | 采样 ≤500 帧/s；被采样帧 ≤300 cycles；含计数器摊薄 ≤2.5 cycles/pkt | `SAMPLE_EN=0` 走零开销分支 |
| 2 | TX fast path + STA-QLimit/AQM | 队列水位每批读一次；每批最多采 1 帧 | 基线 1,039–1,194 cycles/帧；上限 90%；**每帧新增 ≤5 cycles**（1,194+5=1,199，600 kpps 下 89.9%） | 水位/采样关闭，回固定阈值 |
| 3 | Host Adaptor、TX Done、token | N2 批处理：cached 描述符 + IDX 1/8–16 + 异步 copy；条件 airtime | 基线 168 cycles/token、270–315 cycles/帧；批处理净省约 100–190 cycles | 回逐帧 IDX + 非缓存描述符 |
| 4 | RX refill | 无 | S0 不动 | host WDT/reload |
| 5 | L4S、Ch3 分片、Ch4 扩展隧道、ACL FastTable | 多槽重组（条件）；隧道 credit 每 8 帧读一次；慢路径采样 | 分片 100–150 cycles/片；隧道批处理省约 35 cycles/帧 | 回单槽/逐帧 credit；计数不静默 |
| 6 | 遥测聚合 + AOT | **DP 服务**：1 kHz 时基、事件环、水位采样、阈值告警、1 Hz 聚合 | DP 总 ≤80 M/s（10% Hart6）；单 chunk ≤4,000 cycles；初期承诺 ≤3 M/s@1 Mpps | BYPASS 时 DP 全停；原始 TLM lane 可读 |
| 7 | 传统隧道 + TR-471 | 自源探测/测试帧（仅测试模式）；隧道批处理 | 自源 60–300 cycles/帧、≤100 帧/s | 回 TR-471 现有路径 |

**不变量**：
- H6 仍只做 S2/遥测/AOT/DP，不接 ACL/L4S/分片/隧道主路径；H6 被 BYPASS 后设备转发与原始 TLM 不受影响。
- H2 在 600 kpps 延迟型 AQM 下约 89.5% 占用（1,194 cycles/帧，同族实测+强推算），禁止再往每帧增加 MMIO/锁/新增分支；H3/H1 的采样必须按批边界或极低速率进行。
- 所有新增服务必须有消费者、预算、开关、降级和回滚；任何“为了利用率”而常驻的轮询/预取不采纳。

### 3.2 DP 服务优先级

| 优先级 | 服务 | 价值 | 成本/位置 | 验收 |
|---|---|---|---|---|
| **P0** | 扩展采样 pcap/记录环（N2） | 抓到 PPE 直通、host 看不到的 Wi-Fi/NPU 帧头；定位尾延迟/丢包 | 4 子环 384 KiB；每样本约 250–300 cycles；H1 含计数器摊薄 ≤2.5 c/pkt；host 2 Hz 排空 | 2,000 rec/s、lost<1%、字段与 host 抓包一致≥99.9% |
| **P0** | 统一时间戳 | 修 u32 `mcycle` 5.37 s 回绕；跨 Hart/跨端排队时延可算 | 每记录 +2–5 cycles；H6 Timer2 1 kHz 锚；DP_HDR 16 B | 60 s 漂移<1 ms/min；跨回绕排序 0 错 |
| **P0** | 事件环 + 阈值告警 | 丢包/水位/eMLSR/tunnel 异常在 NPU 内去抖；替代 AI 告警 | 2,048×64 B；≤20 cycles/事件；Q8 仅阈值/≥10 ms 通知 | 1k 事件/s lost=0；Q8≤10/s；告警≤1 拍 |
| **P0** | 主机批处理（N2） | 270–315→约 120–165 cycles/帧，抬 Host Adaptor 上限 | H3 批处理；cached 描述符一致性风险 | 同丢包 pps +30% 或 −100 cycles/帧；回读 0 错 |
| **P1** | 队列水位闭环 | host 看不到的芯片队列水位；自适应 STA-QLimit/L4S 目标 | H6 每 1 ms 扫 8 selector≈320 k/s；H2/H5 每批 2 loads | p99 −10%、额外丢包 0；失败回固定阈值 |
| **P1** | 多流分片重组 | 修多流交织覆盖与长尾；64 槽 | 64 KiB Arena；100–150 cycles/分片；仅 Ch3 慢路径 | 64/64 重组、0 乱序、包数守恒 |
| **P1** | 自源探测/测试帧 | 去掉 host keepalive 唤醒；TR-471 可闭环 | 16 KiB 模板/完成环；测试模式 | 自定义 ethertype 双口抓包；通道语义先验证 |
| **P1** | AOT 策略/热表 | 用 eBPF 规则替代模型建议；AOT 4×32 KiB 全保留 | 单作业≤120k cycles、默认 8k；无新内存 | 影子 24 h；超时回 ARM 不丢包 |
| **P1** | 隧道批处理 | 省约 35 cycles/帧，抬隧道卸载上限 | 成批 plan-commit，信用一致性断言 | 1–5 kpps cycles/帧 −25%；无乱序 |
| **P2 条件** | airtime 计量 | 若 txdone 含 RATE/AIRTIME，按 wcid 记 debt 并交芯片/PPE 调度；NPU 只提供公平输入 | H3 每报告 +40–60 cycles；字段缺失即停 | 字段 100% 可解；与 host `iw` 对账；p99 不退化 |
| **P2** | QUIC 可见状态 | 仅采样/首包/慢路径筛流，交 host L7 | 4k×64 B、256 KiB；40–70 cycles/哈希 | DCID 解析 100%；H5 退化即停 |
| **P2** | 遥测聚合/压缩 | host 排空字节 −4×；原始环保留 | H6 读 64 KiB/批≈0.6 M/s；96 KiB | CRC 全过、关键事件不丢 |
| **P2** | 流表老化候选 | 不做无依据预取；只做满表淘汰 | 32 KiB；10 Hz 扫描 | 命中率不降 |
| **不做** | 热路径预取、第二源地址、NPU 写 FOE、NPU 加密/TLS | 收益未证或归属错误 | — | 不进入 v3 承诺 |

**P0 合计初期 NPU 负载 ≤3 M cycles/s@1 Mpps Wi-Fi（0.047% 总发射槽），2 Mpps 时 H1 计数器开销约 5 M/s 另计；不是“填满 8 核”，只占用有真实消费的服务预算。**

### 3.3 `DP_Arena`：原 1 MiB AI Arena 的确定性布局

地址范围 `0x84040000–0x84140000`，共 1,048,576 B；原 4 KiB header + 504 KiB 权重 + 4 KiB 结果 / Bank 的 AI 语义全部作废。

| 偏移 | 大小 | 区域 | 写者/读者与内容 |
|---|---:|---|---|
| `+0x000000` | 4 KiB | `DP_HDR` | host 写配置/校准，NPU 写状态；magic `DPR3`、版本、CRC、gen、5 个环描述符（4 个采样子环+事件环）、服务状态、lost/deadline |
| `+0x001000` | 384 KiB | `SAMPLE_RING` | 4 个单写者子环各 96 KiB：RX(H1)/LAN_TX(H2)/HOST_TX(H3)/SLOW(H5)，各 1,024×96 B |
| `+0x061000` | 128 KiB | `EVENT_RING` | H6 单写者 2,048×64 B：type/sev/wcid/seq/ts/a..d；阈值/Q8 只在此发布 |
| `+0x081000` | 256 KiB | `FLOW_COLD` | H5 的 QUIC/五元组冷状态；仅 P2 启用，未启用时不计有效利用；结束于 `+0x0C1000` |
| `+0x0C1000` | 64 KiB | `REASM` | H5：64 槽×96 B + 48 KiB 页池 + 10 KiB 槽扩展/守卫（P1 条件） |
| `+0x0D1000` | 8 KiB | `WQ_STATE` | H6 写 A/B 快照+gen；H2/H5 每批读 2 loads |
| `+0x0D3000` | 32 KiB | `AGING` | FastTable 老化候选 1,024×24 B + 8 KiB 保留；满表才用 |
| `+0x0DB000` | 16 KiB | `SELF_SRC` | 4×2 KiB 自源模板 + 4 KiB 完成环 + 4 KiB 保留；仅测试/探测 |
| `+0x0DF000` | 96 KiB | `TLM_AGG` | 2×32 KiB A/B summary + 16 KiB 直方图 + 16 KiB 保留 |
| `+0x0F7000` | 32 KiB | `GUARD/RSV` | 不分配 |
| `+0x0FF000` | 4 KiB | `GUARD` | 编译期上界断言 |

**前置动作（P0）**：
1. `link.ld` 增加 `ASSERT(__stack7 <= 0x84040000)` 与 `ASSERT(__image_end <= 0x84040000)`；现有 `<=0x84180000` 只防 AOT，不足以保护 Arena。
2. 每个子环单写者；跨 Hart 状态用 A/B 快照或只读；非缓存别名写记录，`fence` 后只推进 tail；RV32 非缓存 DRAM 上不做原子自增。
3. `DP_HDR` 的 magic/CRC/gen 不符时整块未启用；Arena 全部关闭后不得声称“还给 Linux”。
4. P0/P1 未启用的区域保持 guard/RSV，不计入有效利用；`FLOW_COLD` 仅在 P2 通过后启用。

### 3.4 MIB30 与 1 MiB 的归属

- **MIB30 改为 DP 命令字**，不再保留 AI 语义：`DP_EN`、`SAMPLE_EN`、`EVENT_EN`、`WQ_EN`、`ALARM_EN`、`AGG_EN`、`AIRTIME_EN`、`TS_SYNC_REQ`、8 位 generation。状态全部写 `DP_HDR`，MIB30 只做 host→fw 命令，避免 MIB 读改写竞态。
- MIB5/6 的 AOT ABI 不变；MIB7/8/9 继续空置；MIB23/31 不碰。
- Host 顺序：写 `DP_HDR` 配置块+CRC → `fence` → 写 MIB30（含 GEN8）→ 轮询 `DP_HDR.status` ≤10 ms；失败回旧配置/关闭 DP。
- **1 MiB 不还给 Linux**：它位于 `npu_binary` 的 no-map 内，单独释放要拆三段 DTS/改 link/驱动映射，收益仅 1 MiB，boot 风险高。改为 DP_Arena 是更有效的利用。
- **N6 64 MiB 取消**：当前 DTS 没有该节点，取消等于不新增；64 MiB 继续归 host。没有 64 MiB 级 NPU 消费者，事件/遥测/采样已由 1 MiB 内的 DP_Arena 承接。
- **`npu_binary` 10 MiB**：v3 基线保持；P2 可在实测后缩至 3 MiB（回收 7 MiB）。3 MiB 窗口仍包含驱动的 `MIB10 = fw_res.start + 0x200000`（保留 1 MiB 数据段），无需重定向；需验证固件从不使用 `0x84300000–0x849FFFFF`，并核对 stock 固件对 MIB10 的契约。只有缩到 2 MiB 时 MIB10 才落到窗口外，必须重定向；2 MiB 档不纳入 v3。未验证前不得写“已回收 7/8 MiB”。

### 3.5 NPU 有效利用率定义与门禁

| 指标 | 定义 | 目标/上限 |
|---|---|---|
| `U_eff(h)` | 该 Hart 每秒“有消费者”的服务周期 / 800 M；不含 poll/delay/spin | S0≤90%，S1≤80%，H6 DP≤10% |
| `U_slot(h)` | 800 M / 该 Hart pps | 新增服务≤0.2×U_slot；H2 每帧新增≤5 cycles |
| `U_dp` | H6 DP 服务总周期 / 800 M | 硬上限 80 M/s；初期≤3 M/s@1 Mpps；单 chunk≤4,000 cycles |
| `M_bypass` | H6 最长连续占用/50 ms W3 tick | ≤1 tick；BYPASS 后 DP 停止 |
| `D_deg` | sample_lost/event_lost/deadline_miss/WQ_stale/gen_mismatch/CRC_fail | sample_lost<1%；event_lost=0@1k/s；deadline<0.1% |
| 真实有用负载 | 输出在 2 s 内被 host 消费，并进入报告/动作 | 任一不满足即停 |

**busywork 判据（任一即停）**：24 h 内无 host 消费；对门禁/动作无影响；与 PPE/TLM 重复且无新因果；区域有效字节/预留/60 s <1%（采样/事件区要求≥10%）；为利用率保留的轮询/预取。**NPU 空转不是缺陷，无消费者占用才是。**

---

## 4. CPU：4 核控制面与有效利用率

### 4.1 调度基线

- 4×A53 默认最高 1.35 GHz；`boost=1`、`max_freq=1350000`、当前 governor 为 `performance`（板级记录 4 核 1.35 GHz PASS，45–47 ℃）。
- **保留全部 4 核在调度器中**：不使用 `isolcpus`、`nohz_full`、`rcu_nocbs`。当前 IRQ affinity 已把 `airoha_eth bank0` 分到 CPU0/1、`mt76-npu .0` 到 CPU2、`.1` 到 CPU3、`mt7996e` 与 EIP93 crypto 到 CPU2/3；隔离任一核会让该核 IRQ/softirq 失去可迁移 helper，并损失 25% 突发容量。
- RPS/RFS 默认关闭：ZC0 下数据面不进栈，开启只会给首包/异常路径加 IPI；仅当 B0m 测得单核 softirq backlog 持续存在时，按网卡调 `rps_cpus` 到 CPU2/3，且需 A/B 复测。
- cgroup v2 四分账（需 init 脚本建组并实测）：
  - `sys.slice`：netifd/ubus/logd/hostapd/dnsmasq/odhcpd/dropbear/fan-monitor，`cpu.weight=1000`，`memory.min/low` 保底，`oom_score_adj=-900~-700`。
  - `ctl.slice`：dae/WireGuard/TLS/路由守护，`cpu.weight=300`，`cpu.max=150000 100000`（≤1.5 核）。
  - `obs.slice`：pcap/遥测归档，`SCHED_IDLE` + `ionice -c3` + `cpu.max=25000 100000`（≤25% 单核）。
  - `batch.slice`：AOT 编译/日志 rollup/OTA 校验，`SCHED_IDLE` + `cpu.max=25000 100000`，仅低载窗口。
- 定时器合并到 100 ms 网格、最低 1 Hz；NPU 事件按“≥64 条或 ≥10 ms”批量通知；不逐包 doorbell。

### 4.2 CPU 该承接的高价值工作

| 工作 | 归属与预算 | 收益/上界 | 停止条件 |
|---|---|---|---|
| nftables/conntrack 慢路径 | CPU；仅 FOE miss/异常，按 `c_base` 10k–20k cycles/pkt 计 | 大表、规则链、状态机只能在 host 做 | FOE 命中<99.9% 或慢路径包>1% 时先查 FOE，不堆规则 |
| banIP/IPS/L7 大表 | P1；1M 项≈200–350 cycles/查询 | 全量匹配上界由 2 GB/哈希表决定 | set>200 MB、更新使 B3 p99 >+1 ms 即停 |
| nft/conntrack 规模 | 400k 流/2M set 进内存预算（见 §5） | 不是“越多越好”，按真实威胁情报/连接量 | 出现 direct reclaim/allocstall 即降档 |
| 路由/BGP/OSPF | P2；≤0.5% 单核 | 动态路由/多宿主 | 更新>50/s 或表>32 MB 时收敛策略/回静态 |
| WireGuard/TLS/用户态代理 | P1；WG 约 0.31–0.37 核/Gbps；仅代理流走 CPU | A53 的 NEON/协议栈强项；不新增 NPU 路径 | WG>3 Gbps 或占用>50% 集群即降速/改 SOE IPsec |
| IPsec/ESP | SOE 做载荷，CPU 只做 IKE | 不把 AES/ESP 移 NPU | 算法不被 SOE 覆盖时回落 A53 并计入预算 |
| DNS/DHCP/管理面 | P0；100 qps≤约 5% 单核（待实测） | 局域网基础服务 | 查询>500 qps 或缓存命中低时调缓存/上游 |
| 透明代理（dae 等） | P1 可选；只对 mark/VLAN 子集 | 分流/过滤；**被代理流不再满足 ZC0，须单独报告** | 被代理流量>5%、p99 +5% 或全量代理需求出现即停/降级 |
| pcap/遥测归档 | P1/P2；NPU 采样、host 归档；≤0.5–1% 单核 | 10G 全量 256 MB 仅约 0.2 s，必须采样+归档 | 环满丢样本>1%、obs 影响 p99 或与 B0 窗口重叠即停 |
| AOT 策略编译 | P2；秒级/次，仅策略变更 | 把策略变可执行表项 | 4 槽满或编译超过变更窗口即停 |
| FOE/流表管理 | P0；建流 `c_flow≈20k cycles/流`；5 Mpps 下 `c_total=1.30+F·0.004`（F 为新流/s）；`c_total≤0.5` 不再作为 v3 门禁，F=175 时≈2.0 | 高 churn 是唯一能吃掉整机预算的项 | F 超目标且 NPU 写 FOE 未证时，如实报 c_total，不用 idle 掩盖 |
| 日志/审计、风扇/热监控、OTA | P1/P2；低占空比，维护窗口 | 可观测性与热安全 | 日志 dirty>10%、OTA 与 B0/B1/B3 同窗时停 |

**CPU 不做、也不许 NPU 顶替**：逐包转发/NAT/隧道（PPE）；AQM/L4S/ACL/BA/refill/TX Done/遥测累加（NPU）；载荷加密（SOE/A53）；TLS（A53）；AI 推理/RAG/LLM（已删）；NPU 写 FOE（P1 未证）；把 IPsec 塞进 NPU（无加密单元）。

### 4.3 CPU 有效利用率门禁

| 档 | 负载 | `U_cp` 上限 | 其他门槛 |
|---|---|---:|---|
| clean | 无 AI/云/代理；基础服务 + 已建流 ZC0 | ≤0.008 CPU-s/s（idle≥99.8%；只承诺 ZC0 时≤0.02/99.5%） | `c_dp≤0.05`；IRQ≤100/s（建议≤20/s）；调度 p99≤200 µs（待标定）；温度≤75 ℃、零降频 |
| 混合 | dae 5% 流量 + DNS 100 qps + 采集/归档 + 策略编译 | ≤0.40 CPU-s/s（10% 集群） | idle≥90%；单核 p95≤50%；调度 p99≤500 µs；B1≥基线−2%、B3 p99≤+5% |
| 压力 | 策略编译 + 全量采样 + OTA 校验（维护窗口） | ≤1.60 CPU-s/s（40% 集群） | 单核>85% 时长<5%/10 min；峰值余量≥60%；允许 B1 −5%/B3 +10 ms，但不得宣称 ZC0/1e5× |

- **`U_cp`** = Δ(非 idle 非 steal jiffies)/Δwall × USER_HZ，按 cgroup 分账；1.0=一个核。**`U_cp^eff`** 只计白名单工作（clean：P0；混合：P0/P1 + dae/obs；压力：P0/P1/P2 + 编译/OTA）且有产出（事件/包/查询/归档），外加必要 IRQ/softirq；忙等、自旋、空轮询计 0。**未归因忙时** `U_cp−U_cp^eff` 上限：clean≤0.002、混合≤0.03、压力≤0.12 CPU-s/s，超过即查自旋/轮询/重复扫描。
- **不以 100% 为目标**：压力档也只到 40% 集群，留 60% 给突发和尾延迟；100% busy 一律判失败。
- 当前 `CONFIG_PSI` 未编译、`CONFIG_CPU_IDLE` 未编译、DTS 无 `idle-states`：PSI 与 C-state 驻留不可采；用 `allocstall_*`、`pgsteal_direct`、`ksoftirqd`、`softnet_stat`、调度 p99 替代。v3 可重编 `CONFIG_PSI=y`，需 A/B 验证不增加热路径开销。
- 频率保持 1.35 GHz + performance；1.4 GHz 只做单核/应力记录；只有在复现性漂移或实测降频时，才锁频或降 1.2 GHz 换复现性，禁止用超频换“利用率”。

**CPU 的“提高”体现在**：取消常驻 AI 对 clean 档 25–63% 余量的占用；把原 AI 预算换成控制面、安全、观测和大表的有效工作；四核峰值完整保留。空闲时保持高 idle 是正确结果，不以忙为成绩。

---

## 5. 内存：2 GB 真实工作集

### 5.1 三个口径，不得混用

| 口径 | 值 | 定义 |
|---|---:|---|
| 物理 DRAM | 2,048.00 MiB | DDR4 2 GiB |
| 交给内核的物理页 | 1,865.91 MiB | 2048 − no-map 182.09 |
| `MemTotal` | **≈1,813.91 MiB【强推算】** | 再扣内核启动保留约 52 MiB：vmemmap 32 + swiotlb 2 + Image 14.23 + 页表/percpu≈3.77 |

> Image 实测 14,923,784 B（14.23 MiB）；启动保留按 52 MiB 取整（约 51.2–52.0），差值与 `MemTotal` 以 `/proc/meminfo` 实测定案。

**no-map 182.09 MiB 明细**：ATF 2 + `npu_binary` 10 + ramoops 0.06 + qdma0 32 + qdma1 16 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_txbufid` 0.03 + `npu_ba` 2 + `npu_dma` 12 = 182.09 MiB。各项无重叠；`npu_dma` 是动态 shared-dma-pool，不是固定基址。

> 结论：v2 的 `MemTotal≈1,866` 只是 2048−182 的算术值，漏了内核启动保留。**所有门禁以实测 `/proc/meminfo` 的 X 为准**；X 一旦定案，只平移 `page cache` 与 `MemFree` 行，不让其他对象“借”出误差。

### 5.2 去 AI 释放的 300 MiB 去向

v2 的 300 MiB 是 Linux 侧计划预算（`xr-ai-gw` 常驻 + RAG/缓存在内），当前树没有实现。v3 将它作为**必须真实重分配**的账，不让它变成 MemFree：

| 消费者 | 分得 MiB | 说明/硬上限 |
|---|---:|---|
| conntrack 400k 条 | 50.00 | 384 B/条估算；内核默认 65,536，400k 需显式 sysctl；上限 512k/192 MiB |
| nft/banIP/ACL 2M 条 | 44.00 | 含桶/规则；上限 4M/300 MiB |
| 软件流表 256k | 25.00 | 约 200 B/条；上限 1M/191 MiB |
| pcap 取证环 96 MiB | 32.00 | AF_PACKET tpacket_v3 固定环，内核页，不是 page cache；A/B 上限 256 MiB，C 档 opt-in 上限 512 MiB |
| 遥测/日志 host 环 24 MiB | 8.00 | 对应 NPU TLM；上限 48 MiB |
| socket/代理缓冲 40 MiB | 8.00 | `tcp_rmem/wmem` 限额 + 连接数约束；上限 80 MiB |
| AOT/热表/DNS 域名表 32 MiB | 8.00 | 只读热表；上限 48 MiB |
| slab 元数据 | 16.00 | 上述对象量约 10–20% |
| page cache | 109.00 | 必须有真实只读工作集；不可只靠自然填充 |
| **合计** | **300.00** | 191 进确定性消费者 + 109 进可验证 page cache |

**原则**：能进确定性表/环的，不放进 page cache；page cache 只承接有真实只读访问的语料/根文件系统/日志/固件包。超出证明部分按自然填充记录，不计“利用率成绩”。

> 本表是 **300 MiB 增量口径**，不是总占用：例如 conntrack 的 50.00 是分得增量，A 档总占用为 146.48 MiB；pcap 的 32.00 是增量，A 档总环为 96 MiB。完整总预算见 §5.3；page cache 的 109 MiB 增量仍在 `min(F,256)` 上限内。

### 5.3 三档预算（每档严格合计 2,048.00 MiB）

| 项目 | A clean/无 AI 稳态 | B 重控制面/大表（兼压测） | C 极限/取证（短窗） |
|---|---:|---:|---:|
| no-map 预留 | 182.09 | 182.09 | 182.09 |
| 内核启动保留 | 52.00 | 52.00 | 52.00 |
| **MemTotal（Linux 可见）** | **1,813.91** | **1,813.91** | **1,813.91** |
| SReclaimable slab | 48.00 | 56.00 | 64.00 |
| SUnreclaim slab + 内核动态页 | 88.00 | 112.00 | 112.00 |
| 用户态常驻 anon | 44.00 | 56.00 | 64.00 |
| conntrack（A 400k/B 512k/C 512k） | 146.48 | 187.50 | 187.50 |
| nft/banIP/ACL（2M/4M/6M） | 108.00 | 200.00 | 300.00 |
| 软件流表（256k/512k/1M） | 48.83 | 97.66 | 190.73 |
| socket/代理缓冲 | 40.00 | 64.00 | 80.00 |
| pcap 取证环 | 96.00 | 192.00 | 409.26 |
| 遥测/日志 host 环 | 24.00 | 32.00 | 48.00 |
| AOT/热表/DNS | 32.00 | 40.00 | 48.00 |
| 真实 page cache（Cached−Shmem−Dirty−Writeback，≤F） | **256.00** | **256.00** | **256.00** |
| MemFree | 882.60 | 520.75 | 54.42 |
| **合计** | **2,048.00** | **2,048.00** | **2,048.00** |

- **page cache 上限不是配额**：XR1710G 唯一大容量持久存储是 512 MiB SPI-NAND，UBI 约 439 MiB；真实 page cache 只能来自可读文件，记实测可读文件总字节为 F，目标 `min(F, 256)`。当前树根文件系统约 29 MiB，若没有新增只读语料，实际缓存远低于 256 MiB；**差额只能回到 MemFree，不得写 NAND/tmpfs 充数**。
- **A 档（clean/无 AI）**：保留 882.60 MiB MemFree 余量；不追求 97% 物理占用。理由：清洁档没有真实大缓存来源，压低 free 只会制造假利用率或 OOM 风险。
- **B 档（大表/压测）**：page cache 仍受 F 上限；大表与环是主要有效工作集，MemFree 520.75 MiB；适合混合/压力测试。
- **C 档（取证/拉满，opt-in 短窗）**：仅当①实测 F≥256 MiB 且②409.26 MiB pcap 环有真实取证消费者（持续排空、可收缩）时启用；物理占用 97.0%，MemAvailable≈350 MiB；否则保持 A/B，不启用 C。
- `MemTotal` 实测 X 与估算不同时，差值全部从/向 `page cache` 与 `MemFree` 平移；验收报告同时写 X、F 和实际值。

### 5.4 内存门禁

| 指标 | A | B | C | 测法 |
|---|---:|---:|---:|---|
| `MemFree` | 不设上限（规划 882.60） | 不设上限（规划 520.75） | ≤54.42 | 1 Hz 采样；仅 C 以 3% × MemTotal 为硬顶 |
| 真实 page cache | min(F,256)，驻留≥95% | min(F,256)，驻留≥95% | min(F,256)，驻留≥95% | `Cached−Shmem−Dirty−Writeback` + `mincore`；F 为实测可读文件字节 |
| Shmem（tmpfs） | ≤32 | ≤32 | ≤32 | `/proc/meminfo`；不得计入 page cache |
| MemAvailable | ≥300，目标≥1,150 | ≥300，目标≥800 | ≥300，目标≥350 | `/proc/meminfo`；自算 `A'` 对照 |
| 物理占用率 | 仅报告（估算 51.3%） | 仅报告（估算 71.3%） | ≥97.0% | `(MemTotal−MemFree)/MemTotal`；A/B 不以 97% 为门禁 |
| OOM / direct reclaim / allocstall | 0 / 0 / 0 | 同左 | 同左 | `vmstat`、`oom_kill`、`pgsteal_direct`、`allocstall_*` |
| kswapd | `pgscan_kswapd`<50 MiB/min 且无连续 5 min 增长 | 同左 | 短时≤60 s | `/proc/vmstat` |
| swap/zram | 无 swap 设备；ZRAM/ZSWAP 未编译 | 同左 | 同左 | `.config`、`swapon -s` |
| B1/B3 回归 | 吞吐≥基线−2%、p99≤+5% | 同左 | 仅取证窗口 | HIL |

**证明“真被用”**：
1. `/proc/slabinfo` 的 `nf_conntrack`/`nft_trans`/kmalloc 活跃对象数×objsize 与预算行误差≤10%；
2. pcap 环看 `/proc/net/packet`/tpacket 状态与 `tp_status`；遥测环看 tail/有效记录；
3. page cache 用 `mincore` 驻留位图与 `vmtouch`；反例检查：把 page cache 目标从 min(F,256) 降 64 MiB，若 `MemFree` 没有近似上升 64 MiB，则目标部分属于账面填充，须如实扣减；
4. no-map 区有效字节：预写魔数、运行 60 s、读回，低于 10% 视为无效占用。

### 5.5 回收裁决

| 项 | 裁决 | 可回收 | 前置 |
|---|---|---:|---|
| 1 MiB 原 AI Arena | 立即改 DP_Arena | 0 | 1 MiB 在 `npu_binary` 内；不拆 DTS；加栈断言 |
| 64 MiB N6 `npu_page` | 取消，不新增 | 0（避免损失 64） | 无 64 MiB 消费者；若未来重启，上限 16 MiB，且有效字节/预留≥10%/60 s |
| `npu_binary` 10→3 MiB | P2 实测后做 | 7 | MIB10 在 +2 MiB 仍位于 3 MiB 窗口内，无需重定向；证明固件不用 `0x84300000–0x849FFFFF` 并核对 stock 契约；回滚 DTB |
| `npu_binary` 10→2 MiB | 不纳入 v3 | （激进 8） | 追加证明；不作为基线 |
| `npu_dma` 12 MiB | 保持；复核后最多 8 MiB | ≤4 | 驱动把它绑定为 NPU coherent 池；测 gen_pool 实际用量；不照抄“mt76 占 10.7 MiB” |
| qdma0+qdma1 48 MiB | 保持；压测后可缩 | ≤16 | 驱动按池大小反推 descriptor 数；需丢包/水位压测 |
| ramoops/ATF | 不动 | 0 | 休眠/现场调试与启动链 |

**上限**：立即回收 0 MiB；所有实测通过后理论上可回收 27 MiB（npu_binary 7 + npu_dma 4 + qdma 16），不进入 A/B/C 基线；验证未过不计。**不把 64 MiB N6 说成“省下 64 MiB”**——它本来就没有被 v3 预留，正确说法是“避免锁定 64 MiB”。

---

## 6. 资源总账：AI 去掉后谁在干活

| 资源 | v2 原计划 | v3 去向 | 说明 |
|---|---|---|---|
| NPU Hart6 80 M cycles/s | AI 弹性片 ≤10% | DP 预算硬上限 80 M/s、初期≤3 M/s@1 Mpps | 不虚构“已省 80 M”；当前 AI 未实现；DP 按消费启用 |
| NPU 1 MiB Arena | A/B 权重+结果 | DP_Arena：采样/事件/状态/重组/聚合 | 仍属 NPU no-map，不增加 Linux 可用内存 |
| MIB30 | AI 门铃/状态 | DP 命令字 | 状态在 DP_HDR；MIB5/6 不动 |
| N6 64 MiB | P2 可选 | 取消 | 64 MiB 留给 host page cache/DMA 页 |
| NPU 8 MiB 尾窗 | 模型/扩展待测 | P2 可选缩到 3 MiB（7 MiB）；v3 不依赖 | 3 MiB 窗口包含 MIB10；2 MiB 档才需重定向；未证不写回收 |
| CPU 常驻 0.002–0.005 CPU-s/s | AI 网关 | 0（不新增） | 占 v2 clean 余量 25–63% |
| CPU 1B 夜间 100–512 CPU-s/次 | 本地 LLM | 删除 | 相当于 clean 3.5–17.8 h 的全部 CPU 余量 |
| Linux 内存 300 MiB | 网关/RAG/缓存/embedding | 191 确定性消费者 + 109 真实 page cache | 见 §5.2 |
| Linux 内存 950 MiB | 1B 夜间独占 | 不存在于默认档 | 不把 anon 常驻当“2 GB 拉满” |
| B8/B9 | 本地/云端 AI 验收 | B8 去 AI 断言；B9 CPU 控制面 | 语义重写，防误读 |
| 新增 B11 | — | NPU DP 有效利用/无 busywork | 见 §7 |

---

## 7. 路线图

| 阶段 | 周期 | 核心目标 | 退出条件 |
|---|---|---|---|
| **P0 去 AI 与真值** | 1–2 周 | 冻结去 AI 基线；测 MemTotal/逐核/IRQ；DP v1（时基/采样/事件）；主机批处理 A/B；`ASSERT` 栈边界 | 镜像无 AI 产物；D2/D3/D4/D6 通过；DP_Arena 不越界；c_base/c_dp 可复现；无 WDT/SRAM 泄漏 |
| **P1 ZC0 与控制面** | 3–5 周 | B0–B7 保持；DP WQ/重组/自源/AOT/隧道批处理；cgroup 四分账；大表与 page cache 预热；A/B/C 档门禁 | B0 c_dp≤0.05、ZC0、idle≥99.8%；B8/B9/B11-P1（D0–D7、D9、D12）通过；`MemTotal` 定案；无 OOM/direct reclaim |
| **P2 扩展与回收** | 6–8 周 | 条件启用 QUIC/聚合/老化；airtime（字段可解）；npu_binary 3 MiB 缩容验证；npu_dma/qdma 复核 | 每个服务有消费者；B11-P2（D8、D10、D11）通过；回收项有效字节≥10%；不阻塞 P1 |
| **P3 长稳与交付** | 8–10 周 | 72 h soak；温度/功耗/长稳；故障注入；运行手册与回滚脚本 | 72 h 0 WDT/SRAM 泄漏；DP 全开仍满足 S0/S1；所有新增开关可 1 tick/1 s 内关闭 |

**P0 立即开跑**：
1. 去 AI 断言与 `link.ld` 加 `__stack7/__image_end <= 0x84040000`；
2. `/proc/meminfo`、`/proc/iomem`、`/proc/uptime` 定案；记录实测 MemTotal；
3. 测 H2/H5 占用、H1/H2 采样摊薄、H3 批处理收益；
4. 建 cgroup 四分账并采 `U_cp`、逐核 busy、IRQ/softirq；
5. 用只读语料预热 page cache，跑 A 档预算与反例检查。

---

## 8. 验收矩阵（B0–B11）

> B0–B7 保持 v2 的数据面/线速/Wi-Fi/尾延迟/隧道/eMLSR/稳定性/安全门禁；其中所有“AI 开/关不退化”改为“DP 开/关不退化”。B8/B9 重定义，B10 沿用内存、按本文件口径修正，新增 B11。

| 编号 | 场景 | 核心度量 | 通过门槛 |
|---|---|---|---|
| **B0 ZC0/1e5×** | 64B/NAT/隧道/AQM；256B/1518B；低 churn；FOE≥99.9% | c_base、c_dp、c_total、CPU idle、IRQ/s、唤醒/包 | 同机 c_base≥5,000 时 c_dp≤0.05；256B+ACL/L4S 允许≤0.10；clean idle≥99.8%；IRQ≤100/s；唤醒≤1/10⁵；c_total 如实报告（5 Mpps≈1.30，64B 线速≈0.47）；72 h |
| **B1 线速** | 双 10G 1518B/64B | 吞吐、pps、丢包、ARM 占用 | 1518B 10G；64B 目标 PPE 直通 14.88 Mpps（硬件/PHY 封顶如实记录）；ARM 不因数据面增加 |
| **B2 Wi-Fi 7** | EHT160+EHT320 MLO | 吞吐、RRO 丢包、TX Done 延迟 | 吞吐≥闭源基线；RRO 丢包下降≥50%；无新 MLO 挂死 |
| **B3 尾延迟** | 快/慢 STA + 游戏 UDP | p50/p99/p99.9、丢包 | p99 较闭源下降≥50%（目标<35 ms），丢包<1.5%；DP 开启不退化 |
| **B4 流与隧道** | 10 万流新建 + PPPoE/DS-Lite/MAP-T/6in4 | 建流速率、Mailbox 延迟、FOE 命中、CPU | 无抖动；隧道软中断 CPU 下降≥80%；异常不丢包；c_flow 与 F 分开报告 |
| **B5 eMLSR** | 高频漫游/休眠 24 h | 永久卡死、恢复时间 | 0 次永久卡死；<1 s 自动恢复；DP 开/关不退化 |
| **B6 稳定性** | 72 h + Hart6/Hart5 stall 注入 | WDT、SRAM 泄漏、恢复时间、事件丢失 | SRAM 零泄漏；Hart6 BYPASS 成功；host reload<2 s；DP 停用不丢转发 |
| **B7 安全/代理** | 当前树：dae + WG + FastTable ACL；外部 SOE 分支：IPsec | 吞吐、ARM 占用、p99、丢包 | 直连 PPE 直通；当前树先验 ACL/代理/WG；SOE IPsec 多 Gbps、ARM<5% 作为外部依赖单独验收；WG 加密如实归 A53；被代理流单独报告 ZC0 例外 |
| **B8 去 AI** | 镜像/源码/配置/运行态扫描 | AI 专属符号/包/进程/端口/配置/API 数量 | 全部为 0；`DP_Arena`/`DPR3` 为白名单；MIB30 仅 DP 语义；无模型/权重文件；无 `xr-ai-gw`/RAG/LLM/M4；重启不生成 AI 产物；AOT/规则/ACL 仍工作 |
| **B9 CPU 控制面** | clean/混合/压力三档 + 逐核/IRQ/调度 | U_cp、U_cp^eff、未归因忙时、逐核、调度 p99、软/硬中断、频率、温度 | clean≤0.008；混合≤0.40；压力≤1.60；未归因忙时≤0.002/0.03/0.12；峰值余量≥60%；100% busy 判失败；1.35 GHz 四核基线，1.4 只单核；不重排 IRQ |
| **B10 内存** | A/B/C 三档；page cache 预热；稳态窗口 + 专项 OOM 演练（单独判定） | MemTotal、MemFree、真实 page cache、MemAvailable、OOM/direct/kswapd/allocstall、swap | 见 §5.4；三档合计 2,048；page cache=min(F,256) 且驻留≥95%；A/B 不以 97% 为门禁；C 物理占用≥97%、MemFree≤54.42、MemAvailable≥350；稳态 OOM/direct reclaim=0；演练单独记录首杀对象/恢复；无 swap/zram；B1/B3 回归 |
| **B11 NPU DP** | P1 子集 D0–D7、D9、D12；P2 扩展 D8、D10、D11 | U_eff、U_dp、M_bypass、D_deg、消费率、功耗/温度 | AI=0；H6 DP≤10%；初期≤3 M/s@1 Mpps；S0≤90%、S1≤80%；H2 每帧≤5 cycles；H1≤2.5 c/pkt；采样 lost<1%；事件 lost=0@1k/s；同吞吐功耗≤基线+0.5 W、温度≤基线+2 ℃；72 h；任何无消费者服务自动停 |

> **B0 口径不变**：1e5× 只对 `c_dp`；整机 `c_total` 用 4 核合计 H_total≈6.25 M；不得把建流、housekeeping、DP 采样或管理面塞进 c_dp 后宣称 1e5×。

**B11 的 D0–D12 子实验**（P1：D0–D7、D9、D12；P2：D8、D10、D11）：

| 编号 | 子实验 | 通过要点 |
|---|---|---|
| D0 | 去 AI 审计 | AI 符号 0；DP_Arena 布局 1 MiB；无模型/权重/端口 |
| D1 | B0/B1 基线 | c_base/c_dp 可复现；H2/H5 占用可测；FOE 开关 2×2 归因 |
| D2 | 采样环 | 2,000 rec/s、lost<1%、H1≤2.5 c/pkt、字段比对≥99.9% |
| D3 | 统一时基 | 60 s 漂移<1 ms/min；跨回绕排序 0 错 |
| D4 | 事件/阈值告警 | event_lost=0@1k/s；Q8≤10/s；告警≤1 拍 |
| D5 | 队列水位闭环 | p99 −10%；额外丢包 0；H2≤5 cycles/帧；失败回固定阈值 |
| D6 | 主机批处理 | 同丢包 pps +30% 或 −100 cycles/帧；回读 0 错 |
| D7 | 多流重组/隧道批处理 | 64/64 重组、0 乱序；隧道 cycles/帧 −25%；包数守恒 |
| D8 | airtime 计量（P2） | 字段 100% 可解；与 host `iw` 对账；p99 不退化 |
| D9 | 72 h soak | 0 WDT/SRAM 泄漏；DP 指标全过；无消费者服务自动停 |
| D10 | QUIC 可见状态（P2） | DCID 解析 100%；H5 退化即停 |
| D11 | 遥测聚合/老化（P2） | CRC 全过、关键事件不丢；命中率不降 |
| D12 | 自源探测/AOT 策略（P1） | 自源帧双口抓包；AOT 影子 24 h；超时回 ARM 不丢包 |

**验收工具前提**：当前镜像 `perf`、`iperf3` 为 `=m`，`conntrack`、`tcpdump`、`stress-ng` 未选，`vmtouch`、`rt-tests` 无包。B0/B9/B10 与 D0–D12 的测量由**测试镜像加包或主机侧采集**完成（`/proc`、`mincore`、包计数、`perf`/主机侧采集等）；生产镜像不因此增加常驻工具。B7 的 SOE IPsec 门禁需外部 SOE 分支/驱动，当前树无该实现；B7 拆为“当前树可测的 ACL/代理/WG 部分”和“外部 SOE 分支的 IPsec 部分”，前者先验收、后者单独挂外部依赖。**稳态窗口 OOM=0；专项 OOM 演练单独判定首杀对象与恢复，不计入稳态门槛。**

---

## 9. 风险、边界与回滚

| 风险/未知 | 影响 | 处置/回滚 |
|---|---|---|
| 为“利用率”重新引入 AI 或忙等 | 资源被无消费者占用，尾延迟/攻击面上升 | B8/B11 是硬门禁；任何新 AI 另立门，不进 v3；100% busy 判失败 |
| H1/H2 采样推高 S0 | 吞吐/尾延迟下降 | 采样只在批边界；H2 每帧≤5 cycles；H1≤2.5 c/pkt；超限自动 `SAMPLE_EN=0` |
| H6 BYPASS 时 DP 运行中 | 采样/告警中断 | chunk≤4k；park 时清 `DP_RUNNING`；原始 TLM 不动；DP 可全局关闭 |
| DP_Arena 越界/覆盖栈/AOT | 启动失败或数据损坏 | 增加 `__stack7/__image_end <= 0x84040000` 断言；magic/CRC/gen 校验；失败整块禁用；RAM-only 回滚 |
| MIB30 语义未验证 | DP 命令不生效 | 先做寄存器语义扫描；失败回现有 mailbox q6/func6；MIB30 回归保留 |
| 缩 `npu_binary` 导致 MIB10 指向 Linux 页 | 固件踩内存 | 10 MiB 保持；3 MiB 档 MIB10 仍在窗口内，先做魔数回读+72 h 满载；2 MiB 档需重定向且不纳入 v3 |
| MemTotal 估算与实测不符 | 预算/门禁偏移 | 以 `/proc/meminfo` 实测 X 为准，只平移 page cache；报告禁用 1,866 分母 |
| page cache“账面拉满” | 假利用率、OOM | 真实 page cache 公式 + mincore/vmtouch；tmpfs 不计；反例检查；禁止 drop_caches 充数 |
| 大表/环压力导致 direct reclaim | 丢流/尾延迟 | 先降 pcap 环，再降 conntrack/nft/流表；A/B/C 降档；无 swap/ZRAM |
| CPU 隔离/RPS 误用 | IRQ 无 helper、慢路径 IPI | 不隔离四核；RPS/RFS 默认关；仅按 B0m 证据调整 |
| PSI/CPU_IDLE 未编译 | 指标采不到 | 用 allocstall/ksoftirqd/backlog/调度 p99；PSI 重编需 A/B，不作为前置 |
| `npu_dma` 占用归因不明 | 错误缩容 | 读 gen_pool/魔数复核；未证不缩；不照抄 10.7 MiB 结论 |
| 页缓存语料/日志工作集不足 | 2 GB“拉满”失真 | 目标只取 `min(F,256)`；F 为 UBI 实测可读文件；不足部分回 MemFree；C 需 F≥256 且 pcap 环有真实消费者，否则不启用 |

**回滚原则**：所有 DTS/固件改动走 RAM-only + 原 DTB/镜像备份；DP 服务按位可关；cgroup/表/缓存参数用配置快照与脚本回滚；每次改动前记录 A/B/C 档全字段基线。

**仍待 HIL 实测（不写进承诺）**：MemTotal 实际值；H2/H5 真实占用；H1/H2 采样摊薄；H3 批处理收益；MIB30 语义；H1/H2/H5 采样与尾延迟；DP_Arena 可读写/缓存一致性；`npu_binary` 3 MiB 窗口与 stock MIB10 契约；`npu_dma`/qdma 实际用量；PSI/CPU_IDLE 可选重编；page cache 真实工作集；DP 服务 72 h 稳定性。

---

## 10. 结论

v3 的取舍很直接：**设备端 AI 不是被“降低优先级”，而是被移出产品**。当前固件、Linux 镜像和配置里本来就没有 AI 实现，因此不需要假装“删除了一个正在运行的系统”；真正要做的，是把 v2 里的 AI 设计预算、1 MiB Arena、MIB30、Hart6 弹性片、B8/B9 验收和主机侧 300 MiB/950 MiB 预算全部清掉，并用构建断言和行为门禁防止回潮。

清掉之后，资源按三条纪律使用：

1. **NPU**：S0/S1 不因“提高利用率”增加每帧负担；H2 仍守住 90% 上限。原 AI 预算转为 H6 上的确定性 DP 服务，1 MiB 改为 DP_Arena，MIB30 改为 DP 命令字，64 MiB N6 不锁定。DP 以采样、时基、事件、主机批处理为先，消费量决定实际占用，不做无消费者轮询。
2. **CPU**：四核保留调度，不做 isolcpus；AI 网关/LLM/RAG/M4 退出后，CPU 承接 nft/conntrack、banIP/大表、路由、WireGuard/TLS、DNS/DHCP、观测归档与策略编译。clean 档高 idle 是成绩；混合档目标为集群非 idle 10%、压力档 40% 且留 60% 余量；100% busy 判失败。
3. **内存**：以实测 MemTotal 为分母，A/B/C 三档严格 2,048 MiB；300 MiB AI 预算转为 191 MiB 确定性消费者 + 109 MiB 真实 page cache；400k conntrack、2M nft、256k 流表、96 MiB 取证环进入工作集。**A/B 不追求 97%，保留 882.60/520.75 MiB 余量；只有 C（opt-in）在 F≥256 MiB 且有真实 409.26 MiB pcap 消费者时达到约 97%**。不靠 tmpfs、swap 或空闲数字冒充“拉满”；N6 的 64 MiB 继续归 Linux。

**成功标准**：AI 清零；ZC0/`c_dp` 不变；NPU DP 有消费者且 S0 不退化；CPU 只做高价值控制面；2 GB 工作集可证明、可回滚、无 OOM/direct reclaim；任何“利用率提升”都能对应到一个服务、一个消费者和一个门禁。

---

## 附录 A：v2 → v3 裁决索引

| 编号 | v2 内容 | v3 裁决 |
|---:|---|---|
| A1 | §7 本地 AI（NPU A/B/C、MVP-1/2/3、1B 夜间档、RAG/embedding） | 全删；0 保留；A53 不再承担本地 AI 角色 |
| A2 | §8 云端 AI（xr-ai-gw、Tier0–3、M1–M4、I1–I14 中 AI 条款） | 全删；保留确定性配置 `plan→diff→审批→apply→rollback`；不新增出站 AI 通道 |
| A3 | §6.4 Hart6 AI 弹性片 | 删除；H6 改为遥测+AOT+DP；DP≤10% Hart6、初期≤3 M/s@1 Mpps |
| A4 | §6.5 1 MiB A/B AI Arena | 改 DP_Arena；不还给 Linux；加 `__stack7/__image_end<=0x84040000` 断言 |
| A5 | §6.6 MIB30 AI doorbell | 改 DP 命令字；MIB5/6 AOT 不动；MIB7/8/9 空置 |
| A6 | N6 64 MiB `npu_page` | 取消；不新增；64 MiB 留给 host；若重启上限 16 MiB |
| A7 | §9.2 B8/B9 | B8=去 AI 断言；B9=CPU 控制面；新增 B11=NPU DP |
| A8 | MemTotal≈1,866 | 修正为≈1,814（强推算；实测 X）；1,866 只是 2048−182.09 |
| A9 | page cache≥933（Cached） | 改为真实 page cache（Cached−Shmem−Dirty−Writeback），上限 `min(F,256)`；UBI 439 MiB、rootfs≈29 MiB，当前目标不可达；F 不足回 MemFree |
| A10 | PSI avg10<1% | 当前未编译；用 allocstall/pgsteal_direct/kswapd/ksoftirqd/softnet 替代 |
| A11 | conntrack 默认 262k | 内核默认 65,536；400k/512k 必须显式配置并计内存 |
| A12 | AI 验收/指标 | 删除；B0–B7 保持；B10 按本文件重算；B11 校验 NPU 有效利用 |
| A13 | v2 的 AOT/遥测/ACL/L4S/eMLSR | 保留且与 AI 解耦；AOT 不是 AI |

## 附录 B：证据与子报告

v3 的四份增量报告（保留在 `docs/npu-moonshot/refactor-v2/reports/`）：

- `v3-ai-prune.md`：AI 价值复核、0 保留裁决、8 层删除清单、回收账本。
- `v3-npu-realloc.md`：Hart/表/DRAM 预算、DP 服务、DP_Arena、MIB30、N6 裁决、D0–D12。
- `v3-cpu-util.md`：去 AI CPU 回收、4 核调度、cgroup、U_cp 三档门禁、频率/热。
- `v3-memory-max.md`：no-map 逐项、MemTotal 修正、三档 2048 预算、验证矩阵与 M1–M10。

**v2 保留**：`docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md` 及 `reports/r1…r5`、`r1b…r5b`、`handoff-b-plan-with-a-ideas.md`。v3 不修改这些文件，便于审计追溯。硬件事实以 v2 已核实部分与 v3 修正表为准；AI/利用率/内存口径以本文件为准。
