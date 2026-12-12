//! The frame bar style name, mirroring `reconcileFrameBarsStyle` in
//! `doctor/doctor.go`: a persisted frameBars.style that still carries
//! the retired bar-style name converges on the current default. The
//! style itself did not change, only its name. Surgical and
//! idempotent: only the one string moves, every other key survives
//! untouched, and a store already on a current style (or with no
//! style key) is left alone.

use serde_json::Value;

pub(crate) fn reconcile_frame_bars_style(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match migrate_frame_bars_style(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t("frameBars.style names a current bar style"));
    };
    if check_only {
        return super::would_res(redku_i18n::t(
            "frameBars.style still names the retired bar style",
        ))
        .with_fix(redku_i18n::t("redku doctor renames it in place"));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t(
        "renamed the retired frameBars.style to the current bar style",
    ))
}

/// Rewrites a shell store whose frameBars.style names a retired bar
/// style so it converges on the current default. The two names the
/// shell reads today are the only values left alone; anything else
/// present (the old name included) moves to the default. Every other
/// key is preserved, and an absent or non-string style is a no-op, so
/// a store that is already current comes back unchanged.
pub(crate) fn migrate_frame_bars_style(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let Some(frame_value) = top.get("frameBars").cloned() else {
        return Ok(None);
    };
    let mut frame = match frame_value {
        Value::Object(map) => map,
        _ => return Err("frameBars is not a JSON object".to_string()),
    };
    let Some(style) = frame.get("style").and_then(Value::as_str) else {
        return Ok(None);
    };
    if style == "slate-frame" || style == "ryoku-frame" {
        return Ok(None);
    }
    frame.insert(
        "style".to_string(),
        Value::String("slate-frame".to_string()),
    );
    top.insert("frameBars".to_string(), Value::Object(frame));
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(top));
    text.push('\n');
    Ok(Some(text.into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_frame_bars_style_cases() {
        let retired = br#"{"frameBars":{"style":"retired-frame","rails":{"top":{"size":44}}},"weatherLocation":"Oslo","fontScale":1.3}"#;
        let out = migrate_frame_bars_style(retired)
            .unwrap()
            .expect("retired style must migrate");
        let cfg: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(cfg["frameBars"]["style"], "slate-frame");
        assert_eq!(cfg["frameBars"]["rails"]["top"]["size"], Value::from(44));
        assert_eq!(cfg["weatherLocation"], "Oslo");
        assert_eq!(cfg["fontScale"], serde_json::json!(1.3));
        // Idempotent.
        assert!(migrate_frame_bars_style(&out).unwrap().is_none());
        // Both current style names are left alone.
        for current in ["slate-frame", "ryoku-frame"] {
            let body = format!("{{\"frameBars\":{{\"style\":\"{current}\"}}}}");
            assert!(
                migrate_frame_bars_style(body.as_bytes()).unwrap().is_none(),
                "{current}"
            );
        }
        // Absent style / absent frameBars untouched.
        assert!(migrate_frame_bars_style(
            br#"{"frameBars":{"rails":{}},"weatherLocation":"Oslo"}"#
        )
        .unwrap()
        .is_none());
        assert!(migrate_frame_bars_style(br#"{"weatherLocation":"Oslo"}"#)
            .unwrap()
            .is_none());
    }
}
