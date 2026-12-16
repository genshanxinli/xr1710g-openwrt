//! Pure-Rust replacement for `package/utils/npu-moonshot/files/usr/share/npu-moonshot/common.sh`.

use std::fs;
use std::path::{Path, PathBuf};

#[allow(dead_code)]
pub const NPU_MIB_BASE: u32 = 0x1EC0_C140;
#[allow(dead_code)]
pub const NPU_SOE_BASE: u32 = 0x1FBF_A000;

pub fn sysroot_path(sysroot: &str, abs_path: &str) -> PathBuf {
    let clean = sysroot.trim_end_matches('/');
    if clean.is_empty() {
        PathBuf::from(abs_path)
    } else {
        PathBuf::from(format!("{clean}{abs_path}"))
    }
}

pub fn parse_u32(s: &str) -> Result<u32, String> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|_| format!("invalid hex u32: {s}"))
    } else {
        t.parse::<u32>().map_err(|_| format!("invalid decimal u32: {s}"))
    }
}

pub fn valid_ifname(name: &str) -> bool {
    if name.is_empty() || name.len() > 15 || name == "." || name == ".." || name.starts_with('-') {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

pub fn ipv4_to_u32(ip: &str) -> Result<u32, String> {
    let parts: Vec<&str> = ip.split('.').collect();
    if parts.len() != 4 {
        return Err(format!("invalid IPv4: {ip}"));
    }
    let mut out = 0u32;
    for part in parts {
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
            return Err(format!("invalid IPv4 octet: {ip}"));
        }
        let oct: u8 = part.parse().map_err(|_| format!("invalid IPv4 octet: {ip}"))?;
        out = (out << 8) | (oct as u32);
    }
    Ok(out)
}

pub fn u32_to_ipv4(val: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        (val >> 24) & 0xFF,
        (val >> 16) & 0xFF,
        (val >> 8) & 0xFF,
        val & 0xFF
    )
}

pub fn normalize_cidr(input: &str) -> Result<String, String> {
    let (addr, plen) = match input.split_once('/') {
        Some((a, p)) => {
            let p_u32: u32 = p.parse().map_err(|_| format!("invalid CIDR prefix: {input}"))?;
            if p_u32 > 32 {
                return Err(format!("CIDR prefix > 32: {input}"));
            }
            (a, p_u32)
        }
        None => (input, 32),
    };
    let ip = ipv4_to_u32(addr)?;
    let mask = if plen == 0 {
        0u32
    } else {
        u32::MAX << (32 - plen)
    };
    Ok(format!("{}/{plen}", u32_to_ipv4(ip & mask)))
}

pub fn read_hex_key_file(path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read key {}: {e}", path.display()))?;
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let hex = compact
        .strip_prefix("0x")
        .or_else(|| compact.strip_prefix("0X"))
        .unwrap_or(&compact);
    if hex.is_empty() || hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid hex key in {}", path.display()));
    }
    Ok(format!("0x{hex}"))
}

pub fn extract_flowtable_devices(nft_text: &str) -> Vec<String> {
    let mut devs = Vec::new();
    let mut in_devs = false;
    for line in nft_text.lines() {
        let mut slice = line;
        if !in_devs {
            if let Some(pos) = slice.find("devices") {
                let rest = &slice[pos..];
                if let Some(brace) = rest.find('{') {
                    in_devs = true;
                    slice = &rest[brace + 1..];
                } else {
                    continue;
                }
            } else {
                continue;
            }
        }
        if in_devs {
            let end_pos = slice.find('}');
            let segment = match end_pos {
                Some(e) => {
                    in_devs = false;
                    &slice[..e]
                }
                None => slice,
            };
            for tok in segment.split(|c: char| c == ',' || c.is_whitespace()) {
                let clean = tok.trim_matches('"').trim();
                if !clean.is_empty() {
                    devs.push(clean.to_string());
                }
            }
        }
    }
    devs
}

pub fn read_board_name(sysroot: &str) -> String {
    let p = sysroot_path(sysroot, "/tmp/sysinfo/board_name");
    fs::read_to_string(p)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_and_ifname_validation() {
        assert_eq!(normalize_cidr("192.168.1.42/24").unwrap(), "192.168.1.0/24");
        assert_eq!(normalize_cidr("10.0.0.1").unwrap(), "10.0.0.1/32");
        assert_eq!(normalize_cidr("1.2.3.4/0").unwrap(), "0.0.0.0/0");
        assert!(normalize_cidr("1.2.3.4/33").is_err());
        assert!(valid_ifname("pppoe-wan"));
        assert!(!valid_ifname("../eth0"));
        assert!(!valid_ifname("thisnameiswaytoolong123"));
    }

    #[test]
    fn flowtable_device_extraction() {
        let sample = r#"
table inet fw4 {
    flowtable ft {
        hook ingress priority filter
        devices = { "br-lan", "pppoe-wan", lan2 }
    }
}
"#;
        assert_eq!(
            extract_flowtable_devices(sample),
            vec!["br-lan", "pppoe-wan", "lan2"]
        );
    }
}
