//! The clickfinger default, mirroring
//! `doctor/reconcile_clickfinger_default.go`: move the retired saved
//! default (tap-to-click off) once. The marker makes a later
//! user-selected false value authoritative.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

const CLICKFINGER_DEFAULT_MIGRATION: &str = "desktop-clickfinger-default";

fn clickfinger_default_marker() -> PathBuf {
    PathBuf::from(crate::sys::state_dir())
        .join("migrations")
        .join(CLICKFINGER_DEFAULT_MIGRATION)
}

pub(crate) fn reconcile_clickfinger_default(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let marker = clickfinger_default_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("clickfinger default already reconciled"));
    }

    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    let raw = match std::fs::read(&store) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if check_only {
                return super::ok_res(redku_i18n::t(
                    "no saved desktop input; clickfinger uses the current default",
                ));
            }
            if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
                return super::fail_res(redku_i18n::tf(
                    "could not record the clickfinger migration: %v",
                    &[&err],
                ));
            }
            return super::ok_res(redku_i18n::t(
                "no saved desktop input; clickfinger uses the current default",
            ));
        }
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read %s for the clickfinger migration: %v",
                &[&store, &err],
            ))
            .with_fix(redku_i18n::t(
                "fix the file permissions, then run `redku doctor`",
            ));
        }
    };

    let (migrated, changed) = match migrate_clickfinger_default(&raw) {
        Ok(pair) => pair,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "desktop.json cannot be safely migrated (%v); it was left untouched",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "repair desktop.input.clickfinger, then run `redku doctor`",
            ));
        }
    };
    if changed && check_only {
        return super::would_res(redku_i18n::t(
            "desktop input still uses the retired clickfinger default",
        ));
    }
    if !changed {
        if check_only {
            return super::ok_res(redku_i18n::t(
                "clickfinger is user-selected or already uses the current default",
            ));
        }
        if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
            return super::fail_res(redku_i18n::tf(
                "could not record the clickfinger migration: %v",
                &[&err],
            ));
        }
        return super::ok_res(redku_i18n::t(
            "clickfinger is user-selected or already uses the current default",
        ));
    }

    if let Err(err) = replace_clickfinger_store(&store, &migrated) {
        return super::fail_res(redku_i18n::tf("could not migrate %s: %v", &[&store, &err]))
            .with_fix(redku_i18n::t(
                "fix the file permissions, then run `redku doctor`",
            ));
    }
    if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
        return super::fail_res(redku_i18n::tf(
            "clickfinger was updated, but its migration marker could not be written: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("run `redku doctor` again"));
    }
    super::fixed_res(redku_i18n::t(
        "enabled clickfinger for buttonless touchpads",
    ))
}

/// Changes only the shared neutral input leaf. Both providers consume
/// desktop.input.clickfinger; neither keeps a private copy. Returns
/// the migrated bytes marked changed=false when nothing moves.
pub(crate) fn migrate_clickfinger_default(raw: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let mut doc = super::shell_config::parse_top_object(raw)
        .map_err(|_| redku_i18n::t("top level must be a JSON object").to_string())?;
    let desktop_value = match doc.get("desktop") {
        Some(value) => value.clone(),
        None => return Ok((raw.to_vec(), false)),
    };
    let mut desktop = match desktop_value {
        serde_json::Value::Object(map) => map,
        _ => return Err(redku_i18n::t("desktop must be an object").to_string()),
    };
    let input_value = match desktop.get("input") {
        Some(value) => value.clone(),
        None => return Ok((raw.to_vec(), false)),
    };
    let mut input = match input_value {
        serde_json::Value::Object(map) => map,
        _ => return Err(redku_i18n::t("desktop.input must be an object").to_string()),
    };
    match input.get("clickfinger") {
        None => Ok((raw.to_vec(), false)),
        Some(serde_json::Value::Bool(true)) => Ok((raw.to_vec(), false)),
        Some(serde_json::Value::Bool(false)) => {
            input.insert("clickfinger".to_string(), serde_json::Value::Bool(true));
            desktop.insert("input".to_string(), serde_json::Value::Object(input));
            doc.insert("desktop".to_string(), serde_json::Value::Object(desktop));
            let mut text =
                super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(doc));
            text.push('\n');
            Ok((text.into_bytes(), true))
        }
        Some(_) => Err(redku_i18n::t("desktop.input.clickfinger must be boolean").to_string()),
    }
}

/// Replaces the store through its symlink target (when the store
/// itself is a link), keeping the file's mode — the Go
/// `replaceClickfingerStore` dance.
fn replace_clickfinger_store(path: &str, data: &[u8]) -> Result<(), String> {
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
        ".desktop.json.redku-{}-{}",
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
        let config_root = temp_dir("clickfinger-config");
        let state_root = temp_dir("clickfinger-state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config_root.to_string_lossy()),
            ("XDG_STATE_HOME", &state_root.to_string_lossy()),
        ]);
        (lock, guard, config_root, state_root)
    }

    fn write_store(config_root: &std::path::Path, clickfinger: bool) -> PathBuf {
        let path = config_root.join("redku/desktop.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                "{{\"desktop\":{{\"input\":{{\"clickfinger\":{clickfinger}}}}},\"wm\":{{\"alpha\":{{\"overviewZoom\":0.5}},\"beta\":{{\"layout\":\"dwindle\"}}}}}}"
            ),
        )
        .unwrap();
        path
    }

    fn stored_clickfinger(path: &std::path::Path) -> bool {
        let raw = std::fs::read(path).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        doc["desktop"]["input"]["clickfinger"].as_bool().unwrap()
    }

    #[test]
    fn clickfinger_fresh_default_marks_migration() {
        let (_lock, _guard, config_root, state_root) = roots();
        let hooks = super::super::Hooks::default();
        let result = reconcile_clickfinger_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(!config_root.join("redku/desktop.json").exists());
        assert!(state_root
            .join("redku/migrations/desktop-clickfinger-default")
            .exists());
    }

    #[test]
    fn clickfinger_stored_false_migrates() {
        let (_lock, _guard, config_root, state_root) = roots();
        let path = write_store(&config_root, false);
        let hooks = super::super::Hooks::default();
        let result = reconcile_clickfinger_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(stored_clickfinger(&path));
        assert!(state_root
            .join("redku/migrations/desktop-clickfinger-default")
            .exists());
        let raw = std::fs::read(&path).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(doc["wm"]["alpha"]["overviewZoom"], serde_json::json!(0.5));
        assert_eq!(doc["wm"]["beta"]["layout"], "dwindle");
    }

    #[test]
    fn clickfinger_marked_false_stays_false() {
        let (_lock, _guard, config_root, state_root) = roots();
        let path = write_store(&config_root, false);
        let marker = state_root.join("redku/migrations/desktop-clickfinger-default");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "done\n").unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_clickfinger_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(!stored_clickfinger(&path));
    }

    #[test]
    fn clickfinger_stored_true_untouched_and_check_only_writes_nothing() {
        let (_lock, _guard, config_root, state_root) = roots();
        let path = write_store(&config_root, true);
        let before = std::fs::read(&path).unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_clickfinger_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let path = write_store(&config_root, false);
        // Remove the marker the true-run wrote.
        let _ =
            std::fs::remove_file(state_root.join("redku/migrations/desktop-clickfinger-default"));
        let before = std::fs::read(&path).unwrap();
        let result = reconcile_clickfinger_default(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!state_root
            .join("redku/migrations/desktop-clickfinger-default")
            .exists());
    }
}
