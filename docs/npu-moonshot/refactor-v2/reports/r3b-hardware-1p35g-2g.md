# R3b — 1.35 GHz + 2 GB 条件下的重算：A53 算力、`c_base`、内存拉满与 Tier 重核

> 追加报告（对应 lead 的硬性条件：**4×Cortex-A53 默认最高 1.35 GHz（stock 1.2 GHz，1.4 GHz 仅单核/应力测试）**、**DRAM 2 GB**、**1 MiB A/B AI Arena 已定**）。
> 本文**不改 r3**，只修正/补充 r3 中与主频、功耗、内存口径相关的数字；冲突时以本报告为准，r3 的 NPU 物理上限与 Tier0 框架继续有效。
> 证据标签：**【已核实】**=本仓库源码/实机日志；**【强证据/推算】**=同族实测或已核实参数推导；**【待实测】**=需 HIL；**【推测】**=工程假设，已给敏感性。

---

## 0. 结论摘要

1. **1.35 GHz 把 A53 集群抬到 12,420 DMIPS（+3.85% vs 1.3 GHz，+12.5% vs stock 1.2 GHz）**，但 `c_base`（cycles/pkt）几乎不随主频线性增长：只有访存停顿部分按频率放大，整体约 **+2%–5% vs 1.3 GHz**；1e5× 的“分子”不是凭空多 12.5%，必须实测。
2. **1.35 GHz 使 1518B 简单软件转发在 `c_base ≤6,644` 时就能吃满 10G**；因此 1e5× 只能定义在 64B/NAT/隧道/AQM 等 CPU 受限路径，简单大包转发的整机收益只有 **1.0×–3.4×**。
3. **2 GB 的正确“拉满”是 page cache 拉满（≥1.3 GB），不是 anon 拉满**：实测空闲 7.5 h 的 `/proc/uptime` 给出 **99.884% idle（H≈1.56 M cycles/s）**；只要不跑 host 模型/容器/RAG，2 GB 反而降低回收抖动。anon 拉满会触发 direct reclaim/kswapd，直接吃掉 T0-3 预算。
4. **T0-3 必须与 flows/s 绑定**：在实测 H≈1.56 M、5 Mpps 下，`c_total ≤0.5` 只允许 **34 flows/s（ARM 建流）或 229 flows/s（NPU 建流，P1 待验证）**；`c_total ≤0.1` 需要 H≤250 k cycles/s（idle≥99.981%）且 F≤9/61（仅在 H=67.5 k 时；H=250 k 时 F=0），实测 H 下达不到。
5. **整机功耗收益比 r3 更小**：A53 4 核@1.35 GHz 动态约 **0.35–0.70 W**（28 nm 0.13 mW/MHz 推算，12 nm 折半），NPU 增量 0.1–0.3 W、2 GB DDR4 自刷新 +0.02–0.15 W，净节省仅 **−0.5%–−4%**（最坏 +0.3%），不是 −5%–−12%。

---

## 1. 证据基线更新（只列与本文有关的）

| # | 事实 | 数值/结论 | 状态 | 证据 |
|---|---|---|---|---|
| EV1 | ARM 集群与频率 | 4× Cortex-A53；DTS OPP 含 1.2/1.25/1.3/1.35/1.4 GHz，**≥1.25 GHz 标 `turbo-mode`**；stock 1.2，默认最高 1.35，1.4 仅单核/应力 | 【已核实】DTS + lead 约束 | `target/linux/airoha/dts/an7581.dtsi:252-280`；`an7581.dtsi:101-156` |
| EV2 | 持续频率风险 | turbo 档在 4 核满载可能降频到 1.2–1.3；本文按 1.2–1.35 给敏感性 | 【待实测】 | 需 `cpufreq` 统计 + 满载 30 min |
| EV3 | ARM 算力 | 4×1.35×2.3 = **12,420 DMIPS**（1.3→11,960，1.2→11,040） | 【强证据/推算】 | A53 2.3 DMIPS/MHz（公开基准） |
| EV4 | A53 微架构 | 2-wide、双 ALU；NEON **单发射**但可与 load/VMOV 协同；SGEMM 实测 5.888 FLOPS/cycle、U8GEMM 6.56 OPS/cycle | 【强证据】公开微基准 | UT Austin BLIS 2017 幻灯片；ICR 2018 A53 微基准 |
| EV5 | A53 功耗 | 28 nm HPM 约 **0.13 mW/MHz/核** → 4 核@1.35 GHz ≈ **0.70 W**；12 nm 估算 0.35–0.49 W | 【强证据/推算】 | Linaro 邮件列表（ARM 功耗数据） |
| EV6 | DRAM | **2 GiB DDR4-2666**（ESMT M16U8G16512A）；DTS 保留区合计约 **72 MiB**（ATF 2 + npu_binary 10 + ramoops 0.06 + qdma0 32 + qdma1 16 + npu_dma 12） | 【强证据】+【待实测 MemTotal】 | OpenWrt PR #22397；`an7581.dtsi:35-60` |
| EV7 | DDR4 自刷新 | 16 Gb x16 器件 60–62 mA@0–85 ℃（≈72–74 mW）；auto self-refresh 17.2 mA@25 ℃（≈21 mW） | 【强证据】datasheet | SpecTek 16Gb DDR4 电流表 |
| EV8 | 实机空闲 | `/proc/uptime` = `26978.05 107787.25`；4 核容量 107,912 s，idle 107,787 s → **99.884% idle**，单核平均 busy 0.1158% → H≈**1.56 M cycles/s@1.35** | 【已核实】 | `.npu-moonshot-tmp/live2_head.txt:3-4`（load 0.00） |
| EV9 | NPU 成本 | KITE ~1,660 cycles/frame；AQM 1,039–1,194；TX Done 168/token；MMIO 40、uncached DRAM 73–95、PCIe 1,460 | 【强证据】 | r3 EV8–EV10；`ClankerNPU/docs/{platform,wifi-kite,wifi-eagle}.md` |
| EV10 | NPU 主频 | 实机 PLL 读数 **800 MHz**，非独立测量 | 【强证据/实机读数】+【待实测】 | `live2_npu.txt:15`；`npu_timer.c:122-138` |
| EV11 | 加密硬件 | 板载 **EIP93**（`1fb70000.crypto`），dmesg `EIP93:3:0:1`；A53 可选 ARMv8 crypto 是否存在待实测 | 【已核实】+【待实测】 | `live2_dmesg_log.txt:6`；`an7581.dtsi:732` |
| EV12 | 云 AI 成本 | 每次云端调用 0.1–0.3 s CPU、常驻 8–12 MB RSS；1 Hz 采样约 0.3% 单核 | 【强推算】 | `r5-cloud-ai.md §1.1` |
| EV13 | 2 GB 能跑的模型 | Llama-3.2-1B Q4_K_M 可在 <2 GB 设备运行；4×A53@2.0 GHz 上 0.8B 约 **5–6 tok/s**，2 GB Debian 板“0.8B 已紧、现实限 360M”（OpenWrt 更轻，1B Q4 可试但紧） | 【强证据/推算】 | HF `Llama-3.2-1B-Instruct-GGUF` README；Edge AI Engineering（UNO Q 2 GB） |
| EV14 | 1 MiB AI Arena | Bank A `0x84040000–0x840C0000` 512 KiB + Bank B 512 KiB；每 Bank 头 4 KiB，权重 ≤508 KiB ≈ **52 万 INT8 参数**；cached alias 顺序读 1.28 B/cycle | 【已核实】（设计决定） | `xr1710g-npu-refactor-v2.md:378-391`；`r4-local-ai.md §1.5-1.6` |

---

## 2. 1.35 GHz 下的算力、NEON 与 `c_base`

### 2.1 标量/NEON/加密峰值

| 项目 | 峰值（4 核@1.35 GHz） | 说明 |
|---|---:|---|
| 标量整数 | 10.8 G 指令/s（2-wide 但实际 IPC 1.0–1.5） | 12,420 DMIPS 等效能 |
| NEON int32 | **21.6 Gops/s**（4 lane×4 核×1.35 G） | 单发射 NEON，实际 50–70% |
| NEON FP32 | **31.8 GFLOPS**（5.888 FLOPS/cycle/核） | 公开 SGEMM 实测值 |
| NEON int8 | **35.4 GOPS**（6.56 OPS/cycle/核） | 量化推理/图像预处理 |
| AES/SHA | EIP93 硬件；若 A53 无 crypto 扩展则不走 NEON | 【待实测】 |
| ChaCha20（WireGuard） | 1–3 Gbps 聚合（NEON，估算） | 无硬件引擎，仍留 ARM |

**架构含义**：1.35 GHz 的 A53+NEON 是“**加密/压缩/小模型前处理**”的正确位置；NPU 没有 AES/SHA/FPU，**TLS/WireGuard/压缩不应迁往 NPU**。2 GB 让 host 有小模型/RAG 的空间，但不改变这条分工。

### 2.2 `c_base` 是 cycles/pkt：主频只放大访存停顿

对同一软件路径，`c_base` 的计算部分与频率无关，访存停顿按 `cycles = ns × f` 放大：

`c_base(f) ≈ c_base(1.2) × [(1−α) + α·(f/1.2)]`，α=访存停顿占比。

- α=0.3–0.6、f=1.35：相对 1.2 GHz **+3.8%–7.5%**；相对 1.3 GHz **+1.3%–2.5%**。
- 更快的 CPU 也可能让内核走更精简路径（更少重试/批处理）→ `c_base` **−5%–15%**。
- 两者相抵：**1.35 GHz 对 `c_base` 的净影响约 ±10%**，不能假设 +12.5%。**基线必须实测**（关闭 PPE/HWNAT/flow-offload，固定 pps，`perf stat -e cycles`，Δcycles/Δpkt）。

### 2.3 `c_base` 的可能区间（按工作负载，均需实测）

| 工作负载（纯 Linux 软件路径） | `c_base` 区间（cycles/pkt@1.35） | 依据/说明 |
|---|---:|---|
| 64B L2/L3 简单转发 | **3,000–6,000** | 每包固定开销主导；A53 解析单包公开微基准约 160 cycles，仅为其中一段 |
| 256B/1518B L2/L3 | **2,000–5,000** | 大包摊薄固定开销 |
| + conntrack/NAT | **4,000–8,000** | 连接查找/校验和/邻居 |
| + nftables/ACL/隧道 | **10,000–20,000** | 规则链、封装、MTU/分片 |
| + 软件 AQM/遥测 | 再加 500–2,000 | 每包分支与计数 |

对应 4 核 1.35 GHz（5.4 G cycles/s）的软件转发上限：

| `c_base` | 2,000 | 3,000 | 5,000 | 6,000 | 8,000 | 10,000 | 20,000 |
|---|---:|---:|---:|---:|---:|---:|---:|
| Mpps | 2.70 | 1.80 | 1.08 | 0.90 | 0.675 | 0.540 | 0.270 |
| 64B Gbps | 1.81 | 1.21 | 0.726 | 0.605 | 0.454 | 0.363 | 0.181 |
| 256B Gbps | 5.96 | 3.97 | 2.39 | 1.99 | 1.49 | 1.19 | 0.596 |
| 1518B Gbps | 33.2 | 22.1 | 13.3 | 11.1 | 8.31 | 6.64 | 3.32 |

**关键阈值**：1518B 吃满 10G 需 0.813 Mpps → `c_base ≤ 5.4e9/0.813e6 = 6,644 cycles/pkt`。因此 1.35 GHz 下**简单大包软件转发可能已经是线速**，1e5× 的整机吞吐收益在该场景接近 1×。

### 2.4 1e5× 的“分子”重算

`R_dp = c_base / c_dp`，取 `c_dp=0.05`：

| `c_base` | 2,000 | 3,000 | 5,000 | 8,000 | 10,000 | 20,000 |
|---|---:|---:|---:|---:|---:|---:|
| `R_dp` | 4.0e4 | 6.0e4 | **1.0e5** | 1.6e5 | 2.0e5 | 4.0e5 |

- **1e5× 的硬条件仍是 `c_base ≥5,000`**；1.35 GHz 本身不保证——简单 1518B/256B 基线可能只有 2,000–5,000。
- NAT/隧道/AQM 路径（含其小包）`c_base=10,000–20,000` → **2e5–4e5×**；64B 简单转发 3,000–6,000 → **6e4–1.2e5×**。这是 1e5× 最可信的落点，但 64B 简单转发只有 6e4 时仍不达标。
- 以“时间”衡量的基线吞吐：64B 0.90–1.80 Mpps（0.60–1.21 Gbps）；对单 10G 口目标 14.88 Mpps → **8.3×–16.5×**；1518B 3–6 Gbps（单流/缓存受限）→ 9.5–9.9 Gbps → **1.6×–3.3×**。

### 2.5 整机倍率上界（1.35 GHz + 2 GB）

- **吞吐**：单 10G 口封顶 14.88 Mpps/10 Gbps；双口聚合 20 Gbps。64B 软件基线 0.60–1.21 Gbps → 上限 **8.3×–16.5×**（按 10G 单口）或 16.5×–33×（按 20G 聚合）；1518B 1.0×–3.3×。
- **整机每焦耳吞吐**：`η_max/η_base ≤ (T_ceiling/T_base)·(P_base/P_floor)`。取 `T_base=0.605–1.21 Gbps`（64B）、`P_base/P_floor ≤20/12=1.67` → **η ≤27.6×–55.2×**（绝对上界）；常规 1518B 仅 1.0×–3.3×。
- **通用算力**：NPU 5.1k–7.7k DMIPS vs ARM **12,420 DMIPS** → NPU 仅 **0.41×–0.62×**，比 r3 的 0.43–0.64 更低（ARM 更强）。
- **绝对零指令/零功耗**：H>0、漏电>0、beacon 必须发。

### 2.6 `c_total` 与 1e5× 的“整机口径”

`c_total = c_dp + F·c_flow/pps + H/pps`，取 `c_dp=0.05`、H=67.5 k / 675 k / **1.56 M（实测）** / 6.75 M cycles/s：

| H \ pps | 1 Mpps | 5 Mpps | 14.88 Mpps |
|---|---:|---:|---:|
| 67.5 k（0.005%） | 42,553× | 78,740× | 91,682× |
| 675 k（0.05%） | 6,897× | 27,027× | 52,431× |
| **1.56 M（实测 idle 99.884%）** | **3,100×** | **13,789×** | **32,258×** |
| 6.75 M（0.5%） | 735× | 3,571× | 9,928× |

（倍率按 `c_base=5,000` 计；若 `c_base=20,000`，同格 ×4。）

**结论**：整机“全部 ARM 周期”1e5× **不是物理不可能，而是条件极窄**：在 64B 线速（pps=14.88 M）且 H≤0.005% 时需 `c_base ≥5,450`；在 5 Mpps 且 H≤0.005% 时需 `c_base ≥6,350`；在实测 H=1.56 M 时，64B 线速需 `c_base ≥15,500`、5 Mpps 需 `c_base ≥36,260`（超出常见软件栈）。**常规口径应报 1e4–5e4×，不要报 1e5×。**

---

## 3. 2 GB 内存：把“拉满”定义成 cache-heavy，而不是 anon-heavy

### 3.1 实测空闲与 2 GB 的真实基线

- `/proc/uptime`：`26978.05 107787.25` → 4 核总容量 107,912 s，idle 107,787 s → **99.884% idle**；单核平均 busy **0.1158%** → H≈**1.56 M cycles/s@1.35**（若实际 1.2 GHz 则 1.39 M）。这是 7.5 h 内包含 boot/iperf/hostapd 的平均值。
- 2 GiB 是 **EV6**；DTS 保留区约 72 MiB + 内核/页表 ~20–30 MiB → **MemTotal 预计 1.90–1.95 GiB**，需 `/proc/meminfo` 核实。下表的 2,048 MiB 是物理口径，运行时以 MemTotal 缩放。
- **2 GB 的正确用法**：让 page cache 占 60%–70%，anon（网关/RAG/模型/容器）≤25%–30%，MemAvailable ≥12.5%。这样 CPU 仍是 99.8%+ idle；反之把 2 GB 塞满 anon，会进入 direct reclaim/kswapd，CPU 0 立刻破功。

### 3.2 2 GB 对 housekeeping 的正负影响

| 影响 | 方向 | 量化 | 说明 |
|---|---|---|---|
| 页缓存充足，减少 flash 读/回读 | 正 | H ↓10%–30%（相对 512 MB 受压场景） | squashfs/模型文件常驻 |
| 无 swap/zram、无 kswapd | 正 | 省 0.1–2 M cycles/s | 需显式禁用 |
| 减少 major fault/直接回收 | 正 | `pgmajfault` ≤1/s | 需预热模型 |
| DDR4 容量/自刷新 | 负 | +0.02–0.15 W；H 不变 | 16 Gb 器件 60–62 mA；auto 17.2 mA |
| 容器/云网关/RAG | 负 | 每 daemon 0.1–0.5% 单核；每次云调用 0.1–0.3 s | 见 §3.5 |
| host 本地 LLM | 负 | 100% 4 核 25–33 s/100 token | 见 §3.5 |
| RAG 索引构建 | 负 | 分钟–小时级 100% CPU | 必须离线窗口，不计入稳态 |

### 3.3 2,048 MiB 预算表（MiB；每列合计 = 2,048）

| 类别 | A 零 CPU 数据面 | B 云网关（≤18 次/h） | C RAG（320 MiB 索引） | D host 1B 模型（850 MiB） | E 容器（300 MiB） | F 全开（反例） |
|---|---:|---:|---:|---:|---:|---:|
| 内核/保留区（含 DTS 72 MiB） | 96 | 96 | 96 | 96 | 96 | 96 |
| 基础系统（procd/netifd/ubus/logd/hostapd/dnsmasq/dropbear） | 140 | 140 | 140 | 140 | 160 | 160 |
| page cache/可回收 | **1,420** | **1,300** | **1,000** | **500** | **1,020** | **0** |
| 云网关/RAG（RSS+索引） | 0 | 80 | **400**（80 网关+320 RAG） | 60 | 60 | 400 |
| 可选 host 本地模型 | 0 | 0 | 0 | **850** | 0 | 850 |
| NPU pinned/保留（arena staging/页锁定） | 12 | 12 | 12 | 12 | 12 | 12 |
| 遥测/容器 | 40 | 40 | 60 | 30 | **300** | 300 |
| 安全余量（MemAvailable floor） | **340** | **380** | **340** | **360** | **400** | **230** |
| **合计** | **2,048** | **2,048** | **2,048** | **2,048** | **2,048** | **2,048** |

- **A**：cache 1,420 MiB（**72.7% MemTotal**）、anon≈140 MiB（7.2%）、余量 17.4% → 最适合“CPU 0”验收。
- **B**：cache 1,300 MiB（66.6%）、云网关 80 MiB；按 ≤18 次/h 的调用预算（§3.5）。
- **C**：cache 1,000 MiB（51.2%）、RAG 400 MiB（20.5%）；查询时 embedding/检索占 0.1–0.5% 单核，需计入 H。
- **D**：1B Q4 模型 850 MiB，cache 500 MiB（25.6%）、anon≈53.8%，**不再满足 cache-first**，只能作为“服务窗口”档案；**不能再叠加 RAG/容器**（叠加即进入 F）。
- **E**：cache 1,020 MiB（52.3%）、容器 300 MiB；容器 daemon 与日志本身占 CPU，需 cgroup 限制。
- **F（反例）**：模型+RAG+容器+网关同时开，cache=0、anon 87.6%、余量 230 MiB <256 → **MemAvailable 低于地板，必然 direct reclaim/kswapd**；T0-3 与 idle 99.5% 同时失守。

### 3.4 “高利用率但无内存压力”的验收指标

| 指标 | 目标 | 采集 | 失败含义 |
|---|---|---|---|
| MemAvailable | **≥256 MiB 且 ≥12.5% MemTotal**；硬地板 ≥192 MiB | `/proc/meminfo` 1 Hz | <地板 → 直接回收风险 |
| direct reclaim | `pgscan_direct`/`pgsteal_direct` **10 min 内为 0** | `/proc/vmstat` | 已发生同步回收 |
| kswapd | 唤醒 ≤1 次/min；CPU ≤0.02% 单核（≤270 k cycles/s） | `pgscan_kswapd`、`perf` | 后台回收抖动 |
| OOM | `oom_kill`/`oom` 事件 **0** | dmesg、cgroup `memory.events` | 已破坏稳定性 |
| major fault | 稳态 `pgmajfault` ≤1/s；模型预热后 0 | `/proc/vmstat` | 模型/索引未常驻 |
| Unreclaim slab | `SUnreclaim` ≤150 MiB 且 1 h 内 ±5% | `/proc/meminfo` | 内核泄漏/碎片 |
| cgroup v2 | `memory.events high=0`、`max=0`；`memory.current ≤ limit` | cgroup | 限流/超限 |
| cache 占比 | “拉满”档 page cache ≥50% MemTotal（≥950 MiB） | `meminfo` Cached | 变成 anon 拉满 |
| swap/zram | 零 CPU 档**禁用**；若启用，`pswpin/pswpout` 稳态为 0、zram used ≤5% | `/proc/vmstat`、zram stats | zram CPU 吃掉预算 |
| CPU idle | `c_total≤0.5` → **≥99.83%**；`≤0.1` → **≥99.98%** | `/proc/uptime`、cpuidle | 99.5% 不足以支撑 0.5 |
| 时延 | p99 不劣化；无 >1 ms 的直接回收停顿 | perf/tracepoint | 内存压力已进数据面 |

注：下表 96 MiB 的“内核/保留区”是物理口径的账外项；其余各行每列合计 **1,952 MiB = MemTotal 预算**（2,048 物理 − 96 保留/内核）。

**“拉满”定义**：`(MemTotal−MemFree)/MemTotal ≥85%`，其中 **page cache ≥50% MemTotal**、anon ≤30%、MemAvailable ≥12.5%，且 direct reclaim/kswapd/OOM 全为 0。满足此定义时，内存利用率高但 CPU 仍可 99.8% idle；这才是 2 GB 的正确“充分利用”。

### 3.5 回收、zram、云 AI、host LLM 的 CPU 成本

- **回收**：`C_reclaim = pages/s × (200–500 cycles/page)`。1,000 pages/s → 0.2–0.5 M cycles/s → 在 5 Mpps 下 `c_total` +0.04–0.10；direct reclaim 再乘 5–10，并带来 p99 抖动。
- **zram**：lz4 约 1.5–3 cycles/B（NEON）→ 压缩 10 MB/s 需 15–30 M cycles/s = **1.1%–2.2% 单核** → 5 Mpps 下 `c_total` +3–6，**零 CPU 档必须禁用 swap/zram**；且 Flash swap 有磨损。
- **云 AI**：每次 0.1–0.3 s@1.35 = **135–405 M cycles**。在 5 Mpps、H=1.56 M、`c_total≤0.5` 下可用预算 = `(0.5−0.05−0.3126)×5e6 = 680 k cycles/s` → **6–18 次/h**；1 次/min（60 次/h）超预算 3–10×，会直接把 `c_total` 推到 0.8–1.7。
- **host LLM**：0.8B 在 4×A53@2.0 GHz 为 5–6 tok/s（EV13），按 1.35/2.0 折算约 **3–4 tok/s**；100 token 需 25–33 s 全 4 核 → **135–180 G cycles**。1 次/h 平均 37.5–50 M cycles/s → 5 Mpps 下 `c_total` +7.5–10，单核 idle 降到 **96.3%–97.2%**；**推理窗口内 idle=0**。要维持 99.5% idle，只能约 **每 5–7 h 一次 100-token 推理**。因此 LLM 必须放在“服务窗口”或 CPU3 隔离核，不能计入零 CPU 数据面。
- **RAG**：查询 embedding+检索约 1–5 ms/次（0.1–0.5% 单核）；索引构建是分钟级 100% CPU，必须离线。RAG 的 320 MiB 索引是 anon/文件映射，按 §3.3 C 列预算。

### 3.6 1 MiB AI Arena 与 host AI 的边界

- Arena 在 NPU 2 MiB 窗口内（Bank A/B 各 512 KiB），**不占 host 2 GB**；每 Bank ≈52 万 INT8 参数，1 MiB 顺序扫描 1.28 B/cycle@800 MHz ≈ **1.02 ms**（仅权重流式读取），因此 NPU 模型必须是“小、稀疏触发、≤1 ms 量级”。
- host 1B 模型（850 MiB）**不能放进 Arena**（差 3 个数量级）；Arena 也不是 host 页缓存。二者是两套模型：NPU 做 ≤508 KiB 的微型分类器，host 做 LLM/RAG。
- 若把 host 模型权重映射进 NPU 窗口（P2 待测扩展区），必须先过 DRAM 越界写读回环（`xr1710g-npu-refactor-v2.md` E1），且 2 MiB 窗口最多 1.31 MiB，仍装不下 1B。

---

## 4. Tier 0/1/2 重核（1.35 GHz + 2 GB + 1 MiB Arena）

### 4.1 Tier 0（可承诺，写进验收）

| 编号 | 验收项 | 1.35 GHz + 2 GB 下的门槛 |
|---|---|---|
| T0-1 | `c_dp`（1518B 已知流，FOE 命中 ≥99.9%） | ≤0.05 cycles/pkt；基线 2,000–5,000 → **4e4–1e5×**；基线 10,000–20,000 → **2e5–4e5×** |
| T0-2 | `c_dp`（256B + ACL + L4S） | ≤0.10 cycles/pkt；基线 ≥5,000 → ≥5e4×；≥10,000 → ≥1e5× |
| T0-3a | 无 churn、精简档 `c_total` @5 Mpps | ≤0.1 需 **H≤250 k cycles/s（idle≥99.981%）**；H=250 k 时 F=0，H=67.5 k 时 F≤9（ARM）/61（NPU）；实测 H=1.56 M **不满足** |
| T0-3b | 有 churn、实测档 `c_total` @5 Mpps | ≤0.5 → **F≤34 flows/s（ARM 20k cycles/flow）或 ≤229 flows/s（NPU 3k，P1 待验证）**；整机倍率 ~1.4e4× |
| T0-3c | 64B 线速 @14.88 Mpps、实测 H | `c_total≈0.155`；`≤0.5` → F≤257（ARM）/1,711（NPU）；倍率 ~3.2e4× |
| T0-4 | 2×2 消融（FOE/NPU） | 四象限可解释，误差 <5% |
| T0-5 | 中断/唤醒 + 空闲 | IRQ ≤100/s；**idle ≥99.83%（对应 c_total 0.5）**，不是 99.5% |
| T0-6 | 稳定性 | 72 h 零 WDT、SRAM 泄漏 0、p99 不劣化 |
| T0-7 | 功耗 | 整机 ≤基线 +0.5 W（同吞吐）；CPU 动态 0.35–0.70 W 的节省须扣除 NPU/DRAM 增量 |
| T0-8 | 内存 | MemAvailable ≥256 MiB、direct reclaim/kswapd/OOM=0、swap/zram 禁用、page cache ≥50% MemTotal |

**T0-3 的正确表述**：`c_total ≤ C` 在给定 `pps`、`H`、`c_flow` 下等价于
`F ≤ (C − c_dp − H/pps)·pps / c_flow`。
- 5 Mpps、H=1.56 M、C=0.5：ARM 建流 **34 flows/s**；NPU 建流 **229 flows/s**。
- 5 Mpps、H=1.56 M、C=0.1：**不可达**（H/pps 已 0.313 >0.1）。
- 64B 线速、H=1.56 M、C=0.5：ARM 257、NPU 1,711 flows/s。
这就是 r3 中 T0-3 未写清的部分：**T0-3 不是“5 Mpps 下 ≤0.5”这一句，而是与 F、H、pps 同时成立的联合门槛**。

### 4.2 Tier 1（整机现实收益）

| 维度 | 保守 | 乐观 | 关键假设 |
|---|---|---|---|
| 64B 吞吐 | 1.80→14.88 Mpps（8.3×，基线更好） | 0.90→14.88（16.5×，基线更差） | 基线 0.60–1.21 Gbps；PPE 直通 |
| 1518B 吞吐 | 6→9.9 Gbps（1.65×） | 3→9.5（3.2×） | 单流/缓存受限的软件基线 |
| Wi-Fi p99 | 90→35 ms（2.6×） | 130→20 ms（6.5×） | AN7583 AQM PoC，MT7996E 待实测 |
| 整机功耗（同吞吐） | −0.5% | −4%（最坏 +0.3%） | A53 4 核 0.35–0.70 W；NPU +0.1–0.3 W；2 GB +0.02–0.15 W |
| 每焦耳吞吐 | 1.0×（1518B） | 16.5×（64B 满载） | η≈吞吐增益；静态功耗 10–12 W 地板 |
| CPU 占用（数据面） | 满载 70–100%→<2% | →<1% | 无逐包 ARM；host 服务另计 |
| CPU idle（干净档） | 98.5% | 99.9%（实测 99.884%） | 无容器/模型/云网关 |

### 4.3 Tier 2（物理不可达/不得写入验收）

- 整机全部指标 1e5×；整机每焦耳吞吐 1e5×；整机吞吐 1e5×。
- ARM 绝对 0 指令、CPU 零功耗、整机零功耗。
- NPU 替代 ARM 跑 TLS/路由协议/文件系统/通用计算（NPU 仅 0.41–0.62× ARM）。
- 8 核 NPU 独立承载 10G 64B 全特性（需 30.9 hart）。
- 2 GB “全开”+ CPU 0：模型 850 + RAG 400 + 容器 300 + 网关 80 的 anon 已 1,630 MiB；MemTotal≈1,952 MiB 再扣基础系统 140 后只剩 182 MiB，<256 MiB → direct reclaim 必然发生。
- 1B 模型放进 1 MiB AI Arena（容量差 3 个数量级）。

---

## 5. 因 1.35 GHz / 2 GB 而改变的 5 条结论

1. **`c_base` 不是“主频乘 1.125”**：cycles/pkt 对计算部分不变，只对访存停顿放大；1.35 GHz 相对 1.3 GHz 仅 +1%–3%，相对 stock 1.2 GHz +4%–8%。1e5× 的分子要实测，不能按频率比例推算；简单大包基线可能低到 2,000 cycles，使倍率只剩 4e4×。
2. **1.35 GHz 让 1518B 简单转发可能已线速**：`c_base ≤6,644` 即可 0.813 Mpps；这类场景整机吞吐收益只有 1.0×–3.4×。1e5× 必须限定在 64B/NAT/隧道/AQM 等 CPU 受限路径，否则是拿“已线速”的基线凑倍率。
3. **2 GB 的正确“拉满”是 cache 拉满**：1.3–1.5 GB page cache、anon ≤25%、MemAvailable ≥256 MiB 时，CPU 仍 99.88% idle（EV8）；把 2 GB 塞成 anon（模型/RAG/容器）才会引入 kswapd/direct reclaim，并直接违反 T0-3。
4. **T0-3 必须与 F 绑定**：实测 H=1.56 M 下，5 Mpps、`c_total≤0.5` 只允许 34 flows/s（ARM）或 229 flows/s（NPU）；`c_total≤0.1` 不可达。idle 门槛也要从 c_total 反推：0.5→99.83%、0.1→99.98%，原来写的 99.5% 太松。
5. **功耗/效率收益比 r3 小**：A53 4 核 0.35–0.70 W、NPU 增量 0.1–0.3 W、2 GB 自刷新 0.02–0.15 W，净 −0.5%–−4%，最坏 +0.3%；η 增益≈吞吐增益（64B 8–16×、1518B 1–3.3×），不是“整机 1e5×”。

---

## 6. 3 个新机会 / 3 个反例

### 6.1 新机会

1. **2 GB cache-first 运营档**：把 1.3–1.5 GB 用于 page cache（模型文件、RAG 文档、固件包），anon 限 25%，MemAvailable 保 256 MiB；实测可维持 99.8%+ idle，同时“内存拉满”。这是“高利用率 + CPU 0”唯一相容的组合。
2. **CPU3 隔离为 service/AI 核 + cgroup 准入**：`isolcpus=3`、CPU3 跑云网关/RAG/1B 模型/容器，CPU0–2 只做控制面；zero-CPU 指标只对 CPU0–2+NPU 承诺，CPU3 单独计量。2 GB 下 1B Q4（850 MiB）可跑 3–4 tok/s，但必须限 `memory.high=1,100 MiB`、`cpu.max=100000 100000`（CPU3 单核 100%）并在服务窗口外关闭。
3. **1 MiB A/B Arena + 2 GB page cache 的“双模型银行”**：NPU 跑 ≤508 KiB/52 万参数的微型分类器（1 ms 级），host page cache 保存模型文件并做 A/B 热切换；host 只负责验签/写 Bank/触发 `0xFC2` 失效，不把大模型塞进 NPU 窗口。

### 6.2 反例

1. **2 GB 全开 ≠ 2 GB 可用**：1B 模型 850 + RAG 400 + 容器 300 + 网关 80 = 1,630 MiB anon，MemTotal≈1,952 MiB 扣基础系统 140 后只剩 182 MiB 给 cache/余量 → MemAvailable <256 MiB，direct reclaim/kswapd 必然发生，T0-3 与 idle 同时失守。
2. **host LLM 破坏零 CPU**：0.8B 在 4×A53@1.35 约 3–4 tok/s，100 token 占满 4 核 25–33 s（135–180 G cycles）；一次/h 平均就 +7.5–10 cycles/pkt@5M，idle 降到 97.8%–99.6%，推理窗口内 idle=0。
3. **云 AI 1 次/min 超预算 3–10×**：每次 135–405 M cycles，5 Mpps 下预算仅 680 k cycles/s → 6–18 次/h；1 次/min 会把 c_total 推到 0.8–1.7，idle 落到 99.50%–99.83%，低于 c_total 0.5 所需的 99.83%。
4. （补充）**2 GB 自刷新 + NPU 增量可抵消 CPU 节省**：最坏 +0.3 W，整机功耗可能不降反升；“低功耗”必须实测，不能由“CPU 0”直接推出。

---

## 7. 待实测与风险排序（更新）

| 优先级 | 参数 | 影响 | 测法 |
|---|---|---|---|
| P0 | 4 核满载持续频率（1.35 是否降 1.2/1.3） | 所有吞吐/功耗分子 | `cpufreq` 统计 + 30 min 满载 + 温度 |
| P0 | 软件转发 `c_base`（分 64B/1518B/NAT/隧道） | 1e5× 的分子与 Tier1 | 关 offload，固定 pps，`perf stat -e cycles`，Δ/Δpkt |
| P0 | NPU 单包成本 + FOE 写入权限 | 64B/256B 可行性与建流摊销 | `PROF=1`+`mcycle`；`0x1FB50000` 写表 A/B |
| P1 | MemTotal/MemAvailable/回收计数/kswapd/OOM | 2 GB 拉满验收 | `/proc/meminfo`、`/proc/vmstat`、cgroup v2 |
| P1 | host 1B 模型 tok/s、RSS、page cache 行为 | 是否破坏零 CPU | `llama-bench`、`/proc/<pid>/statm`、`memory.stat` |
| P1 | 云 AI 单次 CPU/RSS | 调用预算 6–18 次/h | `perf stat` 包住一次调用 |
| P2 | 2 GB vs 1 GB 自刷新功耗差 | 功耗区间 | 墙插功率计 + 同负载 A/B |
| P2 | 1 MiB Arena 一致性/带宽 | NPU 模型上限 | host 写→`0xFC2`→NPU 读回环 |

---

## 附录 A：公式与数值核对

- 算力：`4×1.35×2.3 = 12,420 DMIPS`；1.3→11,960；1.2→11,040。
- `c_base(f)`：`c_base(1.2)[(1−α)+α(f/1.2)]`；α=0.3–0.6 → 1.35 GHz 相对 1.2 +3.8%–7.5%，相对 1.3 +1.3%–2.5%。
- 软件上限：`pps = 5.4e9/c_base`；`c_base=5,000` → 1.08 Mpps；10G 1518B 需 `c_base ≤6,644`。
- 1e5 数据面：`c_base/0.05`；5,000→1e5；10,000→2e5；20,000→4e5。
- 总口径：`c_total = c_dp + F·c_flow/pps + H/pps`；H=1.56 M、pps=5 M → H/pps=0.313。
- T0-3 F 上限：`F ≤ (C−0.05−H/pps)·pps/c_flow`；C=0.5 → 34（ARM 20k）/229（NPU 3k）。
- idle 反推：`idle ≥ 1 − (C−c_dp)·pps/f`；C=0.5、5 M、f=1.35 G → 99.833%；C=0.1 → 99.981%。
- 实测 idle：`107787.25/(4×26978.05) = 99.884%`；H=0.001158×1.35 G=1.56 M。
- 功耗：A53 0.13 mW/MHz/核×1,350×4 = 0.702 W（28 nm）；12 nm 折半 0.35–0.49 W。
- 整机 η 上界：`(T_ceiling/T_base)·(P_base/P_floor) ≤ (20/0.605)·(20/12) ≈ 55×`（64B 绝对上界）。
- LLM：`0.8B` 在 4×A53@2.0 为 5–6 tok/s → 1.35 折算 3–4 tok/s；100 token = 25–33 s ×5.4 G cycles/s = **135–180 G cycles**。
- Arena：1 MiB/1.28 B/cycle@800 MHz = **1.02 ms** 顺序扫描。

## 附录 B：引用索引

- `target/linux/airoha/dts/an7581.dtsi`：`101-156`（4×A53）、`252-280`（1.2/1.35/1.4 与 turbo-mode）、`35-60`（ATF/npu_binary/qdma/ramoops/npu_dma 保留区）、`732`（EIP93）。
- `docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md:378-391`（1 MiB A/B Arena）；`reports/r4-local-ai.md §1.5-1.6`（容量/带宽）。
- `docs/npu-moonshot/refactor-v2/reports/r5-cloud-ai.md §1.1`（云 AI 0.1–0.3 s/call、8–12 MB RSS）。
- `.npu-moonshot-tmp/live2_head.txt:3-4`（load 0.00、`/proc/uptime` 99.884% idle）；`live2_dmesg_log.txt:6`（EIP93）。
- `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:112-161`、`wifi-kite.md:113`、`wifi-eagle.md:132-134`（NPU 成本）。
- 外部：A53 2.3 DMIPS/MHz、2-wide/双 ALU、NEON 单发射（UT Austin BLIS 2017 / ICR 2018）；A53 0.13 mW/MHz（Linaro/ARM）；DDR4 16Gb 自刷新 60–62 mA、auto 17.2 mA（SpecTek datasheet）；OpenWrt PR #22397（2 GiB DDR4-2666）；HF Llama-3.2-1B GGUF（<2 GB）；Edge AI Engineering（4×A53@2.0、0.8B 5–6 tok/s）。
