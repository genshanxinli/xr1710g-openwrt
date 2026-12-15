"""Strict verifier for the 32-bit Mini-eBPF profile (v1, bounded loops).

Checks:
  * ISA whitelist: 32-bit ALU/MOV, memory, branches, EXIT; forbids CALL,
    LDDW, DIV/MOD, END, LD_ABS/IND and all 64-bit/JMP32 forms.
  * Control flow: all targets 8-byte aligned and in range; every path reaches
    EXIT; backward branches are accepted only as canonical countdown loops
    with a statically proven counter bound (1..OP_MAX_LOOP_ITERS), a single
    preheader/back edge, nesting depth <= OP_MAX_LOOP_DEPTH and a dynamic
    instruction bound <= OP_MAX_FRAME_INSNS.  Runtime mcycle checks remain
    the final watchdog backstop.
  * Pointers: CTX (r1 or a MOV copy) is read-only; stack pointer (r10 or a
    MOV copy) is the only writable base.  Pointer arithmetic/comparison/store
    is rejected.
  * Memory: CTX metadata alignment, packet bounds 0x40..0x140, stack
    [-512,-1] alignment and 512-bit byte initialization tracking, merged by
    intersection at join points.
  * Scalar ranges: conservative u32 interval analysis with branch refinement.
"""
from __future__ import annotations

from collections import deque
from dataclasses import dataclass
from typing import Optional

from . import abi, asm, isa
from .isa import Insn

MASK32 = 0xFFFFFFFF


class VerifyError(Exception):
    """Raised when a Mini-eBPF program violates the profile."""


@dataclass(frozen=True)
class Scalar:
    lo: int
    hi: int

    @property
    def const(self) -> Optional[int]:
        return self.lo if self.lo == self.hi else None


@dataclass(frozen=True)
class Pointer:
    kind: str  # "ctx" or "stack"


PTR_CTX = Pointer("ctx")
PTR_STACK = Pointer("stack")
UNINIT = None
FULL_SCALAR = Scalar(0, MASK32)


@dataclass(frozen=True)
class RegState:
    regs: tuple  # 11 entries: None | Scalar | Pointer
    stack_init: int  # 512-bit initialized bitmap (bit 0 = offset -512)

    def with_reg(self, dst: int, value) -> "RegState":
        regs = list(self.regs)
        regs[dst] = value
        return RegState(tuple(regs), self.stack_init)

    def with_stack(self, stack_init: int) -> "RegState":
        return RegState(self.regs, stack_init)


@dataclass
class VerifyResult:
    insn_count: int
    loop_depth: int
    max_pkt_read: int
    max_stack: int
    leaders: tuple
    states_in: dict
    instructions: tuple
    max_cycles: Optional[int] = None


def _raise(pc: int, msg: str):
    raise VerifyError(f"pc {pc}: {msg}")


def _normalize(program) -> list[Insn]:
    if hasattr(program, "build") and not isinstance(program, (bytes, bytearray, list, tuple)):
        program = program.build()
    if isinstance(program, (bytes, bytearray, memoryview)):
        try:
            insns = isa.decode_program(bytes(program))
        except ValueError as exc:
            raise VerifyError(str(exc)) from exc
        return insns
    if isinstance(program, (list, tuple)):
        out = []
        for item in program:
            if not isinstance(item, Insn):
                raise VerifyError("program list must contain Insn objects")
            out.append(item)
        return out
    raise VerifyError("unsupported program type")


# ---------------------------------------------------------------------------
# Scalar interval arithmetic
# ---------------------------------------------------------------------------

def _scalar(lo: int, hi: int) -> Scalar:
    lo = max(0, min(MASK32, lo))
    hi = max(0, min(MASK32, hi))
    if lo > hi:
        lo, hi = hi, lo
    return Scalar(lo, hi)


def _add_const(s: Scalar, c: int) -> Scalar:
    c &= MASK32
    if s.lo == s.hi:
        return Scalar((s.lo + c) & MASK32, (s.lo + c) & MASK32)
    if s.hi - s.lo >= MASK32:
        return FULL_SCALAR
    if s.hi + c <= MASK32:
        return Scalar(s.lo + c, s.hi + c)
    # Wrap-around: conservative hull.
    return FULL_SCALAR


def _exact_alu(op: str, a: int, b: int) -> int:
    a &= MASK32
    b &= MASK32
    if op == "add":
        return (a + b) & MASK32
    if op == "sub":
        return (a - b) & MASK32
    if op == "mul":
        return (a * b) & MASK32
    if op == "or":
        return a | b
    if op == "and":
        return a & b
    if op == "xor":
        return a ^ b
    if op == "lsh":
        return (a << (b & 31)) & MASK32
    if op == "rsh":
        return a >> (b & 31)
    if op == "arsh":
        return ((a if a < 0x80000000 else a - 0x100000000) >> (b & 31)) & MASK32
    if op == "neg":
        return (-a) & MASK32
    raise VerifyError(f"internal: unknown ALU op {op}")


def _alu_interval(op: str, a: Scalar, b: Optional[Scalar] = None) -> Scalar:
    if op == "neg":
        if a.lo == a.hi:
            v = (-a.lo) & MASK32
            return Scalar(v, v)
        return FULL_SCALAR
    assert b is not None
    if a.lo == a.hi and b.lo == b.hi:
        v = _exact_alu(op, a.lo, b.lo)
        return Scalar(v, v)
    if op == "add":
        if a.lo == a.hi:
            return _add_const(b, a.lo)
        if b.lo == b.hi:
            return _add_const(a, b.lo)
        return FULL_SCALAR
    if op == "sub":
        if b.lo == b.hi:
            return _add_const(a, (-b.lo) & MASK32)
        return FULL_SCALAR
    if op == "mul":
        if (a.lo == a.hi == 0) or (b.lo == b.hi == 0):
            return Scalar(0, 0)
        if a.lo == a.hi == 1:
            return b
        if b.lo == b.hi == 1:
            return a
        return FULL_SCALAR
    if op == "and":
        if (a.lo == a.hi == 0) or (b.lo == b.hi == 0):
            return Scalar(0, 0)
        if a.lo == a.hi == MASK32:
            return b
        if b.lo == b.hi == MASK32:
            return a
        return FULL_SCALAR
    if op == "or":
        if a.lo == a.hi == 0:
            return b
        if b.lo == b.hi == 0:
            return a
        if a.lo == a.hi == MASK32 or b.lo == b.hi == MASK32:
            return FULL_SCALAR
        return FULL_SCALAR
    if op == "xor":
        if a.lo == a.hi == 0:
            return b
        if b.lo == b.hi == 0:
            return a
        return FULL_SCALAR
    if op == "lsh":
        if b.lo == b.hi:
            s = b.lo & 31
            if s == 0:
                return a
            if a.hi <= (MASK32 >> s):
                return Scalar(a.lo << s, a.hi << s)
        return FULL_SCALAR
    if op == "rsh":
        if b.lo == b.hi:
            s = b.lo & 31
            if s == 0:
                return a
            return Scalar(a.lo >> s, a.hi >> s)
        return FULL_SCALAR
    if op == "arsh":
        if b.lo == b.hi:
            s = b.lo & 31
            if s == 0:
                return a
            if a.hi < 0x80000000:
                return Scalar(a.lo >> s, a.hi >> s)
            if a.lo >= 0x80000000:
                lo = (a.lo - 0x100000000) >> s
                hi = (a.hi - 0x100000000) >> s
                return Scalar(lo & MASK32, hi & MASK32)
        return FULL_SCALAR
    return FULL_SCALAR


def _refine_scalar(s: Scalar, cond: str, c: Optional[int], taken: bool) -> Scalar:
    """Sound branch refinement; returns the original interval when unsure."""
    if c is None:
        return s
    c &= MASK32
    base = cond

    def unsigned_interval(lo, hi):
        lo = max(lo, s.lo)
        hi = min(hi, s.hi)
        if lo > hi:
            return s
        return Scalar(lo, hi)

    if base in ("jeq", "jne"):
        is_eq = (base == "jeq")
        want_eq = is_eq if taken else (not is_eq)
        if want_eq:
            if s.lo <= c <= s.hi:
                return Scalar(c, c)
            return s
        # want != c
        if s.lo == s.hi == c:
            return s  # impossible path, keep over-approximation
        if c == s.lo:
            return Scalar(s.lo + 1, s.hi)
        if c == s.hi:
            return Scalar(s.lo, s.hi - 1)
        return s
    if base in ("jgt", "jge", "jlt", "jle"):
        if base == "jgt":
            return unsigned_interval(c + 1, MASK32) if taken else unsigned_interval(0, c)
        if base == "jge":
            if not taken and c == 0:
                return s
            return unsigned_interval(c, MASK32) if taken else unsigned_interval(0, c - 1)
        if base == "jlt":
            if taken and c == 0:
                return s
            return unsigned_interval(0, c - 1) if taken else unsigned_interval(c, MASK32)
        if base == "jle":
            return unsigned_interval(0, c) if taken else unsigned_interval(c + 1, MASK32)
    if base in ("jsgt", "jsge", "jslt", "jsle"):
        if s.hi < 0x80000000:
            slo, shi = s.lo, s.hi
        elif s.lo >= 0x80000000:
            slo, shi = s.lo - 0x100000000, s.hi - 0x100000000
        else:
            return s  # spans sign boundary: keep conservative
        cs = c if c < 0x80000000 else c - 0x100000000

        def sinterval(lo, hi):
            lo = max(lo, slo)
            hi = min(hi, shi)
            if lo > hi:
                return s
            if lo >= 0:
                return Scalar(lo, hi)
            return Scalar(lo & MASK32, hi & MASK32)

        if base == "jsgt":
            return sinterval(cs + 1, 0x7FFFFFFF) if taken else sinterval(-0x80000000, cs)
        if base == "jsge":
            return sinterval(cs, 0x7FFFFFFF) if taken else sinterval(-0x80000000, cs - 1)
        if base == "jslt":
            return sinterval(-0x80000000, cs - 1) if taken else sinterval(cs, 0x7FFFFFFF)
        if base == "jsle":
            return sinterval(-0x80000000, cs) if taken else sinterval(cs + 1, 0x7FFFFFFF)
    return s


def _merge(a: RegState, b: RegState, pc: int) -> RegState:
    regs = []
    for i in range(11):
        x, y = a.regs[i], b.regs[i]
        if x is None or y is None:
            regs.append(None)
        elif isinstance(x, Pointer) and isinstance(y, Pointer):
            if x.kind != y.kind:
                _raise(pc, f"incompatible pointer types on merge in r{i}")
            regs.append(x)
        elif isinstance(x, Pointer) or isinstance(y, Pointer):
            _raise(pc, f"pointer/scalar merge conflict in r{i}")
        else:
            assert isinstance(x, Scalar) and isinstance(y, Scalar)
            regs.append(Scalar(min(x.lo, y.lo), max(x.hi, y.hi)))
    return RegState(tuple(regs), a.stack_init & b.stack_init)


# ---------------------------------------------------------------------------
# Structural checks
# ---------------------------------------------------------------------------

def _opcode_error(op: int) -> str:
    names = {
        isa.CALL: "forbidden call opcode",
        0x18: "forbidden lddw opcode",
        isa.ALU_DIV_K: "forbidden div opcode",
        isa.ALU_DIV_X: "forbidden div opcode",
        isa.ALU_MOD_K: "forbidden mod opcode",
        isa.ALU_MOD_X: "forbidden mod opcode",
        isa.ALU_END_K: "forbidden end opcode",
        0x20: "forbidden ld_abs opcode", 0x28: "forbidden ld_abs opcode",
        0x30: "forbidden ld_abs opcode", 0x38: "forbidden ld_abs opcode",
        0x40: "forbidden ld_ind opcode", 0x48: "forbidden ld_ind opcode",
        0x50: "forbidden ld_ind opcode", 0x58: "forbidden ld_ind opcode",
    }
    if op in names:
        return names[op]
    if (op & 0x07) == 0x07:
        return "forbidden 64-bit eBPF opcode class"
    if (op & 0x07) == 0x06 and (op & 0xF0) in (0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0xA0, 0xB0, 0xC0, 0xD0):
        return "forbidden jmp32 opcode class"
    return f"unsupported/unknown opcode 0x{op:02x}"


def _check_regs_range(pc: int, ins: Insn, check_src: bool = True, check_dst: bool = True):
    if check_dst and not (0 <= ins.dst <= 10):
        _raise(pc, f"destination register r{ins.dst} out of range")
    if check_src and not (0 <= ins.src <= 10):
        _raise(pc, f"source register r{ins.src} out of range")


def _structural_check(insns: list[Insn]) -> None:
    n = len(insns)
    if n == 0:
        raise VerifyError("program is empty")
    if n > abi.MAX_INSNS:
        raise VerifyError(f"program has {n} instructions; limit is {abi.MAX_INSNS}")
    for pc, ins in enumerate(insns):
        op = ins.opcode
        if op not in isa.ALLOWED_OPCODES:
            _raise(pc, _opcode_error(op))

        if op == isa.EXIT:
            continue

        if op == isa.JA:
            _check_regs_range(pc, ins, check_src=False, check_dst=False)
            if ins.dst != 0 or ins.src != 0:
                _raise(pc, "ja dst/src must be zero")
            if ins.imm != 0:
                _raise(pc, "ja imm must be zero")
            target = pc + 1 + ins.off
            if target < 0 or target >= n:
                _raise(pc, f"ja target pc {target} out of range")
            continue

        # All remaining instructions have explicit register fields.
        _check_regs_range(
            pc, ins,
            check_src=(op != isa.ALU_MOV_K and op not in isa.ALU_K_OPS and
                       op not in isa.ST_OPS and op not in (isa.ALU_NEG_K,)),
            check_dst=True,
        )

        if op == isa.ALU_MOV_K:
            if ins.src != 0:
                _raise(pc, "mov imm src field must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op == isa.ALU_MOV_X:
            if ins.imm != 0:
                _raise(pc, "mov reg imm must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op in isa.ALU_K_OPS:
            if ins.src != 0:
                _raise(pc, "alu imm src field must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op in isa.ALU_X_OPS:
            if ins.imm != 0:
                _raise(pc, "alu reg imm must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op == isa.ALU_NEG_K:
            if ins.src != 0 or ins.imm != 0:
                _raise(pc, "neg src/imm must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op in isa.LDX_OPS:
            if ins.imm != 0:
                _raise(pc, "ldx imm must be 0")
            if ins.dst == 10:
                _raise(pc, "cannot write r10")
        elif op in isa.STX_OPS:
            if ins.imm != 0:
                _raise(pc, "stx imm must be 0")
        elif op in isa.ST_OPS:
            if ins.src != 0:
                _raise(pc, "st src field must be 0")
        elif op in isa.COND_OPS:
            if op in isa.COND_K_OPS and ins.src != 0:
                _raise(pc, "conditional imm src field must be 0")
            if op in isa.COND_X_OPS and ins.imm != 0:
                _raise(pc, "conditional reg imm must be 0")
            if pc + 1 >= n:
                _raise(pc, "conditional branch fallthrough past end of program")
            target = pc + 1 + ins.off
            if target < 0 or target >= n:
                _raise(pc, f"branch target pc {target} out of range")

        if pc == n - 1 and op != isa.JA:
            _raise(pc, "fallthrough past end of program without exit")


# ---------------------------------------------------------------------------
# Bounded loop proof (canonical countdown loops)
# ---------------------------------------------------------------------------


_WRITE_ALU_OPS = (
    isa.ALU_K_OPS | isa.ALU_X_OPS
    | {isa.ALU_MOV_K, isa.ALU_MOV_X, isa.ALU_NEG_K}
)


def _reg_written(ins: Insn) -> bool:
    op = ins.opcode
    if op in _WRITE_ALU_OPS or op in isa.LDX_OPS:
        return True
    return False


def _build_cfg(insns):
    n = len(insns)
    succ = [[] for _ in range(n)]
    pred = [[] for _ in range(n)]
    for pc, ins in enumerate(insns):
        op = ins.opcode
        if op == isa.EXIT:
            continue
        if op == isa.JA:
            targets = [pc + 1 + ins.off]
        elif op in isa.COND_OPS:
            targets = [pc + 1 + ins.off]
            if pc + 1 < n:
                targets.append(pc + 1)
        else:
            targets = [pc + 1] if pc + 1 < n else []
        for target in targets:
            succ[pc].append(target)
            pred[target].append(pc)
    return succ, pred


def _block_maps(insns):
    n = len(insns)
    block_start = [0] * n
    block_end = [0] * n
    for start, end in isa.basic_block_ranges(insns):
        for pc in range(start, end):
            block_start[pc] = start
            block_end[pc] = end
    return block_start, block_end


def _analyze_loops(insns) -> int:
    """Validate every backward edge as a canonical bounded countdown loop.

    Returns the actual maximum loop nesting depth for the OPVF certificate.
    """
    n = len(insns)
    succ, pred = _build_cfg(insns)

    # Reachability (all instructions must be reachable; same rule as before).
    reachable = set()
    stack = [0]
    while stack:
        pc = stack.pop()
        if pc in reachable:
            continue
        reachable.add(pc)
        stack.extend(succ[pc])
    for pc in range(n):
        if pc not in reachable:
            _raise(pc, "unreachable instruction")

    # Dominators over the complete reachable CFG.
    dom = [set(range(n)) for _ in range(n)]
    dom[0] = {0}
    changed = True
    while changed:
        changed = False
        for pc in range(1, n):
            ps = [p for p in pred[pc] if p in reachable]
            if not ps:
                new = {pc}
            else:
                inter = set(dom[ps[0]])
                for p in ps[1:]:
                    inter &= dom[p]
                new = inter | {pc}
            if new != dom[pc]:
                dom[pc] = new
                changed = True

    back_edges = []
    for u in range(n):
        for v in succ[u]:
            if v in dom[u]:
                back_edges.append((u, v))
    by_header = {}
    for latch, header in back_edges:
        by_header.setdefault(header, []).append(latch)
    for header, latches in by_header.items():
        if len(latches) > 1:
            _raise(latches[1], f"unbounded/unsupported backward loop has multiple back edges to header pc {header}")

    block_start, block_end = _block_maps(insns)
    loops = []
    for latch, header in back_edges:
        if header >= latch and latch != header:
            _raise(latch, f"unbounded/unsupported backward loop latch pc {latch} precedes header pc {header}")
        # Natural loop body: header plus all nodes reaching the latch without
        # traversing the header.
        body = {header}
        todo = [latch]
        while todo:
            pc = todo.pop()
            if pc in body:
                continue
            body.add(pc)
            todo.extend(pred[pc])
        # Single entry: no edge from outside the loop into a non-header node.
        for pc in body:
            for p in pred[pc]:
                if p not in body and pc != header:
                    _raise(pc, f"unbounded/unsupported backward loop has non-header entry at pc {pc}")

        latch_ins = insns[latch]
        counter = None
        branch_pc = None
        dec_search_end = None
        if latch_ins.opcode == isa.JNE_K:
            if latch_ins.imm_u32 != 0 or not (0 <= latch_ins.dst <= 9):
                _raise(latch, "unbounded/unsupported backward loop latch must be JNE c, 0, header")
            if latch + 1 >= n or (latch + 1) in body:
                _raise(latch, "unbounded/unsupported backward loop fallthrough must leave the loop")
            counter = latch_ins.dst
            branch_pc = latch
            dec_search_end = latch
        elif latch_ins.opcode == isa.JA:
            prev = latch - 1
            if prev < 0 or prev + 1 != latch or insns[prev].opcode != isa.JEQ_K:
                _raise(latch, "unbounded/unsupported backward JA latch requires JEQ c, 0, exit immediately before it")
            jmp = insns[prev]
            if jmp.imm_u32 != 0 or not (0 <= jmp.dst <= 9):
                _raise(prev, "unbounded/unsupported backward loop latch must be JEQ c, 0, exit")
            exit_pc = prev + 1 + jmp.off
            if exit_pc in body:
                _raise(prev, "unbounded/unsupported backward loop JEQ exit target must be outside the loop")
            counter = jmp.dst
            branch_pc = prev
            dec_search_end = prev
        else:
            _raise(latch, "unbounded/unsupported backward loop latch must end in JNE c, 0, header or JEQ c,0,exit + JA header")

        # The last ALU instruction of the latch block must be the decrement.
        bstart = block_start[dec_search_end]
        alu_pcs = [
            pc for pc in range(bstart, dec_search_end)
            if insns[pc].opcode in _WRITE_ALU_OPS
        ]
        if not alu_pcs:
            _raise(latch, "unbounded/unsupported backward loop has no counter decrement in the latch block")
        dec_pc = alu_pcs[-1]
        d = insns[dec_pc]
        is_dec = (
            d.dst == counter
            and (
                (d.opcode == isa.ALU_SUB_K and d.src == 0 and d.imm_u32 == 1)
                or (d.opcode == isa.ALU_ADD_K and d.src == 0 and d.imm_u32 == 0xFFFFFFFF)
            )
        )
        if not is_dec:
            _raise(dec_pc, "unbounded/unsupported backward loop latch decrement must be ADD32 c, -1 or SUB32 c, 1")

        # No other write to the counter anywhere in the loop body.
        for pc in body:
            ins = insns[pc]
            if pc == dec_pc:
                continue
            if _reg_written(ins) and ins.dst == counter:
                _raise(pc, f"unbounded/unsupported backward loop counter r{counter} modified inside loop")

        # Unique preheader that defines the counter with MOV c, N (1..256).
        outside_preds = [p for p in pred[header] if p not in body]
        if len(outside_preds) != 1:
            _raise(header, f"unbounded/unsupported backward loop header pc {header} has no unique preheader")
        init_bound = None
        cursor = outside_preds[0]
        seen_blocks = set()
        while True:
            bstart = block_start[cursor]
            if bstart in seen_blocks:
                _raise(header, "unbounded/unsupported backward loop counter initialization path is cyclic")
            seen_blocks.add(bstart)
            bend = block_end[cursor]
            writes = [
                pc for pc in range(bstart, bend)
                if _reg_written(insns[pc]) and insns[pc].dst == counter
            ]
            if writes:
                init_pc = writes[-1]
                init = insns[init_pc]
                if init.opcode != isa.ALU_MOV_K or init.src != 0:
                    _raise(init_pc, f"unbounded/unsupported backward loop counter r{counter} must be initialized by MOV imm")
                if not (1 <= init.imm_u32 <= abi.MAX_LOOP_ITERS):
                    _raise(init_pc, f"unbounded/unsupported backward loop counter bound {init.imm_u32} outside 1..{abi.MAX_LOOP_ITERS}")
                init_bound = init.imm_u32
                break
            if bstart == 0:
                _raise(header, f"unbounded/unsupported backward loop counter r{counter} has no initialization")
            prev_preds = [p for p in pred[bstart] if p not in body]
            if len(prev_preds) != 1:
                _raise(header, f"unbounded/unsupported backward loop counter r{counter} initialization is not provable")
            cursor = prev_preds[0]
        loops.append({
            "header": header,
            "latch": latch,
            "body": body,
            "counter": counter,
            "bound": init_bound,
            "decrement_pc": dec_pc,
        })

    # Loop bodies must be nested or disjoint (otherwise irreducible overlap).
    for i in range(len(loops)):
        for j in range(i + 1, len(loops)):
            bi, bj = loops[i]["body"], loops[j]["body"]
            if bi & bj and not (bi <= bj or bj <= bi):
                _raise(loops[i]["latch"], "unbounded/unsupported overlapping non-nested backward loops")

    for i, loop in enumerate(loops):
        depth = 1 + sum(
            1 for j, other in enumerate(loops)
            if i != j and loop["body"] < other["body"]
        )
        loop["depth"] = depth
    max_depth = max((loop["depth"] for loop in loops), default=0)
    if max_depth > abi.MAX_LOOP_DEPTH:
        _raise(
            loops[0]["header"],
            f"unbounded/unsupported backward loop nesting depth {max_depth} exceeds {abi.MAX_LOOP_DEPTH}",
        )

    # Dynamic instruction upper bound: each instruction is weighted by the
    # product of the bounds of every enclosing loop.
    total = 0
    for pc in range(n):
        mult = 1
        for loop in loops:
            if pc in loop["body"]:
                mult *= loop["bound"]
        total += mult
        if total > abi.MAX_FRAME_INSNS:
            _raise(pc, f"unbounded/unsupported backward loop dynamic instruction bound exceeds {abi.MAX_FRAME_INSNS}")
    return max_depth


# ---------------------------------------------------------------------------
# Semantic analysis (worklist fixpoint; supports the proven bounded loops)
# ---------------------------------------------------------------------------


def _widen_state(state: RegState) -> RegState:
    regs = tuple(
        FULL_SCALAR if isinstance(reg, Scalar) else reg for reg in state.regs
    )
    return RegState(regs, state.stack_init)


def _ctx_load(pc, state: RegState, ins: Insn, size: int, max_pkt_read: int):
    base = state.regs[ins.src]
    if base is None:
        _raise(pc, f"uninitialized base register r{ins.src}")
    if isinstance(base, Scalar):
        _raise(pc, "ctx load base must be a pointer")
    if base.kind != "ctx":
        _raise(pc, "load base is not a context pointer")
    off = ins.off
    if off < 0:
        _raise(pc, f"context load offset {off} out of bounds")
    if off < 0x40:
        if off + size > 0x40:
            _raise(pc, "context load crosses metadata/packet boundary")
        if size == 4 and off % 4 != 0:
            _raise(pc, f"context metadata W load misaligned at offset {off}")
        if size == 2 and off % 2 != 0:
            _raise(pc, f"context metadata H load misaligned at offset {off}")
    else:
        if off + size > 0x140:
            _raise(pc, f"context packet load out of bounds (off {off} size {size})")
        max_pkt_read = max(max_pkt_read, off + size - 0x40)
    return max_pkt_read


def _stack_access(pc, state: RegState, base, off: int, size: int, max_stack: int, *,
                  store: bool):
    if base is None:
        _raise(pc, "uninitialized stack base register")
    if isinstance(base, Scalar):
        _raise(pc, "stack base must be a pointer")
    if base.kind != "stack":
        _raise(pc, "stack access base is not a stack pointer")
    if off >= 0 or off < -512 or off + size > 0:
        _raise(pc, f"stack access out of bounds (off {off} size {size})")
    if size == 4 and off % 4 != 0:
        _raise(pc, f"stack W access misaligned at offset {off}")
    if size == 2 and off % 2 != 0:
        _raise(pc, f"stack H access misaligned at offset {off}")
    idx = 512 + off
    mask = ((1 << size) - 1) << idx
    if store:
        max_stack = max(max_stack, 512 + off + size)
        return max_stack, state.stack_init | mask, mask
    if (state.stack_init & mask) != mask:
        _raise(pc, "stack load reads uninitialized bytes")
    max_stack = max(max_stack, 512 + off + size)
    return max_stack, state.stack_init, mask


def _analyze(insns: list[Insn], loop_depth: int = 0) -> VerifyResult:
    n = len(insns)
    entry_regs = [None] * 11
    entry_regs[1] = PTR_CTX
    entry_regs[10] = PTR_STACK
    entry = RegState(tuple(entry_regs), 0)

    incoming: list[Optional[RegState]] = [None] * n
    incoming[0] = entry
    states_in: dict[int, RegState] = {}
    processed: list[Optional[RegState]] = [None] * n
    updates = [0] * n
    max_pkt_read = 0
    max_stack = 0
    work = deque([0])

    def add_edge(target: int, st: RegState):
        old = incoming[target]
        if old is None:
            incoming[target] = st
            work.append(target)
            return
        merged = _merge(old, st, target)
        if merged == old:
            return
        updates[target] += 1
        if updates[target] > 4:
            merged = _widen_state(merged)
        if merged != old:
            incoming[target] = merged
            work.append(target)

    while work:
        pc = work.popleft()
        state = incoming[pc]
        if state is None:
            continue
        if processed[pc] == state:
            continue
        processed[pc] = state
        states_in[pc] = state
        ins = insns[pc]
        op = ins.opcode

        if op == isa.EXIT:
            r0 = state.regs[0]
            if r0 is None:
                _raise(pc, "r0 is uninitialized at exit")
            if isinstance(r0, Pointer):
                _raise(pc, "r0 must be a scalar at exit, not a pointer")
            continue

        if op == isa.JA:
            add_edge(pc + 1 + ins.off, state)
            continue

        if op in isa.COND_OPS:
            dst = state.regs[ins.dst]
            if dst is None:
                _raise(pc, f"uninitialized register r{ins.dst} in branch")
            if isinstance(dst, Pointer):
                _raise(pc, "pointer comparison not allowed")
            rhs_const = None
            if op in isa.COND_K_OPS:
                rhs_const = ins.imm_u32
            else:
                src = state.regs[ins.src]
                if src is None:
                    _raise(pc, f"uninitialized register r{ins.src} in branch")
                if isinstance(src, Pointer):
                    _raise(pc, "pointer comparison not allowed")
                rhs_const = src.const
            cname = isa.OPCODE_COND[op]
            if cname == "jset":
                taken_state = state
                fall_state = state
            else:
                taken_scalar = _refine_scalar(dst, cname, rhs_const, True)
                fall_scalar = _refine_scalar(dst, cname, rhs_const, False)
                taken_state = state.with_reg(ins.dst, taken_scalar)
                fall_state = state.with_reg(ins.dst, fall_scalar)
            target = pc + 1 + ins.off
            add_edge(target, taken_state)
            add_edge(pc + 1, fall_state)
            continue

        if op == isa.ALU_MOV_K:
            state = state.with_reg(ins.dst, Scalar(ins.imm_u32, ins.imm_u32))
        elif op == isa.ALU_MOV_X:
            src = state.regs[ins.src]
            if src is None:
                _raise(pc, f"uninitialized source register r{ins.src}")
            state = state.with_reg(ins.dst, src)
        elif op == isa.ALU_NEG_K:
            dst = state.regs[ins.dst]
            if dst is None:
                _raise(pc, f"uninitialized register r{ins.dst}")
            if isinstance(dst, Pointer):
                _raise(pc, "pointer arithmetic not allowed")
            state = state.with_reg(ins.dst, _alu_interval("neg", dst))
        elif op in isa.ALU_K_OPS:
            dst = state.regs[ins.dst]
            if dst is None:
                _raise(pc, f"uninitialized register r{ins.dst}")
            if isinstance(dst, Pointer):
                _raise(pc, "pointer arithmetic not allowed")
            opname = {"lsh": "lsh"}.get(isa.opcode_name(op), isa.opcode_name(op))
            state = state.with_reg(
                ins.dst, _alu_interval(opname, dst, Scalar(ins.imm_u32, ins.imm_u32)))
        elif op in isa.ALU_X_OPS:
            dst = state.regs[ins.dst]
            if dst is None:
                _raise(pc, f"uninitialized register r{ins.dst}")
            if isinstance(dst, Pointer):
                _raise(pc, "pointer arithmetic not allowed")
            src = state.regs[ins.src]
            if src is None:
                _raise(pc, f"uninitialized source register r{ins.src}")
            if isinstance(src, Pointer):
                _raise(pc, "pointer arithmetic not allowed")
            state = state.with_reg(ins.dst, _alu_interval(isa.opcode_name(op), dst, src))
        elif op in isa.LDX_OPS:
            size = isa.LDX_OPS[op]
            base = state.regs[ins.src]
            if base is None:
                _raise(pc, f"uninitialized base register r{ins.src}")
            if isinstance(base, Scalar):
                _raise(pc, "load base must be a pointer")
            if base.kind == "ctx":
                max_pkt_read = _ctx_load(pc, state, ins, size, max_pkt_read)
            elif base.kind == "stack":
                max_stack, _, _ = _stack_access(pc, state, base, ins.off, size,
                                                max_stack, store=False)
            else:
                _raise(pc, "unsupported load base")
            state = state.with_reg(ins.dst, FULL_SCALAR)
        elif op in isa.STX_OPS:
            size = isa.STX_OPS[op]
            base = state.regs[ins.dst]
            if base is None:
                _raise(pc, f"uninitialized base register r{ins.dst}")
            if isinstance(base, Scalar):
                _raise(pc, "store base must be a pointer")
            if base.kind != "stack":
                _raise(pc, "store only allowed to stack")
            src = state.regs[ins.src]
            if src is None:
                _raise(pc, f"uninitialized source register r{ins.src}")
            if isinstance(src, Pointer):
                _raise(pc, "cannot store pointer on stack")
            max_stack, new_init, _ = _stack_access(
                pc, state, base, ins.off, size, max_stack, store=True)
            state = state.with_stack(new_init)
        elif op in isa.ST_OPS:
            size = isa.ST_OPS[op]
            base = state.regs[ins.dst]
            if base is None:
                _raise(pc, f"uninitialized base register r{ins.dst}")
            if isinstance(base, Scalar):
                _raise(pc, "store base must be a pointer")
            if base.kind != "stack":
                _raise(pc, "store only allowed to stack")
            max_stack, new_init, _ = _stack_access(
                pc, state, base, ins.off, size, max_stack, store=True)
            state = state.with_stack(new_init)
        else:
            _raise(pc, f"internal: unhandled opcode 0x{op:02x}")

        if op != isa.JA and op not in isa.COND_OPS and op != isa.EXIT:
            if pc + 1 >= n:
                _raise(pc, "fallthrough past end of program without exit")
            add_edge(pc + 1, state)

    for pc in range(n):
        if incoming[pc] is None:
            _raise(pc, "unreachable instruction")
        if pc not in states_in:
            states_in[pc] = incoming[pc]
    leaders = tuple(isa.basic_block_leaders(insns))
    return VerifyResult(
        insn_count=n, loop_depth=loop_depth, max_pkt_read=max_pkt_read,
        max_stack=max_stack, leaders=leaders, states_in=states_in,
        instructions=tuple(insns),
    )


def verify(program, *, max_cycles: Optional[int] = None) -> VerifyResult:
    if max_cycles is not None:
        if not isinstance(max_cycles, int) or isinstance(max_cycles, bool) or \
                not (1 <= max_cycles <= abi.MAX_CYCLES):
            raise VerifyError(f"max_cycles must be in 1..{abi.MAX_CYCLES}, got {max_cycles!r}")
    insns = _normalize(program)
    _structural_check(insns)
    loop_depth = _analyze_loops(insns)
    res = _analyze(insns, loop_depth=loop_depth)
    res.max_cycles = max_cycles
    return res


__all__ = [
    "VerifyError", "VerifyResult", "Scalar", "Pointer", "PTR_CTX", "PTR_STACK",
    "RegState", "verify",
]
