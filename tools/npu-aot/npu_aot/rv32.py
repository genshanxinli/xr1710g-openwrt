"""RV32IM machine-code encoder/decoder used by the AOT compiler.

Only 32-bit instructions are emitted (no C extension).  The encoder is
dependency-free and deterministic; decoder validation is used to prove the
generated stream contains only the allowed RV32IM subset.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass

# Register numbers (RISC-V ABI names)
ZERO = 0
RA = 1
SP = 2
GP = 3
TP = 4
T0 = 5
T1 = 6
T2 = 7
S0 = 8
S1 = 9
A0 = 10
A1 = 11
A2 = 12
A3 = 13
A4 = 14
A5 = 15
A6 = 16
A7 = 17
S2 = 18
S3 = 19
S4 = 20
S5 = 21
S6 = 22
S7 = 23
S8 = 24
S9 = 25
S10 = 26
S11 = 27
T3 = 28
T4 = 29
T5 = 30
T6 = 31

REG_NAMES = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2",
    "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5",
    "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7",
    "s8", "s9", "s10", "s11", "t3", "t4", "t5", "t6",
]

# eBPF r0..r10 -> RV32 s0..s10
BPF_TO_RV = [S0, S1, S2, S3, S4, S5, S6, S7, S8, S9, S10]


def s32(value: int) -> int:
    value &= 0xFFFFFFFF
    return value - 0x100000000 if value & 0x80000000 else value


def u32(value: int) -> int:
    return value & 0xFFFFFFFF


def _reg(r: int) -> int:
    if not (0 <= r <= 31):
        raise ValueError(f"register out of range: {r}")
    return r


def _imm12(imm: int) -> int:
    if not (-2048 <= imm <= 2047):
        raise ValueError(f"12-bit signed immediate out of range: {imm}")
    return imm & 0xFFF


def _r(funct7: int, rs2: int, rs1: int, funct3: int, rd: int, opcode: int) -> int:
    return (((funct7 & 0x7F) << 25) | (_reg(rs2) << 20) | (_reg(rs1) << 15) |
            ((funct3 & 7) << 12) | (_reg(rd) << 7) | (opcode & 0x7F))


def _i(imm: int, rs1: int, funct3: int, rd: int, opcode: int, *, raw: bool = False) -> int:
    imm_bits = (imm & 0xFFF) if raw else _imm12(imm)
    return ((imm_bits << 20) | (_reg(rs1) << 15) | ((funct3 & 7) << 12) |
            (_reg(rd) << 7) | (opcode & 0x7F))


def _s(imm: int, rs2: int, rs1: int, funct3: int, opcode: int) -> int:
    if not (-2048 <= imm <= 2047):
        raise ValueError(f"store immediate out of range: {imm}")
    u = imm & 0xFFF
    return ((((u >> 5) & 0x7F) << 25) | (_reg(rs2) << 20) | (_reg(rs1) << 15) |
            ((funct3 & 7) << 12) | ((u & 0x1F) << 7) | (opcode & 0x7F))


def _b(imm: int, rs2: int, rs1: int, funct3: int, opcode: int = 0x63) -> int:
    if imm & 1:
        raise ValueError("branch offset must be 2-byte aligned")
    if not (-4096 <= imm <= 4094):
        raise ValueError(f"branch offset out of range: {imm}")
    u = imm & 0x1FFF
    return ((((u >> 12) & 1) << 31) | (((u >> 5) & 0x3F) << 25) |
            (_reg(rs2) << 20) | (_reg(rs1) << 15) | ((funct3 & 7) << 12) |
            (((u >> 1) & 0xF) << 8) | (((u >> 11) & 1) << 7) | (opcode & 0x7F))


def _j(imm: int, rd: int, opcode: int = 0x6F) -> int:
    if imm & 1:
        raise ValueError("jal offset must be 2-byte aligned")
    if not (-1048576 <= imm <= 1048574):
        raise ValueError(f"jal offset out of range: {imm}")
    u = imm & 0x1FFFFF
    return ((((u >> 20) & 1) << 31) | (((u >> 1) & 0x3FF) << 21) |
            (((u >> 11) & 1) << 20) | (((u >> 12) & 0xFF) << 12) |
            (_reg(rd) << 7) | (opcode & 0x7F))


def _u(imm20: int, rd: int, opcode: int) -> int:
    return (((imm20 & 0xFFFFF) << 12) | (_reg(rd) << 7) | (opcode & 0x7F))


# ---------------------------------------------------------------------------
# Base RV32I / M instruction encoders
# ---------------------------------------------------------------------------
def lui(rd: int, imm20: int) -> int:
    return _u(imm20, rd, 0x37)


def auipc(rd: int, imm20: int) -> int:
    return _u(imm20, rd, 0x17)


def jal(rd: int, offset: int) -> int:
    return _j(offset, rd)


def jalr(rd: int, rs1: int, imm: int = 0) -> int:
    return _i(imm, rs1, 0, rd, 0x67)


def ret() -> int:
    return jalr(ZERO, RA, 0)


def addi(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 0, rd, 0x13)


def slti(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 2, rd, 0x13)


def sltiu(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 3, rd, 0x13)


def xori(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 4, rd, 0x13)


def ori(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 6, rd, 0x13)


def andi(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 7, rd, 0x13)


def slli(rd: int, rs1: int, shamt: int) -> int:
    return _i(shamt & 0x1F, rs1, 1, rd, 0x13, raw=True)


def srli(rd: int, rs1: int, shamt: int) -> int:
    return _i(shamt & 0x1F, rs1, 5, rd, 0x13, raw=True)


def srai(rd: int, rs1: int, shamt: int) -> int:
    return _i((0x20 << 5) | (shamt & 0x1F), rs1, 5, rd, 0x13, raw=True)


def add(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 0, rd, 0x33)


def sub(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x20, rs2, rs1, 0, rd, 0x33)


def sll(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 1, rd, 0x33)


def slt(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 2, rd, 0x33)


def sltu(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 3, rd, 0x33)


def xor(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 4, rd, 0x33)


def srl(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 5, rd, 0x33)


def sra(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x20, rs2, rs1, 5, rd, 0x33)


def or_(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 6, rd, 0x33)


def and_(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x00, rs2, rs1, 7, rd, 0x33)


def mul(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 0, rd, 0x33)


def mulh(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 1, rd, 0x33)


def mulhsu(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 2, rd, 0x33)


def mulhu(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 3, rd, 0x33)


def div(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 4, rd, 0x33)


def divu(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 5, rd, 0x33)


def rem(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 6, rd, 0x33)


def remu(rd: int, rs1: int, rs2: int) -> int:
    return _r(0x01, rs2, rs1, 7, rd, 0x33)


def lb(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 0, rd, 0x03)


def lh(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 1, rd, 0x03)


def lw(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 2, rd, 0x03)


def lbu(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 4, rd, 0x03)


def lhu(rd: int, rs1: int, imm: int) -> int:
    return _i(imm, rs1, 5, rd, 0x03)


def sb(rs2: int, rs1: int, imm: int) -> int:
    return _s(imm, rs2, rs1, 0, 0x23)


def sh(rs2: int, rs1: int, imm: int) -> int:
    return _s(imm, rs2, rs1, 1, 0x23)


def sw(rs2: int, rs1: int, imm: int) -> int:
    return _s(imm, rs2, rs1, 2, 0x23)


def store(funct3: int, rs2: int, rs1: int, imm: int) -> int:
    """Generic S-type helper (funct3: 0=sb, 1=sh, 2=sw)."""
    if funct3 not in (0, 1, 2):
        raise ValueError(f"unsupported store funct3 {funct3}")
    return _s(imm, rs2, rs1, funct3, 0x23)


def load(funct3: int, rd: int, rs1: int, imm: int) -> int:
    """Generic I-type load helper (lw/lbu/lhu/lb/lh)."""
    if funct3 not in (0, 1, 2, 4, 5):
        raise ValueError(f"unsupported load funct3 {funct3}")
    return _i(imm, rs1, funct3, rd, 0x03)


def beq(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 0)


def bne(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 1)


def blt(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 4)


def bge(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 5)


def bltu(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 6)


def bgeu(rs1: int, rs2: int, offset: int) -> int:
    return _b(offset, rs2, rs1, 7)


def mv(rd: int, rs: int) -> int:
    return addi(rd, rs, 0)


def nop() -> int:
    return addi(ZERO, ZERO, 0)


def csrr(rd: int, csr: int) -> int:
    # csrrs rd, csr, x0
    return (((csr & 0xFFF) << 20) | (0 << 15) | (2 << 12) |
            (_reg(rd) << 7) | 0x73)


def li(rd: int, value: int) -> list[int]:
    """Materialize a 32-bit value into rd as 1 or 2 instructions."""
    value = value & 0xFFFFFFFF
    sv = s32(value)
    if -2048 <= sv <= 2047:
        return [addi(rd, ZERO, sv)]
    hi20 = ((value + 0x800) >> 12) & 0xFFFFF
    lo12 = value & 0xFFF
    if lo12 >= 0x800:
        lo12 -= 0x1000
    return [lui(rd, hi20), addi(rd, rd, lo12)]


# ---------------------------------------------------------------------------
# Decoding / disassembly / validation
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class Decoded:
    mnemonic: str
    rd: int = 0
    rs1: int = 0
    rs2: int = 0
    imm: int = 0
    csr: int = 0
    word: int = 0


def _sext(value: int, bits: int) -> int:
    sign = 1 << (bits - 1)
    return (value & (sign - 1)) - (value & sign)


def decode_word(word: int) -> Decoded:
    word &= 0xFFFFFFFF
    opcode = word & 0x7F
    rd = (word >> 7) & 0x1F
    funct3 = (word >> 12) & 7
    rs1 = (word >> 15) & 0x1F
    rs2 = (word >> 20) & 0x1F
    funct7 = (word >> 25) & 0x7F

    if opcode == 0x37:
        return Decoded("lui", rd=rd, imm=(word >> 12) & 0xFFFFF, word=word)
    if opcode == 0x17:
        return Decoded("auipc", rd=rd, imm=(word >> 12) & 0xFFFFF, word=word)
    if opcode == 0x6F:
        imm = (((word >> 31) & 1) << 20) | (((word >> 12) & 0xFF) << 12) | \
              (((word >> 20) & 1) << 11) | (((word >> 21) & 0x3FF) << 1)
        return Decoded("jal", rd=rd, imm=_sext(imm, 21), word=word)
    if opcode == 0x67:
        if funct3 != 0:
            raise ValueError(f"illegal jalr funct3 {funct3}")
        return Decoded("jalr", rd=rd, rs1=rs1, imm=_sext((word >> 20) & 0xFFF, 12), word=word)
    if opcode == 0x63:
        imm = (((word >> 31) & 1) << 12) | (((word >> 7) & 1) << 11) | \
              (((word >> 25) & 0x3F) << 5) | (((word >> 8) & 0xF) << 1)
        imm = _sext(imm, 13)
        names = {0: "beq", 1: "bne", 4: "blt", 5: "bge", 6: "bltu", 7: "bgeu"}
        if funct3 not in names:
            raise ValueError(f"illegal branch funct3 {funct3}")
        return Decoded(names[funct3], rs1=rs1, rs2=rs2, imm=imm, word=word)
    if opcode == 0x03:
        names = {0: "lb", 1: "lh", 2: "lw", 4: "lbu", 5: "lhu"}
        if funct3 not in names:
            raise ValueError(f"illegal load funct3 {funct3}")
        return Decoded(names[funct3], rd=rd, rs1=rs1,
                       imm=_sext((word >> 20) & 0xFFF, 12), word=word)
    if opcode == 0x23:
        names = {0: "sb", 1: "sh", 2: "sw"}
        if funct3 not in names:
            raise ValueError(f"illegal store funct3 {funct3}")
        u = (((word >> 25) & 0x7F) << 5) | ((word >> 7) & 0x1F)
        return Decoded(names[funct3], rs1=rs1, rs2=rs2, imm=_sext(u, 12), word=word)
    if opcode == 0x13:
        imm = _sext((word >> 20) & 0xFFF, 12)
        if funct3 == 0:
            return Decoded("addi", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 2:
            return Decoded("slti", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 3:
            return Decoded("sltiu", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 4:
            return Decoded("xori", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 6:
            return Decoded("ori", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 7:
            return Decoded("andi", rd=rd, rs1=rs1, imm=imm, word=word)
        if funct3 == 1 and funct7 == 0:
            return Decoded("slli", rd=rd, rs1=rs1, imm=(word >> 20) & 0x1F, word=word)
        if funct3 == 5 and funct7 == 0:
            return Decoded("srli", rd=rd, rs1=rs1, imm=(word >> 20) & 0x1F, word=word)
        if funct3 == 5 and funct7 == 0x20:
            return Decoded("srai", rd=rd, rs1=rs1, imm=(word >> 20) & 0x1F, word=word)
        raise ValueError(f"illegal op-imm word 0x{word:08x}")
    if opcode == 0x33:
        table = {
            (0x00, 0): "add", (0x20, 0): "sub", (0x00, 1): "sll",
            (0x00, 2): "slt", (0x00, 3): "sltu", (0x00, 4): "xor",
            (0x00, 5): "srl", (0x20, 5): "sra", (0x00, 6): "or",
            (0x00, 7): "and", (0x01, 0): "mul", (0x01, 1): "mulh",
            (0x01, 2): "mulhsu", (0x01, 3): "mulhu", (0x01, 4): "div",
            (0x01, 5): "divu", (0x01, 6): "rem", (0x01, 7): "remu",
        }
        name = table.get((funct7, funct3))
        if name is None:
            raise ValueError(f"illegal op word 0x{word:08x}")
        return Decoded(name, rd=rd, rs1=rs1, rs2=rs2, word=word)
    if opcode == 0x73:
        csr = (word >> 20) & 0xFFF
        if funct3 == 2 and rs1 == 0:
            return Decoded("csrr", rd=rd, csr=csr, word=word)
        if funct3 == 0 and word == 0x00000073:
            return Decoded("ecall", word=word)
        if funct3 == 0 and word == 0x00100073:
            return Decoded("ebreak", word=word)
        if funct3 == 0 and word == 0x10500073:
            return Decoded("wfi", word=word)
        # CSR read/write variants are intentionally not in the allowed subset.
        return Decoded("system", rd=rd, rs1=rs1, csr=csr, word=word)
    if opcode == 0x0F:
        return Decoded("fence", word=word)
    raise ValueError(f"illegal RV32 instruction 0x{word:08x}")


def _fmt_reg(r: int) -> str:
    return REG_NAMES[r] if 0 <= r <= 31 else f"x{r}"


def disasm_word(word: int, pc: int | None = None) -> str:
    d = decode_word(word)
    m = d.mnemonic
    if m == "lui":
        text = f"lui {_fmt_reg(d.rd)}, 0x{d.imm:x}"
    elif m == "auipc":
        text = f"auipc {_fmt_reg(d.rd)}, 0x{d.imm:x}"
    elif m == "jal":
        text = f"jal {_fmt_reg(d.rd)}, {d.imm:+d}"
    elif m == "jalr":
        if d.rd == 0 and d.rs1 == 1 and d.imm == 0:
            text = "ret"
        else:
            text = f"jalr {_fmt_reg(d.rd)}, {d.imm}({_fmt_reg(d.rs1)})"
    elif m in ("beq", "bne", "blt", "bge", "bltu", "bgeu"):
        text = f"{m} {_fmt_reg(d.rs1)}, {_fmt_reg(d.rs2)}, {d.imm:+d}"
    elif m in ("lb", "lh", "lw", "lbu", "lhu"):
        text = f"{m} {_fmt_reg(d.rd)}, {d.imm}({_fmt_reg(d.rs1)})"
    elif m in ("sb", "sh", "sw"):
        text = f"{m} {_fmt_reg(d.rs2)}, {d.imm}({_fmt_reg(d.rs1)})"
    elif m == "csrr":
        csr_name = "mcycle" if d.csr == 0xB00 else f"0x{d.csr:x}"
        text = f"csrr {_fmt_reg(d.rd)}, {csr_name}"
    elif m in ("addi", "slti", "sltiu", "xori", "ori", "andi"):
        text = f"{m} {_fmt_reg(d.rd)}, {_fmt_reg(d.rs1)}, {d.imm}"
    elif m in ("slli", "srli", "srai"):
        text = f"{m} {_fmt_reg(d.rd)}, {_fmt_reg(d.rs1)}, {d.imm}"
    elif m in ("add", "sub", "sll", "slt", "sltu", "xor", "srl", "sra", "or", "and",
               "mul", "mulh", "mulhsu", "mulhu", "div", "divu", "rem", "remu"):
        text = f"{m} {_fmt_reg(d.rd)}, {_fmt_reg(d.rs1)}, {_fmt_reg(d.rs2)}"
    else:
        text = m
    if pc is not None:
        return f"{pc:08x}: {text}"
    return text


_ALLOWED_MNEMONICS = {
    "lui", "addi", "slti", "sltiu", "xori", "ori", "andi", "slli", "srli", "srai",
    "add", "sub", "sll", "slt", "sltu", "xor", "srl", "sra", "or", "and", "mul",
    "lb", "lh", "lw", "lbu", "lhu", "sb", "sh", "sw",
    "beq", "bne", "blt", "bge", "bltu", "bgeu", "jal", "jalr", "csrr",
}

_PROTECTED_REGS = {RA, SP, GP, TP}


def check_allowed_code(code: bytes) -> list[Decoded]:
    """Validate generated RV32 code against the AOT whitelist.

    Raises ValueError for forbidden system instructions, div/rem, writes to
    ra/sp/gp/tp, non-ret JALR, non-mcycle CSR access, or out-of-range branch
    targets.
    """
    if len(code) % 4 != 0:
        raise ValueError("RV32 code length must be a multiple of 4")
    decoded: list[Decoded] = []
    for idx in range(0, len(code), 4):
        word = struct.unpack_from("<I", code, idx)[0]
        d = decode_word(word)
        if d.mnemonic not in _ALLOWED_MNEMONICS:
            raise ValueError(f"forbidden RV32 instruction {d.mnemonic} at +0x{idx:x}")
        if d.mnemonic == "jalr":
            if not (d.rd == 0 and d.rs1 == RA and d.imm == 0):
                raise ValueError("only ret (jalr x0,0(ra)) is allowed")
        elif d.mnemonic == "csrr":
            if d.csr != 0xB00 or d.mnemonic != "csrr":
                raise ValueError("only csrr rd, mcycle is allowed")
        else:
            if d.mnemonic in ("beq", "bne", "blt", "bge", "bltu", "bgeu"):
                target = idx + d.imm
                if target < 0 or target >= len(code) or target % 4 != 0:
                    raise ValueError(f"branch target outside code at +0x{idx:x}")
            if d.mnemonic == "jal":
                target = idx + d.imm
                if target < 0 or target >= len(code) or target % 4 != 0:
                    raise ValueError(f"jal target outside code at +0x{idx:x}")
            if d.mnemonic in ("sb", "sh", "sw", "beq", "bne", "blt", "bge", "bltu", "bgeu"):
                if d.rd in _PROTECTED_REGS:
                    raise ValueError("cannot write protected register")
            elif d.rd in _PROTECTED_REGS:
                raise ValueError(f"cannot write protected register {_fmt_reg(d.rd)}")
        decoded.append(d)
    return decoded
