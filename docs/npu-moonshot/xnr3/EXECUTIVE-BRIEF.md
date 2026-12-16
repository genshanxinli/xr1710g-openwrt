# XR1710G NPU 重构方案 v3.0（XNR-3）· 执行摘要

> 完整方案：[`xr1710g-xnr3-refactor-v3.md`](xr1710g-xnr3-refactor-v3.md)  
> 子报告：[`reports/t1…t6`](reports/)；内存复算：[`reports/mem_budget.py`](reports/mem_budget.py)  
> 硬条件：Gemtek XR1710G（Airoha AN7581GT）4×Cortex-A53，板级 1.35 GHz turbo（nominal 1.2 GHz，1.4 GHz 不进四核基线）；2 GiB DRAM；8×RV32IMAC NPU@~800 MHz（固件自报待墙钟标定）；MT7996 Wi-Fi 7；双 10G RTL8261BE；512 MiB SPI-NAND（UBI 约 439 MiB）、无 USB。  
> 状态：设计定稿；**当前无 c_base/c_dp 实测，Zero-CPU Certificate = FAIL/未签发**，所有性能/内存数字须 XR1710G 同机 HIL。

## 一页结论

1. **NPU 的定位**：有状态数据面协处理器，不是通用 CPU、不是 AI 加速器。8×RV32IMAC@~800 MHz 无 MMU/FPU/NEON/加密/SIMD；10G 线速靠双 PPE FOE（16K）+ QDMA；**有线已知流直走 PPE，只有 Wi-Fi/隧道/显式绑定 Bridge 的流走 NPU**；PPE/SOE/EIP93 的功劳不能记到 NPU。
2. **四项任务结论**：
   - **利用全景**：v3 重编 18 类 **153 条**（v2 的“58 条”经复核不成立，r1 实际 77 条含重复/不适用；153 条也含映射/证伪/研究项，不等于 153 项已实现）。主干：PPE 已知流 0-CPU 转发、NPU Wi-Fi RX/TX/BA/RRO/eMLSR、Bridge 4-Patch/隧道/分片、L4S/AQM/ACL、遥测/TR-471、AOT、W3 自愈。
   - **未开发能力**：44 候选 → **14 个 Top**，10 个为 v2 未提新点。最优先：T11 外设只读普查（SOE/EIP93/TRNG/PCIe 对 NPU 是否可见）、T1 FOE flow-master（研究）、T8 PMP 沙箱探测、T6 黑匣子、T2 软件在环 4-Patch、T3 AOT 数据面与特权提交代理、T4 无状态控制面自源模板、T13 Host 批量化。
   - **10 万倍/效率/CPU 0**：**仅在稳态 FOE-hit 数据面每包可归因 ARM 周期 `c_dp` 及同口径 CPU 动态能耗上成立**：同机 `c_base≥5,000 cycles/pkt` 且 `c_dp≤0.05` → ≥10^5×。整机 `c_total = c_dp + s_slow·c_base + F·c_flow/pps + Λ_ctl·c_ctl/pps + H_total/pps` 必须单独报告；实测 H_total≈6.25M cycles/s 下，5 Mpps、F=0、无控制事件也约 **1.30 cycles/pkt（≈3.8×10³×）**，64B 线速约 **0.47（≈1.06×10⁴×）**。整机吞吐/整机每焦耳效率/绝对 0 指令 0 功耗均不承诺 1e5×；墙插效率提升为低个位数百分比量级。
   - **2 GB 拉满**：DTS no-map 精确 **182.09 MiB**；内核/DTB/vmemmap/SWIOTLB 等约 44 MiB；`MemTotal` 预算 **≈1,822 MiB**（不是 v2 的 1,866；实机 meminfo 为准）。`Cached` 含 Shmem，真文件缓存受 439 MiB UBI 限制（≤约 420 MiB），故 v2 的 `Cached≥933 + MemFree≤55` 不可诚实同时成立。v3 给出 A/B/C 默认档，并新增 **A-max/B-max 拉满档**：有界取证/采样环 1,175/907 MiB，MemFree≈55 MiB，物理占用 **97.0%**，MemAvailable 约 **372/319 MiB（≥300 硬底）**；不伪造 cache、不写 NAND 凑缓存；必须有真实消费者且环可紧急收缩。
3. **CPU 0 四级**：**ZC0 数据面**=已建流 FOE-hit 每包 0 ARM 指令/0 唤醒/0 数据面 IRQ/0 skb；**ZC1 控制面按需**=事件/批/租约到期才唤醒，批量门铃+Q8 聚合，`d_ctl`/`Λ_ctl` 可测（不是 0）；**ZC2 clean-idle**=clean 档 `I_task≥99.8–99.9%`，启用 CPU_IDLE/PSCI 后另要求 `I_lp` 与墙插 A/B（当前 `CPU_IDLE/SUSPEND/PSI` 未开、DTS 无 idle-states，只能证 `I_task`，不能签深度低功耗）；**绝对零（ZC3）**=0 指令/0 功耗，物理不成立。新流自主安装（flow-master）另列可选 **`ZC-flow`**（P1 研究；现状仅 host 构造 80 B + HWNAT_API mailbox → NPU 写入，不是自主装流）。
4. **v3 默认裁剪 AI**：NPU 微 AI、本地 LLM/RAG、云网关全部不进默认镜像与 ZC/1e5× 验收；Hart6 只遥测+AOT；1 MiB Arena 地址空闲但未实现 → 冻结；B11 做零 AI 镜像断言。C 档“夜间 1B”仅隔离维护窗口压力表（权重 768 MiB 无法存进 439 MiB UBI，只能 RAM/网络加载），默认关闭。

## 六个重构动作

1. **校准事实**：MemTotal≈1,822；L2 按 256 KiB 保守（DTS 512 KiB vs 启动日志 256K+256K SRAM，待 HIL）；EAGLE image 95,292 B、栈至 0x84037440、Data SRAM 10,592 B（v2 的 15.9 KiB 是 KITE）；800 MHz 需墙钟标定；7.5 h idle 99.884% 含流量，非 clean。
2. **补内核 PM/观测前置**：`CPU_IDLE + ARM_PSCI_CPUIDLE + DT idle-states`（不启 SUSPEND）、`PSI=y`（或正式改用替代指标）、挂 cgroup2；当前 `performance` governor + 1.35 turbo；idle 高≠功耗低。
3. **接通休眠固件能力**：AN7581 紧凑 AQM/STA-Q（type41 24 KiB）、FastTable（16 KiB DRAM）、tunnel_ext（type140 7.5 KiB）、AOT 已在固件内，但宿主 transport 缺失、`DEVMEM=n`、helper 缺 → dormant；**新增受控 MIB/netlink/debugfs 传输（白名单/magic/长度/gen/seq/CRC，先只读后单服务）**，比重写 SRAM 表便宜。
4. **停止新增 SRAM 表**：Buffer SRAM 实占 487,008/491,520 B（余 4,512 B，guard 后 416 B）；Data SRAM 低 32 KiB 按已满保守；新状态只进 DRAM 或复用；高 32 KiB 别名先写读验证。
5. **四平面归位**：H=PPE/SOE/EIP93/QDMA；N=NPU Hart1–4 Wi-Fi + Hart5/7 慢路径 + Hart6 遥测/AOT + Hart0 自愈（不重排 Hart、不动 Hart4）；C=A53 按需服务（TLS/QUIC/WG/路由/文件系统/控制面留 A53）；M=2GB 工作集。
6. **证书化验收**：同机 c_base/c_dp、s_slow/c_total、2×2 归属、包数守恒、IRQ/wakeup、NPU 计数、墙插功耗、72 h 稳定性 + B0–B12；当前 FAIL。

## 关键数字与口径

| 项 | 数值/裁定 |
|---|---|
| 10G 线速 pps（L+20B） | 64B=14.881、256B=4.529、512B=2.350、1518B=0.813 Mpps；每 Hart@800MHz 周期=53.8/176.6/340.5/984.3 |
| 1e5× 条件 | `c_base≥5,000` 且 `c_dp≤0.05`；`s_slow=1e-3` 时慢路径就 5 cycles/pkt；整机 1e5× 需 H_total≤250k cycles/s（5Mpps）/744k（64B），当前 6.25M 超限 25×/8.4× |
| 7.5h 低负载 idle | 99.884%，H_total≈6.25M cycles/s@1.35GHz（含 STA/iperf3，不是 clean） |
| no-map | 190,935,040 B = 182.08984375 MiB；固定开销约 44 MiB；MemTotal 预算 1,822 MiB |
| 内存档位 | A: ring 512/free 718/真缓存 320/util 60.6%/avail≈1035；B: 640/322/256/82.3%/≈586；C opt-in: 1B 1088/free 370/≈436；**A-max: ring 1175/free 55/真缓存 320/util 97.0%/avail≈372；B-max: ring 907/free 55/真缓存 256/util 97.0%/avail≈319** |
| NPU 内存 | 低 1GiB 窗；`npu_dma` 12 MiB（mt76 约 10.7 MiB 为外部 RFC 测量，本机待测）；16 MiB coherent pool 仅跟踪；否决 `npu_page` 64–96 MiB；`npu_binary` 8 MiB 待 E1，失败则 DTS 10→2 MiB 还 +8 MiB Linux |
| EIP-93 | 已 probe：`PE(0xfe007:0x41710041)` 第一字段 OPTION_1=0xfe007 含 AES/3DES/AES key128/192/256/MD5/SHA1/224/256；无 GCM/CCM/ChaCha/SHA512、无 tlsdev、无 XFRM packet offload（INET_ESP_OFFLOAD=n）、CRYPTO_USER_API 关；只是 crypto API lookaside，不接 kTLS，不是 NPU/ZC0 |
| SOE | 当前 7.4 树无 DT/驱动/补丁（仅外部 RFC/社区）；NPU 对 SOE 0 MMIO；不进基线 |
| NPU 写 FOE | host 构造 80 B → HWNAT_API mailbox → NPU `sram_set_entry`/`ppe_tbl_cmd` 写入（已存在）；自主装流/老化/对账未实现；flow stats func4 未实现 |
| 休眠固件能力 | 紧凑 AQM 24 KiB（MIB13）、FastTable 16 KiB（MIB17–20/28/29+q5）、tunnel_ext 7.5 KiB（MIB22/24–27）、AOT（q6）；当前宿主入口缺失，实际 dormant |
| 当前未通过 | B0（c_base/c_dp 未测）、B9（CPU_IDLE/PSI 未开）、B10（MemTotal 未测、A-max 需消费者）、B11（镜像审计待做）、B12（ZC-flow/自源模板未实现）；证书 FAIL |

## 路线图

- **P0 真值（1–2 周）**：MemTotal/CPU freq/governor/L2/swiotlb/npu_dma/PLL 原值+mcycle 墙钟；Data SRAM 高 32K 写读；E1 8 MiB；同机 c_base/c_dp/s_slow/c_total+2×2；T11/T1/T8 只读探测（Hart6，不动 Hart4）；EIP93 ESP 初测；10G PCS 链路门禁。
- **P1 ZC0+XNR+内核 PM（3–5 周）**：manifest/预算/看门狗；批量命令环+单 doorbell+Q8 聚合；受控 MIB transport（先只读）；修 telemetry 包计数；RAM-only 重编 CPU_IDLE/PSCI/idle-states/PSI+cgroup2；B0/B1/B9。
- **P2 工作集+Wi-Fi/隧道/加密（4–6 周）**：A/B/A-max/B-max 档+xr-memd；AQM/STA-Q、FastTable、tunnel_ext、AOT 激活与单服务验证；Wi-Fi 7/隧道/分片/ACL 压测；EIP93 ESP A/B；npu_binary/coherent pool 决策；B2–B5/B7/B8/B10。
- **P3 闭环与可选自治（6–8 周）**：XOC 策略编译器/审批/回滚；B11 零 AI 镜像；ZC-flow flow-master、自源无状态模板（P1 LLDP/CFM TX；P2 已知邻居 ARP/NS/echo）、AOT 数据面、租约深睡、单 Hart 复位、非热 Hart WFI、coherent pool 影子 24 h；B12；未过不启用。

## 立即做（本周）

1. 实测 XR1710G `/proc/meminfo`、`/proc/interrupts`、`/proc/vmstat`、逐核 idle、cpufreq 运行态、L2 启动日志、PLL 原值、swiotlb、`npu_dma`；回填 `mem_budget.py --memtotal`。
2. 做 T11（Hart6 只读外设普查）、T1/T4 绑定证据包、T8/T9 只读探测、Data SRAM 别名写读、1 MiB Arena/8 MiB E1 写读（RAM-only）。
3. 同机测 `c_base`/`c_dp`/`s_slow`/`c_total` + 2×2 + 包数守恒（先用 NIC/PPE 计数；telemetry 计数修复后再用）。
4. 修 telemetry 包计数；新增受控 MIB transport 原型（先只读）；Q8/批量命令环设计；去掉逐包 printf/mailbox。
5. 准备 RAM-only 内核重编（CPU_IDLE/PSCI/idle-states/PSI）与 cgroup2 init；不要等 P2。
6. 落 A 默认档与 `mem_budget.py check`；有真实取证消费者后再开 A-max/B-max；接 EIP93 ESP A/B 与 10G PCS 门禁。

## 明确不写进验收/宣传

整机吞吐/整机效率/每焦耳 10 万倍；ARM 绝对 0 指令/0 功耗；NPU 替代 A53 跑 TLS/路由/文件系统/LLM；8 Hart 扛 10G 64B 全特性；NPU 自主装 FOE 已实现；SOE IPsec 已保证；EIP93 支持 GCM/ChaCha/kTLS；把 EIP93/SOE/PPE 功劳记 NPU；把 99.884% 低负载 idle 写成低功耗/clean 已达成；用 tmpfs/anon/写 NAND 伪造 2GB 拉满；用慢路径移出分母凑 1e5×。

> 最终交付：完整方案见 [`xr1710g-xnr3-refactor-v3.md`](xr1710g-xnr3-refactor-v3.md)；六份子报告与复算脚本在 [`reports/`](reports/)。
