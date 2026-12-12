//! The QMK/VIA keyboard lighting provider, mirroring
//! `doctor/reconcile_qmk.go`: install qmk-hid once on a box with a
//! QMK/VIA keyboard, then reload udev so the ACL applies to a board
//! already connected.

const QMK_PACKAGE: &str = "qmk-hid";

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct QmkStatus {
    pub supported: bool,
    pub installed: bool,
}

pub(crate) fn probe_qmk_status() -> QmkStatus {
    let supported = crate::sys::run_quiet("redku-hw-qmk", &[]).is_ok();
    if !supported {
        return QmkStatus::default();
    }
    QmkStatus {
        supported,
        installed: crate::sys::look_path("qmk_hid").is_some(),
    }
}

pub(crate) fn qmk_provider_available(hooks: &super::Hooks) -> bool {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "pacman" => true,
        Ok(_) => (hooks.package_availability)(QMK_PACKAGE) == super::EXIT_OK,
        Err(_) => false,
    }
}

pub(crate) fn install_qmk(hooks: &super::Hooks) -> Result<(), String> {
    let code = if (hooks.package_manager)()
        .map(|m| m == "dnf")
        .unwrap_or(false)
    {
        (hooks.package_install)(&[QMK_PACKAGE.to_string()])
    } else {
        run_status(&["redku-host", "pkg", "install", "--aur", QMK_PACKAGE])
    };
    if code != super::EXIT_OK {
        return Err(format!("package install exited {code}"));
    }
    Ok(())
}

fn run_status(argv: &[&str]) -> i32 {
    match std::process::Command::new(argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

pub(crate) fn reload_qmk_udev() -> Result<(), String> {
    crate::sys::sudo(&["udevadm", "control", "--reload"])?;
    crate::sys::sudo(&["udevadm", "trigger", "--subsystem-match=hidraw"])
}

pub(crate) fn reconcile_qmk(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let st = (hooks.qmk_status)();
    if !st.supported {
        return super::ok_res(redku_i18n::t(
            "this machine has no QMK/VIA keyboard for lighting",
        ));
    }
    if st.installed {
        return super::ok_res(redku_i18n::t(
            "QMK/VIA keyboard lighting provider is installed",
        ));
    }
    if !(hooks.qmk_provider_available_field)() {
        return super::note_res(redku_i18n::t(
            "QMK/VIA keyboard lighting provider is not packaged for this system",
        ))
        .with_fix((hooks.install_advice)(&[QMK_PACKAGE.to_string()]));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "QMK/VIA keyboard lighting provider is missing",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor installs qmk-hid so the keyboard follows the theme",
        ));
    }
    if let Err(err) = (hooks.install_qmk)() {
        return super::fail_res(redku_i18n::tf(
            "could not install the QMK lighting provider: %v",
            &[&err],
        ))
        .with_fix((hooks.install_advice)(&[QMK_PACKAGE.to_string()]));
    }
    let _ = (hooks.reload_qmk_udev)();
    super::fixed_res(redku_i18n::t(
        "installed qmk-hid; the QMK/VIA keyboard is available in Ryogami lighting settings",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn qmk_hooks(status: QmkStatus, available: bool) -> super::super::Hooks {
        super::super::Hooks {
            qmk_status: Rc::new(move || status.clone()),
            qmk_provider_available_field: Rc::new(move || available),
            install_qmk: Rc::new(|| Ok(())),
            reload_qmk_udev: Rc::new(|| Ok(())),
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn qmk_cases() {
        // No QMK hardware: quiet.
        let hooks = qmk_hooks(QmkStatus::default(), true);
        let result = reconcile_qmk(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Installed.
        let hooks = qmk_hooks(
            QmkStatus {
                supported: true,
                installed: true,
            },
            true,
        );
        let result = reconcile_qmk(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Missing + available: check-only would-fix, apply fixes.
        let hooks = qmk_hooks(
            QmkStatus {
                supported: true,
                installed: false,
            },
            true,
        );
        let result = reconcile_qmk(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_qmk(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");

        // Not packaged here: note.
        let hooks = qmk_hooks(
            QmkStatus {
                supported: true,
                installed: false,
            },
            false,
        );
        let result = reconcile_qmk(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
    }
}
