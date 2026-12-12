//! Retired first-party apps, mirroring
//! `doctor/reconcile_retired_apps.go`: applications Redku used to
//! ship and no longer does. Doctor removes them the same way it
//! converges any other drift from the shipped package set.

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RetiredApp {
    pub pkg: &'static str,
    pub label: &'static str,
}

/// The removal table. Redku Motion (ryomotion) was the screen-demo
/// recorder and editor; the recorder is GPU Screen Recorder now, so
/// ryomotion is no longer built or shipped.
pub(crate) const RETIRED_APPS: &[RetiredApp] = &[RetiredApp {
    pkg: "ryomotion",
    label: "Redku Motion",
}];

/// The hand-run removal command for a retired package on this host,
/// mirroring `retiredAppRemovalArgs`.
pub(crate) fn retired_app_removal_args(hooks: &super::Hooks, pkg: &str) -> Vec<String> {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "xbps" => {
            vec!["xbps-remove".to_string(), "-y".to_string(), pkg.to_string()]
        }
        Ok(manager) if manager == "dnf" => {
            vec![
                super::dnf_command(),
                "remove".to_string(),
                "-y".to_string(),
                pkg.to_string(),
            ]
        }
        _ => vec![
            "pacman".to_string(),
            "-Rns".to_string(),
            "--noconfirm".to_string(),
            pkg.to_string(),
        ],
    }
}

pub(crate) fn reconcile_retired_apps(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (mut manager, mut manager_err) = match (hooks.package_manager)() {
        Ok(manager) => (manager, None),
        Err(err) => (String::new(), Some(err)),
    };
    if super::has_pacman(hooks) {
        manager = "pacman".to_string();
        manager_err = None;
    }
    if manager_err.is_some() || !matches!(manager.as_str(), "pacman" | "xbps" | "dnf") {
        return super::ok_res(redku_i18n::t(
            "retired app package checks are not available on this host",
        ));
    }
    let mut removed: Vec<String> = Vec::new();
    for app in RETIRED_APPS {
        if !(hooks.package_installed)(app.pkg) {
            continue;
        }
        let fix = format!(
            "sudo {}",
            retired_app_removal_args(hooks, app.pkg).join(" ")
        );
        if check_only {
            return super::would_res(redku_i18n::tf("%s is retired; remove it", &[&app.label]))
                .with_fix(fix);
        }
        if let Err(err) = (hooks.remove_retired_app)(app.pkg) {
            return super::fail_res(redku_i18n::tf(
                "could not remove retired %s: %v",
                &[&app.label, &err],
            ))
            .with_fix(fix);
        }
        removed.push(app.label.to_string());
    }
    if !removed.is_empty() {
        return super::fixed_res(redku_i18n::tf("removed retired %s", &[&removed.join(", ")]));
    }
    super::ok_res(redku_i18n::t("no retired app packages installed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn retired_hooks(manager: &str, installed: bool) -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            package_installed: Rc::new(move |_| installed),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn retired_apps_cases() {
        // Check-only names the exact removal command and changes nothing.
        let mut hooks = retired_hooks("pacman", true);
        hooks.remove_retired_app = Rc::new(|_| panic!("check mode removed a package"));
        let result = reconcile_retired_apps(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(result.remedy, "sudo pacman -Rns --noconfirm ryomotion");

        // Apply removes the installed package.
        let removed = Rc::new(RefCell::new(Vec::<String>::new()));
        let recorded = removed.clone();
        hooks.remove_retired_app = Rc::new(move |pkg: &str| {
            recorded.borrow_mut().push(pkg.to_string());
            Ok(())
        });
        let result = reconcile_retired_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(removed.borrow().clone(), ["ryomotion"]);

        // A removal that fails still hands back the command to run by hand.
        hooks.remove_retired_app = Rc::new(|_| Err("blocked".to_string()));
        let result = reconcile_retired_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
        assert_eq!(result.remedy, "sudo pacman -Rns --noconfirm ryomotion");
    }

    #[test]
    fn void_retired_app_removal_uses_xbps() {
        let mut hooks = retired_hooks("xbps", true);
        hooks.remove_retired_app = Rc::new(|_| panic!("check mode removed a package"));
        let result = reconcile_retired_apps(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(result.remedy, "sudo xbps-remove -y ryomotion");
    }

    #[test]
    fn retired_apps_quiet_when_absent() {
        let hooks = retired_hooks("pacman", false);
        let result = reconcile_retired_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
