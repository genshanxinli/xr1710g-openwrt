"""Mini-eBPF -> RV32IM compiler with segment watchdog instrumentation.

Generated code follows the dedicated Hart 6 ABI:
  * eBPF r0..r9 -> RV32 s0..s9, r10 -> s10; s11 = entry mcycle.
  * prologue: mv s1,a0 ; mv s10,a1 ; csrr s11,mcycle
  * EXIT: mv a0,s0 ; ret
  * timeout stub: li a0, F0000001 ; ret
  * bounds stub:  li a0, F0000003 ; ret

Every <=128-byte segment begins with the six-instruction (24 B) mcycle check
specified in r09 section 3.4.2.  Thresholds use the conservative WCET table
in that section, including 160 cycles per 64-byte I-cache line.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass, field
from typing import Optional

from . import abi, isa, rv32, verifier
from .isa import Insn
from .verifier import VerifyError

WATCHDOG_BYTES = 24
MAX_SEGMENT_BYTES = 128
MAX_BODY_BYTES = MAX_SEGMENT_BYTES - WATCHDOG_BYTES
ABORT_RESERVE = 64
IFETCH_LINE_BYTES = 64
IFETCH_LINE_COST = 160


class CompileError(Exception):
    """Raised when code generation or watchdog budgeting fails."""


@dataclass
class Segment:
    start: int
    end: int
    threshold: int
    w_exec: int
    w_ifetch: int
    start_pc: int
    end_pc: int

    @property
    def body_bytes(self) -> int:
        return self.end - self.start - WATCHDOG_BYTES


@dataclass
class CompileResult:
    code: bytes
    timeout_offset: int
    bounds_offset: int
    segments: list
    max_cycles: int
    verify_result: verifier.VerifyResult

    @property
    def code_size(self) -> int:
        return len(self.code)

    @property
    def entry_offset(self) -> int:
        return 0

    @property
    def max_pkt_read(self) -> int:
        return self.verify_result.max_pkt_read

    @property
    def max_stack(self) -> int:
        return self.verify_result.max_stack

    @property
    def insn_count(self) -> int:
        return self.verify_result.insn_count

    @property
    def loop_depth(self) -> int:
        return self.verify_result.loop_depth


# A concrete word ("w", word) or a JAL fixup ("jal", label).
Item = tuple


def _w(word: int) -> Item:
    return ("w", word)


def _j(label: str) -> Item:
    return ("jal", label)


def _li_items(rd: int, value: int) -> list:
    return [_w(word) for word in rv32.li(rd, value)]


def _sign_ext12_fits(sv: int) -> bool:
    return -2048 <= sv <= 2047


def _watchdog_items(threshold: int) -> list:
    if threshold < 0:
        threshold = 0
    hi20 = ((threshold + 0x800) >> 12) & 0xFFFFF
    lo12 = threshold & 0xFFF
    if lo12 >= 0x800:
        lo12 -= 0x1000
    return [
        _w(rv32.csrr(rv32.T6, 0xB00)),
        _w(rv32.sub(rv32.T6, rv32.T6, rv32.S11)),
        _w(rv32.lui(rv32.T4, hi20)),
        _w(rv32.addi(rv32.T4, rv32.T4, lo12)),
        _w(rv32.bltu(rv32.T6, rv32.T4, 8)),
        _j("__timeout__"),
    ]


def _decode_cond(op: int) -> str:
    return isa.OPCODE_COND[op]


def _cond_false_branch(cond: str, lhs: int, rhs: int) -> int:
    if cond == "jeq":
        return rv32.bne(lhs, rhs, 8)
    if cond == "jne":
        return rv32.beq(lhs, rhs, 8)
    if cond == "jgt":       # dst > rhs false: dst <= rhs  => rhs >= dst
        return rv32.bgeu(rhs, lhs, 8)
    if cond == "jge":       # dst >= rhs false: dst < rhs
        return rv32.bltu(lhs, rhs, 8)
    if cond == "jlt":       # dst < rhs false: dst >= rhs
        return rv32.bgeu(lhs, rhs, 8)
    if cond == "jle":       # dst <= rhs false: dst > rhs => rhs < dst
        return rv32.bltu(rhs, lhs, 8)
    if cond == "jsgt":      # signed dst > rhs false: dst <= rhs
        return rv32.bge(rhs, lhs, 8)
    if cond == "jsge":      # signed dst >= rhs false: dst < rhs
        return rv32.blt(lhs, rhs, 8)
    if cond == "jslt":      # signed dst < rhs false: dst >= rhs
        return rv32.bge(lhs, rhs, 8)
    if cond == "jsle":      # signed dst <= rhs false: dst > rhs
        return rv32.blt(rhs, lhs, 8)
    raise CompileError(f"unsupported branch condition {cond}")


def _lower_ldx(ins: Insn, state: verifier.RegState) -> list:
    base = state.regs[ins.src]
    sbase = rv32.BPF_TO_RV[ins.src]
    sd = rv32.BPF_TO_RV[ins.dst]
    off = ins.off
    size = isa.LDX_OPS[ins.opcode]
    if isinstance(base, verifier.Pointer) and base.kind == "ctx" and off >= 0x40:
        if size == 4:
            if off % 4 == 0:
                return [_w(rv32.lw(sd, sbase, off))]
            return [
                _w(rv32.lbu(sd, sbase, off)),
                _w(rv32.lbu(rv32.T0, sbase, off + 1)),
                _w(rv32.lbu(rv32.T1, sbase, off + 2)),
                _w(rv32.lbu(rv32.T2, sbase, off + 3)),
                _w(rv32.slli(rv32.T0, rv32.T0, 8)),
                _w(rv32.or_(sd, sd, rv32.T0)),
                _w(rv32.slli(rv32.T1, rv32.T1, 16)),
                _w(rv32.or_(sd, sd, rv32.T1)),
                _w(rv32.slli(rv32.T2, rv32.T2, 24)),
                _w(rv32.or_(sd, sd, rv32.T2)),
            ]
        if size == 2:
            if off % 2 == 0:
                return [_w(rv32.lhu(sd, sbase, off))]
            return [
                _w(rv32.lbu(rv32.T0, sbase, off)),
                _w(rv32.lbu(rv32.T1, sbase, off + 1)),
                _w(rv32.slli(rv32.T0, rv32.T0, 8)),
                _w(rv32.or_(sd, rv32.T0, rv32.T1)),
            ]
        return [_w(rv32.lbu(sd, sbase, off))]
    # Metadata and stack accesses are statically aligned by the verifier.
    if size == 4:
        return [_w(rv32.lw(sd, sbase, off))]
    if size == 2:
        return [_w(rv32.lhu(sd, sbase, off))]
    return [_w(rv32.lbu(sd, sbase, off))]


def _lower_alu_imm(op: str, sd: int, imm_u32: int) -> list:
    sv = rv32.s32(imm_u32)
    if op == "add":
        if _sign_ext12_fits(sv):
            return [_w(rv32.addi(sd, sd, sv))]
        return _li_items(rv32.T0, imm_u32) + [_w(rv32.add(sd, sd, rv32.T0))]
    if op == "sub":
        if _sign_ext12_fits(sv) and _sign_ext12_fits(-sv):
            return [_w(rv32.addi(sd, sd, -sv))]
        return _li_items(rv32.T0, imm_u32) + [_w(rv32.sub(sd, sd, rv32.T0))]
    if op == "mul":
        return _li_items(rv32.T0, imm_u32) + [_w(rv32.mul(sd, sd, rv32.T0))]
    if op in ("or", "and", "xor"):
        if _sign_ext12_fits(sv):
            fn = {"or": rv32.ori, "and": rv32.andi, "xor": rv32.xori}[op]
            return [_w(fn(sd, sd, sv))]
        rfn = {"or": rv32.or_, "and": rv32.and_, "xor": rv32.xor}[op]
        return _li_items(rv32.T0, imm_u32) + [_w(rfn(sd, sd, rv32.T0))]
    if op == "lsh":
        return [_w(rv32.slli(sd, sd, imm_u32 & 31))]
    if op == "rsh":
        return [_w(rv32.srli(sd, sd, imm_u32 & 31))]
    if op == "arsh":
        return [_w(rv32.srai(sd, sd, imm_u32 & 31))]
    raise CompileError(f"unsupported ALU immediate op {op}")


def _lower_alu_reg(op: str, sd: int, ss: int) -> list:
    if op == "lsh":
        return [_w(rv32.andi(rv32.T0, ss, 31)),
                _w(rv32.sll(sd, sd, rv32.T0))]
    if op == "rsh":
        return [_w(rv32.andi(rv32.T0, ss, 31)),
                _w(rv32.srl(sd, sd, rv32.T0))]
    if op == "arsh":
        return [_w(rv32.andi(rv32.T0, ss, 31)),
                _w(rv32.sra(sd, sd, rv32.T0))]
    fn = {"add": rv32.add, "sub": rv32.sub, "mul": rv32.mul,
          "or": rv32.or_, "and": rv32.and_, "xor": rv32.xor}.get(op)
    if fn is None:
        raise CompileError(f"unsupported ALU register op {op}")
    return [_w(fn(sd, sd, ss))]


def _lower_cond(ins: Insn, pc: int) -> list:
    cond = _decode_cond(ins.opcode)
    sd = rv32.BPF_TO_RV[ins.dst]
    target = pc + 1 + ins.off
    items: list = []
    if cond == "jset":
        if ins.opcode in isa.COND_X_OPS:
            ss = rv32.BPF_TO_RV[ins.src]
            items.append(_w(rv32.and_(rv32.T0, sd, ss)))
        else:
            items.extend(_li_items(rv32.T1, ins.imm_u32))
            items.append(_w(rv32.and_(rv32.T0, sd, rv32.T1)))
        items.append(_w(rv32.beq(rv32.T0, rv32.ZERO, 8)))
    else:
        if ins.opcode in isa.COND_X_OPS:
            rhs = rv32.BPF_TO_RV[ins.src]
        else:
            items.extend(_li_items(rv32.T1, ins.imm_u32))
            rhs = rv32.T1
        items.append(_w(_cond_false_branch(cond, sd, rhs)))
    items.append(_j(f"pc:{target}"))
    return items


def _lower_instruction(ins: Insn, pc: int, state: verifier.RegState) -> list:
    op = ins.opcode
    if op == isa.ALU_MOV_K:
        return _li_items(rv32.BPF_TO_RV[ins.dst], ins.imm_u32)
    if op == isa.ALU_MOV_X:
        return [_w(rv32.mv(rv32.BPF_TO_RV[ins.dst], rv32.BPF_TO_RV[ins.src]))]
    if op == isa.ALU_NEG_K:
        sd = rv32.BPF_TO_RV[ins.dst]
        return [_w(rv32.sub(sd, rv32.ZERO, sd))]
    if op in isa.ALU_K_OPS:
        return _lower_alu_imm(isa.opcode_name(op), rv32.BPF_TO_RV[ins.dst], ins.imm_u32)
    if op in isa.ALU_X_OPS:
        return _lower_alu_reg(isa.opcode_name(op), rv32.BPF_TO_RV[ins.dst],
                              rv32.BPF_TO_RV[ins.src])
    if op in isa.LDX_OPS:
        return _lower_ldx(ins, state)
    if op == isa.STXW or op == isa.STXH or op == isa.STXB:
        sd = rv32.BPF_TO_RV[ins.dst]
        ss = rv32.BPF_TO_RV[ins.src]
        fn = {isa.STXW: rv32.sw, isa.STXH: rv32.sh, isa.STXB: rv32.sb}[op]
        return [_w(fn(ss, sd, ins.off))]
    if op in isa.ST_OPS:
        sd = rv32.BPF_TO_RV[ins.dst]
        fn = {isa.STW: rv32.sw, isa.STH: rv32.sh, isa.STB: rv32.sb}[op]
        return _li_items(rv32.T0, ins.imm_u32) + [_w(fn(rv32.T0, sd, ins.off))]
    if op == isa.JA:
        return [_j(f"pc:{pc + 1 + ins.off}")]
    if op in isa.COND_OPS:
        return _lower_cond(ins, pc)
    if op == isa.EXIT:
        return [_w(rv32.mv(rv32.A0, rv32.S0)), _w(rv32.ret())]
    raise CompileError(f"unsupported instruction opcode 0x{op:02x}")


def _insn_w_exec(word: int) -> int:
    d = rv32.decode_word(word)
    m = d.mnemonic
    if m == "csrr":
        return 4
    if m.startswith("mul") or m.startswith("div") or m.startswith("rem"):
        return 8
    if m in ("lb", "lh", "lw", "lbu", "lhu"):
        return 32
    if m in ("sb", "sh", "sw"):
        return 4
    if m in ("beq", "bne", "blt", "bge", "bltu", "bgeu", "jal", "jalr"):
        return 10
    return 2


def _encode_items(items: list, base_offset: int, label_offsets: dict) -> bytes:
    out = bytearray()
    cur = base_offset
    for kind, val in items:
        if kind == "w":
            word = val
        elif kind == "jal":
            if val not in label_offsets:
                raise CompileError(f"internal: unknown code label {val}")
            off = label_offsets[val] - cur
            word = rv32.jal(rv32.ZERO, off)
        else:
            raise CompileError(f"internal: bad item kind {kind}")
        out += struct.pack("<I", word)
        cur += 4
    return bytes(out)


@dataclass
class _Plan:
    start_pc: int
    end_pc: int
    offset: int = 0
    prologue_items: list = field(default_factory=list)
    body_items: list = field(default_factory=list)
    w_exec: int = 0
    w_ifetch: int = 0
    threshold: int = 0


def _make_plans(insns, leaders, forced, prologue_by_pc, body_by_pc) -> list:
    n = len(insns)
    boundaries = sorted(set(leaders) | set(forced))
    base_segments: list[tuple[int, int]] = []
    for i, start in enumerate(boundaries):
        end = boundaries[i + 1] if i + 1 < len(boundaries) else n
        if start >= end:
            continue
        seg_start = start
        body_size = len(prologue_by_pc.get(start, [])) * 4
        if body_size > MAX_BODY_BYTES:
            raise CompileError("bounds-check prologue exceeds segment budget")
        for pc in range(start, end):
            psize = len(body_by_pc[pc]) * 4
            if psize > MAX_BODY_BYTES:
                raise CompileError(f"instruction at pc {pc} expands beyond 104-byte segment body")
            if body_size + psize > MAX_BODY_BYTES and pc > seg_start:
                base_segments.append((seg_start, pc))
                seg_start = pc
                body_size = 0
            body_size += psize
        base_segments.append((seg_start, end))

    plans = []
    for start, end in base_segments:
        plan = _Plan(start_pc=start, end_pc=end)
        plan.prologue_items = list(prologue_by_pc.get(start, []))
        for pc in range(start, end):
            plan.body_items.extend(body_by_pc[pc])
        plans.append(plan)
    return plans


def _try_layout(insns, leaders, forced, prologue_by_pc, body_by_pc, max_cycles):
    plans = _make_plans(insns, leaders, forced, prologue_by_pc, body_by_pc)
    offset = 12  # 3-word entry prologue
    for plan in plans:
        plan.offset = offset
        offset += WATCHDOG_BYTES + len(plan.prologue_items) * 4 + len(plan.body_items) * 4
    timeout_offset = offset
    timeout_words = rv32.li(rv32.A0, abi.action_fallback(abi.ABORT_TIMEOUT)) + [rv32.ret()]
    bounds_offset = timeout_offset + len(timeout_words) * 4
    bounds_words = rv32.li(rv32.A0, abi.action_fallback(abi.ABORT_BOUNDS)) + [rv32.ret()]

    label_offsets = {f"pc:{plan.start_pc}": plan.offset for plan in plans}
    label_offsets["__timeout__"] = timeout_offset
    label_offsets["__bounds__"] = bounds_offset

    failing: list[_Plan] = []
    for plan in plans:
        seg_items = _watchdog_items(0) + plan.prologue_items + plan.body_items
        seg_bytes = _encode_items(seg_items, plan.offset, label_offsets)
        seg_len = len(seg_bytes)
        if seg_len > MAX_SEGMENT_BYTES:
            raise CompileError("internal: segment exceeds 128 bytes")
        w_exec = 0
        for i in range(0, seg_len, 4):
            word = struct.unpack_from("<I", seg_bytes, i)[0]
            w_exec += _insn_w_exec(word)
        vma = abi.SLOT_BASE + abi.SLOT_CODE_OFF + plan.offset
        first_line = vma // IFETCH_LINE_BYTES
        last_line = (vma + seg_len - 1) // IFETCH_LINE_BYTES
        w_ifetch = (last_line - first_line + 1) * IFETCH_LINE_COST
        plan.w_exec = w_exec
        plan.w_ifetch = w_ifetch
        plan.threshold = max_cycles - w_exec - w_ifetch - ABORT_RESERVE
        if plan.threshold <= 0:
            failing.append(plan)

    if failing:
        return None, plans, failing

    # All thresholds are positive: re-encode with the real thresholds.
    code = bytearray()
    code += struct.pack("<III",
                        rv32.mv(rv32.S1, rv32.A0),
                        rv32.mv(rv32.S10, rv32.A1),
                        rv32.csrr(rv32.S11, 0xB00))
    segments = []
    for plan in plans:
        if len(code) != plan.offset:
            raise CompileError("internal: code layout drift")
        seg_items = _watchdog_items(plan.threshold) + plan.prologue_items + plan.body_items
        seg_bytes = _encode_items(seg_items, plan.offset, label_offsets)
        code += seg_bytes
        segments.append(Segment(
            start=plan.offset, end=plan.offset + len(seg_bytes),
            threshold=plan.threshold, w_exec=plan.w_exec, w_ifetch=plan.w_ifetch,
            start_pc=plan.start_pc, end_pc=plan.end_pc,
        ))
    code += b"".join(struct.pack("<I", w) for w in timeout_words)
    code += b"".join(struct.pack("<I", w) for w in bounds_words)
    if len(code) != bounds_offset + len(bounds_words) * 4:
        raise CompileError("internal: stub layout drift")
    return {
        "code": bytes(code),
        "timeout_offset": timeout_offset,
        "bounds_offset": bounds_offset,
        "segments": segments,
    }, plans, []


def _bounds_prologue(leader: int, max_end: int, state: verifier.RegState) -> list:
    ctx_reg = None
    for r, val in enumerate(state.regs):
        if isinstance(val, verifier.Pointer) and val.kind == "ctx":
            ctx_reg = r
            break
    if ctx_reg is None:
        raise CompileError(f"internal: no CTX pointer live at block leader pc {leader}")
    sbase = rv32.BPF_TO_RV[ctx_reg]
    items = [_w(rv32.lw(rv32.T0, sbase, 0x04))]
    items.extend(_li_items(rv32.T1, max_end))
    # cap_len >= max_end -> skip abort; otherwise jump to bounds stub.
    items.append(_w(rv32.bgeu(rv32.T0, rv32.T1, 8)))
    items.append(_j("__bounds__"))
    return items


def compile_program(program, *, max_cycles: int = abi.DEFAULT_MAX_CYCLES) -> CompileResult:
    if not isinstance(max_cycles, int) or isinstance(max_cycles, bool) or \
            not (1 <= max_cycles <= abi.MAX_CYCLES):
        raise CompileError(f"max_cycles must be in 1..{abi.MAX_CYCLES}, got {max_cycles!r}")
    try:
        vr = verifier.verify(program, max_cycles=max_cycles)
    except VerifyError:
        raise
    insns = list(vr.instructions)
    n = len(insns)
    leaders = set(vr.leaders)
    bounds = isa.block_packet_bounds(insns)

    prologue_by_pc: dict[int, list] = {}
    for leader in sorted(leaders):
        if bounds.get(leader, 0) > 0:
            prologue_by_pc[leader] = _bounds_prologue(
                leader, bounds[leader], vr.states_in[leader])

    body_by_pc: dict[int, list] = {}
    for pc, ins in enumerate(insns):
        body_by_pc[pc] = _lower_instruction(ins, pc, vr.states_in[pc])

    forced: set[int] = set()
    while True:
        result, plans, failing = _try_layout(
            insns, leaders, forced, prologue_by_pc, body_by_pc, max_cycles)
        if result is not None:
            try:
                rv32.check_allowed_code(result["code"])
            except ValueError as exc:
                raise CompileError(f"generated code failed static check: {exc}") from exc
            if len(result["code"]) > abi.SLOT_CODE_MAX:
                raise CompileError(
                    f"generated code size {len(result['code'])} exceeds limit {abi.SLOT_CODE_MAX}")
            return CompileResult(
                code=result["code"],
                timeout_offset=result["timeout_offset"],
                bounds_offset=result["bounds_offset"],
                segments=result["segments"],
                max_cycles=max_cycles,
                verify_result=vr,
            )
        # Try to shrink one failing segment by forcing a split at an interior pc.
        added = False
        for plan in failing:
            candidates = [pc for pc in range(plan.start_pc + 1, plan.end_pc) if pc not in forced]
            if candidates:
                pick = candidates[len(candidates) // 2]
                forced.add(pick)
                added = True
                break
        if not added:
            raise CompileError(
                f"max_cycles budget too small for watchdog segments (need more than {max_cycles})")


def validate_generated_code(code: bytes) -> list:
    """Public helper for golden/static checks."""
    return rv32.check_allowed_code(code)
