//! A width cycle needs more than one width, mirroring
//! `doctor/reconcile_width_cycle.go`: the Hub used to offer a
//! single-width choice, which parses and applies cleanly but leaves
//! the stepping keybind nothing to step to. A store seeded with the
//! old value is replaced with the default cycle.

use serde_json::{Map, Value};

const WIDTH_CYCLE_KEY: &str = "presetColumnWidths";
const WIDTH_CYCLE_DEFAULT: &str = "0.33333, 0.5, 0.66667";

pub(crate) fn reconcile_width_cycle(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    let raw = std::fs::read_to_string(&store).unwrap_or_default();
    let Some(stored) = width_cycle_stored(&raw) else {
        return super::ok_res(redku_i18n::t("no window width cycle recorded yet"));
    };
    let count = count_widths(&stored);
    if count >= 2 {
        return super::ok_res(redku_i18n::tf(
            "the window width cycle steps through %d widths",
            &[&count],
        ));
    }

    if check_only {
        return super::would_res(redku_i18n::tf(
            "the window width cycle holds only %s, so the key that steps a window through it has nowhere to go",
            &[&quoted(&stored)],
        ))
        .with_fix("redku doctor");
    }

    let fixed = match rewrite_width_cycle(&raw, WIDTH_CYCLE_DEFAULT) {
        Ok(fixed) => fixed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not update the window width cycle: %v",
                &[&err],
            ));
        }
    };
    if let Err(err) = super::desktop_store::write_store(&store, fixed.as_bytes()) {
        return super::fail_res(redku_i18n::tf(
            "could not save the window width cycle: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    // Re-author the active provider's config so the key works in
    // this session.
    let _ = redku_wm::Client::open().apply(&store);
    super::fixed_res(redku_i18n::tf(
        "the window width cycle held only %s, which the stepping key cannot use; set it to %s",
        &[&quoted(&stored), &WIDTH_CYCLE_DEFAULT],
    ))
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// The setting as the Hub writes it. The value is a comma-separated
/// string, and an older store may hold a JSON array, so both are
/// flattened to the string form.
pub(crate) fn width_cycle_stored(raw: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(raw).ok()?;
    let wm = doc.get("wm")?.as_object()?;
    for provider in wm.values() {
        let Some(value) = provider.get(WIDTH_CYCLE_KEY) else {
            continue;
        };
        if let Some(text) = value.as_str() {
            return Some(text.to_string());
        }
        if let Some(numbers) = value.as_array() {
            let parts: Vec<String> = numbers
                .iter()
                .filter_map(|number| number.as_f64().map(format_width))
                .collect();
            return Some(parts.join(", "));
        }
    }
    None
}

fn format_width(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 9.0e15 {
        format!("{}", number as i64)
    } else {
        number.to_string()
    }
}

/// The widths a cycle actually offers, ignoring empty slots so a
/// trailing comma is not mistaken for a second width.
pub(crate) fn count_widths(s: &str) -> usize {
    s.split(',').filter(|part| !part.trim().is_empty()).count()
}

/// Replaces the value wherever a provider holds it, leaving every
/// other key in the store as it was.
pub(crate) fn rewrite_width_cycle(raw: &str, value: &str) -> Result<String, String> {
    let mut doc: Map<String, Value> = super::shell_config::parse_top_object(raw.as_bytes())?;
    let Some(wm) = doc.get_mut("wm").and_then(Value::as_object_mut) else {
        return Err("wm section is missing".to_string());
    };
    for provider in wm.values_mut() {
        if let Some(map) = provider.as_object_mut() {
            if map.contains_key(WIDTH_CYCLE_KEY) {
                map.insert(
                    WIDTH_CYCLE_KEY.to_string(),
                    Value::String(value.to_string()),
                );
            }
        }
    }
    let mut text = super::shell_config::marshal_indent_sorted(&Value::Object(doc));
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn width_cycle_stored_cases() {
        assert_eq!(
            width_cycle_stored(r#"{"wm":{"hyprland":{"presetColumnWidths":"0.5"}}}"#),
            Some("0.5".to_string())
        );
        assert_eq!(
            width_cycle_stored(r#"{"wm":{"hyprland":{"presetColumnWidths":[0.5,0.25]}}}"#),
            Some("0.5, 0.25".to_string())
        );
        assert_eq!(width_cycle_stored(r#"{"wm":{}}"#), None);
        assert_eq!(count_widths("0.5,"), 1);
        assert_eq!(count_widths("0.3, 0.5, 0.7"), 3);
        assert_eq!(count_widths(""), 0);
    }

    #[test]
    fn reconcile_width_cycle_replaces_single_width() {
        let _lock = env_lock();
        let home = temp_dir("width-cycle");
        let config = home.join(".config");
        let _guard = EnvGuard::set(&[("XDG_CONFIG_HOME", &config.to_string_lossy())]);
        let redku_dir = config.join("redku");
        std::fs::create_dir_all(&redku_dir).unwrap();
        let store = redku_dir.join("desktop.json");
        std::fs::write(
            &store,
            r#"{"wm":{"hyprland":{"presetColumnWidths":"0.5","keep":1}},"desktop":{}}"#,
        )
        .unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_width_cycle(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_width_cycle(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let raw = std::fs::read_to_string(&store).unwrap();
        assert_eq!(
            width_cycle_stored(&raw),
            Some(WIDTH_CYCLE_DEFAULT.to_string())
        );
        assert!(raw.contains("\"keep\": 1"), "{raw}");
        let result = reconcile_width_cycle(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
