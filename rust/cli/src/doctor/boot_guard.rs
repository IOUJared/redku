//! The boot guard, mirroring `doctor/reconcile_bootguard.go`: keep
//! redku-boot-guard.service enabled on a packaged box (the package
//! ships the unit; enabling it here is how boxes installed before it
//! get it, since doctor runs after every update) and surface the
//! guard's last notice: the pre-update snapshot it pointed the boot
//! menu at after two failed boots. The notice is a one-time report
//! and is cleared once shown, so it never nags.

pub(crate) fn reconcile_boot_guard(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let manager = match (hooks.package_manager)() {
        Ok(manager) if matches!(manager.as_str(), "pacman" | "xbps" | "dnf") => manager,
        _ => {
            return super::ok_res(redku_i18n::t(
                "boot guard package checks are not available on this host",
            ));
        }
    };
    if (hooks.boot_guard_checkout)() || !(hooks.package_installed)("redku-desktop") {
        return super::ok_res(redku_i18n::t(
            "not a packaged install; the boot guard watches package updates only",
        ));
    }
    if let Some(notice) = (hooks.boot_guard_notice)() {
        let msg = redku_i18n::tf(
            "the boot guard acted on %s: %s",
            &[&notice.at, &notice.detail],
        );
        if !check_only {
            let _ = crate::sys::sudo(&["rm", "-f", "/var/lib/redku/boot/notice.json"]);
        }
        return super::warn_res(msg)
            .with_fix(redku_i18n::t("see `redku rollback` and `redku status`"));
    }
    if !(hooks.boot_guard_shipped)(&manager) {
        return super::ok_res(redku_i18n::t("boot guard not shipped by this release yet"));
    }
    let mut problems: Vec<String> = Vec::new();
    if !super::system_service_enabled(hooks, "redku-boot-guard.service") {
        problems.push(redku_i18n::t("redku-boot-guard.service is not enabled").to_string());
    }
    if !(hooks.boot_guard_writable)() {
        problems.push(
            redku_i18n::t("/var/lib/redku/boot does not take a session's boot record").to_string(),
        );
    }
    if problems.is_empty() {
        return super::ok_res(redku_i18n::t("boot guard enabled"));
    }

    let mut fix = "sudo systemctl enable redku-boot-guard.service && sudo systemd-tmpfiles --create /usr/lib/tmpfiles.d/redku.conf".to_string();
    if manager == "xbps" {
        fix = redku_i18n::t("sudo redku-host svc --system enable redku-boot-guard.service && sudo install -d -m 0755 /var/lib/redku && sudo install -d -m 1777 /var/lib/redku/boot").to_string();
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%s, so a failed update is not reverted automatically",
            &[&problems.join("; ")],
        ))
        .with_fix(fix);
    }
    if manager == "xbps" {
        if let Err(err) = super::run_system_service(hooks, &["enable", "redku-boot-guard.service"])
        {
            return super::fail_res(redku_i18n::tf(
                "could not enable redku-boot-guard.service: %v",
                &[&err],
            ))
            .with_fix(fix);
        }
        if let Err(err) = crate::sys::sudo(&["install", "-d", "-m", "0755", "/var/lib/redku"]) {
            return super::fail_res(redku_i18n::tf(
                "could not prepare /var/lib/redku: %v",
                &[&err],
            ))
            .with_fix(fix);
        }
        if crate::sys::sudo(&["install", "-d", "-m", "1777", "/var/lib/redku/boot"]).is_err()
            || !(hooks.boot_guard_writable)()
        {
            // Go formats the (possibly nil) install error here; keep the
            // prepare failure as the detail.
            return super::fail_res(redku_i18n::tf(
                "could not prepare /var/lib/redku/boot: %v",
                &[&"boot dir is not writable"],
            ))
            .with_fix(fix);
        }
        return super::fixed_res(redku_i18n::t(
            "enabled the boot guard; a packaged update that cannot boot twice is reverted",
        ));
    }
    if let Err(err) = crate::sys::sudo(&["systemctl", "enable", "redku-boot-guard.service"]) {
        return super::fail_res(redku_i18n::tf(
            "could not enable redku-boot-guard.service: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    if crate::sys::sudo(&[
        "systemd-tmpfiles",
        "--create",
        "/usr/lib/tmpfiles.d/redku.conf",
    ])
    .is_err()
        || !(hooks.boot_guard_writable)()
    {
        return super::fail_res(redku_i18n::tf(
            "could not prepare /var/lib/redku/boot: %v",
            &[&"boot dir is not writable"],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::t(
        "enabled the boot guard; a packaged update that cannot boot twice is reverted",
    ))
}

/// Whether this user can drop a boot record where the guard reads it:
/// the directory exists, the parent is traversable, and the sticky
/// world-writable bit is on. Mirrors `bootOKWritable`.
pub(crate) fn boot_ok_writable() -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let Ok(info) = std::fs::metadata("/var/lib/redku/boot") else {
        return false;
    };
    if !info.is_dir() {
        return false;
    }
    let mode = info.permissions().mode();
    mode & 0o002 != 0 && mode & 0o1000 != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::bootguard::BootNotice;
    use std::rc::Rc;

    fn hooks_for(manager: &str) -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            package_installed: Rc::new(|name| name == "redku-desktop"),
            boot_guard_checkout: Rc::new(|| false),
            boot_guard_notice: Rc::new(|| None),
            boot_guard_writable: Rc::new(|| false),
            service: Rc::new(|_| super::super::EXIT_FALSE),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn fedora_boot_guard_uses_systemd_unit() {
        let mut hooks = hooks_for("dnf");
        hooks.boot_guard_shipped = Rc::new(|manager: &str| manager == "dnf");
        let result = reconcile_boot_guard(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            result
                .remedy
                .contains("systemctl enable redku-boot-guard.service"),
            "{result:?}"
        );
        let lowered = format!("{} {}", result.detail, result.remedy).to_lowercase();
        for forbidden in ["pacman", "aur", "limine", "xbps"] {
            assert!(
                !lowered.contains(forbidden),
                "Fedora result mentions {forbidden:?}"
            );
        }
    }

    #[test]
    fn boot_guard_notice_warns_once() {
        let mut hooks = hooks_for("pacman");
        hooks.boot_guard_notice = Rc::new(|| {
            Some(BootNotice {
                at: "2026-12-01T10:00:00Z".to_string(),
                detail: "booted twice without the desktop; pointed at the pre-update snapshot"
                    .to_string(),
                ..BootNotice::default()
            })
        });
        let result = reconcile_boot_guard(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("boot guard acted on"), "{result:?}");
    }

    #[test]
    fn boot_guard_checkout_is_quiet_ok() {
        let mut hooks = hooks_for("pacman");
        hooks.boot_guard_checkout = Rc::new(|| true);
        let result = reconcile_boot_guard(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
