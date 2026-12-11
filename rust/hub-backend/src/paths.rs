//! XDG bases every config reader shares. Mirrors `paths.go`.

use std::path::{Path, PathBuf};

pub fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config"),
    }
}

pub fn data_home() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("share"),
    }
}

/// `$HOME`, possibly empty the way Go's filepath.Join(os.Getenv("HOME"), …)
/// composes it.
pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}
