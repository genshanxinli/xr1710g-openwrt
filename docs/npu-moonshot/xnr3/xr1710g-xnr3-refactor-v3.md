# XR1710G NPU 重构方案 v3.0（XNR-3）

> **副标题**：全域卸载 · ZC0/ZC1/ZC2 口径 · 可验收的 10 万倍 · 2 GB 有效利用率最大化  
> **平台**：Gemtek XR1710G（Airoha AN7581GT，4×Cortex-A53，板级 1.35 GHz turbo，2 GiB DDR4-2666，MT7996 Wi-Fi 7，2×10G RTL8261BE，512 MiB SPI-NAND/UBI 439 MiB，无 USB）  
> **日期**：2026-12-16　**状态**：设计定稿；所有性能/内存数字待 XR1710G 同机 HIL；**Zero-CPU Certificate 当前 = FAIL/未签发**  
> **权威性**：整合 v3 六份子报告（[`reports/t1…t6`](reports/)）与 [`reports/mem_budget.py`](reports/mem_budget.py)，并校准 v2/源码/实机证据；与子报告冲突处以 **附录 A** 为准。  
> **硬条件**：4×A53@1.35 GHz（板级 `cpufreq: boost=1,max_freq=1350000`；1.2 GHz 为 nominal，1.4 GHz 不进四核基线）；2 GB DRAM；8×RV32IMAC NPU@~800 MHz（固件查表自报，待墙钟标定）；NPU 仅直接寻址低 1 GiB 窗。

---

## 0. 一页结论

1. **NPU 的定位**：有状态数据面协处理器，不是通用 CPU、不是 AI 加速器。8×RV32IMAC@~800 MHz 无 MMU/FPU/NEON/加密/SIMD；10G 线速的底座是双 PPE FOE（16K 表项）+ QDMA。**有线已知流直走 PPE，只有 Wi-Fi/隧道/显式绑定到 Bridge 的流走 NPU**；PPE/SOE/EIP93 的功劳不能记到 NPU。
2. **四项任务结论**：
   - **任务 1（利用全景）**：v3 重编 **18 类 153 条**（v2 的“58 条”经复核不成立，r1 表内实际 77 条含重复/不适用；153 条也含映射/证伪/研究项，不等于 153 项已实现）。可依赖主干：PPE 0-CPU 已知流转发、NPU Wi-Fi RX/TX/BA/RRO/eMLSR、Bridge 4-Patch/隧道/分片、L4S/AQM/ACL、遥测/TR-471、AOT、W3 自愈、Host Adaptor。
   - **任务 2（未开发能力）**：44 候选 → **14 个 Top**，10 个为 v2 未提新点：T1 FOE flow-master（研究）、T2 软件在环 4-Patch、T3 AOT 数据面与特权提交代理、T4 无状态控制面自源模板、T5 Bridge 全局缓冲配额、T6 黑匣子快照、T7 A53 idle NPU 值守、T8 PMP 隔离、T9 CPU-local 定时器、T10 HW mutex NOTIFY、T11 外设端口只读普查、T12 PPE 运行期治理、T13 Host 批量化、T14 TDMA 第二出口。
   - **任务 3（10 万倍/效率/CPU 0）**：**仅在稳态 FOE-hit 数据面每包可归因 ARM 周期 `c_dp` 及同口径 CPU 动态能耗上成立**：同机 `c_base≥5,000 cycles/pkt` 且 `c_dp≤0.05` → ≥10^5×。整机 `c_total = c_dp + s_slow·c_base + F·c_flow/pps + Λ_ctl·c_ctl/pps + H_total/pps` 必须单独报告；实测 H_total≈6.25M cycles/s 下，5 Mpps、F=0、无控制事件也约 **1.30 cycles/pkt（≈3.8×10³×）**，64B 线速约 **0.47（≈1.06×10⁴×）**。整机吞吐/整机每焦耳效率/绝对 0 指令 0 功耗均不承诺 1e5×；墙插效率提升为低个位数百分比量级。
   - **任务 4（2 GB 拉满）**：DTS no-map 精确 **182.09 MiB**；内核/DTB/vmemmap/SWIOTLB 等约 44 MiB；`MemTotal` 预算 **≈1,822 MiB**（不是 v2 的 1,866；XR 实机 meminfo 为准）。`Cached` 含 Shmem，真文件缓存受 439 MiB UBI 限制（≤约 420 MiB），故 v2 的 `Cached≥933 + MemFree≤55` 不可诚实同时成立。v3 给出 A/B/C 默认档，并新增 **A-max/B-max 拉满档**：有界取证/采样环 1,175/907 MiB，MemFree≈55 MiB，物理占用 **97.0%**，MemAvailable 约 **372/319 MiB（≥300 硬底）**；不伪造 cache、不写 NAND 凑缓存；必须有真实消费者且环可紧急收缩。
3. **CPU=0 四级定义**：**ZC0 数据面**=已建流 FOE-hit 每包 0 ARM 指令/0 唤醒/0 数据面 IRQ/0 skb；**ZC1 控制面按需**=事件/批/租约到期才唤醒，批量门铃+Q8 聚合，`d_ctl`/`Λ_ctl` 可测（不是 0）；**ZC2 clean-idle**=clean 档 `I_task≥99.8–99.9%`，启用 CPU_IDLE/PSCI 后进一步要求 `I_lp` 与墙插 A/B（当前 `CPU_IDLE/SUSPEND/PSI` 未开、DTS 无 idle-states，只能证 `I_task`，不能签深度低功耗）；**绝对零（ZC3）**=0 指令/0 功耗，物理不成立。**新流自主安装（flow-master）单独列为可选 `ZC-flow`（P1 研究）**：当前仅 host 构造 80 B 表项 + HWNAT_API mailbox → NPU 写入，不是自主装流。
4. **v3 默认裁剪运行时 AI**：NPU 微 AI、本地 LLM/RAG、云网关全部不进默认镜像与 ZC/1e5× 验收；Hart6 只遥测+AOT；1 MiB Arena 地址空闲但未实现→冻结；B11 做零 AI 镜像断言。C 档“夜间 1B”仅隔离维护窗口压力表（768 MiB 权重无法存进 439 MiB UBI，只能 RAM/网络加载），默认关闭。
5. **六个重构动作**：① 重新校准基线（MemTotal≈1822、L2 按 256 KiB 保守、EAGLE Data SRAM 10,592 B、image 95,292 B、800 MHz 待标定、7.5 h idle 99.884% 非 clean）；② 补内核 PM/观测前置（CPU_IDLE+PSCI+DT idle-states、PSI 或替代、cgroup2；不启 SUSPEND）；③ 新增受控 MIB transport，唤醒休眠固件能力（AN7581 紧凑 AQM 24 KiB、FastTable 16 KiB、tunnel_ext 7.5 KiB、AOT）；④ 停止新增 SRAM 表（Buffer 余 4,512 B；Data SRAM 低 32 KiB 按已满）；⑤ 数据面按 H/N/C/M 四平面归位；⑥ Zero-CPU Certificate 证书化验收（当前 FAIL）。
6. **一句话架构**：**PPE 转已知流，NPU 管有状态 Wi-Fi/慢路径，EIP-93 管可用的 ESP 数学，A53 只做按需服务；有界内存做工作集，有界环吃满 2 GB，所有承诺由同机证书签字。**

---

## 1. 硬条件与事实基线（v3 重新校准）

### 1.1 平台与运行配置

| 维度 | v3 事实 | 证据/口径 |
|---|---|---|
| 主控 | 4×Cortex-A53；nominal 上限 1.2 GHz，1.25/1.3/1.35/1.4 GHz 为 turbo OPP；板级 `cpufreq` 配 `boost=1, max_freq=1350000`，启动先 1.2 GHz，`cpufreq-tuning`（START=50）放开到 1.35 GHz；板级注释：1.35 GHz 四核持续 PASS（45–47 ℃），1.4 GHz 仅单核/需应力测试，不进四核基线。用户硬条件按 1.35 GHz。 | `an7581.dtsi:77-164,178-280`；`etc/config/cpufreq`；`etc/init.d/cpufreq-tuning`；t5 #2–#5 |
| governor | `CONFIG_CPU_FREQ_DEFAULT_GOV_PERFORMANCE=y`；ondemand 分支在现网不生效；`HZ=250`、`NO_HZ_IDLE=y` | 目标内核 `.config:605,611,614`；t5 #4–#5 |
| L2 | DTS 写 512 KiB；U-Boot/启动日志为 `L2C_type:256K_L2C+256K_SRAM`、L2U 256 KiB。**按 256 KiB 保守，待 HIL 并修 DTS** | `an7581.dtsi:157-162`；`hil-phase1-boot.log:115-118`；t4 §4.5；t5 #1 |
| DRAM | 2 GiB DDR4-2666（ESMT M16U8G16512A；理论峰值约 5.33 GB/s，16-bit 单颗，待 `mbw`） | t6 §1.6；t4 §3.3 |
| 闪存/接口 | 512 MiB SPI-NAND，UBI 约 439 MiB（rootfs 后约 420 MiB 可写层）；无 USB | t4 §0/§2.1；t6 |
| NPU | 8×RV32IMAC，裸机 M 态，无 MMU/FPU/NEON/加密/向量；`clock_hz=800000000` 是固件读 `0x1FA201FC` 查表 `{800,750,720,600}/div` 自报，无 PLL 原值、无墙钟标定；`delay_us` 硬编码 800 cycles/µs | `npu_timer.c:121-152,206`；`live2_npu.txt`；t5 #15/#49 |
| NPU 可见地址 | 直接寻址低 1 GiB `0x80000000–0xBFFFFFFF`；高 1 GiB 别名低 1 GiB（DTS 注释，待 HIL）；2 GB 板 SWIOTLB 落高半区（W1700K 日志 0xfd6b0000），mt76 包缓冲必须来自低窗 coherent pool，否则 bounce 损失约 22% host-path Wi-Fi TX（外部 RFC 测量） | `an7581.dtsi:62-69`；t6 §3.1/C9；t4 §1.4 |
| 连接 | MT7996 Wi-Fi 7（BE19000）；2×10G RTL8261BE + 2×1G switch；OpenWrt main 于 2026-11-24 合入；已知问题：10G USXGMII PCS 偶发 RX 校准失败“No FBCK Lock”，B1 前必须先过链路稳定门禁 | t6 §1.6/C8；t1 Q7 |

### 1.2 物理内存账本（精确值）

`no-map` 10 个节点/池：**190,935,040 B = 182.08984375 MiB**（ATF 2 + `npu_binary` 10 + ramoops 0.0625 + QDMA0 32 + QDMA1 16 + `npu_dma` 12 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_txbufid` 0.02734375 + `npu_ba` 2）。低 1 GiB 预留率 17.78%。

- **v2 的 1,866 MiB 错在哪**：`2048−182.09=1865.91 MiB` 只是扣 no-map 的上界，未扣内核镜像、DTB、vmemmap、SWIOTLB、早期页表等。本构建内核镜像净约 13.6 MiB（initmem 1 MiB 会归还）+ vmemmap 约 32 MiB + SWIOTLB 2 MiB + DTB/页表等，固定约 44 MiB。
- **同板族实测**：W1700K 启动日志 `Memory: 1865476K/2095100K available (... 226180K reserved)`；首个数字是打印时 `nr_free_pages()`≈1821.8 MiB，不是 MemTotal；按 `physpages−reserved` 推 totalram≈1,825 MiB，`free_initmem` 后约 1,826 MiB。**v3 预算取保守 `MemTotal=1,822 MiB`（XR 实测优先；若叠加差异可能再低 12–15 MiB）**。
- 恒等式：`2048 = no-map 182.09 + boot/kernel fixed 43.91 + MemTotal 1822.00`（预算基线，非最终实测）。

### 1.3 SRAM / DRAM 布局（v3 校准）

| 资源 | v3 事实 | 约束 |
|---|---|---|
| Buffer SRAM | 480 KiB=491,520 B；EAGLE 25 块实占 **487,008 B**，余 **4,512 B**（4 KiB guard 后 416 B）；type41 紧凑 AQM 24 KiB、type140 7.5 KiB 已占位 | **不新增任何 Buffer SRAM 表**；新状态进 DRAM 或复用字段；回收 type41 仅 P3 高风险实验 |
| Data SRAM | 物理 64 KiB；高 32 KiB 别名低 32 KiB 仅为源码注释/链接断言，**写读未做→待实测**；保守按低 32 KiB（0x3E900000–0x3E907FFF）规划；EAGLE `.data+.bss`=**10,592 B**（v2 的 15.9 KiB 是 KITE），到 OP_SCRATCH 还有 5,792 B 空隙 | 不把 5.8 KiB/高 32 KiB 当既有预算 |
| 固件 2 MiB 窗 | 当前 EAGLE image_end=0x8401743c（**95,292 B**，v2 的 53 KiB 过时）；8×16 KiB 栈至 **0x84037440**；到 AOT 0x84180000 空闲 1,346,496 B（1.284 MiB）；1 MiB Arena（0x84040000–0x84140000）地址空闲但固件/驱动未实现 | AI 裁撤后 Arena 冻结；AOT 4×32 KiB、TLM_RING 16 KiB、TR-471 4 KiB、共享窗 31,232 B、尾部 341,504 B 空闲 |
| 8 MiB 预留 | `npu_binary` 10 MiB 中 2 MiB 软件窗之外的 8 MiB（0x84200000–0x849FFFFF）未验证数据/取指；驱动 `max_size=2 MiB` | E1 写读/取指回环前不进预算；若证伪则 DTS 从 10→2 MiB，还给 Linux +8 MiB |
| `npu_dma` | 12 MiB 动态 coherent pool（alloc-ranges 0x91000000–0xBFFFFFFF，1 MiB 对齐）；mt76 `dev->dma_dev=npu->dev`，机制上占用该池；~10.7 MiB 占用来自外部 RFC 测量，**本机未实测**；余约 1.3 MiB | 不把 1.3 MiB 当既成可用；上游 RFC 提议 16 MiB pool（0xbf000000–0xbfffffff），采用则 MemTotal 再 -4 MiB；与 N6 64 MiB 重叠 16 MiB，N6 否决 |
| 其他 | AOT 4×32 KiB@0x84180000（1024 指令、256 B 包头、8000/120000 周期、Timer1 看门狗）；Timer2/3 空闲（PLIC 20/21 待实测）；32 硬件互斥锁（hart 字段 2-bit，Hart4–7 别名 0–3）；Q8 事件队列 | 新表不进 SRAM；AOT 不直接写 MMIO（T3 拟加特权提交代理） |

### 1.4 内核配置缺口（Gate-0）

| 配置 | 当前 | v3 裁决 |
|---|---|---|
| `CONFIG_PSI` | **未开**（无 `/proc/pressure`） | 重编 `PSI=y`（推荐），或正式改用 `MemAvailable+pgscan/pgsteal/allocstall/workingset_refault/kswapd+B1/B3` 替代；两条路径择一并写清 |
| `CPU_IDLE`/`ARM_PSCI_CPUIDLE`/DT idle-states | **未开/无 idle-states** | ZC2 前置：最小重编+补 DT idle-states（若 PSCI 支持），先只加不改 OPP/亲和；**不启 `CONFIG_SUSPEND`**；未过 B9 只签 ZC0+`I_task` |
| `SCHED_AUTOGROUP`/cgroup2 | 未开/OpenWrt 默认未挂载 cgroup2 | 用户态 init 挂 cgroup2，启用 memory/cpu 控制器；`memory.min/low/high/max` 可用（MEMCG=y） |
| THP/CMA/HUGETLBFS/KSM/DAMON | 全关 | 首版保持关（碎片/后台唤醒/静态预留/耗 CPU） |
| ZRAM/ZSWAP | 关 | 首版保持关；无 swap；压缩耗 A53 破坏 ZC0 |
| LRU_GEN/MEMCG/SLUB | 开 | 保持 MGLRU（mglru-tuning 0x7）；不默认开 SLUB_STATS/LRU_GEN_STATS |
| `CONFIG_DEVMEM` | **未开** | 用户态 `/dev/mem` 不可用；MIB helper 路径实际不通；新增受控 MIB 传输 |
| `NET_AIROHA_FLOW_STATS` | 未开 | 固件 `FLOW_STATS_SETUP` func4 未实现；不要期待 NPU 每流统计 |
| `INET_ESP_OFFLOAD` | 未开 | EIP93 只是 crypto API lookaside，不是 XFRM packet offload |
| `CRYPTO_USER_API_*` | 全关 | AF_ALG/cryptodev 用户态入口不存在；EIP93 主要服务内核 crypto API |
| 其他 | `HZ=250`、`NO_HZ_IDLE=y`、`NO_HZ_FULL=n`、`PREEMPT_LAZY=y`、`CGROUP_*` 可用 | `nohz_full/isolcpus` 仅可选实验，默认不加 |

### 1.5 其他硬件引擎

| 引擎 | 现状 | v3 用途 | 边界 |
|---|---|---|---|
| PPE/FOE | 双 PPE 共 16K（各 8192）；上游 nf flowtable hw offload 已并入；本地 HWNAT API 已接通；NPU 固件初始化 PPE（hash seed、ageing、parser、QDMA 端口） | 已知有线流 L2/L3/NAT/PPPoE/VLAN **0 CPU**，1e5× 主来源 | 流表是缓存，MAC/出接口变化 stale；首包/建流/失效重建在 CPU/workqueue；flow stats 未实现 |
| SOE | 当前 7.4 树无 DT/驱动/补丁（0 个 993-*、无 `CONFIG_NET_AIROHA_SOE`）；仅外部 RFC/社区；NPU 对 SOE 0 MMIO | 仅跟踪；若合入可做 ESP packet offload | 不进 Tier0；不记 NPU；当前实锤硬件加密引擎是 EIP93 |
| EIP-93 | XR1710G DTS 已启用并 probe：`EIP93:3:0:1,PE(0xfe007:0x41710041)`；**第一字段 `OPTION_1=0xfe007` 才是 algo_flags**，置位 TDES、AES、AES key128/192/256、MD5、SHA1/224/256；驱动注册 ECB/CBC/CTR/rfc3686 AES、DES/3DES、ahash/HMAC、authenc（CBC/CTR+HMAC）；priority 1500 | 内核 crypto API 异步后端，可服务 ESP AES-CBC/CTR+HMAC 的数学部分；**不是 NPU/CPU 零数据面** | 无 AES-GCM/CCM/ChaCha/SHA-512、无 tlsdev、无 XFRM packet offload；`skcipher` 短包 fallback 实际恒取 512 B（`AES_KEYSIZE_128` 恒真），AEAD authenc 无 fallback 代码；`CRYPTO_USER_API_*` 关；kTLS/QUIC/WG 不走它 |
| TRNG | `rng@1faa1000`，`CONFIG_HW_RANDOM_AIROHA=y`，GIC_SPI 35 | 主机 `/dev/hwrng` 熵源 | NPU 是否可读待测（T11）；不构成加密数据面 |
| Wi-Fi/WED | MT7996 承担 MLO/RRO/BA/eMLSR 状态；`CONFIG_MTK_WED` 未启、无 WED 节点；上游 mt76 NPU offload 仍 v2 17 补丁迭代 | Wi-Fi 热路径由 NPU+MT7996 共同承担 | WED 非本板现成路径；管理帧/EAPOL/beacon 仍 hostapd/mt76 |
| PON/DBA | AN7583 专用，AN7581 仅 core3 每 300 ticks 的 `xpon_license_check` | 不纳入 | 不把 AN7583 结论搬 AN7581 |

### 1.6 v2 关键修正（详见附录 A/t5）

MemTotal 1,866→**≈1,822**；L2 按 256 KiB 待测；Data SRAM 15.9 KiB→EAGLE **10,592 B**；image/栈→**95,292 B / 0x84037440**；`npu_dma` 10.7 MiB→外部估算待测；`CPU_IDLE/SUSPEND/PSI` 未开、无 idle-states、performance governor；EIP-93 漏项并修正 t2 字段误读；NPU 写 FOE 已有“host 构造 80 B + HWNAT mailbox→NPU 写入”通路，非自主装流；AQM/FastTable/tunnel_ext 固件已实现但宿主 transport 缺失→dormant；7.5 h idle 99.884% 是含流量低负载均值；telemetry `packets rx=0` 与队列活动矛盾→包计数未接通；SOE 当前树不可用；AI 默认全裁。

---

## 2. 任务 1：NPU 利用方案全景（v3 收敛）

> 完整 18 类 153 条见 [`reports/t1-landscape-v3.md`](reports/t1-landscape-v3.md)。下表是分类与主线；153 条含映射/重复/证伪/研究项，不能当作 153 项已实现能力。

| 类 | 名称 | 条数 | NPU 角色 | v3 用法/阶段 |
|---|---|---:|---|---|
| A | Wi-Fi RX/TX/RRO/BA/MLO/eMLSR | 10 | 直接 | Hart1–4 热路径 + Hart0 eMLSR；P0–P2 |
| B | Bridge/4-Patch/隧道/分片/PPPoE | 10 | 直接 | 零拷贝常量改写 + 软件在环 4-Patch；P0–P2 |
| C | PPE/FOE/QoS/L4S/AQM/ACL/FastTable | 10 | 直接/协同/不适用 | PPE 主转发；NPU L4S/AQM/ACL；P0–P2 |
| D | 遥测/TR-471/测试仪表 | 8 | 直接/协同 | TLM/TR-471/PC 采样/自测；P0–P2 |
| E | Mailbox/控制面/ABI/事件 | 10 | 直接/协同 | 批量命令环+单 doorbell+Q8 聚合；P1 |
| F | AOT/eBPF/可编程数据面 | 6 | 直接/协同 | AOT 确定性慢路径策略；P1–P2 |
| G | 安全协同/过滤/完整性 | 8 | 直接/协同 | FastTable/SYN-cookie/ICV/写口白名单；P0–P2 |
| H | AI 微型旁路（v3 已裁） | 6 | 研究/不适用 | 默认 0 运行时，不进验收；研究保留 |
| I | 通用计算/协处理/搬运 | 7 | 直接/协同 | GDMA/校验和/常驻看护；不做通用算力 |
| J | 调试/自愈/可靠性 | 9 | 直接/协同 | NDBG/PC/BYPASS/WDT/黑匣子；P0–P2 |
| K | 特殊/非网络/边界场景 | 9 | 直接/不适用 | 自源帧/诊断/许可证；P2–P3 |
| L | Host Adaptor/DMA/TDMA/队列缓冲 | 8 | 直接/协同 | 批量 IDX/深环/背压；P1–P3 |
| M | 电源/时钟/复位/中断/定时器 | 7 | 直接/协同 | Timer2/3、PLIC 发现、IRQ 合并；P0–P2 |
| N | SmartNIC/DPU 可迁移范式 | 8 | 直接/协同 | RTC/零拷贝/INT/调度；P1–P3 |
| O | 2 GB/平台扩展/host-NPU 分工 | 8 | 直接/协同 | 地址窗/8 MiB/热片/分层表；P0–P3 |
| P | SoC 其他硬件引擎与职责边界 | 12 | 不适用/协同 | EIP-93/TRNG/SOE/PPE/WiFi/PON；P0–P2 |
| Q | 主机侧可编程/协同栈 | 7 | 协同/不适用 | 原生 XDP/tc/nft/kTLS/NAPI；P0–P2 |
| Z | 证伪/不适用/边界 | 10 | 不适用 | 防越界承诺；不做 |

**已成立/可依赖主干**：PPE 0-CPU 已知流转发（H-Plane 核心）；Wi-Fi 7 热路径（Hart1 RX、Hart2 TX+AQM、Hart3 TX Done、Hart4 refill；RRO/BA/eMLSR 在 MT7996）；Bridge 4-Patch/隧道/分片（8 通道、每段≤4 个 16-bit 常量；VXLAN/SRv6/MAP-T/DS-Lite/PPPoE/VLAN/Ch3；新模板只进 DRAM）；L4S/AQM/ACL（type41 24 KiB、FastTable 16 KiB DRAM、SipHash SYN-cookie）；遥测/TR-471（TLM 16 lane×64×16 B、自源帧、PC 采样）；AOT（4×32 KiB、1024 指令、8000/120000 周期、FALLBACK_ARM）；W3 自愈（Hart0 50 ms、Hart6 唯一 BYPASS、host reload 实测约 399–463 ms）；控制面批量化（FastTable doorbell 范例、Q8 事件环）。

**可迁移范式**：nf_flowtable“首包慢路径→workqueue 硬件下发→稳态 HW_OFFLOAD”；流表 stale 语义（MAC/出接口改动/漫游/MLO 切换必须失效重建）；NVIDIA ASAP2/DPDK rte_flow 的“控制面软件+数据面硬件/部分卸载”；PsPIN（ISCA'21）证明专用 RISC-V+队列/DMA 可做高速数据面，但本芯片 8 核不能外推。

**证伪/不纳入**：P4/RMT；NPU 跑 AES/TLS/WireGuard/ChaCha；NPU 跑 Linux/路由协议/文件系统；8 Hart 扛 10G 64B 全特性；Host Adaptor 小包线速（单 GDMA 64 B=280 cycles≈2.9 Mpps）；2 GB 全给 NPU；WED 是本板现成替代；8 核=8 TOPS/AI 加速器；GTP-U/UPF；AN7583 结论直搬；NPU 全接管 LAN/10G 64B。

---

## 3. 任务 2：未开发/未发现能力（v3 Top 14）

> 完整 44 候选、ICE、最小实验与 F1–F22 证伪见 [`reports/t2-unexplored-v3.md`](reports/t2-unexplored-v3.md)；t2 的 EIP93 字段误读、Hart4 P0 建议已由本题录及主文档附录 A 修正。

| ID | 新点 | 与 v2 关系 | 证据 | 优先级 | v3 用途 |
|---|---|---|---|---|---|
| T1 | NPU 自主新流安装 / FOE flow-master | 推进“NPU 写 FOE” | 通路已核实/自主待测 | P1 研究 | 目标 ZC-flow；当前仅 host 构造 80 B + HWNAT mailbox |
| T2 | 软件在环 4-Patch（TTL/校验和/端口/ICMP 错误） | 修正 v2“4-Patch 不能 RMW” | 已有部分代码 | P1/P2 | 慢路径异常/策略流，200–600 cycles/pkt，非线速 |
| T3 | AOT 数据面接入 + 特权提交代理 | 新 | 边界已核实/接入待测 | P1/P2 | Bridge ingress→work ring；AOT 只出结果，Hart6 代理 PATCH/INSTALL_FOE |
| T4 | 无状态控制面自源模板 | 推进 v2 自源帧 | 机制已证/绑定未证 | P1/P2 | P1 LLDP/CFM-CCM/L2 keepalive 固定周期 TX；P2 已知邻居 ARP/NS、网关 ICMP echo、BFD echo；异常全回 A53 |
| T5 | Bridge 全局包缓冲配额与通道隔离 | 新 | 源码已核实 | P2 | 共享 0x40800 配额；先压测后加 |
| T6 | 黑匣子现场快照 + 遥测触发 | 新 | 机制已核实 | P1 | W3 停滞/trap/阈值时抓 8 Hart+trace+计数到 16 KiB DRAM |
| T7 | A53 idle/WFI 期间 NPU 自治值守 + 异常唤醒 | 新 | 部分已核实 | P2 | 配合 ZC2；不承诺 suspend/DRAM 自刷新 |
| T8 | PMP 硬件隔离 AOT 沙箱 | 新 | 待探测 | P1/P2 | 先读 `pmpcfg/pmpaddr`；存在则测试正/负隔离 |
| T9 | CPU-local 定时器硬截止/抢占/pacing | 新 | 寄存器/函数存在未用 | P2 | 先只读 `0x1EC10900` |
| T10 | HW mutex NOTIFY 跨 Hart 门铃 | 新 | 寄存器存在、语义未知 | P2 低 | 仅单写观察 |
| T11 | 外设端口只读普查（SOE/EIP93/TRNG/PCIe） | 推进“SOE 直访待测” | 跨区访问已核实/待探测 | **P0** | 无流量维护窗口由 Hart6 只读；决定 T1/T4 边界 |
| T12 | PPE 运行期治理（hash seed/老化/压力/未命中导向） | 新 | 源码已核实 | P2 | 仅维护窗；热换 hash seed 会使全表失效 |
| T13 | Host 通知/发布批量化（零 IDX、自适应 IRQ、空闲 GDMA） | 推进 v2 N2 | 路径已核实/净收益待测 | P2 | 每帧省约 40 cycles MMIO；不能解 2.9 Mpps 上限 |
| T14 | TDMA TX ring1 + DRAM 描述符第二出口队列 | 新 | 寄存器存在/能力待测 | P2 低 | 只读探测；业务收益低，生产流量下不碰 |

**重点方向**：
1. **T1 flow-master（研究）**：现有 `sram_set_entry` 只把 host 给的 80 B 表项拷进 PPE entry window，`ppe_tbl_cmd` 写命令并轮询 bit31；`hwnat_mail_dispatch` 由 host mailbox 触发 HWNAT_API（func 1–5）。真正自主装流还缺：PPE miss/异常→NPU 通道分类入口、key→80 B 构造/哈希/桶选择、单一写者/代际/租约、老化/删除/对账、表满回退。**最大风险**：源码注释显示 PPE 表满后未命中包不再上送 CPU（`npu_ppe.c:494-497`），无老化/无租约装表会断流。先影子 24 h，不进 Tier0。
2. **T2 软件在环 4-Patch**：硬件 4-Patch 只能写 16-bit 常量，但 NPU 固件能读包头算常量——现有分片/L4S 已产生 PATCH 值；对经过 NPU 的异常/策略流可做 TTL 递减、增量校验和、端口改写、ICMP 错误；约 200–600 cycles/pkt，64B 线速不适用。修正 v2“完全不能 TTL/校验和”的过度表述。
3. **T3 AOT 数据面 + 特权提交代理**：AOT 只返回受限结果（PATCH/INSTALL_FOE 等），由 Hart6 校验后代提交 MMIO/表项，沙箱不直接写硬件；复用 4×32 KiB 槽/OP_SCRATCH 8 KiB；仅慢路径/事件触发。
4. **T11 外设只读普查（P0 最先做）**：无流量维护窗口、**Hart6**（唯一 BYPASS；先暂停其 AOT/遥测并 arm host WDT）只读 0x1FBF0000（UART 对照）、0x1FBFA000/004（SOE）、0x1FB701F4/1FC（EIP93）、0x1FAA1000/004（TRNG）、0x1FC00000（PCIe MAC）；记录值/trap/超时；不写；失败触发 Hart6 BYPASS/host reload。**不动 Hart4（EAGLE RX refill）**。
5. **T4 控制面自源模板**：分阶段——P1 只发固定周期/无状态模板（LLDP、CFM-CCM TX、L2 keepalive），host 预置签名模板+generation+限速+链路门控；P2 灰度已知邻居/网关自有 IP 的 ARP/NS、受控 ICMP echo、BFD echo；未知/ DAD/错误/变量校验和/协议状态 100% 回 A53；EAPOL/assoc/beacon 不外包。先证明控制帧可绑定到 NPU 通道。收益是减少 `Λ_ctl`/唤醒延迟，不能把 `I_task` 推到 99.99% 或凑 1e5×（30 s 一次 LLDP 对 H_total≈6.25M 几乎不可见）。
6. **T6/T8/T13**：黑匣子 16 KiB DRAM 快照（magic/CRC/gen）；PMP 只读探测后决定硬件沙箱；Host 批量 IDX/自适应 IRQ/空闲 GDMA（不能解 64B 线速）。

**P0 零风险实验**：① T11 只读普查（Hart6）；② T1/T4 绑定证据包（低流量只读采样 64 条 80 B FOE 表项与五元组；测试 VLAN 绑定一条 ICMP/UDP 流观察 NPU 通道计数；读 `PPE0_DFT_CPORT` 判断未命中去向；失败即缩窄 T1/T4 范围）；③ T8/T9 的 PMP/CPU timer 只读探测（Hart6）。

**未成立/证伪摘要**：NPU 跑 AES/SHA/TLS/WireGuard；EIP93+kTLS CPU 零加密数据面；EIP93+XFRM ESP offload 每包 ARM=0；SOE 当前树可用/NPU 驱动 SOE；NPU 做微 AI/LLM/RAG/CNN；NPU 自带 TRNG；NPU 做通用压缩/哈希/大表；PTP/TSF/CSI/射频感知；4-Patch 硬件自己做 RMW；NPU 做通用 ARP/ND/LLDP/CFM/BFD/DHCP/RA/VRRP 反射器；NPU 接管 10G 64B 全特性/所有 LAN 转发；HPM/调试计数块直接当硬件断点；Data SRAM 64 KiB 可用/AN7581 有 BMGR/BME；高 1 GiB 可直接寻址；`npu_page` 64 MiB 没问题；L2 SRAM 给 NPU 当 scratch；NPU 写 SOE/EIP93 描述符环；A53 deep suspend 时 NPU 全自治；hash seed 在线热轮换无成本；NPU 读 host 内存无限制/可替代 IOMMU；读到 SOE 寄存器就能替代驱动；PMP 必然存在。

---

## 4. 任务 3：10 万倍、效率 10 万倍、CPU 消耗归零

### 4.1 指标（先定义再承诺）

| 指标 | 定义/公式 | 口径与当前状态 |
|---|---|---|
| `c_base` | 同机/同内核/同补丁、关 offload 的纯 Linux 转发：`ΔC_active/Δpkts` | 1e5× 要求同机实测 `c_base≥5,000`；【待实测】典型 64B 简单 3,000–6,000、NAT 4,000–8,000、nft/隧道 10,000–20,000（推算） |
| `c_dp` | 稳态 FOE-hit 路径每包可归因 ARM 周期：`(ΔC_active−ΔC_ctl−ΔC_H)/Δpkts` | **1e5× 唯一主指标**；`c_dp≤0.05` 是验收上限；【待实测】 |
| `s_slow` | 窗口内落到 ARM 慢路径的包占比 | 进入 `c_total` 的 `s_slow·c_base`；99.9% 命中即 1e-3，c_base=5,000 时为 5 cycles/pkt |
| `c_flow`,`F` | 建流周期（v2 推算≈20,000）；新流速率 | 建流成本按包数摊薄；高 churn 主导；NPU 建流 2k–3k cycles/flow 仅研究估算 |
| `Λ_ctl`,`c_ctl` | 控制事件速率；单事件 ARM 周期 | 控制面按需成本；`d_ctl` 为控制占空比；NPU 自源模板只削部分周期唤醒，不能把 `d_ctl` 变 0 |
| `H_total` | 4 核合计 housekeeping/busy：`4·f_ARM·(1−idle)` | 7.5 h 低负载均值 99.884% → **6.25M cycles/s@1.35 GHz**（1.2 GHz 时 5.56M）；含 STA/iperf3/流量，非 clean，须复测 |
| `c_total` | `c_dp + s_slow·c_base + F·c_flow/pps + Λ_ctl·c_ctl/pps + H_total/pps` | 全部 ARM 周期口径；**不承诺 1e5×**，必须单独报告 |
| `e_pkt` | `c_dp·E_cycle`（CPU 动态部分）；整机墙插能耗另计 `P_wall/T` | `E_cycle≈0.05–0.2 nJ/cycle` 推算；`c_dp=0.05`→2.5–10 pJ/pkt；只对 CPU 动态口径成立 |
| `W_pkt` | 与数据包因果的 ARM 唤醒（IRQ/softirq/doorbell/mailbox/sched）÷ 包数（原 `W_cpu`） | ZC0 稳态窗目标 **0**；批处理上限≤1e-5；管理/定时/租约不计入分子但计入 `Λ_ctl`/`λ_IRQ,sys` |
| `λ_IRQ` | 硬中断速率，拆 `λ_IRQ,dp`（数据包诱导）与 `λ_IRQ,sys`（timer/beacon/管理/其他） | **`λ_IRQ,dp=0` 是 ZC0 硬门槛**；`λ_IRQ,sys` 先测基线并单列（建议目标≤100/s，不设无基线硬门槛） |
| `I_task`,`I_lp` | `I_task`=idle-task 占比；`I_lp`=cpuidle/PSCI 低功耗驻留（启用 CPU_IDLE 后才有） | clean 验收 `I_task≥99.8%`（目标 99.9%；只承诺 ZC0 时底限 99.5%）；ZC2b 另需 `I_lp`/墙插 A/B；当前 99.884% 只是低负载 `I_task` |
| `U_npu` | 每 Hart 有用服务周期/`800MHz×T`；瓶颈 `U_deadline=max_i` | 每 Hart 每包预算 `800e6/pps`：5 Mpps=160、64B 线速=53.8、1518B=984.3 cycles/pkt；不能把轮询忙等 `mcycle` 当利用率 |

### 4.2 1e5× 代数、算例与效率边界

- **性能 1e5×**：每 CPU 周期服务包数 `S=1/c_dp`；`R=S_dp/S_base=c_base/c_dp`。`c_base=5,000, c_dp=0.05 → 1e5×`；`10,000→2e5×`；`20,000→4e5×`；`3,000→6e4×`（不达标，只报真实倍率）。
- **效率 1e5×**：每 CPU 动态焦耳服务包数 `1/e_pkt`；同频同 `E_cycle` 下倍率同为 `c_base/c_dp`。`c_dp=0.05, E_cycle=0.13 nJ → 6.5 pJ/pkt`；基线 5,000 cycles→650 nJ/pkt；倍率 1e5×。**不是整机每瓦效率。**
- **批处理摊销**：`c_dp≈C_batch/N_p`；`C_batch=5,000` 每 500,000 包 → 0.01 cycles/pkt；`C_batch=1,000` 要 ≤0.05 需 `N_p≥20,000`。逐包 0 触碰，批级对账仍会计入 `c_total`/`W_pkt`。
- **整机 `c_total` 算例**（H=6.25M、c_dp=0.05、c_flow=20,000、示例取 Λ_ctl=0）：

| 场景 | F | `F·c_flow/pps` | `c_total` | 相对 5,000 的整机 ARM 倍率 |
|---|---:|---:|---:|---:|
| 5 Mpps | 0 | 0 | **1.30**（H/pps=1.25） | ≈3.8×10³× |
| 5 Mpps | 100 | 0.40 | 1.70 | ≈2.9×10³× |
| 5 Mpps | 1,000 | 4.00 | 5.30 | ≈9.4×10²× |
| 5 Mpps | 10,000 | 40.0 | 41.3 | ≈121× |
| 64B 线速 14.881 Mpps | 0 | 0 | **0.47**（H/pps=0.42） | ≈1.06×10⁴× |
| 64B 线速 14.881 Mpps | 1,000 | 1.34 | 1.81 | ≈2.8×10³× |

- **整机 1e5× 的必要条件**：`H_total ≤ (c_base/1e5 − c_dp)·pps`；若 `c_dp=0.05, c_base=5,000`，右边为 0；5 Mpps 要 `c_total≤0.05` 则 H_total≤250k cycles/s（idle≥99.9954%），实测 6.25M 超限 25×；64B 线速需≤744k（idle≥99.9862%），超限 8.4×。因此整机 `c_total` 只报 10³–10⁴× 量级；撤回 v2/r3b 的“5 Mpps 下 c_total≤0.5/F≤34/229”。
- **慢路径项**：FOE 99.9% 命中时 `s_slow=1e-3`，仅慢路径就 5 cycles/pkt；整机 1e5× 要求 `s_slow≤1e-5` 且忽略 housekeeping，不可达。1e5× 只在 `c_dp` 定义；`hit_ratio`、`s_slow`、`c_total` 同报。
- **物理上限**：10Gbps `pps=1.25e9/(L+20)`：64B=14.881、256B=4.529、512B=2.350、1518B=0.813 Mpps；每 Hart@800MHz 周期 53.8/176.6/340.5/984.3；8 Hart 合 430/1,413/2,724/7,875。4×A53@1.35G 总 5.4G cycles/s；1518B 10G 每包可用 6,644 cycles，`c_base≤6,644` 时简单大包软件转发可能已线速（收益近 1×），故 1e5× 必须限定在 64B/NAT/隧道/AQM 等 CPU 受限路径。64B 10G 每 Hart 仅 53.8 cycles/pkt，NPU 单帧数百–上千周期，必须 PPE 直通；ACL 80–150 cycles/pkt 在 64B 线速需 1.49–2.79 个 Hart5，固定绑定会先打满。
- **墙插/整机每焦耳效率**：由 PHY/SerDes/Wi-Fi/静态/DDR 主导（约 10 W 级）；offload 只省 CPU 忙时动态（4×A53 满载约 0.35–0.70 W），还要加 NPU 增量（约 0.1–0.3 W）与 DDR 自刷新；同吞吐净节省估算约 **−0.5%～−4%（最坏 +0.3%）**，墙插效率提升是低个位数百分比量级；单口 64B 乐观物理上界约 14–28×（更现实 8–17×），1518B 约 1–3.3×，远非 1e5×。**必须 0.1 W 功率计 A/B 实测，不能由 idle 推出。**
- **不承诺 1e5×**：整机吞吐/整机效率/每焦耳吞吐；通用算力（NPU 相对 A53 估算约 0.4–0.6×）；本地 AI/云端 AI（v3 裁）；绝对 0 指令/0 功耗。

### 4.3 CPU=0 的四级定义与可选 ZC-flow

| 级别 | 定义 | 验收/边界 |
|---|---|---|
| **ZC0 数据面（承诺）** | 稳态已建流 FOE-hit 每包 0 ARM 指令、0 唤醒、0 数据面 IRQ、0 skb；有线已知流 NPU 逐包 0，Wi-Fi 已知流 CPU 0 但 NPU 有周期 | `c_dp≤0.05`、2×2 归属、包数守恒、`s_slow`/`c_total` 报告；`W_pkt=0`（ZC0 窗）、`λ_IRQ,dp=0`；当前无 c_dp 实测，证书未签发 |
| **ZC1 控制面按需** | 控制面只在事件/批/租约到期时唤醒；每事件有界、可批量；`d_ctl`/`Λ_ctl` 可测 | 批量命令环+单 doorbell+Q8 聚合（≥64 条或 ≥10 ms，urgent 独立）；批处理 `W_pkt≤1e-5`；`c_total` 计入 `Λ_ctl·c_ctl/pps`；不是 0 |
| **ZC2 clean-idle** | clean 档 CPU 占空比近零并真正进入低功耗态 | ZC2a（现内核）：`I_task≥99.8–99.9%`、ZC0 数据窗、无逐包 IRQ/mailbox；ZC2b（重编 CPU_IDLE+PSCI+DT idle-states 后）：加 `I_lp` 驻留、深 idle 唤醒延迟、墙插 A/B；当前只能报 `I_task`，不能签低功耗 |
| **绝对零（ZC3，不成立）** | 绝对 0 指令、0 功耗 | Linux idle loop/timer/RCU/beacon/管理/日志必执行；静态漏电/PLL/DDR 刷新/PHY/Wi-Fi 功耗>0；禁止写入验收 |
| **可选 ZC-flow** | 新流安装尽量免 CPU：NPU 分类/构造 80 B 表项/装表/老化，host 只做 shadow/conntrack 对账 | 未实现；现有 host 构造+HWNAT mailbox 通路；10k flows/s 级成功率、NPU c_flow 2k–3k 估算、0 表污染/错放漏放、影子 24 h；不进 Tier0 |

> **结论**：最强可执行答案是“**ZC0 数据面 + ZC1 控制面按需 + ZC2 clean-idle（待补内核 PM）**”；整机绝对 0（ZC3）不成立。把 ZC0 宣传统称为“所有功能 0 CPU”违反事实。

### 4.4 CPU 功能迁移矩阵

> 逐包 ARM cycles 只计 A53；NPU 周期另列（U_npu）；PPE/SOE/EIP93/NPU 功劳分开记。

| 功能类 | 目标归属 | 逐包 CPU cycles | 前提/证据 | 回退/验收 |
|---|---|---:|---|---|
| 已知流 L2/L3/NAT/PPPoE/VLAN（有线） | **PPE FOE 16K + QDMA**；NPU 仅配表/采集 | **0** | 上游 flowtable hw offload、nf/fullcone；首包/workqueue 仍 CPU | FOE miss→A53 慢路径；B0/B1：ZC0、报 `s_slow`/`c_total`；1518B 10G、64B PPE 直通 |
| IPsec/ESP | **SOE（当前树不可用，仅 RFC/分支）→ EIP93（crypto API 部分）→ A53 软件**；NPU N/A | SOE 路径 0（若可用）；EIP93/A53 非 0（skb/XFRM 仍在 A53，只卸载数学；小包可能回退） | EIP93 已启用（AES-CBC/CTR+HMAC，无 GCM/ChaCha，无 XFRM packet offload）；SOE 无 DT/驱动 | 回退 A53 xfrm；B8 正确性/吞吐/回退计数；不记 NPU 功劳 |
| 隧道外层 GRE/VXLAN/SRv6/MAP-T/DS-Lite（已知流） | 常量模板 **PPE+NPU Bridge 4-Patch**；复杂/变量 **NPU Hart5/7**（有界）；其余 A53 | 常量 **0 ARM**；复杂 0 ARM 但耗 NPU 约 80–400 cycles/pkt（估算） | 4-Patch 只写常量；新模板只进 DRAM；4-Patch plan-then-commit；SRv6/MAP-T 待实测 | 不卸载则 PPE/A53；B4：PPP/DS-Lite/MAP-T/6in4 无抖动、隧道软中断 CPU 降≥80%；64B 复杂封装不承诺 |
| IP 分片/重组（含多流并发） | **NPU Hart5（Ch3）**；并发槽位 DRAM 表 | **0 ARM**；NPU 约 200–400 cycles/分片包（估算） | EAGLE 每通道仅 1 个 v4+1 个 v6 重组槽，多流会覆盖；E4 黑洞须修；新表进 DRAM | 回退 A53；B4/B6：异常分片不丢包、并发正确；64B 线速不承诺 |
| ACL/SYN-cookie/FastTable | **PPE 硬件 ACL（若存在）→ NPU Hart5 FastTable** | **0 ARM**；NPU 约 80–150 cycles/pkt（估算） | FastTable 16 KiB DRAM、SipHash-2-4；固件已实现但宿主 transport 缺失、当前 dormant | 回退 nftables/A53；B4/B7：ACL 正确性、丢包/p99；仅卸载流 ZC0 |
| QoS/L4S/AQM/STA-Q | **NPU Hart2/Hart5** + PPE priority/DSCP + GDM4/CDM1 shaping | **0 ARM**；NPU L4S 约 60–100 cycles/pkt；AQM 1,039–1,194 cycles/frame（AN7583 同族实测，待复测） | AN7581 紧凑 AQM type41 24 KiB+L4S 已在固件，但需 MIB13、宿主入口缺失；AQM 不能扛 64B 线速 | 回退关闭 AQM/L4S 或 PPE 默认；B3：p99 降≥50%（目标<35 ms）、UDP 丢包<1.5%；U_npu 预算 |
| Wi-Fi RX/TX/BA/RRO/eMLSR/MLO | **NPU Hart1/2/3/4 + MT7996 固件** | **0 ARM**（数据面）；管理帧/EAPOL/beacon 仍 A53/hostapd | EAGLE 固定：Hart1 ERXD、Hart2 ETXF、Hart3 EC3L、Hart4 ERFL；RRO/BA/eMLSR 状态在 MT7996；Buffer 4,512 B 禁新表 | 回退 host 软件/WED（未启用）；B2/B5：吞吐≥基线、RRO 丢包降≥50%、eMLSR 24 h 0 永久卡死 |
| 路由协议/DHCP/DNS/NTP | **A53** | 非逐包（事件驱动） | MMU/大表/进程/定时器/协议栈；NPU 无 MMU/动态分配 | 不迁移；按 U_cp 控制面预算验收，不影响 ZC0 |
| TLS 1.3/QUIC/WireGuard | **A53**（NEON/ARMv8 crypto；kTLS 可用但无网卡 tlsdev 卸载） | 非 0（按字节/连接实测）；NPU N/A | kTLS 算法为 GCM/CCM/ChaCha 等；EIP93 无；WG ChaCha20-Poly1305 在 A53；EIP93 不接 kTLS | 不卸载；B7 正确性/吞吐基准；不得写 NPU/EIP93 卸载 TLS/QUIC/WG |
| 文件系统/OTA/SSH/日志/容器 | **A53** | N/A | MMU、页缓存、UBI、2 GB；NPU 不能寻址高 1 GiB、无 FS | 不迁移；B10/B11 不写 Flash 的测试窗口、无 OOM、无冗余进程 |
| 遥测/TR-471/抓包 | **NPU Hart6**（计数/TLM/TR-471 聚合）+ **A53**（采样 pcap 归档） | 0 ARM 逐包；NPU 约 5–15 cycles/pkt（估算） | TLM/TR-471 已在固件；当前 telemetry `packets rx=0` 与队列活动矛盾，计数路径需先修；host 只能采样（10G 全量 256 MiB≈0.2 s） | 回退 host-only 采样；B0/B10：无逐包 IRQ、事件丢失有计数；零唤醒遥测为目标 |
| 云 AI/本地 AI/RAG/LLM | **不做**（v3 默认裁撤）；若重启作为 A53 外置、维护窗口、cgroup 限流，永不进数据面 | 0（不进数据面）；如重启 20–60 ms/次（估算） | 树内无实现/包/模型；NPU 无 FPU/MMU/大内存；2 GB/UBI 限制；1B Q4 1–5 tok/s | 默认无进程/端口/配置/模型；B11 零 AI 镜像断言；不进 ZC/1e5× |
| 主机包处理/转发（首包、FOE miss、异常、未卸载流、透明代理） | **A53** | `c_base` 5,000–20,000+ cycles/pkt（仅慢路径）；FOE-hit 0 | Linux 协议栈/规则/代理/大表；nf_flowtable 首包/失效重建仍在 CPU；dae 被代理由流失去 ZC0 | 关 offload 软件基线；B0 报告 `s_slow`/`c_total`；代理/异常包不计 ZC0；B0 窗禁开透明代理 |
| 简单控制面应答 ARP/ND/ICMP/LLDP/CFM/BFD | **A53 基线**；NPU 自源模板仅研究/分阶段（T4）：P1 LLDP/CFM-CCM TX/keepalive；P2 已知邻居 ARP/NS、网关 ICMP echo、BFD echo；未知/DAD/错误/变量包/协议状态 100% 回 A53；通用有状态反射器不做 | 当前非逐包（μs 级，无实测）；每次可唤醒 CPU | 协议状态/定时器/防欺骗/放大；EAPOL/assoc/beacon 必须 hostapd；先证明控制帧可绑定 NPU 通道；生产 `type=0` 语义待 HIL | 不写入 Tier0；观察 `Λ_ctl`/`W_pkt`/`I_task`；自源模板限速+白名单+generation+租约，异常回 A53 |
| 新流安装/conntrack 对账 | **A53 基线**；可选 **ZC-flow**（NPU flow-master） | 每新流 `c_flow` 约 20,000 cycles（ARM）；高 churn 主导 `c_total` | PPE miss/异常当前不到 NPU 通道；需 Bridge 异常入口、DRAM 流表、哈希/桶、单一写者/代际、对账；表满后 PPE 不再上送 CPU | 不进 Tier0；B12 影子 24 h；失败保持 host 建流 |
| CPU 休眠/调频/唤醒源 | **A53 PM**（CPU_IDLE/PSCI/idle-states 待补；当前 WFI；performance；1.35 turbo） | N/A | 目标 `.config` CPU_IDLE/SUSPEND/PSI 未开、DTS 无 idle-states；HZ=250、NO_HZ_IDLE=y；1.4 不进多核基线 | 基线固定 performance 保 c_base 可复现；schedutil 仅 A/B 证明同 c_base/延迟/墙插更优后切换；未过 B9 只签 ZC0+I_task |
| SoC 其他加速器（EIP93/TRNG） | EIP93：内核 crypto API lookaside；TRNG：host hwrng；NPU 无加密/TRNG | 非 0（A53 仍做 XFRM/skb/驱动）；NPU N/A | EIP93 无 GCM/ChaCha/tlsdev/XFRM packet offload；小包回退；TRNG 仅熵源 | 不计 NPU/ZC0；B8 EIP93 实测；T11 只读探测 NPU 可见性 |

**必须留 A53 或不做**：TLS 1.3/QUIC/WG、路由协议/大表/DHCP/DNS/NTP、文件系统/OTA/SSH/日志/容器、AI/LLM/RAG/云网关、Wi-Fi 管理帧/EAPOL/beacon、通用算力——因无 MMU/FPU/NEON/加密、仅低 1 GiB 窗、8 KiB D-cache、无进程模型、2 MiB 固件窗。**可迁移全集是“数据面可硬件化功能”**，其余是控制面按需服务，不是迁到 NPU。

### 4.5 内核 PM 与低功耗缺口

- 当前：`CPU_IDLE/SUSPEND/PSI` 未开、DTS 无 idle-states、`performance` governor、`HZ=250`、`NO_HZ_IDLE=y`；只有 WFI+tickless，无 cpuidle 驻留、无 PSI。7.5 h `I_task=99.884%` 是低负载均值，不是 clean，更不是低功耗证明。
- 最小补齐（RAM-only A/B，不写 Flash）：① 内核 `CPU_IDLE=y`、`ARM_PSCI_CPUIDLE=y`（或 SoC cpuidle）+ menu/teo；`PSI=y`（推荐，默认启用）或改用替代指标；不启 SUSPEND；THP/CMA/zram/zswap 保持关。② DT 按 PSCI 固件实际补 idle-states（WFI/retention/cluster power-down；entry/exit latency、min-residency）；先只加 idle-states，不改 OPP/亲和；保留 4 核调度，默认不加 `isolcpus/nohz_full/rcu_nocbs`；1.4 GHz 不进四核基线。③ 用户态挂 cgroup2；观测/批处理进 `SCHED_IDLE`+`cpu.max`；后台定时器合到 ≥100 ms 网格/最低 1 Hz；沿用 qdma-irq-affinity；RPS/RFS 默认关；禁止逐包 debugfs/日志/printf。④ 基线固定 performance+1.35 GHz；schedutil/ondemand A/B 仅在同 c_base/延迟/墙插更优时切换；1.35 vs 1.2 满载动态差约 0.08 W（估算），clean 空闲动态仅毫瓦级——**idle 高≠功耗低**。⑤ B9：ZC2a `I_task≥99.8%`、`λ_IRQ,dp=0`、`λ_IRQ,sys` 实测报告；ZC2b `I_lp>0`/深 idle 唤醒延迟/吞吐回归（p99≤+5% 待标定）/墙插 A/B；未过只签 ZC0+I_task。

### 4.6 度量与反偷换（Zero-CPU Certificate）

1. **基线**：关 offload，固定 pps/包长/方向（64/256/1518B），`perf stat -a -e cycles,instructions,cpu-clock,context-switches` 60 s×3，0 丢包；记录实际频率/温度/逐核 idle。
2. **`c_dp`/`c_total`**：`c_dp` 取 FOE-hit `Δcycles/Δpkts` 并扣控制/housekeeping；另算 `s_slow`、`c_total`（含 `Λ_ctl·c_ctl/pps`）；NIC/PPE/NPU/ARM/drop 包数守恒误差<0.1%；禁止只报有利口径或把慢路径移出分母。
3. **2×2 消融**：`{FOE on/off}×{NPU on/off}`；有线已知流应归 PPE（关 NPU 不影响其 c_dp），Wi-Fi 热路径才归 NPU；关 FOE 必须回到 c_base 量级；否则无效。
4. **唤醒/IRQ**：trace `irq_handler_entry/softirq_entry/sched_switch` + mailbox doorbell；ZC0 硬门槛 `λ_IRQ,dp=0` 且 ZC0 窗 `W_pkt=0`；批处理 `W_pkt≤1e-5`；`λ_IRQ,sys` 单列（建议目标≤100/s，先标定基线）；管理/定时/租约唤醒单列；禁止逐包 mailbox/Q8/printf 混入“零唤醒”。
5. **NPU 侧**：每 Hart `mcycle/minstret`（服务入口/出口，剔除轮询忙等）、NDBG beat/mails/traps、telemetry `clock_hz/lane`、服务预算 `U_npu`/`U_deadline`；**telemetry 包计数当前未接通，先修再用**；之前用 NIC/PPE 计数交叉核账；EIP93/SOE 计数不得记 NPU。
6. **功耗**：墙插 0.1 W 分辨率 A/B 3×10 min 交错并记录温度；功耗与性能分开报告；不能由 idle 推低功耗。
7. **当前状态**：无 c_base/c_dp 实测、无 2×2、无 clean 档、无 CPU_IDLE/PSI；**Zero-CPU Certificate 当前 FAIL/未签发**。P0 先测再签；证书绑定 build/firmware ABI/policy_gen/内核 `.config`/板卡序列/时长/原始日志哈希，缺项即 FAIL。

### 4.7 承诺边界（Tier 0/1/2）

| 层级 | 内容 | 关键门槛 |
|---|---|---|
| **Tier 0（写入验收）** | 稳态已知流（低 churn、CPU 受限 64B/NAT/隧道/AQM；另测 256B/1518B）的 ZC0/c_dp；2×2；包数守恒；clean `I_task` 记账；稳定性；墙插同吞吐不劣化 | `c_base≥5,000` 时 `c_dp≤0.05`（≥1e5×）；256B+ACL/L4S 可 `c_dp≤0.10` 并报实际倍率；`s_slow`/`c_total`（含 Λ_ctl）如实报告（5 Mpps/F=0/Λ=0≈1.30、64B 线速≈0.47；不承诺整机 1e5×）；clean `I_task≥99.8%`（ZC0 底限 99.5%；ZC2b 另需 B9）；ZC0 窗 `W_pkt=0`、`λ_IRQ,dp=0`；批处理 `W_pkt≤1e-5`；`λ_IRQ,sys` 报告；72 h 零 WDT/SRAM 泄漏；同吞吐墙插不高于基线+0.5 W |
| **Tier 1（工程收益，实测报告）** | 吞吐、Wi-Fi 7 尾延迟/稳定性、CPU 占用、EIP93 ESP 路径、内存工作集、ZC2 低功耗态、ZC-flow 探索 | 1518B 10G；64B PPE 直通目标 14.881 Mpps（记录 PCS 上限）；Wi-Fi p99 参考 AN7583 PoC（94–131→20–31 ms，XR1710G 待测）；EIP93 只报 ESP 实测；不写 1e5×；B10 内存门禁 |
| **Tier 2（禁止）** | 整机吞吐/整机效率/每焦耳 1e5×；ARM 绝对 0 指令/0 功耗；NPU 替代 A53 跑 TLS/路由/文件系统/LLM；8 Hart 扛 10G 64B 全特性；NPU 自主装 FOE 已实现；SOE IPsec 已保证；EIP93 支持 GCM/ChaCha/kTLS；把 idle 高写成低功耗；把 EIP93/SOE 功劳记 NPU | 与物理/架构/证据冲突 |

---

## 5. 任务 4：2 GB 内存利用率最大化与 1.35 GHz 硬条件

> 完整推导/参数/HIL 见 [`reports/t4-memory-v3.md`](reports/t4-memory-v3.md)；可复算脚本 [`reports/mem_budget.py`](reports/mem_budget.py)。核心原则：**“拉满”= 把有效工作集/有界缓冲做满 + 保留 MemAvailable 硬底，不是 `MemFree→0`，不是用 tmpfs/anon 冒充 page cache，不是写 NAND 凑缓存。**

### 5.1 账本与真实缓存上限

- 物理 2048 MiB = `no-map 182.09` + `boot/kernel fixed ≈43.91` + `MemTotal 预算 1822.00`（XR 实测优先；若实测 M 不同，令 fixed=2048−182.09−M，所有阈值按 M 重定）。
- `Cached` 含 `Shmem`（tmpfs/memfd），无 swap 时 Shmem 不可回收、不计入 MemAvailable；真文件缓存≈`Cached−Shmem`（可回收）；`SReclaimable` 可回收；`SUnreclaim`/`AnonPages`/`PageTables`/Shmem/tmpfs 不可回收或受限。`MemAvailable` 是派生估算（MemFree+可回收 file cache+SRecl），**不能与 page cache 相加**。
- 512 MiB SPI-NAND/UBI 439 MiB、无 USB；rootfs 后约 420 MiB 可写层——**真文件缓存物理上限约 420 MiB，无法诚实达到 911 MiB**；v2 的 `Cached≥933/950` 把 Shmem 算成 page cache 或需 tmpfs/写 NAND 造假，v3 修正。

### 5.2 A/B/C 默认档 + A-max/B-max 拉满档（2048 MiB 精确求和；基线 MemTotal=1822）

| 行项（MiB） | A clean 默认 | B 遥测/ACL 重载 | C 夜间 1B（opt-in，默认关） | **A-max 拉满档** | **B-max 拉满档** |
|---|---:|---:|---:|---:|---:|
| DTS no-map | 182.09 | 182.09 | 182.09 | 182.09 | 182.09 |
| Boot/kernel fixed | 43.91 | 43.91 | 43.91 | 43.91 | 43.91 |
| SUnreclaim slab+内核栈/驱动 | 64 | 72 | 64 | 64 | 72 |
| SReclaimable slab | 24 | 32 | 16 | 24 | 32 |
| PageTables/vmalloc/percpu | 20 | 28 | 24 | 20 | 28 |
| 基础服务 anon | 64 | 64 | 64 | 64 | 64 |
| conntrack | 24 | 96 | 16 | 24 | 96 |
| nftables/ACL sets | 24 | 192 | 16 | 24 | 192 |
| skb/socket/qdisc/neigh | 32 | 96 | 24 | 32 | 96 |
| NPU host status/telemetry 影子 | 4 | 8 | 4 | 4 | 8 |
| 有界遥测/取证/采样环（memfd Shmem） | 512 | 640 | 64 | **1,175** | **907** |
| ├ 真文件缓存：FTS/BM25 索引（可选确定检索） | 128 | 96 | 0 | 128 | 96 |
| ├ 真文件缓存：rootfs/docs/logs/firmware | 192 | 160 | 64 | 192 | 160 |
| tmpfs scratch（Shmem，硬限额） | 16 | 16 | 8 | 16 | 16 |
| 夜间 1B Q4 权重（RAM 加载，非 cache） | 0 | 0 | 768 | 0 | 0 |
| 夜间 1B KV/运行时/激活 | 0 | 0 | 320 | 0 | 0 |
| MemFree/未分配余量 | 718 | 322 | 370 | **55** | **55** |
| **合计** | **2048.00** | **2048.00** | **2048.00** | **2048.00** | **2048.00** |
| 派生：真文件缓存（Cached−Shmem） | 320 | 256 | 64 | 320 | 256 |
| 派生：Shmem（环+tmpfs；C 权重若 memfd 另加 768） | 528 | 656 | 72 | 1,191 | 923 |
| 派生：MemAvailable 估算（MiB） | ≈1,035 | ≈586 | ≈436 | **≈372** | **≈319** |
| 派生：物理占用 `(MemTotal−MemFree)/MemTotal` | 60.6% | 82.3% | 79.7% | **97.0%** | **97.0%** |

> **读法**：A/B/C 为默认安全档；**A-max/B-max 是 v3 为“内存利用率拉满”新增的 opt-in 拉满档**（`mem_budget.py` 已含，`budget` 断言合计 2048.00）：有界环扩到让 `MemFree≈55 MiB`（≤3%），物理占用 **97.0%**，`MemAvailable` 仍 **372/319 MiB（≥300 硬底）**。启用条件：① 环有真实取证/遥测消费者，持续读/排空，drop-oldest+高水位计数；② 环可紧急收缩（memfd PUNCH_HOLE/madvise(DONTNEED) 或重置），`MemAvailable<300` 自动减半；③ B0/B1/B3 窗口暂停环写入；④ 无 OOM/direct reclaim/kswapd 抖动。不满足则保持 A/B 默认档，**不造假凑 97%**。C 档是已裁 AI 的隔离压力表，权重 768 MiB 无法存进 UBI，只能 RAM/网络加载，`memory.max≤1400M`、`cpu.max≤50%`、`-t 2`，仅维护窗口，退出后恢复 A 门禁。阈值按实测 M 重定：`MemFree≤0.03M`；A-max 环 = M − 固定行 − MemFree（M=1822 时为 1175）。

### 5.3 有效利用率定义

三维指标：① 分配利用率 `(MemTotal−MemFree)/MemTotal`（A-max/B-max ≥97%）；② 有效工作集 = 真文件缓存 + 有界环 + 基础系统/网络表/服务（可解释、有消费者）；③ 压力安全 = `MemAvailable≥300`（clean 默认推荐≥600；B 推荐≥500；拉满档硬底 300）、`pgscan_direct=pgsteal_direct=allocstall_*=0`、`oom_kill=0`、无 kswapd/compaction 抖动、B1 吞吐≥基线−2%、B3 p99≤基线+5%。

不做：不把 `Cached`（含 Shmem）当 page cache；不把 MemAvailable 与 page cache 相加；不用 drop_caches 制造空闲；不用 tmpfs/anon 大对象冒充高利用率；不向 NAND 写 300+ MiB 填缓存；不把 `MemFree≤55` 当唯一 KPI；不常驻 LLM/RAG/容器。

### 5.4 Linux 参数与内存控制（建议值，均需 A/B）

| 项 | v3 建议 | 说明/门禁 |
|---|---|---|
| cgroup v2 | 挂 `/sys/fs/cgroup`，启用 memory/cpu；关键服务 `memory.min/low`（如 128–256 MiB 保护）；后台/环/LLM 入 `xr-bg.slice`，`memory.high`=环上限、`memory.max`=high+64M；C 档 `memory.max≤1400M`、`memory.oom.group=1`、`memory.swap.max=0` | OpenWrt 默认未挂载；MEMCG=y；无 PSI 时 cgroup memory.pressure 也不存在，看 `memory.events/stat` |
| `vm.min_free_kbytes` | 24–32 MiB（OpenWrt sysctl 可能覆盖为 16 MiB，需 `/etc/sysctl.d/99-memory.conf` 后置覆盖） | 太低易 direct reclaim/allocstall；太高浪费 |
| `watermark_scale_factor` | 10–15 | 提前 kswapd，减少直接回收；验证 kswapd 不破坏 ZC0 |
| dirty_ratio/background_ratio | 10/5（或 dirty_bytes≈64M/32M） | 限脏页峰值，保护 UBI/带宽；日志批量 fsync |
| swappiness / vfs_cache_pressure | 0–10（无 swap；C 10）/ 80–100 | 不是反压唯一手段；SRecl 小，不激进调 0 |
| 页缓存预热 | 只读 mmap + `posix_fadvise(WILLNEED)`/低峰顺序读；只预热 UBI 真文件；禁止 drop_caches | A 目标真文件缓存≥256–320 MiB；B≥192–256；C 64 |
| mlock/pinned | 仅 ≤4 MiB 关键页/NPU 状态影子/环头；禁止 mlock 大模型/索引 | 大对象可回收/可收缩 |
| THP/CMA/hugetlb/KSM/DAMON | 保持关闭 | 减少后台唤醒、碎片、静态预留 |
| zram/zswap | 首版关闭（无 swap） | 压缩耗 A53、抢 L2/带宽、破坏 ZC0；C 档另立实验 |
| tmpfs | `/tmp` 硬限 16 MiB（A/B）、8 MiB（C）；不承载索引/模型/长期日志 | Shmem 不可回收；环单独列账 |
| Shmem 上限 | 按“环+tmpfs+余量”：A 默认≤560、A-max≤1,250、B 默认≤700、B-max≤1,000、C≤72（权重 memfd 另加 768） | 防 Shmem 冒充 cache 挤压 MemAvailable |
| OOM 防护 | `oom_score_adj`：wpad/netifd/ubus/logd −900，关键服务 −500，后台环/分析/LLM +500/+900；`panic_on_oom=0`；C 退出恢复 | 避免误杀控制面；cgroup oom.group 隔离后台 |
| PSI | 推荐重编 `PSI=y`；否则正式采用替代指标（MemAvailable+pgscan/pgsteal/allocstall/workingset_refault/kswapd+B1/B3） | v2 的 PSI 阈值当前不可采；不能把“无 PSI”当“无压力” |
| NPU/Wi-Fi 低窗 | 关注 `ZONE_DMA32`/buddy order、`allocstall_dma32=0`；低窗预留率<30%；16 MiB coherent pool 若推进则与 N6 避让 | 2 GB 板 swiotlb 落高窗；mt76 包缓冲不能 bounce |

### 5.5 NPU 相关的 2 GB 增量裁决

| 候选 | v3 裁决 | 理由 |
|---|---|---|
| 1 MiB AI Arena（0x84040000–0x84140000） | 地址空闲、实现为零；**v3 冻结，不新增 AI**；未来可作 AOT 扩展/采样环候选，须先 HIL 写读回环与新 ABI | 无 AI 运行时；当前 image/栈到 0x84037440，间有 35,776 B；Arena 后 256 KiB guard |
| `npu_binary` 8 MiB（0x84200000–0x849FFFFF） | **E1 待测，不进预算**；若写读/取指失败，DTS 从 10 MiB 缩为 2 MiB，还给 Linux +8 MiB；若成功仅用于 NPU 表/权重/采样并需显式消费者 | 驱动 max_size=2 MiB；>2 MiB 取指未证；失败仅 Hart6 trap/host reload（RAM-only） |
| `npu_page` 64–96 MiB | **否决** | 无 AI 消费者；吃 3.5–5.3% MemTotal、低窗预留率抬到 24–27%；与 16 MiB coherent pool 重叠 16 MiB；还要收紧 npu_dma alloc-ranges |
| 上游 coherent pool 16 MiB（0xbf000000–0xbfffffff） | **跟踪/待 HIL**；当前 npu_dma 12 MiB，mt76 机制上占用；16 MiB pool 可缓解 swiotlb bounce（外部实测避免约 22% host-path Wi-Fi TX 损失），但 MemTotal 再 -4 MiB | 需内核/DTS/驱动协同，未进主线；不与 npu_page 同时做 |
| 低窗 npu_dma 剩余约 1.3 MiB | 不当作既成可用；新增表/环前先实测最大可分配与余量 | 10.7 MiB 为外部 RFC 测量，本机 7.4-rc4 未测 |
| Data SRAM 空隙 5,792 B / 高 32 KiB | 保守不用；高 32 KiB 别名先 HIL 写读再谈 | 不拿注释当实测；避免覆盖 OP_SCRATCH/NDBG |

### 5.6 B10 验收与复算

- **Gate-0**：实测 `/proc/meminfo`（MemTotal/MemFree/MemAvailable/Cached/Shmem/Slab/PageTables）并回填 `mem_budget.py --memtotal`；确认 `/proc/pressure` 与 cgroup2；记录 swiotlb 与 npu_dma。
- **A 档**：MemAvailable≥600 推荐、真文件缓存≥256（目标 320）、Shmem≤560、`pgscan_direct=pgsteal_direct=allocstall_*=0`、`oom_kill=0`、kswapd/compaction 稳态 0、B1/B3 不退化、UBI 写扇区增量 0（除日志）。
- **B 档**：MemAvailable≥300（推荐≥500）、ACL 实际条目与内存匹配、nft set≤200 MiB、`memory.events max/oom_kill=0`、B1/B3 不退化。
- **A-max/B-max**：MemAvailable≥300 硬底、MemFree≈55 MiB、物理占用≈97%、有界环真实消费/可紧急收缩、无 direct reclaim/OOM/kswapd 抖动；B1/B3 窗口暂停环写入。
- **C 维护档**：MemAvailable≥300、`memory.max≤1400M`、`cpu.max≤50%`、温度/WAN 空闲门禁；退出后 60 s 回 A 门禁；不写 Flash。
- 复算：`python3 reports/mem_budget.py dts`；`python3 reports/mem_budget.py budget --memtotal 1822`；`python3 reports/mem_budget.py check --profile A|B|C|Amax|Bmax --meminfo /proc/meminfo --vmstat /proc/vmstat [--before...]`。当前脚本三档+拉满档合计均断言 2048.00；合成快照验证 Amax PASS（util 97.0%、true file cache 320、MemAvailable 372）。

---

## 6. 重构后的 XNR-3 实施蓝图

### 6.1 四平面总图

```mermaid
flowchart LR
  subgraph H["H-Plane：固定功能 0-CPU 快路径"]
    NIC["双 10G RTL8261BE / MT7996 Wi-Fi 7"] --> PPE["双 PPE FOE 16K + QDMA/GDM"]
    PPE -->|"FOE-hit：0 ARM / 0 NPU"| OUT["出端口 / Wi-Fi"]
    PPE <-->|"ESP（若 SOE 分支可用）"| SOE["SOE（当前树未集成）"]
    EIP["EIP-93 crypto API lookaside（ESP CBC/CTR+HMAC；非 packet offload）"] -.-> A53
  end
  subgraph N["N-Plane：NPU 有状态协处理（8×RV32IMAC@~800MHz）"]
    BR["Bridge 8ch + 4-Patch"]
    S0["S0：Hart1 RX / Hart2 TX+AQM / Hart3 Host/TX Done / Hart4 Refill"]
    S1["S1：Hart5 L4S/分片/ACL/扩展隧道 / Hart7 隧道+TR471"]
    S2["S2：Hart6 遥测+AOT（AI=0）"]
    H0["Hart0 W3 50ms 巡检/自愈"]
    BR --> S0
    BR --> S1
    S2 -.-> H0
  end
  subgraph C["C-Plane：A53 按需服务（4×A53@1.35GHz turbo，2GB）"]
    LIN["Linux 7.4 / OpenWrt / hostapd / netifd / DHCP / DNS / 路由"]
    CRY["TLS 1.3 / QUIC / WG（NEON）"]
    FS["UBI rootfs / OTA / SSH / 日志"]
    TOOLS["XNR 控制面：XOC 策略编译 / xr-memd / 证书 / 审计"]
  end
  subgraph M["M-Plane：2GB 有效工作集（MemTotal≈1822MiB）"]
    A["A clean 默认 / B heavy"]
    AM["A-max / B-max（有界环拉满 97%，MemAvailable≥300）"]
  end
  PPE -->|"FOE miss / 异常 / 未卸载"| A53
  S0 -->|"Wi-Fi 数据面（帧不到 host）"| PPE
  S1 -->|"回注 PPE / 出端口"| PPE
  S1 <-->|"批量事件（≥64条或≥10ms）"| LIN
  LIN -->|"受控 MIB / 命令环 / 策略 manifest"| N
  A53 --- TOOLS
  TOOLS --> M
  M --> N
```

**归属一句话**：PPE 负责已知流转发（功劳不记 NPU）；NPU 负责“帧不到 host/免拷贝/芯片私有状态”的 Wi-Fi 热路径与有界慢路径；EIP-93 只做内核 crypto API 数学后端；A53 做控制面、慢路径、加密与文件系统；2GB 工作集由 M-Plane 有界管理。

### 6.2 XNR 服务清单（EAGLE=1，不重排 Hart；AI 裁撤）

| 服务 | 等级 | 固定 Hart | 职责 | 预算/看门狗/回退 | 状态 |
|---|---|---|---|---|---|
| `wifi_rx`（ERXD） | S0 | Hart1 | Wi-Fi RX 描述符/DMA 主路径 | 硬实时，不可抢占/不可 BYPASS；stall→host WDT | 现有保留 |
| `wifi_tx`（ETXF） | S0 | Hart2 | Wi-Fi TX fast path + per-STA AQM/ECN 钩子 | 不可抢占；64B 线速不做 AQM，按帧长门控 | 现有保留；AQM 需激活 |
| `host_txdone`（EC3L） | S0 | Hart3 | Host Adaptor in-ring、TX Done 回收/token 结算 | 不可抢占；批量回收，禁逐包 host 通知 | 现有保留 |
| `rx_refill`（ERFL） | S0 | Hart4 | EAGLE RX refill（KITE 才空闲） | 不可抢占；**不把 Hart4 当空闲资源**；P0 探测改 Hart6；生产不占用 | 现有保留 |
| `l4s_acl_frag`（HAR5） | S1 | Hart5 | L4S/分片/扩展隧道/ACL FastTable | 有界批处理；每 pass 描述符/周期上限；表满不覆盖；stall→host WDT | 现有；AQM/FastTable/tunnel_ext 需宿主 transport 激活 |
| `telemetry_aot`（OPR6） | S2 | Hart6 | 遥测/TLM/TR-471、AOT 确定性算子；**无 AI** | 只吃 S0/S1 余量；可 BYPASS/回退 ARM；每 pass ≤1 个 OP_WORK | 现有；1 MiB Arena 冻结 |
| `tunnel_tr471`（TUNL） | S1 | Hart7 | 隧道 + TR-471/RFC2544 测试态 | 有界批处理；stall→host WDT；不承载 64B 线速复杂封装 | 现有；TR-471 需先 HIL 实发 |
| `self_heal`（W3H0） | S2/Supervisor | Hart0 | 初始化、50 ms 巡检、BYPASS 仲裁、自愈 | 自卡由 host WDT；W3 安全点覆盖新循环 | 现有保留 |

**Manifest 必填**：`service_id/name/class(S0/S1/S2)/harts/bridge_ch+queues/memory/budget(max cycles per batch、max descriptors per pass、average%)/watchdog/fallback/owner/generation`；编译期生成+链接断言，运行时不可自增。不新增 Buffer SRAM 表；Data SRAM 低 32 KiB 按已满保守；新状态只进 DRAM 或复用字段。

### 6.3 控制面与运行时重构（XNR-3 / XOC / 证书）

1. **批量命令环+单 doorbell**：DRAM 命令环（64 B×N，magic/version/seq/generation/ordinal/CRC）替代逐条 MIB-mailbox 中断；一次 doorbell 处理 16–64 条；host 退避轮询 ACK；整批校验/失败回滚并计数；FastTable 已验证 doorbell 模式可推广。
2. **Q8 事件聚合+中断合并**：NPU→host 先写 DRAM/W3 事件环；仅 ≥64 条或 ≥10 ms 通知一次；urgent 独立保留；环满 drop-oldest+计数，绝不阻塞数据面；保留 GPIO/PCIe/Wi-Fi 必需唤醒源；**ZC0 数据窗 `λ_IRQ,dp=0`，`λ_IRQ,sys` 先测基线并单列（建议目标≤100/s，不设无基线硬门槛）**。
3. **受控 MIB/能力传输（关键重构）**：固件已有但宿主入口缺失的能力——AN7581 紧凑 AQM/STA-Q（type41 24 KiB，需 MIB13）、FastTable（16 KiB DRAM，MIB17–20/28/29 + q5/func6）、tunnel_ext（type140 7.5 KiB，MIB22/24–27）、AOT 命令面——通过新增内核受控 transport（debugfs 或 netlink，带白名单/magic/长度/generation/seq/CRC）暴露，不依赖已不存在的 `/dev/mem` 或缺失 helper。先只读/状态，再单服务使能；写窗口只允许 SRAM/DRAM 共享窗；发布版关闭 NDBG/UART 任意写。**比重造 SRAM 表更便宜、更快、更安全。**
4. **XOC 策略编译器**：输入版本化声明（意图/UCI IR→IR），输出并签名 PPE/HWNAT 流表与隧道绑定、NPU manifest/模板/ACL/FastTable/AQM 参数、AOT 容器（verifier/CRC/证书）；带 `policy_generation`；部署 `precheck→dry-run→diff→apply→健康探针→自动回滚`；不生成任意机器码/寄存器脚本，只接受受控模板/白名单字段。
5. **Zero-CPU Certificate**：自动产出绑定 build/firmware ABI/policy_gen/内核 `.config`/板卡序列/时长/原始日志哈希的 JSON+签名；含 c_base/c_dp/s_slow/c_total、2×2、包数守恒、IRQ/wakeup、NPU 计数、Buffer/Data SRAM 水位、idle/power、72 h 稳定性；缺项/改口径即 FAIL；当前 FAIL。
6. **数据面归属与防双写**：PPE 表项由 host/驱动构建并经 NPU HWNAT API 写入；NPU 只执行 host 指定写/零化/置值，**不是自主建流**；flow 表 16K/hash seed/ageing 由 NPU 初始化；flow stats func4 未实现（`NET_AIROHA_FLOW_STATS=n`），不依赖 NPU 每流统计；先修 telemetry 包计数或用 NIC/PPE counters 交叉校验。ZC-flow 若做，必须单一写者+generation/租约+host shadow/conntrack 对账+表满回退，先影子 24 h。
7. **错误回退**：FOE miss/异常队列满→A53 慢路径；NPU 表/credit 不足→该流不卸载；Hart6 AOT 超时/trap→BYPASS/回退 ARM；Hart5/7 stall→host WDT 整簇 reload（约 400 ms 断流，需双代 FOE/租约缓解）；Q8 环满→drop-oldest+计数；租约到期→强制唤醒对账，失败只保留旧流、新流排队/拒绝；SRAM 断言不匹配→拒绝启动；未消费的大预留/大环→缩容。

### 6.4 按层落地清单

| 层 | 要做 | 不做/约束 |
|---|---|---|
| 固件（NPU） | 补服务预算/manifest 计数；批量命令/事件；修 telemetry 包计数；T11/T2/T3/T6/T8 按门禁推进；Timer2/3 采样与 HPM 标定；W3 覆盖新循环 | 不新增 Buffer SRAM 表；不启 AI；不改 EAGLE Hart 绑定；不把 Hart4 当空闲；不发布 NDBG/UART 任意写；不写未证实表 |
| 驱动（Linux） | 新增受控 MIB transport（debugfs/netlink）激活休眠能力；修 Q8 批处理/中断合并；npu_dma/SWIOTLB/coherent pool 实测与上游跟踪；debugfs 权限收紧；telemetry 计数交叉校验 | 不打开 NET_AIROHA_FLOW_STATS 直到 func4 实现；不依赖 /dev/mem；不把 host-pinned 池当模型内存；不新增 64 MiB npu_page |
| 内核配置 | PSI=y（或替代门禁）；CPU_IDLE=y+ARM_PSCI_CPUIDLE+DT idle-states（不启 SUSPEND）；挂 cgroup2；min_free_kbytes/watermark/dirty 参数；保持 MGLRU/THP/CMA/zram/zswap 关；不启用未用调试项 | 不改 1.35 turbo 基线；不把 performance 换 schedutil 除非 A/B 证明同 c_base/延迟/墙插更优；不把 DEVMEM 当长期方案 |
| DTS | 修 L2 描述（待 HIL）；补 CPU idle-states（若 PSCI 支持）；若 E1 证伪把 npu_binary 10→2 MiB（+8 MiB Linux）；若 coherent pool 推进用共享 DMA 池（16 MiB，避让 N6） | 不在未验证前加 npu_page；不把 8 MiB 余量计入首版；不改 fixed no-map 区大小直到 HIL |
| 用户态 | `xr-memd` 内存档位控制（挂 cgroup2、sysctl、暖缓存、环/收缩、告警）；`xr-policyd`/XOC 策略编译；`xr-zerocpu-cert` 证书；TR-471/采集消费者；去除冗余轮询/日志/服务；`xr-ai` 全部不装 | 不装 llama/RAG/embedding/xr-ai 网关/模型/端口；不创建 tmpfs 大文件冒充 cache；不常驻大 anon；不写 NAND 凑缓存；不在 B0/B1/B3 窗口跑后台大任务 |
| 验收/测试 | P0 真值；2×2；NIC/PPE/NPU 计数；tracepoint IRQ/wakeup；功率计；mem_budget.py check；72 h/故障注入；10G PCS 链路稳定门禁；EIP93 ESP A/B | 不签未测的 c_dp/低功耗/整机 1e5×；不把 EIP93/SOE 功劳记 NPU；不把 7.5 h 低负载 `I_task` 当 clean 基线 |

### 6.5 可选机制创新（均待验证，不进默认/Tier0 除非另批）

| 机制 | 设计 | 价值 | 依赖/状态 |
|---|---|---|---|
| **Flow-master（ZC-flow）** | FOE miss/异常→NPU Bridge→NPU 分类/构 80 B 表项→写 PPE FOE→host 只做 shadow/conntrack 对账；单一写者+generation/租约+双代 FOE | 高 churn 下 c_flow 从 host~20k 降到 NPU 2k–3k cycles/flow（估算） | 未实现；需异常入口、DRAM 流表、表满回退、影子 24 h；B12 |
| **软件在环 4-Patch** | NPU 读包头算 TTL/校验和/端口/ICMP 错误，生成常量 PATCH 值；仅经 NPU 的慢路径 | 补 v2 口径，扩展异常流处理 | 已有分片/L4S 代码；200–600 cycles/pkt，非线速；T2 |
| **AOT 数据面+特权提交代理** | Bridge ingress→work ring；AOT 只返回结果，Hart6 校验后代提交 PATCH/INSTALL_FOE；AOT 不直接写 MMIO | 可编程慢路径，策略无需重刷固件 | AOT 4×32 KiB；T3；Hart6/OP_SCRATCH 预算紧 |
| **Lease-based CPU deep-idle** | NPU+PPE 持有已建流租约（建议上限 30 s），CPU 进低功耗态；异常/续期/管理事件才唤醒；到期对账 | 把“不逐包”扩展到“可深睡”，降低 H_total/墙插 | 依赖 CPU_IDLE/idle-states、租约/双代 FOE 对账；当前 SUSPEND 关，只做 idle 值守研究；T7/B6 |
| **Zero-wakeup telemetry** | Hart6 在 TLM/DRAM ring 聚合/采样，仅达 ≥64 条或 ≥10 ms/100 ms–1 s 水位通知；host pcap 只采样归档 | 消除逐包 IRQ，支撑 `λ_IRQ,dp=0`、`W_pkt` ZC0 窗=0/批≤1e-5 | TLM/TR-471 已有；需修 telemetry 计数、环容量/丢事件策略 |
| **控制面自源模板** | P1 固定周期 LLDP/CFM-CCM TX/L2 keepalive；P2 已知邻居 ARP/NS、网关 ICMP echo、BFD echo；限速/白名单/generation/租约；异常回 A53 | 削周期/固定应答唤醒与延迟，降低 `Λ_ctl` | 先证明控制帧可绑定 NPU 通道、type=0 语义、模板字节一致；不能凑 1e5×；T4/I5 |
| **Generation-leased 双代 FOE+策略清单** | 旧/新两代 FOE+单一写者+原子切换+签名 policy_generation；老化/重路由/回滚期间旧代只读保活 | 解决建流/老化/回滚/租约竞态 | 设想要 HIL；与 flow-master 配套；不进默认 |
| **非热 Hart WFI/轮询退避** | S2/空闲 Hart 低负载时尝试 WFI/事件唤醒，数据面 Hart 保持轮询；量测 NPU 空闲功耗与响应 | 降低 NPU 8 核空转功耗，提升整机效率 | 仅研究；需 HIL 证明吞吐/尾延迟不退化；当前无 WFI 行为证据 |
| **EIP93 ESP 协作** | 用 EIP-93 authenc 做 ESP AES-CBC/CTR+HMAC 数学；A53 仍做 skb/XFRM/驱动；不接 kTLS | 降低 IPsec CPU 密码部分（实测为准） | 无 GCM/ChaCha/XFRM packet offload；小包/大包 A/B；不计 NPU/ZC0 |

---

## 7. 路线图、验收与立即行动

### 7.1 P0–P3 路线

| 阶段 | 周期 | 核心目标 | 主要交付/实验 | 退出条件 |
|---|---|---|---|---|
| **P0 真值标定** | 1–2 周 | 建立同机基线、内存/时钟/链路真值；不改数据面 | 实测 MemTotal/CPU freq/governor/L2/swiotlb/npu_dma/PLL 原值+mcycle 墙钟；Data SRAM 别名写读；E1 8 MiB；同机 c_base/c_dp/s_slow/c_total+2×2；EIP93 ESP 初测；T11/T1/T8 只读探测（Hart6）；10G PCS 链路门禁 | 可复现基线（3×60 s、0 丢包）；不写 Flash；若 c_base<5,000 只报真实倍率；确认 telemetry 计数缺失并记录 |
| **P1 ZC0+XNR+内核 PM** | 3–5 周 | 稳态数据面 ZC0/1e5× 验收；控制面批量化（ZC1）；激活休眠能力 | manifest/预算/看门狗；批量命令环+单 doorbell+Q8 聚合；**受控 MIB transport（先只读，再单服务）**；修 telemetry 计数；RAM-only 重编 CPU_IDLE/PSCI/idle-states/PSI+cgroup2；cert 流水线；B0/B1/B9 | c_base≥5,000 时 c_dp≤0.05；报 s_slow/c_total（含 Λ_ctl）；ZC0 窗 W_pkt=0、λ_IRQ,dp=0；批处理 W_pkt≤1e-5；clean I_task≥99.8%；未过 B9 只签 ZC0；72 h 稳定/Cert 可自动签发 |
| **P2 工作集+Wi-Fi/隧道/加密** | 4–6 周 | 2GB 有效利用率工作点；激活 AQM/FastTable/tunnel_ext/AOT；EIP93 实测 | A/B/A-max/B-max 档+xr-memd+cgroup2+sysctl+暖缓存；AQM/STA-Q、FastTable、tunnel_ext 宿主入口与单服务验证；Wi-Fi 7 RRO/MLO/eMLSR/隧道/分片压测；EIP93 ESP A/B；npu_binary 8 MiB/coherent pool 决策 | B2–B5/B7/B8/B10 通过；B0 零回归；A-max 97% 档满足 MemAvailable≥300、无 OOM/direct reclaim；EIP93 净收益如实报告；10G PCS 稳定门禁 |
| **P3 闭环与可选自治** | 6–8 周 | 策略闭环；B11 零 AI 断言；B12 影子研究；扩展项另立门禁 | XOC 策略编译器/写审批/回滚；B11 镜像/端口/进程断言；ZC-flow、自源模板（P1 LLDP/CFM TX→P2 已知 ARP/NS/echo）、AOT 数据面、租约深睡、单 Hart 复位、非热 Hart WFI、8 MiB/16 MiB coherent pool 逐项影子 24 h；B12 | B11/B12/B6 故障注入通过；可选全部默认关、失败回退 host；不回归 B0/B1/B3；写操作 100% 回滚；未过不启用 |

### 7.2 B0–B12 验收矩阵

| 编号 | 场景 | 核心门槛 | 当前状态 |
|---|---|---|---|
| **B0 ZC0/1e5×** | CPU 受限路径（64B/NAT/隧道/AQM；另测 256B/1518B），低 churn，FOE-hit；2×2 | c_base≥5,000 时 c_dp≤0.05（≥1e5×）；s_slow/c_total 报告（含 Λ_ctl；5 Mpps/F=0/Λ=0≈1.30、64B 线速≈0.47，不承诺整机 1e5×）；包数守恒±0.1%；ZC0 窗 W_pkt=0、λ_IRQ,dp=0；批处理 W_pkt≤1e-5；λ_IRQ,sys 报告；clean I_task≥99.8%；72 h 稳定 | 无 c_base/c_dp/cert，未通过 |
| **B1 线速** | 双 10G LAN↔WAN，1518B/256B/64B 双向 | 1518B 10G（0.813 Mpps）；256B 4.529 Mpps；64B 目标 14.881 Mpps（PPE 直通，记录 PCS/PHY 上限）；ARM 不随数据面增加；先过 10G PCS 链路稳定前置门禁 | 待实测；已知 PCS "No FBCK Lock" 风险 |
| **B2 Wi-Fi 7** | 5 GHz EHT160+6 GHz EHT320 MLO 满载 | 吞吐≥闭源基线；RRO 丢包降≥50%；无新 MLO 挂死；U_npu 在各 Hart/服务预算内；Buffer SRAM 不新增表 | 待实测 |
| **B3 尾延迟** | 快/慢 STA 并发+游戏 UDP（100B/20ms） | p99 相对基线降≥50%（目标<35 ms）；UDP 丢包<1.5%；可选功能关闭时不退化；大内存后台不并发 | 待实测 |
| **B4 流与隧道** | 10 万流新建+PPPoE/DS-Lite/MAP-T/6in4；分片/并发重组；ACL/QoS | 无抖动；隧道软中断 CPU 降≥80%；异常/分片不丢包；并发重组不交错；报 c_flow/F；ACL 实际条目匹配；64B 不做复杂封装承诺 | 待实测 |
| **B5 eMLSR** | 高频漫游/休眠 24 h | 0 次永久卡死；发生则<1 s 自恢复；B0 不退化；MLO/roam 失效重建正确 | 待实测 |
| **B6 稳定性/黑匣子** | 72 h+故障注入（Hart6 stall/BYPASS、Hart5/7 stall、CPU idle 值守/租约若启用、表满、SRAM 断言、telemetry 计数） | SRAM 零泄漏；Hart6 BYPASS 成功；host reload<2 s（参考 399–463 ms）；租约对账成功（若启用）；黑匣子快照有效；失败安全回退 | 待实测 |
| **B7 安全/代理/加密** | dae 直连+代理、FastTable ACL、SYN-cookie、WireGuard、SOE（若可用）、EIP93 ESP | 直连硬件直通；被代理由流不计 ZC0；WG 留 A53；SOE 仅在验证可用后；EIP93 小包回退计数/吞吐正确；命令写窗口白名单/生产关闭 NDBG 任意写 | 待实测 |
| **B8 EIP-93/ESP** | ESP AES-CBC/CTR+HMAC、大小包混合、错误算法、GCM/ChaCha 对照 | /proc/crypto 显示 eip93；正确性通过；收益与回退计数如实报；GCM/ChaCha 走软件；不计 NPU；无 kTLS 宣称 | 驱动已 probe；净收益待实测 |
| **B9 内核 PM/ZC2** | CPU_IDLE+PSCI+DT idle-states+PSI 最小重编 A/B、clean 档 | ZC2a：I_task≥99.8%（目标 99.9%）、λ_IRQ,dp=0、λ_IRQ,sys 实测报告（先标定，目标≤100/s 非硬门槛）；ZC2b：C-state 非 WFI 驻留 I_lp>0（若固件支持）、深 idle 唤醒延迟/吞吐回归（p99≤+5% 待标定）、墙插 A/B；1.35 vs 1.2 记录；未过只签 ZC0+I_task | CPU_IDLE/PSI 未开，未通过 |
| **B10 内存/工作集** | A/B/A-max/B-max（C 仅维护）；stress-ng/OOM；NPU SRAM 水位 | MemAvailable≥300（A 默认≥600；B 推荐≥500；拉满档≥300）；A-max/B-max 物理占用≈97%、MemFree≈55、有界环真实消费/可收缩；无 OOM/direct reclaim/kswapd 抖动；swap/zram 关；真文件缓存非 Shmem 冒充；B1/B3 不退化；UBI 写不增 | 待实测；MemTotal 需先量 |
| **B11 零运行时 AI/最小镜像** | 默认出厂镜像/进程/端口/配置审计 | 无 llama/RAG/embedding/xr-ai 网关进程/端口/配置/模型；Hart6 仅遥测+AOT；1 MiB Arena 不作 AI 预算；默认无代理/云调用；包/端口清单签名 | 设计裁决 0；需镜像断言 |
| **B12 ZC-flow/自源模板研究（可选，影子）** | flow-master、自源模板（LLDP/CFM TX→已知 ARP/NS/echo/BFD echo）、AOT 数据面、租约深睡影子 24 h | 建流成功率≥99.9%（10k flows/s 级待标定）；conntrack/FOE 对账 0 差异、0 表污染/错放漏放；host 唤醒不升；失败回退；未知/DAD/错误/变量包 100% 回 A53；模板字节一致/限速/防欺骗；不满足维持现状 | 未实现，不进 Tier0 |

### 7.3 立即开跑

1. **实测真值**：`/proc/meminfo`、`/proc/interrupts`、`/proc/vmstat`、逐核 idle、cpufreq 运行频点/governor、L2 启动日志、swiotlb 地址、npu_dma 分配、PLL 0x1FA201FC 原值+Timer0/mcycle 800 MHz 标定；确认 MemTotal 并回填 `mem_budget.py --memtotal`。
2. **补 P0 证据**：T11 只读外设普查（Hart6）、T1/T4 FOE 表项与绑定证据包、T8/T9 PMP/CPU timer 只读探测；Data SRAM 高 32 KiB 别名写读（保守构建）；E1 1 MiB Arena/8 MiB 写读与取指（Hart6、RAM-only、可回滚）。
3. **同机基线**：关 offload 测 c_base；开 PPE/NPU 测 c_dp/s_slow/c_total；2×2 四象限；包数守恒（先用 NIC/PPE 计数，telemetry 计数修复后再用）；记录实际频率/温度；若 c_base<5,000 只报真实倍率。
4. **修观测/控制前置**：修 telemetry 包计数；新增受控 MIB transport（先只读，后单服务）；RAM-only 构建 CPU_IDLE/PSCI/idle-states/PSI+cgroup2；不要等 P2 才做 PSI/内存门禁。
5. **先降唤醒，不改热路径**：Q8 事件聚合、批量命令环/单 doorbell、去除逐包 printf/mailbox/调试轮询；IRQ 亲和按现有脚本；验证 λ_IRQ,dp=0 与 W_pkt 不随 pps 增长，λ_IRQ,sys 基线单列。
6. **内存档位上实机**：先 A 默认档，再考虑 A-max/B-max；实现有界环消费/排空/紧急收缩；mem_budget.py check 接入启动/压测脚本；确认无 OOM/direct reclaim；A-max 仅在真实消费者存在时启用。
7. **加密/链路前置**：EIP93 ESP A/B（仅 AES-CBC/CTR+HMAC，记录小包回退）；10G USXGMII PCS 链路稳定门禁与重试策略；SOE 只跟踪不宣传；WireGuard/TLS 留 A53。
8. **证书与零 AI 镜像**：`xr-zerocpu-cert` 自动化（当前 FAIL）；B11 镜像断言；P3 可选自治全部默认关，先影子 24 h，不进默认数据面。

---

## 8. 风险、未决问题与红线

### 8.1 风险登记

| # | 风险/未知 | 影响 | 当前处置/需要的数据 |
|---:|---|---|---|
| 1 | 无同机 c_base/c_dp，且 1518B 简单转发可能已线速 | 1e5× 是否成立、口径 | P0 必测；c_base<5,000 只报真实倍率；1e5× 只写 c_dp |
| 2 | H_total≈6.25M 来自含流量 7.5 h 均值 | 整机 c_total/倍率 | clean 窗口重测逐核 idle/perf cycles；不承诺整机 1e5× |
| 3 | MemTotal/真缓存/Shmem 口径差异；UBI 仅 439 MiB | B10、A-max 可行性 | 实机 meminfo；真文件缓存=Cached−Shmem；不伪造 cache；A-max 需真实消费者 |
| 4 | PSI/CPU_IDLE/SUSPEND 未开、DTS 无 idle-states、cgroup2 未挂载 | ZC2/低功耗/内存压力门禁不可执行 | Gate-0 重编或替代指标；cgroup2 init；不把 idle 当低功耗 |
| 5 | L2 512 vs 256 KiB；800 MHz 固件自报；Data SRAM 高 32 KiB 别名未证 | 缓存/周期/性能模型 | P0 HIL 用启动日志/sysfs/microbench/mcycle 墙钟/写读确认 |
| 6 | npu_dma 12 MiB 余量/10.7 MiB 占用为外部估算；SWIOTLB 高窗 bounce | Wi-Fi TX 性能、NPU offload 稳定 | 本地实测 /proc/iomem、dma/coherent 分配；跟踪 16 MiB pool；不与 N6 重叠 |
| 7 | 10G USXGMII PCS "No FBCK Lock" 已知问题 | B1 线速验收 | 先过链路稳定门禁；重试/回退策略；记录上限 |
| 8 | 固件/宿主 ABI 版本漂移；AQM/FastTable/tunnel_ext/AOT 当前 dormant；/dev/mem 不可用 | 能力激活与稳定性 | 受控 MIB transport 先只读、单服务、可回滚；对齐上游 ABI；不把 Dormant 当已生效 |
| 9 | ZC-flow/自源模板/AOT 数据面/租约深睡未实现；PPE 表满后不再上送 CPU | 误放/断流/表污染 | 默认关闭；影子 24 h；单一写者+generation/租约+表满回退；不纳入 Tier0 |
| 10 | EIP93 短包 fallback/无 GCM/ChaCha/无 XFRM offload；SOE 仅 RFC | IPsec/TLS 预期落空 | EIP93 仅 crypto API lookaside，ESP A/B；TLS/WG 留 A53；SOE 仅跟踪 |
| 11 | telemetry packets rx=0 与队列活动矛盾；flow stats func4 未实现 | 包数守恒/每流统计/证书 | P0 修 telemetry 计数或先用 NIC/PPE counters；flow stats 另立实现门禁 |
| 12 | 2GB/无 swap 下大环/大 anon 造成 direct reclaim/OOM；LLM 带宽抢占 | ZC0/B1/B3 崩溃 | 有界环可收缩；cgroup2；B0/B1/B3 窗口暂停后台；C 仅维护窗口 |
| 13 | 1.35 GHz turbo 热/功耗；A53 L2 可能 256 KiB | 功耗/性能估算 | 固定 1.35 基线记录温度；schedutil A/B；不启用 1.4 四核；墙插实测 |
| 14 | NPU AI/云/本地 LLM 被误装回默认镜像 | 破坏 ZC0/2GB/验收 | B11 零 AI 镜像断言；AI 只研究/隔离；默认端口/进程/模型审计 |

### 8.2 未决问题（实现前必须回答）

1. XR1710G 实测 MemTotal/swiotlb/npu_dma 余量/PLL 原值与真实 NPU 周期；L2 实际 512 KiB 还是 256 KiB+256 KiB SRAM。
2. 10G PCS 链路问题复现率/规避策略；单口/双口 10G 稳定极限。
3. Q8/DMA 一致性、批量命令环/单 doorbell 的 host 侧实现与超时/回滚语义；telemetry 包计数修复方案。
4. 受控 MIB transport 形态（debugfs vs netlink）、白名单/权限/生命周期；AQM/FastTable/tunnel_ext/AOT 单服务启用顺序与实测收益。
5. npu_dma 12→16 MiB coherent pool 是否采用；E1 8 MiB 是否能留作 NPU 表/采样；npu_binary 缩容与否。
6. A-max/B-max 大环是否有真实取证消费者；能否满足 MemAvailable≥300 且无 reclaim/OOM；是否作为产品档而非默认。
7. CPU_IDLE/PSCI idle-states 在该 ATF/固件上是否支持；PSI 是否重编；schedutil 是否值得。
8. EIP93 ESP 在 XR1710G 上的真实吞吐/CPU 收益与短包回退；SOE 上游合并进度。

### 8.3 红线

- 不写“整机吞吐/整机效率/每焦耳吞吐 10 万倍”“8 Hart 扛 10G 64B 全特性”“ARM 绝对 0 指令/零功耗”“NPU 替代 A53 跑 TLS/路由/文件系统/LLM”“NPU 自主装 FOE 已实现/已验收”。
- 不把 EIP93/SOE/PPE/TRNG 的功劳记到 NPU；不写 EIP93 支持 GCM/CCM/ChaCha/Poly/kTLS；不在未实测前承诺 SOE IPsec 吞吐；不把 99.884% 低负载 I_task 写成低功耗/clean 已达成。
- 不用慢路径包移出分母、单核 H=1.56M 代 4 核合计、只报 c_dp 不报 s_slow/c_total 等方式凑 1e5×；不用 99.9% 命中掩盖慢路径成本；不把 telemetry packets rx=0 当无流量证据。
- 不把 Cached（含 Shmem）当 page cache；不把 MemAvailable 与 page cache 相加；不写 NAND/tmpfs/anon 伪装“2GB 拉满”；不把 MemFree 压到 0 作为 KPI；不预留不使用。
- 不在 B0/B1/B3 窗口运行后台大内存/环/模型/全量抓包；不写 Flash/改 DTS/新增 SRAM 表未走门禁；不默认装回任何 AI/LLM/云网关。

---

## 附录 A：关键口径裁定与数字复算

### A.1 裁定表

| # | 冲突/旧口径 | v3 裁定 | 证据 |
|---:|---|---|---|
| 1 | v2 称“58 个方案” | r1 表内实际 77 条（含重复/不适用）；v3 重编 18 类 153 条（含映射/证伪/研究）；不以条数代替“已实现” | t1 §0/§2 |
| 2 | v2 MemTotal≈1,866 MiB | 仅 2048−182.09 上界；预算取 ≈1,822 MiB（同板族；XR 实测优先；固定开销约 44 MiB）；page cache 50% 参考 911 MiB；阈值按 M/1822 重定 | t4 §1；t5 #11/T5-01；t6 C3 |
| 3 | v2 Cached≥933+MemFree≤55+MemAvailable≥600 同时成立 | 本机 439 MiB UBI、无 USB，真文件缓存≤420 MiB；Cached 含 Shmem；MemAvailable 是派生量不能相加；该组合不可诚实同时成立。v3 用 A/B/C 三档 + A-max/B-max（真实有界环，97% 占用，MemAvailable≈372/319≥300） | t4 §2/§5；mem_budget.py |
| 4 | v2 共享 L2 512 KiB | DTS 512 KiB vs 启动日志 256K_L2C+256K_SRAM、L2U 256 KiB；按 256 KiB 保守，待 HIL+修 DTS | t4 §4.5；t5 #1；t6 C2 |
| 5 | v2 Data SRAM 15.9 KiB/“高 32 KiB 别名已核实”/栈至 0x8402D000 | EAGLE `.data+.bss`=10,592 B（KITE 15.2 KiB）；globals 到 OP 有 5,792 B 空隙；image 95,292 B；stack7=0x84037440；高 32 KiB 别名仅注释/待写读；按低 32 KiB 保守 | t5 #21/#23/T5-07 |
| 6 | v2 CPU 深睡/tickless 深睡/PSI 门禁 | 目标内核 CPU_IDLE/SUSPEND/PSI 未开、DTS 无 idle-states；只有 WFI+tickless；PSI 门禁改重编或替代指标；ZC2 需 B9；当前只签 ZC0 | t3 §4.4；t4 §3.1；t5 #42/T5-03/04 |
| 7 | v2 1.35 GHz“默认最高”/ondemand | 1.2 GHz nominal，1.25–1.4 是 turbo；板级 cpufreq 放开到 1.35；内核默认 performance（ondemand 分支不生效）；1.35 四核持续 PASS，1.4 不进基线 | t5 #2–#5；t6 C1 |
| 8 | v2 漏掉 EIP-93/“是否服务 TLS 待测” | EIP-93 已 probe；`PE(0xfe007:0x41710041)` 第一字段 OPTION_1=0xfe007 表明 AES/3DES/AES key128/192/256/MD5/SHA1/224/256 均置位；支持 skcipher、authenc、ahash；无 GCM/CCM/ChaCha/SHA512、无 tlsdev、无 XFRM packet offload、CRYPTO_USER_API 关；不接 kTLS；只是内核 crypto API lookaside，不是 NPU/ZC0 | 目标 .config；eip93-main.c:556-567；eip93-cipher.c:203-215；dmesg；t5 #45-46 |
| 9 | **t2 §4.2 称 EIP93 运行只登记 TDES/DES+MD5** | **错误**：t2 把日志第二字段 OPTION_0=0x41710041 当 OPTION_1；实际第一字段 algo_flags=0xfe007（OPTION_1）含 AES/3DES/AES_KEY128/192/256/MD5/SHA1/224/256 全部位，按驱动会登记 AES/SHA/HMAC/authenc；EIP93_PE_OPTION_AES=BIT(2) 置位。仍支持前述边界 | eip93-main.c:561-567；eip93-regs.h:144-160；t5 #45-46 |
| 10 | v2 NPU 写 FOE 被低估/含混 | 已有通路：host 构造 80 B → HWNAT_API mailbox（func_type=1、func_id 1–5）→ NPU `sram_set_entry`/`ppe_tbl_cmd` 写 PPE entry window；HWNAT_INIT 配 16K 双 PPE/hash seed/ageing。没有 NPU 自主 key 解析/哈希/选择/老化/对账；flow stats func4 未实现、NET_AIROHA_FLOW_STATS=n | npu_ppe.c:406-470,844-1049；t5 #34-35/T5-12；t3 §3.4 |
| 11 | v2 把 AQM/STA-Q/FastTable/tunnel_ext 当已生效 | 固件已实现并占位（AN7581 紧凑 AQM 24 KiB、FastTable 16 KiB DRAM、tunnel_ext 7.5 KiB）；宿主 transport 缺失（MIB13/17–20/22/24–27 无内核入口、DEVMEM=n、helper 缺）→dormant；新增受控 MIB transport 激活 | t5 #33/#40/T5-13；t2 §5 C4 |
| 12 | “AN7581 完全放不下 QLIMIT” | 本地源码有 AN7581 专用紧凑 `HAS_AQM_STA_7581`（type41 24 KiB），反驳“完全放不下”；作者结论适用于完整 stock/50 KiB 布局；当前未启用需 MIB13；不能把 AN7583 STA-QLimit 实测外推 | t5 #40；t2 §5 C4；t1 C3/C10 |
| 13 | v2 2GB 板 SOE/IPsec 归 SOE 0-CPU | 当前 7.4 树无 SOE DT/驱动/补丁（无 993-*、无 CONFIG_NET_AIROHA_SOE）；只有外部 RFC/社区；NPU 对 SOE 0 MMIO；不纳入 Tier0。当前唯一实锤硬件加密引擎是 EIP93（仅 crypto API lookaside） | t3 §3.3/§3.6；t5 #47/T5-11；t6 C7 |
| 14 | v2 800 MHz 为“实机读数” | 是固件读 PLL 寄存器查表自报；无寄存器原值/墙钟标定；delay_us 硬编码 800；标【固件自报，待外部标定】；所有 800 MHz 换算依赖标定 | t5 #49/#15 |
| 15 | v2 99.884% 空载/telemetry 包计数 | 7.5 h 窗口含 STA/iperf3/流量；只是低负载均值；telemetry packets rx=0 与队列活动矛盾，包计数未接通；不得用于守恒证明，先修/用 NIC/PPE 计数 | t5 #50–#52 |
| 16 | v2 双层 AI/1 MiB Arena/AI 验收 | v3 默认 0 运行时 AI：NPU 微 AI、本地 LLM/RAG、云网关全部裁撤；Hart6 只遥测+AOT；1 MiB Arena 地址空闲但未实现→冻结；B11 镜像零 AI 断言；AI 只研究/隔离，不进 ZC/1e5× | t1 H 类；t2 §1；t3 §0；t4 C 档 |
| 17 | v2 npu_dma 10.7 MiB/1.3 MiB 当实测 | 机制（mt76 dev->dma_dev=npu->dev）已证；10.7 MiB 是外部 6.18/7.3 RFC 测量，本机 7.4-rc4 待测；12 MiB 池余量待实测；16 MiB coherent pool 是 RFC 备选 | t5 #41/T5-09；t2 §5 C1 |
| 18 | v2 N6 64 MiB npu_page/新增 host-pinned 大区 | 否决 64–96 MiB：无 AI 消费者、吃 3.5–5.3% MemTotal、低窗预留率 24–27%、与 16 MiB coherent pool 重叠 16 MiB；首版不新增；8 MiB 余量 E1 待测、失败则缩容还 +8 MiB Linux | t4 §4.2；t1 O7；t2 §5 C1 |
| 19 | P0 只读探测放在 Hart4 | t2 初稿把 T11/T8/T9 只读探测放 Hart4，但实机 EAGLE Hart4=ERFL 正在做 RX refill；v3 裁定：P0 只读探测在无流量维护窗口由唯一 BYPASS 的 Hart6 执行并 arm host WDT，生产不占用 Hart4；若 Hart6 忙先暂停其 AOT/遥测 | live2_npu.txt 8 Hart 标签；t2 §7 P0；本文 §3.3/§6.2 |
| 20 | t4 §5.1 的 A 档 Shmem≤320 阈值 | 与该报告 A 档预算（环 512+tmpfs16=528）矛盾；v3 统一按“环+tmpfs+余量”：A 默认≤560、A-max≤1,250、B 默认≤700、B-max≤1,000、C≤72（权重 memfd 另加 768）；脚本已更新 | t4 §2.2/§5.1；mem_budget.py check |
| 21 | 旧稿 ZC1/ZC2 与新 t3 的四口径命名冲突 | 以最新 t3 §2.3 为准：ZC0 数据面/ZC1 控制面按需/ZC2 clean-idle/绝对零（ZC3）；原“新流安装”改称可选 ZC-flow（P1 研究），不再占用 ZC1 | t3 §2.3；本文 §4.3/§6.5 |
| 22 | 整机 IRQ≤100/s 当硬门禁 | t3 §2.5/§8 指出 HZ=250、timer/beacon/管理/健康检查贡献系统 IRQ；v3 拆为数据面 λ_IRQ,dp=0（ZC0 硬门槛）与 λ_IRQ,sys 单列报告（先标定，建议目标≤100/s，不设无基线硬门槛）；W_pkt ZC0 窗=0、批处理≤1e-5 | t3 §2.5/§8；本文 §4.1/§4.6/§7.2 |
| 23 | 控制面自源模板范围（t2 窄 vs t3 宽） | t2 T4 只做 ICMP/UDP echo/error，F10 认为 ARP/ND/LLDP/CFM/BFD 等无绑定证据；t3 I5 提出 P1 LLDP/CFM-CCM TX/keepalive、P2 已知 ARP/NS、ICMP echo、BFD echo。v3 采用分阶段折中：P1 只发固定周期模板；P2 灰度已知邻居/网关自有 IP；未知/DAD/错误/变量包/协议状态 100% 回 A53；全部不进 Tier0，先证明绑定，模板签名+限速+generation+租约 | t2 §3 T4/F10；t3 §3.5/§6 I5；本文 §3.2/§4.4/§6.5 |
| 24 | c_total 未含控制面事件项 | 最新 t3 公式 `c_dp+F·c_flow/pps+Λ_ctl·c_ctl/pps+H_total/pps`；v3 加入慢路径项得 `c_dp+s_slow·c_base+F·c_flow/pps+Λ_ctl·c_ctl/pps+H_total/pps`；示例表取 Λ_ctl=0 只作算例，真实必须计入控制事件 | t3 §2.2；本文 §4.1/§4.2 |

### A.2 数字复算

- **DTS no-map**：`0x200000+0xa00000+0x10000+0x2000000+0x1000000+0xc00000+0x2c00000+0x4000000+0x7000+0x200000 = 190,935,040 B = 0xB617000 = 182.08984375 MiB`。
- **线速**：`1.25e9/(L+20)`：64B 14.881、256B 4.529、512B 2.350、1518B 0.813 Mpps；每 Hart@800MHz 每包周期 53.8/176.6/340.5/984.3；8 Hart 合 430/1,413/2,724/7,875；4×A53@1.35G 对 10G 1518B 每包可用 6,644 cycles。
- **1e5×/c_total**：`c_base=5,000, c_dp=0.05 → 1e5×`；`s_slow=1e-3` 时慢路径=5 cycles/pkt；`c_total=c_dp+s_slow·c_base+F·c_flow/pps+Λ_ctl·c_ctl/pps+H_total/pps`；取 Λ_ctl=0、F=0、H=6.25M：5 Mpps→1.30（3.85×10³×）；64B 线速→0.47（1.06×10⁴×）；整机 1e5× 需 H_total≤250k（5M）/744k（64B），当前超限 25×/8.4×。
- **H_total**：`107787.25/(26978.05×4)=99.88421%`；busy 124.95 CPU-s；`124.95/26978.05×1.35e9=6.2526e6 cycles/s`（低负载均值，非 clean）。
- **内存**：`2048=182.08984375+43.91015625+1822`；A-max：`1822−592（非环固定）−55=1175`，Shmem=1191，MemAvailable_est≈45+0.95×(320+24)=372；B-max：`1822−860−55=907`，Shmem=923，MemAvailable_est≈45+0.95×(256+32)=319；物理占用 `(1822−55)/1822=97.0%`。A/B/C 默认见 §5.2。
- **EIP93 能力**：`OPTION_1=0xfe007`：bits 0,1,2 + 13,14,15 + 16–19（TDES/ARC4/AES + AES key128/192/256 + MD5/SHA1/224/256）置位；`OPTION_0=0x41710041` 是另一字段，不是算法 flags。
- **内存带宽**：DDR4-2666×16 理论≈5.33 GB/s（单颗 16-bit；若实际 32-bit 双颗则约 10.6 GB/s，待 mbw）；NPU uncached DRAM 约 34–44 MB/s、cached 顺序读约 1.02 GB/s、Host Adaptor 64B≈185 MB/s（约 2.9 Mpps）/1500B≈252 MB/s（单 GDMA）。

---

## 附录 B：报告索引与证据入口

### B.1 v3 子报告（本目录 `reports/`）

| 文件 | 内容 | 用法 |
|---|---|---|
| [`reports/t1-landscape-v3.md`](reports/t1-landscape-v3.md) | 18 类 153 条利用全景；EIP-93/SoC 其他引擎/主机栈/上游状态；证伪 Z1–Z10；尚未开发 Top 12 | 任务 1 主索引 |
| [`reports/t2-unexplored-v3.md`](reports/t2-unexplored-v3.md) | 44 候选→14 Top（T1–T14）；逐条证据/风险/最小实验；EIP93/kTLS/SOE/TRNG 专项；F1–F22 证伪；P0 三实验 | 任务 2 主报告；EIP93 字段误读、Hart4 P0 按本文附录 A 修正 |
| [`reports/t3-zerocpu-v3.md`](reports/t3-zerocpu-v3.md) | 指标/公式/c_total 算例（含 Λ_ctl·c_ctl、批处理摊销、I_task/I_lp、λ_IRQ,dp/sys）；迁移矩阵 M01–M29；ZC0/ZC1/ZC2/绝对零四口径；架构/5 机制；Tier0/测试矩阵/路线图；v2 纠正 | 任务 3 权威增量；主文档 B0–B12 为其落地的项目验收编号 |
| [`reports/t4-memory-v3.md`](reports/t4-memory-v3.md) | 2GB 物理账本/MemInfo 语义/真缓存上限；A/B/C 三档；参数与 PSI 替代；NPU 增量裁决；B10 | 任务 4 主报告；A-max/B-max/Shmem 口径按本文 §5.2 与追补 |
| [`reports/mem_budget.py`](reports/mem_budget.py) | `dts`/`budget`/`check`（A/B/C/Amax/Bmax）可复算脚本 | 复算与门禁辅助 |
| [`reports/t5-source-audit-v3.md`](reports/t5-source-audit-v3.md) | 60 项证据审计、T5-01~T5-20 修正、新能力 Top 10、HIL 清单、复现命令 | 源码/配置/实机审计权威 |
| [`reports/t6-external-v3.md`](reports/t6-external-v3.md) | 外部情报、40 条 URL、v2 冲突 C1–C13、未检索到项 | 外部状态与 URL 索引（访问日 2026-12-16） |

### B.2 本地证据（保留）

- v2 主报告与子报告：`docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md`、`refactor-v2/reports/r1…r5b-*.md`（历史口径按本文附录 A 修正后使用）。
- DTS：`target/linux/airoha/dts/an7581.dtsi`、`an7581-npu-wlan.dtsi`、`an7581-npu-mt7996.dtsi`、`an7581-gemtek-common.dtsi`、`an7581-gemtek_xr1710g-ubi.dts`。
- 内核构建配置/源码：`build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config`、`drivers/net/ethernet/airoha/{airoha_npu.c,airoha_ppe.c}`、`drivers/crypto/inside-secure/eip93/*`、`mt76`、`net/tls`、`mm/show_mem.c`、`mm/mm_init.c`。
- 固件/工具：`.npu-moonshot-tmp/ClankerNPU/`（`npu_config.h`、`npu_regs.h`、`npu_main.c`、`npu_ppe.c`、`npu_mbox.c`、`npu_timer.c`、`npu_sta_q.c`、`npu_sram.c`、`npu_fasttab.*`、`npu_tunnel_ext.*`、`npu_op.*`、`docs/*.md`、`build/AN7581_MT7996_eagle/firmware.map`）；`.npu-moonshot-tmp/LibrANPU/`；`package/utils/npu-moonshot/`。
- 实机日志：`.npu-moonshot-tmp/live2_npu.txt`、`live2_head.txt`、`live2_dmesg_log.txt`、`live2_series.txt`、`live2_queues.txt`、`hil-phase1-boot.log`、`uboot-ram-boot.log`。
- 外部关键 URL（访问 2026-12-16）：Airoha AN7581 产品页/简中页；OpenWrt 合并提交 980a7404；LKML NPU 地址窗 RFC（2610.3/00453）与回复（2026/10/26/518）；SOE RFC（2606.1/13044）；nf_flowtable 文档；cgroup v2 文档；zram/zswap/PSI 文档；ncnn A53 基准；PsPIN ISCA'21；完整 40 条见 t6 §8。

### B.3 维护规则

任何新表/新模型/新接口/新内核配置合入前，先更新本文附录 A 的裁定，并复跑对应 B0–B12 门禁。子报告中的未复核数字不得直接进入验收或宣传口径；所有未实测项保持【待实测/推算/研究】标签，直到 XR1710G 同机 HIL 给出原始日志与可复现证书。

> **v3.0 定稿一句话**：**把已知流交给 PPE，把 Wi-Fi/状态慢路径交给 NPU，把可用的加密数学交给 EIP-93，把控制面留给 A53；用受控 transport 唤醒休眠固件能力，用有界内存把 2 GB 吃满，用同机证书把“数据面 10 万倍/CPU 每包 0 触碰”钉死，而不是把物理不成立的整机 10 万倍写进承诺。**
