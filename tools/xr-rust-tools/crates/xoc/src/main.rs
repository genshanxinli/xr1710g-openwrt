#![forbid(unsafe_code)]
//! `xoc` — Offline AOT slot container tool compatible with `tools/npu-aot/`
//! (OPA2/OPVF 32 KiB slot, CRC32, SHA-256, full verifier bounds) plus Ed25519
//! cryptographic signing and verification release chain (`XOS1` signed bundle).

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use xr_crypto::ed25519;
use xr_crypto::sha::sha256;
use xr_crypto::{crc32_update, from_hex, to_hex};

pub const SLOT_MAGIC: u32 = 0x3241_504F; // "OPA2"
pub const VERIFY_MAGIC: u32 = 0x4656_504F; // "OPVF"
pub const SIGNED_MAGIC: u32 = 0x3153_4F58; // "XOS1"
pub const SLOT_SIZE: usize = 0x8000;
pub const SLOT_HDR_OFF: usize = 0x0000;
pub const SLOT_CERT_OFF: usize = 0x0080;
pub const SLOT_CODE_OFF: usize = 0x0100;
pub const SLOT_CODE_MAX: usize = 0x6F00;
pub const SLOT_RODATA_OFF: usize = 0x7000;
pub const SLOT_RODATA_MAX: usize = 0x1000;
pub const SLOT_CRC_OFF: usize = 0x007C;
pub const SIGNED_HDR_SIZE: usize = 128;

pub const ABI_MAJOR: u16 = 2;
pub const ABI_MINOR: u16 = 12;
pub const VERIFIER_PROFILE: u32 = 0x0001_0001;
pub const SLOT_FLAG_MASK: u8 = 0x03;

// Verifier bounds aligned with `tools/npu-aot/npu_aot/abi.py` & `container.py`
pub const MAX_CYCLES: u32 = 120_000;
pub const MAX_STACK: u32 = 512;
pub const MAX_INSNS: u32 = 1024;
pub const MAX_LOOP_DEPTH: u32 = 4;
pub const OP_PKT_CAP: u32 = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSummary {
    pub program_id: u32,
    pub generation: u32,
    pub code_size: u32,
    pub rodata_size: u32,
    pub max_cycles: u32,
    pub max_stack: u32,
    pub insn_count: u32,
    pub crc32: u32,
    pub code_sha256: [u8; 32],
    pub slot_sha256: [u8; 32],
}

pub fn slot_crc32(slot: &[u8]) -> Result<u32, String> {
    if slot.len() != SLOT_SIZE {
        return Err(format!(
            "slot must be exactly 0x{SLOT_SIZE:x} bytes, got {}",
            slot.len()
        ));
    }
    let c1 = crc32_update(0, &slot[..SLOT_CRC_OFF]);
    Ok(crc32_update(c1, &slot[0x80..]))
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Validate a 32 KiB `tools/npu-aot/` compatible `OPA2`/`OPVF` slot image,
/// matching every structural and verifier bound check in `container.py::validate_slot`.
pub fn validate_slot(slot: &[u8]) -> Result<SlotSummary, String> {
    if slot.len() != SLOT_SIZE {
        return Err(format!("invalid slot size: {} != {SLOT_SIZE}", slot.len()));
    }
    let h = &slot[SLOT_HDR_OFF..SLOT_HDR_OFF + 128];
    let c = &slot[SLOT_CERT_OFF..SLOT_CERT_OFF + 128];

    if rd_u32(h, 0x00) != SLOT_MAGIC {
        return Err("bad slot magic (expected OPA2)".to_string());
    }
    if h[0x04] != 1 {
        return Err(format!("unsupported hdr_version {}", h[0x04]));
    }
    if h[0x05] & !SLOT_FLAG_MASK != 0 {
        return Err(format!("invalid slot flags 0x{:02x}", h[0x05]));
    }
    if rd_u16(h, 0x06) != 128 {
        return Err("bad hdr_size".to_string());
    }
    if rd_u16(h, 0x08) != ABI_MAJOR || rd_u16(h, 0x0A) != ABI_MINOR {
        return Err(format!(
            "unsupported ABI {}.{}",
            rd_u16(h, 0x08),
            rd_u16(h, 0x0A)
        ));
    }
    let program_id = rd_u32(h, 0x0C);
    let generation = rd_u32(h, 0x10);
    let code_offset = rd_u32(h, 0x18) as usize;
    let code_size = rd_u32(h, 0x1C);
    let rodata_offset = rd_u32(h, 0x20) as usize;
    let rodata_size = rd_u32(h, 0x24);
    let entry_offset = rd_u32(h, 0x28) as usize;
    let max_cycles = rd_u32(h, 0x2C);
    let max_stack = rd_u32(h, 0x30);
    let verifier_profile = rd_u32(h, 0x34);
    let hdr_crc = rd_u32(h, 0x7C);

    if code_offset != SLOT_CODE_OFF
        || code_size == 0
        || code_size % 4 != 0
        || code_size as usize > SLOT_CODE_MAX
    {
        return Err(format!(
            "invalid code region off=0x{code_offset:x} size=0x{code_size:x}"
        ));
    }
    if rodata_offset != SLOT_RODATA_OFF
        || rodata_size % 4 != 0
        || rodata_size as usize > SLOT_RODATA_MAX
    {
        return Err(format!(
            "invalid rodata region off=0x{rodata_offset:x} size=0x{rodata_size:x}"
        ));
    }
    if entry_offset != SLOT_CODE_OFF
        || entry_offset % 4 != 0
        || entry_offset >= code_offset + code_size as usize
    {
        return Err(format!("bad entry_offset 0x{entry_offset:x}"));
    }
    if !(1..=MAX_CYCLES).contains(&max_cycles) {
        return Err(format!("max_cycles out of range: {max_cycles}"));
    }
    if max_stack > MAX_STACK {
        return Err(format!("max_stack out of range: {max_stack}"));
    }
    if verifier_profile != VERIFIER_PROFILE {
        return Err(format!(
            "unsupported verifier profile 0x{verifier_profile:08x}"
        ));
    }
    if h[0x4C..0x7C].iter().any(|&b| b != 0) {
        return Err("non-zero reserved header bytes".to_string());
    }

    // Verify OPVF cert (matching container.py:209-227)
    if rd_u32(c, 0x00) != VERIFY_MAGIC {
        return Err("bad verify cert magic (expected OPVF)".to_string());
    }
    if rd_u32(c, 0x04) != VERIFIER_PROFILE {
        return Err("cert profile mismatch".to_string());
    }
    let insn_count = rd_u32(c, 0x08);
    let loop_depth = rd_u32(c, 0x0C);
    let max_pkt_read = rd_u32(c, 0x10);
    if !(1..=MAX_INSNS).contains(&insn_count) {
        return Err(format!("invalid cert insn_count {insn_count}"));
    }
    if loop_depth > MAX_LOOP_DEPTH {
        return Err(format!("invalid cert loop_depth {loop_depth}"));
    }
    if max_pkt_read > OP_PKT_CAP {
        return Err(format!("invalid cert max_pkt_read {max_pkt_read}"));
    }
    if rd_u32(c, 0x14) != max_stack
        || rd_u32(c, 0x18) != max_cycles
        || rd_u32(c, 0x1C) != code_size
    {
        return Err("cert/header metadata mismatch".to_string());
    }
    if c[0x40..0x80].iter().any(|&b| b != 0) {
        return Err("non-zero reserved cert bytes".to_string());
    }

    let computed_crc = slot_crc32(slot)?;
    if hdr_crc != computed_crc {
        return Err(format!(
            "slot CRC32 mismatch: hdr=0x{hdr_crc:08x} computed=0x{computed_crc:08x}"
        ));
    }

    let code = &slot[code_offset..code_offset + code_size as usize];
    let code_sha256 = sha256(code);
    if code_sha256 != c[0x20..0x40] {
        return Err("OPVF SHA-256 code digest mismatch".to_string());
    }

    // Padding must be zero
    if slot[code_offset + code_size as usize..rodata_offset]
        .iter()
        .any(|&b| b != 0)
        || slot[rodata_offset + rodata_size as usize..]
            .iter()
            .any(|&b| b != 0)
    {
        return Err("non-zero padding in slot image".to_string());
    }

    Ok(SlotSummary {
        program_id,
        generation,
        code_size,
        rodata_size,
        max_cycles,
        max_stack,
        insn_count,
        crc32: hdr_crc,
        code_sha256,
        slot_sha256: sha256(slot),
    })
}

/// Build a valid 32 KiB `OPA2` slot for testing or minimal RV32IM payloads.
pub fn build_minimal_slot(
    program_id: u32,
    generation: u32,
    code: &[u8],
    rodata: &[u8],
) -> Result<Vec<u8>, String> {
    if code.is_empty() || code.len() % 4 != 0 || code.len() > SLOT_CODE_MAX {
        return Err("code must be non-empty, 4-byte aligned, <= 0x6F00".to_string());
    }
    if rodata.len() % 4 != 0 || rodata.len() > SLOT_RODATA_MAX {
        return Err("rodata must be 4-byte aligned, <= 0x1000".to_string());
    }
    let mut slot = vec![0u8; SLOT_SIZE];
    // op_slot_hdr (128 B)
    slot[0x00..0x04].copy_from_slice(&SLOT_MAGIC.to_le_bytes());
    slot[0x04] = 1; // hdr_version
    slot[0x05] = 0x03; // FLAG_REQUIRE_HART6 | FLAG_FALLBACK_OK
    slot[0x06..0x08].copy_from_slice(&128u16.to_le_bytes());
    slot[0x08..0x0A].copy_from_slice(&ABI_MAJOR.to_le_bytes());
    slot[0x0A..0x0C].copy_from_slice(&ABI_MINOR.to_le_bytes());
    slot[0x0C..0x10].copy_from_slice(&program_id.to_le_bytes());
    slot[0x10..0x14].copy_from_slice(&generation.to_le_bytes());
    slot[0x18..0x1C].copy_from_slice(&(SLOT_CODE_OFF as u32).to_le_bytes());
    slot[0x1C..0x20].copy_from_slice(&(code.len() as u32).to_le_bytes());
    slot[0x20..0x24].copy_from_slice(&(SLOT_RODATA_OFF as u32).to_le_bytes());
    slot[0x24..0x28].copy_from_slice(&(rodata.len() as u32).to_le_bytes());
    slot[0x28..0x2C].copy_from_slice(&(SLOT_CODE_OFF as u32).to_le_bytes());
    slot[0x2C..0x30].copy_from_slice(&8000u32.to_le_bytes()); // max_cycles
    slot[0x30..0x34].copy_from_slice(&64u32.to_le_bytes()); // max_stack
    slot[0x34..0x38].copy_from_slice(&VERIFIER_PROFILE.to_le_bytes());

    // op_verify_cert (128 B at 0x80)
    let c = &mut slot[SLOT_CERT_OFF..SLOT_CERT_OFF + 128];
    c[0x00..0x04].copy_from_slice(&VERIFY_MAGIC.to_le_bytes());
    c[0x04..0x08].copy_from_slice(&VERIFIER_PROFILE.to_le_bytes());
    c[0x08..0x0C].copy_from_slice(&((code.len() / 4) as u32).to_le_bytes()); // insn_count
    c[0x0C..0x10].copy_from_slice(&0u32.to_le_bytes()); // loop_depth
    c[0x10..0x14].copy_from_slice(&64u32.to_le_bytes()); // max_pkt_read
    c[0x14..0x18].copy_from_slice(&64u32.to_le_bytes()); // max_stack
    c[0x18..0x1C].copy_from_slice(&8000u32.to_le_bytes()); // max_cycles
    c[0x1C..0x20].copy_from_slice(&(code.len() as u32).to_le_bytes());
    let digest = sha256(code);
    c[0x20..0x40].copy_from_slice(&digest);

    slot[SLOT_CODE_OFF..SLOT_CODE_OFF + code.len()].copy_from_slice(code);
    slot[SLOT_RODATA_OFF..SLOT_RODATA_OFF + rodata.len()].copy_from_slice(rodata);

    let crc = slot_crc32(&slot)?;
    slot[SLOT_CRC_OFF..SLOT_CRC_OFF + 4].copy_from_slice(&crc.to_le_bytes());
    Ok(slot)
}

/// Sign a validated 32 KiB `OPA2` slot into a 32,896-byte `XOS1` signed release bundle.
pub fn sign_slot_bundle(seed: &[u8; 32], slot: &[u8]) -> Result<Vec<u8>, String> {
    let summary = validate_slot(slot)?;
    let pk = ed25519::public_key_from_seed(seed);
    let pk_hash = sha256(&pk);
    let key_id = u32::from_le_bytes([pk_hash[0], pk_hash[1], pk_hash[2], pk_hash[3]]);

    let mut msg = Vec::with_capacity(13 + 32 + slot.len());
    msg.extend_from_slice(b"XOS1-RELEASE\0");
    msg.extend_from_slice(&summary.slot_sha256);
    msg.extend_from_slice(slot);
    let sig = ed25519::sign(seed, &msg);

    let mut bundle = vec![0u8; SIGNED_HDR_SIZE + SLOT_SIZE];
    bundle[0x00..0x04].copy_from_slice(&SIGNED_MAGIC.to_le_bytes());
    bundle[0x04..0x08].copy_from_slice(&1u32.to_le_bytes());
    bundle[0x08..0x0C].copy_from_slice(&(SLOT_SIZE as u32).to_le_bytes());
    bundle[0x0C..0x10].copy_from_slice(&key_id.to_le_bytes());
    bundle[0x10..0x30].copy_from_slice(&pk);
    bundle[0x30..0x70].copy_from_slice(&sig);
    bundle[SIGNED_HDR_SIZE..].copy_from_slice(slot);
    Ok(bundle)
}

/// Verify an `XOS1` signed release bundle against an expected trusted Ed25519 public key.
pub fn verify_signed_bundle(
    bundle: &[u8],
    trusted_pk: Option<&[u8; 32]>,
) -> Result<(SlotSummary, [u8; 32]), String> {
    if bundle.len() != SIGNED_HDR_SIZE + SLOT_SIZE {
        return Err(format!("invalid XOS1 bundle length {}", bundle.len()));
    }
    if rd_u32(bundle, 0x00) != SIGNED_MAGIC {
        return Err("bad bundle magic (expected XOS1)".to_string());
    }
    if rd_u32(bundle, 0x04) != 1 || rd_u32(bundle, 0x08) != SLOT_SIZE as u32 {
        return Err("unsupported XOS1 version or slot_len".to_string());
    }
    if bundle[0x70..0x80].iter().any(|&b| b != 0) {
        return Err("non-zero reserved XOS1 header bytes".to_string());
    }

    let mut pk = [0u8; 32];
    pk.copy_from_slice(&bundle[0x10..0x30]);
    if let Some(expected) = trusted_pk {
        if &pk != expected {
            return Err("bundle signer public key does not match trusted key".to_string());
        }
    }
    let mut sig = [0u8; 64];
    sig.copy_from_slice(&bundle[0x30..0x70]);

    let slot = &bundle[SIGNED_HDR_SIZE..];
    let summary = validate_slot(slot)?;

    let mut msg = Vec::with_capacity(13 + 32 + slot.len());
    msg.extend_from_slice(b"XOS1-RELEASE\0");
    msg.extend_from_slice(&summary.slot_sha256);
    msg.extend_from_slice(slot);
    ed25519::verify(&pk, &msg, &sig)?;

    Ok((summary, pk))
}

/// Build a valid 32 KiB `OPA2` demo slot (`mark:<hex>`, `timeout`, or `trap`) for Hart 6 HIL.
pub fn build_demo_slot(kind: &str, program_id: u32, generation: u32) -> Result<Vec<u8>, String> {
    if let Some(hex_str) = kind.strip_prefix("mark:") {
        let mark_val = u16::from_str_radix(hex_str.trim_start_matches("0x"), 16)
            .map_err(|_| format!("invalid mark hex '{hex_str}'"))?;
        let target: u32 = 0x3000_0000 | (mark_val as u32);
        // RV32I `lui a0, hi; addi a0, a0, lo; ret`
        // Because ADDI sign-extends 12-bit imm, add 0x1000 to hi if bit 11 is set.
        let lo_u12 = target & 0xFFF;
        let (hi20, lo_imm12) = if (lo_u12 & 0x800) != 0 {
            ((((target >> 12) + 1) & 0xF_FFFF), ((lo_u12 as i32) - 0x1000) as u32 & 0xFFF)
        } else {
            ((target >> 12) & 0xF_FFFF, lo_u12)
        };
        let lui_a0 = (hi20 << 12) | (10 << 7) | 0x37;
        let addi_a0 = (lo_imm12 << 20) | (10 << 15) | (10 << 7) | 0x13;
        let ret_insn = 0x0000_8067u32;
        let mut code = Vec::with_capacity(12);
        code.extend_from_slice(&lui_a0.to_le_bytes());
        code.extend_from_slice(&addi_a0.to_le_bytes());
        code.extend_from_slice(&ret_insn.to_le_bytes());
        return build_minimal_slot(program_id, generation, &code, &[]);
    }

    match kind {
        "timeout" => {
            // `j .` (infinite loop) + `ret`, max_cycles = 4000 so Timer 1 watchdog fires.
            let mut code = Vec::with_capacity(8);
            code.extend_from_slice(&0x0000_006Fu32.to_le_bytes());
            code.extend_from_slice(&0x0000_8067u32.to_le_bytes());
            let mut slot = build_minimal_slot(program_id, generation, &code, &[])?;
            let max_cyc: u32 = 4000;
            slot[0x2C..0x30].copy_from_slice(&max_cyc.to_le_bytes());
            slot[SLOT_CERT_OFF + 0x18..SLOT_CERT_OFF + 0x1C]
                .copy_from_slice(&max_cyc.to_le_bytes());
            let crc = slot_crc32(&slot)?;
            slot[SLOT_CRC_OFF..SLOT_CRC_OFF + 4].copy_from_slice(&crc.to_le_bytes());
            Ok(slot)
        }
        "trap" => {
            // Illegal instruction `0x0000_0000` + `ret` -> synchronous exception isolation.
            let mut code = Vec::with_capacity(8);
            code.extend_from_slice(&0x0000_0000u32.to_le_bytes());
            code.extend_from_slice(&0x0000_8067u32.to_le_bytes());
            build_minimal_slot(program_id, generation, &code, &[])
        }
        other => Err(format!(
            "unknown demo kind '{other}' (expected mark:<hex>, timeout, or trap)"
        )),
    }
}

fn read_key32(path: &Path) -> Result<[u8; 32], String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let bytes = from_hex(&raw)?;
    bytes
        .try_into()
        .map_err(|_| format!("{} must contain 32-byte hex key", path.display()))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("help") {
        "verify-slot" => {
            let path = args.get(1).ok_or("usage: xoc verify-slot <slot.bin>")?;
            let data = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
            let info = validate_slot(&data)?;
            println!(
                "OPA2 OK: prog_id={} gen={} code={}B crc32=0x{:08x} sha256={}",
                info.program_id,
                info.generation,
                info.code_size,
                info.crc32,
                to_hex(&info.code_sha256)
            );
            Ok(())
        }
        "sign" => {
            let seed_path = args
                .get(1)
                .ok_or("usage: xoc sign <seed.hex> <slot.bin> <out.xos1>")?;
            let slot_path = args
                .get(2)
                .ok_or("usage: xoc sign <seed.hex> <slot.bin> <out.xos1>")?;
            let out_path = args
                .get(3)
                .ok_or("usage: xoc sign <seed.hex> <slot.bin> <out.xos1>")?;
            let seed = read_key32(Path::new(seed_path))?;
            let slot = fs::read(slot_path).map_err(|e| format!("read {slot_path}: {e}"))?;
            let bundle = sign_slot_bundle(&seed, &slot)?;
            fs::write(out_path, &bundle).map_err(|e| format!("write {out_path}: {e}"))?;
            let pk = ed25519::public_key_from_seed(&seed);
            println!(
                "XOS1 signed: out={out_path} ({}B) pubkey={}",
                bundle.len(),
                to_hex(&pk)
            );
            Ok(())
        }
        "verify" => {
            let bundle_path = args
                .get(1)
                .ok_or("usage: xoc verify <bundle.xos1> <pubkey.hex | --allow-untrusted>")?;
            let key_arg = args
                .get(2)
                .ok_or("verify requires <pubkey.hex> or explicit --allow-untrusted")?;
            let trusted = if key_arg == "--allow-untrusted" {
                None
            } else {
                Some(read_key32(Path::new(key_arg))?)
            };
            let bundle = fs::read(bundle_path).map_err(|e| format!("read {bundle_path}: {e}"))?;
            let (info, pk) = verify_signed_bundle(&bundle, trusted.as_ref())?;
            println!(
                "XOS1 VERIFIED: prog_id={} gen={} code={}B signer={}",
                info.program_id,
                info.generation,
                info.code_size,
                to_hex(&pk)
            );
            Ok(())
        }
        "build-demo" => {
            let out_path = args.get(1).ok_or(
                "usage: xoc build-demo <out.bin> [mark:<hex>|timeout|trap] [program_id] [generation]",
            )?;
            let kind = args.get(2).map(|s| s.as_str()).unwrap_or("mark:1710");
            let prog_id: u32 = args
                .get(3)
                .map(|s| s.parse::<u32>())
                .transpose()
                .map_err(|_| "invalid program_id")?
                .unwrap_or(1);
            let gen: u32 = args
                .get(4)
                .map(|s| s.parse::<u32>())
                .transpose()
                .map_err(|_| "invalid generation")?
                .unwrap_or(1);
            let slot = build_demo_slot(kind, prog_id, gen)?;
            let summary = validate_slot(&slot)?;
            fs::write(out_path, &slot).map_err(|e| format!("write {out_path}: {e}"))?;
            println!(
                "OPA2 demo built: out={out_path} kind={kind} prog_id={} gen={} code={}B crc32=0x{:08x}",
                summary.program_id, summary.generation, summary.code_size, summary.crc32
            );
            Ok(())
        }
        "keygen" => {
            let seed_path = args.get(1).ok_or("usage: xoc keygen <seed.hex>")?;
            let seed = read_key32(Path::new(seed_path))?;
            let pk = ed25519::public_key_from_seed(&seed);
            println!("{}", to_hex(&pk));
            Ok(())
        }
        _ => {
            println!(
                "Usage:\n  xoc verify-slot <slot.bin>\n  xoc build-demo <out.bin> [mark:<hex>|timeout|trap] [program_id] [generation]\n  xoc sign <seed.hex> <slot.bin> <out.xos1>\n  xoc verify <bundle.xos1> <pubkey.hex | --allow-untrusted>\n  xoc keygen <seed.hex>"
            );
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xoc error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xoc_build_sign_verify_and_tamper_detection() {
        // Minimal RV32I `ret` (0x00008067)
        let code = 0x0000_8067u32.to_le_bytes();
        let slot = build_minimal_slot(7, 3, &code, &[]).unwrap();
        let summary = validate_slot(&slot).unwrap();
        assert_eq!(summary.program_id, 7);
        assert_eq!(summary.generation, 3);

        let seed = [0x11u8; 32];
        let pk = ed25519::public_key_from_seed(&seed);
        let mut bundle = sign_slot_bundle(&seed, &slot).unwrap();
        assert_eq!(bundle.len(), SIGNED_HDR_SIZE + SLOT_SIZE);
        let (v_sum, v_pk) = verify_signed_bundle(&bundle, Some(&pk)).unwrap();
        assert_eq!(v_sum, summary);
        assert_eq!(v_pk, pk);

        // Tamper one bit in code payload -> must fail
        bundle[SIGNED_HDR_SIZE + SLOT_CODE_OFF] ^= 0x01;
        assert!(verify_signed_bundle(&bundle, Some(&pk)).is_err());
    }

    #[test]
    fn xoc_rejects_out_of_range_cycles_and_stack() {
        let code = 0x0000_8067u32.to_le_bytes();
        let mut slot = build_minimal_slot(1, 1, &code, &[]).unwrap();
        // Set max_cycles = 0 in both header and cert, recompute CRC
        slot[0x2C..0x30].copy_from_slice(&0u32.to_le_bytes());
        slot[SLOT_CERT_OFF + 0x18..SLOT_CERT_OFF + 0x1C].copy_from_slice(&0u32.to_le_bytes());
        let crc = slot_crc32(&slot).unwrap();
        slot[SLOT_CRC_OFF..SLOT_CRC_OFF + 4].copy_from_slice(&crc.to_le_bytes());
        assert!(validate_slot(&slot).is_err());

        // Set max_stack > 512
        let mut slot2 = build_minimal_slot(1, 1, &code, &[]).unwrap();
        slot2[0x30..0x34].copy_from_slice(&1024u32.to_le_bytes());
        slot2[SLOT_CERT_OFF + 0x14..SLOT_CERT_OFF + 0x18].copy_from_slice(&1024u32.to_le_bytes());
        let crc2 = slot_crc32(&slot2).unwrap();
        slot2[SLOT_CRC_OFF..SLOT_CRC_OFF + 4].copy_from_slice(&crc2.to_le_bytes());
        assert!(validate_slot(&slot2).is_err());
    }

    #[test]
    fn xoc_build_demo_variants_validate_and_sign() {
        let seed = [0x22u8; 32];
        let pk = ed25519::public_key_from_seed(&seed);
        for (kind, pid, gen) in [("mark:1710", 1, 1), ("timeout", 2, 2), ("trap", 3, 3)] {
            let slot = build_demo_slot(kind, pid, gen).unwrap();
            let sum = validate_slot(&slot).unwrap();
            assert_eq!(sum.program_id, pid);
            assert_eq!(sum.generation, gen);
            let bundle = sign_slot_bundle(&seed, &slot).unwrap();
            let (vsum, vpk) = verify_signed_bundle(&bundle, Some(&pk)).unwrap();
            assert_eq!(vsum, sum);
            assert_eq!(vpk, pk);
        }
    }
}
