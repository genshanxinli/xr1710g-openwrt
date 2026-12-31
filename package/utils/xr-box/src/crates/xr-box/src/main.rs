#![forbid(unsafe_code)]

mod abi;
mod ai_qos;
mod bpf_maps;
mod common;
mod ctl;
mod dae_guard;
mod fan;
mod hotplug;
mod irq;
mod micro_ml;
mod netlink_qos;
mod nl80211;
mod npud;
mod pcs;
mod plugin;
mod pmu;
mod profile;
mod soe_ipsec;
mod transport;
mod wifi_rf;

use std::env;
use std::path::Path;
use std::process::ExitCode;

fn applet_from_argv0(argv0: &str) -> Option<&'static str> {
    let base = Path::new(argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(argv0);
    match base {
        "npu-moonshot-ctl" | "xr-ctl" => Some("ctl"),
        "xr-npud" | "npud" => Some("npud"),
        "npu-moonshot-dae-guard" | "xr-dae-guard" => Some("dae-guard"),
        "npu-moonshot-soe-ipsec" | "xr-soe-ipsec" => Some("soe-ipsec"),
        "qdma-irq-affinity" | "xr-irq" => Some("irq"),
        "pcs-carrier-recover" | "xr-pcs" => Some("pcs"),
        "airoha-fan-monitor" | "airoha_fan" | "xr-fan" => Some("fan"),
        "xr-hotplug" => Some("hotplug"),
        "xr-ai-qos" => Some("ai-qos"),
        "xr-plugin" => Some("plugin"),
        "xr-pmu" => Some("pmu"),
        "xr-profile" => Some("profile"),
        "xr-wifi-rf" => Some("wifi-rf"),
        _ => None,
    }
}

fn dispatch(applet: &str, args: &[String]) -> Result<(), String> {
    match applet {
        "ctl" => ctl::run(args),
        "npud" => npud::run(args),
        "dae-guard" => dae_guard::run(args),
        "soe-ipsec" => soe_ipsec::run(args),
        "irq" => irq::run(args),
        "pcs" => pcs::run(args),
        "fan" => fan::run(args),
        "hotplug" => hotplug::run(args),
        "ai-qos" => ai_qos::run(args),
        "plugin" => plugin::run(args),
        "pmu" => pmu::run(args),
        "profile" => profile::run(args),
        "version" | "--version" | "-V" => {
            println!(
                "xr-box 0.1.0 (XR1710G Wave 9 M4, ABI v{}, forbid(unsafe_code))",
                abi::CTL_ABI_VERSION
            );
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!(
                "xr-box 0.1.0 — XR1710G multi-call pure-Rust userspace binary\n\
                 Applets (via symlink argv[0] or subcommand):\n\
                   ctl        (npu-moonshot-ctl)\n\
                   npud       (xr-npud [--ai-qos])\n\
                   ai-qos     (xr-ai-qos <daemon|status|replay|self-test>)\n\
                   dae-guard  (npu-moonshot-dae-guard)\n\
                   soe-ipsec  (npu-moonshot-soe-ipsec)\n\
                   irq        (qdma-irq-affinity)\n\
                   pcs        (pcs-carrier-recover)\n\
                   fan        (airoha_fan / airoha-fan-monitor)\n\
                   hotplug    (etc/hotplug.d unified 10-script handler)\n\
                   plugin     (xr-plugin <status|check>)\n\
                   pmu        (xr-pmu <audit|status> [--duration <1..30>] [--json])\n\
                   profile    (xr-profile <status|plan|ultra-idle-eval|audit|switch|watch-events>)\n\
                   wifi-rf    (xr-wifi-rf <status|guard|bfrp-hook|mesh-sync|survey-analyze|survey-capture>)"
            );
            Ok(())
        }
        other => {
            let name = other.split('=').next().unwrap_or(other);
            Err(format!("unknown applet '{name}'; run 'xr-box --help'"))
        }
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = env::args().collect();
    let argv0 = raw.first().map(|s| s.as_str()).unwrap_or("xr-box");

    let res: Result<ExitCode, String> = if let Some(applet) = applet_from_argv0(argv0) {
        if applet == "wifi-rf" {
            wifi_rf::run_exit(&raw[1..])
        } else {
            dispatch(applet, &raw[1..]).map(|()| ExitCode::SUCCESS)
        }
    } else if let Some(sub) = raw.get(1) {
        if sub == "wifi-rf" {
            wifi_rf::run_exit(&raw[2..])
        } else {
            dispatch(sub.as_str(), &raw[2..]).map(|()| ExitCode::SUCCESS)
        }
    } else {
        dispatch("help", &[]).map(|()| ExitCode::SUCCESS)
    };

    match res {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xr-box: error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv0_symlink_resolution() {
        assert_eq!(applet_from_argv0("/usr/sbin/npu-moonshot-ctl"), Some("ctl"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-npud"), Some("npud"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-ai-qos"), Some("ai-qos"));
        assert_eq!(applet_from_argv0("/usr/sbin/npu-moonshot-dae-guard"), Some("dae-guard"));
        assert_eq!(applet_from_argv0("/usr/sbin/npu-moonshot-soe-ipsec"), Some("soe-ipsec"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-irq"), Some("irq"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-pcs"), Some("pcs"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-fan"), Some("fan"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-hotplug"), Some("hotplug"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-plugin"), Some("plugin"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-pmu"), Some("pmu"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-profile"), Some("profile"));
        assert_eq!(applet_from_argv0("/usr/sbin/xr-wifi-rf"), Some("wifi-rf"));
        assert_eq!(applet_from_argv0("/usr/bin/xr-box"), None);
    }
}
