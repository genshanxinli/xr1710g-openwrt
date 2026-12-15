# tools/npu-aot

Python 3 stdlib-only AOT toolchain for the AN7581 Hart 6 operator:

- `npu_aot/isa.py`: 8-byte Mini-eBPF instruction codec, opcode whitelist and CFG helpers.
- `npu_aot/asm.py`: small Mini-eBPF assembler and Ethernet/IPv4/UDP/TCP header offsets.
- `npu_aot/verifier.py`: strict acyclic Mini-eBPF verifier (no backward edges,
  CTX/stack bounds, 512-byte stack init tracking, pointer rules, scalar ranges).
- `npu_aot/rv32.py`: RV32IM encoder/decoder and generated-code whitelist check.
- `npu_aot/codegen.py`: Mini-eBPF -> RV32IM lowering with per-block aligned packet
  bounds checks and <=128 B segment `mcycle` watchdog checks (WCET conservative model).
- `npu_aot/container.py`: 32 KiB `OPA2` slot builder/validator, ABI v2 CRC32
  (`[0x00,0x7c) + [0x80,0x8000)`), optional `OPVF` certificate, ELF32 writer.
- `npu_aot/abi.py`: Python mirror of `include/npu_op_abi.h`, ABI v2 `OPX2`
  image-header extension and action validation.
- `npu_aot/reference.py`: Mini-eBPF reference interpreter.
- `npu_aot/rv32sim.py`: independent RV32IM mini-VM with trap/mcycle model.
- `npu_aot/cli.py`, `npu_aot.py`: `verify`, `build`, `inspect`, `disasm`.
- `include/npu_op_abi.h`: shared C ABI header with `_Static_assert` layout checks.

## Usage

```sh
python3 tools/npu-aot/npu_aot.py verify prog.bin --json
python3 tools/npu-aot/npu_aot.py build prog.bin -o slot.bin --elf slot.elf --json slot.json
python3 tools/npu-aot/npu_aot.py inspect slot.bin --json
python3 tools/npu-aot/npu_aot.py disasm slot.bin
```

The input program is a raw concatenation of little-endian 8-byte `mini_insn`
records (or a `.hex` text file of 16-hex-digit instructions).  Slot images are
exactly 32 KiB with code at `0x100` and rodata at `0x7000`.

## Tests

```sh
python3 -m unittest discover -s tools/npu-aot -v
```

The suite covers ISA/assembler round-trips, verifier positive/negative cases,
RV32 golden words, watchdog threshold closure, ABI/C header cross-checks, slot
CRC/digest corruption, `llvm-objdump -d --triple=riscv32 --mattr=+m` golden
disassembly, reference-vs-RV32 execution comparisons, timeout/bounds/trap paths,
and CLI end-to-end round-trips.  `llvm-objdump` and a C11 compiler are optional
test dependencies; when present (as on the development host) their tests run.
