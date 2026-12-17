//! The Quick settings layout, mirroring
//! `doctor/reconcile_quick_settings_layout.go`: the daemon writes
//! the whole controls contract on any change, so most shell.json
//! files hold the old top-left defaults as if picked. Those move
//! once (top-right, connections first) behind a marker; a reordered
//! or partly hidden panel was picked and keeps its order, and a
//! chosen position stays.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

const QUICK_SETTINGS_LAYOUT_MIGRATION: &str = "quick-settings-top-right";

/// The retired shipped order; only this exact list moves.
const RETIRED_SECTIONS: &[(&str, bool)] = &[
    ("vitals", true),
    ("connections", true),
    ("powerProfile", true),
    ("media", false),
    ("levels", true),
    ("bottomControls", true),
];

/// The current shipped order.
const CURRENT_SECTIONS: &[(&str, bool)] = &[
    ("connections", true),
    ("levels", true),
    ("media", false),
    ("powerProfile", true),
    ("vitals", true),
    ("bottomControls", true),
];

fn quick_settings_layout_marker() -> PathBuf {
    PathBuf::from(crate::sys::state_dir())
        .join("migrations")
        .join(QUICK_SETTINGS_LAYOUT_MIGRATION)
}

pub(crate) fn reconcile_quick_settings_layout(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let marker = quick_settings_layout_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("Quick settings layout already reconciled"));
    }

    let store = format!("{}/redku/shell.json", crate::sys::config_home());
    let raw = match std::fs::read(&store) {
        Ok(raw) => Some(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "shell.json cannot be read for the Quick settings layout (%v); it was left untouched",
                &[&err],
            ))
            .with_fix(redku_i18n::tf(
                "repair %s, then run `redku doctor`",
                &[&store],
            ));
        }
    };
    let mut changed = false;
    let mut migrated: Vec<u8> = Vec::new();
    if let Some(raw) = &raw {
        match migrate_quick_settings_layout(raw) {
            Ok((bytes, did)) => {
                migrated = bytes;
                changed = did;
            }
            Err(err) => {
                return super::warn_res(redku_i18n::tf(
                    "shell.json controls cannot be safely migrated (%v); they were left untouched",
                    &[&err],
                ))
                .with_fix(redku_i18n::tf(
                    "repair controls in %s, then run `redku doctor`",
                    &[&store],
                ));
            }
        }
    }
    if check_only {
        if changed {
            return super::would_res(redku_i18n::t(
                "Quick settings still uses the retired top-left layout",
            ));
        }
        return super::ok_res(redku_i18n::t(
            "Quick settings layout is user-selected or already current",
        ));
    }
    if changed {
        if let Err(err) = replace_shell_store(&store, &migrated) {
            return super::fail_res(redku_i18n::tf("could not migrate %s: %v", &[&store, &err]))
                .with_fix(redku_i18n::t(
                    "fix the file permissions, then run `redku doctor`",
                ));
        }
    }
    if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
        return super::fail_res(redku_i18n::tf(
            "could not record the Quick settings layout migration: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("run `redku doctor` again"));
    }
    if changed {
        return super::fixed_res(redku_i18n::t(
            "moved Quick settings to the top right, connections first",
        ));
    }
    super::ok_res(redku_i18n::t(
        "Quick settings layout is user-selected or already current",
    ))
}

/// Moves only the exact shipped defaults: a `top-left` position and
/// the retired section order. Anything picked differently stands.
/// Returns the migrated bytes (input bytes when unchanged).
pub(crate) fn migrate_quick_settings_layout(raw: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let mut doc = super::shell_config::parse_top_object(raw)
        .map_err(|_| redku_i18n::t("top level must be a JSON object").to_string())?;
    let controls_value = match doc.get("controls") {
        Some(value) => value.clone(),
        None => return Ok((raw.to_vec(), false)),
    };
    let mut controls = match controls_value {
        serde_json::Value::Object(map) => map,
        _ => return Err(redku_i18n::t("controls must be an object").to_string()),
    };
    let mut changed = false;
    if controls.get("position").and_then(|v| v.as_str()) == Some("top-left") {
        controls.insert(
            "position".to_string(),
            serde_json::Value::String("top-right".to_string()),
        );
        changed = true;
    }
    if sections_match(controls.get("sections"), RETIRED_SECTIONS) {
        let current: Vec<serde_json::Value> = CURRENT_SECTIONS
            .iter()
            .map(|(id, visible)| serde_json::json!({ "id": id, "visible": visible }))
            .collect();
        controls.insert("sections".to_string(), serde_json::Value::Array(current));
        changed = true;
    }
    if !changed {
        return Ok((raw.to_vec(), false));
    }
    doc.insert("controls".to_string(), serde_json::Value::Object(controls));
    let mut text = super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(doc));
    text.push('\n');
    Ok((text.into_bytes(), true))
}

fn sections_match(value: Option<&serde_json::Value>, want: &[(&str, bool)]) -> bool {
    let Some(serde_json::Value::Array(items)) = value else {
        return false;
    };
    if items.len() != want.len() {
        return false;
    }
    items.iter().zip(want.iter()).all(|(item, (id, visible))| {
        item.get("id").and_then(|v| v.as_str()) == Some(*id)
            && item.get("visible").and_then(|v| v.as_bool()) == Some(*visible)
    })
}

/// Replaces the store through its symlink target (when the store
/// itself is a link), keeping the file's mode.
fn replace_shell_store(path: &str, data: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let path_buf = PathBuf::from(path);
    let target = if std::fs::symlink_metadata(&path_buf)
        .map(|info| info.file_type().is_symlink())
        .unwrap_or(false)
    {
        std::fs::canonicalize(&path_buf).map_err(|err| err.to_string())?
    } else {
        path_buf.clone()
    };
    let info = std::fs::metadata(&target).map_err(|err| err.to_string())?;
    let dir = target
        .parent()
        .unwrap_or(PathBuf::from(".").as_path())
        .to_path_buf();
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let tmp = dir.join(format!(
        ".shell.json.redku-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        std::fs::set_permissions(
            &tmp,
            std::fs::Permissions::from_mode(info.permissions().mode() & 0o777),
        )
        .map_err(|err| err.to_string())?;
        file.write_all(data).map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, &target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    fn roots() -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let config_root = temp_dir("qs-layout-config");
        let state_root = temp_dir("qs-layout-state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config_root.to_string_lossy()),
            ("XDG_STATE_HOME", &state_root.to_string_lossy()),
        ]);
        (lock, guard, config_root, state_root)
    }

    fn write_store(config_root: &std::path::Path, body: &str) -> PathBuf {
        let dir = config_root.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shell.json");
        std::fs::write(&path, body).unwrap();
        path
    }

    const RETIRED: &str = r#"[{"id":"vitals","visible":true},{"id":"connections","visible":true},{"id":"powerProfile","visible":true},{"id":"media","visible":false},{"id":"levels","visible":true},{"id":"bottomControls","visible":true}]"#;

    #[test]
    fn migrate_moves_only_the_exact_shipped_layout() {
        // Shipped defaults as the daemon wrote them: both move.
        let raw = format!(
            "{{\"controls\":{{\"position\":\"top-left\",\"edgeGap\":12,\"sections\":{RETIRED},\"hidden\":[]}}}}"
        );
        let (bytes, changed) = migrate_quick_settings_layout(raw.as_bytes()).unwrap();
        assert!(changed);
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["controls"]["position"], "top-right");
        let ids: Vec<&str> = doc["controls"]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "connections",
                "levels",
                "media",
                "powerProfile",
                "vitals",
                "bottomControls"
            ]
        );

        // A chosen order stays while the position moves.
        let reordered = r#"[{"id":"levels","visible":true},{"id":"connections","visible":true},{"id":"powerProfile","visible":true},{"id":"media","visible":false},{"id":"vitals","visible":true},{"id":"bottomControls","visible":true}]"#;
        let raw =
            format!("{{\"controls\":{{\"position\":\"top-left\",\"sections\":{reordered}}}}}");
        let (bytes, changed) = migrate_quick_settings_layout(raw.as_bytes()).unwrap();
        assert!(changed);
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["controls"]["position"], "top-right");
        assert_eq!(doc["controls"]["sections"][0]["id"], "levels");

        // A chosen position stays while the order moves.
        let raw = format!("{{\"controls\":{{\"position\":\"center\",\"sections\":{RETIRED}}}}}");
        let (bytes, changed) = migrate_quick_settings_layout(raw.as_bytes()).unwrap();
        assert!(changed);
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc["controls"]["position"], "center");
        assert_eq!(doc["controls"]["sections"][0]["id"], "connections");

        // Nothing shipped-shaped: untouched bytes, no change.
        let raw =
            r#"{"controls":{"position":"top-right","sections":[{"id":"vitals","visible":true}]}}"#;
        let (bytes, changed) = migrate_quick_settings_layout(raw.as_bytes()).unwrap();
        assert!(!changed);
        assert_eq!(bytes, raw.as_bytes());
    }

    #[test]
    fn reconcile_migrates_once_then_marker_stands() {
        let (_lock, _guard, config_root, state_root) = roots();
        let path = write_store(
            &config_root,
            &format!("{{\"controls\":{{\"position\":\"top-left\",\"sections\":{RETIRED}}}}}"),
        );
        let hooks = super::super::Hooks::default();

        let checked = reconcile_quick_settings_layout(true, &hooks);
        assert_eq!(
            checked.status,
            super::super::RecStatus::WouldFix,
            "{checked:?}"
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("top-left"));

        let fixed = reconcile_quick_settings_layout(false, &hooks);
        assert_eq!(fixed.status, super::super::RecStatus::Fixed, "{fixed:?}");
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["controls"]["position"], "top-right");
        assert!(quick_settings_layout_marker().starts_with(&state_root));

        // Second run: the marker stands even if the user picks top-left again.
        write_store(
            &config_root,
            &format!("{{\"controls\":{{\"position\":\"top-left\",\"sections\":{RETIRED}}}}}"),
        );
        let again = reconcile_quick_settings_layout(false, &hooks);
        assert_eq!(again.status, super::super::RecStatus::Ok, "{again:?}");
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["controls"]["position"], "top-left");
    }
}
