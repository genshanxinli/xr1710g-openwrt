#!/usr/bin/env python3
"""AN7581 NPU Phase 2-3 B1-B7 A/B interleaved HIL benchmark & B6 fault harness.

纯 Python 标准库实现；导入本模块不产生任何硬件/网络副作用。
所有设备写操作都经过 RAM-only、零 Flash、路由接口与 manifest SHA-256 守卫。
"""

from __future__ import annotations

import argparse
import base64
import copy
import datetime
import hashlib
import io
import json
import os
import pathlib
import random
import re
import shutil
import statistics
import subprocess
import sys
import time
from contextlib import redirect_stderr, redirect_stdout

SCHEMA = "bench_b1_b7.v1"
PLAN_SCHEMA = "bench_b1_b7.plan.v1"
ARMS_SCHEMA = "bench_b1_b7.arms.v1"
PREFLIGHT_SCHEMA = "bench_b1_b7.preflight.v1"
SELFTEST_SCHEMA = "bench_b1_b7.selftest.v1"
ROOT = pathlib.Path(__file__).resolve().parents[2]
DEFAULT_OUT = ROOT / ".npu-moonshot-tmp/bench-results"
FORBIDDEN_WORKSPACE_NAME = "xr1710g-" + "openwrt"
DEBUG_ROOT = "/sys/kernel/debug/airoha_npu"
RELOAD_CMD = "echo 1 > /sys/kernel/debug/airoha_npu/reload"
FIRMWARE_DIR = "/lib/firmware/airoha"
FW_RV32 = "en7581_MT7996_npu_rv32.bin"
FW_DATA = "en7581_MT7996_npu_data.bin"
TOKEN_INFO = "/sys/kernel/debug/ieee80211/phy0/mt76/token_info"
ALLOWED_REMOTE_WRITE_PREFIXES = ("/lib/firmware/airoha/", "/tmp/")
ALLOWED_DEVICE_CONTROL_TARGETS = (
    "/sys/kernel/debug/airoha_npu/reload",
    "/sys/kernel/debug/airoha_npu/fault_inject",
    "/dev/null",
)
FORBIDDEN_REMOTE_RE = re.compile(
    r"\b(mtd|ubi|ubiformat|ubiattach|ubidetach|ubimkvol|ubirmvol|ubinfo|"
    r"flash_erase|nandwrite|nanddump|sysupgrade|fw_setenv|saveenv|flashcp)\b"
)
VALID_STATUSES = ("PASS", "FAIL", "SKIP", "PARTIAL", "ERROR")
SKIP_FIELDS = ("reason_code", "reason", "required", "probe", "runbook", "resume_cmd")
GATE_CASES = {
    "B1": [
        ("B1.0", "idle_health"),
        ("B1.1", "tcp_single"),
        ("B1.2", "tcp_4stream_bidir"),
        ("B1.3", "udp"),
        ("B1.4", "dut_local_cpu"),
        ("B1.5", "idle_token_baseline"),
    ],
    "B2": [("B2.1", "wifi7_mlo_throughput_soak")],
    "B3": [
        ("B3.0", "idle_rtt_baseline"),
        ("B3.1", "bufferbloat_no_aqm"),
        ("B3.2", "aqm_ecn"),
        ("B3.3", "npu_l4s_counters"),
    ],
    "B4": [
        ("B4.0", "offload_capability_probe"),
        ("B4.1", "hwnat_ppe_offload"),
        ("B4.2", "tunnel_offload"),
        ("B4.3", "mtu_frag_reasm"),
        ("B4.4", "slowpath_fallback"),
    ],
    "B5": [("B5.1", "mid_traffic_reload_aqm_latency")],
    "B6": [
        ("B6.0", "idle_reload"),
        ("B6.1", "mid_traffic_reload"),
        ("B6.2", "single_hart_fault_inject"),
        ("B6.3", "reload_soak"),
        ("B6.4", "reload_busy_guard"),
    ],
    "B7": [
        ("B7.0", "dae_soe_wg_capability_probe"),
        ("B7.1", "wireguard_wired"),
        ("B7.2", "soe_wired"),
        ("B7.3", "dae_wired"),
    ],
}
HOST_TOOLS = (
    "iperf3",
    "gcc",
    "clang",
    "qemu-system-riscv32",
    "python3",
    "tc",
    "wg",
    "ip",
    "ssh",
    "ethtool",
)


class GuardError(RuntimeError):
    """Safety guard rejection."""


class PreflightBlocked(RuntimeError):
    """Preflight hard failure (exit code 2)."""


# ---------------------------------------------------------------------------
# Guards
# ---------------------------------------------------------------------------


def assert_workspace(path, root=None, must_exist=False):
    """Require path to resolve inside the mooonshot workspace, never the other tree."""
    root_path = pathlib.Path(root if root is not None else ROOT).resolve()
    raw = str(path)
    if FORBIDDEN_WORKSPACE_NAME in raw:
        raise GuardError(f"forbidden workspace reference: {raw}")
    p = pathlib.Path(path)
    if not p.is_absolute():
        p = root_path / p
    resolved = p.resolve()
    if FORBIDDEN_WORKSPACE_NAME in resolved.as_posix():
        raise GuardError(f"forbidden workspace: {resolved}")
    if resolved != root_path and root_path not in resolved.parents:
        raise GuardError(f"path outside workspace: {resolved}")
    if must_exist and not resolved.exists():
        raise GuardError(f"path missing: {resolved}")
    return resolved


def assert_wired_iface(name, sys_class_net="/sys/class/net"):
    """Only an existing Ethernet (type == 1) host interface is accepted."""
    if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9_.:-]{1,15}", name):
        raise GuardError(f"invalid interface name: {name!r}")
    if name.startswith(("wl", "wlan")):
        raise GuardError(f"host wireless interface refused: {name}")
    type_path = pathlib.Path(sys_class_net) / name / "type"
    try:
        kind = int(type_path.read_text().strip())
    except OSError as exc:
        raise GuardError(f"interface missing: {name}") from exc
    except ValueError as exc:
        raise GuardError(f"interface type unreadable: {name}") from exc
    if kind != 1:
        raise GuardError(f"interface is not Ethernet (type={kind}): {name}")
    return name


def parse_mounts(text):
    mounts = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 4:
            continue
        dev, mnt, fstype, opts = parts[0], parts[1], parts[2], parts[3]
        mnt = mnt.replace("\\040", " ")
        mounts.append({"dev": dev, "mountpoint": mnt, "fstype": fstype, "options": opts})
    return mounts


def assert_ram_boot(mounts_text):
    """Prove '/', '/lib/firmware' live on RAM fs and no writable UBI/overlay root."""
    mounts = parse_mounts(mounts_text)
    roots = [m for m in mounts if m["mountpoint"] == "/"]
    if not roots:
        raise GuardError("not_ram_boot:no_root_mount")
    root = roots[0]
    if root["fstype"] not in ("rootfs", "tmpfs", "ramfs"):
        raise GuardError(f"not_ram_boot:{root['fstype']}")
    for m in mounts:
        if m["fstype"] in ("ubifs", "jffs2"):
            raise GuardError(f"not_ram_boot:flash_fs_mounted:{m['mountpoint']}")
        if m["fstype"] == "overlay" and "rw" in m["options"] and m["mountpoint"] in (
            "/",
            "/overlay",
            "/lib/firmware",
        ):
            raise GuardError(f"not_ram_boot:writable_overlay:{m['mountpoint']}")
    fw_mounts = [m for m in mounts if m["mountpoint"] == "/lib/firmware"]
    for m in fw_mounts:
        if m["fstype"] not in ("rootfs", "tmpfs", "ramfs"):
            raise GuardError(f"not_ram_boot:firmware_fs:{m['fstype']}")
    return {"ram_only": True, "root_fstype": root["fstype"], "root_options": root["options"]}


def assert_remote_write_path(path):
    if not isinstance(path, str) or not path.startswith(ALLOWED_REMOTE_WRITE_PREFIXES):
        raise GuardError(f"remote write path forbidden: {path!r}")
    if ".." in pathlib.PurePosixPath(path).parts:
        raise GuardError(f"remote path traversal refused: {path!r}")
    return path


def _validate_redirection_target(target):
    target = target.strip().strip("'\"")
    if target.startswith(ALLOWED_REMOTE_WRITE_PREFIXES):
        return
    if target in ALLOWED_DEVICE_CONTROL_TARGETS:
        return
    raise GuardError(f"remote redirection target forbidden: {target!r}")


def check_remote_command(cmd):
    """Reject any Flash/MTD/UBI/sysupgrade token and any non-allowlisted write."""
    if not isinstance(cmd, str) or not cmd.strip():
        raise GuardError("empty remote command")
    m = FORBIDDEN_REMOTE_RE.search(cmd)
    if m:
        raise GuardError(f"forbidden remote token: {m.group(1)}")
    for target in re.findall(r">>?\s*([^\s;&|]+)", cmd):
        _validate_redirection_target(target)
    return cmd


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


# ---------------------------------------------------------------------------
# Telemetry parsers (pure functions; never raise on malformed text)
# ---------------------------------------------------------------------------


def parse_ndbg(text):
    out = {"present": False, "parse_errors": [], "cores": [], "raw_ok": True}
    if not isinstance(text, str):
        out["parse_errors"].append("not_text")
        out["raw_ok"] = False
        return out
    stock = re.search(r"ndbg:\s*not present(?:\s*\(magic=(0x[0-9a-fA-F]+)\))?", text)
    if stock:
        out["present"] = False
        out["stock_magic"] = stock.group(1)
        return out
    head = re.search(
        r"magic:\s*NDBG\s*\(0x([0-9a-fA-F]+)\)\s+layout:\s*(\d+)\s+"
        r"size:\s*(0x[0-9a-fA-F]+|\d+)\s+harts:\s*(\d+)",
        text,
    )
    if not head:
        out["parse_errors"].append("header_missing")
        if "NDBG" in text or "magic:" in text:
            out["raw_ok"] = False
        return out
    out.update(
        present=True,
        magic=0x4E444247,
        layout=int(head.group(2)),
        size=int(head.group(3), 0),
        harts=int(head.group(4)),
    )
    ver = re.search(r"^version:\s*(.+?)\s*$", text, re.M)
    if ver:
        out["version"] = ver.group(1)
    else:
        out["parse_errors"].append("version_missing")
    sram = re.search(
        r"sram_allocs:\s*(\d+)\s+sram_used:\s*(\d+)\s+tdma_tx_full:\s*(\d+)", text
    )
    if sram:
        out["sram_allocs"] = int(sram.group(1))
        out["sram_used"] = int(sram.group(2))
        out["tdma_tx_full"] = int(sram.group(3))
    else:
        out["parse_errors"].append("sram_line_missing")
    core_re = re.compile(
        r"hart(\d+):\s*loop=(\S+)\s+beat=(\d+)\s+isr=(\d+)\s+mails=(\d+)\s+"
        r"last=(0x[0-9a-fA-F]+|\d+)\s+traps=(\d+)\s+mcause=(0x[0-9a-fA-F]+|\d+)\s+"
        r"mepc=(0x[0-9a-fA-F]+|\d+)(.*)$",
        re.M,
    )
    for m in core_re.finditer(text):
        extra = m.group(10)
        core = {
            "hart": int(m.group(1)),
            "loop": m.group(2),
            "beat": int(m.group(3)),
            "isr": int(m.group(4)),
            "mails": int(m.group(5)),
            "last": int(m.group(6), 0),
            "traps": int(m.group(7)),
            "mcause": int(m.group(8), 0),
            "mepc": int(m.group(9), 0),
        }
        for field in ("mtval", "ra", "sp"):
            fm = re.search(rf"{field}=(0x[0-9a-fA-F]+|\d+)", extra)
            if fm:
                core[field] = int(fm.group(1), 0)
        out["cores"].append(core)
    if out["cores"] and len(out["cores"]) != out["harts"]:
        out["parse_errors"].append("hart_count_mismatch")
    if not out["cores"]:
        out["parse_errors"].append("no_hart_lines")
    return out


def parse_npu_stats(text):
    out = {"present": False, "parse_errors": []}
    if not isinstance(text, str):
        out["parse_errors"].append("not_text")
        return out
    for line in text.splitlines():
        m = re.match(r"\s*([A-Za-z_][A-Za-z0-9_]*):\s*(\S+)\s*$", line)
        if not m:
            continue
        key, val = m.group(1), m.group(2)
        if re.fullmatch(r"-?(?:0x[0-9a-fA-F]+|\d+)", val):
            out[key] = int(val, 0)
        else:
            out[key] = val
    out["present"] = isinstance(out.get("wdt_events"), int)
    if "wdt_events" not in out:
        out["parse_errors"].append("wdt_events_missing")
    elif not out["present"]:
        out["parse_errors"].append("wdt_events_not_int")
    core_wdt = []
    for i in range(8):
        key = f"core{i}_wdt"
        val = out.get(key, 0)
        if isinstance(val, int):
            core_wdt.append(val)
        elif val in (None, ""):
            core_wdt.append(0)
        else:
            out["parse_errors"].append(f"{key}_not_int")
            core_wdt.append(0)
    out["core_wdt"] = core_wdt
    return out


FAULT_RE = re.compile(
    r"bus_hung|PCIe bus hung|CmpltTO|CmpltAbort|L1 SER recovery failed|"
    r"recovery notifier returned stop|Uncorrected|"
    r"AER:\s*(?:Uncorrected|Corrected|error|Error)"
)


def parse_reload_dmesg(text):
    out = {
        "fault_lines": [],
        "reload_events": [],
        "wdt_triggered_cores": [],
        "clean": True,
    }
    if not isinstance(text, str):
        out["clean"] = False
        return out
    for line in text.splitlines():
        if FAULT_RE.search(line) and "AER: enabled" not in line:
            out["fault_lines"].append(line.strip())
        rm = re.search(
            r"NPU firmware reload completed in\s+(\d+)\s*ms"
            r"(?:\s*\(ok=(\d+)\s+fail=(\d+)\))?",
            line,
        )
        if rm:
            out["reload_events"].append(
                {
                    "ms": int(rm.group(1)),
                    "ok": int(rm.group(2)) if rm.group(2) else None,
                    "fail": int(rm.group(3)) if rm.group(3) else None,
                }
            )
        wm = re.search(r"NPU core (\d+) WDT triggered", line)
        if wm:
            out["wdt_triggered_cores"].append(int(wm.group(1)))
    out["clean"] = not out["fault_lines"]
    return out


def parse_thermal(text):
    zones = []
    if isinstance(text, str):
        for m in re.finditer(r"^\s*([A-Za-z0-9_.-]+)\s*:\s*(-?\d+)\s*$", text, re.M):
            raw = int(m.group(2))
            zones.append({"type": m.group(1), "temp_c": raw / 1000.0})
    return {
        "zones": zones,
        "max_temp_c": max((z["temp_c"] for z in zones), default=None),
    }


def parse_proc_stat(text):
    if not isinstance(text, str):
        return {"present": False, "parse_errors": ["not_text"]}
    first = text.splitlines()[0] if text.splitlines() else ""
    m = re.match(r"cpu\s+(.*)$", first)
    if not m:
        return {"present": False, "parse_errors": ["cpu_line_missing"]}
    try:
        nums = [int(x) for x in m.group(1).split()]
    except ValueError:
        return {"present": False, "parse_errors": ["cpu_values_malformed"]}
    if len(nums) < 4:
        return {"present": False, "parse_errors": ["cpu_values_short"]}
    names = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
    vals = {names[i]: nums[i] for i in range(min(len(names), len(nums)))}
    if "iowait" not in vals:
        vals["iowait"] = 0
    return {"present": True, "values": vals, "parse_errors": []}


def proc_stat_busy_pct(before, after):
    b = (before or {}).get("values")
    a = (after or {}).get("values")
    if not b or not a:
        return None
    keys = ("user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal")
    db = {k: a.get(k, 0) - b.get(k, 0) for k in keys}
    total = sum(db.values())
    if total <= 0:
        return None
    idle = db["idle"] + db["iowait"]
    return 100.0 * (1.0 - idle / total)


def parse_iperf3_json(text):
    if not isinstance(text, str):
        return {"parse_error": "not_text"}
    try:
        data = json.loads(text)
    except (ValueError, TypeError) as exc:
        return {"parse_error": f"invalid_json:{exc}"}
    end = data.get("end") if isinstance(data, dict) else None
    if not isinstance(end, dict):
        return {"parse_error": "end_missing"}
    recv = end.get("sum_received") if isinstance(end.get("sum_received"), dict) else {}
    sent = end.get("sum_sent") if isinstance(end.get("sum_sent"), dict) else {}
    summary = end.get("sum") if isinstance(end.get("sum"), dict) else {}
    bps = recv.get("bits_per_second")
    if bps is None:
        bps = sent.get("bits_per_second", summary.get("bits_per_second"))
    try:
        bps = float(bps) if bps is not None else None
    except (ValueError, TypeError):
        return {"parse_error": "bits_per_second_malformed"}
    intervals = []
    raw_intervals = data.get("intervals") if isinstance(data.get("intervals"), list) else []
    for iv in raw_intervals:
        if isinstance(iv, dict) and isinstance(iv.get("sum"), dict):
            intervals.append(iv["sum"])
    cpu = end.get("cpu_utilization_percent") or data.get("cpu_utilization_percent")
    return {
        "bits_per_second": bps,
        "bytes": recv.get("bytes", sent.get("bytes")),
        "retransmits": sent.get("retransmits"),
        "jitter_ms": recv.get("jitter_ms", summary.get("jitter_ms")),
        "lost_percent": sent.get("lost_percent", summary.get("lost_percent")),
        "intervals": intervals,
        "cpu_utilization_percent": cpu if isinstance(cpu, dict) else None,
    }


def parse_token_info(text):
    out = {"present": False, "bands": []}
    if not isinstance(text, str):
        return out
    out["present"] = bool(text.strip())
    for key in ("token_count", "wed_token_count"):
        m = re.search(rf"{key}\s*[:=]\s*(\d+)", text)
        if m:
            out[key] = int(m.group(1))
    m = re.search(r"status\s*[:=]\s*([A-Za-z0-9_-]+)", text)
    if m:
        out["status"] = m.group(1)
    m = re.search(r"NPU Offload\s*:\s*([A-Za-z0-9_-]+)", text)
    if m:
        out["offload_status"] = m.group(1)
    for bm in re.finditer(r"band\s*(\d+)(.*?)(?=band\s*\d+|$)", text, re.S):
        body = bm.group(2)
        band = {"band": int(bm.group(1)), "queued": 0}
        for key in ("queued", "head", "tail"):
            fm = re.search(rf"{key}\s*[:=]\s*(\d+)", body)
            if fm:
                band[key] = int(fm.group(1))
        out["bands"].append(band)
    return out


def snapshot_from_text(
    ndbg_text="", stats_text="", dmesg_text="", token_text="", thermal_text="", proc_stat_text=""
):
    return {
        "ndbg": parse_ndbg(ndbg_text),
        "stats": parse_npu_stats(stats_text),
        "dmesg": parse_reload_dmesg(dmesg_text),
        "token_info": parse_token_info(token_text),
        "thermal": parse_thermal(thermal_text),
        "proc_stat": parse_proc_stat(proc_stat_text),
        "raw": {
            "ndbg": ndbg_text,
            "stats": stats_text,
            "dmesg": dmesg_text,
            "token_info": token_text,
            "thermal": thermal_text,
            "proc_stat": proc_stat_text,
        },
    }


# ---------------------------------------------------------------------------
# Health / B6 decisions
# ---------------------------------------------------------------------------


def _int_delta(after, before, key):
    a = (after or {}).get(key)
    b = (before or {}).get(key)
    if not isinstance(a, int) or not isinstance(b, int):
        return 0
    return a - b


def evaluate_health(before, after, allowed_hart=None, temp_limit_c=90.0):
    violations = []
    b_ndbg = before.get("ndbg") or {}
    a_ndbg = after.get("ndbg") or {}
    b_stats = before.get("stats") or {}
    a_stats = after.get("stats") or {}
    degraded = (
        not bool(a_ndbg.get("present"))
        or bool(a_ndbg.get("parse_errors"))
        or not bool(a_stats.get("present"))
        or bool(a_stats.get("parse_errors"))
        or not bool(b_ndbg.get("present"))
        or bool(b_ndbg.get("parse_errors"))
        or not bool(b_stats.get("present"))
        or bool(b_stats.get("parse_errors"))
    )
    if degraded:
        violations.append("telemetry_degraded")

    if a_ndbg.get("present"):
        if a_ndbg.get("layout") != 1 or not a_ndbg.get("harts") or a_ndbg.get("parse_errors"):
            violations.append("ndbg_invalid_or_malformed")

    traps_delta = 0
    stalled_beats = []
    if a_ndbg.get("present") and b_ndbg.get("present"):
        b_cores = {c["hart"]: c for c in b_ndbg.get("cores", [])}
        a_cores = {c["hart"]: c for c in a_ndbg.get("cores", [])}
        for hart, ac in sorted(a_cores.items()):
            if hart == allowed_hart:
                continue
            bc = b_cores.get(hart)
            if not bc:
                violations.append(f"hart_missing:{hart}")
                continue
            delta = ac.get("traps", 0) - bc.get("traps", 0)
            if delta > 0:
                traps_delta += delta
                violations.append(f"traps_delta:{hart}:{delta}")
            if ac.get("beat", 0) <= bc.get("beat", 0):
                stalled_beats.append(hart)
                violations.append(f"hart_beat_stalled:{hart}")
        if a_ndbg.get("tdma_tx_full", 0) != 0:
            violations.append(f"tdma_tx_full:{a_ndbg.get('tdma_tx_full')}")

    wdt_delta = _int_delta(a_stats, b_stats, "wdt_events")
    rec_fail_delta = _int_delta(a_stats, b_stats, "recovery_fail")
    rec_ok_delta = _int_delta(a_stats, b_stats, "recovery_ok")
    if wdt_delta > 0:
        violations.append(f"wdt_events_delta:{wdt_delta}")
    if rec_fail_delta > 0:
        violations.append(f"recovery_fail_delta:{rec_fail_delta}")

    b_faults = set((before.get("dmesg") or {}).get("fault_lines", []))
    a_faults = (after.get("dmesg") or {}).get("fault_lines", [])
    new_faults = [line for line in a_faults if line not in b_faults]
    for line in new_faults:
        violations.append("dmesg_fault:" + line[:120])

    max_temp = (after.get("thermal") or {}).get("max_temp_c")
    if isinstance(max_temp, (int, float)) and max_temp >= temp_limit_c:
        violations.append(f"thermal:{max_temp:.1f}C")

    return {
        "ok": not violations,
        "violations": violations,
        "traps_delta": traps_delta,
        "wdt_delta": wdt_delta,
        "recovery_fail_delta": rec_fail_delta,
        "recovery_ok_delta": rec_ok_delta,
        "dmesg_faults": new_faults,
        "stalled_beats": stalled_beats,
        "telemetry_degraded": degraded,
    }


def _b6_stats(before, after):
    b = (before or {}).get("stats") or {}
    a = (after or {}).get("stats") or {}
    return {
        "wdt_delta": _int_delta(a, b, "wdt_events"),
        "rec_ok_delta": _int_delta(a, b, "recovery_ok"),
        "rec_fail_delta": _int_delta(a, b, "recovery_fail"),
        "last_wdt_core": a.get("last_wdt_core"),
        "core_wdt_deltas": [
            _int_delta(a, b, f"core{i}_wdt") for i in range(8)
        ],
    }


def decide_b6_fault(
    before,
    after,
    target_hart,
    elapsed_s,
    timeout_s=15.0,
    bypass_observed=False,
    recovery_observed=False,
):
    """B6 decision table: PASS_BYPASS / PASS_WDT / PARTIAL / FAIL / PENDING."""
    b_ndbg = before.get("ndbg") or {}
    a_ndbg = after.get("ndbg") or {}
    st = _b6_stats(before, after)
    violations = []

    if st["rec_fail_delta"] > 0:
        violations.append(f"recovery_fail_delta:{st['rec_fail_delta']}")

    other_beats_ok = True
    other_traps_ok = True
    if a_ndbg.get("present") and b_ndbg.get("present"):
        b_cores = {c["hart"]: c for c in b_ndbg.get("cores", [])}
        a_cores = {c["hart"]: c for c in a_ndbg.get("cores", [])}
        for hart, ac in sorted(a_cores.items()):
            if hart == target_hart:
                continue
            bc = b_cores.get(hart)
            if not bc:
                other_beats_ok = False
                continue
            if ac.get("beat", 0) <= bc.get("beat", 0):
                other_beats_ok = False
                violations.append(f"other_hart_beat_stalled:{hart}")
            if ac.get("traps", 0) > bc.get("traps", 0):
                other_traps_ok = False
                violations.append(f"other_hart_traps:{hart}")
    elif a_ndbg.get("present") and not b_ndbg.get("present"):
        violations.append("ndbg_appeared_after_fault")

    b_faults = set((before.get("dmesg") or {}).get("fault_lines", []))
    new_faults = [
        line
        for line in (after.get("dmesg") or {}).get("fault_lines", [])
        if line not in b_faults
    ]
    for line in new_faults:
        violations.append("dmesg_fault:" + line[:120])

    max_temp = (after.get("thermal") or {}).get("max_temp_c")
    if isinstance(max_temp, (int, float)) and max_temp >= 90.0:
        violations.append(f"thermal:{max_temp:.1f}C")

    detail = {
        "target_hart": target_hart,
        "wdt_delta": st["wdt_delta"],
        "recovery_ok_delta": st["rec_ok_delta"],
        "recovery_fail_delta": st["rec_fail_delta"],
        "core_wdt_delta": st["core_wdt_deltas"][target_hart]
        if 0 <= target_hart < 8
        else 0,
        "last_wdt_core": st["last_wdt_core"],
        "other_hart_beats_advancing": other_beats_ok,
        "other_hart_traps_clean": other_traps_ok,
        "bypass_observed": bool(bypass_observed),
        "elapsed_s": elapsed_s,
    }

    if violations:
        return {
            "status": "FAIL",
            "reason_code": "health_violation",
            "reason": "; ".join(violations),
            "detail": detail,
        }

    target_loop = None
    if a_ndbg.get("present"):
        for core in a_ndbg.get("cores", []):
            if core.get("hart") == target_hart:
                target_loop = core.get("loop")
                break
    bypass_seen = bool(bypass_observed) or target_loop in ("BYPS", "BYP")
    if bypass_seen and other_beats_ok:
        detail["target_loop"] = target_loop
        return {
            "status": "PASS_BYPASS",
            "reason_code": None,
            "reason": "target hart parked in BYPASS, remaining harts healthy",
            "detail": detail,
        }

    core_delta = detail["core_wdt_delta"]
    wdt_dmesg = any(
        int(c) == target_hart and c not in (before.get("dmesg") or {}).get("wdt_triggered_cores", [])
        for c in (after.get("dmesg") or {}).get("wdt_triggered_cores", [])
    )
    if st["wdt_delta"] > 0 or core_delta > 0:
        if (
            core_delta >= 1
            and st["last_wdt_core"] == target_hart
            and st["rec_ok_delta"] >= 1
            and (recovery_observed or wdt_dmesg)
        ):
            return {
                "status": "PASS_WDT",
                "reason_code": None,
                "reason": "target hart WDT attributed and cluster recovery observed",
                "detail": detail,
            }
        if st["rec_ok_delta"] >= 1 and core_delta == 0:
            return {
                "status": "PARTIAL",
                "reason_code": "attribution_missing",
                "reason": "cluster reloaded but core[h]_wdt did not increment",
                "detail": detail,
            }
        if elapsed_s >= timeout_s:
            return {
                "status": "FAIL",
                "reason_code": "recovery_not_observed",
                "reason": "WDT observed but recovery not completed within timeout",
                "detail": detail,
            }
        return {
            "status": "PENDING",
            "reason_code": "awaiting_recovery",
            "reason": "WDT observed, waiting for recovery",
            "detail": detail,
        }

    if st["rec_ok_delta"] >= 1:
        return {
            "status": "PARTIAL",
            "reason_code": "attribution_missing",
            "reason": "cluster reloaded but no core[h]_wdt counter",
            "detail": detail,
        }
    if elapsed_s >= timeout_s:
        return {
            "status": "FAIL",
            "reason_code": "recovery_not_observed",
            "reason": "no bypass/WDT/recovery within timeout",
            "detail": detail,
        }
    return {
        "status": "PENDING",
        "reason_code": "awaiting_fault_observation",
        "reason": "waiting for bypass or WDT",
        "detail": detail,
    }


def evaluate_busy_probe(second_reload, ndbg_during, final_health_ok=True):
    text = ""
    if isinstance(second_reload, dict):
        text = (str(second_reload.get("stdout", "")) + " " + str(second_reload.get("stderr", ""))).lower()
    ndbg_text = ""
    if isinstance(ndbg_during, dict):
        ndbg_text = (str(ndbg_during.get("stdout", "")) + " " + str(ndbg_during.get("stderr", ""))).lower()
    combined = text + " " + ndbg_text
    busy = any(
        token in combined
        for token in ("-ebusy", "device or resource busy", "resource busy", "busy")
    )
    if not final_health_ok:
        return {"status": "FAIL", "reason_code": "health_violation"}
    if busy:
        return {"status": "PASS_BUSY_GUARD", "reason_code": None}
    return {"status": "PARTIAL", "reason_code": "no_busy_probe"}


# ---------------------------------------------------------------------------
# Planning / skip matrix
# ---------------------------------------------------------------------------


def probe_host_tools(which=shutil.which):
    return {name: {"present": bool(which(name)), "path": which(name)} for name in HOST_TOOLS}


def default_capabilities(which=shutil.which, topology=None):
    return {
        "host_tools": probe_host_tools(which),
        "dut": {},
        "features": {},
        "topology": topology,
    }


def make_skip(reason_code, reason, required, probe, runbook, resume_cmd, evidence=None):
    return {
        "reason_code": reason_code,
        "reason": reason,
        "required": list(required),
        "probe": probe,
        "runbook": list(runbook),
        "resume_cmd": resume_cmd,
        "evidence": list(evidence or []),
    }


B2_B5_RUNBOOK = [
    "1. RAM-only 启动 initramfs（禁止写入 Flash），将 en7581_MT7996_npu_{rv32,data}.bin 原子推送（*.tmp && mv）到 /lib/firmware/airoha/ 并校验 SHA-256",
    "2. echo 1 > /sys/kernel/debug/airoha_npu/reload；确认 NPU fw version: 7.8 且 recovery_fail: 0",
    "3. 启用 2.4G/5G/6G + mlo0（SSID=OpenWrt-MLO，WPA3-SAE，占位 key），wifi reload",
    "4. Wi-Fi 7 客户端连接 OpenWrt-MLO（静态 IPv4 192.168.1.50/24，gw 192.168.1.1），确认 iw dev ap-mld0 station dump 显示有效 MLO links",
    "5. 客户端与有线 LAN 主机（192.168.1.2）之间运行双向多流 iperf3 >= 60s",
    "6. 验收：0 traps、0 WDT、0 PCIe AER/CmpltTO、token_info 回到空闲基线、MLO links 活跃；流量中/后各做一次 reload 且 recovery_fail=0、客户端恢复流量",
]


def _wifi7_skip(gate, resume_cmd, reason_code, reason, probe):
    return make_skip(
        reason_code,
        reason,
        [
            "Wi-Fi 7 (MLO-capable) client with SSH or wired control",
            "DUT RAM-only initramfs boot with mt7996e tri-band AP + mlo0",
            "iperf3 on client and wired LAN host",
        ],
        probe,
        B2_B5_RUNBOOK,
        resume_cmd,
        ["tools/npu-re/PHASE2_EAGLE_STATUS.md#4-Gate-5B-Runbook"],
    )


ALL_CASE_IDS = {case_id for cases in GATE_CASES.values() for case_id, _ in cases}


def parse_gates(gates):
    """Normalize --gates (comma string or iterable) and reject unknown names."""
    if gates is None:
        items = list(GATE_CASES)
    elif isinstance(gates, str):
        items = [part.strip().upper() for part in gates.split(",") if part.strip()]
    else:
        items = [str(part).strip().upper() for part in gates if str(part).strip()]
    if not items:
        raise GuardError("no_gates_selected")
    unknown = [gate for gate in items if gate not in GATE_CASES]
    if unknown:
        raise GuardError("unknown_gate:" + ",".join(unknown))
    out = []
    for gate in items:
        if gate not in out:
            out.append(gate)
    return out


def parse_cases(cases):
    """Normalize --cases (comma string or iterable) and reject unknown names."""
    if cases in (None, ""):
        return set()
    if isinstance(cases, str):
        items = [part.strip().upper() for part in cases.split(",") if part.strip()]
    else:
        items = [str(part).strip().upper() for part in cases if str(part).strip()]
    unknown = [case for case in items if case not in ALL_CASE_IDS]
    if unknown:
        raise GuardError("unknown_case:" + ",".join(unknown))
    return set(items)


def _iperf_skip(gate, case_id, resume_cmd):
    return make_skip(
        "missing_host_tool:iperf3",
        "host iperf3 not found via command -v/which",
        ["iperf3 on host or DUT"],
        "command -v iperf3",
        [
            "在宿主机或 DUT 安装 iperf3（由操作者执行，框架不自动装包）",
            "重新运行 preflight 并确认 dut.iperf3 或 host iperf3 可用",
            f"恢复命令：{resume_cmd}",
        ],
        resume_cmd,
    )


def skip_for_case(gate, case_id, caps, wifi7_client, allow_wifi7, fault_fixture, resume_cmd):
    host_tools = (caps or {}).get("host_tools") or {}
    dut = (caps or {}).get("dut") or {}
    features = (caps or {}).get("features") or {}
    topology = (caps or {}).get("topology")
    has_iperf = bool((host_tools.get("iperf3") or {}).get("present")) or bool(dut.get("iperf3"))

    if gate in ("B2", "B5"):
        if not wifi7_client:
            return _wifi7_skip(
                gate,
                resume_cmd,
                "wifi7_client_required",
                "no Wi-Fi 7 MLO client endpoint supplied; B2/B5 depend on a Wi-Fi 7 client",
                'test -n "$WIFI7_CLIENT" && ssh ... true',
            )
        if not allow_wifi7:
            return _wifi7_skip(
                gate,
                resume_cmd,
                "wifi7_client_not_confirmed",
                "wifi7 client supplied but --allow-wifi7 not set; operator confirmation required",
                "test -n \"$WIFI7_CLIENT\" && grep -q -- --allow-wifi7 <<< \"$*\"",
            )
        if not has_iperf:
            return _iperf_skip(gate, case_id, resume_cmd)
        return None

    if gate == "B1":
        if case_id in ("B1.0", "B1.5"):
            return None
        if not has_iperf:
            return _iperf_skip(gate, case_id, resume_cmd)
        return None

    if gate == "B3":
        if case_id == "B3.0":
            if not topology:
                return make_skip(
                    "unsupported_topology",
                    "no wired test topology configured (--topology)",
                    ["wired test topology or test netns"],
                    "ip -br link",
                    ["配置 --topology local|lan-wan 与有线测试端点", "重新运行 preflight"],
                    resume_cmd,
                )
            return None
        if case_id == "B3.3":
            if not features.get("l4s_telemetry"):
                return make_skip(
                    "no_telemetry",
                    "no NC_L4S_* runtime telemetry channel (requires b4_telemetry_v1 test patch)",
                    ["optional b4_telemetry_v1 debugfs telemetry"],
                    "test -r /sys/kernel/debug/airoha_npu/telemetry",
                    ["可选用独立测试补丁暴露 L4S/tunnel 计数", "无遥测时 B3.1/B3.2 仍可执行并标 PARTIAL"],
                    resume_cmd,
                )
            if not has_iperf:
                return _iperf_skip(gate, case_id, resume_cmd)
            return None
        if not has_iperf:
            return _iperf_skip(gate, case_id, resume_cmd)
        if not topology:
            return make_skip(
                "unsupported_topology",
                "no wired test topology configured (--topology)",
                ["wired test topology or test netns"],
                "ip -br link",
                ["配置 --topology local|lan-wan 与有线测试端点", "重新运行 preflight"],
                resume_cmd,
            )
        if case_id == "B3.2" and not features.get("ecn"):
            return make_skip(
                "feature_unavailable:ecn",
                "host tc ecn/qdisc marking unavailable and DUT L4S hook not detected",
                ["host tc netem/ecn", "or DUT L4S host hook"],
                "tc qdisc help 2>&1 | grep -i netem",
                ["安装/启用支持 ECN 的 tc qdisc，或确认 DUT L4S 开关存在"],
                resume_cmd,
            )
        return None

    if gate == "B4":
        if case_id == "B4.0":
            return None
        if not has_iperf:
            return _iperf_skip(gate, case_id, resume_cmd)
        if not topology:
            return make_skip(
                "unsupported_topology",
                "no wired LAN-WAN topology configured",
                ["wired LAN-WAN forwarding topology"],
                "ip -br link",
                ["配置 --topology lan-wan 及两个有线端点", "重新运行 preflight"],
                resume_cmd,
            )
        if case_id in ("B4.2", "B4.3") and not features.get("tunnel"):
            return make_skip(
                "feature_unavailable:tunnel",
                "DUT tunnel tooling/kernel support not detected",
                ["tunnel config support (vxlan/sr6) on DUT"],
                "ip link help vxlan",
                ["在 DUT 上确认 ip link help vxlan 与隧道转发能力"],
                resume_cmd,
            )
        return None

    if gate == "B6":
        if case_id == "B6.2":
            # B6.2 availability (fault_inject node / w3_fault_inject state) is
            # probed per arm at execution time; stock arms skip explicitly.
            return None
        if case_id == "B6.1":
            if not has_iperf:
                return _iperf_skip(gate, case_id, resume_cmd)
            if not topology:
                return make_skip(
                    "unsupported_topology",
                    "no wired traffic topology for mid-traffic reload",
                    ["wired traffic topology + iperf3"],
                    "ip -br link",
                    ["配置 --topology lan-wan 与有线端点", "重新运行 preflight"],
                    resume_cmd,
                )
            return None
        return None

    if gate == "B7":
        if case_id == "B7.0":
            return None
        feature_map = {
            "B7.1": ("wireguard", "WireGuard tooling/module unavailable"),
            "B7.2": ("soe", "SOE crypto offload capability unavailable"),
            "B7.3": ("dae", "dae binary or eBPF support unavailable"),
        }
        feat, msg = feature_map[case_id]
        if not features.get(feat):
            return make_skip(
                f"feature_unavailable:{feat}",
                msg,
                [f"DUT {feat} capability"],
                f"ssh DUT 'command -v {feat}'",
                [f"在 DUT 上确认 {feat} 能力后重跑", "无能力时保持结构化 SKIP，不伪造结果"],
                resume_cmd,
            )
        if not has_iperf:
            return _iperf_skip(gate, case_id, resume_cmd)
        if not topology:
            return make_skip(
                "unsupported_topology",
                "no wired topology for B7 regression",
                ["wired topology"],
                "ip -br link",
                ["配置 --topology lan-wan 与有线端点"],
                resume_cmd,
            )
        return None
    return make_skip("unknown_gate", f"unknown gate {gate}", [], "n/a", [], resume_cmd)


def build_measurement_order(repeats=3, seed=1710, arms=("A", "B")):
    base = []
    for r in range(max(1, int(repeats))):
        base.extend(arms if r % 2 == 0 else tuple(reversed(arms)))
    blocks = [base[i : i + 4] for i in range(0, len(base), 4)]
    rng = random.Random(seed)
    rng.shuffle(blocks)
    return [item for block in blocks for item in block]


def build_plan(
    gates=None,
    cases=None,
    arm_a="stock",
    arm_b="eagle",
    repeats=3,
    seed=1710,
    caps=None,
    wifi7_client=None,
    allow_wifi7=False,
    fault_fixture=False,
    resume_cmd=None,
    manifest_arms=None,
):
    caps = caps if caps is not None else default_capabilities()
    gates = parse_gates(gates)
    selected_cases = parse_cases(cases)
    try:
        repeats = int(repeats)
    except (TypeError, ValueError) as exc:
        raise GuardError(f"repeats_invalid:{repeats!r}") from exc
    if repeats < 1:
        raise GuardError(f"repeats_invalid:{repeats}")
    if not isinstance(arm_a, str) or not isinstance(arm_b, str) or not arm_a or not arm_b:
        raise GuardError("arm_names_invalid")
    if arm_a == arm_b:
        raise GuardError("arms_identical")
    resume_cmd = resume_cmd or "python3 tools/npu-re/bench_b1_b7.py run --gates " + ",".join(gates)
    order = build_measurement_order(repeats, seed)
    plan_cells = []
    work = []
    for gate in gates:
        for case_id, kind in GATE_CASES[gate]:
            if selected_cases and case_id not in selected_cases:
                continue
            skip = skip_for_case(
                gate, case_id, caps, wifi7_client, allow_wifi7, fault_fixture, resume_cmd
            )
            entry = {
                "gate": gate,
                "case": case_id,
                "kind": kind,
                "arms": [arm_a, arm_b],
                "repeats": int(repeats),
                "status": "SKIP" if skip else "PENDING",
                "skip": skip,
            }
            plan_cells.append(entry)
            if skip:
                work.append(
                    {
                        "gate": gate,
                        "case": case_id,
                        "arm": "n/a",
                        "repeat": 0,
                        "status": "SKIP",
                        "skip": skip,
                    }
                )
            else:
                # ``order`` already contains exactly repeats A/B pairs
                # (2*repeats slots); each consecutive pair is one repeat.
                for idx, slot in enumerate(order):
                    arm = arm_a if slot == "A" else arm_b
                    work.append(
                        {
                            "gate": gate,
                            "case": case_id,
                            "arm": arm,
                            "repeat": idx // 2,
                            "slot": slot,
                            "status": "PENDING",
                            "skip": None,
                        }
                    )
    return {
        "schema": PLAN_SCHEMA,
        "gates": gates,
        "arm_a": arm_a,
        "arm_b": arm_b,
        "repeats": repeats,
        "seed": seed,
        "order": order,
        "manifest_arms": manifest_arms or {},
        "cells": plan_cells,
        "work": work,
    }


# ---------------------------------------------------------------------------
# Statistics / thresholds
# ---------------------------------------------------------------------------


def median(values):
    vals = [float(v) for v in values if v is not None]
    return statistics.median(vals) if vals else None


def bootstrap_ci(values, resamples=5000, seed=1710, alpha=0.05):
    vals = [float(v) for v in values if v is not None]
    if not vals:
        return None
    rng = random.Random(seed)
    means = []
    for _ in range(int(resamples)):
        sample = [rng.choice(vals) for _ in range(len(vals))]
        means.append(sum(sample) / len(sample))
    means.sort()
    lo_idx = max(0, int((alpha / 2.0) * resamples))
    hi_idx = min(resamples - 1, int((1.0 - alpha / 2.0) * resamples))
    return [means[lo_idx], means[hi_idx]]


DEFAULT_THRESHOLDS = {
    "max_throughput_drop_pct": 5.0,
    "max_cpu_delta_pp": 2.0,
    "max_p99_rel_increase": 0.20,
    "max_p99_abs_increase_ms": 5.0,
    "max_loss_delta_pp": 0.1,
}


def evaluate_thresholds(baseline, candidate, thresholds=None):
    th = dict(DEFAULT_THRESHOLDS)
    th.update(thresholds or {})
    baseline = baseline or {}
    candidate = candidate or {}
    checks = {}
    eps = 1e-9
    base_tp = baseline.get("bits_per_second")
    cand_tp = candidate.get("bits_per_second")
    if base_tp is None or cand_tp is None:
        checks["throughput"] = {
            "pass": False,
            "missing": True,
            "allowed_pct": th["max_throughput_drop_pct"],
        }
    elif not isinstance(base_tp, (int, float)) or not isinstance(cand_tp, (int, float)) \
            or base_tp <= 0 or cand_tp <= 0:
        checks["throughput"] = {
            "pass": False,
            "reason": "non_positive_throughput",
            "allowed_pct": th["max_throughput_drop_pct"],
        }
    else:
        drop_pct = (base_tp - cand_tp) / base_tp * 100.0
        checks["throughput"] = {
            "pass": drop_pct <= th["max_throughput_drop_pct"] + eps,
            "drop_pct": drop_pct,
            "allowed_pct": th["max_throughput_drop_pct"],
        }
    for key in ("host_cpu_pct", "dut_cpu_pct"):
        if isinstance(baseline.get(key), (int, float)) and \
                isinstance(candidate.get(key), (int, float)):
            delta = candidate[key] - baseline[key]
            checks[key] = {
                "pass": delta <= th["max_cpu_delta_pp"] + eps,
                "delta_pp": delta,
                "allowed_pp": th["max_cpu_delta_pp"],
            }
    if isinstance(baseline.get("rtt_p99_ms"), (int, float)) and \
            isinstance(candidate.get("rtt_p99_ms"), (int, float)):
        base = baseline["rtt_p99_ms"]
        delta = candidate["rtt_p99_ms"] - base
        allowed = max(base * th["max_p99_rel_increase"], th["max_p99_abs_increase_ms"])
        checks["rtt_p99_ms"] = {
            "pass": delta <= allowed + eps,
            "delta_ms": delta,
            "allowed_ms": allowed,
        }
    if isinstance(baseline.get("loss_pct"), (int, float)) and \
            isinstance(candidate.get("loss_pct"), (int, float)):
        delta = candidate["loss_pct"] - baseline["loss_pct"]
        checks["loss_pct"] = {
            "pass": delta <= th["max_loss_delta_pp"] + eps,
            "delta_pp": delta,
            "allowed_pp": th["max_loss_delta_pp"],
        }
    return {"pass": bool(checks) and all(c["pass"] for c in checks.values()), "checks": checks}


# ---------------------------------------------------------------------------
# Arm manifest / firmware manager / transports
# ---------------------------------------------------------------------------


def load_manifest(path, workspace_root=None):
    p = assert_workspace(path, workspace_root)
    if not p.is_file():
        raise GuardError(f"manifest missing: {p}")
    try:
        data = json.loads(p.read_text(encoding="utf-8"))
    except ValueError as exc:
        raise GuardError(f"manifest invalid json: {exc}") from exc
    if data.get("schema") != ARMS_SCHEMA:
        raise GuardError(f"manifest schema mismatch: {data.get('schema')}")
    if not isinstance(data.get("arms"), dict):
        raise GuardError("manifest arms missing")
    return data


def validate_arm_files(arm_name, arm_spec, workspace_root=None):
    if not isinstance(arm_spec, dict):
        raise GuardError(f"arm {arm_name} metadata missing")
    out = {}
    for key in ("rv32", "data"):
        meta = arm_spec.get(key)
        if not isinstance(meta, dict):
            raise GuardError(f"arm {arm_name} missing {key}")
        path = assert_workspace(meta.get("path", ""), workspace_root)
        if not path.is_file():
            raise GuardError(f"arm_file_missing:{arm_name}:{key}")
        expected = str(meta.get("sha256", "")).lower()
        actual = sha256_file(path)
        if len(expected) != 64 or actual != expected:
            raise GuardError(f"manifest_sha_mismatch:{arm_name}:{key}")
        out[key] = {"path": path, "bytes": path.read_bytes(), "sha256": actual}
    return out


def validate_fault_fixture(arm_spec, workspace_root=None):
    fx = (arm_spec or {}).get("fault_fixture")
    if not fx:
        return None
    if not isinstance(fx, dict) or fx.get("contract") != "b6_fault_v1":
        raise GuardError("fault_fixture_contract_invalid")
    if len(str(fx.get("sha256", ""))) != 64:
        raise GuardError("fault_fixture_sha_missing")
    if fx.get("path"):
        p = assert_workspace(fx["path"], workspace_root)
        if not p.is_file() or sha256_file(p) != str(fx["sha256"]).lower():
            raise GuardError("fault_fixture_sha_mismatch")
    return fx


class CommandResult:
    def __init__(self, argv, returncode, stdout, stderr, duration_s=0.0):
        self.argv = argv
        self.returncode = returncode
        self.stdout = stdout
        self.stderr = stderr
        self.duration_s = duration_s

    def as_dict(self):
        return {
            "argv": self.argv,
            "returncode": self.returncode,
            "stdout": self.stdout,
            "stderr": self.stderr,
            "duration_s": self.duration_s,
        }


class LocalRunner:
    def run(self, argv, timeout=30):
        t0 = time.monotonic()
        try:
            proc = subprocess.run(
                argv, capture_output=True, text=True, errors="replace", timeout=timeout
            )
            return CommandResult(argv, proc.returncode, proc.stdout, proc.stderr, time.monotonic() - t0)
        except (OSError, subprocess.TimeoutExpired) as exc:
            return CommandResult(argv, 127, "", str(exc), time.monotonic() - t0)


class SshTransport:
    """Read-only by default; only FirmwareManager writes allowlisted firmware tmp files."""

    def __init__(self, host, runner=None, base_ssh_opts=None, timeout=15):
        if not re.fullmatch(r"[A-Za-z0-9_.:@-]{1,128}", host):
            raise GuardError(f"invalid dut host: {host!r}")
        self.host = host
        self.runner = runner or LocalRunner()
        self.ssh_opts = list(base_ssh_opts or ["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"])
        self.log = []
        self.timeout = timeout

    def _argv(self, cmd):
        return ["ssh", *self.ssh_opts, self.host, cmd]

    def run(self, cmd, timeout=None):
        check_remote_command(cmd)
        argv = self._argv(cmd)
        t0 = time.monotonic()
        try:
            proc = subprocess.run(
                argv, capture_output=True, text=True, errors="replace",
                timeout=timeout or self.timeout
            )
            res = CommandResult(argv, proc.returncode, proc.stdout, proc.stderr, time.monotonic() - t0)
        except (OSError, subprocess.TimeoutExpired) as exc:
            res = CommandResult(argv, 127, "", str(exc), time.monotonic() - t0)
        self.log.append(res)
        return res

    def read_remote_file(self, remote_path, timeout=None):
        if not remote_path.startswith((FIRMWARE_DIR + "/", "/tmp/")):
            raise GuardError(f"remote read path forbidden: {remote_path}")
        cmd = f"cat {remote_path}"
        check_remote_command(cmd)
        try:
            proc = subprocess.run(
                self._argv(cmd), capture_output=True, timeout=timeout or self.timeout
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise GuardError(f"remote read failed: {exc}") from exc
        if proc.returncode != 0:
            raise GuardError(f"remote read failed rc={proc.returncode}: {remote_path}")
        return proc.stdout

    def write_remote_file(self, remote_path, data, timeout=None):
        assert_remote_write_path(remote_path)
        cmd = f"cat > {remote_path}"
        check_remote_command(cmd)
        try:
            proc = subprocess.run(
                self._argv(cmd),
                input=data,
                capture_output=True,
                timeout=timeout or self.timeout,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise GuardError(f"remote write failed: {exc}") from exc
        if proc.returncode != 0:
            raise GuardError(f"remote write failed rc={proc.returncode}: {remote_path}")


class FirmwareManager:
    """Backup -> atomic .tmp push -> device sha256 -> mv -> reload, restore on failure."""

    def __init__(self, transport, arm_name, arm_files, backup_dir, workspace_root=None):
        self.transport = transport
        self.arm_name = arm_name
        self.files = arm_files
        self.backup_dir = assert_workspace(backup_dir, workspace_root)
        self.workspace_root = workspace_root
        self.actions = []
        self.backup_data = {}

    def backup_current(self):
        self.backup_dir.mkdir(parents=True, exist_ok=True)
        for key, fname in (("rv32", FW_RV32), ("data", FW_DATA)):
            remote = f"{FIRMWARE_DIR}/{fname}"
            data = self.transport.read_remote_file(remote)
            self.backup_data[remote] = data
            local = self.backup_dir / f"{self.arm_name}-{fname}"
            local = assert_workspace(local, self.workspace_root)
            local.write_bytes(data)
            self.actions.append("backup:" + remote)

    def _push_one(self, remote, data, expected_sha, action_prefix):
        tmp = remote + ".tmp"
        assert_remote_write_path(tmp)
        self.transport.write_remote_file(tmp, data)
        self.actions.append(f"write_tmp:{tmp}")
        res = self.transport.run(f"sha256sum {tmp}")
        self.actions.append(f"sha256:{tmp}")
        if expected_sha.lower() not in (res.stdout or "").lower():
            raise GuardError(f"device_sha_mismatch:{action_prefix}:{tmp}")
        res_mv = self.transport.run(f"mv {tmp} {remote}")
        self.actions.append(f"mv:{tmp}->{remote}")
        if res_mv.returncode != 0:
            raise GuardError(f"device_mv_failed:{remote}")
        res_verify = self.transport.run(f"sha256sum {remote}")
        self.actions.append(f"verify:{remote}")
        if expected_sha.lower() not in (res_verify.stdout or "").lower():
            raise GuardError(f"device_sha_mismatch_after_move:{remote}")

    def push_arm(self, reload_cmd=RELOAD_CMD):
        if not self.backup_data:
            self.backup_current()
        for key, fname in (("rv32", FW_RV32), ("data", FW_DATA)):
            remote = f"{FIRMWARE_DIR}/{fname}"
            self._push_one(remote, self.files[key]["bytes"], self.files[key]["sha256"], self.arm_name)
        res = self.transport.run(reload_cmd)
        self.actions.append("reload:" + self.arm_name)
        if res.returncode != 0:
            raise GuardError("reload_failed")
        return list(self.actions)

    def switch_arm(self, arm_name, arm_files, reload_cmd=RELOAD_CMD):
        self.arm_name = arm_name
        self.files = arm_files
        return self.push_arm(reload_cmd=reload_cmd)

    def restore(self, reload_cmd=RELOAD_CMD):
        if not self.backup_data:
            # Nothing was ever pushed, so there is nothing to restore.
            return list(self.actions)
        for remote, data in self.backup_data.items():
            self._push_one(remote, data, sha256_bytes(data), "restore")
        res = self.transport.run(reload_cmd)
        self.actions.append("restore_reload")
        if res.returncode != 0:
            raise GuardError("restore_reload_failed")
        return list(self.actions)


# ---------------------------------------------------------------------------
# Results / report / resume
# ---------------------------------------------------------------------------


def validate_skip(skip):
    if not isinstance(skip, dict):
        raise GuardError("skip object missing")
    for field in SKIP_FIELDS:
        if field not in skip:
            raise GuardError(f"skip.{field} missing")
    if not isinstance(skip["runbook"], list) or not skip["runbook"]:
        raise GuardError("skip.runbook must be non-empty list")
    if not isinstance(skip["required"], list):
        raise GuardError("skip.required must be list")


def validate_cell(cell):
    required = (
        "schema",
        "gate",
        "case",
        "arm",
        "repeat",
        "status",
        "reason_code",
        "reason",
        "measurements",
        "baseline",
        "thresholds",
        "health",
        "telemetry_degraded",
        "evidence",
        "skip",
    )
    for key in required:
        if key not in cell:
            raise GuardError(f"cell missing field {key}")
    if cell["schema"] != SCHEMA:
        raise GuardError("cell schema mismatch")
    if cell["status"] not in VALID_STATUSES:
        raise GuardError(f"invalid status {cell['status']}")
    if cell["status"] == "SKIP":
        validate_skip(cell["skip"])
        if cell["reason_code"] != cell["skip"]["reason_code"]:
            raise GuardError("SKIP reason_code must match skip.reason_code")
    if not isinstance(cell["evidence"], list):
        raise GuardError("evidence must be list")
    return cell


def make_cell(
    gate,
    case,
    arm,
    repeat,
    status,
    reason_code=None,
    reason=None,
    measurements=None,
    baseline=None,
    thresholds=None,
    health=None,
    telemetry_degraded=False,
    evidence=None,
    skip=None,
):
    cell = {
        "schema": SCHEMA,
        "gate": gate,
        "case": case,
        "arm": arm,
        "repeat": repeat,
        "status": status,
        "reason_code": reason_code,
        "reason": reason,
        "measurements": measurements or {},
        "baseline": baseline or {},
        "thresholds": thresholds or {},
        "health": health or {},
        "telemetry_degraded": bool(telemetry_degraded),
        "evidence": list(evidence or []),
        "skip": skip,
    }
    if status == "SKIP" and skip:
        cell["reason_code"] = skip.get("reason_code")
        cell["reason"] = skip.get("reason")
    return validate_cell(cell)


def exit_code_for_cells(cells):
    for cell in cells:
        if cell.get("status") in ("FAIL", "ERROR"):
            return 1
    return 0


EXIT_CODES = {
    "all_pass_or_skip": 0,
    "any_fail": 1,
    "preflight_blocked": 2,
    "aborted": 3,
}


def atomic_write_json(path, obj, workspace_root=None):
    p = assert_workspace(path, workspace_root)
    p.parent.mkdir(parents=True, exist_ok=True)
    tmp = p.with_name(p.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(tmp, p)
    return p


def generate_report(cells, meta, out_dir, workspace_root=None):
    out_dir = assert_workspace(out_dir, workspace_root)
    out_dir.mkdir(parents=True, exist_ok=True)
    for cell in cells:
        validate_cell(cell)
    counts = {}
    for cell in cells:
        counts[cell["status"]] = counts.get(cell["status"], 0) + 1
    summary = {
        "schema": SCHEMA,
        "generated_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "meta": meta,
        "counts": counts,
        "exit_code": exit_code_for_cells(cells),
        "cells": cells,
    }
    atomic_write_json(out_dir / "summary.json", summary, workspace_root)
    lines = [
        "# AN7581 NPU B1-B7 Benchmark Report",
        "",
        f"- generated_utc: {summary['generated_utc']}",
        f"- exit_code: {summary['exit_code']}",
        f"- counts: {json.dumps(counts, ensure_ascii=False, sort_keys=True)}",
        "",
        "| Gate | Case | Arm | Repeat | Status | Reason | Evidence |",
        "|---|---|---|---:|---|---|---|",
    ]
    for cell in cells:
        reason = cell.get("reason_code") or cell.get("reason") or ""
        evidence = ", ".join(cell.get("evidence") or [])
        lines.append(
            f"| {cell['gate']} | {cell['case']} | {cell['arm']} | {cell['repeat']} | "
            f"{cell['status']} | {str(reason).replace('|', '/')} | {evidence.replace('|', '/')} |"
        )
    skipped = [c for c in cells if c["status"] == "SKIP"]
    if skipped:
        lines += ["", "## Structured SKIP Runbooks", ""]
        seen = set()
        for cell in skipped:
            skip = cell["skip"]
            if skip["reason_code"] in seen:
                continue
            seen.add(skip["reason_code"])
            lines.append(f"### {cell['gate']} {cell['case']} — {skip['reason_code']}")
            lines.append("")
            lines.append(skip["reason"])
            lines.append("")
            lines.append(f"- required: {', '.join(skip['required'])}")
            lines.append(f"- probe: `{skip['probe']}`")
            for step in skip["runbook"]:
                lines.append(f"- {step}")
            lines.append(f"- resume_cmd: `{skip['resume_cmd']}`")
            lines.append("")
    (out_dir / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return summary


class ResultStore:
    def __init__(self, run_dir, workspace_root=None):
        self.workspace_root = workspace_root
        self.run_dir = assert_workspace(run_dir, workspace_root)

    def write_json(self, relpath, obj):
        return atomic_write_json(self.run_dir / relpath, obj, self.workspace_root)

    def write_text(self, relpath, text):
        p = assert_workspace(self.run_dir / relpath, self.workspace_root)
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
        return p


def git_short_rev(workspace_root=None):
    root = assert_workspace(workspace_root or ROOT, workspace_root)
    try:
        proc = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--short", "HEAD"],
            capture_output=True,
            text=True,
            timeout=5,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return proc.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        pass
    return "nogit"


def make_run_id(workspace_root=None, config=None):
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    rev = git_short_rev(workspace_root)
    cfg_hash = hashlib.sha256(
        json.dumps(config or {}, sort_keys=True, ensure_ascii=False).encode()
    ).hexdigest()[:8]
    return f"{stamp}-{rev}-{cfg_hash}"


def config_hash(config):
    return hashlib.sha256(
        json.dumps(config or {}, sort_keys=True, ensure_ascii=False).encode()
    ).hexdigest()


def filter_resume(work_cells, summary_path, manifest_hash, config_hash_value, workspace_root=None):
    """Skip completed PASS/SKIP cells only when manifest/config hashes still match."""
    p = assert_workspace(summary_path, workspace_root)
    if not p.is_file():
        return list(work_cells), []
    try:
        summary = json.loads(p.read_text(encoding="utf-8"))
    except ValueError:
        return list(work_cells), []
    meta = summary.get("meta") or {}
    if meta.get("manifest_hash") != manifest_hash or meta.get("config_hash") != config_hash_value:
        return list(work_cells), []
    completed = {}
    for cell in summary.get("cells", []):
        key = (cell.get("gate"), cell.get("case"), cell.get("arm"), cell.get("repeat"))
        completed[key] = cell
    todo, skipped = [], []
    for cell in work_cells:
        key = (cell.get("gate"), cell.get("case"), cell.get("arm"), cell.get("repeat"))
        prior = completed.get(key)
        if prior and prior.get("status") in ("PASS", "SKIP"):
            skipped.append(prior)
        else:
            todo.append(cell)
    return todo, skipped


# ---------------------------------------------------------------------------
# Snapshots / simple traffic helpers
# ---------------------------------------------------------------------------


def collect_snapshot(transport, timeout=15):
    def _read(cmd):
        if transport is None:
            return ""
        try:
            res = transport.run(cmd, timeout=timeout)
        except Exception:  # noqa: BLE001 - telemetry must never crash the run
            return ""
        return res.stdout if res is not None and res.returncode == 0 else ""

    return snapshot_from_text(
        ndbg_text=_read(f"cat {DEBUG_ROOT}/ndbg"),
        stats_text=_read(f"cat {DEBUG_ROOT}/stats"),
        dmesg_text=_read("dmesg | tail -n 200"),
        token_text=_read(f"cat {TOKEN_INFO}"),
        thermal_text=_read(
            "for z in /sys/class/thermal/thermal_zone*; do echo $(cat $z/type):$(cat $z/temp); done"
        ),
        proc_stat_text=_read("cat /proc/stat"),
    )


class Iperf3Driver:
    """Run iperf3 -J locally or on the DUT through the transport."""

    def __init__(self, runner=None, which=shutil.which):
        self.runner = runner or LocalRunner()
        self.which = which

    def available_locally(self):
        return bool(self.which("iperf3"))

    def run_client(self, peer, duration=30, extra=None, transport=None):
        args = ["iperf3", "-c", str(peer), "-t", str(int(duration)), "-J"]
        args.extend(extra or [])
        cmd = " ".join(args)
        if transport is not None:
            res = transport.run(cmd, timeout=int(duration) + 15)
        else:
            res = self.runner.run(args, timeout=int(duration) + 15)
        parsed = parse_iperf3_json(res.stdout)
        parsed["returncode"] = res.returncode
        return parsed


class UdpEchoProbe:
    """Game-flow style UDP echo latency probe (100 B / 20 ms)."""

    def __init__(self, host, port=9999, timeout=0.5):
        self.host = host
        self.port = port
        self.timeout = timeout

    def run(self, count=500, interval_s=0.02):
        import socket

        rtts, lost = [], 0
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.settimeout(self.timeout)
        try:
            for i in range(int(count)):
                payload = b"XR1710G" + i.to_bytes(4, "big")
                t0 = time.monotonic()
                try:
                    sock.sendto(payload, (self.host, self.port))
                    sock.recvfrom(2048)
                    rtts.append((time.monotonic() - t0) * 1000.0)
                except OSError:
                    lost += 1
                time.sleep(interval_s)
        finally:
            sock.close()
        rtts_sorted = sorted(rtts)
        def _pct(p):
            if not rtts_sorted:
                return None
            idx = min(len(rtts_sorted) - 1, max(0, int(round((len(rtts_sorted) - 1) * p))))
            return rtts_sorted[idx]
        return {
            "rtt_p50_ms": _pct(0.50),
            "rtt_p95_ms": _pct(0.95),
            "rtt_p99_ms": _pct(0.99),
            "loss_pct": 100.0 * lost / max(1, int(count)),
        }


# ---------------------------------------------------------------------------
# HIL execution (only reached with explicit `run`, never on import/self-test)
# ---------------------------------------------------------------------------


def _record_cell(cells, **kwargs):
    cell = make_cell(**kwargs)
    cells.append(cell)
    return cell


def run_b6_idle_reload(transport, cell, options):
    before = collect_snapshot(transport)
    res = transport.run(RELOAD_CMD, timeout=options.get("reload_timeout_s", 20))
    time.sleep(options.get("settle_s", 0.5))
    after = collect_snapshot(transport)
    health = evaluate_health(before, after, temp_limit_c=options.get("temp_limit_c", 90.0))
    ok = (
        res.returncode == 0
        and health["ok"]
        and not health["telemetry_degraded"]
        and health["recovery_ok_delta"] >= 1
    )
    status = "PASS" if ok else "FAIL"
    if ok:
        reason = None
    elif res.returncode != 0:
        reason = "reload_failed"
    elif health["telemetry_degraded"]:
        reason = "telemetry_degraded"
    else:
        reason = "health_or_recovery_violation"
    return {
        "status": status,
        "reason_code": reason,
        "reason": "; ".join(health["violations"]) if health["violations"] else reason,
        "measurements": {
            "recovery_ms": (after.get("dmesg") or {}).get("reload_events", [{}])[-1].get("ms")
            if (after.get("dmesg") or {}).get("reload_events")
            else None,
            "firmware_version": (after.get("ndbg") or {}).get("version"),
        },
        "health": health,
        "telemetry_degraded": health["telemetry_degraded"],
        "evidence": [],
    }


HEALTH_ONLY_CASES = ("B1.0", "B1.5", "B3.0", "B3.3", "B4.0", "B7.0")

TRAFFIC_CASES = frozenset({
    ("B1", "B1.1"), ("B1", "B1.2"), ("B1", "B1.3"), ("B1", "B1.4"),
    ("B2", "B2.1"), ("B3", "B3.1"), ("B3", "B3.2"),
    ("B4", "B4.1"), ("B4", "B4.2"), ("B4", "B4.3"), ("B4", "B4.4"),
    ("B5", "B5.1"), ("B6", "B6.1"),
    ("B7", "B7.1"), ("B7", "B7.2"), ("B7", "B7.3"),
})


def _telemetry_ready(snapshot):
    ndbg = (snapshot or {}).get("ndbg") or {}
    stats = (snapshot or {}).get("stats") or {}
    return (
        bool(ndbg.get("present"))
        and not ndbg.get("parse_errors")
        and bool(stats.get("present"))
        and not stats.get("parse_errors")
    )


def run_b6_soak(transport, options):
    before = collect_snapshot(transport)
    soak_reloads = int(options.get("soak_reloads", 5))
    if soak_reloads <= 0:
        return {
            "status": "FAIL",
            "reason_code": "soak_reloads_invalid",
            "reason": f"soak_reloads must be > 0, got {soak_reloads}",
            "measurements": {"iterations": []},
            "health": {},
            "telemetry_degraded": not _telemetry_ready(before),
            "evidence": [],
        }
    if not _telemetry_ready(before):
        return {
            "status": "FAIL",
            "reason_code": "telemetry_degraded",
            "reason": "baseline telemetry missing or malformed before soak",
            "measurements": {"iterations": []},
            "health": {},
            "telemetry_degraded": True,
            "evidence": [],
        }
    base = before
    results = []
    ok = True
    telemetry_degraded = False
    for idx in range(soak_reloads):
        prev = base
        res = transport.run(RELOAD_CMD, timeout=options.get("reload_timeout_s", 20))
        time.sleep(options.get("settle_s", 0.5))
        after = collect_snapshot(transport)
        health = evaluate_health(prev, after, temp_limit_c=options.get("temp_limit_c", 90.0))
        reload_ms = None
        events = (after.get("dmesg") or {}).get("reload_events") or []
        prev_events = (prev.get("dmesg") or {}).get("reload_events") or []
        if events:
            reload_ms = events[-1].get("ms")
        new_event = len(events) > len(prev_events)
        recovery_ok = health["recovery_ok_delta"] >= 1
        step_telemetry = _telemetry_ready(after)
        telemetry_degraded = telemetry_degraded or health["telemetry_degraded"] or not step_telemetry
        step_ok = (
            res.returncode == 0
            and health["ok"]
            and step_telemetry
            and recovery_ok
            and new_event
        )
        ok = ok and step_ok
        results.append({
            "iteration": idx,
            "ok": step_ok,
            "reload_ms": reload_ms,
            "new_reload_event": new_event,
            "recovery_ok_delta": health["recovery_ok_delta"],
            "health": health,
        })
        base = after
    if ok and not results:
        ok = False
    if ok:
        reason_code = None
        reason = None
    elif telemetry_degraded:
        reason_code = "telemetry_degraded"
        reason = "soak telemetry missing or malformed"
    else:
        reason_code = "soak_step_failed"
        reason = "one or more soak reloads violated health/recovery invariants"
    return {
        "status": "PASS" if ok else "FAIL",
        "reason_code": reason_code,
        "reason": reason,
        "measurements": {"iterations": results},
        "health": results[-1]["health"] if results else {},
        "telemetry_degraded": telemetry_degraded,
        "evidence": [],
    }


def run_busy_guard(transport, options):
    import threading

    initial = collect_snapshot(transport)
    outputs = {}

    def _first():
        try:
            outputs["first"] = transport.run(
                RELOAD_CMD, timeout=options.get("reload_timeout_s", 20))
        except Exception as exc:  # noqa: BLE001
            outputs["first_exc"] = exc

    t = threading.Thread(target=_first)
    t.start()
    time.sleep(0.05)
    second = transport.run(RELOAD_CMD, timeout=5)
    during = transport.run(f"cat {DEBUG_ROOT}/ndbg", timeout=5)
    join_timeout = max(
        float(options.get("reload_timeout_s", 20)) + 5.0,
        float(
            options.get(
                "reload_resume_timeout_s",
                options.get("reload_resume_timeout", 0),
            )
            or 0
        ),
    )
    t.join(timeout=join_timeout)
    if t.is_alive():
        return {
            "status": "ERROR",
            "reason_code": "first_reload_timeout",
            "reason": "first reload thread did not finish within timeout",
            "measurements": {"second_reload_rc": second.returncode},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    if outputs.get("first_exc") is not None:
        exc = outputs["first_exc"]
        return {
            "status": "ERROR",
            "reason_code": "first_reload_exception",
            "reason": f"{type(exc).__name__}: {exc}",
            "measurements": {"second_reload_rc": second.returncode},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    first = outputs.get("first")
    if first is None:
        return {
            "status": "ERROR",
            "reason_code": "first_reload_missing",
            "reason": "first reload thread produced no result",
            "measurements": {"second_reload_rc": second.returncode},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    if first.returncode != 0:
        return {
            "status": "FAIL",
            "reason_code": "first_reload_failed",
            "reason": f"first reload returncode {first.returncode}",
            "measurements": {
                "first_reload_rc": first.returncode,
                "second_reload_rc": second.returncode,
            },
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    time.sleep(options.get("settle_s", 0.5))
    final = collect_snapshot(transport)
    health = evaluate_health(initial, final, temp_limit_c=options.get("temp_limit_c", 90.0))
    decision = evaluate_busy_probe(
        second.as_dict(), during.as_dict(),
        final_health_ok=health["ok"] and not health["telemetry_degraded"],
    )
    status_map = {"PASS_BUSY_GUARD": "PASS", "PARTIAL": "PARTIAL", "FAIL": "FAIL"}
    return {
        "status": status_map[decision["status"]],
        "reason_code": decision.get("reason_code"),
        "reason": None if decision["status"] == "PASS_BUSY_GUARD" else decision.get("reason_code"),
        "measurements": {
            "first_reload_rc": first.returncode,
            "second_reload_rc": second.returncode,
            "busy_decision": decision["status"],
        },
        "health": health,
        "telemetry_degraded": health["telemetry_degraded"],
        "evidence": [],
    }


def _fault_skip(options, target):
    resume_cmd = options.get(
        "resume_cmd",
        "python3 tools/npu-re/bench_b1_b7.py run --gates B6 --cases B6.2",
    )
    return make_skip(
        "no_fault_hook",
        f"DUT arm has no fault_inject debugfs node (target hart {target})",
        ["RAM-only test firmware exposing w3_fault_inject debugfs"],
        f"test -e {DEBUG_ROOT}/fault_inject",
        [
            "在 RAM-only 测试臂上以 w3_fault_inject=1 加载固件并暴露 fault_inject 节点",
            "stock 臂显式 SKIP；重新运行 B6.2",
        ],
        resume_cmd,
    )


def run_b6_fault(transport, cell, options):
    target = int(options.get("fault_hart", 6))
    mode = str(options.get("fault_mode", "stall")).replace("-", "_")
    duration_ms = int(options.get("fault_duration_ms", 2000))
    timeout_s = float(
        options.get("wdt_timeout_s", options.get("wdt_timeout", 15.0))
    )
    if str((cell or {}).get("arm", "")).lower() == "stock":
        return {
            "status": "SKIP",
            "reason_code": "no_fault_hook",
            "reason": "stock arm never injects MIB14 faults",
            "skip": _fault_skip(options, target),
            "measurements": {},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    probe = transport.run(f"test -e {DEBUG_ROOT}/fault_inject", timeout=5)
    if probe.returncode != 0:
        return {
            "status": "SKIP",
            "reason_code": "no_fault_hook",
            "reason": "fault_inject debugfs node not available on this arm",
            "skip": _fault_skip(options, target),
            "measurements": {},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    before = collect_snapshot(transport)
    if not _telemetry_ready(before):
        return {
            "status": "ERROR",
            "reason_code": "telemetry_degraded",
            "reason": "baseline telemetry missing or malformed before fault injection",
            "measurements": {},
            "health": {},
            "telemetry_degraded": True,
            "evidence": [],
        }
    cmd = options.get(
        "fault_arm_cmd",
        f'echo "{target} {mode} {duration_ms}" > {DEBUG_ROOT}/fault_inject',
    )
    check_remote_command(cmd)
    write_res = transport.run(cmd, timeout=5)
    if write_res.returncode != 0:
        return {
            "status": "ERROR",
            "reason_code": "fault_inject_write_failed",
            "reason": f"MIB14 write failed rc={write_res.returncode}: "
                      f"{(write_res.stderr or '').strip()[:200]}",
            "measurements": {"fault_write_rc": write_res.returncode},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    t0 = time.monotonic()
    decision = {"status": "PENDING", "reason_code": "awaiting_fault_observation"}
    after = before
    while time.monotonic() - t0 < timeout_s:
        time.sleep(float(options.get("fault_poll_s", 0.25)))
        after = collect_snapshot(transport)
        selfheal = transport.run(f"cat {DEBUG_ROOT}/selfheal", timeout=5)
        if selfheal.returncode != 0:
            return {
                "status": "ERROR",
                "reason_code": "fault_inject_probe_failed",
                "reason": f"selfheal read failed rc={selfheal.returncode}",
                "measurements": {"fault_write_rc": write_res.returncode},
                "health": {},
                "telemetry_degraded": not _telemetry_ready(after),
                "evidence": [],
            }
        bypass = bool(re.search(r"bypass_mask[^\n]*0x0*%x\b" % (1 << target), selfheal.stdout or ""))
        decision = decide_b6_fault(
            before, after, target, time.monotonic() - t0, timeout_s=timeout_s, bypass_observed=bypass
        )
        if decision["status"] != "PENDING":
            break
    if decision["status"] == "PENDING":
        decision = decide_b6_fault(
            before, after, target, time.monotonic() - t0, timeout_s=timeout_s
        )
    if not _telemetry_ready(after):
        return {
            "status": "ERROR",
            "reason_code": "telemetry_degraded",
            "reason": "telemetry missing or malformed after fault injection",
            "measurements": {"decision": decision.get("status"), "detail": decision.get("detail", {})},
            "health": {},
            "telemetry_degraded": True,
            "evidence": [],
        }
    status_map = {"PASS_BYPASS": "PASS", "PASS_WDT": "PASS", "PARTIAL": "PARTIAL", "FAIL": "FAIL"}
    return {
        "status": status_map.get(decision["status"], "FAIL"),
        "reason_code": decision.get("reason_code"),
        "reason": decision.get("reason"),
        "measurements": {
            "decision": decision["status"],
            "detail": decision.get("detail", {}),
            "fault_write_rc": write_res.returncode,
        },
        "health": {},
        "telemetry_degraded": False,
        "evidence": [],
    }


def run_health_cell(transport, cell, options):
    before = collect_snapshot(transport)
    time.sleep(float(options.get("beat_interval_s", 1.0)))
    after = collect_snapshot(transport)
    health = evaluate_health(before, after, temp_limit_c=options.get("temp_limit_c", 90.0))
    reasons = []
    measurements = {
        "ndbg_version": (after.get("ndbg") or {}).get("version"),
        "token_info_present": None,
    }
    degraded = bool(health.get("telemetry_degraded")) or not _telemetry_ready(after)
    if degraded:
        reasons.append("telemetry_degraded")
    for violation in health.get("violations", []):
        if violation not in reasons:
            reasons.append(violation)
    if cell.get("case") == "B1.5":
        token = after.get("token_info") or {}
        measurements["token_info_present"] = bool(token.get("present"))
        if not token.get("present"):
            reasons.append("token_info_missing")
        else:
            bands = token.get("bands") or []
            queued_total = sum(int(band.get("queued", 0) or 0) for band in bands)
            measurements["token_queued_total"] = queued_total
            measurements["token_bands"] = bands
            if queued_total != 0:
                reasons.append(f"token_queued:{queued_total}")
    ok = bool(health.get("ok")) and not degraded and not reasons
    if ok:
        reason_code = None
        reason = None
    else:
        reason_code = reasons[0] if reasons else "health_violation"
        reason = "; ".join(reasons) if reasons else "health check failed"
    return {
        "status": "PASS" if ok else "FAIL",
        "reason_code": reason_code,
        "reason": reason,
        "measurements": measurements,
        "health": health,
        "telemetry_degraded": degraded,
        "evidence": [],
    }


def run_traffic_cell(transport, cell, options, driver):
    gate = cell["gate"]
    case_id = cell["case"]
    duration = int(options.get("duration_s", options.get("duration", 30)))
    peer = options.get("peer")
    extra = {
        "B1.1": [],
        "B1.2": ["-P", "4", "--bidir"],
        "B1.3": ["-u", "-b", str(options.get("udp_rate", "1G")), "-l", "1472"],
        "B1.4": ["-P", "4"],
        "B1.5": [],
        "B3.0": [],
        "B3.1": [],
        "B3.2": [],
        "B4.1": [],
        "B4.2": [],
        "B4.3": [],
        "B4.4": [],
        "B7.1": [],
        "B7.2": [],
        "B7.3": [],
    }.get(case_id, [])
    if not peer:
        return {
            "status": "SKIP",
            "reason_code": "missing_peer",
            "reason": "no iperf3 peer configured",
            "skip": make_skip(
                "missing_peer",
                "no iperf3 peer configured",
                ["--peer HOST"],
                "test -n \"$PEER\"",
                ["使用 --peer 指定对端 iperf3 服务地址", "重新运行 run"],
                "python3 tools/npu-re/bench_b1_b7.py run",
            ),
        }
    warmup = float(options.get("warmup_s", options.get("warmup", 0)) or 0)
    if warmup > 0:
        time.sleep(min(warmup, 120.0))
    before = collect_snapshot(transport)
    use_dut = bool(options.get("dut_iperf3"))
    try:
        traffic = driver.run_client(peer, duration=duration, extra=extra, transport=transport if use_dut else None)
    except Exception as exc:  # noqa: BLE001
        return {
            "status": "ERROR",
            "reason_code": "traffic_error",
            "reason": str(exc),
            "measurements": {},
            "health": {},
            "telemetry_degraded": False,
            "evidence": [],
        }
    after = collect_snapshot(transport)
    health = evaluate_health(before, after, temp_limit_c=options.get("temp_limit_c", 90.0))
    cpu = proc_stat_busy_pct((after.get("proc_stat") or {}), (before.get("proc_stat") or {}))
    bps = traffic.get("bits_per_second")
    loss = traffic.get("lost_percent")
    try:
        loss = float(loss) if loss is not None else None
    except (TypeError, ValueError):
        loss = None
    measurements = {
        "bits_per_second": bps,
        "returncode": traffic.get("returncode"),
        "parse_error": traffic.get("parse_error"),
        "retransmits": traffic.get("retransmits"),
        "jitter_ms": traffic.get("jitter_ms"),
        "loss_pct": loss,
        "dut_cpu_pct": cpu,
        "ndbg_version": (after.get("ndbg") or {}).get("version"),
    }
    degraded = bool(health.get("telemetry_degraded")) or not _telemetry_ready(after)
    reasons = []
    if degraded:
        reasons.append("telemetry_degraded")
    for violation in health.get("violations", []):
        if violation not in reasons:
            reasons.append(violation)
    if traffic.get("returncode", 0) != 0:
        reasons.append("traffic_failed")
    if traffic.get("parse_error"):
        reasons.append("traffic_parse_error")
    if not isinstance(bps, (int, float)) or bps <= 0:
        reasons.append("throughput_missing" if bps is None else "zero_throughput")
    if loss is not None and loss >= 100.0:
        reasons.append("total_packet_loss")
    ok = bool(health.get("ok")) and not degraded and not reasons
    reason_code = None if ok else (reasons[0] if reasons else "traffic_failed")
    reason_text = "; ".join(reasons) if reasons else None
    return {
        "status": "PASS" if ok else "FAIL",
        "reason_code": reason_code,
        "reason": reason_text,
        "measurements": measurements,
        "health": health,
        "telemetry_degraded": degraded,
        "evidence": [],
    }


def apply_ab_thresholds(cells, arm_a="stock", arm_b="eagle", thresholds=None):
    """Pair A/B cells by (gate, case, repeat) and fail regressions."""
    pairs = {}
    for cell in cells:
        if cell.get("status") == "SKIP" or cell.get("arm") in ("n/a", None):
            continue
        key = (cell.get("gate"), cell.get("case"), cell.get("repeat"))
        pairs.setdefault(key, {})[cell.get("arm")] = cell
    for (gate, case, repeat), pair in pairs.items():
        has_traffic = any(
            "bits_per_second" in (c.get("measurements") or {}) for c in pair.values()
        )
        if (gate, case) not in TRAFFIC_CASES and not has_traffic:
            continue
        base = pair.get(arm_a)
        cand = pair.get(arm_b)
        if base is None or cand is None:
            for cell in pair.values():
                if cell.get("status") == "PASS":
                    cell["status"] = "FAIL"
                    cell["reason_code"] = "missing_ab_pair"
                    cell["reason"] = (
                        f"missing baseline/candidate partner for repeat {repeat} "
                        f"(arm_a={arm_a} arm_b={arm_b})"
                    )
            continue
        base_meas = dict(base.get("measurements") or {})
        cand_meas = dict(cand.get("measurements") or {})
        result = evaluate_thresholds(base_meas, cand_meas, thresholds)
        cand["baseline"] = base_meas
        cand["thresholds"] = result
        base["thresholds"] = {
            "role": "baseline",
            "paired_arm": arm_b,
            "pass": result["pass"],
            "checks": result["checks"],
        }
        if not result["pass"] and cand.get("status") == "PASS":
            failed = [name for name, check in result["checks"].items() if not check.get("pass")]
            cand["status"] = "FAIL"
            cand["reason_code"] = "threshold_regression"
            cand["reason"] = "A/B threshold regression: " + ",".join(failed)
    return cells


def execute_plan(
    plan, transport, options, out_dir=None, workspace_root=None, store=None,
    manager=None, arm_files=None, thresholds=None,
):
    """Execute work cells sequentially, switching A/B firmware arms and applying thresholds."""
    store = store or ResultStore(out_dir or options.get("out_dir"), workspace_root)
    cells = []
    driver = Iperf3Driver(which=shutil.which)
    stop = False
    current_arm = None
    arm_versions = {}
    arm_boots = {}
    for item in plan.get("work", []):
        if stop:
            break
        if item.get("status") == "SKIP":
            skip = item["skip"]
            cells.append(
                make_cell(
                    item["gate"],
                    item["case"],
                    "n/a",
                    0,
                    "SKIP",
                    skip=skip,
                    telemetry_degraded=bool(
                        item["gate"] == "B6" and skip.get("reason_code") == "no_fault_hook"
                    ),
                )
            )
            continue
        cell = item
        result = None
        evidence = []
        try:
            if manager is not None:
                arm_name = item.get("arm")
                if not isinstance(arm_files, dict) or arm_name not in arm_files:
                    raise GuardError(f"arm_files_missing:{arm_name}")
                fresh = bool(options.get("fresh_boot_per_arm"))
                switched = False
                if current_arm != arm_name or fresh:
                    manager.arm_name = arm_name
                    manager.files = arm_files[arm_name]
                    manager.push_arm()
                    current_arm = arm_name
                    switched = True
                rv32_sha = (arm_files[arm_name].get("rv32") or {}).get("sha256")
                data_sha = (arm_files[arm_name].get("data") or {}).get("sha256")
                evidence.extend([
                    f"arm={arm_name}",
                    f"rv32_sha256={rv32_sha}",
                    f"data_sha256={data_sha}",
                    f"firmware_switch={'push' if switched else 'reuse'}",
                ])
                if switched:
                    try:
                        probe = transport.run(f"cat {DEBUG_ROOT}/ndbg", timeout=5)
                        if probe.returncode == 0:
                            ndbg = parse_ndbg(probe.stdout)
                            if ndbg.get("version"):
                                arm_versions[arm_name] = ndbg["version"]
                        boot = transport.run("cat /proc/sys/kernel/random/boot_id", timeout=5)
                        if boot.returncode == 0 and (boot.stdout or "").strip():
                            arm_boots[arm_name] = boot.stdout.strip()
                    except Exception:  # noqa: BLE001 - evidence probe is best effort
                        pass
                if arm_versions.get(arm_name):
                    evidence.append(f"firmware_version={arm_versions[arm_name]}")
                if arm_boots.get(arm_name):
                    evidence.append(f"boot_id={arm_boots[arm_name]}")
            if cell["case"] in ("B6.0",):
                result = run_b6_idle_reload(transport, cell, options)
            elif cell["case"] == "B6.3":
                result = run_b6_soak(transport, options)
            elif cell["case"] == "B6.4":
                result = run_busy_guard(transport, options)
            elif cell["case"] == "B6.2":
                result = run_b6_fault(transport, cell, options)
            elif cell["case"] in HEALTH_ONLY_CASES:
                result = run_health_cell(transport, cell, options)
            else:
                result = run_traffic_cell(transport, cell, options, driver)
        except Exception as exc:  # noqa: BLE001 - one bad cell must not abort the run
            result = {
                "status": "ERROR",
                "reason_code": "guard_error" if isinstance(exc, GuardError) else "cell_exception",
                "reason": f"{type(exc).__name__}: {exc}",
                "measurements": {},
                "health": {},
                "telemetry_degraded": False,
                "evidence": [],
            }
        if result.get("status") == "SKIP":
            cells.append(
                make_cell(
                    item["gate"],
                    item["case"],
                    item["arm"],
                    item["repeat"],
                    "SKIP",
                    skip=result["skip"],
                    evidence=list(result.get("evidence") or []) + evidence,
                )
            )
            continue
        result_evidence = list(result.get("evidence") or []) + evidence
        cells.append(
            make_cell(
                item["gate"],
                item["case"],
                item["arm"],
                item["repeat"],
                result["status"],
                reason_code=result.get("reason_code"),
                reason=result.get("reason"),
                measurements=result.get("measurements"),
                baseline=result.get("baseline"),
                thresholds=result.get("thresholds"),
                health=result.get("health"),
                telemetry_degraded=result.get("telemetry_degraded", False),
                evidence=result_evidence,
                skip=result.get("skip"),
            )
        )
        if result.get("status") in ("FAIL", "ERROR"):
            stop = True
    apply_ab_thresholds(
        cells,
        arm_a=plan.get("arm_a", "stock"),
        arm_b=plan.get("arm_b", "eagle"),
        thresholds=thresholds,
    )
    return cells


# ---------------------------------------------------------------------------
# Self-test (offline, no hardware/network)
# ---------------------------------------------------------------------------


class _FakeTransport:
    def __init__(self, ndbg_text="", stats_text="", dmesg_text="", thermal_text="",
                 token_text="", proc_stat_text="", fault_sha_override=None):
        self.responses = {
            f"cat {DEBUG_ROOT}/ndbg": ndbg_text,
            f"cat {DEBUG_ROOT}/stats": stats_text,
            "dmesg | tail -n 200": dmesg_text,
            f"cat {TOKEN_INFO}": token_text,
            "cat /proc/stat": proc_stat_text,
            "for z in /sys/class/thermal/thermal_zone*; do echo $(cat $z/type):$(cat $z/temp); done": thermal_text,
        }
        self.remote = {}
        self.actions = []
        self.reloads = 0
        self.sha_override = fault_sha_override

    def read_remote_file(self, path):
        return self.remote[path]

    def write_remote_file(self, path, data):
        if not (path.startswith(ALLOWED_REMOTE_WRITE_PREFIXES) or "/tmp/" in path):
            raise GuardError("fake write forbidden")
        self.remote[path] = bytes(data)
        self.actions.append(("write", path))

    def run(self, cmd, timeout=None):
        check_remote_command(cmd)
        self.actions.append(("run", cmd))
        if cmd.startswith("sha256sum "):
            path = cmd.split(" ", 1)[1].strip()
            if self.sha_override is not None:
                return CommandResult(["ssh", cmd], 0, f"{self.sha_override}  {path}\n", "")
            if path not in self.remote:
                return CommandResult(["ssh", cmd], 1, "", "No such file")
            return CommandResult(["ssh", cmd], 0, f"{sha256_bytes(self.remote[path])}  {path}\n", "")
        if cmd.startswith("mv "):
            _, src, dst = cmd.split()
            self.remote[dst] = self.remote.pop(src)
            return CommandResult(["ssh", cmd], 0, "", "")
        if "reload" in cmd:
            self.reloads += 1
            return CommandResult(["ssh", cmd], 0, "", "")
        if cmd in self.responses:
            return CommandResult(["ssh", cmd], 0, self.responses[cmd], "")
        return CommandResult(["ssh", cmd], 0, "", "")


NDBG_FIXTURE = """magic: NDBG (0x4e444247) layout: 1 size: 0x1000 harts: 8
version: TLB7.8.0.0_v003.MT7996.735529c-dirty
sram_allocs: 24 sram_used: 484704 tdma_tx_full: 0
hart0: loop=IDLE beat=2170881 isr=0 mails=174 last=0x00000001 traps=0 mcause=0x00000000 mepc=0x00000000
hart1: loop=ERXD beat=2325266 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart2: loop=ETXF beat=111252 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart3: loop=EC3L beat=18058791 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart4: loop=ERFL beat=7812299 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart5: loop=IDLE beat=2216054 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart6: loop=IDLE beat=2216055 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
hart7: loop=TUNL beat=138706908 isr=0 mails=0 last=0x00000000 traps=0 mcause=0x00000000 mepc=0x00000000
"""

STATS_FIXTURE = """wdt_events: 0
recovery_ok: 1
recovery_fail: 0
recovering: 0
last_wdt_core: -1
last_pc: 0x00000000
last_sp: 0x00000000
last_lr: 0x00000000
last_recovery_ms: 591
core0_wdt: 0
core1_wdt: 0
core2_wdt: 0
core3_wdt: 0
core4_wdt: 0
core5_wdt: 0
core6_wdt: 0
core7_wdt: 0
"""

THERMAL_FIXTURE = """cpu-thermal:37100
cpu-die-thermal:38400
wifi-2g-thermal:38000
wifi-5g-thermal:30000
wifi-6g-thermal:34000
"""

IPERF_FIXTURE = json.dumps(
    {
        "start": {"version": "iperf 3.16"},
        "intervals": [
            {"sum": {"start": 0, "end": 1, "bits_per_second": 9.4e9, "retransmits": 0}},
            {"sum": {"start": 1, "end": 2, "bits_per_second": 9.5e9, "retransmits": 1}},
        ],
        "end": {
            "sum_sent": {"bits_per_second": 9.45e9, "retransmits": 1, "bytes": 123456789},
            "sum_received": {"bits_per_second": 9.45e9, "bytes": 123456700},
            "cpu_utilization_percent": {"host_total": 7.5, "remote_total": 12.0},
        },
    }
)


def _health_fixture():
    snap = snapshot_from_text(NDBG_FIXTURE, STATS_FIXTURE, "", "", THERMAL_FIXTURE, "")
    return snap


def _bump(ndbg_text, hart, *, beat=None, traps=None, loop=None):
    lines = []
    for line in ndbg_text.splitlines():
        m = re.match(rf"hart{hart}:(.*)$", line)
        if not m:
            lines.append(line)
            continue
        body = m.group(1)
        if beat is not None:
            body = re.sub(r"beat=\d+", f"beat={beat}", body)
        if traps is not None:
            body = re.sub(r"traps=\d+", f"traps={traps}", body)
        if loop is not None:
            body = re.sub(r"loop=\S+", f"loop={loop}", body)
        lines.append(f"hart{hart}:{body}")
    return "\n".join(lines) + "\n"


def _bump_all_beats(ndbg_text, delta=1000):
    out = ndbg_text
    for h in range(8):
        m = re.search(rf"hart{h}:.*beat=(\d+)", out)
        if m:
            out = _bump(out, h, beat=int(m.group(1)) + delta)
    return out


def _stats_with(stats_text, **changes):
    lines = []
    seen = set()
    for line in stats_text.splitlines():
        key = line.split(":", 1)[0].strip()
        if key in changes:
            lines.append(f"{key}: {changes[key]}")
            seen.add(key)
        else:
            lines.append(line)
    for key, val in changes.items():
        if key not in seen:
            lines.append(f"{key}: {val}")
    return "\n".join(lines) + "\n"


def _check_workspace_guard():
    with tempfile_dir() as td:
        root = pathlib.Path(td).resolve()
        assert_workspace(root / "a/b.txt", root)
        bad = "/home/lishujun/projects/" + FORBIDDEN_WORKSPACE_NAME + "/x"
        try:
            assert_workspace(bad, root)
        except GuardError:
            pass
        else:
            raise AssertionError("forbidden workspace accepted")
        try:
            assert_workspace("/etc/passwd", root)
        except GuardError:
            pass
        else:
            raise AssertionError("outside path accepted")


class tempfile_dir:
    import tempfile as _tf

    def __enter__(self):
        self._d = self._tf.TemporaryDirectory()
        return self._d.name

    def __exit__(self, *exc):
        self._d.cleanup()


def _check_iface_guard():
    with tempfile_dir() as td:
        net = pathlib.Path(td) / "net"
        (net / "eth0").mkdir(parents=True)
        (net / "eth0" / "type").write_text("1\n")
        (net / "wlan0").mkdir(parents=True)
        (net / "wlan0" / "type").write_text("1\n")
        (net / "tun0").mkdir(parents=True)
        (net / "tun0" / "type").write_text("65534\n")
        assert_wired_iface("eth0", str(net))
        for bad in ("wlan0", "wl0", "tun0", "missing0"):
            try:
                assert_wired_iface(bad, str(net))
            except GuardError:
                pass
            else:
                raise AssertionError(f"bad iface accepted: {bad}")


def _check_ram_boot():
    good = "/dev/root / rootfs rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n"
    assert assert_ram_boot(good)["ram_only"]
    for bad in (
        "/dev/ubi0_0 / ubifs rw 0 0\n",
        "/dev/mmcblk0p5 / overlay rw 0 0\n",
        "/dev/root / rootfs rw 0 0\n/dev/ubi0_1 /lib/firmware ubifs rw 0 0\n",
    ):
        try:
            assert_ram_boot(bad)
        except GuardError:
            pass
        else:
            raise AssertionError(f"non-RAM boot accepted: {bad!r}")


def _check_remote_guard():
    for bad in (
        "mtd write firmware /dev/mtd0",
        "sysupgrade -n image.itb",
        "fw_setenv bootcmd x",
        "ubiattach /dev/ubi_ctrl -m 4",
        "echo 1 > /etc/config/foo",
    ):
        try:
            check_remote_command(bad)
        except GuardError:
            pass
        else:
            raise AssertionError(f"forbidden command accepted: {bad}")
    check_remote_command(f"echo 1 > {DEBUG_ROOT}/reload")
    check_remote_command(f"echo x > {FIRMWARE_DIR}/a.bin.tmp")
    check_remote_command("cat /proc/mounts")


class _BumpTransport(_FakeTransport):
    """Fake DUT whose NDBG heartbeats advance on every read."""

    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self._bumps = 0
        self.fault_present = True

    def run(self, cmd, timeout=None):
        check_remote_command(cmd)
        if cmd == f"cat {DEBUG_ROOT}/ndbg":
            self._bumps += 1
            text = _bump_all_beats(NDBG_FIXTURE, self._bumps * 10)
            return CommandResult(["ssh", cmd], 0, text, "")
        if cmd == "cat /proc/sys/kernel/random/boot_id":
            return CommandResult(["ssh", cmd], 0, "boot-fixture\n", "")
        if cmd.startswith("test -e "):
            return CommandResult(["ssh", cmd], 0 if self.fault_present else 1, "", "")
        return super().run(cmd, timeout=timeout)


def _check_gates_cli_parsing():
    caps = default_capabilities(which=lambda name: None)
    plan = build_plan(gates="B1,B6", cases="B6.0", caps=caps)
    assert plan["gates"] == ["B1", "B6"], plan["gates"]
    assert [c["case"] for c in plan["cells"]] == ["B6.0"]
    buf, err = io.StringIO(), io.StringIO()
    with redirect_stdout(buf), redirect_stderr(err):
        rc = main(["plan", "--gates", "B1,B6", "--cases", "B6.0", "--json"])
    assert rc == 0, err.getvalue()
    cli_plan = json.loads(buf.getvalue())
    assert cli_plan["gates"] == ["B1", "B6"], cli_plan["gates"]
    assert all(cell["gate"] in ("B1", "B6") for cell in cli_plan["cells"])
    # Unknown gates/cases must be rejected, never silently char-split.
    for argv in (
        ["plan", "--gates", "B9", "--json"],
        ["plan", "--gates", "B1", "--cases", "B1.99", "--json"],
    ):
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            rc = main(argv)
        assert rc == 2, (argv, rc)
    for bad in ("", ",", "B1,BAD"):
        try:
            parse_gates(bad)
        except GuardError:
            pass
        else:
            raise AssertionError(f"bad gates accepted: {bad!r}")


def _check_repeats_count():
    caps = default_capabilities(which=lambda name: None)
    for repeats in (1, 2, 3):
        plan = build_plan(gates="B6", cases="B6.0", repeats=repeats, caps=caps)
        pending = [w for w in plan["work"] if w["status"] == "PENDING"]
        assert len(pending) == 2 * repeats, (repeats, len(pending))
        keys = {(w["gate"], w["case"], w["arm"], w["repeat"]) for w in pending}
        assert len(keys) == 2 * repeats, "duplicate (gate,case,arm,repeat) work keys"
        assert sorted(w["repeat"] for w in pending) == sorted(
            r for r in range(repeats) for _ in range(2)
        )
        assert sum(1 for w in pending if w["arm"] == "stock") == repeats
        assert sum(1 for w in pending if w["arm"] == "eagle") == repeats
        assert len(plan["order"]) == 2 * repeats
    try:
        build_plan(gates="B6", cases="B6.0", repeats=0, caps=caps)
    except GuardError:
        pass
    else:
        raise AssertionError("repeats=0 accepted")


def _check_ab_switching_and_thresholds():
    with tempfile_dir() as td:
        root = pathlib.Path(td).resolve()
        fw_dir = root / "fw"
        fw_dir.mkdir()
        arm_specs = {}
        payloads = {
            "stock": (b"STOCK-RV32", b"STOCK-DATA"),
            "eagle": (b"EAGLE-RV32", b"EAGLE-DATA"),
        }
        for name, (rv, data) in payloads.items():
            rv_path = fw_dir / f"{name}-{FW_RV32}"
            data_path = fw_dir / f"{name}-{FW_DATA}"
            rv_path.write_bytes(rv)
            data_path.write_bytes(data)
            arm_specs[name] = {
                "rv32": {"path": str(rv_path), "sha256": sha256_bytes(rv)},
                "data": {"path": str(data_path), "sha256": sha256_bytes(data)},
            }
        files_by_arm = {
            name: validate_arm_files(name, spec, root)
            for name, spec in arm_specs.items()
        }
        transport = _BumpTransport(
            stats_text=STATS_FIXTURE, thermal_text=THERMAL_FIXTURE
        )
        transport.remote = {
            f"{FIRMWARE_DIR}/{FW_RV32}": b"ORIG-RV32",
            f"{FIRMWARE_DIR}/{FW_DATA}": b"ORIG-DATA",
        }
        manager = FirmwareManager(
            transport, "stock", files_by_arm["stock"], root / "backup", root
        )
        work = []
        for repeat in range(2):
            for arm in ("stock", "eagle"):
                work.append({
                    "gate": "B1", "case": "B1.0", "arm": arm,
                    "repeat": repeat, "status": "PENDING", "skip": None,
                })
        plan = {"arm_a": "stock", "arm_b": "eagle", "work": work}
        cells = execute_plan(
            plan, transport, {"beat_interval_s": 0},
            store=ResultStore(root / "out", root),
            manager=manager, arm_files=files_by_arm,
        )
        assert len(cells) == 4
        assert all(c["status"] == "PASS" for c in cells), cells
        assert transport.reloads == 4, transport.reloads
        for cell in cells:
            assert any(e.startswith("rv32_sha256=") for e in cell["evidence"]), cell
            assert any(e.startswith("arm=") for e in cell["evidence"]), cell
        assert transport.remote[f"{FIRMWARE_DIR}/{FW_RV32}"] == b"EAGLE-RV32"
        manager.restore()
        assert transport.remote[f"{FIRMWARE_DIR}/{FW_RV32}"] == b"ORIG-RV32"
        # restore() without a push is a no-op now, not a hard failure.
        fresh = FirmwareManager(
            transport, "stock", files_by_arm["stock"], root / "b2", root
        )
        assert fresh.restore() == []

        # Threshold regression must FAIL the candidate cell.
        with tempfile_dir() as td2:
            root2 = pathlib.Path(td2).resolve()
            base_cell = make_cell(
                "B1", "B1.1", "stock", 0, "PASS",
                measurements={"bits_per_second": 100.0, "loss_pct": 0.0,
                              "dut_cpu_pct": 10.0},
            )
            cand_cell = make_cell(
                "B1", "B1.1", "eagle", 0, "PASS",
                measurements={"bits_per_second": 80.0, "loss_pct": 0.0,
                              "dut_cpu_pct": 10.0},
            )
            apply_ab_thresholds([base_cell, cand_cell], "stock", "eagle")
            assert cand_cell["status"] == "FAIL"
            assert cand_cell["reason_code"] == "threshold_regression"
            assert cand_cell["thresholds"]["checks"]["throughput"]["pass"] is False
            assert cand_cell["baseline"]["bits_per_second"] == 100.0
            assert base_cell["status"] == "PASS"
            # Missing partner fails closed.
            lone = make_cell(
                "B1", "B1.1", "eagle", 0, "PASS",
                measurements={"bits_per_second": 100.0, "loss_pct": 0.0},
            )
            apply_ab_thresholds([lone], "stock", "eagle")
            assert lone["status"] == "FAIL"
            assert lone["reason_code"] == "missing_ab_pair"

            # End-to-end execute_plan pairing (stub traffic driver results).
            original = globals()["run_traffic_cell"]

            def fake_traffic(transport_, cell, options, driver):
                bps = 100.0 if cell["arm"] == "stock" else 80.0
                return {
                    "status": "PASS",
                    "reason_code": None,
                    "reason": None,
                    "measurements": {"bits_per_second": bps, "loss_pct": 0.0,
                                     "dut_cpu_pct": 10.0},
                    "health": {"ok": True, "violations": [],
                               "telemetry_degraded": False},
                    "telemetry_degraded": False,
                    "evidence": [],
                }

            globals()["run_traffic_cell"] = fake_traffic
            try:
                cells2 = execute_plan(
                    {
                        "arm_a": "stock", "arm_b": "eagle",
                        "work": [
                            {"gate": "B1", "case": "B1.1", "arm": "stock",
                             "repeat": 0, "status": "PENDING", "skip": None},
                            {"gate": "B1", "case": "B1.1", "arm": "eagle",
                             "repeat": 0, "status": "PENDING", "skip": None},
                        ],
                    },
                    _FakeTransport(),
                    {"out_dir": str(root2 / "out")},
                    store=ResultStore(root2 / "out", root2),
                )
            finally:
                globals()["run_traffic_cell"] = original
            cand2 = [c for c in cells2 if c["arm"] == "eagle"][0]
            assert cand2["status"] == "FAIL", cand2
            assert cand2["reason_code"] == "threshold_regression"


def _check_missing_telemetry_failure():
    empty = snapshot_from_text("", "", "", "", "", "")
    health = evaluate_health(empty, empty)
    assert not health["ok"] and health["telemetry_degraded"], health
    result = run_health_cell(
        _FakeTransport(), {"gate": "B1", "case": "B1.0"}, {"beat_interval_s": 0}
    )
    assert result["status"] == "FAIL", result
    assert result["reason_code"] == "telemetry_degraded", result
    assert result["telemetry_degraded"] is True

    class _StubDriver:
        def __init__(self, result):
            self.result = result

        def run_client(self, peer, duration=30, extra=None, transport=None):
            return dict(self.result)

    transport = _BumpTransport(
        stats_text=STATS_FIXTURE, thermal_text=THERMAL_FIXTURE
    )
    cell = {"gate": "B1", "case": "B1.1"}
    options = {"peer": "127.0.0.1", "duration_s": 1, "warmup_s": 0}
    zero = run_traffic_cell(
        transport, cell, options,
        _StubDriver({"bits_per_second": 0.0, "lost_percent": 0.0, "returncode": 0}),
    )
    assert zero["status"] == "FAIL" and zero["reason_code"] == "zero_throughput", zero
    loss = run_traffic_cell(
        transport, cell, options,
        _StubDriver({"bits_per_second": 100.0, "lost_percent": 100.0, "returncode": 0}),
    )
    assert loss["status"] == "FAIL" and loss["reason_code"] == "total_packet_loss", loss
    missing = run_traffic_cell(
        transport, cell, options,
        _StubDriver({"returncode": 0}),
    )
    assert missing["status"] == "FAIL" and missing["reason_code"] == "throughput_missing", missing


def _check_malformed_telemetry_resilience():
    stats = parse_npu_stats(
        "wdt_events: 0\nrecovery_ok: 1\ncore0_wdt: n/a\ncore1_wdt: ???\n"
    )
    assert stats["present"] is True
    assert stats["core_wdt"][0] == 0 and stats["core_wdt"][1] == 0
    assert any("core0_wdt" in err for err in stats["parse_errors"]), stats
    bad = parse_npu_stats("wdt_events: n/a\ncore0_wdt: n/a\n")
    assert bad["present"] is False and bad["parse_errors"], bad
    assert parse_proc_stat("cpu 1 x 3")["present"] is False
    assert "parse_error" in parse_iperf3_json('{"end":{"sum_received":{"bits_per_second":"x"}}}')
    base = snapshot_from_text(NDBG_FIXTURE, STATS_FIXTURE, "", "", THERMAL_FIXTURE, "")
    after = snapshot_from_text(
        NDBG_FIXTURE, "wdt_events: n/a\ncore0_wdt: n/a\n", "", "", THERMAL_FIXTURE, ""
    )
    health = evaluate_health(base, after)
    assert not health["ok"] and health["telemetry_degraded"], health
    transport = _FakeTransport(
        ndbg_text=NDBG_FIXTURE,
        stats_text="wdt_events: n/a\ncore0_wdt: n/a\n",
        thermal_text=THERMAL_FIXTURE,
    )
    result = run_health_cell(
        transport, {"gate": "B1", "case": "B1.0"}, {"beat_interval_s": 0}
    )
    assert result["status"] == "FAIL", result
    assert result["telemetry_degraded"] is True


def _check_cli_option_wiring():
    args = build_parser().parse_args([
        "run", "--duration", "7", "--wdt-timeout", "3.5",
        "--topology", "lan-wan", "--warmup", "2",
        "--reload-resume-timeout", "4",
    ])
    opts = options_from_args(args)
    assert opts["duration_s"] == 7, opts
    assert opts["wdt_timeout_s"] == 3.5, opts
    assert opts["warmup_s"] == 2, opts
    assert opts["reload_resume_timeout_s"] == 4, opts
    assert opts["topology"] == "lan-wan"
    caps = default_capabilities(which=lambda name: "/usr/bin/iperf3")
    caps["topology"] = "lan-wan"
    plan = build_plan(gates="B3", cases="B3.1", caps=caps)
    assert plan["cells"][0]["status"] == "PENDING", plan["cells"]
    caps2 = copy.deepcopy(caps)
    caps2["topology"] = None
    plan2 = build_plan(gates="B3", cases="B3.1", caps=caps2)
    assert plan2["cells"][0]["status"] == "SKIP"
    assert plan2["cells"][0]["skip"]["reason_code"] == "unsupported_topology"


def _check_ndbg_parse():
    d = parse_ndbg(NDBG_FIXTURE)
    assert d["present"] and d["layout"] == 1 and d["harts"] == 8
    assert d["version"] == "TLB7.8.0.0_v003.MT7996.735529c-dirty"
    assert d["sram_allocs"] == 24 and d["sram_used"] == 484704 and d["tdma_tx_full"] == 0
    assert len(d["cores"]) == 8 and d["cores"][1]["loop"] == "ERXD"
    stock = parse_ndbg("ndbg: not present (magic=0x00000000)")
    assert stock["present"] is False
    for bad in ("", "garbage", "magic: NDBG (0x4e444247) layout: 1"):
        p = parse_ndbg(bad)
        assert p["present"] is False or p.get("parse_errors")


def _check_stats_dmesg():
    s = parse_npu_stats(STATS_FIXTURE)
    assert s["present"] and s["recovery_ok"] == 1 and s["last_recovery_ms"] == 591
    assert s["core_wdt"] == [0] * 8
    dirty = (
        "wdt_events: 0\nrecovery_ok: 0\nrecovery_fail: 1\n"
        "mt7996e 0000:01:00.0: bus_hung confirm: offset=0x820eda28\n"
        "airoha-npu: NPU WDT L1 SER recovery failed (err=-5); falling back to full reset\n"
    )
    d = parse_reload_dmesg(dirty)
    assert not d["clean"] and len(d["fault_lines"]) >= 2
    good = parse_reload_dmesg("[ 1.0] NPU firmware reload completed in 583 ms (ok=6 fail=0)\n")
    assert good["clean"] and good["reload_events"][0]["ms"] == 583


def _check_health():
    base = _health_fixture()
    after = copy.deepcopy(base)
    after["ndbg"] = parse_ndbg(_bump_all_beats(NDBG_FIXTURE))
    h = evaluate_health(base, after)
    assert h["ok"], h
    for mutate in (
        lambda a: a["ndbg"]["cores"][1].__setitem__("traps", 1),
        lambda a: a["ndbg"]["cores"][1].__setitem__("beat", base["ndbg"]["cores"][1]["beat"]),
        lambda a: a["stats"].__setitem__("wdt_events", 1),
        lambda a: a["stats"].__setitem__("recovery_fail", 1),
        lambda a: a["dmesg"]["fault_lines"].append("bus_hung confirm"),
        lambda a: a["thermal"].__setitem__("max_temp_c", 95.0),
    ):
        a = copy.deepcopy(after)
        mutate(a)
        assert not evaluate_health(base, a)["ok"], "violation missed"


def _check_iperf_parse():
    p = parse_iperf3_json(IPERF_FIXTURE)
    assert abs(p["bits_per_second"] - 9.45e9) < 1
    assert p["retransmits"] == 1 and len(p["intervals"]) == 2
    assert p["cpu_utilization_percent"]["remote_total"] == 12.0
    assert "parse_error" in parse_iperf3_json("not json")


def _check_stats():
    assert median([1, 2, 9]) == 2.0
    ci1 = bootstrap_ci([10, 11, 12, 13], resamples=200, seed=1710)
    ci2 = bootstrap_ci([10, 11, 12, 13], resamples=200, seed=1710)
    assert ci1 == ci2 and ci1[0] <= ci1[1]


def _check_thresholds():
    base = {
        "bits_per_second": 100.0,
        "host_cpu_pct": 20.0,
        "dut_cpu_pct": 20.0,
        "rtt_p99_ms": 10.0,
        "loss_pct": 0.0,
    }
    ok = evaluate_thresholds(base, {
        "bits_per_second": 95.0,
        "host_cpu_pct": 22.0,
        "dut_cpu_pct": 21.0,
        "rtt_p99_ms": 15.0,
        "loss_pct": 0.1,
    })
    assert ok["pass"], ok
    bad = evaluate_thresholds(base, {
        "bits_per_second": 94.9,
        "host_cpu_pct": 22.1,
        "dut_cpu_pct": 20.0,
        "rtt_p99_ms": 15.1,
        "loss_pct": 0.11,
    })
    assert not bad["pass"]
    assert not bad["checks"]["throughput"]["pass"]
    assert not bad["checks"]["rtt_p99_ms"]["pass"]


def _check_plan():
    caps = {
        "host_tools": probe_host_tools(which=lambda name: None),
        "dut": {},
        "features": {},
        "topology": None,
    }
    plan = build_plan(caps=caps)
    by_case = {c["case"]: c for c in plan["cells"]}
    for gate in ("B1", "B2", "B3", "B4", "B5", "B6", "B7"):
        assert gate in plan["gates"]
    for gate_case in ("B2.1", "B5.1"):
        c = by_case[gate_case]
        assert c["status"] == "SKIP"
        validate_skip(c["skip"])
        assert c["skip"]["reason_code"] == "wifi7_client_required"
        assert c["skip"]["runbook"] and "bench_b1_b7.py run" in c["skip"]["resume_cmd"]
    assert by_case["B1.1"]["skip"]["reason_code"] == "missing_host_tool:iperf3"
    assert by_case["B3.3"]["skip"]["reason_code"] == "no_telemetry"
    # B6.2 no longer depends on a stale fake fixture; it is probed per arm.
    assert by_case["B6.2"]["status"] == "PENDING"
    for case_id in ("B6.0", "B6.3", "B6.4"):
        assert by_case[case_id]["status"] == "PENDING"
    caps_iperf = copy.deepcopy(caps)
    caps_iperf["host_tools"]["iperf3"] = {"present": True, "path": "/usr/bin/iperf3"}
    plan2 = build_plan(caps=caps_iperf, wifi7_client="root@192.168.1.50",
                       allow_wifi7=True, fault_fixture=True)
    by2 = {c["case"]: c for c in plan2["cells"]}
    assert by2["B2.1"]["status"] == "PENDING" and by2["B5.1"]["status"] == "PENDING"
    assert by2["B6.2"]["status"] == "PENDING"
    assert by2["B1.1"]["status"] == "PENDING"
    # every pending case expands to balanced A/B work items
    arms = [w["arm"] for w in plan2["work"] if w["status"] == "PENDING"]
    assert arms.count("stock") == arms.count("eagle")


def _check_b6_decision():
    base = _health_fixture()
    # BYPASS
    after = copy.deepcopy(base)
    after["ndbg"] = parse_ndbg(_bump(_bump_all_beats(NDBG_FIXTURE), 6, loop="BYPS"))
    d = decide_b6_fault(base, after, 6, elapsed_s=1.0, timeout_s=15.0)
    assert d["status"] == "PASS_BYPASS", d
    # WDT + recovery
    after = copy.deepcopy(base)
    after["ndbg"] = parse_ndbg(_bump_all_beats(NDBG_FIXTURE))
    after["stats"] = parse_npu_stats(_stats_with(
        STATS_FIXTURE, wdt_events=1, recovery_ok=2, recovery_fail=0, last_wdt_core=6, core6_wdt=1
    ))
    after["dmesg"] = parse_reload_dmesg("[1.0] NPU core 6 WDT triggered (PC=1 SP=2 LR=3)\n")
    d = decide_b6_fault(base, after, 6, elapsed_s=3.0, timeout_s=15.0)
    assert d["status"] == "PASS_WDT", d
    # recovery_fail increment -> FAIL
    after2 = copy.deepcopy(after)
    after2["stats"] = parse_npu_stats(_stats_with(
        STATS_FIXTURE, wdt_events=1, recovery_ok=1, recovery_fail=1, last_wdt_core=6, core6_wdt=1
    ))
    assert decide_b6_fault(base, after2, 6, elapsed_s=3.0)["status"] == "FAIL"
    # attribution_missing
    after3 = copy.deepcopy(base)
    after3["ndbg"] = parse_ndbg(_bump_all_beats(NDBG_FIXTURE))
    after3["stats"] = parse_npu_stats(_stats_with(STATS_FIXTURE, recovery_ok=2))
    assert decide_b6_fault(base, after3, 6, elapsed_s=3.0)["status"] == "PARTIAL"
    # timeout no recovery
    assert decide_b6_fault(base, copy.deepcopy(base), 6, elapsed_s=16.0)["status"] == "FAIL"
    # busy guard
    assert evaluate_busy_probe({"stdout": "", "stderr": "write error: Device or resource busy"}, {})["status"] == "PASS_BUSY_GUARD"
    assert evaluate_busy_probe({"stdout": "", "stderr": ""}, {})["status"] == "PARTIAL"


def _check_manifest_push():
    with tempfile_dir() as td:
        root = pathlib.Path(td).resolve()
        fw_dir = root / "fw"
        fw_dir.mkdir()
        rv32 = fw_dir / FW_RV32
        data = fw_dir / FW_DATA
        rv32.write_bytes(b"RV32-PAYLOAD")
        data.write_bytes(b"DATA-PAYLOAD")
        arm = {
            "rv32": {"path": str(rv32), "sha256": sha256_bytes(b"RV32-PAYLOAD")},
            "data": {"path": str(data), "sha256": sha256_bytes(b"DATA-PAYLOAD")},
        }
        files = validate_arm_files("eagle", arm, root)
        # SHA mismatch -> zero device operations
        bad_arm = copy.deepcopy(arm)
        bad_arm["rv32"]["sha256"] = "0" * 64
        transport = _FakeTransport()
        try:
            files_bad = validate_arm_files("eagle", bad_arm, root)
        except GuardError:
            files_bad = None
        assert files_bad is None and transport.actions == []
        transport.remote = {
            f"{FIRMWARE_DIR}/{FW_RV32}": b"STOCK-RV32",
            f"{FIRMWARE_DIR}/{FW_DATA}": b"STOCK-DATA",
        }
        manager = FirmwareManager(transport, "eagle", files, root / "backup", root)
        manager.push_arm()
        kinds = [a.split(":")[0] if isinstance(a, str) else a[0] for a in manager.actions]
        assert kinds[0].startswith("backup") and any(
            isinstance(a, str) and a.startswith("reload:") for a in manager.actions
        )
        assert kinds.index("write_tmp") > 0
        for idx, action in enumerate(manager.actions):
            if isinstance(action, str) and action.startswith("write_tmp:"):
                later = manager.actions[idx + 1 : idx + 5]
                assert any(str(x).startswith("sha256:") for x in later)
                assert any(str(x).startswith("mv:") for x in later)
        assert transport.remote[f"{FIRMWARE_DIR}/{FW_RV32}"] == b"RV32-PAYLOAD"
        manager.restore()
        assert transport.remote[f"{FIRMWARE_DIR}/{FW_RV32}"] == b"STOCK-RV32"
        assert manager.actions[-2].startswith("verify:") and manager.actions[-1] == "restore_reload"
        # device-side sha mismatch must raise before mv
        transport2 = _FakeTransport(fault_sha_override="f" * 64)
        transport2.remote = dict(transport.remote)
        manager2 = FirmwareManager(transport2, "eagle", files, root / "backup2", root)
        try:
            manager2.push_arm()
        except GuardError:
            pass
        else:
            raise AssertionError("device sha mismatch accepted")
        assert not any(str(a).startswith("mv:") for a in manager2.actions if isinstance(a, str))


def _check_results():
    skip = make_skip("no_fault_hook", "no fixture", ["fixture"], "probe", ["step1", "step2"], "cmd")
    cell = make_cell("B6", "B6.2", "eagle", 0, "SKIP", skip=skip)
    validate_cell(cell)
    try:
        make_cell("B6", "B6.2", "eagle", 0, "SKIP", skip={"reason_code": "x"})
    except GuardError:
        pass
    else:
        raise AssertionError("incomplete skip accepted")
    assert exit_code_for_cells([cell]) == 0
    assert exit_code_for_cells([cell, make_cell("B1", "B1.1", "eagle", 0, "FAIL")]) == 1
    assert EXIT_CODES["preflight_blocked"] == 2 and EXIT_CODES["aborted"] == 3
    with tempfile_dir() as td:
        root = pathlib.Path(td).resolve()
        summary = generate_report([cell], {"manifest_hash": "m", "config_hash": "c"}, root / "run", root)
        assert (root / "run/summary.json").is_file() and (root / "run/report.md").is_file()
        assert summary["exit_code"] == 0 and summary["counts"]["SKIP"] == 1


def _check_resume():
    with tempfile_dir() as td:
        root = pathlib.Path(td).resolve()
        work = [
            {"gate": "B1", "case": "B1.0", "arm": "stock", "repeat": 0},
            {"gate": "B1", "case": "B1.0", "arm": "eagle", "repeat": 0},
            {"gate": "B1", "case": "B1.1", "arm": "eagle", "repeat": 0},
        ]
        cells = [
            make_cell("B1", "B1.0", "stock", 0, "PASS"),
            make_cell("B1", "B1.0", "eagle", 0, "SKIP",
                      skip=make_skip("x", "x", ["x"], "x", ["x"], "x")),
            make_cell("B1", "B1.1", "eagle", 0, "FAIL", reason_code="f"),
        ]
        atomic_write_json(root / "summary.json",
                          {"meta": {"manifest_hash": "m", "config_hash": "c"}, "cells": cells}, root)
        todo, skipped = filter_resume(work, root / "summary.json", "m", "c", root)
        assert len(skipped) == 2 and [w["case"] for w in todo] == ["B1.1"]
        todo2, skipped2 = filter_resume(work, root / "summary.json", "m", "changed", root)
        assert len(todo2) == 3 and not skipped2


def _check_order():
    order = build_measurement_order(3, 1710)
    assert order.count("A") == 3 and order.count("B") == 3
    assert order == build_measurement_order(3, 1710)
    assert order != ["A"] * 3 + ["B"] * 3
    assert "".join(build_measurement_order(2, 1710)) in ("ABBA", "BAAB")


def _check_static_safety():
    src = pathlib.Path(__file__).resolve().read_text(encoding="utf-8")
    assert ("build_" + "clanker_npu") not in src
    assert ("git " + "checkout") not in src and ("git " + "clean") not in src
    assert "subprocess.run" in src  # only via guarded transport/local runner


SELF_TEST_CHECKS = [
    ("01_workspace_guard", _check_workspace_guard),
    ("02_wired_iface_guard", _check_iface_guard),
    ("03_ram_boot_guard", _check_ram_boot),
    ("04_remote_token_write_guard", _check_remote_guard),
    ("05_ndbg_parser_fixture", _check_ndbg_parse),
    ("06_stats_and_dmesg_parser", _check_stats_dmesg),
    ("07_health_invariants", _check_health),
    ("08_iperf3_json_parser", _check_iperf_parse),
    ("09_stats_median_bootstrap", _check_stats),
    ("10_threshold_boundaries", _check_thresholds),
    ("11_plan_skip_matrix_runbook", _check_plan),
    ("12_b6_fault_decision_table", _check_b6_decision),
    ("13_manifest_sha_atomic_push", _check_manifest_push),
    ("14_result_schema_and_exit_codes", _check_results),
    ("15_resume_idempotency", _check_resume),
    ("16_abba_interleaving", _check_order),
    ("17_static_source_safety", _check_static_safety),
    ("18_cli_gates_parsing", _check_gates_cli_parsing),
    ("19_repeats_count", _check_repeats_count),
    ("20_ab_switching_and_thresholds", _check_ab_switching_and_thresholds),
    ("21_missing_telemetry_failure", _check_missing_telemetry_failure),
    ("22_malformed_telemetry_resilience", _check_malformed_telemetry_resilience),
    ("23_cli_option_wiring", _check_cli_option_wiring),
]


def run_self_test(stream=None):
    results = []
    for name, fn in SELF_TEST_CHECKS:
        try:
            fn()
            results.append({"name": name, "status": "PASS", "detail": ""})
        except Exception as exc:  # noqa: BLE001
            results.append({"name": name, "status": "FAIL", "detail": f"{type(exc).__name__}: {exc}"})
    passed = sum(1 for r in results if r["status"] == "PASS")
    failed = len(results) - passed
    report = {
        "schema": SELFTEST_SCHEMA,
        "status": "PASS" if failed == 0 else "FAIL",
        "passed": passed,
        "failed": failed,
        "checks": results,
    }
    out = stream or sys.stdout
    out.write(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    return 0 if failed == 0 else 1


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _add_plan_args(p):
    p.add_argument("--gates", default=",".join(GATE_CASES))
    p.add_argument("--cases", default=None)
    p.add_argument("--arm-a", default="stock")
    p.add_argument("--arm-b", default="eagle")
    p.add_argument("--manifest", default=None)
    p.add_argument("--wifi7-client", default=None)
    p.add_argument("--allow-wifi7", action="store_true")
    p.add_argument("--fault-fixture", action="store_true")
    p.add_argument("--repeats", type=int, default=3)
    p.add_argument("--duration", type=int, default=30)
    p.add_argument("--warmup", type=int, default=5)
    p.add_argument("--seed", type=int, default=1710)
    p.add_argument("--json", action="store_true")


def _caps_from_dut(dut_host, host_if, wifi7_client, allow_iperf3="auto", topology=None):
    caps = default_capabilities(topology=topology)
    dut = {}
    if dut_host:
        try:
            transport = SshTransport(dut_host)
            mounts = transport.run("cat /proc/mounts", timeout=5)
            if mounts.returncode == 0:
                try:
                    assert_ram_boot(mounts.stdout)
                    if host_if:
                        assert_wired_iface(host_if)
                    caps["dut_ram_only"] = True
                    for tool in ("iperf3", "wg", "dae", "tc"):
                        r = transport.run(f"command -v {tool}", timeout=5)
                        dut[tool] = r.returncode == 0
                    caps["dut"] = dut
                    ndbg = transport.run(f"cat {DEBUG_ROOT}/stats", timeout=5)
                    caps["features"]["l4s_telemetry"] = "l4s" in (ndbg.stdout or "").lower()
                    caps["features"]["tunnel"] = False
                    caps["features"]["ecn"] = bool(shutil.which("tc"))
                    caps["features"]["wireguard"] = bool(shutil.which("wg")) and bool(dut.get("wg"))
                    caps["features"]["soe"] = False
                    caps["features"]["dae"] = bool(dut.get("dae"))
                except GuardError as exc:
                    caps["blocked"] = str(exc)
        except GuardError as exc:
            caps["blocked"] = str(exc)
    if host_if:
        try:
            assert_wired_iface(host_if)
            caps["host_if"] = host_if
        except GuardError as exc:
            caps["blocked"] = str(exc)
    return caps


def options_from_args(args):
    """Normalize argparse destination names to the execution option keys."""
    opts = dict(vars(args))
    if "duration_s" not in opts:
        opts["duration_s"] = opts.get("duration", 30)
    if "wdt_timeout_s" not in opts:
        opts["wdt_timeout_s"] = opts.get("wdt_timeout", 15.0)
    if "warmup_s" not in opts:
        opts["warmup_s"] = opts.get("warmup", 5)
    if "reload_resume_timeout_s" not in opts:
        opts["reload_resume_timeout_s"] = opts.get("reload_resume_timeout", 10.0)
    return opts


def _load_manifest_arms(args):
    if not args.manifest:
        return None, {}
    manifest = load_manifest(args.manifest)
    arms = {}
    for name in (args.arm_a, args.arm_b):
        if name in manifest["arms"]:
            arms[name] = manifest["arms"][name]
    return manifest, arms


def _manifest_hash(manifest):
    if manifest is None:
        return "none"
    return hashlib.sha256(
        json.dumps(manifest, sort_keys=True, ensure_ascii=False).encode()
    ).hexdigest()


def cmd_self_test(args):
    return run_self_test()


def cmd_plan(args):
    try:
        manifest, _ = _load_manifest_arms(args)
    except GuardError as exc:
        sys.stderr.write(f"preflight blocked: {exc}\n")
        return 2
    fault_fixture = bool(args.fault_fixture)
    if manifest is not None:
        fault_fixture = fault_fixture or any(
            (a or {}).get("fault_fixture") for a in manifest["arms"].values()
        )
    caps = default_capabilities()
    if manifest is not None:
        caps["dut"] = {"iperf3": False}
    try:
        plan = build_plan(
            gates=args.gates,
            cases=args.cases,
            arm_a=args.arm_a,
            arm_b=args.arm_b,
            repeats=args.repeats,
            seed=args.seed,
            caps=caps,
            wifi7_client=args.wifi7_client,
            allow_wifi7=args.allow_wifi7,
            fault_fixture=fault_fixture,
            manifest_arms=manifest["arms"] if manifest else {},
        )
    except GuardError as exc:
        sys.stderr.write(f"preflight blocked: {exc}\n")
        return 2
    if args.out:
        out = assert_workspace(args.out)
        atomic_write_json(out, plan)
    if args.json or args.out is None:
        sys.stdout.write(json.dumps(plan, ensure_ascii=False, indent=2) + "\n")
    return 0


def cmd_preflight(args):
    caps = _caps_from_dut(args.dut_host, args.host_if, args.wifi7_client)
    manifest, _ = _load_manifest_arms(args)
    result = {
        "schema": PREFLIGHT_SCHEMA,
        "workspace": str(ROOT),
        "host_tools": caps.get("host_tools"),
        "capabilities": caps,
        "manifest_ok": manifest is not None,
    }
    blocked = bool(caps.get("blocked"))
    if manifest is not None:
        for name in (args.arm_a, args.arm_b):
            arm = manifest["arms"].get(name)
            if not isinstance(arm, dict):
                blocked = True
                caps["blocked"] = f"arm_missing:{name}"
                break
            try:
                validate_arm_files(name, arm)
            except GuardError as exc:
                blocked = True
                caps["blocked"] = str(exc)
                break
    result["blocked"] = blocked
    if args.out:
        atomic_write_json(assert_workspace(args.out), result)
    if args.json or args.out is None:
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    return 2 if blocked else 0


def cmd_run(args):
    try:
        manifest, arms = _load_manifest_arms(args)
    except GuardError as exc:
        sys.stderr.write(f"preflight blocked: {exc}\n")
        return 2
    fault_fixture = bool(args.fault_fixture)
    if manifest is not None:
        fault_fixture = fault_fixture or any(
            (a or {}).get("fault_fixture") for a in manifest["arms"].values()
        )
    if args.dry_run:
        caps = default_capabilities(topology=args.topology)
        caps["blocked"] = None
        if args.host_if:
            try:
                assert_wired_iface(args.host_if)
            except GuardError as exc:
                caps["blocked"] = str(exc)
    else:
        caps = _caps_from_dut(
            args.dut_host, args.host_if, args.wifi7_client, topology=args.topology
        )
        caps["blocked"] = caps.get("blocked") or None
    if caps["blocked"]:
        sys.stderr.write(f"preflight blocked: {caps['blocked']}\n")
        return 2
    try:
        plan = build_plan(
            gates=args.gates,
            cases=args.cases,
            arm_a=args.arm_a,
            arm_b=args.arm_b,
            repeats=args.repeats,
            seed=args.seed,
            caps=caps,
            wifi7_client=args.wifi7_client,
            allow_wifi7=args.allow_wifi7,
            fault_fixture=fault_fixture,
            manifest_arms=manifest["arms"] if manifest else {},
        )
    except GuardError as exc:
        sys.stderr.write(f"preflight blocked: {exc}\n")
        return 2
    if args.dry_run:
        if args.out:
            atomic_write_json(assert_workspace(args.out), plan)
        sys.stdout.write(json.dumps(plan, ensure_ascii=False, indent=2) + "\n")
        return 0
    if manifest is None:
        sys.stderr.write("preflight blocked: --manifest required for real run\n")
        return 2
    options = options_from_args(args)
    config = {
        "gates": args.gates,
        "arm_a": args.arm_a,
        "arm_b": args.arm_b,
        "repeats": args.repeats,
        "duration": options["duration_s"],
        "wdt_timeout": options["wdt_timeout_s"],
        "warmup": options["warmup_s"],
        "topology": args.topology,
        "seed": args.seed,
    }
    out_base = assert_workspace(args.out or DEFAULT_OUT)
    run_dir = out_base / make_run_id(config=config)
    store = ResultStore(run_dir)
    manifest_hash = _manifest_hash(manifest)
    cfg_hash = config_hash(config)
    # Preflight: validate BOTH arms and only then touch the DUT.
    try:
        files_by_arm = {}
        for name in (args.arm_a, args.arm_b):
            spec = manifest["arms"].get(name)
            if not isinstance(spec, dict):
                raise PreflightBlocked(f"arm_missing:{name}")
            files_by_arm[name] = validate_arm_files(name, spec)
        if args.arm_a == args.arm_b:
            raise PreflightBlocked("identical_arms")
        transport = SshTransport(args.dut_host)
        mounts = transport.run("cat /proc/mounts", timeout=5)
        if mounts.returncode != 0:
            raise PreflightBlocked("ssh_unreachable")
        assert_ram_boot(mounts.stdout)
        manager = FirmwareManager(
            transport, args.arm_a, files_by_arm[args.arm_a], run_dir / "backup"
        )
        work = plan["work"]
        if not work:
            raise PreflightBlocked("empty_plan_work")
        if args.resume:
            summary_path = run_dir / "summary.partial.json"
            work, skipped = filter_resume(work, summary_path, manifest_hash, cfg_hash)
        else:
            skipped = []
        plan_to_run = dict(plan, work=work)
    except PreflightBlocked as exc:
        sys.stderr.write(f"preflight blocked: {exc}\n")
        return 2
    except GuardError as exc:
        sys.stderr.write(f"aborted: {exc}\n")
        return 3
    meta = {"manifest_hash": manifest_hash, "config_hash": cfg_hash, "run_id": run_dir.name}
    cells = []
    summary = None
    error_exc = None
    summary_exc = None
    restore_error = None
    try:
        try:
            cells = execute_plan(
                plan_to_run, transport, options, store=store,
                manager=manager, arm_files=files_by_arm,
            )
        except Exception as exc:  # noqa: BLE001 - always summarize and restore
            error_exc = exc
            sys.stderr.write(f"run error: {type(exc).__name__}: {exc}\n")
            cells = [
                make_cell(
                    "RUN", "RUN", "n/a", 0, "ERROR",
                    reason_code="run_exception",
                    reason=f"{type(exc).__name__}: {exc}",
                )
            ]
        try:
            all_cells = list(skipped) + cells
            summary = generate_report(all_cells, meta, run_dir)
            atomic_write_json(run_dir / "summary.partial.json", summary)
            store.write_json("plan.json", plan)
        except Exception as exc:  # noqa: BLE001
            summary_exc = exc
            sys.stderr.write(f"summary error: {type(exc).__name__}: {exc}\n")
    finally:
        if not args.keep_arm:
            try:
                manager.restore()
            except Exception as exc:  # noqa: BLE001
                restore_error = exc
        if restore_error is not None:
            try:
                store.write_text(
                    "restore_error.txt",
                    f"{type(restore_error).__name__}: {restore_error}\n",
                )
            except Exception:  # noqa: BLE001
                pass
    if restore_error is not None:
        sys.stderr.write(f"restore failed: {restore_error}\n")
        return 3
    if summary is None:
        sys.stderr.write(f"summary failed: {summary_exc}\n")
        return 1
    sys.stdout.write(
        json.dumps(
            {
                "run_dir": str(run_dir),
                "counts": summary["counts"],
                "exit_code": summary["exit_code"],
            },
            ensure_ascii=False, indent=2,
        ) + "\n"
    )
    return summary["exit_code"]


def cmd_resume(args):
    run_dir = assert_workspace(args.run_dir)
    summary_path = run_dir / "summary.partial.json"
    if not summary_path.is_file():
        summary_path = run_dir / "summary.json"
    if not summary_path.is_file():
        sys.stderr.write("summary missing\n")
        return 2
    summary = json.loads(summary_path.read_text(encoding="utf-8"))
    todo, skipped = filter_resume(
        summary.get("cells", []), summary_path,
        (summary.get("meta") or {}).get("manifest_hash"),
        (summary.get("meta") or {}).get("config_hash"),
    )
    out = {"run_dir": str(run_dir), "resumable": len(todo), "skipped": len(skipped)}
    sys.stdout.write(json.dumps(out, ensure_ascii=False, indent=2) + "\n")
    return 0


def cmd_report(args):
    run_dir = assert_workspace(args.run_dir)
    summary_path = run_dir / "summary.partial.json"
    if not summary_path.is_file():
        summary_path = run_dir / "summary.json"
    if not summary_path.is_file():
        sys.stderr.write("summary missing\n")
        return 2
    summary = json.loads(summary_path.read_text(encoding="utf-8"))
    out = generate_report(summary.get("cells", []), summary.get("meta", {}), run_dir)
    sys.stdout.write(json.dumps({"run_dir": str(run_dir), "counts": out["counts"], "exit_code": out["exit_code"]}, ensure_ascii=False, indent=2) + "\n")
    return out["exit_code"]


def build_parser():
    p = argparse.ArgumentParser(
        prog="bench_b1_b7.py",
        description="AN7581 NPU Phase 2-3 B1-B7 A/B interleaved HIL benchmark & B6 fault harness",
    )
    p.add_argument(
        "--self-test",
        action="store_true",
        help="run offline self-test (no hardware/network) and exit",
    )
    sub = p.add_subparsers(dest="cmd", required=False)

    st = sub.add_parser("self-test", help="run offline self-test (no hardware/network)")
    st.add_argument("--json", action="store_true", default=True)
    st.set_defaults(func=cmd_self_test)

    pf = sub.add_parser("preflight", help="read-only host/DUT capability probe")
    pf.add_argument("--dut-host", default=None)
    pf.add_argument("--host-if", default=None)
    pf.add_argument("--manifest", default=None)
    pf.add_argument("--wifi7-client", default=None)
    pf.add_argument("--arm-a", default="stock")
    pf.add_argument("--arm-b", default="eagle")
    pf.add_argument("--out", default=None)
    pf.add_argument("--json", action="store_true")
    pf.set_defaults(func=cmd_preflight)

    pl = sub.add_parser("plan", help="generate plan and structured SKIPs (offline)")
    _add_plan_args(pl)
    pl.add_argument("--out", default=None)
    pl.add_argument("--dry-run", action="store_true")
    pl.set_defaults(func=cmd_plan)

    rn = sub.add_parser("run", help="execute A/B interleaved HIL plan")
    _add_plan_args(rn)
    rn.add_argument("--dut-host", default="192.168.1.1")
    rn.add_argument("--host-if", default=None)
    rn.add_argument("--out", default=str(DEFAULT_OUT))
    rn.add_argument("--resume", action="store_true")
    rn.add_argument("--keep-arm", action="store_true")
    rn.add_argument("--fresh-boot-per-arm", action="store_true")
    rn.add_argument("--dry-run", action="store_true")
    rn.add_argument("--on-failure", choices=("restore", "quiesce"), default="restore")
    rn.add_argument("--peer", default=None)
    rn.add_argument("--topology", choices=("local", "lan-wan"), default=None)
    rn.add_argument("--reload-timeout-s", type=float, default=20.0)
    rn.add_argument("--reload-resume-timeout", type=float, default=10.0)
    rn.add_argument("--wdt-timeout", type=float, default=15.0)
    rn.add_argument("--soak-reloads", type=int, default=5)
    rn.add_argument("--temp-limit-c", type=float, default=90.0)
    rn.set_defaults(func=cmd_run)

    rs = sub.add_parser("resume", help="inspect resumable cells of a run")
    rs.add_argument("--run-dir", required=True)
    rs.set_defaults(func=cmd_resume)

    rp = sub.add_parser("report", help="regenerate summary.json/report.md from a run")
    rp.add_argument("--run-dir", required=True)
    rp.set_defaults(func=cmd_report)
    return p


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    if getattr(args, "self_test", False):
        return run_self_test()
    if not getattr(args, "cmd", None):
        parser.print_help()
        return 2
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
