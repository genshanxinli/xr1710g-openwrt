"""Mini-eBPF ISA profile v1: 8-byte instruction format, opcodes, decode/encode.

Only the 32-bit Mini-eBPF subset from r09 section 4.2 is accepted by the
verifier.  The ISA module itself decodes any 8-byte packet and provides the
opcode tables/helper predicates used by the verifier and code generator.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass

# ---------------------------------------------------------------------------
# Opcode constants
# ---------------------------------------------------------------------------
# ALU32 (class 0x04)
ALU_ADD_K = 0x04
ALU_ADD_X = 0x0C
ALU_SUB_K = 0x14
ALU_SUB_X = 0x1C
ALU_MUL_K = 0x24
ALU_MUL_X = 0x2C
ALU_DIV_K = 0x34
ALU_DIV_X = 0x3C
ALU_OR_K = 0x44
ALU_OR_X = 0x4C
ALU_AND_K = 0x54
ALU_AND_X = 0x5C
ALU_LSH_K = 0x64
ALU_LSH_X = 0x6C
ALU_RSH_K = 0x74
ALU_RSH_X = 0x7C
ALU_NEG_K = 0x84
ALU_MOD_K = 0x94
ALU_MOD_X = 0x9C
ALU_XOR_K = 0xA4
ALU_XOR_X = 0xAC
ALU_MOV_K = 0xB4
ALU_MOV_X = 0xBC
ALU_ARSH_K = 0xC4
ALU_ARSH_X = 0xCC
ALU_END_K = 0xD4

# Memory (class 0x01)
LDXW = 0x61
LDXH = 0x69
LDXB = 0x71
STW = 0x62
STH = 0x6A
STB = 0x72
STXW = 0x63
STXH = 0x6B
STXB = 0x73
LD_ABS_W = 0x20
LD_IND_W = 0x40

# Control flow (class 0x05)
JA = 0x05
JEQ_K = 0x15
JEQ_X = 0x1D
JGT_K = 0x25
JGT_X = 0x2D
JGE_K = 0x35
JGE_X = 0x3D
JSET_K = 0x45
JSET_X = 0x4D
JNE_K = 0x55
JNE_X = 0x5D
JSGT_K = 0x65
JSGT_X = 0x6D
JSGE_K = 0x75
JSGE_X = 0x7D
JLT_K = 0xA5
JLT_X = 0xAD
JLE_K = 0xB5
JLE_X = 0xBD
JSLT_K = 0xC5
JSLT_X = 0xCD
JSLE_K = 0xD5
JSLE_X = 0xDD
CALL = 0x85
EXIT = 0x95
LDDW = 0x18

# Grouped opcode sets
MOV_OPS = {ALU_MOV_K, ALU_MOV_X}
ALU_K_OPS = {ALU_ADD_K, ALU_SUB_K, ALU_MUL_K, ALU_OR_K, ALU_AND_K,
             ALU_LSH_K, ALU_RSH_K, ALU_XOR_K, ALU_ARSH_K}
ALU_X_OPS = {ALU_ADD_X, ALU_SUB_X, ALU_MUL_X, ALU_OR_X, ALU_AND_X,
             ALU_LSH_X, ALU_RSH_X, ALU_XOR_X, ALU_ARSH_X}
ALU_IMM_OPS = ALU_K_OPS | {ALU_MOV_K}
ALU_REG_OPS = ALU_X_OPS | {ALU_MOV_X}
ALU_ALL = ALU_IMM_OPS | ALU_REG_OPS | {ALU_NEG_K}

LDX_OPS = {LDXW: 4, LDXH: 2, LDXB: 1}
STX_OPS = {STXW: 4, STXH: 2, STXB: 1}
ST_OPS = {STW: 4, STH: 2, STB: 1}
LDX_SIZE = LDX_OPS
ST_SIZE = {**STX_OPS, **ST_OPS}

COND_K_OPS = {JEQ_K, JGT_K, JGE_K, JSET_K, JNE_K, JSGT_K, JSGE_K,
              JLT_K, JLE_K, JSLT_K, JSLE_K}
COND_X_OPS = {JEQ_X, JGT_X, JGE_X, JSET_X, JNE_X, JSGT_X, JSGE_X,
              JLT_X, JLE_X, JSLT_X, JSLE_X}
COND_OPS = COND_K_OPS | COND_X_OPS

COND_NAMES = {
    "jeq": (JEQ_K, JEQ_X), "jgt": (JGT_K, JGT_X), "jge": (JGE_K, JGE_X),
    "jset": (JSET_K, JSET_X), "jne": (JNE_K, JNE_X),
    "jsgt": (JSGT_K, JSGT_X), "jsge": (JSGE_K, JSGE_X),
    "jlt": (JLT_K, JLT_X), "jle": (JLE_K, JLE_X),
    "jslt": (JSLT_K, JSLT_X), "jsle": (JSLE_K, JSLE_X),
}
OPCODE_COND = {k: name for name, pair in COND_NAMES.items() for k in pair}

ALLOWED_OPCODES = (
    ALU_ALL | set(LDX_OPS) | set(STX_OPS) | set(ST_OPS) |
    {JA, EXIT} | COND_OPS
)

FORBIDDEN_NAMES = {
    0x34: "forbidden div opcode",
    0x3C: "forbidden div opcode",
    0x94: "forbidden mod opcode",
    0x9C: "forbidden mod opcode",
    0x84: None,
    0xD4: "forbidden end opcode",
    0x18: "forbidden lddw opcode",
    0x85: "forbidden call opcode",
    0x20: "forbidden ld_abs opcode",
    0x28: "forbidden ld_abs opcode",
    0x30: "forbidden ld_abs opcode",
    0x38: "forbidden ld_abs opcode",
    0x40: "forbidden ld_ind opcode",
    0x48: "forbidden ld_ind opcode",
    0x50: "forbidden ld_ind opcode",
    0x58: "forbidden ld_ind opcode",
}


def s32(value: int) -> int:
    value &= 0xFFFFFFFF
    return value - 0x100000000 if value & 0x80000000 else value


def u32(value: int) -> int:
    return value & 0xFFFFFFFF


@dataclass(frozen=True)
class Insn:
    opcode: int
    dst: int = 0
    src: int = 0
    off: int = 0
    imm: int = 0

    def encode(self) -> bytes:
        if not (0 <= self.opcode <= 0xFF):
            raise ValueError("opcode out of range")
        if not (0 <= self.dst <= 0xF and 0 <= self.src <= 0xF):
            raise ValueError("register nibble out of range")
        if not (-0x8000 <= self.off <= 0x7FFF):
            raise ValueError("off out of s16 range")
        imm = self.imm & 0xFFFFFFFF
        if imm & 0x80000000:
            imm -= 0x100000000
        regs = ((self.src & 0xF) << 4) | (self.dst & 0xF)
        return struct.pack("<BBhi", self.opcode & 0xFF, regs, self.off, imm)

    @classmethod
    def decode(cls, data: bytes) -> "Insn":
        if len(data) < 8:
            raise ValueError("truncated mini-eBPF instruction")
        opcode, regs, off, imm = struct.unpack_from("<BBhi", data, 0)
        return cls(opcode, regs & 0xF, (regs >> 4) & 0xF, off, imm)

    @property
    def imm_u32(self) -> int:
        return self.imm & 0xFFFFFFFF

    def disasm(self) -> str:
        name = opcode_name(self.opcode)
        if self.opcode == EXIT:
            return "exit"
        if self.opcode == JA:
            return f"ja {self.off:+d}"
        if self.opcode in COND_OPS:
            rhs = f"r{self.src}" if self.opcode in COND_X_OPS else f"0x{self.imm_u32:x}"
            return f"{name} r{self.dst}, {rhs}, {self.off:+d}"
        if self.opcode in MOV_OPS:
            rhs = f"r{self.src}" if self.opcode == ALU_MOV_X else f"0x{self.imm_u32:x}"
            return f"mov r{self.dst}, {rhs}"
        if self.opcode in ALU_IMM_OPS:
            return f"{name} r{self.dst}, 0x{self.imm_u32:x}"
        if self.opcode in ALU_X_OPS:
            return f"{name} r{self.dst}, r{self.src}"
        if self.opcode == ALU_NEG_K:
            return f"neg r{self.dst}"
        if self.opcode in LDX_OPS:
            size = {LDXW: "w", LDXH: "h", LDXB: "b"}[self.opcode]
            return f"ldx{size} r{self.dst}, [r{self.src}{self.off:+d}]"
        if self.opcode in STX_OPS:
            size = {STXW: "w", STXH: "h", STXB: "b"}[self.opcode]
            return f"stx{size} [r{self.dst}{self.off:+d}], r{self.src}"
        if self.opcode in ST_OPS:
            size = {STW: "w", STH: "h", STB: "b"}[self.opcode]
            return f"st{size} [r{self.dst}{self.off:+d}], 0x{self.imm_u32:x}"
        return f"unknown 0x{self.opcode:02x} dst=r{self.dst} src=r{self.src} off={self.off} imm={self.imm}"


def opcode_name(opcode: int) -> str:
    if opcode == EXIT:
        return "exit"
    if opcode == JA:
        return "ja"
    if opcode == ALU_MOV_K or opcode == ALU_MOV_X:
        return "mov"
    if opcode == ALU_ADD_K or opcode == ALU_ADD_X:
        return "add"
    if opcode == ALU_SUB_K or opcode == ALU_SUB_X:
        return "sub"
    if opcode == ALU_MUL_K or opcode == ALU_MUL_X:
        return "mul"
    if opcode == ALU_OR_K or opcode == ALU_OR_X:
        return "or"
    if opcode == ALU_AND_K or opcode == ALU_AND_X:
        return "and"
    if opcode == ALU_LSH_K or opcode == ALU_LSH_X:
        return "lsh"
    if opcode == ALU_RSH_K or opcode == ALU_RSH_X:
        return "rsh"
    if opcode == ALU_XOR_K or opcode == ALU_XOR_X:
        return "xor"
    if opcode == ALU_ARSH_K or opcode == ALU_ARSH_X:
        return "arsh"
    if opcode == ALU_NEG_K:
        return "neg"
    if opcode in COND_OPS:
        return OPCODE_COND[opcode]
    if opcode in LDX_OPS:
        return {LDXW: "ldxw", LDXH: "ldxh", LDXB: "ldxb"}[opcode]
    if opcode in STX_OPS:
        return {STXW: "stxw", STXH: "stxh", STXB: "stxb"}[opcode]
    if opcode in ST_OPS:
        return {STW: "stw", STH: "sth", STB: "stb"}[opcode]
    if opcode == LDDW:
        return "lddw"
    if opcode == CALL:
        return "call"
    if opcode in (ALU_DIV_K, ALU_DIV_X):
        return "div"
    if opcode in (ALU_MOD_K, ALU_MOD_X):
        return "mod"
    if opcode == ALU_END_K:
        return "end"
    return f"op_{opcode:02x}"


def encode_program(insns) -> bytes:
    return b"".join(insn.encode() for insn in insns)


def decode_program(data: bytes) -> list[Insn]:
    if not isinstance(data, (bytes, bytearray, memoryview)):
        raise ValueError("program must be bytes")
    data = bytes(data)
    if len(data) % 8 != 0:
        raise ValueError("program length must be a multiple of 8 bytes")
    return [Insn.decode(data[i:i + 8]) for i in range(0, len(data), 8)]


def disassemble(program) -> str:
    if isinstance(program, (bytes, bytearray, memoryview)):
        insns = decode_program(bytes(program))
    else:
        insns = list(program)
    lines = []
    for pc, ins in enumerate(insns):
        target = ""
        if ins.opcode == JA or ins.opcode in COND_OPS:
            target = f" ; -> pc {pc + 1 + ins.off}"
        lines.append(f"{pc:04d}: {ins.disasm()}{target}")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Control-flow helpers shared by verifier, codegen, and reference VM
# ---------------------------------------------------------------------------

def is_conditional(opcode: int) -> bool:
    return opcode in COND_OPS


def is_jump(opcode: int) -> bool:
    return opcode == JA or opcode in COND_OPS


def is_exit(opcode: int) -> bool:
    return opcode == EXIT


def jump_target(insn: Insn, pc: int) -> int:
    return pc + 1 + insn.off


def mem_access_size(opcode: int):
    return LDX_OPS.get(opcode, ST_SIZE.get(opcode))


def basic_block_leaders(insns) -> list[int]:
    insns = list(insns)
    n = len(insns)
    if n == 0:
        return []
    leaders = {0}
    for pc, ins in enumerate(insns):
        if ins.opcode == JA or ins.opcode in COND_OPS:
            target = pc + 1 + ins.off
            if 0 <= target < n:
                leaders.add(target)
            if pc + 1 < n:
                leaders.add(pc + 1)
        elif ins.opcode == EXIT:
            if pc + 1 < n:
                leaders.add(pc + 1)
    return sorted(leaders)


def basic_block_ranges(insns) -> list[tuple[int, int]]:
    insns = list(insns)
    leaders = basic_block_leaders(insns)
    out = []
    for i, start in enumerate(leaders):
        end = leaders[i + 1] if i + 1 < len(leaders) else len(insns)
        out.append((start, end))
    return out


def block_packet_bounds(insns) -> dict[int, int]:
    """Map each basic-block leader to its hoisted max packet end.

    The packet bytes live at ctx offset 0x40.  A value of 0 means the block
    performs no packet read.  The max end is relative to the packet start and
    equals the minimum cap_len required before the block can execute.
    """
    insns = list(insns)
    bounds: dict[int, int] = {}
    for start, end in basic_block_ranges(insns):
        max_end = 0
        for ins in insns[start:end]:
            size = LDX_OPS.get(ins.opcode)
            if size is not None and ins.off >= 0x40:
                max_end = max(max_end, ins.off + size - 0x40)
        bounds[start] = max_end
    return bounds
