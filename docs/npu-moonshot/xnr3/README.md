# XR1710G NPU 重构方案 v3.0（XNR-3）· 文档索引

- **执行摘要（先读）**：[`EXECUTIVE-BRIEF.md`](EXECUTIVE-BRIEF.md)
- **完整方案（权威版）**：[`xr1710g-xnr3-refactor-v3.md`](xr1710g-xnr3-refactor-v3.md)（含事实校准、18 类 153 条全景、Top 14 未开发点、10 万倍/效率/CPU 0 口径与迁移矩阵、2 GB 预算与 A-max/B-max 拉满档、XNR-3 蓝图、B0–B12、路线图、冲突裁定）

> 说明：本目录是独立交付的 XNR-3 版本（v3.0）；`docs/npu-moonshot/refactor-v3/` 另有并发写入的 v3 稿，两者路径分离。请以本目录的 [`xr1710g-xnr3-refactor-v3.md`](xr1710g-xnr3-refactor-v3.md) 与本目录 `reports/` 为准；本交付未改动另一目录。

## v3 子报告

| 文件 | 内容 |
|---|---|
| [`reports/t1-landscape-v3.md`](reports/t1-landscape-v3.md) | 任务 1：18 类 153 条 NPU 利用方案全景（含 EIP-93/SOE/TRNG/PPE/WiFi 边界、上游状态、证伪 Z1–Z10、待开发 Top 12） |
| [`reports/t2-unexplored-v3.md`](reports/t2-unexplored-v3.md) | 任务 2：44 候选→14 Top（T1–T14）未开发能力、逐条最小实验、EIP93/kTLS/SOE/TRNG 专项、F1–F22 证伪、P0 三实验 |
| [`reports/t3-zerocpu-v3.md`](reports/t3-zerocpu-v3.md) | 任务 3：指标/公式/c_total 算例（含 Λ_ctl·c_ctl、λ_IRQ,dp/sys、I_task/I_lp）、迁移矩阵 M01–M29、ZC0/ZC1/ZC2/绝对零四口径、架构/5 机制、Tier0/测试矩阵/路线图 |
| [`reports/t4-memory-v3.md`](reports/t4-memory-v3.md) | 任务 4：2GB 物理账本/MemInfo 语义/真缓存上限、A/B/C 三档预算、参数/PSI 替代、NPU 增量裁决、B10 |
| [`reports/mem_budget.py`](reports/mem_budget.py) | 内存账本与门禁脚本：`dts` / `budget` / `check --profile A|B|C|Amax|Bmax` |
| [`reports/t5-source-audit-v3.md`](reports/t5-source-audit-v3.md) | 源码/固件/实机审计：60 项证据、T5-01~T5-20 修正、新能力 Top 10、HIL 清单、复现命令 |
| [`reports/t6-external-v3.md`](reports/t6-external-v3.md) | 外部情报：官方/上游/社区来源、40 条 URL、v2 冲突 C1–C13、未检索到项 |

## 关键裁定（详见主文档附录 A）

- **1e5×** 只成立于稳态 FOE-hit 数据面的 `c_dp` 与同口径 CPU 动态能耗：`c_base≥5,000` 且 `c_dp≤0.05`；整机 `c_total = c_dp + s_slow·c_base + F·c_flow/pps + Λ_ctl·c_ctl/pps + H_total/pps` 必须如实报告；当前 H_total≈6.25M 下 5 Mpps 约 `1.30 cycles/pkt`（≈3.8×10³×），不承诺整机 1e5×。
- **CPU 0** 分四级：ZC0 数据面（已建流每包 0 ARM 触碰，承诺）、ZC1 控制面按需（批量/租约，可测非零）、ZC2 clean-idle（`I_task≥99.8%`；真正低功耗还需补 CPU_IDLE/PSCI/idle-states 的 `I_lp`/墙插 A/B）、绝对零（不成立）；新流安装单独为可选 `ZC-flow`（P1 研究）。
- **2 GB**：no-map 精确 182.09 MiB，MemTotal 预算≈1,822 MiB（实机为准）；真文件缓存受 439 MiB UBI 限制；A/B/C 默认档 + **A-max/B-max 拉满档**（有界环 1,175/907 MiB，MemFree≈55 MiB，物理占用 97.0%，MemAvailable≈372/319 MiB）。
- **归属**：PPE 负责已知流转发；NPU 负责 Wi-Fi/慢路径；EIP-93 仅内核 crypto API lookaside（无 GCM/ChaCha/kTLS/XFRM packet offload，不是 NPU）；SOE 当前树不可用（仅 RFC/分支）；NPU 写 FOE 现状是 host 构造 80 B + HWNAT mailbox，不是自主装流。
- **v3 默认裁剪运行时 AI**：NPU 微 AI、本地 LLM/RAG、云网关不进默认镜像/验收；C 档夜间 1B 仅隔离维护窗口；1 MiB Arena 冻结。
- **当前状态**：无 c_base/c_dp 实测、CPU_IDLE/PSI 未开、telemetry 包计数未接通、MemTotal 未实测；Zero-CPU Certificate = FAIL/未签发；P0 先做真值标定。

> 与 v2 的关系：v3 不修改 `refactor-v2/` 历史文件；v2 中 MemTotal 1,866、L2 512K、Cached≥933、PSI 可直接用、CPU 深睡已可执行、EIP93 漏项、AI 双层等口径已在 v3 附录 A 逐条修正。
