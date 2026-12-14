#!/usr/bin/env python3
"""Extract hardware MMIO register references from RV32IMC disassembly for clean-room interoperability."""

import argparse
import collections
import re
import sys

LUI_RE = re.compile(r"^\s*([0-9a-fA-F]+):\s+[0-9a-fA-F ]+\s+lui\s+([a-z0-9]+),\s*(0x[0-9a-fA-F]+|[0-9]+)")
ADDI_RE = re.compile(r"^\s*([0-9a-fA-F]+):\s+[0-9a-fA-F ]+\s+addi\s+([a-z0-9]+),\s*([a-z0-9]+),\s*(-?0x[0-9a-fA-F]+|-?[0-9]+)")
MEM_RE = re.compile(r"^\s*([0-9a-fA-F]+):\s+[0-9a-fA-F ]+\s+(l[bhw]u?|s[bhw])\s+[a-z0-9]+,\s*(-?0x[0-9a-fA-F]+|-?[0-9]+)\(([a-z0-9]+)\)")
BRANCH_OR_CALL_RE = re.compile(r"^\s*[0-9a-fA-F]+:\s+[0-9a-fA-F ]+\s+(jal|jalr|ret|jr|j)\b")


def is_mmio_addr(addr):
    return (0x1E000000 <= addr <= 0x1FFFFFFF) or (0x0C000000 <= addr <= 0x0C3FFFFF)


def parse_imm(token):
    return int(token, 0)


def extract_mmio_from_disasm(disasm_text):
    reg_hi = {}
    hits = []
    for line in disasm_text.splitlines():
        m_lui = LUI_RE.match(line)
        if m_lui:
            pc = int(m_lui.group(1), 16)
            rd = m_lui.group(2)
            imm = parse_imm(m_lui.group(3))
            reg_hi[rd] = (imm << 12) & 0xFFFFFFFF
            continue

        m_addi = ADDI_RE.match(line)
        if m_addi:
            pc = int(m_addi.group(1), 16)
            rd, rs1, imm = m_addi.group(2), m_addi.group(3), parse_imm(m_addi.group(4))
            if rs1 in reg_hi:
                addr = (reg_hi[rs1] + imm) & 0xFFFFFFFF
                if is_mmio_addr(addr):
                    hits.append({"pc": pc, "op": "addi", "mmio_addr": addr})
                reg_hi[rd] = addr
            elif rd in reg_hi:
                del reg_hi[rd]
            continue

        m_mem = MEM_RE.match(line)
        if m_mem:
            pc = int(m_mem.group(1), 16)
            op, imm, rs1 = m_mem.group(2), parse_imm(m_mem.group(3)), m_mem.group(4)
            if rs1 in reg_hi:
                addr = (reg_hi[rs1] + imm) & 0xFFFFFFFF
                if is_mmio_addr(addr):
                    hits.append({"pc": pc, "op": op, "mmio_addr": addr})
            continue

        if BRANCH_OR_CALL_RE.match(line):
            reg_hi.clear()

    return hits


def main():
    parser = argparse.ArgumentParser(description="Summarize MMIO register references from RV32 disassembly")
    parser.add_argument("disasm_file", help="Path to llvm-objdump disassembly file")
    parser.add_argument("--top", type=int, default=40, help="Show top N MMIO blocks")
    args = parser.parse_args()

    with open(args.disasm_file, "r", encoding="utf-8", errors="ignore") as f:
        hits = extract_mmio_from_disasm(f.read())

    by_page = collections.Counter(h["mmio_addr"] & 0xFFFFF000 for h in hits)
    by_addr = collections.Counter(h["mmio_addr"] for h in hits)
    first_pc = {}
    for h in hits:
        first_pc.setdefault(h["mmio_addr"], h["pc"])

    print(f"Total resolved MMIO hits: {len(hits)}")
    print(f"Unique MMIO addresses: {len(by_addr)}")
    print("\n=== Top MMIO 4KB Pages ===")
    for page, cnt in by_page.most_common(args.top):
        print(f"  0x{page:08X} : {cnt} refs")

    print("\n=== Key Subsystem Checks ===")
    checks = [
        ("SOE (0x1FBFA000)", 0x1FBFA000, 0x1FBFAFFF),
        ("NPU_BRIDGE (0x1EC12000)", 0x1EC12000, 0x1EC12FFF),
        ("NPU_MBOX/MIB (0x1EC0C000)", 0x1EC0C000, 0x1EC0CFFF),
        ("NPU_HOSTADPT (0x1EC0D000)", 0x1EC0D000, 0x1EC0DFFF),
        ("HW_MUTEX (0x1EC03000)", 0x1EC03000, 0x1EC03FFF),
        ("NPU_DEBUG (0x1EC05000)", 0x1EC05000, 0x1EC05FFF),
        ("NPU_CLUSTER (0x1EC06000)", 0x1EC06000, 0x1EC06FFF),
        ("CHIP_ID/VAR (0x1FB00000)", 0x1FB00000, 0x1FB00FFF),
        ("PCIE0_WIN (0x1FA90000)", 0x1FA90000, 0x1FA90FFF),
        ("PCIE1_WIN (0x1FC28000)", 0x1FC28000, 0x1FC28FFF),
        ("PLIC (0x0C000000-0x0C2FFFFF)", 0x0C000000, 0x0C2FFFFF),
    ]
    for label, lo, hi in checks:
        matched = [(a, c) for a, c in by_addr.items() if lo <= a <= hi]
        total = sum(c for _, c in matched)
        sample = ", ".join(f"0x{a:08X}@{first_pc[a]:08X}" for a, _ in sorted(matched)[:4])
        print(f"  {label:<30} : {total:4d} hits ({len(matched):3d} unique) {sample}")


if __name__ == "__main__":
    main()
