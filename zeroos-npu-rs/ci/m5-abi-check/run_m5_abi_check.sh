#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only
# Cross-compile C11 _Static_assert verification of mt76/mt7996 headers against
# zeroos-npu-rs/generated/airoha_npu_abi_gen.h using aarch64-openwrt-linux-musl-gcc.

set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
WS_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Resolve main repo root (works in both zeroos-npu-rs/ and work-parallel/*/ws/)
if [ -n "${ZEROOS_REPO_ROOT:-}" ] && [ -d "${ZEROOS_REPO_ROOT}/staging_dir" ]; then
    REPO_ROOT="$ZEROOS_REPO_ROOT"
else
    REPO_ROOT="$WS_ROOT"
    while [ "$REPO_ROOT" != "/" ]; do
        if [ -d "$REPO_ROOT/staging_dir" ] && [ -d "$REPO_ROOT/build_dir" ]; then
            break
        fi
        REPO_ROOT="$(dirname "$REPO_ROOT")"
    done
fi

mkdir -p "$WS_ROOT/.tmp-merge"
export TMPDIR="$WS_ROOT/.tmp-merge"
export STAGING_DIR="$REPO_ROOT/staging_dir"

TOOLCHAIN="$REPO_ROOT/staging_dir/toolchain-aarch64_cortex-a53_gcc-15.3.0_musl"
CC="$TOOLCHAIN/bin/aarch64-openwrt-linux-musl-gcc"
GCC_INC="$TOOLCHAIN/lib/gcc/aarch64-openwrt-linux-musl/15.3.0/include"

TARGET_DIR="$REPO_ROOT/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581"
OFFLOAD_HDR_REL="include/linux/soc/airoha/airoha_offload.h"
LINUX_DIR=""
if [ -n "${KERNEL_BUILD_DIR:-}" ]; then
    LINUX_DIR="$KERNEL_BUILD_DIR"
elif [ -n "${AIROHA_KERNEL_DIR:-}" ]; then
    LINUX_DIR="$AIROHA_KERNEL_DIR"
else
    LINUX_DIR="$(python3 - "$REPO_ROOT" "$OFFLOAD_HDR_REL" <<'PY'
import pathlib, re, sys

repo_root = pathlib.Path(sys.argv[1])
hdr_rel = pathlib.Path(sys.argv[2])
ver_re = re.compile(r"^linux-(\d+)\.(\d+)(?:\.(\d+))?(?:-(rc|pre|alpha|beta)(\d+))?")
stage_ranks = {"alpha": -3, "beta": -2, "pre": -1, "rc": 0, None: 1}

def key(p: pathlib.Path):
    m = ver_re.match(p.name)
    if not m:
        return (-1, -1, -1, -1, -1, p.name)
    return (
        int(m.group(1)),
        int(m.group(2)),
        int(m.group(3) or 0),
        stage_ranks[m.group(4)],
        int(m.group(5) or 0),
        p.name,
    )

cands = [
    p for p in (repo_root / "build_dir").glob("target-*/linux-airoha_an7581/linux-*")
    if p.is_dir() and (p / hdr_rel).is_file()
]
if cands:
    cands.sort(key=key)
    print(cands[-1])
PY
)"
fi
if [ -z "$LINUX_DIR" ] || [ ! -d "$LINUX_DIR" ] || [ ! -f "$LINUX_DIR/$OFFLOAD_HDR_REL" ]; then
    echo "ERROR: No Linux kernel directory containing $OFFLOAD_HDR_REL found (checked KERNEL_BUILD_DIR, AIROHA_KERNEL_DIR, and $REPO_ROOT/build_dir/target-*/linux-airoha_an7581/linux-*). Set KERNEL_BUILD_DIR or AIROHA_KERNEL_DIR." >&2
    exit 1
fi
LINUX_PARENT="$(dirname "$LINUX_DIR")"
if [ -d "$LINUX_PARENT" ] && ls -d "$LINUX_PARENT"/mt76-* >/dev/null 2>&1; then
    TARGET_DIR="$LINUX_PARENT"
fi
echo "[INFO] Using LINUX_DIR=$LINUX_DIR"
MT76_DIR=""
for cand in "$TARGET_DIR"/mt76-*; do
    if [ -d "$cand/mt7996" ]; then
        MT76_DIR="$cand"
        break
    fi
done
if [ -z "$MT76_DIR" ] && [ -d "$LINUX_DIR/drivers/net/wireless/mediatek/mt76/mt7996" ]; then
    MT76_DIR="$LINUX_DIR/drivers/net/wireless/mediatek/mt76"
fi
STAGING_INC="$REPO_ROOT/staging_dir/target-aarch64_cortex-a53_musl/usr/include"
ABI_GEN_DIR="$WS_ROOT/generated"

EXTRA_DEFS=""
if [ -f "$MT76_DIR/mt7996/mt7996.h" ] && grep -q "struct mt7996_npu_emlsr_event" "$MT76_DIR/mt7996/mt7996.h"; then
    EXTRA_DEFS="-DHAVE_MT7996_EMLSR_EVENT=1"
else
    echo "[INFO] mt7996_npu_emlsr_event absent in live mt76 headers; eMLSR event assertions skipped."
fi

# Cross-check Rust npu-abi-spec WlanSetCmd (0..33 = 34) and WlanGetCmd (0..10 = 11)
# enum discriminants against C11 WLAN_FUNC_*_MAX_NUM expectations before invoking GCC.
python3 - "$WS_ROOT/crates/npu-abi-spec/src/wifi.rs" <<'PY'
import re, sys, pathlib
p = pathlib.Path(sys.argv[1])
if not p.is_file():
    sys.exit(f"ERROR: missing Rust ABI spec {p}")
text = p.read_text(encoding="utf-8")

def check_enum(enum_name: str, expected_count: int) -> None:
    m = re.search(rf"pub\s+enum\s+{enum_name}\s*\{{(.*?)\}}", text, re.S)
    if not m:
        sys.exit(f"ERROR: enum {enum_name} not found in {p}")
    vals = [int(v, 0) for v in re.findall(r"=\s*(0x[0-9a-fA-F]+|\d+)\s*,", m.group(1))]
    expected = list(range(expected_count))
    if vals != expected:
        sys.exit(f"ERROR: {enum_name} discriminants mismatch: got {vals}, expected {expected}")

check_enum("WlanSetCmd", 34)
check_enum("WlanGetCmd", 11)
PY

# Strict -std=c11 -Wall -Wextra -Werror -fsyntax-only verification.
# shellcheck disable=SC2086
exec "$CC" \
	-std=c11 -Wall -Wextra -Werror -fsyntax-only \
	-nostdinc -O2 \
	$EXTRA_DEFS \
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
