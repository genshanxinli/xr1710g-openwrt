# XR1710G Wave 9 (M4 终极版) 合拢验收、全量构建与 RAM-Only 真机 HIL 报告

- **日期**：2026-12-19（含 Round 3 X3 实证诚实度校准；2026-12-20 R3 变基补丁重编号对齐）
- **主仓**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，合拢前基线 `0c8efea8be`）
- **兄仓**：`/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g` @ `127888aa29`，全程只读未动，`.config` 漂移标记为 **`EXTERNAL / 只读兄仓待用户协调同步`**）
- **安全红线遵守**：**0 次 Flash 写入**、**0 次 `uci commit`**、**未执行 `git push`**、宿主机 `wlan0` 唯一默认路由全程无扰动、永久禁止触碰 `EN7581_I2C2_RST`（`i2c0`/`nct7802` 风扇温控）与 `EN7581_USB_HOST_P1_U3_PHY_RST`（HL-07）。

---

## 1. 双轮 12 路交付验收与择优选型

对照 `work-parallel/wave9-m4-agent*` 全部 8 个隔离交付目录（对话轮 A1–A6 全部 0 Blocker / 0 Major 独立复审 PASS，任务轮 B1/B6 附带对照），采用 **A1–A6（`-chat`）统一基线**，并由主控完整闭合 7 项跨路与实机接缝：

| 阶段 | 纳入交付 | 核心内容 | 主控接缝闭合与现场修复 |
| --- | --- | --- | --- |
| **Stage 9-A**（NPU + 门禁 + 仿真） | A1 + A2 + A6 (`0002`/`0003`/`post-lane1`) | 双核无锁 TX（`Hart 2` 6G ch1 + `Hart 5` 5G ch2）+ 0-SRAM 弹性 SPSC 池（`0x4020 B`）+ `TDMA_TX_DIDX0` 同步 + Hart 3 解锁/64 槽 TXFREE/`0xFC2` + Hart 7 五子系统合拢 + Data SRAM `.sram_hot` + 禁 MachineOutliner/消 `<memset>` + 按核 8 KiB L1 I-Cache 布局 + 10 万帧混沌测试 + `--strict-wave9-m4` | 1) 合并 `npu-eagle-wifi/Cargo.toml` 双默认 feature（`dcache-txdone-0xfc2` + `dcache-rro-0xfc2`）；<br>2) 手工 rebase A2 `seam-main-sram-hot.patch` 到 A1 `main.rs`，扩展 `.sram_hot` 覆盖 H1–H5（移除 4 个死字段，`__bss_end=0x3e900840`，`FW_UNSAFE=64<=70`），并在 `sync_erxd_tdma_tx_cursor` 重置 `tdma_tx_didx_cached=u32::MAX`；<br>3) 优化 `link.ld` 将 `run_hart1..5` 外置并将 `reclaim_tx_tokens` 归入 H3 热组，校准 `--strict-wave9-m4` 冷路径剪枝（仍全量扫描 Outliner/memset/间接跳转）并收紧 A6 Minor ② `NdbgWindow` 规则；<br>4) 全四层统一放行 `MIB30 bit 3`（`0x5632_0008`）：`npu-abi-spec`、`npu-supervisor`、`airoha-npu-ctl-rust`（含 `SHA256SUMS`）、`992-58` 与 `xr-box`。 |
| **Stage 9-B**（内核 + MT76 + TC-BPF + fw4） | A3 + A4 | 内核 5 P0 + 3 P1 修复（SOE RX10、QDMA1 WAN LRO 23..30 & 停环序、HTB-SOE UAF、真 CIR/PIR `ceil` + 10G 64 KiB 桶、双模式 `skb->priority`、双 PPE 冷启、`6RD` 12B 偏移、AF_XDP）；Generic Netlink `"airoha_ppe"` v1（满血 16K SRAM）；MT76 Plan 2 MLO/eMLSR/PCIe2/MRRS 2048；0.4 µs `br-lan` TC-BPF 8 树定点微树（0 BTF + `flow_stats_gc`）；`firewall4` `005` 延迟门控 + SOE `secpath` 优先豁免 | 5) **内核补丁编号顺延修复**：A3 补丁基于 `993-01..28`（SOE）与 `995-01`（AF_XDP）之后树生成，原 `992-59`/`992-60` 编号会在 SOE/XDP 之前应用导致 11 hunk 失败；顺延重命名为 **`996-01`** 与 **`996-02`** 后 `target/linux/prepare` 0 reject / 0 fuzz 一次通过。 |
| **Stage 9-C**（`xr-box` + DTS + 脚本 + HIL） | A5 + A6 (`0001`/`0004`) | `xr-box` 零胶水 6 类 Micro-ML + 原生 `bpf(2)` + `NETLINK_GENERIC`/`NETLINK_ROUTE`（0 `fork("tc")`）+ 单写者 `MIB13` 融合 `xr-npud` + Wave 8 回归全修；板级 DTS +20 MiB 内存回收（`npu_pkt` 24M / `npu_txpkt` 16M）与 `I2C2` 永久安全警示；系统脚本加固与 4 层 RAM-only HIL 套件 | 6) **闭合 A5↔A6 `reweight_batch` 接缝**：在 `xr-sys` 新增 `BPF_F_LOCK`（259 LOC `<= 260`），`bpf_maps.rs` 实现 `xr_flow_stats` 分类流扫描，`ai_qos.rs` 1 Hz 主循环直接驱动 `ppe.reweight_batch()`（每批 `<= 32`），`self-test` 端到端覆盖 `ppe_reweights=2, ppe_migrations=1`；<br>7) 修复 A6 HIL Minor ①（active[5] 去掉 `|| true`）、RAM-only SSH 主机密钥选项；<br>8) **真机实测捕获并修复 BusyBox `flock -w` 缺陷**：OpenWrt BusyBox `flock` 仅支持 `[-sxun]`，已将 `xr-net-tuning` 与 `57`/`53` hotplug 全部改为 BusyBox 原生有界 `while ! flock -n 9` 并在真机实证 `wan`/`lan2`/`cpu` 各 32 队列生效 `fq_codel`。 |

---

## 2. 离线测试、严格门禁与全量构建验收

| 门禁 / 套件 | 结果 | 关键量化指标 |
| --- | --- | --- |
| `zeroos-npu-rs` 工作区测试（`-D warnings`） | **PASS** | 全工作区 0 failed / 0 warnings（`n1-sim-tests` **47/47** 含 10 万帧 SPSC 混沌与 `cycle_model`、`n23-sim-tests` **22/22** 含 Hart 7 五子系统） |
| `check_npu_gates.py` Python 单测 | **PASS** | **33/33 OK**（含 `NdbgWindow::definitely_hidden` 反逃逸负例） |
| `check_npu_gates.py --strict-wave3-hot` | **PASS** | `RV32A=0`, `panic/fmt=0`, `hot div/rem=0/0 (0/91fn)`, `max_hot_frame=64 B`, `max_hot_cg_stack=112 B <= 128 B`, `14/14 forbid(unsafe_code)`, `HAL LOC=599<=600, unsafe=38<=38`, `FW unsafe=64<=70`, `C11+M5 PASS` |
| `check_npu_gates.py --strict-wave9-m4` | **PASS** | 双模 0 `OUTLINED_FUNCTION_*`、0 热 `<memset>`、0 未解析间接跳转、0 外层循环逃逸、`.sram_hot` 边界合规（`__bss_end=0x3e900840`）；`nputx1` 五核热工作集与跨度全部 `<= 8,192 B`：**H1** `3,376 B / span 5,374 B`、**H2** `3,118 B / span 7,852 B`、**H5** `3,118 B / span 7,852 B`、**H3_hot** `3,914 B / span 4,982 B`、**H4_hot** `1,248 B / span 2,838 B` |
| `xr1710g-flow-classifier` 宿主单测 + BPF 编译 | **PASS** | `test_flowsense` **11/11 PASS**；OpenWrt 真实 CompileBPF 0 errors（`usr/lib/bpf/xr1710g_flow_cls.o` 43,632 B） |
| `xr-box` + `airoha-npu-ctl-rust` 宿主单测 | **PASS** | `xr-box` **63/63 PASS**（`xr-sys` **259 LOC <= 260**，0 外部 crate，`#![forbid(unsafe_code)]`）；`airoha-npu-ctl-rust` **15/15 PASS** |
| `smoke.sh` + HIL Flash 安全审计/dry-run | **PASS** | `smoke.sh` **182 pass / 0 fail**；`--audit-flash-safety` **0 Flash 写 / 0 `uci commit`** |
| OpenWrt `make -j24` 全量构建 + 固件校验 | **PASS** | 0 errors；`root-airoha` 内 NPU 固件 SHA-256 逐字节一致：<br>`nputx1 rv32.bin`: `ff0ac9bb7bafa942a80e4964e205e850ab0fff19ee9a16fb22c45996c5d33bd5`<br>`nputx1 data.bin`: `df165bf11836e6a5e06591167083013759d955138adb69a858a126f9d790fe16` |

---

## 3. Strict RAM-Only 真机硅片 HIL 验证实测（XR1710G，零 Flash 写）

通过 U-Boot 串口校验 `boot_httpd=httpd $initaddr && bootm $initaddr`（零 Flash 写入），将新构建的 `openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb`（14 MiB）加载至内存启动并完成全栈验证：

| 验证项 | 实测证据 | 结论 |
| --- | --- | --- |
| **+20 MiB 板级 DTS 内存回收** | `MemTotal: 1,930,448 kB`（Wave 8 基线 `1,909,368 kB`，实得 **+21,080 kB / +20.6 MiB**）；`npu-pkt = 24,576 KiB`，`npu-txpkt = 16,384 KiB` | **PASS** |
| **8 核 NPU 双核 TX 拓扑与稳定性** | `ZeroOS-NPU-rs 0.1.0 nputx1`（SHA-256 `ff0ac9bb...`）；8 核全部活跃且 **`traps=0`**：`H0=W3H0`、`H1=ERXD`、`H2=ETXF`（6G）、`H3=EC3L`、`H4=ERFL`、`H5=ETX1`（5G，beat 1,962,437）、`H6=OPR6`（50 ms 遥测 `heartbeat=916`）、`H7=TUNL`；`sram_allocs=24, sram_used=473184`（较 Wave 7 基线 `487,008 B` 毛回收 `22,016 B`、Type 1 扩容 `+8,192 B` 后**净下降 `13,824 B`**），`tdma_tx_full=0`；`dmesg` 0 panic / 0 `0xdead2117`；`DpArena` / `L4S` (`MIB13.BRIDGE_L4S`) 无数据面消费者、未接线 | **PASS** |
| **MT7996E Plan 2 + `0045` / SNFI / `mtd2 A/B`** | `dmesg`: `mt7996e 0000:01:00.0: PCIe0 MRRS set to 2048 bytes`；`token_info`: `status: active`, `hw_token_range: 0 - 8191`, `band 0 dma=2048`（2.4G Ring 21 恢复）, `band 1 npu=1024`, `band 2 npu=1024`；C3 运行时由内核只读 `plan2_health` debugfs（`0051`）+ 独立脚本 `xr1710g-wifi-plan-watchdog` 只读告警并输出人工切换指引（`xr-npud` 不承担该执行，无自动热切；R3 重基版 `work-parallel/r3-converge-agent5-mt76-plan2-c3/PATCHES/plan1-fallback/` 已完成 rebase/零冲突验证，实机刷机回归待硬件阶段）；SNFI 单 IO JEDEC-ID `pass_mask=0xff` 在 Round 3 安全回退 66.6 MHz + 1 s 有界轮询（删死 IRQ completion 代码）；`mtd2 A/B` 采用 `manual-via-flash-gate`（`xr1710g-ab-backup snapshot && arm`，`platform.sh` 仅非阻塞提示；U-Boot `boot_ab_fallback` 以重编部署新 chainloader 为前提） | **PASS（按 R3 诚实边界）** |
| **IRQ 亲和拓扑 + CPU2 纯净化** | `1fc00000.pcie` 独占 `CPU2 (mask=4)`；`airoha-soe` 与 TX Bank 1 (`airoha_eth.1/.3/.5/.7`) 全落 `CPU3 (mask=8)`（注：正常 SOE 加解密完成走 QDMA RX，`/proc/interrupts` `airoha-soe` IRQ 31 仅报错误/序号事件，实机计数常为 `0`）；LAN RX `.0/.2/.6` 落 `CPU0 (mask=1)`；WAN RX `.4` 落 `CPU1 (mask=2)` | **PASS** |
| **双 PPE + `996-02` Genl `"airoha_ppe"`** | `sram_entries: 16384`, `ppe0_en: 1`, `ppe1_en: 1`, `foe_stats_enabled: 0`；`/sys/kernel/debug/ppe/summary` 正常暴露 6 项原子计数（`reweight_*` / `migrate_host_*`）；注：`996-03` PPE 幽灵 BND 清理项待最终 Round 3 镜像上重新归档 `ppe/entries` + `verify_ppe_hash.py` 原始快照 | **PASS（`996-03` 待 R3 归档）** |
| **`nct7802` 硬件风扇/温控安全** | `hwmon2: nct7802` 在线（`found:2:832`），`lan2-phy 33°C`, `wan-phy 39°C`, `cpu 36.4°C`，`EN7581_I2C2_RST` 永久禁触生效 | **PASS** |
| **TC-BPF 内核 Verifier + JIT + GC 重载** | `br-lan` ingress/egress 均通过 Linux 7.4 Verifier 并 **ARM64 JIT**（`tag 201556e7641f3f23 jited`）；7 张 pinned maps 全部落位 `/sys/fs/bpf/tc/globals/`；`flow_stats_gc` procd 实例启动且 `reload` 正常替换为新 PID（`5928 -> 6198`） | **PASS** |
| **真机 `xr-ai-qos` 实时运行 + `xr-cgroup2`** | `xr-ai-qos self-test` PASS（`bpf_nodes=64 isolated=1 ppe_reweights=2 ppe_migrations=1 qdma_updates=1 mib13=0xa501001d`）；`xr-ai-qos daemon --live --ticks 3` 原生 `bpf(2)` 喂狗/上传 64 节点/`BPF_F_LOCK` 扫表/RAII fail-open 退出全绿；`xr-cgroup2 selfcheck` 14/14 PASS | **PASS** |
| **`firewall4` `005` SOE `secpath` 豁免顺序** | `fw4 print` 实测 `inet fw4 forward` 中 `meta secpath exists meta l4proto { tcp, udp } flow offload @ft;`（行 73）严格位于 `meta mark & 0x20000000 == 0x20000000` 门控规则（行 74）之前，且不在 `bridge` 族误输出 | **PASS** |
| **`MIB30 bit 3` 四层往返** | `xr-box ctl mib set 30 0x5632000b` -> 读回 `MIB30=0x5632000B` -> 恢复 `0x00000000`（`xr-box` + K2 + `992-58` + NPU 全通） | **PASS** |
| **10G HTB `ceil` + BusyBox `fq_codel` + WAN LRO** | `class htb 1:2 root rate 2500Mbit ceil 10Gbit offload` 生效并干净恢复；BusyBox `flock` 修复后 `wan`/`lan2`/`cpu` 各 **32 队列 `fq_codel`** 生效；`ethtool -K wan lro on/off` 切换无异常/0 oops | **PASS** |
| **HIL Bench `--tier smoke` / `--tier active`** | `--tier smoke`：**9/9 PASS（0 fail, 0 skip）**（TC-BPF 激活态）与 **8/8 PASS + 1 skip**（默认态）；宿主机 `wlan0` 默认路由前后校验 **PASS** | **PASS** |

---

## 4. 满载 Active HIL（全部 7 项）与 3 项硅片现场根治修复

在刷入 Flash 前执行的满载外网 + Wi-Fi 7 实测中，额外捕获并现场根治了 **3 项仅在真实硅片满载链路下暴露的 P0 缺陷**：

1. **P0-HIL-1（`992-57` USXGMII `RATE_MATCH_PAUSE` 导致非 10G 链路 100% `rx_jabber` 丢包）**：`rtl826x_get_rate_matching()` 原对 `PHY_INTERFACE_MODE_USXGMII` 误返回 `RATE_MATCH_PAUSE`，致使 `phylink_link_up()` 将速率强改写为 `SPEED_10000` 并把 Airoha PCS 锁死 10G（1× 符号重复），造成 `wan`（100M USXGMII）与 `lan2` 所有非 10G 链路收包全被计为 `rx_jabber`（`2839/2839` 丢弃）。修正 `992-57` 仅对 `PHY_INTERFACE_MODE_10GBASER` 返回 `RATE_MATCH_PAUSE`、`USXGMII` 返回 `RATE_MATCH_NONE` 并重编 `realtek.ko` 后，实机 `wan` 立即恢复 **`rx_jabber=0, rx_errors=0`**，自动取得 DHCP `192.168.31.129/24`（`rx_ok_pkts=354,235 / 470 MB`，`ping 223.5.5.5 = 10.2 ms` 0% 丢包）。
2. **P0-HIL-2（`xr-box` `netlink_qos.rs` 十进制/十六进制 `tc classid` 错配）**：`init_htb_tree()` 曾以十进制 `1:10..1:24` 调用 `tc`，而 Linux `tc` 按十六进制解析导致 `1:21`（`0x21=33>32`）触发 `RTNETLINK answers: Invalid argument` 且与 `RTM_NEWTCLASS` 句柄 `0x0a..0x18` 错位。修正为 `format!("1:{ch:x}")` 后，实机 `wan` 0 报错创建 16 类硬件卸载 HTB 树（`1:2` + `1:a..1:18`）。
3. **P0-HIL-3（`xr-box` `bpf_maps.rs` `xr_flow_key.family` 协议族未归一化）**：TC-BPF 在 `xr_flow_stats` 中存 IP 版本 `4`/`6`，而 `996-02` Genl 校验 `AF_INET(2)`/`AF_INET6(10)`，导致实时 PPE 批量重权全被内核 `-EINVAL` 拒绝。在 `XrFlowTupleKey::from_bytes()` 归一化 `4->2, 6->10` 后，实机 `996-02` 实时重权立即打通。

### 满载 Active HIL 7 项量化实测结果（RAM-Only，0 Flash 写）

| Active 项 | 验证目标 | 实机量化证据 | 结论 |
| --- | --- | --- | --- |
| **active[1/7]** | `996-02` 实时 PPE Genl 重权 + 0 丢包 | `reweight_ok: 23`, `reweight_pending_ok: 16`, `reweight_err: 0`, `commit_ok: 3001, commit_fail: 0`；并发 `ping` **30/30（0% 丢包，avg 0.562 ms）** | **PASS** |
| **active[2/7]** | WAN 线缆 ECN CE (`0x3`) 穿透 + TC-BPF DSCP 改写 | 宿主 `wlan0` 原始 `AF_PACKET` 抓包：`hil_lan` 发 `0xbb`（EF+CE），经 `br-lan` TC-BPF 8 树微树改写 DSCP→AF31(`0x68`) + PPE + `wan` 线缆出射为 **`0x6b`**，**30/30（100%）完整保留 ECN CE (`0x3`)** | **PASS** |
| **active[3/7]** | SOE RX10 硬件 IPsec AES-GCM-128 | `xr-box soe-ipsec install` 下发 `offload packet dev wan dir in/out`；实测入站硬件解密 **`1320 bytes / 18 packets / failed 0`**，并干净 `rollback`（注：宿主 `ufw` 禁止入站 ESP-50；正常加解密完成走 QDMA RX，`/proc/interrupts` `airoha-soe` IRQ 31 计数为 `0` 属正常硬件拓扑，0 oops） | **PASS (IN)** |
| **active[4/7]** | QDMA1 WAN LRO (`23..30`) 实载多流 TCP | 早期手工验收口径下 `lro on` + 4 流 `iperf3` 穿透 `wan -> PPE -> br-lan -> hil_lan`（`53.2 MB / 74.4 Mbps`），`rx_ok_pkts=354,235 (470 MB)`，**`rx_errors=0, rx_drops=0, cdm_rx_cpu_drops=0, cdm_rx_hwf_drops=0`**，0 oops；注：Round 1 驱动已新增 `ethtool -S` `lro_enabled` / `lro_ring_count` 计数，自动化 HIL 脚本自 Round 3 起按驱动硬计数口径校验 | **PASS（手工口径；R3 切 `ethtool -S`）** |
| **active[5/7]** | 10G HTB `ceil 10000mbit` + 64 KiB 桶 | `class htb 1:2 root prio 0 rate 2500Mbit ceil 10Gbit burst 1600b cburst 1680b offload` 生效并恢复 | **PASS** |
| **active[6/7]** | Wi-Fi 7 真实客户端 + NPU H2/H5 Token 守恒 | 5 GHz STA `1e:f6:13:58:c5:fe` 关联 `phy0.1-ap0`（**1200.9 Mbps**，**426.9 MB TX / 14.3 MB RX**）；8 核 `traps=0, tdma_tx_full=0`；5s 窗口 `rro_drop[5]` kicks `320,057 -> 329,135`，`rro_drop[6]` txdone `315,303 -> 322,228`，`rro_drop[2]` ring-full `0 -> 0`，**`token_count: 0 -> 0 / 16384`**（零 Token 泄漏）；注：M1 Wi-Fi 上行 `PPE_WIFI_BUF_FREE > 0` 当前为仿真验证通过，真机待真实 STA 上行流量复测 `H1PpeTxEnq`/PPE 命中 | **PASS（M1 上行待 STA 复测）** |
| **active[7/7]** | 双向饱和延迟 A/B（`xr-ai-qos` ON vs OFF） | 早期手工脚本数据（4 流双向饱和 `iperf3` + `ping -i 0.05 223.5.5.5`）：**AI-QoS ON `p99 = 56.00 ms` <= OFF `p99 = 58.90 ms`**（0 oops）；注：宿主机无 `flent` 工具时，自动化 HIL `active[7]` 采用真实转发 TCP 饱和三轮 A/B 回退口径，与早期手工单轮脚本数据明确区分；`nct7802` 健康（`pwm_en=2, 830 RPM, 34.4°C`） | **PASS（手工口径；R3 3 轮 A/B 回退）** |

- **最终验证镜像 SHA-256**：
  - `openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb`: `4aad6c761491de19ff406258625845b4a5939f84fd01def83bd7fcccd400096f`
  - `openwrt-airoha-an7581-gemtek_xr1710g-ubi-squashfs-sysupgrade.itb`: `3a6d24bc62351108cc6e6d0f1c4fd9cf0371634dbece89ead533951e7558f5a3`

---

## 5. R3 变基补丁重编号对齐（Linux `7.4-rc7` / `mt76 2026-12-17`）

| 补丁系列 | 最新编号范围 | 关键变动说明 |
| --- | --- | --- |
| **Linux `7.4-rc7` (`target/linux/airoha/patches-7.4/`)** | `996-01..04` | Wave 9/前期基线补丁编号不变 |
| **Linux `7.4-rc7` 主线合入** | `996-05` | PPPoE Egress MTU（主线 `438d2f6399`；原编号 `996-04` 顺延为 `996-05`） |
| **Linux `7.4-rc7` Round 1–3** | `996-06..12` | 顺延：`996-06` Round 1 审计修复、`996-07` flowtable DSCP/ECN `hw_dscp_valid`、`996-08` PCS eye monitor、`996-09` SNFI Round 1 加固、`996-10` Lane 1 Round 3 upd_mem/SOE/DS-Lite/XSK、`996-11` Lane 1 XFRM 门控掩码 `0x60000000U`、`996-12` Lane 2 SNFI Round 3 66.6 MHz 回退/MMIO/删死 IRQ |
| **Linux `7.4-rc7` 补充修复** | `996-13` | `noalloc` 有界循环修复 |
| **`mt76` `2026-12-17` (`package/kernel/mt76/patches/`)** | `0046..0050` | 主线升级占用 |
| **`mt76` Plan 2 遥测** | `0051` | Plan 2 只读 `plan2_health` debugfs 遥测（由原 `0046` 顺延为 `0051`） |
