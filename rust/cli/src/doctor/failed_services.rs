//! Failed services, mirroring `reconcileFailedUnits` in
//! `doctor/doctor.go` plus the TPM NvPCR clearing in
//! `doctor/reconcile_tpm_nvpcr.go`: transient app-launch failures
//! and the four systemd-262 TPM units that fail only for want of
//! NvPCRs are cleared once the TPM carries the broken-NvPCR mark;
//! whatever real failures remain are reported.

pub(crate) fn reconcile_failed_units(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let init_system = match (hooks.init_system)() {
        Ok(init) => init,
        Err(err) => {
            return super::note_res(redku_i18n::tf(
                "service health could not be checked: %v",
                &[&err],
            ));
        }
    };
    if init_system == "runit" {
        return reconcile_runit_failures(hooks);
    }
    // App-launch failures are transient once the process has
    // exited; clear those (and the TPM NvPCR units), then report
    // whatever real failures remain.
    let mut reset = 0usize;
    if !check_only {
        for unit in failed_units(hooks, "--user") {
            if transient_app_unit(&unit)
                && (hooks.user_unit_loaded)(&unit)
                && (hooks.service)(&["--user", "reset-failed", &unit]) == super::EXIT_OK
            {
                reset += 1;
            }
        }
        reset += clear_nvpcr_failures(hooks, &failed_units(hooks, "--system")).len();
    }
    let mut failed: Vec<String> = failed_units(hooks, "--system");
    for unit in reportable_failed_units(&failed_units(hooks, "--user")) {
        failed.push(format!("{unit} (user)"));
    }
    if failed.is_empty() {
        if reset > 0 {
            return super::fixed_res(redku_i18n::tf(
                "cleared %d failed unit(s) with nothing left wrong (stale app launch units, TPM NvPCR setup)",
                &[&reset],
            ));
        }
        return super::ok_res(redku_i18n::t("no failed services"));
    }
    super::warn_res(redku_i18n::tf("failed: %s", &[&failed.join(", ")])).with_fix(redku_i18n::t(
        "inspect with `systemctl status <unit>` and `journalctl -u <unit>`",
    ))
}

fn reconcile_runit_failures(hooks: &super::Hooks) -> super::RecResult {
    let (failures, error) = (hooks.failed_services)();
    let system_unavailable = error
        .as_deref()
        .map(|message| message.contains("system service health unavailable"))
        .unwrap_or(false);
    if let Some(err) = &error {
        if !system_unavailable {
            return super::note_res(redku_i18n::tf(
                "service health could not be checked: %v",
                &[&err],
            ));
        }
    }
    if failures.is_empty() {
        if system_unavailable {
            return super::note_res(redku_i18n::t(
                "system service health could not be checked without passwordless sudo; no failed user services",
            ));
        }
        return super::ok_res(redku_i18n::t("no failed services"));
    }
    let details: Vec<String> = failures
        .iter()
        .map(|failure| {
            format!(
                "{} ({})",
                failure.name,
                failure.scope.trim_start_matches("--")
            )
        })
        .collect();
    if system_unavailable {
        return super::warn_res(redku_i18n::tf(
            "failed: %s; system service health could not be checked without passwordless sudo",
            &[&details.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "inspect with `sv status /var/service/<service>` or `sv status ~/.config/service/<service>` and check the service log",
        ));
    }
    super::warn_res(redku_i18n::tf("failed: %s", &[&details.join(", ")]))
        .with_fix(redku_i18n::t(
            "inspect with `sv status /var/service/<service>` or `sv status ~/.config/service/<service>` and check the service log",
        ))
}

/// Failed unit names in a scope through the host service seam.
pub(crate) fn failed_units(hooks: &super::Hooks, scope: &str) -> Vec<String> {
    (hooks.failed_units_by_scope)(scope)
}

/// Transient app-launch units: `app-<label>@<instance>.service`
/// shapes and `.scope` units under the app- prefix.
pub(crate) fn transient_app_unit(unit: &str) -> bool {
    if !unit.starts_with("app-") {
        return false;
    }
    if unit.ends_with(".scope") {
        return true;
    }
    let Some(name) = unit.strip_suffix(".service") else {
        return false;
    };
    match name.rfind('@') {
        Some(at) => at > "app-".len() && at < name.len() - 1,
        None => false,
    }
}

pub(crate) fn reportable_failed_units(units: &[String]) -> Vec<String> {
    units
        .iter()
        .filter(|unit| !transient_app_unit(unit))
        .cloned()
        .collect()
}

// ---- TPM NvPCR clearing -------------------------------------------------------

/// Whether unit is one of the TPM units that fail only for want of
/// NvPCRs. Pure.
pub(crate) fn nvpcr_unit(unit: &str) -> bool {
    unit == "systemd-tpm2-setup-early.service"
        || unit == "systemd-pcrproduct.service"
        || (unit.starts_with("systemd-pcrlogin@") && unit.ends_with(".service"))
}

/// Re-runs the failed NvPCR units once the TPM is marked
/// (retriggering udev when the rule is installed but the device
/// predates it) and returns the units it cleared.
pub(crate) fn clear_nvpcr_failures(hooks: &super::Hooks, failed: &[String]) -> Vec<String> {
    let init = match (hooks.init_system)() {
        Ok(init) => init,
        Err(_) => return Vec::new(),
    };
    if init != "systemd" {
        return Vec::new();
    }
    let units: Vec<&String> = failed.iter().filter(|unit| nvpcr_unit(unit)).collect();
    if units.is_empty() {
        return Vec::new();
    }
    if !(hooks.tpm_nvpcr_marked)() {
        if !(hooks.tpm_nvpcr_rule_installed)() {
            return Vec::new();
        }
        (hooks.tpm_nvpcr_retrigger)();
        if !(hooks.tpm_nvpcr_marked)() {
            return Vec::new();
        }
    }
    let mut cleared = Vec::new();
    for unit in units {
        if (hooks.tpm_nvpcr_rerun)(unit).is_ok() {
            cleared.push(unit.clone());
        }
    }
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn transient_app_unit_cases() {
        assert!(transient_app_unit("app-foo@1.service"));
        assert!(transient_app_unit("app-foo.scope"));
        assert!(!transient_app_unit("app-foo.service"));
        assert!(!transient_app_unit("app-.service"));
        assert!(!transient_app_unit("redku-shell.service"));
        assert!(!transient_app_unit("app-foo@.service"));
        assert_eq!(
            reportable_failed_units(&["app-x@1.service".to_string(), "real.service".to_string()]),
            ["real.service"]
        );
    }

    #[test]
    fn nvpcr_unit_cases() {
        assert!(nvpcr_unit("systemd-tpm2-setup-early.service"));
        assert!(nvpcr_unit("systemd-pcrproduct.service"));
        assert!(nvpcr_unit("systemd-pcrlogin@foo.service"));
        assert!(!nvpcr_unit("systemd-pcrlogin@foo"));
        assert!(!nvpcr_unit("redku-shell.service"));
    }

    fn failed_hooks(units: &[&str]) -> super::super::Hooks {
        let units: Vec<String> = units.iter().map(|s| s.to_string()).collect();
        super::super::Hooks {
            init_system: Rc::new(|| Ok("systemd".to_string())),
            failed_units_by_scope: Rc::new(move |scope: &str| {
                if scope == "--system" {
                    units.clone()
                } else {
                    Vec::new()
                }
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn failed_units_reports_system_failures() {
        let hooks = failed_hooks(&["foo.service"]);
        let result = reconcile_failed_units(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("foo.service"), "{result:?}");
    }

    #[test]
    fn failed_units_quiet_when_none() {
        let hooks = failed_hooks(&[]);
        let result = reconcile_failed_units(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn nvpcr_clearing_reruns_marked_units() {
        let rerun = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let recorded = rerun.clone();
        let hooks = super::super::Hooks {
            init_system: Rc::new(|| Ok("systemd".to_string())),
            tpm_nvpcr_marked: Rc::new(|| true),
            tpm_nvpcr_rule_installed: Rc::new(|| true),
            tpm_nvpcr_retrigger: Rc::new(|| panic!("must not retrigger a marked TPM")),
            tpm_nvpcr_rerun: Rc::new(move |unit: &str| {
                recorded.borrow_mut().push(unit.to_string());
                Ok(())
            }),
            ..super::super::Hooks::default()
        };
        let cleared = clear_nvpcr_failures(
            &hooks,
            &[
                "systemd-pcrproduct.service".to_string(),
                "redku-shell.service".to_string(),
            ],
        );
        assert_eq!(cleared, ["systemd-pcrproduct.service"]);
        assert_eq!(rerun.borrow().clone(), ["systemd-pcrproduct.service"]);
    }
}
