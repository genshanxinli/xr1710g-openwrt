# T3 — Zero-CPU v3：XR1710G 的 CPU 零触碰数据面、占空比控制与诚实效率边界

> 对象：XR1710G（4×Cortex-A53@1.35 GHz、2 GB、8×RV32IMAC@800 MHz、双 PPE FOE、SOE、QDMA、MT7996E）。
> 口径：v3 独立重算；证据标签【已核实】＝本仓库/实机；【估算】＝由已核实参数推导；【待实测】＝必须 HIL。
> 关系：v3 不继承 v2 的冲突数字；纠正点见 §8。本文只写方案与验收，不修改固件/内核。
> **主方案裁定（2026-12-16，权威）**：v3 默认镜像 **0 运行时 AI**（NPU 微 AI、本地 LLM/RAG、云网关全部裁撤，B11 零 AI 镜像断言）；本文涉及 AI/RAG/LLM/微模型的内容（§0.6、M25/M26、Service 档等）仅作“服务窗口/研究边界”与证伪说明，不进默认镜像、不进 ZC0/1e5×；以主方案 [`../xr1710g-xnr3-refactor-v3.md`](../xr1710g-xnr3-refactor-v3.md) 附录 A 为准。

---

## 0. 结论先行

1. **10 万倍只在“稳态数据面 CPU 周期/包”上成立**：同机 `c_base≥5,000 cycles/pkt` 且 `c_dp≤0.05 cycles/pkt`，即 `R_dp=c_base/c_dp≥1e5`。它不包含建流、管理、housekeeping、NPU/SOE/PPE 的开销，也不等于整机吞吐或整机效率。
2. **CPU 真正不做事的范围是 ZC0**：对已建立、由 PPE FOE 命中的稳态流，逐包 0 条 ARM 指令、0 次 ARM 唤醒、0 次数据面中断、0 次 skb 分配；有线已知流同时做到 NPU 逐包 0 周期。Wi-Fi 已知流走在既定 NPU S0 路径，CPU 为 0 但 NPU 不为 0。
3. **C0 不是绝对零**：控制面按需唤醒（ZC1）、clean 档空闲（ZC2）仍有 Linux 定时器、RCU、beacon 管理、日志、租约对账、SSH/OTA、AI 网关等。CPU 静态漏电、NPU/PHY/DRAM 静态功耗、Wi-Fi beacon 决定了“绝对 0 指令/0 功耗”不成立。
4. **总 CPU 口径不是 1e5×**：实测空载 `H_total≈6.25M cycles/s`（4 核合计，99.884% task-idle 折算）。5 Mpps 时仅 housekeeping 就贡献 1.25 cycles/pkt；即使 `c_dp=0.05`，`c_total≈1.30`，相对 5,000 基线只有约 3.8×10³×；64B 线速约 1.06×10⁴×。**不要报整机/总 ARM 口径 1e5×。**
5. **当前内核不能证明“真正低功耗”**：`.config` 中 `# CONFIG_CPU_IDLE is not set`、`# CONFIG_SUSPEND is not set`、`# CONFIG_PSI is not set`、默认 `performance` governor。当前只有 arch 的 WFI 空闲路径；`/proc/uptime` 的 99.884% 是 idle-task 时间，不是 cpuidle/PSCI 低功耗驻留。ZC2 必须分开“空闲率高”和“低功耗驻留”。
6. **硬件快路径的底座是 PPE/QDMA，不是 NPU**：已知流转发、NAT、PPPoE/VLAN、硬件 ACL/计数、4-Patch 常量改写应由 PPE+Bridge 完成；NPU 只做 PPE 不能做的有状态慢路径、Wi-Fi S0、分片重组、AQM/L4S、遥测（AI 已裁）。把 PPE 的 0-CPU 记到 NPU 账上是造假。
7. **NPU 写 FOE 已有通路，但还不是自主建流**：固件可把 host 提供的 80 B 表项写到 PPE entry window 并触发 `ppe_tbl_cmd`；当前由 host 通过 mailbox 触发、host 构造表项。把它升级为 NPU 自主安装可服务**预授权流/高 churn**，但必须解决 conntrack/FOE 双写一致性、老化、冲突与回滚，列为 P1/P2，不能先写进承诺。
8. **EIP93 不是 NPU，也不是 kTLS offload**：EIP93 是 A53 侧 host-driven crypto 引擎，支持 skcipher/hash/authenc（AES-CBC/CTR、DES/3DES、HMAC 等），**不注册 gcm/ccm/chacha20poly1305**；驱动用 descriptor+IRQ/tasklet，有 256 B/512 B 小请求软件回退。当前 Airoha 以太网驱动没有 `tlsdev_ops`/`NETIF_F_HW_TLS`，kTLS 现树没有硬件卸载、只走 A53 软件路径。
9. **IPsec 的“逐包 0 CPU”只能来自 PPE+SOE 内联 ESP**（ARM/PPE 侧配置，NPU 固件对 SOE 0 次 MMIO）；EIP93 只可能在 A53 内核 crypto 路径加速部分 ESP/crypto 原语，IKE/SA/策略和大部分异常仍在 A53。SOE 工作不能记入 NPU。
10. **普通控制面无法全部迁走**：Wi-Fi 管理/EAPOL/MLO 状态机、路由协议、DHCP/DNS、TLS/QUIC/WG、文件系统/OTA/SSH、日志归档、AI 网关、RAG/LLM 的 MMU/NEON/加密/存储需求与 NPU 不匹配。可移走的是它们的**逐包热路径、周期性无状态应答/保活、汇总统计**；协议状态与异常判决留在 A53，按事件/批处理唤醒。
11. **v3 的优雅点不是“全塞 NPU”**：是预授权流/策略编译器 + 状态租约/双代 + 批量门铃/Q8 日历 + NPU 自源无状态控制帧 + NPU 侧看门狗，把“逐包 CPU 唤醒”变成“每批/每租约一次服务”。所有新机制都必须有预算、代际、回退和 HIL。

---

## 1. 证据基线与硬约束

| # | 事实 | 数值/结论 | 证据 |
|---|---|---|---|
| E1 | ARM | 4×Cortex-A53，硬条件默认最高 1.35 GHz；`CPU_FREQ_DEFAULT_GOV_PERFORMANCE=y`；1.4 GHz 不作 4 核基线 | `an7581.dtsi:101-156,252-280`；`.config` 601-616 |
| E2 | 时钟/空闲框架 | `CONFIG_NO_HZ_IDLE=y`、`HZ_250=y`、`CONFIG_HOTPLUG_CPU=y`、`CONFIG_TICK_ONESHOT=y`；`NO_HZ_FULL=n`、`CPU_IDLE=n`、`ARM_PSCI_CPUIDLE` 未启用、DTS 无 `cpu-idle-states`；`architecture idle` 只有 `wfi/yield/nop` | `.config` 106-110,458-461,577-616；`arch/arm64/kernel/idle.c:46-72`；`drivers/cpuidle/Kconfig.arm:17-38` |
| E3 | 空闲/内存基线 | `/proc/uptime` 7.5 h 得 99.884% idle-task；按 4×1.35 GHz 折算 `H_total≈6.25M cycles/s`（单核等效 1.56M）；根因是 4 核合计 busy cycles/s，不是 1.56M | `live2_head.txt:3-4`；`xr1710g-npu-refactor-v2.md:139` |
| E4 | NPU | 8×RV32IMAC@800 MHz，M 态裸机，无 MMU/FPU/NEON/加密扩展；每 Hart I/D-cache 8 KiB，D-cache 不监听 DMA | `ClankerNPU/docs/platform.md`；v2 §1.1 |
| E5 | 片上存储 | Buffer SRAM 480 KiB，EAGLE 已用 487,008 B，余 4,512 B；Data SRAM 仅低 32 KiB 独立可用且近满；新状态/大表只能进 DRAM 或复用既有表 | `live2_npu.txt`；`phase2-3-whitepaper-master-spec.md` §1 |
| E6 | NPU 成本 | KITE RX≈1,660 cyc/frame；Eagle AQM≈1,039–1,194 cyc/frame；TX Done≈168 cyc/token；SRAM/栈 load 10、MMIO read 40、uncached DRAM load 73–95、PCIe read 1,460 cyc | `ClankerNPU/docs/platform.md`；v2 §1.1 |
| E7 | 硬件转发 | 双 PPE FOE 共 16K 表项；已知流 L2/L3/NAT 由 PPE FOE 转发；Bridge 8 通道，4-Patch 只写 16-bit 常量，不能读改写；TR-471 已证 NPU 可自源测试帧 | `phase2-3-whitepaper-master-spec.md`；`r2-unexplored.md` A1/B3 |
| E8 | NPU 写 FOE | `hwnat_mail_dispatch`（mailbox callback[5]）支持 funcType=1、funcId=3 API；API 子命令 0/1 把 host 提供的 80 B 表项写到 PPE2/PPE0 entry window（`0x1FB51F20`/`0x1FB50F20`），子命令 2 写 entry value、3 清表；`sram_set_entry()` 逐 32-bit MMIO 复制后 `ppe_tbl_cmd` 轮询 bit31 | `.npu-moonshot-tmp/ClankerNPU/npu_ppe.c:844-1050`；`npu_mbox.c:141` |
| E9 | PPE 老化 | 固件 `ppe_flow_timer_config()`/`ppe1_flow_timer_config()` 配置 PPE 硬件 aging/keepalive 计时器；表满后 PPE 不再把未匹配包交 CPU，因此老化策略是流表容量与正确性的前提 | `npu_ppe.c:495-560` |
| E10 | EIP93 | XR1710G 释放 `crypto@1fb70000`（`inside-secure,safexcel-eip93ies`，GIC_SPI 44）；默认打包 `kmod-crypto-hw-eip93`、`kmod-tls`；内核 `CONFIG_TLS=m`、`TLS_DEVICE=y`、`CRYPTO_DEV_EIP93=m` | `an7581.dtsi:732-738`；`an7581-gemtek_xr1710g-ubi.dts:52-61`；`an7581.mk:127`；`.config` 965-966,4146-4148 |
| E11 | 加密边界 | EIP93 驱动注册 DES/3DES/AES ECB/CBC/CTR/RFC3686 skcipher、MD5/SHA1/224/256 hash/hmac、authenc(hmac(x), cipher(y))；无 gcm/ccm/chacha20poly1305；host descriptor+IRQ 44+tasklet，小请求回退软件；Airoha 以太网驱动无 `tlsdev_ops` | `drivers/crypto/inside-secure/eip93/eip93-main.c:31-63`；`Kconfig`；`net/tls/tls_main.c:99-107`；源码检索 |
| E12 | SOE | 闭源 NPU 对 `0x1FBFA000` 0 次 MMIO；SOE 由 ARM/PPE 侧驱动；已有 Inline IPsec/ESP 的 ARM/PPE 侧 PoC 记录，完整模式与回退需 HIL | `phase0-re-diff-report.md:22`；`r1-landscape.md` G1/G2 |
| E13 | 内核网络/调度配置 | `PREEMPT_LAZY`、`SCHED_AUTOGROUP=n`、`ENERGY_MODEL=n`、`UCLAMP_TASK=n`、`PSI=n`、`SUSPEND=n`、`WQ_POWER_EFFICIENT_DEFAULT=n`；`schedutil/ondemand` 均编入但非默认 | `.config` 135-151,177-234,577-616 |
| E14 | 参考负载基线 | 纯 Linux 软件转发 `c_base` 估算：64B 简单 3,000–6,000；256B/1518B 2,000–5,000；+NAT 4,000–8,000；+nft/ACL/隧道 10,000–20,000 cycles/pkt | `r3b §2.3`（范围均需实测） |

**不可逾越的物理常量**

- 10GbE 含 20 B 前导/IFG：`pps(L)=1.25e9/(L+20)`。L=64/256/1518 → 14.881/4.529/0.813 Mpps。单口 10G 线速逐包周期预算：单 Hart@800 MHz 为 53.8/176.6/984.3 cycles/pkt，8 Hart 合计 430/1,413/7,875 cycles/pkt。NPU 总发射槽只有 6.4 Gcycles/s，A53 集群只有 5.4 Gcycles/s。
- 4-Patch 只能写常量，不能做 TTL 递减/校验和读改写；这决定“纯硬件快路径”只能覆盖已经预计算好的流动作。
- 新增热表不能放 Buffer/Data SRAM；DRAM uncached 访问 73–95 cycles/word 且 Hart D-cache 不监听 DMA。任何“每包多读几行 DRAM”的设计先吃掉 64B 预算。

---

## 2. 可测指标：定义、公式与防混淆

### 2.1 主指标表

| 指标 | 严格定义（单位） | 采集/算法 | 不能偷换的点 |
|---|---|---|---|
| `c_base` | 同一台设备、同一内核/驱动/补丁集、关闭 PPE/HWNAT/flow-offload 后，纯软件路径每成功交付一个包的 ARM 集群边际活跃周期（cycles/pkt） | 固定包长/路径/无丢包，在目标 pps 附近做微扰斜率 `ΔC_active/ΔN_pkts`；或负载−空载差分并扣除控制事件；60 s×3 | 不是理论周期；不同包长/NAT/隧道分开测，范围可能 2,000–20,000；主频为 1.35 GHz，若切 governor 必须重测/标注 |
| `c_dp` | 稳态数据面“可归因于转发该包”的 ARM 周期/包：`(ΔC_active−ΔC_ctl−ΔC_H(load))/ΔN_pkts`，只对已建立且命中快路径的流协整（cycles/pkt） | `perf`/PMU 集群周期、函数/kprobe、tracepoint、2×2/3 因子消融、包数守恒核对 | ZC0 路径的物理真值是 0 条逐包指令；验收用 `c_dp≤0.05` 作为可复现上界（允许批处理在窗口内摊薄），不得把 H_total 藏进 c_dp；不得把 PPE/SOE 的周期记成 NPU |
| `c_total` | 指定负载下全部 ARM 活跃周期/包（cycles/pkt）：`c_total = c_dp + F·c_flow/pps + Λ_ctl·c_ctl/pps + H_total/pps`，其中 H_total 是**4 核合计**活跃 cycles/s | 与 c_dp 同窗采 `/proc/uptime`/perf 集群周期、NIC/NPU 包计数；H_total 用同配置 clean 窗口重测 | 必须用 H_total 而非单核等效；H_total 受内核配置/服务/云调用/调度影响；报告 pps、F、Λ_ctl、governor、配置和频率 |
| `e_pkt` | **整机墙插**每成功交付包能耗 `P_wall/T`（J/pkt，含静态功耗份额）；另记 `e_pkt^cpu = c_dp·E_cycle` 为 CPU 动态部分（J/pkt） | 0.1 W 分辨率功率计，A/B 交错 3×10 min，记录温度；与 pps/包计数同步 | CPU 动态 0 不等于整机 0；10 W/5 Mpps=2 µJ/pkt 的静态底板不因 ZC0 消失；NPU/DRAM 增量必须计入 |
| `W_pkt` | 与数据包因果相关的 ARM idle 退出/唤醒次数除以交付包数（wakeups/pkt）；另报 `W_rate`（wakeups/s）与 `Λ_ctl` | cpuidle/trace `power:cpu_idle`、sched_switch、irq/softirq、NPU mailbox 计数；用同窗口空载扣除定时/控制唤醒 | ZC0 稳态窗口应为 0；控制面批处理可做到 ≤1e-5；不能把“中断次数”直接等同于“唤醒次数” |
| `λ_IRQ` | GIC 上 ARM 收到中断次数/time；必须拆 `λ_IRQ,dp`（由测试数据包诱导）与 `λ_IRQ,sys`（timer/beacon/管理/其他） | `/proc/interrupts`、perf irq tracepoints、按源分组；与 pps 做斜率测试 | 数据面 `λ_IRQ,dp=0/s` 是 ZC0 验收；整机 `λ_IRQ,sys≤100/s` 不可预先承诺（HZ=250、tick/健康检查/beacon 会贡献） |
| `idle` | 同时报：`I_task`＝CPU idle-task 时间占比（`/proc/uptime` 或 idle 计数）；`I_lp`＝真正进入 cpuidle/PSCI 低功耗态的驻留占比（**启用 CPU_IDLE 后才有**）；`I_cluster`＝4 核同时空闲/低功耗占比 | `/proc/uptime`、cpuidle sysfs/trace；墙插功率；按观测窗口排除 boot/诊断/服务窗口 | 当前配置 `CPU_IDLE=n`，只能证 `I_task`，不能证 `I_lp`；99.884% 不代表 cluster power-down；WFI 也非深度低功耗 |
| `U_npu` | 每 Hart 的**有用服务周期**占 800 MHz×T 的比例：`U_npu,i=C_service,i/(f_npu T)`；集群 `U_npu=Σ_i C_service,i/(8 f_npu T)`；瓶颈 `U_deadline=max_i U_npu,i` | 用 `mcycle` 在服务入口/出口打点或 NDBG 计数，剔除轮询 idle 循环；按 Hart/服务统计；周期性服务用 `Σ WCET/period` + 逐包需求 | 不能把 `mcycle/max` 直接当利用率（忙等固件会让它恒为 100%）；SOE/EIP93/PPE 周期不计入 U_npu；`U_deadline>1` 即该 Hart 不可行 |
| `d_ctl` | 控制面 CPU 占空比：`T_ctl_active/T`；同时报事件速率 `Λ_ctl`、单事件 `c_ctl`、批大小和平均唤醒间隔 | sched_switch/自定义 trace、服务队列深度、租约/批计数 | 是 ZC1 的核心；NPU 自源无状态控制帧会把它降到只处理状态变化/异常/租约，但不会变成 0 |

### 2.2 双口径公式与算例

**数据面倍率**：`R_dp=c_base/c_dp`。取 `c_dp≤0.05`：`c_base=5,000→1e5×`，`10,000→2e5×`，`20,000→4e5×`；`c_base=3,000→6e4×`（不达标），`2,000→4e4×`。ZC0 物理上可以是 0，但工程验收用 `≤0.05` 表示“在指定批处理/测量窗内不可分辨”，不宣称无限大。

**批处理摊销**：若每批 `N_p` 包消耗 `C_batch` 个不可避免的 ARM 周期，则 `c_dp≈C_batch/N_p`。要 `c_dp≤0.05`：
- `C_batch=1,000` → `N_p≥20,000` 包（1 Mpps 下 20 ms，5 Mpps 下 4 ms）；
- `C_batch=5,000` → `N_p≥100,000` 包（5 Mpps 下 20 ms）；
- 例：5 Mpps、100 ms 窗口 `N_p=500,000`，`C_batch=5,000` → `c_dp=0.01 cycles/pkt`，满足 1e5× 分母条件；但 5,000 cycles/100 ms 仍会计入 `c_total` 和 `W_pkt`。这就是 ZC0 与“每包零指令”的关系：**逐包 0 次触碰，批级对账可以存在**。

**总口径**（H_total 取实测 6.25M cycles/s、c_dp=0.05、F=0）：

| pps | H_total/pps | c_total | R(5,000) | R(20,000) |
|---:|---:|---:|---:|---:|
| 1 M | 6.25 | 6.30 | 794× | 3,175× |
| 5 M | 1.25 | 1.30 | 3,846× | 15,385× |
| 14.881 M（64B 线速） | 0.420 | 0.47 | 10,638× | 42,553× |

**总口径 1e5× 的必要条件**：`H_total ≤ (c_base/1e5 − c_dp)·pps`（忽略 F 项时）。若 `c_dp=0.05`、`c_base=5,000`，右边为 0，实测 6.25M 永不满足；即使 `c_base=20,000`，5 Mpps 需要 `H_total≤0.75M`、14.88 Mpps 需要 `≤2.232M`，均低于实测 6.25M。故 `c_total` 只能报 1e3–1e4× 级，或等 H_total 被 Linux/调度改造重新实测后再算。

**总口径门槛反推**：若要 5 Mpps 时 `c_total≤0.5`、`c_dp=0.05`、F=0，需要 `H_total≤2.25M cycles/s`（约 0.0417% 集群忙碌，`I_task≥99.958%`）；实测 6.25M 下不可能。r3/r3b 的“5 Mpps 下 c_total≤0.5”在 v3 撤回，改为报告实测 `c_total` 与联合条件。

**能量算例**：取 `c_base=5,000`、`E_cycle=0.05–0.20 nJ`，CPU 动态基线 0.25–1.0 µJ/pkt；`c_dp=0.05` 时 CPU 动态 2.5–10 nJ/pkt，比值 1e5×（理想恒 E_cycle）。但若整机 10 W、1 Mpps，`e_pkt=10 µJ/pkt`，CPU 动态只占 2.5%–10%；即使全部移除且 NPU 不增耗，整机也只能改善这个比例，不是 1e5×。按 r3b 估算，A53 4 核@1.35 GHz 动态约 0.35–0.70 W，NPU 增量 0.1–0.3 W，DDR 自刷新 0.02–0.15 W；同吞吐净节省约 −0.5%–−4%（最坏 +0.3%，均【估算】+【待实测】）。

**NPU 容量算例**：`U_npu,i=pps·c_i/f_npu`。1 Mpps×100 cycles/pkt=100M cycles/s=单 Hart 12.5%（集群 1.56%）；64B 线速 14.88 Mpps×80 cycles/pkt=1.19G cycles/s=1.49 个 Hart（150 cycles/pkt 则 2.79 Hart）。因此在固定 Hart 绑定下，**64B 线速的全特性 ACL/L4S 会先把单个 Hart5/2 打满**，不能因为“8 核总预算 430 cycles/pkt”就宣称可行。

### 2.3 CPU 零消耗的四种口径

| 口径 | 定义 | 可达性 | 成立条件/证据 |
|---|---|---|---|
| **ZC0 数据面** | 稳态已建流逐包：0 ARM 指令、0 ARM 唤醒、0 数据面 IRQ、0 skb 分配；`c_dp≤0.05` 作为可测上界 | 可承诺（限定域） | PPE FOE 命中；必要状态在 NPU 固定服务内；无逐包 mailbox；包数守恒、消融和 trace 证明；Wi-Fi 路径 CPU 0 但 NPU 有周期 |
| **ZC1 控制面按需** | 控制面只在事件/批/租约到期时唤醒；每事件有界、可批量；`d_ctl` 与 `Λ_ctl` 可测 | 可工程设计，非 0 | 批量门铃+Q8 事件聚合+租约；NPU 自源无状态应答/保活减少固定唤醒；异常仍立即唤醒；`c_total`/`W_pkt` 计入 |
| **ZC2 clean-idle** | clean 档（无云网关/RAG/LLM/容器/全量抓包）下，`I_task≥99.8%`、数据面唤醒 0、控制事件受限；启用 CPU_IDLE/PSCI 后进一步要求 `I_lp` 与墙插功耗 A/B 证明 | 部分可承诺；低功耗部分必须先改内核 | 当前只可证 `I_task≈99.884%`；`CPU_IDLE=n`、默认 performance，缺少深度空闲证据；还需租约/对账窗口；不能把 idle-task 当作 cluster power-down |
| **绝对零** | ARM 指令=0、CPU 功耗=0、整机功耗=0 | 不可达 | CPU0 不能离线；Linux 定时器/RCU/管理/SSH/OTA/云网关/AI/故障恢复；WFI 和静态漏电；beacon 与 PHY 静态功耗。ZC0/ZC2 只约束指定窗口和路径 |

### 2.4 测量流程（最小可复现步骤）

1. **锁定配置**：固定内核/DTB/固件/驱动、包长、pps、F、governor、在线核数与 `scaling_cur_freq`；记录 `.config` 摘要和固件版本；目标窗口内无 OTA/日志轮转/云调用。
2. **测基线**：关闭 PPE FOE/HWNAT/flow-offload，按路径分别以 64B/256B/1518B 做 pps 微扰（±5%），保证 0 丢包；在目标 pps 附近用 `perf stat -a -e cycles,instructions,cpu-clock,context-switches -- sleep 60` 与 NIC/NPU/PPE 计数同窗采样 3 次，取斜率中位数和 95% 区间。
3. **测 H_total**：在同一配置的空载/clean 窗口读取 `/proc/uptime`；若在线核数为 `N_on` 且频率为 `f`，时间口径近似 `H_total≈(1−I_task)·N_on·f`；本报告历史窗口 `I_task=0.998843`、4 核@1.35 GHz → 6.25M cycles/s。该式只在各核频率一致、窗口足够长时可用于核对；最终以 perf 集群周期和 `cpufreq` 统计为准。
4. **测 c_dp**：在开启目标架构的同一窗口做 slop：`c_dp=[ΔC_active_cluster−ΔC_H−ΔC_ctl]/ΔN_pkts`；其中 ΔC_ctl 用事件/服务日志和隔离的批处理微基准标定；若无法分离，则将全部未解释周期计入 `c_total`，不得计入 c_dp 后宣称 1e5×。
5. **测唤醒与 IRQ**：`/proc/interrupts` 按源分组；用 `irq:softirq_entry`、`sched:sched_switch`、`power:cpu_idle`（若启用 CPU_IDLE）和 NPU NDBG mailbox/Q8 计数对齐；对 pps 做 0.5×/1×/2× 三档斜率，数据面唤醒与 IRQ 应为 0 斜率。
6. **测 U_npu**：在 Hart 服务循环入口/出口读 `mcycle`（或 NDBG 计数），从总周期中扣除轮询 idle/等待；按 Hart 和服务上报 `U_npu,i` 与 `U_deadline`；同时核对 NDBG traps、mails、时间戳与固件 telemetry。
7. **测功耗**：墙插功率计 0.1 W 分辨率，A/B 交替 3×10 min，温度记录；同吞吐比较；CPU 动态、NPU 增量、DDR 自刷新分开估算；深度 idle 需另做 CPU_IDLE/PSCI 驻留与功率 A/B。

**最小日志表字段**：`run_id、profile、pkt_len、pps、F、flows、c_base、c_dp、c_total、H_total、Λ_ctl、W_pkt、λ_IRQ,dp、λ_IRQ,sys、I_task、I_lp、U_npu、P_wall、T、drop、config_hash`。任何倍率必须能回放到同一行与同一原始计数。

### 2.5 CPU 唤醒源清单与控制面占空比

| 唤醒源 | 当前/默认路径 | 目标处置 | 对 ZC0/ZC1/ZC2 的影响 |
|---|---|---|---|
| `HZ=250` timer tick、RCU、workqueue housekeeping | Linux 4 核；`NO_HZ_IDLE=y` | 无数据面时归 idle；可选 `NO_HZ_FULL`+RCU offload；计入 H_total，不计入 ZC0 | ZC2 只能压低/报告 `λ_IRQ,sys`；不能宣称归零；改 NO_HZ_FULL 需隔离/亲和性验证 |
| PPE FOE miss、异常、分片、慢路径 | ARM 慢路径/软中断 | 首包/异常批送 A53；已建流不触发；NPU 可 P1 处理预授权流 | ZC0 窗口要求 miss/异常=0；c_total 中计 `c_dp`、F、Λ_ctl |
| 每包 mailbox/Q8 通知 | 旧设计逐事件/逐命令 | 批量门铃、Q8 合并、urgent 单独；删除 ISR 忙等 | 直接决定 W_pkt 是否随 pps 线性；ZC1 核心 |
| Wi-Fi beacon/scan/EAPOL/assoc/roaming、MLO | A53 hostapd/mt76 | 状态机/管理帧留 A53；NPU 只观测/提示；事件驱动唤醒 | 管理事件不能迁 NPU；ZC1 计入 Λ_ctl；不能为 ZC2 关闭 beacon/管理 |
| eMLSR/BA 停滞、队列水位 | NPU Hart0/2 巡检+W3/Q8 | NPU 观测/合并事件；重路由执行仍在 A53/mt76 | 只降低每事件唤醒；执行仍唤醒 A53，属于 ZC1 |
| LLDP、CFM/CCM、L2 keepalive 周期发送 | 当前 A53 定时器/发包 | P1/P2 NPU 自源签名模板，周期发送不唤醒 A53；配置变更/链路事件由 A53 下发/失效 | 去掉固定周期唤醒；每帧仍有 NPU 60–300 cycles【估算】；计入 U_npu，不计入 CPU |
| ARP/NS 请求应答、网关 ICMP echo | A53 邻居/网络栈 | 仅网关自有 IP、已知邻居、固定模板、限速可 P2；未知/DAD/错误/变量包 100% 回 A53 | 降低请求-应答唤醒；不能降低未知邻居/DAD/协议错误唤醒；需防放大/伪造 |
| BFD control、路由协议、DHCP/DNS 请求 | A53 | 协议状态机/租约/缓存留 A53；仅固定 echo/keepalive 可 P2 试 | 周期/请求唤醒仍在；属于控制面硬项，不迁 NPU |
| 日志、SSH、OTA、遥测上报、云 AI/RAG/LLM | A53 + 存储/网络 | 只按需/批处理/服务窗口；Clean 档关闭；Service 档 CPU 隔离核单独计量 | 使其不进入 ZC0/ZC2 窗口；活跃时如实报告 c_total/d_ctl 下降，不掩盖 |
| 租约续期、A/B 代际对账、看门狗 | A53/NPU W3 | 低频批处理；租约预算化；到期降级 | ZC1 允许的低频唤醒；不可用“永久租约”替代，否则 split-brain 风险 |

**占空比账本**：控制面周期成本近似 `C_ctl = Λ_keepalive·c_keepalive + Λ_protocol·c_protocol + Λ_exception·c_exception + Λ_lease·c_lease`（cycles/s）；`d_ctl` 可用服务核活跃时间/窗口或上述周期折算到单核/集群占空比。自源帧只去掉 `Λ_keepalive`（以及部分 ARP/NS/echo 的固定应答），**不会把 d_ctl 变成 0**。注意：30 s 一次的 LLDP 即使每次 10,000 cycles 也只有约 333 cycles/s，对 6.25M 的 H_total 几乎不可见；它的主要收益是减少唤醒次数/唤醒延迟/长稳抖动，而不是把 `I_task` 从 99.884% 推到 99.99%。不要用 LLDP 来凑 1e5× 或 idle 百分点。

---

## 3. CPU 功能迁移矩阵

判定原则：**PPE 能 0-CPU 做的不进 NPU；NPU 只在逐包进入 host、能省拷贝/描述符往返或需要芯片私有状态时做；A53 保留控制状态机/大表/加密/存储/协议完整性。**

### 3.1 数据面与热路径

| ID | 功能（CPU 现状） | 目标归属 | 稳态 ARM cyc/pkt | 资源/预算 | 可行性、边界与回退 |
|---|---|---|---:|---|---|
| M01 | 已知流 L2 桥接/L3 路由/NAT/HWNAT | **PPE FOE + QDMA** | 0 | 双 PPE 共 16K 表项；NPU 不参与 | 【已核实】硬件快路径；仅首包/未命中上送；回退 A53 慢路径，不能承诺所有流型都可 FOE |
| M02 | 已知流 PPPoE/VLAN/QinQ/外层改写 | **PPE FOE + Bridge 4-Patch** | 0 | 常量 Patch/既有模板；不新增 SRAM | 【已核实】4-Patch 只写常量；复杂/可变改写回退 Hart5/7 或 A53 |
| M03 | 已建流隧道 VXLAN/GRE/Geneve/6rd/MAP-T/DS-Lite | PPE+Bridge 模板优先；复杂头 NPU Hart5/7 | 0（硬件）；NPU 慢路径约 100–300【估算】 | 既有 type140（7.5 KiB，32 模板+96 流）；扩容只能 DRAM | 4-Patch 不能做读改写/校验和增量；封装/MTU/分片异常回退 A53 |
| M04 | 新流首包、FOE miss、策略判定与建流 | **A53 慢路径**；NPU 写 FOE 仅 P1/P2 | 逐流 `c_flow≈20,000`【估算】，摊薄 `F·c_flow/pps` | conntrack/策略/FOE 表项；无新 SRAM | NPU 已能写 host 提供的 80 B 表项，但**哈希/学习/老化/策略仍由 host 驱动**；回退软件建流 |
| M04b | NPU 自主生成并提交 FOE 表项（高 churn 扩展） | NPU（P1 预授权流；P2 宽域） | 稳态 0；NPU 侧 `c_flow_npu≈2,000–3,000`【估算】/流 | NPU Hart 弹性片+DRAM 表项；PPE 16K 容量 | 需要 host 预授权+代际+conntrack/FOE 双写协议；未证前只做 shadow+host 校验；回退 M04 |
| M05 | IPv4/IPv6 分片/重组（Ch3） | **NPU Hart5 慢路径**+DRAM 多槽 | 200–400/分片包【估算】 | 当前每通道 1 v4+1 v6 槽；多流槽/DRAM 表待 P2；SRAM 无空间 | E4 Ch3 黑洞必须先修；不可线速；槽满/超时回退 A53 |
| M06 | ACL/DIRECT/SYN-cookie/精确匹配 | PPE 硬件优先；否则 NPU Hart5 FastTable | 0（PPE）；80–150【估算】 | FastTable 16 KiB/768 条（16 B/条）；Data SRAM 无余额 | PPE 硬件 ACL 能力待 HIL；64B 线速仅 ACL 就需 1.5–2.8 Hart，不能承诺；回退 PPE 默认策略/A53 |
| M07 | 队列/QoS/STA-QLimit/AQM/L4S/ECN | NPU Hart2/H5 局部状态机 + 硬件队列 | L4S/ECN 60–100【估算】；Eagle TX+AQM 全帧 1,039–1,194【实测/同族】 | type41 AQM 24 KiB（1,024 STA×12 B）+队列 credit | AN7583 AQM PoC；64B 全特性不可行；拥塞/credit 不足回退不标记/硬件默认队列 |
| M08 | Wi-Fi RX/TX/BA/TX Done/refill | NPU Hart1/2/3/4（既定 S0） | 0（CPU） | 固定 Hart；KITE RX≈1,660/frame、TX+AQM≈1,039–1,194/frame、TX Done≈168/token | 已是 NPU 工作，不是 CPU 迁移；S0 不得被新功能/AI 抢占；不可 BYPASS |
| M09 | IPsec/ESP 已建 SA | **PPE + SOE**（ARM/PPE 管理） | 0（SOE 周期单列，不计 NPU/ARM） | SA/SPI/策略与 SOE 队列；NPU 不直驱 SOE | 【强证据/待 HIL】inline ESP 路径存在（992-44/PR #465 等）；仅覆盖支持模式；IKE/rekey/异常回退 A53 XFRM+软件/EIP93 |
| M10 | EIP93 内核 crypto 原语（AES-CBC/CTR、DES/3DES、HMAC、authenc） | **A53 内核 crypto API 驱动 EIP93** | 非 0（每请求仍有 CPU descriptor/IRQ/tasklet 成本） | 0x1fb70000、GIC_SPI 44、descriptor ring；小块 SW 回退 | 【已核实】驱动/算法支持；不能做 GCM/CCM/ChaCha，不是 inline packet offload；回退 A53 软件，不能声称 ZC0 |
| M11 | TLS 1.3/QUIC 用户态、kTLS | **A53（NEON/软件）** | O(record payload)；非 0 | `kmod-tls`；无 NPU；NIC 无 `tlsdev_ops` | 【已核实】kTLS 需 `gcm(aes)/ccm(aes)/chacha` 等 AEAD，EIP93 无对应 AEAD、无 NIC TLS offload；回退纯软件；QAT 等不存在 |
| M12 | WireGuard/ChaCha20-Poly1305 | **A53 NEON** | O(payload)；非 0 | `kmod-crypto-chacha20poly1305`；无专用 HW | NPU 无加密指令；EIP93 无 ChaCha；保留 A53 |
| M13 | IKE/SA/策略协商、NAT-T/重协商 | A53 控制面；数据面 SOE | 非稳态逐包 | 控制协议/证书/大对象 | 需要完整协议状态机与加密控制；不能迁 NPU；在飞包不受重协商影响 |
| M14 | 周期性无状态控制应答/保活（LLDP、CFM/OAM TX、固定模板 ARP/NS、受控 ICMP echo、L2 keepalive） | **NPU 自源帧（P1/P2，白名单模板+generation）**；状态/异常 A53 | 0（CPU）；NPU 60–300 cyc/frame【估算】 | TR-471/Ch6+模板段；1–2 KiB 模板；需生产 type=0 语义 HIL | 目前仅测试路径被证明；变量校验和/ICMP 错误/NDP DAD/未知邻居/协议状态都必须回退 A53；不替代 hostapd/路由协议（详见 §3.5） |
| M15 | BFD control、BFD echo 快速反射、Ethernet OAM 缺陷检测 | **A53 协议状态**；仅固定模板 echo/CCM TX 可 P2 试 NPU | 状态/异常事件驱动；稳态可 0 | 小模板；NPU 无协议定时状态机 | BFD 会话协商/超时/状态机必须 A53；NPU 仅限公开白名单、限速反射；不支持就回退 A53 |

### 3.2 控制面、协议与系统服务

| ID | 功能（CPU 现状） | 目标归属 | 稳态 ARM cyc/pkt | 资源/预算与可行性 | 回退 |
|---|---|---|---:|---|---|
| M16 | Wi-Fi 管理（beacon/scan/auth/EAPOL/assoc/roaming/MLO 状态机） | **A53 hostapd/mt76** | N/A（管理事件） | 802.11 状态机、定时器、MMU、文件/配置；NPU 无 MMU/大内存，不能替代 | hostapd/mt76；NPU 仅可观测 |
| M17 | eMLSR 观测、BA 停滞/水位、重路由建议 | NPU Hart0/2 观测+W3/Q8 事件；**A53/mt76 执行** | 每事件，非逐包 | W3 50 ms 巡检/eMLSR 表已有 PoC；在飞包不改路由；无直接 netdev 配置证据 | 无 observer/关闭 eMLSR 提示，回退 A53 采集 |
| M18 | 路由协议 BGP/OSPF/Babel/VRRP/BFD 会话 | **A53** | N/A | 动态对象、进程/MMU/文件/大内存；NPU 不具备 | A53；仅周期性 probe 可 P2 由 NPU 自源（不改协议状态） |
| M19 | DHCPv4/v6 服务与 DNS resolver/cache | **A53**（dnsmasq/odhcpd） | N/A；每请求 CPU | 租约/缓存/日志/文件；NPU 只能按端口/头过滤、限速、镜像 | A53；不可把 DNS 解析/租约表塞 NPU |
| M20 | conntrack/ALG/NAT 状态同步、期望表 | **A53 为权威**；FOE 只执行已建流 | 稳态 0；控制/异常非 0 | ALG（SIP/FTP/PPTP 等）深度解析；NPU 无完整 conntrack/ALG；NPU 可做 P1/P2 流安装代理但需双写协议 | 软件 conntrack；FOE 不一致时隔离/删除条目 |
| M21 | 文件系统、Overlay、OTA、SSH、ubus/netifd、日志守护 | **A53** | N/A | MMU、页缓存、存储、TLS、进程模型；NPU 不能访问文件系统/OTA | A53；NPU 只做健康/看门狗，不写 flash |
| M22 | 全量遥测、TR-471、日志归档、远程上报 | NPU Hart6 做计数/直方图/采样环；**A53 格式化/存储/加密上报** | 0（逐包 CPU）；NPU 5–15 cyc/pkt【估算】 | 16 lane×64×16 B 既有遥测；TLM_RING/抽样环在 DRAM；日志/SSH 留 A53 | 环满 drop-oldest+计数；A53 慢路径补采；不做全量包日志 |
| M23 | 全量抓包、DPI/IPS/L7 分析 | NPU 采样/过滤→DRAM；**A53 分析/存储** | 采样 O(1)/N；全量不可行 | 2 GB 不能长期存 10Gbps；256 MiB 全量约 0.2 s；NPU 无 L7 规则引擎 | 降低采样率/减少特征；回退 A53 软件采样；丢包计数可见 |
| M24 | 本地 AI：微型早检/分类（≤32 KiB、≤100K MAC） | **NPU Hart6 弹性片 + 1 MiB A/B Arena** | 事件驱动；非逐包 | RV32IMAC 无 FPU/NEON；0.1–0.23 GMAC/s/Hart【估算】；Hart6 默认≤10%，S0/S1 可抢占；输出需 verifier | 默认关闭；失败/超预算回退 A53 或禁用；仅建议/有界微调 |
| M25 | 本地 AI：embedding/RAG/1B LLM | **A53（NEON+2 GB）或云端；仅服务窗口** | N/A；1B Q4 约 3–4 tok/s、100 token≈135–180G cycles【估算】 | 320 MiB 索引/850 MiB 模型；与 clean 档冲突；不能放 1 MiB Arena | 关闭/夜间或 CPU3 服务窗口，排除出 ZC2 口径 |
| M26 | 云端 AI 网关（TLS/JSON/编排/审计） | **A53 网关 + 云端**；NPU 仅数据面预筛 | N/A；0.1–0.3 s/次≈135–405M cycles【估算】 | 网关 RSS≈80 MiB；TLS/JSON/权限在 A53；每次调用必唤醒 CPU | 批处理/限速/显式关闭；默认 Tier 0 无云 |
| M27 | 策略/模型编译、A/B 更新、审计 | **A53 离线/按需**；产物经签名/代际下发 | N/A | 编译工具链、文件/证书/大内存；NPU 只执行静态验证后的制品 | 编译失败/超预算回退旧代；绝不跳过验证 |
| M28 | 看门狗、自愈、故障注入 | NPU Hart0/W3 监控；Hart6 BYPASS；**host WDT 全簇恢复兜底** | N/A 周期任务 | W3 50 ms；Hart6 是唯一 BYPASS；关键 Hart stall 需 host WDT（约 400 ms 断流）；单 Hart 复位 P2 未证 | 主机 WDT 整簇 reload；单 Hart 恢复仅实验；不能宣称永远在线 |
| M29 | 调试 NDBG、生产写窗口、UART/寄存器访问 | A53 控制+发布版收窄；NPU 只读/受限写 | N/A | NDBG 4 KiB；当前任意 32-bit 写是攻击面；需白名单+长度/代际/CRC | 生产关闭 NDBG 任意写；故障时 host reload |

### 3.3 EIP93 / SOE / kTLS 专项结论（不计入 NPU）

- **EIP93 是什么**【已核实】：`inside-secure,safexcel-eip93ies` 加密原语引擎，驱动注册 skcipher（DES/3DES/AES ECB/CBC/CTR/RFC3686）、ahash/hmac（MD5/SHA1/SHA224/SHA256）和 `authenc(hmac(x), cipher(y))`；由 A53 构造 crypto 请求/描述符并处理 GIC_SPI 44/tasklet，支持异步 crypto API。驱动明确没有 `gcm/ccm/chacha20poly1305`，并配置通用 256 B、AES-128 512 B 的小请求软件回退。
- **kTLS**：内核 `CONFIG_TLS=m`、`TLS_DEVICE=y`、设备包含 `kmod-tls`；kTLS 的 cipher table 只找 `gcm(aes)`、`ccm(aes)`、`rfc7539(chacha20,poly1305)` 等 AEAD。EIP93 不注册这些 AEAD；Airoha 以太网驱动没有 `tlsdev_ops`/`NETIF_F_HW_TLS`。因此**当前树没有 kTLS 硬件卸载**；最多存在“通用 GCM 模板经 ctr(aes) 子算法间接借用 EIP93”的实验性可能（受异步、小块回退、GHASH 仍在 CPU 限制），需 HIL 实测 `/proc/crypto` 与栈路径，不能写成 kTLS offload。
- **IPsec**：EIP93 可在 A53 内核 XFRM 的软件 ESP 路径中加速匹配的 `authenc` 算法，减少 A53 crypto cycles，但 CPU 仍逐包走协议栈/请求/完成路径，**不是 ZC0**；若 SA 走 PPE+SOE inline ESP，才可能实现已建 SA 的逐包 0 ARM，SOE 周期另记。IKE/SA/策略/重协商、NAT-T、不支持的 cipher/模式、分片、异常仍回退 A53。
- **贡献评估**：EIP93 对 CPU 零消耗目标的贡献是“降低 A53 的 crypto 原语周期/可能提升控制面或软件 IPsec 吞吐”，量级需 HIL；对 ZC0/1e5× 没有直接贡献。SOE 对 IPsec 已建 SA 可贡献逐包 CPU=0，但收益属于 PPE+SOE，验收必须单独做 SOE 开/关对照；kTLS/用户态 TLS/QUIC/WG 在现树仍由 A53 承担。
- **不能写的口径**：把 kmod-tls+kmod-crypto-hw-eip93 当作 kTLS 已硬件加速；把 EIP93 当 NPU；把 SOE 的 0-CPU 归功 NPU；把 EIP93 的 crypto 加速算作 ZC0。

### 3.4 NPU 写 FOE 与高 churn（P1/P2）

- **已有能力**【已核实】：host 把 80 B 表项放 DRAM，经 mailbox HWNAT API（funcId=3）触发 NPU `hwnat_mail_dispatch()`→`hwnat_set_wait_api()`；子命令 0/1 通过 `sram_set_entry()` 写 `0x1FB51F20`/`0x1FB50F20`（20 次 32-bit MMIO），再写 `0x1FB50F1C`/`0x1FB51F1C` 的 cmd 并最多轮询 10 次 bit31。固件还配置 PPE 硬件 aging/keepalive 计时器。缺口不是“能不能写窗口”，而是**谁生成 80 B 表项、如何与 conntrack/策略/老化一致、谁对冲突和回滚负责**。
- **P1（预授权流，建议）**：策略编译器把允许卸载的五元组/通配类、NAT/隧道模板、队列/计数动作、最大速率编成带 generation 的 policy artifact；host 安装预授权规则与 conntrack 预留 ID 范围。NPU 在慢路径对新流生成 80 B 表项（从预验证模板填充，不在数据面解析任意 L7），先写 DRAM 待提交区与流日志，再由固件新增的本地入口复用 `sram_set_entry()`/HWNAT 写窗口逻辑写入空闲/被许可 FOE 槽（不依赖 host 逐流 mailbox 触发）；host 每批对账一次（非每流唤醒）。未授权、冲突、表满、policy generation 过期 → 回退 A53 慢路径或先排队。
- **P2（自治流安装）**：NPU 根据已验证的流分类/老化/容量策略自主替换/老化 FOE 条目，批量同步 conntrack 摘要与审计；任一代际不一致、双写失败、表项异常或 host 恢复后对账失败，立即隔离新条目并退回 P1/A53。绝不能无声“双写”：FOE 先命中、conntrack 未建会造成统计/策略/ALG 缺失；需要以 host conntrack 为权威的租约+epoch+回滚协议，或将纯转发类流明确声明为“无 conntrack 托管”并纳入独立审计。
- **收益边界**：若 NPU `c_flow≈2,000–3,000 cycles/flow`（【估算】），F=1,000 flows/s 时 NPU 只增 2–3M cycles/s（单 Hart 0.25%–0.375%，集群 0.03%–0.05%），可把 5Mpps 下 ARM 建流项从 `4.0` 降到 0、`c_total` 从约 5.30 降到 1.30（倍率约 943×→3,846×）；F=10,000 时从 41.3 降到 1.30（121×→3,846×）。这说明它能把**高 churn 的总 CPU 成本显著降低**，但受 H_total 和 NPU 处理能力约束，**不会把 c_total 变成 1e5×**；短流（包数少）反而由 NPU 每流 2–3k 周期主导，需要准入/限流。
- **工程前提**：80 B 条目生成/容量校验、PPE 表满/冲突策略、aging 与 conntrack 的租约对账、NPU 写窗口的互斥与 10 次轮询超时处理、generation/CRC、失败隔离、HIL 下与 2×2×SOE 消融。未过 HIL 前只能算 P1 研究，不写 Tier 0。

**P1 双写一致性协议（无每流 CPU 唤醒版本）**

1. **预授权**：A53 在配置提交时下发 `gen/lease`、允许的流类、NAT/队列/计数动作、conntrack 保留范围与最大速率；编译期已检查容量/冲突规则。
2. **NPU 生成**：NPU 仅对命中预授权类的首包生成 80 B 条目，先在不可达 shadow 表校验 key/模板/容量；不在数据面解析 L7 或修改 host 未授权字段。
3. **提交**：校验通过后通过 HWNAT API 写 FOE；同步记录 `journal(seq,gen,key,entry_digest,conntrack_id,lease)` 到 DRAM 环，不逐流敲 ARM 门铃。
4. **批对账**：A53 按批/tick 消费 journal，校验 gen/摘要/限额后更新或确认 conntrack 影子；发现冲突、重复 key、过期 gen、表满或摘要不符，立即请求撤销并隔离条目。
5. **失败回滚**：FOE 写入失败/超时，走 A53 慢路径；host 对账失败，P1 切回“host 构造表项+NPU 写”的兼容模式；禁止覆盖在用条目或把未知流放进快速路径。
6. **租约/老化**：条目带租约；FOE 硬件 aging 与 host 租约到期一致；续租/退出由批处理处理；host 不可用超过租约时停止新增，仅保留已知流，恢复后先对账再续租。

### 3.5 无状态控制面应答/保活：哪些可迁、哪些必须留 CPU

| 候选 | NPU 可做（P1/P2 白名单模板） | 必须留 A53/不可迁 | 结论 |
|---|---|---|---|
| LLDP | 主机在配置变更时下发完整 LLDPDU 模板+generation；NPU 按接口/定时器发送、限速、计数器；链路 down 时由 host/事件失效模板 | TLV 语义、邻居数据库、拓扑/端口状态、配置变更、异常/超长 TLV | **优先 P1**：固定周期发送可去 CPU 唤醒；收发状态仍 A53 |
| CFM/OAM（802.1ag/Y.1731） | 仅固定格式 CCM/CCM-like 周期帧、L2 keepalive、受控 loopback 反射（若校验和/序号的模板更新在预算内）；按 MA/端口模板发送 | 缺陷检测/告警、MPLS/ETH OAM 状态机、TLV 解析、loopback 发起、互操作和异常帧 | **P2**：先做 TX 周期帧/简单 L2 keepalive；完整 CFM 留 A53 |
| ARP/NS | 仅网关自有 IP/MAC、已知邻居的固定应答模板；目标 IP/端口/VLAN 白名单校验；按 generation 失效；限速防反射；未知目标/异常送 A53 | 邻居发现/缓存、DAD、代理 ARP/ND、VLAN/VRF、端口移动、未知邻居/错误、安全速率策略 | **P2**：窄场景可减少 ARP/NS 唤醒；不能替代内核邻居子系统 |
| ICMP echo（网关地址） | 固定长度/无选项的 echo reply 模板；校验和更新若在 NPU 周期预算内，可软件计算；限速并优先丢攻击流量；未知/错误包送 A53 | ICMP 错误（TTL/分片/不可达）、timestamp、frag、payload 变化、路径 MTU、诊断策略 | **P2**：不能做通用 ping 反射器；高 pps 洪泛必须限速/丢给主机策略 |
| BFD echo / L2 keepalive | 固定模板、限速的 echo 回送/周期保活，仅供已授权邻居 | BFD control 会话协商/状态机/定时器/检测时间；L2 keepalive 协议状态与故障判决 | **P2 实验**：辅助去唤醒，不能替代 BFD control |
| ICMPv6 Router/ND 控制、MLD/IGMP、DHCP、DNS、路由协议、EAPOL/assoc/beacon 管理 | 无可承诺的 NPU 状态机；仅数据面过滤/镜像/计数 | 全部协议状态、组播成员、租约/缓存、密钥/关联、定时器 | **保留 A53**；最多由 PPE/NPU 做无状态过滤和采样 |
| 任意“反射”包（未知模板/变量载荷/校验和读改写/分片/加密） | 不做；送 A53 或按策略丢弃 | 全部 | 不得为了降唤醒引入放大/反射或伪造风险；白名单必须签名并有 generation+速率上限 |

**自源帧现状与门槛**【已核实/待实测】：TR-471 只能证明 NPU 能自造测试帧；生产转发使用的 `type=0` 帧语义、PPE 出口行为、与 Link/PHY 状态同步、模板段 `SEG_TYPE(5)` 与负载段组合尚未 HIL。因此先做 P1 LLDP/固定保活，再以灰度开关做 P2 ARP/NS/ICMP echo；所有模板经 host 生成、签名、代际化，NPU 不得从帧内容自由反射（否则会被利用为放大器/欺骗器）。收益体现在 `Λ_ctl`、`d_ctl`、`W_pkt`、`c_total` 与 ZC2 的 `I_task/I_lp`，不是 c_dp。

### 3.6 加密/协议功能贡献账本

| 功能 | 实际执行者 | 已建流逐包 ARM 周期 | 对 ZC0/1e5×的贡献 | 证据与边界 |
|---|---|---:|---|---|
| 已知流 L2/L3/NAT/隧道外层 | PPE FOE+Bridge 4-Patch | 0 | 直接贡献 ZC0 的 0 数据面 | FOE 命中、无异常；NPU 不抢功 |
| IPsec/ESP 已建 SA | PPE+SOE（ARM/PPE 配置） | 0（SOE 单独计） | 可为 IPsec 数据面贡献逐包 CPU=0 | Inline ESP 支持范围待 HIL；IKE/SA/重协商 A53；不记 NPU/EIP93 |
| ESP 软件慢路径/不支持模式 | A53 XFRM + 软件 crypto 或 EIP93 | 非 0（协议+请求+完成） | 不贡献 ZC0；可能降低部分 crypto cycles | EIP93 只覆盖匹配的 skcipher/hash/authenc；小块回退；需测 `/proc/crypto` |
| 内核 crypto API 其他消费者（非 kTLS） | A53+EIP93（匹配算法） | 非 0 | 降低 A53 原语周期，非逐包 0 | 不注册 GCM/CCM/ChaCha；descriptor+IRQ/tasklet；host 仍驱动 |
| kTLS | A53 软件 | 非 0（记录层） | 无硬件卸载贡献 | `TLS_DEVICE=y` 只是框架；无 NIC `tlsdev_ops`；EIP93 无 AEAD；最多间接实验 |
| 用户态 TLS 1.3/QUIC/SSH、WireGuard | A53（NEON/用户态协议栈） | 非 0 | 无；留 A53 | NPU 无 MMU/FPU/AES/SHA/NEON；EIP93 不是 NPU 也不是 userspace TLS 引擎 |
| IKE/SA/DHCP/DNS/路由协议控制 | A53 | 非逐包，事件驱动 | 仅可批处理/合并唤醒；不迁 NPU | 协议状态、定时器、对象/文件/大表需求 |

**8 个关键判定**

1. 已知流转发/NAT/PPPoE/VLAN **只走 PPE FOE+QDMA**：CPU 0、NPU 逐包 0；NPU 不入简单转发快路径。
2. 新流首包当前归 **A53 慢路径**；NPU 写 FOE 的现有通路只接受 host 构造的 80 B 条目，自主生成/提交列 P1/P2，分别做一致性/租约/回滚和 HIL。
3. IPsec 已建 SA 的逐包 CPU=0 来自 **PPE+SOE**；EIP93 是 A53 侧 crypto 引擎，kTLS 没有 NIC offload，用户态 TLS/QUIC/WG 留 A53。
4. ACL/QoS/AQM/L4S 优先用 PPE 硬件；NPU 只做有界慢路径/拥塞状态，**64B 线速的全特性逐包 NPU 处理不可行**（仅 ACL 就要 1.5–2.8 Hart）。
5. 已建流隧道外层可用 PPE+Bridge 4-Patch 做到 0 CPU；状态化分片/重组/复杂隧道回退 NPU 慢路径（DRAM 多槽）+ A53，不能承诺线速。
6. Wi-Fi 管理/EAPOL/beacon/MLO 状态机与 eMLSR 重路由执行归 **A53 hostapd/mt76**；NPU 只观测/W3/Q8 事件/建议，在飞包不迁移。
7. 路由协议/DHCP/DNS/TLS/QUIC/WG/文件系统/OTA/SSH/日志存储/AI 网关/RAG/LLM 留 A53 或云端（v3 默认裁撤 AI 运行时）；NPU 只承担热路径、采样、无状态模板；这些控制面计入 `c_total`/`d_ctl`，不承诺迁走或 0 CPU。
8. 遥测/抓包由 NPU **聚合/采样**，A53 负责存储/格式化/L7 分析（v3 默认裁微模型）；全量 10Gbps 抓包、完整 DPI/IPS、LLM 不能由 NPU 承担；无状态控制模板优先做 LLDP/固定保活，协议状态与异常回 A53。

---

## 4. CPU-Zero 架构

### 4.1 分层与稳态路径

```text
H-Plane（0-CPU 硬件快路径）
  NIC/Wi-Fi → QDMA/PPE parse → FOE hit → 硬件 NAT/PPP/VLAN/4-Patch → 出端口
  FOE＋SOE inline ESP（已建 SA，SOE 周期单独计量）
N-Plane（8×RV32IMAC，固定绑定、预算化）
  Hart0 W3/看门狗/自愈 | Hart1 RX | Hart2 TX+AQM | Hart3 Host/TX Done
  Hart4 RX refill | Hart5 L4S/分片/ACL/隧道 | Hart7 隧道/TR-471 | Hart6 遥测+AOT/弹性 AI
  PPE miss/例外 → Bridge 通道 → 有界 NPU 服务 → 回注 PPE；或批量上送 A53
C-Plane（4×A53，按需服务）
  Linux/hostapd/netifd/ubus；策略编译器/模型验签；日志/SSH/OTA；AI 网关/RAG/LLM（服务窗口）
  策略/模板/A-B 产物经批量门铃下发；NPU 经 Q8 合并事件批量唤醒 A53
```

**稳态规则**：
1. 有线已知流：FOE 命中即出端口，ARM 0、NPU 0；无法在 PPE 完成的状态动作才进 NPU。
2. Wi-Fi 已知流：按既定 S0 走 NPU Hart1–4，ARM 0；这不等于 NPU 0，NPU 预算计入 `U_npu`。
3. 首包/异常：PPE miss → 有界 NPU 暂存/轻分类 → 批量上送 A53；A53 建立流并经编译器安装 FOE（或 P1 预授权流由 NPU 生成条目）。
4. 事件/控制：NPU 只写事件环并累计；达到批阈值/tick/urgent 才经 Q8/PLIC 通知一次 ARM；ARM 批量服务。
5. 自源控制帧：只有 host 下发的签名模板与 generation 命中且速率在限内，才由 NPU 发送/反射；否则送 A53。
6. CPU 在 clean 档进入 idle；无逐包唤醒。CPU1–3 热插拔仅是试运行项，CPU0 永不离线。

### 4.2 NPU 服务运行时与预算

- **服务描述**：每个 NPU 服务必须有 `svc_id、owner_hart、S0/S1/S2、周期/批上限、WCET 或逐包 c_i、内存区、generation、watchdog deadline、fallback、指标计数器`。S0（Hart1–4）不接受新功能；S1（Hart5/7）有新功能必须做逐 Hart 预算；S2（Hart6）只用空闲片，AOT/遥测优先于 AI。
- **准入**：逐包服务用 `U_i=pps·c_i/f_npu`；周期服务用 `U_i=Σ WCET_j/period_j`；批处理额外计 `C_batch·rate/f_npu`。初始门槛建议 S1/S2 保留至少 15% HIL 校准余量（`U_i+U_rsv≤1`），任何 Hart 超过 75% 即拒绝新服务或转 A53，不能以“8 核平均”掩盖单 Hart 瓶颈；门槛是设计值，待实测调整。
- **内存纪律**：不新增 Buffer/Data SRAM 表；新状态、事件环、命令环、A/B 模型只进已批准的 DRAM 共享区或 1 MiB AI Arena。缓存一致性用显式 writeback/invalidate+fence；共享内存按 64 B cache line 对齐，单写者，不在两个 Hart 上写同一 cache line。
- **实时性纪律**：ISR/关键路径禁止 `printf`、动态分配、忙等锁和无界轮询；`sram_set_entry` 的 10 次 bit31 轮询在 S1/控制服务内做有界失败返回，失败必须回退，不能卡死 S0。服务之间不跨 Hart 窃取工作。
- **看门狗与降级**：每服务在安全点更新 deadline；超时先 `FALLBACK_ARM`/禁用该服务；只有 Hart6 是当前 BYPASS 白名单；关键 Hart5/7 stall 走 host WDT 全簇 reload（约 400 ms 断流）。单 Hart 复位未验证，只做 P2 实验；不要承诺“自愈永不中断”。

### 4.3 批量门铃与 Q8 事件聚合（契约）

- **两向环**：C→N 命令环（host 写 DRAM 命令块+参数，签名/长度/seq，写 tail 后一次 doorbell）；N→C 事件环（NPU 写事件记录+seq+generation，写 tail，按批/tick/urgent 一次 Q8 通知；A53 批量 drain 并回 ack/head）。
- **批契约**：默认“≥64 条或 10 ms 或 urgent”触发一次通知（参数可调、待 HIL）；事件满时 telemetry 允许 drop-oldest+丢计数，**流失效/安全/硬件故障不 drop**，使用保留的 urgent 通道；生产者不得覆盖未 ack 槽，必须有 credit/backpressure。
- **禁止**：每包 mailbox/IRQ/softirq；ISR 内 30 ms/30 次忙等（现有 Q8 BUG-07 的失败模式）；在 ISR 里调用可能睡眠的代码。DMA 映射显式 `dma_sync`/cache 维护；known regression（EN7581+MT7996 mailbox 方向/回读）必须先回归测试。
- **可执行伪码（概念）**：
  ```c
  // producer: single writer, no per-packet doorbell
  rec->seq = ++ring->tail; rec->gen = svc->gen; rec->type = EVT_TELEMETRY;
  rec = ring->slots[rec->seq % N]; /* 64B aligned, fields written before publish */
  smp_wmb(); ring->tail = rec->seq;
  if (ring->pending >= 64 || now - ring->last_notify >= 10ms || urgent)
      npu_q8_notify_once(ring);        // non-blocking; retry on tick if busy
  // consumer (A53 threaded/NAPI context)
  while (head != tail) { rec = read_batch(); validate gen/seq; account(rec); }
  write_ack(head); if (pending) arm_irq_or_timer(); // 不再逐条中断
  ```
- **验收**：10^6 个事件下 Q8/mailbox/IRQ 次数随批数增长而非事件数；`W_pkt≤1e-5`（批服务）且 ZC0 数据窗=0；`λ_IRQ,dp=0`；stress 下无丢失 urgent、无覆盖未 ack、无死锁；IRQ 与 pps 斜率≈0。

### 4.4 CPU 空闲、核离线与低功耗（含当前缺口）

**缺口（已核实）**：`.config` 无 `CPU_IDLE`、无 `ARM_PSCI_CPUIDLE`、无 DTS `cpu-idle-states`、无 `NO_HZ_FULL`、`PSI=n`、默认 performance governor；`arch/arm64/kernel/idle.c` 默认只调用 `wfi()`。因此当前只能是 WFI 级空闲，缺少 cpuidle/PSCI 深度态的证据，不能宣称已进入 cluster power-down 或低功耗驻留。`I_task=99.884%` 来自 `/proc/uptime`，由 4 核 idle-task 时间得出，不是功率计结果。

| 选项 | 当前 | 建议与风险 |
|---|---|---|
| `CONFIG_CPU_IDLE=y` + `CPU_IDLE_GOV_MENU`+`ARM_PSCI_CPUIDLE=y`（层次态需 `ARM_PSCI_CPUIDLE_DOMAIN`） | off；无 cpuidle 驱动 | 先加配置，再由固件/DTS 提供 **经验证的 PSCI suspend 参数/CPU idle states**；否则仅 WFI。风险：错误参数导致唤醒失败/悬挂；NPU/Wi-Fi/SOE 是否与 ARM cluster 共用电源域未知，深态须在 NPU 活动窗口外并验证；用 RAM-only 启动+看门狗+串口恢复，先浅后深，测唤醒延迟/丢包/控制面 p99 |
| `CONFIG_SUSPEND` | off | 整机 suspend 与 CPU idle 不是一回事；ZC0/ZC2 不要求它；开启会引入唤醒源/文件系统/外设恢复风险，非必要不开 |
| CPUfreq governor | `performance`（schedutil/ondemand 已编入但未默认） | 可在 HIL 中切换 `schedutil` 或 boot 默认 `CPU_FREQ_DEFAULT_GOV_SCHEDUTIL`；`performance` 对短唤醒保持低延迟/满频，配合深 idle 可能更省总能量；schedutil 降频可能拉长唤醒/增加 p99，且会改变 `c_base`/频率口径。按 workload 二选一，不能同时声称 1.35 GHz 与降频省电 |
| `NO_HZ_FULL`+隔离 | `NO_HZ_FULL=n`、`NO_HZ_IDLE=y`、`HOTPLUG_CPU=y`；无 `RCU_NOCB_CPU` | 若要隔离服务核：编译 `NO_HZ_FULL`（及 `RCU_NOCB_CPU`），boot `nohz_full=1-3 rcu_nocbs=1-3`/cpuset，保留 CPU0 housekeeping；收益是减少空闲/单任务核的 tick/RCU 唤醒。风险：IRQ/NAPI/工作队列亲和性、hostapd 调度、RCU 饥饿、隔离核唤醒延迟；没有 `CPU_IDLE` 时对低功耗帮助有限。只作独立 profile 试验，不进 Tier 0 |
| CPU1–3 热插拔 | 支持，但未启用 | Clean 档可试点 CPU1–3 offline，保留 CPU0；收益是去掉空闲核 tick/RCU 和可能的 per-core 动态功耗；风险是 online/offline 延迟、IRQ 迁移、工作队列卡住、突发控制面容量下降。先证明 CPU_IDLE 收益，再 A/B；保留自动上线故障路径；CPU0 永不离线 |
| `CONFIG_PSI` | off | 仅当需要衡量 CPU/memory/IO 压力时启用（`CONFIG_PSI=y`，可 `PSI_DEFAULT_DISABLED` 由 `psi=1` 控制）；当前 `/proc/pressure` 不可用，**不得把 PSI 当现有指标**。启用会增加调度唤醒/睡眠路径少量开销，需重新测 H_total；只作诊断，不作 ZC0 证明 |
| `ENERGY_MODEL`/`SCHED_AUTOGROUP`/`WQ_POWER_EFFICIENT_DEFAULT` | off | 当前未启用 `ENERGY_MODEL` 且未验证能量模型数据，先不做；autogroup 与数据面无益；工作队列省电默认仅作可选实验，可能增延迟。维护现状，避免引入未验证的调度风险 |

**收益评估**：`H_total` 已只有 6.25M cycles/s，且包含 boot/iperf/hostapd 历史平均；把 CPU1–3 离线或加深 idle 对 `c_total` 的边际贡献是“把 busy 活性再降一点”，对 wall power 的贡献要看真正 rail power-gating 与唤醒次数，不能用 idle-task 百分比代替。**优先顺序：消除逐包唤醒 > 批量控制/自源无状态帧 > 深 idle/降频 > 核离线**；在 CPU_IDLE 未启用前，ZC2 只能承诺 idle-task 和零数据面唤醒，不能承诺深睡节电。

### 4.5 自主值守、自愈与策略编译

- **策略编译器**：输入 UCI/nft/ACL/隧道/QoS/遥测/自源模板/微型模型；做语法/类型/冲突/容量/预算检查；生成带 `schema_version、gen、CRC/hash、length、owner、max cycles` 的产物；A/B slot prepare→validate→activate，失败回滚旧代。无法证明有界周期或资源超限的规则留 A53 慢路径或拒绝，绝不静默加载。AI/AOT 需静态验证指令数/栈/内存/MMIO 白名单；模型需签名/哈希。
- **租约与双代**：CPU 授予 NPU 服务/流安装的租约（时长、rate、表上限、允许动作）；NPU 在租约内本地执行，批同步审计；租约到期/代际变更降级（保留已知 FOE 硬件流，停止新流安装，新流排队/交 A53）。状态以 host conntrack/策略为权威，FOE 条目带 gen；对账失败隔离条目。不能无限期 split-brain。
- **NPU 值守**：W3 50 ms 巡检+每服务 deadline；Hart6/AOT/遥测可 BYPASS；关键 Hart 故障仍以 host WDT 全簇 reload 兜底；PPE 已知流由硬件 aging 维持，但 host 恢复后必须做 conntrack/FOE 对账。单 Hart 复位仅在 Hart6 上做 P2 探索，未证前不写入 SLA。
- **CPU 值守**：A53 是最终控制者；NPU 不能替代 CPU 做 Wi-Fi/路由/文件/OTA/密钥管理；CPU 长时间不唤醒时，只允许在租约内维持已知流/统计/无状态模板，租约到期后安全降级，不能保证无限自主。

### 4.6 度量与防作弊

1. **基线与目标同机同脚本**：关闭 offload 测 `c_base`；开启目标测 `c_dp/c_total`；固定包长、pps、流数、F、governor、频率、内核配置；0 丢包、NIC/NPU/PPE 计数三方守恒，误差 <0.1%。
2. **归属消融**：至少 `{FOE on/off}×{NPU on/off}`；IPsec 另做 `{SOE on/off}`；四象限/相关象限必须可解释：关 NPU 后简单转发仍低→PPE 功劳；关 FOE 后仍低→测试/归属错误。用 PPE/FOE 命中计数、NPU NDBG/NDBG-trace、SOE 计数和 CPU perf 四条独立证据交叉核对，不靠单一计数器自证。
3. **逐包零触碰证据**：数据面窗口内 `λ_IRQ,dp=0`、`W_pkt=0`、skb 分配=0、ARM 指令/Functions 不随 pps 增长；mailbox/Q8 计数只随批/tick 增长。硬件计数与 perf/trace 同时采集，禁止只报一边。
4. **总口径**：报告 `c_total` 时强制带 `H_total`、F、Λ_ctl、governor、配置档；不得用单核 H 或把批处理成本藏在 c_dp；无 PSI 时只报 `/proc/uptime`/idle 与 trace，不伪造 pressure。
5. **功耗**：墙插 0.1 W 分辨率、A/B 交错 3×10 min、记录温度；同吞吐比较；深 idle 必须另做 PSCI/cpuidle 驻留与功率 A/B；CPU 域电流与整机功率分开。
6. **负向测试**：关闭 NPU 后 PPE 路径应不受影响；关闭 FOE 后软件基线回到 c_base 范围；在 pps 变化的斜率中检查 IRQ/wake/mailbox 解耦；注入 Q8 满/事件风暴/表满/租约到期/代际不匹配/AOT 超时；确认回退不丢包、不覆盖在用表、不静默漏事件。

### 4.7 运行档位与 ZC2 clean-idle 操作规程

| 档位 | 允许的工作 | ZC0/ZC1/ZC2 口径 | 准入/退出 |
|---|---|---|---|
| **Clean（ZC0/ZC2 验收档）** | PPE/NPU 数据面、批量遥测、必要 NPU 自源白名单模板、低频租约；无 SSH 长会话、无 OTA、无云网关、无 RAG/LLM/容器、无全量抓包、无调试打印 | 可声明 ZC0 数据面、ZC1 低占空比、ZC2 的 `I_task`（以及启用 CPU_IDLE 后的 `I_lp` 指标）；仍计入 H_total 与租约 | 由显式 profile 命令/配置切换；可选 CPU1–3 offline；退出立即恢复服务并重新采集 H_total；任何 urgent/租约失败强制退出 clean 计数 |
| **Interactive（管理档）** | SSH/UCI/日志/OTA/固件验签、少量日志上报 | 不声明 ZC2；记录 d_ctl、Λ_ctl；数据面 ZC0 仍可成立 | 人工操作结束/超时回到 Clean；不与 ZC2 窗口混算 |
| **Service（AI/RAG/网关档）** | CPU3（或指定隔离核）上的云网关/RAG/1B 模型/容器；2 GB 预算与 cgroup 限制 | 不计入 ZC2；CPU3 的周期/功耗/内存单列；其余核可继续数据面 ZC0；报告全系统 c_total 时包含 Service 核 | 显式服务窗口/定时；MemAvailable<阈值、温度/延迟超限立即停；不与 clean idle 统计混用 |

**Clean 档执行顺序**：停止可选服务与抓包 → 清空/排空事件与日志环 → 等待租约/代际稳定 → 记录起始 `/proc/uptime`、频率、IRQ、NPU 计数与墙插功率 → 运行固定流量/无流量窗口 ≥10 min（长稳 ≥72 h）→ 退出前采样、对账 FOE/conntrack/租约 → 恢复服务。**任何窗口外管理操作必须剔除**；不得把 boot 期间的低 idle 或未排空队列计入 ZC2。

**ZC2 门槛分两级**：ZC2a＝当前内核可测：`I_task≥99.8%`、ZC0 数据窗=0、唤醒源符合表 2.5、无逐包 mailbox/IRQ、无异常/丢包；ZC2b＝启用 `CPU_IDLE`+经验证的 PSCI idle states 后：在 ZC2a 基础上增加 `I_lp` 驻留、深 idle 唤醒延迟、wall power A/B 与无悬挂；未经 ZC2b 不得写“深度睡眠/低功耗已达标”。CPU1–3 offline 只作为 ZC2b 的附加实验项，不替代 CPU_IDLE；online/offline 期间的配置变化必须重测。

---

## 5. Tier 0 / 1 / 2 与性能/效率上限

### 5.1 Tier 0（验收必须通过；当前为设计门槛，待 HIL）

| 编号 | 验收项 | 门槛/条件 |
|---|---|---|
| T0-1 | ZC0 逐包不变量 | 已建流、FOE 命中、无异常窗口：`c_dp≤0.05 cycles/pkt`；数据面 ARM 指令=0、`W_pkt=0`、`λ_IRQ,dp=0`、skb=0；FOE 命中率≥99.9%；2×2 消融与包数守恒可复现；基线同机 `c_base≥5,000` 时 `R_dp≥1e5`，否则按实测报告倍率 |
| T0-2 | 总 ARM 口径 | 强制报告 `c_total=c_dp+F·c_flow/pps+Λ_ctl·c_ctl/pps+H_total/pps`（H_total 为 4 核合计）；不设 5 Mpps≤0.5 的虚假门槛；按实测 H_total≈6.25M 时，5 Mpps、F=0、c_dp≤0.05 的 `c_total≈1.30`，如实报告约 3.8×10³×；总口径 1e5× 只在联合条件成立时写，且必须实测 |
| T0-3 | 控制面批量 | 无逐包 mailbox/IRQ；Q8/门铃批处理；批≥64 事件或 10 ms 或 urgent；`W_pkt≤1e-5`（批服务）且 ZC0 窗=0；urgent 不丢；Λ_ctl、c_ctl、d_ctl 可测 |
| T0-4 | 加密/协议归属 | IPsec 已建 SA 的 0-CPU 仅由 PPE+SOE 实现并单独计数；EIP93/kTLS 不计 NPU/ZC0；TLS/QUIC/WG 留在 A53 |
| T0-5 | clean idle（ZC2） | clean 档 `I_task≥99.8%`（10 min 观测，排除 boot/诊断/服务窗口）；数据面唤醒=0；控制事件受限；**启用 CPU_IDLE/PSCI 后再加 `I_lp`/功率门槛**；当前配置只能声明 `I_task` 口径，不能宣称深度低功耗 |
| T0-6 | 稳定性 | 72 h 零 WDT、零 SRAM/表泄漏、零丢包、p99 不劣化；故障注入（Hart6 bypass、Hart5/7 stall 走 host WDT、Q8 满、表满、租约过期、A/B 回滚）有记录且不破坏已知流；单 Hart 恢复未证不得计入 |
| T0-7 | 内存与功耗 | 2 GB 下 `MemAvailable≥256 MiB`、direct reclaim/kswapd/OOM=0、swap/zram 禁用（clean 档）；同吞吐整机功耗不高于基线+0.5 W（目标），CPU 动态+NPU/DRAM 增量分开报告；内存/功耗须墙插与 `/proc/meminfo` 实测 |
| T0-8 | 安全与正确性 | 生产关闭 NDBG 任意写；模板/策略/模型签名+代际+长度/CRC；自源帧仅白名单、限速、目标校验；未命中/异常/租约过期回退 A53 或策略丢弃；双写不一致可检测、隔离、回滚 |

### 5.2 Tier 1（工程收益，按实测报告）

- 吞吐：64B 单 10G 从软件受限于 `c_base` 提升到 PPE 线速（先测基线；若已近线速则收益接近 1×）；256B/1518B 视软件瓶颈；Wi-Fi 尾延迟以 AN7583 AQM PoC 作为参考（94–131 ms→20–31 ms）在 MT7996E 待实测；不做整机 1e5× 承诺。
- 控制面：LLDP/固定保活等自源模板、Q8 批处理、策略编译器、A/B 无感切换；eMLSR 观测降低尾延迟；TLS/kTLS/EIP93 只按 A53/内核 HIL 数据报告。
- 高 churn：P1/P2 NPU FOE 安装成功后，以 F、c_flow_npu、表满率、conntrack 对账延迟和失败回退报告改善；不把它计入 Tier 0 ZC0 数据面，直到 HIL 通过。

### 5.3 Tier 2（禁止写入验收/宣传）

- 整机吞吐/整机效率/整机功耗 1e5×；绝对 0 指令/0 功耗；所有功能迁移 NPU；NPU 替代 A53 跑 TLS/QUIC/WG/路由协议/文件系统/SSH/OTA/云 AI/RAG/LLM；8 核 NPU 独立承载 10G 64B 全特性；kTLS/EIP93 已由 NPU 卸载；NPU 写 FOE 已自主建流（除非 P1/P2 HIL 通过且写明边界）；CPU_IDLE 关闭时宣称深度低功耗。

### 5.4 1e5× 成立域 / 非成立域与效率真实上限

**成立域**
- 稳态已知流数据面：`c_base≥5,000` 且 `c_dp≤0.05`；基线 10k–20k 路径（NAT/nft/隧道/AQM）→2e5–4e5×；64B 简单 3k–6k→6e4–1.2e5×（边缘，需实测）；
- 逐包唤醒/数据面 IRQ：若实测基线为每包唤醒，ZC0 降到 0，可报“≥1e5×消除”；基线本身若 NAPI 批处理，须按实测基线报，不能假设 1/pkt；
- CPU 动态能耗分量：与 c_dp 同比例（恒 E_cycle），不是整机 e_pkt。

**非成立域**
- `c_total`（实测 H_total=6.25M）：5Mpps/F=0/c_base=5000 约 3.8×10³×；64B 线速约 1.06×10⁴×；c_base=20k 时分别约 1.54×10⁴×/4.26×10⁴×（F=0）；达不到 1e5×；
- 短流/高 churn：`c_flow/flow_packets` 主导；即使 NPU 建流 2–3k/流，每流包数少则 NPU 成本/包上升；高 churn 只能降低 CPU 部分，不能把总口径变 1e5×；
- 已经线速的简单大包：吞吐提升≈1×；所有控制面、TLS/QUIC/WG、EIP93 内核 crypto、云 AI、RAG/LLM、全量抓包/L7、NPU 通用计算；
- 整机功耗/效率：见下。

**整机效率物理上界**：`η=T/P_wall`，相对改善 `R_η=(T2/T1)/(P2/P1)`。单口 10G、64B 线速 14.88 Mpps；软件基线按 0.6–1.2 Gbps（低 `c_base` 情形）吞吐增益约 8–16.5×；即使乐观假设 `P_base/P_floor≤20/12≈1.67`，`R_η≤约 14–28×`（单口；双口 20G 聚合按基线相应放大），若静态功耗近不变（更现实）约 8–17×；1518B 简单转发可能已线速，提升约 1–3.3×。整机功耗同吞吐净节省【估算】约 0.5–4%，最坏略增。任何情况下都不是 1e5×。以上为物理上界/算例，不是承诺，必须墙插+cpufreq+温度实测。

### 5.5 验收测试矩阵（最小集）

| 用例 | 场景 | 必测指标 | 通过条件/失败回退 |
|---|---|---|---|
| A01 | 有线已知流 64B/1518B（NAT/PPPoE/VLAN） | c_base、c_dp、W_pkt、λ_IRQ,dp、FOE 命中、包守恒 | c_dp≤0.05；W_pkt=0；数据 IRQ=0；FOE≥99.9%；2×2 消融可解释；失败不写 ZC0 |
| A02 | Wi-Fi 已知流 1518B/聚合帧 | c_dp、U_npu（Hart1/2/3/4）、p99、丢包 | CPU 数据面 0 触碰；U_deadline<1；S0 不被打断；否则降级/减载 |
| A03 | 边界/异常流：FOE miss、分片、TTL、坏包、表满 | 回退路径、包守恒、c_total、Λ_ctl | 异常 100% 按策略回 A53/丢弃；不覆盖在用表；不丢包（除明确策略） |
| A04 | 高 churn（F=100/1k/10k） | c_total、c_flow_npu、PPE 表占用、conntrack 对账 | P1/P2 未通过前只测 A53；通过后误差 0、冲突可隔离、租约到期可回退 |
| B01 | Q8/门铃批处理与事件风暴 | IRQ/mailbox 次数、W_pkt、批延迟、urgent 丢失 | 计数随批不随包；W_pkt≤1e-5；urgent 0 丢失；无忙等/死锁 |
| B02 | 自源模板：LLDP/CFM/ARP/NS/ICMP/L2 KA | 帧字节一致性、未知/变量/畸形回退、速率/放大比、U_npu、W_pkt | 未知/异常 100% 回 A53 或策略丢弃；无放大/伪造；CPU 唤醒下降可复核；type=0 未证不启用 |
| C01 | Clean 档 10 min/72 h | I_task、I_lp（若启用）、λ_IRQ 分源、墙插功率、租约 | ZC2a 全绿；ZC2b 需 CPU_IDLE/PSCI 实测；低频租约/对账无泄漏 |
| C02 | CPU_IDLE/PSCI 启停与 governor 切换（独立镜像） | 唤醒延迟、p99、丢包、I_lp、功率、WDT | 浅→深逐级、无悬挂；异常单步回退；否则保持原配置 |
| D01 | 故障注入：Hart6 stall/bypass、Hart5/7 stall、Q8 满、AOT 超时、gen 不匹配 | 数据面丢包、恢复时间、隔离/回滚 | 已知流不中断或按声明降级；关键 Hart 走 host WDT 记录断流；无静默错误转发 |
| D02 | EIP93/kTLS/SOE 隔离实验 | /proc/crypto、算法命中、CPU cycles、SOE 计数、回退 | kTLS 不宣称 offload；EIP93 仅报告匹配 crypto 路径；SOE 单独归因；全部可回退软件 |
| E01 | 功耗/热/频率 A/B | P_wall、T、温度、scaling_cur_freq、c_base | 同吞吐比较；记录 governor/温度；不只报 CPU 省电而漏 NPU/DRAM 增量 |
| E02 | 2 GB 内存压力/服务档切换 | MemAvailable、reclaim、kswapd、OOM、direct reclaim | ≥256 MiB；reclaim=0；无 OOM；跌破阈值自动退出服务档 |

---

## 6. 优雅机制创新（5 项）

| # | 机制 | 实现要点 | 成本 | 风险与验证 |
|---|---|---|---|---|
| I1 | **策略预编译 + 预授权流（Flow Intent / Pre-birth Contract）** | A53 编译器将 UCI/nft/ACL/QoS/隧道/自源模板编译成带 gen/CRC/Length 的 artifact；对可匹配的服务类/通配规则在控制面提交时预装 PPE FOE 或 NPU 预授权表；P1 由 NPU 从模板生成 80 B FOE 条目，批量同步 conntrack；P2 租约内自主更新 | 编译 CPU 按事件/配置变化；DRAM 表/状态；FOE 16K 表位；NPU 弹性周期 | 风险：语义偏差、FOE/conntrack 双写不一致、表被 churn 打满、通配规则误匹配；验证：随机流/边界流对照软件路径，packet=conntrack/FOE 计数守恒，租约过期/回滚，2×2 消融；不能预装时回退 A53 |
| I2 | **事件日历：批量门铃 + Q8 合并 + Wake Token** | C→N 命令环、N→C 事件环；每批/每 tick 一次门铃；urgent 保留通道；NPU 侧维护 ARM wake token bucket（每 10 万包最多 1 次非 urgent 唤醒的目标，超限合并到下一 tick）；A53 用 threaded/NAPI 批 drain；DMA 同步显式化 | DRAM 环（如 4,096×64 B≈256 KiB 级，待内存地图批准）；实现/测试成本；少量批延迟 | 风险：事件溢出、覆盖未 ack、DMA 回读回归、忙等/死锁；验证：10^6 事件计数、Q8 忙/满/丢包、`W_pkt`/`λ_IRQ` 与 pps 斜率≈0、urgent 不丢、长稳 |
| I3 | **状态外置 + 双代/租约（Lease & Epoch）** | 每份配置/流/策略带 `gen/epoch/lease`；A/B 两代表；prepare→validate→activate→ack；NPU 只使用当前代，租约到期停止新流/新动作，保留已知 FOE 流与计数；host 恢复后按 seq 对账；不一致条目隔离 | 双倍状态（DRAM）+ 每批对账；CPU 定期租约续期（低频，计入 Λ_ctl） | 风险：split-brain、旧代包入、租约风暴；验证：代际切换期间 0 丢包/0 错配，租约过期安全降级，断电/重启回收，长期无泄漏；不把 low freq 续期伪装成 0 唤醒 |
| I4 | **头/载荷解耦的零拷贝 capsule + 硬件 4-Patch** | NPU/PPE 只触碰固定头/描述符；载荷留在 DMA buffer；静态外层动作编译为 4-Patch；复杂读改写留 NPU 慢路径并给有界周期；遥测只导出头部摘要/计数，不复制载荷；CPU 服务只收事件/元数据 | 64 B 对齐描述符；无新 SRAM；头解析/描述优化；验证用 capture 对比 | 风险：校验和/TTL/分片等读改写不能用常量 Patch；解析错位/多租户泄漏；验证：字节级 golden capture（IPv4/v6、VLAN/QinQ、PPPoE、隧道、坏包），零拷贝计数与 CPU/内存带宽对照 |
| I5 | **NPU 侧无状态自源应答 + 服务看门狗（Control Echo & Watchpoint）** | Host 下发白名单签名模板（LLDP/CFM TX、固定 ARP/NS、受控 echo、L2 keepalive）+gen；NPU 以限速/限目标/链路状态门控发送；每服务 deadline 看门狗、安全点降级、Hart6 BYPASS；host 仅处理状态变化/异常/租约；关键 Hart stall 仍走 host WDT | 1–2 KiB 模板/接口；TR-471 Ch6/模板段；周期发送的 NPU 周期（60–300 cyc/frame 估）；每服务 watchdog 计数器 | 风险：伪造/放大/反射、模板过期、生产 type=0 转发语义未验、链路状态不同步、NPU 自源抢占 S1/S0；验证：与 host 参考帧字节级一致、未知/畸形/超限全部回 A53、限速/目标校验、链路 flap、watchdog/故障注入、净 CPU 唤醒减少（ZC2 的 Λ_ctl/W_pkt）。不替代 hostapd/路由协议/BFD control |

---

## 7. 实施路线图、待测与验收门槛

| 阶段 | 工作 | 通过门槛 | 回滚 |
|---|---|---|---|
| P0 测量（先做） | 同机测 `c_base`（64/256/1518B、简单/NAT/隧道）、H_total、`I_task`、λ_IRQ 分源、Q8/mailbox 计数；确认 EIP93 probe/算法与 `/proc/crypto`；确认当前无 cpuidle/PSI 与 performance governor；确认 SOE/FOE 计数可得 | 数据可复现、丢包=0、包守恒<0.1%；基线回到 2k–20k 范围；明确当前 `c_total` 下限 1.30@5M 与总口径 1e5× 不可达 | RAM-only 测试，不改内核 |
| P0 内核缺口验证（RAM/临时镜像） | 单独镜像启用 `CPU_IDLE`+`ARM_PSCI_CPUIDLE`（+DT idle states）+ 菜单 governor；另测 schedutil/ondemand；如启用 PSI 可用 `psi=1` 做可选诊断；评估 `NO_HZ_FULL`+`rcu_nocbs`+CPU1–3 offline | 浅→深 idle 逐级通过；唤醒延迟、丢包、p99、功率 A/B；无悬挂/WDT；记录 `I_lp`；任何异常单步回退 | 断电/看门狗回原厂镜像；不改生产 DTB |
| P1 批量与服务契约 | 落地 C→N/N→C 环、Q8 批/urgent、服务描述/预算、A/B 策略编译器、租约/双代、自源 LLDP（仅 TX 模板）；加入 NPU FOE 预授权流 shadow→host 校验实验 | 10^6 事件 IRQ 随批不随事件；ZC0/2×2/包守恒；NPU FOE shadow 测试 100% 对账、冲突/表满回退；72 h 稳定；LLDP 帧字节一致且无异常注入 | 关闭新服务/回退旧固件与旧代策略；保留原厂 OTA 路径 |
| P1/P2 控制面自源 | 扩展固定 ARP/NS、受控 ICMP echo、CFM/CCM TX/L2 keepalive、BFD echo（限速、白名单、租约）；NPU 自主 FOE 安装（先限预授权类）；单 Hart 恢复仅在 Hart6 研究 | 所有异常/未知/变量包 100% 送 A53 或策略丢弃；无放大比/伪造；CPU 控制唤醒下降有实测；FOE 自主安装不破坏 conntrack、误差 0；未过门槛不启用默认 | 灰度 mask/模板撤销；关 NPU 新功能回退 A53；host conntrack 清条目/重建 FOE |
| P2 运维 | 72 h→7 天长稳、内存压力/2 GB 分档、热插拔/深 idle 长时间、温度/功率、CHURN 风暴、CI 回归 | T0 全绿；输出原始 CSV/图/日志/SHA256；指标带配置、置信区间和回退记录 | 分阶段灰度；保留旧固件/旧内核/旧 DTB |

### 7.1 交付物与最小接口

- **策略镜像（Policy Artifact）**：`schema_version、gen、crc32c/sha256、length、owner_hart/svc_id、规则/模板/ACL/AQM/自源模板引用、资源上限、max_cycles、fallback`；A/B 两槽；激活前 readback 校验；旧代保留至租约结束。
- **NPU 服务描述符**：`svc_id、class S0/S1/S2、owner_hart、period/budget、wcet、c_i、max_batch、memory_base/len、generation、watchdog_deadline、fallback、counter_base`；运行时只读；无动态内存。
- **C↔N 环记录**：命令/事件各 64 B 对齐；至少 `seq、gen、type、flags(urgent/telemetry)、len、payload`；生产环单写者；telemetry 环 drop-oldest+计数；urgent 独立保留。Q8 只做“有一次通知”，不承载数据。
- **FOE 安装记录（P1/P2）**：`flow_key、80B entry、generation、lease、conntrack_id/期望动作、checksum、result`；提交前后都要有影子/对账记录；冲突必须可回滚；以 host conntrack 为权威或显式声明无 conntrack 托管类。
- **自源模板**：`interface/VLAN/端口、目的地址/协议、固定模板与其校验和、generation、允许速率/突发、有效期、异常动作`；模板签名；NPU 仅比较白名单后按周期/限速发送，未知目标/畸形/超限转 A53 或丢弃。
- **测量/验收产物**：§2.4 的 CSV 行、原始 `/proc/interrupts`、perf 计数、墙插功率、NPU NDBG/telemetry 摘要、`/proc/crypto`/模块参数、配置/固件哈希、故障注入日志；所有倍率由脚本从原始数据重算，禁止手工改表。

**待实测清单（不写结论）**：EIP93 实际调用路径与吞吐/CPU 节省；SOE inline ESP 支持矩阵/回退；NPU 自源 `type=0` 生产语义与 PPE 出口；Q8 批处理下 DMA 一致性与尾延迟；PPE 硬件 ACL/老化/keep-alive 上限；CPU_IDLE/PSCI 深度态和 NPU/Wi-Fi 电源域关系；CPU1–3 offline 对 workqueue/NAPI 的影响；`I_lp` 与墙插功率；NPU 自主 FOE 安装的并发/冲突/租约行为；LLDP/ARP/NS/ICMP 等模板的异常响应与速率限制。

---

## 8. 对 v2/r3/r3b 的明确纠正与独立判断

1. **H 口径**：r3b 用 1.56M（单核等效）代入集群 `c_total` 公式，少算 4×；v3 统一用 `H_total≈6.25M cycles/s`（4 核合计）。因此 r3b 的 `F` 上限（如 5 Mpps、c_total≤0.5 的 229 flows/s）过宽；按 v3 实测 H_total，5 Mpps、c_dp=0.05、F=0 时 c_total 已为 1.30，≤0.5 不成立，必须撤回。H_total 含 boot/iperf/hostapd 历史，clean 窗口重测后可更新，但要报告口径。
2. **T0-3 门槛**：v2 的“5 Mpps 下 c_total≤0.5”是错误验收；v3 改为公式联合条件 `c_total=c_dp+F·c_flow/pps+Λ_ctl·c_ctl/pps+H_total/pps`，总口径按实测报告，不写 1e5×。
3. **IRQ 门槛**：v2 的整机 IRQ≤100/s 没有扣除 HZ=250 的 timer/管理/健康检查；v3 拆成数据面 `λ_IRQ,dp=0` 和整机 `λ_IRQ,sys` 报告，不预设整机 100/s。
4. **CPU 空闲 vs 低功耗**：v2 以 idle≥99.8% 作为接近低功耗的证据不充分；当前 `CPU_IDLE=n`、`SUSPEND=n`、无 PSCI cpuidle/DTS idle states、默认 performance。v3 新增 ZC2 并把 `I_task`、`I_lp`、墙插功率分列，CPU_IDLE/PSCI 是硬缺口。PSI 当前未启用，不得作为现有指标。
5. **NPU 写 FOE**：v2 倾向“仅研究项”；v3 确认固件已有 NPU MMIO 写 PPE entry window + `ppe_tbl_cmd` 通路，但**表项仍由 host 构造/触发**；把它作为 P1/P2 高 churn 方案，且明确 conntrack/FOE 双写一致性、老化、冲突、回滚、租约门槛。不要写成已自主建流。
6. **EIP93/kTLS/SOE**：v2 未把三者分清；v3 明确 EIP93 只能加速 A53 内核 crypto 的匹配原语（无 GCM/CCM/ChaCha、小块回退、host descriptor+IRQ），kTLS 当前无 NIC `tlsdev_ops`，用户态 TLS/QUIC/WG 留 A53；只有 PPE+SOE inline ESP 可让 IPsec 已建 SA 达到逐包 CPU=0，且不能记入 NPU。
7. **更激进但有限**：v3 支持策略预装/预授权流、NPU 自源无状态控制帧（LLDP 等）、双代租约、CPU 服务化/核离线试点；这些是 P1/P2 研究/分阶段启用项，不进入 Tier 0 的 ZC0 1e5× 主指标，除非 HIL 通过。
8. **明确不做**：把 NPU 当通用 CPU/加密引擎/LLM/RAG/文件系统；把 64B 全特性压给 8 核 NPU；把整机效率或总 ARM 口径写成 1e5×；用 `I_task` 代替低功耗驻留；把 EIP93/SOE/PPE 的功劳记到 NPU。

---

## 附录：主要证据索引

- 指标与 v2 冲突：`docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md:108-177`；`reports/r3-extreme.md`；`reports/r3b-hardware-1p35g-2g.md`（H=1.56M 为单核等效，c_total 需 ×4 核 H_total=6.25M）。
- 硬件/内存：`docs/npu-moonshot/phase2-3-whitepaper-master-spec.md` §1/§3；`target/linux/airoha/dts/an7581.dtsi:101-156,252-280,732-738`；`an7581-gemtek_xr1710g-ubi.dts:52-61`。
- NPU 服务/任务：`.npu-moonshot-tmp/ClankerNPU/`（`npu_ppe.c:844-1050`、`npu_ppe.c:495-560`、`npu_mbox.c:120-220`、`npu_tunnel.c`、`npu_tr471.c`、`npu_w3.c`）；`docs/npu-moonshot/phase2-3-whitepaper-master-spec.md` §3、BUG-07；`reports/r2-unexplored.md` B3/B6/A1。
- 内核缺口：`build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config:106-110,151,577,595,601-616`；`arch/arm64/kernel/idle.c:46-72`；`drivers/cpuidle/Kconfig.arm:17-38`；`init/Kconfig:529`；`net/tls/Kconfig`；`net/tls/tls_main.c:99-107`；`drivers/net/ethernet/airoha`（无 `tlsdev_ops`）。
- EIP93/kTLS：`drivers/crypto/inside-secure/eip93/eip93-main.c:31-63`、`eip93-cipher.c`、`eip93-main.c:187-357`（descriptor/IRQ/tasklet）；`package/kernel/linux/modules/crypto.mk:556-581`；`netsupport.mk:1200-1216`；`target/linux/airoha/image/an7581.mk:127`；`live2_dmesg_log.txt:6`。
- SOE/PPE：`docs/npu-moonshot/phase0-re-diff-report.md:22`；`reports/r1-landscape.md` G1/G2；`target/linux/airoha/patches-7.4/992-44-net-airoha-ppe-tunnel-offload.patch`（SOE/PPE 路径需 HIL）。
- 自源帧/生产门槛：`reports/r2-unexplored.md` A1/B3；`ClankerNPU/npu_tr471.c:699-722`、`npu_tunnel.c:254,294-305`；`live2_head.txt:3-4`（H/it idle 原始值）。
