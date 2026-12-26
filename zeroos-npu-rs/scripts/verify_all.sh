#!/usr/bin/env bash
# Unified Wave 6 verification entrypoint for zeroos-npu-rs.
# Runs the full host test matrix (including non-default feature flags,
# npu-firmware dual-mode tests, standalone e2e-wire-tests, gate unit tests,
# and strict RV32IMC ELF/binary gate auditing).
#
# Usage:
#   bash scripts/verify_all.sh [extra args forwarded to check_npu_gates.py]
#   NPU_GATE_EXTRA_ARGS="--verify-openwrt-sync" bash scripts/verify_all.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

JOBS="${CARGO_BUILD_JOBS:-2}"
EXTRA_GATE_ARGS=()
if [[ -n "${NPU_GATE_EXTRA_ARGS:-}" ]]; then
    # shellcheck disable=SC2206
    EXTRA_GATE_ARGS+=(${NPU_GATE_EXTRA_ARGS})
fi
if [[ $# -gt 0 ]]; then
    EXTRA_GATE_ARGS+=("$@")
fi

echo "=== [1/7] Workspace host unit & simulation tests ==="
cargo test --workspace -j"$JOBS"

echo "=== [2/7] npu-firmware host tests (nputx1 & nputx0) ==="
cargo test -p npu-firmware -j"$JOBS"
cargo test -p npu-firmware --no-default-features --features nputx0 -j"$JOBS"

echo "=== [3/7] npu-wifi-hooks nputx0 feature tests ==="
cargo test -p npu-wifi-hooks --no-default-features --features nputx0 -j"$JOBS"

echo "=== [4/7] npu-mbox-sram rv32-verify feature tests ==="
cargo test -p npu-mbox-sram --features rv32-verify -j"$JOBS"

echo "=== [5/7] Standalone ci/e2e-wire-tests ==="
if [[ -f "$ROOT/../package/kernel/airoha-npu-ctl-rust/src/ctl_core.rs" ]]; then
    cargo test --manifest-path ci/e2e-wire-tests/Cargo.toml -j"$JOBS"
elif [[ "${VERIFY_ALLOW_OUT_OF_TREE_SKIP:-0}" == "1" ]]; then
    echo "[WARN] Skipping ci/e2e-wire-tests (out-of-tree isolated checkout without ../package/)"
else
    cargo test --manifest-path ci/e2e-wire-tests/Cargo.toml -j"$JOBS"
fi

echo "=== [6/7] CI gate unit tests (test_check_npu_gates.py) ==="
python3 -m unittest -v ci/test_check_npu_gates.py

echo "=== [7/7] Strict ELF & binary gate audit (check_npu_gates.py --strict-wave3-hot --strict-wave9-m4) ==="
python3 ci/check_npu_gates.py --strict-wave3-hot --strict-wave9-m4 "${EXTRA_GATE_ARGS[@]}"

echo "=== ALL 7 VERIFICATION STAGES PASSED ==="
