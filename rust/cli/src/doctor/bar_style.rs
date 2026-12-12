//! The bar style, mirroring `reconcileBarStyle` in
//! `doctor/doctor.go`: converge a persisted shell.json's barStyle
//! onto the one bar design Redku ships (the QS Bar folder style,
//! "qsbar"). Surgical and idempotent: only the one string moves,
//! every other key survives untouched, and a store already on
//! "qsbar" is left alone.

use serde_json::Value;

/// The one bar design Redku ships, in
/// ryoku/shell/quickshell/shell/modules/bar/barstyles/qsbar.
pub(crate) const SHIPPED_BAR_STYLE: &str = "qsbar";

pub(crate) fn reconcile_bar_style(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match migrate_bar_style(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t("barStyle names the shipped QS Bar design"));
    };
    if check_only {
        return super::would_res(redku_i18n::t(
            "shell.json is missing barStyle or names a design this build does not ship",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor converges it to the QS Bar default in place",
        ));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t("defaulted the bar to the QS Bar design"))
}

/// Rewrites a shell store whose barStyle is absent or names any
/// design other than the shipped one, preserving every other key. A
/// store already on the shipped design comes back unchanged.
pub(crate) fn migrate_bar_style(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let style = top.get("barStyle").and_then(Value::as_str).unwrap_or("");
    if style == SHIPPED_BAR_STYLE {
        return Ok(None);
    }
    top.insert(
        "barStyle".to_string(),
        Value::String(SHIPPED_BAR_STYLE.to_string()),
    );
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(top));
    text.push('\n');
    Ok(Some(text.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar_style_of(raw: &[u8]) -> String {
        let parsed: Value = serde_json::from_slice(raw).unwrap();
        parsed["barStyle"].as_str().unwrap_or("").to_string()
    }

    #[test]
    fn migrate_bar_style_cases() {
        // migrateShellConfig must not strip the live selector while
        // shedding Atoll keys.
        let (out, changes) = super::super::shell_config::migrate_shell_config(
            br#"{"barStyle":"qsbar","atollVariant":"x"}"#,
        )
        .unwrap();
        assert_eq!(bar_style_of(out.as_ref().unwrap()), "qsbar");
        assert!(!changes.is_empty());

        assert!(migrate_bar_style(br#"{"barStyle":"qsbar"}"#)
            .unwrap()
            .is_none());

        for (name, input) in [
            (
                "absent defaults to qsbar",
                br#"{"fontScale":1.3}"#.as_slice(),
            ),
            (
                "non-string defaults to qsbar",
                br#"{"barStyle":5}"#.as_slice(),
            ),
            ("orpheus to qsbar", br#"{"barStyle":"orpheus"}"#.as_slice()),
            ("iris to qsbar", br#"{"barStyle":"iris"}"#.as_slice()),
            ("sumi to qsbar", br#"{"barStyle":"sumi"}"#.as_slice()),
            (
                "retired atoll to qsbar",
                br#"{"barStyle":"atoll"}"#.as_slice(),
            ),
        ] {
            let out = migrate_bar_style(input).unwrap().expect(name);
            assert_eq!(bar_style_of(&out), "qsbar", "{name}");
        }

        // A converged store keeps its other keys.
        let out = migrate_bar_style(br#"{"barStyle":"orpheus","fontScale":1.3}"#)
            .unwrap()
            .unwrap();
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["fontScale"], serde_json::json!(1.3));
    }
}
