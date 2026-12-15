"""Offline Phase 2 Eagle TDD gates (G1..G8).

Pure offline unittest: reads the Eagle firmware build, its map/flags, the
ClankerNPU sources and the Linux 7.4 mt7996 driver.  Host C11 harnesses
for the pure-logic gate seam are built in a temporary directory only.
"""

import os
import re
import shlex
import subprocess
import tempfile
import unittest
from functools import lru_cache

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "../.."))
CLANKER = os.path.join(ROOT, ".npu-moonshot-tmp/ClankerNPU")
BUILD = os.environ.get(
    "NPU_PHASE2_BUILD_DIR",
    os.path.join(CLANKER, "build/AN7581_MT7996_eagle"),
)
ELF = os.path.join(BUILD, "firmware.elf")
MAP = os.path.join(BUILD, "firmware.map")
FLAGS = os.path.join(BUILD, ".flags")

LINUX_TREE = os.path.join(
    ROOT,
    "build_dir/target-aarch64_cortex-a53_musl/linux-airoha_an7581/linux-7.4-rc4",
)
LINUX_NPU_C = os.path.join(
    LINUX_TREE,
    "drivers/net/wireless/mediatek/mt76/mt7996/npu.c",
)
OFFLOAD_H = os.path.join(LINUX_TREE, "include/linux/soc/airoha/airoha_offload.h")
LINUX_MT7996_REGS_H = os.path.join(
    LINUX_TREE,
    "drivers/net/wireless/mediatek/mt76/mt7996/regs.h",
)

SRAM_C = os.path.join(CLANKER, "npu_sram.c")
GLOBALS_C = os.path.join(CLANKER, "npu_globals.c")
WIFI_C = os.path.join(CLANKER, "npu_wifi.c")
EAGLE_C = os.path.join(CLANKER, "npu_wifi_eagle.c")
EAGLE_DP_C = os.path.join(CLANKER, "npu_wifi_eagle_dp.c")
REGS_H = os.path.join(CLANKER, "npu_regs.h")
WIFI_H = os.path.join(CLANKER, "npu_wifi.h")
GATE_H = os.path.join(CLANKER, "npu_eagle_gate.h")

REQUIRED_RINGS = {0, 1, 2, 5, 6, 7, 8, 9, 10, 15}
BUFFER_SRAM_LIMIT = 0x78000          # 480 KiB
DATA_SRAM_LIMIT = 0x8000             # 32 KiB usable (upper 32 KiB aliases)
HOT_TEXT_LIMIT = 8 * 1024            # 8 KiB
NDBG_BASE = 0x3E906800
HIF1_OFS = 0x4000
LINUX_SET_IDS = {0, 1, 14, 19, 21, 22, 24, 33}
LINUX_GET_IDS = {0, 4, 10}

# Command-level ring matrix (test-side constants, independent of firmware).
RING_MATRIX = {
    "SET_PCIE_ADDR": {0, 1, 2, 5, 6, 7, 8, 9, 10, 15},
    "SET_DESC": {0, 1, 2, 5, 6, 7, 8, 9, 10},
    "GET_RXDESC": {0, 1, 2, 5, 6, 7, 8, 9, 10, 11, 12},
    "TX_RING_PCIE": {0, 1, 2, 3},
    "TX_BUF_HW": {0, 1, 2, 5, 6, 7, 10, 11, 12},
    "RX_TXDONE_HW": {0, 5, 6, 7},
}

# Linux npu.c command-name -> legal interface ID domain (G6 matrix plus
# the inode command id range documented for Eagle).
LINUX_CMD_RING_DOMAINS = {
    "WLAN_FUNC_SET_WAIT_PCIE_ADDR": RING_MATRIX["SET_PCIE_ADDR"],
    "WLAN_FUNC_SET_WAIT_DESC": RING_MATRIX["SET_DESC"],
    "WLAN_FUNC_GET_WAIT_RXDESC_BASE": RING_MATRIX["GET_RXDESC"],
    "WLAN_FUNC_SET_WAIT_TX_RING_PCIE_ADDR": RING_MATRIX["TX_RING_PCIE"],
    "WLAN_FUNC_SET_WAIT_TX_BUF_SPACE_HW_BASE": RING_MATRIX["TX_BUF_HW"],
    "WLAN_FUNC_SET_WAIT_RX_RING_FOR_TXDONE_HW_BASE": RING_MATRIX["RX_TXDONE_HW"],
    "WLAN_FUNC_SET_WAIT_INODE_TXRX_REG_ADDR": {0, 1, 2, 3, 4, 6, 7},
}

EAGLE_SET_SLOTS = {
    30: "eagle_mail_set_hwnat_init",
    31: "eagle_mail_set_arht_chip_info",
    32: "eagle_mail_set_tx_buf_check_addr",
    33: "eagle_mail_set_token_id_size",
}
EAGLE_GET_SLOTS = {
    8: "eagle_mail_get_dump_mapping",
    9: "eagle_mail_get_mdc_lock",
    10: "eagle_mail_get_npu_version",
}
KITE_SET_TAIL = [
    "wifi_mail_set_hwnat_init",
    "wifi_mail_set_arht_chip_info",
    "wifi_mail_set_tx_buf_check_addr",
    "wifi_mail_set_token_id_size",
]


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _strip_comments(text):
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"//[^\n]*", "", text)


def _run(cmd, what):
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise AssertionError(
            f"{what} failed (rc={proc.returncode}):\n"
            f"cmd: {' '.join(cmd)}\n{proc.stderr[-4000:]}"
        )
    return proc.stdout


@lru_cache(maxsize=None)
def readelf_sections(elf_path):
    out = _run(["readelf", "-SW", elf_path], "readelf -SW")
    sections = {}
    pat = re.compile(
        r"^\s*\[\s*\d+\]\s+(\S+)\s+(\S+)\s+([0-9a-fA-F]+)\s+"
        r"([0-9a-fA-F]+)\s+([0-9a-fA-F]+)\s+(\S+)(?:\s+.*)?$"
    )
    for line in out.splitlines():
        m = pat.match(line)
        if not m:
            continue
        name = m.group(1)
        addr = int(m.group(3), 16)
        size = int(m.group(5), 16)
        flags = m.group(6)
        sections[name] = (addr, size, flags)
    if not sections:
        raise AssertionError(f"no sections parsed from {elf_path}")
    return sections


@lru_cache(maxsize=None)
def readelf_symbols(elf_path):
    out = _run(["readelf", "-sW", elf_path], "readelf -sW")
    syms = {}
    pat = re.compile(
        r"^\s*\d+:\s+([0-9a-fA-F]+)\s+(\d+)\s+(\S+)\s+\S+\s+\S+\s+"
        r"\S+\s+(\S+)\s*$"
    )
    for line in out.splitlines():
        m = pat.match(line)
        if not m:
            continue
        name = m.group(4)
        addr = int(m.group(1), 16)
        size = int(m.group(2))
        stype = m.group(3)
        if name not in syms or size > syms[name][1]:
            syms[name] = (addr, size, stype)
    if not syms:
        raise AssertionError(f"no symbols parsed from {elf_path}")
    return syms


def parse_map_sections(map_text):
    sections = {}
    hot_syms = set()
    bss_end = None
    current = None
    sec_re = re.compile(
        r"^\s*[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+([0-9a-fA-F]+)\s+(\d+)\s+"
        r"\S+:\(([^)]+)\)"
    )
    sym_re = re.compile(
        r"^\s*[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+\d+\s+([^\s:]+)\s*$"
    )
    bss_re = re.compile(r"^\s*([0-9a-fA-F]+)\s+[0-9a-fA-F]+\s+\S+\s+\d+\s+__bss_end\b")
    for line in map_text.splitlines():
        m = sec_re.match(line)
        if m:
            size = int(m.group(1), 16)
            name = m.group(3)
            sections[name] = sections.get(name, 0) + size
            current = name
            continue
        if current == ".text.hot":
            sm = sym_re.match(line)
            if sm:
                hot_syms.add(sm.group(1))
        bm = bss_re.match(line)
        if bm:
            bss_end = int(bm.group(1), 16)
    return {"sections": sections, "hot_syms": hot_syms, "bss_end": bss_end}


def _build_flags():
    if not os.path.isfile(FLAGS):
        raise AssertionError(f"missing Eagle build flags: {FLAGS}")
    return shlex.split(_read(FLAGS).strip())


def _active_macros(defines, header):
    src = f'#include "{header}"\n'
    with tempfile.TemporaryDirectory() as td:
        probe = os.path.join(td, "probe.c")
        with open(probe, "w", encoding="utf-8") as f:
            f.write(src)
        cmd = (
            ["clang", "-E", "-dM", "-x", "c", "-I", CLANKER]
            + list(defines)
            + [probe]
        )
        out = _run(cmd, f"clang -dM ({header})")
    macros = {}
    for line in out.splitlines():
        m = re.match(r"^#define\s+(\w+)(?:\s+(.*))?$", line)
        if m:
            macros[m.group(1)] = m.group(2) if m.group(2) is not None else ""
    return macros


def _build_defines():
    flags = _build_flags()
    defs = [f for f in flags if f.startswith("-D")]
    macros = _active_macros(defs, "npu_config.h")
    if "AN7581" not in macros:
        raise AssertionError(
            f"build flags are not an AN7581 build: {flags!r}"
        )
    if "WIFI_EAGLE" not in macros or "WIFI_KITE" in macros:
        raise AssertionError(
            "build flags do not select a WIFI_EAGLE firmware image: "
            f"{flags!r} (WIFI_EAGLE={macros.get('WIFI_EAGLE')!r}, "
            f"WIFI_KITE={macros.get('WIFI_KITE')!r})"
        )
    return defs


def _kite_defines(build_defs):
    out = []
    for d in build_defs:
        name = d[2:].split("=", 1)[0]
        if name in ("MT7996_EAGLE", "WIFI_EAGLE", "EAGLE"):
            continue
        if name.startswith("MT7996_EAGLE_"):
            continue
        out.append(d)
    macros = _active_macros(out, "npu_config.h")
    if "WIFI_KITE" not in macros:
        raise AssertionError(
            f"failed to derive KITE variant defines from {build_defs!r}: "
            f"WIFI_KITE={macros.get('WIFI_KITE')!r}"
        )
    return out


def _preprocess(path, defines):
    cmd = (
        ["clang", "-E", "-P", "-x", "c", "-I", CLANKER]
        + list(defines)
        + [path]
    )
    return _run(cmd, f"clang -E {os.path.basename(path)}")


def parse_enum_ids(header_text, enum_name):
    text = _strip_comments(header_text)
    m = re.search(
        r"\benum\s+" + re.escape(enum_name) + r"\s*\{(.*?)\}\s*(?:__packed\s*)?;",
        text,
        re.S,
    )
    if not m:
        raise AssertionError(f"enum {enum_name} not found in offload header")
    ids = {}
    next_val = 0
    for part in m.group(1).split(","):
        part = part.strip()
        if not part:
            continue
        if "=" in part:
            name_s, val_s = part.split("=", 1)
            name_s = name_s.strip()
            val_s = val_s.strip()
            try:
                val = int(val_s, 0)
            except ValueError:
                if val_s in ids:
                    val = ids[val_s]
                else:
                    raise AssertionError(
                        f"cannot evaluate enum value {val_s!r} for {name_s}"
                    )
        else:
            name_s = part
            val = next_val
        ids[name_s] = val
        next_val = val + 1
    if not ids:
        raise AssertionError(f"enum {enum_name} is empty")
    return ids


def parse_fw_table(preprocessed_text, table_name):
    m = re.search(
        r"\b" + re.escape(table_name) + r"\s*\[\s*(\d+)\s*\]\s*"
        r"(?:__attribute__\s*\(\(.*?\)\)\s*)?=\s*\{(.*?)\}\s*;",
        preprocessed_text,
        re.S,
    )
    if not m:
        raise AssertionError(f"table {table_name} not found in npu_globals.c")
    declared = int(m.group(1))
    entries = [e.strip() for e in m.group(2).split(",") if e.strip()]
    return declared, entries


def parse_fw_tables(preprocessed_text):
    out = {}
    for table in ("set_wait_func_table", "get_wait_func_table"):
        out[table] = parse_fw_table(preprocessed_text, table)
    return out


def parse_sram_entries(preprocessed_text, table_name):
    m = re.search(
        r"\b" + re.escape(table_name) + r"\s*\[\s*\]\s*=\s*\{(.*?)\}\s*;",
        preprocessed_text,
        re.S,
    )
    if not m:
        raise AssertionError(f"SRAM table {table_name} not found after preprocessing")
    entries = []
    for tid_s, sz_s in re.findall(
        r"\{\s*(\d+)\s*,\s*(0x[0-9a-fA-F]+|\d+)\s*\}", m.group(1)
    ):
        entries.append((int(tid_s), int(sz_s, 0)))
    if not entries:
        raise AssertionError(f"SRAM table {table_name} parsed empty")
    return entries


def extract_function_body(text, func_name):
    pat = re.compile(
        r"\b" + re.escape(func_name) + r"\s*\([^;{}]*\)\s*\{", re.S
    )
    m = pat.search(text)
    if not m:
        raise AssertionError(f"function {func_name} not found")
    start = m.end() - 1
    depth = 0
    i = start
    while i < len(text):
        c = text[i]
        if c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                return text[start + 1 : i]
        i += 1
    raise AssertionError(f"unterminated function {func_name}")


def _is_null_msg_cond(cond):
    cond = cond.strip()
    msg_tok = r"\(?\s*msg\s*\)?"
    return bool(
        re.search(r"!\s*" + msg_tok, cond)
        or re.search(msg_tok + r"\s*==\s*(?:NULL|0)\b", cond)
        or re.search(r"\b(?:NULL|0)\s*==\s*" + msg_tok, cond)
    )


def first_stmt_is_msg_guard(body):
    s = body.lstrip()
    # Skip leading simple declarations (no initializer) to find the first
    # executable statement.
    decl = re.compile(
        r"^(?:const\s+)?(?:u8|u16|u32|s32|int|unsigned|"
        r"struct\s+[A-Za-z_]\w*)\s+[A-Za-z_]\w*"
        r"(?:\s*,\s*[A-Za-z_]\w*)*\s*;\s*"
    )
    while True:
        dm = decl.match(s)
        if not dm:
            break
        s = s[dm.end() :]
    if re.match(r"EAGLE_MSG_GUARD\s*\(\s*msg\s*\)\s*;", s):
        return True
    msg_tok = r"\(?\s*msg\s*\)?"
    null_cond = (
        r"(?:!\s*" + msg_tok + r"|" + msg_tok +
        r"\s*==\s*(?:NULL|0)\b|\b(?:NULL|0)\s*==\s*" + msg_tok + r")"
    )
    guard = (
        r"if\s*\(\s*" + null_cond +
        r"\s*\)\s*\{?\s*return\s+0\s*;?\s*\}?"
    )
    if re.match(r"do\s*\{\s*" + guard + r"\s*\}\s*while\s*\(\s*0\s*\)\s*;", s, re.S):
        return True
    if re.match(guard, s, re.S):
        return True
    return False


def find_ignored_gate_calls(text, names):
    bad = []
    for name in names:
        for m in re.finditer(r"\b" + re.escape(name) + r"\s*\(", text):
            i = m.end() - 1
            depth = 0
            j = i
            while j < len(text):
                if text[j] == "(":
                    depth += 1
                elif text[j] == ")":
                    depth -= 1
                    if depth == 0:
                        break
                j += 1
            if j >= len(text):
                continue
            after = text[j + 1 :].lstrip()
            before = text[: m.start()].rstrip()
            standalone = True
            if before:
                c = before[-1]
                if c in "()=!&|<>,?+-*/%":
                    standalone = False
                elif re.search(r"\b(?:return|sizeof)\s*$", before):
                    standalone = False
                elif c not in ";{}":
                    # e.g. 'else' without braces, handled below
                    if re.search(r"\belse\s*$", before):
                        standalone = True
                    else:
                        standalone = False
            if standalone and after.startswith(";"):
                line = text.count("\n", 0, m.start()) + 1
                bad.append((name, line))
    return bad


def _resolve_iface_expr(expr, npu_c_text):
    expr = expr.strip()
    if re.fullmatch(r"\d+", expr):
        return {int(expr)}
    if re.fullmatch(r"0x[0-9a-fA-F]+", expr):
        return {int(expr, 16)}
    if expr == "band":
        # mt7996_npu_txd_init: band_list = { MT_BAND0, is_mt7996 ? MT_BAND2 : MT_BAND1 }
        return {0, 1, 2}
    m = re.fullmatch(r"band\s*\+\s*(\d+)", expr)
    if m:
        delta = int(m.group(1))
        return {b + delta for b in (0, 1, 2)}
    if expr == "i":
        if re.search(
            r"for\s*\(\s*i\s*=\s*MT_BAND0\s*;\s*i\s*<\s*MT_BAND2\s*;\s*i\s*\+\+\s*\)",
            npu_c_text,
        ):
            return {0, 1}
        raise AssertionError(
            "cannot resolve loop variable 'i' in Linux npu.c mailbox call"
        )
    raise AssertionError(f"cannot statically resolve interface expression {expr!r}")


def parse_linux_mail_manifest(npu_c_text):
    calls = []
    pat = re.compile(
        r"\bmt76_npu_(send|get)_msg\s*\(\s*npu\s*,\s*([^,]+?)\s*,\s*"
        r"(WLAN_FUNC_[A-Z0-9_]+)\s*,",
        re.S,
    )
    for m in pat.finditer(npu_c_text):
        line = npu_c_text.count("\n", 0, m.start()) + 1
        calls.append(
            {
                "kind": m.group(1),
                "iface": m.group(2).strip(),
                "cmd": m.group(3),
                "line": line,
            }
        )
    return calls


def compile_host_harness(source, args=None):
    if not os.path.isfile(GATE_H):
        raise AssertionError(f"missing pure-logic gate seam header: {GATE_H}")
    with tempfile.TemporaryDirectory() as td:
        src = os.path.join(td, "harness.c")
        exe = os.path.join(td, "harness")
        with open(src, "w", encoding="utf-8") as f:
            f.write(source)
        cmd = ["cc", "-std=c11", "-Wall", "-Wextra", "-I", CLANKER, src, "-o", exe]
        _run(cmd, "cc -std=c11 harness")
        return _run([exe] + list(args or []), "run harness")


def _ring_harness_results():
    src = r'''
#include <stdio.h>
#include "npu_eagle_gate.h"
int main(void)
{
    for (unsigned op = 0; op < 512; op++) {
        printf("OP %u", op);
        for (unsigned ring = 0; ring < 32; ring++)
            printf(" %d", eagle_gate_ring_ok(op, ring) ? 1 : 0);
        printf("\n");
    }
    return 0;
}
'''
    out = compile_host_harness(src)
    results = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) != 34 or parts[0] != "OP":
            continue
        op = int(parts[1])
        results[op] = {
            ring for ring in range(32) if parts[2 + ring] != "0"
        }
    if not results:
        raise AssertionError("ring harness produced no results")
    return results


def _addr_harness(pairs):
    src = r'''
#include <stdio.h>
#include <stdlib.h>
#include "npu_eagle_gate.h"
int main(int argc, char **argv)
{
    for (int i = 1; i + 1 < argc; i += 2) {
        unsigned hif = (unsigned)strtoul(argv[i], NULL, 0);
        unsigned addr = (unsigned)strtoul(argv[i + 1], NULL, 0);
        printf("%u %u %d\n", hif, addr,
               eagle_gate_addr_ok(hif, addr) ? 1 : 0);
    }
    return 0;
}
'''
    args = []
    for hif, addr in pairs:
        args.extend([str(hif), str(addr)])
    out = compile_host_harness(src, args)
    res = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 3:
            res[(int(parts[0]), int(parts[1]))] = int(parts[2])
    return res


def _publish_harness(cases):
    src = r'''
#include <stdio.h>
#include <stdlib.h>
#include "npu_eagle_gate.h"
int main(int argc, char **argv)
{
    for (int i = 1; i + 3 < argc; i += 4) {
        unsigned a = (unsigned)strtoul(argv[i], NULL, 0);
        unsigned b = (unsigned)strtoul(argv[i + 1], NULL, 0);
        unsigned c = (unsigned)strtoul(argv[i + 2], NULL, 0);
        unsigned d = (unsigned)strtoul(argv[i + 3], NULL, 0);
        printf("%u %u %u %u %d\n", a, b, c, d,
               eagle_gate_publish_ok(a, b, c, d) ? 1 : 0);
    }
    return 0;
}
'''
    args = []
    for case in cases:
        args.extend([str(x) for x in case])
    out = compile_host_harness(src, args)
    res = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) == 5:
            key = tuple(int(x) for x in parts[:4])
            res[key] = int(parts[4])
    return res


class TestPhase2EagleGates(unittest.TestCase):
    maxDiff = None

    # ------------------------------------------------------------------
    # G1: ELF symbols and .text.hot budget
    # ------------------------------------------------------------------
    def test_01_g1_eagle_elf_required_symbols_and_tables(self):
        self.assertTrue(
            os.path.isfile(ELF),
            f"missing Eagle ELF (RED until the Eagle variant is built): {ELF}",
        )
        syms = readelf_symbols(ELF)
        required = [
            "wifi_mail_dispatch",
            "eagle_mail_set_pcie_addr",
            "eagle_mail_set_desc",
            "eagle_mail_set_port_type",
            "eagle_mail_set_tx_ring_pcie",
            "eagle_mail_set_tx_buf_hw",
            "eagle_mail_set_rx_txdone_hw",
            "eagle_mail_set_txrx_reg",
            "eagle_mail_set_token_id_size",
            "eagle_mail_set_hwnat_init",
            "eagle_mail_set_tx_buf_check_addr",
            "eagle_mail_get_npu_info",
            "eagle_mail_get_rxdesc_base",
            "eagle_mail_get_npu_version",
            "eagle_ring_desc_base",
        ]
        missing = [s for s in required if s not in syms]
        self.assertEqual(
            missing, [], f"Eagle ELF is missing required symbols: {missing}"
        )
        for table, min_size in (
            ("set_wait_func_table", 34 * 4),
            ("get_wait_func_table", 11 * 4),
        ):
            self.assertIn(table, syms, f"missing symbol {table} in ELF")
            size = syms[table][1]
            self.assertGreaterEqual(
                size,
                min_size,
                f"{table} is {size} B, expected >= {min_size} B",
            )

    def test_02_g1_hot_text_budget(self):
        self.assertTrue(
            os.path.isfile(MAP),
            f"missing Eagle map (RED until the Eagle variant is built): {MAP}",
        )
        info = parse_map_sections(_read(MAP))
        total_hot = info["sections"].get(".text.hot", 0)
        self.assertLessEqual(
            total_hot,
            HOT_TEXT_LIMIT,
            f".text.hot total {total_hot} B exceeds {HOT_TEXT_LIMIT} B",
        )
        # If the variant explicitly enables HAS_HOT_TEXT, the section must
        # be present and hold the Eagle rx data-path loop.
        defs = _build_defines()
        macros = _active_macros(defs, "npu_config.h")
        if "HAS_HOT_TEXT" in macros:
            self.assertGreater(
                total_hot, 0, "HAS_HOT_TEXT is defined but .text.hot is empty"
            )
            self.assertIn(
                "eagle_rxdmad_loop",
                info["hot_syms"],
                "eagle_rxdmad_loop (NPU_HOT) is not placed in .text.hot",
            )

    # ------------------------------------------------------------------
    # G2: Buffer SRAM <= 480 KiB and allocator overflow guard
    # ------------------------------------------------------------------
    def test_03_g2_buffer_sram_budget_480kib(self):
        defs = _build_defines()
        pre = _preprocess(SRAM_C, defs)
        lo = parse_sram_entries(pre, "sram_size_lo")
        hi = parse_sram_entries(pre, "sram_size_hi")
        entries = dict(lo + hi)
        used = sum(((sz + 31) & ~31) for _, sz in lo + hi)
        headroom = BUFFER_SRAM_LIMIT - used
        self.assertLessEqual(
            used,
            BUFFER_SRAM_LIMIT,
            f"aligned Buffer SRAM usage {used:#x} B ({used}) exceeds "
            f"{BUFFER_SRAM_LIMIT:#x} B (headroom {headroom})",
        )
        # Phase 2-3 Master Spec compressed Eagle Buffer SRAM budget
        for tid, expected in (
            (1, 0x1D040),
            (31, 0x601),
            (132, 0x10000),
            (133, 0x10000),
            (138, 0x6000),
        ):
            self.assertEqual(
                entries.get(tid),
                expected,
                f"AN7581 Eagle SRAM block type {tid} must stay {expected:#x}",
            )
        ext_m = re.search(
            r"\bsram_size_ext\s*\[\s*\]\s*=\s*\{(.*?)\}\s*;", pre, re.S
        )
        self.assertIsNotNone(ext_m, "sram_size_ext not found after preprocessing")
        ext = parse_sram_entries(pre, "sram_size_ext")
        self.assertIn(
            41,
            {tid for tid, _ in ext},
            "AN7581 Eagle Phase 2-3 Master Spec allocates ext type 41 (STA-QLimit)",
        )
        self.assertGreater(headroom, 0)

    def test_04_g2_sram_allocator_end_overflow_guard(self):
        body = _strip_comments(extract_function_body(_read(SRAM_C), "sram_buf_alloc_impl"))
        norm = re.sub(r"\s+", " ", body)
        patterns = [
            r"\bsize_class\s*>\s*(?:SRAM_SIZE|sram_alloc_ceiling|ceiling|limit)\s*-",
            r"\b(?:SRAM_SIZE|sram_alloc_ceiling|ceiling|limit)\s*-[^;<>]*<\s*size_class\b",
            r"\bsize_class\s*>\s*(?:SRAM_SIZE|sram_alloc_ceiling|ceiling|limit)\b",
            r"\baligned\s*>\s*(?:SRAM_SIZE|sram_alloc_ceiling|ceiling|limit)\s*-",
            r"\b(?:sram_alloc_offset|offset|aligned|base)\s*\+\s*size_class\s*>\s*\(?\s*(?:SRAM_SIZE|sram_alloc_ceiling|ceiling|limit)\s*\)?",
        ]
        self.assertTrue(
            any(re.search(p, norm) for p in patterns),
            "sram_buf_alloc_impl lacks an end-of-SRAM check "
            "(size_class > SRAM_SIZE - offset / offset + size_class > SRAM_SIZE)",
        )

    # ------------------------------------------------------------------
    # G3: Data SRAM <= 32 KiB usable, __bss_end below NDBG page
    # ------------------------------------------------------------------
    def test_05_g3_data_sram_budget_and_bss_end(self):
        self.assertTrue(
            os.path.isfile(ELF),
            f"missing Eagle ELF (RED until the Eagle variant is built): {ELF}",
        )
        sections = readelf_sections(ELF)
        data = sections.get(".data", (0, 0, ""))[1]
        bss = sections.get(".bss", (0, 0, ""))[1]
        total = data + bss
        self.assertLessEqual(
            total,
            DATA_SRAM_LIMIT,
            f".data ({data:#x}) + .bss ({bss:#x}) = {total:#x} B exceeds "
            f"{DATA_SRAM_LIMIT:#x} B",
        )
        self.assertTrue(
            os.path.isfile(MAP),
            f"missing Eagle map: {MAP}",
        )
        info = parse_map_sections(_read(MAP))
        self.assertIsNotNone(
            info["bss_end"], "__bss_end not found in firmware.map"
        )
        self.assertLess(
            info["bss_end"],
            NDBG_BASE,
            f"__bss_end {info['bss_end']:#x} overlaps NDBG page at {NDBG_BASE:#x}",
        )

    # ------------------------------------------------------------------
    # G4: Linux 7.4 mailbox manifest and Eagle command coverage
    # ------------------------------------------------------------------
    def test_06_g4_linux_npu_c_mailbox_manifest(self):
        self.assertTrue(os.path.isfile(LINUX_NPU_C), f"missing {LINUX_NPU_C}")
        self.assertTrue(os.path.isfile(OFFLOAD_H), f"missing {OFFLOAD_H}")
        npu_c = _read(LINUX_NPU_C)
        offload_h = _read(OFFLOAD_H)
        set_ids = parse_enum_ids(offload_h, "airoha_npu_wlan_set_cmd")
        get_ids = parse_enum_ids(offload_h, "airoha_npu_wlan_get_cmd")
        calls = parse_linux_mail_manifest(npu_c)
        self.assertGreater(len(calls), 0, "no mt76_npu_*_msg calls parsed")
        used_set = set()
        used_get = set()
        for c in calls:
            self.assertIn(
                c["cmd"],
                set_ids if c["kind"] == "send" else get_ids,
                f"Linux npu.c:{c['line']} uses unknown mailbox command {c['cmd']}",
            )
            if c["kind"] == "send":
                used_set.add(set_ids[c["cmd"]])
            else:
                used_get.add(get_ids[c["cmd"]])
        self.assertEqual(
            used_set,
            LINUX_SET_IDS,
            f"Linux npu.c SET command ids drifted: {sorted(used_set)}",
        )
        self.assertEqual(
            used_get,
            LINUX_GET_IDS,
            f"Linux npu.c GET command ids drifted: {sorted(used_get)}",
        )
        self.assertEqual(
            len(used_set) + len(used_get),
            11,
            "Linux 7.4 npu.c must use exactly 11 distinct mailbox commands",
        )
        # Every call-site interface ID must be in the G6 command-level domain.
        for c in calls:
            domain = LINUX_CMD_RING_DOMAINS.get(c["cmd"])
            if domain is None:
                continue
            ifaces = _resolve_iface_expr(c["iface"], npu_c)
            illegal = sorted(ifaces - domain)
            self.assertEqual(
                illegal,
                [],
                f"Linux npu.c:{c['line']} {c['cmd']} interface {c['iface']!r} "
                f"resolves to {sorted(ifaces)}, outside {sorted(domain)}",
            )

    def test_07_g4_eagle_tables_cover_linux_commands_and_dispatch(self):
        defs = _build_defines()
        globals_pre = _preprocess(GLOBALS_C, defs)
        tables = parse_fw_tables(globals_pre)
        set_decl, set_entries = tables["set_wait_func_table"]
        get_decl, get_entries = tables["get_wait_func_table"]
        self.assertGreater(set_decl, max(LINUX_SET_IDS))
        self.assertGreater(get_decl, max(LINUX_GET_IDS))
        self.assertGreaterEqual(len(set_entries), len(LINUX_SET_IDS))
        self.assertGreaterEqual(len(get_entries), len(LINUX_GET_IDS))
        for idx in sorted(LINUX_SET_IDS):
            self.assertLess(idx, len(set_entries), f"set_wait slot {idx} missing")
            self.assertNotIn(
                set_entries[idx], ("", "NULL", "(void *)0", "0"),
                f"set_wait_func_table[{idx}] is NULL (Linux sends it)",
            )
        for idx in sorted(LINUX_GET_IDS):
            self.assertLess(idx, len(get_entries), f"get_wait slot {idx} missing")
            self.assertNotIn(
                get_entries[idx], ("", "NULL", "(void *)0", "0"),
                f"get_wait_func_table[{idx}] is NULL (Linux sends it)",
            )
        wifi_pre = _preprocess(WIFI_C, defs)
        body = extract_function_body(wifi_pre, "wifi_mail_dispatch")
        for case_num, slot, table in (
            (1, 33, "set_wait_func_table"),
            (3, 10, "get_wait_func_table"),
        ):
            seg_m = re.search(
                r"case\s+" + str(case_num) + r"\s*:(.*?)(?=case\s+\d+\s*:|"
                r"default\s*:)",
                body,
                re.S,
            )
            self.assertIsNotNone(
                seg_m, f"wifi_mail_dispatch has no case {case_num} branch"
            )
            seg = seg_m.group(1)
            allowed = bool(
                re.search(r">\s*\(?\s*" + str(slot) + r"\b", seg)
                or re.search(r">=\s*\(?\s*" + str(slot + 1) + r"\b", seg)
                or re.search(r"sizeof\s*\(\s*" + table + r"\b", seg)
                or re.search(r"ARRAY_SIZE\s*\(\s*" + table + r"\b", seg)
            )
            self.assertTrue(
                allowed,
                f"wifi_mail_dispatch case {case_num} does not allow slot "
                f"{slot} (expected bound > {slot}): {seg.strip()[:300]}",
            )
            old = 30 if case_num == 1 else 9
            self.assertIsNone(
                re.search(r">\s*\(?\s*" + str(old) + r"\b", seg),
                f"wifi_mail_dispatch case {case_num} still caps at {old}",
            )

    def test_08_g4_eagle_version_and_abi_slot_semantics(self):
        defs = _build_defines()
        eagle_pre = _preprocess(EAGLE_C, defs)
        body = extract_function_body(eagle_pre, "eagle_mail_get_npu_version")
        has_value = bool(
            re.search(r"7\s*(?:[uU])?\s*<<\s*16", body)
            and re.search(r"\|\s*8(?:[uUlL]+)?\b", body)
        )
        self.assertTrue(
            has_value,
            "eagle_mail_get_npu_version must return (7 << 16) | 8 for "
            "Linux NPU version 7.8",
        )
        self.assertRegex(
            body,
            r"msg\s*\[\s*2\s*\]",
            "eagle_mail_get_npu_version must write msg[2]",
        )
        # Tables must carry the Linux 7.4 slot meanings.
        tables = parse_fw_tables(_preprocess(GLOBALS_C, defs))
        set_entries = tables["set_wait_func_table"][1]
        get_entries = tables["get_wait_func_table"][1]
        for idx, expected in EAGLE_SET_SLOTS.items():
            self.assertGreater(len(set_entries), idx)
            self.assertEqual(
                set_entries[idx],
                expected,
                f"set_wait_func_table[{idx}] must be {expected}",
            )
        for idx, expected in EAGLE_GET_SLOTS.items():
            self.assertGreater(len(get_entries), idx)
            self.assertEqual(
                get_entries[idx],
                expected,
                f"get_wait_func_table[{idx}] must be {expected}",
            )

    # ------------------------------------------------------------------
    # G5: Full Eagle ABI tables 34/11, KITE no regression
    # ------------------------------------------------------------------
    def test_09_g5_eagle_full_abi_tables(self):
        defs = _build_defines()
        tables = parse_fw_tables(_preprocess(GLOBALS_C, defs))
        set_decl, set_entries = tables["set_wait_func_table"]
        get_decl, get_entries = tables["get_wait_func_table"]
        self.assertEqual(set_decl, 34, "Eagle set_wait_func_table must be [34]")
        self.assertEqual(len(set_entries), 34)
        self.assertEqual(get_decl, 11, "Eagle get_wait_func_table must be [11]")
        self.assertEqual(len(get_entries), 11)
        for name, entries in (
            ("set_wait_func_table", set_entries),
            ("get_wait_func_table", get_entries),
        ):
            for i, entry in enumerate(entries):
                self.assertNotIn(
                    entry, ("", "NULL", "(void *)0", "0"),
                    f"Eagle {name}[{i}] is empty/NULL",
                )
        # Linux 7.4 / KITE aligned slot order: [8]=SUPPORT_MAP/dump_mapping, [9]=MDC_LOCK, [10]=NPU_VERSION.
        self.assertEqual(get_entries[8], "eagle_mail_get_dump_mapping")
        self.assertEqual(get_entries[9], "eagle_mail_get_mdc_lock")
        self.assertEqual(get_entries[10], "eagle_mail_get_npu_version")
        # A NULL function slot must return 0, not report success.
        wifi_pre = _preprocess(WIFI_C, defs)
        call_body = extract_function_body(wifi_pre, "wifi_mail_call")
        m = re.search(
            r"if\s*\(\s*(?:!\s*fn|fn\s*==\s*(?:NULL|0))\s*\)\s*"
            r"\{?\s*return\s+(\d+)\s*;",
            call_body,
        )
        self.assertIsNotNone(
            m, "wifi_mail_call must guard a NULL fn and return 0"
        )
        self.assertEqual(
            int(m.group(1)),
            0,
            "wifi_mail_call(NULL, ...) must return 0, not 1",
        )

    def test_10_g5_kite_tables_no_regression(self):
        defs = _kite_defines(_build_defines())
        tables = parse_fw_tables(_preprocess(GLOBALS_C, defs))
        set_decl, set_entries = tables["set_wait_func_table"]
        get_decl, get_entries = tables["get_wait_func_table"]
        self.assertEqual(set_decl, 34)
        self.assertEqual(len(set_entries), 34)
        self.assertEqual(get_decl, 11)
        self.assertEqual(len(get_entries), 11)
        for name, entries in (
            ("KITE set_wait_func_table", set_entries),
            ("KITE get_wait_func_table", get_entries),
        ):
            for i, entry in enumerate(entries):
                self.assertNotIn(
                    entry, ("", "NULL", "(void *)0", "0"),
                    f"{name}[{i}] is empty/NULL",
                )
        self.assertEqual(set_entries[30:34], KITE_SET_TAIL)
        self.assertEqual(get_entries[10], "wifi_mail_get_npu_version")
        wifi_pre = _preprocess(WIFI_C, defs)
        body = extract_function_body(wifi_pre, "wifi_mail_dispatch")
        for case_num, slot in ((1, 33), (3, 10)):
            seg_m = re.search(
                r"case\s+" + str(case_num) + r"\s*:(.*?)(?=case\s+\d+\s*:|"
                r"default\s*:)",
                body,
                re.S,
            )
            self.assertIsNotNone(seg_m)
            seg = seg_m.group(1)
            self.assertTrue(
                re.search(r">\s*\(?\s*" + str(slot) + r"\b", seg)
                or re.search(r">=\s*\(?\s*" + str(slot + 1) + r"\b", seg)
                or re.search(r"sizeof\s*\(\s*(?:set|get)_wait_func_table\b", seg),
                f"KITE dispatch case {case_num} regressed below slot {slot}",
            )

    # ------------------------------------------------------------------
    # G6: PCIe windows, ring universe and command matrix, aliases
    # ------------------------------------------------------------------
    def test_11_g6_pcie_window_registers(self):
        defs = _build_defines()
        macros = _active_macros(defs, "npu_regs.h")
        expected = {
            "PCIE0_WIN_BASE": 0x1FC08030,
            "PCIE0_WIN_END": 0x1FC08034,
            "PCIE1_WIN_BASE": 0x1FC28030,
            "PCIE1_WIN_END": 0x1FC28034,
            "PCIE2_WIN_BASE": 0x1FC48030,
            "PCIE2_WIN_END": 0x1FC48034,
        }
        for name, want in expected.items():
            self.assertIn(name, macros, f"AN7581 npu_regs.h must define {name}")
            try:
                got_s = macros[name].strip()
                while got_s.startswith("(") and got_s.endswith(")"):
                    got_s = got_s[1:-1].strip()
                got = int(got_s, 0)
            except ValueError as exc:
                raise AssertionError(f"{name} is not a numeric literal: {macros[name]!r}") from exc
            self.assertEqual(
                got, want, f"{name} must be {want:#x} on AN7581, got {got:#x}"
            )
        for name, value in macros.items():
            if re.match(r"^PCIE\d+_WIN_(?:BASE|END)$", name):
                try:
                    v_s = value.strip()
                    while v_s.startswith("(") and v_s.endswith(")"):
                        v_s = v_s[1:-1].strip()
                    v = int(v_s, 0)
                except ValueError:
                    continue
                self.assertNotEqual(
                    v, 0x1FA90038,
                    f"{name} still uses the AN7552 window address 0x1FA90038",
                )
        pre = _preprocess(REGS_H, defs)
        self.assertNotIn(
            "0x1FA90038",
            pre.lower(),
            "active AN7581 npu_regs.h still references 0x1FA90038",
        )

    def test_12_g6_required_ring_universe_and_command_matrix(self):
        self.assertEqual(
            REQUIRED_RINGS, {0, 1, 2, 5, 6, 7, 8, 9, 10, 15}
        )
        results = _ring_harness_results()
        used_ops = set()
        for op_name, expected in RING_MATRIX.items():
            matches = [
                op for op, accepted in results.items()
                if accepted == expected and op not in used_ops
            ]
            self.assertTrue(
                matches,
                f"eagle_gate_ring_ok has no op matching {op_name} matrix "
                f"{sorted(expected)}; observed sets: "
                f"{sorted({tuple(sorted(s)) for s in results.values()})[:12]}",
            )
            op = matches[0]
            used_ops.add(op)
            for bad in (13, 14, 16, 31):
                self.assertEqual(
                    bad in results[op], False,
                    f"{op_name} op {op} must reject ring {bad}",
                )
        self.assertEqual(len(used_ops), len(RING_MATRIX))

    def test_13_g6_tri_band_ring_aliases_in_handler_source(self):
        defs = _build_defines()
        eagle_pre = _preprocess(EAGLE_C, defs)
        bodies = {
            "eagle_mail_get_rxdesc_base": extract_function_body(
                eagle_pre, "eagle_mail_get_rxdesc_base"
            ),
            "npu_set_pcie_base_eagle": extract_function_body(
                eagle_pre, "npu_set_pcie_base_eagle"
            ),
            "npu_mbox_init_rxd_wrapper": extract_function_body(
                eagle_pre, "npu_mbox_init_rxd_wrapper"
            ),
        }

        def handles(body, ring):
            return bool(
                re.search(r"\bcase\s+" + str(ring) + r"\s*:", body)
                or re.search(r"\bring\s*==\s*" + str(ring) + r"\b", body)
            )

        # GET_RXDESC_BASE must explicitly serve 2/7 and the 11/12 aliases.
        for ring in (2, 7, 11, 12):
            self.assertTrue(
                handles(bodies["eagle_mail_get_rxdesc_base"], ring),
                f"eagle_mail_get_rxdesc_base does not handle ring {ring}",
            )
        # SET_PCIE_ADDR ring 2/7 must reach tri-band base slots.
        for ring in (2, 7):
            self.assertTrue(
                handles(bodies["npu_set_pcie_base_eagle"], ring),
                f"npu_set_pcie_base_eagle does not handle ring {ring}",
            )
        # SET_DESC ring 2/7 must not fall into the wrong-ring path.
        for ring in (2, 7):
            self.assertTrue(
                handles(bodies["npu_mbox_init_rxd_wrapper"], ring),
                f"npu_mbox_init_rxd_wrapper does not handle ring {ring}",
            )

    # ------------------------------------------------------------------
    # G7: NULL / invalid-arg guards and ring 15 sentinel
    # ------------------------------------------------------------------
    def test_14_g7_dispatch_null_base_and_cnt_guard(self):
        defs = _build_defines()
        wifi_pre = _preprocess(WIFI_C, defs)
        body = extract_function_body(wifi_pre, "wifi_mail_dispatch")
        # The guard must run before any computation/dereference of msg;
        # a plain 'u32 *msg;' declaration may precede it.
        first_use = re.search(r"\bmsg\s*(?:=|\[)", body)
        prefix = body[: first_use.start()] if first_use else body
        guards = list(
            re.finditer(
                r"if\s*\(([^)]*)\)\s*\{?\s*return\s+0\s*;", prefix, re.S
            )
        )
        seen_base = False
        seen_cnt = False
        for g in guards:
            cond = g.group(1)
            zb = bool(
                re.search(r"!\s*base\b|\bbase\s*==\s*0\b|\b0\s*==\s*base\b", cond)
            )
            zc = bool(
                re.search(r"!\s*cnt\b|\bcnt\s*==\s*0\b|\b0\s*==\s*cnt\b", cond)
            )
            if zb and zc:
                # A combined guard must fire when either is zero.
                if "||" in cond and "&&" not in cond:
                    seen_base = seen_cnt = True
            elif zb:
                seen_base = True
            elif zc:
                seen_cnt = True
        self.assertTrue(
            seen_base and seen_cnt,
            "wifi_mail_dispatch must return 0 before touching msg when "
            "base == 0 or cnt == 0",
        )

    def test_15_g7_eagle_mail_entry_null_guards(self):
        defs = _build_defines()
        eagle_pre = _preprocess(EAGLE_C, defs)
        names = sorted(
            set(
                re.findall(
                    r"\bint\s+(eagle_mail_(?:set|get)_\w+)\s*\([^;{}]*\)\s*\{",
                    eagle_pre,
                )
            )
        )
        self.assertTrue(names, "no eagle_mail_* handlers found in Eagle source")
        bad = []
        for name in names:
            body = extract_function_body(eagle_pre, name)
            if not first_stmt_is_msg_guard(body):
                bad.append(name)
        self.assertEqual(
            bad, [], f"eagle_mail_* entries missing first-statement msg guard: {bad}"
        )

    def test_16_g7_ring15_sentinel_publish_guard(self):
        v = [0x200D4580, 0x200D8560, 0x200D8450, 0x200D8000]
        cases = [(0, 0, 0, 0)]
        for i in range(4):
            c = list(v)
            c[i] = 0
            cases.append(tuple(c))
        for bad in (0xC0000000, 0xFFFFFFFF, 0xFFFFFFFC):
            for i in range(4):
                c = [v[0], v[1], v[2], v[3]]
                c[i] = bad
                cases.append(tuple(c))
        cases.append(tuple(v))
        res = _publish_harness(cases)
        for c in cases[:-1]:
            self.assertEqual(
                res.get(c), 0,
                f"eagle_gate_publish_ok{c} must fail for zero/out-of-range base",
            )
        self.assertEqual(
            res.get(tuple(v)), 1,
            "eagle_gate_publish_ok must accept four valid non-zero bases",
        )

    # ------------------------------------------------------------------
    # G8: Dual HIF address validation and no ignored range checks
    # ------------------------------------------------------------------
    def test_17_g8_dual_hif_address_windows_and_linux_offset(self):
        pairs = [
            ((0, 0), 0),
            ((1, 0), 0),
            ((0, 0x200D4581), 0),
            ((0, 0x200D4582), 0),
            ((0, 0x200D4583), 0),
            ((1, 0x280D8561), 0),
            ((0, 0xC0000000), 0),
            ((1, 0xC0000000), 0),
            ((0, 0xFFFFFFFF), 0),
            ((1, 0xFFFFFFFF), 0),
            ((0, 0xFFFFFFFC), 0),
            ((0, 0xBFFFFFF8), 0),
            ((0, 0xBFFFFFFC), 0),
            ((2, 0x200D4580), 0),
            ((3, 0x280D8560), 0),
            ((0xFFFFFFFF, 0x200D4580), 0),
            ((0, 0x200D4580), 1),
            ((0, 0x200D8560), 1),
            ((1, 0x280D8560), 1),
        ]
        res = _addr_harness([p[0] for p in pairs])
        for pair, want in pairs:
            self.assertEqual(
                res.get(pair), want,
                f"eagle_gate_addr_ok{pair} expected {want}, got {res.get(pair)}",
            )
        # Linux secondary HIF offset is 0x4000 from the WFDMA register blocks.
        npu_c = _read(LINUX_NPU_C)
        self.assertRegex(
            npu_c,
            r"hif1_ofs\s*=\s*dev->hif2\s*\?\s*MT_WFDMA0_PCIE1\(0\)\s*-\s*"
            r"MT_WFDMA0\(0\)\s*:\s*0",
            "Linux npu.c secondary HIF offset formula changed",
        )
        self.assertRegex(
            npu_c,
            r"hif1_ofs",
        )
        self.assertRegex(
            npu_c,
            r"(?:dma_addr|phy_addr)[^;\n]*\+\s*hif1_ofs|"
            r"\+\s*hif1_ofs\s*\+",
            "Linux npu.c no longer adds hif1_ofs for the secondary HIF",
        )
        regs_h = _read(LINUX_MT7996_REGS_H)
        m0 = re.search(r"#define\s+MT_WFDMA0_BASE\s+(0x[0-9a-fA-F]+|\d+)", regs_h)
        m1 = re.search(r"#define\s+MT_WFDMA0_PCIE1_BASE\s+(0x[0-9a-fA-F]+|\d+)", regs_h)
        self.assertIsNotNone(m0, "MT_WFDMA0_BASE not found in mt7996/regs.h")
        self.assertIsNotNone(m1, "MT_WFDMA0_PCIE1_BASE not found in mt7996/regs.h")
        self.assertEqual(
            int(m1.group(1), 0) - int(m0.group(1), 0),
            HIF1_OFS,
            "MT_WFDMA0_PCIE1_BASE - MT_WFDMA0_BASE must be 0x4000",
        )

    def test_18_g8_no_ignored_addr_checks_and_gate_seam_used(self):
        defs = _build_defines()
        eagle_pre = _preprocess(EAGLE_C, defs)
        bad = find_ignored_gate_calls(
            eagle_pre, ("eagle_addr_in_range", "eagle_gate_addr_ok")
        )
        self.assertEqual(
            bad,
            [],
            "standalone address-range check call(s) ignore their return value: "
            f"{bad}",
        )
        # The pure-logic seam must actually be wired into the Eagle source.
        combined = eagle_pre
        if os.path.isfile(WIFI_H):
            combined += "\n" + _strip_comments(_read(WIFI_H))
        for fn in (
            "eagle_gate_ring_ok",
            "eagle_gate_addr_ok",
            "eagle_gate_publish_ok",
        ):
            self.assertRegex(
                _strip_comments(combined),
                r"\b" + fn + r"\s*\(",
                f"Eagle handler source does not call gate seam {fn}()",
            )
        # ring 15 publish path must be guarded rather than blindly writing +8.
        bodies = [extract_function_body(eagle_pre, "npu_set_pcie_base_eagle")]
        try:
            bodies.append(extract_function_body(eagle_pre, "eagle_mail_set_pcie_addr"))
        except AssertionError:
            pass
        body = "\n".join(bodies)
        self.assertRegex(
            body,
            r"\beagle_gate_publish_ok\s*\(",
            "npu_set_pcie_base_eagle ring=15 path must call "
            "eagle_gate_publish_ok()",
        )
        self.assertNotRegex(
            _strip_comments(body),
            r"REG32\s*\(\s*0\s*\+\s*8\s*\)",
            "ring 15 path must never write REG32(0 + 8)",
        )

    def test_19_wave3_review_p1_fixes(self):
        """Regression lock for Wave 3 independent review P1/P2 findings."""
        defs = _build_defines()
        eagle_pre = _preprocess(EAGLE_C, defs)
        globals_pre = _preprocess(GLOBALS_C, defs)
        wifi_h = _strip_comments(_read(WIFI_H))
        eagle_dp_src = _strip_comments(_read(EAGLE_DP_C))

        # 1. Per-band MSDU PG ring clamp matches compact SRAM capacity {256, 512, 1024}
        pg_body = extract_function_body(eagle_pre, "eagle_msdu_pg_ring_init")
        self.assertRegex(
            pg_body,
            r"\{\s*256\s*,\s*512\s*,\s*1024\s*\}",
            "eagle_msdu_pg_ring_init must clamp per-band to {256, 512, 1024}",
        )

        # 2. Ring 15 txdone index publish must guard eagle_txdone_ring_cnt > 0
        #    (and omit txdone write entirely under NPU_DISABLE_WIFI_TX).
        pcie_body = extract_function_body(eagle_pre, "npu_set_pcie_base_eagle")
        if any("NPU_DISABLE_WIFI_TX" in d for d in defs):
            self.assertNotRegex(
                pcie_body,
                r"eagle_txdone_ring_cnt\s*-\s*1",
                "ring 15 must not publish txdone index when NPUTX=0",
            )
        else:
            self.assertRegex(
                pcie_body,
                r"if\s*\(\s*eagle_txdone_ring_cnt\s*>\s*0\s*\)",
                "ring 15 must guard eagle_txdone_ring_cnt > 0 before subtracting 1",
            )

        # 3. MT7996 TX ring depth/mask is per-band (512/1024), no hardcoded 0x7FF0 in dp.c
        self.assertRegex(
            wifi_h,
            r"#ifdef\s+MT7996_EAGLE[\s\S]*?#define\s+EAGLE_TX_RING_MASK_BAND\s*\(\s*b\s*\)",
            "MT7996_EAGLE must define per-band EAGLE_TX_RING_MASK_BAND(b)",
        )
        self.assertNotRegex(
            eagle_dp_src,
            r"&\s*0x7FF0\b",
            "npu_wifi_eagle_dp.c must use EAGLE_TX_RING_BYTE_MASK_BAND(band), not hardcoded 0x7FF0",
        )

        # 4. Eagle get_wait_func_table[8..9] matches Linux 7.4 / KITE order
        _, get_entries = parse_fw_table(globals_pre, "get_wait_func_table")
        self.assertEqual(get_entries[8], "eagle_mail_get_dump_mapping")
        self.assertEqual(get_entries[9], "eagle_mail_get_mdc_lock")
        self.assertEqual(get_entries[10], "eagle_mail_get_npu_version")

        # 5. Gate 2C HIL fix: eagle_tx_ring_desc[0..1] must be populated even when NPUTX=0
        wifi_pre = _preprocess(WIFI_C, defs)
        self.assertRegex(
            wifi_pre,
            r"eagle_tx_ring_desc\s*\[\s*0\s*\]\s*=\s*eagle_ring_desc_base\s*\(\s*3\s*\)",
            "eagle_tx_ring_desc[0] must be initialized even under NPUTX=0",
        )
        self.assertRegex(
            wifi_pre,
            r"eagle_tx_ring_desc\s*\[\s*1\s*\]\s*=\s*eagle_ring_desc_base\s*\(\s*4\s*\)",
            "eagle_tx_ring_desc[1] must be initialized even under NPUTX=0",
        )

    def test_20_gate3_tx_ring_depth_and_dma_bounds(self):
        """Gate 3 (NPUTX=1) TDD lock: per-band TX ring depth (512/1024),
        DMA-bounded eagle_tx_buf_space_clear (128K/256K), bounded
        eagle_tx_stage_init, and null-base guards in TX datapath."""
        defs = _build_defines()
        wifi_h = _strip_comments(_read(WIFI_H))
        eagle_c_src = _strip_comments(_read(EAGLE_C))
        eagle_dp_src = _strip_comments(_read(EAGLE_DP_C))
        eagle_pre = _preprocess(EAGLE_C, defs)
        dp_pre = _preprocess(EAGLE_DP_C, defs)

        # 1. Per-band TX ring macros for MT7996_EAGLE: Band 0 = 512 (0x1FF), Band 1 (MT_BAND2) = 1024 (0x3FF)
        self.assertRegex(
            wifi_h,
            r"#define\s+EAGLE_TX_RING_ENTRIES_BAND\s*\(\s*b\s*\)\s*\(\s*\(b\)\s*\?\s*1024u?\s*:\s*512u?\s*\)",
            "MT7996_EAGLE must define EAGLE_TX_RING_ENTRIES_BAND(b) as 512 (band0) / 1024 (band1)",
        )
        self.assertRegex(
            wifi_h,
            r"#define\s+EAGLE_TX_RING_MASK_BAND\s*\(\s*b\s*\)\s*\(\s*\(b\)\s*\?\s*0x3FFu?\s*:\s*0x1FFu?\s*\)",
            "MT7996_EAGLE must define EAGLE_TX_RING_MASK_BAND(b) as 0x1FF (band0) / 0x3FF (band1)",
        )
        self.assertRegex(
            wifi_h,
            r"#define\s+EAGLE_TX_BUF_SPACE_SIZE_BAND\s*\(\s*b\s*\)",
            "MT7996_EAGLE must define per-band EAGLE_TX_BUF_SPACE_SIZE_BAND(b)",
        )

        # 2. No leftover single-band EAGLE_TX_RING_MASK/ENTRIES in eagle.c or eagle_dp.c
        self.assertNotRegex(
            eagle_dp_src,
            r"\bEAGLE_TX_RING_(?:BYTE_)?MASK\b(?!_BAND)",
            "npu_wifi_eagle_dp.c must use EAGLE_TX_RING_MASK_BAND / EAGLE_TX_RING_BYTE_MASK_BAND",
        )
        self.assertNotRegex(
            eagle_c_src,
            r"\bEAGLE_TX_RING_ENTRIES\b(?!_BAND)",
            "npu_wifi_eagle.c must use EAGLE_TX_RING_ENTRIES_BAND(band)",
        )

        # 3. eagle_tx_buf_space_clear takes explicit size (no fixed 0x80000 overflow)
        clear_body = extract_function_body(eagle_pre, "eagle_tx_buf_space_clear")
        self.assertNotRegex(
            clear_body,
            r"0x80000\b",
            "eagle_tx_buf_space_clear must not hardcode 0x80000 (overflows MT7996 128K/256K DMA)",
        )
        set_txbuf_body = extract_function_body(
            eagle_pre, "npu_set_tx_ring_buf_space_phy_base_eagle"
        )
        self.assertRegex(
            set_txbuf_body,
            r"eagle_tx_buf_space_clear\s*\(\s*base\s*,\s*(?:0x20000|\(+\s*0\s*\)\s*\?\s*1024u?\s*:\s*512u?\s*\)\s*\*\s*256)",
            "PG0 (Band 0) must clear 512*256 (0x20000 B), not 512 KB",
        )
        self.assertRegex(
            set_txbuf_body,
            r"eagle_tx_buf_space_clear\s*\(\s*base\s*,\s*(?:0x40000|\(+\s*1\s*\)\s*\?\s*1024u?\s*:\s*512u?\s*\)\s*\*\s*256)",
            "PG1/PG2 (Band 2) must clear 1024*256 (0x40000 B), not 512 KB",
        )

        # 4. eagle_tx_stage_init must not have an unbounded spin-wait on npu_tx_pkt_buf_addr
        stage_init_body = extract_function_body(eagle_pre, "eagle_tx_stage_init")
        self.assertNotRegex(
            stage_init_body,
            r"while\s*\(\s*npu_tx_pkt_buf_addr\s*==\s*0\s*\)",
            "eagle_tx_stage_init must not spin forever inside hart 0 mailbox handler",
        )

        # 5. Null-base guards in TX datapath functions
        for fn in (
            "eagle_tx_ring_fill",
            "eagle_tdma_to_wifi",
            "eagle_tx_ring_room",
        ):
            body = extract_function_body(dp_pre, fn)
            self.assertRegex(
                body,
                r"==\s*0",
                f"{fn} must guard against uninitialized/zero ring or buffer base",
            )
        # eagle_tx_ring_fill_fast is guarded under #ifdef HAS_ID_BATCH; verify in source
        fast_body = extract_function_body(eagle_dp_src, "eagle_tx_ring_fill_fast")
        self.assertRegex(
            fast_body,
            r"==\s*0",
            "eagle_tx_ring_fill_fast must guard against uninitialized/zero ring or buffer base",
        )
        if not any("NPU_DISABLE_WIFI_TX" in d for d in defs):
            for fn in ("eagle_tx_stage", "eagle_tx_ring_push"):
                body = extract_function_body(dp_pre, fn)
                self.assertRegex(
                    body,
                    r"eagle_stage_base\s*\[\s*band\s*\]\s*==\s*0",
                    f"{fn} must guard against eagle_stage_base[band] == 0",
                )

    # ------------------------------------------------------------------
    # Gate 4: MT7996 Eagle RRO v3 IND, MSDU page rings, session/DEL_STA
    # ------------------------------------------------------------------
    def test_21_gate4_rro_ind_v3_8b_consumer(self):
        """MT7996 RRO v3 ring 8 consumes 8-byte mt76_wed_rro_ind entries:
        magic count in data1[31:29], seq_id/start_seq/ind_reason in data0,
        ind_count in data1[12:0], addr_elem/session table lookup, and
        CPU-index publish through eagle_ind_cmd_pcie_base + 8."""
        defs = _build_defines()
        dp_pre = _preprocess(EAGLE_DP_C, defs)
        body = extract_function_body(dp_pre, "eagle_ind_cmd_v3_handle")

        self.assertRegex(
            body,
            r"eagle_ind_cmd_desc_base\s*\+\s*8\s*\*",
            "8-byte RRO_IND consumer must stride ring 8 descriptors by 8 bytes",
        )
        self.assertRegex(
            body,
            r">>\s*29|&\s*0x7u?\b",
            "v3 IND consumer must read the 3-bit magic count/generation",
        )
        self.assertRegex(
            body,
            r"&\s*0x1fff|&\s*0x1FFFu?|0x1fff\b",
            "v3 IND consumer must mask ind_count to 13 bits",
        )
        self.assertRegex(
            body,
            r"(?i)0xfff\b",
            "v3 IND consumer must mask seq_id/start_seq to 12 bits",
        )
        self.assertRegex(
            body,
            r"ind_reason",
            "v3 IND consumer must decode and handle ind_reason",
        )
        elem = extract_function_body(dp_pre, "eagle_rro_elem_addr")
        self.assertRegex(
            elem,
            r"eagle_rro_addr_elem",
            "v3 IND consumer must resolve addr_elem entries by seq_id",
        )
        self.assertRegex(
            elem,
            r"eagle_session_tbl",
            "v3 IND consumer must use the particular session table",
        )
        dp_src = _strip_comments(_read(EAGLE_DP_C))
        self.assertRegex(
            dp_src,
            r"seq_id\s*==\s*MT7996_RRO_MAX_SESSION",
            "v3 IND consumer must recognise session ID 1024",
        )
        self.assertRegex(
            body,
            r"eagle_rro_elem_addr\s*\(",
            "v3 IND consumer must look up the RRO element address",
        )
        self.assertRegex(
            body,
            r"\b1535\b",
            "v3 IND consumer must wrap the ring at index 1535",
        )
        self.assertRegex(
            body,
            r"eagle_ind_cmd_pcie_base\s*\+\s*8",
            "v3 IND consumer must publish CPU index at ind_cmd_pcie_base + 8",
        )
        self.assertRegex(
            body,
            r"&\s*0x7\b|%\s*8\b",
            "v3 IND consumer must advance the 3-bit generation modulo 8",
        )

        dispatch = extract_function_body(dp_pre, "eagle_rxdmad_handle")
        self.assertIn(
            "eagle_ind_cmd_v3_handle",
            dispatch,
            "MT7996_EAGLE must dispatch eagle_rxdmad_handle to the 8B v3 consumer",
        )

        # MT7992 RRO v3.1 16-byte consumer stays intact.
        out = []
        for d in defs:
            name = d[2:].split("=", 1)[0]
            if name in ("MT7996_EAGLE", "EAGLE"):
                continue
            if name == "MT7996":
                out.append("-DMT7992")
                continue
            out.append(d)
        dp_7992 = _preprocess(EAGLE_DP_C, out)
        body_7992 = extract_function_body(dp_7992, "eagle_rxdmad_handle")
        self.assertRegex(
            body_7992,
            r"eagle_ind_cmd_desc_base\s*\+\s*16\s*\*",
            "MT7992 16-byte RXDMAD_C consumer must keep 16-byte stride",
        )
        self.assertRegex(
            body_7992,
            r">>\s*28",
            "MT7992 16-byte consumer must keep the 4-bit generation in data3",
        )
        self.assertNotIn(
            "eagle_ind_cmd_v3_handle",
            body_7992,
            "MT7992 must not use the MT7996 8-byte v3 consumer",
        )

    def test_22_gate4_msdu_page_ring_refill_three_rings(self):
        """MT7996 has three MSDU page rings (5/6/7). Refill consumes the
        hardware dma_idx at ring_base + 0xc, allocates a page from the
        DRAM/BSS page pool, writes the 16-byte page descriptor and
        publishes the CPU index at eagle_msdu_pg_pcie_base_arr[i] + 8."""
        defs = _build_defines()
        dp_pre = _preprocess(EAGLE_DP_C, defs)
        c_pre = _preprocess(EAGLE_C, defs)

        fill = extract_function_body(dp_pre, "eagle_msdu_pg_ring_fill_one")
        self.assertRegex(
            fill,
            r"eagle_msdu_pg_desc_base_arr\s*\[\s*idx\s*\]",
            "page ring fill must use the per-ring descriptor base",
        )
        self.assertRegex(
            fill,
            r"16\s*\*|<<\s*4",
            "page ring descriptor stride must be 16 bytes",
        )
        self.assertRegex(
            fill,
            r"eagle_msdu_pg_page_alloc\s*\(",
            "page ring refill must allocate page ids from the page pool",
        )
        self.assertRegex(
            fill,
            r"eagle_dram_ba_node_addr",
            "page descriptor address must come from the DRAM BA node pool",
        )
        self.assertRegex(
            fill,
            r"<<\s*7|<<\s*7u?\b",
            "page descriptor address must use 128-byte page stride",
        )
        self.assertRegex(
            fill,
            r"0x00800100|0x800100",
            "page descriptor control must be 0x00800100",
        )
        self.assertRegex(
            fill,
            r"<<\s*28",
            "page descriptor must carry the 4-bit generation at +12[31:28]",
        )
        self.assertRegex(
            fill,
            r"eagle_msdu_pg_pcie_base_arr\s*\[\s*idx\s*\]\s*\+\s*8",
            "page ring refill must publish CPU index at per-ring base + 8",
        )

        handler = extract_function_body(
            dp_pre, "eagle_handle_rro_msdu_pg_ring"
        )
        self.assertRegex(
            handler,
            r"idx\s*<\s*3|idx\s*<\s*ARRAY_SIZE",
            "MSDU page ring handler must poll all three rings",
        )
        self.assertRegex(
            handler,
            r"eagle_msdu_pg_pcie_base_arr\s*\[\s*idx\s*\]\s*\+\s*(?:0xc|12)",
            "MSDU page ring handler must read hardware dma_idx at base + 0xc",
        )
        self.assertRegex(
            handler,
            r"eagle_msdu_pg_ring_fill_one\s*\(",
            "MSDU page ring handler must call the per-ring refill",
        )
        self.assertNotIn(
            "sram_buf_alloc",
            fill + handler,
            "MSDU page ring runtime state must stay in DRAM/BSS",
        )

        pool = extract_function_body(c_pre, "eagle_msdu_pg_pool_init")
        self.assertRegex(
            pool,
            r"eagle_msdu_pg_page_map",
            "pool init must reset the page free bitmap",
        )
        self.assertRegex(
            pool,
            r"eagle_msdu_pg_ring_next",
            "pool init must reset the MSDU page ring cursors",
        )

        pg_init = extract_function_body(c_pre, "eagle_msdu_pg_ring_init")
        self.assertRegex(
            pg_init,
            r"eagle_msdu_pg_page_alloc\s*\(",
            "MSDU page ring init must allocate page ids via the page pool",
        )
        self.assertRegex(
            pg_init,
            r"eagle_msdu_pg_ring_next\s*\[\s*idx\s*\]\s*=\s*0",
            "MSDU page ring init must reset the CPU cursor",
        )
        self.assertRegex(
            pg_init,
            r"eagle_msdu_pg_ring_gen\s*\[\s*idx\s*\]\s*=\s*0",
            "MSDU page ring init must reset the generation",
        )
        self.assertRegex(
            pg_init,
            r"eagle_msdu_pg_ring_kick\s*\[\s*idx\s*\]\s*=\s*0",
            "MSDU page ring init must reset the publish counter",
        )

        loop = extract_function_body(dp_pre, "eagle_rx_refill_loop")
        self.assertIn(
            "eagle_handle_rro_msdu_pg_ring",
            loop,
            "core 4 refill loop must run the MSDU page ring refill",
        )

        wifi_h = _strip_comments(_read(WIFI_H))
        self.assertRegex(
            wifi_h,
            r"#define\s+EAGLE_MSDU_PG_PAGE_COUNT\s+0x2000|"
            r"#define\s+EAGLE_MSDU_PG_PAGE_COUNT\s+8192",
            "page pool must cover the 8192-page DRAM BA node pool",
        )

    def test_23_gate4_session_delete_del_sta_and_reinit_reset(self):
        """MT7996 particular session is 1024; DEL_STA carries band_idx in
        msg[0] and must clear (not set) ICV state; re-init resets all
        RX/txdone/MSDU PG cursors."""
        defs = _build_defines()
        c_pre = _preprocess(EAGLE_C, defs)
        wifi_h = _strip_comments(_read(WIFI_H))

        self.assertRegex(
            wifi_h,
            r"#define\s+MT7996_RRO_MAX_SESSION\s+1024",
            "MT7996_RRO_MAX_SESSION must be 1024",
        )
        self.assertRegex(
            wifi_h,
            r"#define\s+EAGLE_RRO_PARTICULAR_SESSION",
            "particular session id must be selected per WiFi family",
        )

        eagle_c_src = _strip_comments(_read(EAGLE_C))
        inode_src = extract_function_body(eagle_c_src, "eagle_inode_txrx_reg")
        inode = extract_function_body(c_pre, "eagle_inode_txrx_reg")
        self.assertRegex(
            inode_src,
            r"EAGLE_RRO_PARTICULAR_SESSION|MT7996_RRO_MAX_SESSION",
            "session delete case 3 must use the family particular session id",
        )
        self.assertNotRegex(
            inode_src,
            r"arg\s*==\s*1\s*\)\s*\?",
            "MT7996 session delete must not test particular session == 1",
        )
        self.assertRegex(
            inode,
            r"arg\s*>\s*1024",
            "MT7996 session delete must reject session IDs above 1024",
        )

        delsta = extract_function_body(c_pre, "eagle_mail_set_del_sta")
        self.assertNotRegex(
            delsta,
            r"msg\s*\[\s*0\s*\]\s*&\s*0x[fF]",
            "MT7996 DEL_STA must not use band_idx as ICV action 0 (set bit)",
        )
        self.assertRegex(
            delsta,
            r"eagle_icv_err_mbox_handle\s*\(\s*1\s*,",
            "MT7996 DEL_STA must take stock action 1 (clear ICV bit)",
        )

        rx_init = extract_function_body(c_pre, "eagle_rx_ring_init")
        self.assertRegex(
            rx_init,
            r"eagle_rx_ring_ridx\s*\[\s*band\s*\]\s*=\s*0",
            "rx ring re-init must reset eagle_rx_ring_ridx[band]",
        )
        self.assertRegex(
            rx_init,
            r"eagle_rx_ring_kick\s*\[\s*band\s*\]\s*=\s*0",
            "rx ring re-init must reset eagle_rx_ring_kick[band]",
        )
        txdone = extract_function_body(c_pre, "eagle_txdone_ring_fill")
        self.assertRegex(
            txdone,
            r"eagle_txdone_kick\s*=\s*0",
            "txdone ring re-init must reset eagle_txdone_kick",
        )
        ind_init = extract_function_body(c_pre, "eagle_ind_cmd_ring_init")
        self.assertRegex(
            ind_init,
            r"eagle_rxdmad_kick\s*=\s*0",
            "ind cmd ring re-init must reset eagle_rxdmad_kick",
        )

    def test_24_gate5_msdu_pg_pool_mutex_and_ordering(self):
        """eagle_msdu_pg_page_alloc (hart4/hart0) and eagle_msdu_pg_page_free
        (hart1) must be serialized by a dedicated HW mutex on RV32IMC, and
        eagle_msdu_pg_ring_fill_one must only increment gen after alloc
        succeeds and write desc+8/+12 before handing ownership via desc+4."""
        defs = _build_defines()
        c_pre = _preprocess(EAGLE_C, defs)
        dp_pre = _preprocess(EAGLE_DP_C, defs)

        alloc = extract_function_body(c_pre, "eagle_msdu_pg_page_alloc")
        free = extract_function_body(c_pre, "eagle_msdu_pg_page_free")
        for name, body in (("alloc", alloc), ("free", free)):
            self.assertRegex(
                body,
                r"hw_mutex_take\s*\(\s*19\s*\)|eagle_msdu_pg_lock\s*\(",
                f"eagle_msdu_pg_page_{name} must acquire dedicated HW mutex 19",
            )
            self.assertRegex(
                body,
                r"hw_mutex_give\s*\(\s*19\s*\)|eagle_msdu_pg_unlock\s*\(",
                f"eagle_msdu_pg_page_{name} must release dedicated HW mutex 19",
            )

        fill = extract_function_body(dp_pre, "eagle_msdu_pg_ring_fill_one")
        alloc_pos = fill.find("eagle_msdu_pg_page_alloc")
        gen_pos = fill.find("eagle_msdu_pg_ring_gen")
        self.assertGreater(alloc_pos, 0, "fill_one must call page_alloc")
        self.assertGreater(
            gen_pos,
            alloc_pos,
            "fill_one must not increment ring generation before page_alloc succeeds",
        )
        w12_pos = fill.find("desc + 12")
        w4_pos = fill.find("desc + 4")
        self.assertGreater(w12_pos, 0, "fill_one must write desc + 12")
        self.assertGreater(
            w4_pos,
            w12_pos,
            "fill_one must write desc + 12 before handing ownership via desc + 4",
        )

    def test_25_gate5_ind_cmd_v3_guards_and_cadence(self):
        """eagle_ind_cmd_v3_handle must guard page_addr == 0 and null
        eagle_ind_cmd_pcie_base before kicking +8."""
        defs = _build_defines()
        dp_pre = _preprocess(EAGLE_DP_C, defs)
        ind = extract_function_body(dp_pre, "eagle_ind_cmd_v3_handle")
        self.assertRegex(
            ind,
            r"if\s*\(\s*page_addr\s*==\s*0\s*\)",
            "ind_cmd_v3_handle must guard against null page_addr",
        )
        self.assertRegex(
            ind,
            r"eagle_ind_cmd_pcie_base\s*!=\s*0",
            "ind_cmd_v3_handle must check eagle_ind_cmd_pcie_base != 0 before kick",
        )

    def test_26_gate5_ring15_stock08_parity_and_rro_state_guard(self):
        """Stock 0.8 (0x8400c016) ring==15 only writes rings 5, 6, 7, 8, 10
        (not rx0+8/rx1+8 which were already published on ring 0/2), and
        hart4 must gate eagle_handle_rro_msdu_pg_ring() on eagle_rro_state == 3."""
        defs = _build_defines()
        c_pre = _preprocess(EAGLE_C, defs)
        dp_pre = _preprocess(EAGLE_DP_C, defs)

        set_pcie = extract_function_body(c_pre, "npu_set_pcie_base_eagle")
        all_pos = set_pcie.find("ring == 15")
        if all_pos < 0:
            all_pos = set_pcie.find("EAGLE_RING_ALL")
        self.assertGreater(all_pos, 0, "missing EAGLE_RING_ALL branch")
        all_block = set_pcie[all_pos : set_pcie.find("return 1;", all_pos) + 9]
        self.assertNotIn(
            "rx0 + 8",
            all_block,
            "MT7996_EAGLE ring==15 must not re-write rx0+8 (matches stock 0.8 0x8400c016)",
        )
        self.assertNotIn(
            "rx1 + 8",
            all_block,
            "MT7996_EAGLE ring==15 must not re-write rx1+8 (matches stock 0.8 0x8400c016)",
        )
        for expected in (
            "eagle_msdu_pg_pcie_base_arr[0] + 8",
            "eagle_msdu_pg_pcie_base_arr[1] + 8",
            "eagle_msdu_pg_pcie_base_arr[2] + 8",
            "ind + 8",
            "txdone + 8",
        ):
            self.assertIn(expected, all_block, f"ring==15 missing {expected}")

        refill = extract_function_body(dp_pre, "eagle_rx_refill_loop")
        self.assertRegex(
            refill,
            r"eagle_rro_state\s*==\s*3[^;]*eagle_handle_rro_msdu_pg_ring",
            "eagle_rx_refill_loop must gate eagle_handle_rro_msdu_pg_ring on eagle_rro_state == 3",
        )


if __name__ == "__main__":
    unittest.main()
