# XR1710G Rust 化工程 v4.1 —— 最终合拢与全链路验收报告

- **日期**：2026-12-16
- **主仓路径**：`/home/lishujun/projects/xr1710g-npu-moonshot`
- **总体结论**：**宿主机、交叉编译、OpenWrt 打包与全套 CI/E2E 门禁全部 PASS**；真机仅余 RAM-only TFTP 现场上机 HIL（严禁写入 Flash）。

---

## 1. 全栈交付物总览（主仓正式落地路径）

| 层级 / 阶段 | 正式路径 | 核心成果与红线核验 |
|---|---|---|
| **Stage K1**（内核 Rust + 硅探针） | [config-7.4](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/airoha/an7581/config-7.4)、[xr1710g-silicon-probe-rust](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/xr1710g-silicon-probe-rust/Makefile) | 启用 OpenWrt 原生 `CONFIG_KERNEL_RUST=y`（保持 GCC 15.3.0）；`CONFIG_DEVMEM` 关闭；内核 `Image` `15,448,072 B`（较 C 基线 `+512.00 KiB <= 640 KiB`）；3 项 HL-07 负面编译门禁全拒 |
| **Stage K2**（受控 NPU 通道） | [992-51-net-airoha-npu-ctl-exports.patch](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/airoha/patches-7.4/992-51-net-airoha-npu-ctl-exports.patch)、[airoha-npu-ctl-rust](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/airoha-npu-ctl-rust/Makefile) | C 导出补丁 `+159/-2` LOC（`<= 160`），零改热路径；Rust `mod tcb` `113` LOC（`<= 120`）；`/dev/airoha-npu-ctl` + Netlink 组播 + DebugFS；`vermagic` 与 `mt7996e.ko`、`xr1710g_silicon_probe_rust.ko` 严格一致为 `7.4-rc4 SMP preempt mod_unload aarch64` |
| **Stage N0–N3**（`ZeroOS-NPU-rs` 全量 NPU 固件） | [zeroos-npu-rs/](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/Cargo.toml)、[zeroos-npu-firmware](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/firmware/zeroos-npu-firmware/Makefile) | **14 个 `#![forbid(unsafe_code)]` 纯安全 crate** + 冻结 TCB [an7581-npu-hal](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/an7581-npu-hal/src/lib.rs)（`527` LOC `<= 650`、`30` `unsafe` `<= 55`）+ 8-Hart `npu-firmware`（含 `crt0_boot.S`、Hart 6 `op_entry.S`、PLIC & 4-Timer、Mailbox ISR/NDBG/SRAM、Eagle DP 实机 C-ABI、34 SET/11 GET Wi-Fi Init、双模式 `nputx1`/`nputx0`） |
| **Stage U1–U2**（用户态与离线工具链） | [xr-box](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-box/Makefile)、[xr-cgroup2](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-cgroup2/Makefile)、[tools/xr-rust-tools/](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/xr-rust-tools/Cargo.toml) | `xr-box` 单多调用二进制替换 4,362 LOC Shell，`RUST_PREFER_DYNAMIC:=0` 零 `libstd-rust` 运行时依赖；`xr-cgroup2`（`ctl.slice`/`obs.slice`）；零第三方依赖 `xoc` + `xr-cert`（Ed25519 + Fail-Closed） |
| **M5 & 全栈门禁** | [mt76-m5-audit.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/mt76-m5-audit.md)、[m5-abi-check](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/ci/m5-abi-check/run_m5_abi_check.sh)、[e2e-wire-tests](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/ci/e2e-wire-tests/Cargo.toml)、[xr1710g-hil-verify.sh](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/xr1710g-hil-verify.sh) | `mt76` 30 补丁 / 7,322 行台账；`mt7996` + `ClankerNPU` + 实时 Linux `airoha_offload.h` C11 `_Static_assert` 交叉校验全绿；U1↔K2↔N0 真实线字节回放 15/15 PASS；RAM-only HIL 一键验证脚本就绪 |

---

## 2. `ZeroOS-NPU-rs` 双模式固件终验数据（[check_npu_gates.py](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/ci/check_npu_gates.py)）

| 指标 | `nputx1`（全量 TX+RX） | `nputx0`（`-DEAGLE_NO_TX_PUSH`） | 门禁 |
|---|---:|---:|---|
| `.text` | `23,134 B` | `17,406 B` | DRAM |
| `.text.hot` | **`6,350 B`** | **`4,190 B`** | **`<= 8,192 B`** |
| `.rodata` | `26,864 B` | `26,856 B` | DRAM |
| `.data`（`en7581_MT7996_npu_data.bin`） | `100 B` | `100 B` | `> 0` & 4B 对齐 |
| `.dram_bss` | `26,656 B` | `26,656 B` | `0x841B0000..0x84200000` |
| `__image_end` / `__stack7` | `0x8400c350` / `0x8402c350` | `0x8400ace8` / `0x8402acf0` | `<= 0x84040000` |
| `__bss_end` | `0x3e900074` | `0x3e900074` | `+0x1000 <= 0x3E907800` |
| `en7581_MT7996_npu_rv32.bin` | `50,000 B` | `44,264 B` | `objcopy -j .text -j .rodata` |
| `RV32A` / `panic/fmt` / 热路径 `div/rem` | **`0 / 0 / 0`** | **`0 / 0 / 0`** | **`== 0`** |

- **`nputx1` SHA256**：
  - `en7581_MT7996_npu_rv32.bin`: `90c81f7832a39d0e78da8d2e5884cc11e283530f67c41bbeadf975d22611a1ec`
  - `en7581_MT7996_npu_data.bin`: `cd812e0da6730e1783ec8d1f3f77453dfb9b4d692e3c8a078db7851553df9784`
- **`nputx0` SHA256**：
  - `en7581_MT7996_npu_rv32.bin`: `50a0096cc39dfc6e78ddc9ec7251efad14a65af2b136e9cde0828f604ecf6ff5`
  - `en7581_MT7996_npu_data.bin`: `e4e64b51582cd9535b53622cdc1d838bdb53d2b684519e11d42ac539014d4954`

---

## 3. 全套自动化测试最终复跑汇总

| 套件 | 结果 |
|---|---|
| `zeroos-npu-rs` 全工作区单测 | **PASS**（全部 crate 含 `n1-sim-tests` 17/17、`n23-sim-tests` 8/8、0 warnings） |
| `npu-wifi-hooks` (`nputx0`) 单测 | **3/3 PASS** |
| `zeroos-npu-rs/ci/check_npu_gates.py` | **PASS**（双模式 ELF/BIN、14/14 `forbid(unsafe_code)`、HAL TCB、C11 交叉校验） |
| `zeroos-npu-rs/ci/e2e-wire-tests` | **15/15 PASS**（0 warnings） |
| `zeroos-npu-rs/ci/m5-abi-check/run_m5_abi_check.sh` | **PASS**（exit 0，0 warnings） |
| `package/kernel/airoha-npu-ctl-rust/host-tests` | **14/14 PASS** |
| `package/kernel/xr1710g-silicon-probe-rust/tests/test_negative_hl07.sh` | **3/3 PASS** |
| `package/utils/xr-box/src` | **20/20 PASS**（0 warnings） |
| `tools/xr-rust-tools` | **8/8 PASS**（0 warnings） |
| `tools/npu-re/xr1710g-hil-verify.sh` (`sh -n` + `--dry-run`) | **PASS**（0 Flash 写命令，fail-closed JSON） |
| OpenWrt `make package/utils/xr-box/compile` & `zeroos-npu-firmware/compile` | **PASS**（exit 0，0 `libstd-rust` 依赖） |

---

## 4. RAM-Only TFTP 真机 HIL 上机指引（0 Flash 写入）

1. 生成 RAM-only initramfs（宿主机）：
   `make target/linux/install V=s -j8`（或复制 `build_dir/.../Image-initramfs` 到 TFTP 根目录）。
2. U-Boot 串口仅加载到内存启动（严禁 `sysupgrade` / `mtd write`）：
   `tftpboot 0x81800000 xr1710g-rust-initramfs.bin && bootm 0x81800000`
3. 路由器上把 `.ko` 与双模式 NPU 固件传至 `/tmp/` 后执行一键只读/RAM 验收脚本：
   `sh /tmp/xr1710g-hil-verify.sh --run --out-dir /tmp/hil-out`
