"""Command line interface for the AOT Mini-eBPF -> RV32IM toolchain."""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from . import abi, codegen, container, isa, rv32, verifier

VERSION = "1.0.0"


def _load_program(path: Path) -> bytes:
    data = path.read_bytes()
    if path.suffix.lower() in (".hex", ".txt"):
        tokens = []
        for line in data.decode("utf-8").splitlines():
            line = line.split("#", 1)[0].strip()
            if line:
                tokens.extend(line.split())
        if not tokens:
            return b""
        if all(len(tok) == 16 for tok in tokens):
            return b"".join(bytes.fromhex(tok) for tok in tokens)
        return bytes.fromhex("".join(tokens))
    return data


def _verify_report(result: verifier.VerifyResult) -> dict:
    return {
        "ok": True,
        "insn_count": result.insn_count,
        "loop_depth": result.loop_depth,
        "max_pkt_read": result.max_pkt_read,
        "max_stack": result.max_stack,
        "leaders": list(result.leaders),
        "max_cycles": result.max_cycles,
    }


def cmd_verify(args) -> int:
    program = _load_program(Path(args.program))
    result = verifier.verify(program, max_cycles=args.max_cycles)
    if args.json:
        print(json.dumps(_verify_report(result), sort_keys=True))
    else:
        print(f"OK: {result.insn_count} insns, loop_depth={result.loop_depth}, "
              f"max_pkt_read={result.max_pkt_read}, max_stack={result.max_stack}")
        print(isa.disassemble(program))
    return 0


def cmd_build(args) -> int:
    program = _load_program(Path(args.program))
    rodata = b""
    if args.rodata:
        rodata = Path(args.rodata).read_bytes()
    build_id = args.build_id.encode("utf-8") if args.build_id is not None else b"npu-aot-" + VERSION.encode()
    comp = codegen.compile_program(program, max_cycles=args.max_cycles)
    slot = container.build_slot(
        program,
        program_id=args.program_id,
        generation=args.generation,
        flags=args.flags,
        fw_version_min=args.fw_version_min,
        max_cycles=args.max_cycles,
        max_stack=args.max_stack,
        rodata=rodata,
        build_id=build_id,
    )
    info = container.validate_slot(slot)
    out_path = Path(args.output)
    out_path.write_bytes(slot)
    summary = {
        "program_id": info.program_id,
        "generation": info.generation,
        "flags": info.flags,
        "max_cycles": info.max_cycles,
        "max_stack": info.max_stack,
        "max_pkt_read": info.max_pkt_read,
        "insn_count": info.insn_count,
        "loop_depth": info.loop_depth,
        "code_size": info.code_size,
        "rodata_size": info.rodata_size,
        "crc32": info.crc32,
        "crc32_hex": f"0x{info.crc32:08x}",
        "digest_hex": info.digest.hex(),
        "segments": len(comp.segments),
        "output": str(out_path),
    }
    if args.elf:
        elf = container.build_elf(slot)
        Path(args.elf).write_bytes(elf)
        summary["elf"] = args.elf
    if args.json:
        Path(args.json).write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    if args.elf:
        print(f"wrote {out_path} and {args.elf} (crc32 0x{info.crc32:08x}, code {info.code_size} B)")
    else:
        print(f"wrote {out_path} (crc32 0x{info.crc32:08x}, code {info.code_size} B)")
    return 0


def cmd_inspect(args) -> int:
    slot = Path(args.slot).read_bytes()
    info = container.validate_slot(slot)
    report = container.slot_info_to_dict(info)
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        for key in ("magic", "program_id", "generation", "flags", "code_size",
                    "rodata_size", "max_cycles", "max_stack", "crc32_hex"):
            print(f"{key}: {report[key]}")
        cert = report["cert"]
        print(f"cert: {cert['magic']} insns={cert['insn_count']} "
              f"max_pkt_read={cert['max_pkt_read']} digest={cert['digest_hex']}")
    return 0


def cmd_disasm(args) -> int:
    slot = Path(args.slot).read_bytes()
    info = container.validate_slot(slot)
    base_vma = abi.SLOT_BASE + info.code_offset
    lines = [f"op_entry: 0x{base_vma + info.entry_offset - info.code_offset:08x}"]
    for off in range(0, len(info.code), 4):
        word = int.from_bytes(info.code[off:off + 4], "little")
        try:
            text = rv32.disasm_word(word)
        except ValueError as exc:
            text = f".word 0x{word:08x}  # {exc}"
        lines.append(f"0x{base_vma + off:08x}: {word:08x}  {text}")
    try:
        timeout = container._find_stub_offset(info, abi.ABORT_TIMEOUT)
        bounds = container._find_stub_offset(info, abi.ABORT_BOUNDS)
        lines.append(f"op_timeout: 0x{base_vma + timeout:08x}")
        lines.append(f"op_bounds: 0x{base_vma + bounds:08x}")
    except container.SlotError:
        pass
    text = "\n".join(lines)
    if args.json:
        print(json.dumps({"slot": container.slot_info_to_dict(info), "disassembly": text},
                         indent=2, sort_keys=True))
    else:
        print(text)
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="npu_aot.py",
        description="AN7581 AOT Mini-eBPF verifier / RV32IM compiler / slot builder",
    )
    parser.add_argument("--version", action="version", version=f"npu-aot {VERSION}")
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("verify", help="verify a Mini-eBPF program")
    p.add_argument("program", help="raw 8-byte Mini-eBPF binary or .hex file")
    p.add_argument("--max-cycles", type=int, default=None)
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_verify)

    p = sub.add_parser("build", help="verify + compile + build a 32 KiB slot")
    p.add_argument("program")
    p.add_argument("-o", "--output", required=True, help="output slot .bin path")
    p.add_argument("--elf", help="optional ELF32 RISC-V output for llvm-objdump")
    p.add_argument("--json", help="optional JSON summary output path")
    p.add_argument("--program-id", type=lambda s: int(s, 0), default=0)
    p.add_argument("--generation", type=lambda s: int(s, 0), default=0)
    p.add_argument("--flags", type=lambda s: int(s, 0),
                   default=abi.FLAG_REQUIRE_HART6 | abi.FLAG_FALLBACK_OK)
    p.add_argument("--fw-version-min", type=lambda s: int(s, 0), default=0)
    p.add_argument("--max-cycles", type=int, default=abi.DEFAULT_MAX_CYCLES)
    p.add_argument("--max-stack", type=int, default=None)
    p.add_argument("--rodata", help="optional rodata file (<= 0x1000 bytes)")
    p.add_argument("--build-id", default=None)
    p.set_defaults(func=cmd_build)

    p = sub.add_parser("inspect", help="validate and inspect a slot .bin")
    p.add_argument("slot")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_inspect)

    p = sub.add_parser("disasm", help="disassemble the code region of a slot .bin")
    p.add_argument("slot")
    p.add_argument("--json", action="store_true")
    p.set_defaults(func=cmd_disasm)
    return parser


def main(argv=None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except (verifier.VerifyError, codegen.CompileError, container.SlotError,
            ValueError, OSError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
