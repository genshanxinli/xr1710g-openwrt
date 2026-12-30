//! `xr-box soe-ipsec` — pure-Rust control plane for Airoha EN7581 zero-trust VPN edge.
//!
//! Covers:
//! - `CANON-033`: SOE 32-SA parameterization (`replay-window`, MTU overhead check, non-ESN guard,
//!   32-SA capacity check) and `precheck`/`install`/`rollback`/`status`.
//! - `CANON-030`: No-ARMv8-CE hybrid VPN auto-tiering (`tier-check`, ChaCha20-Poly1305 NEON
//!   primary for WG/TLS/OpenVPN, SOE `0x1fbfa000` offload for eligible IPv4 ESP).
//! - `SUPER-03`: Zero-trust read-only health audit (`audit [--json]`) checking `HL-01` no-CE,
//!   `soe_sa_status` (`IDEA-SEC-02` `exp_hidden_probe=0`), and `airoha-trng` `BIT(2)` health.
//!
//! Never writes router Flash (runtime state kept in RAM `/var/run/npu-moonshot/soe-ipsec.state`).

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common::{ipv4_to_u32, parse_u32, read_hex_key_file, sysroot_path, valid_ifname};

pub const SOE_MAX_SA: u32 = 32;
pub const SOE_VALID_REPLAY_WINDOWS: [u32; 5] = [0, 64, 128, 192, 256];
pub const SOE_DEFAULT_REPLAY_WINDOW: u32 = 64;
pub const SOE_MIN_MTU: u32 = 1280;
pub const SOE_MAX_MTU: u32 = 9000;
pub const SOE_ESP_OVERHEAD_BYTES: u32 = 76;

const AUDIT_MAX_READ_BYTES: u64 = 64 * 1024;
const DEFAULT_SOE_STATUS_PATH: &str = "/sys/kernel/debug/fe/soe_sa_status";
const DEFAULT_TRNG_HEALTH_PATHS: [&str; 2] = [
    "/sys/bus/platform/devices/1faa1000.rng/health_status",
    "/sys/devices/platform/1faa1000.rng/health_status",
];
const DEFAULT_RNG_CURRENT_PATH: &str = "/sys/class/misc/hw_random/rng_current";
const DEFAULT_CPUINFO_PATH: &str = "/proc/cpuinfo";

/// ICV length (bits) passed to `ip xfrm state add` for rfc4106(gcm(aes)).
/// Fixed at 128 bits independently of the AES key length (128/192/256).
pub const PPE_IPSEC_ICV_BITS: &str = "128";

const DEFAULT_STATE_FILE: &str = "/var/run/npu-moonshot/soe-ipsec.state";
const LEGACY_STATE_FILE: &str = "/var/run/npu-moonshot-soe-ipsec.state";

#[derive(Debug, Clone)]
pub struct SoeConfig {
    pub dev: String,
    pub local_ip: String,
    pub remote_ip: String,
    pub spi_out: u32,
    pub spi_in: u32,
    pub key_hex: String,
    pub replay_window: u32,
    pub mtu: Option<u32>,
    pub esn: bool,
}

impl SoeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !valid_ifname(&self.dev) {
            return Err(format!("invalid WAN device: {}", self.dev));
        }
        let local = ipv4_to_u32(&self.local_ip)?;
        let remote = ipv4_to_u32(&self.remote_ip)?;
        if local == remote {
            return Err("local_ip and remote_ip must differ".to_string());
        }
        if self.spi_out == 0 || self.spi_in == 0 {
            return Err("SPI values must be non-zero".to_string());
        }
        if self.esn {
            return Err("SOE does not support ESN".to_string());
        }
        if !SOE_VALID_REPLAY_WINDOWS.contains(&self.replay_window) {
            return Err(format!(
                "invalid SOE replay window {}: allowed {:?}",
                self.replay_window, SOE_VALID_REPLAY_WINDOWS
            ));
        }
        if let Some(mtu) = self.mtu {
            if !(SOE_MIN_MTU..=SOE_MAX_MTU).contains(&mtu) {
                return Err(format!(
                    "invalid SOE tunnel MTU {}: must be in {}..={}",
                    mtu, SOE_MIN_MTU, SOE_MAX_MTU
                ));
            }
        }
        let hex = self
            .key_hex
            .strip_prefix("0x")
            .ok_or("key_hex must start with 0x")?;
        // AES-GCM-128/192/256 key + 4B salt: 20/28/36 bytes = 40/56/72 hex chars
        if (hex.len() != 40 && hex.len() != 56 && hex.len() != 72)
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(format!(
                "expected 20-byte (40 hex), 28-byte (56 hex) or 36-byte (72 hex) AES-GCM key+salt, got {} hex chars",
                hex.len()
            ));
        }
        Ok(())
    }
}

/// Pure capacity guard for the 32-slot EN7581 SOE SA table.
/// Returns remaining free SA slots after admitting `needed_sa`.
pub fn check_soe_sa_capacity(active_sa: u32, needed_sa: u32) -> Result<u32, String> {
    if active_sa > SOE_MAX_SA {
        return Err(format!(
            "active SA count {active_sa} exceeds hardware limit {SOE_MAX_SA}"
        ));
    }
    let total = active_sa
        .checked_add(needed_sa)
        .ok_or_else(|| "SA capacity arithmetic overflow".to_string())?;
    if total > SOE_MAX_SA {
        let remaining = SOE_MAX_SA - active_sa;
        return Err(format!(
            "SOE 32-SA capacity exceeded: active={active_sa}, needed={needed_sa}, max={SOE_MAX_SA}, remaining={remaining}"
        ));
    }
    Ok(SOE_MAX_SA - total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnProtocol {
    WireGuard,
    TlsTunnel,
    OpenVpn,
    IpsecEspV4,
    IpsecEspV6,
}

impl VpnProtocol {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wireguard" | "wg" => Ok(Self::WireGuard),
            "tls" | "tlstunnel" | "tls-tunnel" => Ok(Self::TlsTunnel),
            "openvpn" | "ovpn" => Ok(Self::OpenVpn),
            "ipsec-v4" | "ipsec-esp-v4" | "esp-v4" | "esp4" => Ok(Self::IpsecEspV4),
            "ipsec-v6" | "ipsec-esp-v6" | "esp-v6" | "esp6" => Ok(Self::IpsecEspV6),
            other => Err(format!(
                "unknown VPN protocol '{other}': expected wireguard|tls|openvpn|ipsec-v4|ipsec-v6"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WireGuard => "wireguard",
            Self::TlsTunnel => "tls-tunnel",
            Self::OpenVpn => "openvpn",
            Self::IpsecEspV4 => "ipsec-esp-v4",
            Self::IpsecEspV6 => "ipsec-esp-v6",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnCipher {
    ChaCha20Poly1305,
    AesGcm,
    AesCbc,
    Other,
}

impl VpnCipher {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chacha20" | "chacha20-poly1305" => Ok(Self::ChaCha20Poly1305),
            "aes-gcm" | "rfc4106" | "gcm(aes)" => Ok(Self::AesGcm),
            "aes-cbc" | "cbc(aes)" => Ok(Self::AesCbc),
            "other" => Ok(Self::Other),
            other => Err(format!(
                "unknown VPN cipher '{other}': expected chacha20|aes-gcm|aes-cbc|other"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ChaCha20Poly1305 => "chacha20-poly1305",
            Self::AesGcm => "aes-gcm",
            Self::AesCbc => "aes-cbc",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VpnFlowSpec {
    pub protocol: VpnProtocol,
    pub cipher: VpnCipher,
    pub esn: bool,
    pub replay_window: u32,
    pub active_sa: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum VpnTier {
    TierA_Cpu3NeonChaCha20,
    TierB_SoeHwOffload,
    TierC_SwChaCha20Fallback,
}

impl VpnTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TierA_Cpu3NeonChaCha20 => "TierA_Cpu3NeonChaCha20",
            Self::TierB_SoeHwOffload => "TierB_SoeHwOffload",
            Self::TierC_SwChaCha20Fallback => "TierC_SwChaCha20Fallback",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpnTierDecision {
    pub tier: VpnTier,
    pub engine: &'static str,
    pub cipher_policy: &'static str,
    pub reason: String,
}

/// Pure, deterministic `CANON-030` hybrid VPN auto-tiering policy for EN7581 (no ARMv8 CE).
pub fn select_vpn_tier(req: &VpnFlowSpec) -> VpnTierDecision {
    match req.protocol {
        VpnProtocol::WireGuard | VpnProtocol::TlsTunnel | VpnProtocol::OpenVpn => VpnTierDecision {
            tier: VpnTier::TierA_Cpu3NeonChaCha20,
            engine: "cpu3-neon",
            cipher_policy: "chacha20-poly1305-neon",
            reason: format!(
                "{} uses CPU3 NEON ChaCha20-Poly1305 primary policy under HL-01 (no ARMv8 CE; never force-offload to SOE)",
                req.protocol.as_str()
            ),
        },
        VpnProtocol::IpsecEspV6 => VpnTierDecision {
            tier: VpnTier::TierC_SwChaCha20Fallback,
            engine: "sw-cpu-fallback",
            cipher_policy: "chacha20-poly1305-neon",
            reason: "IPv6 ESP is excluded from SOE IPv4 packet offload; fail-open to software"
                .to_string(),
        },
        VpnProtocol::IpsecEspV4 => {
            if !matches!(req.cipher, VpnCipher::AesGcm | VpnCipher::AesCbc) {
                return VpnTierDecision {
                    tier: VpnTier::TierC_SwChaCha20Fallback,
                    engine: "sw-cpu-fallback",
                    cipher_policy: "chacha20-poly1305-neon",
                    reason: format!(
                        "cipher '{}' is not supported by SOE hardware (requires aes-gcm or aes-cbc); fail-open to software",
                        req.cipher.as_str()
                    ),
                };
            }
            if req.esn {
                return VpnTierDecision {
                    tier: VpnTier::TierC_SwChaCha20Fallback,
                    engine: "sw-cpu-fallback",
                    cipher_policy: "chacha20-poly1305-neon",
                    reason: "SOE does not support ESN; fail-open to software".to_string(),
                };
            }
            if !SOE_VALID_REPLAY_WINDOWS.contains(&req.replay_window) {
                return VpnTierDecision {
                    tier: VpnTier::TierC_SwChaCha20Fallback,
                    engine: "sw-cpu-fallback",
                    cipher_policy: "chacha20-poly1305-neon",
                    reason: format!(
                        "replay_window {} is outside SOE whitelist {:?}; fail-open to software",
                        req.replay_window, SOE_VALID_REPLAY_WINDOWS
                    ),
                };
            }
            if let Err(cap_err) = check_soe_sa_capacity(req.active_sa, 2) {
                return VpnTierDecision {
                    tier: VpnTier::TierC_SwChaCha20Fallback,
                    engine: "sw-cpu-fallback",
                    cipher_policy: "chacha20-poly1305-neon",
                    reason: format!("{cap_err}; fail-open to software"),
                };
            }
            VpnTierDecision {
                tier: VpnTier::TierB_SoeHwOffload,
                engine: "soe-0x1fbfa000",
                cipher_policy: "aes-gcm-or-cbc-hw",
                reason: format!(
                    "IPv4 ESP ({}) eligible for SOE 0x1fbfa000 hardware offload (non-ESN, replay_window={}, active_sa={}/{})",
                    req.cipher.as_str(),
                    req.replay_window,
                    req.active_sa,
                    SOE_MAX_SA
                ),
            }
        }
    }
}

fn read_file_bounded_no_symlink(path: &Path) -> Result<Option<String>, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink path: {}", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular file: {}", path.display()));
    }
    let file = fs::File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut buf = Vec::new();
    file.take(AUDIT_MAX_READ_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    if (buf.len() as u64) > AUDIT_MAX_READ_BYTES {
        return Err(format!(
            "file {} exceeds {} byte read limit",
            path.display(),
            AUDIT_MAX_READ_BYTES
        ));
    }
    let text = String::from_utf8(buf)
        .map_err(|e| format!("non-UTF-8 content in {}: {e}", path.display()))?;
    Ok(Some(text))
}

fn parse_kv_u32(text: &str, key: &str) -> Option<u32> {
    for tok in text.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            if k == key {
                return parse_u32(v).ok();
            }
        }
    }
    None
}

fn parse_kv_i64(text: &str, key: &str) -> Option<i64> {
    for tok in text.split_whitespace() {
        if let Some((k, v)) = tok.split_once('=') {
            if k == key {
                return v.trim().parse::<i64>().ok();
            }
        }
    }
    None
}

fn check_mtu_budget(sysroot: &str, dev: &str, tunnel_mtu: u32) -> Result<Option<u32>, String> {
    let mtu_path = sysroot_path(sysroot, &format!("/sys/class/net/{dev}/mtu"));
    let Some(raw) = read_file_bounded_no_symlink(&mtu_path)? else {
        return Ok(None);
    };
    let base_mtu = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid base MTU in {}: '{}'", mtu_path.display(), raw.trim()))?;
    let required = tunnel_mtu.saturating_add(SOE_ESP_OVERHEAD_BYTES);
    if base_mtu < required {
        return Err(format!(
            "base MTU {base_mtu} on {dev} is below required {required} (tunnel MTU {tunnel_mtu} + {SOE_ESP_OVERHEAD_BYTES}B ESP overhead)"
        ));
    }
    Ok(Some(base_mtu))
}

fn ppe_ipsec_icv_bits() -> String {
    PPE_IPSEC_ICV_BITS.to_string()
}

fn build_xfrm_state_args(cfg: &SoeConfig, dir: &str, spi_hex: &str) -> Vec<String> {
    let (src, dst) = if dir == "out" {
        (cfg.local_ip.as_str(), cfg.remote_ip.as_str())
    } else {
        (cfg.remote_ip.as_str(), cfg.local_ip.as_str())
    };
    let icv_bits = ppe_ipsec_icv_bits();
    let mut args = vec![
        "xfrm".into(),
        "state".into(),
        "add".into(),
        "src".into(),
        src.into(),
        "dst".into(),
        dst.into(),
        "proto".into(),
        "esp".into(),
        "spi".into(),
        spi_hex.into(),
        "mode".into(),
        "tunnel".into(),
        "aead".into(),
        "rfc4106(gcm(aes))".into(),
        cfg.key_hex.clone(),
        icv_bits,
        "offload".into(),
        "packet".into(),
        "dev".into(),
        cfg.dev.clone(),
        "dir".into(),
        dir.into(),
    ];
    if cfg.replay_window > 0 {
        args.push("replay-window".into());
        args.push(cfg.replay_window.to_string());
    }
    args
}

#[derive(Debug, Clone)]
pub struct ZeroTrustAudit {
    pub cpuinfo_status: String,
    pub arm64_ce_present: Option<bool>,
    pub ce_features_found: Vec<String>,
    pub recommended_sw_cipher: &'static str,
    pub soe_status: String,
    pub soe_max_sa: Option<u32>,
    pub soe_active_sa: Option<u32>,
    pub soe_exp_hidden_probe: Option<u32>,
    pub soe_dead: Option<u32>,
    pub trng_status: String,
    pub trng_startup_done: Option<i64>,
    pub trng_continuous_irq_en: Option<u32>,
    pub trng_ap_fail: Option<u32>,
    pub trng_rc_fail: Option<u32>,
    pub trng_fault_latched: Option<i64>,
    pub trng_fault_count: Option<i64>,
    pub rng_current: String,
    pub alerts: Vec<String>,
}

impl ZeroTrustAudit {
    pub fn is_healthy(&self) -> bool {
        self.alerts.is_empty()
    }

    pub fn to_json(&self) -> String {
        let ce_present_json = match self.arm64_ce_present {
            Some(b) => b.to_string(),
            None => "null".to_string(),
        };
        let opt_u32 = |v: Option<u32>| v.map(|n| n.to_string()).unwrap_or_else(|| "null".into());
        let opt_i64 = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_else(|| "null".into());
        let ce_feats: Vec<String> = self
            .ce_features_found
            .iter()
            .map(|s| json_quote(s))
            .collect();
        let alerts_json: Vec<String> = self.alerts.iter().map(|s| json_quote(s)).collect();
        format!(
            concat!(
                "{{\n",
                "  \"healthy\": {},\n",
                "  \"cpuinfo\": {{\n",
                "    \"status\": {},\n",
                "    \"arm64_ce_present\": {},\n",
                "    \"ce_features_found\": [{}],\n",
                "    \"recommended_sw_cipher\": {}\n",
                "  }},\n",
                "  \"soe\": {{\n",
                "    \"status\": {},\n",
                "    \"max_sa\": {},\n",
                "    \"active_sa\": {},\n",
                "    \"exp_hidden_probe\": {},\n",
                "    \"dead\": {}\n",
                "  }},\n",
                "  \"trng\": {{\n",
                "    \"status\": {},\n",
                "    \"startup_done\": {},\n",
                "    \"continuous_irq_en\": {},\n",
                "    \"ap_fail\": {},\n",
                "    \"rc_fail\": {},\n",
                "    \"fault_latched\": {},\n",
                "    \"fault_count\": {},\n",
                "    \"rng_current\": {}\n",
                "  }},\n",
                "  \"alerts\": [{}]\n",
                "}}"
            ),
            self.is_healthy(),
            json_quote(&self.cpuinfo_status),
            ce_present_json,
            ce_feats.join(", "),
            json_quote(self.recommended_sw_cipher),
            json_quote(&self.soe_status),
            opt_u32(self.soe_max_sa),
            opt_u32(self.soe_active_sa),
            opt_u32(self.soe_exp_hidden_probe),
            opt_u32(self.soe_dead),
            json_quote(&self.trng_status),
            opt_i64(self.trng_startup_done),
            opt_u32(self.trng_continuous_irq_en),
            opt_u32(self.trng_ap_fail),
            opt_u32(self.trng_rc_fail),
            opt_i64(self.trng_fault_latched),
            opt_i64(self.trng_fault_count),
            json_quote(&self.rng_current),
            alerts_json.join(", ")
        )
    }
}

fn json_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn run_zero_trust_audit(
    sysroot: &str,
    cpuinfo_override: Option<&Path>,
    soe_status_override: Option<&Path>,
    trng_health_override: Option<&Path>,
    rng_current_override: Option<&Path>,
) -> Result<ZeroTrustAudit, String> {
    let cpuinfo_path = cpuinfo_override
        .map(PathBuf::from)
        .unwrap_or_else(|| sysroot_path(sysroot, DEFAULT_CPUINFO_PATH));
    let soe_path = soe_status_override
        .map(PathBuf::from)
        .unwrap_or_else(|| sysroot_path(sysroot, DEFAULT_SOE_STATUS_PATH));
    let rng_cur_path = rng_current_override
        .map(PathBuf::from)
        .unwrap_or_else(|| sysroot_path(sysroot, DEFAULT_RNG_CURRENT_PATH));

    let mut alerts = Vec::new();

    // 1. /proc/cpuinfo HL-01 no-CE check
    let mut ce_features_found = Vec::new();
    let (cpuinfo_status, arm64_ce_present) = match read_file_bounded_no_symlink(&cpuinfo_path)? {
        None => ("unavailable".to_string(), None),
        Some(text) => {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("Features") {
                        for tok in v.split_whitespace() {
                            if matches!(
                                tok,
                                "aes" | "pmull" | "sha1" | "sha2" | "sha512" | "sha3" | "sm3" | "sm4"
                            ) && !ce_features_found.iter().any(|x| x == tok)
                            {
                                ce_features_found.push(tok.to_string());
                            }
                        }
                    }
                }
            }
            let ce_present = !ce_features_found.is_empty();
            if ce_present {
                alerts.push(format!(
                    "HL-01 drift: unexpected ARMv8 CE features present in cpuinfo: {}",
                    ce_features_found.join(",")
                ));
            }
            ("ok".to_string(), Some(ce_present))
        }
    };

    // 2. soe_sa_status CANON-033 + IDEA-SEC-02 check
    let (soe_status, soe_max_sa, soe_active_sa, soe_exp_hidden_probe, soe_dead) =
        match read_file_bounded_no_symlink(&soe_path)? {
            None => ("unavailable".to_string(), None, None, None, None),
            Some(text) => {
                let max_sa = parse_kv_u32(&text, "max_sa");
                let active_sa = parse_kv_u32(&text, "active_sa");
                let exp_hidden = parse_kv_u32(&text, "exp_hidden_probe");
                let dead = parse_kv_u32(&text, "dead");
                let mut ok = true;
                if max_sa != Some(SOE_MAX_SA) {
                    alerts.push(format!(
                        "SOE max_sa mismatch: expected {SOE_MAX_SA}, got {:?}",
                        max_sa
                    ));
                    ok = false;
                }
                if let Some(a) = active_sa {
                    if a > SOE_MAX_SA {
                        alerts.push(format!("SOE active_sa={a} exceeds {SOE_MAX_SA}"));
                        ok = false;
                    }
                } else {
                    alerts.push("SOE soe_sa_status missing active_sa".to_string());
                    ok = false;
                }
                match exp_hidden {
                    Some(0) => {}
                    Some(v) => {
                        alerts.push(format!(
                            "IDEA-SEC-02 violation: exp_hidden_probe={v} (must be 0 in production)"
                        ));
                        ok = false;
                    }
                    None => {
                        alerts.push("SOE soe_sa_status missing exp_hidden_probe".to_string());
                        ok = false;
                    }
                }
                if dead == Some(1) {
                    alerts.push("SOE hardware marked dead=1".to_string());
                    ok = false;
                }
                (
                    if ok { "ok" } else { "fault" }.to_string(),
                    max_sa,
                    active_sa,
                    exp_hidden,
                    dead,
                )
            }
        };

    // 3. TRNG health_status SUPER-03 check
    let trng_text = if let Some(p) = trng_health_override {
        read_file_bounded_no_symlink(p)?
    } else {
        let mut found = None;
        for rel in DEFAULT_TRNG_HEALTH_PATHS {
            let candidate = sysroot_path(sysroot, rel);
            if let Some(t) = read_file_bounded_no_symlink(&candidate)? {
                found = Some(t);
                break;
            }
        }
        found
    };
    let (
        trng_status,
        trng_startup_done,
        trng_continuous_irq_en,
        trng_ap_fail,
        trng_rc_fail,
        trng_fault_latched,
        trng_fault_count,
    ) = match trng_text {
        None => ("unavailable".to_string(), None, None, None, None, None, None),
        Some(text) => {
            let startup_done = parse_kv_i64(&text, "startup_done");
            let irq_en = parse_kv_u32(&text, "continuous_irq_en");
            let ap_fail = parse_kv_u32(&text, "ap_fail");
            let rc_fail = parse_kv_u32(&text, "rc_fail");
            let fault_latched = parse_kv_i64(&text, "fault_latched");
            let fault_count = parse_kv_i64(&text, "fault_count");
            let mut ok = true;
            if irq_en != Some(1) {
                alerts.push(format!(
                    "TRNG continuous_irq_en={:?} (expected 1 for BIT(2) monitoring)",
                    irq_en
                ));
                ok = false;
            }
            if ap_fail != Some(0) {
                alerts.push(format!("TRNG continuous AP health test failed (ap_fail={:?})", ap_fail));
                ok = false;
            }
            if rc_fail != Some(0) {
                alerts.push(format!("TRNG continuous RC health test failed (rc_fail={:?})", rc_fail));
                ok = false;
            }
            if fault_latched != Some(0) {
                alerts.push(format!(
                    "TRNG continuous health fault latched (fault_latched={:?}, fault_count={:?})",
                    fault_latched, fault_count
                ));
                ok = false;
            }
            (
                if ok { "ok" } else { "fault" }.to_string(),
                startup_done,
                irq_en,
                ap_fail,
                rc_fail,
                fault_latched,
                fault_count,
            )
        }
    };

    // 4. rng_current
    let rng_current = match read_file_bounded_no_symlink(&rng_cur_path)? {
        Some(s) if !s.trim().is_empty() => s.trim().to_string(),
        _ => "unavailable".to_string(),
    };

    Ok(ZeroTrustAudit {
        cpuinfo_status,
        arm64_ce_present,
        ce_features_found,
        recommended_sw_cipher: "chacha20-poly1305-neon",
        soe_status,
        soe_max_sa,
        soe_active_sa,
        soe_exp_hidden_probe,
        soe_dead,
        trng_status,
        trng_startup_done,
        trng_continuous_irq_en,
        trng_ap_fail,
        trng_rc_fail,
        trng_fault_latched,
        trng_fault_count,
        rng_current,
        alerts,
    })
}

const MAX_XFRM_STDERR_BYTES: usize = 512;

fn looks_like_secret_hex(tok: &str) -> bool {
    let core = tok
        .trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '\'' | '"' | ')' | '(' | '[' | ']'));
    if let Some(rest) = core
        .strip_prefix("0x")
        .or_else(|| core.strip_prefix("0X"))
    {
        return rest.len() >= 16 && rest.bytes().all(|b| b.is_ascii_hexdigit());
    }
    core.len() >= 32 && core.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Redact XFRM key material from `ip xfrm` argument vectors before formatting
/// any error message, warning, or log line.
pub fn redact_ip_xfrm_args(args: &[String]) -> String {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(a, "aead" | "enc" | "auth" | "auth-trunc") && i + 2 < args.len() {
            out.push(args[i].clone());
            out.push(args[i + 1].clone());
            out.push("<REDACTED_KEY>".to_string());
            i += 3;
            continue;
        }
        if looks_like_secret_hex(a) {
            out.push("<REDACTED_KEY>".to_string());
        } else {
            out.push(args[i].clone());
        }
        i += 1;
    }
    out.join(" ")
}

/// Redact any hex key-like tokens from stderr text and cap its length to
/// `MAX_XFRM_STDERR_BYTES` on a UTF-8 character boundary.
/// Also handles `key=<hex>` / `name=<hex>` forms by splitting on `=`.
pub fn redact_sensitive_text(text: &str) -> String {
    let mut redacted = String::with_capacity(text.len().min(MAX_XFRM_STDERR_BYTES));
    let mut first = true;
    for tok in text.split_whitespace() {
        if !first {
            redacted.push(' ');
        }
        first = false;
        if looks_like_secret_hex(tok) {
            redacted.push_str("<REDACTED_KEY>");
        } else if let Some((k, v)) = tok.split_once('=') {
            if looks_like_secret_hex(v) {
                redacted.push_str(k);
                redacted.push_str("=<REDACTED_KEY>");
            } else {
                redacted.push_str(tok);
            }
        } else {
            redacted.push_str(tok);
        }
        if redacted.len() >= MAX_XFRM_STDERR_BYTES {
            break;
        }
    }
    if redacted.len() > MAX_XFRM_STDERR_BYTES {
        let mut end = MAX_XFRM_STDERR_BYTES;
        while !redacted.is_char_boundary(end) {
            end -= 1;
        }
        redacted.truncate(end);
    }
    redacted
}

/// Case-insensitive matcher for kernel/iproute2 "XFRM object already absent"
/// errors so `rollback` is idempotent.
pub fn is_xfrm_not_found_err(err: &str) -> bool {
    let msg = err.to_ascii_lowercase();
    msg.contains("no such")
        || msg.contains("not found")
        || msg.contains("cannot find")
        || msg.contains("rtnetlink answers: no such process")
        || msg.contains("no such file or directory")
        || msg.contains("enoent")
        || msg.contains("esrch")
}

fn run_ip_xfrm(args: &[String]) -> Result<(), String> {
    let redacted_args = redact_ip_xfrm_args(args);
    let output = Command::new("ip")
        .args(args)
        .output()
        .map_err(|e| format!("failed to spawn 'ip {redacted_args}': {e}"))?;
    if !output.status.success() {
        let stderr_raw = String::from_utf8_lossy(&output.stderr);
        let stderr_clean = redact_sensitive_text(&stderr_raw);
        if stderr_clean.is_empty() {
            return Err(format!(
                "'ip {redacted_args}' exited with status {:?}",
                output.status.code()
            ));
        }
        return Err(format!(
            "'ip {redacted_args}' exited with status {:?}: {stderr_clean}",
            output.status.code()
        ));
    }
    Ok(())
}

fn resolve_status_state_path(
    sysroot: &str,
    state_file: &str,
    custom_state_file: bool,
) -> PathBuf {
    let st_path = sysroot_path(sysroot, state_file);
    if st_path.exists() || custom_state_file {
        return st_path;
    }
    let legacy = sysroot_path(sysroot, LEGACY_STATE_FILE);
    if legacy.exists() {
        legacy
    } else {
        st_path
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dev = "wan".to_string();
    let mut local_ip = String::new();
    let mut remote_ip = String::new();
    let mut spi_out: u32 = 0;
    let mut spi_in: u32 = 0;
    let mut key_file = String::new();
    let mut state_file = DEFAULT_STATE_FILE.to_string();
    let mut custom_state_file = false;
    let mut dry_run = false;
    let mut replay_window: u32 = SOE_DEFAULT_REPLAY_WINDOW;
    let mut mtu: Option<u32> = None;
    let mut esn = false;
    let mut json_out = false;
    let mut proto_arg = "wireguard".to_string();
    let mut cipher_arg = "chacha20".to_string();
    let mut active_sa_arg: u32 = 0;
    let mut cpuinfo_path: Option<PathBuf> = None;
    let mut soe_status_path: Option<PathBuf> = None;
    let mut trng_health_path: Option<PathBuf> = None;
    let mut rng_current_path: Option<PathBuf> = None;

    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dev" => {
                i += 1;
                dev = args.get(i).ok_or("--dev requires ifname")?.clone();
            }
            "--local" => {
                i += 1;
                local_ip = args.get(i).ok_or("--local requires IPv4")?.clone();
            }
            "--remote" => {
                i += 1;
                remote_ip = args.get(i).ok_or("--remote requires IPv4")?.clone();
            }
            "--spi-out" => {
                i += 1;
                spi_out = parse_u32(args.get(i).ok_or("--spi-out requires u32")?)?;
            }
            "--spi-in" => {
                i += 1;
                spi_in = parse_u32(args.get(i).ok_or("--spi-in requires u32")?)?;
            }
            "--key-file" => {
                i += 1;
                key_file = args.get(i).ok_or("--key-file requires path")?.clone();
            }
            "--state-file" => {
                i += 1;
                state_file = args.get(i).ok_or("--state-file requires path")?.clone();
                custom_state_file = true;
            }
            "--replay-window" => {
                i += 1;
                replay_window = parse_u32(args.get(i).ok_or("--replay-window requires u32")?)?;
            }
            "--mtu" => {
                i += 1;
                mtu = Some(parse_u32(args.get(i).ok_or("--mtu requires u32")?)?);
            }
            "--esn" => esn = true,
            "--dry-run" => dry_run = true,
            "--json" => json_out = true,
            "--proto" => {
                i += 1;
                proto_arg = args.get(i).ok_or("--proto requires value")?.clone();
            }
            "--cipher" => {
                i += 1;
                cipher_arg = args.get(i).ok_or("--cipher requires value")?.clone();
            }
            "--active-sa" => {
                i += 1;
                active_sa_arg = parse_u32(args.get(i).ok_or("--active-sa requires u32")?)?;
            }
            "--cpuinfo" => {
                i += 1;
                cpuinfo_path = Some(PathBuf::from(args.get(i).ok_or("--cpuinfo requires path")?));
            }
            "--soe-status" => {
                i += 1;
                soe_status_path = Some(PathBuf::from(
                    args.get(i).ok_or("--soe-status requires path")?,
                ));
            }
            "--trng-health" => {
                i += 1;
                trng_health_path = Some(PathBuf::from(
                    args.get(i).ok_or("--trng-health requires path")?,
                ));
            }
            "--rng-current" => {
                i += 1;
                rng_current_path = Some(PathBuf::from(
                    args.get(i).ok_or("--rng-current requires path")?,
                ));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: xr-box soe-ipsec <precheck|install|rollback|status|tier-check|audit> [options]\n  \
                     precheck|install: --dev IF --local IP --remote IP --spi-out N --spi-in N --key-file PATH [--replay-window 0|64|128|192|256] [--mtu 1280..9000] [--esn] [--dry-run]\n  \
                     tier-check: [--proto wireguard|tls|openvpn|ipsec-v4|ipsec-v6] [--cipher chacha20|aes-gcm|aes-cbc|other] [--replay-window N] [--active-sa N] [--esn] [--json]\n  \
                     audit: [--json] [--sysroot DIR] [--cpuinfo PATH] [--soe-status PATH] [--trng-health PATH] [--rng-current PATH]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown soe-ipsec option: {other}")),
        }
        i += 1;
    }

    match cmd {
        "precheck" | "install" => {
            let key_hex = read_hex_key_file(Path::new(&key_file))?;
            let cfg = SoeConfig {
                dev: dev.clone(),
                local_ip,
                remote_ip,
                spi_out,
                spi_in,
                key_hex,
                replay_window,
                mtu,
                esn,
            };
            cfg.validate()?;
            let netdev = sysroot_path(&sysroot, &format!("/sys/class/net/{}", cfg.dev));
            if !netdev.exists() {
                return Err(format!("WAN netdev {} missing", cfg.dev));
            }
            let base_mtu = if let Some(tunnel_mtu) = cfg.mtu {
                check_mtu_budget(&sysroot, &cfg.dev, tunnel_mtu)?
            } else {
                None
            };
            let sa_status_path = soe_status_path
                .clone()
                .unwrap_or_else(|| sysroot_path(&sysroot, DEFAULT_SOE_STATUS_PATH));
            if let Some(raw_sa) = read_file_bounded_no_symlink(&sa_status_path)? {
                if let Some(active_sa) = parse_kv_u32(&raw_sa, "active_sa") {
                    check_soe_sa_capacity(active_sa, 2)?;
                }
            }
            if cmd == "precheck" {
                let mtu_info = match (cfg.mtu, base_mtu) {
                    (Some(m), Some(b)) => format!(" mtu={m} base_mtu={b}"),
                    (Some(m), None) => format!(" mtu={m} base_mtu=unavailable"),
                    (None, _) => String::new(),
                };
                println!(
                    "soe-ipsec precheck PASS: dev={} {} <-> {} replay_window={}{mtu_info}",
                    cfg.dev, cfg.local_ip, cfg.remote_ip, cfg.replay_window
                );
                return Ok(());
            }
            let spi_out_hex = format!("0x{:08x}", cfg.spi_out);
            let spi_in_hex = format!("0x{:08x}", cfg.spi_in);
            let out_state = build_xfrm_state_args(&cfg, "out", &spi_out_hex);
            let in_state = build_xfrm_state_args(&cfg, "in", &spi_in_hex);
            let out_pol = vec![
                "xfrm".into(),
                "policy".into(),
                "add".into(),
                "src".into(),
                format!("{}/32", cfg.local_ip),
                "dst".into(),
                format!("{}/32", cfg.remote_ip),
                "dir".into(),
                "out".into(),
                "tmpl".into(),
                "src".into(),
                cfg.local_ip.clone(),
                "dst".into(),
                cfg.remote_ip.clone(),
                "proto".into(),
                "esp".into(),
                "mode".into(),
                "tunnel".into(),
            ];
            let in_pol = vec![
                "xfrm".into(),
                "policy".into(),
                "add".into(),
                "src".into(),
                format!("{}/32", cfg.remote_ip),
                "dst".into(),
                format!("{}/32", cfg.local_ip),
                "dir".into(),
                "in".into(),
                "tmpl".into(),
                "src".into(),
                cfg.remote_ip.clone(),
                "dst".into(),
                cfg.local_ip.clone(),
                "proto".into(),
                "esp".into(),
                "mode".into(),
                "tunnel".into(),
            ];
            if dry_run {
                println!(
                    "dry-run: install SOE XFRM offload SAs spi_out={spi_out_hex} spi_in={spi_in_hex} dev={} replay_window={}",
                    cfg.dev, cfg.replay_window
                );
                return Ok(());
            }
            let rollback_cmds = [
                vec![
                    "xfrm".into(),
                    "policy".into(),
                    "delete".into(),
                    "src".into(),
                    format!("{}/32", cfg.remote_ip),
                    "dst".into(),
                    format!("{}/32", cfg.local_ip),
                    "dir".into(),
                    "in".into(),
                ],
                vec![
                    "xfrm".into(),
                    "policy".into(),
                    "delete".into(),
                    "src".into(),
                    format!("{}/32", cfg.local_ip),
                    "dst".into(),
                    format!("{}/32", cfg.remote_ip),
                    "dir".into(),
                    "out".into(),
                ],
                vec![
                    "xfrm".into(),
                    "state".into(),
                    "delete".into(),
                    "src".into(),
                    cfg.remote_ip.clone(),
                    "dst".into(),
                    cfg.local_ip.clone(),
                    "proto".into(),
                    "esp".into(),
                    "spi".into(),
                    spi_in_hex.clone(),
                ],
                vec![
                    "xfrm".into(),
                    "state".into(),
                    "delete".into(),
                    "src".into(),
                    cfg.local_ip.clone(),
                    "dst".into(),
                    cfg.remote_ip.clone(),
                    "proto".into(),
                    "esp".into(),
                    "spi".into(),
                    spi_out_hex.clone(),
                ],
            ];
            let install_steps: [(Vec<String>, &str); 4] = [
                (out_state, "outbound SA"),
                (in_state, "inbound SA"),
                (out_pol, "outbound policy"),
                (in_pol, "inbound policy"),
            ];
            for (step, name) in &install_steps {
                if let Err(e) = run_ip_xfrm(step) {
                    for c in &rollback_cmds {
                        let _ = run_ip_xfrm(c);
                    }
                    return Err(format!("failed to install {name}: {e} (rolled back)"));
                }
            }

            let st_path = sysroot_path(&sysroot, &state_file);
            if let Some(parent) = st_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            // Never persist raw key material in state file
            let mtu_line = cfg.mtu.map(|m| format!("MTU={m}\n")).unwrap_or_default();
            let state_body = format!(
                "DEV={}\nLOCAL={}\nREMOTE={}\nSPI_OUT={spi_out_hex}\nSPI_IN={spi_in_hex}\nREPLAY_WINDOW={}\n{mtu_line}",
                cfg.dev, cfg.local_ip, cfg.remote_ip, cfg.replay_window
            );
            fs::write(&st_path, state_body)
                .map_err(|e| format!("write state {}: {e}", st_path.display()))?;
            println!("soe-ipsec installed (XFRM SAs/policies active; keys redacted in state)");
            Ok(())
        }
        "rollback" => {
            let st_path = sysroot_path(&sysroot, &state_file);
            if dry_run {
                println!(
                    "dry-run: delete managed XFRM policies/SAs and remove {}",
                    st_path.display()
                );
                return Ok(());
            }
            let st_path = if st_path.exists() {
                st_path
            } else {
                let legacy = sysroot_path(&sysroot, LEGACY_STATE_FILE);
                if legacy.exists() { legacy } else { st_path }
            };
            if let Ok(raw) = fs::read_to_string(&st_path) {
                let mut local = "";
                let mut remote = "";
                let mut spi_out_s = "";
                let mut spi_in_s = "";
                for line in raw.lines() {
                    if let Some(v) = line.strip_prefix("LOCAL=") {
                        local = v.trim();
                    }
                    if let Some(v) = line.strip_prefix("REMOTE=") {
                        remote = v.trim();
                    }
                    if let Some(v) = line.strip_prefix("SPI_OUT=") {
                        spi_out_s = v.trim();
                    }
                    if let Some(v) = line.strip_prefix("SPI_IN=") {
                        spi_in_s = v.trim();
                    }
                }
                if !local.is_empty()
                    && !remote.is_empty()
                    && !spi_out_s.is_empty()
                    && !spi_in_s.is_empty()
                {
                    let cmds = [
                        vec![
                            "xfrm".into(),
                            "policy".into(),
                            "delete".into(),
                            "src".into(),
                            format!("{local}/32"),
                            "dst".into(),
                            format!("{remote}/32"),
                            "dir".into(),
                            "out".into(),
                        ],
                        vec![
                            "xfrm".into(),
                            "policy".into(),
                            "delete".into(),
                            "src".into(),
                            format!("{remote}/32"),
                            "dst".into(),
                            format!("{local}/32"),
                            "dir".into(),
                            "in".into(),
                        ],
                        vec![
                            "xfrm".into(),
                            "state".into(),
                            "delete".into(),
                            "src".into(),
                            local.into(),
                            "dst".into(),
                            remote.into(),
                            "proto".into(),
                            "esp".into(),
                            "spi".into(),
                            spi_out_s.into(),
                        ],
                        vec![
                            "xfrm".into(),
                            "state".into(),
                            "delete".into(),
                            "src".into(),
                            remote.into(),
                            "dst".into(),
                            local.into(),
                            "proto".into(),
                            "esp".into(),
                            "spi".into(),
                            spi_in_s.into(),
                        ],
                    ];
                    let mut failed = false;
                    for c in &cmds {
                        if let Err(e) = run_ip_xfrm(c) {
                            if !is_xfrm_not_found_err(&e) {
                                eprintln!("soe-ipsec rollback warning: {e}");
                                failed = true;
                            }
                        }
                    }
                    if failed {
                        return Err(
                            "rollback incomplete; keeping state file for retry".to_string()
                        );
                    }
                }
                fs::remove_file(&st_path).map_err(|e| format!("remove state: {e}"))?;
            }
            println!("soe-ipsec rollback complete (XFRM state/policy & state file cleaned)");
            Ok(())
        }
        "status" => {
            let path = resolve_status_state_path(&sysroot, &state_file, custom_state_file);
            match read_file_bounded_no_symlink(&path)? {
                Some(s) => {
                    println!("state_file={}", path.display());
                    println!("state_present=1");
                    print!("{s}");
                }
                None => {
                    println!("state_file={}", path.display());
                    println!("state_present=0");
                }
            }
            Ok(())
        }
        "tier-check" => {
            let spec = VpnFlowSpec {
                protocol: VpnProtocol::parse(&proto_arg)?,
                cipher: VpnCipher::parse(&cipher_arg)?,
                esn,
                replay_window,
                active_sa: active_sa_arg,
            };
            let decision = select_vpn_tier(&spec);
            if json_out {
                println!(
                    "{{\n  \"protocol\": {},\n  \"cipher\": {},\n  \"tier\": {},\n  \"engine\": {},\n  \"cipher_policy\": {},\n  \"reason\": {}\n}}",
                    json_quote(spec.protocol.as_str()),
                    json_quote(spec.cipher.as_str()),
                    json_quote(decision.tier.as_str()),
                    json_quote(decision.engine),
                    json_quote(decision.cipher_policy),
                    json_quote(&decision.reason),
                );
            } else {
                println!(
                    "tier={} engine={} cipher_policy={} reason={}",
                    decision.tier.as_str(),
                    decision.engine,
                    decision.cipher_policy,
                    decision.reason
                );
            }
            Ok(())
        }
        "audit" => {
            let report = run_zero_trust_audit(
                &sysroot,
                cpuinfo_path.as_deref(),
                soe_status_path.as_deref(),
                trng_health_path.as_deref(),
                rng_current_path.as_deref(),
            )?;
            if json_out {
                println!("{}", report.to_json());
            } else {
                println!(
                    "healthy={} cpuinfo={} arm64_ce_present={:?} sw_cipher={} soe={} trng={} rng_current={} alerts={}",
                    report.is_healthy(),
                    report.cpuinfo_status,
                    report.arm64_ce_present,
                    report.recommended_sw_cipher,
                    report.soe_status,
                    report.trng_status,
                    report.rng_current,
                    report.alerts.len()
                );
                for a in &report.alerts {
                    println!("ALERT: {a}");
                }
            }
            if !report.is_healthy() {
                return Err(format!(
                    "zero-trust audit failed with {} alert(s): {}",
                    report.alerts.len(),
                    report.alerts.join("; ")
                ));
            }
            Ok(())
        }
        other => Err(format!("unknown soe-ipsec command: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn sample_config() -> SoeConfig {
        SoeConfig {
            dev: "wan".into(),
            local_ip: "192.0.2.1".into(),
            remote_ip: "198.51.100.1".into(),
            spi_out: 0x1001,
            spi_in: 0x1002,
            key_hex: format!("0x{}", "ab".repeat(20)),
            replay_window: SOE_DEFAULT_REPLAY_WINDOW,
            mtu: None,
            esn: false,
        }
    }

    #[test]
    fn soe_config_validation() {
        let valid = sample_config();
        assert!(valid.validate().is_ok());

        let mut k192 = valid.clone();
        k192.key_hex = format!("0x{}", "ab".repeat(28));
        assert!(k192.validate().is_ok());

        let mut bad = valid.clone();
        bad.key_hex = "0x1234".into();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn soe_ipsec_icv_is_fixed_128_bits_for_all_aes_keys() {
        assert_eq!(ppe_ipsec_icv_bits(), "128");
        for bytes in [20usize, 28, 36] {
            let mut cfg = sample_config();
            cfg.key_hex = format!("0x{}", "ab".repeat(bytes));
            assert!(cfg.validate().is_ok(), "{bytes}-byte key must validate");
            assert_eq!(ppe_ipsec_icv_bits(), "128");
        }
    }

    fn make_temp_sysroot(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xr_box_soe_ipsec_{label}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("var/run/npu-moonshot")).expect("create temp sysroot");
        dir
    }

    #[test]
    fn status_state_path_resolution_all_four_cases() {
        let root = make_temp_sysroot("status_paths");
        let root_s = root.to_str().expect("utf8 temp path");
        let primary = sysroot_path(root_s, DEFAULT_STATE_FILE);
        let legacy = sysroot_path(root_s, LEGACY_STATE_FILE);
        let custom_rel = "/var/run/custom-soe.state";
        let custom = sysroot_path(root_s, custom_rel);

        assert_eq!(
            resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false),
            primary
        );

        fs::write(&legacy, "LOCAL=192.0.2.1\n").expect("write legacy");
        assert_eq!(
            resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false),
            legacy
        );

        assert_eq!(
            resolve_status_state_path(root_s, custom_rel, true),
            custom
        );

        fs::write(&primary, "LOCAL=192.0.2.2\n").expect("write primary");
        assert_eq!(
            resolve_status_state_path(root_s, DEFAULT_STATE_FILE, false),
            primary
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn replay_window_whitelist_and_xfrm_args() {
        for w in SOE_VALID_REPLAY_WINDOWS {
            let mut cfg = sample_config();
            cfg.replay_window = w;
            assert!(cfg.validate().is_ok(), "replay_window {w} must pass");
            let args = build_xfrm_state_args(&cfg, "in", "0x00001002");
            if w > 0 {
                assert!(args.windows(2).any(|p| p[0] == "replay-window" && p[1] == w.to_string()));
            } else {
                assert!(!args.iter().any(|a| a == "replay-window"));
            }
        }
        for bad_w in [1u32, 32, 63, 99, 512] {
            let mut cfg = sample_config();
            cfg.replay_window = bad_w;
            assert!(cfg.validate().is_err(), "replay_window {bad_w} must fail");
        }
    }

    #[test]
    fn esn_is_explicitly_rejected() {
        let mut cfg = sample_config();
        cfg.esn = true;
        let err = cfg.validate().unwrap_err();
        assert!(err.contains("SOE does not support ESN"), "err={err}");
    }

    #[test]
    fn mtu_bounds_and_esp_overhead_budget() {
        let mut low = sample_config();
        low.mtu = Some(1279);
        assert!(low.validate().is_err());

        let mut high = sample_config();
        high.mtu = Some(9001);
        assert!(high.validate().is_err());

        let mut ok_cfg = sample_config();
        ok_cfg.mtu = Some(1400);
        assert!(ok_cfg.validate().is_ok());

        let root = make_temp_sysroot("mtu_budget");
        let root_s = root.to_str().expect("utf8");
        let net_dir = root.join("sys/class/net/wan");
        fs::create_dir_all(&net_dir).expect("mkdir net");
        fs::write(net_dir.join("mtu"), "1500\n").expect("write mtu");
        assert_eq!(check_mtu_budget(root_s, "wan", 1400).unwrap(), Some(1500));
        assert!(check_mtu_budget(root_s, "wan", 1425).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sa_capacity_32_slot_boundary() {
        assert_eq!(check_soe_sa_capacity(0, 2).unwrap(), 30);
        assert_eq!(check_soe_sa_capacity(30, 2).unwrap(), 0);
        assert!(check_soe_sa_capacity(31, 2).is_err());
        assert!(check_soe_sa_capacity(32, 2).is_err());
        assert!(check_soe_sa_capacity(33, 0).is_err());
    }

    #[test]
    fn canon030_vpn_tier_routing_all_branches() {
        for proto in [VpnProtocol::WireGuard, VpnProtocol::TlsTunnel, VpnProtocol::OpenVpn] {
            let d = select_vpn_tier(&VpnFlowSpec {
                protocol: proto,
                cipher: VpnCipher::ChaCha20Poly1305,
                esn: false,
                replay_window: 64,
                active_sa: 0,
            });
            assert_eq!(d.tier, VpnTier::TierA_Cpu3NeonChaCha20);
            assert_eq!(d.cipher_policy, "chacha20-poly1305-neon");
        }

        // Eligible IPv4 ESP -> Tier B SOE HW offload
        let d_soe = select_vpn_tier(&VpnFlowSpec {
            protocol: VpnProtocol::IpsecEspV4,
            cipher: VpnCipher::AesGcm,
            esn: false,
            replay_window: 128,
            active_sa: 30,
        });
        assert_eq!(d_soe.tier, VpnTier::TierB_SoeHwOffload);

        // Fallback branches -> Tier C
        for bad_spec in [
            VpnFlowSpec {
                protocol: VpnProtocol::IpsecEspV6,
                cipher: VpnCipher::AesGcm,
                esn: false,
                replay_window: 64,
                active_sa: 0,
            },
            VpnFlowSpec {
                protocol: VpnProtocol::IpsecEspV4,
                cipher: VpnCipher::AesGcm,
                esn: true,
                replay_window: 64,
                active_sa: 0,
            },
            VpnFlowSpec {
                protocol: VpnProtocol::IpsecEspV4,
                cipher: VpnCipher::AesGcm,
                esn: false,
                replay_window: 99,
                active_sa: 0,
            },
            VpnFlowSpec {
                protocol: VpnProtocol::IpsecEspV4,
                cipher: VpnCipher::AesGcm,
                esn: false,
                replay_window: 64,
                active_sa: 31,
            },
            VpnFlowSpec {
                protocol: VpnProtocol::IpsecEspV4,
                cipher: VpnCipher::ChaCha20Poly1305,
                esn: false,
                replay_window: 64,
                active_sa: 0,
            },
        ] {
            let d = select_vpn_tier(&bad_spec);
            assert_eq!(d.tier, VpnTier::TierC_SwChaCha20Fallback, "spec={bad_spec:?}");
        }
    }

    #[test]
    fn audit_healthy_no_ce_soe_and_trng() {
        let root = make_temp_sysroot("audit_healthy");
        let cpu = root.join("cpuinfo");
        let soe = root.join("soe_sa_status");
        let trng = root.join("health_status");
        let rng = root.join("rng_current");

        fs::write(&cpu, "Features\t: fp asimd evtstrm crc32 cpuid\n").unwrap();
        fs::write(
            &soe,
            "max_sa=32 active_sa=4 free_sa=28 sa_map=0x0000000f\nreplay_windows=64,128,192,256 esn_supported=0\nhw_glb_cfg=0x00000003 enc_en=1 dec_en=1 seq_stopped=0 dead=0\nexp_hidden_probe=0\n",
        )
        .unwrap();
        fs::write(
            &trng,
            "startup_done=1 continuous_irq_en=1 ap_fail=0 rc_fail=0 fault_latched=0 fault_count=0\n",
        )
        .unwrap();
        fs::write(&rng, "1faa1000.rng\n").unwrap();

        let rep = run_zero_trust_audit("", Some(&cpu), Some(&soe), Some(&trng), Some(&rng))
            .expect("audit run");
        assert!(rep.is_healthy(), "alerts={:?}", rep.alerts);
        assert_eq!(rep.arm64_ce_present, Some(false));
        assert_eq!(rep.soe_active_sa, Some(4));
        assert_eq!(rep.trng_continuous_irq_en, Some(1));
        assert!(rep.to_json().contains("\"healthy\": true"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_detects_idea_sec_02_violation() {
        let root = make_temp_sysroot("audit_idea_sec_02");
        let soe = root.join("soe_sa_status");
        fs::write(
            &soe,
            "max_sa=32 active_sa=0 free_sa=32 sa_map=0x00000000\nhw_glb_cfg=0x00000003 enc_en=1 dec_en=1 seq_stopped=0 dead=0\nexp_hidden_probe=1\n",
        )
        .unwrap();

        let rep = run_zero_trust_audit(
            root.to_str().unwrap(),
            None,
            Some(&soe),
            None,
            None,
        )
        .expect("audit run");
        assert!(!rep.is_healthy());
        assert!(rep.alerts.iter().any(|a| a.contains("IDEA-SEC-02")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_detects_trng_continuous_fault() {
        let root = make_temp_sysroot("audit_trng_fault");
        let trng = root.join("health_status");
        fs::write(
            &trng,
            "startup_done=1 continuous_irq_en=1 ap_fail=1 rc_fail=0 fault_latched=1 fault_count=2\n",
        )
        .unwrap();

        let rep = run_zero_trust_audit(
            root.to_str().unwrap(),
            None,
            None,
            Some(&trng),
            None,
        )
        .expect("audit run");
        assert!(!rep.is_healthy());
        assert!(rep.alerts.iter().any(|a| a.contains("AP health test")));
        assert!(rep.alerts.iter().any(|a| a.contains("fault latched")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_detects_hl01_ce_drift() {
        let root = make_temp_sysroot("audit_ce_drift");
        let cpu = root.join("cpuinfo");
        fs::write(&cpu, "Features\t: fp asimd aes pmull sha2\n").unwrap();

        let rep = run_zero_trust_audit(
            root.to_str().unwrap(),
            Some(&cpu),
            None,
            None,
            None,
        )
        .expect("audit run");
        assert!(!rep.is_healthy());
        assert_eq!(rep.arm64_ce_present, Some(true));
        assert!(rep.alerts.iter().any(|a| a.contains("HL-01 drift")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_missing_files_fail_open_as_unavailable() {
        let root = make_temp_sysroot("audit_missing");
        let rep = run_zero_trust_audit(root.to_str().unwrap(), None, None, None, None)
            .expect("missing files should fail open");
        assert!(rep.is_healthy());
        assert_eq!(rep.cpuinfo_status, "unavailable");
        assert_eq!(rep.soe_status, "unavailable");
        assert_eq!(rep.trng_status, "unavailable");
        assert_eq!(rep.rng_current, "unavailable");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn audit_rejects_symlink_paths() {
        let root = make_temp_sysroot("audit_symlink");
        let target = root.join("real_cpuinfo");
        let link = root.join("link_cpuinfo");
        fs::write(&target, "Features\t: fp asimd\n").unwrap();
        symlink(&target, &link).expect("create symlink");

        let err = run_zero_trust_audit(
            root.to_str().unwrap(),
            Some(&link),
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(err.contains("refusing symlink"), "err={err}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn redact_ip_xfrm_args_and_stderr_hide_secrets() {
        let secret = "0xdeadbeefcafebabe0123456789abcdef01234567";
        let args = vec![
            "xfrm".to_string(),
            "state".to_string(),
            "add".to_string(),
            "aead".to_string(),
            "rfc4106(gcm(aes))".to_string(),
            secret.to_string(),
            "128".to_string(),
        ];
        let redacted = redact_ip_xfrm_args(&args);
        assert!(!redacted.contains(secret));
        assert!(redacted.contains("<REDACTED_KEY>"));

        let stderr_raw = format!("RTNETLINK answers: Invalid argument key={secret}");
        let stderr_clean = redact_sensitive_text(&stderr_raw);
        assert!(!stderr_clean.contains(secret));
        assert!(stderr_clean.contains("<REDACTED_KEY>"));
    }

    #[test]
    fn is_xfrm_not_found_err_matches_kernel_messages() {
        assert!(is_xfrm_not_found_err(
            "'ip xfrm state delete' exited with status Some(2): RTNETLINK answers: No such process"
        ));
        assert!(is_xfrm_not_found_err("Object not found"));
        assert!(is_xfrm_not_found_err("cannot find device"));
        assert!(is_xfrm_not_found_err("No such file or directory"));
        assert!(is_xfrm_not_found_err("ENOENT"));
        assert!(is_xfrm_not_found_err("ESRCH"));
        assert!(!is_xfrm_not_found_err("RTNETLINK answers: Operation not permitted"));
    }

    #[test]
    fn audit_detects_extended_ce_features_sha512_sha3_sm4() {
        let root = make_temp_sysroot("audit_ce_ext");
        let cpuinfo = root.join("cpuinfo");
        fs::write(&cpuinfo, "Features\t: fp asimd sha512 sha3 sm3 sm4\n").unwrap();
        let rep = run_zero_trust_audit(root.to_str().unwrap(), Some(&cpuinfo), None, None, None)
            .expect("audit should run");
        assert!(!rep.is_healthy());
        assert_eq!(rep.arm64_ce_present, Some(true));
        let joined = rep.alerts.join(";");
        for feat in ["sha512", "sha3", "sm3", "sm4"] {
            assert!(joined.contains(feat), "missing {feat} in {joined}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_subcommand_rejects_symlink_state_file() {
        let root = make_temp_sysroot("status_sym");
        let real = root.join("real_state");
        let link = root.join("link_state");
        fs::write(&real, "DEV=eth0\n").unwrap();
        symlink(&real, &link).unwrap();
        let err = run(&[
            "status".to_string(),
            "--sysroot".to_string(),
            root.to_str().unwrap().to_string(),
            "--state-file".to_string(),
            "/link_state".to_string(),
        ])
        .unwrap_err();
        assert!(err.contains("refusing symlink"), "err={err}");
        let _ = fs::remove_dir_all(&root);
    }
}
