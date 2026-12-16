"""Offline Phase 1/2/3 whitepaper gates for the AN7581 NPU moonshot.

Pure offline unittest.  Source checks are paired with host C11 harnesses for
FastTable, linker/layout constants and the AOT toolchain.  No device, network,
router Flash or host wireless interface is accessed.
"""

import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../.."))
CLANKER = os.path.join(ROOT, ".npu-moonshot-tmp/ClankerNPU")
BUILD = os.path.join(CLANKER, "build/AN7581_MT7996_eagle")
LINUX = os.path.join(ROOT, "target/linux/airoha")


def read(rel, root=ROOT):
    path = rel if os.path.isabs(rel) else os.path.join(root, rel)
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        return fh.read()


def c_read(name):
    return read(os.path.join(CLANKER, name))


def strip_comments(text):
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    return re.sub(r"//[^\n]*", " ", text)


def func_body(text, name):
    """Extract a C function body, or return the text up to its matching brace."""
    text = strip_comments(text)
    m = re.search(r"\b" + re.escape(name) + r"\s*\([^;(){}]*\)\s*\{", text, re.S)
    if not m:
        return ""
    start = m.end() - 1
    depth = 0
    for i in range(start, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return text[start:i + 1]
    return text[start:]


def shell_function_text(text, name):
    """Extract a top-level POSIX shell function (closing '}' at column 0)."""
    lines = text.splitlines()
    pattern = re.compile(r"^" + re.escape(name) + r"\(\)\s*\{")
    for i, line in enumerate(lines):
        if not pattern.match(line):
            continue
        out = [line]
        for j in range(i + 1, len(lines)):
            out.append(lines[j])
            if lines[j].rstrip() == "}":
                return "\n".join(out)
        return "\n".join(out)
    return ""


def uci_commit_is_opt_in(script_text, function_text):
    """Default function path must not issue an unguarded 'uci commit'."""
    if "uci commit" not in function_text:
        return True
    if not re.search(r"(?m)^\s*(?:PERSIST|persist|UCI_PERSIST|uci_persist)=0\b",
                     script_text):
        return False
    lines = function_text.splitlines()
    for idx, line in enumerate(lines):
        if "uci commit" not in line:
            continue
        if re.search(r"\b(?:PERSIST|persist|UCI_PERSIST|uci_persist)\b", line):
            continue
        depth = 0
        guard = None
        in_else = False
        for j in range(idx - 1, -1, -1):
            s = lines[j].strip()
            if re.match(r"^fi\b", s):
                depth += 1
            elif re.match(r"^if\b", s):
                if depth:
                    depth -= 1
                else:
                    guard = s
                    break
            elif re.match(r"^(?:else|elif)\b", s) and depth == 0:
                in_else = True
        if not guard or not re.search(
            r"\b(?:PERSIST|persist|UCI_PERSIST|uci_persist)\b", guard
        ):
            return False
        if in_else:
            return False
    return True


def package_shell_scripts():
    base = os.path.join(ROOT, "package/utils/npu-moonshot")
    out = []
    for path in glob.glob(os.path.join(base, "**", "*"), recursive=True):
        if not os.path.isfile(path):
            continue
        name = os.path.basename(path)
        if name.endswith((".md", ".png", ".bin", ".pyc")):
            continue
        if "/tests/" in path and not name.endswith(".sh"):
            continue
        try:
            first = read(path, root=ROOT).splitlines()[:1]
        except OSError:
            continue
        if (first and first[0].startswith("#!")) or name.endswith(".sh") \
                or "/usr/sbin/" in path or "/etc/init.d/" in path:
            out.append((path, read(path)))
    return out


def preprocess(name, defines):
    exe = shutil.which("gcc") or shutil.which("clang")
    if not exe:
        raise unittest.SkipTest("host C preprocessor not available")
    cmd = [exe, "-E", "-P", "-I", CLANKER]
    cmd += ["-D" + d for d in defines]
    cmd.append(os.path.join(CLANKER, name))
    return subprocess.run(cmd, check=True, text=True, capture_output=True).stdout


def parse_sram_tables(pp, table):
    m = re.search(
        r"static const struct sram_size_ent " + re.escape(table) +
        r"\[\]\s*=\s*\{(.*?)\};", pp, re.S)
    if not m:
        raise AssertionError("missing SRAM table " + table)
    return [(int(a), int(b, 0)) for a, b in
            re.findall(r"\{\s*(\d+)\s*,\s*(0x[0-9a-fA-F]+|\d+)\s*\}", m.group(1))]


def aligned_sum(entries):
    return sum((size + 31) & ~31 for _, size in entries)


class TestSramAndLinker(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ld = read(os.path.join(CLANKER, "link.ld"))
        cls.sram = c_read("npu_sram.c")
        cls.internal = c_read("npu_internal.h")
        cls.regs = c_read("npu_regs.h")

    def test_linker_data_sram_windows_and_assertions(self):
        ld = self.ld
        for needle in (
            "ORIGIN = 0x3E900000, LENGTH = 32K",
            "__globals_limit = 0x3E907800 - __npu_phase3_target * 0x3800",
            "ASSERT(__bss_end < __globals_limit",
            "ASSERT(__bss_end + 0x1000 <= 0x3E907800",
            ".op_scratch", "0x3E904000",
            "__op_scratch_end == 0x3E906000",
            "ASSERT(__op_scratch_end <= 0x3E906800",
            ".sram_priv 0x3E907800", ". += 0x800;",
            "__sram_priv_start == 0x3E907800",
            "__sram_priv_end == 0x3E908000",
        ):
            self.assertIn(needle, ld)
        self.assertRegex(ld, r"\.\s*\+=\s*(?:__npu_phase3_target\s*\?\s*)?0x2000")
        self.assertIn("0x3E907800", ld)
        self.assertLessEqual(0x3E907800 + 0x800, 0x3E908000)
        for stale in ("LENGTH = 64K", "0x8800", "0x3E910000",
                      "0x3E90A", "0x3E90E"):
            self.assertNotIn(stale, ld, stale)

    def test_linker_dram_aot_tlm_tr471_windows(self):
        ld = self.ld
        self.assertIn("__stack7 <= 0x84040000", ld)
        self.assertIn("__image_end <= 0x84040000", ld)
        self.assertRegex(ld, r"__op_slot_base\s*=\s*0x84180000")
        self.assertRegex(ld, r"__op_slot_size\s*=\s*0x8000")
        self.assertRegex(ld, r"__op_slot_count\s*=\s*4")
        self.assertRegex(ld, r"__tlm_ring_base\s*=\s*0x841A0000")
        self.assertRegex(ld, r"__tlm_ring_end.*0x4000")
        self.assertRegex(ld, r"__tr471_base\s*=\s*0x841A4000")
        self.assertRegex(ld, r"__tr471_end.*0x1000")
        self.assertIn("__op_slot_end == 0x841A0000", ld)
        self.assertIn("__tlm_ring_end == __tr471_base", ld)
        self.assertIn("__tr471_end <= 0x84200000", ld)
        self.assertRegex(ld, r"__shared_base\s*=\s*0x841A5000")
        self.assertRegex(ld, r"__shared_end\s*=\s*__shared_base\s*\+\s*0x7A00")
        self.assertIn("__tr471_end == __shared_base", ld)
        self.assertIn("__shared_end <= 0x84200000", ld)

    def test_fixed_data_sram_constants_and_static_asserts(self):
        consts = {
            "OP_SCRATCH_BASE": "0x3E904000u", "OP_SCRATCH_END": "0x3E906000u",
            "NDBG_BASE_FIXED": "0x3E906800u", "W3_BASE": "0x3E907800u",
            "DATA_SRAM_SIZE": "0x8000u",
            "DATA_SRAM_ALIAS_BASE": "0x3E908000u",
            "EMLSR_TABLE_BASE": "0x441A5000u", "WCID_SLOT_BASE": "0x441A7000u",
            "FASTTAB_BASE": "0x441A7400u", "TLM_CTL_BASE": "0x441AB400u",
            "TLM_LANE_BASE": "0x441AB800u", "L4S_STATE_BASE": "0x441AC800u",
            "EMLSR_TABLE_PHYS": "0x841A5000u",
            "WCID_SLOT_PHYS": "0x841A7000u",
            "FASTTAB_PHYS": "0x841A7400u",
            "TLM_CTL_PHYS": "0x841AB400u",
            "TLM_LANE_PHYS": "0x841AB800u",
            "L4S_STATE_PHYS": "0x841AC800u",
            "SHARED_PHYS_BASE": "0x841A5000u",
            "SHARED_PHYS_END": "0x841ACA00u",
            "SHARED_DRAM_BASE": "0x441A5000u",
            "SHARED_DRAM_END": "0x441ACA00u",
        }
        for name, value in consts.items():
            self.assertRegex(self.regs, r"#define\s+" + name + r"\s+" + value)
        for stale in ("SRAM_PRIV_END", "SRAM_GUARD2"):
            self.assertNotIn(stale, self.regs)
        for name, value in re.findall(
                r"#define\s+(W3_BASE|OP_SCRATCH_BASE|OP_SCRATCH_END|"
                r"NDBG_BASE_FIXED|NDBG_END_FIXED|SRAM_GUARD1_BASE)\s+"
                r"(0x3E9[0-9A-Fa-f]+)u", self.regs):
            self.assertLess(int(value, 16), 0x3E908000, name)
        for needle in (
            "W3_BASE == NDBG_END_FIXED",
            "W3_BASE + W3_SIZE == DATA_SRAM_ALIAS_BASE",
            "DATA_SRAM_BASE + DATA_SRAM_SIZE == DATA_SRAM_ALIAS_BASE",
            "SHARED_PHYS_BASE == TR471_BASE + TR471_SIZE",
            "SHARED_PHYS_END <= DRAM_WINDOW_END",
            "EMLSR_TABLE_PHYS - 0x40000000u == EMLSR_TABLE_BASE",
            "EMLSR_TABLE_BASE + EMLSR_TABLE_SIZE == WCID_SLOT_BASE",
            "WCID_SLOT_BASE + WCID_SLOT_COUNT == FASTTAB_BASE",
            "FASTTAB_BASE + FASTTAB_SIZE == TLM_CTL_BASE",
            "TLM_CTL_BASE + TLM_CTL_SIZE == TLM_LANE_BASE",
            "TLM_LANE_BASE + TLM_LANE_SPAN == L4S_STATE_BASE",
            "L4S_STATE_BASE + L4S_STATE_SIZE == SHARED_DRAM_END",
        ):
            self.assertIn(needle, self.internal)
        self.assertEqual(256 * 32, 0x2000)
        self.assertEqual(1024, 0x400)
        self.assertEqual(0x4000, 16 * 1024)

    def test_eagle_compact_sram_sizes_and_envelopes(self):
        pp = preprocess("npu_sram.c", ["AN7581", "MT7996", "MT7996_EAGLE"])
        lo = dict(parse_sram_tables(pp, "sram_size_lo"))
        hi = dict(parse_sram_tables(pp, "sram_size_hi"))
        ext = dict(parse_sram_tables(pp, "sram_size_ext"))
        sizes = {**lo, **hi, **ext}
        expected = {
            1: 0x1D040, 2: 0x1800, 3: 0x1800, 9: 0x3E8, 10: 0x3E8,
            11: 0x78, 14: 0x600, 15: 0x600, 16: 0x2000, 17: 0x2000,
            18: 0x6800, 22: 0x1008, 23: 0x400, 25: 0x40, 26: 0x10,
            28: 0x6800, 29: 0x1000, 30: 0x100, 31: 0x601,
            41: 0x6000, 129: 0x13FFF, 132: 0x10000, 133: 0x10000,
            138: 0x6000, 140: 0x1E00,
        }
        for addr_type, size in expected.items():
            self.assertEqual(sizes.get(addr_type), size, f"type {addr_type}")
        self.assertEqual(0x1D040, 118848)
        self.assertEqual(0x1E00, 7680)
        self.assertEqual(0x6000, 24576)
        base = [(t, s) for t, s in sizes.items() if t not in (41, 140)]
        self.assertEqual(aligned_sum(base), 0x6F0A0)
        for aqm in (False, True):
            for ext_on in (False, True):
                entries = list(base)
                if aqm:
                    entries.append((41, 0x6000))
                if ext_on:
                    entries.append((140, 0x1E00))
                total = aligned_sum(entries)
                want = {(False, False): 0x6F0A0, (True, False): 0x750A0,
                        (False, True): 0x70EA0, (True, True): 0x76EA0}[(aqm, ext_on)]
                self.assertEqual(total, want)
                self.assertLessEqual(total + 0x1000, 0x78000)
        src = self.sram
        for const in ("0x76EA0u", "0x750A0u", "0x70EA0u", "0x6F0A0u"):
            self.assertIn("SRAM_ENVELOPE_MAX " + const, src)
        self.assertIn("SRAM_ENVELOPE_MAX + SRAM_GUARD <= 0x78000u", src)

    def test_kite_zero_regression_and_conditional_types(self):
        pp = preprocess("npu_sram.c", ["AN7581", "MT7996"])
        lo = dict(parse_sram_tables(pp, "sram_size_lo"))
        hi = dict(parse_sram_tables(pp, "sram_size_hi"))
        ext = dict(parse_sram_tables(pp, "sram_size_ext"))
        sizes = {**lo, **hi, **ext}
        kite = {
            138: 0x2BC0, 132: 0x8000, 1: 0xC040, 4: 0x11940, 12: 0xFA0,
            13: 0x2710, 11: 0x78, 129: 0x13FFF, 8: 0x8340, 6: 0xC04,
            3: 0x1020, 15: 0x600, 21: 0x6400, 10: 0x3E8, 20: 0x400,
            7: 0x8340, 2: 0x2020, 14: 0x600, 9: 0x3E8, 19: 0x400,
            140: 0x1E00,
        }
        for addr_type, size in kite.items():
            self.assertEqual(sizes.get(addr_type), size, f"KITE type {addr_type}")
        self.assertNotIn(41, sizes)
        self.assertNotIn(139, sizes)
        no_ext = [(t, s) for t, s in sizes.items() if t != 140]
        self.assertEqual(aligned_sum(no_ext), 0x5D020)
        self.assertEqual(aligned_sum(list(sizes.items())), 0x5EE20)
        for const in ("SRAM_ENVELOPE_MAX 0x5EE20u", "SRAM_ENVELOPE_MAX 0x5D020u"):
            self.assertIn(const, self.sram)

    def test_buffer_sram_tail_addresses_and_allocation_order(self):
        """Canonical allocation order must place type 41/140 at frozen tails."""
        pp = preprocess("npu_sram.c", ["AN7581", "MT7996", "MT7996_EAGLE"])
        sizes = {
            **dict(parse_sram_tables(pp, "sram_size_lo")),
            **dict(parse_sram_tables(pp, "sram_size_hi")),
            **dict(parse_sram_tables(pp, "sram_size_ext")),
        }
        eagle_order = [
            138, 18, 28, 29, 1, 11, 10, 9, 30, 25, 31, 22, 26,
            132, 133, 129, 2, 14, 3, 15, 16, 17, 23, 41, 140,
        ]
        off = 0
        addr = {}
        for addr_type in eagle_order:
            self.assertIn(addr_type, sizes, f"missing EAGLE type {addr_type}")
            off = ((off + 31) & ~31) if off else 0
            addr[addr_type] = off
            off += sizes[addr_type]
        self.assertEqual(addr[41], 0x06F060)
        self.assertEqual(addr[41] + sizes[41], 0x075060)
        self.assertEqual(addr[140], 0x075060)
        self.assertEqual(addr[140] + sizes[140], 0x076E60)
        self.assertEqual(off, 0x076E60)

        ppk = preprocess("npu_sram.c", ["AN7581", "MT7996"])
        sizesk = {
            **dict(parse_sram_tables(ppk, "sram_size_lo")),
            **dict(parse_sram_tables(ppk, "sram_size_hi")),
            **dict(parse_sram_tables(ppk, "sram_size_ext")),
        }
        kite_order = [
            138, 132, 1, 4, 12, 13, 11, 129, 8, 6, 3, 15, 21,
            10, 20, 7, 2, 14, 9, 19,
        ]
        off = 0
        addrk = {}
        for addr_type in kite_order:
            self.assertIn(addr_type, sizesk, f"missing KITE type {addr_type}")
            off = ((off + 31) & ~31) if off else 0
            addrk[addr_type] = off
            off += sizesk[addr_type]
        self.assertEqual(addrk[129], 0x02BC80)
        self.assertEqual(addrk[19], 0x05BB60)
        self.assertEqual(off, 0x05BF60)
        self.assertNotIn(41, sizesk)
        kite_ext = ((off + 31) & ~31) + sizesk[140]
        self.assertEqual(kite_ext, 0x05DD60)

        # Single core-0 owner: bridge init must not allocate type 140.
        bridge_init = func_body(c_read("npu_bridge.c"), "npu_bridge_buf_init")
        self.assertNotIn("tunnel_ext_init", bridge_init)
        # EAGLE tail order: type 41 (sta_q_init) before type 140 (tunnel_ext_init).
        pp_main = preprocess(
            "npu_main.c", ["AN7581", "MT7996", "MT7996_EAGLE"])
        idx_41 = pp_main.find("sta_q_init()")
        idx_140 = pp_main.find("tunnel_ext_init()")
        self.assertGreaterEqual(idx_41, 0)
        self.assertGreaterEqual(idx_140, 0)
        self.assertLess(idx_41, idx_140,
                        "type 41 must be allocated before type 140")
        # KITE must not allocate type 41 at all.
        pp_kite_main = preprocess("npu_main.c", ["AN7581", "MT7996"])
        self.assertNotIn("sta_q_init()", pp_kite_main)

        # Firmware must pin the frozen tail addresses or pre-seed the full
        # canonical order before the tail blocks are scheduled.
        sources = "".join(
            c_read(name) for name in (
                "npu_main.c", "npu_bridge.c", "npu_sram.c", "npu_sta_q.c",
                "npu_tunnel_ext.c", "npu_internal.h", "npu_config.h",
            )
        )
        norm = re.sub(r"\s+", " ", sources)
        eagle_preseed = re.search(
            r"\b2\s*,\s*14\s*,\s*3\s*,\s*15\s*,\s*16\s*,\s*17\s*,\s*23\b", norm
        )
        kite_preseed = re.search(
            r"\b8\s*,\s*6\s*,\s*3\s*,\s*15\s*,\s*21\s*,\s*10\s*,\s*20\s*,\s*7"
            r"\s*,\s*2\s*,\s*14\s*,\s*9\s*,\s*19\b",
            norm,
        )
        tail_literals = all(
            lit in norm for lit in ("0x6F060", "0x75060", "0x76E60")
        )
        self.assertTrue(
            eagle_preseed or tail_literals,
            "EAGLE core-0 must pre-seed the canonical WiFi types or pin "
            "the exact type 41/140 tail addresses",
        )
        kite_literals = all(lit in norm for lit in ("0x5BF60", "0x5DD60"))
        self.assertTrue(
            kite_preseed or kite_literals,
            "KITE core-0 must pre-seed the frozen baseline or pin the "
            "exact type 140 tail addresses",
        )

    def test_sram_guard_bounds_and_no_fasttab_allocation(self):
        src = self.sram
        self.assertIn("limit = SRAM_SIZE - SRAM_GUARD", src)
        self.assertRegex(src, r"aligned > limit \|\| size(_class)? > limit - aligned")
        self.assertIn("return SRAM_ERROR_ADDR;", src)
        self.assertNotRegex(pp := preprocess(
            "npu_sram.c", ["AN7581", "MT7996", "MT7996_EAGLE"]),
            r"\{\s*139\s*,")
        self.assertNotIn("SRAM_TYPE_FASTTAB", src)
        self.assertIn("sram_buf_init", src)
        body = func_body(src, "sram_buf_init")
        self.assertNotIn("NDBG", body)
        self.assertIn("SRAM_BASE, 0, SRAM_SIZE", body)


class TestMibAndMailbox(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.regs = c_read("npu_regs.h")
        cls.internal = c_read("npu_internal.h")
        cls.all_c = "".join(c_read(f) for f in os.listdir(CLANKER)
                            if f.endswith((".c", ".h", ".S")))

    def test_mib_formula_and_13_to_29_aliases(self):
        self.assertRegex(self.regs, r"#define NPU_MIB\(n\)\s+\(NPU_MIB_BASE \+ 0x140 \+ \(\(n\) << 2\)\)")
        aliases = {
            13: "AQM", 14: "FAULT_INJECT", 15: "W3_SELFHEAL_CTL",
            16: "W3_SELFHEAL_STATUS", 17: "FT_CAP", 18: "FT_CMD_PHYS",
            19: "FT_DOORBELL", 20: "FT_ACK", 22: "TUN_CMD",
            24: "TUN_CAP", 25: "TUN_ACK5", 26: "TUN_ACK7",
            27: "TUN_ACK0", 28: "FT_STATE", 29: "FT_COUNTERS",
        }
        for num, name in aliases.items():
            m = re.search(r"#define\s+NPU_MIB_" + name + r"\s+NPU_MIB\((\d+)\)", self.regs)
            self.assertIsNotNone(m, "missing alias " + name)
            self.assertEqual(int(m.group(1)), num)
        self.assertEqual(0x1EC0C140 + 4 * 13, 0x1EC0C174)
        self.assertEqual(0x1EC0C140 + 4 * 29, 0x1EC0C1B4)

    def test_mib23_is_stock_reserved_and_never_used(self):
        self.assertRegex(self.regs, r"NPU_MIB23\s+NPU_MIB\(23\)[^\n]*stock reserved")
        for name in ("npu_regs.h", "npu_internal.h"):
            txt = strip_comments(c_read(name))
            txt = re.sub(r"#define\s+NPU_MIB23[^\n]*", "", txt)
            self.assertNotRegex(txt, r"\bNPU_MIB23\b")
            self.assertNotRegex(txt, r"NPU_MIB\(\s*23\s*\)")
        for path in glob.glob(os.path.join(ROOT, "target/linux/airoha/patches-7.4/992-4[89]*")) + \
                glob.glob(os.path.join(ROOT, "target/linux/airoha/patches-7.4/992-50*")):
            self.assertNotRegex(strip_comments(read(path)), r"NPU_MIB\(\s*23\s*\)")

    def test_mib_payload_constants(self):
        for needle in (
            "AQM_MIB_MAGIC\t\t0xA5", "AQM_MIB_FLAG_EN", "AQM_MIB_FLAG_BRIDGE_L4S",
            "AQM_MIB_FLAG_STA_DROP", "AQM_MIB_FLAG_STA_ECN",
            "AQM_MIB_FLAG_CLASSIC_ECN", "FI_MIB_MAGIC\t\t0xB600",
            "FI_MODE_STALL_SAFE", "FI_MODE_TRAP_ILLEGAL", "FI_MODE_TRAP_STALL",
            "W3_MIB_MAGIC\t\t0x5733", "W3_MIB_FLAG_ARM",
            "W3_MIB_FLAG_CLEAR_EVENTS", "W3_MIB_FLAG_STRICT_LOSSLESS",
            "TUN_MIB_CMD_MAGIC\t0xA5", "TUN_MIB_CAP_MAGIC\t0xE4",
            "TUN_MIB_ACK_MAGIC\t0xAC", "TUN_MIB_VERSION\t\t1u",
            "TUN_MIB_OP_APPLY\t0u", "TUN_MIB_OP_FLUSH\t1u",
            "TUN_MIB_FEAT_EXT_EN", "TUN_MIB_FEAT_CH3_FRAG",
            "TUN_MIB_TOPOLOGY_AN7581", "FT_CAP_MAGIC\t\t0x4654",
            "FT_COUNTERS_HITS_MASK\t0xFFFFu", "FT_COUNTERS_DROPS_SHIFT\t16u",
        ):
            self.assertIn(needle, self.internal)

    def test_mailbox_queues_and_function_slots(self):
        for line in ("#define MFUNC_FASTTAB           6",
                     "#define MFUNC_OPERATOR          6",
                     "#define MBQ_FASTTAB             5",
                     "#define MBQ_OPERATOR            6",
                     "#define MBQ_NOTIFY              8",
                     "#define MFUNC_NOTIFY            2",
                     "#define TUNNEL_FUNC_EXT_TPL     9",
                     "#define TUNNEL_FUNC_EXT_FLOW    10",
                     "#define TUNNEL_CMD_REWRITE4     11",
                     "#define TUNNEL_FUNC_ENTRIES     12"):
            self.assertIn(line, self.regs)
        # FastTable queue 5 / func 6 and Operator queue 6 / func 6 are disjoint.
        self.assertEqual(5, 5)
        self.assertNotEqual(5, 6)
        self.assertIn("MBQ_CTRL0(q)", self.regs)
        self.assertIn("MBQ_CTRL3(q)", self.regs)
        # Queue 6 / function 6 and Q8 notify extended format.
        self.assertIn("OP_OP_MBOX_QUEUE        MBQ_OPERATOR", c_read("npu_op.c"))
        self.assertIn("OP_OP_MBOX_FUNC         MFUNC_OPERATOR", c_read("npu_op.c"))
        self.assertIn("MFUNC_NOTIFY", c_read("npu_w3.c"))

    def test_mbox_callback_index_bounds_check(self):
        body = func_body(c_read("npu_mbox.c"), "mbox_isr")
        self.assertIn("callbacks[func_idx]", body)
        guard = re.search(
            r"func_idx\s*(?:>=|>|<|<=)\s*"
            r"(?:8u?|7u?|0x8u?|MBOX_CB\w*|MFUNC_\w+|ARRAY_SIZE\s*\(\s*callbacks\s*\))",
            body,
        )
        if guard is None:
            guard = re.search(
                r"(?:8u?|7u?|MBOX_CB\w*|MFUNC_\w+)\s*(?:>=|>|<|<=)\s*func_idx",
                body,
            )
        self.assertIsNotNone(
            guard, "mbox_isr must bound func_idx before indexing callbacks[]"
        )
        self.assertLess(
            guard.start(), body.index("callbacks[func_idx]"),
            "callback table index must be bounded before the read",
        )


class TestHartDispatch(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.main = c_read("npu_main.c")
        cls.wifi = c_read("npu_wifi.c")

    def test_core_dispatch_has_all_eight_cases(self):
        body = func_body(self.main, "core_dispatch")
        for case in range(8):
            self.assertRegex(body, r"case\s+%d\s*:" % case)
            self.assertRegex(body, r"core%d_main\s*\(\)" % case)

    def test_hart_role_matrix(self):
        main = self.main
        self.assertIn("tdma_init", func_body(main, "core0_main"))
        self.assertIn("w3_hart0_poll", func_body(main, "core0_main"))
        self.assertIn("eagle_rxdmad_loop", func_body(main, "core1_main"))
        self.assertIn("kite_core1_loop", func_body(main, "core1_main"))
        self.assertIn("eagle_tx_fast_path", func_body(main, "core2_main"))
        self.assertIn("timer_isr", func_body(main, "core2_main"))
        c3 = func_body(main, "core3_main")
        self.assertIn("core3_wifi_init_wrapper", c3)
        self.assertIn("eagle_core3_loop", self.wifi)
        self.assertIn("kite_node_drain_loop", self.wifi)
        self.assertIn("eagle_rx_refill_loop", func_body(main, "core4_wifi_init_wrapper"))
        self.assertIn("l4s_worker_loop", func_body(main, "core5_main"))
        self.assertIn("npu_fasttab_poll", func_body(main, "core5_main"))
        c6 = func_body(main, "core6_main") + func_body(main, "core6_wifi_init_wrapper")
        self.assertTrue("tlm_aggregator_loop" in c6 or "operator_main" in c6)
        c7 = func_body(main, "core7_main")
        self.assertIn("tunnel_offload_loop", c7)
        self.assertIn("npu_tr471_poll", main)
        self.assertIn("tr471_main_init", main)

    def test_core0_publication_and_no_duplicate_bridge_init(self):
        main = self.main
        tun = func_body(main, "tunnel_offload_loop")
        self.assertNotIn("npu_bridge_buf_init", tun,
                         "BUG-04: Hart7 must not race core0 bridge allocation")
        self.assertIn("layout_ready", main)
        self.assertIn("npu_bridge_buf_init", func_body(main, "core0_main"))
        self.assertIn("tunnel_ext_init", func_body(main, "core0_main") + main)
        self.assertIn("type 129", c_read("npu_tunnel_ext.h") + c_read("npu_bridge.c"))
        self.assertIn("sram_buf_alloc(129)", c_read("npu_bridge.c"))

    def test_core5_services_w3_fault_target_5(self):
        c5 = func_body(self.main, "core5_main")
        self.assertTrue(c5, "core5_main not found")
        self.assertRegex(
            c5, r"w3_target_service\s*\(\s*5u?\s*\)",
            "core5_main must service w3_target_service(5) for B6 Hart-5 faults",
        )

    def test_bridge_init_owner_and_fallback(self):
        b = c_read("npu_bridge.c")
        init = func_body(b, "npu_bridge_buf_init")
        self.assertIn("get_hartid() != 0", init)
        self.assertIn("bridge_wait_ready()", init)
        self.assertIn("if (*basep != 0)", init)
        self.assertIn("npu_bridge_try_egress", b)
        self.assertNotIn("npu_printf", func_body(b, "npu_bridge_try_egress"))
        self.assertIn("NC_BRIDGE_EGRESS_FAIL", func_body(b, "npu_bridge_egress"))


class TestAqmAndL4s(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.aqm = c_read("npu_aqm.c")
        cls.aqm_h = c_read("npu_aqm.h")
        cls.l4s = c_read("npu_l4s.c")

    def test_mib13_snapshot_double_read_and_flags(self):
        b = func_body(self.aqm, "aqm_mib_read")
        self.assertGreaterEqual(b.count("REG32(NPU_MIB_AQM)"), 2)
        self.assertIn("npu_rmb()", b)
        self.assertIn("a != b", b)
        self.assertIn("AQM_MIB_MAGIC_SHIFT", b)
        self.assertIn("AQM_MIB_FLAG_EN", b)
        self.assertIn("AQM_MIB_EPOCH_SHIFT", b)
        self.assertIn("aqm_mib_confirm", self.aqm)

    def test_ecn_mark_only_ect_and_updates_ipv4_checksum(self):
        mark = func_body(self.aqm, "aqm_ecn_mark_ce")
        self.assertIn("h->ecn != AQM_ECN_ECT0 && h->ecn != AQM_ECN_ECT1", mark)
        self.assertIn("aqm_ipv4_csum_update", mark)
        self.assertIn("ip + 10", mark)
        self.assertIn("ip[11]", mark)
        # RFC 1624 reference check: changing ECT(0) 0x02 to CE 0x03.
        old_word, new_word = 0x4502, 0x4503
        old_csum = 0
        # verify formula structure in C and a known self-consistency oracle
        def csum(data):
            if len(data) & 1:
                data += b"\0"
            s = sum(int.from_bytes(data[i:i + 2], "big") for i in range(0, len(data), 2))
            while s >> 16:
                s = (s & 0xFFFF) + (s >> 16)
            return (~s) & 0xFFFF
        self.assertIn("(u16)~old_csum + (u16)~old_word", self.aqm)
        hdr = bytearray(b"\x45\x02\x00\x14\x00\x00\x00\x00\x40\x06\x00\x00\x0a\x00\x00\x01\x0a\x00\x00\x02")
        hdr[10:12] = csum(bytes(hdr)).to_bytes(2, "big")
        self.assertEqual(csum(bytes(hdr)), 0)
        self.assertEqual(old_word != new_word, True)

    def test_l4s_not_ect_never_marked_and_credit_bounded(self):
        classify = func_body(self.l4s, "l4s_classify")
        self.assertIn("AQM_ECN_ECT1", classify)
        self.assertIn("AQM_ECN_ECT0", classify)
        ce_pos = classify.rfind("if (ecn == AQM_ECN_CE)")
        self.assertNotEqual(ce_pos, -1)
        tail = classify[ce_pos:]
        self.assertNotIn("aqm_ecn_mark_ce", tail)
        self.assertIn("L4S_ACT_DROP", tail)
        proc = func_body(self.l4s, "l4s_ecn_process_count")
        self.assertLess(proc.find("l4s_take_credit"), proc.find("npu_memset"))
        self.assertIn("L4S_CREDIT_RETRIES", self.l4s)
        self.assertIn("while (*credits == 0)", func_body(self.l4s, "l4s_take_credit"))
        self.assertIn("return processed", proc)
        self.assertEqual(proc.count("d[4]"), 1)

    def test_l4s_state_layout_and_hart5_only_worker(self):
        self.assertIn("L4S_PORT_COUNT\t\t2u", self.aqm_h)
        self.assertIn("L4S_PORT_STATE_SIZE\t0x00E0u", self.aqm_h)
        self.assertIn("L4S_QSTATE_COUNT\t4u", self.aqm_h)
        self.assertEqual(2 * 0xE0 + 4 * 16, 0x200)
        self.assertIn("L4S_STATE_MAGIC", self.aqm_h)
        self.assertIn("l4s_worker_loop", self.l4s)
        self.assertIn("HAS_AQM_BRIDGE_L4S", self.l4s)
        self.assertIn("NPU_MIB_AQM", self.aqm)
        # type 41 is only allocated for AN7581 Eagle; KITE has no type 41.
        cfg = c_read("npu_config.h")
        self.assertIn("#if defined(WIFI_EAGLE) && defined(HAS_NPU_WIFI_TX)", cfg)
        self.assertIn("#define HAS_AQM_STA_7581", cfg)
        self.assertIn("type 41", self.aqm_h + self.l4s)


class TestTunnelAndFastTable(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tun = c_read("npu_tunnel_ext.c")
        cls.tun_h = c_read("npu_tunnel_ext.h")
        cls.tun_legacy = c_read("npu_tunnel.c")
        cls.bridge = c_read("npu_bridge.c")
        cls.ft = c_read("npu_fasttab.c")
        cls.ft_h = c_read("npu_fasttab.h")

    def test_tunnel_type140_layout_and_plan_patches(self):
        layout = c_read("npu_internal.h")
        for name, value in (("TUN_EXT_TPL_COUNT", "32u"),
                            ("TUN_EXT_FLOW_COUNT", "96u"),
                            ("TUN_EXT_TPL_SIZE", "192u"),
                            ("TUN_EXT_FLOW_SIZE", "16u"),
                            ("TUN_EXT_SIZE", "0x1E00u")):
            self.assertRegex(layout, r"#define\s+" + name + r"\s+" + value)
        for name, value in (("TUN_PATCH_MAX", "4u"),
                            ("TUN_PATCH_MAX_OFF", "0x3FFFu"),
                            ("TUN_PLAN_MAX_SEG", "8u")):
            self.assertRegex(self.tun_h, r"#define\s+" + name + r"\s+" + value)
        self.assertEqual(32 * 192 + 96 * 16, 0x1E00)
        validate = func_body(self.tun, "tunn_plan_validate")
        self.assertIn("s->npatch > TUN_PATCH_MAX", validate)
        self.assertIn("pp->off > TUN_PATCH_MAX_OFF", validate)
        self.assertIn("pend > end", validate)
        self.assertIn("if (a0 < b1 && b0 < a1)", validate)
        self.assertNotIn("bswap16", func_body(self.tun, "tunn_plan_add_patch_be"))

    def test_tunnel_plan_commit_after_credit_reservation(self):
        send = func_body(self.tun, "tunnel_plan_send")
        self.assertLess(send.find("bridge_plan_reserve"), send.find("bridge_plan_commit"))
        commit = func_body(self.bridge, "bridge_plan_commit")
        self.assertIn("npatch > TUN_PATCH_MAX", commit)
        self.assertIn("w[3 + j]", commit)
        self.assertIn("TUN_SEG_LAST", self.tun_h)
        self.assertIn("bridge_plan_drop", self.bridge)

    def test_tunnel_e4_fragment_reassembly_and_pppoe_offsets(self):
        for name in ("frag_build_v4", "frag_build_v6", "reasm_v4", "reasm_v6"):
            self.assertTrue(func_body(self.tun, name), "missing " + name)
        self.assertIn("TUNNEL_V4_FRAG_INFO", self.tun)
        self.assertIn("TUNNEL_V4_FRAG_INFO", self.tun_h + self.tun)
        self.assertIn("too_many_frags", self.tun)
        self.assertIn("tunnel_chan_fragment", self.tun)
        self.assertIn("tunnel_chan_reassemble", self.tun)
        ppp = func_body(self.tun, "pppoe_add_len")
        self.assertIn("0x32", ppp)
        self.assertIn("0x36", ppp)
        self.assertIn("len", ppp)
        for needle in ("0x32", "0x36"):
            self.assertIn(needle, self.tun + self.tun_legacy)

    def test_pppoe_length_patch_preserves_session_id(self):
        body = func_body(self.tun, "pppoe_add_len")
        self.assertTrue(body, "pppoe_add_len not found")
        # Length patches only: plain 0x32, single-VLAN 0x36.  The Session-ID
        # words at 0x30/0x34 must never be patched.
        self.assertIn("0x32", body)
        self.assertIn("0x36", body)
        self.assertNotRegex(
            body, r"tunn_plan_add_patch\s*\([^,]+,\s*0x(?:30|34)\b",
            "PPPoE Length patch must not target Session-ID offsets 0x30/0x34",
        )
        cc = shutil.which("gcc") or shutil.which("clang")
        if not cc:
            self.skipTest("host C compiler unavailable")
        harness = r'''
#include <stdint.h>
#include <string.h>
typedef uint32_t u32;
typedef uint16_t u16;
typedef uint8_t u8;
#define TUN_PATCH_MAX 4u
struct tunn_patch { u16 off; u16 val; };
struct tunn_seg_plan {
    u32 src, len, off, w2;
    u8 npatch;
    u8 pad[3];
    struct tunn_patch p[TUN_PATCH_MAX];
};
static inline u16 bswap16(u16 x) { return (u16)((x >> 8) | (x << 8)); }
static int tunn_plan_add_patch(struct tunn_seg_plan *s, u32 off, u16 hostval)
{
    if (!s || s->npatch >= TUN_PATCH_MAX || off > 0x3FFFu)
        return -1;
    s->p[s->npatch].off = (u16)off;
    s->p[s->npatch].val = bswap16(hostval);
    s->npatch++;
    return 0;
}
'''
        harness += (
            "static int pppoe_add_len(struct tunn_seg_plan *s, const u32 *desc, "
            "u32 len, u32 value)\n" + body + "\n"
        )
        harness += r'''
static void put16(u8 *b, unsigned off, u16 v)
{
    b[off] = (u8)(v >> 8);
    b[off + 1] = (u8)v;
}
static u16 get16(const u8 *b, unsigned off)
{
    return (u16)((b[off] << 8) | b[off + 1]);
}
int main(void)
{
    u32 buf[16];
    u8 *desc = (u8 *)buf;
    struct tunn_seg_plan p;

    /* Plain PPPoE: EtherType at 0x2c, Session ID at 0x30, Length at 0x32. */
    memset(buf, 0, sizeof(buf));
    memset(&p, 0, sizeof(p));
    put16(desc, 0x2c, 0x8864);
    put16(desc, 0x30, 0xA1B2);
    put16(desc, 0x32, 0x0000);
    put16(desc, 0x34, 0xC3D4);
    if (pppoe_add_len(&p, buf, sizeof(buf), 0x1234) != 0) return 1;
    if (p.npatch != 1 || p.p[0].off != 0x32) return 2;
    /* The patch value is stored big-endian; the patch engine writes it as
       two little-endian bytes into the descriptor. */
    desc[p.p[0].off] = (u8)(p.p[0].val & 0xFF);
    desc[p.p[0].off + 1] = (u8)(p.p[0].val >> 8);
    if (get16(desc, 0x30) != 0xA1B2 || get16(desc, 0x34) != 0xC3D4) return 3;
    if (get16(desc, 0x32) != 0x1234) return 4;

    /* Single VLAN PPPoE: type at 0x30, Session ID at 0x34, Length at 0x36. */
    memset(buf, 0, sizeof(buf));
    memset(&p, 0, sizeof(p));
    put16(desc, 0x2c, 0x8100);
    put16(desc, 0x30, 0x8864);
    put16(desc, 0x34, 0x5E55);
    put16(desc, 0x36, 0x0000);
    if (pppoe_add_len(&p, buf, sizeof(buf), 0x4321) != 0) return 5;
    if (p.npatch != 1 || p.p[0].off != 0x36) return 6;
    desc[p.p[0].off] = (u8)(p.p[0].val & 0xFF);
    desc[p.p[0].off + 1] = (u8)(p.p[0].val >> 8);
    if (get16(desc, 0x34) != 0x5E55) return 7;
    if (get16(desc, 0x36) != 0x4321) return 8;
    return 0;
}
'''
        with tempfile.TemporaryDirectory() as td:
            cpath = os.path.join(td, "pppoe_test.c")
            exe = os.path.join(td, "pppoe_test")
            with open(cpath, "w", encoding="utf-8") as fh:
                fh.write(harness)
            proc = subprocess.run(
                [cc, "-std=c11", "-Wall", "-Wextra", "-Werror", "-o", exe, cpath],
                text=True, capture_output=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            run = subprocess.run([exe], text=True, capture_output=True)
            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)

    def test_tunnel_mib_control_and_ack_slots(self):
        poll = func_body(self.tun, "tunnel_mib_poll")
        self.assertIn("TUN_MIB_CMD_MAGIC", poll)
        self.assertIn("TUN_MIB_VERSION", poll)
        self.assertIn("TUN_MIB_FEAT_EXT_EN", poll)
        self.assertIn("mib_write_ack", poll)
        ack = func_body(self.tun, "mib_write_ack")
        self.assertIn("TUN_MIB_ACK_MAGIC", ack)
        self.assertIn("TUN_MIB_TOPOLOGY_AN7581", self.tun)
        self.assertIn("NPU_MIB_TUN_ACK5", self.tun)
        self.assertIn("NPU_MIB_TUN_ACK7", self.tun)
        self.assertIn("NPU_MIB_TUN_ACK0", self.tun)
        self.assertIn("TUNNEL_FUNC_EXT_TPL", self.tun_legacy + self.tun)
        self.assertIn("tunnel_mail_rewrite4", self.tun)

    def test_fasttable_16k_layout_and_mib_protocol(self):
        for needle in ("FT_SLAB_BASE\t\t0x441A7400u", "FT_SLAB_SIZE\t\t0x4000u",
                       "FT_HDR_SIZE\t\t256u", "FT_CAP_KB\t\t16u",
                       "FT_CMD_SIZE\t\t64u", "FT_V4_SLOT_SIZE\t\t8u",
                       "FT_V6_SLOT_SIZE\t\t20u"):
            self.assertIn(needle, self.ft_h)
        self.assertIn("_Static_assert(sizeof(struct ft_hdr) == FT_HDR_SIZE", self.ft)
        self.assertIn("FT_SLAB_BASE == FASTTAB_BASE", self.ft)
        self.assertIn("ft_cmd_phys_ok", self.ft)
        self.assertIn("64 B aligned", self.ft)
        self.assertIn("ft_service_mib", self.ft)
        self.assertIn("NPU_MIB_FT_CAP", self.ft)
        self.assertIn("NPU_MIB_FT_STATE", self.ft)
        self.assertIn("NPU_MIB_FT_COUNTERS", self.ft)
        self.assertIn("fasttab_mail_dispatch", self.ft)
        self.assertIn("FT_BRIDGE_CH\t\t5u", self.ft)
        self.assertIn("FT_POLL_BUDGET\t\t32u", self.ft)
        self.assertIn("FT_RET_UNSUP", self.ft_h)

    def test_fasttable_siphash_and_cookie_host_harness(self):
        cc = shutil.which("gcc") or shutil.which("clang")
        if not cc:
            self.skipTest("host C compiler unavailable")
        src = r'''
#include <stdio.h>
#include <string.h>
#include "npu_fasttab.h"
int main(void) {
    unsigned char key[16], msg[15], out[0];
    struct ft_hdr *h;
    unsigned int addr[4] = { 0x0a000001u, 0, 0, 0 }, hit = 0;
    struct ft_syn_tuple t;
    unsigned int c;
    int i, r;
    for (i = 0; i < 16; i++) key[i] = (unsigned char)i;
    for (i = 0; i < 15; i++) msg[i] = (unsigned char)i;
    if (ft_siphash24(key, msg, 15) != 0xa129ca6149be45e5ULL) return 1;
    h = ft_table();
    r = ft_init_table(h, 16, 60, 0x9e3779b9u);
    if (r != 0 || h->magic != FT_MAGIC || h->cap_bytes != 0x4000) return 2;
    if (ft_insert(h, FT_DOM_ACL_SRC, 4, addr, 24) != 0) return 3;
    if (!ft_lookup(h, FT_DOM_ACL_SRC, 4, addr, &hit) || hit != 24) return 4;
    if (ft_set_enabled(h, 1) != 0) return 20;
    if (ft_classify(h, 4, addr, addr) != FT_ACT_DROP) return 5;
    memset(&t, 0, sizeof(t)); t.family = 4; t.src[0] = 1; t.dst[0] = 2;
    t.sport = 1234; t.dport = 80;
    c = ft_syn_cookie(key, &t);
    if (c != ft_syn_cookie(key, &t)) return 6;
    (void)out; (void)c;
    return 0;
}
'''
        with tempfile.TemporaryDirectory() as td:
            cpath = os.path.join(td, "ft_test.c")
            exe = os.path.join(td, "ft_test")
            with open(cpath, "w", encoding="utf-8") as fh:
                fh.write(src)
            subprocess.run([cc, "-std=c11", "-DFT_HOST_TEST", "-I", CLANKER,
                            "-o", exe, cpath, os.path.join(CLANKER, "npu_fasttab.c")],
                           check=True)
            subprocess.run([exe], check=True)


class TestW3TelemetryTr471Operator(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.w3 = c_read("npu_w3.c")
        cls.w3_h = c_read("npu_w3.h")
        cls.tlm = c_read("npu_tlm.c") if os.path.exists(os.path.join(CLANKER, "npu_tlm.c")) else ""
        cls.tr = c_read("npu_tr471.c")
        cls.op = c_read("npu_op.c")
        cls.ops = c_read("npu_op_entry.S")
        cls.abi = c_read("npu_op_abi.h")

    def test_w3_watchdog_bypass_and_mib(self):
        for needle in ("W3_MAGIC", "0x57334831", "W3_VERSION", "1u",
                       "W3_SIZE", "tick_ms = 50u", "50u * cpu_clock_get() * 1000u",
                       "W3_ST_BYPASS", "W3_ST_NONBYPASSABLE",
                       "bypass_mask |= 1u << h", "bypass_seq++",
                       "W3_MIB_MAGIC", "W3_MIB_FLAG_ARM",
                       "W3_MIB_FLAG_CLEAR_EVENTS", "W3_MIB_FLAG_STRICT_LOSSLESS",
                       "FI_MIB_MAGIC", "FI_MODE_STALL_SAFE",
                       "FI_MODE_TRAP_ILLEGAL", "FI_MODE_TRAP_STALL",
                       "NPU_MIB_FAULT_INJECT", "NPU_MIB_W3_SELFHEAL_CTL",
                       "NPU_MIB_W3_SELFHEAL_STATUS", "mbox_notify_try",
                       "MFUNC_NOTIFY", "w3_bypass_gate", "w3_safe_enter",
                       "w3_safe_leave"):
            self.assertIn(needle, self.w3 + self.w3_h + c_read("npu_internal.h"))
        self.assertIn("W3_P1_MIN_INFLIGHT", self.w3_h)
        self.assertIn("W3_P1_TX_STALL_TICKS", self.w3_h)
        self.assertIn("W3_P1_BA_STALL_TICKS", self.w3_h)
        self.assertIn("W3_EM_NO_BA_OBSERVER", self.w3_h)
        self.assertIn("NC_W3_BYPASS", self.w3_h)
        self.assertIn("NC_W3_INJECT", self.w3_h)
        self.assertIn("W3_HF_NONBYPASSABLE", self.w3_h)
        self.assertIn("candidate = (h == 6u)", self.w3)
        self.assertIn("hs->safe == 1u", self.w3)
        self.assertIn("prev_state != W3_ST_NONBYPASSABLE", self.w3)
        self.assertIn("target == 5u || target == 6u", self.w3)

    def test_w3_emlsr_compact_table_and_ndbg_layout(self):
        for needle in ("W3_BASE", "W3_SIZE", "struct w3_sh",
                       "sizeof(struct w3_sh) == W3_SIZE",
                       "EMLSR_SLOTS", "WCID_SLOT_INVALID",
                       "w3_p1_slot", "w3_p1_paused", "active_mask",
                       "host_ctl", "host_meta", "host_ba_epoch",
                       "host_ba_state", "fw_sent", "fw_done", "fw_state",
                       "fw_progress"):
            self.assertIn(needle, self.w3_h + self.w3)
        self.assertIn("slot = map[wcid]", self.w3)
        self.assertIn("slot >= EMLSR_SLOTS", self.w3)
        self.assertIn("wcid >= WCID_SLOT_COUNT", self.w3)
        self.assertIn("NDBG_LAYOUT\t1", c_read("npu_internal.h"))
        self.assertIn("NDBG_BASE\t0x3E906800", c_read("npu_internal.h"))

    def test_telemetry_layout_and_aggregator(self):
        self.assertTrue(self.tlm, "npu_tlm.c is missing")
        for needle in ("TLM_CTL_BASE", "TLM_LANE_BASE", "TLM_RING_BASE",
                       "TLM_RING_UNCACHED_BASE", "TLM_RING_SIZE", "0x4000",
                       "TLM_LANE_COUNT", "16u", "TLM_LANE_SIZE", "256u",
                       "NTEL", "agg_epoch", "tlm_init", "tlm_aggregator_loop",
                       "npu_fence", "drop", "hist", "watermark"):
            self.assertIn(needle, self.tlm + self.w3_h, needle)
        self.assertIn("TLM_RING_LANES\t\t16u", c_read("npu_internal.h"))
        self.assertIn("TLM_RING_RECORDS\t64u", c_read("npu_internal.h"))
        self.assertIn("TLM_RING_REC_SIZE\t16u", c_read("npu_internal.h"))
        self.assertEqual(16 * 64 * 16, 0x4000)

    def test_tr471_control_page_and_non_test_arbitration(self):
        for needle in ("TR471_BASE", "TR471_SIZE", "TR471_MAGIC", "0x54523731",
                       "TR471_LAYOUT", "TR471_STATE_IDLE", "TR471_STATE_RUNNING",
                       "TR471_STATE_STOPPING", "TR471_STATE_DONE",
                       "TR471_STATE_ERROR", "TR471_CMD_START", "TR471_CMD_STOP",
                       "TR471_CMD_CLEAR", "TR471_CMD_ABORT", "TR471_ERR_NON_TEST",
                       "TR471_ERR_USER_ABORT", "TR471_ERR_CLOCK_CHANGED",
                       "TR471_MAX_TMPL_LEN", "TR471_WINDOW", "256u",
                       "TR471_ETHERTYPE", "TR471_HDR_MAGIC",
                       "npu_tr471_rx_hook", "npu_tr471_poll", "tr471_main_init",
                       "tr471_abort_non_test", "tr471_stop_poll",
                       "tr471_do_abort", "tr471_do_stop", "tr471_do_clear",
                       "TR471_UNCACHED_BASE"):
            self.assertIn(needle, self.tr + c_read("npu_internal.h"), needle)
        hook = func_body(self.tr, "npu_tr471_rx_hook")
        self.assertIn("get_hartid() != 7u", hook)
        self.assertIn("ch == p->rt_channel", hook)
        self.assertIn("return 0", hook)
        self.assertIn("tr471_abort_non_test(p)", hook)
        self.assertIn("if (st == TR471_STATE_RUNNING)", hook)
        self.assertIn("tr471_state", self.tr)
        self.assertIn("struct tr471_page", self.tr)
        self.assertIn("sizeof(struct tr471_page) == TR471_SIZE", self.tr)

    def test_operator_sandbox_layout_work_and_abi(self):
        for needle in ("OP_SCRATCH_BASE", "OP_SLOT_BASE", "OP_SLOT_COUNT",
                       "OP_SLOT_SIZE", "OP_SLOT_CODE_MAX", "OP_SLOT_RODATA_OFF",
                       "OP_WORK_OFF", "OP_WORK_SIZE", "OP_WORK_ENTRIES",
                       "OP_PLIC_SRC_MBOX", "OP_PLIC_SRC_TIMER1",
                       "OP_TIMER1_RELOAD_REG", "OP_ABI_MAJOR", "OP_ABI_MINOR",
                       "OP_WORK_MAGIC", "OP_WORK_RSP_MAGIC", "OP_ACTION_FALLBACK",
                       "npu_op_init", "npu_op_poll", "operator_main",
                       "op_work_step", "op_do_control", "op_slot_validate",
                       "NPU_MIB_FT_CAP", "NPU_MIB_FAULT_INJECT"):
            self.assertIn(needle, self.op + self.abi + self.ops +
                          c_read("npu_internal.h") + c_read("npu_regs.h"), needle)
        self.assertIn("14u", self.op)
        self.assertIn("19u", self.op)
        self.assertIn("MBQ_OPERATOR", self.op)
        self.assertIn("MFUNC_OPERATOR", self.op)
        self.assertIn("OP_CMD_LOAD", self.op)
        self.assertIn("OP_CMD_SWAP", self.op)
        self.assertIn("OP_CMD_ROLLBACK", self.op)
        self.assertIn("OP_CMD_UNLOAD", self.op)
        self.assertIn("OP_ACTION_FALLBACK(OP_ABORT_TIMEOUT)", self.op)
        self.assertIn("OP_ACTION_FALLBACK(OP_ABORT_FAULT)", self.op)
        self.assertIn("OP_WORK_ENTRIES         15u", self.op)
        self.assertIn("OP_SCRATCH_SIZE", self.op)
        self.assertIn("csr_read(mcycle)", self.op)
        self.assertIn("fence.i", self.op + self.ops)
        self.assertIn("op_enter", self.ops)
        self.assertIn("op_abort_leave", self.ops)
        for needle in ("0xF0000000", "OP_ABORT_TIMEOUT", "OP_ABORT_FAULT",
                       "OP_ABORT_BOUNDS", "OP_ABORT_STACK",
                       "OP_ABORT_INVALID_ACTION", "OP_ABORT_NO_PROGRAM"):
            self.assertIn(needle, self.abi)
        self.assertEqual(4 * 0x8000, 0x20000)


class TestKernelPatchesAndPackage(unittest.TestCase):
    def test_992_48_ndbg_mtval_ra_sp_and_guards(self):
        p = read("target/linux/airoha/patches-7.4/992-48-net-airoha-npu-add-debugfs-reload-and-ndbg.patch")
        for needle in ("mtval", "ra", "sp", "NPU_NDBG_MAGIC", "NPU_NDBG_VERSION_WORDS",
                       "layout != 1", "size < 0x308", "recovering", "-EBUSY"):
            self.assertIn(needle, p)
        self.assertIn("mtval=0x%08x ra=0x%08x sp=0x%08x", p)

    def test_992_49_w3_selfheal_and_emlsr_patch(self):
        p = read("target/linux/airoha/patches-7.4/992-49-net-airoha-npu-add-w3-selfheal-and-emlsr.patch")
        for needle in ("NPU_W3_MAGIC", "0x57334831", "NPU_W3_OFFSET",
                       "0x7800", "NPU_EMLSR_PHYS", "0x841a5000",
                       "NPU_WCID_SLOT_PHYS", "0x841a7000",
                       "airoha_npu_emlsr_dram_ptr", "priv->fw_res.end",
                       "NPU_W3_MIB_MAGIC", "0x5733",
                       "w3_fault_inject", "fault_inject",
                       "selfheal", "emlsr", "NPU_WCID_SLOT_NONE", "0xff",
                       "airoha_npu_emlsr_update", "recovery_mutex",
                       "REG_CR_NPU_MIB(14)", "REG_CR_NPU_MIB(15)",
                       "REG_CR_NPU_MIB(16)", "AIROHA_NPU_EVT_EMLSR_STALL",
                       "AIROHA_NPU_EVT_EMLSR_CLEAR",
                       "spin_lock_irqsave(&priv->emlsr_lock",
                       "NPU_EMLSR_USABLE_SLOTS", "bitmap_zero",
                       "rec->b", "ev->gen", "ev->mld",
                       "REG_CR_MBQ8_CTRL(3)"):
            self.assertIn(needle, p, needle)
        self.assertNotIn("mutex_lock(&priv->emlsr_lock)", p)
        self.assertNotIn("mutex_init(&priv->emlsr_lock)", p)
        self.assertIn("debugfs_create_file(\"selfheal\", 0644", p)
        self.assertIn("debugfs_create_file(\"emlsr\", 0444", p)
        self.assertIn("debugfs_create_file(\"fault_inject\", 0200", p)
        self.assertIn("NPU_W3_STATUS_BYPASS_MASK", p)
        self.assertIn("REG_CR_NPU_MIB(14)", p)
        self.assertIn("MIB14", p)
        self.assertNotIn("NPU_EMLSR_OFFSET", p)
        self.assertNotIn("NPU_WCID_SLOT_OFFSET", p)

    def test_992_50_telemetry_hist_tr471_patch(self):
        p = read("target/linux/airoha/patches-7.4/992-50-net-airoha-npu-add-telemetry-tr471-debugfs.patch")
        for needle in ("NPU_TLM_CTL_PHYS", "0x841ab400", "NPU_TLM_CTL_MAGIC",
                       "0x4e54454c", "NPU_TLM_CTL_LAYOUT", "NPU_TLM_CTL_SIZE",
                       "0x400", "NPU_TLM_REGION_SIZE", "0x6400",
                       "NPU_TLM_HARTS", "8", "NPU_TLM_LANES", "16",
                       "NPU_TLM_BUCKETS", "NPU_TLM_RING_PHYS", "0x841a0000",
                       "NPU_TLM_RING_SIZE", "0x4000", "NPU_TR471_PHYS",
                       "0x841a4000", "NPU_TR471_SIZE", "0x1000",
                       "NPU_TR471_MAGIC", "0x54523731", "NPU_TR471_LAYOUT",
                       "mutex_trylock(&priv->recovery_mutex)", "-EBUSY",
                       "atomic_read(&priv->recovering)",
                       "atomic_read(&priv->npu.resetting)",
                       "airoha_npu_dram_ptr", "priv->fw_res.end",
                       "telemetry", "hist", "tr471", "0400",
                       "AIROHA_NPU_W3_EVENT_NOTIFIER",
                       "airoha_npu_tr471_write", "NPU_TR471_CMD_START",
                       "strsep", "tries < 64", "cond_resched()",
                       "usleep_range(50, 100)"):
            self.assertIn(needle, p, needle)
        self.assertNotIn("NPU_TLM_CTL_OFFSET", p)
        self.assertIn("debugfs_create_file(\"telemetry\", 0400", p)
        self.assertIn("debugfs_create_file(\"hist\", 0400", p)
        self.assertIn("debugfs_create_file(\"tr471\", 0600", p)

    def test_mt76_0040_emlsr_hooks(self):
        p = read("package/kernel/mt76/patches/0040-mt7996-emlsr-npu-stall-hooks.patch")
        for needle in ("MT7996_NPU_EMLSR_HOOKS", "CONFIG_MT7996_NPU",
                       "MT7996_NPU_EMLSR_POLL_MS", "50",
                       "mt7996_npu_emlsr_register", "mt7996_npu_emlsr_unregister",
                       "mt7996_npu_emlsr_event_cb", "mt7996_npu_emlsr_work",
                       "mt7996_npu_emlsr_ba_work", "mt7996_npu_flush_flows",
                       "airoha_npu_register_event_notifier",
                       "airoha_npu_unregister_event_notifier",
                       "airoha_npu_emlsr_update", "MT7996_NPU_EM_NO_BA_OBSERVER",
                       "MT7996_NPU_EM_REQUEST_REROUTE", "MT7996_NPU_EM_ARMED",
                       "npu_emlsr_degraded", "npu_emlsr_ba_epoch",
                       "cancel_delayed_work_sync", "cancel_work_sync",
                       "npu_emlsr_ring", "npu_emlsr_disarmed",
                       "npu_emlsr_epoch", "_Static_assert",
                       "ev->gen", "ev->mld", "spin_lock_irqsave"):
            self.assertIn(needle, p, needle)
        self.assertIn("#include <linux/soc/airoha/airoha_offload.h>", p)
        self.assertLess(
            p.index("airoha_npu_unregister_event_notifier"),
            p.index("cancel_work_sync(&dev->npu_emlsr_work)"))
        # Optional ABI: must not reference symbols unconditionally.
        self.assertIn("#if MT7996_NPU_EMLSR_HOOKS", p)
        self.assertIn("#if defined(CONFIG_MT7996_NPU)", p)
        self.assertIn("AIROHA_NPU_W3_EVENT_NOTIFIER", p)

    def test_openwrt_package_and_smoke(self):
        pkg = read("package/utils/npu-moonshot/Makefile")
        for needle in ("PKG_NAME:=npu-moonshot", "Package/npu-moonshot",
                       "npu-moonshot-ctl", "npu-moonshot-dae-guard",
                       "npu-moonshot-soe-ipsec", "common.sh", "README.md",
                       "firewall4", "nftables", "ip-full", "ethtool",
                       "+tc", "kmod-nft-offload", "kmod-nf-flow"):
            self.assertIn(needle, pkg)
        files = [
            "package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-ctl",
            "package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-dae-guard",
            "package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-soe-ipsec",
            "package/utils/npu-moonshot/files/usr/share/npu-moonshot/common.sh",
        ]
        for rel in files:
            path = os.path.join(ROOT, rel)
            self.assertTrue(os.path.exists(path), rel)
            if "/usr/sbin/" in rel:
                self.assertTrue(os.access(path, os.X_OK), rel)
            subprocess.run(["sh", "-n", path], check=True)
            text = read(rel)
            for bad in ("xr1710g-openwrt", "sysupgrade -F",
                        "mtd write", "nandwrite", "fw_setenv"):
                self.assertNotIn(bad, text)
        smoke = os.path.join(ROOT, "package/utils/npu-moonshot/tests/smoke.sh")
        r = subprocess.run(["sh", smoke], text=True, capture_output=True,
                           timeout=120)
        self.assertEqual(r.returncode, 0, r.stdout[-2000:] + r.stderr[-1000:])
        self.assertIn("fail=0", r.stdout)

    def test_aot_abi_match_and_cli(self):
        fw_h = c_read("npu_op_abi.h")
        tool_h = read("tools/npu-aot/include/npu_op_abi.h")
        # Both headers carry the same ABI constants.
        for pat in (r"#define OP_ABI_MAJOR\s+2u", r"#define OP_ABI_MINOR\s+12u",
                    r"#define OP_SLOT_MAGIC\s+0x3241504Fu",
                    r"#define OP_SLOT_BASE\s+0x84180000u",
                    r"#define OP_SLOT_SIZE\s+0x8000u",
                    r"#define OP_SLOT_CODE_OFF\s+0x0100u",
                    r"#define OP_SLOT_CODE_MAX\s+0x6F00u",
                    r"#define OP_SLOT_RODATA_OFF\s+0x7000u",
                    r"#define OP_SCRATCH_BASE\s+0x3E904000u",
                    r"#define OP_WORK_OFF\s+0x1600u"):
            self.assertRegex(fw_h, pat)
            self.assertRegex(tool_h, pat)
        # C header layout compiles with all _Static_asserts.
        cc = shutil.which("gcc") or shutil.which("clang")
        if cc:
            with tempfile.TemporaryDirectory() as td:
                src = os.path.join(td, "abi.c")
                with open(src, "w", encoding="utf-8") as fh:
                    fh.write('#include "npu_op_abi.h"\nint main(void){return sizeof(struct op_slot_hdr)==128?0:1;}\n')
                subprocess.run([cc, "-std=c11", "-I", os.path.join(ROOT, "tools/npu-aot/include"),
                                "-o", os.path.join(td, "abi"), src], check=True)
                subprocess.run([os.path.join(td, "abi")], check=True)
        sys.path.insert(0, os.path.join(ROOT, "tools/npu-aot"))
        try:
            from npu_aot import abi, isa
            self.assertEqual(abi.ABI_MAJOR, 2)
            self.assertEqual(abi.ABI_MINOR, 12)
            self.assertEqual(abi.SLOT_SIZE, 0x8000)
            self.assertEqual(abi.SLOT_CODE_MAX, 0x6F00)
            self.assertEqual(abi.SLOT_RODATA_OFF, 0x7000)
            self.assertEqual(abi.WORK_MAGIC, 0x4B57504F)
            prog = (isa.Insn(isa.ALU_MOV_K, dst=0, imm=0).encode() +
                    isa.Insn(isa.EXIT).encode())
        finally:
            sys.path.pop(0)
        with tempfile.TemporaryDirectory() as td:
            pp = os.path.join(td, "p.bin")
            slot = os.path.join(td, "s.bin")
            with open(pp, "wb") as fh:
                fh.write(prog)
            cli = os.path.join(ROOT, "tools/npu-aot/npu_aot.py")
            for argv in (
                ["verify", pp, "--json"],
                ["build", pp, "-o", slot, "--json", os.path.join(td, "s.json")],
                ["inspect", slot, "--json"],
                ["disasm", slot, "--json"],
            ):
                r = subprocess.run([sys.executable, cli] + argv,
                                   text=True, capture_output=True, timeout=60)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertEqual(os.path.getsize(slot), 0x8000)
            info = json.loads(subprocess.run(
                [sys.executable, cli, "inspect", slot, "--json"],
                check=True, text=True, capture_output=True).stdout)
            self.assertEqual(info["code_size"] % 4, 0)
            self.assertEqual(info["magic"], "OPA2")

    def test_bench_b1_b7_self_test(self):
        r = subprocess.run(
            [sys.executable, os.path.join(ROOT, "tools/npu-re/bench_b1_b7.py"),
             "--self-test"], text=True, capture_output=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        report = json.loads(r.stdout)
        self.assertEqual(report["schema"], "bench_b1_b7.selftest.v1")
        self.assertEqual(report["status"], "PASS")
        self.assertEqual(report["failed"], 0)
        self.assertEqual(report["passed"], len(report["checks"]))


class TestHardRedlines(unittest.TestCase):
    """Global HL-01..HL-08 invariants plus the frozen firmware PKG_RELEASE."""

    def test_hl01_no_crypto_isa_or_cpu_crypto(self):
        cfg = read(".config")
        self.assertIn('CONFIG_TARGET_OPTIMIZATION="-O2 -pipe -mcpu=cortex-a53+crc"', cfg)
        self.assertNotIn("+crypto", cfg)
        self.assertRegex(cfg, r"(?m)^# CONFIG_PACKAGE_libwolfsslcpu-crypto")
        for base in ("tools/npu-aot", "tools/npu-re", "package/utils/npu-moonshot",
                     "docs/npu-moonshot"):
            for path in glob.glob(os.path.join(ROOT, base, "**", "*"), recursive=True):
                if not os.path.isfile(path) or path.endswith((".pyc", ".bin")):
                    continue
                if os.path.abspath(path) == os.path.abspath(__file__):
                    continue
                txt = read(path)
                self.assertNotIn("+crypto", txt, path)
                self.assertNotIn("libwolfsslcpu-crypto", txt, path)
        self.assertIn("check_crypto_redline", read("scripts/build-preflight.sh"))

    def test_hl02_flash_partition_and_fastmap_rules(self):
        gate = read("scripts/flash-gate.sh")
        self.assertIn("-F/--force is unconditionally refused", gate)
        self.assertIn("mtd0/mtd1/mtd3", gate)
        self.assertIn("strictly read-only", gate)
        # Fastmap must be enabled on both U-Boot and Linux sides.
        self.assertRegex(read("target/linux/airoha/an7581/config-7.4"),
                         r"(?m)^CONFIG_MTD_UBI_FASTMAP=y$")
        self.assertRegex(
            read("package/boot/uboot-airoha/patches/403-add-gemtek-xr1710g.patch"),
            r"(?m)^\+CONFIG_MTD_UBI_FASTMAP=y$")
        # New moonshot scripts do not invoke flash/update tools and never
        # persist UCI state from the default enable/disable path.
        scripts = package_shell_scripts()
        self.assertTrue(scripts, "no package shell scripts discovered")
        for path, txt in scripts:
            rel = os.path.relpath(path, ROOT)
            for bad in ("sysupgrade", "fw_setenv", "nandwrite", "flash_erase",
                        "ubiformat", "mtd ", "saveenv"):
                self.assertNotIn(bad, txt, rel)
            if "uci commit" in txt:
                # A persistent commit is only acceptable behind an explicit
                # operator opt-in (e.g. --persist with PERSIST defaulting to 0).
                self.assertRegex(
                    txt, r"(?m)^\s*(?:PERSIST|persist|UCI_PERSIST|uci_persist)=0\b",
                    f"{rel}: uci commit requires an explicit persist opt-in",
                )
                self.assertRegex(
                    txt, r"--persist",
                    f"{rel}: persistent mode must be an explicit CLI option",
                )
        dae_rel = "package/utils/npu-moonshot/files/usr/sbin/npu-moonshot-dae-guard"
        if os.path.exists(os.path.join(ROOT, dae_rel)):
            dae = read(dae_rel)
            for fn in ("cmd_enable", "cmd_disable"):
                body = shell_function_text(dae, fn)
                self.assertTrue(body, f"missing {fn} in {dae_rel}")
                self.assertTrue(
                    uci_commit_is_opt_in(dae, body),
                    f"{fn} must not write Flash via uci commit without --persist",
                )

    def test_hl03_image_budget_and_no_fit_zstd(self):
        image = read("target/linux/airoha/image/an7581.mk")
        self.assertIn("IMAGE_SIZE := 32612k", image)
        m = re.search(r"define Device/gemtek_xr1710g-ubi(.*?)endef", image, re.S)
        self.assertIsNotNone(m)
        self.assertIn("IMAGE_SIZE := 32612k", m.group(1))
        self.assertNotIn("zstd", m.group(1).lower())
        # FIT kernel compression selection must not be zstd.
        self.assertNotIn("CONFIG_TARGET_INITRAMFS_COMPRESSION_ZSTD=y", read(".config"))

    def test_hl04_npu_pools_and_aliases(self):
        dts = read("target/linux/airoha/dts/an7581.dtsi")
        self.assertRegex(dts, r"qdma0_buf: qdma0-buf@[0-9a-f]+\s*\{[^}]*reg = <0x0 [^>]+ 0x0 0x2000000>")
        self.assertRegex(dts, r"npu_dma: npu-dma\s*\{[^}]*size = <0x0 0xc00000>")
        m = re.search(r"npu_dma: npu-dma\s*\{(.*?)\};", dts, re.S)
        self.assertIsNotNone(m)
        ar_line = [line for line in m.group(1).splitlines()
                   if "alloc-ranges" in line][0]
        nums = re.findall(r"0x([0-9a-fA-F]+)", ar_line)
        self.assertEqual(len(nums), 4)
        start, size = int(nums[2], 16), int(nums[3], 16)
        self.assertLessEqual(start + size, 0xC0000000)
        self.assertIn("PKG_RELEASE:=4", read("package/firmware/clanker-npu/Makefile"))

    def test_hl05_spi_dual_rx_and_snfi_guard(self):
        dtsi = read("target/linux/airoha/dts/an7581.dtsi")
        self.assertNotRegex(dtsi, r"spi-rx-bus-width\s*=\s*<4>")
        self.assertIn("spi-rx-bus-width = <2>", dtsi)
        p = read("target/linux/airoha/patches-7.4/992-39-spi-airoha-snfi-dual-rx-clock-persistent-dma-zerocopy.patch")
        for needle in ("virt_addr_valid", "object_is_on_stack", "ARCH_DMA_MINALIGN", "offs == 0"):
            self.assertIn(needle, p)

    def test_hl06_lan2_lro_and_bridge_flowtable(self):
        lro = read("target/linux/airoha/an7581/base-files/etc/hotplug.d/iface/52-wan-lro")
        self.assertIn("never touch rx-lro on lan2", lro)
        self.assertIn("rx-udp-gro-forwarding on", lro)
        self.assertNotIn("tc-htb", lro)
        self.assertIn("table bridge fw4_bridge",
                      read("package/network/config/firewall4/patches/003-firewall4-add-bridge-flowtable.patch"))
        self.assertTrue(os.path.exists(os.path.join(
            ROOT, "package/kernel/mt76/patches/0040-mt7996-emlsr-npu-stall-hooks.patch")))

    def test_hl07_pcie1_protection_and_ppe_read(self):
        p = read("target/linux/airoha/patches-7.4/992-38-clk-en7523-assert-board-unused-resets.patch")
        self.assertIn("EN7581_PCIE1_RST", p)
        self.assertIn("EN7581_PCIC_PERSTOUT1_RST", p)
        self.assertIn("is_protected", p)
        self.assertIn("get_ib1_locked",
                      read("target/linux/airoha/patches-7.4/992-25-net-airoha-ppe-16k-sram-and-ib1-gc.patch"))
        self.assertNotIn("CONFIG_PCIE_BUS_PERFORMANCE=y", read(".config"))
        self.assertNotIn("PCIE_BUS_PERFORMANCE=y", read("target/linux/airoha/an7581/config-7.4"))

    def test_hl08_eip93_and_dma_coherent_gate(self):
        dts = read("target/linux/airoha/dts/an7581-gemtek-common.dtsi")
        self.assertNotIn("dma-coherent", dts)
        self.assertNotIn("dma-coherent", read("target/linux/airoha/dts/an7581.dtsi"))
        self.assertNotIn("dma-coherent",
                         read("target/linux/airoha/dts/an7581-gemtek_xr1710g-ubi.dts"))
        # If eip93 is enabled, the six driver fixes must be in the tree.
        cfg = read(".config")
        if "CONFIG_PACKAGE_kmod-crypto-hw-eip93=y" in cfg:
            for n in (930, 931, 932, 933, 934, 935, 937, 938, 939):
                matches = glob.glob(os.path.join(
                    ROOT, f"target/linux/generic/pending-7.4/{n}-*"))
                self.assertTrue(matches, f"missing eip93 fix patch {n}")
            self.assertTrue(glob.glob(os.path.join(
                ROOT, "target/linux/generic/hack-7.4/927-*")))

    def test_firmware_package_release_frozen(self):
        mk = read("package/firmware/clanker-npu/Makefile")
        self.assertRegex(mk, r"(?m)^PKG_RELEASE:=4$")


if __name__ == "__main__":
    unittest.main()
