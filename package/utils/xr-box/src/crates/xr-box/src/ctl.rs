//! `xr-box ctl` applet — pure-Rust replacement for `npu-moonshot-ctl` (1,258 LOC).

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::abi::{
    crc32_update, decode_mib13_epoch, encode_mib13, RoDramWindow, WrDramWindow,
    AQM_MIB_FLAG_BRIDGE_L4S, AQM_MIB_FLAG_CLASSIC_ECN, AQM_MIB_FLAG_DEBUG, AQM_MIB_FLAG_EN,
    AQM_MIB_FLAG_STA_DROP, AQM_MIB_FLAG_STA_ECN, CTL_ABI_VERSION_V2, MAX_DRAM_XFER,
    MIB30_FLAG_DP_ARENA_EN, MIB30_IDX, MIB30_MAGIC_MASK, MIB30_MAGIC_SHIFT, MIB30_MASK,
    MIB30_V2_MAGIC, MIB30_VALID_FLAGS_MASK,
};
use crate::common::{normalize_cidr, parse_u32, valid_ifname};
use crate::transport::{DeviceTransport, MockTransport, NpuTransport};

/// `SUPER-05` `DP_Arena` 6-slot geometry aligned 1:1 with `abi::WrDramWindow::DpArena` (1 MiB).
pub const DP_ARENA_S2_S3_OFFSET: u32 = 0x0008_0000; // 512 KiB (phys 0x840C_0000)
pub const DP_ARENA_S2_S3_BYTES: u32 = 0x0004_0000; // 256 KiB (0x840C_0000..0x840F_FFFF)
pub const DP_ARENA_S4_OFFSET: u32 = 0x000C_0000; // 768 KiB (128 KiB, S4 ⊥ (S2 | S3))
pub const DP_ARENA_S5_OFFSET: u32 = 0x000E_0000; // 896 KiB (128 KiB, permanent 0 B moat)
pub const DP_ARENA_S5_BYTES: u32 = 0x0002_0000; // 128 KiB (0x8412_0000..0x8413_FFFF)
pub const DP_ARENA_ZERO_CHUNK_BYTES: usize = MAX_DRAM_XFER; // 4096 B, 64 B aligned
pub const NPU_CLK_LOCKED_MHZ: u32 = 800;

pub const BENCH_MIN_DURATION_SECS: u32 = 1;
pub const BENCH_MAX_DURATION_SECS: u32 = 60;
pub const BENCH_MIN_RATE_MBPS: u32 = 1;
pub const BENCH_MAX_RATE_MBPS: u32 = 10_000;
pub const BENCH_MIN_FRAME_LEN: u32 = 64;
pub const BENCH_MAX_FRAME_LEN: u32 = 1518;
pub const BENCH_DEFAULT_FRAME_LEN: u32 = 1500;
pub const TR471_MAX_COUNT: u32 = 0x7fff_ffff;
pub const TR471_DEFAULT_BURST: u32 = 16;
pub const TR471_MAX_BURST: u32 = 32;
pub const TR471_MAX_CHANNEL: u32 = 7;
pub const TR471_DEFAULT_TEST_ID: u32 = 1;
pub const TR471_DEFAULT_TIMEOUT_MS: u32 = 1000;
pub const TR471_MAX_TIMEOUT_MS: u32 = 2000;
/// S2 scratch base (`0x840C_0000`), matching firmware `Tr471Config::DEFAULT_RFC2544` (`4B`-aligned, non-zero).
pub const TR471_DEFAULT_TMPL_ADDR: u32 = 0x840C_0000;
pub const TR471_MIN_TMPL_LEN: u32 = 256;
pub const TR471_MAX_TMPL_LEN: u32 = 2048;
/// Sequence number offset (`>= 14` and `<= frame_len - 4` for all `frame_len in 64..=1518`).
pub const TR471_DEFAULT_SEQ_OFF: u32 = 20;
/// Kernel `992-50` `airoha_npu_tr471_write` stack buffer `char buf[256]`.
pub const KERNEL_TR471_BUF_MAX: usize = 256;

/// Exact `u32` key whitelist accepted by kernel `992-50` `airoha_npu_tr471_apply_token`.
#[allow(dead_code)]
pub const KERNEL_TR471_ALLOWED_KEYS: &[&str] = &[
    "mode",
    "frame_len",
    "len",
    "count",
    "rate_pps",
    "rate_bps",
    "burst",
    "test_id",
    "id",
    "channel",
    "tmpl_addr",
    "tmpl_len",
    "seq_off",
    "patch_cnt",
    "patch_off0",
    "patch_val0",
    "patch_off1",
    "patch_val1",
    "timeout_ms",
];

const _: () = {
    assert!(DP_ARENA_S2_S3_OFFSET % 64 == 0);
    assert!(DP_ARENA_S2_S3_BYTES == 262_144);
    assert!(DP_ARENA_S2_S3_OFFSET + DP_ARENA_S2_S3_BYTES == DP_ARENA_S4_OFFSET);
    assert!(DP_ARENA_S4_OFFSET < DP_ARENA_S5_OFFSET);
    assert!(DP_ARENA_S5_BYTES == 131_072);
    assert!(DP_ARENA_S5_OFFSET + DP_ARENA_S5_BYTES == 0x0010_0000);
    assert!(DP_ARENA_ZERO_CHUNK_BYTES == 4096);
    assert!(DP_ARENA_ZERO_CHUNK_BYTES % 64 == 0);
    assert!(DP_ARENA_S2_S3_BYTES as usize / DP_ARENA_ZERO_CHUNK_BYTES == 64);
    assert!(DP_ARENA_S2_S3_BYTES as usize % DP_ARENA_ZERO_CHUNK_BYTES == 0);
    assert!(DP_ARENA_S5_BYTES as usize / DP_ARENA_ZERO_CHUNK_BYTES == 32);
    assert!(DP_ARENA_S5_BYTES as usize % DP_ARENA_ZERO_CHUNK_BYTES == 0);
    assert!(NPU_CLK_LOCKED_MHZ == 800);
    assert!(TR471_DEFAULT_BURST >= 1 && TR471_DEFAULT_BURST <= TR471_MAX_BURST);
    assert!(TR471_DEFAULT_TIMEOUT_MS <= TR471_MAX_TIMEOUT_MS);
};

/// Deterministically map `--tx-if` to kernel `992-50` `tr471` channel index (`0..7`).
pub fn map_tx_if_to_tr471_channel(tx_if: &str) -> Result<u32, String> {
    if !valid_ifname(tx_if) {
        return Err(format!("EINVAL: invalid interface name '{tx_if}'"));
    }
    match tx_if {
        "eth0" | "wan" | "0" => Ok(0),
        "lan2" | "1" => Ok(1),
        "lan3" | "2" => Ok(2),
        "lan4" | "3" => Ok(3),
        "phy0-ap0" | "wlan0" | "4" => Ok(4),
        "phy1-ap0" | "wlan1" | "5" => Ok(5),
        "phy2-ap0" | "wlan2" | "6" => Ok(6),
        other => Err(format!(
            "EINVAL: unsupported tr471 --tx-if '{other}' (expected eth0|wan|lan2..4|phy0..2-ap0|wlan0..2|0..6)"
        )),
    }
}

/// Validated `tr471` start parameters computed in `u64` to avoid `u32` `rate_bps` overflow.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Tr471BenchStartSpec {
    frame_len: u32,
    rate_pps: u32,
    count: u32,
    channel: u32,
    cmd_line: String,
}

fn compute_tr471_bench_start(
    duration_s: u32,
    rate_mbps: u32,
    tx_if: &str,
    frame_len: u32,
) -> Result<Tr471BenchStartSpec, String> {
    if !(BENCH_MIN_DURATION_SECS..=BENCH_MAX_DURATION_SECS).contains(&duration_s) {
        return Err(format!(
            "EINVAL: bench --duration {duration_s} out of range ({BENCH_MIN_DURATION_SECS}..={BENCH_MAX_DURATION_SECS})"
        ));
    }
    if !(BENCH_MIN_RATE_MBPS..=BENCH_MAX_RATE_MBPS).contains(&rate_mbps) {
        return Err(format!(
            "EINVAL: bench --rate-mbps {rate_mbps} out of range ({BENCH_MIN_RATE_MBPS}..={BENCH_MAX_RATE_MBPS})"
        ));
    }
    if !(BENCH_MIN_FRAME_LEN..=BENCH_MAX_FRAME_LEN).contains(&frame_len) {
        return Err(format!(
            "EINVAL: bench --frame-len {frame_len} out of range ({BENCH_MIN_FRAME_LEN}..={BENCH_MAX_FRAME_LEN})"
        ));
    }
    let channel = map_tx_if_to_tr471_channel(tx_if)?;
    debug_assert!(channel < TR471_MAX_CHANNEL);
    // L1 Ethernet wire bits = (frame_len + 8B preamble/SFD + 12B IFG) * 8.
    let wire_bits = (frame_len as u64 + 20) * 8;
    let rate_pps_u64 = ((rate_mbps as u64) * 1_000_000 / wire_bits).max(1);
    let rate_pps = u32::try_from(rate_pps_u64)
        .map_err(|_| format!("EINVAL: computed rate_pps {rate_pps_u64} exceeds u32::MAX"))?;
    let count = rate_pps_u64
        .saturating_mul(duration_s as u64)
        .clamp(1, TR471_MAX_COUNT as u64) as u32;
    let tmpl_len = frame_len.max(TR471_MIN_TMPL_LEN);
    debug_assert!(tmpl_len >= frame_len && tmpl_len <= TR471_MAX_TMPL_LEN);
    debug_assert!(TR471_DEFAULT_SEQ_OFF >= 14 && TR471_DEFAULT_SEQ_OFF <= frame_len - 4);
    let cmd_line = format!(
        "start mode=1 frame_len={frame_len} count={count} rate_pps={rate_pps} rate_bps=0 burst={TR471_DEFAULT_BURST} channel={channel} test_id={TR471_DEFAULT_TEST_ID} tmpl_addr=0x{TR471_DEFAULT_TMPL_ADDR:08x} tmpl_len={tmpl_len} seq_off={TR471_DEFAULT_SEQ_OFF} timeout_ms={TR471_DEFAULT_TIMEOUT_MS}"
    );
    if cmd_line.len() >= KERNEL_TR471_BUF_MAX {
        return Err(format!(
            "EINVAL: tr471 start command len {} >= kernel buf limit {}",
            cmd_line.len(),
            KERNEL_TR471_BUF_MAX
        ));
    }
    Ok(Tr471BenchStartSpec {
        frame_len,
        rate_pps,
        count,
        channel,
        cmd_line,
    })
}

/// Build a kernel `992-50` `airoha_npu_tr471_apply_token` compliant `start` payload.
#[allow(dead_code)]
pub fn build_tr471_bench_start_cmd(
    duration_s: u32,
    rate_mbps: u32,
    tx_if: &str,
    frame_len: u32,
) -> Result<String, String> {
    compute_tr471_bench_start(duration_s, rate_mbps, tx_if, frame_len).map(|s| s.cmd_line)
}

/// Reject `CANON-042` (`AF_XDP`/`XSK`) flags — strictly excluded from `SUPER-05` `LAB-BENCH`.
pub(crate) fn is_canon042_flag(arg: &str) -> bool {
    if !arg.starts_with('-') {
        return false;
    }
    let key = arg.split_once('=').map_or(arg, |(k, _)| k);
    let norm: String = key
        .trim_start_matches('-')
        .chars()
        .map(|c| {
            if c == '_' {
                '-'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect();
    matches!(
        norm.as_str(),
        "xdp"
            | "xsk"
            | "af-xdp"
            | "canon-042"
            | "canon042"
            | "xdp-flood-shield"
            | "xdp-shield"
            | "canon042-shield"
            | "flow-cls"
    )
}

/// Reject `CANON-042` / `IDEA-QOS-15` environment overrides.
pub(crate) fn check_canon042_env_excluded() -> Result<(), String> {
    for var in ["XR_EXP_CANON042", "XR_EXP_XDP_FLOOD_SHIELD"] {
        if let Some(val_os) = std::env::var_os(var) {
            match val_os.to_str() {
                Some(val) => {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() && trimmed != "0" {
                        return Err(format!(
                            "EPERM: CANON-042 (AF_XDP/XSK) is strictly forbidden in SUPER-05 ({var}={trimmed})"
                        ));
                    }
                }
                None => {
                    return Err(format!(
                        "EPERM: CANON-042 (AF_XDP/XSK) is strictly forbidden in SUPER-05 ({var}=<non-utf8>)"
                    ));
                }
            }
        }
    }
    Ok(())
}

const RO_DEBUGFS_NODES: &[&str] = &["telemetry", "hist", "tr471", "selfheal", "emlsr", "ndbg"];
pub const DEFAULT_MIB13_LOCK_PATH: &str = "/run/xr-mib13.lock";

pub(crate) fn acquire_mib13_writer_lock(
    lock_path: &str,
    busy_msg: &str,
) -> Result<xr_sys::FileLock, String> {
    if let Some(parent) = Path::new(lock_path).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    match xr_sys::FileLock::try_lock_exclusive(lock_path) {
        Ok(lock) => Ok(lock),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Err(busy_msg.to_string()),
        Err(e) => Err(format!("acquire MIB13 lock {lock_path}: {e}")),
    }
}

const CTL_MIB13_BUSY_MSG: &str =
    "EBUSY: MIB13 single-writer lock held by xr-npud; stop xr-npud or route via npud";

pub fn run(args: &[String]) -> Result<(), String> {
    let mut debugfs = std::env::var("NPU_MOONSHOT_DEBUGFS")
        .unwrap_or_else(|_| "/sys/kernel/debug".to_string());
    let mut mib13_lock = std::env::var("XR_MIB13_LOCK")
        .unwrap_or_else(|_| DEFAULT_MIB13_LOCK_PATH.to_string());
    let mut dry_run = false;
    let mut use_mock = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--debugfs" => {
                i += 1;
                debugfs = args
                    .get(i)
                    .ok_or_else(|| "--debugfs requires a path".to_string())?
                    .clone();
            }
            "--mib13-lock" => {
                i += 1;
                mib13_lock = args
                    .get(i)
                    .ok_or_else(|| "--mib13-lock requires a path".to_string())?
                    .clone();
            }
            "--dry-run" => dry_run = true,
            "--mock-transport" => use_mock = true,
            "-h" | "--help" => {
                print_help();
                return Ok(());
            }
            _ => break,
        }
        i += 1;
    }

    let rest = &args[i..];
    let cmd = rest.first().map(|s| s.as_str()).unwrap_or("status");

    let mut transport: Box<dyn NpuTransport> = if use_mock {
        if cmd == "bench" {
            Box::new(MockTransport::with_abi_v2())
        } else {
            Box::new(MockTransport::new())
        }
    } else {
        Box::new(DeviceTransport::new(None, 0))
    };

    match cmd {
        "telemetry" | "hist" | "tr471" | "selfheal" | "emlsr" | "ndbg" => {
            if cmd == "tr471" && rest.len() > 1 {
                return cmd_tr471(&debugfs, &rest[1..], dry_run);
            }
            read_debugfs_node(&debugfs, cmd)
        }
        "read" | "print" => {
            if rest.len() < 2 {
                return Err("read/print requires at least one node name".to_string());
            }
            for node in &rest[1..] {
                if !RO_DEBUGFS_NODES.contains(&node.as_str()) {
                    return Err(format!("node {node} is not in read-only whitelist"));
                }
                read_debugfs_node(&debugfs, node)?;
            }
            Ok(())
        }
        "show" => {
            for node in RO_DEBUGFS_NODES {
                println!("=== {node} ===");
                let _ = read_debugfs_node(&debugfs, node);
            }
            Ok(())
        }
        "info" => {
            let info = transport.get_info()?;
            println!(
                "abi=v{} caps=0x{:08x} rmask=0x{:08x} wmask=0x{:08x} gen={} healthy={}",
                info.abi_version,
                info.capabilities,
                info.mib_read_mask,
                info.mib_write_mask,
                info.generation,
                info.healthy
            );
            Ok(())
        }
        "mib" => cmd_mib(&mut *transport, &rest[1..], dry_run, &mib13_lock),
        "aqm" => cmd_aqm(&mut *transport, &rest[1..], dry_run, &mib13_lock),
        "ft" => cmd_ft(&mut *transport, &rest[1..], dry_run),
        "msg" => {
            let func_id = parse_u32(rest.get(1).ok_or("msg requires <func_id> [hex_payload]")?)?;
            let payload = rest.get(2).map(|s| s.as_bytes()).unwrap_or(&[]);
            if dry_run {
                println!("dry-run: send_msg func_id={func_id} len={}", payload.len());
                return Ok(());
            }
            let rsp = transport.send_msg(func_id, payload)?;
            println!("msg rsp len={}", rsp.len());
            Ok(())
        }
        "aot" => cmd_aot(&mut *transport, &rest[1..], dry_run),
        "pmu" => cmd_pmu(&mut *transport, &rest[1..]),
        "bench" => cmd_bench(&mut *transport, &debugfs, &rest[1..], dry_run),
        "clk" => cmd_clk(&rest[1..]),
        "status" => {
            let info = transport.get_info()?;
            let mib13 = transport.get_mib(13)?;
            let mib15 = transport.get_mib(15)?;
            println!(
                "xr-box ctl status: abi=v{} caps=0x{:08x} healthy={} mib13=0x{:08x} mib15=0x{:08x}",
                info.abi_version, info.capabilities, info.healthy, mib13, mib15
            );
            Ok(())
        }
        other => Err(format!("unknown ctl command: {other}")),
    }
}

fn read_debugfs_node(debugfs: &str, node: &str) -> Result<(), String> {
    let path = format!("{}/airoha_npu/{node}", debugfs.trim_end_matches('/'));
    let content = fs::read_to_string(&path).map_err(|e| format!("read {path}: {e}"))?;
    print!("{content}");
    Ok(())
}

fn cmd_tr471(debugfs: &str, args: &[String], dry_run: bool) -> Result<(), String> {
    let action = args.first().map(|s| s.as_str()).unwrap_or("");
    match action {
        "start" | "stop" | "clear" => {
            let line = args.join(" ");
            let path = format!("{}/airoha_npu/tr471", debugfs.trim_end_matches('/'));
            if dry_run {
                println!("dry-run: write '{line}' -> {path}");
                return Ok(());
            }
            fs::write(&path, format!("{line}\n")).map_err(|e| format!("write {path}: {e}"))
        }
        _ => Err(format!("invalid tr471 action: {action}")),
    }
}

fn cmd_mib(
    transport: &mut dyn NpuTransport,
    args: &[String],
    dry_run: bool,
    mib13_lock: &str,
) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("get") => {
            let idx = parse_u32(args.get(1).ok_or("mib get requires <idx>")?)?;
            let v = transport.get_mib(idx)?;
            println!("MIB{idx}=0x{v:08X}");
            Ok(())
        }
        Some("set") => {
            let idx = parse_u32(args.get(1).ok_or("mib set requires <idx> <val>")?)?;
            let val = parse_u32(args.get(2).ok_or("mib set requires <idx> <val>")?)?;
            if dry_run {
                println!("dry-run: set MIB{idx}=0x{val:08X}");
                return Ok(());
            }
            let _guard = if idx == 13 {
                Some(acquire_mib13_writer_lock(mib13_lock, CTL_MIB13_BUSY_MSG)?)
            } else {
                None
            };
            transport.set_mib(idx, val)?;
            println!("MIB{idx}<=0x{val:08X}");
            Ok(())
        }
        _ => Err("usage: ctl mib <get IDX | set IDX VAL>".to_string()),
    }
}

/// Decode frozen N0 `MIB13` AQM flags (bits 0..=5).
pub fn decode_aqm_flags(val: u32) -> Vec<&'static str> {
    let mut out = Vec::new();
    if val & AQM_MIB_FLAG_EN != 0 {
        out.push("en");
    }
    if val & AQM_MIB_FLAG_BRIDGE_L4S != 0 {
        out.push("bridge-l4s");
    }
    if val & AQM_MIB_FLAG_STA_DROP != 0 {
        out.push("sta-drop");
    }
    if val & AQM_MIB_FLAG_STA_ECN != 0 {
        out.push("sta-ecn");
    }
    if val & AQM_MIB_FLAG_CLASSIC_ECN != 0 {
        out.push("classic-ecn");
    }
    if val & AQM_MIB_FLAG_DEBUG != 0 {
        out.push("debug");
    }
    out
}

/// Encode frozen N0 `MIB13` AQM flags with explicit `epoch`.
pub fn encode_aqm_flags(epoch: u8, names: &[String]) -> Result<u32, String> {
    let mut bits = 0u8;
    for n in names {
        match n.as_str() {
            "none" | "off" => bits = 0,
            "on" | "en" => bits |= AQM_MIB_FLAG_EN as u8,
            "bridge-l4s" => bits |= AQM_MIB_FLAG_BRIDGE_L4S as u8,
            "sta-drop" => bits |= AQM_MIB_FLAG_STA_DROP as u8,
            "sta-ecn" => bits |= AQM_MIB_FLAG_STA_ECN as u8,
            "classic-ecn" => bits |= AQM_MIB_FLAG_CLASSIC_ECN as u8,
            "debug" => bits |= AQM_MIB_FLAG_DEBUG as u8,
            other => return Err(format!("unknown AQM flag: {other}")),
        }
    }
    encode_mib13(epoch, bits).map_err(|e| e.to_string())
}

fn cmd_aqm(
    transport: &mut dyn NpuTransport,
    args: &[String],
    dry_run: bool,
    mib13_lock: &str,
) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let v = transport.get_mib(13)?;
            println!("{}", format_aqm_status(v));
            Ok(())
        }
        "set" => {
            if dry_run {
                let cur = transport.get_mib(13)?;
                let next_epoch = decode_mib13_epoch(cur).wrapping_add(1);
                let val = encode_aqm_flags(next_epoch, &args[1..])?;
                println!("dry-run: set MIB13=0x{val:08X} (epoch={next_epoch})");
                return Ok(());
            }
            let _guard = acquire_mib13_writer_lock(mib13_lock, CTL_MIB13_BUSY_MSG)?;
            let cur = transport.get_mib(13)?;
            let next_epoch = decode_mib13_epoch(cur).wrapping_add(1);
            let val = encode_aqm_flags(next_epoch, &args[1..])?;
            transport.set_mib(13, val)?;
            let readback = transport.get_mib(13)?;
            if readback != val {
                return Err(format!(
                    "MIB13 readback mismatch: wrote 0x{val:08X}, read 0x{readback:08X}"
                ));
            }
            println!("aqm updated & verified: mib13=0x{readback:08X} epoch={next_epoch}");
            Ok(())
        }
        other => Err(format!("unknown aqm subcommand: {other}")),
    }
}

/// Render `aqm status` honestly: `MIB13.BRIDGE_L4S` is a legacy flag with no
/// wired NPU-bridge L4S datapath behind it (firmware is not linked to
/// `npu-qos-aqm`, and PPE never steers wired flows to CDM3/CDM5), so when the
/// bit is set we must label it `unlinked` instead of implying it is active.
pub fn format_aqm_status(v: u32) -> String {
    let epoch = decode_mib13_epoch(v);
    let names = decode_aqm_flags(v);
    let mut out = format!("mib13=0x{v:08X} epoch={epoch} flags={}", names.join(","));
    if v & AQM_MIB_FLAG_BRIDGE_L4S != 0 {
        out.push_str(
            "\nbridge-l4s: unlinked (MIB13 bit1 set, but wired NPU-bridge L4S has no firmware/PPE datapath; use QDMA HW HTB/ETS)",
        );
    }
    out
}

fn cmd_ft(transport: &mut dyn NpuTransport, args: &[String], dry_run: bool) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let cmd_phys = transport.get_mib(18)?;
            let doorbell = transport.get_mib(19)?;
            println!("fasttable: mib18=0x{cmd_phys:08X} mib19=0x{doorbell:08X}");
            Ok(())
        }
        "sync" => {
            let file = args.get(1).ok_or("ft sync requires <cidr-file>")?;
            let raw = fs::read_to_string(Path::new(file))
                .map_err(|e| format!("read {file}: {e}"))?;
            let mut normalized = Vec::new();
            for line in raw.lines() {
                let s = line.split('#').next().unwrap_or("").trim();
                if s.is_empty() {
                    continue;
                }
                normalized.push(normalize_cidr(s)?);
            }
            if dry_run {
                println!("dry-run: sync {} normalized CIDR entries", normalized.len());
                return Ok(());
            }
            let mut slot_bytes = [0u8; 64];
            let count_bytes = (normalized.len() as u32).to_le_bytes();
            slot_bytes[..4].copy_from_slice(&count_bytes);
            transport.dram_write(crate::abi::WrDramWindow::FastTableCmdSlot, 0, &slot_bytes)?;
            transport.set_mib(19, normalized.len() as u32)?;
            println!("fasttable synced {} CIDR entries", normalized.len());
            Ok(())
        }
        other => Err(format!("unknown ft subcommand: {other}")),
    }
}

fn print_help() {
    println!(
        "Usage: xr-box ctl [--debugfs DIR] [--mib13-lock PATH] [--dry-run] [--mock-transport] <command>\n\
         Env:   NPU_MOONSHOT_DEBUGFS (default /sys/kernel/debug), XR_MIB13_LOCK (default /run/xr-mib13.lock)\n\
         Commands: status | info | show | read NODE | mib get/set | aqm status/set | ft status/sync | tr471 | aot [status|load SLOT FILE|unload SLOT] | pmu [window_s] | bench <status|start [--frame-len <64..1518>]|stop|zero-scratch> [OPTS] | clk <status|lock 800>"
    );
}

const NDBG_CNT_OFF: u32 = 0x280;
const NDBG_CNT_BYTES: usize = 384; // 96 * 4 B
const AOT_SLOT_SIZE: usize = 0x8000;
const AOT_SLOT_MAGIC: u32 = 0x3241_504F; // "OPA2"
const AOT_VERIFY_MAGIC: u32 = 0x4656_504F; // "OPVF"

fn rd_le32(buf: &[u8], idx: usize) -> u32 {
    let off = idx * 4;
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

fn read_ndbg_counters(transport: &mut dyn NpuTransport) -> Result<Vec<u8>, String> {
    transport.dram_read(RoDramWindow::NdbgRo, NDBG_CNT_OFF, NDBG_CNT_BYTES)
}

fn validate_opa2_bytes(slot: &[u8]) -> Result<(u32, u32, u32), String> {
    if slot.len() != AOT_SLOT_SIZE {
        return Err(format!(
            "AOT slot must be {} bytes, got {}",
            AOT_SLOT_SIZE,
            slot.len()
        ));
    }
    let magic = u32::from_le_bytes([slot[0], slot[1], slot[2], slot[3]]);
    if magic != AOT_SLOT_MAGIC {
        return Err(format!("bad OPA2 magic 0x{magic:08x}"));
    }
    let cert_magic = u32::from_le_bytes([slot[0x80], slot[0x81], slot[0x82], slot[0x83]]);
    if cert_magic != AOT_VERIFY_MAGIC {
        return Err(format!("bad OPVF cert magic 0x{cert_magic:08x}"));
    }
    let hdr_crc = u32::from_le_bytes([slot[0x7C], slot[0x7D], slot[0x7E], slot[0x7F]]);
    let c1 = crc32_update(0, &slot[..0x7C]);
    let computed = crc32_update(c1, &slot[0x80..]);
    if hdr_crc != computed {
        return Err(format!(
            "OPA2 CRC32 mismatch: hdr=0x{hdr_crc:08x} computed=0x{computed:08x}"
        ));
    }
    let prog_id = u32::from_le_bytes([slot[0x0C], slot[0x0D], slot[0x0E], slot[0x0F]]);
    let gen = u32::from_le_bytes([slot[0x10], slot[0x11], slot[0x12], slot[0x13]]);
    Ok((prog_id, gen, hdr_crc))
}

fn cmd_aot(
    transport: &mut dyn NpuTransport,
    args: &[String],
    dry_run: bool,
) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let cnt = read_ndbg_counters(transport)?;
            let loaded_mask = rd_le32(&cnt, 52);
            let exec_count = rd_le32(&cnt, 53);
            let last_cycles = rd_le32(&cnt, 54);
            let last_ret = rd_le32(&cnt, 55);
            let fault_count = rd_le32(&cnt, 56);
            let slot_gen = rd_le32(&cnt, 57);
            let last_fault = rd_le32(&cnt, 58);
            let bypass_state = rd_le32(&cnt, 59);
            let last_slot = (slot_gen >> 24) & 0xFF;
            let last_gen = slot_gen & 0x00FF_FFFF;
            println!(
                "aot_status: loaded_mask=0x{loaded_mask:x} exec_count={exec_count} \
                 last_cycles={last_cycles} last_ret=0x{last_ret:08x} fault_count={fault_count} \
                 last_slot={last_slot} last_gen={last_gen} last_fault=0x{last_fault:08x} \
                 bypass_state={bypass_state}"
            );
            Ok(())
        }
        "load" => {
            let slot_id = parse_u32(args.get(1).ok_or("usage: ctl aot load <slot 0..3> <file>")?)?;
            if slot_id >= 4 {
                return Err(format!("invalid AOT slot {slot_id} (must be 0..3)"));
            }
            let path = args.get(2).ok_or("usage: ctl aot load <slot 0..3> <file>")?;
            let data = fs::read(Path::new(path)).map_err(|e| format!("read {path}: {e}"))?;
            let (prog_id, gen, crc) = validate_opa2_bytes(&data)?;
            if dry_run {
                println!(
                    "dry-run: load slot={slot_id} prog_id={prog_id} gen={gen} crc32=0x{crc:08x}"
                );
                return Ok(());
            }
            let base = slot_id * (AOT_SLOT_SIZE as u32);
            let zero64 = [0u8; 64];
            // 1) Invalidate header first so Hart 6 never observes partial slot state
            transport.dram_write(WrDramWindow::AotSlot, base, &zero64)?;
            // 2) Write [0x1000..0x8000) in 4 KiB chunks
            let mut off = 0x1000usize;
            while off < AOT_SLOT_SIZE {
                transport.dram_write(
                    WrDramWindow::AotSlot,
                    base + off as u32,
                    &data[off..off + 0x1000],
                )?;
                off += 0x1000;
            }
            // 3) Write [0x0040..0x1000) (4032 B, 64B-aligned)
            transport.dram_write(WrDramWindow::AotSlot, base + 0x40, &data[0x40..0x1000])?;
            // 4) Atomically publish [0x0000..0x0040) containing OPA2 magic LAST
            transport.dram_write(WrDramWindow::AotSlot, base, &data[0..0x40])?;
            println!(
                "aot loaded: slot={slot_id} prog_id={prog_id} gen={gen} crc32=0x{crc:08x}"
            );
            Ok(())
        }
        "unload" => {
            let slot_id = parse_u32(args.get(1).ok_or("usage: ctl aot unload <slot 0..3>")?)?;
            if slot_id >= 4 {
                return Err(format!("invalid AOT slot {slot_id} (must be 0..3)"));
            }
            if dry_run {
                println!("dry-run: unload slot={slot_id}");
                return Ok(());
            }
            let zero64 = [0u8; 64];
            transport.dram_write(
                WrDramWindow::AotSlot,
                slot_id * (AOT_SLOT_SIZE as u32),
                &zero64,
            )?;
            println!("aot unloaded: slot={slot_id}");
            Ok(())
        }
        other => Err(format!("unknown aot subcommand: {other}")),
    }
}

#[derive(Default, Clone, Copy)]
struct PmuAcc {
    rx_pkts: u64,
    tx_pkts: u64,
    h2_work_cyc: u64,
    h2_work_frames: u64,
    h1_busy: u64,
    h1_total: u64,
    h2_busy: u64,
    h2_total: u64,
    h3_busy: u64,
    h3_total: u64,
    h4_busy: u64,
    h4_total: u64,
}

fn pmu_step_add(acc: &mut PmuAcc, prev: &[u8], cur: &[u8]) {
    let d = |idx: usize| -> u64 { rd_le32(cur, idx).wrapping_sub(rd_le32(prev, idx)) as u64 };
    acc.rx_pkts += d(40);
    acc.tx_pkts += d(41);
    acc.h2_work_cyc += d(60);
    acc.h2_work_frames += d(61);
    acc.h1_busy += d(64);
    acc.h1_total += d(65);
    acc.h2_busy += d(66);
    acc.h2_total += d(67);
    acc.h3_busy += d(68);
    acc.h3_total += d(69);
    acc.h4_busy += d(70);
    acc.h4_total += d(71);
}

fn pct(busy: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (busy as f64) * 100.0 / (total as f64)
    }
}

fn cmd_pmu(transport: &mut dyn NpuTransport, args: &[String]) -> Result<(), String> {
    let window_s = match args.first() {
        Some(s) => parse_u32(s)?,
        None => 3,
    };
    if window_s == 0 || window_s > 60 {
        return Err("pmu window_s must be in 1..=60".to_string());
    }
    let mut prev = read_ndbg_counters(transport)?;
    let mut acc = PmuAcc::default();
    for _ in 0..window_s {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let cur = read_ndbg_counters(transport)?;
        pmu_step_add(&mut acc, &prev, &cur);
        prev = cur;
    }
    let h1 = pct(acc.h1_busy, acc.h1_total);
    let h2 = pct(acc.h2_busy, acc.h2_total);
    let h3 = pct(acc.h3_busy, acc.h3_total);
    let h4 = pct(acc.h4_busy, acc.h4_total);
    let s0 = pct(
        acc.h1_busy + acc.h2_busy + acc.h3_busy + acc.h4_busy,
        acc.h1_total + acc.h2_total + acc.h3_total + acc.h4_total,
    );
    let h2_cpf = if acc.h2_work_frames > 0 {
        format!("{:.2}", (acc.h2_work_cyc as f64) / (acc.h2_work_frames as f64))
    } else {
        "unmeasured".to_string()
    };
    println!(
        "window_s={window_s} wifi_rx_pkts={} wifi_tx_pkts={} \
         h1_util_pct={h1:.2} h2_util_pct={h2:.2} h3_util_pct={h3:.2} h4_util_pct={h4:.2} \
         s0_util_pct={s0:.2} h2_work_cycles={} h2_work_frames={} h2_cycles_per_frame={h2_cpf}",
        acc.rx_pkts, acc.tx_pkts, acc.h2_work_cyc, acc.h2_work_frames
    );
    Ok(())
}

/// Read `RoDramWindow::NdbgRo` AOT `loaded_mask` (`cnt[52]`) for `S4 ⊥ (S2 | S3)` mutual exclusion.
pub fn read_aot_loaded_mask(transport: &mut dyn NpuTransport) -> Result<u32, String> {
    let cnt = read_ndbg_counters(transport)?;
    if cnt.len() < 53 * 4 {
        return Err(format!(
            "short NdbgRo counter buffer: {} < {}",
            cnt.len(),
            53 * 4
        ));
    }
    Ok(rd_le32(&cnt, 52))
}

/// Zero-out `DP_Arena S2+S3` (`0x80000..0xBFFFF`, `256 KiB` = `64 × 4,096 B`) over ABI v2.
/// Strictly never writes `S0/S1` (`0x00000..0x7FFFF`), `S4` (`0xC0000..0xDFFFF`), or `S5` (`0xE0000..0xFFFFF`).
pub fn zero_dp_arena_s2_s3(transport: &mut dyn NpuTransport) -> Result<u32, String> {
    let info = transport.get_info()?;
    let abi_v2_ok = info.abi_version >= CTL_ABI_VERSION_V2 as u32
        && (info.mib_read_mask & MIB30_MASK) != 0
        && (info.mib_write_mask & MIB30_MASK) != 0;
    if !abi_v2_ok {
        return Err(format!(
            "EOPNOTSUPP: DP_Arena S2+S3 zero-out requires ABI v2 with MIB30 support (got abi=v{}, rmask=0x{:08x}, wmask=0x{:08x})",
            info.abi_version, info.mib_read_mask, info.mib_write_mask
        ));
    }
    let zero_chunk = [0u8; DP_ARENA_ZERO_CHUNK_BYTES];
    let chunks = (DP_ARENA_S2_S3_BYTES as usize) / DP_ARENA_ZERO_CHUNK_BYTES;
    for idx in 0..chunks {
        let off = DP_ARENA_S2_S3_OFFSET + (idx * DP_ARENA_ZERO_CHUNK_BYTES) as u32;
        debug_assert!(off >= DP_ARENA_S2_S3_OFFSET);
        debug_assert!(off + (DP_ARENA_ZERO_CHUNK_BYTES as u32) <= DP_ARENA_S4_OFFSET);
        transport.dram_write(WrDramWindow::DpArena, off, &zero_chunk)?;
    }
    Ok(DP_ARENA_S2_S3_BYTES)
}

/// Honest verification provenance for the `DP_Arena S5` (`128 KiB`) guard moat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum S5VerificationStatus {
    /// All 131,072 raw bytes of S5 were read back and verified strictly `0x00` via `verify_s5_guard_bytes`.
    ByteVerifiedZero,
    /// ABI v2 + MIB30 `DP_Arena` + `NdbgRo` live health verified, but kernel `992-51`/`992-58`
    /// exposes no `RoDramWindow::DpArena`, so raw S5 bytes were NOT read back.
    AbiHealthOnlyNoRoDramWindow,
    /// ABI v2 + healthy NPU + live `NdbgRo` verified, and `MIB30` cleanly indicates `DP_Arena`
    /// is inactive (`0x00000000` cold boot or `0x5632xxxx` with `DP_ARENA_EN=0`, 0 B resident).
    DpArenaInactive,
    /// Dry-run simulation: no hardware verification performed.
    DryRunUnverified,
}

impl S5VerificationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ByteVerifiedZero => "byte_verified",
            Self::AbiHealthOnlyNoRoDramWindow => "abi_health_only_no_ro_dram_window",
            Self::DpArenaInactive => "dp_arena_inactive_mib30_off",
            Self::DryRunUnverified => "dry_run_unverified",
        }
    }

    pub const fn is_byte_verified(self) -> bool {
        matches!(self, Self::ByteVerifiedZero)
    }
}

/// Byte-level verifier for `DP_Arena S5` (`0xE0000..0xFFFFF`, `128 KiB` = `32 × 4,096 B`).
/// Returns `Ok(0)` (zero non-zero bytes) when the entire 128 KiB guard band is strictly `0x00`.
pub fn verify_s5_guard_bytes(s5_bytes: &[u8]) -> Result<u32, String> {
    if s5_bytes.len() != DP_ARENA_S5_BYTES as usize {
        return Err(format!(
            "EINVAL: S5 guard band slice len {} != {}",
            s5_bytes.len(),
            DP_ARENA_S5_BYTES
        ));
    }
    for (chunk_idx, chunk) in s5_bytes.chunks(DP_ARENA_ZERO_CHUNK_BYTES).enumerate() {
        for (i, &b) in chunk.iter().enumerate() {
            if b != 0 {
                let off = DP_ARENA_S5_OFFSET
                    + (chunk_idx * DP_ARENA_ZERO_CHUNK_BYTES + i) as u32;
                return Err(format!(
                    "S5 guard band non-zero at offset 0x{off:x} (byte=0x{b:02x})"
                ));
            }
        }
    }
    Ok(0)
}

/// Fail-closed ABI v2 `DP_Arena S5` health & transport probe over `NpuTransport`.
///
/// Validates ABI v2 + `MIB30` negotiation, NPU health, `MIB30` magic (`0x5632xxxx`) with
/// `DP_Arena` enabled, and live `NdbgRo` readback. Because kernel `992-51`/`992-58`
/// `airoha_npu_ro_win` exposes only 4 RO windows (`TlmRing`, `Tr471Page`, `SharedState`,
/// `NdbgRo`) without `AIROHA_NPU_RO_DP_ARENA`, this explicitly returns
/// `Ok(S5VerificationStatus::AbiHealthOnlyNoRoDramWindow)` rather than claiming raw S5
/// bytes were read back. Byte-level S5 verification runs via `verify_s5_guard_bytes` when
/// `/sys/kernel/debug/airoha_npu/dp_arena_s5` is present.
#[cfg_attr(not(test), allow(dead_code))]
pub fn verify_dp_arena_s5_zero(
    transport: &mut dyn NpuTransport,
) -> Result<S5VerificationStatus, String> {
    let info = transport.get_info()?;
    let abi_v2_ok = info.abi_version >= CTL_ABI_VERSION_V2 as u32
        && (info.mib_read_mask & MIB30_MASK) != 0
        && (info.mib_write_mask & MIB30_MASK) != 0;
    if !abi_v2_ok {
        return Err(format!(
            "EOPNOTSUPP: DP_Arena S5 verification requires ABI v2 with MIB30 support (got abi=v{}, rmask=0x{:08x}, wmask=0x{:08x})",
            info.abi_version, info.mib_read_mask, info.mib_write_mask
        ));
    }
    if !info.healthy {
        return Err("EIO: NPU transport unhealthy during DP_Arena S5 verification".to_string());
    }
    let mib30 = transport.get_mib(MIB30_IDX)?;
    let magic = mib30 >> MIB30_MAGIC_SHIFT;
    if magic != MIB30_V2_MAGIC || (mib30 & MIB30_FLAG_DP_ARENA_EN) == 0 {
        return Err(format!(
            "EOPNOTSUPP: DP_Arena S5 verification requires active ABI v2 MIB30 DP_Arena flag (got mib30=0x{mib30:08x})"
        ));
    }
    // Confirm live RO DRAM transport responds cleanly.
    let _ = read_ndbg_counters(transport)?;
    Ok(S5VerificationStatus::AbiHealthOnlyNoRoDramWindow)
}

/// Fail-closed ABI v2 `DP_Arena S5` health probe that also accepts cleanly inactive
/// cold-boot `MIB30` (`0x00000000`) or explicitly disabled `0x5632xxxx` (`DP_ARENA_EN=0`,
/// zero reserved bits) on a healthy ABI v2 NPU whose `NdbgRo` readback succeeds.
/// Malformed `MIB30` magic/reserved bits, ABI v1, and unhealthy NPU still fail closed.
pub fn probe_dp_arena_s5_or_inactive(
    transport: &mut dyn NpuTransport,
) -> Result<S5VerificationStatus, String> {
    let info = transport.get_info()?;
    let abi_v2_ok = info.abi_version >= CTL_ABI_VERSION_V2 as u32
        && (info.mib_read_mask & MIB30_MASK) != 0
        && (info.mib_write_mask & MIB30_MASK) != 0;
    if !abi_v2_ok {
        return Err(format!(
            "EOPNOTSUPP: DP_Arena S5 verification requires ABI v2 with MIB30 support (got abi=v{}, rmask=0x{:08x}, wmask=0x{:08x})",
            info.abi_version, info.mib_read_mask, info.mib_write_mask
        ));
    }
    if !info.healthy {
        return Err("EIO: NPU transport unhealthy during DP_Arena S5 verification".to_string());
    }
    let mib30 = transport.get_mib(MIB30_IDX)?;
    let magic = mib30 >> MIB30_MAGIC_SHIFT;
    let flags = mib30 & !MIB30_MAGIC_MASK;
    if magic == MIB30_V2_MAGIC && (flags & !MIB30_VALID_FLAGS_MASK) == 0 {
        let _ = read_ndbg_counters(transport)?;
        if (mib30 & MIB30_FLAG_DP_ARENA_EN) != 0 {
            return Ok(S5VerificationStatus::AbiHealthOnlyNoRoDramWindow);
        }
        return Ok(S5VerificationStatus::DpArenaInactive);
    }
    if mib30 == 0 {
        let _ = read_ndbg_counters(transport)?;
        return Ok(S5VerificationStatus::DpArenaInactive);
    }
    Err(format!(
        "EIO: malformed MIB30 value during DP_Arena S5 verification (got mib30=0x{mib30:08x})"
    ))
}

fn write_debugfs_no_symlink(path: &Path, content: &str) -> Result<(), String> {
    let lmeta = fs::symlink_metadata(path).map_err(|e| format!("lstat {}: {e}", path.display()))?;
    if lmeta.file_type().is_symlink() {
        return Err(format!(
            "EPERM: refusing to write symlink {}",
            path.display()
        ));
    }
    if !lmeta.file_type().is_file() {
        return Err(format!(
            "EPERM: refusing to write non-regular file {}",
            path.display()
        ));
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .custom_flags(xr_sys::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let fmeta = f
        .metadata()
        .map_err(|e| format!("fstat {}: {e}", path.display()))?;
    if !fmeta.file_type().is_file() || fmeta.dev() != lmeta.dev() || fmeta.ino() != lmeta.ino() {
        return Err(format!(
            "EPERM: path changed on open {}",
            path.display()
        ));
    }
    f.write_all(content.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))
}

fn cmd_bench(
    transport: &mut dyn NpuTransport,
    debugfs: &str,
    args: &[String],
    global_dry_run: bool,
) -> Result<(), String> {
    for arg in args {
        if is_canon042_flag(arg) {
            return Err(format!(
                "EPERM: CANON-042 (AF_XDP/XSK) flag '{arg}' is strictly forbidden in SUPER-05"
            ));
        }
    }
    check_canon042_env_excluded()?;

    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let sub_args = if args.is_empty() { &[][..] } else { &args[1..] };
    let tr471_path_str = format!("{}/airoha_npu/tr471", debugfs.trim_end_matches('/'));
    let tr471_path = Path::new(&tr471_path_str);

    match sub {
        "status" => {
            let mut json = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown bench status option: {other}")),
                }
            }
            let info = transport.get_info()?;
            let aot_mask = read_aot_loaded_mask(transport)?;
            let abi_v2 = info.abi_version >= CTL_ABI_VERSION_V2 as u32
                && (info.mib_read_mask & MIB30_MASK) != 0
                && (info.mib_write_mask & MIB30_MASK) != 0;
            let mib30 = if abi_v2 {
                Some(transport.get_mib(MIB30_IDX)?)
            } else {
                None
            };
            let s4_conflict = aot_mask != 0;
            let lab_bench_ready = abi_v2 && !s4_conflict && info.healthy;
            let s5_mode = if abi_v2 {
                S5VerificationStatus::AbiHealthOnlyNoRoDramWindow.as_str()
            } else {
                "unverified"
            };
            if json {
                let mib30_json = match mib30 {
                    Some(v) => format!("\"0x{v:08x}\""),
                    None => "null".to_string(),
                };
                println!(
                    "{{\"abi_version\":{},\"abi_v2\":{},\"healthy\":{},\"mib30\":{},\"s4_aot_loaded_mask\":{},\"s4_conflict\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s2_s3_bytes\":{},\"s5_guard_bytes\":null,\"s5_bytes_verified\":false,\"s5_verify_mode\":\"{}\",\"npu_clk_locked_mhz\":{},\"canon042_excluded\":true,\"lab_bench_ready\":{}}}",
                    info.abi_version,
                    abi_v2,
                    info.healthy,
                    mib30_json,
                    aot_mask,
                    s4_conflict,
                    DP_ARENA_S2_S3_BYTES,
                    s5_mode,
                    NPU_CLK_LOCKED_MHZ,
                    lab_bench_ready
                );
            } else {
                let mib30_str = match mib30 {
                    Some(v) => format!("0x{v:08x}"),
                    None => "unavailable".to_string(),
                };
                println!(
                    "abi=v{} abi_v2={} healthy={} mib30={} s4_aot_loaded_mask=0x{:x} s4_conflict={} s2_s3_range=0x80000..0xBFFFF s2_s3_bytes={} s5_guard_bytes=unverified s5_bytes_verified=false s5_verify_mode={} npu_clk_locked_mhz={} lab_bench_ready={}",
                    info.abi_version,
                    abi_v2,
                    info.healthy,
                    mib30_str,
                    aot_mask,
                    s4_conflict,
                    DP_ARENA_S2_S3_BYTES,
                    s5_mode,
                    NPU_CLK_LOCKED_MHZ,
                    lab_bench_ready
                );
            }
            Ok(())
        }
        "start" => {
            let mut duration: u32 = 10;
            let mut rate_mbps: u32 = 1000;
            let mut tx_if = "eth0".to_string();
            let mut frame_len: u32 = BENCH_DEFAULT_FRAME_LEN;
            let mut dry_run = global_dry_run;
            let mut json = false;
            let mut idx = 0;
            while idx < sub_args.len() {
                match sub_args[idx].as_str() {
                    "--duration" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--duration requires <1..60>")?;
                        duration = parse_u32(v)?;
                    }
                    "--rate-mbps" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--rate-mbps requires <1..10000>")?;
                        rate_mbps = parse_u32(v)?;
                    }
                    "--tx-if" => {
                        idx += 1;
                        tx_if = sub_args
                            .get(idx)
                            .ok_or("--tx-if requires <IF>")?
                            .clone();
                    }
                    "--frame-len" => {
                        idx += 1;
                        let v = sub_args
                            .get(idx)
                            .ok_or("--frame-len requires <64..1518>")?;
                        frame_len = parse_u32(v)?;
                    }
                    "--dry-run" => dry_run = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown bench start option: {other}")),
                }
                idx += 1;
            }
            let spec = compute_tr471_bench_start(duration, rate_mbps, &tx_if, frame_len)?;
            let aot_mask = read_aot_loaded_mask(transport)?;
            if aot_mask != 0 {
                return Err(format!(
                    "EBUSY: S4 AOT slot active (loaded_mask=0x{aot_mask:x}); S4 ⊥ (S2 | S3) forbids LAB-BENCH start"
                ));
            }
            let cmd_line = spec.cmd_line;
            if dry_run {
                if json {
                    println!(
                        "{{\"action\":\"start\",\"dry_run\":true,\"duration\":{},\"rate_mbps\":{},\"tx_if\":\"{}\",\"frame_len\":{},\"rate_pps\":{},\"count\":{},\"channel\":{},\"tr471_cmd\":\"{}\",\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s4_aot_loaded_mask\":0,\"canon042_excluded\":true}}",
                        duration, rate_mbps, tx_if, spec.frame_len, spec.rate_pps, spec.count, spec.channel, cmd_line
                    );
                } else {
                    println!("dry-run: write '{cmd_line}' -> {tr471_path_str}");
                }
                return Ok(());
            }
            write_debugfs_no_symlink(tr471_path, &format!("{cmd_line}\n"))?;
            if json {
                println!(
                    "{{\"action\":\"start\",\"dry_run\":false,\"duration\":{},\"rate_mbps\":{},\"tx_if\":\"{}\",\"frame_len\":{},\"rate_pps\":{},\"count\":{},\"channel\":{},\"tr471_cmd\":\"{}\",\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s4_aot_loaded_mask\":0,\"canon042_excluded\":true}}",
                    duration, rate_mbps, tx_if, spec.frame_len, spec.rate_pps, spec.count, spec.channel, cmd_line
                );
            } else {
                println!("bench started: {cmd_line}");
            }
            Ok(())
        }
        "stop" => {
            let mut zero_scratch = false;
            let mut dry_run = global_dry_run;
            let mut json = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--zero-scratch" => zero_scratch = true,
                    "--dry-run" => dry_run = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown bench stop option: {other}")),
                }
            }
            if dry_run {
                let planned = if zero_scratch { DP_ARENA_S2_S3_BYTES } else { 0 };
                if json {
                    println!(
                        "{{\"action\":\"stop\",\"dry_run\":true,\"zero_scratch\":{},\"zeroed_bytes\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s5_guard_bytes\":null,\"s5_bytes_verified\":false,\"s5_verify_mode\":\"dry_run_unverified\"}}",
                        zero_scratch, planned
                    );
                } else {
                    println!(
                        "dry-run: bench stop tr471={tr471_path_str} zero_scratch={zero_scratch} planned_zero_bytes={planned} s5_guard_bytes=unverified s5_bytes_verified=false s5_verify_mode=dry_run_unverified"
                    );
                }
                return Ok(());
            }
            match fs::symlink_metadata(tr471_path) {
                Ok(_) => write_debugfs_no_symlink(tr471_path, "stop\n")?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("lstat {tr471_path_str}: {e}")),
            }
            let zeroed = if zero_scratch {
                zero_dp_arena_s2_s3(transport)?
            } else {
                0
            };
            if json {
                println!(
                    "{{\"action\":\"stop\",\"dry_run\":false,\"zero_scratch\":{},\"zeroed_bytes\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s5_guard_bytes\":null,\"s5_bytes_verified\":false,\"s5_verify_mode\":\"unverified\"}}",
                    zero_scratch, zeroed
                );
            } else {
                println!(
                    "bench stopped: zero_scratch={zero_scratch} zeroed_bytes={zeroed} s2_s3_range=0x80000..0xBFFFF s5_guard_bytes=unverified s5_bytes_verified=false s5_verify_mode=unverified"
                );
            }
            Ok(())
        }
        "zero-scratch" => {
            let mut dry_run = global_dry_run;
            let mut json = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--dry-run" => dry_run = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown bench zero-scratch option: {other}")),
                }
            }
            if dry_run {
                if json {
                    println!(
                        "{{\"action\":\"zero-scratch\",\"dry_run\":true,\"planned_zero_bytes\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s5_guard_bytes\":null,\"s5_bytes_verified\":false,\"s5_verify_mode\":\"dry_run_unverified\"}}",
                        DP_ARENA_S2_S3_BYTES
                    );
                } else {
                    println!(
                        "dry-run: zero DP_Arena S2+S3 (0x80000..0xBFFFF) planned_zero_bytes={DP_ARENA_S2_S3_BYTES} s5_guard_bytes=unverified s5_bytes_verified=false s5_verify_mode=dry_run_unverified"
                    );
                }
                return Ok(());
            }
            let zeroed = zero_dp_arena_s2_s3(transport)?;
            if json {
                println!(
                    "{{\"action\":\"zero-scratch\",\"dry_run\":false,\"zeroed_bytes\":{},\"s2_s3_range\":\"0x80000..0xBFFFF\",\"s5_guard_bytes\":null,\"s5_bytes_verified\":false,\"s5_verify_mode\":\"unverified\"}}",
                    zeroed
                );
            } else {
                println!(
                    "zeroed DP_Arena S2+S3: zeroed_bytes={zeroed} s2_s3_range=0x80000..0xBFFFF s5_guard_bytes=unverified s5_bytes_verified=false s5_verify_mode=unverified"
                );
            }
            Ok(())
        }
        other => Err(format!(
            "unknown bench subcommand '{other}' (expected status | start | stop | zero-scratch)"
        )),
    }
}

fn cmd_clk(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    let sub_args = if args.is_empty() { &[][..] } else { &args[1..] };
    match sub {
        "status" => {
            let mut json = false;
            for arg in sub_args {
                match arg.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown clk status option: {other}")),
                }
            }
            if json {
                println!(
                    "{{\"npu_clk_locked_mhz\":{},\"idea_npu_15_dvfs\":\"off\",\"idea_pwr_22_therm_dvfs\":\"off\"}}",
                    NPU_CLK_LOCKED_MHZ
                );
            } else {
                println!(
                    "npu_clk_locked_mhz={NPU_CLK_LOCKED_MHZ} idea_npu_15_dvfs=off idea_pwr_22_therm_dvfs=off"
                );
            }
            Ok(())
        }
        "lock" => {
            let mhz_arg = sub_args
                .first()
                .ok_or("usage: ctl clk lock <800> [--json]")?;
            let mhz = parse_u32(mhz_arg)?;
            let mut json = false;
            for arg in &sub_args[1..] {
                match arg.as_str() {
                    "--json" => json = true,
                    other => return Err(format!("unknown clk lock option: {other}")),
                }
            }
            if mhz != NPU_CLK_LOCKED_MHZ {
                return Err(format!(
                    "EPERM: NPU clock lock must be {NPU_CLK_LOCKED_MHZ} MHz (IDEA-NPU-15/IDEA-PWR-22 DVFS default OFF; rejected {mhz} MHz)"
                ));
            }
            if json {
                println!(
                    "{{\"action\":\"lock\",\"npu_clk_locked_mhz\":{},\"locked\":true,\"idea_npu_15_dvfs\":\"off\",\"idea_pwr_22_therm_dvfs\":\"off\"}}",
                    NPU_CLK_LOCKED_MHZ
                );
            } else {
                println!(
                    "npu_clk_locked_mhz={NPU_CLK_LOCKED_MHZ} locked=true idea_npu_15_dvfs=off idea_pwr_22_therm_dvfs=off"
                );
            }
            Ok(())
        }
        other => Err(format!(
            "unknown clk subcommand '{other}' (expected status | lock <800>)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aqm_flag_roundtrip_with_epoch_and_all_6_bits() {
        let flags = vec![
            "en".into(),
            "bridge-l4s".into(),
            "sta-drop".into(),
            "sta-ecn".into(),
            "classic-ecn".into(),
            "debug".into(),
        ];
        let v = encode_aqm_flags(7, &flags).unwrap();
        assert_eq!(v, 0xA507_003F);
        assert_eq!(decode_mib13_epoch(v), 7);
        assert_eq!(
            decode_aqm_flags(v),
            vec!["en", "bridge-l4s", "sta-drop", "sta-ecn", "classic-ecn", "debug"]
        );

        let lock_path = std::env::temp_dir().join(format!("xr-ctl-aqm-{}.lock", std::process::id()));
        let lock_str = lock_path.to_str().unwrap();
        let mut mock = MockTransport::new();
        let before_epoch = decode_mib13_epoch(mock.get_mib(13).unwrap());
        cmd_aqm(&mut mock, &["set".into(), "en".into(), "sta-ecn".into()], false, lock_str).unwrap();
        let after = mock.get_mib(13).unwrap();
        assert_eq!(decode_mib13_epoch(after), before_epoch.wrapping_add(1));
        assert_eq!(decode_aqm_flags(after), vec!["en", "sta-ecn"]);
        let _ = fs::remove_file(&lock_path);
    }

    #[test]
    fn mib13_single_writer_lock_rejects_bypass_with_ebusy() {
        let lock_path = std::env::temp_dir().join(format!("xr-ctl-busy-{}.lock", std::process::id()));
        let lock_str = lock_path.to_str().unwrap();
        let _ = fs::remove_file(&lock_path);
        let _held = xr_sys::FileLock::try_lock_exclusive(lock_str).unwrap();
        let mut mock = MockTransport::new();
        let orig = mock.get_mib(13).unwrap();

        let err_aqm = cmd_aqm(&mut mock, &["set".into(), "en".into()], false, lock_str).unwrap_err();
        assert!(err_aqm.contains("EBUSY"), "got: {err_aqm}");
        assert_eq!(mock.get_mib(13).unwrap(), orig);

        let err_mib = cmd_mib(
            &mut mock,
            &["set".into(), "13".into(), "0xA5090001".into()],
            false,
            lock_str,
        )
        .unwrap_err();
        assert!(err_mib.contains("EBUSY"), "got: {err_mib}");
        assert_eq!(mock.get_mib(13).unwrap(), orig);

        // dry-run remains allowed without taking the writer lock.
        assert!(cmd_aqm(&mut mock, &["set".into(), "en".into()], true, lock_str).is_ok());
        drop(_held);
        let _ = fs::remove_file(&lock_path);
    }

    #[test]
    fn aqm_status_marks_bridge_l4s_unlinked_only_when_bit_set() {
        let with_bridge = format_aqm_status(0xA501_0003); // EN | BRIDGE_L4S
        assert!(with_bridge.contains("flags=en,bridge-l4s"));
        assert!(with_bridge.contains("bridge-l4s: unlinked"));
        assert!(with_bridge.contains("epoch=1"));

        let without_bridge = format_aqm_status(0xA501_0009); // EN | STA_ECN
        assert!(!without_bridge.contains("unlinked"));
        assert!(without_bridge.contains("flags=en,sta-ecn"));

        let lock_path = std::env::temp_dir().join(format!("xr-ctl-mib30-{}.lock", std::process::id()));
        let lock_str = lock_path.to_str().unwrap();
        let mut mock = MockTransport::new();
        assert!(cmd_mib(
            &mut mock,
            &["get".to_string(), "30".to_string()],
            false,
            lock_str
        )
        .is_err());
        let mut mock_v2 = MockTransport::with_abi_v2();
        assert_eq!(mock_v2.get_mib(30).unwrap(), 0x5632_0001);
        assert!(cmd_mib(
            &mut mock_v2,
            &["set".to_string(), "30".to_string(), "0x56320003".to_string()],
            false,
            lock_str
        )
        .is_ok());
        assert_eq!(mock_v2.get_mib(30).unwrap(), 0x5632_0003);
    }

    #[test]
    fn ctl_mock_status_and_mib() {
        assert!(run(&["--mock-transport".into(), "status".into()]).is_ok());
        assert!(run(&["--mock-transport".into(), "mib".into(), "get".into(), "13".into()]).is_ok());
        assert!(run(&["--mock-transport".into(), "mib".into(), "get".into(), "0".into()]).is_err());
    }

    #[test]
    fn ctl_aot_validation_and_pmu_delta() {
        let mut slot = vec![0u8; AOT_SLOT_SIZE];
        slot[0..4].copy_from_slice(&AOT_SLOT_MAGIC.to_le_bytes());
        slot[0x0C..0x10].copy_from_slice(&9u32.to_le_bytes());
        slot[0x10..0x14].copy_from_slice(&3u32.to_le_bytes());
        slot[0x80..0x84].copy_from_slice(&AOT_VERIFY_MAGIC.to_le_bytes());
        let c1 = crc32_update(0, &slot[..0x7C]);
        let crc = crc32_update(c1, &slot[0x80..]);
        slot[0x7C..0x80].copy_from_slice(&crc.to_le_bytes());
        assert_eq!(validate_opa2_bytes(&slot).unwrap(), (9, 3, crc));
        slot[0x100] ^= 1;
        assert!(validate_opa2_bytes(&slot).is_err());

        let mut prev = vec![0u8; NDBG_CNT_BYTES];
        let mut cur = vec![0u8; NDBG_CNT_BYTES];
        let wr = |b: &mut [u8], idx: usize, v: u32| {
            b[idx * 4..idx * 4 + 4].copy_from_slice(&v.to_le_bytes());
        };
        wr(&mut prev, 60, u32::MAX - 99);
        wr(&mut cur, 60, 900); // wrap-around delta = 1000
        wr(&mut cur, 61, 4);
        wr(&mut cur, 66, 1000);
        wr(&mut cur, 67, 4000);
        let mut acc = PmuAcc::default();
        pmu_step_add(&mut acc, &prev, &cur);
        assert_eq!(acc.h2_work_cyc, 1000);
        assert_eq!(acc.h2_work_frames, 4);
        assert!((pct(acc.h2_busy, acc.h2_total) - 25.0).abs() < 0.01);
    }

    #[test]
    fn zero_dp_arena_s2_s3_exact_bounds_and_abi_v1_rejection() {
        // ABI v1 must be rejected.
        let mut v1 = MockTransport::new();
        let err = zero_dp_arena_s2_s3(&mut v1).unwrap_err();
        assert!(err.contains("EOPNOTSUPP"), "got: {err}");

        // ABI v2 with pre-populated sentinel bytes across S0/S1, S2+S3, S4, S5.
        let mut v2 = MockTransport::with_abi_v2();
        let mut arena = vec![0u8; WrDramWindow::DpArena.size_bytes() as usize];
        arena[0..DP_ARENA_S2_S3_OFFSET as usize].fill(0xAA);
        arena[DP_ARENA_S2_S3_OFFSET as usize..DP_ARENA_S4_OFFSET as usize].fill(0x55);
        arena[DP_ARENA_S4_OFFSET as usize..DP_ARENA_S5_OFFSET as usize].fill(0xBB);
        // S5 remains 0x00 guard moat.
        v2.wr_dram.insert(WrDramWindow::DpArena as u32, arena);

        let zeroed = zero_dp_arena_s2_s3(&mut v2).unwrap();
        assert_eq!(zeroed, 262_144);
        let after = v2.wr_dram.get(&(WrDramWindow::DpArena as u32)).unwrap();
        assert!(
            after[0..DP_ARENA_S2_S3_OFFSET as usize]
                .iter()
                .all(|&b| b == 0xAA),
            "S0/S1 must remain untouched"
        );
        assert!(
            after[DP_ARENA_S2_S3_OFFSET as usize..DP_ARENA_S4_OFFSET as usize]
                .iter()
                .all(|&b| b == 0x00),
            "S2+S3 must be completely zeroed"
        );
        assert!(
            after[DP_ARENA_S4_OFFSET as usize..DP_ARENA_S5_OFFSET as usize]
                .iter()
                .all(|&b| b == 0xBB),
            "S4 must remain untouched"
        );
        assert!(
            after[DP_ARENA_S5_OFFSET as usize..]
                .iter()
                .all(|&b| b == 0x00),
            "S5 moat must remain 0"
        );

        // Fresh ABI v2 mock: writes must never extend past S4 offset (0xC0000).
        let mut fresh = MockTransport::with_abi_v2();
        assert_eq!(zero_dp_arena_s2_s3(&mut fresh).unwrap(), 262_144);
        assert_eq!(
            fresh.wr_dram.get(&(WrDramWindow::DpArena as u32)).unwrap().len(),
            DP_ARENA_S4_OFFSET as usize
        );
    }

    #[test]
    fn bench_s4_mutex_canon042_bounds_symlink_and_clk_lock() {
        let mut mock = MockTransport::with_abi_v2();
        assert_eq!(read_aot_loaded_mask(&mut mock).unwrap(), 0);

        // Inject S4 loaded_mask != 0 at NdbgRo offset 0x280 + 52 * 4 = 0x350.
        let mut ndbg = vec![0u8; 0x1000];
        let off = (NDBG_CNT_OFF as usize) + 52 * 4;
        ndbg[off..off + 4].copy_from_slice(&0x1u32.to_le_bytes());
        mock.ro_dram.insert(RoDramWindow::NdbgRo as u32, ndbg);
        assert_eq!(read_aot_loaded_mask(&mut mock).unwrap(), 1);

        let err_s4 = cmd_bench(
            &mut mock,
            "/nonexistent",
            &["start".into(), "--dry-run".into()],
            false,
        )
        .unwrap_err();
        assert!(err_s4.contains("EBUSY"), "got: {err_s4}");

        // Clear S4 mask -> dry-run start succeeds.
        let mut clean = MockTransport::with_abi_v2();
        assert!(cmd_bench(
            &mut clean,
            "/nonexistent",
            &["start".into(), "--duration".into(), "10".into(), "--rate-mbps".into(), "1000".into(), "--tx-if".into(), "eth0".into(), "--dry-run".into()],
            false,
        )
        .is_ok());

        // CANON-042 flags rejected.
        for bad in ["--xdp", "--xsk", "--af-xdp", "--canon-042", "--xdp=1"] {
            let err = cmd_bench(&mut clean, "/nonexistent", &["start".into(), bad.into()], true)
                .unwrap_err();
            assert!(err.contains("EPERM"), "flag {bad} got: {err}");
        }

        // Parameter bounds rejected.
        assert!(cmd_bench(&mut clean, "/nonexistent", &["start".into(), "--duration".into(), "0".into()], true).is_err());
        assert!(cmd_bench(&mut clean, "/nonexistent", &["start".into(), "--duration".into(), "61".into()], true).is_err());
        assert!(cmd_bench(&mut clean, "/nonexistent", &["start".into(), "--rate-mbps".into(), "0".into()], true).is_err());
        assert!(cmd_bench(&mut clean, "/nonexistent", &["start".into(), "--rate-mbps".into(), "10001".into()], true).is_err());
        assert!(cmd_bench(&mut clean, "/nonexistent", &["start".into(), "--tx-if".into(), "../eth0".into()], true).is_err());

        // Symlink tr471 rejected on both start and stop (non-dry-run).
        let tmp = std::env::temp_dir().join(format!("xr-ctl-bench-sym-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("airoha_npu")).unwrap();
        let target_f = tmp.join("real_tr471");
        fs::write(&target_f, "").unwrap();
        std::os::unix::fs::symlink(&target_f, tmp.join("airoha_npu/tr471")).unwrap();
        let tmp_str = tmp.to_str().unwrap();
        let err_sym_start = cmd_bench(&mut clean, tmp_str, &["start".into()], false).unwrap_err();
        assert!(err_sym_start.contains("symlink"), "got: {err_sym_start}");
        let err_sym_stop = cmd_bench(&mut clean, tmp_str, &["stop".into()], false).unwrap_err();
        assert!(err_sym_stop.contains("symlink"), "got: {err_sym_stop}");
        let _ = fs::remove_dir_all(&tmp);

        // clk status & lock 800 PASS; lock 600/720 FAIL.
        assert!(cmd_clk(&["status".into()]).is_ok());
        assert!(cmd_clk(&["lock".into(), "800".into()]).is_ok());
        let err_600 = cmd_clk(&["lock".into(), "600".into()]).unwrap_err();
        assert!(err_600.contains("EPERM"), "got: {err_600}");
        let err_720 = cmd_clk(&["lock".into(), "720".into()]).unwrap_err();
        assert!(err_720.contains("EPERM"), "got: {err_720}");
    }

    #[test]
    fn tr471_bench_start_cmd_kernel_992_50_whitelist_and_bounds() {
        let cases = [
            (1u32, 1u32, 64u32, "eth0", 0u32),
            (1000, 10, 1500, "lan2", 1),
            (10_000, 60, 1518, "lan3", 2),
            (10_000, 60, 64, "phy0-ap0", 4),
            (2_500, 30, 1500, "wan", 0),
        ];
        for (rate_mbps, duration_secs, frame_len, tx_if, expected_ch) in cases {
            let cmd = build_tr471_bench_start_cmd(duration_secs, rate_mbps, tx_if, frame_len)
                .unwrap_or_else(|e| panic!("case ({rate_mbps},{duration_secs},{frame_len},{tx_if}): {e}"));
            assert!(cmd.len() < 256, "exceeds kernel char buf[256]: len={}", cmd.len());
            assert!(cmd.starts_with("start "), "cmd={cmd}");
            assert!(cmd.contains("rate_bps=0"), "must zero rate_bps and pace via rate_pps: {cmd}");
            assert!(!cmd.contains("duration="), "legacy key leaked: {cmd}");
            assert!(!cmd.contains("rate_mbps="), "legacy key leaked: {cmd}");
            assert!(!cmd.contains("tx_if="), "legacy key leaked: {cmd}");

            let mut mode = 0u32;
            let mut fl = 0u32;
            let mut count = 0u32;
            let mut rate_pps = 0u32;
            let mut burst = 0u32;
            let mut ch = u32::MAX;
            let mut test_id = 0u32;
            let mut tmpl_addr = 0u32;
            let mut tmpl_len = 0u32;
            let mut seq_off = 0u32;
            let mut timeout_ms = u32::MAX;

            for tok in cmd.split_whitespace().skip(1) {
                let (k, v) = tok.split_once('=').expect("key=val");
                assert!(
                    KERNEL_TR471_ALLOWED_KEYS.contains(&k),
                    "key '{k}' not in kernel 992-50 whitelist: {cmd}"
                );
                let num = if let Some(hex) = v.strip_prefix("0x") {
                    u32::from_str_radix(hex, 16)
                        .unwrap_or_else(|_| panic!("hex value '{v}' for '{k}' must fit u32"))
                } else {
                    v.parse::<u32>()
                        .unwrap_or_else(|_| panic!("value '{v}' for '{k}' must fit u32"))
                };
                match k {
                    "mode" => mode = num,
                    "frame_len" => fl = num,
                    "count" => count = num,
                    "rate_pps" => rate_pps = num,
                    "burst" => burst = num,
                    "channel" => ch = num,
                    "test_id" => test_id = num,
                    "tmpl_addr" => tmpl_addr = num,
                    "tmpl_len" => tmpl_len = num,
                    "seq_off" => seq_off = num,
                    "timeout_ms" => timeout_ms = num,
                    _ => {}
                }
            }
            assert_eq!(mode, 1);
            assert!((64..=1518).contains(&fl));
            assert!((1..=0x7fff_ffff).contains(&count));
            assert!(rate_pps >= 1);
            assert!((1..=32).contains(&burst));
            assert_eq!(ch, expected_ch);
            assert!(ch < 7);
            assert_ne!(test_id, 0);
            // Kernel 992-50 validate_cfg invariants (lines 760-768):
            assert_ne!(tmpl_addr, 0, "tmpl_addr must be non-zero: {cmd}");
            assert_eq!(tmpl_addr & 3, 0, "tmpl_addr must be 4-byte aligned: {cmd}");
            assert!(
                tmpl_len >= fl && tmpl_len <= 2048,
                "tmpl_len={tmpl_len} must satisfy frame_len({fl})..=2048: {cmd}"
            );
            assert!(
                seq_off >= 14 && seq_off <= fl - 4,
                "seq_off={seq_off} must satisfy 14..=frame_len-4({}): {cmd}",
                fl - 4
            );
            assert!(timeout_ms <= 2000);
        }

        // Reject out-of-range frame_len and unknown tx_if.
        assert!(build_tr471_bench_start_cmd(10, 1000, "eth0", 63).is_err());
        assert!(build_tr471_bench_start_cmd(10, 1000, "eth0", 1519).is_err());
        assert!(build_tr471_bench_start_cmd(10, 1000, "br-lan", 1500).is_err());
        assert!(build_tr471_bench_start_cmd(10, 1000, "../eth0", 1500).is_err());
        assert!(build_tr471_bench_start_cmd(10, 1000, "eth9", 1500).is_err());
    }

    #[test]
    fn verify_s5_guard_bytes_and_dp_arena_s5_zero_fail_closed() {
        let clean = vec![0u8; DP_ARENA_S5_BYTES as usize];
        assert_eq!(verify_s5_guard_bytes(&clean).unwrap(), 0);

        // Wrong slice lengths rejected.
        assert!(verify_s5_guard_bytes(&[]).is_err());
        assert!(verify_s5_guard_bytes(&clean[..clean.len() - 1]).is_err());

        // Single non-zero byte at start, middle, or end rejected.
        for pos in [0usize, 65_536, clean.len() - 1] {
            let mut dirty = clean.clone();
            dirty[pos] = 0x42;
            let err = verify_s5_guard_bytes(&dirty).unwrap_err();
            assert!(err.contains("S5 guard band non-zero"), "pos={pos} got: {err}");
        }

        // ABI v1 transport rejected fail-closed.
        let mut v1 = MockTransport::new();
        let err_v1 = verify_dp_arena_s5_zero(&mut v1).unwrap_err();
        assert!(err_v1.contains("EOPNOTSUPP"), "got: {err_v1}");

        // ABI v2 healthy with MIB30 DP_ARENA_EN returns AbiHealthOnlyNoRoDramWindow (honest gap).
        let mut v2 = MockTransport::with_abi_v2();
        assert_eq!(
            verify_dp_arena_s5_zero(&mut v2).unwrap(),
            S5VerificationStatus::AbiHealthOnlyNoRoDramWindow
        );

        // ABI v2 with DP_ARENA_EN cleared fails closed.
        v2.mibs.insert(30, 0x5632_0000);
        let err_revoked = verify_dp_arena_s5_zero(&mut v2).unwrap_err();
        assert!(err_revoked.contains("EOPNOTSUPP"), "got: {err_revoked}");

        // Unhealthy NPU fails closed.
        let mut unhealthy = MockTransport::with_abi_v2();
        unhealthy.info.healthy = false;
        let err_unhealthy = verify_dp_arena_s5_zero(&mut unhealthy).unwrap_err();
        assert!(err_unhealthy.contains("EIO"), "got: {err_unhealthy}");

        // FIX-T13: probe_dp_arena_s5_or_inactive accepts cold-boot 0x00000000 and cleanly
        // disabled 0x56320000 (0 B resident in firmware), while rejecting malformed MIB30/v1/unhealthy.
        let mut v2_cold = MockTransport::with_abi_v2();
        v2_cold.mibs.insert(30, 0x0000_0000);
        assert_eq!(
            probe_dp_arena_s5_or_inactive(&mut v2_cold).unwrap(),
            S5VerificationStatus::DpArenaInactive
        );
        v2_cold.mibs.insert(30, 0x5632_0000);
        assert_eq!(
            probe_dp_arena_s5_or_inactive(&mut v2_cold).unwrap(),
            S5VerificationStatus::DpArenaInactive
        );
        v2_cold.mibs.insert(30, 0x5632_0001);
        assert_eq!(
            probe_dp_arena_s5_or_inactive(&mut v2_cold).unwrap(),
            S5VerificationStatus::AbiHealthOnlyNoRoDramWindow
        );
        v2_cold.mibs.insert(30, 0xDEAD_BEEF);
        assert!(probe_dp_arena_s5_or_inactive(&mut v2_cold)
            .unwrap_err()
            .contains("EIO"));
        v2_cold.mibs.insert(30, 0x5632_8000);
        assert!(probe_dp_arena_s5_or_inactive(&mut v2_cold)
            .unwrap_err()
            .contains("EIO"));
        assert!(probe_dp_arena_s5_or_inactive(&mut v1)
            .unwrap_err()
            .contains("EOPNOTSUPP"));
        assert!(probe_dp_arena_s5_or_inactive(&mut unhealthy)
            .unwrap_err()
            .contains("EIO"));
    }

    #[test]
    fn is_canon042_flag_covers_all_variants() {
        for forbidden in [
            "--xdp",
            "--xsk",
            "--af-xdp",
            "--af_xdp",
            "--canon-042",
            "--canon_042",
            "--canon042",
            "--xdp-flood-shield",
            "--xdp_flood_shield",
            "--xdp-shield",
            "--canon042-shield",
            "--flow-cls",
            "--CANON042=1",
            "--xdp-flood-shield=true",
            "--xsk=eth0",
        ] {
            assert!(is_canon042_flag(forbidden), "expected forbidden: {forbidden}");
        }
        for allowed in ["--duration", "--rate-mbps", "--frame-len", "--tx-if", "--dry-run", "--json", "flow-cls"] {
            assert!(!is_canon042_flag(allowed), "expected allowed: {allowed}");
        }
    }
}
