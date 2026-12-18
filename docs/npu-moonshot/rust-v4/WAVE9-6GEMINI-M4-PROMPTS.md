# XR1710G Wave 9（M4 终极定稿版 v2）六路并行施工派发包

> **版本与合拢基线（2026-12-18 · 吸收 Wave 9-Pre 双轮 12 路 Gemini + DSH 独立证伪全部结论）**：
> - 主仓路径：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0` @ **`0c8efea8be`**，Wave 8-A/B/C 全量合拢且 RAM-only 真机验证 PASS，未 `git push`）
> - 兄仓 `/home/lishujun/projects/xr1710g-openwrt`（`127888aa29`）：**全程只读、严禁改动**
> - 双轮 12 路审查去重与裁决依据：
>   - [WAVE9-PRE-12LANE-SYNTHESIS.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md)
>   - [WAVE8-MERGE-AND-HIL-REPORT.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE8-MERGE-AND-HIL-REPORT.md)
>   - [FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md)

---

## 0. Wave 9 v2 六路并行铁律与锁定跨路契约（违者拒收）

### 0.1 绝对安全红线与零重叠分工矩阵

1. **严禁改主仓、严禁碰真机、严禁动网络与 Flash**：
   - `/home/lishujun/projects/xr1710g-npu-moonshot` 与 `/home/lishujun/projects/xr1710g-openwrt` **全程严格只读**！禁止执行 `git add/commit/checkout/reset/merge/switch/push`！
   - 严禁触碰 XR1710G 真机（`192.168.1.1` / `/dev/ttyUSB0`）、Flash、宿主机 `wlan0` / `enp44s0` / `ufw`！
   - **永久硬件安全禁区（绝不可触碰）**：
     - **`EN7581_USB_HOST_P1_U3_PHY_RST`（HL-07，共用 PCIe2 PHY）**；
     - **`EN7581_I2C2_RST`（Wave 9-Pre 新捕获安全阻断：实为 `i2c0@1fbf8000` `nct7802` 硬件风扇与温控芯片复位！）**；
     - **严禁将 Hart 7 用于 Wi-Fi TX**（`7 % 4 == 3` `HW_MUTEX` Bank 3 与 Hart 3 冲突）；**严禁让 Hart 6 触碰任何 `HW_MUTEX`**（`6 % 4 == 2` Bank 2）；
     - **严禁把热路径 Per-Hart 栈迁入 Data SRAM**（Wave 9-Pre 双轮证实 Data SRAM 为 ~10 cyc 共享未缓存 SRAM，迁栈无收益且引争用/溢出风险）。
   - 每路只在专属隔离目录 `work-parallel/wave9-m4-agent{1..6}-<slug>/` 内作业，导出基于 `0c8efea8be` 可干净 `git apply` 的 `PATCHES/*.patch` + `REPORT.md` + `HANDOFF.md`。

2. **六路文件严格零重叠矩阵**：
   - **Agent 1（NPU 双核无锁 Wi-Fi TX `Hart 2+5` + 真双向弹性 SPSC Token 池 + M1 `TDMA_TX_DIDX0` P0 + Hart 3 瓶颈扫清）**：
     - 允许：`zeroos-npu-rs/crates/npu-eagle-wifi/src/{bufid.rs, hart2_etxf.rs, hart3_ec3l.rs, lib.rs}`、`zeroos-npu-rs/crates/npu-wifi-init/`、`zeroos-npu-rs/crates/npu-wifi-hooks/src/lib.rs`、`zeroos-npu-rs/crates/npu-mbox-sram/src/ndbg.rs`、`zeroos-npu-rs/crates/npu-runtime/src/lib.rs`、`zeroos-npu-rs/crates/npu-hal-iface/src/lib.rs`、`zeroos-npu-rs/crates/an7581-npu-hal/src/lib.rs`（仅 `HartContext::dma_copy` 2 行 W1C 预清，严守 `LOC <= 600`、`unsafe <= 38`）、`zeroos-npu-rs/crates/npu-firmware/src/main.rs`（仅 H0 初始化 / H2 / H5 / H7 主循环 / `1..=5` quiesce / 遥测；不动 `CLUSTER_STORAGE` 段及 `poll_hart1/3/4_disjoint`）
   - **Agent 2（Data SRAM `.sram_hot` 热态搬迁 + 禁 Outliner/消 `memset` + LLD 按核连续 I-Cache + `0xFC2` + Hart 1/4/AQM/eMLSR 压缩）**：
     - 允许：`zeroos-npu-rs/crates/npu-firmware/{link.ld, src/sram_hot.rs}`、`zeroos-npu-rs/crates/npu-sram/src/lib.rs`、`zeroos-npu-rs/crates/npu-qos-aqm/src/{sta_q.rs, ecn.rs, mib.rs}`、`zeroos-npu-rs/crates/npu-eagle-wifi/src/{hart1_erxd.rs, hart4_erfl.rs, emlsr.rs, gate.rs}`、`zeroos-npu-rs/scripts/{build_dual_mode.sh, symbol-order.txt}`、`zeroos-npu-rs/.cargo/config.toml`，外加独立极小接缝补丁 `PATCHES/seam-main-sram-hot.patch`（`main.rs` 切 `.sram_hot` + `cold_hart3/4` 空环快判）与 `PATCHES/seam-erxd-msdu-batch.patch`（接入 Agent 1 `MsduPgPool::free_batch`）
   - **Agent 3（Linux 7.4 全量 Seam 3/QDMA/PPE/SOE/XSK P0 修复 `992-59` + Generic Netlink PPE 原地改权/主机迁移 `992-60` + MT76 Plan 2 MLO/PCIe2/MRRS `0045`）**：
     - 允许：仅新增 `target/linux/airoha/patches-7.4/992-59-net-airoha-fix-soe-rx10-wan-lro-htb-ceil-priority-6rd-ppe2-xsk.patch`、`target/linux/airoha/patches-7.4/992-60-net-airoha-ppe-add-genl-foe-qos-reweight-and-host-migrate.patch`、`package/kernel/mt76/patches/0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch`
   - **Agent 4（0.4 µs 内核 `br-lan` TC-BPF Pre-PPE-Bind 定点微树 + `firewall4` 独立闸门与 SOE 豁免 + FlowSense v2 全部缺陷修复）**：
     - 允许：`package/network/utils/xr1710g-flow-classifier/` 全目录、新增 `package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`
   - **Agent 5（单进程 ARM64 Rust `xr-box` 零胶水 AI QoS 大脑：`bpf(2)` + `NETLINK_GENERIC` + `NETLINK_ROUTE` + 单写者 `MIB13` + 全部 Wave 8 `xr-box`/`dae_guard`/`hotplug`/`irq`/`xr-cgroup2` 修复）**：
     - 允许：`package/utils/xr-box/` 全目录、`package/utils/xr-cgroup2/files/etc/init.d/xr-cgroup2`、新增 `target/linux/airoha/an7581/base-files/etc/{config,init.d}/xr-ai-qos`
   - **Agent 6（板级 DTS +20 MiB 内存回收与 `EN7581_I2C2_RST` 安全护栏 + 系统脚本/配置加固 + 单核 8 KiB I-Cache CI 门禁 + 10 万帧弹性池仿真 + 分层 RAM-only HIL 压测套件）**：
     - 允许：`target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts`、`target/linux/airoha/image/an7581.mk`、`target/linux/airoha/an7581/config-7.4`、`target/linux/airoha/an7581/base-files/{etc/init.d/qdma-irq-affinity, etc/init.d/xr-net-tuning, etc/hotplug.d/iface/57-xr1710g-net-tuning, etc/hotplug.d/net/53-xr1710g-net-tuning, usr/sbin/xr1710g-ab-backup, etc/init.d/xr1710g-bootcount, etc/init.d/xr-dae-guard, etc/hotplug.d/ieee80211/20-xr1710g-wireless-defaults}`、`zeroos-npu-rs/ci/check_npu_gates.py`、`zeroos-npu-rs/crates/n1-sim-tests/src/{chaos_wave9_m4.rs, cycle_model.rs, lib.rs}`、`zeroos-npu-rs/crates/n23-sim-tests/src/{chaos_wave9_h7.rs, lib.rs}`、`docs/npu-moonshot/rust-v4/{xr1710g-m4-hil-bench.sh, verify-xr1710g-dotconfig.sh, xr1710g-rust-v4.defconfig.fragment}`、`package/utils/npu-moonshot/tests/smoke.sh`

---

### 0.2 锁定跨路契约（三份精确 ABI，零歧义一次合拢）

#### 契约 A（Agent 1 ↔ Agent 2 ↔ Agent 6：NPU 弹性无锁 Token 池、单写者遥测与零 `CrossBandTxQueue`）
1. **0-SRAM-Delta 双向弹性 SPSC Token 池**（`npu_eagle_wifi::bufid::TxTokenElasticPool`，原地复用 Buffer SRAM `type 18` 精确 `0x4020 = 16,416 B`）：
   - `pub const TX_Q_SLOTS: u32 = 512;` / `pub const TX_Q_MASK: u32 = 511;`
   - `pub const TX_CENTRAL_SLOTS: u32 = 7_168;`（总容量 `512 + 512 + 7,168 = 8,192`，冷启及 `nputx0` 零溢出！）
   - 精确偏移（合计 `32 + 1,024 + 1,024 + 14,336 = 16,416 B = 0x4020 B`）：
     - `+0x0000`：`q0_head: u32`（单调递增，仅 Hart 2 写）
     - `+0x0004`：`q0_tail: u32`（单调递增，仅 Hart 3 写）
     - `+0x0008`：`q1_head: u32`（单调递增，仅 Hart 5 写）
     - `+0x000C`：`q1_tail: u32`（单调递增，仅 Hart 3 写）
     - `+0x0010`：`h3_top: u32`（Hart 3 私有 LIFO 栈顶 `0..=7168`）
     - `+0x0014`：`magic: u32`（`0x5450_4532` `"TPE2"`）
     - `+0x0018..0x0020`：8 B 保留对齐
     - `+0x0020..0x0420`：`Q0[512]: u16`（Band 0 / 6G / Hart 2 消费）
     - `+0x0420..0x0820`：`Q1[512]: u16`（Band 1 / 5G / Hart 5 消费）
     - `+0x0820..0x4020`：`H3_CENTRAL[7168]: u16`（Hart 3 单核私有自由栈，其他核永不访问；罕见 `host_in_non_sw` 帧直接从 `H3_CENTRAL` 弹出，0 静态冻结池！）
   - 公开方法：`init_elastic`、`init_elastic_excluding_bitset`、`pop_init_central`（供 Hart 0 `init_tdma_rx_hw` 预填充 2,048 槽）、`alloc_band_spsc(hal, band, out) -> usize`、`h3_push_central_batch(hal, toks)`、`h3_refill_spsc_queues(hal)`（**铁律：Hart 3 每次 `poll_txdone` 周期尾部无论有无新 TXDONE 报告均必须调用，防 `Q0`/`Q1` 饥饿！**）、`h3_pop_central_one(hal) -> Option<u16>`、`available_band(hal, band) -> u32`、`central_len(hal) -> u32`。
   - **每核私有 8-Token 缓存**：`EtxfState` 内置 `tok_cache: [u16; 8], tok_pos: u8, tok_avail: u8`，批末**绝不回写 `tail`**！L1 SER 顺序强制为 `Quiesce(1..=5) → flush H2/H5 tok_cache → 扫描 TDMA RX 排除位图 → init_elastic_excluding_bitset`。
2. **废除 `CrossBandTxQueue` 与 NPU `EmlsrRoute::Reroute`**：单一权威由 Host `mt7996_net_fill_forward_path()` 切健康兄弟 `(wdma_idx, wcid, bss)`；NPU 仅做 `TX_STALL` + `Pause`；若收到 `((w0 >> 25) & 1) != my_band` 异常描述符，安全 rearm 并递增 `band_mismatch` 计数，绝不写对端 TX 环。
3. **跨 Lane 1 ↔ Lane 2 锁定签名**：
   - `npu_eagle_wifi::bufid::MsduPgPool::free_batch(&self, hal: &H, ids: &[u16]) -> usize`（Agent 1 实现，Agent 2 经 `seam-erxd-msdu-batch.patch` 调用）；
   - `npu_eagle_wifi::emlsr_armed_count() -> u32` / `set_emlsr_armed_count(n: u32)`（Data SRAM 标量，`== 0` 时 Hart 2/5/3 零 uncached DRAM 读跳过 eMLSR 查表）；
   - `npu_eagle_wifi::hart2_etxf::EtxfState::poll_band_batch(hal, cfg, band, dma_ch, budget) -> u32`；
   - `npu_mbox_sram::ndbg::loop_tag::ETX1` + 单写者 `NdbgCounter`：`H5WorkCycles = 72, H5WorkFrames = 73, H5BusyCycles = 74, H5TotalCycles = 75, H1PpeTxEnq = 76, H1PpeTxKicks = 77, H1PpeFallbackTxq = 78`；
   - `npu_hal_iface::dma_copy_ch::{HOST_IN = 0, TX_BAND0 = 1, TX_BAND1 = 2, HOST_OUT = 3}`。
4. **Data SRAM `.sram_hot` 边界**：`__sram_hot_start >= 0x3E90_00E0`，`__sram_hot_end <= 0x3E90_3800`，`size <= 12,288 B`（实占 ~3.6 KiB，64 B 按核对齐分区），`__bss_end < 0x3E90_4000`（不动 `.op_scratch` / `.sram_guard1` / `.ndbg_win` / `.sram_priv`）。

#### 契约 B（Agent 3 ↔ Agent 5 ↔ Agent 6：Linux 7.4 `992-60` Generic Netlink `"airoha_ppe"` 二进制控制面）
- **Generic Netlink 家族**：
  - `AIROHA_PPE_GENL_NAME = "airoha_ppe"`，`AIROHA_PPE_GENL_VERSION = 1`（所有写命令强制 `GENL_ADMIN_PERM` / `CAP_NET_ADMIN`）
- **命令枚举（`enum airoha_ppe_genl_cmd`）**：
  - `AIROHA_PPE_CMD_UNSPEC = 0`
  - `AIROHA_PPE_CMD_REWEIGHT_BATCH = 1`（批量原地改权，单次最多 **32** 条 `AIROHA_PPE_ATTR_FLOW_ENTRY`）
  - `AIROHA_PPE_CMD_MIGRATE_HOST = 2`（按 LAN 主机 IP 批量迁有线 egress 通道，覆盖 `L4` 与 `FLOW_TYPE_L2_SUBFLOW`）
  - `AIROHA_PPE_CMD_GET_STATS = 3`（返回改权/迁移原子计数）
- **属性枚举（`enum airoha_ppe_genl_attr`）**：
  - `AIROHA_PPE_ATTR_UNSPEC = 0`
  - `AIROHA_PPE_ATTR_FLOW_ENTRY = 1`（binary，精确 `struct airoha_ppe_reweight_req`，**64 B**，`#[repr(C)]`，可重复最多 32 次，或放入 `NLA_NESTED` `AIROHA_PPE_ATTR_FLOW_LIST = 2`）
  - `AIROHA_PPE_ATTR_HOST_REQ = 3`（binary，精确 `struct airoha_ppe_migrate_host_req`，**32 B**，`#[repr(C)]`）
  - `AIROHA_PPE_ATTR_STATS = 4`（binary，精确 `struct airoha_ppe_reweight_stats`，**48 B**，`#[repr(C)]`）
  - `AIROHA_PPE_ATTR_APPLIED = 5`（`u32`，本次成功条数）
  - `AIROHA_PPE_ATTR_MISSED = 6`（`u32`，未命中条数）
- **精确二进制结构体（主机字节序，IP 地址与端口为网络字节序 `__be32`/`__be16`）**：
  ```c
  /* flags for airoha_ppe_reweight_req */
  #define AIROHA_PPE_RW_F_BIDIR            (1U << 0) /* 同时匹配正反向 5 元组 */
  #define AIROHA_PPE_RW_F_SET_CHAN         (1U << 1) /* 修改 QDMA channel (0..31) */
  #define AIROHA_PPE_RW_F_SET_DSCP         (1U << 2) /* 显式 opt-in 才改 IB2_DSCP (默认关闭!) */
  #define AIROHA_PPE_RW_F_INCLUDE_PENDING  (1U << 3) /* 同时更新未绑定软件模板 e->hash==0xffff */

  struct airoha_ppe_reweight_req { /* 精确 64 字节 */
      __u8   family;       /* AF_INET=2, AF_INET6=10 */
      __u8   proto;        /* IPPROTO_TCP=6, IPPROTO_UDP=17 */
      __u8   qid;          /* 0..7 必选 */
      __u8   chan;         /* 0..31 (仅 F_SET_CHAN 置位时生效) */
      __u8   dscp;         /* 0..63 (仅 F_SET_DSCP 置位时生效，保留低 2 bit ECN) */
      __u8   pad0;
      __u16  flags;        /* AIROHA_PPE_RW_F_* */
      __be16 sport;
      __be16 dport;
      __u32  reserved0;
      __be32 saddr[4];     /* IPv4 放 saddr[0]，其余清零 */
      __be32 daddr[4];     /* IPv4 放 daddr[0]，其余清零 */
      __u32  reserved1[4];
  };

  struct airoha_ppe_migrate_host_req { /* 精确 32 字节 */
      __u8   family;       /* AF_INET=2, AF_INET6=10 */
      __u8   target_chan;  /* 0..31 */
      __u8   egress_port;  /* 0=任意有线QDMA, 2=仅WAN(QDMA1), 4=仅LAN2(QDMA0) */
      __u8   pad0;
      __u16  max_entries;  /* 上限 256，0=默认 64 */
      __u16  flags;        /* 保留，须为 0 */
      __be32 host_ip[4];   /* IPv4 放 host_ip[0] */
      __u32  reserved[2];
  };

  struct airoha_ppe_reweight_stats { /* 精确 48 字节 */
      __u64 reweight_ok;
      __u64 reweight_pending_ok;
      __u64 reweight_miss;
      __u64 reweight_err;
      __u64 migrate_host_ok;
      __u64 migrate_host_skipped;
  };
  ```
- **4 道铁律护栏**：① 严禁修改 `AIROHA_FOE_TUNNEL` / `FLOW_TYPE_SOE_INPUT_OWNER`；② 使用统一 `airoha_foe_entry_fields()` 处理 `IPV6_6RD`/`DSLITE`/`BRIDGE`；③ Wi-Fi `FE_PSE_PORT_CDM4` **严禁碰 `qdata`**，仅更新 `l2->etype` 的 `AIROHA_FOE_MAC_WDMA_QOS`；④ 只读同步输出上述 6 项计数至 `/sys/kernel/debug/ppe/summary`，**绝不启用 `CONFIG_NET_AIROHA_FLOW_STATS`，保留满血 16,384 SRAM FOE**。

#### 契约 C（Agent 4 ↔ Agent 5 ↔ Agent 6：TC-BPF Pre-PPE-Bind 微树 Pinned Map ABI & 6 类 WRR4 映射）
- **6 类 WRR4 对齐映射表（严禁把代理放进 SP Q4..Q7！）**：
  | `class_id` | 名称 | QID | QDMA 调度类型 | DSCP（高 6 bit） | 护栏 |
  |---:|---|---:|---|---:|---|
  | `0` | `RealtimeGamingVoip` | `7` | **Strict Priority** | `46 (EF)` | 仅小包低速：`UDP && (hist_mtu+hist_large >= 400‰)` 严禁进入；速率超限自动降至 `2` |
  | `1` | `InteractiveControl` | `6` | **Strict Priority** | `34 (AF41)` | DNS/SSH/ACK/短握手；超字节自动降权 |
  | `2` | `InteractiveProxy` | `3` | **WRR (weight=8)** | `26 (AF31)` | 轻载代理/云游戏/视频会议（**绝不进 SP**） |
  | `3` | `StreamingVideo` | `2` | **WRR (weight=4)** | `18 (AF21)` | 视频流 / QUIC 视频（防云游戏误杀为 Bulk） |
  | `4` | `DefaultMixed` | `1` | **WRR (weight=2)** | `0 (CS0)` | 未知/混合隧道默认基线 |
  | `5` | `BulkElephant` | `0` | **WRR (weight=1)** | `8 (CS1)` | 持续象流 / BT / 下载 / 备份 |
- **独立 `skb->mark` 放行位（与 `dae` 100% 正交）**：
  - `XR_AI_QOS_READY_MARK = 0x2000_0000`（`dae` 直连放行位为 `0x4000_0000`；共存时组合 `0x6000_0000`；XFRM/SOE 流经 `meta secpath exists` 豁免绝不打标！）
- **Pinned BPF Maps（位于 `/sys/fs/bpf/tc/globals/`，零 BTF、零 `CONNMARK_ACCT`、`#[repr(C)]` 精确对齐）**：
  1. `xr_aiqos_cfg`（`ARRAY`, 1 entry, key `u32`, val `struct xr_aiqos_cfg` **32 B**）：
     `{ u32 version(=2), u32 flags(BIT0=enable_dscp, BIT1=enable_gate, BIT2=enable_host_chan), u32 gate_pkts(=8), u32 watchdog_ms(=10000), u64 heartbeat_ns, u32 htb_major(=1), u32 reserved }`
  2. `xr_model_nodes`（`ARRAY`, 64 entries, key `u32`, val `struct xr_tree_node` **16 B**）：
     `{ i32 threshold, u8 feat_idx(0..13), u8 is_leaf, u8 left_idx, u8 right_idx, u8 leaf_class(0..5), u8 leaf_dscp(0..63), u16 confidence_pm, u32 reserved }`（8 棵深度 ≤ 3 决策树，每树占 8 槽 `tree*8 + node`）
  3. `xr_host_chan_map`（`HASH`, 256 entries, key `struct xr_host_key` **20 B** `{ u8 family, u8 pad[3], __be32 ip[4] }`, val `struct xr_host_action` **16 B** `{ u8 wan_chan(0=default,1..31), u8 flags(BIT0=heavy_bulker, BIT1=demote_to_bulk), u8 max_dscp, u8 pad, u32 reserved[3] }`）
  4. `xr_host_stats_map`（`LRU_HASH`, 256 entries, key `struct xr_host_key` **20 B**, val `struct xr_host_stats` **64 B** `{ u64 total_bytes, u64 total_pkts, u32 active_flows, u32 class_flows[6], u64 last_seen_ns, u64 reserved }`）
  5. `xr_flow_metrics`（`PERCPU_ARRAY`, 1 entry, val `struct xr_flow_metrics` **64 B** `{ u64 pkts_seen, u64 classified, u64 dscp_rewrites, u64 gated_held, u64 failopen_bypass, u64 rb_emitted, u64 rb_drops, u64 reserved }`）
  6. `xr_flow_events`（`RINGBUF`, **256 KiB**）：沿用精确 **192 B** `struct xr_flow_event`（`xr1710g_flow_event.h:49-86`，100% 向前兼容！）

### 0.3 DSH Subagent 独立审查与诚实门禁铁律
- 每路完工后**必须**调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`，不覆写 `backend`/`model`）逐行审查所有 `PATCHES/*.patch`、边界/并发/安全条件与测试输出；全部 Blocker/Major 闭合至 **PASS** 后写入 `REPORT.md`。
- **绝对禁止作弊**：严禁用间接跳转/外层空壳躲避门禁、严禁放宽 `forbid(unsafe_code)`（14/14 crate 铁律）或突破 `an7581-npu-hal` (`LOC<=600, unsafe<=38`) / `npu-firmware` (`FW_UNSAFE<=70`) TCB 门禁。

---

## Prompt 1 · Wave 9 v2 Agent 1（NPU 双核无锁 Wi-Fi TX `Hart 2+5` + 真双向弹性 SPSC 池 + `TDMA_TX_DIDX0` P0 + Hart 3 解锁）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 1（NPU 双核无锁 Wi-Fi TX 与数据面除障实现者：将闲置 Hart 5 盘活为 5G Band 1 专属 TX 核，与 Hart 2 6G Band 0 构成双核 1,600 MHz 零锁并发 TX；按 Wave 9-Pre 双轮证伪胜出架构落地「0-SRAM 增量 `H3_CENTRAL(7168)+Q0(512)+Q1(512)` 真双向弹性无锁 SPSC Token 池」；闭合 `TDMA_TX_DIDX0` P0、移除损坏的跨频 `Reroute`/`CrossBandTxQueue`、扫清 Hart 3 全套 P1 热点，并把 `fasttab+tunnel_h5+frag` 迁至 Hart 7，绝不碰 Hart 7 做 Wi-Fi TX、绝不让 Hart 6 碰任何 `HW_MUTEX`）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent1-dual-tx-elastic-spsc/`
  - 先复制 `zeroos-npu-rs/` 到隔离目录编译测试，最终产出干净 `PATCHES/*.patch`（可 `git apply` 到 `0c8efea8be`）+ `REPORT.md` + `HANDOFF.md`。
- **允许修改的文件（严格零重叠）**：
  - `zeroos-npu-rs/crates/npu-eagle-wifi/src/{bufid.rs, hart2_etxf.rs, hart3_ec3l.rs, lib.rs}`
  - `zeroos-npu-rs/crates/npu-wifi-init/`（`context.rs`, `handlers_set.rs`, `sram_layout.rs`, `tests/mt7996_handshake.rs`）
  - `zeroos-npu-rs/crates/npu-wifi-hooks/src/lib.rs`
  - `zeroos-npu-rs/crates/npu-mbox-sram/src/ndbg.rs`
  - `zeroos-npu-rs/crates/npu-runtime/src/lib.rs`
  - `zeroos-npu-rs/crates/npu-hal-iface/src/lib.rs`（仅新增 `dma_copy_ch` 常量）
  - `zeroos-npu-rs/crates/an7581-npu-hal/src/lib.rs`（仅在 `HartContext::dma_copy` 补 2 行 W1C 预清 + `fence_rw()`，**严守 `LOC <= 600`、`unsafe <= 38`**！）
  - `zeroos-npu-rs/crates/npu-firmware/src/main.rs`（仅改 H0 初始化 / H2 / H5 / H7 循环 / `1..=5` quiesce / 遥测 / 空转上限 / beat 节流；**禁止改动** `CLUSTER_STORAGE` 段属性及 `poll_hart1/3/4_disjoint`）
- **禁止修改**：`link.ld`、`npu-sram`、`npu-qos-aqm`、`hart1_erxd.rs`、`hart4_erfl.rs`、`emlsr.rs`、`gate.rs`、`check_npu_gates.py`、内核、`xr-box`、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 A）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`

### 2. 必须实现的 7 项核心任务
1. **【P0 · 修复 M1 `TDMA_TX_RING0` `TDMA_TX_DIDX0` 失步】**：
   - 在 `npu-wifi-init/src/context.rs` `init_tdma_tx_hw()` 停 `TDMA_GLB_CFG` bit 0 后回读 `let hw_dtx = hal.read32(0x1FB5_080C) & 0x7FF;`，写入 `TDMA_TX_RING0_IDX (0x1FB5_0808) = hw_dtx`，存入 `WifiInitContext::tdma_tx_init_idx`；
   - 在 `main.rs` 每次重初始化同步 `erxd.tdma_tx_widx = hw_dtx`（注意不要改动 `hart1_erxd.rs`，如 `tdma_tx_widx` 已有公开字段/方法直接设置，若需新增 `set_tdma_tx_ring(base, init_idx)` 则把 6 行调用接缝放进 `HANDOFF.md` 或与 Agent 2 协同）。
2. **【P0 · 0-SRAM 增量真双向弹性无锁 SPSC Token 池 (`TxTokenElasticPool`)】**：
   - 在 `bufid.rs` 严格按 §0.2 契约 A 实现 `TxTokenElasticPool`：原地复用 `type 18`（`0x4020 = 16,416 B`）= `32 B` 头 + `Q0[512]` (`1,024 B`, H3→H2) + `Q1[512]` (`1,024 B`, H3→H5) + `H3_CENTRAL[7168]` (`14,336 B`, Hart 3 私有 LIFO 栈)，精确 `8,192` 槽、单调 `u32` 指针 `& 511`、**0 `HW_MUTEX 3/4`**、**0 静态 `H3_HOST_IN_RESERVE` 冻结**！
   - 实现 `init_elastic`、`init_elastic_excluding_bitset`（L1 SER 排除 TDMA RX 0/1 在途 2,048 Token）、`pop_init_central`、`alloc_band_spsc`、`h3_push_central_batch`、`h3_refill_spsc_queues`（单次循环先压 `H3_CENTRAL` 再按 `q_used < 512` 补水 `Q0`/`Q1`，`wmb()` 后写 `tail`）、`h3_pop_central_one`（供罕见 `host_in_non_sw` 直接弹出）；保留旧 `TxTokenPool` 保证既有单测 0 回归；
   - 在 `bufid.rs` 新增 **`MsduPgPool::free_batch(&self, hal, ids: &[u16]) -> usize`**（单次 `HW_MUTEX 19` 批量释放最多 16 页，供 Agent 2 `hart1_erxd.rs` 调用）；
   - 更新 `npu-wifi-init`（`init_hardware_pools`、`init_tdma_rx_hw` 从 `H3_CENTRAL` 弹 2,048 槽、`rebuild_tx_token_pool_excluding_tdma_rx`、`sram_layout.rs` 编译期断言 `32 + 1024 + 1024 + 14336 == 0x4020`、`tests/mt7996_handshake.rs`）。
3. **【P0 · 双核独立 `ETXF` + 私有 8-Token 缓存 + 删除坏 `Reroute`/`CrossBandTxQueue` + `WDMA_QOS` 读取】**：
   - 在 `EtxfState` 新增每核私有 `tok_cache: [u16; 8], tok_pos: u8, tok_avail: u8`，删除批末 `return_unused_tokens` 回写 `TAIL_OFF`（根治 SPSC 竞态 P0！）；提供 `clear_tok_cache()` 供 L1 SER 重建前调用；
   - 新增 `EtxfState::poll_band_batch(hal, cfg, band, dma_ch, budget) -> u32`，将 `tx_ring_push_host_txd` 的 `dma_copy` 参数化为 `dma_ch`（`ch 1` 归 Hart 2，`ch 2` 归 Hart 5，超时/失败直退现有 19-word CPU 拷贝）；
   - **删除 NPU 数据面 `EmlsrRoute::Reroute` 跨频直投，不建 `CrossBandTxQueue`**：若收到 `((w0 >> 25) & 1) != my_band` 异常描述符，安全 rearm 并计 `band_mismatch`；在 `lib.rs` 新增 `mirror_live_tx_cidx_band(band, cidx)`（单写者）与 Data SRAM 标量 `emlsr_armed_count()` / `set_emlsr_armed_count()`（`==0` 时 H2/H5/H3 零 uncached 读直接旁路 eMLSR！）；
   - **打通 Wi-Fi `WDMA_QOS`（`w0[28:26]`）**：在 `hart2_etxf.rs` 读取 `let wdma_qos = ((w0 >> 26) & 0x7) as u8;`；当 `MIB30` bit 3 (`WIFI_TX_WDMA_DSCP_REMARK`) 启用且 `wdma_qos != 0` 时，执行轻量安全 RFC 1624 增量 IPv4 校验和 / IPv6 TC 高 6 位 DSCP 原地改写（严格保留低 2 位 ECN，检查 EtherType 与包长边界，0 `unsafe`，`wdma_qos == 0` 零额外周期！），使 post-bind `992-60` 改权 100% 确定性地驱动 MT7996E SDO `qos_map` 空口 EDCA！
   - 清理 `hart2_etxf.rs` / `hart3_ec3l.rs` 旧注释（如 `tx_ring_desc_base` 实为 Buffer SRAM `type 1`、8,192 Token、1,024 槽深度）。
4. **【P0 · Hart 3 (`EC3L`) 全部 P1 瓶颈扫清与可靠性修复】**：
   - 使用 `TxTokenElasticPool`（0 `HW_MUTEX 4`），且**每轮 `ec3l` 无论有无 TXDONE 均调用 `h3_refill_spsc_queues()` 防 `Q0`/`Q1` 饥饿**；
   - 移除 `txq[0]` 上多余的 `HW_MUTEX 10 (EAGLE_TXQ)`（Hart 3 为 `txq[0]` 唯一生产/消费者，保留内存屏障，省 200 cyc/报！）；
   - **修复 `drain_out_txq_band(1)` 满环静默丢帧**：对 `host_out_full` 与 `band == 0` 一样保留表项重试（对 `dma_addr_rejects` 仍安全释放）；
   - **保护 Host-SW TXFREE 防队头阻塞**：在 `ppe_wifi_buf_enqueue` 写 `txq[0]` 前检查剩余空槽，若 `<= 64` 则停止入队把帧留在 `PPE_WIFI_BUF` FIFO 留待下轮，最后 64 槽专供 `forward_txdone_to_host`！
   - 在 `handle_token` 加 `emlsr_armed_count() == 0` 零开销跳过 + 批内 `last_non_emlsr_wcid` 缓存（省 Hart 3 15–20% 算力！）；
   - 安全消除 `ec3l_poll_txdone_body` / `drain_out_txq_band` / `drain_ppe_wifi_buf` 中触发 `<memset>` 的 `[0u16; 16]` 初始化（严守 `#![forbid(unsafe_code)]`，改写为不触发 `call memset` 的安全循环或显式赋值，并用 `llvm-objdump` 验证 0 `memset` 调用！）；
   - 选配 Cargo feature `dcache-txdone-0xfc2`（默认开）：校验 `(rx_pkt_buf_base & 0x3F) == 0` 后，先 uncached 读 `hdr` 取 `raw_len`（截断至 `1,844 B`）→ 动态 `0xFC2` 失效对应 64 B 行 → cached 读 payload（永不 cached 写），省 ~1,900–2,600 cyc/典型报！
5. **【P0 · `npu-firmware` 双核接线、控制面完整迁移、5 核 Quiesce、精确遥测与低上限空转】**：
   - `npu-mbox-sram/src/ndbg.rs`：新增 `loop_tag::ETX1` 与单写者 `NdbgCounter::{H5WorkCycles=72, H5WorkFrames=73, H5BusyCycles=74, H5TotalCycles=75, H1PpeTxEnq=76, H1PpeTxKicks=77, H1PpeFallbackTxq=78}`；
   - `npu-wifi-hooks/src/lib.rs` & `npu-runtime/src/lib.rs`：在 `EagleWifiHooks` 增加 `pub etxf1: EtxfState`（不再加 `CrossBandTxQueue`！），更新 `reset_states`（清空 `etxf.clear_tok_cache()` + `etxf1.clear_tok_cache()`）；在 `Neon4WifiHooks` 新增 `poll_hart5_etxf`；
   - `npu-firmware/src/main.rs`：
     - **Hart 2** (`nputx1`)：仅跑 `band = 0`（6G / DMA ch 1），`loop_tag::ETXF`，单写 `LIVE_TX_CIDX[0]`；
     - **Hart 5** (`nputx1`)：改 `run_hart5_etxf1` 专跑 `band = 1`（5G / DMA ch 2），`loop_tag::ETX1`，上报 `H5*`（`nputx0` 休眠）；
     - **Hart 7**：接管原 Hart 5 全部控制面——**`fasttab.poll_mib` + `tunnel_h5.poll_mib_cmd_clanker_v1 (MIB25)` + `frag.sweep_timeouts`**（与 `tunnel_h7`/`tr471` 共存，**绝不碰 Wi-Fi TX / `HW_MUTEX`**）；将 `l4s_init_window` 移至 `init_hart0_subsystems`，并在 `init_hart0_subsystems` 写入 `ndbg` `SramAllocs`/`SramUsed` 修复实机 0 上报；
     - **Hart 6**：保持 AOT + 遥测（0 `HW_MUTEX`），将 `50_000_000` 校准为 `40_000_000`（精确 50 ms @ 800 MHz）并修正注释；`publish_eagle_telemetry` 汇总 `etxf0 + etxf1` 并区分 `tdma_tx_sent` vs `host_tx_sent`；
     - **5 核 Quiesce**：`read_wifi_busy_mask()` / `wait_wifi_harts_quiescent()` 扩展至 `1..=5`；
     - **空转延迟与 Beat 节流**：数据面 H1/H2/H5 退避上限压降至 `128 -> 256 -> 512 -> 1,024 cyc`（`1.28 µs`），H3/H4 至 `256 -> ... -> 2,048 cyc`（`2.56 µs`）；H1–H5 的 `ndbg.beat` 按每 64 轮节流。
6. **【P2 · `an7581-npu-hal` `HartContext::dma_copy` W1C 预清】**：在 `an7581-npu-hal/src/lib.rs:347-372` 补齐 `write32(DMA_COPY_STATUS, mask)` 预清 + `fence_rw()`，确保 `LOC <= 600`、`unsafe <= 38` 门禁全绿！
7. **在 `HANDOFF.md` 写明与 Agent 2 / Agent 6 的精确接缝**：含 `EagleWifiHooks` 实测字节大小、`main.rs` 改动行区、`FW_UNSAFE` 计数、`tdma_tx_init_idx` 给 `ErxdState` 的同步接口。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离副本全绿通过：
  - `RUSTFLAGS="-D warnings" cargo test --workspace --offline`（含弹性 SPSC 8,192 满容/冷启/`nputx0`/L1 SER/单频 5,632 突发/Hart 3 零 TXDONE 补水/`txq[0]` 64 槽保留/`band==1` 重试/RFC 1624 DSCP 改写单测！）
  - `bash scripts/build_dual_mode.sh && python3 ci/check_npu_gates.py --strict-wave3-hot`（7/7 PASS，`RV32A=0`、`panic/fmt=0`、`hot_div/rem=0/0`、`max_hot_frame <= 128 B`、`max_hot_cg_frame <= 128 B`、`14/14 forbid(unsafe)`、`HAL LOC<=600 / unsafe<=38`、`FW_UNSAFE <= 70`）
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查并发安全、内存序、DMA ch 隔离、5 核 quiesce、L1 SER 守恒与 `0xFC2` 时序，修完所有 Blocker/Major 至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent1-dual-tx-elastic-spsc/PATCHES/*.patch`
- `work-parallel/wave9-m4-agent1-dual-tx-elastic-spsc/REPORT.md`
- `work-parallel/wave9-m4-agent1-dual-tx-elastic-spsc/HANDOFF.md`
```

---

## Prompt 2 · Wave 9 v2 Agent 2（Data SRAM `.sram_hot` 搬迁 + 禁 Outliner/消 `memset` + LLD 按核连续 I-Cache + `0xFC2` + Hart 1/4/AQM 优化）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 2（AN7581 Data SRAM、每核私有 8 KiB L1 I-Cache 与 RV32IMC 代码生成极限优化者：吸收 Wave 9-Pre 双轮实证突破——① 去重后将热运行态与 eMLSR 镜像迁入 Data SRAM `.sram_hot`（严禁迁栈、不动 `.op_scratch`）；② 启用 `-C llvm-args=-enable-machine-outliner=never` 彻底消灭 40 个 +64 KiB 远跳 `OUTLINED_FUNCTION_*` 与热路径 `<memset>`；③ 用 LLD `--symbol-ordering-file` 实现零 `unsafe` 按核连续 I-Cache 布局，严守 14/14 `#![forbid(unsafe_code)]`；④ 落地 Hart 1 `tdma_tx_didx_cached`、`2×0xFC2` MSDU Page、`ecn.rs` `read32` 合并与纯 Rust 热冷拆体，把每核独立闭包压至 8 KiB L1 I-Cache 之内！）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent2-sram-hot-icache-codegen/`
  - 先复制 `zeroos-npu-rs/` 到隔离目录编译测试，导出主补丁 `PATCHES/0001..*.patch` 与两个极小接缝补丁 `PATCHES/seam-main-sram-hot.patch`、`PATCHES/seam-erxd-msdu-batch.patch`。
- **允许修改的文件（严格零重叠）**：
  - `zeroos-npu-rs/crates/npu-firmware/link.ld`
  - `zeroos-npu-rs/crates/npu-firmware/src/sram_hot.rs`（新增）
  - `zeroos-npu-rs/crates/npu-sram/src/lib.rs`
  - `zeroos-npu-rs/crates/npu-qos-aqm/src/{sta_q.rs, ecn.rs, mib.rs}`
  - `zeroos-npu-rs/crates/npu-eagle-wifi/src/{hart1_erxd.rs, hart4_erfl.rs, emlsr.rs, gate.rs}`
  - `zeroos-npu-rs/scripts/build_dual_mode.sh`、`zeroos-npu-rs/scripts/symbol-order.txt`（新增）、`zeroos-npu-rs/.cargo/config.toml`
  - 独立接缝补丁 `PATCHES/seam-main-sram-hot.patch`（仅覆盖 `main.rs` 切换 `.sram_hot`、删除重复 512 B `rro_addr_elem_bases`、以及给 `cold_hart3_host_queues`/`cold_hart4_pg_rings` 增加空环快速跳过 + `#[cold]`）
  - 独立接缝补丁 `PATCHES/seam-erxd-msdu-batch.patch`（仅 15 行：在 `hart1_erxd.rs` 中将本地 16 页批释放接入 Agent 1 契约 A 的 `MsduPgPool::free_batch`；主补丁中先安全复用已有 `free_one` 循环，确保主补丁单独在 `0c8efea8be` 上 100% 编译通过！）
- **禁止修改**：`bufid.rs`、`hart2_etxf.rs`、`hart3_ec3l.rs`、`npu-wifi-init`、`npu-wifi-hooks`、`ndbg.rs`、`npu-runtime`、`an7581-npu-hal`、`check_npu_gates.py`、内核、`xr-box`、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 A）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`

### 2. 必须实现的 5 项核心任务
1. **【P0 · Data SRAM `.sram_hot`（~3.6 KiB，坚决不迁栈、不动 `.op_scratch`）】**：
   - 在 `link.ld` 的 `.bss` 内新增 `.sram_hot`（导出 `__sram_hot_start`、`__sram_hot_end`），静态断言 `__sram_hot_start >= 0x3E9000E0`、`__sram_hot_end <= 0x3E903800`、`__bss_end < 0x3E904000`；保持 `8×16 KiB` 栈在 Cached DRAM，保持 `.op_scratch`/`.sram_guard1`/`.ndbg_win`/`.sram_priv` 原位不动！
   - 在 `npu-sram/src/lib.rs` 登记 `DATA_SRAM_HOT_BUDGET = 12 * 1024` 编译期断言；
   - 新增 `npu-firmware/src/sram_hot.rs`：
     - 定义 `#[repr(C, align(64))] pub struct HotDatapathSram` 置于 `#[link_section = ".sram_hot"]`（每核可变状态按 64 B 分区隔离，消除外层重复的 512 B `rro_addr_elem_bases`；包含 `EMLSR_ARMED_COUNT: u32` + 1 KiB `wcid_slot` 镜像 + 为 Agent 1 `etxf1` 预留说明）；
     - **严控 `FW_UNSAFE <= 70`（当前 68/70 仅余 2 槽！）**：通过将 `main.rs` 中重复分散的 `cluster_uncached_ptr()` `unsafe` 访问收敛进 `sram_hot.rs` 统一安全访问器，使合入 `seam-main-sram-hot.patch` 后总 **`FW_UNSAFE <= 68`**！
     - 提供零栈膨胀 `init_sram_hot()`（在 Hart 0 启动时清零，不放 `.rodata` 大模板）+ 编译期 `size_of::<HotDatapathSram>() <= 12_288` 断言。
2. **【P0 · 消灭 40 个 `OUTLINED_FUNCTION_*`、安全消除热 `<memset>` 与 LLD 按核连续 I-Cache 布局】**：
   - 修复 `scripts/build_dual_mode.sh:35` 不再粗暴覆写 `.cargo/config.toml`；启用经本机 `rustc 1.99.1` 实测有效的 **`-C llvm-args=-enable-machine-outliner=never`**（注意必须是 `never` 而非 `false`！验证 `llvm-objdump` 输出 `OUTLINED_FUNCTION` 数量严格为 **0**！）；
   - **严禁在 `#![forbid(unsafe_code)]` 业务 crate 写 `#[link_section]`**！在 `scripts/build_dual_mode.sh` + `scripts/symbol-order.txt` 使用 `rust-lld` 原生 **`-C link-arg=--symbol-ordering-file=...`**，按 `[hot_asm → shared_hot → h1_erxd → h2_h5_etxf → h3_ec3l_txdone → h4_erfl_rx]` 连续排布热函数，把单核物理跨度从 `~65 KiB` 压降至 **`<= 8,192 B`**，同时 100% 保持 14/14 crate `#![forbid(unsafe_code)]`！
   - 试点 `-C target-feature=+relax` + `-C link-arg=--relax-gp` 验证 `(gp)` 寻址：若本机 `rustc 1.99.1` 在 `-D warnings` 下无阻塞则启用并汇报 `(gp)` 指令数；若产生无法消除的 unstable feature 告警则保持安全关闭并如实记录实测结果；
   - 在 `hart4_erfl.rs` 安全重构 `refill_rx_ring_fill` / `refill_pg_ring_fill` 消除外调 `<memset>`（**严禁使用 `MaybeUninit::assume_init()`**，用安全逐项赋值/紧凑数组构造，并通过 `llvm-objdump` 证实 0 `<memset>` 远跳！）。
3. **【P0 · Hart 1 (`ERXD`) 三大热路径加速 + `v3_rxd_frame` 深度压缩】**：
   - **缓存 `TDMA_TX_DIDX0`**（消每帧 40-cyc MMIO 读）：在 `ErxdState` 新增 `tdma_tx_didx_cached: u32`，仅当 `(cached - cidx - 1) & 0x7FF < TDMA_TX_MIN_FREE_SLOTS` 时刷新 `TDMA_TX_DIDX0_REG`；新增 `set_tdma_tx_ring(base, init_idx)` 供 Agent 1 重初始化同步 `tdma_tx_widx` 与 `tdma_tx_didx_cached`；
   - **批量 16 页回收 MSDU PG**：在 `ErxdState` 新增 `[u16; 16]` 本地回收缓冲并在命令尾全量 flush（主补丁循环调 `free_one` 保持 100% 可单独编译，`seam-erxd-msdu-batch.patch` 切为 Agent 1 `MsduPgPool::free_batch`）；
   - **移除 SPSC `txq[1]` / `mseg[1]` 上多余的 `HW_MUTEX 10 (EAGLE_TXQ)`**（Hart 1 为唯一生产者、Hart 3 无锁消费，保留 owner-bit + `fence_rw()`！）；
   - **选配 feature `dcache-rro-0xfc2`（默认开）加速 128 B MSDU Page**：严守顺序 **uncached 读 `owner` + `rmb()` → `2×0xFC2` 失效两条 64 B 行 → cached 读 5×4 RXD 词 → uncached 写 `owner` 重武装（`next` 保持 uncached，每次重获所有权必重新 `0xFC2`！）**，每页省 ~1,340 cyc（~268 cyc/帧），补齐 `SimBus` 缓存一致性单测；
   - 将 `v3_rxd_frame`（612 B, 11×`lui`）的罕见多段 `mseg` 分支拆为 `#[cold] #[inline(never)] v3_rxd_mseg_slow`，将 `process_rro_v3_elem`（742 B）的异常/超时冷分支拆出，力争单核 H1 闭包 `< 3,800 B`！
4. **【P1 · `npu-qos-aqm` & `emlsr.rs` 精修】**：
   - `npu-qos-aqm/src/sta_q.rs`：将 `check_enqueue_active`（1,044 B, 53 br）中的 CoDel 丢包状态机 + `isqrt` 与 ECN 标记慢路径拆出为 `#[cold] #[inline(never)]`，把热体压至 **`<= 450 B`**（减少 ≥55%！），0 警告、0 `unsafe`、0 乘除回归；
   - `npu-qos-aqm/src/ecn.rs`：在对齐前提下把 4–7 次 uncached `read8` 合并为 1–2 次 `read32` 读以太/IPv4/IPv6 包头（CE 写回维持 uncached posted 写），省 ~150–240 cyc/拥塞帧，补齐全套对齐/VLAN/PPPoE/IPv4/IPv6 单测；
   - `npu-eagle-wifi/src/emlsr.rs`：在 `emlsr.rs:189` 为 `sent.wrapping_sub(done)` 增加下溢钳位护栏（`> 0x7FFF_FFFF` 视作 `0`），杜绝单次异常永久锁死 `TX_STALL`！
5. **【P1 · 诚实冷热分离接缝 (`seam-main-sram-hot.patch`)】**：
   - 在 `run_hart3_ec3l` / `run_hart4_erfl` 调用 `cold_hart3_host_queues` / `cold_hart4_pg_rings` 之前增加廉价的**空环快速跳过门控 + `#[cold]`**，使空闲态真正零触达冷代码（非伪装搬家），并在 `REPORT.md` 给出精确逐核字节、物理跨度、Outliner/memset 计数、`FW_UNSAFE` 对照表。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离副本（应用全部补丁含 `seam-main-sram-hot.patch`）运行全绿：
  - `RUSTFLAGS="-D warnings" cargo test --workspace --offline`
  - `bash scripts/build_dual_mode.sh && python3 ci/check_npu_gates.py --strict-wave3-hot`（7/7 PASS，`RV32A=0`、`panic/fmt=0`、`hot_div/rem=0/0`、`max_hot_frame <= 128 B`、`max_hot_cg_frame <= 128 B`、`14/14 forbid(unsafe)`、`FW_UNSAFE <= 70`、`__bss_end < 0x3E904000`）
  - `llvm-objdump` 实证：`OUTLINED_FUNCTION = 0`、`hart4_erfl` `memset = 0`、单核 `H1/H2/H3_hot/H4_hot` 均 `< 6,144 B` 且物理跨度 `<= 8,192 B`！
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）核查：无门禁作弊、`0xFC2` 缓存时序严密、Data SRAM 无越界、`FW_UNSAFE <= 70`、纯 Rust 语义零退化，修至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent2-sram-hot-icache-codegen/PATCHES/0001..*.patch`
- `work-parallel/wave9-m4-agent2-sram-hot-icache-codegen/PATCHES/seam-main-sram-hot.patch`
- `work-parallel/wave9-m4-agent2-sram-hot-icache-codegen/PATCHES/seam-erxd-msdu-batch.patch`
- `work-parallel/wave9-m4-agent2-sram-hot-icache-codegen/REPORT.md` & `HANDOFF.md`
```

---

## Prompt 3 · Wave 9 v2 Agent 3（Linux 7.4 全量 Seam 3/HTB/PPE/XSK P0 修复 `992-59` + Generic Netlink PPE 改权 `992-60` + MT76 Plan 2 `0045`）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 3（Linux 7.4 内核以太/PPE/QDMA/SOE/XSK 除障与 Generic Netlink 改权控制面 + MT76 Plan 2 无线驱动修复工程师：一次性闭合 Wave 9-Pre 双轮独立证伪捕获的 5 项内核 P0 缺陷、用干净安全的 Generic Netlink `"airoha_ppe"` 二进制控制面取代被证伪的 ASCII debugfs/`REG_PPE_CAH_CTRL`/`ppe_foe_stats` 草案，并补齐 MT76 Plan 2 MLO/eMLSR/PCIe2/MRRS 补丁 `0045`）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent3-kernel-p0-fixes-genl-ppe-mt76/`
  - 将已打完 Wave 8 全套补丁（`992-53..58`、`993-01..28`、`994-01`、`995-01`）的 `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4` 与 `mt76-2026.11.25~acb7b1c8` 所需子目录复制到隔离目录开发、交叉编译与跑单测！
- **允许产出的补丁（仅新增这 3 份，严格零重叠、绝不改写既有补丁！）**：
  1. `target/linux/airoha/patches-7.4/992-59-net-airoha-fix-soe-rx10-wan-lro-htb-ceil-priority-6rd-ppe2-xsk.patch`
  2. `target/linux/airoha/patches-7.4/992-60-net-airoha-ppe-add-genl-foe-qos-reweight-and-host-migrate.patch`
  3. `package/kernel/mt76/patches/0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch`
- **禁止修改**：`zeroos-npu-rs/`、`xr-box/`、`xr1710g-flow-classifier/`、`firewall4/`、DTS、`config-7.4`、已有 `992-01..58`/`993-*`/`994-*`/`995-*`/`mt76 0001..0044`、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 B — **所有 Genl 命令/属性/结构体字节布局必须一字不差！**）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`
  - `build_dir/.../linux-7.4-rc4/drivers/net/ethernet/airoha/{airoha_eth.c, airoha_eth.h, airoha_ppe.c, airoha_ppe_debugfs.c, airoha_regs.h, airoha_soe.c}`
  - `build_dir/.../mt76-2026.11.25~acb7b1c8/mt7996/{main.c, dma.c, pci.c, npu.c, mac.c}`

### 2. 必须实现的 3 份核心补丁
1. **【P0 · `992-59`：闭合全部 5 项 Wave 8-B / Seam 3 内核 P0 + 3 项 P1】**：
   - **[P0-1] SOE 专用 RX 环 10 分配修复**：将 `airoha_qdma_rx_irq_all_bank_mask()` 移出 `#if IS_REACHABLE(CONFIG_NET_AIROHA_SOE)` 使其对全配置可用；`airoha_qdma_init_rx()` 按 `active_mask = airoha_qdma_rx_irq_all_bank_mask(qdma); if (qdma->eth->soe_present) active_mask |= BIT(AIROHA_SOE_RX_RING);` 分配非 LRO RX 环；保留 `hw_init()` 对 QDMA0 ring 10 的 `airoha_qdma_set_rx_irq(qdma, 10, true)`！
   - **[P0-2] QDMA1 (WAN) LRO Ring 31 黑洞 + 6 孤儿 RX 环 + 停环次序修复**：`airoha_qdma_lro_rings_alloc()` 改用 `airoha_qdma_rx_irq_all_bank_mask(qdma)`；将 QDMA1 的 `airoha_qdma_lro_en_mask(qdma)` 对齐至 `GENMASK(30, 23)`（同步新增 per-QDMA 描述符数量助手使 QDMA1 ring 23 使用 32 槽 LRO 深度、QDMA0 ring 23 保持 128 槽！）；修复 `airoha_qdma_lro_rings_free()` 停环次序：先停 LRO IRQ + `synchronize_irq()` + `napi_disable()`，再清 `REG_RX_RING_SIZE/BASE` 等 `REG_RX_DMA_IDX` 静止，最后 `netif_napi_del` 与释放内存！
   - **[P0-3] 修复 HTB 启停触发 SOE 流 UAF**：在 `airoha_ppe_invalidate_port_flows()` 与 `noalloc` 路径改为复用 `airoha_ppe_flow_offload_remove(eth, e)`，确保 `airoha_ppe_soe_quiesce()` + `airoha_soe_ppe_flow_del()` + `airoha_ppe_soe_resume()` 完整执行！
   - **[P0-4] 修复硬件 HTB 忽略 `opt->ceil` 与 10G 4 KiB 桶截断**：在 `airoha_qdma_set_tx_rate_limit()` 拆分 `cir = opt->rate` 写 `TRTCM_COMMIT_MODE (0)` 与 `pir = max(opt->ceil, opt->rate)` 写 `TRTCM_PEAK_MODE (1)`；桶深按 `roundup_pow_of_two(max3_t(u32, opt->quantum, MIN_TOKEN_SIZE, 2 * bytes_per_25us_tick))` 钳位至 `128 KiB (MAX_TOKEN_SIZE_OFFSET=17)`，确保 10G 获得 64 KiB (`shift=16`) 而非 4 KiB！
   - **[P0-5] 统一 `skb->priority` 编码消除 HTB 与 PPE 冲突及 50% SP 队列污染**：在 `airoha_ppe_foe_entry_prepare()` 与 `airoha_dev_xmit()` 中，当 `TC_H_MAJ(prio) != 0 && (TC_H_MAJ(prio) >> 16) == READ_ONCE(dev->htb_major)` 时，用 `airoha_tc_htb_parse_channel(prio, &channel)` 解析通道号并**严格从 IP `(dsfield >> 5) & 0x7` 提取 QID**（绝不用 `prio % 8` 误升 SP Q4..Q7！）；当 `TC_H_MAJ(prio) == 0` 时保持旧 `(prio/8)%32` + `prio%8` 向下兼容！
   - **[P1-A] 双 PPE 冷启动时序修复**：在 `airoha_ppe_hw_init()` 末尾对所有 `netif_running()` 端口刷新 `REG_GDM_FWD_CFG(port->id)` 按 `airoha_gdm_default_ppe_port(dev)`（覆回 NPU `ppe.rs` 写入的 `GDM4=0x4444`），并幂等补齐 PPE2 PSE OQ 预留；
   - **[P1-B] 修复 `PPE_PKT_TYPE_IPV6_6RD` 12 字节偏移错误**：在 `airoha_eth.h` 新增统一内联助手 `airoha_foe_entry_fields(hwe, &data, &ib2, &l2)` 显式区分 `BRIDGE`/`DSLITE`/`6RD`/`IPV6`/`IPV4`，修复 `airoha_ppe.c:2251` 与 `airoha_ppe_debugfs.c:138`；
   - **[P1-C] 修复 AF_XDP (`995-01`)**：将 `airoha_qdma_xsk_tx_drain()` 的 `REG_TX_CPU_IDX` 挪至循环尾批量写 1 次；XDP/XSK TX `chan/queue` 对齐 `992-54`（`chan = port->id % 32`, `queue = 0`）；XSK unbind 单队列超时仅隔离该队列并恢复其余端口的 QDMA RX/TX DMA，绝不永久锁死整个 QDMA0！
2. **【P0 · `992-60`：Generic Netlink `"airoha_ppe"` 二进制 FOE 改权与主机迁移（严格对齐 §0.2 契约 B）】**：
   - **绝不使用虚构的 `REG_PPE_CAH_CTRL` / `airoha_ppe_foe_entry_clear_cache()`，绝不添加死参数 `ppe_foe_stats`（保留满血 16,384 SRAM FOE！）**；
   - 注册 `genl_family` `"airoha_ppe"`（v1，`GENL_ADMIN_PERM`），实现 `CMD_REWEIGHT_BATCH`（≤32 条/次）、`CMD_MIGRATE_HOST`、`CMD_GET_STATS`，所有二进制结构体加 `static_assert(sizeof(...) == 64/32/48)`；
   - **同时支持未绑定软件模板 (`e->hash == 0xffff`) 与已绑定片上 SRAM 槽 (`e->hash != 0xffff`)**：
     - 进程上下文持 `flow_offload_mutex`，每条短持 `spin_lock_bh(&ppe_lock)`（每 16 条 `cond_resched()` 杜绝 softlockup）；
     - 已绑定槽：从硬件 SRAM 回读最新 80 B（保住实时 `BIND_TIMESTAMP`）→ 校验 `STATE == AIROHA_FOE_STATE_BIND` 且 `airoha_ppe_foe_compare_entry()` 匹配（防哈希槽复用改错新流！）→ 通过 `airoha_foe_entry_fields()` 应用 **4 道护栏**（① 拒 `AIROHA_FOE_TUNNEL` / `FLOW_TYPE_SOE_INPUT_OWNER`；② 正确定位 `6RD`/`DSLITE`/`BRIDGE`；③ Wi-Fi `FE_PSE_PORT_CDM4` 绝不改 `qdata`，只改 `l2->etype` `AIROHA_FOE_MAC_WDMA_QOS`；④ 仅当显式置位 `AIROHA_PPE_RW_F_SET_DSCP` 才改 `IB2_DSCP` 高 6 位并保留低 2 位 ECN，默认不碰 `IB2_DSCP`！）→ 同步回写 `e->data` → 调用 `airoha_ppe_foe_commit_sram_entry(ppe, hash)`！
     - `CMD_MIGRATE_HOST`：同时遍历 `FLOW_TYPE_L4` 与 `FLOW_TYPE_L2 -> e->l2_flows`（`L2_SUBFLOW`），按 `egress_port` 严格只迁移有线 QDMA 流（跳过 SOE / Wi-Fi `CDM4` / `foe_stats_enabled`），原地更新 `AIROHA_FOE_CHANNEL`！
   - 在 `/sys/kernel/debug/ppe/summary` 追加 6 行只读 `atomic64_t` 计数（`reweight_ok`, `reweight_pending_ok`, `reweight_miss`, `reweight_err`, `migrate_host_ok`, `migrate_host_skipped`），确保不破坏 `xr-box/src/dae_guard.rs`！
3. **【P0 · `mt76/0045`：Plan 2 MLO / eMLSR / PCIe2 / MRRS 完整修复】**：
   - `mt7996/main.c:3570-3600`（`mt7996_net_fill_forward_path`）：若 `sta->mlo` 且 `deflink` 为 `MT_BAND0` (2.4G) 或 `READ_ONCE(msta_link->npu_emlsr_degraded)` 为真，自动切换至处于 `MT_BAND2`/`MT_BAND1` 且健康有效的 `seclink`（若无则返回 `-ENODEV` 回退 Host 软件 TX）；同时在 Plan 2 (`dev->hif2 && is_mt7996`) 下强制禁用过时的 `npu_bypass_5g_with_6g`；
   - `mt7996/npu.c:943-1104`（`mt7996_npu_emlsr_ba_work`）：入口增加 `MT76_RESET`/`MT76_MCU_RESET`/`hw_full_reset` 守卫；跳过 2.4G (`MT_BAND0`) 链路；停止置位损坏的 `MT7996_NPU_EM_REQUEST_REROUTE`（单一权威由 Host 切链）；
   - `mt7996/dma.c:531-557`：移除 `is_mt7996 && mt76_npu_device_active` 跳过条件，恢复 PCIe2 Gen2×1 AXI read outstanding 限流 `0x1`（完全不影响 PCIe0 Gen3×2！）；在 `dma.c:751` 将 Plan 2 的 2.4G Host DMA Ring 21 环深恢复至标准 `MT7996_TX_RING_SIZE (2048)`；
   - `mt7996/pci.c`：对 PCIe0 主设备（`!hif2`，即 `0000:01:00.0`）新增可调模块参数 `pcie0_mrrs`（默认 `2048`，支持 `512/1024/2048/4096`，`0` 跳过）在 probe 与 `slot_reset` 调用 `pcie_set_readrq(pdev, mrrs)`（**严禁改动 RC `MPS=128 B` 硬件硬限！**）。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离目录验证：
  - `patch --dry-run -p1 --fuzz=0` 对 `992-59` + `992-60` 顺序应用于 Wave 8 内核树、对 `0045` 应用于 `mt76` 树均 **0 reject / 0 fuzz**；
  - 用主仓 ARM64 交叉工具链实编 `drivers/net/ethernet/airoha/{airoha_eth.o, airoha_ppe.o, airoha_ppe_debugfs.o, airoha_soe.o}` 与 `mt76/mt7996/{main.o, dma.o, pci.o, npu.o}`：**0 errors, 0 new warnings**；
  - 宿主机 C 单测（`-Wall -Wextra -Werror`）覆盖结构体尺寸静态断言、6RD/DSLITE/BRIDGE 字段定位、SOE/CDM4 护栏、ECN 2-bit 保留、HTB 64 KiB 桶深与 `skb->priority` 双模式解码全 PASS；
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行审查锁序、RCU、SOE 生命周期、Genl 属性校验、LRO 停环次序、MLO 链路并发安全，修至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent3-kernel-p0-fixes-genl-ppe-mt76/PATCHES/992-59-*.patch`
- `work-parallel/wave9-m4-agent3-kernel-p0-fixes-genl-ppe-mt76/PATCHES/992-60-*.patch`
- `work-parallel/wave9-m4-agent3-kernel-p0-fixes-genl-ppe-mt76/PATCHES/0045-*.patch`
- `work-parallel/wave9-m4-agent3-kernel-p0-fixes-genl-ppe-mt76/REPORT.md` & `HANDOFF.md`
```

---

## Prompt 4 · Wave 9 v2 Agent 4（0.4 µs 内核 `br-lan` TC-BPF Pre-PPE-Bind 微树 + `firewall4` 闸门/SOE 豁免 + FlowSense v2 修复）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 4（内核 TC-BPF 0.4 µs 前向定点决策树与 `firewall4` 延迟放行闸门实现者：用 Wave 9-Pre 双轮实证胜出的「0 µs Pre-PPE-Bind 内核微树 + 独立 `0x20000000` 放行位 + SOE `secpath` 豁免 + Pinned BPF Map」根治 FlowSense v2 × PPE 绑定时序悖论，在零 BTF、零 `CONFIG_NF_CONNTRACK_ACCT` 的真实 Linux 7.4 内核上 100% 落地，并修复 FlowSense v2 全部已知 P1 缺陷）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent4-tcbpf-microtree-fw4-flowsense/`
- **允许覆盖范围（严格零重叠）**：
  - `package/network/utils/xr1710g-flow-classifier/` 全目录（`src/*`, `files/*`, `Makefile`）
  - 新增 `package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`
- **禁止修改**：`zeroos-npu-rs/`、`xr-box/`、`target/linux/airoha/`、`mt76/`、已有 `firewall4/patches/001..004`、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 C — **所有 6 张 Pinned BPF Map 名称、路径、`#[repr(C)]` 字段顺序、大小与 6 类 WRR4 映射必须逐字节一致！**）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`
  - `package/network/utils/xr1710g-flow-classifier/` 全部文件
  - `package/network/config/firewall4/patches/004-firewall4-add-dae-flow-offload-mark-exemption.patch`

### 2. 必须实现的 4 项核心任务
1. **【P0 · 修复 FlowSense v2 全部 P1 缺陷】**：
   - `files/xr1710g-flow-cls.conf`：默认 `list device 'br-lan'`（修复不存在的 `eth0` 静默空挂！单点 `br-lan` 双向天然覆盖 2.4G/5G/6G Wi-Fi + `lan2/3/4` 有线且看到 NAT 前真实 LAN IP，0 多口双计！）；
   - `files/xr1710g-flow-cls.init`：若 0 个 netdev 成功挂载则返回非零错误码并明确日志报错；在重载删除 pin 文件并重新挂载完成后，自动通知运行中的 `xr1710g-flowsense` 重启（防止消费者永久阻塞在旧孤儿 RingBuf！）；
   - `src/xr1710g_flow_cls.bpf.c`：为 `xr_flow_stat` 增加 `struct bpf_spin_lock lock;` 保护 `last_seen_ns`/`len_min`/`len_max`/`len_hist`/`iat_*` 的并发更新（彻底消除 4×A53 SMP 特征撕裂！）；将 `xr_flow_events` RingBuf 从 `64 KiB` 扩至 **`256 KiB`**；新增 `PERCPU_ARRAY` `xr_flow_metrics` 精确记录 `rb_drops` / `classified` / `dscp_rewrites` / `gated_held` / `failopen_bypass`；
   - `src/xr1710g_flowsense_output.c`（保留为可选离线排障/NDJSON 录制工具）：改用 `epoll` 同时监听 `ring_buffer__epoll_fd()` 与 `listen_fd`（空闲期立刻 `accept` 新客户端），遇到 `EAGAIN` 时递增 per-client 丢弃计数而非立刻踢断客户端，新增 `--no-log` 选项关闭默认 tmpfs 写盘。
2. **【P0 · 0.4 µs 内核 TC-BPF Pre-PPE-Bind 定点微决策树（零 BTF、零 `CONNMARK_ACCT`）】**：
   - 严格按 §0.2 契约 C 在 `src/xr1710g_flow_event.h` 定义并编译期 `_Static_assert` 全部 5 张新 Map 结构体尺寸（`xr_aiqos_cfg=32B`, `xr_tree_node=16B`, `xr_host_key=20B`, `xr_host_action=16B`, `xr_host_stats=64B`, `xr_flow_metrics=64B`）并保持 `struct xr_flow_event` 精确 **192 B** 不变！所有 Map 使用 `LIBBPF_PIN_BY_NAME` 自动 pin 到 `/sys/fs/bpf/tc/globals/`；
   - **纯整数特征与 8 棵深度 ≤ 3 定点微树（Verifier 指令数 `< 1,500`，0 浮点，0 循环边界问题）**：
     - 仅在 `xr_aiqos_cfg.flags` 开启时工作（默认全 0 零开销透传）；
     - 第 `1..gate_pkts-1` 包（默认 `gate_pkts = 8`）采集窗口特征（含 `first_pkt_len`、`len_mean`、`len_span`、4 档直方图千分比、`iat_mean_us`、`iat_jitter_pm`、`pkt_sym_pm`、`byte_asym_pm`、`len_bimodal_score`）；
     - 到达第 `gate_pkts` 包（或命中强确定规则：DNS 53 / NTP 123 / 已有 EF/CS6 DSCP）执行固定展开的 8 树深度 ≤ 3 定点投票（读取 `xr_model_nodes` 支持 Rust 运行期热更新！若 `xr_model_nodes` 全 0 则走内置安全默认规则树）：
       - **QUIC 防误杀硬护栏**：`UDP && (hist_mtu_pm + hist_large_pm >= 400)` **严禁判为 `0 RealtimeGamingVoip (Q7 SP)`**！
       - **严格对齐 6 类 WRR4 映射**：`0→EF(46)`、`1→AF41(34)`、`2(Proxy/CloudGame)→AF31(26)`、`3(Video)→AF21(18)`、`4(Default)→CS0(0)`、`5(Bulk)→CS1(8)`（绝不把代理/视频放进 SP Q4..Q7！）；
     - **0 µs 原地改写 IP DSCP（保留低 2 位 ECN！）**：当 `flags & BIT0` 开启时，用 `bpf_skb_store_bytes()` + `bpf_l3_csum_replace()` 改写 IPv4 TOS 高 6 位或 IPv6 TC 高 6 位，**绝不破坏低 2 位 ECN**！（DSCP 绝不被 `ip_forward_update_priority` 抹除，经 `992-55` 双向传播至 PPE QID 与 MT7996E SDO 空口 EDCA！）
     - **主机隔离联动**：查 `xr_host_chan_map`（用 LAN 侧真实 IP）：若命中 `BIT1 (demote_to_bulk)` 或 `max_dscp` 限制，封顶 DSCP；若 `flags & BIT2` 且 `wan_chan != 0`，对匹配流写入与 `992-59` 统一编码的 `skb->priority = (htb_major << 16) | wan_chan`；同步更新 `xr_host_stats_map`（每 LAN 主机流量/流数/分类统计）；
     - **Delay-Gate 独立放行位 + 心跳 Fail-Open**：当 `flags & BIT1 (enable_gate)` 启用且 `bpf_ktime_get_ns() - cfg.heartbeat_ns <= watchdog_ms * 1_000_000` 时，分类完成即置 `skb->mark |= 0x2000_0000`（未满 `gate_pkts` 的普通流暂不置位）；一旦关闭 gate 或用户态心跳超时，立刻无条件置 `skb->mark |= 0x2000_0000`（100% Fail-Open 零断网！）。
3. **【P0 · `firewall4` 延迟闸门与 SOE IPsec 豁免补丁 `005`】**：
   - 新增 `package/network/config/firewall4/patches/005-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`（基于已打 `004` 的 `firewall4` 源码干净 0-fuzz）：
     - 新增 UCI 开关 `firewall.@defaults[0].ai_qos_gate`（默认 `0` = 完全不变）；
     - 当 `ai_qos_gate=1` 时：
       1. **首行必加 SOE IPsec 豁免（防 `nft_flow_offload.c:117` 拒收！）**：`meta secpath exists meta l4proto { tcp, udp } flow offload @ft`；
       2. 主放行行：仅 `ai_qos_gate=1` 时为 `meta mark & 0x20000000 == 0x20000000 meta l4proto { tcp, udp } flow offload @ft`；当 `dae_guard=1` 且 `ai_qos_gate=1` 同时开启时合并掩码为 `meta mark & 0x60000000 == 0x60000000`！
4. **【P1 · 离线编译、BPF 指令数核查与宿主机单测】**：
   - 用本机 `clang -target bpf -O2` 实编 `xr1710g_flow_cls.bpf.c` 验证 **0 errors, 0 warnings**，用 `llvm-objdump -d` 检查指令数与节区（验证 `< 1,500` 条且无禁止辅助函数/无 BTF 依赖）；
   - 扩充 `src/test_flowsense.c`（运行 `make -f Makefile.hosttest` 全绿）：验证全部 6 个结构体 `_Static_assert`、微树 6 类分类（含 QUIC 满包防误杀、云游戏防误杀、高优流、代理流、大象流）、Fail-Open 超时逻辑、ECN 2-bit 保留、以及 `epoll` 输出器抗 `EAGAIN` 不踢断测试！

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离目录验证：
  - `clang -target bpf -O2 -g -Wall -Wextra -Werror` 编译 `xr1710g_flow_cls.bpf.c` 0 错 0 警；
  - `make -f Makefile.hosttest` 全 PASS；
  - `sh -n` / `shellcheck` 校验全部 `.init` 脚本；
  - `patch --dry-run -p1 --fuzz=0` 验证 `firewall4/005` 补丁 0 reject / 0 fuzz；
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行核查：BPF Verifier 安全性（边界检查、校验和更新、`bpf_spin_lock` 严禁持锁调 helper）、零 BTF 依赖、契约 C 逐字节对齐、SOE `secpath` 豁免、Fail-Open 完备性，修至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent4-tcbpf-microtree-fw4-flowsense/PATCHES/0001-xr1710g-flow-classifier-prebind-microtree-and-fixes.patch`
- `work-parallel/wave9-m4-agent4-tcbpf-microtree-fw4-flowsense/PATCHES/0002-firewall4-add-ai-qos-delay-gate-and-soe-exempt.patch`
- `work-parallel/wave9-m4-agent4-tcbpf-microtree-fw4-flowsense/REPORT.md` & `HANDOFF.md`
```

---

## Prompt 5 · Wave 9 v2 Agent 5（单进程 ARM64 Rust `xr-box` 零胶水 AI QoS 大脑 + 全部 Wave 8 `xr-box`/`xr-cgroup2` 修复）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 5（ARM64 纯 Rust 零依赖零胶水 AI QoS 慢路径大脑与 `xr-box` 全栈修复工程师：彻底抛弃 v1 草案的「NDJSON 文本胶水 + ASCII debugfs + 高频 `fork("tc")`」，在 `xr-sys` 极小受审 TCB 内新增原生 `bpf(2)` + `NETLINK_GENERIC` (`992-60`) + `NETLINK_ROUTE` 封装，保持 `xr-box` 100% `#![forbid(unsafe_code)]` 与 0 外部 crate，单进程融合 `xr-npud` 做唯一 `MIB13` 写者；并一次性修复 Wave 9-Pre 捕获的 `dae_guard.rs` / `hotplug.rs` / `irq.rs` / `transport.rs` / `xr-cgroup2` 全部 Wave 8 回归！）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent5-xrbox-aiqos-zero-glue-fixes/`
  - 复制 `package/utils/xr-box/`、`package/utils/xr-cgroup2/` 与所需 `base-files` 到隔离目录开发测试。
- **允许覆盖的文件（严格零重叠）**：
  - `package/utils/xr-box/` 全目录（`src/crates/xr-sys/src/lib.rs`、`src/crates/xr-box/src/{main.rs, npud.rs, transport.rs, dae_guard.rs, hotplug.rs, irq.rs, micro_ml.rs(新), ai_qos.rs(新), netlink_qos.rs(新), bpf_maps.rs(新)}`、`Makefile`）
  - `package/utils/xr-cgroup2/files/etc/init.d/xr-cgroup2`
  - 新增 `target/linux/airoha/an7581/base-files/etc/config/xr-ai-qos`
  - 新增 `target/linux/airoha/an7581/base-files/etc/init.d/xr-ai-qos`
- **禁止修改**：`Cargo.toml` 严禁引入任何外部 crate（保持 0 外部依赖与 `xr-box` `#![forbid(unsafe_code)]`！）；禁止修改 `zeroos-npu-rs/`、内核补丁、`xr1710g-flow-classifier/`、`firewall4/`、DTS、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 B & 契约 C — **逐字节对齐！**）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`
  - `package/utils/xr-box/src/crates/xr-sys/src/lib.rs`、`package/utils/xr-box/src/crates/xr-box/src/{abi.rs, transport.rs, npud.rs, dae_guard.rs, hotplug.rs, irq.rs, main.rs}`
  - `target/linux/airoha/an7581/base-files/etc/hotplug.d/{iface/52-wan-lro, iface/55-pppoe-mtu, firewall/54-pppoe-flowtable}`（对照还原正确策略！）

### 2. 必须实现的 5 项核心任务
1. **【P0 · 修复全部 Wave 8 `xr-box` 与 `xr-cgroup2` 回归】**：
   - **`dae_guard.rs`**：
     - 兼容匹配 `flow (add|offload) @ft`（修复 Linux 7.4 `nft` 输出 `flow add @ft` 100% 误报，并同步更新单测 `:707`！）；
     - 补回 `check_tc_shaper()`：放行 `htb ... offload` 与 `fq_codel`/`fq`/`mq`/`clsact`，准确拦截软件 `cake`/`tbf`/无 `offload` 的 `htb`/`hfsc`；
     - 恢复 `disable` 语义仅关 `flow_offloading_hw=0`（新增 `--all` 全关选项）；
     - 接入 **`MIB30_FLAG_WIFI_RX_PPE_BYPASS`**（`enable --l2-intercept` 时**严格采用 RMW 读-改-写**：读原 `MIB30`，仅置位/清零 bit 2，保留 `0x5632` magic 与其他位，**严禁直接写 `0`**！）。
   - **`hotplug.rs`**：
     - 还原 `55-pppoe-mtu` 语义：仅在 `proto == "pppoe"` 时修改真实物理父口（含 VLAN 父口）MTU 1508，绝不误改 IPoE WAN！
     - 还原 `52-wan-lro` 语义：LAN 映射到物理口 `lan2` 开启 `rx-udp-gro-forwarding on`（绝不对不存在的逻辑名 `lan` 调 `ethtool -K lan lro on`！），WAN 解析真实物理口设置 `rx-lro` / `rx-udp-gro-forwarding`；
     - 还原 `54-pppoe-flowtable` 写回逻辑：发现缺失时执行 `nft add flowtable inet fw4 ft { devices = { <dev> }; }` 而非只读列表。
   - **`irq.rs`**：
     - 将已禁用的 `1fb70000.crypto` 替换为 **`airoha-soe`**（绑 CPU3）；
     - 修复 `992-56` TX IRQ Bank 1 在 CPU1 碰撞：`.0` (LAN RX)→CPU0，`.4` (WAN RX)→CPU1，`.1` (LAN TX)→**CPU3**，`.5` (WAN TX/SOE)→**CPU3**，`.2/.6`→CPU0，`.3/.7`→CPU3，**CPU2 100% 独占 `1fc00000.pcie`**！同步更新 `irq.rs` 单测！
   - **`transport.rs`**：缓存持久 `/dev/airoha-npu-ctl` `Option<File>`（遇 `EBADF`/`ENODEV` 自动重开），避免 1–5 Hz 轮询高频 `open/close`。
   - **`xr-cgroup2`**：为 `ctl.slice` 增设 `cpuset.mems=0`、`cpuset.cpus=0-1`（防打扰 CPU2 Wi-Fi 核！）；将 `airoha-fan-monitor` 与 `xr1710g-flowsense-ringbuf` 纳管进 `obs.slice`（`cpuset.cpus=0`）；支持读取 UCI `xr-ai-qos` 决定是否给 `xr-npud` 追加 `--ai-qos`（单进程融合！）。
2. **【P0 · `xr-sys` 极小受审内核系统调用封装（0 外部 crate）】**：
   - 在 `xr-sys/src/lib.rs` 增补（严格安全注释 + 参数长度校验，总量保持精简 `<= 260 LOC`）：
     1. 通用 `NetlinkSocket::open_proto(proto: i32, nonblocking: bool)` + `send_msg(&self, buf: &[u8])` + `recv_msg(&self, buf: &mut [u8])`（同时支持 `NETLINK_GENERIC = 16` 与 `NETLINK_ROUTE = 0`）；
     2. 原生 Linux `bpf(2)` syscall 封装（`SYS_bpf = 280` on aarch64 / `321` on x86_64）：`bpf_obj_get(path)`、`bpf_map_lookup_elem`、`bpf_map_update_elem`、`bpf_map_get_next_key` + RAII `BpfMapFd`（零 `libbpf` 依赖！）。
3. **【P0 · 6 类 WRR4 定点 Micro-ML + BPF 微树编译器 (`micro_ml.rs` & `bpf_maps.rs`)】**：
   - 严格对齐 §0.2 契约 C 的 **6 类 WRR4 映射**（`RealtimeGamingVoip=0/Q7/EF`, `InteractiveControl=1/Q6/AF41`, `InteractiveProxy=2/Q3/AF31`, `StreamingVideo=3/Q2/AF21`, `DefaultMixed=4/Q1/CS0`, `BulkElephant=5/Q0/CS1` — **严禁代理进入 SP Q4..Q7！**）；
   - 实现两层模型能力：① 将外部模型配置（`/etc/xr-npud/ai-qos-tree.conf`，含越界/防环校验）或内置校准树编译为 64 个 `#[repr(C)] XrTreeNode (16 B)` 直接通过 `bpf_maps.rs` 热刷入 `/sys/fs/bpf/tc/globals/xr_model_nodes`；② 完整 14 维定点整数推理引擎 + 4,096 有界防抖流表 + **非对称滞回**（升权进 SP `Q6/Q7` 需 `confidence >= 800‰` + 连续 2 次样本确认 + 速率封顶 + QUIC 满包禁入；大象化 0 延迟立刻降权至 `Q0`！）+ 支持 192 B 二进制 `xr_flow_event` 与离线 NDJSON 回放（`replay`）；
   - `bpf_maps.rs`：封装 `xr_aiqos_cfg`（每秒刷新 `heartbeat_ns` 喂狗！）、`xr_model_nodes`、`xr_host_chan_map`、`xr_host_stats_map`、`xr_flow_metrics` 的强类型读写 + Mock 后端供宿主机单测。
4. **【P0 · 纯 Rust `AF_NETLINK` 硬件执行器 (`netlink_qos.rs` & `ai_qos.rs`)】**：
   - **`PpeGenlBackend`（对接 `992-60` 契约 B）**：纯 Rust 实现 `GENL_ID_CTRL` (`CTRL_CMD_GETFAMILY`) 解析 `"airoha_ppe"` 动态 family ID，构造精确 64 B `ReweightReq`（批发 ≤32 条）与 32 B `MigrateHostReq`（`CMD_MIGRATE_HOST`），内置令牌桶限速与退避；零 ASCII debugfs！
   - **`QdmaNetlinkBackend`（方向解耦预建 32-ch 硬件 CAKE-Lite）**：
     - 初始化阶段（仅 1 次 `tc`，严禁 `sh -c`）预建 `tc qdisc add dev <wan> root handle 1: htb default 2 offload`（必须带 `offload` 避开 `986` 拦截，且 `default 2` 对齐 WAN 通道 2！）+ 主通道 `1:2`（满线速，直接复用 `992-54` 默认 `TC_SCH_WRR4`）+ 隔离叶通道池 `1:10..1:24`；
     - 运行期**严禁调用 `TC_HTB_CREATE/DESTROY`（零断流）且严禁 `fork("tc")`**：通过纯 Rust **`NETLINK_ROUTE` (`RTM_NEWTCLASS`)** 直接修改目标通道的 `rate`（CIR）与 `ceil`（PIR，利用 `992-59` 修复的真双速 TRTCM）与 64 KiB 10G `quantum`；拥塞解除恢复满线速；`teardown()` 安全恢复 `mq + fq_codel`；
   - **`NpuAqmBackend`（单写者 `MIB13` 闭环）**：按需与 `xr-npud` 融合为唯一 `MIB13` 写者（`0xA501_0019 ↔ 0xA501_001D` 事务升级+健康校验自动回滚+10 s 冷却防震荡），彻底杜绝 `xr-npud` 重启覆写 `MIB13`！
   - **闭环主循环 & CLI**：
     - 1 Hz 读 `xr_host_stats_map` + `xr_flow_metrics` + `/sys/kernel/debug/fe/stats` + NPU 遥测，识别 `heavy_bulker` 主机 → 更新 `xr_host_chan_map` + 调 `PpeGenlBackend::migrate_host`（仅迁出向 `wan` 有线流！）+ 调 `QdmaNetlinkBackend`（`NETLINK_ROUTE`）+ 调 `NpuAqmBackend`（无线 Wi-Fi 下行拥塞）；
     - 每 2 s 原子写 `/var/run/xr-ai-qos/status.json`；
     - 实现 `xr-box ai-qos {daemon|status|replay|self-test}` 与 `xr-box npud --ai-qos [--ai-qos-dry-run]`；`Makefile` 安装 `/usr/sbin/xr-ai-qos -> /usr/bin/xr-box`。
5. **【P1 · OpenWrt UCI 与 procd 安全接入】**：
   - `etc/config/xr-ai-qos`（默认 `enabled '0'`, `dry_run '1'`, `wan_dev 'wan'`, `wan_up_mbit '1000'`, `wan_down_mbit '2500'`, `ai_qos_gate '0'`, `ppe_genl '1'`, `qdma_shaping '1'`, `npu_aqm_dynamic '1'`）；
   - `etc/init.d/xr-ai-qos`：`START=98`（晚于 `S96xr1710g-flowsense` 消除字典序反转！），启用时自动联动确认 `xr1710g-flow-cls` 已挂载，支持统一交给 `xr-npud` 或独立模式运行，`stop_service()` 清理临时 HTB 恢复默认 `mq + fq_codel`。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离目录全绿通过（保持 0 外部 crate 与 `xr-box` `#![forbid(unsafe_code)]`！）：
  - `RUSTFLAGS="-D warnings" cargo test --offline`（既有全套单测 0 回归 + 新增 `dae_guard` `flow add @ft` & `MIB30` RMW + `hotplug` IPoE/PPPoE/`lan2` + `irq` `airoha-soe`/TX Bank 1 + 6 类 Micro-ML（含 QUIC/云游戏防误杀 `>= 95%`）+ 契约 B/C 结构体尺寸断言 + `Genl`/`NETLINK_ROUTE` 报文编码解码单测 + `ai-qos self-test` + `replay`！）
  - 交叉编译 `aarch64-unknown-linux-musl`（或主机 release）0 警告；
  - `sh -n` / `shellcheck` 校验 `xr-cgroup2` 与 `xr-ai-qos`。
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行核查：`xr-sys` 最小安全边界、契约 B/C 逐字节对齐、`MIB30` 严禁写 0、防命令注入、异常退出网络恢复，修至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent5-xrbox-aiqos-zero-glue-fixes/PATCHES/*.patch`
- `work-parallel/wave9-m4-agent5-xrbox-aiqos-zero-glue-fixes/REPORT.md` & `HANDOFF.md`
```

---

## Prompt 6 · Wave 9 v2 Agent 6（板级 DTS +20 MiB 与 `I2C2_RST` 护栏 + 系统脚本加固 + 单核 8 KiB I-Cache CI 门禁 + 弹性池仿真 + 分层 HIL 套件）

```text
你是 XR1710G Wave 9（M4 终极定稿版 v2）Agent 6（系统内存与安全护栏加固、Wave 9 单核 8 KiB L1 I-Cache 反作弊 CI 门禁、10 万帧弹性 SPSC 混沌仿真与分层 RAM-only HIL 验收套件工程师：落地 Wave 9-Pre 双轮确认的板级 DTS +20 MiB 零风险内存回收、`EN7581_I2C2_RST` 永久禁触护栏、系统热插拔/A/B 备份/配置门禁加固，并将 `--strict-wave9-m4` 与 `xr1710g-m4-hil-bench.sh` 升级为真正防假绿的工业级验收堡垒）。全程中文输出，严守隔离红线。

### 1. 工作目录与严格隔离边界
- 主仓（严格只读，严禁修改或执行任何 `git` 写操作）：`/home/lishujun/projects/xr1710g-npu-moonshot`（commit `0c8efea8be`）
- 专属隔离目录：`/home/lishujun/projects/xr1710g-npu-moonshot/work-parallel/wave9-m4-agent6-dts-system-gates-sim-hil/`
- **允许覆盖的文件（严格零重叠）**：
  - `target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts`（**严禁改共享 `an7581.dtsi` / `an7581-npu-wlan.dtsi`！**）
  - `target/linux/airoha/image/an7581.mk`、`target/linux/airoha/an7581/config-7.4`
  - `target/linux/airoha/an7581/base-files/{etc/init.d/qdma-irq-affinity, etc/init.d/xr-net-tuning, etc/hotplug.d/iface/57-xr1710g-net-tuning, etc/hotplug.d/net/53-xr1710g-net-tuning, usr/sbin/xr1710g-ab-backup, etc/init.d/xr1710g-bootcount, etc/init.d/xr-dae-guard, etc/hotplug.d/ieee80211/20-xr1710g-wireless-defaults}`
  - `zeroos-npu-rs/ci/check_npu_gates.py`
  - `zeroos-npu-rs/crates/n1-sim-tests/src/{chaos_wave9_m4.rs, cycle_model.rs, lib.rs}`
  - `zeroos-npu-rs/crates/n23-sim-tests/src/{chaos_wave9_h7.rs, lib.rs}`
  - `docs/npu-moonshot/rust-v4/{xr1710g-m4-hil-bench.sh(新), verify-xr1710g-dotconfig.sh, xr1710g-rust-v4.defconfig.fragment}`
  - `package/utils/npu-moonshot/tests/smoke.sh`
- **禁止修改**：`npu-eagle-wifi`、`npu-qos-aqm`、`npu-firmware`、`npu-sram`、`npu-wifi-init`、`xr-box`、`xr-cgroup2`、`xr-ai-qos`、内核补丁、`mt76`、`xr1710g-flow-classifier`、`firewall4`、真机、Flash、宿主机网络。
- **必读参考（只读）**：
  - `docs/npu-moonshot/rust-v4/WAVE9-6GEMINI-M4-PROMPTS.md`（§0.2 契约 A/B/C）
  - `docs/npu-moonshot/rust-v4/WAVE9-PRE-12LANE-SYNTHESIS.md`

### 2. 必须实现的 5 项核心任务
1. **【P0 · 板级 DTS +20 MiB 零风险 DRAM 回收与 `EN7581_I2C2_RST` 永久禁区】**：
   - 仅在 `target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts` 增加板级 ZeroOS 独占覆写（不动共享 `.dtsi`！）：
     - `&npu_txpkt { reg = <0x0 0x8cc00000 0x0 0x1000000>; };`（回收 **16 MiB**，严格 `8,192 × 2 KiB`）
     - `&npu_pkt { reg = <0x0 0x8a000000 0x0 0x1800000>; };`（回收 **4 MiB**，严格 `12,288 × 2 KiB`）
     - `&lan2_phy_thermal` / `&wan_phy_thermal` 覆写 `polling-delay = <5000>;`（削减 80% 闲置 MDIO 轮询）；
     - **严禁收缩 `npu-dma` (12 MiB)、`qdma0-buf` (32 MiB)、`qdma1-buf` (16 MiB)、`npu-binary` (4 MiB)**！
     - **立即从第 57–58 行 Batch 2 注释中永久删除 `I2C2`**，显式警示：**`EN7581_I2C2_RST` 实为 `i2c0@1fbf8000` (`nct7802` 硬件温控风扇) 复位，与 HL-07 (`EN7581_USB_HOST_P1_U3_PHY_RST`) 同列永久禁触！**
2. **【P1 · 系统脚本、内核配置与 Dotconfig 守卫加固】**：
   - `qdma-irq-affinity`：与 Agent 5 `irq.rs` 100% 同步——删死项 `1fb70000.crypto`，纳管 `airoha-soe`→CPU3，改 `.1/.5` (TX Bank 1)→CPU3（CPU2 纯留 `1fc00000.pcie`）；
   - `xr-net-tuning` + `hotplug.d/{iface/57,net/53}`：加统一 `flock`，扩展 `fq_codel` 覆盖 `wan lan2 cpu`，扩展 `net/53` 匹配 `lan2|lan3|lan4|wan|cpu`；
   - `xr1710g-ab-backup`：`cmd_snapshot` 先读 `reserved_bytes`，若 `< fit_bytes` 则校验 UBI 剩余空间充足后扩容/重建 `fit_backup` 再执行 `ubiupdatevol`（杜绝 M4 镜像增大后 `will not fit volume` 必败！）；
   - `xr1710g-bootcount`：改为原子单事务 `printf 'bootcount 0\nupgrade_available 0\n' | fw_setenv -s -`，且清零前校验 `br-lan` 存在且无致命 NPU panic；
   - `xr-dae-guard`：重载防抖由 `2500 ms` 缩至 `500 ms` 并在重载时立即执行 `conntrack -F` 闭合旧流泄密盲窗；
   - `20-xr1710g-wireless-defaults`：`mlo0` 默认预设仅绑 `radio1 + radio2`（5G+6G 双高频，2.4G 保持独立 IoT）；
   - `an7581.mk`：仅移除已被 `dts-03` 禁用的 `kmod-crypto-hw-eip93`（保留虚拟能力名 `airoha-en7581-mt7996-npu-firmware`！）；`config-7.4`：关闭无用的内置 `EXT4_FS`/`JBD2`（回收 ~508 KiB 常驻内核内存）；
   - `xr1710g-rust-v4.defconfig.fragment` & `verify-xr1710g-dotconfig.sh`：纳入 `CONFIG_PACKAGE_xr1710g-flow-classifier=y`、`# CONFIG_KERNEL_SWAP is not set`、`# CONFIG_KERNEL_ARM64_BRBE is not set` 及 9 项 Wave 8-B IPsec/XDP 合法传递依赖分类，确保双仓对齐后 `--strict-diff` 退出码 0！
3. **【P0 · 升级 `check_npu_gates.py`：单核 8 KiB L1 I-Cache 硬门禁 + 反外层逃逸 + 0 Outliner/memset】**：
   - 修复 `:1308,1621` 写 `PKG_ROOT/.tmp-cache/` 污染源码树 → 改用 `tempfile.TemporaryDirectory()`；
   - 保持 `--strict-wave3-hot` 在 `0c8efea8be` 上 **100% 向下兼容 PASS**；
   - 新增 **`--strict-wave9-m4`** 模式：
     1. **分核私有 8 KiB L1 I-Cache 硬门禁**：分别遍历 `poll_hart1_erxd` / `poll_hart2_etxf` / `poll_hart5_etxf` / `poll_hart3_ec3l` / `poll_hart4_erfl` 独立闭包，强检 **`H1 <= 6,144 B`、`H2 <= 6,144 B`、`H5 <= 6,144 B`、`H3_hot <= 4,096 B`、`H4_hot <= 2,560 B`（单核硬顶 8,192 B）且每核热代码物理地址跨度 `<= 8,192 B`**（全核并集作为趋势报表打印）；
     2. **0 热路径 `OUTLINED_FUNCTION_*` & 0 热路径 `<memset>` 调用**；
     3. **双层反作弊门禁**：① 复用 `audit_transitive_hot_divrem` 强化未解析间接跳转检查（含 `jalr`/`c.jalr`/`jr`/`c.jr`，白名单强制绑定源码行号与理由）；② **外层循环反逃逸审计**：检查 `run_hart1..5` 直接 callee 仅允许显式冷白名单，防止用搬家隐藏热代码体积！
     4. **Data SRAM `.sram_hot` 与精确 `.dram_bss` 扫描**：校验 `__sram_hot_start >= 0x3E9000E0`、`__sram_hot_end <= 0x3E903800`、`size <= 12,288 B`、`64 B` 对齐、`__bss_end < 0x3E904000`；扫描热闭包对 `[__dram_bss_start - 0x4000_0000, __dram_bss_end - 0x4000_0000)` 的立即数访问（**严格豁免合法 AOT 窗 `0x841D_0000..0x841F_0000`**！）；
   - 编写完整 Python 单元测试覆盖上述正/负例（Outliner 触发 FAIL、单核超 8 KiB 触发 FAIL、外层逃逸触发 FAIL、基线 `--strict-wave3-hot` PASS）。
4. **【P0 · 10 万帧弹性 SPSC 混沌仿真 + 周期模型 + Hart 7 回归 (`n1-sim-tests` & `n23-sim-tests`)】**：
   - `n1-sim-tests/src/chaos_wave9_m4.rs`：可在 `0c8efea8be` 直接编译全绿的 **10 万帧 `H3_CENTRAL(7168) + Q0(512) + Q1(512)` 真双向弹性 SPSC 池并发混沌测试**（覆盖：冷启/`nputx0` 精确 8,192 满容 0 溢出、6G 单频突发 5,632 在途、5G 单频突发 5,632 在途、Hart 3 零 TXDONE 轮次补水不饥饿、每核私有 8-Token 缓存永不写 `tail`、L1 SER 清缓存+排除位图重建守恒、`txq[0]` 64 槽 TXFREE 保护、5 核 quiesce 掩码竞态）；另附 `PATCHES/post-lane1-chaos-wireup.patch` 直接对接 Agent 1 真实 `TxTokenElasticPool` / `poll_band_batch`！
   - `n1-sim-tests/src/cycle_model.rs`：升级建模 `H2+H5` 双核 + `.sram_hot` (80→10 cyc) + `0xFC2` MSDU/TXDONE + `MsduPgPool::free_batch` + `tdma_tx_didx_cached` + `EMLSR_ARMED_COUNT==0`；
   - `n23-sim-tests/src/chaos_wave9_h7.rs`：验证 Hart 7 同时承载 `tunnel_h7 + tr471 + fasttab + tunnel_h5 (MIB25) + frag` 无饥饿无回归。
5. **【P0 · 分层 RAM-only 全栈 HIL 压测与硅片前置验证脚本 (`xr1710g-m4-hil-bench.sh` + `smoke.sh`)】**：
   - 硬安全铁律：`--audit-flash-safety`（0 处 Flash 写命令 / 0 `uci commit`）、全局 `flock /tmp/xr1710g-live-probe.lock`、运行前后校验宿主机默认路由唯一走 `wlan0`、自动清理临时测试流/qdisc；
   - **四层模式**：`--dry-run`（离线语法/mock/安全审计）、`--tier smoke`（30 s 静态基线 + `+20 MiB` `MemTotal >= 1,920,000 kB` + IRQ `airoha-soe`/CPU2 纯净 + 双核 NDBG + `992-60` Genl `GET_STATS` + `ai-qos self-test`）、`--tier active [--require-sta]`（5 min 实载验收：含 **PPE `992-60` 实时流 `reweight_ok >= 1` 无断流验证、`IB2_DSCP` 线缆 ECN 穿透探针、SOE RX10 真实加解密自检、QDMA1 WAN LRO 8 环校验、10G HTB `ceil` 检验、NPU `H2+H5` 并发 Token 守恒、RRUL 满载下 `ai-qos` 开 vs 关 p99 RTT 延迟对比**；开启 `--require-sta` 时缺 STA 返回明确非零 `INCOMPLETE` 绝不假 PASS！）、`--tier soak --hours 24`（24 h 60 s 周期 `MemAvailable`/`Slab`/RSS/`traps=0`/`nct7802` 温控闭环）；
   - 同步更新 `package/utils/npu-moonshot/tests/smoke.sh` 纳入 `xr1710g-m4-hil-bench.sh --dry-run --audit-flash-safety` 与 DTS `EN7581_I2C2_RST` 禁触检查，确保 173+ 项全 PASS。

### 3. 必过验证门禁与 DSH 独立审查
- 在隔离目录全绿通过：
  - `RUSTFLAGS="-D warnings" cargo test -p n1-sim-tests -p n23-sim-tests --offline`
  - `python3 zeroos-npu-rs/ci/check_npu_gates.py --strict-wave3-hot` + 新增 `--strict-wave9-m4` Python 单元测试全 PASS
  - `bash -n` / `shellcheck` 校验全部 `.sh` 与 `base-files` 脚本
  - `bash docs/npu-moonshot/rust-v4/xr1710g-m4-hil-bench.sh --dry-run --audit-flash-safety` & `bash package/utils/npu-moonshot/tests/smoke.sh` 全 PASS
- 调用独立 `dsh-subagent`（`type: "reviewer"`, `reasoningEffort: "max"`）逐行核查：DTS 仅改板级且绝对保护 `EN7581_I2C2_RST` & HL-07、`ab-backup` UBI 安全边界、门禁防作弊严密性、HIL 零 Flash 写与 `wlan0` 路由守卫，修至 **PASS**。

### 4. 交付物
- `work-parallel/wave9-m4-agent6-dts-system-gates-sim-hil/PATCHES/*.patch`（含独立 `post-lane1-chaos-wireup.patch`）
- `work-parallel/wave9-m4-agent6-dts-system-gates-sim-hil/REPORT.md` & `HANDOFF.md`
```
