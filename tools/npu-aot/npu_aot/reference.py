"""Reference Mini-eBPF interpreter (test oracle for the RV32 code generator).

The interpreter models the same block-level packet bounds check that codegen
hoists to each basic-block entry, so short-packet abort results are directly
comparable between the two execution engines.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass
from typing import Optional

from . import abi, isa
from .isa import Insn

MASK = 0xFFFFFFFF


class ReferenceError(RuntimeError):
    pass


@dataclass
class RefResult:
    action: int
    steps: int
    stack: bytes
    regs: tuple
    abort_reason: Optional[int] = None


def _s32(v: int) -> int:
    v &= MASK
    return v - 0x100000000 if v & 0x80000000 else v


def _normalize(program) -> list[Insn]:
    if hasattr(program, "build") and not isinstance(program, (bytes, bytearray, list, tuple)):
        program = program.build()
    if isinstance(program, (bytes, bytearray, memoryview)):
        return isa.decode_program(bytes(program))
    return list(program)


def _read_ctx(ctx: bytes, off: int, size: int) -> int:
    return int.from_bytes(ctx[off:off + size], "little")


def _read_stack(stack: bytearray, off: int, size: int) -> int:
    idx = 512 + off
    return int.from_bytes(stack[idx:idx + size], "little")


def run_reference(program, ctx: bytes, *, max_steps: int = 10000) -> RefResult:
    insns = _normalize(program)
    ctx = bytes(ctx)
    if len(ctx) < abi.OP_CTX_SIZE:
        raise ReferenceError("context is shorter than op_pkt_ctx")
    cap_len = struct.unpack_from("<I", ctx, 4)[0]
    block_bounds = isa.block_packet_bounds(insns)
    regs = [0] * 11
    regs[1] = abi.CTX_ADDR
    regs[10] = abi.STACK_TOP
    stack = bytearray(512)
    pc = 0
    steps = 0
    n = len(insns)

    def abort_bounds():
        return RefResult(abi.action_fallback(abi.ABORT_BOUNDS), steps,
                         bytes(stack), tuple(regs), abi.ABORT_BOUNDS)

    while True:
        if pc < 0 or pc >= n:
            raise ReferenceError(f"pc {pc} out of range")
        if pc in block_bounds and block_bounds[pc] > 0 and cap_len < block_bounds[pc]:
            return abort_bounds()
        if steps >= max_steps:
            raise ReferenceError("reference step limit exceeded")
        ins = insns[pc]
        op = ins.opcode
        steps += 1
        next_pc = pc + 1

        if op == isa.EXIT:
            return RefResult(regs[0] & MASK, steps, bytes(stack), tuple(regs))
        if op == isa.JA:
            next_pc = pc + 1 + ins.off
        elif op in isa.COND_OPS:
            dst = regs[ins.dst] & MASK
            rhs = (ins.imm_u32 if op in isa.COND_K_OPS else regs[ins.src] & MASK)
            cond = isa.OPCODE_COND[op]
            if cond == "jeq":
                take = dst == rhs
            elif cond == "jne":
                take = dst != rhs
            elif cond == "jgt":
                take = dst > rhs
            elif cond == "jge":
                take = dst >= rhs
            elif cond == "jlt":
                take = dst < rhs
            elif cond == "jle":
                take = dst <= rhs
            elif cond == "jsgt":
                take = _s32(dst) > _s32(rhs)
            elif cond == "jsge":
                take = _s32(dst) >= _s32(rhs)
            elif cond == "jslt":
                take = _s32(dst) < _s32(rhs)
            elif cond == "jsle":
                take = _s32(dst) <= _s32(rhs)
            elif cond == "jset":
                take = (dst & rhs) != 0
            else:
                raise ReferenceError(f"bad condition {cond}")
            if take:
                next_pc = pc + 1 + ins.off
        elif op == isa.ALU_MOV_K:
            regs[ins.dst] = ins.imm_u32
        elif op == isa.ALU_MOV_X:
            regs[ins.dst] = regs[ins.src] & MASK
        elif op == isa.ALU_NEG_K:
            regs[ins.dst] = (-regs[ins.dst]) & MASK
        elif op in isa.ALU_K_OPS or op in isa.ALU_X_OPS:
            if op in isa.ALU_K_OPS:
                a = regs[ins.dst] & MASK
                b = ins.imm_u32
            else:
                a = regs[ins.dst] & MASK
                b = regs[ins.src] & MASK
            name = isa.opcode_name(op)
            if name == "add":
                v = (a + b) & MASK
            elif name == "sub":
                v = (a - b) & MASK
            elif name == "mul":
                v = (a * b) & MASK
            elif name == "or":
                v = a | b
            elif name == "and":
                v = a & b
            elif name == "xor":
                v = a ^ b
            elif name == "lsh":
                v = (a << (b & 31)) & MASK
            elif name == "rsh":
                v = a >> (b & 31)
            elif name == "arsh":
                v = (_s32(a) >> (b & 31)) & MASK
            else:
                raise ReferenceError(f"bad ALU op {name}")
            regs[ins.dst] = v
        elif op in isa.LDX_OPS:
            size = isa.LDX_OPS[op]
            base = regs[ins.src] & MASK
            val = 0
            if base == abi.CTX_ADDR:
                off = ins.off
                if off >= 0x40:
                    pkt_end = off + size - 0x40
                    if pkt_end > cap_len:
                        return abort_bounds()
                val = _read_ctx(ctx, off, size)
            elif base == abi.STACK_TOP:
                val = _read_stack(stack, ins.off, size)
            else:
                raise ReferenceError(f"load from unsupported base 0x{base:08x}")
            regs[ins.dst] = val & MASK
        elif op in isa.STX_OPS or op in isa.ST_OPS:
            size = isa.STX_OPS.get(op, isa.ST_OPS.get(op))
            base = regs[ins.dst] & MASK
            if base != abi.STACK_TOP:
                raise ReferenceError(f"store to unsupported base 0x{base:08x}")
            idx = 512 + ins.off
            val = (regs[ins.src] & MASK) if op in isa.STX_OPS else ins.imm_u32
            stack[idx:idx + size] = (val & ((1 << (size * 8)) - 1)).to_bytes(size, "little")
        else:
            raise ReferenceError(f"unsupported opcode 0x{op:02x}")
        pc = next_pc


__all__ = ["RefResult", "ReferenceError", "run_reference"]
