# R1 · AN7581 NPU 利用方案全景（Landscape）

> 目标：不是"现有固件功能清单"，而是**完整利用方案全景**——含闭源固件已做、ClankerNPU/LibrANPU/社区已做、主线可协同、以及尚未落地但物理可行的用法。
> 证据口径：**【已核实】** = 本仓库源码/二进制/实机日志可直接查；**【已有 PoC】** = ClankerNPU/LibrANPU/社区已实现（多在他型号跑通）；**【待实测】** = 本树已实现但未在 XR1710G 验证；**【推测】** = 无代码的设计设想。
> 路径缩写：`FW/` = `.npu-moonshot-tmp/ClankerNPU/`；`SPEC` = `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`；`LIVE` = `.npu-moonshot-tmp/live2_npu.txt`；`MT76/` = `package/kernel/mt76/patches/`；`K/` = `target/linux/airoha/patches-7.4/`。
> 所有行号取自当前工作树（ClankerNPU `735529c` + 本项目 29 个改动文件与新增模块）。

## 0. 结论速览

1. **NPU 的真实价值在"慢路径+头部改写+队列治理"，不在"算力"。** 线速转发由 PPE FOE（AN7581 双 PPE 共 16K 表项，`FW/docs/tunnel.md:163-169`；编程入口 `FW/npu_ppe.c:568`）承担；NPU 负责 PPE 判不了的那一段（隧道/分片/4-Patch/L4S/AQM/遥测）。
2. **唯一"零拷贝改写"硬件是 NPU Bridge 的每段 4 处 16-bit Patch**（`FW/npu_bridge.c:168,193`），这是 AN7581 相对纯软件最大的结构性优势；8 通道是 AN7583 的 2 倍（`FW/docs/tunnel.md:34`）。
3. **数据面已整体跑通并实机在跑**：`LIVE` 显示 8 hart 全部有 loop 标签（`ERXD/ETXF/EC3L/ERFL/HAR5/OPR6/TUNL/W3H0`），`sram_used=487,008 B`、`clock_hz=800 MHz`、`wdt_events=0`。这比上游社区实测（2026-10 OpenWrt 论坛：AN7581 板"LAN offload 满速 0% CPU、WLAN offload 完全没有"，见 §7 外部条目）领先一个身位。
4. **SRAM 是全局硬约束，不是可调参数**：`EAGLE=1 + AQM + TUNNEL_EXT` 运行时 `0x076E60`，加 4 KiB 守卫后仅剩 **416 B**（`SPEC:71-88`）。任何新表项必须先做预算，否则必踩溢出。
5. **AI 加速器叙事不成立**：RV32IMAC、无 FPU/无向量、8 KB D-cache、无 MAC 阵列；ISA 探针显示 Zba/Zbb/Zbc/Zicond/Zicbom/Zcb/Zcmp 全部 trap（`FW/docs/platform.md:127-161`）。量化上限：8×800 MHz、每次 SRAM 载入 10 周期 → 约 **0.6 G int-op/s**，适合"每秒级策略"，不适合"每包级推理"。
6. **ARM 与 NPU 无硬件缓存一致性**：只有 `fence` + `0x4xxxxxxx` 非缓存别名 + 厂商 `0xFC2` 行失效（`FW/docs/platform.md:158-161`）；跨核通信必须无锁 SPSC + 显式 fence（BUG-05 已定案）。
7. **Host Adaptor 路径有硬天花板**：单一 GDMA 引擎，1500 B 拷贝 4760 周期（≈250 MB/s），64 B 拷贝 280 周期 → **≈2.9 M 帧/秒**，远低于 10G 64B 的 14.88 Mpps；小包线速只能走 PPE/TDMA。
8. **主线协同已成形**：mt76 "NPU offload for MT7996"（flowtable 转发路径）与 `airoha_offload.h` 34/11 邮箱 ABI 是接口基线（`airoha_offload.h:124-171`）；我们本地补齐/修正了三处（ABI 表长、PCIe 窗口、DRAM 窗口约束）。
9. **可编程数据面只能做"受限 AOT 算子"**（4×32 KiB DRAM 槽、≤1024 指令、≤256 B 包头、默认 8000 周期看门狗，`FW/npu_op_abi.h:58-81`），不是通用计算平台。
10. **最该编进重构方案的十条**见 §5；其中第 1、2 条已在实机成立，第 3–6 条属"确定性收益"，7–10 条需先补 HIL 证据。

## 1. 硬件与资源基线（只列可信数字）

| 维度 | 事实 | 证据 |
|---|---|---|
| 核 | 8× RV32IMAC，M 态裸机，无 MMU；`mcycle/minstret` 可用，`rdcycle` trap | `FW/docs/platform.md:127-161` |
| 主频 | **800 MHz**（固件遥测 `clock_hz` 实报） | `LIVE:15`；`FW/docs/platform.md:112`（AN7552 同频测成本模型） |
| I/D-cache | 每 hart 8 KB I-cache；D-cache 8 KB、64 B 行、写回写分配、不 snoop DMA | `FW/docs/memory.md:56`；`FW/docs/platform.md:158-161` |
| 片上 SRAM | Buffer SRAM 480 KiB(`0x78000`) + Data/Globals SRAM 64 KiB | `FW/npu_regs.h:278-280`；`SPEC:37` |
| 代码/栈 | DRAM `0x84000000` 起 2 MiB 窗口，8×16 KiB 栈 | `FW/docs/memory.md:92-98`；`SPEC:145-158` |
| DRAM 可见窗 | **仅 `0x80000000–0xBFFFFFFF`**，更高地址别名进低 1 GiB | `target/linux/airoha/dts/an7581.dtsi:62`；主线上游 RFC 同结论 |
| NPU DMA 池 | `npu-dma` 12 MiB，`alloc-ranges [0x91000000,0xC0000000)` | `an7581.dtsi:63-69` |
| 中断 | PLIC 192 源；邮箱 q0..q7，Q8 通知 | `FW/docs/platform.md:32-78`；`mailbox.md:29-47` |
| 硬件互斥 | 32 把（AN7583 16 把）；**hart 字段仅 2 bit → hart4..7 别名 0..3** | `FW/docs/platform.md:6-30`（别名见 `:23`） |
| 定时器 | 4 个；AN7581 reload = `1000*period*clk/100` | `FW/docs/platform.md:79-109` |
| 成本模型 | ALU 1 / 取分支 5 / SRAM 载入 10 / MMIO 读 40 / 非缓存 DRAM 读 73 / PCIe 寄存器读 **1460** 周期 | `FW/docs/platform.md:110-125` |
| 内存搬运 | GDMA 单引擎：64 B=280、1500 B=4760 周期（≈250 MB/s）；并行拷贝不加速 | `FW/docs/dma.md:82-94` |
| 包预算 | 800 MHz 下 1 Mpps ⇔ 800 周期/包；10G 64B=14.88 Mpps、1500B=0.812 Mpps | 计算 + 白皮书 §1.2 |

## 2. 现有量产/闭源固件基线（S 系列，作为"已利用"的锚点）

| 编号 | 已利用能力 | 机制/证据 | 状态 |
|---|---|---|---|
| S1 | 闭源 `TLB7.7.0.0_v08`（125,832 B）+ `npu_data.bin`（3,092 B）驱动 8 hart | `docs/npu-moonshot/phase0-re-diff-report.md:8`：1,304 处 MMIO、234 唯一地址 | 【已核实】 |
| S2 | 闭源直连 Frame Engine/PPE/QDMA（616 次访问，最高频区） | 同上 `:12` | 【已核实】 |
| S3 | 闭源不直接碰 SOE（`0x1FBFA000` **0 次命中**） | 同上 `:22` | 【已核实】 |
| S4 | 内置 `L4S_SET_ENABLE/QID`、`TR471` 字符串（功能确在固件内） | 附件白皮书 §2.1 | 【已核实】 |
| S5 | 闭源已知缺陷 E1–E10（隧道越界、kite 锁泄漏、Buffer ID 泄漏、Ch3 黑洞、E7 死锁、E10 写穿 DRAM 等） | `FW/docs/errata.md:7-28` | 【已核实】 |
| S6 | 主机侧重载/恢复链：`reload` debugfs 263 ms、L1 SER 全流程 | `phase1-hil-verification-report.md:34-54` | 【已核实】 |
| S7 | ClankerNPU 上游：ABI v1、kite/eagle 双家族、QEMU/单元测试 | `FW/README.md`；`phase0-re-diff-report.md:29`（18/18 单测） | 【已有 PoC】 |
| S8 | LibrANPU ABI v2 + QEMU `virt` 框架（作者标注 `do not use`） | `.npu-moonshot-tmp/LibrANPU/{include,tests}` | 【已有 PoC】 |

## 3. 利用方案全景（A–L 分类）

> 每行给出：机制与数据路径 / 资源占用（Hart·SRAM·DRAM·Bridge）/ 成熟度 / 相对 CPU 软件基线收益 / 门槛与依赖 / XR1710G 适用性。

### A. Wi-Fi RX / TX / RRO / BA / MLO / eMLSR 卸载

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| A1 | Kite RX 分类 + BA 重排 | 解析 `kite_node`(wcid/tid/sn/amsdu) → 28 B BA 表项 → 按序上桥或释放（`FW/npu_wifi_rx.c:197,423`；`FW/npu_wifi_ba.c:281`） | Hart1/2；BA 表 2×`0x8340`=67 KB、节点池 `0x11940`=70 KB、reorder `0xFA0+0x2710`≈14 KB | 【已核实】 | ARM 完全不做 BA 窗口/重排/去重；慢路径仅剩未绑定流 | 需与 mt76 `SET_WAIT 4`(BA_WIN_SIZE) 语义一致；**强** |
| A2 | Eagle rxdmad RX → PPE 直通 | 每 rxdmad 描述符(16 B) 逐帧：`dst_sel=1` 交 TDMA TX，其余上 host 队列（`FW/npu_wifi_eagle_dp.c:2307`） | Hart1；rxdmad ring 1536×16 B、packet queue 12 B×512 | 【已核实】(`LIVE:6` loop=ERXD, beat=1.83e9) | Wi-Fi→LAN 绑定流 ARM 周期≈0 | 依赖 PPE 绑定；**强** |
| A3 | RX ring 补给 + Buffer ID 同步位图 | 每 128 帧推进 cpu idx；`type 31` 位图 12288 bit；`HAS_ID_BATCH` 批量 32 | Hart4（Eagle refill）；EAGLE：`type31=0x601`、`type138=0x6000`(24 KB/12288 id) | 【已核实】 | 芯片不断流；批量后 mutex13 争用 ↓16×（设计值） | AN7581 无 BMGR，走软件池 5600 id（`FW/docs/dma.md:224`）；**强** |
| A4 | TX fast path（host→WiFi） | in ring 208 B → staging 16 B×512 → tx ring 16 B×2048；TXP 词写 `token<<16` | Hart2/3；staging `0x2000×2`、tx ring `0x2000×2` | 【已核实】 | host TX 不经 ARM 协议栈转发 | 5 GHz 与 6 GHz 同落 WDMA1，双频并发下行会塌（`MT76/0034-*.patch`）；**中** |
| A5 | TxDone 批量回收 + D-cache 行失效 | 报告走 `0x8xxxxxxx` 缓存别名，先用 `0xFC2` 失效 64 B 行；每 16 报告推 cpu idx | Hart3；`type23=0x400` | 【已核实】（代码对 AN7581 eagle 生效）/ 实测数据来自 AN7583 | 解析周期 **-24%~-26%**（14265→10618、10347→7855） | 失效必须只针对 NPU 不写的行；**强** |
| A6 | 三路 MSDU page ring（2.4/5/6G） | ring id 5/6/7 各自描述符基址与状态机（`FW/npu_wifi_eagle.c:899-919`） | `type26` page id 池 `0x10`；ring 块在 `type1` 内 | 【已核实】 | 免去把 ring6 当"重入"的旧限幅，6 GHz 独立补给 | 三频各自状态位；**强** |
| A7 | MLO/eMLSR 停滞观测 + 重路由 | Hart0 每 50 ms 扫 256 槽 eMLSR 表，比较 `fw_sent/fw_done/BA epoch` → Q8 事件 → 驱动改道（`FW/npu_w3.c:689`；`MT76/0040-*.patch`） | W3 页 `0x800`、eMLSR 表 8 KiB + wcid map 1 KiB | 【已有 PoC】 | 直接对治 `mt76` eMLSR 老链路滞留导致整站 TX 锁死 | 需驱动侧 BA 观测；槽 255 保留；**中** |
| A8 | eMLSR `NO_BA_OBSERVER` 降级模式 | 驱动不暴露 BA 窗口头时，固件只用 TX-Done 路径，不误报 BA stall | 同 A7 | 【已有 PoC】 | 避免假 stall 触发无谓改道 | 依赖 `host_ctl` 位语义；**中** |
| A9 | Wi-Fi→host 慢路径 | packet queue 12 B×512 → out ring 24 B×512（DMA ch3 拷贝，≤1792 B/段） | Hart3；`type2/3/14/15`；GDMA ch3 | 【已核实】 | 未绑定流/管理帧不再走 ARM NAPI 轮询 | 单引擎 ≤2.9 Mpps（见 §0-7）；**强** |
| A10 | RRO 会话/间接命令环托管 | `SET_WAIT 24` case 0：128 张 64 KB 表、每表 8 session；case 3 重臂（`FW/docs/wifi-eagle.md:183-195`） | `type1` 内 ind-cmd 1536×16 B；会话表在芯片侧 | 【已核实】 | 无需 ARM 逐会话编程 | 表地址必须物理+窗口内；**中** |

### B. 桥接 / 隧道 / PPPoE / 分片

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| B1 | Bridge 8 通道 + 每段 4-Patch | 出口描述符 7 词，`w3..w6` = `0xC0000000 + (off<<16) + be16`；`w0` 最后写以提交 | 8 通道（AN7583 仅 4）；`type129` 包缓存 80 KB | 【已核实】 | 改头部/长度/校验和**零拷贝**，省掉 skb 复制与重算 | 通道信用耗尽即失败（`try_egress`）；**强** |
| B2 | VXLAN 封装/解封装 | UDF 1–20 模板封装、21–40 解封装剥 50 B（`FW/npu_tunnel.c:240,319`） | 模板 128 B/条，存 bridge buffer `+0x10000`；`~8 KB` | 【已核实】（H3：VXLAN 本来就走硬件 tunnel 表） | ARM 0 参与 | 模板需先经 mail id 0 写入；**强** |
| B3 | SRv6 encap/end | UDF 41–48 封装（8 模板）、49–56 端点（PSP）（`npu_tunnel.c:345,374,402`） | `type140` 32×192 B 模板 + 96×16 B 流表（`0x1E00`） | 【已核实】 | 免去内层再入 IPv6 转发（H2 已记录主机侧坑） | 需 `ip sr tunsrc`；**中** |
| B4 | MAP-T / DS-Lite 地址映射 | UDF 65–68，IPv4↔IPv6 头交换，映射表 40 B/条（`npu_tunnel.c:508`） | 映射表由主机下发；`~4 KB` | 【已核实】 | 与 `K/992-44` PPE 隧道卸载互补 | MAP-T TCP 有主机侧 H1 窗口坑，需 `hw_nat -N 1`；**中** |
| B5 | IP 分片/重组（Ch3） | `desc[1]` op1 分片（IPv4 双片复用头、IPv6 构造片头）、op2 保首片；**闭源 0 hart 轮询 Ch3（E4）** | Ch3；scratch 在 bridge buffer `+0xE00` | 【待实测】 | 根治"分片黑洞"，小于 CPU 分片路径数量级开销 | 需 4-Patch 计划-提交与短包边界守卫；**中** |
| B6 | PPPoE/VLAN 长度 patch | 偏移 **`0x32/0x36`**（Session 在 `0x30/0x34`），禁止移位；加 `len<0x34/0x38` 守卫 | 无表项 | 【已核实】（`SPEC:376` BUG-01 定案） | PPPoE 线速改写，ARM 不碰 | 短包越界回归测试必过；**强** |
| B7 | 扩展模板/流表 + `rewrite4` | mail func 9=`ext_tpl`、10=`ext_flow`、11=`rewrite4`（`FW/npu_tunnel_ext.c:1388`） | `type140` `0x1E00`；`~12 KB` 预算 | 【已有 PoC】 | 支持自定义 4-Patch 组合（GRE/Geneve/QinQ 外层） | 模板 len≤64、patch 数≤4；**中** |
| B8 | GRE / Geneve / QinQ TPID | 同 B7 路径，仅模板差异 | 同 B7 | 【推测】 | 消除 ARM 侧封装分支 | 需先定 TPID 改写语义；**弱** |

### C. 流表 / ACL / QoS / AQM / L4S

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| C1 | PPE FOE 双表 16K + HWNAT | 80 B FOE 表项经 PPE 窗口写入；AN7581 两 PPE 各 8192（`FW/npu_ppe.c:568,860`；`K/992-25`） | PPE 内部 SRAM，**不占 NPU SRAM** | 【已核实】 | 绑定流 ARM 周期≈0，10G 线速的真实来源 | **注意：这是 PPE 的能力，不是 NPU 算力**；**强** |
| C2 | L4S ECN 标记（Ch1/2） | 每 10 包读队列长度 `0x1FB55100/0x1FB57100`，超阈(100)打 CE，VLAN/PPPoE 之后定位 | Hart5；每端口状态 `0x200` | 【已核实】 | 与 `dualpi2`+`tcp_ecn=3` 联动压低排队延迟 | 只对 ECT(0/1) 打标，Not-ECT 不得 CE（BUG-02）；**强** |
| C3 | STA-QLimit（CoDel 驻留时间） | Hart2 记 token 入队时间、Hart3 在 TX Done 结算；`limit=8192`、`delay=10 ms`、`min_q=64`、`small=256 B`（`FW/npu_sta_q.c:351,466`） | `type41` **0x6000=24 KB**（sent/done/aqm/probe 四段） | 【已有 PoC】(AN7583 实测) / AN7581 【待实测】 | 游戏流 p50 **94→31 ms**、丢包 **23.8%→0.75%**；AQM 开/关隔离对比 226→29 ms RTT | 上游作者明言 7581 因 SRAM 紧张上不了 QLimit；本树靠 `EAGLE=1` 紧凑布局才塞进；**中** |
| C4 | PI2/DualPI2 概率标记 | `aqm_pi2_step()` + MIB13 开关/epoch（`FW/npu_aqm.c:221`） | 无新表；复用 `type41.aqm` | 【待实测】 | 比 CoDel 更平滑的经典队列控制 | 需与 C3 同源统计；**中** |
| C5 | FastTable：16 KiB 哈希 + SipHash SYN-cookie + ACL/DIRECT | 256 B 头 + v4 8 B/v6 20 B 槽、4-way 桶；`ft_classify` 三分支（`FW/npu_fasttab.c:133,210,597`） | Data SRAM `0x3E90A400` 16 KiB；Hart5 每趟 ≤32 包 | 【已有 PoC】 | 高频直连/黑名单在进入 ARM 前判定 | 占用已接近 Data SRAM 上限（剩 `0x600` 守卫）；**中** |
| C6 | 通道信用 plan-then-commit | 每通道 `bridge_chan_ctx` 预留-提交-回滚（`npu_tunnel_ext.c:163-296`） | 每通道 ~数十字节 | 【已核实】 | 杜绝半提交导致头部不一致 | 禁止跨通道共享信用；**强** |
| C7 | 未命中回退 ARM 慢路径 | `try_egress` 失败/算子超时 → `FALLBACK_ARM`，不丢包 | 无 | 【已核实】 | 保证功能正确性优先于极限性能 | 回退路径必须有测试；**强** |

### D. 遥测 / TR-471

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| D1 | TR-471 / RFC2544 线速发包引擎 | Hart7 测试态机：模板+序号偏移+patch+超时；`start/stop/clear` 命令页 | DRAM `0x841A4000` 4 KiB（magic `TR71`） | 【已有 PoC】 | 脱离外部仪表做 10G/Wi-Fi 自测 | 与业务帧抢占需显式仲裁；**中** |
| D2 | 无锁遥测环 | 16 lane × 64 记录 × 16 B，SPSC；Hart6 聚合（`FW/npu_tlm.c:105`） | DRAM `0x841A0000` 16 KiB + `TLM_CTL 0x400` + `TLM_LANE 0x1000` | 【已有 PoC】 | 逐流延迟直方图/水位零中断上报 | 非缓存别名 `0x441A…`；**中** |
| D3 | 丢弃原因/水位/直方图 | `tlm_drop/hist/watermark/sample` 原子累加 | 同 D2 | 【已有 PoC】 | RRO 丢包原因码可定位（`LIVE` 24 个 `rro_drop` 计数） | 计数位宽与回绕；**中** |
| D4 | debugfs `telemetry/hist/tr471` | `K/992-50-*.patch` 双读稳定校验 + trylock | 主机侧 | 【待实测】 | ARM 零轮询读取 | 恢复期间须 `-EBUSY`；**中** |
| D5 | ethtool/debugfs 基础遥测 | `K/992-23-*.patch` | 主机侧 | 【已核实】 | 已有基线可对齐 | 与 992-50 不重复定义；**强** |

### E. 控制面消息 / Mailbox

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| E1 | WiFi `SET_WAIT[34]/GET_WAIT[11]` | `SET_WAIT` id0–33、`GET_WAIT` id0–10；interface id 在 kite=band、eagle=ring（`airoha_offload.h:124-171`；`FW/docs/mailbox.md:72-126`） | 函数指针表在 `.data`；每核 slot | 【已核实】 | 免去驱动的 MMIO 直写 | 表长必须 ≥ Linux 7.4 需求（10/33 是硬门槛）；**强** |
| E2 | Tunnel mail 12 id | id0 模板、2 VXLAN MTU、3 SRv6 模板、5 分片 MTU、7 映射表、8 L4S 开关、9/10/11 扩展 | 表在 `.data` | 【已核实】 | 运行期改隧道行为不重启 | id≥表长必须返回 0（E1 越界）；**强** |
| E3 | HWNAT mail 5 id | INIT/DEINIT/API(80 B 表项写)/统计/L4S（`FW/docs/mailbox.md:149-163`） | PPE 侧 | 【已核实】 | PPE 表项由固件代写，驱动无需懂寄存器序 | 芯片族/封装查表；**强** |
| E4 | MIB0–31 握手 | 13=AQM、14=fault inject、15/16=W3、17–20/28/29=FastTable、22/24/25/26=隧道；**23/31 被闭源占用禁用**（`SPEC:264-299`） | 32×4 B | 【已核实】 | 免 mailbox 的轻量双向握手 | 复用 23 会破闭源/驱动兼容；**强** |
| E5 | Q8 notify + W3 事件环 | `CTRL3 = (2<<11) + BIT(10)`；防未确认覆盖（`mbox_notify_try`，`FW/npu_w3.c:189`） | 12 slot 环 `0x800` | 【已有 PoC】 | 事件不丢、不阻塞 ISR | 30 ms 忙等必须去掉（BUG-07）；**中** |
| E6 | 主机 2 µs 指数退避轮询 | `K/992-34-*.patch` 栈本地结构、去 `GFP_ATOMIC` | 主机侧 | 【已核实】 | mailbox 抖动与分配抖动消除 | 与 E1 表长配套；**强** |
| E7 | 双 HIF PCIe 窗口发布 | `port_type==2`：band0→PCIe0、band1/2→PCIe2；窗口 `0x1FC08030/0x1FC28030/0x1FC48030`（`FW/npu_regs.h:112-117`） | 6 个寄存器 | 【待实测】 | 缺此步 MT7996 描述符环完全不 DMA（Phase 1 探针 CmpltTO 的根因） | 必须 `&0x1FFFFFFF`、禁止 0 地址；**强（但易错）** |

### F. 可编程数据面 / 算子

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| F1 | AOT Mini-eBPF 算子沙箱 | 主机校验+编译为 RV32IMC，写 4 槽 DRAM，经 q6/func6 下发 `OP_WORK`；Hart6 执行（`FW/npu_op.c:1018,1083`；`npu_op_abi.h:47-81`） | 4×32 KiB DRAM `0x84180000`；`OP_SCRATCH` 8 KiB；≤1024 指令、≤256 B 包头 | 【已有 PoC】(`LIVE` loop=OPR6) | 自定义流识别/策略无需重启固件 | 算子内存只读包头前 256 B；**中** |
| F2 | 每包看门狗 + ARM 回退 | 协作式 `mcycle` 检查 + Timer1/PLIC19 兜底；超时 `FALLBACK_ARM`，不吞包 | Timer1、trap 向量 `op_trap_vector` | 【已有 PoC】 | 坏算子不拖死数据面 | 默认 8000 / 上限 120000 周期；**中** |
| F3 | 槽位热加载/回滚 | `LOAD/SWAP/ROLLBACK/UNLOAD` + OPVF 证书 + CRC | 128 B 头 + 128 B 证书 | 【待实测】 | 在线换策略 | ABI 版本必须对齐（2.12）；**中** |
| F4 | uBPF/eBPF RV32 直译 JIT | 解释/直译器常驻，字节码运行时解释 | 解释器 >8 KB，与 `type41` 争 SRAM | 【推测】 | 灵活性最高 | 480 KiB 里塞解释器不现实，须 AOT；**弱** |
| F5 | P4/RMT 全可编程流水 | 每阶段可编程匹配-动作 | 需 TCAM/多级 SRAM，成本远超预算 | 【推测】 | — | 硬件不支持；**不适用** |

### G. 安全与加密协同

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| G1 | SOE 内联 ESP/IPsec | PPE↔SOE（`0x1FBFA000`）由 ARM/PPE 侧驱动（`K/992-44`+PR #465 系列） | 不占 NPU SRAM；**NPU 侧 0 MMIO 命中** | 【已核实】 | 多 Gbps ESP 且 ARM 占用极低 | NPU 只能间接协同；**强（但归属 ARM/PPE）** |
| G2 | NPU 外层 4-Patch + SOE 内联串联 | NPU 做 GRE/NAT-T/PPPoE 外层改写，SOE 做加解密 | `~12 KB` 会话上下文 | 【待实测】 | 唯一可能到"数 Gbps 加密 + ARM<5%"的组合 | 需证明 `0x1fbfa000` 对 NPU 可见或纯 PPE 元数据协同；**中** |
| G3 | 无状态 ACL/黑名单/防 DDoS 前置 | C5 的 `FT_DOM_ACL_SRC/DST` + SYN-cookie 校验（`npu_fasttab.c:1001`） | 16 KiB（与 C5 共享） | 【已有 PoC】 | 百万 PPS 小包下管理面不失联 | cookie 校验需 2 代密钥；**中** |
| G4 | ICV/解密失败帧处置 | 每 wcid ICV 错误表 `type22=0x10008`（`FW/npu_wifi_eagle_dp.c:1349`） | 64 KiB（EAGLE 布局内） | 【已核实】 | 免去坏帧进 ARM 再丢 | 仅 wcid<0x402 有效；**强** |
| G5 | 把 ChaCha20/AES 塞进 NPU | — | — | 【已核实：不可行】 | 纯软数十 Mbps，远逊 A53 | ISA 无 AES/SHA/NEON；**不适用** |
| G6 | 算子镜像完整性 | OPVF 证书 + 槽 CRC（覆盖 `[0x0000,0x007C)`+`[0x0080,0x8000)`） | 128 B 证书 | 【待实测】 | 防未授权热加载 | 密钥托管未定；**中** |

### H. AI / ML

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| H1 | 小 MLP/决策树旁路（每秒级） | Hart6 算子内做流分类/异常打分；输入特征来自遥测环 | 复用 F1 槽位 | 【推测】 | 上限 ≈0.6 G int-op/s（8×800 MHz / 10 周期载入） | 只能做"策略"不能做"每包"；**弱** |
| H2 | AQM 参数自整定 | 用 D2/D3 统计回归调 `limit/delay/target` | 复用 C3 表 | 【推测】 | 免手工调参 | 需先有稳定基线；**弱** |
| H3 | CNN/向量推理 | — | 无 FPU/无 RVV/无 MAC 阵列 | 【已核实：不成立】 | — | **不适用** |
| H4 | CSI/波束权值处理 | CSI 在 WiFi 芯片内部，NPU 无可见缓冲 | — | 【推测】 | — | **不适用** |

### I. 通用计算 / 协处理

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| I1 | GDMA 链式搬运 | ch0 host tx/TXD、ch1 TXD→WiFi、ch3 host out；`0x23` 64 B burst（`FW/npu_tdma.c:21`） | 单引擎，串行 | 【已核实】 | 释放 ARM memcpy；但 ≤2.9 Mpps(64 B) | 值 5–7 的 burst 不搬且不置 done；**强** |
| I2 | 校验和/哈希加速 | IPv4 增量 csum（`npu_aqm.c:171`）、SipHash-2-4（`npu_fasttab.c:133`） | 无表 | 【已核实】 | 免 ARM 重算 | 仅增量式可行；**强** |
| I3 | 常驻看门狗/心跳 | Hart0 50 ms tick，扫 hart1..7 的 `NDBG.beat` | `W3` 页 `0x800` | 【已核实】 | 主机侧少一套定时器 | 不可在监控路径 printf/取锁；**强** |
| I4 | SoC 寄存器代理（UART 控制台） | boot UART 源 22 接 `rd AAAAAAAA` / `wt AAAAAAAA VVVVVVVV`（`FW/docs/platform.md:181-192`） | 1 hart 低占空 | 【已核实】 | ARM 宕机时仍可读/写 SoC 寄存器 | 危险：可写任意地址；**中** |
| I5 | 批量文本/规则匹配 | Hart5/6 空闲档做 CIDR/域名后缀匹配 | 复用 C5 | 【推测】 | 比 grep 快不了多少 | 无实际场景；**弱** |
| I6 | 跑通用 Linux 负载 | 无 MMU、无 OS、M 态裸机 | — | 【已核实：不可行】 | — | **不适用** |

### J. 调试 / 自愈 / 可观测性

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| J1 | NDBG 4 KiB 页 | `0x3E906800`：版本、SRAM 用量、每 hart 字段（loop/beat/isr/mails/traps/mcause/mepc/mtval/ra/sp） | Data SRAM 4 KiB | 【已核实】(`LIVE:1-12`) | 现场取证不需要 JTAG | 布局是接口，只能扩展；**强** |
| J2 | 实时 PC/SP/RA 直读 | `NPU_DEBUG_BASE 0x1EC05000 + core*0x100 + {0,4,8}`，无需停核 | 无 | 【已核实】 | 卡死核当场定位 | 未取指时读 0；**强** |
| J3 | 单核 BYPASS 隔离 | 白名单仅 Hart6；安全点门 `w3_bypass_gate`；非白名单报 `NONBYPASSABLE` 上主机 | `W3` 页 + MIB15/16 | 【已有 PoC】 | 关键面不雪崩 | 需 safe-point 协议；**中** |
| J4 | 主机 WDT 恢复链 | `AIROHA_NPU_WDT_PREPARE/RECOVER/FAILED`；`K/992-37/46/48`；实测 reload **263 ms** | 主机侧 | 【已核实】 | WAN/Wi-Fi 不中断恢复 | 700k IRQ/s 风暴需 W1C 修复；**强** |
| J5 | 段剖析 + PC 采样 | `PROF=1` 分节计时、`ndbg` PC 采样 | `NDBG` 计数区 | 【已核实】 | 定位热点函数 | 采样本身占周期；**强** |
| J6 | Trap 现场快照 | 先写 `mcause/mepc/mtval/ra/sp` 再打印（治 E7 死锁） | `NDBG` 每 hart 记录 | 【已核实】 | 冻结核仍留现场 | 禁止 trap 路径取打印锁；**强** |
| J7 | 固件热重载 | `debugfs reload` 抽自 `airoha_npu_wdt_work` | 主机侧 | 【已核实】 | 不重启不刷 Flash 迭代 | 需 `mt7996e` L1 SER 配合；**强** |

### K. 其他非常规用法

| 编号 | 方案 | 机制与数据路径 | 资源占用 | 成熟度 | 相对 CPU 基线收益 | 门槛 / 适用性 |
|---|---|---|---|---|---|---|
| K1 | NPU 当 SoC "BMC" | I4+J1+J2 组合：ARM 挂死时串口 `rd/wt` 读寄存器、NDBG 取现场 | 极低 | 【推测】（零件已核实，组合未做） | 免 JTAG 救砖 | 需串口独占与安全策略；**中** |
| K2 | 当 WiFi 固件 bug 的硬件规避层 | eMLSR 停滞检测 + 5G/6G WDMA1 冲突时拒绝 5G 卸载（`MT76/0034`,`0040`） | 见 A7 | 【已有 PoC】 | 用可用性换稳定性，避免整段塌陷 | 需 bench 才能默认开启；**中** |
| K3 | FOE 表项注入器 | HWNAT API 写 80 B entry/单值/清表 | PPE 侧 | 【已核实】 | 驱动不必懂表序 | 双 PPE 时 `0x2000` 起归第二片；**强** |
| K4 | RRO 会话/命令环托管 | 见 A10 | `type1` | 【已核实】 | 同上 | 同上；**中** |
| K5 | xPON DBA / GPON 授权检查 | `FW/npu_dba.c`（AN7583 专用）；AN7581 仅 `xpon_license_check`（`npu_ppe.c:120`） | `type134/136` 在 AN7581 不分配 | 【已核实：不适用】 | — | **不适用** |
| K6 | RFC2544 反射器 / SLA 探针 | 复用 D1 的测试通道与时间戳 | 同 D1 | 【已有 PoC】 | 无外部仪表验证 SLA | 需硬件时间戳（`cap_hw_ts` 字段已留）；**中** |

### L. 可迁移范式（SmartNIC / DPU / 嵌入式 AI / 可编程数据面）

| 编号 | 范式 | 在本平台的可落点 | 成熟度 | 收益/风险 | XR1710G 适用性 |
|---|---|---|---|---|---|
| L1 | RTC + 非对称 pipeline（Corundum/Netronome 式） | 静态核绑定：热路径 hart1/2/3 + 慢路径 hart5 + 算子 hart6 + 隧道 hart7（`SPEC:331-342`） | 【已核实】 | 免跨核 I-cache 污染与锁抖动 | **强** |
| L2 | 描述符零拷贝 + 硬件 inline edit（DPU 式） | B1 的 4-Patch，替代 RV32 软拷贝（软拷贝受 250 MB/s 限制） | 【已核实】 | 直接决定隧道能否线速 | **强** |
| L3 | eBPF→裸机 AOT（uBPF/BPF-to-RV32 思路） | F1：主机侧校验+AOT，槽位 32 KiB、看门狗兜底 | 【已有 PoC】 | 可编程性换少量 SRAM/DRAM | **中** |
| L4 | 单一可编程 datapath（P4/RMT） | 无 TCAM/多级匹配硬件 | 【推测】 | 成本远超预算 | **不适用** |
| L5 | wimpy satellite 常驻微控制器（HotNets'25 类） | I3/J1/J2/K1：把 NPU 当"永远在线的旁路 MCU" | 【推测】 | 运维价值高于性能 | **中** |
| L6 | DPU 式 UPF（GTP-U/TEID） | 无 GTP 硬件；可用 B7 模板硬拼但 8 核算力与 SRAM 都不够 | 【推测】 | 不现实 | **弱/不适用** |

## 4. 已被证伪 / 易混淆的说法（Z 系列）

| 编号 | 说法 | 事实与证据 |
|---|---|---|
| Z1 | "PPE 硬件直通 = NPU 算力" | PPE FOE 是独立硬件（AN7581 双 PPE 共 16K 表项，`FW/npu_ppe.c:568`）；NPU 只做 4-Patch/分片/L4S/慢路径，二者算力不可互换 |
| Z2 | "RV32IMC 是 AI 加速器" | RV32IMAC + M 态，Zba/Zbb/Zbc/Zicond/Zicbom/Zcb/Zcmp 全部 trap，custom-0..3 为空（`FW/docs/platform.md:127-161`）；实测上限 ≈0.6 G int-op/s |
| Z3 | "544 KB SRAM 可以随便加功能" | `EAGLE=1+AQM+EXT` 运行时 `0x076E60`，加 4 KiB 守卫后仅 **416 B** 余量（`SPEC:71-88`）；上游作者亦明言 AN7581 上不了 QLimit |
| Z4 | "NPU 与 ARM 缓存一致" | D-cache 不 snoop DMA；跨核发布必须 `fence`（`npu_fence()`，BUG-05）+ 非缓存别名 `0x4xxxxxxx` + 必要时 `0xFC2` 行失效 |
| Z5 | "NPU 能直接驱动 SOE 做加密" | 闭源固件对 `0x1FBFA000` **0 次 MMIO**（`phase0-re-diff-report.md:22`）；SOE 属 ARM/PPE 侧 |
| Z6 | "8 核 ≈ 8 倍单核性能" | 互斥锁 hart 字段仅 2 bit，hart4..7 别名 0..3（`FW/docs/platform.md:24`）；GDMA 单引擎，并行拷贝不加速（`dma.md:92-94`） |
| Z7 | "MLO 各链路有独立硬件队列" | 5 GHz 与 6 GHz 卸载同落 WDMA1，双频并发下行会塌（`MT76/0034-*.patch`） |
| Z8 | "NPU 能访问全部 2 GiB DRAM" | 仅 `0x80000000–0xBFFFFFFF`，更高地址别名（`an7581.dtsi:62`）；2 GiB 板若缓冲落在窗外，NPU 版本号读回 0.0、mt76 不绑定卸载 |
| Z9 | "AN7581 上 Hart 4/5/6 永远闲置" | 仅 kite 模式成立（Phase 1 kite 日志 `hart4..6: loop=IDLE`）；`EAGLE=1` 下 `LIVE:4-11` 显示 ERFL/HAR5/OPR6 全部在跑 |
| Z10 | "把 AN7583 的结论直接搬到 AN7581" | SRAM 512 vs 480 KiB、6 vs 8 hart、16 vs 32 mutex、4 vs 8 Bridge 通道、QLIMIT 可用性全不同（`FW/docs/platform.md:6-30`；`tunnel.md:34`；`SPEC:37`） |
| Z11 | "NPU 可以把 10G 64B 全部送主机" | Host Adaptor 走单一 GDMA：64 B=280 周期 → **≈2.9 Mpps**，而 10G 64B 需 14.88 Mpps |
| Z12 | "TR-471 是自定义压测脚本" | TR-471 是 Broadband Forum 标准（Issue 4, 2024-09，Maximum IP-Layer Capacity），固件实现的是其测量态机 |

## 5. 应收编进重构方案的候选（按价值/可行性排序）

| 排序 | 方案 | 为什么现在编 | 最强证据 | 主要风险 |
|---:|---|---|---|---|
| T1 | A2+A3 RX 主路径 + Buffer ID 批量/同步位图 | 已在实机跑通，是全部上层功能的地基 | `LIVE:4-6` `hart1 loop=ERXD beat=1.83e9`、`sram_used=487,008`、`tdma_tx_full=0` | 位图 stale（BUG-06） |
| T2 | A5 TxDone 缓存读 + 微架构四项（`HAS_HOT_TEXT/ID_BATCH/FAST_POLL/CACHED_TXDONE`） | 纯周期收益、无功能风险 | AN7583 实测 −24%~−26%（`FW/docs/wifi-eagle.md:127-135`） | PCIe 寄存器读 1460 周期，改动易引入忙等 |
| T3 | C1 PPE 双表 16K + `K/992-25/992-44` | 线速的真正来源，NPU 一切方案的天花板由它决定 | `FW/npu_ppe.c:568`；`tunnel.md:163-169` | 与 NPU 流表语义重复导致双写 |
| T4 | B1+B6+B2/B4 4-Patch 隧道与 PPPoE 偏移定案 | 零拷贝改写是唯一结构性优势；BUG-01 已给出正确偏移 | `npu_bridge.c:193`；`SPEC:376` | 短包越界、通道信用耗尽 |
| T5 | E1/E7 邮箱 ABI 与双 HIF 窗口 | 没有 E7 就没有 MT7996 卸载（Phase 1 失败已证） | `npu_regs.h:112-117`；`airoha_offload.h:124-171` | 窗口地址/`&0x1FFFFFFF` 任一错即 CmpltTo |
| T6 | J1–J4+J6/J7 可观测与自愈闭环 | 一切后续实验都靠它取证；reload 263 ms 已实测 | `phase1-hil-verification-report.md:34-54`；`LIVE:1-12` | BYPASS 白名单只有 hart6，误升级会放大故障 |
| T7 | C2+C3 L4S/STA-QLimit | 用户可感知收益最大（延迟/丢包） | AN7583 p50 94→31 ms、丢包 23.8%→0.75% | SRAM 只剩 416 B，`type41` 需按 EAGLE 紧凑表落地 |
| T8 | D1+D2 TR-471 + 遥测环 | 没有自测手段就无法证明 B1–B7 基线 | `npu_tr471.c:571`；`npu_tlm.c:105` | 测试流量与业务抢占 |
| T9 | G4+C5/C3 ICV 处置 + FastTable 前置 ACL/SYN-cookie | 安全与抗 DDoS 唯一"NPU 原生"落点 | `npu_fasttab.c:133,210`；`npu_wifi_eagle_dp.c:1349` | Data SRAM 只剩 `0x600` 守卫 |
| T10 | A7/A8 eMLSR 观测 + `MT76/0034/0040` 规避层 | 直接对治已知 MLO 塌陷/锁死，且改动在驱动侧可控 | `npu_w3.c:689`；`MT76/0040-*.patch` 头部说明 | 需 24h HIL 才能默认启用 |

> 明确**不建议**编入：F5（P4 流水）、H3/H4（向量/CSI）、I6（跑 Linux）、K5（xPON DBA）、G5（ChaCha20 进 NPU）。它们要么缺硬件，要么与 416 B 余量/0.6 G ops 的现实冲突。

## 6. 未决问题

1. **主频与 IPC 的精确值**：遥测报 800 MHz，但 `mcycle` 与真实 ns 的比例、以及分支预测缺失下的实际 IPC 尚无标定实验（只有 AN7552 的周期表）。
2. **`type41`(24 KB) 在 AN7581 `EAGLE=1` 下的真实可用性**：布局上塞进了，但 `LIVE` 的 `sram_used=487,008` 已贴着 480 KiB 上限，缺少长时间压测下的水位证据；上游作者判断"放不下"。
3. **SOE 对 NPU 是否可见**：闭源 0 命中只能证明"没直接用"，不能证明"不可见"；G2 的可行性取决于 `0x1fbfa000` 的 NPU 侧地址映射（需一次只读探测）。
4. **PPE 绑定与 NPU 流表的一致性模型**：谁先建流、谁负责老化、双写冲突如何仲裁，`K/992-44` 与 `npu_fasttab.c` 目前各说各话。
5. **eMLSR 槽位 255 保留与 wcid 复用竞态**：`SPEC:23` 规定 host 只用 0..254，但 wcid 回收后 `wcid_to_slot` 的清零时机需驱动侧证明。
6. **5G/6G 同落 WDMA1 的根因**：是 `mt7996_net_fill_forward_path()` 的软件捆绑，还是 WDMA1 的硬件队列上限？决定 0034 是永久规避还是临时补丁。
7. **DRAM 窗口在 2 GiB 板上的稳定性**：`npu-dma` 池已放 `[0x91000000,0xC0000000)`，但"预留低 DRAM 导致 mt7996 固件加载后挂死"的上游报告提示需要实机复现确认。
8. **AOT 算子的实际算力**：`OP_MAX_INSNS=1024`、`256 B` 包头、8000 周期预算下能表达的策略复杂度，尚无一例真实算子跑通（`LIVE` 仅见 hart6 空转）。

## 7. 证据索引

| 文件 | 用途 |
|---|---|
| `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md` | SRAM/DRAM/MIB/邮箱/hart 分派的权威表（冲突已裁决） |
| `docs/npu-moonshot/phase0-re-diff-report.md` | 闭源 MMIO 测绘（1,304 处/234 地址）、SOE 0 命中 |
| `docs/npu-moonshot/phase1-hil-verification-report.md` | 实机重载 263 ms、ABI -EINVAL 根因、EAGLE 探针 CmpltTO |
| `docs/npu-moonshot/phase2-eagle-rro-design-spec.md` | PCIe0/1/2 窗口真值、`type1` 紧凑描述符表 |
| `.npu-moonshot-tmp/live2_npu.txt` | 现网 NDBG/telemetry/PROF 快照（800 MHz、487,008 B、8 hart loop） |
| `.npu-moonshot-tmp/ClankerNPU/docs/*.md` | 逐子系统机制（dma/tunnel/wifi-eagle/wifi-kite/sta-qlimit/mailbox/platform/memory/errata） |
| `.npu-moonshot-tmp/ClankerNPU/docs/benchmark-an7583-mt7993.md` | 唯一带统计口径的收益表（延迟/丢包/周期） |
| `target/linux/airoha/dts/an7581.dtsi` | NPU 节点、`npu-dma` 12 MiB、DRAM 1 GiB 窗口约束 |
| `package/kernel/mt76/patches/0034/0040-*.patch` | 5G/6G WDMA1 冲突、eMLSR 停滞观测的驱动侧落地 |
| 外部 | mainline mt76 "NPU offload for MT7996"（2025-09）、"NPU eagle offload v2"（2026-03）、`airoha_offload.h` 34/11 ABI、TR-471 Issue 4、DualPI2 RFC 9332；社区实测：<https://forum.openwrt.org/t/clankered-airoha-npu-firmware/253870>；NPU DRAM 1 GiB 窗口 RFC：<https://lkml.iu.edu/hypermail/linux/kernel/2610.3/00453.html> |
