# XR1710G `package/kernel/mt76` 上游 Rebase 评估与实施报告

- **工作目录**：`/home/lishujun/projects/wt-05-mt76-rebase`
- **工作分支**：`feat/mt76-upstream-rebase`
- **基线版本**：`2026-11-25` (`acb7b1c85c22400e1b737ce6efc36d2519482ebd`, `PKG_RELEASE:=2`)
- **目标版本**：`openwrt/mt76` `master` HEAD `2026-12-06` (`ddead0a725dee429bfd4a07be0402c880325ae27`, `PKG_RELEASE:=1`) + 3 份 `pending` 纯 `npu.c` 缺陷修复回移植 (`0046`–`0048`)
- **源码归档**：`/home/lishujun/projects/xr1710g-openwrt/dl/mt76-2026.12.06~ddead0a7.tar.zst`（18,508,934 bytes，SHA256 `aab3c62d21269788605a21b6834996a3616137c907a8e8c8143e5e5db2075246`）

## 一、上游 `openwrt/mt76` 增量价值分析与目标 commit 选型论证

### 1.1 候选目标对比

| 候选分支 / Commit | 日期 | 相对基线增量 | `mac80211` 兼容性（本地 `7.2-18`） | 选型结论 |
|---|---|---|---|---|
| `origin/master` HEAD (`ddead0a725dee429bfd4a07be0402c880325ae27`) | `2026-12-06` | +89 commits | **100% 兼容**（0 缺失符号） | **选定主基线** |
| `pending-2026-12-08` (`e64dbfa64ab35b700e0ebe27f94bcf8392fa0d97`) | `2026-12-08` | +248 commits | **不兼容**：依赖 6 项 `mac80211 7.2-22` API | 拒绝直接 rebase |
| `origin/pending` HEAD (`8ff5a5a13ace9dc7156bd53644243b30d9ef7df9`) | `2026-12-17` | +401 commits | **不兼容**：依赖 6 项 `mac80211 7.2-22` API | 仅回移植 3 份纯 `npu.c` 修复 |

拒绝 `pending` 整分支直接 rebase 的硬依据：本地 `package/kernel/mac80211` 为 `7.2-18`，而 `pending` 强依赖 6 项 `mac80211 7.2-22` 新增接口（`flow_offload_stats`、`struct ieee80211_flow_match`、`add_btwt`/`del_btwt`/`btwt_sta_add`/`btwt_sta_remove`、`sta_set_epcs`、`get_link_tsf`、`can_start_ap_removal`），强行升级会触发 `mac80211` 跨包大改并破坏并行工作树隔离。

### 1.2 选定目标的实质增量价值

1. **`master` (`ddead0a7`, +89 commits)**：
   - **锁与复位健壮性**：`82c93c0c`（`mt7996_reset` 统一使用 `spin_lock_bh(&dev->mt76.lock)` + `goto out;` 串行化）、`981ca880`（`dev->recovery.hw_init_done` 避免复位期间误解析 MCU 响应）、`53797392`（统一 `mt7996_stop_hardware` 与 `unregister:` 清理路径）。
   - **MLO 多链路统计与动态上限**：`5d850151`（`mt7996_sta_statistics` 聚合多链路 `tx_bytes`/`rx_bytes`）、`7b0f303b`（`mt7996_wtbl_sta_limit(dev)` 取代硬编码 `MT7996_WTBL_STA`）。
2. **精准回移植 `pending` 3 份纯 `npu.c` 缺陷修复（0 `mac80211` 依赖）**：
   - `0046` (`b0df9dce55856fe9a650463fe518960ac2c097e8`)：在 NPU NAPI 轮询路径获取 `q->lock`，消除 P0 级 RX DMA 并发踩踏风险。
   - `0047` (`d66b8896bc8114137a724f619910da6f7164e0a6`)：清理路径跳过未分配队列，避免未初始化 `spinlock` 导致崩溃。
   - `0048` (`76c524a4bbcc9d5030de5df21aa3ecea901d44d5`)：修复 `npu.c` deinit 路径的 `rcu_replace_pointer` sparse/RCU 语义缺陷。

### 1.3 固件版本变更核查

对 `acb7b1c85c22400e1b737ce6efc36d2519482ebd..ddead0a725dee429bfd4a07be0402c880325ae27` 执行 `git diff --stat -- firmware/` 核查：
- **`firmware/mt7996/`：0 变更（二进制完全一致）**，XR1710G 所用 `mt7996_dsp.bin`、`mt7996_wm.bin`、`mt7996_wa.bin`、`mt7996_rom_patch.bin`、`mt7996_eeprom*.bin` 无任何 ABI 或版本漂移风险。
- 仅有 `firmware/mt7925/` 更新（XR1710G 未使用）。

## 二、"四最" Rebase 方案对比与决策依据

| 方案 | 范围 | 风险与收益评估 | 结论 |
|---|---|---|---|
| 方案 A（保守停滞） | 停留在 `2026-11-25`，仅手工搬运个别补丁 | 错过 `master` 89 笔锁/MLO/清理修复，长期维护分叉加剧 | 不采纳 |
| 方案 B（激进追新） | 直接 rebase 到 `pending` (`2026-12-17`) | 与 `mac80211 7.2-18` 存在 6 处 API 断裂，跨包升级风险不可控 | 拒绝 |
| **方案 C（最优均衡，已实施）** | Rebase 到 `master` `2026-12-06` (`ddead0a7`) + 回移植 3 份纯 `npu.c` 修复 (`0046`–`0048`) | **0 `mac80211` 冲突、0 `mt7996` 固件漂移、0 未解析符号**，同时拿到全部 `master` 稳定性改进与 P0 NPU RX 并发锁修复，并同步修复 `0030` L1 SER 早退 `wiphy_unlock` 死锁隐患 | **最终采纳** |

## 三、本地补丁完整处置台账（原 34 份 + 3 份上游 NPU 回移植 = 37 份）

> 经逐一核查，原 34 份本地补丁无一被上游完全吸收（0 份 `DROP`）：20 份 `KEEP`、6 份 `REFRESH`（上下文/头部/合规邮箱刷新）、8 份 `REPORT`（语义级适配上游重构），另新增 3 份 `BACKPORT`（`0046`–`0048`）。全部 37 份补丁编号唯一、具备完整 `From:`/`Subject:`/`Origin:` 头、无 `@xr1710g.local` 占位邮箱、无 `.orig` hunk、无 `+crypto`（HL-01）。

| 旧编号 | 补丁文件名 | 作用（Subject） | 处置结果 | 处置依据与关键变更 | 新编号 |
|---|---|---|---|---|---|
| `0001` | `0001-wifi-mt76-mt7996-add-token-and-NPU-debugfs-counters.patch` | add token and NPU debugfs counters | **KEEP** | 无冲突，strict fuzz=0 通过，保持 `token_info` 格式 | `0001` |
| `0003` | `0003-wifi-mt76-mt7996-replace-direct-WTBL-access-with-MCU-for-station-statistics.patch` | replace direct WTBL access with MCU for station statistics | **KEEP** | 无冲突，strict fuzz=0 通过 | `0003` |
| `0005` | `0005-wifi-mt76-mt7996-finish-partial-txfree-batches.patch` | finish partial TX free batches | **KEEP** | 无冲突，strict fuzz=0 通过 | `0005` |
| `0006` | `0006-wifi-mt76-reclaim-lost-txfree-tokens.patch` | reclaim tokens whose txfree completion was lost | **REFRESH** | 上下文偏移刷新，剔除 `.orig` hunk，strict fuzz=0 通过 | `0006` |
| `0008` | `0008-wifi-mt76-mt7996-restart-the-NPU-on-a-full-chip-reset.patch` | restart the NPU on a full chip reset | **KEEP** | 无冲突，strict fuzz=0 通过 | `0008` |
| `0010` | `0010-enable-firmware-txpower-limit.patch` | enable firmware txpower limit controls | **KEEP** | 无冲突，strict fuzz=0 通过 | `0010` |
| `0011` | `0011-refresh-power-limits-on-txpower-changes.patch` | refresh power limits on txpower changes | **KEEP** | 无冲突，strict fuzz=0 通过 | `0011` |
| `0017` | `0017-wifi-mt76-mt7996-notify-the-NPU-when-a-station-is-removed.patch` | notify the NPU when a station is removed | **KEEP** | 无冲突，strict fuzz=0 通过 | `0017` |
| `0020` | `0020-wifi-mt76-mt7996-reject-a-zero-NPU-ring-base.patch` | reject a zero NPU ring base | **KEEP** | 无冲突，strict fuzz=0 通过 | `0020` |
| `0021` | `0021-wifi-mt76-mt7996-escalate-L1-SER-on-NPU-init-failure.patch` | escalate L1 SER on NPU init failure | **REPORT** | 适配上游新增 `wiphy_unlock(hw->wiphy)`：将 `if (npu_err)` 移至解锁之后防死锁 | `0021` |
| `0022` | `0022-wifi-mt76-mt7996-register-of-thermal-zones.patch` | register OF thermal zones per radio band | **KEEP** | 无冲突，strict fuzz=0 通过 | `0022` |
| `0023` | `0023-wifi-mt76-mt7996-check-npu-init-and-guard-rro-msdu-pg.patch` | check mt76_npu_init return and guard RRO msdu_pg on MT7996 | **KEEP** | 无冲突，strict fuzz=0 通过 | `0023` |
| `0024` | `0024-wifi-mt76-gate-npu-sg-tx-and-preserve-linearize-safety.patch` | gate NPU frag_list SG TX behind off-by-default npu_sg_tx param | **KEEP** | 无冲突，strict fuzz=0 通过 | `0024` |
| `0025` | `0025-wifi-mt76-mt7996-streamline-irq-tasklet-scheduling.patch` | streamline irq_enable tasklet scheduling | **KEEP** | 无冲突，strict fuzz=0 通过 | `0025` |
| `0026` | `0026-wifi-mt76-mt7996-gate-mcu-sta-queries-and-npu-stats.patch` | gate periodic MCU STA queries and enable NPU STA stats | **REPORT** | 适配上游 `5d850151` 多链路聚合统计：NPU 路径同步支持 MLD `tx_bytes`/`rx_bytes` 聚合 | `0026` |
| `0027` | `0027-wifi-mt76-mt7996-hook-airoha-npu-wdt-recovery.patch` | hook Airoha NPU WDT recovery chain | **REPORT** | 适配上游 `53797392`（`goto stop_hw`/`unregister:`/`mt7996_stop_hardware`），在 `mt7996_set_hw_init_done(dev, false)` 前反注册 WDT notifier | `0027` |
| `0028` | `0028-wifi-mt76-mt7996-add-pcie-aer-err-handler-and-bus-hung-guard.patch` | add PCIe AER error handlers and bus_hung circuit breaker | **REPORT** | 适配上游 `82c93c0c`（`spin_lock_bh(&dev->mt76.lock)` + `goto out;`）与 `981ca880`（`dev->recovery.hw_init_done`），保留上游 plain `bool` 并仅追加 `atomic_t reset_fail_count` | `0028` |
| `0029` | `0029-wifi-mt76-mt7996-fix-rcu-locking-in-txwi-and-update-beacons.patch` | fix RCU locking in TXWI, beacon updates, and NPU dereferences | **KEEP** | 无冲突，strict fuzz=0 通过 | `0029` |
| `0030` | `0030-wifi-mt76-mt7996-fix-aer-dead-bus-and-bounded-reset.patch` | fix AER dead-bus detection, Root Port CmpltTO, and bounded reset | **REPORT** | 适配 `82c93c0c` 并修复 L1 SER `bus_hung \|\| aer_reset_pending` 早退路径缺失 `wiphy_unlock(hw->wiphy)` 的死锁隐患 | `0030` |
| `0031` | `0031-wifi-mt76-mt7996-dynamic-mlo-and-ring-param.patch` | add opt-in TX ring depth and dynamic MLO link selection | **KEEP** | 无冲突，strict fuzz=0 通过 | `0031` |
| `0032` | `0032-wifi-mt76-mt7996-use-l1-ser-for-npu-wdt-recovery.patch` | use L1 SER for Airoha NPU WDT recovery and restore HIF1 on HIF2 AER | **REPORT** | 适配上游 `wiphy_unlock(hw->wiphy)`，保证两条早退路径均先解锁再 `complete_all(&dev->npu_wdt_done)` | `0032` |
| `0033` | `0033-wifi-mt76-mix-npu-flow-hash-for-rps.patch` | mix the NPU flow index into the RPS hash | **KEEP** | 无冲突，strict fuzz=0 通过 | `0033` |
| `0034` | `0034-wifi-mt76-mt7996-bypass-npu-for-5g-when-6g-sta-active.patch` | bypass the NPU for 5 GHz flows while a 6 GHz station is active | **REPORT** | 适配 `53797392`，在 `unregister:` 与 `mt7996_unregister_device()` 中于 `mt76_unregister_device()` 后调用 `cancel_work_sync(&dev->npu_bypass_work)` | `0034` |
| `0035` | `0035-wifi-mt76-mt7996-add-hw-ps-buffering-param-for-emlsr.patch` | add hw_ps_buffering param to guard eMLSR MLO TX stall | **KEEP** | 无冲突，strict fuzz=0 通过 | `0035` |
| `0036` | `0036-wifi-mt76-mt7996-advertise-eht-to-firmware-rate-control.patch` | advertise EHT to firmware rate control | **KEEP** | 无冲突，strict fuzz=0 通过 | `0036` |
| `0037` | `0037-wifi-mt76-mt7996-fill-160mhz-bf-fallback-for-eht-320.patch` | fill 160 MHz BF fallback for EHT 320 | **KEEP** | 无冲突，strict fuzz=0 通过 | `0037` |
| `0038` | `0038-wifi-mt76-keep-NPU-RRO-data-on-original-RX-queue.patch` | keep NPU RRO data on its original RX queue | **KEEP** | 无冲突，strict fuzz=0 通过 | `0038` |
| `0039` | `0039-wifi-mt76-mt7996-guard-l1-ser-mac-work-and-log-bus-hung.patch` | guard L1 SER mac_work and log bus-hung confirm | **REFRESH** | 上下文刷新 + 补齐 `Origin:` 头，保留 L1 SER `MT76_STATE_RUNNING` 守卫与 bus-hung 日志 | `0039` |
| `0040` | `0040-mt7996-emlsr-npu-stall-hooks.patch` | add eMLSR NPU stall observer and reroute hooks | **REFRESH** | 补齐 `Origin:` 头，代码逻辑 0 改动，strict fuzz=0 通过 | `0040` |
| `0041` | `0041-wifi-mt76-mt7996-avoid-spurious-dead-val-on-ap-bringup.patch` | avoid spurious dead-val bus_hung on AP bringup | **REFRESH** | 补齐 `Origin:` 头，代码逻辑 0 改动，strict fuzz=0 通过 | `0041` |
| `0042` | `0042-wifi-mt76-distinguish-flowtable-callbacks.patch` | distinguish flowtable callbacks | **KEEP** | 无冲突，保留 `airoha_ppe_dev_setup_ft_block_cb` SOE/PPE flowtable 绑定 | `0042` |
| `0043` | `0043-wifi-mt76-use-per-queue-npu-tx-check.patch` | use per-queue NPU TX check instead of device-wide check | **REFRESH** | 替换 `@xr1710g.local` 占位邮箱为合规 GitHub noreply 邮箱，代码 0 改动 | `0043` |
| `0044` | `0044-wifi-mt76-mt7996-plan2-5g6g-pcie0-npu-remap.patch` | plan2 remap 6G/5G to dual PCIe0 NPU TX rings | **REFRESH** | 替换 `@xr1710g.local` 占位邮箱，保留 Plan 2 5G/6G PCIe0 NPU 映射，代码 0 改动 | `0044` |
| `0045` | `0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch` | Plan 2 MLO/eMLSR/PCIe2/MRRS fixes | **REPORT** | 适配上游 `7b0f303b` `mt7996_wtbl_sta_limit(dev)`（含 Plan 2 MLO 候选检查）+ 补齐 `Origin:` 与合规邮箱 | `0045` |
| — | `0046-wifi-mt76-npu-acquire-queue-lock-running-npu-napi.patch` | npu: acquire queue lock running npu napi | **BACKPORT** | 回移植上游 `pending` `b0df9dce5585`：P0 NPU RX DMA 并发踩踏修复（0 mac80211 依赖） | `0046` |
| — | `0047-wifi-mt76-npu-skip-cleanup-for-unallocated-queues.patch` | npu: skip cleanup for unallocated queues | **BACKPORT** | 回移植上游 `pending` `d66b8896bc81`：防止未初始化 spinlock 崩溃（0 mac80211 依赖） | `0047` |
| — | `0048-wifi-mt76-fix-rcu-replace-pointer-in-npu-deinit.patch` | fix rcu_replace_pointer() usage in npu deinit | **BACKPORT** | 回移植上游 `pending` `76c524a4bbcc`：修复 sparse/RCU 语义缺陷（0 mac80211 依赖） | `0048` |

## 四、三重验收实证报告

### 4.1 Gate 1：Strict `fuzz=0`、`checkpatch.pl` 与 `build-preflight.sh`

1. **Strict `fuzz=0`**：在全新解压的 `mt76-2026.12.06~ddead0a7.tar.zst` 上顺序执行 `patch --no-backup-if-mismatch -p1 -f -F0`，**37/37 全部零 fuzz、零 `.orig` 一次通过**。
2. **`checkpatch.pl --no-tree`**：对全部 11 份移植/回移植补丁（`0021`、`0026`、`0027`、`0028`、`0030`、`0032`、`0034`、`0045`、`0046`、`0047`、`0048`）扫描结果 **0 errors**（仅 2 条既有/上游 `memory barrier without comment` warning）。
3. **`build-preflight.sh`**：`package/kernel/mt76/` 下 **0 失败项**。

### 4.2 Gate 2：真实编译、`-DCONFIG_MT7996_NPU` 与 `modpost` 符号核验

- 编译命令（复用 `DL_DIR=/home/lishujun/projects/xr1710g-openwrt/dl`，本 worktree `linux-7.4-rc4` 头文件同步了 `993-24` `airoha_ppe_dev_setup_ft_block_cb` ABI）：
  `make -w -r -C package/kernel/mt76 TOPDIR=/home/lishujun/projects/wt-05-mt76-rebase DL_DIR=/home/lishujun/projects/xr1710g-openwrt/dl BUILD_SUBDIR=package/kernel/mt76 compile -j12 V=s`
- **编译结果**：全程开启 `-DCONFIG_MT76_NPU -DCONFIG_MT7996_NPU -DCONFIG_MAC80211_DEBUGFS`，**0 errors、0 compiler warnings**，`MODPOST` 与 `.ko` 链接完整通过。
- **符号核验（`nm -u` 对照 `linux-7.4-rc4/vmlinux.symvers` + `kmod-cfg80211`/`kmod-mac80211`/`kmod-hwmon-core`/`kmod-nf-flow` 导出符号）**：
  - `mt76.o`：200 undef，**0 unresolved**
  - `mt76-connac-lib.o`：69 undef，**0 unresolved**
  - `mt7996/mt7996e.o`：326 undef，**0 unresolved**
  - **`TOTAL_UNRESOLVED=0`**

| 内核模块 | 基线大小 (`2026-11-25`) | Rebase 后大小 (`2026-12-06`) | SHA256 前缀 | `vermagic` / 关键模块参数 |
|---|---|---|---|---|
| `mt76.ko` | 158,504 B | 178,576 B | `febabf6604ae05cf` | `7.4.0-rc4 SMP preempt mod_unload aarch64` · `npu_sg_tx` |
| `mt76-connac-lib.ko` | 89,096 B | 105,688 B | `4daca3e2758b44a7` | `7.4.0-rc4 SMP preempt mod_unload aarch64` |
| `mt7996e.ko` | 285,768 B | 303,152 B | `96619cb40cf48d36` | `7.4.0-rc4 SMP preempt mod_unload aarch64` · `npu_bypass_5g_with_6g`, `dynamic_mlo_select`, `npu_tx_ring_size`, `pcie0_mrrs`, `hw_ps_buffering`, `sr_scene_detect` |

### 4.3 Gate 3：6 大生死契约行号级实证（`mt76-2026.12.06~ddead0a7` 展开源码）

1. **契约 1（Plan 2 双核无锁 NPU TX 环映射 & PCIe2 MRRS / AXI 限流）**：`mt7996/mt7996.h:51-53` 保留 `MT7996_TX_RING_SIZE=2048`（`[512, 2048]` 校验见 `mt7996/dma.c:17,40`）；`mt7996/dma.c:527` 保留 PCIe2 AXI read outstanding limit；`0043`–`0045` 保留 Ring 18 (6G/WDMA0)、Ring 19 (5G/WDMA1)、Ring 21 (2.4G Host DMA/PCIe2) 与 `pcie0_mrrs`。
2. **契约 2（`ZeroOS-NPU-rs` ABI v2 兼容）**：`mt7996/npu.c:633,638,679-680` 保留 `MT_RXQ_NPU0`/`MT_RXQ_NPU1` 队列注册与 IRQ 使能；`mt7996/npu.c:1175-1293` 保留 `mt7996_npu_wdt_notifier_cb`、`npu_wdt_done` 与 `airoha_npu_register/unregister_wdt_notifier`。
3. **契约 3（SOE/PPE Flowtable & NPU 并发安全）**：`0042` 保留 `airoha_ppe_dev_setup_ft_block_cb`（`mt7996e.ko` 依赖 `nf_flow_table`）；`mt7996/mac.c:360,2178,2600,2610,3143,3472` 保留 L1 SER `MT76_STATE_RUNNING` 守卫；`npu.c:33,67,96,197,344,578,583` 验证 `0046`–`0048` 的队列锁、未分配队列跳过与 `rcu_replace_pointer` 生效。
4. **契约 4（AER Dead-Bus、动态 MLO/eMLSR 与锁序安全）**：`mt7996/mt7996.h:571,596,1096-1097` 与 `mt7996/mac.c:2244-3260` 保留 `aer_reset_pending`/`bus_hung` 守卫、`reset_fail_count` 与 `mt7996_reset` 统一 `goto out;` 释放 `dev->mt76.lock`；`mt7996/mac.c:3017,3129-3131` 确认 `0030` 早退与 `0021` `if (npu_err)` 均严格在 `wiphy_unlock(hw->wiphy)` 后执行；`mt7996/main.c:1475,2845-2904,3627,3652,3675` 验证多链路聚合与 `mt7996_wtbl_sta_limit(dev)`。
5. **契约 5（`debugfs` `token_info` 与 `luci-app-airoha-flowsense` 兼容）**：`mt7996/debugfs.c:950,1051-1052`（`mt7996_token_info_read`）输出与 `package/luci-app-airoha-flowsense/root/usr/share/rpcd/ucode/luci.airoha_flowsense.uc:1029-1039` 正则（`token_count:`、`token_start:`、`wed_token_count:`、`rx_token_size:`）100% 匹配。
6. **契约 6（隔离性与红线）**：主仓 `/home/lishujun/projects/xr1710g-openwrt` 完全干净；无 `git push`、无刷机、无 `+crypto`（HL-01）、无 `192.168.111.1` 改动。

## 五、合入后真机验收清单（RAM-only HIL，严禁刷机）

> 本次任务不执行 `git push` 与真机刷机；按 `README-COORDINATION.md` 顺序合入主干并出包后，在 XR1710G 上按以下清单逐项核验：

1. **驱动加载与模块参数**：执行 `dmesg | grep -E "mt7996|npu|aer|mrrs"` 确认 `mt76`/`mt76-connac-lib`/`mt7996e` 正常加载且无 `Unknown symbol` 或误报 `bus hung`；核验 `mt7996e` 模块参数 `pcie0_mrrs`、`npu_tx_ring_size`、`dynamic_mlo_select`。
2. **Plan 2 NPU 环映射与 ZeroOS-NPU-rs ABI v2**：核验 6G (Ring 18/WDMA0)、5G (Ring 19/WDMA1)、2.4G (Ring 21/PCIe2 Host DMA) 绑定状态及 `ZeroOS-NPU-rs` 心跳/统计正常递增。
3. **三频吞吐与 MLO/eMLSR**：6G/5G/2.4G 并发 `iperf3` 压测，检查 `iw dev <if> station dump` 多链路聚合 `tx/rx bytes` 与 `0046` NPU NAPI 锁修复下无 RX 错包或内核崩溃。
4. **L1 SER / NPU WDT 恢复**：触发单次 L1 SER / NPU WDT 恢复，确认 `mt7996_mac_reset_work` 正常完成且无 `wiphy_lock` 死锁。
5. **LuCI FlowSense 遥测**：读取 `phy0` 对应 debugfs 的 `mt76/token_info` 并核验 `luci-app-airoha-flowsense` 页面，`token_count`、`token_start`、`wed_token_count`、`rx_token_size` 全部正常解析。

## 六、独立只读审查结论与整改闭环

独立只读审查员（`mt76-rebase-review` / `cl_430484452fd6`）对 Makefile/tarball SHA256、37 份补丁元数据与 `fuzz=0`、11 份重点补丁锁序与并发安全、3 份 `.ko` 编译产物与 0 未解析符号、6 大 XR1710G 契约以及主仓隔离性完成了全量只读核查：

- **总体结论**：**`PASS WITH MINOR NOTES`**（**0 Blocker**，1 项 Major，若干 Minor）。
- **已即时整改项**：
  1. **[Major 已清零]** 清理 `0043`（L18）与 `0044`（L39）`Signed-off-by:` 残留的 `agent2@xr1710g.local` 占位邮箱，统一替换为 `genshanxinli <127909456+genshanxinli@users.noreply.github.com>`。
  2. **[Minor 已清零]** 清理 `0040`（L1/L39）的 `npu-moonshot@local` 占位邮箱，补齐 `0045` 的 `Signed-off-by:` 行，并去除 `0036`（L22–L25）重复的 `diff --git`/`index` 行。
- **留存构建环境说明（Minor，非补丁缺陷）**：
  - 当前 worktree 复用的 `build_dir/.../linux-7.4-rc4` 头文件构建时间早于内核补丁 `992-50`（`AIROHA_NPU_W3_EVENT_NOTIFIER`），因此本次局部单包编译时 `MT7996_NPU_EMLSR_HOOKS=0`（`0040` eMLSR 钩子按设计退化为空桩）；合入主线并随最新内核头文件全量构建时将自动启用 `MT7996_NPU_EMLSR_HOOKS=1`。

