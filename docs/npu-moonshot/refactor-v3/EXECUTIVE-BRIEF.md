# XR1710G NPU 方案 v3.0 · 执行摘要

> 完整方案：[xr1710g-npu-refactor-v3.md](xr1710g-npu-refactor-v3.md)（495 行）  
> 增量报告：`../refactor-v2/reports/v3-ai-prune.md`、`v3-npu-realloc.md`、`v3-cpu-util.md`、`v3-memory-max.md`  
> 硬条件：4×Cortex-A53（默认最高 1.35 GHz）· 2 GB DRAM · 8×RV32IMAC NPU（实机解码 800 MHz）· EAGLE=1 的 8 Hart · MT7996E Wi-Fi 7 · 双 10G。

## 1. 一句话结论

**设备端运行时 AI 全部删除，保留 0 项；原 AI 预算转给确定性 NPU 数据面服务、A53 控制面/安全和 2 GB 真实工作集。** 当前源码本来没有 AI 实现，所以 v3 的“删除”是清掉 v2 设计承诺与验收项，并加构建门禁阻止回潮；不虚构已实测释放的周期或内存。

## 2. 为什么是 0 保留

- NPU 微型 AI 从未上机：无 `ai_hdr/ai_result/inference` 符号；实机 Hart6 只有遥测+AOT；`packets rx=0`；1 MiB Arena 无消费者。
- “唯一不可替代”的扫描/SYN 早检已有确定性替代：FastTable 的 SipHash-2-4 SYN-cookie + 每源 PPS 桶；模型版 0 实机、0 影子。
- A53 本地 LLM 不实用：1B Q4 约 1–5 tok/s（跨报告 2.3–4.7 / 1–2，按机型/线程）、512–1K 上下文预填约 50–200 s；3B Q4 在 2 GB 上算术不成立；夜间档独占 0.9–1.1 GiB。
- 云端网关仅常驻就占 0.002–0.005 CPU-s/s，已吃掉 clean 档 0.008 余量的 25–63%；RSS 28–48 MiB，opt-in 上限 512 MiB；树内无实现。
- 所有 AI 专属包、配置、端口、模型、密钥、RAG/embedding/M4、B8/B9 AI 验收全部退出；AOT、ACL/FastTable、L4S/AQM、eMLSR、遥测、TR-471 与策略编译器是确定性能力，明确保留。

## 3. 资源重分配（三本账）

| 资源 | v2 AI 占用 | v3 去向 |
|---|---|---|
| NPU Hart6 80 M cycles/s | AI 弹性片 ≤10% | DP 服务硬上限 80 M/s（10%）；初期只承诺 ≤3 M/s@1 Mpps；采样/时基/事件/主机批处理优先 |
| NPU 1 MiB AI Arena | 2×512 KiB 权重/结果 | `DP_Arena`：采样环 384 KiB、事件 128 KiB、重组 64 KiB、AOT/状态/聚合等；不还给 Linux |
| MIB30 | AI 门铃 | DP 命令字；MIB5/6 归 AOT；MIB7/8/9 空置 |
| 64 MiB N6 `npu_page` | P2 可选 | **取消**；64 MiB 留给 host，不锁定 |
| CPU 常驻 0.002–0.005 CPU-s/s | `xr-ai-gw` | 不新增；四核完整用于控制面/安全/观测 |
| 1B 夜间档 CPU/RSS | 100–512 CPU-s/次、0.9–1.1 GiB | 删除，不进入默认档 |
| Linux 300 MiB AI 预算 | 网关/RAG/缓存/embedding | 191 MiB 确定性表/环 + 109 MiB 有真实工作集的 page cache |

## 4. 关键挂载点与修正

- **NPU**：H2 在 600 kpps 延迟型 AQM 下约 89.5% 占用，禁止再加每帧 MMIO/锁；新工作只进 H6 的 S2 或 H3 批处理。H6 DP 总预算 ≤80 M/s，单 chunk ≤4,000 cycles。
- **DP_Arena 前置**：原栈断言 `__stack7<=0x84180000` 不防覆盖 Arena；必须加 `__stack7<=0x84040000` 与 `__image_end<=0x84040000`。当前 EAGLE 构建栈顶约 `0x84037440`，仍有余量。
- **CPU**：4 核不隔离，不用 `isolcpus/nohz_full/rcu_nocbs`；保留现有 `qdma-irq-affinity`；RPS/RFS 默认关。cgroup 四分账 `sys/ctl/obs/batch`；clean `U_cp≤0.008`、混合≤0.40、压力≤1.60，压力档留 60% 余量；未归因忙时≤0.002/0.03/0.12；100% busy 判失败。
- **内存口径**：no-map **182.09 MiB**；`MemTotal` 不是 1,866（只是 2048−182 的算术值），扣除内核启动保留后初算 **≈1,813.91 MiB**，以 `/proc/meminfo` 实测定案；所有 page cache 行随实测值平移。
- **page cache**：必须用 `Cached−Shmem−Dirty−Writeback`，并以 `mincore` 驻留≥95% 证明；tmpfs 不计成绩。A/B/C 三档合计均严格 2,048 MiB；page cache 上限 `min(F,256)`（F=实测可读文件字节；UBI 439 MiB、rootfs≈29 MiB）。A/B 保留 882.60/520.75 MiB free，不追求 97%；C 为 opt-in 取证档，须 F≥256 且有真实 409.26 MiB pcap 消费者，才要求物理占用约 97%、MemFree≤54.42、MemAvailable≥350。
- **其他修正**：当前内核 `CONFIG_PSI`、`CONFIG_CPU_IDLE` 未编译，PSI/C-state 门禁改用 `allocstall/pgsteal_direct/ksoftirqd/softnet` 或另行重编；conntrack 内核默认 65,536，400k/512k 必须显式配置；N6 的“低窗>30% 打崩 DMA32”论证不成立（全 2 GiB 同属单 ZONE_DMA）。

## 5. 验收矩阵变化

- **B0–B7**：保持；所有“AI 开/关不退化”改为“DP 开/关不退化”；B0 仍只对 `c_dp` 承诺 1e5×，整机 `c_total` 如实报告（H_total≈6.25 M；5 Mpps≈1.30，64B 线速≈0.47）。
- **B8 去 AI**：源码/镜像/配置/进程/端口/API 中 AI 产物为 0；`DP_Arena`/`DPR3` 白名单；MIB30 仅 DP 语义；无模型/权重文件；AOT 与规则继续工作。
- **B9 CPU 控制面**：clean/混合/压力三档 `U_cp`、`U_cp^eff`、未归因忙时、逐核、调度 p99、软/硬中断、频率、温度。
- **B10 内存**：三档预算、page cache=`min(F,256)`、MemAvailable、OOM/direct reclaim/kswapd/allocstall、无 swap/ZRAM；C 才要求 97%。
- **B11 NPU DP**：P1 子集 D0–D7、D9、D12；P2 扩展 D8、D10、D11；`U_eff`、`U_dp`、BYPASS 行为、消费率；任何无消费者服务自动停。

## 6. 路线图与立即动作

| 阶段 | 周期 | 目标 |
|---|---|---|
| P0 | 1–2 周 | 去 AI 断言；测 MemTotal/逐核/IRQ；DP v1（时基/采样/事件）；主机批处理 A/B；加栈边界断言 |
| P1 | 3–5 周 | B0–B7 保持；DP WQ/重组/自源/AOT/隧道批处理；cgroup 四分账；大表/page cache 预热；B8/B9/B10/B11-P1 首轮 |
| P2 | 6–8 周 | QUIC/聚合/老化（有消费者才开）；airtime；npu_binary 3 MiB 缩容验证（MIB10 仍在窗口内）；`npu_dma`/qdma 复核；B11-P2 |
| P3 | 8–10 周 | 72 h soak；故障注入；温度/功耗；运行手册与回滚 |

**立即做**：① 加 `__stack7/__image_end<=0x84040000`；② 测 `/proc/meminfo` 定案 MemTotal；③ 测 H2/H5 占用与 H3 批处理；④ 建 cgroup 四分账；⑤ 实测 F 后用只读语料预热 page cache，并做“目标降 64 MiB 看 MemFree 是否近似升 64 MiB”的反例检查。

## 7. 不做/不写进承诺

- 不写“去 AI 给 Linux 释放了 1 MiB”“NPU 利用率大幅提高”“NPU 接管 ACL/L4S”“64 MiB N6 提升内存利用率”“NPU 做 AI/LLM/TLS”。
- 不把整机、建流、housekeeping、DP 采样塞进 `c_dp` 后宣称 10 万倍；不把 busy% 当利用率；不靠 tmpfs、swap、ZRAM 或空闲数字冒充“2 GB 拉满”；不为利用率保留无消费者轮询。
- 未实测前不承诺 `npu_binary` 回收 7/8 MiB、`npu_dma` 回收 4 MiB、qdma 回收 16 MiB；这些是 P2 验证项，不是基线。
