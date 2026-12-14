#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
SRC_DIR="${1:-$ROOT_DIR/.npu-moonshot-tmp/ClankerNPU}"
BUILTINS_C="$ROOT_DIR/tools/npu-re/rv32_builtins.c"
BUILTINS_O="$ROOT_DIR/.npu-moonshot-tmp/rv32_builtins.o"

mkdir -p "$ROOT_DIR/.npu-moonshot-tmp"

if [ ! -d "$SRC_DIR" ]; then
  echo "ERROR: ClankerNPU source dir not found at $SRC_DIR" >&2
  exit 1
fi

PATCH_DIR="$ROOT_DIR/tools/npu-re/patches/clanker-npu"
if [ -d "$SRC_DIR/.git" ] && [ -d "$PATCH_DIR" ]; then
  git -C "$SRC_DIR" checkout -- .
  git -C "$SRC_DIR" clean -fd
  for p in "$PATCH_DIR"/*.patch; do
    [ -f "$p" ] && git -C "$SRC_DIR" apply "$p"
  done
fi

clang --target=riscv32-unknown-elf -march=rv32imc_zicsr_zifencei -mabi=ilp32 \
  -Os -ffreestanding -nostdlib -c "$BUILTINS_C" -o "$BUILTINS_O"

make -C "$SRC_DIR" \
  SOC=AN7581 WIFI=MT7996 CLANKER=0 NPUDBG=1 PROF=1 \
  CC="clang --target=riscv32-unknown-elf" \
  LD="ld.lld" \
  OBJCOPY="llvm-objcopy" \
  OBJDUMP="llvm-objdump" \
  SIZE="llvm-size" \
  LIBGCC="$BUILTINS_O"

install -d "$ROOT_DIR/package/firmware/clanker-npu/files"
install -m 0644 "$SRC_DIR/build/AN7581_MT7996/npu_rv32.bin" \
  "$ROOT_DIR/package/firmware/clanker-npu/files/en7581_MT7996_npu_rv32.bin"
install -m 0644 "$SRC_DIR/build/AN7581_MT7996/npu_data.bin" \
  "$ROOT_DIR/package/firmware/clanker-npu/files/en7581_MT7996_npu_data.bin"

sha256sum \
  "$ROOT_DIR/package/firmware/clanker-npu/files/en7581_MT7996_npu_rv32.bin" \
  "$ROOT_DIR/package/firmware/clanker-npu/files/en7581_MT7996_npu_data.bin"
