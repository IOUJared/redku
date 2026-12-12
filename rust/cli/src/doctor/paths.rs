//! Shared path helpers used by several doctor reconcilers, mirroring
//! the `homeDir`/`configHome`/`tildeOf` helpers in
//! `doctor/reconcile_recordings.go`.

use std::path::PathBuf;

pub(crate) fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

#[allow(dead_code)] // used by the recordings reconciler batch
pub(crate) fn config_home() -> String {
    let value = std::env::var("XDG_CONFIG_HOME").unwrap_or_default();
    if !value.is_empty() {
        value
    } else {
        PathBuf::from(home_dir())
            .join(".config")
            .to_string_lossy()
            .into_owned()
    }
}

/// Shortens a path under HOME for the report.
pub(crate) fn tilde_of(path: &str) -> String {
    let home = home_dir();
    if !home.is_empty() && path.starts_with(&format!("{home}/")) {
        format!("~{}", &path[home.len()..])
    } else {
        path.to_string()
    }
}

pub(crate) fn tilde_list(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| tilde_of(path))
        .collect::<Vec<_>>()
        .join(", ")
}
