#![forbid(unsafe_code)]
//! `xr-cert` — Parses XR1710G benchmark, soak, telemetry, and cgroup2 logs,
//! automatically evaluates Blueprint §6 Gates G9, G10, and G12, and issues
//! a signed structured Zero-CPU Certificate JSON.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::process::ExitCode;

use xr_crypto::ed25519;
use xr_crypto::sha::sha256;
use xr_crypto::{from_hex, to_hex};

/// Blueprint §6 Gate thresholds.
pub const G9_MAX_H2_CYCLES: f64 = 1194.0;
pub const G9_MAX_S0_UTIL_PCT: f64 = 90.0;
pub const G9_MIN_LINE_RATE_GBPS: f64 = 9.0; // B0/B1 10G wire-rate floor (configurable)
pub const G9_MAX_SWIOTLB_DROP_PCT: f64 = 5.0; // post 12->16 MiB npu_dma upgrade

pub const G10_MAX_NPUD_CPU_S_PER_S: f64 = 0.001;
pub const G10_MAX_NPUD_RSS_MIB: f64 = 8.0;
pub const G10_MAX_U_CP: f64 = 0.008;
pub const G10_MIN_I_TASK_PCT: f64 = 99.8;

pub const G12_MIN_SOAK_HOURS: f64 = 72.0;

pub const CERT_SCHEMA: &str = "xr1710g.zero-cpu-cert.v1";

#[derive(Debug, Clone)]
pub struct GateMetrics {
    // G9
    pub h2_cycles_per_frame: f64,
    pub s0_util_pct: f64,
    pub b0_gbps: f64,
    pub b1_gbps: f64,
    pub swiotlb_drop_pct: f64,
    // G10
    pub runtime_ai_count: u64,
    pub cgroup2_slices_ok: bool,
    pub npud_cpu_s_per_s: f64,
    pub npud_rss_mib: f64,
    pub u_cp: f64,
    pub i_task_pct: f64,
    // G12
    pub soak_hours: f64,
    pub wdt_count: u64,
    pub pcie_aer_count: u64,
    pub sram_leak_bytes: u64,
    pub phase3_gates_pass: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateVerdict {
    pub g9_pass: bool,
    pub g10_pass: bool,
    pub g12_pass: bool,
    pub all_pass: bool,
    pub failures: Vec<String>,
}

pub fn parse_kv_log(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for tok in trimmed.split_whitespace() {
            if let Some((k, v)) = tok.split_once('=') {
                map.insert(k.trim().to_string(), v.trim().trim_matches(',').to_string());
            }
        }
    }
    map
}

fn parse_finite_nonneg_f64(raw: &str, k: &str) -> Result<f64, String> {
    let v = raw
        .parse::<f64>()
        .map_err(|_| format!("invalid float for '{k}': '{raw}'"))?;
    if !v.is_finite() || v < 0.0 {
        return Err(format!("non-finite or negative float for '{k}': '{raw}'"));
    }
    Ok(v)
}

fn req_f64(m: &BTreeMap<String, String>, k: &str) -> Result<f64, String> {
    let raw = m
        .get(k)
        .ok_or_else(|| format!("missing required metric '{k}'"))?;
    parse_finite_nonneg_f64(raw, k)
}

fn req_u64(m: &BTreeMap<String, String>, k: &str) -> Result<u64, String> {
    m.get(k)
        .ok_or_else(|| format!("missing required metric '{k}'"))?
        .parse::<u64>()
        .map_err(|_| format!("invalid uint for '{k}'"))
}

fn req_bool(m: &BTreeMap<String, String>, k: &str) -> Result<bool, String> {
    match m
        .get(k)
        .ok_or_else(|| format!("missing required metric '{k}'"))?
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "pass" | "yes" | "ok" => Ok(true),
        "0" | "false" | "fail" | "no" => Ok(false),
        other => Err(format!("invalid bool '{other}' for '{k}'")),
    }
}

/// Parse metrics from combined soak/bench/telemetry/`xr-cgroup2 metrics` logs.
/// Automatically maps `xr-cgroup2 metrics` keys (`cpu_s_per_s`, `rss_kib` -> MiB).
pub fn metrics_from_map(m: &BTreeMap<String, String>) -> Result<GateMetrics, String> {
    let npud_cpu_s_per_s = if let Some(raw) = m.get("npud_cpu_s_per_s") {
        parse_finite_nonneg_f64(raw, "npud_cpu_s_per_s")?
    } else if let Some(raw) = m.get("cpu_s_per_s") {
        parse_finite_nonneg_f64(raw, "cpu_s_per_s")?
    } else {
        return Err("missing required metric 'npud_cpu_s_per_s' (or 'cpu_s_per_s')".to_string());
    };

    let npud_rss_mib = if let Some(raw) = m.get("npud_rss_mib") {
        parse_finite_nonneg_f64(raw, "npud_rss_mib")?
    } else if let Some(raw) = m.get("rss_kib") {
        parse_finite_nonneg_f64(raw, "rss_kib")? / 1024.0
    } else {
        return Err("missing required metric 'npud_rss_mib' (or 'rss_kib')".to_string());
    };

    let swiotlb_drop_pct = match m.get("swiotlb_drop_pct") {
        Some(raw) => parse_finite_nonneg_f64(raw, "swiotlb_drop_pct")?,
        None => 0.0,
    };

    Ok(GateMetrics {
        h2_cycles_per_frame: req_f64(m, "h2_cycles_per_frame")?,
        s0_util_pct: req_f64(m, "s0_util_pct")?,
        b0_gbps: req_f64(m, "b0_gbps")?,
        b1_gbps: req_f64(m, "b1_gbps")?,
        swiotlb_drop_pct,
        runtime_ai_count: req_u64(m, "runtime_ai_count")?,
        cgroup2_slices_ok: req_bool(m, "cgroup2_slices_ok")?,
        npud_cpu_s_per_s,
        npud_rss_mib,
        u_cp: req_f64(m, "u_cp")?,
        i_task_pct: req_f64(m, "i_task_pct")?,
        soak_hours: req_f64(m, "soak_hours")?,
        wdt_count: req_u64(m, "wdt_count")?,
        pcie_aer_count: req_u64(m, "pcie_aer_count")?,
        sram_leak_bytes: req_u64(m, "sram_leak_bytes")?,
        phase3_gates_pass: req_bool(m, "phase3_gates_pass")?,
    })
}

pub fn evaluate_gates(m: &GateMetrics) -> GateVerdict {
    let mut failures = Vec::new();

    // Defensive NaN/Inf check even if caller constructed GateMetrics directly
    let floats = [
        ("h2_cycles_per_frame", m.h2_cycles_per_frame),
        ("s0_util_pct", m.s0_util_pct),
        ("b0_gbps", m.b0_gbps),
        ("b1_gbps", m.b1_gbps),
        ("swiotlb_drop_pct", m.swiotlb_drop_pct),
        ("npud_cpu_s_per_s", m.npud_cpu_s_per_s),
        ("npud_rss_mib", m.npud_rss_mib),
        ("u_cp", m.u_cp),
        ("i_task_pct", m.i_task_pct),
        ("soak_hours", m.soak_hours),
    ];
    for (name, v) in floats {
        if !v.is_finite() || v < 0.0 {
            failures.push(format!("INVALID: non-finite/negative metric '{name}'"));
            return GateVerdict {
                g9_pass: false,
                g10_pass: false,
                g12_pass: false,
                all_pass: false,
                failures,
            };
        }
    }

    // G9
    let mut g9 = true;
    if m.h2_cycles_per_frame > G9_MAX_H2_CYCLES {
        g9 = false;
        failures.push(format!(
            "G9: h2_cycles_per_frame {:.1} > {G9_MAX_H2_CYCLES}",
            m.h2_cycles_per_frame
        ));
    }
    if m.s0_util_pct > G9_MAX_S0_UTIL_PCT {
        g9 = false;
        failures.push(format!(
            "G9: s0_util_pct {:.2}% > {G9_MAX_S0_UTIL_PCT}%",
            m.s0_util_pct
        ));
    }
    if m.b0_gbps < G9_MIN_LINE_RATE_GBPS || m.b1_gbps < G9_MIN_LINE_RATE_GBPS {
        g9 = false;
        failures.push(format!(
            "G9: 10G line rate below threshold (b0={:.2} b1={:.2} Gbps)",
            m.b0_gbps, m.b1_gbps
        ));
    }
    if m.swiotlb_drop_pct > G9_MAX_SWIOTLB_DROP_PCT {
        g9 = false;
        failures.push(format!(
            "G9: swiotlb_drop_pct {:.2}% > {G9_MAX_SWIOTLB_DROP_PCT}%",
            m.swiotlb_drop_pct
        ));
    }

    // G10
    let mut g10 = true;
    if m.runtime_ai_count != 0 {
        g10 = false;
        failures.push(format!("G10: runtime_ai_count {} != 0", m.runtime_ai_count));
    }
    if !m.cgroup2_slices_ok {
        g10 = false;
        failures.push("G10: cgroup2 ctl.slice/obs.slice not verified".to_string());
    }
    if m.npud_cpu_s_per_s >= G10_MAX_NPUD_CPU_S_PER_S {
        g10 = false;
        failures.push(format!(
            "G10: npud_cpu_s_per_s {:.6} >= {G10_MAX_NPUD_CPU_S_PER_S}",
            m.npud_cpu_s_per_s
        ));
    }
    if m.npud_rss_mib >= G10_MAX_NPUD_RSS_MIB {
        g10 = false;
        failures.push(format!(
            "G10: npud_rss_mib {:.2} >= {G10_MAX_NPUD_RSS_MIB}",
            m.npud_rss_mib
        ));
    }
    if m.u_cp > G10_MAX_U_CP {
        g10 = false;
        failures.push(format!("G10: u_cp {:.6} > {G10_MAX_U_CP}", m.u_cp));
    }
    if m.i_task_pct < G10_MIN_I_TASK_PCT {
        g10 = false;
        failures.push(format!(
            "G10: i_task_pct {:.3}% < {G10_MIN_I_TASK_PCT}%",
            m.i_task_pct
        ));
    }

    // G12
    let mut g12 = true;
    if m.soak_hours < G12_MIN_SOAK_HOURS {
        g12 = false;
        failures.push(format!(
            "G12: soak_hours {:.1} < {G12_MIN_SOAK_HOURS}",
            m.soak_hours
        ));
    }
    if m.wdt_count != 0 {
        g12 = false;
        failures.push(format!("G12: wdt_count {} != 0", m.wdt_count));
    }
    if m.pcie_aer_count != 0 {
        g12 = false;
        failures.push(format!("G12: pcie_aer_count {} != 0", m.pcie_aer_count));
    }
    if m.sram_leak_bytes != 0 {
        g12 = false;
        failures.push(format!("G12: sram_leak_bytes {} != 0", m.sram_leak_bytes));
    }
    if !m.phase3_gates_pass {
        g12 = false;
        failures.push("G12: test_phase3_whitepaper_gates.py failed".to_string());
    }

    GateVerdict {
        g9_pass: g9,
        g10_pass: g10,
        g12_pass: g12,
        all_pass: g9 && g10 && g12,
        failures,
    }
}

pub fn issue_certificate_json(
    board: &str,
    metrics: &GateMetrics,
    verdict: &GateVerdict,
    signing_seed: Option<&[u8; 32]>,
) -> String {
    let failures_json: Vec<String> = verdict
        .failures
        .iter()
        .map(|f| format!("\"{}\"", f.replace('"', "'")))
        .collect();

    // Schema, gates, metrics, and failures are ALL inside canonical_payload so they are signed.
    let canonical_payload = format!(
        "{{\"schema\":\"{CERT_SCHEMA}\",\"board\":\"{}\",\"gates\":{{\"G9\":{},\"G10\":{},\"G12\":{},\"all_pass\":{}}},\"failures\":[{}],\"metrics\":{{\"h2_cycles_per_frame\":{:.2},\"s0_util_pct\":{:.2},\"b0_gbps\":{:.2},\"b1_gbps\":{:.2},\"swiotlb_drop_pct\":{:.2},\"runtime_ai_count\":{},\"cgroup2_slices_ok\":{},\"npud_cpu_s_per_s\":{:.6},\"npud_rss_mib\":{:.2},\"u_cp\":{:.6},\"i_task_pct\":{:.3},\"soak_hours\":{:.1},\"wdt_count\":{},\"pcie_aer_count\":{},\"sram_leak_bytes\":{},\"phase3_gates_pass\":{}}}}}",
        board,
        verdict.g9_pass,
        verdict.g10_pass,
        verdict.g12_pass,
        verdict.all_pass,
        failures_json.join(","),
        metrics.h2_cycles_per_frame,
        metrics.s0_util_pct,
        metrics.b0_gbps,
        metrics.b1_gbps,
        metrics.swiotlb_drop_pct,
        metrics.runtime_ai_count,
        metrics.cgroup2_slices_ok,
        metrics.npud_cpu_s_per_s,
        metrics.npud_rss_mib,
        metrics.u_cp,
        metrics.i_task_pct,
        metrics.soak_hours,
        metrics.wdt_count,
        metrics.pcie_aer_count,
        metrics.sram_leak_bytes,
        metrics.phase3_gates_pass
    );

    let digest = sha256(canonical_payload.as_bytes());
    let digest_hex = to_hex(&digest);

    let (pk_hex, sig_hex, signed_flag) = match signing_seed {
        Some(seed) => {
            let pk = ed25519::public_key_from_seed(seed);
            let sig = ed25519::sign(seed, canonical_payload.as_bytes());
            (to_hex(&pk), to_hex(&sig), true)
        }
        None => (String::new(), String::new(), false),
    };

    format!(
        "{{\n  \"schema\": \"{CERT_SCHEMA}\",\n  \"signed\": {signed_flag},\n  \"payload\": {canonical_payload},\n  \"sha256\": \"{digest_hex}\",\n  \"ed25519_pk\": \"{pk_hex}\",\n  \"ed25519_sig\": \"{sig_hex}\"\n}}\n"
    )
}

/// Verify digest, schema, and Ed25519 signature of an issued Zero-CPU Certificate JSON.
/// By default (`allow_unsigned = false`), unsigned certificates are REJECTED.
pub fn verify_certificate_json(
    cert_json: &str,
    trusted_pk: Option<&[u8; 32]>,
    allow_unsigned: bool,
) -> Result<(), String> {
    let schema = extract_json_string(cert_json, "\"schema\": \"")?;
    if schema != CERT_SCHEMA {
        return Err(format!("unsupported certificate schema '{schema}'"));
    }
    let payload = extract_json_object(cert_json, "\"payload\": ")?;
    let sha_field = extract_json_string(cert_json, "\"sha256\": \"")?;
    let computed = to_hex(&sha256(payload.as_bytes()));
    if sha_field != computed {
        return Err(format!(
            "certificate SHA-256 mismatch: {sha_field} != {computed}"
        ));
    }
    let pk_hex = extract_json_string(cert_json, "\"ed25519_pk\": \"")?;
    let sig_hex = extract_json_string(cert_json, "\"ed25519_sig\": \"")?;
    if pk_hex.is_empty() || sig_hex.is_empty() {
        if allow_unsigned && trusted_pk.is_none() {
            return Ok(());
        }
        return Err("certificate is unsigned (missing ed25519_pk/ed25519_sig)".to_string());
    }
    let pk: [u8; 32] = from_hex(&pk_hex)?
        .try_into()
        .map_err(|_| "invalid ed25519_pk length")?;
    if let Some(expected) = trusted_pk {
        if &pk != expected {
            return Err("certificate signer key does not match --trusted-key".to_string());
        }
    }
    let sig: [u8; 64] = from_hex(&sig_hex)?
        .try_into()
        .map_err(|_| "invalid ed25519_sig length")?;
    ed25519::verify(&pk, payload.as_bytes(), &sig)?;
    Ok(())
}

fn extract_json_string(src: &str, marker: &str) -> Result<String, String> {
    let start = src
        .find(marker)
        .ok_or_else(|| format!("missing field {marker}"))?
        + marker.len();
    let rest = &src[start..];
    let end = rest
        .find('"')
        .ok_or_else(|| format!("unterminated field {marker}"))?;
    Ok(rest[..end].to_string())
}

fn extract_json_object(src: &str, marker: &str) -> Result<String, String> {
    let start = src
        .find(marker)
        .ok_or_else(|| format!("missing object {marker}"))?
        + marker.len();
    let rest = &src[start..];
    let mut depth = 0i32;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Ok(rest[..=idx].to_string());
                }
            }
            _ => {}
        }
    }
    Err(format!("unbalanced JSON object for {marker}"))
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()).unwrap_or("help") {
        "issue" => {
            let log_path = args
                .get(1)
                .ok_or("usage: xr-cert issue <metrics.log> [out.json] [seed.hex]")?;
            let raw = fs::read_to_string(log_path).map_err(|e| format!("read {log_path}: {e}"))?;
            let kv = parse_kv_log(&raw);
            let metrics = metrics_from_map(&kv)?;
            let verdict = evaluate_gates(&metrics);
            let seed: Option<[u8; 32]> = if let Some(sp) = args.get(3) {
                let sraw = fs::read_to_string(sp).map_err(|e| format!("read {sp}: {e}"))?;
                let bytes: [u8; 32] = from_hex(&sraw)?
                    .try_into()
                    .map_err(|_| "seed must be 32 bytes hex")?;
                Some(bytes)
            } else {
                None
            };
            let json = issue_certificate_json("gemtek,xr1710g-ubi", &metrics, &verdict, seed.as_ref());
            if let Some(out) = args.get(2) {
                fs::write(out, &json).map_err(|e| format!("write {out}: {e}"))?;
                println!(
                    "wrote Zero-CPU Certificate to {out} (all_pass={})",
                    verdict.all_pass
                );
            } else {
                print!("{json}");
            }
            if !verdict.all_pass {
                return Err(format!("gate check failed: {}", verdict.failures.join("; ")));
            }
            Ok(())
        }
        "verify" => {
            let path = args
                .get(1)
                .ok_or("usage: xr-cert verify <cert.json> [--trusted-key pk.hex] [--allow-unsigned]")?;
            let mut trusted: Option<[u8; 32]> = None;
            let mut allow_unsigned = false;
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--trusted-key" => {
                        i += 1;
                        let kp = args.get(i).ok_or("--trusted-key requires path")?;
                        let kraw = fs::read_to_string(kp).map_err(|e| format!("read {kp}: {e}"))?;
                        let pk: [u8; 32] = from_hex(&kraw)?
                            .try_into()
                            .map_err(|_| "trusted key must be 32 bytes hex")?;
                        trusted = Some(pk);
                    }
                    "--allow-unsigned" => allow_unsigned = true,
                    other => return Err(format!("unknown verify option: {other}")),
                }
                i += 1;
            }
            let raw = fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
            verify_certificate_json(&raw, trusted.as_ref(), allow_unsigned)?;
            println!("Zero-CPU Certificate VERIFIED");
            Ok(())
        }
        _ => {
            println!(
                "Usage:\n  xr-cert issue <metrics.log> [out.json] [seed.hex]\n  xr-cert verify <cert.json> [--trusted-key pk.hex] [--allow-unsigned]"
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
            eprintln!("xr-cert error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PASS_LOG: &str = r#"
# XR1710G 72h Soak + Bench + xr-cgroup2 metrics
h2_cycles_per_frame=980.5
s0_util_pct=78.4
b0_gbps=9.42
b1_gbps=9.38
swiotlb_drop_pct=0.8
runtime_ai_count=0
cgroup2_slices_ok=true
cpu_s_per_s=0.000420
rss_kib=3276
u_cp=0.0031
i_task_pct=99.94
soak_hours=72.5
wdt_count=0
pcie_aer_count=0
sram_leak_bytes=0
phase3_gates_pass=true
"#;

    #[test]
    fn cert_pass_issue_and_verify_with_cgroup2_mapping() {
        let kv = parse_kv_log(SAMPLE_PASS_LOG);
        let m = metrics_from_map(&kv).unwrap();
        assert!((m.npud_rss_mib - 3.19921875).abs() < 0.01);
        assert!((m.npud_cpu_s_per_s - 0.000420).abs() < 1e-9);
        let v = evaluate_gates(&m);
        assert!(v.all_pass, "expected pass, got {:?}", v.failures);

        let seed = [0x42u8; 32];
        let pk = ed25519::public_key_from_seed(&seed);
        let json = issue_certificate_json("gemtek,xr1710g-ubi", &m, &v, Some(&seed));
        assert!(verify_certificate_json(&json, Some(&pk), false).is_ok());

        // Tamper detection
        let tampered = json.replace("99.940", "99.999");
        assert!(verify_certificate_json(&tampered, Some(&pk), false).is_err());

        // Unsigned cert MUST fail default verification
        let unsigned = issue_certificate_json("gemtek,xr1710g-ubi", &m, &v, None);
        assert!(verify_certificate_json(&unsigned, None, false).is_err());
        assert!(verify_certificate_json(&unsigned, None, true).is_ok());
    }

    #[test]
    fn cert_rejects_nan_and_inf() {
        let nan_log = SAMPLE_PASS_LOG.replace("980.5", "NaN");
        assert!(metrics_from_map(&parse_kv_log(&nan_log)).is_err());

        let inf_log = SAMPLE_PASS_LOG.replace("72.5", "inf");
        assert!(metrics_from_map(&parse_kv_log(&inf_log)).is_err());

        let neg_log = SAMPLE_PASS_LOG.replace("0.0031", "-0.001");
        assert!(metrics_from_map(&parse_kv_log(&neg_log)).is_err());
    }

    #[test]
    fn cert_detects_gate_violations() {
        let mut kv = parse_kv_log(SAMPLE_PASS_LOG);
        kv.insert("h2_cycles_per_frame".into(), "1250".into());
        kv.insert("rss_kib".into(), "12288".into()); // 12 MiB >= 8 MiB
        kv.insert("wdt_count".into(), "1".into());
        let m = metrics_from_map(&kv).unwrap();
        let v = evaluate_gates(&m);
        assert!(!v.g9_pass);
        assert!(!v.g10_pass);
        assert!(!v.g12_pass);
        assert!(!v.all_pass);
        assert!(v.failures.len() >= 3);
    }
}
