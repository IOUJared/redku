//! The retired compositor, mirroring
//! `doctor/reconcile_retired_compositor.go`: first make a supported
//! session bootable (install the replacement variant), then remove
//! the retired stack only after the user has left that session.

use std::path::PathBuf;

/// The supported variant to migrate to: the detected provider when
/// it is a real provider, else the first installed variant, else
/// the first provider.
fn retired_compositor_target(hooks: &super::Hooks) -> String {
    let (name, _live) = (hooks.wm_detect)();
    let providers = redku_wm::detect::providers();
    if providers.contains(&name.as_str()) {
        return name;
    }
    for provider in &providers {
        if (hooks.package_installed)(&format!("redku-desktop-{provider}")) {
            return provider.to_string();
        }
    }
    providers
        .first()
        .map(|provider| provider.to_string())
        .unwrap_or_default()
}

fn artifacts_present(hooks: &super::Hooks) -> bool {
    let legacy = redku_wm::detect::retired_compositor();
    if (hooks.package_installed)(&legacy.variant_package) {
        return true;
    }
    for pkg in &legacy.packages {
        if (hooks.package_installed)(pkg) {
            return true;
        }
    }
    let home = super::paths::home_dir();
    for path in [
        PathBuf::from(crate::sys::config_home()).join(&legacy.config_dir),
        PathBuf::from(&home)
            .join(".local/bin")
            .join(&legacy.provider_binary),
        PathBuf::from(crate::sys::user_edits_dir()).join(&legacy.config_dir),
    ] {
        if crate::sys::path_present(&path.to_string_lossy()) {
            return true;
        }
    }
    false
}

fn retired_compositor_fix(hooks: &super::Hooks, target: &str, live: bool) -> String {
    let legacy = redku_wm::detect::retired_compositor();
    let target_pkg = format!("redku-desktop-{target}");
    if live || !(hooks.package_installed)(&legacy.variant_package) {
        return format!("sudo pacman -S --needed --noconfirm {target_pkg}");
    }
    let mut parts = vec![
        format!("sudo pacman -Sw --needed --noconfirm {target_pkg}"),
        format!("sudo pacman -Rdd --noconfirm {}", legacy.variant_package),
        format!("sudo pacman -S --needed --noconfirm {target_pkg}"),
    ];
    if !legacy.packages.is_empty() {
        parts.push(format!(
            "sudo pacman -Rns --noconfirm {}",
            legacy.packages.join(" ")
        ));
    }
    parts.join(" && ")
}

fn install_replacement_variant(
    hooks: &super::Hooks,
    target: &str,
    live: bool,
) -> Result<(), String> {
    let legacy = redku_wm::detect::retired_compositor();
    let target_pkg = format!("redku-desktop-{target}");
    if (hooks.package_installed)(&target_pkg) {
        return Ok(());
    }
    if live || !(hooks.package_installed)(&legacy.variant_package) {
        return (hooks.retired_compositor_run)(&[
            "pacman",
            "-S",
            "--needed",
            "--noconfirm",
            &target_pkg,
        ]);
    }
    (hooks.retired_compositor_run)(&["pacman", "-Sw", "--needed", "--noconfirm", &target_pkg])?;
    (hooks.retired_compositor_run)(&["pacman", "-Rdd", "--noconfirm", &legacy.variant_package])?;
    (hooks.retired_compositor_run)(&["pacman", "-S", "--needed", "--noconfirm", &target_pkg])
}

fn remove_retired_compositor(hooks: &super::Hooks) -> Result<(), String> {
    let legacy = redku_wm::detect::retired_compositor();
    if (hooks.package_installed)(&legacy.variant_package) {
        (hooks.retired_compositor_run)(&[
            "pacman",
            "-Rdd",
            "--noconfirm",
            &legacy.variant_package,
        ])?;
    }
    let installed: Vec<&str> = legacy
        .packages
        .iter()
        .map(String::as_str)
        .filter(|pkg| (hooks.package_installed)(pkg))
        .collect();
    if !installed.is_empty() {
        let mut argv: Vec<&str> = vec!["pacman", "-Rns", "--noconfirm"];
        argv.extend(installed);
        (hooks.retired_compositor_run)(&argv)?;
    }
    let home = super::paths::home_dir();
    let config_dir = PathBuf::from(crate::sys::config_home()).join(&legacy.config_dir);
    remove_all(&config_dir)?;
    let binary = PathBuf::from(&home)
        .join(".local/bin")
        .join(&legacy.provider_binary);
    match std::fs::remove_file(&binary) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.to_string()),
    }
    shelve_retired_edits(&legacy.config_dir)
}

/// Moves the user's edits for a retired compositor out of the overlay.
/// Every update laid them back, and with them the config just removed.
fn shelve_retired_edits(dir: &str) -> Result<(), String> {
    let edits = PathBuf::from(crate::sys::user_edits_dir()).join(dir);
    if !crate::sys::path_present(&edits.to_string_lossy()) {
        return Ok(());
    }
    let data_home = crate::sys::xdg("XDG_DATA_HOME", ".local/share");
    let shelf = PathBuf::from(data_home)
        .join("redku")
        .join("retired")
        .join(format!("{dir}-edits-{}", crate::sys::now_compact_utc()));
    if let Some(parent) = shelf.parent() {
        crate::sys::make_dir_all_0755(parent)?;
    }
    std::fs::rename(&edits, &shelf).map_err(|err| err.to_string())
}

fn remove_all(path: &std::path::Path) -> Result<(), String> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
    .map_err(|err| err.to_string())
}

pub(crate) fn reconcile_retired_compositor(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let manager = (hooks.package_manager)().unwrap_or_default();
    if manager != "pacman" {
        return super::ok_res(redku_i18n::t(
            "retired compositor package migration is not applicable on this host",
        ));
    }
    if !artifacts_present(hooks) {
        return super::ok_res(redku_i18n::t("no retired compositor artifacts present"));
    }
    let target = retired_compositor_target(hooks);
    let live = redku_wm::detect::retired_compositor_live();
    let fix = retired_compositor_fix(hooks, &target, live);
    if check_only {
        return super::would_res(redku_i18n::tf(
            "retired compositor artifacts need migration to %s",
            &[&target],
        ))
        .with_fix(fix);
    }
    if let Err(err) = install_replacement_variant(hooks, &target, live) {
        return super::fail_res(redku_i18n::tf(
            "could not install the %s desktop variant: %v",
            &[&target, &err],
        ))
        .with_fix(fix);
    }
    if live {
        return super::warn_res(redku_i18n::tf(
            "installed the %s desktop variant; log into it before the retired compositor is removed",
            &[&target],
        ));
    }
    if let Err(err) = remove_retired_compositor(hooks) {
        return super::fail_res(redku_i18n::tf(
            "could not remove the retired compositor: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::tf(
        "migrated to the %s desktop variant and removed the retired compositor",
        &[&target],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    #[test]
    fn retired_compositor_swaps_variant_before_cleanup() {
        let _lock = env_lock();
        let home = temp_dir("retired-compositor-home");
        let config = home.join(".config");
        let legacy = redku_wm::detect::retired_compositor();
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            (
                "XDG_DATA_HOME",
                &home.join(".local/share").to_string_lossy(),
            ),
            ("REDKU_WM", "hyprland"),
            ("MANGO_INSTANCE_SIGNATURE", ""),
        ]);
        let config_dir = config.join(&legacy.config_dir);
        std::fs::create_dir_all(&config_dir).unwrap();
        let edits_dir = config
            .join("redku")
            .join("user_edits")
            .join(&legacy.config_dir);
        std::fs::create_dir_all(&edits_dir).unwrap();
        std::fs::write(edits_dir.join("mine.lua"), "-- mine\n").unwrap();
        let binary = home.join(".local/bin").join(&legacy.provider_binary);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "").unwrap();

        let installed = Rc::new(RefCell::new(HashSet::from([
            legacy.variant_package.clone(),
            legacy.packages[0].clone(),
        ])));
        let calls = Rc::new(RefCell::new(Vec::<Vec<String>>::new()));
        let installed_run = installed.clone();
        let calls_run = calls.clone();
        let hooks = super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            package_installed: Rc::new({
                let installed = installed.clone();
                move |name: &str| installed.borrow().contains(name)
            }),
            wm_detect: Rc::new(|| ("hyprland".to_string(), true)),
            retired_compositor_run: Rc::new(move |args: &[&str]| {
                calls_run
                    .borrow_mut()
                    .push(args.iter().map(|s| s.to_string()).collect());
                if args.len() >= 4 && args[1] == "-Rdd" {
                    installed_run.borrow_mut().remove(args[args.len() - 1]);
                }
                if args.len() >= 4 && args[1] == "-Rns" {
                    for pkg in &args[3..] {
                        installed_run.borrow_mut().remove(*pkg);
                    }
                }
                if args.len() >= 2 && args[1] == "-S" {
                    installed_run
                        .borrow_mut()
                        .insert(args[args.len() - 1].to_string());
                }
                Ok(())
            }),
            ..super::super::Hooks::default()
        };

        let result = reconcile_retired_compositor(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let calls = calls.borrow().clone();
        let rows: Vec<&[&str]> = vec![
            &[
                "pacman",
                "-Sw",
                "--needed",
                "--noconfirm",
                "redku-desktop-hyprland",
            ],
            &["pacman", "-Rdd", "--noconfirm", "redku-desktop-mango"],
            &[
                "pacman",
                "-S",
                "--needed",
                "--noconfirm",
                "redku-desktop-hyprland",
            ],
            &["pacman", "-Rns", "--noconfirm", "mangowm"],
        ];
        let expected: Vec<Vec<String>> = rows
            .iter()
            .map(|row| row.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert_eq!(calls, expected);
        assert!(!config_dir.exists(), "legacy config dir survived");
        assert!(!binary.exists(), "legacy binary survived");
        assert!(!edits_dir.exists(), "retired overlay edits survived");
        let shelf_root = home.join(".local/share/redku/retired");
        let shelved: Vec<_> = std::fs::read_dir(&shelf_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(shelved.len(), 1, "edits shelf: {shelved:?}");
        assert_eq!(
            std::fs::read_to_string(shelved[0].path().join("mine.lua")).unwrap(),
            "-- mine\n"
        );
        let installed_now = installed.borrow().clone();
        assert!(installed_now.contains("redku-desktop-hyprland"));
        assert!(!installed_now.contains("redku-desktop-mango"));
    }
}
