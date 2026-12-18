#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

DIST_DIR="${DIST_DIR:-$ROOT_DIR/dist}"
mkdir -p "$ROOT_DIR/.tmp-merge" "$DIST_DIR/nputx1" "$DIST_DIR/nputx0"
export TMPDIR="$ROOT_DIR/.tmp-merge"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT_DIR/target}"

SYNC_PKG=0
OPENWRT_PKG_DIR="${OPENWRT_PKG_DIR:-$ROOT_DIR/../package/firmware/zeroos-npu-firmware}"
if [ "${SYNC_OPENWRT:-0}" = "1" ]; then
    if [ ! -d "$OPENWRT_PKG_DIR" ]; then
        echo "ERROR: SYNC_OPENWRT=1 requested, but target directory does not exist: $OPENWRT_PKG_DIR" >&2
        exit 1
    fi
    SYNC_PKG=1
    mkdir -p \
        "$OPENWRT_PKG_DIR/files/nputx1" \
        "$OPENWRT_PKG_DIR/files/nputx0"
fi

OBJCOPY="${OBJCOPY:-$(command -v llvm-objcopy || command -v rust-objcopy || true)}"
if [ -z "$OBJCOPY" ]; then
    echo "ERROR: llvm-objcopy / rust-objcopy not found" >&2
    exit 1
fi

build_variant() {
    local mode="$1"
    shift
    echo "[BUILD] Building npu-firmware (${mode}) for riscv32imc-unknown-none-elf --release ..."
    # Do not overwrite RUSTFLAGS so zeroos-npu-rs/.cargo/config.toml target rustflags
    # (+zicsr,+zifencei, -enable-machine-outliner=never, --symbol-ordering-file, -D warnings)
    # remain the single source of truth.
    env -u RUSTFLAGS cargo build --release --target riscv32imc-unknown-none-elf -p npu-firmware -j2 "$@"

    local elf="$CARGO_TARGET_DIR/riscv32imc-unknown-none-elf/release/npu-firmware"
    local out_dir="$DIST_DIR/${mode}"
    local pkg_dir="$OPENWRT_PKG_DIR/files/${mode}"

    cp "$elf" "$out_dir/npu-firmware.elf"
    "$OBJCOPY" -O binary -j .text -j .rodata "$out_dir/npu-firmware.elf" "$out_dir/en7581_MT7996_npu_rv32.bin"
    "$OBJCOPY" -O binary -j .data "$out_dir/npu-firmware.elf" "$out_dir/en7581_MT7996_npu_data.bin"

    (cd "$out_dir" && sha256sum en7581_MT7996_npu_rv32.bin en7581_MT7996_npu_data.bin > SHA256SUMS)

    if [ "$SYNC_PKG" -eq 1 ]; then
        cp "$out_dir/en7581_MT7996_npu_rv32.bin" "$pkg_dir/en7581_MT7996_npu_rv32.bin"
        cp "$out_dir/en7581_MT7996_npu_data.bin" "$pkg_dir/en7581_MT7996_npu_data.bin"
        cp "$out_dir/SHA256SUMS" "$pkg_dir/SHA256SUMS"
    fi
}

build_variant "nputx1"
build_variant "nputx0" --no-default-features --features nputx0

echo "[BUILD] Dual-mode firmware packaging complete."
