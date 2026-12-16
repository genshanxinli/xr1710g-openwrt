# T4 · 2 GB 内存架构与有效利用率（v3）

> 目标平台：Gemtek XR1710G（AN7581GT，4×Cortex-A53，2 GiB DDR4-2666，512 MiB SPI-NAND，MT7996，无 USB）。
> 硬条件：4×A53@1.35 GHz（默认/持续基线待核，1.35 GHz 为 turbo OPP）；2 GB DRAM；v3 已裁设备端运行时 AI（默认镜像无 AI/无 LLM/无 RAG 守护进程）。
> 证据等级：**【已核实】**＝本仓库 DTS/驱动/内核源码/编译产物/实机日志；**【同板族】**＝W1700K 公开启动日志 + t6 外部情报；**【推算】**＝写明假设；**【待实测】**＝须 HIL。
> 配套脚本：`docs/npu-moonshot/refactor-v3/reports/mem_budget.py`（stdin 无依赖，`dts`/`budget`/`check` 三个子命令，可复算本报告全部表格与现场门禁）。
> **主方案追补（2026-12-16）**：主方案新增 **A-max/B-max 拉满档**（有界环 1,175/907 MiB、MemFree 55 MiB、物理占用 97.0%、MemAvailable≈372/319 MiB），并已加入 `mem_budget.py`；同时统一 Shmem 上限口径（A 默认≤560、A-max≤1,250、B 默认≤700、B-max≤1,000、C≤72 MiB）——本报告 §5.1 表中 A 档 `Shmem≤320` 与 §2.2 预算（环 512+tmpfs16=528）不一致，以主方案 §5.2/附录 A #20 为准。
> 范围：仅写本文件与同目录 `mem_budget.py`；未改 DTS/驱动/内核配置，未 commit。

---

## 0. 结论速览

1. **no-map 数字准确**：XR1710G 实际 DTS（含 `an7581-npu-wlan.dtsi`）`no-map` 共 **10 个节点/池 = 186,460 KiB = 182.08984375 MiB**（ATF 2 + `npu_binary` 10 + ramoops 64 KiB + QDMA0 32 + QDMA1 16 + `npu_dma` 12 + `npu_pkt` 44 + `npu_txpkt` 64 + `npu_txbufid` 28 KiB + `npu_ba` 2）。v2 的“≈182 MiB”正确。
2. **v2 的 MemTotal≈1,866 MiB 不准确**：1,865.91 MiB = 2048 − 182.09 只是“扣 no-map 后的理论上限”，**没有扣内核镜像、DTB、vmemmap 页表元数据、SWIOTLB、早期页表/其他 memblock 保留**。同板族 W1700K 启动日志（`Memory: 1865476K/2095100K available … 226180K reserved`）表明 Linux 实际可用仅 **≈1,822 MiB**（更严格的内核语义：physpages 2,095,100K − reserved 226,180K = 1,868,920K = **1,825.1 MiB** totalram，`free_initmem` 后再 +≈1 MiB；日志第一个数 1,865,476K 是打印时 `nr_free_pages()`≈1,821.8 MiB，不是 MemTotal）。本报告按 lead 指示采用 **MemTotal 预算分母 M=1,822 MiB（保守侧；XR1710G 实测 `/proc/meminfo` 优先）**，差异 44 MiB 就是 boot/kernel 固定保留。若 XR 因 `npu_dma` 12 MiB/ramoops/内核镜像更大比 W1700K 再低 ~12–15 MiB，则按实际 MemTotal 重跑脚本，不要硬套 1,822。
3. **page cache 目标重算**：50% 分母从 1,866 改为 1,822 → **911 MiB**（不是 933）；3% 的 MemFree 门禁从 55 MiB 改为 **≤54.7 MiB**。但 **“page cache≥911 MiB”在本机不可作为有效的 cache-heavy 门槛**：
   - `/proc/meminfo` 的 `Cached` **包含 `Shmem`（tmpfs/memfd）**，而 shmem 是 swapbacked、在无 swap 时**不可回收**，且**不计入 `MemAvailable`**（`MemAvailable` 用 `Active(file)+Inactive(file)`，源码 `mm/show_mem.c:33-73`）。用 `Cached` 达标等于用 tmpfs 冒充 page cache。
   - 真文件页缓存上限由后备存储决定：XR1710G 是 **512 MiB SPI-NAND，UBI 分区 0x1b700000 = 439 MiB**（`an7581-gemtek-common.dtsi:214-217`），扣 fit/rootfs（squashfs 约 11 MiB）后最多 ~420 MiB 可写层，且**无 USB**（t6）。真 page cache（`Cached−Shmem`）物理上不可能到 911 MiB；写 400 MiB 数据到 NAND 只为“填缓存”还会磨损闪存并挤占 OTA。
   - 因此 v3 口径：**真文件缓存上限 ≈ min(可用 UBI 数据, 工作集)**（A 档 320 MiB、B 档 256 MiB、C 档 64 MiB）；**遥测/采样环是 Shmem/memfd，必须单独显式列账且限额**；**有效利用率 = 有用工作集（真文件缓存 + 有界采样环 + 有界表/服务）÷ MemTotal**，不再用“MemFree≤55 + Cached≥933”这对在本机互斥/不可达的指标。
4. **v2 的“MemFree≤55 MiB”与“MemAvailable≥600 MiB”在本机无法同时诚实成立**：无 swap、无 zram、真文件缓存 ≤~420 MiB，若把 MemFree 压到 55 MiB，MemAvailable 最多约 55 + 0.95×420 + SRecl ≈ 450 MiB（<600）。v3 明确：**安全余量以 MemAvailable 为准（clean 推荐 ≥600、硬底 300；1B 维护档 ≥300），不以 MemFree→0 为 KPI**；只有夜间 1B 或带明确消费者的超大采样环才接近高物理占用（79–82%）。
5. **三档 2,048 MiB 预算（exact）**：
   - A clean 转发档：MemFree/余量 718 MiB，MemAvailable 估算≈1,035 MiB，真文件缓存 320 MiB，采样环 512 MiB，模型 0。
   - B 遥测/ACL 重载档：MemFree/余量 322 MiB，MemAvailable≈586 MiB，真文件缓存 256 MiB，采样环 640 MiB，流表/ACL 384 MiB，模型 0。
   - C 夜间 1B 本地 AI 档（v3 默认关闭，仅 opt-in 维护窗口）：1B Q4 权重 768 MiB + KV/运行时 320 MiB（共 1,088 MiB），MemFree/余量 370 MiB，MemAvailable≈436 MiB；**权重必须 RAM 加载（512 MiB NAND/无 USB 存不下 1B Q4 模型）**，仅维护窗口、非默认镜像。
6. **PSI/CPU_IDLE 缺口是门禁前置条件**：当前构建 `.config` 显示 `# CONFIG_PSI is not set`、`# CONFIG_CPU_IDLE is not set`、`# CONFIG_SUSPEND is not set`、`# CONFIG_TRANSPARENT_HUGEPAGE is not set`、`# CONFIG_CMA is not set`、`# CONFIG_ZRAM is not set`、`# CONFIG_ZSWAP is not set`、`# CONFIG_HUGETLBFS is not set`、`# CONFIG_KSM is not set`、`# CONFIG_DAMON is not set`、`CONFIG_LRU_GEN=y`、`CONFIG_SLUB=y`、`CONFIG_CGROUPS=y`、`CONFIG_MEMCG=y`、`CONFIG_HZ=250`（逐项已核实）。**v2 大量以 PSI memory avg10 为阈值，当前内核根本没有 `/proc/pressure/memory`，B10/降级逻辑不能按 v2 执行**。最小修复：`CONFIG_PSI=y`（`CONFIG_PSI_DEFAULT_DISABLED=n`）；可选 `CONFIG_LRU_GEN_STATS=y` 仅 HIL 诊断。若不改内核，必须用 §5 的 `MemAvailable + pgscan/pgsteal/allocstall/workingset_refault/kswapd 唤醒 + B1/B3` 替代 PSI，且把“无 PSI”写进门禁前置。cgroup v2 的 `memory.max/high/min` 内核已具备（MEMCG=y），但 OpenWrt 默认未挂载 cgroup2，需 init 脚本挂载并启用 memory 控制器。
7. **NPU 的 2 GB 增量首版不扩**：2 MiB 固件窗内 AI 裁掉后回收 **1 MiB A/B Arena + 35,776 B 栈后间隙 + 341,504 B 尾部 = 1,425,856 B（1.36 MiB）**可用（再留 256 KiB guard），但**首版不新增分配**；`npu_binary` 的 8 MiB（0x84200000–0x849FFFFF）仍是 E1 待测、不进预算；**`npu_page` 64–96 MiB 不建议做**（无 AI 消费者、吃 3.5–5.3% MemTotal、低窗预留率从 17.8% 抬到 24–26%、还要收紧 `npu_dma` alloc-ranges）。更值钱的是按上游 RFC 把 `npu_dma` 12→16 MiB（+4 MiB，mt76 已用 ~10.7 MiB，仅余 ~1.3 MiB）——但这会把 MemTotal 再降 4 MiB，需 HIL。
8. **最大风险（3 个）**：① PSI/CPU_IDLE 缺失 + cgroup2 未挂载，导致 v2 的压力门禁/降级无法落地，误把“没 PSI”当“没压力”；② 真 page cache 受 439 MiB UBI 限制而 v2 以 Cached≥933 为目标，若用 tmpfs/大环冒充会变成不可回收内存，挤压 MemAvailable/OOM；③ 夜间 1B 模型在 512 MiB NAND/无 USB 上无法持久化（只能 RAM 加载），且运行时独占 DDR 带宽，容易破坏 B1/B3；必须默认关闭、维护窗口、`memory.max`+`cpu.max`+退出恢复。
9. **L2 冲突（待实测）**：同板族启动日志 `L2C_type:256K_L2C+256K_SRAM`（t6 §? / 本地 `.npu-moonshot-tmp/hil-phase1-boot.log:115`）与 DTS `l2-cache { cache-size = <0x80000> }`（512 KiB，`an7581.dtsi:156-162`）不一致；若真实 L2 仅 256 KiB，**RAM 容量账本不变，但 A53 热工作集/LRU/页缓存局部性/NEON 吞吐与 L2 压力要按 256 KiB 重估**（见 §4.6）。

---

## 1. 2 GB 物理账本复算

### 1.1 DTS reserved-memory 逐项（源文件 + 编译 DTB 双核对）

已用树内 `dtc` 反编译 `image-an7581-gemtek_xr1710g-ubi.dtb` 与 `an7581.dtsi`/`an7581-npu-wlan.dtsi` 核对；U-Boot 板级补丁 `403-add-gemtek-xr1710g.patch:188-193` 给出 `memory@80000000 { reg = <0x0 0x80000000 0x0 0x80000000>; }`（2 GiB）与 `linux,usable-memory-range = <0x0 0x80200000 0x0 0x7fe00000>`（ATF 2 MiB 从 Linux usable 扣除）。

| 节点 | 物理基址 | 大小（hex） | 大小（KiB） | MiB | no-map | 归属/风险 |
|---|---:|---:|---:|---:|---|---|
| `atf@80000000` | 0x80000000 | 0x200000 | 2,048 | 2.0000 | 是 | 安全监控；U-Boot usable range 也除外 |
| `npu_binary@84000000` | 0x84000000 | 0xa00000 | 10,240 | 10.0000 | 是 | NPU 固件窗：已用 2 MiB，余 8 MiB 待 E1（见 §4） |
| `ramoops@86ff0000` | 0x86ff0000 | 0x10000 | 64 | 0.0625 | 是 | pstore |
| `qdma0-buf@87000000` | 0x87000000 | 0x2000000 | 32,768 | 32.0000 | 是 | 网络 QDMA0 |
| `qdma1-buf@89000000` | 0x89000000 | 0x1000000 | 16,384 | 16.0000 | 是 | 网络 QDMA1 |
| `npu-pkt@8a000000` | 0x8a000000 | 0x2c00000 | 45,056 | 44.0000 | 是 | WiFi RX 包缓存（NPU/WiFi 固定） |
| `npu-txpkt@8cc00000` | 0x8cc00000 | 0x4000000 | 65,536 | 64.0000 | 是 | WiFi TX 包缓存 |
| `npu-txbufid@90c00000` | 0x90c00000 | 0x7000 | 28 | 0.02734375 | 是 | TX bufid 表 |
| `npu-ba@90c07000` | 0x90c07000 | 0x200000 | 2,048 | 2.0000 | 是 | BA 节点池 |
| `npu-dma`（dynamic pool） | alloc-ranges 0x91000000…0xC0000000 | size 0xc00000 | 12,288 | 12.0000 | 是 | coherent pool；mt76 环/RRO/TXD 约 10.7 MiB（同板族 RFC 回复，t6），余约 1.3 MiB；外部 RFC 主张 16 MiB |
| **合计** | — | — | **186,460** | **182.08984375** | — | **低 1 GiB 预留率 17.78%**（警戒 30%） |

> 同板族 W1700K 公开日志列出的 8 项 no-map 合计 174,106 KiB = 170.025 MiB（含 ATF，`npu_txbufid` 26 KiB 与 XR 的 28 KiB 有 2 KiB 版差），其中**未列 `npu_dma` 12 MiB 与 ramoops**；本机 DTS 十项合计 186,460 KiB。**no-map≈182 MiB 这个数对 XR1710G 准确到 0.09 MiB 以内**（精确值 182.08984375）。

### 1.2 Linux 可见内存与 MemTotal：v2 的 1,866 为什么会错

1. **2048 − no-map = 1,865.910 MiB**——这是 v2 的 1,866 的来源。它假设 no-map 之外的所有 RAM 都被 buddy 管理，忽略了内核在 `memblock` 里的其他保留。
2. **arm64 启动还会保留**（本地内核源码可查）：
   - 内核镜像 `_text.._end`：本构建 `vmlinux.debug` 符号 `_text=0xffffffc080000000`、`_end=0xffffffc080e90000` → 大小 `0xe90000` = **14.5625 MiB**（与 `Image` 头 `image_size=0xe90000` 一致）；`__init_begin..__init_end` 恰为 1 MiB，`free_initmem()` 会归还 1 MiB 到 buddy，因此稳定态内核镜像净占用约 **13.56 MiB**。
   - DTB：编译后 33,676 B（约 0.032 MiB）。
   - vmemmap（`struct page` 数组）：2 GiB/4 KiB = 524,288 页 × 64 B = **32 MiB**（SPARSEMEM_VMEMMAP，由 memblock 分配后常驻；arm64 用 PMD 大页映射 vmemmap，但不免物理页）。
   - SWIOTLB：同板族日志 `software IO TLB: mapped [mem 0xfd6b0000-0xfd8b0000] (2MB)`（2 MiB，**落在高 1 GiB，不在 NPU 窗内**）；本内核若 `CONFIG_DMA_BOUNCE_UNALIGNED_KMALLOC`/swiotlb 默认启用也会保留。
   - 早期线性映射页表、memblock 元数据/保留区、FDT 自保留等若干 MiB（**待 HIL 实测，是 44 MiB 固定项里的余项**）。
3. **同板族 W1700K 启动日志（OpenWrt 6.12.74，t6 §3.1）**：`Memory: 1865476K/2095100K available (8320K kernel code, 824K rwdata, 1412K rodata, 832K init, 297K bss, 226180K reserved, 0K cma-reserved)`。
   - 内核 `mem_init_print_info()`（`mm/mm_init.c:2606+`）打印格式是 `%luK/%luK available`，第一个数是 **`nr_free_pages()`（打印时余页）**，第二个数是 `physpages`（`get_num_physpages()` = 2046 MiB − 4 KiB = 2,095,100 KiB；ATF 2 MiB 已被 usable range 去掉）。**第一个数不是 MemTotal，也不是 MemAvailable**。
   - `reserved = physpages − totalram_pages − totalcma_pages = 226,180 KiB = 220.879 MiB`；因此打印时 `totalram_pages = 2,095,100 − 226,180 = 1,868,920 KiB = 1,825.117 MiB`；`free_initmem` 后加 init 832 KiB ≈ **1,825.93 MiB**。**2,095,100 KiB 之外还差 2,048 KiB 是 ATF（不在 physpages）**。本报告按 lead 要求用更保守的 **1,822 MiB** 作为预算分母（比上述推算 MemTotal 低 ~4 MiB，属安全侧；与 2048−182 的 1866 相差 44 MiB）。
   - 注意 W1700K 的 8 项 no-map 未含 `npu_dma` 12 MiB；若 XR1710G 的 `npu_dma` + ramoops + 更大内核（14.56 vs 11.69 MiB）全部叠加，XR 真实 MemTotal 可能比 W1700K 再低约 12–15 MiB。**因此 XR1710G 上电第一件事必须是 `cat /proc/meminfo`（MemTotal）并回填脚本 `--memtotal`**；本报告的 1,822 是可复算基线而不是替代实测。
4. **复算公式**：
   `MemTotal_budget = 2048 − 182.0898 (DTS no-map) − 43.9102 (boot/kernel fixed) = 1,822.00 MiB`。
   `boot/kernel fixed` 与同板族日志吻合：182.09 + 43.91 = 226.00 MiB 固定；W1700K 的 `reserved` 220.88 MiB 相对 2046 MiB physpages，加上 ATF 2 MiB 正好 222.9 MiB 量级；差异来自板级内核/ no-map 组成不同。**以 `/proc/meminfo MemTotal` 为最终分母**。
5. **结论**：v2 “MemTotal≈1,866 MiB” 应改为 **“MemTotal≈1,822 MiB（同板族；XR 实测优先；若含 npu_dma 差异可能 ±12 MiB）”**；`MemTotal` 不是物理 RAM 减 no-map，任何以 1,866 计算的比例门禁都要按 `M/1822` 重标定。

### 1.3 Linux 可见内部账本（MemInfo 语义）

- `MemTotal`：buddy 管理的物理页总量（不含 no-map、内核镜像、vmemmap、DTB、早期保留等）。
- `MemFree`：未分配页；**低 MemFree 不等于高有效利用率**（空闲会被 page cache 填，但本机后备文件不足以填）。
- `Cached`（`NR_FILE_PAGES`）：**真文件页 + `Shmem`（tmpfs/memfd/GEM 等）**；`Shmem` 单独列。真文件页缓存 ≈ `Cached − Shmem`（严格说还含少量 swap cache，无 swap 时可忽略）。
- `AnonPages`：匿名映射/堆/栈（服务、KV/运行时、LLM 权重若经 anon 加载）；无 swap 时不可回收。
- `Slab`：`SReclaimable`（dentry/inode 等可回收）+ `SUnreclaim`（kmalloc/driver/网络表等不可回收）；报告里分别列账，不把 Slab 全当可回收。
- `PageTables`、`KernelStack`、`VmallocUsed`、`Percpu`、`Unevictable`：内核不可回收项；页表随容器/映射增加，必须单列。
- `MemAvailable`（`mm/show_mem.c:33-73`）：`MemFree − totalreserve + (Active(file)+Inactive(file)) × 折减 + SReclaimable/KERNEL_MISC_RECLAIMABLE − min(×/2, low)`；**不包含 shmem（swapbacked，在 anon LRU），也不包含未回收的 anon/slab**。它是估算值，**不是与 page cache 并列的物理池**——预算表里不能再把 MemAvailable 与 page cache 相加。
- 无 swap/zram 时，**Shmem 进入 anon LRU，与 anon 同属不可回收**；implication：`Cached` 高但 `Shmem` 占比高的系统 `MemAvailable` 会低，v2 的“Cached≥933 + MemAvailable≥600”双门槛在 Shmem-heavy 时根本不能同时成立。

### 1.4 地址空间归属：低 1 GiB / 高 1 GiB / NPU 窗

| 区域 | 范围 | 大小 | 归属与约束 |
|---|---|---:|---|
| 低 1 GiB（NPU 可见窗） | `0x80000000–0xBFFFFFFF` | 1024 MiB | Linux 可用部分 ≈ 1024 − 182.09 = **841.91 MiB**（扣 no-map）；NPU 只能直接寻址本窗（`CN/npu_op.c` 1 GiB 窗；Airoha/RFC 外部确认） |
| 其中 NPU/WiFi/QDMA no-map | 见 §1.1 | 182.09 MiB | 固定 pinned 池；`npu_binary` 2 MiB 固件窗 + 8 MiB E1 待证；`npu_dma` 12 MiB 余约 1.3 MiB |
| 其中 Linux 低窗普通内存 | 0x80200000–0x84000000 等 | ≈841.91 MiB | 内核/DTB/boot、skb、页缓存、服务；内核会把 32 位 DMA 页优先放低窗（`ZONE_DMA32`），低窗预留过高会先打崩 QDMA/WiFi DMA |
| 高 1 GiB | `0xC0000000–0xFFFFFFFF` | 1024 MiB | **仅 host 可用**；NPU 读到的是低 1 GiB 别名（DTS 注释 + 外部确认），不能把高半区页交给 NPU；SWIOTLB 落在此（0xfd6b0000） |
| NPU 直接可寻址 | `0x80000000–0xBFFFFFFF` | 1024 MiB | 仅透过已 pin/no-map 或 coherent pool/新 reserved 节点；**未预留的 host 页（即使物理在低窗）不能交给 NPU**（会被回收/迁移） |
| 新 `npu_page` 64–96 MiB 候选 | `0xBC000000–0xC0000000` | 64/96 MiB | 当前无节点、无消费者；若新增：低窗预留率 182.09→246.09/278.09 MiB = **24.0%/27.2%**，需收紧 `npu_dma` alloc-ranges 至 0xBC000000，收益未证，**v3 不做** |

> **低 1 GiB 空洞清单与风险**（r2b §7.1 + 本次复核）：
> - `0x80200000–0x84000000`（62 MiB）：内核镜像/DTB/boot 载荷区，**不可用**（本构建内核镜像 14.56 MiB + DTB 33,676 B；实际余量随内核大小变化，但不能用于常驻数据）。
> - `0x84A00000–0x86FF0000`（37.9 MiB）：RAM-only `tftpboot 0x85000000` 正落此区，测试会被覆盖；量产也不应作常驻。
> - `0x90E07000–0x91000000`（1.98 MiB）：`npu_ba` 尾到 `npu_dma` 起点的小空洞；未预留即会被 Linux 使用，拿出来需新 DTS 节点，太小不划算。
> - `0x91000000–0xBC000000`（688 MiB）：`npu_dma` 的 alloc-ranges 覆盖范围，但只有 `size=12 MiB` 属于池，其余是普通 Linux 低窗页；不能当“NPU 可支配的 688 MiB”。
> - `0xBC000000–0xC0000000`（64 MiB）：顶部连续空洞，可新增 `npu_page`，但需 DTS + 驱动交接 + `npu_dma` range 收缩 + 低窗 DMA 压力测试；**v3 否决 64–96 MiB 方案**。
> - 低窗预留率警戒线：**30%**（r2b）。当前 17.8%；加官方 RFC 的 16 MiB coherent pool（替换 12 MiB）→ 18.2%；加 `npu_page` 64 MiB → 24.0%；再加其他大预留会逼近 30% 红线。

---

## 2. 有效利用率最高：分层架构与三档 2048 MiB 预算

### 2.1 分层原则（cache-heavy，但不伪造 cache）

1. **先扣固定项**：DTS no-map **182.09 MiB** + boot/kernel/DTB/vmemmap 等 **43.91 MiB** = **226.00 MiB**，不参与 Linux 预算，不可回收。
2. **MemTotal 1,822 MiB 按用途分**：
   - **内核/基础服务/网络状态**（不可回收但必需）：SUnreclaim slab、SReclaimable slab、PageTables/vmalloc/percpu、用户态基础服务（wpad/netifd/dnsmasq/ubus/rpcd/uhttpd/ssh/procd/logd/usteer）、conntrack、nft/ACL、skb/socket/qdisc/neigh。
   - **有界确定性数据面**：遥测/采样环（memfd/shmem，带丢最旧与高水位计数）、NPU host 状态/遥测影子（4–8 MiB）、QoS 状态（NPU SRAM/DRAM，不占 host 表；host 只留影子）；**任何环都必须有消费者与排空上限，禁止“预留但从不读”**。
   - **真文件缓存（可回收，受 UBI 容量硬约束）**：只读 rootfs squashfs、本地 FTS5/BM25 索引文件（≤128 MiB，可选的确定性知识库索引）、文档/判据/固件包/日志 rollup；全部来自 UBI 文件，**不使用 tmpfs 冒充**，**不写 NAND 只为填缓存**。
   - **RAG 索引**：v3 已删设备端 AI/RAG 守护进程；若保留确定性本地检索，仅 FTS/BM25 索引文件（计入真文件缓存，不作为常驻 anon）；C 档必须卸载。
   - **可选本地小模型**：仅 C 档（维护窗口 opt-in，v3 默认 0）；1B Q4 权重 **RAM 加载**（tmpfs/memfd 或 anon，计入不可回收），**不能放页缓存**（UBI 装不下 768 MiB 模型文件且无 USB）。
   - **安全余量**：`MemFree/未分配余量` 作为独立平衡行；`MemAvailable` 是由 MemFree + 可回收 file cache + SReclaimable 推算的**派生量**，不是物理池，**不得与 page cache 重复相加**。
3. **为什么 A 档不全填满**：clean 转发档的真实工作集由“内核+服务+表+文件缓存（≤320 MiB）+有界环”决定；强行把 MemFree 压到 ≤55 MiB 只能要么吹大采样环（必须有消费者）、要么写 NAND 造假 cache、要么用 tmpfs/anon。三者都违背“有效利用、无 reclaim 抖动、不拖累数据面”。v3 给出各档真实工作点与可选拉满档（§2.5）。
4. **不采用**：zram/swap、THP always、CMA、mlock 大对象、drop_caches 制造空闲、把 LLM/RAG 塞满 anon、预留 `npu_page` 却不消费。

### 2.2 三档 2,048 MiB 预算表（MiB；每档合计 = 2,048.00）

> 固定行：`DTS no-map = 182.09 MiB`（精确 182.08984375）；`Boot/kernel fixed = 43.91 MiB`（与 1,822 分母校准；XR 实测后按 2048−182.09−MemTotal 重算）。表中 0 值行保留以对齐脚本。`MemFree/未分配余量` 包含所有未分配页；`MemAvailable_est` 为派生估算，不入表。

| 类别 / 行项（MiB） | A clean 转发档 | B 遥测/ACL 重载档 | C 夜间 1B 本地 AI 档（opt-in） | 说明 |
|---|---:|---:|---:|---|
| **DTS reserved-memory no-map** | 182.09 | 182.09 | 182.09 | 精确 182.08984375，10 项（§1.1） |
| **Boot/kernel fixed（镜像净+DTB+vmemmap+SWIOTLB+早期页表等）** | 43.91 | 43.91 | 43.91 | 与 MemTotal=1,822 校准；实际以 MemTotal 实测重算 |
| SUnreclaim slab + kernel stacks/drivers | 64 | 72 | 64 | 内核/驱动/网络不可回收 |
| SReclaimable slab（dentry/inode） | 24 | 32 | 16 | 可回收，计入 MemAvailable |
| PageTables + vmalloc + percpu + misc | 20 | 28 | 24 | 内核不可回收；不做 THP/CMA/hugetlb |
| 基础服务 anon RSS（wpad/netifd/dnsmasq/ubus/rpcd/uhttpd/ssh/logd…） | 64 | 64 | 64 | OpenWrt + Wi-Fi 7 控制面 |
| conntrack | 24 | 96 | 16 | A≈≤64k 流；B 上限 262,144 流；C 收缩 |
| nftables / ACL sets | 24 | 192 | 16 | A≈1M v4；B≈4M v4/混合集；硬上限 200 MiB |
| skb / socket / qdisc / neigh | 32 | 96 | 24 | 含 WiFi/PPE 未卸载路径缓冲 |
| NPU host status / telemetry shadow | 4 | 8 | 4 | NPU SRAM/DRAM 状态在 no-map 内另计；host 只读影子 |
| Host 遥测 / 采样 pcap 环（memfd/Shmem） | 512 | 640 | 64 | 有界、丢最旧、高水位计数；**不是 page cache、不计入 MemAvailable** |
| 其中：本地 FTS5/BM25 索引（真文件缓存） | 128 | 96 | 0 | 只读 mmap 文件，UBI 承载；v3 无 AI/RAG 守护进程，可选确定性检索；C 卸载 |
| 其中：其他热文件缓存（rootfs/docs/logs/firmware） | 192 | 160 | 64 | 真文件页（`Cached−Shmem`）；受 UBI 439 MiB 容量约束 |
| tmpfs scratch（Shmem） | 16 | 16 | 8 | 硬限额；无 swap 时不可回收 |
| 可选本地模型：1B Q4 权重（RAM 加载） | 0 | 0 | 768 | 非 page cache；UBI 存不下，需维护窗口从网络/外部 RAM 载入；默认 0 |
| 可选本地模型：KV/运行时/激活/批缓冲 | 0 | 0 | 320 | KV@2K q8≈31 MiB + graph/runtime 64–160 + 裕量；默认 0 |
| **MemFree / 未分配安全余量** | **718** | **322** | **370** | 平衡行；不是“浪费”，由 MemAvailable 门禁约束 |
| **合计（必须 2,048.00）** | **2,048.00** | **2,048.00** | **2,048.00** | 脚本断言；`python3 mem_budget.py budget` 可复算 |
| 派生：真文件缓存（FTS+其他） | 320 | 256 | 64 | `Cached−Shmem` 目标；上限≈UBI 可用空间 |
| 派生：Shmem（环+tmpfs；C 若权重用 memfd 另加 768） | 528 | 656 | 72（+768 若 memfd 权重） | 不可回收（无 swap），不计入 MemAvailable |
| 派生：MemAvailable_est（MiB） | ≈1,035 | ≈586 | ≈436 | = MemFree−reserve(~10) + 0.95×(真文件缓存+SRecl)；**估算，需实测** |
| 派生：物理占用率 `(MemTotal−MemFree)/MemTotal` | 60.6% | 82.3% | 79.7% | 不作为独立 KPI；C 若权重用 anon/memfd 仍占物理页 |
| 可选本地模型合计 | 0 | 0 | 1,088 | C 档仅维护窗口；退出后恢复 A 门禁 |

**三档使用场景与边界**
- **A（clean 转发档，默认）**：无 AI、无重载 ACL、采样环 512 MiB 作为有界取证/遥测缓冲（高水位可查，丢最旧有计数）；真文件缓存 320 MiB（FTS/索引 128 + rootfs/docs/logs/firmware 192，全部只读 mmap，UBI 容量允许范围内）。`MemAvailable_est≈1,035 MiB`，远高于推荐 600；`MemFree≈718 MiB`，**不满足 v2 的 MemFree≤55，但这是本机真文件缓存受限下不造假拉满的正确工作点**。若产品要求高物理占用，见 A′ 与 §2.5。
- **B（遥测/ACL 重载档）**：4M 级 ACL 192 MiB、262k conntrack 96 MiB、skb/qdisc 96 MiB、采样环 640 MiB、真文件缓存 256 MiB；`MemAvailable_est≈586 MiB`（略低于 600 推荐，但≥300 硬底；若需≥600 则把采样环降到 ~600 或 ACL 降到 ~160 重算）。必须验证 nft set 实际条目与内存（`nft list sets`/slab），不得预留不用。
- **C（夜间 1B 本地 AI 档，v3 默认关闭）**：**冲突说明**：`reports/v3-ai-prune.md` 已裁掉设备端 AI；本档仅按用户明确要求给出“维护窗口预算表”，**不进默认镜像、不进 B0–B7 常规验收**；需要产品重新批准并在独立维护分支/窗口验证。1B Q4 权重 768 MiB 只能 RAM 加载（**512 MiB NAND + 无 USB，模型文件存不下**；若用 RK3588 外的网络加载/临时 memfd 需单独设计），KV/runtime 320 MiB；运行时 `memory.max≤1400M`、`cpu.max≤50%`、`-t 2`、温度/PSI/流量门禁、执行前卸载索引/ring 收缩，退出后恢复 A。`MemAvailable_est≈436 MiB`（≥300）；LLM 权重/KV 全部不可回收（无 swap），MemAvailable 不会被它们“虚增”。**不建议常驻/交互**（r4b 1–5 tok/s，仅夜间批处理）；生产默认仍为 0。
- **QoS 状态页**：v3 的 QoS（L4S/ECN/STA-QLimit）状态在 NPU SRAM/共享 DRAM 窗（no-map 内，`0x841A5000..0x841ACA00` 等），**不占 host MemTotal 表**；host 仅保留 ≤4–8 MiB 状态影子（已含 NPU host status 行）。若未来需要 host 侧 QoS 表，必须另立行项并从 MemFree/环中扣，不得隐性加表。

### 2.3 工作集 / 热数据 / 页缓存 / RAG / 环 / 大表 / QoS / NPU 状态 / 模型 速查

| 维度 | A clean | B 重载 | C 夜间 1B | 备注 |
|---|---:|---:|---:|---|
| 工作集/热数据（服务+kernel+网络表+热文件） | 服务 64 + 内核/表/NPU影子 192 + 热文件 192 ≈ **448 MiB** | 服务 64 + 内核/表/NPU影子 524 + 热文件 160 ≈ **748 MiB** | 服务 64 + 内核/表/NPU影子 164 + 热文件 64 ≈ **292 MiB** | 不含环/模型/KV |
| 真页缓存（file-backed，可回收） | 320 MiB | 256 MiB | 64 MiB | 受 UBI ~420 MiB 上限；`Cached−Shmem` |
| 本地 RAG/FTS 索引 | 128 MiB（含于页缓存） | 96 MiB（含于页缓存） | 0（卸载） | v3 默认无 RAG 守护进程；可选 FTS/BM25 文件 |
| 遥测/采样环（Shmem，有界） | 512 MiB | 640 MiB | 64 MiB | 计数+丢最旧；必须实际消费/排空 |
| 流表大表（conntrack+nft+skb） | 80 MiB | 384 MiB | 56 MiB | B 最多 262k 流、~4M ACL；硬上限 nft 200 MiB |
| QoS 状态 | host 0（NPU 内） | host 0（NPU 内） | host 0（NPU 内） | 影子含在 4/8/4 MiB |
| NPU 状态页 | 4 MiB host 影子；NPU 内 1 MiB 回收未用 | 8 MiB host 影子 | 4 MiB host 影子 | 2 MiB 窗内已用约 400 KiB；余 1.36 MiB 冻结待 HIL |
| 可选本地小模型 | 0 | 0 | 1,088 MiB（768+320） | 仅 C，维护窗口；非 page cache |
| MemFree/余量 | 718 MiB | 322 MiB | 370 MiB | 平衡物理账本 |
| MemAvailable_est | ≈1,035 MiB | ≈586 MiB | ≈436 MiB | 派生估算，非物理池 |

### 2.4 “cache-heavy 而非 anon-heavy”的正确判据

- **看 `Cached − Shmem`（真文件缓存）与 `MemAvailable`**，不看 `Cached` 总数；`AnonPages + Shmem + SUnreclaim` 是不可回收主体，应 ≤ 约 35–45% MemTotal（A 档：64+528+? ≈ 600 MiB，约 33%；B 档：64+656+≈108 slab ≈ 828 MiB，约 45%；C 档：LLM/KV 1,088 + services 64 + tmpfs/环 72 ≈ 1,224 MiB，约 67%，所以 C 只允许维护窗口且退出后恢复）。
- `Shmem` 硬上限：A ≤320 MiB（环 512 + tmpfs16 + 余量）；B ≤700 MiB；C ≤ (权重若 memfd 则 768+) + 72，需 `memory.max` 隔离。**采样环虽是 Shmem，但它是“有用、有界、可丢”的确定性缓冲，不是假 cache**；必须出现在单独行项并有人消费。
- 如果必须提高 A 的物理占用：优先增加有真实消费者的采样环（例如 1 GiB → MemFree≈230 MiB、MemAvailable≈530 MiB），或通过外置存储扩大真文件缓存（本机无 USB，不可行）；**禁止**用 tmpfs 大文件/anon 预分配来凑 `Cached`。

### 2.5 可选“拉满”敏感性（不是默认验收）

- A′（clean + 1 GiB 采样环，有明确取证消费者）：把 A 的 ring 从 512 加到 1,024 MiB，MemFree 由 718 → 206 MiB，MemAvailable_est ≈ 1,035 − 512×0.95 ≈ 549 MiB（高于 300，低于 600 推荐）；物理占用 88.7%。**仅当采样环的真实读写/排空率与丢包/取证需求被证明**才启用；否则属于“预留但从不读”。
- B′（B + ring 768/ACL 200）：MemFree≈194 MiB，MemAvailable≈457 MiB，物理占用 89.4%；同样需消费者与 PSI/替代门禁确认无 direct reclaim。
- C：1,088 MiB 模型已占 79.7% 物理；再往上加 100–200 MiB 会把 MemAvailable 压到 <300，不通过。
- 如果产品要求“物理利用率≥97%”：需要 (a) 2 GB 里约 1.4+ GiB 真工作集；在 439 MiB UBI + 无 USB + 无 AI 的硬件上不存在这样的正当工作集，或 (b) 引入外置存储/硬件改版；否则 97% 只能靠 Shmem/anon 填充，与 v2 自家“不靠 anon 假装拉满”矛盾。**v3 建议把 97% 从硬门禁改为“有效工作集/预算核对”**（§5）。

---

## 3. Linux 内存参数、机制与内核缺口

### 3.1 当前内核配置实核（`build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config`）

| 选项 | 当前 | 对 v3 的含义 |
|---|---|---|
| `CONFIG_PSI` | **未开**（`# CONFIG_PSI is not set`，L151） | `/proc/pressure/{cpu,memory,io}` 不存在；v2 的 PSI memory avg10 门禁/降级不可用 → **门禁前置条件（启用或替换）** |
| `CONFIG_PSI_DEFAULT_DISABLED` | 不适用（PSI=n） | 若开 PSI，保持默认启用（或 bootargs `psi=1`） |
| `CONFIG_CPU_IDLE` | **未开**（L595）；`CONFIG_SUSPEND` 未开（L577）；`NO_HZ_IDLE=y`、`HZ=250` | 没有 cpuidle governor/residency 统计，也没有 suspend；ZC0 idle 只能看 `/proc/stat`、`NO_HZ_IDLE`、IRQ/唤醒计数；v2 的“深睡/30 s S2RAM”无实现前提。**非内存门禁，但 B0/B10 观测缺口** |
| `CONFIG_TRANSPARENT_HUGEPAGE` | 未开（L906） | 4 KiB 页 + 无 khugepaged/THP 回收，碎片可控；保持关闭（见 §3.2） |
| `CONFIG_CMA` | 未开（L908） | 无 CMA 迁移/保留；NPU 用 no-map pool；保持关闭 |
| `CONFIG_ZRAM` / `CONFIG_ZSWAP` | 均未开（L1776/L864）；`CONFIG_SWAP=y` L863（无 swap 设备） | 首版保持关闭；见 §3.2 |
| `CONFIG_HUGETLBFS` / `CONFIG_KSM` / `CONFIG_DAMON` | 均未开（L3783/L901/L943） | 不需要；KSM/DAMON 还会耗 CPU；hugetlb 预留会减少可用内存 |
| `CONFIG_LRU_GEN=y`, `LRU_GEN_ENABLED=y`, `LRU_GEN_STATS` 未开 | MGLRU 默认启用 | 回收行为是 multigen LRU；`pgscan/pgsteal/workingset_refault` 仍可观测；`LRU_GEN_STATS` 仅调试需要，生产保持关（有 per-memcg 开销） |
| `CONFIG_SLUB=y`, `SLUB_STATS` 未开, `SLAB_MERGE_DEFAULT=y` | — | Slab 合并正常；打开 SLUB_STATS 可做 slab 归因但生产不默认 |
| `CONFIG_CGROUPS=y`, `CONFIG_MEMCG=y`, `MEMCG_V1` 未开, `CGROUP_SCHED=y`, `CGROUP_PIDS=y`, `CGROUP_RDMA=y`, `CGROUP_BPF=y`, `CGROUP_WRITEBACK=y` | 支持 cgroup v2 memory/cpu/pids；`CGROUP_FREEZER`/`CGROUP_DEVICE`/`CGROUP_MISC` 未开 | `memory.max/high/low/min`、`memory.oom.group`、`memory.events/stat` 可用；**OpenWrt 未挂载 cgroup2**（base-files 无 init 脚本），需 `mount -t cgroup2 none /sys/fs/cgroup` 并写 subtree_control，属用户态前置条件 |
| `CONFIG_ARM64_4K_PAGES=y`, `VA_BITS=39`, `ARCH_FORCE_MAX_ORDER=10`, `PREEMPT_LAZY=y`, `MULTIUSER=y` | — | max order 10（4 MiB 连续块）；大块分配/碎片看 buddyinfo；PREEMPT_LAZY 对回收延迟有影响需实测 |

### 3.2 机制与参数建议（含“为什么首版仍关”）

| 机制/参数 | 建议值（首版） | 理由与门禁 |
|---|---|---|
| `vm.swappiness` | **10**（无 swap；A/B 档可设 0–10，C 维护档 10） | 无 swap 时 swappiness 主要影响 anon/file LRU 平衡；设低偏向保留 page cache，但 anon 压力无 swap 仍会 OOM/reclaim；C 档靠 cgroup 限流，不能靠 swappiness。**不要**用 swappiness 当反压唯一手段。 |
| `vm.min_free_kbytes` | **24,576–32,768 KiB（24–32 MiB）**（当前 OpenWrt 脚本按 >128M 设为 16,384 KiB） | 16 MiB 对 2 GB + burst 偏低；“low”水位不足会触发 direct reclaim/allocstall；24–32 MiB 约 1.3–1.8% MemTotal，配合 A/B 的 MemFree 余量；不要超过 64 MiB（浪费可用内存）。**OpenWrt `/etc/init.d/sysctl` 会覆盖为 16384，必须用 `/etc/sysctl.d/99-memory.conf` 在启动后覆盖并实测**。 |
| `vm.watermark_scale_factor` | **10–15**（默认 10） | 增大 kswapd 提前量、减少直接回收/allocstall；与 min_free 一起调，避免 kswapd 高频唤醒；用 pgscan_kswapd/唤醒计数验证不破坏 ZC0。 |
| `vm.dirty_ratio` / `dirty_background_ratio` | **10 / 5**（或 dirty_bytes≈64 MiB / dirty_background_bytes≈32 MiB） | 限制写 UBI/overlay 的脏页峰值，避免 writeback 抢占内存与带宽；日志 rollup 批量 fsync+limiting；不改变 page cache 回收主体。 |
| `vm.vfs_cache_pressure` | **80–100**（默认 100） | 不调 0；MGLRU 下仍影响 dentry/inode 回收倾向；SRecl 只有 ~16–32 MiB，保持默认即可；过高压低 dentry 命中，过低留垃圾。 |
| page cache 预热 | 只读 mmap + 低优先级顺序读 / `posix_fadvise(WILLNEED)`；**禁止 `echo 3 > drop_caches`** | 预热 320 MiB 文件需从 UBI 读一次，会占一次 CPU/IO；分片、低峰、限速；**不为填 cache 向 NAND 写 300+ MiB**（磨损/容量）；`vmtouch` 可选。 |
| `mlock` / pinned | 仅对 ≤4 MiB 关键页（NPU 状态影子、环头）可 `mlock`；**禁止 mlock 大模型/索引** | mlock 把页变 Unevictable、减少 MemAvailable；模型/索引用可回收只读 mmap；`npu_dma`/npU_binary 已 no-map。 |
| THP / hugepage | **保持关闭**（`CONFIG_TRANSPARENT_HUGEPAGE=n`、`HUGETLBFS=n`） | THP 会在 khugepaged/compaction 时唤醒后台线程、产生 2 MiB 对齐分配，增加低窗/DMA32 碎片与尾延迟；4K 页在 2 GB + 无 swap 下够用；hugetlb 预留静态池反而减少可用内存。若未来开启，只允许 `madvise` 且先 HIL 证明 B1/B3 不退化。 |
| CMA | **保持关闭** | 无大块连续 DMA 需求（NPU/WiFi 走 no-map pool）；CMA 会保留可迁移页并在分配时触发迁移/压缩；16 MiB coherent pool 应用 RFC 的共享 DMA 池而非 CMA。 |
| zram / zswap | **首版保持关闭**；仅 C 档以后可作为独立实验（需先写 swap 配置、HIL 测 CPU/B3） | zswap 必须有 swap 后端；zram 以 CPU 换内存，压缩/解压跑在 4×A53 上会抢数据面/软中断周期并污染 L2；本机 A/B 档不可回收数据 ~0.6–0.8 GiB，够用；**无 swap 的 2 GB 设备靠 zram“拉满”会破坏 ZC0**。若未来 C 档夜间使用：独立窗口、`memory.max`、`zram` 仅压 anon、不压模型，且 `cpu.max≤50%`；退出后关闭。 |
| tmpfs | `/tmp` 硬限 **16 MiB（A/B）、8 MiB（C）**；不承载索引/模型/长期日志；memfd 环计入 Shmem 上限 | tmpfs=Shmem，无 swap 不可回收；`Cached` 包含它但 `MemAvailable` 不含；用 `tmpfs size=` 或 cgroup 限制；日志/rollup 写 UBI 文件而非 tmpfs。 |
| kswapd / kshrink_slab / compaction 唤醒对 ZC0 | **避免在 B0/B1/B3 窗口触发**；kswapd 唤醒次数、pgscan_kswapd、compact_stall 需为 0；`memory.reclaim` 只在维护/空闲窗口小步执行 | kswapd/直接回收会占用 A53 周期、L2 与 DDR 带宽并可能产生调度抖动；`drop_caches` 会触发 slab shrink 并打掉工作集；MGLRU 下用 `memory.high` 平滑节流而不是大起大落；没有 THP/CMA 可减少 compaction 源，但 buddy 碎片仍需监控。 |
| per-cgroup `memory.max/high/min` | 挂 cgroup2；关键网络服务 `memory.min/low`（如 128–256 MiB）保护；采样环/分析/后台放 `xr-bg.slice`，`memory.high`=环上限（A 560M、B 700M），`memory.max`=high+64M；C 独立 `memory.max=1400M`、`memory.oom.group=1`、`memory.swap.max=0` | MEMCG=y 已有；不设 `memory.max` 的后台进程会全局抢页；`memory.high` 先节流回收，避免 OOM；**无 PSI 时 cgroup `memory.pressure` 也不存在**，看 `memory.events`（high/max/oom_kill）与 `memory.stat`；`memory.min/low` 需在挂载时把内存控制器写入 `cgroup.subtree_control`。 |
| OOM 防护 | `oom_score_adj`: wpad/netifd/ubus/logd −900，rpc/服务 −500，后台环/分析 +500，LLM +900；`panic_on_oom=0`；保留 `MemAvailable` 黄线 450（A 推荐）/300 红线仅告急，不设为验收余量；C 退出恢复 | 避免 OOM killer 误杀转发控制面；`memory.oom.group=1` 只杀后台组；`stress-ng` 演练（维护窗口）验证服务存活与 B3 p99。 |

### 3.3 内存带宽预算（容易被 v2 的 10 GB/s 高估）

- **DDR 峰值**：ESMT `M16U8G16512A` 是 **DDR4-2666 ×16（16 bit）** 单颗 16 Gb（2 GB）；理论峰值 = 2666 MT/s × 2 B = **≈5.33 GB/s**（若板级实际为 32 bit 双颗配置则 ~10.6 GB/s，**须 HIL `mbw`/`stream` 实测**）。v2/子报告采用 10 GB/s 工作假设，**不能当硬事实**。有效带宽按 60–70% 估 ≈3.2–3.7 GB/s。
- **数据面**：10G 全双工线速 = 1.25 GB/s 每方向（1518B），2.5 GB/s 合计；加上 PPE/WiFi DMA 描述符与包缓存在 no-map DRAM 的读写（至少 1×–2× 流量），**满载时可用给 host 的带宽可能仅 ~1–2 GB/s**。因此：
  - 后台采样/测速/索引/LLM 必须在非压测/维护窗口；B0/B1/B3 期间暂停大内存扫描与写回；`memory.reclaim` 限速；避免 drop_caches。
  - 10G 1/N 采样：N=64 时 1.25 GB/s ÷64 ≈ 19.5 MB/s（很小，可接受）；N=1 全量抓包 1.25 GB/s 光写环就会吃带宽，**尤其不能全量常抓**。B 档 640 MiB 环只作为采样/取证，环填充速率不是带宽源。
  - 1B LLM（C 档）：权重 768 MiB 每 token 基本全量读（INT8/Q4 无复用），以可用 3 GB/s 计 ≈0.25 s/token（≈4 tok/s 物理上限），实际 1–5 tok/s（r4b）；**单 LLM 就会吃掉大部分 DDR 带宽**，必须与数据面互斥（维护窗口），不可与 B0/B1/B3 同跑。
- **NPU 侧**：uncached DRAM 读 73–95 cycles/word ≈ **34–44 MB/s**（32B 表项 584–760 cycles ≈0.73–0.95 µs）；cached alias 顺序读约 1.28 B/cycle@800MHz ≈ **1.02 GB/s**；Host Adaptor DMA 64 B=280 cycles ≈185 MB/s（2.9 Mpps 上限）、1500 B=4760 cycles ≈252 MB/s（单引擎）。**任何把 NPU 当“大内存消费者”的方案都受 ≤250 MB/s/1 GB/s 约束**；300 MB 模型经 Host Adaptor 搬运约 1.2 s，不能参与实时推理/线速。NPU 侧对 DDR 的额外流量应限制在事件/小表/环（MB/s 级）。

### 3.4 PSI 缺失时的替代指标与门禁（必须落地）

**前置（Gate-0）**：B10/任何内存验收前二选一：
- **路径 1（推荐）**：重编内核 `CONFIG_PSI=y`（最小单选项，`PSI_DEFAULT_DISABLED=n`）；确认 `/proc/pressure/memory` 与 cgroup `memory.pressure` 存在；再启用 v2 的 PSI 阈值（建议 memory some avg10<1%（clean）/full avg10<0.5%；C 维护档放宽）。需要 RAM-only 重编/重启验证，不改 Flash 前先记录原内核。
- **路径 2（不改内核）**：正式删除 v2 的 PSI 门禁，改用下列替代指标，并在报告中注明“无 PSI，压力判断基于 MemAvailable+vmstat+cgroup events+B1/B3”。当前构建默认走路径 2，直到内核变更合入。

**PSI 替代指标（全部可在现有内核采集）**

| 指标 | 采集源 | 建议门禁/告警 |
|---|---|---|
| `MemAvailable` | `/proc/meminfo` 1 Hz | A ≥600（推荐），B ≥500（推荐，硬底 300），C ≥300；30 s 滑动不破硬底；低于推荐值告警并停后台任务，不直接到 OOM |
| `MemFree` | `/proc/meminfo` | 只作水位/kswapd 参考；**不做 55 MiB 硬门禁**（A/B 档允许 322–718 MiB 余量；C≥余量） |
| 真文件缓存 `Cached − Shmem` | `/proc/meminfo` | A ≥256–320（按预热目标），B ≥256，C ≥64；不用 `Cached` 总数冒充 |
| `Shmem` | `/proc/meminfo` | A ≤320、B ≤700、C ≤72（若权重 memfd 另计 768）；超限即节流/缩环 |
| `pgscan_direct` / `pgsteal_direct` | `/proc/vmstat` 差值 | 稳态与 B0/B1/B3 窗口 **=0**；>0 即告警并停止后台写/扫描 |
| `allocstall_dma` / `allocstall_dma32` / `allocstall_normal` / `allocstall_movable` | `/proc/vmstat` | 稳态与压测窗口 **=0**（delta=0）；尤其 `allocstall_dma32`（低窗 DMA 池健康） |
| `pgscan_kswapd` / `pgsteal_kswapd` | `/proc/vmstat` | 5 min 窗口增量=0 为 clean 目标；非零时结合 `sched_switch`/kswapd 唤醒次数与 B1/B3 判断；连续 3 s 活跃即降级 |
| `workingset_refault_file` / `workingset_refault_anon` | `/proc/vmstat` | 稳态 `<1%/min`（以 file cache 为分母）；突增说明缓存抖动/工作集超限 |
| `pgmajfault` | `/proc/vmstat` | 稳态 `<50/s`（r1b/r5b）；尖峰说明文件缓存被逐出或 NAND 重读 |
| `compact_stall` / `compact_fail` / `pgmigrate_fail` | `/proc/vmstat` | 稳态 0（当前 THP/CMA 关，若出现需查 fragmentation/order>3 分配） |
| `oom_kill`（全局与 cgroup `memory.events`） | `/proc/vmstat`、cgroup | **=0**；>0 直接失败 |
| cgroup `memory.events` high/max/oom/oom_kill | `/sys/fs/cgroup/...` | 后台组 `high` 可增长（节流成功）；`max`/`oom_kill`=0；`memory.current` 不触顶 |
| `kswapd`/`kshrink_slab`/compaction 唤醒与调度延迟 | ftrace `sched:sched_switch`、`/proc/interrupts`、`softnet_stat`、perf | 稳态与 B0/B1/B3 窗口无这些内核线程唤醒；唤醒/IRQ 不随 pps 线性增长；softirq/ksoftirqd 占用不上升 |
| 数据面 pps/时延/丢包 | B1/B3/TR-471、NIC/NPU 计数 | B1 吞吐 ≥基线−2%，B3 p99 ≤基线+5%，丢包不增；任何内存操作前后 A/B 3 轮 |
| 缓存命中/压力替代 | `/proc/zoneinfo`（min/low/high、free）、`/proc/buddyinfo`（order≥3）、`/sys/fs/cgroup/.../memory.stat`（file/shmem/anon/file_mapped） | 低窗 `DMA32` free 不低于 low；buddy order≥3 无持续下降；`file` 命中/workingset 稳定 |

> **结论**：PSI 是“更好用”的压力信号，但不是唯一信号；在 `CONFIG_PSI=n` 的当前内核上，用 `MemAvailable + (真)page cache + pgscan/pgsteal/allocstall/workingset_refault/kswapd` 替代，并把“PSI 未开启”写入 B10 前置检查（否则 v2 相关阈值字段无数据源，直接判无效）。

---

## 4. NPU 可用的 2 GB 增量、DMA 成本与分阶段验证（RAM-only）

### 4.1 2 MiB 固件软件窗现状（`link.ld`、`readelf`、`npu_regs.h`）

- 链接/驱动 `max_size=0x200000`（patch 924 L40；`link.ld` DRAM LENGTH=2M），**这是软件窗，不是 NPU 数据硬件上限**；NPU 数据可访问 1 GiB 窗（`0x80000000–0xBFFFFFFF`），但需已 pin/no-map/受控 pool。
- 当前 EAGLE 固件构建（`build/AN7581_MT7996_eagle/firmware.elf`）：
  - `.text` 0x84000000，大小 0x14a7a（84,602 B）；`.rodata` 0x84014a7c，大小 0x29c0（10,688 B）；`__image_end=0x8401743c`（95,292 B，约 93.1 KiB）。
  - 8×16 KiB 栈：`__stack_base=0x84017440` 到 `__stack7=0x84037440`（128 KiB）。
  - `0x84040000–0x84140000`：原 AI Arena A/B（1 MiB，Bank A 512 KiB+B 512 KiB）；**v3 AI 裁剪后回收**，但首版不改固件布局/不加消费者：**冻结为未分配**。
  - `0x84140000–0x84180000`：256 KiB 护栏（保留，不做分配）。
  - `0x84180000–0x841A0000`：AOT 4×32 KiB 槽（128 KiB，保留给 eBPF 算子，不挪 AI）。
  - `0x841A0000–0x841A4000`：TLM ring 16 KiB；`0x841A4000–0x841A5000`：TR-471 控制页 4 KiB；`0x841A5000–0x841ACA00`：共享窗 31,232 B（eMLSR/wcid/FastTable/TLM_CTL/TLM_LANE/L4S，当前已用，不是空闲）。
  - `0x841ACA00–0x84200000`：尾部 **341,504 B（333.5 KiB）**。
  - **2 MiB 窗内未分配合计**：栈后间隙 35,776 B + Arena 1,048,576 B + 尾部 341,504 B = **1,425,856 B = 1.36 MiB**（不含 256 KiB guard）；另有 8 MiB `0x84200000–0x849FFFFF` 在 `npu_binary` 10 MiB 预留内但**超出 2 MiB 软件窗/链接窗，E1 未测前不可用**。
- **结论**：`npu_binary` 10 MiB 中 2 MiB 已用（实际固件+栈+AOT/TLM/shared 约 0.4 MiB，余约 1.36 MiB 可用但无新消费者）；8 MiB 待 E1。`npu_pkt` 44 / `npu_txpkt` 64 / `npu_ba` 2 / `npu_txbufid` 28 KiB / `npu_dma` 12 都是 WiFi/QDMA 功能池，**不能挪作模型/大表**。

### 4.2 AI Arena 1 MiB、8 MiB、`npu_page` 64–96 MiB 的裁决

| 项 | 结论 | 理由/门禁 |
|---|---|---|
| AI Arena 1 MiB A/B | **不再作为 AI 保留；v3 冻结为确定性预留（可回收 1 MiB）** | v3 AI 裁剪（`v3-ai-prune.md`）；无运行时消费者。若未来给 AOT 扩容/采样环：需先证明消费者与 E1/一致性问题，**首版不加表**；保留 1 MiB 记账在 `npu_binary` no-map 内，不占 host MemTotal。 |
| `npu_binary` 8 MiB（0x84200000–0x849FFFFF） | **首版不进预算；P2 可选 E1** | E1：Hart6 + NDBG 在 0x84200000/0x849FFFFF 写读回环（RAM-only，trap 检查，TR71/共享窗不踩）；另测 >2 MiB **取指**（数据可写不等于可执行）。即使通过：8 MiB 全量遍历约 6.5–8.2 ms（cached），只适合 ≤100–150 Hz 慢环/遥测，不适合逐包；无 AI 后优先用途仅为遥测/采样环或热点小表，收益待测。 |
| 新 `npu_page` 64 MiB（可扩 96） | **v3 不做（否决默认）** | 无 AI 消费者；吃掉 64–96 MiB MemTotal（3.5–5.3%）；低窗预留 17.78%→24.0%/27.2%，逼近 30% 红线；需新增 DTS no-map、驱动交接、收紧 `npu_dma` alloc-ranges（0x91000000..0xBC000000）；NPU 读 64 MiB 需 ~63–100 ms（cached 1.02 GB/s）/更慢（uncached），DMA 仅 ~250 MB/s；"有效字节/预留 ≥10%/60s" 没有大消费者无法达到。**若未来有确定性消费者，最多先做 8–16 MiB 试验并过 E1+低窗 DMA 压力**，不做 64–96。 |
| 官方 RFC 16 MiB coherent pool | **建议评估（比 npu_page 优先）** | 同板族证据：mt76 NPU rings/RRO/TXD 已占 `npu_dma` 约 10.7 MiB/12 MiB（余 ~1.3 MiB）；上游 RFC 提议 16 MiB pool，实测落 `0xbf000000–0xbfffffff`，否则 swiotlb 反弹（SWIOTLB 在 0xfd6b0000，NPU 窗之外）导致版本读 0.0、不绑定卸载并损失约 22% host-path Wi-Fi TX 吞吐（t6）。若跟踪上游合并，XR DTS 的 `npu_dma` 可从 12 扩到 16 MiB（+4 MiB no-map，MemTotal −4），低窗预留率 17.78%→18.17%；**这 4 MiB 比 64 MiB npu_page 更值得**，但需 HIL 与升级兼容验证。 |
| 低 1 GiB 空洞/新预留风险 | **不新增** | 见 §1.4；`npu_dma` alloc-ranges 已覆盖到 0xC0000000；收紧它会影响 BA/包缓冲的分配余量（r2b §7.8）；新增节点会减少 MemTotal 并把 32 位 DMA 页挤到更少内存，风险先于收益。 |

### 4.3 NPU–host 数据搬运带宽（DMA 成本）与对 2 GB 方案的约束

| 路径/操作 | 成本（同族实测/源码模型） | 折算带宽/吞吐 | 对内存方案的约束 |
|---|---:|---:|---|
| uncached DRAM 32 B 表项查表（8×73–95 cyc） | 584–760 cycles @800MHz ≈0.73–0.95 µs | ~34–44 MB/s | 大表/模型放 host DRAM 由 NPU 查 = 慢 3–4× host；只适合 ≤100 KiB 热表放 SRAM |
| cached alias 顺序读 | 1.28 B/cycle @800MHz | ≈1.02 GB/s | 8 MiB 权重全扫 ≈6.5–8.2 ms；1 MiB ≈1 ms；不能逐包/实时 |
| Host Adaptor 64 B 帧 | ≈270–315 cycles（two uncached desc + IDX MMIO + DMA） | ≈2.5–2.9 Mpps；~185 MB/s | 2.9 Mpps 单 Hart 上限，不能把每包都送 host；批量/cached 描述符（N2）才省 150–190 cycles/帧 |
| GDMA 1500 B | 4760 cycles | ≈252 MB/s | 大模型权重/大表搬运约 1.2 s/300 MB；不适合 NPU 大内存消费 |
| 64 B DMA 64 帧批量 | 280 cycles/帧 | ~185 MB/s | 事件/遥测环（16 B×50k/s=0.8 MB/s）可行；pcap 96 B×50k/s=4.8 MB/s 可行；MB 级以上搬运需谨慎 |
| 复制到 host 后再由 CPU 读 | A53 NEON memcpy ≈1 周期/字节级 | ≈1.3 GB/s/核 | 数据在 host 侧时，A53 搬运比 NPU 快 ~5×，不要为“省 CPU”迁到 NPU |

**2 GB 增量结论**：2 GB 对 NPU 的直接增量是“更少 swiotlb 反弹、可放更大的 host-pinned 共享池（有限）”，不是“NPU 可寻址 2 GB”。在 v3 无 AI 条件下，**NPU 侧最有价值的内存动作是保证 `npu_dma` 足够（16 MiB coherent pool，跟踪上游）+ 守住 2 MiB 窗内 AOT/TLM/shared 不被挤占；不新增 `npu_page`，不把 8 MiB 写进首版预算。**

### 4.4 分阶段方案与 RAM-only 验证

| 阶段 | 动作 | 退出/验收（RAM-only，不写 Flash） |
|---|---|---|
| **P0（当下）** | 记录基线：`cat /proc/meminfo`（MemTotal/MemAvailable）、`/proc/vmstat`、`/proc/zoneinfo`、`/proc/buddyinfo`、`/sys/fs/cgroup` 挂载状态、`/proc/sys/vm/*`、NPU `ndbg/telemetry`（sram_used=487,008、tlm lost=0、traps=0）；跑 `mem_budget.py dts/budget` | 得到 XR1710G 真实 MemTotal（预期约 1,810–1,826 MiB；与 1822 对比并回填脚本）；确认 PSI 缺失与 cgroup2 状态；基线数值可复算 |
| **P1（配置/门禁）** | 设置 min_free_kbytes=24–32 MiB、watermark_scale_factor=10–15、dirty_ratio=10/dirty_background_ratio=5、vfs_cache_pressure=80–100、swappiness=10；挂 cgroup2 建 `xr-bg.slice`；部署替代门禁（或先加 `CONFIG_PSI=y` 重编验证）；跑 stress-ng/OOM 演练（维护窗口） | B10 门禁在无 PSI 下可用（MemAvailable≥600 A / ≥300 C、pgscan/pgsteal/allocstall/oom_kill=0、B1−2%/B3+5% 内）；不触发 direct reclaim/kswapd 抖动 |
| **P2（E1，仅测试）** | E1a：Hart6 + NDBG 在 `0x84200000`/`0x849FFFFF` 写读回环；E1b：>2 MiB 取指测试（AOT 槽/函数复制，失败即回滚）；E1c：`0x841A5000`/`0x841FFFFC` 边界回环；记录 trap/mcause、TR-71/共享窗未破坏 | E1 通过且 `traps=0`、原功能无退化，才允许讨论 8 MiB 用途；否则 8 MiB 永久排除在预算外 |
| **P3（可选，无 AI）** | 若遥测/采样确需 NPU 侧缓冲：在 1 MiB 回收区或 E1 通过的 8 MiB 内做≤512 KiB A/B 确定性环（头 magic/gen/seq，DMA_COPY 批量，64 B 行一致性），先影子运行 24 h；评估 `npu_dma` 12→16 MiB | 有真实写入/排空计数（有效字节/预留≥10%/60s）；不新增 host MemTotal 压力；NPU 周期/带宽预算内；未消费即缩容/回滚 |
| **P4（可选 AI，v3 默认否）** | 仅在产品重新批准后恢复 1B 维护档；不改变本报告默认预算与低窗策略；1B 权重 RAM 加载，UBI 存不下需外置/网络；`memory.max=1400M`、`cpu.max≤50%`、维护窗口 | MemAvailable≥300、退出恢复 A、B1/B3 不退化（维护窗口外）；默认镜像无 AI 进程/模型文件 |

**RAM-only 验证细节**：DTB/内核/固件替换均走 U-Boot `tftpboot` + RAM-only 启动（不写 Flash）；每次记录原/新 `MemTotal`、`MemFree`、vmemmap/保留差异；E1 写读只碰 `npu_binary` 未用区，失败由 WDT reload/断电恢复；先备份 `live2_npu.txt` 基线（固件 TLB7.8.0.0_v003，sram_used=487,008，traps=0）。**不要在 EAGLE Hart4 做 E1（它是 RX refill）；用 Hart6（唯一 BYPASS 候选）或 Hart0 巡检余量。**

### 4.5 L2 冲突对内存/cache 预算的影响（待实测）

- 证据：本地 DTS `an7581.dtsi:156-162` `l2-cache { cache-size=<0x80000> }` 声明 **512 KiB**；同板族启动日志与本地 `hil-phase1-boot.log:115` 报 **`L2C_type:256K_L2C+256K_SRAM`**；t6 C2 已列为冲突。
- 影响：
  1. **MemTotal/物理账本不变**（L2/SRAM 不影响 DRAM 容量/保留），但 **A53 共享 L2 热工作集从 512 KiB 降为 256 KiB**（若另一半 256 KiB 是 SRAM 而非缓存），A53 对 page cache/slab/索引/网络表的热局部性变差；原本按 512 KiB 设计的“半兆热表/工作集”假设要减半。
  2. **NEON/加密/小模型吞吐**（r3b 的 FP/NEON 估算、r4b 的 host 模型 tok/s）在高内存压力/大工作集下可能低于按 512 KiB L2 的估算；C 档 1B 性能更差（本已 1–5 tok/s）。
  3. **Slab/page cache 局部性**：dentry/inode、skb、conntrack 哈希查找命中率下降，可能增加 DDR 访问与带宽压力；内存带宽预算按更保守侧执行。
  4. **对 NPU 无直接影响**（NPU 有自己的 8 KiB D/I cache，无共享 L2）；但 A53 处理中断/控制面的内存访问成本可能上升。
- 需要实测：`/sys/devices/system/cpu/cpu0/cache/index*/size`（Linux 是否识别 256/512 KiB）、`lscpu`/DT、L2 压力微基准（`perf` cache-miss、工作集 128/256/512 KiB 步进）、以及 SoC TRM/厂商确认“L2C_type 256K+256K_SRAM”语义。**在证实前，内存/性能估算按 256 KiB 有效 L2 做敏感性下界。**

---

## 5. 可观测指标与验收（v3 更新）

### 5.1 分母与阈值（按 MemTotal M 实测重定；下表 M=1,822 预算基线）

| 指标 | 公式/来源 | A clean | B heavy | C 1B 维护档 |
|---|---|---|---|---|
| MemTotal | `/proc/meminfo` | 实测优先；预算 1,822 MiB（同板族） | 同 | 同 |
| 50% page-cache 目标 | `M/2` | 911 MiB（仅参考；真文件缓存受 UBI 限，A 目标 320 MiB） | 911（参考；真文件缓存 256） | 911（参考；真文件缓存 64） |
| MemAvailable | `/proc/meminfo` | **≥600（推荐）**，硬底 ≥300 | ≥500 推荐，硬底 ≥300 | **≥300**（退出后回 A 门禁） |
| MemFree | `/proc/meminfo` | 不作硬门禁；预算余量 718 MiB | 余量 322 MiB | 余量 370 MiB |
| 真文件缓存 `Cached−Shmem` | meminfo | ≥256 MiB（目标 320，预热后） | ≥192 MiB（目标 256） | ≥64 MiB（可降到 64，退出恢复） |
| Shmem（环+tmpfs+模型若 memfd） | meminfo `Shmem` | ≤320 MiB | ≤700 MiB | ≤72 MiB（+768 若模型 memfd） |
| AnonPages | meminfo | 服务/内核 ~64–148 MiB | ~164 MiB | 服务+KV/运行时+模型约 1,150–1,240 MiB（维护窗口允许） |
| SUnreclaim / Slab | meminfo | SUnreclaim ≤96 MiB（目标 64）；Slab 总 ≤140 | ≤128 / ≤180 | ≤96 / ≤120 |
| PageTables | meminfo | ≤24 MiB | ≤32 MiB | ≤32 MiB |
| `pgscan_direct`/`pgsteal_direct`/`allocstall_*`/`compact_stall` | vmstat 差值 | **=0**（稳态及 B0/B1/B3） | =0 | 维护期间尽量 0；验收以 B1/B3 外窗口为准，退出后 =0 |
| `oom_kill`（全局+cgroup） | vmstat/cgroup events | **=0** | =0 | =0（内存不足先退出模型，不能 OOM） |
| `pgscan_kswapd`/kswapd 唤醒 | vmstat+ftrace | 稳态增量=0（目标）；无连续 3 s 活跃 | 同左 | 维护窗口允许；退出后=0 |
| `workingset_refault_file` | vmstat | <1%/min | <1%/min | 维护窗口不计；退出后<1%/min |
| `pgmajfault` | vmstat | <50/s | <50/s | 维护窗口可高；退出后<50/s |
| 数据面 B1 吞吐 / B3 p99 | B1/B3 基线 | B1≥基线−2%、B3 p99≤+5%（A/B 档） | 同左 | 维护窗口外同上；窗口内不得与 B1/B3 同跑 |
| NPU 侧 | `debugfs airoha_npu/{ndbg,telemetry}` | sram_used=487,008（+E1 新增需说明）、traps=0、tlm lost=0、tdma_tx_full=0 | 同左 | 同左；维护窗口后恢复 |
| IRQ/唤醒/回收延迟 | `/proc/interrupts`、`softnet_stat`、ftrace sched_switch、`perf stat` | IRQ≤100/s（B0）；kswapd/kshrink_slab 唤醒不随 pps 增长；无 >1 ms 回收停顿 | 同左 | 维护窗口不纳入；退出后同左 |
| 缓存命中/压力 | cgroup `memory.stat`、zoneinfo/buddyinfo | 文件工作集命中稳定、DMA32 free≥low、buddy order≥3 不降 | 同左 | 退出后恢复 |

### 5.2 B10 修订口径（替代 v2 的 1,866/933/55/PSI 组合）

1. **前置 Gate-0**：确认 `/proc/meminfo` MemTotal 实测并写入报告（不是 1,866）；确认 `/proc/pressure/memory` 是否存在：存在→PSI 路径；不存在→替代指标路径，且报告写明 `CONFIG_PSI=n`。确认 cgroup2 已挂载（若用 `memory.max/high`）；确认 `CPU_IDLE/SUSPEND` 缺口只影响 idle 统计、不影响本门禁。
2. **清洁档 A/B10**：MemAvailable≥600 MiB、真文件缓存≥256 MiB（预热后，不能用 Shmem 顶替）、Shmem≤320 MiB、`pgscan_direct=pgsteal_direct=allocstall_*=0`、`oom_kill=0`、无 kswapd/kshrink_slab/compaction 唤醒（B0/B1/B3 窗口）、B1≥−2%/B3 p99≤+5%、NPU 计数不变、UBI 写扇区增量=0（除日志轮转）。
3. **重载档 B**：MemAvailable≥300 MiB（推荐≥500）、ACL 表实际条目与内存匹配、nft set 不超 200 MiB、`memory.events` `max/oom_kill=0`、B1/B3 不退化；若 B 与压测冲突则先缩环/降 ACL。
4. **维护档 C**：仅 opt-in 窗口；MemAvailable≥300 MiB、LLM 权重/KV 全部在预算内、`memory.max≤1400M`、`cpu.max≤50%`、温度/空闲门禁；退出后 60 s 内回到 A 门禁（MemAvailable≥600、Shmem/Anon 回落、B1/B3 恢复）。
5. **stress-ng/OOM 演练**（维护窗口）：分配 800–1200 MiB（cgroup 内），验证 oom 只在后台组、netifd/wpad/ubus 存活，`MemAvailable` 不破 300、B3 p99 退化≤+5%；**不写 Flash**，结束后清理；记录 `memory.events`。
6. **反作弊**：不用 `drop_caches` 制造空闲；不把 `Cached`（含 Shmem）当 page cache；不把 MemAvailable 与 page cache 相加；不预留不使用；不把 `MemFree` 压到 0 作为 KPI；所有大内存后台任务与 B0/B1/B3 互斥；C 档不计入常规达成率。

---

## 6. 主要风险与待实测清单

### Top 3 风险
1. **PSI/CPU_IDLE 与 cgroup2 缺失导致门禁失真**：v2 的 PSI 阈值无数据源；若误用 `MemFree`/`Cached` 代替，会把 OOM 风险当“利用率高”。处置：Gate-0 强制检查；要么 `CONFIG_PSI=y`，要么按 §3.4 替代指标；init 挂 cgroup2；`CPU_IDLE` 缺口在 idle 报告中明示。
2. **439 MiB UBI + 无 USB 对 page cache 的硬上限**：v2 的 933 MiB/97% 目标在本机不可诚实达成；若用 tmpfs/大 anon/写 NAND 填充，会把可回收 cache 变成不可回收内存，迫使 kswapd/direct reclaim/OOM，破坏 B1/B3/ZC0。处置：真文件缓存 Cached−Shmem 单独核算、Shmem 硬上限、A 档接受大 MemFree 余量、必要时用有消费者的采样环而非假 cache。
3. **夜间 1B 的存储与带宽风险**：1B Q4 权重 768 MiB 放不进 512 MiB NAND（UBI 439 MiB）、无 USB；只能 RAM 加载/网络维护；运行时吞吐 1–5 tok/s 且权重流占满大部分 DDR 带宽，与 10G 数据面/DDR 竞争。处置：C 档默认关闭、仅维护窗口、独立 memory.max/cpu.max、退出恢复、不计入常规验收；若产品要常驻/交互，应改云或硬件加存储/更大内存。

### 其他风险/未决
- **XR1710G 实际 MemTotal 未采集**：需上电 `cat /proc/meminfo`；若含 `npu_dma`/ramoops 差异，可能比 W1700K 低 ~12–15 MiB；本期用 1,822 为预算分母并脚本可重定。
- **L2C_type 冲突**：`256K_L2C+256K_SRAM` vs DTS 512 KiB；影响 A53 热工作集/吞吐（非 DRAM 容量），需 Linux cache 节点/微基准/TRM 核实；在证实前按 256 KiB 保守估算。
- **`npu_dma` 12 MiB 余量仅 ~1.3 MiB**（若外部 RFC 10.7 MiB 占用量适用）；若上游 coherent pool 16 MiB 合入，需 +4 MiB no-map 并从 MemTotal 扣，且跟踪 XR DTS 兼容。
- **NPU 8 MiB E1 未测**：在通过前不得出现在预算/承诺；E1 失败永久排除。
- **CPU 内存带宽实测缺**：DDR4-2666 ×16 峰值约 5.33 GB/s（非 v2 的 10 GB/s）；需 `mbw`/`stream` + 10G 压测 A/B 验证 host 侧可用带宽，指导采样/LLM/后台限速。
- **cgroup v2 挂载与 LRU_GEN 调优未在实机验证**：`memory.high` 节流、`memory.reclaim` 小步回收、kswapd 唤醒对 ZC0 的影响需 HIL。
- **`CONFIG_LRU_GEN_STATS` 当前关闭**：短期诊断可开，但生产注意 per-memcg 开销；仅作为 HIL 工具。
- **CONFIG_CPU_IDLE/SUSPEND 关闭**：ZC0 idle 证据只能用 `/proc/stat`/NO_HZ_IDLE/IRQ，不能用 cpuidle residency；深睡/30 s 对账方案在 v3 不作为内存门禁，但需在 ZC0 报告说明。

### 复算/校验命令

```bash
# 1) DTS no-map 精确账本与低窗预留率
python3 docs/npu-moonshot/refactor-v3/reports/mem_budget.py dts
# 2) 三档 2048 MiB 预算、50% 目标、MemFree 3% 门禁
python3 docs/npu-moonshot/refactor-v3/reports/mem_budget.py budget --memtotal 1822
# 3) 实机一次检查（先在设备上 cat /proc/meminfo 确认 MemTotal；若实测不同，传 --memtotal）
python3 mem_budget.py check --profile A --memtotal 1822 \
  --meminfo /proc/meminfo --vmstat /proc/vmstat
# 4) 窗口差分（前后各采一次）：
python3 mem_budget.py check --profile A --memtotal 1822 \
  --meminfo /proc/meminfo --vmstat /proc/vmstat \
  --meminfo-before /tmp/meminfo.before --vmstat-before /tmp/vmstat.before
```

### 证据索引（本报告新增/复核）
- DTS：`target/linux/airoha/dts/an7581.dtsi:28-70,156-162`；`an7581-npu-wlan.dtsi:9-39`；编译 DTB 反编译核对（节点见 §1.1）；U-Boot：`package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch:172,188-193`（2 GiB memory + usable range）；flash/UBI：`an7581-gemtek-common.dtsi:192-250`（512 MiB NAND，ubi 0x1b700000=439 MiB）。
- 内核配置：`build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config`（PSI=n L151、CPU_IDLE=n L595、SUSPEND=n L577、THP=n L906、CMA=n L908、ZRAM=n L1776、ZSWAP=n L864、HUGETLBFS=n L3783、KSM=n L901、DAMON=n L943、LRU_GEN=y L927、SLUB=y L869、CGROUPS=y L198、MEMCG=y L201、HZ=250 L464、ARCH_FORCE_MAX_ORDER=10 L479、4K/VA39 L448-454）。
- 内核语义：`mm/show_mem.c:33-73`（MemAvailable 用 Active(file)+Inactive(file)，不含 shmem）；`mm/mm_init.c:2606-2665`（`Memory: X/Y available` 打印语义）；`arch/arm64/mm/init.c:294`（reserve `_text.._end`）；`free_initmem`；`mm/memblock.c:1123-1131`（nomap）；`drivers/of/fdt.c:489-531`。
- 构建产物：`build_dir/.../linux-airoha_an7581/vmlinux.debug`（`_text=0x80000000`, `_end=0x80e90000`, `__init_begin/end=0x80c70000/0x80d70000`）；`Image`（image_size=0xe90000）；DTB 33,676 B；`root.squashfs` 11,152,575 B（约 10.6 MiB）。
- NPU 布局：`.npu-moonshot-tmp/ClankerNPU/link.ld`、`build/AN7581_MT7996_eagle/firmware.elf`（readelf/nm：image_end 0x8401743c、stack7 0x84037440）、`npu_regs.h:316-360`；`patches-7.4/924`（max_size 0x200000）、`925`（dma pool）、`992-21`（WLAN reserved memory）。
- v2/v3 文档：`refactor-v2/xr1710g-npu-refactor-v2.md` §1.2/§6.5/§7/§8/§9；`reports/r1b/r2b/r3b/r4b/r5b`；`refactor-v2/reports/v3-ai-prune.md`；`refactor-v3/reports/t6-external-v3.md`（W1700K 日志、RFC coherent pool、无 USB、L2C 冲突）。
- 外部同板族证据：W1700K 启动日志 `Memory: 1865476K/2095100K available (… 226180K reserved)`、`software IO TLB ... 0xfd6b0000`、`L2C_type:256K_L2C+256K_SRAM`（t6 §3.1）；上游 RFC “keep NPU-shared DMA buffers in the NPU window”（t6 §3.1，16 MiB pool @0xbf000000，mt76 ~10.7 MiB）。**外部证据均标注为待 HIL 复核，不替代 XR1710G 实测。**

> 维护提示：本报告的 1822 分母、44 MiB boot fixed、三档 MemFree 余量均为可复算预算值；任何 XR1710G `/proc/meminfo` 实测结果与此不同，优先用实测 MemTotal 运行 `mem_budget.py check --memtotal <实测值>`，并把差异写进 B10 报告；不要为了凑 v2 的 1866/933/55/97% 指标而改分母或伪造缓存。
