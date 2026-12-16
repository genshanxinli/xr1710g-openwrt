# XR1710G NPU 重构方案 · 执行摘要（v2.0）

> 完整方案：[xr1710g-npu-refactor-v2.md](xr1710g-npu-refactor-v2.md)（约 980 行，含全部证据、验收与冲突裁决）  
> 子报告：`reports/r1…r5`、`reports/r1b…r5b-hardware-1p35g-2g.md`  
> 硬条件：4× Cortex-A53 @ 默认最高 1.35 GHz；DRAM 2 GB；8× RV32IMAC NPU @ 实机 800 MHz；MT7996E Wi-Fi 7；双 10G。

## 1. 五句话结论

1. **NPU 是“有状态数据面协处理器”，不是通用算力或 AI 加速器。** 8×RV32IMAC@800 MHz 峰值仅 6.4 G 发射槽/s，无 FPU/NEON/加密；10G 线速底座是双 PPE FOE（16K 表项）+ QDMA/SOE，NPU 做 4-Patch、L4S/AQM、ACL、分片/隧道、遥测、eMLSR、AOT。
2. **10 万倍只在一个口径成立**：同机实测基线 `c_base≥5,000 cycles/pkt` 时，CPU 受限稳态数据面的 `c_dp≤0.05 cycles/pkt`。整机吞吐、整机每焦耳吞吐、通用算力、绝对零指令/零功耗都不成立。1.35 GHz 下简单 1518B 转发可能已线速，1e5× 只能落在 64B/NAT/隧道/AQM 等 CPU 受限路径。
3. **CPU=0 实现为 ZC0**：稳态已建流每包 CPU 0 指令、0 唤醒、0 中断、0 skb；clean 档 `idle≥99.8%`（实测空载 99.884%；4 核合计 H_total≈6.25M cycles/s、单核等效 1.56M），只承诺 ZC0 时最低 99.5%；不是绝对 0 指令/0 功耗。
4. **本地 AI 主算力是 A53，不是 NPU**：4×A53@1.35 GHz NEON 估算 10.8–21.6 GMAC/s，是 NPU 10% Hart6 预算（22.9 MMAC/s）的数百倍；NPU 只做 ≤32 KiB/≤100K MAC 的确定性微型旁路。2 GB 可装 1B Q4（1–5 tok/s、预填 50–200 s/512–1K ctx，只夜间独占），3B Q4 不成立。MVP-2 扫描/SYN 早检是 NPU 唯一不可替代项。
5. **云端 AI 只能做控制面**：M1 云端推理+端代理、M2 云训练+NPU/端小模型、M3 云产策略+本地 PPE/NPU 执行，2 GB 另加 M4 LAN 边缘代理。默认 Tier 0 无云；云端 AI 不能让 CPU 为 0，自动调用默认 ≤6 次/h、硬上限 18 次/h；写操作只能 `plan→schema→diff→审批→apply→rollback`。

## 2. 重构架构（NPU-First / Zero-CPU）

- **H-Plane 硬件快路径**：PPE FOE/QDMA/SOE 做已知流 L2/L3/NAT/PPPoE/VLAN/IPsec，0 CPU；功劳不记 NPU。
- **N-Plane NPU**：Hart1/2/3/4 守 Wi-Fi RX/TX/TX Done/refill；Hart5/7 做 L4S/AQM/分片/ACL/隧道/TR-471；Hart6 在弹性片（默认 ≤10% Hart6，chunk≤4K cycles，可降 0）做遥测+AOT+微型 AI；Hart0 巡检/自愈。**不重排 EAGLE Hart 绑定**。
- **C-Plane A53**：Linux、Wi-Fi 管理、路由/DHCP/DNS/文件系统、TLS/代理、A53 本地 AI/RAG、`xr-ai-gw`、策略编译器；CPU 是按需服务处理器。
- **XNR + 策略编译器**：服务清单/预算/单一 owner/静态断言；批量命令环+单 doorbell、Q8 事件聚合（≥64 条或 ≥10 ms 才通知）、AOT/AI watchdog/fallback；一条策略编译成 PPE/NPU/AOT/AI/云网关门禁。
- **内存纪律**：SRAM 热状态，DRAM 冷状态/模型。EAGLE Buffer SRAM 已用 487,008/491,520 B（余 4,512 B，守卫后 416 B），**不新增表**；Data SRAM 只有低 32 KiB 可用（高 32 KiB 是别名）且已满，共享表已迁 DRAM；首版 AI 用 2 MiB 窗口内 **1 MiB A/B Arena**（2×512 KiB，每 Bank 4 KiB header + ≤504 KiB 权重 + 4 KiB 结果），不占 AOT 槽；8 MiB 预留/64 MiB `npu_page` 只作 P2 待测/可选。

## 3. 关键数字与内存“拉满”

| 项 | 结论 |
|---|---|
| NPU 主频/缓存 | 固件按 PLL 配置位解码 800 MHz（telemetry 同源，未独立标定）；I$/D$ 8 KiB/核，64 B 行，不监听 DMA |
| 10G 线速 | 64B=14.881、256B=4.529、512B=2.350、1518B=0.813 Mpps |
| 单包上限 | 8 Hart 聚合 64B 仅 430 发射槽/包；NPU 单帧成本数百–上千 cycles，**64B 10G 必须 PPE 直通，NPU 不能扛逐包重活** |
| 1e5× 代数 | `c_total = c_dp + F·c_flow/pps + H/pps`（H 为 4 核合计）；5 Mpps、H_total≈6.25M、c_flow=20k、c_dp=0.05：即使 F=0，`c_total≈1.30`（相对 5,000 约 3.8×10³×）；64B 线速无新流≈0.47（约 1.06×10⁴×）；**整机不承诺 1e5×** |
| 2 GB 实账 | DTS no-map≈**182 MiB**（含 npu_pkt 44、npu_txpkt 64、npu_ba 2、npu_dma 12、npu_binary 10、QDMA 48、ATF 等），Linux 可见≈1.82 GiB；NPU 仅直接寻址低 1 GiB 窗 |
| 内存拉满目标 | Linux 可见 MemTotal≈1,866 MiB；clean 档 MemFree≤55 MiB、`(MemTotal−MemFree)/MemTotal≥97%`、page cache≥933 MiB（≈50%）、MemAvailable≥300 MiB（推荐≥600）；1B 夜间档 MemAvailable≥300 MiB；`allocstall_* = pgsteal_direct = oom_kill = 0`；无 swap/Flash、无 zram（首版） |
| 1B Q4 夜间档 | RSS 0.9–1.0 GiB（Llama-3.2-1B 级；通用 1B 权重 0.52–0.60 GiB），`memory.max≤1400M`、`cpu.max≤50%`、`-t 2`；运行前卸载索引/embedding；退出后恢复 clean 门禁 |
| 2 GB 不可否认的边界 | 3B Q4 权重 1.57–1.78 GiB、含 KV 1.64–1.85 GiB、含运行时 1.73–2.00 GiB，**算术上不成立**；1.5B Q4 仅独占边界；不为“拉满”常驻 anon/LLM |
| P2 可选 N6 | 64 MiB `npu_page`@0xBC000000（低 1 GiB 顶，预留率~24%），需 DTS/驱动/低窗 DMA 压力实测；**`有效字节/预留≥10%/60s` 才保留**，未消费即缩容 |

## 4. 路线图与门禁

- **P0 真值（1–2 周）**：同机 `c_base/c_dp`、2×2 消融（FOE×NPU）、PC/HPM/PLIC 采样、E1 DRAM 越界回环、1 MiB Arena 读回、A53 1.35 GHz/2 GB + `/proc/uptime`/PSI 基线。
- **P1 ZC0 核心（3–5 周）**：批量 mailbox/Q8、CPU 唤醒抑制、服务 manifest、1 MiB A/B Arena、B0/B10；退出：`c_dp≤c_base/1e5`（CPU 受限、低 churn）、clean idle≥99.8%、IRQ≤100/s、72 h 零 WDT/SRAM 泄漏。
- **P2 本地 AI + 只读云 AI（4–6 周）**：A53 MVP-0/1/3 基线、NPU MVP-2、`xr-ai-gw` Tier0/1、脱敏/审计/kill switch、RAG 只读 mmap、B10 内存门禁。
- **P3 闭环与规模化（6–8 周）**：M3 策略编译、M2 蒸馏、M4 LAN 代理（四类跨租户渗透测试）、可选 N6/8 MiB/单 Hart 重启/自源帧；不阻塞前两阶段。
- **立即做**：①冻结 EAGLE 基线测 `c_base/c_dp`；②补齐 PC/HPM/PLIC 与 meminfo/PSI 采样；③落 1 MiB A/B Arena 并验缓存一致性；④Q8 批量通知/去逐包打印锁；⑤并行跑 A53 MVP-0 与只读 `xr-ai-gw`；⑥验证 2 GB 拉满工作点与 1B 夜间档资源释放。

## 5. 不写进验收/宣传

- 整机全部指标 10 万倍、整机效率 10 万倍、ARM 绝对 0 指令/零功耗、NPU 取代 ARM 跑 TLS/路由/文件系统、8 核 NPU 扛 10G 64B 全特性、NPU 跑 LLM/大视觉。
- 不把 PPE/SOE 的工作记到 NPU；不在未实测前承诺 NPU 写 FOE、8 MiB 扩展、host-pinned 大模型；不把云端/LLM 输出送进数据面；不默认开启云端 AI 或常驻本地 LLM。

> **最终交付**：完整方案见 [xr1710g-npu-refactor-v2.md](xr1710g-npu-refactor-v2.md)；五路主报告与五份硬件追加报告在 `reports/`。
