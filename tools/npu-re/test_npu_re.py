import os
import struct
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


class TestNpuReTools(unittest.TestCase):
    def test_wrap_elf_creates_valid_rv32_elf(self):
        from wrap_elf import build_rv32_elf

        with tempfile.TemporaryDirectory() as td:
            rv32_bin = os.path.join(td, "rv32.bin")
            data_bin = os.path.join(td, "data.bin")
            out_elf = os.path.join(td, "out.elf")
            with open(rv32_bin, "wb") as f:
                f.write(struct.pack("<II", 0x00000013, 0x00008067))
            with open(data_bin, "wb") as f:
                f.write(b"\x11\x22\x33\x44")
            build_rv32_elf(rv32_bin, data_bin, out_elf)

            with open(out_elf, "rb") as f:
                raw = f.read()
            self.assertEqual(raw[:4], b"\x7fELF")
            self.assertEqual(raw[4], 1)  # ELFCLASS32
            self.assertEqual(raw[5], 1)  # ELFDATA2LSB
            e_machine = struct.unpack_from("<H", raw, 18)[0]
            self.assertEqual(e_machine, 243)  # EM_RISCV

            res = subprocess.run(
                ["llvm-objdump", "-h", out_elf],
                capture_output=True, text=True, check=True,
            )
            self.assertIn("84000000", res.stdout)
            self.assertIn("3e900000", res.stdout)

    def test_extract_mmio_resolves_lui_addi_and_load_store(self):
        from extract_mmio import extract_mmio_from_disasm

        sample = """
84000100: 1ec0c537  lui a0, 0x1ec0c
84000104: 14052583  lw a1, 0x140(a0)
84000108: 1fbfa637  lui a2, 0x1fbfa
8400010c: 00060613  addi a2, a2, 0x0
84000110: 1ec12737  lui a4, 0x1ec12
84000114: 05072783  lw a5, 0x50(a4)
84000118: 0c200837  lui a6, 0xc200
8400011c: 00482883  lw a7, 0x4(a6)
"""
        hits = extract_mmio_from_disasm(sample)
        addrs = {h["mmio_addr"] for h in hits}
        self.assertIn(0x1EC0C140, addrs)
        self.assertIn(0x1FBFA000, addrs)
        self.assertIn(0x1EC12050, addrs)
        self.assertIn(0x0C200004, addrs)


if __name__ == "__main__":
    unittest.main()
