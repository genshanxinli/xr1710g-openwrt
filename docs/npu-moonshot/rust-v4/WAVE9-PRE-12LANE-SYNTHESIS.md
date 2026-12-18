# XR1710G Wave 9-Pre 双轮 12 路审查去重汇总与 M4 终极版裁决纪要

> **汇总日期**：2026-12-18  
> **审查基线（双仓严格只读，零污染）**：  
> - 主仓 `/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0` @ `0c8efea8be`）  
> - 兄仓 `/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g` @ `127888aa29`，共同祖先即 `127888aa29`，无遗漏上游提交）  
> **输入源（全部 12 路均由 Gemini 亲自逐字审查 + 独立 DSH Subagent 证伪核验并定稿）**：  
> - **对话轮（NEON 高，A1–A6）**：`work-parallel/wave9-pre-audit-agent{1..6}-*-chat/AUDIT-REPORT.md`  
>   原始计数（P0/P1/P2）：A1 `1/5/3`、A2 `3/7/3`、A3 `2/4/5`、A4 `4/4/3`、A5 `2/6/4`、A6 `1/4/6`（合计 `13/30/24`）  
> - **任务轮（NEON，B1–B6）**：`work-parallel/wave9-pre-audit-agent{1..6}-*-task/AUDIT-REPORT.md`  
>   原始计数（P0/P1/P2）：B1 `2/3/3`、B2 `2/4/3`、B3 `2/3/2`、B4 `2/4/3`、B5 `0/9/2`、B6 `2/1/6`（合计 `10/24/19`）  
> **配套定稿施工派发包**：[WAVE9-6GEMINI-M4-PROMPTS.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md)（v2 终极版）

---

## 1. 跨 12 路去重问题总账（去重后净有效项）

经跨轮去重、代码复核（含直接核对 `airoha_eth.c:5695-5785`、`xr-sys/src/lib.rs`、`irq.rs`、`xr1710g_flow_event.h`、`build_dual_mode.sh` 与实跑 `check_npu_gates.py`）后，双轮 12 路共收敛出 **13 项真实 P0（含 4 项安全/M4 契约阻断与 9 项现存/潜伏代码缺陷）**、**21 项独立 P1**、**12 项高价值 P2**，同时淘汰/剔除了两轮中 20+ 项经证伪不成立的误报或不可行设想。

### 1.1 去重 P0 清单（13 项，全部纳入 Wave 9 v2 闭环）

| 编号 | 独立命中路数 | 领域 | 精确问题与实证根因 | Wave 9 v2 闭环归属 |
|---|---|---|---|---|
| **D-P0-01** | **A4 + B4（双轮共中）** | Linux 7.4 Seam 3 (`SOE`) | **SOE 专用 RX 环 10 从未分配**：`RX_IRQ_ACTIVE_MASK = 0xFFE0BBFF` 缺 bit 10，`airoha_qdma_init_rx()` 跳过 `i==10` 致 `q_rx[10].ndesc==0`；SOE 实流首包即永久卡死。 | **Lane 3 (`992-59`)** |
| **D-P0-02** | **A4 + B4（双轮共中）** | Linux 7.4 Seam 3 (`QDMA1/LRO`) | **QDMA1 (WAN) LRO Ring 31 零 IRQ 覆盖 + 6 条孤儿 RX 环**：QDMA1 四 Bank 并集 `0x7f8087df` 缺 bit 31，开 WAN LRO 即 12.5% 流黑洞，且多分配 6 条无中断环白耗 `2.25 MiB`。 | **Lane 3 (`992-59`)** |
| **D-P0-03** | **A4（独中实证）** | Linux 7.4 (`PPE/HTB/SOE`) | **HTB 启停触发 SOE 流 UAF Panic**：`airoha_ppe_invalidate_port_flows()` 及 `noalloc` 路径漏调 `airoha_ppe_soe_quiesce/del/resume`，留悬空节点在 `sa->ppe_flows`。 | **Lane 3 (`992-59`)** |
| **D-P0-04** | **A4 + B5（双轮共中）** | Linux 7.4 (`QDMA HTB`) | **硬件 HTB 忽略 `opt->ceil`/`opt->prio` 且 4 KiB 桶深在 10G 下限速 ~1.31 Gbps**：`airoha_qdma_set_tx_rate_limit()` 将同一 `rate` 写满 COMMIT/PEAK，未传 `quantum` 时 25 µs tick 被 4 KiB 截断。 | **Lane 3 (`992-59`)** |
| **D-P0-05** | **A4 + B4 + A5（三路共中）** | Linux 7.4 (`992-54` 编码) | **`skb->priority` 双套编码互斥冲突**：`select_queue` 按 HTB classid (`1:10`) 选通道，`xmit` 用 `prio % 8` 将 50% 叶类误升 SP Q4..Q7，`ppe_prepare` 用 `(prio/8)%32` 错算到通道 1。 | **Lane 3 (`992-59`)** |
| **D-P0-06** | **A1 + B1（双轮共中）** | NPU M1 (`TDMA_TX_RING0`) | **热重载 / L1 SER 后未回读 `TDMA_TX_DIDX0 (0x1FB5_080C)`**：`init_tdma_tx_hw()` 硬写 `IDX=0` 且 `reset_states` 清零 `tdma_tx_widx`，若硬件保持非零 `DIDX` 将泄漏最多 2,037 个 RX `buf_id` 并瘫痪 M1。 | **Lane 1 (`npu-wifi-init` / `main.rs`)** |
| **D-P0-07** | **A1 + B1（双轮共中）** | M4 v1 契约 A 并发死穴 | **① `return_unused_tokens` 并发写 `TAIL_OFF` 破坏 SPSC 单生产者；② 同 `wcid` 跨频窗口 `StaQEngine`/`FW_SENT` 非原子 RMW 竞态（RV32A=0）**。 | **Lane 1（每核私有 8-tok 缓存 + 删除 NPU 跨频直投）+ Lane 2（`emlsr.rs` 防回绕）** |
| **D-P0-08** | **A2 + B2（双轮共中）** | NPU 微架构（Data SRAM） | **`HotEagleWifiHooks`（含重复 512 B `rro_addr_elem_bases`）滞留 `.dram_bss` 走 `0x441B_xxxx` 无缓存访存**：每帧白耗 520–1,050 cyc，而 16 KiB Data SRAM 闲置 98.7%（16,164 B）。 | **Lane 2 (`.sram_hot` ~3.6 KiB)** |
| **D-P0-09** | **A2 + B2（双轮共中）** | NPU 代码生成（I-Cache） | **`opt-level="z"` 触发 40 个 `OUTLINED_FUNCTION_*`（+64 KiB 远跳，74 处调用）+ 5 处热路径 `<memset>`**；且 `#[link_section]` 在 `forbid(unsafe_code)` crate 编译失败。 | **Lane 2 (`-enable-machine-outliner=never` + LLD `--symbol-ordering-file` + 安全消 `memset`)** |
| **D-P0-10** | **A3 + B3（双轮共中）** | Wi-Fi WMM QoS 契约断链 | **`AIROHA_FOE_MAC_WDMA_QOS → MT7996E TXD` 100% 断链**（`hart2_etxf.rs` 永不读 `w0[29:26]`，未置 `APPLY_TXD`，SDO 仅依 IP DSCP 查 `qos_map`）；且 `IB2_DSCP` 线缆改写未经证实并有抹除 ECN 风险。 | **Lane 4（Pre-Bind TC-BPF 原地改 IP DSCP 直驱 SDO）+ Lane 1（读 `w0[28:26]` 进 `StaQ` + 可选 RFC 1624 DSCP 改写）+ Lane 3（`IB2_DSCP` 改为 opt-in）** |
| **D-P0-11** | **A3 + B3（双轮共中）** | MT7996E Plan 2 MLO/eMLSR | **Plan 2 下 eMLSR `REQUEST_REROUTE` 自回环且不换 `wcid/bss` + `fill_forward_path` 死绑 `deflink`（含 2.4G 或 degraded 链路直接丧失 5G/6G 卸载）**。 | **Lane 3 (`mt76/0045`) + Lane 1（删除 NPU 跨频 `Reroute` 与 `CrossBandTxQueue`）** |
| **D-P0-12** | **A5 + B5 + A4（三路共中）** | AI QoS × PPE 时序悖论 | **FlowSense v2 × PPE 绑定时序悖论**：`fw4` 在 pkt 2–4 即冻结 `DSCP/priority`，`CDM4` 异步立即绑截断前向样本，有线 `<30 pps` 仅在软件表令仅改 `BIND` 的 `992-59` 系统性 `-ENOENT`，绑定后 `1 MiB elephant` 永不触发。 | **Lane 4（`br-lan` Pre-Bind 0.4 µs TC-BPF 微树 + 独立 `0x20000000` 闸门 + SOE 豁免）+ Lane 3（`992-60` 同时改待绑软件模板与已绑硬件 SRAM 槽）** |
| **D-P0-13** | **A6 + B6 + A1 + A2 + A5（五路共中）** | 双仓漂移 / 安全阻断 / 出厂镜像 | **① 兄仓 `.config` 56 项漂移（仍选闭源固件）且双仓 `xr1710g-flow-classifier=m` 默认不可用；② 安全阻断：`EN7581_I2C2_RST` 实为 `i2c0` (`nct7802` 风扇/温控) 复位，严禁纳入 Batch 2！** | **Lane 6（DTS 安全护栏 +20 MiB 回收 + fragment/`verify-dotconfig` 守卫）+ 合拢后同步兄仓** |

---

### 1.2 去重 P1 清单（21 项，全部定向分配）

1. **NPU Hart 1 (`ERXD`) 逐帧 40-cyc MMIO 读 `TDMA_TX_DIDX0`**（A1）→ **Lane 2**（缓存 `tdma_tx_didx_cached`）
2. **NPU Hart 1 (`ERXD`) 逐页 `HW_MUTEX 19` 释放 MSDU PG（~73 cyc/f）**（A1）→ **Lane 1 (`MsduPgPool::free_batch`) + Lane 2 (16 页批释放)**
3. **NPU Hart 3 (`EC3L`) 每 TXDONE token 80-cyc uncached eMLSR 查表 + 多 STA 单槽缓存失效**（A1 + A2 + B2）→ **Lane 1 + Lane 2**（Data SRAM `EMLSR_ARMED_COUNT==0` 零读旁路 + 1 KiB `wcid_slot` 镜像 + Hart 3 批缓存）
4. **NPU Hart 3 `txq[0]` / Hart 1 `txq[1]` 无效 `HW_MUTEX 10 (EAGLE_TXQ)` 伪争用**（B1）→ **Lane 1 + Lane 2**（保留 SPSC owner-bit + 屏障，去锁省 200 cyc/帧）
5. **NPU Hart 3 `drain_out_txq_band(1)` 满环静默丢帧 + `txq[0]` PPE-miss 挤占 Host-SW TXFREE 丢报告**（A3 + B3）→ **Lane 1**（`band==1` 补保表重试；`txq[0]` 预留最后 64 槽专供 TXFREE）
6. **NPU Hart 5 替换遗漏 `tunnel_h5 (MIB25)` / `frag` / `l4s_init_window` + 数据面 `8k–16k cyc` 死睡 + M1 遥测缺失 + 62.5 ms 周期漂移**（A1 + B1）→ **Lane 1**（全迁至 H7/H0；空转上限压至 `1,024/2,048 cyc`；补齐单写者 `NdbgCounter 72..78`；`40_000_000` 精确 50 ms；热核 `beat` 每 64 轮节流）
7. **NPU Uncached `0x44xx` 批量读消除（MSDU Page `2×0xFC2` + TXDONE 变长 `0xFC2` + `ecn.rs` 合并 `read32`）**（A2）→ **Lane 2 (`hart1_erxd.rs`/`ecn.rs`) + Lane 1 (`hart3_ec3l.rs` 64 B 对齐校验+变长 `0xFC2`，均配编译期开关)**
8. **NPU `build_dual_mode.sh` 覆写 `RUSTFLAGS` + `gp` 松弛为 0 + `cold_hart3/4` 需空环快判 + 512 B `rro_addr_elem_bases` 去重**（A2 + B2）→ **Lane 2**
9. **NPU `npu-firmware` `FW_UNSAFE=68/70` 余 2 槽 & `an7581-npu-hal` `unsafe=38/38` 余 0 槽**（B2 + A6）→ **Lane 1/2 严禁破 HAL 门禁；Lane 2 合并重复裸指针 `unsafe` 维持 `FW_UNSAFE <= 70`**
10. **MT76 Plan 2：PCIe2 Gen2×1 AXI outstanding 限流被 `0044` 跳过 + PCIe0 `MRRS=512→2048 B` + 2.4G Ring 21 恢复 2048 + L1 SER 未停顿 `emlsr_ba_work`**（A3 + B3）→ **Lane 3 (`mt76/0045`)**
11. **Kernel 双 PPE 冷启动竞态 + NPU `ppe.rs` 覆写 `GDM4→PPE1` + `IPV6_6RD` 12 B 字段偏移错误**（A4）→ **Lane 3 (`992-59`)**
12. **Kernel AF_XDP (`995-01`) 逐包 MMIO doorbell + 旧 `txqid/8` 编码 + unbind 超时永久锁死整个 QDMA0**（A4 + B4）→ **Lane 3 (`992-59`)**
13. **Kernel `992-59` 草案误植虚构 `REG_PPE_CAH_CTRL`、死参数 `ppe_foe_stats`、漏护 SOE `AIROHA_FOE_TUNNEL` 与 `FLOW_TYPE_L2_SUBFLOW`**（A4 + B4 + A6）→ **Lane 3 (`992-60` Generic Netlink 彻底重写)**
14. **FlowSense v2 默认设备 `eth0` 不存在 + BPF 非原子统计竞态 + 64 KiB RingBuf 无丢弃计数 + pin 删除僵死 + socket 短写即踢断**（A5 + B5）→ **Lane 4**
15. **AI QoS `EncryptedTunnelProxy` 误入 `QID=4`（`TC_SCH_WRR4` Strict Priority！）饿死直连流量 + 缺云游戏/QUIC 保护 + 单隧道代理多路复用协同**（A5 + B5）→ **Lane 4 + Lane 5**（6 类 WRR4 对齐映射，代理绝不进 SP Q4..Q7）
16. **`xr-box` `dae_guard.rs` 匹配旧语法 `flow offload @ft` 100% 误报 + 缺 `tc` 软 shaper 检测 + `disable` 误全关 + 未 RMW 联动 `MIB30` bit 2 + `xr-dae-guard` 2.5s 重载盲窗**（A5 + B5）→ **Lane 5 (`dae_guard.rs`) + Lane 6 (`xr-dae-guard`)**
17. **`xr-box` `hotplug.rs` 回归（无条件改 IPoE WAN MTU 1508、对不存在 `lan` 调 LRO、缺 PPPoE 加回 flowtable）+ `transport.rs` 逐次 open/close**（A5 + B5）→ **Lane 5**
18. **IRQ 亲和：`airoha-soe` (IRQ 31) 未绑核 + 死项 `1fb70000.crypto` + `992-56` TX Bank 1 (`.1/.5`) 与 WAN RX (`.4`)、`mt76-npu.0` 全挤 CPU1**（B4 + A6）→ **Lane 5 (`irq.rs`) + Lane 6 (`qdma-irq-affinity`)**
19. **板级 DTS 零风险再回收 +20 MiB DRAM（`npu-txpkt` 32→16 MiB + `npu-pkt` 28→24 MiB，仅板级覆写不破共享 DTSI）+ PHY 热区 1000→5000 ms**（A6 + B6）→ **Lane 6**
20. **`xr1710g-ab-backup` 镜像变大后 `ubiupdatevol` 必败 + `xr1710g-bootcount` 非原子双写与缺健康门禁 + `xr-net-tuning` 漏 `cpu` 口/缺 `flock`**（A6 + B6）→ **Lane 6**
21. **`xr-cgroup2` `ctl.slice` 缺 `cpuset=0-1`、`obs.slice` 漏纳管、`S96xr-ai-qos` 字典序反转与 `xr-npud` 双写 `MIB13` 冲突**（A5 + A6 + B6）→ **Lane 5（融合进 `xr-npud` 单写者 `MIB13` + `START=98` 备选）**

---

## 2. 双轮方案终极裁决（哪些「更强·更好·更优雅」方案胜出，哪些被否决）

| 架构议题 | M4 v1 原草案 | Wave 9-Pre 双轮终极胜出方案（已写死进 v2 派发包） | 被明确否决的方案与原因 |
|---|---|---|---|
| **1. 双核无锁 Token 池** | 静态 `4096/4096` + `64×2` H3 保留（单频净在途 `3,008`） | **`H3_CENTRAL(7,168) + Q0(512) + Q1(512)`**（B1 证伪版）：精确占现有 `type 18` (`0x4020 B`, 0 增量)、满容 8,192（`nputx0`/冷启 0 溢出）、0 锁、**单频双向突发 `+83.3%`（5,632 vs 3,072）**、0 静态 H3 冻结、每核私有 8-tok 缓存防 `tail` 竞态、Hart 3 每轮补水防饥饿 | ❌ 静态 `4096/4096`（单频浪费 50%）；❌ 5120+3072 哨兵环（8190<8192 溢出）；❌ 8192×2（超 Buffer SRAM） |
| **2. eMLSR 跨频与 `CrossBandTxQueue`** | 双向 32 槽 `CrossBandTxQueue`（1 KiB Data SRAM）跨核投递 `Reroute` | **单一权威（A3 胜出）**：删除 NPU `Reroute` 与 `CrossBandTxQueue`（净省 1–2 KiB SRAM + 300 B I-Cache，彻底消灭跨核 `StaQ`/`FW_SENT` RMW）；NPU 仅做 `TX_STALL`+`Pause`；Host `mt7996_net_fill_forward_path()` 避让 2.4G & degraded 链路切健康兄弟 `(wdma_idx, wcid, bss)` | ❌ `CrossBandTxQueue`（未换 `wcid/bss` 且 `phy_idx&1` 自回环，硅片模型错位） |
| **3. Hart 6 角色** | 保持 AOT + 遥测 | **Phase 1 保持 AOT + 精确 50 ms 遥测（0 `HW_MUTEX`，零 Port-2 Erratum 风险）**；通过去锁 `EAGLE_TXQ` + 去 eMLSR 80-cyc 读 + `0xFC2` TXDONE 直接将 Hart 3 加速 2× | ❌ 直接把 `drain_out_queues` 迁给 Hart 6（调 `HW_MUTEX 13` 触发 Port-2 总线死锁风险） |
| **4. Data SRAM 热态与栈** | `HotEagleWifiHooks` 迁 `.sram_hot`，探讨热栈迁 SRAM | **热态去重（~3.6 KiB）+ `EMLSR_ARMED_COUNT` + 1 KiB `wcid_slot` 迁 `.sram_hot`（`0x3E90_0100..`）**；**不动 `.op_scratch`/`.sram_guard1`**（0 OPA2 回归）；**坚决否决热栈迁 SRAM**（SRAM ~10 cyc 共享端口争用 + 溢出风险） | ❌ 热栈迁 Data SRAM；❌ Phase 1 拆 `.op_scratch` |
| **5. I-Cache 优化与门禁** | 压 5 核并集 `hot cg <= 12,288 / 6,144 B`；未禁 Outliner | **禁 Outliner (`-enable-machine-outliner=never`) + 安全消 5×`<memset>` + LLD `--symbol-ordering-file` 按核连续排布（0 `unsafe`，严守 14/14 `forbid(unsafe_code)`）+ 单核 8 KiB L1 I-Cache 硬门禁（`H1/H2/H5<=6144, H3<=4096, H4<=2560`）+ `run_hart1..5` 外层反逃逸 + 精确 `.dram_bss` 扫描** | ❌ 业务 crate 写 `#[link_section]`（`rustc 1.99.1` 报错）；❌ 强压 5 核并集至 6 KiB；❌ 盲堆手写汇编撞破 HAL `unsafe=38/38` 门禁 |
| **6. PPE 原地改权 (`992-60`)** | ASCII `debugfs/ppe/qos_reweight` + 虚构 `REG_PPE_CAH_CTRL` + 死参数 `ppe_foe_stats` | **Generic Netlink (`"airoha_ppe"`, `CAP_NET_ADMIN`, ≤32 条二进制批处理 + `MIGRATE_HOST` 含 `L2_SUBFLOW`)**：同时更新待绑软件模板（`0xffff`）与已绑 SRAM 槽（`airoha_ppe_foe_commit_sram_entry`），4 道护栏（拒 SOE、`6RD` helper、Wi-Fi `CDM4` 绝不碰 `qdata`、`IB2_DSCP` 仅 opt-in），保留满血 16,384 SRAM FOE | ❌ ASCII debugfs 解析器；❌ 虚构 `REG_PPE_CAH_CTRL`；❌ 启 `FLOW_STATS` 把 16K SRAM 腰斩至 8K |
| **7. AI QoS 端到端管道** | 6 跳文本胶水：`BPF → RingBuf → C NDJSON → Sock → Rust JSON → debugfs + fork("tc")`；仅 `wan` 上行；代理放 Q4 (SP) | **双轨零胶水终极架构**：① **轨 1（0.4 µs 内核 `br-lan` TC-BPF 微树，0 BTF / 0 `CONNMARK_ACCT`）**：前 8/16 包分类 → 原地改 IP DSCP（保 ECN，直驱有线 QID 与 Wi-Fi SDO `qos_map`）→ 置独立 `0x20000000` 放行位（+ SOE `secpath` 豁免 + 心跳 fail-open）；② **轨 2（单进程 Rust `xr-box` 1–5 Hz 大脑）**：`xr-sys` 原生 `bpf(2)` + `NETLINK_GENERIC` (`992-60`) + `NETLINK_ROUTE` 调速（0 `fork("tc")`），单写者 `MIB13` 融进 `xr-npud`；③ **6 类 WRR4 对齐**（代理在 Q3 WRR 绝不进 SP Q4）；④ **方向解耦预建 HTB (`offload default 2` + 真 `ceil` + 64 KiB 10G 桶)** | ❌ 6 跳 NDJSON 文本胶水；❌ 依赖未开的 BTF kfunc / `ct packets`；❌ `EncryptedTunnelProxy` 进 Q4 严格优先级饿死全网；❌ 运行期 `TC_HTB_CREATE/DESTROY` 踢流 |
| **8. DTS 与无线环深** | 未回收 `npu-txpkt`；评估 `TX0/TX1→2048` | **板级 DTS 零风险回收 +20 MiB（`txpkt` 32→16 + `pkt` 28→24，`MemTotal→1,929 MiB`）** + 永久封禁 `EN7581_I2C2_RST`（`nct7802`！）与 HL-07；**维持 `TX0/TX1=1024`**（`2048` 需 +32 KiB 装不下 Buffer SRAM） | ❌ `TX0/TX1→2048`；❌ 缩 `npu-dma` 12 MiB（85% 满）；❌ 复位 `EN7581_I2C2_RST` |

---

## 3. 前置真机验证门（Wave 9 合拢后 RAM-only HIL 必测项）

以下 5 项经 12 路审查明确标注为“源码无法替代硅片实证”的硬件行为，已写入 Lane 6 `xr1710g-m4-hil-bench.sh --tier active`：
1. **PPE `REG_PPE_RAM_ENTRY/CTRL` 10G 并发原地改权无隐藏 Cache / 无包撕裂验证**（下一帧即时切通道）；
2. **`AIROHA_FOE_IB2_DSCP` 线缆改写与 ECN CE (`11`) 穿透性 `tcpdump` 实证**（未证前 `992-60` 保持 `IB2_DSCP` 仅 opt-in）；
3. **NPU `DMA_COPY ch 2`（Hart 5）76 B 实机自检** + **`0xFC2` D-Cache 失效在 AN7581 硅片上的 MSDU Page / TXDONE 零损坏回归**；
4. **`TDMA_TX_RING0` 非零 `DIDX` 热重载回读验证** + **带真实 Wi-Fi 7 STA 的 `RRO_BAND2` 物理归属 & HW A-MSDU `pack count` 实测**；
5. **SOE IPsec RX10 真实加解密流 + QDMA1 WAN LRO 8 环无黑洞 + 10G HTB `ceil` 借用 + RRUL 满载 p99 延迟保底实测**。
