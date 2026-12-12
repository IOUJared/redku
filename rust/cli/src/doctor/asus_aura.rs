//! The ASUS Aura keyboard provider, mirroring
//! `doctor/reconcile_asus_aura.go`: install asusctl once (unless
//! the user removed it, or TLP conflicts), then start asusd.

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AsusAuraStatus {
    pub supported: bool,
    pub installed: bool,
    pub tlp: bool,
    pub running: bool,
}

/// Probes the live box: the hardware helper decides support, the
/// package lane answers installed/TLP, the service lane running.
pub(crate) fn probe_asus_aura_status(hooks: &super::Hooks) -> AsusAuraStatus {
    let supported = crate::sys::run_quiet("redku-hw-asus-aura", &[]).is_ok();
    if !supported {
        return AsusAuraStatus::default();
    }
    AsusAuraStatus {
        supported,
        installed: (hooks.package_installed)("asusctl"),
        tlp: (hooks.package_installed)("tlp"),
        running: (hooks.service)(&["--system", "is-active", "asusd"]) == super::EXIT_OK,
    }
}

pub(crate) fn asus_provider_available(hooks: &super::Hooks) -> bool {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "pacman" => true,
        Ok(_) => (hooks.package_availability)("asusctl") == super::EXIT_OK,
        Err(_) => false,
    }
}

pub(crate) fn install_asus_aura(hooks: &super::Hooks) -> Result<(), String> {
    let code = (hooks.package_install)(&["asusctl".to_string()]);
    if code != super::EXIT_OK {
        return Err(format!("package install exited {code}"));
    }
    Ok(())
}

pub(crate) fn start_asus_aura(hooks: &super::Hooks) -> Result<(), String> {
    let code = (hooks.service)(&["--system", "start", "asusd"]);
    if code != super::EXIT_OK {
        return Err(format!("service start exited {code}"));
    }
    Ok(())
}

pub(crate) fn asus_service_advice(hooks: &super::Hooks) -> String {
    if (hooks.init_system)()
        .map(|init| init == "systemd")
        .unwrap_or(false)
    {
        "sudo systemctl start asusd.service".to_string()
    } else {
        "sudo redku-host svc --system start asusd".to_string()
    }
}

pub(crate) fn reconcile_asus_aura(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let st = (hooks.asus_aura_status)();
    if !st.supported {
        return super::ok_res(redku_i18n::t(
            "this machine has no supported ASUS Aura laptop controller",
        ));
    }
    if !st.installed && !(hooks.asus_provider_available)() {
        return super::note_res(redku_i18n::t(
            "ASUS Aura keyboard provider is not packaged for this system",
        ))
        .with_fix((hooks.install_advice)(&["asusctl".to_string()]));
    }
    if !st.installed && st.tlp {
        return super::warn_res(redku_i18n::t(
            "ASUS Aura keyboard support needs asusctl, which conflicts with the installed TLP power stack",
        ))
        .with_fix(redku_i18n::t(
            "choose TLP or ASUS Aura control; remove TLP before installing asusctl",
        ));
    }
    if !st.installed {
        if super::provision::removed_by_user(hooks, "asusctl") {
            return super::ok_res(redku_i18n::t(
                "asusctl was removed by hand; leaving the Aura keyboard unmanaged",
            ));
        }
        if check_only {
            return super::would_res(redku_i18n::t("ASUS Aura keyboard provider is missing"))
                .with_fix(redku_i18n::t(
                    "redku doctor installs asusctl and starts asusd",
                ));
        }
        if let Err(err) = (hooks.install_asus_aura)() {
            return super::fail_res(redku_i18n::tf(
                "could not install the ASUS Aura provider: %v",
                &[&err],
            ))
            .with_fix((hooks.install_advice)(&["asusctl".to_string()]));
        }
        super::provision::record_provisioned("asusctl");
    }
    if st.installed && st.running {
        return super::ok_res(redku_i18n::t(
            "ASUS Aura keyboard provider is installed and running",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "asusd is installed but not running, so the Aura keyboard is absent from Ryogami lighting settings",
        ))
        .with_fix(redku_i18n::t("redku doctor starts asusd"));
    }
    if let Err(err) = (hooks.start_asus_aura)() {
        return super::fail_res(redku_i18n::tf(
            "could not start the ASUS Aura provider: %v",
            &[&err],
        ))
        .with_fix(asus_service_advice(hooks));
    }
    if st.installed {
        return super::fixed_res(redku_i18n::t(
            "started asusd; the ASUS Aura keyboard is available in Ryogami lighting settings",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "installed asusctl and started asusd; the ASUS Aura keyboard is available in Ryogami lighting settings",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    fn asus_hooks(
        status: AsusAuraStatus,
        available: bool,
        removed_by_user: bool,
    ) -> super::super::Hooks {
        let _ = removed_by_user;
        super::super::Hooks {
            asus_aura_status: Rc::new(move || status.clone()),
            asus_provider_available: Rc::new(move || available),
            package_installed: Rc::new(move |name: &str| {
                if name == "asusctl" {
                    removed_by_user
                } else {
                    false
                }
            }),
            install_asus_aura: Rc::new(|| Ok(())),
            start_asus_aura: Rc::new(|| Ok(())),
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn asus_aura_cases() {
        let _lock = crate::sys::testenv::env_lock();
        let home = crate::sys::testenv::temp_dir("asus-cases-home");
        let _guard =
            crate::sys::testenv::EnvGuard::set(&[("XDG_STATE_HOME", &home.to_string_lossy())]);
        // Unsupported hardware: quiet.
        let hooks = asus_hooks(AsusAuraStatus::default(), true, false);
        let result = reconcile_asus_aura(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Installed and running.
        let hooks = asus_hooks(
            AsusAuraStatus {
                supported: true,
                installed: true,
                tlp: false,
                running: true,
            },
            true,
            false,
        );
        let result = reconcile_asus_aura(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("installed and running"),
            "{result:?}"
        );

        // Missing provider, check-only.
        let hooks = asus_hooks(
            AsusAuraStatus {
                supported: true,
                installed: false,
                tlp: false,
                running: false,
            },
            true,
            false,
        );
        let result = reconcile_asus_aura(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        // TLP conflict.
        let hooks = asus_hooks(
            AsusAuraStatus {
                supported: true,
                installed: false,
                tlp: true,
                running: false,
            },
            true,
            false,
        );
        let result = reconcile_asus_aura(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("TLP"), "{result:?}");

        // Not packaged here.
        let hooks = asus_hooks(
            AsusAuraStatus {
                supported: true,
                installed: false,
                tlp: false,
                running: false,
            },
            false,
            false,
        );
        let result = reconcile_asus_aura(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
    }

    #[test]
    fn asus_aura_removed_by_user_stays_removed() {
        let _lock = env_lock();
        let home = temp_dir("asus-removed-home");
        let _guard = EnvGuard::set(&[("XDG_STATE_HOME", &home.to_string_lossy())]);
        super::super::provision::record_provisioned("asusctl");
        let hooks = asus_hooks(
            AsusAuraStatus {
                supported: true,
                installed: false,
                tlp: false,
                running: false,
            },
            true,
            false,
        );
        // package_installed stub returns removed_by_user flag (false) for
        // asusctl, and provision::removed_by_user checks the ledger.
        let result = reconcile_asus_aura(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("removed by hand"), "{result:?}");
    }
}
