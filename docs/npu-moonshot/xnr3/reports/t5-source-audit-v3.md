# T5 · 源码 / 固件 / 实机证据审计（v3 基线）

> 审计角色：sourceaudit（独立于 v2 作者）
> 审计时间：2026-12-16
> 工作目录：`/home/lishujun/projects/xr1710g-npu-moonshot`
> 输入：v2 主报告与子报告、`target/linux/airoha/` DTS/补丁、内核 7.4-rc4 构建树、`package/utils/npu-moonshot`、`.npu-moonshot-tmp/ClankerNPU`、`.npu-moonshot-tmp/LibrANPU`、`.npu-moonshot-tmp/live2_*` 实机日志、t6 外部审计线索。
> 原则：一切以当前树源码、内核构建 `.config`、固件 ELF/map 与实机日志为准；**不照抄 v2**。未出现在日志中的数值一律降级或标为待 HIL。

证据等级：**[A]** 源码/配置/实机日志直接证明；**[B]** 源码机制 + 外部测量/强推算；**[C]** 仅能由模型/算术推导，未经实测；**[D]** 未证实、冲突或仅有注释声明。

---

## 1. 证据表

### 1.1 SoC / DTS / CPU / 内存

| # | 事实（独立核对结果） | 结论 | 证据 | 等级 |
|---:|---|---|---|---|
| 1 | 4×Cortex-A53，`cpu0..cpu3`，`opp-shared`，L2 节点 `cache-size=<0x80000>`（512 KiB） | 核数与 DTS 写死的 L2=512 KiB 属实；但 U-Boot 报 **L2=256 KiB + 256 KiB SRAM**，与 DTS 冲突 | `target/linux/airoha/dts/an7581.dtsi:77-164`；`.npu-moonshot-tmp/uboot-ram-boot.log:115-118`；`.npu-moonshot-tmp/hil-phase1-boot.log:115-118` | [A]+[D] |
| 2 | CPU OPP：500–1200 MHz 为 nominal；**1250/1300/1350/1400 MHz 均标 `turbo-mode`**；pmdomain 补丁常量 `NOMINAL_MAX=1200`、`MAX_OPP_STATE=18` | “1.35 GHz 是 turbo OPP、1.2 GHz 是 nominal 上限”属实；DTS 的 1.4 GHz 也只标 turbo | `an7581.dtsi:178-280`；`target/linux/airoha/patches-7.4/940-pmdomain-airoha-Add-Airoha-CPU-PM-Domain-support.patch:66-74` | [A] |
| 3 | 板级 `/etc/config/cpufreq`：`boost '1'`、`max_freq '1350000'`；注释称 1.35 GHz 四核持续 bit-exact PASS，1.4 GHz 多核可能 Vcore droop | 配置层默认封顶 **1.35 GHz** 属实；1.4 GHz 不应作 4 核基线 | `target/linux/airoha/an7581/base-files/etc/config/cpufreq:1-9` | [A] |
| 4 | `cpufreq-tuning` 启动脚本在 `START=50` 写 `cpufreq/boost=1` 并设 `scaling_max_freq=1350000`；只有 governor 为 `ondemand` 时才调采样参数 | 启动先按 nominal 1.2 GHz，init 脚本再放开到 1.35 GHz；**内核默认 governor 是 performance，ondemand 分支现网不会生效** | `target/linux/airoha/an7581/base-files/etc/init.d/cpufreq-tuning:10-12,32-79`；内核 `.config:605,611,614` | [A] |
| 5 | 内核 `.config:605 CONFIG_CPU_FREQ_DEFAULT_GOV_PERFORMANCE=y`；`CONFIG_CPU_FREQ_GOV_ONDEMAND` 已编但非默认 | v2 隐含的 ondemand 假设不成立；performance governor 下 `scaling_max_freq` 即实际目标频点 | 内核 `.config:601-616` | [A] |
| 6 | DTS 无 `memory@` 节点；U-Boot 打印 `DRAM: 2 GiB` | 物理内存 2 GiB 属实，内存由 bootloader 传入而非 DTS 声明 | `.npu-moonshot-tmp/uboot-ram-boot.log:127-131`；`target/linux/airoha/dts/an7581.dtsi` 全文 grep 无 `memory@` | [A] |
| 7 | `an7581.dtsi` no-map：ATF 2 MiB、`npu_binary` 10 MiB、ramos 64 KiB、QDMA0 32 MiB、QDMA1 16 MiB、`npu_dma` 12 MiB（dynamic shared-dma-pool，`alloc-ranges 0x91000000..0xC0000000`） | 精确和见 #10；`npu_dma` **不是固定地址**，落在 0x91000000–0xBFFFFFFF 内 1 MiB 对齐处 | `an7581.dtsi:28-70` | [A] |
| 8 | `an7581-npu-wlan.dtsi` no-map：`npu_pkt` 44 MiB @0x8a000000、`npu_txpkt` 64 MiB @0x8cc00000、`npu_txbufid` 28 KiB @0x90c00000、`npu_ba` 2 MiB @0x90c07000；`npu` 的 memory-region 为 binary/pkt/tx-pkt/tx-bufid/ba/dma | 6 个 region 全部被 `npu_binary`/wlan overlay 覆盖；`0x90e07000..0x91000000` 还有 1.98 MiB 空隙未被任何节点声明（不可直接当契约区） | `target/linux/airoha/dts/an7581-npu-wlan.dtsi:9-40`；`an7581-npu-mt7996.dtsi:5-8` | [A] |
| 9 | 板级 `gemtek-common` 引 `an7581.dtsi` + `an7581-npu-mt7996.dtsi`；`pcie0` okay（2 lanes，MT7996）、`pcie1` disabled、`pcie2` okay、`npu` okay、`eth` okay、`gdm1/gdm2/gdm4` okay；`crypto@1fb70000` 在 common disabled、XR1710G dts 重新 okay | PCIe/NPU/WiFi 拓扑核实：单 2-lane pcie0 接 MT7996；pcie1 未用，pcie2 释放但 DTS 无下游节点 | `target/linux/airoha/dts/an7581-gemtek-common.dtsi:12-13,188-190,284-358,360-401`；`an7581-gemtek_xr1710g-ubi.dts:56-62` | [A] |
| 10 | **no-map 精确合计 = 190,935,040 B = 182.08984375 MiB = 0xB617000** | 逐项：ATF 2 + npu_binary 10 + ramoops 0.0625 + QDMA0 32 + QDMA1 16 + npu_dma 12 + npu_pkt 44 + npu_txpkt 64 + npu_txbufid 0.02734375 + npu_ba 2 | 同上 DTS 行；Python 求和见 §5 | [A] |
| 11 | 本地无任何 `/proc/meminfo` 日志；W1700K 同板族启动日志 `Memory: 1865476K/2095100K available, 226180K reserved`；本地 kernel Image = 40,286,216 B | v2 的 `MemTotal≈1,866 MiB` 只是 2048−182.09 的**算术上界**，未扣 kernel image/DTB/initrd/页表；外部同族实测 **1,821.8 MiB**；按本地 Image 估算约 **1,827.5 MiB**（未含 DTB/initrd，仍偏高） | t6 外部日志；`.npu-moonshot-tmp/` 无 meminfo；`build_dir/.../linux-7.4-rc4/arch/arm64/boot/Image` 40,286,216 B | [D]/[B] |
| 12 | v2 称 DTS no-map “小表≈0.1 MiB” | 实际 ramoops+npu_txbufid = 92 KiB = 0.0898 MiB；总计仍为 182.09 MiB，v2 四舍五入无大错，但明细应写全 | `an7581.dtsi:44-47`；`an7581-npu-wlan.dtsi:24-27` | [A] |
| 13 | `npu_dma` 12 MiB 被谁用：`airoha_npu.c` 只做 8×256 B coherent mailbox（2 KiB）；`CONFIG_NET_AIROHA_FLOW_STATS=n`（Npu flow stats 分配分支不启用）；但 **mt76 `dev->dma_dev = npu->dev`**，mt7996 的 RRO/TXD/环 descriptor 均从该池出 | 机制上 “mt76 吃 npu_dma” 属实；本地代码至少可见 `mt7996_npu_hw_init` 2 轮 ×(2×256×512 + 256 KiB)=1.25 MiB 的预分配，加队列/RRO 共 ~10.7 MiB 属**外部 6.18/7.3 测量**，本机 7.4-rc4 未实测 | `build_dir/.../airoha/airoha_npu.c:3360-3375`；内核 `.config:1934`；`build_dir/.../mt76/npu.c:481`；`mt76/mt7996/npu.c:560-590`；t6 §外部 RFC | [A]+[B] |
| 14 | 板级 `an7581-gemtek-common.dtsi:181` 同时 assert `EN7581_CRYPTO_RST`；XR1710G dts 释放 crypto 并给 clocks/resets | crypto 节点在 XR1710G 上确实启用 | `an7581-gemtek_xr1710g-ubi.dts:50-62` | [A] |

### 1.2 NPU 固件 / 内存 / 中断 / 驱动

| # | 事实（独立核对结果） | 结论 | 证据 | 等级 |
|---:|---|---|---|---|
| 15 | `npu@1e900000` reg 0x1e900000+0x313000，15 个 GIC SPI（125,103,109,113,117,134-137,118-123）；`memory-region = binary,dma`，wlan overlay 再追加 pkt/tx-pkt/tx-bufid/ba；reset `EN7581_NPU_RST`；XR1710G 上 status okay | NPU 节点与中断声明完整；`npu` 自身在 base dtsi 为 disabled，板级使能 | `target/linux/airoha/dts/an7581.dtsi:985-1009`；`an7581-gemtek-common.dtsi:356-358` | [A] |
| 16 | 驱动 `NPU_EN7581_FIRMWARE_RV32_MAX_SIZE=0x200000`（2 MiB）、`NPU_EN7581_FIRMWARE_DATA_MAX_SIZE=0x10000`（64 KiB） | 代码/栈 2 MiB 窗核实；**data 64 KiB 上限大于实际 Data SRAM 低 32 KiB**，属潜在加载越界检查缺口（当前 data.bin 仅 324 B，无现实风险） | `build_dir/.../airoha/airoha_npu.c:37-38,768-843,1830-1848` | [A] |
| 17 | 驱动启动写 MIB10=`fw_res.start+2 MiB`、MIB11=`0x40000`（注释 “SRAM 256K”）、MIB12=0、MIB21=1（静默固件 printf） | MIB11 常量仍是 256K，与 AN7581 的 480 KiB Buffer SRAM 不符（怀疑沿用旧 SoC 常量）；不影响现有代码路径但应清理/核实 | 同 `airoha_npu.c:857-866` | [A] |
| 18 | `npu_binary` 预留 10 MiB（0x84000000–0x849FFFFF），驱动只加载 2 MiB；link.ld DRAM LENGTH=2M，断言 `__image_end/__stack7 <= 0x84180000` | >2 MiB 扩展（8 MiB 余量）**未实现、未验证**；v2 标 P1 待测正确 | `an7581.dtsi:38-41`；`.npu-moonshot-tmp/ClankerNPU/link.ld:14-20,122-129`；`airoha_npu.c:37` | [A] |
| 19 | 仓库内 `ClankerNPU` 源码含 phase2-3 扩展：`HAS_AQM_STA_7581`、`HAS_TUNNEL_EXT`、`HAS_PROXY_FASTTAB`、`HAS_TELEMETRY`、`HAS_W3_SELFHEAL`、`HAS_W3_P1`、`HAS_OPERATOR`、`HAS_TR471_TEST`；仅对 `AN7581 && (MT7996_EAGLE || MT7996)` 启用 | v2 所述“EAGLE 增强固件”在本地源码中真实存在；非所有 AN7581 构建都有 | `.npu-moonshot-tmp/ClankerNPU/npu_config.h:145-192` | [A] |
| 20 | 当前 EAGLE 构建 map：`__image_end=0x8401743c`（95,292 B），`__stack_base=0x84017440`，`__stack7=0x84037440`（8×16 KiB），AOT 槽起点 0x84180000 | v2 的 “`.text+.rodata ≈53 KiB`、栈至 ≈0x8402D000” **已过时**；实际 image 95,292 B、栈顶 0x84037440；栈顶到 AOT 之间仍有 **1,346,496 B（1.284 MiB）** 真正未用 | `.npu-moonshot-tmp/ClankerNPU/build/AN7581_MT7996_eagle/firmware.map:3195,3758-3767` | [A] |
| 21 | Data SRAM 布局（link.ld）：`__bss_end` EAGLE=0x3E902960（**10,592 B = 10.34 KiB**），KITE=0x3E903cd8（**15,576 B = 15.21 KiB**）；`__globals_limit`（phase3）=0x3E904000；OP_SCRATCH 0x3E904000–0x3E906000；guard1 2 KiB；NDBG 4 KiB；W3 2 KiB；共 32 KiB | v2 的 “EAGLE `.data+.bss ≈15.9 KiB`、Data SRAM 已满” 不成立（15.2 KiB 是 KITE 的数）；EAGLE 在当前数据区与 OP 之间还有 **5,792 B** 未使用的编译期空隙 | `build/.../AN7581_MT7996_eagle/firmware.map:3738`；`build/.../AN7581_MT7996/firmware.map:3498`；`link.ld:56-87`；`npu_regs.h:275-296` | [A] |
| 22 | “Data SRAM 高 32 KiB 别名低 32 KiB” 只有源码注释与 link.ld 断言，没有任何日志/写给读回实验；phase2 报告自己写“仍需独立复核” | 该事实应保持 **【待实测】**，v2 标【已核实】属过度升级；若为真，则任何使用 0x3E908000+ 的旧布局（phase2-3 白皮书 §1.3）均被破坏 | `npu_regs.h:275-282`；`link.ld:17-19`；`docs/npu-moonshot/refactor-v2/reports/r2-unexplored.md:12,353` | [D] |
| 23 | AI Arena 候选区间 0x84040000–0x84140000（1 MiB）：与 image（≤0x8401743c）、栈（≤0x84037440）、AOT（0x84180000+）、TLM/TR471/shared（0x841A0000+）均不重叠，且在 `npu_binary` 10 MiB 预留内；全树 grep 无任何 AI/Arena 实现 | “1 MiB 地址区间空闲” **成立**（仅地址层面）；但 AI Arena/ai_hdr 完全是新设计，**固件/驱动均未实现**；arena 前还有 35,776 B（0x84037440–0x84040000）空隙，arena 后 256 KiB（0x84140000–0x84180000）为护栏 | map 同上；`link.ld:110-129`；全树 grep 0 命中 | [A] |
| 24 | Shared DRAM 精确布局：eMLSR 256×32 B @0x841A5000（8 KiB，可用 slot 0..254）、wcid_to_slot 1024 B @0x841A7000、FastTable 16 KiB @0x841A7400（`FT_SLAB_SIZE=0x4000`）、TLM_CTL 1 KiB @0x841AB400、TLM_LANE 16×256 B @0x841AB800、L4S 0x200 @0x841AC800；合计 0x7A00 = **31,232 B**，终点 0x841ACA00 | v2 的共享窗区间/大小（0x841A5000–0x841AC9FF，31,232 B）精确；`npu_config.h:169` 注释写 “FastTable 16 KiB Data SRAM slab” 是**过时注释**，实际已在 DRAM | `npu_regs.h:326-353`；`npu_w3.h:1-10`；`npu_tlm.h:1-10`；`npu_fasttab.h:18-23`；`npu_config.h:166-171` | [A] |
| 25 | TLM_RING 16 KiB @0x841A0000（16 lane×64×16 B）、TR471 4 KiB @0x841A4000；0x841ACA00–0x84200000 余 **341,504 B（333.5 KiB）** 未用；`link.ld` 断言 shared_end≤0x84200000 | v2 的 341,504 B 尾部数值精确；注意这 333.5 KiB 目前只是预留尾窗，没有 ABI | `npu_tlm.h:1-10`；`npu_regs.h:326-331`；`link.ld:115-129`；`an7581-npu-wlan.dtsi` | [A] |
| 26 | AOT：4 槽×0x8000 @0x84180000，`OP_MAX_INSNS=1024`、`OP_PKT_CAP=256`、`OP_DEFAULT_MAX_CYCLES=8000`、`OP_MAX_CYCLES=120000`、`OP_MAX_STACK=512`；mailbox queue 6/func 6；Timer1 作 watchdog | v2 的 AOT 限额（4×32 KiB、1024 指令、256 B、8000/120000、q6/func6）**全部核实**；Timer1 已被 AOT 占用，不能再给采样用 | `npu_op_abi.h:59-74,95-100`；`npu_regs.h:381-387`；`npu_op.c:34-47` | [A] |
| 27 | Timer：AN7581 共 4 个（IRQ 18,19,20,21）；`npu_init` 启 Timer0，core2 注册 source 18；AOT 用 Timer1（reload 0x1EC1010C，enable bit1/clear bit17）；**Timer2/3 空闲** | v2 “Timer2/3 空” 属实，且 PLIC 源 20/21 可由任意 hart 注册（`plic_register_isr` 按 hart 使能）；“Timer2→Hart6 路由待验证”偏保守，但未做硬件实测前保留待测合理 | `npu_globals.c:25-63`；`npu_main.c:335`；`npu_op.c:34-47,234-257`；`docs/platform.md:68-98` | [A] |
| 28 | 硬件互斥锁 32 个（AN7581），hart 字段仅 2 bit，Hart4-7 别名 0-3；持锁重入会冻结总线 | v2 该条属实；用 Hart4-7 时锁归属需按“别名 hart”处理 | `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:8-39` | [A] |
| 29 | PLIC 192 源，固件已注册/文档列出的源：8+n（mailbox）、15、18、22、24/32、25/33、59、95；timer 19/20/21 未注册；Timer0 的 18 被 core2 用 | “约 176 未枚举”方向正确；按已列源合计约 10 个已用，其余为空白；但 PLIC 192 源扫描未做 | `docs/platform.md:41-77` | [B] |
| 30 | Mailbox：q0–q7 每核队列 + Q8 通知；q0 槽0 WiFi/q0 槽1 tunnel/q0 槽4 wifi config/q0 槽5 hwnat；q5 槽6 FastTable；q6 槽6 AOT；非阻塞命令用 Q8 通知；`mbox_notify_try` 支持非阻塞超时重试 | v2 “8 个 per-core mailbox + Q8” 属实；另外发现 FastTable（q5）与 AOT（q6）各占一个 slot，不冲突 | `.npu-moonshot-tmp/ClankerNPU/docs/mailbox.md:9-24,53-90`；`npu_mbox.c:126-160,160-190`；`npu_regs.h:381-387` | [A] |
| 31 | MIB 已用：10/11/12/21（驱动 boot）、13（AQM，用户态/helper）、14（fault inject）、15/16（W3）、17-20/28/29（FastTable）、22/24-27（tunnel ext）、31（init complete）；23 注释 stock reserved；MIB7/8/9/30 在源码无引用 | “MIB30 空、MIB23/31 stock 占用” 基本成立；“MIB30 改 AI doorbell、MIB7/8/9 给 npu_page”都是**新 ABI 设计**，当前未实现 | `npu_regs.h:19-45`；`npu_internal.h:952-995`；`npu_w3.c(15/16)`；`docs/boot.md:42-80` | [A] |
| 32 | 驱动对 NPU 的 debugfs：`stats`(0444)、`reload`(0200)、`ndbg`(0400)、`selfheal`(0644)、`emlsr`(0444)、`fault_inject`(0200, 仅 w3_fault_inject=Y)、`telemetry`(0400)、`hist`(0400)、`tr471`(0600) | 当前实机可用的 NPU 控制面只有这些；`selfheal` 可写（W3 控制），`tr471` 可写（自源帧测试）；`telemetry/hist/tr471` 只读快照；**没有** AQM/QLimit/FastTable/tunnel_ext 的 debugfs 或 netlink API | `build_dir/.../airoha/airoha_npu.c:3386-3416`；`.npu-moonshot-tmp/live2_head.txt` debugfs 列表 | [A] |
| 33 | Drivers 仅通过 regmap 触碰 MIB 10/11/12/14/15/16/21；未触碰 13、17-20、22、24-27、28-29、30 | 当前内核镜像内 **AQM/STA-QLimit、FastTable、tunnel_ext 均无内核控制入口**；用户态 `npu-moonshot-ctl` 的 MIB13 路径依赖 `/dev/mem` 或未提供的 `/usr/libexec/npu-moonshot-mib`，而本内核 `.config:2400 # CONFIG_DEVMEM is not set` → **现网不可启用** | `airoha_npu.c` grep MIB；`package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-ctl:198-265`；内核 `.config:2400,4499`；`live2_tools.txt`（无 /dev/mem） | [A] |
| 34 | PPE/HWNAT 固件：`PPE_TB_ENTRIES=0x4000`（AN7581，跨双 PPE）、`ppe_enable_config()` 写 PPE0/PPE1 misc size、hash seed 0x12345678、parser/egress/QDMA 配置；`sram_set_entry(size=80,src,win)` 将 host 物理地址转 uncached alias 后逐 u32 拷 80 B 到 0x1FB50F20/0x1FB51F20；`ppe_tbl_cmd` 写命令并轮询 bit31；`hwnat_mail_dispatch` 支持 INIT/DEINIT/API(func0-3)/FLOW_STATS_SETUP(func4, 返回 0=未实现)/L4S(func5 打印不支持) | **“NPU 已有写 80 B FOE 表项到 PPE entry window 的能力”属实**，但入口是 host 发来的 HWNAT_API 命令（host 构造表项），不是 NPU 自主装流；`HWNAT_INIT` 才开启 16K 表/hash seed/双 PPE；flow stats 在固件侧未实现 | `.npu-moonshot-tmp/ClankerNPU/npu_ppe.c:406-470,700-780,844-1049` | [A] |
| 35 | 驱动侧有 `airoha_npu_ppe_init/deinit`、`airoha_npu_ppe_flush_sram_entries`（映射 func3 `PPE_SRAM_RESET_VAL`，要求 size==16384 才执行 16384 次零写）、`foe_commit_entry`（先 `SRAM_SET_ENTRY` 80 B，再 `SRAM_SET_VAL` 写 hash，两次 atomic mailbox 调用）、`ppe_stats_setup`（func4） | “NPU 执行 host 构造的 FOE 写入”在驱动中已接通（每表项 2 次 mailbox）；但 `CONFIG_NET_AIROHA_FLOW_STATS=n` 使 stats_setup 路径不启用，且固件 func4 也不支持 → 流统计被驱动 patch 199 容错为 “继续 offload、无计数” | `build_dir/.../airoha/airoha_ppe.c:2070-2135,2021-2040,2215-2250`；`airoha_npu.c:1266-1387`；`patches-7.4/199-net-airoha-keep-PPE-offload-when-the-NPU-refuses-flow-stats.patch`；`.config:1934` | [A] |
| 36 | 8 个 Bridge 通道、每段 4×16-bit 常量 Patch；`npu_bridge_egress` 只写 `{0xC0000000|off<<16|be16 value}`，不做读改写；AN7581 tdma tx/rx SRAM 类型 132/133 各 0x10000（64 KiB） | v2 “8 通道 4-Patch 常量写”“TDMA TX/RX 环各 64 KiB” 核实 | `docs/tunnel.md:22-66`；`npu_sram.c:341-353`；`npu_bridge.c:147-205` | [A] |
| 37 | Host Adaptor：out ring 2×512×24 B（每带一个，写索引 +0x08）、in ring 2×208 B（`HAS_NPU_WIFI_TX`）；**没有 ring2–7**；GDMA 共用一个引擎，通道 0 host tx+TXD、1 TXD→WiFi、3 host adaptor out | v2 的 N5 “先验证 ring2–7 存在” 应改为 **源码中不存在**（除非新固件 ABI）；GDMA 64 B=280 cycles、1500 B=4760 cycles（AN7583 实测）支撑 Host Adaptor 成本论证 | `.npu-moonshot-tmp/ClankerNPU/docs/dma.md:15-118` | [A] |
| 38 | Hart 分工（当前源码 + 实机）：core0 `W3H0`；core1 `ERXD`；core2 `ETXF`（同时 Timer0 ISR）；core3 `EC3L`；core4 `ERFL`（EAGLE 时 `eagle_rx_refill_loop`；KITE 无循环）；core5 `HAR5`（L4S + FastTable + tunnel_ext）；core6 `OPR6`（telemetry + AOT）；core7 `TUNL`（桥 Ch7 + TR-471） | v2 §6.4 的 8-Hart 角色表与实机 `live2_npu.txt` 标签一致；ClankerNPU 的 **README 与 docs/tunnel.md 仍写 Hart5/6 idle、Hart7 做 L4S，已过时**，不能作为 v2 证据 | `npu_main.c:235-470`；`npu_w3.c:590-612`；`.npu-moonshot-tmp/live2_npu.txt` NDBG 行；`docs/tunnel.md:10-16`（过时） | [A] |
| 39 | W3：Hart0 50 ms tick；**唯一 BYPASS 白名单 Hart6**（`npu_w3.c:590`）；Hart4/5/7 及 Hart1/2/3 不可 BYPASS；safe-point bit + park gate；Q8 事件 | v2 “Hart6 唯一 BYPASS、Hart0 自卡走 host WDT、Hart4 在 EAGLE 是 refill 不可侵入” 核实 | `npu_w3.c:590-612,945-1096`；`npu_w3.h:1-10,146-154` | [A] |
| 40 | QLIMIT/STA-Q：`HAS_EAGLE_STA_QLIMIT` 仅 AN7583；AN7581 EAGLE 使用 `HAS_AQM_STA_7581`（type41 0x6000=24 KiB，sent/done/aqm/probe 四段，token→wcid 藏在 type28 高 14 位）；但在 `sta_q_snap` 里 `on = drop_on || ecn_on`，二者来自 MIB13 标志，默认 `MIB13=0` → `on=0` → `sta_q_decide` 直接 PASS | **本地源码确实“塞进了”AN7581 EAGLE 的 QLIMIT 表**（反驳作者“7581 放不下”只适用于 stock 布局），但**当前 7.4 镜像没有启用它的路径**（见 #33）；v2 把 STA-QLimit 当成已生效能力是过度表述 | `npu_config.h:110-116,161-171`；`npu_sta_q.c:40-77,161-335,351-378`；`npu_sram.c:47-64`；实机 `sram_used=487,008` 与含 type41/140 的布局一致 | [A] |
| 41 | `ClankerNPU` 源码/驱动 10.7 MiB 口径的本地旁证：mt7996 `dev->dma_dev=npu->dev`；`mt7996_npu_hw_init` 有 2 次循环、每次 2 个 256*size coherent + 1 个 256 KiB（size=512/1024） | 计算得 `0.5 MiB + 0.75 MiB = 1.25 MiB` 仅此函数；RRO、queue descriptors、RRO MSDU page、BA bitmap 等再叠加，~10.7 MiB 数量级合理；本机实测缺 | `mt76/npu.c:481`；`mt76/mt7996/npu.c:560-590`；`mt76/mt7996/mt7996.h:516`；t6 外部 RFC | [A]+[B] |

### 1.3 内核配置 / 加密 / 运行时状态

| # | 事实（独立核对结果） | 结论 | 证据 | 等级 |
|---:|---|---|---|---|
| 42 | `.config`：`# CONFIG_CPU_IDLE is not set`、`# CONFIG_SUSPEND is not set`、`# CONFIG_PSI is not set`、`# CONFIG_SCHED_AUTOGROUP is not set`；`CONFIG_NO_HZ_IDLE=y`、`HZ=250`、`# CONFIG_NO_HZ_FULL is not set`；`THP/CMA/ZRAM/ZSWAP` 均 off；`SLUB=y`、`MEMCG=y`、`LRU_GEN=y` | v2 的 **PSI 门禁、CPU_IDLE deep-idle/tickless 深睡、B6 “CPU 深睡 30 s” 均与当前内核配置冲突**；`NO_HZ_IDLE` 仅让空闲 CPU 停止 tick，不等于 cpuidle 深睡态 | 内核 `.config:151,201,234,461,577,595,864,906,908,927,109,1776` | [A] |
| 43 | `CONFIG_DEVMEM` 未开、`CONFIG_STRICT_DEVMEM` 未开 | 用户态 `/dev/mem` 路径不存在；`npu-moonshot-ctl` 的 MIB13/FastTable/AOT 直接 MMIO 路径无法工作（与 live2_tools “无 /dev/mem” 互证） | 内核 `.config:2400,4499`；`.npu-moonshot-tmp/live2_tools.txt` | [A] |
| 44 | `CONFIG_SWIOTLB=y`、`CONFIG_SWIOTLB_DEFAULT_SIZE_MB=64`、`CONFIG_SWIOTLB_DYNAMIC` off；外部 W1700K 日志 swiotlb 落在 0xfd6b0000（NPU 1 GiB 窗之外）；RFC 测试 16 MiB coherent pool 落在 0xbf000000–0xbfffffff、mt76 占 ~10.7 MiB，限制流式映射导致约 22% host-path WiFi TX 吞吐损失 | 2 GiB 板上“NPU 只看得见低 1 GiB + mt76 缓冲池必须留在低窗 + 包缓冲不能走 swiotlb 反弹”的风险成立；XR1710G 需实测 swiotlb 地址与 12 MiB pool 的余量 | 内核 `.config:4261-4266`；t6 报告 C9/RFC 引用 | [A]+[B] |
| 45 | EIP-93：DT `crypto@1fb70000` `inside-secure,safexcel-eip93ies`，reg 0x1000，GIC_SPI 44，XR1710G dts 重新 okay；`an7581.mk` 打包 `kmod-tls`、`kmod-crypto-chacha20poly1305`、`kmod-crypto-hw-eip93`；内核 `CONFIG_CRYPTO_DEV_EIP93=m`、`CONFIG_TLS=m`、`CONFIG_TLS_DEVICE=y`，`CRYPTO_USER_API_*` 全 off；dmesg: `inside-secure-eip93 1fb70000.crypto: EIP93:3:0:1,PE(0xfe007:0x41710041)` | **EIP-93 是已加载的真实硬件卸载引擎，v2 基本漏掉**；它不是 NPU 的能力，但属于 A53 侧可用的隐藏算力 | `an7581.dtsi:732-737`；`an7581-gemtek_xr1710g-ubi.dts:56-62`；`target/linux/airoha/image/an7581.mk:120-129`；内核 `.config:965-966,4109-4112,4146-4148`；`.npu-moonshot-tmp/live2_dmesg_log.txt:6` | [A] |
| 46 | EIP-93 驱动注册算法：skcipher 8 个（ecb/cbc/ctr/rfc3686(ctr) AES、ecb/cbc DES/3DES）；aead 16 个 authenc(hmac(md5/sha1/sha224/sha256), cbc(aes)/rfc3686(ctr(aes))/cbc(des)/cbc(des3_ede))；ahash 8 个（md5/sha1/sha224/sha256 及对应 hmac）；`EIP93_CRA_PRIORITY=1500`；skcipher 小包（≤512 B AES-128、≤256 B 其他）走软件 fallback；**无 GCM/CCM/ChaCha20/SHA-512，无 netdev TLS offload 代码** | EIP-93 可服务内核 crypto API 的 IPsec ESP（`INET_ESP=m`、`CRYPTO_AUTHENC=m` 已开）与哈希；**不能**服务 kTLS 的 AES-GCM/ChaCha20，也未被任何 netdev `tlsdev_ops` 绑定（当前树无 `NETIF_F_HW_TLS`/`tlsdev`）。“EIP-93 是否服务用户态 TLS” 结论是：**基本不能**（用户态 AF_ALG 也因 CRYPTO_USER_API_* 未开而不可用），不是“待测” | `build_dir/.../drivers/crypto/inside-secure/eip93/eip93-cipher.c:260-470`；`eip93-aead.c` 16 个 cra_name；`eip93-hash.c:687-910`；`eip93-main.h:23`；`eip93-cipher.c:199-217`；内核 `.config:975-1041,4000-4068`；grep `tlsdev` 0 命中 | [A] |
| 47 | SOE（v2 反复称 “ARM/PPE 侧驱动、0x1FBFA000 内联 IPsec”）：当前 7.4 树无 `soe@1fbfa000` DT 节点、无驱动、无补丁；仅 `npu-moonshot-soe-ipsec` 用户态 helper，README 明写“Path B requires the SOE kernel branch to be merged”，且 precheck 会检查 DT 节点 `soe@1fbfa000` | 当前镜像里 **SOE 是不是可用数据面没有源码证据**；v2 不应把 “IPsec 归 SOE、SOE 由 ARM/PPE 驱动” 写成已核实事实；目前唯一实锤的硬件加密引擎是 EIP-93 | `package/utils/npu-moonshot/files/usr/share/npu-moonshot/README.md`（依赖说明）；`npu-moonshot-soe-ipsec:333-341`；`target/linux/airoha/dts/` grep 无 soe | [D] |
| 48 | 实机日志存在：`live2_npu.txt`（NDBG/telemetry/stats/hist/selfheal/emlsr/tr471）、`live2_head.txt`（uptime 26978.05/107787.25）、`live2_dmesg_log.txt`（EIP93、NPU reload 399/463/459/457 ms，version 7.8）、`live2_queues.txt`、`live2_series.txt` | v2 引用的 800 MHz、487,008 B、8 Hart、reload 263–463 ms（实测 399–463 ms）、recovery 4 次等均有日志依据；**但日志里没有 meminfo、cpufreq sysfs、PLL 寄存器值、swiotlb 地址** | `.npu-moonshot-tmp/live2_*.txt`；`live2_dmesg_log.txt` | [A] |
| 49 | 800 MHz 证据链：`npu_timer.c` 在 AN7581 下用 `PLL_CFG_REG 0x1FA201FC` 读寄存器、查表 `{800,750,720,600}`、除以 `(bits[2:0]+1)`；`cpu_clock_get()` 的结果写入 telemetry `clock_hz`；`delay_us` 硬编码 `800*us` cycles | 日志的 `clock_hz=800000000` 是**固件自己读 PLL 寄存器并解码**的结果，不是外部仪器/wall-clock 标定；“800 MHz 实机读数”应降级为【固件自读+待标定】；PLL 寄存器实际值不在日志中。若频率非 800，`delay_us` 也失真 | `npu_timer.c:121-152,206`；`npu_tlm.c:119,168`；`live2_npu.txt` telemetry 头；v2 行 47 | [A]+[D] |
| 50 | idle 算术：uptime 26978.05 s、idle 107787.25 CPU-s → 4 核容量 107,912.2 CPU-s、busy 124.95 CPU-s、idle 99.88421%，按 1.35 GHz 折算 H_total=6,252,583 cycles/s（6.25M） | v2 的 99.884%、busy 124.95、H_total≈6.25M 算术**全部正确**；但必须注明：①按 1.35 GHz 假设线性换算，不是测 cycles；②窗口含 hostapd/已关联 STA/iperf3 -s 与部分流量（`live2_head.txt` station、`live2_series.txt` 队列头在动），不是真正 “空载”；③`live2_npu.txt` 的 telemetry `packets rx=0` 与队列仍在收包矛盾 | `.npu-moonshot-tmp/live2_head.txt`；`live2_series.txt`；`live2_npu.txt`；v2 行 139 | [A] |
| 51 | `live2_npu.txt`：sram_allocs=25、sram_used=487,008、tdma_tx_full=0、8 Hart 均 `traps=0`、`mails=0`（除 hart0=179）、`recovery_ok=4`、`last_recovery_ms=457`、`wdt_events=0`、`hist samples=0`、emlsr entries=0、tr471 全 0 | v2 引用的这些状态数**全部核对一致**；“尚无性能压测、packets rx=0”正确；但 **telemetry rx/tx 计数在队列实际有包时仍为 0**，说明 telemetry 包计数路径未实现/未接通，不能把 “packets rx=0” 当作空载证明 | `.npu-moonshot-tmp/live2_npu.txt` 各段；`live2_series.txt` 第 1-8 行 | [A] |
| 52 | 负载/空闲一致性：`rate` 每秒约 20 次心跳，`npu_rx0` head/tail 在 27372–27386 间从 33→206 递增，`rx packets` net 计数 9208→9209，`irq` 40/41 计数增加；同时 telemetry `packets rx=0`、TR71/RR0 drop 全 0 | 队列在收包但 telemetry 未计数，说明 “packets rx=0” 不能当作链路无包；也提示 telemetry 记录的 drop/lost 计数可能并未完整接入高频路径 | `live2_series.txt`；`live2_npu.txt` telemetry 段 | [A] |
| 53 | 数值模型：8×800 MHz×1 IPC = 6.4 G 发射槽/s → 64B 10G（14.881 Mpps）每包 430 槽、单 Hart 53.8 周期；3.2 GMAC/s = 8×0.8G×0.5 MAC/cycle | 算术自洽；但 1 IPC、单发射、每 MAC≥2 cycles、800 MHz 都是模型假设，源码没有测过 IPC；应标【推算模型】而非硬事实。3.2 GMAC/s 只能作“乐观上限”，0.1–0.23 GMAC/s 无实测 | v2 §1.3 行 67-78；`docs/platform.md:110-125`（成本模型只给 ALU/branch/load 周期） | [C] |
| 54 | A53 INT8 10.8–21.6 GMAC/s 来自 r4b 的估算（约 2–4 MAC/cycle/core），无本地基准 | 只能作【估算/待实测】；v2 已注“待实测”，但不应据此下“A53 是数百倍强”的量化结论作为架构决策唯一依据 | v2 行 78,562；r4b 相关估算 | [C] |
| 55 | `CONFIG_NET_AIROHA_FLOW_STATS` off，`hwnat_mail_dispatch` 的 FLOW_STATS_SETUP 返回 0（未实现）；驱动 patch 199 因此保留 PPE offload 但关闭 flow stats | v2 全篇没有提到 **NPU 流统计不可用** 这一限制；PPE 0-CPU 快路径仍成立，但基于 NPU 的每流计数/遥测需新增实现 | 内核 `.config:1934`；`npu_ppe.c:970-985`；patch 199 | [A] |

### 1.4 v2 未单列但被忽略/易混的核对点

| # | 事实 | 结论 | 证据 | 等级 |
|---:|---|---|---|---|
| 56 | `npu_config.h:153` 说 “MIB13 AQM/L4S runtime switch and MIB13..29 register ownership”；`npu_config.h:169` 说 FastTable 在 “Data SRAM slab” | 源码注释与实现不一致（FastTable 已在 DRAM 0x841A7400）；引用源码注释时应以 `npu_regs.h`/实现为准 | `npu_config.h:153,169`；`npu_fasttab.h:18-23` | [A] |
| 57 | ClankerNPU README 的 core map：AN7581 Hart5/6 idle、Hart7 tunnel；docs/tunnel.md 写 Hart7 也跑 L4S；而 `npu_main.c` 与 live2 显示 Hart5=HAR5、Hart6=OPR6 | 仓库 docs 与源码/实机存在**版本漂移**；v2 用实机标签是对的，但引用 ClankerNPU docs 作为 Hart 分工证据前必须交叉核 `npu_main.c` | `.npu-moonshot-tmp/ClankerNPU/README.md` core map；`docs/tunnel.md:10-16`；`npu_main.c:391-455`；`live2_npu.txt` | [A] |
| 58 | `npu_ppe.c` 的 `ppe_enable_config()` 对 AN7581 使用 `PPE_TB_ENTRIES=0x4000`、`PPE_TB_SIZE=0x4000000`/`PPE_TB_SIZE_PPE1=0x3000000`；`sram_set_entry_to_zero` 循环 16384 项（每项一次表写），`sram_set_entry` 仅接受 size==80 | 16K 表/双 PPE 属实；`flush` 在 mailbox 路径里一次阻塞 16384 次表操作，耗时值得测，且这是驱动/固件边界上潜在的超时来源 | `npu_ppe.c:405-470,844-905`；驱动 `airoha_npu.c:1292-1337` | [A] |
| 59 | 驱动 `npu_ppe_stats_setup` 将统计缓冲的 DMA 地址作为 `foe_stats_addr` 发给固件，期望固件返回 `npu_stats_addr`；固件 func4 未实现 → 若用户打开 `CONFIG_NET_AIROHA_FLOW_STATS` 会走 ENOSPC 回退 | 当前默认配置无风险；打开流统计前必须先实现固件 func4/ABI | `airoha_npu.c:1339-1387`；`npu_ppe.c:964-985`；`.config:1934` | [A] |
| 60 | Kernel Image 40,286,216 B（38.42 MiB），v2 未把它算入 `MemTotal≈1,866 MiB` 的推导 | v2 的 1,866 MiB 至少漏扣 kernel image（还有 DTB/initrd/页表），实际 MemTotal 必然更低；外部同族实测 1,821.8 MiB 与“2048−182.09−38.42=1,827.5 MiB”估算相差约 5.7 MiB，属 DTB/initrd/页表等剩余项量级 | `build_dir/.../arch/arm64/boot/Image`；t6 外部 W1700K 日志 | [A]+[B] |

### 1.5 关键复核算式（便于 v3 直接引用）

- **no-map 精确和**：`0x200000+0xa00000+0x10000+0x2000000+0x1000000+0xc00000+0x2c00000+0x4000000+0x7000+0x200000 = 190,935,040 B = 0xB617000 = 182.08984375 MiB`。其中 0x200000 为 ATF，0x2000000/0x1000000 为 QDMA0/1，0xc00000 为 npu_dma。
- **MemTotal 口径**：`2048 MiB − 182.0898 MiB = 1865.91 MiB`（物理账上界，**不含 kernel image/DTB/initrd/页表**）。本地 `Image=40,286,216 B=38.42 MiB` → `1865.91−38.42=1827.5 MiB`（仍未扣 DTB/initrd/页表；**以 HIL meminfo 为准**）。外部 W1700K 日志实测：`1,865,476 KiB = 1,821.75 MiB`。
- **A53 L2**：DTS `0x80000=512 KiB`；U-Boot：`L2C_type:256K_L2C+256K_SRAM`，`L2U cache size: 256 KB (256/16/64)`，L1D/L1I 各 32 KB。DTS 与启动日志至少有一方是错的；v3 采用“256 KiB L2 + 256 KiB SRAM、待 HIL 复核”。
- **Buffer SRAM**：`0x78000=491,520 B`；布局占用 = 0x76EA0 envelope（含 AQM+EXT）内的实际尾点 `0x6F060+0x6000+0x1E00=0x76E60=487,008 B`；余 `0x78000−0x76E60=0x11A0=4,512 B`；扣除 4 KiB guard 后余 416 B。与 live2 `sram_allocs=25 sram_used=487008` 一致，**该组数字准确**。
- **Data SRAM / DRAM 边界**：EAGLE `__bss_end=0x3E902960` → globals = `0x2960=10,592 B`；OP_SCRATCH 起 0x3E904000，二者间空闲 `0x16A0=5,792 B`。DRAM：image 95,292 B → `__image_end=0x8401743c`；栈基 0x84017440，`__stack7=0x84017440+8×0x4000=0x84037440`；至 AOT 0x84180000 空闲 `1,346,496 B`。Arena 1 MiB 在 0x84040000–0x84140000 内，确未被任何 ELF 段/栈/共享窗占用；前空隙 `0x84040000−0x84037440=0x8BC0=35,776 B`，后护栏 `0x84180000−0x84140000=0x40000=256 KiB`。
- **Shared DRAM**：8 KiB eMLSR（0x2000）+ 1 KiB wcid map（0x400）+ 16 KiB FastTable（0x4000）+ 1 KiB TLM_CTL（0x400）+ 4 KiB TLM_LANE（0x1000）+ 512 B L4S（0x200）= 31,232 B（0x7A00）。`0x841ACA00–0x84200000 = 0x53600 = 341,504 B`。
- **idle**：`107787.25 / (26978.05×4) = 99.88421%`；busy `107912.2−107787.25=124.95 CPU-s`；`124.95/26978.05=0.0046316` 核 → `0.0046316×1.35e9 = 6.2526e6 cycles/s`（H_total）。这里是“CPU-s×频点”的估算，不是 `perf cycles`。
- **算力模型**：`8×800e6×1 IPC = 6.4e9 发射槽/s`；10Gbps 64B 线速 `1.25e9/(64+20)=14.881 Mpps`，`6.4e9/14.881e6=430.1 槽/包`、单 Hart `53.8 cycles/pkt`。`8×0.5 MAC/cycle×800e6=3.2 GMAC/s` 若每 MAC ≥2 cycles 则成立为**上限**，不是实测。
- **PLL 解释**：v2 写的 `PLL 0x1FA201FC` 是**寄存器地址**，不是值；固件按 `(reg>>8)&3` 选 `{800,750,720,600}` 再除以 `(reg&7)+1`。要得到 800 MHz，需读回值满足 sel=0、div=0（即低 11 位为 0）或等价组合；日志未打印该寄存器值。

### 1.6 证据冲突裁决规则（v3 引用时请照此排序）

1. **运行态日志 > 启动日志/内核配置 > DTS > 仓库 docs 注释**。例：L2 容量取 U-Boot 启动日志（256 KiB L2 + 256 KiB SRAM），不取 `an7581.dtsi` 的 512 KiB；Hart 分工取 `live2_npu.txt` + `npu_main.c`，不取 `ClankerNPU/README.md` 的过时表。
2. **同一对象的“已编译”与“已启用”分开记**。固件 type41/type140/FastTable 已编译、SRAM/DRAM 已分配，但宿主 MIB/DEVMEM/transport 缺失 → 当前状态是 dormant，不计入现网能力。
3. **外部同族测量只能标 [B]，不能冒充实机**。10.7 MiB mt76 占用、1,821.8 MiB MemTotal、16 MiB coherent pool/22% WiFi TX 损失均来自 W1700K/上游 RFC，不是 XR1710G 7.4-rc4 本机日志；v3 需保留“待本机复核”。
4. **模型与实测分开记**。6.4 G 发射槽、3.2 GMAC/s、A53 10.8–21.6 GMAC/s、H_total、99.884% 均为模型/算术或含负载均值；只有 `sram_used=487008`、8 Hart 标签、traps=0、EIP-93 probe、reload 399–463 ms 等是本地日志直接值。
5. **设计地址 ≠ 已实现能力**。AI Arena 1 MiB、N6 64 MiB npu_page、MIB30 AI doorbell、MIB7/8/9 npu_page 交接在源码中均无实现；可写“地址空闲/待 HIL”，不可写“已可用”。

---

## 2. v2 错误 / 未证实清单

> 编号 T5-xx 只列需要修订或降级的项；“影响”指对 v3 方案/验收的影响。

| 编号 | v2 原文口径 | 问题（独立核对） | 建议修正 | 影响 |
|---|---|---|---|---|
| T5-01 | “Linux 可见 MemTotal≈1,866 MiB”（多处验收阈值按此换算） | 只是 2048−182.09 的算术上界；未扣 40.29 MB kernel Image、DTB/initrd/页表。本地无 meminfo 日志。外部同族 W1700K 实测 1,865,476 KiB=1,821.75 MiB | 改为 **MemTotal≈1,822 MiB（HIL 实测为准，预计 1,815–1,830 MiB）**；B10 的 50%/55 MiB 阈值按实测 MemTotal 重算（如 page cache≥890 MiB） | 内存验收阈值错约 44 MiB；按 1,866 计算 page cache 50% 会高估 |
| T5-02 | “共享 L2 512 KiB”（§1.1/§1.3/§7.1） | DTS `l2-cache` 写 0x80000，但启动日志（U-Boot）明确 `L2C_type:256K_L2C+256K_SRAM`、`L2U cache size: 256 KB`；L1D/L1I 各 32 KiB | 改为 **L2=256 KiB + 256 KiB SRAM（启动日志优先，DTS 节点需修正/查证）；A53 L1 32 KiB I + 32 KiB D** | A53 缓存容量与 NPU/A53 算力论证需减半；DTS 本身也是 bug |
| T5-03 | “Linux 进 tickless/deep idle”“CPU 深睡 30 s”“B6 故障注入 CPU 深睡 30 s” | 内核 `CONFIG_CPU_IDLE=n`、`CONFIG_SUSPEND=n`；只有 `NO_HZ_IDLE=y`（空闲停 tick，不是 cpuidle 深睡） | 将“CPU 深睡”改为 **“启用 CPU_IDLE 前列为前置条件；当前只能验证 NO_HZ_IDLE 空闲”**；B6 的 30 s 深睡实验移出当前验收或先加内核配置 | v2 自主存活/深睡章节与 B6 验收当前无法执行 |
| T5-04 | “PSI memory avg10<1%”“PSI/ksoftirqd/B3 p99 触发自动停后台任务”“上下文含 PSI 门禁” | 内核 `CONFIG_PSI=n`，`/proc/pressure` 不存在 | 替换为 `MemAvailable/allocstall/pgscan/kswapd/OOM` 指标；若要 PSI，列入内核配置前置条件 | 多条 B10/网关门禁不可执行 |
| T5-05 | “默认最高 1.35 GHz（stock 1.2，boost 默认开）”“CPU governor ondemand 调参” | 1.2 GHz 是 nominal 上限，1.25–1.4 均 `turbo-mode`；板级 config 写 boost=1/max=1350000，但启动先 1.2 GHz，init 脚本才放开；**内核默认 governor=performance**，脚本的 ondemand 分支不生效；无运行时 sysfs 日志 | 改为 **“配置上限 1.35 GHz（turbo，由 cpufreq-tuning 在 START=50 启用）；内核默认 performance governor；1.4 GHz 仅单核/需单体压测”** | 频点/功耗/“CPU idle≥99.8%” 的基线描述需重写 |
| T5-06 | “Data SRAM 已近满，`.data+.bss` ≈15.9 KiB”（v2 行 50/61） | 当前 EAGLE map：`__bss_end=0x3E902960` → **10,592 B（10.34 KiB）**；15.2 KiB 是 KITE 构建（0x3cd8）。EAGLE 在 globals 与 OP_SCRATCH 之间还有 **5,792 B** 空隙 | 改为 **EAGLE 10.3 KiB / KITE 15.2 KiB；EAGLE 尚有 5.8 KiB 编译期空隙（不含 guard）**；不要把 15.9 KiB 当 EAGLE 事实 | Data SRAM 已满论断偏保守，可能错失 5.8 KiB 可用空间 |
| T5-07 | “Data SRAM 高 32 KiB 别名低 32 KiB【已核实】” | 仅是 `npu_regs.h` 注释 + `link.ld` 注释/长度限制；无实机写读对比；`r2-unexplored.md` 自己列为待独立复核 | 降级为 **【待实测】/源码设计约束**；v3 可保留“按低 32 KiB 预算”的保守做法，但不要写已核实 | 该事实若假，会浪费 32 KiB；若真，白皮书旧布局不可用 |
| T5-08 | “固件代码/栈≈53 KiB、栈至≈0x8402D000”（DRAM 表） | 当前 EAGLE map：image_end=0x8401743c（95,292 B），stack_base=0x84017440，stack7=0x84037440；不是 53 KiB/0x8402D000 | 更新为 **image 95,292 B；8×16 KiB 栈至 0x84037440；到 AOT 0x84180000 的空闲 1,346,496 B** | 影响 AI Arena 余量论证的精确性；1 MiB Arena 仍可用但前后空隙数字需改 |
| T5-09 | “npu_dma 12 MiB 已被 mt76 占约 10.7 MiB，余约 1.3 MiB” 直接当 v2 事实 | 机制在本地源码可证（`mt76/npu.c:481 dev->dma_dev=npu->dev`；mt7996 从 npu_dev 做 coherent 分配），但 10.7 MiB 来自外部 6.18.55/7.3-rc6 RFC 的 16 MiB pool 测试，非本机 7.4-rc4 实测；本地 mailbox 仅 2 KiB、flow stats 关闭 | 标 **【B：源码机制 + 外部测量；本机待复核】**；v3 若要扩大 npu_dma 表，先测 `/sys/kernel/debug/dma`/`/proc/meminfo` 与 SWIOTLB；把 16 MiB pool 作为 RFC 备选 | 不能把 1.3 MiB 写成精确实测；DTS pool 12 MiB 是否足够需 HIL |
| T5-10 | 把 EIP-93 仅当“是否服务用户态 TLS 待测”，资源账本完全不提 | 实际：XR1710G 已启用并加载 `inside-secure-eip93`（dmesg 有 probe）；支持 AES/DES/3DES CBC/CTR/ECB、authenc、MD5/SHA1/224/256/hmac；priority 1500；**不支持 GCM/ChaCha/SHA-512，不接 kTLS**；XFRM ESP 可用 | v3 在 A53 侧资源表新增 **EIP-93 协处理器**，归入“控制面/内核加密卸载”，明确它不服务 TLS（TLS 归 A53 软件/可能 ARM64 crypto），也不属 NPU | 漏掉一个已启用的硬件卸载引擎；影响 A53 CPU 预算与 IPsec 归属 |
| T5-11 | “IPsec/ESP 由 SOE（ARM/PPE 侧）负责”“闭源固件对 SOE 0 次 MMIO → 归属 ARM/PPE” | 当前 7.4 树无 SOE DT 节点、无 SOE 驱动/补丁；用户态 Path B helper 明写需要尚未合并的 SOE kernel branch，且 precheck 要求 `soe@1fbfa000` 节点；当前唯一实锤加密引擎是 EIP-93 | 把 SOE 改为 **【外部分支/未来能力，待合并】**；当前 IPsec 路径建议写 **XFRM + EIP-93（待实测）**；不要把 SOE 当既成事实 | PPE/NPU 归属矩阵与加密路径需要改写 |
| T5-12 | “NPU 写 FOE 目前是待验证的 P1 研究项，不是既成事实” | 低估已有通路：固件 `hwnat_mail_dispatch` + `sram_set_entry(80 B)` + `ppe_tbl_cmd` + host `foe_commit_entry()` 已能把 host 构造的 80 B 表项写入 PPE entry window，且 `HWNAT_INIT` 配 16K 双 PPE/hash seed；但这是 **host 构造→NPU 执行**，且 flow stats(func4) 未实现 | 区分两件事：**(a) host-API 驱动的 FOE 表项写入已存在（NPU 已参与 PPE 控制面）**；**(b) NPU 自主建流/装表仍不存在，P1 研究应为 (b)**。同时补“flow stats 不可用” | v2 “PPE 独立于 NPU” 的控制面叙述不准确；明确控制面已有 NPU 参与，热路径转发的 PPE 归属不变 |
| T5-13 | 把“STA-QLimit/CoDel、AQM/L4S、FastTable、tunnel_ext”列为现有可利用能力 | 固件实现/占用均在（type41 24 KiB、type140 7.5 KiB、FastTable 16 KiB DRAM），但当前驱动只写 MIB10/11/12/14/15/16/21；MIB13（AQM/QLimit）和 MIB17-20/22/24-29 无内核入口；`CONFIG_DEVMEM=n`，用户态 helper 的 `/dev/mem` 与 `/usr/libexec/npu-moonshot-mib` 均不存在；FastTable 的 host transport README 明写“当前树未提供” | 把上述四项标为 **“固件已实现、宿主 ABI 缺失（dormant）”**；v3 列为“低风险新能力”：加一个只读/受控 MIB debugfs 或 netlink helper 即可启用（先启用 type41/QLimit） | 防止把“已编译”误当“已生效”；也给出最快的新能力落点 |
| T5-14 | “实测空载 99.884%” 作为 clean 档基线 | 7.5 h 窗口内：STA 已关联（connected time 371 s）、iperf3 -s 在跑、npu_rx 队列在动、IRQ 计数增加；只是低负载，不是空载；且 CPU-s×1.35 GHz 不是 cycle 实测 | 改为 **“7.5 h 含 boot/hostapd/关联站/iperf3 的低负载均值：99.884%，H_total≈6.25M 仅作保守上界”**；另设真正 clean 窗口复测 | B0/clean 验收的基线被轻描淡写；需重测 |
| T5-15 | “NPU 主频 800 MHz【实机读数】” | `clock_hz=800000000` 来自固件读 `0x1FA201FC` 后查表 `{800,750,720,600}/div` 的自报，日志无寄存器原值、无墙钟标定；`delay_us` 另硬编码 800 cycles/µs | 标 **【固件自读，待外部标定】**；HIL 用 `mcycle` 对 1 kHz Timer/墙钟做长窗口比对，同时读回 PLL 寄存器值 | 所有 800 MHz 换算（6.4G 槽、3.2 GMAC/s、成本模型）都依赖它 |
| T5-16 | “8×RV32IMAC 峰值 6.4 G 发射槽/s”“INT8 硬顶 3.2 GMAC/s” 当硬结论 | 6.4G 依赖“8×800MHz×1 IPC、单发射”；3.2G 依赖“每 MAC≥2 cycles”；ISA 探针只测了 ISA/缓存，未测 IPC/多发射；源码成本模型只给单条 ALU/branch/load 周期 | 标注为 **【推算模型：1 IPC、单发射、≥2 cycles/MAC】**；把“硬顶”改“模型上限”；用 HPM 计数器/微基准测实际 IPC 与 MAC 周期 | 防止算力/能效承诺建立在未经测量的微架构假设上 |
| T5-17 | “现有约 132 MiB NPU/WiFi 池 = npu_binary+npu_pkt+npu_txpkt+npu_ba+npu_dma”（未含 npu_txbufid、QDMA、ATF） | 这五项恰好 132 MiB（10+44+64+2+12）；但这是“NPU/WiFi 契约池”，不是全部 no-map；还漏 `npu_txbufid` 28 KiB 及 QDMA 48 MiB/ATF 2 MiB | 保留 132 MiB 表述但注明它是 NPU/WiFi 六节点之和（+28 KiB）；总 no-map 另记 182.08984375 MiB | 账本口径不混 |
| T5-18 | “AI Arena 1 MiB 在 2 MiB 内由栈后/AOT 前间隙推断可用” | 地址确空闲（见 #23），但固件/驱动**尚未实现**任何 arena 结构、header、invalidate/CRC ABI；且当前 image/栈实际占至 0x84037440（非 0x8402D000），arena 起点 0x84040000 与其间仅剩 35,776 B | 在 v3 继续作为**设计预留**，但在 P0 前加“写读回环 + 无碰撞断言”HIL；把“已可用”改“地址空闲、实现待做” | 避免把设计地址当已交付能力 |
| T5-19 | “用户态 TLS 由 A53 完成，EIP-93 是否服务用户态 TLS 待测” | kTLS AES-GCM/ChaCha20 所需算法 EIP-93 不具备；`CONFIG_TLS_DEVICE=y` 只是内核开关，无 netdev tlsdev 绑定；`CRYPTO_USER_API_*` 全关使 AF_ALG 也不可用 | 改为 **“EIP-93 不服务 kTLS 硬件卸载（无 GCM/CCM/ChaCha/SHA-512、无 tlsdev），仅可经内核 crypto API 服务 ESP/哈希；用户态 TLS 仍走 A53/ARM64 crypto”** | 修正 v2 §6.3/§8.5 的待测项 |
| T5-20 | v2 引用 “`airoha_npu.c.new`/driver 等” 作为证据；并隐含 `npu-moonshot` 用户态即可控制 MIB/QLimit | `npu-moonshot` 包依赖的 FastTable transport 不存在、SOE branch 未合并、`CONFIG_DEVMEM=n` 使 AQM/FastTable/AOT 直接 MMIO 路径失败；本地 `/dev/mem` 不存在 | v3 的前置条件列表加入：**内核 DEVMEM/MIB helper、FastTable transport、SOE 分支**；不要以未落地 helper 作现有能力证据 | 防止实施阶段才发现控制路径不通 |

---

## 3. 新发现的可用能力 / 隐藏资源 Top 10

1. **EIP-93 硬件加密协处理器（已启用，v2 基本漏掉）**
   证据：`an7581.dtsi:732-737`；`an7581-gemtek_xr1710g-ubi.dts:56-62`；`an7581.mk:120-129`；内核 `.config:965-966,4146-4148`；`live2_dmesg_log.txt:6`（probe 成功）。
   能力：AES/DES/3DES 的 ecb/cbc/ctr/rfc3686(ctr) skcipher；authenc(hmac(md5/sha1/sha224/sha256), cbc(aes)/ctr(aes)/cbc(des)/cbc(des3)) aead；md5/sha1/sha224/sha256 及 hmac ahash；priority 1500；小包有 SW fallback。
   边界：无 GCM/CCM/ChaCha20/SHA-512，无 TLS netdev offload，仅内核 crypto API 消费者（XFRM/ESP、内核哈希、可能的 dm-crypt）。
   建议：v3 将 EIP-93 纳入 A53 侧算力/功耗账本；HIL 用 IPsec ESP 吞吐与 `/proc/crypto` 验证实际命中。

2. **HWNAT_API：NPU 已在 PPE 控制面写 FOE 表项**
   证据：`npu_ppe.c:844-1049`（80 B 拷贝到 0x1FB50F20/0x1FB51F20、`ppe_tbl_cmd`、INIT/DEINIT/API）；`npu_ppe.c:406-470`（16K、双 PPE、hash seed）；驱动 `airoha_npu.c:1266-1387`、`airoha_ppe.c:1062-1140`。
   价值：host 构造的 FOE 表项经 NPU mailbox 写入 PPE，链路已通；可做“批量表项提交/一致性校验”，并作为 P1“NPU 自主装流”的复用底座（但 flow stats func4 未实现、`CONFIG_NET_AIROHA_FLOW_STATS=n`）。

3. **FastTable（16 KiB DRAM + mailbox q5/func6 + seq doorbell）**
   证据：`npu_fasttab.c`/`npu_fasttab.h:18-23`；`npu_regs.h:338-353`；`npu_mbox.c:146-149`；`npu_abi` MIB17-20/28/29。
   价值：已不占 SRAM（搬到 0x841A7400），带 ACL/DIRECT/SYN-cookie 语义与命令环证据；当前缺 host transport，补一个内核/用户态传输即可启用（比重新在 SRAM 造表便宜）。

4. **tunnel_ext type140（7.5 KiB，32 模板 + 96 flows）**
   证据：`npu_sram.c:349-353`（type140 0x1E00）；`npu_config.h:166-171`；`npu_internal.h:977-992`（MIB22/24-27 命令/能力/ACK，GRE/Geneve/QinQ/MAP-T/DS-Lite/6rd/Ch3 frag）；`npu_tunnel_ext.c` 实现。
   价值：AN7581 上“贴线”塞入的扩展隧道能力，零新增 SRAM；宿主 ABI 需经 MIB22/24-27（当前驱动未用），是 v3 “扩展隧道”最现成的能力。

5. **AN7581 EAGLE 的 type41 紧凑 STA-Q/QLimit（24 KiB，已编译已分配）**
   证据：`npu_config.h:161-171`；`npu_sta_q.c:161-335,351-378`（STA_Q_LIMIT=8192、DELAY=10 ms、MIN_Q=64、SMALL=256）；`npu_sram.c:47-64`（EAGLE tail 0x6F060=type41、0x75060=type140）；live `sram_used=487,008` 与含这两块的布局吻合。
   边界：`sta_q_decide` 需 MIB13 flags（default 0）；当前无可用 MIB transport（DEVMEM=n、无 kernel helper）。这是**反驳“AN7581 放不下 QLIMIT”的本地证据**（在 24 KiB 代价下放进了，但宿主未接）。

6. **npu_dma 12 MiB 的实际占用与角色（不是 10.7 MiB 全空闲）**
   证据：`an7581.dtsi:62-69`；`airoha_npu.c:3360-3375`（8×256 B mailbox=2 KiB；flow stats 关闭）；`mt76/npu.c:481`（mt76 全部 coherent 分配走 npu->dev）；`mt76/mt7996/npu.c:560-590`（≥1.25 MiB 预分配示例）；外部 RFC 10.7 MiB。
   价值：残余约 1.3 MiB（外部估算）可做小型表/ring，但新增前必须实测；**12 MiB 池太紧，RFC 建议 16 MiB 级**；若扩容需在 DTS 增 pool 并确保在低 1 GiB 窗内、无 SWIOTLB bounce。

7. **真正空闲的地址/内存间隙（精确）**
   - AI Arena 候选 0x84040000–0x84140000（1 MiB）**地址空闲但未实现**；
   - 0x84037440–0x84040000 = 35,776 B；0x84140000–0x84180000 = 256 KiB 护栏；
   - 0x841ACA00–0x84200000 = 341,504 B（333.5 KiB）；
   - Data SRAM EAGLE 0x3E902960–0x3E904000 = 5,792 B；
   - npu_binary 2 MiB 之外的 8 MiB（0x84200000–0x849FFFFF）未验证取指/数据；测试前不得与 AI Arena 混用。
   价值：v3 的“容量账”应把这些显式列成候选，而不是一句“Data SRAM 已满/SRAM 无空间”。

8. **Timer2/Timer3 + 未枚举 PLIC 源 + HPM 计数器**
   证据：`npu_globals.c:25-46`（AN7581 timer IRQ 18/19/20/21，Timer2/3 未用）；`docs/platform.md:41-77`（192 源，已注册仅 ~10 个）；`docs/platform.md:135-139`（`mhpmcounter3/4` 与事件 CSR 存在但事件为 0）；`npu_op.c:34-47` 说明 Timer1 已被 AOT 用。
   价值：Timer2 可经 PLIC 源 20 注册到 Hart6 做 1 kHz 采样（v2 说的“路由待验证”实际只需 plic_register_isr，风险低但需实测）；Timer3/源 21 备用；HPM 可用于全 Hart 剖析与 IPC 标定。

9. **主机已可用的 TR-471 / W3 / eMLSR / telemetry 控制面**
   证据：驱动 debugfs `selfheal`(0644)、`tr471`(0600)、`telemetry/hist`(0400)、`emlsr`(0444)、`reload`(0200)、`ndbg`(0400)（`airoha_npu.c:3386-3416`）；`tr471` 驱动实现配置校验/模板重叠检查/issue（`airoha_npu.c:2106-2690`）；`W3` 事件与 eMLSR 更新 API（`npu_w3.c:243-612`；驱动 992-49）。
   价值：TR-471 可当自源帧发生器做 HIL（需先 HIL 验证实际发包）；W3 提供了 Q8 事件环/通知与唯一 BYPASS 策略；v3 可把它作为“可观测/自测量”的现成入口。

10. **可被快速激活的“休眠固件能力”清单（同一入口问题）**
    证据：`npu_main.c`（Hart5 HAR5/Hart6 OPR6 循环）、`npu_mbox.c:146-160`（FastTable q5、HWNAT、AOT q6）、`npu_config.h:145-192`、`npu_regs.h` 的 MIB 表、driver grep MIB13/17-29 为空、`CONFIG_DEVMEM=n`。
    含义：AQM/L4S、STA-Q/QLimit、FastTable、tunnel_ext、W3（部分已接）、AOT（仅 status 工具）在固件中都有实现；当前镜像只把 W3/emlsr/TR471/telemetry 接到了 debugfs。**新增一个受控的 MIB/MIB13+17-20+22-27 debugfs 写入口（或内核 netlink）即可一次激活多项能力**——这是比“再加表”更便宜的资源（无需新 SRAM，type41/40 已占尾窗）。
    注：AOT 的完整命令入口还需核对驱动是否暴露（当前仅用户态 status/transport 钩子）。

---

## 4. 仍需 HIL 验证清单

按优先级（P0 = 决定 v3 架构；P1 = 决定验收；P2 = 优化）：

**P0（先做，RAM-only、可回滚）**
1. `/proc/meminfo` 实测：MemTotal/MemFree/MemAvailable/Cached；`dmesg | grep -i -E "Memory:|swiotlb|software IO TLB"`；确认 XR1710G 的 MemTotal≈1,822 MiB 与 SWIOTLB 位置/大小。
2. CPU 运行态：`cat /sys/devices/system/cpu/cpu0/cpufreq/{scaling_governor,scaling_max_freq,cpuinfo_cur_freq,scaling_available_frequencies,boost}`；确认 4 核实际频点（启动 1.2 GHz → init 后 1.35 GHz？）、performance 默认 governor、1.4 GHz 禁用。
3. L2 真值：启动日志 `L2C_type:256K_L2C+256K_SRAM`/`L2U 256 KB` 与 DTS 512 KiB 冲突；用内核启动日志/sysfs（若可用）/微基准三选二确认。若确为 256 KiB，更新 DTS `l2-cache` 与 v3 A53 预算。
4. Data SRAM 别名写读测试（关闭/迁出 W3 的 RAM-only 构建，canary 写入 0x3E908000，读 0x3E900000），确认 64 KiB 还是 32 KiB 可用。
5. NPU 时钟标定：读回 `0x1FA201FC` 原始值；用 Timer0/墙钟或 host 时间戳测 `mcycle` 增量，验证 800 MHz；同时检查 `delay_us` 硬编码 800 cycles/µs 的误差。
6. AI Arena 1 MiB 写读回环（0x84040000–0x84140000）与栈顶/镜像边界确认；再测 0x84200000–0x849FFFFF 的 8 MiB 写读与取指跳转（E1）；确认无 trap、无 TR471/tlm 被踩。
7. `npu_dma` 实际分配：读 `/proc/meminfo`、SWIOTLB 日志、mt76 队列/RRO 初始化日志；尝试在 12 MiB 池内再 `dma_alloc_coherent(npu->dev)` 测最大可用块（估计 ~1.3 MiB）；按 RFC 做 16 MiB pool 对照，测 WiFi TX 吞吐是否受 SWIOTLB bounce 影响。

**P1（决定控制面/能力激活）**
8. 写 MIB13（通过受控 debugfs/MIB helper，而非 /dev/mem）使能 AQM/STA-Q：检查 type41 中 sent/done/aqm/probe 计数、QLIMIT 丢包/ECN 行为；同时核对上游作者“7581 放不下 QLIMIT”与本地 487,008 B 布局的冲突（本地证据支持“已塞进但未启用”）。
9. 写 MIB17-20/28/29 + q5/func6 启用 FastTable：核对 16 KiB DRAM slab、ACL/DIRECT/SYN-cookie、命令环 seq doorbell；需要先补齐 host transport。
10. 写 MIB22/24-27 启用 tunnel_ext：核对 32 模板/96 flow、GRE/Geneve/QinQ/MAP-T/DS-Lite/6rd/Ch3 分片；验证 type140 7.5 KiB 不越界。
11. HWNAT_API 实测：(a) host 构造 FOE 表项经 NPU 写入并验证转发命中；(b) flow stats func4 返回未实现、确认 `CONFIG_NET_AIROHA_FLOW_STATS=n`；(c) `sram_set_entry_to_zero(16384)` flush 耗时与 mailbox timeout。
12. EIP-93：`cat /proc/crypto | grep -A6 eip93`；配置 ESP（AES-CBC+SHA256-HMAC）测吞吐/CPU%，与软件 crypto 对比；确认 GCM 走软件；确认无 tlsdev。
13. TR-471 自源帧：host debugfs 写 `start` 模板/rate/patches，确认 Bridge 实际发包、NPU 侧不 trap、测试模式与生产转发仲裁；注意 `live2_npu.txt` tr471 全 0。
14. W3 BYPASS：MIB14 注入 Hart6 stall → 期望 BYPASS；注入 Hart4/5/7 stall → 期望 NONBYPASSABLE + host WDT reload；确认恢复时间 263–463 ms 与 8 Hart/PPE/WiFi 恢复一致性。
15. PLIC 扫描：读 0x0C001000+ pending/priority，对空闲源做 default ISR 测试；Timer2（源 20）注册到 Hart6 验证采样；mhpmevent3/4 标定 cache miss/branch。

**P2（验收/预算校准）**
16. 真正 clean idle（无 STA/iperf/hostapd 管理流量）+ `/proc/stat` 60s 重测；用 `perf stat -a -e cycles` 或 mcycle 重新给 H_total，而不是 CPU-s×1.35 GHz。
17. A53 IPC/INT8 基准：RV32 侧 `mcycle`/`mhpmcounter` 测 MAC 周期；A53 侧 NEON microbench，确认 0.1–0.23 GMAC/s 与 10.8–21.6 GMAC/s 的估算是否成立。
18. 6.4 G 发射槽/单发射验证：微基准测 taken branch/load-use/mul 延迟与 IPC；如实际多发射或更低 IPC，重算 v3 算力模型。
19. 内核配置前置：为 PSI（若保留 PSI 门禁）、CPU_IDLE、DEVMEM/MIB helper 做配置评估；确认 CONFIG_CPU_IDLE=n 下“深睡 30 s”不可执行。
20. 页缓存/内存压力：按实测 MemTotal 重算 B10 阈值（clean page cache≥50%、MemFree≤~55 MiB、MemAvailable≥300 MiB），并跑 stress-ng/OOM 演练；观察 LRU_GEN 与 SUnreclaim 行为。

---

## 5. 可复现命令

```bash
# 1) DTS 保留内存逐项求和（结果：190,935,040 B = 182.08984375 MiB）
python3 - <<'EOF'
vals={'atf':0x200000,'npu_binary':0xa00000,'ramoops':0x10000,'qdma0':0x2000000,
      'qdma1':0x1000000,'npu_dma':0xc00000,'npu_pkt':0x2c00000,'npu_txpkt':0x4000000,
      'npu_txbufid':0x7000,'npu_ba':0x200000}
s=sum(vals.values()); print(s, s/1048576, hex(s))
EOF

# 2) 关键 DTS 事实
grep -nE 'opp-hz|turbo-mode|l2-cache|cache-size|no-map|reg = <0x0 0x8|npu:|npu@1e900000|crypto@1fb70000|memory-region' \
  target/linux/airoha/dts/an7581.dtsi target/linux/airoha/dts/an7581-npu-wlan.dtsi \
  target/linux/airoha/dts/an7581-npu-mt7996.dtsi target/linux/airoha/dts/an7581-gemtek-common.dtsi

# 3) CPU 频点/boost（配置与脚本）
cat target/linux/airoha/an7581/base-files/etc/config/cpufreq
sed -n '1,90p' target/linux/airoha/an7581/base-files/etc/init.d/cpufreq-tuning
sed -n '60,80p' target/linux/airoha/patches-7.4/940-pmdomain-airoha-Add-Airoha-CPU-PM-Domain-support.patch

# 4) 内核配置门禁（需在构建树根目录）
C=build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config
grep -nE 'CPU_IDLE|SUSPEND|PSI|SCHED_AUTOGROUP|DEFAULT_GOV|GOV_ONDEMAND|TRANSPARENT_HUGEPAGE|CONFIG_CMA|ZRAM|ZSWAP|LRU_GEN|SLUB|HZ=|MEMCG|TLS=|TLS_DEVICE|EIP93|DEVMEM|SWIOTLB|FLOW_STATS|NO_HZ' "$C"

# 5) 固件 map / 大小（当前 ClankerNPU 构建）
M=.npu-moonshot-tmp/ClankerNPU/build/AN7581_MT7996_eagle/firmware.map
grep -nE '__image_end|__data_end|__bss_end|__stack_base|__stack7|__op_scratch_start|__sram_priv_start' "$M"
ls -l .npu-moonshot-tmp/ClankerNPU/build/AN7581_MT7996_eagle/npu_rv32.bin \
      .npu-moonshot-tmp/ClankerNPU/build/AN7581_MT7996_eagle/npu_data.bin

# 6) 实机日志关键行
grep -nE 'sram_allocs|sram_used|clock_hz|packets:|recovery_ok|last_recovery_ms' .npu-moonshot-tmp/live2_npu.txt
head -8 .npu-moonshot-tmp/live2_head.txt
sed -n '1,15p' .npu-moonshot-tmp/live2_series.txt
sed -n '1,12p' .npu-moonshot-tmp/live2_dmesg_log.txt

# 7) EIP-93 运行时与算法
D=build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/crypto/inside-secure/eip93
grep -n 'cra_name' $D/eip93-cipher.c $D/eip93-aead.c $D/eip93-hash.c
grep -n 'EIP93_CRA_PRIORITY\|SW_MAX_LEN' $D/eip93-main.h $D/eip93-cipher.c
grep -n 'eip93\|crypto' .npu-moonshot-tmp/live2_dmesg_log.txt

# 8) HWNAT/PPE 源码定位
sed -n '405,470p;700,780p;844,1049p' .npu-moonshot-tmp/ClankerNPU/npu_ppe.c
grep -n 'ppe_init\|ppe_commit\|foe_commit_entry\|ppe_stats_setup\|flush_sram_entries' \
  build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/airoha_npu.c \
  build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/airoha_ppe.c

# 9) 驱动 MIB/能力入口核对
grep -n 'REG_CR_NPU_MIB\|MIB(' build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/airoha_npu.c
grep -n 'debugfs_create' build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/airoha_npu.c
grep -n 'CONFIG_DEVMEM\|CONFIG_STRICT_DEVMEM' build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config

# 10) mt76 用 npu->dev 的 DMA 池
grep -n 'dev->dma_dev = npu->dev' build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/wireless/mediatek/mt76/npu.c
grep -n 'dmam_alloc_coherent' build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/wireless/mediatek/mt76/mt7996/npu.c

# 11) 实机运行时（在 XR1710G 上，串口/SSH）
# cat /proc/meminfo; cat /proc/uptime; head -5 /proc/stat
# cat /sys/devices/system/cpu/cpu0/cpufreq/{scaling_governor,scaling_max_freq,cpuinfo_cur_freq,scaling_available_frequencies}
# cat /sys/devices/system/cpu/cpufreq/boost
# dmesg | grep -iE 'eip93|swiotlb|Memory:|L2|cpufreq|npu'
# ls -l /dev/mem 2>&1; cat /proc/crypto | grep -E 'eip93|authenc|hmac\(sha256\)|gcm\(aes\)' | head -40
# for f in stats ndbg selfheal emlsr telemetry hist tr471; do echo "== $f"; cat /sys/kernel/debug/airoha_npu/$f 2>&1 | head -60; done
```

---

### 审计结论（一句话）

v2 的硬件拓扑、Hart 分工、Buffer SRAM 487,008 B/余 4,512 B、no-map 总和 182.09 MiB、idle 算术和 8-Hart W3 分工大多经得起核对；但**内存基线（MemTotal、L2、Data SRAM 占用、Image/栈边界）、CPU 深睡/PSI 前提、npu_dma 10.7 MiB 的本机证据、800 MHz 的实机性质、NPU 写 FOE 的既有通路、AQM/QLimit 的“可启用”状态，以及 EIP-93 这一真实硬件引擎**都需要在 v3 中修正或降级。最高优先级是：先做 MemTotal/L2/Data-SRAM 别名/800 MHz/npu_dma（mt76 coherent 池）的 HIL，再据此重算 v3 的资源账和验收阈值。
