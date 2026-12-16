//! `xr-box irq` — pure-Rust replacement for `etc/init.d/qdma-irq-affinity` (273 LOC).
//!
//! Pins QDMA bank0 IRQs to dedicated CPUs (CPU0/CPU1) and spreads remaining
//! QDMA / `mt76-npu` / `mt7996e` / `1fb70000.crypto` IRQs deterministically.

use std::fs;

use crate::common::sysroot_path;

const QDMA_IRQ_NAME: &str = "airoha_eth";
const OTHER_IRQ_NAMES: &[&str] = &["mt76-npu", "mt7996e-hif", "mt7996e", "1fb70000.crypto"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedIrq {
    pub irq: u32,
    pub name: String,
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrqPinAction {
    pub irq: u32,
    pub cpu: u32,
    pub mask_hex: String,
}

pub fn parse_online_cpus(spec: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for tok in spec.trim().split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        if let Some((a, b)) = t.split_once('-') {
            if let (Ok(s), Ok(e)) = (a.parse::<u32>(), b.parse::<u32>()) {
                for c in s..=e {
                    out.push(c);
                }
            }
        } else if let Ok(c) = t.parse::<u32>() {
            out.push(c);
        }
    }
    out
}

pub fn qdma_bank0(suffix: &str) -> Option<u32> {
    let clean = suffix.trim_start_matches('.');
    let idx: u32 = clean.parse().ok()?;
    if idx % 4 == 0 {
        Some(idx / 4)
    } else {
        None
    }
}

pub fn parse_matching_irqs(interrupts_text: &str) -> Vec<MatchedIrq> {
    let mut candidates = vec![QDMA_IRQ_NAME];
    candidates.extend_from_slice(OTHER_IRQ_NAMES);
    let mut out = Vec::new();

    for line in interrupts_text.lines() {
        let trimmed = line.trim_start();
        let Some((irq_part, _)) = trimmed.split_once(':') else {
            continue;
        };
        let Ok(irq) = irq_part.trim().parse::<u32>() else {
            continue;
        };
        let lower = line.to_ascii_lowercase();
        let mut best_name = "";
        let mut best_pos = 0usize;
        for &cand in &candidates {
            if let Some(pos) = lower.find(&cand.to_ascii_lowercase()) {
                if cand.len() > best_name.len() {
                    best_name = cand;
                    best_pos = pos;
                }
            }
        }
        if best_name.is_empty() {
            continue;
        }
        let rest = &lower[best_pos + best_name.len()..];
        let suffix: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        out.push(MatchedIrq {
            irq,
            name: best_name.to_string(),
            suffix,
        });
    }
    out
}

pub fn plan_irq_affinity(cpus: &[u32], irqs: &[MatchedIrq]) -> Vec<IrqPinAction> {
    if cpus.is_empty() {
        return Vec::new();
    }
    let ncpu = cpus.len();
    let first_shared = ncpu.min(2);
    let spare = if ncpu > first_shared {
        ncpu - first_shared
    } else {
        ncpu
    };
    let mut actions = Vec::new();

    // Pass 1: QDMA bank0 -> dedicated CPUs [0..first_shared)
    for item in irqs {
        if item.name == QDMA_IRQ_NAME {
            if let Some(qdma) = qdma_bank0(&item.suffix) {
                if (qdma as usize) < first_shared {
                    let cpu = cpus[qdma as usize];
                    actions.push(IrqPinAction {
                        irq: item.irq,
                        cpu,
                        mask_hex: format!("{:08x}", 1u64 << cpu),
                    });
                }
            }
        }
    }

    // Pass 2: deterministic Wi-Fi/NPU/crypto + round-robin remaining
    let mut extra = 0usize;
    for item in irqs {
        if item.name == QDMA_IRQ_NAME {
            if let Some(qdma) = qdma_bank0(&item.suffix) {
                if (qdma as usize) < first_shared {
                    continue;
                }
            }
        }
        let det_cpu = match item.name.as_str() {
            "mt76-npu" => match item.suffix.trim_start_matches('.') {
                "0" if ncpu >= 3 => Some(cpus[2]),
                "1" if ncpu >= 4 => Some(cpus[3]),
                _ => None,
            },
            "1fb70000.crypto" if ncpu >= 4 => Some(cpus[3]),
            "mt7996e" if ncpu >= 3 => Some(cpus[2]),
            "mt7996e-hif" if ncpu >= 4 => Some(cpus[3]),
            _ => None,
        };
        let cpu = match det_cpu {
            Some(c) => c,
            None => {
                let slot = if ncpu > first_shared {
                    first_shared + (extra % spare)
                } else {
                    extra % ncpu
                };
                extra += 1;
                cpus[slot % ncpu]
            }
        };
        actions.push(IrqPinAction {
            irq: item.irq,
            cpu,
            mask_hex: format!("{:08x}", 1u64 << cpu),
        });
    }
    actions
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut sysroot = std::env::var("NPU_SYSROOT").unwrap_or_default();
    let mut dry_run = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sysroot" => {
                i += 1;
                sysroot = args.get(i).ok_or("--sysroot requires path")?.clone();
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                println!("Usage: xr-box irq [--sysroot DIR] [--dry-run]");
                return Ok(());
            }
            "start" => {}
            other => return Err(format!("unknown irq option: {other}")),
        }
        i += 1;
    }

    let online_str = fs::read_to_string(sysroot_path(&sysroot, "/sys/devices/system/cpu/online"))
        .map_err(|e| format!("read online CPUs: {e}"))?;
    let intr_str = fs::read_to_string(sysroot_path(&sysroot, "/proc/interrupts"))
        .map_err(|e| format!("read /proc/interrupts: {e}"))?;

    let cpus = parse_online_cpus(&online_str);
    let irqs = parse_matching_irqs(&intr_str);
    let actions = plan_irq_affinity(&cpus, &irqs);

    for act in &actions {
        let aff_path = sysroot_path(&sysroot, &format!("/proc/irq/{}/smp_affinity", act.irq));
        if dry_run {
            println!("dry-run: irq {} -> cpu{} (mask {})", act.irq, act.cpu, act.mask_hex);
        } else if aff_path.exists() {
            let _ = fs::write(&aff_path, format!("{}\n", act.mask_hex));
            println!("irq {} pinned to cpu{}", act.irq, act.cpu);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qdma_and_wifi_irq_planning() {
        let cpus = parse_online_cpus("0-3");
        assert_eq!(cpus, vec![0, 1, 2, 3]);
        let intr = "\
 41:   100  0  0  0  GICv3  airoha_eth.0
 42:   100  0  0  0  GICv3  airoha_eth.4
 50:     5  0  0  0  GICv3  mt76-npu.0
 51:     5  0  0  0  GICv3  mt76-npu.1
 60:     2  0  0  0  GICv3  1fb70000.crypto
";
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched);
        assert_eq!(plan.len(), 5);
        assert_eq!((plan[0].irq, plan[0].cpu), (41, 0));
        assert_eq!((plan[1].irq, plan[1].cpu), (42, 1));
        assert_eq!((plan[2].irq, plan[2].cpu), (50, 2));
        assert_eq!((plan[3].irq, plan[3].cpu), (51, 3));
        assert_eq!((plan[4].irq, plan[4].cpu), (60, 3));
    }
}
