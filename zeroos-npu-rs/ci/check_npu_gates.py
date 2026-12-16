#!/usr/bin/env python3
"""XR1710G Wave 2 Neon 5 Dual-Mode (NPUTX=0/1) CI Gate Checker.

Verifies all hard invariants on BOTH `nputx1` (default) and `nputx0` (-DEAGLE_NO_TX_PUSH)
RV32IMC ELF + `.bin` firmware artifacts:
  1. RV32A = 0 (amo*, lr.w, sc.w) across entire ELF
  2. .text.hot <= 8,192 B (and > 0) with S0 Eagle Wi-Fi hot-path shims placed in .text.hot
  3. div/rem = 0 in hot path [__text_hot_start, __text_hot_end) (plus __divsi3/__modsi3 calls)
  4. core::panicking / core::fmt = 0 in symbol table and disassembly
  5. __image_end <= 0x84040000 and __stack7 <= 0x84040000 (DP_Arena protection)
  6. __bss_end < 0x3E904000 and __bss_end + 0x1000 <= 0x3E907800 (Data SRAM protection)
  7. .data non-empty, 4-byte aligned, byte-identical to en7581_MT7996_npu_data.bin;
     en7581_MT7996_npu_rv32.bin non-empty, byte-identical to objcopy -j .text -j .rodata;
     NPU_BOOT_DATA header magic & build_mode match variant (0 vs 1)
  8. Dual-mode binary differentiation (nputx0 != nputx1, nputx0 .text < nputx1 .text)
  9. #![forbid(unsafe_code)] on npu-wifi-hooks + upstream zeroos-npu-rs crates & HAL TCB budget
"""

from __future__ import annotations

import hashlib
import pathlib
import re
import shutil
import struct
import subprocess
import sys
from dataclasses import dataclass

PKG_ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO_ROOT = PKG_ROOT.parent
UPSTREAM_WS = PKG_ROOT
DIST_DIR = PKG_ROOT / "dist"
AARCH64_GCC = REPO_ROOT / "staging_dir/toolchain-aarch64_cortex-a53_gcc-15.3.0_musl/bin/aarch64-openwrt-linux-musl-gcc"

LLVM_OBJDUMP_CANDIDATES = [
    pathlib.Path(p) for p in [shutil.which("llvm-objdump")] if p
] + [
    REPO_ROOT / "staging_dir/host/llvm-bpf/bin/llvm-objdump",
]

UPSTREAM_FORBID_UNSAFE = [
    "npu-hal-iface",
    "npu-abi-spec",
    "npu-sram",
    "npu-mbox-abi",
    "npu-ppe-bridge",
    "npu-qos-aqm",
    "npu-eagle-wifi",
    "npu-tunnel-acl",
    "npu-supervisor",
    "npu-runtime",
    "npu-plic-timer",
    "npu-mbox-sram",
    "npu-wifi-init",
    "npu-wifi-hooks",
]

RV32A_RE = re.compile(
    r"^\s*[0-9a-f]+:\s+[0-9a-f ]+\s+(amo\w+|lr\.[wd](?:\.\w+)*|sc\.[wd](?:\.\w+)*)\b",
    re.MULTILINE,
)
DIVREM_RE = re.compile(
    r"^\s*([0-9a-f]+):\s+[0-9a-f ]+\s+(divu?|remu?)\b",
    re.MULTILINE,
)
SOFT_DIVREM_CALL_RE = re.compile(
    r"^\s*([0-9a-f]+):.*\b__(?:u?div|u?mod)[sd]i3\b",
    re.MULTILINE,
)
PANIC_FMT_RE = re.compile(
    r"core::(?:panicking|fmt)|_ZN4core9panicking|_ZN4core3fmt|4core9panicking|4core3fmt"
)
SUB_SP_RE = re.compile(r"^\s*([0-9a-f]+):\s+[0-9a-f ]+\s+sub\s+sp,\s*sp,\s*\w+", re.MULTILINE)
ADDI_SP_NEG_RE = re.compile(
    r"^\s*([0-9a-f]+):\s+[0-9a-f ]+\s+(?:c\.)?addi(?:16sp)?\s+sp,\s*(?:sp,\s*)?-([0-9]+|0x[0-9a-fA-F]+)\b",
    re.MULTILINE,
)
MAX_FUNC_STACK_FRAME_BYTES = 2048
UNSAFE_TOKEN_RE = re.compile(r"\bunsafe\b")


@dataclass
class ModeReport:
    mode: str
    text_size: int
    text_hot_size: int
    rodata_size: int
    data_size: int
    bss_size: int
    dram_bss_size: int
    image_end: int
    stack7: int
    bss_end: int
    rv32_bin_size: int
    data_bin_size: int
    rv32_sha256: str
    data_sha256: str
    rv32a_count: int
    panic_fmt_count: int
    hot_divrem_count: int
    all_divrem_count: int


def run(cmd: list[str]) -> str:
    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        raise RuntimeError(
            f"Command failed ({proc.returncode}): {' '.join(cmd)}\n"
            f"STDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc.stdout


def find_rv32_objdump() -> pathlib.Path:
    for cand in LLVM_OBJDUMP_CANDIDATES:
        if not cand.exists():
            continue
        proc = subprocess.run([str(cand), "--version"], capture_output=True, text=True, check=False)
        if proc.returncode == 0 and "riscv32" in proc.stdout:
            return cand
    raise RuntimeError("No llvm-objdump with riscv32 target support found")


def find_objcopy() -> str:
    oc = shutil.which("llvm-objcopy") or shutil.which("rust-objcopy")
    if not oc:
        raise RuntimeError("No llvm-objcopy / rust-objcopy found")
    return oc


def strip_rust_comments_and_strings(src: str) -> str:
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        if src[i : i + 2] == "//":
            nl = src.find("\n", i)
            i = n if nl == -1 else nl
        elif src[i : i + 2] == "/*":
            end = src.find("*/", i + 2)
            i = n if end == -1 else end + 2
        elif src[i] == '"':
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
        else:
            out.append(src[i])
            i += 1
    return "".join(out)


def check_variant(mode: str, expected_build_mode: int) -> tuple[ModeReport | None, list[str]]:
    failures: list[str] = []
    vdir = DIST_DIR / mode
    elf = vdir / "npu-firmware.elf"
    rv32_bin = vdir / "en7581_MT7996_npu_rv32.bin"
    data_bin = vdir / "en7581_MT7996_npu_data.bin"

    for p in (elf, rv32_bin, data_bin):
        if not p.exists():
            failures.append(f"[{mode}] Missing artifact: {p}")
    if failures:
        return None, failures

    objdump = find_rv32_objdump()
    objcopy = find_objcopy()

    disasm = run([str(objdump), "-d", str(elf)])
    headers = run([str(objdump), "-h", str(elf)])
    syms = run([str(objdump), "-t", str(elf)])

    # Parse section sizes
    sec_sizes: dict[str, int] = {}
    for line in headers.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1].startswith("."):
            try:
                sec_sizes[parts[1]] = int(parts[2], 16)
            except ValueError:
                pass

    # Parse linker symbols
    sym_map: dict[str, int] = {}
    hot_syms_found: list[str] = []
    for line in syms.splitlines():
        m = re.match(
            r"^([0-9a-f]{8,16})\s+.*\s+(__image_end|__stack7|__bss_start|__bss_end|__data_start|__data_end|__sram_priv_end|__text_hot_start|__text_hot_end|__dram_bss_start|__dram_bss_end)$",
            line.strip(),
        )
        if m:
            sym_map[m.group(2)] = int(m.group(1), 16)
        for hot_name in ("poll_hart1_erxd", "poll_hart2_etxf", "poll_hart3_ec3l", "poll_hart4_erfl"):
            if hot_name in line:
                addr_m = re.match(r"^([0-9a-f]{8,16})\s+", line.strip())
                if addr_m:
                    hot_syms_found.append(f"{hot_name}@0x{int(addr_m.group(1), 16):08x}")

    # Gate 1: RV32A = 0
    rv32a_hits = RV32A_RE.findall(disasm)
    if rv32a_hits:
        failures.append(f"[{mode}] RV32A instructions found ({len(rv32a_hits)}): {rv32a_hits[:10]}")

    # Gate 2: .text.hot <= 8,192 B and > 0
    hot_start = sym_map.get("__text_hot_start")
    hot_end = sym_map.get("__text_hot_end")
    if hot_start is None or hot_end is None or hot_end <= hot_start:
        text_hot_size = 0
        failures.append(f"[{mode}] Missing or empty .text.hot symbols")
    else:
        text_hot_size = hot_end - hot_start
        if text_hot_size > 8192:
            failures.append(f"[{mode}] .text.hot size {text_hot_size} B > 8192 B")

    # Verify required S0 hot shims live inside [__text_hot_start, __text_hot_end)
    required_hot = ["poll_hart1_erxd", "poll_hart3_ec3l", "poll_hart4_erfl"]
    if mode == "nputx1":
        required_hot.append("poll_hart2_etxf")
    if hot_start is not None and hot_end is not None:
        for req_sym in required_hot:
            matched_in_hot = False
            for entry in hot_syms_found:
                name, addr_s = entry.split("@")
                addr = int(addr_s, 16)
                if name == req_sym and hot_start <= addr < hot_end:
                    matched_in_hot = True
                    break
            if not matched_in_hot:
                failures.append(f"[{mode}] Hot shim {req_sym} not inside [0x{hot_start:08x}, 0x{hot_end:08x})")

    # Gate 3: div/rem = 0 in hot path
    all_divrem = [(int(a, 16), op) for a, op in DIVREM_RE.findall(disasm)]
    soft_divrem = [int(a, 16) for a in SOFT_DIVREM_CALL_RE.findall(disasm)]
    hot_divrem: list[tuple[int, str]] = []
    if hot_start is not None and hot_end is not None:
        for a, op in all_divrem:
            if hot_start <= a < hot_end:
                hot_divrem.append((a, op))
        for a in soft_divrem:
            if hot_start <= a < hot_end:
                hot_divrem.append((a, "soft_divrem_call"))
    if hot_divrem:
        failures.append(
            f"[{mode}] div/rem found in .text.hot ({len(hot_divrem)}): "
            f"{[(hex(a), op) for a, op in hot_divrem[:8]]}"
        )

    # Gate 4: panic/fmt = 0 (legacy + Rust v0 mangling + demangled llvm-nm -C)
    nm_bin = shutil.which("llvm-nm")
    if not nm_bin:
        failures.append(f"[{mode}] llvm-nm not found in PATH (required for demangled panic/fmt gate)")
        demangled_syms = ""
    else:
        demangled_syms = run([nm_bin, "-C", str(elf)])
    panic_hits = (
        len(PANIC_FMT_RE.findall(syms))
        + len(PANIC_FMT_RE.findall(disasm))
        + len(PANIC_FMT_RE.findall(demangled_syms))
    )
    if panic_hits > 0:
        failures.append(f"[{mode}] Found {panic_hits} core::panicking/core::fmt references")

    # Gate 4b: Stack-frame safety gate (no dynamic `sub sp, sp, reg`; max single frame <= 2048 B)
    sub_sp_hits = SUB_SP_RE.findall(disasm)
    if sub_sp_hits:
        failures.append(
            f"[{mode}] Dynamic stack allocation `sub sp, sp, reg` found at: "
            f"{['0x' + a for a in sub_sp_hits[:8]]}"
        )
    max_frame = 0
    max_frame_addr = ""
    for addr_s, imm_s in ADDI_SP_NEG_RE.findall(disasm):
        val = int(imm_s, 16) if imm_s.startswith("0x") else int(imm_s, 10)
        if val > max_frame:
            max_frame = val
            max_frame_addr = addr_s
    if max_frame > MAX_FUNC_STACK_FRAME_BYTES:
        failures.append(
            f"[{mode}] Max stack frame {max_frame} B at 0x{max_frame_addr} exceeds "
            f"{MAX_FUNC_STACK_FRAME_BYTES} B limit (per-hart stack is 16,384 B)"
        )

    # Gate 5: DRAM & stack bounds
    image_end = sym_map.get("__image_end", 0)
    stack7 = sym_map.get("__stack7", 0)
    dram_bss_start = sym_map.get("__dram_bss_start", 0)
    dram_bss_end = sym_map.get("__dram_bss_end", 0)
    if image_end == 0 or image_end > 0x84040000:
        failures.append(f"[{mode}] __image_end=0x{image_end:08x} exceeds 0x84040000")
    if stack7 == 0 or stack7 > 0x84040000:
        failures.append(f"[{mode}] __stack7=0x{stack7:08x} exceeds 0x84040000")
    # Reject any overlap with host-writable FT_CMD_WIN [0x84140000, 0x84180000)
    # or any fixed ABI window [0x84040000, 0x841ACA00).
    if dram_bss_start < 0x84180000 and dram_bss_end > 0x84140000:
        failures.append(
            f"[{mode}] .dram_bss [0x{dram_bss_start:08x}, 0x{dram_bss_end:08x}) overlaps host-writable FT_CMD_WIN [0x84140000, 0x84180000)"
        )
    if dram_bss_start < 0x841ACA00 or dram_bss_start != 0x841B0000 or dram_bss_end > 0x84200000:
        failures.append(
            f"[{mode}] .dram_bss [0x{dram_bss_start:08x}, 0x{dram_bss_end:08x}) out of private DRAM tail [0x841B0000, 0x84200000]"
        )

    # Gate 6: Data SRAM bounds
    bss_end = sym_map.get("__bss_end", 0)
    if bss_end == 0 or bss_end >= 0x3E904000:
        failures.append(f"[{mode}] __bss_end=0x{bss_end:08x} overlaps operator scratch (>= 0x3E904000)")
    if bss_end + 0x1000 > 0x3E907800:
        failures.append(f"[{mode}] __bss_end + 0x1000 = 0x{bss_end + 0x1000:08x} > 0x3E907800")

    # Gate 7: .bin extraction fidelity + .data alignment & header validation
    tmp_dir = PKG_ROOT / ".tmp-cache" / f"gate_{mode}"
    tmp_dir.mkdir(parents=True, exist_ok=True)
    fresh_rv32 = tmp_dir / "rv32.bin"
    fresh_data = tmp_dir / "data.bin"
    run([objcopy, "-O", "binary", "-j", ".text", "-j", ".rodata", str(elf), str(fresh_rv32)])
    run([objcopy, "-O", "binary", "-j", ".data", str(elf), str(fresh_data)])

    rv32_bytes = rv32_bin.read_bytes()
    data_bytes = data_bin.read_bytes()

    if len(rv32_bytes) == 0:
        failures.append(f"[{mode}] en7581_MT7996_npu_rv32.bin is empty")
    if rv32_bytes != fresh_rv32.read_bytes():
        failures.append(f"[{mode}] en7581_MT7996_npu_rv32.bin is stale vs fresh llvm-objcopy")

    data_start = sym_map.get("__data_start", 0)
    data_end = sym_map.get("__data_end", 0)
    data_span = data_end - data_start if data_end >= data_start else 0

    if len(data_bytes) == 0:
        failures.append(f"[{mode}] en7581_MT7996_npu_data.bin is empty")
    if len(data_bytes) % 4 != 0:
        failures.append(f"[{mode}] en7581_MT7996_npu_data.bin size {len(data_bytes)} not 4-byte aligned")
    if len(data_bytes) != data_span:
        failures.append(
            f"[{mode}] en7581_MT7996_npu_data.bin size {len(data_bytes)} != .data span {data_span}"
        )
    if data_bytes != fresh_data.read_bytes():
        failures.append(f"[{mode}] en7581_MT7996_npu_data.bin is stale vs fresh llvm-objcopy")

    if len(data_bytes) >= 16:
        max_frame, fw_magic, build_mode, abi_ver = struct.unpack_from("<IIII", data_bytes, 0)
        if max_frame != 1500 or fw_magic != 0x5A4F5334 or abi_ver != 2:
            failures.append(
                f"[{mode}] Unexpected NPU_BOOT_DATA header: max_frame={max_frame}, "
                f"magic=0x{fw_magic:08x}, abi={abi_ver}"
            )
        if build_mode != expected_build_mode:
            failures.append(
                f"[{mode}] NPU_BOOT_DATA.build_mode={build_mode}, expected {expected_build_mode}"
            )

    report = ModeReport(
        mode=mode,
        text_size=sec_sizes.get(".text", 0),
        text_hot_size=text_hot_size,
        rodata_size=sec_sizes.get(".rodata", 0),
        data_size=sec_sizes.get(".data", 0),
        bss_size=sec_sizes.get(".bss", 0),
        dram_bss_size=sec_sizes.get(".dram_bss", 0),
        image_end=image_end,
        stack7=stack7,
        bss_end=bss_end,
        rv32_bin_size=len(rv32_bytes),
        data_bin_size=len(data_bytes),
        rv32_sha256=hashlib.sha256(rv32_bytes).hexdigest(),
        data_sha256=hashlib.sha256(data_bytes).hexdigest(),
        rv32a_count=len(rv32a_hits),
        panic_fmt_count=panic_hits,
        hot_divrem_count=len(hot_divrem),
        all_divrem_count=len(all_divrem) + len(soft_divrem),
    )
    print(
        f"[{mode.upper()}] RV32A={report.rv32a_count} | panic/fmt={report.panic_fmt_count} | "
        f"hot_div/rem={report.hot_divrem_count} (all={report.all_divrem_count}) | "
        f".text.hot={report.text_hot_size} B (<=8192) | "
        f"__image_end=0x{report.image_end:08x} | __stack7=0x{report.stack7:08x} | "
        f"__bss_end=0x{report.bss_end:08x} | rv32.bin={report.rv32_bin_size} B | "
        f"data.bin={report.data_bin_size} B"
    )
    return report, failures


def check_tcb_and_safety() -> list[str]:
    failures: list[str] = []

    # Check our new npu-wifi-hooks crate
    hooks_lib = PKG_ROOT / "crates" / "npu-wifi-hooks" / "src" / "lib.rs"
    if not hooks_lib.exists() or "#![forbid(unsafe_code)]" not in hooks_lib.read_text(encoding="utf-8"):
        failures.append("npu-wifi-hooks missing #![forbid(unsafe_code)]")

    # Check upstream forbid(unsafe_code) crates
    checked = 0
    for crate in UPSTREAM_FORBID_UNSAFE:
        lib_rs = UPSTREAM_WS / "crates" / crate / "src" / "lib.rs"
        if lib_rs.exists() and "#![forbid(unsafe_code)]" in lib_rs.read_text(encoding="utf-8"):
            checked += 1
        else:
            failures.append(f"Upstream crate {crate} missing #![forbid(unsafe_code)]")
    print(f"[GATE SAFETY] #![forbid(unsafe_code)] verified on {checked}/{len(UPSTREAM_FORBID_UNSAFE)} crates")

    # Check upstream an7581-npu-hal TCB budget
    hal_dir = UPSTREAM_WS / "crates" / "an7581-npu-hal" / "src"
    total_lines = 0
    unsafe_count = 0
    for rs in sorted(hal_dir.rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        total_lines += len(text.splitlines())
        unsafe_count += len(UNSAFE_TOKEN_RE.findall(strip_rust_comments_and_strings(text)))
    print(f"[GATE TCB] an7581-npu-hal: LOC={total_lines} (<=650), unsafe={unsafe_count} (<=55)")
    if total_lines > 650:
        failures.append(f"an7581-npu-hal LOC {total_lines} > 650")
    if unsafe_count > 55:
        failures.append(f"an7581-npu-hal unsafe {unsafe_count} > 55")

    return failures


def print_size_table(r1: ModeReport, r0: ModeReport) -> None:
    print("\n=== Dual-Mode Exact Byte-Size Table (nputx1 vs nputx0) ===")
    print(f"{'Metric':<28} {'nputx1 (Full TX+RX)':>22} {'nputx0 (No TX Push)':>22} {'Budget / Gate':>22}")
    print("-" * 98)
    rows = [
        (".text (B)", f"{r1.text_size:,}", f"{r0.text_size:,}", "DRAM"),
        (".text.hot (B)", f"{r1.text_hot_size:,}", f"{r0.text_hot_size:,}", "<= 8,192 B"),
        (".rodata (B)", f"{r1.rodata_size:,}", f"{r0.rodata_size:,}", "DRAM"),
        (".data (B)", f"{r1.data_size:,}", f"{r0.data_size:,}", "> 0 & % 4 == 0"),
        (".bss (B)", f"{r1.bss_size:,}", f"{r0.bss_size:,}", "SRAM"),
        (".dram_bss (B)", f"{r1.dram_bss_size:,}", f"{r0.dram_bss_size:,}", "<= 327,680 B"),
        ("__image_end", f"0x{r1.image_end:08x}", f"0x{r0.image_end:08x}", "<= 0x84040000"),
        ("__stack7", f"0x{r1.stack7:08x}", f"0x{r0.stack7:08x}", "<= 0x84040000"),
        ("__bss_end", f"0x{r1.bss_end:08x}", f"0x{r0.bss_end:08x}", "+0x1000 <= 0x3E907800"),
        ("npu_rv32.bin (B)", f"{r1.rv32_bin_size:,}", f"{r0.rv32_bin_size:,}", "objcopy .text+.rodata"),
        ("npu_data.bin (B)", f"{r1.data_bin_size:,}", f"{r0.data_bin_size:,}", "objcopy .data"),
        ("RV32A insns", str(r1.rv32a_count), str(r0.rv32a_count), "== 0"),
        ("panic/fmt refs", str(r1.panic_fmt_count), str(r0.panic_fmt_count), "== 0"),
        ("hot div/rem insns", str(r1.hot_divrem_count), str(r0.hot_divrem_count), "== 0"),
    ]
    for label, v1, v0, gate in rows:
        print(f"{label:<28} {v1:>22} {v0:>22} {gate:>22}")
    print("\n=== SHA256 Manifest ===")
    print(f"  nputx1 en7581_MT7996_npu_rv32.bin : {r1.rv32_sha256}")
    print(f"  nputx1 en7581_MT7996_npu_data.bin : {r1.data_sha256}")
    print(f"  nputx0 en7581_MT7996_npu_rv32.bin : {r0.rv32_sha256}")
    print(f"  nputx0 en7581_MT7996_npu_data.bin : {r0.data_sha256}")


def main() -> int:
    failures: list[str] = []
    r1, f1 = check_variant("nputx1", expected_build_mode=1)
    r0, f0 = check_variant("nputx0", expected_build_mode=0)
    failures.extend(f1)
    failures.extend(f0)

    if r1 and r0:
        if r1.rv32_sha256 == r0.rv32_sha256:
            failures.append("nputx0 and nputx1 npu_rv32.bin are identical (feature flag had no effect)")
        if r1.data_sha256 == r0.data_sha256:
            failures.append("nputx0 and nputx1 npu_data.bin are identical (build_mode header unchanged)")
        if r0.text_size >= r1.text_size:
            failures.append(
                f"Expected nputx0 .text ({r0.text_size} B) < nputx1 .text ({r1.text_size} B)"
            )
        print_size_table(r1, r0)

    failures.extend(check_tcb_and_safety())

    gen_h = UPSTREAM_WS / "generated" / "airoha_npu_abi_gen.h"
    crosscheck_c = UPSTREAM_WS / "ci" / "verify_c11_abi_crosscheck.c"
    if not gen_h.exists() or not crosscheck_c.exists():
        failures.append("Missing generated/airoha_npu_abi_gen.h or ci/verify_c11_abi_crosscheck.c")
    else:
        tmp_dir = UPSTREAM_WS / ".tmp-cache"
        tmp_dir.mkdir(parents=True, exist_ok=True)
        fresh_h = tmp_dir / "airoha_npu_abi_gen_fresh.h"
        run(["cargo", "run", "--manifest-path", str(UPSTREAM_WS / "Cargo.toml"), "-q", "-p", "abi-codegen", "-j2", "--", str(fresh_h)])
        if fresh_h.read_bytes() != gen_h.read_bytes():
            failures.append(f"Stale generated header: {gen_h}")
        else:
            run([str(AARCH64_GCC), "-std=c11", "-Wall", "-Wextra", "-Werror", "-fsyntax-only", "-x", "c", str(gen_h)])
            run([
                str(AARCH64_GCC), "-std=c11", "-Wall", "-Wextra", "-Werror", "-fsyntax-only",
                f"-I{REPO_ROOT / '.npu-moonshot-tmp/ClankerNPU'}",
                f"-I{UPSTREAM_WS / 'ci/kcompat'}",
                f"-I{REPO_ROOT / 'build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4/include'}",
                str(crosscheck_c),
            ])
            print("[GATE C11] abi-codegen freshness + C11 ClankerNPU + live Linux airoha_offload.h cross-check PASS")

    if failures:
        print("\n[FAIL] Wave 2 Neon 5 CI gates failed:")
        for f in failures:
            print(f"  - {f}")
        return 1

    print("\n[PASS] All Wave 2 Neon 5 dual-mode (nputx0 & nputx1) CI gates passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
