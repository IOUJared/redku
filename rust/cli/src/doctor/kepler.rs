//! NVIDIA hardware reconcilers shared helpers, mirroring the
//! NVIDIA sections of `doctor/reconcile_hardware.go`: Kepler GPUs
//! paired with the incompatible 580xx driver, and the package
//! manager / init system fallbacks the NVIDIA checks share.

/// The host package manager, falling back to pacman when it cannot
/// be determined (Go's `nvidiaPackageManager`).
pub(crate) fn nvidia_package_manager(hooks: &super::Hooks) -> String {
    (hooks.package_manager)().unwrap_or_else(|_| "pacman".to_string())
}

/// The host init system, falling back to systemd (Go's
/// `nvidiaInitSystem`).
pub(crate) fn nvidia_init_system(hooks: &super::Hooks) -> String {
    (hooks.init_system)().unwrap_or_else(|_| "systemd".to_string())
}

/// Whether a package is installed, through the NVIDIA seam (Go's
/// `nvidiaPackageInstalled`): pacman answers through pacman itself,
/// other managers through the host lane.
pub(crate) fn nvidia_package_installed(hooks: &super::Hooks, name: &str) -> bool {
    (hooks.nvidia_package_installed)(name)
}

pub(crate) fn any_nvidia_package_installed(hooks: &super::Hooks, names: &[&str]) -> bool {
    names
        .iter()
        .any(|name| nvidia_package_installed(hooks, name))
}

/// The 580xx driver package name for this host's manager.
pub(crate) fn nvidia580_package(hooks: &super::Hooks) -> &'static str {
    match nvidia_package_manager(hooks).as_str() {
        "dnf" => "akmod-nvidia",
        "xbps" => "nvidia580",
        _ => "nvidia-580xx-dkms",
    }
}

pub(crate) fn kepler580_removal_args() -> Vec<&'static str> {
    vec!["pacman", "-R", "--noconfirm", "nvidia-580xx-dkms"]
}

/// Removes the 580xx driver package through the host lane (sudo
/// pacman on Arch, the host package verb elsewhere).
pub(crate) fn nvidia_remove_package(hooks: &super::Hooks, name: &str) -> Result<(), String> {
    if nvidia_package_manager(hooks) != "pacman" {
        let code = (hooks.package_remove)(&[name.to_string()]);
        if code != super::EXIT_OK {
            return Err(format!("package removal exited {code}"));
        }
        return Ok(());
    }
    crate::sys::sudo(&kepler580_removal_args())
}

// ---- Kepler recovery -------------------------------------------------------

pub(crate) fn kepler_gpu_present(hooks: &super::Hooks) -> bool {
    let pci = (hooks.nvidia_pci_output)().to_lowercase();
    pci.contains("nvidia") && pci.contains("gk")
}

pub(crate) fn reconcile_kepler_nvidia(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if nvidia_package_manager(hooks) == "dnf" {
        if kepler_gpu_present(hooks) {
            return super::note_res(redku_i18n::t(
                "Fedora keeps Nouveau active for this Kepler GPU; proprietary NVIDIA driver changes are left to the user",
            ));
        }
        return super::ok_res(redku_i18n::t("no Kepler NVIDIA GPU detected"));
    }
    let pkg = nvidia580_package(hooks);
    if !kepler_gpu_present(hooks) || !nvidia_package_installed(hooks, pkg) {
        return super::ok_res(redku_i18n::t(
            "no incompatible 580xx driver on Kepler hardware",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "Kepler hardware has %s, which cannot bind this GPU and leaves Nouveau blacklisted",
            &[&pkg],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor  (removes 580xx and restores Nouveau)",
        ));
    }
    if let Err(err) = (hooks.remove_kepler580)(pkg) {
        let remedy = if nvidia_package_manager(hooks) == "xbps" {
            "sudo xbps-remove -y nvidia580".to_string()
        } else {
            "sudo pacman -R --noconfirm nvidia-580xx-dkms".to_string()
        };
        return super::fail_res(redku_i18n::tf(
            "could not remove incompatible %s: %v",
            &[&pkg, &err],
        ))
        .with_fix(remedy);
    }
    if let Err(err) = (hooks.restore_nouveau_config)() {
        if nvidia_package_manager(hooks) != "xbps" {
            return super::fail_res(redku_i18n::tf(
                "removed 580xx but could not restore Nouveau: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "sudo rm /etc/modprobe.d/nvidia.conf /etc/mkinitcpio.conf.d/nvidia.conf",
            ));
        }
        let (modprobe, initramfs) = crate::doctor::nvidia_modeset::nvidia_config_paths(hooks);
        return super::fail_res(redku_i18n::tf(
            "removed 580xx but could not restore Nouveau: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::tf(
            "restore Nouveau in %s and %s",
            &[&modprobe, &initramfs],
        ));
    }
    if let Err(err) = (hooks.rebuild_kepler_nouveau)() {
        return super::warn_res(redku_i18n::tf(
            "restored Nouveau, but the initramfs rebuild failed: %v",
            &[&err],
        ))
        .with_fix(crate::doctor::nvidia_modeset::nvidia_initramfs_advice(
            hooks,
        ));
    }
    super::fixed_res(redku_i18n::t(
        "removed unsupported 580xx from Kepler hardware and restored Nouveau for the next boot",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn kepler_hooks(manager: &str, pci: &str, pkg_installed: bool) -> super::super::Hooks {
        let expected_pkg = match manager {
            "dnf" => "akmod-nvidia",
            "xbps" => "nvidia580",
            _ => "nvidia-580xx-dkms",
        }
        .to_string();
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            nvidia_pci_output: Rc::new({
                let pci = pci.to_string();
                move || pci.clone()
            }),
            nvidia_package_installed: Rc::new(move |name: &str| {
                name == expected_pkg && pkg_installed
            }),
            remove_kepler580: Rc::new(|_| Ok(())),
            restore_nouveau_config: Rc::new(|| Ok(())),
            rebuild_kepler_nouveau: Rc::new(|| Ok(())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn kepler_cases() {
        // No Kepler GPU: quiet.
        let hooks = kepler_hooks("pacman", "Intel UHD\n", true);
        let result = reconcile_kepler_nvidia(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Kepler + 580xx present: check-only would-fix, apply fixes.
        let hooks = kepler_hooks("pacman", "NVIDIA GK210GL\n", true);
        let result = reconcile_kepler_nvidia(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_kepler_nvidia(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");

        // Fedora keeps Nouveau: note, never touches the driver.
        let hooks = kepler_hooks("dnf", "NVIDIA GK210GL\n", true);
        let result = reconcile_kepler_nvidia(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("Nouveau"), "{result:?}");
    }
}
