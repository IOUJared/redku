//! Shipped app packages, mirroring
//! `doctor/reconcile_shipped_apps.go`: deliver-once packages are
//! installed once, then left alone if the user removes them. The
//! three-way rule (install / adopt / honour-removal) is pure in
//! [`plan_shipped_apps`].

use std::collections::{HashMap, HashSet};

/// One deliver-once package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShippedApp {
    pub pkg: String,
    pub what: String,
}

pub(crate) fn shipped_apps() -> Vec<ShippedApp> {
    crate::ryokumanifest::apps()
        .into_iter()
        .map(|app| ShippedApp {
            pkg: app.pkg.to_string(),
            what: app.what.to_string(),
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AppPlan {
    pub install: Vec<String>,
    pub removed: Vec<String>,
    pub adopt: Vec<String>,
    pub explicit: Vec<String>,
}

/// The three-way rule, pure so it is tested without pacman.
pub(crate) fn plan_shipped_apps(
    apps: &[ShippedApp],
    installed: &HashMap<String, bool>,
    as_dep: &HashMap<String, bool>,
    seen: &HashSet<String>,
) -> AppPlan {
    let mut plan = AppPlan::default();
    for app in apps {
        if installed.get(&app.pkg).copied().unwrap_or(false) {
            if !seen.contains(&app.pkg) {
                plan.adopt.push(app.pkg.clone());
            }
            if as_dep.get(&app.pkg).copied().unwrap_or(false) {
                plan.explicit.push(app.pkg.clone());
            }
        } else if seen.contains(&app.pkg) {
            plan.removed.push(app.pkg.clone());
        } else {
            plan.install.push(app.pkg.clone());
        }
    }
    plan
}

fn supported_shipped_apps(
    hooks: &super::Hooks,
    manager: &str,
    apps: Vec<ShippedApp>,
) -> (Vec<ShippedApp>, Vec<String>) {
    if manager == "pacman" {
        return (apps, Vec::new());
    }
    let mut supported = Vec::new();
    let mut unavailable = Vec::new();
    for app in apps {
        if super::doctor_package_unavailable(hooks, manager, &app.pkg) {
            unavailable.push(app.pkg.clone());
            continue;
        }
        supported.push(app);
    }
    (supported, unavailable)
}

fn with_unavailable_packages(
    mut result: super::RecResult,
    unavailable: &[String],
) -> super::RecResult {
    if !unavailable.is_empty() {
        result.detail.push_str(&redku_i18n::tf(
            "; not packaged for this host, so skipped: %s",
            &[&unavailable.join(", ")],
        ));
    }
    result
}

fn union(a: &[String], b: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    for item in a.iter().chain(b.iter()) {
        seen.insert(item.clone());
    }
    let mut out: Vec<String> = seen.into_iter().collect();
    out.sort();
    out
}

pub(crate) fn reconcile_shipped_apps(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (mut manager, mut manager_err) = match (hooks.package_manager)() {
        Ok(manager) => (manager, None),
        Err(err) => (String::new(), Some(err)),
    };
    if super::has_pacman(hooks) {
        manager = "pacman".to_string();
        manager_err = None;
    }
    if manager_err.is_some() || !matches!(manager.as_str(), "pacman" | "xbps" | "dnf") {
        return super::ok_res(redku_i18n::t("shipped apps are not managed on this host"));
    }
    let (apps, unavailable) = supported_shipped_apps(hooks, &manager, shipped_apps());
    let mut installed: HashMap<String, bool> = HashMap::new();
    let mut as_dep: HashMap<String, bool> = HashMap::new();
    for app in &apps {
        if (hooks.package_installed)(&app.pkg) {
            installed.insert(app.pkg.clone(), true);
            as_dep.insert(app.pkg.clone(), (hooks.package_installed_as_dep)(&app.pkg));
        }
    }
    let plan = plan_shipped_apps(&apps, &installed, &as_dep, &super::provision::provisioned());

    if plan.install.is_empty() && plan.adopt.is_empty() && plan.explicit.is_empty() {
        if !plan.removed.is_empty() {
            return with_unavailable_packages(
                super::note_res(redku_i18n::tf(
                    "%s stay removed (you deleted them; Redku does not put them back)",
                    &[&plan.removed.join(", ")],
                )),
                &unavailable,
            );
        }
        if !unavailable.is_empty() {
            return super::note_res(redku_i18n::tf(
                "not packaged for this host, so skipped: %s",
                &[&unavailable.join(", ")],
            ));
        }
        return super::ok_res(redku_i18n::t(
            "every shipped app is present and owned by you",
        ));
    }
    if check_only {
        let mut parts: Vec<String> = Vec::new();
        if !plan.install.is_empty() {
            parts.push(redku_i18n::tf(
                "would install %s",
                &[&plan.install.join(", ")],
            ));
        }
        if !plan.explicit.is_empty() || !plan.adopt.is_empty() {
            parts.push(redku_i18n::tf(
                "would take ownership of %d present app(s)",
                &[&union(&plan.adopt, &plan.explicit).len()],
            ));
        }
        if !unavailable.is_empty() {
            parts.push(redku_i18n::tf(
                "skip %s (not packaged for this host)",
                &[&unavailable.join(", ")],
            ));
        }
        return super::would_res(parts.join("; ")).with_fix(redku_i18n::t(
            "run `redku doctor` (or `redku update`) to apply",
        ));
    }

    // Ownership first: it cannot fail the run, and it protects what
    // is already here even if the install half finds no mirror.
    if !plan.explicit.is_empty() {
        (hooks.mark_apps_explicit)(&plan.explicit);
    }
    for pkg in &plan.adopt {
        super::provision::record_provisioned(pkg);
    }

    let mut landed: Vec<String> = Vec::new();
    let mut missed: Vec<String> = Vec::new();
    if !plan.install.is_empty() {
        (hooks.install_shipped_apps)(&plan.install);
        for pkg in &plan.install {
            if (hooks.package_installed)(pkg) {
                super::provision::record_provisioned(pkg);
                landed.push(pkg.clone());
            } else {
                missed.push(pkg.clone());
            }
        }
        if !landed.is_empty() {
            (hooks.mark_apps_explicit)(&landed);
        }
    }

    if !missed.is_empty() && !landed.is_empty() {
        let mut fix = (hooks.install_advice)(&missed);
        if manager == "pacman" {
            fix = format!("sudo pacman -S {}", missed.join(" "));
        }
        return with_unavailable_packages(
            super::warn_res(redku_i18n::tf(
                "installed %s; %s did not land",
                &[&landed.join(", "), &missed.join(", ")],
            ))
            .with_fix(fix),
            &unavailable,
        );
    }
    if !missed.is_empty() {
        let mut fix = (hooks.install_advice)(&missed);
        if manager == "pacman" {
            fix = format!("sudo pacman -Sy && sudo pacman -S {}", missed.join(" "));
        }
        return with_unavailable_packages(
            super::warn_res(redku_i18n::tf(
                "%s could not be installed",
                &[&missed.join(", ")],
            ))
            .with_fix(fix),
            &unavailable,
        );
    }
    if !landed.is_empty() {
        return with_unavailable_packages(
            super::fixed_res(redku_i18n::tf(
                "installed %s (delete any of them and Redku will not reinstall it)",
                &[&landed.join(", ")],
            )),
            &unavailable,
        );
    }
    with_unavailable_packages(
        super::fixed_res(redku_i18n::tf(
            "took ownership of %d shipped app(s) so an orphan sweep cannot remove them",
            &[&union(&plan.adopt, &plan.explicit).len()],
        )),
        &unavailable,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn plan_shipped_apps_cases() {
        let apps: Vec<ShippedApp> = ["kitty", "neovim", "yazi", "mangohud"]
            .iter()
            .map(|pkg| ShippedApp {
                pkg: pkg.to_string(),
                what: String::new(),
            })
            .collect();
        let installed: HashMap<String, bool> =
            HashMap::from([("kitty".to_string(), true), ("neovim".to_string(), true)]);
        let as_dep: HashMap<String, bool> = HashMap::from([("kitty".to_string(), true)]);
        let seen: HashSet<String> = HashSet::from(["neovim".to_string(), "yazi".to_string()]);
        let plan = plan_shipped_apps(&apps, &installed, &as_dep, &seen);
        assert_eq!(plan.install, ["mangohud"]);
        assert_eq!(plan.removed, ["yazi"]);
        assert_eq!(plan.adopt, ["kitty"]);
        assert_eq!(plan.explicit, ["kitty"]);
    }

    struct ShippedState {
        installs: Rc<RefCell<Vec<Vec<String>>>>,
        claimed: Rc<RefCell<Vec<String>>>,
    }

    fn shipped_state(
        present: &[&str],
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        ShippedState,
        super::super::Hooks,
    ) {
        let lock = env_lock();
        let home = temp_dir("shipped-home");
        let guard = EnvGuard::set(&[("XDG_STATE_HOME", &home.to_string_lossy())]);
        let present_set: Rc<RefCell<HashSet<String>>> = Rc::new(RefCell::new(
            present.iter().map(|s| s.to_string()).collect(),
        ));
        let installs = Rc::new(RefCell::new(Vec::new()));
        let claimed = Rc::new(RefCell::new(Vec::new()));
        let present_install = present_set.clone();
        let installs_install = installs.clone();
        let present_read = present_set.clone();
        let hooks = super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            package_installed: Rc::new(move |name: &str| present_read.borrow().contains(name)),
            package_installed_as_dep: Rc::new(|_| false),
            install_shipped_apps: Rc::new(move |pkgs: &[String]| {
                installs_install.borrow_mut().push(pkgs.to_vec());
                for pkg in pkgs {
                    present_install.borrow_mut().insert(pkg.clone());
                }
            }),
            mark_apps_explicit: {
                let claimed_mark = claimed.clone();
                Rc::new(move |pkgs: &[String]| {
                    claimed_mark.borrow_mut().extend(pkgs.iter().cloned());
                })
            },
            ..super::super::Hooks::default()
        };
        (lock, guard, ShippedState { installs, claimed }, hooks)
    }

    #[test]
    fn shipped_apps_leaves_removed_apps_removed() {
        let all: Vec<String> = shipped_apps().iter().map(|app| app.pkg.clone()).collect();
        let present: Vec<&str> = all
            .iter()
            .filter(|pkg| pkg.as_str() != "kitty" && pkg.as_str() != "yazi")
            .map(|pkg| pkg.as_str())
            .collect();
        let (_lock, _guard, _state, hooks) = shipped_state(&present);
        super::super::provision::record_provisioned("kitty");
        super::super::provision::record_provisioned("yazi");
        for pkg in &present {
            super::super::provision::record_provisioned(pkg);
        }
        let result = reconcile_shipped_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("kitty"), "{result:?}");
    }

    #[test]
    fn shipped_apps_delivers_once() {
        let (_lock, _guard, state, hooks) = shipped_state(&[]);
        let result = reconcile_shipped_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(
            state.installs.borrow().len(),
            1,
            "want one transaction for the whole set"
        );
        for app in shipped_apps() {
            assert!(
                super::super::provision::provisioned().contains(&app.pkg),
                "{} installed but not ledgered",
                app.pkg
            );
        }
        let result = reconcile_shipped_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(state.installs.borrow().len(), 1, "no further install");
    }

    #[test]
    fn shipped_apps_check_only() {
        let (_lock, _guard, _state, hooks) = shipped_state(&[]);
        let result = reconcile_shipped_apps(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
    }

    #[test]
    fn shipped_apps_claims_dependency_installs() {
        let all: Vec<String> = shipped_apps().iter().map(|app| app.pkg.clone()).collect();
        let present: Vec<&str> = all.iter().map(|pkg| pkg.as_str()).collect();
        let (_lock, _guard, state, mut hooks) = shipped_state(&present);
        hooks.package_installed_as_dep = Rc::new(|name: &str| name == "kitty");
        let result = reconcile_shipped_apps(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(state.claimed.borrow().clone(), ["kitty"]);
    }

    fn write_local_pkg(root: &std::path::Path, name: &str) {
        let dir = root.join(format!("{name}-1.0-1"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("desc"),
            format!("%NAME%\n{name}\n\n%VERSION%\n1.0-1\n\n%REASON%\n0\n"),
        )
        .unwrap();
        std::fs::write(dir.join("files"), format!("%FILES%\nusr/bin/{name}\n")).unwrap();
    }

    /// Fix-mode regression: a successful install writes the package into
    /// the local DB during the reconciler, and the post-install
    /// `package_installed` checks must see that fresh state (the earlier
    /// one-shot snapshot reported "did not land").
    #[test]
    fn fix_mode_post_install_check_sees_fresh_local_db_state() {
        let _lock = env_lock();
        let home = temp_dir("shipped-home-fresh-db");
        let _guard = EnvGuard::set(&[("XDG_STATE_HOME", &home.to_string_lossy())]);
        let db_root = temp_dir("shipped-fresh-local-db");
        let apps = shipped_apps();
        let missing = apps
            .first()
            .map(|app| app.pkg.clone())
            .expect("shipped app list");
        for app in &apps {
            if app.pkg != missing {
                write_local_pkg(&db_root, &app.pkg);
            }
        }
        let claimed = Rc::new(RefCell::new(Vec::new()));
        let claimed_mark = claimed.clone();
        let install_root = db_root.clone();
        let install_pkg = missing.clone();
        let mtime_root = db_root.clone();
        // Configure the underlying commands before wiring so the wired
        // production wrappers (explicit post-mutation invalidation) are what
        // the reconciler actually calls.
        let hooks = super::super::Hooks::with_pacman_db_configured(&db_root, move |hooks| {
            hooks.mark_apps_explicit = Rc::new(move |pkgs: &[String]| {
                claimed_mark.borrow_mut().extend(pkgs.iter().cloned());
            });
            hooks.install_shipped_apps = Rc::new(move |pkgs: &[String]| {
                assert!(
                    pkgs.contains(&install_pkg),
                    "unexpected install batch {pkgs:?}"
                );
                let before = std::fs::metadata(&install_root)
                    .and_then(|meta| meta.modified())
                    .unwrap();
                for pkg in pkgs {
                    write_local_pkg(&install_root, pkg);
                }
                // Keep the local DB directory mtime unchanged: only the
                // explicit invalidation wrapper (not mtime reload) can make
                // the post-install probe see the new package.
                std::fs::File::open(&mtime_root)
                    .unwrap()
                    .set_modified(before)
                    .unwrap();
                assert_eq!(
                    std::fs::metadata(&mtime_root)
                        .and_then(|meta| meta.modified())
                        .unwrap(),
                    before,
                    "fixture failed to preserve local DB directory mtime"
                );
            });
        });
        // Prime the snapshot before the install mutation.
        assert!(
            !(hooks.package_installed)(&missing),
            "missing app already present before install"
        );
        let result = reconcile_shipped_apps(false, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::Fixed,
            "post-install check read stale DB: {result:?}"
        );
        assert!(
            result.detail.contains("installed"),
            "expected install confirmation, got {result:?}"
        );
        assert!(
            claimed.borrow().contains(&missing),
            "newly landed app was not claimed: {claimed:?}"
        );
    }
}
