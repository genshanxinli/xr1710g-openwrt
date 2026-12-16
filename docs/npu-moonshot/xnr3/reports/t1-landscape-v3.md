# T1 · XR1710G NPU 利用方案全景 v3

> 硬条件：Gemtek XR1710G（Airoha AN7581，4×Cortex-A53，默认四核上限 1.35 GHz，2 GB DDR，8×RV32IMAC NPU，MT7996E Wi-Fi 7，双 10G RTL8261BE）。
> 对象：在现有基线 `docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md`、`reports/r1-landscape.md`、`reports/r1b-hardware-1p35g-2g.md` 之上独立扩展；只写本文件，不改其他文件，不 commit。
> 证据口径：【已核实】= 本仓库源码、DTS、内核配置、构建产物或实机日志可直接查；【已有 PoC】= ClankerNPU/LibrANPU/社区在 AN7581/AN7583 已有实现；【待实测】= 代码/配置存在但 XR1710G 尚未 HIL；【推测】= 无实现、只有设计设想；【证伪】= 与硬件/源码事实冲突。
> 角色口径：直接＝NPU 固件自身逐包或按事件执行；协同＝NPU 提供状态/事件/表项，ARM、PPE、SOE、WiFi 固件或外部引擎完成主体；不适用＝该能力属别的硬件或与 NPU 无关。 角色格出现组合（如“协同/不适用”“直接/协同”）时，首个为主角色，其次为共同参与方；仅“不适用”表示与 NPU 无关。

## 0. 核心结论

1. **规模先校准：r1 标称“12 类 58 条”，实际表内编号为 77 条**（A10+B8+C7+D5+E7+F5+G6+H4+I6+J7+K6+L6）。按状态列统计为：39【已核实】、16【已有 PoC】、7【待实测】、11【推测】、4【已核实：不可行/不成立/不适用】。“58”未在 r1 内给出可复现口径；v3 用显式集合计数，不沿用该数字。本版共 **18 类 153 条**，其中 r1 的 77 条全部保留映射（含重复项与证伪项），新增 76 条跨硬件/主机/2 GB/校准条目。
2. **EIP-93 是板载独立密码引擎，不属于 NPU 能力**：XR1710G DTS 释放其时钟/复位并 `status = "okay"`，内核 `CONFIG_CRYPTO_DEV_EIP93=m` 且镜像打包 `kmod-crypto-hw-eip93`。驱动只登记 AES/DES/3DES 的 ECB/CBC/CTR（含 `rfc3686(ctr(aes))`）与 `authenc(hmac(md5/sha1/sha224/sha256), cbc(aes)/rfc3686(ctr(aes))/cbc(des)/cbc(des3_ede))` 及 MD5/SHA1/SHA224/SHA256/HMAC；**没有 AES-GCM、CCM、ChaCha20-Poly1305，也没有 `tls_dev_ops`**。本树 `kTLS` 仅支持 `gcm(aes)`/`ccm(aes)`/`rfc7539(chacha20,poly1305)`/SM4/ARIA，因此 **kTLS/TLS 1.3 走不了 EIP-93**；EIP-93 的现实落点是 **ESP 的 AES-CBC/CTR + HMAC 路径**，且内核对 <256 B（AES-128 为 <512 B）请求回落软件，性能与净收益待实测。WireGuard（ChaCha20-Poly1305）留在 A53 NEON/ARCH 实现。
3. **SoC 边界必须写清**：NPU 闭源固件对 SOE `0x1FBFA000` **0 次 MMIO**；PPE FOE 为独立硬件（AN7581 双 PPE 各 8192 条，共 16K，PPE1 条目从 `0x2000` 起）；WiFi RRO/BA/eMLSR 状态在 MT7996E 固件/芯片内，NPU 通过 PCIe 窗口取描述符；TRNG 为 `rng@1faa1000`（`CONFIG_HW_RANDOM_AIROHA=y`，GIC_SPI 35）；WED 驱动源码在内核树但本配置未启用、DTS 无节点，XR1710G 走 NPU 路径而不是 WED；xPON DBA 是 AN7583 专用（`HAS_DBA`），AN7581 仅有 core3 每 300 ticks 的 `xpon_license_check`。**上游公开状态**：Airoha 官方把 AN7581 定位为 4×A53 + 8 核 RISC-V “Xessor”（网络处理器 + Wi-Fi 加速器），未公开 AI/遥测用例；上游已有 `airoha_eth` flowtable hw offload（2025-02）、NPU 平台驱动（2025-03）、NPU WLAN 回调（2025-07）、PPE RX WLAN offload（2025-08）；上游 NPU 首先是 **PPE 表的配置/采集通道**（“airoha_eth driver configures and collects data from the PPE module via … NPU”），有线流量走 PPE，只有 Wi-Fi 转发才走 NPU；SOE 仅 2026-06 RFC（未进 net-next，社区 W1700K 实测隧道模式 IPsec 约 5 Gbps）；mt76 NPU offload 从 2025-07 RFC 演进到 2026-01 v2 17 补丁；2 GiB 板 NPU coherent pool 提案 16 MiB（实测落 `0xbf000000–0xbfffffff`，mt76 环/RRO/TXD 约 10.7 MiB）仍属 RFC。详见 `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` 与第 21 节。
4. **源码与文档存在需要改判的分歧**：`npu_config.h` 在 AN7581+EAGLE 下定义了 `HAS_FAST_POLL`、`HAS_ID_BATCH`、`HAS_ASYNC_COPY`、`HAS_CACHED_TXDONE`、`HAS_EAGLE_TX_JUMBO`，而 `docs/wifi-eagle.md` 仍写“Without HAS_FAST_POLL (AN7581)”“HAS_CACHED_TXDONE (AN7583)”; r1 A5 的 −24%~−26% 实测来自 AN7583，不可直接算作 AN7581 实机收益，但代码路径确实已编入 AN7581。另有 `HAS_EAGLE_STA_QLIMIT` 仅 AN7583，而 AN7581 走独立紧凑路径 `HAS_AQM_STA_7581`（type41 24 KiB）；r1 C3 将两者混称。
5. **主机侧已有一批可替代/竞争的硬件与可编程能力，NPU 方案必须避开重复造轮子**：本地补丁已含原生 XDP（`992-41`）、PPE priority/DSCP（`992-31`）、GDM4/CDM1 TX QoS shaping（`992-45`）、flow-hash TX 与批量完成（`992-27`）、NAPI/coalesce（`992-28`）、USXGMII eye monitor（`992-43`）；设备包含 `kmod-tls`、`kmod-sched-cake`、`kmod-sched-dualpi2`、`kmod-sched-ets`、`tc-bpf`、`qosify`。注意 `XDP_SOCKETS` 未开，AF_XDP 路径不存在。NPU 的不可替代理由仍只有“帧不到 host、能免拷贝、芯片私有状态”。
6. **AI 微型旁路已被 v3-ai-prune 裁为 0 运行时**：本全景按要求保留“AI/ML 微型旁路”类目作为研究清单，但所有 NPU 侧 AI 条目均标【推测】或【待实测】并注“v3-ai-prune 已裁、不进默认镜像”；不得与 v3 的确定性门禁混写。腾出的 1 MiB AI Arena（`0x84040000..0x84140000`）在 v3 中可按 O8 重新评估用途。
7. **内存口径按实际 DTS 修正，且公开日志有差异**：`no-map` 合计约 **182 MiB**（ATF 2 + `npu_binary` 10 + `ramoops` 0.06 + QDMA0 32 + QDMA1 16 + `npu_dma` 12 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_txbufid` 0.03 + `npu_ba` 2），按 DTS 估算 Linux 可见约 1,866 MiB；但共用 `an7581-gemtek-common.dtsi` 的 W1700K 公开启动日志为 `Memory: 1865476K/2095100K available … 226180K reserved`（可用约 **1821.8 MiB** / 总物理 2046 MiB），与 DTS 账本存在差额，需以 XR1710G 实机 `meminfo` 复核。r1b 的“72 MiB 预留、1,976 MB 可用”已被 v2 附录 A #14 修正，v3 不再使用。NPU 可支配的 pinned 区仍只有约 22 MiB（`npu_binary` 10 + `npu_dma` 12），且其中约 10.7 MiB 已被 mt76 环/RRO/TXD 占用；上游 RFC 的 16 MiB coherent pool（`0xbf000000–0xbfffffff`）**与 N6 的 `0xBC000000–0xC0000000` 重叠 16 MiB**，N6 若保留只能避让或改用该 RFC 方案，二者都属【待实测】。
8. **实机现状没有新的性能数据**：`live2_npu.txt` 显示 25 块、`sram_used=487,008`、`clock_hz=800000000`、8 hart 有循环标签、`packets rx=0`、`wdt_events=0`、`recovery_ok=4`、`last_recovery_ms=457`。因此本报告所有“收益”均为机制性判断或由同族/邻型号实测外推；在补 HIL 前不可写成 XR1710G 已达成。
9. **最值得优先补证的新增/改判项**：EIP-93 的 ESP 净收益与 kTLS/TLS 1.3 不可用定论（P1/P2）；AN7581 实际编入的 microarch 宏与文档不一致（A3/A5/A4）；AN7581 紧凑 AQM vs AN7583 QLimit（C3/C10，作者公开称 7581 放不下 QLIMIT，与本树 `HAS_AQM_STA_7581` 需实机对账）；主机 XDP/PPE QoS 与 NPU AOT 的职责边界（F6/Q1/Q2/C9）；1 MiB AI Arena 腾退后的归属（O8）；host-pinned 8–32 MiB、8 MiB `npu_binary` 余量及上游 16 MiB coherent pool 的取舍（O1/O2/O4/O7）；W1700K 日志与 DTS 的 L2（256K L2C+256K SRAM vs 512K）和 MemTotal 差异（§1 基线）。
10. **不把 NPU 写成万能加速器**：加密走 EIP-93/SOE/A53，Wi-Fi PHY/CSI/波束赋形在 MT7996E 固件与射频侧，PON DBA 属 AN7583/主机侧，通用大表/抓包/容器/小模型在 A53+2 GB；NPU 只保留 Bridge 4-Patch、Wi-Fi 描述符驻留路径、AQM/L4S/ACL、遥测、AOT 与自愈。
11. **上游 flowtable 语义直接约束“CPU=0”宣传**：nf_flowtable 文档明确前若干包仍可能走软件流表直到 workqueue 异步下发硬件，且流表是缓存，目的 MAC/出接口变化会 stale； Linux 用 `[OFFLOAD]`（软件快路径）与 `[HW_OFFLOAD]`（硬件）区分。对应 v3：ZC0 只适用于已建流稳态；首包、建流 workqueue、MLO/eMLSR 切换、PPE/NPU 表老化与重路由都必须计入 CPU 成本，不可写成整机 0 CPU。

## 1. 硬条件与可信基线

| 维度 | 事实 | 证据 |
|---|---|---|
| 主控 | 4×Cortex-A53，默认四核上限 1.35 GHz；DTS 标 L2 `0x80000`=512 KiB，但 W1700K 公开启动日志 `L2C_type: 256K_L2C+256K_SRAM`，有效 L2 缓存可能只有 256 KiB，需 XR1710G 复核；启动 1200 MHz，1.35 GHz 为 turbo/策略上限 | `target/linux/airoha/dts/an7581.dtsi:101-162,258-282`；`docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §1.6/§3.1；r1b:21-24 |
| 内存 | 2 GB；DTS `no-map` 合计约 182 MiB；`npu_binary` 10 MiB、`npu_pkt` 44 MiB、`npu_txpkt` 64 MiB、`npu_ba` 2 MiB、`npu_dma` 12 MiB、QDMA0 32 MiB、QDMA1 16 MiB、ATF 2 MiB、ramoops 64 KiB、npu_txbufid 28 KiB；W1700K 日志 MemTotal/可用约 1821.8 MiB、reserved 226180K，按 DTS 估算约 1866 MiB，需实机复核 | `target/linux/airoha/dts/an7581.dtsi:33-69`；`target/linux/airoha/dts/an7581-npu-wlan.dtsi:11-38`；v2 §6.5；`docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §3.1 |
| NPU 核与频率 | 8×RV32IMAC，裸机 M 态，无 MMU/FPU/向量/加密扩展；`clock_hz=800000000`；PLL 配置寄存器 `0x1FA201FC`，频点表 `{800,750,720,600}` 除分频 | `.npu-moonshot-tmp/ClankerNPU/npu_timer.c:121-139`；`.npu-moonshot-tmp/live2_npu.txt:14-15` |
| Buffer SRAM | 480 KiB；当前 EAGLE 25 块占用 487,008 B，余 4,512 B；4 KiB 守卫后仅 416 B | `.npu-moonshot-tmp/live2_npu.txt:3`；v2 §1.2/§6.5 |
| Data SRAM | 物理 64 KiB，高 32 KiB 别名低 32 KiB，只有低 32 KiB 可独立使用；已满 | `.npu-moonshot-tmp/ClankerNPU/npu_regs.h:276-296`；v2 §6.5 |
| DRAM 布局 | 固件窗 2 MiB（`0x84000000..0x841FFFFF`）；AOT 4×32 KiB `0x84180000..0x841A0000`；TLM `0x841A0000..0x841A4000`；TR-471 `0x841A4000..0x841A5000`；共享窗 `0x841A5000..0x841ACA00`（30.5 KiB）；尾部 341,504 B（333.5 KiB）保留 | `.npu-moonshot-tmp/ClankerNPU/link.ld:108-129`；`.npu-moonshot-tmp/ClankerNPU/npu_regs.h:315-341`；v2 §6.5 |
| NPU 地址窗 | 只可直接寻址 `0x80000000..0xBFFFFFFF`；高 1 GiB 在 NPU 侧别名回低 1 GiB；`npu_dma` alloc-range 到 `0xC0000000` | `target/linux/airoha/dts/an7581.dtsi:62-69`；v2 §1.1 |
| Host Adaptor | 单 GDMA；in ring 208 B、out ring 24 B、各 512 槽；小包线速受单引擎限制 | `.npu-moonshot-tmp/ClankerNPU/npu_hostadpt.c:25-61,96-160`；`docs/wifi-eagle.md:75-140` |
| 成本模型 | ALU 1、取分支 5、SRAM 载入 10、MMIO 40、非缓存 DRAM 73–95、PCIe 寄存器 1460 周期；GDMA 64 B=280 周期、1500 B=4760 周期 | `.npu-moonshot-tmp/ClankerNPU/docs/platform.md:110-125`；`.npu-moonshot-tmp/ClankerNPU/docs/dma.md:82-94` |
| 当前实机 | EAGLE=1，8 hart 全部有循环标签（W3H0/ERXD/ETXF/EC3L/ERFL/HAR5/OPR6/TUNL）；`packets rx=0`；`recovery_ok=4`；`last_recovery_ms=457` | `.npu-moonshot-tmp/live2_npu.txt:3-17,50-60` |
| 主机可编程 | `BPF_SYSCALL=y`、`BPF_JIT=y`、`TLS=m`、`TLS_DEVICE=y`；`XDP_SOCKETS` 未开；原生 XDP 补丁已合入 | `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config:123-126,965-966`；`target/linux/airoha/patches-7.4/992-41-net-airoha-add-native-xdp.patch` |
| 其他引擎 | EIP-93 `crypto@1fb70000` 在 XR1710G 启用；TRNG `rng@1faa1000`；SOE `0x1FBFA000` 0 次 NPU MMIO；WED 未配置；xPON DBA 仅 AN7583 | `target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts:52-61`；`target/linux/airoha/dts/an7581.dtsi:680-736`；`target/linux/airoha/image/an7581.mk:126-127`；`docs/npu-moonshot/phase0-re-diff-report.md:22` |
| 上游 NPU/PPE 状态 | 2025-02 `airoha_eth` flowtable hw offload 并入 net-next；2025-03 Airoha NPU 平台驱动并入；2025-07 NPU WLAN 回调（`airoha_offload.h`）并入；2025-08 PPE RX WLAN offload 并入；SOE 仅 2026-06 RFC（未合并，社区隧道 IPsec 约 5 Gbps）；NPU coherent pool 16 MiB 仅 2026-10 RFC；上游 NPU 定位是 PPE 表配置/采集通道，真正逐包 Wi-Fi 转发才走 NPU | `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §1.3–§1.4、§1.9 |
| 2 GiB NPU 地址窗/coherent pool | 上游确认 NPU 只能寻址 `0x80000000–0xbfffffff`；2 GiB 板 bounce 落到 `0xff6cf000` 会导致 NPU 版本读 0.0/mt76 不绑定；RFC 提议 16 MiB coherent pool，实测 `0xbf000000–0xbfffffff`，mt76 占用约 10.7 MiB | `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §0-6、§1.3；`target/linux/airoha/dts/an7581.dtsi:62-69` |
| XR1710G 上游支持 | OpenWrt main 已于 2026-11-24 合入 `gemtek_xr1710g-ubi`；已知 10G RTL8261BE 可能无链路/掉链（AN7581 USXGMII PCS 偶发 RX 校准失败 “No FBCK Lock”）；设备包固定 `airoha-en7581-mt7996-npu-firmware` | `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §1.6 |
| 社区作者口径 | ClankerNPU 作者公开：AN7581 上 LAN 流量走 PPE，只有 Wi-Fi 流量走 NPU；因 SRAM 不足，QLIMIT 难以用于 7581；当前固件因 ABI 兼容存在低效，计划重写适配上游 mt76 | `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md` §0-8、§1.9；`.npu-moonshot-tmp/ClankerNPU/npu_config.h:110-115`（代码侧 `HAS_EAGLE_STA_QLIMIT` 仅 AN7583，但 AN7581 有本地 `HAS_AQM_STA_7581`，需对账） |

## 2. 分类总览（18 类，153 条）

| 类 | 名称 | 条数 | 核心 NPU 角色 | 主要价值 | 主要阶段 |
|---|---|---:|---|---|---|
| A | Wi-Fi RX/TX/RRO/BA/MLO/eMLSR | 10 | 直接 | 描述符驻留、BA/RRO/队列补给 | P0–P2 |
| B | Bridge/4-Patch/隧道/分片/PPPoE | 10 | 直接 | 零拷贝头改写、隧道/分片 | P0–P2 |
| C | PPE/FOE/QoS/L4S/AQM/ACL/FastTable | 10 | 直接/协同/不适用 | 线速 FOE+L4S/AQM/ACL | P0–P2 |
| D | 遥测/TR-471/测试仪表 | 8 | 直接/协同 | 无中断采样、自测、统一时基 | P0–P2 |
| E | Mailbox/控制面/ABI/事件 | 10 | 直接/协同 | 批量命令、事件聚合、ABI | P0–P2 |
| F | AOT/eBPF/可编程数据面 | 6 | 直接/协同 | 受限可编程策略 | P1–P2 |
| G | 安全协同/过滤/完整性 | 8 | 直接/协同 | 无状态过滤、ICV、写口加固 | P0–P2 |
| H | AI 微型旁路（v3 已裁） | 6 | 直接/协同/不适用 | 仅研究，无默认运行时 | 不做/研究 |
| I | 通用计算/协处理/搬运 | 7 | 直接/协同 | 搬运、校验、常驻看护 | P1–P2 |
| J | 调试/自愈/可靠性 | 9 | 直接/协同 | 现场取证、WDT、锁看护 | P0–P2 |
| K | 特殊/非网络/边界场景 | 9 | 直接/不适用 | BMC、自源帧、许可证 | P1–P3 |
| L | Host Adaptor/DMA/TDMA/队列缓冲 | 8 | 直接/协同 | 批量索引、深环、背压 | P1–P3 |
| M | 电源/时钟/复位/中断/定时器 | 7 | 直接/协同 | 时基、PLIC 发现、IRQ 合并 | P0–P2 |
| N | SmartNIC/DPU 可迁移范式 | 8 | 直接/协同 | RTC、零拷贝、INT、调度 | P1–P3 |
| O | 2 GB/平台扩展/host-NPU 分工 | 8 | 直接/协同 | pinned 页、8 MiB、热片、采样 | P0–P3 |
| P | SoC 其他硬件引擎与职责边界 | 12 | 不适用/协同/直接 | EIP-93/TRNG/SOE/PPE/WiFi/WED | P0–P2 |
| Q | 主机侧可编程/协同栈 | 7 | 协同/不适用 | XDP/tc/nft/kTLS/NAPI | P0–P2 |
| Z | 证伪/不适用/边界 | 10 | 不适用 | 防止越界承诺 | 不做 |

## 3. A 类：Wi-Fi RX/TX/RRO/BA/MLO/eMLSR（10 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| A1 | KITE RX 分类 + BA 重排（r1 A1） | 解析 kite_node 的 wcid/tid/sn/amsdu，生成 28 B BA 表项，按序上桥或释放；N PU 负责 BA 窗口/重排/去重 | 直接 | 已核实 | Hart1/2；BA 表约 67 KB、节点池 70 KB、reorder 约 14 KB | ARM 不做 BA 窗口与重排，慢路径仅剩未绑定流 | 需与 mt76 `SET_WAIT 4`(BA_WIN_SIZE) 语义一致 | P0/P1 |
| A2 | EAGLE rxdmad RX → PPE 直通（r1 A2） | rxdmad 每帧 16 B 描述符；`dst_sel=1` 交 TDMA TX，其余上 host 队列；core0 负责 PPE buffer return ISR（PLIC 95） | 直接 | 已核实 | Hart1；rxdmad ring 1536×16 B、packet queue 12 B×512 | Wi-Fi→LAN 绑定流 ARM 周期≈0 | 依赖 PPE 绑定；host 队列拥塞回退 | P0/P1 |
| A3 | RX ring 补给 + Buffer ID 同步位图（r1 A3） | 每 128 帧推进 cpu idx；type31 位图 12288 bit；`HAS_ID_BATCH` 批量 32；AN7581 使用 `HAS_EAGLE_SYNC` 标记位 | 直接 | 已核实（代码）；实测待 | Hart4；rx buffer ids 12288（AN7552 11200），2 KB/个含 192 B headroom；type31 位图 | 芯片不断流；批量后 mutex13 争用下降 | 源码头 `npu_config.h:91-93,134-136` 对 AN7581+EAGLE 定义批量和 sync；`docs/wifi-eagle.md` 仍称 AN7583，需 HIL 核实 | P1 |
| A4 | TX fast path（host→WiFi，r1 A4） | host in ring→staging→WiFi tx ring；TXP 词写 token<<16；AN7581 支持 `HAS_FAST_POLL`/`HAS_EAGLE_TX_JUMBO`（源码定义） | 直接 | 已核实（代码） | Hart2/3；staging 16 B×512、tx ring 16 B×2048、128 对 4 KB jumbo token | host TX 不经 ARM 协议栈转发；5/6 GHz 分时服务 | 5 GHz 与 6 GHz 同落 WDMA1，双频并发下行可能塌；`docs/wifi-eagle.md:57-63` 与 `npu_config.h:98-100` 不一致 | P1 |
| A5 | TxDone 批量回收 + D-cache 行失效（r1 A5） | 报告走 `0x8xxxxxxx` cached alias，先用 `0xFC2` 失效 64 B 行；每 16 报告推 cpu idx | 直接 | 已核实（代码；实测来自 AN7583） | Hart3；type23 0x400；失效范围为 2 KB 内 | AN7583 实测解析周期 −24%~−26%（14265→10618、10347→7855） | 只对 NPU 不写的行做 invalidate；AN7581 收益未实测；PCIe 寄存器读 1460 周期 | P1 |
| A6 | 三路 MSDU page ring（2.4/5/6 GHz，r1 A6） | ring id 5/6/7 各自描述符基址与状态机；type26 page id 池 0x10；MSDU page bitmap 由 mutex19 保护 | 直接 | 已核实 | type26 0x10；ring 块在 type1 内 | 6 GHz 独立补给，解除 ring6 重入限幅 | 三频状态位与停止/重启期间的 page pool 重置需串行化 | P1 |
| A7 | MLO/eMLSR 停滞观测 + 重路由（r1 A7） | Hart0 每 50 ms 扫 256 槽 eMLSR 表（每槽 32 B），比较 sent/done/BA epoch，经 Q8 事件交 mt76 改道 | 直接 | 已有 PoC | W3 页 0x800、eMLSR 表 8 KiB、wcid map 1 KiB | 对治 mt76 老链路滞留导致整站 TX 锁死 | 需驱动侧 BA 观测；槽 255 保留；24 h HIL 才可默认 | P1/P2 |
| A8 | eMLSR `NO_BA_OBSERVER` 降级（r1 A8） | 驱动不暴露 BA 窗口头时只用 TX-Done 路径，不误报 BA stall | 直接 | 已有 PoC | 同 A7 | 避免假 stall 触发无谓改道 | 依赖 `host_ctl` 位语义与驱动同步 | P2 |
| A9 | Wi-Fi→host 慢路径（r1 A9） | packet queue 12 B×512 → out ring 24 B×512；DMA ch3 拷贝，单段≤1792 B | 直接 | 已核实 | Hart3；type2/3/14/15；GDMA ch3 | 未绑定流/管理帧绕过 ARM NAPI 轮询 | 单 GDMA 引擎≤2.9 Mpps；小包线速不可走此路 | P1 |
| A10 | RRO 会话/间接命令环托管（r1 A10） | `SET_WAIT 24` case 0：128 张 64 KB 表、每表 8 session；case 3 重臂；`GET_WAIT 4` 回物理地址 | 直接 | 已核实 | type1 内 ind-cmd 1536×16 B；会话表在 WiFi 芯片侧 | 无需 ARM 逐会话编程；RRO 丢包可由 24 个计数器观测 | 表地址须物理+窗口内；停止态与 page pool 重置要串行 | P1/P2 |

## 4. B 类：Bridge / 4-Patch / 隧道 / 分片 / PPPoE（10 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| B1 | Bridge 8 通道 + 每段 4-Patch（r1 B1） | 出口描述符 7 词，w3..w6=0xC0000000+(off<<16)+be16，w0 最后写提交；AN7581 8 通道（AN7583 4） | 直接 | 已核实 | 8 通道；type129 包缓存 80 KB；每段≤4 patch | 改头/长度/校验和零拷贝，省 skb 复制与重算 | 通道信用耗尽即失败（`try_egress`） | P0/P1 |
| B2 | VXLAN 封装/解封装（r1 B2） | UDF 1–20 封装、21–40 解封装剥 50 B；模板 128 B/条在 bridge buffer+0x10000 | 直接 | 已核实 | 模板约 8 KB；VXLAN MTU mail id 2 | ARM 0 参与；超 MTU 自动分片 | 模板需先经 mail id 0 写入；每通道信用管理 | P1/P2 |
| B3 | SRv6 encap/end（r1 B3） | UDF 41–48 封装 8 模板；49–56 端点（PSP）；type140 模板与流表 | 直接 | 已核实 | type140 32×192 B 模板 + 96×16 B 流表（0x1E00） | 免去内层再入 IPv6 转发 | 需 `ip sr tunsrc`；隧道扩展占用预算 | P2 |
| B4 | MAP-T / DS-Lite 地址映射（r1 B4） | UDF 65–68，IPv4↔IPv6 头交换，映射表 40 B/条 | 直接 | 已核实 | 映射表由主机下发；约 4 KB | 与 PPE 隧道卸载互补 | MAP-T TCP 有主机侧窗口坑，需 `hw_nat -N 1` | P2 |
| B5 | IP 分片/重组（Ch3，r1 B5） | desc[1] op1 分片，op2 保首片；IPv4 双片复用头、IPv6 构造片头；每通道每协议 1 个重组槽 | 直接 | 待实测 | Ch3；scratch 在 bridge buffer+0xE00 | 根治分片黑洞，省 CPU 分片路径开销 | 需 4-Patch plan-then-commit 与短包边界守卫；单槽会互相覆盖 | P1/P2 |
| B6 | PPPoE/VLAN 长度 patch（r1 B6） | 偏移 0x32/0x36（Session 在 0x30/0x34），禁止移位；len<0x34/0x38 守卫 | 直接 | 已核实 | 无表项 | PPPoE 线速改写，ARM 不碰 | 短包越界回归测试必过（BUG-01） | P0/P1 |
| B7 | 扩展模板/流表 + rewrite4（r1 B7） | mail func 9=ext_tpl、10=ext_flow、11=rewrite4；type140 32 模板+96 流 | 直接 | 已有 PoC | type140 0x1E00（约 7.5 KiB） | 支持自定义 4-Patch 组合（GRE/Geneve/QinQ 外层） | 模板 len≤64、patch 数≤4；SRAM 已贴线 | P2 |
| B8 | GRE / Geneve / QinQ TPID（r1 B8） | 同 B7 路径，仅模板差异 | 直接 | 推测 | 同 B7 | 消除 ARM 封装分支 | 需先定 TPID/协议模板语义；调试成本高 | P3 |
| B9 | 多流并发分片重组（单槽→多槽） | 当前每通道仅 1 个 IPv4+1 个 IPv6 重组槽；扩展为 DRAM 表/页池的 N 槽，按五元组与 IP-ID 索引 | 直接 | 待实测 | 需 DRAM 表/页池；EAGLE 无 SRAM 余量 | 消除多流交织导致的 `pkt loss 1` 与长尾 | 先验证 PPE 分流是否真的交织；表/超时/老化协议未定 | P2 |
| B10 | TTL/hop-limit/校验和“常量对”模板库 | 4-Patch 只能写常量；对常见 TTL 值（如 255/128/64）预计算递减后的 TTL 与 IPv4 增量校验和常量对，按流选择模板 | 直接 | 推测 | 每个模板 2 个 patch 槽；流级模板索引 | 在少数固定 TTL 场景实现零拷贝递减 | 地址任意变化导致校验和不是常量；IPv6 hop-limit 无校验和但流分类仍受限；不可泛化 | P3/研究 |

## 5. C 类：PPE / FOE / QoS / L4S / AQM / ACL / FastTable（10 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| C1 | PPE FOE 双表 16K + HWNAT（r1 C1） | 80 B FOE 表项经 PPE 窗口写入；AN7581 双 PPE 各 8192 条（PPE1 从 0x2000 起） | 不适用（PPE 独立硬件；NPU 仅经 HWNAT API 代写） | 已核实 | PPE 内部 SRAM，不占 NPU SRAM | 绑定流 ARM 周期≈0，10G 线速真正来源 | 与 NPU 流表语义重复、双写冲突；不可把 PPE 功劳记到 NPU | P0 |
| C2 | L4S ECN 标记（Ch1/2，r1 C2） | 每 10 包读队列长度 0x1FB55100/0x1FB57100，超阈(100)打 CE，VLAN/PPPoE 之后定位；Not-ECT 不得 CE | 直接 | 已核实 | Hart5；每端口状态 0x200 | 与 `dualpi2`+`tcp_ecn=3` 联动压低排队延迟 | 仅 ECT(0/1) 可标记（BUG-02）；通道 1/2 信用 | P1 |
| C3 | STA-QLimit / CoDel（r1 C3） | Hart2 记入队时间、Hart3 在 TX Done 结算；limit=8192、delay=10 ms、min_q=64、small=256 B；AN7583 为 `HAS_EAGLE_STA_QLIMIT` | 直接 | 已有 PoC（AN7583）/待实测（AN7581 紧凑路径见 C10） | type41 24 KiB（0x6000），含 sent/done/aqm/probe 四段 | 游戏流 p50 94→31 ms、丢包 23.8%→0.75%（AN7583 实测） | 上游注释明确 AN7583 专用；AN7581 走另一实现，不可混用结论 | P1/P2 |
| C4 | PI2 / DualPI2 概率标记（r1 C4） | `aqm_pi2_step()` + MIB13 开关/epoch；复用 AQM 统计 | 直接 | 待实测 | 无新表，复用 type41.aqm | 比 CoDel 更平滑的队列控制 | 需与 C3/C10 同源统计；AN7581 上尚未压测 | P2 |
| C5 | FastTable 16 KiB + SipHash SYN-cookie + ACL/DIRECT（r1 C5） | 256 B 头 + v4 8 B/v6 20 B 槽、4-way 桶；`ft_classify` 三分支；SipHash-2-4 | 直接 | 已有 PoC | DRAM 共享窗 16 KiB；Hart5 每趟≤32 包 | 高频直连/黑名单在进 ARM 前判定 | Data SRAM/DRAM 窗口紧张；访问非缓存 DRAM 73–95 周期/次；与主机 nft 大表职责边界 | P1 |
| C6 | 通道信用 plan-then-commit（r1 C6） | 每通道 `bridge_chan_ctx` 预留-提交-回滚 | 直接 | 已核实 | 每通道数十字节 | 杜绝半提交导致头部不一致 | 禁止跨通道共享信用 | P0/P1 |
| C7 | 未命中回退 ARM 慢路径（r1 C7） | `try_egress` 失败/算子超时 → `FALLBACK_ARM`，不丢包 | 直接 | 已核实 | 无 | 保证功能正确性优先于极限性能 | 回退路径必须有测试与计数 | P0 |
| C8 | FOE 归属/老化/双写仲裁 | 定义 host API、PPE 老化与 NPU 流表谁建流、谁老化、谁清除；可先做“NPU 只读快照+主机单写” | 协同 | 待实测 | 主机 API/NPU mailbox 少量字段 | 避免 FOE 与 NPU 流表状态分叉、错误放行 | 当前协议未定；NPU 写 FOE 仍是 P1 研究，不是 Tier0 前提 | P1 |
| C9 | PPE QoS priority/DSCP + GDM4/CDM1 整形 | 本地补丁让 PPE 消费 FLOW_ACTION_PRIORITY/DSCP 映射 QID；GDM4 TX QoS 走 QDMA0/CDM1 而不绕回 GDM2；入口整形仍否决 offload | 不适用/协同（PPE/FE 主机硬件） | 已核实（补丁） | 不占 NPU | 主机侧硬件 QoS 可与 NPU L4S/AQM 分层 | 整形端口上的 FOE 停止 FAST_PATH，走 PSE 队列；与 NPU AQM 参数需协调 | P1 |
| C10 | AN7581 紧凑 per-STA AQM（type41） | `HAS_AQM_STA_7581` 路径：type41 0x6000，sent[1024]/done[1024]/aqm[1024]×12 B/probe[1024]×8 B；token→wcid 存在 type28 高 14 位 | 直接 | 已核实（代码）/待实测 | type41 24 KiB + type28 13312×u16 | 在 AN7581 SRAM 内实现每 STA 队列限与 L4S 钩子 | 与 type28 tx_buf_state 共享位域；与 AN7583 QLimit 并非同一实现 | P1/P2 |

## 6. D 类：遥测 / TR-471 / 测试仪表（8 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| D1 | TR-471 / RFC2544 线速发包引擎（r1 D1） | Hart7 测试态机：模板+序号偏移+patch+超时；start/stop/clear 命令页；magic `TR71` | 直接 | 已有 PoC | DRAM 0x841A4000 4 KiB | 脱离外部仪表做 10G/Wi-Fi 自测 | 与业务帧抢占需显式仲裁；TR-471 是 BBF Issue 4 标准 | P2 |
| D2 | 无锁遥测环（r1 D2） | 16 lane×64 记录×16 B，SPSC；Hart6 聚合；非缓存别名访问 | 直接 | 已有 PoC | DRAM 0x841A0000 16 KiB + TLM_CTL 0x400 + TLM_LANE 0x1000 | 逐流延迟/水位零中断上报 | 非缓存别名 0x441A…；记录为 u32 周期，800 MHz 下 5.37 s 回绕 | P1 |
| D3 | 丢弃原因/水位/直方图（r1 D3） | `tlm_drop/hist/watermark/sample` 原子累加；24 个 `rro_drop` 计数 | 直接 | 已有 PoC | 同 D2 | RRO 丢包原因可定位 | 计数位宽/回绕；采样偏差未标定 | P1 |
| D4 | debugfs telemetry/hist/tr471（r1 D4） | 双读稳定校验 + trylock；主机零轮询读取 | 协同 | 待实测 | 主机侧 | ARM 零轮询读取 | 恢复期间须返回 -EBUSY；与 D5 避免重复定义 | P1 |
| D5 | ethtool/debugfs 基础遥测（r1 D5） | 主机 ethtool/debugfs 统计与 NAPI 参数 | 协同 | 已核实 | 主机侧 | 已有基线可对齐 | 与 992-50 不重复定义 | P0 |
| D6 | 全 Hart PC 采样 + HPM 事件标定 | 空闲 Timer2/3 触发采样，8 Hart PC 写 DRAM 桶；`mhpmevent3/4` 标定 D-cache miss/branch 事件 | 直接 | 待实测 | 8×256×4 B 桶在 DRAM；约 0.04% Hart6 预算 | 把热点/卡死/缓存事件变成可测量 | Timer2→Hart 路由待验证；采样 ISR 必须无锁有界；EAGLE 下不可动 Hart4 | P0/P1 |
| D7 | 采样 pcap 环（DRAM 尾部） | 用尾部 341,504 B 建 1/N 采样环，记录前 96 B 包头和时间戳，配合 TLM 定位丢包 | 直接 | 待实测 | 需重划分共享窗/护栏；DMA_COPY SRAM→DRAM 方向待验证 | 获得真实包头样本而不占主机全量 | 当前尾部为护栏；需新 ABI 与预算；与 AI Arena 腾退（O8）竞争 | P2 |
| D8 | 统一单调时基 + 主机长期归档 | Timer2 1 kHz epoch 对齐 host；每记录加 2 周期；host 2 GB 存 64–512 MB 时序/pcap 环 | 直接/协同 | 待实测 | 每记录 +2 cycles；主机环 64–512 MB | 跨端因果/排队时延分析；解决 u32 回绕 | 无 PTP 硬件时戳；host 全量 pcap 在 10 Gbps 下 256 MB 仅约 0.2 s，必须采样 | P1/P2 |

## 6b. E 类：Mailbox / 控制面 / ABI / 事件（10 条；紧凑 7 列）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| E1 | WiFi `SET_WAIT[34]/GET_WAIT[11]`（r1 E1） | `SET_WAIT` id0–33、`GET_WAIT` id0–10；interface id 在 kite=band、eagle=ring；上游已有 NPU WLAN 回调 ABI | 已核实 | 直接 | P0 | 表长 ≥ 34/11；ring id 语义与上游 `airoha_offload.h` 对齐 |
| E2 | Tunnel mail 12 id（r1 E2） | id0 模板、2 VXLAN MTU、3 SRv6 模板、5 分片 MTU、7 映射表、8 L4S 开关、9/10/11 扩展 | 已核实 | 直接 | P0 | id≥表长须返回 0（E1 越界）；与 L4S/隧道扩展共用 |
| E3 | HWNAT mail 5 id（r1 E3） | INIT/DEINIT/API（80 B 表项写）/统计/L4S；PPE 侧 | 已核实 | 直接 | P0 | 芯片族/封装查表；与上游 PPE flowtable API 重复 |
| E4 | MIB0–31 握手（r1 E4） | 13=AQM、14=fault inject、15/16=W3、17–20/28/29=FastTable、22/24/25/26=隧道；23/31 被闭源占用禁用 | 已核实 | 直接 | P0 | 复用 23/31 会破闭源/驱动兼容；MIB30 未分配（v3-ai-prune 已禁用 AI doorbell） |
| E5 | Q8 notify + W3 事件环（r1 E5） | `CTRL3=(2<<11)+BIT(10)`；12 slot 环 `0x800`；防未确认覆盖 | 已有 PoC | 直接 | P1 | 30 ms 忙等须去除（BUG-07）；ISR 不可阻塞 |
| E6 | 主机 2 µs 指数退避轮询（r1 E6） | 栈本地结构、去 GFP_ATOMIC；上游/本地 `K/992-34` | 已核实 | 协同 | P0 | 与 E1 表长配套；轮询上限与抖动 |
| E7 | 双 HIF PCIe 窗口发布（r1 E7） | `port_type==2`：band0→PCIe0、band1/2→PCIe2；窗口 `0x1FC08030/0x1FC28030/0x1FC48030` | 待实测 | 直接 | P0/P1 | 缺此步 MT7996 描述符环不 DMA；必须 `&0x1FFFFFFF`、禁止 0 地址 |
| E8 | DRAM 批量命令环 + 单 doorbell | FastTable 已验证 doorbell 模式；命令块 64 B×N，带 magic/version/seq/gen/ordinal/CRC；一次 doorbell 处理一批 16–64 条 | 待实测 | 直接 | P1 | DMA 一致性维护、超时/回滚、与现有 mailbox 兼容 |
| E9 | Q8 事件聚合 + drop-oldest | NPU→host 事件先写 DRAM/W3 环；≥64 条或 ≥10 ms 才通知；环满丢最旧并计数 | 待实测 | 直接 | P1 | 事件丢失可观测；不可阻塞数据面；与 E5 复用 |
| E10 | ABI 版本协商 / 服务 manifest | 头中 `abi_version`/generation/功能位、host/firmware 双向校验；不匹配否决启用新服务 | 待实测/推测 | 协同 | P1 | 固件/驱动耦合；上游 NPU 驱动按主线 ABI 演进，需保留回退 |

## 7. F 类：AOT / eBPF / 可编程数据面（6 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| F1 | AOT Mini-eBPF 算子沙箱（r1 F1） | 主机校验+编译为 RV32IMC，写 4×32 KiB DRAM 槽，经 q6/func6 下发 `OP_WORK`；Hart6 执行；≤1024 指令、≤256 B 包头、默认 8000/上限 120000 周期 | 直接 | 已有 PoC | 4×32 KiB DRAM `0x84180000`；OP_SCRATCH 8 KiB | 自定义流识别/策略无需重启固件 | 算子只读包头前 256 B；无 MMU；AOT 与遥测共享 Hart6 | P2 |
| F2 | 每包看门狗 + ARM 回退（r1 F2） | 协作式 `mcycle` 检查 + Timer1/PLIC19 兜底；超时 `FALLBACK_ARM` | 直接 | 已有 PoC | Timer1、trap 向量 | 坏算子不拖死数据面 | 默认 8000/上限 120000 周期；回退路径须压测 | P1 |
| F3 | 槽位热加载/回滚（r1 F3） | `LOAD/SWAP/ROLLBACK/UNLOAD` + OPVF 证书 + CRC；覆盖 [0x0000,0x007C)+[0x0080,0x8000) | 直接 | 待实测 | 128 B 头 + 128 B 证书 | 在线换策略 | ABI 版本需对齐（2.12）；密钥托管未定 | P2 |
| F4 | uBPF/eBPF RV32 直译 JIT（r1 F4） | 解释器常驻，运行时解释字节码 | 直接 | 推测（不推荐） | 解释器 >8 KiB，与 type41/ACK 争 SRAM | 灵活性最高 | EAGLE SRAM 余量 4,512 B；只能走 AOT | P3/不做 |
| F5 | AOT 确定性策略引擎（ACL/QoS/流准入） | 复用 F1 沙箱承载 IBPF 式匹配-动作；输入仅包前 256 B+元数据，输出 DROP/PASS/限速/优先级建议，由既有静态规则 AND 兜底 | 直接 | 待实测 | 复用 F1 槽；每包预算受 8000 周期上限约束 | 策略可编程且确定性，不新增固件功能 | 难以看 L7 载荷；AOT 只适合“帧不到 host”的路径；与主机 nft/eBPF 边界需定 | P2 |
| F6 | 主机 eBPF/XDP 与 NPU AOT 分工 | 主机侧 `BPF_JIT` + 原生 XDP 补丁（`992-41`）处理上送主机的帧/首包/异常；NPU AOT 处理不上送主机的帧；以“帧是否到 host”切分 | 协同 | 已核实（配置/补丁） | 主机侧内存/CPU；NPU 槽 | 避免重复实现；利用 A53 512 KiB L2 与成熟 eBPF 生态 | `XDP_SOCKETS` 未开（AF_XDP 不可用）；原生 XDP 与 LRO 互斥；XDP 仅线性非 LRO 帧 | P1 |

## 8. G 类：安全协同 / 过滤 / 完整性（8 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| G1 | SOE 内联 ESP/IPsec（r1 G1） | SOE 经 Ethernet/QDMA 提交、PPE 绑定 ESP 流、`xfrmdev_ops`/`NETIF_F_HW_ESP`；源码 RFC 2026-06 未进 net-next；社区 W1700K 隧道模式约 5 Gbps | 协同（不占 NPU；ARM/PPE 侧） | 已核实（NPU 0 MMIO）/上游 RFC | 不占 NPU SRAM | 多 Gbps ESP 且 ARM 占用极低 | 仅 RFC、隧道模式、无 GSO_ESP；NPU 对 SOE 0 MMIO，只能间接协同 | P1（上游跟踪） |
| G2 | NPU 外层 4-Patch + SOE 内联串联（r1 G2） | NPU 做 GRE/NAT-T/PPPoE 外层改写，SOE 做加解密；以流元数据/PPE 绑定衔接 | 协同 | 待实测 | 约 12 KiB 会话上下文 | 加密+隧道组合的 ARM 低占用 | 需证明 SOE 对 NPU 可见或纯元数据协同；上游 SOE 仍未合并 | P2 |
| G3 | 无状态 ACL/黑名单/防 DDoS 前置（r1 G3） | FastTable 的 `FT_DOM_ACL_SRC/DST` + SipHash-2-4 SYN-cookie；每源 PPS 桶 | 直接 | 已有 PoC | 16 KiB（与 C5 共享） | 小包洪泛下管理面不被拖垮 | cookie 需两代密钥；常态攻击量主机 nft/dae 可挡；与主机大表分层 | P1 |
| G4 | ICV/解密失败帧处置（r1 G4） | 每 wcid ICV 错误表 type22=0x10008；坏帧在 NPU 侧丢弃，不交 ARM | 直接 | 已核实 | 64 KiB（EAGLE 布局内）；仅 wcid<0x402 | 免去坏帧进 ARM 再丢 | 仅 wcid<0x402 有效；状态同步 | P1 |
| G5 | 算子镜像完整性 OPVF 证书+CRC（r1 G6） | 槽头 128 B 证书 + CRC 覆盖 [0x0000,0x007C)+[0x0080,0x8000)；host 验签、NPU 验 CRC | 直接 | 待实测 | 128 B 证书 | 防未授权热加载 | 密钥托管未定；NPU 不做非对称验签 | P2 |
| G6 | 命令写窗口白名单 / 生产关闭 NDBG 任意写 | 命令面只允许 SRAM/DRAM 共享窗并校验 magic/长度/generation；发布版关闭 NDBG/UART 任意写 | 直接 | 待实测 | 每命令 +5 cycles | 收缩攻击面，防调试口写穿控制段 | 调试便利性下降；需保留一次性授权 | P0/P1 |
| G7 | NPU 镜像签名与版本防回滚 | 在 bootloader/固件加载链验证 NPU 镜像签名与版本；NPU 侧只验 CRC/版本号 | 协同 | 推测/待复核 | 启动时存储/OTP 少量 | 供应链完整性 | 上游是否有 NPU secure boot/OTP 策略未核实；需 host 主导 | P2 |
| G8 | 用 TRNG 做密钥种子/轮换 | 主机从 `rng@1faa1000`（`CONFIG_HW_RANDOM_AIROHA=y`，GIC_SPI 35）取熵，派生 SYN-cookie 密钥/IPsec key；经低频 mailbox 写 NPU 共享页 | 协同 | 已核实（TRNG 节点/配置）/NPU 路径待实测 | 低；密钥页少量 | 改善密钥卫生，避免静态种子 | NPU 直接读 TRNG 无证据；密钥下发需白名单与清零 | P2 |

## 9. H 类：AI 微型旁路（6 条；v3-ai-prune 已裁为 0 运行时）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| H1 | 小 MLP/决策树旁路（每秒级，r1 H1） | Hart6 算子/共享 kernel 做流分类/异常打分；输入来自遥测环；上限约 0.6 G int-op/s（或硬顶 3.2 GMAC/s） | 直接 | 推测（v3-ai-prune 已裁） | 复用 F1/Arena；无实现 | 仅“帧不到 host/需确定性”有位置价值 | 8 KiB D-cache、无 FPU/SIMD；0 实机模型；A53 同模型更快 | 不做/研究 |
| H2 | AQM 参数自整定（r1 H2） | 用 D2/D3 统计回归调 `limit/delay/target` | 直接 | 推测（已裁） | 复用 C3/C10 表 | 免手工调参 | 无稳定基线；A53 可做离线回归 | 不做/研究 |
| H3 | CNN/向量推理（r1 H3） | — | 不适用 | 证伪 | — | — | 无 FPU/无 RVV/无 MAC 阵列 | 不做 |
| H4 | CSI/波束权值处理（r1 H4） | CSI 在 WiFi 芯片内部，NPU 无可见缓冲 | 不适用 | 证伪/推测 | — | — | 无数据源；MT7996E 固件/射频处理 | 不做 |
| H5 | NPU 特征提取器（供主机规则/AI） | NPU 把 eMLSR/TLM/L4S/type41 的聚合特征写事件环，主机 A53 做规则/离线分析 | 协同 | 待实测/推测 | 事件环少量；复用遥测 | 主机免逐包轮询即可拿到数据面特征 | 仅聚合特征；不返回每包结论；v3 下只用于确定性规则/诊断 | P2/研究 |
| H6 | 主机本地 AI/RAG/LLM 边界 | A53 4×1.35 GHz + 2 GB 承担 RAG/embedding/小模型；NPU 不参与 | 不适用 | 强推算（v3-ai-prune 已删设备侧运行时） | 主机 2 GB | 主机侧能力，不占 NPU | v3-ai-prune 0 运行时 AI；1B Q4 仅 1–5 tok/s；无默认镜像 | 不做 |

## 10. I 类：通用计算 / 协处理 / 搬运（7 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| I1 | GDMA 链式搬运（r1 I1） | ch0 host tx/TXD、ch1 TXD→WiFi、ch3 host out；`0x23` 64 B burst；单引擎串行 | 直接 | 已核实 | 单引擎串行；GDMA 64 B=280 周期、1500 B=4760 周期（约 250 MB/s） | 释放 ARM memcpy；64 B 约 2.9 Mpps | 单引擎不可并行；burst 5–7 不搬；小包线速受限于 2.9 Mpps | P1 |
| I2 | 校验和/哈希加速（r1 I2） | IPv4 增量校验和（`npu_aqm.c:171`）、SipHash-2-4（`npu_fasttab.c:133`） | 直接 | 已核实 | 无新表 | 免 ARM 重算 | 仅增量式/短输入可行；完整载荷校验和交主机/PPE | P1 |
| I3 | 常驻看门狗/心跳（r1 I3） | Hart0 50 ms tick，扫 hart1..7 的 `NDBG.beat`；W3 安全点协议 | 直接 | 已核实 | W3 页 0x800 | 主机少一套定时器；现场自愈 | 监控路径不得 printf/取锁；Hart0 自卡靠 host WDT | P0 |
| I4 | SoC 寄存器代理（UART 控制台，r1 I4） | boot UART 源 22 接 `rd AAAAAAAA`/`wt AAAAAAAA VVVVVVVV` | 直接 | 已核实 | 1 hart 低占空 | ARM 宕机时仍可读写 SoC 寄存器 | 可写任意地址，风险高；生产须白名单/关闭 | P2 |
| I5 | 批量文本/规则匹配（r1 I5） | Hart5/6 空闲档做 CIDR/域名后缀匹配 | 直接 | 推测 | 复用 C5 | 相对主机 grep 无明显优势 | 无实际场景；主机 2 GB 大表更合适 | 不做/低 |
| I6 | BMGR 通用对象池（r2 C2） | 用 BMGR 替代软件池 + mutex12/13 | 直接 | 推测/待复核 | 无新表（若硬件存在） | 减少锁争用 | AN7581 无 BMGR（r1 A3）；仅 AN7583 待证 | P3/仅 AN7583 |
| I7 | Bloom 前置过滤（r2 C1） | 在 FastTable DRAM 访问前加 Bloom 位图，减少未命中遍历 | 直接 | 推测 | 需空闲 SRAM（仅 KITE 约 100 KiB） | 降低 ACL 未命中时延 | EAGLE Buffer SRAM 无空间；DRAM 位图又增加访问 | P3/仅 KITE |

## 11. J 类：调试 / 自愈 / 可靠性（9 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| J1 | NDBG 4 KiB 页（r1 J1） | `0x3E906800`：版本、SRAM 用量、每 hart loop/beat/isr/mails/traps/mcause/mepc/mtval/ra/sp | 直接 | 已核实 | Data SRAM 4 KiB | 现场取证不依赖 JTAG | 布局是接口，只能扩展 | P0 |
| J2 | 实时 PC/SP/RA 直读（r1 J2） | `NPU_DEBUG_BASE 0x1EC05000 + core*0x100 + {0,4,8}`，无需停核 | 直接 | 已核实 | 无 | 卡死核当场定位 | 未取指时读 0；读值与 PC 采样需交叉校验 | P0 |
| J3 | 单核 BYPASS 隔离（r1 J3） | 白名单仅 Hart6；安全点门 `w3_bypass_gate`；非白名单报 `NONBYPASSABLE` 上主机 | 直接 | 已有 PoC | W3 页 + MIB15/16 | 关键面不雪崩 | 需 safe-point 协议；EAGLE Hart4 不可 BYPASS | P0/P1 |
| J4 | 主机 WDT 恢复链（r1 J4） | `AIROHA_NPU_WDT_PREPARE/RECOVER/FAILED`；K/992-37/46/48；实测 reload 263 ms（实机 last_recovery_ms=457） | 协同 | 已核实 | 主机侧 | WAN/Wi-Fi 不中断恢复 | 700k IRQ/s 风暴需 W1C 修复；上游驱动已有 wdt_work/debugfs 维护 | P0 |
| J5 | 段剖析 + PC 采样（r1 J5） | `PROF=1` 分节计时、ndbg PC 采样；定时器驱动全 Hart 采样见 D6 | 直接 | 已核实 | NDBG 计数区 | 定位热点函数 | 采样本身占周期；需无锁有界 | P1 |
| J6 | Trap 现场快照（r1 J6） | 先写 mcause/mepc/mtval/ra/sp 再打印（治 E7 死锁） | 直接 | 已核实 | NDBG 每 hart 记录 | 冻结核仍留现场 | 禁止 trap 路径取打印锁（mutex15） | P0 |
| J7 | 固件热重载（r1 J7） | debugfs reload 抽自 airoha_npu_wdt_work | 协同 | 已核实 | 主机侧 | 不重启不刷 Flash 迭代 | 需 mt7996e L1 SER 配合；约 263–463 ms 断流 | P1 |
| J8 | 互斥锁持有看门狗/锁序追踪（r2 B2） | 按 hart 记录等待锁与持有者，超时写 NDBG 并告警；不改锁实现先观测 | 直接 | 待实测 | DRAM/共享窗少量 | 定位锁泄漏/假死，避免整簇 reload | 硬件互斥 hart 字段仅 2 bit，Hart4–7 别名；ISR 不可重入 | P1 |
| J9 | 单 Hart 自主复位（r2 B6） | 探测 `CR_CORE_BOOT`/SCU 是否支持单核复位，先只在 Hart6 验证 | 直接 | 推测/待实测 | SCU 寄存器少量 | 避免关键 Hart 卡死触发整簇 reload（约 400 ms） | 写错 SCU 风险高；上游无公开 API；需只读快照先行 | P2 |

## 12. K 类：特殊 / 非网络 / 边界场景（9 条）

| ID | 方案 | 机制与数据路径（证据） | NPU 角色 | 成熟度 | 资源成本 | 预期收益 | 障碍 | 建议阶段 |
|---|---|---|---|---|---|---|---|---|
| K1 | NPU 当 SoC “BMC”（r1 K1） | I4+J1+J2 组合：ARM 挂死时串口 rd/wt 读寄存器、NDBG 取现场 | 直接 | 推测（零件已核实，组合未做） | 极低 | 免 JTAG 救砖 | 需串口独占与写白名单；生产默认关闭 | P2 |
| K2 | WiFi 固件 bug 的硬件规避层（r1 K2） | eMLSR 停滞检测（A7）+ 5G/6G WDMA1 冲突时否决 5G 卸载（MT76/0034/0040） | 直接 | 已有 PoC | 见 A7 | 用可用性换稳定性，避免整段塌陷 | 需 24 h bench 才能默认开启；根因未定 | P2 |
| K3 | FOE 表项注入器（r1 K3） | HWNAT API 写 80 B entry/单值/清表；双 PPE 时 0x2000 起归第二片 | 直接/协同 | 已核实 | PPE 侧 | 主机不必懂表序；可作为 NPU/主机统一入口 | 与 NPU 流表双写；上游 NPU 是 PPE 配置/采集通道，需按上游 ABI 对齐 | P1 |
| K4 | RRO 会话/命令环托管（r1 K4） | 见 A10；`SET_WAIT 24` case 0/1/3；128 表×8 session | 直接 | 已核实 | type1 | 无需 ARM 逐会话编程 | 与 A10 重复，保留为映射；停止/重置串行化 | P1/P2 |
| K5 | xPON DBA / GPON 授权（r1 K5） | `npu_dba.c` 仅 AN7583 `HAS_DBA`；AN7581 仅 `xpon_license_check`；type134/136 在 AN7581 不分配 | 不适用 | 证伪（AN7581） | — | — | AN7583 专用；不可直接移植 | 不做 |
| K6 | RFC2544 反射器/SLA 探针（r1 K6） | 复用 D1 测试通道与时间戳 | 直接 | 已有 PoC | 同 D1 | 无外部仪表验证 SLA | 需硬件时间戳（cap_hw_ts 字段已留） | P2 |
| K7 | NPU 自源生产帧（r2 A1） | TR-471 已证 NPU 可自造帧从 Bridge 发出；推广到不经过 ARM 的探测/keepalive/遥测/控制帧 | 直接 | 待实测 | 模板 1–2 KiB；60–300 cycles/帧 | 减少 CPU 介入，支撑 30 s 自主存活/主动探测 | `type=0` 生产转发语义待实测；与业务帧仲裁 | P2 |
| K8 | eMLSR 帧级重传缓冲（r2 A2） | 对 eMLSR 停滞链路暂存待重传帧，链路恢复后重发 | 直接 | 推测 | 需约 100 KiB SRAM（仅 KITE 空闲）；EAGLE 无空间 | 降低切链丢包 | EAGLE Buffer SRAM 仅余 4,512 B；无驱动配合 | P3/仅 KITE |
| K9 | xPON license check（r1 K5 的 AN7581 形态） | core3 每 300 timer ticks 运行 `xpon_license_check`；无 license 或仅 GPON/EPON 时禁用不支持的 PON MAC 模式 | 直接 | 已核实 | Hart3 低占空 | 许可证/模式合规 | 只做 license 检查，不给出 DBA；与 XR1710G 有无 xPON 需确认 | P1 |

## 13. L 类：Host Adaptor / DMA / TDMA / 队列缓冲（8 条；紧凑 7 列）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| L1 | GDMA 链式搬运（r1 I1 重复映射） | ch0 host tx/TXD、ch1 TXD→WiFi、ch3 host out；64 B burst；单引擎串行 | 已核实 | 直接 | P1 | 64 B=280 周期≈2.9 Mpps；burst 5–7 不搬；无并行 |
| L2 | Host Adaptor in/out ring | in ring 208 B、out ring 24 B、各 512 槽；host↔NPU 帧通道 | 已核实 | 直接 | P1 | 单引擎/单环；上送小包受 2.9 Mpps 限制；ring2–7 未见证据 |
| L3 | 批量 IDX/cached 描述符/异步拷贝（N2） | 每 64 B 行失效后走 cached alias；每 8–16 帧写一次 IDX；DMA 复制与下一帧读取重叠 | 待实测 | 直接 | P1 | 帧成本可省约 150–190 周期（估算）；DMA_COPY 方向/一致性待测 |
| L4 | TDMA TX/RX + jumbo token 对 | TDMA tx 8 B、rx 32 B；tx token 13312，13056 入 free ring；顶部 256 token 成 128 对，支持 4 KB host 帧 | 已核实 | 直接 | P1 | token 对归还/复位语义；超过 2 KB 仅 jumbo 对；丢包/背压 |
| L5 | 多环/多租户 Host Adaptor（N5） | 2 GB 允许把 out-ring 加深到 4k–16k，并按租户/AC 分环；需先证明 ring2–7 与 doorbell 存在 | 推测 | 直接 | P3 | 目前仅见 ring0/1；上游 WLAN 回调环语义需对齐；内存 pinned |
| L6 | DMA_COPY SRAM→DRAM（采样环） | 用 GDMA ch3 把 SRAM 采样/描述符复制到 DRAM 尾部环 | 待实测 | 直接 | P2 | 方向/完成语义未证；与 AOT/TLM 竞争 DMA |
| L7 | host-pinned 深环（4k–16k） | 在低 1 GiB 窗新增 pinned reserved 区，供 host 与 NPU 共享环/状态 | 推测 | 协同 | P3 | DTS/驱动/生命周期；与上游 16 MiB coherent pool（0xbf000000–0xbfffffff）可能重叠 |
| L8 | TDMA 运行期无损背压 | 把 TDMA FC 从丢包改为水位/信用背压 | 待实测 | 直接 | P2 | 位语义待测；与 WiFi tx ring 空闲计数/信用耦合 |

## 14. M 类：电源 / 时钟 / 复位 / 中断 / 定时器（7 条）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| M1 | NPU 时钟读回与独立标定 | 读 PLL `0x1FA201FC` 选择位/分频，timer 表 `{800,750,720,600}`；实机 `clock_hz=800000000` | 已核实（读回）/待实测（真实 ns 标定） | 直接 | P0 | 只用 AN7552 周期模型外推；与真实 `mcycle`/ns 比值未标定 |
| M2 | Timer2/3 时基与全 Hart 采样 | AN7581 有 4 个 timer；Timer2/3 当前空；调 1 kHz 给 PC 采样/单调时基 | 待实测 | 直接 | P0 | Timer2→Hart 路由未证；采样 ISR 有界无锁；勿动 EAGLE Hart4 |
| M3 | PLIC 192 源发现扫描 | PLIC 192 源，约 176 未枚举；先只读 pending/priority，再选空闲源单源验证 | 待实测 | 直接 | P0 | 未实现源可能保留；禁止对共享 IRQ 乱使能；上游 NPU 驱动已有中断注册 |
| M4 | IRQ 合并 / Q8 聚合 / host affinity | Q8 只在事件≥64 或≥10 ms 通知；`irqaffinity`/cgroup 约束；目标 IRQ≤100/s | 待实测 | 协同 | P1 | 聚合延迟 vs p99；管理/GPIO/PCIe 仍需硬件唤醒源；上游 NAPI 合并可参考 |
| M5 | CPU 深睡 + 30 s 自主存活租约 | ARM 休眠期间 NPU+PPE 维持已建流/老化/计数；每 100 ms–1 s 唤醒对账，硬上限 30 s | 推测/待实测 | 协同 | P2 | FOE/conntrack 分叉；MLO/Wi-Fi 管理帧需 host；对账失败安全回退 |
| M6 | WDT/复位链 + 单 Hart 复位探测 | host WDT_PREPARE/RECOVER/FAILED；单 Hart 复位需先读 SCU 快照；上游 NPU 驱动有 per-core watchdog/wdt_work | 已核实（WDT）/待实测（单核） | 直接/协同 | P1/P2 | 写 SCU 风险；上游单核复位 API 未公开；reload 约 263–463 ms 断流 |
| M7 | CPU 频率/热/功耗测量 | 4×A53 默认 1.35 GHz（启动 1200 MHz，turbo 上限），DTS turbo OPP 1.25–1.4；板上 NCT7802 风扇；墙插功耗待测 | 已核实（配置/器件）/待实测（功耗） | 协同 | P1 | W1700K 启动 1200 MHz；1.35 四核持续性需热/墙插验证；功耗口径不可用“CPU 0”推导 |

## 15. N 类：SmartNIC / DPU 可迁移范式（8 条）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| N1 | RTC + 非对称 pipeline（r1 L1） | 静态 hart 绑定：热路径 1/2/3/4、慢路径 5、算子/遥测 6、隧道 7；无跨核窃取 | 已核实 | 直接 | P0 | 服务预算化，不改绑；S2 只能吃 S0/S1 余量 |
| N2 | 描述符零拷贝 + 硬件 inline edit（r1 L2） | 4-Patch 只写常量，替代 RV32 软拷贝（受 250 MB/s 限制） | 已核实 | 直接 | P0/P1 | 只能常量写；读改写（TTL/校验和）留给 PPE/CPU；通道信用 |
| N3 | eBPF→裸机 AOT（r1 L3） | 主机校验+编译，4×32 KiB 槽，看门狗兜底；上游无 AOT 对等实现 | 已有 PoC | 直接 | P2 | 1024 指令/256 B 包头；与主机 eBPF 分工；ABI/证书 |
| N4 | always-on 旁路 MCU（r1 L5） | NPU 当常驻健康/遥测/自愈协处理器；主机可按需深睡 | 推测 | 直接 | P2 | 生产控制帧/30 s 租约/状态对账未证；管理面仍需 host |
| N5 | In-band Network Telemetry（INT） | 用 4-Patch/模板在出口插入 hop 元数据，或把 TLM 采样编码进外层扩展头 | 推测 | 直接 | P3 | 现无 INT 头规范/长度预算；外层改写可能破坏校验和/MTU；先做采样环 |
| N6 | 确定性调度 / airtime fairness | TX done 报告若含 rate/airtime，可按 STA/AC 做 airtime 公平与队列水位闭环 | 待实测 | 直接 | P2 | v1 token 报告字段缺失；rate/airtime 解析未实现；需驱动配合 |
| N7 | 多租户隔离环/队列 | 引 SmartNIC 多队列/多租户思路，按租户/AC/SSID 分环分表 | 推测 | 直接 | P3 | ring2–7 存在性未证；SRAM 无空间；队列所有权/公平性未定 |
| N8 | Service Function Chaining（NSH/GTP-U 模板） | 用扩展模板/流表拼 NSH/GTP-U 外层 | 推测（弱） | 直接 | P3/不做 | 无 GTP/NSH 硬件；8 核/SRAM 与 4-Patch 限制；上游无需求证据 |

## 16. O 类：2 GB / 平台扩展 / host-NPU 分工（8 条）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| O1 | host-pinned NPU 状态页（v2 N1） | 低 1 GiB 窗新增 8–32 MiB pinned reserved 区，放热表/事件环/采样；host 写备用槽→gen++→NPU invalidate→切换 | 推测/待实测（上游 16 MiB coherent pool RFC 实测落 `0xbf000000–0xbfffffff`） | 协同 | P2/P3 | DTS+驱动+生命周期；NPU 只认低 1 GiB；与 N6/N7 地址避让；上游 RFC 未合并 |
| O2 | 8 MiB `npu_binary` 余量（E1） | `npu_binary` DTS 预留 10 MiB，固件当前 2 MiB；对 4/8 MiB 区做写读回环与取指测试 | 待实测 | 直接 | P0/P1 | 驱动 `max_size=2MiB`；>2 MiB 取指未证；E1 失败只 hart6 trap/host reload |
| O3 | NPU 可疑 16 B 事件 + 主机 L7/IPS（v2 N3） | NPU 用 FastTable/轻流状态筛新流/超速/可疑端口，输出 16 B 事件；主机 2 GB+nft/dae/IPS 全量判决 | 待实测 | 协同 | P2 | NPU 只筛不判；主机 2 GB 大表与 NPU 热片一致性；事件不可逐包 |
| O4 | 分层大表：host 千万条 + NPU 热片（v2 O2） | host 维护 80–200 MB banIP/ACL/域名表；NPU 用 8 MiB 余量做 v4/v6 热桶（粗估 90 万 v4/38 万 v6，取决于槽宽） | 推测 | 协同 | P3 | 热片换入换出协议未定；8 MiB 余量未验证；槽宽/桶大小需实测 |
| O5 | NPU 线速采样 + host 长期归档（v2 O3） | NPU 1/N 采样写 µs 时间戳/头部环；host 2 GB 存 64–512 MB 时序/pcap；10 Gbps 全量 256 MB 仅约 0.2 s | 待实测 | 协同 | P1/P2 | 采样偏差标定；host 环固定大小/丢最旧；DMA_COPY 与 DRAM 尾部预算 |
| O6 | 头归 NPU、载荷归 A53（v2 O4） | NPU 做 4-Patch/PPPoE/VLAN/Ch3 分片纯头部；A53 做 TLS/QUIC/WG 载荷；契约是“帧已带正确 L2/L3 外套” | 已核实机制/待实测收益 | 协同 | P2 | 分片后校验和/ICV 谁算需定案；加密不可错误归 NPU |
| O7 | 64 MiB `npu_page`（v2 N6） | `0xBC000000–0xC0000000` 放 hdr/权重或表/特征/事件/遥测/队列影子；需新 no-map 节点并收紧 `npu_dma` | 推测 | 直接 | P3/待复核 | **与上游 16 MiB coherent pool（`0xbf000000–0xbfffffff`）重叠 16 MiB**；只能避让、合并或取消；`有效字节/预留≥10%/60s` 门槛 |
| O8 | 腾退 1 MiB AI Arena 的再分配（v3-ai-prune） | v3 删除运行时 AI 后，`0x84040000..0x84140000` 1 MiB 可改作 AOT 8×32 KiB 槽扩展、TLM/pcap 环、确定性表或 guard | 已核实（区间空闲）/待实测（新用途） | 直接 | P1/P2 | 需新 ABI/链接断言/所有权；v3-ai-prune 要求“无 AI 符号”，不得借机复活模型；与 AOT 现有 4 槽兼容 |

## 17. P 类：SoC 其他硬件引擎与职责边界（12 条；EIP-93 重点）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| P1 | EIP-93 ESP：AES-CBC/CTR + HMAC | XR1710G DTS `crypto@1fb70000` 释放时钟/复位并 okay；`CONFIG_CRYPTO_DEV_EIP93=m`；驱动支持 `authenc(hmac(sha1/256),cbc(aes)/rfc3686(ctr(aes)))` 等，随内核 crypto API 可供 XFRM ESP；内核对 <256 B（AES-128 <512 B）走软件回落 | 已核实（配置/驱动）；性能待实测 | 不适用（A53/内核 crypto API；非 NPU） | P1 试点 | 无 AES-GCM/ChaCha；look-aside 每包提交/DMA/IRQ 开销；驱动是否稳定/实际吞吐待测；不是 inline PPE 线速 |
| P2 | EIP-93 服务 TLS 1.3/kTLS | 本树 kTLS 仅 `gcm(aes)`/`ccm(aes)`/`rfc7539(chacha20,poly1305)`/SM4/ARIA；EIP-93 无 AEAD GCM/CCM/ChaCha，驱动无 `tls_dev_ops` | 证伪（kTLS/TLS1.3 路径） | 不适用 | 不做 | kTLS/U LP 不会把 TLS1.3 记录层交给 EIP-93；不可写成 TLS 加速器 |
| P3 | EIP-93 旧式 TLS 1.2 CBC-HMAC（AF_ALG/cryptodev/OpenSSL engine） | 理论上用户态经 `AF_ALG` authenc 或 cryptodev 调 EIP-93，但需显式引擎且只覆盖 CBC+HMAC 记录，握手仍在 A53；小记录回落软件 | 推测/待实测 | 不适用 | P3/低优先 | OpenSSL 3 默认 AEAD；需自写 engine/cryptodev；收益/兼容性差；无官方支持证据 |
| P4 | WireGuard ChaCha20-Poly1305 | EIP-93 无 ChaCha/Poly；内核 `CONFIG_CRYPTO_CHACHA20POLY1305=m`、`LIB_CHACHA_ARCH=y`、`LIB_POLY1305_ARCH=y` 由 A53 NEON/ARCH 执行 | 已核实 | 不适用（A53） | P0 边界 | 不要宣称 EIP-93/ NPU 加速 WireGuard；A53 加密为对照基线 |
| P5 | TRNG rng@1faa1000 | `compatible="airoha,en7581-trng"`，reg 0xc04，GIC_SPI 35；`CONFIG_HW_RANDOM_AIROHA=y`；主机 `/dev/hwrng`/内核 CRNG | 已核实（节点/配置） | 协同/不适用 | P1 | NPU 无证据可直接访问；用于 host 侧密钥/熵与 cookie 轮换；上游驱动细节需核对 |
| P6 | SOE 内联 ESP/IPsec | 上游仅 2026-06 RFC（7 补丁，native ESP+NAT-T，Ethernet/QDMA 提交、PPE 绑定 ESP 流，`xfrmdev_ops`/`NETIF_F_HW_ESP`）；社区 W1700K 隧道模式约 5 Gbps；NPU 0 MMIO | 上游 RFC（未合并）/社区实测 | 协同/不适用 | P1（跟踪） | 只隧道模式、无 GSO_ESP；NPU 只能经 PPE/Bridge 间接协同；上游未合并前不进基线 |
| P7 | PPE FOE 16K + HWNAT | AN7581 双 PPE 各 8192 条；上游 `airoha_eth` flowtable hw offload 经 NPU 配置/采集 PPE；PPE RX WLAN offload 已并入 | 已核实（代码/上游） | 不适用（PPE 独立；NPU 配表/采集） | P0 | 流表是缓存，MAC/出接口变化 stale；首包与 workqueue 下发仍有 CPU；NPU 写 FOE 属待验证 |
| P8 | PPE priority/DSCP + GDM4/CDM1 shaping | 本地补丁 `992-31`、`992-45`；上游 2026-07 有 PPE tx hw QoS queue 初步补丁（优先级曾恒 0） | 已核实（本地补丁）/上游演进 | 不适用/协同（PPE/FE） | P1 | 与 NPU L4S/AQM 分工；整形端口 FOE 不置 FAST_PATH；入口整形仍否决 offload |
| P9 | WiFi 固件 RRO/BA/eMLSR + WED 边界 | RRO/BA 在 MT7996E 固件/芯片；NPU 经 PCIe 窗口取描述符；WED 内核源码存在但 `CONFIG_MTK_WED` 未设、DTS 无节点；上游 mt76 将 RRO 与 WED 解耦，NPU offload v2 17 补丁迭代中 | 已核实（本地配置）/上游状态 | 直接（NPU 数据面）/不适用（WED） | P0 | WED 不是 XR1710G 现成替代；mt76 v2 未并入主线；RRO/MLO stale 需驱动失效重建 |
| P10 | PON / DBA / xPON license | AN7583 才有 `HAS_DBA`；AN7581 无 DBA，仅 core3 每 300 ticks `xpon_license_check`；XR1710G WAN 实际为 2×10G RTL8261BE + 内建 switch | 已核实 | 不适用/直接（license check） | P1 | 不可把 AN7583 DBA 结论搬到 AN7581；PON PCS 与 USXGMII PCS 需区分 |
| P11 | QDMA0/1 缓冲与主机 DMA | DTS `qdma0_buf` 32 MiB、`qdma1_buf` 16 MiB；`eth` 节点 reg-names fe/qdma0/qdma1；上游 NPU WLAN/PPE RX 回调使用相关队列 | 已核实 | 不适用（主机/PPE DMA） | P0 | NPU 不直接拥有 QDMA；SOE RFC 用 QDMA 提交；与 NPU Bridge 信用需划界 |
| P12 | A53 密码软件栈（NEON/CE/ChaCha/Poly/kTLS） | `CRYPTO_AES_ARM64_NEON_BLK=y`、`AES_ARM64_BS=y`、`CE_BLK=m`、`CE_CCM=m`、`CRYPTO_CHACHA20POLY1305=m`、`LIB_CHACHA_ARCH=y`、`LIB_POLY1305_ARCH=y`、`TLS=m`、`TLS_DEVICE=y` | 已核实（配置）；吞吐待实测 | 不适用（A53） | P0 边界 | A53 是否有 CE 需 `/proc/cpuinfo` 实测；kTLS 无 EIP-93 支持；不要算到 NPU |

## 18. Q 类：主机侧可编程/协同栈（7 条；与 NPU 分工）

| ID | 方案 | 机制与数据路径（证据） | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| Q1 | 原生 XDP 驱动路径 | 本地 `992-41`：page_pool 直构 xdp_buff，非 LRO 线性帧运行 XDP；LRO 与 XDP 互斥 | 已核实（补丁） | 协同/不适用（主机） | P1 | `XDP_SOCKETS` 未开，AF_XDP 不可用；只处理已到主机/驱动的帧，不可替代 NPU WiFi 路径 |
| Q2 | tc/eBPF/qosify/CAKE/DualPI2/ETS | 设备包含 `qosify`、`tc-bpf`、`kmod-sched-cake`、`dualpi2`、`ets`、`act_police`、`flower` 等；主机 qdisc 对卸载帧不可见 | 已核实（包/配置） | 协同 | P1 | 宿主 qdisc 看不到 PPE/NPU 已卸载流；与 L4S/AQM 不可重复计量；XDP/tc 与 offload 优先级 |
| Q3 | nftables flowtable + PPE fullcone | `kmod-nft-fullcone`、`kmod-nft-bridge`、`flowtable` hw offload 经 PPE；上游 `airoha_eth` 5-tuple flower→PPE 已并入 | 已核实（本地包/上游） | 协同/不适用（PPE） | P0 | flowtable 是缓存、会 stale；PPE 与 NPU 表的 owner/aging 需一致；首包仍走软件 |
| Q4 | kTLS + A53 NEON/CE 加密 | `TLS=m`、`TLS_DEVICE=y`；kTLS 支持 gcm/ccm/chacha/sm4/aria；A53 有 NEON/CE 实现 | 已核实（配置）/吞吐待实测 | 不适用（主机） | P1 | EIP-93 不覆盖 kTLS 算法；用户态需走 kTLS/软件；不可写成 NPU TLS |
| Q5 | ethtool/debugfs 遥测/NAPI/coalesce | `K/992-23/28/50`；ethtool/debugfs telemetry；主机侧读数 | 已核实/待实测 | 协同 | P0 | 与 NPU TLM/D4 重复；需统一字段与恢复期 -EBUSY |
| Q6 | RPS/RFS/hash TX/IRQ affinity/NAPI | 本地 `992-27`（哈希 TX、批量完成）、`992-28`（NAPI/coalesce）、`0033`（NPU flow hash 供 RPS） | 已核实（补丁） | 协同 | P1 | 只对主机路径生效；卸载流绕过 RPS/NAPI；IRQ 绑定要避开网卡/NPU 核 |
| Q7 | CPU 调频/热管理/USXGMII PCS 规避 | `cpufreq` performance / turbo，NCT7802 风扇；上游已知 AN7581 USXGMII PCS 偶发 RX 校准失败 “No FBCK Lock” 致 10G 无链路/掉链；本地 `992-33` 保护 PON RX lock | 已核实（配置/已知问题）/待实测（修复） | 协同 | P1 | 10G 稳定性在方案前必测；1.35 GHz 四核持续热/功耗需实测；PON/USXGMII 不可混为一谈 |

## 19. Z 类：证伪 / 不适用 / 边界（10 条）

| ID | 说法/方案 | 事实与证据 | 成熟度 | 角色 | 阶段 | 关键障碍 |
|---|---|---|---|---|---|---|
| Z1 | P4/RMT 全可编程流水（r1 F5/L4） | 无 TCAM/多级匹配硬件；480 KiB SRAM 与 8 核无 P4 运行环境 | 证伪 | 不适用 | 不做 | 需换硬件；仅可借鉴 match-action 思想到 AOT |
| Z2 | 把 AES/ChaCha/SHA 塞进 NPU（r1 G5） | RV32IMAC 无加密扩展；EIP-93/SOE/A53 是独立路径；NPU 无 AES/SHA/NEON | 证伪 | 不适用 | 不做 | 软件实现吞吐远逊 A53；AOT 槽也不适合长密码循环 |
| Z3 | NPU 跑 Linux/路由协议/文件系统（r1 I6） | M 态裸机、无 MMU、无 OS；固件窗 2 MiB | 证伪 | 不适用 | 不做 | 硬件/内存/调度均不成立 |
| Z4 | 8 核 NPU 扛 10G 64B 全特性（v2 §4.3） | 64B 10G 需 14.88 Mpps；单帧数百至上千周期（KITE RX≈1660、Eagle AQM≈1039–1194）→ 需约 30.9 Hart；PPE 才可直通 | 证伪 | 不适用 | 不做 | 只能 PPE 直通，NPU 做轻量异常/计数；不可写全特性承诺 |
| Z5 | Host Adaptor 把 64B 全送主机 | 单 GDMA 64 B=280 周期≈2.9 Mpps，远低于 14.88 Mpps | 证伪 | 不适用 | 不做 | 小包线速不可走 Host Adaptor；只做慢路径/控制 |
| Z6 | 2 GB 全部可被 NPU 直接访问 | NPU 只寻址低 1 GiB；高 1 GiB 别名回低 1 GiB；2 GiB 板上 bounce 到 0xff6cf000 会让 NPU 版本读 0.0/mt76 不绑定（上游 RFC 已确认） | 已核实/证伪 | 不适用（NPU） | P0 边界 | 需低窗 coherent pool（RFC 16 MiB，0xbf000000–0xbfffffff）或 DTS pinned 区；不可把 host kmalloc 页直接给 NPU |
| Z7 | WED 是 XR1710G 的现成替代路径 | 内核源有 `mtk_wed*`，但本配置 `CONFIG_MTK_WED` 未启、DTS 无 WED 节点；MT7996 卸载走 NPU（上游 mt76 NPU offload v2 迭代） | 证伪（本板现成） | 不适用 | 不做/跟踪 | WED 与 RRO 可解耦但不等于本板可用；不可在方案中默认 WED |
| Z8 | 8 核 NPU = 8 TOPS / AI 加速器 | 无 FPU/SIMD/MAC 阵列；理论硬顶约 3.2 GMAC/s（全核只做 AI 的乐观值），单 Hart 现实 0.1–0.23 GMAC/s；v3-ai-prune 0 运行时 | 证伪 | 不适用 | 不做 | 密集 CNN/LLM/向量推理不成立；A53 更适合作为本地 AI 对照 |
| Z9 | DPU 式 UPF/GTP-U（r1 L6） | 无 GTP-U 硬件；8 核/SRAM 与 4-Patch 限制；无上游需求 | 推测/弱 | 不适用 | 不做 | 仅模板拼装原型价值；不可进主线 |
| Z10 | AN7583 结论直接搬 AN7581 | SRAM 480 vs 512 KiB、8 vs 6 hart、32 vs 16 mutex、8 vs 4 Bridge 通道、QLIMIT 仅 7583、DBA 仅 7583；W1700K L2C_type 256K+256K SRAM 与 DTS 512K 差异待复核 | 已核实/待复核 | 不适用 | P0 边界 | 所有性能/容量数字按 AN7581 重测；上游 QLIMIT 作者口径与本地紧凑路径待对账 |

## 20. 上游状态、未开发/待复核清单（对 r1/v2 的增补）

| 事项 | 证据等级/状态 | 对 t1 的影响与处理 |
|---|---|---|
| 官方定位：AN7581 = 4×A53 + 8 核 RISC-V “Xessor”，网络处理器 + Wi-Fi 加速器 | 官方/上游（t6 §1.1） | 支撑 Z8；不得写 AI 加速器；Airoha 官方无 NPU AI/遥测用例 |
| 上游 `airoha_eth` flowtable hw offload + NPU 驱动 + NPU WLAN 回调 + PPE RX WLAN offload | 已并入 net-next（2025-02/03/07/08，t6 §1.4） | 上游 NPU 首先是 PPE 表配置/采集通道；有线走 PPE、WiFi 走 NPU；C1/C8/K3/P7 的上游基线 |
| mt76 NPU offload for MT7996：2025-07 RFC → 2026-01 v2 17 补丁 | 上游迭代中（t6 §1.4） | A 类/上游 mt76 是主线，本地补丁 0034/0040 为规避层；需跟踪合入 |
| SOE ESP offload | 仅 2026-06 RFC、未合并；社区 W1700K 隧道约 5 Gbps | G1/P6 标“上游 RFC+社区”；不得写成已启用；NPU 0 MMIO |
| NPU coherent pool 16 MiB（0xbf000000–0xbfffffff） | 2026-10 RFC、未合并；mt76 约 10.7 MiB（t6 §0-6） | O1/O7/L7 必须避让；N6 64 MiB 与之重叠 16 MiB；先 E1/HIL |
| XR1710G main 合入（2026-11-24）与 10G PCS “No FBCK Lock” 已知问题 | 上游/官方（t6 §1.6） | Q7/M7 增加 10G 稳定性门禁；不可把 10G 线速写成无条件成立 |
| W1700K 启动日志 MemTotal≈1821.8 MiB、启动 1200 MHz、L2C_type 256K_L2C+256K_SRAM、NPU fw 0.1111 | 社区日志/待复核（t6 §0-7、§3.1） | §1 基线改为待复核；L2 有效缓存可能 256 KiB；MemTotal 以实机复核；1.35 GHz 是 turbo/策略 |
| ClankerNPU 作者：LAN 走 PPE、仅 Wi-Fi 走 NPU；QLIMIT 因 SRAM 不足 7581 不可用；将重写适配上游 mt76 | 社区/作者（t6 §1.9） | 与本地 `HAS_AQM_STA_7581`（type41 24 KiB）存在冲突：代码可编译不等于可用/可默认；C3/C10 必须 HIL 对照；测试流量以 WiFi 为主 |
| 上游/公开“未检索到”：Airoha NPU 寄存器手册、AI/遥测官方用例、官方 SDK | t6 §1.2/§1.8 | 所有逆向/实测数字标“社区/本地”；不得包装为官方参数 |
| EIP-93：kTLS/TLS1.3 不可用；ESP CBC/HMAC 仅可试点 | 本地配置/驱动源码 + 公开资料（P1–P3） | 新增 P 类；r5/v2 的“EIP93 服务用户态 TLS 待测”收窄为“kTLS 路径证伪，旧 CBC 仅推测” |
| TRNG、SOE、PPE、WiFi/WED、PON/QDMA 边界 | 本地 DTS/配置 + t6 | 新增 P 类；WED 本板不启用；DBA 仅 AN7583；PPE 独立硬件 |
| 主机原生 XDP、tc/nft、PPE QoS/DSCP、CDM1 shaping、NAPI/coalesce | 本地补丁（992-41/31/45/27/28）+ 上游 | 新增 Q 类；与 NPU AOT/ACL/AQM 划界；XDP_SOCKETS 未开 |
| 1 MiB AI Arena 腾退（v3-ai-prune） | v3-ai-prune L9/L28/L112 | O8 再分配；不复活 AI；AOT 扩容/采样环候选 |
| r1 计数与去重：77 条（含 K3/K4/K6 重复、F5/G5/H3/H4/I6/K5/L4/L6 不适用）；v3 保留映射 | 本报告 §0/§2 | 报告统一用“全量/可执行/实证”三套计数；不再写“58” |
| 未开发/可迁移：EIP-93 ESP 实测、NPU 写 FOE 归属、host-pinned/coherent pool、AOT 策略、INT、airtime fairness、多租户环、NSH/GTP-U、单 Hart 复位 | 本报告 O/N/F/C/G/J | 列表见下；全部先标 P1–P3 研究，不进默认镜像 |

## 21. 最终统计与“尚未开发/可迁移”清单

- **规模**：18 类、**153 条**。r1 的 77 条全部映射：A1–A10、B1–B8、C1–C7、D1–D5、E1–E7、F1–F4、G1–G4/G6、H1–H4、I1–I5、J1–J7、K1–K6、L1–L6（其中 F5/L4、G5、H3/H4、I6、K5、L6 等不适用项归入 Z 类）。新增条目主要来自 EIP-93/TRNG/SoC 引擎（P）、主机可编程栈（Q）、2 GB/平台扩展（O）、Host Adaptor/上游状态（L/§20）、AOT 策略（F5/F6）、自源帧/重传（K7/K8）、调试/锁/单核复位（J8/J9）、Timer/PLIC（M1–M3）与 AI 研究（H，已裁）。
- **证据分层**：r1 原始 77 条的 39 已核实+16 已有 PoC+7 待实测为可执行基线；v3 新增中，**上游已并入/已核实**：flowtable hw offload、NPU 平台驱动、NPU WLAN 回调、PPE RX WLAN offload；**上游 RFC/未合并**：SOE ESP、16 MiB coherent pool、mt76 NPU offload v2 系列；**本地/社区 PoC**：ClankerNPU 的 A/B/C/D/F/G/I/J/K 类功能（不是官方 SDK）；**待实测**：AN7581 microarch 宏、QLimit/紧凑 AQM、EIP-93 ESP、W1700K 内存/L2、PCS 链路、O 类地址窗扩展。
- **尚未开发/可迁移 Top 12**：
  1. EIP-93 ESP（CBC/CTR+HMAC）在 XR1710G 的实际吞吐/CPU 净收益与 256/512 B 回落门槛（P1）；
  2. 主机 kTLS/用户态 TLS 与 EIP-93 的边界落地文档与配置（不接 NPU，P2 证伪结论入规范）；
  3. NPU 写 FOE / FOE 归属与老化协议（C8），当前上游以主机经 NPU 配置/采集 PPE 为主；
  4. 2 GB 板 coherent pool（16 MiB）与本地 `npu_dma` 12 MiB/N6 64 MiB 的统一内存图（O1/O7/L7）；
  5. 8 MiB `npu_binary` 余量 E1 实测与 AOT/遥测扩容（O2/O8）；
  6. 批量命令环 + 单 doorbell + Q8 聚合（E8/E9）与 IRQ≤100/s 绑定；
  7. AOT 确定性策略引擎与主机 eBPF/XDP 分工（F5/F6）；
  8. 全 Hart PC/HPM 采样、PLIC 192 源、Timer2/3 时基（D6/M2/M3）；
  9. AN7581 紧凑 AQM/QLimit 与作者结论的 HIL 对账（C3/C10）；
  10. Host Adaptor 批量 IDX/cached 描述符/DMA_COPY（L3/L6）；
  11. INT/airtime fairness/多租户环/单 Hart 复位等 DPU 范式（N5–N7/J9），属 P2/P3 研究；
  12. 10G USXGMII PCS “No FBCK Lock” 稳定性门禁（Q7）与 W1700K 内存/L2 差异复核（§1）。

## 22. 证据索引

**本地相对路径**
- `docs/npu-moonshot/refactor-v2/reports/r1-landscape.md`：r1 77 条原始表（计数与状态统计来源）。
- `docs/npu-moonshot/refactor-v2/xr1710g-npu-refactor-v2.md`：v2 裁决/预算/阶段。
- `docs/npu-moonshot/refactor-v2/reports/r1b-hardware-1p35g-2g.md`：1.35 GHz/2 GB 旧口径（72 MiB 已被 v2 修正）。
- `docs/npu-moonshot/refactor-v2/reports/v3-ai-prune.md`：AI 裁剪与 1 MiB Arena 回收依据。
- `docs/npu-moonshot/refactor-v3/reports/t6-external-v3.md`：上游/官方/社区外部情报与 40 条 URL（本报告 §20 主要引用）。
- `docs/npu-moonshot/phase0-re-diff-report.md:22`：SOE 0 次 NPU MMIO。
- `.npu-moonshot-tmp/live2_npu.txt`：实机 NDBG/遥测/状态。
- `.npu-moonshot-tmp/ClankerNPU/npu_config.h`、`npu_timer.c`、`npu_regs.h`、`link.ld`、`npu_hostadpt.c`、`npu_fasttab.c`、`npu_sta_q.c`、`npu_sram.c`、`npu_ppe.c`、`npu_op_abi.h`、`npu_bridge.c`、`docs/{wifi-eagle,tunnel,mailbox,platform,dma}.md`。
- `target/linux/airoha/dts/an7581.dtsi`、`an7581-npu-wlan.dtsi`、`an7581-gemtek-common.dtsi`、`an7581-gemtek_xr1710g-ubi.dts`。
- `target/linux/airoha/image/an7581.mk:115-135`（设备包含 `kmod-tls`、`kmod-crypto-hw-eip93`、`kmod-sched-*`、`qosify`、`tc-bpf`）。
- `target/linux/airoha/patches-7.4/992-{23,25,27,28,31,33,41,44,45,50}-*.patch`（主机侧）。
- `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config`（TLS/EIP93/BPF/XDP_SOCKETS/加密配置）。
- `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/crypto/inside-secure/eip93/*.c`（EIP-93 算法表与无 `tls_dev_ops`）。
- `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/net/tls/tls_main.c:100-118`（kTLS 算法表）。
- `package/kernel/linux/modules/crypto.mk:556-581`（`crypto-hw-eip93` 包定义）。
- `target/linux/generic/hack-6.18/926-crypto-eip93-use-AES-fallback-for-small-requests.patch`（小请求软件回落）。

**外部 URL（与 t6 交叉校验；访问日期 2026-12-16）**
- Airoha AN7581 产品页（Xessor，8 核 RISC-V 网络处理器/Wi-Fi 加速器）：<https://www.airoha.com/zh-CN/products/p/VlDwdpM1iUau8Iqk>
- Airoha 2022-10-18 AN7581 发布稿（4×ARM + 8 核 RISC-V + SPA）：<https://www.airoha.com/news/p/e5hstGeyiNixjJHf?category=media>
- Broadband Forum TR-471 Issue 4（2024-09）：<https://broadband-forum.org/public/technical-library/specifications/TR-471i4>
- Inside Secure SafeXcel EIP-93 devicetree binding 讨论：<https://lkml.iu.edu/hypermail/linux/kernel/2411.0/01853.html>
- OpenWrt 论坛 MT7621 EIP93 实测（无 AES-GCM/ChaCha20-Poly1305）：<https://forum.openwrt.org/t/mt7621-oc-and-vpn/225139/4>
- OpenWrt 补丁（Airoha NPU 驱动读取 DTS 固件名，MT7996 Eagle 前置）：<https://git-03.infra.openwrt.org/openwrt/openwrt/patch?id=123557f0e293169ca647f07fff527e45fcf8b7dc>
- EIP-93 动态软件回落系列（2026-07）：<https://lkml.iu.edu/2607.3/07420.html>
- Rambus Protocol-IP-93 公开 IP 简介（look-aside、最高约 1 Gbps，IPsec/SSL/TLS/SRTP）：<https://semiiphub.com/ip/multi-protocol-crypto-packet-engine-low-power-bus-attached-ip-2034>
- ClankerNPU OpenWrt 论坛帖（作者 LAN/PPE、QLIMIT/SRAM 口径）：<https://forum.openwrt.org/t/clankered-airoha-npu-firmware/253870>

> 说明：EIP-93 的公开 IP 标称最高约 1 Gbps 为厂商页宣传口径，不等同于 XR1710G 上 Linux crypto API + 驱动 + 小包回落后的实际吞吐；所有 EIP-93 性能结论均需在 XR1710G 上实测。本报告未运行性能测试，不宣称任何未标注“已核实/已有 PoC”的收益已经实现。

## 23. 紧凑表（E / L–Z）资源成本与预期收益补充

> 按 lead 的紧凑表要求，E、L–Z 类行内保留 ID/方案/机制/成熟度/角色/阶段/关键障碍；资源与收益在此按类汇总，逐项细分以行内机制与 §1 基线常数为准。

| 类 | 资源成本（代表性） | 预期收益（代表性） |
|---|---|---|
| E 控制面 | E1 表 `34+11` 项；E4 MIB 32×4 B；E5 环 12 slot≈0x800；E8 命令环 64 B×N | 消除逐命令/逐事件唤醒；IRQ≤100/s；ABI 可演进 |
| L Host Adaptor/DMA | in 208 B/out 24 B×512；AOT/DMA 槽与 host pinned 页；GDMA 单引擎 | 批量 IDX/cached 描述符每帧省约 150–190 周期（估算）；采样/控制通路解耦 |
| M 电源/时钟/中断 | Timer2/3、PIC 192 源、DRAM 采样桶、Q8 事件 | 统一时基、全 Hart 观测、IRQ 合并、自主存活 30 s（待测） |
| N DPU 范式 | 复用 4-Patch/Bridge/AOT/遥测表；多租户环形同未证 | 保持零拷贝/静态分核；INT/airtime/多租户为 P2–P3 增量 |
| O 2 GB/扩展 | 低 1 GiB pinned 8–32 MiB、8 MiB `npu_binary` 余量、1 MiB Arena 腾退、64 MiB N6（与上游 16 MiB RFC 冲突） | host 热片/采样归档/长时存储；NPU 只保留 9 MB 级热区 |
| P SoC 引擎 | EIP-93/TRNG/SOE/PPE/WED/QDMA 均为独立硬件或主机资源；不占 NPU SRAM/核 | EIP-93 可试点 ESP CBC/HMAC；SOE 可能多 Gbps（RFC 未合并）；PPE 16K FOE 是线速底座；NPU 只做配表/边界协同 |
| Q 主机协同 | A53 4 核/512K（或 256K L2C+256K SRAM）/2 GB；BPF JIT、kTLS、tc/qosify | 主机侧首包/异常/L7/加密；与 NPU 数据面分层，避免算力误配 |
| Z 证伪边界 | 无（不建） | 防止把 PPE/SOE/EIP-93/A53 的功劳记到 NPU，避免无效开发 |
