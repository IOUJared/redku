//! Retired shell style knobs, mirroring `reconcileLegacyStyleKnobs`
//! in `doctor/doctor.go`: strip the style keys a persisted shell.json
//! may still carry for looks the shell no longer has. Surgical and
//! idempotent: only these keys move, every other key survives
//! untouched, and a store already free of them is left alone.

use serde_json::Value;

/// shell.json keys the shell no longer reads: each was a look override
/// for a style the shell no longer has.
pub(crate) const LEGACY_STYLE_KNOBS: &[&str] = &[
    "surfaceColor",
    "roundness",
    "frameRadius",
    "frameBorder",
    "frameSmoothing",
    "shadowStrength",
    "shadowSize",
];

pub(crate) fn reconcile_legacy_style_knobs(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let path = super::shell_config::shell_json_path();
    let raw = match super::shell_config::read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let migrated = match strip_legacy_style_knobs(&raw) {
        Ok(migrated) => migrated,
        Err(err) => return super::shell_config::shell_json_parse_warn(&path, &err),
    };
    let Some(migrated) = migrated else {
        return super::ok_res(redku_i18n::t("shell.json carries no retired style knobs"));
    };
    if check_only {
        return super::would_res(redku_i18n::tf(
            "shell.json still carries retired style knobs (%s)",
            &[&LEGACY_STYLE_KNOBS.join(" / ")],
        ))
        .with_fix(redku_i18n::t("redku doctor strips them in place"));
    }
    if let Err(result) = super::shell_config::rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::t(
        "stripped retired style knobs from shell.json",
    ))
}

/// Removes the retired style knobs from a shell store, preserving
/// every other key. An absent knob is a no-op, so a store already
/// free of them comes back unchanged.
pub(crate) fn strip_legacy_style_knobs(raw: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let mut top = super::shell_config::parse_top_object(raw)?;
    let mut changed = false;
    for key in LEGACY_STYLE_KNOBS {
        if top.remove(*key).is_some() {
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
    fn strip_legacy_style_knobs_cases() {
        let full = br##"{"surfaceColor":"#0f1115","fontFamily":"Space Grotesk","roundness":0,"frameSmoothing":8,"shadowStrength":0.63,"shadowSize":12,"frameRadius":9,"frameBorder":59,"frameEnabled":true,"frameBars":{"style":"slate-frame"},"weatherLocation":"Oslo"}"##;
        let out = strip_legacy_style_knobs(full)
            .unwrap()
            .expect("legacy knobs must strip");
        let cfg: Value = serde_json::from_slice(&out).unwrap();
        for key in LEGACY_STYLE_KNOBS {
            assert!(
                cfg.get(*key).is_none(),
                "retired knob {key} survived the strip"
            );
        }
        assert_eq!(cfg["frameEnabled"], Value::Bool(true));
        assert_eq!(cfg["weatherLocation"], "Oslo");
        assert_eq!(cfg["fontFamily"], "Space Grotesk");
        assert_eq!(cfg["frameBars"]["style"], "slate-frame");
        // Idempotent.
        assert!(strip_legacy_style_knobs(&out).unwrap().is_none());
        // Partial strip.
        let out = strip_legacy_style_knobs(br#"{"roundness":8,"fontScale":1.3}"#)
            .unwrap()
            .expect("a lone knob must still strip");
        let cfg: Value = serde_json::from_slice(&out).unwrap();
        assert!(cfg.get("roundness").is_none());
        assert_eq!(cfg["fontScale"], serde_json::json!(1.3));
    }
}
