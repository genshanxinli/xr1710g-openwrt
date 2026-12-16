#!/usr/bin/env python3
"""XR1710G v3 memory budget / gate helper (draft, stdlib only).

Usage:
  python3 mem_budget.py dts
  python3 mem_budget.py budget [--memtotal 1822]
  python3 mem_budget.py check --profile A|B|C|Amax|Bmax [--meminfo /proc/meminfo]
                             [--vmstat /proc/vmstat]
                             [--meminfo-before FILE --vmstat-before FILE]

Note: the 2048 MiB physical ledger assumes MemTotal=1822 MiB (same-family
boot-log evidence used as the v3 budget denominator). If the XR1710G
/proc/meminfo MemTotal differs, pass --memtotal to rescale the gate and
update the "memfree" row of the profile accordingly; never hide the delta.
"""
import argparse
import os
import re
import sys

MIB = 1024 * 1024
PHYS = 2048
# Exact DTS reserved-memory nodes (source + compiled DTB checked):
# name: (base, size_bytes, no_map)
DTS_NODES = {
    "atf@80000000":        (0x80000000, 0x200000, True),
    "npu-binary@84000000": (0x84000000, 0xa00000, True),
    "ramoops@86ff0000":    (0x86ff0000, 0x10000, True),
    "qdma0-buf@87000000":  (0x87000000, 0x2000000, True),
    "qdma1-buf@89000000":  (0x89000000, 0x1000000, True),
    "npu-dma(dynamic)":    (0x91000000, 0xc00000, True),  # alloc-ranges 0x91000000+0x2f000000
    "npu-pkt@8a000000":    (0x8a000000, 0x2c00000, True),
    "npu-txpkt@8cc00000":  (0x8cc00000, 0x4000000, True),
    "npu-txbufid@90c00000":(0x90c00000, 0x7000, True),
    "npu-ba@90c07000":     (0x90c07000, 0x200000, True),
}
DTS_NO_MAP_MIB = sum(sz for _, sz, nm in DTS_NODES.values() if nm) / MIB  # 182.08984375

# Physical ledger outside Linux-managed MemTotal (v3 denominator 1822 MiB):
BOOT_FIXED_MIB = 44   # kernel image net (~13.56) + DTB + vmemmap(~32, 64B/page) + SWIOTLB/early PT etc.; calibrated to same-family evidence; HIL re-measure!
MEMTOTAL_DEFAULT = 1822

# All values are MiB. Every profile must sum to 1822 inside MemTotal, plus
# 182 (DTS no-map) + 44 (boot fixed) = 2048 MiB physical.
PROFILES = {
    "A": {
        "name": "clean 转发档（cache/本分，默认档）",
        "SUnreclaim": 64,      # kernel+driver+network unreclaimable slab / kernel stacks
        "SReclaimable": 24,    # dentry/inode slabs
        "PageTables_vmalloc": 20,  # PageTables + vmalloc + percpu + misc
        "services": 64,        # wpad/netifd/dnsmasq/ubus/rpcd/uhttpd/ssh/procd/logd/usteer...
        "conntrack": 24,       # cap ~64k flows
        "nft": 24,             # ACL sets ~1M v4 entries
        "skb": 32,             # skb/socket/qdisc/neigh buffers
        "npu_status": 4,       # host-side NPU status/telemetry shadow (NPU SRAM/Arena not counted here)
        "ring": 512,           # memfd/vmalloc sampled telemetry+pcap ring (Shmem)
        "fts_index": 128,      # read-only FTS5/BM25 index file on UBI (file cache)
        "other_file_cache": 192,  # rootfs squashfs/docs/logs/firmware archive (file cache, UBI-bound)
        "tmpfs": 16,           # bounded /tmp scratch (Shmem, not reclaimable without swap)
        "llm_weights": 0,
        "llm_rt": 0,
    },
    "B": {
        "name": "遥测/ACL 重载档（heavy，需明确消费者）",
        "SUnreclaim": 72,
        "SReclaimable": 32,
        "PageTables_vmalloc": 28,
        "services": 64,
        "conntrack": 96,       # cap 262,144 flows
        "nft": 192,            # ~4M IPv4 prefixes / big banIP-ACL sets
        "skb": 96,
        "npu_status": 8,
        "ring": 640,
        "fts_index": 96,
        "other_file_cache": 160,
        "tmpfs": 16,
        "llm_weights": 0,
        "llm_rt": 0,
    },
    "C": {
        "name": "夜间 1B 本地 AI 档（v3 默认关闭；opt-in 维护窗口，需另批）",
        "SUnreclaim": 64,
        "SReclaimable": 16,
        "PageTables_vmalloc": 24,
        "services": 64,
        "conntrack": 16,
        "nft": 16,
        "skb": 24,
        "npu_status": 4,
        "ring": 64,
        "fts_index": 0,        # RAG/index must be unloaded in C
        "other_file_cache": 64,
        "tmpfs": 8,
        "llm_weights": 768,    # 1B Q4_K_M RAM-loaded (shmem/anon); NOT file page cache (does not fit 439 MiB UBI)
        "llm_rt": 320,         # KV@2K q8 cache + graph/activations/runtime/batch buffers
    },
    # v3 新增“拉满档”：在 A/B 基础上只扩大有界采样/取证环，并把 MemFree 压到 3% 左右；
    # 必须由真实消费者排空/读取环，并支持紧急收缩；不是默认验收档。
    "Amax": {
        "name": "A-max 拉满档（有界取证/采样环 1175 MiB；MemFree 55；需真实消费者）",
        "SUnreclaim": 64,
        "SReclaimable": 24,
        "PageTables_vmalloc": 20,
        "services": 64,
        "conntrack": 24,
        "nft": 24,
        "skb": 32,
        "npu_status": 4,
        "ring": 1175,
        "fts_index": 128,
        "other_file_cache": 192,
        "tmpfs": 16,
        "llm_weights": 0,
        "llm_rt": 0,
    },
    "Bmax": {
        "name": "B-max 拉满档（有界取证/采样环 907 MiB；MemFree 55；需真实消费者）",
        "SUnreclaim": 72,
        "SReclaimable": 32,
        "PageTables_vmalloc": 28,
        "services": 64,
        "conntrack": 96,
        "nft": 192,
        "skb": 96,
        "npu_status": 8,
        "ring": 907,
        "fts_index": 96,
        "other_file_cache": 160,
        "tmpfs": 16,
        "llm_weights": 0,
        "llm_rt": 0,
    },
}
# MemFree target (MiB) is the balancing row per profile; computed so the
# managed sum equals MemTotal_DEFAULT. Derived with budget().
PROFILE_MEMFREE = {"A": 718, "B": 322, "C": 370, "Amax": 55, "Bmax": 55}
FILE_CACHE_KEYS = ("fts_index", "other_file_cache")


def exact_dts():
    print("DTS reserved-memory (no-map) exact ledger:")
    total = 0
    for name, (base, size, nm) in DTS_NODES.items():
        total += size if nm else 0
        print(f"  {name:24s} base=0x{base:08x} size=0x{size:08x} "
              f"({size/1024:9.2f} KiB, {size/MIB:8.4f} MiB) no-map={nm}")
    print(f"  TOTAL no-map = {total} B = {total/1024:.2f} KiB = {total/MIB:.8f} MiB")
    print(f"  low 1 GiB reserved rate = {total/MIB/1024*100:.2f}% (warning >=30%)")
    print(f"  2048 - no-map = {2048 - total/MIB:.8f} MiB (v2 called this ~1866 MiB; "
          "this is NOT MemTotal because kernel image/vmemmap/DTB/SWIOTLB/page tables still reserve memory)")


def budget(memtotal):
    fixed_boot = PHYS - DTS_NO_MAP_MIB - memtotal
    if fixed_boot < 0:
        raise SystemExit("memtotal too large for physical ledger")
    print(f"Physical={PHYS} MiB | DTS no-map={DTS_NO_MAP_MIB:.2f} MiB | "
          f"boot/kernel fixed={fixed_boot:.2f} MiB | Linux MemTotal={memtotal} MiB")
    print("(Memo: 1866 MiB = 2048-182.09 only; it omits kernel/vmemmap/etc. "
          "Same-family log first number 1865476K is boot nr_free_pages, not MemTotal.)\n")
    rows = [
        ("DTS reserved-memory no-map (exact 182.0898; ATF+npu+qdma+wifi)", "dts"),
        ("Boot/kernel fixed (kernel image net+DTB+vmemmap+SWIOTLB+early PT)", "boot"),
        ("SUnreclaim slab + kernel stacks/drivers", "SUnreclaim"),
        ("SReclaimable slab (dentry/inode)", "SReclaimable"),
        ("PageTables+vmalloc+percpu+misc", "PageTables_vmalloc"),
        ("Base services anon RSS", "services"),
        ("conntrack", "conntrack"),
        ("nftables/ACL sets", "nft"),
        ("skb/socket/qdisc/neigh", "skb"),
        ("NPU host status/telemetry shadow", "npu_status"),
        ("Host telemetry/pcap sampling ring (Shmem)", "ring"),
        ("  of which local RAG/BM25 index (file cache)", "fts_index"),
        ("  of which other warm file cache (rootfs/docs/logs/fw)", "other_file_cache"),
        ("tmpfs scratch (Shmem)", "tmpfs"),
        ("Optional 1B model weights (RAM, not page cache)", "llm_weights"),
        ("Optional 1B KV/runtime/scratch", "llm_rt"),
        ("MemFree / unallocated safety headroom", "memfree"),
    ]
    totals = {p: 0.0 for p in PROFILES}
    for label, key in rows:
        vals = []
        for p, d in PROFILES.items():
            if key == "dts":
                v = DTS_NO_MAP_MIB
            elif key == "boot":
                v = fixed_boot
            elif key == "memfree":
                v = PROFILE_MEMFREE[p]
            else:
                v = d[key]
            totals[p] += v
            vals.append(f"{v:8.1f}")
        print(f"{label:66s} " + " ".join(f"{p}:{v}" for p, v in zip(PROFILES, vals)))
    for p in PROFILES:
        print(f"  SUM {p} = {totals[p]:.2f} MiB (must equal 2048.00; tolerance {abs(totals[p]-PHYS):.3f})")
        if abs(totals[p] - PHYS) > 1e-6:
            raise SystemExit(f"profile {p} does not sum to 2048 MiB")
    print("\nDerived (MiB):")
    for p, d in PROFILES.items():
        filecache = sum(d[k] for k in FILE_CACHE_KEYS)
        shmem = d["ring"] + d["tmpfs"]
        memfree = PROFILE_MEMFREE[p]
        # Approximate MemAvailable: free - reserve(~10) + ~95% file cache + ~95% SRecl
        avail = memfree - 10 + 0.95 * filecache + 0.95 * d["SReclaimable"]
        util = (memtotal - memfree) / memtotal * 100
        anon_like = d["services"] + d["SUnreclaim"] + d["PageTables_vmalloc"] + d["llm_rt"] + d["llm_weights"]
        print(f"  {p}: file_cache={filecache} MiB, Shmem(ring+tmpfs)={shmem} MiB, "
              f"Cached(incl Shmem)~{filecache+shmem} MiB, MemFree={memfree} MiB, "
              f"MemAvailable_est~{avail:.0f} MiB, util={(util):.1f}%, "
              f"model={d['llm_weights']+d['llm_rt']} MiB, anon_like={anon_like} MiB")
    print(f"\n50% page-cache target: {memtotal//2} MiB (v2: 933 MiB at 1866); "
          f"MemFree<=3% gate: <= {0.03*memtotal:.1f} MiB (v2: 55 MiB at 1866)")
    print("NOTE: MemAvailable is derived from MemFree + reclaimable file cache/SRecl - reserve;"
          " it is NOT a separate physical pool and must not be added to page cache again.")


def parse_meminfo(path):
    out = {}
    with open(path) as f:
        for line in f:
            m = re.match(r"^(\w+):\s+(\d+)\s+kB", line)
            if m:
                out[m.group(1)] = int(m.group(2))  # KiB
    return out


def parse_vmstat(path):
    out = {}
    with open(path) as f:
        for line in f:
            parts = line.split()
            if len(parts) == 2:
                try:
                    out[parts[0]] = int(parts[1])
                except ValueError:
                    pass
    return out


def check(profile, memtotal, meminfo_path, vmstat_path, before_mi=None, before_vm=None):
    d = PROFILES[profile]
    mi = parse_meminfo(meminfo_path)
    vm = parse_vmstat(vmstat_path)
    def kb(name):
        return mi.get(name, 0) / 1024.0
    mt = kb("MemTotal") if "MemTotal" in mi else memtotal
    free = kb("MemFree"); avail = kb("MemAvailable")
    cached = kb("Cached"); shmem = kb("Shmem"); srecl = kb("SReclaimable"); sunrecl = kb("SUnreclaim")
    anon = kb("AnonPages"); pt = kb("PageTables"); slab = kb("Slab")
    filecache = max(0.0, cached - shmem)
    used = mt - free
    print(f"Live snapshot: MemTotal={mt:.0f} MiB (budget {memtotal}), MemFree={free:.0f}, "
          f"MemAvailable={avail:.0f}, Cached={cached:.0f}, Shmem={shmem:.0f}, "
          f"true_file_cache(Cached-Shmem)={filecache:.0f}, Slab={slab:.0f}, "
          f"SReclaimable={srecl:.0f}, SUnreclaim={sunrecl:.0f}, AnonPages={anon:.0f}, "
          f"PageTables={pt:.0f}")
    print(f"  util=(MemTotal-MemFree)/MemTotal={(used/mt*100 if mt else 0):.1f}% "
          f"(do NOT gate on this alone); 50%-of-actual-MemTotal={mt//2:.0f} MiB")
    fails = []
    if avail < 300:
        fails.append(f"MemAvailable {avail:.0f} < 300 MiB hard floor")
    # profile-specific advisory floors
    if profile in ("A", "Amax"):
        if profile == "A" and avail < 600:
            fails.append(f"[A] MemAvailable {avail:.0f} < 600 MiB recommended")
        if filecache < 256:
            fails.append(f"[{profile}] true file cache {filecache:.0f} < 256 MiB target (fails only when warmed file exists)")
        shmem_cap = 560 if profile == "A" else 1250
        if shmem > shmem_cap:
            fails.append(f"[{profile}] Shmem {shmem:.0f} > cap {shmem_cap} MiB")
        if profile == "Amax" and free > 0.03 * mt + 1:
            fails.append(f"[Amax] MemFree {free:.0f} MiB > 3% of MemTotal (maxed profile requires full ring)")
    elif profile in ("B", "Bmax"):
        if profile == "B" and avail < 500:
            fails.append(f"[B] MemAvailable {avail:.0f} < 500 MiB (hard floor 300)")
        shmem_cap = 700 if profile == "B" else 1000
        if shmem > shmem_cap:
            fails.append(f"[{profile}] Shmem {shmem:.0f} > cap {shmem_cap} MiB")
        if profile == "Bmax" and free > 0.03 * mt + 1:
            fails.append(f"[Bmax] MemFree {free:.0f} MiB > 3% of MemTotal (maxed profile requires full ring)")
    else:
        if avail < 300:
            fails.append(f"[C] MemAvailable {avail:.0f} < 300 MiB")
        if anon + shmem - filecache > 1400:
            fails.append(f"[C] non-reclaimable task memory > 1400 MiB")
    # cumulative counters: hard gate
    gate_events = ["oom_kill", "allocstall_dma", "allocstall_dma32", "allocstall_normal",
                   "allocstall_movable", "compact_stall", "compact_fail"]
    for k in gate_events:
        if vm.get(k, 0) != 0:
            fails.append(f"vmstat {k}={vm.get(k)} != 0 (must be 0 in steady window)")
    if vm.get("pgsteal_direct", 0) != 0 or vm.get("pgscan_direct", 0) != 0:
        fails.append(f"direct reclaim active: pgscan_direct={vm.get('pgscan_direct')} "
                     f"pgsteal_direct={vm.get('pgsteal_direct')}")
    if before_vm is not None:
        prev = parse_vmstat(before_vm)
        for k in ["oom_kill", "allocstall_dma", "allocstall_dma32", "allocstall_normal",
                  "allocstall_movable", "pgscan_direct", "pgsteal_direct", "compact_stall"]:
            delta = vm.get(k, 0) - prev.get(k, 0)
            if delta != 0:
                fails.append(f"vmstat delta {k}=+{delta} over window (must be 0)")
        ks_delta = (vm.get("pgscan_kswapd", 0) + vm.get("pgsteal_kswapd", 0)) - (
            prev.get("pgscan_kswapd", 0) + prev.get("pgsteal_kswapd", 0))
        if ks_delta > 0:
            print(f"  WARN: kswapd activity pgscan+pgsteal delta={ks_delta} pages over window; "
                  "compare against duration and B1/B3 (target 0 in clean, steady).")
    if vm.get("pgmajfault", 0) and before_vm is not None:
        prev = parse_vmstat(before_vm)
        dt = vm.get("pgmajfault", 0) - prev.get("pgmajfault", 0)
        print(f"  info: pgmajfault delta={dt} (rate depends on window; target <50/s steady)")
    print("  Gate:", "PASS" if not fails else "FAIL")
    for f in fails:
        print("   -", f)
    print("  PSI prerequisite: if /proc/pressure/memory is absent (CONFIG_PSI=n), "
          "PSI thresholds are NOT valid; use this vmstat/meminfo gate or rebuild with CONFIG_PSI=y.")
    return 0 if not fails else 1


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("dts")
    b = sub.add_parser("budget")
    b.add_argument("--memtotal", type=int, default=MEMTOTAL_DEFAULT)
    c = sub.add_parser("check")
    c.add_argument("--profile", choices=sorted(PROFILES), required=True)
    c.add_argument("--memtotal", type=int, default=MEMTOTAL_DEFAULT)
    c.add_argument("--meminfo", default="/proc/meminfo")
    c.add_argument("--vmstat", default="/proc/vmstat")
    c.add_argument("--meminfo-before")
    c.add_argument("--vmstat-before")
    a = ap.parse_args()
    if a.cmd == "dts":
        exact_dts()
    elif a.cmd == "budget":
        budget(a.memtotal)
    elif a.cmd == "check":
        sys.exit(check(a.profile, a.memtotal, a.meminfo, a.vmstat,
                       a.meminfo_before, a.vmstat_before))


if __name__ == "__main__":
    main()
