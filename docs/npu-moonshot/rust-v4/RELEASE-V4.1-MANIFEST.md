# XR1710G Rust v4.1 Release Manifest

- **Date**: 2026-12-16
- **Board**: Gemtek XR1710G (UBI) — Airoha AN7581 (4× Cortex-A53 + 8-Hart RV32IMC NPU) + MediaTek MT7996E
- **Branch**: `exp/npu-moonshot-phase0`

---

## 1. OpenWrt Release Images (`bin/targets/airoha/an7581/`)

| Artifact | Size | SHA-256 |
|---|---:|---|
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-initramfs-recovery.itb` | 14 MiB | `bc0114764346a39d69d9109344d766f45731303260e4fe2c310e6dfb18f1040c` |
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-squashfs-sysupgrade.itb` | 18 MiB | `2b9062b772a65be305facf07b3b77c52ba65e64218822e609207e42cd7ecae00` |
| `openwrt-airoha-an7581-gemtek_xr1710g-ubi-chainload-uboot.itb` | 301 KiB | `c8a61d2544fdd080e14c3923b40aad3eeabdf04f9e543b7b4d158b89a262cc51` |

## 2. Dual-Mode `ZeroOS-NPU-rs` Firmware (`zeroos-npu-rs/dist/` & `package/firmware/zeroos-npu-firmware/files/`)

| Mode | File | Size | SHA-256 | `.text.hot` |
|---|---|---:|---|---:|
| `nputx1` (Default Full TX+RX) | `en7581_MT7996_npu_rv32.bin` | 64,688 B | `b91487050127ba612c8924163470ac7809d03cac82dab5022555d07de9f810e3` | 6,026 B (`<= 8,192 B`) |
| `nputx1` (Default Full TX+RX) | `en7581_MT7996_npu_data.bin` | 104 B | `df165bf11836e6a5e06591167083013759d955138adb69a858a126f9d790fe16` | — |
| `nputx0` (RX-only) | `en7581_MT7996_npu_rv32.bin` | 58,776 B | `5c302573ddadf221b622466e5c0fddde6eac1bef5756b67874cf913af689a244` | 3,874 B (`<= 8,192 B`) |
| `nputx0` (RX-only) | `en7581_MT7996_npu_data.bin` | 104 B | `8b3bb2190f9bf610b20368be460ac5b97c261a4ba76683567ada4b76cce98b4b` | — |

## 3. Item 1 Pre-Flash RAM-Only Verification Summary

All features were verified on real XR1710G silicon via RAM-only TFTP boot (`docs/npu-moonshot/rust-v4/hil-logs/item1-ram-verify/`):

1. **Kernel `992-52` Manual Reload Cooldown Guard (`2500 ms`)**:
   - Manual reload #1 succeeded (`353 ms`), immediate reload #2 (`< 1s`) rejected with `-EAGAIN` (`Resource temporarily unavailable`), `recovery_fail=0`.
   - Reload after `3s` settle succeeded (`343 ms`); concurrent reload (`B6.4`) rejected with `-EBUSY` (`Resource busy`), `wdt_events=0`.
2. **Hart 6 AOT Operator Sandbox (`xoc` -> `xr-box ctl aot` -> `op_enter` / Timer 1 Watchdog)**:
   - `demo_mark.bin` (`mark:1710`): `loaded_mask=0x1`, `exec_count=33477`, `last_cycles=477`, `last_ret=0x30001710`, `fault_count=0`, `traps=0`.
   - `demo_timeout.bin` (`j .`, `max_cycles=4000`): Timer 1 hardware watchdog aborted cleanly (`last_ret=0xf0000001`, `bypass_state=2`, `wdt_events=0`), all 8 harts alive.
   - `demo_trap.bin` (`0x00000000`): synchronous exception isolated (`last_ret=0xf0000002`, `last_fault=0x000b0002`, `mcause=2`, `wdt_events=0`).
   - Re-loaded `demo_mark.bin` and verified clean recovery (`exec_count=67276`, `last_ret=0x30001710`, `bypass_state=0`), then unloaded (`loaded_mask=0x0`).
3. **MT7996E Wi-Fi 7 Live AP + Lock-Free NPU PMU + ARM CPU Probes**:
   - Dual-band APs (`phy0.0-ap0` 2.4 GHz + `phy0.1-ap0` 5 GHz) UP, `token_info status: active`, 0 `dmesg` errors / 0 `0xdead2117`.
   - `xr-box ctl pmu 5`: `wifi_rx_pkts=79`, `h1=6.60%`, `h2=8.14%`, `h3=7.94%`, `h4=32.30%`, `s0_util_pct=13.75%`.
   - `xr-cgroup2 cpustats 10`: `ncpu=4`, `u_cp=0.007994`, `i_task_pct=99.775%`.
   - `xr-cgroup2 metrics 5`: `npud_rss_mib=0.250` (`256 KiB`), `npud_cpu_s_per_s=0.000000`.
4. **Offline Gates**: `check_npu_gates.py` PASS, `cargo test` PASS (`zeroos-npu-rs`, `xr-box` 21/21, `xr-rust-tools` 9/9), `test_phase3_whitepaper_gates.py` 49/49 OK.
