# V3 · CPU/主机侧重构：去 AI 后的 CPU 复用、4 核调度与门禁

> 裁决优先级：本报告与 `../refactor-v3/xr1710g-npu-refactor-v3.md` 冲突时，以主方案为准。
> 范围：XR1710G 方案 v3 的 **CPU/主机侧**（4×Cortex-A53，默认最高 1.35 GHz；2 GB DRAM）。NPU Hart 分工、SRAM/DRAM 布局以 v2 为准，本文不改。  
> 原则：**数据面 ZC0 不动**；不把包处理塞回 CPU、不忙等、不为“利用率”占核；提高的是**可解释的有效利用率 U_cp**，不是 busy%。  
> 引用约定：`v2:NN` = `docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md` 行 NN；`r1b/r3b/r4b/r5b/r2b/r3:NN` = 同目录 reports 对应文件行 NN；`cfg:` = `build_dir/.../linux-7.4-rc4/.config` 的符号；`irqaff:` = `target/linux/airoha/an7581/base-files/etc/init.d/qdma-irq-affinity`；`cpufreq:` = `.../an7581/base-files/etc/config/cpufreq`。  
> 证据等级：**【已核实】**本仓库源码/DTS/配置/日志；**【强推算】**由已核实参数按公式导出；**【待实测】**需 HIL；**【推测】**工程假设。

---

## 0. 一页结论

1. **“去掉 AI”在 CPU 侧不是权力下放，而是预算清零**：树内不存在 `xr-ai-gw`/RAG/embedding/LLM/M4 任何实现（无对应 package/service，`grep` 无命中）【已核实】，这些只是 v2 的计划预算（v2:697-701、810-813）。因此“回收”的准确口径是：**不引入即回收**；已实测的 clean 基线（7.5 h、idle 99.884%、H_total≈6.25 M cycles/s，v2:139 / r3b:30）**本身就是去 AI 后可复用的基线**，不需要再等一次“释放”测量。
2. **AI 常驻预算占 clean 档余量的 25–63%**：网关空闲 0.2–0.5% 单核（r5b:180）= 0.002–0.005 CPU-s/s，而 clean 档 idle≥99.8% 只允许 0.008 CPU-s/s（=0.2%×4 核）。**1B 夜间一次（100–512 CPU-s）≈ clean 档 3.5–17.8 小时的全部预算**（r3b:188、r5b:192 折算）。这就是“作用不大但极贵”的量化理由。
3. **4 核全部保留在调度器里**：不用 `isolcpus`/`nohz_full`/`rcu_nocbs`。已核实的 `qdma-irq-affinity` 已把 `airoha_eth` bank0、`mt76-npu`、`mt7996e`、EIP93 加密中断钉在 CPU0–3（irqaff:start/main）；隔离任一核只会让该核的 IRQ/softirq **没有可迁移的 helper 线程**，同时丢掉 25% 控制面突发容量与 1.4 GHz 单核余量。ZC0 下没有“需要被保护的数据面线程”，要保护的是**延迟**，靠 affinity + cgroup + SCHED_IDLE，而不是隔离。
4. **CPU 只做不可替代的事**：策略编译、路由/防火墙/conntrack 慢路径、WireGuard/TLS/dae 用户态载荷、DNS/DHCP、观测归档、管理面、FOE/AOT 表管理。这些的上界全部由 1.35 GHz/4 核给出，**任何一项都不能靠“多占核”提速**。
5. **门禁改成“双边约束”**：左侧 ZC0/`c_dp`/唤醒不变量不变；右侧新增 `U_cp`（CPU-s/s）、每核 busy/idle、调度 p99、软/硬中断占比、温度与降频。三档：clean `U_cp≤0.008`（idle≥99.8%）、混合 `≤0.40`（10% 集群）、压力 `≤1.60`（40% 集群，且单核 >85% 时长 <5%）；**永远不以 100% 为目标，压力档还留 60% 峰值余量**。
6. **频率保持 1.35 GHz + performance**（cpufreq:boost=1/max=1350000 已核实；板级注释记录 4 核 1.35 GHz bit-exact PASS、45–47 ℃）；1.4 GHz 不进四核基线。`CONFIG_CPU_IDLE` 未编译、DTS 无 `idle-states` ⇒ **只有 WFI，没有 C-state 驻留**，不得报 cpuidle residency；`CONFIG_PSI` 未编译 ⇒ PSI 门禁当前采集不到，v3 用替代量或重编。

---

## 1. 去 AI 后回收的 CPU 时间 / RSS / 线程 / 服务

### 1.1 盘点口径（先把“回收”说清）
- **对象**：v2 计划中的 host 侧 AI 与云端 AI 组件（`xr-ai-gw`、`xr-ai-router`、M4 LAN 代理、RAG 索引/查询、embedding/rerank、本地 1B LLM、语义缓存、AI 审计/漂移监控及其定时器/看护进程）。NPU Hart 6 的微型 AI 已删除（0 保留），不在 CPU 侧回收范围。
- **单位**：CPU 用 `CPU-s/s`（1.0 = 占满一个核；集群 4.0）；RSS 用 MiB；线程/并发用设计上限（当前无进程可数）。
- **反混淆**：`dae`/透明代理、WireGuard、DNS/DHCP、pcap/tcpdump、日志、风扇/热监控、LuCI/SSH **都不是 AI**，属于本文 §3 的高价值 CPU 工作；当前构建里 `banip`/`dae`/`tcpdump`/`irqbalance`/`sqm`/`adblock` 全部未选（`.config` 已核实），不要把它们算进“AI 回收”。

### 1.2 逐项盘点

> 等级：本表 CPU/RSS/线程数字均为 **【强推算】**（取自 v2/r4b/r5b 的计划预算，非实测进程采样——树内无这些进程）；“处置”是方案决定 **【已核实】**。

| 项 | v2 计划预算（CPU / RSS / 线程·并发） | 回收口径 | 处置 | 依据 |
|---|---|---|---|---|
| `xr-ai-gw` Tier1 常驻 | 空闲 0.2–0.5% 单核 = **0.002–0.005 CPU-s/s**；RSS 28–48（目标 32、硬上限 64）；`pids.max=32`（事件循环单线程 + TLS/审计/定时器） | 全量回收 | **立即可回收** | v2:697,810；r5b:61,180,218 |
| 云端调用（Tier1/M4） | 20–60 ms/次（最坏 100–200 ms）；≤6 次/h（硬上限 18）⇒ 平均 3.3e-5–1e-4 CPU-s/s；**突发 20–60 ms 单核** | 全量回收 | **立即可回收**（默认 Tier 0 无云） | v2:764,810；r5b:189 |
| M4 LAN 边缘代理 | 4 并发、≤200 次/h、5–15 ms/请求；anon 32–96 MB + 缓存 32 MB | 全量回收 | **立即可回收**（默认关） | v2:685,761,775；r5b:89,168,329 |
| RAG 索引（只读 mmap） | ≤128 MB **文件页**（可回收）；近窗 shmem ≤32 MB；构建一次 10–40 min ×4 核 = **2 400–9 600 CPU-s** | 引擎/查询/索引构建全部回收；A 档 page cache 按 v3 内存报告另算 | 立即回收；不保留 RAG 索引服务 | v2:700,715；r5b:16,191 |
| RAG 查询（BM25/向量） | 5–15 ms/次（冷缓存 30 ms）；向量重排另计 | 全量回收 | 立即回收；不保留 BM25-only 服务 | v2:715；r5b:185 |
| embedding（MiniLM int8） | 50–80 ms/128-token（4 线程）；RSS 60–80；每查询多 50–80 ms | 全量回收 | **立即可回收** | v2:655,697；r5b:96,186,207 |
| 本地 1B Q4 LLM | 0.9–1.1 GB；2.3–4.7 tok/s；128 token 64–128 s（4 核）或 100 token 100–512 CPU-s | 全量回收（默认关） | **立即可回收**；夜间档已删除，不再作为产品档位 | v2:452,592,699；r4b:18,90；r3b:188 |
| reranker / 语义缓存 | 0.8–1.6 s/8 候选；缓存 32 MB（文件页 + 8 MB LRU） | 全量回收 | **立即可回收**（默认关） | v2:655；r5b:97,271 |
| AI 审计/漂移监控/定时器 | 审计 fsync 0.5–2 ms/批；1 Hz 遥测导出与漂移检查各 10–50 µs/s ⇒ <1e-4 CPU-s/s | 全量回收（**系统日志/审计不属于 AI**） | **立即可回收**（仅 AI 专属部分） | v2:720,713；r5b:188 |
| 索引重建 cron / 开机预热 | 单次 2 400–9 600 CPU-s；开机版会撞 Wi-Fi 建链 | 全量回收 | **立即可回收**（禁开机全量重建） | r5b:120；v2:700 |
| NPU Hart6 微型 AI（A 级） | CPU 侧 0（只经 MIB30/doorbell 低频装载）；Hart6 ≤10% | 不占 CPU，**不在本表回收** | **已删（0 保留）**；与 CPU 侧无关 | v2:382,615,928 |

### 1.3 小结（可写进 v3 的回收账）
- **CPU**：常驻 ≤0.002–0.005 CPU-s/s；单次 0.02–0.06 CPU-s；批处理 100–9 600 CPU-s/次。相对 clean 档 0.008 CPU-s/s 的天花板，**常驻网关一项就吃掉 25–63% 余量**。
- **RSS**：默认全关 = 0 anon；若全开，可用预算 1,370–1,462 MiB（≈1.34–1.43 GiB，r4b:15,39），会直接把 `MemAvailable≥300 MiB` 与 page cache≥933 MiB 的 v2 门禁（v2:820,852）压穿。**“去掉 AI”首先救的是内存余量，其次才是 CPU。**
- **线程**：网关 ≤32（设计上限）、llama `-t 2` + main、embedding 4、M4 4 并发连接、索引 4。全部回收后 host 只剩 netifd/ubus/logd/hostapd/dnsmasq/odhcpd/dropbear/fan-monitor 等基础进程。
- **lead 已裁决**：离线知识库问答、M4、1B 夜间摘要全部删除，不新增 BM25/RAG 检索服务。已有 luci-app-* / ubus / 文档查询继续按原实现使用；确定性全文检索若确有需求，复用系统现有工具，不进入 v3 组件清单、不新增守护进程/索引/预算。

---

## 2. 4 核职责与调度设计

### 2.1 已核实现状（决定“不能怎么改”）
- 4×A53，OPP 500–1400 MHz、≥1250 MHz 标 `turbo-mode`；`boost=1`、`max_freq=1350000`；板级注释记录 **4 核 1.35 GHz bit-exact PASS（45–47 ℃）**，1.4 GHz 仅 1 核 PASS、3/4 核可能 Vcore droop ⇒ 1.4 不进四核基线（`cpufreq:`；r3b:23-25；v2:44）【已核实】。
- 调度/内核：`CONFIG_HZ=250`、`SCHED_HRTICK=y`、`NO_HZ_IDLE=y`、**`NO_HZ_FULL` 未开**、**`PREEMPT`（full）未开**（`PREEMPT_LAZY=y`，lazy 模型；无 `PREEMPT_RT/DYNAMIC`）、`IRQ_FORCED_THREADING=y`、**`CPU_IDLE` 未开**、**`PSI` 未开**、`RPS/RFS/XPS=y`、`MEMCG=y`、`CFS_BANDWIDTH=y`、`RT_GROUP_SCHED=y`、`SCHED_AUTOGROUP` 关（`cfg:`）【已核实】。
- IRQ 映射已存在且是确定性的：`airoha_eth` bank0 → CPU0/CPU1，`mt76-npu` `.0`→CPU2、`.1`→CPU3，`mt7996e` 0000/0002 与 `1fb70000.crypto` → CPU2/CPU3，其余散落到 CPU2/3；不可搬的 MSI 走父 PCIe IRQ（`irqaff:`）【已核实】。
- 启动参数无 `isolcpus`/`nohz_full`/`rcu_nocbs`（`an7581-gemtek_xr1710g-ubi.dts:16` 只有 console/ubi/rootwait）【已核实】。
- 热：`cpu-thermal` passive 95 ℃（4 核同时降温，cpufreq cooling）、hot 105 ℃、critical 120 ℃；polling 1 s/5 s；另有 `cpu-die-thermal` 0.5 s/2 s（`an7581.dtsi:376-450`）。`airoha-fan-monitor` 在位【已核实】。

### 2.2 结论：保留全部 4 核调度，不做隔离
| 方案 | 结论 | 理由 |
|---|---|---|
| `isolcpus=3` + 专用“AI/服务核”（r3b:261 曾建议） | **不采用** | ①AI 已去掉，隔离核没有专属负载；②irqaff 把 `mt76-npu .1` 与 **EIP93 加密**钉在 CPU3，隔离后该核的 softirq 无 helper 可迁，延迟反而更差；③isocpus 不移 IRQ，只移可运行任务，会得到“一半隔离、一半照样打断”的坏组合；④丢掉 25% 控制面突发容量与单核 1.4 GHz 余量 |
| `nohz_full=…` | **不采用** | 需 `CPU_IDLE`/隔离配套；当前 `NO_HZ_IDLE` 已在空闲停 tick，收益只剩“单任务核少 tick”，而数据面本就不在 CPU 上；C-state 不存在，驻留统计也无从谈起 |
| `rcu_nocbs=…` | **不采用** | clean 档整机 busy 仅 6.25 M cycles/s，RCU callback 占比可忽略；先把测量做出来，再谈卸载（B0c 加 `rcu` 归因） |
| 全 4 核调度 + IRQ affinity + cgroup + SCHED_IDLE | **采用** | 与 ZC0 相容：CPU 无逐包工作，只需保证 IRQ/softirq/控制线程的低尾延迟与峰值余量 |

### 2.3 核职责建议（不改 irqaff 的确定性映射）

| 核 | 主职责 | 允许的负载 | 禁止 |
|---|---|---|---|
| CPU0 | 管理面主干：netifd/ubus/logd/LuCI/SSH/procd + `airoha_eth` bank0 IRQ | P0 服务、短突发 | 批处理、pcap 归档、任何忙等 |
| CPU1 | 控制面 worker：nft/conntrack 慢路径、路由守护、DNS/DHCP、FOE 表管理 | P0/P1，突发 ≤1 核 200 ms | 长时间 >70% 占用 |
| CPU2 | 网络 IRQ/NPU/WiFi 主力（`mt76-npu .0`、`mt7996e` 0000）：软中断 + 首包/异常处理 | P0 中断/softirq、代理短任务 | 后台批处理、AI/索引（v3 已删除） |
| CPU3 | WiFi/加密 IRQ（`mt76-npu .1`、`crypto`）+ 用户态载荷（WireGuard/TLS/dae）+ 弹性突发核 | P1 载荷、P2 批处理仅在 SCHED_IDLE | 长期绑死；不得再被“专用核”名义隔离 |

> 说明：上表是**默认建议**，不改 irqaff；若 B0m 实测 CPU1 因 `nft` 规则链出现 softirq 挤压，可把 `airoha_eth` bank0 的 `first_shared` 调为 1（让 QDMA IRQ 全落 CPU1–3），属**配置改动 + 待实测项**，不作为 v3 默认。

### 2.4 IRQ / RPS / RFS 建议
- **IRQ**：沿用 `qdma-irq-affinity`；新增两条约束——①clean 档 IRQ ≤100/s 是 v2 门禁（v2:162），但 100 IRQ/s ×（5–20 µs 唤醒+处理）= 0.0005–0.002 CPU-s/s【强推算；单次唤醒成本 5–20 µs 为【待实测】】，**已占 clean 预算 6–25%**，建议 clean 目标 ≤20/s，100/s 只作红线；②不允许把 IRQ 全压到 CPU0（r5b:123 已列为反模式）。
- **RPS**：默认 **关**（`/sys/class/net/<if>/queues/rx-*/rps_cpus=0`）。PPE/FOE 已把已知流 0-CPU 直通，进栈的只有首包/异常/未卸载流；开 RPS 等于为慢路径每包加 IPI，与本方案目标相反。仅在 B0m 观察到**单核 softirq backlog 持续 >0** 时，按网卡把 `rps_cpus` 设到 CPU2/3（避开 CPU0），并复测 p99 与 IRQ 成本。
- **RFS**：同理默认关；`RFS_ACCEL` 依赖 RPS，不开 RPS 即无意义。**XPS** 可保留默认，建议把代理/隧道出口 TX 队列显式绑到 CPU1（配置项，待实测）。
- **中断合并**：`ethtool -C` 与 NAPI 合并参数在 `airoha_eth`/`mt76` 上的可用性【待实测】；先测，不要凭经验改。

### 2.5 任务编排（OpenWrt 侧可落地的部分）
- cgroup v2（`MEMCG=y`/`CFS_BANDWIDTH=y` 已核实；需 init 脚本自建，r5b:217）：
  - `sys.slice`：`cpu.weight=1000`，承载 netifd/ubus/logd/hostapd/dnsmasq/odhcpd/dropbear/fan-monitor；`memory.min/low` 保底，`oom_score_adj=-900~-700`（r5b:299）。
  - `ctl.slice`：`cpu.weight=300`、`cpu.max=150000 100000`（≤1.5 核）承载 dae/WG/TLS/路由守护；超限排队而非抢 P0。
  - `obs.slice`：pcap/遥测归档，`cpu.max=25000 100000`（≤25% 单核）+ `SCHED_IDLE`+`ionice -c3`。
  - `batch.slice`：AOT 编译/日志 rollup/OTA 校验，`cpu.max=25000 100000`，仅低载窗口（r5b:218-219 同款）。
- 定时器合并：管理/观测定时器统一到 100 ms 网格、最低 1 Hz；NPU 事件按“≥64 条或 ≥10 ms”批量通知（v2:507），禁止逐包 doorbell。
- 唤醒预算：NPU→host 唤醒 ≤10 次/s（r3:213 口径）；每次唤醒成本按 50–200 µs 计入 `U_cp`。
- 不使用 `taskset` 把守护进程绑到 IRQ 核（r5b:122 已列为反模式）；亲和性只做“避开 + 让出”，不做“独占”。

---

## 3. 真正值得用 CPU 的高价值工作（收益 / 上界 / 是否与 NPU 重复 / 预算 / 停止条件）

> 判据沿用 v2 §6.1（v2:286）：帧不到 host、能免拷贝、需芯片私有状态 → NPU；需 MMU/GB 内存/NEON/字符串/文件系统 → CPU；PPE 能 0-CPU 完成 → PPE。
>
> 等级：归属与上限为 **【已核实】/【强推算】**（逐项见“收益与上界”列引用的 v2/r1b/r2b/r3b）；毫秒/周期成本一律为 **【强推算】**，实机未测；停用条件为方案决定。

| # | 工作 | 归属 | CPU 预算（常态/突发） | 收益与上界 | 与 NPU 是否重复 | 优先级 | 何时不该再塞（停止条件） |
|---:|---|---|---|---|---|---|---|
| 1 | nftables/conntrack 慢路径 | CPU | ZC0 下 0 cycles/pkt；conntrack/NAT 慢路径 4 000–8 000 cycles/pkt、+nft/隧道 10 000–20 000（r3b:71-72）【强推算】 | 只处理 FOE miss/异常；上界=慢路径流量占比 | 不重复（NPU 只做 ACL/热片，不做规则链） | P0 | FOE 命中 <99.9%，或慢路径包 >1% 时先查 FOE/表项，不加规则 |
| 2 | banIP/大表、L7/IPS 判决 | CPU | 更新/查询 200–350 cycles/次（1 M 项哈希，r2b:68）【强推算】 | 全量匹配只有 host 做得起；上界 nft set 200 MB、conntrack 262 k 流（r1b:197-198,119）【已核实】 | NPU 只保留 ≤100 KiB 热片（v2:255） | P1 | set >200 MB、批量更新使 B3 p99 >+1 ms、或写 Flash |
| 3 | 路由守护（BGP/OSPF/Babel/VRRP） | CPU | 事件驱动，≤0.5% 单核【待实测】 | 动态路由/多宿主能力；上界为更新速率 | 不重复（NPU 无 MMU/进程模型，v2:358） | P2 | 更新 >50/s 持续 1 min，或表 >32 MB → 收敛策略降级为静态 |
| 4 | WireGuard / ChaCha20 | CPU（NEON） | 340–400 MB/s/核 ⇒ **每 Gbps ≈0.31–0.37 核**（r1b:53；r3b:51 聚合 1–3 Gbps）【强推算】 | 加密是 A53 的强项；上界=4 核 × ~0.4 GB/s | 不重复；**NPU 不做**（无 AES/SHA/NEON，v2:359） | P1 | WG 聚合 >3 Gbps 或占用 >50% 集群 → 降速/改用 SOE IPsec，不加核 |
| 5 | IPsec/ESP | SOE（CPU 仅 IKE） | ESP 载荷 0 ARM cycles；IKE 事件驱动 | 硬件加解密；上界=SOE 吞吐【待实测】 | 不重复；NPU 既不驱动 SOE 也不做 ESP（v2:345,88） | P0 | 算法不被 SOE 覆盖时回落 A53 并计入预算；不得回落 NPU |
| 6 | 用户态 TLS（LuCI/管理/出站） | CPU | 记录层 0.5–2 ms/4 KB–16 KB；全握手 8–25 ms、复用 1–3 ms（r5b:181-182）【强推算】 | 控制面必需；上界=握手率 × 单次成本 | 不重复；**NPU 不卸载 TLS**（v2:796,885） | P1 | 新握手 >20/s 时先上会话复用/PSK，不是加 CPU |
| 7 | DNS/DHCP | CPU | 每查询 ≤0.5 ms【待实测】；100 qps ≈≤5% 单核 | 局域网基础服务；`dnsmasq`（非 full）与 `odhcpd-ipv6only` 已选（`.config`） | 不重复 | P0 | 查询 >500 qps 或缓存命中低 → 改上游/缓存策略 |
| 8 | 透明代理（dae 等） | CPU（可选） | 等同慢路径 10 000–20 000 cycles/pkt；仅对 mark/VLAN 子集 | 分流/广告过滤；上界=被代理流量占比 × `c_base` | 不重复（NPU 无 L7/字符串栈）；但**会破坏被代理流的 ZC0** | P1（可选） | 被代理流量 >5%、B3 p99 +5%、或需要全量代理 → 明确降级口径后再开 |
| 9 | pcap/telemetry 归档 | CPU（NPU 采样） | 采样 1/N；固定环 64–128 MB（v2:453）；≤0.5–1% 单核【待实测】 | 10G 全量 256 MB 仅 0.2 s（r1b:115）【强推算】⇒ 只能采样+长存；上界=磁盘/环 | NPU 出 µs 级样本，host 归档分析（不重复，r2b:107） | P2 | `pgsteal/allocstall` 出现、采样丢失 >1%、或与 B0 窗口重叠 |
| 10 | AOT 策略编译 | CPU 编译 / NPU 执行 | 秒级/次，只在策略变更时 | 把策略变可执行表项；上界=变更窗口 | 不重复（NPU 只执行沙箱，v2:498,353） | P2 | 编译延迟 >变更窗口，或 AOT 4 槽已满（v2:417） |
| 11 | FOE/流表管理（建流、老化对账） | CPU（NPU 写 FOE 为 P1） | `c_flow`≈20 000 cycles/流（ARM）【强推算】；5 Mpps 下 `c_total=1.30+F·0.004`（F 为新流/s）；`c_total≤0.5` 不再作为 v3 门禁，F=175 时≈2.0 | 高 churn 是唯一能吃掉整机预算的项 | **不重复但边界敏感**：NPU 写 FOE 未验证（v2:926） | P0 | F 超目标且未上 NPU 装表 → 如实报告 `c_total`，不用 idle 掩盖 |
| 12 | 大表查询/会话状态 | CPU | 1 M 项 ≈200–350 cycles（0.15–0.26 µs，r2b:68）【强推算】 | host 比 NPU uncached 快 3–4×（584–760 cycles） | NPU 只做 ≤4 k 活跃流热片 | P1 | 查询 >10 k/s 持续打满一核 → 分层/加缓存，不加核 |
| 13 | 日志/审计 rollup | CPU | fsync 0.5–2 ms/批（r5b:188）；≤0.3% 单核 | 可观测性与取证；上界=dirty≤10% | 不重复 | P1 | dirty >10%、写放大升高、或日志量使 p99 抖动 |
| 14 | 固件更新/OTA | CPU | 分钟级、仅维护窗口 | 版本一致性；上界=镜像大小/带宽 | 不重复 | P2 | B0/B1/B3 窗口内禁止；测试期不写 Flash |
| 15 | 风扇/热监控、管理面 | CPU | 1 Hz 级，<0.01% 单核 | 防止热降频与失控 | 不重复 | P0 | 不得为省 CPU 降采样率到失去保护 |

**明确“CPU 不做、也不许 NPU 顶替”的事**：逐包转发/NAT/隧道（PPE）；AQM/L4S/ACL/BA/refill/TX Done/遥测累加（NPU）；载荷加密（SOE/A53）；TLS（A53）；AI 推理、RAG/embedding、LLM（v3 去掉）；NPU 写 FOE（P1 未证）；把 IPsec 塞进 NPU（无加密单元）。

**总量约束**：把上表按 P0（≈0.005）→ P1（+0.10）→ P2（+0.29）叠加 ≈0.40 CPU-s/s，即混合档上限（10% 集群）；压力档另有自己的 40% 硬顶。**任何时候留给中断/softirq/p99 的余量 ≥60% 集群**。

---

## 4. CPU 门禁指标（数据面 + 控制面双口径）

### 4.1 指标定义
| 类别 | 指标 | 定义/采集 | 备注 |
|---|---|---|---|
| 数据面 | ZC0、`c_dp`、`W_cpu`、IRQ/s | 沿用 v2 §3.1/§3.5（v2:112-120,170-177）：`perf stat -a -e cycles,instructions,cpu-clock,context-switches`、`irq:softirq_entry`、包数守恒 | 不漏报、不换口径 |
| 控制面 | **`U_cp`**（CPU-s/s） | `Δ(Σ非 idle 非 steal jiffies)/Δwall×USER_HZ`；按 cgroup 分账（sys/ctl/obs/batch） | 1.0=一个核；集群上限 4.0 |
| 控制面 | **`U_cp^eff`**（有效） | 只计白名单工作且有产出（事件/包/查询/归档）+ 必要 IRQ/softirq；clean 白名单 P0，混合 P0/P1+dae/obs，压力 P0/P1/P2+编译/OTA；忙等/自旋/空轮询计 0 | 防“用 busy 冒充利用” |
| 每核 | busy/idle p50/p95/max | `/proc/stat` 逐核（USER_HZ 100 ⇒ 10 ms 粒度，只用于占比）；细粒度用 `perf stat -C`【待实测】 | 逐核数据本仓库尚无采集（【待实测】） |
| 延迟 | 调度 p99 | `cyclictest`（需加 `rt-tests`，当前未选）或 `perf sched latency`（`perf=m` 需装） | 阈值先给初值、B0c 标定 |
| 中断 | 硬/软中断占比 | `/proc/interrupts` 与 `/proc/softirqs` 增量（**不用 `/proc/stat` 的 irq/softirq 字段，10 ms 粒度太粗**） | softirq/(hard+soft) |
| 压力 | PSI | `CONFIG_PSI` **未编译**（已核实）⇒ 不可采集；替代：`ksoftirqd` CPU%、`softnet_stat` 第 3 列 backlog、`allocstall`、调度 p99 | v3 建议重编 `CONFIG_PSI=y`（零热路径成本，ZC0 不受影响） |
| 频率/热 | 实际频率、降频计数、温度 | `cpufreq` `time_in_state`/`scaling_cur_freq`、thermal zone、`cpu-thermal` 事件 | 1.4 GHz 单核不进基线 |
| 余量 | 峰值余量 | `1 − max(1 s 窗口 U_cp)/4` | clean ≥99.8%，混合 ≥90%，压力 ≥60% |

### 4.2 三档阈值（相对同机基线与 v2 既有门禁）
> 阈值来源：引用 v2/r1b 的为【已核实】门禁；`U_cp`、调度 p99、单核 p95 为 v3 提议值，须由 B0c/B0m/B0p 标定【待实测】。

| 档 | 场景（B0c/B0m/B0p 见 §4.3） | 通过阈值 | 失败动作 |
|---|---|---|---|
| **clean** | 无 AI、无云、无代理；仅基础服务 + 已建流 ZC0 | `c_dp≤0.05`（256B+ACL/L4S≤0.10）；`W_cpu≤1e-5/包`；IRQ ≤100/s（建议 ≤20/s）；**`U_cp≤0.008`（idle≥99.8%，只承诺 ZC0 时 ≤0.02/99.5%）**；单核均值 ≤2%；调度 p99 ≤200 µs【待标定】；温度 ≤75 ℃、零降频 | 回到 v2 P1 门禁；先修 IRQ/定时器，不动数据面 |
| **混合** | + dae 5% 流量 + DNS 100 qps + 观测归档 + 风扇 | `U_cp≤0.40`（10% 集群）；集群 idle ≥90%；单核 p95 ≤50%；调度 p99 ≤500 µs；B1 ≥基线−2%、B3 p99 ≤+5%（r1b:222）；`c_dp` 不变 | 先停 obs.slice，再降 dae 占比；记录 A/B |
| **压力** | + 策略编译 + 全量采样 + OTA 校验（维护窗口） | `U_cp≤1.60`（40%）；单核 >85% 的时长 <5%/10 min（r1b:225）；调度 p99 ≤1.5 ms【待标定】；峰值余量 ≥60%；允许 B1 −5%/B3 +10 ms，但**此窗口不许宣称 ZC0/1e5×** | kill batch.slice；SCHED_IDLE 保证 P0 先跑；超限即回混合档 |

> **不唯 100% 论，也不让 idle 当唯一指标**：clean 档用 idle 证明“没被偷唤醒”，混合/压力档用 `U_cp^eff` + p99 + 余量证明“加的是有效工作且没伤尾延迟”。**100% busy 一律判失败**。

**未归因忙时门槛**：`U_cp − U_cp^eff` 在 clean/混合/压力档分别 ≤0.002/0.03/0.12 CPU-s/s；超过即查自旋、空轮询、重复扫描或遗漏的白名单项，不得用“工作很多”解释。

### 4.3 具体实验与回滚

> **测试工具前提**：当前镜像 `perf`、`iperf3` 为 `=m`，`rt-tests`/`cyclictest` 无包；以下实验由测试镜像加包或主机侧采集完成，生产镜像不增加常驻工具。

1. **B0c（clean）**：禁 AI/云/dae；1000 条已建流、1518B 与 256B 各 10 min，`perf` 3 次；同时采逐核 `/proc/stat`、`/proc/interrupts`、`/proc/softirqs`、thermal。判据=§4.2 clean。对应 v2 B0（v2:842）的 CPU 子集。
2. **B0c-idle**：夜间 7.5 h 空载复测 `/proc/uptime`，复现 H_total≈6.25 M 与 99.884%（v2:139、r3b:30）。**这是去 AI 后唯一需要“重测”的基线**。
3. **B0m（混合）**：dae 代理 5% 流量 + 100 qps DNS + 采样归档 + 一次策略编译；3×10 min A/B（开/关 dae）；判据含 B1/B3 与 `U_cp`。
4. **B0p（压力）**：编译 + OTA + 全量采样并发 10 min；观测单核 >85% 时长、p99、余量；**允许退化但不许崩溃**；结束后 10 min 内回到混合档。
5. **归因**：2×2 消融沿用 v2（FOE/NPU on-off，v2:172）；CPU 侧追加 `{dae on/off}×{obs on/off}`，证明 `U_cp` 增量归属。
6. **回滚**：所有改动只在 cgroup 配置/init 脚本/内核 `.config`（PSI）；RAM-only 启动 + UCI 快照；回滚=停 slice/恢复配置/重新烧 RAM 镜像；**不写 Flash、不 git commit**。

---

## 5. 频率与功耗

- **基线**：`boost=1`、`max_freq=1350000`、`performance` governor（`cpufreq:`、r1b:23）。v3 四核基线就是 1.35 GHz；**1.4 GHz 仅单核/应力测试后**，不进任何门禁（v2:44、r3b:23-25）。
- **governor**：保持 `performance`。理由：clean 档 99.8% 时间在 WFI，DVFS 只能省“忙时的动态功耗”（4 核满载 0.35–0.70 W，r3b:15/27）【强推算】，**常态节省 ≤0.1 W**【强推算】；而 `schedutil/ondemand` 会引入升降频抖动，使 `c_base` 复现性变差（r3b:55-63 已说主频对 cycles/pkt 的影响是 ±10% 级）。`cpufreq-tuning` 当前只调 ondemand 参数、不改 governor，保持现状即可【已核实】。
- **cpuidle**：`CONFIG_CPU_IDLE` 未编译、DTS 无 `idle-states`【已核实】⇒ 当前只有架构 WFI，**没有 C-state、没有 residency 统计**。因此：①不得报“deep idle 驻留”；②可选做“打开 `CPU_IDLE` + 补 idle-states”的**仪表化实验**，但必须先证明不增加 NPU/WiFi 唤醒延迟（【待实测】）；③ZC0 不依赖它。
- **thermal**：保留 95/105/120 ℃ trip 与 4 核 cooling map（`an7581.dtsi:376-450`）【已核实】；建议新增**用户态预警**（80 ℃ 暂停 batch.slice、85 ℃ 停 obs），不改 trip。禁止关热保护换频率。
- **是否锁频**：仅在这些条件成立时锁——①同一脚本多次 `c_base` 漂移 >±10%，锁 `max=1350000`+performance 并记录每次实际频率；②4 核持续负载实测降到 1.2–1.3 GHz（turbo droop，cpufreq 注释与 r3b:24 已预警）⇒ **不许反向超频**，只能“记录实际频率 + 按实测频率折算 cycles”，必要时降到 1.2 GHz 换复现性（接受 −11% 算力）；③1.4 GHz 永不锁。
- **避免无意义升频/占核**：禁止忙等与 <1 Hz 轮询；`SCHED_IDLE` + cgroup `cpu.max` 限批处理；NPU 事件批量通知（v2:507）；管理定时器 100 ms 网格；不为“看起来忙”跑 `yes`/空转基准。
- **功耗账**：去掉 AI 的常态节省 ≈ 0.005 CPU-s/s × 0.1755 W/核 ≈ **0.9 mW** 量级（28 nm 0.13 mW/MHz/核，r3b:27）【强推算】，1B 一次 100–512 CPU-s ≈ 18–90 J【强推算】；**真正回收的是延迟余量、RSS 与热预算，不是瓦数**。整机功耗必须墙插实测（v2:166），不得由“CPU 0”推出 1e5×。

---

## 6. v3 摘要（可直接进正文）+ 待实测清单

### 6.1 10–15 行结论
1. 去 AI 回收的是**计划预算**而非现有进程：树内无 `xr-ai-gw`/RAG/embedding/LLM/M4 实现【已核实】；默认关=0 anon、0 CPU。
2. 常驻网关 0.002–0.005 CPU-s/s，已占 clean 档（0.008）的 25–63%；1B 一次 100–512 CPU-s ≈ clean 档 3.5–17.8 h 全部预算【强推算】。
3. 全关后实测基线已存在：7.5 h idle 99.884%、H_total≈6.25 M cycles/s（0.116% 集群）【已核实】（v2:139 / r3b:30）——**这就是“CPU 利用率低是成绩”的数字证据**。
4. **不保留 L1 检索档**：BM25/RAG 索引服务不进入 v3；已有 LuCI/ubus/文档查询保持原实现。
5. 4 核全部保留调度：**不用 isolcpus/nohz_full/rcu_nocbs**；IRQ affinity 沿用 `qdma-irq-affinity`，RPS/RFS 默认关。
6. 核职责：CPU0 管理面、CPU1 控制面 worker、CPU2 网络/WiFi/NPU IRQ、CPU3 加密/WiFi IRQ+载荷+弹性；不绑死、不隔离。
7. cgroup v2 四分账：sys/ctl/obs/batch；batch 一律 `SCHED_IDLE`+`cpu.max≤25%`；定时器 100 ms 网格。
8. CPU 只做不可替代的事：nft/conntrack 慢路径、banIP/L7、路由、WG/TLS、DNS/DHCP、观测归档、AOT 编译、FOE 表管理；**IPsec 归 SOE、逐包归 PPE、AQM/ACL 归 NPU**。
9. 门禁双边：`c_dp≤0.05`/ZC0/IRQ 不变【已核实】；新增 `U_cp≤0.008/0.40/1.60`（clean/混合/压力）+ 每核 p95 + 调度 p99 + 峰值余量 ≥60%【待标定】。
10. **不以 100% 为目标**：压力档也只到 40% 集群，留 60% 给突发与尾延迟；100% busy 判失败。
11. 频率保持 1.35 GHz + performance【已核实】；1.4 只单核【已核实·板级注释】；锁频仅在复现性/降频证据成立时做。
12. `CONFIG_PSI`/`CONFIG_CPU_IDLE` 未编译、DTS 无 idle-states ⇒ PSI 与 C-state 门禁当前不可采；v3 要么重编 `PSI=y`，要么用 ksoftirqd/backlog/allocstall 替代。
13. 每项工作都有“停止条件”（§3 末列）；最先该停的是：FOE 命中下降时加规则、被代理流量超 5% 还开 dae、批处理与 B0 同窗。
14. 待实测清单见 §6.2；在它完成前，v3 只承诺“clean 档与 v2 相同 + 控制面预算化”，不承诺任何新的利用率数字。

### 6.2 待实测清单（全部禁止编造结果）
| 优先级 | 项 | 影响 | 测法/判据 |
|---|---|---|---|
| P0 | 逐核 busy/idle 与 softirq 分布（当前仓库无采集） | 核职责与 RPS 决策 | `/proc/stat`+`/proc/softirqs`+`perf stat -C`，B0c 3×10 min |
| P0 | B0c/B0m/B0p 三档 `U_cp` 与调度 p99 | §4.2 阈值标定 | 需装 `perf`（现 `=m`）与 `rt-tests`（未选）；阈值先按初值跑，再收紧 |
| P0 | 4 核满载 30 min 的实际频率/温度/降频 | 1.35 是否可持续 | `time_in_state`+thermal zone+风扇曲线；对照 cpufreq 注释的 45–47 ℃ |
| P1 | `CONFIG_PSI=y` 重编后的 PSI 开销与可用性 | 内存/调度门禁 | A/B 空载与混合档，确认 ZC0 与 IRQ 不变 |
| P1 | IRQ 实测速率与每次唤醒成本（clean 档） | clean 余量 6–25% 的归属 | `/proc/interrupts` 增量 + `irq:softirq_entry` 前后打点 |
| P1 | dae/透明代理的 `c_base` 与 ZC0 破坏范围 | 是否保留代理档 | 代理 5% 流量 A/B；计 `c_dp` 与 B3 p99 |
| P1 | `ethtool -C`/NAPI 合并可用性（airoha_eth/mt76） | 中断成本 | 逐档调参 + 丢包/p99 |
| P2 | `CPU_IDLE`+idle-states 可行性与唤醒延迟 | 是否值得仪表化 | RAM-only 构建 A/B；NPU/WiFi 唤醒延迟不增 |
| P2 | cgroup v2 在 procd 下的建组/`cpu.max`/`memory.max` 生效 | 任务编排 | 脚本化建组 + 压测 `memory.events`（r5b:368 同款） |
| P2 | 大表查询/banIP 更新对 p99 的影响 | P1 预算 0.10 | 1 M/10 M 条 set 更新 A/B |
| P2 | 1.4 GHz 单核应力（仅记录，不进基线） | 单核余量 | 单核 30 min + Vcore droop 观察（cpufreq 注释已警示） |
