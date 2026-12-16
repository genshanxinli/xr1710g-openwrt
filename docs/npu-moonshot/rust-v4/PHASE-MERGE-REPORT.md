# XR1710G Rust 化项目 · Phase-Merge 合拢验收报告

- **日期**：2026-12-16
- **执行人**：主控协同（直接合拢，独占主仓 OpenWrt 构建树）
- **主仓路径**：`/home/lishujun/projects/xr1710g-npu-moonshot`
- **总体结论**：**PASS** —— 11-crate `zeroos-npu-rs/` 统一、N0=K2=U1=C11 四端契约收敛、OpenWrt 全链路串行编译及 5 套自动化门禁全部绿灯通过。

---

## 1. 跨路收敛与修复清单

1. **统一 `zeroos-npu-rs/` 工作区（合并 Neon 2 + Neon 4 + Neon 5）**：
   - 将三路分叉的 `npu-hal-iface` 收敛为单一规范契约 [lib.rs](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/npu-hal-iface/src/lib.rs)（`#![no_std]`、`#![forbid(unsafe_code)]`、0 外部依赖）：统一 `HartInfo`（`hart_id(&self) -> u8`）+ `StaticHartInfo`、`HwMutexOps`/`HwMutexGuard` + `TypedHwMutexGuard<T>`、`DmaRingOps`（Eagle + HostAdaptor 双端方法）+ `DmaSliceOps`、`regs` 与 `HifMmioBase`。
   - [an7581-npu-hal](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/an7581-npu-hal/src/lib.rs) 实现全部统一 trait：`527` LOC（`<= 650`）、`30` unsafe（`<= 55`）。
   - 修复 [link.ld](file:///home/lishujun/projects/xr1710g-npu-moonshot/zeroos-npu-rs/crates/npu-firmware/link.ld)：将 `.text.init`、`.text.hot` 与 `.text` 合并至单一 `.text` 输出段并保留 `__text_hot_start`/`__text_hot_end` 符号边界，确保 `llvm-objcopy -O binary -j .text -j .rodata` 不会遗漏启动代码或热路径。
2. **N0 = K2 = U1 = C11 四端契约收敛**：
   - 修复 [abi.rs](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-box/src/crates/xr-box/src/abi.rs)：`CtlHeader.crc32` 从“仅 payload”修正为“16 B 帧头前缀 + payload”，单测校验黄金向量 `0x366F_AAC5` 与帧头篡改拒绝。
   - 修复 [transport.rs](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-box/src/crates/xr-box/src/transport.rs)：对齐 K2 驱动实际 wire 格式（`send_msg` 精确 payload CRC 长度与 `rsp_len <= req_len`；`dram_read`/`dram_write` 采用 `36 B CtlDramReq + len B` 连续缓冲区，CRC 覆盖相应元数据/数据）。
   - [package/kernel/airoha-npu-ctl-rust/Makefile](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/airoha-npu-ctl-rust/Makefile) 已直连主仓 `zeroos-npu-rs/crates/npu-abi-spec/src/` 并修复 OpenWrt Make 变量转义与 `SHA256SUMS` 校验。
3. **主仓资产落地**：
   - K2 内核补丁：[992-51-net-airoha-npu-ctl-exports.patch](file:///home/lishujun/projects/xr1710g-npu-moonshot/target/linux/airoha/patches-7.4/992-51-net-airoha-npu-ctl-exports.patch)
   - K2 Rust 模块：[package/kernel/airoha-npu-ctl-rust/](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/kernel/airoha-npu-ctl-rust/Makefile)
   - U1–U2 用户态包：[package/utils/xr-box/](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-box/Makefile)、[package/utils/xr-cgroup2/](file:///home/lishujun/projects/xr1710g-npu-moonshot/package/utils/xr-cgroup2/Makefile)
   - 离线工具链：[tools/xr-rust-tools/](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/xr-rust-tools/Cargo.toml)（`xoc`、`xr-cert`、`xr-crypto`）
   - M5 台账与脚本：[mt76-m5-audit.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/mt76-m5-audit.md)、[xr1710g-dma-pool-probe.sh](file:///home/lishujun/projects/xr1710g-npu-moonshot/tools/npu-re/xr1710g-dma-pool-probe.sh)、[an7581-npu-dma-16m.dts.patch](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/an7581-npu-dma-16m.dts.patch)（opt-in 待测）
   - A8 DRAM 收紧补丁已合入 `.npu-moonshot-tmp/ClankerNPU/link.ld` 与 `tools/npu-re/test_phase3_whitepaper_gates.py`。

---

## 2. OpenWrt 串行集成构建与产物一致性实测

- **内核 `Image` 体积**：
  - C 基线（non-initramfs）：`14,923,784 B`
  - 合入 `CONFIG_RUST=y` + `992-51-net-airoha-npu-ctl-exports.patch` 后：`15,448,072 B`
  - 净增量：**`+524,288 B`（`+512.00 KiB <= 640 KiB`）— PASS**
- **`.ko` 模块 `vermagic` 统一性**（全数严格一致为 `7.4-rc4 SMP preempt mod_unload aarch64`）：
  - `mt7996e.ko`：`vermagic: 7.4-rc4 SMP preempt mod_unload aarch64`
  - `xr1710g_silicon_probe_rust.ko`：`vermagic: 7.4-rc4 SMP preempt mod_unload aarch64`
  - `airoha_npu_ctl_rust.ko`：`vermagic: 7.4-rc4 SMP preempt mod_unload aarch64`
- **`xr-box` 静态 Rust `std` 绑定验证**（`RUST_PREFER_DYNAMIC:=0`）：
  - 产物：[xr-box](file:///home/lishujun/projects/xr1710g-npu-moonshot/build_dir/target-aarch64_cortex-a53_musl/xr-box-0.1.0/target/aarch64-unknown-linux-musl/release/xr-box)（**`135 KiB`**）、`xr-box-0.1.0-r1.apk`（`82 KiB`）
  - `readelf -d` 仅依赖 OpenWrt 基础系统库 `[libgcc_s.so.1]` 与 `[libc.so]`，**零 `libstd-rust` 运行时依赖**。

---

## 3. 全套自动化测试与门禁复跑结果

| 套件 | 命令 | 结果 |
|---|---|---|
| `zeroos-npu-rs` 全工作区单测 | `cargo test --manifest-path zeroos-npu-rs/Cargo.toml --workspace -j4` | **45 passed, 0 failed, 0 warnings**（覆盖 N0+N1+N2/N3 全部 crate） |
| `zeroos-npu-rs` RV32IMC + CI 门禁 | `cargo build -p npu-firmware --target riscv32imc-unknown-none-elf --release` + `python3 zeroos-npu-rs/ci/check_npu_gates.py` | **PASS**（0 RV32A、`.text.hot=254 B <= 8192 B`、`objcopy npu_rv32.bin=802 B`、0 panic/fmt、`__image_end=0x84000322`、`__stack7=0x84020330`、HAL `527 LOC / 30 unsafe`、10/10 `#![forbid(unsafe_code)]`、C11 对齐已打 `992-51` 补丁的实时内核头文件通过） |
| K2 宿主机单测 | `cargo test --manifest-path package/kernel/airoha-npu-ctl-rust/host-tests/Cargo.toml --offline -j4` | **14 passed, 0 failed**（含与 `zeroos-npu-rs` 逐字节 SHA256 校验） |
| K1 负面编译门禁 | `./package/kernel/xr1710g-silicon-probe-rust/tests/test_negative_hl07.sh` | **3/3 PASS** |
| U1 `xr-box` 宿主机单测 | `cargo test --manifest-path package/utils/xr-box/src/Cargo.toml --offline -j4` | **20 passed, 0 failed, 0 warnings**（含 K2 wire framing 回归） |
| 离线工具链 `tools/xr-rust-tools` | `cargo test --manifest-path tools/xr-rust-tools/Cargo.toml --offline -j4` | **8 passed, 0 failed, 0 warnings** |

---

## 4. 下一步（Wave 2 · 6 路并行）

当前主仓已拥有单一规范真源 `zeroos-npu-rs/` 与完备的 OpenWrt K1/K2/U1/U2/M5 底座。接下来将 **“ZeroOS-NPU-rs 真机可启动全量等价性（对标 `ClankerNPU`）”** 拆分为 6 份零冲突提示词（见 [WAVE2-6NEON-PROMPTS.md](file:///home/lishujun/projects/xr1710g-npu-moonshot/docs/npu-moonshot/rust-v4/WAVE2-6NEON-PROMPTS.md)）派发执行。
