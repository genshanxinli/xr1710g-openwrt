//! `xr-box irq` — pure-Rust replacement for `etc/init.d/qdma-irq-affinity`.
//!
//! Unified 4×A53 IRQ topology (Wave 9 M4):
//!   CPU0: airoha_eth.0 (QDMA0 RX bank0), airoha_eth.2, airoha_eth.6
//!   CPU1: airoha_eth.4 (QDMA1 RX bank0), mt76-npu.0
//!   CPU2: 1fc00000.pcie exclusively (carries mt7996e MSI)
//!   CPU3: airoha_eth.1/.5 (TX bank1/SOE), airoha_eth.3/.7, mt76-npu.1,
//!         1fc40000.pcie, airoha-soe
//!
//! PCIe MSI domains marked `MSI_FLAG_NO_AFFINITY` cannot be pinned directly;
//! mirroring kernel patch 992-35, their parent PCIe host IRQ is pinned instead
//! so an `mt7996e` MSI never silently stays on CPU0.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::common::sysroot_path;

const QDMA_IRQ_NAME: &str = "airoha_eth";
const OTHER_IRQ_NAMES: &[&str] = &[
    "mt76-npu",
    "mt7996e-hif",
    "mt7996e",
    "airoha-soe",
    "1fc00000.pcie",
    "1fc40000.pcie",
];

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

/// PCIe MSI topology collected from sysfs/procfs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsiTopology {
    /// MSI IRQ number -> PCI device name (e.g. `0000:01:00.0`).
    pub devices_by_msi_irq: BTreeMap<u32, String>,
    /// PCI device names whose MSI IRQ affinity write is rejected.
    pub unmovable_devs: BTreeSet<String>,
    /// PCI device name -> parent PCIe host IRQ number.
    pub parent_irq_by_dev: BTreeMap<String, u32>,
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

#[allow(dead_code)]
pub fn qdma_bank0(suffix: &str) -> Option<u32> {
    let clean = suffix.trim_start_matches('.');
    let idx: u32 = clean.parse().ok()?;
    if idx % 4 == 0 {
        Some(idx / 4)
    } else {
        None
    }
}

fn qdma_target_index(suffix: &str) -> Option<usize> {
    match suffix.trim_start_matches('.') {
        "0" => Some(0),
        "1" => Some(3),
        "2" => Some(0),
        "3" => Some(3),
        "4" => Some(1),
        "5" => Some(3),
        "6" => Some(0),
        "7" => Some(3),
        _ => None,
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

/// Enumerate `/sys/bus/pci/devices/*/msi_irqs/*` into `irq -> device name`.
pub fn msi_functions(sysroot: &str) -> BTreeMap<u32, String> {
    let base = sysroot_path(sysroot, "/sys/bus/pci/devices");
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(&base) else {
        return map;
    };
    let mut devices: Vec<_> = entries.flatten().collect();
    devices.sort_by_key(|e| e.file_name());
    for entry in devices {
        let dev = entry.file_name().to_string_lossy().into_owned();
        let msi_dir = entry.path().join("msi_irqs");
        let Ok(irqs) = fs::read_dir(&msi_dir) else {
            continue;
        };
        let mut irq_numbers: Vec<u32> = irqs
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
            .collect();
        irq_numbers.sort_unstable();
        for irq in irq_numbers {
            map.entry(irq).or_insert_with(|| dev.clone());
        }
    }
    map
}

/// Read-only classification of PCIe MSI functions whose affinity must be
/// redirected to the parent PCIe host IRQ (kernel patch 992-35 keeps the MSI
/// domain NO_AFFINITY and exposes the parent host SPI for pinning).
///
/// This only inspects sysfs/procfs and never writes `smp_affinity`, so it is
/// safe for `--dry-run` and does not require root-only chmod tricks in tests.
pub fn unmovable_msi_functions(sysroot: &str) -> Vec<String> {
    let msi = msi_functions(sysroot);
    let mut first_irq_by_dev: BTreeMap<String, u32> = BTreeMap::new();
    for (irq, dev) in &msi {
        first_irq_by_dev.entry(dev.clone()).or_insert(*irq);
    }
    let mut unmovable = Vec::new();
    for (dev, irq) in first_irq_by_dev {
        let aff = sysroot_path(sysroot, &format!("/proc/irq/{irq}/smp_affinity"));
        if !aff.exists() {
            continue;
        }
        if parent_pcie_irq(sysroot, &dev).is_some() {
            unmovable.push(dev);
        }
    }
    unmovable
}

/// Extract the PCIe host bridge name from a resolved sysfs PCI device path,
/// e.g. `.../1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0`.
pub fn parent_pcie_bridge_name(real_path: &str) -> Option<String> {
    let comps: Vec<&str> = Path::new(real_path)
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    for (idx, comp) in comps.iter().enumerate() {
        if comp.starts_with("pci") && comp.contains(':') && idx > 0 {
            return Some(comps[idx - 1].to_string());
        }
    }
    None
}

/// Parse the parent PCIe host IRQ from `/proc/interrupts` text.
pub fn parse_parent_pcie_irq(interrupts_text: &str, bridge: &str) -> Option<u32> {
    for line in interrupts_text.lines() {
        let trimmed = line.trim_start();
        let Some((irq_part, _)) = trimmed.split_once(':') else {
            continue;
        };
        let Ok(irq) = irq_part.trim().parse::<u32>() else {
            continue;
        };
        let last = trimmed.split_whitespace().last().unwrap_or("");
        if last.eq_ignore_ascii_case(bridge) {
            return Some(irq);
        }
    }
    None
}

/// Resolve the parent PCIe host IRQ for a PCI device (name or sysfs path).
pub fn parent_pcie_irq(sysroot: &str, dev: &str) -> Option<u32> {
    let dev_path = if dev.contains('/') {
        Path::new(dev).to_path_buf()
    } else {
        sysroot_path(sysroot, &format!("/sys/bus/pci/devices/{dev}"))
    };
    let real = fs::canonicalize(&dev_path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| dev_path.to_string_lossy().into_owned());
    let bridge = parent_pcie_bridge_name(&real)?;
    let interrupts = fs::read_to_string(sysroot_path(sysroot, "/proc/interrupts")).ok()?;
    parse_parent_pcie_irq(&interrupts, &bridge)
}

fn cpu_at(cpus: &[u32], idx: usize) -> Option<u32> {
    cpus.get(idx).copied()
}

enum Decision {
    Pin { target_irq: u32, cpu: u32 },
    Skip,
    Fallback,
}

fn decision_for(
    cpus: &[u32],
    item: &MatchedIrq,
    topology: &MsiTopology,
) -> Decision {
    let pin_idx = |idx: usize| -> Decision {
        match cpu_at(cpus, idx) {
            Some(cpu) => Decision::Pin {
                target_irq: item.irq,
                cpu,
            },
            None => Decision::Fallback,
        }
    };

    match item.name.as_str() {
        "airoha_eth" => match qdma_target_index(&item.suffix) {
            Some(idx) => pin_idx(idx),
            None => Decision::Fallback,
        },
        "mt76-npu" => match item.suffix.trim_start_matches('.') {
            "0" => pin_idx(1),
            "1" => pin_idx(3),
            _ => Decision::Fallback,
        },
        "airoha-soe" => pin_idx(3),
        "1fc00000.pcie" => pin_idx(2),
        "1fc40000.pcie" => pin_idx(3),
        "mt7996e" | "mt7996e-hif" => {
            let dev = topology.devices_by_msi_irq.get(&item.irq).cloned();
            let target_idx = match dev.as_deref() {
                Some(d) if d.starts_with("0001:") => return Decision::Skip,
                Some(d) if d.starts_with("0002:") => 3,
                Some(d) if d.starts_with("0000:") => 2,
                _ if item.name == "mt7996e-hif" => 3,
                _ => 2,
            };
            let Some(cpu) = cpu_at(cpus, target_idx) else {
                return Decision::Fallback;
            };
            if let Some(d) = dev {
                if topology.unmovable_devs.contains(&d) {
                    let Some(parent) = topology.parent_irq_by_dev.get(&d).copied() else {
                        return Decision::Skip;
                    };
                    return Decision::Pin {
                        target_irq: parent,
                        cpu,
                    };
                }
            }
            Decision::Pin {
                target_irq: item.irq,
                cpu,
            }
        }
        _ => Decision::Fallback,
    }
}

pub fn plan_irq_affinity(
    cpus: &[u32],
    irqs: &[MatchedIrq],
    topology: &MsiTopology,
) -> Vec<IrqPinAction> {
    if cpus.is_empty() {
        return Vec::new();
    }
    let ncpu = cpus.len();
    // CPU2 is reserved exclusively for 1fc00000.pcie; keep round-robin fallback
    // off it whenever at least three CPUs are online.
    let fallback: Vec<u32> = cpus
        .iter()
        .enumerate()
        .filter(|(idx, _)| ncpu < 3 || *idx != 2)
        .map(|(_, cpu)| *cpu)
        .collect();
    let mut actions: Vec<IrqPinAction> = Vec::new();
    let mut extra = 0usize;

    for item in irqs {
        let decision = decision_for(cpus, item, topology);
        let cpu = match decision {
            Decision::Pin { target_irq, cpu } => {
                if actions.iter().any(|a| a.irq == target_irq) {
                    continue;
                }
                actions.push(IrqPinAction {
                    irq: target_irq,
                    cpu,
                    mask_hex: format!("{:08x}", 1u64 << cpu),
                });
                continue;
            }
            Decision::Skip => continue,
            Decision::Fallback => {
                if fallback.is_empty() {
                    cpus[extra % ncpu]
                } else {
                    let cpu = fallback[extra % fallback.len()];
                    extra += 1;
                    cpu
                }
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

    let mut topology = MsiTopology {
        devices_by_msi_irq: msi_functions(&sysroot),
        ..Default::default()
    };
    for dev in unmovable_msi_functions(&sysroot) {
        if let Some(parent) = parent_pcie_irq(&sysroot, &dev) {
            topology.parent_irq_by_dev.insert(dev.clone(), parent);
        }
        topology.unmovable_devs.insert(dev);
    }

    let cpus = parse_online_cpus(&online_str);
    let irqs = parse_matching_irqs(&intr_str);
    let actions = plan_irq_affinity(&cpus, &irqs, &topology);

    for act in &actions {
        let aff_path = sysroot_path(&sysroot, &format!("/proc/irq/{}/smp_affinity", act.irq));
        if dry_run {
            println!("dry-run: irq {} -> cpu{} (mask {})", act.irq, act.cpu, act.mask_hex);
        } else if aff_path.exists() {
            fs::write(&aff_path, format!("{}\n", act.mask_hex))
                .map_err(|e| format!("write {}: {e}", aff_path.display()))?;
            println!("irq {} pinned to cpu{}", act.irq, act.cpu);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn cpus_0_3() -> Vec<u32> {
        vec![0, 1, 2, 3]
    }

    fn plan_map(plan: &[IrqPinAction]) -> BTreeMap<u32, u32> {
        plan.iter().map(|a| (a.irq, a.cpu)).collect()
    }

    #[test]
    fn qdma_and_wifi_irq_planning_matches_unified_topology() {
        let cpus = parse_online_cpus("0-3");
        assert_eq!(cpus, cpus_0_3());
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 16:     0  0       0  0  GICv3  1fc40000.pcie
 40:  7087  0       0  0  GICv3  airoha_eth.0
 41:     0  0       0  0  GICv3  airoha_eth.1
 42:     0  0       0  0  GICv3  airoha_eth.2
 43:     0  0       0  0  GICv3  airoha_eth.3
 44: 34219  0       0  0  GICv3  airoha_eth.4
 45:     0  0       0  0  GICv3  airoha_eth.5
 46:     0  0       0  0  GICv3  airoha_eth.6
 47:     0  0       0  0  GICv3  airoha_eth.7
 50:     0  0       0  0  GICv3  mt76-npu.0
 51:     0  0       0  0  GICv3  mt76-npu.1
 31:     0  0       0  0  GICv3  airoha-soe
 60:     0  0       0  0  GICv3  1fb70000.crypto
";
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &MsiTopology::default());
        let m = plan_map(&plan);
        assert_eq!(m.get(&40), Some(&0));
        assert_eq!(m.get(&41), Some(&3));
        assert_eq!(m.get(&42), Some(&0));
        assert_eq!(m.get(&43), Some(&3));
        assert_eq!(m.get(&44), Some(&1));
        assert_eq!(m.get(&45), Some(&3));
        assert_eq!(m.get(&46), Some(&0));
        assert_eq!(m.get(&47), Some(&3));
        assert_eq!(m.get(&15), Some(&2));
        assert_eq!(m.get(&16), Some(&3));
        assert_eq!(m.get(&50), Some(&1));
        assert_eq!(m.get(&51), Some(&3));
        assert_eq!(m.get(&31), Some(&3));
        assert!(!m.contains_key(&60), "disabled 1fb70000.crypto must not be matched");
        for (irq, cpu) in m {
            if cpu == 2 {
                assert_eq!(irq, 15, "CPU2 must be exclusive to 1fc00000.pcie");
            }
        }
    }

    #[test]
    fn mt7996e_msi_migrates_parent_pcie_irq_and_never_stays_on_cpu0() {
        let cpus = cpus_0_3();
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 55:   672  0  799458  0  GICv3  mt7996e
";
        let mut topology = MsiTopology::default();
        topology
            .devices_by_msi_irq
            .insert(55, "0000:01:00.0".to_string());
        topology.unmovable_devs.insert("0000:01:00.0".to_string());
        topology.parent_irq_by_dev.insert("0000:01:00.0".to_string(), 15);
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &topology);
        let m = plan_map(&plan);
        assert_eq!(m.get(&15), Some(&2));
        assert!(!m.contains_key(&55), "unmovable MSI must not be pinned directly");
        assert_ne!(m.get(&15), Some(&0));
    }

    #[test]
    fn mt7996e_parent_is_pinned_even_without_parent_line_in_interrupts() {
        let cpus = cpus_0_3();
        let intr = " 55:   672  0  799458  0  GICv3  mt7996e\n";
        let mut topology = MsiTopology::default();
        topology
            .devices_by_msi_irq
            .insert(55, "0000:01:00.0".to_string());
        topology.unmovable_devs.insert("0000:01:00.0".to_string());
        topology.parent_irq_by_dev.insert("0000:01:00.0".to_string(), 15);
        let matched = parse_matching_irqs(intr);
        let plan = plan_irq_affinity(&cpus, &matched, &topology);
        assert_eq!(plan_map(&plan).get(&15), Some(&2));
    }

    #[test]
    fn bridge_name_and_parent_irq_parsing() {
        let path = "/sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0";
        assert_eq!(parent_pcie_bridge_name(path).as_deref(), Some("1fc00000.pcie"));
        let intr = "\
 15:   686  0  801631  0  GICv3  1fc00000.pcie
 55:   672  0  799458  0  GICv3  mt7996e
";
        assert_eq!(parse_parent_pcie_irq(intr, "1fc00000.pcie"), Some(15));
        assert_eq!(parse_parent_pcie_irq(intr, "1fc40000.pcie"), None);
    }

    #[test]
    fn parent_pcie_irq_resolves_from_sysroot_fixture() {
        let tmp = std::env::temp_dir().join(format!("xr-irq-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let real_dev = tmp.join("sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0");
        fs::create_dir_all(&real_dev).unwrap();
        let dev_link = tmp.join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(dev_link.parent().unwrap()).unwrap();
        symlink(&real_dev, &dev_link).unwrap();
        fs::create_dir_all(tmp.join("proc")).unwrap();
        fs::write(
            tmp.join("proc/interrupts"),
            " 15:   686  0  801631  0  GICv3  1fc00000.pcie\n 55:   672  0  799458  0  GICv3  mt7996e\n",
        )
        .unwrap();
        let sr = tmp.to_str().unwrap();
        assert_eq!(parent_pcie_irq(sr, "0000:01:00.0"), Some(15));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn msi_functions_enumerates_devices() {
        let tmp = std::env::temp_dir().join(format!("xr-msi-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("sys/bus/pci/devices/0000:01:00.0/msi_irqs")).unwrap();
        fs::write(tmp.join("sys/bus/pci/devices/0000:01:00.0/msi_irqs/55"), "").unwrap();
        let map = msi_functions(tmp.to_str().unwrap());
        assert_eq!(map.get(&55).map(String::as_str), Some("0000:01:00.0"));
        let _ = fs::remove_dir_all(&tmp);
    }

    fn build_irq_fixture(tmp: &std::path::Path) {
        fs::create_dir_all(tmp.join("sys/devices/system/cpu")).unwrap();
        fs::write(tmp.join("sys/devices/system/cpu/online"), "0-3\n").unwrap();
        let real_dev = tmp.join(
            "sys/devices/platform/soc/1fc00000.pcie/pci0000:00/0000:00:00.0/0000:01:00.0",
        );
        fs::create_dir_all(&real_dev).unwrap();
        let dev_link = tmp.join("sys/bus/pci/devices/0000:01:00.0");
        fs::create_dir_all(dev_link.parent().unwrap()).unwrap();
        symlink(&real_dev, &dev_link).unwrap();
        fs::create_dir_all(real_dev.join("msi_irqs")).unwrap();
        fs::write(real_dev.join("msi_irqs/55"), "").unwrap();
        fs::create_dir_all(tmp.join("proc/irq/15")).unwrap();
        fs::write(tmp.join("proc/irq/15/smp_affinity"), "0000000f\n").unwrap();
        fs::create_dir_all(tmp.join("proc/irq/55")).unwrap();
        fs::write(tmp.join("proc/irq/55/smp_affinity"), "0000000f\n").unwrap();
        fs::write(
            tmp.join("proc/interrupts"),
            " 15:   686  0  801631  0  GICv3  1fc00000.pcie\n 55:   672  0  799458  0  GICv3  mt7996e\n",
        )
        .unwrap();
    }

    #[test]
    fn unmovable_msi_detection_is_read_only() {
        let tmp = std::env::temp_dir().join(format!("xr-irq-ro-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_irq_fixture(&tmp);
        let sr = tmp.to_str().unwrap();
        let before = fs::read_to_string(tmp.join("proc/irq/55/smp_affinity")).unwrap();
        let devs = unmovable_msi_functions(sr);
        assert_eq!(devs, vec!["0000:01:00.0".to_string()]);
        let after = fs::read_to_string(tmp.join("proc/irq/55/smp_affinity")).unwrap();
        assert_eq!(before, after, "read-only detection must not rewrite smp_affinity");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dry_run_does_not_modify_affinity_files() {
        let tmp = std::env::temp_dir().join(format!("xr-irq-dry-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        build_irq_fixture(&tmp);
        let before15 = fs::read_to_string(tmp.join("proc/irq/15/smp_affinity")).unwrap();
        let before55 = fs::read_to_string(tmp.join("proc/irq/55/smp_affinity")).unwrap();
        run(&[
            "--sysroot".into(),
            tmp.to_str().unwrap().into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(fs::read_to_string(tmp.join("proc/irq/15/smp_affinity")).unwrap(), before15);
        assert_eq!(fs::read_to_string(tmp.join("proc/irq/55/smp_affinity")).unwrap(), before55);
        let _ = fs::remove_dir_all(&tmp);
    }
}
