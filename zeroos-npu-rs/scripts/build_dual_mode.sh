#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

mkdir -p "$ROOT_DIR/../.tmp-merge" dist/nputx1 dist/nputx0 \
    "$ROOT_DIR/../package/firmware/zeroos-npu-firmware/files/nputx1" \
    "$ROOT_DIR/../package/firmware/zeroos-npu-firmware/files/nputx0"
export TMPDIR="$ROOT_DIR/../.tmp-merge"
export CARGO_TARGET_DIR="$ROOT_DIR/target"

OBJCOPY="${OBJCOPY:-$(command -v llvm-objcopy || command -v rust-objcopy || true)}"
if [ -z "$OBJCOPY" ]; then
    echo "ERROR: llvm-objcopy / rust-objcopy not found" >&2
    exit 1
fi

build_variant() {
    local mode="$1"
    shift
    echo "[BUILD] Building npu-firmware (${mode}) for riscv32imc-unknown-none-elf --release ..."
    RUSTFLAGS="-C target-feature=+zicsr,+zifencei -D warnings" cargo build --release --target riscv32imc-unknown-none-elf -p npu-firmware -j2 "$@"

    local elf="$CARGO_TARGET_DIR/riscv32imc-unknown-none-elf/release/npu-firmware"
    local out_dir="$ROOT_DIR/dist/${mode}"
    local pkg_dir="$ROOT_DIR/../package/firmware/zeroos-npu-firmware/files/${mode}"

    cp "$elf" "$out_dir/npu-firmware.elf"
    "$OBJCOPY" -O binary -j .text -j .rodata "$out_dir/npu-firmware.elf" "$out_dir/en7581_MT7996_npu_rv32.bin"
    "$OBJCOPY" -O binary -j .data "$out_dir/npu-firmware.elf" "$out_dir/en7581_MT7996_npu_data.bin"

    cp "$out_dir/en7581_MT7996_npu_rv32.bin" "$pkg_dir/en7581_MT7996_npu_rv32.bin"
    cp "$out_dir/en7581_MT7996_npu_data.bin" "$pkg_dir/en7581_MT7996_npu_data.bin"

    (cd "$out_dir" && sha256sum en7581_MT7996_npu_rv32.bin en7581_MT7996_npu_data.bin > SHA256SUMS)
    cp "$out_dir/SHA256SUMS" "$pkg_dir/SHA256SUMS"
}

build_variant "nputx1"
build_variant "nputx0" --no-default-features --features nputx0

echo "[BUILD] Dual-mode firmware packaging complete."
