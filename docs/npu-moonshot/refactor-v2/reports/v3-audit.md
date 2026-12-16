# v3 方案独立审计报告

> **修复状态（lead，2026-12-16）**：本文件保留首轮与复验记录；其中列出的 DP_Arena 越界、c_total 旧门槛、page cache 后备来源、子报告冲突、B11 时间线、B8 门禁、U_cp^eff、MIB10、OOM 演练、工具/SOE 依赖等问题均已在主方案与四份子报告中修正。**最终以 `docs/npu-moonshot/refactor-v3/xr1710g-npu-refactor-v3.md` 为准**；本报告中的旧数字只作审计历史，不代表当前基线。

> 审计对象：`docs/npu-moonshot/refactor-v3/xr1710g-npu-refactor-v3.md`、`EXECUTIVE-BRIEF.md`、`README.md`，以及 `docs/npu-moonshot/refactor-v2/reports/v3-ai-prune.md`、`v3-npu-realloc.md`、`v3-cpu-util.md`、`v3-memory-max.md`；参考 v2、`target/linux/airoha`、`.npu-moonshot-tmp/ClankerNPU`。行号按当前文件。只读审计，未改被审文件。

## 复验结论（2026-12-16，第 2 轮）

**主方案与新版三档预算复验通过；交付文本仍有 3 处硬残留，清理后可签收。**

- 已复核解除：DP_Arena 现自 `+0x0C1000` 起、止于 `+0x100000`，容量与地址均合 1,048,576 B；`F≤34/c_total≤0.5` 已改为 `c_total=1.30+F×0.004`，仅在“不再作为门禁”语境出现；B10 三档合计均 2,048.00（A/B/C 物理占用 51.34%/71.29%/97.00%，MemAvailable 自算 1,162.6/808.75/350.42 MiB）；B11 的 P1（D0–D7、D9、D12）/P2（D8、D10、D11）与 D0–D12 对齐；B8 AI 专属符号/DP 白名单、`U_cp^eff`、3 MiB MIB10、OOM 演练、工具/SOE、H2≤5、Writeback、MemAvailable 目标、300 MiB 增量注均已落文。
- **残余 1（硬）**：`v3-ai-prune.md:152` 仍写“真实 page cache 目标 1,092/736.75/439.68”，与新 B10（三档均 256、`min(F,256)`、C 需 F≥256）冲突；改为新口径。
- **残余 2（硬）**：`EXECUTIVE-BRIEF.md:57` 立即动作仍写“降到 600 MiB 看 MemFree 反应”；新口径为“从 `min(F,256)` 降 64 MiB”（主文 `L332`、内存报告 `L211`），同步改。
- **残余 3（硬）**：`v3-memory-max.md:91,235` 的 3 MiB 验证仍对 `0x84200000–0x849FFFFF` 预写魔数/判“7 vs 8 MiB”；3 MiB 档保留 `+2 MiB` 的 1 MiB 数据段，验证范围应为 `0x84300000–0x849FFFFF`，`M4` 同步改；2 MiB 档另立。
- 附带残句（非阻断）：`v3-cpu-util.md:25` “NPU Hart6 微型 AI……另行确认”与其 `:45`“已删（0 保留）”冲突，改为已删。
- 首轮 B1–B6 均已解除；下文保留首轮记录作追溯，冲突时以本节及主方案为准。

## 首轮结论（留档）

**需修正后再交付，当时版本不宜作为实现与验收基线。**

- 方向成立：主方案、BRIEF、README 的运行时 AI 清零叙述干净；AOT、ACL/FastTable、L4S/AQM、遥测/TR-471、eMLSR 保留清楚，未见误删。
- 主文按优先级 1 逐项核对：NPU/A53/云 AI、MIB30 AI 语义、1 MiB AI 用途、旧 B8/B9 AI 验收及 AI 内存/端口清单均已清零；旧 B8/B9 已替换为去 AI 与 CPU 控制面，主文无 BM25/L1 保留项。残留集中在子报告（见 B4）。
- 利用率原则自洽：不把稳态包处理塞回 CPU；clean 档高 idle 是正确结果，混合/压力档才提高有效工作；NPU 无消费者即停，100% busy 判失败；AI 预算未被写成已实测释放（主文 `L15/L265`）。
- 但存在 **6 个阻断**：DP_Arena 地址表越界、`c_total≤0.5` 旧门禁残留、B10 的 page cache 目标缺少可验证后备来源、若干子报告仍保留 AI/BM25/MIB30/N6 旧裁决、B11 与 P1/P2 时间线冲突、B8 的 `arena` grep 门禁会与 DP 命名冲突。修正前，B8/B10/B11 的“通过”口径不完整。

## 首轮阻断问题（均已修复）

**B1. DP_Arena 地址表自 `+0x101000` 起越出 1 MiB 范围，压掉右侧 256 KiB 护栏**
- 位置：`xr1710g-npu-refactor-v3.md:153,160-167`；`v3-npu-realloc.md:137-144`。
- 事实：`FLOW_COLD` 声明 `+0x081000`、256 KiB，应到 `+0x0C1000`；表却把 `REASM` 放在 `+0x101000`，凭空跳过 256 KiB；末项 `GUARD` 到 `+0x140000`，即 `0x84180000`。容量列合计虽为 1,048,576 B，地址跨度实为 1,310,720 B（1.25 MiB）。`REASM` 起全部落入 Arena 与 AOT 之间的右侧护栏，AOT 本身未被压到。
- 精确修正：两份文档统一为 `DP_HDR +0x000000`、`SAMPLE_RING +0x001000`、`EVENT_RING +0x061000`、`FLOW_COLD +0x081000`、`REASM +0x0C1000`、`WQ_STATE +0x0D1000`、`AGING +0x0D3000`、`SELF_SRC +0x0DB000`、`TLM_AGG +0x0DF000`、`GUARD/RSV +0x0F7000`、`GUARD +0x0FF000`，结束于 `+0x100000`；报告 `FLOW_COLD` 结束地址同步改为 `+0x0C1000`。

**B2. `c_total≤0.5`/`F≤34 flows/s` 是 v2 单核旧算法，与 H_total=6.25 M 直接冲突**
- 位置：`xr1710g-npu-refactor-v3.md:227`；`v3-cpu-util.md:118`。
- 事实：5 Mpps、F=0 时主文与 B0 已正确给出 `c_total≈1.30`；再加入 `F=34` 得 `0.05+34×20k/5M+1.25=1.436`，在 H_total=6.25 M 下达不到 0.5。B0 自身 `1.30/0.47` 与 H_total 一致，问题在 §4.2 的旧门槛残留。
- 精确修正：删去这两处“F≤34 才保 c_total≤0.5”，改为 `c_total=1.30+F×20k/5M`；若需上限 C，写 `F≤(C−1.30)×5M/20k`（C=2.0 时为 175 flows/s），并声明 `c_total≤0.5` 不再作为 v3 门禁。

**B3. B10 的 page cache 目标缺少可验证文件后备来源，验收尚未闭环**
- 位置：`xr1710g-npu-refactor-v3.md:299-305,313,395`；`v3-memory-max.md:118,166`。
- 事实：B10 要求 A/B/C 真实文件页缓存 1,092/736.75/439.68 MiB，且 A/B 需 ≥600 MiB 由 mincore/vmtouch 证实；方案只列根文件系统/日志/固件包，未给语料清单、路径与来源。本机持久存储为 512 MiB SPI-NAND，`ubi` 分区 `0x1b700000` 仅 439 MiB（`an7581-gemtek-common.dtsi:216`），`usb0_phy` 为 disabled（同文件 `184-185`），按此缺少 A/B 的 ≥600 MiB 与 C 的 439.68 MiB 真实工作集载体证明。除非另建外部只读存储/网络文件系统，而方案未给出容量、带宽与稳定性预算。
- 精确修正：先列出语料清单并以实测可读文件总字节 F 定义上限 `page_cache_target≤F`，或明确外部只读来源及其预算；按差额同步下调 page cache、上调 MemFree 或其他有实证消费者，保持每档 2048.00；B10 的 600/600/300 下限与验收命令一并重算。

**B4. 四份子报告仍保留 AI/BM25/MIB30/N6/Arena 旧裁决，与主方案冲突**
- 位置：`v3-ai-prune.md:17,47,101,107,126-127,133,148-149`；`v3-cpu-util.md:44`；`v3-memory-max.md:89`。
- 冲突：`ai-prune:101/127` 写 MIB30“永不分配/保留未分配”、`:148` 仍列为待决，主文 `L177` 已改 DP 命令字；`:18/133` 写 N6 可继续作候选，主文 `L181/L332` 已取消；`:47` 推荐 FTS5/BM25、`:149` 仍问是否保留 BM25，而 `cpu-util:50` 已裁决不新增 BM25/RAG；`cpu-util:44` 写 Hart6 微型 AI“由 NPU 负责人决定去留”，与 0 保留冲突；`memory-max:89` 给出另一套 256 KiB 事件环 + 256 KiB“AOT 权重/热片”布局。另 `ai-prune:107` 使用 `B11-AI-opt-in`，与主文 B11=NPU DP 编号相撞。
- 精确修正：按主文统一——AI 0 保留、BM25/RAG 服务不新增、MIB30 仅 DP、MIB7/8/9 空置、N6 取消；`memory-max:89` 指向修正后的 DP_Arena 表并删除 AOT 权重分区；微型 AI 行改为“已删”；未来研究用独立编号，不占 B11。`ai-prune:17/126` 的“立即回收 1 MiB”改为“从 AI 解绑并转 DP_Arena，不返还 Linux”。

**B5. B11 与 P1/P2 时间线冲突，且 D0–D9 未覆盖全部承诺服务**
- 位置：`xr1710g-npu-refactor-v3.md:366-367,396`；`v3-npu-realloc.md:210-219`；`xr1710g-npu-refactor-v3.md:139-146`。
- 事实：P1 退出条件要求 B11 通过，但 B11 含 D8 airtime，而 airtime 属 P2（主文 `L143`、报告 `L218`）；同时 D0–D9 没有自源探测、AOT 策略、QUIC、遥测聚合、老化候选的 D 项，P1/P2 承诺的服务缺验收映射。
- 精确修正：将 B11 拆为 P1 门禁（D0–D7、D9，单列自源/AOT）与 P2 扩展（D8 airtime、D10 QUIC、D11 聚合/老化等），P1 退出只引用前者；或在路线图中把 B11 整体移到 P2 之后。

**B6. B8 的 `grep ... arena` 门禁与 DP_Arena 命名冲突，构成自败门禁**
- 位置：`xr1710g-npu-refactor-v3.md:62`；`v3-ai-prune.md:82`。
- 事实：当前源码 0 命中成立，但 DP_Arena 落地后源码或注释一旦出现 `arena`/`dp_arena`，该命令会把正常 DP 代码判成 AI 残留，B8 自败。
- 精确修正：改为 AI 专属符号集，例如 `grep -REn '\b(ai_hdr|ai_result|ai_advise|infer|model_weights|AI_ARENA)\b'`，并显式白名单 `DP_Arena|dp_arena|DPR3`；保留镜像无模型/权重文件和运行态无 AI 进程/端口检查。

## 首轮重要问题（留档）

**I1. 真实 page cache 公式漏 `−Writeback`**：主文 `L299`、`v3-memory-max.md:118,166` 写 `Cached−Shmem−Dirty`，但 `L99/L313` 与报告 `L57/L182` 写四项式。统一为 `Cached−Shmem−Dirty−Writeback`；表格估值与验收公式需同口径。

**I2. MemFree 预算与门禁混用；要求的 `54.42/40/24` 与 `page cache=1092` 互相冲突**：主文 `L300` A 档预算为 46.60，`L312` 门禁上限为 54.42；若 A 档取 54.42，合计变 2,055.82，page cache 须降到 1,084.18。B 档预算 40、C 档 24 与合计自洽。改法二选一：保留“规划 46.60、硬顶 54.42，顶格时 page cache 同减 7.82”；或将 A 档预算改为 54.42、page cache 改为 1,084.18 并同步 B10。

**I3. MemAvailable 目标两套数**：`v3-memory-max.md:168` 表 8 为推荐 1,000/700/430，`L219` 与主文 `L315` 为 1,150/800/500。以 `MemFree+page cache+SReclaimable−24` 复算约为 1,163/809/504，统一采用 1,150/800/500，并改表 8。

**I4. “300 MiB 去向”是增量分配而主文未注明**：主文 `L269-278` 给 conntrack 400k 50.00、nft 2M 44.00、flow 256k 25.00、pcap 96 MiB 环 32.00；而完整占用见 `L292-299`（146.48/108.00/48.83/96.00）。`v3-memory-max.md:66` 已说明“分得量、不是逐行全量”，主文应照此注明，否则 50 对 146.48、96 环只拨 32 会被读成算错。

**I5. B11 缺 H1 门槛，功耗/温度只列指标未给阈值**：主文 `L396` 只写 H2≤6 cycles，H1≤2.5 cycles/pkt 在 `L117/L134/L407`，应补入 B11；`功耗/温度`在 `v3-npu-realloc.md:201` 有 ≤基线+0.5 W、≤+2 ℃，主文门禁未带该阈值，补上或移出核心度量。

**I6. `U_cp^eff` 定义了但无通过门槛，且“有效控制面 10%”实为 U_cp**：主文 `L240` 定义 `U_cp^eff`，`L394` B9 将它列为度量，但通过条件只有 `U_cp≤0.40/1.60`；压力档还含 P2 编译/OTA 任务（`L209-210`），却在 `L240` 只白名单 P0/P1。改为分档白名单，并加“未归因忙时 `U_cp−Σ白名单−IRQ/softirq≤ε`”门槛；`L18/L433` 的“混合档有效控制面 10%”改为“集群非 idle 10%”。

**I7. `npu_binary` 3 MiB 档的 MIB10 前置写反**：主文 `L182/L333` 与 `v3-memory-max.md:216` 称缩到 3 MiB 前必须重定向 MIB10；但 3 MiB 窗口为 `0x84000000–0x842FFFFF`，`MIB10=+0x200000=0x84200000` 仍在窗口内（`v3-memory-max.md:90` 自身也如此写），仅 2 MiB 档会落到窗口外。精确改法：3 MiB 档保留 MIB10，验证固件在 `+0x300000` 以上无访问并只映射 3 MiB；2 MiB 档才必须重定向。`v3-npu-realloc.md:178` 仍把 2 MiB/回收 8 MiB 列为 P2 选项，与主文 3 MiB/7 MiB 不一致，一并统一。

**I8. B10 的“OOM 演练”与“OOM=0”通过门槛冲突**：主文 `L395` 场景含 OOM 演练，门槛写无 OOM/direct reclaim；`v3-memory-max.md:195` 要故意越界直到 OOM。改为“稳态窗口 OOM=0；专项演练单独判定首杀对象与恢复，不计入稳态门槛”。

**I9. 验收工具与 B7 的 SOE 依赖在当前树缺失**：`.config:1933,6273` 将 perf/iperf3 设为 `=m`，`5516/6440/7315` 关闭 conntrack/tcpdump/stress-ng，未发现 vmtouch/rt-tests；B9/B10/内存 §5.2 的命令需测试镜像或主机侧采集。另当前内核 `.config`/`patches-7.4` 未找到 `CONFIG_NET_AIROHA_SOE` 或 SOE 驱动，B7（`L392`）的“SOE IPsec 多 Gbps、ARM<5%”缺少可执行依赖；需标明外部分支前提，或将 B7 拆为当前树可测与外部 SOE 两项。

## 首轮次要问题（留档）

- `SELF_SRC` 容量 16 KiB，描述只合计 `4×2 KiB+4 KiB=12 KiB`（主文 `L164`）；补“+4 KiB 预留”或改 12 KiB。
- B8 末尾“AOT/规则/AOT 仍工作”重复（主文 `L393`），应为“AOT/规则/ACL”。
- B11 的 D0–D9 括号漏 D1 基线（主文 `L396`）。
- 主文 `L62` 表格内 grep 的裸 `|` 破坏 Markdown 列；改 `\|` 或 `&#124;`。
- Image 实为 14,923,784 B（14.23 MiB），启动保留按 `~15 MiB` 取整（`v3-memory-max.md:47`），使 52 MiB 偏高约 0.77 MiB；强推算标签已写，可加注。
- H2 加入 6 cycles 后 `1,200×600k/800M=90.0%`，恰好贴上限、无测量余量；6 cycles 门槛需注明含全部分支/计数，并按 90.0% 边界判定。
- `v3-npu-realloc.md:184` 的低窗预留率 24.1% 按 246.09/1024 应为 24.0%；`v3-memory-max.md:90` 固件体 125,832 B 与当前 EAGLE 95,292 B 口径不同，需标目标构建。
- 主文 §5.2/§5.3 的 384 B/条、48 B/条、200 B/条及 MemAvailable 目标缺逐行证据标签；仅局部写“估算”，建议统一补【强推算】/【待实测】。
- 主文使用 DP、S0/S1/S2、WQ、B0m/B0c/B0p、D0–D9 等缩写，首次出现未展开；B0c/B0p 与 D0–D9 仅在子报告定义，建议加缩写/索引表。

## 已验算清单

- no-map：`2+10+0.0625+32+16+44+64+0.02734+2+12=182.08984≈182.09 MiB`；`2048−182.09=1865.91`；`1865.91−52=1813.91`，主文标注【强推算】并以待实测 X 定案。
- A/B/C 合计：在 page cache=1,092/736.75/439.68、MemFree=46.60/40/24 下三档均严格 2,048.00；MemFree 门禁 54.42/54.42/40 来自 3%×1,813.91。
- 97%：按表值 `(1813.91−MemFree)/1813.91` 为 A 97.43%、B 97.79%、C 98.68%，均≥97%；A 用 54.42 上限时恰为 97.00%。该式把可回收 page cache 计入“已用”，只可作物理占用率，未作为有效工作集门禁。
- 300 MiB：`50+44+25+32+8+8+8+16+109=300`，`191+109=300`；属增量分配，见 I4。
- 回收上限：`7+4+16=27 MiB`；10→2 为 8，对应激进合计 28；均标明实测后且不入 A/B/C 基线。
- NPU：80 M/6.4 G=1.25%；3 M/6.4 G=0.0469%≈0.047%；H2 `1,194×600k/800M=89.55%`，加 6 cycles 为 90.0%。
- 1e5× 只对 `c_dp`（c_base≥5,000、c_dp≤0.05）；B0 c_total：`0.05+6.25/5M=1.30`、`0.05+6.25/14.881M≈0.47`，与 H_total=6.25 M 一致；冲突只在旧 F≤34 门槛。
- CPU：`0.008/0.40/1.60 CPU-s/s` 即 4 核的 0.2%/10%/40%，对应 idle 99.8%/90%/60%；clean 高 idle 与提高利用率不矛盾，100% busy 判失败正确。
- 表项：conntrack 400k×384 B=146.48、512k=187.50；nft 2M/4M/6M=108/200/300；流表 256k/512k/1M=48.83/97.66/190.73。
- EAGLE：`__image_end=0x8401743c`、`__stack7=0x84037440`（8×16 KiB），距 0x84040000 余 35,776 B；当前 `link.ld:122-123` 仍只断到 0x84180000，需加新断言。
- 源码/配置：ClankerNPU 的 AI 符号 0 命中；MIB30 未定义；PSI、CPU_IDLE、ZRAM、ZSWAP 均未编译；conntrack 默认 65,536；无 `dma-ranges` 且启动代码给出单 ZONE_DMA 逻辑。

## 尚未确认项

1. `MemTotal` 实测值、vmemmap/swiotlb/Image/页表实际扣减；1,813.91 及 52 MiB 仍是强推算。
2. page cache 真实工作集、可读语料清单与来源；按当前 439 MiB UBI 与无 USB 现状，B10 目标需重定后才可验收。
3. H2/H5 占用、H1/H2 采样摊薄、H3 批处理收益、DP_Arena 可读写与缓存一致性、MIB30 语义、3 MiB/MIB10、npu_dma/qdma 用量，均待 HIL。
4. 运行时 `/proc/zoneinfo` 的单 ZONE_DMA 现场结果；当前为内核代码/配置推断。
5. 已构建 rootfs 的整镜像 AI 扫描；当前只核对源码、包与配置。
6. stock 固件的 MIB10 数据段契约与 SOE IPsec 分支归属；当前本地树无对应实现可供验收。
