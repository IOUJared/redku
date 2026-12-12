//! The fingerprint unlock module, mirroring
//! `doctor/reconcile_fingerprint.go`: the lock and greeter
//! authenticate through a PAM stack that loads
//! pam_fprintd_grosshack.so (AUR-only). Converge it on a box with
//! a fingerprint reader when the host package lane provides the
//! module. Silent on a machine with no reader.

const FINGERPRINT_PACKAGE: &str = "pam-fprint-grosshack";

/// Decides the result from the two facts it depends on: is there a
/// reader, and is the module already installed. Pure. The bool is
/// "caller performs the install".
pub(crate) fn plan_fingerprint_module(
    reader_present: bool,
    module_installed: bool,
    check_only: bool,
) -> (super::RecResult, bool) {
    if !reader_present {
        return (
            super::ok_res(redku_i18n::t(
                "no fingerprint reader; the unlock module is not needed",
            )),
            false,
        );
    }
    if module_installed {
        return (
            super::ok_res(redku_i18n::t(
                "fingerprint unlock module (pam-fprint-grosshack) present",
            )),
            false,
        );
    }
    if check_only {
        return (
            super::would_res(redku_i18n::t(
                "install the fingerprint unlock module so touch-to-unlock works at the lock and login screens",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor installs pam-fprint-grosshack (AUR)",
            )),
            false,
        );
    }
    (
        super::RecResult {
            status: super::RecStatus::Ok,
            detail: String::new(),
            remedy: String::new(),
        },
        true,
    )
}

pub(crate) fn reconcile_fingerprint_module(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let reader_present = (hooks.fingerprint_reader_present)();
    let module_path = (hooks.fingerprint_module_path)();
    let module_installed = crate::sys::exists(&module_path);
    if reader_present && !module_installed && !(hooks.fingerprint_provider_available)() {
        return super::note_res(redku_i18n::t(
            "fingerprint unlock module is not packaged for this system",
        ))
        .with_fix((hooks.fingerprint_install_advice)());
    }
    let (mut result, install) =
        plan_fingerprint_module(reader_present, module_installed, check_only);
    if super::dnf_host(hooks) && result.status == super::RecStatus::WouldFix {
        result.remedy = redku_i18n::t(
            "redku doctor installs pam-fprint-grosshack from the configured Fedora repositories",
        )
        .to_string();
    }
    if !install {
        return result;
    }
    let code = (hooks.fingerprint_install)();
    if code != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not install the fingerprint unlock module (exit %d)",
            &[&code],
        ))
        .with_fix((hooks.fingerprint_failure_advice)());
    }
    if !crate::sys::exists(&module_path) {
        return super::fail_res(redku_i18n::tf(
            "pam-fprint-grosshack installed but %s is missing",
            &[&module_path],
        ))
        .with_fix((hooks.fingerprint_failure_advice)());
    }
    super::fixed_res(redku_i18n::t(
        "installed the fingerprint unlock module (pam-fprint-grosshack); touch-to-unlock now works at the lock and login screens",
    ))
}

/// Whether fprintd sees a fingerprint device for this user.
pub(crate) fn fingerprint_reader_present() -> bool {
    if crate::sys::look_path("fprintd-list").is_none() {
        return false;
    }
    let user = std::env::var("USER").unwrap_or_default();
    if user.is_empty() {
        return false;
    }
    match crate::sys::run_out("fprintd-list", &[&user]) {
        Ok(out) => out.contains("/net/reactivated/Fprint/Device"),
        Err(_) => false,
    }
}

/// Whether the host package lane provides the module: always on
/// pacman (the AUR helper lane), else only when the package is
/// available.
pub(crate) fn fingerprint_provider_available(hooks: &super::Hooks) -> bool {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "pacman" => true,
        Ok(_) => (hooks.package_availability)(FINGERPRINT_PACKAGE) == super::EXIT_OK,
        Err(_) => false,
    }
}

pub(crate) fn fingerprint_install(hooks: &super::Hooks) -> i32 {
    if (hooks.package_manager)()
        .map(|m| m == "dnf")
        .unwrap_or(false)
    {
        return (hooks.package_install)(&[FINGERPRINT_PACKAGE.to_string()]);
    }
    run_status(&["redku-host", "pkg", "install", "--aur", FINGERPRINT_PACKAGE])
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

pub(crate) fn fingerprint_install_advice(hooks: &super::Hooks) -> String {
    (hooks.install_advice)(&[FINGERPRINT_PACKAGE.to_string()])
}

pub(crate) fn fingerprint_failure_advice(hooks: &super::Hooks) -> String {
    if (hooks.package_manager)()
        .map(|m| m == "pacman")
        .unwrap_or(false)
    {
        return redku_i18n::t("redku-pkg-aur-add pam-fprint-grosshack, then redku doctor")
            .to_string();
    }
    (hooks.install_advice)(&[FINGERPRINT_PACKAGE.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn plan_fingerprint_module_cases() {
        let (result, install) = plan_fingerprint_module(false, false, false);
        assert_eq!(result.status, super::super::RecStatus::Ok);
        assert!(!install);
        let (result, install) = plan_fingerprint_module(true, true, false);
        assert_eq!(result.status, super::super::RecStatus::Ok);
        assert!(!install);
        let (result, install) = plan_fingerprint_module(true, false, true);
        assert_eq!(result.status, super::super::RecStatus::WouldFix);
        assert!(!install);
        let (_result, install) = plan_fingerprint_module(true, false, false);
        assert!(install);
    }

    fn fingerprint_hooks(reader: bool, module: bool, available: bool) -> super::super::Hooks {
        let module_dir = crate::sys::testenv::temp_dir("fingerprint-module");
        if module {
            std::fs::write(module_dir.join("pam_fprintd_grosshack.so"), "").unwrap();
        }
        super::super::Hooks {
            fingerprint_reader_present: Rc::new(move || reader),
            fingerprint_module_path: Rc::new({
                let path = module_dir
                    .join("pam_fprintd_grosshack.so")
                    .to_string_lossy()
                    .into_owned();
                move || path.clone()
            }),
            fingerprint_provider_available: Rc::new(move || available),
            fingerprint_install: Rc::new(|| super::super::EXIT_OK),
            fingerprint_install_advice: Rc::new(|| "sudo install pam-fprint-grosshack".to_string()),
            fingerprint_failure_advice: Rc::new(|| {
                "redku-pkg-aur-add pam-fprint-grosshack, then redku doctor".to_string()
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn fingerprint_module_cases() {
        // No reader: quiet.
        let hooks = fingerprint_hooks(false, false, true);
        let result = reconcile_fingerprint_module(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Reader, module present.
        let hooks = fingerprint_hooks(true, true, true);
        let result = reconcile_fingerprint_module(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Reader, module missing, not packaged here: note.
        let hooks = fingerprint_hooks(true, false, false);
        let result = reconcile_fingerprint_module(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");

        // Check-only reports the install.
        let hooks = fingerprint_hooks(true, false, true);
        let result = reconcile_fingerprint_module(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
    }
}
