//! The launcher local-frost default, mirroring
//! `doctor/reconcile_launcher.go`: move only the launcher's retired
//! shipped blur value (bgBlur 12 -> 2). The marker makes a later
//! user-selected 12px value authoritative.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

const LAUNCHER_LOCAL_FROST_MIGRATION: &str = "launcher-local-frost-default";

fn launcher_local_frost_marker() -> PathBuf {
    PathBuf::from(crate::sys::state_dir())
        .join("migrations")
        .join(LAUNCHER_LOCAL_FROST_MIGRATION)
}

pub(crate) fn reconcile_launcher_local_frost_default(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let marker = launcher_local_frost_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t(
            "launcher local-frost default already reconciled",
        ));
    }

    let path = format!("{}/redku/launcher.json", crate::sys::config_home());
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if check_only {
                return super::ok_res(redku_i18n::t(
                    "no saved launcher config; local frost uses the current default",
                ));
            }
            if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
                return super::fail_res(redku_i18n::tf(
                    "could not record the launcher local-frost migration: %v",
                    &[&err],
                ));
            }
            return super::ok_res(redku_i18n::t(
                "no saved launcher config; local frost uses the current default",
            ));
        }
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read %s for the local-frost migration: %v",
                &[&path, &err],
            ))
            .with_fix(redku_i18n::t(
                "fix the file permissions, then run `redku doctor`",
            ));
        }
    };

    let (migrated, changed) = match migrate_launcher_local_frost(&raw) {
        Ok(pair) => pair,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "launcher.json cannot be safely migrated (%v); it was left untouched",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "repair the bgBlur value, then run `redku doctor`",
            ));
        }
    };
    if changed && check_only {
        return super::would_res(redku_i18n::t(
            "launcher.json still uses the retired 12 px global-blur default",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor changes it to the 2 px card-local frost default",
        ));
    }
    if !changed {
        if check_only {
            return super::ok_res(redku_i18n::t(
                "launcher blur is user-selected or already uses the local-frost default",
            ));
        }
        if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
            return super::fail_res(redku_i18n::tf(
                "could not record the launcher local-frost migration: %v",
                &[&err],
            ));
        }
        return super::ok_res(redku_i18n::t(
            "launcher blur is user-selected or already uses the local-frost default",
        ));
    }

    if let Err(err) = replace_launcher_config(&path, &migrated) {
        return super::fail_res(redku_i18n::tf("could not migrate %s: %v", &[&path, &err]))
            .with_fix(redku_i18n::t(
                "fix the file permissions, then run `redku doctor`",
            ));
    }
    if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
        return super::fail_res(redku_i18n::tf(
            "launcher frost was updated, but its migration marker could not be written: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("run `redku doctor` again"));
    }
    super::fixed_res(redku_i18n::t(
        "moved launcher blur from the retired 12 px global default to 2 px local frost",
    ))
}

/// Deliberately narrow: exact numeric 12 becomes 2, while every
/// other valid value is treated as a user choice.
pub(crate) fn migrate_launcher_local_frost(raw: &[u8]) -> Result<(Vec<u8>, bool), String> {
    let mut cfg = super::shell_config::parse_top_object(raw).map_err(|err| {
        if err == "top level is not a JSON object" {
            redku_i18n::t("top level must be a JSON object").to_string()
        } else {
            err
        }
    })?;
    let Some(blur) = cfg.get("bgBlur").cloned() else {
        return Ok((raw.to_vec(), false));
    };
    let Some(number) = blur.as_f64() else {
        return Err(redku_i18n::tf(
            "bgBlur must be numeric, got %s",
            &[&blur.to_string()],
        ));
    };
    if number != 12.0 {
        return Ok((raw.to_vec(), false));
    }
    cfg.insert("bgBlur".to_string(), serde_json::Value::from(2));
    let mut text = super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(cfg));
    text.push('\n');
    Ok((text.into_bytes(), true))
}

/// Replaces the config through its symlink target (when the config
/// itself is a link), keeping the file's mode — the Go
/// `replaceLauncherConfig` dance.
fn replace_launcher_config(path: &str, data: &[u8]) -> Result<(), String> {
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
        .unwrap_or(std::path::Path::new("."))
        .to_path_buf();
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let tmp = dir.join(format!(
        ".launcher.json.redku-{}-{}",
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

    #[test]
    fn migrate_launcher_local_frost_cases() {
        let (out, changed) = migrate_launcher_local_frost(br#"{"bgBlur":12,"other":1}"#).unwrap();
        assert!(changed);
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["bgBlur"], 2);
        assert_eq!(parsed["other"], 1);

        for raw in [
            br#"{"bgBlur":2}"#.as_slice(),
            br#"{"bgBlur":12.5}"#.as_slice(),
            br#"{"other":1}"#.as_slice(),
        ] {
            let (_, changed) = migrate_launcher_local_frost(raw).unwrap();
            assert!(!changed, "{raw:?}");
        }
        assert!(migrate_launcher_local_frost(br#"{"bgBlur":"12"}"#).is_err());
        assert!(migrate_launcher_local_frost(b"not json").is_err());
        assert!(migrate_launcher_local_frost(b"null").is_err());
    }

    fn frost_home(
        body: Option<&str>,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("launcher-frost-home");
        let config = home.join(".config");
        let state = home.join(".local/state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        let dir = config.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("launcher.json");
        if let Some(body) = body {
            std::fs::write(&store, body).unwrap();
        }
        (
            lock,
            guard,
            store,
            state.join("redku/migrations/launcher-local-frost-default"),
        )
    }

    #[test]
    fn launcher_frost_check_only_and_migrates_once() {
        let (_lock, _guard, store, marker) = frost_home(Some(r#"{"bgBlur":12}"#));
        let hooks = super::super::Hooks::default();
        let result = reconcile_launcher_local_frost_default(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(std::fs::read_to_string(&store).unwrap(), r#"{"bgBlur":12}"#);
        assert!(!marker.exists());

        let result = reconcile_launcher_local_frost_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        assert_eq!(parsed["bgBlur"], 2);
        assert!(marker.exists());

        let result = reconcile_launcher_local_frost_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn launcher_frost_preserves_config_symlink() {
        let (_lock, _guard, store, _marker) = frost_home(None);
        let real = store.with_file_name("real-launcher.json");
        std::fs::write(&real, r#"{"bgBlur":12}"#).unwrap();
        std::os::unix::fs::symlink(&real, &store).unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_launcher_local_frost_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(store.is_symlink(), "the symlink itself must survive");
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
        assert_eq!(parsed["bgBlur"], 2);
    }

    #[test]
    fn launcher_frost_invalid_config_does_not_mark() {
        let (_lock, _guard, _store, marker) = frost_home(Some(r#"{"bgBlur":"12"}"#));
        let hooks = super::super::Hooks::default();
        let result = reconcile_launcher_local_frost_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(
            !marker.exists(),
            "an invalid config must not be marked migrated"
        );
    }
}
