#!/usr/bin/env python3
"""Unit tests for Wave 4 CI Gate Fortress (transitive hot_div-rem, strict policy, build fail-loud)."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
if str(ROOT_DIR) not in sys.path:
    sys.path.insert(0, str(ROOT_DIR))

from ci import check_npu_gates as gates


class TestTransitiveHotDivRemGate(unittest.TestCase):
    def test_clean_callgraph_ignores_cold_divrem(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 00000097      auipc   ra, 0x0
84000104: 020080e7      jalr    32(ra) <helper_leaf_ok>
84000108: 00008067      ret

84000120 <helper_leaf_ok>:
84000120: 00150513      addi    a0, a0, 1
84000124: 00008067      ret

84000200 <cold_control_path_only>:
84000200: 02b55533      divu    a0, a0, a1
84000204: 00008067      ret
"""
        violations, visited = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart1_erxd"]
        )
        self.assertEqual(violations, [])
        self.assertIn("helper_leaf_ok", visited)
        self.assertNotIn("cold_control_path_only", visited)

    def test_detects_two_hop_hw_divu(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart2_etxf_disjoint::<npu_firmware::DynHartHal>>:
84000100: 020000ef      jal     ra, 0x84000120 <mid_helper>
84000104: 00008067      ret

84000120 <mid_helper>:
84000120: 020000ef      jal     ra, 0x84000140 <deep_div_bug>
84000124: 00008067      ret

84000140 <deep_div_bug>:
84000140: 02b55533      divu    a0, a0, a1
84000144: 00008067      ret
"""
        violations, _ = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart2_etxf"]
        )
        self.assertEqual(len(violations), 1)
        self.assertEqual(violations[0]["op"], "divu")
        self.assertEqual(violations[0]["path"][-1], "deep_div_bug")

    def test_detects_soft_div_with_mutual_recursion_cycle(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart4_erfl_disjoint::<npu_firmware::DynHartHal>>:
84000100: 020000ef      jal     ra, 0x84000120 <cycle_a>
84000104: 00008067      ret

84000120 <cycle_a>:
84000120: 020000ef      jal     ra, 0x84000140 <cycle_b>
84000124: 00008067      ret

84000140 <cycle_b>:
84000140: fe1ff0ef      jal     ra, 0x84000120 <cycle_a>
84000144: 020000ef      jal     ra, 0x84000160 <__udivsi3>
84000148: 00008067      ret
"""
        violations, _ = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart4_erfl"]
        )
        self.assertGreaterEqual(len(violations), 1)
        self.assertTrue(any("__udivsi3" in str(v["op"]) for v in violations))

    def test_detects_tail_jump_rem(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart3_ec3l_disjoint::<npu_firmware::DynHartHal>>:
84000100: 0200006f      j       0x84000120 <tail_rem_helper>

84000120 <tail_rem_helper>:
84000120: 02b56533      rem     a0, a0, a1
84000124: 00008067      ret
"""
        violations, _ = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart3_ec3l"]
        )
        self.assertEqual(len(violations), 1)
        self.assertEqual(violations[0]["op"], "rem")

    def test_detects_unresolved_indirect_jump_and_allows_outlined_thunk(self) -> None:
        disasm_bad = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 000e00e7      jalr    t3
84000104: 00008067      ret
"""
        violations, _ = gates.audit_transitive_hot_divrem(
            disasm_bad, ["poll_hart1_erxd"]
        )
        self.assertEqual(len(violations), 1)
        self.assertIn("unresolved_indirect(jalr)", str(violations[0]["op"]))

        disasm_outlined = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 020002ef      jal     t0, 0x84000120 <OUTLINED_FUNCTION_0>
84000104: 00008067      ret

84000120 <OUTLINED_FUNCTION_0>:
84000120: 00150513      addi    a0, a0, 1
84000124: 00028067      jr      t0
"""
        violations_ok, visited_ok = gates.audit_transitive_hot_divrem(
            disasm_outlined, ["poll_hart1_erxd"]
        )
        self.assertEqual(violations_ok, [])
        self.assertIn("OUTLINED_FUNCTION_0", visited_ok)

    def test_compressed_jumps_offsets_divmod_and_root_boundary(self) -> None:
        disasm = """
84000080 <foo_poll_hart1_erxd_helper>:
84000080: 02b55533      divu    a0, a0, a1
84000084: 00008067      ret

84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 2009          c.jal   0x84000120 <cj_mid+0x10>
84000104: 8082          c.jr    ra

84000120 <cj_mid>:
84000120: a009          c.j     0x84000140 <tail_divmod-0x8>

84000140 <tail_divmod>:
84000140: 020000ef      jal     ra, 0x84000160 <__udivmoddi4>
84000144: 020000ef      jal     ra, 0x84000180 <__divti3>
84000148: 00008067      jr      ra
"""
        violations, visited = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart1_erxd"]
        )
        self.assertNotIn("foo_poll_hart1_erxd_helper", visited)
        ops = [str(v["op"]) for v in violations]
        self.assertTrue(any("__udivmoddi4" in o for o in ops))
        self.assertTrue(any("__divti3" in o for o in ops))

    def test_extract_target_symbol_multi_angles_and_negative_offset(self) -> None:
        self.assertEqual(
            gates.extract_target_symbol("jalr 0(a0) <foo> <bar+0x18>"),
            "bar",
        )
        self.assertEqual(
            gates.extract_target_symbol("j 0x84000140 <sym_neg-0x8>"),
            "sym_neg",
        )
        self.assertEqual(
            gates.extract_target_symbol(
                "jal ra, 0x84000200 <<npu::A as B>::f::<C>+0x10>"
            ),
            "<npu::A as B>::f::<C>",
        )
        self.assertEqual(
            gates.extract_target_symbol(
                "jal ra, 0x84000300 <core::ops::FnOnce<(u32,)> -> u32+0x4>"
            ),
            "core::ops::FnOnce<(u32,)> -> u32",
        )
        disasm_unres_jal = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 020000ef      jal     ra, 0x84000999
84000104: 00008067      ret
"""
        v_jal, _ = gates.audit_transitive_hot_divrem(
            disasm_unres_jal, ["poll_hart1_erxd"]
        )
        self.assertEqual(len(v_jal), 1)
        self.assertIn("unresolved_call(jal)", str(v_jal[0]["op"]))

    def test_missing_root_and_nputx0_root_set(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 00008067      ret
84000120 <<npu_firmware::HotEagleWifiHooks>::poll_hart3_ec3l_disjoint::<npu_firmware::DynHartHal>>:
84000120: 00008067      ret
84000140 <<npu_firmware::HotEagleWifiHooks>::poll_hart4_erfl_disjoint::<npu_firmware::DynHartHal>>:
84000140: 00008067      ret
"""
        v0, vis0 = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart1_erxd", "poll_hart3_ec3l", "poll_hart4_erfl"]
        )
        self.assertEqual(v0, [])
        self.assertEqual(len(vis0), 3)
        self.assertFalse(
            any(gates.matches_hot_root(fn, "poll_hart2_etxf") for fn in vis0)
        )


class TestStrictWave3HotPolicy(unittest.TestCase):
    def test_strict_and_hard_hot_limits(self) -> None:
        hot_w3_over = [
            gates.HotFuncAudit(
                name="poll_hart2_etxf_disjoint",
                addr=0x84000100,
                size_bytes=1024,
                insns=200,
                stack_frame_bytes=208,
                sp_mem_ops=80,
            )
        ]
        # Default mode: 6400 B <= 8192 B and 208 B <= 256 B -> 0 hard failures, 2 Wave 3 warnings
        fails_def, warns_def = gates.evaluate_wave3_hot_targets(
            "nputx1", 6400, hot_w3_over, strict_wave3_hot=False
        )
        self.assertEqual(fails_def, [])
        self.assertEqual(len(warns_def), 2)

        # Strict Wave 3 mode: both warnings become hard failures
        fails_strict, warns_strict = gates.evaluate_wave3_hot_targets(
            "nputx1", 6400, hot_w3_over, strict_wave3_hot=True
        )
        self.assertEqual(warns_strict, [])
        self.assertEqual(len(fails_strict), 2)
        self.assertTrue(any("6144" in msg for msg in fails_strict))
        self.assertTrue(any("128 B" in msg for msg in fails_strict))

        # Hard limits (>8192 B .text.hot and >256 B frame) fail even when strict=False
        hot_hard_over = [
            gates.HotFuncAudit(
                name="poll_hart2_etxf_disjoint",
                addr=0x84000100,
                size_bytes=1024,
                insns=200,
                stack_frame_bytes=272,
                sp_mem_ops=96,
            )
        ]
        fails_hard, _ = gates.evaluate_wave3_hot_targets(
            "nputx1", 8200, hot_hard_over, strict_wave3_hot=False
        )
        self.assertGreaterEqual(len(fails_hard), 2)
        self.assertTrue(any("8192" in msg for msg in fails_hard))
        self.assertTrue(any("256" in msg for msg in fails_hard))

        # Clean Wave 3 targets pass both modes
        hot_ok = [
            gates.HotFuncAudit(
                name="poll_hart2_etxf_disjoint",
                addr=0x84000100,
                size_bytes=512,
                insns=120,
                stack_frame_bytes=112,
                sp_mem_ops=24,
            )
        ]
        self.assertEqual(
            gates.evaluate_wave3_hot_targets("nputx1", 4096, hot_ok, strict_wave3_hot=True),
            ([], []),
        )


class TestWave5TransitiveHotFramesAndStrictCg(unittest.TestCase):
    def test_transitive_hot_callees_flagged_in_wave5_strict(self) -> None:
        syms = """
84000100 g     F .text.hot 00000040 <npu_firmware::HotEagleWifiHooks>::poll_hart3_ec3l_disjoint::<npu_firmware::DynHartHal>
84000800 g     F .text.hart3 00000348 <npu_firmware::HotEagleWifiHooks>::ec3l_poll_txdone_body::<npu_firmware::DynHartHal>
84002400 g     F .text 000003ca <npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>
84003000 g     F .text 00000100 cold_unreachable_fn
"""
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart3_ec3l_disjoint::<npu_firmware::DynHartHal>>:
84000100: 1141          c.addi  sp, -16
84000102: 000000ef      jal     ra, 0x84000800 <<npu_firmware::HotEagleWifiHooks>::ec3l_poll_txdone_body::<npu_firmware::DynHartHal>>
84000106: 00008067      ret

84000800 <<npu_firmware::HotEagleWifiHooks>::ec3l_poll_txdone_body::<npu_firmware::DynHartHal>>:
84000800: f5010113      addi    sp, sp, -176
84000804: 000000ef      jal     ra, 0x84002400 <<npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>>
84000808: 00008067      ret

84002400 <<npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>>:
84002400: f4010113      addi    sp, sp, -192
84002404: 00008067      ret

84003000 <cold_unreachable_fn>:
84003000: c0010113      addi    sp, sp, -1024
84003004: 00008067      ret
"""
        violations, visited = gates.audit_transitive_hot_divrem(disasm, ["poll_hart3_ec3l"])
        self.assertEqual(violations, [])
        hot_funcs = gates.audit_hot_path_frames(disasm, syms, 0x84000100, 0x84000200, cg_visited=visited)
        by_name = {hf.name: hf for hf in hot_funcs}
        self.assertIn("<npu_firmware::HotEagleWifiHooks>::ec3l_poll_txdone_body::<npu_firmware::DynHartHal>", by_name)
        self.assertIn("<npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>", by_name)
        self.assertNotIn("cold_unreachable_fn", by_name)
        self.assertEqual(by_name["<npu_firmware::HotEagleWifiHooks>::ec3l_poll_txdone_body::<npu_firmware::DynHartHal>"].stack_frame_bytes, 176)
        self.assertEqual(by_name["<npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>"].stack_frame_bytes, 192)
        self.assertFalse(by_name["<npu_eagle_wifi::hart3_ec3l::Ec3lState>::drain_out_queues::<npu_firmware::DynHartHal>"].in_text_hot)

        # Non-strict Wave 5 CG emits warnings, 0 failures
        f_warn, w_warn, tot_b, out_b, max_cg = gates.evaluate_wave5_transitive_hot_targets(
            "nputx1", hot_funcs, visited, strict_wave5_cg=False
        )
        self.assertEqual(f_warn, [])
        self.assertEqual(len(w_warn), 2)
        self.assertEqual(max_cg, 192)
        self.assertEqual(tot_b, 0x40 + 0x348 + 0x3CA)
        self.assertEqual(out_b, 0x348 + 0x3CA)

        # Strict Wave 5 CG promotes both >128B callees to hard failures
        f_strict, w_strict, _, _, _ = gates.evaluate_wave5_transitive_hot_targets(
            "nputx1", hot_funcs, visited, strict_wave5_cg=True
        )
        self.assertEqual(w_strict, [])
        self.assertEqual(len(f_strict), 2)
        self.assertTrue(any("176 B" in m for m in f_strict))
        self.assertTrue(any("192 B" in m for m in f_strict))

    def test_transitive_size_overflow_fails_in_wave5_strict(self) -> None:
        hot_funcs = [
            gates.HotFuncAudit("poll_hart1_erxd", 0x84000100, 1024, 200, 48, 12, in_text_hot=True),
            gates.HotFuncAudit("callee_big", 0x84001000, 6000, 900, 96, 16, in_text_hot=False),
        ]
        visited = {"poll_hart1_erxd", "callee_big"}
        f_strict, w_strict, tot_b, out_b, max_cg = gates.evaluate_wave5_transitive_hot_targets(
            "nputx1", hot_funcs, visited, strict_wave5_cg=True
        )
        self.assertEqual(w_strict, [])
        self.assertEqual(len(f_strict), 1)
        self.assertIn("7024 B", f_strict[0])
        self.assertEqual(tot_b, 7024)
        self.assertEqual(out_b, 6000)
        self.assertEqual(max_cg, 96)


class TestWave5GlobalStackFrameAndDynSp(unittest.TestCase):
    def test_accumulates_multi_prologue_and_catches_add_sp_outside_start(self) -> None:
        disasm = """
84000000 <_start>:
84000044 <.Lpcrel_hi1>:
8400004c: 00610133      add     sp, sp, t1

84000200 <split_prologue_fn>:
84000200: c0010113      addi    sp, sp, -1024
84000204 <.Lpcrel_hi2>:
84000208: bf010113      addi    sp, sp, -1040
8400020c: 00008067      ret

84000300 <bad_dyn_add_fn>:
84000300: 00510133      add     sp, sp, t0
84000304: 912a          c.add   sp, a0
84000306: 00058113      mv      sp, a1
8400030a: 00008067      ret

84000400 <op_enter>:
84000400: 00058113      mv      sp, a1
84000404: 00008067      ret
"""
        max_f, max_fn, max_addr, dyn_hits = gates.audit_global_stack_frames(disasm)
        self.assertEqual(max_f, 2064)
        self.assertEqual(max_fn, "split_prologue_fn")
        self.assertEqual(max_addr, "84000200")
        # _start's add sp, sp, t1 and op_enter's mv sp, a1 are allowlisted;
        # bad_dyn_add_fn's add, c.add, and mv sp are all caught
        self.assertEqual(len(dyn_hits), 3)
        self.assertTrue(all("bad_dyn_add_fn" in h for h in dyn_hits))

    def test_hidden_symbol_prefix_counted_in_transitive_cg_size(self) -> None:
        syms = """
84000100 g     F .text.hot      00000040 poll_hart3_ec3l_disjoint
8400accc l     F .text          00000068 .hidden memset
"""
        disasm = """
84000100 <poll_hart3_ec3l_disjoint>:
84000100: 000000ef      jal     ra, 8400accc <memset>
84000104: 00008067      ret

8400accc <memset>:
8400accc: 00008067      ret
"""
        cg = {"poll_hart3_ec3l_disjoint", "memset"}
        hot_funcs = gates.audit_hot_path_frames(disasm, syms, 0x84000100, 0x84000200, cg_visited=cg)
        f, w, cg_total, cg_out, _ = gates.evaluate_wave5_transitive_hot_targets(
            "nputx1", hot_funcs, cg, strict_wave5_cg=True
        )
        self.assertEqual(f, [])
        self.assertEqual(w, [])
        self.assertEqual(cg_total, 0x40 + 0x68)
        self.assertEqual(cg_out, 0x68)


class TestWave5ElfFreshnessAndFirmwareTcb(unittest.TestCase):
    def test_elf_freshness_detects_stale_rs_and_link_ld(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            crates = root / "crates" / "npu-firmware"
            src = crates / "src"
            src.mkdir(parents=True)
            rs_file = src / "main.rs"
            ld_file = crates / "link.ld"
            elf = root / "npu-firmware.elf"

            rs_file.write_text("// src", encoding="utf-8")
            ld_file.write_text("/* ld */", encoding="utf-8")
            elf.write_bytes(b"ELF")

            # Set explicit mtimes: ELF newer than both -> pass
            os.utime(rs_file, (1000, 1000))
            os.utime(ld_file, (1000, 1000))
            os.utime(elf, (2000, 2000))
            self.assertEqual(gates.check_elf_freshness(elf, root / "crates"), [])

            # Touch main.rs newer than ELF -> fail
            os.utime(rs_file, (3000, 3000))
            stale_rs = gates.check_elf_freshness(elf, root / "crates")
            self.assertEqual(len(stale_rs), 1)
            self.assertIn("main.rs", stale_rs[0])

            # Reset main.rs, touch link.ld newer than ELF -> fail
            os.utime(rs_file, (1000, 1000))
            os.utime(ld_file, (3000, 3000))
            stale_ld = gates.check_elf_freshness(elf, root / "crates")
            self.assertEqual(len(stale_ld), 1)
            self.assertIn("link.ld", stale_ld[0])

    def test_firmware_tcb_thresholds(self) -> None:
        self.assertEqual(gates.evaluate_firmware_tcb(65, 332), [])
        self.assertEqual(gates.evaluate_firmware_tcb(70, 360), [])
        f_unsafe = gates.evaluate_firmware_tcb(71, 332)
        self.assertEqual(len(f_unsafe), 1)
        self.assertIn("unsafe", f_unsafe[0])
        f_asm = gates.evaluate_firmware_tcb(65, 361)
        self.assertEqual(len(f_asm), 1)
        self.assertIn("LOC", f_asm[0])


class TestBuildDualModeFailLoud(unittest.TestCase):
    def test_sync_openwrt_missing_dir_fails_loud(self) -> None:
        script = os.path.join(str(ROOT_DIR), "scripts", "build_dual_mode.sh")
        with tempfile.TemporaryDirectory() as td:
            missing_dir = os.path.join(td, "nonexistent-openwrt-pkg")
            env = dict(os.environ)
            env["SYNC_OPENWRT"] = "1"
            env["OPENWRT_PKG_DIR"] = missing_dir
            env["DIST_DIR"] = os.path.join(td, "dist-out")
            proc = subprocess.run(
                ["bash", script],
                cwd=str(ROOT_DIR),
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("ERROR:", proc.stderr)
            self.assertIn(missing_dir, proc.stderr)

    def test_sync_openwrt_disabled_ignores_missing_dir_without_polluting_dist(self) -> None:
        script = os.path.join(str(ROOT_DIR), "scripts", "build_dual_mode.sh")
        real_elf = ROOT_DIR / "dist" / "nputx1" / "npu-firmware.elf"
        before_mtime = real_elf.stat().st_mtime if real_elf.exists() else None
        with tempfile.TemporaryDirectory() as td:
            missing_dir = os.path.join(td, "nonexistent-openwrt-pkg")
            tmp_dist = os.path.join(td, "dist-isolated")
            env = dict(os.environ)
            env["SYNC_OPENWRT"] = "0"
            env["OPENWRT_PKG_DIR"] = missing_dir
            env["DIST_DIR"] = tmp_dist
            proc = subprocess.run(
                ["bash", script],
                cwd=str(ROOT_DIR),
                env=env,
                capture_output=True,
                text=True,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertNotIn("ERROR:", proc.stderr)
            self.assertTrue((Path(tmp_dist) / "nputx1" / "npu-firmware.elf").is_file())
            self.assertTrue((Path(tmp_dist) / "nputx0" / "npu-firmware.elf").is_file())
            if before_mtime is not None:
                self.assertEqual(
                    real_elf.stat().st_mtime,
                    before_mtime,
                    "Unit test must NOT overwrite or pollute workspace dist/",
                )


class TestWave6DpArenaAndStackAudit(unittest.TestCase):
    def test_dp_arena_headroom_hard_gate(self) -> None:
        self.assertEqual(gates.DP_ARENA_BASE, 0x84040000)
        self.assertEqual(gates.DP_ARENA_MIN_HEADROOM_BYTES, 16384)

        # Exactly 16,384 B headroom passes
        f_ok, w_ok = gates.evaluate_dp_arena_headroom(
            "nputx1", gates.DP_ARENA_BASE - 16384, allow_low_headroom=False
        )
        self.assertEqual(f_ok, [])
        self.assertEqual(w_ok, [])

        # 16,383 B headroom fails hard by default
        f_low, w_low = gates.evaluate_dp_arena_headroom(
            "nputx1", gates.DP_ARENA_BASE - 16383, allow_low_headroom=False
        )
        self.assertEqual(len(f_low), 1)
        self.assertIn("16384", f_low[0])
        self.assertEqual(w_low, [])

        # Current pre-Agent-5 nputx1 headroom (2,736 B) fails hard by default, warns when allowed
        f_pre, _ = gates.evaluate_dp_arena_headroom(
            "nputx1", 0x8403F550, allow_low_headroom=False
        )
        self.assertEqual(len(f_pre), 1)
        self.assertIn("2736", f_pre[0])

        f_allow, w_allow = gates.evaluate_dp_arena_headroom(
            "nputx1", 0x8403F550, allow_low_headroom=True
        )
        self.assertEqual(f_allow, [])
        self.assertEqual(len(w_allow), 1)

    def test_dyn_sp_catches_lw_csrrw_addi_other_andi_and_allowlists_boot_sandbox(self) -> None:
        disasm = """
84000000 <_start>:
84000044: 00022117      auipc   sp, 0x22
84000048: 85c10113      addi    sp, sp, -0x7a4
8400004c: 00610133      add     sp, sp, t1
84000108: ff010113      addi    sp, sp, -0x10
84000110: 00008067      ret

84000748 <op_enter>:
840007d4: 00058113      mv      sp, a1
8400083c: 0002a103      lw      sp, 0x0(t0)
84000840: 00008067      ret

84000844 <op_abort_leave>:
840008a4: 0002a103      lw      sp, 0x0(t0)
840008a8: 00008067      ret

840008ac <op_trap_vector>:
840008ac: 34011173      csrrw   sp, mscratch, sp
840008b0: f8010113      addi    sp, sp, -0x80
840009f8: 00812103      lw      sp, 0x8(sp)
840009fc: 30200073      mret

84001000 <bad_sp_mutations>:
84001000: 0002a103      lw      sp, 0x0(t0)
84001004: 34011173      csrrw   sp, mscratch, sp
84001008: ff028113      addi    sp, t0, -16
8400100c: ff017113      andi    sp, sp, -16
84001010: 00008067      ret
"""
        max_f, max_fn, _, dyn_hits = gates.audit_global_stack_frames(disasm)
        # _start must NOT count auipc sp + addi sp, sp, -0x7a4 (1956 B); only op_trap_vector 128 B
        self.assertEqual(max_f, 128)
        self.assertEqual(max_fn, "op_trap_vector")
        # All 4 illegal sp writes in bad_sp_mutations must be caught; 0 in allowlisted symbols
        self.assertEqual(len(dyn_hits), 4)
        self.assertTrue(all("bad_sp_mutations" in h for h in dyn_hits))

    def test_callgraph_worst_case_stack_depth(self) -> None:
        disasm = """
84000100 <rust_npu_main>:
84000100: fc010113      addi    sp, sp, -64
84000104: 000000ef      jal     ra, 0x84000200 <mid_stage>
84000108: 00008067      ret

84000200 <mid_stage>:
84000200: f0010113      addi    sp, sp, -256
84000204: 000000ef      jal     ra, 0x84000300 <leaf_stage>
84000208: 00008067      ret

84000300 <leaf_stage>:
84000300: e0010113      addi    sp, sp, -512
84000304: 000000ef      jal     ra, 0x84000200 <mid_stage>
84000308: 00008067      ret
"""
        worst_total, chain, cycles = gates.audit_callgraph_stack_depth(
            disasm, roots=["rust_npu_main"], trap_frame_bytes=128
        )
        # 64 + 256 + 512 + 128 trap frame = 960 B
        self.assertEqual(worst_total, 960)
        self.assertEqual(chain, ["rust_npu_main", "mid_stage", "leaf_stage"])
        self.assertGreaterEqual(len(cycles), 1)


class TestWave6GateHardening(unittest.TestCase):
    def test_transitive_hot_divrem_skips_local_labels(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 00150513      addi    a0, a0, 1
84000104 <.Lpcrel_hi99>:
84000104: 02b55533      divu    a0, a0, a1
84000108: 00008067      ret
"""
        violations, visited = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart1_erxd"]
        )
        self.assertEqual(len(violations), 1)
        self.assertEqual(violations[0]["op"], "divu")
        self.assertNotIn(".Lpcrel_hi99", visited)

    def test_sha256sums_and_openwrt_sync_verification(self) -> None:
        import hashlib

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            dist = root / "dist"
            owrt = root / "openwrt-pkg"
            for mode in ("nputx1", "nputx0"):
                d_mode = dist / mode
                o_mode = owrt / "files" / mode
                d_mode.mkdir(parents=True)
                o_mode.mkdir(parents=True)
                rv32_data = f"rv32-{mode}".encode()
                data_data = f"data-{mode}".encode()
                (d_mode / "en7581_MT7996_npu_rv32.bin").write_bytes(rv32_data)
                (d_mode / "en7581_MT7996_npu_data.bin").write_bytes(data_data)
                h_rv32 = hashlib.sha256(rv32_data).hexdigest()
                h_data = hashlib.sha256(data_data).hexdigest()
                sums = (
                    f"{h_rv32}  en7581_MT7996_npu_rv32.bin\n"
                    f"{h_data}  en7581_MT7996_npu_data.bin\n"
                )
                (d_mode / "SHA256SUMS").write_text(sums, encoding="utf-8")
                # Copy identical to openwrt dir
                (o_mode / "en7581_MT7996_npu_rv32.bin").write_bytes(rv32_data)
                (o_mode / "en7581_MT7996_npu_data.bin").write_bytes(data_data)
                (o_mode / "SHA256SUMS").write_text(sums, encoding="utf-8")

                self.assertEqual(
                    gates.verify_sha256sums_file(
                        d_mode,
                        {
                            "en7581_MT7996_npu_rv32.bin": h_rv32,
                            "en7581_MT7996_npu_data.bin": h_data,
                        },
                    ),
                    [],
                )

            self.assertEqual(gates.verify_openwrt_sync(dist, owrt), [])

            # Corrupt SHA256SUMS -> must fail
            (dist / "nputx1" / "SHA256SUMS").write_text(
                "0" * 64 + "  en7581_MT7996_npu_rv32.bin\n", encoding="utf-8"
            )
            bad_sums = gates.verify_sha256sums_file(
                dist / "nputx1",
                {
                    "en7581_MT7996_npu_rv32.bin": hashlib.sha256(b"rv32-nputx1").hexdigest(),
                    "en7581_MT7996_npu_data.bin": hashlib.sha256(b"data-nputx1").hexdigest(),
                },
            )
            self.assertGreaterEqual(len(bad_sums), 1)

            # Corrupt OpenWrt synced bin -> must fail
            (owrt / "files" / "nputx0" / "en7581_MT7996_npu_rv32.bin").write_bytes(b"stale")
            sync_errs = gates.verify_openwrt_sync(dist, owrt)
            self.assertGreaterEqual(len(sync_errs), 1)

    def test_elf_freshness_covers_root_configs_and_abi_codegen(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "crates").mkdir()
            (root / ".cargo").mkdir()
            (root / "scripts").mkdir()
            (root / "tools" / "abi-codegen" / "src").mkdir(parents=True)
            elf = root / "npu-firmware.elf"
            elf.write_bytes(b"ELF")

            watched = [
                root / "Cargo.toml",
                root / "Cargo.lock",
                root / ".cargo" / "config.toml",
                root / "scripts" / "build_dual_mode.sh",
                root / "tools" / "abi-codegen" / "src" / "main.rs",
            ]
            for f in watched:
                f.write_text("content", encoding="utf-8")
                os.utime(f, (1000, 1000))
            os.utime(elf, (2000, 2000))
            self.assertEqual(gates.check_elf_freshness(elf, root / "crates"), [])

            for f in watched:
                os.utime(f, (3000, 3000))
                errs = gates.check_elf_freshness(elf, root / "crates")
                self.assertEqual(len(errs), 1, f"Touching {f.name} must flag stale ELF")
                os.utime(f, (1000, 1000))

            # Host-only sim-test crates are never linked into RV32IMC ELF
            sim_rs = root / "crates" / "n1-sim-tests" / "src" / "lib.rs"
            sim_rs.parent.mkdir(parents=True)
            sim_rs.write_text("// sim test", encoding="utf-8")
            os.utime(sim_rs, (3000, 3000))
            self.assertEqual(gates.check_elf_freshness(elf, root / "crates"), [])

    def test_strip_rust_comments_raw_strings_and_nested_block_comments(self) -> None:
        src = '''
let s = r"foo\\"; unsafe { x(); }
let s2 = r#"raw "with" unsafe { }"#;
let s3 = br##"raw bytes unsafe { } "##;
/* outer /* nested unsafe { } */ still comment unsafe { } */
unsafe { y(); }
let q = '"'; unsafe { z(); }
'''
        stripped = gates.strip_rust_comments_and_strings(src)
        unsafe_hits = gates.UNSAFE_TOKEN_RE.findall(stripped)
        self.assertEqual(len(unsafe_hits), 3, f"Expected 3 real unsafe tokens, got {unsafe_hits} in:\n{stripped}")

    def test_hot_path_rejects_ebreak_and_unimp(self) -> None:
        disasm = """
84000100 <<npu_firmware::HotEagleWifiHooks>::poll_hart1_erxd_disjoint::<npu_firmware::DynHartHal>>:
84000100: 9002          c.ebreak
84000102: 000000ef      jal     ra, 0x84000200 <trap_callee>
84000106: 00008067      ret

84000200 <trap_callee>:
84000200: 0000          unimp
84000202: 00008067      ret
"""
        violations, visited = gates.audit_transitive_hot_divrem(
            disasm, ["poll_hart1_erxd"]
        )
        ops = [str(v["op"]) for v in violations]
        self.assertIn("poll_hart1_erxd_disjoint", " ".join(visited))
        self.assertTrue(any("ebreak" in o for o in ops), f"Expected ebreak violation, got {ops}")
        self.assertTrue(any("unimp" in o for o in ops), f"Expected unimp violation, got {ops}")

        # Trailing 2-byte zero alignment padding (0000 unimp) outside ELF function size is ignored
        pad_syms = "84000100 g     F .text.hot 00000004 poll_hart1_erxd_disjoint\n"
        pad_disasm = """
84000100 <poll_hart1_erxd_disjoint>:
84000100: 0001          nop
84000102: 8082          ret
84000104: 0000          unimp
"""
        pad_v, _ = gates.audit_transitive_hot_divrem(
            pad_disasm, ["poll_hart1_erxd"], syms_demangled=pad_syms
        )
        self.assertEqual(pad_v, [])

    def test_split_hw_and_soft_divrem_counts(self) -> None:
        disasm = """
84000100 <fn_a>:
84000100: 02b55533      divu    a0, a0, a1
84000104: 02b57533      remu    a0, a0, a1
84000108: 020000ef      jal     ra, 0x84000200 <__udivsi3>
8400010c: 00008067      ret
"""
        hw, soft = gates.count_hw_and_soft_divrem(disasm)
        self.assertEqual(len(hw), 2)
        self.assertEqual(len(soft), 1)

    def test_callgraph_self_recursion_and_cyclic_worst_simple_path(self) -> None:
        # Self-recursion must be reported in `cycles`
        self_rec = """
84000100 <self_rec>:
84000100: f0010113      addi    sp, sp, -256
84000104: ffdff0ef      jal     ra, 0x84000100 <self_rec>
84000108: 00008067      ret
"""
        depth_sr, _chain_sr, cycles_sr = gates.audit_callgraph_stack_depth(self_rec)
        self.assertEqual(depth_sr, 256 + gates.TRAP_FRAME_BYTES)
        self.assertTrue(
            any(c == ["self_rec", "self_rec"] for c in cycles_sr),
            f"Self-recursion must be reported in cycles, got {cycles_sr}",
        )

        # Cyclic graph: b_mid(+256) -> c_leaf(+112) -> a_head(+0) -> z_tail(+1008) = 1376 B (+128 trap)
        cyclic = """
84000100 <a_head>:
84000100: 000000ef      jal     ra, 0x84000200 <b_mid>
84000104: 000000ef      jal     ra, 0x84000400 <z_tail>
84000108: 00008067      ret

84000200 <b_mid>:
84000200: f0010113      addi    sp, sp, -256
84000204: 000000ef      jal     ra, 0x84000300 <c_leaf>
84000208: 00008067      ret

84000300 <c_leaf>:
84000300: f9010113      addi    sp, sp, -112
84000304: 000000ef      jal     ra, 0x84000100 <a_head>
84000308: 00008067      ret

84000400 <z_tail>:
84000400: c1010113      addi    sp, sp, -1008
84000404: 00008067      ret
"""
        depth_c, chain_c, cycles_c = gates.audit_callgraph_stack_depth(cyclic)
        self.assertEqual(
            depth_c,
            1376 + gates.TRAP_FRAME_BYTES,
            f"Expected exact worst simple path 1376+128, got {depth_c} via {chain_c}",
        )
        self.assertGreaterEqual(len(cycles_c), 1)

    def test_auipc_sp_bypass_outside_start_is_caught(self) -> None:
        evil = """
84000100 <evil_frame>:
84000100: 00001117      auipc   sp, 0x1
84000104: 00010113      addi    sp, sp, -4096
84000108: 00008067      ret
"""
        max_f, max_fn, _addr, dyn_hits = gates.audit_global_stack_frames(evil)
        self.assertEqual(max_f, 4096)
        self.assertEqual(max_fn, "evil_frame")
        self.assertTrue(
            any("evil_frame" in h and "auipc" in h for h in dyn_hits),
            f"auipc sp outside _start must be flagged in dyn_sp_hits, got {dyn_hits}",
        )
        cg_depth, _chain, _cycles = gates.audit_callgraph_stack_depth(evil)
        self.assertEqual(cg_depth, 4096 + gates.TRAP_FRAME_BYTES)


if __name__ == "__main__":
    unittest.main()
