//! The screenshot capture menu and the quick-settings capture tab,
//! mirroring `doctor/reconcile_screenshot_menu.go`: the in-shell
//! screenshot/share frame menus were retired (capture moved to a
//! floating card, share picking into the portal's own dialog), and
//! the capture subtab joined the quick-settings rail after Weather.
//! Both are surgical, idempotent shell.json edits.

use serde_json::{Map, Value};

fn object_at<'a>(map: &'a mut Map<String, Value>, key: &str) -> Option<&'a mut Map<String, Value>> {
    map.get_mut(key).and_then(Value::as_object_mut)
}

pub(crate) fn reconcile_retired_menus(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match strip_retired_menus(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t("shell.json carries no retired shell menus"));
    };
    if check_only {
        return super::would_res(redku_i18n::t(
            "shell.json still carries retired shell menus",
        ))
        .with_fix(redku_i18n::t("redku doctor strips them in place"));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t(
        "stripped the retired shell menus from shell.json",
    ))
}

/// Removes menus.screenshot_menu, menus.screenshare_menu and
/// frameBars.menus.screenshare, keeping every other key. An absent
/// leaf is a no-op; a malformed menus or frameBars object errors
/// rather than being silently rewritten.
pub(crate) fn strip_retired_menus(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let mut changed = false;
    if let Some(menus_value) = top.get("menus").cloned() {
        let mut menus = match menus_value {
            Value::Object(map) => map,
            _ => return Err("menus is not a JSON object".to_string()),
        };
        for id in ["screenshot_menu", "screenshare_menu"] {
            if menus.remove(id).is_some() {
                changed = true;
            }
        }
        if changed {
            top.insert("menus".to_string(), Value::Object(menus));
        }
    }
    if let Some(frame_value) = top.get("frameBars").cloned() {
        let mut frame = match frame_value {
            Value::Object(map) => map,
            _ => return Err("frameBars is not a JSON object".to_string()),
        };
        if let Some(menus_value) = frame.get("menus").cloned() {
            let mut menus = match menus_value {
                Value::Object(map) => map,
                _ => return Err("frameBars.menus is not a JSON object".to_string()),
            };
            if menus.remove("screenshare").is_some() {
                frame.insert("menus".to_string(), Value::Object(menus));
                top.insert("frameBars".to_string(), Value::Object(frame));
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(top));
    text.push('\n');
    Ok(Some(text.into_bytes()))
}

pub(crate) fn reconcile_capture_module(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match add_capture_module(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t(
            "quick-settings rail carries the capture tab (or a custom module list)",
        ));
    };
    if check_only {
        return super::would_res(redku_i18n::t(
            "quick-settings rail predates the Super+S capture tab",
        ))
        .with_fix(redku_i18n::t("redku doctor adds it after Weather"));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t(
        "added the capture tab to the quick-settings rail after Weather",
    ))
}

/// Appends "capture" when the quick-settings rail is exactly the
/// retired default [home, notifications, weather]. A customized
/// rail (or one already carrying capture) comes back unchanged, and
/// a store with no frameBars/menus/quick-settings.modules is a
/// no-op.
pub(crate) fn add_capture_module(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let Some(frame) = object_at(&mut top, "frameBars") else {
        return Ok(None);
    };
    let Some(menus) = object_at(frame, "menus") else {
        return Ok(None);
    };
    let Some(qs) = object_at(menus, "quick-settings") else {
        return Ok(None);
    };
    let modules: Vec<String> = match qs.get("modules") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(|s| s.to_string()))
            .collect(),
        _ => return Ok(None),
    };
    if modules
        != [
            "home".to_string(),
            "notifications".to_string(),
            "weather".to_string(),
        ]
    {
        return Ok(None);
    }
    qs.insert(
        "modules".to_string(),
        Value::Array(
            ["home", "notifications", "weather", "capture"]
                .iter()
                .map(|id| Value::String(id.to_string()))
                .collect(),
        ),
    );
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(top));
    text.push('\n');
    Ok(Some(text.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_retired_menus_cases() {
        let raw = br#"{"menus":{"screenshot_menu":{},"screenshare_menu":{},"theme":{}},"frameBars":{"menus":{"screenshare":{},"theme":{}}},"keep":1}"#;
        let out = strip_retired_menus(raw)
            .unwrap()
            .expect("retired menus strip");
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert!(parsed["menus"].get("screenshot_menu").is_none());
        assert!(parsed["menus"].get("screenshare_menu").is_none());
        assert!(parsed["menus"].get("theme").is_some());
        assert!(parsed["frameBars"]["menus"].get("screenshare").is_none());
        assert!(parsed["frameBars"]["menus"].get("theme").is_some());
        assert_eq!(parsed["keep"], 1);
        // Idempotent.
        assert!(strip_retired_menus(&out).unwrap().is_none());
        // Clean store is a no-op.
        assert!(strip_retired_menus(br#"{"menus":{"theme":{}}}"#)
            .unwrap()
            .is_none());
    }

    #[test]
    fn add_capture_module_cases() {
        let raw = br#"{"frameBars":{"menus":{"quick-settings":{"modules":["home","notifications","weather"]}}}}"#;
        let out = add_capture_module(raw).unwrap().expect("capture tab added");
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            parsed["frameBars"]["menus"]["quick-settings"]["modules"],
            serde_json::json!(["home", "notifications", "weather", "capture"])
        );
        assert!(add_capture_module(&out).unwrap().is_none());
        // Customised rail untouched.
        let custom = br#"{"frameBars":{"menus":{"quick-settings":{"modules":["home","clock"]}}}}"#;
        assert!(add_capture_module(custom).unwrap().is_none());
        // No quick-settings at all is a no-op.
        assert!(add_capture_module(br#"{}"#).unwrap().is_none());
    }
}
