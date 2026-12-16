# R2 · NPU 未被开发/未被现有固件利用的能力盘点与新组合（AN7581 / XR1710G）

> 目标：只列**有硬件或源码依据的未占资源**与**可验证的新组合**，不写泛泛而谈的"可以再做点 AI"。
> 证据前缀：`CN` = `.npu-moonshot-tmp/ClankerNPU/`，`KD` = `.npu-moonshot-tmp/airoha_npu.c.new`，`SP` = `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`，`P0` = `docs/npu-moonshot/phase0-re-diff-report.md`，`LN` = `.npu-moonshot-tmp/LibrANPU/`，`DTS` = `target/linux/airoha/dts/`。
> 成本模型统一取 `CN/docs/platform.md:110-125,158-161`（AN7552@800 MHz 实测）：ALU 1、taken branch 5、SRAM 栈 load 10、MMIO read 40、uncached DRAM load 73–95（循环内 80–95）、D-cache hit ≈7 / 顺序 miss ≈50。
> 归属标签：**[直]** NPU 直接可做；**[协]** 需 PPE/ARM/驱动协同；**[硅]** 需改硬件/换硅片。**未经实测的推断一律标【推测】【待实测】**。

## 0. 先行结论（给 lead 的五条）

1. **本轮真正的"空闲算力"不是"3 个 Hart 空转"，而是 Hart 0 与 Hart 4**：当前 AN7581 KITE 构建已把 8 个 Hart 全部派活（`CN/npu_main.c:481-521`；`CN/npu_config.h:146-190`），Hart 4 走完 `core4_wifi_init_wrapper`（`CN/npu_main.c:376-389`）后返回，被 `crt0` 送进 `npu_dbg_idle`（`CN/crt0.S` 末尾 `call npu_dbg_idle`），10 µs 轮询一次；Hart 0 在 `layout_ready` 之后只做 50 ms 巡检 + 10 µs 轮询（`CN/npu_main.c:288-295`）。两者都是 >95% 空转，且 Hart 4 天生不承担数据面。
2. **Buffer SRAM 在 KITE 下确有约 100 KiB 空闲**（envelope `0x5EE20` vs `0x78000`，`CN/npu_sram.c:59-64`），而 EAGLE 只剩 4.5 KiB（`0x76E60`，同文件 49-58）。任何需要 SRAM 的新点必须区分 KITE/EAGLE 两套预算。
3. **Data SRAM 的 64 KiB 只有低 32 KiB 可用**（`0x3E908000` 起镜像低半区，`CN/npu_regs.h:275-282` + `CN/link.ld:14-16`），因此 master-spec §1.3 的 `0x3E908000..0x3E910000` 顶窗**不可当作独立资源**；本项目已把 eMLSR/FastTable/TLM/L4S 全部搬到 DRAM `0x841A5000..0x841AC800`（`CN/npu_regs.h:333-353`）。任何"64 KiB Data SRAM"预算都要按 32 KiB 重算（该别名事实本身仍需独立复核，见 §8-6）。
4. **2 MiB 是软件自设预算，不是已证实的硬件窗口**：DTS 预留 10 MiB（`DTS/an7581.dtsi:38-41`），驱动只把固件文件卡在 2 MiB（`KD:33,1170`），而固件自身的数据面校验接受 `0x80000000..0xBFFFFFFF`（`CN/npu_op.c:946`）。**立即可用的权重区 ≈1.69 MiB**（见 §1.2），0.75 MiB 不是瓶颈。
5. **最便宜的三个"信息增益"动作都不碰数据面**：DRAM 越界写读回环、PLIC 192 源 pending 扫描、`mhpmcounter3/4` 事件编程（§7）。三者都是只读或单次写、RAM-only 可回滚。

## 1. 资源盘点：谁真正空着（先分清"NPU 触达"与"ARM 侧协同"）

| 资源 | 现状（源码/白皮书依据） | 仍未占用 | 归属 |
|---|---|---|---|
| 8×RV32IMAC Hart | 全 8 核已派活；KITE: H0 巡检、H1/2/3 数据面、H4 IDLE、H5 L4S/FT/隧道、H6 遥测+AOT、H7 隧道（`CN/npu_main.c:235-474`） | H4 全程、H0 初始化后 ~95%、H6 遥测间隙 | [直] |
| 32 个 HW Mutex | 实占 0/3/4/5/6/8/9/10/11/12/13/15/17/18/30（`CN/docs/platform.md:29-39`、`CN/npu_sram.c:451`、`CN/npu_mbox.c:114-118`、`CN/npu_bridge.c:17`、`CN/npu_tdma.c:582`） | **17 个空闲**（1,2,7,14,16,19-29,31）；但 hart 字段只有 2 bit，Hart4-7 互别名（`platform.md:23`） | [直] |
| PLIC 192 源 | 已注册：8+n 邮箱、18-21 定时器、22 UART、24/25 或 32/33 BME/BMGR、59 调试计数器、95 PPE 归还（`platform.md:68-77`、`CN/npu_main.c:266,711`、`CN/npu_tdma.c:347`） | **≈176 源未枚举**；源 95 唯一优先级 17（`CN/npu_plic.c:106-107`） | [直]（发现）/ [协]（外设侧还得有人清状态） |
| 片上定时器 | 4 个（PLIC 18-21，`CN/npu_globals.c:25-33`）：Timer0 10 ms 心跳（`CN/npu_main.c:712`）、Timer1 仅 AOT 看门狗（`CN/npu_op.c:35-37,246-256,1207`） | **Timer2/3 + 3 个 CPU timer 全空**（`CN/npu_timer.c:183-202` 只有定义、无调用点） | [直] |
| Mailbox / MIB | MBQ0（H0 承 func0/1/4/5）、MBQ6（AOT）、MBQ7（隧道 ISR）、MBQ8（notify）、MBQ5（FastTable 仅挂回调，中断未在 H5 使能）（`CN/npu_mbox.c:102-158`） | **MBQ1-MBQ4 无处理表**（每 Hart 独立命令通道形同虚设）；MIB 7/8/9/30 空，MIB1-6 仅"可选门铃"占位（`SP:266-299`） | [直] |
| NPU Bridge 8 通道 | Ch1/2=L4S、Ch3=分片、Ch4=扩展隧道、Ch5=FastTable、Ch7=传统隧道（`CN/docs/platform.md`/`SP:346-349`、`CN/npu_l4s.c:5-8`） | **Ch0、Ch6 无主**（`CN/npu_bridge.c:99-106` 只做缓冲初始化） | [直] |
| 硬件 4-Patch | 4×16-bit BE 常量写，偏移 ≤0x3FFF（`CN/npu_bridge.c:192-195`、`CN/npu_tunnel_ext.h:112-125`） | 只用于隧道外层头；**无读改写** → TTL/checksum 递减类改写不可行（这条要写死） | [直] |
| Host Adaptor 环 | 用 TX0/1、RX0/1、IN0/1（`CN/npu_hostadpt.c:113-171`） | 寄存器布局给出 8 TX(+0x00..0x70)、8 RX(+0x80..0xF0)、6 IN(+0xD0A0..0xD100)（`CN/npu_regs.h:126-137`）→ **6+6+4 未用，存在性【待实测】** | [直]（存在性待证） |
| PCIe Inbound 窗 | AN7581 三对窗（`CN/npu_regs.h:110-117`）；两波段构建按 rx 环映射到 PCIE0/1（`CN/npu_wifi_eagle.c:1118-1165`） | 两波段时 **PCIE2 窗成对空闲**；窗口 base/end 可取任意 SRAM 片（同处代码按 `&0x1FFFFFFF` 写） | [直]/[协] |
| TDMA TX/RX | 仅用 ring0/1（`CN/npu_wifi.h:16-23`、`CN/npu_tdma.c:269-296,619-697`）；FC 寄存器只在 init 写一次（`CN/npu_wifi.h:28-30`） | 寄存器按 `+0x10` 步进暗示 8 TX/8 RX 环（`CN/npu_regs.h:193-194`）→ **6+6 未用（存在性【待实测】）**；运行期 FC 从未被主动断言 | [直] |
| DRAM 窗 | `0x84000000` 起 2 MiB 为 link/regs 自设（`CN/link.ld:14-16`、`CN/npu_regs.h:315-318`） | 已用 ≈0x2D000(text+8×16 KiB 栈)+…；**空闲 ≈1.69 MiB 已证明可达**，>2 MiB【待实测】（§1.2） | [直] |
| Buffer SRAM 480 KiB | KITE envelope `0x5EE20`（`CN/npu_sram.c:59-64`） | **≈100.5 KiB**（0x191E0）；EAGLE 仅 4.5 KiB | [直] |
| Data SRAM 64 KiB | 只低 32 KiB 可用；`.data+.bss` 15,940 B + NDBG 4 KiB + W3 2 KiB + OP 8 KiB（P0 报告 §2、`CN/link.ld:39-40`） | 名义 32 KiB 里约 4-6 KiB 真余量 | [直] |
| 调试 CSR | PC/SP/RA per Hart（`CN/npu_regs.h:64-68`），已被 `npu_core_probe` 与 PC 采样器使用（`CN/npu_main.c:124-138`、`CN/npu_dbg.c:238-248`） | **不是空闲硬件，而是"已存在但只用了一成的观测面"** | [直] |
| WDT / 复位链 | `NPU_SCU_RSTCTRL1=0x10001788` 一次性脉冲（`CN/npu_main.c:692-694`）、`npu_reboot()` 写 `0x1FB00040=0x80000001`（`CN/npu_main.c:85-90`）、主机侧 992-37/992-46 | **单 Hart 复位 / NPU 自复位从未探测** | [直]（可行性【待实测】） |
| 性能计数器 | `mcycle/minstret` 可用；`mhpmcounter3/4` 存在、`mhpmevent=0`（`platform.md:136-138`）；另有语义未明的 `0x1EC0FF0C/0x1EC0FF10` 计数器块（`CN/npu_wifi.c:17-34` 只打印） | **事件选择从未编程**；调试计数器块语义未解 | [直] |
| BMGR / BME | BMGR 在 KITE 用于 RX bufid 池（`CN/npu_tdma.c:192-210`）；BME 仅在非 AN7581 编译（`CN/npu_config.h:71`） | BMGR 的"通用对象池"用法未用；**AN7581 是否有 BME 无证据**（P0 报告寄存器表未出现 0x1EC0B8） | [直]/[硅] |

**明确不属于 NPU 直接能力**（防止把 ARM/PPE 的能力算进来）：
- SOE（`0x1FBFa000`）：闭源固件 **0 次** MMIO 命中（`P0` 报告 §1 表末行）。NPU 侧是否可读写该窗 **无证据**，按 [协] 处理。
- PPE FOE 表项写入：NPU 只能**按主机下发的 80 B 表项**写入 PPE 窗口（`CN/npu_ppe.c:843,912-942`），FOE 哈希/老化主逻辑仍在 ARM 侧驱动（[协]）。
- RSSI/CSI/TSF：**固件源码里没有任何 `rssi/snr/tsf/timestamp` 解析**（全仓 grep 为空），说明 NPU 手里没有射频元数据；射频感知类想法当前 [协] 且不可行。
- 原子操作：AMO/LR 在非缓存 DRAM 别名上会 fault（`platform.md:140`）；跨 Hart 计数只能用 cached 别名或 SRAM。
- 无 MMU/无 FPU/无 AES/SHA/Zbb/Zicond（`platform.md:127-141`）：加密与向量类算子不可行。

---

### 1.1 "空闲"到底有多少周期（按成本模型换算）

- Hart 4（IDLE）：每 10 µs 做一次 `npu_dbg_poll`（≈ beat++、1 次 SRAM 读改写 ≈ 30 cycles）+ 命令轮询（1 次 SRAM load 10），**占用 <1%**；按 720–800 MHz 计，≈ **7.2–8 M cycles/s 可用**。
- Hart 0（巡检）：50 ms 一次扫 7 个 Hart（每 Hart ≥2 次 SRAM 读 ≈ 40 cycles）+ 10 µs 轮询，**≈ 1–2%**。
- Timer2/3 + CPU timer 0-2：完全未接，可提供 **1 kHz–10 kHz** 的独立节拍而不与 Timer0（Hart2 心跳）和 Timer1（AOT 看门狗）抢中断。
- PLIC 空闲源 ≈176：每个源都自带"优先级 + pending + claim"，等于 **176 条未插线的硬件事件通道**（能不能用取决于对应外设是否真有事件，需扫描）。

---

### 1.2 2 MiB 之谜：是硬件窗口还是软件预算？（附权重区账本）

**结论：2 MiB 是软件预算；数据面可达远超 2 MiB；指令取指 >2 MiB 未证。**

支持"软件预算"的三条独立证据：
1. `CN/link.ld:14-16` 把 `DRAM` 区定义为 `LENGTH = 2M`——链接器预算，不是寄存器。
2. `KD:33` `NPU_EN7581_FIRMWARE_RV32_MAX_SIZE 0x200000`，并且加载路径 `KD:470-478` 以该值做 `fw->size` 上限检查；`KD:552-553` 又把 `fw_res.start + 0x200000` 写进 MIB10——**驱动自己的策略值**。
3. 固件侧把 2 MiB 当"允许窗口"来校验：隧道宿主表 `CN/npu_tunnel.c:83-99`、AOT 沙箱 `mepc∈[0x84000000,0x84200000)` `CN/npu_op.c:538`、PC 采样默认基址 `CN/npu_dbg.c:268`。**全是自设边界**，改一行常量即可放宽（前提是硬件真的解码）。

支持"数据面远超 2 MiB"的两条证据：
1. `CN/npu_op.c:946` 要求 operator 包地址 `pkt_addr ∈ [0x80000000, 0xC0000000)`，随后 `CN/npu_op.c:955-956` 用 `(pkt_addr & 0x3FFFFFFF) | 0x40000000` 取**非缓存别名**逐字节读——即固件预期 host DRAM 在 **0x80000000..0xBFFFFFFF 整个 1 GiB 窗口**可读。
2. 鹰鹰路径把芯片写过的 RRO MSDU 页通过 **D-cache 别名 `0x8xxxxxxx`** 读回（`CN/docs/wifi-eagle.md:126-133`、`platform.md:149-153`）；`CN/npu_internal.h:1217-1232` 的采样与 `NO_HOT` 路径同理。DTS 侧 `npu_pkt@0x8a000000`(44 MiB)、`npu_txpkt@0x8cc00000`(64 MiB)、`npu_ba@0x90c07000`(2 MiB) 都是 NPU 的数据池（`DTS/an7581-npu-wlan.dtsi:12-25`）。

支持"指令取指 >2 MiB 未证"的理由：全部代码都在 `<0x8400D000`，`mepc` 检查是策略；`CR_CORE_BOOT_BASE(n)` 只被写入 `fw_res.start`（`KD:556-565`）。**没有一条指令从 `≥0x84200000` 取过指**，所以该区间对 I-cache/取指端口是否解码 **【待实测】**。

**权重区账本（现在的真实可用量，全部在已证明可达的地址内）：**

| 区间 | 大小 | 依据 | 状态 |
|---|---:|---|---|
| `0x84000000..~0x8400D000` | ≈52 KiB | 当前 ClankerNPU `.text+.rodata`（P0 报告 §2.3） | 已用 |
| `~0x8400D000..0x8402D000` | 128 KiB | 8×16 KiB 栈（`SP:150`、`CN/link.ld`） | 已用 |
| **`0x8402D000..0x84180000`** | **≈1.34 MiB** | `SP:150-151` 栈顶与 AOT 槽之间无分配 | **可用（可达性由两侧实际使用间接证明）** |
| `0x84180000..0x841A0000` | 128 KiB | AOT 4×32 KiB（`SP:151`） | 已用 |
| `0x841A0000..0x841A5000` | 20 KiB | TLM_RING + TR471（`SP:152-153`） | 已用 |
| **`0x841A5000..0x84200000`** | **0x5B000 ≈ 364 KiB** | `SP:154` 标注"reserved/guard，no v1 allocation" | **可用（W3/TLM 实际使用到 0x841AC800，证明该段可读写）** |
| `0x84200000..0x84A00000` | 8 MiB | `DTS/an7581.dtsi:38-41` 预留、`KD:1391-1396` 全量 ioremap | **【待实测】** 见 §7-E1 |

→ 对"本地小模型权重 0.75 MiB → 数 MiB"的答复：**0.75 MiB 现在就能放下，且有 ≈1.7 MiB 富余；要跨过 2 MiB 必须先做一次写读回环**。另外：驱动 `max_size` 只约束**固件文件**，不约束这两块数据区，故无需改 DTS（它们已在 `npu_binary` 的 10 MiB 预留内）。

## 2. A 类：数据面新用途（A1–A7）

### A1 · 生产流量的"NPU 自源帧"（Ch6 + 模板段 + Hart 4） **[直/协]**
- **机制**：TR-471 已证明 NPU 能**自己造帧**并从 Bridge 发出（`CN/npu_tr471.c:699-722` 用 `SEG_TYPE(0)|ch` 发测试帧）。把同一 `tunn_plan` 机制用于生产控制帧：模板段 `SEG_TYPE(5)`（纯头，`CN/npu_tunnel.c:254,294-305`）+ 负载段 `SEG_TYPE(1)`，源地址指向 Buffer SRAM；目标通道用空闲 **Ch6**。
- **为何没人做**：现有 Bridge 路径只"改写 PPE 交下来的 ingress 描述符"（`CN/npu_tunnel.c:140-170`），自源仅存在于测试模式且被显式仲裁（`CN/npu_main.c:210-226`）。
- **关键假设**：`w2` 的 type 字段对 PPE 侧含义 = "0 自源/1 外部 ingress/2 丢弃/5 纯头"（现用值见 `CN/npu_bridge.c:222`、`CN/npu_tr471.c:703,719`）——**type=0 用于生产帧是否被 PPE 正常转发【待实测】**。
- **预算**：7 次 MMIO 写（7×≈1 posted cycle）+ 1 次 credit 读 40 ≈ **60–300 cycles/帧**；模板 1–2 KiB SRAM；Hart 4 余量足够（10 k 帧/s 仅 3 M cycles/s）。
- **最小验证**：Hart 4 用 Ch6 发 1 帧 64 B（自定义 ethertype），host 侧 `tcpdump -i <lan> ether proto 0x88b5`；同时读 NDBG 的 `NC_BRIDGE_EGRESS_FAIL` 与 `0x1EC12050+6*4` 信用。若 PPE 丢弃，改发到 Ch0 与 type=0/1 组合做矩阵对照（4 次实验封顶）。
- **退路**：回到 TR-471 已证的 TDMA TX 自源路径（`CN/npu_tdma.c:619-697`），只做测试/遥测，不碰生产流量。
- **ICE**：I4 C3 E3 → **P1**。

### A2 · eMLSR 卡链的"帧级重传缓冲"（100 KiB 空闲 SRAM） **[直]**
- **机制/为何没人做**：W3 现有 eMLSR 逻辑只做**检测+限流+通知**（`CN/npu_w3.h:122-157`、`CN/npu_w3.h:138-144` 的 `TX_DONE_NO_PROGRESS/BA_WINDOW_NO_PROGRESS`）。扩展：每 wcid 保留最近 N 帧的 SRAM 副本（2 KiB/帧，N=32 → 64 KiB），卡链被判定后在**兄弟链**重提交同一帧，原 token 保持 pending 至 txdone 或超时；mt76 从不重传已入队帧（白皮书 §2.4 的卡死根因），W3 v1 只改路由新帧、无副本可用。
- **关键假设**：①芯片在卡链时**不会**把帧悄悄发出去（否则双份 MSDU 上链，接收端不按 802.11 重复帧过滤）；②`WLAN_FUNC_SET_WAIT_FLUSHONE`（`CN/npu_wifi.h`/`npu_globals.c:105`）能先清空旧链——若必须 flush，则本项退化为"flush 后重发"。
- **预算**：入队时 1 次 2 KiB 拷贝（≈2 KiB×10 cycles/4B 字 ≈ 5 k cycles，只在 host→WiFi 大帧路径）或零拷贝（直接用 tx token 缓冲，不额外存）；SRAM 64 KiB；Hart 4 空闲。
- **最小验证**：先量"卡链时帧去哪了"：在 eMLSR 客户端高频切换下，NPU 侧记录 `sent-done` 差值与 flushone 返回值（现有 `sta_q_sent/done`，`CN/npu_globals.c:632-637`），若差值只由 flush 清零 ⇒ 芯片确实滞留，可做副本重发。
- **退路**：只做"卡链时立即 flushone + 重路由新帧"，即现状加强版。
- **ICE**：I3 C2 E2 → **P2**。

### A3 · 把 PPE/QDMA 的"WiFi TX 队列水位"从诊断量变成闭环控制量 **[直]**
- **机制**：`0x1FB55100/04`（band1）与 `0x1FB57100/04`（band2）是一对"选择器 + 返回长度"的队列水位读口，L4S 已在用（`CN/npu_l4s.c:54-57,107-112`）。现状只喂给**固定阈值** `l4s_qlen_thresh=100`（`CN/npu_globals.c:248-250`）。扩展：扫描全部 selector（宽度 16 bit，`& 0xFFFF`），建立 per-port/per-AC 水位表（16 B/项），用 DualPI2 的**目标队列**而不是固定阈值，并把水位写进 TLM 的水位环（`CN/npu_tlm.h:64`）。
- **为何没人做**：L4S 的目标是"标记 ECN"，不是"控队列"；`npu_sta_q` 只统计帧数不统计字节/水位（`CN/npu_sta_q.c:17-23`）。
- **关键假设**：selector 空间 ≥ 2×4（port×AC），且水位在两次读之间单调可采样——**selector 语义【待实测】**。
- **预算**：每包 1 次 MMIO 读 40 + 比较 ≈ **60 cycles/pkt**；或每 100 µs 采一次（40 cycles/100 µs ≈ 0.04% Hart4）。
- **最小验证**：Hart 4 每 1 ms 遍历 selector 0..31，把返回长度写进 NDBG `cnt[]`；host `sys memory 1e906a80` 读回；在 iperf 单向饱和下观察哪几个 selector 随流量线性增长。
- **退路**：继续用固定阈值（现状）。
- **ICE**：I3 C3 E3 → **P1**。

### A4 · QUIC/五元组流状态表（空闲 SRAM 32 KiB，FastTable 只到 L3） **[直]**
- **机制**：FastTable 是 16 KiB、4-way、三个域（DIRECT/ACL_SRC/ACL_DST）的 **CIDR 表**（`CN/npu_fasttab.h:18-57`），没有 per-flow 状态。用空闲 SRAM 建 1024×32 B 五元组表（含 QUIC 首字节后的 DCID 8 B——0-RTT/1-RTT 短头 DCID 均明文可见，无需密钥），统计每流 pkts/bytes/last_ts，供 FastTable 直连判定与 L4S 选流共用。
- **为何没人做**：FastTable 的定位是"无状态 ACL/直连快表 + SYN cookie"（`CN/npu_fasttab.h:236-243`），不打算记流；QUIC 可见性此前被认为需要 TLS 解密。
- **关键假设**：可稳定解析 UDP 后 QUIC 头（长/短头分支）且 DCID 长度可变（需按首字节解析，不能假定 8 B 固定）。
- **预算**：5-tuple 哈希（SipHash-2-4 已在 `CN/npu_fasttab.h:237`，但每包 SipHash ≈ 200+ cycles 偏贵）→ 改用 2 轮乘法混合 ≈ **40–70 cycles/pkt**；SRAM 32 KiB；表更新走 Hart 4（10 k pkt/s 也就 0.7 M cycles/s）。
- **最小验证**：先做**离线**验证——FastTable 的核已可用宿主 `gcc -m32` 单测（`CN/npu_fasttab.h:4-15` 的 `FT_HOST_TEST` 模式）；喂 1 万条抓包，断言 DCID/5-tuple 提取正确率 100%，再上机。
- **退路**：只做"每 wcid 字节计数"（现有 `npu_rx_bytes_entry` 已按 entry 计数，`CN/npu_globals.c:508-510`）。
- **ICE**：I3 C3 E2 → **P1**。

### A5 · 多流并发分片重组（单槽 → 64 槽） **[直]**
- **机制**：当前每个 Bridge 通道上下文只有 **1 个 v4 + 1 个 v6** 重组槽（`struct bridge_chan_ctx.reasm_v4/reasm_v6`，`CN/npu_tunnel_ext.h:101-104`）。用空闲 SRAM 扩到 64 槽（96 B/槽 ≈ 6 KiB + 页池），按 (src,dst,id,proto) 哈希取槽。
- **为何没人做**：E4 的原始缺陷只是"Ch3 没人轮询"（白皮书 §2.4 E4），修完就没再往下想；单槽在单流下永不暴露。
- **关键假设**：PPE 交来的分片是"同流连续"还是"多流交织"——**取决于 PPE 的分流策略**，需实测。
- **预算**：哈希 + 槽访问 ≈ **100–150 cycles/分片**（SRAM 读写各 10）；64 槽 × 96 B + 8 KiB 页池。
- **最小验证**：用 TR-471 发包器同时注入 2 条交错的分片流（不同 IP ID），统计 `NC_TUN_REASM` 与超时计数；单槽下应看到第二条流被丢弃/覆盖。
- **退路**：按流哈希把分片分派给 Hart 4/6，各持 1 槽（把并发变成多核并行）。
- **ICE**：I3 C3 E3 → **P1**。

### A6 · 无损背压：运行期断言 TDMA FC，而不是丢包 **[直/协]**
- **机制**：Bridge 信用耗尽即返回 `EAGAIN`（`CN/npu_bridge.c:119-120`），调用方二选一：丢（`bridge_plan_drop`）或延后（`tunnel_deferred`）。TDMA 有 `TDMA_FC_CFG0/1/2`（`CN/npu_wifi.h:28-30`），但**只在 init 写了一次**（`CN/npu_tdma.c:340-350`）。扩展：信用低水位时主动置 FC 位，让 PPE/上游减速，队列吸收突发；解除后清位。
- **为何没人做**：FC 被视为"板级初始化参数"，没人把它当拥塞信号执行器。
- **关键假设**：FC 位对 PPE→TDMA/WiFi 路径是**暂停**语义而不是"丢/复位"——**位定义【待实测】**（先只读 `sys memrl 1fb521f0/1fb521f4/1fb52230` 在压力下的变化）。
- **预算**：**2 次 MMIO 写/次穿越**（≈80 cycles），按毫秒级发生 → 可忽略。
- **最小验证**：Hart 4 监视 `0x1EC12050+4*ch` 低字节（等待数）与 `>>8`（信用）双阈值穿越计数，写 NDBG；压力下对比"FC 断言/不断言"两组丢包计数。
- **退路**：继续 ECN 标记（已有 L4S）。
- **ICE**：I3 C2 E2 → **P2**。

### A7 · 双频组播零拷贝复制（低优先） **[推测]**
- **机制/为何没人做**：`tunn_plan` 允许同源多段（`CN/npu_tunnel_ext.h:117-144`、`CN/npu_tunnel.c:154-170`），两段同 src、不同 port 即可让 Bridge 硬件把一帧 DMA 出两次；host 侧复制对 mDNS/ARP 量级够用，且无人验证 PPE 是否对同源双段做引用计数。
- **关键假设/预算**：两次 DMA 之间源缓冲不被改写（需 Hart 侧生命周期约定）——**无源码证据，纯【推测】**；2×7 次 MMIO 写 ≈ 300 cycles/复制，SRAM 0。
- **最小验证/退路**：Ch6 发同一 64 B 帧到两 port，host 双口同时抓包；失败即回到 host 复制（不做）。
- **ICE**：I2 C3 E4 → **P2**。

## 3. B 类：控制/管理面新用途（B1–B8）

### B1 · 连续、全 Hart、定时器驱动的 PC 采样剖析 **[直]**
- **机制**：`NPU_PROFILE` 已有 `npu_prof_sample()`：读 `NPU_CSR_PC(target)`，按 `(pc-base)>>shift` 落到 `ndbg->buf[256]`（`CN/npu_dbg.c:238-248`）。但采样点来自**被采样 Hart 自己的 `npu_dbg_poll`**（`CN/npu_internal.h:1228-1229`）——自采样偏差 + 单目标 + 无 ISR。扩展：Timer2（PLIC 20，空闲）在 Hart 4 上 1 kHz 中断，ISR 里读 **8 个 Hart 的 PC**，各自 128/256 桶；同时每 64 个样本读一次 `HW_MUTEX_STATUS` 记录"卡在锁上"的指纹。
- **为何没人做**：剖析器是为基准测试做的一次性工具，没人把它变成常驻观测。
- **关键假设**：8 次 `NPU_CSR_PC` 读在 ISR 里不引入可见抖动（8×40=320 cycles/1 ms ≈ 0.04% Hart4）。
- **预算**：ISR ≈ **400–500 cycles**（8×MMIO 40 + 8×SRAM 10 + 记账）；SRAM 8×256×4=8 KiB（可放 DRAM 尾部）；Hart 4。
- **最小验证**：`PROF=1` 构建，Hart4 用 Timer2 采样 Hart1（WiFi RX），跑 B2 吞吐；把直方图 dump 到 NDBG `buf[]`，用 `llvm-objdump -d firmware.dis` 把热点 PC 落到函数名（工具链已在 P0 报告 §2 验证）。
- **退路**：保留 host 命令式采样（`NDBG_CMD_PROF`，`CN/npu_dbg.c:337-341`）。
- **ICE**：I4 C4 E4 → **P0**。

### B2 · 互斥锁持有看门狗（不靠 Hart 心跳） **[直]**
- **机制**：`HW_MUTEX_STATUS(hart,off)` 给出 `bit16=held`、`bits[15:8]=owner`（`CN/docs/platform.md:12-18`，`CN/npu_regs.h:73,79`）。Hart 0/4 每 50 ms 扫 32 锁 × 8 Hart（256 次 MMIO 读），对"held 且 owner 的 PC 在两次扫描间不变"判为死锁指纹（E2 的"持锁 0 后放弃"正是这类）。
- **为何没人做**：W3 只看心跳/loop tag（`CN/npu_w3.h:182-199`），无法给出"卡在哪把锁"；E2 是在代码层修的，没有检测器。
- **关键假设**：①`held` 位能反映他人持锁（源码只把它当"我是否持有"用，跨 Hart 读语义**【待实测】**）；②owner 只有 2 bit → Hart4-7 互相别名（`platform.md:23`），只能给出 {0,1,2,3} 类。
- **预算**：256×40 = **10,240 cycles/扫描**，20 Hz → 0.2 M cycles/s（≈0.03% Hart0）。
- **最小验证**：用现有 B6 故障注入（MIB14，模式 1/3，`CN/npu_w3.h:38-50`）让 Hart 6 在持锁临界区内 stall（需要一个测试钩子），观察扫描能否报出"held + PC 不变"；先做无锁 stall 作对照。
- **退路**：只用心跳（现状）；把"锁 ID"并入 W3 事件（`npu_w3.h:211-228` 的 slot 足够）。
- **ICE**：I4 C3 E3 → **P0/P1**。

### B3 · Mailbox 批量命令 + Q8 事件聚合 **[直/协]**
- **机制**：现状一个命令一次 mailbox 中断 + 一次 `mbox_isr` 派发（`CN/npu_mbox.c:30-100`）；NPU→host 的 Q8 通知**忙等 30 ms/30 次**且可能覆盖未确认事件（`CN/npu_mbox.c:192-218`，BUG-07）。扩展：①命令面用"DRAM 命令环 + 单 doorbell"——FastTable 已证明这条路可行（64 B 命令块 `ft_cmd` + MIB18 物理地址 + MIB19 seq，`CN/npu_fasttab.h:18-27,189-202`），把 WiFi/Tunnel/HWNAT 三条老传输也搬过去；②事件面按 50 ms tick 把多事件压进 W3 事件环（12 槽 × 64 B，`CN/npu_w3.h:211-228`），Q8 只在环非空时发一次。
- **为何没人做**：老传输是厂商 ABI（func0/1/4/5），改造成本高；FastTable 只给自己用。
- **关键假设**：非缓存 DMA 一致性可保证——**已知坑**：EN7581+MT7996 上 mailbox 缓冲的 DMA 方向/回读曾回归（[syzbot 系列](https://ci.syzbot.org/series/48099793-39d1-4a39-a192-e5bc1e00362a/all_patches)）。批量方案必须显式 `dma_sync`/cache 维护，否则回读 0。
- **预算**：省掉每次命令 1 次中断+派发（≈200–400 cycles + host 唤醒）；代价 1 次 doorbell 40 cycles/批。
- **最小验证**：对比 10 k 次 `FT_OP_GET_INFO`：逐条 doorbell vs 16/批，测 host `airoha_npu_send_msg` 往返 p50/p99（现有 `992-34` 已是 2 µs 退避轮询）；同时看 `ndbg->hart[5].mails` 增长。
- **退路**：保持逐条命令（兼容 ABI v1）。
- **ICE**：I4 C3 E3 → **P1**。

### B4 · AOT/固件槽的强校验（CRC 之上加摘要，Hart 4 后台核） **[直]**
- **机制**：AOT 槽目前只有 CRC（覆盖 `[0,0x7C)`+`[0x80,0x8000)`，`SP:156`）。扩展：槽头加算法 ID + 摘要，Hart 4 在加载时/空闲时算一次 SHA-256（RV32IMC 纯软，无 Zk 扩展，`platform.md:135`）。
- **为何没人做**：CRC 对"意外损坏"够用；没人承担软哈希成本。
- **关键假设**：纯 32-bit ALU 实现 ≈ **8–14 cycles/byte**（待实测）→ 32 KiB 槽 ≈ 0.3–0.45 M cycles ≈ **0.4–0.6 ms@800 MHz**，只在 load 时做可接受。
- **预算**：一次性 0.5 ms + 32 B 摘要存储；常温态每 60 s 复算一次（<1% Hart4）。
- **最小验证**：宿主单测先对齐 known-answer（SHA-256 空串/abc），再在 Hart 4 上对 32 KiB 槽算一次，用 `mcycle` 记 cycles（`CN/npu_dbg.c:200-213` 已有 CSR 读口）。
- **退路**：保留 CRC + host 侧签名（现状）。
- **ICE**：I3 C3 E3 → **P1**。

### B5 · 统一时基与单调时间戳（修 u32 回绕） **[直]**
- **机制**：`tlm_rec.ts_cycle` 是 u32 `mcycle`（`CN/npu_tlm.h:46-51`）——800 MHz 下 **5.37 s 回绕一次**，无法跨记录对齐。扩展：Timer2 做 1 kHz epoch（`timer_tod_sec/usec` 机制已有，`CN/npu_timer.c:60-65`），记录里改成 `{epoch:u16, cycle:u32}` 或 64-bit ns；再用一次 mailbox 往返把 NPU 时基与 host `ktime` 对齐（漂移 <1 ms/min 就够做单向排队时延）。
- **为何没人做**：遥测只被当作"计数直方图"，没人做跨端关联。
- **关键假设**：Timer2 的 reload 精度（`cpu_clock_div4()` 派生，`CN/npu_timer.c:94-99`）足够做 1 ms 节拍；PTP 级硬件时戳**不存在**（描述符里无 TS 字段，源码无 tsf 解析）。
- **预算**：每记录 +2 cycles（读 epoch）；DRAM 8 B/记录。
- **最小验证**：连读两次 `TLM_RING` 的 ts_cycle，间隔 6 s 观察回绕；再与 host `ktime_get_ns()` 做 60 s 漂移测量。
- **退路**：保留 raw cycles，host 侧做回绕展开。
- **ICE**：I3 C4 E3 → **P1**。

### B6 · 关键 Hart 的 NPU 自主重启（不惊动 ARM 的整簇 reload） **[直]（可行性【待实测】）**
- **机制**：W3 目前对关键 Hart（1/2/3/5/7）只能报 `NONBYPASSABLE` → 升级到 host WDT 整簇 reload（`SP:365-368`）。扩展：Hart 0 判定关键 Hart 卡死且"不持锁、不在 ISR"后，尝试**只重启该 Hart**：写 `CR_CORE_BOOT_BASE(h)=0x84000000`，再按位触发 `CR_CORE_BOOT_CONFIG/TRIGGER`（寄存器组见 `CN/npu_regs.h:13-17`；host 侧当前是 `CONFIG=0xff`+`TRIGGER=1` 整簇启动，`KD:556-565`）。
- **为何没人做**：启动权在 host；单 Hart 复位位定义未知，而写错 SCU 会整簇复位（`NPU_SCU_RSTCTRL1=0x10001788` 的一次性脉冲，`CN/npu_main.c:692-694`）。
- **关键假设**：`CR_CORE_BOOT_CONFIG` 的 8 bit 是**每 Hart 使能**且可重复触发；SCU 存在每 Hart 复位位（**当前常量 `0x10001788` 的位含义【待实测】**）。
- **预算**：几次 MMIO 写 + 1 ms 级恢复；Hart 0 每 50 ms 巡检里跑。
- **最小验证**（RAM-only，P0）：先读 `0x1EC06000..0x1EC06060` 与 `0x1EC11000..0x1EC11800` 全量快照（NDBG_CMD_COPY 到 `ndbg->buf`），再在**故意 stall 的 Hart 6**（MIB14 mode1）上试写 `BOOT_BASE(6)`/触发位，观察 `NPU_CSR_PC(6)` 是否恢复非零。失败也无害：Hart 6 是唯一 BYPASS 白名单成员（`SP:366`）。
- **退路**：现状 W3 → 992-37 整簇 reload（已验证路径，`KD:600+`）。
- **ICE**：I5 C2 E2 → **P1**。

### B7 · PLIC 192 源发现扫描（176 条未插线通道） **[直]**
- **机制**：`plic_init` 把 192 源全部 `disable`、优先级 16（95 号 17），未注册的落 `default_isr`（`CN/npu_plic.c:98-117,15-19`）——说明设计上"预期有未知源"，但**从未枚举**。扩展：以 Hart 4 为探针，逐 word 使能并在**阈值高于全部优先级**的条件下读 pending 位（标准 PLIC 的 pending 在 `base+0x1000`，本 IP 是否实现**【待实测】**，`CN/npu_plic.c` 只定义了 priority/enable/mask/threshold/claim）。
- **为何没人做**：没数据手册；且一次性使能全部源会中断风暴（所以先前没人碰）。
- **关键假设**：pending 寄存器存在且与 enable 独立；阈值门控能挡住所有中断。
- **预算**：6 次 MMIO 写 + 6 次读 ≈ 500 cycles/轮；零风险（无 ISR 进入）。
- **最小验证**：`sys memwl` 设 Hart4 阈值=31（`0x0C200000`）→ 使能字 0..5 全 1（`0x0C002000+4w`）→ 读 `0x0C001000+4w`；再对每个置位源单独清阈值观察是否真中断。**先做只读探测**（不改 enable），若 pending 一直为 0 则说明该 IP 未实现 pending，改用"单源使能 + default_isr 打印"。
- **退路**：维持现状 16 源注册集。
- **ICE**：I4 C4 E4 → **P0**。

### B8 · 命令面加固：写窗口白名单 + 调试写口开关 **[直]**
- **机制**：NDBG 命令集允许 host **任意 32-bit 地址读/写**（`NDBG_CMD_WRITE` 只检查 4 字节对齐，`CN/npu_dbg.c:293-299`）；boot UART 控制台有 `rd/wt` 任意读写（`platform.md:181-192`）；mailbox 直接把 host 给的 `base_ptr` 交给 handler（`CN/npu_mbox.c:52-79`）。扩展：①写操作加窗口白名单（仅 SRAM/DRAM 共享窗，禁 `0x1EC00000` 段）；②`NDBG_CMD_WRITE` 在发布版用编译宏关闭；③所有 handler 入口统一校验 magic+长度+generation（BUG-03 只修了隧道子集，`SP:378`）。
- **为何没人做**：NDBG 是"现场救援"工具，默认信任 root。
- **关键假设**：现有工具链（`sys memrl/memwl`）需要写口做救援——所以保留"授权位 + 一次性令牌"，不是简单去掉。
- **预算**：每命令 +1 次比较（≈5 cycles），只影响控制面。
- **最小验证**：源码级门禁 + host 单测（把 `ndbg_cmd` 抽成可测函数）；实测：尝试 `NDBG_CMD_WRITE` 到 `0x1EC0C000`（mailbox 块）应被拒并置 `status=EARG`。
- **退路**：仅加窗口白名单，保留 SRAM/DRAM 写。
- **ICE**：I3 C3 E3 → **P1**。

## 4. C 类：非网络通用计算与交叉组合（C1–C6）

### C1 · Bloom 前置过滤（省掉 FastTable 的 DRAM 未命中遍历） **[直]**
- **机制**：FastTable 槽在 DRAM（`FT_SLAB_BASE=0x441A7400`，16 KiB，`CN/npu_fasttab.h:18-22`），未命中要按桶走**非缓存 DRAM**（73–95 cycles/word，`platform.md:120`）。在空闲 Buffer SRAM 建 m=8 Mbit、k=4 的 Bloom（10 M 项 1% FP 量级），命中才进 DRAM 桶。
- **为何没人做**：16 KiB 表本身很小，作者优先保证确定性而非平均延迟。
- **关键假设**：Bloom 假阳性可回落到现有 lookup（只是多一次），不会改变语义。
- **预算**：k=4 两次哈希（乘法混合 ≈ 30 cycles）+ 4 次 SRAM 读（40）≈ **70 cycles**，对比一次未命中 DRAM 探测 ≈ 300–500 cycles。
- **最小验证**：宿主单测（`FT_HOST_TEST`）回放 10 万条真实五元组，比较"有/无 Bloom"的 cycles（`mcycle` 包裹 `ft_lookup`）。
- **退路**：把 16 KiB 表扩到 48 KiB（KITE 有 100 KiB 空闲），用 8-way 降冲突。
- **ICE**：I3 C4 E3 → **P1**。

### C2 · BMGR 当作通用无锁对象池（替代软件池 + mutex 12/13） **[直]/[硅]**
- **机制**：BMGR 是硬件 bufid 分配器，带 init/status/中断（`CN/npu_regs.h:183-189`、`CN/npu_tdma.c:192-210`，PLIC 33），KITE 只把它用于 WiFi RX id。扩展：把 2 KiB 级对象（分片页、重传副本、采样页）也交给 BMGR 分配，天然免锁（省掉 mutex 12/13 与软件 free-list）。
- **为何没人做/关键假设**：BMGR 的 id 空间在作者认知里与"2 KiB tx 缓冲"绑定，而 A2 类新对象还不存在；假设对象 id↔地址映射可自定义（`BMGR_BUF_ID_BASE`，`CN/npu_tdma.c:194`）——需确认 id 数量与 buffer 步长的绑定。
- **预算/最小验证**：alloc/free 各 1 次 MMIO ≈ 40 cycles，与一次 mutex 拿/放（40+40）相当，但**消除跨 Hart 争用**；先只读探测 `0x1EC08804..0x1EC0882C` 在 KITE 运行时的值，再用一个测试 Hart 反复 alloc/free 校验地址唯一性，顺手读 `0x1EC0B800+0x14` 确认 AN7581 是否真无 BME（P0 报告寄存器表未出现该区）。
- **退路**：软件池 + 每 Hart 独立池（无锁）。
- **ICE**：I3 C2 E2 → **P2**。

### C3 · 采样 pcap 环（DRAM 尾部 364 KiB + DMA_COPY ch3） **[直]**
- **机制**：遥测只有 16 B 记录、无载荷（`CN/npu_tlm.h:46-51`）。用 `0x841A5000..0x84200000` 建 3.5 k 条 ×104 B 的环：`{ts, wcid, len, drop_reason, first 96 B}`，采样 1/N；拷贝走 `DMA_COPY_CTRL(ch)`（ch3 已在用，`CN/npu_hostadpt.c:173-190`，反向 SRAM→DRAM 需验证）。
- **为何没人做**：DRAM 尾部在 master-spec 里被标成 guard（`SP:154`）；没人愿意为"抓包"花 DRAM。
- **关键假设**：`DMA_COPY` 支持 SRAM→DRAM 方向（现有用例是 host 环→SRAM，`CN/npu_hostadpt.c:83`），且能被 Hart 侧轮询完成位。
- **预算**：每采样帧 1 次 kick（40 cycles）+ DMA 搬运（不占 CPU）；1/1000 采样率下开销可忽略。
- **最小验证**：Hart 4 触发一次 SRAM→DRAM 拷贝，host 用 `sys memory 0x1E906800`（SRAM）对比 `sys` 读 DRAM 是否可行（`sys` 只覆盖 ≤0x3FFFFFFF，`CN/docs/debug.md:22-27`）→ 若不可读，改由 NPU 回读并写进 `ndbg->buf`。
- **退路**：只保计数+直方图（现状）。
- **ICE**：I3 C4 E3 → **P1**。

### C4 · `mhpmcounter3/4` 事件编程（把 cache miss 变成可测量） **[直]**
- **机制**：平台文档实测 `mhpmcounter3/4` 会随 `mhpmevent=0` 计数，且 `0x7C1` 读出 `0x20E`（`platform.md:136-138`）——说明 HPM 块存在但事件语义未定。编程 `mhpmevent3/4` 试 1..31 号事件，用"必然 D-cache miss"的 4 KiB 步进指针追逐作标定，找出"miss/branch/load-use"事件号。
- **为何没人做**：所有剖析都用 `mcycle/minstret`（`CN/npu_dbg.c:200-213`），HPM 从未被写。
- **关键假设**：`mhpmevent` 可写且非零值不 trap（`platform.md:135-141` 只证明 Zba/Zbb/Zicond 等 trap，未测 HPM 写）。
- **预算**：2 CSR 写 + 2 读/轮；标定循环 10 k 次 × 50 cycles ≈ 0.5 M cycles。
- **最小验证**：Hart 4 上 for id in 1..31：写 `mhpmevent3=id`、清零 `mhpmcounter3`、跑固定 stride 循环、读差值，结果表打到 UART（或写 NDBG）。判据：与 `mcycle` 同步线性增长者即"周期类"事件；随 miss 计数者即所需事件。
- **退路**：继续用 `mcycle` 估算（现状）。
- **ICE**：I4 C3 E4 → **P0**。

### C5 · 轻量健康预测（固定阈值 → 16 特征小模型） **[直]**
- **机制**：W3 用固定阈值判定（`W3_P1_MIN_INFLIGHT=4`、`TX_STALL_TICKS=4`、`BA_STALL_TICKS=10`，`CN/npu_w3.h:147-150`）。遥测有 16 lane × 24 drop slot + 16 桶直方图 + 水位（`CN/npu_tlm.h:54-66`）。用 16 维特征（sent-done 差、BA 窗口停滞、水位、drop 原因、TX 完成间隔）跑一个 16→8→1 的 MLP（≈200 MAC ≈ **200–400 cycles**）每 100 ms 评估，输出风险分给 W3 做**提前**限流。
- **为何没人做**：检测器够用；训练数据要长期 soak 才有。注意 LibrANPU v2 已有"health **报告**"（故障/停滞/命令超时，`LN/driver/health.c:1-4`），本项是**预测**，不是重复实现。
- **关键假设**：特征与故障有可学的先验（需要用 B5 soak 采到的 TLM 轨迹验证 AUC）。
- **预算**：400 cycles/100 ms ≈ 4 k cycles/s；权重 2 KiB（放 §1.2 的 1.34 MiB 区）。
- **最小验证**：离线——用现有 bench（`tools/npu-re/bench_b1_b7.py` 归 BENCH 所有）采 24 h B5 轨迹，host 侧训练，回放比较"模型 vs 固定阈值"的误报率；通过再上机。
- **退路**：纯阈值（现状）+ 模型只做报表。
- **ICE**：I3 C2 E3 → **P2**。

### C6 · 按帧 rate/airtime 的公平调度（ABI v2 已声明、v1 未实现） **[直]**
- **机制/为何没人做**：txdone 报告解析只取 15-bit token id（`CN/npu_wifi_eagle_dp.c:1797-1831`），其余字段全丢；而 ABI v2 明确声明 `WLAN_F_TXFREE_RATE / TXFREE_AIRTIME / SCHED_DELAY / SCHED_FQ / STA_STATS`（`LN/include/linux/soc/airoha/libranpu_abi.h:161-170`）——**声明在先、实现为零**。扩展：从 token 报告解出每条 MSDU 的 rate/airtime，按 wcid 记 airtime debt，用 type 41 的 `sent/done`（`SP:75`）或 PPE 队列水位（A3）做公平；v1 只关心"token 回没回"，`npu_sta_q` 也只数帧（`CN/npu_sta_q.c:17-23`）。
- **关键假设**：报告确实含 rate/airtime 位（**字段布局【待实测】**，需要 1000 条报告与 mt76 侧 `txfree` 统计对账）。
- **预算**：每报告 ≈ 40–60 cycles（1 次 uncached 读 73–95 + 位域拆包，或按 64 B 行失效后 16 词/行）；SRAM 1024×8 B = 8 KiB。
- **最小验证**：dump 1000 条 token 报告原始字（NDBG COPY → `ndbg->buf`），在 2 STA 非对称负载下与 host `iw` 的 per-STA rate 对账。
- **退路**：帧数公平（现状）。
- **ICE**：I4 C3 E2 → **P1**。

## 5. 被忽略的硬件组合拳（能证的说能证，不能证的标【推测】）

1. **4-Patch + Host Adaptor + IDLE Hart → "不经过 ARM 的自源帧/复制帧"**：已被 TR-471 证明可行（`CN/npu_tr471.c:699-722`），可推广到生产控制帧（A1）与双频复制（A7）。**注意硬约束：4-Patch 只能写常量（无读改写，`CN/npu_bridge.c:192-195`），所以 TTL 递减 / 增量校验和这类"读然后改"永远做不到**，只能靠"预计算 (TTL, csum) 成对常量表"这一条【推测】路线。
2. **Mailbox 批量 + 事件聚合 → 消除"每命令一次 CPU 唤醒"**：FastTable 的 DRAM 命令块 + seq doorbell 已经把"一次 doorbell 一批命令"跑通（`CN/npu_fasttab.h:18-27,190-202`）；Q8 事件目前是"逐事件 + 忙等 30 ms"（`CN/npu_mbox.c:192-218`）。把两者合起来：**命令按批、事件按 tick 聚合**，理论可把控制面 CPU 唤醒从 O(命令) 降到 O(批)+O(tick)（B3）。风险点是 DMA 一致性（已有回归先例）。
3. **Debug CSR + 定时器 + 看门狗 → 无 CPU 参与的自治恢复**：**已做到的**是"Hart 0 心跳巡检 + Hart 6 BYPASS"（`CN/npu_w3.h`、`SP:361-368`）；**没做到的**是"关键 Hart 的单核重启"（B6）与"锁级归因"（B2）。三者叠加后，NPU 才有可能在**不触发 host 整簇 reload**的情况下自愈；目前证据只支持"Hart 6 可自愈"，关键 Hart 仍是【推测/待实测】。
4. **PCIe Inbound 窗 → WiFi 固件与 NPU 直接共享状态**：窗是 base/end 的 SRAM 片（`CN/npu_wifi_eagle.c:1118-1165`），两波段时 PCIE2 空闲。理论上可把"STA 状态页/队列水位页"挂到该窗，让 **MT7996 侧固件直接读 NPU 写的状态**，绕开 host 驱动。但：①窗口能否覆盖非环区未验证；②芯片固件是否愿意读该页需要 mt76/MT7996 侧配合（**跨厂商固件无证据**）→ **【推测】**，优先级 P2，仅做能力探测（写 PCIE2 base/end 指向一个哨兵页，观察芯片是否 DMA 读该页——用读命中计数器的变化判断）。

## 6. ICE 总表（Impact / Confidence / Ease，各 1-5）

| 编号 | 新点 | I | C | E | 阶段 | 归属 |
|---|---|---:|---:|---:|---|---|
| A1 | 生产流量 NPU 自源帧（Ch6+模板段） | 4 | 3 | 3 | P1 | 直/协 |
| A2 | eMLSR 帧级重传缓冲 | 3 | 2 | 2 | P2 | 直 |
| A3 | WiFi TX 队列水位闭环 | 3 | 3 | 3 | P1 | 直 |
| A4 | QUIC/五元组流状态表 | 3 | 3 | 2 | P1 | 直 |
| A5 | 多流并发分片重组 | 3 | 3 | 3 | P1 | 直 |
| A6 | TDMA FC 运行期无损背压 | 3 | 2 | 2 | P2 | 直/协 |
| A7 | 双频组播零拷贝复制 | 2 | 3 | 4 | P2 | 推测 |
| B1 | 连续全 Hart PC 采样 | 4 | 4 | 4 | **P0** | 直 |
| B2 | 互斥锁持有看门狗 | 4 | 3 | 3 | **P0/P1** | 直 |
| B3 | Mailbox 批量 + 事件聚合 | 4 | 3 | 3 | P1 | 直/协 |
| B4 | 槽强校验（CRC→摘要） | 3 | 3 | 3 | P1 | 直 |
| B5 | 统一时基/单调时间戳 | 3 | 4 | 3 | P1 | 直 |
| B6 | 关键 Hart 的 NPU 自主重启 | 5 | 2 | 2 | P1 | 直（待实测） |
| B7 | PLIC 192 源发现扫描 | 4 | 4 | 4 | **P0** | 直 |
| B8 | 命令面写窗口加固 | 3 | 3 | 3 | P1 | 直 |
| C1 | Bloom 前置过滤 | 3 | 4 | 3 | P1 | 直 |
| C2 | BMGR 通用对象池 | 3 | 2 | 2 | P2 | 直/硅 |
| C3 | 采样 pcap 环（DRAM 尾） | 3 | 4 | 3 | P1 | 直 |
| C4 | mhpmcounter 事件编程 | 4 | 3 | 4 | **P0** | 直 |
| C5 | 轻量健康预测 | 3 | 2 | 3 | P2 | 直 |
| C6 | rate/airtime 公平调度 | 4 | 3 | 2 | P1 | 直 |

「不做」候选：A7（收益小、纯推测）、C2（BMGR 语义未证）、C5（缺数据）。**没有一项属于"必须改硅片"**；`[硅]` 只出现在 C2 的 BME 存在性分支。

## 7. Top 8（按"信息增益 × 代价"排序）与三个立刻可做的实验

**Top 8**
1. **B1 连续全 Hart PC 采样**（I4C4E4）：把已有采样器从"自采样单目标"改成 Timer2 驱动的 8 Hart 常驻剖析——后续优化都靠它定向。
2. **B7 PLIC 192 源扫描**（I4C4E4）：176 条未插线硬件事件通道，一次只读扫描即产出地图。
3. **C4 mhpmcounter 事件编程**（I4C3E4）：把 cache miss/branch 从不变量变成实测量，直接指导 `.text.hot` 与布局。
4. **A1 NPU 自源帧**（I4C3E3）：TR-471 已证机制，推广到生产控制帧即可去掉一类 ARM 介入。
5. **B3 Mailbox 批量 + 事件聚合**（I4C3E3）：控制面 CPU 唤醒从 O(命令) 降到 O(批)+O(tick)，FastTable 已给出可复用范式。
6. **B6 关键 Hart 自主重启**（I5C2E2）：唯一能把"WAN/Wi-Fi 雪崩"从整簇 reload 降级为单核重启的路径，风险可控（先在 Hart 6 试）。
7. **A4 QUIC/五元组流状态**（I3C3E2）：把 100 KiB 空闲 SRAM 变成流可见性，DCID 无需解密。
8. **A3 队列水位闭环**（I3C3E3）：把已在读的 PPE 队列长度从"诊断"变"控制"，与 L4S/DualPI2 天然衔接。

**三个最值得立刻做的最小验证实验（全部 RAM-only、可回滚、不写 Flash）**

- **E1 · DRAM 2 MiB 越界写读回环（决定权重区能否上数 MiB）**
  1. U-Boot `tftpboot` RAM-only 启动（HL-02），host `dmesg -n 1`；确认 NDBG magic（`sys memrl 1e906800` = `4e444247`，`CN/docs/debug.md:59-71`）。
  2. 把空闲 Hart 4 设为命令执行者：`sys memwl 1e906848 4`（`cmd_hart`）。
  3. `sys memwl 1e906850 84200000`（arg0）→ `sys memwl 1e906854 5a5aa5a5`（arg1）→ `sys memwl 1e90684c 3`（`NDBG_CMD_WRITE`）→ `sys memrl 1e90685c`（ret0）确认回读。
  4. 再用 `NDBG_CMD_READ`（cmd=2）依次读 `0x84200000 / 0x849FFFFF / 0x44200000 / 0x841A4000`；每步后 `sys memrl 1e90684c` 确认 `cmd` 归零，并读 `0x1E906898`（hart4 `trap_cnt`）与 `+0x1C..0x24`（`mcause/mepc/mtval`）。
  5. 判据：回读一致且 `trap_cnt` 不变 ⇒ 该区是独立可读写内存（数据面可用）；`trap_cnt` 增加且 `mcause∈{5,7}` ⇒ 未解码（2 MiB 即硬件界）；回读等于 `0x84000000` 区某值 ⇒ 别名。**顺带校验 `0x841A4000` 的 `TR71` magic 未被踩**。
  6. 风险与回滚：失败最坏是 Hart 4 取指/访存 trap（trap 处理器会记录并跳过该指令，`CN/npu_main.c:551-565`）；若整条 NPU 总线挂死，host 992-37 会整簇 reload。断电重启即回原厂固件。

- **E2 · PLIC 192 源 pending 扫描（先只读）**
  1. `sys memrl 0c200000` 不可用（`sys` 只覆盖 ≥0x1C000000，`CN/docs/debug.md:22-27`）→ 全部走 NDBG：`NDBG_CMD_READ` 逐个读 `0x0C000004+4*src`（优先级）与 `0x0C001000+4*w`（pending，若实现）。
  2. 先不改 enable，只读 pending 6 个 word（`0x0C001000..0x0C001014`）；若全 0，再只在一个 **空闲源**（如 100 号）上 `enable` 并注册 `default_isr`，观察 UART 是否出现 `implement code to clear intrSrc:100` 打印。
  3. 判据：pending 位被硬件拉起 = 该源确有外设事件但无人服务；连续 100 ms 不变的多为电平常高（需清状态）。
  4. 回滚：`plic_disable(src)` 或直接重启；不触碰已注册的 16 个源。

- **E3 · `mhpmevent` 事件标定（Hart 4）**
  1. Hart 4 上写 `mhpmevent3=id`（id 从 1 到 31），清零 `mhpmcounter3`，跑固定 10 k 次 4 KiB 步进指针追逐（必 miss），读 counter 差值；同时读 `mcycle` 做分母。
  2. 判据：`Δcounter/Δcycle` 与 miss 次数成正比的 id 即 D-cache miss 事件；恒等于 cycle 的 id 是"周期"事件；恒 0 = 未实现。
  3. 结果写入 `ndbg->buf` 或 UART；回滚：清 `mhpmevent3/4=0`，仅 Hart 4 受影响（IDLE Hart，不影响数据面）。

## 8. 证据索引与待实测清单

**源码/白皮书索引**（本文引用过的关键位置）：`CN/npu_regs.h:64-68,110-137,171-194,256-350`；`CN/npu_main.c:85-90,235-474,481-521,551-565,687-724`；`CN/npu_sram.c:49-77,240-277`；`CN/npu_bridge.c:16-38,99-132,192-207`；`CN/npu_hostadpt.c:24-52,173-297`；`CN/npu_mbox.c:30-100,160-218`；`CN/npu_dbg.c:44-101,200-272,275-360`；`CN/npu_plic.c:15-19,98-137`；`CN/npu_timer.c:15-110,183-202`；`CN/npu_tunnel_ext.h:15-125`；`CN/npu_tunnel.c:83-99,140-180`；`CN/npu_fasttab.h:18-57,189-243`；`CN/npu_op.c:29-37,377,538,946-960`；`CN/npu_l4s.c:54-57,107-112`；`CN/npu_tlm.h:46-66`；`CN/npu_w3.h:72-160,182-228`；`CN/npu_config.h:71,80,146-190`；`CN/docs/platform.md:12-39,68-77,110-125,127-141,158-161,181-192`；`CN/docs/wifi-eagle.md:126-133`；`SP:150-156,266-299,346-368,378`；`KD:33,470-478,552-565,1391-1396`；`DTS/an7581.dtsi:38-64`；`DTS/an7581-npu-wlan.dtsi:12-25`；`LN/include/linux/soc/airoha/libranpu_abi.h:147-170`；`LN/driver/health.c:1-4`；`P0` 报告 §1/§2。

**外部可核查链接**：[Airoha AN7581 产品页（8 核 RISC-V NPU Xessor）](https://www.airoha.com/products/p/aTdjJcGJhHiki09a)；[OpenWrt 论坛 ClankerNPU 线程（"仅 Wi-Fi 流量走 NPU，LAN 直接走 PPE"、"7581 缺 SRAM 放不下 QLIMIT"）](https://forum.openwrt.org/t/clankered-airoha-npu-firmware/253870)；[EN7581+MT7996 mailbox DMA 方向回归（批量命令必须做 cache 维护）](https://ci.syzbot.org/series/48099793-39d1-4a39-a192-e5bc1e00362a/all_patches)。

**待实测（按优先级）**
1. `0x84200000..0x849FFFFF` 数据面可读写性（§1.2 / E1）；`≥0x84200000` 的**取指**是否可行（AOT 槽能否搬出 2 MiB）。
2. PLIC pending 寄存器是否存在（E2）；176 个未注册源里哪些真会拉起；`mhpmevent3/4` 可写性与事件号（E3）。
3. Host Adaptor 环 2-7 / TDMA 环 2-7 的**存在性**与语义（A3/C6 前置）；`TDMA_FC_CFG*` 位语义（A6）；txdone 报告是否含 rate/airtime（C6）。
4. `CR_CORE_BOOT_CONFIG/TRIGGER` 是否按 Hart 位可控、SCU 是否有单 Hart 复位位（B6）；`HW_MUTEX_STATUS` 跨 Hart 读的 `held/owner` 语义（B2）。
5. PCIe2 窗在 2 波段构建下是否真的空闲、能否指向非环区（§5-4）。
6. Data SRAM `0x3E908000` 别名事实的独立复核（用 `HAS_W3_SELFHEAL=0` 的 RAM-only 测试构建，把 W3 窗口腾出来后写读对比，避免踩活数据）。
