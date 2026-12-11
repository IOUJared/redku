//! perfconfig.go: the opt-ins in ~/.config/redku/performance.json shared by
//! several subsystems. Malformed/absent/wrong-type reads as off (or the
//! caller's default for opt-out flags).

use std::path::PathBuf;

#[cfg(test)]
pub(crate) fn parse_perf_flag(b: &[u8], key: &str) -> bool {
    let v: serde_json::Value = match serde_json::from_slice(b) {
        Ok(v) => v,
        Err(_) => return false,
    };
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
}

/// ~/.config/redku (honouring XDG_CONFIG_HOME). Empty only when the home
/// dir is unknowable, like Go's ryokuConfigDir.
pub(crate) fn ryoku_config_dir() -> PathBuf {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d).join("redku"),
        _ => {
            let home = std::env::var("HOME").unwrap_or_default();
            if home.is_empty() {
                PathBuf::new()
            } else {
                PathBuf::from(home).join(".config").join("redku")
            }
        }
    }
}
