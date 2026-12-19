# XR1710G 路线图与权威报告单一真源索引 (ROADMAP-INDEX)

> **单一真源 (SSOT) 原则**：本仓库 `docs/npu-moonshot/` 保留各阶段工程归档与实测报告；面向全项目的统一路线图、硬红线 (`HL-01..08`)、硬件物理边界与最新基线总览以宿主机统一文档 `/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md` 为最高权威（SSOT）。本文件作为仓库内轻量入口索引，避免多份重复路线图漂移。

## 1. 当前核心基线状态（截至 2026-12-19）

| 维度 | 基线 / 提交 | 状态 | 权威证据 |
|---|---|---|---|
| **主分支当前 HEAD** | `xr1710g @ 4fd9a28369` | Wave 8 + Wave 9 + 实机热修全部合入；Active HIL **7/7 PASS**（RAM-only 验证，待烧录 NAND） | `docs/npu-moonshot/rust-v4/WAVE8-MERGE-AND-HIL-REPORT.md`<br>`docs/npu-moonshot/rust-v4/WAVE9-M4-FINAL-REPORT.md` |
| **已烧录 NAND 稳定基线** | Rust v4.1 (`ZeroOS-NPU-rs 0.1.0 nputx1`) | 2026-12-16 烧录验证，`sysupgrade.itb` 18 MiB，`MemTotal 1,854,180 kB`，CPU 1350 MHz (`boost=1`)，`xr-cert` Ed25519 验签通过 | `docs/npu-moonshot/rust-v4/FLASH-DEPLOYMENT-REPORT.md`<br>`docs/npu-moonshot/rust-v4/RELEASE-BENCH-CERT-REPORT.md` |
| **待合入 P0 热修分支** | `exp/npu-moonshot-phase0 @ e9d43f3f4a` | 领先 1 commit：EN7581 PCIe Gen3 x2 `996-04`（clock-before-reset + 3s poll + 3x retry），实机 10/10 温启 + 1/1 冷启 PASS | 独立 worktree `/home/lishujun/projects/xr1710g-npu-moonshot` |
| **内核主队列** | `target/linux/airoha/Makefile` → `KERNEL_PATCHVER:=7.4` | `an7581` & `an7583` 默认 Linux 7.4；`en7523` 通过 `en7523/target.mk` 显式保留 `6.18`（无 `config-7.4`） | `target/linux/airoha/Makefile`<br>`target/linux/airoha/en7523/target.mk` |

## 2. 仓库内权威文档分层导航

### Tier 1 — 宿主机统一总路线图（SSOT）
- `/home/lishujun/projects/xr1710g-extreme-performance-roadmap-merged.md`（统一 SSOT：硬红线 `HL-01..08`、GPIO/MTD/DRAM 实测表、已证伪硬件天花板、Phase 0–5 / Wave 8–9 / M1–M4 全景、`XR-01..50` 优化索引、4 门禁验证协议）

### Tier 2 — 当前架构与 M1–M4 里程碑权威报告（`docs/npu-moonshot/`）
- `docs/npu-moonshot/TASK03-REPO-HYGIENE-ROADMAP-REPORT.md` — 任务 03 仓库卫生、8 分支审计、6.18→7.4 切换与路线图 SSOT 治理报告（与宿主机 `/home/lishujun/projects/xr1710g-task03-repo-hygiene-roadmap-report.md` 同步）
- `docs/npu-moonshot/rust-v4/FULL-OFFLOAD-ARCHITECTURE-AND-M1-M4-ROADMAP.md` — M1–M4 全卸载架构总览
- `docs/npu-moonshot/rust-v4/WAVE8-MERGE-AND-HIL-REPORT.md` — Wave 8 合入与 HIL 实测（M1/M2/M3 Plan 2、SNFI 100 MHz、`mtd2` A/B、AF_XDP、FlowSense v2、54 MiB DTS 回收）
- `docs/npu-moonshot/rust-v4/WAVE9-M4-FINAL-REPORT.md` — Wave 9 M4 终态报告（双核无锁 Wi-Fi TX Hart 2/5、`.sram_hot`、Genl `"airoha_ppe"` v1、TC-BPF 0.4 µs、`firewall4/005` SOE 豁免、`xr-box` AI-QoS、+20 MiB DTS 回收 → `MemTotal 1,930,448 kB`）
- `docs/npu-moonshot/rust-v4/FLASH-DEPLOYMENT-REPORT.md` — 2026-12-16 NAND 烧录部署与冷启验证
- `docs/npu-moonshot/rust-v4/RELEASE-BENCH-CERT-REPORT.md` — 发布级压测与 `xr-cert` Ed25519 验签报告

### Tier 3 — 历史演进归档（仅供追溯，不再作为当前决策真源）
- `docs/npu-moonshot/rust-v4/` 早期阶段报告（Wave 1–7、硬件证伪实验记录）
- `docs/npu-moonshot/refactor-v3/` 与 `docs/npu-moonshot/xnr3/`（C/Zig 早期 NPU 探索与重构归档，已被 `ZeroOS-NPU-rs` 取代）

## 3. 文档卫生与构建门禁约定
- `scripts/build-preflight.sh` 严格放行 `docs/npu-moonshot/*` 下的纯文本工程文档，同时强制拦截：
  1. 其他任何 `docs/*` 目录文件；
  2. `docs/npu-moonshot/*` 下的二进制/压缩包扩展名（`.bin`/`.itb`/`.img`/`.elf`/`.tar`/`.gz`/`.xz`/`.zip`/`.zst`/`.o`/`.ko`/`.so`/`.a`/`.pdf`/`.png`/`.jpg`/`.jpeg`/`.gif`/`.pcap`/`.pcapng`）；
  3. 超过 **512 KiB** 的超大文件。
- 所有发版与 PR 合入前必须执行并通过：`scripts/build-preflight.sh --all --require-tarball` 与 `python3 scripts/check-uboot-ubi.py`。

## 4. 并发任务合入 `xr1710g` 主线的推荐顺序（与 `README-COORDINATION.md` §二.3 一致）

1. 先合入 `xr1710g-npu-moonshot`（`exp/npu-moonshot-phase0 @ e9d43f3f4a`）的 PCIe0 x2 link-up 修复 + **任务 03**（`chore/repo-hygiene-74-roadmap`，统一门禁绿灯、6.18→7.4 政策、人工复核后执行旧分支清理）。
2. 合入 **任务 01**（`feat/pppoe-egress-mtu`，PPPoE Egress MTU）与 **任务 02**（`feat/luci-flowsense-wave89`，LuCI FlowSense Wave 8/9 融合）。
3. 合入 **任务 04**（`feat/linux-7.4-release`，Linux 7.4 正式版升级，吸收任务 01 补丁并重验全量 strict `fuzz=0`）。
4. 合入 **任务 05**（`feat/mt76-upstream-rebase`，`mt76` Rebase，在任务 04 的新 Linux 7.4 上联动编译与 `modpost` 验证）。
5. 根据 **任务 06**（只读全网调研报告）中的 `P0` 项决定下一批增量（如 `hostapd` / `U-Boot` / 社区新修复）。
6. 统一执行全量构建 + 门禁（`build-preflight.sh --all --require-tarball` + `check-uboot-ubi.py` + `check-image-artifacts.py --require-dumpimage`）→ RAM-only（`initramfs-recovery.itb`）实机验收 → 人类批准后 `flash-gate.sh` 刷入生产 NAND。
