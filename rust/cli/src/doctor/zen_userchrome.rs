//! Zen userChrome animations, mirroring
//! `doctor/reconcile_zen_userchrome.go`: install the Redku
//! animation sheet into each Zen profile and @import it from
//! userChrome.css, preserving the user's own rules. No-op without
//! Zen.

use std::path::PathBuf;

const ZEN_ANIMATIONS_CSS: &str =
    include_str!("../../../../ryoku/cli/internal/doctor/ryoku_animations.css");
const ZEN_ANIM_SHEET_NAME: &str = "redku-animations.css";

pub(crate) fn reconcile_zen_user_chrome(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let home = super::paths::home_dir();
    if home.is_empty() {
        return super::ok_res(redku_i18n::t("no HOME"));
    }
    let zen_root = PathBuf::from(&home).join(".config/zen");
    if !crate::sys::exists(&zen_root.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("no Zen present"));
    }
    let profiles = zen_profile_dirs(&zen_root);
    if profiles.is_empty() {
        return super::ok_res(redku_i18n::t("no Zen profile"));
    }

    let mut pending: Vec<String> = Vec::new();
    let mut did: Vec<String> = Vec::new();
    for profile in &profiles {
        let name = profile
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let chrome_dir = profile.join("chrome");
        let sheet = chrome_dir.join(ZEN_ANIM_SHEET_NAME);
        let user_css = chrome_dir.join("userChrome.css");

        if zen_file_equal(&sheet, ZEN_ANIMATIONS_CSS.as_bytes())
            && user_chrome_imports_anim(&user_css)
        {
            continue;
        }
        if check_only {
            pending.push(name);
            continue;
        }
        if let Err(err) = std::fs::create_dir_all(&chrome_dir) {
            return super::fail_res(redku_i18n::tf(
                "could not create %s: %v",
                &[&chrome_dir.to_string_lossy(), &err],
            ));
        }
        if let Err(err) = std::fs::write(&sheet, ZEN_ANIMATIONS_CSS) {
            return super::fail_res(redku_i18n::tf(
                "could not write the Redku animation sheet: %v",
                &[&err],
            ));
        }
        if let Err(err) = ensure_user_chrome_import(&user_css) {
            return super::fail_res(redku_i18n::tf(
                "could not update userChrome.css for %s: %v",
                &[&name, &err],
            ));
        }
        did.push(name);
    }

    if check_only && !pending.is_empty() {
        return super::would_res(redku_i18n::tf(
            "install browser animations for Zen profile: %s",
            &[&pending.join(", ")],
        ));
    }
    if !did.is_empty() {
        return super::fixed_res(redku_i18n::tf(
            "installed browser animations for Zen profile: %s",
            &[&did.join(", ")],
        ));
    }
    super::ok_res(redku_i18n::t("browser animations installed"))
}

/// Profile dirs (those with a prefs.js), skipping container dirs
/// like "Profile Groups".
pub(crate) fn zen_profile_dirs(root: &std::path::Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        if crate::sys::exists(&path.join("prefs.js").to_string_lossy()) {
            out.push(path);
        }
    }
    out.sort();
    out
}

fn zen_file_equal(path: &std::path::Path, want: &[u8]) -> bool {
    std::fs::read(path)
        .map(|body| body == want)
        .unwrap_or(false)
}

fn user_chrome_imports_anim(path: &std::path::Path) -> bool {
    std::fs::read_to_string(path)
        .map(|body| body.contains(ZEN_ANIM_SHEET_NAME))
        .unwrap_or(false)
}

/// Prepends the @import (CSS needs it before other rules), keeping
/// any existing content.
fn ensure_user_chrome_import(path: &std::path::Path) -> Result<(), String> {
    let existing = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.to_string()),
    };
    if String::from_utf8_lossy(&existing).contains(ZEN_ANIM_SHEET_NAME) {
        return Ok(());
    }
    let mut out = format!("@import \"{ZEN_ANIM_SHEET_NAME}\";\n").into_bytes();
    if !existing.is_empty() {
        out.push(b'\n');
        out.extend_from_slice(&existing);
    }
    std::fs::write(path, out).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn zen_user_chrome_installs_into_profiles() {
        let _lock = env_lock();
        let home = temp_dir("zen-chrome-home");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let profile = home.join(".config/zen/abcd.default");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("prefs.js"), "").unwrap();
        let chrome = profile.join("chrome");
        std::fs::create_dir_all(&chrome).unwrap();
        std::fs::write(chrome.join("userChrome.css"), ".mine { color: red; }\n").unwrap();
        // A container dir without prefs.js is skipped.
        std::fs::create_dir_all(home.join(".config/zen/Profile Groups")).unwrap();

        let hooks = super::super::Hooks::default();
        let result = reconcile_zen_user_chrome(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!chrome.join(ZEN_ANIM_SHEET_NAME).exists());

        let result = reconcile_zen_user_chrome(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(zen_file_equal(
            &chrome.join(ZEN_ANIM_SHEET_NAME),
            ZEN_ANIMATIONS_CSS.as_bytes()
        ));
        let user_css = std::fs::read_to_string(chrome.join("userChrome.css")).unwrap();
        assert!(
            user_css.starts_with("@import \"redku-animations.css\";"),
            "{user_css}"
        );
        assert!(user_css.contains(".mine { color: red; }"), "{user_css}");

        let result = reconcile_zen_user_chrome(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn zen_user_chrome_no_zen_is_ok() {
        let _lock = env_lock();
        let home = temp_dir("zen-chrome-none");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_zen_user_chrome(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("no Zen present"), "{result:?}");
    }
}
