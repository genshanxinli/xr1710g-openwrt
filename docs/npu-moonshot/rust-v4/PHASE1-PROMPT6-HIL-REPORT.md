# XR1710G Phase 1 · Prompt 6 — Stage 1 RAM-Only HIL Report (Host-Side Complete / On-Device Deferred)

- **Date**: 2026-12-18 (20:02 PST)
- **Working directory**: `/home/lishujun/projects/xr1710g-npu-moonshot`
- **Branch**: `exp/npu-moonshot-phase0`
- **HEAD commit**: `e9d43f3f4a725ee9dd4f5bde1defaec93acd9cfe` (`xr1710g: fix EN7581 PCIe0 x2 link-up (clock/reset order, 3s poll, retry):`)
- **Commit created**: None (no `git commit`, no `git push`)
- **Overall status**: **Host-side gates PASS**; **On-device Stage 1 items SKIP** (router at `192.168.1.1` is **not** RAM-booted with the Prompt 5 `initramfs-recovery.itb` image yet)

## 1. Safety & Host-Side Verification (Step 0)

| Check | Result | Concrete Evidence |
| --- | --- | --- |
| `initramfs-recovery.itb` SHA-256 | **PASS** | `a337c16b094d3b738923887d511d938d24f372ff8f1f8b107c43efa8d2ff407a` (exact match, `14,288,220 B`) |
| `xr1710g-m4-hil-bench.sh --audit-flash-safety` | **PASS** | `exit 0`; `0 Flash-write commands and 0 persistent uci-commit calls in executable code` |
| `check-image-artifacts.py --require-dumpimage` | **PASS** | `exit 0`; `OK: openwrt-airoha-an7581-gemtek_xr1710g-ubi-squashfs-sysupgrade.itb, openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb, openwrt-airoha-an7581-gemtek_xr1710g-ubi-chainload-uboot.itb, sha256sums, and manifest verified` |
| `scripts/build-preflight.sh` | **PASS** | All 10 checks `OK` (`PATH`, `TOPDIR`, 73 shell scripts ash lint, 3 LuCI menu JSON, 2 Python gate scripts, 3 ACL + 2 RPCD, 3 LuCI Makefile conffiles, crypto redline, CPU mitigations, 1 tracked feed patch); **0** non-`docs/*` failures (`164` total `FAIL: forbidden path: docs/` lines: `163` pre-existing + `PHASE1-PROMPT6-HIL-REPORT.md` itself; re-run with `TMPDIR=/var/tmp` because `/tmp` was full) |
| Host default route (pre / mid / post) | **PASS** | `default via 192.168.31.1 dev wlan0 proto dhcp src 192.168.31.31 metric 600` (sole default route; untouched) |
| Router reachability (`192.168.1.1`) | **PASS** | Reachable on `enp44s0` (`00:58:28:d7:44:5e`): `1/1`, `0% packet loss`, `0.585 ms` |
| Optional live SSH baseline | **SKIP** | Router is not RAM-booted with Prompt 5 image; initial SSH probe was held by MCP `CONFIRM_REQUIRED` (out-of-workspace path guard) before user deferred on-device items. Zero mutations sent. |
| Profile A APKs (`banip`, `gawk`, `rpcd-mod-rpcsys`) | **PASS (absent)** | `ls bin/packages/aarch64_cortex-a53/packages/` returned `NONE_FOUND_IN_PACKAGES` |
| Flash / UCI / Git safety | **PASS** | 0 Flash writes, 0 `uci commit`, 0 router mutations, 0 `git push`, Prompt 1–5 files unmodified |

## 2. Artifact Sizes, SHA-256 & LEB-Aligned Ceiling Verification

| Artifact | Raw Size | Delta vs Baseline | LEB-Aligned (`0x1F000 = 126,976 B`) | SHA-256 |
| --- | ---: | ---: | ---: | --- |
| `sysupgrade.itb` | `18,720,092 B` (`17.853 MiB`) | `+126,976 B` (vs `18,593,116 B`) | `18,792,448 B` (`17.922 MiB`, `148 LEBs`) | `61ffaa8358e9e5e1bbf4fb6bc48d0ee118222a9e6f9eea03d74881a8d87b8c4a` |
| `initramfs-recovery.itb` | `14,288,220 B` (`13.626 MiB`) | `+0 B` (vs `14,288,220 B`) | `14,348,288 B` (`13.684 MiB`, `113 LEBs`) | `a337c16b094d3b738923887d511d938d24f372ff8f1f8b107c43efa8d2ff407a` |
| `chainload-uboot.itb` | `308,204 B` (`0.294 MiB`) | `+0 B` (vs `308,204 B`) | `380,928 B` (`0.363 MiB`, `3 LEBs`) | `b28d741d8d3a3c001124af6280685e47961572828f979071c931a769e0f58b8c` |

**Headroom verification (`sysupgrade.itb`, LEB-aligned `18,792,448 B`)**:
- `raw <= 18.5 MiB` (`19,398,656 B`): **PASS** (`17.853 MiB`)
- `leb_aligned <= 19,427,328 B`: **PASS** (`18,792,448 B`)
- Headroom vs `IMAGE_SIZE := 32612k` (`33,394,688 B`): **`14,602,240 B` (`13.926 MiB`)** — target `>= 13.32 MiB`: **PASS**
- Headroom vs `FIT_RAMOOPS_CEILING = 0x1FF0000` (`33,488,896 B`): **`14,696,448 B` (`14.016 MiB`)** — target `>= 13.41 MiB`: **PASS**

## 3. Manifest Cleanliness Verification

Verified against `bin/targets/airoha/an7581/openwrt-airoha-an7581-gemtek_xr1710g-ubi.manifest`:

```text
airoha-en7581-mt7996-zeroos-npu-firmware - 0.1.0-r1
dnsmasq-full - 2.93-r13
kmod-crypto-lib-curve25519 - 7.4_rc4-r1
kmod-iptunnel4 - 7.4_rc4-r1
kmod-udptunnel4 - 7.4_rc4-r1
kmod-udptunnel6 - 7.4_rc4-r1
kmod-wireguard - 7.4_rc4-r1
luci-proto-wireguard - 26.345.80893~b4afcde
resolveip - 2
wireguard-tools - 1.0.20260223-r3
```

- Required Tier 0 packages present: `airoha-en7581-mt7996-zeroos-npu-firmware`, `dnsmasq-full`, `kmod-wireguard`, `wireguard-tools`, `luci-proto-wireguard`.
- Forbidden/absent packages confirmed absent: `libopenssl`, `libnettle`, `libnetfilter-conntrack`, legacy `dnsmasq`, closed-source/clanker NPU firmware, `kmod-ipt*`, `kmod-br-netfilter`, `kmod-ebtables`, `dockerd`, `smartdns`, `banip`.

## 4. Stage 1 Eight On-Device RAM-Only HIL Acceptance Items

| # | Acceptance Item | Status | Reason / Evidence |
| --- | --- | --- | --- |
| 1 | `xr-cgroup2` nested slice `selfcheck` + `obs.slice/memory.peak` & `memory.current` baseline | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 2 | `xr-box plugin status --json` latency/7-key schema + `plugin check --strict --with-tc` (and `--strict-tmpfs` negative check) | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 3 | Zero-fork `ubus call luci.airoha_flowsense getPluginOverview` latency + 1:1 key/value parity vs Rust + `getSnapshot` regression | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 4 | `/proc/meminfo` (`MemTotal >= 1920000 kB`, `SwapTotal == 0`, `MemAvailable`/`Shmem`/`SUnreclaim`), `/proc/cpuinfo Features:`, `/proc/vmstat` `allocstall_*` start snapshot | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 5 | Clean idle CPU (`/etc/init.d/xr-cgroup2 cpustats 10`, `u_cp <= 0.008`) | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 6 | WireGuard (`lsmod`/`modinfo`/`wg --version`/temp `wg0`) + `dnsmasq-full` exact token-boundary check + no `/usr/lib/libssl.so*` / `libcrypto.so*` | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 7 | Wave 9 HIL smoke (`xr1710g-m4-hil-bench.sh --tier smoke`), Wi-Fi 7 `token_info`, `nct7802` fan/thermal, optional WireGuard throughput benchmark | **SKIP** | Router not RAM-booted with Prompt 5 `initramfs-recovery.itb` yet |
| 8 | Optional RAM sideload test (`banip` + `gawk` + `rpcd-mod-rpcsys` `.apk`) + pure `nftables` cleanliness | **SKIP** | Profile A APKs not built (`NONE_FOUND_IN_PACKAGES` in `bin/packages/aarch64_cortex-a53/packages/`); router also not RAM-booted with Prompt 5 image |

## 5. Pending Baselines (To Capture After RAM-Booting `0x85000000`)

Load `bin/targets/airoha/an7581/openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb` (SHA-256 `a337c16b094d3b738923887d511d938d24f372ff8f1f8b107c43efa8d2ff407a`) via U-Boot `boot_httpd` to `0x85000000`, then execute items 1–7 to populate:
- `MemAvailable`, `Shmem`, `SUnreclaim` baseline
- `obs.slice/memory.peak` & `obs.slice/memory.current` (for locking `obs.slice/memory.max`)
- `/proc/cpuinfo Features:` (determines Profile B `CONFIG_OPENSSL_PREFER_CHACHA_OVER_GCM=y` vs benchmark)
- Clean idle `u_cp`
- `xr-box plugin status --json` and `ubus call luci.airoha_flowsense getPluginOverview` latency and recursive parity
- WireGuard throughput / per-CPU impact (or `SKIP (no peer)`)
- Post-test `dmesg | tail -n 80` and `allocstall_*` delta (`== 0`)

## 6. Stage 2 Pending Checklist (NOT Executed — Requires Explicit User Flash Authorization)

After Stage 1 passes and the user separately authorizes flashing:
- 72-hour soak on flashed `ubi0` firmware:
  - `ubi0` / MTD write delta `<= 1 MiB/day`
  - `oom_kill == 0` across all slices
  - `allocstall_*` delta `== 0` (`dma`, `dma32`, `normal`, `movable`)
  - Zero regression on Wi-Fi 7 (`token_count: 0 -> 0 / 16384`) and dual PPE offload
  - Thermal / `nct7802` fan closed-loop health (do **not** touch `EN7581_I2C2_RST` or `EN7581_USB_HOST_P1_U3_PHY_RST`)
