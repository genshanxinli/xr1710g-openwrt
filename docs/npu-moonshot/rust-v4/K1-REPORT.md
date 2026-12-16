# XR1710G Rust 化项目 · Stage K1 完工验收报告（Neon 1）

- **日期**：2026-12-16
- **负责人**：Neon 1（Stage K1 唯一 OpenWrt 构建负责人）
- **主仓路径**：`/home/lishujun/projects/xr1710g-npu-moonshot`
- **目标平台**：`airoha/an7581`（`aarch64_cortex-a53_musl`，Linux `7.4-rc4`）
- **宿主机工具链**：`rustc 1.99.1 (58cf8f9c3 2026-10-13)`（LLVM `23.1.1`，经 `CONFIG_RUST_TOOLCHAIN_HOST=y` 复用并安装至 `staging_dir/host`）、`bindgen-cli 0.73.2`、GCC `15.3.0`
- **总体状态**：构建侧与静态门禁 **K1-G1 / K1-G2（Image 增量与 vermagic 子项）/ K1-G5 全部 PASS**；上机侧 **K1-G2（`/proc/meminfo` 相对 C 基线 `<= 1 MiB` 子项）/ K1-G3 / K1-G4 / K1-G6** 已就绪并附 RAM-only 人工 HIL 测试清单（未写入路由器 Flash）。

## 1. 交付物与配置变更清单

### 1.1 蓝图归档与基线备份
| 项目 | 路径 | 说明 / 校验 |
|---|---|---|
| v4.1 总蓝图归档 | `docs/npu-moonshot/rust-v4/xr1710g-rust-v4.1-master-blueprint.md` | 43,543 B；SHA256 `85dd03dde5a11f7cae6f26adfa7fcccf02294e99f345e736dcd21a48870a2b5a` |
| `.config` 回滚备份 | `.config.pre-rust-k1.bak` | Stage K1 变更前完整 `.config` 备份（1 秒回滚用） |
| Rust 内核模块包 | `package/kernel/xr1710g-silicon-probe-rust/` | `Makefile`、`src/Kbuild`、`src/xr1710g_silicon_probe_rust.rs`、`tests/test_negative_hl07.sh` |
| 构建产物 APK | `bin/targets/airoha/an7581/packages/kmod-xr1710g-silicon-probe-rust-7.4_rc4-r1.apk` | 已生成（无 `AUTOLOAD`，不默认进 rootfs 自启） |

### 1.2 `dl/` 三个精确压缩包与 SHA256 核对
| 文件 | 来源 | 大小 | SHA256 核对 |
|---|---|---|---|
| `dl/rust-src-1.99.1.tar.xz` | `https://rsproxy.cn/dist/2026-10-15/` | 5.59 MiB | `e485a88c45db546b73571df7bebfcb4454ba4fb552c492e25fc5b00eeb5bf22d` (**OK**) |
| `dl/llvm-tools-1.99.1-x86_64-unknown-linux-gnu.tar.xz` | `https://rsproxy.cn/dist/2026-10-15/` | 39.16 MiB | `8429c5117debfb45c22cf2f97712ef00e0e94976c96cf92f661974a458ca7e84` (**OK**) |
| `dl/bindgen-cli-0.73.2-vendor.tar.zst` | `make tools/bindgen/download V=s` | 4,711,825 B | `344dc1b59d2cdb9c8795c5f2fad5d813dd40fc7ee725876097a3c259a06e2807` (**OK**) |

### 1.3 `.config` 与 `target/linux/airoha/an7581/config-7.4`（修复 A1）
- **`.config`**（经 `make defconfig` 校验全部保留）：`CONFIG_DEVEL=y`、`CONFIG_RUST_TOOLCHAINOPTS=y`、`CONFIG_RUST_TOOLCHAIN_HOST=y`、`CONFIG_RUST_TOOLCHAIN_HOST_PATH=""`、`CONFIG_USE_RUST_HOST=y`、`CONFIG_USE_RUST_TOOLCHAIN=y`、`CONFIG_KERNEL_RUST=y`、`CONFIG_BUILD_BINDGEN=y`、`CONFIG_USE_LLVM_BUILD=y`、`CONFIG_RUST_PANIC_IMMEDIATE_ABORT=y`、`CONFIG_RUST_PREFER_DYNAMIC=y`、`CONFIG_PACKAGE_kmod-xr1710g-silicon-probe=m`、`CONFIG_PACKAGE_kmod-xr1710g-silicon-probe-rust=m`。
- **`target/linux/airoha/an7581/config-7.4`**：删除过期 `CONFIG_RUSTC_LLVM_MAJOR_VERSION=0`；新增 `CONFIG_RUST=y` 与 `# CONFIG_RUST_SERIAL_DEV_BUS_ABSTRACTIONS is not set`（避免 7.4 `syncconfig` 交互阻塞）。
- **内核最终 `.config` 红线核查**：已启用 `CONFIG_CC_IS_GCC=y`、`CONFIG_RUST=y`、`CONFIG_RUST_IS_AVAILABLE=y`、`CONFIG_RUSTC_VERSION=109901`、`CONFIG_RUST_OVERFLOW_CHECKS=y`；确认关闭 `CONFIG_DEVMEM`、`CONFIG_RUST_DEBUG_ASSERTIONS`、`CONFIG_RUST_KERNEL_DOCTESTS`、`CONFIG_SAMPLES` / `CONFIG_SAMPLES_RUST`。

### 1.4 `package/kernel/xr1710g-silicon-probe-rust/`（修复 A2）
- `Makefile`：`KernelPackage/xr1710g-silicon-probe-rust`，`DEPENDS:=@TARGET_airoha_an7581 @KERNEL_RUST`，`KCONFIG:=CONFIG_DEBUG_FS CONFIG_RUST`，`CONFLICTS:=kmod-xr1710g-silicon-probe`，无 `AUTOLOAD`。
- `src/xr1710g_silicon_probe_rust.rs`：DebugFS 目录修正为 `Dir::new(c"xr1710g_silicon_probe")`（与 C 版 `/sys/kernel/debug/xr1710g_silicon_probe/status` 路径 100% 等价）；`#[forbid(unsafe_code)] mod policy` 中新增 `assert!(b.regs[j].offset % 4 == 0);`；`module!` 名称 `xr1710g_silicon_probe_rust`，`allow_raw` 默认 `false`，仅 3 处 `unsafe`。

### 1.5 并发隔离与红线遵守
- 仅修改 `.config`、`dl/`、`target/linux/airoha/an7581/config-7.4`、`package/kernel/xr1710g-silicon-probe-rust/`、`docs/npu-moonshot/rust-v4/`。
- 未碰 `work-parallel/`、`/home/lishujun/projects/xr1710g-openwrt`、原 C 版 `package/kernel/xr1710g-silicon-probe/`；未执行任何 Git 写操作；未改 `rustup` 或创建 `.cargo/config*`；全部 `make` 严格限流 `-j8`。

## 2. 全链路编译命令与退出码

| # | 命令 | 退出码 | 耗时 / 备注 |
|---|---|---|---|
| 1 | `make defconfig` | `0` | 5.79s；`.config` 全部 Rust 选项保留 |
| 2 | `make tools/rust/compile V=s -j8` | `0` | 复用宿主机 `rustc 1.99.1` 并安装至 `staging_dir/host` |
| 3 | `make tools/bindgen/download V=s` | `0` | 生成 `bindgen-cli-0.73.2-vendor.tar.zst` 且 SHA256 精确匹配 |
| 4 | `make tools/bindgen/compile V=s -j8` | `0` | `time: tools/bindgen/compile#107.37#3.43#15.33` |
| 5 | `make target/linux/compile V=s -j8` | `0` | `time: target/linux/compile#63.48#6.77#24.16`（首次因 `RUST_SERIAL_DEV_BUS_ABSTRACTIONS` 触发 `syncconfig` 退出，于 `config-7.4` 显式关闭后一次通过） |
| 6 | `make package/kernel/mt76/compile V=s -j8` | `0` | 回归编译通过 |
| 7 | `make package/kernel/xr1710g-silicon-probe-rust/compile V=s -j8` | `0` | `time: package/kernel/xr1710g-silicon-probe-rust/compile#1.11#0.36#1.51` |
| 8 | `./package/kernel/xr1710g-silicon-probe-rust/tests/test_negative_hl07.sh` | `0` | 509ms；3/3 编译期负面用例均正确拒绝 |

## 3. 门禁逐项实测证据

### 3.1 K1-G1：编译警告门禁（PASS）
- **`package/kernel/xr1710g-silicon-probe-rust/compile`**：**0 条 Rust 警告，0 条 Kbuild/modpost 警告**。
- **`target/linux/compile`**：**0 条 Rust 编译器警告，0 条新增 C 编译器警告**（仅存在内核既有的 `crypto` 等模块 `modpost: missing MODULE_DESCRIPTION()` 提示）。
- **`package/kernel/mt76/compile`**：**0 条 C 编译器警告**；如实记录 `mt76` 既有 3 条 `modpost` 警告（未新增）：
  1. `WARNING: modpost: missing MODULE_DESCRIPTION() in .../mt76.o`
  2. `WARNING: modpost: missing MODULE_DESCRIPTION() in .../mt76-connac-lib.o`
  3. `WARNING: modpost: missing MODULE_DESCRIPTION() in .../mt7996/mt7996e.o`
  （连同依赖包既有的 `compat.ko`、`cfg80211.ko`、`mac80211.ko`、`gpio-button-hotplug.ko` `modpost` 提示。）

### 3.2 K1-G2：`Image` 增量与 `.ko` 元数据门禁（构建侧 PASS；`/proc/meminfo` 子项待 HIL）

#### OpenWrt 内核 `Image` 精确字节对比
| 版本 | 文件路径 | 精确大小（Bytes） | 折合 KiB / MiB |
|---|---|---|---|
| C 基线（Rust 前，non-initramfs） | `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/Image`（Dec 15 22:48） | `14,923,784` | `14,574.01 KiB`（14.23 MiB） |
| Rust 使能后（non-initramfs） | `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/arch/arm64/boot/Image` | `15,382,536` | `15,022.01 KiB`（14.67 MiB） |
| **净增量（Rust - C）** | — | **`+458,752 B`** | **`+448.00 KiB`（+0.4375 MiB）** |

- **门禁判定**：`+448.00 KiB <= 640 KiB`（`655,360 B`），**PASS**（余量 `192.00 KiB`）。
- **透明说明**：编译前 `linux-7.4-rc4/arch/arm64/boot/Image` 曾为 `40,286,216 B`，经核对与 `build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/Image-initramfs`（`40,286,216 B`）完全一致，系此前执行 `target/linux/install` 生成 initramfs 镜像时覆写所致；因此同类（non-initramfs）口径应以 `build_dir/.../linux-airoha_an7581/Image`（`14,923,784 B`）为 C 基线。

#### 内核模块大小与 `modinfo`
1. **`xr1710g_silicon_probe_rust.ko`**
   - 未 strip（构建目录）：**`17,264 B`**（`16.86 KiB`）
   - 已 strip（ipkg 打包目录）：**`15,120 B`**（`14.77 KiB`）
   - `modinfo` 关键字段：
     - `name`: `xr1710g_silicon_probe_rust`
     - `vermagic`: `7.4-rc4 SMP preempt mod_unload aarch64`
     - `license`: `GPL`
     - `author`: `genshanxinli <127909456+genshanxinli@users.noreply.github.com>`
     - `description`: `XR-38 read-only AN7581 SOE/GDMA/HSDMA debugfs probe (Rust)`
     - `depends`: `（空）`
     - `parm`: `allow_raw:Probe unconfirmed GDMA/HSDMA candidate windows (default: no) (bool)`

2. **`mt7996e.ko`**
   - 未 strip（构建目录）：**`304,904 B`**（`297.76 KiB`）
   - 已 strip（ipkg 打包目录）：**`294,200 B`**（`287.30 KiB`）
   - `modinfo` 关键字段：
     - `name`: `mt7996e`
     - `vermagic`: `7.4-rc4 SMP preempt mod_unload aarch64`（与 Rust 模块完全一致）
     - `license`: `Dual BSD/GPL`
     - `depends`: `mt76,mac80211,cfg80211,mt76-connac-lib,nf_flow_table,hwmon`
     - `parm`: `coredump_memdump`, `wed_enable`, `npu_bypass_5g_with_6g`, `hw_ps_buffering`, `dynamic_mlo_select`, `sr_scene_detect`, `npu_tx_ring_size`

### 3.3 K1-G5：编译期负面测试门禁（PASS）
执行 `./package/kernel/xr1710g-silicon-probe-rust/tests/test_negative_hl07.sh`（退出码 `0`，耗时 `509ms`），在 `mktemp -d` 临时目录隔离编译并在 `trap EXIT` 中自动清理，3 项负面用例全部在编译期被 `rustc` 拒绝（Kbuild 退出码 `2`，`error[E0080]: evaluation panicked`）：

| 用例名 | 注入违规 | 预期结果 | 实测结果 |
|---|---|---|---|
| `hl07_pcie_denied_0x1fc00000` | 在 `BLOCKS` 注入 PCIe 禁区基址 `0x1fc0_0000` | 编译期 panic 拒绝 | **PASS**（`error[E0080]`: `assertion failed: !block_denied(b.base, b.window)`） |
| `offset_out_of_window_0x200` | 寄存器偏移 `0x200` 超出 `0x100` 窗口 | 编译期 panic 拒绝 | **PASS**（`error[E0080]`: `assertion failed: (b.regs[j].offset as u64) + 4 <= b.window as u64`） |
| `offset_unaligned_0x002` | 寄存器偏移 `0x002` 非 4 字节对齐 | 编译期 panic 拒绝 | **PASS**（`error[E0080]`: `assertion failed: b.regs[j].offset % 4 == 0`） |

测试结束后核对主仓工作目录无临时文件残留。

## 4. 供人工执行的 RAM-only TFTP 上机测试命令清单（K1-G2 内存子项 / K1-G3 / K1-G4 / K1-G6）

> **安全提醒**：以下全部操作仅在内存（RAM）中执行，**严禁**对路由器执行 `sysupgrade`、`mtd write` 或任何 Flash 写入操作。

### 4.1 宿主机：生成 RAM-only initramfs 镜像并准备 TFTP 产物
```bash
cd /home/lishujun/projects/xr1710g-npu-moonshot

# 0. 可选：先保存现有 C 基线 initramfs 镜像，用于 K1-G2 /proc/meminfo 对照
# cp build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/Image-initramfs /srv/tftp/xr1710g-c-baseline-initramfs.bin

# 1. 仅生成 Rust RAM-only initramfs 镜像（如需随新内核启动）
make target/linux/install V=s -j8

# 2. 将 initramfs 镜像复制到本机 TFTP 根目录（路径按实际 TFTP 服务调整）
# ls -lh bin/targets/airoha/an7581/*initramfs*
# cp bin/targets/airoha/an7581/*initramfs* /srv/tftp/xr1710g-rust-k1-initramfs.bin
```

### 4.2 路由器 U-Boot 串口：RAM-only TFTP 引导（不写 Flash）
```text
# 如需采集 K1-G2 C 基线内存对照，先 TFTP 启动 C 基线镜像并记录 /proc/meminfo，再重启引导 Rust 镜像：
setenv ipaddr <ROUTER_IP>
setenv serverip <HOST_TFTP_IP>
tftpboot 0x81800000 xr1710g-rust-k1-initramfs.bin
bootm 0x81800000
```

### 4.3 路由器 SSH / 串口：传送 `.ko` 并执行 K1-G2（内存）/ K1-G3 / K1-G4 / K1-G6 验收
```bash
# 宿主机将编译好的 Rust 模块传至路由器 RAM（/tmp）（亦可使用 ipkg 中 strip 后版本：
# build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/xr1710g-silicon-probe-rust/ipkg-aarch64_cortex-a53/kmod-xr1710g-silicon-probe-rust/lib/modules/7.4-rc4/xr1710g_silicon_probe_rust.ko）
scp build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/xr1710g-silicon-probe-rust/xr1710g_silicon_probe_rust.ko \
    root@<ROUTER_IP>:/tmp/
```

在路由器终端依次执行：
```sh
# --- K1-G2（内存子项）与 K1-G4 基线：记录内存（对比 C 基线 MemTotal/MemAvailable 差值 <= 1 MiB）与 mt7996e / NPU 状态 ---
uname -a
grep -E 'MemTotal|MemFree|MemAvailable|Slab' /proc/meminfo
lsmod | grep -E 'mt7996|mt76|airoha|xr1710g'
dmesg | grep -iE 'mt7996|npu|wed|rust' | tail -n 30

# --- K1-G3：确保原 C 版已卸载（共享 /sys/kernel/debug/xr1710g_silicon_probe）---
if lsmod | grep -q '^xr1710g_silicon_probe '; then
    rmmod xr1710g_silicon_probe
fi

# 加载 Rust 探针（默认 allow_raw=false）
insmod /tmp/xr1710g_silicon_probe_rust.ko
lsmod | grep xr1710g_silicon_probe_rust
dmesg | tail -n 15

# 读取 debugfs，核对路径与逐寄存器输出格式与 C 版一致（注：首行标题带 (Rust) 标识后缀，其余块与寄存器字段格式等价）
cat /sys/kernel/debug/xr1710g_silicon_probe/status

# --- K1-G6：反复加载/卸载稳定性与无泄漏验证 ---
for i in 1 2 3 4 5; do
    rmmod xr1710g_silicon_probe_rust
    insmod /tmp/xr1710g_silicon_probe_rust.ko
    cat /sys/kernel/debug/xr1710g_silicon_probe/status >/dev/null
done
dmesg | grep -iE 'BUG|WARNING|Oops|panic|taint|xr1710g' | tail -n 30
grep -E 'MemTotal|MemFree|MemAvailable|Slab' /proc/meminfo

# 卸载收尾
rmmod xr1710g_silicon_probe_rust
```

### 4.4 一键回滚方案（宿主机，如需退回纯 C 构建）
```bash
cd /home/lishujun/projects/xr1710g-npu-moonshot
cp .config.pre-rust-k1.bak .config
# 手动还原 target/linux/airoha/an7581/config-7.4 中 CONFIG_RUST=y 与 # CONFIG_RUST_SERIAL_DEV_BUS_ABSTRACTIONS is not set
make defconfig
```
