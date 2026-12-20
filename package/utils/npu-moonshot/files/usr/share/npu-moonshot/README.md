# npu-moonshot

OpenWrt shell/helper package for the Airoha AN7581 / Gemtek XR1710G NPU
moonshot bring-up (Path A, Path B, debugfs/MIB/FastTable/AOT controls).

The package is architecture-independent (`PKGARCH:=all`) and touches runtime
state only: UCI/network state, XFRM entries, debugfs controls and optional
MMIO register access. By default it stages firewall UCI changes in RAM and
never commits them to the Flash-backed overlay; `npu-moonshot-dae-guard
enable/disable --persist` is an explicit opt-in that commits
`/etc/config/firewall`. No helper calls `mtd`, `sysupgrade`, `ubiformat`,
`nandwrite` or `fw_setenv`, and no firmware partition or bootloader state is
written.

## Contents

| Path | Purpose |
|---|---|
| `/usr/share/npu-moonshot/legacy/npu-moonshot-dae-guard` | Path A: `dae` DIRECT + fw4 flowtable/PPE verification and PPPoE hotplug guard |
| `/usr/share/npu-moonshot/legacy/npu-moonshot-soe-ipsec` | Path B: SOE IPv4 ESP tunnel packet-offload precheck/install/rollback |
| `/usr/share/npu-moonshot/legacy/npu-moonshot-ctl` | Debugfs, MIB13 AQM, MIB14 fault-inject, FastTable CIDR/banIP sync, AOT status |
| `/usr/share/npu-moonshot/common.sh` | Shared POSIX shell helpers |
| `/usr/share/npu-moonshot/README.md` | This document |

> **F30 path note:** These legacy shell helpers are installed under
> `/usr/share/npu-moonshot/legacy/` so `/usr/sbin/npu-moonshot-*` remains
> exclusively owned by the pure-Rust `xr-box` multi-call binary.

Package dependencies: `firewall4`, `nftables`, `ip-full`, `ethtool`, `tc-tiny`,
`kmod-nft-offload`, `kmod-nf-flow`.

## Building and Installing

From the OpenWrt tree:

```sh
# select CONFIG_PACKAGE_npu-moonshot=y in menuconfig, then:
make package/utils/npu-moonshot/compile V=s
```

Hardware runtime prerequisites:

- debugfs mounted at `/sys/kernel/debug` for telemetry/PPE/MIB14/AOT nodes.
- Root privileges for mutating commands (`enable`, `disable`, `install`,
  `rollback`, AQM/fault-inject/TR-471 writes, FastTable apply).
- The kernel interfaces named below must be present. Nodes such as `telemetry`,
  `hist`, `tr471`, `selfheal` and `emlsr` depend on the corresponding KERN-W3 /
  KERN-TLM host patches; Path B requires the SOE kernel branch to be merged.
- FastTable sync needs an executable host transport implementing the protocol
  in this document; the current tree does not yet provide a kernel transport.
  `--dry-run` works without it.

All commands support `-h`/`--help`. Exit codes are `0` success, `1` runtime or
validation failure, `2` usage error.

## Path A: `npu-moonshot-dae-guard`

Verifies that `dae` DIRECT traffic can return to the protocol stack and enter
the fw4 flowtable/PPE path, and guards the PPPoE flowtable membership.

```text
npu-moonshot-dae-guard check [--lan IFACE] [--wan IFACE] [--strict]
npu-moonshot-dae-guard hotplug [--lan IFACE] [--wan IFACE]
npu-moonshot-dae-guard enable [--no-reload] [--persist]
npu-moonshot-dae-guard disable [--no-reload] [--persist]
npu-moonshot-dae-guard flush-conntrack [--source CIDR]
npu-moonshot-dae-guard status
```

### check

`check` inspects, in order:

1. Board name (`/tmp/sysinfo/board_name`, fallback `ubus`).
2. LAN and WAN netdev existence. LAN defaults to `lan_interface` in
   `/etc/dae/config.dae` and then `br-lan`; WAN defaults to `ubus` L3 device,
   then `pppoe-wan`, then `wan`.
3. UCI defaults `firewall.@defaults[0].flow_offloading=1` and
   `flow_offloading_hw=1`; `bridge_flow_offloading=1` is checked on XR1710G.
4. The fw4 PPPoE include (`firewall.pppoe_flowtable.path` =
   `/etc/hotplug.d/firewall/54-pppoe-flowtable`, `enabled=1`) and guard files.
5. `dae` process presence.
6. `nft list flowtable inet fw4 ft`: flowtable exists, has `flags offload`, and
   lists the active WAN device.
7. `tc` on LAN/WAN: rejects shaper qdiscs (`tbf`, `htb`, `hfsc`, `cake`,
   `cake_mq`, `netem`, `mqprio`, `cbs`, `etf`, `taprio`) and ingress `police`;
   warns on `mirred`; checks for a `clsact`/`bpf` ingress filter on LAN.
8. PPE debugfs `/sys/kernel/debug/ppe/summary` readability.

Only `clsact` and `fq_codel` are harmless for the dae eBPF path. A blocking
shaper makes PPE offload fall back to software; the check reports it as FAIL.
`--strict` also turns warnings into a non-zero exit.

```sh
npu-moonshot-dae-guard check --lan br-lan --wan pppoe-wan --strict
```

### hotplug

The target image already ships `/etc/hotplug.d/firewall/54-pppoe-flowtable` and
`/etc/hotplug.d/iface/54-pppoe-flowtable`; this package intentionally does not
install a second parallel hotplug hook.

`hotplug` consumes the normal hotplug environment (`ACTION`, `INTERFACE`). On
fw4 reload/start/restart/includes or WAN `ifup`/`ifupdate`, it checks whether
the active WAN L3 device is in `inet fw4 ft`. If missing, it delegates once to
the existing firewall guard script under its lock, then re-checks. On success
it logs through `logger`; on failure it logs an error and exits non-zero.

```sh
ACTION=ifup INTERFACE=wan npu-moonshot-dae-guard hotplug --wan pppoe-wan
```

Optional event integration: replace the iface wrapper with a call to
`npu-moonshot-dae-guard hotplug` rather than adding a competing hook. The
default iface filter uses `NPU_DAE_GUARD_IFACE` (default `wan`).

### enable / disable / flush-conntrack

`enable` idempotently sets UCI `flow_offloading=1`, `flow_offloading_hw=1`,
`bridge_flow_offloading=1` (XR1710G only), and creates the fw4 PPPoE include
if missing (or re-enables it when pointing at `54-pppoe-flowtable`). By
default the UCI changes are staged in RAM only (discarded on reboot) and fw4
is reloaded; `--persist` explicitly commits firewall UCI to the Flash-backed
overlay, and `--no-reload` skips the reload. If
`firewall.pppoe_flowtable.path` already points somewhere else, `enable` fails
with a diagnostic instead of overwriting the operator-managed include.

`disable` is the Path A hardware rollback: it sets `flow_offloading_hw=0`,
stages the change in RAM (or commits with `--persist`) and reloads. Software
flow offloading and the PPPoE include remain.

`flush-conntrack` drops sticky flowtable/conntrack entries after changing dae
routing rules. `--source` limits the flush to an IPv4 CIDR.

```sh
npu-moonshot-dae-guard enable
npu-moonshot-dae-guard flush-conntrack --source 203.0.113.0/24
npu-moonshot-dae-guard disable
```

`status` prints a concise key=value summary for automation.

## Path B: `npu-moonshot-soe-ipsec`

Configures XFRM packet offload for the EN7581 SOE (`0x1fbfa000..0x1fbfa267`,
compatible `airoha,en7581-soe`). SOE is controlled by the ARM-side `airoha_eth`
driver; this helper configures XFRM and lets the driver program SOE. It does not
write the SOE register block directly and never programs NPU firmware.

```text
npu-moonshot-soe-ipsec [--dry-run] [--state-file FILE] COMMAND [OPTIONS]
```

`--dry-run` prints commands with all key material replaced by `0x<redacted>`
and makes no XFRM or state-file changes. Default state file:
`/var/run/npu-moonshot/soe-ipsec.state` (mode 0600, **no keys stored**).

### Required configuration

```text
--dev DEV            IPoE WAN netdev (wan/gdm2 or a DSA user port)
--local-ip IPv4      Local outer endpoint
--remote-ip IPv4     Remote outer endpoint
--ts-local CIDR      Local inner IPv4 selector
--ts-remote CIDR     Remote inner IPv4 selector
--key-out-file FILE  Outbound hex key file
--key-in-file FILE   Inbound hex key file
```

Other options:

```text
--spi-out SPI         Default 0x100 (nonzero, 32-bit; must differ from --spi-in)
--spi-in SPI          Default 0x200
--replay-window N     Inbound replay window: 0, 64, 128, 192 or 256
                      (default 64). Outbound SAs always use window 0 because
                      XFRM/iproute2 rejects a nonzero replay window for an
                      output SA.
--nat-t               Fixed RFC 3948 ESP-in-UDP 4500/4500 on both SAs
--alg gcm|cbc         Default gcm
--icv-bits N          64/96/128 for GCM; 96/128 for CBC per auth hash
--auth-alg sha1|sha256 CBC HMAC hash (default sha256)
--auth-key-out-file FILE / --auth-key-in-file FILE   CBC HMAC keys
--set-hw-offload      install: enable esp-hw-offload if off (dry-run only reports)
```

Key files are text hex, optional `0x` prefix, whitespace ignored. Use mode 0600.

- **GCM** (`--alg gcm`): `rfc4106(gcm(aes))`; key file is AES key + 4-byte salt:
  20, 28 or 36 bytes (AES-128/192/256). ICV 64, 96 or 128 bits.
- **CBC** (`--alg cbc`): `cbc(aes)` key 16/24/32 bytes plus `hmac(sha1)`
  20-byte key / 96-bit truncation, or `hmac(sha256)` 32-byte key / 128-bit
  truncation.

### precheck

Validates all static constraints first, then checks:

- netdev exists, `esp-hw-offload: on`, driver identity (warn if non-Airoha);
- `soe@1fbfa000` DT node and `airoha,en7581-soe` compatible;
- `iproute2` XFRM offload syntax (`ip-full`), `esp4_offload` module/built-in,
  and flowtable modules (warn if not visible);
- IPv4 default route does not use a PPPoE/PPP netdev;
- no conflicting SAs/policies for the requested SPIs/selectors.

```sh
npu-moonshot-soe-ipsec precheck \
  --dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
  --ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
  --key-out-file /etc/npu-moonshot/out.key \
  --key-in-file /etc/npu-moonshot/in.key
```

### install

`install` runs precheck and requires a free state file. It adds, under a lock:

1. outbound SA (`offload packet dev DEV dir out`, tunnel mode);
2. inbound SA (`offload packet dev DEV dir in`, tunnel mode);
3. inbound policy **without** offload (stays in software);
4. outbound policy with `offload packet dev DEV`.

If `--nat-t` is given, both SAs use `encap espinudp 4500 4500 0.0.0.0`; only
the fixed 4500/4500 mapping is supported. The script verifies the installed
state/policy via `ip xfrm state/policy list`. Any add or verification failure
rolls back entries created in this invocation. The state file is written only
after verification succeeds.

Verification expects the standard iproute2 output
`crypto offload parameters: dev DEV dir out|in mode packet` on both SAs and
`crypto offload parameters: dev DEV ... mode packet` on the outbound policy;
the inbound policy must have no offload line.

```sh
# AEAD AES-256-GCM, native ESP
npu-moonshot-soe-ipsec install \
  --dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
  --ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
  --key-out-file /etc/npu-moonshot/out.key \
  --key-in-file /etc/npu-moonshot/in.key

# CBC + HMAC with fixed NAT-T
npu-moonshot-soe-ipsec install \
  --dev wan --local-ip 192.0.2.10 --remote-ip 198.51.100.20 \
  --ts-local 10.0.0.0/24 --ts-remote 10.1.0.0/24 \
  --alg cbc --auth-alg sha256 --nat-t \
  --key-out-file /etc/npu-moonshot/cbc-out.key \
  --key-in-file /etc/npu-moonshot/cbc-in.key \
  --auth-key-out-file /etc/npu-moonshot/auth-out.key \
  --auth-key-in-file /etc/npu-moonshot/auth-in.key \
  --set-hw-offload
```

### rollback / status

`rollback` deletes the two policies and two SAs in reverse order, then removes
the state file. It reads selectors/SPIs from the state file unless supplied as
options. Entries already absent (`No such`) are ignored. It never flushes
unrelated XFRM state. With no state file and no selectors, it reports nothing to
roll back and exits 0. If deletion fails for another reason, the state file is
kept for retry.

```sh
npu-moonshot-soe-ipsec rollback
npu-moonshot-soe-ipsec rollback --dry-run
npu-moonshot-soe-ipsec status       # state file + `ip -s xfrm state list nokeys`
```

### Hard boundaries

The helper deliberately refuses or does not support:

- PPPoE/`ppp*` netdevs as the XFRM binding (use IPoE `wan`/gdm2 or DSA user);
- GRE, IPv6 outer/inner, transport mode, ESN, dynamic NAT-T ports, multi-SA
  bundles, mark/if_id, nonzero XFRM lifetimes (not exposed at all);
- AEAD algorithms other than `rfc4106(gcm(aes))`, other CBC/HMAC combinations,
  NULL encryption/authentication, replay window 32, or nonzero replay state;
- overwriting an existing SA/policy or installing while a state file exists
  (rollback first).

Inbound policy offload is not installed because SOE accepts outbound policy
offload only; the inbound policy remains in software for first-packet policy
validation and PPE flow learning.

## Control Helper: `npu-moonshot-ctl`

```text
npu-moonshot-ctl [--debugfs DIR] [--dry-run] COMMAND [ARGS]
```

Defaults: debugfs `/sys/kernel/debug` (override with `--debugfs` or
`NPU_MOONSHOT_DEBUGFS`). Nodes live under `<debugfs>/airoha_npu/`.

### Debugfs reads and TR-471 actions

```sh
npu-moonshot-ctl telemetry
npu-moonshot-ctl hist
npu-moonshot-ctl tr471
npu-moonshot-ctl selfheal
npu-moonshot-ctl emlsr
npu-moonshot-ctl ndbg
npu-moonshot-ctl show                 # all available nodes with headers
npu-moonshot-ctl read telemetry       # whitelisted node name
npu-moonshot-ctl print telemetry hist # one or more whitelisted nodes
npu-moonshot-ctl list                 # availability report
npu-moonshot-ctl status               # debugfs + transport availability
npu-moonshot-ctl tr471 start [KEY=VALUE ...] | stop | clear
```

Reads fail non-zero with `debugfs node not available` when the node is absent
(for example when the host patch is not loaded or the node is busy). `tr471`
writes go to the root-only kernel debugfs node (mode 0600). `start` accepts
optional configuration overrides: `mode`, `frame_len` (alias `len`), `count`,
`rate_pps`, `rate_bps`, `burst`, `test_id` (alias `id`), `channel`,
`tmpl_addr`, `tmpl_len`, `seq_off`, `patch_cnt`, `patch_off0`, `patch_val0`,
`patch_off1`, `patch_val1`, `timeout_ms`. The kernel validates the fields
against the firmware limits and writes them before bumping `cmd_gen`;
`stop` and `clear` take no arguments. `--dry-run` prints the planned write
without changing it and works even when the node is absent.

### MIB13 AQM

```sh
npu-moonshot-ctl aqm status
npu-moonshot-ctl aqm on                # set EN, preserving existing flags
npu-moonshot-ctl aqm on EN,BRIDGE_L4S,STA_DROP,STA_ECN
npu-moonshot-ctl aqm flags STA_ECN,DEBUG,EN
npu-moonshot-ctl aqm off               # clear EN, keep other flag bits
```

MIB13 is at `0x1EC0C174`:

```text
[31:24] magic 0xA5   [23:16] epoch   [15:8] reserved 0   [7:0] flags
flags: bit0 EN, bit1 BRIDGE_L4S, bit2 STA_DROP, bit3 STA_ECN,
       bit4 CLASSIC_ECN, bit5 DEBUG
```

Each changed write increments the 8-bit epoch, keeps reserved bits zero, and
is read back and compared. If the readback differs, the command fails non-zero.
`aqm on` with no list preserves existing valid flags and sets `EN` (or writes
`EN` only when MIB13 has no valid magic). `aqm on LIST` sets `EN` plus the
listed flags. `aqm flags LIST` replaces the full flag set. Flags are
case-insensitive and comma- or space-separated.

MIB13 transport is selected in this order:

1. `$NPU_MOONSHOT_MIB_HELPER` (or executable `/usr/libexec/npu-moonshot-mib`):
   - `HELPER read 13` prints a hex or decimal 32-bit word;
   - `HELPER write 13 0xVALUE` writes the word and exits 0/non-zero.
2. `devmem 0x1EC0C174 32` / `devmem 0x1EC0C174 32 0xVALUE` with `/dev/mem`
   (`NPU_MOONSHOT_DEVMEM` can point to a different devmem binary).

Direct `/dev/mem` access is a bring-up fallback. It bypasses host-driver
regmap/locking and depends on kernel `devmem` support and permissions; prefer
a kernel MIB helper when available. No Flash is involved.

### MIB14 fault-inject

```sh
npu-moonshot-ctl fault-inject 6 stall 500
npu-moonshot-ctl fault-inject 5 trap 0
npu-moonshot-ctl fault-inject 6 trap-stall 2000
npu-moonshot-ctl fault-inject --hart 6 --mode trap --duration 0
npu-moonshot-ctl fault-inject clear
```

MIB14 is at `0x1EC0C178`:

```text
[31:16] magic 0xB600
[15:12] mode (1=STALL_SAFE, 2=TRAP_ILLEGAL, 3=TRAP_STALL)
[11:8]  target hart (6 is bypassable; 5 is report-only)
[7:0]   duration in 100 ms units (0=immediate, max 255=25.5 s)
```

This helper writes **only** the root-only debugfs gate
`/sys/kernel/debug/airoha_npu/fault_inject`, which exists only in test builds
or when `w3_fault_inject=1` (module parameter/build option) is enabled. It never
falls back to direct MMIO, so a production image without that gate keeps the
fault-inject code compiled out. Accepted harts are 5 and 6. `--mode` maps
`trap-stall`/`trap_stall` to the debugfs token `trap_stall`. Duration is
0..25500 ms; the kernel converts it to MIB14's 8-bit duration field with
round-up in 100 ms units. `clear` writes `0` (the kernel also accepts `clear`).
Use `selfheal` afterward to read inject ack/result, bypass state and Q8
notifications.

### FastTable CIDR / banIP sync

```sh
# Inspect a host transport (not required for --dry-run)
npu-moonshot-ctl ft status --transport /path/to/ft-transport

# Validate and print a full-replace plan
npu-moonshot-ctl ft sync --banip-dump /tmp/banip.nft --dry-run
npu-moonshot-ctl ft sync --banip-dump /tmp/banip.nft --dry-run --max-entries 800

# Custom CIDRs (domain:cidr or CIDR with --domain)
npu-moonshot-ctl ft sync --cidr acl_src:198.51.100.0/24 --dry-run
npu-moonshot-ctl ft sync --cidr-file /etc/npu-moonshot/cidrs.txt --dry-run

# Apply the live `inet banIP` table through the executable transport
npu-moonshot-ctl ft sync --banip --transport /usr/libexec/npu-moonshot-fasttab-transport
```

Supported domains: `acl_src` (aliases `src`, `1`), `acl_dst` (`dst`, `2`),
`direct` (`dir`, `0`). CIDR files contain one `DOMAIN CIDR` or bare `CIDR` per
line (`#` comments allowed); bare CIDRs use `--domain` (default `acl_src`).
Only IPv4 is synced by this helper; IPv6, ranges and malformed entries are
skipped with warnings (or rejected for explicit `--cidr`/CIDR-file input).

banIP import parses plain `nft list table inet banIP` (or `--banip-dump FILE`):

- non-negated `drop`/`reject`/`goto _reject` rules with `ip saddr @set` map to
  `acl_src`; `ip daddr @set` map to `acl_dst`;
- negated (`!=`) and `accept` rules such as allowlists are ignored;
- sets of type `ipv4_addr` and `ether_addr . ipv4_addr` are supported;
- IPv6 sets/elements, ranges and unsupported set types are skipped with
  warnings; an import with no IPv4 entries is refused to avoid an accidental
  empty flush.

The generated table is a complete replacement, fail-closed sequence:

```text
set-enabled 0
set-direct 0
flush 0
insert v4 DOMAIN PLEN NETWORK
...
set-direct 1      # only with --allow-direct, direct entries, and table enable
set-enabled 1
```

`--no-enable` stops after inserts and leaves the table disabled. Capacity guards:
default `--max-entries 800` (conservative for the 16 KiB table; raise explicitly
if your layout/capacity is verified) and at most 8 distinct IPv4 prefix lengths
per domain. `direct` entries require `--allow-direct`; when set, any skipped
banIP entry makes the command refuse because ACL coverage would be incomplete.
Only after a successful apply does `--allow-direct` set the DIRECT trust bit.

The transport is invoked as `TRANSPORT OPCODE ARG...`:

```text
info
stats
set-enabled 0|1
set-direct 0|1
flush 0
insert v4 DOMAIN PLEN NETWORK
delete v4 DOMAIN PLEN NETWORK
```

`info` is probed before any mutation. Non-zero exit means failure. On any
failure during apply, the helper attempts `set-direct 0` followed by
`set-enabled 0` and exits non-zero, leaving host nftables as the authoritative
path. Default transport path: `/usr/libexec/npu-moonshot-fasttab-transport`
(override with `--transport` or `NPU_MOONSHOT_FT_TRANSPORT`). `--dry-run` prints
the plan to stdout, diagnostics to stderr, and needs no transport or root.

### AOT operator status

```sh
npu-moonshot-ctl aot status
npu-moonshot-ctl aot status --transport /path/to/aot-status-helper
```

Resolution order:

1. `/sys/kernel/debug/airoha_npu/operator`, then `.../aot` (if present);
2. `operator`/`AOT` lines from `telemetry` and `selfheal`;
3. executable status helper (`--transport`, `NPU_MOONSHOT_AOT_TRANSPORT`, or
   `/usr/libexec/npu-moonshot-aot-status`) invoked with `status`.

The helper does not read `OP_CTRL`/`OP_SLOT` SRAM directly; the host driver or
status transport must expose that information. If none of the sources exists,
the command exits non-zero with an explicit unavailable message.

## Offline Validation and Test Hooks

Run the package smoke test from the repository tree (no root, no hardware):

```sh
sh package/utils/npu-moonshot/tests/smoke.sh
```

It runs `sh -n` on all shell files, uses `shellcheck -x -s sh` when installed,
and exercises the helpers against temporary sysfs/debugfs/UCI/XFRM/banIP
fixtures and fake `PATH` commands. It validates Path A check/shaper/hotplug
behaviour, Path B command generation, transactional install/rollback, MIB13
epoch/flags, MIB14 validation, banIP parsing/capacity/DIRECT gating and
FastTable transport fail-closed behaviour.

Environment variables useful for integration/testing:

| Variable | Used by | Meaning |
|---|---|---|
| `NPU_SYSROOT` | all helpers | Prefix for `/sys`, `/proc`, `/etc`, `/var`, `/dev` paths |
| `NPU_MOONSHOT_LIB` | all helpers | Override `common.sh` location when running from the source tree |
| `NPU_MOONSHOT_DEBUGFS` | `ctl` | Override debugfs mount point |
| `NPU_MOONSHOT_MIB_HELPER` | `ctl` | MIB13 read/write helper (`read 13` / `write 13 VALUE`) |
| `NPU_MOONSHOT_DEVMEM` | `ctl` | Alternate devmem executable for the MIB13 fallback |
| `NPU_MOONSHOT_FT_TRANSPORT` | `ctl` | Default FastTable transport executable |
| `NPU_MOONSHOT_AOT_TRANSPORT` | `ctl` | Default AOT status helper executable |
| `NPU_DAE_GUARD_IFACE` | `dae-guard` | Logical netifd WAN interface for hotplug filter (default `wan`) |

If debugfs is not mounted:

```sh
mount -t debugfs none /sys/kernel/debug
```

## Operational Notes

- **Runtime-only by default.** No script calls `mtd`, `sysupgrade`, `ubiformat`,
  `nandwrite`, `fw_setenv`, or writes under `/lib/firmware`; firmware
  loading/reload is out of scope. `dae-guard enable/disable` stage firewall
  UCI in RAM; pass `--persist` only when a Flash-backed firewall config change
  is intended.
- **Path A stickiness.** Once fw4 installs a DIRECT flow in PPE, later packets
  bypass dae until conntrack/flowtable expiry; use `flush-conntrack` after
  routing-rule changes.
- **Path B binding.** Bind to IPoE `wan`/gdm2 or a DSA user port. A PPPoE L3
  device (`pppoe-wan`) is rejected because current SOE has no proxy binding for
  it; GRE, IPv6 outer/inner, transport mode, ESN and dynamic NAT-T ports remain
  out of scope.
- **MIB13/MIB14 numbering.** MIB13 is AQM/L4S; MIB14 is B6 fault injection
  (the earlier draft assignment of fault injection to MIB13 is superseded).
- **SNAT/no NAT?** This helper installs the XFRM state/policies only; host
  forwarding/NAT and WAN RPDB rules remain your firewall's responsibility.
