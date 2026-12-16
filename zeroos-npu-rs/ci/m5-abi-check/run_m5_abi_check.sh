#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Cross-compile C11 _Static_assert verification of mt76/mt7996 headers against
# zeroos-npu-rs/generated/airoha_npu_abi_gen.h using aarch64-openwrt-linux-musl-gcc.

set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
WORK_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

mkdir -p "$REPO_ROOT/.tmp-merge"
export TMPDIR="$REPO_ROOT/.tmp-merge"
export STAGING_DIR="$REPO_ROOT/staging_dir"

TOOLCHAIN="$REPO_ROOT/staging_dir/toolchain-aarch64_cortex-a53_gcc-15.3.0_musl"
CC="$TOOLCHAIN/bin/aarch64-openwrt-linux-musl-gcc"
GCC_INC="$TOOLCHAIN/lib/gcc/aarch64-openwrt-linux-musl/15.3.0/include"

TARGET_DIR="$REPO_ROOT/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581"
MT76_DIR="$TARGET_DIR/mt76-2026.11.25~acb7b1c8"
LINUX_DIR="$TARGET_DIR/linux-7.4-rc4"
STAGING_INC="$REPO_ROOT/staging_dir/target-aarch64_cortex-a53_musl/usr/include"
ABI_GEN_DIR="$REPO_ROOT/zeroos-npu-rs/generated"

# Strict -std=c11 -Wall -Wextra -Werror -fsyntax-only verification.
exec "$CC" \
	-std=c11 -Wall -Wextra -Werror -fsyntax-only \
	-nostdinc -O2 \
	-D__KERNEL__ -DMODULE \
	-DKBUILD_BASENAME='"npu_abi_check"' \
	-DKBUILD_MODNAME='"mt7996e"' \
	-D__KBUILD_MODNAME=mt7996e \
	-DCONFIG_MAC80211_MESH -DCONFIG_MAC80211_DEBUGFS \
	-DCONFIG_MT76_NPU -DCONFIG_MT7996_NPU -DCONFIG_MT76_LEDS \
	-DCONFIG_NET_AIROHA_NPU=1 \
	-DARM64_S390_COMMON=1 \
	-DARM64_ASM_ARCH='"armv8.5-a"' \
	-Dasm=__asm__ -Dtypeof=__typeof__ \
	-fms-extensions -mgeneral-regs-only -mabi=lp64 -mlittle-endian \
	-isystem "$SCRIPT_DIR/kernel_compat" \
	-isystem "$GCC_INC" \
	-isystem "$MT76_DIR" \
	-isystem "$STAGING_INC/mac80211-backport/uapi" \
	-isystem "$STAGING_INC/mac80211-backport" \
	-isystem "$STAGING_INC/mac80211/uapi" \
	-isystem "$STAGING_INC/mac80211" \
	-isystem "$LINUX_DIR/arch/arm64/include" \
	-isystem "$LINUX_DIR/arch/arm64/include/generated" \
	-isystem "$LINUX_DIR/include" \
	-isystem "$LINUX_DIR/arch/arm64/include/uapi" \
	-isystem "$LINUX_DIR/arch/arm64/include/generated/uapi" \
	-isystem "$LINUX_DIR/include/uapi" \
	-isystem "$LINUX_DIR/include/generated/uapi" \
	-include backport/autoconf.h \
	-include backport/backport.h \
	-include "$LINUX_DIR/include/linux/compiler-version.h" \
	-include "$LINUX_DIR/include/linux/kconfig.h" \
	-include "$LINUX_DIR/include/linux/compiler_types.h" \
	-I"$ABI_GEN_DIR" \
	"$SCRIPT_DIR/mt7996_npu_abi_check.c"
