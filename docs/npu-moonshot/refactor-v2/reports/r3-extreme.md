# R3 — XR1710G「Extreme Zero-CPU」重构：指标重定义、物理上限与可验收的 1e5×

> 本文回答「NPU 把性能/效率提高 10 万倍、所有 CPU 功能转到 NPU、CPU 消耗降到 0」这一命题。
> 结论先行：**1e5× 只在「每包 CPU 周期/CPU 动态能耗」这一被精确定义的热路径指标上成立，且必须配合硬验收与工作量归属证据；整机吞吐、整机效率、通用算力、绝对零指令、零功耗均不成立。**
> 证据标签：**【已核实】**=本仓库源码/实机日志；**【强证据/推算】**=同族实测或可由已核实数据推导；**【待实测】**=需 HIL 采集；**【推测】**=工程假设，已给出敏感性。

---

## 0. 结论摘要

**可承诺（Tier 0）**：在「PPE FOE 命中率 ≥99.9%、无新建流、无管理事件」的稳态热路径上，ARM 数据面周期从基线 5,000–20,000 cycles/pkt 摊薄到 **≤0.05 cycles/pkt**，倍率 **1e5×–4e5×**，并要求 2×2 消融实验（FOE/NPU 开关）证明归属。**整机口径（Tier 1）**：吞吐 1.0×–10×（受 10G 线速封顶）、Wi-Fi 尾延迟 2.6×–6.5×、整机功耗 0.88×–0.95×、每焦耳吞吐 1.05×–1.14×（64B 满载角落 ~11×）。**不可写入验收（Tier 2）**：整机全部指标 1e5×、ARM 绝对 0 指令、零功耗、NPU 替代 ARM 跑 TLS/路由协议/文件系统——物理上被 20 Gbps 线速、~10 W 静态功耗、6.4 GIPS 峰值与 4,512 B Buffer SRAM 余量封死。

---

## 1. 基线与指标：先把「10 万倍」定义成可测的量

### 1.1 证据基线（只列本文用到的）

| # | 事实 | 数值 | 状态 | 证据 |
|---|---|---|---|---|
| EV1 | ARM 集群 | 4× Cortex-A53，aarch64 | 【已核实】 | `target/linux/airoha/dts/an7581.dtsi:101-156`、`target/linux/airoha/an7581/target.mk:4` |
| EV2 | ARM 频率 | GT 变体标称 1.3 GHz；OPP 表上限 1.4 GHz；实际运行频率由 cpufreq 决定 | 【强证据/推算】+【待实测】 | `an7581.dtsi:178-280`（OPP 500 MHz–1.4 GHz）；社区资料 AN7581GT=1.3 GHz（right.com.cn 帖 8417699） |
| EV3 | ARM 算力 | 4×1.3 GHz×2.3 DMIPS/MHz ≈ **11,960 DMIPS** | 【强证据/推算】 | A53 2.3 DMIPS/MHz（公开基准）；频率取 EV2 |
| EV4 | DRAM | **2 GiB DDR4-2666**（ESMT M16U8G16512A） | 【强证据】（上游 PR，本地 DTS 无 memory 节点）→【待实测】/proc/meminfo | OpenWrt PR #22397 规格表 |
| EV5 | NPU 集群 | 8× RV32IMAC，machine mode，无 MMU；每 hart 8 KB I-cache + 8 KB D-cache（64B 行，write-back，不监听 DMA） | 【已核实】 | `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:127-160`、`docs/memory.md:56-58` |
| EV6 | NPU 主频 | **实机读数 800 MHz**（固件运行时读 PLL `0x1FA201FC`：`{800,750,720,600}/div`）；**非独立测量** | 【强证据/实机读数】+【待实测】 | `.npu-moonshot-tmp/live2_npu.txt:15`（`clock_hz: 800000000`）；`.npu-moonshot-tmp/ClankerNPU/npu_timer.c:122-138` |
| EV7 | 片上存储与现状 | Buffer SRAM 480 KB（491,520 B）、Data SRAM 64 KB、DRAM 窗口 2 MB；EAGLE=1 布局已用 25 块/**487,008 B** → **Buffer SRAM 余量 4,512 B** | 【已核实】 | `phase2-3-whitepaper-master-spec.md:§1.1/§1.3/§1.4`；`.npu-moonshot-tmp/live2_npu.txt:4`（与 `0x76E60` 完全一致） |
| EV8 | 成本模型（AN7552@800 MHz，同族核） | ALU 1、taken branch 5、SRAM/D-cache 栈 load 10、MMIO read 40、uncached DRAM read 73、PCIe 寄存器 read **1460**；D-cache 命中 ~7、顺序 miss ~50、uncached alias `0x4xxxxxxx` **80–95** | 【强证据/推算】 | `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:112-161` |
| EV9 | NPU 单帧成本 | KITE 快路径 **~1,660 cycles/frame**（优化前 2,520） | 【强证据】AN7552 实测 | `.npu-moonshot-tmp/ClankerNPU/docs/wifi-kite.md:113` |
| EV10 | NPU 逐包实测（AN7583） | core2 `ELAN`：关闭 1,039、帧限制 1,128、时延限制 1,194 cycles/frame，单核上限 690→600 kpps；TX Done 63 tokens 10,618 cycles ≈ **168 cycles/token**（39 tokens 7,855 ≈ 201） | 【强证据】 | `docs/benchmark-an7583-mt7993.md:479,488-492`、`docs/sta-qlimit.md:325`、`docs/wifi-eagle.md:132-134` |
| EV11 | NPU↔PPE 关系 | 闭源固件对 Frame Engine/PPE/QDMA 有 **616 处 MMIO 引用**（234 唯一地址）；对 SOE `0x1FBFA000` **0 命中** | 【已核实】 | `docs/npu-moonshot/phase0-re-diff-report.md:§1` |
| EV12 | 稳定性 | 8 hart 全活、`traps=0`、`mails=179`、`tdma_tx_full=0`；热重载 399/463/459/457 ms，`ok=1..4 fail=0` | 【已核实】 | `.npu-moonshot-tmp/live2_npu.txt:3-12`、`live2_dmesg_log.txt:64,85,93,101` |
| EV13 | 分核分工 | Hart0 WDT/控制、Hart1 RX、Hart2 TX+AQM、Hart3 Host/TXDone、Hart4 refill(EAGLE)/IDLE(KITE)、Hart5 Bridge L4S/分片/扩展隧道/ACL、Hart6 遥测+AOT、Hart7 隧道+TR471 | 【已核实】（规范） | `phase2-3-whitepaper-master-spec.md:§3` |
| EV14 | 线速包率 | 修正后：64B=14.881、256B=**4.529**、512B=2.350、1518B=0.813 Mpps（10 Gbps，含 20 B 前导+IFG） | 【已核实】（算术） | 本文 §2.1；1.488 Mpps 是 1 Gbps 的 256B 值，已弃用 |

### 1.2 指标单位与公式

| 指标 | 定义 | 单位 | 说明 |
|---|---|---|---|
| `c_dp` | 稳态数据面 ARM 周期/包 | cycles/pkt | 只计可归因于转发该包的 ARM 周期；不含新建流、管理、内核 housekeeping |
| `c_total` | 全部 ARM 周期/包 | cycles/pkt | `c_total = c_dp + F·c_flow/pps + H/pps` |
| `e_pkt` | 每包 CPU 动态能耗 | J/pkt | `e_pkt = c_dp · E_cycle`，`E_cycle`≈0.05–0.2 nJ（A53 12nm 推算） |
| `T` | 整机吞吐 | pps 或 Gbps | 双向聚合，受 20 Gbps 线速封顶 |
| `η` | 整机每焦耳吞吐 | pps/W 或 Gbps/W | `η = T / P_wall`；CPU 能效另记为 `1/e_pkt` |
| `L` | 控制面/首包延迟 | µs | Mailbox 往返、FOE 建表、CPU 唤醒 |
| `c_flow` | 单条新建流的 CPU 周期 | cycles/flow | ARM 20,000（推算）；NPU 2,000–3,000（推算） |
| `F` | 新建流速率 | flows/s | 决定 1e5× 能否在「全 CPU 口径」成立 |
| `H` | kernel housekeeping | cycles/s | 0.005%–0.5% 单核 @1.3 GHz = 65k–6.5M cycles/s |

**本文关键假设（均标【推测】/【待实测】，变化时按 §2.2/§1.4 重算）**：ARM 1.3 GHz（EV2）；`E_cycle` 0.05–0.2 nJ；Buffer SRAM 端口 32-bit@800 MHz；housekeeping H 0.005%–0.5% 单核；NPU 唤醒 50–200 µs；Wi-Fi 6 GHz 1500B 聚合 ~0.46 Mpps。

### 1.3 「CPU 周期 → 0」的正确工程表述

- **可以写**：稳态数据面 `c_dp ≤ 0.05 cycles/pkt`（等价于 2 万包摊 1,000 个 ARM 周期）；在 64B 线速下 `c_total ≤ 0.09–0.49`（housekeeping 0.005%–0.5%）。
- **不可以写**：「ARM 物理上不执行任何指令」「CPU 绝对 0 周期」。Linux 仍要跑 idle 循环（WFI）、定时器、RCU、beacon 管理、日志与 SSH 会话；这些是 `H`，不是 0。
- **三种「零」必须分开**：① **数据面零**：`c_dp` → 0.01–0.05，可实现、可测量（本文 Tier 0）；② **CPU 动态能耗零**：`e_pkt` 同比例下降 1e5×，因为它是同一份工作迁移，CPU 静态漏电仍存在（0.2–0.5 W 量级，【推测】）；③ **CPU 绝对指令零**：物理不可达（H>0、内核必须运行）。
- **正确的宣传句**：「稳态转发不再消耗 ARM 周期；ARM 只作为按需服务处理器，实测 99.5%+ 时间处于 idle/deep-idle」。

### 1.4 1e5× 的代数条件与两个反例

| 指标族 | 1e5× 是否可能 | 数学边界 |
|---|---|---|
| (a) 每包 CPU 周期 `c_pkt` / CPU 能耗 `e_pkt` | **可能** | `c_pkt ≤0.05` 且基线 ≥5,000；能耗同比例下降 |
| (b) 整机吞吐 / 时延 | **不可能**（吞吐）；时延 2.6×–6.5× | `T ≤20 Gbps` → 吞吐 ≤29× |
| (c) 整机每焦耳吞吐 / 整机功耗 | **不可能** | `η ≤48×`（绝对上界）；功耗 0.88×–0.95× |
| (d) 通用算力 / 控制面延迟 | **不可能** | NPU 0.43×–0.64× ARM；控制面 µs 级不变或 +mailbox |

**条件 A（数据面）**：`c_base / c_dp ≥ 1e5`。若 `c_dp = 0.05`，要求 `c_base ≥ 5,000 cycles/pkt`；若基线是含 conntrack+nft+隧道（10,000–20,000），倍率 2e5–4e5；若基线只有 2,000，倍率仅 4e4。

**反例 1（建流摊销）**：`c_total = c_dp + F·c_flow/pps`，取 `pps=5 Mpps`、`c_flow=20,000`（ARM 建流）：

| F (flows/s) | 摊销 cycles/pkt | 相对 5,000 基线的总倍率 |
|---:|---:|---:|
| 10 | 0.040 | ~5.5e4（加 c_dp 0.05） |
| 100 | 0.400 | ~1.1e4 |
| 1,000 | **4.0** | **1,235×** |
| 10,000 | 40 | 125× |

→ **1e5× 只对「已建流」成立**。要让高 churn 也不破坏指标，建流必须由 NPU 写入 PPE FOE（`c_flow` 2,000–3,000，且不占 ARM）：`F=1,000`、`pps=5M` 时 NPU 侧摊销 0.4–0.6 cycles/pkt，占 0.05–0.075 个 hart。

**反例 2（housekeeping 地板）**：`c_total = c_dp + H/pps`，取 `c_dp=0.05`：

| H（占单核） | 65k cyc/s（0.005%） | 650k（0.05%） | 6.5M（0.5%） |
|---|---:|---:|---:|
| 1 Mpps | 43,478× | 7,143× | 763× |
| 5 Mpps | 79,365× | 27,778× | 3,704× |
| 14.88 Mpps | 91,965× | 53,372× | 10,271× |

→ **「整机全部 ARM 周期」口径的 1e5× 只在 `c_dp ≤0.01` 且 `H ≤0.005%` 且 pps ≥5 M 时勉强成立**；常规服务（netifd/ubus/logd/hostapd 轮询）下更现实的整机倍率是 **1e4–5e4×**。这就是必须把 Tier 0 与 Tier 1 分开的原因。

---

## 2. 物理上限模型

### 2.1 线速包率（10 Gbps = 1.25×10⁹ B/s，开销 20 B = 7 前导 + 1 SFD + 12 IFG）

`pps(L) = 1.25e9 / (L + 20)`

| 帧长 L | 84 | 148 | 276 | 532 | 1044 | 1538（1518B 帧 +20） |
|---|---:|---:|---:|---:|---:|---:|
| pps | **14.881 M** | 8.446 M | **4.529 M** | 2.350 M | 1.197 M | **0.813 M** |

（256B=4.529 Mpps；1.488 Mpps 是 1 Gbps 下的值，已按 lead 更正弃用。）

### 2.2 单 hart 周期预算与主频敏感性

`B_hart(L) = f_cycle / pps(L)`（cycles/pkt，若 1 个 hart 独担该速率）

| f \ L | 64B | 256B | 1518B |
|---|---:|---:|---:|
| 500 MHz | 33.6 | 110.4 | 615.2 |
| 600 MHz | 40.3 | 132.5 | 738.2 |
| 720 MHz | 48.4 | 159.0 | 885.9 |
| 750 MHz | 50.4 | 165.6 | 922.8 |
| **800 MHz（实机读数）** | **53.8** | **176.6** | **984.3** |

8 hart 聚合预算 = 8×B_hart：64B **430**、256B **1,413**、1518B **7,874** cycles/pkt。**这是 NPU 能否「包办」的硬天花板**。

### 2.3 用实测成本推翻「NPU 包办 64B/256B」

NPU 单帧成本不是 50 cycles，而是数百到上千 cycles（EV8–EV10）：KITE 1,660；Eagle AQM 1,039–1,194；TX Done 168/token；一次 MMIO 读 40、一次 uncached DRAM 读 73–95、一次 PCIe 读 1,460。

所需 hart 数 `N = pps(L)·c / f`（f=800 MHz）：

| 单包成本 | 64B (14.881M) | 256B (4.529M) | 512B (2.350M) | 1518B (0.813M) |
|---|---:|---:|---:|---:|
| 1,660（KITE 实测） | **30.9** | **9.4** | 4.9 | 1.69 |
| 1,039（AQM 基线） | **19.3** | **5.9** | 3.1 | 1.06 |
| 168（TX Done/token） | 3.1 | 1.0 | 0.5 | 0.17 |
| 80（ACL/L4S 估算） | 1.5 | 0.5 | 0.2 | 0.08 |
| 15（遥测累加） | 0.3 | 0.1 | 0.05 | 0.02 |

**结论（硬）**：64B 与 256B 的 10G 线速**不可能由 8 核 NPU 承担任何逐包重活**（30.9/9.4 hart）；512B 需要几乎全部 8 核；只有 1518B 留有余量（1.1–1.7 hart）。因此：稳态转发**必须由 PPE FOE 硬件直通**（c=0）；NPU 只承担「PPE 做不了/不值得做」的逐包动作（AQM/ECN、ACL、遥测、隧道扩展、异常），且要按帧长分层承诺：1518B 可全特性，256B 只允许轻动作，64B 只允许 PPE+硬件计数。

### 2.4 通用算力：NPU 只有 ARM 的 0.4–0.6×

NPU 峰值 8 hart×800 MHz×1 IPC = **6.4 GIPS**（单发射顺序核，实际 IPC 0.6–0.8 → 3.8–5.1 GIPS）；RV32IMAC 的 Dhrystone 效率约 0.8–1.2 DMIPS/MHz → **5.1k–7.7k DMIPS**；ARM 为 **11,960 DMIPS**（EV3）。且 NPU 无 MMU、无 FPU、无 NEON/AES/SHA、32 位、每 hart 8 KB I-cache、480 KB+64 KB SRAM。**通用算力方向不可能 1e5×，反而是 0.43–0.64×**；TLS、压缩、路由协议、文件系统在 NPU 上更慢且装不下。

### 2.5 存储与带宽上限

- Buffer SRAM 491,520 B，EAGLE=1 布局已用 **487,008 B** → **余 4,512 B**（EV7）。任何「新增 50 KB STA 表」的写法必须先证明从哪块腾出（例如把 TDMA TX 环 0x10000→0x4000），否则是掩盖上限。
- Data SRAM 64 KB 全部被固定区占用（NDBG/eMLSR/FastTable/TLM/L4S，master-spec §1.3）；新状态只能进 DRAM 预留区 `0x841A5000–0x84200000`（**372,736 B**）或复用固定表。
- 带宽：双向 20 Gbps = **2.5 GB/s**。若 Buffer SRAM 为 32-bit@800 MHz（3.2 GB/s，【推测】），占用 78%；64B 线速仅头部读写就 1.9 GB/s。**因此 payload 必须走 Bridge 零拷贝，禁止逐包 SRAM/DRAM 拷贝**；D-cache miss 50、uncached alias 80–95 cycles 决定了「每包多读 4 个 32-bit 字」就足以吃掉 64B 预算。

### 2.6 功能归属矩阵（谁能做到逐包 0 CPU）

下表 cycles 为实测或【推算】；标【待实测】者需 HIL 确认。

| 功能 | 归属 | 逐包 cycles | 1518B 所需 hart | 结论 |
|---|---|---:|---:|---|
| L2 桥接/L3 路由/NAT（已建流） | PPE FOE | **0** | 0 | 可完全直通 |
| 隧道外层改写（PPPoE/VLAN/VXLAN/GRE，已建流） | PPE FOE + Bridge 4-Patch | **0** | 0 | 已核实硬件支持（whitepaper §5、992-44；PPE↔SOE 见 PR #465） |
| ACL/丢弃 | PPE 硬件（【待实测】）/ NPU Hart5 | 0 或 80–150 | 0 / 0.08–0.15 | 软件快表 256B 线速需 0.5–0.85 hart |
| L4S/ECN 标记 | NPU Hart5（或 PPE 硬件） | 60–100 | 0.06–0.10 | 64B 线速需 1.5 hart |
| IP 分片/重组（Ch3） | NPU Hart5 | 200–400/分片包 | 罕见 | 必须补 E4 |
| Wi-Fi RX 分类/BA 重排 | NPU Hart1/2 | 1,660/frame | 0.93（0.46 Mpps） | 单 hart 上限 ~482 kpps |
| Wi-Fi TX + AQM | NPU Hart2 | 1,039–1,194 | 0.58–0.67 | 单 hart 上限 670–770 kpps |
| TX Done + 遥测累加 | NPU Hart3/6 | 168/token + 5–15/pkt | 0.10 + 0.01–0.07 | 单 hart 4.76 M token/s；遥测可全包 |
| 流老化/自愈/看门狗 | NPU Hart0/6 | 周期任务 | ~0 | 30 s 扫 1,000 条 ≈ 3.3 Mcyc/s |
| 首包/FOE miss | NPU 异常路径 → ARM | 2,000–3,000/flow（NPU） | — | NPU 写 FOE 才能压住摊销 |
| TLS/QUIC/压缩/路由协议/文件系统 | **ARM** | 不可迁移 | — | 无 MMU/FPU/加密扩展/内存 |

### 2.7 为什么「整机 1e5×」在数学上不可能

- **吞吐**：`T ≤ T_ceiling = 20 Gbps`（双 10G 聚合）。要 1e5×，基线必须 ≤0.2 Mbps；实际软件基线 0.7–12 Gbps → 上限 **1.7×–29×**。
- **效率**：`η = T/P`，`η_max/η_base = (T_ceiling/T_base)·(P_base/P_floor)`。取 `T_base≥0.7 Gbps`（64B 软件转发 1.04 Mpps×84B×8）、`P_base/P_floor≤20/12=1.67` → **η ≤ ~48×**（绝对上界）；常规 1518B 场景 `T` 只涨 1.0–1.6×，`η` 仅 1.05–1.8×。
- **通用算力**：0.43–0.64×（§2.4）。
- **绝对零指令/零功耗**：`H>0`、静态漏电 >0、Wi-Fi 必须 beacon。

---

## 3. CPU 零消耗重构架构

### 3.1 功能六分法

| 类别 | 内容 | 目标 owner | 逐包 ARM 周期 |
|---|---|---|---|
| A 每包热路径 | L2/L3/NAT、已建流隧道、硬件 ACL、硬件计数 | PPE + Bridge | **0** |
| B 首包与流建立 | FOE miss、策略判定、建表、隧道模板下发 | NPU 异常路径（写 FOE）+ ARM 兜底 | 0（摊销由 NPU 承担） |
| C 周期控制 | 老化、AQM 采样、BA 窗口、eMLSR 监控、看门狗 | NPU Hart0/2/4/6 | 0 |
| D 管理面 | UCI/netifd/hostapd/DHCP/DNS/日志/SSH | ARM | 0（非逐包） |
| E 异常、安全与本地运维 | 畸形包、TTL、ICMP、分片、SYN-Cookie、安全回退、升级、调试、fault inject | NPU 前置 + ARM 深处理 | 0（异常/按需路径） |

### 3.2 NPU-first、CPU-as-service 总体架构

```mermaid
flowchart LR
  WAN["双 10G RTL8261BE"] --> QDMA["QDMA/GDM"]
  WIFI["MT7996E Wi-Fi 7"] <-->|PCIe Inbound| BSRAM["Buffer SRAM 480KB"]
  QDMA --> PPE["双 PPE FOE 硬件流表<br/>parse/L2/L3/NAT/隧道/patch"]
  PPE -->|FOE hit：零 CPU| OUT["出端口 / TDMA / Wi-Fi"]
  PPE -->|FOE miss / 异常 / ACL / L4S / 分片| BR["NPU Bridge 8ch + 4-Patch"]
  BR --> H5["Hart5 L4S/ACL/分片/扩展隧道"]
  BR --> H7["Hart7 隧道/TR471"]
  H5 --> PPE2["回注 PPE / FOE 建表"]
  H5 --> JRN["DRAM 事件日志 64KB<br/>0x841A5000+"]
  H6["Hart6 遥测+AOT"] --> TLM["Data SRAM TLM_CTL/LANE<br/>DRAM TLM_RING"]
  H0["Hart0 50ms WDT/BYPASS"] --> MBOX["Mailbox Q8 批量事件"]
  MBOX -->|批量、非逐包| CPU["ARM A53 ×4<br/>控制面/管理/异常深处理"]
  CPU -->|策略/模板/FOE 下发| MBOX
  CPU -.->|deep idle / 按需唤醒| CPU
```

运行时序（稳态）：包到达 → PPE 查 FOE → 命中即硬件改写转发（**ARM 0 周期、NPU 0 周期**）→ 仅当需要 AQM/ACL/分片/异常时进 Bridge，由固定 hart 处理 → 遥测原子累加 → 老化由 NPU 周期任务完成。ARM 只处理「NPU 明确上送的事件」（批量、带序号），其余时间 idle。

### 3.3 稳态 CPU≈0 的六条机制

1. **PPE FOE 直通**：命中流完全不进 CPU、不进 NPU；这是 1e5× 的唯一来源。
2. **Bridge 硬件 4-Patch**：长度/校验和/头部字段零拷贝改写；NPU 只在建流时下发 patch 模板，逐包 0 周期。
3. **NPU 轻量状态机**：AQM/ACL/遥测/老化用 SRAM 常驻表 + 有界批处理（每 pass 32 包），无动态分配、无 printf、无阻塞锁（修 E2/E7）。
4. **Mailbox 批量事件**：Q8 事件环 + 序号 + drop-oldest；仅「≥64 事件或 ≥10 ms」才通知；沿用 992-34 的 2 µs 指数退避，禁止逐包 mailbox。
5. **中断合并与唤醒抑制**：NAPI/IRQ coalescing，Wi-Fi 事件与定时管理合并到 100 ms 窗口；`irqaffinity` 收敛到 CPU0，其余核 NO_HZ_IDLE；实测目标「中断/s ≤ 100」。
6. **深睡/按需唤醒**：CPU 进 WFI/cpuidle；NPU 独立运行（电源域是否独立【待实测】）；唤醒源 = PLIC→GIC（NPU mailbox、Wi-Fi MCU 事件、定时器）。唤醒预算：`10 次/s × 0.2 ms × 1 W ≈ 2 mW` 平均（【推测】唤醒 50–200 µs）。

### 3.4 深度休眠 / 自主存活模式的边界与代价

- **可做**：CPU 深度 idle（cluster power-down，若 NPU 电源域独立），NPU 维持 FOE 流、老化、计数、事件日志；ARM 每 100 ms–1 s 唤醒一次做租约检查。
- **不可做**：整机 S2RAM/S3（DMA 与 Wi-Fi 在途帧需要 host 参与）；Wi-Fi 管理帧（EAPOL/assoc/beacon 配置）必须 hostapd 参与，需按事件唤醒。
- **代价**：状态分叉（FOE 老化 vs Linux conntrack）、唤醒延迟（首包多 50–200 µs，【推测】）、日志环容量（64 KB/16 B=4,096 事件，10 事件/s → 409 s 上限）。因此**自主存活窗口硬上限 30 s**，超时强制唤醒对账；对账失败走安全回退（仅保留 FOE 已建流，新流排队/丢弃，绝不写坏表）。

### 3.5 安全回退点（逐点定义，不允许「黑盒降级」）

| 触发 | 回退动作 | 最坏影响 | 证据/约束 |
|---|---|---|---|
| FOE miss 且 NPU 异常队列满（深度 256）/ 表项或 credit 不足 | 上送 ARM 慢路径；该流不卸载，走 PPE 默认路径 | 首包延迟 +20–100 µs；该流吞吐下降 | 【待实测】队列深度；禁止覆盖在用表项 |
| Hart6 AOT 超时 / stall | AOT → `FALLBACK_ARM`（包不丢不消费）；stall → 唯一 BYPASS 白名单 | 算子退化为 ARM；遥测/AOT 降级 | master-spec §3.2、C11 |
| Hart5/7 stall | **NONBYPASSABLE** → host WDT 全簇重载 | 399–463 ms 断流（EV12） | master-spec C11；需双代 FOE 保活缓解 |
| Q8 事件未确认 / SRAM 分配不匹配 | 事件环 drop-oldest + 计数；分配断言拒绝启动 | 丢遥测事件，不丢包；不静默泄漏 | BUG-07、BUG-04 修复 |
| ARM 休眠超时 30 s | 强制唤醒对账；失败进入 safe mode | 新流被拒/排队 | §3.4 |

### 3.6 NPU 绝对禁区（不得迁移）

| 功能 | 禁止原因 | 量化依据 |
|---|---|---|
| TLS 1.3 / QUIC / WireGuard ChaCha20 | 无 AES/SHA/NEON/FPU；32 位；480 KB 装不下记录层 | §2.4；SOE 仅 AES（EV11） |
| 控制协议与本地服务（BGP/OSPF/Babel/VRRP、文件系统/OTA/日志/SSH/ubus/netifd） | 需要 MMU、页缓存、进程模型、大内存、浮点/字符串 | NPU 无 MMU（EV5）；64 KB Data SRAM 已被固定表占满 |
| conntrack ALG（SIP/PPTP/FTP） | 有状态深度解析、期望表 | 时延与内存均不划算 |
| nftables 复杂规则 / 大 ipset / L7 DPI / 10 万流表 | 规则规模、更新频率与内存 | FastTable 仅 16 KB（768 条 16B）；Buffer SRAM 余 4,512 B（EV7） |
| 64 位统计/浮点遥测 | RV32 需多指令模拟 | 用硬件 MIB/定点直方图替代 |

---

## 4. Tier 0/1/2 与「CPU 零消耗」度量方法

### 4.1 Tier 0（可承诺、写进验收）

**定义**：同一台 XR1710G、同一内核、同一 mt76 补丁集；基线 = 关闭 PPE/HWNAT/flow-offload 的纯 Linux 转发（bridge+nftables+conntrack）；目标 = 开启 PPE FOE + NPU（本文架构）。

| 编号 | 验收项 | 门槛 | 说明 |
|---|---|---|---|
| T0-1 | `c_dp`（1518B 已知流，FOE 命中 ≥99.9%） | **≤0.05 cycles/pkt** | 基线 ≥5,000 → **≥1e5×** |
| T0-2 | `c_dp`（256B 已知流 + ACL + L4S） | ≤0.10 cycles/pkt | 基线 ≥5,000 → ≥5e4×；基线 ≥10,000 → ≥1e5× |
| T0-3 | `c_total`（含建流+housekeeping，5 Mpps） | ≤0.5 cycles/pkt（要求 H ≤2.25 M cyc/s，即 ≤0.17% 单核）且单独报告 | 整机口径倍率 1e4–5e4×，**不承诺 1e5×** |
| T0-4 | 归属消融（2×2：FOE on/off × NPU on/off） | 四象限可解释，误差 <5% | 证明不是把功劳记错 |
| T0-5 | 中断/唤醒 | ≤100 IRQ/s；CPU idle ≥99.5% | 排除「偷偷逐包唤醒」 |
| T0-6 | 稳定性 | 72 h 零 WDT、SRAM 泄漏 0、p99 不劣化 | EV12 已有 400 ms 级恢复基线 |
| T0-7 | 功耗 | 整机 ≤ 基线 +0.5 W（同吞吐） | 不靠加功耗换性能 |

**Tier 0 成立的前提（缺一不可）**：① FOE 命中率 ≥99.9%；② 建流由 NPU 写 FOE（否则 F>10 flows/s 即破坏 c_total）；③ 无逐包 mailbox/中断；④ 归属消融通过；⑤ 基线在同一机器上实测，而不是引用宣传值。

### 4.2 Tier 1（整机现实收益，保守–乐观区间）

| 维度 | 保守 | 乐观 | 关键假设 |
|---|---|---|---|
| 64B 吞吐 | 0.9→8 Mpps（8.9×） | 1.5→14.8 Mpps（9.9×，线速） | 基线受 ARM 周期限制；PPE 直通无瓶颈 |
| 1518B 吞吐 | 6→9.5 Gbps（1.6×） | 10→9.9 Gbps（1.0×，已近线速） | 基线视软件栈而定；线速封顶 |
| Wi-Fi p99（满载） | 90→35 ms（2.6×） | 130→20 ms（6.5×） | 参照 AN7583 AQM PoC（94–131→20–31 ms），MT7996E 待实测 |
| 整机功耗（同吞吐） | −5% | −12% | CPU 动态 1–2 W 移除；NPU 0.3–1 W 新增（【推测】） |
| 每焦耳吞吐 | +5% | +14%（同吞吐）/ ~11×（64B 满载） | 吞吐涨幅大于功耗涨幅；静态功耗 ~10–12 W 是地板 |
| CPU 占用（满载） | 30–60%→<5% | →<1%，idle>99% | 无逐包 ARM 工作 |

### 4.3 Tier 2（物理不可达，禁止写入验收/宣传）

- 整机所有指标 1e5×；整机效率 1e5×；整机吞吐 1e5×（需基线 ≤0.2 Mbps）。
- ARM 绝对 0 指令、CPU 零功耗、整机零功耗。
- NPU 替代 ARM 跑 TLS/路由协议/文件系统/通用计算（算力仅 0.43–0.64×）。
- 「8 核 NPU 独立承载 10G 64B 全特性」（需 30.9 hart，§2.3）。
- 「480 KB 随便加表」（余 4,512 B，§2.5）。

### 4.4 度量方法与防偷换

1. **perf 周期法 + tracepoint 法**：`perf stat -a -e cycles,instructions,cpu-clock,context-switches -- sleep 60`，同 pps 两次采样；`c_dp = [(C2−C1) − (C_idle2−C_idle1)] / (P2−P1)`，`P` 用 NIC/NPU 双计数交叉校验（丢包必须为 0）；同时用 `irq:softirq_entry/exit`、`sched:sched_switch`、`net:*` 确认没有逐包 softirq，mailbox IRQ ≤100/s。
2. **NPU/PPE 双侧证据**：NPU 读 NDBG `mcycle/minstret` 每 hart 增量、`beat/mails/traps`（EV12）、telemetry `clock_hz` 与 lane 计数；PPE 读 FOE 命中/未命中（`0x1FB50000` 或 ethtool -S，【待实测】）。**PPE 的功劳不得记到 NPU**。
3. **功耗**：墙插功率计（0.1 W 分辨率），A/B 交错 3×10 min，记录温度；整机 Gbps/W 与 CPU 域电流分开。
4. **归属消融（关键）**：2×2 矩阵 {FOE on/off}×{NPU on/off}，四象限的 `c_pkt` 必须满足：关掉 NPU 后仍低 → 是 PPE 的功劳；关掉 FOE 后仍低 → 是 NPU 的功劳。**任何一项功劳必须落在一个象限里，否则视为测量错误。**
5. **反偷换检查清单**：包数守恒 `in = FOE_hit + NPU + ARM + drop`（误差 <0.1%）；`context-switches/s`、IRQ/s 与 pps 解耦；基线可复现（关 offload 后必须回到 5,000+ cycles/pkt）；NPU 计数器与 CPU perf 同时采集，禁止只报一边；SOE 加解密必须由 SOE 侧计数（`0x1fbfa000`，PR #465），NPU 只做外层封装，二者不得混记。

---

## 5. 参考工作负载：XR1710G Extreme Zero-CPU

### 5.1 定义

1,000 条已知五元组（IPv4 700 + IPv6 300，TCP 600/UDP 400，预热后不新建，另设 100 flows/s 建流相验证 `c_total`）；WAN↔LAN2 双 10G 双向，1518B 与 256B 两段各 10 min；Wi-Fi 6 GHz EHT320 单站已知流（MT7996E，下行 1500B 聚合帧）；200 条 VXLAN/GRE/PPPoE 已建隧道流；STA-QLimit + L4S、768 条 ACL、16 lane 遥测、30 s 老化。

### 5.2 逐段数据流与预算（每包 ARM 周期 + NPU hart）

| 段 | 负责硬件 | ARM cyc/pkt | NPU cycles/pkt | hart（1518B/256B） | 失败回退 |
|---|---|---:|---:|---:|---|
| 1 10G RX/QDMA → PPE parse/FOE 查表 | PPE | 0 | 0 | 0 | FOE miss → 段 9 |
| 2 L2/L3/NAT 改写 | PPE + HW patch | 0 | 0 | 0 | 表项失效 → 段 9 |
| 3 隧道外层（已建流） | PPE FOE + Bridge 4-Patch | 0 | 0 | 0 | 无模板 → Hart5 |
| 4 ACL（768 条） | NPU Hart5（或 PPE，待实测） | 0 | 80–150 | 0.08–0.15/0.45–0.85 | 表满 → PPE 默认 |
| 5 L4S/ECN | NPU Hart5 | 0 | 60–100 | 0.06–0.10/0.34–0.57 | credit 不足 → 不标记 |
| 6 Wi-Fi RX 分类/BA | NPU Hart1 | 0 | 1,660/frame | 0.93/1.88* | 异常 → 上送 |
| 7 Wi-Fi TX + AQM | NPU Hart2 | 0 | 1,039–1,194/frame | 0.58–0.67/1.35* | AQM 关闭 → 直发 |
| 8 TX Done | NPU Hart3 | 0 | 168/token | 0.10 | 缓存失效 |
| 9 首包/FOE miss | NPU → ARM 兜底 | 0（NPU 写 FOE） | 2,000–3,000/flow | 0.0003（100 flows/s） | 队列满 → ARM |
| 10 遥测 | NPU Hart6 | 0 | 5–15 | 0.005–0.015/0.03–0.09 | AOT 超时 → ARM |
| 11 老化（30 s） | NPU Hart0/6 | 0 | ~100/条 | 0.004 | ARM 对账 |
| 12 管理/异常 | ARM | 按事件 | 0 | — | 安全回退 |

\* Wi-Fi 帧率按 1500B 聚合、6 GHz 5.5 Gbps 估（~0.46 Mpps，【推测】）；256B 段若达 2 Gbps，Hart1 ~1.9、Hart2 ~1.4 hart，**必须降帧率或改 PPE 直通**。

**hart 占用汇总（1518B 参考负载）**：Hart1 0.93、Hart2 0.67、Hart3 0.09、Hart4 0.15（refill）、Hart5 0.30、Hart6 0.02、Hart7 0.05、Hart0 0.02 → **2.23/8**，余量 5.77 hart。**256B + ACL + L4S**：Hart5 需 1.13（>1 hart）→ 必须把 ACL 拆到 Hart7 或交 PPE，否则 Hart5 成为瓶颈（设计红线）。

### 5.3 内存预算（严格不超 EV7）

| 区域 | 容量 | 已用/规划 | 余量 | 说明 |
|---|---:|---:|---:|---|
| Buffer SRAM | 491,520 B | 487,008 B（EAGLE=1，EV7） | **4,512 B** | **不新增任何 Buffer 表**；如需新环必须先缩 TDMA TX（0x10000→0x4000，参照 AN7583） |
| type 41 AQM | 24,576 B | 已分配 | — | 1,024 STA×12 B + probe |
| type 140 隧道 | 7,680 B | 已分配 | — | 32×192 B 模板 + 96×16 B 流 |
| Data SRAM | 65,536 B | 固定区（NDBG/eMLSR/FastTable/TLM/L4S） | 0（仅内部 slack） | FastTable 16,384 B：头 256 + 桶 16,128；16 B/条 → 1,008 条，规划 **768 条** |
| DRAM 预留 | 372,736 B | 事件日志 65,536 + 老化影子 16,000 + 直方图 32,768 = 114,304 | 258,432 | 事件日志 4,096×16 B；老化 1,000×16 B |

**明确不可行**：1,000 条 ACL + 1,000 条分类 + 大流表同时放 FastTable 16 KB（需 24,000+ B）；必须把分类交给 PPE FOE，NPU 只保留 768 条 ACL。

### 5.4 把 1e5× 变成可复现实验（6 步）

1. RAM-only 启动（`initramfs-recovery.itb`，`tftpboot 0x85000000`），断言 `version: TLB7.8...`、`sram_allocs=25`、`sram_used=487008`、`traps=0`（EV7/EV12）；关闭 offload 采基线（1518B/256B 固定 pps 各 60 s，`perf stat` 3 次）。
2. 计算 `c_base = Δcycles/Δpkt`，必须落在 2,000–20,000；然后开启 PPE FOE + NPU，同一 pps 重跑，计算 `c_dp` 并验证 ≤0.05/0.10。
3. 2×2 消融（FOE×NPU）四象限验证归属；任一象限解释不了即判失败。
4. mailbox/IRQ 审计（PLIC 计数、`irq:softirq_entry`/bpftrace），确认 ≤100 IRQ/s；NPU 侧读 `ndbg` 每 hart `beat/mcycle` 与 telemetry `clock_hz/lane`，确认工作量与预期一致。
5. 功耗 A/B：墙插功率计，同吞吐 3×10 min 交错；故障注入：MIB14 STALL Hart6 → 转发不中断；Hart5 stall → 预期 NONBYPASSABLE + 400 ms 级重载（记录损失包数）；ARM 休眠 30 s → 对账成功/失败路径各一次。
6. 72 h 稳定性：SRAM 零泄漏、WDT 0、p99 不劣化、日志环不丢事件；输出 CSV + 图 + SHA-256 清单。**通过判据**：T0-1..T0-7 全绿；同一脚本在基线与目标各跑一遍、结果可 diff；所有数字带 3 次采样与 95% 置信区间。

### 5.5 已知失败模式与对策

| 失败模式 | 现象 | 对策 |
|---|---|---|
| E2 TDMA 环满丢锁 / E4 Ch3 分片黑洞 | Hart7 永久死锁；分片包消失 | ClankerNPU 已修 E2；Hart5 接管 Ch3 + 计数断言 |
| E7 日志死锁 | trap 二次异常冻结 | `HAS_LEAN_TRAP` + 先写 NDBG 再打印 |
| FOE 与 conntrack 不一致 | 老流被错误放行/丢弃 | NPU 老化 + ARM 对账；双代 FOE |
| 过载/风暴（Hart5、Mailbox） | 256B+ACL+L4S 积压；CPU 被逐包唤醒 | ACL 拆 Hart7 或 PPE 硬件 ACL；Q8 批量+序号+退避；IRQ 预算硬门禁 |
| SRAM 余量误判 | 新表覆盖 type129 | 编译期断言 + `sram_allocs` 运行时断言（EV7 余 4,512 B） |

---

## 6. 禁止写法：不得掩盖 SRAM/算力上限

| 禁止口径 | 为什么错 | 正确写法 |
|---|---|---|
| 「8 核 NPU 足以承载 10G 64B 全特性」 | 1,660 cycles/frame → 30.9 hart（§2.3） | 「64B 线速由 PPE 直通；NPU 只做异常/计数」 |
| 「480 KB SRAM 可扩展任意表」 | 余 4,512 B（EV7） | 「新表必须先从 TDMA TX 环腾出，或进 DRAM 372,736 B」 |
| 「NPU 替代 ARM 跑 TLS/路由」 | 0.43–0.64× 算力、无 MMU/FPU/加密 | 「TLS/路由留在 ARM；NPU 只做无状态前置」 |
| 「CPU 绝对 0 指令/零功耗/整机效率 1e5×」 | H>0、静态漏电、η≤48×（§2.7） | 「数据面 c_dp≤0.05；CPU idle≥99.5%；η +5%–14%（64B 满载 ~11×）」 |
| 「PPE 的工作是 NPU 的」 | 归属偷换 | 2×2 消融 + 包数守恒 + 分 owner 计数 |
| 「NPU 主频 500–800 是假设」「10G 256B=1.488 Mpps」 | 实机读数 800 MHz（EV6）；1.488 是 1 Gbps 值 | 「实机 PLL 读数 800 MHz，待独立标定 ±1%」「256B=4.529 Mpps」 |

---

## 7. 待实测参数与风险排序

| 优先级 | 参数 | 影响 | 测法 |
|---|---|---|---|
| P0 | ARM 实际频率与软件转发 `c_base` | 1e5× 的分子；决定基线是否 ≥5,000 | `cpufreq` + `perf stat -e cycles`，offload 关，固定 pps |
| P0 | NPU 单包真实成本（KITE/Eagle/AQM/ACL） | 决定 hart 数与 64B/256B 可行性 | `PROF=1` + `mcycle/minstret`，同 pps 扫帧长 |
| P0 | FOE 命中率与 NPU 能否写 FOE | Tier 0 的前提；决定建流摊销 | `0x1FB50000` 计数/ethtool -S；NPU 写表 A/B |
| P1 | Buffer SRAM 端口宽度/带宽、D-cache 行为；ARM 唤醒延迟与 NPU 电源域独立性 | 64B 线速上限；深睡/自主存活边界 | 微基准（SRAM copy/MMIO 读循环）；`cpuidle` + PLIC 打点 |
| P1 | PPE ACL/L4S 硬件能力 | 决定 NPU Hart5 是否过载 | 寄存器/固件逆向 + 实测 |
| P2 | 整机功耗（idle/load）；Wi-Fi 6 GHz 实际 MPDU pps 上限 | Tier 1 区间；Wi-Fi hart 预算 | 墙插功率计；TR-471/外置仪表 |

---

## 附录 A：公式与数值核对

- 包率：`pps = 1.25e9/(L+20)`；64→14,880,952；256→4,528,986；1518→812,744。
- 预算与 hart 数：`B = f/pps`（800 MHz：64B=53.8、256B=176.6、1518B=984.3）；`N = pps·c/f`（c=1,660 时 64B=30.9、256B=9.4、512B=4.9、1518B=1.69）。
- 数据面倍率：`R = c_base/c_dp`；5,000/0.05=1e5；20,000/0.05=4e5；2,000/0.05=4e4。
- 总口径：`c_total = c_dp + F·c_flow/pps + H/pps`；F=1,000、c_flow=20,000、pps=5M → +4.0 cycles/pkt。
- CPU 动态能耗：`e_pkt = c_dp·E_cycle`；E_cycle 0.05–0.2 nJ → 5,000 cycles = 0.25–1.0 µJ/pkt，0.05 cycles = 2.5–10 nJ/pkt。
- 整机效率上界：`η_max/η_base = (T_ceiling/T_base)·(P_base/P_floor) ≤ (20/0.7)·(20/12) ≈ 48×`；8 核算力 `8×800 MHz×1 IPC = 6.4 GIPS`，ARM `4×1.3 GHz×2.3 = 11,960 DMIPS`。

## 附录 B：引用索引（与正文内联引用一致）

- `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md` §1.1/§1.3/§1.4（内存布局）、§3（8-hart 分工）、C06/C08/C11。
- `docs/npu-moonshot/phase1-hil-verification-report.md` §1–§2（热重载、NDBG、SRAM）；`phase0-re-diff-report.md` §1（PPE 616 处 MMIO、SOE 0 命中）。
- `.npu-moonshot-tmp/live2_npu.txt:3-17`（版本/25 块/487,008 B/800 MHz）；`live2_dmesg_log.txt:64,85,93,101`（重载 399/463/459/457 ms）。
- `.npu-moonshot-tmp/ClankerNPU/docs/`：`platform.md:112-161`、`wifi-kite.md:113`、`wifi-eagle.md:132-134`、`benchmark-an7583-mt7993.md:479,488-492`、`npu_timer.c:122-138`。
- 外部：Cortex-A53 2.3 DMIPS/MHz；OpenWrt PR #22397（4×A53、2 GiB DDR4-2666、MT7996 BE19000）；XDP2 性能数据（A53 解析 119 ns/pkt）。
