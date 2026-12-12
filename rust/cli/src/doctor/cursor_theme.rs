//! The cursor theme, mirroring `reconcileCursorTheme` in
//! `doctor/doctor.go`: keep the desktop pointing at a cursor theme
//! that is actually on disk. The fix is config-side — reset
//! desktop.json to the guaranteed default — never a pacman call.
//! When even the default is absent (a dev checkout with no package)
//! there is nothing config can heal, so it only warns.

use std::path::PathBuf;

const DEFAULT_CURSOR_THEME: &str = "Bibata-Modern-Ice";

/// Writes the store through shell_config's tmp+rename helper (the Go
/// tmp/replace failure wording is shared).
fn write_store(path: &str, bytes: &[u8]) -> Result<(), super::RecResult> {
    super::shell_config::rewrite_shell_json(path, bytes)
}

/// The XCursor theme search path, in load order.
pub(crate) fn cursor_search_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/share/icons"),
        PathBuf::from(crate::sys::home()).join(".local/share/icons"),
        PathBuf::from(crate::sys::home()).join(".icons"),
    ]
}

/// Is <theme>/cursors present under any search dir? A bare theme dir
/// with no cursors/ is an index-only stub the loader cannot use.
pub(crate) fn cursor_theme_installed(theme: &str, dirs: &[std::path::PathBuf]) -> bool {
    if theme.is_empty() {
        return false;
    }
    dirs.iter()
        .any(|dir| crate::sys::exists(&dir.join(theme).join("cursors").to_string_lossy()))
}

/// The theme + size the desktop actually loads = the Hub override in
/// desktop.json when set, else the shipped default. Pure, so the
/// converge decision is unit-testable without a live desktop.
pub(crate) fn configured_cursor(raw: &[u8]) -> (String, i32) {
    let mut theme = DEFAULT_CURSOR_THEME.to_string();
    let mut size = 24;
    if let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(raw) {
        if let Some(cursor) = parsed
            .get("desktop")
            .and_then(|desktop| desktop.get("cursor"))
        {
            if let Some(value) = cursor.get("theme").and_then(|v| v.as_str()) {
                if !value.is_empty() {
                    theme = redku_wm::cursor::resolve_cursor_theme(value);
                }
            }
            if let Some(value) = cursor.get("size").and_then(|v| v.as_i64()) {
                if value > 0 {
                    size = value as i32;
                }
            }
        }
    }
    (theme, size)
}

/// Rewrites desktop.cursor.theme to `def`, leaving every other key
/// (size, the rest of the store) intact. Pure and idempotent.
pub(crate) fn reset_cursor_theme(raw: &[u8], def: &str) -> Result<Vec<u8>, String> {
    let mut cfg: serde_json::Map<String, serde_json::Value> =
        if String::from_utf8_lossy(raw).trim().is_empty() {
            serde_json::Map::new()
        } else {
            super::shell_config::parse_top_object(raw)?
        };
    let desktop = cfg
        .entry("desktop".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !desktop.is_object() {
        *desktop = serde_json::Value::Object(serde_json::Map::new());
    }
    let desktop_map = desktop.as_object_mut().expect("object");
    let cursor = desktop_map
        .entry("cursor".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !cursor.is_object() {
        *cursor = serde_json::Value::Object(serde_json::Map::new());
    }
    cursor.as_object_mut().expect("object").insert(
        "theme".to_string(),
        serde_json::Value::String(def.to_string()),
    );
    let mut text = super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(cfg));
    text.push('\n');
    Ok(text.into_bytes())
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

pub(crate) fn reconcile_cursor_theme(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if (hooks.wm_detect)().0.is_empty() {
        return super::ok_res(redku_i18n::t("no window manager provider"));
    }
    let dirs = cursor_search_dirs();
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    let raw = std::fs::read(&store).unwrap_or_default();
    let (theme, size) = configured_cursor(&raw);
    if cursor_theme_installed(&theme, &dirs) {
        return super::ok_res(redku_i18n::tf(
            "configured cursor theme %s is installed",
            &[&quoted(&theme)],
        ));
    }
    if !cursor_theme_installed(DEFAULT_CURSOR_THEME, &dirs) {
        // The package default is missing too: no config edit can
        // conjure the theme files, and doctor never drives pacman.
        return super::warn_res(redku_i18n::tf(
            "cursor theme %s is missing on disk and so is the default %s; the pointer falls back to a bitmap",
            &[&quoted(&theme), &quoted(DEFAULT_CURSOR_THEME)],
        ))
        .with_fix((hooks.install_advice)(&["redku-cursors".to_string()]));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "cursor theme %s missing on disk; would reset to %s",
            &[&quoted(&theme), &DEFAULT_CURSOR_THEME],
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor resets it to %s; re-pick your theme in the Hub after installing it",
            &[&DEFAULT_CURSOR_THEME],
        ));
    }
    let out = match reset_cursor_theme(&raw, DEFAULT_CURSOR_THEME) {
        Ok(out) => out,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "cursor theme %s missing on disk and desktop.json does not parse (%v)",
                &[&quoted(&theme), &err],
            ))
            .with_fix(redku_i18n::tf(
                "set desktop.cursor.theme to %s in %s",
                &[&DEFAULT_CURSOR_THEME, &store],
            ));
        }
    };
    if let Err(result) = write_store(&store, &out) {
        return result;
    }
    // Best-effort live apply; no-ops off a running session.
    let _ = redku_wm::Client::open().act("cursor.set", &[DEFAULT_CURSOR_THEME, &size.to_string()]);
    super::fixed_res(redku_i18n::tf(
        "cursor theme %s missing on disk; reset to %s (re-pick your theme in the Hub after installing it)",
        &[&quoted(&theme), &DEFAULT_CURSOR_THEME],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn configured_cursor_defaults_and_overrides() {
        let (theme, size) =
            configured_cursor(br#"{"desktop":{"cursor":{"theme":"Bibata","size":32}}}"#);
        assert_eq!(theme, redku_wm::cursor::resolve_cursor_theme("Bibata"));
        assert_eq!(size, 32);
        let (theme, size) = configured_cursor(b"not json");
        assert_eq!(theme, DEFAULT_CURSOR_THEME);
        assert_eq!(size, 24);
        let (theme, size) = configured_cursor(b"{}");
        assert_eq!(theme, DEFAULT_CURSOR_THEME);
        assert_eq!(size, 24);
    }

    #[test]
    fn reset_cursor_theme_preserves_other_keys() {
        let raw = br#"{"desktop":{"cursor":{"theme":"Gone","size":32},"input":{"kbLayout":"us"}},"wm":{}}"#;
        let out = reset_cursor_theme(raw, DEFAULT_CURSOR_THEME).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["desktop"]["cursor"]["theme"], DEFAULT_CURSOR_THEME);
        assert_eq!(parsed["desktop"]["cursor"]["size"], 32);
        assert_eq!(parsed["desktop"]["input"]["kbLayout"], "us");
        // Idempotent.
        let out2 = reset_cursor_theme(&out, DEFAULT_CURSOR_THEME).unwrap();
        assert_eq!(out, out2);
        // Empty store seeds the shape.
        let out = reset_cursor_theme(b"", DEFAULT_CURSOR_THEME).unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["desktop"]["cursor"]["theme"], DEFAULT_CURSOR_THEME);
    }

    #[test]
    fn cursor_theme_installed_needs_cursors_dir() {
        let root = temp_dir("cursor-dirs");
        let theme_dir = root.join("Bibata-Modern-Ice");
        std::fs::create_dir_all(&theme_dir).unwrap();
        assert!(!cursor_theme_installed(
            "Bibata-Modern-Ice",
            std::slice::from_ref(&root)
        ));
        std::fs::create_dir_all(theme_dir.join("cursors")).unwrap();
        assert!(cursor_theme_installed(
            "Bibata-Modern-Ice",
            std::slice::from_ref(&root)
        ));
        assert!(!cursor_theme_installed("", std::slice::from_ref(&root)));
    }

    #[test]
    fn reconcile_cursor_theme_resets_missing_theme() {
        let _lock = env_lock();
        let home = temp_dir("cursor-home");
        let config = home.join(".config");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        // Default theme present on disk (under the home search dir),
        // configured theme absent.
        let default_dir = home.join(".local/share/icons/Bibata-Modern-Ice/cursors");
        std::fs::create_dir_all(&default_dir).unwrap();
        let redku_dir = config.join("redku");
        std::fs::create_dir_all(&redku_dir).unwrap();
        let store = redku_dir.join("desktop.json");
        std::fs::write(
            &store,
            br#"{"desktop":{"cursor":{"theme":"GoneTheme","size":24}}}"#,
        )
        .unwrap();
        let hooks = super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), true)),
            ..super::super::Hooks::default()
        };
        let result = reconcile_cursor_theme(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_cursor_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let raw = std::fs::read(&store).unwrap();
        let (theme, _) = configured_cursor(&raw);
        assert_eq!(theme, DEFAULT_CURSOR_THEME);
    }
}
