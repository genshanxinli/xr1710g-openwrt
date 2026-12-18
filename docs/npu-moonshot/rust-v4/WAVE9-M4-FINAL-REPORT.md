# XR1710G Wave 9 (M4 终极版) 合拢验收、全量构建与 RAM-Only 真机 HIL 报告

- **日期**：2026-12-19
- **主仓**：`/home/lishujun/projects/xr1710g-npu-moonshot`（分支 `exp/npu-moonshot-phase0`，合拢前基线 `0c8efea8be`）
- **兄仓**：`/home/lishujun/projects/xr1710g-openwrt`（分支 `xr1710g` @ `127888aa29`，全程只读未动）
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
| **8 核 NPU 双核 TX 拓扑与稳定性** | `ZeroOS-NPU-rs 0.1.0 nputx1`（SHA-256 `ff0ac9bb...`）；8 核全部活跃且 **`traps=0`**：`H0=W3H0`、`H1=ERXD`、`H2=ETXF`（6G）、`H3=EC3L`、`H4=ERFL`、`H5=ETX1`（5G，beat 1,962,437）、`H6=OPR6`（50 ms 遥测 `heartbeat=916`）、`H7=TUNL`；`sram_allocs=24, sram_used=473184, tdma_tx_full=0`；`dmesg` 0 panic / 0 `0xdead2117` | **PASS** |
| **MT7996E Plan 2 + `0045`** | `dmesg`: `mt7996e 0000:01:00.0: PCIe0 MRRS set to 2048 bytes`；`token_info`: `status: active`, `hw_token_range: 0 - 8191`, `band 0 dma=2048`（2.4G Ring 21 恢复）, `band 1 npu=1024`, `band 2 npu=1024` | **PASS** |
| **IRQ 亲和拓扑 + CPU2 纯净化** | `1fc00000.pcie` 独占 `CPU2 (mask=4)`；`airoha-soe` 与 TX Bank 1 (`airoha_eth.1/.3/.5/.7`) 全落 `CPU3 (mask=8)`；LAN RX `.0/.2/.6` 落 `CPU0 (mask=1)`；WAN RX `.4` 落 `CPU1 (mask=2)` | **PASS** |
| **双 PPE + `996-02` Genl `"airoha_ppe"`** | `sram_entries: 16384`, `ppe0_en: 1`, `ppe1_en: 1`, `foe_stats_enabled: 0`；`/sys/kernel/debug/ppe/summary` 正常暴露 6 项原子计数（`reweight_*` / `migrate_host_*`） | **PASS** |
| **`nct7802` 硬件风扇/温控安全** | `hwmon2: nct7802` 在线（`found:2:832`），`lan2-phy 33°C`, `wan-phy 39°C`, `cpu 36.4°C`，`EN7581_I2C2_RST` 永久禁触生效 | **PASS** |
| **TC-BPF 内核 Verifier + JIT + GC 重载** | `br-lan` ingress/egress 均通过 Linux 7.4 Verifier 并 **ARM64 JIT**（`tag 201556e7641f3f23 jited`）；7 张 pinned maps 全部落位 `/sys/fs/bpf/tc/globals/`；`flow_stats_gc` procd 实例启动且 `reload` 正常替换为新 PID（`5928 -> 6198`） | **PASS** |
| **真机 `xr-ai-qos` 实时运行 + `xr-cgroup2`** | `xr-ai-qos self-test` PASS（`bpf_nodes=64 isolated=1 ppe_reweights=2 ppe_migrations=1 qdma_updates=1 mib13=0xa501001d`）；`xr-ai-qos daemon --live --ticks 3` 原生 `bpf(2)` 喂狗/上传 64 节点/`BPF_F_LOCK` 扫表/RAII fail-open 退出全绿；`xr-cgroup2 selfcheck` 14/14 PASS | **PASS** |
| **`firewall4` `005` SOE `secpath` 豁免顺序** | `fw4 print` 实测 `inet fw4 forward` 中 `meta secpath exists meta l4proto { tcp, udp } flow offload @ft;`（行 73）严格位于 `meta mark & 0x20000000 == 0x20000000` 门控规则（行 74）之前，且不在 `bridge` 族误输出 | **PASS** |
| **`MIB30 bit 3` 四层往返** | `xr-box ctl mib set 30 0x5632000b` -> 读回 `MIB30=0x5632000B` -> 恢复 `0x00000000`（`xr-box` + K2 + `992-58` + NPU 全通） | **PASS** |
| **10G HTB `ceil` + BusyBox `fq_codel` + WAN LRO** | `class htb 1:2 root rate 2500Mbit ceil 10Gbit offload` 生效并干净恢复；BusyBox `flock` 修复后 `wan`/`lan2`/`cpu` 各 **32 队列 `fq_codel`** 生效；`ethtool -K wan lro on/off` 切换无异常/0 oops | **PASS** |
| **HIL Bench `--tier smoke` / `--tier active`** | `--tier smoke`：**9/9 PASS（0 fail, 0 skip）**（TC-BPF 激活态）与 **8/8 PASS + 1 skip**（默认态）；`--tier active`：active[5] 10G HTB **PASS**，其余 5 项因实验室当前无外网 WAN 网关/Wi-Fi STA/SOE 对端/`flent` 诚实回报 `INCOMPLETE/SKIP`（0 fail，拒绝假绿）；宿主机 `wlan0` 默认路由前后校验 **PASS** | **PASS** |

---

## 4. 下一步待用户指令（未自动执行）

1. **实验室外网/Wi-Fi 7 客户端满载复测（可选）**：接入外网 WAN 与 Wi-Fi 7 手机/客户端后，在 RAM-only 态执行 `xr1710g-m4-hil-bench.sh --tier active --require-sta` 补测 live `reweight_ok` 增量、WAN 线缆 `tcpdump` ECN CE 穿透、SOE RX10 真实加解密、H2+H5 双频并发 Token 守恒与 RRUL `ai-qos` ON/OFF p99 对比。
2. **同步兄仓与刷入 Flash（等用户明确指令）**：本次仅在主仓 `xr1710g-npu-moonshot` 创建本地 `git commit`，未执行 `git push`、未改动兄仓 `xr1710g-openwrt`、未写入设备 Flash。如需同步至兄仓或执行 UBI 刷机，请明确指示。
