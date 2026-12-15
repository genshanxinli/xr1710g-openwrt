"""32 KiB AOT slot container, CRC32, and ELF32 (RISC-V) writer.

Slot layout (all little-endian):
  0x0000..0x007f  struct op_slot_hdr (128 B, magic "OPA2")
  0x0080..0x00ff  struct op_verify_cert (128 B, magic "OPVF")
  0x0100..0x6fff  RV32IM code (max 0x6f00 B)
  0x7000..0x7fff  rodata (max 0x1000 B)
CRC32 follows ABI v2: zlib/Linux crc32_le over [0x0000,0x007c) +
[0x0080,0x8000); the 4-byte field at 0x7c is skipped.
"""
from __future__ import annotations

import hashlib
import struct
import zlib
from dataclasses import dataclass
from pathlib import Path
from typing import Optional

from . import abi, codegen, isa


class SlotError(Exception):
    """Raised for an invalid slot image or build parameter."""


def crc32(data: bytes, seed: int = 0) -> int:
    return zlib.crc32(data, seed) & 0xFFFFFFFF


def slot_crc32(slot: bytes) -> int:
    if len(slot) != abi.SLOT_SIZE:
        raise SlotError(f"slot must be exactly 0x{abi.SLOT_SIZE:x} bytes")
    crc = zlib.crc32(slot[0:0x7C]) & 0xFFFFFFFF
    crc = zlib.crc32(slot[0x80:], crc) & 0xFFFFFFFF
    return crc


def _as_bytes(data, name: str) -> bytes:
    if isinstance(data, str):
        return data.encode()
    if isinstance(data, (bytes, bytearray, memoryview)):
        return bytes(data)
    raise SlotError(f"{name} must be bytes or str")


def _check_u32(value, name: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or not (0 <= value <= 0xFFFFFFFF):
        raise SlotError(f"{name} must be a u32")
    return value


@dataclass
class SlotInfo:
    magic: int
    hdr_version: int
    flags: int
    program_id: int
    generation: int
    fw_version_min: int
    code_offset: int
    code_size: int
    rodata_offset: int
    rodata_size: int
    entry_offset: int
    max_cycles: int
    max_stack: int
    verifier_profile: int
    build_id: bytes
    crc32: int
    insn_count: int
    loop_depth: int
    max_pkt_read: int
    cert_max_stack: int
    cert_max_cycles: int
    cert_code_size: int
    digest: bytes
    code: bytes
    rodata: bytes


def build_slot(program, *, program_id: int = 0, generation: int = 0,
               flags: int = abi.FLAG_REQUIRE_HART6 | abi.FLAG_FALLBACK_OK,
               fw_version_min: int = 0, max_cycles: int = abi.DEFAULT_MAX_CYCLES,
               max_stack: Optional[int] = None, rodata: bytes = b"",
               build_id: bytes = b"", entry_offset: int = abi.SLOT_ENTRY_OFF) -> bytes:
    _check_u32(program_id, "program_id")
    _check_u32(generation, "generation")
    _check_u32(fw_version_min, "fw_version_min")
    if not isinstance(flags, int) or isinstance(flags, bool) or not (0 <= flags <= 0xFF):
        raise SlotError("flags must be a byte")
    if flags & ~abi.SLOT_FLAG_MASK:
        raise SlotError("undefined slot flags are not allowed")
    if entry_offset != abi.SLOT_ENTRY_OFF:
        raise SlotError("entry_offset must be 0x100 in v1")
    if not isinstance(max_cycles, int) or isinstance(max_cycles, bool) or \
            not (1 <= max_cycles <= abi.MAX_CYCLES):
        raise SlotError(f"max_cycles must be in 1..{abi.MAX_CYCLES}")
    build_id = _as_bytes(build_id, "build_id")
    if len(build_id) > 20:
        raise SlotError("build_id exceeds 20 bytes")
    rodata = _as_bytes(rodata, "rodata")
    if len(rodata) > abi.SLOT_RODATA_MAX:
        raise SlotError("rodata exceeds 0x1000 bytes")
    if len(rodata) % 4:
        rodata = rodata + b"\x00" * (4 - len(rodata) % 4)
    if len(rodata) > abi.SLOT_RODATA_MAX:
        raise SlotError("rodata exceeds 0x1000 bytes after alignment")

    comp = codegen.compile_program(program, max_cycles=max_cycles)
    code = comp.code
    if len(code) > abi.SLOT_CODE_MAX:
        raise SlotError("code exceeds 0x6f00 bytes")
    if max_stack is None:
        max_stack = comp.max_stack
    if not isinstance(max_stack, int) or isinstance(max_stack, bool) or \
            not (0 <= max_stack <= abi.MAX_STACK):
        raise SlotError("max_stack must be in 0..512")
    if max_stack < comp.max_stack:
        raise SlotError(
            f"max_stack {max_stack} is below verifier-required {comp.max_stack}")

    digest = hashlib.sha256(code).digest()
    hdr = abi.pack_slot_hdr(
        magic=abi.SLOT_MAGIC,
        hdr_version=abi.SLOT_HDR_VERSION,
        flags=flags,
        hdr_size=abi.SLOT_HDR_SIZE,
        abi_major=abi.ABI_MAJOR,
        abi_minor=abi.ABI_MINOR,
        program_id=program_id,
        generation=generation,
        fw_version_min=fw_version_min,
        code_offset=abi.SLOT_CODE_OFF,
        code_size=len(code),
        rodata_offset=abi.SLOT_RODATA_OFF,
        rodata_size=len(rodata),
        entry_offset=entry_offset,
        max_cycles=max_cycles,
        max_stack=max_stack,
        verifier_profile=abi.VERIFIER_PROFILE,
        build_id=build_id,
        rsv=b"\x00" * 48,
        crc32=0,
    )
    cert = abi.pack_verify_cert(
        magic=abi.VERIFY_MAGIC,
        profile=abi.VERIFIER_PROFILE,
        insn_count=comp.insn_count,
        loop_depth=comp.loop_depth,
        max_pkt_read=comp.max_pkt_read,
        max_stack=max_stack,
        max_cycles=max_cycles,
        code_size=len(code),
        digest=digest,
        rsv=b"\x00" * 64,
    )

    slot = bytearray(abi.SLOT_SIZE)
    slot[abi.SLOT_HDR_OFF:abi.SLOT_HDR_OFF + 128] = hdr
    slot[abi.SLOT_CERT_OFF:abi.SLOT_CERT_OFF + 128] = cert
    slot[abi.SLOT_CODE_OFF:abi.SLOT_CODE_OFF + len(code)] = code
    slot[abi.SLOT_RODATA_OFF:abi.SLOT_RODATA_OFF + len(rodata)] = rodata
    crc = slot_crc32(bytes(slot))
    struct.pack_into("<I", slot, abi.SLOT_CRC_OFF, crc)
    return bytes(slot)


def validate_slot(slot: bytes) -> SlotInfo:
    if not isinstance(slot, (bytes, bytearray, memoryview)):
        raise SlotError("slot must be bytes")
    slot = bytes(slot)
    if len(slot) != abi.SLOT_SIZE:
        raise SlotError(f"slot length must be 0x{abi.SLOT_SIZE:x}, got {len(slot)}")
    h = abi.unpack_slot_hdr(slot[abi.SLOT_HDR_OFF:abi.SLOT_HDR_OFF + 128])
    c = abi.unpack_verify_cert(slot[abi.SLOT_CERT_OFF:abi.SLOT_CERT_OFF + 128])

    if h["magic"] != abi.SLOT_MAGIC:
        raise SlotError("bad slot magic")
    if h["hdr_version"] != abi.SLOT_HDR_VERSION:
        raise SlotError(f"bad slot hdr_version {h['hdr_version']}")
    if h["hdr_size"] != abi.SLOT_HDR_SIZE:
        raise SlotError(f"bad hdr_size {h['hdr_size']}")
    if h["abi_major"] != abi.ABI_MAJOR or h["abi_minor"] != abi.ABI_MINOR:
        raise SlotError(f"unsupported ABI version {h['abi_major']}.{h['abi_minor']}")
    if h["flags"] & ~abi.SLOT_FLAG_MASK:
        raise SlotError("invalid/reserved slot flags")
    if h["code_offset"] != abi.SLOT_CODE_OFF:
        raise SlotError(f"bad code_offset 0x{h['code_offset']:x}")
    if h["code_size"] == 0 or h["code_size"] % 4 or h["code_size"] > abi.SLOT_CODE_MAX:
        raise SlotError(f"bad code_size 0x{h['code_size']:x}")
    if h["rodata_offset"] != abi.SLOT_RODATA_OFF:
        raise SlotError(f"bad rodata_offset 0x{h['rodata_offset']:x}")
    if h["rodata_size"] % 4 or h["rodata_size"] > abi.SLOT_RODATA_MAX:
        raise SlotError(f"bad rodata_size 0x{h['rodata_size']:x}")
    if h["entry_offset"] != abi.SLOT_ENTRY_OFF or h["entry_offset"] % 4:
        raise SlotError(f"bad entry_offset 0x{h['entry_offset']:x}")
    if not (h["code_offset"] <= h["entry_offset"] < h["code_offset"] + h["code_size"]):
        raise SlotError("entry_offset is outside code")
    if not (1 <= h["max_cycles"] <= abi.MAX_CYCLES):
        raise SlotError(f"max_cycles out of range: {h['max_cycles']}")
    if h["max_stack"] > abi.MAX_STACK:
        raise SlotError(f"max_stack out of range: {h['max_stack']}")
    if h["verifier_profile"] != abi.VERIFIER_PROFILE:
        raise SlotError(f"unsupported verifier profile 0x{h['verifier_profile']:x}")
    if any(h["rsv"]):
        raise SlotError("slot reserved bytes are nonzero")

    if c["magic"] != abi.VERIFY_MAGIC:
        raise SlotError("bad verify certificate magic")
    if c["profile"] != abi.VERIFIER_PROFILE:
        raise SlotError(f"unsupported certificate profile 0x{c['profile']:x}")
    if not (1 <= c["insn_count"] <= abi.MAX_INSNS):
        raise SlotError(f"invalid cert insn_count {c['insn_count']}")
    if c["loop_depth"] > abi.MAX_LOOP_DEPTH:
        raise SlotError(f"invalid cert loop_depth {c['loop_depth']}")
    if c["max_pkt_read"] > abi.OP_PKT_CAP:
        raise SlotError(f"invalid cert max_pkt_read {c['max_pkt_read']}")
    if c["max_stack"] != h["max_stack"]:
        raise SlotError("certificate/header max_stack mismatch")
    if c["max_cycles"] != h["max_cycles"]:
        raise SlotError("certificate/header max_cycles mismatch")
    if c["code_size"] != h["code_size"]:
        raise SlotError("certificate/header code_size mismatch")
    if any(c["rsv"]):
        raise SlotError("certificate reserved bytes are nonzero")

    computed_crc = slot_crc32(slot)
    if h["crc32"] != computed_crc:
        raise SlotError("slot CRC32 mismatch")
    code = slot[h["code_offset"]:h["code_offset"] + h["code_size"]]
    if hashlib.sha256(code).digest() != c["digest"]:
        raise SlotError("certificate code digest mismatch")
    rodata = slot[h["rodata_offset"]:h["rodata_offset"] + h["rodata_size"]]
    if any(slot[h["code_offset"] + h["code_size"]:h["rodata_offset"]]):
        raise SlotError("nonzero code padding")
    if any(slot[h["rodata_offset"] + h["rodata_size"]:]):
        raise SlotError("nonzero rodata padding")

    return SlotInfo(
        magic=h["magic"], hdr_version=h["hdr_version"], flags=h["flags"],
        program_id=h["program_id"], generation=h["generation"],
        fw_version_min=h["fw_version_min"], code_offset=h["code_offset"],
        code_size=h["code_size"], rodata_offset=h["rodata_offset"],
        rodata_size=h["rodata_size"], entry_offset=h["entry_offset"],
        max_cycles=h["max_cycles"], max_stack=h["max_stack"],
        verifier_profile=h["verifier_profile"], build_id=bytes(h["build_id"]),
        crc32=h["crc32"], insn_count=c["insn_count"], loop_depth=c["loop_depth"],
        max_pkt_read=c["max_pkt_read"], cert_max_stack=c["max_stack"],
        cert_max_cycles=c["max_cycles"], cert_code_size=c["code_size"],
        digest=bytes(c["digest"]), code=code, rodata=rodata,
    )


def slot_info_to_dict(info: SlotInfo) -> dict:
    return {
        "magic": "OPA2",
        "magic_value": info.magic,
        "hdr_version": info.hdr_version,
        "flags": info.flags,
        "abi_major": abi.ABI_MAJOR,
        "abi_minor": abi.ABI_MINOR,
        "program_id": info.program_id,
        "generation": info.generation,
        "fw_version_min": info.fw_version_min,
        "code_offset": info.code_offset,
        "code_size": info.code_size,
        "rodata_offset": info.rodata_offset,
        "rodata_size": info.rodata_size,
        "entry_offset": info.entry_offset,
        "max_cycles": info.max_cycles,
        "max_stack": info.max_stack,
        "verifier_profile": info.verifier_profile,
        "build_id_hex": info.build_id.hex(),
        "crc32": info.crc32,
        "crc32_hex": f"0x{info.crc32:08x}",
        "cert": {
            "magic": "OPVF",
            "insn_count": info.insn_count,
            "loop_depth": info.loop_depth,
            "max_pkt_read": info.max_pkt_read,
            "max_stack": info.cert_max_stack,
            "max_cycles": info.cert_max_cycles,
            "code_size": info.cert_code_size,
            "digest_hex": info.digest.hex(),
        },
    }


# ---------------------------------------------------------------------------
# Minimal ELF32 RISC-V ET_EXEC writer (no relocations)
# ---------------------------------------------------------------------------
ELF_MAGIC = b"\x7fELF"
ET_EXEC = 2
EM_RISCV = 243
SHF_ALLOC = 0x2
SHF_EXECINSTR = 0x4
SHT_PROGBITS = 1
SHT_SYMTAB = 2
SHT_STRTAB = 3
STB_GLOBAL = 1
STT_FUNC = 2


def build_elf(slot: bytes) -> bytes:
    info = validate_slot(slot)
    code_vma = abi.SLOT_BASE + info.code_offset
    rodata_vma = abi.SLOT_BASE + info.rodata_offset
    entry_vma = abi.SLOT_BASE + info.entry_offset
    # Codegen offsets are relative to the start of the code section.
    timeout_off = _find_stub_offset(info, abi.ABORT_TIMEOUT)
    bounds_off = _find_stub_offset(info, abi.ABORT_BOUNDS)

    strtab = bytearray(b"\x00")
    sym_defs = [("op_entry", code_vma, 0),
                ("op_timeout", code_vma + timeout_off, 4),
                ("op_bounds", code_vma + bounds_off, 4)]
    sym_name_off = []
    for name, _, _ in sym_defs:
        sym_name_off.append(len(strtab))
        strtab += name.encode() + b"\x00"

    shstrtab = bytearray(b"\x00")
    sh_name_offsets = {}
    for name in (".text", ".rodata", ".symtab", ".strtab", ".shstrtab"):
        sh_name_offsets[name] = len(shstrtab)
        shstrtab += name.encode() + b"\x00"

    symtab = bytearray()
    symtab += struct.pack("<IIIBBH", 0, 0, 0, 0, 0, 0)
    for (name, value, size), name_off in zip(sym_defs, sym_name_off):
        info_byte = (STB_GLOBAL << 4) | STT_FUNC
        symtab += struct.pack("<IIIBBH", name_off, value & 0xFFFFFFFF, size,
                              info_byte, 0, 1)

    ehdr_size = 52
    text_off = ehdr_size
    text_off += (-text_off) % 4
    rodata_off = text_off + len(info.code)
    rodata_off += (-rodata_off) % 4
    symtab_off = rodata_off + len(info.rodata)
    symtab_off += (-symtab_off) % 4
    strtab_off = symtab_off + len(symtab)
    shstrtab_off = strtab_off + len(strtab)
    shoff = shstrtab_off + len(shstrtab)
    shoff += (-shoff) % 4

    out = bytearray()
    # ELF32 header
    e_ident = ELF_MAGIC + bytes([1, 1, 1, 0, 0]) + b"\x00" * 7
    out += e_ident
    out += struct.pack(
        "<HHIIIIIHHHHHH",
        ET_EXEC, EM_RISCV, 1, entry_vma & 0xFFFFFFFF, 0, shoff, 0,
        ehdr_size, 0, 0, 40, 6, 5,
    )
    out += b"\x00" * (text_off - len(out))
    out += info.code
    out += b"\x00" * (rodata_off - len(out))
    out += info.rodata
    out += b"\x00" * (symtab_off - len(out))
    out += symtab
    out += strtab
    out += shstrtab
    out += b"\x00" * (shoff - len(out))

    def sh(name, typ, flags, addr, off, size, link=0, info=0, align=4, entsize=0):
        return struct.pack(
            "<IIIIIIIIII",
            sh_name_offsets[name], typ, flags, addr & 0xFFFFFFFF, off, size,
            link, info, align, entsize,
        )

    shdrs = [
        struct.pack("<IIIIIIIIII", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
        sh(".text", SHT_PROGBITS, SHF_ALLOC | SHF_EXECINSTR, code_vma, text_off, len(info.code)),
        sh(".rodata", SHT_PROGBITS, SHF_ALLOC, rodata_vma, rodata_off, len(info.rodata)),
        sh(".symtab", SHT_SYMTAB, 0, 0, symtab_off, len(symtab), link=4, info=1, align=4, entsize=16),
        sh(".strtab", SHT_STRTAB, 0, 0, strtab_off, len(strtab)),
        sh(".shstrtab", SHT_STRTAB, 0, 0, shstrtab_off, len(shstrtab)),
    ]
    out += b"".join(shdrs)
    return bytes(out)


def _find_stub_offset(info: SlotInfo, reason: int) -> int:
    """Locate a fallback stub (li a0, F0000000|reason ; ret) in code bytes."""
    target = abi.action_fallback(reason)
    words = abi_or_li_words(target)
    needle = b"".join(struct.pack("<I", w) for w in words) + struct.pack("<I", 0x00008067)
    idx = info.code.find(needle)
    # The timeout stub is li+ret, and li for both stubs is 2 words; search
    # from the end because the bounds stub follows the timeout stub.
    matches = []
    pos = 0
    while True:
        pos = info.code.find(needle, pos)
        if pos < 0:
            break
        matches.append(pos)
        pos += 1
    if not matches:
        raise SlotError(f"cannot locate fallback stub for abort reason {reason}")
    # There can be more than one literal occurrence in code; the ELF symbol
    # must point at the real stub.  For fallback values the li+ret sequence is
    # unique; if not, prefer the last match for bounds and first for timeout.
    return matches[0]


def abi_or_li_words(value: int) -> list:
    from . import rv32
    return rv32.li(rv32.A0, value)
