"""Python-side mirror of include/npu_op_abi.h.

All multi-byte fields are little-endian, matching the AN7581 RISC-V firmware
and the ABI v2 rules in phase2-3-whitepaper-master-spec.md.
"""
from __future__ import annotations

import struct

# ---------------------------------------------------------------------------
# Magic numbers and versions
# ---------------------------------------------------------------------------
SLOT_MAGIC = 0x3241504F          # bytes "OPA2"
VERIFY_MAGIC = 0x4656504F        # bytes "OPVF"
OPX2_MAGIC = 0x3258504F          # bytes "OPX2"
MAIL_REQ_MAGIC = 0x5152504F      # bytes "OPRQ"
MBOX_MAGIC = 0x424D504F          # bytes "OPMB"
CTRL_MAGIC = 0x5443504F          # bytes "OPCT"
RESULT_MAGIC = 0x5352504F        # bytes "OPRS"
WORK_MAGIC = 0x4B57504F          # bytes "OPWK"
IMG_MAGIC = 0x55504E41           # bytes "ANPU"
GUARD_CANARY = 0xA5
MIB_OPCMD_MAGIC = 0xA5

ABI_MAJOR = 2
ABI_MINOR = 12
SLOT_HDR_VERSION = 1
SLOT_HDR_SIZE = 128
VERIFIER_PROFILE = 0x00010001    # Mini-eBPF profile 1.1
DEFAULT_MAX_CYCLES = 8000
MAX_CYCLES = 120000
MAX_INSNS = 1024
MAX_FRAME_INSNS = 4096
MAX_LOOP_DEPTH = 4
MAX_LOOP_ITERS = 256
MAX_STACK = 512
OP_PKT_CAP = 256

# ---------------------------------------------------------------------------
# Memory map
# ---------------------------------------------------------------------------
SLOT_BASE = 0x84180000
SLOT_COUNT = 4
SLOT_SIZE = 0x8000
SLOT_END = SLOT_BASE + SLOT_COUNT * SLOT_SIZE       # 0x841A0000
SLOT_UNCACHED_BASE = 0x44180000

SLOT_HDR_OFF = 0x0000
SLOT_CERT_OFF = 0x0080
SLOT_CODE_OFF = 0x0100
SLOT_ENTRY_OFF = 0x0100
SLOT_CODE_MAX = 0x6F00
SLOT_RODATA_OFF = 0x7000
SLOT_RODATA_MAX = 0x1000
SLOT_CRC_OFF = 0x007C

SCRATCH_BASE = 0x3E904000
SCRATCH_SIZE = 0x2000
SCRATCH_END = SCRATCH_BASE + SCRATCH_SIZE           # 0x3E906000
SCRATCH_HOST_BASE = 0x1E904000
NDBG_BASE = 0x3E906800
STACK_TOP = 0x3E905400
STACK_BASE = 0x3E904400
STACK_MAX = 512
CTX_ADDR = 0x3E904100
OP_CTX_ADDR = CTX_ADDR
OP_CTX_SIZE = 0x140

OP_CTRL_OFF = 0x0000
OP_MBOX_OFF = 0x0040
OP_SLOT_OFF = 0x0080
OP_CTX_OFF = 0x0100
OP_RESULT_OFF = 0x0240
OP_TRAP_OFF = 0x0280
OP_PAD0_OFF = 0x02C0
OP_SAVE_OFF = 0x0300
OP_STACK_OFF = 0x0400
OP_EVT_OFF = 0x1400
OP_WORK_OFF = 0x1600
OP_MARK_OFF = 0x1A00
OP_GUARD_OFF = 0x1E00

OP_CTRL_SIZE = 64
OP_MBOX_SIZE = 64
OP_SLOT_META_SIZE = 32
OP_RESULT_SIZE = 64
OP_SAVE_SIZE = 256
OP_STACK_SIZE = 0x1000
OP_EVT_SIZE = 512
OP_WORK_SIZE = 1024
OP_MARK_SIZE = 1024
OP_GUARD_SIZE = 512

# ---------------------------------------------------------------------------
# Slot flags / action ABI / abort reasons
# ---------------------------------------------------------------------------
FLAG_REQUIRE_HART6 = 1 << 0
FLAG_FALLBACK_OK = 1 << 1
SLOT_FLAG_MASK = FLAG_REQUIRE_HART6 | FLAG_FALLBACK_OK

ACTION_DROP = 0x00000000
ACTION_PASS = 0x10000000
FALLBACK_BASE = 0xF0000000
ACT_DROP = ACTION_DROP
ACT_PASS = ACTION_PASS
FALLBACK_ARM = FALLBACK_BASE

ABORT_TIMEOUT = 1
ABORT_FAULT = 2
ABORT_BOUNDS = 3
ABORT_STACK = 4
ABORT_INVALID_ACTION = 5
ABORT_NO_PROGRAM = 6
ABORT_INTERNAL = 7

OPX2_EXT_VERSION = 1
OPX2_FLAG_SLOTS = 1 << 0
OPX2_FLAG_HART6 = 1 << 1
OPX2_FLAG_WATCHDOG = 1 << 2
OPX2_FLAG_FALLBACK = 1 << 3
OPX2_FLAG_MAILBOX_Q6 = 1 << 4
OPX2_FLAG_MASK = 0x1F

SLOT_STATE_EMPTY = 0
SLOT_STATE_READY = 1
SLOT_STATE_ACTIVE = 2
SLOT_STATE_STANDBY = 3
SLOT_STATE_FAILED = 4

CTRL_STATE_DISABLED = 0
CTRL_STATE_IDLE = 1
CTRL_STATE_BUSY = 2
CTRL_STATE_FAULT = 3
CTRL_STATE_UNSUPPORTED = 4

CMD_STATUS = 0
CMD_LOAD = 1
CMD_UNLOAD = 2
CMD_SWAP = 3
CMD_ROLLBACK = 4
CMD_ENABLE = 5
CMD_DISABLE = 6
CMD_CLEAR_FAULT = 7

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def u32(value: int) -> int:
    return value & 0xFFFFFFFF


def crc32(data: bytes, seed: int = 0) -> int:
    """zlib-compatible CRC32 (reflected polynomial 0xEDB88320)."""
    import zlib
    return zlib.crc32(data, seed) & 0xFFFFFFFF


def action_redirect(port: int, flags: int = 0) -> int:
    return ((2 << 28) | ((flags & 0xFF) << 8) | (port & 0xFF)) & 0xFFFFFFFF


def action_mark(mark: int) -> int:
    return ((3 << 28) | (mark & 0xFFFF)) & 0xFFFFFFFF


def action_fallback(reason: int) -> int:
    return (FALLBACK_BASE | (reason & 0x0FFFFFFF)) & 0xFFFFFFFF


def validate_action(action: int, redirect_mask: int = 0xFFFFFFFF) -> bool:
    """Mirror of op_action_is_valid() in npu_op_abi.h."""
    action &= 0xFFFFFFFF
    cls = action >> 28
    if cls in (0, 1):
        return (action & 0x0FFFFFFF) == 0
    if cls == 2:
        arg = action & 0x0FFFFFFF
        if arg & ~0xFF:
            return False
        port = arg & 0xFF
        return port < 32 and bool(redirect_mask & (1 << port))
    if cls == 3:
        return (action & 0x0FFF0000) == 0
    return False


def resolve_action(action: int, redirect_mask: int = 0xFFFFFFFF) -> int:
    """Dispatcher-side action validation (invalid -> FALLBACK_ARM|INVALID_ACTION)."""
    if validate_action(action, redirect_mask):
        return action & 0xFFFFFFFF
    return action_fallback(ABORT_INVALID_ACTION)


def decode_action(action: int) -> dict:
    action &= 0xFFFFFFFF
    cls = action >> 28
    if cls == 0 and (action & 0x0FFFFFFF) == 0:
        return {"kind": "DROP", "arg": 0}
    if cls == 1 and (action & 0x0FFFFFFF) == 0:
        return {"kind": "PASS", "arg": 0}
    if cls == 2:
        return {"kind": "REDIRECT", "port": action & 0xFF,
                "flags": (action >> 8) & 0xFF}
    if cls == 3:
        return {"kind": "MARK", "mark": action & 0xFFFF,
                "mark_class": (action >> 16) & 0xFF,
                "flags": (action >> 24) & 0xF}
    if cls == 0xF:
        return {"kind": "FALLBACK_ARM", "reason": action & 0x0FFFFFFF}
    return {"kind": "INVALID", "class": cls, "arg": action & 0x0FFFFFFF}


# ---------------------------------------------------------------------------
# C struct mirrors (packed, little-endian)
# ---------------------------------------------------------------------------
SLOT_HDR_FMT = "<IBBHHH11I20s48sI"
SLOT_HDR_FIELDS = (
    "magic", "hdr_version", "flags", "hdr_size", "abi_major", "abi_minor",
    "program_id", "generation", "fw_version_min", "code_offset", "code_size",
    "rodata_offset", "rodata_size", "entry_offset", "max_cycles", "max_stack",
    "verifier_profile", "build_id", "rsv", "crc32",
)

VERIFY_CERT_FMT = "<8I32s64s"
VERIFY_CERT_FIELDS = (
    "magic", "profile", "insn_count", "loop_depth", "max_pkt_read",
    "max_stack", "max_cycles", "code_size", "digest", "rsv",
)


def pack_slot_hdr(**fields) -> bytes:
    values = {
        "magic": SLOT_MAGIC,
        "hdr_version": SLOT_HDR_VERSION,
        "flags": FLAG_REQUIRE_HART6 | FLAG_FALLBACK_OK,
        "hdr_size": SLOT_HDR_SIZE,
        "abi_major": ABI_MAJOR,
        "abi_minor": ABI_MINOR,
        "program_id": 0,
        "generation": 0,
        "fw_version_min": 0,
        "code_offset": SLOT_CODE_OFF,
        "code_size": 0,
        "rodata_offset": SLOT_RODATA_OFF,
        "rodata_size": 0,
        "entry_offset": SLOT_ENTRY_OFF,
        "max_cycles": DEFAULT_MAX_CYCLES,
        "max_stack": 0,
        "verifier_profile": VERIFIER_PROFILE,
        "build_id": b"",
        "rsv": b"\x00" * 48,
        "crc32": 0,
    }
    values.update(fields)
    build_id = values["build_id"]
    if isinstance(build_id, str):
        build_id = build_id.encode()
    if len(build_id) > 20:
        raise ValueError("build_id exceeds 20 bytes")
    build_id = build_id + b"\x00" * (20 - len(build_id))
    rsv = values["rsv"]
    if isinstance(rsv, int):
        rsv = b"\x00" * 48
    if len(rsv) != 48:
        raise ValueError("slot rsv must be 48 bytes")
    return struct.pack(
        SLOT_HDR_FMT,
        values["magic"] & 0xFFFFFFFF,
        values["hdr_version"] & 0xFF,
        values["flags"] & 0xFF,
        values["hdr_size"] & 0xFFFF,
        values["abi_major"] & 0xFFFF,
        values["abi_minor"] & 0xFFFF,
        values["program_id"] & 0xFFFFFFFF,
        values["generation"] & 0xFFFFFFFF,
        values["fw_version_min"] & 0xFFFFFFFF,
        values["code_offset"] & 0xFFFFFFFF,
        values["code_size"] & 0xFFFFFFFF,
        values["rodata_offset"] & 0xFFFFFFFF,
        values["rodata_size"] & 0xFFFFFFFF,
        values["entry_offset"] & 0xFFFFFFFF,
        values["max_cycles"] & 0xFFFFFFFF,
        values["max_stack"] & 0xFFFFFFFF,
        values["verifier_profile"] & 0xFFFFFFFF,
        build_id,
        rsv,
        values["crc32"] & 0xFFFFFFFF,
    )


def unpack_slot_hdr(data: bytes) -> dict:
    if len(data) < SLOT_HDR_SIZE:
        raise ValueError("short op_slot_hdr")
    vals = struct.unpack_from(SLOT_HDR_FMT, data, 0)
    out = dict(zip(SLOT_HDR_FIELDS, vals))
    return out


def pack_verify_cert(**fields) -> bytes:
    values = {
        "magic": VERIFY_MAGIC,
        "profile": VERIFIER_PROFILE,
        "insn_count": 0,
        "loop_depth": 0,
        "max_pkt_read": 0,
        "max_stack": 0,
        "max_cycles": DEFAULT_MAX_CYCLES,
        "code_size": 0,
        "digest": b"\x00" * 32,
        "rsv": b"\x00" * 64,
    }
    values.update(fields)
    digest = values["digest"]
    if len(digest) != 32:
        raise ValueError("cert digest must be 32 bytes")
    rsv = values["rsv"]
    if len(rsv) != 64:
        raise ValueError("cert rsv must be 64 bytes")
    return struct.pack(
        VERIFY_CERT_FMT,
        values["magic"] & 0xFFFFFFFF,
        values["profile"] & 0xFFFFFFFF,
        values["insn_count"] & 0xFFFFFFFF,
        values["loop_depth"] & 0xFFFFFFFF,
        values["max_pkt_read"] & 0xFFFFFFFF,
        values["max_stack"] & 0xFFFFFFFF,
        values["max_cycles"] & 0xFFFFFFFF,
        values["code_size"] & 0xFFFFFFFF,
        digest,
        rsv,
    )


def unpack_verify_cert(data: bytes) -> dict:
    if len(data) < 128:
        raise ValueError("short op_verify_cert")
    return dict(zip(VERIFY_CERT_FIELDS, struct.unpack_from(VERIFY_CERT_FMT, data, 0)))


# ---------------------------------------------------------------------------
# op_pkt_ctx (0x140 bytes)
# ---------------------------------------------------------------------------
PKT_CTX_FMT = "<8I8I256s"


def make_pkt_ctx(pkt: bytes = b"", *, pkt_len=None, cap_len=None, ingress=0,
                 reason=0, mark=0, flags=0, ifindex=0, queue=0, meta: bytes = b"") -> bytes:
    if pkt_len is None:
        pkt_len = len(pkt)
    if cap_len is None:
        cap_len = min(len(pkt), OP_PKT_CAP)
    if len(meta) > 32:
        raise ValueError("meta exceeds 32 bytes")
    meta_buf = meta + b"\x00" * (32 - len(meta))
    pkt_buf = bytes(pkt[:OP_PKT_CAP])
    pkt_buf += b"\x00" * (OP_PKT_CAP - len(pkt_buf))
    return struct.pack(
        PKT_CTX_FMT,
        pkt_len & 0xFFFFFFFF, cap_len & 0xFFFFFFFF, ingress & 0xFFFFFFFF,
        reason & 0xFFFFFFFF, mark & 0xFFFFFFFF, flags & 0xFFFFFFFF,
        ifindex & 0xFFFFFFFF, queue & 0xFFFFFFFF,
        *[(v & 0xFFFFFFFF) for v in struct.unpack("<8I", meta_buf)],
        pkt_buf,
    )


def unpack_pkt_ctx(data: bytes) -> dict:
    if len(data) < OP_CTX_SIZE:
        raise ValueError("short op_pkt_ctx")
    vals = struct.unpack_from(PKT_CTX_FMT, data, 0)
    return {
        "pkt_len": vals[0], "cap_len": vals[1], "ingress": vals[2],
        "reason": vals[3], "mark": vals[4], "flags": vals[5],
        "ifindex": vals[6], "queue": vals[7], "meta": vals[8:16],
        "pkt": vals[16],
    }


# ---------------------------------------------------------------------------
# ABI v2 operator extension (rsv1[8] at offset 0x5c of the 128 B image header)
# ---------------------------------------------------------------------------

def build_abi_v2_rsv1(*, ext_flags: int = OPX2_FLAG_MASK,
                      slot_base: int = SLOT_BASE, slot_count: int = SLOT_COUNT,
                      slot_size_kb: int = 32, scratch_base: int = SCRATCH_BASE,
                      scratch_size: int = SCRATCH_SIZE, hart: int = 6,
                      queue: int = 6, func: int = 6, mailbox_flags: int = 1,
                      default_max_cycles: int = DEFAULT_MAX_CYCLES) -> bytes:
    info = (OPX2_EXT_VERSION & 0xFF) | ((ext_flags & 0xFFFFFF) << 8)
    slot_count_size = (slot_count & 0xFF) | ((slot_size_kb & 0xFF) << 8)
    mailbox = ((hart & 0xFF) | ((queue & 0xFF) << 8) |
               ((func & 0xFF) << 16) | ((mailbox_flags & 0xFF) << 24))
    return struct.pack(
        "<8I",
        OPX2_MAGIC,
        info & 0xFFFFFFFF,
        slot_base & 0xFFFFFFFF,
        slot_count_size & 0xFFFFFFFF,
        scratch_base & 0xFFFFFFFF,
        scratch_size & 0xFFFFFFFF,
        mailbox & 0xFFFFFFFF,
        default_max_cycles & 0xFFFFFFFF,
    )


def build_abi_v2_img_hdr(*, soc: int = 0x7581, harts: int = 8,
                         fw_version: int = 0, build_id: bytes = b"",
                         payload: bytes = b"", code_off: int = 0,
                         code_size: int = 0, code_load: int = 0,
                         data_off: int = 0, data_size: int = 0,
                         data_load: int = 0, entry: int = 0,
                         dram_size: int = 0, cluster_size: int = 0,
                         dbg_offset: int = 0, services: int = 0,
                         wlan_backends: int = 0, wlan_features: int = 0,
                         operator_ext: bool = True,
                         operator_rsv1: bytes | None = None) -> bytes:
    """Build the 128 B ABI v2 image header with operator rsv1 extension.

    CRC32 follows the LibrANPU rule: header bytes [0, 0x7c) plus all section
    bytes passed in *payload*.
    """
    if isinstance(build_id, str):
        build_id = build_id.encode()
    if len(build_id) > 20:
        raise ValueError("build_id exceeds 20 bytes")
    build_id = build_id + b"\x00" * (20 - len(build_id))
    hdr = bytearray(128)
    struct.pack_into("<I", hdr, 0x00, IMG_MAGIC)
    hdr[0x04] = 1
    hdr[0x05] = harts & 0xFF
    struct.pack_into("<H", hdr, 0x06, 128)
    struct.pack_into("<H", hdr, 0x08, soc & 0xFFFF)
    struct.pack_into("<H", hdr, 0x0A, 0)
    struct.pack_into("<I", hdr, 0x0C, fw_version & 0xFFFFFFFF)
    struct.pack_into("<H", hdr, 0x10, ABI_MAJOR)
    struct.pack_into("<H", hdr, 0x12, ABI_MINOR)
    hdr[0x14:0x28] = build_id
    struct.pack_into("<3I", hdr, 0x28, code_off & 0xFFFFFFFF, code_size & 0xFFFFFFFF, code_load & 0xFFFFFFFF)
    struct.pack_into("<3I", hdr, 0x34, data_off & 0xFFFFFFFF, data_size & 0xFFFFFFFF, data_load & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x40, entry & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x44, dram_size & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x48, cluster_size & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x4C, dbg_offset & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x50, services & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x54, wlan_backends & 0xFFFFFFFF)
    struct.pack_into("<I", hdr, 0x58, wlan_features & 0xFFFFFFFF)
    ext = operator_rsv1 if operator_rsv1 is not None else (build_abi_v2_rsv1() if operator_ext else b"\x00" * 32)
    if len(ext) != 32:
        raise ValueError("operator_rsv1 must be 32 bytes")
    hdr[0x5C:0x7C] = ext
    crc = crc32(bytes(hdr[:0x7C]) + bytes(payload))
    struct.pack_into("<I", hdr, 0x7C, crc)
    return bytes(hdr)


__all__ = [name for name in globals() if not name.startswith("_")]
