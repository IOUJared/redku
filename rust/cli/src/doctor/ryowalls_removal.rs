//! Sweep the sunset ryowalls app's per-user leftovers, mirroring
//! `doctor/reconcile_ryowalls_removal.go`: the launcher on PATH, its
//! launcher entry, its Quickshell config, and its thumbnail cache.
//! Only paths that are unmistakably ryowalls' are swept; the shared
//! redku-wallpaper state and every user's own wallpapers are never
//! touched. No-op once clean; idempotent.

use std::path::PathBuf;

/// The per-user paths the sunset ryowalls app leaves behind. Every
/// entry is app-specific, so removing it can never hit the shared
/// wallpaper state or a user's wallpapers.
pub(crate) fn ryowalls_leftovers() -> Vec<PathBuf> {
    let data = crate::sys::xdg("XDG_DATA_HOME", ".local/share");
    vec![
        PathBuf::from(super::paths::home_dir()).join(".local/bin/ryowalls"),
        PathBuf::from(&data).join("applications/ryowalls.desktop"),
        PathBuf::from(&data).join("icons/hicolor/scalable/apps/ryowalls.svg"),
        PathBuf::from(crate::sys::config_home()).join("quickshell/ryowalls"),
        PathBuf::from(crate::sys::xdg("XDG_CACHE_HOME", ".cache")).join("redku/ryowalls"),
    ]
}

pub(crate) fn reconcile_ryowalls_removal(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let present: Vec<PathBuf> = ryowalls_leftovers()
        .into_iter()
        .filter(|path| crate::sys::exists(&path.to_string_lossy()))
        .collect();
    if present.is_empty() {
        return super::ok_res(redku_i18n::t("no ryowalls leftovers to sweep"));
    }
    if check_only {
        let names: Vec<String> = present
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        return super::would_res(redku_i18n::tf(
            "stale ryowalls leftovers from the sunset app remain: %s",
            &[&super::paths::tilde_list(&names)],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor removes the ryowalls launcher, launcher entry, config and cache",
        ));
    }
    let mut removed: Vec<String> = Vec::new();
    for path in &present {
        if let Err(err) = remove_all(path) {
            return super::fail_res(redku_i18n::tf(
                "could not remove %s: %v",
                &[&super::paths::tilde_of(&path.to_string_lossy()), &err],
            ));
        }
        removed.push(super::paths::tilde_of(&path.to_string_lossy()));
    }
    super::fixed_res(redku_i18n::tf(
        "swept the sunset ryowalls app leftovers: %s",
        &[&removed.join(", ")],
    ))
}

fn remove_all(path: &std::path::Path) -> Result<(), String> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
    .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn ryowalls_removal_sweeps_leftovers() {
        let _lock = env_lock();
        let home = temp_dir("ryowalls-home");
        let data = home.join(".local/share");
        let cache = home.join(".cache");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CACHE_HOME", &cache.to_string_lossy()),
            ("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy()),
        ]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_ryowalls_removal(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Plant every leftover plus a neighbour that must survive.
        for path in ryowalls_leftovers() {
            if path.ends_with("ryowalls") && path.is_relative() {
                std::fs::create_dir_all(&path).unwrap();
                std::fs::write(path.join("junk"), "").unwrap();
            } else if path.extension().is_some() || path.ends_with("ryowalls") {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "").unwrap();
            }
        }
        let keep = home.join(".local/share/applications/keep.desktop");
        std::fs::create_dir_all(keep.parent().unwrap()).unwrap();
        std::fs::write(&keep, "").unwrap();
        let wallpaper_state = home.join(".local/state/redku-wallpaper");
        std::fs::create_dir_all(wallpaper_state.parent().unwrap()).unwrap();
        std::fs::write(&wallpaper_state, "").unwrap();

        let result = reconcile_ryowalls_removal(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        let result = reconcile_ryowalls_removal(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        for path in ryowalls_leftovers() {
            assert!(!path.exists(), "leftover survived: {}", path.display());
        }
        assert!(keep.exists(), "unrelated desktop entry was swept");
        assert!(wallpaper_state.exists(), "shared wallpaper state was swept");
    }
}
