"""Small independent RV32IM interpreter used to execute generated code.

It models the OP_CTX/OP_STACK SRAM windows and the mcycle CSR, and turns
illegal instructions, misaligned accesses, and unmapped/read-only accesses
into RISC-V trap records.  It deliberately decodes machine words through
rv32.decode_word() so execution tests do not trust codegen internals.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass
from typing import Optional

from . import abi, rv32

MASK = 0xFFFFFFFF
HALT_ADDR = 0xFFFFFFFC


class RV32Error(RuntimeError):
    pass


class MemoryAccessError(Exception):
    def __init__(self, addr: int, size: int, *, write: bool = False, execute: bool = False):
        self.addr = addr
        self.size = size
        self.write = write
        self.execute = execute
        super().__init__(
            f"{'execute' if execute else 'write' if write else 'read'} "
            f"at 0x{addr:08x} ({size} bytes) is not mapped/allowed")


class RV32Trap(Exception):
    def __init__(self, mcause: int, mepc: int, mtval: int = 0, message: str = ""):
        self.mcause = mcause
        self.mepc = mepc
        self.mtval = mtval
        self.message = message
        super().__init__(message or f"trap mcause={mcause} mepc=0x{mepc:08x}")


@dataclass
class RV32Result:
    action: int
    pc: int
    cycles: int
    steps: int
    regs: tuple
    trap: Optional[RV32Trap]
    csr_reads: int
    stack: bytes
    canary_ok: bool


class _Region:
    __slots__ = ("base", "data", "writable", "executable", "name")

    def __init__(self, base: int, data: bytearray, writable: bool, executable: bool, name: str):
        self.base = base
        self.data = data
        self.writable = writable
        self.executable = executable
        self.name = name

    @property
    def size(self) -> int:
        return len(self.data)

    @property
    def end(self) -> int:
        return self.base + len(self.data)


class Memory:
    def __init__(self):
        self.regions: list[_Region] = []

    def add_region(self, base: int, size: int, data: Optional[bytes] = None, *,
                   writable: bool = True, executable: bool = False,
                   name: str = "") -> bytearray:
        if size < 0:
            raise ValueError("negative region size")
        if data is None:
            buf = bytearray(size)
        else:
            data = bytes(data)
            if len(data) > size:
                raise ValueError("region data larger than region size")
            buf = bytearray(size)
            buf[:len(data)] = data
        for r in self.regions:
            if base < r.end and r.base < base + size:
                raise ValueError(f"overlapping memory regions at 0x{base:08x}")
        self.regions.append(_Region(base, buf, writable, executable, name))
        return buf

    def _find(self, addr: int, size: int, *, write: bool = False,
              execute: bool = False) -> _Region:
        for r in self.regions:
            if r.base <= addr and addr + size <= r.end:
                if execute and not r.executable:
                    raise MemoryAccessError(addr, size, execute=True)
                if write and not r.writable:
                    raise MemoryAccessError(addr, size, write=True)
                return r
        raise MemoryAccessError(addr, size, write=write, execute=execute)

    def read(self, addr: int, size: int) -> bytes:
        addr &= MASK
        r = self._find(addr, size)
        off = addr - r.base
        return bytes(r.data[off:off + size])

    def write(self, addr: int, data: bytes) -> None:
        addr &= MASK
        r = self._find(addr, len(data), write=True)
        off = addr - r.base
        r.data[off:off + len(data)] = data

    def fetch_word(self, addr: int) -> int:
        addr &= MASK
        r = self._find(addr, 4, execute=True)
        off = addr - r.base
        return struct.unpack_from("<I", r.data, off)[0]

    def read_u32(self, addr: int) -> int:
        return struct.unpack("<I", self.read(addr, 4))[0]

    def write_u32(self, addr: int, value: int) -> None:
        self.write(addr, struct.pack("<I", value & MASK))


def _u32(v: int) -> int:
    return v & MASK


def _s32(v: int) -> int:
    v &= MASK
    return v - 0x100000000 if v & 0x80000000 else v


def _sext(v: int, bits: int) -> int:
    sign = 1 << (bits - 1)
    return ((v & (sign - 1)) ^ sign) - sign


class RV32VM:
    def __init__(self, memory: Memory, entry: int, *,
                 stack_top: Optional[int] = None, stack_base: Optional[int] = None,
                 stack_size: int = 0, canary_range: Optional[tuple] = None):
        self.memory = memory
        self.entry = entry
        self.halt_addr = HALT_ADDR
        self.regs = [0] * 32
        self.pc = entry
        self.cycles = 0
        self.steps = 0
        self.csr_reads = 0
        self.stack_top = stack_top
        self.stack_base = stack_base
        self.stack_size = stack_size
        self.canary_range = canary_range
        self._initial_canary = None
        if canary_range is not None:
            self._initial_canary = memory.read(canary_range[0], canary_range[1])

    @classmethod
    def from_slot(cls, slot: bytes, ctx: bytes, *, stack_top: int = abi.STACK_TOP,
                  entry: Optional[int] = None, fill_canary: bool = True) -> "RV32VM":
        slot = bytes(slot)
        ctx = bytes(ctx)
        if len(slot) != abi.SLOT_SIZE:
            raise ValueError(f"slot must be exactly 0x{abi.SLOT_SIZE:x} bytes")
        if len(ctx) < abi.OP_CTX_SIZE:
            raise ValueError("context shorter than op_pkt_ctx")
        if len(ctx) > abi.OP_CTX_SIZE:
            ctx = ctx[:abi.OP_CTX_SIZE]
        mem = Memory()
        mem.add_region(abi.SLOT_BASE, abi.SLOT_SIZE, slot,
                       writable=False, executable=True, name="slot")
        mem.add_region(abi.CTX_ADDR, abi.OP_CTX_SIZE, ctx,
                       writable=False, executable=False, name="op_ctx")
        initial = bytes([abi.GUARD_CANARY]) * abi.OP_STACK_SIZE if fill_canary else bytes(abi.OP_STACK_SIZE)
        stack_buf = mem.add_region(abi.STACK_BASE, abi.OP_STACK_SIZE, initial,
                                   writable=True, executable=False, name="op_stack")
        guard_len = (stack_top - abi.STACK_BASE) - abi.STACK_MAX
        if guard_len < 0 or guard_len + abi.STACK_MAX > abi.OP_STACK_SIZE:
            raise ValueError("stack_top outside OP_STACK")
        # eBPF stack is the top 512 bytes, initialized to zero; the lower
        # part is filled with 0xA5 canary bytes and must stay intact.
        top_off = stack_top - abi.STACK_BASE - abi.STACK_MAX
        stack_buf[top_off:top_off + abi.STACK_MAX] = bytes(abi.STACK_MAX)
        canary_range = (abi.STACK_BASE, guard_len) if guard_len > 0 else None
        if entry is None:
            entry = abi.SLOT_BASE + abi.SLOT_ENTRY_OFF
        return cls(mem, entry, stack_top=stack_top, stack_base=abi.STACK_BASE,
                   stack_size=abi.OP_STACK_SIZE, canary_range=canary_range)

    def read_bytes(self, addr: int, size: int) -> bytes:
        return self.memory.read(addr, size)

    def _stack_bytes(self) -> bytes:
        if self.stack_top is None:
            return b""
        start = self.stack_top - abi.STACK_MAX
        return self.memory.read(start, abi.STACK_MAX)

    def _canary_ok(self) -> bool:
        if self._initial_canary is None:
            return True
        try:
            return self.memory.read(self.canary_range[0], self.canary_range[1]) == self._initial_canary
        except MemoryAccessError:
            return False

    def _trap(self, mcause: int, mepc: int, mtval: int = 0, message: str = ""):
        raise RV32Trap(mcause, mepc, mtval, message)

    def _load(self, addr: int, size: int, *, signed: bool, mepc: int) -> int:
        addr &= MASK
        if size > 1 and addr % size != 0:
            self._trap(4, mepc, addr, "load address misaligned")
        try:
            data = self.memory.read(addr, size)
        except MemoryAccessError:
            self._trap(5, mepc, addr, "load access fault")
        value = int.from_bytes(data, "little")
        return _u32(_sext(value, size * 8)) if signed else value

    def _store(self, addr: int, value: int, size: int, mepc: int) -> None:
        addr &= MASK
        if size > 1 and addr % size != 0:
            self._trap(6, mepc, addr, "store address misaligned")
        try:
            self.memory.write(addr, (value & ((1 << (size * 8)) - 1)).to_bytes(size, "little"))
        except MemoryAccessError:
            self._trap(7, mepc, addr, "store access fault")

    def run(self, *, a0: Optional[int] = None, a1: Optional[int] = None,
            mcycle_jump_after_reads: Optional[int] = None,
            mcycle_jump: int = 1 << 30, max_steps: int = 10000) -> RV32Result:
        self.regs = [0] * 32
        self.regs[rv32.RA] = self.halt_addr
        self.regs[rv32.A0] = abi.CTX_ADDR if a0 is None else a0 & MASK
        self.regs[rv32.A1] = self.stack_top if a1 is None and self.stack_top is not None else (a1 or 0) & MASK
        self.pc = self.entry
        self.cycles = 0
        self.steps = 0
        self.csr_reads = 0
        trap: Optional[RV32Trap] = None

        while self.pc != self.halt_addr:
            if self.steps >= max_steps:
                raise RV32Error("RV32 step limit exceeded")
            mepc = self.pc
            if mepc & 3:
                trap = RV32Trap(0, mepc, mepc, "instruction address misaligned")
                break
            try:
                word = self.memory.fetch_word(mepc)
            except MemoryAccessError:
                trap = RV32Trap(1, mepc, mepc, "instruction access fault")
                break
            self.cycles = (self.cycles + 1) & MASK
            self.steps += 1
            next_pc = (mepc + 4) & MASK
            try:
                d = rv32.decode_word(word)
            except ValueError:
                trap = RV32Trap(2, mepc, word, "illegal instruction")
                break
            m = d.mnemonic
            try:
                if m == "lui":
                    self.regs[d.rd] = _u32(d.imm << 12)
                elif m == "auipc":
                    self.regs[d.rd] = _u32(mepc + (d.imm << 12))
                elif m == "jal":
                    self.regs[d.rd] = next_pc
                    next_pc = _u32(mepc + d.imm)
                elif m == "jalr":
                    target = _u32(self.regs[d.rs1] + d.imm) & ~1
                    self.regs[d.rd] = next_pc
                    next_pc = target
                elif m in ("beq", "bne", "blt", "bge", "bltu", "bgeu"):
                    a = self.regs[d.rs1]
                    b = self.regs[d.rs2]
                    if m == "beq":
                        take = a == b
                    elif m == "bne":
                        take = a != b
                    elif m == "blt":
                        take = _s32(a) < _s32(b)
                    elif m == "bge":
                        take = _s32(a) >= _s32(b)
                    elif m == "bltu":
                        take = a < b
                    else:
                        take = a >= b
                    if take:
                        next_pc = _u32(mepc + d.imm)
                elif m == "lb":
                    self.regs[d.rd] = self._load(self.regs[d.rs1] + d.imm, 1, signed=True, mepc=mepc)
                elif m == "lh":
                    self.regs[d.rd] = self._load(self.regs[d.rs1] + d.imm, 2, signed=True, mepc=mepc)
                elif m == "lw":
                    self.regs[d.rd] = self._load(self.regs[d.rs1] + d.imm, 4, signed=True, mepc=mepc)
                elif m == "lbu":
                    self.regs[d.rd] = self._load(self.regs[d.rs1] + d.imm, 1, signed=False, mepc=mepc)
                elif m == "lhu":
                    self.regs[d.rd] = self._load(self.regs[d.rs1] + d.imm, 2, signed=False, mepc=mepc)
                elif m == "sb":
                    self._store(self.regs[d.rs1] + d.imm, self.regs[d.rs2], 1, mepc)
                elif m == "sh":
                    self._store(self.regs[d.rs1] + d.imm, self.regs[d.rs2], 2, mepc)
                elif m == "sw":
                    self._store(self.regs[d.rs1] + d.imm, self.regs[d.rs2], 4, mepc)
                elif m == "addi":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] + d.imm)
                elif m == "slti":
                    self.regs[d.rd] = int(_s32(self.regs[d.rs1]) < d.imm)
                elif m == "sltiu":
                    self.regs[d.rd] = int(self.regs[d.rs1] < _u32(d.imm))
                elif m == "xori":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] ^ _u32(d.imm))
                elif m == "ori":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] | _u32(d.imm))
                elif m == "andi":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] & _u32(d.imm))
                elif m == "slli":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] << d.imm)
                elif m == "srli":
                    self.regs[d.rd] = _u32(self.regs[d.rs1] >> d.imm)
                elif m == "srai":
                    self.regs[d.rd] = _u32(_s32(self.regs[d.rs1]) >> d.imm)
                elif m in ("add", "sub", "sll", "slt", "sltu", "xor", "srl", "sra",
                           "or", "and", "mul", "mulh", "mulhsu", "mulhu",
                           "div", "divu", "rem", "remu"):
                    a = self.regs[d.rs1]
                    b = self.regs[d.rs2]
                    sh = b & 31
                    if m == "add":
                        v = a + b
                    elif m == "sub":
                        v = a - b
                    elif m == "sll":
                        v = a << sh
                    elif m == "slt":
                        v = int(_s32(a) < _s32(b))
                    elif m == "sltu":
                        v = int(a < b)
                    elif m == "xor":
                        v = a ^ b
                    elif m == "srl":
                        v = a >> sh
                    elif m == "sra":
                        v = _s32(a) >> sh
                    elif m == "or":
                        v = a | b
                    elif m == "and":
                        v = a & b
                    elif m == "mul":
                        v = a * b
                    elif m == "mulh":
                        v = (_s32(a) * _s32(b)) >> 32
                    elif m == "mulhsu":
                        v = (_s32(a) * b) >> 32
                    elif m == "mulhu":
                        v = (a * b) >> 32
                    elif m == "div":
                        if b == 0:
                            v = -1
                        elif _s32(a) == -0x80000000 and _s32(b) == -1:
                            v = _s32(a)
                        else:
                            q = abs(_s32(a)) // abs(_s32(b))
                            v = -q if (_s32(a) < 0) ^ (_s32(b) < 0) else q
                    elif m == "divu":
                        v = MASK if b == 0 else a // b
                    elif m == "rem":
                        if b == 0:
                            v = _s32(a)
                        elif _s32(a) == -0x80000000 and _s32(b) == -1:
                            v = 0
                        else:
                            r = abs(_s32(a)) % abs(_s32(b))
                            v = -r if _s32(a) < 0 else r
                    else:  # remu
                        v = a if b == 0 else a % b
                    self.regs[d.rd] = _u32(v)
                elif m == "csrr":
                    if d.csr != 0xB00:
                        self._trap(2, mepc, word, "unsupported CSR")
                    self.csr_reads += 1
                    if mcycle_jump_after_reads is not None and self.csr_reads > mcycle_jump_after_reads:
                        self.cycles = (self.cycles + mcycle_jump) & MASK
                    self.regs[d.rd] = self.cycles & MASK
                else:
                    self._trap(2, mepc, word, f"unsupported instruction {m}")
            except RV32Trap as t:
                trap = t
                break
            except MemoryAccessError:
                trap = RV32Trap(5 if m.startswith("l") else 7, mepc, 0, "memory access fault")
                break
            # x0 is hard-wired zero even for instructions that name it as rd
            # (jal x0, ... / addi x0, ...).
            self.regs[0] = 0
            self.pc = next_pc

        action = self.regs[rv32.A0] & MASK
        return RV32Result(
            action=action,
            pc=self.pc,
            cycles=self.cycles,
            steps=self.steps,
            regs=tuple(self.regs),
            trap=trap,
            csr_reads=self.csr_reads,
            stack=self._stack_bytes(),
            canary_ok=self._canary_ok(),
        )


__all__ = ["Memory", "RV32VM", "RV32Trap", "RV32Result", "RV32Error",
           "MemoryAccessError", "HALT_ADDR"]
