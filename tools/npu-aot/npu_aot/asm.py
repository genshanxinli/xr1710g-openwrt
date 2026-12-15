"""Mini-eBPF assembler helpers and packet header offset constants."""
from __future__ import annotations

from . import isa
from .isa import Insn

R0, R1, R2, R3, R4, R5, R6, R7, R8, R9, R10 = range(11)

# Ethernet II (packet offsets, before the +0x40 ctx packet base).
ETH_DST_OFF = 0
ETH_SRC_OFF = 6
ETH_TYPE_OFF = 12
ETH_HDR_LEN = 14

# IPv4 (fixed 20-byte header; IHL is at ETH_HDR_LEN + 0).
IPV4_VER_IHL_OFF = 14
IPV4_TOS_OFF = 15
IPV4_TOTAL_LEN_OFF = 16
IPV4_ID_OFF = 18
IPV4_FLAGS_FRAG_OFF = 20
IPV4_TTL_OFF = 22
IPV4_PROTO_OFF = 23
IPV4_CHECKSUM_OFF = 24
IPV4_SRC_OFF = 26
IPV4_DST_OFF = 30
IPV4_HDR_LEN = 20

# UDP (8-byte header after the fixed IPv4 header).
UDP_SPORT_OFF = 34
UDP_DPORT_OFF = 36
UDP_LEN_OFF = 38
UDP_CHECKSUM_OFF = 40
UDP_HDR_LEN = 8

# TCP (20-byte header after the fixed IPv4 header).
TCP_SPORT_OFF = 34
TCP_DPORT_OFF = 36
TCP_SEQ_OFF = 38
TCP_ACK_OFF = 42
TCP_DATA_OFF_OFF = 46
TCP_FLAGS_OFF = 47
TCP_WINDOW_OFF = 48
TCP_CHECKSUM_OFF = 50
TCP_URGENT_OFF = 52
TCP_HDR_LEN = 20

# Common protocol numbers / EtherTypes for readable tests and examples.
ETH_P_IPV4 = 0x0800
ETH_P_IPV6 = 0x86DD
IPPROTO_TCP = 6
IPPROTO_UDP = 17


def ctx_pkt(off: int) -> int:
    """Convert a packet-wire offset into the OP_CTX offset used by LDX."""
    return 0x40 + off


_ALU_OPCODES = {
    "add": (isa.ALU_ADD_K, isa.ALU_ADD_X),
    "sub": (isa.ALU_SUB_K, isa.ALU_SUB_X),
    "mul": (isa.ALU_MUL_K, isa.ALU_MUL_X),
    "or": (isa.ALU_OR_K, isa.ALU_OR_X),
    "and": (isa.ALU_AND_K, isa.ALU_AND_X),
    "lsh": (isa.ALU_LSH_K, isa.ALU_LSH_X),
    "rsh": (isa.ALU_RSH_K, isa.ALU_RSH_X),
    "xor": (isa.ALU_XOR_K, isa.ALU_XOR_X),
    "arsh": (isa.ALU_ARSH_K, isa.ALU_ARSH_X),
}


def mov_imm(dst: int, imm: int) -> Insn:
    return Insn(isa.ALU_MOV_K, dst=dst, imm=imm)


def mov_reg(dst: int, src: int) -> Insn:
    return Insn(isa.ALU_MOV_X, dst=dst, src=src)


def neg(dst: int) -> Insn:
    return Insn(isa.ALU_NEG_K, dst=dst, imm=0)


def alu_imm(op: str, dst: int, imm: int) -> Insn:
    return Insn(_ALU_OPCODES[op][0], dst=dst, imm=imm)


def alu_reg(op: str, dst: int, src: int) -> Insn:
    if op == "neg":
        return neg(dst)
    return Insn(_ALU_OPCODES[op][1], dst=dst, src=src)


def ldx_w(dst: int, base: int, off: int) -> Insn:
    return Insn(isa.LDXW, dst=dst, src=base, off=off)


def ldx_h(dst: int, base: int, off: int) -> Insn:
    return Insn(isa.LDXH, dst=dst, src=base, off=off)


def ldx_b(dst: int, base: int, off: int) -> Insn:
    return Insn(isa.LDXB, dst=dst, src=base, off=off)


def stx_w(base: int, src: int, off: int) -> Insn:
    return Insn(isa.STXW, dst=base, src=src, off=off)


def stx_h(base: int, src: int, off: int) -> Insn:
    return Insn(isa.STXH, dst=base, src=src, off=off)


def stx_b(base: int, src: int, off: int) -> Insn:
    return Insn(isa.STXB, dst=base, src=src, off=off)


def st_w(base: int, off: int, imm: int) -> Insn:
    return Insn(isa.STW, dst=base, off=off, imm=imm)


def st_h(base: int, off: int, imm: int) -> Insn:
    return Insn(isa.STH, dst=base, off=off, imm=imm)


def st_b(base: int, off: int, imm: int) -> Insn:
    return Insn(isa.STB, dst=base, off=off, imm=imm)


def exit_insn() -> Insn:
    return Insn(isa.EXIT)


def ja(off: int) -> Insn:
    return Insn(isa.JA, off=off)


def _cond_op(cond: str, is_reg: bool) -> int:
    opts = isa.COND_NAMES.get(cond.lower())
    if opts is None:
        raise ValueError(f"unknown branch condition: {cond}")
    return opts[1] if is_reg else opts[0]


def jump_imm(cond: str, dst: int, imm: int, off: int) -> Insn:
    return Insn(_cond_op(cond, False), dst=dst, imm=imm, off=off)


def jump_reg(cond: str, dst: int, src: int, off: int) -> Insn:
    if cond.lower() == "jset":
        return Insn(_cond_op(cond, True), dst=dst, src=src, off=off)
    return Insn(_cond_op(cond, True), dst=dst, src=src, off=off)


class Assembler:
    """Small forward-label assembler for Mini-eBPF programs.

    Labels may be forward or backward; the strict verifier decides whether a
    backward edge is acceptable (the current profile rejects all of them).
    """

    def __init__(self) -> None:
        self._insns: list[Insn | None] = []
        self._labels: dict[str, int] = {}
        self._fixups: list[tuple[int, str, str, tuple]] = []

    def __len__(self) -> int:
        return len(self._insns)

    def emit(self, insn: Insn) -> int:
        pc = len(self._insns)
        self._insns.append(insn)
        return pc

    def label(self, name: str) -> None:
        if name in self._labels:
            raise ValueError(f"duplicate label: {name}")
        self._labels[name] = len(self._insns)

    # Instruction helpers -------------------------------------------------
    def mov_imm(self, dst: int, imm: int) -> int:
        return self.emit(mov_imm(dst, imm))

    def mov_reg(self, dst: int, src: int) -> int:
        return self.emit(mov_reg(dst, src))

    def neg(self, dst: int) -> int:
        return self.emit(neg(dst))

    def alu_imm(self, op: str, dst: int, imm: int) -> int:
        return self.emit(alu_imm(op, dst, imm))

    def alu_reg(self, op: str, dst: int, src: int) -> int:
        return self.emit(alu_reg(op, dst, src))

    def ldx_w(self, dst: int, base: int, off: int) -> int:
        return self.emit(ldx_w(dst, base, off))

    def ldx_h(self, dst: int, base: int, off: int) -> int:
        return self.emit(ldx_h(dst, base, off))

    def ldx_b(self, dst: int, base: int, off: int) -> int:
        return self.emit(ldx_b(dst, base, off))

    def stx_w(self, base: int, src: int, off: int) -> int:
        return self.emit(stx_w(base, src, off))

    def stx_h(self, base: int, src: int, off: int) -> int:
        return self.emit(stx_h(base, src, off))

    def stx_b(self, base: int, src: int, off: int) -> int:
        return self.emit(stx_b(base, src, off))

    def st_w(self, base: int, off: int, imm: int) -> int:
        return self.emit(st_w(base, off, imm))

    def st_h(self, base: int, off: int, imm: int) -> int:
        return self.emit(st_h(base, off, imm))

    def st_b(self, base: int, off: int, imm: int) -> int:
        return self.emit(st_b(base, off, imm))

    def exit(self) -> int:
        return self.emit(exit_insn())

    # Label-based jumps ------------------------------------------------
    def _add_fixup(self, kind: str, target: str, fields: tuple) -> int:
        pc = len(self._insns)
        self._insns.append(None)
        self._fixups.append((pc, target, kind, fields))
        return pc

    def ja(self, target: str) -> int:
        return self._add_fixup("ja", target, ())

    def jump_imm(self, cond: str, dst: int, imm: int, target: str) -> int:
        return self._add_fixup("jump_imm", target, (cond, dst, imm))

    def jump_reg(self, cond: str, dst: int, src: int, target: str) -> int:
        return self._add_fixup("jump_reg", target, (cond, dst, src))

    def build(self) -> bytes:
        out: list[Insn] = []
        for pc, item in enumerate(self._insns):
            if item is None:
                continue
            out.append(item)
        # Resolve placeholders in-place.
        resolved: list[Insn | None] = list(self._insns)
        for pc, target, kind, fields in self._fixups:
            if target not in self._labels:
                raise ValueError(f"undefined label: {target}")
            off = self._labels[target] - (pc + 1)
            if kind == "ja":
                ins = ja(off)
            elif kind == "jump_imm":
                cond, dst, imm = fields
                ins = jump_imm(cond, dst, imm, off)
            elif kind == "jump_reg":
                cond, dst, src = fields
                ins = jump_reg(cond, dst, src, off)
            else:
                raise ValueError(f"bad fixup kind {kind}")
            resolved[pc] = ins
        if any(item is None for item in resolved):
            raise ValueError("unresolved assembler placeholder")
        return isa.encode_program([item for item in resolved if item is not None])

    def insns(self) -> list[Insn]:
        return isa.decode_program(self.build())
