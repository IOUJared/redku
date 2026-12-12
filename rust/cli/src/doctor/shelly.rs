//! Shelly Flatpak support, mirroring
//! `doctor/reconcile_shelly.go`: install Shelly's Flatpak backend
//! package when Shelly is present and the backend is available from
//! this system's repositories.

const SHELLY_FLATPAK_BACKEND: &str = "shelly-flatpak-backend";

pub(crate) fn reconcile_shelly_flatpak(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !(hooks.package_installed)("shelly") {
        return super::ok_res(redku_i18n::t(
            "Shelly is not installed; its Flatpak backend is not needed",
        ));
    }
    if (hooks.package_installed)(SHELLY_FLATPAK_BACKEND) {
        return super::ok_res(redku_i18n::t("Shelly's Flatpak backend is installed"));
    }
    let advice = (hooks.install_advice)(&[SHELLY_FLATPAK_BACKEND.to_string()]);
    if (hooks.package_availability)(SHELLY_FLATPAK_BACKEND) != super::EXIT_OK {
        return super::note_res(redku_i18n::t(
            "Shelly's Flatpak backend is not available from this system's repositories",
        ))
        .with_fix(advice);
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "install Shelly's Flatpak backend so its Flatpak pages work",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor installs shelly-flatpak-backend",
        ));
    }
    let code = (hooks.package_install)(&[SHELLY_FLATPAK_BACKEND.to_string()]);
    if code != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not install Shelly's Flatpak backend (exit %d)",
            &[&code],
        ))
        .with_fix(advice);
    }
    if !(hooks.package_installed)(SHELLY_FLATPAK_BACKEND) {
        return super::fail_res(redku_i18n::t(
            "Shelly's Flatpak backend was installed but is still not detected",
        ))
        .with_fix(advice);
    }
    super::fixed_res(redku_i18n::t(
        "installed Shelly's Flatpak backend; its Flatpak searches and installs now work",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn shelly_hooks(
        shelly: bool,
        backend: bool,
        available: bool,
        install_code: i32,
        installs_after: bool,
    ) -> super::super::Hooks {
        let installed_after = Rc::new(Cell::new(false));
        let flag = installed_after.clone();
        let flag_install = installed_after.clone();
        super::super::Hooks {
            package_installed: Rc::new(move |name: &str| {
                if name == "shelly" {
                    shelly
                } else if name == SHELLY_FLATPAK_BACKEND {
                    backend || flag.get()
                } else {
                    false
                }
            }),
            package_availability: Rc::new(move |_| {
                if available {
                    super::super::EXIT_OK
                } else {
                    super::super::EXIT_NOT_PROVIDED
                }
            }),
            package_install: Rc::new(move |_| {
                if install_code == super::super::EXIT_OK && installs_after {
                    flag_install.set(true);
                }
                install_code
            }),
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn shelly_cases() {
        // Not installed: nothing needed.
        let hooks = shelly_hooks(false, false, true, 0, false);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Backend already installed.
        let hooks = shelly_hooks(true, true, true, 0, false);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Backend unavailable here.
        let hooks = shelly_hooks(true, false, false, 0, false);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");

        // Check-only reports.
        let hooks = shelly_hooks(true, false, true, 0, false);
        let result = reconcile_shelly_flatpak(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        // Installs and lands.
        let hooks = shelly_hooks(true, false, true, 0, true);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");

        // Install runs but package still not detected.
        let hooks = shelly_hooks(true, false, true, 0, false);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");

        // Install exits nonzero.
        let hooks = shelly_hooks(true, false, true, 1, false);
        let result = reconcile_shelly_flatpak(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
        assert!(result.detail.contains("exit 1"), "{result:?}");
    }
}
