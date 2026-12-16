# R5 · 云端 AI 在 XR1710G 端执行：设备端网关架构、安全边界与工作流设计

- 报告编号：R5（重构 v2 / 用户第 5 项）
- 目标平台：Gemtek XR1710G（Airoha AN7581GT，8 核 RV32IMC NPU + 4 核 Cortex-A53，480 KB Buffer SRAM + 64 KB Data SRAM + 2 MB NPU DRAM 窗口，MT7996E Wi-Fi 7，双 10G RTL8261BE，Linux 7.4-rc4）
- 上游输入：`/home/lishujun/.dsh/attachments/v1/files/39/39a2b5…/xr1710g_nextgen_npu_firmware_blueprint.md`、`docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`、`docs/npu-moonshot/phase1-hil-verification-report.md`、`package/utils/npu-moonshot/**`、`target/linux/airoha/{dts,an7581,image}/**`、PR #469（`dae`/WireGuard/EasyTier/Tailscale/SmartDNS/Lucky/banIP）实验栈
- 结论边界：本文把「云端 AI 部署到端」定义为 **XR1710G 作为云端大模型的设备侧网关 / 代理 / 执行器**，不是把模型权重塞进 544 KB SRAM。

> **证据等级标记**：`【已核实】` = 本仓库源码/二进制/DTS/文档可直接验证；`【强推算】` = 基于已核实参数的工程估算（写明假设）；`【待实测】` = 必须在 XR1710G 实机或 HIL 上测量；`【推测】` = 尚无本地证据的行业经验判断。

---

## 0. 结论摘要（TL;DR）

1. 三种模式不是三选一，而是**三层分工**：M1（云端推理 + 端代理）负责「解释与对话」，M2（云端训练/蒸馏 + 端侧 NPU 小模型）负责「高频判定」，M3（云端 AI 生成数据面策略）负责「低频产策略、热路径零调用」。默认只开 M2 的本地筛选与 M1 的只读诊断，M3 默认只产出候选。
2. **云端 AI 不会让 CPU 消耗归零**：只要发生一次云端调用，就要在 ARM 上付出事件采集、上下文构建、脱敏、TLS、JSON、审计的 CPU（本报告预算 0.1–0.3 s/次 + 常驻 8–12 MB RSS）【强推算】。它能做到的是「被限制在低频控制面、异步、事件驱动、有预算、可完全关闭」，把热路径留给 PPE/NPU——这与第 3 项「CPU 0」目标**相容**，前提是控制面路径不进每包处理、不进软中断、不进 Netfilter 钩子。
3. 设备端网关必须是**原生守护进程**（C + libubox/ubus + mbedTLS，ucode 做胶水），不引入 Python 运行时：社区参考实现 Hermes Agent 在 1 GB 路由器上常驻约 200 MB、单轮 25–35 s【已核实：hermes-openwrt README 实测表】，这个量级不适合 544 KB SRAM 叙事下的固件预算。
4. 全部写操作必须满足 `schema 校验 → diff → 人工确认或预授权策略 → 应用 → 自动回滚`，模型输出永远只被当作数据处理，不进入 shell、不进入模板渲染、不进入 `eval`。
5. 默认部署形态：**Tier 0 无云（本地规则 + 本地检索 + 只读诊断）**；云端能力需显式 `uci set xr_ai.cloud=1` 打开；Tier 2 写能力与 Tier 3 自动策略逐级解锁。
6. 本报告新增 12 条代码级不变量（§4.8），其中 I1（未脱敏不出网）、I2（写操作无直通路径）、I4（模型输出不可执行）是三条不可协商的红线。

---

## 1. 三种模式：定义、角色分工与对比

### 1.1 M1 —— 云端推理 + 设备端代理（控制面 copilot / 对话运维）

- 形态：ARM 用户态守护进程 `xr-ai-gw` 采集事件与状态，构造成本受控的上下文，经 TLS 调用云端 OpenAI-compatible 接口（`/v1/chat/completions`，支持 SSE 流式与 schema 约束输出）【已核实：llama.cpp server README 明确列出 OpenAI 兼容 chat/completions、`response_format` json_schema、tool calling】。
- CPU：常驻 ≤ 0.3% 单核（1 Hz 采样）；每次对话 0.1–0.3 s CPU（不含等云）【强推算：上下文 2–4 KB、脱敏 64 KB 日志、TLS 握手 + JSON 编解码】；**热路径 0 介入**。
- NPU：只提供遥测与特征（`telemetry`/`hist`/`ndbg`/`emlsr` debugfs 节点）【已核实：`package/utils/npu-moonshot/files/usr/share/npu-moonshot/README.md` 列出节点清单】；M1 不要求 NPU 跑模型。
- 网络：出站 HTTPS，仅在事件触发时；默认预算 ≤ 20 次/小时、≤ 2 并发、30 s 超时。
- 隐私：暴露面最大（上下文出网）。必须强制脱敏 + 最小字段白名单 + 本地检索优先。
- 延迟：秒级到数十秒（RTT + 生成），**不可用于任何转发/调度决策**。
- 可用性：依赖云；断网降级为「本地规则 + 本地 FTS/BM25 检索」，只读诊断仍可用。
- 成本：按 token 计费；由预算器 + 每日/每月上限 + 供应商级 key 花费上限三重约束。

### 1.2 M2 —— 云端训练/蒸馏 + 端侧 NPU 小模型执行

- 形态：云端（或构建机）用设备导出的**聚合特征与标签**训练整数化微型模型（决策树桩/GBDT 小树、int8 逻辑回归、EWMA 阈值组、Bloom/SipHash 分类器），导出为 int8/int16 常量表，经 AOT 算子槽位加载到 NPU（Hart 6，4×32 KB DRAM 槽，`LOAD/SWAP/ROLLBACK/UNLOAD`）【已核实：`phase2-3-whitepaper-master-spec.md` §5 OP-FW/AOT-TOOL 列出的算子 ABI 与槽位规划】。
- CPU：训练在云侧，端侧只在上线/换版时做一次校验与加载；运行时 NPU 执行，ARM 仅在事件窗口读结果（≤ 50 µs/事件）【强推算】。
- NPU：**唯一真正跑「模型」的地方**，但只能是微型整数模型：≤ 1 KB 权重、≤ 1 千节点、无浮点（RV32IMC 无 F/D 扩展）【已核实：工具链 `-march=rv32imc_zicsr_zifencei`，见 `.npu-moonshot-tmp/b_7992.log` 编译行】。微型树 63 节点 × 8 B ≈ 0.5 KB，单次推理 ~500 cycles，500 MHz 下 ~1 µs【强推算，主频待实测】；Hart 6 与遥测/AOT 共享，AI 单 chunk ≤ 4K cycles、AOT 默认 8000 cycles（与 R4 §4.4 仲裁顺序一致）。
- 网络：仅周期性（天/周）导出聚合数据与下发模型 diff；可完全离线运行。
- 隐私：只出聚合特征/标签（可加噪、可分桶）；不出包内容、不出原始日志。
- 延迟：µs 级，可挂在事件路径（不是每包路径）。
- 可用性：与云解耦，**断网不影响判定**；模型陈旧是主要风险。
- 成本：训练一次性 + 运行近零；能力窄（分类/打分/筛选，不具备自然语言解释能力）。

### 1.3 M3 —— 云端 AI 作为数据面策略生成器（离线/低频生成规则，NPU/PPE 执行）

- 形态：云端按小时/天级窗口生成结构化策略候选（CIDR/ACL/FastTable 条目、tc/nft 规则、AOT 算子、STA-QLimit 参数），本地编译校验后落到 FastTable（16 KB Data SRAM，`0x3E90A400..0x3E90E3FF`）【已核实：master-spec C03；落位需 Data SRAM 预算，EAGLE=1 实机 Data SRAM 近满见 R4 §1.1】、PPE 流表或 nftables。
- CPU：策略编译与下发是控制面动作（≤ 数百毫秒/次）；**热路径执行者仍是 PPE/NPU，CPU ≈ 0**——这是三种模式中唯一真正满足「CPU 0」执行语义的模式【已核实原理：PPE/NPU 硬件直通】。
- NPU：FastTable/ACL、AQM/L4S、AOT 算子执行策略；策略本身由 NPU 周期预算约束（每包 < 15–150 cycles 量级）。
- 网络：低频，仅策略窗口；可长期离线沿用旧策略。
- 隐私：出策略意图与聚合统计（例如「某 /24 扫描突增」），可比 M1 更粗粒度。
- 延迟：策略生效分钟–小时级；数据面延迟零影响。
- 可用性：策略本地持久化，云不可用不影响转发；新威胁响应变慢。
- 成本：调用频率最低，单位成本最低；**风险最高**（错误策略直接改数据面），必须人审或窄预授权 + 自动过期。

### 1.4 模式对比表

| 维度 | M1 云端推理 + 端代理 | M2 云训练 + 端 NPU 小模型 | M3 云产策略 + 本地执行 |
|---|---|---|---|
| CPU 角色 | 控制面守护进程：采集/脱敏/TLS/审计 | 仅装载与事件读取，推理在 NPU | 仅策略编译下发；热路径 0 |
| NPU 角色 | 无（只出遥测） | **执行微型整数模型**（AOT 槽） | 执行策略（FastTable/ACL/AQM） |
| 网络角色 | 出站 HTTPS，事件驱动 | 周期导出/下发，可离线 | 低频策略窗口 |
| 隐私暴露 | 高（上下文出网，需脱敏） | 低（聚合特征） | 低–中（策略意图 + 统计） |
| 延迟 | 1–30 s，不可进热路径 | µs–ms | 分钟–小时生效，数据面 0 |
| 可用性 | 依赖云，断网降级只读 | 完全离线可用 | 离线沿用旧策略 |
| 成本 | token 计费，可控预算 | 训练一次性 + 近零 | 最低频，最低 |
| 主要风险 | 注入、越权、泄密、供应商锁定 | 分布漂移、模型陈旧 | 错误策略改数据面、自动执行失控 |
| 默认状态 | Tier 1 显式开启（只读） | Tier 0 默认（本地筛选） | Tier 3 候选模式，默认不自动应用 |

### 1.5 与第 3 项「CPU 0」目标的相容性（必须写死的边界）

- **物理事实**：云端 AI 不是零成本。每一次云端交互都要 ARM 做：事件采集（ubus/nft/logd）、上下文构建、脱敏（HMAC/正则）、RAG 检索、TLS 记录层加解密、JSON 解析、schema 校验、审计落盘。本报告预算合计 0.1–0.3 s CPU/次【强推算】；常驻内存 8–12 MB【强推算】。**声称「云端 AI 不占 CPU」是错误陈述**。
- **相容条件（全部满足才算不破坏 CPU 0 目标）**：
  1. 不进每包路径：不注册 Netfilter hook、不做 XDP/eBPF 数据面、不在软中断里发请求；只订阅事件与 debugfs 采样。
  2. 异步 + 事件驱动：请求由事件触发（去抖后），UI/转发线程不等它；超时/失败直接放弃。
  3. 有预算：请求数、token、并发、CPU 时间片（cgroup cpu.max 或 nice）四重上限；超限即拒。
  4. 可完全关闭：`xr_ai.enabled=0` 后 1 s 内无 socket、无定时器、无遥测导出（见 I8）。
  5. 热路径留给 PPE/NPU：M3 的执行面必须落在硬件直通路径，M2 的推理必须挂在事件而非包。
- 结论：**M3 是唯一能让「执行」CPU 为 0 的模式；M1/M2 只能在控制面存在，且必须预算化、可关闭。** 三者叠加时的稳态 CPU 目标是：空闲 ≤ 0.3% 单核、每事件 ≤ 0.5 s、转发基准 B1/B3 指标不退化（对照 `phase2-3-whitepaper-master-spec.md` §6 B1–B7 口径）。

---

## 2. 设备端 AI 网关（`xr-ai-gw`）架构

### 2.1 运行位置与硬件分工（先把「谁干什么」钉死）

| 层 | 位置 | 职责 | 明确不做什么 |
|---|---|---|---|
| 用户态守护进程 | ARM Cortex-A53（OpenWrt 用户态，musl） | 事件、上下文、脱敏、RAG、路由、工具、流式、预算、审计 | 不碰转发热路径、不做每包处理 |
| 内核/驱动 | ARM Linux 7.4-rc4 | debugfs 遥测导出、ubus/uci 接口、nftables、conntrack | 不为 AI 增加 per-packet 钩子 |
| PPE/NPU | AN7581 硬件 | 策略执行、ACL/直通、AQM、遥测计数、（M2）微型模型 | **不跑 TLS、不跑 Transformer、不跑浮点** |
| 云端 | 外部 LLM/Embedding/Reranker | 推理、解释、策略候选生成、（离线）训练蒸馏 | 不获得设备写权限 |

关于加密的诚实边界：AN7581 的 8 个 RV32IMC 核**没有 AES/SHA/NEON 指令**【已核实：whitepaper §5.1 第 219 行】，TLS 1.3 记录层只能在 ARM 上跑。ARM 侧另有 EIP-93 引擎（DTS `crypto@1fb70000` 已 `status = "okay"`，`package/.../an7581.mk` 的 `DEVICE_PACKAGES` 含 `kmod-crypto-hw-eip93`、`kmod-tls`）【已核实】，但它是否能加速用户态 TLS 的 AES-GCM 需要 cryptodev/af_alg 路径验证【待实测】——**不得在任何文档或 UI 中声称 NPU 卸载了 TLS**。

### 2.2 组件（可独立开关的 7 个模块）

1. **`evsrc` 事件源/遥测采样器**：ubus 订阅（`hostapd`/`usteer`/`netifd`/`dae` 相关对象）、`logd` 增量读、`/sys/kernel/debug/airoha_npu/{telemetry,hist,emlsr,selfheal,ndbg}` 1 Hz 采样、nft/conntrack 计数差。统一输出 `event{ts, class, tenant, severity, payload≤4 KB}`。去抖窗口默认 3 s，同类事件合并，硬上限 600 事件/分钟（超出采样丢弃并计数）。
2. **`ctx` 上下文构建与脱敏**：字段白名单 + 结构化快照（指标表优先于散文）+ 脱敏器（§4.1）。输出 `context` ≤ 32 KB（约 8K token 上限，默认 2–4K）。
3. **`rag` 本地检索**：MVP 用 ucode + JSON/BM25（语料 ≤ 2 MB，构建 < 1 s）；进阶用 sqlite3+FTS5（feeds 有 `libsqlite3`），索引放 `/tmp`（tmpfs）或 USB，**不放 overlay**（Flash 写放大）。云端 embedding 可选且默认关（见 §6.1）。
4. **`screen` 本地筛选**：MVP 为 ARM 规则（EWMA/阈值/白名单），M2 阶段迁移到 NPU AOT 槽；输出 `score ∈ [0,100]` 与 `reason_codes`，`score < T` 直接本地出结论，不上云（省 token 的主要手段）。
5. **`router` 模型路由**：本地/云端、模型档位、供应商 fallback、预算检查、熔断（连续失败 3 次 → 冷却 10 分钟）。
6. **`tools` 工具层**：只读工具（`get_telemetry`/`get_ndbg`/`get_hist`/`get_logs`/`list_uci`/`diff_uci`/`get_clients`/`get_flows`/`get_bans`）+ 写工具（`plan_uci`/`apply_plan`/`rollback_plan`/`ban_ip`/`unban_ip`）。写工具**只能被 plan 驱动**，不接受模型给的自由文本参数（§4.4）。
7. **`net`/`audit` 传输与审计**：mbedTLS 出站、SSE 流式解析、超时/重试（指数退避 + 抖动）、响应 ≤ 16 KB、可选证书 pin；审计 `/var/log/xr-ai/audit.jsonl` 追加写 + 链式哈希，计数器导出 `/tmp/xr-ai/metrics.json`，含 kill switch。

### 2.3 关键接口

- **ubus 对象 `xr.ai`**（供 LuCI/rpcd 调用，ACL 严格限制）：
  `ask{tenant, question, scope, budget_hint}` → `{request_id}`（异步，结果经事件 `xr.ai.suggestion` 返回）；
  `status{}`、`budget.get{}`、`policy.get{}`、`policy.set{}`（需 root）、`plan.preview{plan_id}`、`plan.apply{plan_id, approval}`、`plan.rollback{plan_id}`、`kill{}`、`audit.tail{n}`。
- **Unix socket** `/var/run/xr-ai/gw.sock`：HTTP/1.1 + JSON（本地调用，`SOCK_STREAM`，`0600 root`）；等价 JSON-RPC 2.0 入口供 MCP 桥接（见 §6.4）。
- **CLI** `/usr/bin/xr-ai`：`ask`/`status`/`budget`/`policy`/`audit`/`kill`/`approve <id> --pin --totp`。
- **MCP（可选）**：`xr-ai mcp serve --read-only` 暴露只读工具；外部 agent（家用模型网关或云端 agent）作为 MCP client 调用。协议基础是 JSON-RPC 2.0 + tools/resources/prompts，且规范明确「工具描述视为不可信、调用需显式同意」【已核实：MCP 2025-11-25 spec】。

### 2.4 消息流与序列（文字版时序）

```
hostapd/usteer/dae/nft/logd ──(ubus event / log tail / counter diff)──▶ evsrc
evsrc ──(去抖 3 s、合并、采样)──▶ screen(ARM 规则；M2 后为 NPU AOT 槽)
screen ──score < T──▶ 本地结论（模板 + 证据 ID），流程结束，零 token
screen ──score ≥ T──▶ ctx: 指标快照 + 日志摘录(≤20 行) + 拓扑标签 + 租户标签
ctx ──▶ redact(HMAC/白名单/正则) ──▶ rag(top-3) ──▶ prompt 组装（system 固定 + data 隔离）
prompt ──▶ router(预算/供应商/模型档) ──▶ TLS ──▶ 云端 /v1/chat/completions (stream)
stream ──▶ 增量解析 ──▶ JSON Schema 校验 ──▶ 本地 verifier（复核 evidence 数值/来源）
verifier ──▶ 只读结论 → LuCI 卡片 / ubus 事件
          └─ 写建议 → plan(UCI/nft 操作列表 + diff + 前置条件 + 快照) → 审批(PIN+TOTP|预授权)
审批 ──▶ apply（ucode uci API / nft JSON） ──▶ 验证探针 ──▶ 回滚计时器(默认 300 s)
全程 ──▶ audit.jsonl（请求/脱敏 ID/模型/prompt hash/token/工具/审批人/结果）
```

### 2.5 数据路径与 CPU/内存预算

| 阶段 | 执行位置 | 预算（单次事件/单次对话） | 证据等级 |
|---|---|---|---|
| 事件采集与去抖 | ARM | ≤ 0.05 ms CPU/事件；唤醒 1–2 次/s | 【强推算】 |
| 本地筛选（ARM 规则 → NPU） | ARM/NPU | ≤ 50 µs（ARM）；≤ 2 µs（NPU，500 MHz 下 1000 cycles） | 【强推算/待实测】 |
| 上下文构建（≤32 KB） | ARM | ≤ 5 ms | 【强推算】 |
| 脱敏（64 KB 文本） | ARM | ≤ 20 ms（HMAC-SHA256 + 正则） | 【强推算】 |
| RAG（≤2 MB 语料，BM25/FTS5） | ARM | ≤ 15 ms | 【强推算】 |
| TLS + HTTP + 等云 | ARM | 10–40 ms CPU + RTT 0.1–2 s | 【待实测】 |
| 流式解析 + schema 校验 | ARM | ≤ 5 ms（≤16 KB 响应） | 【强推算】 |
| verifier 复核（ubus/debugfs 重读） | ARM | 1–10 ms CPU，50–300 ms 墙钟 | 【强推算】 |
| 计划应用 + 快照 + 回滚 | ARM | ≤ 300 ms | 【强推算】 |
| **合计** | — | **0.1–0.3 s CPU/次**；空闲 ≤ 0.3% 单核 | 【强推算】 |
| 常驻内存 | ARM | 8–12 MB RSS（TLS 4×32 KB、上下文 2×64 KB、FTS cache 1 MB、审计缓冲 256 KB） | 【强推算】 |
| 持久占用 | Flash | 二进制 ≤ 300 KB；策略/提示词 ≤ 200 KB；**索引与缓存不进 overlay** | 【强推算】 |

> 对照：Hermes Agent 参考实现在 1 GB 路由器上常驻 ~200 MB、单轮 25–35 s【已核实：hermes-openwrt README】。本设计的 8–12 MB 目标来自「无 Python 运行时、无 Web 框架、无 SQLite 常驻大缓存」，是否可达需在 A53 实机用 `smem`/`/proc/<pid>/status` 校准【待实测】。

---

## 3. 云端 AI 在 XR1710G 上真正有价值的工作（14 项，按价值排序）

排序依据：MTTR 收益 × 发生频率 × 可验证性 × 误判代价。价值分为工程判断【推测/强推算】，不是实测。

| # | 工作 | 价值 | 频率 | 时延容忍 | 落地方式 |
|---|---|---|---|---|---|
| 1 | 故障根因分析（dmesg + NDBG + telemetry/hist + 客户端统计） | 9.5 | 事件驱动 | 30 s | 只读建议 |
| 2 | 自然语言网络诊断（「为什么慢/断/抖」） | 9.0 | 用户按需 | 15 s | 只读结论 |
| 3 | 配置生成/校验/迁移（UCI/防火墙/无线） | 8.5 | 低频 | 60 s | **需确认** |
| 4 | 安全事件分诊与封禁建议（banIP/FastTable 候选） | 8.5 | 突发 | 10 s | 建议 → 预授权窄自动 |
| 5 | QoS/MLO 策略优化（AQM/L4S、STA-QLimit、eMLSR） | 8.0 | 日/周 | 分钟 | 建议 → 需确认 |
| 6 | 日志压缩摘要与事件时间线 | 7.5 | 5–15 min 窗口 | 分钟 | 只读 |
| 7 | 固件升级风险评估（版本/分区/回滚面） | 7.5 | 每次升级 | 分钟 | 只读 + 检查清单 |
| 8 | 知识库问答（驱动 errata/本仓库文档/UCI 语义） | 7.0 | 按需 | 15 s | 只读 |
| 9 | 云端分析 → 本地 NPU 小模型闭环（M2） | 7.0（战略） | 周 | 小时 | 自动（热替换需门禁） |
| 10 | 压测报告解读（TR-471/B1–B7 数据） | 6.5 | 每次回归 | 分钟 | 只读报告 |
| 11 | Wi-Fi 覆盖与信道规划 | 6.0 | 周/月 | 小时 | 建议 → 需确认 |
| 12 | 访客网络/家长控制策略 | 6.0 | 低频 | 分钟 | 需确认 |
| 13 | 网络自动化 agent（多步工具编排） | 6.0 | 低频 | 分钟 | 全程审批 |
| 14 | 补丁/PR 辅助审查 | 5.0 | 按需 | 小时 | 只读（构建机侧更合适） |

### 3.1 逐项卡片（输入 / 频率 / 时延 / 落地 / 权限 / 验证 / 失败与降级）
- **① 故障根因分析（9.5）** · 输入：NDBG（`version`/`sram_allocs`/per-hart `loop`/`beat`/`traps`）、`telemetry`/`hist`、mt76 事件、`dmesg` 尾部、客户端 RSSI/速率/重传；频率 ≤ 6/h；时延 ≤ 30 s ｜ 落地/权限：只读 `root_cause_candidates[]` + `evidence[]` 卡片，无写工具 ｜ 验证：结论引用 `evidence_id`，verifier 重读同源比对 ｜ 失败/降级：误导排障 → 规则 Top-3 + 原始指标直出。
- **② 自然语言诊断（9.0）** · 输入：用户问题 + 允许范围内的状态快照；频率 ≤ 20/h；时延 ≤ 15 s（流式首 token ≤ 3 s）｜ 落地/权限：对话答案 + 证据，只读 ｜ 验证：数值断言必须可回读，否则标「推断」｜ 失败/降级：答非所问 → `abstain=true` + 自助步骤。
- **③ 配置生成/校验/迁移（8.5）** · 输入：UCI 相关段落摘要 + 目标意图 + 设备能力表（DTS 派生接口/频段/分区）；频率 ≤ 5/日；时延 ≤ 60 s ｜ 落地/权限：`plan`（操作列表 + diff + 前置条件 + 快照），写操作必须审批 ｜ 验证：schema + 选项白名单 + 冲突检查（IP 重叠/频段非法/防火墙自锁）+ 应用后探针 ｜ 失败/降级：断网失联 → 300 s 自动回滚 + 串口/SSH 兜底。
- **④ 安全事件分诊（8.5）** · 输入：nft/banIP 命中、conntrack 异常、FastTable 统计（当前树缺内核 transport【已核实】）、新 MAC 扫描、`dae` REJECT 日志；频率 ≤ 12/h；时延 ≤ 10 s ｜ 落地/权限：封禁候选（IP/CIDR + TTL + 证据 + 置信度），默认人工一键，预授权仅「同 /24 重复 ≥ N 次且 TTL ≤ 60 min」｜ 验证：封禁前反向探测保护网关/DNS/管理网段 + 解封演练 ｜ 失败/降级：误封率门槛 < 0.5%，超限退回纯建议。
- **⑤ QoS/MLO 策略优化（8.0）** · 输入：每 STA 队列水位、L4S/ECN 计数、eMLSR 停滞计数、双频吞吐；频率 日/周；时延 分钟级 ｜ 落地/权限：参数建议（AQM 阈值/QLimit/eMLSR 判定窗口），Tier 2 需确认 ｜ 验证：B3（p99 延迟/丢包）A/B 对照 ｜ 失败/降级：保留旧参数快照 + 一键还原。
- **⑥ 日志摘要（7.5）** · 输入：5–15 min 窗口日志（脱敏后）；频率 定时；时延 分钟级 ｜ 落地/权限：时间线 + 异常聚类（LuCI 事件页），只读 ｜ 验证：条目可定位到原始行号/哈希 ｜ 失败/降级：漏报 → 原文可查，摘要仅作索引。
- **⑦ 升级风险评估（7.5）** · 输入：版本/分区布局/`IMAGE_SIZE` 余量/已知 errata/变更日志；频率 每次升级；时延 分钟级 ｜ 落地/权限：检查清单 + 风险等级 + 回滚步骤，只读不触发升级 ｜ 验证：与 `scripts/check-uboot-ubi.py` 硬门禁交叉一致 ｜ 失败/降级：以硬门禁为准，AI 只做解释。
- **⑧ 知识库问答（7.0）** · 输入：本地文档（本仓库 docs、驱动 errata、UCI schema 摘要）；频率 按需；时延 ≤ 15 s ｜ 落地/权限：答案 + 引用片段 ID，只读 ｜ 验证：引用必须命中 `doc_id#chunk` 否则拒答 ｜ 失败/降级：无命中即 `abstain`。
- **⑨ 云端→NPU 闭环（7.0，战略）** · 输入：云端标注/蒸馏产出的 int8 模型 + 阈值；频率 周；时延 小时级 ｜ 落地/权限：AOT 槽热替换（`SWAP` 带 magic/CRC），需签名与回滚槽 ｜ 验证：影子模式 24 h 一致率 ≥ 95% 才切换 ｜ 失败/降级：一键 `ROLLBACK` 到上一槽。
- **⑩ 压测报告解读（6.5）** · 输入：B1–B7 结果 JSON + 基线对比；频率 每次回归；时延 分钟级 ｜ 落地/权限：结论段落 + 异常清单（人工确认后入报告），只读 ｜ 验证：数字只能来自输入文件 ｜ 失败/降级：保留原始表格。
- **⑪ Wi-Fi 覆盖与信道规划（6.0）** · 输入：STA RSSI/速率/信道占用/邻区扫描（若有）；频率 周/月；时延 小时级 ｜ 落地/权限：信道/功率/漫游阈值建议，Tier 2 需确认 ｜ 验证：变更后 24 h 客户端质量对照 ｜ 失败/降级：快照回滚 + 自动恢复定时器。
- **⑫ 访客/家长控制（6.0）** · 输入：客户端清单（脱敏 MAC 映射）+ 现有规则 + 策略意图；频率 低频；时延 分钟级 ｜ 落地/权限：UCI/nft 规则 plan，需确认 ｜ 验证：访客隔离与时间窗探针 ｜ 失败/降级：回滚 + 到期自动失效。
- **⑬ 网络自动化 agent（6.0）** · 输入：多步任务（诊断→修复→验证）；频率 低频；时延 分钟级 ｜ 落地/权限：计划序列逐步审批（高风险步二次确认），全程 plan 驱动 ｜ 验证：每步独立验证与回滚点 ｜ 失败/降级：单步失败即中止并回滚已应用步骤。
- **⑭ 补丁/PR 审查（5.0）** · 输入：diff + 相关规范章节；频率 按需；时延 小时级 ｜ 落地/权限：只读评论草稿 ｜ 验证：引用行号 ｜ 失败/降级：噪声可人工过滤；更适合构建机/CI 侧，设备端仅作取数入口【推测】。

---

## 4. 安全与隐私设计

威胁模型：不可信输入（SSID、DHCP hostname、DNS 名、日志行、工具返回值、网页内容）、不可信模型输出（注入/幻觉/越权）、不可信供应链（模型/提示词/包）、以及「云侧被攻陷」这一最坏情况。设计原则：**默认阻断、数据最小、能力最小、可审计、可关闭**。

### 4.1 云端数据最小化与日志脱敏

- **字段白名单**（唯一允许出网的字段集，schema 固定）：设备型号/固件与 NPU 版本、时间窗、聚合指标（计数/分位数/错误码）、拓扑标签（`zone:lan|wan|guest|iot`，不含真实接口名）、脱敏后的标识符、用户问题原文（可选，需二次确认）。
- **永不外发**：包载荷、密钥/证书/Token、完整 MAC/IP/SSID/BSSID、DNS 查询全文、客户端 hostname 原文、`/etc/shadow`、配置中的密码字段。
- **脱敏规则**（`redact()`，失败即拒发）：
  - MAC → `mac:<HMAC-SHA256(key_day, mac)[0:8]>`：同日同 MAC 等值（可做分组），跨日不可关联；key 每日轮换。
  - IPv4 → 私网映射为 `ip:lan-<n>`；公网截断为 /24 并标注 `cidr`；IPv6 → /64 哈希。
  - SSID/BSSID → `ssid:net-<n>` 映射表（本地保存，不外发）；BSSID 仅保留 OUI。
  - 主机名 → 保留「设备类别 + 序号」（`host:iot-3`），原文留本地。
  - 密钥/口令模式：`(BEGIN [A-Z ]*PRIVATE KEY|password=|passwd=|token=|secret=|api[_-]?key|Bearer |sk-[A-Za-z0-9]{16,})` 命中即整字段丢弃并记 `redaction_alert`；高熵串（> 32 字符、字符集 > 40）同样丢弃。
  - 日志行：只保留白名单类别（驱动/协议事件/错误码），载荷与十六进制转储一律截断。
- **本地优先**：能在本地算出的结论（阈值、Top-N、相关性）不进云；RAG 默认本地检索，云端 embedding 默认关。

### 4.2 密钥存储、轮换与 TLS 出站

- Provider key 存 `/etc/xr-ai/secrets/provider.key`，`0600 root:root`；**不进 UCI**（UCI 可被 LuCI/rpcd 读取）、不进 argv（避免 `ps` 泄露，参考 Hermes 用 shell builtin 写 key 的做法【已核实】）、不进环境变量、不进审计；支持多 key（`key_id` + 优先级 + 每 key 花费上限）与月度轮换，内存使用后 `explicit_bzero` 清零。
- TOTP secret 与 provider key 分文件存放（`/etc/xr-ai/secrets/totp`），审批因子与云凭证不共用。
- 出站只允许白名单域名/端口（SNI + DNS 解析结果双校验），默认经 `nft` 限定 daemon uid/cgroup 的出站目标；不允许访问 LAN 内其他设备。
- TLS：mbedTLS（树内已有，wpad/usteer 在用【已核实】）；可选证书 pin；**加密全部在 ARM 完成**，EIP-93 是否可用需实测，UI/文档不得声称 NPU 加速 TLS。

### 4.3 提示词注入（来自网页/日志/主机名等不可信数据）

- **结构隔离**：所有不可信内容只进入 `data` 槽（独立 JSON 字符串，显式标记 `untrusted=true`），系统提示词只包含固定策略与工具清单；模板禁止把 data 拼进 system。
- **清洗**：剥离角色标记与控制 token（`<|im_start|>`、`[INST]`、`system:`、`<system>`）、去掉零宽字符与双向控制符、限制单字段长度、剔除包含「忽略以上指令」类模式的高风险字段（命中即替换为 `[REDACTED-INSTRUCTION]`）。
- **能力隔离**：请求级工具白名单在发请求前固定，模型不可在对话中申请新工具；纯摘要任务绑定空工具集。
- **不信任工具描述**：MCP 侧工具描述视为数据而非指令【已核实：MCP spec 安全章节】；本地工具描述由包签名固定，运行时不接受云端下发的工具定义。
- **双模型校验（可选）**：对高风险建议（写操作）用第二个模型或本地规则做「一致性检查」，只接受两者一致的动作类别。

### 4.4 工具调用越权、配置注入与命令注入

- **无直通写路径**：模型只能产出 `action_intent{kind, target, params}`；`tools` 层把它翻译成固定模板的 `plan`（UCI 操作列表 / nft 规则 JSON），**模型不给出路径、命令、shell 片段、文件名**。
- **命令执行**：禁止 `system()/popen()`；需要外部命令时用 `fork+execve` 传 argv 数组，参数来自枚举映射表（如 `ping` 只接受 IP/CIDR + 次数上限）。
- **配置写入**：走 ucode `uci` API（非 `uci set` 字符串），选项名与取值类型来自编译期白名单（`schema/uci-allowlist.json`）；不接受换行、`;`、`$()`、反引号、控制字符；原子写（tmp + rename + fsync）。
- **高风险动作清单**（必须 PIN+TOTP 双因子，且永不给模型自动权）：向 WAN 开放端口、削弱/关闭防火墙、改 DNS/时间服务器、VPN/策略路由变更、重启/关机、删除证书、改 root 密码、写 Flash 分区。
- **预授权策略**：仅允许窄类（例如 `ban_ip` 且 TTL ≤ 60 min 且目标不在保护列表），策略本身是本地文件、有版本号、变更需人工。

### 4.5 模型幻觉

- **schema 约束输出**：要求 `response_format` 为 JSON Schema（llama.cpp 支持 json_schema 约束生成【已核实】），字段 `additionalProperties=false`；不合 schema 直接丢弃重试一次，再失败即 `abstain`。
- **证据绑定**：每条结论带 `evidence[]{metric,value,source,window}`；verifier 在本地重读同源（debugfs/ubus/nft）比对，数值不符 → 降级为「未验证」。
- **禁止外推**：数字只能来自 context；超出上下文的推断必须显式 `inference=true`。
- **可弃权**：`abstain` 是合法输出，UI 展示「证据不足，暂不下结论 + 下一步自助检查」。

### 4.6 供应链与 API 供应商锁定

- **包与模型签名**：沿用 OpenWrt 签名链（`usign`/`apk` 签名 feed）；模型槽带 magic + CRC + 版本 + 签名（AOT 容器已有 magic/CRC 机制【已核实】）。
- **提示词版本化**：提示词随包发布（`/usr/share/xr-ai/prompts/*.md`，带 `prompt_version` 与 hash），**不接受云端下发提示词**；审计记录 prompt hash。
- **供应商抽象**：内部只依赖 OpenAI-compatible 三件套（`base_url`、`model`、`api_key`）+ 流式 SSE；不引入厂商 SDK；多供应商按序 fallback，每家有独立预算与熔断。
- **可迁移**：审计与策略为本地 JSON/SQLite，导出即可迁移；不存在厂商专有状态。

### 4.7 离线、审计、kill switch、多租户

- **离线状态机**：`DISABLED（默认）→ LOCAL_ONLY（无网可用）→ DEGRADED（云失败，队列化非紧急任务）→ ONLINE`；队列有 TTL（24 h）与容量上限（32 条），不重试风暴（指数退避 + 抖动 + 熔断）。
- **审计**：`audit.jsonl` 追加写 + `prev_hash` 链；记录 `request_id`、事件 ID、`redaction_id`、模型/供应商、prompt hash、token 数、工具调用、审批人/因子、结果、耗时；轮转 4×1 MB。
- **kill switch**：`xr-ai kill` / `uci set xr_ai.enabled=0` → 停止进程、删除 socket、撤销 nft 出站规则、取消定时任务；1 s 内生效并可验证（`ss -lntp` 无监听、`nft list` 无 daemon 规则）。
- **多租户**：`owner / family / guest / iot` 四个租户标签；每个请求携带租户，工具结果与 RAG 分片按租户过滤；审计记录租户；**禁止跨租户上下文拼接**；访客租户默认只读且不可见其他租户统计。

### 4.8 代码级不变量（实现必须断言，Review 必须逐条检查）

| ID | 不变量 | 失败处理 |
|---|---|---|
| I1 | 任何出站请求必须携带 `redaction_id`，且 payload 通过字段白名单校验；未脱敏/含禁用字段 → 拒发 | fail-closed，记审计 |
| I2 | 写操作只能经 `plan → schema → diff → 审批或预授权 → apply → rollback_timer`；不存在第二条写路径 | 编译期/运行时断言，违反即 abort |
| I3 | 工具调用必须有请求级 capability token（绑定 tenant+scope+nonce+TTL）；参数按 JSON Schema 校验，`additionalProperties=false` | 驳回并记 `tool_denied` |
| I4 | 模型输出永不执行：无 `eval`、无 shell、无模板渲染、无动态代码加载；只做数据解析 | 代码扫描 + 单测 |
| I5 | 密钥不进入 prompt/context/audit 明文；`secrets_read()` 返回内存副本并在使用后清零 | 单测 + 运行时哨兵 |
| I6 | 默认阻断出站：仅白名单域名/端口，且 daemon 不可访问 LAN 内其他主机 | nft 规则 + 启动自检 |
| I7 | 预算先行：请求/token/并发/CPU 四类计数器在发送前检查，达上限直接拒；提升上限需人工 | 计数器不可被模型/工具修改 |
| I8 | `enabled=0` 后 1 s 内无 socket、无定时器、无遥测导出、无出站 | 集成测试 |
| I9 | 不可信数据必须打 `untrusted` 标签且只进 data 槽；纯数据任务工具集为空 | prompt 组装断言 |
| I10 | 未确认变更在 T=300 s 内自动回滚；快照必须在 apply 前校验可读 | 定时器 + 快照校验 |
| I11 | 审计先写后回：响应返回前必须已落盘（或落内存队列并 fsync 批次） | 顺序断言 |
| I12 | 无网时只读诊断 + 本地检索 + 规则引擎必须可用（`offline_capable=1`） | 断网集成测试 |

---

## 5. AI 工作流引擎与原路由/代理功能的融合

### 5.1 流水线（与现有 `npu-moonshot`/`dae`/`banIP` 栈对接）

| 阶段 | 触发/实现 | 预算 | 门禁 |
|---|---|---|---|
| ① 事件 | hostapd/usteer ubus、`logd` 增量、debugfs 1 Hz、nft/conntrack 差值、`dae` REJECT 日志 | ≤ 600 事件/min | 去抖 3 s、同类合并 |
| ② 本地筛查 | ARM 规则（MVP）→ NPU AOT 槽（M2）；`score` + `reason_codes` | ≤ 50 µs / ≤ 2 µs | `score < T` 不出网 |
| ③ 上云 | 仅 `score ≥ T`，上下文 ≤ 32 KB，脱敏后发 | ≤ 20 次/h、≤ 2 并发、30 s 超时 | I1、I7 |
| ④ 结构化建议 | JSON Schema + evidence | ≤ 16 KB 响应 | 见 §4.5 |
| ⑤ 本地验证 | verifier 重读 debugfs/ubus/nft 指标；写操作额外做前置条件探测 | 1–10 ms CPU | 数值不符即降级 |
| ⑥ 审批/执行 | 人工（PIN+TOTP）或窄预授权；ucode uci / nft JSON | ≤ 300 ms | I2、I10 |
| ⑦ 复盘 | audit + B1–B7/B3 指标对照，形成「建议 → 结果」样本，回流 M2 训练集 | 离线批处理 | 数据脱敏后出网 |

与 PR #469 生态的具体衔接：`dae` 的 DIRECT/代理判定日志作为事件源与「慢」的候选解释（对 `config.dae` 只读）；`banIP` 作为封禁执行器（当前树缺 FastTable 内核 transport，先走 nft set，后接 FastTable【已核实：npu-moonshot README】）；SmartDNS 只取聚合命中率，不出查询全文；Lucky/Tailscale/EasyTier/WireGuard 的端口与隧道变更一律列入「高风险动作」，AI 只能生成 plan，不得自动改。

### 5.2 三个端到端 MVP

**MVP-1 · 只读根因诊断（Tier 1）**：触发 = 用户提问或 usteer/hostapd 事件聚合后 `score ≥ 70`；流程 = 去抖 → 本地规则筛查 → 上下文（NDBG + hist + 客户端前 10 名 + dmesg 尾部 20 行）→ 云端 1 次 → schema 校验 → verifier → LuCI 卡片（Top-3 原因 + 证据 + 自助步骤）。
- 预算：≤ 6 次/h；~2.5K in / 700 out ≈ 0.005 美元/次（假设 in \$1/M、out \$3/M）【强推算】；CPU 0.2 s；p50 墙钟 8 s。
- 门禁/回滚/失败：只读工具集，I1/I3/I4/I7/I9；无写操作故无回滚；误诊 → 卡片标注置信度与证据，可「一键导出诊断包」。

**MVP-2 · 安全分诊 + banIP 候选（Tier 3，半自动）**：触发 = nft/banIP 命中突增、`dae` REJECT 率异常、新 MAC 扫描、FastTable 统计（待 transport）；流程 = 本地阈值筛查 → 云端分诊（攻击类型/误报可能性/建议 TTL）→ verifier 反向探测（保护网关/DNS/管理网段）→ 候选列表 → 人工一键或窄预授权自动封禁 → TTL 到期自动解封。
- 预算：≤ 12 次/h；~2K/500 token；CPU 0.3 s；时延 ≤ 10 s。
- 门禁/回滚/失败：默认人工；预授权仅「同 /24 重复 ≥ N 次且 TTL ≤ 60 min」；误封率门槛 < 0.5% 超限退回纯建议；回滚 = TTL 过期 + `unban` + 审计，封禁前保存原 nft set 快照。

**MVP-3 · 配置变更生成/校验/应用/回滚（Tier 2）**：触发 = 用户意图（如「给访客网络加 2.4G SSID 并限速 20 Mbps」）；流程 = 云端生成 plan（UCI 操作列表 + diff + 前置条件 + 快照）→ schema/选项白名单/冲突检查（IP 重叠、频段非法、防火墙自锁）→ PIN+TOTP 审批 → ucode 应用 → 探针（管理面可达、WAN 通、Wi-Fi 起）→ 300 s 内无确认自动回滚。
- 预算：≤ 5 次/日；~3K/800 token；CPU 0.5 s；时延 ≤ 60 s。
- 门禁/回滚/失败：I2/I10 全量；高风险动作（开 WAN 端口/关防火墙）二次确认；禁止触碰 mtd/`fw_setenv`（沿用 HL-02/HL-08）；回滚 = UCI 快照 + `uci revert` + 网络级快照（`/tmp`）+ 串口/SSH 兜底。

### 5.3 路线图（与 Phase 0–3 对齐）

| 阶段 | 周期 | 交付 | 退出条件 |
|---|---|---|---|
| R0 本地只读 | 1–2 周 | 事件源 + 规则筛查 + LuCI 卡片（无云） | 断网可用；空闲 CPU ≤ 0.3% |
| R1 网关骨架 | 2–3 周 | `xr-ai-gw`（ubus/UDS/CLI）+ 脱敏 + 本地 BM25/FTS + 审计 + kill switch | I1/I5/I6/I8/I11 通过单测 |
| R2 云端只读 | 3–4 周 | MVP-1 + 预算器 + 供应商 fallback + schema/verifier | 误报可量化；token 成本 ≤ 目标 |
| R3 写能力 | 4–6 周 | MVP-3 plan/审批/回滚 + 高风险清单 + 双因子 | 回滚演练 100% 成功 |
| R4 半自动与闭环 | 6–8 周 | MVP-2 窄预授权 + M2 NPU 微模型（影子模式） | 误封率 < 0.5%；影子一致率 ≥ 95% |

### 5.4 度量（上线前定义基线，上线后每周复盘）

| 指标 | 定义 | 目标（建议） | 采集方式 |
|---|---|---|---|
| 诊断准确率 | Top-1 根因与人工标注一致率 | ≥ 70%（Top-3 ≥ 85%） | 30–50 例标注集 |
| MTTR | 告警到恢复的中位时间 | 相对基线 −30% | 事件时间线 |
| 误封率 | 误封数/总封禁数 | < 0.5% | 人工抽检 + 申诉 |
| 云端 token 成本 | 月 token 与费用 | ≤ \$10/月（Tier 1） | 审计聚合 |
| CPU 占用 | 空闲/事件时单核占比 | 空闲 ≤ 0.3%，事件 ≤ 0.5 s | `/proc`/cgroup |
| 离线可用性 | 断网下核心功能可用比例 | 100%（只读诊断/检索/规则） | 断网演练 |
| 用户干预率 | 审批次数/建议次数 | ≤ 20%（Tier 1 应接近 0） | 审计 |
| 数据出网合规率 | 含禁用字段的请求数 | 0（硬红线） | 脱敏哨兵 |

---

## 6. 云侧/模型选型原则与默认部署形态

### 6.1 角色分工

- **大模型（云端）**：规划、解释、多步工具编排、配置生成。默认档位选「原生 tool calling 可用」的模型（Hermes 实测结论：能否驱动取决于原生 tool calling 而非参数量【已核实参考】）。
- **小模型（端侧）**：不做对话。做分类/打分/筛选/实体抽取，形态为 int8 树/逻辑回归（M2）。A53 上跑 1B 级 GGUF 的吞吐预计 < 2 tok/s【推测】，不具备对话可用性，不纳入默认方案。
- **Embedding**：默认**本地**（MVP 用 BM25/FTS5 词法检索；进阶可用 sqlite-vec + 小型静态向量表）。云端 embedding 作为可选加速，需显式开启且文档内容需先脱敏（配置/知识库本身可能含 SSID/内网地址）。
- **Reranker**：只在「云端 embedding 已开启」且候选 > 8 时使用，且仅对 top-8 重排，受预算器约束。

### 6.2 提示词/上下文预算（默认）

| 组成 | 预算（token） | 策略 |
|---|---|---|
| 系统提示（策略 + 工具清单）+ 租户约束 | 400–600 | 随包版本化、hash 入审计；租户约束来自 `policy.json` |
| 结构化指标快照 | 400–600 | 指标优先、表格化、单位固定 |
| 日志摘录 | 200–400 | ≤ 20 行、按类别白名单、单行 ≤ 200 字符 |
| RAG top-3 片段 | 400–600 | 片段 ≤ 200 token，带 `doc_id#chunk` |
| 用户问题 | ≤ 100 | 超长截断并提示 |
| **输入合计** | **≤ 2000** | 超预算先砍日志、再砍 RAG、最后砍指标（指标不砍） |
| 输出上限 | ≤ 600 | schema 约束 + `max_tokens` |

### 6.3 缓存、批处理与输出 schema

- **缓存**：`(event_signature, tenant) → suggestion` 本地缓存 TTL 1 h（命中即省一次调用）；provider 侧 prompt prefix 缓存（若供应商支持）；RAG 检索结果缓存 10 min。
- **批处理**：日志摘要按 5–15 min 窗口聚合；同类事件在 3 s 去抖窗口内合并；非紧急任务进离线队列（TTL 24 h）。
- **输出 schema（示例）**：`{"schema_version":"1","request_id":"...","verdict":"root_cause|config_plan|security_triage|summary|abstain","confidence":0-100,"evidence":[{"metric":"...","value":"...","source":"ndbg|hist|uci|nft","window":"..."}],"root_cause_candidates":[{"id":"...","likelihood":0-100}],"proposed_actions":[{"tool":"plan_uci|ban_ip","args":{...},"risk":"low|high","rollback":"..."}],"needs_approval":true,"abstain":false}`，`additionalProperties=false`。

### 6.4 MCP 与多供应商

- MCP **可选、不依赖**：设备侧只作为「MCP server（只读工具）」或「MCP client（调用外部只读资源）」；协议为 JSON-RPC 2.0，工具描述静态签名、运行时不可变【已核实：MCP spec】。云端 agent 若经 MCP 调用设备，仍受 I3/I6 约束（能力 token + 白名单）。
- **多供应商回退**：`providers[]` 按优先级排列（不同 base_url/model/key），每家有独立预算、超时、熔断；连续失败切换下一家；全部失败 → `LOCAL_ONLY`。
- **模型固定**：审计记录 `model` 与 `prompt_version`；升级模型视同变更，需要审批与回归样本。

### 6.5 默认部署形态（Tier 0–3）

| Tier | 默认 | 能力 | 开启方式 | 安全门禁 |
|---|---|---|---|---|
| **Tier 0 无云** | ✅ 出厂默认 | 本地规则筛查、只读诊断、本地检索、NPU 微模型（影子） | 默认即为该状态 | 无出站 |
| Tier 1 云端只读 | ⬜ | MVP-1 对话诊断、日志摘要、知识库问答 | `uci set xr_ai.cloud=1` + key | I1/I3/I7/I9，只读工具集 |
| Tier 2 云端写 | ⬜ | MVP-3 配置 plan + 审批 + 回滚 | 再设 `xr_ai.write=1` + PIN/TOTP | I2/I10，高风险动作二次确认 |
| Tier 3 半自动策略 | ⬜ | MVP-2 窄预授权封禁、M2 模型热替换 | 再设 `xr_ai.preauth=<profile>` | 窄类 + TTL + 误封率门槛 + 一键关闭 |

一句话默认策略：**默认关闭云 AI，仅启用本地只读诊断与本地检索；云端能力显式开启、逐级解锁、随时一键关闭。**

---

## 7. 待实测清单（Phase 0 校准项）

1. A53 实际运行频率（OPP 上限 1.25 GHz，`cpufreq` 受 `/etc/config/cpufreq` 约束）与 4 核可用算力【已核实 OPP 表：`target/linux/airoha/dts/an7581.dtsi`】。
2. 设备 DDR 容量与可用内存（本仓库 DTS 未固定 memory 节点，需实机 `free`/`dmesg` 确认）→ 决定 8–12 MB RSS 目标与 FTS 缓存大小。
3. TLS 握手 + 1 KB/16 KB 记录层加解密的 CPU 时间；EIP-93（`crypto@1fb70000`）能否经 cryptodev/af_alg 服务用户态 TLS【待实测】。
4. NPU AOT 槽单次推理 cycles（500–800 MHz 假设，需 TR-471 计时或 `mcycle` 标定）与 debugfs 1 Hz 采样（`telemetry`/`hist`/`ndbg`）的 CPU/锁竞争成本（`recovery_mutex` trylock）。
5. 控制面端到端耗时：64 KB 日志脱敏（正则 + HMAC-SHA256，A53 无 SHA 指令）与 ucode/ubus JSON 编解码（2–4 KB 上下文）。
6. FastTable CIDR/banIP 内核 transport 尚未在树内提供，需先补通道才能评估 M3 端到端时延【已核实：npu-moonshot README】。

---

## 8. 参考（本地文件与公开来源）

**本地**
- `xr1710g_nextgen_npu_firmware_blueprint.md` §1.2/§4.2/§5.1（NPU 无 AES/SHA/NEON、SRAM 预算、代理异构分工）+ `phase2-3-whitepaper-master-spec.md` §0 C03（FastTable 16 KB Data SRAM）、§5（AOT 槽位与所有权）+ `phase1-hil-verification-report.md`（NDBG 实机输出、hot-reload 263 ms、SRAM 余量）。
- `package/utils/npu-moonshot/files/usr/share/npu-moonshot/README.md`（debugfs 节点、FastTable transport 缺失、运行期无 Flash 写）+ `dts/an7581.dtsi`（4×A53 OPP 至 1.25 GHz）、`dts/an7581-gemtek_xr1710g-ubi.dts`（EIP-93 `crypto@1fb70000` 已 okay；log_size 512 KB 见 `an7581/base-files/etc/uci-defaults/62_xr1710g-log-size`）。
- `target/linux/airoha/image/an7581.mk`（`IMAGE_SIZE := 32612k`，`kmod-crypto-hw-eip93`/`kmod-tls` 在设备包内）。

**公开**
- [MCP Specification 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25)（JSON-RPC 2.0、tools/resources/prompts、工具描述不可信与显式同意）。
- [llama.cpp server README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)（OpenAI 兼容 `/v1/chat/completions`、`response_format` json_schema、tool calling、`/metrics`）。
- [RouteLLM (arXiv:2406.18665)](https://arxiv.org/abs/2406.18665)（强弱模型路由，成本降 2 倍以上而无质量损失）。
- [FrugalGPT (arXiv:2305.05176)](https://arxiv.org/abs/2305.05176)（级联调用，最高降本 98% 的论文口径）。
- [hermes-openwrt](https://github.com/TAIPANBOX/hermes-openwrt) + [openwrt-llm-gateway](https://github.com/TAIPANBOX/openwrt-llm-gateway)（路由器侧 agent 参考实现：~200 MB RSS、25–35 s/轮、PIN+TOTP 审批、未确认变更自动回滚、受限调用方 10 次/h + \$0.50/日；设备只做代理、模型留在局域网主机）。
- [OpenWrt ubus 文档](https://openwrt.org/docs/techref/ubus)（ubus 对象/方法、rpcd JSON-RPC 与 ACL）。
- [Thoughtworks: On-device information retrieval](https://www.thoughtworks.com/en-us/radar/techniques/on-device-information-retrieval)（sqlite-vec/轻量本地检索作为端侧 RAG 形态）。
- [luci-app-picoclaw](https://github.com/LIKE2000-ART/luci-app-picoclaw)（OpenWrt 上打包轻量 AI 助手的社区实践，作为「端侧 agent 可安装性」旁证）。
