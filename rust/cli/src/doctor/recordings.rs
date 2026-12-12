//! Recordings land in one directory, mirroring
//! `doctor/reconcile_recordings.go`: the shell and the Hub both
//! resolve the Hub's `directory` setting; this keeps the parts that
//! are not config in step with it, so a user's clips are never
//! split across folders.

use std::path::PathBuf;

/// Resolves the one directory, in the same order as
/// redku-cmd-record's recordings_dir().
pub(crate) fn recordings_dir() -> PathBuf {
    if let Ok(value) = std::env::var("REDKU_SHELL_RECORDINGS_DIR") {
        let value = value.trim();
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    if let Some(configured) = configured_recordings_dir() {
        return configured;
    }
    videos_dir().join("Recordings")
}

fn configured_recordings_dir() -> Option<PathBuf> {
    let path = PathBuf::from(super::paths::config_home()).join("redku/recording.json");
    let body = std::fs::read_to_string(&path).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    let directory = parsed.get("directory")?.as_str()?.trim();
    if directory.is_empty() {
        return None;
    }
    if let Some(rest) = directory.strip_prefix("~/") {
        return Some(PathBuf::from(super::paths::home_dir()).join(rest));
    }
    Some(PathBuf::from(directory))
}

fn videos_dir() -> PathBuf {
    if let Ok(value) = std::env::var("XDG_VIDEOS_DIR") {
        let value = value.trim();
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    PathBuf::from(super::paths::home_dir()).join("Videos")
}

pub(crate) fn reconcile_recordings_dir(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    if super::paths::home_dir().is_empty() {
        return super::ok_res(redku_i18n::t("no HOME; nothing to reconcile"));
    }
    let dir = recordings_dir();

    let mut did: Vec<String> = Vec::new();

    // The target has to exist before anything resolves against it.
    let stat = std::fs::metadata(&dir);
    if stat.is_err() {
        if check_only {
            return super::would_res(redku_i18n::tf(
                "recordings directory %s is missing",
                &[&super::paths::tilde_of(&dir.to_string_lossy())],
            ));
        }
        if let Err(err) = std::fs::create_dir_all(&dir) {
            return super::fail_res(redku_i18n::tf(
                "could not create %s: %v",
                &[&super::paths::tilde_of(&dir.to_string_lossy()), &err],
            ));
        }
        did.push(redku_i18n::tf(
            "created %s",
            &[&super::paths::tilde_of(&dir.to_string_lossy())],
        ));
    }

    // Someone else's directory is only reported, never migrated:
    // moving files Redku did not write is the user's call.
    let stray = videos_dir().join("ScreenRecordings");
    if let Ok(entries) = std::fs::read_dir(&stray) {
        let count = entries.count();
        if count > 0 {
            return super::note_res(redku_i18n::tf(
                "%d recording(s) from another recorder sit in %s, outside %s",
                &[
                    &count,
                    &super::paths::tilde_of(&stray.to_string_lossy()),
                    &super::paths::tilde_of(&dir.to_string_lossy()),
                ],
            ))
            .with_fix(format!(
                "mv {}/* {}/ && rmdir {}",
                super::paths::tilde_of(&stray.to_string_lossy()),
                super::paths::tilde_of(&dir.to_string_lossy()),
                super::paths::tilde_of(&stray.to_string_lossy())
            ));
        }
    }

    if !did.is_empty() {
        return super::fixed_res(did.join("; "));
    }
    super::ok_res(redku_i18n::tf(
        "everything records into %s",
        &[&super::paths::tilde_of(&dir.to_string_lossy())],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn recordings_dir_created_once() {
        let _lock = env_lock();
        let home = temp_dir("recordings-home");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_VIDEOS_DIR", &home.join("Videos").to_string_lossy()),
            ("REDKU_SHELL_RECORDINGS_DIR", ""),
        ]);
        let _config_guard =
            EnvGuard::set(&[("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy())]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_recordings_dir(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_recordings_dir(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(home.join("Videos/Recordings").is_dir());
        let result = reconcile_recordings_dir(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn recordings_dir_reports_other_recorder() {
        let _lock = env_lock();
        let home = temp_dir("recordings-stray");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_VIDEOS_DIR", &home.join("Videos").to_string_lossy()),
            ("REDKU_SHELL_RECORDINGS_DIR", ""),
            ("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy()),
        ]);
        let stray = home.join("Videos/ScreenRecordings");
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("clip.mp4"), "").unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_recordings_dir(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(result.detail.contains("ScreenRecordings"), "{result:?}");
        assert!(result.remedy.contains("mv ~/"), "{result:?}");
        // The stray file is never moved.
        assert!(stray.join("clip.mp4").exists());
    }
}
