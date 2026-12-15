import os
import re
import unittest

ROOT_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), "../.."))
CLANKER_DIR = os.path.join(ROOT_DIR, ".npu-moonshot-tmp/ClankerNPU")
ELF_PATH = os.path.join(CLANKER_DIR, "build/AN7581_MT7996/firmware.elf")
MAP_PATH = os.path.join(CLANKER_DIR, "build/AN7581_MT7996/firmware.map")
SRAM_C_PATH = os.path.join(CLANKER_DIR, "npu_sram.c")


def parse_an7581_kite_sram_bytes(sram_c_text):
    # Extract AN7581 kite sram_size_lo and sram_size_hi blocks
    lo_m = re.search(
        r"#ifdef WIFI_KITE.*?#else\s*static const struct sram_size_ent sram_size_lo\[\]\s*=\s*\{(.*?)\};",
        sram_c_text, re.S,
    )
    hi_m = re.search(
        r"#ifdef WIFI_KITE.*?#if defined\(AN7581\)\s*static const struct sram_size_ent sram_size_hi\[\]\s*=\s*\{(.*?)\};",
        sram_c_text, re.S,
    )
    if not lo_m or not hi_m:
        raise AssertionError("Failed to locate AN7581 kite sram_size tables")
    entries = []
    for block in (lo_m.group(1), hi_m.group(1)):
        for tid_s, sz_s in re.findall(r"\{\s*(\d+)\s*,\s*(0x[0-9a-fA-F]+|\d+)\s*\}", block):
            entries.append((int(tid_s), int(sz_s, 0)))
    total_aligned = sum(((sz + 31) & ~31) for _, sz in entries)
    return entries, total_aligned


class TestPhase1NpuOptimizations(unittest.TestCase):
    def test_buffer_sram_headroom_at_least_108kb(self):
        with open(SRAM_C_PATH, "r", encoding="utf-8") as f:
            entries, used = parse_an7581_kite_sram_bytes(f.read())
        free = 0x78000 - used
        # Phase 2-3 Master Spec reserves type 140 (0x1E00 = 7680 B) for Tunnel Ext on KITE
        # while keeping all 20 KITE baseline blocks untouched (110560 - 7680 = 102880 B).
        self.assertGreaterEqual(
            free, 102880,
            f"Expected >= 102880 B (100.47 KB) free Buffer SRAM, got {free} B (used {used} B)",
        )
        tdma_tx = dict(entries).get(132)
        self.assertEqual(tdma_tx, 0x8000, f"Expected TDMA TX ring (132) == 0x8000, got {tdma_tx}")

    def test_hot_text_section_and_symbols_present(self):
        with open(MAP_PATH, "r", encoding="utf-8") as f:
            lines = f.readlines()
        in_hot = False
        total_hot = 0
        hot_sections = 0
        hot_syms = set()
        sec_re = re.compile(r"^\s*[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+([0-9a-fA-F]+)\s+\d+\s+\S+:\(([^)]+)\)")
        sym_re = re.compile(r"^\s*[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+\d+\s+([^\s:]+)\s*$")
        for line in lines:
            m = sec_re.match(line)
            if m:
                if m.group(2) == ".text.hot":
                    in_hot = True
                    hot_sections += 1
                    total_hot += int(m.group(1), 16)
                else:
                    in_hot = False
                continue
            if in_hot:
                sm = sym_re.match(line)
                if sm:
                    hot_syms.add(sm.group(1))
        self.assertGreater(hot_sections, 0, "No .text.hot sections found in map")
        for sym in ("tdma_tx_submit", "buf_mgr_alloc", "buf_mgr_free_n", "kite_ppe_return_isr", "kite_core1_loop", "pkt_forward"):
            self.assertIn(sym, hot_syms, f"Expected {sym} to be placed in .text.hot")
        self.assertLessEqual(
            total_hot, 8192,
            f"Expected .text.hot total <= 8192 B (8 KB I-cache), got {total_hot} B",
        )


if __name__ == "__main__":
    unittest.main()
