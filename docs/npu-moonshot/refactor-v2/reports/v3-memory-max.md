# v3 2GB 内存极限预算（去 AI 化）：核账、重分配、裁决、验证

> 裁决优先级：本报告与 `../refactor-v3/xr1710g-npu-refactor-v3.md` 冲突时，以主方案为准。
> 口径前提：本报告所有行合计严格 = **2048.00 MiB 物理 DRAM**。数值标记：**【已核实】**=读源码/DTB/配置可证；**【强推算】**=有公式或上游依据、需真机一次读数确认；**【待实测】**=不得进基线。
> 引用简称：`V2:x` = `xr1710g-npu-refactor-v2.md` 行号；`ETh:x` = `drivers/net/ethernet/airoha/airoha_eth.c`；`NPUc:x` = 同目录 `airoha_npu.c`；`LD` = `.npu-moonshot-tmp/ClankerNPU/link.ld`。

## 0. 三句话结论（先给账本口径）

1. **物理 2 GiB ≠ Linux 可见 ≠ MemTotal**：物理 2,048；交给内核的物理内存 **1,865.91**（=2048−182.09 no-map）；真正 `MemTotal` **≈1,813.91**【强推算】，因为 vmemmap/swiotlb/Image 还要再吃 ~52 MiB（V2:445 把 1,866 当 MemTotal 属口径错误）。
2. **去 AI 释放 300 MiB 全部是 Linux 内部分配**（anon+文件页，V2:451），可整块重分配；但 no-map 182.09 里**没有任何一 MiB 能"顺手"还给 Linux**——四条回收路径全部有前置条件（§3）。
3. **MemFree≤54.42 不是普适成绩**：OpenWrt `sysctl` 把 `vm.min_free_kbytes` 固定成 16 MiB（`package/base-files/files/etc/init.d/sysctl:18`），kswapd 水位 high≈24 MiB；只有 C 拉满档以 3% 为硬顶，A/B 保留余量（882.60/520.75 MiB）。真正的门禁是真实工作集与 `direct reclaim=0`。

## 1. 逐项核对 no-map 与 182 MiB

表 1（十进制转 MiB，源：编译后 DTB `image-an7581-gemtek_xr1710g-ubi.dtb` 反编译 + `target/linux/airoha/dts/an7581.dtsi:29-70`、`an7581-npu-wlan.dtsi:12-32`）：

| # | 节点 | 物理范围 | MiB | 性质 | 依据 |
|---|---|---|---:|---|---|
| 1 | `atf` | 0x80000000+0x200000 | 2.00 | 静态 reg，no-map | dtsi:33-36【已核实】 |
| 2 | `npu_binary` | 0x84000000+0xA00000 | 10.00 | 静态 reg，no-map（**1 MiB 状态区在内部**） | dtsi:38-41【已核实】 |
| 3 | `ramoops` | 0x86ff0000+0x10000 | 0.06 | 静态 reg，no-map | dtsi:44-51【已核实】 |
| 4 | `qdma0_buf` | 0x87000000+0x2000000 | 32.00 | 静态 reg，no-map | dtsi:53-56【已核实】 |
| 5 | `qdma1_buf` | 0x89000000+0x1000000 | 16.00 | 静态 reg，no-map | dtsi:58-61【已核实】 |
| 6 | `npu_pkt` | 0x8a000000+0x2C00000 | 44.00 | 静态 reg，no-map | wlan-dtsi:14-17【已核实】 |
| 7 | `npu_txpkt` | 0x8cc00000+0x4000000 | 64.00 | 静态 reg，no-map | wlan-dtsi:19-22【已核实】 |
| 8 | `npu_txbufid` | 0x90c00000+0x7000 | 0.03 | 静态 reg，no-map | wlan-dtsi:24-27【已核实】 |
| 9 | `npu_ba` | 0x90c07000+0x200000 | 2.00 | 静态 reg，no-map | wlan-dtsi:29-32【已核实】 |
| 10 | `npu_dma` | shared-dma-pool，pool=12 MiB，落在 0x91000000..0xC0000000 | 12.00 | **动态** pool，非固定基址 | dtsi:63-70【已核实】 |
| — | **合计** | | **182.09** | 静态 170.09 + 动态 12.00 | 无重叠（见 E9） |

**"182 与各项相加是否一致"**：一致，但精度应写 **182.09**（V2:443 的"≈0.1 小表"实际是 ramoops 64 KiB + txbufid 28 KiB = 92 KiB = 0.09 MiB）。**"2,048−182=1,866 是否自洽"**：算术自洽（1,865.91），但它是"**交给内核的物理内存**"，不是 MemTotal——这条是 v2 最需要改的一句（见 E1）。

### 表 2：三个口径（禁止混用）

| 口径 | 值（MiB） | 定义 | 证据 |
|---|---:|---|---|
| A. 物理 DRAM | 2,048.00 | DDR4 2 GiB 封装容量 | u-boot DTS `memory@80000000 reg=0x80000000`【已核实】 |
| B. 交给内核的物理页 | 1,865.91 | 2048 − no-map 182.09 | 表 1【已核实】 |
| B'. 另一写法 | 2,046.00 − 180.09 | u-boot `/chosen` 带 `linux,usable-memory-range=0x80200000,0x7fe00000`（2046 MiB），此时 atf 2 MiB 落在范围外不再重复计 | `an7581-xr1710g-ubi.dtb`（u-boot 侧）【已核实】**结论与 B 相同** |
| C. `MemTotal`（Linux 可见） | **1,813.91**【强推算】 | B − 内核启动保留 52.00 | 见表 2a；需 `/proc/meminfo` 定案 |

表 2a 内核启动保留 52.00 MiB（**全部从 MemTotal 中消失**，不属于"Linux 内部分配"，不可重复计入）：

| 项 | MiB | 依据 |
|---|---:|---|
| vmemmap（`struct page` 数组，524,288 页 × 64 B） | 32.00 | 4 KiB 页 + MEMCG，memblock 预留【强推算】 |
| swiotlb 池 | 2.00 | `arch/arm64/mm/init.c:343-355` 分支：`max_pfn<=dma_limit` → `min(64, mem/1024)` = 2 MiB【已核实代码】 |
| kernel Image（运行态 text+rodata+data+bss） | 14.23 | `build_dir/.../Image` = 14,923,784 B；`gemtek_xr1710g-ubi-kernel.bin` = 7.02 MiB(lzma)【已核实文件】+【待实测驻留】 |
| 页表/percpu/vmalloc 元数据 | ~3.77 | 4 核 × per-cpu + 早启动页表；与 Image 合计取整 52 MiB【强推算】 |

### 错误/重复/遗漏清单（v2 → v3 修正）

- **E1（口径错，最重要）** `MemTotal≈1,866`（V2:22/445/820/983）漏扣内核启动保留：vmemmap 32 + swiotlb 2 + Image 14.23 + 页表/percpu≈3.77。修正：**MemTotal≈1,813.91（带 1,795–1,820）**，必须用 `/proc/meminfo` 逐台定案。若实测 X，本报告 page cache 与 MemFree 行按 `X−其他行` 平移。
- **E2（精度）** no-map 写 182 会吞掉 0.09 MiB；写 **182.09**。
- **E3（重复计）** V2:449-455 把"内核/驱动+系统+网络状态 ≈430"放在 Linux 侧，但又用 2048−182 = 1866 作分母，隐含"内核静态=0"。v3 要求：该行**只能**装 slab/skb/conntrack/nft 等**动态**对象，Image/vmemmap/swiotlb 归表 2a。
- **E4（门禁不可执行）** V2:456/820/852 用 `PSI memory avg10<1%` 验收，但本内核 **`# CONFIG_PSI is not set`**【已核实 `linux-7.4-rc4/.config`】→ `/proc/pressure/memory` 不存在。替换为 `/proc/vmstat`：`pgsteal_direct`、`allocstall_*`、`pgscan_kswapd`。
- **E5（数字来源错）** "conntrack 封顶约 262k 流"（V2:449）不是本内核默认值：`nf_conntrack_core.c:2642-2667` 在 2 GiB 上给出 `htable_size=65,536`、`max_factor=1` → **默认 max=65,536**；262k/400k/512k 都必须 `sysctl` 显式写。且 262k 条目 ≈ 96 MiB，不能埋在 430 行里。
- **E6（假达成绩效）** `page cache≥933 MiB`（V2:455）以 `Cached` 计，而 **tmpfs/shmem 也计入 Cached 且无 swap 时不可回收**（r5b:17、r5b:250 已指出）。v3 口径：`page cache 可回收部分 = Cached − Shmem − Dirty − Writeback`，Shmem ≤32 且不参与达标。
- **E7（门禁失效）** r2b:19 的"低 1 GB 预留率>25–30% 会打崩 32 位 DMA 页"在本内核**不成立**：DT 无 `dma-ranges`，`arch/arm64/mm/init.c:146-160` 令 `zone_dma_limit` 取 `U32_MAX`，`arm64_dma_phys_limit=max_zone_phys()` = 2 GiB → **全部 2 GiB 同属一个 ZONE_DMA，ZONE_DMA32/NORMAL 为空**。所以 64 MiB `npu_page` 的代价就是 `MemTotal−64`，不是"打崩 DMA32"。别再把它当拒绝预留的理由，也别当安全理由。
- **E8（口径自相矛盾，去 AI 后作废）** `xr-ai-gw` 的 512（V2:451）/640（V2:813）/768（r5b P3）三处不一致；v3 删除整段，不再引用。
- **E9（重叠检查，无错）** 10 个节点两两不重叠，且 0x8a000000..0x90e07000 首尾相接（pkt→txpkt→txbufid→ba）。`npu_dma` 的 alloc-range 起点 0x91000000 在 `npu_ba` 结束 0x90e07000 之后 1.98 MiB，安全【已核实】。

## 2. 去 AI 后的重分配（300 MiB 去哪了）

删除项（全部为 Linux 侧可回收对象，不是物理预留）：`xr-ai-gw` 常驻 + RAG 索引（≤128）+ 响应缓存 32 + 审计 32 + embedding 60–80 ≈ **300 MiB**（V2:451）；host LLM 默认已为 0（V2:452）；M4/AI 控制页/模型缓存对 DRAM 贡献 0。当前 `.config` 里**根本没有这些包**（无 xr-ai-gw/RAG/LLM），所以这是"计划项释放"，账上必须真的重分配，否则只是把 MemFree 抬高。

表 3（300 MiB 分配去向，合计 = 300.00）：**这是"分得量"口径，不是对 v2 行目的逐行加减**——v2 把 12 类对象合并成"内核/驱动+系统+网络状态 430"与"遥测/抓包环 64–128"两行，v3 拆成 11 个可实证行（绝对值见 §4 表 5），故此处只给分配额。

| 消费者（v3 行） | 分得 MiB | 依据 | 硬上限 |
|---|---:|---|---|
| conntrack 400k 条 | 50.00 | 每条约 384 B（含 slab）+ 哈希桶（64k 桶 ×16 B = 1 MiB）；`/proc/slabinfo` 可校准 | 512k / 192 MiB |
| nft/banIP/ACL 2M 条 | 44.00 | hash 集元素 ≈48 B（key 4/16 B + ext）；情报库 1–3M 行为常态 | 4M / 300 MiB |
| 软件流表 256k | 25.00 | nf_flowtable 条目 ≈200 B（128k→256k 增量） | 1M / 191 MiB |
| pcap 取证环 96 MiB | 32.00 | `AF_PACKET` tpacket_v3 固定环（**内核页，非 page cache**）；10G 全量 256 MiB≈0.2 s，C 档 409.26 MiB≈0.33 s | A/B 256 MiB；C 档 opt-in 512 MiB |
| 遥测/日志 host 环 24 MiB | 8.00 | 与 NPU TLM 对应，NPU 侧仅 16 lane×64×16 B = 16 KiB | 48 MiB |
| socket/代理缓冲 40 MiB | 8.00 | `tcp_rmem/wmem` 限额 + 连接数上限（见 §5.2） | 80 MiB |
| AOT/热表/DNS 域名表 32 MiB | 8.00 | 用户态只读热表 + DNS 缓存 | 48 MiB |
| slab（大表带来的对象/桶元数据） | 16.00 | 上表对象量的 10–20% 元数据 | 随表 |
| **page cache（必须真实工作集支撑）** | **109.00** | 威胁情报只读语料/根文件系统/日志/固件包（见 §5.1） | 余额 |
| **合计** | **300.00** | 191 MiB 进确定性消费者 + 109 MiB 进 page cache | |

**分配原则（写进 v3 基线）**：能进"确定性表"的，不进 page cache；page cache 只承接"有真实只读工作集"的部分，超出部分按 §5.1 的 `vmtouch` 结果打折记账，**不得作为"利用率"宣称**。

## 3. 六项裁决

表 4（"回收 MiB"= 真正从 no-map 变回 Linux 的物理内存）：

| 项 | 裁决 | 回收 MiB | 前置/风险 |
|---|---|---:|---|
| 1 MiB 状态区（原 AI Arena，0x84040000–0x84140000） | **立即做：改为 `DP_Arena`** | **0** | 它在 `npu_binary` 内、且位于固件 2 MiB DRAM 窗口（`LD`: DRAM LENGTH=2M，`ASSERT __stack7/__image_end ≤ 0x84180000`）→ **不 shrink npu_binary 就永远回不到 Linux**；"还给 Linux"判为**不做**（要改 link.ld 窗口 + 驱动 MIB10，收益 1 MiB，风险远大于收益）。布局以 `v3-npu-realloc.md §5.1` 的 `DP_Arena` 表为准（4 KiB header + 384 KiB 采样 + 128 KiB 事件 + 256 KiB 冷状态 + 64 KiB 重组 + 8 KiB 水位 + 32 KiB 老化 + 16 KiB 自源 + 96 KiB 聚合 + 36 KiB 守卫/保留 = 1,024 KiB）；原 4+504+4 的 AI Bank 划分作废 |
| `npu_binary` 10 → **3 MiB**（保守） | **实测后做** | **7.00** | 实测 E1-a：主机预写魔数到 `0x84300000–0x849FFFFF`（`0x84200000` 的 1 MiB 留给 MIB10 数据段），跑 24 h（含 Wi-Fi 满载）后读回 + 查 NPU `trap_cnt`；关键风险：`NPUc:861-863` 把 **MIB10 = fw_res.start + 0x200000** 交给固件当数据段基址 → 3 MiB 窗口仍包含它，无需重定向；裁到 2 MiB 时才会指向 Linux 内存，必须重定向。固件本体仅 125,832 B（rv32）+ 3,092 B（data），驱动上限 2 MiB/64 KiB（`NPUc:37-38`）【已核实】 |
| `npu_binary` 10 → **2 MiB**（激进） | **实测后做（需额外证明）** | **8.00** | 追加条件：证明固件从不使用 [2,10) MiB 且 MIB10 已重定向；否则固件写 Linux 页 → 静默踩内存。**不进基线** |
| 64 MiB `npu_page` N6（0xBC000000–0xC0000000） | **不做（去 AI 后无消费者）** | 0（避免损失 64） | 原用途是权重 A/B + 特征镜像（V2:466-471），AI 删除后只剩"事件/遥测环"需求，8–16 MiB 用回收区即可。另按 E7，它的代价只是 MemTotal−64，不是 DMA32 崩溃。若将来做，上限 **16 MiB**，且需 `有效字节/预留≥10%/60 s` |
| `npu_dma` 12 MiB | **立即保持；实测后复核** | 上限 **4.00** | `NPUc:3359-3365` 用 `of_reserved_mem_device_init_by_name(dev,"dma")` 把 12 MiB 绑成 **NPU 设备的 coherent 池**；"mt76 占 10.7 MiB"在驱动里没有直接路径证据（wlan 交接只传 pkt/tx-pkt/tx-bufid/ba，`NPUc:1508-1545`）→ 【待复核】。测法：`gen_pool_size/gen_pool_avail` 三行打印或 devmem 魔数读回；若占用 ≤8 MiB 则改 8 MiB，回收 4 |
| qdma0 32 + qdma1 16 MiB | **立即不动；实测后最多 −16** | 上限 **16.00** | 驱动按 `rmem->size / buf_size` 反推硬件转发描述符数（`ETh:1959-1990`，2 KiB/1 KiB）→ 当前各 16,384 desc；寄存器上限 `GENMASK(16,0)`=131,071（`airoha_regs.h:828`）→ 池大小由 DTS 决定、**不是硬件上限**，理论可缩；但这是 HW 转发缓冲，缩容须过丢包/水位压测 |
| ramoops 64 KiB / atf 2 MiB | **不动** | 0 | ramoops 是 pstore 唯一现场；atf 归属需 `/proc/iomem`+ATF 启动日志确认后另议 |

**回收上限合计**：立即 **0**；实测后 **7+4+16 = 27.00 MiB**（激进路线再加 1 MiB，共 28）。这些内存在 A/B 表中**尚未计入**（保持 2048 合计不变），落地时按 §5.6 平移给 page cache 或 conntrack。

## 4. 精确预算表（每档合计 = 2048.00 MiB）

表 5 档 A：**clean / 无 AI 稳态默认档**（大表优先，低风险）

| 行 | MiB | 类 | 说明 |
|---|---:|---|---|
| no-map 预留（表 1） | 182.09 | 物理 DRAM | 固件/QDMA/NPU/WiFi，不可回收 |
| 内核启动保留（表 2a） | 52.00 | 物理 DRAM | 不进 MemTotal |
| **MemTotal（Linux 可见）** | **1,813.91** | — | 以下各行之和 |
| SReclaimable slab（dentry/inode/netlink） | 48.00 | 可回收 | 受 inode 数上限约束 |
| SUnreclaim slab + 内核动态页（mt76/npu/netdev/skb cache） | 88.00 | 不可回收 | 随 Wi-Fi 7 + 3 条 NPU 通道 |
| 用户态常驻 anon（procd/netifd/ubus/hostapd/wpad/dnsmasq/odhcpd/logd/uhttpd） | 44.00 | 不可回收 | 无 AI 后的真实基线【待实测基线】 |
| conntrack 400k 条 | 146.48 | 不可回收 | 384 B/条【强推算】，`slabinfo` 校准 |
| nft/banIP/ACL 2M 条 + 规则链 | 108.00 | 不可回收 | 48 B/条 + 桶/规则 |
| 软件流表 256k | 48.83 | 不可回收 | 200 B/条 |
| socket/代理缓冲 | 40.00 | 不可回收 | 见 §5.2 压力值 |
| pcap 取证环（tpacket_v3） | 96.00 | 不可回收 | 内核页，不是 page cache |
| 遥测/日志 host 环 | 24.00 | 不可回收 | 与 NPU TLM 对齐 |
| AOT/热表/DNS 域名表 | 32.00 | 不可回收 | 只读热表 |
| page cache（Cached−Shmem−Dirty−Writeback） | 256.00 | 可回收 | 上限 `min(F,256)`，F 为实测可读文件字节；当前 UBI 439 MiB、rootfs 约 29 MiB；不足部分回 MemFree |
| MemFree | 882.60 | 空闲 | A 档不设上限；清洁档不追求 97% |
| **合计** | **2,048.00** | | |

表 6 档 B：**重控制面/大表档**（也是压测档）

| 行 | MiB | 类 |
|---|---:|---|
| no-map + 内核启动保留 | 234.09 | 物理 |
| SReclaimable slab | 56.00 | 可回收 |
| SUnreclaim slab + 内核动态页 | 112.00 | 不可回收 |
| 用户态 anon | 56.00 | 不可回收 |
| conntrack 512k | 187.50 | 不可回收 |
| nft/banIP 4M + 规则 | 200.00 | 不可回收 |
| 软件流表 512k | 97.66 | 不可回收 |
| socket/代理缓冲 | 64.00 | 不可回收 |
| pcap 取证环 | 192.00 | 不可回收 |
| 遥测/日志环 | 32.00 | 不可回收 |
| AOT/热表 | 40.00 | 不可回收 |
| page cache | 256.00 | 可回收（`min(F,256)`；F 不足回 MemFree） |
| MemFree | 520.75 | 空闲（B 档不设上限） |
| **合计** | **2,048.00** | |

表 7 档 C：**极限/取证档**（单列，不与 A/B 混用；只在短窗口使用）

| 行 | MiB | 类 |
|---|---:|---|
| no-map + 内核启动保留 | 234.09 | 物理 |
| SReclaimable slab | 64.00 | 可回收 |
| SUnreclaim slab + 内核动态页 | 112.00 | 不可回收 |
| 用户态 anon | 64.00 | 不可回收 |
| conntrack 512k | 187.50 | 不可回收 |
| nft/banIP 6M + 规则 | 300.00 | 不可回收 |
| 软件流表 1M | 190.73 | 不可回收 |
| socket/代理缓冲 | 80.00 | 不可回收 |
| pcap 取证环 | 409.26 | 不可回收（仅 C 档，需真实取证消费者） |
| 遥测/日志环 | 48.00 | 不可回收 |
| AOT/热表 | 48.00 | 不可回收 |
| page cache | 256.00 | 可回收（要求实测 F≥256；否则不启用 C） |
| MemFree | 54.42 | 空闲（C 档 3% 硬顶） |
| **合计** | **2,048.00** | |

表 8 验收门禁（三档通用，替换 V2:852 的 PSI 项）

| 指标 | A | B | C | 测法 |
|---|---:|---:|---:|---|
| MemTotal | 1,813.91（定案值 X） | X | X | `/proc/meminfo` 每次开机一致 |
| MemFree | 不设上限（规划 882.60） | 不设上限（规划 520.75） | ≤54.42 | 1 Hz 采样 |
| page cache（Cached−Shmem−Dirty−Writeback） | `min(F,256)`，驻留≥95% | `min(F,256)`，驻留≥95% | `min(F,256)`，驻留≥95% | `meminfo` + `vmtouch`/`mincore` |
| Shmem（tmpfs） | ≤32 | ≤32 | ≤32 | `meminfo` Shmem |
| MemAvailable | ≥300（目标 ≥1,150） | ≥300（目标 ≥800） | ≥300（目标 ≥350） | `meminfo`；用 §5.3 自算对照 |
| 物理占用 `(MT−free)/MT` | 仅报告（估算 51.3%） | 仅报告（估算 71.3%） | ≥97.0% | 仅 C 以此作 97% 门禁；A/B 不造假 |
| 内核页（不可回收）占比 | ≤13% MT | ≤16% MT | ≤19% MT | SUnreclaim+内核页/MT |
| OOM / direct reclaim | 0 / 0 | 0 / 0 | 0 / 0 | `oom_kill`、`pgsteal_direct`、`allocstall_*` |
| kswapd 扫描 | `pgscan_kswapd` < 50 MiB/min 且无连续 5 min 增长 | 同 | 允许短时（≤60 s） | `/proc/vmstat` |
| 压力信号 | 用 `allocstall` 代替 PSI：`allocstall_normal`=0、`allocstall_dma`=0 | 同 | ≤1 次/分钟 | `/proc/vmstat`（E4） |
| swap/zram | 无 swap 设备、ZRAM/ZSWAP 未编译 | 同 | 同 | `.config`【已核实】+ `swapon -s` 空 |
| B1/B3 回归 | 吞吐 ≥基线−2%、p99 ≤基线+5% | 同 | 仅取证窗口 | 压测脚本 |

> **C 档启用条件**：① UBI 实测可读文件 F≥256 MiB；② 409.26 MiB pcap 环有真实取证消费者，持续排空、可紧急收缩；③ B1/B3 窗口暂停环写入。任一项不满足即退回 A/B，不启用 C、不把差额伪装成 page cache。**A/B 的 page cache 上限是服务上限，不是必须填满的配额。**

## 5. 验证矩阵

> **测试工具前提**：当前镜像 `perf`/`iperf3` 为 `=m`，`conntrack`/`tcpdump`/`stress-ng` 未选，`vmtouch`/`rt-tests` 无包。以下命令由测试镜像加包或主机侧采集完成（`/proc`、`mincore` 小工具、包计数）；生产镜像不增加常驻工具。

**5.1 填满 page cache 而不触发 OOM**
1. 只读语料放 squashfs/只读 UBI 卷；先实测可读文件总字节 F，`vmtouch -t` 或 `mmap+mincore` 顺序触碰，目标 = `min(F,256)` MiB（A 档）；**禁止 tmpfs**（Shmem 不可回收，E6）。F 不足时差额回 MemFree，不伪造缓存。
2. 每 10 s 记录 `Cached/Shmem/Dirty/Writeback/MemAvailable`；`Dirty+Writeback ≤ 32 MiB`（UBIFS 回写慢，脏页≠可回收）。
3. cache 到位后**不再新增消费者**；若 `pgsteal_direct>0`，先降 pcap 环（唯一可即时释放的大块内核页）。
4. 达标判定：`Cached−Shmem−Dirty−Writeback ≈ min(F,256)` 且 `mincore` 驻留率 ≥95%；否则该部分按"自然填充"折扣，不计绩效。

**5.2 表类压力值（B/C 档）**
- conntrack：`iperf3 -P 64` × 多端口 + `nc -z` 目的端口扫描制造五元组，`conntrack -C` 爬到 400k/512k；同时 `cat /proc/slabinfo | grep nf_conntrack` 记录 `objsize/active_objs`（**这是唯一能证明 384 B/条的实测**）。
- nft：脚本化 `nft add element inet banip <set> { a.b.c.d }` 灌到 2M/4M/6M，记录 `nft list ... | wc -l` 与 `SUnreclaim` 增量。
- 流表：`nft ... flowtable` 命中率 + `nf_flowtable` slab。
- socket/代理：`tcp_rmem/wmem` 限 4 MiB，连接数 × 平均占用 ≤40/64/80 MiB，用 `ss -m` 求和校验。
- pcap：`tcpdump -B 98304`（96 MiB 环）跑 1 Mpps 30 min，观察 `MemFree` 不塌、无 `allocstall`。

**5.3 MemAvailable 估算误差**
自算 `A' = MemFree + (Cached−Shmem−Dirty−Writeback) + SReclaimable − watermark_high(≈24)`,与内核 `MemAvailable` 对比；连续 24 h 每 10 s 采一次，输出 `|A'−A|/A` 的 p50/p95。误差 >10% 或 `A' > A` 持续出现时，以 **A'** 为门禁（内核估算在无 swap 时偏乐观）。

**5.4 无 swap 峰值**
A/B/C 三档各跑一次 30 min 满负载（多流 + 大表 + 环满），记录 `OOM=0/direct=0/kswapd 扫描`，并做一次"故意越界"演练（把 conntrack 上限临时 +200% 直到 OOM）记录首杀对象与 cgroup `memory.events`。**保护项**：`netifd/hostapd` 等 `oom_score_adj=-900`（V2:813），AI-less 后这仍是数据面底线。

**5.5 回滚**
DTS 类改动（`npu_binary` 3/2 MiB、`npu_page`、`npu_dma` 8 MiB）只走 RAM-only DTB：`tftpboot` 覆盖测试前先在主机侧备份 `image-*.dtb`，回滚 = 重新 tftp 原 DTB + 断电复位；参数类（`nf_conntrack_max`、`rmem_max`、`nft` 表）回滚 = 一个 `sysctl -p` + `nft flush` 脚本，保留原 `/etc/sysctl.conf`。**每次改动前记录 表 8 全字段基线**，回滚判据 = 任一字段越线即回。

**5.6 证明内存真被用（不是账面空闲）**
- slab 实证：`/proc/slabinfo` 的 `nf_conntrack`/`nft_trans`/`kmalloc-*` 活跃对象数 × objsize ≈ 预算行（误差 ≤10% 才认）。
- pcap/环：`/proc/net/packet` 与 `tpacket` 统计、环 `tp_status` 计数。
- no-map 区有效字节：预写魔数 → 运行 60 s → 读回，`有效字节/预留 ≥10%` 才保留（V2:469 的判据同样适用于 `npu_dma`/`npu_binary` 回收验收）。
- page cache 真实性：`vmtouch` 报告 + `mincore(2)` 驻留位图；未驻留即视为 free。
- **反例检查**（必做）：把 page cache 目标从 `min(F,256)` 降 64 MiB，其余不动，看 `MemFree` 是否近似上升 64 MiB——若升，说明该 64 MiB 是账面而非工作集，A 档如实扣减。

## 6. v3 摘要（可直接粘进正文，12 行）

1. no-map 实测口径 **182.09 MiB**（静态 170.09 + `npu_dma` 动态 12.00），十项相加无重叠；"182"应改 182.09。
2. **三口径分开**：物理 **2,048** / 交给内核 **1,865.91** / `MemTotal`**≈1,813.91**；v2 的 1,866 是第二口径而非 MemTotal（漏 vmemmap 32 + swiotlb 2 + Image ~15 + 页表 3）。
3. `swiotlb=2 MiB`、单 `ZONE_DMA`（全 2 GiB）已由内核代码核实；"低窗>30% 会打崩 DMA32"的门禁作废。
4. `PSI` 本内核未编译 → 验收改用 `pgsteal_direct/allocstall/pgscan_kswapd`。
5. 仅 C 拉满档以 `MemFree≤54.42` 为硬顶；A/B 不设 free 上限（清洁档保留 882.60/520.75 MiB 余量），**不以 free 低为成绩**；成绩是"page cache 真实工作集 + 表对象实证"。
6. 去 AI 释出 **300 MiB** 按"分得量"重分配：conntrack 50、nft 44、流表 25、pcap 32、遥测 8、socket 8、热表 8、slab 16、page cache 109（=191 进确定性消费者 + 109 进需 vmtouch 证明的 cache）。
7. 1 MiB 原 AI Arena：**立即改 NPU 确定性用途**（事件环 A/B + AOT 热片 + 栅栏），回收 0；还给 Linux 判不做（要改固件 2 MiB 窗口）。
8. `npu_binary` 10→3 MiB：实测后做，回收 **7 MiB**；3 MiB 窗口仍包含 `MIB10=start+2 MiB`（保留 1 MiB 数据段），无需重定向，须核对 stock 契约并证明固件不用 `0x84300000–0x849FFFFF`。10→2 MiB 需追加证明（回收 8），且必须重定向 MIB10；2 MiB 档不纳入 v3。
9. `npu_page` 64 MiB：**不做**；若做上限 16 MiB。`npu_dma` 12 MiB：保持，复核后可收 4 MiB。qdma 48 MiB：保持，压测后最多收 16 MiB。
10. 回收上限：立即 **0**，实测后 **27 MiB**（激进 28），全部需先过"有效字节/预留 ≥10%"。
11. 三档预算（A 稳态/B 大表/C 取证拉满）**合计均 = 2,048.00**：page cache 256 / 256 / 256（均 `min(F,256)`，F 不足回 free）；MemFree 882.60 / 520.75 / 54.42；MemAvailable 目标 1,150 / 800 / 350（地板 300）；仅 C 以物理占用 97% 为门禁，A/B 不造假。
12. 成立条件：slabinfo 与 `vmtouch` 双证明；任一档出现 `direct reclaim/allocstall/OOM` 即降档（先降 pcap，再降 conntrack/nft）。

### 待实测清单（按优先级，全部不得进基线）

| # | 项 | 方法 | 决定什么 |
|---|---|---|---|
| M1 | `MemTotal` 定案（预期 1,795–1,820） | `/proc/meminfo` + `dmesg`（匹配 Memory/Reserved）+ `/proc/iomem` | page cache/MemFree 行按 X 平移 |
| M2 | 内核启动保留实测 | `dmesg` 的 swiotlb/vmemmap 行 + `MemTotal = 2048−182.09−X` 反算 | 表 2a 的 52.00 修正 |
| M3 | `nf_conntrack` objsize/条 | `/proc/slabinfo`（无流量/400k 两态） | 384 B/条 ±，conntrack 行重算 |
| M4 | 固件是否使用 `0x84300000–0x849FFFFF` | 魔数预写（`0x84200000` 留给 MIB10 数据段）+ 24 h 满载读回 + `trap_cnt` | 7 MiB 回收是否成立 |
| M5 | `MIB10` 契约与 3 MiB 窗口 | 读 `NPUc:861-863` + 改 DTS 到 3 MiB + 固件实跑；2 MiB 档另做重定向 | 3 MiB 窗口是否足够；2 MiB 档是否需要重定向 |
| M6 | `npu_dma` 池实际用量 | `gen_pool_size/avail` 打印或魔数读回 | 12→8 MiB（收 4） |
| M7 | qdma0 16,384 desc 是否过剩 | 缩到 8,192 desc + 丢包/水位压测 | 32→16 MiB（收 16） |
| M8 | 用户态基线 RSS / slab 基线 | 无 AI 固件上空载 24 h | A 档 44/88 两行 |
| M9 | page cache 真实工作集与 F | `vmtouch` + `mincore` + 5.6 反例检查；统计 UBI 可读文件 F | `min(F,256)` 是否成立；C 档是否具备 F≥256 |
| M10 | MemAvailable 自算误差 | 5.3 的 24 h 对照 | 门禁用 A' 还是内核值 |

---
**不改动声明**：本报告只新增本文件；未改 DTS/驱动/配置，未提交 git。所有【已核实】结论均可用上述行号在仓库内复现；任何"回收 MiB"在对应 M 项通过前**不进基线**。
