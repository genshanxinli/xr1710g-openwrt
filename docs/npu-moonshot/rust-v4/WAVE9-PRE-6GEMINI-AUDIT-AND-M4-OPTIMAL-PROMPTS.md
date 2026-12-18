# XR1710G Wave 9-Pre（M4 终极演进前置）六路全量逐字审查与更优方案深度调研派发包

> **审查基线（2026-12-18，Wave 8-A/B/C 全量合拢且 RAM-only 真机验证 PASS 后）**：
> - **双被审主仓（全量只读覆盖，双仓均严禁任何写入或 `git` 写操作！）**：
>   1. NPU / Moonshot 主仓：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，commit **`0c8efea8be`**，已合入 Wave 8 全量改动：M1 Wi-Fi RX→`TDMA_TX_RING0`→PPE、ABI v2、54 MiB DTS 内存回收、SWIOTLB 2 MiB、4×A53 1.35 GHz、统一 IRQ/RPS、双 PPE、32 通道 QDMA HTB/ETS、懒 LRO、SOE IPsec `993-01..28`、SNFI 100 MHz `994-01`、AF_XDP `995-01`、FlowSense v2、方案 2 三频 5G+6G PCIe0 重映射、`dts-03` 禁用 EIP-93）
>   2. OpenWrt 兄仓：`/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g`，commit **`127888aa29`**，Wave 8 前基线，含完整 `target/linux/airoha/`、`package/boot/uboot-airoha/`、`package/network/`、`package/kernel/`、`feeds/{packages,luci,routing}/`、已编译 `.dtb` 与独立 `.config`）
> - **待挑刺、待挑战、待超越的现行 M4 初稿与基线文档（只读）**：
>   - [WAVE9-6GEMINI-M4-PROMPTS.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md)（现行 M4 终极演进 v1 草案：双核无锁 TX `Hart 2 + Hart 5` + 静态 `4096/4096` Token 切分 + Data SRAM 16 KiB `.sram_hot` + 内核 `992-59` debugfs `qos_reweight` + `xr-box` 消费 FlowSense v2 NDJSON 的纯 Rust Micro-ML AI QoS）
>   - [WAVE8-MERGE-AND-HIL-REPORT.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE8-MERGE-AND-HIL-REPORT.md)
>   - [FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md)
> - **在线 XR1710G 真机（允许严格串行化只读实测）**：
>   - 当前正以 **RAM-only** 运行 Wave 8-C 方案 2 镜像（Linux `7.4-rc4`，`MemTotal=1,909,368 kB`，`abi=v2`，三频 AP 均已拉起；Flash 100% 未动）。
>   - SSH：`root@192.168.1.1`（免密，因 RAM-only 每次重启重建 host key，须加 `-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null`）；串口：`/dev/ttyUSB0`（`115200 8N1`）。
>
> **本次 Wave 9-Pre 的双核使命**：
> 1. **全量逐字复查双仓 + 真机实测**：Wave 8 合入 137 个文件（+22,690/-876 行）之后，双仓里是否**仍然残留或新引入**了硬件资源浪费、错配、假卸载、锁/中断/DMA 瓶颈、双仓漂移、隐性 Bug 或回归风险？
> 2. **把现行 M4 终极演进草案（`WAVE9-6GEMINI-M4-PROMPTS.md`）按在地上严刑拷打**：绝不盲目照单全收！逐项调研是否存在**更强（更高吞吐/更低时延）、更好（更低内存/更稳健/零抖动）、更优雅（更简洁/零文本胶水/零锁弹性/更贴合硅片本质）**的替代方案，拿出代码/寄存器/反汇编/真机硬证据，经独立 DSH Subagent 证伪核验后，再由主协调器修订 M4 终极蓝图并派发施工！

---

## 0. Wave 9-Pre 六路并发安全与只读铁律（必守，违者整路作废）

1. **双仓绝对只读，严禁写补丁或碰 `git` 写操作**：
   - `/home/lishujun/projects/xr1710g-npu-moonshot` 与 `/home/lishujun/projects/xr1710g-openwrt` **全程严格只读**！
   - 严禁修改双仓任何源码、配置、补丁、脚本或文档；严禁对双仓执行 `git add / commit / checkout / reset / merge / switch / apply / push`（查看历史/差异/分支仅限 `git log / show / diff / ls-tree`）。
   - 审阅 `dl/mt76-*.tar.zst` 时仅允许管道只读（`tar -xf ... -O ...`）或解包至本路隔离目录 `tmp/` 并在结束前删除，绝不污染双仓。
   - **每路唯一允许写入的目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent{1..6}-<slug>/`（最终产物：`AUDIT-REPORT.md`、可选原始真机日志 `live-probe.log`）。

2. **6 路并发访问 XR1710G 真机防撞车铁律（SSH + 串口 `/dev/ttyUSB0` 全局单航道互斥锁）**：
   - **唯一全局互斥锁**：`/tmp/xr1710g-live-probe.lock`！6 路中**任何一次**连接真机（无论 SSH `192.168.1.1` 还是串口 `/dev/ttyUSB0`），**必须**通过 `flock -w 120 /tmp/xr1710g-live-probe.lock` 串行化执行！
   - **通道优先级（严防串口被 6 路同时打开撕裂数据）**：
     - **首选 SSH 批量只读采样**：将本路要查的全部只读命令打包成 **1~2 次**远程命令，在 `flock` 锁内一次性跑完并落盘到本路 `live-probe.log`，**单次持锁严格 `<= 15 秒`**，绝不持锁思考、绝不循环轮询或跑持续 `top`/`vmstat`！
       ```bash
       flock -w 120 /tmp/xr1710g-live-probe.lock \
         ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
         root@192.168.1.1 '<本路全部只读查询一次性打包>' \
         > work-parallel/wave9-pre-audit-agentN-<slug>/live-probe.log
       ```
     - **串口 `/dev/ttyUSB0` 仅作为兜底通道**：仅当 SSH 不可达或确需读取串口控制台/内核日志时，才允许在**同一把 `/tmp/xr1710g-live-probe.lock` 锁内**运行一个**超时 `<= 10 秒` 的一次性非交互 Python 短脚本**（打开 `115200 8N1`、发只读命令、读缓冲、**立刻 `close()` 释放 fd**）。
     - **串口绝对禁令**：严禁启动 `screen` / `minicom` / `picocom` / `tio` / `cat /dev/ttyUSB0` 或任何常驻/后台占用串口的进程；严禁无锁读写 `/dev/ttyUSB0`！
   - **真机绝对只读红线**：
     - 严禁写 Flash（`mtd` / `sysupgrade` / `ubiformat` / `dd`）、严禁 `reboot` / `poweroff` / `uci set|commit` / `reload` NPU / `insmod|rmmod` / `nft add|delete` / `tc qdisc|filter add|replace` / `ethtool -K` / `sysctl -w` / `ip link|route|xfrm set|add` / `xr-box ctl mib|aqm|aot set`；
     - 严禁向 `mt76` `regval` / `sys_recovery` / `fault_inject` / `radar_trigger` / `reload` 写入任何值；若需通过 `mt76` `regidx`→`regval` 两步只读寄存器，必须在**同一把 `flock` 锁 + 同一次 SSH 会话**内连续完成且**绝不写 `regval`**；
     - 严禁 `devmem` 写寄存器，严禁读取有副作用/总线异常风险的寄存器（`0x1FB5_0FE0` FIFO 弹出寄存器、`HSDMA`/`GDMA`、已被 `dts-03` 禁用复位的 `crypto@1fb70000` EIP-93、未上电外设）；
     - **严禁触碰** `EN7581_USB_HOST_P1_U3_PHY_RST`（HL-07）、宿主机 `wlan0`（`192.168.31.31` 默认路由）、`enp44s0`（`192.168.1.254`）及宿主机 `ufw`！

3. **DSH Subagent 强制独立证伪（宁缺毋滥，彻底剔除脑补与幻想）**：
   - 每路初稿完成后，**必须**调用独立 `dsh-subagent`（`reasoningEffort: "max"`，遵循默认 backend/model）逐条核查：① 每一条资源浪费/错配/Bug 是否真有精确 `file:line` / 寄存器 / 实机证据；② 每一条“更强更好更优雅的 M4 替代方案”是否在 AN7581 / MT7996E / Linux 7.4 / RV32IMC 硅片和内核约束下**真正可落地、无隐藏坑**，剔除全部误报与不可行臆想后再定稿写入 `AUDIT-REPORT.md`。

4. **统一报告结构（每路 `AUDIT-REPORT.md` 必须包含两部分）**：
   - **Part A · Wave 8 合拢后双仓全量逐字复查（剩余/新引入资源浪费、错配、缺陷与双仓漂移）**：每条必须含 6 要素（`P0/P1/P2` 严重度、精确 `file:line`/寄存器/实机证据、量化浪费或影响、硅片硬件可行性论证、修复方案与降级预案、建议归属阶段）。
   - **Part B · 现行 M4 草案（`WAVE9-6GEMINI-M4-PROMPTS.md`）深度挑刺与「更强·更好·更优雅」方案对比**：必须给出**逐项正面对决表**（现行 M4 草案 vs 提议更优方案：吞吐/时延收益、SRAM/DRAM/I-Cache/CPU 开销、代码复杂度与可维护性、并发/锁/边界风险、硅片确定性与回退路径）及**推荐采纳裁决**。
   - **Part C · DSH Subagent 独立证伪与修正记录**（列出核实通过项、修正项、剔除误报项）。

---

## Prompt 1 · Wave 9-Pre Auditor 1（双仓全量审查 + 主视角：NPU 8 核全域算力拓扑 & 挑战 M4 双核无锁 Wi-Fi TX `Hart 2 + Hart 5` 方案）

```text
你是 XR1710G Wave 9-Pre Auditor 1（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：AN7581 NPU 8× 800 MHz RV32IMC 全域算力调度、双核无锁 Wi-Fi TX、Token 池弹性无锁架构、Hart 1/2/3/4/5/6/7 真实瓶颈与 eMLSR 跨核移交）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0` @ `0c8efea8be`，Wave 8 全量合拢版）
  2. `/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g` @ `127888aa29`，Wave 8 前基线，核查其 `package/firmware/zeroos-npu-firmware/`、`target/linux/airoha/dts/`、`.config` 与主仓 NPU 侧差异）
- **必读重点（全部只读）**：
  - `docs/npu-moonshot/rust-v4/{WAVE9-6GEMINI-M4-PROMPTS.md, WAVE8-MERGE-AND-HIL-REPORT.md, FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md}`
  - `zeroos-npu-rs/crates/{npu-firmware, npu-eagle-wifi, npu-wifi-init, npu-wifi-hooks, npu-qos-aqm, npu-runtime, npu-mbox-sram, npu-ppe-bridge, npu-supervisor, npu-tunnel-acl}` 逐字审阅
  - 闭源参考固件（只读静态分析）：`package/firmware/linux-firmware/files/airoha/en7581_MT7996_npu_rv32.bin` + `tools/npu-re/`
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent1-npu-8hart-tx-topology/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 任何访问真机（SSH `192.168.1.1` 或串口 `/dev/ttyUSB0`）**必须**共用全局互斥锁 `/tmp/xr1710g-live-probe.lock`，单次持锁 **`<= 15 秒`**，把全部查询拼成 1~2 次打包采完立刻放锁：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'cat /sys/kernel/debug/airoha_npu/ndbg; cat /sys/kernel/debug/airoha_npu/stats; cat /sys/kernel/debug/airoha_npu/telemetry; cat /sys/kernel/debug/airoha_npu/emlsr; cat /sys/kernel/debug/airoha_npu/hist; xr-box ctl status 2>/dev/null || true' \
      > work-parallel/wave9-pre-audit-agent1-npu-8hart-tx-topology/live-probe.log
    ```
  - **串口兜底禁令**：首选 SSH；仅 SSH 不通时方可在同一把 `flock` 锁内用 `<= 10s` 非交互一次性脚本读写 `/dev/ttyUSB0` 并立即关闭 fd；严禁 `screen`/`minicom`/`picocom`/`cat /dev/ttyUSB0`！
  - **绝对只读红线**：严禁写 Flash / `reload` / `fault_inject` / `reboot` / `uci` / `xr-box ctl * set` / 读 `0x1FB5_0FE0` 或已禁用的 `crypto@1fb70000` / 动宿主机 `wlan0`、`enp44s0`、`ufw`！

### 2. Part A：Wave 8 合拢后双仓逐字复查（NPU 算力与数据面错配/隐藏缺陷）
1. **Wave 8 合拢改动逐字扫雷**：逐行复审 `git show 0c8efea8be -- zeroos-npu-rs/`（特别是 M1 `hart1_erxd.rs` → `TDMA_TX_RING0`、Plan 2 `hart2_etxf.rs`/`hart3_ec3l.rs`/`sram_layout.rs`/`handlers_set.rs`、`StaQEngine` 800 MHz 与 `STA_Q_TOKENS=8192` 收缩、ABI v2 `MIB30`/`MIB13`）：
   - 是否存在新的跨核数据竞争、缓存一致性漏洞、Token/BufId 泄漏边界、L1 SER 复位残留、静默丢包、空转带宽浪费，或 `nputx0`/`nputx1` 双模式逻辑分叉？
2. **AN7581 8 核真实满载瓶颈剖析**：
   - 在 **Plan 2（6G 320 MHz + 5G 160 MHz 双向满打）+ M1（Wi-Fi 上行直通 PPE）** 场景下，估算并对比 Hart 1 (`ERXD`)、Hart 2 (`ETXF`)、Hart 3 (`EC3L`: TXFREE 双频回收 + `PPE_WIFI_BUF` 回收 + Host 队列)、Hart 4 (`ERFL`)、Hart 5/6/7 的每帧周期与饱和 Mpps：
   - **关键追问**：把 TX 拆成 `Hart 2 + Hart 5` 后，下一个最先打爆的真瓶颈是不是 **Hart 3 (`EC3L`)** 或 **Hart 1 (`ERXD`)**？能否实证量化？
3. **双仓差异与泛化扫雷**：顺带检查 `xr1710g-openwrt` 与 `xr1710g-npu-moonshot` 在 NPU 固件打包/DTS/配置上的全部错配，以及全栈其他可见资源浪费。

### 3. Part B：深度挑战现行 M4 草案（`WAVE9-6GEMINI-M4-PROMPTS.md` Agent 1 / 契约 A）并设计更强更优雅方案
请逐条挑战并给出量化对比与推荐方案：
1. **挑战「静态 `4096 / 4096` Token 切分」**：
   - 缺点暴露：当单一 6G 320 MHz 终端跑 5+ Gbps 突发（而 5G 空闲）时，静态切分强行浪费 4,096 个 5G Token，把单频突发上限腰斩！
   - **调研更强方案**：能否设计 **「零锁弹性水位再平衡 SPSC Token 池」**（例如：Hart 3 作为**唯一全局 Token 回收者/再分配者**，按 Pool 0 / Pool 1 实时可用水位动态将刚回收的 Token 优先归还给缺口频段，或采用每核私有缓存 + Hart 3 无锁 SPSC 批量注水，使单频峰值可弹性吃到 **7,000+ Token**，双频满载自动均衡，同时保持 **0 `HW_MUTEX`、0 扩展 Buffer SRAM**）？论证其正确性、回退/重排序/Quiesce/L1 SER 语义！
2. **挑战「Hart 6 / Hart 7 继续近乎闲置（仅迁 FastTable 到 Hart 7）」**：
   - 严守硅片铁律：`HW_MUTEX` 按 `hart % 4` 映射 bank（`4%4=0, 5%4=1, 6%4=2, 7%4=3`），因此 **Hart 7 绝不碰与 Hart 3 共享锁的 Wi-Fi TX**；但 **Hart 6（`6 % 4 == 2`，与 Hart 2 同 bank）与 Hart 7 如果完全不碰 `HW_MUTEX`（纯无锁 SPSC）呢？！**
   - 调研：能否安全盘活 **Hart 6**（例如：接管 `EC3L` 中独立的 `PPE_WIFI_BUF` 回收 / 异步 Host-Staged TX 预取 / `StaQ` + `TLM` 周期统计与拥塞计算 / RRO 独立频段分担）从而把 8 核利用率从 5/8 推向 **6–7/8**，且 100% 避免 `HW_MUTEX` bank 冲突与伪共享？或者证明哪些拆分反而增加总线开销、不值得做！
3. **挑战「`CrossBandTxQueue` 32 槽 eMLSR 跨核移交」与「`H3_HOST_IN_RESERVE_PER_BAND=64`」**：
   - 在 64 帧 A-MPDU 突发 + eMLSR 频段切换下，32 槽是否会溢出/乱序/丢帧？是否有更优雅的零溢出设计（如扩大槽位放 Data SRAM / 仅在 TX 入口按目标 band 分流 / BA 窗口边界切换）？
   - `drain_host_in_band` 非 host-SW 路径是否真有必要保留 64×2=128 个静态保留 Token，还是有更简洁的统一通道？
4. **挑战「`EtxfState` 批处理与 DMA 通道分配」**：
   - 核对 AN7581 `DMA_COPY` 物理通道总数与各 Hart 独占映射（Hart 1/2/3/4/5 各自用哪条 DMA 通道，是否存在暗中抢同一个通道或寄存器 bank 的风险？），以及 `poll_band_batch` 批量提交 PCIe doorbell（coalesced CIDX kick）与 `delay_cycles` 动态退避的最优方案。

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条证伪 Part A 与 Part B（特别是弹性 Token SPSC 并发证明、DMA 通道物理编号、HW_MUTEX bank 映射、Wave 8 代码行号），剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent1-npu-8hart-tx-topology/AUDIT-REPORT.md`（必须包含 Part A 6要素详表、Part B 现行草案 vs 更优方案对决表、Part C DSH 证伪记录）。
```

---

## Prompt 2 · Wave 9-Pre Auditor 2（双仓全量审查 + 主视角：32 KiB Data SRAM / 480 KiB Buffer SRAM / L1 I-Cache 与 D-Cache / 极致 RV32IMC 汇编微架构）

```text
你是 XR1710G Wave 9-Pre Auditor 2（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：AN7581 NPU 32 KiB Data SRAM、480 KiB Buffer SRAM、每核私有 L1 I-Cache / D-Cache、Uncached `0x44xx` 访问代价、以及针对核心数据面热环路的极致 RV32IMC 手写汇编微架构优化）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `0c8efea8be`）
  2. `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，核查已打包/配置与闭源固件 `en7581_MT7996_npu_rv32.bin` / `npu_data.bin`）
- **必读与反汇编分析重点（全部只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（重点 Agent 2 与 `check_npu_gates.py` 指标）
  - `zeroos-npu-rs/crates/npu-firmware/link.ld`、`zeroos-npu-rs/crates/npu-firmware/src/main.rs`
  - `zeroos-npu-rs/crates/{npu-hal, npu-sram, npu-eagle-wifi, npu-qos-aqm, npu-wifi-init/src/sram_layout.rs}`
  - **必须直接反汇编/剖析现网已编出的 ELF（只读命令）**：
    - `zeroos-npu-rs/dist/nputx1/npu-firmware.elf` 与 `zeroos-npu-rs/dist/nputx0/npu-firmware.elf`（用 `llvm-objdump` / `rust-objdump` / `llvm-nm` / `llvm-readelf` 逐函数统计指令数、栈帧、spills、分支、16-bit RV32C 压缩指令占比、单核私有调用图闭包大小！）
    - 闭源参考固件 `package/firmware/linux-firmware/files/airoha/en7581_MT7996_npu_rv32.bin`（对比闭源固件的热路径代码密度、SRAM 布局与寄存器用法）
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent2-sram-icache-rv32asm/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 所有真机访问共用 `/tmp/xr1710g-live-probe.lock`，首选 SSH 打包一次性采完，单次持锁 **`<= 15 秒`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'cat /sys/kernel/debug/airoha_npu/hist; cat /sys/kernel/debug/airoha_npu/ndbg; cat /sys/kernel/debug/airoha_npu/telemetry; xr-box ctl info 2>/dev/null || true' \
      > work-parallel/wave9-pre-audit-agent2-sram-icache-rv32asm/live-probe.log
    ```
  - 仅 SSH 不通时方可在同一 `flock` 锁内用 `<= 10s` 非交互短脚本访问 `/dev/ttyUSB0` 并立即关 fd；严禁 `screen`/`minicom`/`cat /dev/ttyUSB0`、严禁任何写操作、严禁碰宿主机网络与 Flash！

### 2. Part A：Wave 8 合拢后双仓逐字复查（SRAM / Cache / 代码生成浪费与隐患）
1. **32 KiB Data SRAM（`0x3E90_0000..0x3E90_8000`）逐字节利用率盘点**：
   - 现状：`link.ld` 中 `.data` (104 B) + `.bss` (116 B) = **220 B**；而 `.op_scratch` (`0x3E90_4000..0x3E90_6000`, **8 KiB**) + `.sram_guard1` (`0x3E90_6000..0x3E90_6800`, **2 KiB**) 合计 **10 KiB 宝贵的 1-cycle Data SRAM** 仍被已无数据面价值的 OPA2 沙箱占死！
   - 核查：`.ndbg_win` (4 KiB) 与 `.sram_priv` (2 KiB) 是否也存在大面积空白？是否可安全收回 `.op_scratch`（或移入 DRAM）使 1-cycle Data SRAM 可用热区从 16 KiB 扩至 **24~26 KiB**？必须核查主机驱动 `airoha-npu-ctl-rust` 与 `npu-supervisor` 是否硬编码了 `0x3E90_4000..0x3E90_8000` 偏移！
2. **480 KiB Buffer SRAM（`sram_layout.rs`）逐块复查**：
   - Wave 8-C 回收了 `22,016 B` Buffer SRAM；逐块复查所有 block（type 0..N）：还有哪些 block 过大、未用、或仍按旧架构分配？这些 0-wait/低延迟 Buffer SRAM 除了给 TX/RX 环外，能否承载更热的索引表或描述符缓存？
3. **热路径中残留的 80-cycle Uncached DRAM（`0x44xx`）与 D-Cache 伪共享排查**：
   - 逐字扫描 `hart1_erxd.rs`、`hart2_etxf.rs`、`hart3_ec3l.rs`、`hart4_erfl.rs`、`sta_q.rs`、`emlsr.rs`、`main.rs`：列出**每一处**每帧必访问的 `0x44xx` uncached 地址或跨核共享同一 64B Cache Line 的热字段（伪共享），估算每帧浪费的周期数！
4. **双仓与编译选项审查**：核查 `zeroos-npu-rs/.cargo/config.toml`、`Cargo.toml`（`opt-level`, `lto`, `codegen-units`, `target-cpu`/`target-feature`、`panic=abort`）以及 `xr1710g-openwrt` 构建参数，是否漏掉了 RV32IMC 关键编译优化？

### 3. Part B：深度挑战现行 M4 草案（`WAVE9-6GEMINI-M4-PROMPTS.md` Agent 2）并设计更强更优雅方案
1. **挑战「仅把 `HotEagleWifiHooks` 挪入 `.sram_hot`」**：
   - 评估把以下对象按优先级放入 1-cycle Data SRAM（带严格 64B cache-line 隔离或单核独占）的收益与可行性：
     a) `HotEagleWifiHooks`（`erxd`, `etxf0`, `etxf1`, `ec3l`, `erfl`, `CrossBandTxQueue`）
     b) **热路径 per-hart 小栈（例如 Hart 1/2/3/4/5 各 1 KiB~2 KiB 栈放 Data SRAM，替代当前 DRAM 里 8×16 KiB 栈）**：到底能省多少 D-Cache 行驱逐？有没有栈溢出风险或 `link.ld` / `check_npu_gates.py` 制约？
     c) **`StaQEngine` 热计数表 / `eMLSR` WCID 映射表 / TX-RX 环阴影指针缓存**
2. **挑战「只看 5 核并集 `hot cg <= 14,500 B`」→ 提出更科学的「单核私有 L1 I-Cache 工作集 + 物理按核分节排布（`.text.hot.h1..h5`）」**：
   - 通过反汇编 `dist/nputx1/npu-firmware.elf`，精确测算 **Hart 1 (`ERXD`)、Hart 2 (`ETXF`)、Hart 3 (`EC3L`)、Hart 4 (`ERFL`) 各自的独立传递热调用图字节数**！
   - 论证：AN7581 每颗 RV32IMC 核拥有独立 L1 I-Cache（核实具体容量/行长/路数），把 5 个核的热函数按核分段连续布局（`.text.hot.h1`..`.text.hot.h5` + `.text.hot.shared`），相比混排在同一个 `.text.hot` 里能消除多少 I-Cache 冲突失效？哪些函数拆出冷路径后，**每个核独立热闭包的真实体积**能压到多少字节（是否每核都能完全常驻 L1 I-Cache 零 miss）？
3. **挑战「纯 Rust 压缩 vs 关键内环手写极致 RV32IMC 汇编（`core::arch::asm!`）」**：
   - 逐行检查 `dist/nputx1/npu-firmware.elf` 中排名前 6 的热点函数汇编（如 `StaQEngine::check_enqueue_active` 1,044 B、`dispatch_tdma_frame` 814 B、`process_rro_v3_elem` 742 B、`stage_host_in_payload` 712 B、`poll_hart2_etxf_disjoint` 694 B、`v3_rxd_frame` 612 B、`refill_rx_ring_fill` 522 B）：
   - 精确指出 LLVM 在 RV32IMC 上生成的浪费（多余栈帧保存/恢复、重复地址重算、未用 `c.lw`/`c.sw` 压缩指令、冷分支污染直落路径、32B 描述符逐字段 load/store 而非紧凑展开流水线）。
   - 给出**精确到指令与周期数**的评估：哪些热点用纯 Rust 结构重构就能做到与手写汇编持平（零 `unsafe` 代价），哪些 3~5 个最核心微内核（如 32B 描述符搬移/打包、位域装配、批量 MMIO 读写、`StaQ` 热更新）改用**受控手写 RV32IMC 汇编（位于 `npu-hal` 唯一允许 `unsafe` 边界内，绝不破坏 14/14 `#![forbid(unsafe_code)]` 与门禁诚实性！）**能带来实打实的 **20%~50% 周期与代码体积双收益**！

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实反汇编数据、单核调用图统计、SRAM 地址约束及汇编收益估算，剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent2-sram-icache-rv32asm/AUDIT-REPORT.md`（包含 Part A 6要素详表、Part B 现行草案 vs 更优方案对决表与 ELF 反汇编热图、Part C DSH 证伪记录）。
```

---

## Prompt 3 · Wave 9-Pre Auditor 3（双仓全量审查 + 主视角：MT7996E 三频无线 / PCIe0 & PCIe2 / Wave 8 方案 2 实机深审与 RX·RRO·A-MSDU·MLO 遗留瓶颈）

```text
你是 XR1710G Wave 9-Pre Auditor 3（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：MT7996E BE19000 三频无线、PCIe0 Gen3×2 vs PCIe2 Gen2×1、Wave 8-C 方案 2 真实 STA 高负载盲区、RX / RRO v3 / MSDU PG / TXFREE 方向残留错配、以及无线侧更强更优雅优化）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `0c8efea8be`，含 `package/kernel/mt76/patches/0001..0044`、`zeroos-npu-rs/`、`target/linux/airoha/base-files/`）
  2. `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含完整 `package/network/config/wifi-scripts/`、`package/network/services/hostapd/`、`package/kernel/mt76/`、`target/linux/airoha/{base-files, feed-patches, dts}/`、已编译 `.dtb` 与独立 `.config`）
- **必读重点（全部只读）**：
  - `dl/mt76-*.tar.zst`（用 `tar -xf ... -O` 管道或隔离目录 `tmp/` 只读查看 `mt7996/{npu.c, dma.c, init.c, main.c, mac.c, mcu.c, regs.h, mt7996.h}` 及顶层 `npu.c, dma.c, mac80211.c, mt76.h`，结束前清理 `tmp/`）
  - `package/kernel/mt76/patches/`（重点逐字审查 Wave 8 新增的 `0042`, `0043`, `0044` 以及 `0024`, `0031`, `0033`, `0035`, `0037`, `0038`, `0039`, `0040`, `0041`）
  - `docs/npu-moonshot/rust-v4/{WAVE8-MERGE-AND-HIL-REPORT.md, WAVE9-6GEMINI-M4-PROMPTS.md, FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md}`
  - `zeroos-npu-rs/crates/{npu-eagle-wifi, npu-wifi-init}` 中所有与 `band` / `ring` / `rro` / `txfree` / `wcid` 相关的代码
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent3-mt7996-pcie-plan2-rx/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 所有真机访问共用 `/tmp/xr1710g-live-probe.lock`，首选 SSH 打包一次性采完，单次持锁 **`<= 15 秒`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'cat /sys/kernel/debug/ieee80211/phy0/mt76/hw-queues; echo ===RX===; cat /sys/kernel/debug/ieee80211/phy0/mt76/rx-queues; echo ===XMIT===; cat /sys/kernel/debug/ieee80211/phy0/mt76/xmit-queues; echo ===TOK===; cat /sys/kernel/debug/ieee80211/phy0/mt76/token_info; echo ===TX===; cat /sys/kernel/debug/ieee80211/phy0/mt76/tx_stats; echo ===VOW===; cat /sys/kernel/debug/ieee80211/phy0/mt76/vow_atf; echo ===IW===; iw dev; echo ===PCI===; for d in /sys/bus/pci/devices/*; do echo "$d $(cat $d/current_link_speed 2>/dev/null) x$(cat $d/current_link_width 2>/dev/null) max=$(cat $d/max_link_speed 2>/dev/null)x$(cat $d/max_link_width 2>/dev/null)"; done; echo ===PARAM===; grep . /sys/module/mt7996e/parameters/* 2>/dev/null || true' \
      > work-parallel/wave9-pre-audit-agent3-mt7996-pcie-plan2-rx/live-probe.log
    ```
  - 若需读 `mt76` 寄存器（`regidx`→`regval`），必须在**同一把 `flock` 锁 + 同一次 SSH 调用**内完成且**绝不写 `regval`**；仅 SSH 不通时方可在同一 `flock` 锁内 `<= 10s` 短时操作 `/dev/ttyUSB0` 并立即关 fd；严禁 `screen`/`minicom`/`cat`、严禁任何写操作！

### 2. Part A：Wave 8 方案 2 与无线/PCIe 全量逐字复查（挖出 TX 之外的隐藏错配与真 STA 隐患）
1. **【头号必查】RX 方向（RRO v3 / MSDU PG / Ind Cmd / `npu_rx0` & `npu_rx1`）是否仍是暗藏瓶颈？**：
   - Wave 8-C 方案 2 解决了下行 TX（6G→Ring 18, 5G→Ring 19 全跑 PCIe0 Gen3×2）。请逐寄存器核对**上行 RX 方向**：
     - `MT_RXQ_RRO_BAND0`、`MT_RXQ_RRO_BAND2`、`MT_RXQ_MSDU_PAGE_BAND0/1/2`（注意它们的深度比例与 PCIe0 vs PCIe2 归属！）、`MT_RXQ_RRO_IND`、`MT_RXQ_TXFREE_BAND0/2`、`npu_rx0/npu_rx1`（当前深度 512！）：
     - 5G 160 MHz + 6G 320 MHz 上行满打时，RX 数据帧和 MSDU Page 到底走 PCIe0 Gen3×2 还是被挤在 PCIe2 Gen2×1（~3.3 Gbps）？512 深度够不够？2.4G 的 MSDU Page 环是不是又在白白占着大缓冲而 5G/6G 吃不饱？
2. **【高危排查】Wave 8-C 方案 2 + M1 (`ERXD → TDMA_TX_RING0 → PPE`) 在真实 STA 关联打流下的隐性 Bug 猎杀**：
   - Wave 8-C 实机测试尚在无 STA 关联状态完成。请逐行核查 `mt76/0043`, `0044`、`mt7996/npu.c`、`mt7996/dma.c`、`mt7996/mac.c` 与 `ZeroOS-NPU-rs` `hart1_erxd.rs` / `hart2_etxf.rs` / `hart3_ec3l.rs`：
     - 当真实 STA 关联到 **2.4G (Band 0 Host DMA)**、**5G (Band 1 NPU TX1/Ring 19)**、**6G (Band 2 NPU TX0/Ring 18)** 以及 **MLO (`5G+6G` 双链)** 时：
     - ① 2.4G 帧的 RX/TX、SW Token 回收、`mt7996_flow_offload_flush`、以及 2.4G 上行 RX 经过 RRO 进入 `ERXD` 时，是否会被 M1 误送进 `TDMA_TX_RING0 → PPE` 产生 `WDMA`/`band_idx`/BSS 错乱？
     - ② 5G 与 6G 的 `npu_qid`（`0` vs `1`）、`band_idx`、`WDMA_BAND`、`WCID` 在 `mt7996_net_fill_forward_path` ↔ PPE FOE ↔ `TDMA RX 0/1` ↔ `Ring 18/19` ↔ `MT_RXQ_TXFREE_BAND0` 全链路上有没有任何一个地方把 `band 0/1/2` 和 `tx0/tx1` 写反或混用？
     - ③ `L1 SER` 恢复、`hostapd` 多 VAP、EAPOL 4 次握手、漫游切换（2.4G↔5G↔6G）、组播/广播帧在方案 2 下是否 100% 闭合？
3. **PCIe 物理层与 `mt76` 隐藏性能损耗排查**：
   - 检查 PCIe0/PCIe2 的 `MPS (MaxPayload)`、`MRRS (MaxReadReq)`、`ASPM (L0s/L1)`、`LTR`、PCIe Inbound/Outbound 窗口；
   - 检查 `mt76/0024`（禁用 NPU SG-TX 强制 `skb_linearize`）、`0031/0035/0037/0040`（`dynamic_mlo_select`, `hw_ps_buffering`, A-MSDU, TWT, `vow_atf`, `napi_threaded`）以及 `xr1710g-openwrt` 的 `wifi-scripts`/`hostapd`（`supplicant.uc`、6GHz PSC、BSS Coloring、HE/EHT MU-MIMO/OFDMA/Spatial Reuse/MLD）有无被埋没的显著性能收益或错配！

### 3. Part B：挑战现行 M4 无线/NPU 联动方案并提出「方案 2+ / M4 无线终极优化」
1. **挑战现行 M4 对 Wi-Fi WMM QoS / `CDM4` 优先级的假设**：
   - `WAVE9-6GEMINI-M4-PROMPTS.md` 契约 B 设想内核 `992-59` 修改 Wi-Fi 流 FOE 的 `l2->etype` `AIROHA_FOE_MAC_WDMA_QOS` 即可实现 Wi-Fi AI QoS 优先级调度。
   - **逐寄存器核验生死链条**：PPE 改了 `AIROHA_FOE_MAC_WDMA_QOS` 后，AN7581 FE→WDMA→TDMA RX→`ZeroOS-NPU-rs` `hart2_etxf.rs`→MT7996E `TXD`（`MT_TXD0_Q_IDX` / `WMM AC` / `TID`）这条链路上，**`WDMA_QOS` 到底有没有真正被 `ZeroOS-NPU-rs` 读出来写进 MT7996E TXD 的 `TID`/`Q_IDX` 从而进入无线空口 `AC_VO / AC_VI / AC_BE / AC_BK` 硬件 EDCA 队列？！** 如果中间断链了，给出打通空口真实硬件 WMM 优先级 + `StaQEngine` 协同的更优雅设计！
2. **评估「方案 2+ 极限扩容」是否比现状更强**：
   - 评估把 TX0/TX1 环深进一步扩至 `2048`（或增大 `npu_rx0/1` 由 `512 → 1024/2048`）、调整 `MSDU_PG` 三频配比、恢复 NPU SG-TX / HW A-MSDU 聚合的可行性与实测收益（结合 Buffer SRAM 与 DDR4 预算）。
3. **评估 `eMLSR` 与 6G/5G MLO 智能调度**：现行 NPU `emlsr.rs` 与 `mt76` `dynamic_mlo_select` 是否存在各自为战、互相打架的问题？给出更优雅的单一权威调度方案。

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪所有发现（尤其方案 2 真实 STA 路径、RX/RRO PCIe 归属、以及 `WDMA_QOS → TXD TID/AC` 链路），剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent3-mt7996-pcie-plan2-rx/AUDIT-REPORT.md`（包含 Part A 6要素详表、Part B 现行草案 vs 更优方案对决表、Part C DSH 证伪记录）。
```

---

## Prompt 4 · Wave 9-Pre Auditor 4（双仓全量审查 + 主视角：FE / PSE / 双 PPE / QDMA 32-ch / SOE / AF_XDP 复查 + 挑战 M4 内核 `992-59` 与硬件 CAKE 方案）

```text
你是 XR1710G Wave 9-Pre Auditor 4（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：Airoha Frame Engine、PSE 16K 页池、双 PPE 16K SRAM FOE、QDMA0/1 32 通道硬件 QoS/WRED、SOE IPsec `993-*`、AF_XDP `995-01`、MT7530/RTL8261BE，以及挑战 M4 内核 `992-59` FOE 原地改权与硬件 CAKE 方案）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `0c8efea8be`，含 Wave 8-B 全部内核补丁与已打补丁的 `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/`）
  2. `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，对比 `target/linux/airoha/patches-7.4/`、`base-files/`、`uboot-airoha/`、`netifd/`、`firewall4/`）
- **必读重点（全部只读）**：
  - `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/drivers/net/ethernet/airoha/{airoha_eth.c, airoha_ppe.c, airoha_ppe_debugfs.c, airoha_eth.h, airoha_regs.h, airoha_npu.c}` 及 SOE 相关文件
  - `target/linux/airoha/patches-7.4/` 重点 Wave 8 合入的 `992-53..58`、`993-01..28`、`994-01`、`995-01` 以及历史 `915-01/02`, `961..964`, `986`, `989`, `992-31`, `992-41..45`
  - `build_dir/.../drivers/net/dsa/mt7530*.c` 与 `drivers/net/phy/realtek/` (`rtl8261be`)
  - `docs/npu-moonshot/rust-v4/{WAVE9-6GEMINI-M4-PROMPTS.md, WAVE8-MERGE-AND-HIL-REPORT.md}`
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent4-fe-ppe-qdma-soe-992-59/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 所有真机访问共用 `/tmp/xr1710g-live-probe.lock`，首选 SSH 打包一次性采完，单次持锁 **`<= 15 秒`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'cat /sys/kernel/debug/ppe/summary; echo ===PSE===; cat /sys/kernel/debug/pse_info; echo ===FE===; cat /sys/kernel/debug/fe/stats; echo ===FE_PARAMS===; grep . /sys/module/airoha_eth/parameters/* 2>/dev/null || true; echo ===ETHTOOL===; for i in wan lan2 lan3 lan4 cpu; do echo "-- $i --"; ethtool -k $i 2>/dev/null | grep -E "offload|gro|lro|gso|tso|esp|vlan|pause"; ethtool -a $i 2>/dev/null || true; done; echo ===TC===; tc qdisc show' \
      > work-parallel/wave9-pre-audit-agent4-fe-ppe-qdma-soe-992-59/live-probe.log
    ```
  - 仅 SSH 不通时方可在同一 `flock` 锁内 `<= 10s` 短时操作 `/dev/ttyUSB0` 并立即关 fd；严禁 `screen`/`minicom`/`cat`、严禁 `tc`/`ethtool`/`ip`/`devmem` 写操作、严禁碰宿主机网络与 Flash！

### 2. Part A：Wave 8-B 合拢后有线/FE/PPE/QDMA/SOE/AF_XDP 全量逐字复查
1. **Wave 8-B + Seam 3 合拢代码逐字扫雷**：
   - 核查 `992-53..57`、`993-01..28`、`995-01` 合拢后的最终 `airoha_eth.c` / `airoha_ppe.c` / `airoha_eth.h`：
     - `gdm4_ppe2`、`gdm4_cdm1_qos`、`qdma_default_wrr8`、`qdma_tx_irq_bank1`、`pse_cdm4_rsv_pages`、`symmetric_dscp` 的默认值与运行时切换逻辑是否存在默认未开启导致能力闲置、或者开启后的并发/流控/锁隐患？
     - Seam 3 手工调和的 `airoha_qdma_lro_en_mask` / `is_lro_qid` / `airoha_qdma_apply_rx_irq_bank_masks` / SOE ring 10 隔离有无边角 Bug（例如开/关 LRO、SOE SA 并发、网卡 `down/up`、热插拔）？
     - `995-01`（AF_XDP 零拷贝）开启 `CONFIG_XDP_SOCKETS=y` 后，在 XSK 未绑定或已绑定时对 PPE 卸载、LRO、DSA、`skb` 路径有无额外开销或竞态？
2. **PSE 16,384 页 / 双 PPE / QDMA0-1 32 通道剩余资源浪费排查**：
   - 核查 `airoha_fe_pse_ports_init` 中是否仍在给 XR1710G 物理不存在的 `GDM3`/`CDM3` 预留 PSE 页？`GDM2 (10G WAN)`、`GDM4 (10G LAN2)`、`CDM4 (5G+6G Wi-Fi)`、`GDM1 (2×2.5G)` 的 IQ/OQ 预留与流控水线在 10G+Wi-Fi 7 突发下是否仍有浪费或瓶颈？
   - 核查双 PPE (`PPE0`/`PPE1`) 在当前默认配置下的实际负载分布（是否 `lan2` 默认仍在 PPE0 而未切 PPE1？Wi-Fi/LAN/WAN 如何配平 16K×2 或 16K 共享 SRAM FOE？）；核查 `qdma0-buf` (32 MiB) vs `qdma1-buf` (16 MiB) 内存与环深配比、MT7530 内部交换机 & RTL8261BE PHY（EEE/flow-control/SerDes/MTU/IGMP/VLAN offload）是否还有未压榨的潜力或错配。
3. **SOE IPsec (`993-01..28`) 深度审计**：
   - 核查 SOE 驱动当前的限制（IPoE vs PPPoE、IPv4 vs IPv6 外层、tunnel vs transport、`xfrmi`/mark、并发 SA 数量、与双 PPE/M1 Wi-Fi RX→PPE 的联动）：哪些是硅片硬限，哪些在 M4 可以用极小补丁解锁（尤其是为加密出国隧道/WireGuard-over-IPsec/IPsec 分流服务）？

### 3. Part B：深度挑战现行 M4 草案（`WAVE9-6GEMINI-M4-PROMPTS.md` Agent 3 / 契约 B：`992-59` FOE 原地改权）并设计更强更优雅方案
1. **【生死硅片核查】AN7581 PPE SRAM FOE 原地修改的硬件一致性与真实线缆语义**：
   - 逐行对照 `airoha_ppe.c` 与 `airoha_regs.h` 回答三个核心硬问题：
     a) 对一条已 `AIROHA_FOE_STATE_BIND` 的 FOE 表项直接原地改写 `qdata` / `ib2` / `l2->etype` 时，AN7581 PPE 硬件是否有内部 FOE Cache？是否必须写 `REG_PPE_CACHE_CTL` 刷新缓存，或先 `UNBIND → dma_wmb → 改字段 → BIND` 才能避免 10G 线速读到撕裂表项？
     b) `AIROHA_FOE_IB2_DSCP`（`ib2` bits 31:24）在 AN7581 硬件上到底控制什么？仅改 `ib2` 的 `DSCP` 字段会不会真的改写线缆上的 IP TOS/DSCP 字节，还是必须同步置位 `AIROHA_FOE_IB2_DSCP` 使能标志（核查实际寄存器定义）？改 `qdata` 的 `AIROHA_FOE_CHANNEL` / `AIROHA_FOE_QID` 是否立即在下一帧生效？
     c) 当 `CONFIG_NET_AIROHA_FLOW_STATS=n`（当前默认，保留 16,384 SRAM FOE）时，M4 还能通过什么零损方式感知已绑定大象流的字节/包增长（例如 PPE timestamp/age 变化、QDMA 每通道计数、或动态 8K+stats 权衡）？
2. **挑战「`/sys/kernel/debug/ppe/qos_reweight` ASCII 文本 debugfs 控制面」**：
   - 对比以下 4 种控制面设计，选出最强最优雅架构：
     - **方案 1（现行草案）**：`/sys/kernel/debug/ppe/qos_reweight` 单行 ASCII 字符串读写；
     - **方案 2（内核 BPF kfunc / TC-BPF 闭环）**：导出轻量 BPF kfunc（或 `airoha_ppe_reweight_flow` 内核 helper）+ 保留轻量调试接口，使 TC-BPF 在包上直接分类或触发改权；
     - **方案 3（Conntrack / `ctmark` / `nf_flow_offload` 原生联动）**：监听 `nf_conn` mark/DSCP 变更或周期同步 `conntrack → FOE`，使任何 `nftables`/eBPF/用户态 `conntrack` 改标自动原地刷新 FOE，无需专用文本协议！
     - **方案 4（二进制 Generic Netlink / 批量 ioctl）**：零文本解析、支持单次系统调用批量改权 + 查询 FOE 硬件统计！
3. **调研「真 10G 硬件 CAKE（QDMA 32 通道动态主机隔离 + 硬件 WRED + 硬件 HTB/ETS）」**：
   - 核查 AN7581 QDMA 硬件寄存器是否支持 **硬件 WRED / Tail-Drop / ECN 阈值（`airoha_regs.h` 逐寄存器检查！）**、32 个硬件通道动态分配给局域网主机（如每活跃大流主机独占 1 条 QDMA 通道，共享剩余通道）时，**不中断已绑定 PPE 流的无缝迁通道方案**需要哪些精确驱动机制？

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪全部寄存器位域、PPE Cache 刷新语义、WRED 硬件能力和 Seam 3 复查结果，剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent4-fe-ppe-qdma-soe-992-59/AUDIT-REPORT.md`（包含 Part A 6要素详表、Part B 现行草案 vs 更优方案对决表、Part C DSH 证伪记录）。
```

---

## Prompt 5 · Wave 9-Pre Auditor 5（双仓全量审查 + 主视角：挑战 M4 Micro-ML AI QoS + FlowSense v2 + 加密代理/VPN/QUIC 全链路加速与更优雅端到端架构）

```text
你是 XR1710G Wave 9-Pre Auditor 5（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：ARM64 纯 Rust Micro-ML AI QoS、FlowSense v2 eBPF、硬件 CAKE 闭环、以及加密代理 `dae`/sing-box/WireGuard/SOE IPsec/QUIC 与 PPE/Wi-Fi 卸载的协同与冲突）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `0c8efea8be`）
  2. `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，含 `package/network/config/{firewall4, qosify}/`、`feeds/packages/net/{sqm-scripts, sing-box, strongswan}/`、`feeds/luci/`、`target/linux/airoha/feed-patches/`）
- **必读重点（全部只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（重点逐字审查 契约 C 与 Agent 4 / Agent 5 设计！）
  - `package/network/utils/xr1710g-flow-classifier/` 全部源码（`xr1710g_flow_cls.c`, `xr1710g_flow_event.h`, `xr1710g_flowsense_ringbuf.c`, `xr1710g_flowsense_output.c`, `Makefile`, init 脚本）
  - `package/utils/xr-box/` 全部源码（`Cargo.toml`, `src/{main.rs, npud.rs, ctl.rs, abi.rs, transport.rs, dae_guard.rs, irq.rs, fan.rs}`）
  - `package/utils/npu-moonshot/`、`package/kernel/airoha-npu-ctl-rust/`、`target/linux/airoha/base-files/` 中 `firewall4` / `nft` / `xr-net-tuning` / `xr-cgroup2`
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent5-aiqos-ebpf-proxy-cake/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 所有真机访问共用 `/tmp/xr1710g-live-probe.lock`，首选 SSH 打包一次性采完，单次持锁 **`<= 15 秒`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'ps w | grep -E "flowsense|xr-box|npud|dae|sing-box|hostapd"; ls -la /sys/fs/bpf/ /var/run/flowsense-ringbuf/ 2>/dev/null || true; nft list ruleset; echo ===FW===; uci show firewall; echo ===CTL===; xr-box ctl info; xr-box ctl aqm status; tc filter show dev wan ingress 2>/dev/null; tc filter show dev br-lan ingress 2>/dev/null' \
      > work-parallel/wave9-pre-audit-agent5-aiqos-ebpf-proxy-cake/live-probe.log
    ```
  - 仅 SSH 不通时方可在同一 `flock` 锁内 `<= 10s` 短时操作 `/dev/ttyUSB0` 并立即关 fd；严禁 `screen`/`minicom`/`cat`、严禁修改 `nft`/`tc`/`uci`/BPF/NPU 状态、严禁碰宿主机网络与 Flash！

### 2. Part A：Wave 8 合拢后 FlowSense v2 / `xr-box` / 防火墙 / 代理协同逐字复查
1. **FlowSense v2（`xr1710g-flow-classifier`）逐行深度审查**：
   - 检查 `xr1710g_flow_cls.c`（TC-BPF）与 `xr1710g_flowsense_ringbuf.c`（用户态守护进程）：
     - 它挂在哪些网口/方向（`wan`/`br-lan`/`lan2`/`phy*-ap*`）？在 `flow_offloading_hw=1` + `bridge_flow_offloading=1` + **M1 Wi-Fi RX→PPE 直通**全部开启后，**它是否真能看到有线与无线全部新建流的首 8–16 包**，还是某些方向（如 Wi-Fi→WAN 上行直通 PPE、LAN↔LAN L2 Bridge、PPPoE/VLAN 封装）存在观测盲区？
     - 检查 `xr1710g_flow_cls.c` 对 `skb->mark` / `ctmark` 的操作是否与 `fw4` 正向 mark 白名单、`dae`、`986` 补丁存在冲突？
     - 检查 `xr1710g-flowsense-ringbuf` 落盘 `events.ndjson` 到 `/var/run`（tmpfs）是否有无界增长/OOM 风险、CPU/内存空转浪费、或丢事件缺陷？
2. **`dae` / 透明代理 / 加密 VPN 与 Wave 8 全卸载的生死兼容性复查**：
   - 核查 `dae_guard.rs`、`npu-moonshot-dae-guard`、`fw4` `bridge_flow_offloading` 与 **M1 Wi-Fi RX→PPE**：
     - 当用户开启 `dae`（或 `sing-box` TPROXY/TUN）时，Wi-Fi 终端发往外网的包经 M1 直通 PPE 是否会绕过 `dae` 的 TC/eBPF 分流钩子？`dae_guard` 在 Wave 8 后是否已经 100% 保护到位（包含自动置 `MIB30` bit 2 `WIFI_RX_PPE_BYPASS` 或精确按接口/流绕过），还是存在漏洞？
3. **`xr-box` 控制面与双仓服务脚本复查**：
   - 逐字检查 `xr-box` 全模块（含 Wave 8 的 `npud.rs`, `irq.rs`, `fan.rs`, `abi.rs`, `ctl.rs`, `dae_guard.rs`）与 `xr1710g-openwrt` 中 `firewall4`/`qosify`/`sqm-scripts` 的任何冲突、资源浪费或代码隐患。

### 3. Part B：狠狠挑战现行 M4 AI QoS 草案（`WAVE9-6GEMINI-M4-PROMPTS.md` Agent 4 & Agent 5 / 契约 C）并提出更强更优雅架构！
**请直面现行 M4 草案的最大嫌疑——「多跳文本胶水管线」**：
现行草案路径：`TC-BPF → RingBuf → C 进程 (flowsense-ringbuf) 格式化 NDJSON 文本 → Unix Socket → Rust xr-box 解析 NDJSON 文本 → MicroMlEngine → 拼接 ASCII 字符串写 debugfs qos_reweight + fork("tc") 子进程`！

请深度调研并对比以下**更强、更快、更优雅的替代架构**：
1. **【架构级大突破评估】「内核 TC-BPF 零微秒前向推理（Pre-PPE-Bind Micro-Tree）+ Rust 直接控面」vs 现行纯用户态多跳管线**：
   - 核心构想：在 **流尚未绑定 PPE 之前（第 1~16 个包）**，直接让 `xr1710g_flow_cls.o`（TC-BPF）用一张紧凑的定点整数决策树 / BPF map 查表（权重可由用户态 `xr-box` 热更新！）在 **0 微秒内核态**直接分类并设置 `DSCP` / `skb->priority` / `ctmark` → 这样 **85%~95% 的流在绑入 PPE FOE 的那一刻就天然带着正确的 `QID` + `CHANNEL` + `DSCP`**，根本不需要先错误绑入 PPE 再等用户态解析文本回头改权！
   - 而用户态 `xr-box ai-qos` 则退居为**超轻量慢路径大脑（1 Hz~5 Hz）**：不再解析每条流的 NDJSON 文本流（或改用定长二进制结构/直接读 BPF map + 直接 `NETLINK_ROUTE` 替代 `fork("tc")`！），专门负责：① 慢速转大象流的后期降权（调用内核 FOE 原地改权）、② 按局域网主机实时活跃度动态编排 **QDMA 32 硬件通道（硬件 CAKE）**、③ 联动 NPU `MIB13`/`StaQ` 无线队列时延反馈闭环、④ 统计自校准与模型热更新！
   - 请从 Linux 7.4 ARM64 eBPF Verifier 约束、CPU/内存占用、零包抖动时延、`#![forbid(unsafe_code)]` 约束、代码量与可维护性 5 个维度，严格评估该方案是否**全面碾压**现行 M4 草案！
2. **【去文本胶水评估】消除 `NDJSON` 与 `fork("tc")`**：
   - 对比：直接把 `xr1710g-flowsense-ringbuf` 升级为输出紧凑二进制事件（或由 `xr-box` 零外部依赖直接解析固定字节帧 / BPF pinned map / 直接 Netlink `RTM_NEWTCLASS`/`RTM_NEWQDISC`），能省下多少 CPU/RAM/延迟与解析边界 Bug？
3. **【加密代理 / QUIC / 复合隧道真实场景极限优化】**：
   - 深度剖析：当用户大量流量走 **加密出国代理（TLS/VLESS/Trojan/Hysteria2/WireGuard/SOE IPsec）** 或 **QUIC/HTTP3** 时，契约 C 的特征和 5 分类模型哪些会失效（特别是**多路复用单条代理隧道同时跑游戏+BT下载**的经典死穴！）？
   - 给出**真正能在加密出国流量下同时实现高速 + 低延迟缓冲膨胀（Bufferbloat）**的优雅协同方案（例如：分流直连走 PPE 线速、加密代理按 `dae`/`sing-box` 分流策略拆出实时/批量双通道或打差异化 DSCP/SO_MARK + 配合 SOE IPsec / QDMA 独立通道 + AI QoS 感知队列排队时延自适应限速）！
4. **【分类模型质量挑战】**：
   - 审查契约 C 的 `FlowClass`（5 类）、特征向量与 `MicroMlEngine` 架构：手写启发式 GBDT 会不会误杀在线会议/云游戏/高速交互 SSH？哪些物理特征（如上行/下行不对称比、突发变异系数、包长熵/双峰分布、Wi-Fi `StaQ` 空口积压、单主机并发流数）最关键？如何引入滞回（hysteresis）+ 置信度退避 + 离线/在线可验证数据集保证它**客观强于传统 `CAKE` + `qosify`**？

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪全部发现与架构替代方案（尤其 TC-BPF Verifier 约束、直接 Netlink vs `tc` 复杂度、`dae` 与 M1 Wi-Fi RX→PPE 兼容性），剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent5-aiqos-ebpf-proxy-cake/AUDIT-REPORT.md`（包含 Part A 6要素详表、Part B 现行草案 vs 更优方案对决表与端到端 ASCII 架构图、Part C DSH 证伪记录）。
```

---

## Prompt 6 · Wave 9-Pre Auditor 6（双仓全量审查 + 主视角：4×A53 CPU / 剩余 126 MiB 保留 DRAM / 内核 `.config` / 外设功耗 / 双仓逐字漂移 & Wave 8 回归 / M4 门禁体系）

```text
你是 XR1710G Wave 9-Pre Auditor 6（双仓全量逐字审查员 & M4 终极方案挑战者 — 主视角：4× ARM Cortex-A53 @ 1.35 GHz 算力与中断/RPS 拓扑、DTS 剩余 ~126 MiB 保留 DRAM 二次深挖、Linux 7.4 内核 `.config` 瘦身与加速、未用外设/热区轮询功耗、双仓 `xr1710g-npu-moonshot` vs `xr1710g-openwrt` 全量逐字漂移审计、以及挑战 M4 CI 门禁与 HIL 验收方案）。全程中文输出，严格只读。

### 1. 隔离范围、双仓只读与 6 路真机防并发铁律
- **被审双仓（均严格只读，严禁改文件、写 patch 或任何 `git` 写操作）**：
  1. `/home/lishujun/projects/xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0` @ `0c8efea8be`）
  2. `/home/lishujun/projects/xr1710g-openwrt`（`xr1710g` @ `127888aa29`，逐字比对全仓差异，包括 `target/linux/airoha/`、`package/boot/uboot-airoha/`、`package/network/`、`feeds/`、`.config`、已编译 `.dtb`）
- **必读重点（全部只读）**：
  - `target/linux/airoha/dts/{an7581.dtsi, an7581-gemtek-common.dtsi, an7581-gemtek_xr1710g-ubi.dts, an7581-npu-wlan.dtsi, an7581-npu-mt7996.dtsi}`
  - `target/linux/airoha/an7581/config-7.4`、`build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/.config`、`docs/npu-moonshot/rust-v4/{xr1710g-rust-v4.defconfig.fragment, verify-xr1710g-dotconfig.sh, WAVE8-MERGE-AND-HIL-REPORT.md, WAVE9-6GEMINI-M4-PROMPTS.md}`
  - `target/linux/airoha/base-files/`（重点审阅 Wave 8 新增/修改的 `xr-net-tuning`, `cpufreq-tuning`, `supplicant.uc`, `wifi-supplicant-guard`, `mtd2-ab-slot`、`xr-cgroup2`）
  - `package/boot/uboot-airoha/`、`zeroos-npu-rs/ci/check_npu_gates.py`、`package/utils/npu-moonshot/tests/smoke.sh`
- **唯一允许写入目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent6-cpu-ram-dts-dualrepo-gates/`（`AUDIT-REPORT.md` + 可选 `live-probe.log`）
- **6 路并发真机只读采样铁律（必须串行抢锁！）**：
  - 所有真机访问共用 `/tmp/xr1710g-live-probe.lock`，首选 SSH 打包一次性采完，单次持锁 **`<= 15 秒`**：
    ```bash
    flock -w 120 /tmp/xr1710g-live-probe.lock \
      ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
      root@192.168.1.1 'cat /proc/meminfo; echo ===IOMEM===; cat /proc/iomem; echo ===IRQS===; cat /proc/interrupts; echo ===AFF===; for f in /proc/irq/*/smp_affinity_list; do echo "$f: $(cat $f 2>/dev/null)"; done | head -n 40; echo ===RPS===; grep . /sys/class/net/*/queues/*/rps_cpus /sys/class/net/*/queues/*/xps_cpus 2>/dev/null; echo ===CPU===; grep . /sys/devices/system/cpu/cpufreq/policy0/* 2>/dev/null; echo ===THERM===; grep . /sys/class/thermal/thermal_zone*/{type,temp,polling_delay*} /sys/class/hwmon/hwmon*/{name,temp*_input,pwm*,fan*_input} 2>/dev/null; echo ===SWIOTLB===; grep . /sys/kernel/debug/swiotlb/* 2>/dev/null; echo ===PS===; ps w; echo ===SYSCTL===; sysctl net.core net.ipv4.tcp_congestion_control vm.min_free_kbytes 2>/dev/null' \
      > work-parallel/wave9-pre-audit-agent6-cpu-ram-dts-dualrepo-gates/live-probe.log
    ```
  - 仅 SSH 不通时方可在同一 `flock` 锁内 `<= 10s` 短时操作 `/dev/ttyUSB0` 并立即关 fd；严禁 `screen`/`minicom`/`cat`、严禁任何写操作、严禁碰宿主机网络与 Flash！

### 2. Part A：Wave 8 合拢后系统资源、内核 `.config`、外设功耗与双仓漂移全量逐字复查
1. **【内存深挖】Wave 8 已回收 54 MiB，剩余 ~126 MiB DTS 保留内存还有多少能安全回收？**：
   - 逐块精确核对每一块 `reserved-memory` 的**真实物理占用上限 vs 当前 DTS 分配**：
     - `npu-txpkt@8cc00000`：**现分配 32 MiB**（按旧 `13,312` Token 估算），但 Wave 8-C 已锁定 `MT7996_HW_TOKEN_SIZE = 8,192`（`8,192 × 2 KiB = 16 MiB`）→ **是否立刻可再安全回收 12~16 MiB？！**
     - `npu-binary`（核查 `an7581.dtsi` 现分配多大？`link.ld` 实际只用到 `0x8400_0000..0x841F_0000 = 2 MiB`！若仍占 4 MiB 或 10 MiB，可否再省数 MiB？）
     - `npu-pkt@8a000000`（现 28 MiB）、`npu-dma`（12 MiB）、`npu-ba`（2 MiB）、`qdma0-buf`（32 MiB）、`qdma1-buf`（16 MiB）：每块逐一验证驱动与固件的实际物理上限，给出**零风险可再回收总 MiB**与绝不可动的红线！
2. **【CPU / 内核 `.config` / 外设功耗】逐字深挖残留浪费**：
   - 逐行审查 `build_dir/.../linux-7.4-rc4/.config` 与 `target/linux/airoha/an7581/config-7.4`：
     - 是否仍有白白偷走 4×A53 算力/内存的内核调试、冗余子系统、未开 ARM64 NEON/CRC32/ChaCha20/Poly1305/SHA256/BusyPoll/`-mcpu=cortex-a53`/LTO 优化？
     - 检查 `an7581-gemtek_xr1710g-ubi.dts` 中 `Batch 2` 外设复位（`UART2/4/5`, `HSUART`, `I2C2`）、`pcie1`、未用时钟/电源域；检查 `lan2-phy-thermal` / `wan-phy-thermal`（每 `1000 ms` 轮询一次 MDIO 读温！）与 `wifi-*-thermal` 是否有不必要的 CPU 唤醒开销！（**绝对铁律：严禁提议动 `EN7581_USB_HOST_P1_U3_PHY_RST` HL-07！**）
   - 复查 Wave 8 实机修复项（`xr-net-tuning` `mq 8001:`、`supplicant.uc`、`xr-cgroup2`、统一 IRQ/RPS、`mtd2-ab-slot`、`verify-xr1710g-dotconfig.sh`）在冷启动、重启、多 VAP、热插拔和长稳运行下有无隐性回归或边界漏洞！
3. **【双仓全量逐字漂移审计】`xr1710g-npu-moonshot (0c8efea8be)` vs `xr1710g-openwrt (127888aa29)`**：
   - 梳理完整差异矩阵：除了已知的 Wave 8 增量之外，`xr1710g-openwrt` 中是否还有**被 `npu-moonshot` 遗漏的上游更新/配置/包/U-Boot 改动**，以及最终合回 `xr1710g-openwrt` 时必须同步的精确文件/配置清单与陷阱！

### 3. Part B：挑战现行 M4 门禁、内存预算与 HIL 压测方案（`WAVE9-6GEMINI-M4-PROMPTS.md` Agent 6）并设计更强更优雅方案
1. **挑战 `check_npu_gates.py --strict-wave9-m4` 的度量标准**：
   - 审视现行门禁是否仍有可被无意绕过或失真的盲区：
     - 对比「全核并集 `hot cg <= 14,500 B`」vs「**单核独立 I-Cache 闭包门禁（Hart 1/2/3/4/5 各自热闭包 <= 单核 L1 I-Cache 容量）+ 零间接调用欺骗 + Data SRAM `.sram_hot` 精确边界 + 零未声明 `0x44xx` 热访存静态扫描**」，给出更科学防作弊的门禁规格！
2. **挑战 `xr1710g-m4-hil-bench.sh` 验证覆盖度**：
   - 指出仅测空载状态/单点命令的不足，设计更强且严格 **RAM-only 安全**的自动化实机验收矩阵：覆盖 **Plan 2 真实并发流 + M1 Wi-Fi 上行 PPE 直通计数 + 双核 Hart 2/5 真实负载与零锁 Token 守恒 + 硬件 QoS 满载压测下的低延迟保底（RRUL / Bufferbloat 实测判据） + 24h 长稳无内存泄漏与温控闭环**！
3. **挑战整体 M4 施工拆解与合拢风险**：
   - 审视 `WAVE9-6GEMINI-M4-PROMPTS.md` 的 6 路分工与 3 份契约（契约 A/B/C），指出合拢时最可能产生隐藏接缝/返工的地方，提出更简洁优雅的分工或契约改进建议！

### 4. DSH Subagent 独立证伪与报告交付
初稿完成后，必须调用独立 `dsh-subagent`（`reasoningEffort: "max"`）逐条核实/证伪全部内存回收估算、内核配置项、外设复位安全性（严防碰 HL-07）与双仓差异，剔除误报后再定稿写入 `work-parallel/wave9-pre-audit-agent6-cpu-ram-dts-dualrepo-gates/AUDIT-REPORT.md`（包含 Part A 6要素详表、双仓漂移矩阵与剩余 126 MiB 内存精确盘点表、Part B 现行草案 vs 更优方案对决表、Part C DSH 证伪记录）。
```
