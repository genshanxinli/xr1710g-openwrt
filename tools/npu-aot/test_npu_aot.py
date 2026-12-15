#!/usr/bin/env python3
"""Unit, golden disassembly, ABI and RV32 execution tests for npu-aot.

Run with:
    python3 -m unittest discover -s tools/npu-aot -v
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from npu_aot import abi, asm, codegen, container, isa, reference, rv32, rv32sim, verifier
from npu_aot.asm import Assembler
from npu_aot.verifier import VerifyError
from npu_aot.codegen import CompileError
from npu_aot.container import SlotError


# ---------------------------------------------------------------------------
# Packet / program fixtures
# ---------------------------------------------------------------------------

def ipv4_packet(*, proto=6, dport=443, sport=12345, eth_type=0x0800,
                payload=b"", ihl=5) -> bytes:
    eth = b"\x00\x11\x22\x33\x44\x55\x66\x77\x88\x99\xaa\xbb" + struct.pack(">H", eth_type)
    total_len = 14 + 20 + 20 + len(payload) if proto == 6 else 14 + 20 + 8 + len(payload)
    ip = struct.pack(
        "!BBHHHBBH4s4s",
        (4 << 4) | (ihl & 0xF), 0, total_len, 0x1234, 0, 64, proto, 0,
        bytes((10, 0, 0, 1)), bytes((10, 0, 0, 2)),
    )
    if proto == 6:
        l4 = struct.pack("!HHIIBBHHH", sport, dport, 1, 0, 0x50, 0x02, 64240, 0, 0)
    else:
        l4 = struct.pack("!HHHH", sport, dport, 8 + len(payload), 0)
    return eth + ip + l4 + payload


def ether_program() -> bytes:
    a = Assembler()
    # EtherType is network byte order; the Mini-eBPF profile has no END
    # opcode, so assemble the BE16 value from two bytes.
    a.ldx_b(2, 1, 0x40 + asm.ETH_TYPE_OFF)
    a.ldx_b(5, 1, 0x40 + asm.ETH_TYPE_OFF + 1)
    a.alu_imm("lsh", 2, 8)
    a.alu_reg("or", 2, 5)
    a.jump_imm("jne", 2, 0x0800, "drop")
    a.mov_imm(0, abi.ACT_PASS)
    a.exit()
    a.label("drop")
    a.mov_imm(0, abi.ACT_DROP)
    a.exit()
    return a.build()


def tcp_redirect_program() -> bytes:
    a = Assembler()
    a.ldx_b(2, 1, 0x40 + asm.ETH_TYPE_OFF)
    a.ldx_b(5, 1, 0x40 + asm.ETH_TYPE_OFF + 1)
    a.alu_imm("lsh", 2, 8)
    a.alu_reg("or", 2, 5)
    a.jump_imm("jne", 2, 0x0800, "pass")
    a.ldx_b(3, 1, 0x40 + asm.IPV4_PROTO_OFF)
    a.jump_imm("jne", 3, 6, "pass")
    a.ldx_b(4, 1, 0x40 + asm.TCP_DPORT_OFF)
    a.ldx_b(6, 1, 0x40 + asm.TCP_DPORT_OFF + 1)
    a.alu_imm("lsh", 4, 8)
    a.alu_reg("or", 4, 6)
    a.jump_imm("jne", 4, 443, "pass")
    a.mov_imm(0, abi.action_redirect(3))
    a.exit()
    a.label("pass")
    a.mov_imm(0, abi.ACT_PASS)
    a.exit()
    return a.build()


def udp_mark_program() -> bytes:
    a = Assembler()
    # Deliberately read an unaligned IPv4 word at packet offset 14 (ctx 0x4e)
    # and keep only the version/IHL byte.
    a.ldx_w(5, 1, 0x40 + 14)
    a.alu_imm("and", 5, 0xFF)
    a.jump_imm("jne", 5, 0x45, "drop")
    a.ldx_b(2, 1, 0x40 + asm.ETH_TYPE_OFF)
    a.ldx_b(6, 1, 0x40 + asm.ETH_TYPE_OFF + 1)
    a.alu_imm("lsh", 2, 8)
    a.alu_reg("or", 2, 6)
    a.jump_imm("jne", 2, 0x0800, "drop")
    a.ldx_b(3, 1, 0x40 + asm.IPV4_PROTO_OFF)
    a.jump_imm("jne", 3, 17, "drop")
    a.ldx_b(4, 1, 0x40 + asm.UDP_DPORT_OFF)
    a.ldx_b(6, 1, 0x40 + asm.UDP_DPORT_OFF + 1)
    a.alu_imm("lsh", 4, 8)
    a.alu_reg("or", 4, 6)
    a.jump_imm("jne", 4, 53, "drop")
    a.mov_imm(0, abi.action_mark(0x1234))
    a.exit()
    a.label("drop")
    a.mov_imm(0, abi.ACT_DROP)
    a.exit()
    return a.build()


def stack_program() -> bytes:
    a = Assembler()
    a.mov_imm(2, 0x11223344)
    a.stx_w(10, 2, -4)
    a.ldx_w(3, 10, -4)
    a.st_h(10, -8, 0xBEEF)
    a.ldx_h(4, 10, -8)
    a.alu_reg("add", 3, 4)
    a.mov_imm(5, 0x30000000)
    a.alu_reg("or", 3, 5)
    a.mov_reg(0, 3)
    a.exit()
    return a.build()


def merge_stack_program() -> bytes:
    a = Assembler()
    a.ldx_b(2, 1, 0x40 + asm.ETH_TYPE_OFF)
    a.ldx_b(6, 1, 0x40 + asm.ETH_TYPE_OFF + 1)
    a.alu_imm("lsh", 2, 8)
    a.alu_reg("or", 2, 6)
    a.jump_imm("jne", 2, 0x0800, "other")
    a.mov_imm(3, abi.ACT_PASS)
    a.stx_w(10, 3, -8)
    a.ja("join")
    a.label("other")
    a.mov_imm(3, abi.ACT_DROP)
    a.stx_w(10, 3, -8)
    a.label("join")
    a.ldx_w(4, 10, -8)
    a.mov_reg(0, 4)
    a.exit()
    return a.build()


def alu_mark_program() -> bytes:
    a = Assembler()
    a.mov_imm(2, 0x1234)
    a.mov_imm(3, 0x00FF)
    a.alu_reg("and", 2, 3)
    a.alu_imm("or", 2, 0x1200)
    a.mov_imm(4, 0x30000000)
    a.alu_reg("or", 2, 4)
    a.mov_reg(0, 2)
    a.exit()
    return a.build()


def raw_program(insns) -> bytes:
    return isa.encode_program(insns)


def expect_verifier_error(testcase, program, needle: str, **kwargs):
    with testcase.assertRaises(VerifyError) as cm:
        verifier.verify(program, **kwargs)
    if needle:
        testcase.assertIn(needle.lower(), str(cm.exception).lower())


# ---------------------------------------------------------------------------
# ISA / assembler
# ---------------------------------------------------------------------------

class TestISA(unittest.TestCase):
    def test_encode_decode_roundtrip_all_fields(self):
        insns = [
            isa.Insn(0xBC, dst=3, src=10, imm=0),
            isa.Insn(0x61, dst=2, src=1, off=0x4C, imm=0),
            isa.Insn(0x63, dst=1, src=4, off=-8, imm=0),
            isa.Insn(0xB4, dst=0, src=0, off=0, imm=-1),
            isa.Insn(0x05, dst=0, src=0, off=4, imm=0),
            isa.Insn(0x95, dst=0, src=0, off=0, imm=0),
        ]
        raw = isa.encode_program(insns)
        self.assertEqual(len(raw), 8 * len(insns))
        decoded = isa.decode_program(raw)
        self.assertEqual(decoded, insns)
        self.assertEqual(decoded[3].imm, -1)
        self.assertEqual(decoded[3].imm_u32, 0xFFFFFFFF)
        self.assertEqual(decoded[1].off, 0x4C)

    def test_nibbles_and_sign_extension(self):
        # bytes: opcode=b4, regs=(src<<4)|dst = 0x7a, off=-2 (fe ff), imm=-123456
        raw = struct.pack("<BBhi", 0xB4, 0x7A, -2, -123456)
        ins = isa.Insn.decode(raw)
        self.assertEqual(ins.dst, 0xA)
        self.assertEqual(ins.src, 7)
        self.assertEqual(ins.off, -2)
        self.assertEqual(ins.imm, -123456)
        self.assertEqual(ins.imm_u32, (-123456) & 0xFFFFFFFF)

    def test_decode_program_rejects_bad_alignment(self):
        with self.assertRaises(ValueError):
            isa.decode_program(b"\x95" * 7)

    def test_disasm_mentions_opcode_and_registers(self):
        text = isa.Insn(0xBC, dst=2, src=1).disasm()
        self.assertIn("r2", text)
        self.assertIn("r1", text)

    def test_assembler_forward_label_resolution(self):
        a = Assembler()
        a.ja("end")
        a.mov_imm(0, 0)
        a.label("end")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        raw = a.build()
        ins = isa.decode_program(raw)
        self.assertEqual(ins[0].opcode, 0x05)
        self.assertEqual(ins[0].off, 1)  # pc 0 -> target pc 2
        self.assertEqual(ins[2].imm_u32, abi.ACT_PASS)


# ---------------------------------------------------------------------------
# Verifier positive cases
# ---------------------------------------------------------------------------

class TestVerifierPositive(unittest.TestCase):
    def test_minimal_pass(self):
        raw = raw_program([asm.mov_imm(0, abi.ACT_PASS), asm.exit_insn()])
        res = verifier.verify(raw)
        self.assertEqual(res.insn_count, 2)
        self.assertEqual(res.loop_depth, 0)
        self.assertEqual(res.max_pkt_read, 0)
        self.assertEqual(res.max_stack, 0)
        self.assertEqual(res.leaders, (0,))

    def test_ethertype_branch_and_max_pkt_read(self):
        res = verifier.verify(ether_program())
        self.assertEqual(res.max_pkt_read, 14)
        self.assertEqual(res.loop_depth, 0)

    def test_ipv4_tcp_udp_header_offsets(self):
        res = verifier.verify(tcp_redirect_program())
        self.assertEqual(res.max_pkt_read, 14 + 20 + 4)
        res = verifier.verify(udp_mark_program())
        self.assertEqual(res.max_pkt_read, 14 + 20 + 4)

    def test_metadata_read_needs_no_pkt_bound(self):
        a = Assembler()
        a.ldx_w(2, 1, 0x04)  # cap_len metadata
        a.jump_imm("jgt", 2, 64, "big")
        a.mov_imm(0, abi.ACT_DROP)
        a.exit()
        a.label("big")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        res = verifier.verify(a.build())
        self.assertEqual(res.max_pkt_read, 0)

    def test_pointer_copy_ctx_and_stack(self):
        a = Assembler()
        a.mov_reg(6, 1)
        a.mov_reg(7, 10)
        a.ldx_b(2, 6, 0x40 + 0)
        a.stx_b(7, 2, -1)
        a.ldx_b(3, 7, -1)
        a.mov_reg(0, 3)
        a.exit()
        res = verifier.verify(a.build())
        self.assertEqual(res.max_pkt_read, 1)
        self.assertEqual(res.max_stack, 512)

    def test_stack_spill_reload_and_init_intersection(self):
        res = verifier.verify(stack_program())
        self.assertEqual(res.max_stack, 512)
        res = verifier.verify(merge_stack_program())
        self.assertEqual(res.max_stack, 508)

    def test_all_alu_and_branch_ops(self):
        # One program with a forward branch of every condition; all paths exit.
        conds = ["jeq", "jne", "jgt", "jge", "jlt", "jle", "jsgt", "jsge",
                 "jslt", "jsle", "jset"]
        a = Assembler()
        a.mov_imm(2, 0x12345678)
        a.alu_imm("add", 2, 5)
        a.alu_imm("sub", 2, 3)
        a.alu_imm("mul", 2, 7)
        a.alu_imm("or", 2, 0x80)
        a.alu_imm("and", 2, 0xFF)
        a.alu_imm("xor", 2, 0x55)
        a.alu_imm("lsh", 2, 3)
        a.alu_imm("rsh", 2, 2)
        a.alu_imm("arsh", 2, 1)
        a.neg(2)
        a.mov_imm(3, 3)
        for op in ("add", "sub", "mul", "or", "and", "xor", "lsh", "rsh", "arsh"):
            a.alu_reg(op, 2, 3)
        for i, cond in enumerate(conds):
            a.jump_imm(cond, 2, 99, f"t{i}")
            a.jump_reg(cond, 2, 3, f"t{i}")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        for i in range(len(conds)):
            a.label(f"t{i}")
            a.mov_imm(0, abi.ACT_DROP)
            a.exit()
        res = verifier.verify(a.build())
        self.assertEqual(res.insn_count, len(isa.decode_program(a.build())))
        self.assertEqual(res.max_stack, 0)

    def test_branch_refinement_and_r0_computed_scalar(self):
        a = Assembler()
        a.ldx_b(2, 1, 0x40 + 23)
        a.jump_imm("jeq", 2, 6, "tcp")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        a.label("tcp")
        a.mov_imm(0, abi.action_redirect(5))
        a.exit()
        verifier.verify(a.build())

    def test_max_cycles_argument_limits(self):
        raw = raw_program([asm.mov_imm(0, abi.ACT_PASS), asm.exit_insn()])
        self.assertEqual(verifier.verify(raw, max_cycles=120000).insn_count, 2)
        expect_verifier_error(self, raw, "max_cycles", max_cycles=0)
        expect_verifier_error(self, raw, "max_cycles", max_cycles=120001)


# ---------------------------------------------------------------------------
# Verifier negative cases
# ---------------------------------------------------------------------------

class TestVerifierNegative(unittest.TestCase):
    def test_backward_jumps_rejected(self):
        a = Assembler()
        a.label("loop")
        a.mov_imm(0, abi.ACT_PASS)
        a.ja("loop")
        expect_verifier_error(self, a.build(), "backward")

        a = Assembler()
        a.label("loop")
        a.alu_imm("add", 2, 1)
        a.jump_imm("jne", 2, 0, "loop")
        a.exit()
        expect_verifier_error(self, a.build(), "backward")

        # self-loop conditional
        insns = [isa.Insn(0x55, dst=2, src=0, off=-1, imm=0),
                 asm.mov_imm(0, 0), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "backward")

    def test_ctx_bounds_and_alignment(self):
        a = Assembler(); a.ldx_w(2, 1, 0x13C); a.mov_imm(0, 0); a.exit()
        verifier.verify(a.build())  # last 4-byte packet word (0x13c..0x13f) is valid
        a = Assembler(); a.ldx_w(2, 1, 0x140); a.exit()
        expect_verifier_error(self, a.build(), "context")
        a = Assembler(); a.ldx_b(2, 1, 0x140); a.exit()
        expect_verifier_error(self, a.build(), "context")
        a = Assembler(); a.ldx_b(2, 1, -1); a.exit()
        expect_verifier_error(self, a.build(), "context")
        a = Assembler(); a.ldx_w(2, 1, 0x02); a.exit()
        expect_verifier_error(self, a.build(), "align")
        a = Assembler(); a.ldx_h(2, 1, 0x3F); a.exit()
        expect_verifier_error(self, a.build(), "context")
        a = Assembler(); a.ldx_w(2, 1, 0x3E); a.exit()
        expect_verifier_error(self, a.build(), "context")

    def test_stack_bounds_alignment_and_init(self):
        # read before init
        a = Assembler(); a.ldx_w(2, 10, -4); a.exit()
        expect_verifier_error(self, a.build(), "initialized")
        # overflow / non-negative / misaligned
        a = Assembler(); a.mov_imm(2, 1); a.stx_w(10, 2, -516); a.exit()
        expect_verifier_error(self, a.build(), "stack")
        a = Assembler(); a.ldx_b(2, 10, 0); a.exit()
        expect_verifier_error(self, a.build(), "stack")
        a = Assembler(); a.mov_imm(2, 1); a.stx_w(10, 2, -6); a.exit()
        expect_verifier_error(self, a.build(), "align")
        a = Assembler(); a.mov_imm(2, 1); a.stx_h(10, 2, -3); a.exit()
        expect_verifier_error(self, a.build(), "align")
        # stack init only on one branch -> merged state uninitialized
        a = Assembler()
        a.ldx_b(2, 1, 0x40)
        a.jump_imm("jeq", 2, 0, "skip")
        a.stx_w(10, 2, -4)
        a.label("skip")
        a.ldx_w(3, 10, -4)
        a.exit()
        expect_verifier_error(self, a.build(), "initialized")

    def test_pointer_arithmetic_compare_and_store_rejected(self):
        programs = []
        a = Assembler(); a.mov_imm(2, 1); a.alu_reg("add", 1, 2); a.exit()
        programs.append((a.build(), "pointer"))
        a = Assembler(); a.mov_imm(2, 1); a.alu_imm("add", 1, 1); a.exit()
        programs.append((a.build(), "pointer"))
        a = Assembler(); a.mov_imm(2, 0); a.jump_reg("jeq", 1, 2, "t"); a.label("t"); a.exit()
        programs.append((a.build(), "pointer"))
        a = Assembler(); a.stx_w(10, 1, -4); a.exit()
        programs.append((a.build(), "pointer"))
        a = Assembler(); a.mov_imm(2, 0); a.stx_w(1, 2, 0); a.exit()
        programs.append((a.build(), "stack"))
        a = Assembler(); a.st_w(1, 0, 4); a.exit()
        programs.append((a.build(), "stack"))
        for program, needle in programs:
            with self.subTest(needle=needle):
                expect_verifier_error(self, program, needle)

    def test_r10_write_and_uninit_read_rejected(self):
        insns = [asm.mov_imm(10, 1), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "r10")
        insns = [asm.mov_reg(0, 2), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "uninitialized")
        insns = [isa.Insn(0xBC, dst=2, src=0), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "uninitialized")
        # r0 must be scalar at EXIT, not a pointer
        insns = [asm.mov_reg(0, 1), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "scalar")

    def test_forbidden_opcodes(self):
        cases = [
            (0x85, "call"),       # CALL
            (0x34, "div"),        # DIV imm
            (0x3C, "div"),        # DIV reg
            (0x94, "mod"),        # MOD imm
            (0x9C, "mod"),        # MOD reg
            (0xD4, "end"),        # END
            (0x18, "lddw"),       # LDDW
            (0x07, "64"),         # ALU64 add imm
            (0x20, "ld_abs"),     # LD_ABS
            (0x40, "ld_ind"),     # LD_IND
            (0xFF, "opcode"),     # unknown
        ]
        for op, needle in cases:
            with self.subTest(op=hex(op)):
                insns = [isa.Insn(op, dst=0), asm.exit_insn()]
                with self.assertRaises(VerifyError) as cm:
                    verifier.verify(raw_program(insns))
                self.assertIn(needle, str(cm.exception).lower())

    def test_register_range_and_unused_field_validation(self):
        # dst nibble 0xB
        insns = [isa.Insn(0xB4, dst=11, src=0, imm=0), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "register")
        # MOV imm with nonzero src nibble
        insns = [isa.Insn(0xB4, dst=0, src=2, imm=0), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "src")
        # X-form ALU with nonzero imm
        insns = [isa.Insn(0x0C, dst=2, src=3, imm=7), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "imm")

    def test_jump_bounds_and_fallthrough(self):
        # target beyond program
        insns = [asm.mov_imm(0, 0), isa.Insn(0x05, off=5), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "target")
        # no exit, fallthrough off end
        insns = [asm.mov_imm(0, 0), asm.mov_imm(1, 1)]
        expect_verifier_error(self, raw_program(insns), "fallthrough")
        # conditional at end has no fallthrough
        insns = [asm.mov_imm(0, 0), isa.Insn(0x15, dst=0, imm=0, off=0)]
        expect_verifier_error(self, raw_program(insns), "fallthrough")

    def test_unreachable_instruction_rejected(self):
        insns = [asm.mov_imm(0, abi.ACT_PASS), asm.exit_insn(),
                 asm.mov_imm(0, abi.ACT_DROP), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "unreachable")

    def test_size_limits(self):
        insns = [asm.mov_imm(1, i) for i in range(1024)] + [asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "1024")
        with self.assertRaises(VerifyError):
            verifier.verify(b"")


# ---------------------------------------------------------------------------
# RV32 encoding
# ---------------------------------------------------------------------------

class TestRV32Encoding(unittest.TestCase):
    def test_golden_words(self):
        self.assertEqual(rv32.addi(0, 0, 0), 0x00000013)          # nop
        self.assertEqual(rv32.ret(), 0x00008067)                  # ret
        self.assertEqual(rv32.mv(rv32.S0, rv32.A0), 0x00050413)   # mv s0,a0
        self.assertEqual(rv32.mv(rv32.A0, rv32.S0), 0x00040513)   # mv a0,s0
        self.assertEqual(rv32.csrr(rv32.S11, 0xB00), 0xB0002DF3)  # csrr s11,mcycle
        self.assertEqual(rv32.csrr(rv32.T6, 0xB00), 0xB0002FF3)   # csrr t6,mcycle
        self.assertEqual(rv32.sub(rv32.T6, rv32.T6, rv32.S11), 0x41BF8FB3)
        self.assertEqual(rv32.lui(rv32.T4, 2), 0x00002EB7)
        self.assertEqual(rv32.bltu(rv32.T6, rv32.T4, 12), 0x01DFE663)
        self.assertEqual(rv32.jal(0, 24), 0x0180006F)
        self.assertEqual(rv32.mul(rv32.S0, rv32.S0, rv32.S1), 0x02940433)
        self.assertEqual(rv32.lw(rv32.S2, rv32.S1, 0x52), 0x0524A903)

    def test_li_immediates(self):
        self.assertEqual(rv32.li(rv32.T4, 0), [rv32.addi(rv32.T4, 0, 0)])
        self.assertEqual(rv32.li(rv32.T4, 2047), [rv32.addi(rv32.T4, 0, 2047)])
        self.assertEqual(rv32.li(rv32.T4, -2048), [rv32.addi(rv32.T4, 0, -2048)])
        self.assertEqual(rv32.li(rv32.T4, 8000),
                         [rv32.lui(rv32.T4, 2), rv32.addi(rv32.T4, rv32.T4, -192)])
        words = rv32.li(rv32.T0, 0xDEADBEEF)
        self.assertEqual(len(words), 2)
        # Reconstruct with the decoder.
        self.assertIn("lui", rv32.disasm_word(words[0]))
        self.assertIn("addi", rv32.disasm_word(words[1]))

    def test_branch_and_store_encodings(self):
        # beq x0,x0,+8 -> 0x00000463
        self.assertEqual(rv32.beq(0, 0, 8), 0x00000463)
        # sw x2, -4(x10)
        word = rv32.sw(rv32.S2, rv32.S0, -4)
        self.assertEqual(word, rv32.store(2, rv32.S2, rv32.S0, -4))
        self.assertIn("sw", rv32.disasm_word(word))
        self.assertIn("-4(", rv32.disasm_word(word))

    def test_disasm_and_check_helpers(self):
        self.assertIn("mul", rv32.disasm_word(rv32.mul(rv32.S0, rv32.S0, rv32.S1)))
        self.assertIn("csrr", rv32.disasm_word(rv32.csrr(rv32.T6, 0xB00)))
        self.assertIn("mcycle", rv32.disasm_word(rv32.csrr(rv32.T6, 0xB00)))
        # div/ecall are rejected by the generated-code checker.
        with self.assertRaises(ValueError):
            rv32.check_allowed_code(bytes.fromhex("00000000") + bytes.fromhex("73000000"))


# ---------------------------------------------------------------------------
# Codegen
# ---------------------------------------------------------------------------

class TestCodegen(unittest.TestCase):
    def test_prologue_watchdog_segments_and_stubs(self):
        res = codegen.compile_program(ether_program(), max_cycles=8000)
        self.assertGreaterEqual(len(res.code) % 4, 0)
        self.assertEqual(len(res.code) % 4, 0)
        self.assertLessEqual(len(res.code), abi.SLOT_CODE_MAX)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        # Entry prologue: mv s1,a0 ; mv s10,a1 ; csrr s11,mcycle
        self.assertEqual(words[:3], [rv32.mv(rv32.S1, rv32.A0),
                                     rv32.mv(rv32.S10, rv32.A1),
                                     rv32.csrr(rv32.S11, 0xB00)])
        # First segment watchdog check begins with csrr t6,mcycle ; sub t6,t6,s11 ; lui t4 ; addi t4 ; bltu ; jal
        self.assertEqual(words[3], rv32.csrr(rv32.T6, 0xB00))
        self.assertEqual(words[4], rv32.sub(rv32.T6, rv32.T6, rv32.S11))
        self.assertEqual(words[6], rv32.addi(rv32.T4, rv32.T4, res.segments[0].threshold & 0xFFF if (res.segments[0].threshold & 0xFFF) < 0x800 else (res.segments[0].threshold & 0xFFF) - 0x1000))
        # segment limits + threshold closure
        for seg in res.segments:
            self.assertLessEqual(seg.end - seg.start, 128)
            self.assertGreater(seg.threshold, 0)
            self.assertEqual(seg.threshold, 8000 - seg.w_exec - seg.w_ifetch - 64)
        self.assertEqual(res.segments[0].start, 12)  # after 3-instruction prologue
        # Stubs exist at the end and return the documented sentinel actions.
        timeout_words = [struct.unpack_from("<I", res.code, i)[0]
                         for i in range(res.timeout_offset, res.timeout_offset + 12, 4)]
        self.assertEqual(timeout_words, rv32.li(rv32.A0, 0xF0000001) + [rv32.ret()])
        bounds_words = [struct.unpack_from("<I", res.code, i)[0]
                        for i in range(res.bounds_offset, res.bounds_offset + 12, 4)]
        self.assertEqual(bounds_words, rv32.li(rv32.A0, 0xF0000003) + [rv32.ret()])
        # Every segment begins with the 24-byte watchdog check.
        for seg in res.segments:
            seg_words = [struct.unpack_from("<I", res.code, i)[0] for i in range(seg.start, seg.start + 24, 4)]
            self.assertEqual(seg_words[0], rv32.csrr(rv32.T6, 0xB00))
            self.assertEqual(seg_words[1], rv32.sub(rv32.T6, rv32.T6, rv32.S11))
            self.assertEqual(seg_words[2] & 0x7F, 0x37)  # lui
            self.assertEqual(seg_words[3] & 0x7F, 0x13)  # addi
            self.assertEqual(seg_words[4] & 0x7F, 0x63)  # branch
            self.assertEqual(seg_words[5] & 0x7F, 0x6F)  # jal
        rv32.check_allowed_code(res.code)

    def test_budget_too_small_rejected(self):
        with self.assertRaises(CompileError) as cm:
            codegen.compile_program(ether_program(), max_cycles=100)
        self.assertIn("budget", str(cm.exception).lower())
        with self.assertRaises(CompileError):
            codegen.compile_program(ether_program(), max_cycles=0)
        with self.assertRaises(CompileError):
            codegen.compile_program(ether_program(), max_cycles=120001)

    def test_codegen_rejects_too_large_code(self):
        # Unaligned packet LDXW expands to 10 RV32 instructions; 900 of them
        # overflow the 0x6f00 code limit once watchdog checks are included.
        a = Assembler()
        for _ in range(900):
            a.ldx_w(2, 1, 0x40 + 14)
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        with self.assertRaises(CompileError):
            codegen.compile_program(a.build(), max_cycles=120000)

    def check_bounds_hoisting(self, program, expected_cap_checks):
        res = codegen.compile_program(program, max_cycles=8000)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        cap_checks = 0
        for w in words:
            if w == rv32.lw(rv32.T0, rv32.S1, 0x04):
                cap_checks += 1
        self.assertEqual(cap_checks, expected_cap_checks)

    def test_bounds_check_hoisted_per_basic_block(self):
        # Two packet reads in the same block -> one cap_len check.
        a = Assembler()
        a.ldx_h(2, 1, 0x40 + 12)
        a.ldx_b(3, 1, 0x40 + 23)
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        res = codegen.compile_program(a.build(), max_cycles=8000)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        self.assertEqual(sum(1 for w in words if w == rv32.lw(rv32.T0, rv32.S1, 0x04)), 1)

    def test_unaligned_packet_word_lowers_to_lbu_assembly(self):
        a = Assembler()
        a.ldx_w(2, 1, 0x40 + 14)  # unaligned packet offset 14
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        res = codegen.compile_program(a.build(), max_cycles=8000)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        lbu_count = sum(1 for w in words
                        if (w & 0x7F) == 0x03 and ((w >> 12) & 7) == 4
                        and ((w >> 20) & 0xFFF) in (0x4E, 0x4F, 0x50, 0x51))
        self.assertEqual(lbu_count, 4)
        self.assertTrue(any("lbu" in rv32.disasm_word(w) for w in words))
        # aligned offset 16 should use lw
        a = Assembler()
        a.ldx_w(2, 1, 0x40 + 16)
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        res = codegen.compile_program(a.build(), max_cycles=8000)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        self.assertTrue(any(w == rv32.lw(rv32.S2, rv32.S1, 0x50) for w in words))

    def test_branch_long_form_and_targets_inside_code(self):
        res = codegen.compile_program(tcp_redirect_program(), max_cycles=8000)
        words = [struct.unpack_from("<I", res.code, i)[0] for i in range(0, len(res.code), 4)]
        # conditional jumps are always the range-safe inverted-branch + jal pair
        branch_pairs = 0
        for i in range(len(words) - 1):
            if (words[i] & 0x7F) == 0x63 and (words[i + 1] & 0x7F) == 0x6F:
                branch_pairs += 1
                # jal target must land inside the generated code (word aligned).
                imm = rv32.decode_word(words[i + 1]).imm
                target = (i + 1) * 4 + imm
                self.assertGreaterEqual(target, 0)
                self.assertLess(target, len(res.code))
                self.assertEqual(target % 4, 0)
        self.assertGreaterEqual(branch_pairs, 3)
        rv32.check_allowed_code(res.code)


# ---------------------------------------------------------------------------
# Bounded loop proof
# ---------------------------------------------------------------------------

def countdown_loop_program(n=4, *, form="sub", body_extra=None) -> bytes:
    a = Assembler()
    a.mov_imm(2, n)
    a.mov_imm(3, 0)
    a.label("loop")
    if body_extra is not None:
        body_extra(a)
    a.alu_imm("add", 3, 1)
    if form == "sub":
        a.alu_imm("sub", 2, 1)
        a.jump_imm("jne", 2, 0, "loop")
    elif form == "add_neg":
        a.alu_imm("add", 2, -1)
        a.jump_imm("jne", 2, 0, "loop")
    elif form == "jeq_ja":
        a.alu_imm("sub", 2, 1)
        a.jump_imm("jeq", 2, 0, "done")
        a.ja("loop")
    else:
        raise ValueError(form)
    if form == "jeq_ja":
        a.label("done")
    a.mov_reg(0, 3)
    a.exit()
    return a.build()


def nested_loop_program(depth, bound=1) -> bytes:
    regs = list(range(2, 10))
    a = Assembler()
    a.mov_imm(9, 0)
    for level in range(depth):
        a.mov_imm(regs[level], bound)
        a.label(f"loop{level}")
    a.alu_imm("add", 9, 1)
    for level in reversed(range(depth)):
        a.alu_imm("sub", regs[level], 1)
        a.jump_imm("jne", regs[level], 0, f"loop{level}")
    a.mov_reg(0, 9)
    a.exit()
    return a.build()


class TestBoundedLoops(unittest.TestCase):
    def test_accepts_canonical_countdown_forms(self):
        with self.subTest(form="sub"):
            res = verifier.verify(countdown_loop_program(4, form="sub"))
            self.assertEqual(res.loop_depth, 1)
            self.assertGreater(res.insn_count, 5)
        with self.subTest(form="add_neg"):
            res = verifier.verify(countdown_loop_program(4, form="add_neg"))
            self.assertEqual(res.loop_depth, 1)
        with self.subTest(form="jeq_ja"):
            res = verifier.verify(countdown_loop_program(4, form="jeq_ja"))
            self.assertEqual(res.loop_depth, 1)

    def test_bounded_loop_builds_cert_and_executes(self):
        for form in ("sub", "add_neg", "jeq_ja"):
            with self.subTest(form=form):
                program = countdown_loop_program(4, form=form)
                comp = codegen.compile_program(program, max_cycles=8000)
                self.assertEqual(comp.loop_depth, 1)
                slot = container.build_slot(program, max_cycles=8000)
                info = container.validate_slot(slot)
                self.assertEqual(info.loop_depth, 1)
                cert = abi.unpack_verify_cert(slot[0x80:0x100])
                self.assertEqual(cert["loop_depth"], 1)
                ctx = abi.make_pkt_ctx(b"\x00" * 64)
                ref = reference.run_reference(program, ctx)
                vm = rv32sim.RV32VM.from_slot(slot, ctx)
                res = vm.run()
                self.assertIsNone(res.trap)
                self.assertTrue(res.canary_ok)
                self.assertEqual(res.action, ref.action)
                self.assertEqual(res.action, 4)

    def test_nested_loop_depth_recorded_and_depth_limit(self):
        res = verifier.verify(nested_loop_program(2, bound=2))
        self.assertEqual(res.loop_depth, 2)
        slot = container.build_slot(nested_loop_program(2, bound=2), max_cycles=8000)
        self.assertEqual(container.validate_slot(slot).loop_depth, 2)
        # Depth 4 is allowed.
        res4 = verifier.verify(nested_loop_program(4, bound=1))
        self.assertEqual(res4.loop_depth, 4)
        # Depth 5 exceeds OP_MAX_LOOP_DEPTH.
        expect_verifier_error(self, nested_loop_program(5, bound=1), "depth")

    def test_rejects_unbounded_and_malformed_backward_edges(self):
        # Backward JA without a counter.
        a = Assembler()
        a.label("loop")
        a.mov_imm(0, abi.ACT_PASS)
        a.ja("loop")
        expect_verifier_error(self, a.build(), "backward")
        # Backward conditional with no counter initialization.
        a = Assembler()
        a.label("loop")
        a.alu_imm("add", 2, 1)
        a.jump_imm("jne", 2, 0, "loop")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        expect_verifier_error(self, a.build(), "backward")
        # Self-loop conditional.
        insns = [isa.Insn(0x55, dst=2, src=0, off=-1, imm=0),
                 asm.mov_imm(0, 0), asm.exit_insn()]
        expect_verifier_error(self, raw_program(insns), "backward")
        # Zero bound is rejected.
        a = Assembler()
        a.mov_imm(2, 0)
        a.mov_imm(3, 0)
        a.label("loop")
        a.alu_imm("sub", 2, 1)
        a.jump_imm("jne", 2, 0, "loop")
        a.mov_reg(0, 3)
        a.exit()
        expect_verifier_error(self, a.build(), "bound")
        # Bound above OP_MAX_LOOP_ITERS.
        expect_verifier_error(self, countdown_loop_program(257), "outside")
        # Counter modified inside the loop body.
        expect_verifier_error(
            self,
            countdown_loop_program(4, body_extra=lambda a: a.alu_imm("add", 2, 1)),
            "modified",
        )
        # Monotonic counter increments instead of decrements.
        a = Assembler()
        a.mov_imm(2, 4)
        a.label("loop")
        a.alu_imm("add", 2, 1)
        a.jump_imm("jne", 2, 0, "loop")
        a.mov_imm(0, abi.ACT_PASS)
        a.exit()
        expect_verifier_error(self, a.build(), "decrement")
        # Backward JA after a decrement is not the canonical latch form.
        a = Assembler()
        a.mov_imm(2, 4)
        a.mov_imm(3, 0)
        a.label("loop")
        a.alu_imm("sub", 2, 1)
        a.jump_imm("jeq", 2, 0, "done")
        a.alu_imm("add", 3, 1)
        a.ja("loop")
        a.label("done")
        a.mov_reg(0, 3)
        a.exit()
        expect_verifier_error(self, a.build(), "backward JA latch")

    def test_rejects_dynamic_bound_overflow(self):
        program = nested_loop_program(2, bound=abi.MAX_LOOP_ITERS)
        expect_verifier_error(self, program, "dynamic instruction bound")


# ---------------------------------------------------------------------------
# Container / ABI
# ---------------------------------------------------------------------------

class TestContainerAndABI(unittest.TestCase):
    def test_crc_vectors(self):
        self.assertEqual(zlib.crc32(b"123456789") & 0xFFFFFFFF, 0xCBF43926)
        self.assertEqual(container.crc32(b"123456789"), 0xCBF43926)

    def test_slot_layout_header_cert_and_crc(self):
        raw = ether_program()
        slot = container.build_slot(
            raw, program_id=0x12345678, generation=7, flags=abi.FLAG_REQUIRE_HART6 | abi.FLAG_FALLBACK_OK,
            fw_version_min=0x00020003, max_cycles=9000, build_id=b"npu-aot-test",
        )
        self.assertEqual(len(slot), abi.SLOT_SIZE)
        self.assertEqual(slot[0:4], b"OPA2")
        hdr = abi.unpack_slot_hdr(slot[:128])
        self.assertEqual(hdr["magic"], abi.SLOT_MAGIC)
        self.assertEqual(hdr["hdr_version"], 1)
        self.assertEqual(hdr["hdr_size"], 128)
        self.assertEqual(hdr["abi_major"], 2)
        self.assertEqual(hdr["abi_minor"], 12)
        self.assertEqual(hdr["program_id"], 0x12345678)
        self.assertEqual(hdr["generation"], 7)
        self.assertEqual(hdr["fw_version_min"], 0x00020003)
        self.assertEqual(hdr["code_offset"], 0x100)
        self.assertEqual(hdr["rodata_offset"], 0x7000)
        self.assertEqual(hdr["entry_offset"], 0x100)
        self.assertEqual(hdr["max_cycles"], 9000)
        self.assertEqual(hdr["verifier_profile"], 0x00010001)
        self.assertEqual(hdr["crc32"], container.slot_crc32(slot))
        self.assertEqual(hdr["crc32"], zlib.crc32(slot[:0x7C] + slot[0x80:]) & 0xFFFFFFFF)
        cert = abi.unpack_verify_cert(slot[0x80:0x100])
        self.assertEqual(cert["magic"], abi.VERIFY_MAGIC)
        self.assertEqual(cert["profile"], abi.VERIFIER_PROFILE)
        self.assertEqual(cert["insn_count"], len(isa.decode_program(raw)))
        self.assertEqual(cert["loop_depth"], 0)
        self.assertEqual(cert["max_pkt_read"], 14)
        self.assertEqual(cert["max_stack"], hdr["max_stack"])
        self.assertEqual(cert["max_cycles"], 9000)
        self.assertEqual(cert["code_size"], hdr["code_size"])
        self.assertEqual(cert["digest"], hashlib.sha256(slot[0x100:0x100 + hdr["code_size"]]).digest())
        self.assertEqual(slot[0x100:0x100 + 4], struct.pack("<I", rv32.mv(rv32.S1, rv32.A0)))
        # everything outside code/rodata is zeroed
        self.assertEqual(set(slot[0x100 + hdr["code_size"]:0x7000]), {0})
        self.assertEqual(set(slot[0x7000:]), {0})
        info = container.validate_slot(slot)
        self.assertEqual(info.program_id, 0x12345678)
        self.assertEqual(info.crc32, hdr["crc32"])
        # deterministic
        slot2 = container.build_slot(
            raw, program_id=0x12345678, generation=7, flags=abi.FLAG_REQUIRE_HART6 | abi.FLAG_FALLBACK_OK,
            fw_version_min=0x00020003, max_cycles=9000, build_id=b"npu-aot-test",
        )
        self.assertEqual(slot, slot2)

    def test_rodata_and_elf(self):
        rodata = b"hello-aot\x00\x00\x00"
        slot = container.build_slot(ether_program(), rodata=rodata, max_cycles=8000)
        hdr = abi.unpack_slot_hdr(slot[:128])
        self.assertEqual(hdr["rodata_size"], len(rodata))
        self.assertEqual(slot[0x7000:0x7000 + len(rodata)], rodata)
        elf = container.build_elf(slot)
        self.assertEqual(elf[:4], b"\x7fELF")
        self.assertEqual(struct.unpack_from("<H", elf, 18)[0], 243)  # EM_RISCV
        self.assertEqual(struct.unpack_from("<I", elf, 24)[0], 0x84180100)  # e_entry
        self.assertIn(b"op_entry", elf)
        self.assertIn(b"op_timeout", elf)
        self.assertIn(b"op_bounds", elf)
        self.assertNotIn(b".rela", elf)

    def test_slot_rejects_bad_header_and_corruption(self):
        slot = bytearray(container.build_slot(ether_program()))
        # corrupt CRC only
        bad = bytearray(slot); bad[0x100] ^= 1
        with self.assertRaises(SlotError) as cm:
            container.validate_slot(bytes(bad))
        self.assertIn("crc", str(cm.exception).lower())
        # bad magic with CRC recalculated still rejected
        def with_crc(buf: bytearray) -> bytes:
            buf[0x7C:0x80] = b"\x00" * 4
            buf[0x7C:0x80] = struct.pack("<I", container.slot_crc32(bytes(buf)))
            return bytes(buf)
        for offset, value, needle in [
            (0x00, b"XXXX", "magic"),
            (0x04, b"\x02", "version"),
            (0x06, struct.pack("<H", 64), "hdr_size"),
            (0x08, struct.pack("<H", 3), "abi"),
            (0x0A, struct.pack("<H", 11), "abi"),
            (0x18, struct.pack("<I", 0x104), "code_offset"),
            (0x1C, struct.pack("<I", 0x6F04), "code_size"),
            (0x20, struct.pack("<I", 0), "rodata_offset"),
            (0x24, struct.pack("<I", 0x1004), "rodata_size"),
            (0x28, struct.pack("<I", 0x104), "entry_offset"),
            (0x2C, struct.pack("<I", 0), "max_cycles"),
            (0x30, struct.pack("<I", 513), "max_stack"),
            (0x34, struct.pack("<I", 0x00010000), "profile"),
            (0x4C, b"\x01\x00\x00\x00", "reserved"),
        ]:
            b = bytearray(slot)
            b[offset:offset + len(value)] = value
            with self.subTest(offset=hex(offset), needle=needle):
                with self.assertRaises(SlotError) as cm:
                    container.validate_slot(with_crc(b))
                self.assertIn(needle, str(cm.exception).lower())
        # attacker changes certificate limits without updating header
        b = bytearray(slot)
        b[0x94:0x98] = struct.pack("<I", 123)  # cert max_pkt_read
        with self.assertRaises(SlotError):
            container.validate_slot(with_crc(b))
        # code digest mismatch
        b = bytearray(slot)
        b[0x100] ^= 0xFF
        with self.assertRaises(SlotError):
            container.validate_slot(with_crc(b))

    def test_build_rejects_invalid_parameters(self):
        raw = ether_program()
        for kwargs in [
            {"flags": 0x80},
            {"max_cycles": 0},
            {"max_cycles": 120001},
            {"max_stack": 513},
            {"build_id": b"x" * 21},
            {"rodata": b"x" * 0x1004},
            {"entry_offset": 0x104},
            {"generation": -1},
        ]:
            with self.subTest(kwargs=kwargs):
                with self.assertRaises((ValueError, SlotError, CompileError)):
                    container.build_slot(raw, **kwargs)
        # stack program requires 512 bytes of stack; a smaller explicit max_stack is rejected
        with self.assertRaises((ValueError, SlotError, CompileError)):
            container.build_slot(stack_program(), max_stack=508)

    def test_abi_v2_operator_extension_header(self):
        rsv1 = abi.build_abi_v2_rsv1()
        self.assertEqual(len(rsv1), 32)
        words = struct.unpack("<8I", rsv1)
        self.assertEqual(words[0], abi.OPX2_MAGIC)
        self.assertEqual(words[1], (0x1F << 8) | 1)
        self.assertEqual(words[2], 0x84180000)
        self.assertEqual(words[3], 0x2004)
        self.assertEqual(words[4], 0x3E904000)
        self.assertEqual(words[5], 0x2000)
        self.assertEqual(words[6], 0x01060606)
        self.assertEqual(words[7], 8000)
        payload = bytes(range(64))
        hdr = abi.build_abi_v2_img_hdr(soc=0x7581, harts=8, fw_version=0x010203,
                                       build_id=b"abcdefgh", payload=payload,
                                       code_off=0x80, code_size=len(payload), code_load=0x84000000)
        self.assertEqual(len(hdr), 128)
        self.assertEqual(hdr[0x5C:0x60], b"OPX2")
        self.assertEqual(struct.unpack_from("<I", hdr, 0x7C)[0],
                         zlib.crc32(hdr[:0x7C] + payload) & 0xFFFFFFFF)
        self.assertEqual(hdr[0:4], b"ANPU")
        self.assertEqual(struct.unpack_from("<H", hdr, 8)[0], 0x7581)
        self.assertEqual(struct.unpack_from("<H", hdr, 16)[0], 2)
        self.assertEqual(struct.unpack_from("<H", hdr, 18)[0], 12)

    def test_action_encoding_and_validation(self):
        self.assertEqual(abi.ACT_DROP, 0)
        self.assertEqual(abi.ACT_PASS, 0x10000000)
        self.assertEqual(abi.action_redirect(3), 0x20000003)
        self.assertEqual(abi.action_redirect(31), 0x2000001F)
        self.assertEqual(abi.action_mark(0x1234), 0x30001234)
        self.assertEqual(abi.action_mark(0xFFFF), 0x3000FFFF)
        self.assertEqual(abi.action_fallback(abi.ABORT_TIMEOUT), 0xF0000001)
        self.assertTrue(abi.validate_action(abi.ACT_DROP, 0))
        self.assertTrue(abi.validate_action(abi.ACT_PASS, 0))
        self.assertTrue(abi.validate_action(abi.action_redirect(3), 1 << 3))
        self.assertFalse(abi.validate_action(abi.action_redirect(3), 1 << 4))
        self.assertFalse(abi.validate_action(abi.action_redirect(3, flags=1), 1 << 3))
        self.assertFalse(abi.validate_action(0x20000020, 0xFFFFFFFF))  # port 32
        self.assertTrue(abi.validate_action(abi.action_mark(0), 0))
        self.assertFalse(abi.validate_action(0x30010000, 0))  # mark class nonzero
        self.assertFalse(abi.validate_action(0x31000000, 0))  # mark flags nonzero
        self.assertFalse(abi.validate_action(0x40000000, 0))  # unknown class
        self.assertFalse(abi.validate_action(abi.action_fallback(abi.ABORT_TIMEOUT), 0xFFFFFFFF))
        self.assertEqual(abi.resolve_action(0x40000000, 0xFFFFFFFF),
                         abi.action_fallback(abi.ABORT_INVALID_ACTION))
        self.assertEqual(abi.resolve_action(abi.action_redirect(3), 1 << 3), 0x20000003)
        self.assertEqual(abi.resolve_action(abi.action_redirect(3), 1 << 4),
                         abi.action_fallback(abi.ABORT_INVALID_ACTION))

    def test_c_header_layout_and_crc_match_python(self):
        cc = shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
        if not cc:
            self.skipTest("no C compiler available")
        header_dir = ROOT / "include"
        self.assertTrue((header_dir / "npu_op_abi.h").exists())
        source = r'''
#include <stdio.h>
#include <stddef.h>
#include "npu_op_abi.h"
int main(void) {
    printf("{\n");
    printf("\"sizeof_op_slot_hdr\": %zu,\n", sizeof(struct op_slot_hdr));
    printf("\"offsetof_op_slot_hdr_crc32\": %zu,\n", offsetof(struct op_slot_hdr, crc32));
    printf("\"offsetof_op_slot_hdr_build_id\": %zu,\n", offsetof(struct op_slot_hdr, build_id));
    printf("\"sizeof_op_verify_cert\": %zu,\n", sizeof(struct op_verify_cert));
    printf("\"sizeof_op_abi_v2_ext\": %zu,\n", sizeof(struct op_abi_v2_ext));
    printf("\"sizeof_op_abi_v2_img_hdr\": %zu,\n", sizeof(struct op_abi_v2_img_hdr));
    printf("\"offsetof_abi_v2_rsv1\": %zu,\n", offsetof(struct op_abi_v2_img_hdr, rsv1));
    printf("\"offsetof_abi_v2_crc32\": %zu,\n", offsetof(struct op_abi_v2_img_hdr, crc32));
    printf("\"sizeof_op_mail_req\": %zu,\n", sizeof(struct op_mail_req));
    printf("\"sizeof_op_pkt_ctx\": %zu,\n", sizeof(struct op_pkt_ctx));
    printf("\"offsetof_op_pkt_ctx_pkt\": %zu,\n", offsetof(struct op_pkt_ctx, pkt));
    printf("\"sizeof_op_slot_meta\": %zu,\n", sizeof(struct op_slot_meta));
    printf("\"sizeof_op_ctrl\": %zu,\n", sizeof(struct op_ctrl));
    printf("\"sizeof_op_mbox\": %zu,\n", sizeof(struct op_mbox));
    printf("\"sizeof_op_result\": %zu,\n", sizeof(struct op_result));
    printf("\"sizeof_op_work\": %zu,\n", sizeof(struct op_work));
    printf("\"sizeof_op_work_hdr\": %zu,\n", sizeof(struct op_work_hdr));
    printf("\"slot_magic\": %u,\n", (unsigned)OP_SLOT_MAGIC);
    printf("\"verify_magic\": %u,\n", (unsigned)OP_VERIFY_MAGIC);
    printf("\"opx2_magic\": %u,\n", (unsigned)OPX2_MAGIC);
    printf("\"abi_major\": %u,\n", (unsigned)OP_ABI_MAJOR);
    printf("\"abi_minor\": %u,\n", (unsigned)OP_ABI_MINOR);
    printf("\"slot_base\": %u,\n", (unsigned)OP_SLOT_BASE);
    printf("\"scratch_base\": %u,\n", (unsigned)OP_SCRATCH_BASE);
    printf("\"scratch_end\": %u,\n", (unsigned)OP_SCRATCH_END);
    printf("\"stack_top\": %u,\n", (unsigned)OP_STACK_TOP);
    printf("\"slot_end\": %u,\n", (unsigned)OP_SLOT_END);
    printf("\"max_cycles\": %u,\n", (unsigned)OP_MAX_CYCLES);
    printf("\"max_insns\": %u,\n", (unsigned)OP_MAX_INSNS);
    printf("\"crc_vector\": %u,\n", (unsigned)op_crc32_update(0, (const uint8_t *)"123456789", 9));
    printf("\"valid_redirect\": %u,\n", op_action_is_valid(OP_ACTION_REDIRECT(3, 0), 1u << 3));
    printf("\"invalid_redirect\": %u\n", op_action_is_valid(OP_ACTION_REDIRECT(3, 0), 1u << 4));
    printf("}\n");
    return 0;
}
'''
        with tempfile.TemporaryDirectory() as td:
            src = Path(td) / "test_abi.c"
            exe = Path(td) / "test_abi"
            src.write_text(source)
            proc = subprocess.run([cc, "-std=c11", "-Wall", "-Werror", "-I", str(header_dir),
                                   str(src), "-o", str(exe)], capture_output=True, text=True)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            run = subprocess.run([str(exe)], capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stderr)
            got = json.loads(run.stdout)
        expected = {
            "sizeof_op_slot_hdr": 128,
            "offsetof_op_slot_hdr_crc32": 0x7C,
            "offsetof_op_slot_hdr_build_id": 0x38,
            "sizeof_op_verify_cert": 128,
            "sizeof_op_abi_v2_ext": 32,
            "sizeof_op_abi_v2_img_hdr": 128,
            "offsetof_abi_v2_rsv1": 0x5C,
            "offsetof_abi_v2_crc32": 0x7C,
            "sizeof_op_mail_req": 64,
            "sizeof_op_pkt_ctx": 0x140,
            "offsetof_op_pkt_ctx_pkt": 0x40,
            "sizeof_op_slot_meta": 32,
            "sizeof_op_ctrl": 64,
            "sizeof_op_mbox": 64,
            "sizeof_op_result": 64,
            "sizeof_op_work": 64,
            "sizeof_op_work_hdr": 64,
            "slot_magic": abi.SLOT_MAGIC,
            "verify_magic": abi.VERIFY_MAGIC,
            "opx2_magic": abi.OPX2_MAGIC,
            "abi_major": abi.ABI_MAJOR,
            "abi_minor": abi.ABI_MINOR,
            "slot_base": abi.SLOT_BASE,
            "scratch_base": abi.SCRATCH_BASE,
            "scratch_end": abi.SCRATCH_END,
            "stack_top": abi.STACK_TOP,
            "slot_end": abi.SLOT_END,
            "max_cycles": abi.MAX_CYCLES,
            "max_insns": abi.MAX_INSNS,
            "crc_vector": 0xCBF43926,
            "valid_redirect": 1,
            "invalid_redirect": 0,
        }
        self.assertEqual(got, expected)


# ---------------------------------------------------------------------------
# Reference interpreter vs RV32 mini-VM
# ---------------------------------------------------------------------------

class TestExecution(unittest.TestCase):
    def execute_both(self, program, ctx, **vm_kwargs):
        slot = container.build_slot(program, max_cycles=8000)
        ref = reference.run_reference(program, ctx)
        vm = rv32sim.RV32VM.from_slot(slot, ctx)
        res = vm.run(**vm_kwargs)
        self.assertIsNone(res.trap, getattr(res, "trap", None))
        self.assertEqual(res.action, ref.action)
        if not (res.action & abi.FALLBACK_BASE) == abi.FALLBACK_BASE:
            self.assertEqual(res.stack, ref.stack)
        self.assertTrue(res.canary_ok)
        self.assertEqual(vm.read_bytes(abi.OP_CTX_ADDR, 0x140), ctx)
        return ref, res, vm

    def test_drop_pass_and_actions(self):
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=6, dport=443))
        # unconditional DROP
        prog = raw_program([asm.mov_imm(0, abi.ACT_DROP), asm.exit_insn()])
        ref, res, _ = self.execute_both(prog, ctx)
        self.assertEqual(res.action, abi.ACT_DROP)
        self.assertEqual(ref.steps, 2)
        # PASS
        prog = raw_program([asm.mov_imm(0, abi.ACT_PASS), asm.exit_insn()])
        _, res, _ = self.execute_both(prog, ctx)
        self.assertEqual(res.action, abi.ACT_PASS)
        # validate action through dispatcher semantics
        self.assertTrue(abi.validate_action(res.action, 0xFFFFFFFF))

    def test_ethertype_pass_drop(self):
        ctx_v4 = abi.make_pkt_ctx(ipv4_packet())
        _, res, _ = self.execute_both(ether_program(), ctx_v4)
        self.assertEqual(res.action, abi.ACT_PASS)
        ctx_v6 = abi.make_pkt_ctx(ipv4_packet(eth_type=0x86DD))
        _, res, _ = self.execute_both(ether_program(), ctx_v6)
        self.assertEqual(res.action, abi.ACT_DROP)

    def test_tcp_redirect_and_header_offsets(self):
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=6, dport=443))
        _, res, _ = self.execute_both(tcp_redirect_program(), ctx)
        self.assertEqual(res.action, abi.action_redirect(3))
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=6, dport=80))
        _, res, _ = self.execute_both(tcp_redirect_program(), ctx)
        self.assertEqual(res.action, abi.ACT_PASS)
        # IPv4 protocol mismatch passes
        pkt = bytearray(ipv4_packet(proto=6, dport=443)); pkt[23] = 17
        _, res, _ = self.execute_both(tcp_redirect_program(), abi.make_pkt_ctx(bytes(pkt)))
        self.assertEqual(res.action, abi.ACT_PASS)

    def test_udp_mark_unaligned_word_load(self):
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=17, dport=53))
        _, res, _ = self.execute_both(udp_mark_program(), ctx)
        self.assertEqual(res.action, abi.action_mark(0x1234))
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=17, dport=5353))
        _, res, _ = self.execute_both(udp_mark_program(), ctx)
        self.assertEqual(res.action, abi.ACT_DROP)
        ctx = abi.make_pkt_ctx(ipv4_packet(proto=6, dport=53))
        _, res, _ = self.execute_both(udp_mark_program(), ctx)
        self.assertEqual(res.action, abi.ACT_DROP)

    def test_stack_spill_reload_and_merge(self):
        ctx = abi.make_pkt_ctx(ipv4_packet())
        _, res, _ = self.execute_both(stack_program(), ctx)
        expected_sum = (0x11223344 + 0xBEEF) & 0xFFFFFFFF
        self.assertEqual(res.action, 0x30000000 | expected_sum)
        _, res, _ = self.execute_both(merge_stack_program(), ctx)
        self.assertEqual(res.action, abi.ACT_PASS)
        ctx_v6 = abi.make_pkt_ctx(ipv4_packet(eth_type=0x86DD))
        _, res, _ = self.execute_both(merge_stack_program(), ctx_v6)
        self.assertEqual(res.action, abi.ACT_DROP)

    def test_alu_program(self):
        ctx = abi.make_pkt_ctx(ipv4_packet())
        _, res, _ = self.execute_both(alu_mark_program(), ctx)
        self.assertEqual(res.action, 0x30001234)

    def test_short_packet_bounds_abort_matches(self):
        short_pkt = ipv4_packet()[:13]  # Ethernet type needs bytes 12..13
        ctx = abi.make_pkt_ctx(short_pkt)
        slot = container.build_slot(ether_program(), max_cycles=8000)
        ref = reference.run_reference(ether_program(), ctx)
        vm = rv32sim.RV32VM.from_slot(slot, ctx)
        res = vm.run()
        self.assertEqual(ref.action, abi.action_fallback(abi.ABORT_BOUNDS))
        self.assertEqual(res.action, abi.action_fallback(abi.ABORT_BOUNDS))
        self.assertEqual(ref.abort_reason, abi.ABORT_BOUNDS)
        self.assertEqual(res.action, ref.action)
        self.assertTrue(res.canary_ok)
        self.assertEqual(vm.read_bytes(abi.OP_CTX_ADDR, 0x140), ctx)

    def test_timeout_injection_returns_fallback_timeout(self):
        ctx = abi.make_pkt_ctx(ipv4_packet())
        slot = container.build_slot(ether_program(), max_cycles=8000)
        vm = rv32sim.RV32VM.from_slot(slot, ctx)
        res = vm.run(mcycle_jump_after_reads=1, mcycle_jump=1 << 30)
        self.assertEqual(res.action, abi.action_fallback(abi.ABORT_TIMEOUT))
        self.assertGreaterEqual(res.csr_reads, 2)
        self.assertTrue(res.canary_ok)
        self.assertEqual(vm.read_bytes(abi.OP_CTX_ADDR, 0x140), ctx)

    def test_invalid_action_handled_by_dispatcher_helper(self):
        prog = raw_program([asm.mov_imm(0, 0x40000000), asm.exit_insn()])
        ctx = abi.make_pkt_ctx(ipv4_packet())
        _, res, _ = self.execute_both(prog, ctx)
        self.assertEqual(res.action, 0x40000000)
        self.assertEqual(abi.resolve_action(res.action, 0xFFFFFFFF),
                         abi.action_fallback(abi.ABORT_INVALID_ACTION))
        # redirect to an unconfigured port falls back too
        self.assertEqual(abi.resolve_action(abi.action_redirect(3), 1 << 2),
                         abi.action_fallback(abi.ABORT_INVALID_ACTION))

    def test_all_alu_ops_execution_matches_reference(self):
        a = Assembler()
        a.mov_imm(2, 0x80000005)
        a.mov_imm(3, 3)
        a.alu_imm("add", 2, 0x123)
        a.alu_imm("sub", 2, 0x2000)
        a.alu_imm("mul", 2, 7)
        a.alu_imm("or", 2, 0x00F0)
        a.alu_imm("and", 2, 0xFFFF)
        a.alu_imm("xor", 2, 0x5555)
        a.alu_imm("lsh", 2, 5)
        a.alu_imm("rsh", 2, 2)
        a.alu_imm("arsh", 2, 3)
        a.neg(2)
        for op in ("add", "sub", "mul", "or", "and", "xor", "lsh", "rsh", "arsh"):
            a.alu_reg(op, 2, 3)
        a.alu_imm("xor", 2, 0x1234)
        a.mov_reg(0, 2)
        a.exit()
        ctx = abi.make_pkt_ctx(ipv4_packet())
        ref, res, _ = self.execute_both(a.build(), ctx)
        # Explicitly verify the oracle result is not trivially zero and that
        # both engines agree on every lowering.
        self.assertNotEqual(ref.action, 0)
        self.assertEqual(res.action, ref.action)

    def test_all_branch_conditions_execution_matches_reference(self):
        def truth(cond, a, b):
            ua, ub = a & 0xFFFFFFFF, b & 0xFFFFFFFF
            sa = ua - 0x100000000 if ua & 0x80000000 else ua
            sb = ub - 0x100000000 if ub & 0x80000000 else ub
            return {
                "jeq": ua == ub, "jne": ua != ub, "jgt": ua > ub,
                "jge": ua >= ub, "jlt": ua < ub, "jle": ua <= ub,
                "jsgt": sa > sb, "jsge": sa >= sb, "jslt": sa < sb,
                "jsle": sa <= sb, "jset": (ua & ub) != 0,
            }[cond]

        vectors = {
            "jeq": ((5, 5), (5, 6)),
            "jne": ((5, 6), (5, 5)),
            "jgt": ((6, 5), (5, 5)),
            "jge": ((5, 5), (4, 5)),
            "jlt": ((4, 5), (5, 5)),
            "jle": ((5, 5), (6, 5)),
            "jsgt": ((-1, -2), (-2, -1)),
            "jsge": ((-1, -1), (-2, -1)),
            "jslt": ((-2, -1), (-1, -1)),
            "jsle": ((-1, -1), (-1, -2)),
            "jset": ((0b1010, 0b0010), (0b1000, 0b0111)),
        }
        ctx = abi.make_pkt_ctx(ipv4_packet())
        for cond, pair in vectors.items():
            for (a_val, b_val) in pair:
                expected = abi.ACT_PASS if truth(cond, a_val, b_val) else abi.ACT_DROP
                for use_reg in (False, True):
                    a = Assembler()
                    a.mov_imm(2, a_val)
                    if use_reg:
                        a.mov_imm(3, b_val)
                        a.jump_reg(cond, 2, 3, "taken")
                    else:
                        a.jump_imm(cond, 2, b_val, "taken")
                    a.mov_imm(0, abi.ACT_DROP)
                    a.exit()
                    a.label("taken")
                    a.mov_imm(0, abi.ACT_PASS)
                    a.exit()
                    with self.subTest(cond=cond, a=a_val, b=b_val, reg=use_reg):
                        _, res, _ = self.execute_both(a.build(), ctx)
                        self.assertEqual(res.action, expected)

    def test_simulator_traps_on_fault(self):
        # Direct VM with a tiny hand-built code region: ecall (illegal here) -> trap mcause 2.
        mem = rv32sim.Memory()
        code = struct.pack("<I", 0x00000073)  # ecall
        mem.add_region(0x84180100, 0x100, code + b"\x00" * (0x100 - len(code)),
                       writable=False, executable=True)
        vm = rv32sim.RV32VM(mem, entry=0x84180100)
        res = vm.run()
        self.assertIsNotNone(res.trap)
        self.assertEqual(res.trap.mcause, 2)
        self.assertEqual(res.trap.mepc, 0x84180100)


# ---------------------------------------------------------------------------
# llvm-objdump golden disassembly
# ---------------------------------------------------------------------------

@unittest.skipUnless(shutil.which("llvm-objdump"), "llvm-objdump not installed")
class TestObjdumpGolden(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.program = tcp_redirect_program()
        cls.compiled = codegen.compile_program(cls.program, max_cycles=8000)
        cls.slot = container.build_slot(cls.program, max_cycles=8000)
        cls.elf = container.build_elf(cls.slot)
        cls.tmp = tempfile.TemporaryDirectory()
        cls.elf_path = Path(cls.tmp.name) / "slot.elf"
        cls.elf_path.write_bytes(cls.elf)
        cls.cmd = ["llvm-objdump", "-d", "--triple=riscv32", "--mattr=+m", str(cls.elf_path)]
        cls.proc = subprocess.run(cls.cmd, capture_output=True, text=True)
        cls.disasm = cls.proc.stdout

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_objdump_succeeds_and_symbols_at_expected_vma(self):
        self.assertEqual(self.proc.returncode, 0, self.proc.stderr)
        self.assertIn("84180100 <op_entry>:", self.disasm)
        # stub symbols present at exact code-relative offsets
        timeout_addr = 0x84180100 + self.compiled.timeout_offset
        bounds_addr = 0x84180100 + self.compiled.bounds_offset
        self.assertIn(f"{timeout_addr:08x} <op_timeout>:", self.disasm)
        self.assertIn(f"{bounds_addr:08x} <op_bounds>:", self.disasm)
        self.assertIn(f"{bounds_addr + 8:08x}", self.disasm)  # bounds ret is last word

    def test_objdump_mnemonics_allowed_and_no_forbidden_instructions(self):
        lines = [ln for ln in self.disasm.splitlines() if re.match(r"^[0-9a-fA-F]{8}:", ln)]
        self.assertGreater(len(lines), 12)
        mnemonics = set()
        for ln in lines:
            # format: "<addr>: <bytes>\t<mnemonic> <operands>"
            part = ln.split("\t", 1)[1].strip()
            mnemonic = part.split()[0]
            mnemonics.add(mnemonic)
        allowed = {
            "lui", "addi", "xori", "ori", "andi", "slli", "srli", "srai",
            "add", "sub", "sll", "slt", "sltu", "xor", "srl", "sra", "or", "and", "mul",
            "lbu", "lhu", "lw", "sb", "sh", "sw",
            "beq", "bne", "blt", "bge", "bltu", "bgeu",
            "jal", "jalr", "csrr", "nop", "mv", "ret", "li", "j",
        }
        # llvm-objdump may print aliases; every printed mnemonic must be in
        # the allowed set or a known alias of an allowed instruction.
        self.assertTrue(mnemonics.issubset(allowed), sorted(mnemonics - allowed))
        for forbidden in ("ecall", "ebreak", "wfi", "div", "divu", "rem", "remu"):
            self.assertNotIn(forbidden, {m.lower() for m in mnemonics})
        csrr_lines = [ln for ln in lines if "csrr" in ln or "csrrs" in ln]
        self.assertTrue(csrr_lines)
        for ln in csrr_lines:
            self.assertTrue("mcycle" in ln or "0xb00" in ln.lower(), ln)

    def test_watchdog_check_count_and_raw_golden_words(self):
        csrr_t6 = sum(1 for ln in self.disasm.splitlines() if "csrr" in ln and "t6" in ln and "mcycle" in ln)
        self.assertEqual(csrr_t6, len(self.compiled.segments))
        # The first instructions are exactly the documented prologue.
        start = self.disasm.splitlines()
        entry_lines = [ln for ln in start if ln.startswith("84180100:") or ln.startswith("84180104:") or ln.startswith("84180108:")]
        text = "\n".join(entry_lines)
        self.assertIn("mv", text)
        self.assertIn("s1, a0", text)
        self.assertIn("s10, a1", text)
        self.assertIn("csrr", text)
        self.assertIn("s11, mcycle", text)

    def test_golden_disassembly_sequence(self):
        # Golden mnemonic sequence for the entry prologue + first watchdog check.
        expected = [
            "mv\ts1, a0",
            "mv\ts10, a1",
            "csrr\ts11, mcycle",
            "csrr\tt6, mcycle",
            "sub\tt6, t6, s11",
            "lui\tt4,",
            "addi\tt4, t4,",
            "bltu\tt6, t4,",
            "j\t0x",
        ]
        lines = [ln for ln in self.disasm.splitlines() if re.match(r"^[0-9a-fA-F]{8}:", ln)]
        # Drop the instruction bytes prefix up to the first tab; the
        # disassembler prints bytes then a tab then the textual instruction.
        first = []
        for ln in lines[:len(expected)]:
            first.append(ln.split("\t", 1)[1].strip())
        for i, prefix in enumerate(expected):
            with self.subTest(i=i, expected=prefix):
                self.assertTrue(first[i].startswith(prefix), f"{first[i]!r} !~ {prefix!r}")

    def test_rodata_section_and_symbols(self):
        slot = container.build_slot(ether_program(), rodata=b"RODATA-AOT\x00\x00", max_cycles=8000)
        elf = container.build_elf(slot)
        p = Path(self.tmp.name) / "ro.elf"
        p.write_bytes(elf)
        proc = subprocess.run(["llvm-objdump", "-h", "--triple=riscv32", "--mattr=+m", str(p)],
                              capture_output=True, text=True)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn(".rodata", proc.stdout)
        self.assertNotIn("R_RISCV", self.disasm)


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------

class TestCLI(unittest.TestCase):
    def run_cli(self, *args):
        return subprocess.run([sys.executable, str(ROOT / "npu_aot.py"), *args],
                              capture_output=True, text=True)

    def test_verify_build_inspect_disasm_roundtrip(self):
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            prog = d / "tcp.bin"
            prog.write_bytes(tcp_redirect_program())
            p = self.run_cli("verify", str(prog), "--json")
            self.assertEqual(p.returncode, 0, p.stderr)
            report = json.loads(p.stdout)
            self.assertTrue(report["ok"])
            self.assertEqual(report["max_pkt_read"], 38)
            self.assertEqual(report["loop_depth"], 0)
            slot_path = d / "slot.bin"
            elf_path = d / "slot.elf"
            json_path = d / "slot.json"
            p = self.run_cli("build", str(prog), "-o", str(slot_path), "--elf", str(elf_path),
                             "--json", str(json_path), "--program-id", "7", "--generation", "3",
                             "--max-cycles", "8000", "--build-id", "cli-test")
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertTrue(slot_path.exists() and elf_path.exists() and json_path.exists())
            meta = json.loads(json_path.read_text())
            self.assertEqual(meta["program_id"], 7)
            self.assertEqual(meta["generation"], 3)
            self.assertEqual(meta["max_cycles"], 8000)
            self.assertEqual(meta["code_size"], codegen.compile_program(tcp_redirect_program()).code.__len__())
            slot = slot_path.read_bytes()
            p = self.run_cli("inspect", str(slot_path), "--json")
            self.assertEqual(p.returncode, 0, p.stderr)
            info = json.loads(p.stdout)
            self.assertEqual(info["magic"], "OPA2")
            self.assertEqual(info["program_id"], 7)
            self.assertEqual(info["crc32"], container.slot_crc32(slot))
            p = self.run_cli("disasm", str(slot_path))
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertIn("op_entry", p.stdout)
            self.assertIn("csrr", p.stdout)
            self.assertIn("mcycle", p.stdout)

    def test_verify_rejects_backward_loop_and_bad_input(self):
        with tempfile.TemporaryDirectory() as td:
            d = Path(td)
            a = Assembler()
            a.label("loop")
            a.mov_imm(0, abi.ACT_PASS)
            a.ja("loop")
            bad = d / "loop.bin"
            bad.write_bytes(a.build())
            p = self.run_cli("verify", str(bad))
            self.assertEqual(p.returncode, 1)
            self.assertIn("backward", p.stderr.lower())
            p = self.run_cli("verify", str(d / "missing.bin"))
            self.assertEqual(p.returncode, 1)
            p = self.run_cli("inspect", str(bad))
            self.assertEqual(p.returncode, 1)

    def test_cli_version_and_help(self):
        p = self.run_cli("--version")
        self.assertEqual(p.returncode, 0)
        self.assertIn("npu-aot", p.stdout)
        p = self.run_cli("--help")
        self.assertEqual(p.returncode, 0)
        self.assertIn("verify", p.stdout)
        self.assertIn("build", p.stdout)
        self.assertIn("inspect", p.stdout)
        self.assertIn("disasm", p.stdout)


if __name__ == "__main__":
    unittest.main()
