//! The follow-wallpaper default, mirroring
//! `doctor/reconcile_theme_follow.go`: theme.json follows the
//! wallpaper unless a curated static palette is locked. Boxes
//! carrying followWallpaper=false with nothing locked are restored
//! to the default once; a locked palette, or follow turned off
//! afterwards, is a choice and stands.

use std::path::PathBuf;

fn theme_follow_marker() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku/migrations/theme-follow-default")
}

/// Whether a palette name locks a curated scheme, as opposed to the
/// two dynamic variants that follow the wallpaper.
pub(crate) fn static_palette_name(name: &str) -> bool {
    !matches!(name, "" | "mono" | "Default" | "Wallpaper")
}

/// Whether one theme.json needs the default restored. None for a
/// document that cannot be read as an object.
pub(crate) fn theme_follow_heal(raw: &str) -> Option<bool> {
    let doc: serde_json::Map<String, serde_json::Value> = serde_json::from_str(raw).ok()?;
    match doc.get("followWallpaper").and_then(|value| value.as_bool()) {
        None => {
            // Absent (defaults to on) or non-bool: not healable drift.
            // Go treats a non-bool as "already following" (isBool false).
            Some(false)
        }
        Some(true) => Some(false),
        Some(false) => {
            for key in ["theme", "scheme"] {
                if let Some(name) = doc.get(key).and_then(|value| value.as_str()) {
                    if static_palette_name(name) {
                        return Some(false); // a locked palette is a deliberate look
                    }
                }
            }
            Some(true)
        }
    }
}

pub(crate) fn reconcile_theme_follow_default(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let marker = theme_follow_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("follow-wallpaper default already reconciled"));
    }
    let mark = |check_only: bool| {
        if !check_only {
            let _ = super::snapper::mark_migration(&marker.to_string_lossy());
        }
    };
    let store = PathBuf::from(crate::sys::config_home()).join("redku/theme.json");
    if !crate::sys::exists(&store.to_string_lossy()) {
        mark(check_only); // no master on disk: a missing file already follows
        return super::ok_res(redku_i18n::t(
            "no theme master; colours follow the wallpaper by default",
        ));
    }
    let raw = super::report::read_file_safe(&store.to_string_lossy());
    let heal = theme_follow_heal(&raw);
    if heal != Some(true) {
        mark(check_only);
        return super::ok_res(redku_i18n::t(
            "colours follow the wallpaper, or a palette is locked by choice",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "colours are pinned off the wallpaper with no palette locked; the default would follow it",
        ))
        .with_fix("redku doctor");
    }
    let mut doc: serde_json::Map<String, serde_json::Value> =
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => {
                return super::fail_res(redku_i18n::tf(
                    "could not read %s",
                    &[&store.to_string_lossy()],
                ));
            }
        };
    doc.insert("followWallpaper".to_string(), serde_json::Value::Bool(true));
    let mut text = super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(doc));
    text.push('\n');
    if let Err(err) = super::desktop_store::write_store(&store.to_string_lossy(), text.as_bytes()) {
        return super::fail_res(redku_i18n::tf(
            "could not save the theme master: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    mark(check_only);
    super::fixed_res(redku_i18n::t("colours follow the wallpaper again"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn theme_follow_heal_cases() {
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":false}"#),
            Some(true)
        );
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":true}"#),
            Some(false)
        );
        assert_eq!(theme_follow_heal(r#"{}"#), Some(false));
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":false,"theme":"mono"}"#),
            Some(true)
        );
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":false,"theme":"Dracula"}"#),
            Some(false)
        );
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":false,"scheme":"Nord"}"#),
            Some(false)
        );
        assert_eq!(theme_follow_heal("not json"), None);
        assert_eq!(
            theme_follow_heal(r#"{"followWallpaper":"no"}"#),
            Some(false)
        );
    }

    fn theme_home(
        body: Option<&str>,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("theme-follow-home");
        let config = home.join(".config");
        let state = home.join(".local/state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        let dir = config.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("theme.json");
        if let Some(body) = body {
            std::fs::write(&store, body).unwrap();
        }
        (
            lock,
            guard,
            store,
            state.join("redku/migrations/theme-follow-default"),
        )
    }

    #[test]
    fn theme_follow_heals_once() {
        let (_lock, _guard, store, marker) =
            theme_home(Some(r#"{"followWallpaper":false,"gtkTheme":"adw"}"#));
        let hooks = super::super::Hooks::default();
        let result = reconcile_theme_follow_default(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!marker.exists());
        let result = reconcile_theme_follow_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        assert_eq!(parsed["followWallpaper"], true);
        assert_eq!(parsed["gtkTheme"], "adw");
        assert!(marker.exists());
        let result = reconcile_theme_follow_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
