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

import argparse
import hashlib
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from collections import deque
from dataclasses import dataclass, field


def resolve_repo_root(pkg_root: pathlib.Path) -> pathlib.Path:
    """Locate the main xr1710g-npu-moonshot repo root (works in both main repo and work-parallel/*/ws)."""
    env_override = os.environ.get("ZEROOS_REPO_ROOT")
    if env_override:
        p = pathlib.Path(env_override).resolve()
        if p.exists():
            return p
    for cand in [pkg_root.parent, *pkg_root.parents]:
        if (cand / "staging_dir").is_dir() and (cand / ".npu-moonshot-tmp").is_dir():
            return cand
    return pkg_root.parent


PKG_ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO_ROOT = resolve_repo_root(PKG_ROOT)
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
    r"^\s*([0-9a-f]+):.*\b__(?:u?divmod[sdt]i4|u?(?:div|mod)[sdt]i3)\b",
    re.MULTILINE,
)
SOFT_DIVREM_SYM_RE = re.compile(r"\b__(?:u?divmod[sdt]i4|u?(?:div|mod)[sdt]i3)\b")
CG_FLOW_INSN_RE = re.compile(
    r"^(?:c\.)?(?:jalr?|jr?|call|tail|b(?:eq|ne|lt|ge|ltu|geu|eqz|nez))\b"
)
CG_INDIRECT_INSN_RE = re.compile(r"^(?:c\.)?(?:jalr|jr)\b")
CG_RET_INSN_RE = re.compile(r"^(?:ret\b|(?:c\.)?jr\s+ra\b|jalr\s+(?:zero,\s*)?0?\(ra\))")
CG_OUTLINED_RET_RE = re.compile(r"^(?:c\.)?jr\s+t0\b")
CG_TARGET_OFFSET_RE = re.compile(r"[+-]0x[0-9a-fA-F]+$")
PANIC_FMT_RE = re.compile(
    r"core::(?:panicking|fmt)|_ZN4core9panicking|_ZN4core3fmt|4core9panicking|4core3fmt"
)
SUB_SP_RE = re.compile(r"^\s*([0-9a-f]+):\s+[0-9a-f ]+\s+sub\s+sp,\s*sp,\s*\w+", re.MULTILINE)
DYN_SP_INSN_RE = re.compile(
    r"^("
    r"sub\s+sp,\s*sp,\s*\w+"
    r"|(?:c\.)?add\s+sp,\s*(?:sp,\s*)?\w+"
    r"|(?:c\.)?mv\s+sp,\s*\w+"
    r"|(?:c\.)?l[whb]u?(?:sp)?\s+sp\b[^#\n]*"
    r"|csrr[wsc]\s+sp\b[^#\n]*"
    r"|(?:auipc|lui)\s+sp\b[^#\n]*"
    r"|(?:c\.)?jalr?\s+sp\b[^#\n]*"
    r"|addi\s+sp,\s*(?!sp\b)\w+,\s*[^#\n]+"
    r"|(?:c\.)?andi\s+sp,\s*(?:sp,\s*)?[^#\n]+"
    r")"
)
DYN_SP_ALLOWLIST: dict[str, set[str]] = {
    # crt0_boot.S: la sp, __stack0 (auipc+addi) + add sp, sp, (mhartid << 14)
    "_start": {"auipc", "add", "c.add"},
    # op_entry.S: sandbox stack pivot & saved sp restore
    "op_enter": {"mv", "c.mv", "lw", "c.lw", "c.lwsp"},
    "op_abort_leave": {"lw", "c.lw", "c.lwsp"},
    # op_entry.S: mscratch trap stack swap & saved sp restore
    "op_trap_vector": {"csrrw", "lw", "c.lw", "c.lwsp"},
}
HI_SP_INSN_RE = re.compile(r"^(?:auipc|lui)\s+sp\b")
HOT_TRAP_INSN_RE = re.compile(r"^((?:c\.)?ebreak|unimp)\b")
SYM_VISIBILITY_PREFIX_RE = re.compile(r"^(?:\.(?:hidden|protected|internal|local|weak|global)\s+)+")
ADDI_SP_NEG_RE = re.compile(
    r"^\s*([0-9a-f]+):\s+[0-9a-f ]+\s+(?:c\.)?addi(?:16sp)?\s+sp,\s*(?:sp,\s*)?-([0-9]+|0x[0-9a-fA-F]+)\b",
    re.MULTILINE,
)
DP_ARENA_BASE = 0x84040000
DP_ARENA_MIN_HEADROOM_BYTES = 16384
PER_HART_STACK_BYTES = 16384
TRAP_FRAME_BYTES = 128
MAX_FUNC_STACK_FRAME_BYTES = 2048
MAX_HOT_STACK_FRAME_BYTES = 256
WARN_HOT_STACK_FRAME_BYTES = 128
TEXT_HOT_HARD_LIMIT_BYTES = 8192
TEXT_HOT_WAVE3_TARGET_BYTES = 6144
TEXT_HOT_CG_WAVE5_TARGET_BYTES = 6144
HAL_ASM_MICROKERNEL_MAX_LOC = 148
FW_UNSAFE_MAX = 70
FW_ASM_MAX_LOC = 360
UNSAFE_TOKEN_RE = re.compile(r"\bunsafe\b")
SP_MEM_OP_RE = re.compile(r"\b(?:c\.)?(?:sw|lw)(?:sp)?\b.*\(sp\)|\bc\.(?:sw|lw)sp\b")
ASM_MACRO_RE = re.compile(r"\b(?:core::arch::|std::arch::)?(?:global_)?asm!\s*\(")

# Wave 9 M4 strict per-hart 8 KiB private L1 I-Cache & anti-cheat constants
WAVE9_PER_HART_HARD_CAP_BYTES = 8192
WAVE9_PER_HART_SPAN_CAP_BYTES = 8192
WAVE9_PER_HART_BUDGETS: dict[str, int] = {
    "H1": 6144,
    "H2": 6144,
    "H5": 6144,
    "H3_hot": 4096,
    "H4_hot": 2560,
}
WAVE9_HART_ROOTS: dict[str, str] = {
    "H1": "poll_hart1_erxd",
    "H2": "poll_hart2_etxf",
    "H5": "poll_hart5_etxf",
    "H3_hot": "poll_hart3_ec3l",
    "H4_hot": "poll_hart4_erfl",
}
WAVE9_COLD_SUBGRAPH_ROOTS: set[str] = {
    "cold_hart3_host_queues",
    "cold_hart4_pg_rings",
}
# Verified rare/cold/error-recovery subgraphs pruned ONLY from per-hart hot L1 I-Cache
# working-set size/span calculation (still scanned in full for OUTLINED_FUNCTION_*,
# <memset>, and unresolved indirect jumps so zero safety/codegen checks are relaxed).
# Every entry is matched on an explicit identifier boundary (`(?:^|::)token(?:$|<|::<)`)
# with an audited rationale; broad wildcards such as `"_slow"` are forbidden.
WAVE9_PER_HART_COLD_PRUNE_TABLE: tuple[tuple[str, str], ...] = (
    ("cold_hart3_host_queues", "Hart 3 cold host-queue subgraph"),
    ("cold_hart4_pg_rings", "Hart 4 cold PG-ring subgraph"),
    ("drain_emergency_tokens", "Hart 3 cold 3-pool-full emergency token drain"),
    ("h3_push_central_overflow_slow", "Hart 3 cold 3-pool-full overflow refill and park"),
    ("emlsr_on_tx_done_cached_slow", "Hart 3 cold EMLSR TX-done update"),
    ("abort_mseg_chain", "Hart 1 cold multi-segment abort path"),
    ("push_mseg_chain", "Hart 1 cold multi-segment push path"),
    ("free_msdu_page_chain", "Hart 1 cold MSDU page chain free path"),
    ("v3_rxd_mseg_slow", "Hart 1 cold RRO v3 multi-segment RXD path"),
    ("rro_elem_sig_retry_slow", "Hart 1 cold RRO signature retry path"),
    ("rro_elem_abort_budget_slow", "Hart 1 cold RRO budget abort path"),
    ("rro_elem_abort_page_slow", "Hart 1 cold RRO page abort path"),
    ("emlsr_inc_sent_slot_slow", "Hart 2/5 cold EMLSR sent-slot update"),
    ("emlsr_route_slot_no_reroute_slow", "Hart 2/5 cold EMLSR route fallback"),
    ("emlsr_route_slot_slow", "Hart 2/5 cold EMLSR reroute fallback"),
    ("drain_host_staged_band", "Hart 2/5 per-batch host-staged drain (reported separately)"),
    ("tx_ring_push_host_txd_ch", "Hart 2/5 per-batch host TXD push (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("remark_dscp_from_wdma_qos", "Hart 2/5 off-by-default DSCP remarking (MIB30 bit3=0 default; hard-gated in full_reach <= 8,192 B)"),
    ("tdma_probe_or_recheck_w1", "Hart 2/5 W1 probe/recheck cold path (non-steady-state; hard-gated in full_reach <= 8,192 B)"),
    ("check_enqueue_codel_slow", "Hart 2/5 CoDel AQM slow path (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("check_enqueue_ecn_slow", "Hart 2/5 ECN AQM slow path (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("parse_ip_and_ecn", "Hart 2/5 IP/ECN header parser (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("try_mark_ce_at", "Hart 2/5 ECN CE marking (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("classify_ecn_loc", "Hart 2/5 ECN locator (hard-gated in per_batch_bytes <= 6,144 B)"),
    ("dma_copy", "Cold DmaRingOps::dma_copy helper (hard-gated in per_batch_bytes <= 6,144 B)"),
)
WAVE9_PER_HART_COLD_PRUNE_SUBSTRS: tuple[str, ...] = tuple(
    tok for tok, _ in WAVE9_PER_HART_COLD_PRUNE_TABLE
)
WAVE9_NO_HW_MUTEX_HART_ROOTS: tuple[str, ...] = (
    "run_hart0",
    "run_hart6_governance",
    "run_hart7_tr471",
)
HW_MUTEX_SYMBOL_RE = re.compile(r"(?:hw_mutex|HwMutexOps|HwMutexGuard)", re.IGNORECASE)
WAVE9_OUTER_LOOP_PREFIXES: tuple[str, ...] = (
    "run_hart1_erxd",
    "run_hart2_etxf",
    "run_hart3_ec3l",
    "run_hart4_erfl",
    "run_hart5_etxf1",
)
# Explicit allowlist for direct callees of outer datapath loops (`run_hart1..5`).
# Any unlisted direct callee triggers outer-loop anti-escape failure.
# Matching rule: helper/utility tokens are matched EXACTLY on an identifier
# boundary (`(?:^|::)token(?:$|::|<)`) so `beat_stealth`,
# `delay_cycles_stealth`, `poll_hart1_erxd_helper` etc. are rejected. Only the
# real hot root tokens (`poll_hart*` / `cold_hart*`) may additionally carry the
# explicit compiler-generated `_disjoint` suffix (e.g.
# `<...>::poll_hart1_erxd_disjoint::<...>`).
WAVE9_OUTER_LOOP_CALLEE_ALLOWLIST: tuple[str, ...] = (
    "poll_hart1_erxd",
    "poll_hart2_etxf",
    "poll_hart3_ec3l",
    "poll_hart4_erfl",
    "poll_hart5_etxf",
    "cold_hart3_host_queues",
    "cold_hart4_pg_rings",
    "delay_cycles",
    "idle_backoff_step",
    "record_local_beat",
    "set_hart_wifi_busy",
    "wifi_is_active",
    "wifi_active_epoch",
    "wait_ctrl_ready",
    "read_mcycle",
    "fence_rw",
    "try_init_hostadpt",
    "beat",
    "add_counter",
    "set_counter",
    "inc_counter",
    "sram_hot",
)
# Type-like allowlist entries are intentionally empty so `NdbgWindow::definitely_hidden`
# cannot bypass outer-loop anti-escape; legitimate NdbgWindow calls match exact leaf
# methods (`beat`, `add_counter`, `set_counter`, `inc_counter`) above.
WAVE9_OUTER_LOOP_TYPE_TOKENS: frozenset[str] = frozenset()
# Every entry MUST specify non-empty `symbol`, `source_file`, `line` (>0), and `reason`.
WAVE9_INDIRECT_JUMP_ALLOWLIST: list[dict[str, object]] = []

SRAM_HOT_MIN_START = 0x3E9000E0
SRAM_HOT_MAX_END = 0x3E903800
SRAM_HOT_MAX_SIZE = 12288
SRAM_HOT_ALIGN = 64
DRAM_UNCACHED_DELTA = 0x40000000
AOT_EXEC_PRIV_CACHED_START = 0x841D0000
AOT_EXEC_PRIV_CACHED_END = 0x841F0000
AOT_EXEC_PRIV_UNCACHED_START = AOT_EXEC_PRIV_CACHED_START - DRAM_UNCACHED_DELTA
AOT_EXEC_PRIV_UNCACHED_END = AOT_EXEC_PRIV_CACHED_END - DRAM_UNCACHED_DELTA

OUTLINED_FUNC_RE = re.compile(r"(?:^|::|\.)OUTLINED_FUNCTION_\d+\b")
MEMSET_FUNC_RE = re.compile(r"(?:^|::)(?:__aeabi_)?memset(?:$|<)")
LUI_INSN_RE = re.compile(r"^lui\s+([a-z][a-z0-9]*),\s*(0x[0-9a-fA-F]+|[0-9]+)\b")
ADDI_IMM_RE = re.compile(
    r"^addi\s+([a-z][a-z0-9]*),\s*([a-z][a-z0-9]*),\s*(-?(?:0x[0-9a-fA-F]+|[0-9]+))\b"
)
MEM_OFF_RE = re.compile(
    r"^(?:l[bhw]u?|s[bhw])\s+[a-z][a-z0-9]*,\s*(-?(?:0x[0-9a-fA-F]+|[0-9]+))\(([a-z][a-z0-9]*)\)"
)
REG_WRITE_RE = re.compile(
    r"^(?:c\.)?(?:mv|li|lui|auipc|add\w*|sub\w*|and\w*|or\w*|xor\w*|sll\w*|srl\w*|sra\w*|slt\w*|l[bhw]u?|mul\w*|csrr\w*)\s+([a-z][a-z0-9]*)\b"
)


@dataclass
class HotFuncAudit:
    name: str
    addr: int
    size_bytes: int
    insns: int
    stack_frame_bytes: int
    sp_mem_ops: int
    in_text_hot: bool = True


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
    hot_hw_divrem_count: int = 0
    hot_soft_divrem_count: int = 0
    all_hw_divrem_count: int = 0
    all_soft_divrem_count: int = 0
    dp_arena_headroom: int = 0
    max_global_stack_frame: int = 0
    max_callgraph_stack_depth: int = 0
    max_hot_stack_frame: int = 0
    max_hot_cg_stack_frame: int = 0
    hot_cg_funcs_visited: int = 0
    hot_cg_total_bytes: int = 0
    hot_cg_outside_hot_bytes: int = 0
    hot_cg_divrem_count: int = 0
    hot_funcs: list[HotFuncAudit] = field(default_factory=list)
    wave9_per_hart: dict[str, dict[str, int]] = field(default_factory=dict)
    wave9_union_bytes: int = 0
    wave9_union_funcs: int = 0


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
    """Strip Rust line comments, nested block comments, raw strings (r#*"..."#*),
    normal/byte/c strings, and char literals so static token scans cannot be bypassed."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Line comment
        if src[i : i + 2] == "//":
            nl = src.find("\n", i)
            i = n if nl == -1 else nl
            continue
        # Nested block comment: /* ... /* ... */ ... */
        if src[i : i + 2] == "/*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif src[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            out.append(" ")
            continue
        # Raw string literal: r"...", r#"..."#, br"...", br#"..."#, cr"...", cr#"..."#
        raw_start: int | None = None
        if ch == "r" and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            raw_start = i + 1
        elif (
            src[i : i + 2] in ("br", "cr")
            and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_"))
        ):
            raw_start = i + 2
        if raw_start is not None:
            j = raw_start
            while j < n and src[j] == "#":
                j += 1
            if j < n and src[j] == '"':
                hashes = j - raw_start
                closer = '"' + ("#" * hashes)
                end = src.find(closer, j + 1)
                i = n if end == -1 else end + len(closer)
                out.append(" ")
                continue
        # Normal string literal
        if ch == '"':
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            out.append(" ")
            continue
        # Char literal ('x', '\'', '\"', '\xNN', '\u{...}') without eating Rust lifetimes ('a, 'static)
        if ch == "'" and i + 2 < n:
            if src[i + 1] == "\\":
                j = i + 2
                if j < n:
                    j += 1
                while j < n and src[j] != "'" and src[j] != "\n" and j - i <= 12:
                    j += 1
                if j < n and src[j] == "'":
                    i = j + 1
                    out.append(" ")
                    continue
            elif src[i + 1] != "'" and src[i + 1] != "\n" and src[i + 2] == "'":
                i += 3
                out.append(" ")
                continue
        out.append(ch)
        i += 1
    return "".join(out)


def count_asm_string_lines(raw_text: str) -> int:
    """Count non-empty, non-comment assembly lines inside asm!/global_asm! blocks."""
    total = 0
    pos = 0
    n = len(raw_text)
    while True:
        m = ASM_MACRO_RE.search(raw_text, pos)
        if not m:
            break
        idx = m.end()
        depth = 1
        in_str = False
        esc = False
        block_chars: list[str] = []
        while idx < n and depth > 0:
            ch = raw_text[idx]
            if in_str:
                block_chars.append(ch)
                if esc:
                    esc = False
                elif ch == "\\":
                    esc = True
                elif ch == '"':
                    in_str = False
            else:
                if ch == '"':
                    in_str = True
                    block_chars.append(ch)
                elif ch == "(":
                    depth += 1
                    block_chars.append(ch)
                elif ch == ")":
                    depth -= 1
                    if depth > 0:
                        block_chars.append(ch)
                else:
                    block_chars.append(ch)
            idx += 1
        block = "".join(block_chars)
        for lit_m in re.finditer(r'"((?:[^"\\]|\\.)*)"', block):
            lit = lit_m.group(1)
            for subline in lit.replace("\\n", "\n").splitlines():
                stripped = subline.strip()
                if not stripped or stripped.startswith("#") or stripped.startswith("//") or stripped.startswith("/*"):
                    continue
                for stmt in stripped.split(";"):
                    s = stmt.strip()
                    if s and not s.startswith("#") and not s.startswith("//"):
                        total += 1
        pos = idx
    return total


def count_s_file_loc(path: pathlib.Path) -> int:
    """Count non-empty, non-comment lines in a .S/.s assembly file."""
    count = 0
    in_block_comment = False
    for line in path.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if in_block_comment:
            if "*/" in s:
                s = s.split("*/", 1)[1].strip()
                in_block_comment = False
            else:
                continue
        if "/*" in s:
            before, after = s.split("/*", 1)
            if "*/" in after:
                s = (before + " " + after.split("*/", 1)[1]).strip()
            else:
                s = before.strip()
                in_block_comment = True
        for prefix in ("//", "#", ";"):
            if prefix in s:
                s = s.split(prefix, 1)[0].strip()
        if s:
            count += 1
    return count


def audit_global_stack_frames(
    disasm: str,
) -> tuple[int, str, str, list[str]]:
    """Audit all functions for dynamic SP adjustments (`sub`/`add`/`mv`/`lw`/`csrrw`/`addi sp, reg`/`andi sp`)
    and per-function accumulated negative `addi sp, sp, -X` prologue frames.

    Boot/sandbox assembly symbols (`DYN_SP_ALLOWLIST`) are explicitly allowlisted for their
    known SP setup/restore instructions. `auipc sp` / `lui sp` immediately followed by
    `addi sp, sp, imm` (e.g. `la sp, __stack0` in `_start`) is excluded from stack frame totals.
    Local `.L*` assembler labels do not split the enclosing function.
    """
    cur_func = ""
    cur_start_addr = ""
    func_frames: dict[str, tuple[int, str]] = {}
    dyn_sp_hits: list[str] = []
    prev_was_hi_sp = False

    for line in disasm.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            label = fm.group(2).strip()
            if not label.startswith(".L"):
                cur_func = label
                cur_start_addr = fm.group(1)
                func_frames.setdefault(cur_func, (0, cur_start_addr))
                prev_was_hi_sp = False
            continue

        im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
        if not im:
            continue
        iaddr = im.group(1)
        insn = im.group(2).strip()

        dyn_m = DYN_SP_INSN_RE.match(insn)
        if dyn_m:
            op_text = dyn_m.group(1)
            mnem = op_text.split()[0]
            if mnem not in DYN_SP_ALLOWLIST.get(cur_func, set()):
                dyn_sp_hits.append(f"0x{iaddr}({cur_func or '?'}: {op_text})")

        is_la_sp_lo = (
            cur_func == "_start"
            and prev_was_hi_sp
            and re.match(r"^addi\s+sp,\s*sp,", insn) is not None
        )
        if not is_la_sp_lo:
            sp_m = re.search(
                r"\b(?:c\.)?addi(?:16sp)?\s+sp,\s*(?:sp,\s*)?-([0-9]+|0x[0-9a-fA-F]+)\b",
                insn,
            )
            if sp_m:
                raw = sp_m.group(1)
                val = int(raw, 16) if raw.startswith("0x") else int(raw, 10)
                key = cur_func or f"0x{iaddr}"
                prev_val, prev_addr = func_frames.get(key, (0, iaddr))
                func_frames[key] = (prev_val + val, prev_addr)

        prev_was_hi_sp = cur_func == "_start" and HI_SP_INSN_RE.match(insn) is not None

    max_frame = 0
    max_func = ""
    max_addr = ""
    for fn, (total, addr_s) in func_frames.items():
        if total > max_frame:
            max_frame = total
            max_func = fn
            max_addr = addr_s

    return max_frame, max_func, max_addr, dyn_sp_hits


def audit_callgraph_stack_depth(
    disasm_demangled: str,
    roots: list[str] | None = None,
    trap_frame_bytes: int = TRAP_FRAME_BYTES,
) -> tuple[int, list[str], list[list[str]]]:
    """Compute worst-case transitive call-chain total stack depth (plus `trap_frame_bytes`)
    from the ELF disassembly call graph, detecting self-recursion and mutual-recursion cycles."""
    func_frames: dict[str, int] = {}
    callees: dict[str, set[str]] = {}
    cur_func: str | None = None
    prev_was_hi_sp = False

    for line in disasm_demangled.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            label = fm.group(2).strip()
            if label.startswith(".L"):
                continue
            cur_func = label
            func_frames.setdefault(cur_func, 0)
            callees.setdefault(cur_func, set())
            prev_was_hi_sp = False
            continue
        if cur_func is None:
            continue

        im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
        if not im:
            continue
        insn = im.group(2).strip()

        is_la_sp_lo = (
            cur_func == "_start"
            and prev_was_hi_sp
            and re.match(r"^addi\s+sp,\s*sp,", insn) is not None
        )
        if not is_la_sp_lo:
            sp_m = re.search(
                r"\b(?:c\.)?addi(?:16sp)?\s+sp,\s*(?:sp,\s*)?-([0-9]+|0x[0-9a-fA-F]+)\b",
                insn,
            )
            if sp_m:
                raw = sp_m.group(1)
                val = int(raw, 16) if raw.startswith("0x") else int(raw, 10)
                func_frames[cur_func] = func_frames.get(cur_func, 0) + val
        prev_was_hi_sp = cur_func == "_start" and HI_SP_INSN_RE.match(insn) is not None

        if CG_FLOW_INSN_RE.match(insn):
            target = extract_target_symbol(insn)
            if target and not target.startswith(".L"):
                if target != cur_func:
                    callees[cur_func].add(target)
                elif re.match(r"^(?:c\.jal|call|jal\s+(?!zero\b))", insn):
                    # Only real self-calls (not intra-function `j`/`c.j` loops) are self-recursion
                    callees[cur_func].add(target)

    if roots is None:
        start_nodes = sorted(func_frames.keys())
    else:
        start_nodes = sorted(
            fn for fn in func_frames if any(matches_hot_root(fn, r) or fn == r for r in roots)
        )

    memo: dict[str, tuple[int, list[str]]] = {}
    cycles: list[list[str]] = []
    seen_cycles: set[tuple[str, ...]] = set()

    def dfs(node: str, active: list[str], active_set: set[str]) -> tuple[int, list[str], bool]:
        if node in memo:
            d, ch = memo[node]
            return d, ch, False
        own = func_frames.get(node, 0)
        best_child_depth = 0
        best_child_chain: list[str] = []
        sub_hit_cycle = False
        active.append(node)
        active_set.add(node)
        for nxt in sorted(callees.get(node, ())):
            if nxt not in func_frames:
                continue
            if nxt in active_set:
                sub_hit_cycle = True
                idx = active.index(nxt)
                cyc = active[idx:] + [nxt]
                cyc_key = tuple(cyc)
                if cyc_key not in seen_cycles and len(cycles) < 16:
                    seen_cycles.add(cyc_key)
                    cycles.append(cyc)
                continue
            c_depth, c_chain, c_hit_cycle = dfs(nxt, active, active_set)
            if c_hit_cycle:
                sub_hit_cycle = True
            if c_depth > best_child_depth:
                best_child_depth = c_depth
                best_child_chain = c_chain
        active.pop()
        active_set.remove(node)
        res = (own + best_child_depth, [node] + best_child_chain)
        # Only cache when the entire reachable subgraph from `node` is cycle-free
        # (and thus independent of `active_set`).
        if not sub_hit_cycle:
            memo[node] = res
        return res[0], res[1], sub_hit_cycle

    worst_depth = 0
    worst_chain: list[str] = []
    for root in start_nodes:
        d, ch, _ = dfs(root, [], set())
        if d > worst_depth or (not worst_chain and ch):
            worst_depth = d
            worst_chain = ch

    total_with_trap = (worst_depth + trap_frame_bytes) if worst_chain else 0
    return total_with_trap, worst_chain, cycles


def evaluate_dp_arena_headroom(
    mode: str,
    stack7: int,
    allow_low_headroom: bool = False,
) -> tuple[list[str], list[str]]:
    """Enforce DP_Arena (0x8404_0000) - __stack7 >= 16,384 B safety headroom."""
    failures: list[str] = []
    warnings: list[str] = []
    if stack7 == 0 or stack7 > DP_ARENA_BASE:
        return failures, warnings
    headroom = DP_ARENA_BASE - stack7
    if headroom < DP_ARENA_MIN_HEADROOM_BYTES:
        msg = (
            f"[{mode}] DP_Arena headroom {headroom} B (0x{DP_ARENA_BASE:08x} - 0x{stack7:08x}) "
            f"< {DP_ARENA_MIN_HEADROOM_BYTES} B minimum hard gate"
        )
        if allow_low_headroom:
            warnings.append(msg)
        else:
            failures.append(msg)
    return failures, warnings


def count_hw_and_soft_divrem(disasm: str) -> tuple[list[tuple[int, str]], list[int]]:
    """Return independent (hardware div/divu/rem/remu, software __*div*/*mod* call) lists."""
    hw_divrem = [(int(a, 16), op) for a, op in DIVREM_RE.findall(disasm)]
    soft_divrem = [int(a, 16) for a in SOFT_DIVREM_CALL_RE.findall(disasm)]
    return hw_divrem, soft_divrem


def verify_sha256sums_file(
    vdir: pathlib.Path,
    expected_hashes: dict[str, str],
) -> list[str]:
    """Verify `vdir/SHA256SUMS` exists and matches every expected artifact's SHA256 digest."""
    failures: list[str] = []
    sums_path = vdir / "SHA256SUMS"
    if not sums_path.is_file():
        return [f"Missing SHA256SUMS file: {sums_path}"]
    parsed: dict[str, str] = {}
    for raw_line in sums_path.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line:
            continue
        m = re.match(r"^([0-9a-fA-F]{64})\s+\*?(.+)$", line)
        if not m:
            failures.append(f"Malformed SHA256SUMS line in {sums_path}: {line}")
            continue
        parsed[m.group(2).strip()] = m.group(1).lower()
    for fname, exp_sha in expected_hashes.items():
        got = parsed.get(fname)
        if got is None:
            failures.append(f"SHA256SUMS missing entry for {fname} in {sums_path}")
        elif got != exp_sha.lower():
            failures.append(
                f"SHA256SUMS mismatch for {fname} in {sums_path}: recorded={got}, actual={exp_sha.lower()}"
            )
    return failures


def verify_openwrt_sync(
    dist_dir: pathlib.Path,
    openwrt_pkg_dir: pathlib.Path,
    modes: tuple[str, ...] = ("nputx1", "nputx0"),
) -> list[str]:
    """Verify OpenWrt firmware package files/nputx{0,1} match dist/nputx{0,1} byte-for-byte."""
    failures: list[str] = []
    if not openwrt_pkg_dir.is_dir():
        return [f"OpenWrt package directory does not exist: {openwrt_pkg_dir}"]
    for mode in modes:
        for fname in (
            "en7581_MT7996_npu_rv32.bin",
            "en7581_MT7996_npu_data.bin",
            "SHA256SUMS",
        ):
            src = dist_dir / mode / fname
            dst = openwrt_pkg_dir / "files" / mode / fname
            if not src.is_file():
                failures.append(f"[{mode}] OpenWrt sync source missing: {src}")
                continue
            if not dst.is_file():
                failures.append(f"[{mode}] OpenWrt synced artifact missing: {dst}")
                continue
            src_sha = hashlib.sha256(src.read_bytes()).hexdigest()
            dst_sha = hashlib.sha256(dst.read_bytes()).hexdigest()
            if src_sha != dst_sha:
                failures.append(
                    f"[{mode}] OpenWrt drift on {fname}: dist={src_sha[:16]} != openwrt={dst_sha[:16]}"
                )
    return failures


def check_elf_freshness(
    elf_path: pathlib.Path,
    crates_dir: pathlib.Path,
) -> list[str]:
    """Verify `elf_path` mtime is not older than any source under `crates/`, root build configs
    (`Cargo.toml`, `Cargo.lock`, `.cargo/config.toml`, `scripts/build_dual_mode.sh`), or `tools/abi-codegen/`."""
    if not elf_path.exists():
        return [f"Missing ELF for freshness check: {elf_path}"]
    if not crates_dir.is_dir():
        return []
    elf_mtime = elf_path.stat().st_mtime
    stale_sources: list[tuple[float, pathlib.Path]] = []
    watched_suffixes = {".rs", ".S", ".s", ".ld"}
    watched_names = {"Cargo.toml", "link.ld", "build.rs"}
    host_only_crates = {"n1-sim-tests", "n23-sim-tests"}

    def _check_file(p: pathlib.Path) -> None:
        if not p.is_file():
            return
        try:
            mt = p.stat().st_mtime
        except OSError:
            return
        if mt > elf_mtime + 1e-6:
            stale_sources.append((mt, p))

    for p in crates_dir.rglob("*"):
        if p.is_file() and (p.suffix in watched_suffixes or p.name in watched_names):
            rel_parts = p.relative_to(crates_dir).parts
            if rel_parts and rel_parts[0] in host_only_crates:
                continue
            _check_file(p)

    ws_root = crates_dir.parent
    for top_file in (
        ws_root / "Cargo.toml",
        ws_root / "Cargo.lock",
        ws_root / ".cargo" / "config.toml",
        ws_root / "scripts" / "build_dual_mode.sh",
        ws_root / "scripts" / "symbol-order.txt",
        ws_root / "generated" / "airoha_npu_abi_gen.h",
        ws_root / "ci" / "verify_c11_abi_crosscheck.c",
    ):
        _check_file(top_file)

    abi_codegen_dir = ws_root / "tools" / "abi-codegen"
    if abi_codegen_dir.is_dir():
        for p in abi_codegen_dir.rglob("*"):
            if p.is_file() and (p.suffix in watched_suffixes or p.name in watched_names):
                _check_file(p)

    if not stale_sources:
        return []
    stale_sources.sort(key=lambda item: item[0], reverse=True)
    newest_list = ", ".join(str(p.relative_to(ws_root)) for _, p in stale_sources[:5])
    return [
        f"Stale ELF {elf_path.name} (older than {len(stale_sources)} source file(s), newest: {newest_list})"
    ]


def audit_hot_path_frames(
    disasm_demangled: str,
    syms_demangled: str,
    hot_start: int,
    hot_end: int,
    cg_visited: set[str] | None = None,
) -> list[HotFuncAudit]:
    """Audit every function in [hot_start, hot_end) AND (when provided) every function
    in the transitive hot call graph `cg_visited` (including `.text.hart3` and `.text` callees)."""
    func_by_addr: dict[int, tuple[str, int]] = {}
    func_size_by_name: dict[str, int] = {}
    for line in syms_demangled.splitlines():
        m = re.match(r"^([0-9a-f]{8,16})\s+\S+\s+F\s+\S+\s+([0-9a-f]{8,16})\s+(.+)$", line.strip())
        if m:
            addr = int(m.group(1), 16)
            size = int(m.group(2), 16)
            name = SYM_VISIBILITY_PREFIX_RE.sub("", m.group(3).strip()).strip()
            func_size_by_name[name] = size
            if (hot_start <= addr < hot_end) or (cg_visited is not None and name in cg_visited):
                func_by_addr[addr] = (name, size)

    results: dict[int, HotFuncAudit] = {}
    cur_addr: int | None = None
    cur_in_hot = False

    for line in disasm_demangled.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            addr = int(fm.group(1), 16)
            label = fm.group(2).strip()
            if label.startswith(".L"):
                # Keep attributing local labels to enclosing function
                continue
            in_hot = hot_start <= addr < hot_end
            in_cg = cg_visited is not None and label in cg_visited
            if in_hot or in_cg:
                name, size = func_by_addr.get(addr, (label, func_size_by_name.get(label, 0)))
                cur_addr = addr
                cur_in_hot = in_hot
                if addr not in results:
                    results[addr] = HotFuncAudit(name, addr, size, 0, 0, 0, in_text_hot=in_hot)
            else:
                cur_addr = None
                cur_in_hot = False
            continue

        if cur_addr is None:
            continue

        im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
        if not im:
            continue
        iaddr = int(im.group(1), 16)
        if cur_in_hot and not (hot_start <= iaddr < hot_end):
            cur_addr = None
            cur_in_hot = False
            continue

        if iaddr != cur_addr and iaddr in func_by_addr:
            name, size = func_by_addr[iaddr]
            in_hot = hot_start <= iaddr < hot_end
            cur_addr = iaddr
            cur_in_hot = in_hot
            if iaddr not in results:
                results[iaddr] = HotFuncAudit(name, iaddr, size, 0, 0, 0, in_text_hot=in_hot)

        entry = results[cur_addr]
        insn = im.group(2).strip()
        entry.insns += 1
        sp_m = re.search(r"\b(?:c\.)?addi(?:16sp)?\s+sp,\s*(?:sp,\s*)?-([0-9]+|0x[0-9a-fA-F]+)\b", insn)
        if sp_m:
            raw = sp_m.group(1)
            v = int(raw, 16) if raw.startswith("0x") else int(raw, 10)
            entry.stack_frame_bytes += v
        elif DYN_SP_INSN_RE.match(insn):
            entry.stack_frame_bytes = max(entry.stack_frame_bytes, MAX_HOT_STACK_FRAME_BYTES + 1)
        if SP_MEM_OP_RE.search(insn):
            entry.sp_mem_ops += 1

    return [results[k] for k in sorted(results)]


def extract_target_symbol(insn: str) -> str | None:
    """Extract the trailing balanced `<symbol>` annotation from an llvm-objdump instruction line."""
    gt = insn.rfind(">")
    if gt == -1:
        return None
    depth = 0
    lt = -1
    for i in range(gt, -1, -1):
        ch = insn[i]
        if ch == ">":
            if i > 0 and insn[i - 1] == "-":
                continue
            depth += 1
        elif ch == "<":
            depth -= 1
            if depth == 0:
                lt = i
                break
    if lt == -1 or gt <= lt + 1:
        return None
    sym = insn[lt + 1 : gt].strip()
    sym = CG_TARGET_OFFSET_RE.sub("", sym)
    return sym or None


def matches_hot_root(fn_name: str, req_sym: str) -> bool:
    """Match hot-path root symbol on identifier or Rust `::` boundary."""
    return re.search(rf"(?:^|::){re.escape(req_sym)}(?:_disjoint)?(?:$|::|<)", fn_name) is not None


def audit_transitive_hot_divrem(
    disasm_demangled: str,
    root_substrings: list[str],
    syms_demangled: str | None = None,
) -> tuple[list[dict[str, object]], set[str]]:
    """Build RV32IMC call graph from llvm-objdump -d -C and check transitive div-rem / trap reachability.

    When `syms_demangled` is provided, inter-function alignment padding bytes outside a
    function's ELF `[addr, addr + size)` range (e.g. 2-byte `0000 unimp` zero padding
    between 2-byte-aligned `c.ret` and the next 4-byte-aligned symbol) are ignored.
    """
    func_bounds: dict[str, tuple[int, int]] = {}
    if syms_demangled:
        for line in syms_demangled.splitlines():
            m = re.match(
                r"^([0-9a-f]{8,16})\s+\S+\s+F\s+\S+\s+([0-9a-f]{8,16})\s+(.+)$",
                line.strip(),
            )
            if m:
                faddr = int(m.group(1), 16)
                fsize = int(m.group(2), 16)
                fname = SYM_VISIBILITY_PREFIX_RE.sub("", m.group(3).strip()).strip()
                if fsize > 0:
                    func_bounds[fname] = (faddr, faddr + fsize)

    callees: dict[str, set[str]] = {}
    func_divrem: dict[str, list[tuple[int, str]]] = {}
    cur_func: str | None = None

    for line in disasm_demangled.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            label = fm.group(2).strip()
            if label.startswith(".L"):
                # Keep attributing local labels to enclosing function (F-01)
                continue
            cur_func = label
            callees.setdefault(cur_func, set())
            func_divrem.setdefault(cur_func, [])
            continue
        if cur_func is None:
            continue
        im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
        if not im:
            continue
        iaddr = int(im.group(1), 16)
        bounds = func_bounds.get(cur_func)
        if bounds is not None and not (bounds[0] <= iaddr < bounds[1]):
            continue
        insn = im.group(2).strip()

        hw_m = re.match(r"^(divu?|remu?)\b", insn)
        if hw_m:
            func_divrem[cur_func].append((iaddr, hw_m.group(1)))

        soft_m = SOFT_DIVREM_SYM_RE.search(insn)
        if soft_m:
            func_divrem[cur_func].append((iaddr, f"soft_divrem({soft_m.group(0)})"))

        trap_m = HOT_TRAP_INSN_RE.match(insn)
        if trap_m:
            func_divrem[cur_func].append((iaddr, f"hot_trap({trap_m.group(1)})"))

        if CG_FLOW_INSN_RE.match(insn):
            target = extract_target_symbol(insn)
            if target and not target.startswith(".L") and target != cur_func:
                callees[cur_func].add(target)
            elif target is None:
                if CG_INDIRECT_INSN_RE.match(insn):
                    is_ret = CG_RET_INSN_RE.match(insn) is not None
                    is_outlined_ret = (
                        cur_func.startswith("OUTLINED_FUNCTION_")
                        and CG_OUTLINED_RET_RE.match(insn) is not None
                    )
                    if not is_ret and not is_outlined_ret:
                        func_divrem[cur_func].append(
                            (iaddr, f"unresolved_indirect({insn.split()[0]})")
                        )
                elif re.match(r"^(?:c\.)?(?:jal|call|tail)\b", insn):
                    func_divrem[cur_func].append(
                        (iaddr, f"unresolved_call({insn.split()[0]})")
                    )

    roots = sorted(
        fn for fn in callees if any(matches_hot_root(fn, sub) for sub in root_substrings)
    )
    visited: set[str] = set()
    parent: dict[str, str | None] = {}
    q: deque[str] = deque()
    for r in roots:
        if r not in visited:
            visited.add(r)
            parent[r] = None
            q.append(r)

    def build_path(node: str) -> list[str]:
        chain: list[str] = []
        cur: str | None = node
        while cur is not None:
            chain.append(cur)
            cur = parent.get(cur)
        chain.reverse()
        return chain

    violations: list[dict[str, object]] = []
    while q:
        fn = q.popleft()
        path = build_path(fn)
        if SOFT_DIVREM_SYM_RE.search(fn):
            violations.append(
                {"func": fn, "addr": 0, "op": f"soft_divrem_fn({fn})", "path": path}
            )
        for iaddr, op in func_divrem.get(fn, []):
            violations.append(
                {"func": fn, "addr": iaddr, "op": op, "path": path}
            )
        for nxt in sorted(callees.get(fn, ())):
            if nxt not in visited:
                visited.add(nxt)
                parent[nxt] = fn
                q.append(nxt)

    return violations, visited


def evaluate_wave3_hot_targets(
    mode: str,
    text_hot_size: int,
    hot_funcs: list[HotFuncAudit],
    strict_wave3_hot: bool,
) -> tuple[list[str], list[str]]:
    """Evaluate Wave 3 and Wave 4 hot-path targets (.text.hot <= 6144 B, .text.hot frame <= 128 B)."""
    failures: list[str] = []
    warnings: list[str] = []

    if text_hot_size > TEXT_HOT_HARD_LIMIT_BYTES:
        failures.append(f"[{mode}] .text.hot size {text_hot_size} B > {TEXT_HOT_HARD_LIMIT_BYTES} B")
    elif text_hot_size > TEXT_HOT_WAVE3_TARGET_BYTES:
        msg = (
            f"[{mode}] .text.hot size {text_hot_size} B exceeds Wave 3 target "
            f"<= {TEXT_HOT_WAVE3_TARGET_BYTES} B (+{text_hot_size - TEXT_HOT_WAVE3_TARGET_BYTES} B)"
        )
        if strict_wave3_hot:
            failures.append(msg)
        else:
            warnings.append(msg)

    for hf in hot_funcs:
        if not hf.in_text_hot:
            continue
        if hf.stack_frame_bytes > MAX_HOT_STACK_FRAME_BYTES:
            failures.append(
                f"[{mode}] Hot function `{hf.name}` stack frame {hf.stack_frame_bytes} B > "
                f"{MAX_HOT_STACK_FRAME_BYTES} B hard cap"
            )
        elif hf.stack_frame_bytes > WARN_HOT_STACK_FRAME_BYTES:
            msg = (
                f"[{mode}] Hot function `{hf.name}` stack frame {hf.stack_frame_bytes} B > "
                f"{WARN_HOT_STACK_FRAME_BYTES} B Wave 3 target (sp_mem_ops={hf.sp_mem_ops})"
            )
            if strict_wave3_hot:
                failures.append(msg)
            else:
                warnings.append(msg)

    return failures, warnings


def evaluate_wave5_transitive_hot_targets(
    mode: str,
    hot_funcs: list[HotFuncAudit],
    cg_visited: set[str],
    strict_wave5_cg: bool,
) -> tuple[list[str], list[str], int, int, int]:
    """Evaluate Wave 5 transitive hot call-graph frames and total reachable code size.

    Closes Auditor 6 P0-1 / Auditor 4 P2-4: audits every function reachable from the hot
    roots (including `.text.hart3` and outlined `.text` callees). Under `--strict-wave5-cg`,
    any reachable callee frame > 128 B or transitive code size > 6,144 B is a hard failure;
    otherwise they are emitted as visible warnings so pre-merge workspaces still report them.
    """
    failures: list[str] = []
    warnings: list[str] = []

    cg_funcs = [hf for hf in hot_funcs if hf.name in cg_visited]
    for hf in cg_funcs:
        if hf.size_bytes <= 0:
            failures.append(
                f"[{mode}] Transitive hot symbol `{hf.name}` resolved to 0 B in symbol table "
                f"(possible visibility prefix / missing ELF F-symbol entry)"
            )
    cg_total_bytes = sum(hf.size_bytes for hf in cg_funcs)
    cg_outside_hot_bytes = sum(hf.size_bytes for hf in cg_funcs if not hf.in_text_hot)
    max_cg_frame = max((hf.stack_frame_bytes for hf in cg_funcs), default=0)

    if cg_total_bytes > TEXT_HOT_CG_WAVE5_TARGET_BYTES:
        msg = (
            f"[{mode}] Transitive hot call-graph size {cg_total_bytes} B "
            f"(outside .text.hot: {cg_outside_hot_bytes} B, {len(cg_funcs)} fn) "
            f"exceeds Wave 5 I-Cache target <= {TEXT_HOT_CG_WAVE5_TARGET_BYTES} B"
        )
        if strict_wave5_cg:
            failures.append(msg)
        else:
            warnings.append(msg)

    for hf in cg_funcs:
        if hf.in_text_hot:
            continue
        if hf.stack_frame_bytes > MAX_HOT_STACK_FRAME_BYTES:
            failures.append(
                f"[{mode}] Transitive hot callee `{hf.name}` stack frame {hf.stack_frame_bytes} B > "
                f"{MAX_HOT_STACK_FRAME_BYTES} B hard cap"
            )
        elif hf.stack_frame_bytes > WARN_HOT_STACK_FRAME_BYTES:
            msg = (
                f"[{mode}] Transitive hot callee `{hf.name}` (outside .text.hot, 0x{hf.addr:08x}) "
                f"stack frame {hf.stack_frame_bytes} B > {WARN_HOT_STACK_FRAME_BYTES} B target "
                f"(size={hf.size_bytes} B, sp_mem_ops={hf.sp_mem_ops})"
            )
            if strict_wave5_cg:
                failures.append(msg)
            else:
                warnings.append(msg)

    return failures, warnings, cg_total_bytes, cg_outside_hot_bytes, max_cg_frame


def evaluate_firmware_tcb(fw_unsafe: int, fw_s_loc: int) -> list[str]:
    """Enforce Wave 5 hard TCB ceilings on `npu-firmware` unsafe count and `.S` LOC."""
    failures: list[str] = []
    if fw_unsafe > FW_UNSAFE_MAX:
        failures.append(f"npu-firmware unsafe {fw_unsafe} > {FW_UNSAFE_MAX} hard cap")
    if fw_s_loc > FW_ASM_MAX_LOC:
        failures.append(f"npu-firmware boot/trap .S LOC {fw_s_loc} > {FW_ASM_MAX_LOC} hard cap")
    return failures


def validate_indirect_jump_allowlist(
    allowlist: list[dict[str, object]],
) -> list[str]:
    """Ensure every indirect-jump allowlist entry binds symbol + source_file + line (>0) + reason."""
    errors: list[str] = []
    for idx, entry in enumerate(allowlist):
        if not isinstance(entry, dict):
            errors.append(f"Indirect-jump allowlist[{idx}] is not a dict")
            continue
        sym = entry.get("symbol")
        src = entry.get("source_file")
        line = entry.get("line")
        reason = entry.get("reason")
        if not isinstance(sym, str) or not sym.strip():
            errors.append(f"Indirect-jump allowlist[{idx}] missing non-empty 'symbol'")
        if not isinstance(src, str) or not src.strip():
            errors.append(f"Indirect-jump allowlist[{idx}] ({sym!r}) missing 'source_file'")
        if not isinstance(line, int) or isinstance(line, bool) or line <= 0:
            errors.append(f"Indirect-jump allowlist[{idx}] ({sym!r}) missing positive integer 'line'")
        if not isinstance(reason, str) or not reason.strip():
            errors.append(f"Indirect-jump allowlist[{idx}] ({sym!r}) missing non-empty 'reason'")
    return errors


def parse_func_symbols_table(syms_demangled: str) -> dict[str, tuple[int, int]]:
    """Parse `llvm-objdump -t -C` function symbols into `name -> (addr, size)`."""
    funcs: dict[str, tuple[int, int]] = {}
    for line in syms_demangled.splitlines():
        m = re.match(
            r"^([0-9a-f]{8,16})\s+\S+\s+F\s+\S+\s+([0-9a-f]{8,16})\s+(.+)$",
            line.strip(),
        )
        if not m:
            continue
        addr = int(m.group(1), 16)
        size = int(m.group(2), 16)
        name = SYM_VISIBILITY_PREFIX_RE.sub("", m.group(3).strip()).strip()
        if size > 0:
            funcs[name] = (addr, size)
    return funcs


def build_wave9_callgraph(
    disasm_demangled: str,
    syms_demangled: str | None = None,
) -> tuple[
    dict[str, set[str]],
    dict[str, tuple[int, int]],
    dict[str, list[tuple[int, str]]],
]:
    """Parse demangled disassembly into `(callees, func_bounds, unresolved_indirect_jumps)`."""
    func_bounds = parse_func_symbols_table(syms_demangled) if syms_demangled else {}
    callees: dict[str, set[str]] = {}
    indirect_jumps: dict[str, list[tuple[int, str]]] = {}
    inferred_bounds: dict[str, list[int]] = {}
    cur_func: str | None = None

    for line in disasm_demangled.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            label = fm.group(2).strip()
            if label.startswith(".L"):
                continue
            cur_func = label
            callees.setdefault(cur_func, set())
            indirect_jumps.setdefault(cur_func, [])
            inferred_bounds.setdefault(cur_func, [int(fm.group(1), 16), int(fm.group(1), 16)])
            continue
        if cur_func is None:
            continue
        im = re.match(r"^\s*([0-9a-f]+):\s+([0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*)\s+(.*)$", line)
        if not im:
            continue
        iaddr = int(im.group(1), 16)
        raw_hex = im.group(2).replace(" ", "")
        ilen = max(2, len(raw_hex) // 2)
        bounds = func_bounds.get(cur_func)
        if bounds is not None and not (bounds[0] <= iaddr < bounds[0] + bounds[1]):
            continue
        inferred_bounds[cur_func][1] = max(inferred_bounds[cur_func][1], iaddr + ilen)
        insn = im.group(3).strip()

        if CG_FLOW_INSN_RE.match(insn):
            target = extract_target_symbol(insn)
            if target and not target.startswith(".L") and target != cur_func:
                callees[cur_func].add(target)
            elif target is None and CG_INDIRECT_INSN_RE.match(insn):
                is_ret = CG_RET_INSN_RE.match(insn) is not None
                if not is_ret:
                    indirect_jumps[cur_func].append((iaddr, insn.split()[0]))

    for fn, (lo, hi) in inferred_bounds.items():
        if fn not in func_bounds and hi > lo:
            func_bounds[fn] = (lo, hi - lo)

    return callees, func_bounds, indirect_jumps


def is_cold_subgraph_symbol(fn_name: str) -> bool:
    return any(matches_hot_root(fn_name, cold) for cold in WAVE9_COLD_SUBGRAPH_ROOTS)


def is_wave9_per_hart_cold_symbol(fn_name: str) -> bool:
    if is_cold_subgraph_symbol(fn_name):
        return True
    for tok, _ in WAVE9_PER_HART_COLD_PRUNE_TABLE:
        if re.search(rf"(?:^|::){re.escape(tok)}(?:$|<|::<)", fn_name) is not None:
            return True
    return False


def audit_required_hot_symbols(
    mode: str,
    func_bounds: dict[str, tuple[int, int]],
    required_hot: list[str],
    hot_start: int,
    hot_end: int,
) -> list[str]:
    """Verify every required hot root symbol exists as a real function symbol inside
    `[hot_start, hot_end)` using exact identifier-boundary matching (`matches_hot_root`),
    rejecting substring spoofs such as `foo_poll_hart1_erxd_fake`."""
    failures: list[str] = []
    for req_sym in required_hot:
        matched_in_hot = any(
            matches_hot_root(fn_name, req_sym) and hot_start <= addr < hot_end
            for fn_name, (addr, _sz) in func_bounds.items()
        )
        if not matched_in_hot:
            failures.append(
                f"[{mode}] Hot shim {req_sym} not inside [0x{hot_start:08x}, 0x{hot_end:08x})"
            )
    return failures


def audit_hart067_no_hw_mutex(
    mode: str,
    disasm_demangled: str,
    syms_demangled: str | None = None,
) -> list[str]:
    """Verify Hart 0, Hart 6, and Hart 7 (`run_hart0*`, `run_hart6*`, `run_hart7*`) have
    ZERO reachable HW_MUTEX calls in the compiled ELF call graph (proving zero HW_MUTEX
    Port-0 concurrency between Hart 0 and Hart 4 and zero HW_MUTEX use on governance/TR-471)."""
    callees, _, _ = build_wave9_callgraph(disasm_demangled, syms_demangled)
    failures: list[str] = []
    for pref in WAVE9_NO_HW_MUTEX_HART_ROOTS:
        roots = sorted(fn for fn in callees if matches_hot_root(fn, pref))
        if not roots:
            failures.append(f"[{mode}] HW_MUTEX zero-concurrency gate missing root `{pref}`")
            continue
        visited: set[str] = set(roots)
        q: deque[tuple[str, list[str]]] = deque((r, [r]) for r in roots)
        hits: list[str] = []
        while q:
            fn, path = q.popleft()
            for nxt in sorted(callees.get(fn, ())):
                if HW_MUTEX_SYMBOL_RE.search(nxt):
                    hits.append(" -> ".join(path + [nxt]))
                if nxt not in visited:
                    visited.add(nxt)
                    q.append((nxt, path + [nxt]))
        if hits:
            failures.append(
                f"[{mode}] `{pref}` reaches forbidden HW_MUTEX symbol(s) ({len(hits)}): {hits[:4]}"
            )
    return failures


def is_outer_loop_allowed_callee(callee: str) -> bool:
    def matches_leaf(ident: str) -> bool:
        # Final identifier segment only (optionally followed by generic args);
        # intermediate namespace segments like `npu_firmware::beat::evil` are
        # NOT accepted for helper/utility tokens.
        return re.search(rf"(?:^|::){re.escape(ident)}(?:$|<|::<)", callee) is not None

    def matches_type_segment(ident: str) -> bool:
        # Type tokens keep path-segment semantics (e.g. `...::NdbgWindow>::beat`).
        return re.search(rf"(?:^|::){re.escape(ident)}(?:$|::|<|>)", callee) is not None

    for token in WAVE9_OUTER_LOOP_CALLEE_ALLOWLIST:
        if token in WAVE9_OUTER_LOOP_TYPE_TOKENS:
            if matches_type_segment(token):
                return True
            continue
        if matches_leaf(token):
            return True
        # Only real root symbols may carry the `_disjoint` suffix. Arbitrary
        # `token_*` suffix bypasses (e.g. `poll_hart1_erxd_helper`) are denied.
        if token.startswith(("poll_hart", "cold_hart")) and matches_leaf(f"{token}_disjoint"):
            return True
    return False


def audit_wave9_per_hart_icache(
    mode: str,
    disasm_demangled: str,
    syms_demangled: str,
    indirect_allowlist: list[dict[str, object]] | None = None,
) -> tuple[dict[str, dict[str, int]], list[str], set[str], int]:
    """Wave 9 M4 Gate 1 & 2 & 3a:
    - Independent per-hart 8 KiB private L1 I-Cache closure budgets & physical address span <= 8,192 B
    - Zero hot-path OUTLINED_FUNCTION_* and zero hot-path <memset>
    - Unresolved indirect jump (`jalr`/`c.jalr`/`jr`/`c.jr`) enforcement with source-bound allowlist.
    """
    allowlist = WAVE9_INDIRECT_JUMP_ALLOWLIST if indirect_allowlist is None else indirect_allowlist
    failures: list[str] = list(validate_indirect_jump_allowlist(allowlist))
    allowed_indirect_syms = {
        str(e["symbol"]) for e in allowlist if isinstance(e, dict) and isinstance(e.get("symbol"), str)
    }

    callees, func_bounds, indirect_jumps = build_wave9_callgraph(disasm_demangled, syms_demangled)
    hart_keys = ["H1", "H3_hot", "H4_hot"]
    if mode == "nputx1":
        hart_keys = ["H1", "H2", "H5", "H3_hot", "H4_hot"]

    per_hart_stats: dict[str, dict[str, int]] = {}
    union_hot_funcs: set[str] = set()

    for hk in hart_keys:
        root_sub = WAVE9_HART_ROOTS[hk]
        budget = WAVE9_PER_HART_BUDGETS[hk]
        roots = sorted(fn for fn in callees if matches_hot_root(fn, root_sub))
        if not roots:
            failures.append(f"[{mode}] Wave9 M4 missing hot root for {hk} (`{root_sub}`)")
            per_hart_stats[hk] = {"funcs": 0, "bytes": 0, "span": 0, "budget": budget}
            continue

        # Pass 1 (order-independent warm-only BFS): traverse strictly non-cold edges so a hot
        # callee reachable through both a cold node and a warm node is NEVER dropped due to
        # traversal order.
        hot_visited: set[str] = set(roots)
        warm_q: deque[str] = deque(roots)
        while warm_q:
            fn = warm_q.popleft()
            for nxt in sorted(callees.get(fn, ())):
                if hk in ("H3_hot", "H4_hot") and is_cold_subgraph_symbol(nxt):
                    continue
                if is_wave9_per_hart_cold_symbol(nxt):
                    continue
                if nxt not in hot_visited:
                    hot_visited.add(nxt)
                    warm_q.append(nxt)

        # Pass 2 (full reachable BFS): scan ALL warm + cold-pruned callees for
        # OUTLINED_FUNCTION_*, <memset>, and unauthorized indirect jumps.
        visited: set[str] = set(roots)
        full_q: deque[str] = deque(roots)
        outlined_hits: list[str] = []
        memset_hits: list[str] = []
        indirect_hits: list[str] = []
        while full_q:
            fn = full_q.popleft()
            if OUTLINED_FUNC_RE.search(fn):
                outlined_hits.append(fn)
            if MEMSET_FUNC_RE.search(fn):
                memset_hits.append(fn)
            for iaddr, mnem in indirect_jumps.get(fn, ()):
                if not any(matches_hot_root(fn, asym) or fn == asym for asym in allowed_indirect_syms):
                    indirect_hits.append(f"{mnem}@{hex(iaddr)}({fn})")
            for nxt in sorted(callees.get(fn, ())):
                if nxt not in visited:
                    visited.add(nxt)
                    full_q.append(nxt)

        total_bytes = 0
        min_addr: int | None = None
        max_end: int = 0
        for fn in hot_visited:
            if fn in func_bounds:
                addr, sz = func_bounds[fn]
                total_bytes += sz
                if min_addr is None or addr < min_addr:
                    min_addr = addr
                if addr + sz > max_end:
                    max_end = addr + sz
            else:
                failures.append(f"[{mode}] Wave9 M4 {hk} symbol `{fn}` missing size in ELF symbol table")

        # For H2/H5, also compute:
        # 1) `per_batch_bytes`: warm closure + unpruned BFS from `drain_host_staged_band`,
        #    `check_enqueue_ecn_slow`, and `check_enqueue_codel_slow` (all active per-batch
        #    host-TX + STA-Q ECN/CoDel paths), hard-gated against `<= budget` (6,144 B) & 8 KiB.
        # 2) `full_reachable_bytes`: Pass 2 completely unpruned closure (`visited`, including
        #    off-by-default DSCP remark / W1 probe / eMLSR cold fallbacks), hard-gated against
        #    the 8 KiB single-hart L1 I-Cache hardware ceiling and always reported in the table.
        per_batch_visited: set[str] = set(hot_visited)
        if hk in ("H2", "H5"):
            pb_roots = sorted(
                fn
                for fn in visited
                if re.search(
                    r"(?:^|::)(?:drain_host_staged_band|check_enqueue_ecn_slow|check_enqueue_codel_slow)(?:$|<|::<)",
                    fn,
                )
            )
            pb_q: deque[str] = deque()
            for r in pb_roots:
                if r not in per_batch_visited:
                    per_batch_visited.add(r)
                    pb_q.append(r)
            while pb_q:
                fn = pb_q.popleft()
                for nxt in sorted(callees.get(fn, ())):
                    if nxt not in per_batch_visited:
                        per_batch_visited.add(nxt)
                        pb_q.append(nxt)
        per_batch_bytes = sum(
            func_bounds[fn][1] for fn in per_batch_visited if fn in func_bounds
        )
        full_reachable_bytes = sum(
            func_bounds[fn][1] for fn in visited if fn in func_bounds
        )

        span = (max_end - min_addr) if (min_addr is not None and max_end > min_addr) else 0
        per_hart_stats[hk] = {
            "funcs": len(hot_visited),
            "bytes": total_bytes,
            "per_batch_bytes": per_batch_bytes,
            "full_reachable_bytes": full_reachable_bytes,
            "full_reachable_funcs": len(visited),
            "span": span,
            "budget": budget,
        }
        union_hot_funcs.update(hot_visited)

        if total_bytes > WAVE9_PER_HART_HARD_CAP_BYTES:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} closure {total_bytes} B > {WAVE9_PER_HART_HARD_CAP_BYTES} B single-hart L1 I-Cache hard ceiling"
            )
        elif total_bytes > budget:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} closure {total_bytes} B > {budget} B target budget ({len(hot_visited)} fn)"
            )
        if hk in ("H2", "H5"):
            if per_batch_bytes > WAVE9_PER_HART_HARD_CAP_BYTES:
                failures.append(
                    f"[{mode}] Wave9 M4 {hk} per-batch closure {per_batch_bytes} B > {WAVE9_PER_HART_HARD_CAP_BYTES} B single-hart L1 I-Cache hard ceiling"
                )
            elif per_batch_bytes > budget:
                failures.append(
                    f"[{mode}] Wave9 M4 {hk} per-batch closure {per_batch_bytes} B > {budget} B target budget ({len(per_batch_visited)} fn)"
                )
            if full_reachable_bytes > WAVE9_PER_HART_HARD_CAP_BYTES:
                failures.append(
                    f"[{mode}] Wave9 M4 {hk} full reachable closure {full_reachable_bytes} B > {WAVE9_PER_HART_HARD_CAP_BYTES} B single-hart L1 I-Cache hard ceiling ({len(visited)} fn)"
                )
        if span > WAVE9_PER_HART_SPAN_CAP_BYTES:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} hot physical span {span} B > {WAVE9_PER_HART_SPAN_CAP_BYTES} B L1 I-Cache span limit"
            )
        if outlined_hits:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} hot path calls OUTLINED_FUNCTION_* ({len(outlined_hits)}): {outlined_hits[:6]}"
            )
        if memset_hits:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} hot path calls <memset> ({len(memset_hits)}): {memset_hits[:6]}"
            )
        if indirect_hits:
            failures.append(
                f"[{mode}] Wave9 M4 {hk} unresolved indirect jump ({len(indirect_hits)}): {indirect_hits[:6]}"
            )

    union_bytes = sum(func_bounds[fn][1] for fn in union_hot_funcs if fn in func_bounds)
    return per_hart_stats, failures, union_hot_funcs, union_bytes


def audit_outer_loop_anti_escape(
    mode: str,
    disasm_demangled: str,
    syms_demangled: str | None = None,
) -> list[str]:
    """Wave 9 M4 Gate 3b: prevent hiding hot code by moving callees out of `poll_hart*` into `run_hart1..5`."""
    callees, _, _ = build_wave9_callgraph(disasm_demangled, syms_demangled)
    failures: list[str] = []
    outer_funcs_set: set[str] = set()
    for pref in WAVE9_OUTER_LOOP_PREFIXES:
        matched = sorted(fn for fn in callees if matches_hot_root(fn, pref))
        if not matched:
            failures.append(
                f"[{mode}] Wave9 M4 outer-loop anti-escape missing required outer loop root `{pref}`"
            )
        outer_funcs_set.update(matched)
    for outer in sorted(outer_funcs_set):
        for callee in sorted(callees.get(outer, ())):
            if not is_outer_loop_allowed_callee(callee):
                failures.append(
                    f"[{mode}] Wave9 M4 outer-loop anti-escape violation: `{outer}` directly calls unlisted `{callee}`"
                )
    return failures


def read_elf32_symbol_bytes(elf_path: pathlib.Path, sym_name: str, expected_len: int) -> bytes | None:
    """Read `expected_len` raw bytes for a defined ELF32 little-endian symbol directly from `elf_path`."""
    data = elf_path.read_bytes()
    if len(data) < 52 or data[:4] != b"\x7fELF" or data[4] != 1 or data[5] != 1:
        return None
    e_shoff = struct.unpack_from("<I", data, 32)[0]
    e_shentsize, e_shnum, e_shstrndx = struct.unpack_from("<HHH", data, 46)
    if e_shoff == 0 or e_shnum == 0 or e_shentsize < 40:
        return None

    sections: list[tuple[int, int, int, int, int, int]] = []
    for i in range(e_shnum):
        off = e_shoff + i * e_shentsize
        if off + 40 > len(data):
            return None
        sh_name, sh_type, _sh_flags, sh_addr, sh_offset, sh_size, sh_link = struct.unpack_from(
            "<IIIIIII", data, off
        )
        sections.append((sh_name, sh_type, sh_addr, sh_offset, sh_size, sh_link))

    for _sh_name, sh_type, _sh_addr, sh_offset, sh_size, sh_link in sections:
        if sh_type != 2:  # SHT_SYMTAB
            continue
        if sh_link >= len(sections):
            continue
        _, _, _, str_off, str_size, _ = sections[sh_link]
        strtab = data[str_off : str_off + str_size]
        count = sh_size // 16
        for idx in range(count):
            st_name, st_value, st_size, _st_info, _st_other, st_shndx = struct.unpack_from(
                "<IIIBBH", data, sh_offset + idx * 16
            )
            if st_name >= len(strtab):
                continue
            end_nul = strtab.find(b"\x00", st_name)
            name = strtab[st_name : end_nul if end_nul != -1 else len(strtab)].decode(
                "utf-8", errors="ignore"
            )
            if name != sym_name:
                continue
            if st_size < expected_len or st_shndx >= len(sections):
                return None
            _, _, sec_addr, sec_off, sec_size, _ = sections[st_shndx]
            if st_value < sec_addr:
                return None
            rel = st_value - sec_addr
            if rel + expected_len > sec_size:
                return None
            file_off = sec_off + rel
            return data[file_off : file_off + expected_len]
    return None


def audit_sram_hot_bounds(
    mode: str,
    sym_map: dict[str, int],
    elf_path: pathlib.Path | None = None,
) -> list[str]:
    """Wave 9 M4 Gate 4a: verify Data SRAM `.sram_hot` bounds, `.bss` containment,
    64 B alignment, and (when `elf_path` is provided) ELF-level `SRAM_HOT_LAYOUT_META`
    partition offsets/sizes/non-overlap."""
    failures: list[str] = []
    s_start = sym_map.get("__sram_hot_start")
    s_end = sym_map.get("__sram_hot_end")
    bss_start = sym_map.get("__bss_start")
    bss_end = sym_map.get("__bss_end", 0)
    if s_start is None or s_end is None or s_end <= s_start:
        return [f"[{mode}] Wave9 M4 missing or empty .sram_hot symbols (__sram_hot_start/__sram_hot_end)"]
    size = s_end - s_start
    if s_start < SRAM_HOT_MIN_START:
        failures.append(
            f"[{mode}] Wave9 M4 __sram_hot_start=0x{s_start:08x} < 0x{SRAM_HOT_MIN_START:08x}"
        )
    if s_end > SRAM_HOT_MAX_END:
        failures.append(
            f"[{mode}] Wave9 M4 __sram_hot_end=0x{s_end:08x} > 0x{SRAM_HOT_MAX_END:08x}"
        )
    if size > SRAM_HOT_MAX_SIZE:
        failures.append(
            f"[{mode}] Wave9 M4 .sram_hot size {size} B > {SRAM_HOT_MAX_SIZE} B hard cap"
        )
    if (s_start % SRAM_HOT_ALIGN) != 0:
        failures.append(
            f"[{mode}] Wave9 M4 __sram_hot_start=0x{s_start:08x} is not {SRAM_HOT_ALIGN}-byte aligned"
        )
    if (size % SRAM_HOT_ALIGN) != 0:
        failures.append(
            f"[{mode}] Wave9 M4 .sram_hot size {size} B is not a multiple of {SRAM_HOT_ALIGN} B"
        )
    if bss_start is None:
        if elf_path is not None:
            failures.append(
                f"[{mode}] Wave9 M4 missing __bss_start symbol for .sram_hot lower-bound check"
            )
    elif s_start < bss_start:
        failures.append(
            f"[{mode}] Wave9 M4 __sram_hot_start=0x{s_start:08x} < __bss_start=0x{bss_start:08x}"
        )
    if bss_end == 0 or bss_end >= 0x3E904000:
        failures.append(
            f"[{mode}] Wave9 M4 __bss_end=0x{bss_end:08x} >= 0x3E904000"
        )
    elif s_end > bss_end:
        failures.append(
            f"[{mode}] Wave9 M4 __sram_hot_end=0x{s_end:08x} > __bss_end=0x{bss_end:08x}"
        )

    if elf_path is not None:
        raw = read_elf32_symbol_bytes(elf_path, "SRAM_HOT_LAYOUT_META", 56)
        if raw is None:
            failures.append(
                f"[{mode}] Wave9 M4 missing or invalid SRAM_HOT_LAYOUT_META (56 B) in ELF"
            )
        else:
            vals = struct.unpack("<14I", raw)
            meta_total, meta_align = vals[0], vals[1]
            if meta_align != SRAM_HOT_ALIGN:
                failures.append(
                    f"[{mode}] Wave9 M4 SRAM_HOT_LAYOUT_META align={meta_align} != {SRAM_HOT_ALIGN}"
                )
            if meta_total > SRAM_HOT_MAX_SIZE or meta_total != size:
                failures.append(
                    f"[{mode}] Wave9 M4 SRAM_HOT_LAYOUT_META total_size={meta_total} mismatch .sram_hot span={size}"
                )
            names = ("h1", "h2", "h3", "h4", "h5", "shared")
            prev_end = 0
            for idx, pname in enumerate(names):
                p_off = vals[2 + idx * 2]
                p_sz = vals[3 + idx * 2]
                if (p_off % SRAM_HOT_ALIGN) != 0:
                    failures.append(
                        f"[{mode}] Wave9 M4 .sram_hot partition `{pname}` offset {p_off} not {SRAM_HOT_ALIGN}-byte aligned"
                    )
                if p_sz == 0:
                    failures.append(
                        f"[{mode}] Wave9 M4 .sram_hot partition `{pname}` size is 0"
                    )
                if p_off < prev_end:
                    failures.append(
                        f"[{mode}] Wave9 M4 .sram_hot partition `{pname}` offset {p_off} overlaps previous end {prev_end}"
                    )
                if p_off + p_sz > meta_total:
                    failures.append(
                        f"[{mode}] Wave9 M4 .sram_hot partition `{pname}` [{p_off}, {p_off + p_sz}) exceeds total {meta_total}"
                    )
                prev_end = p_off + p_sz
    return failures


def _is_aot_exempt_addr(addr: int) -> bool:
    return (
        AOT_EXEC_PRIV_CACHED_START <= addr < AOT_EXEC_PRIV_CACHED_END
        or AOT_EXEC_PRIV_UNCACHED_START <= addr < AOT_EXEC_PRIV_UNCACHED_END
    )


def audit_hot_dram_bss_access(
    mode: str,
    disasm_demangled: str,
    syms_demangled: str,
    hot_funcs_set: set[str],
    dram_bss_start: int,
    dram_bss_end: int,
) -> list[str]:
    """Wave 9 M4 Gate 4b: scan hot closures for immediate uncached `.dram_bss` references
    in `[__dram_bss_start - 0x4000_0000, __dram_bss_end - 0x4000_0000)`, strictly exempting
    the legitimate AOT private execution window `[0x841D_0000, 0x841F_0000)` / `[0x441D_0000, 0x441F_0000)`.
    """
    if dram_bss_start < DRAM_UNCACHED_DELTA or dram_bss_end <= dram_bss_start:
        return []
    unc_lo = dram_bss_start - DRAM_UNCACHED_DELTA
    unc_hi = dram_bss_end - DRAM_UNCACHED_DELTA
    func_bounds = parse_func_symbols_table(syms_demangled)
    failures: list[str] = []

    def check_addr(fn: str, iaddr: int, eff: int) -> None:
        if _is_aot_exempt_addr(eff):
            return
        if unc_lo <= eff < unc_hi:
            failures.append(
                f"[{mode}] Wave9 M4 hot fn `{fn}` @ 0x{iaddr:08x} references uncached .dram_bss 0x{eff:08x} "
                f"(range [0x{unc_lo:08x}, 0x{unc_hi:08x}))"
            )

    def flush_unused_hi(fn: str, reg_hi: dict[str, tuple[int, int, bool]]) -> None:
        for _reg, (base_addr, iaddr, used) in list(reg_hi.items()):
            if not used:
                check_addr(fn, iaddr, base_addr)

    cur_func: str | None = None
    reg_hi: dict[str, tuple[int, int, bool]] = {}

    for line in disasm_demangled.splitlines():
        fm = re.match(r"^([0-9a-f]{8,16})\s+<(.+)>:$", line)
        if fm:
            label = fm.group(2).strip()
            if label.startswith(".L"):
                continue
            if cur_func is not None and cur_func in hot_funcs_set:
                flush_unused_hi(cur_func, reg_hi)
            cur_func = label
            reg_hi = {}
            continue
        if cur_func is None or cur_func not in hot_funcs_set:
            continue
        im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
        if not im:
            continue
        iaddr = int(im.group(1), 16)
        bounds = func_bounds.get(cur_func)
        if bounds is not None and not (bounds[0] <= iaddr < bounds[0] + bounds[1]):
            continue
        insn = im.group(2).strip()

        lui_m = LUI_INSN_RE.match(insn)
        if lui_m:
            rd = lui_m.group(1)
            imm = int(lui_m.group(2), 0)
            # llvm-objdump prints lui upper-20 value (e.g., 0x441b0 -> 0x441b0000)
            base_val = (imm << 12) & 0xFFFFFFFF if imm <= 0xFFFFF else (imm & 0xFFFFF000)
            if rd in reg_hi and not reg_hi[rd][2]:
                check_addr(cur_func, reg_hi[rd][1], reg_hi[rd][0])
            reg_hi[rd] = (base_val, iaddr, False)
            continue

        addi_m = ADDI_IMM_RE.match(insn)
        if addi_m:
            rd, rs1, imm_s = addi_m.group(1), addi_m.group(2), addi_m.group(3)
            imm = int(imm_s, 0)
            if rs1 in reg_hi:
                base_val, _, _ = reg_hi[rs1]
                eff = (base_val + imm) & 0xFFFFFFFF
                reg_hi[rs1] = (base_val, reg_hi[rs1][1], True)
                check_addr(cur_func, iaddr, eff)
            if rd != rs1 and rd in reg_hi:
                if not reg_hi[rd][2]:
                    check_addr(cur_func, reg_hi[rd][1], reg_hi[rd][0])
                del reg_hi[rd]
            continue

        mem_m = MEM_OFF_RE.match(insn)
        if mem_m:
            imm = int(mem_m.group(1), 0)
            rs1 = mem_m.group(2)
            if rs1 in reg_hi:
                base_val, _, _ = reg_hi[rs1]
                eff = (base_val + imm) & 0xFFFFFFFF
                reg_hi[rs1] = (base_val, reg_hi[rs1][1], True)
                check_addr(cur_func, iaddr, eff)
            continue

        wr_m = REG_WRITE_RE.match(insn)
        if wr_m:
            rd = wr_m.group(1)
            if rd in reg_hi:
                if not reg_hi[rd][2]:
                    check_addr(cur_func, reg_hi[rd][1], reg_hi[rd][0])
                del reg_hi[rd]

    if cur_func is not None and cur_func in hot_funcs_set:
        flush_unused_hi(cur_func, reg_hi)

    return failures


def check_variant(
    mode: str,
    expected_build_mode: int,
    strict_wave3_hot: bool = False,
    strict_wave5_cg: bool = False,
    strict_wave9_m4: bool = False,
    skip_freshness: bool = False,
    allow_low_dp_headroom: bool = False,
) -> tuple[ModeReport | None, list[str], list[str]]:
    failures: list[str] = []
    warnings: list[str] = []
    vdir = DIST_DIR / mode
    elf = vdir / "npu-firmware.elf"
    rv32_bin = vdir / "en7581_MT7996_npu_rv32.bin"
    data_bin = vdir / "en7581_MT7996_npu_data.bin"

    for p in (elf, rv32_bin, data_bin):
        if not p.exists():
            failures.append(f"[{mode}] Missing artifact: {p}")
    if failures:
        return None, failures, warnings

    # Gate 0: Stale ELF freshness check vs crates/ sources & link.ld (Auditor 6 P1-2)
    if not skip_freshness:
        for msg in check_elf_freshness(elf, UPSTREAM_WS / "crates"):
            failures.append(f"[{mode}] {msg}")

    objdump = find_rv32_objdump()
    objcopy = find_objcopy()

    disasm = run([str(objdump), "-d", str(elf)])
    disasm_demangled = run([str(objdump), "-d", "-C", str(elf)])
    headers = run([str(objdump), "-h", str(elf)])
    syms = run([str(objdump), "-t", str(elf)])
    syms_demangled = run([str(objdump), "-t", "-C", str(elf)])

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
    for line in syms.splitlines():
        m = re.match(
            r"^([0-9a-f]{8,16})\s+.*\s+(__image_end|__stack7|__bss_start|__bss_end|__data_start|__data_end|__sram_priv_end|__sram_hot_start|__sram_hot_end|__text_hot_start|__text_hot_end|__dram_bss_start|__dram_bss_end)$",
            line.strip(),
        )
        if m:
            sym_map[m.group(2)] = int(m.group(1), 16)
    func_bounds_demangled = parse_func_symbols_table(syms_demangled)

    # Gate 1: RV32A = 0
    rv32a_hits = RV32A_RE.findall(disasm)
    if rv32a_hits:
        failures.append(f"[{mode}] RV32A instructions found ({len(rv32a_hits)}): {rv32a_hits[:10]}")

    # Gate 2: .text.hot <= 8,192 B (hard) and Wave 3 target <= 6,144 B (warn or --strict-wave3-hot gate)
    hot_start = sym_map.get("__text_hot_start")
    hot_end = sym_map.get("__text_hot_end")
    if hot_start is None or hot_end is None or hot_end <= hot_start:
        text_hot_size = 0
        failures.append(f"[{mode}] Missing or empty .text.hot symbols")
    else:
        text_hot_size = hot_end - hot_start

    # Verify required S0 hot shims live inside [__text_hot_start, __text_hot_end)
    # using exact parsed function symbol matching (never raw substring matching).
    required_hot = ["poll_hart1_erxd", "poll_hart3_ec3l", "poll_hart4_erfl"]
    if mode == "nputx1":
        required_hot.extend(["poll_hart2_etxf", "poll_hart5_etxf"])
    if hot_start is not None and hot_end is not None:
        failures.extend(
            audit_required_hot_symbols(mode, func_bounds_demangled, required_hot, hot_start, hot_end)
        )

    # Gate 3: div/rem = 0 in hot path (split hardware divu/remu vs software __*div*/*mod*)
    all_hw_divrem, all_soft_divrem = count_hw_and_soft_divrem(disasm)
    hot_hw_divrem: list[tuple[int, str]] = []
    hot_soft_divrem: list[tuple[int, str]] = []
    hot_trap_insns: list[tuple[int, str]] = []
    if hot_start is not None and hot_end is not None:
        for a, op in all_hw_divrem:
            if hot_start <= a < hot_end:
                hot_hw_divrem.append((a, op))
        for a in all_soft_divrem:
            if hot_start <= a < hot_end:
                hot_soft_divrem.append((a, "soft_divrem_call"))
        for line in disasm.splitlines():
            im = re.match(r"^\s*([0-9a-f]+):\s+[0-9a-f]{2,8}(?:\s[0-9a-f]{2,4})*\s+(.*)$", line)
            if not im:
                continue
            ia = int(im.group(1), 16)
            if hot_start <= ia < hot_end:
                tm = HOT_TRAP_INSN_RE.match(im.group(2).strip())
                if tm:
                    hot_trap_insns.append((ia, tm.group(1)))
    hot_divrem = hot_hw_divrem + hot_soft_divrem
    if hot_divrem:
        failures.append(
            f"[{mode}] div/rem found in .text.hot (hw={len(hot_hw_divrem)}, soft={len(hot_soft_divrem)}): "
            f"{[(hex(a), op) for a, op in hot_divrem[:8]]}"
        )
    if hot_trap_insns:
        failures.append(
            f"[{mode}] trap instructions (ebreak/unimp) found in .text.hot ({len(hot_trap_insns)}): "
            f"{[(hex(a), op) for a, op in hot_trap_insns[:8]]}"
        )

    # Gate 3b: Automated Transitive Call-Graph hot_div/rem & hot_trap gate
    cg_violations, cg_visited = audit_transitive_hot_divrem(
        disasm_demangled, required_hot, syms_demangled=syms_demangled
    )
    for req_sym in required_hot:
        if not any(matches_hot_root(fn, req_sym) for fn in cg_visited):
            failures.append(f"[{mode}] Transitive call-graph root missing from disassembly: {req_sym}")
    if cg_violations:
        sample = [
            f"{v['op']}@{hex(int(v['addr']))} via {' -> '.join(v['path'])}"
            for v in cg_violations[:4]
        ]
        failures.append(
            f"[{mode}] Transitive call-graph hot_div/rem violation ({len(cg_violations)}): {sample}"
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

    # Gate 4b: Global stack-frame safety gate + cross-call-chain worst-case stack depth audit
    max_frame, max_frame_func, max_frame_addr, dyn_sp_hits = audit_global_stack_frames(disasm_demangled)
    if dyn_sp_hits:
        failures.append(
            f"[{mode}] Dynamic stack allocation / unauthorized SP mutation found at: "
            f"{dyn_sp_hits[:8]}"
        )
    if max_frame > MAX_FUNC_STACK_FRAME_BYTES:
        failures.append(
            f"[{mode}] Max accumulated stack frame {max_frame} B in `{max_frame_func}` at 0x{max_frame_addr} exceeds "
            f"{MAX_FUNC_STACK_FRAME_BYTES} B limit (per-hart stack is {PER_HART_STACK_BYTES} B)"
        )
    max_cg_stack_depth, cg_stack_chain, cg_stack_cycles = audit_callgraph_stack_depth(
        disasm_demangled, roots=None, trap_frame_bytes=TRAP_FRAME_BYTES
    )
    if cg_stack_cycles:
        cyc_preview = "; ".join(" -> ".join(c) for c in cg_stack_cycles[:4])
        failures.append(
            f"[{mode}] Recursive call-graph cycle(s) detected (unbounded worst-case stack depth): {cyc_preview}"
        )
    if max_cg_stack_depth > PER_HART_STACK_BYTES:
        failures.append(
            f"[{mode}] Worst-case call-chain stack depth {max_cg_stack_depth} B (incl. {TRAP_FRAME_BYTES} B trap frame) "
            f"exceeds per-hart stack {PER_HART_STACK_BYTES} B via {' -> '.join(cg_stack_chain[:6])}"
        )

    # Gate 4c: Wave 3/4/5 Hot-path + Transitive Call-Graph stack frame & spill audit
    hot_funcs: list[HotFuncAudit] = []
    max_hot_frame = 0
    max_hot_cg_frame = 0
    hot_cg_total_bytes = 0
    hot_cg_outside_hot_bytes = 0
    if hot_start is not None and hot_end is not None and hot_end > hot_start:
        hot_funcs = audit_hot_path_frames(
            disasm_demangled, syms_demangled, hot_start, hot_end, cg_visited=cg_visited
        )
        for hf in hot_funcs:
            if hf.in_text_hot and hf.stack_frame_bytes > max_hot_frame:
                max_hot_frame = hf.stack_frame_bytes
        w3_f, w3_w = evaluate_wave3_hot_targets(mode, text_hot_size, hot_funcs, strict_wave3_hot)
        failures.extend(w3_f)
        warnings.extend(w3_w)

        w5_f, w5_w, hot_cg_total_bytes, hot_cg_outside_hot_bytes, max_hot_cg_frame = (
            evaluate_wave5_transitive_hot_targets(mode, hot_funcs, cg_visited, strict_wave5_cg)
        )
        failures.extend(w5_f)
        warnings.extend(w5_w)

    # Gate 5: DRAM & stack bounds
    image_end = sym_map.get("__image_end", 0)
    stack7 = sym_map.get("__stack7", 0)
    dram_bss_start = sym_map.get("__dram_bss_start", 0)
    dram_bss_end = sym_map.get("__dram_bss_end", 0)
    if image_end == 0 or image_end > DP_ARENA_BASE:
        failures.append(f"[{mode}] __image_end=0x{image_end:08x} exceeds 0x{DP_ARENA_BASE:08x}")
    if stack7 == 0 or stack7 > DP_ARENA_BASE:
        failures.append(f"[{mode}] __stack7=0x{stack7:08x} exceeds 0x{DP_ARENA_BASE:08x}")
    dp_arena_headroom = (DP_ARENA_BASE - stack7) if (0 < stack7 <= DP_ARENA_BASE) else 0
    dp_f, dp_w = evaluate_dp_arena_headroom(
        mode, stack7, allow_low_headroom=allow_low_dp_headroom
    )
    failures.extend(dp_f)
    warnings.extend(dp_w)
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

    # Gate 6a: Hart 0 / Hart 6 / Hart 7 zero-HW_MUTEX concurrency proof
    failures.extend(audit_hart067_no_hw_mutex(mode, disasm_demangled, syms_demangled))

    # Gate 6b: Wave 9 M4 per-hart 8 KiB private L1 I-Cache, anti-escape, .sram_hot & .dram_bss audit
    w9_per_hart, w9_icache_fails, w9_union_set, w9_union_bytes = audit_wave9_per_hart_icache(
        mode, disasm_demangled, syms_demangled
    )
    if strict_wave9_m4:
        failures.extend(w9_icache_fails)
        failures.extend(audit_outer_loop_anti_escape(mode, disasm_demangled, syms_demangled))
        failures.extend(audit_sram_hot_bounds(mode, sym_map, elf_path=elf))
        failures.extend(
            audit_hot_dram_bss_access(
                mode, disasm_demangled, syms_demangled, w9_union_set, dram_bss_start, dram_bss_end
            )
        )

    # Gate 7: .bin extraction fidelity + .data alignment & header validation
    rv32_bytes = rv32_bin.read_bytes()
    data_bytes = data_bin.read_bytes()
    with tempfile.TemporaryDirectory(prefix=f"npu_gate_{mode}_") as td_str:
        tmp_dir = pathlib.Path(td_str)
        fresh_rv32 = tmp_dir / "rv32.bin"
        fresh_data = tmp_dir / "data.bin"
        run([objcopy, "-O", "binary", "-j", ".text", "-j", ".rodata", str(elf), str(fresh_rv32)])
        run([objcopy, "-O", "binary", "-j", ".data", str(elf), str(fresh_data)])
        fresh_rv32_bytes = fresh_rv32.read_bytes()
        fresh_data_bytes = fresh_data.read_bytes()

    if len(rv32_bytes) == 0:
        failures.append(f"[{mode}] en7581_MT7996_npu_rv32.bin is empty")
    if rv32_bytes != fresh_rv32_bytes:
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
    if data_bytes != fresh_data_bytes:
        failures.append(f"[{mode}] en7581_MT7996_npu_data.bin is stale vs fresh llvm-objcopy")

    if len(data_bytes) < 16:
        failures.append(
            f"[{mode}] en7581_MT7996_npu_data.bin size {len(data_bytes)} < 16 bytes (missing NPU_BOOT_DATA header)"
        )
    else:
        boot_max_frame, fw_magic, build_mode, abi_ver = struct.unpack_from("<IIII", data_bytes, 0)
        if boot_max_frame != 1500 or fw_magic != 0x5A4F5334 or abi_ver != 2:
            failures.append(
                f"[{mode}] Unexpected NPU_BOOT_DATA header: max_frame={boot_max_frame}, "
                f"magic=0x{fw_magic:08x}, abi={abi_ver}"
            )
        if build_mode != expected_build_mode:
            failures.append(
                f"[{mode}] NPU_BOOT_DATA.build_mode={build_mode}, expected {expected_build_mode}"
            )

    rv32_sha256 = hashlib.sha256(rv32_bytes).hexdigest()
    data_sha256 = hashlib.sha256(data_bytes).hexdigest()
    for msg in verify_sha256sums_file(
        vdir,
        {
            "en7581_MT7996_npu_rv32.bin": rv32_sha256,
            "en7581_MT7996_npu_data.bin": data_sha256,
        },
    ):
        failures.append(f"[{mode}] {msg}")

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
        rv32_sha256=rv32_sha256,
        data_sha256=data_sha256,
        rv32a_count=len(rv32a_hits),
        panic_fmt_count=panic_hits,
        hot_divrem_count=len(hot_divrem),
        all_divrem_count=len(all_hw_divrem) + len(all_soft_divrem),
        hot_hw_divrem_count=len(hot_hw_divrem),
        hot_soft_divrem_count=len(hot_soft_divrem),
        all_hw_divrem_count=len(all_hw_divrem),
        all_soft_divrem_count=len(all_soft_divrem),
        dp_arena_headroom=dp_arena_headroom,
        max_global_stack_frame=max_frame,
        max_callgraph_stack_depth=max_cg_stack_depth,
        max_hot_stack_frame=max_hot_frame,
        max_hot_cg_stack_frame=max_hot_cg_frame,
        hot_cg_funcs_visited=len(cg_visited),
        hot_cg_total_bytes=hot_cg_total_bytes,
        hot_cg_outside_hot_bytes=hot_cg_outside_hot_bytes,
        hot_cg_divrem_count=len(cg_violations),
        hot_funcs=hot_funcs,
        wave9_per_hart=w9_per_hart,
        wave9_union_bytes=w9_union_bytes,
        wave9_union_funcs=len(w9_union_set),
    )
    print(
        f"[{mode.upper()}] RV32A={report.rv32a_count} | panic/fmt={report.panic_fmt_count} | "
        f"hot_div/rem={report.hot_divrem_count} (hw={report.hot_hw_divrem_count}, soft={report.hot_soft_divrem_count}, "
        f"cg={report.hot_cg_divrem_count}/{report.hot_cg_funcs_visited}fn, "
        f"all_hw={report.all_hw_divrem_count}, all_soft={report.all_soft_divrem_count}) | "
        f".text.hot={report.text_hot_size} B (cg={report.hot_cg_total_bytes} B, out={report.hot_cg_outside_hot_bytes} B) | "
        f"max_hot_frame={report.max_hot_stack_frame} B (cg_max={report.max_hot_cg_stack_frame} B, <=256) | "
        f"cg_stack_depth={report.max_callgraph_stack_depth} B | "
        f"__image_end=0x{report.image_end:08x} | __stack7=0x{report.stack7:08x} (headroom={report.dp_arena_headroom} B) | "
        f"__bss_end=0x{report.bss_end:08x} | rv32.bin={report.rv32_bin_size} B | "
        f"data.bin={report.data_bin_size} B"
    )
    return report, failures, warnings


def check_tcb_and_safety() -> list[str]:
    failures: list[str] = []

    # Check our new npu-wifi-hooks crate
    forbid_re = re.compile(r"^\s*#!\[forbid\(unsafe_code\)\]", re.MULTILINE)
    hooks_lib = PKG_ROOT / "crates" / "npu-wifi-hooks" / "src" / "lib.rs"
    if not hooks_lib.exists() or not forbid_re.search(hooks_lib.read_text(encoding="utf-8")):
        failures.append("npu-wifi-hooks missing #![forbid(unsafe_code)]")

    # Check upstream forbid(unsafe_code) crates
    checked = 0
    for crate in UPSTREAM_FORBID_UNSAFE:
        lib_rs = UPSTREAM_WS / "crates" / crate / "src" / "lib.rs"
        if lib_rs.exists() and forbid_re.search(lib_rs.read_text(encoding="utf-8")):
            checked += 1
        else:
            failures.append(f"Upstream crate {crate} missing #![forbid(unsafe_code)]")
    print(f"[GATE SAFETY] #![forbid(unsafe_code)] verified on {checked}/{len(UPSTREAM_FORBID_UNSAFE)} crates")

    # Check upstream an7581-npu-hal TCB budget + Wave 3 assembly microkernel LOC budget
    hal_root = UPSTREAM_WS / "crates" / "an7581-npu-hal"
    hal_dir = hal_root / "src"
    total_lines = 0
    unsafe_count = 0
    hal_inline_asm_loc = 0
    for rs in sorted(hal_dir.rglob("*.rs")):
        text = rs.read_text(encoding="utf-8")
        total_lines += len(text.splitlines())
        unsafe_count += len(UNSAFE_TOKEN_RE.findall(strip_rust_comments_and_strings(text)))
        hal_inline_asm_loc += count_asm_string_lines(text)

    hal_s_asm_loc = 0
    for sfile in sorted(list(hal_root.rglob("*.S")) + list(hal_root.rglob("*.s"))):
        hal_s_asm_loc += count_s_file_loc(sfile)

    hal_total_asm_loc = hal_inline_asm_loc + hal_s_asm_loc

    fw_asm_dir = UPSTREAM_WS / "crates" / "npu-firmware" / "asm"
    fw_s_loc = 0
    if fw_asm_dir.is_dir():
        for sfile in sorted(list(fw_asm_dir.rglob("*.S")) + list(fw_asm_dir.rglob("*.s"))):
            fw_s_loc += count_s_file_loc(sfile)

    fw_src_dir = UPSTREAM_WS / "crates" / "npu-firmware" / "src"
    fw_unsafe_count = 0
    if fw_src_dir.is_dir():
        for rs in sorted(fw_src_dir.rglob("*.rs")):
            fw_unsafe_count += len(
                UNSAFE_TOKEN_RE.findall(strip_rust_comments_and_strings(rs.read_text(encoding="utf-8")))
            )

    print(
        f"[GATE TCB] an7581-npu-hal: LOC={total_lines} (<=600), unsafe={unsafe_count} (<=38), "
        f"asm_microkernel_loc={hal_total_asm_loc} (inline={hal_inline_asm_loc}, .S={hal_s_asm_loc}, <={HAL_ASM_MICROKERNEL_MAX_LOC}) | "
        f"npu-firmware: unsafe={fw_unsafe_count} (<={FW_UNSAFE_MAX}), boot_asm_loc={fw_s_loc} (<={FW_ASM_MAX_LOC})"
    )
    if total_lines > 600:
        failures.append(f"an7581-npu-hal LOC {total_lines} > 600")
    if unsafe_count > 38:
        failures.append(f"an7581-npu-hal unsafe {unsafe_count} > 38")
    if hal_total_asm_loc > HAL_ASM_MICROKERNEL_MAX_LOC:
        failures.append(
            f"an7581-npu-hal assembly microkernel LOC {hal_total_asm_loc} > {HAL_ASM_MICROKERNEL_MAX_LOC} hard cap"
        )
    failures.extend(evaluate_firmware_tcb(fw_unsafe_count, fw_s_loc))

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
        ("DP_Arena headroom (B)", f"{r1.dp_arena_headroom:,}", f"{r0.dp_arena_headroom:,}", f">= {DP_ARENA_MIN_HEADROOM_BYTES:,} B"),
        ("__bss_end", f"0x{r1.bss_end:08x}", f"0x{r0.bss_end:08x}", "+0x1000 <= 0x3E907800"),
        ("npu_rv32.bin (B)", f"{r1.rv32_bin_size:,}", f"{r0.rv32_bin_size:,}", "objcopy .text+.rodata"),
        ("npu_data.bin (B)", f"{r1.data_bin_size:,}", f"{r0.data_bin_size:,}", "objcopy .data"),
        ("RV32A insns", str(r1.rv32a_count), str(r0.rv32a_count), "== 0"),
        ("panic/fmt refs", str(r1.panic_fmt_count), str(r0.panic_fmt_count), "== 0"),
        ("hot div/rem (hw/soft)", f"{r1.hot_hw_divrem_count}/{r1.hot_soft_divrem_count}", f"{r0.hot_hw_divrem_count}/{r0.hot_soft_divrem_count}", "== 0/0"),
        ("all div/rem (hw/soft)", f"{r1.all_hw_divrem_count}/{r1.all_soft_divrem_count}", f"{r0.all_hw_divrem_count}/{r0.all_soft_divrem_count}", "cold-only"),
        ("hot cg div/rem (fn)", f"{r1.hot_cg_divrem_count} ({r1.hot_cg_funcs_visited}fn)", f"{r0.hot_cg_divrem_count} ({r0.hot_cg_funcs_visited}fn)", "== 0"),
        ("max global stack (B)", str(r1.max_global_stack_frame), str(r0.max_global_stack_frame), "<= 2,048 B (accum)"),
        ("max cg stack depth (B)", str(r1.max_callgraph_stack_depth), str(r0.max_callgraph_stack_depth), f"<= {PER_HART_STACK_BYTES:,} B"),
        ("max hot stack (B)", str(r1.max_hot_stack_frame), str(r0.max_hot_stack_frame), "<= 256 B (W3<=128)"),
        ("max hot cg stack (B)", str(r1.max_hot_cg_stack_frame), str(r0.max_hot_cg_stack_frame), "<= 256 B (W5<=128)"),
        ("hot cg total (B)", f"{r1.hot_cg_total_bytes:,}", f"{r0.hot_cg_total_bytes:,}", "W5<=6,144 B"),
        ("hot cg outside .hot (B)", f"{r1.hot_cg_outside_hot_bytes:,}", f"{r0.hot_cg_outside_hot_bytes:,}", "I-Cache spill"),
    ]
    for label, v1, v0, gate in rows:
        print(f"{label:<28} {v1:>22} {v0:>22} {gate:>22}")

    print("\n=== Hot-Path Per-Function Stack Frame & Spill Audit (nputx1, .text.hot + Transitive >128B) ===")
    print(f"{'Function':<56} {'Zone':<5} {'Size (B)':>9} {'Insns':>7} {'Frame (B)':>10} {'SP Ops':>8}")
    print("-" * 102)
    for hf in r1.hot_funcs:
        if not hf.in_text_hot and hf.stack_frame_bytes <= WARN_HOT_STACK_FRAME_BYTES:
            continue
        short = hf.name if len(hf.name) <= 55 else hf.name[:52] + "..."
        zone = "hot" if hf.in_text_hot else "cg"
        print(f"{short:<56} {zone:<5} {hf.size_bytes:>9} {hf.insns:>7} {hf.stack_frame_bytes:>10} {hf.sp_mem_ops:>8}")

    def _print_wave9_per_hart_table(mode_label: str, report: ModeReport) -> None:
        print(f"\n=== Wave 9 Per-Hart Private 8 KiB L1 I-Cache Trend ({mode_label}) ===")
        print(f"{'Hart':<10} {'Funcs':>7} {'warm (B)':>10} {'per_batch(B)':>13} {'full_reach(B)':>14} {'Span (B)':>10} {'Budget (B)':>12}")
        print("-" * 82)
        for hk, st in report.wave9_per_hart.items():
            pb = st.get("per_batch_bytes", st["bytes"])
            pb_str = f"{pb:,}" if pb != st["bytes"] else "-"
            fr = st.get("full_reachable_bytes", st["bytes"])
            fr_str = f"{fr:,}"
            print(
                f"{hk:<10} {st['funcs']:>7} {st['bytes']:>10,} {pb_str:>13} {fr_str:>14} {st['span']:>10,} {st['budget']:>12,}"
            )
        print(
            f"{'UNION':<10} {report.wave9_union_funcs:>7} {report.wave9_union_bytes:>10,} "
            f"{'-':>13} {'-':>14} {'(trend)':>10} {'informational':>12}"
        )
        print(
            "  Note: H3_hot full_reach includes cold 3-pool-full/EMLSR paths (informational only); "
            "steady-state gates enforce warm <= 4,096 B and Span <= 8,192 B."
        )

    _print_wave9_per_hart_table("nputx1", r1)
    _print_wave9_per_hart_table("nputx0", r0)

    print("\n=== SHA256 Manifest ===")
    print(f"  nputx1 en7581_MT7996_npu_rv32.bin : {r1.rv32_sha256}")
    print(f"  nputx1 en7581_MT7996_npu_data.bin : {r1.data_sha256}")
    print(f"  nputx0 en7581_MT7996_npu_rv32.bin : {r0.rv32_sha256}")
    print(f"  nputx0 en7581_MT7996_npu_data.bin : {r0.data_sha256}")


_LINUX_DIR_VERSION_RE = re.compile(
    r"^linux-(\d+)\.(\d+)(?:\.(\d+))?(?:-(rc|pre|alpha|beta)(\d+))?"
)
_AIROHA_OFFLOAD_HEADER = pathlib.Path("include/linux/soc/airoha/airoha_offload.h")


def _linux_dir_version_key(path: pathlib.Path) -> tuple[int, int, int, int, int, str]:
    """Deterministic sort key for linux-<ver> directories.

    Orders final releases above pre-releases of the same minor version
    (e.g. linux-7.4 > linux-7.4-rc7 > linux-7.4-rc4).
    """
    m = _LINUX_DIR_VERSION_RE.match(path.name)
    if not m:
        return (-1, -1, -1, -1, -1, path.name)
    major = int(m.group(1))
    minor = int(m.group(2))
    patch = int(m.group(3) or 0)
    stage = m.group(4)
    stage_num = int(m.group(5) or 0)
    stage_ranks = {"alpha": -3, "beta": -2, "pre": -1, "rc": 0, None: 1}
    return (major, minor, patch, stage_ranks[stage], stage_num, path.name)


def resolve_linux_kernel_dir(
    repo_root: pathlib.Path,
    env: dict[str, str] | None = None,
) -> pathlib.Path:
    """Resolve the Linux kernel build directory containing airoha_offload.h.

    Priority:
      1. KERNEL_BUILD_DIR environment variable
      2. AIROHA_KERNEL_DIR environment variable
      3. Deterministic highest-version match under
         repo_root/build_dir/target-*/linux-airoha_an7581/linux-*
    """
    lookup_env = os.environ if env is None else env
    for var in ("KERNEL_BUILD_DIR", "AIROHA_KERNEL_DIR"):
        raw = lookup_env.get(var, "").strip()
        if raw:
            cand = pathlib.Path(raw).expanduser().resolve()
            hdr = cand / _AIROHA_OFFLOAD_HEADER
            if not cand.is_dir() or not hdr.is_file():
                raise FileNotFoundError(
                    f"{var}={raw!r} does not contain {_AIROHA_OFFLOAD_HEADER} "
                    f"(resolved: {cand})"
                )
            return cand

    build_dir = repo_root / "build_dir"
    candidates = [
        p
        for p in build_dir.glob("target-*/linux-airoha_an7581/linux-*")
        if p.is_dir() and (p / _AIROHA_OFFLOAD_HEADER).is_file()
    ]
    if not candidates:
        raise FileNotFoundError(
            f"No Linux kernel directory with {_AIROHA_OFFLOAD_HEADER} found under "
            f"{build_dir}/target-*/linux-airoha_an7581/linux-* "
            f"(REPO_ROOT={repo_root}). Set KERNEL_BUILD_DIR or AIROHA_KERNEL_DIR."
        )
    candidates.sort(key=_linux_dir_version_key)
    return candidates[-1]


def run_c11_abi_crosscheck(
    *,
    repo_root: pathlib.Path | None = None,
    upstream_ws: pathlib.Path | None = None,
    aarch64_gcc: pathlib.Path | None = None,
    skip_m5_abi: bool = False,
    env: dict[str, str] | None = None,
) -> list[str]:
    """Run C11 ABI codegen freshness, ClankerNPU/Linux header, and optional M5 checks.

    Returns a list of gate failure strings instead of aborting early so callers
    always preserve failures collected from earlier checks.
    """
    rr = REPO_ROOT if repo_root is None else repo_root
    ws = UPSTREAM_WS if upstream_ws is None else upstream_ws
    gcc = AARCH64_GCC if aarch64_gcc is None else aarch64_gcc
    errs: list[str] = []

    gen_h = ws / "generated" / "airoha_npu_abi_gen.h"
    crosscheck_c = ws / "ci" / "verify_c11_abi_crosscheck.c"
    if not gen_h.exists() or not crosscheck_c.exists():
        errs.append("Missing generated/airoha_npu_abi_gen.h or ci/verify_c11_abi_crosscheck.c")
        return errs

    try:
        with tempfile.TemporaryDirectory(prefix="npu_abi_codegen_") as td_str:
            fresh_h = pathlib.Path(td_str) / "airoha_npu_abi_gen_fresh.h"
            run(["cargo", "run", "--manifest-path", str(ws / "Cargo.toml"), "-q", "-p", "abi-codegen", "-j2", "--", str(fresh_h)])
            fresh_h_bytes = fresh_h.read_bytes()
    except (RuntimeError, OSError) as exc:
        errs.append(f"[GATE C11] abi-codegen failed: {exc}")
        return errs

    if fresh_h_bytes != gen_h.read_bytes():
        errs.append(f"Stale generated header: {gen_h}")
        return errs
    if not gcc.exists():
        errs.append(f"Missing aarch64 cross-compiler: {gcc} (REPO_ROOT={rr})")
        return errs

    try:
        linux_dir = resolve_linux_kernel_dir(rr, env=env)
    except (FileNotFoundError, OSError) as exc:
        errs.append(f"[GATE C11] {exc}")
        return errs

    print(f"[GATE C11] Using Linux kernel headers: {linux_dir}")
    try:
        run([str(gcc), "-std=c11", "-Wall", "-Wextra", "-Werror", "-fsyntax-only", "-x", "c", str(gen_h)])
        run([
            str(gcc), "-std=c11", "-Wall", "-Wextra", "-Werror", "-fsyntax-only",
            f"-I{rr / '.npu-moonshot-tmp/ClankerNPU'}",
            f"-I{ws / 'ci/kcompat'}",
            f"-I{linux_dir / 'include'}",
            str(crosscheck_c),
        ])
    except (RuntimeError, OSError) as exc:
        errs.append(f"[GATE C11] C11 cross-check failed: {exc}")
        return errs

    print("[GATE C11] abi-codegen freshness + C11 ClankerNPU + live Linux airoha_offload.h cross-check PASS")
    if not skip_m5_abi:
        m5_script = ws / "ci" / "m5-abi-check" / "run_m5_abi_check.sh"
        if not m5_script.exists():
            errs.append(f"Missing M5 ABI check script: {m5_script}")
        else:
            try:
                run(["sh", str(m5_script)])
            except (RuntimeError, OSError) as exc:
                errs.append(f"[GATE C11-M5] mt7996_npu_abi_check.c failed: {exc}")
            else:
                print("[GATE C11-M5] mt7996_npu_abi_check.c (_Static_assert vs live mt76/Linux headers) PASS")
    return errs


def main() -> int:
    parser = argparse.ArgumentParser(description="XR1710G Wave 3 CI Gate Fortress")
    parser.add_argument(
        "--strict-wave3-hot",
        action="store_true",
        help="Fail if .text.hot > 6,144 B or any .text.hot function frame > 128 B instead of warning",
    )
    parser.add_argument(
        "--strict-wave5-cg",
        action="store_true",
        help=(
            "[DEPRECATED] Legacy cross-hart union metric superseded by --strict-wave9-m4 "
            "per-hart 8 KiB L1 I-Cache gates. Fail if any transitive hot call-graph callee "
            "frame > 128 B or transitive hot size > 6,144 B"
        ),
    )
    parser.add_argument(
        "--strict-wave9-m4",
        action="store_true",
        help=(
            "Enforce Wave 9 M4 gates: per-hart 8 KiB L1 I-Cache closure & span budgets, "
            "0 hot OUTLINED_FUNCTION_*/memset, outer-loop anti-escape, .sram_hot bounds, "
            "and .dram_bss uncached access scan (exempting AOT 0x841D0000..0x841F0000)"
        ),
    )
    parser.add_argument(
        "--skip-freshness",
        action="store_true",
        help="Skip ELF vs crates/ source mtime freshness check (for offline ELF-only inspection)",
    )
    parser.add_argument(
        "--skip-m5-abi",
        action="store_true",
        help="Skip mt7996_npu_abi_check.c (M5 kernel header cross-check)",
    )
    parser.add_argument(
        "--allow-low-dp-headroom",
        action="store_true",
        help="Downgrade DP_Arena headroom < 16,384 B from hard failure to warning (pre-Agent-5 isolated testing only)",
    )
    parser.add_argument(
        "--verify-openwrt-sync",
        action="store_true",
        help="Verify OpenWrt firmware package files/nputx{0,1} match dist/nputx{0,1} SHA256 digests",
    )
    parser.add_argument(
        "--openwrt-pkg-dir",
        type=pathlib.Path,
        default=None,
        help="Override OpenWrt firmware package directory for --verify-openwrt-sync",
    )
    args = parser.parse_args()
    if args.strict_wave5_cg:
        print(
            "[DEPRECATED] --strict-wave5-cg is a legacy cross-hart union metric "
            "superseded by --strict-wave9-m4 per-hart 8 KiB L1 I-Cache gates."
        )
    effective_strict_w3 = args.strict_wave3_hot or args.strict_wave5_cg or args.strict_wave9_m4

    failures: list[str] = []
    warnings: list[str] = []
    r1, f1, w1 = check_variant(
        "nputx1",
        expected_build_mode=1,
        strict_wave3_hot=effective_strict_w3,
        strict_wave5_cg=args.strict_wave5_cg,
        strict_wave9_m4=args.strict_wave9_m4,
        skip_freshness=args.skip_freshness,
        allow_low_dp_headroom=args.allow_low_dp_headroom,
    )
    r0, f0, w0 = check_variant(
        "nputx0",
        expected_build_mode=0,
        strict_wave3_hot=effective_strict_w3,
        strict_wave5_cg=args.strict_wave5_cg,
        strict_wave9_m4=args.strict_wave9_m4,
        skip_freshness=args.skip_freshness,
        allow_low_dp_headroom=args.allow_low_dp_headroom,
    )
    failures.extend(f1)
    failures.extend(f0)
    warnings.extend(w1)
    warnings.extend(w0)

    if args.verify_openwrt_sync:
        owrt_dir = args.openwrt_pkg_dir or (REPO_ROOT / "package" / "firmware" / "zeroos-npu-firmware")
        sync_errs = verify_openwrt_sync(DIST_DIR, owrt_dir)
        failures.extend(sync_errs)
        if not sync_errs:
            print(f"[GATE OPENWRT-SYNC] dist/nputx{{0,1}} byte-identical to {owrt_dir}/files/nputx{{0,1}} PASS")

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

    failures.extend(run_c11_abi_crosscheck(skip_m5_abi=args.skip_m5_abi))

    if warnings:
        print("\n[WARN] Wave 3 optimization targets not yet met:")
        for w in warnings:
            print(f"  - {w}")

    if failures:
        print("\n[FAIL] Wave 3 CI Gate Fortress failed:")
        for f in failures:
            print(f"  - {f}")
        return 1

    print("\n[PASS] All Wave 3 CI Gate Fortress checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
