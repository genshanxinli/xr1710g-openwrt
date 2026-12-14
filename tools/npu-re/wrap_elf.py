#!/usr/bin/env python3
"""Wrap raw AN7581 RV32IMC NPU binary images into a standard ELF32 for llvm-objdump / Ghidra."""

import argparse
import struct
from pathlib import Path

TEXT_VMA = 0x84000000
DATA_VMA = 0x3E900000


def build_rv32_elf(rv32_bin_path, data_bin_path, out_elf_path, text_vma=TEXT_VMA, data_vma=DATA_VMA):
    text_bytes = Path(rv32_bin_path).read_bytes()
    data_bytes = Path(data_bin_path).read_bytes()

    shstrtab = b"\x00.text\x00.data\x00.shstrtab\x00"
    # ELF32 header (52 bytes) + 2 program headers (2 * 32 = 64 bytes) = 116 -> align to 0x100
    ehdr_size = 52
    phdr_size = 32
    shdr_size = 40
    phnum = 2
    shnum = 4

    text_off = 0x100
    data_off = (text_off + len(text_bytes) + 15) & ~15
    shstr_off = (data_off + len(data_bytes) + 15) & ~15
    shoff = (shstr_off + len(shstrtab) + 15) & ~15

    # ELF32 Header
    e_ident = (
        b"\x7fELF"
        + bytes([1, 1, 1, 0, 0])  # ELFCLASS32, ELFDATA2LSB, EV_CURRENT, ELFOSABI_NONE
        + b"\x00" * 7
    )
    # e_flags: EF_RISCV_RVC (0x1)
    ehdr = struct.pack(
        "<16sHHIIIIIHHHHHH",
        e_ident,
        2,          # ET_EXEC
        243,        # EM_RISCV
        1,          # EV_CURRENT
        text_vma,   # e_entry
        ehdr_size,  # e_phoff
        shoff,      # e_shoff
        0x1,        # e_flags (RVC)
        ehdr_size,
        phdr_size,
        phnum,
        shdr_size,
        shnum,
        3,          # e_shstrndx (.shstrtab)
    )

    # Program headers: PT_LOAD = 1
    ph_text = struct.pack(
        "<IIIIIIII",
        1, text_off, text_vma, text_vma, len(text_bytes), len(text_bytes), 5, 0x1000
    )
    ph_data = struct.pack(
        "<IIIIIIII",
        1, data_off, data_vma, data_vma, len(data_bytes), len(data_bytes), 6, 0x1000
    )

    # Section headers
    sh_null = struct.pack("<IIIIIIIIII", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
    sh_text = struct.pack(
        "<IIIIIIIIII",
        1,          # ".text"
        1,          # SHT_PROGBITS
        0x6,        # SHF_ALLOC | SHF_EXECINSTR
        text_vma,
        text_off,
        len(text_bytes),
        0, 0, 4, 0,
    )
    sh_data = struct.pack(
        "<IIIIIIIIII",
        7,          # ".data"
        1,          # SHT_PROGBITS
        0x3,        # SHF_WRITE | SHF_ALLOC
        data_vma,
        data_off,
        len(data_bytes),
        0, 0, 4, 0,
    )
    sh_shstr = struct.pack(
        "<IIIIIIIIII",
        13,         # ".shstrtab"
        3,          # SHT_STRTAB
        0,
        0,
        shstr_off,
        len(shstrtab),
        0, 0, 1, 0,
    )

    buf = bytearray(shoff + shnum * shdr_size)
    buf[0:ehdr_size] = ehdr
    buf[ehdr_size:ehdr_size + phdr_size] = ph_text
    buf[ehdr_size + phdr_size:ehdr_size + 2 * phdr_size] = ph_data
    buf[text_off:text_off + len(text_bytes)] = text_bytes
    buf[data_off:data_off + len(data_bytes)] = data_bytes
    buf[shstr_off:shstr_off + len(shstrtab)] = shstrtab

    shdrs = sh_null + sh_text + sh_data + sh_shstr
    buf[shoff:shoff + len(shdrs)] = shdrs

    Path(out_elf_path).write_bytes(buf)


def main():
    parser = argparse.ArgumentParser(description="Wrap AN7581 NPU raw binaries into ELF32")
    parser.add_argument("rv32_bin", help="Path to npu_rv32.bin")
    parser.add_argument("data_bin", help="Path to npu_data.bin")
    parser.add_argument("out_elf", help="Output ELF32 path")
    args = parser.parse_args()
    build_rv32_elf(args.rv32_bin, args.data_bin, args.out_elf)


if __name__ == "__main__":
    main()
