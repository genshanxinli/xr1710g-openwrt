# R5b · 2 GB DRAM + 1.35 GHz A53 条件下的云端 AI 设备端调研（R5 追加报告）

- 报告编号：R5b（R5 追加；R5 原文保持原样，本报告只新增本文件）
- 追加硬性条件：主控 4×Cortex-A53，**默认最高 1.35 GHz**（stock 固件 1.2 GHz；1.4 GHz 仅单核/应力测试后）；**DRAM 2 GB**
- 上游依据：`r5-cloud-ai.md`（本报告在其基础上增量修订）、`r3-extreme.md` EV1/EV2/EV4/EV6/EV7、`r4-local-ai.md` §1.5/§4.4、`phase2-3-whitepaper-master-spec.md`、`target/linux/airoha/dts/an7581.dtsi`、`image/an7581.mk`
- 结论边界：仍按 R5 的定义——XR1710G 是云端大模型的**设备侧网关 / 代理 / 执行器**；本报告只讨论「多出的 2 GB 与 +150 MHz 能做什么、会破坏什么」。

> **证据等级**：`【已核实】` 本仓库源码/DTS/实机日志可验证；`【强推算】` 由已核实参数外推并写明换算；`【待实测】` 必须在 XR1710G 实机/HIL 测量；`【推测】` 外部经验或行业口径。

---

## 0. 五条新增结论（TL;DR）

1. **8–12 MB RSS 确实偏保守**：2 GB 设备上 `xr-ai-gw` 的 Tier 1 常驻基线应设 **28–48 MB**，opt-in 的索引/缓存/本地嵌入总上限 **512–768 MB**（P1 512M、M4/P3 768M），1B 级本地模型 **0.9–1.1 GB 只允许 exclusive 夜间批处理**且出厂默认关。常量级目标从「极简」改为「可控」，但**热路径隔离原则不变**：守护进程常驻任何时候 ≤ 64 MB、不注册 Netfilter/XDP 钩子、不逐包处理。
2. **1B 模型在这颗 A53 上约 1–2 tok/s**：Pi 4（A53 1.5 GHz）跑 Gemma3-1B Q4_K_M 实测 3.56–3.67 tok/s、Pi 5（A76 2.4 GHz）4–12 tok/s【已核实/外部】，按 A53@1.35 GHz 约 0.2× Pi5 折算【强推算】。生成 128 token 需 64–128 s、4 核接近满载，**交互不可用，只能做夜间/低载批处理**，且与「CPU 0」目标只在「明确 opt-in + cgroup 限幅 + 自动停」前提下相容。
3. **本地 embedding 可行且值得做**：all-MiniLM-L6-v2 int8、4 线程在 Pi 5 上 batch=1 的 p50 为 **14.28 ms**、最高 74 windows/s【已核实/外部】，折算 A53@1.35 GHz 约 **50–80 ms/128-token 窗口**【强推算】。10k 分块全量建索引 ≈ 10 分钟 4 核；在 25% cgroup 配额下 ≈ 40 分钟，**必须构建期预计算 + 增量更新**，不可以在开机或事件里现场全量重建。
4. **tmpfs 就是 RAM，但 page cache 可以「拉满」**：把 RAG 索引/长期日志放 `/tmp` 会变成不可回收的 shmem（无 swap 时等于钉死），而只读语料/索引/模型的**文件页**可以吃满 1 GB 级 page cache 并在压力下自动回收。正确口径是 **MemFree 低（80–200 MB）、MemAvailable 高（≥600 MB）、page cache 900–1200 MB**；AI 匿名内存 ≤ 256 MB、tmpfs ≤ 32 MB（§4.5）。否则先坏的是 mt76/NPU 的内存与 `npu-dma` 余量（2 GiB 板还有 NPU alias 窗口约束，见 §1.2）。
5. **2 GB 的真正增量价值是多租户与 LAN 边缘代理（新增 M4）**：路由器作为局域网设备的统一 OpenAI-compatible 入口，比「给自己加一个聊天框」价值高一个量级；但共享响应缓存/前缀缓存/配额必须**按租户隔离**，否则一次缓存命中就是跨租户数据泄露。

---

## 1. 硬件基线校准（相对 R5 的变化）

### 1.1 基线表

| 项 | 值 | 等级 | 依据 |
|---|---|---|---|
| ARM 集群 | 4× Cortex-A53，aarch64 | 【已核实】 | `an7581.dtsi:101-156` |
| ARM 频率 | 默认最高 **1.35 GHz**（stock 1.2；1.4 仅单核/应力测试后） | 【lead 条件】+【强证据】 | 本任务硬性条件；OPP 表 500 MHz–1.4 GHz（`an7581.dtsi:178-280`）、r3 EV2 |
| ARM 算力 | 4×1.35×2.3 DMIPS/MHz ≈ **12.4k DMIPS**（全核持续受热约束） | 【强推算】 | A53 2.3 DMIPS/MHz 公开口径 |
| DRAM | **2 GiB DDR4-2666**（ESMT M16U8G16512A） | 【强证据】→【待实测】 | r3 EV4（上游 PR #22397 规格表）；本地 DTS 无 memory 节点 |
| DRAM 带宽 | 理论 21.3 GB/s（64-bit）/ 10.7 GB/s（32-bit）；A53 集群可达 **2–5 GB/s** | 【推测/待实测】 | DDR4-2666 口径；实际位宽与效率未测 |
| NPU | 8× RV32IMAC @ **800 MHz**（实机 PLL 读数） | 【强证据】 | r3 EV6；R5 用 500 MHz 属保守 |
| NPU 可见 DRAM | 仅 `0x80000000–0xBFFFFFFF`；2 GiB 板高位地址**别名**进低 1 GiB | 【已核实】 | `an7581.dtsi:62`、r1 Z8 |
| NPU 片上 | Buffer SRAM 余 4,512 B；Data SRAM 近满；AOT 4×32 KiB + 8 KiB scratch；Hart 6 唯一 BYPASS 候选 | 【已核实】 | r3 EV7、r4 §1.1/§4.4 |
| 加密 | NPU 无 AES/SHA/NEON；A53 的 Crypto Extension 为**可选授权**（本 SoC 是否有需实测）；板上有 EIP-93（`crypto@1fb70000` 已 okay，`kmod-crypto-hw-eip93` 在设备包） | 【已核实/待实测】 | ARM 文档；`an7581-gemtek_xr1710g-ubi.dts`；`an7581.mk` |
| 存储 | 无 eMMC（DTS 断言 `EN7581_EMMC_RST`、`USB_HOST_P0_RST`）；overlay 受 `IMAGE_SIZE 32612k` 约束 | 【已核实/待实测】 | `an7581-gemtek_xr1710g-ubi.dts`、`image/an7581.mk` |
| 热 | 板载风扇 + nct7802 + `airoha-fan-monitor`；全核 1.35 GHz 持续会触发热降频 | 【已核实机制】 | `luci-app-airoha-fancontrol`、`package/utils/airoha-fan-monitor` |

### 1.2 对 AI 服务的三条硬约束

- **`npu-dma ≥ 12 MiB` 且必须落在 NPU 可见窗口**（HL-04）：AI 服务增加的是**普通 DRAM 占用**，不得改动 `reserved-memory`/`npu-dma` 位置与大小；2 GiB 板高位别名意味着 DMA 池若被挤到 `0xC0000000` 以上，NPU 版本号读回异常【已核实机制，需实机复现】。
- **片上 SRAM 已近满**：AI 的权重与索引一律只能放 DRAM（NPU 侧走 2 MiB 窗口或普通 DRAM 经主机搬运），片上只留 AOT 描述符与 scratch【已核实】。
- **加密仍在 ARM**：TLS 记录层与任何 AES/SHA 由 A53 执行（EIP-93 能否服务用户态 TLS 需 cryptodev/af_alg 验证）；NPU 不承担 TLS【已核实原理】。

---

## 2. 2 GB + 1.35 GHz 对 `xr-ai-gw` 的影响

### 2.1 8–12 MB RSS：偏保守，但不是「越大越好」

| 组件 | 常驻估算 | 说明 |
|---|---|---|
| 进程基线（musl + libubox/ubus + 线程栈） | 6–10 MB | 无 Python、无 Web 框架 |
| mbedTLS（含会话缓存） | 2–4 MB | 连接复用后握手状态可复用 |
| 上下文双缓冲（2×64 KB）+ 流式缓冲 | 0.2 MB | 峰值 128 KB |
| TLS/HTTP 缓冲（4×32 KB） | 0.2 MB | 单连接 |
| 审计缓冲 + 指标 | 0.5–1 MB | 批量 fsync |
| 本地检索（mmap 只读索引） | 8–96 MB | 计入「索引」预算，非常驻堆 |
| 分配器碎片/峰值余量 | 4–8 MB | 多并发/大 schema |
| **合计（Tier 1 无索引）** | **28–48 MB** | 建议目标 32 MB、硬上限 64 MB |
| **合计（含 96 MB 索引 + 32 MB 缓存）** | **160–190 MB** | 计入 opt-in 预算，独立 cgroup |

结论：R5 的 8–12 MB 适合「最小只读诊断」，但 2 GB 设备上没有必要为此牺牲检索与缓存能力；**基线调到 28–48 MB，索引/缓存另立预算**，并保持「事件驱动 + 无轮询 + 不进热路径」的隔离原则。

### 2.2 本地 RAG：语料、索引与放置

| 语料 | 原始大小 | 索引估算 | 放置建议 |
|---|---|---|---|
| 本仓库 docs / 驱动 errata / UCI schema | 8–15 MB 文本 | BM25 15–25 MB；向量（384-d int8）3–6 MB | 构建期产物，随固件（只读 squashfs），mmap |
| 配置快照与变更历史（30 天） | 5–20 MB | 10–30 MB | 构建期/每日增量，只读层 |
| 日志摘要 rollup（7 天） | 20–40 MB | 30–50 MB（只建近窗） | 运行时 tmpfs，**上限 32 MB** |
| 长期日志（30–90 天） | 150–450 MB | 不建全量索引 | 外部存储/只读归档，按需抽样 |
| 向量+图（10 万 chunk 上限） | — | int8 向量 38 MB + HNSW 图 ~25 MB | 总量控制 ≤ 96 MB |

- **混合检索**：BM25/FTS5 打底（零模型、可离线），向量仅对 top-32 候选重排；默认不在查询路径上跑 embedding（除非已启用本地嵌入且缓存未命中）。
- **索引构建时机**：全量在构建机/CI 完成并随包签名发布；设备端只做「新增日志窗口」的增量索引（≤ 32 MB，SCHED_IDLE）。
- **放置红线**：overlay 禁止写大文件（Flash 寿命 + `IMAGE_SIZE`）；`/tmp` 用 `memory.high` 限住；外部存储不可用时降级为 BM25-only。

### 2.3 提示/响应缓存与审计

- **响应缓存**：键 = `tenant + event_signature + prompt_version`，值 ≤ 4 KB，LRU 上限 **32 MB**（约 8k 条）；TTL 1 h；命中即省一次云端调用（R5 §6.3）。跨租户绝不共享键。
- **前缀缓存**：优先用供应商侧 prompt caching；设备端只缓存「系统提示 + 知识片段」的 token 化结果（≤ 8 MB）。
- **审计**：JSONL 追加 + 链式哈希，批量 fsync（≥ 5 条或 1 s），轮转 **8×4 MB = 32 MB**；放 tmpfs 或外部存储，掉电丢失可接受（关键审批另存 UCI 状态）。

### 2.4 并发

- Tier 1（本机 copilot）：并发 **2**，队列上限 8，单请求上下文 ≤ 32 KB、响应 ≤ 16 KB → 峰值 ~100 KB 缓冲。
- M4（LAN 边缘代理）：并发 **4**，队列上限 32，按租户配额排队；超出返回 429 + `Retry-After`。
- 任何时刻不允许「每个 LAN 客户端一条长连接常驻」；SSE 流式连接空闲超时 60 s 强制断开。

### 2.5 本地 embedding / reranker

| 能力 | 单次成本（A53@1.35） | 可行性 | 建议 |
|---|---|---|---|
| all-MiniLM-L6-v2 int8（128 token） | 50–80 ms（4 线程） | 可行 | 仅索引批处理与冷查询；查询命中缓存则 0 |
| 本地 reranker（6 层 cross-encoder，8 候选） | 0.8–1.6 s（8×100–200 ms） | 勉强 | 默认关；仅云端 embedding 开启且候选 > 8 时批处理 |
| 1B LLM（Q4_K_M，128 token 生成） | 64–128 s，4 核近满载 | 仅批处理 | exclusive 夜间模式，见 §2.6 |

- 本地嵌入模型常驻内存 **40–80 MB**（int8 权重 ~23 MB + ggml 运行时/arena）【强推算】；启用后索引增量成本下降，但**每查询多 50–80 ms CPU**，必须计入预算。
- 不建议在设备上跑 reranker 的交互路径：它把「云端一次 2 s」换成「本地 1 s + 云端 2 s」，收益为负。

### 2.6 1B 级本地小模型 fallback：三种形态

| 形态 | 内存 | 速度 | 对转发影响 | 结论 |
|---|---|---|---|---|
| A. 常驻交互式 1B | 0.9–1.1 GB | 1–2 tok/s | 4 核满载、p99 抖动、热降频 | **禁止出厂启用** |
| B. 夜间批处理（exclusive） | 同上 | 1–2 tok/s | 仅低载窗口，cgroup `memory.max=1400M`、`cpu.max=50%` | 可作为 Tier 3 可选项 |
| C. 不用 LLM，只做 NPU 微模型 + 模板 | 0 | µs | 无 | **默认**（R5 M2） |

- 形态 B 的用途仅限：离线日志摘要草稿、离线分类/打标、断网时的「摘要 + 建议」；输出必须过 schema 与本地 verifier，**不直接产生写操作**。
- 硬门槛：WAN 空闲 ≥ 10 min、SoC 温度 < 75 °C、`ksoftirqd` 占用 < 5%、无并发云端请求；任一不满足立即暂停并卸载模型（`llama-server` 进程退出，释放 page cache）。
- 速度外推依据：Pi 4（A53 1.5 GHz，4 GB）Gemma3-1B Q4_K_M 3.56–3.67 tok/s【已核实/外部】；Pi 5 4–12 tok/s【已核实/外部】；XR1710G 取 1–2 tok/s【强推算】。

### 2.7 会破坏「CPU 0 / 转发稳定性」的做法（明确禁止）

1. 常驻 1B/7B 对话模型，或把它挂到 LuCI 的「随时可用」入口。
2. 在 Netfilter/XDP/软中断上下文里发云端请求或做 RAG 检索。
3. 每包/每流触发一次模型调用（哪怕 NPU AOT 也不行，Hart 6 与遥测共享）。
4. 开机即全量重建向量索引（4 核满载 10–40 分钟，正好撞上启动与 Wi-Fi 建链）。
5. 把 512 MB 索引塞进 `/tmp`，或开启 swap/zram 来「缓解」内存压力（zram 压缩耗 CPU，swap 到 Flash 损寿命且 A53 上随机 I/O 抖动大）。
6. 用 `taskset` 把守护进程绑到处理网卡中断的核，或把 IRQ 全压到同一核。

---

## 3. 更广泛的工作清单与价值重排（20 项）

### 3.1 清单（★=2 GB 才真正成立；粗体=Top 5）

| # | 工作 | 价值 | 2 GB 依赖 | 落地 |
|---|---|---|---|---|
| 1 | **故障根因分析（dmesg + NDBG + hist + 客户端 + 历史）** | 9.5 | 中（历史/知识库增强） | 只读卡片 |
| 2 | **配置生成/校验/迁移（UCI/防火墙/无线）** | 8.5 | 低 | plan + 审批 |
| 3 | **安全事件分诊与封禁建议** | 8.5 | 低 | 建议/窄预授权 |
| 4 | **本地知识库问答（文档+配置+errata，离线）** | 8.0 | ★高 | 只读答案+引用 |
| 5 | **LAN 边缘推理代理 M4（OpenAI 兼容入口）** | 8.0 | ★高（并发/缓存/配额） | 网关 |
| 6 | 多日日志趋势与异常基线 ★ | 7.5 | ★高（rollup+索引） | 只读报告 |
| 7 | 升级/变更风险评估（历史故障增强） | 7.5 | 中 | 检查清单 |
| 8 | QoS/MLO 策略优化（AQM/L4S/eMLSR） | 7.5 | 低 | 建议+确认 |
| 9 | 多租户隔离与配额（家庭/企业） ★ | 7.0 | ★高 | 策略+审计 |
| 10 | 本地小模型离线摘要（1B batch） ★ | 6.5 | ★很高（0.9–1.1 GB） | 草稿，需复核 |
| 11 | 压测报告解读（B1–B7/TR-471） | 6.5 | 低 | 只读报告 |
| 12 | 模型/策略/提示缓存与离线快照 ★ | 6.5 | ★中（32–96 MB） | 本地 |
| 13 | Wi-Fi 覆盖与信道规划 | 6.0 | 低 | 建议+确认 |
| 14 | 访客/家长控制策略 | 6.0 | 低 | 需确认 |
| 15 | 网络自动化 agent（多步工具） | 6.0 | 中（上下文/历史） | 全程审批 |
| 16 | 支持包/工单分诊（脱敏包上传前预审） | 5.5 | 中 | 只读建议 |
| 17 | 故障回放（incident replay）★ | 5.5 | ★中（事件/日志留存） | 只读 |
| 18 | 补丁/PR 辅助审查 | 5.0 | 低 | 只读 |
| 19 | 云端→NPU 微模型闭环（M2） | 7.0（战略） | 低 | AOT 槽热替换 |
| 20 | 容量规划/终端趋势（周/月） | 5.5 | 中（历史） | 只读报告 |

### 3.2 Top 5 与理由

1. **根因分析**：2 GB 让「历史 + 知识库 + 当前快照」同时进上下文，Top-1 准确率的主要瓶颈从「上下文不够」变成「证据质量」；仍只读，风险最低。
2. **配置生成/校验/迁移**：写路径价值最高、频率低，适合与 M3 的「策略候选 + 自动回滚」合流；2 GB 不是必需，但本地 diff/快照更从容。
3. **安全分诊与封禁**：突发流量下最需要「解释 + TTL + 误报判断」，且有 banIP/FastTable 现成执行面；窄预授权 + 自动过期可控。
4. **本地知识库问答**：2 GB 第一次让「完全离线、可引用、可审计」的知识库在路由器上成立；它是 1/2/7 三个高价值任务的共同底座。
5. **M4 LAN 边缘代理**：把设备从「自我运维」升级为「全家/全公司的 AI 入口」，商业与体验价值最大；但它把并发、配额、租户隔离、密钥管理一次性全部引入，必须按 §6 R3 的边界实现。

超出 Top 5 的判断：多日日志趋势（#6）与 1B 本地摘要（#10）价值真实但风险/成本比差，放在 Top 5 之后；QoS/MLO（#8）依赖 Phase 2/3 固件能力，暂不排前。

### 3.3 M1/M2/M3 边界更新（新增 M4）

| 模式 | R5 定义 | 2 GB + 1.35 GHz 后的边界变化 |
|---|---|---|
| M1 云端推理 + 端代理 | 控制面 copilot，只读 | 上下文从 2–4K 提到 **≤ 32 KB（约 8K token）**；本地 RAG + 响应缓存 + **2 并发**；仍不进热路径 |
| **M4 LAN 边缘代理（新）** | — | 对 LAN 提供 OpenAI-compatible `/v1`；每设备 key + 租户 + 配额 + 审计；**4 并发**；只读工具仅本机、写工具不对 LAN 暴露 |
| M2 云训练 + 端小模型 | NPU 微型整数模型 | 增加「本地 embedding（背景索引）」与「1B 夜间 batch（exclusive）」两个子形态；NPU 仍只跑 ≤ Hart 6 预算（AI chunk ≤ 4K cycles、AOT 默认 8000） |
| M3 云产策略 + 本地执行 | 低频产策略，PPE/NPU 执行 | 不变；2 GB 让策略多版本/AB 快照与回放更从容，执行面与门禁不变 |

---

## 4. 预算重算（1.35 GHz / 2 GB）

### 4.1 CPU（opt-in 后不可能为 0）

| 阶段 | 典型 | 最坏 | 说明 |
|---|---|---|---|
| 空闲（1 Hz 采样 + 增量日志） | 0.2–0.5% 单核 | 1% | 事件驱动，无轮询 |
| TLS 握手 | 1–3 ms（复用/PSK） | 8–25 ms（全握手 + 软件 ECDHE） | 全握手禁止每次请求都做 |
| TLS 记录层（4 KB 入 / 16 KB 出） | 0.5–2 ms | 5 ms | 软件 AES-GCM；EIP-93 待实测 |
| JSON 编解码（2–4 KB） | 0.1–0.5 ms | 2 ms | 32 KB 上下文时 ×4 |
| 脱敏（64 KB 日志 + 字段 HMAC） | 8–25 ms | 40 ms | 正则为主；A53 SHA 扩展未确认 |
| 本地检索（BM25/FTS5，≤96 MB 索引） | 5–15 ms | 30 ms | 冷缓存更慢 |
| 查询 embedding（若启用） | 50–80 ms | 120 ms | 4 线程 |
| 流式解析 + schema + verifier | 2–6 ms | 12 ms | 响应 ≤ 16 KB |
| 审计落盘（批量） | 0.5–2 ms | 5 ms | 每 5 条或 1 s |
| **单次云端对话合计** | **20–60 ms** | **100–200 ms** | R5 的 0.1–0.3 s 是上界，1.35 GHz + 连接复用后典型值下调 |
| LAN 代理每请求（鉴权+脱敏+预算+转发+审计） | 5–15 ms | 30 ms | 不含等云 |
| 后台索引（10k chunk） | 10 min（4 核） | 40 min（25% 配额） | 只在低载窗口 |
| 1B batch（128 token 生成） | 64–128 s（4 核） | 180 s（热降频） | exclusive 模式 |

> 明确写死：**只要 Tier 1/M4 开启，CPU 就不为 0**；可承诺的是「空闲 ≤ 0.5% 单核、单事件 ≤ 0.2 s CPU、后台任务只在配额窗口内、关闭后 1 s 归零」。

### 4.2 内存分配（2 GiB）

| 分区 | 回收属性 | 目标 | 上限 | 备注 |
|---|---|---|---|---|
| kernel + OpenWrt base + 驱动（mt76/nft/ubus/logd） | 不可回收（anon/slab） | 300–500 MB | 600 MB | 同类 OpenWrt 2 GB 设备空闲 < 250 MB【外部】；Wi-Fi 7 + NPU 取更高 |
| `npu-dma` + QDMA 池 | 预留 | 12 MiB + 固定池 | 固定 | 禁改（HL-04） |
| `xr-ai-gw`（Tier 1 / M4） | 不可回收（anon） | 32–96 MB | 128 MB | §2.1；M4 另加连接缓冲 |
| 索引 mmap（只读文件） | **可回收（file）** | 96 MB | 128 MB | 放 squashfs/USB 文件，不落 tmpfs |
| 运行时近窗索引 | 不可回收（shmem） | 16 MB | 32 MB | 只建最近 7 天；tmpfs 总量硬限 32 MB |
| 语义/响应缓存 | 文件页可回收 + 8 MB 热 LRU | 16 MB | 32 MB | 租户隔离键；文件放 USB/overlay 之外的只读外挂 |
| 审计 / rollup | 文件页可回收（追加写） | 8 MB | 32 MB | 批量 fsync，避免每行落盘 |
| 本地 embedding 运行时（可选） | 不可回收（anon） | 60 MB | 80 MB | 与索引同开需重算预算 |
| 1B GGUF exclusive（可选） | 模型页可回收，KV/arena 不可回收 | 1.0 GB（0.77 GB 文件页 + 0.2–0.4 GB KV） | 1.1 GB | 仅夜间；同开时卸载索引与嵌入 |
| **page cache（语料/索引/模型/日志页）** | **可回收** | **900–1200 MB（目标吃满）** | 由内核按需回收 | 以 `MemAvailable ≥ 600 MB` 为保底，不以 `MemFree` 为准 |
| **AI 匿名内存合计（Tier 1 + M4）** | **不可回收** | **≤ 160 MB** | **256 MB** | `memory.high` 节流、`memory.max` 兜底 |

- Tier 1 steady：anon ≈ 100–160 MB、文件工作集 ≈ 112–160 MB、page cache 900–1200 MB、MemFree 80–200 MB、MemAvailable ≥ 600 MB —— 这是「拉满但不 OOM」的目标工作点。
- 1B exclusive：anon（KV/arena）0.2–0.4 GB + 模型文件页 0.77 GB（回收后 tok/s 明显下降，实际按 0.9–1.1 GB 有效占用估算）；**必须卸载索引/嵌入并设 `memory.max=1400M`**，只在维护窗口运行。

### 4.3 cgroup / SCHED_IDLE / 事件驱动 / 预算

- **cgroup v2**（内核 7.4 已支持，需 init 脚本自建）：`/sys/fs/cgroup/xr-ai.slice`
  `cpu.max = "25000 100000"`（单核 25% 平均上限）、`cpu.weight = 10`、`memory.high = 256M`、`memory.max = 512M`（Tier 1；exclusive 模式另设 1400M）、`pids.max = 32`、`io.max` 限 overlay/USB 写带宽。
- **调度**：索引/批处理 `chrt -i 0`（SCHED_IDLE）+ `nice 19` + `ionice -c3`；交互请求走普通优先级但仍在同一 cgroup 配额内。
- **CPU 亲和**：网卡/NPU IRQ 固定 CPU0–1；`xr-ai-gw` 固定 CPU3；`ksoftirqd` 不绑。避免与转发抢核。
- **事件驱动**：`epoll` 单线程事件循环 + 1 Hz 最低定时器；禁止 10 Hz 轮询 debugfs；SSE 流式背压（读慢即暂停上游）。
- **预算四件套**：请求数（Tier 1 20/h、M4 200/h 聚合）、token（150k/日）、CPU 时间（30 s/小时前台、索引 20 min/小时且 ≤25% 配额）、存储（索引 128 MB、审计 32 MB）。超限即排队或退回 429。
- **热保护**：SoC > 80 °C 暂停后台任务，< 70 °C 恢复；`airoha-fan-monitor` 已提供温度源。
- **自动降级**：网关自监控（`ksoftirqd` 占用、`pgsteal`、softnet backlog、B3 p99 探针），任一越阈值 → 先停索引、再降到 `LOCAL_ONLY`，并记入审计。

### 4.4 B0–B7 保护与验收门禁

| 基准 | 门禁（daemon 开 vs 关，A/B 各 3 次取中位） | 触发降级 |
|---|---|---|
| B1 双 10G 线速 | 吞吐 ≥ 99% 基线；ARM 总 CPU ≤ 基线 +0.3% | 连续 2 次不达标 → `LOCAL_ONLY` |
| B2 Wi-Fi 7 吞吐 | ≥ 99%；RRO 丢包不上升 | 同上 |
| B3 Bufferbloat p99 | +≤ 1 ms；丢包 +≤ 0.2% | 停索引 + 降并发 |
| B6 72 h 稳定性 | 零 WDT、零 OOM、零 net daemon 被杀 | 立即关闭 AI 服务并告警 |
| B7 代理混合负载 | 代理吞吐 ≥ 99%；p99 +≤ 2 ms | 降并发到 1 |

- 测试矩阵必须包含：`off`、`on-idle`、`on-turning`（一次云端对话）、`on-indexing`（后台索引）、`exclusive-1B` 五种状态；`exclusive-1B` 允许 B1/B3 退化，但**只允许在维护窗口**运行且默认不进验收。

### 4.5 把 2 GB 拉满：可回收利用、语义缓存与上限

**4.5.1 口径：拉满的是 page cache，不是 LLM 的匿名内存**

- 正确指标：`MemFree` 低（80–200 MB）+ `MemAvailable` 高（≥ 600 MB）+ page cache 900–1200 MB；`MemFree` 接近 0 不可怕，`MemAvailable` 逼近 300 MB 才危险【已核实原理：Linux 回收语义】。
- 三条红线：AI 匿名内存（anon + shmem + mlock）≤ 256 MB（Tier 1/M4）；tmpfs ≤ 32 MB；无 swap/zram、无 mlock 模型。
- 「把 2 GB 全塞给 LLM」的算术：1B Q4 权重 0.77 GB + KV 0.2–0.4 GB + base 0.6 GB ≈ 1.6–1.8 GB，只剩 < 300 MB 给 page cache/转发缓冲 → 必然 OOM 或 B3 崩，**列为反模式**（§4.5.8）。

**4.5.2 内存分层：可回收 vs 不可回收**

| 类别 | 组成 | 处理 |
|---|---|---|
| 可回收（file-backed clean） | 只读语料（squashfs）、索引文件 mmap、GGUF 模型 mmap、日志/缓存文件页 | 允许吃满 page cache；压力下内核自动回收，代价是查询/生成变慢 |
| 不可回收（anon/shmem） | 守护进程堆/栈、TLS 会话、embedding 运行时、tmpfs 页、mlock、slab、`npu-dma` | 全部进 cgroup 配额；tmpfs 硬限 32 MB |
| 半回收（dirty） | 追加写的审计/rollup、写入中的缓存文件 | 批量 fsync + `io.max` 限速，dirty 比例 ≤ 10% |

**4.5.3 五个内存 profile（从上电到 exclusive）**

| Profile | anon（不可回收） | 文件工作集（可回收） | tmpfs | cgroup `memory.max` | `MemAvailable` 保底 | page cache 目标 |
|---|---|---|---|---|---|---|
| P0 LOCAL_ONLY（只读诊断） | 40 MB | 32 MB | 8 MB | 128M | 900 MB | 1100 MB |
| P1 Tier 1 copilot（+索引/缓存） | 64 MB | 128 MB（索引 96 + 缓存 32） | 8 MB | 512M | 600 MB | 1000 MB |
| P2 M4 LAN 代理 | 96 MB | 160 MB | 16 MB | 768M | 500 MB | 900 MB |
| P3 Tier 1 + 本地嵌入 + 语义缓存 | 160 MB | 160 MB | 8 MB | 768M | 450 MB | 800 MB |
| P4 exclusive-1B（维护窗口） | 400 MB（KV/arena） | 1100 MB（模型 770 + 语料/日志页 330，索引已卸载） | 0 | 1400M | 300 MB | 模型页即 cache 主体，性能降级 |

- P1 是出厂默认的「拉满工作点」：base 0.5 + anon 0.06 + 文件 0.13 + page cache 1.0 + free 0.15 ≈ 1.84 GB，`MemAvailable` ≈ 0.6–0.8 GB。
- P4 只在维护窗口，允许 B1/B3 退化；`MemAvailable` 降到 300 MB 即自动退出（§4.5.6 L3）。

**4.5.4 语义缓存：把「重复问题」换成 page cache 与更少 token**

- 条目：`tenant + prompt_version + intent_embedding(int8 384-d ≈ 392 B) + response(≤4 KB) + ttl + evidence_hash`。
- 命中：同租户、cosine ≥ 0.92、template hash 相同、TTL ≤ 24 h；命中即跳过云端调用，回答标注「参考上次同类问题」。
- 容量：8k 条 ≈ 36 MB（32 MB 文件页 + 8 MB 热 LRU）→ 落在 page cache，不占 anon。
- 收益【强推算】：命中率 20–40% 时月 token 成本降 20–40%，单次省 20–60 ms CPU 与 0.1–2 s 墙钟；代价是未命中时多一次 50–80 ms 本地 embedding（仅 P3 开启）。
- 失效：配置/策略变更、`prompt_version` 升级 → epoch+1 全量失效；跨租户键禁止共享。
- 误命中防护：语义命中只作「参考」，写操作与高风险建议必须重新生成并过 verifier。

**4.5.5 拉高利用率的 6 个手段（按收益排序）**

1. **只读语料常驻**：300–600 MB 文档/errata/历史 rollup 放 squashfs，低载窗口顺序读一遍（readahead），让 page cache 自然吃满。
2. **索引 mmap**：查询只 touch top-k 页，冷页由内核回收；不把索引复制进堆。
3. **语义/响应缓存**：文件页 + 小 LRU，命中率高时几乎不新增 anon。
4. **审计/rollup**：追加写 + 批量 fsync + `io.max`，避免 dirty 页堆积触发回写风暴。
5. **模型 mmap（不 mlock）**：exclusive 模式用 `madvise(MADV_WILLNEED)` 预热；压力下先掉 tok/s 而不是 OOM。
6. **保持 page cache**：禁止 `echo 3 > drop_caches`（会同时打掉转发/文件缓冲）；需要回收时用 cgroup `memory.reclaim` 精确回收本组。

**4.5.6 压力降级阶梯（30 s 滑动窗口，自动执行并审计）**

| 级别 | 触发 | 自动动作 | 恢复条件 |
|---|---|---|---|
| L0 正常 | `MemAvailable ≥ 600 MB` 且 `pgsteal < 1 MB/s` | 无 | — |
| L1 轻压 | `MemAvailable < 600 MB` 或 `pgsteal ≥ 1 MB/s` | 暂停索引/embedding；语义缓存转精确键；`memory.reclaim 64M` | ≥ 750 MB 持续 5 min |
| L2 中压 | `< 450 MB` 或 `memory.events.high` 增速 > 10/s | 关语义缓存、清热 LRU、并发降到 1、上下文缩到 16 KB | ≥ 600 MB 持续 5 min |
| L3 重压 | `< 300 MB` 或 `pgscan_direct` 持续增长 | 停云队列、切 `LOCAL_ONLY`、munmap 索引 | ≥ 450 MB 持续 10 min |
| L4 危险 | `< 200 MB` 或 `memory.events.max > 0` | 主动停 `xr-ai-gw`（kill switch），保 net daemons | 人工确认或 30 min 冷却 |
| L5 OOM | `memory.events.oom_kill > 0` | 整组已被 `oom.group` 杀掉；告警并冷却 30 min | B3 回到基线且人工复核 |

**4.5.7 OOM 防护（内核 + cgroup + 进程）**

- cgroup：`memory.high` 先节流（触发回收而非直接杀），`memory.max` 兜底；`memory.oom.group=1` 保证整组被杀而不是随机杀一个线程；`memory.swap.max=0`（无 swap）。
- 保护转发进程：`hostapd`/`netifd`/`ubus`/`logd`/mt76 用户态 `oom_score_adj=-900`；内核线程天然优先；`vm.min_free_kbytes=32768–65536`【待实测】；不开 `panic_on_oom`。
- 监控：`memory.events`（high/max/oom/oom_kill）、`memory.stat`（anon/file/shmem）、`pgscan_direct`、`MemAvailable`、`ksoftirqd` 占用；任一越线按 §4.5.6 降级并写审计。
- 演练：`stress-ng --vm 2 --vm-bytes 800M` + M4 并发 + 索引构建，验收 net daemon 全存活、B3 p99 退化 ≤ 2 ms、AI 组被 `memory.max` 限住而不触发全局 OOM。

**4.5.8 反模式清单（出现即回滚）**

- 把 2 GB 全给 1B/7B 模型；给模型或索引 `mlock`；索引/缓存放 tmpfs；开 zram/swap 当内存；`drop_caches` 清理；4 条长上下文并发；`memory.max` 设为 unlimited。

---

## 5. 三个新增工作流

**W1 · 本地知识库 + 根因分析闭环（离线优先）**
- 构建期：docs/errata/UCI schema/历史工单 → 分块 → BM25 + int8 向量 + HNSW → 随固件签名发布（只读，≤ 96 MB）。
- 运行期：事件/提问 → 本地筛查 → 混合检索 top-12（BM25 打底、向量重排）→ 结构化证据 → 云端只做解释与建议（1 次，≤ 8K token）。
- 预算：查询 60–100 ms CPU；云端 20–60 ms CPU；断网时本地检索 + 规则仍出结论（I12）。
- 门禁/回滚：只读；引用必须命中 `doc_id#chunk`；云端失败降级为「检索片段直出」。
- 度量：Top-1 准确率、引用命中率、每次诊断 token 成本。

**W2 · 多日日志趋势 + 升级/变更风险（夜间批处理）**
- `logd` 512 KB ring → 每日 rollup（≤ 10 MB，压缩后 2–3 MB）→ 设备端 BM25 近窗索引（≤ 32 MB）。
- 夜间 SCHED_IDLE 批处理：统计基线（每小时错误码/重连/驱动事件）→ 云端 1 次/日生成趋势摘要与异常点。
- 升级前把最近 7 天趋势 + errata 检索结果作为上下文，输出「风险等级 + 回滚步骤」检查清单。
- 预算：每夜 ≤ 60 s CPU（25% 配额下 ≤ 4 min 墙钟）；内存 ≤ 48 MB；失败降级为本地统计表。
- 门禁/回滚：只读；不触发升级；与 `scripts/check-uboot-ubi.py` 硬门禁交叉一致。

**W3 · M4 LAN 边缘推理代理（家庭/企业统一入口）**
- 形态：`https://gw.local/v1/chat/completions`（OpenAI 兼容 + SSE），每设备一枚 key（root-only 文件），租户 = 设备所属 zone（owner/family/guest/iot）。
- 每请求：鉴权 → 租户配额（如 50k token/日、20 req/h）→ 脱敏（客户端提交的上下文同样过白名单）→ 供应商回退 → 审计。
- 工具：只允许调用本机只读工具（`get_status`/`get_logs` 摘要），**不对 LAN 暴露任何写工具**；高风险请求返回「需在本机审批」。
- 预算：并发 4；每请求 5–15 ms CPU（不含等云）；内存 32 MB + 缓存 32 MB；限流 429。
- 门禁/回滚：租户缓存键隔离；配额耗尽即拒；一键 `xr-ai kill` 后 LAN 立即不可用（返回 503）。
- 参考架构：LiteLLM 的「单 OpenAI 兼容端点 + 多供应商 fallback + 成本追踪」【已核实/外部】；设备侧用轻量 C 实现，不引入 Python 运行时。

---

## 6. 三个反例 / 风险

**R1 · 在 2 GB 上跑本地对话大模型，直接破坏 CPU 0 与转发稳定性**
- 数字：1B Q4_K_M 权重 ~0.77 GB，RSS 0.9–1.1 GB；4 核满载 128 s/回答；A53 持续 1.35 GHz 触发热降频。
- 后果：B3 p99 抬升 10–30 ms、B1 吞吐降 5–15%（需实测）、`ksoftirqd` 饥饿导致 Wi-Fi 重传；与 `npu-dma`/mt76 抢内存时可能触发 OOM，NPU 卸载路径随之失效。
- 缓解：仅 maintenance 窗口、exclusive cgroup（`memory.max=1400M`、`cpu.max=50%`）、WAN 空闲与温度门槛、自动卸载；默认关闭。
- 验收：维护窗口运行后 10 分钟内 B3/B1 回到基线，否则视为失败。

**R2 · 把索引/缓存塞进 tmpfs：无 swap 时 shmem 不可回收，先坏的是网络**
- 数字：512 MB 索引 + 200 MB 缓存 = 712 MB tmpfs，在 2 GB 设备上把可回收 page cache 压到 < 200 MB；开机全量重建 10–40 分钟 4 核满载。
- 后果：mt76 缓冲分配失败、softnet backlog 增长、SSH/LuCI 卡顿；极端情况 OOM 杀 `hostapd`/`netifd`（转发中断）。
- 缓解：索引走**只读文件 mmap**（可回收），tmpfs 总量 ≤ 32 MB + `memory.high`；全量索引构建期完成；运行时只建近窗；开机延迟 5 分钟再启动索引；外部存储不可用则纯 BM25。
- 验收：索引构建期间 `MemAvailable ≥ 450 MB`、`pgscan_direct` 无长停留；B3 p99 退化 ≤ 1 ms。

**R3 · 多租户共享网关的边界：一次缓存命中就能跨租户泄密**
- 反例：guest 设备提问「家里谁在用带宽」→ 命中 owner 租户的响应缓存 → 返回 owner 的设备清单与流量；或共享前缀缓存把 owner 的 few-shot 片段带进 guest 请求。
- 另两个边界：单 key 配额被一个租户耗尽（拖垮可用性）；审计日志把 A 租户的上下文写入 B 租户可读的导出包。
- 缓解：缓存键强制 `tenant + salt`；每租户独立预算与密钥；上下文/检索分片按租户过滤；审计与导出按租户切分；LAN 侧无写工具；跨租户请求一律 403 并审计。
- 验收：跨租户渗透测试用例（缓存、检索、审计、配额四类）全部通过才允许开 M4。

---

## 7. 待实测与参考

**待实测（按优先级）**
1. `/proc/meminfo` 实机确认 2 GiB 与 `MemAvailable` 基线；OpenWrt + Wi-Fi 7 + NPU 常驻占用。
2. 全核 1.35 GHz 持续 10 min 的频率/温度曲线（是否降频、降到多少），以及 fan 曲线。
3. TLS 全握手/复用握手的 CPU 时间；A53 是否带 Crypto Extension；EIP-93 经 cryptodev 服务用户态 TLS 的可行性。
4. MiniLM int8 在本机的 p50（验证 50–80 ms 外推）；10k chunk 建索引的实际墙钟与 `pgsteal`。
5. 1B Q4_K_M 在本机的 tok/s、RSS、热降频点；B3/B1 退化幅度。
6. 索引/缓存 tmpfs 占用对 softnet backlog 与 Wi-Fi 重传的影响；只读文件 mmap 与 tmpfs 两种放置的 `memory.stat`（anon/file/shmem）差异。
7. 拉满工作点验证：AI 开启且索引构建时 `MemFree`/`MemAvailable`/page cache/`pgsteal`/`memory.events` 曲线；语义缓存命中率与省下的 token。
8. 压力测试：`stress-ng --vm` 与 M4 并发下 net daemon 存活、`memory.oom.group` 行为、B3 退化幅度。
9. cgroup v2 在 procd 环境下的挂载与 `cpu.max`/`memory.high`/`memory.reclaim` 生效验证；SCHED_IDLE 对交互延迟的影响。
10. NPU AOT 在 800 MHz 下的实际 chunk 周期（R5 的 500 MHz 假设需按 800 MHz 重算）。

**参考**
- 本地：`r5-cloud-ai.md`（模式/不变量/接口）、`r3-extreme.md` EV1/EV2/EV4/EV6/EV7、`r4-local-ai.md` §1.5/§2.2/§4.4、`phase2-3-whitepaper-master-spec.md` §1/§3、`an7581.dtsi`、`an7581.mk`、`npu-moonshot` README。
- 外部：[Gemma3-1B Q4 在 Pi 4 实测 3.56–3.67 tok/s、Q4_K_M ≈769 MB](https://huggingface.co/chill123/gemma3-smart-q4)、[Pi 5 1B 约 10–12 tok/s（带宽受限）](https://refusalrate.com/llm-on-raspberry-pi)、[all-MiniLM-L6-v2 int8 Pi5 batch1 p50 14.28 ms](https://github.com/securagenai/edge-embedding-cpu-benchmarks)、[Cortex-A53 Crypto Extension 为可选授权](https://developer.arm.com/documentation/ddi0500/e/functional-description/about-the-cortex-a53-processor-functions/cryptography-extension)、[LiteLLM 单端点/多供应商 fallback](https://docs.litellm.ai/docs/simple_proxy)、[OpenWrt 2 GB 设备空闲内存占用参考](https://cnx-software.cn/2022/06/14/nanopi-r5s-router-review-part-1/)。
