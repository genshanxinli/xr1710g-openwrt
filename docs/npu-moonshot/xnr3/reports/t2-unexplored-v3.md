# T2 · XR1710G NPU 未开发/未发现能力再盘点与可行性（v3）

> 任务范围：在 v2 的 21 点（r2 A1–A7/B1–B8/C1–C6）、r2b 的 N1–N6/O1–O4、r3 的“CPU 深睡”讨论之外，重新提出 30+ 原始候选并收敛为 12–15 个有依据的新点/显著推进点。  
> 硬条件：XR1710G / AN7581，4×Cortex-A53@1.35 GHz，2 GB DRAM，8×RV32IMAC@约 800 MHz（实机待复核），无 MMU/FPU/NEON/加密指令，EAGLE=1（Hart0–7 分工），Buffer SRAM 实占 487,008 B/491,520 B（余 4,512 B），Data SRAM 仅低 32 KiB 且已满，NPU 直寻址低 1 GiB 窗，2 MiB 固件窗 + DTS 10 MiB `npu_binary`（>2 MiB 待实测）。  
> 证据前缀：`CN` = `.npu-moonshot-tmp/ClankerNPU/`；`KD` = `.npu-moonshot-tmp/airoha_npu.c.new`；`K7.4` = `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/`；`DTS` = `target/linux/airoha/dts/`；`W3R` = `.npu-moonshot-tmp/wave3-research/`；`V2` = `docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md`；`R2`/`R2b` = v2 的 r2/r2b 报告。  
> 等级：**【已核实】**=本地源码/日志直接支持；**【强推算】**=由已核实寄存器/代码与成本模型推出；**【待实测】**=需 HIL/只读探测；**【推测】**=无直接证据。  
> 一致性：v3-ai-prune 已删除全部运行时 AI/云端 AI 条目；本报告不提出任何 AI/模型运行时方案，也不复用 Hart6 AI 预算。文中的“AI 边界”仅用于证伪。
> **主方案审校补记（2026-12-16）**：本报告 §4.2 把 EIP-93 dmesg `PE(0xfe007:0x41710041)` 的第二字段误当 `OPTION_1`，据此称“AES/SHA 位为 0、只登记 TDES/DES+MD5”。实际第一字段 `OPTION_1=0xfe007` 才是 `algo_flags`（AES/3DES/AES_KEY128/192/256/MD5/SHA1/224/256 均置位）；EIP-93 运行支持 AES/SHA/HMAC/authenc，但仍无 GCM/CCM/ChaCha/SHA-512、无 tlsdev/kTLS、无 XFRM packet offload，且 skcipher 短包 fallback 实际恒取 512B。以主方案附录 A #9/§1.5 为准。

---

## 0. 结论摘要（先给 lead 的 10 条）

1. **v3 真正的新空间不在“让 NPU 扛 LAN 数据面”，而在三块**：① **PPE/Frame Engine 的管理面与表项控制**（FOE 装表/老化/哈希/混淆保护）；② **NPU 现有慢路径的可编程化**（AOT 数据面接入、4-Patch 软件在环改写、控制面反射器）；③ **平台级可观测/自愈/资源隔离**（黑匣子、PMP、定时器硬截止、桥缓冲配额、中断/轮询自适应）。
2. **本轮 44 个原始候选 → 14 个 Top**；其中 **10 个为 v2 未提的新点**（T2/T3/T5/T6/T7/T8/T9/T10/T12/T14），**4 个为对 v2 待验证项的显著推进**（T1/T4/T11/T13，分别推进“NPU 写 FOE”“自源帧”“SOE 只读探测”“N2 批式导出”）。
3. **T1（NPU 自主新流安装 / FOE flow-master）不是已实现能力**：NPU 目前只是在 HWNAT mailbox 里按 host 给的 80 B 表项拷贝到 PPE 窗口（`CN/npu_ppe.c:844-1000`）；key 解析、哈希/桶选择、冲突、老化、conntrack/nft 对账仍在 ARM/host。真正的 flow-master 需要 host 让出“流所有权切片 + entry 格式/哈希规范 + 对账协议”，并且只能在 **NPU 实际看得到的流量**（WiFi/隧道/被 host 绑定到 Bridge 的流）上做。PPE 当前对“表满后未命中包不再上送 CPU”的行为（`CN/npu_ppe.c:494-497`）意味着**无老化/无租约的装表是危险功能**。
4. **EIP93/kTLS/SOE/TRNG 的“CPU 零消耗加密数据面”组合不成立**（详见 §4）：① EIP93 只是 Linux crypto API 驱动，无 `tlsdev_ops`/`NETIF_F_HW_ESP`，kTLS 走 `crypto_aead`（GCM/CCM/ChaCha），EIP93 没有这些算法；② 当前树 XR1710G 的 EIP93 已 `status="okay"` 且实机 probe，但驱动按其寄存器值 `PE_OPTION_1=0x41710041` 解码，`AES/SHA-1/SHA-256` 位为 0，只登记 TDES/DES+MD5/authenc（按当前驱动宏）；③ 请求 ≤512 B 有软件 fallback 路径（`eip93-cipher.c:203-215`）；④ `CONFIG_INET_ESP_OFFLOAD` 未开、EIP93 不是 XFRM packet offload 引擎；⑤ SOE 在当前树只有 RFC/分支（`phase5b-soe-ipsec`），不属 NPU，且现网树 0 个 993-* 补丁；⑥ NPU 没有 TRNG/加密单元，只有“可能可读 SoC 外设寄存器”的待探测问题。真正接近 CPU 零加密数据面的只有 **ARM/PPE 侧 SOE ESP（且仅 IPoE 等窄场景）**，与本报告的 NPU 新点分开记账。
5. **仍值得推进的“头+NPE”组合**：NPU 可以做 **纯头部/时序/策略/遥测**，SOE/PPE 做 ESP/转发；NPU 只应在被明确绑定到 Bridge/TDMA 的流上做 4-Patch 与软件校验和（T2/T4），不得宣称接管 LAN 直通流。
6. **修正 v2 的一条口径**：v2 “4-Patch 只能写常量，TTL 递减/增量校验和不可行”在**硬件单独工作**时正确，但 NPU 固件本身能读包头并计算常量——现有 IPv4 分片与 L4S ECN 路径就是这样产生 PATCH 值的（`CN/npu_tunnel.c:58,275-307`；`CN/npu_l4s.c:155-190,251`）。因此对“经过 NPU 的异常/策略流”，软件在环的 TTL/校验和/端口改写是可行的（T2），只是 200–600 cycles/pkt 成本且不能用于 64 B 线速。
7. **最有信息增益、几乎零风险的三件事**：① **T11 外设端口普查**（只读探测 SOE 0x1FBFA000 / EIP93 0x1FB70000 / TRNG 0x1FAA1000 等是否在 NPU 总线上）；② **T1 的证据包**（只读/离线 dump host 装表的 80 B 表项并测试控制面流是否能被 PPE 绑到 NPU 通道）；③ **T8 PMP 能力探测**（读 pmpcfg/pmpaddr，判断能否给 AOT 做硬件沙箱）。
8. **外部情报冲突必须先核实**（详见 §5）：2 GB 板的 **16 MiB coherent pool `0xbf000000–0xbfffffff`** 与 v2b N6 建议的 `npu_page 64 MiB @0xbc000000–0xc0000000` **直接重叠 16 MiB**；W1700K 的 1200 MHz 与本地 PLL 读出的 800 MHz 冲突；MemTotal 1866 vs 1821.8 MiB；ClankerNPU 作者“AN7581 QLIMIT 放不下 SRAM”与本地树 `HAS_AQM_STA_7581` 的 **type41 0x6000 紧凑表**冲突（本地实占 487,008 B 只剩 4,512 B）。在任何内存预留/大表方案前，先核对现场 `/proc/iomem`、`/proc/device-tree/reserved-memory`、`dmesg` 与 `/proc/meminfo`。
9. **Top 8 建议**：T1（FOE flow-master，仅研究）、T2（软件在环 4-Patch）、T3（AOT 数据面接入 + 特权提交代理）、T11（外设端口普查/SOE 可见性）、T6（黑匣子快照）、T5（Bridge 全局缓冲配额）、T8（PMP 沙箱）、T4（无状态控制面反射器，先证明可绑定到 NPU）。
10. **明确的失败判据**：若 (a) PPE 不能把未绑定控制帧/首包导向 NPU 通道，则 T4 与 T1 的“新流接管”都要缩回“host 预绑定的窄场景”；(b) 实测 PLL 为 800 MHz 而非 1200 MHz，则所有周期预算按 1.0×/保守 0.8×重算；(c) 0xbf000000 coherent pool 确实存在，则 N6 必须改址或改为 48 MiB 上限，且不得再新增“低窗顶部”预留。

---

## 1. 方法与边界（何为“新”）

1. **不重复 v2**：R2 的 A/B/C 共 21 点与 r2b 的 N/O 点已在 v2 §5 收敛；本文凡涉及 v2 点只做“显著推进”，并在每条 Top 标注关系。A3 队列水位、B1 PC 采样、B7 PLIC 扫描、C4 HPM 计数、C6 airtime、N1/N2/N3/N6 等不再作为新点复述。
2. **显式排除 AI**：v3-ai-prune 已判 0 项运行时 AI；本报告不把“微型旁路”“本地小模型”“云端网关”列入候选。
3. **三个新增事实面**：① 本地闭源/开源固件对 Frame Engine/PPE/QDMA 的 MMIO 引用 616 处，对 SOE 0 处（`docs/npu-moonshot/phase0-re-diff-report.md:12-22`）——NPU 深度直连 PPE 寄存器，过去只用来初始化，没有“运行时管理面”；② 本地 EAGLE 的 type41 紧凑表与 25 次 SRAM 分配把 SRAM 压到只剩 4,512 B（`CN/npu_sram.c:84,259-261,396-401`、`.npu-moonshot-tmp/live2_npu.txt:4`）；③ EIP93 在 XR1710G 已启用并实机 probe（`DTS/an7581-gemtek_xr1710g-ubi.dts:56-62`、`.npu-moonshot-tmp/live2_dmesg_log.txt:6`）。
4. **成本模型沿用**：ALU 1、taken branch 5、SRAM load 10、MMIO read 40、uncached DRAM 73–95、D-cache hit ≈7/顺序 miss ≈50、GDMA 64 B=280 cycles/1500 B=4760 cycles（`CN/docs/platform.md:110-125,158-161`、`CN/docs/dma.md:68-86`）。所有性能数字标【强推算】/【待实测】。
5. **硬约束再声明**：EAGLE 8 Hart 全忙，新功能只能吃 Hart0/Hart6 弹性余量或接管既有慢路径（Hart5/7 的 AOT/隧道/扩展服务），**不得在 Hart4（RX refill）上做 P0 侵入实验**；任何新表先放 DRAM，**不得再往 4,512 B SRAM 塞表**。

---

## 2. 原始候选池（44 个，含证伪/外部冲突项）

| ID | 原始候选（一句话） | 主要依据 | 归属 | 去向 |
|---|---|---|---|---|
| R01 | NPU 自主新流安装（FOE flow-master）：解析 key→构 80 B 表项→提交/老化/对账 | `CN/npu_ppe.c:844-1000` | 直/协 | **T1** |
| R02 | PPE 未命中流上送 NPU 通道（`PPE0_DFT_CPORT`/filter 实验） | `CN/npu_ppe.c:208-224` | 协/待测 | T1/T12 |
| R03 | FOE 提交窗口/表索引的跨 Hart 仲裁与 host/NPU 表切片 | `CN/npu_ppe.c:844-910`、空闲 HW mutex 1/2 | 直 | T1 |
| R04 | FOE 哈希种子轮换/碰撞洪泛防护 | `CN/npu_ppe.c:42,463-465` | 直/协 | **T12** |
| R05 | PPE 老化/扫描/绑定限速的运行期调节 + pause 安全切换 | `CN/npu_ppe.c:337-349,498-560` | 直/协 | **T12** |
| R06 | 软件在环 4-Patch 改写：TTL/校验和/端口/ICMP 错误 | `CN/npu_tunnel.c:58,275-307`、`CN/npu_l4s.c:155-190` | 直 | **T2** |
| R07 | AOT 接入数据面：Bridge ingress→work ring，新增 PATCH/INSTALL_FOE 动作，特权提交代理 | `CN/npu_op.c:925-1128`、`CN/npu_op_abi.h:146-170` | 直 | **T3** |
| R08 | AOT 槽位/rodata 扩容（利用裁掉 AI Arena 后的 1 MiB 缝隙） | `R2 §1.2`、v3-ai-prune | 直 | 低优先保留 |
| R09 | 无状态控制面反射器：ICMP echo/error、UDP echo，host 预置模板+限速+generation | `CN/npu_tr471.c:694-705` | 直/协 | **T4** |
| R10 | L2/有状态控制面反射器：ARP/ND/LLDP/CFM(Y.1731)/BFD 控制/DHCP/RA/VRRP | PPE 分类能力未证；协议有状态 | 协/推测 | 证伪/降级 |
| R11 | Bridge 共享包缓冲（0x40800）全局水位/每通道配额 | `CN/npu_bridge.c:91,149-170,252` | 直 | **T5** |
| R12 | 复用桥通道调试计数/credit 状态做 per-channel 遥测 | `CN/npu_bridge.c:229-282` | 直 | T5 子项 |
| R13 | TDMA TX ring1 + DRAM 描述符作为第二条 NPU 自有出口队列 | `CN/npu_tdma.c:518-560` | 直/待测 | **T14** |
| R14 | 定时器驱动的 TDMA/WiFi TX 时间门控/整形 | `CN/npu_tdma.c:518-560`、Timer2/3 空闲 | 直/待测 | 合入 T9 评估 |
| R15 | Host Adaptor “零 IDX”发布：描述符 valid 位 + host 轮询 | `CN/npu_hostadpt.c:207-253`、`DMA.md:33-46` | 直/协 | **T13** |
| R16 | 空闲 GDMA 通道（4+）做异步 SRAM→DRAM 批量搬运，去热路径轮询 | `CN/npu_tdma.c:16-34`、`DMA.md:68-86` | 直 | **T13** |
| R17 | Host Adaptor in-ring 复用为 host→NPU 作业环（绕 mailbox 中断） | `CN/npu_hostadpt.c:13-40` | 直/协 | 原始保留/低 |
| R18 | 自适应 host 通知：忙时纯轮询静默、闲时 IRQ（Q8） | `KD:583-596`、`CN/npu_mbox.c` | 直/协 | **T13** |
| R19 | TR-471 常开合成探针（TWAMP/OWAMP-lite、链路 RTT/丢包） | `CN/npu_tr471.c:694-720` | 直/协 | 低优先 |
| R20 | 带内遥测 shim：用 4-Patch 向自建小头写 64-bit 时间戳 | 4×16-bit patch 限制 | 直/推测 | 低优先 |
| R21 | 黑匣子：W3 停滞/trap 时抓 8 Hart 现场+TLM+trace 到 DRAM | `CN/docs/debug.md:59-150`、`CN/npu_w3.h:70-150` | 直 | **T6** |
| R22 | 遥测阈值触发快照/事件（TLM 条件→W3/Q8） | `CN/npu_tlm.h`、`CN/npu_w3.h` | 直 | **T6** |
| R23 | 单 Hart 恢复与 host per-core WDT 协作协议 | `KD:1400-1427`、v2 B6 | 直/待测 | v2 B6 推进（原始保留） |
| R24 | PMP 硬件沙箱隔离 AOT（读 PMP CSR 并试配） | 平台 ISA 探测未覆盖 PMP；`CN/npu_op.c:570-645` | 直 | **T8** |
| R25 | AOT 的硬件中断/DMA 门禁（PMP 或权限位组合） | 同 R24 | 直 | 合入 T8 |
| R26 | 3 个 CPU-local 定时器：硬截止/抢占/微秒级 pacing | `CN/npu_timer.c:183-202`、`CN/npu_regs.h:216-224` | 直 | **T9** |
| R27 | HW mutex NOTIFY(+0x380) 做跨 Hart 门铃/事件 | `CN/npu_regs.h:70-78`（未使用） | 直/待测 | **T10** |
| R28 | PLIC 优先级/阈值策略，压缩 ISR 迟到尾延迟 | `CN/npu_plic.c:98-117` | 直 | 原始保留/低 |
| R29 | 调试计数块 0x1EC0FF00 做硬件事件触发/断点 | `CN/npu_wifi.c:17-34`、`CN/npu_regs.h:255-257` | 直/待测 | 原始保留 |
| R30 | Thread manager/thread-enable 残留控制寄存器普查 | `CN/npu_regs.h:251-253`、`CN/npu_main.c:696-697` | 直/待测 | R31 子项 |
| R31 | 闭源 vs 开源 MMIO 差集普查（找厂商专用寄存器语义） | phase0 234 唯一地址 vs 开源树 | 直 | 原始保留（方法） |
| R32 | 外设端口只读普查：SOE/EIP93/TRNG/PCIe MAC | NPU 已访问 0x1FBF0000/0x1FBE4000/0x1FAA? | 直 | **T11** |
| R33 | A53 idle/WFI 期间 NPU 自治值守 + 异常经 Q8 唤醒 host | `KD:583-596,1400-1427`、Timer0/Q8 | 直/协 | **T7** |
| R34 | SoC TRNG（0x1FAA1000）给 NPU FastTable 密钥轮换 | `DTS/an7581.dtsi:680`、`CONFIG_HW_RANDOM_AIROHA=y` | 待测 | 原始保留/低 |
| R35 | EIP93 作为 crypto API/kTLS 后端 | K7.4 EIP93 驱动、kTLS | 协 | **§4 证伪** |
| R36 | NPU 直接读写 SOE 寄存器/驱动 SOE 环 | `W3R/r08:65-160`、SOE 仅 RFC/分支 | 待测 | T11 只读探测；写操作证伪 |
| R37 | NPU 充当 EIP93 描述符生产者/共享引擎调度 | 需 host 驱动协同；EIP93 单环单中断 | 推测 | 证伪/不做 |
| R38 | 16 MiB coherent pool 与 N6 `npu_page` 冲突/改址 | 外部情报；`DTS/an7581.dtsi:62-69` | 协/待测 | §5 冲突 |
| R39 | 回收 AN7581 type41 紧凑 QLIMIT（24 KiB）换 SRAM | `CN/npu_sram.c:84,259-261,396-401` | 直/协 | §5 冲突/机会 |
| R40 | L2C 256K+256K SRAM 做 NPU scratch | 外部情报；无访问证据 | 推测 | 证伪/待测 |
| R41 | Tunnel Ext 模板扩展新协议（L2TPv3/Geneve/GTP-U） | `CN/npu_tunnel_ext.h:15-160` | 直/协 | 低优先 |
| R42 | TX Done 报告字段提取 per-STA 重传/速率遥测 | `CN/docs/wifi-eagle.md:73-99` | 直 | v2 C6 推进（不列新） |
| R43 | NPU 观察 host 存活并经 SCU WDOG/RST 记录/触发 | `CN/npu_regs.h:243-249` | 待测/高风险 | 原始保留 |
| R44 | A53 深度 suspend 下 NPU 完全自治 | 电源域/DRAM 自刷新未知 | 推测 | 证伪/待测 |

### 2.1 筛选规则与 ICE 评分（I=影响 1–5，C=置信度 1–5，E=易验证 1–5）

筛选顺序：① 是否有本地源码/寄存器/运行时证据；② 是否与 v2/r2/r2b 的 21+10 点重复（重复项只允许“显著推进”）；③ 是否能设计 RAM-only、可回滚的最小实验；④ 是否符合硬条件（不新增 Buffer SRAM 表、不改 Hart4 数据面、LAN 直走 PPE 的边界）。44 个候选中，R10/R35/R37/R40/R44 等直接进入证伪或待测；R08/R12/R14/R17/R19/R20/R23/R28/R29/R30/R31/R34/R41/R42/R43 保留为低优先/子项；其余收敛为 14 个 Top。

| 编号 | I | C | E | 筛选理由（为什么进 Top / 为什么不是更高） |
|---|---:|---:|---:|---|
| T1 | 5 | 2 | 2 | 唯一能把 `c_flow` 去 ARM 的路径；但 entry 格式/哈希/策略对账未证，定 P1 研究 |
| T2 | 3 | 4 | 4 | 现有分片/L4S 已产生 PATCH 常量；慢路径可控，非线速 |
| T3 | 4 | 3 | 3 | 复用成熟 AOT/verifier/看门狗；Hart6 余量与 15 条 work ring 是上限 |
| T4 | 3 | 2 | 2 | 自源机制已证，但“控制帧绑定到 NPU 通道”未证；先做绑定门 |
| T5 | 3 | 3 | 3 | 源码明确只有 per-channel credit；共享缓冲是否真耗尽需压测 |
| T6 | 3 | 5 | 4 | W3/NDBG/TLM/调试 CSR 全已核实；只需 16 KiB DRAM 与 1 KiB 代码 |
| T7 | 3 | 3 | 3 | host IRQ 路径存在；电源域/WFI 行为与唤醒风暴待测；不承诺 suspend |
| T8 | 4 | 2 | 4 | PMP 若能读/配则安全收益高；platform.md 未证明存在，探测成本极低 |
| T9 | 2 | 2 | 3 | cpu_timer_init 存在但全树未调用；trap 对 timer cause 的处理未知 |
| T10 | 2 | 1 | 3 | NOTIFY 寄存器存在、语义完全未知；只做单写观察 |
| T11 | 4 | 4 | 5 | NPU 已跨区访问 0x1FA/0x1FBF/0x1FC；只读普查风险接近零 |
| T12 | 3 | 3 | 2 | hash seed/aging 写口明确，但无占用读口、热改会断流；只能 host 授权维护窗 |
| T13 | 3 | 4 | 3 | 逐帧 IDX、GDMA 通道、Q8 已核实；收益与 host 轮询成本需 A/B |
| T14 | 2 | 2 | 2 | EAGLE 只建 ring0 已核实；ring1/DRAM 描述符能力未知、业务价值低 |

---

## 3. 收敛后的 14 个 Top 点

| 编号 | 新点 | v2 关系 | 证据等级 | 优先级 |
|---|---|---|---|---|
| T1 | NPU 自主新流安装 / FOE flow-master（研究） | 推进 v2 附录 A#7“NPU 写 FOE 待验证” | 已核实通路/待实测自主装表 | P1 研究 |
| T2 | 软件在环 4-Patch 改写（TTL/校验和/端口） | 修正/推进 v2“4-Patch 不能 RMW”口径 | 已有部分代码 | P1/P2 |
| T3 | AOT 数据面接入 + 特权提交代理 | 新 | 已核实 AOT 边界/待实测接入 | P1/P2 |
| T4 | 无状态控制面反射器（ICMP/UDP echo/error） | 推进 v2 A1 自源帧 | 机制已证/绑定未证 | P2 |
| T5 | Bridge 全局包缓冲配额与通道隔离 | 新 | 源码已核实 | P2 |
| T6 | 黑匣子现场快照 + 遥测触发 | 新 | 机制已核实 | P1 |
| T7 | A53 idle 期间 NPU 自治值守 + 异常唤醒 | 新 | 部分已核实 | P2 |
| T8 | PMP 硬件隔离 AOT 沙箱 | 新 | 待探测 | P1/P2 |
| T9 | CPU-local 定时器硬截止/抢占/pacing | 新 | 寄存器/函数存在但未用 | P2 |
| T10 | HW mutex NOTIFY 跨 Hart 门铃 | 新 | 寄存器存在、语义未知 | P2 低 |
| T11 | 外设端口只读普查（SOE/EIP93/TRNG/PCIe） | 推进 v2“SOE 直访待测” | 已核实访问他区/待探测 | P0 |
| T12 | PPE 运行期治理：哈希种子/老化/压力/未命中导向 | 新 | 源码已核实/无占用读口 | P2 |
| T13 | Host 通知/发布批量化：零 IDX、自适应 IRQ、空闲 GDMA | 推进 v2 N2/B3 | 已核实路径/净收益待测 | P2 |
| T14 | TDMA TX ring1 + DRAM 描述符第二出口队列 | 新 | 寄存器存在/能力待测 | P2 低 |

### T1 · NPU 自主新流安装 / FOE flow-master（**P1 研究，不是已实现**）

- **关系 v2**：v2 只说“NPU 写 FOE 是 P1 研究项、NPU 只按 host 80 B 表项写”。本点把可行部分、必须由 host 的部分、风险与最小实验拆开。
- **假设**：对 **host 预先授权且首包确实经过 NPU 通道** 的流，NPU 可在本地完成“解析 key→选桶/索引→构造 80 B 表项→提交→记租约/老化”，从而把 `c_flow` 从 ARM 移走；但表项格式、hash/索引、表所有权与策略对账必须由 host 提供规范与租约。
- **现状（可做的部分）**：NPU 已有 PPE 表写通路：`hwnat_mail_dispatch()` func_id 3 → `hwnat_set_wait_api()` 支持 4 个动作：写 80 B 表项到 PPE 窗口（`0x1FB50F20`/`0x1FB51F20`，`sram_set_entry`）、按索引写 4 B 值（`sram_set_entry_value`，命令 `(idx<<8)|3` 写 `0x1FB50F1C`/`0x1FB51F1C`）、清整表、默认失败（`CN/npu_ppe.c:844-1000`；`CN/docs/tunnel.md:142-170`）。**这些都是 host 触发、host 生成 80 B 内容**；NPU 没有 key 解析/表项构造/索引选择/老化对账代码。
- **NPU 可自主完成的部分**：① 从经过通道的包（32 B 描述符+包体都在 NPU 可读缓冲，`CN/npu_tunnel.c:202-235,623-660`）按模板读取 L2/L3/L4 字段；② 用 AOT 或固定解析器提取 5 元组/隧道 key；③ 在空闲 DRAM（1.34 MiB 缝隙）维护 flow 影子表（键、表项 80 B、租约、aging、use_count）；④ 用固定 hash 选候选择 bucket，检查冲突/占用并读回校验；⑤ 用空闲 HW mutex（如 1/2）串行化 80 B 窗口与表命令；⑥ 把表项按“valid 最后”写入并读回；⑦ 用 TLM/W3 输出安装/失败事件，批量通知 host。
- **必须 host/PPE 配合的部分**：① 80 B 表项位域与 key→bucket 哈希规范（当前在 host hwnatd；需以 host 导出的真实表项反推/文档化）；② 16K 表的 N PU 所有权切片（例如预留 1K/2K 条，host 拥有其余），以及索引冲突时的回退/重哈希规则；③ 与 host conntrack/nftables 的策略对账（**安全边界**：NPU 不能安装绕过防火墙/NAT 语义的流）；④ 老化与 keepalive 语义（PPE 表满后未命中包不再上送 CPU，`CN/npu_ppe.c:494-497`）；⑤ 未命中包如何到达 NPU（当前 PPE 默认上送 CPU，未命中能否导向 NPU 通道未验证；需查 `PPE0_DFT_CPORT`/filter 语义，`CN/npu_ppe.c:208-224`）；⑥ 双向流（回程）与 NAT 端口/校验和更新归谁。
- **硬件/固件组合**：双 PPE FOE 16K（各 8K，`CN/npu_ppe.c:407-420`）；PPE 表项窗口与命令；空闲 HW mutex 1/2；NPU Bridge 通道（5/7/1/2）；AOT/Hart5/6；DRAM 空闲 1.34 MiB；host hwnat 驱动/`sys memrl`。
- **证据**：`CN/npu_ppe.c:407-420,486-560,844-1000`；`CN/docs/tunnel.md:142-170`；`CN/npu_tunnel.c:202-235,623-660`；`V2` 附录 A#7；`R2 §1`（FOE 写入只能按主机 80 B 表项）。
- **预期收益**：若 80 B 表项构造全在 NPU，每条新流节省 ARM 2,000–20,000 cycles（v2 的 `c_flow` 估算区）；按 v2 代数，F=1,000 flows/s 且 `c_flow=20k` 时省 20 M cycles/s（约 0.37% 的 4×A53@1.35G 容量，约 1/6 单核）；F=10,000 时省 200 M cycles/s（约 3.7% 总容量）【强推算】。真正收益是**短流/高 churn 下 `c_total` 的建流摊销不再由 ARM 承担**，并可让 host 在 NPU 值守期间休眠。
- **风险/失败模式**：① 错误表项直接污染 PPE 转发（可导致错转、丢包、绕过策略）；② conntrack/NAT/nft 状态分叉（回程被丢/安全策略失效）；③ 表满后 PPE 不再把未命中送 CPU，NPU 失控装表会“锁死”新流（`CN/npu_ppe.c:494-497`）；④ 表项窗口无仲裁，与 host hwnat 命令并发会撕裂 80 B；⑤ 老化/租约失败导致僵尸流；⑥ host 复位/热重载后 NPU 残留表项；⑦ 索引/桶哈希未知，猜测会高冲突。
- **最小验证（RAM-only，可回滚）**：
  1. **只读证据包**：低流量下抓取 host 已装的 80 B FOE 表项（经 NDBG COPY/宿主 debugfs 输出），同时抓对应 conntrack 五元组，离线对齐字段与桶索引；不写表。
  2. **窗口安全测试**：Hart6 在 host 提供的缓冲上执行 `sram_set_entry` 到窗口，**不发 `ppe_tbl_cmd`**，读回窗口 80 B；验证不改变现有转发表、trap=0。
  3. **切片安装**：与 host 约定测试切片（1 个空闲索引），先用**现有 host 自算表项**经 `HWNAT_API` 写一条合成流，确认命中/计数与回滚清零；再让 NPU 影子表构造同一条表项并与 host 表项逐字节比较，一致后才允许 NPU 提交。
  4. **未命中导向测试**：用测试 VLAN 验证未绑定包是否可被导向 NPU 通道；若不能，T1 只做“host 把首包送进 NPU 通道”的窄场景。
  5. **负向注入**：故意提交错误 checksum/NAT 字段，必须被 host 校验/回滚拒绝；全程 RAM-only，host 可用 `HWNAT_INIT/DEINIT` 重建表。
- **资源预算**：影子表 4K–8K 条 × 64–80 B = 256–640 KiB DRAM（落在 1.34 MiB 缝隙）；代码约 3 KiB；Hart5/6 每流解析/hash/构造约 400–1,200 cycles【估算，待测】；提交路径 ~600 cycles+mutex；不占 SRAM、不新增 .bss 大表。
- **优先级**：**P1 研究**（不写进 Tier0；先做只读/影子，后单流，最后才考虑切片自动装表）。

### T2 · 软件在环 4-Patch 头改写（TTL/校验和/端口/ICMP 错误，**P1/P2**）

- **关系 v2**：v2 将“4-Patch 只能写常量、不能 TTL 递减/增量校验和”列为证伪。该结论对 **Bridge 硬件自身** 正确；但 NPU 固件在包经过其通道时能读包头并计算“新常量”，现有代码已经在做（IPv4 分片校验和重算、L4S ECN 标记/校验和）。
- **假设**：对 **经过 NPU 通道的异常/策略流**（如 L4S、FastTable ACL 例外、隧道、控制面反射），NPU 可按 IP 头计算 TTL/跳数递减、RFC 1624 增量校验和、端口/NAT 改写，并把结果作为 ≤4 个 16-bit PATCH 交给 Bridge 零拷贝生效；这扩展了 PPE FOE 无法覆盖的慢路径。
- **机制**：读包（桥缓冲内的 32 B 描述符+包头，SRAM/描述符在 NPU 侧可读）；解析 IPv4/IPv6 与 L4；计算新 TTL/hop-limit、增量校验和/伪头校验和（必要时全量重算）、端口/序列字段；把最多 4 个 16-bit（每段）写成 `0xC0000000 | offset<<16 | be16(value)`；按现有 `bridge_plan_reserve/commit` 提交；per-flow 状态放 FastTable/通道上下文或 DRAM 小表。
- **硬件/固件组合**：Bridge 8 通道 × 4 Patch、32 B ingress 描述符；AOT/通道解析器；FastTable/隧道扩展表；硬件校验和计算（RV32 软件）。
- **证据**：`CN/npu_tunnel.c:58`（`ipv4_csum_update`）、`:275-307`（IPv4 分片 csum PATCH）；`CN/npu_l4s.c:155-190`（ECN 判定/标记）、`:251`（水位读取）；`CN/npu_aqm.c:104,181`（IPv4/IPv6 解析、CE 标记）；`CN/docs/tunnel.md:42-55`（PATCH 编码）；`CN/npu_bridge.c:149-190`（plan/commit）。
- **预期收益**：让 NPU 通道具备 TTL/校验和/NAT/端口改写能力，覆盖 PPE FOE 未覆盖的协议/异常；每包约 150–600 cycles（读头+计算+规划）【估算】；只适合慢路径/采样/首包/控制帧，不适合 64B 线速（v2 物理上限不变）。
- **风险/失败模式**：① 读改写与 PPE/其他写者并发——必须单所有者（包在进入 NPU 通道后 PPE 不再改）；② 校验和错误会静默破坏包；③ IPv4 options/IPv6 extension headers 变长解析；④ 成本高，容易误用为“快路径加速”；⑤ 四 Patch 上限（端口 32-bit+TTL+csum 可能超过 4×16-bit），需要多段或拆模板。
- **最小验证（RAM-only）**：① 离线用 host 单测（`FT_HOST_TEST` 范式）验证 IPv4 校验和增量公式对 1 万组合法包全通过；② Hart6 上在测试通道读一个注入的 64 B IPv4 包，生成 TTL-1+checksum patch，经 Bridge 回给 host，用 `tcpdump -v`/scapy 验校验和与 TTL；③ 同步跑 L4S 现有路径做回归（不破坏 CE 标记）；④ `mcycle` 记录单包成本，若 >1,000 cycles 则只保留控制面窄用途；⑤ 关闭通道/回退固件即恢复。
- **资源预算**：新增代码 1–2 KiB；无新增大表；每流 TTL/状态 16 B×活跃流；内存放 DRAM 或 FastTable 空闲槽；不加 SRAM。
- **优先级**：**P1**（控制面/ICMP 错误/短流）；通用 TTL/NAT 为 **P2**。

### T3 · AOT v3 数据面接入 + 特权提交代理（**P1/P2**）

- **假设**：AOT 已能对 256 B 包头执行 1024 指令内的小程序并返回 DROP/PASS/REDIRECT/MARK（`CN/npu_op.c:925-1128`、`CN/npu_op_abi.h:52-66,146-170`），但当前 work ring **只在 Data SRAM scratch 由 host/现场提交**，没有 Bridge ingress 接入，也没有 PATCH/表写动作（全树仅 `npu_op.c` 内出现 `OP_WORK`）。v3 可把 AOT 变成“经过验证的慢路径策略引擎”：Bridge 通道的包进入有界 work 队列→AOT 程序计算→返回动作（新增 PATCH 与 INSTALL_FOE 请求）→由 **Hart6 特权代理** 校验/提交，AOT 沙箱本身不直接写 MMIO。
- **机制**：① 在每个 Bridge 通道上下文里选一个可选的 AOT 绑定（默认关闭，需 host generation 启用）；② 包进入后按 CRC/长度限制复制前 256 B 到 AOT ctx（或直接读包地址）；③ work 条目带 `req_id/slot/generation`，15 条有界环（`OP_WORK_ENTRIES=15`，`CN/npu_op.c:49-50`）；④ AOT 新动作 `PATCH(4 个 16-bit)`、`INSTALL_FOE(entry_off)` 只返回描述符/结果，不触碰寄存器；⑤ Hart6 校验结果长度/权限/条目 CRC 后，调用 T1 的 PPE 提交函数（受 host 租约保护）；⑥ 超时/异常/队列满必须走 fallback（交还 PPE/上送 host），不得丢包或卡死数据面。
- **硬件/固件组合**：Hart6 AOT 4×32 KiB 槽 + 8 KiB scratch + PLIC14/19 定时器；Bridge 8 通道；FastTable/隧道扩展；FOE 表（经 T1 代理）。
- **证据**：`CN/npu_op.c:1-6,49-50,925-1128,1220-1260`；`CN/npu_op_abi.h:52-66,146-170`；全树 grep `OP_WORK` 仅见 `npu_op.c`/`npu_op_abi.h`；`CN/npu_main.c:434-456`（Hart6 仅 telemetry+AOT）。
- **预期收益**：策略从“每次改固件/内核驱动”变为“host 验证后热加载 AOT 程序”，可承载新流准入、ACL/异常分类、控制帧白名单、FOE 键计算；复用已有 verifier/热回滚/看门狗；AOT 不越过特权边界。
- **风险/失败模式**：① Hart6 已承担 telemetry+AOT，新增数据面 work 会争用周期；必须限 bucket pps（建议 ≤20–50 kpps，`cycle_budget` 内），否则退回 host 路径；② work ring 仅 15 条，突发会满——队列满必须显式 fallback，不能阻塞 Bridge；③ AOT 120,000 cycles 上限对逐包过大，需按策略限 8,000 cycles 默认；④ verifier/证书仍是安全关键，PMP（T8）是纵深而非替代；⑤ AOT 程序与 host 换版竞态（slot generation/active slot）；⑥ 不能把 AOT 放入 PPE 快路径。
- **最小验证（RAM-only）**：① 在不改 Bridge 的情况下，用 host 投递 256 B 测试包到现有 work ring，测 AOT 解析最大值/异常（已有能力）；② 在 RAM-only 固件加一个 Debug-only 的“Bridge→work map”开关，把 Ch5 的测试流送入 15 条 work ring，跑 1–10 kpps，确认 Hart6 beat/遥测不降级、fallback=0；③ 新增 `PATCH` 动作对测试包做 1 个 16-bit 改写并验证包内容；④ `INSTALL_FOE` 只写结果表，由 host 线程确认后再提交（先禁真实提交）；⑤ 关闭开关/回滚固件即恢复。
- **资源预算**：Bridge→work 绑定/结果队列代码约 1.5–2 KiB；work 元数据复用现有 scratch；无新增 SRAM 表；DRAM 0；Hart6 周期按 20 kpps×300 cycles≈6 M cycles/s（约 0.7% 单 Hart，但 Hart6 峰值需实测）；P1/P2。
- **优先级**：**P1**（接口设计与 host 协议先做）；**P2** 才允许对生产慢路径启用。

### T4 · 无状态控制面反射器（ICMP/UDP echo/error，**P2，先证明可绑定**）

- **假设**：利用 **TR-471 已证的自源帧机制**（`SEG_TYPE(0)`，`CN/npu_tr471.c:694-705`）与 Bridge 模板/PATCH，NPU 可对 host **预先白名单/绑定并限速** 的极少类无状态控制包直接应答，不唤醒 ARM：IPv4/IPv6 ICMP echo/timestamp、对 NPU 丢弃/拒绝流的 ICMP unreachable / TCP RST（可选）、无状态 UDP echo（RFC 862）。**明确不包含** ARP/ND/LLDP/CFM/Y.1731/BFD 控制/DHCP/RA/VRRP 等 L2/有状态协议。
- **机制**：host 预下发（DRAM 固定页）模板、白名单键、源/目的/端口、速率令牌桶、generation、审计计数；NPU 在绑定的 Bridge 通道收到包后，解析固定偏移、校验 ingress/反欺骗/限速、计算 reply（以太/IP 交换、TTL、ICMP checksum；echo 负载零拷贝复用原段）、用模板段+≤4 PATCH 组包、经自源/通道发回；generation 不匹配或超限速则不改包、沿现有通道交回/上送。
- **关键前提**：**必须有 PPE/host 把目标控制包绑定到 NPU 通道**。当前 NPU 只处理被 host 绑定到 Bridge 的流（R2 与固件通道分工），PPE 是否能把 ICMP echo/非 IP 控制帧分类并导向 NPU 通道 **未验证**；若只能绑定少类 IP 流，则只做这些流。
- **硬件/固件组合**：Bridge 自源/模板段（TR-471 机制）+ 4-Patch；IP 头解析（`CN/npu_aqm.c:104`）；软件校验和（`CN/npu_tunnel.c:58`）；Timer0/2 做限速；W3/TLM 审计。
- **证据**：`CN/npu_tr471.c:694-705,719-722`；`CN/docs/tunnel.md:42-55`；`CN/npu_tunnel.c:58,275-307`；`CN/npu_aqm.c:104,181`；`BOOT/no steering evidence`（`CN/npu_ppe.c:208-224` 仅设置默认 CPU port，未证实控制帧→NPU 通道）。
- **预期收益**：去掉 ping 洪泛/keepalive 等造成的 CPU 唤醒（目前未知实际占比，需先测）；确定性限速应答；不占 Hart 数据面（约 60–300 cycles/应答，`R2 A1` 同量级）。
- **风险/失败模式**：① 无法绑定 → 整个特性退化为假；② 反射/放大攻击风险（必须源验证、令牌桶、仅 host 白名单、默认关闭）；③ 有状态协议若误纳入会产生协议错误/环路；④ ICMP 错误需要引用原始包前 8 B 与 inner 头，校验和覆盖可变长度；⑤ 模板/PATCH 四槽不够字段组合；⑥ 与 Linux 自身协议栈（ping 到路由器本机）冲突——只能处理被显式 offload 的转发/终止流；⑦ host 重启后 generation/模板过期。
- **最小验证（RAM-only）**：
  1. **绑定测试先做**：host 下发测试规则，把一条 ICMPv4 echo（经 DUT 转发或到本机测试地址）绑定到 NPU 通道；在 NPU TLM/NDBG 计数和 `tunnel_dequeue` 路径确认包确实到达 NPU。若 3 种方法都失败，转入证伪清单，不再投入反射器。
  2. 能到达后：host 预置 64 B 模板与白名单；Hart6 在测试通道上对 1 个 echo 请求生成 reply（原负载段复用+PATCH 校验和），host tcpdump 验证 id/seq/timestamps/checksum；对比主机 ping 0% 丢包。
  3. 速率：10/1k/10k pps 三档，验证令牌桶丢弃与审计计数，不触发 host IRQ（`irq` 统计）。
  4. 关模板 generation 后 1 个 tick 内停止应答并可回退到 host。
- **资源预算**：模板 4×128 B（现有 Bridge 模板区）；白名单/令牌桶约 1–2 KiB DRAM（8×16 B 状态可先放固定 DRAM 页；不放 SRAM）；代码约 1 KiB；无新 Hart；P2。
- **优先级**：**P2**（先花半天做绑定可行性测试）。

### T5 · Bridge 全局包缓冲配额与通道隔离（**P2**）

- **假设**：当前每通道只检查 8-bit credit（`0x1EC12050+ch*4` 的 bits15:8），不检查 8 通道共享的包缓冲总占用；一个通道（例如隧道/ACL 洪泛）可能占满 0x40800 B 共享缓冲并拖慢 L4S/其他通道。引入“每通道字节/段配额 + 全局低水位”可消除跨通道 HoL 与 DoS。
- **机制**：在现有每通道 `bridge_chan_ctx`（type129 尾部 `0x1000` 起，`CN/npu_tunnel_ext.h:38-90`）记录已用段/字节估算（每段长度来自 w1）；提交前除 credit 外检查 per-channel 配额与全局水位；水位可从桥调试寄存器 `PKTBUF_FREE_SIZE`（`CN/npu_bridge.c:252`，`0x1EC12294`）或由通道占用账本推算；低水位时停止受理/回 EAGAIN（现有 `bridge_plan_reserve` 语义），超限计数进 TLM。
- **硬件/固件组合**：Bridge 8 通道、共享包缓冲、每通道 ctx/credit、TLM/NDBG 计数。
- **证据**：`CN/npu_bridge.c:85-95`（0x40800）、`:149-170`（只检查每通道 credit）、`:240-258`（PKTBUF_FREE_SIZE 调试口）；`CN/npu_tunnel_ext.h:38-100`（每通道上下文与预留字段）；`CN/docs/tunnel.md:30-55`。
- **预期收益**：给 L4S/实时通道硬隔离；防止单通道满缓冲导致其他通道 credit 失灵；可观测；代码极小、无新内存。
- **风险/失败模式**：① 每包读全局寄存器代价 40 cycles，不能热路径做；应按批次/周期采样；② 硬件 credit 可能已隐含全局限制，若实测无共享耗尽则本点降为纯统计；③ 估算字节与实际缓冲分配（描述符/页）不一致会导致误背压或漏背压；④ 改变背压时机可能影响现有 E4/隧道丢包策略，需 A/B；⑤ 预留/回滚若不清零会永久少配额。
- **最小验证（RAM-only）**：在测试构建中让一条通道（如 Ch7 TR-471/隧道）持续灌包，另一条通道（Ch1/2 L4S 测试流）每 100 µs 记录延迟与 `PKTBUF_FREE_SIZE`；先确认是否真的出现共享缓冲耗尽/其他通道 credit 仍在；若出现，加每通道配额复测；若未出现，记录为“硬件已有隔离，无需改”。故障注入（单通道超额）后恢复应无泄漏。
- **资源预算**：每通道 ctx 内 8 B 计数（不扩结构，`pad2` 可用）；无新 SRAM/DRAM；采样开销 ~40 cycles/100 µs/通道；P2。
- **优先级**：**P2**（先测是否已有问题）。

### T6 · 黑匣子现场快照 + 遥测触发（**P1**）

- **假设**：在 W3 判定 Hart 停滞/异常或 TLM 计数越阈时，由存活 Hart（Hart0/6）把现场写入 DRAM 预留区并加 magic/version/gen/CRC/长度，host 无需串口即可取证；即使随后整簇 reload（host WDT），DRAM 中快照仍可被下次读取（只要不被覆盖）。
- **机制**：触发源：① W3 状态机发现 `PC 不变/心跳不动/持锁/陷阱`（`CN/npu_w3.h:70-150`、`CN/npu_w3.c`）；② TLM 阈值（丢包/队列/异常计数突增）；③ 可选 Hart6 周期快照。内容：8 Hart 的 PC/SP/RA/心跳/loop tag、W3 状态与原因、`mcause/mepc/mtval`、最近 N 条 NDBG trace、关键 NDBG 计数、可选的最近失败包前 96 B（由通道在丢包时记录到小环）、时间戳（mcycle + timer epoch）。写入固定 DRAM 区（建议 `0x841A5000` 尾部 364 KiB guard 中划 16 KiB，不碰 TLM/TR471/共享窗；首版可用 1.34 MiB 缝隙内的静态地址，需先确认无 AOT/栈重叠）。
- **硬件/固件组合**：PC/SP/RA 调试 CSR（`CN/npu_regs.h:64-68`）；NDBG 4 KiB 块/trace（`CN/docs/debug.md:59-150`）；W3；TLM；DRAM 窗口；host `sys memrl`/ioremap。
- **证据**：`CN/docs/debug.md:59-150,200-260`；`CN/npu_w3.h:36-150,180-240`；`CN/npu_main.c:125-142`（PC 探测）；`CN/npu_tlm.h:46-66`；`.npu-moonshot-tmp/live2_npu.txt`（NDBG 字段实测）。
- **预期收益**：把“卡死只能 reload、无现场”变成可回放证据；减少现场排障时间/返修；为 W3/驱动门限校准提供数据；成本极低。
- **风险/失败模式**：① 快照路径在 ISR/trap 中重入或持锁；② 写 DRAM 时总线异常/地址错反而扩大故障（必须限定静态地址+长度校验+CRC）；③ 与 host/driver 或其他 DRAM 区冲突（尤其 0x841A5000 之后与 1.34 MiB 缝隙边界）；④ 结构版本/隐私（含包头）；⑤ 整簇 reset 后 DRAM 可能被 host 初始化覆盖——需 host 启动早期先读；⑥ 快照本身不能救活 Hart。
- **最小验证（RAM-only）**：① host/NPU 先约定 16 KiB 静态区并写哨兵，验证与现有固件/AOT/TLM 无重叠（NDBG COPY/READ 全量扫 0x5A 图样）；② 用 MIB14 故障注入让 Hart6 停滞（W3 BYPASS 白名单），Hart0 触发写入；校验 magic/CRC/字段齐全，快照路径 trap=0、Hart0 心跳继续；③ 人为再触发一次整簇 reload，host 侧读取快照验证仍在；④ 关闭触发/清零区域回滚。
- **资源预算**：16 KiB DRAM；代码约 1 KiB；触发时 <5,000 cycles（Hart0，低频）；无 SRAM；P1。
- **优先级**：**P1**（便宜、信息价值高、与现有 W3 无缝）。

### T7 · A53 idle/WFI 期间 NPU 自治值守 + 异常唤醒（**P2**）

- **假设**：Linux 4×A53 进入 idle/WFI 时，NPU 仍按 Timer0 10 ms tick 运行；可由 NPU 持续观察 WiFi/PPE/Bridge 计数与 W3 健康，只有在异常/阈值/批量事件时才通过 Q8 mailbox 产生 GIC SPI 中断唤醒 host（现有 host `airoha-npu-mbox` IRQ 路径），从而减少 host 定时唤醒。
- **机制**：host 下推值守配置（阈值、采样周期、wake 条件）；NPU 在 Timer0/2 tick 中做低开销轮询（计数读+比较，约 40–100 cycles/10 ms）；事件聚合到 W3/Q8 环，仅在需要宿主处理时发一次 Q8 doorbell；host IRQ handler/工作队列（`KD:583-596`、`992-49` W3 event work）消费；正常无事件不唤醒。**只承诺 CPU idle/WFI，不承诺整机 suspend。**
- **硬件/固件组合**：Timer0（10 ms）与空闲 Timer2/3；Q8 mailbox notify（`CN/npu_mbox.c:192-218`）；PLIC 中断到 GIC（host IRQ）；W3/TLM；host cpuidle。
- **证据**：`CN/npu_main.c:661-724`（Timer0/邮箱）；`CN/npu_w3.h`（Q8 事件环）；`KD:583-596`（mbox IRQ 只清状态/ack）；`KD:1400-1427`（mbox/WDT IRQ 注册）；`W3R` 与 `v3-ai-prune`（AI 不参与）；外部情报 W1700K 1200 MHz 待核实。
- **预期收益**：支持 clean 档 idle≥99.8%/ZC0 的 host 侧低唤醒；把异常发现从“host 周期性投票”变为 NPU 事件唤醒；为 A53 省电策略提供观测门禁（不直接改 cpufreq 承诺）。
- **风险/失败模式**：① A53 深睡/电源域关闭时 NPU 可能不工作或无法访问 DRAM（需电源域证据）；② Q8 notify 目前可能忙等 30 ms/互斥，不能高频；③ host IRQ handler 需正确调度工作队列，否则只是“清了状态”；④ NPU 观察计数读 MMIO 的代价/一致性；⑤ 唤醒风暴（阈值抖动）反而增加唤醒；⑥ 与定时器采样/TLM 竞争 Hart0/6。
- **最小验证（RAM-only）**：① host 静置无流量 5 min，对比 NPU 值守开启/关闭时 `irq/s`、`sched_switch`、CPU idle 百分比（同机 A/B）；② 注入一次 W3 阈值事件，测 Q8→host workqueue 唤醒延迟（目标 <1 ms，p99 实测），确认只产生 1 次 IRQ；③ 用 `cpuidle` 让 A53 进入 WFI（不写 suspend），确认 Timer0/W3 仍在运行；④ 全 suspend 留到电源域/clock 证据齐全后再测（当前不承诺）。
- **资源预算**：无新内存；Timer 轮询约 0.01–0.1% Hart0；事件环复用 W3；P2。
- **优先级**：**P2**（先做 IRQ/idle A/B）。

### T8 · PMP 硬件沙箱隔离 AOT（**P1/P2**）

- **假设**：RV32IMAC M-mode 核可能实现 PMP（物理内存保护）CSR；若可用，可在 Hart6 上给 AOT 建立受保护区间（仅 slot 代码/rodata、scratch、ctx、允许的包缓冲），从硬件层禁止其访问 MMIO/其他 Hart 栈/DRAM 任意地址，作为 verifier 之外的纵深防线。若 PMP 不存在或已被锁，则维持软件 verifier/CRC/看门狗方案。
- **机制**：探测 `pmpcfg0..`/`pmpaddr0..`（CSR 0x3A0+、0x3B0+）；在 Hart6 加载 AOT 时配置 NAPOT/TOR 条目，覆盖 slot（0x84180000+）、scratch（0x3E904000-0x3E906000）、NDBG/回调所需只读区；禁止 MMIO（0x1EC00000/0x1FB00000）与其他 DRAM；trap 路径记录 PMP fault；退出 AOT 恢复。需注意 PMP 条目数量、对齐与 M-mode 锁定语义。
- **硬件/固件组合**：RV32 PMP CSR（待确认）；AOT 沙箱 entry/Save/Trap（`CN/npu_op_entry.S`、`CN/npu_op.c:571-645`）；Hart6；NDBG/trap 计数。
- **证据**：`CN/docs/platform.md:127-141`（ISA 探测列出 Zba/Zbb/Zbs/Zbc/Zicond/Zcb/Zcmp/custom opcodes 均 trap，未测 PMP）；`CN/npu_op.c:571-645`（证书/CRC/沙箱）；`CN/npu_op.c:925-1050`（AOT 运行在 M-mode，无硬件内存隔离说明）；`CN/npu_op_entry.S`。
- **预期收益**：若 verifier 漏检，AOT 也无法写 PPE/SoC 寄存器或读其他 Hart 栈，显著降低沙箱逃逸面；可放宽未来 AOT 程序复杂度；对安全评审是强证据。
- **风险/失败模式**：① PMP 未实现/被 boot 锁定/读 0，则无收益；② 配错 PMP 会立刻让 Hart6 取指/访存 fault、影响 telemetry/AOT；必须先在 Hart4 测试；③ PMP 不保护 DMA（AOT 无 DMA，但要禁止其写 DMA 寄存器）；④ 共享 scratch 内的数据仍可被覆盖；⑤ M-mode 下 PMP 是否生效需验证；⑥ 嵌套中断/trap 时切换 PMP 的原子性。
- **最小验证（RAM-only）**：① HIL 先在 **Hart4**（idle）用 NDBG CSR/小 AOT 程序读 `pmpcfg0..3` 与 `pmpaddr0..15`，看是否 trap/0；若不存在，立即证伪并停止；② 存在则写一个 NAPOT 区覆盖 Hart4 栈+测试缓冲，跑读/写测试（区内成功、区外置 trap 计数），用 `mcycle`/trap 计数确认；③ 不触碰 Hart6 生产路径；④ 通过后再在 Hart6 AOT 测试程序上验证“尝试写 0x1EC0C000 会被 trap 且 AOT fallback”；⑤ 关闭 PMP 条目/重启恢复。
- **资源预算**：无内存；最多 8–16 个 PMP 条目（若实现）；AOT 每包边界切换开销待测（可能为 0，因为 AOT 运行期间常驻配置）；P1/P2（探测 P0）。
- **优先级**：**P1**（安全纵深，P0 探测先行）。

### T9 · CPU-local 定时器硬截止/抢占/pacing（**P2**）

- **假设**：AN7581 的 3 个 CPU-local 定时器（`0x1EC10900`，reload/counter idx 0–2，`CN/npu_timer.c:183-202` 有静态初始化函数但全树无调用）可用于每 Hart 的短周期硬截止（如 100 µs–10 ms），在合作式 safe-point 之外强制中断/记录超预算 Hart，或为 TDMA/控制面提供独立 pacing 节拍；不依赖 PLIC Timer0/1。
- **机制**：探测寄存器与中断路径（trap 只处理外部 IRQ 还是也处理 timer cause 未知）；若 CPU timer 触发本地中断，需在 trap 向量/`trap_dispatch` 增加 cause 分支（不打印、不持锁），记录超时计数/置 abort 标志；AOT 已有 Timer1 PLIC19 每包 watchdog，本点是 per-Hart 通用截止/节拍；先用于 Hart4/空闲 Hart，再用于 Hart5/6 worker 的软硬结合。
- **硬件/固件组合**：CPU_TIMER_RELOAD/COUNTER/BASE（`CN/npu_regs.h:214-224`）；trap 向量/`trap_dispatch`（`CN/npu_main.c:535-580` 区间）；W3 心跳；AOT watchdog 对比。
- **证据**：`CN/npu_timer.c:183-202`（`static void cpu_timer_init` 未调用）；`CN/npu_regs.h:216,223-224`；`CN/npu_main.c:661-700`（Timer0/1 初始化）；`CN/docs/platform.md:79-108`（4 个 Timer、PLIC 18–21；未提 CPU timer 的行为）。
- **预期收益**：把“靠心跳/PC 采样事后发现卡死”推进到“硬截止提前打断/限时”；为 TDMA/控制帧提供 µs 级节拍（T14/R14）；测量/限制 AOT/worker 最坏执行时间；不占 SRAM。
- **风险/失败模式**：① CPU timer 可能只是计数/未接线，写后无中断；② trap 目前对非外部中断的处理是记录并跳过指令，若新增 cause 处理不当会陷入递归/持锁（不能在 trap 打印）；③ 与 Timer1 AOT watchdog 功能重叠，优先级混乱；④ 定时器 reload 精度/溢出；⑤ 强行抢占合作式代码可能破坏无锁临界区。先只做计数/记录，不做抢占。
- **最小验证（RAM-only）**：① Hart4 上 NDBG READ 读 `0x1EC10900/04/08/0C/10/14` 初值；写 reload（例如 1000×200×period）并置能位，等待 10 ms 观察 counter 是否递减、是否产生 trap/PLIC pending、NDBG trap 计数；② 若无反应，改用 NDBG CSR `mip` 轮询；③ 记录结果后清 enable；④ 后续才开发 trap 处理（先写计数不抢占）。
- **资源预算**：0 内存；代码 <200 B；探测仅 Hart4；P2。
- **优先级**：**P2**。

### T10 · HW mutex NOTIFY 跨 Hart 门铃（**P2 低**）

- **假设**：硬件互斥块在 `0x1EC03000` 中定义了 `HW_MUTEX_NOTIFY(hart, off) = 0x1EC03380 + hart*0x400 + off`（`CN/npu_regs.h:70-78`），但全固件无任何使用。若其语义是“通知/唤醒目标 Hart 释放/获得互斥”，可作为比 10 µs 轮询延迟更低、比 PLIC/共享内存事件更轻的跨 Hart 门铃；若语义不成立，则仅记录为未文档化寄存器。
- **机制/待证**：必须先测寄存器读写副作用、是否需要先持锁、目标 Hart 的可见效果；先用空闲 HW mutex id（1/2、7 等）在 Hart4 与另一空闲 Hart 间试；若会卡总线则终止；潜在用途：W3/隧道扩展/邮箱事件的门铃化、减少 Hart5/7 的 1 µs 轮询。
- **证据**：`CN/npu_regs.h:70-78`（NOTIFY 定义）；全树 grep 无调用；`CN/docs/platform.md:6-27`（互斥语义、2-bit hart 别名与重入会冻结总线）；`CN/npu_main.c`（Hart5/7 的 `delay_us(1)` 轮询）。
- **预期收益**：若语义正确，降低跨 Hart 事件延迟与空转；否则只是一次只读/单写探测；不占资源。
- **风险/失败模式**：① 未文档化寄存器，误写可能永久 stall 总线/Hart；② 2-bit Hart 别名让人/机误判目标；③ 可能是中断屏蔽/通知外设而非 Hart 门铃；④ 阻塞式硬件锁不可重入。必须先只读快照、单次写、用 host WDT 兜底，且只在 Hart4 测试。
- **最小验证（RAM-only）**：① 读 `0x1EC03000..0x1EC033FF` 内未使用 mutex 的状态；② Hart4 对一个 spare mutex 写 NOTIFY 值（先 0、再 `(hart<<8)|0x40`），观察 Hart4/Hart0 心跳、trap 与互斥状态变化；③ 若出现 stall 或异常立即停止并主机 WDT reload；④ 结果写 NDBG 计数，不改生产路径。
- **资源预算**：0；P2 低。
- **优先级**：**P2 低**（信息价值大于功能价值）。

### T11 · 外设端口只读普查（SOE/EIP93/TRNG/PCIe MAC）（**P0**）

- **假设**：NPU 的 MMIO 总线已访问 PLL（0x1FA201FC）、USB PHY（0x1FA20700）、UART（0x1FBF0000）、FTTR（0x1FBE4000）、Frame Engine（0x1FB5xxxx）、PCIe 窗口（0x1FC0xxxx）等跨区外设；因此 `0x1FBFA000`（SOE）、`0x1FB70000`（EIP93）、`0x1FAA1000`（TRNG）、PCIe MAC（0x1FC00000/1FC20000）**可能**可被 NPU 读。一次只读（永不写）的认址普查能回答：SOE 是否对 NPU 可见（后续是否值得做状态/反压观测）、EIP93/TRNG 是否可达、NPU 的 MMIO 访问边界在哪（安全审计必需）。
- **机制**：Hart4（idle）作 `cmd_hart`，用 NDBG_CMD_READ 逐个读白名单地址；每个地址后读 trap 计数/mcause/mepc/mtval，记录值；对 read-clear 风险寄存器不读（先查寄存器定义；EIP93 只读 `PE_OPTION_1` 0x1F4、`PE_REVISION` 0x1FC 等无副作用寄存器）；SOE 若时钟门控，读可能 trap 或返回 0——用 trap 计数判定未映射。
- **硬件/固件组合**：NDBG READ/CSR 命令（`CN/docs/debug.md:110-155`）；PC/trap 记录；Hart4；host WDT 兜底；地址来源 `CN/npu_regs.h`、DTS。
- **证据**：`CN/npu_regs.h:4-17,208,260-263`（跨区访问地址）；`CN/npu_timer.c`（PLL 0x1FA201FC）；`DTS/an7581.dtsi:732-737`（EIP93）；`DTS/an7581.dtsi:680-683`（TRNG `airoha,en7581-trng`）；`W3R/r08-soe-proxy-hetero.md:65-160`（SOE 仅分支）；`phase0-re-diff-report.md:22`（SOE 0 命中只证明未使用）；外部情报“SOE 只有 RFC”。
- **预期收益**：以 <1 分钟、零功能风险获得硬件边界事实；若 SOE 可读，可进一步设计“NPU 只读观测 SOE SA/队列反压并通知 host”的纯遥测点（不编程 SA、不碰加密）；若 EIP93/TRNG 可读，可把“NPU 读 TRNG 做 cookie 轮换”“EIP93 状态观测”从推测变为可验证/证伪；同时给出“NPU 能触碰哪些外设”的安全清单。
- **风险/失败模式**：① 某些寄存器读有 side effect（清中断/出队）→ 只读前查定义；② 时钟/复位门控下访问可能挂总线 → Host WDT 恢复；③ trap 处理会记录并跳过，但 trap 中不能打印；④ 读值可能与 host 并发状态不一致（只做映射判定，不做语义结论）；⑤ 不要把“可读”当“可安全驱动”。
- **最小验证（RAM-only）**：按白名单执行 6–10 次 NDBG READ：`0x1FBFA000`、`0x1FBFA004`、`0x1FB701F4`、`0x1FB701FC`、`0x1FAA1000`、`0x1FAA1004`、`0x1FC00000`、`0x1FBF0000`（对照 UART 已可达）；每次读后读 Hart4 trap 记录与 NDBG magic；记录“值/总线 trap/超时”。若全部 trap 而 UART 正常，结论为外设窗未解码；若 SOE 可读，补读 revision/status 只读寄存器并交安全评审；不改任何外设状态、不改 DTS、无持久副作用。
- **资源预算**：0；每次 40 cycles + NDBG 命令；P0。
- **优先级**：**P0**（立刻可做）。

### T12 · PPE 运行期治理：哈希种子/老化/压力/未命中导向（**P2**）

- **假设**：NPU 已在 `tunnel_init()` 固定写入 `PPE0_HASH_SEED=0x12345678`（`CN/npu_ppe.c:463`）并配置老化/绑定阈值；PPE 表满后未命中包不再上送 CPU（`CN/npu_ppe.c:494-497`）。NPU 可作为 PPE 的“运行期治理器”：在 host 授权下观察压力事件（host 上报 FOE miss/新流速率、或读 QDMA/桥计数），在维护窗口轮换哈希种子、调整老化/绑定限速、在安全点 pause/resume；同时为 T1 提供压力与冲突数据。读表占用是否可行需探测。
- **机制**：① host 通过 MIB/共享页下推治理策略与维护窗口许可；② NPU 读/写 PPE 老化寄存器（`ppe_flow_timer_config` 当前仅 init 调用）、bind limit、`PPE0_FOE_PAUSE`（`ppe_foe_pause`；注意该函数对 chip_rev 14/16 会直接返回，AN7581 的 CHIP_FAMILY 值需实测，`CN/npu_ppe.c:337-349`）；③ 哈希种子只有 host 发“清表/窗口”命令时才改（避免破坏在途流）；④ 监控由 host hwnatd/统计提供（当前固件无 FOE 命中/占用读口，待探测）；⑤ 任何写前先读回/校验，异常回滚为原值。
- **证据**：`CN/npu_ppe.c:42`（HASH_SEED 定义）、`:159-224`（QDMA/默认 CPU 口/未绑定去向）、`:337-349`（FOE_PAUSE 与芯片族分支）、`:407-420`（表大小/双 PPE）、`:455-496`（hash 种子/扫描/表满行为）、`:498-560`（老化/KA/bind limit）；`CN/docs/tunnel.md:142-170`。
- **预期收益**：① 降低 FOE hash 碰撞/恶意流洪泛（16K 表容量有限，hash seed 固定更易被构造碰撞）；② 避免表满黑hole（新流不再上送 CPU）；③ 依据设备负载调节老化时间，提高 WiFi/隧道流命中率；④ 为 T1 flow-master 的表租赁/老化提供监管面。收益需实测，不要先写成功。
- **风险/失败模式**：① 改 hash seed 会使既有 FOE 条目失效（必须清表/重建，造成断流），绝不能热改；② `ppe_foe_pause` 在 chip_rev 14/16 直接返回，AN7581 的族号/行为未定；③ 没有表占用/冲突读口，治理会盲调；④ 与 host hwnatd 同时写 aging/bind 寄存器会竞态（需单一 owner/握手）；⑤ 表满时停 CPU 上送可能造成“新流全黑”，比碰撞更危险；⑥ 若 PPE 寄存器不是普通内存映射写，写序/回读不可靠。
- **最小验证（RAM-only）**：① **只读**：读 `0x1FB50E44`（seed）、`0x1FB50E2C/30/34/38/3C/40`（binding/age）与 `PPE0_FOE_PAUSE`，对照 host `hw_nat -g`/统计数据；② 维护窗口、无流量/测试 VLAN：写回相同值验证读回与回滚；再改 seed 后清表+静态单流验证命中；全程不跑生产流；③ 用 host 统计记录改 seed 前后新流 miss/建流率（窗口内）；④ 若 chip_rev 命中 14/16 使 pause 无效，记录并停止 pause 方案。任何写操作需 host 批准，失败即恢复原值/重建表。
- **资源预算**：代码 ~300 B；无新内存；P2；需 host 协议。
- **优先级**：**P2**。

### T13 · Host 通知/发布批量化：零 IDX、自适应 IRQ、空闲 GDMA（**P2，推进 N2/B3**）

- **假设**：N2 已提出 cached 描述符+批量 IDX；进一步：① Host Adaptor out-ring 每帧一次 `HOSTADPT_RX_DMA_IDX` MMIO（40 cycles）可改为仅用描述符 word0 的 valid 位发布、host 侧轮询/批读环头（或每 16–32 帧一次 IDX）；② host 忙（高包速）时用轮询目录、静默 mailbox IRQ；host 空闲/异常时恢复 Q8 IRQ（自适应通知）；③ 用未占用的 GDMA 通道（当前用到 0/1/3，`CN/docs/dma.md:68-83`）做低频 SRAM→DRAM 遥测/记录搬运；**注意 GDMA 共享一个引擎（`CN/docs/dma.md:82-86`），新通道不会提高总带宽，只减少热 Hart 的轮询/拷贝阻塞**。
- **机制**：描述符/索引的顺序语义（word0 最后写）；host 侧在每批后 memory barrier 读取 valid 位，若 ring 空则 sleep；NPU 省去 IDX 写；mailbox 通知策略由 host 共享页标志切换（host 高负载轮询模式噪声 0 IRQ；空闲模式用 W3/Q8 事件+IRQ）；GDMA 通道按所有权分给 telemetry copy / host out，状态位由 Timer2 低频轮询或中断（若通道有中断位，待测），避免 core2/3 在拷贝上自旋。
- **硬件/固件组合**：Host Adaptor 2×out（512×24 B）/2×in（208 B）；`HOSTADPT_RX_DMA_IDX`；mailbox q8；DMA_COPY 通道 0–15、status 0x1FB30204（`CN/npu_regs.h:265-270`、`CN/npu_tdma.c:16-34`）；Timer2。
- **证据**：`CN/npu_hostadpt.c:112-170,207-253`（逐帧 IDX）；`CN/docs/dma.md:33-46`（word0 valid 最后写）、`:68-86`（通道/共享引擎）；`CN/npu_mbox.c:192-218`（Q8 notify 30 ms/锁）；`CN/npu_regs.h:125-137,265-270`；`KD:583-596`（host mbox IRQ）。
- **预期收益**：每帧省一次 40 cycles MMIO + fence（N2 已估算单帧 270–315→更低）；host 高负载时 IRQ 可降到 0（配合 W3/自适应）；遥测搬运轮询从热 Hart 移走（每 1 KB 约 900 cycles GDMA+轮询，低频）。对 2.9 Mpps 64B 的 host adaptor 上限仍是瓶颈，不能宣称解决 64B 10G。
- **风险/失败模式**：① 去掉 IDX 后 host 缓存一致性/顺序需 `dma_rmb`+cache invalidate，读错 valid 会提前使用未完成槽；② host 轮询会烧 CPU（需只在 host 主动选择的模式）；③ IRQ 抑制影响异常/控制面延迟；④ GDMA 通道共享，遥测拷贝会拖慢 host out 的 1500 B 拷贝；⑤ ring 满判定依赖 IDX，零 IDX 需重写 host/NPU 满检测；⑥ 与 N2 的 cached 描述符/记录环叠加时复杂度高。
- **最小验证（RAM-only）**：① A/B：现有逐帧 IDX vs 每 16 帧 IDX，测 host 侧 pps、host CPU、丢包（TR-471 注入/iperf）；② 单独实验“零 IDX”只改测试 ring 且 host 侧轮询 valid 位，确认 1 小时无数据损坏；③ 用 DMA_COPY 通道 4 在 Hart4 上拷贝 1 KB SRAM→DRAM 1000 次，测单次 cycles、对 ch3 并发 host-out 拷贝的延迟影响；④ 若任一破坏顺序/吞吐，回退现路径。
- **资源预算**：无新内存；代码约 300–500 B；GDMA 通道空闲；P2。
- **优先级**：**P2**。

### T14 · TDMA TX ring1 + DRAM 描述符第二出口队列（**P2 低**）

- **假设**：AN7581 EAGLE 的 `tdma_tx_init()` 只初始化 TX ring0（2048×32 B，64 KiB SRAM，`CN/npu_tdma.c:518-560`）；TX ring1 基址/索引寄存器（`TDMA_TX_BASE_PTR(1)`=0x1FB50810 等）存在但 base 为 0，band=1 提交直接失败。SRAM 无 64 KiB 再放环，但 TDMA 环形基址接受物理地址（NPU 桥/环常用），可把 ring1 放在空闲的 1.34 MiB DRAM 缝隙，作为 **NPU 自有第二出口队列**（控制/探测/高优帧与 WiFi 数据隔离），甚至可做时间门控（配合 T9）。
- **机制/待证**：先验证 ring1 对 EAGLE 是否解码、TDMA 是否允许 DRAM 描述符（若不允许立即证伪）；在 DRAM 中分配 64 KiB（2048×32 B）或较小环（需对齐/对齐字段），初始化描述符、配置 `TDMA_TX_RING1_BASE/CFG/IDX` 与 FC（先保留 ring0 不动）；通过现有 `tdma_tx_submit(band=1)` 路径或专用提交函数发 1 个 60 B 测试帧，经有线口抓包；同时验证不影响 ring0/WiFi。
- **硬件/固件组合**：TDMA TX ring1 寄存器（`CN/npu_regs.h:191-194`）；`CN/npu_tdma.c:518-560`；DRAM 描述符（`0x8402D000` 起缝隙）；TR-471/测试帧缓冲；FC 配置（`CN/npu_tdma.c:550-560`）。
- **证据**：`CN/npu_tdma.c:518-560`（EAGLE 只建 ring0）、`:691-696`（EAGLE 提交只用 ring0/`tdma_tx_ring1_base` 未设）、`CN/npu_regs.h:191-194`；`CN/docs/dma.md:97-120`（TDMA 寄存器/描述符）；`R2 §1`（TDMA 环2–7存在性待测）；`R2 §1.2`（1.34 MiB 缝隙）。
- **预期收益**：若成立，给 NPU 一条独立的注入/控制出口（不占 WiFi TX 队列、不影响 WiFi 数据面），可配合 T4 反射器/T9 pacing；否则只得到“EAGLE 无第二环/必须 SRAM”的证伪结论。对普通转发收益低（LAN 直走 PPE）。
- **风险/失败模式**：① EAGLE 的 ring1 可能未接/被禁用；② TDMA 可能硬性要求 SRAM（DRAM 描述符读取失败/写坏内存）；③ 改 FC/GLB 配置会拖累 ring0；④ 错误的描述符可导致 DMA 越界/总线挂死（只能 host WDT reload）；⑤ 2 MiB 取指不相关，但 DRAM 描述符可能受缓存一致性/带宽影响；⑥ 没有明确业务用途时不值得冒险。
- **最小验证（RAM-only）**：先只读 `0x1FB50810/14/1C/1D0` 等确认寄存器值；在 RAM-only 测试构建中、停 WiFi 数据面，分配 64 KiB DRAM、填 1 个 done=0 的 32 B 描述符指向 60 B 测试帧，写 ring1 base/CFG/IDX，抓 LAN 侧包；无论成败都恢复寄存器并清零；失败即写证伪。**不得在生产流量下进行。**
- **资源预算**：64 KiB DRAM（1.34 MiB 缝隙）；代码约 200 B；P2 低。
- **优先级**：**P2 低**（先只读探测）。

---

## 4. 专项裁决：EIP93 / kTLS / SOE / TRNG 能否形成“CPU 零消耗加密数据面”

### 4.1 结论（直接回答 lead）

**不能。** 对 XR1710G 当前代码/配置，**NPU 不是加密引擎；EIP93 不是数据面 offload 引擎；kTLS 不经过 EIP93；SOE 是 ARM/PPE 侧的分支/RFC 能力**。任何“NPU + EIP93 + kTLS + SOE 合起来实现 CPU 零加密数据面”的说法会把三种不同主体的能力混记，且 EIP93 当前树连 AES 都未登记。唯一接近该说法的是 **ARM/PPE + SOE 的 XFRM ESP packet offload**，其范围、算法与拓扑被严格限制，且不属 NPU；它只适合 IPoE 等窄场景（见 R08 研究，当前树无 993-* 补丁、无 `CONFIG_NET_AIROHA_SOE`）。

### 4.2 EIP93 驱动在当前 7.4 树中的实际支持范围（源码级）

| 维度 | 事实 | 证据 |
|---|---|---|
| 驱动/算法 | 单一 Linux crypto API 驱动，`eip93_algs[]` 声明 AES ECB/CBC/CTR/RFC3686、DES/3DES、MD5/SHA1/SHA224/SHA256、HMAC 及 authenc(HMAC+cipher)（CBC/RFC3686）；**无 AES-GCM/CCM、无 ChaCha20-Poly1305、无 AEAD GCM** | `K7.4/drivers/crypto/inside-secure/eip93/eip93-main.c:29-63`；`eip93-cipher.c:268,295,349`；`eip93-aead.c:320-405,433-492` |
| 队列/中断 | 单设备单 ring（`eip93_ring ring[]` 只分配 1 个），CDR/RDR 512 项，1 个 IRQ + tasklet；无多队列/多租户 | `K7.4/.../eip93-main.c:481`；`eip93-main.h:21,128-135` |
| 短包 fallback | skcipher 在 `CRYPTO_ALG_NEED_FALLBACK` 且长度 ≤ 512（由于源码中 `AES_KEYSIZE_128 ? ... : ...` 恒真，实际选择 `AES_128_SW_MAX_LEN=512`）时走软件 fallback；Kconfig 默认 512/256 | `eip93-cipher.c:33-37,203-215`；`eip93-main.h:18`；K7.4 `.config:4146-4148` |
| 运行时探测 | XR1710G DTS 使能 crypto@1fb70000（clock/reset 已加），内核包/默认配置启用 `kmod-crypto-hw-eip93`，实机 dmesg 已 probe：`EIP93:3:0:1,PE(0xfe007:0x41710041)` | `DTS/an7581-gemtek_xr1710g-ubi.dts:56-62`；`.config:86,2307`；`.npu-moonshot-tmp/live2_dmesg_log.txt:6` |
| 实际登记的算法（关键） | 驱动以 `PE_OPTION_1` 位判断算法；`0x41710041` 按驱动宏只有 bit0(TDES)、bit16(MD5) 等置位，**AES(bit2)、AES key128/192/256(bit13-15)、SHA-1/224/256(bit17-19) 均为 0** → 按当前驱动只会登记 DES/3DES、MD5 及 `authenc(hmac(md5),cbc(des/des3_ede))` 类，**不登记任何 AES 或 SHA 算法**。若硬件位定义与驱动宏不一致，需以 `/proc/crypto` 复核；但以当前驱动代码为准，AES 不在 `algorithms` 列表里 | `eip93-regs.h:145-159`；`eip93-main.c:78-116,134-180`；运行时值见上 |
| TLS 接口 | EIP93 无 `tlsdev_ops`、无 netdev；kTLS 软件路径用 `crypto_alloc_aead()`/`crypto_aead_encrypt`，且支持的 cipher 列表为 AES-GCM/CCM/ChaCha20-Poly1305（uapi）；设备 offload 需要 netdev 的 `tlsdev_ops`，EIP93 不能提供 | `K7.4/net/tls/tls_sw.c:590,2564-2625`；`K7.4/include/uapi/linux/tls.h:62-84`；`K7.4/net/tls/tls_device.c:244-249,1189-1191` |
| IPsec/XFRM | 内核 `CONFIG_INET_ESP=m`，但 **`# CONFIG_INET_ESP_OFFLOAD is not set`**；EIP93 只注册 crypto_alg，不注册 `xfrmdev_ops`/`NETIF_F_HW_ESP`；ESP 走 crypto API 异步时仍由 ARM 组装/处理每包 skb | K7.4 `.config:1005-1006`；`eip93-main.c:134-180` |
| 功耗/延迟 | EIP93 是 SoC 外设（0x1fb70000），不在 NPU 电源/指令域；CPU 仍需做 XFRM/skb/crypto API 调用 | 结构事实 |

**结论要点**：即使未来硬件/驱动修正让 EIP93 支持 AES-CBC/CTR，它依然不是 kTLS 的 GCM/CCM/ChaCha 引擎，也不是 XFRM packet offload 引擎；它最多是**控制面/主机加密调用的异步 crypto API 后端**（如 IKE、少量 CBC/CTR/authenc 工作负载），不是“CPU 零消耗数据面”。若把它当加速器，收益仅在高负载的单条控制面 crypto 调用；数据面每包 ARM 周期不会归零。

### 4.3 SOE / TRNG

- **SOE**：当前树没有 `993-*` 补丁、没有 `CONFIG_NET_AIROHA_SOE`（本地检索为 0）；SOE 驱动、PPE 流集成与 DTS 在独立分支 `phase5b-soe-ipsec`（R08 审计记录），属 **XFRM packet offload 型 ESP 引擎**，绑定 Airoha GDM netdev；算法仅 `rfc4106(gcm(aes))`、`cbc(aes)+hmac(sha1/sha256)`；仅 IPoE 等窄场景，PPPoE/NAT-T 动态端口/IPv6 外层等未覆盖；最多 32 SA；它不是 crypto API；闭源/开源 NPU 对其 0 次 MMIO（`phase0-re-diff-report.md:22`）。因此 SOE 不能算 NPU 能力，也不能用 NPU 去“驱动 SOE 加密”；NPU 最多（待探测）只读观察 SOE 状态。
- **TRNG**：SoC 有 `rng@1faa1000`（`DTS/an7581.dtsi:680-683`），内核 `CONFIG_HW_RANDOM_AIROHA=y`（K7.4 `.config:2394`），但它是 **ARM 侧 hwrng**；NPU 是否有该地址的 MMIO 解码未验证（T11 只读探测）。即使可读，也仅能用于 NPU 本地 cookie/密钥刷新等窄用途，不构成加密数据面。
- **kTLS 本身**：`CONFIG_TLS=m`、`CONFIG_TLS_DEVICE=y`（K7.4 `.config:965-966`）只表示内核编译了 TLS 与设备接口；**是否可用取决于是否存在实现了 `tlsdev_ops` 的网卡**。当前树没有 EIP93/SOE 提供 tlsdev_ops。

### 4.4 若要“CPU 零消耗加密数据面”，唯一现实路径与边界

1. **ARM/PPE 侧 SOE XFRM ESP packet offload（分支/RFC）**：仅 IPoE、原生 ESP、窄算法/模式，需 host strongSwan/XFRM 配置、驱动 SA 表（32）；**功劳记 SOE/PPE，不记 NPU**。当前树未集成，不能写进 v3 承诺。
2. **NPU 只做外层头/4-Patch/时序/遥测**，与 SOE/PPE 分工；NPU 不碰明文载荷加密，也不应尝试写 SOE 寄存器（仅只读可见性待测）。
3. **A53/kTLS 软件路径**仍会消耗 CPU，无法称为 ZC0。

---

## 5. 外部情报冲突、低窗保留与待证伪（必须现场核实）

| # | 冲突/情报 | 本地证据/现状 | 影响与核实动作 |
|---|---|---|---|
| C1 | 2 GB 板 **NPU coherent pool 16 MiB @0xbf000000–0xbfffffff**（mt76 约 10.7 MiB） | 本地 DTS 只有 `npu_dma` 12 MiB `alloc-ranges 0x91000000..0xc0000000`（`DTS/an7581.dtsi:62-69`），无 0xbf000000 节点；R2b N6 曾建议 64 MiB `npu_page @0xbc000000–0xc0000000` | **N6 与外部 coherent pool 重叠 16 MiB**；N6 只是 P2 设想、未核实，不得先做。现场读 `/proc/iomem`、`/proc/device-tree/reserved-memory`、`dmesg | grep -i npu`、`/sys/kernel/debug/dma-pool`；若 16 MiB 存在，N6 最多改到 `0xbc000000–0xbf000000`（48 MiB）或复用 coherent pool 的未用部分（驱动协调，风险高）。 |
| C2 | W1700K/AN7581 启动日志 1200 MHz；本地 PLL 解码 800 MHz | 本地 `CN/npu_timer.c` 由 `PLL_CFG_REG 0x1FA201FC` 查表 `{800,750,720,600}`，实机 telemetry `clock_hz` 800M；v2 也以 800 MHz 计 | 实测 `mcycle` 对 Timer0 10 ms tick 标定：1 次 NDBG CSR 读 mcycle，等待 1 s Timer0 计数，算比值；1200 MHz 时所有周期预算×1.5（每包可用周期更多），800 MHz 时按 v2 保守值。未核实前不按 1.2 GHz 承诺。 |
| C3 | MemTotal≈1821.8 MiB vs 本地 v2 口径≈1866 MiB | v2 §1.1 由本地 DTS 预留推算约 1.8 GiB；外部值少约 44 MiB | 读 `/proc/meminfo`、`/proc/iomem`、`/sys/firmware/devicetree/base/reserved-memory`；影响 page cache/N6/`npu_page` 预算，不影响 NPU 地址窗结论。 |
| C4 | ClankerNPU 作者称 AN7581 QLIMIT 因 SRAM 不足放不下；本地树有 `HAS_AQM_STA_7581` 紧凑 type41 | 本地 `CN/npu_sram.c:84`（`SRAM_TAIL_41_OFF 0x6F060`）、`:259-261`（reserve 0x6000）、`:396-397`（type41 0x6000，24 KiB）；`CN/npu_config.h:161-163`；实机 `sram_allocs:25 sram_used:487008`（`.npu-moonshot-tmp/live2_npu.txt:4`），剩 4,512 B | 作者“完整 QLIMIT（0xC800=50 KiB）放不下”成立；本地是 **24 KiB 紧凑版**，以几乎吃满 SRAM 为代价。**任何新表不得再要 SRAM**；若实测 AN7581 上 type41 QLIMIT 未启用/可放弃，可回收 24 KiB（R39，机会但需移位/验证，DRAM 表访问 73–95 cycles/word 代价大）。 |
| C5 | “LAN 直走 PPE，仅 WiFi 走 NPU”（作者/论坛） | 本地固件确实只在 WiFi/隧道/被绑定通道上工作；LAN 未绑定流不进 NPU | **NPU 不能宣称 LAN 数据面加速**；v3 新点应聚焦 PPE 管理面、WiFi/隧道慢路径、host 显式绑定流。T1/T4 的适用范围必须写明。 |
| C6 | SOE 只有 RFC/分支 | 本地 `target/linux/airoha/patches-7.4/` 无 `993-*`（计数 0），无 `CONFIG_NET_AIROHA_SOE`；R08 基于相位分支 `phase5b-soe-ipsec` | 不能把 SOE IPsec 纳入 v3 Tier0/Tier1 验收；T11 仅探测 NPU 是否只读可见。 |
| C7 | L2C 可能 256K+256K SRAM | 外部情报；本地无 NPU 访问证据 | 作为“非 NPU scratch”的证伪项；需查 CPU L2 控制器寄存器/内存映射，不能直接算给 NPU。 |
| C8 | EAGLE=1 布局 vs 作者“LAN 直走 PPE”不矛盾，但与“8 核全忙/仅 WiFi 卸到 NPU”要区分 | 本地 EAGLE 8 Hart 各自循环（`CN/npu_main.c:235-475`），但 LAN 直通流根本不入 NPU | 新点不能靠“接管 LAN 流”成立；FOE flow-master 只能对 host 绑定到 NPU 的流/首包有效。 |

**低窗保留新组合（外部情报触发的机会，但先核实）**：
- 若 16 MiB coherent pool 是默认存在且 NPU 可见（0xbf000000–0xbfffffff 在 NPU 1 GiB 窗内），它本身就是“host 已 pin、NPU 可直接寻址”的大块（16 MiB），比新增 `npu_page` 更现实；其中 mt76 约 10.7 MiB 已在用，**剩余约 5.3 MiB**可用于 NPU 影子表/事件环/样本（与 N1/N2 不同处：不需要新增 DTS 预留/改 alloc-ranges，只需驱动同意把剩余子区借给 NPU，并建立 generation/写权限协议）。这是“PPE 数据面 + NPU 管理面”的天然共享池候选，但必须先确认内核是否已有该 coherent pool、谁是 allocator owner、是否可安全切分。
- “PPE 数据面 + NPU 管理面”新组合：NPU 不碰 LAN 转发，只做 ① PPE 表项/老化/哈希/异常治理（T12+T1）；② WiFi/隧道慢路径改写（T2）；③ 遥测/黑匣子/值守（T6/T7）；④ host 绑定控制流反射（T4）。这比“NPU 抢数据面”更符合硬件实际。

---

## 6. 「听起来很酷但硬件/语义上不成立或未成立」清单（防吹爆）

| # | 说法 | 判定 | 关键依据 |
|---|---|---|---|
| F1 | “NPU 可以直接跑 AES/SHA/TLS/WireGuard/ChaCha20 并卸载加密” | **不成立** | RV32IMAC 无 AES/SHA/NEON/向量/FPU（`CN/docs/platform.md:127-141`）；纯软 SLA 远低于 A53；v2 §4.3 |
| F2 | “EIP93 + kTLS 形成 CPU 零加密数据面” | **不成立** | EIP93 无 GCM/CCM/ChaCha、无 AEAD GCM、无 tlsdev_ops；kTLS 软路径用 crypto_aead GCM/CCM/ChaCha（§4.2）；当前运行时 PE_OPTIONS 按驱动只登记 TDES+MD5，AES/SHA 位为 0 |
| F3 | “EIP93 + XFRM ESP offload 让每包 ARM=0” | **不成立（当前树）** | `CONFIG_INET_ESP_OFFLOAD` 未开；EIP93 只注册 crypto_alg，不是 xfrmdev_ops/NETIF_F_HW_ESP；单 ring/IRQ；短包 fallback 软件 |
| F4 | “SOE 已在当前树可用 / NPU 能驱动 SOE 加密” | **不成立/仅分支 RFC** | 当前树 0 个 `993-*` 补丁、无 `CONFIG_NET_AIROHA_SOE`；SOE 属 ARM/PPE 分支；闭源/开源 NPU 对 0x1FBFA000 0 MMIO；NPU 无加密；T11 只读可见性尚未知 |
| F5 | “NPU 做微型 AI 旁路/LLM/RAG/CNN” | **不成立（且 v3 已裁剪）** | v3-ai-prune 0 项运行时 AI；无 FPU/向量；8 KiB D-cache；R2/R2b 规则；本报告不重提 |
| F6 | “NPU 自带/可用 TRNG” | **不成立（NPU 内无 TRNG）**；SoC TRNG 可达性待测 | NPU ISA/寄存器无 TRNG；SoC rng@1faa1000 属 hwrng；NPU 是否可读未知（T11） |
| F7 | “NPU 做通用压缩/哈希/加密加速（zstd/LZ4/SHA/大表）” | **不成立** | 无 NEON/64 位/大 cache；uncached DRAM 73–95 cycles/word；host 4×A53 NEON 更优（R2b §2.1/§2.3）；NPU 仅做已在 NPU 内的 CRC/小表 |
| F8 | “NPU 可做 PTP/IEEE1588 硬件时戳、TSF/CSI/RSSI/射频感知” | **不成立/无证据** | 固件无 tsf/rssi/snr 解析；描述符/寄存器无硬件 egress 时戳；射频元数据在 WiFi 芯片内部；v2 §4.3 |
| F9 | “4-Patch 硬件自己能 TTL 递减/校验和/NAT（RMW）” | **不成立（硬件）**；软件在环可做（T2） | Bridge 只写 16-bit 常量（`CN/npu_bridge.c:174-190`）；现有固件通过软件计算 PATCH 值（分片/L4S）——仅在包经过 NPU 时、成本高、非线速 |
| F10 | “NPU 做 ARP/ND/LLDP/CFM(Y.1731)/BFD 控制/DHCP/RA/VRRP 反射器” | **未成立/范围证伪** | L2 非 IP 控制帧能否被 PPE 绑到 NPU 通道无证据；ND/DHCP/RA/VRF/BFD 等有状态且需定时器/防欺骗；只保留 T4 的无状态 ICMP/UDP echo/error（前提绑定验证） |
| F11 | “NPU 接管 10G 64B 全特性/所有 LAN 转发” | **不成立** | 物理：1660 cycles/frame→30.9 Hart；Host Adaptor GDMA 64 B≈280 cycles≈2.9 Mpps；LAN 直走 PPE（C5）；v2 §1.3 |
| F12 | “HPM/mhpmcounter 已经有 cache miss 事件/调试计数块可直接当硬件断点” | **未成立** | `mhpmevent` 语义未标定（R2 C4 待测）；0x1EC0FF00 块语义未明（`CN/npu_wifi.c:17-34`）；只做探测，不能先写结论 |
| F13 | “Data SRAM 64 KiB 可用 / AN7581 有 BMGR、BME” | **不成立** | 高 32 KiB 别名低 32 KiB（`CN/npu_regs.h:275-282`）；AN7581 无 BMGR（`CN/docs/dma.md` BMGR 仅 KITE 用；`CN/npu_config.h` `HAS_BME` 排除 AN7581）；只低 32 KiB 且已满 |
| F14 | “第二半 1 GiB（≥0xC0000000）NPU 可直接寻址” | **未成立** | 仅有 DTS 注释称 V2 将 ≥0xC0000000 别名到 0x8..0xB（`DTS/an7581.dtsi:62`）；NPU 校验 pkt 地址 <0xC0000000（`CN/npu_op.c:946-948`）；无实际使用证据；不得计入 NPU 资源 |
| F15 | “加 64 MiB `npu_page @0xbc000000–0xc0000000` 没问题” | **未成立/可能冲突** | 外部 coherent pool 0xbf000000–0xbfffffff 16 MiB 冲突（C1）；v2b N6 是 P2 待实测；先读现场内存图 |
| F16 | “L2C 256K+256K SRAM 可给 NPU 当 scratch” | **未成立** | 外部情报无访问路径；CPU L2 控制器内部 SRAM；需先证明地址解码/访问权限；当前按不可用 |
| F17 | “NPU 可以写 SOE/EIP93 描述符环、调度加密引擎” | **不成立/不做** | SOE/EIP93 归 ARM 驱动；EIP93 单 ring/单 IRQ、需要 crypto API 锁与 coherent 内存；NPU T11 只读可见性未知；共享引擎调度会破坏 host 驱动一致性 |
| F18 | “A53 深度 suspend 时 NPU 全自治、DRAM 仍可访问” | **未成立** | 电源域/时钟/DRAM 自刷新无证据；T7 只承诺 CPU idle/WFI 观测与唤醒，不承诺 suspend |
| F19 | “哈希种子可在线热轮换且不伤流/无成本” | **不成立/高风险** | 种子变更使所有既有 FOE 条目失效；必须维护窗口清表重建（T12 仅试验）；无表占用读口 |
| F20 | “NPU 读 host 内存无限制/可替代 IOMMU 做隔离” | **不成立** | 无 IOMMU 保护；NPU 只可直寻址低 1 GiB 中被 pin 的区；越界靠 trap/校验；安全上 NPU 固件是信任根而非隔离器 |
| F21 | “C8 外设普查若读到 SOE 寄存器就能替代 SOE 驱动/自己加密” | **不成立** | 可读≠可安全驱动；SOE 协议/SA 表/host 一致性复杂，且当前树无 SOE 驱动；T11 仅调研可见性 |
| F22 | “PMU/PMP 必然存在” | **未成立** | platform.md 的 ISA 探测未覆盖 PMP（`CN/docs/platform.md:127-141`）；T8 先探测，若无 PMP 则保持软件 verifier |

---

## 7. Top 8、路线与三个 P0 实验

**Top 8（按“信息增益 × 代价 × 对 ZC0/可靠性的贡献”）**

1. **T1 · FOE flow-master（研究）**：把没有实现的“NPU 写 FOE”拆成 host 规范 + NPU 影子/单流验证；即使最终只到“host 生成表项、NPU 提交”，也能把提交路径去 ARM，但不要把它写成既成事实。
2. **T2 · 软件在环 4-Patch**：修正 v2 口径，用现有分片/ECN 代码证明可行，优先做控制面/异常流的 TTL/校验和/端口改写。
3. **T3 · AOT 数据面接入 + 特权提交代理**：把已有 AOT 变成经过验证的慢路径策略引擎，并通过“AOT 只出结果、Hart6 提交”保护 MMIO/PPE。
4. **T11 · 外设端口只读普查**：零风险、立刻可做；一锤定音回答 SOE/EIP93/TRNG/PCIe 是否对 NPU 可见，并给出安全边界图。
5. **T6 · 黑匣子快照**：便宜、直接提升现场可维护性；与 W3/NDBG/TLM 无缝。
6. **T5 · Bridge 全局缓冲配额**：先测共享缓冲是否真会被单通道耗尽，再决定是否加配额，避免“拍脑袋改背压”。
7. **T8 · PMP 沙箱**：先探测 PMP 是否存在；若存在，给 AOT 加硬件隔离，安全收益大、代价小。
8. **T4 · 无状态控制面反射器**：先验证“控制帧能绑定到 NPU 通道”，过关才做 ICMP/UDP echo/error；否则直接进证伪清单，避免吹“NPU 硬件反射器”。

**路线建议**

- **P0（本周，全只读/离线）**：T11 外设普查；T1 证据包（dump host 80 B FOE 表项 + 验证未命中/控制帧能否被导向 NPU 通道）；T8 PMP CSR 探测。三项都不改生产数据面、不写 Flash、失败仅记录。
- **P1（1–3 周，RAM-only 固件）**：T6 黑匣子（W3 故障注入验证）；T2 控制面校验和/ICMP 改写最小实现与回归；T3 仅做“Bridge→AOT work”Debug 开关 + PATCH 动作；T5 压力实验决定是否加配额；T12/T13 先做只读/A-B。
- **P2（谨慎）**：T4 反射器（先过绑定门）；T7 idle 值守（先 A/B IRQ）；T9 CPU timer（先只观测）；T14/TDMA ring1（先只读寄存器，生产流量下不碰）；任何 NPU 自主装表（T1）必须在 host 租约/校验/不可绕过策略的框架内，先单流、后切片、最后才谈自动。

**三个 P0 最小实验（RAM-only、可回滚、不写 Flash）**

1. **P0-A（T11）外设端口只读普查**：Hart4 执行 `NDBG_CMD_READ`：`0x1FBF0000`（UART 对照）、`0x1FBFA000/004`（SOE）、`0x1FB701F4/1FC`（EIP93 option/rev）、`0x1FAA1000/004`（TRNG）、`0x1FC00000`（PCIe MAC）；每次读后查 Hart4 trap/mcause 与 NDBG magic；记录“值/trap/超时”。**不写任何寄存器**；若某地址 trap，标记未解码。
2. **P0-B（T1/T4 前置）FOE 表项与绑定能力证据包**：① 低流量下由 host 通过 `sys`/debugfs 读取 64 条 80 B host-installed FOE 表项 + 对应 5 元组，离线归档字段/索引分布（只读）；② 在测试 VLAN 用现有 HWNAT 绑定一条 ICMP echo / 一条 UDP 测试流，观察 NPU 通道计数是否增长（只读）；③ 读 `PPE0_DFT_CPORT` 等寄存器值，判断未命中流向。失败即把 T1 的适用范围缩为 host 送包到 NPU 通道，T4 转入证伪。
3. **P0-C（T8）PMP 能力探测**：Hart4 上用 NDBG 读 CSR 或极小 RAM-only 测试程序读 `pmpcfg0..3`/`pmpaddr0..15`（仅读，不写），记录值/trap；若可读则再在测试缓冲区上做一条 NAPOT 写的正/负测试（仍在 Hart4、不触碰 Hart6/数据面）；若 PMP 不存在或被锁，停止并保留软件 verifier。附带检查 `0x1EC10900` CPU timer 寄存器作为 T9 前置（只读）。

---

## 8. 证据索引与待实测清单

### 8.1 关键源码/文档索引

- **PPE/FOE**：`CN/npu_ppe.c:42`（HASH_SEED）、`:159-224`（QDMA/default CPU port）、`:226-270`（IP check/ethertype）、`:337-349`（FOE_PAUSE）、`:407-420`（16K 表/双 PPE）、`:455-496`（hash/scan/表满行为）、`:498-560`（aging/KA/bind）、`:568-755`（tunnel_init）、`:844-1000`（sram_set_entry/ppe_tbl_cmd/sram_set_entry_value/zero/hwnat API/dispatch）；`CN/docs/tunnel.md:142-170`。
- **Bridge/隧道/校验和**：`CN/npu_bridge.c:16-38,64-100,112-190,240-282`；`CN/npu_tunnel.c:58,202-235,275-307,623-660`；`CN/npu_tunnel_ext.h:15-160`；`CN/npu_tr471.c:694-722`；`CN/npu_l4s.c:102-112,155-190,251`；`CN/npu_aqm.c:104,181`；`CN/docs/tunnel.md:30-55`。
- **AOT/scratch**：`CN/npu_op.c:1-6,49-50,571-645,925-1128,1220-1260`；`CN/npu_op_abi.h:52-66,146-170`；`CN/npu_op_entry.S`；`CN/npu_main.c:434-456`。
- **Host Adaptor/GDMA/TDMA**：`CN/npu_hostadpt.c:13-40,112-170,173-253`；`CN/npu_tdma.c:16-34,518-560,691-696`；`CN/npu_regs.h:99-137,191-194,265-270`；`CN/docs/dma.md:33-46,68-86,97-120`。
- **平台/定时器/互斥/调试**：`CN/docs/platform.md:6-39,41-77,79-108,110-125,127-141,158-161`；`CN/npu_regs.h:13-17,64-78,214-224,243-257,275-282`；`CN/npu_timer.c:15-110,183-202`；`CN/npu_w3.h:36-150,180-240`；`CN/docs/debug.md:59-150,200-260`；`CN/npu_wifi.c:17-34`；`CN/npu_sram.c:49-100,259-277,396-401`；`CN/npu_config.h:146-190`；`CN/npu_main.c:235-475,535-580,661-724`；`.npu-moonshot-tmp/live2_npu.txt:4,108-114`。
- **Host 驱动/外部**：`KD:583-596,1400-1427`；`DTS/an7581.dtsi:33-70,680-683,732-737`；`DTS/an7581-gemtek_xr1710g-ubi.dts:56-62`；`DTS/an7581-npu-wlan.dtsi:1-40`；`docs/npu-moonshot/phase0-re-diff-report.md:12-22`；`W3R/r08-soe-proxy-hetero.md:65-160`；`R2`/`R2b`/`V2` 对应章节。
- **EIP93/kTLS**：`K7.4/drivers/crypto/inside-secure/eip93/eip93-main.c:29-63,134-180,481,586-592`；`eip93-main.h:18,21,128-135`；`eip93-cipher.c:33-37,203-215,268,295,349`；`eip93-aead.c:320-405,433-492`；`eip93-regs.h:145-159`；K7.4 `.config:965-966,1005-1006,2394,4146-4148`；`K7.4/net/tls/tls_sw.c:590,2564-2625`；`K7.4/net/tls/tls_device.c:244-249,1189-1191`；`K7.4/include/uapi/linux/tls.h:62-84`；`.npu-moonshot-tmp/live2_dmesg_log.txt:6`；`.config:86,2307`。
- **其他**：`CN/docs/wifi-eagle.md:73-133`（txdone/ring）；`CN/docs/memory.md:1-100`（地址映射/SRAM 表）；`CN/docs/debug.md:110-155`（NDBG 命令）。

### 8.2 待实测（按优先级）

1. **现场内存/时钟事实**：`/proc/iomem`、`/proc/device-tree/reserved-memory`、`dmesg` 查 16 MiB coherent pool@0xbf000000；`/proc/meminfo` 确认 MemTotal；`mcycle` 对 Timer0 标定 800 vs 1200 MHz；确认 EIP93 `/proc/crypto` 是否真无 AES（验证 PE_OPTION_1 解码）。
2. **NPU 外设总线边界**：T11 的白名单只读普查（SOE/EIP93/TRNG/PCIe）；若 SOE 可读，补只读状态页，不做写。
3. **FOE/绑定证据**：host 80 B 表项格式/桶索引离线对齐；未绑定包/控制帧/首包能否被 PPE/host 导向 NPU 通道（决定 T1/T4 是否可做）；`PPE0_DFT_CPORT`、`PPE0_HASH_SEED`、`PPE0_FOE_PAUSE` 在 AN7581 上的实际族号/行为。
4. **AOT/PMP/定时器**：PMP CSR 是否存在；`0x1EC10900` CPU timer 是否会中断；`0x1EC03380` NOTIFY 语义（仅空闲 Hart 单写测试）；`0x1EC0FF0C/10` 调试计数块。
5. **Bridge/TDMA/内存**：Bridge 共享缓冲在单通道洪泛下是否耗尽（T5）；TDMA TX ring1 在 EAGLE 是否存在/能否用 DRAM 描述符（T14）；type41 24 KiB 在 AN7581 是否实际生效/可否回收（C4/R39）。
6. **Host 通知/空闲**：Q8 IRQ 与 host workqueue 的唤醒延迟；A53 WFI 下 Timer0/Q8 是否工作；完整 suspend 仅作后续调查，不列承诺。
7. **外部冲突**：W1700K 的 1200 MHz 日志、L2C 256K+256K、ClankerNPU 作者 QLIMIT 说法的来源与适用配置（EAGLE=1/KITE=0 vs 其他构建）核对；在核实前，任何涉及 SRAM 新表、N6 预留、1200 MHz 性能的外推一律不用。

### 8.3 资源与验证成本汇总（14 个 Top）

| 编号 | 新增 SRAM/DRAM | 主要 Hart/周期 | 风险级别 | 最小实验只读/写 | 回滚方式 |
|---|---|---|---|---|---|
| T1 | DRAM 256–640 KiB 影子表 | Hart5/6；400–1,200 cycles/flow | 高（错表可断网/绕策略） | 先只读 dump 表项，后单流 | 清测试索引/HWNAT_INIT 重建表 |
| T2 | 无（16 B/活跃流可放 DRAM） | 150–600 cycles/慢路径包 | 中（校验和/改写错误） | 离线单测→测试通道 64 B 包 | 关闭通道/回退固件 |
| T3 | 无（复用 scratch） | Hart6 余量；≤20–50 kpps 上限 | 中（Hart6 饥饿/队列满） | Debug 开关 + 合成包 | 关闭绑定/回退固件 |
| T4 | 模板 4×128 B + 1–2 KiB DRAM 状态 | 60–300 cycles/应答 | 中（反射/放大/绑定失败） | 先记录是否到达 NPU | generation=0 停用 |
| T5 | 无（ctx 内 8 B/通道） | 40 cycles/100 µs/通道 | 低–中（背压时序） | 两通道压测 A/B | 关闭配额采样 |
| T6 | DRAM 16 KiB 固定区 | <5,000 cycles/次（低频） | 低（重入/地址失误） | W3 故障注入触发 | 清 magic/关闭触发 |
| T7 | 无 | 0.01–0.1% Hart0 | 低–中（唤醒风暴/电源域） | idle IRQ A/B + 合成事件 | 关闭值守（host 配置） |
| T8 | 无（PMP 条目） | 边界切换开销待测 | 低（探测）/中（配置） | Hart4 读/试配 | 清 PMP 条目/重载 |
| T9 | 无 | 定时器中断开销待测 | 中（trap 重入） | Hart4 只观测 counter/pending | 清 enable 位 |
| T10 | 无 | 单次写 | 高（未文档化寄存器） | 空闲 Hart4 单写 | 重启/主机 WDT |
| T11 | 无 | 6–10 次 40 cycles 读 | 极低（只读白名单） | 直接做 | 无需回滚 |
| T12 | 无 | 低频寄存器读写 | 高（seed 变更断流） | 维护窗口写回同值→测试 VLAN | 恢复原值/重建表 |
| T13 | 无 | 每帧省 40 cycles；GDMA 共享 | 中（顺序/缓存一致性） | IDX 批量 A/B、零 IDX 单环 | 恢复逐帧 IDX/旧固件 |
| T14 | DRAM 64 KiB 描述符环 | 待测 | 中–高（DMA 越界/挂死） | 停流量下 ring1 单帧 | 恢复寄存器/重启 |

### 8.4 与 v2 21+10 点的去重核对（保证至少 8 个新点）

| v2/r2b 点 | 本报告对应 | 处理 |
|---|---|---|
| A1 自源帧 | T4 | 只做“无状态控制面反射器”，新增触发/模板/限速/证伪边界；不重复硬件可行性 |
| A3 队列水位闭环 | T12 的 QDMA 观测子项 | 不单列为新点；T12 重点是 hash seed/aging/表满风险 |
| B1 PC 采样/HPM/PLIC | T11/R29/R31 | 不重复扫描/采样；T11 是外设总线认址，不是 PLIC |
| B2 锁看门狗 | T10（寄存器语义不同） | T10 是 NOTIFY 门铃，不是锁持有看门狗 |
| B3 Mailbox 批量 | T13（自适应 IRQ/轮询） | 以 N2/B3 为基础的进一步推进，标“推进” |
| B4 摘要校验 | 无 | 不重复；PMP 是运行期隔离（T8） |
| B5 时基 | T9/R20 | T9 是 CPU timer 硬截止；B5 时基不重复 |
| B6 单 Hart 复位 | R23（保留） | 仅作为 v2 B6 推进，未列 Top |
| B7 PLIC 扫描 | 无 | 明确不做重复 |
| B8 命令面加固 | 无 | 不重复 |
| C1 Bloom/C2 BMGR/C3 pcap/C4 HPM/C5 AI/C6 airtime | 无 | 不重复；C5 随 AI 裁剪删除；C3 由 N2 接管 |
| N1/N6 host-pinned 页 | §5 C1 + T13 的 coherent pool 讨论 | 不重复 N1/N6；只指出 16 MiB coherent pool 冲突与新用法候选 |
| N2 批式导出 | T13 | 标“推进”（零 IDX/自适应 IRQ/GDMA） |
| N3 只出可疑事件 | T4/T3 | 不重复判决分层；T4 只做反射器 |
| N4 AI 闭环/N5 多环 | 无 | 不重复（AI 已裁剪；多环属 N5） |
| O1–O4 | 无 | 不重复 |

**新点计数核对**：T2/T3/T5/T6/T7/T8/T9/T10/T12/T14 共 10 个不在 v2/r2/r2b 的 21+10 点中；T1/T4/T11/T13 为对 v2 既有“待验证/待实测项”的显著推进（T1 把 NPU 写 FOE 拆成可做/不可做；T4 把自源帧推进到无状态控制面反射；T11 把 SOE 直访推进到只读普查；T13 在 N2 上加零 IDX/自适应通知/GDMA）。满足“至少 8 个是 v2 未提/显著推进”的要求。

### 8.5 反吹爆口径（写进任何后续方案时必须保留）

- T1 只能写“已核实有 HWNAT_API 写 80 B FOE 表项的通路，自主解析/装表未实现”；在 P0-B 通过前不得写“NPU 自主建流已实现”。  
- T4 只能写“TR-471 证明 NPU 可自源帧；控制面绑定与反射器未实现”；绑定测试失败即删除。  
- T11 只能写“只读普查计划”；可读 SOE/EIP93/TRNG 不等于可驱动/可编程，更不等于 NPU 有加密/随机数能力。  
- T2 的“软件在环 4-Patch”只在经过 NPU 通道的慢路径成立；不得改写成“NPU 解决 10G 线速 TTL/校验和”。  
- 所有周期/收益数字先标【估算/待实测】；先做 P0 三项再谈 P1。  
- 内存结论以现场内存图为准；16 MiB coherent pool 若存在，N6 与所有“低窗顶部预留”方案必须重算。

---

*本报告只写此文件；未修改源码、DTS、配置或其它报告，未提交 git。所有收益数字均为量级估算或待实测；证据等级按文中标注，禁止把【待实测】/【推测】写成已实现。*
