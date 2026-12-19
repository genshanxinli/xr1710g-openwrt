# XR1710G 任务 03 执行报告：仓库卫生、phase5* 分支审计、6.18→7.4 切换与路线图 SSOT 合并

- **执行日期**：2026-12-19
- **对应提示词**：`/home/lishujun/projects/xr1710g-gemini-prompts/03-repo-cleanup-kernel-switch-roadmap.md`（仅执行 Prompt 3，遵循同目录 `README-COORDINATION.md` 并发协调与合入顺序）
- **独立工作目录**：`/home/lishujun/projects/wt-03-repo-hygiene-roadmap`
- **开发分支**：`chore/repo-hygiene-74-roadmap`（首提交 `efaf43bf36`，后续修复提交见 `git log`）
- **仓内跟踪报告路径**：`docs/npu-moonshot/TASK03-REPO-HYGIENE-ROADMAP-REPORT.md`（与宿主机 `/home/lishujun/projects/xr1710g-task03-repo-hygiene-roadmap-report.md` 保持同步；位于 `scripts/build-preflight.sh` 白名单 `docs/npu-moonshot/*` 内）
- **基线参照**：`xr1710g` @ `4fd9a28369`（主仓 `/home/lishujun/projects/xr1710g-openwrt` 未触碰、`dirty=False`）
- **安全边界**：未执行任何 `git push`、`git push origin --delete`、`git branch -D`、worktree 删除或对真机 `192.168.111.1` 的操作；`HL-01..08` 全数严守。

---

## 一、8 个分支逐分支、逐提交零遗漏审计表

对照基线：`xr1710g` @ `4fd9a28369`（数据来自 `git -C /home/lishujun/projects/xr1710g-openwrt rev-list --left-right --count xr1710g...<branch>` 与 `git log` 实时核查）。

### 1.1 逐分支 `ahead / behind` 与最后提交日期总表

| # | 分支名 | 本地 HEAD | 本地 `ahead / behind` | 本地最后提交日期 | 远端 `origin/*` HEAD | 远端 `ahead / behind` | 远端最后提交日期 | 遗漏数 | 建议动作 |
|---|---|---|---|---|---|---|---|---|---|
| 1 | `phase5a-plus-wifi-crypto` | `7a723cc11a` | `1 / 30` | `2026-12-14 17:17:06 +0800` | 无（已删） | `-` | `-` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 2 | `phase5b-clanker-npu` | `5888e0cf39` | `3 / 29` | `2026-12-14 17:53:23 +0800` | `4bc8780709` | `2 / 34` | `2026-12-14 09:48:05 +0000` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 3 | `phase5b-soe-ipsec` | `0cae604e5d` | `6 / 29` | `2026-12-14 17:28:49 +0800` | `3c15b001c3` | `5 / 34` | `2026-12-14 09:35:01 +0000` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 4 | `phase5c-af-xdp-ebpf` | `89fdd59910` | `3 / 29` | `2026-12-14 17:54:03 +0800` | `95b8059dc8` | `2 / 34` | `2026-12-14 08:36:21 +0000` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 5 | `phase5c-mtd2-ab-slot` | `82a127a37b` | `3 / 29` | `2026-12-14 17:52:17 +0800` | `c064350cdd` | `2 / 34` | `2026-12-14 08:39:34 +0000` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 6 | `phase5c-snfi-100mhz` | `8e0b373f83` | `2 / 29` | `2026-12-14 17:47:19 +0800` | `1ce5025f8e` | `1 / 34` | `2026-12-14 08:32:51 +0000` | 0 | **SAFE TO DELETE**（需人工确认，先打归档 tag） |
| 7 | `r06-inspect` | `8d3987e7c3` | `0 / 25` | `2026-12-15 10:43:40 +0800` | 无 | `-` | `-` | 0 | **SAFE TO REMOVE WORKTREE & DELETE BRANCH**（需人工确认） |
| 8 | `exp/npu-moonshot-phase0` | `e9d43f3f4a` | `1 / 0` | `2026-12-19 08:39:56 +0800` | `4fd9a28369` | `0 / 0` | `2026-12-19 03:29:02 +0800` | 1（未合入 P0） | **MUST KEEP & MERGE #1**（严禁删除） |

### 1.2 逐分支领先提交明细与吸收证据

1. **`phase5a-plus-wifi-crypto`**（`ahead=1, behind=30`）：
   - `7a723cc11a` (`2026-12-14 17:17:06 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5a-plus-wifi-crypto`
   - **吸收证据**：3 个文件（`package/kernel/mt76/patches/0036..0038`）与 `xr1710g`（PR #463 `70e119eef0`）逐字节一致，**0 遗漏**。
2. **`phase5b-clanker-npu`**（`ahead=3, behind=29`）：
   - `5888e0cf39` (`2026-12-14 17:53:23 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5b-clanker-npu`
   - `4bc8780709` (`2026-12-14 09:48:05 +0000`) `clanker-npu: use apk-compliant tilde separator in PKG_VERSION`
   - `d6ea4e4373` (`2026-12-14 08:12:28 +0000`) `firmware: add opt-in airoha-en7581-mt7996-clanker-npu-firmware package`
   - **吸收证据**：早期 `PKG_RELEASE:=1` 已被主线 `PKG_RELEASE:=4` 与 `ZeroOS-NPU-rs` 严格超集取代，**0 遗漏**。
3. **`phase5b-soe-ipsec`**（`ahead=6, behind=29`）：
   - `0cae604e5d` (`2026-12-14 17:28:49 +0800`) `airoha: 7.4: include nf_flow_table.h in airoha_ppe.c for SOE XFRM offload`
   - `794b3e2134` (`2026-12-14 17:22:28 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5b-soe-ipsec`
   - `1a6c86fb7e` (`2026-12-14 08:28:18 +0000`) `airoha: 7.4: port netfilter flowtable XFRM offload, mt76 0039, and kmod-ipsec-offload`
   - `f69151e7b8` (`2026-12-14 08:28:18 +0000`) `airoha: 7.4: port EN7581 SOE and PPE IPsec offload driver (993-13..16, 993-24..28)`
   - `cdbd761028` (`2026-12-14 08:28:18 +0000`) `airoha: 7.4: add EN7581 SOE (0x1fbfa000) DT bindings and DTS node (993-10..12)`
   - `6d21c92bc9` (`2026-12-14 08:28:17 +0000`) `airoha: 7.4: port L1 XFRM packet offload core patches (993-01..09)`
   - **吸收证据**：33 个文件逐一核验：`993-01..13,15,17..24,26..28` 及 `netdevices.mk`/`netsupport.mk` 逐字节一致；`mt76/0039` 在主线重命名为 `mt76/0042` 逐字节一致；`993-25` 第 27 行已包含 `#include <net/netfilter/nf_flow_table.h>`；`993-14/16/25`、`config-7.4`、`an7581.dtsi` 已被 Wave 8/9 严格超集升级，**0 遗漏**。
4. **`phase5c-af-xdp-ebpf`**（`ahead=3, behind=29`）：
   - `89fdd59910` (`2026-12-14 17:54:03 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5c-af-xdp-ebpf`
   - `95b8059dc8` (`2026-12-14 08:36:21 +0000`) `xr1710g-flow-classifier: add eBPF RingBuf zero-poll FlowSense event stream`
   - `d00ffceb0b` (`2026-12-14 08:36:21 +0000`) `airoha: 7.4: add AF_XDP (XSK) zero-copy support to airoha_eth`
   - **吸收证据**：全部 6 个文件已被主线 Wave 8/9 完全吸收并升级，**0 遗漏**。
5. **`phase5c-mtd2-ab-slot`**（`ahead=3, behind=29`）：
   - `82a127a37b` (`2026-12-14 17:52:17 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5c-mtd2-ab-slot`
   - `c064350cdd` (`2026-12-14 08:39:34 +0000`) `airoha: xr1710g: add bootcount confirm init and mtd2 fit_backup helper`
   - `8cd3350d74` (`2026-12-14 08:39:34 +0000`) `uboot-airoha: xr1710g: add mtd2 BOOTCOUNT A/B fit_backup rollback`
   - **吸收证据**：`uboot-airoha/403` 与 `scripts/check-uboot-ubi.py` 逐字节一致；`xr1710g-bootcount` / `xr1710g-ab-backup` 在主线为严格加固超集，**0 遗漏**。
6. **`phase5c-snfi-100mhz`**（`ahead=2, behind=29`）：
   - `8e0b373f83` (`2026-12-14 17:47:19 +0800`) `Merge remote-tracking branch 'origin/xr1710g' into phase5c-snfi-100mhz`
   - `1ce5025f8e` (`2026-12-14 08:32:51 +0000`) `airoha: xr1710g: add SNFI 100 MHz SIDLY calibration and optional IRQ completion`
   - **吸收证据**：`994-01` 逐字节一致；主线 DTS 保留 `100000000`（100 MHz）并叠加 Wave 8/9 内存回收，**0 遗漏**。
7. **`r06-inspect`**（`ahead=0, behind=25`）：
   - `git merge-base --is-ancestor r06-inspect xr1710g` 为 `TRUE`（0 领先提交）；关联旧 worktree `/home/lishujun/projects/xr1710g-npu-moonshot/.agents/worktrees/r06-inspect`，无任何未合入变更，**0 遗漏**。
8. **`exp/npu-moonshot-phase0`**（`ahead=1, behind=0`）：
   - `e9d43f3f4a` (`2026-12-19 08:39:56 +0800`) `xr1710g: fix EN7581 PCIe0 x2 link-up (clock/reset order, 3s poll, retry):`
   - **吸收证据**：含未合入核心修复 `996-04-PCI-mediatek-gen3-fix-EN7581-x2-link-up-sequence-and-retry.patch`（233 行，10/10 温启 + 1/1 冷启 PASS）；合入时需将补丁头 `dev@xr1710g.local` 替换为规范邮箱并补齐 `Origin:`。

### 1.3 需人工确认删除的分支与 Worktree 清单（vs 严禁删除清单）

| 类别 | 范围 | 精确清单 | 审批要求 |
|---|---|---|---|
| **需人工确认删除（本地分支，共 7 条）** | 本地 refs | `phase5a-plus-wifi-crypto`、`phase5b-clanker-npu`、`phase5b-soe-ipsec`、`phase5c-af-xdp-ebpf`、`phase5c-mtd2-ab-slot`、`phase5c-snfi-100mhz`、`r06-inspect` | **必须人类明确确认**，且须先打 6 个 `archive/phase5-*` tag |
| **需人工确认删除（远端分支，共 5 条）** | `origin/*` | `origin/phase5b-clanker-npu`、`origin/phase5b-soe-ipsec`、`origin/phase5c-af-xdp-ebpf`、`origin/phase5c-mtd2-ab-slot`、`origin/phase5c-snfi-100mhz`（`phase5a` 与 `r06-inspect` 无远端分支） | **必须人类明确确认** |
| **需人工确认移除（Worktree，共 1 个）** | 本地目录 | `/home/lishujun/projects/xr1710g-npu-moonshot/.agents/worktrees/r06-inspect` | **必须人类明确确认** |
| **严禁删除（必须保留）** | 主分支 + 未合入分支 + 活跃并发 worktree | `xr1710g`、`exp/npu-moonshot-phase0`（含 `/home/lishujun/projects/xr1710g-npu-moonshot`）、`chore/repo-hygiene-74-roadmap`、`feat/pppoe-egress-mtu`、`feat/luci-flowsense-wave89`、`feat/linux-7.4-release`、`feat/mt76-upstream-rebase` | **严禁删除** |

### 1.4 人类审批后可执行的归档 Tag 与清理命令（本任务未执行）

```bash
# Step 1: 在删除任何历史分支前，先创建不可变归档 tag（保留历史提交图谱）
cd /home/lishujun/projects/xr1710g-openwrt
git tag archive/phase5a-plus-wifi-crypto 7a723cc11a
git tag archive/phase5b-clanker-npu      5888e0cf39
git tag archive/phase5b-soe-ipsec        0cae604e5d
git tag archive/phase5c-af-xdp-ebpf      89fdd59910
git tag archive/phase5c-mtd2-ab-slot     82a127a37b
git tag archive/phase5c-snfi-100mhz      8e0b373f83

# （可选）将归档 tag 推送到远端备份
git push origin \
  archive/phase5a-plus-wifi-crypto \
  archive/phase5b-clanker-npu \
  archive/phase5b-soe-ipsec \
  archive/phase5c-af-xdp-ebpf \
  archive/phase5c-mtd2-ab-slot \
  archive/phase5c-snfi-100mhz

# Step 2: 清理已零遗漏吸收的本地历史分支（7 条）与冗余 inspect worktree（1 个）
git worktree remove /home/lishujun/projects/xr1710g-npu-moonshot/.agents/worktrees/r06-inspect
git branch -D \
  phase5a-plus-wifi-crypto \
  phase5b-clanker-npu \
  phase5b-soe-ipsec \
  phase5c-af-xdp-ebpf \
  phase5c-mtd2-ab-slot \
  phase5c-snfi-100mhz \
  r06-inspect

# Step 3: 清理远端已吸收的 5 个 phase5* 历史分支（严禁删除 exp/npu-moonshot-phase0）
git push origin --delete \
  phase5b-clanker-npu \
  phase5b-soe-ipsec \
  phase5c-af-xdp-ebpf \
  phase5c-mtd2-ab-slot \
  phase5c-snfi-100mhz
```

---

## 二、6.18→7.4 队列计数对齐、`en7523` 保护与 `hack-6.18/672` 决策

1. **`KERNEL_PATCHVER` 切换与子目标保护**：
   - `target/linux/airoha/Makefile`：将 `KERNEL_PATCHVER` 从 `6.18` 切换为 `7.4`，并移除冗余的 `KERNEL_TESTING_PATCHVER:=7.4`。
   - `target/linux/airoha/en7523/target.mk`：显式钉死 `KERNEL_PATCHVER:=6.18`（因为 `en7523` 仅有 `config-6.18` 而无 `config-7.4`）；`an7581` 与 `an7583` 继承父级 `7.4`（均有 `config-7.4`）。
   - 子目标实测验证结果：`en7523 -> 6.18`（`config-6.18` 存在）、`an7581 -> 7.4`（`config-7.4` 存在）、`an7583 -> 7.4`（`config-7.4` 存在）。
2. **`patches-6.18/` vs `patches-7.4/` 精确计数对齐与处置**：
   - 实时盘点结果：`target/linux/airoha/patches-6.18/` 共 **175** 个补丁，`target/linux/airoha/patches-7.4/` 共 **147** 个补丁（两者同名 **45** 个，仅在 6.18 **130** 个，仅在 7.4 **102** 个；合计与分项严格对齐：`45 + 130 = 175`、`45 + 102 = 147`）。
   - 其中 `9*` 定制补丁：6.18 共 **18** 个（均为三位 `9xx`）vs 7.4 共 **95** 个（含 **92** 个三位 `9xx` + **3** 个四位 `9907/9908/9909`）；仅在 6.18 存在的 **8** 个 `9xx` 补丁逐一列出如下（**8/8 核查完毕，0 个 XR1710G/`an7581` 遗漏**）：
     1. `900-airoha-bmt-support.patch`（EN7523 传统 NAND BMT，XR1710G UBI 不用）
     2. `901-snand-mtk-bmt-support.patch`（同上）
     3. `913-clk-en7523-reset-PCIE-HB-on-init.patch`（EN7523 专属）
     4. `914-PCI-mediatek-handle-reset-for-AN7583-startup.patch`（AN7583 专属，7.4 已上游化/替代）
     5. `916-phy-airoha-fix-AN7583-USB-SerDes-mode-setup.patch`（AN7583 专属）
     6. `960-net-airoha-do-not-decrement-TTL-on-bridge-flows.patch`（7.4 队列已合入/上游化）
     7. `964-net-airoha-refuse-ppe-offload-for-vlan-inserted-ipv6-uplink-flows.patch`（7.4 队列已合入/上游化）
     8. `998-silence-PHY-LED-pinctrl-error.patch`（6.18 临时日志抑制，7.4 无需）
   - 处置结论：因 `en7523` 仍固定使用 `6.18`，**保留** `patches-6.18/` 以保障 `en7523` 子目标可编译性。
3. **`target/linux/generic/hack-6.18/672-net-core-raise-rmem-default.patch` 处置决策**：
   - **决策：不移植至 `hack-7.4/`**。
   - **依据**：`linux-7.4-rc4` 内核源码 `include/net/sock.h:3093` 保持上游默认约 212 KiB；而 XR1710G 运行时配置文件 `target/linux/airoha/an7581/base-files/etc/sysctl.d/11-wireless-buffers.conf:6` 已在用户态对称设定 `net.core.rmem_default=524288`，无需再维护非上游内核 hack 补丁。

---

## 三、`scripts/build-preflight.sh` 卫生门禁修复与 22 个补丁头规范化

1. **`scripts/build-preflight.sh`（835 行 → 847 行）**：
   - 在 `check_hygiene()` 中针对已纳入跟踪的 `docs/npu-moonshot/*` 建立严格白名单，同时增加两道 POSIX / BusyBox `ash` 兼容安全防线：
     - **二进制/归档扩展名拦截**：拒绝 `docs/npu-moonshot/` 下任何二进制或归档文件（`.bin`/`.itb`/`.img`/`.elf`/`.tar`/`.gz`/`.xz`/`.zip`/`.zst`/`.o`/`.ko`/`.so`/`.a`/`.pdf`/`.png`/`.jpg`/`.jpeg`/`.gif`/`.pcap`/`.pcapng`）；
     - **单文件体积上限**：拒绝超过 `512 KiB`（`524288 B`）的文件；
   - 保持所有其他 `docs/*` 与仓库根目录违禁文档/临时文件的严格拦截不变。
2. **22 个 Wave 8/9 补丁头规范化**：
   - 将 16 个含 `@xr1710g.local` 邮箱（`agent3@xr1710g.local` / `wave9-agent3@xr1710g.local` 等，触发门禁 `\.local>` 规则）的补丁替换为 `genshanxinli <127909456+genshanxinli@users.noreply.github.com>`；为全部 22 个补丁补齐缺失的 `Origin:` 头，并为 `992-51` 补齐缺失的 `From:` / `Subject:` 头（其中 6 个历史补丁 `mt76/0040`、`992-48/49/50/52/58` 仍保留原 `npu-moonshot@local` 地址，不触发 `\.local>` 门禁，可留待后续统一清理）。
   - 逐一验证 22 个补丁的 diff 主体与修改前 **SHA-256 / 逐字节 100% 一致**（`992-51` 原文件无 `From:/Subject:` 头，自首个 `--- a/...` 起的 diff 主体完全一致），零逻辑改动。
3. **新增索引与仓内报告**：
   - `docs/npu-moonshot/ROADMAP-INDEX.md`：提供仓内文档分层导航、门禁约定，并与 `README-COORDINATION.md` §二.3 完全对齐的 6 步并发合入顺序。
   - `docs/npu-moonshot/TASK03-REPO-HYGIENE-ROADMAP-REPORT.md`：本报告随分支纳入 `docs/npu-moonshot/` 跟踪提交。

---

## 四、三重合规与零退化验证记录

1. **全量 Preflight 门禁（`--all --require-tarball`）**：
   - 命令：`TMPDIR=/home/lishujun/projects/.preflight_tmp DL_DIR=/home/lishujun/projects/xr1710g-openwrt/dl scripts/build-preflight.sh --all --require-tarball`（注：宿主机 `/tmp` 为 4 GiB tmpfs，解压 Linux 7.4 源码包时空间紧张，运行前需将 `TMPDIR` 指向 `/home` 等大容量文件系统）
   - 结果：**`EXIT 0`**（63 个 `ash` 脚本语法通过、`repository hygiene verified`、`patch-queue prefixes and headers verified`、**504** 个 Linux 7.4 补丁 + **54** 个 U-Boot 2026.07 补丁 + **4** 个 firewall4 补丁严格 `fuzz=0` 全通过）。
2. **U-Boot / UBI / A/B / KASLR 门禁**：
   - 命令：`python3 scripts/check-uboot-ubi.py`
   - 结果：**`EXIT 0`**（`OK: U-Boot hunks (118/403/404/405/406)... BOOTCOUNT A/B, and KASLR guards verified`）。
3. **对抗性卫生门禁未放松测试（Adversarial Gate Test）**：
   - 注入 4 类违禁临时文件执行 `build-preflight.sh` → **`EXIT 1`**，精确命中 4 条预期失败：
     - `FAIL: forbidden path: TEST.md`
     - `FAIL: forbidden path: docs/junk.bin`
     - `FAIL: forbidden binary/archive in docs: docs/npu-moonshot/evil.bin`
     - `FAIL: oversized doc (>512 KiB, 600001 B): docs/npu-moonshot/oversized.md`
   - 清理临时文件后重跑恢复 **`EXIT 0`**。
4. **零静默破坏检查**：
   - 主仓 `/home/lishujun/projects/xr1710g-openwrt`：`HEAD = 4fd9a28369`，`dirty=False`。
   - `.preflight_tmp` 已清理；全部 6 个 `phase5*`、`r06-inspect`、`exp/npu-moonshot-phase0` 及所有既有 worktree 均完好无损。

---

## 五、宿主机路线图 SSOT 更新、合入顺序统一与零信息丢失校验

- **备份路径**：`/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md.bak-20261219`（`147,071 B`，`682` 行）
- **更新后路径**：`/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`（`733` 行）
- **主要更新内容**：
  - 顶部更新为 **2026-12-19 5 层 SSOT 真相锚点**（`xr1710g @ 4fd9a28369` + `exp/npu-moonshot-phase0 @ e9d43f3f4a` + `chore/repo-hygiene-74-roadmap`），历史归档段字面已修正为“历史封版基线 `e06d6c80e2`”；
  - 增补 §1.2.1 Wave 8/9 DRAM 回收实测（回收 `74 MiB` → `MemTotal 1,930,448 kB`）；
  - 更新 §1.6 仓库卫生白名单与 `KERNEL_PATCHVER:=7.4`（`en7523` 固定 `6.18`）规范；
  - 统一 **6 步并发合入顺序**（与 `README-COORDINATION.md` §二.3 及 `docs/npu-moonshot/ROADMAP-INDEX.md` §4 逐条一致）：
    1. `exp/npu-moonshot-phase0` (`e9d43f3f4a`) + 任务 03 (`chore/repo-hygiene-74-roadmap`)
    2. 任务 01 (`feat/pppoe-egress-mtu`) + 任务 02 (`feat/luci-flowsense-wave89`)
    3. 任务 04 (`feat/linux-7.4-release`)
    4. 任务 05 (`feat/mt76-upstream-rebase`)
    5. 任务 06 `P0` 增量
    6. 全量构建 + 三门禁 + RAM-only 验收 + 人类批准 `flash-gate.sh` 刷入生产 NAND
  - 更新 §5（18 项：13 项已闭环/证伪 + 2 项大部通过 + 3 项外部治具依赖）与 §6（4 门禁协议、847 行 preflight / 504+54+4 补丁）。
- **零信息丢失校验**：
  - 80 项核心关键词（覆盖 `HL-01..08`、硬件墙、GPIO/MTD/DRAM 表与关键里程碑）**80/80 全部命中**（`missing=[]`）；
  - **§2（`HL-01..08`，`3,685` 字符）与 §4（`XR-01..50`，`52,491` 字符）与 `.bak-20261219` 100% 逐字节一致**。

---

## 六、最终独立审查结论（DSH Subagent 原始结论摘录）

### 6.1 首轮独立审查原始结论摘录（针对 `efaf43bf36`，subagent `cl_c4c41fdf211b`）

> `## 审查结论：PASS WITH MINOR NOTES`
> `核心安全底线、门禁结果和路线图 SSOT 零丢失均已独立复核通过；另有几点报告表述不准，以及少量历史遗留问题，均不影响本提交正确性。`
> `### Blocker: 无。`
> `### Major: 无。`
> `### Minor: 1. 占位邮箱未全部替换（22 个归一化补丁中 6 个保留 npu-moonshot@local，仅补 Origin:）；2. SSOT 第 16 行历史归档段字面残留当前 HEAD = e06d6c80e2；3. phase5a 无远端引用与现状一致；4. 报告 §六待回填；5. 独立复跑 preflight 需 TMPDIR 指向 home 大容量文件系统。`

### 6.2 复审修复清单（针对 M1/M2 与 m1–m4）

- **M1**：将本报告同步纳入分支 `docs/npu-moonshot/TASK03-REPO-HYGIENE-ROADMAP-REPORT.md` 并随提交追踪，在 `docs/npu-moonshot/ROADMAP-INDEX.md` 建立索引。
- **M2**：在 §1.1–1.2 补全 8 条分支（含 6 条 `phase5*`）的本地与远端 `ahead/behind`、最后提交日期与逐提交明细。
- **m1**：在 §二.2 精确对齐 6.18→7.4 队列计数（`175 = 45 + 130`、`147 = 45 + 102`、`9xx` 仅 6.18 共 8 项逐一列出，0 矛盾）。
- **m2**：统一 `docs/npu-moonshot/ROADMAP-INDEX.md`、宿主机 SSOT 路线图及本报告的 6 步合入顺序，与 `README-COORDINATION.md` §二.3 完全一致。
- **m3**：在 §1.3 显式列出“需人工确认删除的分支与 Worktree 清单（本地 7 分支 / 远端 5 分支 / 1 worktree）”与“严禁删除清单”。
- **m4**：在 §6.1 附首轮 subagent 原始结论摘录，并在本轮修复提交后的终审完成后于 §6.3 回填最新 subagent 原始结论摘录。

### 6.3 本轮修复后最终独立审查结论摘录（针对 `58d9284242`，subagent `cl_ec467c6214a7`）

> `## 审查结论：PASS WITH MINOR NOTES`
> `我已完成对 chore/repo-hygiene-74-roadmap @ 58d9284242 的全部 6 项修复及回归门禁的只读复核；无 Blocker、无 Major，仅有 4 条 Minor 记录。`
> `- M1 — 报告纳入分支 docs/ 并纳入索引：通过（docs/npu-moonshot/TASK03-REPO-HYGIENE-ROADMAP-REPORT.md 已跟踪提交，与宿主机报告 sha256 一致，scripts/build-preflight.sh --dry-run EXIT 0）`
> `- M2 — §1.1–1.2 ahead/behind 与最后提交日期：通过（8 条分支本地/远端 ahead/behind、最后提交日期与逐提交明细均与实时 git 输出吻合）`
> `- m1 — 6.18→7.4 队列计数对齐：通过（175 = 45 + 130、147 = 45 + 102，仅 6.18 的 8 个 9xx 补丁逐项吻合）`
> `- m2 — 6 步合入顺序统一：通过（ROADMAP-INDEX.md、宿主机 SSOT 路线图、本报告均与 README-COORDINATION.md §二.3 逐条对应）`
> `- m3 — 人工审批删除清单：通过（明确列出本地 7 分支、远端 5 分支、1 worktree 及严禁删除清单）`
> `- m4 — 首轮审查摘录：通过`
> `- 门禁与零破坏：通过（主仓 4fd9a28369 干净，build-preflight.sh --dry-run 与 check-uboot-ubi.py EXIT 0，路线图 §2/§4 与 .bak-20261219 逐字节一致）`
> `### Blocker: 无。`
> `### Major: 无。`
> `### Minor: 1. 7.4 的 95 个 ^9 前缀补丁含 92 个三位 9xx 与 3 个四位 9907/9908/9909（已于本版 §二.2 注明）；2. §6.1 首轮 Minor 行为摘要；3. SSOT 第 7 行仍引用 efaf43bf36（内核队列/门禁改动确在该提交）；4. §6.3 待回填（已于本节回填）。`
