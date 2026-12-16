# XR1710G NPU 方案 v3.0 · 去 AI 化与极限有效利用率

- **执行摘要（先读）**：[EXECUTIVE-BRIEF.md](EXECUTIVE-BRIEF.md)
- **完整方案（权威版）**：[xr1710g-npu-refactor-v3.md](xr1710g-npu-refactor-v3.md)（495 行；AI 清零、NPU DP 服务、CPU 控制面、2 GB 三档预算、B0–B11、风险与路线图）

## 四份增量报告

1. [v3-ai-prune.md](../refactor-v2/reports/v3-ai-prune.md) — AI 价值复核、0 保留裁决、8 层删除清单、回收账本
2. [v3-npu-realloc.md](../refactor-v2/reports/v3-npu-realloc.md) — Hart/表/DRAM 预算、DP 服务、DP_Arena、MIB30、N6、D0–D12
3. [v3-cpu-util.md](../refactor-v2/reports/v3-cpu-util.md) — 4 核调度、cgroup、CPU 有效利用率三档门禁、频率/热
4. [v3-memory-max.md](../refactor-v2/reports/v3-memory-max.md) — no-map 逐项、MemTotal 修正、三档 2048 MiB 预算、M1–M10

## 与 v2 的关系

- v2 保留为硬件证据与历史方案：[refactor-v2/xr1710g-npu-refactor-v2.md](../refactor-v2/xr1710g-npu-refactor-v2.md)。
- v3 对 AI、资源重分配、CPU/内存/NPU 利用率与验收矩阵作出新裁决；冲突时以 v3 为准。
- 硬件事实、ZC0、1e5× 只适用于 `c_dp`、EAGLE 8 Hart 绑定等已核实约束继续有效。

## 必读修正

- 运行时 AI 保留 **0 项**；当前源码本来没有 AI 实现，删除的是设计承诺与验收项，并加构建断言防回潮。
- 1 MiB AI Arena 改 `DP_Arena`；MIB30 改 DP 命令字；64 MiB N6 **取消**。
- no-map **182.09 MiB**；`MemTotal` 不是 1,866，初算 **≈1,813.91 MiB**，以 `/proc/meminfo` 实测定案。
- `page cache` 用 `Cached−Shmem−Dirty−Writeback` 并以 `mincore` 驻留证明；tmpfs 不计。A/B/C 上限均 `min(F,256)`；A/B 不追求 97%，C 仅在 F≥256 且有真实 409.26 MiB pcap 消费者时拉满。
- 当前内核 `CONFIG_PSI`、`CONFIG_CPU_IDLE` 未编译；PSI/C-state 门禁改用替代量或另行重编。
- 1e5× 仍只对 `c_dp`；整机 `c_total` 按 4 核合计 H_total≈6.25 M cycles/s 如实报告，5 Mpps 约 1.30、64B 线速约 0.47。
