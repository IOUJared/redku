//! The desktop settings store, mirroring
//! `doctor/reconcile_desktop_store.go`: the Hub-owned hypr.json
//! becomes desktop.json, its top-level fields re-rooted under
//! desktop.* (intent every compositor honours) and wm.hyprland.*
//! (this compositor's exclusives). It runs before any reconciler
//! that reads desktop.json so those see migrated data. Idempotent.
//! Also carries the retired cursor leaf strip from the same file.

use serde_json::{Map, Value};

fn wm_hyprland_roots(key: &str) -> bool {
    matches!(
        key,
        "dwindle" | "master" | "anim" | "layerRules" | "plugins"
    )
}

fn store_paths() -> (String, String) {
    let old = format!("{}/redku/hypr.json", crate::sys::config_home());
    let neu = format!("{}/redku/desktop.json", crate::sys::config_home());
    (old, neu)
}

pub(crate) fn reconcile_desktop_store(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let (old, neu) = store_paths();
    if !crate::sys::exists(&old) {
        return super::ok_res(redku_i18n::t(
            "settings store is on the neutral desktop.json",
        ));
    }
    // The Hub writes desktop.json now. An old file beside it is
    // residue from an older build or a hand edit, so its fields are
    // folded in before it goes: dropping the file outright lost
    // whatever had been set only there.
    if crate::sys::exists(&neu) {
        if check_only {
            return super::would_res(redku_i18n::t(
                "the retired hypr.json lingers beside desktop.json",
            ))
            .with_fix(redku_i18n::t("redku doctor migrates it to desktop.json"));
        }
        let raw = match std::fs::read(&old) {
            Ok(raw) => raw,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not read hypr.json to migrate it: %v",
                    &[&err],
                ));
            }
        };
        let merged = match merge_desktop_store(&neu, &raw) {
            Ok(merged) => merged,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "hypr.json does not parse, so it cannot be migrated: %v",
                    &[&err],
                ))
                .with_fix(redku_i18n::tf(
                    "fix or delete %s, then re-run redku doctor",
                    &[&old],
                ));
            }
        };
        if let Err(err) = write_store(&neu, &merged) {
            return super::fail_res(redku_i18n::tf("could not write desktop.json: %v", &[&err]));
        }
        if let Err(err) = std::fs::remove_file(&old) {
            return super::warn_res(redku_i18n::tf(
                "migrated settings to desktop.json but could not remove the old hypr.json: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::tf("delete %s by hand", &[&old]));
        }
        return super::fixed_res(redku_i18n::t(
            "migrated the settings store from hypr.json to desktop.json",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "settings live in the retired hypr.json; the Hub reads desktop.json now",
        ))
        .with_fix(redku_i18n::t("redku doctor migrates it to desktop.json"));
    }
    let raw = match std::fs::read(&old) {
        Ok(raw) => raw,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not read hypr.json to migrate it: %v",
                &[&err],
            ));
        }
    };
    let migrated = match migrate_desktop_store(&raw) {
        Ok(migrated) => migrated,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "hypr.json does not parse, so it cannot be migrated: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::tf(
                "fix or delete %s, then re-run redku doctor",
                &[&old],
            ));
        }
    };
    if let Err(err) = write_store(&neu, &migrated) {
        return super::fail_res(redku_i18n::tf("could not write desktop.json: %v", &[&err]));
    }
    if let Err(err) = std::fs::read(&neu) {
        return super::fail_res(redku_i18n::tf(
            "wrote desktop.json but it is unreadable: %v",
            &[&err],
        ));
    }
    if let Err(err) = std::fs::remove_file(&old) {
        return super::warn_res(redku_i18n::tf(
            "migrated settings to desktop.json but could not remove the old hypr.json: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::tf("delete %s by hand", &[&old]));
    }
    super::fixed_res(redku_i18n::t(
        "migrated the settings store from hypr.json to desktop.json",
    ))
}

/// Re-roots the flat hypr.json fields into the namespaced
/// desktop.json shape: Hyprland exclusives under wm.hyprland.*,
/// everything else under desktop.* (the reader merges both, so an
/// unknown field is still honoured).
pub(crate) fn migrate_desktop_store(raw: &[u8]) -> Result<Vec<u8>, String> {
    let old: Map<String, Value> = if String::from_utf8_lossy(raw).trim().is_empty() {
        Map::new()
    } else {
        super::shell_config::parse_top_object(raw)?
    };
    let mut desktop = Map::new();
    let mut hyprland = Map::new();
    for (key, value) in old {
        if wm_hyprland_roots(&key) {
            hyprland.insert(key, value);
        } else {
            desktop.insert(key, value);
        }
    }
    let mut wm_map = Map::new();
    wm_map.insert("hyprland".to_string(), Value::Object(hyprland));
    let mut out = Map::new();
    out.insert("desktop".to_string(), Value::Object(desktop));
    out.insert("wm".to_string(), Value::Object(wm_map));
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(out));
    text.push('\n');
    Ok(text.into_bytes())
}

/// Folds a legacy hypr.json into the store that already exists,
/// re-rooting the old fields on the way. Where both files carry the
/// same leaf the store wins, so a Hub-written value is never rolled
/// back; a leaf only the old file has is kept rather than dropped.
/// (`deep_merge(legacy, stored)`: stored writes over legacy, recursing
/// where both sides hold objects.)
pub(crate) fn merge_desktop_store(store_path: &str, legacy_raw: &[u8]) -> Result<Vec<u8>, String> {
    let migrated = migrate_desktop_store(legacy_raw)?;
    let mut legacy = super::shell_config::parse_top_object(&migrated)?;
    let cur = std::fs::read(store_path).map_err(|err| err.to_string())?;
    let stored: Map<String, Value> = if String::from_utf8_lossy(&cur).trim().is_empty() {
        Map::new()
    } else {
        super::shell_config::parse_top_object(&cur)?
    };
    deep_merge(&mut legacy, &stored);
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(legacy));
    text.push('\n');
    Ok(text.into_bytes())
}

/// Writes every key of `src` into `dst`, recursing where both sides
/// hold a JSON object so sibling keys are preserved, and overwriting
/// otherwise. Mirrors `deepMerge`.
pub(crate) fn deep_merge(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (key, src_value) in src {
        if let (Value::Object(src_map), Some(Value::Object(dst_map))) =
            (src_value, dst.get_mut(key))
        {
            deep_merge(dst_map, src_map);
            continue;
        }
        dst.insert(key.clone(), src_value.clone());
    }
}

/// Atomically replaces a settings store file.
fn write_store(path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = format!("{path}.redku-tmp");
    std::fs::write(&tmp, data).map_err(|err| err.to_string())?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(())
}

/// Drops desktop.cursor.material from the store. The Material Bibata
/// toggle was retired: "Follow the wallpaper" in the theme pick is
/// the same feature, and the toggle's key had no reader left.
#[allow(dead_code)] // registered at its Go position with the clickfinger batch
pub(crate) fn reconcile_retired_cursor_leaf(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let (_, store) = store_paths();
    if !crate::sys::exists(&store) {
        return super::ok_res(redku_i18n::t("no desktop settings store"));
    }
    let raw = match std::fs::read(&store) {
        Ok(raw) => raw,
        Err(err) => {
            return super::fail_res(redku_i18n::tf("could not read desktop.json: %v", &[&err]));
        }
    };
    let (out, changed) = match strip_cursor_material(&raw) {
        Ok(pair) => pair,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "desktop.json does not parse, so the retired cursor key cannot be dropped: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::tf(
                "fix or delete %s, then re-run redku doctor",
                &[&store],
            ));
        }
    };
    if !changed {
        return super::ok_res(redku_i18n::t("no retired cursor keys in the store"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "desktop.cursor.material is retired; would drop it from the store",
        ))
        .with_fix(redku_i18n::t("redku doctor drops it"));
    }
    if let Err(err) = write_store(&store, &out) {
        return super::fail_res(redku_i18n::tf("could not write desktop.json: %v", &[&err]));
    }
    super::fixed_res(redku_i18n::t(
        "dropped the retired desktop.cursor.material key",
    ))
}

/// Removes desktop.cursor.material from a store document. Pure, so
/// the decision is unit-testable without a live desktop.
pub(crate) fn strip_cursor_material(raw: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let mut cfg = super::shell_config::parse_top_object(raw)?;
    let Some(desktop) = cfg.get_mut("desktop").and_then(Value::as_object_mut) else {
        return Ok((raw.to_vec(), false));
    };
    let Some(cursor) = desktop.get_mut("cursor").and_then(Value::as_object_mut) else {
        return Ok((raw.to_vec(), false));
    };
    if cursor.remove("material").is_none() {
        return Ok((raw.to_vec(), false));
    }
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(cfg));
    text.push('\n');
    Ok((text.into_bytes(), true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn migrate_desktop_store_cases() {
        let old = br#"{
		"cursor": {"theme": "Bibata", "size": 24},
		"input": {"kbLayout": "us"},
		"plugins": {"hyprbars": {"enabled": true}},
		"anim": {"items": []},
		"windowRules": ["float,^(pavucontrol)$"]
	}"#;
        let out = migrate_desktop_store(old).unwrap();
        let got: Value = serde_json::from_slice(&out).unwrap();
        for key in ["cursor", "input", "windowRules"] {
            assert!(
                got["desktop"].get(key).is_some(),
                "{key} must re-root under desktop.*"
            );
        }
        for key in ["plugins", "anim"] {
            assert!(
                got["wm"]["hyprland"].get(key).is_some(),
                "{key} must re-root under wm.hyprland.*"
            );
            assert!(
                got["desktop"].get(key).is_none(),
                "{key} leaked into desktop.*"
            );
        }
    }

    fn desktop_store_home() -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        std::path::PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("desktop-store");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[("XDG_CONFIG_HOME", &config.to_string_lossy())]);
        (lock, guard, config.join("redku"))
    }

    #[test]
    fn reconcile_desktop_store_migrates_and_removes_old() {
        let (_lock, _guard, redku) = desktop_store_home();
        std::fs::create_dir_all(&redku).unwrap();
        let old = redku.join("hypr.json");
        let neu = redku.join("desktop.json");
        std::fs::write(
            &old,
            br#"{"cursor":{"theme":"Bibata"},"plugins":{"hyprbars":{"enabled":true}}}"#,
        )
        .unwrap();
        let hooks = super::super::Hooks::default();

        let result = reconcile_desktop_store(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!neu.exists(), "check-only must not write desktop.json");

        let result = reconcile_desktop_store(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            !old.exists(),
            "old hypr.json must be removed after migration"
        );
        assert!(neu.exists(), "desktop.json must exist after migration");
        let raw = std::fs::read(&neu).unwrap();
        let parsed: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(parsed["desktop"]["cursor"]["theme"], "Bibata");

        let result = reconcile_desktop_store(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn reconcile_desktop_store_keeps_newer_desktop_json() {
        let (_lock, _guard, redku) = desktop_store_home();
        std::fs::create_dir_all(&redku).unwrap();
        std::fs::write(
            redku.join("hypr.json"),
            br#"{"cursor":{"theme":"Old"},"apps":{"browser":"google-chrome-stable"}}"#,
        )
        .unwrap();
        std::fs::write(
            redku.join("desktop.json"),
            br#"{"desktop":{"cursor":{"theme":"New"}}}"#,
        )
        .unwrap();
        let hooks = super::super::Hooks::default();

        let result = reconcile_desktop_store(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            !redku.join("hypr.json").exists(),
            "stale hypr.json must be removed"
        );
        let raw = std::fs::read(redku.join("desktop.json")).unwrap();
        let parsed: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            parsed["desktop"]["cursor"]["theme"], "New",
            "Hub's desktop.json must be preserved"
        );
        // A key only the old file carried survives the fold.
        assert_eq!(
            parsed["desktop"]["apps"]["browser"], "google-chrome-stable",
            "legacy-only app role must survive"
        );
    }

    #[test]
    fn strip_cursor_material_cases() {
        let raw = br#"{"desktop":{"cursor":{"theme":"Bibata","material":true}}}"#;
        let (out, changed) = strip_cursor_material(raw).unwrap();
        assert!(changed);
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert!(parsed["desktop"]["cursor"].get("material").is_none());
        let (_, changed) = strip_cursor_material(&out).unwrap();
        assert!(!changed);
    }
}
