# R2b · 4×Cortex-A53 @1.35 GHz + 2 GB DRAM 条件下的再评估与新机会

> 追加条件（任务给定）：4×A53，默认最高 1.35 GHz（stock 1.2 GHz；1.4 GHz 仅单核/应力测试后）；DRAM 2 GB。
> 证据前缀沿用 `docs/npu-moonshot/refactor-v2/reports/r2-unexplored.md`：`CN` = `.npu-moonshot-tmp/ClankerNPU/`，
> `KD` = `.npu-moonshot-tmp/airoha_npu.c.new`，`SP` = `docs/npu-moonshot/phase2-3-whitepaper-master-spec.md`，
> `LN` = `.npu-moonshot-tmp/LibrANPU/`，`DTS` = `target/linux/airoha/dts/`，`R2` = 上一份报告。
> 成本模型：NPU 端 ALU 1、branch 5、SRAM load 10、MMIO 40、uncached DRAM 73–95（`CN/docs/platform.md:110-125`）；
> A53 端按 1.35 GHz、A53 顺序双发射 + 32/64 KiB L1 + 共享 L2 估算，**未在本机实测**，仅用于量级对比并标注【估算】。
> 硬纪律：`R2` 不改；本文件不引入任何未标注来源的数字。

## 0. 结论（七条）

1. **2 GB 不改变 NPU 的地址空间上限，只改变"谁该持有大状态"**：NPU 可见窗仍是 1 GB（`0x80000000..0xBFFFFFFF`，`CN/npu_op.c:946`），固件窗仍是 2 MB（`CN/link.ld:14-16`）。2 GB 的真正意义是 **host 有足够内存把大表/大缓冲/大模型放到 NPU 能直接寻址的 pinned 区里**，而不是让 NPU 自己变大。
2. **"确定可用"的 NPU 数据区目前只有 ≈1.7 MiB + 已 pinned 的 WiFi 池**（§1.2）。要 8 MiB 或 4–32 MiB 的 host-pinned 模型区，需要**新增一块 reserved-memory 并由驱动交给 NPU**（§1.3），这一步是软件改动 + RAM-only DTB 即可验证，**不需要动硅片**。
3. **Host Adaptor 的 2.9 Mpps 不是内存瓶颈，是"每帧一次 uncached 描述符访问 + 一次 IDX MMIO 写"的瓶颈**（§2.2）：按成本模型估算单 Hart 每帧需 280–320 cycles，而 2.9 Mpps 只给 248–276 cycles → **单 Hart 达不到 2.9 Mpps**；修法是"描述符走 cached 别名 + 只失效一次 64 B 行 + IDX 批量写"。
4. **8 MiB 权重不能按包用**：一次全量遍历 8 MiB 在 720–800 MHz 下要 **≈6.5–8.2 ms**（§2.1），即单 Hart 上限 ≈100 Hz。可常驻的模型规模有硬规则：**≤8 KiB（D-cache）可逐包；≤64 KiB 可 1 kHz；8 MiB 只能 ≤100 Hz 后台**。
5. **21 个 R2 点里 2 个该降级**（A4 QUIC 流表 → 交 host 判决；C1 Bloom → 大表搬 host 后价值下降），**2 个该升级**（C5 健康预测 → P1，C3 pcap → 由 N2 接管），其余等级不变；R2 的 Top 8 里 B1/B7/C4/B6 继续是 P0/P1。
6. **五个新机会里最值的是 N1（host-pinned NPU 状态页 + 版本栅栏）和 N2（批式导出通路）**：它们把"2 GB + 1.35 GHz"的 host 优势变成 NPU 可以直接消费的资源，且都不依赖未证实的硬件（§3）。
7. **"拉满 2 GB"的安全解法是低窗顶部 64 MiB `npu_page`（`0xBC000000..0xC0000000`）+ 收紧 `npu_dma` alloc-ranges**（§7，N6）：低 1 GB 总预留率 24.1%（扩 96 MiB 为 27.2%），host 仍留 ≈1.70 GB；超过 30–35% 会先打崩 32 位 DMA 页，属于有害"占满"。判定是否真"利用"的唯一指标是**有效字节/预留字节 ≥10%**，而不是预留了多少 MB。

## 1. 2 GB 对 NPU 的意义：地址分级与账本

### 1.1 已 pinned 且 NPU 可寻址的 host 区（DTS 现状）

| 区 | 地址 | 大小 | 谁在用 | 依据 |
|---|---|---:|---|---|
| `npu_binary` | `0x84000000` | **10 MiB** | 固件 code/栈/AOT/TLM；驱动整段 ioremap | `DTS/an7581.dtsi:38-41`、`KD:1391-1396` |
| `npu_pkt` | `0x8a000000` | 44 MiB | WiFi RX 包缓存（芯片写、NPU 读） | `DTS/an7581-npu-wlan.dtsi:12-14` |
| `npu_txpkt` | `0x8cc00000` | 64 MiB | NPU TX 包缓存（token `<<11`） | 同上 `:15-17`、`CN/docs/wifi-eagle.md:101-114` |
| `npu_txbufid` | `0x90c00000` | 28 KiB | TX bufid 表 | 同上 `:19-21` |
| `npu_ba` | `0x90c07000` | 2 MiB | BA 节点池 | 同上 `:23-25` |
| `npu_dma` | `0x91000000+` | **12 MiB**（HL-04 下限） | BA 节点地址（`KD:1039-1041` 的 `"dma"` 名） | `DTS/an7581.dtsi:63-70` |

合计 **≈122 MiB 已在 1 GB 窗内 pinned**，且全部落在 `0x80000000..0xBFFFFFFF`。2 GB 里还剩 ≈1.88 GB 未 pinned（含 Linux 页缓存/容器）。**结论：2 GB 对 NPU 的直接意义 = 这块 122 MiB 已经证明"NPU 能读 host 大缓冲"，扩容只是加 DTS 预留，不涉及新硬件。**

### 1.2 "权重区 1 MiB → 8 MiB / host-pinned 4–32 MiB" 分级

| 级 | 区间 | 大小 | 依据 | 说明 |
|---|---|---:|---|---|
| **确定可用** | `0x8402D000..0x84180000` | 1.34 MiB | 两端均被真实读写：栈顶（`SP:150`）、AOT 槽（`SP:151`） | 同一 2 MB 孔径内、两点都已用过 → 中间位置可写 |
| **确定可用** | `0x841A5000..0x84200000` | 364 KiB | `0x841AC800`（L4S 状态）已用（`CN/npu_regs.h:353`） | 上界 `0x84200000` 即孔径边界，**边界本身【待实测】** |
| **确定可用** | `0x8cc00000..0x8e600000` | 26.0 MiB | token `<<11` 实际寻址到 13312 个 2 KB 槽（`CN/docs/wifi-eagle.md:101-114`） | 已 pinned、已实际读写；但**属于 WiFi TX 池，不能挪作模型** |
| **待实测** | `0x84200000..0x849FFFFF` | 8 MiB | 10 MiB 预留内、固件 2 MB 之外 | `R2 §7-E1` 的写读回环即可判定；**8 MiB 权重区就落在这里** |
| **待实测** | 新加 reserved-memory（任意 `0x80000000..0xBFFFFFFF` 内、1 MiB 对齐） | 4–32 MiB | 需新增 DTS 节点 + 驱动 ioremap/`of_reserved_mem` 交接 | 不改硅片，只需 DTB 变更；RAM-only 启动可先验 |
| **待实测/需澄清** | `0xC0000000..0xFFFFFFFF`（第 2 GB） | ≤1 GB | `DTS/an7581.dtsi:64` 注释称"NPU V2 把 ≥0xC0000000 的 DRAM 别名到 `0x80000000..0xBFFFFFFF`" | **该注释与"低 1 GB 直映射"并存，语义未解**；在澄清前不要把第二半内存算进 NPU 资源 |
| **不可用** | 未预留的 host 页（buddy/页缓存/容器内存） | — | 无连续性、可迁移、无 pinned 保证 | 写入会踩 host；NPU 侧也无 IOMMU 保护 |
| **不可用（暂）** | `≥0x84200000` 的**指令取指** | — | 全部代码 `<0x8400D000`，AOT 沙箱 `mepc` 上限 `0x84200000` 是策略（`CN/npu_op.c:538`） | 取指孔径未测 → AOT 槽不能搬出 2 MB，直到 E1 证明 |

**对命题的回答**
- **1 MiB → 8 MiB（NPU 自身孔径内）**：可以，但必须落在 `0x84200000..0x849FFFFF`（同一 10 MiB 预留内），前置条件是 E1 的写读回环通过；**代码仍只能在 2 MB 内**。
- **host-pinned 4–32 MiB**：可以，且**不需要扩孔径**——只要新预留块落在 `0x80000000..0xBFFFFFFF`（`alloc-ranges` 已覆盖 `0x91000000+`，`DTS/an7581.dtsi:66-70`）。4 MiB 是 `npu_dma`（12 MiB）可carve 的上限（要避开 BA 节点），8–32 MiB 必须新增节点。
- **不能**把权重放"未预留的 host 内存"再给 NPU 一个裸物理地址：Linux 会迁移/回收该页，且 NPU 侧无 IOMMU 兜底。

### 1.3 每级的最小验证（全部 RAM-only）

- 1.34 MiB / 364 KiB 两级：不需要新实验——它们已被两端真实使用；只需在 `E1` 里顺手做一次 `0x841A5000` 与 `0x841FFFFC` 的写读回环（确认孔径边界不是软的）。
- 8 MiB（`0x84200000`）：`R2 §7-E1` 原样执行（NDBG_CMD_WRITE/READ + trap 记录）。
- host-pinned 4–32 MiB：**先不改 DTS**，用 `npu_dma` 池 carve 4 MiB 做验证（`dma_alloc_coherent` 拿到物理地址 → 通过 NDBG 的 `arg0` 传给 NPU → `NDBG_CMD_WRITE` 写 4 KiB 魔数 → host 侧 `sys memrl`/`/dev/mem` 读回）；通过后再提 DTS 新增节点（8/16/32 MiB）。**注意 `npu_dma` 是 HL-04 的 12 MiB 红线，实验必须在 RAM-only 构建里做临时 carve，不得改默认配置。**

## 2. 算力/带宽对账：谁做什么

### 2.1 规模与延迟折算（决定"模型多大、多久跑一次"）

- 聚合算力：host 4×1.35 = **5.4 GHz**；NPU 8×720–800 = **5.76–6.4 GHz**。数字接近，但 host 有双发射 + 分支预测 + 32/64 KiB L1 + 共享 L2 + NEON + 64 位寻址 → **同频 IPC 与向量能力明显更高**；NPU 的优势是"零调度、零 cache 一致性开销、MMIO 直连"。
- **查表成本对比（关键分工依据）**：
  - NPU 表在 SRAM：hash ≈30 + 1 次 SRAM 读 10 ≈ **40 cycles @0.8 GHz ≈ 50 ns**。
  - NPU 表在 host DRAM（uncached 别名）：32 B 表项 = 8 次 73–95 → **584–760 cycles ≈ 730–950 ns**。
  - host 1 M 项哈希表：2–3 次 DRAM 访问 + 计算 ≈ **200–350 cycles @1.35 GHz ≈ 150–260 ns**【估算】。
  → **≤100 KiB 热表放 NPU（快 3–5 倍）；≥1 MiB 冷表放 host（快 3–4 倍）。** 这就是 R2-A4 该降级的量化理由。
- **模型常驻规模规则**（按 D-cache 8 KiB / 顺序 miss ≈50 cycles、`platform.md:158-161`）：
  | 权重规模 | 单次遍历 | 单 Hart 上限 | 适用 |
  |---|---:|---|---|
  | 8 KiB（全在 D-cache） | ≈1 024 行×50 ≈ 51 k cycles ≈ **64 µs** | ≈15 kHz | 逐包/逐事件 |
  | 64 KiB | ≈8.2×64 µs ≈ **410 µs** | ≈2.4 kHz | 每 N 包/毫秒级 |
  | 1 MiB | ≈**1.0 ms** | ≈1 kHz | 10–100 Hz 后台 |
  | **8 MiB** | ≈**6.5–8.2 ms** | **≈100–150 Hz** | 只做慢环（健康/趋势） |
- **结论**：把 8 MiB 权重"每包跑一次"是反模式；正确用法是 N1 + N4（8 KiB 常驻前向、8 MiB 慢环/按需）。

### 2.2 Host Adaptor 的 2.9 Mpps 到底卡在哪（按源码逐项拆）

任务给定上限 **64 B ≈2.9 Mpps** → 每帧 **344.8 ns** = NPU 端 **248–276 cycles**（720–800 MHz）。而 `host_out_start/finish` 的单帧成本（`CN/npu_hostadpt.c:215-253`）：

| 步骤 | 成本 | 依据 |
|---|---:|---|
| 空槽 own-bit 检查（`*(u8*)(ring+check*24) & 1`） | **73–95** | 描述符在 host DRAM，经 `| 0x40000000` 非缓存别名（`CN/npu_hostadpt.c:48-49,207-208`） |
| 读目标缓冲地址 `d[3]` | **73–95** | 同上是非缓存读（`:228`） |
| 写 `d[2]/d[1]/d[0]` | 3×posted ≈3 | `:249-251` |
| `HOSTADPT_RX_DMA_IDX` 写 | **40** | 每帧一次 MMIO（`:252`） |
| DMA kick（3 次指针/CTRL 写） | **≈40**（posted，但 CTRL 后需 fence） | `:177-180` |
| 等待完成位（轮询 `DMA_COPY_STATUS`） | **≥40 起** | `:185-189` |
| **合计** | **≈270–315 cycles** | — |

→ **单 Hart 在 2.9 Mpps 下已经超预算**（每帧可用 248–276）。这不是内存问题，是"描述符走非缓存别名 + 每帧一次 IDX"的问题。三条修法（都属于 N2）：
1. 描述符改用 **cached 别名**（对 host 写的 64 B 行做一次 `0xFC2` 失效，随后 16 字节/行命中共 7 cycles，参 `CN/docs/wifi-eagle.md:126-133` 的同款做法）；
2. `HOSTADPT_RX_DMA_IDX` 改成 **每 8–16 帧写一次**；
3. DMA 等待改成"上一帧 copy 与本帧描述符准备重叠"（`HAS_ASYNC_COPY` 已有骨架，`CN/npu_hostadpt.c:173-190`）。

**2.9 Mpps 的第二种解释**（若它是"host 侧投递能力"）：host 写 512×24 B 的 out-ring 只需 memcpy + 一次 doorbell，2 GB 内存下可加深环/多环 → host 侧不是瓶颈；瓶颈始终在 NPU 的每帧 MMIO。

### 2.3 分工矩阵（明确"不硬塞"）

| 工作 | 放 NPU | 放 host | 判据 |
|---|---|---|---|
| 5 元组/QUIC DCID 候选筛选（≤4 k 活跃） | ✅ | — | 40 cycles vs host 150–260 cycles |
| 1 M 项 conntrack / FOE 全表 / IPS 规则状态 | — | ✅ | 32 MB 级状态，NPU 无 cache（§2.1） |
| L7/SNI/证书/TLS 解析 | — | ✅ | 需 64 位与 NEON；NPU 无 FPU/无大 cache |
| 逐包 pcap 落盘/环缓冲 | 采样+搬运 | 归档/压缩/检索 | 2 GB 让 host 可留 256×1 MB 环 |
| 小模型前向（≤8 KiB） | ✅ | — | 逐包/毫秒级可行 |
| 8 MiB 权重遍历 / 训练 | 仅慢环 | ✅ 训练 | 8.2 ms/次 vs host 2 GB + NEON |
| IPsec/TLS 加解密 | — | ✅（SOE 优先） | NPU 无 AES/SHA/Zk（`platform.md:135`） |
| 遥测聚合/直方图 | ✅ | 汇总/展示 | 原子累加 10–15 cycles |
| 大缓冲/多租户排队 | 描述符/环 | ✅ 内存池 | 2 GB 是 host 的资源 |

## 3. 五个新机会（N1–N5，另见 §7 的 N6）

### N1 · host-pinned「NPU 状态页」：模型权重 + 事件环 + 版本栅栏 **[直/协]**
- **机制**：在 `0x80000000..0xBFFFFFFF` 内新预留一块（8/16/32 MiB），结构为 `hdr{magic,gen,kind,len,crc}` + 双份权重槽（A/B）+ 事件环 + 只读常量。host 写 B 槽 → `wmb` → `gen++`（偶数/奇数表示在用哪份）；NPU 侧每次推理前读 `gen`（1 次 cached load ≈7 cycles，命中时），不一致则切换；切换不需要停机。
- **为何以前没人做**：r2 阶段只有 2 MB 固件窗里的 1.34 MiB 缝隙；2 GB + 新预留块把"模型区"从"夹缝"变成"正规区"，且不必侵占 WiFi 的 `npu_pkt/npu_txpkt`。
- **关键假设**：①NPU 对 `0x8xxxxxxx` 的 cached 读与 host 的写之间没有硬件一致性（`platform.md:158-161` 已证"不 snoop"）→ 必须靠 gen + 失效指令；②`0x80000000..0xBFFFFFFF` 对 hart 直寻址成立（`CN/npu_op.c:946` 支持，但**只在 `0x8a000000` 等已 pinned 区被真实用过**，新块【待实测】）。
- **预算**：8 KiB 权重常驻 D-cache → 前向 200–400 cycles；8 MiB 慢环 = 6.5–8.2 ms/次；元数据 1 KiB；DRAM 8–32 MiB（host 出）。
- **最小验证**：E1（4 MiB carve + 写读回环 + 一次 8 KiB 权重读取计时）。
- **退路**：退回 R2 §1.2 的 1.34 MiB 缝隙 + 4 KiB 模型（仍可做健康预测）。
- **ICE**：I5 C3 E3 → **P0**（2 GB 条件下从"可选"升为"解锁项"）。

### N2 · 批式导出通路：DMA_COPY 大记录 + IDX 批量 + cached 描述符 **[直]**
- **机制**：①`host_out` 描述符改走 cached 别名（每 64 B 行一次 `0xFC2` 失效）；②`HOSTADPT_RX_DMA_IDX` 每 8–16 帧写一次；③新增"记录环"：96 B 记录（`{ts,wcid,len,reason,前 80 B}`）用 `DMA_COPY` 以 1–4 KiB 为单位批量写进 host-pinned 的 1 MB 块，每 16 条一次 doorbell。
- **为何以前没人做**：round 1 的 telemetry 只有 16 B 计数（`CN/npu_tlm.h:46-51`）；`host_out_finish` 逐帧写 IDX（`CN/npu_hostadpt.c:252`），没人算过 2.9 Mpps 的每帧预算（§2.2）。
- **关键假设**：①`DMA_COPY` 支持 SRAM→host DRAM（现有用例是 SRAM→host out-ring，`CN/npu_hostadpt.c:83`，方向相同）且完成位可批量轮询；②cached 描述符路径的失效成本 < 非缓存读省的 146–190 cycles/帧。
- **预算**：**每帧省 ≈150–190 cycles**（2 次非缓存读 146–190 → 2 次 cached 命中 14 + 均摊失效 ≈25–50）；记录环每 16 条 1 次 kick（40 cycles）→ 2.5 cycles/条。
- **最小验证**：E2（用 TR-471 造帧测 pps 上限）+ E3（记录环吞吐与 host 侧 CPU 时间）。
- **退路**：保持逐帧 IDX（现状），只做记录环（不影响数据面）。
- **ICE**：I5 C4 E3 → **P0**。

### N3 · 判决分层：NPU 只出「可疑 16 B」，host 做 L7/IPS 判决 **[直/协]**
- **机制**：NPU 维持 ≤4 k 活跃流的轻状态（SRAM 32 KiB），只对"新流/速率越界/端口可疑/DNS-TLS 首包"输出 16 B 事件到 N2 的记录环；host 用 2 GB 内存 + eBPF/nft/IPS 做全量判决与取证。
- **为何以前没人做**：R2-A4 想把 QUIC/5 元组表做在 NPU，但那是"用 NPU 做 host 更擅长的事"（§2.1 查表成本对照）。
- **关键假设**：事件率可控（≤50 k/s 时 16 B×50 k = 800 KB/s，host 单核 <2%【估算】）；漏判可接受（NPU 只筛不判）。
- **预算**：每包 40–70 cycles 筛 + 每事件 2.5 cycles 写环；SRAM 32 KiB。
- **最小验证**：E3（先跑合成事件流），再用真实抓包回放比对"NPU 筛出的集合 ⊇ host 判定的可疑集合"。
- **退路**：退回"每 wcid 字节计数"（`CN/npu_globals.c:508-510`）。
- **ICE**：I4 C3 E3 → **P1**（替代 R2-A4 的 P1 名额）。

### N4 · 训练在 host、前向在 NPU 的小模型闭环 **[直/协]**
- **机制**：host 用 2 GB 内的遥测归档训练（离线/夜间），产出 ≤8 KiB INT8 权重写入 N1 的 B 槽并 `gen++`；NPU 在 Hart 4/6 上以 100 Hz–1 kHz 前向，输出风险分进 W3 事件环（`CN/npu_w3.h:211-228`）。
- **为何以前没人做**：W3 只有固定阈值（`CN/npu_w3.h:147-150`）；LibrANPU v2 只有"health 报告"（`LN/driver/health.c:1-4`），没有"预测 + 在线换权重"。
- **关键假设**：风险分与后续 stall 的相关性可用（需 B5 soak 数据）；权重换版期间不漏帧（双槽）。
- **预算**：8 KiB 权重在 D-cache → 200–400 cycles/次；1 kHz = 0.4 MCycle/s ≈ 0.05% Hart；DRAM 2×8 KiB。
- **最小验证**：先用 `R2 §7-E3` 的 mhpm 标定 + 一次 24 h B5 soak 采轨迹，host 侧训练/回放，比较"模型 vs 阈值"的 AUC/误报；通过再上机。
- **退路**：纯阈值 + 模型只做报表（R2-C5 原方案）。
- **ICE**：I4 C3 E3 → **P1**。

### N5 · 多环多租户 Host Adaptor（2 GB 撑深环，NPU 侧上限仍是 MMIO） **[直]/[协]**
- **机制**：每租户/每 AC 一条 out-ring（寄存器布局留了 8 TX / 8 RX，`CN/npu_regs.h:126-133`），host 用 2 GB 给每条环 4–16 k 槽（512 → 16 k）。收益是隔离与突发吸收，不是每帧成本。
- **为何以前没人做**：只用了 ring0/1；2 GB 之前"深环"没有内存余量。
- **关键假设**：**环 2–7 存在**（寄存器步进 0x10 暗示 8 条，但从未配置过）——【待实测】；且 doorbell 语义按环独立。
- **预算**：每帧仍是 §2.2 的 MMIO 成本；多环只是并行度（多 Hart/多 ring）。
- **最小验证**：写 ring2 的 BASE/CFG 与一个描述符，盯 `IDX/DMA_IDX` 是否推进（RAM-only、单帧、失败即复位）。
- **退路**：单环 + 深环（host 侧加深，不改 NPU）。
- **ICE**：I3 C2 E2 → **P2**。

## 4. R2 的 21 个点重评分（2 GB + 1.35 GHz 条件下）

| 编号 | R2 阶段 | R2b 阶段 | 变化理由 |
|---|---|---|---|
| A1 自源帧 | P1 | **P1** | 与内存无关；host 变强不影响"去掉 ARM 介入"的价值 |
| A2 eMLSR 重传缓冲 | P2 | **P2**（E 升） | 副本可放 host-pinned，SRAM 不再是瓶颈；但"卡链时帧去哪"仍未证 |
| A3 队列水位闭环 | P1 | **P1** | 与内存无关 |
| A4 QUIC 5 元组表（NPU） | P1 | **P2** | §2.1 查表成本对照 → 大表交 host；改用 N3 |
| A5 多流分片重组 | P1 | **P1** | SRAM 足够，与内存无关 |
| A6 TDMA FC 背压 | P2 | **P2** | 位语义仍未证 |
| A7 组播零拷贝 | P2 | **P2**（仍推测） | 无证据变化 |
| B1 连续 PC 采样 | P0 | **P0** | 与内存无关；仍是所有优化的定向器 |
| B2 锁持有看门狗 | P0/P1 | **P0** | host 侧负载变重后，"无 ARM 介入的锁归因"更值钱 |
| B3 Mailbox 批量 | P1 | **P1** | host 单核 1.35 GHz 使"每次唤醒"相对便宜 → 不上调 |
| B4 槽强校验 | P1 | **P1** | host 侧可代算（8 MiB 权重区哈希）→ 仍 P1 |
| B5 统一时基 | P1 | **P1** | 反而更重要：host 大 pcap 需要跨端对齐 |
| B6 关键 Hart 自主重启 | P1 | **P1** | 与内存无关；仍是最高影响项之一 |
| B7 PLIC 源扫描 | P0 | **P0** | 与内存无关 |
| B8 命令面加固 | P1 | **P1** | 2 GB/多租户让 NDBG 任意写更危险 → 建议提前 |
| C1 Bloom 前置 | P1 | **P2** | 若大表搬到 host（N3），Bloom 的价值下降；保留作 NPU 侧 ACL 加速 |
| C2 BMGR 通用池 | P2 | **P2** | 未证 |
| C3 采样 pcap 环 | P1 | **P1→由 N2 接管** | 环从 364 KiB 扩到 host 的数百 MB；实现并入 N2 |
| C4 mhpm 事件编程 | P0 | **P0** | 与内存无关 |
| C5 健康预测 | P2 | **P1** | N4 解锁：host 训练 + NPU 8 KiB 前向 |
| C6 rate/airtime 公平 | P1 | **P1** | 与内存无关；host 侧 `iw` 对账更方便 |

**Top（新条件下）**：N1、N2、B1、B7、C4、B6、N4（C5）、B2。R2 的 A1/A3/A5 仍是 P1 主力。

## 5. 三条反面清单（host 明显更合适，别硬塞 NPU）

1. **大流表 / conntrack / IPS 规则状态**：1 M 项 ×32 B = 32 MB，NPU 只有 8 KiB D-cache，每次 32 B 表项 = 584–760 cycles（0.73–0.95 µs），host 200–350 cycles（0.15–0.26 µs）【估算】。NPU 只保留 ≤100 KiB 热表。
2. **L7/TLS/证书/压缩解压**：NPU 无 MMU 大页、无 FPU、无 Zbb，字符串/变长解析的单位成本远高于 A53；2 GB 也让 host 可以整块加载词典/规则。NPU 只做固定偏移的位域判断。
3. **8 MiB 级模型逐包推理 / 任何训练**：8.2 ms/次（§2.1）与逐包矛盾；训练需 2 GB 与 NEON。NPU 的正确位置是"≤8 KiB 常驻前向 + 8 MiB 慢环"，或者干脆只做特征提取与搬运。

## 6. 三个最小实验（RAM-only、可回滚、不写 Flash）

- **E1 · host-pinned 4 MiB 页 + 8 KiB 权重读取计时**
  1. RAM-only 启动；host 侧在 `npu_dma` 池临时 `dma_alloc_coherent` 4 MiB（或用一个测试用 reserved node），`memset` 成 `0x5A` 图样。
  2. 把该页物理地址通过 NDBG 的 `arg0` 传给 NPU（`sys memwl 1e906848 4` 选 Hart 4 → `arg0` 写物理地址 → `cmd=2` 读 `0x84200000`/该页首/尾各 1 字）。
  3. 判据：读回 `0x5A5A5A5A` 且 `trap_cnt` 不变 ⇒ NPU 可直读 host-pinned 区；再把同一页当"权重"，用 `mcycle` 计时 8192 次 64 B 行读 → 得到 µs/8 KiB，用于校验 §2.1 的模型规则。
  4. 风险/回滚：只读 + 单次写魔数；页由 host 拥有，NPU 越界只会 trap（`CN/npu_main.c:551-565`）；重启恢复。
- **E2 · Host Adaptor 上限实测（验证 2.9 Mpps 与批量化收益）**
  1. 用 TR-471 测试模式造 64 B 帧（`CN/npu_tr471.c:699-722`），以 0.5→3 Mpps 阶梯递增 60 s。
  2. 记录：`NC_BRIDGE_EGRESS_FAIL`、out-ring 满次数、`ndbg->hart[3].beat`（每 pass 处理数）、host 侧 `rx_dropped`。
  3. 再做 A/B：①现状（逐帧 IDX + 非缓存描述符）；②IDX 每 8 帧 + 描述符 cached 别名（`0xFC2` 失效）。判据：同一丢包率下 ② 的可持续 pps 提升 ≥30% 即证 §2.2 的结论。
  4. 回滚：纯固件 RAM-only 替换；不动 Flash。
- **E3 · 16 B 事件记录环 + host 排空成本**
  1. NPU 侧在 host-pinned 64 KiB 环里写 4 096 条 16 B 记录（每 16 条 1 次 `DMA_COPY` kick），`mcycle` 记每批 cycles。
  2. host 侧一个线程以 1 ms 周期读 doorbell（64 B 缓存行读 64 条），统计 CPU 时间/1 000 条。
  3. 判据：NPU 侧 ≤3 cycles/条、host ≤2% 单核 @50 k 事件/s → N3 可上；否则降为"每 64 条一批"或退回计数。
  4. 回滚：环在 host 内存，停写即失效；不触碰数据面路径。

## 7. 把 2 GB 拉满：host-pinned 激进方案（N6）+ 预算表 + 利用率/压测 + 有害清单

> 前提：低 1 GB（`0x80000000..0xBFFFFFFF`）是 **32 位 DMA 设备的可寻址区**——依据是所有 QDMA/WiFi/NPU 缓冲都被显式钉在低 1 GB（`DTS/an7581.dtsi:33-69`、`DTS/an7581-npu-wlan.dtsi:12-25`）；高 1 GB（`0xC0000000..0xFFFFFFFF`）对 NPU hart **不可达**（除非 `DTS/an7581.dtsi:61` 那条别名注释成立，且即使成立也只对 DMA 引擎有意义，`R2b §1.2` 已标待实测）。

### 7.1 低 1 GB 里"可安全新增预留"的空洞（逐个核对现有节点）

| 空洞 | 范围 | 大小 | 可否用 | 原因 |
|---|---|---:|---|---|
| ATF 之后、npu_binary 之前 | `0x80200000..0x84000000` | 62.0 MiB | **不可** | 内核镜像/DTB/boot 载荷区（HL-03 镜像 ≤32612k，`SP` 与仓库门禁），实际占用【待实测】 |
| npu_binary 之后、ramoops 之前 | `0x84A00000..0x86FF0000` | 37.9 MiB | **仅量产可用** | RAM-only 验证时 `tftpboot 0x85000000` 正落在此区（白皮书 §6.1），测试期会被覆盖 |
| npu_ba 之后、npu_dma 起点前 | `0x90E07000..0x91000000` | 1.98 MiB | 可用（太小） | 可做控制页，不够放模型 |
| npu_dma alloc-ranges 内 | `0x91000000..0xBC000000` | 688 MiB | **可 carve 12 MiB** | 受 HL-04 的 12 MiB 红线约束，不能多占 |
| **低窗顶部** | **`0xBC000000..0xC0000000`** | **64 MiB** | **推荐** | 连续、在 NPU 窗内、与所有现有节点零重叠；把 `npu_dma` 的 `alloc-ranges` 收到 `…0xBC000000` 即可完全避让（可扩到 `0xBA000000..0xC0000000` 的 96 MiB） |

### 7.2 推荐方案：`npu_page` 64 MiB（可扩 96 MiB）内部分配

| 子区 | 偏移 | 大小 | 用途 | 读写方 |
|---|---|---:|---|---|
| `hdr` | `+0x000000` | 4 KiB | `magic/version/gen/flags/crc`，双槽权重元数据 | host 写、NPU 读 |
| `weights A/B` | `+0x001000` | 2×8 MiB（扩 2×16） | INT8 权重 + 每槽 CRC32 | host 写 B、NPU 读 A |
| `feature_mirror` | `+0x100000` | 12 MiB | host 推送的 CIDR/5 元组/租户标签镜像（NPU 只读） | host 写、NPU 读 |
| `event_ring` | `+0x1C0000` | 8 MiB | NPU→host 16 B/96 B 事件与采样记录（N2/N3） | NPU 写、host 读 |
| `telemetry_ring` | `+0x240000` | 32 MiB | 4×8 MiB 轮转：直方图/水位/drop 原因/时基 | NPU 写、host 读 |
| `queue_shadow` | `+0x440000` | 4 MiB | 每租户/每 AC 队列水位影子与 BA 快照 | 双向 |
| 余量 | `+0x480000` | 8 MiB | 预留（扩 96 MiB 时变 40 MiB） | — |

**为什么是 64 MiB 而不是 256 MiB**：NPU 侧的有效消费者只有 8 KiB D-cache + 100 KiB SRAM；权重超过 8 MiB 就只能 ≤100 Hz 慢环（§2.1），遥测超过 32 MiB 只是延长排空窗口而不是提高带宽（Host Adaptor/DMA 带宽才是上限，§2.2）。**再大就是"锁死 DMA 页"，不是"利用内存"**（§7.5）。

### 7.3 落地方式（零硅片改动，全在 DTS/驱动/固件）

1. **DTS**：新增 `npu_page: npu-page@bc000000 { no-map; reg = <0x0 0xbc000000 0x0 0x4000000>; }`，并把 `npu_dma` 的 `alloc-ranges` 由 `0x91000000 size 0x2f000000` 改为 `size 0x2b000000`（收在 `0xBC000000`，`DTS/an7581.dtsi:62-69`）。
2. **节点引用**：`&npu { memory-region = <&npu_binary>, …, <&npu_page>; memory-region-names = "binary", …, "page"; }`——驱动已按名字取区（`KD:980`、`KD:1446-1448`），加名字即可机械接入。
3. **交接给固件**：用 **MIB30 = `npu_page` 物理基址、MIB8 = 大小、MIB9 = `gen`**（三个都是"保留/仅别名、未使用"的槽：`SP:276-277,298`），由驱动在 `boot_cluster` 时写入（`KD:552-565`）。固件侧在 `npu_main` 只读这三个 MIB 并校验 `magic`，失败即整块不用（零风险降级）。
4. **host 侧访问**：`no-map` 区不在线性映射内，驱动须 `ioremap`/`memremap` 后再读写（与 `fw_res` 同款，`KD:1391-1396`）；**禁止**用普通 `kmalloc` 指针，避免 cache 别名。
5. **换版权栅栏**：host 写 B 槽 → `wmb()` → `hdr.gen++`（奇数/偶数表示在用槽）→ 固件在下一次慢环入口比较 `gen`；固件只读 A/B 中"gen 指示的那一份"，切换零停机。固件侧读权重的第一件事是对 64 B 行做 `0xFC2` 失效（`CN/docs/platform.md:144-156`）。

### 7.4 2 GB 全量预算表（低 1 GB 精确切分 + 高 1 GB 归属）

| 区域 | 地址 | 大小 | 用途 | 状态 |
|---|---|---:|---|---|
| ATF | `0x80000000` | 2.0 MiB | 安全监控 | 固定 |
| kernel/DTB/boot | `0x80200000..0x84000000` | 62.0 MiB | 内核 + 启动载荷 | 固定（不可 pin）【待实测实际占用】 |
| `npu_binary` | `0x84000000` | 10 MiB | 固件 2 MiB + 1.7 MiB 可用 + 8 MiB 待证 | NPU |
| boot 载荷（仅 RAM-only） | `0x84A00000..0x86FF0000` | 37.9 MiB | tftp 落点 | 测试期占用 |
| ramoops | `0x86FF0000` | 64 KiB | pstore | 固定 |
| `qdma0_buf` | `0x87000000` | 32 MiB | 网络 DMA | 固定 |
| `qdma1_buf` | `0x89000000` | 16 MiB | 网络 DMA | 固定 |
| `npu_pkt` | `0x8A000000` | 44 MiB | WiFi RX 包缓存 | 固定 |
| `npu_txpkt` | `0x8CC00000` | 64 MiB | WiFi TX 包缓存（token 区 26 MiB 在用） | 固定 |
| `npu_txbufid` + `npu_ba` | `0x90C00000` | 2.03 MiB | bufid 表 + BA 节点 | 固定 |
| 小空洞 | `0x90E07000..0x91000000` | 1.98 MiB | 控制页（可选） | 空闲 |
| **`npu_page`（新）** | **`0xBC000000`** | **64 MiB（可扩 96）** | 模型/特征/事件/遥测/队列影子 | **新增** |
| host 低窗可用（含 `npu_dma` 12 MiB 池） | `0x91000000..0xBC000000` | 688 MiB | skb/page cache/容器 | 683 MiB 可用 |
| host 高窗 | `0xC0000000..0xFFFFFFFF` | 1024 MiB | page cache / 本地模型 / RAG / 容器 | 全量可用（NPU 不可达） |
| **合计** | — | **2048 MiB** | host 可用 ≈ **1704 MiB（83%）**，NPU/WiFi/kernel 固定 ≈ **346 MiB（17%）** | — |

对应"拉满"的口径：**低 1 GB 预留率 = (2+10+32+16+44+64+2.03+12+64)/1024 ≈ 24.1%**（`npu_page` 扩到 96 MiB 则 27.2%）；再往上加就开始挤压 32 位 DMA 页（§7.5）。

### 7.5 利用率指标（都可在 host 侧采集）

1. **低窗预留率** `pinned_low / 1024 MiB`：警戒 30%，超过就停。
2. **DMA 页水位**：`grep -E "DMA|DMA32|Normal" /proc/zoneinfo` 的 `free/min/low`；`cat /proc/buddyinfo` 的 order≥3 块数；`/proc/vmstat` 的 `allocstall_*`、`pgscan_direct`。判据：`allocstall` 相对基线不增 2 倍。
3. **有效字节/预留字节**（本方案的核心指标）：NPU 每 60 s 实际读写的字节 ÷ `npu_page` 预留字节。**<1% 视为无效占用**（应缩容）；模型区期望 ≥10%/60 s（8 KiB 前向 @1 kHz ≈ 8 MB/60 s，占 16 MiB 权重槽的 50%）。
4. **搬运带宽**：`DMA_COPY` 的 MB/s（E3 实测）与 `host_out` 的 pps（E2 实测）——这是"内存拉满"能否兑现成吞吐的唯一硬指标。
5. **跨端时基偏差**：`hdr.gen` 换版次数 / 撕裂次数（应为 0）、TLM 时间戳与 host `ktime` 的 60 s 漂移（B5）。

### 7.6 压力测试（RAM-only、可回滚）

- **S1 预留后 24 h 稳态**：10G iperf + 4 KiB 随机页缓存压力 + 64 MiB `npu_page`；监控 §7.5 的 2/3/4。判据：`allocstall` 不超基线 2×、`rx_dropped` 不增、`有效字节/预留字节 ≥10%`。
- **S2 预留率爬坡**：把 `npu_page` 从 64→96→128 MiB 逐级重设（每次重载 DTB，不写 Flash），记录首个出现 `alloc_skb`/`dma_map` 失败或 `rx_dropped` 上升的档位 → 得到该板的**安全预留上限**（预期 25–35%）。
- **S3 换版撕裂**：host 每 10 ms 换 `gen`，NPU 每 1 ms 读 8 KiB 并校验 CRC32；1 h 内 0 撕裂、0 校验失败。
- **S4 事件/遥测回压**：NPU 以 50 k 事件/s 写 32 MiB 遥测环 + 8 MiB 事件环，host 每 1 s 排空；检查 `lost` 计数与 host 单核 CPU（目标 ≤2%）。
- **S5 boot 冲突**：RAM-only `tftpboot 0x85000000` 启动后，校验 `0x84A00000..0x86FF0000` 被载荷覆盖、而 `npu_page` 未被触及（`sys memrl` 读 `0xBC000000` 的 magic）。

### 7.7 "占满"是无效或有害的六种做法

1. **把低 1 GB 预留 >30–35%**：低 1 GB 是 32 位 DMA 的唯一可寻址区，先崩的是 QDMA/WiFi（skb、DMA 描述符分配失败），不是 NPU。
2. **把高 1 GB 划给 NPU**：hart 不可达（`R2b §1.2`），只能被 DMA 引擎用，且别名语义未证 → **纯浪费**。
3. **预留但不 `no-map`/不交给驱动**：内核会把该段当空闲页复用（page cache 可回收、可迁移），NPU 读到的是别人刚写的数据 → **静默损坏**，比崩溃更难查。
4. **在 `0x84A00000..0x86FF0000` 放常驻数据**：RAM-only 验证时被 tftp 载荷覆盖（白皮书 §6.1 的启动方式就落在这）。
5. **用 `dma_alloc_coherent` 按请求/按包分配**：碎片 + `GFP_ATOMIC` 抖动，已有 992-34 的教训（`KD:34` 相关补丁）；`npu_page` 必须一次性预留。
6. **"预留 256 MiB 但 NPU 从不读"**：§7.5 指标 3 低于 1% 就属于此类——锁死 DMA 页换取零收益，**这是最典型的"无效拉满"**。

### 7.8 风险与回滚

- 全部改动落在 DTS/驱动/固件三处，**不写 Flash**：RAM-only 启动即可 A/B；`npu_page` 缺失时固件按 MIB8=0 直接跳过（零风险降级）。
- 若 S2 找不到安全上限（低窗预留 <25% 就开始 `allocstall`），则退回 64 MiB 方案并优先保证 N1 的 16 MiB 权重双槽 + 8 MiB 事件环（32 MiB 版本）。
- `npu_dma` 的 `alloc-ranges` 一旦收紧，BA 节点的可分配空间从 688 MiB 降到 688−96 MiB 量级，**需要 S1 里单独确认 BA 分配成功**（`KD:1039-1041`）。

## 8. 证据索引（本文件新增/复用的关键位置）

`DTS/an7581.dtsi:38-41`（10 MiB 预留）、`:63-70`（`npu_dma` 12 MiB + "≥0xC0000000 别名"注释）、`:269-277`（1.35/1.4 GHz OPP 均 `turbo-mode`）；`DTS/an7581-npu-wlan.dtsi:12-25`（`npu_pkt` 44 MiB / `npu_txpkt` 64 MiB / `npu_ba` 2 MiB）；`KD:33,1039-1041,1391-1396`（固件 2 MiB 上限、`"dma"` 区用于 BA、整段 ioremap）；`CN/npu_op.c:946,955-956`（1 GB 窗 + 非缓存别名换算）；`CN/npu_hostadpt.c:48-49,83,173-190,207-253`（非缓存描述符、DMA_COPY、逐帧 IDX）；`CN/docs/wifi-eagle.md:101-133`（13 312 token、`token<<11`、cached txdone 实证）；`CN/docs/platform.md:110-125,135-141,158-161`（成本模型、ISA 边界、D-cache 非一致性）；`CN/npu_tlm.h:46-51`（16 B 遥测记录）；`CN/npu_w3.h:147-150,211-228`（阈值与事件环）；`CN/npu_regs.h:126-133,353`（Host Adaptor 环布局、L4S 状态在 `0x841AC800`）；`SP:150-156`（栈/AOT/TLM/TR471 与 364 KiB guard）；`R2 §1.2/§7-E1`（2 MiB 判定实验）。

**待实测（本文件新增）**：①`0x84200000` 以上 8 MiB 与孔径边界；②`0x8xxxxxxx` 对新 reserved 区的 hart 直寻址；③Host Adaptor ring 2–7 存在性；④`0xD0000000+`（第二 GB）是否真如 DTS 注释被别名到 `0x8..0xB`；⑤描述符 cached 路线的净收益（E2 A/B）；⑥`DMA_COPY` 的持续带宽上限（未知，E3 会给出 MB/s 量级）。
