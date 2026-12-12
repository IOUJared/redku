//! Display backlight, mirroring `reconcileBacklight` in
//! `doctor/reconcile_hardware.go`: flag no backlight interface, a
//! missing brightnessctl, and a hybrid-GPU laptop with only a
//! firmware backlight. Detect-and-warn only.

use std::path::PathBuf;

pub(crate) fn reconcile_backlight(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let devs = backlight_devices();
    if devs.is_empty() {
        if !super::dgpu_panel::is_laptop() {
            return super::ok_res(redku_i18n::t(
                "no internal backlight (desktop or external display)",
            ));
        }
        return super::warn_res(redku_i18n::t(
            "no backlight interface found; display brightness cannot be set",
        ))
        .with_fix(redku_i18n::t(
            "on an ASUS AMD+NVIDIA laptop, try acpi_backlight=nvidia_wmi_ec; otherwise check the recommended acpi_backlight setting for this model",
        ));
    }
    if crate::sys::look_path("brightnessctl").is_none() {
        return super::warn_res(redku_i18n::t(
            "backlight present but brightnessctl is missing; brightness keys and idle-dim will not work",
        ))
        .with_fix((hooks.install_advice)(&["brightnessctl".to_string()]));
    }
    let gpus = gpu_drivers_loaded();
    if gpus.len() >= 2 && only_firmware_backlight(&devs) {
        let mut detail = redku_i18n::tf(
            "hybrid GPU (%s) with only a firmware backlight (%s); the panel may not dim",
            &[&gpus.join("+"), &devs.join(",")],
        );
        if nvidia_backlight_dead() {
            detail = redku_i18n::tf(
                "hybrid GPU (%s): the kernel reports the dGPU has no working backlight, and the firmware fallback (%s) does not dim the panel",
                &[&gpus.join("+"), &devs.join(",")],
            );
        }
        let mut fix = redku_i18n::t(
            "route the panel to the iGPU: set the BIOS GPU/MUX mode to Hybrid and reboot",
        )
        .to_string();
        let igpu_name = igpu_backlight_name(&gpus);
        if !igpu_name.is_empty() {
            fix.push_str(&redku_i18n::tf(", then %s appears", &[&igpu_name]));
        } else {
            fix.push_str(redku_i18n::t(" so the panel's native backlight appears"));
        }
        if crate::sys::look_path("supergfxctl").is_some() {
            fix.push_str(redku_i18n::t(
                "; on a supported ASUS laptop `supergfxctl -m Hybrid` switches it without a BIOS trip",
            ));
        }
        return super::note_res(detail).with_fix(fix);
    }
    if devs.len() > 1 {
        // More than one backlight means one of them is a phantom on
        // this hardware. Name the device every Redku writer targets
        // and each candidate's current level.
        let pick = backlight_pick();
        let pick = if pick.is_empty() {
            "-".to_string()
        } else {
            pick
        };
        return super::note_res(redku_i18n::tf(
            "backlight: %s; Redku writes to %s (%s)",
            &[&devs.join(", "), &pick, &backlight_levels(&devs)],
        ));
    }
    super::ok_res(redku_i18n::tf("backlight: %s", &[&devs.join(", ")]))
}

/// The device names under /sys/class/backlight.
pub(crate) fn backlight_devices() -> Vec<String> {
    backlight_devices_at("/sys/class/backlight")
}

pub(crate) fn backlight_devices_at(root: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

fn only_firmware_backlight(devs: &[String]) -> bool {
    !devs.is_empty()
        && devs.iter().all(|dev| {
            super::report::read_file_safe(&format!("/sys/class/backlight/{dev}/type")).trim()
                == "firmware"
        })
}

/// Loaded GPU kernel drivers, so a hybrid-GPU box is recognizable.
pub(crate) fn gpu_drivers_loaded() -> Vec<String> {
    ["amdgpu", "nvidia", "i915", "nouveau", "xe"]
        .iter()
        .filter(|module| crate::sys::exists(&format!("/sys/module/{module}")))
        .map(|module| module.to_string())
        .collect()
}

/// The native panel backlight the integrated GPU exposes once the
/// panel is routed to it: intel_backlight for an Intel iGPU
/// (i915/xe), amdgpu_bl0 for an AMD one. Intel wins when both are
/// present.
pub(crate) fn igpu_backlight_name(gpus: &[String]) -> String {
    if gpus.iter().any(|gpu| gpu == "i915" || gpu == "xe") {
        return "intel_backlight".to_string();
    }
    if gpus.iter().any(|gpu| gpu == "amdgpu") {
        return "amdgpu_bl0".to_string();
    }
    String::new()
}

/// The device every Redku brightness writer targets. Empty when the
/// helper is absent or cannot decide.
fn backlight_pick() -> String {
    crate::sys::run_out("redku-hw-backlight", &[])
        .map(|out| out.trim().to_string())
        .unwrap_or_default()
}

/// "name cur/max" per device from sysfs.
pub(crate) fn backlight_levels(devs: &[String]) -> String {
    backlight_levels_at("/sys/class/backlight", devs)
}

pub(crate) fn backlight_levels_at(root: &str, devs: &[String]) -> String {
    devs.iter()
        .map(|dev| {
            let read = |attr: &str| -> String {
                std::fs::read_to_string(PathBuf::from(root).join(dev).join(attr))
                    .map(|body| body.trim().to_string())
                    .unwrap_or_else(|_| "?".to_string())
            };
            format!("{dev} {}/{}", read("brightness"), read("max_brightness"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The kernel's own tell that the dGPU has no usable backlight and
/// fell back to the often-broken ACPI/EC interface.
pub(crate) fn nvidia_backlight_dead() -> bool {
    nvidia_backlight_dead_from(&kernel_log_output())
}

fn kernel_log_output() -> String {
    if crate::sys::look_path("journalctl").is_some() {
        super::report::capture_out("journalctl", &["-k", "-b", "--no-pager"])
    } else {
        super::report::capture_out("dmesg", &[])
    }
}

pub(crate) fn nvidia_backlight_dead_from(log: &str) -> bool {
    log.to_lowercase().contains("no nvidia native backlight")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn igpu_backlight_name_cases() {
        assert_eq!(
            igpu_backlight_name(&["i915".to_string(), "nvidia".to_string()]),
            "intel_backlight"
        );
        assert_eq!(igpu_backlight_name(&["xe".to_string()]), "intel_backlight");
        assert_eq!(
            igpu_backlight_name(&["amdgpu".to_string(), "nvidia".to_string()]),
            "amdgpu_bl0"
        );
        assert_eq!(igpu_backlight_name(&["nvidia".to_string()]), "");
        // Intel wins when both are present.
        assert_eq!(
            igpu_backlight_name(&["amdgpu".to_string(), "i915".to_string()]),
            "intel_backlight"
        );
    }

    #[test]
    fn nvidia_backlight_dead_from_cases() {
        assert!(nvidia_backlight_dead_from(
            "amdgpu: No NVIDIA native backlight available\n"
        ));
        assert!(!nvidia_backlight_dead_from("all good\n"));
    }

    #[test]
    fn backlight_levels_fixture() {
        let root = crate::sys::testenv::temp_dir("backlight-sys");
        for (dev, cur, max) in [
            ("intel_backlight", "50", "100"),
            ("acpi_video0", "31", "31"),
        ] {
            let dir = root.join(dev);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("brightness"), format!("{cur}\n")).unwrap();
            std::fs::write(dir.join("max_brightness"), format!("{max}\n")).unwrap();
        }
        let got = backlight_levels_at(
            &root.to_string_lossy(),
            &["intel_backlight".to_string(), "acpi_video0".to_string()],
        );
        assert_eq!(got, "intel_backlight 50/100, acpi_video0 31/31");
        let missing = backlight_levels_at(&root.to_string_lossy(), &["gone".to_string()]);
        assert_eq!(missing, "gone ?/?");
    }
}
