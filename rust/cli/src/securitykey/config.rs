//! The security-key policy record, mirroring Go's
//! `internal/securitykey/config.go`.

use std::path::PathBuf;

pub const MODE_EITHER: &str = "either";
pub const MODE_MFA: &str = "mfa";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub mode: String,
    pub touch_required: bool,
    pub pin_verification: bool,
    pub user_verification: bool,
}

impl Default for Policy {
    fn default() -> Policy {
        Policy {
            mode: MODE_EITHER.to_string(),
            touch_required: true,
            pin_verification: false,
            user_verification: false,
        }
    }
}

fn lookup_user_config_home(uid: &str) -> Option<PathBuf> {
    // /etc/passwd: name:passwd:uid:gid:gecos:home:shell
    let body = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in body.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 6 && fields[2] == uid {
            let home = fields[5].trim();
            if home.is_empty() {
                return None;
            }
            return Some(PathBuf::from(home).join(".config"));
        }
    }
    None
}

/// The config home of the user who invoked us, even under
/// sudo/pkexec (whose env carries the caller's uid).
pub fn actor_config_home() -> PathBuf {
    if let Ok(value) = std::env::var("XDG_CONFIG_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    for key in ["SUDO_UID", "PKEXEC_UID"] {
        if let Ok(raw) = std::env::var(key) {
            let raw = raw.trim();
            if !raw.is_empty() && raw.parse::<i64>().is_ok() {
                if let Some(home) = lookup_user_config_home(raw) {
                    return home;
                }
            }
        }
    }
    PathBuf::from(crate::sys::config_home())
}

pub fn policy_path() -> PathBuf {
    actor_config_home().join("redku/security-key.json")
}

pub fn valid_mode(mode: &str) -> bool {
    matches!(mode, MODE_EITHER | MODE_MFA)
}

pub fn read_policy() -> Policy {
    let Ok(raw) = std::fs::read_to_string(policy_path()) else {
        return Policy::default();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Policy::default();
    };
    let mode = value
        .get("mode")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    if !valid_mode(&mode) {
        return Policy::default();
    }
    let flag = |key: &str| value.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    Policy {
        mode,
        touch_required: flag("touchRequired"),
        pin_verification: flag("pinVerification"),
        user_verification: flag("userVerification"),
    }
}

pub fn write_policy(policy: &Policy) -> Result<(), String> {
    if !valid_mode(&policy.mode) {
        return Err(redku_i18n::tf(
            "invalid security-key mode %q",
            &[&policy.mode],
        ));
    }
    let path = policy_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let body = serde_json::json!({
        "mode": policy.mode,
        "touchRequired": policy.touch_required,
        "pinVerification": policy.pin_verification,
        "userVerification": policy.user_verification,
    });
    let mut raw = body.to_string();
    raw.push('\n');
    let tmp = format!("{}.redku-tmp", path.to_string_lossy());
    std::fs::write(&tmp, raw).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
}

pub fn parse_mode(mode: &str) -> Result<String, String> {
    let mode = mode.trim().to_lowercase();
    if !valid_mode(&mode) {
        return Err(redku_i18n::tf(
            "expected mode %q or %q, got %q",
            &[&MODE_EITHER, &MODE_MFA, &mode],
        ));
    }
    Ok(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_path_uses_calling_user_under_sudo() {
        let _lock = crate::sys::testenv::env_lock();
        // XDG_CONFIG_HOME empty + SUDO_UID=0 -> root's ~/.config.
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("SUDO_UID", "0"),
            ("XDG_CONFIG_HOME", ""),
            ("PKEXEC_UID", ""),
        ]);
        let path = policy_path();
        assert!(
            path.to_string_lossy()
                .ends_with(".config/redku/security-key.json"),
            "{path:?}"
        );
        assert!(
            path.to_string_lossy().starts_with("/root"),
            "root's home expected, got {path:?}"
        );
    }

    #[test]
    fn policy_round_trip() {
        let _lock = crate::sys::testenv::env_lock();
        let cfg = crate::sys::testenv::temp_dir("u2f-policy");
        let _guard =
            crate::sys::testenv::EnvGuard::set(&[("XDG_CONFIG_HOME", &cfg.to_string_lossy())]);
        assert_eq!(read_policy(), Policy::default());
        let policy = Policy {
            mode: "mfa".into(),
            touch_required: false,
            pin_verification: true,
            user_verification: true,
        };
        write_policy(&policy).unwrap();
        assert_eq!(read_policy(), policy);
        assert!(write_policy(&Policy {
            mode: "bogus".into(),
            ..Policy::default()
        })
        .is_err());
        assert_eq!(parse_mode(" MFA ").unwrap(), "mfa");
        assert!(parse_mode("either-or").is_err());
    }
}
