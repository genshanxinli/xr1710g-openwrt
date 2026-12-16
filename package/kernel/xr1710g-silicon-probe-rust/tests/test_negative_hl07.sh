#!/usr/bin/env bash
# K1-G5: Compile-time negative tests for xr1710g_silicon_probe_rust.rs
# Verifies that HL-07 deny-list overlap, out-of-window offset, and unaligned
# register offset are all rejected at compile time by const assertions.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PKG_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
TOPDIR="${TOPDIR:-$(cd "${PKG_DIR}/../../.." && pwd)}"

LINUX_DIR="${LINUX_DIR:-$(ls -d "${TOPDIR}"/build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4* 2>/dev/null | head -n 1)}"
TOOLCHAIN_BIN="$(ls -d "${TOPDIR}"/staging_dir/toolchain-aarch64_cortex-a53_gcc-*_musl/bin 2>/dev/null | head -n 1)"
STAGING_HOST="${TOPDIR}/staging_dir/host"

if [ -z "${LINUX_DIR}" ] || [ ! -d "${LINUX_DIR}" ]; then
    echo "ERROR: LINUX_DIR not found under ${TOPDIR}/build_dir" >&2
    exit 2
fi
if [ -z "${TOOLCHAIN_BIN}" ] || [ ! -d "${TOOLCHAIN_BIN}" ]; then
    echo "ERROR: aarch64 toolchain bin not found under ${TOPDIR}/staging_dir" >&2
    exit 2
fi

SRC_RS="${PKG_DIR}/src/xr1710g_silicon_probe_rust.rs"
SRC_KBUILD="${PKG_DIR}/src/Kbuild"

TMPBASE="$(mktemp -d "${TMPDIR:-/tmp}/xr1710g_probe_neg.XXXXXX")"
trap 'rm -rf "${TMPBASE}"' EXIT

export PATH="${TOOLCHAIN_BIN}:${STAGING_HOST}/bin:${PATH}"

run_negative_case() {
    local case_name="$1"
    local sed_expr="$2"
    local expected_assert="$3"
    local case_dir="${TMPBASE}/${case_name}"
    local log_file="${case_dir}/build.log"

    mkdir -p "${case_dir}"
    cp "${SRC_KBUILD}" "${case_dir}/Kbuild"
    sed -E "${sed_expr}" "${SRC_RS}" > "${case_dir}/xr1710g_silicon_probe_rust.rs"

    if cmp -s "${SRC_RS}" "${case_dir}/xr1710g_silicon_probe_rust.rs"; then
        echo "FAIL [${case_name}]: mutation sed expression did not modify source!" >&2
        exit 1
    fi

    echo "=== K1-G5 Negative Case: ${case_name} ==="
    set +e
    make -C "${LINUX_DIR}" \
        M="${case_dir}" \
        ARCH=arm64 \
        CROSS_COMPILE=aarch64-openwrt-linux-musl- \
        RUSTC="${STAGING_HOST}/bin/rustc" \
        BINDGEN="${STAGING_HOST}/bin/bindgen" \
        RUST_LIB_SRC="${STAGING_HOST}/lib/rustlib/src/rust/library" \
        LIBCLANG_PATH="${STAGING_HOST}/llvm-bpf/lib" \
        modules > "${log_file}" 2>&1
    local rc=$?
    set -e

    if [ "${rc}" -eq 0 ]; then
        echo "FAIL [${case_name}]: build unexpectedly succeeded (exit 0)!" >&2
        cat "${log_file}" >&2
        exit 1
    fi

    if ! grep -qE "evaluation.*panicked|assertion failed|E0080" "${log_file}"; then
        echo "FAIL [${case_name}]: build failed (exit ${rc}), but NOT due to const assertion!" >&2
        cat "${log_file}" >&2
        exit 1
    fi

    if ! grep -qF "${expected_assert}" "${log_file}"; then
        echo "FAIL [${case_name}]: expected assertion text '${expected_assert}' not found in error output!" >&2
        cat "${log_file}" >&2
        exit 1
    fi

    echo "PASS [${case_name}]: rejected at compile time (exit ${rc})"
    grep -nE "error\[E0080\]|assertion failed|${expected_assert}" "${log_file}" | head -n 6
}

# Case 1: HL-07 PCIe0/1/2 MAC/CSR denied range (0x1fc00000)
run_negative_case \
    "hl07_pcie_denied_0x1fc00000" \
    's/base: 0x1fbf_a000,/base: 0x1fc0_0000,/' \
    'assertion failed: !block_denied(b.base, b.window)'

# Case 2: Out-of-window register offset (0x200 in 0x200 window -> 0x200 + 4 > 0x200)
run_negative_case \
    "offset_out_of_window_0x200" \
    's/ProbeReg \{ name: "soe_window1", offset: 0x100 \}/ProbeReg { name: "soe_window1", offset: 0x200 }/' \
    'assertion failed: (b.regs[j].offset as u64) + 4 <= b.window as u64'

# Case 3: Non-4-byte-aligned register offset (0x002)
run_negative_case \
    "offset_unaligned_0x002" \
    's/ProbeReg \{ name: "soe_status", offset: 0x004 \}/ProbeReg { name: "soe_status", offset: 0x002 }/' \
    'assertion failed: b.regs[j].offset % 4 == 0'

echo "=== ALL 3 K1-G5 COMPILE-TIME NEGATIVE TESTS PASSED ==="
