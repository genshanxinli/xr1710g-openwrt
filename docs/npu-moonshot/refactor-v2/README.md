# XR1710G NPU 重构方案 v2.0 · 文档索引

- **执行摘要（先读）**：[EXECUTIVE-BRIEF.md](EXECUTIVE-BRIEF.md)
- **完整方案（权威版）**：[xr1710g-npu-refactor-v2.md](xr1710g-npu-refactor-v2.md)（约 986 行，含五项任务整合、架构、内存、AI、路线图、B0–B10 验收、冲突裁决与证据索引）

## 五路主报告（第一轮）

1. [r1-landscape.md](reports/r1-landscape.md) — AN7581 NPU 利用方案全景（12 类 58 方案）
2. [r2-unexplored.md](reports/r2-unexplored.md) — 未开发/未发现能力与新组合（含 E1–E3）
3. [r3-extreme.md](reports/r3-extreme.md) — 10 万倍、CPU 0、物理上限与验收
4. [r4-local-ai.md](reports/r4-local-ai.md) — 端侧本地 AI 可行性与部署
5. [r5-cloud-ai.md](reports/r5-cloud-ai.md) — 云端 AI 设备端网关、工作流与安全

## 硬件追加深挖（4×A53@1.35 GHz + 2 GB）

1. [r1b-hardware-1p35g-2g.md](reports/r1b-hardware-1p35g-2g.md) — 58 方案重估、A53/NPU 分工、2 GB 版图
2. [r2b-hardware-1p35g-2g.md](reports/r2b-hardware-1p35g-2g.md) — N1–N6、Host Adaptor、64 MiB `npu_page`、利用率指标
3. [r3b-hardware-1p35g-2g.md](reports/r3b-hardware-1p35g-2g.md) — `c_base`/Tier 重算、实测 idle、cache-heavy 内存
4. [r4b-hardware-1p35g-2g.md](reports/r4b-hardware-1p35g-2g.md) — host-local LLM、1 MiB A/B、三方 AI 决策树
5. [r5b-hardware-1p35g-2g.md](reports/r5b-hardware-1p35g-2g.md) — 网关 RSS/RAG/M4、2 GB 拉满、降级与 OOM 防护

> 冲突与口径以完整方案“附录 A”为准（例如：Data SRAM 只有低 32 KiB 可用；no-map 实为约 182 MiB；AI Arena 为 1 MiB A/B；4 核合计 H_total≈6.25M；整机 c_total 不承诺 1e5×）。
