# XR1710G Round 3 收敛闭环 · 六路并行 Gemini 施工与双门禁复审总派发包

> 本文件为权威汇总版，与 `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/` 下 1 份编排手册 + 6 份单路提示词文件逐字一致。

---

# XR1710G Round 3 收敛闭环 · Muse 六路分发与双门禁复审编排手册

> **制定者**：统筹（Coordinator）  
> **依据交接**：`/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`  
> **总纲/汇总文件**：`/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/R3-CONVERGE-6GEMINI-PROMPTS.md`  
> **主仓当前基线**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + **工作树内 Round 1/2/3 未提交改动**，含 `build_dir/.../linux-7.4-rc4/` 与 `996-05..08`）  
> **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`

---

## 0. 五大终极工程北极星目标与全局安全红线（所有环节违者作废）

### 0.1 五大终极工程北极星目标（贯穿六路方案选型、编码实现、独立复审、DSH 审查与统筹验收）
本轮六路拆分、每个方案取舍与每条验收标准**必须**以以下五项为最高准绳——**任何“能跑就行/堆补丁/引额外功耗/加锁拖慢热路径/带侥幸心理”的方案一律判 FAIL**：
1. **最优雅（Elegance）**：最小侵入、单一权威、可上游化设计；消灭死代码/假状态/重复实现/补丁堆砌；状态机事务化、接口正交清晰。
2. **最好性能（Peak Performance）**：零数据面热路径回归；严守零多余拷贝、零多余 DMA 映射、零多余锁竞争、零误回退软转发、零 I-Cache/SRAM 抖动，压榨 AN7581 + 8-Hart NPU + 双 PPE + 32ch QDMA + MT7996E 架构极限。
3. **最低能耗（Lowest Power / Energy）**：杜绝无意义的常驻忙等、高频后台轮询、重复 hotplug/firewall reload 尖峰、冗余 coherent 内存/中断唤醒与多余 Flash 擦写；保护 `nct7802` 温控闭环与合理空转退避。
4. **最高效率（Highest Efficiency）**：硬件卸载（PPE / NPU / SOE / QDMA）命中率最大化，控制面批量化/按需化/零胶水，测试与门禁自动化精确覆盖真实部署产物。
5. **最稳定（Rock-Solid Stability）**：零死锁、零 UAF/越界/泄漏、零静默失败、fail-closed 安全网与 fail-open 转发护栏各司其职，严控长稳内存/Slab/RSS/温度与 3 冷 + 3 热重启 100% 确定性通过。

### 0.2 全局安全红线（违者本路立即作废）

1. **严禁 `git commit` / `git push` / `git reset` / 删分支**；**严禁写 Flash**（永不 `-F`、永不写 `mtd0/1/3`、不运行 `scripts/flash-gate.sh`、不运行 `sysupgrade`）。
2. **严禁修改主仓与兄仓**：六路 Gemini 执行者及所有复审会话在并行阶段均将 `/home/lishujun/projects/xr1710g-npu-moonshot` 与 `/home/lishujun/projects/xr1710g-openwrt` 视为**严格只读**（只能读、复制到各自专属隔离目录并在隔离目录写代码/导补丁/写报告）；所有主仓合拢、全量 `make`、RAM-only TFTP 真机刷测由统筹在最后阶段统一串行执行。
3. **严禁修改外部并行未提交产物**：主仓当前含其他会话的未提交改动（`package/luci-app-airoha-flowsense/`、`package/utils/xr-cgroup2/`、`package/utils/xr-box/src/crates/xr-box/src/plugin.rs`、`scripts/build-preflight.sh`、`scripts/check-image-artifacts.py`、`configs/`）及 Round 3 已修文件（`996-06`、`soe_ipsec.rs` 等）；六路均不得覆盖或回退它们。
4. **严禁触碰硬件禁区与宿主机网络**：
   - 永久禁止 assert `EN7581_I2C2_RST`（`nct7802` 风扇温控）与 `EN7581_USB_HOST_P1_U3_PHY_RST`（HL-07）；
   - 严禁改宿主机 `wlan0` / 默认路由 / `ufw` / NetworkManager；
   - **Lanes 1–5 禁止任何路由器 SSH/串口访问**；仅 **Lane 6** 允许严格只读 SSH 采集 `192.168.1.1`（必须 `flock -w 60 /tmp/xr1710g-live-probe.lock`，零配置写入、零重启、零改路由/qdisc/nft）。

---

## 1. 六路严格零重叠总表（Muse 并行分发清单）

| 路号 | 提示词文件（原样分发给 Gemini） | 独立工作目录 | 独立报告路径 | 独占文件范围（严格零交集） | 真机权限 |
|---|---|---|---|---|---|
| **Agent 1** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent1-kernel-eth-ppe-xsk.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent1-kernel-eth-ppe-xsk/` | `.../r3-converge-agent1-kernel-eth-ppe-xsk/REPORT.md` | `drivers/net/ethernet/airoha/{airoha_eth.c,airoha_eth.h,airoha_ppe.c,airoha_ppe_debugfs.c}` → `PATCHES/996-09-*.patch`；`net/netfilter/{nf_flow_table_ip.c,nft_flow_offload.c}`（仅 `993-20`/`993-23` XFRM mark 掩码）→ `PATCHES/996-10-*.patch` | 禁止（全离线） |
| **Agent 2** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent2-snfi-dts-ab-rollback.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent2-snfi-dts-ab-rollback/` | `.../r3-converge-agent2-snfi-dts-ab-rollback/REPORT.md` | `drivers/spi/spi-airoha-snfi.c` + `Documentation/devicetree/bindings/spi/airoha,en7581-snand.yaml` → `PATCHES/996-11-*.patch`；`target/linux/airoha/dts/an7581.dtsi`（仅 `snfi` 第二 reg）；`package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch`；`target/linux/airoha/an7581/base-files/{usr/sbin/xr1710g-ab-backup,etc/init.d/xr1710g-bootcount,lib/upgrade/platform.sh}` | 禁止（全离线） |
| **Agent 3** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent3-flowsense-xrbox-fw4.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent3-flowsense-xrbox-fw4/` | `.../r3-converge-agent3-flowsense-xrbox-fw4/REPORT.md` | `package/network/utils/xr1710g-flow-classifier/` 全目录；`package/utils/xr-box/src/crates/xr-box/src/{ai_qos.rs,bpf_maps.rs,micro_ml.rs,dae_guard.rs,netlink_qos.rs}`；`package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`；`target/linux/airoha/an7581/base-files/etc/{config/xr-ai-qos,init.d/xr-ai-qos}` | 禁止（全离线） |
| **Agent 4** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent4-npu-firmware-gates.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent4-npu-firmware-gates/` | `.../r3-converge-agent4-npu-firmware-gates/REPORT.md` | `zeroos-npu-rs/` 全目录（crates/asm/ci/scripts/dist）；`package/firmware/zeroos-npu-firmware/files/nputx{0,1}/`；`package/kernel/airoha-npu-ctl-rust/`（仅 ABI 一致性与 `host-tests`） | 禁止（全离线） |
| **Agent 5** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent5-mt76-plan2-c3.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent5-mt76-plan2-c3/` | `.../r3-converge-agent5-mt76-plan2-c3/REPORT.md` | `package/kernel/mt76/patches/{0036-*,0044-*,0045-*}` + 新增 `0046-wifi-mt76-mt7996-plan2-health-telemetry.patch`；新增独立脚本 `target/linux/airoha/an7581/base-files/usr/sbin/xr1710g-wifi-plan-watchdog`；隔离区内重基后的 `PATCHES/plan1-fallback/` | 禁止（全离线） |
| **Agent 6** | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent6-sys-scripts-hil-docs.md` | `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent6-sys-scripts-hil-docs/` | `.../r3-converge-agent6-sys-scripts-hil-docs/REPORT.md` | `package/utils/npu-moonshot/{Makefile,tests/smoke.sh}`；`target/linux/airoha/an7581/base-files/etc/init.d/{cpufreq-tuning,qdma-irq-affinity,xr-net-tuning}`；`.../hotplug.d/{iface/51-bridge-hw-offload,iface/52-wan-lro,iface/57-xr1710g-net-tuning,net/53-xr1710g-net-tuning}`；`docs/npu-moonshot/rust-v4/{xr1710g-m4-hil-bench.sh,verify-xr1710g-dotconfig.sh,xr1710g-rust-v4.defconfig.fragment,WAVE8-MERGE-AND-HIL-REPORT.md,WAVE9-M4-FINAL-REPORT.md,FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md}` | 仅严格只读 SSH（必须 `flock`） |

> **核验**：内核补丁号严格分槽（已有 `996-01..08`；Agent 1=`996-09`/`996-10`；Agent 2=`996-11`；Agent 5=仅 `mt76/patches/0036,0044,0045,0046`）；用户态/固件/脚本/文档零交集；**不改** `HANDOFF-2026-12-19.md` 与 `work-parallel/m1-m4-dsh-converge-loop/AUDIT-LOG.md`。

---

## 2. 锁定跨路契约（三份硬约定，六路共同遵守）

### 契约 1 · 全局 `skb->mark` 高位命名空间与 XFRM/SOE 准入（Agent 1 ↔ Agent 3 ↔ Agent 6）
- 保留高 4 bit：
  - `BIT(29) = 0x2000_0000`：`XR_AI_QOS_READY_MARK`（TC-BPF 延迟放行闸门）
  - `BIT(30) = 0x4000_0000`：`DAE_OFFLOAD_MARK` 默认位（DAE 直连放行；允许用户配低 28 bit 或 BIT(30)，**严禁**覆盖 `0x2000_0000` 与 `0x8000_0000`）
  - `BIT(31) = 0x8000_0000`：`XR_FLOW_MARK`（legacy elephant 标，默认 **opt-in 关闭**，仅 `xr_aiqos_cfg.flags` 显式 opt-in 位开启时写）
  - Offload gate 掩码：`XR_OFFLOAD_GATE_MARK_MASK = 0x6000_0000`（`0x2000_0000 | 0x4000_0000`）
- **Agent 1**（`996-10`）：在 `993-20` / `993-23` XFRM 准入检查中改为 `(skb->mark & ~0x60000000)`，仅忽略 offload gate 标志位而不吞真实策略路由 mark。
- **Agent 3**（`xr1710g-flow-classifier` + `fw4 005` + `dae_guard.rs`）：默认关闭 `0x8000_0000` elephant 写标；`fw4.uc` 与 `dae_guard.rs` 双向校验禁止 DAE mark/mask 与 `0x2000_0000`/`0x8000_0000` 重叠。
- **Agent 6**（HIL/文档）：按此命名空间校对 `active[1..3]` 与报告口径。

### 契约 2 · FlowSense `gate_pkts = 16`、L2 键/事件 ABI 与外部产物保护（Agent 3 ↔ Agent 6）
- `XR_AIQOS_DEFAULT_GATE_PKTS = 16`（与 `XR_FLOW_SAMPLE_PACKETS = 16` 对齐，消灭包 8..16 PPE 绑定盲区）。
- `struct xr_flow_event` **总大小严格保持 192 B**（尾 4 B 显式命名 `__u8 tail[4]` 并清零，确保不破坏 `luci-app-airoha-flowsense` / ringbuf 消费者）；`struct xr_aiqos_cfg` 前 32 B 字段偏移保持向后兼容（新增 LAN 网段或 flags 仅使用 `reserved` 或尾部扩展并同步版本号/长度检查）。
- Agent 6 在 `xr1710g-m4-hil-bench.sh` 确保 `active[1]` 探测突发包数 `>= 24`（远大于 16）。

### 契约 3 · NPU ABI 向后兼容与 X3 文档诚实修订接口（Agent 4 ↔ Agent 3/6，Agent 5 ↔ Agent 6）
- Agent 4 收口 `DpArena` / `L4S` 假状态时，保持 `MIB13`（默认 `0xA501_0019`）与 `MIB30`（`0x5632_000F`）线协议掩码与 `xr-box/src/abi.rs`、`992-58` 向后兼容（固件侧 fail-closed，不破坏 `xr-box` 既有单测），并保持 `npu-abi-spec` 与 `airoha-npu-ctl-rust/src/abi_spec` 逐字节一致。
- Agent 1/2/3/4/5 必须在各自 `HANDOFF.md` 中列出需要同步进 X3 文档的诚实边界限制；Agent 6 统一修订三份 `docs/npu-moonshot/rust-v4/*.md` 文档。

---

## 3. Muse 必须严格执行的四阶段流水线

```text
Stage 1: 并行派发 6 个 Gemini 执行会话（agent1..agent6，各自独立隔离工作目录）
   │
   ▼ （某路完成即刻进入，无需等其他 5 路）
Stage 2: 独立新会话复审循环（每次复审必须新建全新独立会话！绝不复用旧复审会话！）
   │   ├── FAIL (有 Blocker 或 Major) ──▶ 打回该路原 Gemini 执行会话修复 + 重验
   │   │                                  └──▶ 再次新建【全新独立复审会话】复审
   │   └── PASS (0 Blocker / 0 Major)
   ▼
Stage 3: DSH 深度审查循环（每路建 1 个专属 DSH 会话；该路多次复审复用【同一个 DSH 会话】！）
   │   ├── FAIL (有 Blocker 或 Major) ──▶ 打回该路原 Gemini 执行会话修复 + 重验
   │   │                                  └──▶ send_message 给【同一个 DSH 会话】继续复审
   │   └── PASS (0 Blocker / 0 Major)
   ▼ （六路全部完成 Stage 2 PASS + Stage 3 PASS）
Stage 4: Muse 汇总六路路径、审核记录、跨路接缝与风险清单，汇报给统筹验收
```

### Stage 2 提示词模板（每次复审必须新建全新独立会话！）

> 复制以下模板并替换 `<LANE_ID>`、`<ROUND>`、`<PROMPT_FILE>`、`<WORK_DIR>`、`<REPORT_PATH>`，派给**全新独立只读会话**；审核报告落盘到 `<WORK_DIR>/REVIEWS/independent-r<ROUND>.md`。

```text
你是 XR1710G Round 3 收敛闭环的独立只读复审官（Lane <LANE_ID> · 独立复审第 <ROUND> 轮）。你与执行者完全隔离，未参与本路任何编码。全程中文输出。

### 严格约束
- 全程只读：禁止修改主仓、兄仓、以及执行者的 work/PATCHES/REPORT.md/HANDOFF.md；你只能把本轮复审报告写入 `<WORK_DIR>/REVIEWS/independent-r<ROUND>.md`（可运行只读 `patch --dry-run`、`git diff`、`cargo test --offline` 在只读/临时副本上复核，但不得修改任何源码或运行真机写操作/Flash/git push）。
- 零宽容标准：每条问题必须附 `file:line` + 确凿代码/日志证据，区分 Blocker / Major / Minor；任何“占位桩/假状态/编译未实测/测试放水/越界改了其他路文件/破坏已有 Round 1-3 修复”均判 Blocker 或 Major。

### 必读文件
1. 本路任务规范与验收标准：`<PROMPT_FILE>`
2. 总编排与三份锁定跨路契约：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`
3. 执行者产物：`<REPORT_PATH>`、`<WORK_DIR>/HANDOFF.md`、`<WORK_DIR>/PATCHES/` 全部补丁、`<WORK_DIR>/EVIDENCE/` 全部日志。

### 逐项必查清单
1. **范围与零重叠核验**：检查 `PATCHES/` 中所有 `+++ b/...` 路径，是否 100% 落在 `<PROMPT_FILE>` 允许修改清单内？是否误碰主仓工作树、兄仓或外部并行产物（`plugin.rs`/`luci-app-airoha-flowsense`/`xr-cgroup2`）？
2. **基线与补丁完整性**：检查每个补丁是否基于主仓当前工作树（含 Round 1/2/3 已有改动，未回退 `996-05`/`996-06`/`996-08`/Round 3 `fw4 005`/`xr-ai-qos`/`soe_ipsec.rs` 等），实测 `patch -p1 --fuzz=0 --dry-run` 是否零偏移零冲突？
3. **技术正确性、边界条件与五大北极星核验**：逐行审查所有逻辑改动、并发/锁/内存序/错误处理/回滚路径/整数溢出/资源释放；核实是否对每个 Blocker/Major 对比了 ≥2 套方案，且所选方案切实达到本路**最优雅 / 最好性能 / 最低能耗 / 最高效率 / 最稳定**五维要求（凡存在热路径性能退化、引入无谓轮询/重复 reload 耗电、堆砌丑陋补丁或留下未闭环稳定性隐患，一律判 Major/Blocker！）。
4. **跨路契约与验收标准**：逐条核对 `<PROMPT_FILE>` 的验收标准与 `MUSE-ORCHESTRATION.md` 契约 1/2/3，并独立核实 `EVIDENCE/` 中测试/编译/门禁日志是否真实对应当前最终补丁（非旧版本日志）。
5. **安全红线**：确认零 `git commit`/`push`、零 Flash 写命令、零 `EN7581_I2C2_RST`/`EN7581_USB_HOST_P1_U3_PHY_RST` assert、零宿主网络修改。

### 输出要求
写入 `<WORK_DIR>/REVIEWS/independent-r<ROUND>.md` 并回复：
- **结论**：`PASS`（仅当 `Blocker = 0 且 Major = 0`）或 `FAIL`
- **计数**：`Blocker=X, Major=Y, Minor=Z`
- **逐条清单**（级别 + `file:line` + 根因 + 最小修复建议）
- **已验证通过项**（附实测命令与结果）
```

### Stage 3 提示词模板（每路固定一个 DSH 会话，多轮复用同一 DSH 会话！）

> 当某路 Stage 2 达到 `PASS` 后，Muse 为该路调用 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`，不覆盖默认 `backend`/`model`，命名 `r3-dsh-review-agent<N>`）。  
> **首轮审查**使用以下模板；**若 FAIL 需复审**，执行者修完后**严禁新建 DSH 会话**，直接用 `send_message` 发给同一个 `r3-dsh-review-agent<N>` 会话核查修复后的增量 diff 与重跑证据，直到 DSH 返回 `PASS`！Muse 将最终完整记录落盘至 `<WORK_DIR>/REVIEWS/dsh-review.md`。

```text
你是 XR1710G Round 3 收敛闭环的 DSH 深度审查官（负责 Lane <LANE_ID>；本会话将贯穿该路全部 DSH 复审轮次直到 PASS）。全程中文输出，只读审查，严禁修改主仓、兄仓、执行者源码，严禁碰真机/Flash/git commit/push。

### 审查范围与必读输入
1. 任务规范与验收标准：`<PROMPT_FILE>`
2. 总编排与跨路契约：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`
3. 执行者交付：`<REPORT_PATH>`、`<WORK_DIR>/HANDOFF.md`、`<WORK_DIR>/PATCHES/*`、`<WORK_DIR>/EVIDENCE/*`
4. Stage 2 独立复审历史：`<WORK_DIR>/REVIEWS/independent-r*.md`（仅作参考，你必须独立穿透原代码与补丁核验，不得盲信）

### 深度审查重点
1. 穿透验证每个改动与主仓基线（`build_dir/.../linux-7.4-rc4/` 或对应源码树）的真实上下文，排查独立复审可能漏掉的深层竞态、ABI 偏移错位、DMA/缓存一致性、BPF verifier 限制、内核/Rust 编译告警、锁顺序反转、以及跨路集成隐患。
2. 逐条核对 `<PROMPT_FILE>` 所有验收标准（含**最优雅 / 最好性能 / 最低能耗 / 最高效率 / 最稳定**五维硬指标）是否全部满足，是否有“未实测的声称”、“变相绕过门禁”或“以牺牲性能/能耗/优雅度换取凑合通过”的缺陷。
3. 核对零重叠边界与安全红线（零 push、零写 Flash、零 `I2C2_RST`/`USB_P1_U3_PHY_RST`）。

### 输出格式
- **DSH 审查轮次**：Round <K>
- **结论**：`PASS`（仅当 `Blocker = 0 且 Major = 0`）或 `FAIL`
- **发现清单**：按 `[Blocker]` / `[Major]` / `[Minor]` 编号，每条必须含 `file:line` + 代码片段证据 + 精准修复要求
- **历史问题关闭状态**（第 2+ 轮必填）：逐条标明上一轮每条 Blocker/Major 为 `CLOSED` 或 `STILL OPEN`（附复核证据）
```

### Stage 4 汇报给统筹的验收清单格式

当六路全部达成 **Stage 2 独立复审 PASS + Stage 3 DSH 审查 PASS** 后，Muse 向统筹汇报：
1. 六路总览表：Lane | 执行完成 | 独立复审轮数与终态（确认每次均新会话） | DSH 会话 ID、轮数与终态（确认同会话复用） | `PATCHES/` 路径 | `REPORT.md` / `HANDOFF.md` 路径。
2. 跨路零重叠总检验结果（合并列出六路全部改动目标文件，确认重复计数 = 0）。
3. 主仓污染检验结果（主仓 `git status` 与开工前一致，无任何意外改动；未 commit/push；未写 Flash）。
4. 统筹接手合拢顺序与待真机验证重点（汇总六路 `HANDOFF.md` 接缝项，供统筹执行主仓合拢 → 全量离线门禁 + `make` → RAM-only TFTP 真机验收 → X1 3+3 重启 + 30 min 长稳 → 更新 `AUDIT-LOG.md` Round 3）。

---

# 六路完整自包含提示词（与单路文件逐字同步）


## Prompt 1 · Agent 1（内核以太网 / PPE / QDMA / SOE RX10 / XSK-XDP / DS-Lite / XFRM Mark）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent1-kernel-eth-ppe-xsk.md`

````text
# Round 3 收敛闭环 · Agent 1 提示词（内核以太网 / PPE / QDMA / SOE RX10 / XSK-XDP / DS-Lite / XFRM Mark 准入）

你是 XR1710G（Airoha AN7581 + OpenWrt Linux 7.4-rc4）Round 3 收敛闭环的 **Agent 1（内核数据面以太网/PPE/QDMA/SOE/AF_XDP 与 Netfilter XFRM 准入修复者）**。全程中文输出，严守隔离红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：最小可上游化增量补丁（`996-09`/`996-10`），零冗余分支与状态机补丁堆砌，严格事务化。
> - **最好性能**：数据面热路径（RX/TX/XSK/XDP/PPE 绑定）零多余锁、零多余 `dma_map_single`、O(1) 冲突校验，确保 XFRM/SOE 不因 offload-gate mark 误退回 CPU 软转发。
> - **最低能耗**：消除非 owning QDMA 冗余 2 MiB coherent 内存与无效中断唤醒；UPDMEM ACK 仅做短周期微秒级有界轮询绝不长时间空转 CPU；零后台常驻忙等。
> - **最高效率**：最大化硬件 PPE/SOE/XSK 卸载效率与共享 helper 复用，交叉编译零新警告。
> - **最稳定**：彻底消灭双 `napi_disable` 死锁、XSK UMEM 克隆页泄漏/TX-RX 隔离误杀、DS-Lite 外层端点静默覆写与错误路径状态不一致。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/2/3 工作树改动，含 `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/` 及未跟踪 `996-05..08`）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent1-kernel-eth-ppe-xsk/`
  - 源码副本目录：`.../work/`
  - 产出补丁目录：`.../PATCHES/`
  - 离线证据目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent1-kernel-eth-ppe-xsk/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent1-kernel-eth-ppe-xsk/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  1. `PATCHES/996-09-net-airoha-round3-updmem-soe-dslite-xsk-fixes.patch`（增量打在当前 `build_dir/.../linux-7.4-rc4/` 之上，即已含 `996-05` 的状态），仅允许触碰：
     - `drivers/net/ethernet/airoha/airoha_eth.c`
     - `drivers/net/ethernet/airoha/airoha_eth.h`
     - `drivers/net/ethernet/airoha/airoha_ppe.c`
     - `drivers/net/ethernet/airoha/airoha_ppe_debugfs.c`
  2. `PATCHES/996-10-net-netfilter-xfrm-admission-mask-offload-gate-bits.patch`（增量打在当前 `build_dir/.../linux-7.4-rc4/` 之上，即已含 `993-20`/`993-23`/`996-06` 的状态），仅允许触碰：
     - `net/netfilter/nf_flow_table_ip.c`（仅 `993-20` `pkt->skb->mark` XFRM 准入检查）
     - `net/netfilter/nft_flow_offload.c`（仅 `993-23` `skb->mark` XFRM 准入检查；**绝不修改 `996-06` 的 `hw_dscp_valid`/`dscp_valid`/`ecn` 改动！**）
- **严禁触碰**：`drivers/spi/*`、`dts/`、`mt76/`、`firewall4/`、`xr1710g-flow-classifier/`、`xr-box/`、`zeroos-npu-rs/`、`docs/`、既有 `996-01..08` 原文件（只读参考，不覆写）。
- **严禁操作**：禁止 `git commit`/`git push`/删分支；禁止写 Flash；禁止访问真机（本路 100% 离线，不得 SSH/串口）；禁止改宿主机 `wlan0`/默认路由/`ufw`；永久禁止 assert `EN7581_I2C2_RST` 与 `EN7581_USB_HOST_P1_U3_PHY_RST`。

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 1 项与 §5 第 1 项）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`（契约 1：`skb->mark` 命名空间）
3. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/B-kernel.md`（B9, B12, M1, M3 等）
4. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/B6-xdp-lro.md`（全部 XSK/XDP/SOE RX10 项）
5. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-pre-audit-agent4-fe-ppe-qdma-soe-992-59-chat/AUDIT-REPORT.md`（A-01 SOE RX10 拓扑）
6. 当前补丁只读参照：`target/linux/airoha/patches-7.4/{993-20*,993-23*,993-26*,996-05*,996-06*}` 与 `/tmp/audit-patch/baseline/airoha/`。

---

## 3. 必须完成的 5 大修复任务（每条须在 REPORT.md 中对比 ≥2 套方案并写明取舍）

### 任务 1 · `airoha_ppe_init_upd_mem()` ACK 轮询（B9 Major）
- 检查 `airoha_ppe.c`（约 3877–3898）`airoha_ppe_init_upd_mem()` 与调用点 `airoha_set_macaddr()`（`airoha_eth.c` 约 4508/6217/6253/6312）及 `airoha_regs.h:414-422`（`PPE_UPDMEM_ACK_MASK = BIT(31)`）。
- 对照同文件 `PPE_SRAM_CTRL_ACK_MASK` 轮询模式（`read_poll_timeout_atomic`）及 `airoha_ppe_is_enabled(eth, i)` 语义：
  - 对比方案 A（每次 `REQ` 后使用有界短超时 `read_poll_timeout_atomic` 轮询 `PPE_UPDMEM_ACK_MASK`，核实 ACK 清除语义，超时时 `dev_warn_ratelimited` 而不死锁/刷屏；并核查 PPE 未使能时是否跳过或延迟到 `airoha_ppe_hw_init()` 后重刷）vs 方案 B（把 MAC UPDMEM 编程统一延后/重放到 PPE 使能后）。
  - 选择最安全且不破坏 `ndo_set_mac_address` 与冷启时序的方案实现，并在 `HANDOFF.md` 写明真机 `ip link set ... address` 验收方法。

### 任务 2 · SOE RX Ring 10 归属裁决与修复（B6 Major）
- 深入穿透核查 `airoha_eth.c`（`airoha_qdma_init_rx()`、`airoha_qdma_init_rx_queue()`、`airoha_qdma_set_rx_irq()`、`airoha_qdma_rx_process()`、`AIROHA_QDMA_WAN_RX_IRQ1_BANK_PIN_MASK = 0x7f800400`）与 `airoha_soe.c`（`FPORT 7`、`dev->soe_xmit_skb`、`airoha_soe_present()`）以及 `wave9-pre-audit-agent4` A-01 结论。
- 重点分析清楚：**QDMA1 bank1 掩码原生包含 bit 10**（即使不 `active_mask |= BIT(10)`，QDMA1 的 `all_bank_mask` 仍含 bit 10！），而 QDMA0 bank 掩码不含 bit 10 需由 `set_rx_irq(10, true)` 显式绑 bank0；同时核查 WAN=QDMA1 / LAN=QDMA0 的 `soe_xmit_skb` 实际提交路径与 SOE 完成包回送哪条 QDMA！
- 比较方案 1（限制 `rx_coherent`/512/SOE 处理到 owning QDMA，不浪费非 owning QDMA 的 2 MiB coherent 内存且不误判非 SOE 流量）vs 方案 2（从 `airoha_soe_init()`/硬件设计派生 owning QDMA 集合，若双 QDMA 均可能收完成包则以硬件代码证据证伪“冗余”并在注释/文档清晰写明，或精准解耦 QDMA1 普通 RX ring 10 与 SOE ring 10）。
- 给出有确凿寄存器/代码依据的最终方案并落地，严防破坏 `airoha_eth.4`（WAN）与 SOE in/out！

### 任务 3 · DS-Lite 外层 IPv6 端点冲突防护（B12 Major）
- 检查 `airoha_ppe.c`（`airoha_ppe_foe_get_entry_hash()`、`airoha_ppe_foe_compare_entry()`、`airoha_ppe_flow_offload_replace()`、`struct airoha_flow_data` / `struct airoha_flow_table_entry`）。
- 优先实现**方案 A**：在软件侧 `struct airoha_flow_table_entry`（或 `struct airoha_flow_data`）记录 DS-Lite 外层 IPv6 源/目的地址（`struct in6_addr` 或精确端点结构 + 标志位），在 `replace()` / `insert()` 遇到相同内层 5 元组但外层 IPv6 端点不同时**拒绝覆盖既有硬件表项**（返回 `-EOPNOTSUPP`/`-EEXIST` 让冲突流安全走软件路径，并计入统计/refuse 计数，绝不静默覆写第一条流！）。
- 确保零硬件 FOE 80 B 布局变更（`BUILD_BUG_ON(sizeof(struct airoha_foe_entry) != 80)` 仍通过），对比方案 B（仅文档化）并写明取舍。

### 任务 4 · XSK / XDP 全部剩余 Blocker / Major / Minor 彻底闭合
先核对 `996-05` 已合入哪些改动（避免重复或回退！），然后闭合以下全部遗留项：
1. **XSK RX `XDP_REDIRECT` 错误路径（Major）**：核查 `build_dir` 对应 `net/core/xdp.c` 与 `net/xdp/xsk.c`（只读）确认 `xdp_do_redirect()` 对 XSKMAP 与非 XSKMAP 失败时的释放语义，消除 `airoha_eth.c` 错误调用 `xsk_buff_free(xdp)` 造成的双释放 / 克隆页泄漏（对照上游 `ice`/`i40e`/`stmmac` 改为 `trace_xdp_exception` + `dev_core_stats_rx_dropped_inc`，或显式所有权转换路径，写明内核 7.4-rc4 源码行号证据！）。
2. **XSK `XDP_PASS` 保留 BPF metadata（Major）**：补齐与 native XDP 路径一致的 metadata 搬运（检测 `!xdp_data_meta_unsupported(xdp)`，`metalen = min_t(unsigned int, xdp->data - xdp->data_meta, U8_MAX)`，正确预留并 `skb_metadata_set(skb, metalen)`，确保 headroom/越界绝对安全）。
3. **`xsk_pool_setup` `xsk_halted` 恢复状态机事务化与防双 `napi_disable` 挂死（Blocker）**：
   - 将 `xsk_halted` → 恢复路径做成严格事务（或维护 per-queue `bool napi_enabled` / 统一错误回滚标签），确保校验失败（`!ndesc || lro || rx_coherent`、`xsk_netdev` 冲突、GDM 端口独占、UMEM SG、`xsk_pool_dma_map` 失败）早退时绝不留下 `xsk_halted=false` 且 NAPI 仍 disabled 的死锁态；
   - `airoha_qdma_stop_napi()` / `airoha_qdma_start_napi()` 跳过 `xsk_halted`（已 disabled）的队列，杜绝 teardown/reboot 时双 `napi_disable` 挂死；
   - TX-timeout unbind 分支仅在 RX DMA 确实停止/超时时才调用 `airoha_qdma_xsk_rx_isolate()`，不误杀健康 RX 环！
4. **`airoha_qdma_xsk_tx_isolate()` CQ 完成计数核查（Major）**：核实 `996-05` 对 `tx_dma_idle=true` 补的 `xsk_tx_completed()` 是否在正确锁/顺序下调用且无 `pool` 提前置空问题；对 `tx_dma_idle=false`（硬件挂死 quarantine）诚实注释并归类为已知内核/硬件限制（EXTERNAL/limitation）。
5. **XSK bind `queue_id` 校验（Major）**：在任何硬件变更之前拒绝 `!q->ndesc` / 越界 `queue_id` / 不可用环；落实保守且安全的多端口隔离校验（基于 `qdma` 活跃端口独占与已知 ring↔GDM 映射约束，避免假阳性破坏合法配置，明确文档化 EN7581 ring 归属）。
6. **`.ndo_xdp_xmit` 与 `MEM_TYPE_PAGE_POOL`（Major 复核）**：对照 `mtk_eth_soc.c`（若树内可读）核证上游同构性，并针对 `xdpf->mem_type == MEM_TYPE_PAGE_POOL`（来自同设备/page_pool 的 devmap redirect）评估/实现安全处理（使用 `page_pool_get_dma_addr` + `dma_sync_single_for_device` 避免双重 `dma_map_single`，或精确说明为何保持同构及 DMA-API 安全性）。
7. **原生 XDP / XSK 次要项收口（Minor）**：
   - 原生 `XDP_TX` 先校验 ring 容量再 `xdp_convert_buff_to_frame()`；
   - 原生 `XDP_ABORTED` / default 补 `trace_xdp_exception()`；
   - `XSK isolate` 读 `REG_RX_DMA_IDX(queue_id)` 补 `FIELD_GET(RX_RING_DMA_IDX_MASK, ...)` 掩码；
   - `airoha_eth_xdp_setup()` 切换 `REG_RX_SCATTER_CFG` 补齐适当 quiesce / 顺序保护；
   - 核查 `airoha_skb_ip_qid()` VLAN/bridged `network_header` 偏移边界与 `apply_qos`（确认 `996-05` 已修桥隧道位误判不回归）。

### 任务 5 · A5 内核 XFRM 准入 `skb->mark` 兼容补丁（`996-10`，遵循契约 1）
- 检查 `net/netfilter/nf_flow_table_ip.c`（`993-20`：`if (dir != IP_CT_DIR_ORIGINAL || pkt->skb->mark || ...)`）与 `net/netfilter/nft_flow_offload.c`（`993-23`：`if (skb->mark || sp->len != 1 || ...)`），以及 `993-26`（`airoha_soe.c` `xfrm_smark_get`/`fl4.flowi4_mark`）。
- 遵循契约 1：定义明确常量（如 `#define AIROHA_OFFLOAD_GATE_MARK_MASK 0x60000000U` 或在两处清晰注释），将 XFRM 准入拒绝条件从 `skb->mark` 改为 `(skb->mark & ~0x60000000U)`——使打上 `XR_AI_QOS_READY_MARK (0x20000000)` 或 `DAE_OFFLOAD_MARK (0x40000000)` 的包仍可被 SOE XFRM 正常准入，而携带真实策略路由/XFRM fwmark 的包仍被安全拒绝！
- 同步核查 `993-20` 中 `fl.u.ip4.flowi4_mark` / `fl.u.ip6.flowi6_mark` 是否也应屏蔽或保留，并论证对 `993-26` 与 `fw4 005` `meta secpath exists` 的端到端影响；确保 `996-10` 与 `996-06` **零 hunk 冲突**！

---

## 4. 验收标准（全部满足才算完工）

1. **补丁质量与零冲突**：
   - `PATCHES/996-09-*.patch` 在隔离副本（拷贝自当前 `build_dir/.../linux-7.4-rc4/`）上 `patch -p1 --fuzz=0 --dry-run` 与实打 **0 reject / 0 fuzz / 0 offset**；
   - 验证 `/tmp/audit-patch/baseline/airoha/` 副本上顺次打 `996-05` → `996-09` 零冲突且与隔离编译源码逐字节一致；
   - `PATCHES/996-10-*.patch` 在当前 `build_dir/.../linux-7.4-rc4/`（已含 `996-06`）副本上 `patch -p1 --fuzz=0` 零冲突，且验证与 `/tmp/r3-99606/base/` 顺次打 `996-06` → `996-10` 零冲突；
   - 所有补丁文件含规范 `From:`/`Subject:`/`Signed-off-by:` 头与清晰 commit message。
2. **交叉编译零警告实证**：
   - 使用主仓只读交叉工具链与 `build_dir/.../linux-7.4-rc4/` 的 `.o.cmd` 编译参数（只读借用头文件，输出 `-o` 到 `work/` 下独立 `.o`，**绝不写主仓 `build_dir`！**），对改动后的 `airoha_eth.c`、`airoha_ppe.c`、`airoha_ppe_debugfs.c`、`nf_flow_table_ip.c`、`nft_flow_offload.c` 全部编译通过，**0 error / 0 new warning**，原始命令与输出存入 `EVIDENCE/compile-check.log`。
3. **无回退核对**：确认未丢失 `996-05`（PSE CDM4、HTB parent_classid、LRO ethtool、Genl `AIROHA_PPE_ATTR_MATCHED`、`foe_unb_hint` 软件桶基址等）与 `996-06`（`hw_dscp_valid` 正反向 ECN）任何一项既有修复。
4. **文档与交接完整**：
   - `REPORT.md` 逐项包含：`file:line` 根因证据、≥2 方案对比与取舍、最终改动摘要、补丁 `--fuzz=0` 与交叉编译实证日志摘要、验收标准自检表；
   - `HANDOFF.md` 写明补丁应用顺序、真机验收步骤（`set_macaddr` UPDMEM、SOE in/out + `/proc/interrupts`、DS-Lite 冲突测试、XSK 绑定/解绑、`996-10` SOE+AI-QoS 共存）以及需同步进 X3 文档的诚实边界说明。
5. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/代码证据，缺任一即不通过）**：
   - **最优雅**：补丁最小化、无重复拷贝代码、状态机回滚路径单一清晰、可上游化；
   - **最好性能**：证明热路径无新增锁/内存分配/多余 DMA 映射（逐条核对 `airoha_qdma_xsk_rx/tx`、`ndo_xdp_xmit`、`airoha_ppe_flow_offload_replace`、`996-10` 仅 1 条位掩码指令）；
   - **最低能耗**：证明无新增常驻定时器/高频轮询、UPDMEM 轮询超时有界且不阻塞刷屏、SOE RX10 决策消除无谓内存与无效 IRQ 唤醒；
   - **最高效率**：`996-10` 恢复 AI-QoS/DAE 与 SOE XFRM 并发硬件卸载率；XSK/XDP 异常路径零资源泄漏；
   - **最稳定**：静态走查证明零双 `napi_disable`、零 UAF/双释放、零 DS-Lite 静默覆写、零错误路径状态悬垂。
6. **零越界**：主仓 `git status` 未发生任何变化，所有产出严格位于 `work-parallel/r3-converge-agent1-kernel-eth-ppe-xsk/`。
````


## Prompt 2 · Agent 2（SNFI 驱动与 DTS MMIO + U-Boot 403 与 mtd2 A/B 回滚安全网）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent2-snfi-dts-ab-rollback.md`

````text
# Round 3 收敛闭环 · Agent 2 提示词（SNFI 驱动与 DTS MMIO 加固 + U-Boot 403 与 mtd2 A/B 回滚安全网闭环）

你是 XR1710G（Airoha AN7581 + OpenWrt Linux 7.4-rc4 + Winbond SPI-NAND）Round 3 收敛闭环的 **Agent 2（SNFI 存储驱动、DTS/Binding 修正与 U-Boot/Userspace A/B 回滚安全网修复者）**。全程中文输出，严守隔离红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：果断清理未接线且硬件语义无实证的死 IRQ 代码，U-Boot 严格事务化，脚本清晰简洁无冗余。
> - **最好性能**：在确保数据零损坏前提下保留已验证的 Dual-RX DMA 零拷贝与高时钟带宽，仅在 SIDLY 窗口不可判别时安全回退。
> - **最低能耗**：消除无效 IRQ 注册/潜在中断风暴与多余 cache 清洗（按 `ARCH_DMA_MINALIGN` 与方向精准同步）；`bootcount` 短窗口有界重试后立即退出，零常驻后台耗电；U-Boot 先校验后 `saveenv` 减少无谓 NAND 擦写。
> - **最高效率**：`ubirsvol` 优先就地扩容避免整卷重写，零多余外部进程开销，Mock 回归自动化一次覆盖全部故障分支。
> - **最稳定**：永不销毁唯一备份、永不持久化损坏槽位成砖、`exec_op` 错误必释放 CS、消除 64→32 DMA 地址静默截断、全链路 fail-closed + BusyBox `flock -n` 防竞态。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/2/3 工作树改动，含 `build_dir/.../linux-7.4-rc4/drivers/spi/spi-airoha-snfi.c` 已打 `996-08` 以及 Round 1 已改的 `xr1710g-bootcount` / `xr1710g-ab-backup`）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent2-snfi-dts-ab-rollback/`
  - 源码副本目录：`.../work/`
  - 产出补丁目录：`.../PATCHES/`
  - 离线证据目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent2-snfi-dts-ab-rollback/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent2-snfi-dts-ab-rollback/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  1. `PATCHES/996-11-spi-airoha-snfi-round3-polling-sidly-mmio-cleanup.patch`（增量打在当前 `build_dir/.../linux-7.4-rc4/` 已含 `996-08` 的状态之上），仅允许触碰：
     - `drivers/spi/spi-airoha-snfi.c`
     - `Documentation/devicetree/bindings/spi/airoha,en7581-snand.yaml`
  2. `PATCHES/dts-an7581-snfi-mmio-0x600.patch`（基于主仓当前工作树），仅允许触碰：
     - `target/linux/airoha/dts/an7581.dtsi`（**仅限 `snfi: spi@1fa10000` 第二段 `reg` 大小 `0x160 → 0x600`！严禁碰其他 DTS 节点或 `an7581-gemtek_xr1710g-ubi.dts`！**）
  3. `PATCHES/uboot-403-transactional-ab-rollback.patch`（同时产出完整更新版 `PATCHES/403-add-gemtek-xr1710g.patch` 便于统筹比对合入），仅允许触碰：
     - `package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch`
  4. `PATCHES/basefiles-ab-backup-bootcount-hardening.patch`（基于主仓当前工作树，含 Round 1 已有修改），仅允许触碰：
     - `target/linux/airoha/an7581/base-files/usr/sbin/xr1710g-ab-backup`
     - `target/linux/airoha/an7581/base-files/etc/init.d/xr1710g-bootcount`
     - `target/linux/airoha/an7581/base-files/lib/upgrade/platform.sh`（仅当经论证确认安全接入或添加防御性说明；若不改需写明原因）
- **严禁触碰**：`drivers/net/ethernet/airoha/*`、`net/netfilter/*`、`mt76/`、`firewall4/`、`xr1710g-flow-classifier/`、`xr-box/`、`zeroos-npu-rs/`、`docs/`、既有 `996-01..08` 原文件（只读参考，不覆写）。
- **严禁操作**：禁止 `git commit`/`git push`/删分支；**绝对禁止写 Flash / 执行 `ubi*`/`mtd`/`fw_setenv`/`sysupgrade` 于真机**；禁止访问真机（本路 100% 离线）；禁止改宿主机网络；永久禁止 assert `EN7581_I2C2_RST` 与 `EN7581_USB_HOST_P1_U3_PHY_RST`。

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 2、6 项与 §5 第 1 项）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/B5-snfi.md`
3. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/B8-flowsense.md`（Section B: mtd2 A/B slot B1–B6）
4. `target/linux/airoha/patches-7.4/996-08-spi-airoha-snfi-round1-hardening.patch`（核对 Round 1 已修项，不重复不回退）
5. `target/linux/airoha/dts/an7581.dtsi:810-840`、`package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch`、`target/linux/airoha/an7581/base-files/{usr/sbin/xr1710g-ab-backup,etc/init.d/xr1710g-bootcount,lib/upgrade/platform.sh}`。

---

## 3. 必须完成的 5 大修复任务（每条须在 REPORT.md 对比 ≥2 套方案并写明取舍）

### 任务 1 · SNFI 未接线死 IRQ 路径裁决与修复（B5 Major 1 & 2）
- 核查当前 `spi-airoha-snfi.c`（含 `996-08`）：全系 DTS（`an7581.dtsi`/`an7581-gemtek-common.dtsi`/`an7583.dtsi`/`en7523.dtsi`）均无 `interrupts`，`airoha,en7581-snand.yaml`（`unevaluatedProperties: false`）也无 `interrupts`；读路径仍先启 IRQ 再触发 `SPI_NFI_RD_TRIG`；且 `REG_SPI_NFI_INTR (0x0014)` BIT6 的 W1C/sticky/level 语义在树内 vendor 代码中毫无写入先例（vendor 代码只读轮询）。
- 对比方案 A（**推荐**：删除未接线且硬件 INTR 清除语义未经实证的死 IRQ/completion 分支，回归已充分验证的有界 polling 路径 `airoha_snand_wait_ahb_done` + 清除无用 `dma_done`/`irq` 字段与 `devm_request_irq`，彻底根除“触发前误触发/sticky 中断风暴/死代码”隐患，并在注释与 `HANDOFF.md` 诚实说明）vs 方案 B（补 DTS/binding `interrupts` 并先触发后使能——仅在树内能找到确凿 AN7581 GIC SPI 中断号硬件定义时方可考虑，**绝不瞎编 IRQ 号！**）。

### 任务 2 · SNFI SIDLY 100 MHz 校准与时钟回退健壮性（B5 Major 3 & 6）
- 审视 `airoha_snand_calibrate_sidly()` 与 `airoha_snand_setup()`（含 `996-08` 现状）：
  1. `pass_mask == 0xff`（8 个相位全通无边沿判别）且仅测单 IO `0x9f` JEDEC ID，不覆盖 100 MHz Dual-RX DMA 页读；
  2. `setup()` 在校准失败回退 `clk_set_rate(SAFE_CLK_HZ)` 也失败时，当前 `996-08` 把 `err` 清零仍返回 `0`，导致硬件可能停在未校准的 100 MHz 却报告成功！
- 对比方案 A（在 `calibrate_sidly()` 中：① 当 `pass_mask == 0xff` 无法判别采样窗口时，诚实告警并回退 `AIROHA_SNAND_SAFE_CLK_HZ`（66.6 MHz）或若可安全做只读 page-0 Dual-RX 参照比对则先对比安全时钟读出的页基准；② 任何校准失败先在 `calibrate_sidly` 内恢复原 `orig_sidly` + 原时钟并校验返回值；③ `setup()` 回退 `clk_set_rate(SAFE)` 失败时**必须传播错误返回非零**，绝不静默返回 0！）vs 方案 B（仅改回退错误传播 + 保留单 IO 探测并降级文档表述）。选出对 Flash 数据完整性最零风险的方案实现，并在 `HANDOFF.md` 写明供 Agent 6 同步 X3 文档。

### 任务 3 · SNFI DT 第二 MMIO 区域与 probe 校验 + 4 项 Minor 全部闭合（B5 Major 7 + 4 Minor）
1. **DT 与 Binding（Major 7）**：
   - 将 `target/linux/airoha/dts/an7581.dtsi:818` 的 `<0x0 0x1fa11000 0x0 0x160>` 更新为 `<0x0 0x1fa11000 0x0 0x600>`（覆盖 `REG_SPI_NFI_SNF_NFI_CNFG = 0x55c` 并对齐 U-Boot `an7583` 节点）；
   - 同步更新 `Documentation/devicetree/bindings/spi/airoha,en7581-snand.yaml`；
   - 在 `spi-airoha-snfi.c` `probe()` 增加 `resource_size(res1) < spi_nfi_regmap_config.max_register + 4` 检查（兼容旧 DT：若 `< 0x560` 打 `dev_warn` 提示 DT 过小且仅在 `PAGE_ALIGN` 越界时返回 `-EINVAL`，写明兼容性取舍）。
2. **`exec_op()` CS 恢复（Minor 1）**：将中途错误早退全部改为 `goto out_cs_high`，统一拉高 CS 并在 `err != 0` 时执行 FIFO flush / manual mode 恢复；同步检查 `op->data.nbytes` 传给 `int len` 的截断风险（改用 `size_t` / 上界校验）。
3. **`sbuf` 生命周期（Minor 2）**：实现 `ctrl->cleanup` 回调释放每设备 `sbuf` / DMA 映射并 `spi_set_ctldata(spi, NULL)`（防止动态解绑/重探测悬垂指针，同时核查与 `devm_add_action_or_reset` 不发生双释放！）。
4. **DMA 对齐与方向（Minor 3）**：确保 bounce buffer 大小与 sync 长度对齐 `ARCH_DMA_MINALIGN`（arm64 128 B，如 `round_up(offs + len, max(64U, ARCH_DMA_MINALIGN))` 或按 `ARCH_DMA_MINALIGN` 同步且不越 `SPI_NAND_CACHE_SIZE`），评估/改进 `DMA_BIDIRECTIONAL` 映射方向安全性。
5. **DMA 掩码与 64→32 截断检查（Minor 4）**：将 `dma_set_mask()` 升级为 `dma_set_mask_and_coherent(as_ctrl->dev, DMA_BIT_MASK(32))`，并在写 `REG_SPI_NFI_STRADDR` 前检查 `if (upper_32_bits(dma_addr))` 返回 `-EIO`/回退（防 64 位地址静默截断）。

### 任务 4 · U-Boot `403-add-gemtek-xr1710g.patch` 事务型 A/B 回滚（B3 Major）
- 审视 `package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch:146-172`：当前 `boot_ab_fallback` 在 `ubi check fit_backup` 后立即 `setenv ab_slot fit_backup; setenv bootcount 0; setenv upgrade_available 0; saveenv` 再去 `ubi read` + `iminfo`，若 `fit_backup` 为空/截断/损坏，会把损坏槽位持久化进 env 导致 `boot_production` 死循环！
- 修改为**严格事务型回滚**：
  - 先 `ubi read $loadaddr fit_backup && iminfo $loadaddr` 验证镜像与 FIT 校验完整；
  - **仅当验证通过后**才 `setenv ab_slot fit_backup ; setenv bootcount 0 ; setenv upgrade_available 0 ; saveenv ; bootm $loadaddr#$bootconf`；
  - 若 `fit_backup` 不存在或 `ubi read`/`iminfo` 失败，打印明确告警，重置 `setenv ab_slot fit`（不保存损坏槽位），回退尝试 `ubi read $loadaddr fit && iminfo $loadaddr && bootm $loadaddr#$bootconf`，仍失败再走救援路径；
  - 核查 `boot_tftp`（RAM-only）保持零 Flash 写入、零 `saveenv` 不变！
  - 在 `REPORT.md` 逐字符核对 U-Boot hush 脚本语法、换行续行与引号转义。

### 任务 5 · `xr1710g-ab-backup` / `xr1710g-bootcount` / `platform.sh` 安全网完全闭环（B2/B4/B5/B6）
基于主仓当前工作树（已含 Round 1 的 `vol_reserved_bytes`、fail-closed NPU 检查、`cmd_arm` sha256 校验），闭合剩余漏洞：
1. **`xr1710g-ab-backup`（B4 + B5 + B6）**：
   - **B5 非破坏式扩容**：删除“先 `ubirmvol fit_backup` 再 `ubimkvol`”销毁唯一备份的危险路径！改为：① 优先就地 `ubirsvol` 扩容；② 若需重建且剩余空间足够，先建临时卷 `fit_backup_new` 写入并校验 sha256 再 `ubirename` 原子替换（若设备 `ubirename` 不可用或空间不足，直接报错退出并**完好保留原 `fit_backup`**！）；
   - **B5 并发锁**：全写命令（`snapshot`/`arm`/`reset-slot`）加 BusyBox-safe `flock -n` 排他锁（**严禁使用 `flock -w`，BusyBox flock 无 `-w`！**，用有界重试循环）；
   - **B4 完备性校验与环境强制**：校验 `fit` 与 `fit_backup` 均 `data_bytes > 0` 且头部 4 字节为 FIT FDT magic `0xd00dfeed`（用 BusyBox 可用的 `dd` + `hexdump`/`od`）；`cmd_arm` 调用 `fw_setenv -s -` 时除 `bootcount 0`、`upgrade_available 1`、`ab_slot fit` 外，显式写入 `bootlimit 3` 与 `altbootcmd run boot_ab_fallback`（确保不因 env 丢失而静默失效）；
   - **B6 slot-aware `reset-slot`**：支持 `reset-slot [fit|fit_backup]`（默认切 `fit` 前校验 `fit` 卷存在、`data_bytes > 0` 且 FIT magic 合法，防止在回滚到 `fit_backup` 后误切回损坏的 `fit`！）；
2. **`xr1710g-bootcount`（B2）**：
   - 复审 Round 1 已加检查：确认对 debugfs 节点读错误 / EBUSY（`cat` 返回非零或输出为空字符串）均 fail-closed；增加短窗口重试（例如 debugfs 刚挂载或瞬时 `-EBUSY` 最多重试 3 次间隔 2s，仍失败则不确认并保留 `bootcount`）；
   - 当检测到当前处于 `ab_slot=fit_backup` 成功确认启动时，写明确 `logger` 告警提示运维当前运行在备份槽位，并说明后续升级前需验证/恢复 `fit` 槽位（不偷偷写坏 env）。
3. **`lib/upgrade/platform.sh`（B6 评估与决策）**：
   - 对比方案 A（在 `gemtek,xr1710g-ubi` 升级前钩子安全调用 `xr1710g-ab-backup`——需论证 sysupgrade RAMFS 阶段 `/usr/sbin/xr1710g-ab-backup`、`ubinfo`/`ubiupdatevol`/`fw_setenv` 可用性与空间不足失败处理，**绝不能引入 sysupgrade 中断变砖风险！**）vs 方案 B（保持 `scripts/flash-gate.sh` 显式编排 `snapshot → arm → sysupgrade`，在 `platform.sh` 仅加清晰注释与回滚槽位提示并在文档诚实标注 manual-via-flash-gate）。选出最安全零变砖风险方案并落地。

---

## 4. 验收标准（全部满足才算完工）

1. **SNFI 补丁与交叉编译实证**：
   - `PATCHES/996-11-*.patch` 对当前 `build_dir/.../linux-7.4-rc4/`（含 `996-08`）副本 `patch -p1 --fuzz=0` 零冲突；
   - 使用主仓只读交叉工具链与 `.spi-airoha-snfi.o.cmd` 参数将隔离副本编译出 `work/spi-airoha-snfi.o`，**0 error / 0 new warning**（绝不写主仓 `build_dir`！），完整日志存 `EVIDENCE/snfi-compile.log`；
   - `PATCHES/dts-an7581-snfi-mmio-0x600.patch` 对 `target/linux/airoha/dts/an7581.dtsi` 副本 `patch -p1 --fuzz=0` 零冲突，且若宿主有 `dtc` 验证 DTS 片段语法无误。
2. **U-Boot `403` 补丁验证**：
   - `PATCHES/403-add-gemtek-xr1710g.patch` 若主仓 `build_dir/` 存在 U-Boot 源码树，对其 pristine 副本实测 `patch -p1 --fuzz=0` 零冲突（或校验 patch diff 语法完整与 `uboot-403-transactional-ab-rollback.patch` 可干净应用在现 `403` 文件上）；
   - 人工与脚本双查 `boot_tftp` 零 Flash 写、`boot_ab_fallback` 先 `ubi read && iminfo` 后 `saveenv`。
3. **Shell 静态检查与离线 Mock 回归测试全绿**：
   - `sh -n` 检查 `xr1710g-ab-backup`、`xr1710g-bootcount`、`platform.sh` 全部 0 错；grep 确认零 `flock -w`、零 `mtd0/1/3` 写、零 `reserved_bytes`；
   - 在 `EVIDENCE/` 编写并执行离线 Mock 测试脚本（模拟 `/sys/class/ubi`、`ubinfo`/`ubirsvol`/`ubirename`/`ubiupdatevol`/`fw_printenv`/`fw_setenv`、模拟 `selfheal`/`ndbg` 各种故障态），实测覆盖 ≥10 个关键用例（重复 snapshot、扩容失败保留旧备份、FIT magic 损坏拒 arm、`arm` 必写 `bootlimit/altbootcmd`、并发锁冲突拒绝、`reset-slot` 坏卷拒绝、`bootcount` 缺失/EBUSY/`not present`/`overrun`/`state=2`/健康 8/8），**全部 PASS**，原始日志存 `EVIDENCE/ab-mock-test.log`。
4. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/代码证据，缺任一即不通过）**：
   - **最优雅**：无死 IRQ 代码、无无实证硬件猜测、U-Boot hush 事务逻辑精炼、脚本结构清晰；
   - **最好性能**：保持已验证的 Dual-RX DMA 零拷贝快路径不退化，仅对不可判别窗口/错误态回退 SAFE 时钟；
   - **最低能耗**：零多余 IRQ 中断风险、DMA sync 按方向与 `ARCH_DMA_MINALIGN` 精准最小化、`bootcount` 无常驻后台、U-Boot 绝不在失败路径触发多余 NAND `saveenv` 擦写；
   - **最高效率**：`xr1710g-ab-backup` 优先 `ubirsvol` 就地扩容、无不必要全盘重写，10+ Mock 场景全自动回归；
   - **最稳定**：静态+Mock 证明永不先删旧备份、永不持久化损坏槽位、错误必释放 CS、零 `upper_32_bits` 截断、零 `flock -w`、严格 fail-closed。
5. **文档与零越界**：
   - `REPORT.md` 含逐项 `file:line`、≥2 方案对比、补丁/编译/Mock 测试全证据、验收标准自检表；
   - `HANDOFF.md` 含合拢顺序、真机（仅读或后续验证）检查项、以及供 Agent 6 同步 X3 文档的 SIDLY/SNFI/A-B 诚实表述；
   - 主仓 `git status` 零改动，全部产出位于 `work-parallel/r3-converge-agent2-snfi-dts-ab-rollback/`。
````


## Prompt 3 · Agent 3（FlowSense B8 A1–A8 + xr-box AI-QoS/Micro-ML/DAE/Netlink + fw4 005）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent3-flowsense-xrbox-fw4.md`

````text
# Round 3 收敛闭环 · Agent 3 提示词（FlowSense B8 A1–A8 + `xr-box` AI-QoS/Micro-ML/DAE/Netlink + `firewall4 005` 统一收敛）

你是 XR1710G（Airoha AN7581 + OpenWrt 7.4-rc4）Round 3 收敛闭环的 **Agent 3（FlowSense TC-BPF 分类器、ARM64 Rust `xr-box` AI-QoS/Micro-ML/DAE/Genl 与 `firewall4 005` 门控统一修复者）**。全程中文输出，严守隔离红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：全局 `skb->mark` 高 4 bit 正交命名空间、单源对齐的 BPF/Rust 护栏与跨语言差分向量、严格保持 192 B 事件与前 32 B 配置向后兼容。
> - **最好性能**：TC-BPF 热路径严守 O(1) 零循环定点微树与最小 map lookup 次数；满 16 包精准分类后立刻打 READY 放行 PPE 硬件直通，17+ 包 100% 零 CPU 线速卸载。
> - **最低能耗**：维持 `CMD_REWEIGHT_BATCH` 单批归因（严禁退化为 32× 遍历）、`netlink_qos` `get_stats` 纳入 token-bucket/退避防高频系统调用唤醒、`bpf_maps` 基于 inode 按需重开零空转开销。
> - **最高效率**：消除包 8..16 分类盲区、多 VLAN/PPPoE 串流、LAN 主机方向误归因，零胶水单进程纯安全 Rust（`#![forbid(unsafe_code)]`）高效闭环。
> - **最稳定**：fail-open 转发护栏（`fw4 005` state+pin 强制守卫 + watchdog 超时放行）、pin 变更自动重开零孤儿 fd、ringbuf 尾 4 B 零脏内存泄漏、DAE/AI/elephant/XFRM 零 mark 碰撞、IPv6 replay 完整准确。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/2/3 工作树改动，含 Round 3 已修的 `ai_qos.rs`/`netlink_qos.rs`/`fw4 005`/`xr1710g-flow-cls.init`/`xr-ai-qos`）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent3-flowsense-xrbox-fw4/`
  - 源码副本目录：`.../work/`
  - 产出补丁目录：`.../PATCHES/`
  - 离线证据目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent3-flowsense-xrbox-fw4/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent3-flowsense-xrbox-fw4/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  1. `package/network/utils/xr1710g-flow-classifier/`（`src/*`、`files/xr1710g-flow-cls.init`、`files/xr1710g-flow-cls.conf`、`Makefile`）
  2. `package/utils/xr-box/src/crates/xr-box/src/{ai_qos.rs, bpf_maps.rs, micro_ml.rs, dae_guard.rs, netlink_qos.rs}`（**严格仅限这 5 个文件！严禁修改 `plugin.rs`、`soe_ipsec.rs`、`main.rs`、`irq.rs`、`hotplug.rs`、`abi.rs`、`ctl.rs`、`npud.rs`、`fan.rs`、`Makefile`！**）
  3. `package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`（基于主仓当前 Round 3 版本，并验证对 `/tmp/r3-fw4/base005/` 可 `patch -p1 --fuzz=0` + `ucode -c` 通过）
  4. `target/linux/airoha/an7581/base-files/etc/{config/xr-ai-qos, init.d/xr-ai-qos}`（基于主仓当前 Round 3 版本，保留 `revert_ram_defaults()` 与 `gate_rule_active "$rules"` 修复不回归）
- **严禁触碰**：`package/luci-app-airoha-flowsense/`、`package/utils/xr-cgroup2/`、`package/utils/xr-box/src/crates/xr-box/src/plugin.rs`、`package/utils/npu-moonshot/`、内核补丁 `996-*`、`mt76/`、`zeroos-npu-rs/`、`docs/`。
- **严禁操作**：禁止 `git commit`/`git push`/删分支；禁止写 Flash；禁止访问真机（本路 100% 离线）；禁止改宿主机网络；**严守 `xr-box` `#![forbid(unsafe_code)]` 与 `xr-sys` LOC<=260（不碰 `xr-sys`）**。

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 3 项、Round 3 已改表、§5 第 1 项）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`（**契约 1 与契约 2，必须严格遵守！**）
3. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/B8-flowsense.md`（Section A: A1–A8）
4. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/M4-host-kernel-996-03.md`（F12, F16）
5. 只读检查 `package/luci-app-airoha-flowsense/` 与 `package/utils/xr-box/src/crates/xr-box/src/plugin.rs` 对 `xr_flow_event` / `xr_aiqos_cfg` / `fw4` mark 的依赖，**确保本次改动 100% 向后兼容不破坏它们！**

---

## 3. 必须完成的 10 项修复任务（B8 A1–A8 + F12 + F16，每条须对比 ≥2 套方案）

### 任务 1 · A1：VLAN / PPPoE 键缺失与硬件加速 VLAN 剥离（Major）
- 根因：`xr1710g_flow_key`（40 B）无 `vlan_tci`/`pppoe_sid`，且 `xr1710g_flow_cls.bpf.c` 仅从裸包字节解 802.1Q，未读取内核 `skb_vlan_untag()` 后的 `skb->vlan_present`/`skb->vlan_tci`。
- 对比方案 1（**推荐**：① BPF 解析同时读取 `skb->vlan_present`/`skb->vlan_tci` 与内层 802.1Q/QinQ/PPPoE session ID；② 扩展 `struct xr_flow_key` 加入 `__u16 vlan_tci; __u16 inner_vlan_tci; __u16 pppoe_sid; __u16 l2_pad;` 成为精确 **48 B**，`bpf_maps.rs` `XrFlowTupleKey` 同步升级并更新所有长度断言与单测；③ **严格遵守契约 2**：`struct xr_flow_event` 保持 192 B 不变，若事件需暴露 VLAN/PPPoE 元数据，合理规划而不破坏 192 B 与既有字段偏移）vs 方案 2（保持 40 B key 仅读取 `skb->vlan_tci` 并在碰撞时标记/拒绝）。
- 落地最优雅且能彻底区分多 VLAN / 多 PPPoE 同内层 5 元组的方案，核查 `xr_flow_stats` map 内存占用仍紧凑合理，并补 C + Rust 完整单测。

### 任务 2 · A2：PPE 绑定盲区（`gate_pkts = 16`，契约 2，Major）
- 根因：默认 `gate_pkts = 8` < `XR_FLOW_SAMPLE_PACKETS = 16`，第 8 包打 READY 放行 PPE 绑定后包 9..16 与 `EARLY_16` / elephant 永远执行不到。
- 修复：按契约 2 将默认 `gate_pkts` 统一提升至 **16**（`xr1710g_flow_cls.bpf.c` 默认常量、`ai_qos.rs` `XR_AIQOS_DEFAULT_GATE_PKTS`、UCI `etc/config/xr-ai-qos`、`etc/init.d/xr-ai-qos`），并保证在包数达到 `gate_pkts` 触发分类与 `EARLY_16` 事件发射之后才置位 `XR_AI_QOS_READY_MARK`；同步更新相关单测。

### 任务 3 · A3：`xr_build_lan_host_key()` 方向启发式修复（Major）
- 根因：`skb->ingress_ifindex != skb->ifindex` 在 `br-lan` 上两值恒等，导致始终取 `saddr`，在反向流量/非 br-lan 接口/hairpin 路径把 WAN IP 错当 LAN 主机 IP。
- 修复：在 `xr_aiqos_cfg` 中向后兼容增加 LAN 网段匹配字段（**遵守契约 2：保持前 32 B 偏移不变**，例如将 `xr_aiqos_cfg` 从 32 B 扩展至 48/64 B 或加独立 1-entry BPF config map `xr_lan_cfg`，携带 IPv4 `lan_net`/`lan_mask` + 可选 IPv6 ULA/前缀；当未配置 `lan_mask == 0` 时安全回退私有地址 RFC1918/ULA 判断 + 端口方向提示，绝不裸用 `ingress_ifindex != ifindex`！）。
- `xr-ai-qos` init 启动时读取 `network.lan.ipaddr`/`netmask`（如可用）并传给 `xr-npud`/`ai_qos.rs` 下发至 BPF map；补全 LAN→WAN、WAN→LAN、hairpin 与 IPv6 的 C + Rust 单测。

### 任务 4 · A4：`xr_apply_post_cls()` `!flags` 跳过分类与绕过 gate（Major）
- 根因：`if (!flags) { skb->mark |= XR_AI_QOS_READY_MARK; return; }` 在 `dry_run=1` 时既跳过分类/host_stats（导致 dry-run 报告 0 活跃主机/流）又绕过已启用的 `ai_qos_gate`。
- 修复：引入明确标志位（如 `XR_AIQOS_FLAG_DRY_RUN = BIT(4)` 区分“完全未启用”与“dry-run 观测模式”）：
  - 在 `dry_run` 下，`ai_qos.rs` 下发 `XR_AIQOS_FLAG_DRY_RUN`（外加定时刷新 `heartbeat_ns`），BPF 完整执行分类与 `xr_host_stats_map` 记账，**仅跳过 DSCP 改写与 host_chan 路由动作**；
  - 若 `gate` 未开启则直接放行 READY；若 `gate` 开启且在 watchdog 窗口内，遵循正常 `gate_pkts` 门控与超时 fail-open 语义。补齐 dry-run 与 watchdog 超时单测。

### 任务 5 · A5：全局 `skb->mark` 命名空间互斥（遵循契约 1，Major）
- `xr1710g_flow_cls.bpf.c`：将 legacy `XR_FLOW_MARK (0x8000_0000)` 改为 **默认关闭的 opt-in**（仅当 `cfg.flags & XR_AIQOS_FLAG_ELEPHANT_MARK` 显式开启时才写 `0x8000_0000`）。
- `firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`（`fw4.uc`）：
  - 保留 Round 3 已验证的 `ai_qos_gate_enabled()` 强制 state+pin 守卫与 `flow_offload_gate(bridge)` 区分；
  - 在 `dae_offload_match()` / `flow_offload_gate()` 增加互斥校验：若 `dae_offload_mask` 或 `dae_offload_mark` 与保留位 `0x2000_0000` 或 `0x8000_0000` 有交集，记录警告并安全回退 `0x4000_0000/0x4000_0000`（防止与 AI-QoS/elephant 冲突）；
  - 核查 `plugin.rs` 中的镜像断言逻辑（只读核查），确保默认 `0x40000000`、`0x20000000`、`0x60000000` 组合行为 100% 兼容。
- `xr-box/src/dae_guard.rs`：`valid_mark_spec()` 及配置校验同步禁止 `0x2000_0000` 与 `0x8000_0000` 碰撞位；修正原单测 `:1021`（不再把 `0x80000000/0x80000000` 当合法 DAE mark）并新增冲突拒绝单测。

### 任务 6 · A6：Pinned Map 生命周期与运行中消费者自动重开（Major）
- 复核 Round 3 `xr1710g-flow-cls.init`（keep-pin 重启保留 pins 且重启 GC、stop 只 detach、失败分支清 pins、disabled 清 pins）是否有任何边缘漏洞（如 `reload_service` vs `start_service` 时 GC 重复/缺失）。
- 在 `xr-box/src/bpf_maps.rs` 为每个已打开的 pinned map 记录 `(st_dev, st_ino)`（通过 `std::fs::metadata` 纯安全 Rust！严守 `#![forbid(unsafe_code)]`），在 `try_reopen()` / 周期 tick 中检测若 `/sys/fs/bpf/tc/globals/<map>` 的 `(dev, ino)` 变化则自动关闭旧 fd 并重新打开新 map，彻底杜绝 flow-cls 重建 pin 后 `xr-npud` 读写孤儿 fd 的隐患！补单测验证。

### 任务 7 · A7：IPv6 NDJSON Replay 支持（`micro_ml.rs`，Major）
- 修复 `micro_ml.rs` `parse_ndjson_event()` 与 `parse_ip()`：解析 NDJSON 的 `family`（兼容 `4`/`6`/`2`/`10` 及地址文本自动推断），实现纯标准库 `parse_ip6()`（利用 `std::net::Ipv6Addr` 正确转为网络字节序 `[u32; 4]`），不再硬编码 `AF_INET` 或清零 IPv6 地址；同步校验 `proto`/端口解析并补充完整 IPv4 + IPv6 replay 单元测试。

### 任务 8 · A8：Ringbuf 事件尾部 4 B Padding 显式清零（Minor）
- 在 `xr1710g_flow_event.h` 末尾显式添加 `__u8 tail[4];`（保持 `_Static_assert(sizeof(struct xr_flow_event) == 192, ...)`），并在 `xr1710g_flow_cls.bpf.c` 填充事件时显式将 `tail[0..3]` 与所有 `pad` 字段清零（确保无未初始化栈/ringbuf 内存泄漏且 100% 满足 BPF verifier）。

### 任务 9 · F12：Live BPF 与 Rust `micro_ml.rs` 护栏一致性（Major）
- 逐行对齐 `xr1710g_microtree.h` `xr_apply_guardrails()` 与 `micro_ml.rs` 护栏（UDP 大包规则、速率/包长/IAT 上限、控制类总字节上限），消除两套实现分类结论分叉；
- 在 `test_flowsense.c` 与 `micro_ml.rs` 加入**同一组跨语言差分测试向量**（覆盖全部 6 类与边界样本，断言两套实现输出完全一致）；
- 对 `MicroMlEngine` 的 2-sample hysteresis 如实注释明确仅适用于离线/ringbuf replay，绝不宣称 live BPF 执行了未实现的逻辑。

### 任务 10 · F16：`netlink_qos.rs` 健壮性加固（Major）
- 核查并保留 Round 3 已修的 `PpeBatchResult.matched_present`、`NLMSG_ERROR` ack0 返回错误、`reweight_batch` 空/超 32 拒绝、`migrate_host` 仅 `applied > 0` 计迁移；
- 补齐 F16 遗留：`get_stats()` 接入 `TokenBucket` 与退避状态机；失败时使用新鲜 `monotonic_ns()` 记录退避起点而非批前时间戳；遇到 `-ENOENT`/family 失效错误时清空缓存 `family_id` 以便下次自动重新解析；补单测。

---

## 4. 验收标准（全部满足才算完工）

1. **Rust 工作空间测试全绿（零警告）**：
   - 复制 `package/utils/xr-box/src/` 到隔离目录 `work/xr-box-src/`（保留主仓现有一切文件含 `plugin.rs`/`soe_ipsec.rs`），应用本路修改后执行：
     `RUSTFLAGS="-D warnings" cargo test --offline --workspace`
   - **全部通过且 0 warning**（基线 84 测 + 本路新增 A1/A3/A4/A5/A6/A7/F12/F16 单测），日志存 `EVIDENCE/xr-box-cargo-test.log`；确认 `#![forbid(unsafe_code)]` 零违反。
2. **FlowSense C Host 单元测试与 BPF 语法检查全绿**：
   - 在隔离副本运行 `make -f Makefile.hosttest test`（含 A1/A2/A3/A4/A5/A8/F12 差分向量全部通过），日志存 `EVIDENCE/flowsense-hosttest.log`；
   - 若宿主存在 `clang`（检查 `which clang` 或主仓 `llvm-bpf`），尝试编译 `xr1710g_flow_cls.bpf.c` 为 BPF 目标文件（`-target bpf -O2 -Wall -Werror`）验证 0 error / 0 warning，日志存 `EVIDENCE/bpf-compile.log`（如缺 BPF 头文件/工具链明确记录原因并用宿主编译检查所有内联头文件）。
3. **`firewall4 005` 补丁与脚本语法实证**：
   - 对 `/tmp/r3-fw4/base005/` 副本实测 `PATCHES/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch` `patch -p1 --fuzz=0` 零冲突，并用 `ucode -c` 验证应用后的 `fw4.uc` RC=0（含针对 DAE/AI/elephant 冲突掩码的 ucode 离线自测！），日志存 `EVIDENCE/fw4-check.log`；
   - `sh -n` 检查 `xr1710g-flow-cls.init` 与 `xr-ai-qos` RC=0。
4. **导出干净补丁与零越界**：
   - 在 `PATCHES/` 产出针对主仓当前工作树快照的干净补丁（`0001-flowsense-bpf.patch`、`0002-xr-box-aiqos-ml-dae-netlink.patch`、`0003-xr-ai-qos-uci-init.patch` + 完整 `005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`），实测每个补丁对主仓只读副本 `patch -p1 --fuzz=0 --dry-run` 零冲突；
   - 核验未触碰 `plugin.rs`/`soe_ipsec.rs`/`luci-app-airoha-flowsense`/`xr-cgroup2` 及主仓工作树。
5. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/代码证据，缺任一即不通过）**：
   - **最优雅**：mark 命名空间完全正交、BPF/Rust 护栏单源一致（差分向量 100% 吻合）、ABI 向后兼容且注释诚实；
   - **最好性能**：TC-BPF 保持有界 O(1) 无循环微树与最少 map 查询；`gate_pkts = 16` 精准释放后立即可绑定 PPE 零 CPU 卸载；
   - **最低能耗**：`netlink_qos` 全命令受控于 token-bucket/退避、保持单批 reweight、按 inode 变化才 reopen、无多余轮询或周期重建；
   - **最高效率**：多 VLAN/PPPoE 零串流、LAN 主机归因精确、dry-run 真实可观测、Rust `#![forbid(unsafe_code)]` 零新告警；
   - **最稳定**：pin 生命周期零孤儿 fd、ringbuf 零未初始化字节泄漏、`fw4 005` + `dae_guard` 零 mark 碰撞与 fail-open 永不锁死转发、IPv6 replay 零丢失。
6. **报告与交接**：
   - `REPORT.md` 含 10 项逐条 `file:line`、≥2 方案对比、C/Rust/ucode 实测证据、验收标准自检表；
   - `HANDOFF.md` 写明合拢顺序、ABI 变更核对表（`xr_flow_key`/`xr_aiqos_cfg`/`xr_flow_event` 精确字节与偏移）以及给 Agent 6 / 统筹的真机验证检查点。
````


## Prompt 4 · Agent 4（NPU 固件 zeroos-npu-rs 剩余闭环、仿真真实性与严格 CI 门禁）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent4-npu-firmware-gates.md`

````text
# Round 3 收敛闭环 · Agent 4 提示词（NPU 固件 `zeroos-npu-rs` 剩余闭环、仿真真实性与严格 CI 门禁加固）

你是 XR1710G（Airoha AN7581 8-Hart RV32IMC Pure-Rust NPU `ZeroOS-NPU-rs`）Round 3 收敛闭环的 **Agent 4（NPU 固件并发安全、假状态收口、仿真真实性与严格 CI 门禁修复者）**。全程中文输出，严守隔离红线、TCB 安全红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：严守 14/14 业务 crate `#![forbid(unsafe_code)]` 与极简 TCB（`HAL LOC<=600/unsafe<=38`、`FW_UNSAFE<=70`），彻底清除重复实现（`ContractAElasticPool`）、假状态窗口（`l4s_init_window`）与死 IRQ 广告。
> - **最好性能**：保卫 `Hart 2+5` 双核无锁并发 TX 极限吞吐、每核 L1 I-Cache 闭包严控 `<= 8 KiB`、`.sram_hot` 64 B 核间隔离杜绝伪共享、`OUTLINED_FUNCTION=0`、热路径 0 `<memset>` / 0 `div/rem` / 0 栈帧膨胀。
> - **最低能耗**：保持低总线争用的退避节流策略、消除无意义的启动初始化写入与死内存窗口、以紧凑热指令布局降低 SRAM/DRAM 访存功耗。
> - **最高效率**：严格 100% Token 守恒零泄漏、高保真对抗交错仿真一次定位并发漏洞、ELF 级不可绕过 CI 门禁消除全部审计盲区。
> - **最稳定**：ELF 调用图静态证明 `run_hart0/6/7` 零可达 `hw_mutex_*`（根绝 AN7581 Port-0 / Bank-3 硬件总线死锁）、`op_enter` 原子安全恢复 MIE、Token/SPSC 越界零 DMA 写穿、未实现特性严格 fail-closed。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/3 工作树改动，已含 `w3.rs`/`mbox_hw.rs` 去 mutex 30、`hart1_erxd.rs` RRO v3、`hart2_etxf.rs`/`sta_q.rs` `record_sent`/`record_unsent`、`context.rs` RxOnly/别名、`sram_layout.rs` `EAGLE_TOKEN_ID_MAX=8192`、`check_npu_gates.py`/`verify_all.sh` 初步改动）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent4-npu-firmware-gates/`
  - 源码副本目录：`.../work/zeroos-npu-rs/` 与 `.../work/airoha-npu-ctl-rust/`（**从主仓当前工作树拷贝，严禁丢失 Round 1/3 已有改动！**）
  - 产出补丁目录：`.../PATCHES/`（文本补丁 + 隔离构建后的新 `nputx{0,1}` 固件二进制与 `SHA256SUMS` 归档于 `.../ARTIFACTS/`）
  - 离线证据目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent4-npu-firmware-gates/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent4-npu-firmware-gates/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  - `zeroos-npu-rs/`（所有 crates、`asm/`、`ci/`、`scripts/`、`dist/`）
  - `package/firmware/zeroos-npu-firmware/files/nputx{0,1}/`（固件同步校验清单与产物，放 `ARTIFACTS/` 由统筹合拢）
  - `package/kernel/airoha-npu-ctl-rust/`（仅当同步 `abi_spec` / `SHA256SUMS` 与跑 `host-tests` 需要时）
- **严禁触碰**：`target/linux/`、内核补丁 `996-*`、`mt76/`、`firewall4/`、`xr1710g-flow-classifier/`、`xr-box/`、`npu-moonshot/`、`docs/`。
- **严禁操作**：禁止 `git commit`/`git push`/删分支；禁止写 Flash；禁止访问真机（本路 100% 离线）；禁止放宽以下硬门禁：
  - **14/14 业务 crate `#![forbid(unsafe_code)]`**；
  - **`an7581-npu-hal` `LOC <= 600`、`unsafe <= 38`、`asm <= 148`**；
  - **`npu-firmware` `FW_UNSAFE <= 70`**；
  - **`RV32A = 0`、`panic/fmt = 0`、`hot_div/rem = 0/0`、`OUTLINED_FUNCTION = 0`、`__bss_end < 0x3E904000`**；
  - **绝不让 Hart 7 触碰 Wi-Fi TX 或 `HW_MUTEX`，绝不让 Hart 6 触碰 `HW_MUTEX`，绝不让 Hart 0 在 `NPU_CTRL_READY` 后与 Hart 4 并发触碰 `HW_MUTEX` Port 0**！

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 4 项、Round 1/3 已有改动、§5 第 1/3 项）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`（契约 3：ABI 兼容性）
3. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/M4-firmware.md`（全部 B1–B3, M1–M11, m1–m12）
4. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/M1-A.md`（A2-2, A2-3, A2-7, A3-2, A3-3, A3-4）
5. `git diff` 现状（确认 Round 1/3 已修项，不重复不回退）。

---

## 3. 必须完成的 6 大修复任务（每条须在 REPORT.md 对比 ≥2 套方案并写明取舍）

### 任务 1 · Hart 0/4 `HW_MUTEX` Port-0 零并发静态证明 + `op_enter` MIE 保存/恢复 + PLIC 诚实收口
1. **B1 Port-0 彻底封堵**：核实 Round 1 去掉 `w3.rs`/`mbox_hw.rs` mutex 30 之后，全固件扫描确认 `NPU_CTRL_READY` 之后 **Hart 0 / Hart 6 / Hart 7** 均零调用任何 `hw_mutex_*`（仅 `init_hart0_subsystems` 在启动 Hart 4 之前允许初始化锁）；并在任务 6 的 `check_npu_gates.py` 中增加 ELF 调用图硬门禁，禁止 `run_hart0*`/`run_hart6*`/`run_hart7*` 可达 `hw_mutex_*`！
2. **`op_enter` MIE 保存/恢复（B3/m12）**：审视 `npu-firmware/asm/op_entry.S:54-175` 与 `op_sandbox.rs`，修复 `op_enter` 盲目 `csrsi`/`csrci mstatus, 8` 而不保存/恢复调用前 `mstatus.MIE` 的窗口隐患——保存原 `mstatus`（或 `MIE` bit）到 `OpSaveState`，正常返回与 `op_abort_leave` 均在清除 `SAVE_ACTIVE` 之后才按保存值恢复 `MIE`（屏蔽状态下清 `SAVE_ACTIVE`），杜绝中断重入竞态。
3. **PLIC 未初始化（M7 Major）**：对比方案 1（**推荐，风险最小**：诚实收敛为纯轮询确定性实时固件——确保启动后保持所有外部中断源屏蔽、清理/门控死 `PLIC`/`dispatch_unified_ext_irq` 误导路径与注释，保留异常 trap 快照诊断能力而不静默丢弃意外外设 IRQ）vs 方案 2（全量初始化 PLIC 并开启所有核 MIE，需重验全部 ISR 互斥与 Port-0 死锁风险）。落地最安全方案并在 `HANDOFF.md` 写明文档口径。

### 任务 2 · 弹性 Token 池溢出防泄漏与 Token 合法性防御（M4-firmware B1/M1/m10/m11）
1. **Q0+Q1+H3_CENTRAL 全满不丢 Token（B1 Blocker）**：修复 `bufid.rs` `h3_push_central_batch()` 与 `hart3_ec3l.rs` `reclaim_tx_tokens()`——不再 `let _ = ...` 静默丢弃未推入的回收 token！在 `Ec3lState` 中增加有界应急缓冲（或返回未推入切片由 `Ec3lState` 暂存并在每轮 `poll_txdone` 优先回灌 `H3_CENTRAL`/`Q0`/`Q1`），保证 **严格 100% token 守恒**，且保持 `.sram_hot` 尺寸远在 12 KiB 预算内、不涨热栈帧。
2. **SPSC 指针与 Token 越界防御（M1/m10/m11）**：
   - `bufid.rs` `alloc_band_spsc()`：检验 `let delta = tail.wrapping_sub(head); if delta > TX_Q_SLOTS { /* 计异常并返回 0，绝不把倒挂当作 512 个脏槽！*/ }`；
   - `hart2_etxf.rs` `dispatch_tdma_frame_band()`：在使用 `repl_tok` 计算 `rb = tx_pkt_buf_base + (repl_tok << 11)` 前强制校验 `(repl_tok as u32) < TX_TOKEN_COUNT`（并校验范围），杜绝越界 DMA 地址写入 TDMA RX 描述符；
   - `hart2_etxf.rs` `drain_host_staged_band()` / `tx_ring_push_host_txd_ch()`：严格校验 `tok == TX_TOKEN_HOST_SW || (tok as u32) < TX_TOKEN_COUNT`，拒绝 `0x7FFF` 等畸形 token；
   - 清理 `hart2_etxf.rs:6` / `hart3_ec3l.rs:283` 过期注释（确认 `EAGLE_TOKEN_ID_MAX == 8192` 已在 Round 1 修复）。

### 任务 3 · 假状态 / 零调用路径诚实收口（A2-2/A2-3/A2-7/A3-2/A3-4/M11）
严格遵循契约 3（**保持 `MIB13`/`MIB30` 线协议掩码与 `xr-box/src/abi.rs`、`992-58` 向后兼容，不破坏 `xr-box` 单测**）：
1. **`DpArena`（A2-2 / A3-2 Major）**：检查 `npu-supervisor/src/dp_arena.rs` 与 `main.rs`。若无真实数据面消费者，**诚实 fail-closed**：在 `poll_mib30` 收到 `MIB30_FLAG_DP_ARENA_EN` 时不置为 active（暴露明确的 `dp_arena_unimplemented` / 拒绝激活状态并加注释，绝不假装生效），或接入真实有界消费者并附测试证明。
2. **`L4S` 假状态（A2-7 / M11 Major）**：移除 `main.rs` 冷启写入 `"L4S1"` 假魔数与 RNG 种子的 `l4s_init_window()`（不再在未接线状态下制造假活跃窗口）；在注释与遥测明确 `BRIDGE_L4S` 未接线；如变动 `npu-abi-spec` 必须同步 `package/kernel/airoha-npu-ctl-rust/src/abi_spec/` + `SHA256SUMS` 并验证 `host-tests` 全绿（**推荐不改 `MIB13` 线协议校验位以免破坏 `xr-box/src/abi.rs` 跨路单测，在固件侧彻底移除假窗口与假状态！**）。
3. **Mailbox SET 接受但忽略命令（A2-3 Major）**：逐条核查 `npu-wifi-init/src/handlers_set.rs` 中的 `WaitTranToCpu`、`WaitIsTestNoba`、`WaitNpuBand0Oncpu`、`WaitHwnatInit`、`WaitFastFlag` 等，对照 `mt76` 实际发送集合（只读 grep `package/kernel/mt76/patches/`），对真实有意义的开关（如 `WaitTranToCpu` 归并入 `force_to_cpu` 语义）真实接线或对仅兼容握手占位的命令加显式计数器与诚实文档注释。
4. **`NpuBootData` 布局断言（A3-4 Minor）**：在 `npu-firmware/src/main.rs` 为 `NpuBootData` 补齐编译期 `offset_of!` 断言（`fw_magic == 4 && abi_version == 12`），防止未来静默降级 ABI v1。

### 任务 4 · `n1-sim-tests` / `n23-sim-tests` 仿真真实性加固（M9/M10 Major）
1. **`n1-sim-tests/src/chaos_wave9_m4.rs`（M9）**：
   - 删除未使用的重复参考实现 `ContractAElasticPool`（单一权威直测生产代码 `TxTokenElasticPool`！）；
   - 将顺序 tautological 循环改造为**确定性对抗交错调度器**：在 H2/H5/H3 各自操作边界（`tail` 读 ↔ 数据读 ↔ `head` 写、单频满突发、双频不均衡、**Q0+Q1+H3_CENTRAL 全满归还触发应急栈回收**、L1 SER 排除位图重建）执行多步交错，并在每步断言严格 token 守恒（无丢失、无重复、无越界 `>=8192`）与零 `TAIL` 越权写！
2. **`n23-sim-tests/src/chaos_wave9_h7.rs`（M10）**：
   - 为 `Hart7SimHal` 实现 `HwMutexOps`（任何 `lock`/`try_lock` 调用直接 `panic!`），并在测试中调用提取出来的可共享 Hart 7 轮询体（与生产 `run_hart7_tr471` 复用同一函数），真实证明 Hart 7 合并五子系统且零 `HW_MUTEX` 访问。

### 任务 5 · 严格 CI 门禁漏洞全面封堵（M3/M4/M5/m2/m3：`ci/check_npu_gates.py` + `ci/test_check_npu_gates.py` + `scripts/verify_all.sh`）
1. **M4（BFS 顺序依赖 + `required_hot` 精确匹配）**：
   - 将 per-hart 闭包拆成两趟独立 BFS：① **warm-only BFS**（只沿非冷边推进，彻底消除访问顺序依赖）；② **full reachable BFS**（检查全可达子图 0 `OUTLINED_FUNCTION_*` / 0 `<memset>` / 0 间接跳转违规）；
   - `required_hot` 改用解析后的精确符号名匹配（含 `_disjoint` 规范），并强制包含 `poll_hart5_etxf`（`nputx1`）！
2. **M3（诚实剪枝表与 8 KiB 口径）**：
   - 删除过宽的 `"_slow"` 子串通配剪枝，改为显式白名单表并逐项注明冷路径理由；
   - 核实 `drain_host_staged_band` 等每批无条件调用符号：要么实际调整 `scripts/symbol-order.txt` / 拆分冷热使其真实满足 8 KiB，要么双口径明确输出并门控 `tdma_fast_closure` 与 `full_per_batch_closure`（**绝不靠名字剪枝藏匿真实热路径尺寸！**）。
3. **M5（`.sram_hot` 逐核 64 B 隔离 + 外层循环反逃逸收紧）**：
   - 在 `sram_hot.rs` 编译期断言之外，让 `check_npu_gates.py` 从 ELF 验证 `__sram_hot_start >= __bss_start`、`__sram_hot_end <= __bss_end`，并验证导出的 `h1..h5`/`shared` 布局元数据（偏移 64 B 对齐、互不重叠）；
   - 收紧 `WAVE9_OUTER_LOOP_CALLEE_ALLOWLIST`（移除泛用 `memcpy`/`memmove` 逃逸口或限定仅冷初始化路径），并新增 **ELF 级反互斥检查**：强制验证 `run_hart0*`/`run_hart6*`/`run_hart7*` 调用图零可达 `hw_mutex_*`！
4. **m2（Freshness 补漏）**：`check_elf_freshness` 增补监测 `scripts/symbol-order.txt`、`generated/airoha_npu_abi_gen.h`、`ci/verify_c11_abi_crosscheck.c`。
5. **单测同步**：在 `ci/test_check_npu_gates.py` 补齐 M3/M4/M5/m2/HW_MUTEX 拒绝的负例与正例单元测试；确认 `scripts/verify_all.sh` 第 7 阶段默认跑 `--strict-wave3-hot --strict-wave9-m4`。

### 任务 6 · 隔离构建双模式固件与同步产物清单
- 在隔离副本 `work/zeroos-npu-rs/` 中执行 `bash scripts/build_dual_mode.sh`，将生成的新 `nputx0`/`nputx1` `en7581_MT7996_npu_rv32.bin`、`en7581_MT7996_npu_data.bin`、`npu-firmware.elf`、`SHA256SUMS` 存档至本路 `ARTIFACTS/nputx{0,1}/`（统筹合拢时复制到 `zeroos-npu-rs/dist/` 与 `package/firmware/zeroos-npu-firmware/files/`），并在 `REPORT.md` 列出完整 SHA256 与 ELF 分段/栈帧/每核闭包数据表。

---

## 4. 验收标准（全部满足才算完工）

1. **全量 Rust 与 C 门禁全绿（隔离副本实跑，原始日志全部存入 `EVIDENCE/`）**：
   - `RUSTFLAGS="-D warnings" cargo test --offline --workspace`（全 workspace 含 `n1-sim-tests`、`n23-sim-tests`、`npu-wifi-init`、`npu-supervisor`、`npu-eagle-wifi`、`npu-qos-aqm`、`npu-mbox-sram` 等 **0 fail / 0 warning**）→ `EVIDENCE/cargo-test.log`
   - `bash scripts/build_dual_mode.sh`（`nputx0` + `nputx1` 均成功）→ `EVIDENCE/build-dual-mode.log`
   - `python3 ci/check_npu_gates.py --strict-wave3-hot --strict-wave9-m4`（**全绿 PASS**）→ `EVIDENCE/npu-gates.log`
   - `python3 -m unittest ci/test_check_npu_gates.py`（**全绿 PASS**）→ `EVIDENCE/test-gates.log`
   - `bash scripts/verify_all.sh`（**全阶段 PASS**）→ `EVIDENCE/verify-all.log`
   - `cd work/airoha-npu-ctl-rust/host-tests && RUSTFLAGS="-D warnings" cargo test --offline`（**全绿 PASS**）→ `EVIDENCE/ctl-host-tests.log`
2. **硬红线全绿**：`14/14 forbid(unsafe_code)`、`an7581-npu-hal LOC<=600 / unsafe<=38`、`FW_UNSAFE<=70`、`RV32A=0`、`panic/fmt=0`、`hot_div/rem=0/0`、`OUTLINED_FUNCTION=0`、`__bss_end < 0x3E904000`、`run_hart0/6/7` 零可达 `hw_mutex_*`。
3. **干净补丁与零越界**：
   - `PATCHES/` 内产出针对主仓当前工作树快照的干净文本补丁（不含二进制，二进制与 `SHA256SUMS` 放 `ARTIFACTS/`），并实测对主仓只读副本 `patch -p1 --fuzz=0 --dry-run` 零冲突；
   - 主仓 `git status` 零改动，全部产出位于 `work-parallel/r3-converge-agent4-npu-firmware-gates/`。
4. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/ELF/日志证据，缺任一即不通过）**：
   - **最优雅**：14/14 `#![forbid(unsafe_code)]`、TCB 预算零膨胀、删除重复死实现与假魔数初始化、门禁代码无宽松通配后门；
   - **最好性能**：`llvm-objdump` 与严格门禁实证每核热闭包/跨度、`.sram_hot` 64 B 核间隔离、`OUTLINED_FUNCTION=0`、热路径 0 `<memset>` / 0 `div/rem` / 热栈帧 `<= 128 B`；
   - **最低能耗**：空转退避与 beat 节流零退化、移除死 `l4s_init_window` 无用写、无额外 uncached DRAM 访问增加；
   - **最高效率**：对抗交错仿真覆盖边界并证明 100% Token 守恒（含三池全满恢复）、门禁两趟独立 BFS 消除顺序依赖且覆盖全部新鲜度文件；
   - **最稳定**：ELF 门禁实证 `run_hart0/6/7` 零 `hw_mutex_*` 可达、`op_enter` MIE 保存恢复无竞态窗口、Token/SPSC 越界零 DMA 污染、`NpuBootData` 偏移编译期锁定、`DpArena` fail-closed。
5. **报告与交接**：
   - `REPORT.md` 含 6 大任务逐项 `file:line`、≥2 方案对比、完整 ELF/门禁/单测实证表、验收标准自检表；
   - `HANDOFF.md` 含文本补丁应用顺序、`ARTIFACTS/` 固件同步命令、以及供 Agent 6 同步 X3 文档的诚实边界清单（PLIC 轮询、DpArena/L4S 状态、H2/H5 真实热闭包数据）。
````


## Prompt 5 · Agent 5（M3 Wi-Fi Plan 2 / MT76 补丁加固、C3 运行时观测与 Plan-1 重基）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent5-mt76-plan2-c3.md`

````text
# Round 3 收敛闭环 · Agent 5 提示词（M3 Wi-Fi Plan 2 / MT76 补丁加固、C3 运行时观测闭环与 Plan-1 Fallback 重基）

你是 XR1710G（Airoha AN7581 + MT7996E 三频 Wi-Fi 7 + OpenWrt mt76）Round 3 收敛闭环的 **Agent 5（M3 Wi-Fi Plan 2 / MT76 补丁栈、MLO/WED/RCU 修复与 C3 降级闭环修复者）**。全程中文输出，严守隔离红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：极简清洁的可上游化 unified diff（清理 `0036` 重复头、`0044` 权威优先判断、`0045` 规范 `active_links`+RCU、`0046` 纯只读 debugfs），绝不遗留不可 apply 的僵尸补丁。
> - **最好性能**：5G/6G 100% 锁定 PCIe0 NPU 零 CPU 直通不被 WED 劫持，MLO 精准路由至活跃健康兄弟链路减少重传抖动，`0046` 遥测对数据面零热路径开销、零新增锁。
> - **最低能耗**：`0046` 严禁增加内核常驻周期定时器或后台高频轮询（完全按需读寄存器/计数）；`xr1710g-wifi-plan-watchdog` 支持低开销 `--once` 按需巡检与合理采样周期，绝不空转耗电。
> - **最高效率**：2.4G Host Ring21 与 5G/6G NPU Ring19/18 资源分配零错配，全套 `0001..0046` 补丁零 fuzz 一次通过，Plan-1 回退路径实测可验证或清晰清零维护债。
> - **最稳定**：显式 `rcu_read_lock` 杜绝 UAF/lockdep 告警、MLO 绝不把流钉死在 dormant 链路、C3 异常（Ring19 停摆/Ring9 停滞/Token 泄漏/AER）可观测可告警可恢复。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/2/3 工作树改动）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent5-mt76-plan2-c3/`
  - 源码/tarball 隔离验证目录：`.../work/`
  - 产出补丁目录：`.../PATCHES/`（含 `.../PATCHES/plan1-fallback/`）
  - 离线证据目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent5-mt76-plan2-c3/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent5-mt76-plan2-c3/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  1. `package/kernel/mt76/patches/0036-wifi-mt76-mt7996-advertise-eht-to-firmware-rate-control.patch`（修重复 diff header）
  2. `package/kernel/mt76/patches/0044-wifi-mt76-mt7996-plan2-5g6g-pcie0-npu-remap.patch`（修 WED 优先级）
  3. `package/kernel/mt76/patches/0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch`（修 MLO 候选链路 `active_links`/`wcid.link_id` 与 RCU 读锁）
  4. `package/kernel/mt76/patches/0046-wifi-mt76-mt7996-plan2-health-telemetry.patch`（新增：轻量只读 debugfs C3 健康遥测）
  5. `target/linux/airoha/an7581/base-files/usr/sbin/xr1710g-wifi-plan-watchdog`（新增独立只读监测/告警/人工切换指引脚本，**绝不碰 `xr-box/` 任何文件！**）
  6. `PATCHES/plan1-fallback/`（重基并验证后的 Plan-1 fallback 补丁对或正式归档/废弃说明，**绝不修改主仓 `zeroos-npu-rs/` 或 `work-parallel/wave8-fix-agent2-m3-wifi-plan2/`！**）
- **严禁触碰**：`target/linux/airoha/patches-7.4/*`、`target/linux/airoha/dts/*`、`firewall4/`、`xr1710g-flow-classifier/`、`xr-box/`、`zeroos-npu-rs/`（只读！）、`npu-moonshot/`、`docs/`。
- **严禁操作**：禁止 `git commit`/`git push`/删分支；禁止写 Flash；禁止访问真机（本路 100% 离线）；禁止改宿主机网络；永久禁止 assert `EN7581_I2C2_RST` 与 `EN7581_USB_HOST_P1_U3_PHY_RST`。

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 5 项）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/M3-pcie.md`（Major 1, 2, 4; Minor 4, 5, 6；注意 Blocker 1 与 Major 3 属于 `996-04` 已提交且 Round 1 复审已闭合，Major 5 `EAGLE_TOKEN_ID_MAX` 已由 Round 1 在 `sram_layout.rs` 修复，本路聚焦剩余 M3/mt76/C3/Plan-1 项！）
3. `package/kernel/mt76/patches/0034..0045*.patch` 与 `package/kernel/mt76/Makefile`
4. `work-parallel/wave8-fix-agent2-m3-wifi-plan2/PATCHES/plan1-fallback/*` 与 `work-parallel/wave8-fix-agent2-m3-wifi-plan2/REPORT.md`
5. `dl/mt76-*.tar.*`（只读解包至隔离目录 `work/mt76-src/` 做全套 `0001..0046` pristine `--fuzz=0` 验证）。

---

## 3. 必须完成的 5 大修复任务（每条须在 REPORT.md 对比 ≥2 套方案并写明取舍）

### 任务 1 · `0044` MLO Forward-Path WED 优先级修复（M3 Major 4）
- 审视 `package/kernel/mt76/patches/0044-wifi-mt76-mt7996-plan2-5g6g-pcie0-npu-remap.patch` 中 `mt7996_net_fill_forward_path()`：当前 `#ifdef CONFIG_NET_MEDIATEK_SOC_WED` 分支位于 Plan 2 NPU 分支之前，当 `wed_hif2` 活跃时覆写 `path->mtk_wdma.wdma_idx = wed->wdma_idx`，破坏 Plan 2 `MT_BAND2 (6G) → wdma_idx = 0` / `MT_BAND1 (5G) → wdma_idx = 1` 映射。
- 对比方案 1（**推荐**：将 `plan2_npu` 判定提升至 WED `#ifdef` 分支之前，Plan 2 NPU 活跃时权威设定 `wdma_idx` 并不落入 WED 分支，同时明确注释 NPU Plan 2 与 WED 互斥不变量）vs 方案 2（在 `mt7996_mmio_wed_init` 强改 `wed_hif2.wdma_idx`）。
- 修改更新 `0044` 补丁，确认与 `0045` 的 MLO fallback 上下文无缝衔接、零冲突。

### 任务 2 · `0045` MLO 候选兄弟链路校验与 RCU 读锁加固（M3 Minor 4 & 5）
- 审视 `package/kernel/mt76/patches/0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch` 中 `mt7996_net_fill_forward_path()` 的 MLO 候选链路切换：
  1. **排除 dormant 链路与校验 link_id 一致性**：在 `for_each_set_bit(link_id, ...)` 循环中，除 `valid_links` / `wcid.sta` / `link_valid` 外，增加校验 `sta->active_links & BIT(link_id)`（排除 dormant/未激活链路；若 `sta->active_links == 0` 的非活跃边缘场景则安全回退不选错链）、检查候选链路未处于 degraded 状态、且校验 `cand_sta->wcid.link_id == link_id`；
  2. **显式 RCU 读锁**：核查 `mt7996_net_fill_forward_path()` 调用链（mac80211 `net_fill_forward_path` → `mt7996_sta_link()` 内含 `rcu_dereference`），在函数内 `mt7996_sta_link()` 读取与候选遍历周围包裹轻量 `rcu_read_lock()` / `rcu_read_unlock()`（确认区间内无任何睡眠函数调用！）。
- 更新 `0045` 补丁并确认在 `0044` 之后 `patch -p1 --fuzz=0` 零偏移。

### 任务 3 · `0036` 清理重复 Diff Header（M3 Minor 6）
- 检查 `package/kernel/mt76/patches/0036-wifi-mt76-mt7996-advertise-eht-to-firmware-rate-control.patch:24-28` 的重复 `diff --git a/mt7996/mcu.c` / `index` 头，清理为严格单一标准 unified diff 头，实测对 pristine mt76 树 `patch -p1 --fuzz=0` 通过。

### 任务 4 · C3 降级判据运行时观测与诚实闭环（M3 Major 1）
- 现状：`FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md` 声称“如触发降级判据自动切方案 1”，但代码里零监测、零自动切换（属假能力/文档夸大，Major）。
- 对比方案 1（**推荐，诚实且可真机验证**：① 新增只读内核补丁 `0046-wifi-mt76-mt7996-plan2-health-telemetry.patch`，在 mt7996 debugfs 新增轻量只读节点如 `plan2_health`，零数据面锁/开销导出：Ring 18(6G)/Ring 19(5G)/Ring 21(2.4G)/Ring 9(TXFREE) 的 `cidx`/`didx`/`queued`/`stall_ms`、HW/SW `token_count`、以及 AER/bus-hung/L1-SER 累计计数；② 新增独立只读监测脚本 `usr/sbin/xr1710g-wifi-plan-watchdog`，支持 `--once`（单次巡检返回健康/告警码，方便 HIL 调用）与 `--watch`（持续监控，检测 Ring19 CIDX 推进而 DIDX 停摆 >500 ms、Ring9 TXFREE 停滞、Ring21 SW token 泄漏、AER/CmpltTO 递增并写 `logger` 告警 + 打印经验证的手动切 Plan 1 指令，**绝不偷偷修改配置/写 Flash/伪造热切换！**））vs 方案 2（纯删除自动切换宣称，不加运行时观测）。
- 落地实施方案 1，并在 `HANDOFF.md` 写明供 Agent 6 更新路线图/报告（把“自动切方案 1”诚实修订为“运行时只读监测告警 + 人工/脚本切换 Plan 1”）。

### 任务 5 · Plan-1 Fallback 补丁栈重基与零冲突验证（M3 Major 2）
- 现状：`work-parallel/wave8-fix-agent2-m3-wifi-plan2/PATCHES/plan1-fallback/` 下的 `0044-plan1` 与 `npu-0001-...plan1.patch` 均已过时，在当前树上 **完全无法 apply**，导致所谓“一键切换方案 1”成空话！
- 对比方案 1（**重基为可实测 apply 的完整 Plan-1 补丁栈**，输出到本路 `PATCHES/plan1-fallback/`，含：① `0044-wifi-mt76-mt7996-plan1-5g6g-npu-remap.patch` 重基到当前 mt76 `0001..0043` 之后 + ② `0045-plan1-compat`（或确保同一份 `0045` 对 Plan 1 与 Plan 2 兼容）+ ③ 核查固件侧 Plan-1 patch 是否可重基到当前 `zeroos-npu-rs/` 工作树并通过 `git apply --check`）vs 方案 2（若经严格核查：Wave 9 双核 TX `Hart 2+5` + `.sram_hot` 后固件 Plan-1 维护成本与窗口风险过高，则给出确凿技术证据正式裁决**废弃过时 Plan-1 补丁交付**，改为仅保留带验证的基线回退流程，并在 `HANDOFF.md` 提请统筹清理过时文件及让 Agent 6 修订文档）。
- **铁律**：绝不允许交付任何未经 `patch -p1 --fuzz=0` / `git apply --check` 实测通过的补丁！选方案 1 必须**全量实测通过**；选方案 2 必须**给出完整冲突矩阵与回退方案**。

---

## 4. 验收标准（全部满足才算完工）

1. **MT76 全系列补丁零冲突验证**：
   - 在隔离目录 `work/mt76-plan2/` 从主仓只读 `dl/mt76-*.tar.*`（或 `build_dir` 原始基线）解包，按序从第一张补丁打到更新后的 `0036`、`0044`、`0045`、`0046`，**每一张均 `patch -p1 --fuzz=0` 零 reject / 零 fuzz**，原始日志存 `EVIDENCE/mt76-series-apply.log`。
2. **MT76 编译/语法验证**：
   - 借助主仓只读交叉工具链及 `build_dir/.../mt76-*/mt7996/` 既有编译参数（`.main.o.cmd` / `.debugfs.o.cmd` / `.dma.o.cmd` 等，输出 `-o` 严格指向本路 `work/`，**绝不写主仓 `build_dir`！**），编译验证改动涉及的 `mt7996/{main.c, dma.c, npu.c, debugfs.c, mcu.c}`，做到 **0 error / 0 new warning**，完整日志存 `EVIDENCE/mt76-compile.log`（若主仓未保留 mt76 `.o.cmd`，使用内核 `Makefile` + `M=<work/mt76>` 只读 Kbuild 校验或说明精确命令并完成完整编译检查）。
3. **C3 监测脚本静态与 Mock 验证**：
   - `sh -n` 检查 `xr1710g-wifi-plan-watchdog` 0 错（BusyBox 兼容，无 bashism、无 `flock -w`、无写 Flash/UCI 命令）；
   - 在 `EVIDENCE/watchdog-mock-test.log` 实测模拟 `plan2_health` 正常、Ring19 >500ms 停摆、Ring9 停滞、Ring21 token 泄漏、AER 增长 5 个场景，全部返回预期状态码与告警。
4. **Plan-1 Fallback 实测闭环**：
   - 若选方案 1：提供 `EVIDENCE/plan1-apply-check.log`，证实 mt76 Plan-1 全套补丁与固件 Plan-1 补丁 `patch -p1 --fuzz=0` / `git apply --check` 全绿；
   - 若选方案 2：提供精确冲突分析表与废弃/回退操作清单。
5. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/代码证据，缺任一即不通过）**：
   - **最优雅**：`0036`/`0044`/`0045`/`0046` 全系干净标准 diff，无重复头、无冗余条件、无不可 apply 的过期交付；
   - **最好性能**：证明 `0046` 只读 debugfs 零数据面锁/零每包额外指令；`0044` 锁定 Plan 2 `wdma_idx` 不被 WED 破坏；`0045` 过滤 dormant 链路避免无效发包；
   - **最低能耗**：证明内核侧零新增高频 `delayed_work`/常驻定时器，完全按需查询；watchdog 脚本低开销、无忙等；
   - **最高效率**：全系列 `0001..0046` `--fuzz=0` 零冲突、编译 0 error / 0 new warning、Plan-1 处置闭环不留技术债；
   - **最稳定**：RCU 读锁严格配对且临界区内零睡眠函数、MLO 候选校验完备、C3 五类故障场景 Mock 100% 检出告警。
6. **报告、交接与零越界**：
   - `REPORT.md` 含 5 大任务 `file:line` 证据、≥2 方案对比、实测日志摘要、验收自检表；
   - `HANDOFF.md` 含补丁替换/新增顺序、真机 debugfs `plan2_health` 与三频 MLO 验收步骤、以及供 Agent 6 同步 X3 文档的 C3/Plan-1 诚实表述；
   - 主仓 `git status` 零改动，全部产出位于 `work-parallel/r3-converge-agent5-mt76-plan2-c3/`。
````


## Prompt 6 · Agent 6（系统脚本/打包 F30/A1/F23/F27 + HIL/Soak/X1 + X2 资源复查 + X3 文档诚实）

> 独立文件：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/agent6-sys-scripts-hil-docs.md`

````text
# Round 3 收敛闭环 · Agent 6 提示词（系统脚本与打包去冲突 F30/A1/F23/F27 + HIL/Soak/X1 套件加固 + X2 资源复查 + X3 文档诚实修订）

你是 XR1710G（Airoha AN7581 + ZeroOS-NPU-rs + MT7996E + OpenWrt 7.4-rc4）Round 3 收敛闭环的 **Agent 6（系统打包/脚本去冲突、HIL 与 X1/Soak 验收套件加固、X2 实机资源复查与 X3 文档诚实度总校正官）**。全程中文输出，严守隔离红线与零重叠分工。

> **本路五大终极工程目标（写入每项方案选型与验收铁律）**：
> - **最优雅**：单一文件所有权根除双包路径碰撞（F30），hotplug 防重入干净利落（F23），文档与日志 100% 实事求是零虚标（X3）。
> - **最好性能**：守护 4×A53 1.35 GHz boost、`qdma-irq-affinity` 跨核均衡零撞核、32ch `fq_codel` 与双 PPE 16K SRAM 满血生效（X2 实证复核不放过任何错配）。
> - **最低能耗**：消灭 legacy shell 与 `xr-hotplug` 双重执行导致的重复 `ethtool`/firewall reload 尖峰功耗与 CPU 抖动；确保 `nct7802` 温控与 Soak 温度门限完好、永不触碰 `I2C2_RST`；只读采集轻量无扰动。
> - **最高效率**：`smoke.sh` 双轨直测实际部署的 Rust `xr-box` 二进制消除假绿测试；`xr1710g-m4-hil-bench.sh` 一键化 `--tier x1-reboot-check` 与自动阈值化 `--tier soak` 压缩回归与排障成本。
> - **最稳定**：30 min Soak 强制量化防内存/Slab/RSS 泄漏与过温门限、`cleanup` 严查宿主默认路由绝不 `|| true` 吞错、`--audit-flash-safety` 加固防误写 Flash、X2/X3 全部有原始证据链可复核。

---

## 1. 工作目录、报告路径与严格隔离边界

- **主仓（严格只读，严禁写任何文件或执行任何 `git` 写操作）**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，HEAD `e9d43f3f4a` + Round 1/2/3 工作树改动，含 Round 3 已改的 `docs/npu-moonshot/rust-v4/xr1710g-m4-hil-bench.sh`）
- **兄仓（全程只读禁改）**：`/home/lishujun/projects/xr1710g-openwrt`
- **本路专属独立工作目录**：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent6-sys-scripts-hil-docs/`
  - 源码副本目录：`.../work/`
  - 产出补丁目录：`.../PATCHES/`
  - 证据与 X2 实测目录：`.../EVIDENCE/`
  - 独立复审目录（只读，由复审官写入）：`.../REVIEWS/`
- **本路专属报告路径**：
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent6-sys-scripts-hil-docs/REPORT.md`
  - `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-agent6-sys-scripts-hil-docs/HANDOFF.md`
- **本路独占允许产出补丁的目标文件（严格零重叠）**：
  1. `package/utils/npu-moonshot/Makefile`、`package/utils/npu-moonshot/tests/smoke.sh`
  2. `target/linux/airoha/an7581/base-files/etc/init.d/{cpufreq-tuning, qdma-irq-affinity, xr-net-tuning}`
  3. `target/linux/airoha/an7581/base-files/etc/hotplug.d/{iface/51-bridge-hw-offload, iface/52-wan-lro, iface/57-xr1710g-net-tuning, net/53-xr1710g-net-tuning}`
  4. `docs/npu-moonshot/rust-v4/xr1710g-m4-hil-bench.sh`（基于主仓当前 Round 3 版本，绝不丢失 Round 3 的 active[3] handle 删除、ping 解析、probe netns、iperf 校验、teardown、active[5] 恢复修复！）
  5. `docs/npu-moonshot/rust-v4/verify-xr1710g-dotconfig.sh`、`docs/npu-moonshot/rust-v4/xr1710g-rust-v4.defconfig.fragment`
  6. `docs/npu-moonshot/rust-v4/{WAVE8-MERGE-AND-HIL-REPORT.md, WAVE9-M4-FINAL-REPORT.md, FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md}`
- **严禁触碰**：`docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（历史交接只读）、`work-parallel/m1-m4-dsh-converge-loop/AUDIT-LOG.md`（由统筹收口写入）、`package/utils/xr-box/`、`package/utils/xr-cgroup2/`、`package/luci-app-airoha-flowsense/`、`package/network/`、`package/kernel/`、`package/boot/`、`target/linux/airoha/patches-7.4/`、`target/linux/airoha/dts/`、`zeroos-npu-rs/`、`xr-ai-qos`、`xr1710g-ab-backup`、`xr1710g-bootcount`、`platform.sh`。
- **真机访问权限（本路是六路中唯一允许只读访问真机的路）**：
  - 仅用于 **任务 5（X2 资源错配复查）**，只允许对 `root@192.168.1.1`（当前 RAM-only 路由器，SSH 需 `-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5`）执行**严格只读命令**（`cat`/`ls`/`ethtool -S`/`ip link`/`tc -s qdisc show`/`iwinfo`/`uname`/`dmesg` 读，**零写入、零配置修改、零重启、零 TFTP、零打流、零改 qdisc/nft/路由、零写 Flash**）；
  - 每次 SSH 必须包裹宿主侧串行锁：`flock -w 60 /tmp/xr1710g-live-probe.lock ssh ...`；
  - 若 `192.168.1.1` 不可达或超时，优雅降级基于 `work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/` 与 `round2/` 已有实机证据完成分析并在 `EVIDENCE/x2-resource-audit.md` 如实标注！
- **严禁操作**：禁止 `git commit`/`git push`/删分支；禁止写 Flash；禁止改宿主机 `wlan0`/默认路由/`ufw`；永久禁止 assert `EN7581_I2C2_RST` 与 `EN7581_USB_HOST_P1_U3_PHY_RST`。

---

## 2. 必读上下文（只读）

1. `/home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/HANDOFF-2026-12-19.md`（§3 第 6 项、§5 第 4/6 项、§6）
2. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/r3-converge-prompts/MUSE-ORCHESTRATION.md`（契约 1/2/3）
3. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/AUDIT-LOG.md`（Round 1 + Round 2 全部实证结论）
4. `/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round1/audit/{M1-A.md, M4-host-kernel-996-03.md, B5-snfi.md, M3-pcie.md, M4-firmware.md}`（全部已证实缺陷与误报结论，作为 X3 文档校正依据）
5. `work-parallel/m1-m4-dsh-converge-loop/EVIDENCE/round2/{hil-active-v12-sta.log, hil-active-v13-sta.log, router-state-round2.txt}` 与 `EVIDENCE/round1/*`。

---

## 3. 必须完成的 6 大任务（每条须在 REPORT.md 对比 ≥2 套方案并写明取舍）

### 任务 1 · F30 打包冲突消除与 `smoke.sh` 测试目标对齐（Major）
- 根因：`package/utils/npu-moonshot/Makefile:48-50` 与 `package/utils/xr-box/Makefile:61-65` 同时向 `/usr/sbin/npu-moonshot-{ctl,soe-ipsec,dae-guard}` 安装文件（shell vs Rust symlink 冲突），且 `package/utils/npu-moonshot/tests/smoke.sh` 只测源码目录的 legacy shell 脚本而不测实际部署的 Rust `xr-box` 二进制。
- 修复（**严禁碰 `xr-box/Makefile`**）：
  1. 修改 `package/utils/npu-moonshot/Makefile`：将 legacy shell 工具改安装至不冲突的 `/usr/share/npu-moonshot/legacy/npu-moonshot-{dae-guard,soe-ipsec,ctl}`（保留 `common.sh` 与 `README.md`，避免任何与 `xr-box` 的 `/usr/sbin/*` 打包路径碰撞！）；
  2. 升级 `package/utils/npu-moonshot/tests/smoke.sh`：明确区分 **Mode A（部署态 Rust `xr-box` 契约验证，支持通过 `XR_BOX_BIN` 环境变量或自动探测主机 `xr-box` 测试二进制校验 `npu-moonshot-ctl`/`soe-ipsec`/`dae-guard` 行为）** 与 **Mode B（legacy shell 脚本回归，明确打印 `[legacy-shell]` 标签绝不冒充部署态 Rust 测试！）**，默认先检测目标并在汇总清晰标明所测对象。

### 任务 2 · A1 / F23 / F27 系统脚本核查与去重加固
1. **`cpufreq-tuning`（A1-2 Major）**：核查 `CONFIG_CPU_FREQ_DEFAULT_GOV_PERFORMANCE=y` 下 `ondemand` 调优块为死代码的问题；保留 1.35 GHz `scaling_boost_frequencies` 与 `scaling_max_freq` 逻辑不变，明确标注 `ondemand` 块仅在用户显式切回 `ondemand` 时生效（可选支持 UCI `governor` 显式校验，绝不破坏 `performance` 默认行为）。
2. **`qdma-irq-affinity`（A1-1 核实）**：核对与 `xr-box/src/irq.rs` 的 CPU 拓扑一致性（`.0/.2/.6→CPU0`, `.4→CPU1`, `.1/.3/.5/.7→CPU3`, `mt76-npu.0→CPU1`, `.1→CPU3`, `1fc00000.pcie→CPU2`, `1fc40000.pcie→CPU3`, `airoha-soe→CPU3`）及只读 MSI 探测不写 `smp_affinity`；记录核实结论，有小瑕疵则修，无误不乱改。
3. **`xr-net-tuning`（F27 Minor）**：修复默认内核 `fq_codel` 下仅匹配 `$2=="fq"` 导致“32 fq_codel”日志口径不实的问题——明确区分“已是 `fq_codel`（验证计数）”与“从 `fq`/`pfifo_fast` 替换计数”，严守 BusyBox-safe `flock -n`（无 `-w`）。
4. **Legacy Hotplug 去重（F23 Major-lite）**：核查 `target/linux/airoha/an7581/base-files/etc/hotplug.d/{iface/51-bridge-hw-offload, iface/52-wan-lro, iface/57-xr1710g-net-tuning, net/53-xr1710g-net-tuning}` 与 `xr-box` 安装的 `51-xr-hotplug`/`20-xr-hotplug` 双重执行竞态；在由 `xr-hotplug` 接管的脚本顶部加入安全防重入守卫（例如 `[ -x /usr/sbin/xr-hotplug ] && [ -f /etc/hotplug.d/iface/51-xr-hotplug ] && exit 0` — 先逐一核对 `xr-box/src/hotplug.rs` 实际接管了哪些脚本，**仅对 `hotplug.rs` 真实接管的脚本加防重入跳过，`hotplug.rs` 未接管的 `57-xr1710g-net-tuning` / `53-xr1710g-net-tuning` 绝不可误跳过！**）。
5. **只读核查 `nct7802` 温控与硬件安全红线**：只读检查 `airoha_fan` 与 `xr-box/src/fan.rs` 正常存在，且全仓无 assert `EN7581_I2C2_RST` / `EN7581_USB_HOST_P1_U3_PHY_RST`。

### 任务 3 · `xr1710g-m4-hil-bench.sh` 加固（Soak 门限 + X1 重启检查 + 契约对齐）
基于主仓当前 Round 3 版本（**严禁回退 Round 3 已有修复！**）：
1. **30 min `--tier soak` 量化门限**（解决 F29 soak 只打印不判定问题）：对首尾采样增加明确失败判据（默认可环境变量覆盖）：
   - `MemAvailable` 净跌幅 `> 15%`（或绝对跌破 256 MiB）→ FAIL；
   - `Slab` 净涨幅 `> 64 MiB` → FAIL；
   - `xr-npud` RSS 涨幅 `> 32 MiB` → FAIL；
   - `nct7802` 温度（`temp1_input` / hwmon）`>= 85000 mC`（85°C）或风扇控制节点失联 → FAIL；
   - NPU `traps=[1-9]` 或 `dmesg` 新增 Oops/BUG/WARNING/Call Trace/AER/`0xdead2117` → FAIL。
2. **新增 `--tier x1-reboot-check`（单次冷/热启动验收档）**：供统筹跑完每次冷/热重启后一键执行并归档：验证 `lspci`/sysfs `1fc00000.pcie` 与 `1fc40000.pcie` link up、`mt7996e` 枚举、`phy0.{0,1,2}-ap0` 3 AP up、8/8 harts `state=1 traps=0`、`qdma-irq-affinity` 生效、`dmesg` 零 `PCIe link down` / `-110` / `0xdead2117` / Oops。
3. **契约 1/2 对齐与缺陷收口**：
   - `active[1]` 探测突发包数确保 `>= 24`（配合 Agent 3 `gate_pkts = 16` 契约 2）；
   - `active[2]` 增强正反向 ECN CE 保留检测选项（配合 Round 3 `996-06` `hw_dscp_valid`）；
   - `cleanup()` 不再以 `|| true` 静默吞 `check_host_default_route "post-run"` 失败（宿主路由异常必须导致非零退出码并告警！）；
   - `--audit-flash-safety` 扩展扫描正则，增加 `dd.*(/dev/mmcblk|/dev/mtd|/dev/ubi)|flash_erase|ubiformat`。

### 任务 4 · A4 `.config` 漂移与 `verify-xr1710g-dotconfig.sh` 对齐
- 在隔离副本检查并试跑 `docs/npu-moonshot/rust-v4/verify-xr1710g-dotconfig.sh`（只读对照主仓 `.config` 与兄仓 `/home/lishujun/projects/xr1710g-openwrt/.config`，**绝不修改任何 `.config`！**）。
- 核对 `xr1710g-rust-v4.defconfig.fragment` 覆盖全部关键包（含 `kmod-ipsec4-offload=y`、`zeroos-npu-firmware`、`xr-box`、`xr-cgroup2`、`kmod-airoha-npu-ctl-rust`、`CONFIG_XDP_SOCKETS=y`、`CONFIG_RUST=y`），确保脚本清晰区分“主仓自检 PASS”与“兄仓漂移标 `EXTERNAL/待用户协调`”。

### 任务 5 · X2 资源错配实证复查（严格只读采集 → `EVIDENCE/x2-resource-audit.md`）
- 通过 `flock -w 60 /tmp/xr1710g-live-probe.lock ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=5 root@192.168.1.1 ...` 采集严格只读快照（若不可达则基于 `EVIDENCE/round1/` 与 `round2/` 已有实机日志并如实标注）：
  1. **Wi-Fi Plan 2 拓扑核查**：2.4G→Host Ring21 / 5G→PCIe0 Ring19 / 6G→PCIe0 Ring18（`iwinfo` / `mt76` debugfs queues / `dmesg` 初始化行）；
  2. **NPU 8-Hart 利用率与空转核查**：`/sys/kernel/debug/airoha_npu/{selfheal,ndbg}` 中 Hart 0..7 状态、`traps=0`、Hart 5/6/7 计数器与 `H1PpeTxEnq`/`H1PpeTxKicks` 实测读数；
  3. **CPU/IRQ 分散核查**：4×A53 `scaling_cur_freq`/`scaling_max_freq`/`scaling_governor`、`/proc/interrupts` 中 `airoha_eth.0..7`、`1fc00000.pcie`、`1fc40000.pcie`、`mt76-npu.0/.1`、`airoha-soe` 核分布；
  4. **DRAM / SRAM 余量与预留核查**：`/proc/meminfo`（`MemTotal`/`MemAvailable`/`Slab`）、`/sys/firmware/devicetree/base/reserved-memory`（`npu-pkt` 24M / `npu-txpkt` 16M 一致性）、`ppe/summary`（16,384 SRAM entries、0 `commit_fail`）、`nct7802` 温度与风扇读数。
- 产出结构化结论表 `EVIDENCE/x2-resource-audit.md`（逐项标明 `VERIFIED REAL` / `NEED POST-R3 RETEST` / `EXTERNAL`）。

### 任务 6 · X3 文档诚实度全面修订（严禁保留未经实证的夸大“PASS”）
对照 `AUDIT-LOG.md` 与 Round 1 全部审计报告，逐条修订以下三份文档（导出干净 `PATCHES/docs-x3-honesty.patch`）：
1. `docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md`
2. `docs/npu-moonshot/rust-v4/WAVE8-MERGE-AND-HIL-REPORT.md`
3. `docs/npu-moonshot/rust-v4/WAVE9-M4-FINAL-REPORT.md`

**必须逐条核查并诚实修订的重点项**：
- C3“触发降级判据自动切方案 1” → 修正为“运行时只读遥测告警（Agent 5 `plan2_health` + watchdog）+ 经验证的手动切换路径（无自动热切）”；
- B5 SNFI 100 MHz SIDLY 校准“PASS” → 如实注明仅单 IO JEDEC-ID 探测（`pass_mask=0xff` 全通局限）与 Round 3 轮询/回退加固边界；
- B6/HIL `active[4]` LRO 8 环 → 区分原手动检查 vs Round 1 新增 ethtool `lro_enabled/lro_ring_count` 计数；
- HIL `active[7]` RRUL p99 → 诚实区分 `flent` 缺失时的真实转发 TCP 饱和 3 轮 A/B 回退路径与早期手动脚本数据，不再混为一谈；
- `DpArena` / `L4S`（`MIB13.BRIDGE_L4S`） → 诚实标明当前无数据面消费者 / 未接线（非“已全量生效”）；
- `SOE RX10` 拓扑与真机 `/proc/interrupts` 实况 → 如实标注当前实测计数与 Round 3 核查结论，不夸大；
- M1 Wi-Fi 上行 `PPE_WIFI_BUF_FREE > 0` → 若 X2 实测未抓到非零计数，诚实标注为“仿真已验证 + 待有 STA 实流复测 `H1PpeTxEnq`/PPE 命中”；
- Buffer SRAM 回收 → 明确区分毛省 `22,016 B` 与扣除 Type 1 扩容 `+8,192 B` 后的净省 `13,824 B`（`487,008 → 473,184 B`）；
- 兄仓 `xr1710g-openwrt` `.config` 漂移 → 诚实标注为 `EXTERNAL / 只读兄仓待用户协调同步`；
- 996-03 PPE 幽灵 BND 清理 → 明确标注待 Round 3 最终镜像上重新归档 `ppe/entries` + `verify_ppe_hash.py` 原始快照。

---

## 4. 验收标准（全部满足才算完工）

1. **脚本与 HIL 静态/离线门禁全绿**：
   - `sh -n` 检查 `cpufreq-tuning`、`qdma-irq-affinity`、`xr-net-tuning`、4 个 hotplug 脚本，全部 0 错，确认零 `flock -w`；
   - `bash -n` 检查隔离副本 `xr1710g-m4-hil-bench.sh`、`verify-xr1710g-dotconfig.sh`、`smoke.sh` 全部 0 错；
   - 在隔离副本实跑：
     - `bash work/xr1710g-m4-hil-bench.sh --dry-run` → **PASS**（`EVIDENCE/hil-dry-run.log`）
     - `bash work/xr1710g-m4-hil-bench.sh --audit-flash-safety` → **PASS (0 findings)**（`EVIDENCE/hil-flash-audit.log`）
     - `bash work/smoke.sh`（同时验证 legacy 模式与 Rust `xr-box` 模式逻辑）→ **PASS**（`EVIDENCE/smoke-check.log`）
     - `bash work/verify-xr1710g-dotconfig.sh`（只读对照主仓与兄仓）→ 输出存档 `EVIDENCE/dotconfig-check.log`；
   - 核查 `npu-moonshot/Makefile` 安装清单与 `xr-box/Makefile` `/usr/sbin/*` 列表**零路径重叠**！
2. **X2 资源复查实证完整**：
   - `EVIDENCE/x2-resource-audit.md` 存在且含完整原始命令输出（真机只读 `flock` 采集或明确注明路由器不可达并引用 `round1`/`round2` 证据）与四维核查表；确认执行期间未修改路由器任何状态且宿主机默认路由保持 `wlan0`！
3. **X3 文档修订真实可溯源**：
   - `PATCHES/docs-x3-honesty.patch` 对主仓只读副本 `patch -p1 --fuzz=0 --dry-run` 零冲突，且 `REPORT.md` 附“原夸大表述 → 修订后诚实表述 → 实证来源 `file:line`”逐条对照表。
4. **五大终极目标硬性达标核验（每项必须在 `REPORT.md` 给出量化/日志/代码证据，缺任一即不通过）**：
   - **最优雅**：`npu-moonshot` 与 `xr-box` 零打包冲突、hotplug 去重仅跳过确实由 `xr-hotplug` 接管的脚本、文档零夸大表述；
   - **最好性能**：X2 复查实证 4×A53 1.35 GHz、IRQ 分散、Plan 2 三频 ring 映射、16K SRAM PPE 与 `fq_codel` 零错配；
   - **最低能耗**：证明消除重复 hotplug/firewall reload 尖峰、核查 `nct7802` 温控闭环正常且 Soak 带温度上限守卫、零常驻后台轮询新增；
   - **最高效率**：`smoke.sh` 真实覆盖部署态 Rust 与 legacy 双轨、HIL 新增 `--tier x1-reboot-check` 与量化 `--tier soak` 一键可用；
   - **最稳定**：`cleanup` 绝不静默吞宿主路由错误、`--audit-flash-safety` 0 findings、全脚本 BusyBox 兼容（零 `flock -w`）、真机只读零副作用。
5. **干净补丁与零越界**：
   - `PATCHES/` 内分模块产出干净补丁（`0001-npu-moonshot-f30-smoke.patch`、`0002-basefiles-init-hotplug.patch`、`0003-hil-and-dotconfig.patch`、`0004-docs-x3-honesty.patch`），全部对主仓当前工作树副本 `patch -p1 --fuzz=0 --dry-run` 零冲突；
   - 主仓 `git status` 零改动，严禁触碰 `HANDOFF-2026-12-19.md` 与 `AUDIT-LOG.md`，全部产出位于 `work-parallel/r3-converge-agent6-sys-scripts-hil-docs/`。
6. **报告与交接**：
   - `REPORT.md` 与 `HANDOFF.md` 结构完整，写明合拢顺序及供统筹后续执行 Round 3 真机验收（含 X1 3+3 重启与 30 min soak）的一键调用命令。
````

