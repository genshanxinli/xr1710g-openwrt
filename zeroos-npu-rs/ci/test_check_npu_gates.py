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


class TestWave9M4StrictGates(unittest.TestCase):
    def _clean_wave9_syms_and_disasm(self) -> tuple[str, str]:
        syms = """
84000100 g     F .text.hot 00000400 poll_hart1_erxd_disjoint
84000500 g     F .text.hot 00000400 erxd_helper
84000900 g     F .text.hot 00000400 poll_hart2_etxf_disjoint
84000d00 g     F .text.hot 00000400 poll_hart5_etxf_disjoint
84001100 g     F .text.hot 00000300 poll_hart3_ec3l_disjoint
84001400 g     F .text.hot 00000300 poll_hart4_erfl_disjoint
84009000 g     F .text     00000800 cold_hart3_host_queues
84009800 g     F .text     00000400 cold_hart4_pg_rings
8400a000 g     F .text     00000100 run_hart1_erxd
8400a200 g     F .text     00000100 run_hart2_etxf
8400a300 g     F .text     00000100 run_hart3_ec3l
8400a400 g     F .text     00000100 run_hart4_erfl
8400a500 g     F .text     00000100 run_hart5_etxf1
8400a100 g     F .text     00000100 delay_cycles
"""
        disasm = """
84000100 <poll_hart1_erxd_disjoint>:
84000100: 000000ef      jal     ra, 0x84000500 <erxd_helper>
84000104: 00008067      ret

84000500 <erxd_helper>:
84000500: 00150513      addi    a0, a0, 1
84000504: 00008067      ret

84000900 <poll_hart2_etxf_disjoint>:
84000900: 00008067      ret

84000d00 <poll_hart5_etxf_disjoint>:
84000d00: 00008067      ret

84001100 <poll_hart3_ec3l_disjoint>:
84001100: 000000ef      jal     ra, 0x84009000 <cold_hart3_host_queues>
84001104: 00008067      ret

84001400 <poll_hart4_erfl_disjoint>:
84001400: 000000ef      jal     ra, 0x84009800 <cold_hart4_pg_rings>
84001404: 00008067      ret

84009000 <cold_hart3_host_queues>:
84009000: 00008067      ret

84009800 <cold_hart4_pg_rings>:
84009800: 00008067      ret

8400a000 <run_hart1_erxd>:
8400a000: 000000ef      jal     ra, 0x84000100 <poll_hart1_erxd_disjoint>
8400a004: 000000ef      jal     ra, 0x8400a100 <delay_cycles>
8400a008: 00008067      ret

8400a200 <run_hart2_etxf>:
8400a200: 000000ef      jal     ra, 0x84000900 <poll_hart2_etxf_disjoint>
8400a204: 00008067      ret

8400a300 <run_hart3_ec3l>:
8400a300: 000000ef      jal     ra, 0x84001100 <poll_hart3_ec3l_disjoint>
8400a304: 00008067      ret

8400a400 <run_hart4_erfl>:
8400a400: 000000ef      jal     ra, 0x84001400 <poll_hart4_erfl_disjoint>
8400a404: 00008067      ret

8400a500 <run_hart5_etxf1>:
8400a500: 000000ef      jal     ra, 0x84000d00 <poll_hart5_etxf_disjoint>
8400a504: 00008067      ret

8400a100 <delay_cycles>:
8400a100: 00008067      ret
"""
        return syms, disasm

    def test_wave9_clean_per_hart_icache_and_outer_loop_pass(self) -> None:
        syms, disasm = self._clean_wave9_syms_and_disasm()
        stats, fails, union_set, union_bytes = gates.audit_wave9_per_hart_icache(
            "nputx1", disasm, syms
        )
        self.assertEqual(fails, [])
        self.assertEqual(stats["H1"]["bytes"], 0x800)
        self.assertEqual(stats["H1"]["span"], 0x800)
        self.assertEqual(stats["H3_hot"]["bytes"], 0x300)
        self.assertEqual(stats["H4_hot"]["bytes"], 0x300)
        self.assertGreater(union_bytes, 0)
        self.assertIn("erxd_helper", union_set)
        self.assertEqual(gates.audit_outer_loop_anti_escape("nputx1", disasm, syms), [])

    def test_wave9_outliner_and_memset_trigger_fail(self) -> None:
        syms, disasm = self._clean_wave9_syms_and_disasm()
        syms_bad = syms + "\n84001800 l     F .text 00000040 OUTLINED_FUNCTION_0\n84001840 l     F .text 00000068 .hidden memset\n"
        disasm_bad = disasm.replace(
            "84000500: 00150513      addi    a0, a0, 1",
            "84000500: 000002ef      jal     t0, 0x84001800 <OUTLINED_FUNCTION_0>\n84000504: 000000ef      jal     ra, 0x84001840 <memset>",
        ) + "\n84001800 <OUTLINED_FUNCTION_0>:\n84001800: 00028067      jr      t0\n\n84001840 <memset>:\n84001840: 00008067      ret\n"
        _, fails, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm_bad, syms_bad)
        self.assertTrue(any("OUTLINED_FUNCTION_*" in f for f in fails), f"Expected Outliner fail, got {fails}")
        self.assertTrue(any("<memset>" in f for f in fails), f"Expected memset fail, got {fails}")

    def test_wave9_single_hart_over_8kib_and_span_over_8kib_trigger_fail(self) -> None:
        syms, disasm = self._clean_wave9_syms_and_disasm()
        # Push H1 closure size to 0x2200 (8,704 B > 8,192 B hard cap)
        syms_over = syms.replace(
            "84000500 g     F .text.hot 00000400 erxd_helper",
            "84000500 g     F .text.hot 00001e00 erxd_helper",
        )
        _, fails_sz, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms_over)
        self.assertTrue(any("H1 closure" in f and "8192 B" in f for f in fails_sz), f"got {fails_sz}")

        # Keep H1 size small (0x800 B), but place erxd_helper +16 KiB away (span > 8,192 B)
        syms_span = syms.replace(
            "84000500 g     F .text.hot 00000400 erxd_helper",
            "84004500 g     F .text     00000400 erxd_helper",
        )
        _, fails_span, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms_span)
        self.assertTrue(any("H1 hot physical span" in f for f in fails_span), f"got {fails_span}")

    def test_wave9_outer_loop_anti_escape_and_indirect_allowlist(self) -> None:
        syms, disasm = self._clean_wave9_syms_and_disasm()
        syms_esc = syms + "\n8400b000 g     F .text 00000800 sneaky_hidden_hot_fn\n"
        disasm_esc = disasm.replace(
            "8400a004: 000000ef      jal     ra, 0x8400a100 <delay_cycles>",
            "8400a004: 000000ef      jal     ra, 0x8400b000 <sneaky_hidden_hot_fn>",
        ) + "\n8400b000 <sneaky_hidden_hot_fn>:\n8400b000: 00008067      ret\n"
        esc_fails = gates.audit_outer_loop_anti_escape("nputx1", disasm_esc, syms_esc)
        self.assertEqual(len(esc_fails), 1)
        self.assertIn("sneaky_hidden_hot_fn", esc_fails[0])

        # Substring bypass (`sneaky_beat_hot`) MUST also be rejected by outer-loop anti-escape.
        syms_sub = syms + "\n8400b200 g     F .text 00000400 sneaky_beat_hot\n"
        disasm_sub = disasm.replace(
            "8400a004: 000000ef      jal     ra, 0x8400a100 <delay_cycles>",
            "8400a004: 000000ef      jal     ra, 0x8400b200 <sneaky_beat_hot>",
        ) + "\n8400b200 <sneaky_beat_hot>:\n8400b200: 00008067      ret\n"
        sub_fails = gates.audit_outer_loop_anti_escape("nputx1", disasm_sub, syms_sub)
        self.assertEqual(len(sub_fails), 1)
        self.assertIn("sneaky_beat_hot", sub_fails[0])

        # Every helper/utility token must match EXACTLY: `token_*` suffix
        # bypasses (`beat_stealth`, `delay_cycles_stealth`) and root `_helper`
        # look-alikes (`poll_hart1_erxd_helper`) must be rejected. Only real
        # roots may use the compiler-generated `_disjoint` suffix.
        for sneaky in ("beat_stealth", "delay_cycles_stealth", "poll_hart1_erxd_helper"):
            syms_st = syms + f"\n8400b400 g     F .text 00000400 {sneaky}\n"
            disasm_st = disasm.replace(
                "8400a004: 000000ef      jal     ra, 0x8400a100 <delay_cycles>",
                f"8400a004: 000000ef      jal     ra, 0x8400b400 <{sneaky}>",
            ) + f"\n8400b400 <{sneaky}>:\n8400b400: 00008067      ret\n"
            st_fails = gates.audit_outer_loop_anti_escape("nputx1", disasm_st, syms_st)
            self.assertEqual(len(st_fails), 1, f"{sneaky} must be rejected, got {st_fails}")
            self.assertIn(sneaky, st_fails[0])
        self.assertFalse(gates.is_outer_loop_allowed_callee("beat_stealth"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("delay_cycles_stealth"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("poll_hart1_erxd_helper"))
        # Helper/utility tokens must be the FINAL segment: intermediate namespace
        # segments (`mod beat { fn evil }`) must not bypass the allowlist.
        self.assertFalse(gates.is_outer_loop_allowed_callee("npu_firmware::beat::evil"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("npu_firmware::sram_hot::evil"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("x::memcpy::y"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("NdbgWindow::definitely_hidden"))
        self.assertTrue(gates.is_outer_loop_allowed_callee("beat"))
        self.assertTrue(gates.is_outer_loop_allowed_callee("delay_cycles"))
        self.assertTrue(gates.is_outer_loop_allowed_callee("poll_hart1_erxd_disjoint"))
        self.assertTrue(gates.is_outer_loop_allowed_callee("npu_firmware::beat::<npu_firmware::DynHartHal>"))
        self.assertTrue(gates.is_outer_loop_allowed_callee("<npu_mbox_sram::ndbg::NdbgWindow>::beat"))

        syms_ns = syms + "\n8400b600 g     F .text 00000100 npu_firmware::beat::evil\n"
        disasm_ns = disasm.replace(
            "8400a004: 000000ef      jal     ra, 0x8400a100 <delay_cycles>",
            "8400a004: 000000ef      jal     ra, 0x8400b600 <npu_firmware::beat::evil>",
        ) + "\n8400b600 <npu_firmware::beat::evil>:\n8400b600: 00008067      ret\n"
        ns_fails = gates.audit_outer_loop_anti_escape("nputx1", disasm_ns, syms_ns)
        self.assertEqual(len(ns_fails), 1, f"namespace-segment bypass must fail, got {ns_fails}")
        self.assertIn("npu_firmware::beat::evil", ns_fails[0])

        # Indirect jump allowlist must bind source_file + positive line + reason
        bad_allow = [{"symbol": "erxd_helper", "source_file": "", "line": 0, "reason": ""}]
        self.assertGreaterEqual(len(gates.validate_indirect_jump_allowlist(bad_allow)), 3)
        good_allow = [{"symbol": "erxd_helper", "source_file": "hart1_erxd.rs", "line": 42, "reason": "jump table"}]
        self.assertEqual(gates.validate_indirect_jump_allowlist(good_allow), [])

    def test_wave9_sram_hot_bounds_and_dram_bss_scan_with_aot_exemption(self) -> None:
        good_sym_map = {
            "__sram_hot_start": 0x3E900100,
            "__sram_hot_end": 0x3E901000,
            "__bss_end": 0x3E902000,
        }
        self.assertEqual(gates.audit_sram_hot_bounds("nputx1", good_sym_map), [])

        bad_sym_map = {
            "__sram_hot_start": 0x3E9000C0,  # < 0x3E9000E0
            "__sram_hot_end": 0x3E903900,    # > 0x3E903800 and > 12288 B
            "__bss_end": 0x3E904000,         # >= 0x3E904000
        }
        sram_fails = gates.audit_sram_hot_bounds("nputx1", bad_sym_map)
        self.assertGreaterEqual(len(sram_fails), 3)

        # .dram_bss uncached scan catches [0x441B0000, 0x441C2D00) and strictly exempts AOT [0x441D0000, 0x441F0000)
        syms = "84000100 g     F .text.hot 00000040 hot_fn_bad\n84000200 g     F .text.hot 00000040 hot_fn_aot_ok\n"
        disasm = """
84000100 <hot_fn_bad>:
84000100: 441b0537      lui     a0, 0x441b0
84000104: 04052583      lw      a1, 64(a0)
84000108: 00008067      ret

84000200 <hot_fn_aot_ok>:
84000200: 441d0537      lui     a0, 0x441d0
84000204: 04052583      lw      a1, 64(a0)
84000208: 00008067      ret
"""
        dram_fails = gates.audit_hot_dram_bss_access(
            "nputx1",
            disasm,
            syms,
            {"hot_fn_bad", "hot_fn_aot_ok"},
            dram_bss_start=0x841B0000,
            dram_bss_end=0x841F0000,
        )
        self.assertEqual(len(dram_fails), 1)
        self.assertIn("hot_fn_bad", dram_fails[0])
        self.assertIn("0x441b0040", dram_fails[0])

    def test_wave9_two_pass_bfs_order_independent_and_no_slow_wildcard(self) -> None:
        # Graph: poll_hart1_erxd calls `abort_mseg_chain` (cold, sorted FIRST!) and `z_warm_caller`
        # (warm, sorted SECOND), and BOTH call `shared_hot_helper` + `unlisted_hot_func_slow`.
        # With two-pass BFS, `shared_hot_helper` MUST be counted in H1 hot closure (never dropped
        # just because the cold node visited it first), and `unlisted_hot_func_slow` MUST NOT be
        # pruned now that the broad `"_slow"` wildcard is removed.
        syms = "\n".join([
            "84001000 g     F .text.hot 00000100 poll_hart1_erxd",
            "84001100 g     F .text 00000100 abort_mseg_chain",
            "84001200 g     F .text 00000100 z_warm_caller",
            "84001300 g     F .text 00000200 shared_hot_helper",
            "84001500 g     F .text 00000180 unlisted_hot_func_slow",
            "84002000 g     F .text.hot 00000080 poll_hart3_ec3l",
            "84002100 g     F .text.hot 00000080 poll_hart4_erfl",
        ])
        disasm = """
84001000 <poll_hart1_erxd>:
84001000: 000000ef      jal     ra, 0x84001100 <abort_mseg_chain>
84001004: 000000ef      jal     ra, 0x84001200 <z_warm_caller>
84001008: 00008067      ret

84001100 <abort_mseg_chain>:
84001100: 000000ef      jal     ra, 0x84001300 <shared_hot_helper>
84001104: 00008067      ret

84001200 <z_warm_caller>:
84001200: 000000ef      jal     ra, 0x84001300 <shared_hot_helper>
84001204: 000000ef      jal     ra, 0x84001500 <unlisted_hot_func_slow>
84001208: 00008067      ret

84001300 <shared_hot_helper>:
84001300: 00008067      ret

84001500 <unlisted_hot_func_slow>:
84001500: 00008067      ret

84002000 <poll_hart3_ec3l>:
84002000: 00008067      ret

84002100 <poll_hart4_erfl>:
84002100: 00008067      ret
"""
        self.assertFalse(gates.is_wave9_per_hart_cold_symbol("unlisted_hot_func_slow"))
        self.assertTrue(gates.is_wave9_per_hart_cold_symbol("v3_rxd_mseg_slow"))
        stats, fails, union_set, _ = gates.audit_wave9_per_hart_icache("nputx0", disasm, syms)
        self.assertEqual(fails, [])
        self.assertIn("shared_hot_helper", union_set)
        self.assertIn("unlisted_hot_func_slow", union_set)
        self.assertNotIn("abort_mseg_chain", union_set)
        # H1 warm closure: 0x100 + 0x100 + 0x200 + 0x180 = 0x580 = 1408 B
        self.assertEqual(stats["H1"]["bytes"], 0x580)

    def test_required_hot_symbols_rejects_substring_spoof(self) -> None:
        spoof_bounds = {
            "foo_poll_hart1_erxd_fake": (0x84001000, 0x80),
            "poll_hart1_erxd_fake": (0x84001080, 0x80),
            "poll_hart3_ec3l_disjoint": (0x84001100, 0x80),
        }
        fails = gates.audit_required_hot_symbols(
            "nputx0",
            spoof_bounds,
            ["poll_hart1_erxd", "poll_hart3_ec3l"],
            hot_start=0x84001000,
            hot_end=0x84002000,
        )
        self.assertEqual(len(fails), 1)
        self.assertIn("poll_hart1_erxd", fails[0])
        self.assertFalse(gates.matches_hot_root("poll_hart1_erxd_fake", "poll_hart1_erxd"))
        self.assertFalse(gates.is_cold_subgraph_symbol("cold_hart3_host_queues_evil"))
        self.assertTrue(gates.matches_hot_root("poll_hart1_erxd_disjoint", "poll_hart1_erxd"))

    def test_outer_loop_rejects_memcpy_and_memmove(self) -> None:
        self.assertFalse(gates.is_outer_loop_allowed_callee("memcpy"))
        self.assertFalse(gates.is_outer_loop_allowed_callee("memmove"))

    def test_hart067_no_hw_mutex_gate(self) -> None:
        syms = "\n".join([
            "84003000 g     F .text 00000040 npu_firmware::run_hart0",
            "84003100 g     F .text 00000040 npu_firmware::run_hart6_governance",
            "84003200 g     F .text 00000040 npu_firmware::run_hart7_tr471",
            "84003300 g     F .text 00000040 helper_fn",
            "84003400 g     F .text 00000040 npu_hw_mutex_lock",
        ])
        clean_disasm = """
84003000 <npu_firmware::run_hart0>:
84003000: 000000ef      jal     ra, 0x84003300 <helper_fn>
84003004: 00008067      ret

84003100 <npu_firmware::run_hart6_governance>:
84003100: 00008067      ret

84003200 <npu_firmware::run_hart7_tr471>:
84003200: 00008067      ret

84003300 <helper_fn>:
84003300: 00008067      ret

84003400 <npu_hw_mutex_lock>:
84003400: 00008067      ret
"""
        self.assertEqual(gates.audit_hart067_no_hw_mutex("nputx1", clean_disasm, syms), [])

        dirty_disasm = clean_disasm.replace(
            "84003300 <helper_fn>:\n84003300: 00008067      ret",
            "84003300 <helper_fn>:\n84003300: 000000ef      jal     ra, 0x84003400 <npu_hw_mutex_lock>\n84003304: 00008067      ret",
        )
        dirty_fails = gates.audit_hart067_no_hw_mutex("nputx1", dirty_disasm, syms)
        self.assertEqual(len(dirty_fails), 1)
        self.assertIn("run_hart0", dirty_fails[0])
        self.assertIn("npu_hw_mutex_lock", dirty_fails[0])

    def test_sram_hot_bss_containment_and_elf_layout_meta(self) -> None:
        # 1) __sram_hot outside [__bss_start, __bss_end] must fail
        out_of_bss = {
            "__bss_start": 0x3E900200,
            "__sram_hot_start": 0x3E900100,
            "__sram_hot_end": 0x3E902200,
            "__bss_end": 0x3E902000,
        }
        fails = gates.audit_sram_hot_bounds("nputx1", out_of_bss)
        self.assertEqual(len(fails), 2)

        # 2) Build minimal synthetic ELF32 with SRAM_HOT_LAYOUT_META in .rodata
        def build_mini_elf(meta_u32s: list[int]) -> bytes:
            import struct as _st

            rodata = _st.pack("<14I", *meta_u32s)
            strtab = b"\x00SRAM_HOT_LAYOUT_META\x00"
            shstrtab = b"\x00.rodata\x00.symtab\x00.strtab\x00.shstrtab\x00"
            ro_off = 52
            sym_off = ro_off + len(rodata)
            symtab = _st.pack("<IIIBBH", 0, 0, 0, 0, 0, 0) + _st.pack(
                "<IIIBBH", 1, 0x84010000, len(rodata), 0x11, 0, 1
            )
            str_off = sym_off + len(symtab)
            shstr_off = str_off + len(strtab)
            shoff = shstr_off + len(shstrtab)
            ehdr = _st.pack(
                "<16sHHIIIIIHHHHHH",
                b"\x7fELF\x01\x01\x01" + b"\x00" * 9,
                2, 243, 1, 0, 0, shoff, 0, 52, 0, 0, 40, 5, 4,
            )
            shdrs = b"".join([
                _st.pack("<IIIIIIIIII", 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
                _st.pack("<IIIIIIIIII", 1, 1, 2, 0x84010000, ro_off, len(rodata), 0, 0, 4, 0),
                _st.pack("<IIIIIIIIII", 9, 2, 0, 0, sym_off, len(symtab), 3, 1, 4, 16),
                _st.pack("<IIIIIIIIII", 17, 3, 0, 0, str_off, len(strtab), 0, 0, 1, 0),
                _st.pack("<IIIIIIIIII", 25, 3, 0, 0, shstr_off, len(shstrtab), 0, 0, 1, 0),
            ])
            return ehdr + rodata + symtab + strtab + shstrtab + shdrs

        sym_map = {
            "__bss_start": 0x3E900100,
            "__sram_hot_start": 0x3E900100,
            "__sram_hot_end": 0x3E900300,
            "__bss_end": 0x3E900800,
        }
        with tempfile.TemporaryDirectory() as td:
            good_elf = Path(td) / "good.elf"
            good_meta = [512, 64, 0, 64, 64, 64, 128, 64, 192, 64, 256, 64, 320, 192]
            good_elf.write_bytes(build_mini_elf(good_meta))
            self.assertEqual(gates.audit_sram_hot_bounds("nputx1", sym_map, elf_path=good_elf), [])

            bad_elf = Path(td) / "bad.elf"
            # Overlap h2 (off=32 < h1_end=64) and misaligned h2 (32 % 64 != 0)
            bad_meta = [512, 64, 0, 64, 32, 64, 128, 64, 192, 64, 256, 64, 320, 192]
            bad_elf.write_bytes(build_mini_elf(bad_meta))
            bad_fails = gates.audit_sram_hot_bounds("nputx1", sym_map, elf_path=bad_elf)
            self.assertGreaterEqual(len(bad_fails), 2)

            # Missing __bss_start must fail closed when auditing a real ELF
            no_bss_start = {k: v for k, v in sym_map.items() if k != "__bss_start"}
            miss_fails = gates.audit_sram_hot_bounds("nputx1", no_bss_start, elf_path=good_elf)
            self.assertEqual(len(miss_fails), 1)
            self.assertIn("__bss_start", miss_fails[0])

    def test_wave9_h2_h5_per_batch_closure_hard_gate(self) -> None:
        # H2/H5 warm closure is well under 6,144 B (0x400 = 1024 B), but
        # `drain_host_staged_band` + its unique warm callee `pb_warm_helper` push
        # `per_batch_bytes` to 0x1900 (6,400 B > 6,144 B budget), which MUST fail.
        syms = "\n".join([
            "84001000 g     F .text.hot 00000100 poll_hart1_erxd",
            "84001100 g     F .text.hot 00000400 poll_hart2_etxf",
            "84001500 g     F .text.hot 00000400 poll_hart5_etxf",
            "84001900 g     F .text 00001000 drain_host_staged_band",
            "84002900 g     F .text 00000500 pb_warm_helper",
            "84001a00 g     F .text.hot 00000080 poll_hart3_ec3l",
            "84001b00 g     F .text.hot 00000080 poll_hart4_erfl",
        ])
        disasm = """
84001000 <poll_hart1_erxd>:
84001000: 00008067      ret

84001100 <poll_hart2_etxf>:
84001100: 000000ef      jal     ra, 0x84001900 <drain_host_staged_band>
84001104: 00008067      ret

84001500 <poll_hart5_etxf>:
84001500: 000000ef      jal     ra, 0x84001900 <drain_host_staged_band>
84001504: 00008067      ret

84001900 <drain_host_staged_band>:
84001900: 000000ef      jal     ra, 0x84002900 <pb_warm_helper>
84001904: 00008067      ret

84002900 <pb_warm_helper>:
84002900: 00008067      ret

84001a00 <poll_hart3_ec3l>:
84001a00: 00008067      ret

84001b00 <poll_hart4_erfl>:
84001b00: 00008067      ret
"""
        stats, fails, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms)
        self.assertEqual(stats["H2"]["bytes"], 0x400)
        self.assertEqual(stats["H2"]["per_batch_bytes"], 0x1900)
        self.assertEqual(stats["H5"]["per_batch_bytes"], 0x1900)
        pb_fails = [f for f in fails if "per-batch closure" in f]
        self.assertEqual(len(pb_fails), 2, f"both H2 and H5 must fail per-batch gate, got {fails}")

    def test_freshness_watches_symbol_order_and_abi_headers(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ws = Path(td)
            crates = ws / "crates"
            crates.mkdir()
            (ws / "scripts").mkdir()
            (ws / "generated").mkdir()
            (ws / "ci").mkdir()
            elf = ws / "npu-firmware.elf"
            elf.write_bytes(b"elf")
            old_t = elf.stat().st_mtime - 10.0
            os.utime(elf, (old_t, old_t))
            for rel in (
                "scripts/symbol-order.txt",
                "generated/airoha_npu_abi_gen.h",
                "ci/verify_c11_abi_crosscheck.c",
            ):
                target = ws / rel
                target.write_text("updated\n", encoding="utf-8")
                fails = gates.check_elf_freshness(elf, crates)
                self.assertEqual(len(fails), 1, f"{rel} must trigger staleness")
                self.assertIn(rel, fails[0])
                target.unlink()


    def test_wave9_pass2_scans_cold_subgraphs_for_memset_and_outlined(self) -> None:
        syms = "\n".join([
            "84001000 g     F .text.hot 00000100 poll_hart1_erxd",
            "84001100 g     F .text.hot 00000100 poll_hart2_etxf",
            "84001200 g     F .text.hot 00000100 poll_hart3_ec3l",
            "84001300 g     F .text.hot 00000100 poll_hart4_erfl",
            "84002000 g     F .text 00000100 cold_hart3_host_queues",
            "84002100 g     F .text 00000100 cold_hart4_pg_rings",
            "84002200 g     F .text 00000040 memset",
            "84002240 g     F .text 00000040 OUTLINED_FUNCTION_0",
        ])
        disasm = """
84001000 <poll_hart1_erxd>:
84001000: 00008067      ret

84001100 <poll_hart2_etxf>:
84001100: 00008067      ret

84001200 <poll_hart3_ec3l>:
84001200: 000000ef      jal     ra, 0x84002000 <cold_hart3_host_queues>
84001204: 00008067      ret

84001300 <poll_hart4_erfl>:
84001300: 000000ef      jal     ra, 0x84002100 <cold_hart4_pg_rings>
84001304: 00008067      ret

84002000 <cold_hart3_host_queues>:
84002000: 000000ef      jal     ra, 0x84002200 <memset>
84002004: 00008067      ret

84002100 <cold_hart4_pg_rings>:
84002100: 000000ef      jal     ra, 0x84002240 <OUTLINED_FUNCTION_0>
84002104: 00008067      ret

84002200 <memset>:
84002200: 00008067      ret

84002240 <OUTLINED_FUNCTION_0>:
84002240: 00008067      ret
"""
        _, fails, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms)
        self.assertTrue(
            any("H3_hot" in f and "hot path calls <memset>" in f for f in fails),
            f"cold_hart3_host_queues -> memset must fail Pass 2, got {fails}",
        )
        self.assertTrue(
            any("H4_hot" in f and "OUTLINED_FUNCTION" in f for f in fails),
            f"cold_hart4_pg_rings -> OUTLINED_FUNCTION_0 must fail Pass 2, got {fails}",
        )

    def test_wave9_h2_h5_per_batch_unpruned_and_derive_frame_tok_in_hot(self) -> None:
        syms = "\n".join([
            "84001000 g     F .text.hot 00000100 poll_hart1_erxd",
            "84001100 g     F .text.hot 00000400 poll_hart2_etxf",
            "84001500 g     F .text.hot 00000100 derive_frame_tok_slow",
            "84001600 g     F .text 00000200 drain_host_staged_band",
            "84001800 g     F .text 00000d00 tx_ring_push_host_txd_ch",
            "84002500 g     F .text 00000900 dma_copy",
            "84001a00 g     F .text.hot 00000100 poll_hart3_ec3l",
            "84001b00 g     F .text.hot 00000100 poll_hart4_erfl",
            "84001c00 g     F .text.hot 00000400 poll_hart5_etxf",
        ])
        disasm = """
84001000 <poll_hart1_erxd>:
84001000: 00008067      ret

84001100 <poll_hart2_etxf>:
84001100: 000000ef      jal     ra, 0x84001500 <derive_frame_tok_slow>
84001104: 000000ef      jal     ra, 0x84001600 <drain_host_staged_band>
84001108: 00008067      ret

84001500 <derive_frame_tok_slow>:
84001500: 00008067      ret

84001600 <drain_host_staged_band>:
84001600: 000000ef      jal     ra, 0x84001800 <tx_ring_push_host_txd_ch>
84001604: 00008067      ret

84001800 <tx_ring_push_host_txd_ch>:
84001800: 000000ef      jal     ra, 0x84002500 <dma_copy>
84001804: 00008067      ret

84002500 <dma_copy>:
84002500: 00008067      ret

84001a00 <poll_hart3_ec3l>:
84001a00: 00008067      ret

84001b00 <poll_hart4_erfl>:
84001b00: 00008067      ret

84001c00 <poll_hart5_etxf>:
84001c00: 000000ef      jal     ra, 0x84001500 <derive_frame_tok_slow>
84001c04: 000000ef      jal     ra, 0x84001600 <drain_host_staged_band>
84001c08: 00008067      ret
"""
        stats, fails, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms)
        # tdma_fast_closure MUST include derive_frame_tok_slow (0x400 + 0x100 = 0x500)
        self.assertEqual(stats["H2"]["bytes"], 0x500)
        # full_per_batch_closure MUST include drain_host_staged_band + tx_ring_push_host_txd_ch + dma_copy
        # 0x500 + 0x200 + 0xd00 + 0x900 = 0x1d00 = 7424 B > 6144 B budget
        self.assertEqual(stats["H2"]["per_batch_bytes"], 0x1D00)
        pb_fails = [f for f in fails if "per-batch closure" in f]
        self.assertEqual(len(pb_fails), 2, f"unpruned per-batch closure must fail for H2 and H5, got {fails}")

    def test_wave9_outer_loop_anti_escape_catches_hart5_and_missing_root(self) -> None:
        syms, disasm = self._clean_wave9_syms_and_disasm()
        # Clean fixture with all 5 outer loops must pass
        self.assertEqual(gates.audit_outer_loop_anti_escape("nputx1", disasm, syms), [])

        # Inject unlisted callee into run_hart5_etxf1 -> must fail
        evil_disasm = disasm.replace(
            "8400a504: 00008067      ret",
            "8400a504: 000000ef      jal     ra, 0x84020000 <evil_escape_fn>\n8400a508: 00008067      ret",
        )
        fails = gates.audit_outer_loop_anti_escape("nputx1", evil_disasm, syms)
        self.assertTrue(
            any("run_hart5_etxf1" in f and "evil_escape_fn" in f for f in fails),
            f"run_hart5_etxf1 -> evil_escape_fn must fail anti-escape gate, got {fails}",
        )

        # Omit run_hart5_etxf1 -> missing required outer loop root must fail
        missing_disasm = disasm.split("8400a500 <run_hart5_etxf1>:")[0]
        missing_fails = gates.audit_outer_loop_anti_escape("nputx1", missing_disasm, syms)
        self.assertTrue(
            any("missing required outer loop root `run_hart5_etxf1`" in f for f in missing_fails),
            f"missing run_hart5_etxf1 must fail, got {missing_fails}",
        )

    def test_wave9_h2_per_batch_counts_check_enqueue_ecn_slow_and_enforces_6144(self) -> None:
        syms = "\n".join([
            "84001000 g     F .text.hot 00000100 poll_hart1_erxd",
            "84001100 g     F .text.hot 00000c00 poll_hart2_etxf",
            "84001d00 g     F .text     00000600 check_enqueue_ecn_slow",
            "84002300 g     F .text     00000700 parse_ip_and_ecn",
            "84002a00 g     F .text     00000400 remark_dscp_from_wdma_qos",
            "84001a00 g     F .text.hot 00000100 poll_hart3_ec3l",
            "84001b00 g     F .text.hot 00000100 poll_hart4_erfl",
            "84001c00 g     F .text.hot 00000100 poll_hart5_etxf",
        ])
        disasm = """
84001000 <poll_hart1_erxd>:
84001000: 00008067      ret

84001100 <poll_hart2_etxf>:
84001100: 000000ef      jal     ra, 0x84001d00 <check_enqueue_ecn_slow>
84001104: 000000ef      jal     ra, 0x84002a00 <remark_dscp_from_wdma_qos>
84001108: 00008067      ret

84001d00 <check_enqueue_ecn_slow>:
84001d00: 000000ef      jal     ra, 0x84002300 <parse_ip_and_ecn>
84001d04: 00008067      ret

84002300 <parse_ip_and_ecn>:
84002300: 00008067      ret

84002a00 <remark_dscp_from_wdma_qos>:
84002a00: 00008067      ret

84001a00 <poll_hart3_ec3l>:
84001a00: 00008067      ret

84001b00 <poll_hart4_erfl>:
84001b00: 00008067      ret

84001c00 <poll_hart5_etxf>:
84001c00: 00008067      ret
"""
        stats, fails, _, _ = gates.audit_wave9_per_hart_icache("nputx1", disasm, syms)
        # warm = 0xc00 (3072 B)
        self.assertEqual(stats["H2"]["bytes"], 0xC00)
        # per_batch MUST include check_enqueue_ecn_slow (0x600) + parse_ip_and_ecn (0x700) = 0x1900 (6400 B > 6144 B)
        self.assertEqual(stats["H2"]["per_batch_bytes"], 0x1900)
        # full_reachable MUST include remark_dscp_from_wdma_qos (0x400) too = 0x1d00 (7424 B <= 8192 B)
        self.assertEqual(stats["H2"]["full_reachable_bytes"], 0x1D00)
        self.assertTrue(
            any("H2 per-batch closure 6400 B > 6144 B" in f for f in fails),
            f"check_enqueue_ecn_slow pushing per_batch > 6144 B must fail, got {fails}",
        )


class TestWave9SizeTableFootnote(unittest.TestCase):
    def test_print_size_table_includes_h3_hot_full_reach_footnote(self) -> None:
        import contextlib
        import io

        def mk_report(mode: str) -> gates.ModeReport:
            return gates.ModeReport(
                mode=mode,
                text_size=70000,
                text_hot_size=1300,
                rodata_size=3000,
                data_size=104,
                bss_size=12000,
                dram_bss_size=100000,
                image_end=0x84013000,
                stack7=0x84033000,
                bss_end=0x3E903000,
                rv32_bin_size=73000,
                data_bin_size=104,
                rv32_sha256="a" * 64,
                data_sha256="b" * 64,
                rv32a_count=0,
                panic_fmt_count=0,
                hot_divrem_count=0,
                all_divrem_count=0,
                wave9_per_hart={
                    "H3_hot": {
                        "funcs": 21,
                        "bytes": 4012,
                        "per_batch_bytes": 4012,
                        "full_reachable_bytes": 8596,
                        "span": 5218,
                        "budget": 4096,
                    }
                },
                wave9_union_funcs=21,
                wave9_union_bytes=4012,
            )

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            gates.print_size_table(mk_report("nputx1"), mk_report("nputx0"))
        out = buf.getvalue()
        self.assertIn("H3_hot", out)
        self.assertIn("8,596", out)
        self.assertIn("H3_hot full_reach includes cold 3-pool-full/EMLSR paths", out)
        self.assertIn("warm <= 4,096 B", out)
        self.assertIn("Span <= 8,192 B", out)


class TestLinuxKernelDirAndC11FailureCollection(unittest.TestCase):
    def _touch_header(self, kdir: Path) -> Path:
        hdr = kdir / "include" / "linux" / "soc" / "airoha" / "airoha_offload.h"
        hdr.parent.mkdir(parents=True, exist_ok=True)
        hdr.write_text("/* stub */\n", encoding="utf-8")
        return hdr

    def test_resolve_linux_kernel_dir_selects_latest_version_deterministically(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            target = root / "build_dir" / "target-aarch64_cortex-a53_musl" / "linux-airoha_an7581"
            d_rc4 = target / "linux-7.4-rc4"
            d_rc7 = target / "linux-7.4-rc7"
            d_rc10 = target / "linux-7.4-rc10"
            self._touch_header(d_rc4)
            self._touch_header(d_rc7)
            self._touch_header(d_rc10)
            # Non-directory artifact matching linux-* glob must be ignored.
            (target / "linux-7.4-rc99.init-cpio-list").write_text("", encoding="utf-8")
            # Directory without airoha_offload.h must be ignored.
            (target / "linux-7.5").mkdir(parents=True, exist_ok=True)

            self.assertEqual(gates.resolve_linux_kernel_dir(root, env={}), d_rc10)

            # Final release must sort above rc candidates.
            d_final = target / "linux-7.4"
            self._touch_header(d_final)
            self.assertEqual(gates.resolve_linux_kernel_dir(root, env={}), d_final)

            # Newer patch release must sort above final release.
            d_patch = target / "linux-7.4.1"
            self._touch_header(d_patch)
            self.assertEqual(gates.resolve_linux_kernel_dir(root, env={}), d_patch)

    def test_resolve_linux_kernel_dir_env_overrides_and_errors(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            k_build = root / "custom-build"
            k_airoha = root / "custom-airoha"
            self._touch_header(k_build)
            self._touch_header(k_airoha)

            self.assertEqual(
                gates.resolve_linux_kernel_dir(
                    root,
                    env={"KERNEL_BUILD_DIR": str(k_build), "AIROHA_KERNEL_DIR": str(k_airoha)},
                ),
                k_build.resolve(),
            )
            self.assertEqual(
                gates.resolve_linux_kernel_dir(root, env={"AIROHA_KERNEL_DIR": str(k_airoha)}),
                k_airoha.resolve(),
            )

            with self.assertRaises(FileNotFoundError) as ctx:
                gates.resolve_linux_kernel_dir(root, env={"KERNEL_BUILD_DIR": str(root / "missing")})
            self.assertIn("KERNEL_BUILD_DIR", str(ctx.exception))

            with self.assertRaises(FileNotFoundError) as ctx2:
                gates.resolve_linux_kernel_dir(root, env={})
            self.assertIn("KERNEL_BUILD_DIR", str(ctx2.exception))

    def test_main_collects_c11_error_without_masking_earlier_failures(self) -> None:
        import contextlib
        import io
        from unittest import mock

        buf = io.StringIO()
        with (
            mock.patch.object(sys, "argv", ["check_npu_gates.py", "--skip-m5-abi"]),
            mock.patch.object(gates, "check_variant", side_effect=[(None, ["variant-fail-1"], []), (None, ["variant-fail-0"], [])]),
            mock.patch.object(gates, "check_tcb_and_safety", return_value=["tcb-fail"]),
            mock.patch.object(gates, "run_c11_abi_crosscheck", return_value=["[GATE C11] missing kernel headers"]),
            contextlib.redirect_stdout(buf),
        ):
            rc = gates.main()
        out = buf.getvalue()
        self.assertEqual(rc, 1)
        self.assertIn("variant-fail-1", out)
        self.assertIn("variant-fail-0", out)
        self.assertIn("tcb-fail", out)
        self.assertIn("[GATE C11] missing kernel headers", out)

    def test_run_c11_abi_crosscheck_returns_failure_when_kernel_dir_missing(self) -> None:
        from unittest import mock

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            ws = root / "zeroos-npu-rs"
            gen_h = ws / "generated" / "airoha_npu_abi_gen.h"
            cc_c = ws / "ci" / "verify_c11_abi_crosscheck.c"
            gen_h.parent.mkdir(parents=True, exist_ok=True)
            cc_c.parent.mkdir(parents=True, exist_ok=True)
            gen_h.write_text("/* gen */\n", encoding="utf-8")
            cc_c.write_text("int ok;\n", encoding="utf-8")
            fake_gcc = root / "gcc"
            fake_gcc.write_text("", encoding="utf-8")

            def fake_run(cmd: list[str]) -> str:
                if "abi-codegen" in cmd:
                    Path(cmd[-1]).write_text("/* gen */\n", encoding="utf-8")
                return ""

            with mock.patch.object(gates, "run", side_effect=fake_run):
                errs = gates.run_c11_abi_crosscheck(
                    repo_root=root,
                    upstream_ws=ws,
                    aarch64_gcc=fake_gcc,
                    skip_m5_abi=True,
                    env={},
                )
            self.assertEqual(len(errs), 1)
            self.assertIn("[GATE C11]", errs[0])
            self.assertIn("airoha_offload.h", errs[0])

    def test_print_size_table_includes_nputx0_per_hart_table(self) -> None:
        import contextlib
        import io

        def make_report(mode: str, per_hart: dict[str, dict[str, int]], union_b: int, union_f: int) -> gates.ModeReport:
            return gates.ModeReport(
                mode=mode,
                text_size=70000 if mode == "nputx1" else 62000,
                text_hot_size=1300 if mode == "nputx1" else 1100,
                rodata_size=1500,
                data_size=104,
                bss_size=2048,
                dram_bss_size=76912,
                image_end=0x84012000,
                stack7=0x84032000,
                bss_end=0x3E900880,
                rv32_bin_size=71500,
                data_bin_size=104,
                rv32_sha256="a" * 64 if mode == "nputx1" else "b" * 64,
                data_sha256="c" * 64 if mode == "nputx1" else "d" * 64,
                rv32a_count=0,
                panic_fmt_count=0,
                hot_divrem_count=0,
                all_divrem_count=12,
                dp_arena_headroom=56000,
                wave9_per_hart=per_hart,
                wave9_union_bytes=union_b,
                wave9_union_funcs=union_f,
            )

        r1 = make_report(
            "nputx1",
            {
                "H1": {"funcs": 18, "bytes": 3376, "per_batch_bytes": 3376, "full_reachable_bytes": 4700, "span": 7100, "budget": 6144},
                "H3_hot": {"funcs": 21, "bytes": 3760, "per_batch_bytes": 3760, "full_reachable_bytes": 8200, "span": 4600, "budget": 4096},
                "H4_hot": {"funcs": 8, "bytes": 1282, "per_batch_bytes": 1282, "full_reachable_bytes": 2098, "span": 2474, "budget": 2560},
            },
            union_b=10400,
            union_f=52,
        )
        r0 = make_report(
            "nputx0",
            {
                "H1": {"funcs": 18, "bytes": 3376, "per_batch_bytes": 3376, "full_reachable_bytes": 4700, "span": 6900, "budget": 6144},
                "H3_hot": {"funcs": 21, "bytes": 3640, "per_batch_bytes": 3640, "full_reachable_bytes": 6700, "span": 4400, "budget": 4096},
                "H4_hot": {"funcs": 8, "bytes": 1282, "per_batch_bytes": 1282, "full_reachable_bytes": 2098, "span": 2236, "budget": 2560},
            },
            union_b=6420,
            union_f=34,
        )

        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            gates.print_size_table(r1, r0)
        out = buf.getvalue()
        self.assertIn("=== Wave 9 Per-Hart Private 8 KiB L1 I-Cache Trend (nputx1) ===", out)
        self.assertIn("=== Wave 9 Per-Hart Private 8 KiB L1 I-Cache Trend (nputx0) ===", out)
        self.assertIn("3,640", out)
        self.assertIn("6,420", out)
        self.assertEqual(out.count("UNION"), 2)

    def test_strict_wave5_cg_marked_deprecated_in_help_and_runtime(self) -> None:
        import contextlib
        import io
        import subprocess
        from unittest import mock

        proc = subprocess.run(
            [sys.executable, str(Path(__file__).resolve().parent / "check_npu_gates.py"), "--help"],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("--strict-wave5-cg", proc.stdout)
        self.assertIn("DEPRECATED", proc.stdout)
        self.assertIn("--strict-wave9-m4", proc.stdout)

        buf = io.StringIO()
        with (
            mock.patch.object(sys, "argv", ["check_npu_gates.py", "--strict-wave5-cg", "--skip-m5-abi"]),
            mock.patch.object(gates, "check_variant", side_effect=[(None, [], []), (None, [], [])]),
            mock.patch.object(gates, "check_tcb_and_safety", return_value=[]),
            mock.patch.object(gates, "run_c11_abi_crosscheck", return_value=[]),
            contextlib.redirect_stdout(buf),
        ):
            rc = gates.main()
        self.assertEqual(rc, 0)
        self.assertIn("[DEPRECATED] --strict-wave5-cg", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
