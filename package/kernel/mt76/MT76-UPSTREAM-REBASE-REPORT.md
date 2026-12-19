# XR1710G `package/kernel/mt76` 上游 Rebase 评估与实施报告

- **工作目录**：`/home/lishujun/projects/wt-05-mt76-rebase`
- **工作分支**：`feat/mt76-upstream-rebase`
- **报告路径**：`package/kernel/mt76/MT76-UPSTREAM-REBASE-REPORT.md`（遵循 `scripts/build-preflight.sh:219,227` 路径合规规则，0 新增 preflight 失败）
- **基线版本**：`2026-11-25`（`acb7b1c85c22400e1b737ce6efc36d2519482ebd`，`PKG_RELEASE:=2`）
- **目标版本**：`openwrt/mt76` `master` HEAD `2026-12-06`（`ddead0a725dee429bfd4a07be0402c880325ae27`，`PKG_RELEASE:=1`）+ 3 份 `pending` 纯 `npu.c` 缺陷修复回移植（`0046`–`0048`）
- **源码归档**：`/home/lishujun/projects/xr1710g-openwrt/dl/mt76-2026.12.06~ddead0a7.tar.zst`（18,508,934 bytes，SHA256 `aab3c62d21269788605a21b6834996a3616137c907a8e8c8143e5e5db2075246`）

## 一、上游 `openwrt/mt76` 增量价值分析与目标 commit 选型论证

### 1.1 候选目标对比

| 候选分支 / Commit | 日期 | 相对基线增量 | `mac80211` 兼容性（本地 `7.2-18`） | 选型结论 |
|---|---|---|---|---|
| `origin/master` HEAD (`ddead0a725dee429bfd4a07be0402c880325ae27`) | `2026-12-06` | +89 commits | **100% 兼容**（0 缺失符号） | **选定主基线** |
| `pending-2026-12-08` (`e64dbfa64ab35b700e0ebe27f94bcf8392fa0d97`) | `2026-12-08` | +248 commits | **不兼容**：依赖 6 项 `mac80211 7.2-22` API | 拒绝直接 rebase |
| `origin/pending` HEAD (`8ff5a5a13ace9dc7156bd53644243b30d9ef7df9`) | `2026-12-17` | +401 commits | **不兼容**：依赖 6 项 `mac80211 7.2-22` API | 仅回移植 3 份纯 `npu.c` 修复 |

拒绝 `pending` 整分支直接 rebase 的硬依据：本地 `package/kernel/mac80211` 为 `7.2-18`，而 `pending` 强依赖 6 项 `mac80211 7.2-22` 新增接口（`flow_offload_stats`、`struct ieee80211_flow_match`、`add_btwt`/`del_btwt`/`btwt_sta_add`/`btwt_sta_remove`、`sta_set_epcs`、`get_link_tsf`、`can_start_ap_removal`）。

### 1.2 选定目标的实质增量价值

1. **`master` (`ddead0a7`, +89 commits)**：
   - **锁与复位健壮性**：`82c93c0c`（`mt7996_reset` 统一 `spin_lock_bh(&dev->mt76.lock)` + `goto out;`）、`981ca880`（`dev->recovery.hw_init_done` 防复位期误解析 MCU 响应）、`53797392`（统一 `mt7996_stop_hardware` 与 `unregister:` 清理路径）。
   - **MLO 多链路统计与动态上限**：`5d850151`（`mt7996_sta_statistics` 多链路聚合 `tx_bytes`/`rx_bytes`）、`7b0f303b`（`mt7996_wtbl_sta_limit(dev)` 取代硬编码 `MT7996_WTBL_STA`）。
2. **精准回移植 `pending` 3 份纯 `npu.c` 缺陷修复（0 `mac80211` 依赖）**：
   - `0046`（`b0df9dce55856fe9a650463fe518960ac2c097e8`）：NPU NAPI 轮询路径获取 `q->lock`，消除 P0 级 RX DMA 并发踩踏风险。
   - `0047`（`d66b8896bc8114137a724f619910da6f7164e0a6`）：清理路径跳过未分配队列，避免未初始化 `spinlock` 崩溃。
   - `0048`（`76c524a4bbcc9d5030de5df21aa3ecea901d44d5`）：修复 `npu.c` deinit 路径的 `rcu_replace_pointer` sparse/RCU 语义缺陷。

### 1.3 固件版本变更核查与 `strings` 版本摘录

对 `acb7b1c85c22400e1b737ce6efc36d2519482ebd..ddead0a725dee429bfd4a07be0402c880325ae27` 执行 `git diff --stat -- firmware/` 核查：**`firmware/mt7996/` 0 变更（二进制完全一致）**，仅 `firmware/mt7925/` 更新（XR1710G 未使用）。

XR1710G 所用 MT7996 固件二进制 SHA256 与 `strings -n 6` 版本摘录实证：

| 固件文件 | 大小 (B) | SHA256 | `strings` 版本/构建时间戳摘录 |
|---|---|---|---|
| `mt7996_wm.bin` | 2,666,168 | `99020e57ff91fdee09b833f9d35f97ff70722d0ef32fa8b02f70c8d3c6f95592` | `t-neptune-main-7990-7992-7993-2443-MT7990_MT7988D_BE13500_MP5_2ADIE-20260721002612` · `CMD_VER:0001.0000.0000.0000` · `____00000020260721003035` |
| `mt7996_dsp.bin` | 192,688 | `7c4d3854fbac6a09b511a5894dbad84c1a09327d98732ddf078fe62a472d228d` | `t-neptune-main-7990-7992-7993-2443-MT7990_MT7988D_BE13500_MP5_2ADIE-20260721002612` · `____00000020260721002848` |
| `mt7996_wa.bin` | 510,064 | `06106c918866c7ae3da47b27223da17030212a1a4adcb5c23871325291d06448` | `____00000020260721002917` |
| `mt7996_rom_patch.bin` | 37,216 | `12e3b4cbb49bd175f8ef9be82f2bb36af47c441a645cc0be790b1f979fbae400` | `20260721003041a` |
| `mt7996_eeprom.bin` / `mt7996_eeprom_2i5i6i.bin` | 7,680 / 7,680 | `86611acc8560d05a...` / `22f5caa4400963ec...` | EEPROM 默认校准表，无变化 |

## 二、"四最" Rebase 方案对比与决策依据

| 方案 | 范围 | 风险与收益评估 | 结论 |
|---|---|---|---|
| 方案 A（保守停滞） | 维持 `2026-11-25`，仅手工搬运个别补丁 | 错过 `master` 89 笔锁/MLO/清理修复，长期维护分叉加剧 | 不采纳 |
| 方案 B（激进追新） | 直接 rebase 到 `pending` (`2026-12-17`) | 与 `mac80211 7.2-18` 存在 6 处 API 断裂，跨包升级风险不可控 | 拒绝 |
| **方案 C（最优均衡，已实施）** | Rebase 到 `master` `2026-12-06` (`ddead0a7`) + 回移植 3 份纯 `npu.c` 修复 (`0046`–`0048`) | **0 `mac80211` 冲突、0 `mt7996` 固件漂移、0 未解析符号**，同时获得全部 `master` 稳定性改进与 P0 NPU RX 并发锁修复，修复 `0030` 早退死锁隐患并统一 `mt7996_wtbl_sta_limit(dev)` | **最终采纳** |

## 三、本地补丁完整处置台账（原 34 份 + 3 份上游 NPU 回移植 = 37 份）

> 原 34 份本地补丁无一被上游完全吸收（0 份 `DROP`）：19 份 `KEEP`、6 份 `REFRESH`（上下文/头部/邮箱/格式刷新）、9 份 `REPORT`（语义级适配上游重构与 `mt7996_wtbl_sta_limit(dev)` 统一），另新增 3 份 `BACKPORT`（`0046`–`0048`）。全部 37 份补丁编号唯一、具备完整 `From:`/`Subject:`/`Origin:` 头、0 占位邮箱（`@xr1710g.local` / `@local>`）、无 `.orig` hunk、无 `+crypto`（HL-01）。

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
| `0021` | `0021-wifi-mt76-mt7996-escalate-L1-SER-on-NPU-init-failure.patch` | escalate L1 SER on NPU init failure | **REPORT** | 适配上游新增 `wiphy_unlock(hw->wiphy)`：将 `if (npu_err)` 移至解锁后防死锁 | `0021` |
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
| `0034` | `0034-wifi-mt76-mt7996-bypass-npu-for-5g-when-6g-sta-active.patch` | bypass the NPU for 5 GHz flows while a 6 GHz station is active | **REPORT** | 适配 `53797392`（`cancel_work_sync` 置于 `mt76_unregister_device` 后），并将 `mt7996_npu_bypass_band_used` 统一为 `mt7996_wtbl_sta_limit(dev)` | `0034` |
| `0035` | `0035-wifi-mt76-mt7996-add-hw-ps-buffering-param-for-emlsr.patch` | add hw_ps_buffering param to guard eMLSR MLO TX stall | **KEEP** | 无冲突，strict fuzz=0 通过 | `0035` |
| `0036` | `0036-wifi-mt76-mt7996-advertise-eht-to-firmware-rate-control.patch` | advertise EHT to firmware rate control | **REFRESH** | 清理重复 `diff --git`/`index` 头行，代码 0 改动 | `0036` |
| `0037` | `0037-wifi-mt76-mt7996-fill-160mhz-bf-fallback-for-eht-320.patch` | fill 160 MHz BF fallback for EHT 320 | **KEEP** | 无冲突，strict fuzz=0 通过 | `0037` |
| `0038` | `0038-wifi-mt76-keep-NPU-RRO-data-on-original-RX-queue.patch` | keep NPU RRO data on its original RX queue | **KEEP** | 无冲突，strict fuzz=0 通过 | `0038` |
| `0039` | `0039-wifi-mt76-mt7996-guard-l1-ser-mac-work-and-log-bus-hung.patch` | guard L1 SER mac_work and log bus-hung confirm | **REFRESH** | 上下文刷新 + 补齐 `Origin:` 头，保留 L1 SER `MT76_STATE_RUNNING` 守卫与 bus-hung 日志 | `0039` |
| `0040` | `0040-mt7996-emlsr-npu-stall-hooks.patch` | add eMLSR NPU stall observer and reroute hooks | **REPORT** | 补齐 `Origin:`、清理 `@local` 占位邮箱，并将 `mt7996_npu_emlsr_ba_work` 循环上限统一为 `mt7996_wtbl_sta_limit(dev)` | `0040` |
| `0041` | `0041-wifi-mt76-mt7996-avoid-spurious-dead-val-on-ap-bringup.patch` | avoid spurious dead-val bus_hung on AP bringup | **REFRESH** | 补齐 `Origin:` 头，代码逻辑 0 改动 | `0041` |
| `0042` | `0042-wifi-mt76-distinguish-flowtable-callbacks.patch` | distinguish flowtable callbacks | **KEEP** | 无冲突，保留 `airoha_ppe_dev_setup_ft_block_cb` SOE/PPE flowtable 绑定 | `0042` |
| `0043` | `0043-wifi-mt76-use-per-queue-npu-tx-check.patch` | use per-queue NPU TX check instead of device-wide check | **REFRESH** | 替换 `From:` 与 `Signed-off-by:` 中的 `@xr1710g.local` 占位邮箱，代码 0 改动 | `0043` |
| `0044` | `0044-wifi-mt76-mt7996-plan2-5g6g-pcie0-npu-remap.patch` | plan2 remap 6G/5G to dual PCIe0 NPU TX rings | **REFRESH** | 替换 `From:` 与 `Signed-off-by:` 中的 `@xr1710g.local` 占位邮箱，保留 Plan 2 映射，代码 0 改动 | `0044` |
| `0045` | `0045-wifi-mt76-mt7996-plan2-mlo-emlsr-pcie2-mrrs-fixes.patch` | Plan 2 MLO/eMLSR/PCIe2/MRRS fixes | **REPORT** | 适配上游 `7b0f303b` `mt7996_wtbl_sta_limit(dev)`（含 MLO 候选检查与 `0040` 上下文同步）+ 补齐 `Origin:` 与 `Signed-off-by:` | `0045` |
| — | `0046-wifi-mt76-npu-acquire-queue-lock-running-npu-napi.patch` | npu: acquire queue lock running npu napi | **BACKPORT** | 回移植上游 `pending` `b0df9dce5585`：P0 NPU RX DMA 并发踩踏修复（0 mac80211 依赖） | `0046` |
| — | `0047-wifi-mt76-npu-skip-cleanup-for-unallocated-queues.patch` | npu: skip cleanup for unallocated queues | **BACKPORT** | 回移植上游 `pending` `d66b8896bc81`：防未初始化 spinlock 崩溃（0 mac80211 依赖） | `0047` |
| — | `0048-wifi-mt76-fix-rcu-replace-pointer-in-npu-deinit.patch` | fix rcu_replace_pointer() usage in npu deinit | **BACKPORT** | 回移植上游 `pending` `76c524a4bbcc`：修复 sparse/RCU 语义缺陷（0 mac80211 依赖） | `0048` |

## 四、三重验收实证报告

### 4.1 Gate 1：Strict `fuzz=0`、`checkpatch.pl` 与 `build-preflight.sh`

1. **Strict `fuzz=0`**：在全新解压的 `mt76-2026.12.06~ddead0a7.tar.zst` 上按序执行 `patch --no-backup-if-mismatch -p1 -f -F0`，**37/37 全部零 fuzz、零 `.orig` 一次通过**。
2. **`checkpatch.pl --no-tree - < patch`（12 份移植/修改/回移植补丁：`0021`/`0026`/`0027`/`0028`/`0030`/`0032`/`0034`/`0040`/`0045`/`0046`/`0047`/`0048`）**：
   - 实测总计：**0 errors，12 warnings**（均为非功能性风格/离树告警）：
     - 6× 提交说明行宽/未换行（`Prefer a maximum 75 chars per line` / `Possible unwrapped commit description`：`0021`、`0028`、`0030`、`0032`、`0045`，以及 `0048` 84 字符的 `Closes:` 行）
     - 3× `Unknown commit id '7fb554b1b623'`（上游 `Fixes:` 标签离树提示：`0046`、`0047`、`0048`）
     - 3× `memory barrier without comment`（本地补丁新增 `0028` `mt7996/mmio.c:532 +smp_wmb()` 与 `0040` `mt7996/npu.c:1002 +smp_rmb()`，以及上游回移植 `0046` `npu.c:57 +wmb()`）
3. **`scripts/build-preflight.sh`**：报告移至合规路径 `package/kernel/mt76/MT76-UPSTREAM-REBASE-REPORT.md` 后，**本分支相对基线 0 新增失败**（`package/kernel/mt76/` 下 0 失败项；仓库既有 163 条失败全部为基线已有的 `docs/npu-moonshot/*` 路径）。

### 4.2 Gate 2：真实编译（`MT7996_NPU_EMLSR_HOOKS=1`）、`-DCONFIG_MT7996_NPU` 与 `modpost` 符号核验

- **内核头文件与符号表预同步边界说明**：本 worktree 复用的 `build_dir/.../linux-7.4-rc4` 内核目标文件构建于 12-14（早于 `992-49`/`992-50`/`993-24`），本次局部单包验证系在 worktree `build_dir` 内将 `992-49` + `992-50` + `993-24` 同步至 `include/linux/soc/airoha/airoha_offload.h`（`AIROHA_NPU_W3_EVENT_NOTIFIER=1`、`enum airoha_npu_event_type`、`struct airoha_npu_event`、3 个 eMLSR API 原型及 `is_flowtable`）并在 `Module.symvers` 预同步 `992-49` 导出的 3 个 `EXPORT_SYMBOL_GPL` 符号后执行 `mt76` 侧编译与 `MODPOST` 验证（同时 `build-preflight.sh --patch-queue` 已证实全部 504 份 Linux 7.4 补丁在全新内核包上 strict `fuzz=0` 通过）。合入主干出固件时须随当前 `patches-7.4` 全量重建内核，切勿将此 `mt7996e.ko` 混装到 12-14 旧 `vmlinux`。
- **编译命令**：
  `make -w -r -C package/kernel/mt76 TOPDIR=/home/lishujun/projects/wt-05-mt76-rebase DL_DIR=/home/lishujun/projects/xr1710g-openwrt/dl BUILD_SUBDIR=package/kernel/mt76 clean compile -j12 V=s`
- **编译与链接结果**：全程开启 `-DCONFIG_MT76_NPU -DCONFIG_MT7996_NPU -DCONFIG_MAC80211_DEBUGFS` 与 **`MT7996_NPU_EMLSR_HOOKS=1`**，**0 errors、0 compiler warnings**（仅 3 条上游固有 `modpost: missing MODULE_DESCRIPTION()` 提示），**0 unresolved symbols**。
- **`nm mt7996e.ko` 实证 `0040`/`0045` eMLSR 钩子完整编入（非空桩）**：
  - `T mt7996_npu_emlsr_register`、`T mt7996_npu_emlsr_unregister`、`t mt7996_npu_emlsr_ba_work`、`t mt7996_npu_emlsr_event_cb`、`t mt7996_npu_emlsr_work`、`T mt7996_mcu_set_emlsr_mode`
  - `U airoha_npu_emlsr_update`、`U airoha_npu_register_event_notifier`、`U airoha_npu_unregister_event_notifier`（全部由 `MODPOST` 对照 `992-49` `EXPORT_SYMBOL_GPL` 解析通过）

| 内核模块 | 基线 (`2026-11-25`) | Rebase (`HOOKS=0`) | Rebase (`HOOKS=1`，当前产物) | 当前 SHA256 前缀 | `vermagic` / 关键模块参数 |
|---|---|---|---|---|---|
| `mt76.ko` | 158,504 B | 178,576 B | **178,576 B** | `febabf6604ae05cf` | `7.4.0-rc4 SMP preempt mod_unload aarch64` · `npu_sg_tx` |
| `mt76-connac-lib.ko` | 89,096 B | 105,688 B | **105,688 B** | `4daca3e2758b44a7` | `7.4.0-rc4 SMP preempt mod_unload aarch64` |
| `mt7996e.ko` | 285,768 B | 303,152 B | **309,208 B**（+6,056 B 真实 eMLSR 代码） | `63557f5880c266a4` | `7.4.0-rc4 SMP preempt mod_unload aarch64` · `npu_bypass_5g_with_6g`, `dynamic_mlo_select`, `npu_tx_ring_size`, `pcie0_mrrs`, `hw_ps_buffering`, `sr_scene_detect` |

### 4.3 Gate 3：6 大生死契约行号级实证与 `zeroos-npu-rs/` 跨仓对照

1. **契约 1（Plan 2 双核无锁 NPU TX 环映射 & PCIe2 MRRS / AXI 限流）**：
   - `mt7996/mt7996.h:51-53`：`MT7996_TX_RING_SIZE=2048`（`[512, 2048]` 校验见 `mt7996/dma.c:17,40`）；`mt7996/dma.c:200-205` 保留 NPU+HIF2 `TXQ_CONFIG`（Ring 21=2.4G Host DMA、Ring 19=5G/WDMA1、Ring 18=6G/WDMA0）；`mt7996/dma.c:527-558` 保留 PCIe2 AXI read outstanding limit；`mt7996/pci.c:20-41,172,484` 保留 `pcie0_mrrs` 默认 2048。
2. **契约 2（`ZeroOS-NPU-rs` ABI v2 与跨仓行号对照）**：

| 契约维度 | `mt76` / Linux 7.4 侧行号 | `xr1710g-npu-moonshot/zeroos-npu-rs/` 对应行号 | 兼容性结论 |
|---|---|---|---|
| Control ABI v2 & MIB30 扩展 | `target/linux/airoha/patches-7.4/992-58`:L30,68,86 (`airoha_npu_ctl_abi_version`) | `crates/npu-abi-spec/src/ctl.rs:14-27` (`CTL_ABI_VERSION_V2=2`) · `crates/npu-abi-spec/src/mib.rs:31-51` (`MIB30_V2_MAGIC=0x5632`) · `crates/npu-supervisor/src/dp_arena.rs:16-28` | 100% 兼容 |
| Plan 2 TX 环 / TXWI / 8192 Token 池 | `mt7996/npu.c:192-216,633,638` (`MT_RXQ_NPU0/1`, TX0=Ring18/TX1=Ring19) | `crates/npu-abi-spec/src/wifi.rs:7` (`NPU_TXWI_LEN=192`) · `crates/npu-eagle-wifi/src/bufid.rs:13-23` (`TX_TOKEN_COUNT=8192`) · `crates/npu-eagle-wifi/src/hart2_etxf.rs:32-49` · `crates/npu-wifi-init/src/handlers_set.rs:413,681,785` · `crates/npu-wifi-init/tests/mt7996_handshake.rs:1150` | 100% 兼容 |
| W3 eMLSR 表（256×32B）与事件通知 ABI | `mt7996/npu.c` (`0040`/`0045` `MT7996_NPU_EMLSR_HOOKS=1`, `mt7996_npu_emlsr_ba_work`/`event_cb`) + `992-49`:L190-215,543-708,1138-1182 + `992-50`:L988 | `crates/npu-abi-spec/src/w3.rs:11-12,340` (`EMLSR_SLOTS=256`, `EMLSR_SLOT_SIZE=32`) · `crates/npu-sram/src/lib.rs:210-211,347` (`0x841A_5000`) · `crates/npu-supervisor/src/emlsr.rs:5,17-29,67-80` · `crates/npu-eagle-wifi/src/emlsr.rs:7-62` · `crates/npu-supervisor/src/w3.rs:63-64` · `tools/abi-codegen/src/main.rs:182,379-382` | 100% 兼容（已以 `HOOKS=1` 实编验证） |
| RRO / Hart1 ERXD / Hart3 EC3L / Hart4 ERFL & WDT | `mt7996/npu.c:679-680,1175-1293` (`mt7996_npu_wdt_notifier_cb`) | `crates/npu-eagle-wifi/src/hart1_erxd.rs:90-101` · `crates/npu-eagle-wifi/src/hart3_ec3l.rs:321` · `crates/npu-eagle-wifi/src/hart4_erfl.rs:124,234` · `crates/npu-firmware/src/main.rs:75` | 100% 兼容 |

3. **契约 3（SOE/PPE Flowtable & NPU 并发安全）**：`0042` 保留 `airoha_ppe_dev_setup_ft_block_cb`（`mt7996e.ko` 依赖 `nf_flow_table`）；`mt7996/mac.c:360,2178,2600,2610,3143,3472` 保留 L1 SER `MT76_STATE_RUNNING` 守卫；`npu.c:33,67,96,197,344,578,583` 验证 `0046`–`0048` 队列锁、未分配队列跳过与 `rcu_replace_pointer`。
4. **契约 4（AER Dead-Bus、动态 MLO/eMLSR、锁序与 `mt7996_wtbl_sta_limit` 统一）**：
   - `mt7996/mac.c:3017,3129-3131` 确认 `0030` 早退与 `0021` `if (npu_err)` 均严格在 `wiphy_unlock(hw->wiphy)` 后执行；`mt7996/mac.c:3237-3277` `mt7996_reset` 统一 `goto out;` 释放 `dev->mt76.lock`。
   - `0034`（`mt7996/main.c`）、`0040`（`mt7996/npu.c`）、`0045`（`mt7996/main.c` 与 `npu.c`）已全部统一使用 `mt7996_wtbl_sta_limit(dev)`；全 `mt7996/` 源码中 `MT7996_WTBL_STA` 仅保留在 `mt7996.h:40,1055,1061` 的宏定义与 `mt7996_wtbl_sta_limit()` 实现自身。
5. **契约 5（`debugfs` `token_info` 与 `luci-app-airoha-flowsense` 兼容）**：`mt7996/debugfs.c:950,1051-1052` 输出与 `package/luci-app-airoha-flowsense/root/usr/share/rpcd/ucode/luci.airoha_flowsense.uc:1029-1039` 正则（`token_count:`、`token_start:`、`wed_token_count:`、`rx_token_size:`）100% 匹配。
6. **契约 6（隔离性与红线）**：主仓 `/home/lishujun/projects/xr1710g-openwrt` 完全干净；无 `git push`、无刷机、无 `+crypto`（HL-01）、无 `192.168.111.1` 改动。

## 五、合入后真机验收清单（RAM-only HIL，严禁刷机）

1. **驱动加载与模块参数**：执行 `dmesg | grep -E "mt7996|npu|aer|mrrs"` 确认 `mt76`/`mt76-connac-lib`/`mt7996e` 正常加载且无 `Unknown symbol` 或误报 `bus hung`；核验 `mt7996e` 参数 `pcie0_mrrs`、`npu_tx_ring_size`、`dynamic_mlo_select`。
2. **Plan 2 NPU 环映射与 ZeroOS-NPU-rs ABI v2**：核验 6G (Ring 18/WDMA0)、5G (Ring 19/WDMA1)、2.4G (Ring 21/PCIe2 Host DMA) 绑定状态及 `ZeroOS-NPU-rs` 心跳/统计正常递增。
3. **三频吞吐与 MLO/eMLSR**：6G/5G/2.4G 并发 `iperf3` 压测，检查 `iw dev <if> station dump` 多链路聚合 `tx/rx bytes`、`0040`/`0045` eMLSR 钩子注册与 `0046` NPU NAPI 锁修复下无 RX 错包或内核崩溃。
4. **L1 SER / NPU WDT 恢复**：触发单次 L1 SER / NPU WDT 恢复，确认 `mt7996_mac_reset_work` 正常完成且无 `wiphy_lock` 死锁。
5. **LuCI FlowSense 遥测**：读取 `phy0` 对应 debugfs `mt76/token_info` 并核验 `luci-app-airoha-flowsense` 页面，`token_count`、`token_start`、`wed_token_count`、`rx_token_size` 全部正常解析。
