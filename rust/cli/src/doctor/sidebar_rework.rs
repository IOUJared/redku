//! Retired sidebar settings, mirroring
//! `doctor/reconcile_sidebar_rework.go`: remove the retired global
//! `sidebars` key and the frame-bar records that held the original
//! surfaces (frameBars.menus.quick-settings, frameBars.surfaces
//! stash/system). The current controls key and every sibling setting
//! remain; a clean store is a no-op.

use serde_json::Value;

pub(crate) fn reconcile_sidebar_rework(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match migrate_sidebar_rework(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t(
            "shell.json carries no retired sidebar settings",
        ));
    };
    if check_only {
        return super::would_res(redku_i18n::t(
            "shell.json still carries retired sidebar settings",
        ))
        .with_fix(redku_i18n::t("redku doctor removes them in place"));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t(
        "removed retired sidebar settings from shell.json",
    ))
}

pub(crate) fn migrate_sidebar_rework(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let mut changed = false;
    if top.remove("sidebars").is_some() {
        changed = true;
    }
    if let Some(frame_bars) = top.get_mut("frameBars").and_then(Value::as_object_mut) {
        let mut frame_changed = false;
        if let Some(menus) = frame_bars.get_mut("menus").and_then(Value::as_object_mut) {
            if menus.remove("quick-settings").is_some() {
                frame_changed = true;
            }
        }
        if let Some(surfaces) = frame_bars
            .get_mut("surfaces")
            .and_then(Value::as_object_mut)
        {
            for key in ["stash", "system"] {
                if surfaces.remove(key).is_some() {
                    frame_changed = true;
                }
            }
        }
        if frame_changed {
            changed = true;
        }
    }
    if !changed {
        return Ok(None);
    }
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(top));
    text.push('\n');
    Ok(Some(text.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_sidebar_rework_cases() {
        let raw = br#"{"sidebars":{"x":1},"frameBars":{"menus":{"quick-settings":{},"theme":{}},"surfaces":{"stash":{},"system":{},"keep":{}}},"controls":{}}"#;
        let out = migrate_sidebar_rework(raw)
            .unwrap()
            .expect("retired sidebar settings strip");
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert!(parsed.get("sidebars").is_none());
        assert!(parsed["frameBars"]["menus"].get("quick-settings").is_none());
        assert!(parsed["frameBars"]["menus"].get("theme").is_some());
        assert!(parsed["frameBars"]["surfaces"].get("stash").is_none());
        assert!(parsed["frameBars"]["surfaces"].get("system").is_none());
        assert!(parsed["frameBars"]["surfaces"].get("keep").is_some());
        assert!(parsed.get("controls").is_some());
        // Idempotent.
        assert!(migrate_sidebar_rework(&out).unwrap().is_none());
        // Clean store is a no-op.
        assert!(
            migrate_sidebar_rework(br#"{"frameBars":{"menus":{"theme":{}}}}"#)
                .unwrap()
                .is_none()
        );
        // Null top level errors rather than rewriting.
        assert!(migrate_sidebar_rework(b"null").is_err());
    }
}
