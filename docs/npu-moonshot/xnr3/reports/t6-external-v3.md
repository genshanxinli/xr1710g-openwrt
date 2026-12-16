# T6 · 外部技术情报：Airoha AN7581/AN7583、XR1710G、MT7996E 与 Zero-CPU 数据面（v3）

> 检索日期：**2026-12-16**（本文所有 URL 的访问日期均为 2026-12-16）。方法：`web_search`/`web_fetch` 公开检索，未使用任何非公开渠道；本仓库内部文档只用于"与 v2 假设对照"，不计作外部证据。
> 证据等级：**【官方】** 芯片厂商产品页、官方文档、内核文档；**【上游】** 已合并的 Linux/OpenWrt 提交或 netdev/netfilter 邮件列表补丁；**【上游·未合并】** RFC / 仍在审阅的补丁；**【学术】** 会议论文/预印本；**【社区】** 论坛、GitHub 社区项目、媒体与个人整理；**【推测】** 本报告推断。每条关键事实后标注 `[n]` 与等级，`[n]` 对应 §8 的 40 条 URL 清单。
> 篇幅约束：仅写本文件；不修改仓库其它文件；不提交 commit。

## 0. 结论摘要（10 条）

1. **AN7581（旧名 EN7581）的官方定位是 10G-PON CPE SoC：4 核 ARM + 8 核 RISC-V NPU（Airoha 营销名 "Xessor"），NPU 被定位为"网络处理器 + Wi-Fi 加速器"，不是 AI 加速器。** 官方列出的软件栈含 OpenWrt/Linux/RDK-B/prplOS、TR-471、EasyMesh [1][2]（官方）。公开资料未检索到 Xessor 的 AI/遥测/微推理用例或性能数据。
2. **上游主线已有完整的"PPE 硬件流卸载 + NPU 驱动 + WLAN 卸载"三件套**：`airoha_eth` flowtable hw offload（2025-02-28 v8 并入 net-next [4]）、"Introduce Airoha NPU support"（2025-03-04 [5]）、NPU WLAN 回调（2025-07 [6]）、PPE RX WLAN offload（2025-08-26 合入 [9]）；**NPU 在 EN7581 上是 PPE 表的配置/采集通道**："airoha_eth driver configures and collects data from the PPE module via a Network Processor Unit (NPU) RISC-V module" [5]（上游）。
3. **SOE 仍只有 RFC**（2026-06-14，7 补丁，+3342 行；native ESP/NAT-T 内联卸载，走 Ethernet/QDMA 提交、PPE 绑定流，未进 net-next；测试基于 OpenWrt 6.18 树）[12]（上游·未合并）。社区 W1700K 构建声称 SOE 隧道模式 IPsec 约 **5 Gbps**（PC↔PC、`ip xfrm`）[40]（社区）。
4. **mt76/mt7996 的 NPU 卸载已从 2025-07 RFC [7] 演进到 2026-01 的 `mt7996 NPU offloading v2` 17 补丁系列（覆盖 MT7990-Eagle 等）[8]（上游）**；mt7996 同时具备 WED/RRO（v3.0/v3.1）与 MLO 能力，RRO 逻辑与 WED 已解耦以复用到非 WED 路径（见 [8] 引用系列与主线提交）。
5. **XR1710G 的 OpenWrt 官方支持已于 2026-11-24 合入 main（snapshot）**（PR #26296 的合并提交 [16]；PR 历史 [14][15]），设备包固定 `airoha-en7581-mt7996-npu-firmware`；**已知问题：2×10G（RTL8261BE）可能出现无链路/掉链，原因是 AN7581 USXGMII PCS 偶发 RX 校准失败（"No FBCK Lock"）** [16]（上游）。
6. **2 GiB 板上的 NPU 地址窗问题是真实的、且已由 Airoha 确认**：NPU 只能寻址 `0x80000000–0xbfffffff`，高地址别名低 1 GiB；2 GiB 板上 mailbox 的 swiotlb bounce 落到 `0xff6cf000`，导致 NPU 版本读回 0.0、mt76 不绑定卸载；RFC 提议 16 MiB coherent pool（实测落在 `0xbf000000–0xbfffffff`），**mt76 的 NPU rings/RRO/TXD 实测占用约 10.7 MiB** [10][11]（上游·未合并 / 上游回复）。
7. **W1700K（与 XR1710G 共用 `an7581-gemtek-common.dtsi`）公开启动日志**：`Memory: 1865476K/2095100K available … 226180K reserved`（约 1821.8 MiB 可用 / 2046 MiB 总物理内存），列出 atf 2 MiB、npu-binary 10、qdma0 32、qdma1 16、npu-pkt 44、npu-txpkt 64、npu-txbufid 26 KiB、npu-ba 2 MiB 等 no-map 区；**启动 CPU 频率 1200 MHz**，`L2C_type: 256K_L2C+256K_SRAM`，L1D/L1I 各 32 KiB，`airoha-npu` 报 `NPU fw version: 0.1111` [18]（社区，内核日志原文）。
8. **AN7581 上"LAN 走 PPE、Wi-Fi 才走 NPU"，且作者称 AN7581 的 SRAM 放不下 QLIMIT**（"QLIMIT cannot be apply on 7581 due to lack of available SRAM capacity"）；NPU 固件因需维持 ABI 兼容存在低效，作者宣布将重写以适配 OpenWrt 与上游 mt76 [19]（社区，项目作者本人）。
9. **行业"CPU=0"数据面共识 = 首包慢路径 + 显式 flow add + 异步/批量下发硬件 + 稳态流表缓存命中绕过主机栈**：nf_flowtable 文档明确"前若干包仍可能走软件流表直到 workqueue 把流下发硬件"、区分 `[OFFLOAD]` 与 `[HW_OFFLOAD]`、并警告流表是缓存，目的 MAC 或出接口变化会 stale [22]（官方文档）；NVIDIA ASAP2 把 OVS 数据面放进 ConnectX eSwitch、控制面不动 [31]；DPDK `rte_flow` 用 group/meta/mark/tag 建模分层卸载、且部分卸载的隧道包可能被硬件改写后再回应用 [32]；RISC-V 的 PsPIN（ISCA'21）用多簇 RV 核 + 专用队列/DMA 在周期精确仿真中达 400 Gb/s、64B 包 26 ns、22 nm FDSOI 18.5 mm² [33]（学术）。
10. **A53 与 2 GB 参考**：Cortex-A53 是 ARMv8.0，**没有 dotprod（SDOT/UDOT，ARMv8.2 起）** [34][35]；ncnn 在 Raspberry Pi 3B+（4×A53@1.4 GHz）实测 MobileNet int8 **67.03 ms**、fp32 108.66 ms（4 线程）[36]（社区基准）→ 折算 int8 有效约 **8.5 GMAC/s**（按 MobileNetV1 224 约 5.7 亿 MAC 估算），1.35 GHz 约 8.2 GMAC/s，**低于 v2 的 10.8–21.6 GMAC/s "峰值估算"**，说明后者只能作上界。内核 zswap 必须有 swap 后端、zram 是"以 CPU 换内存"且文档说大于 2× 内存无意义、预期压缩比约 2:1 [24][25] → 支持 v2 "首版无 swap/zram" 的取舍，但所有内存阈值必须以实测 `meminfo` 重定。

---

## 1. 芯片与上游事实（任务 1）

### 1.1 AN7581/EN7581 产品定位与命名

- **官方规格（AN7581 产品页）**：`10G-PON SoC`；Host Processor = Quad-Core ARM CPU + 8-Core RISC-V Network Processor；WAN 支持 XGS-PON、10G-EPON、10G DPoE、NG-PON、XG-PON、GPON、EPON、xDSL、Ethernet；Wi-Fi 6/6E/7 三频/双频；Packet Processor = Smart Packet Accelerator + Flexible Network Processors；软件列 OpenWrt、Linux、RDK-B、prplOS、TR-069/098/181/143/369/471、BBF.247、EasyMesh/prplMesh；应用=10G-PON 家庭/企业网关 [1]（官方）。
- **官方宣传口径（简中页）**：`AN7581 is an XGS-PON/GPON SoC integrating CPU and NPU`，NPU 名为 **Xessor**，`RISC-V-based 8-core NPU`，`acting as network processor and Wi-Fi accelerator`，宣称 `performs almost all the network processing workload` 并以最低功耗/最高性能功耗比为卖点 [2]（官方，营销声明，无第三方复现）。
- **命名**：社区与上游长期并用 `en7581`/`an7581`（SoC 从 Econet 转入 Airoha 后更名）；OpenWrt 合并提交的 compatible 同时保留 `airoha,an7581` 与 `airoha,en7581`，2026 年的 SOE RFC 标题仍用 EN7581 [12][16]（上游）。
- **SoC 变体与频率（社区整理，未获官方确认）**：AN7581CT 900 MHz 四核；AN7581DT 1.2 GHz 四核 + 4 核 NPU；AN7581GT 1.3 GHz 四核 + 8 核 NPU；AN7581PT 1.4 GHz 四核；AN7581ST 2.4 GHz 双核 [37]（社区/媒体）。**"1.35 GHz" 未在任何官方或社区规格中出现**；它只出现在 OpenWrt 的 OPP 表（1.25/1.3/1.35/1.4 GHz 均标 `turbo-mode`，本地树核对）→ 应视为 turbo/板级策略而非出厂默认频率。

### 1.2 NPU 架构公开信息（与"未检索到"）

- 公开可确认：AN7581 NPU 为 **8 核 RISC-V** [1][2]（官方）；ClankerNPU README 描述为"RV32IMC harts 的 cluster，无 OS/无 MMU，每 hart 一个 polling loop，负责 Wi-Fi 转发、隧道头改写与 GPON 上行调度"，并给出全家桶：**AN7552 = 2 hart/256 KB SRAM，AN7581 = 8 hart/480 KB SRAM，AN7583 = 6 hart/512 KB SRAM** [20]（社区项目）。
- 上游驱动侧可确认：NPU 是一个独立的平台设备（`airoha,en7581-npu` / `airoha,an7583-npu`），带固件加载、mailbox、每核 watchdog、debugfs；`airoha_eth` 通过它配置/读取 PPE [5][8][11]（上游）。
- **未检索到**：Airoha 官方 NPU ISA/寄存器手册、核频率、桥通道数、4-Patch、SRAM 布局、PPE 表项数等寄存器级资料；ClankerNPU 的分类（8 hart/480 KB、I$/D$ 各 8 KiB、64 B 行、800 MHz 本地读数等）属于**逆向与实测**，公开来源只有该社区项目 [20]，不应写成"官方参数"。
- **未检索到**：Airoha 官方把 NPU 用于 AI 推理、遥测、微 AI 的任何公开资料或数字；官方定位始终是"网络处理/Wi-Fi 加速" [1][2]。

### 1.3 PPE / SOE / QDMA

| 模块 | 公开事实 | 证据 |
|---|---|---|
| PPE（Packet Processor Engine） | 从 GDM→PSE 转发流量学习 5-tuple flower 规则；nft flowtable 下发后由 PPE 硬件加速；`airoha_eth` 经 NPU 配置并回收 PPE 数据 | [4][5][6] 上游 |
| PPE RX WLAN offload | "offload traffic received by the MT76 driver (wireless NIC) and forwarded by the PPE to the ethernet interface"；v3 于 2025-08-26 合入 net-next | [9] 上游 |
| PPE 与发射 | 新建流的 5-tuple 卸载只由 PPE 完成；NPU 负责"无线侧"逐帧转发/重排（见 ClankerNPU） | [20] 社区 |
| QDMA | 以太收发队列/DMA 引擎；SOE RFC 明确由 Ethernet/QDMA 路径向 SOE 提交包、由 PPE 路径绑定 ESP 流 | [12] 上游（QDMA 细节见 SOE RFC） |
| SOE（Secure Offload Engine） | 内联 ESP 卸载（native ESP + NAT-T），Ethernet/QDMA 提交、PPE 绑定 ESP 流，挂 `xfrmdev_ops` 与 `NETIF_F_HW_ESP`；不暴露为独立 crypto 平台驱动；`GSO_ESP`/`HW_ESP_TX_CSUM` 暂缓；仅 RFC、基于 OpenWrt 6.18 树测试 | [12] 上游·未合并 |
| SOE 社区实测 | W1700K 社区构建：SOE 驱动 inline IPSec ESP encap/decap + NAT-T；PC↔PC `ip xfrm` 约 **5 Gbps**，仅隧道模式 | [40] 社区 |

- 上游 2026 年还有 `net: airoha: npu: ... wdt_work`、`load the firmware without the sysfs fallback`、`remove dead MT7996 NPU firmware declarations` 等修补，说明 NPU 驱动已进入"质量维护"阶段而非初期（本轮检索见但未单列 URL）。
- **未检索到** QDMA/PPE/SOE 的官方寄存器手册；以上均为 upstream 代码与补丁描述。

### 1.4 Linux 上游 Airoha NPU/PPE 时间线（按证据日期）

| 日期 | 事件 | 状态 | 引用 |
|---|---|---|---|
| 2025-02-28 | `[PATCH net-next v8 00/15] Introduce flowtable hw offloading in airoha_eth driver`（5-tuple flower→PPE） | 已并入 net-next | [4] |
| 2025-03-04 | `net: airoha: Introduce Airoha NPU support`（NPU 平台驱动；PPE 经 NPU 配置） | 已并入 | [5] |
| 2025-07-22 | `[RFC mt76 v2 0/4] Add NPU offload support to MT7996 driver`（经 nf flowtable API） | RFC | [7] |
| 2025-07-23 | `[PATCH net-next v5 0/7] net: airoha: Introduce NPU callbacks for wlan offloading`；新增 `airoha_offload.h` 259 行、WLAN 内存初始化、IRQ 回调、使能 core3 | 已提交/并入 | [6] |
| 2025-08-26 | `[PATCH net-next v3 0/3] Add PPE support for RX wlan offload` | 已并入 | [9] |
| 2025-10 | AN7583 以太支持（含 "Configure SRAM PPE entries via the cpu" 等） | 检索可见、已并入 | 本轮未单列 URL |
| 2026-01-22 | `[PATCH mt76 v2 00/17] mt7996: support for MT7996 NPU offloading`（Eagle/7990，修正 NPU reset、RRO、TX 队列） | 迭代中 | [8] |
| 2026-06-14 | `[RFC PATCH net-next 0/7] net: airoha: add EN7581 SOE ESP packet offload` | RFC，未合并 | [12] |
| 2026-10-24 | `[RFC net-next 0/3] net: airoha: npu: keep NPU-shared DMA buffers in the NPU window` → coherent pool | RFC，未合并 | [10][11] |

- 补充（检索可见，未列入 40 条）：2026-07 有 `net: airoha: add preliminary support to configure tx hw QoS queue during flowtable offloading`（在 PPE FOE 表项中写 `AIROHA_FOE_QID`，优先级目前恒 0 因 netfilter 尚未传 skb priority）；2026-10 有 `keep PPE offload when NPU refuses flow stats`（NPU 不支持 flow counters 时不让 PPE 卸载初始化失败）。这说明**PPE 与 NPU 的能力边界在上游被显式拆开**，NPU 固件能力不足不应阻断 PPE 卸载。

### 1.5 AN7583 对比（官方 + 社区）

| 维度 | AN7581 | AN7583/AN7553 | 证据 |
|---|---|---|---|
| 官方定位 | 10G-PON SoC，4 核 ARM + 8 核 RISC-V NPU，Wi-Fi 7 三/双频，TR-471 | 10G-PON/GPON WAN，**双核 ARM CPU** + RISC-V NPU，Wi-Fi 8/7 双频，Packet Processor 含 "High-speed tunnel/crypto engine" | [1][3] 官方 |
| NPU 规模 | 8 hart / 480 KB SRAM | 6 hart / 512 KB SRAM（含 GPON DBA 专用 hart 功能） | [20] 社区 |
| 加速器命名 | "Xessor" NPU | 官方页未给 NPU 名；AN7583 硬件设计指南（2024-09）称 "Xmart Packet Accelerator (XPA)"、1.2 GHz ARM CA53 双核 | [2][3] 官方 |
| 典型用例 | 10G-PON 路由/网关 | 10G-PON 网关，Wi-Fi 8/7 双频 | [3] |
| 上游状态 | PPE flowtable offload + NPU + WLAN offload 均已入主线 | 以太/PPE 支持晚半年（2025-10），NPU 节点 2025-10 才加，固件后续补 | [5][8] |
| 社区实测 | 8 核但作者称装不下 QLIMIT | ClankerNPU 基准：AN7583+MT7993，游戏流 p50 94–131 ms→20–31 ms，丢包 23–37%→0–1.5% | [19][20] 社区 |

结论：AN7581 与 AN7583 **不是同构可互换**：CPU 核数/NPU 核数/SRAM/频率/功能（GPON DBA、Wi-Fi 频段）全不同，AN7583 的 QLIMIT 成功不能直接外推到 AN7581。

### 1.6 Gemtek XR1710G 硬件规格与 OpenWrt 支持

- **硬件规格（OpenWrt 合并提交，2026-11-04 提交、2026-11-24 合并 [16]）**：SoC **Airoha AN7581GT，4× Cortex-A53**；RAM **2 GiB DDR4-2666（ESMT M16U8G16512A）**；Flash **512 MiB SPI-NAND（Winbond W25N04KV）**；WLAN **MediaTek MT7996（BE19000）**，2.4 GHz 4×4 MT7976GN、5 GHz 4×4 MT7977BN、6 GHz 4×4 MT7977AN；以太 **2×10 GbE（RTL8261BE，wan/lan2）+ 2×1 GbE（AN7581 内建 switch，lan3/lan4）**；风扇由 I2C 的 Nuvoton NCT7802 控制；电源 12 V/5 A；U-Boot 2014.04-rc1 "AXON 1.6"（签名，厂商 BMT/BBT）；无 USB。设备包：`airoha-en7581-mt7996-npu-firmware fitblk kmod-hwmon-nct7802 kmod-mt7996-firmware wpad-basic-mbedtls rtl826x-firmware` [16]（上游）。
- **与 W1700K 的关系**：两者只差 lan3/lan4 的 LED 与 label MAC，共用 `an7581-gemtek-common.dtsi`；XR1710G 去掉了 Silabs BT/Zigbee 与 Airoha GPS [14][16]（上游）。
- **支持状态**：OpenWrt **main/snapshot** 已有 `gemtek_xr1710g-ubi` 镜像（[17] 官方构建器；2026-11-25 论坛确认"PR was merged yesterday, device is now officially supported… pay attention to the known issues paragraph" [18] 社区）。截至 2026-12-16，未检索到其进入某个已发布稳定版的记录；稳定版需自行核对。
- **已知问题（必须写进 v3 风险）**：10 GbE（wan/lan2）可能无链路或掉链：AN7581 USXGMII PCS 偶发 RX 校准失败（"No FBCK Lock"）with RTL8261BE；PCS 与 PHY 修复另行走 [16]（上游）。
- **FCC**：FCC ID `MXF-XR1710G`，Gemtek 代工、Brightspeed 品牌 Wi-Fi 7 路由（fccid.io 可查；本轮检索见，不计入 40 条）。

### 1.7 MT7996/MT7996E 卸载能力

- **硬件**：MT7996 是 MediaTek Wi-Fi 7（802.11be）PCIe 器件，BE19000，三频并发 4×4:4SS、4096-QAM、320 MHz（mt7996 初始补丁说明，检索可见；本轮未单列 URL）。XR1710G 用 MT7996（BE19000）+ MT7976GN/MT7977BN/MT7977AN [16]（上游）。
- **卸载层次**：
  1. **WED/RRO（硬件接收重排/聚合）**：mt7996 的 RRO v3.0/v3.1 与 WED 解耦；"RRO EMI rings only need to be allocated when WED is not active"（WED off + RRO on 命令超时修复），HW-RRO v3.1 支持 MT7992（检索可见的主线提交）。含义：HW-RRO 在**没有 WED 模块**时也走软件登记路径，是 Airoha 平台上可用的无线接收卸载位。
  2. **NPU 卸载（Airoha 特有）**：mt76 经 nf flowtable API 把"MT76 NIC ↔ Airoha 以太"的转发交给 NPU，控制面是内核 flowtable；2025-07 RFC [7] → 2026-01 v2 17 补丁（Eagle/7990）[8]。
  3. **MLO**：主线 mt7996 支持 MLO（多链路）与 320 MHz；MLO 的跨链路/漫游切换会与 flowtable 缓存 stale 问题叠加（见 §2.1）[22]（官方文档的通用限制）。
- **未检索到**：MediaTek 官方公开的 MT7996E "CPU=0" 数据面白皮书；"RRO/WED 能省多少 CPU"的官方数字。相关数字只能来自社区/实测。

### 1.8 Airoha SDK / 固件公开信息

- **固件在 linux-firmware**：OpenWrt 的 linux-firmware 包已含 `airoha-en7581-npu-firmware`；2026-03-04 追加 **EN7581/AN7583 NPU variant firmware**，其中 EN7581 的 NPU variant 专门用于**配 MT7996 的器件** [13]（上游）。
- **OpenWrt 支持**：上述固件包进入 OpenWrt v25.12.4（cherry-pick 自 57bf713e）[13]；XR1710G 镜像默认依赖 `airoha-en7581-mt7996-npu-firmware` [16]。
- **Airoha SDK**：**未检索到** Airoha 官方公开的 SDK 源码或下载页；官方产品页只列"OpenWrt, Linux, RDK-B, prplOS"软件支持 [1]。公开可见的只有 linux-firmware 二进制与社区逆向/树（ClankerNPU/LibrANPU、hurryman2212 的 W1700K 测试树，[12] 中引用）。

### 1.9 ClankerNPU / LibrANPU 是否公开

| 项目 | 状态 | 主要内容 | 证据 |
|---|---|---|---|
| ClankerNPU (`ClankerConstruction/ClankerNPU`) | **公开 GitHub**，至 2026-09 约 22 star；README 称 "Clankered firmware for Airoha NPU" | 裸机固件，AN7552/7581/7583；无 OS/MMU；每 hart 轮询；Wi-Fi 转发、隧道头改写、GPON DBA、TR-471；各 SoC×WiFi 组合独立镜像 | [20][19] 社区 |
| LibrANPU (`ClankerConstruction/LibrANPU`) | **公开 GitHub**，描述 "Open-source implementation for Airoha NPU. WIP, do not use." | ABI v2 的固件 + 主机驱动；含 driver（devlink/health/debugfs/wlan/rxbuf/cmd/core）、firmware（arch/core/ctl/dbg/lib/soc/wlan）、单元与 QEMU 测试；QEMU `virt` 上跑镜像 | [21] 社区 |
| OpenWrt 论坛帖 | 2026-09-23 发布，作者持续回复 | 作者：AN7581 上只有 Wi-Fi 流量走 NPU，LAN 直接走 PPE；QLIMIT 因 SRAM 不足无法用于 7581；当前 NPU 代码需保 ABI 兼容导致低效，将从头重写以适配 OpenWrt 与上游 mt76；测试者反馈 LAN offload 满速 0% CPU 但 WLAN offload 没生效（2026-10-04） | [19] 社区 |

- **推断**：ClankerNPU 是"功能 PoC + 实测来源"，LibrANPU 是"上游化的重写方向"；两者都不是 Airoha 官方 SDK。v3 若引用 ClankerNPU 的周期/延迟数字，必须标注"社区项目实测，非官方"。

---

## 2. 行业对标：DPU/SmartNIC 如何实现 "CPU=0" 数据面（任务 2）

### 2.1 Linux nf_flowtable 硬件卸载：参考语义（也是 Airoha 用的框架）

- **模型**：首包走完整 IP 转发路径成功后才允许 `flow add`；第二条起命中流表则经 `neigh_xmit()` 绕过经典路径与后续 Netfilter 钩子；miss、分片、TCP RST/FIN、超 MTU 的包回到慢路径；流表项同时保存 NAT 配置并在 `neigh_xmit` 前递减 TTL；支持 L3 IPv4/IPv6 + L4 TCP/UDP，VLAN/PPPoE 与 bridge 端口自 5.13 起支持 [22]（官方文档）。
- **硬件卸载**：`flags offload` 后由 **workqueue 异步把流下发硬件**；文档明确"a few packets might still run over the flowtable software path until the workqueue has a chance to offload"，即**建流瞬间不是 0 CPU**；conntrack 用 `[OFFLOAD]`（软件快路径）与 `[HW_OFFLOAD]`（硬件卸载）区分 [22]。
- **失效模型**：文档"Limitations"指出 flowtable 是缓存，**目的 MAC 或出接口变化时表项会 stale**（硬件卸载模式同样受影响）[22]。对应路由器场景：STA 漫游、MLO 链路切换、eMLSR、桥端口变动都必须触发流表失效/重建，否则会出现"连通但走错口/黑洞"。
- **Airoha 位置**：Airoha 的 PPE 5-tuple 卸载即挂在这个框架下 [4][6][9]；有线走 PPE 的 nf flowtable 卸载（NPU 配表），无线走 NPU 回调 + PPE RX WLAN offload。**所以对 v3："CPU=0" 的正确表述是"已建流稳态 0 唤醒/0 中断"，首包、建流 workqueue、流失效重建、异常包永远有 CPU 成本。**

### 2.2 商用 DPU/SmartNIC 的控制/数据面分离

- **NVIDIA ASAP2（ConnectX-5 及以后）**：OVS 的数据面（12-tuple 匹配/转发）在网卡 Embedded Switch/eSwitch 内完成，**OVS 控制面保持不变**；官方称免 CPU 开销地提升 OVS 性能 [31]（厂商官方）。这是"控制面软件 + 数据面硬件"最清晰的商用范式。
- **DPDK `rte_flow`**：厂商无关的流分类卸载 API；pattern/action 原语；用 `group`、`meta`、`mark`、`tag` 建模高层对象；**隧道包可能被硬件改写后"部分卸载"再回到应用**；应用需处理"硬件已修改"的包 [32]（官方文档）。
- **共性（对 Airoha 的映射）**：
  1. 控制面负责学流、下策略、处理异常/老化；数据面负责命中流；
  2. 硬件加速有"慢路径兜底"与"部分卸载/降级"状态；
  3. 流表/缓存有 stale 与容量边界，需要 aging/同步；
  4. 性能收益必须用"卸载命中率 × 每包 CPU 成本"分解，而非只看整机吞吐。
- **结论**：Airoha 的 NPU 在体系上相当于"网卡内嵌入式处理器"（配置 PPE、跑无线侧有状态逻辑），并不是"算力加速器"；v3 保留 NPU 作为数据面代理、砍掉 AI，与行业范式一致。

### 2.3 RISC-V 协处理器用于数据面的案例

- **PsPIN（ISCA'21，ETH Zurich）**：开源 sPIN 实现，**多簇 RISC-V 架构**的 in-NIC 轻量处理单元；用户以 handler 函数形式指定"每包/每消息在 NIC 上执行"的计算；周期精确仿真显示 400 Gb/s，64B 包 26 ns 延迟，22 nm FDSOI 面积 18.5 mm² [33]（学术）。它证明"多核简单 RISC-V + 专用队列/DMA"可以撑数据面，但前提是**专用硬件流水线 + 固定负载模型**，不是通用计算。
- **Airoha Xessor**：官方 8 核 RISC-V NPU，定位"网络处理器 + Wi-Fi 加速器" [1][2]（官方）。这是本项目 NPU 的真实同类案例。
- **未检索到**：公开的"Airoha NPU 用于遥测/微 AI"的案例或厂商文档；也**未检索到** RISC-V 网络协处理器上"微 AI 推理"的成熟商用案例（多为研究原型）。若 v3 仍保留遥测/AOT（非 AI），外部证据只能支持"数据面/遥测类有状态处理"这一用法，不支持"AI 推理"。

### 2.4 批处理中断 / event aggregation / zero-copy

- **NAPI**：设备 IRQ 触发后调度 NAPI 实例处理事件；也可不发 IRQ 直接忙轮询；`budget` 限制一次轮询处理的 RX 包数；实例与 IRQ/队列常为 1:1:1；可用独立内核线程做 NAPI [28]（官方文档，中文版）。含义：**把"每包一中断"改成"每批一中断"是 Linux 的标准答案**，对应 v3 的"批量命令环/单 doorbell/Q8 事件聚合 ≥64 条或 ≥10 ms 才通知"。
- **中断抑制/挂起**：`gro_flush_timeout`、`defer_hard_irqs`、`irq-suspend-timeout` 等每 NAPI 参数（netdev-genl）用于在应用 epoll 拉包时挂起设备 IRQ，文档要求权衡不同 `gro_flush_timeout` 的代价 [30]（上游）。含义：聚合延迟与唤醒次数是**显式取舍**，必须在 p99/CPU 两个维度同时验收。
- **RPS/RFS/XPS**：RPS 把 RX 包软分派给其他 CPU，RFS 让流跟随应用所在 CPU，XPS 选 TX 队列 [27]（官方文档）。但**硬件卸载命中流绕过主机栈，RPS/RFS/NAPI 对这些流不再生效**——否则会误把 offload 流也算进 CPU 侧调优。
- **AF_XDP zero-copy**：帧直接进用户态 UMEM；zero-copy 模式受 NIC 硬件支持与帧数上限约束；默认是 copy 模式 [29]（官方文档）。含义：**zero-copy 不是"打开开关"，而是需要驱动/硬件支持与专门 API**；对应 v3 的 4-Patch/descriptor 零拷贝必须逐路径验证。

### 2.5 性能/效率度量与反作弊实践（外部可引用）

- **度量工具**：`perf stat -e cycles,instructions,...` 采 PMU 计数器（[39] 手册）；`perf stat` 支持 symbolic/raw PMU 事件。对应 v2 的 `cycles/pkt` 口径，必须有同口径基线。
- **业务级质量度量**：Broadband Forum **TR-471 / OB-UDPST** 的背景文章指出：传统 TCP 速度测试描述不了真实体验且大带宽测不准；现代宽带承载云游戏/视频会议/远程办公/IoT，需要"稳定性、响应性、可靠性"并重的方法学 [38]（标准组织博客）。对应 v3 的 RTT/p99/丢包指标，不应只报吞吐。
- **反作弊要点（基于上述文档的推理，标【推测】）**：
  1. **基线必须关 offload**：否则 c_base 被硬件加速污染；且 nf_flowtable 首包与 workqueue 异步下发意味着"前若干包/建流阶段"天然有 CPU 成本，必须单独计 `c_flow` 或剔除热度过低样本 [22]。
  2. **归属消融**：`{FOE/PPE on/off} × {NPU on/off}`；上游事实说明 PPE 配表既可能走 NPU 也可能由 CPU 直接写 SRAM（AN7583 系列），因此"关 NPU"不等于"关 PPE"，必须分别计数 [5][9]（上游）。
  3. **包数守恒与硬件计数**：`conntrack -L` 仅给"流"不在硬件路径上逐包计数（文档明确硬件绕过时 counter 规则不更新）[22]；必须用 PPE/NPU 硬件 MIB/telemetry 与端口计数交叉核账。
  4. **"CPU=0" 口径**：只承诺稳态已建流"每包 0 唤醒/0 中断/0 软中断"，不承诺"整机 0 指令/0 功耗"；NPU 自身固件周期要单独计（NPU 也是"处理器"）。
  5. **延迟/中断聚合的取舍要同时报告**：调大聚合（更大 batch/超时）会降低 CPU 但抬高尾延迟，须按 p99/RTT（TR-471 思路 [38]）与 CPU 两套指标同时验收。
  6. **随机化/交替 A/B 与固定 CPU 频率**：1.35 GHz 是 turbo OPP（见 §3.5），频率/温度漂移会直接改变 `cycles/pkt`，测试需固定 OPP 或记录频率/温度（[37] 与本地 DTS）。

---

## 3. 2 GB 内存与 1.35 GHz A53 的设计参考（任务 3）

### 3.1 内存事实：W1700K 公开启动日志与 RFC 交叉核对

- **日志原文关键行**（W1700K，OpenWrt 6.12.74，2026-03-07 构建；与 XR1710G 同板族）[18]（社区，内核日志）：
  - `Memory: 1865476K/2095100K available (8320K kernel code, 824K rwdata, 1412K rodata, 832K init, 297K bss, 226180K reserved, 0K cma-reserved)` → 可用 **≈1821.8 MiB / 总 2046 MiB**；`reserved` 计数 226180K（≈220.9 MiB，含 no-map 区与内核镜像占用）。
  - no-map 区：`atf@80000000` 2048 KiB；`npu-binary@84000000` 10240 KiB；`qdma0-buf@87000000` 32768 KiB；`qdma1-buf@89000000` 16384 KiB；`npu-pkt@8a000000` 45056 KiB；`npu-txpkt@8cc00000` 65536 KiB；`npu-txbufid@90c00000` 26 KiB；`npu-ba@90c06800` 2048 KiB。**八项合计 174106 KiB = 170.0 MiB**。
  - `software IO TLB: mapped [mem 0x00000000fd6b0000-0x00000000fd8b0000] (2MB)` → **SWIOTLB 位于 0xc0000000 以上**，正好印证 RFC [10][11] 的"2 GiB 板上默认 swiotlb 池在 NPU 窗口外"。
  - `airoha-cpu-pmdomain … CPU frequency: 1200 MHz`；`L2C_type:256K_L2C+256K_SRAM`；`L1D cache size: 32 KB`；`L1I cache size: 32 KB`；`airoha-npu 1e900000.npu: NPU fw version: 0.1111`。
- **RFC 方案与实测**（[10][11]，上游·未合并 / 维护者回复）：Pod 1 给 NPU binding 增加可选 `dma` shared-dma-pool；Pod 2 把 coherent pool 挂到 NPU 设备（mt76 NPU rings/RRO/TXD 都从这里出）；Pod 3 mailbox 改为每核 coherent buffer。Daniel 在 Gemtek W1700K（EN7581+MT7996，2 GiB）上以 **16 MiB pool** 测试：pool 落在 `0xbf000000–0xbfffffff`，NPU 版本查询正常、三频与 MLO 正常；作者另测 6.18.55 与 7.3-rc6："all mt76 NPU rings/RRO/TXD buffers come from the pool (**~10.7 MiB used**)"；限制流式映射/bus DMA limit 会让包缓冲走 swiotlb 反弹，**测试中损失约 22% host-path WiFi TX 吞吐**。另：主线 `en7581.dtsi` 尚无 NPU 节点。
- **对 v3 的含义**：
  - v2 的"NPU 只能寻址低 1 GiB 窗、host 高半区不能直接给 NPU"得到 Airoha 与 RFC 的外部确认；
  - **在 2 GiB 板上使用 NPU 卸载，必须预留并交给 NPU coherent pool（16 MiB 级）或纳入 DTS 的 no-map/受控池**，否则会出现"版本读 0.0、不绑定 NPU 卸载"；
  - 任何新增低窗预留都会继续压缩 Linux 可用内存（当前实测 ≈1822 MiB，不是 1866 MiB）；
  - 16 MiB pool 中 ~10.7 MiB 已被 mt76 占用，**可自由支配余量只有 ~5 MiB**（与 v2 "npu_dma 12 MiB 约 10.7 MiB 被占"的强推算互相印证）。

### 3.2 Linux 内存调优（page cache / zram / zswap / cgroup v2）

- **cgroup v2 memory 控制器**（[23]，官方文档）：同时跟踪用户态 page cache/匿名页、内核 dentry/inode、TCP socket 缓冲；提供 `memory.min`（硬保护）、`memory.low`（尽力保护）、`memory.high`（限流/节流）、`memory.max`（上限，超限触发 OOM）、`memory.stat`、`memory.events`、`memory.pressure` 等接口。对 v3：把遥测/抓包/辅助任务放进独立 cgroup，设置 `memory.max`/`memory.high`，数据面驱动与关键系统服务用 `memory.min/low` 保护——与 v2 的方向一致，但 v3 删 AI 后**阈值需重定**。
- **PSI（Pressure Stall Information）**（[26]，官方文档）：`/proc/pressure/{cpu,memory,io}` 量化资源竞争造成的 stall；用于判断"低 MemFree 是否已伤到数据面/控制面"，比单看 `MemFree` 更接近真实压力。v2 的 B10 门禁（direct reclaim/OOM/PSI）有文档依据。
- **zswap**（[24]，官方文档）：**swap 页的压缩缓存**——页面先尝试压缩进 zsmalloc 池，池满按 LRU 逐出到后端 swap 设备；本质是"用 CPU 换更少的 swap I/O"；**必须有 swap 后端**。`max_pool_percent`、`accept_threshold_percent`、按 cgroup 的 `memory.zswap.writeback`、可选的 shrinker。→ 仅在"有 swap 且以低速存储为后端"时有意义；无 swap 的首版设计中 zswap 不提供任何容量。
- **zram**（[25]，官方文档）：RAM 里的压缩块设备，可做 swap 或 `/tmp`；文档明示"**没有意义创建大于内存 2 倍的 zram，因为预期压缩比约 2:1**"，空闲时约占磁盘大小 0.1%；`mem_limit` 限制其内存；可选 writeback（需 `backing_dev`，有 `writeback_limit` 防 Flash 写穿）、recompression、idle 追踪。→ 代价：压缩/解压消耗 A53 CPU（A53 无硬件压缩引擎）、压缩池本身占用内存、swap 抖动在内存压力下会反噬延迟；v2 "首版无 swap/zram" 与文档一致，但**这不是免费的**：它意味着 2 GiB 的可回收空间确实只有 page cache 与有限的匿名页。
- **page cache 最大化**：文件页缓存是可回收内存，读多写少的负载会自然吃掉空闲内存；要点是**不要把 MemFree 当 KPI**（内核会用 page cache 填满空闲内存），而应看 `MemAvailable`、PSI、direct reclaim/`allocstall` 与 `oom_kill`。v2 的 B10 口径（低 MemFree + 高 page cache + 足够 MemAvailable）方向正确，但数值必须按 XR1710G 自身实测（见 §4）。

### 3.3 网络栈 CPU 侧（NAPI / RPS / RFS / XPS / 中断合并）

- **NAPI**：事件驱动 + 可选忙轮询；`budget` 限制单次 RX 处理量；通常 1 NAPI ↔ 1 IRQ ↔ 1 队列 [28]（官方文档，中文）。
- **RPS/RFS/XPS**：RPS 按流/哈希把包分派到其他 CPU、RFS 追踪应用所在 CPU、XPS 选 TX 队列；有 `rps_flow_cnt`、`rps_sock_flow_entries` 等参数 [27]（官方文档）。
- **中断抑制/挂起**：`gro_flush_timeout`、`defer_hard_irqs`、`irq_suspend_timeout`（每 NAPI 通过 netdev-genl 设置）[30]（上游）。
- **关键提醒**：**已硬件卸载的流不再经过主机 NAPI/RPS 路径**，其 CPU 成本≈0 是"因为没走主机栈"，不是"NAPI 调得好"；v3 报告要把"PPE/NPU 卸载流"与"主机栈流"分开统计（对应 v2 的 ZC0/非 ZC0 分类）。

### 3.4 Cortex-A53 NEON INT8 性能参考区间

- **架构事实**：Cortex-A53 实现 ARMv8.0-A；Advanced SIMD（NEON）与浮点扩展均为可选；没有 FP 就没有 NEON 不能实现浮点 [34]（官方 TRM，A53 r0p4）。**dotprod（SDOT/UDOT）是 ARMv8.2 及以后**，Cortex-A53 不支持 [35]（ARM 官方 ComputeLibrary issue 回复）。→ A53 上 int8 GEMM 只能靠 widening multiply + pairwise add，而非 SDOT；选用推理库/算子时要确认 dispatch 不假定 dotprod。
- **公开实测（ncnn，Raspberry Pi 3 Model B+，BCM2837B0，4×Cortex-A53 @1.4 GHz，4 线程）**[36]（社区基准 README）：
  - MobileNet（fp32）：`avg = 108.66` ms；**MobileNet int8：`avg = 67.03` ms**；
  - SqueezeNet int8：74.68 ms；MobileNet-SSD int8：136.73 ms。
  - 按 MobileNetV1 224×224 约 5.7 亿 MAC 估算：`0.569 GMAC / 0.06703 s ≈ 8.5 GMAC/s`（4 线程、1.4 GHz）→ 折算 1.35 GHz 约 **8.2 GMAC/s**（多核有效吞吐，含访存/调度/软件开销；【推测】基于模型 MAC 数的换算）。**v2 的 10.8–21.6 GMAC/s 仅能作为理论峰值上界，不能作为可达吞吐引用。**
- **对 v3**：AI 已裁，此区间只剩"若未来评估本地推理，A53 是唯一可行算力"的参考意义，不再进入设备预算承诺。

### 3.5 1.35 GHz 的定位（与 v2 硬条件对照）

- **外部证据**：官方与社区均无 "1.35 GHz" 出厂规格；社区整理 AN7581GT = 1.3 GHz、DT = 1.2 GHz、ST = 2.4 GHz 双核 [37]；W1700K 主线启动日志为 **1200 MHz** [18]；本地 OpenWrt `an7581.dtsi` 的 OPP 表包含 500 MHz–1400 MHz，其中 **1.25/1.3/1.35/1.4 GHz 均带 `turbo-mode`**（本地树核对，外部证据侧只确认到 1200 MHz 启动与社区频率表）。
- **建议口径**：1.2 GHz 作为"出厂/上游默认基线"；1.35 GHz 作为"turbo/板级策略上限（需热与稳定性实测）"；1.4 GHz 为单点 turbo，不作 4 核持续基线。所有以 1.35 GHz 推出的吞吐/算力数字必须标注频率与功耗假设。

---

## 4. 与 v2 假设冲突或需要修正的外部证据（单列）

| # | v2 假设/数字 | 外部证据（访问 2026-12-16） | 冲突/修正建议 |
|---|---|---|---|
| C1 | 4×A53 持续 1.35 GHz 为"硬性条件/默认最高" | W1700K 主线启动 1200 MHz [18]；社区规格 GT=1.3 GHz、DT=1.2 GHz [37]；OpenWrt OPP 中 1.25/1.3/1.35/1.4 GHz 均 turbo-mode（本地树） | **1.35 GHz 不是已证实出厂频率**；改为"turbo OPP/板级可配置"，并单列持续频率/热实测。 |
| C2 | "共享 L2 512 KiB" | 启动日志 `L2C_type:256K_L2C+256K_SRAM` [18] | 需在 XR1710G 上核实：512 KiB 是 L2 cache，还是 256 KiB L2 + 256 KiB SRAM（后者会缩小 A53 可用 cache）。 |
| C3 | Linux 可见 `MemTotal≈1866 MiB`；B10 阈值以 1866 为分母 | W1700K 启动 `Memory: 1865476K/2095100K available`（≈1821.8 MiB）[18]；no-map 170.0 MiB + kernel reserved 226180K | **分母需按目标机实测重定**（比 v2 少约 44 MiB）；且 RFC 若合入 16 MiB NPU coherent pool，可用内存还会再降 [10][11]。 |
| C4 | NPU 负责 L4S/AQM/ACL 等全流治理（含 LAN 已知流） | 作者："On this SoC, only the wifi traffic is going through the NPU. LAN traffics directly go to the PPE and marked for WAN forwarding." [19]；上游有线走 nf flowtable（NPU 只配 PPE 表）[4][5] | v3 的 H-Plane/N-Plane 分工需重画：**有线 LAN/WAN = PPE（NPU 仅配表）；无线 = NPU + PPE RX WLAN offload**；不要把所有 L3 流都记到 NPU 名下。 |
| C5 | AN7581 可用紧凑布局跑 STA-QLimit（v2 称 EAGLE 下已塞进、余 416 B） | 作者："QLIMIT cannot be apply on 7581 due to lack of available SRAM capacity" [19] | **高风险冲突**：先以实机/A-B 验证是否真能运行；若不能，v3 删除 AN7581 的 QLIMIT 承诺（或限制为 PoC 声明）。 |
| C6 | NPU 固件/ABI 稳定、可沿用 stock/ClankerNPU 特性 | 作者：当前 NPU 代码为 ABI 兼容有低效、部分高级功能做不了，**将从头重写**以适配 OpenWrt 与上游 mt76 [19]；LibrANPU 为 ABI v2 的 WIP 实现 [21] | v3 不应把 ClankerNPU 的私有行为当稳定基线；跟踪重写与上游化进度，接口按 upstream `airoha_offload.h` 收敛。 |
| C7 | SOE 作为既有卸载能力写入方案/验收 | 只有 RFC（2026-06-14，7 补丁，+3342 行，未进 net-next）[12]；社区构建报告 ~5 Gbps 隧道模式 [40] | 对外只能写"厂商/社区证据的 SOE 能力，内核主线未合并"；吞吐与特性（仅隧道模式、未做 GSO_ESP 等）按社区口径标注。 |
| C8 | 10G 线速（B1）可直接作为验收基线 | XR1710G 合并提交 Known issues：10 GbE 口可能无链路/掉链（AN7581 USXGMII PCS 偶发 "No FBCK Lock" with RTL8261BE）[16] | **硬件/驱动风险**：B1 验收需预置"10G 链路稳定性"前置门禁与重试/回退方案；初始支持阶段可能只能以可用链路测。 |
| C9 | NPU 只能寻址低 1 GiB；2GB 板上 host 高半区不能直接给 NPU（v2 已列） | Airoha 确认 + RFC：0x80000000–0xbfffffff；2 GiB 板 swiotlb 在窗口外导致版本 0.0、不绑定卸载；16 MiB pool 实测落 0xbf000000–0xbfffffff；mt76 用 ~10.7 MiB；限制包缓冲会损失 ~22% host-path WiFi TX [10][11] | **支持 v2 并加强**：低窗预留、coherent pool、16 MiB 级预算、不要在低窗内再挤 host-pinned 区；新增"包缓冲不能走 swiotlb 反弹"的性能约束。 |
| C10 | NPU 可做 A 级微型 AI / host-local LLM（v2 保留的 AI 叙事） | 官方定位只有网络处理/Wi-Fi 加速 [1][2]；无公开 NPU AI 用例；A53 实测 int8 约 8 GMAC/s [36] | **与 v3 裁 AI 一致**；外部证据不支持在 NPU 上做 AI。 |
| C11 | 以 AN7583 PoC 数字（94–131→20–31 ms 等）作为 XR1710G 预期 | 该数字是 AN7583+MT7993 社区基准 [19][20]；AN7583 是双核 A53 + 不同的 NPU 规模/功能（6 hart/512 KB，GPON DBA）[3][20] | 只能作方向性参照，不能作 XR1710G 承诺；且 7581 的 QLIMIT 可行性未证（C5）。 |
| C12 | "稳态数据面 CPU=0"的宣传边界 | nf_flowtable：workqueue 异步下发前若干包仍走软件路径；流表会 stale（MAC/出接口变化）[22]；MTU 超限/分片/TCP FIN 回慢路径 [22] | v3 的 ZC0 必须限定在"已建流、无失效事件、无异常包"的稳态；首包/建流/漫游/MLO 切换/大包分片不计入 0 CPU 承诺。 |
| C13 | NEON INT8 "10.8–21.6 GMAC/s" | ncnn RPi3B+ 4×A53@1.4GHz MobileNet int8 67.03 ms → 约 8.5 GMAC/s；1.35 GHz 约 8.2 GMAC/s [36]；A53 无 dotprod [35] | 将该区间改称"理论峰值上界"；可达值参考 ~8 GMAC/s（多核有效，含开销；按 5.7 亿 MAC 换算，推测）。 |

---

## 5. 明确"未检索到"的项（禁止在 v3 中编造）

1. Airoha 官方公开的 NPU 架构/寄存器/ISA 手册、核频率、桥通道/4-Patch/PPE 表项数等细节（只有营销级"8 核 RISC-V"）。
2. Airoha 官方 Xessor 的核频、SRAM 容量、缓存大小、性能/功耗数字（ClankerNPU 的数字为社区逆向实测）。
3. AN7581 官方"1.35 GHz"频率规格（1.2 GHz 启动日志与 1.3 GHz 社区规格可见）。
4. Airoha 官方公开 SDK 源码或下载；官方 NPU 固件源码（公开只有 linux-firmware 中的二进制与 OpenWrt 包）。
5. Airoha NPU 用于 AI/遥测/微推理的官方资料或公开案例。
6. 主线已合并的 SOE 驱动（截至访问日只有 RFC [12]）。
7. 主线已合并的"Airoha NPU DMA coherent pool"补丁（只有 RFC [10] 与维护者回复 [11]）。
8. XR1710G 的官方产品规格页/手册（只有 OpenWrt 合并提交规格、FCC 与社区拆机/日志）。
9. MT7996E 官方 "CPU=0"/卸载收益的量化白皮书。
10. XR1710G 自身的公开启动日志/meminfo（本文用的是同板族 W1700K 的日志 [18]，需在 XR1710G 上复测）。

---

## 6. 对 v3 的落地建议（仅基于外部证据）

1. **把"平台事实"与"逆向/实测事实"分栏**：官方能支撑的只有 4×A53、8 核 RISC-V NPU、2 GiB、MT7996（BE19000）、10G-PON 定位、OpenWrt/Linux/RDK-B/prplOS 支持；NPU 800 MHz/8 KiB cache/4-Patch/16K FOE 等一律标注"本地实测/社区逆向"。
2. **频率口径**：默认基线写 1.2 GHz（上游启动），1.35 GHz 写 turbo/板级上限并配热/稳定性门禁；报告吞吐/算力时附频率与功耗假设（C1）。
3. **重画数据面归属**：有线已知流 = PPE（nf flowtable hw offload，NPU 仅作配表/采集通道）；无线 = NPU + PPE RX WLAN offload；SOE 标注"RFC/社区"（C4、C7）。
4. **内存与 NPU 窗口**：以 XR1710G 实测 `meminfo` 重定 2 GiB 阈值；把"NPU coherent pool 16 MiB 级、mt76 占 ~10.7 MiB、包缓冲禁 swiotlb 反弹"作为 DTS/驱动设计输入（C3、C9）。
5. **验证清单**：B1 加 10G 链路稳定性前置检查（C8）；QLIMIT-on-7581 列为待证伪项（C5）；连续跟踪 4 条上游线：NPU DMA-window RFC、SOE RFC、mt76 Eagle NPU offload v2、NPU debugfs/flow-stats。
6. **反作弊口径**：同机同内核关 offload 基线、`{PPE}×{NPU}` 消融、硬件计数+包数守恒、区分首包/建流/稳态、同时报 CPU 与 p99（[22][38][39]）。
7. **不引用**：任何未经实测的"CPU=0 功耗/整机吞吐 1e5×"；任何把 AN7583 数字或社区 SOE 5 Gbps 当作 XR1710G 承诺的写法。

---

## 7. 证据强度与局限

- 最强证据：内核文档（[22]–[29]）、ARM 文档（[34][35]）、官方产品页（[1]–[3]）、上游邮件列表/合并提交（[4]–[16]）。
- 中等证据：OpenWrt 论坛的启动日志/测试反馈（[18][19]）与 GitHub 社区项目（[20][21][40]）——内容翔实但为个人/社区，需在 XR1710G 上复核。
- 弱证据：社区频率表（[37]）、ncnn 基准（[36]，平台为 Raspberry Pi 3B+ 而非 A53@1.35 GHz 的本 SoC）。
- 本轮未做：对主线源码的逐行阅读（仅依据提交/邮件列表摘要）、对 XR1710G 实机的任何测量（属于其它任务）。

---

## 8. URL 清单（40 条，访问日期均为 2026-12-16）

> 等级缩写：官=官方/厂商/标准组织/内核文档；上=上游已合并或已提交补丁；上·未=上游 RFC/未合并；学=学术；社=社区/媒体。

| # | 标题/内容 | 等级 | URL |
|---|---|---|---|
| 1 | Airoha AN7581 产品页（规格/软件/应用） | 官 | https://www.airoha.com/products/p/aTdjJcGJhHiki09a |
| 2 | Airoha AN7581 简中页（Xessor、8 核 RISC-V、网络/Wi-Fi 加速器定位） | 官 | https://www.airoha.com/zh-CN/products/p/VlDwdpM1iUau8Iqk |
| 3 | Airoha AN7583/AN7553 产品页（双核 ARM + RISC-V NPU、Wi-Fi 8/7） | 官 | https://www.airoha.com/products/p/s0sxw8q6j00De9UP |
| 4 | LWN: [PATCH net-next v8 0/15] flowtable hw offloading in airoha_eth（2025-02-28） | 上 | https://lwn.net/Articles/1012425/ |
| 5 | Linux Kconfig 提交日志：2025-03-04 "net: airoha: Introduce Airoha NPU support"（PPE 经 NPU 配置） | 上 | http://git.armlinux.org.uk/cgit/linux.git/log/drivers/net/ethernet/airoha/Kconfig?showmsg=1 |
| 6 | LWN: [PATCH net-next v5 0/7] Introduce NPU callbacks for wlan offloading（2025-07-23） | 上 | https://lwn.net/Articles/1031254/ |
| 7 | LWN: [RFC mt76 v2 0/4] Add NPU offload support to MT7996 driver（2025-07-22） | 上·未 | https://lwn.net/Articles/1030980/ |
| 8 | lore: [PATCH mt76 v2 00/17] mt7996: support for MT7996 NPU offloading（2026-01-22） | 上 | https://lore-kernel.gnuweeb.org/linux-arm-kernel/20260122-mt76-npu-eagle-offload-v2-11-2374614c0de6@kernel.org/T/ |
| 9 | netdev: [PATCH net-next v3 0/3] Add PPE support for RX wlan offload（2025-08-26 已并入） | 上 | https://lists.openwall.net/netdev/2025/08/26/34 |
| 10 | LKML: [RFC net-next 0/3] npu: keep NPU-shared DMA buffers in the NPU window（2026-10-24） | 上·未 | https://lkml.iu.edu/hypermail/linux/kernel/2610.3/00453.html |
| 11 | LKML: Re: [RFC net-next 3/3] use coherent memory for mailbox messages（2 GiB/16 MiB pool/~10.7 MiB 占用） | 上 | https://lkml.org/lkml/2026/10/26/518 |
| 12 | LKML: [RFC PATCH net-next 0/7] add EN7581 SOE ESP packet offload（2026-06-14） | 上·未 | https://lkml.iu.edu/2606.1/13044.html |
| 13 | OpenWrt v25.12.4 提交：EN7581/AN7583 NPU variant firmware（MT7996 专用 variant） | 上 | https://git-03.infra.openwrt.org/openwrt/openwrt/commit?h=v25.12.4&id=00dcdd7451487dfb63c6c3bbd649a547c76e1a13 |
| 14 | OpenWrt PR #22397：airoha: add support for Gemtek XR1710G（初始规格） | 上 | https://github.com/openwrt/openwrt/pull/22397 |
| 15 | OpenWrt PR #26296：airoha: add support for Gemtek XR1710G（最终合并） | 上 | https://github.com/openwrt/openwrt/pull/26296 |
| 16 | OpenWrt 合并提交 980a7404（XR1710G：规格、安装、Known issues、DEVICE_PACKAGES） | 上 | https://github.com/openwrt/openwrt/commit/980a7404d781222674d475d06ff44201760701ff.patch |
| 17 | OpenWrt Firmware Selector：SNAPSHOT / airoha/an7581 / gemtek_xr1710g-ubi | 官 | https://firmware-selector.openwrt.org/?version=SNAPSHOT&target=airoha%2Fan7581&id=gemtek_xr1710g-ubi |
| 18 | OpenWrt Forum：Brightspeed XR1710G same device as the W1700K（含 W1700K 启动日志、合并确认） | 社 | https://forum.openwrt.org/t/brightspeed-xr1710g-same-device-as-the-w1700k/247242 |
| 19 | OpenWrt Forum：[Clankered] Airoha NPU firmware（作者答复：仅 Wi-Fi 走 NPU、QLIMIT 放不下、将重写） | 社 | https://forum.openwrt.org/t/clankered-airoha-npu-firmware/253870 |
| 20 | GitHub：ClankerConstruction/ClankerNPU（README：hart/SRAM 矩阵、固件定位） | 社 | https://github.com/ClankerConstruction/ClankerNPU |
| 21 | GitHub：ClankerConstruction/LibrANPU（ABI v2 固件+驱动，WIP） | 社 | https://github.com/ClankerConstruction/LibrANPU |
| 22 | 内核文档：Netfilter flowtable infrastructure（hw offload、OFFLOAD/HW_OFFLOAD、Limitations） | 官 | https://docs.kernel.org/networking/nf_flowtable.html |
| 23 | 内核文档：Control Group v2 — Memory controller（memory.min/low/high/max 等） | 官 | https://docs.kernel.org/admin-guide/cgroup-v2.html |
| 24 | 内核文档：zswap（压缩 swap 缓存、LRU 逐出、writeback 控制） | 官 | https://docs.kernel.org/admin-guide/mm/zswap.html |
| 25 | 内核文档：zram（压缩内存块设备、2:1 预期、writeback/写寿命） | 官 | https://docs.kernel.org/admin-guide/blockdev/zram.html |
| 26 | 内核文档：PSI — Pressure Stall Information | 官 | https://docs.kernel.org/6.8/accounting/psi.html |
| 27 | 内核文档：Scaling in the Linux Networking Stack（RPS/RFS/XPS） | 官 | https://www.kernel.org/doc/Documentation/networking/scaling.rst |
| 28 | 内核文档：NAPI（中文；事件处理、budget、busy poll、1:1:1 映射） | 官 | https://docs.kernel.org/translations/zh_CN/networking/napi.html |
| 29 | 内核文档：AF_XDP（copy/zero-copy 模式、帧数限制） | 官 | https://docs.kernel.org/6.8/networking/af_xdp.html |
| 30 | LKML: [PATCH net-next v6 7/7] docs: networking: Describe irq suspension（gro_flush_timeout 等取舍） | 上 | https://lkml.iu.edu/hypermail/linux/kernel/2411.0/03936.html |
| 31 | NVIDIA：OVS Offload Using ASAP² Direct（eSwitch 数据面、OVS 控制面不变） | 官 | https://docs.nvidia.com/networking/display/mlnxenv24104140lts/ovs-offload-using-asap%C2%B2-direct |
| 32 | DPDK：Generic flow API / Flow offload（rte_flow、group/meta/mark/tag、部分卸载） | 官 | https://doc.dpdk.org/guides-25.11/prog_guide/ethdev/flow_offload.html |
| 33 | ETH SPCL：PsPIN, A RISC-V in-network accelerator（ISCA'21；400 Gb/s、26 ns、18.5 mm²@22nm） | 学 | https://spcl.inf.ethz.ch/Publications/index.php?pub=413 |
| 34 | Arm Cortex-A53 MPCore TRM r0p4（ARMv8-A、可选 Advanced SIMD/FP） | 官 | https://support.arm.com/documentation/ddi0500/j/Introduction/Compliance/Arm-architecture |
| 35 | ARM-software/ComputeLibrary issue #643（A53 是 v8.0，无 dotprod；A55/A75 起才有） | 官 | https://github.com/ARM-software/ComputeLibrary/issues/643 |
| 36 | tencent/ncnn benchmark README（RPi 3B+ 4×A53@1.4GHz：mobilenet int8 67.03 ms / fp32 108.66 ms） | 社 | https://github.com/tencent/ncnn/blob/eb8a50d2eddc02b914d17c7e99997936a2801bd5/benchmark/README.md |
| 37 | 恩山论坛：AN7581 各变体频率/核数整理（CT/DT/GT/PT/ST；社区，非官方） | 社 | https://www.right.com.cn/forum/forum.php?mod=viewthread&ordertype=2&tid=8417699 |
| 38 | Broadband Forum 博客：A Better Speed Test for Proving Service Quality（TR-471、OB-UDPST、体验质量） | 官 | https://www.broadband-forum.org/blog/a-better-speed-test-for-proving-service-quality |
| 39 | perf-stat(1) 手册（PMU 事件统计：cycles/instructions 等） | 官 | https://manpages.debian.org/experimental/linux-perf/perf-stat.1.en.html |
| 40 | OpenWrt Forum：Gemtek W1700K Community Builds（SOE inline IPsec 约 5 Gbps、隧道模式；社区构建） | 社 | https://forum.openwrt.org/t/gemtek-w1700k-community-builds/249319/170 |

---

*完。检索/整理：external（子代理）；访问日期：2026-12-16；仅写入本文件。*
