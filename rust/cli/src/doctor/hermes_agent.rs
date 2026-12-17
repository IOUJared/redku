//! The Hermes agent, mirroring `doctor/reconcile_hermes_agent.go`:
//! report-only — Redku setup leaves existing installs untouched; a
//! version that can be read is named, always with the pointer to
//! update through Hermes' own installer.

use std::path::PathBuf;
use std::time::Duration;

const HERMES_AGENT_INSTALL_DIR: &str = ".hermes/hermes-agent";

pub(crate) fn reconcile_hermes_agent(_check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let (version, installed) = installed_hermes_agent_version();
    if !installed {
        return super::ok_res(redku_i18n::t("Hermes agent not installed"));
    }

    let mut result = super::note_res(redku_i18n::t(
        "Hermes agent is installed; its version could not be read",
    ));
    if !version.is_empty() {
        result = super::note_res(redku_i18n::tf(
            "Hermes agent %s is installed; Redku setup leaves existing installs untouched",
            &[&version],
        ));
    }
    result.with_fix(redku_i18n::t(
        "update Hermes through its own installer or checkout",
    ))
}

fn installed_hermes_agent_version() -> (String, bool) {
    if let Some(bin) = find_hermes_agent_binary() {
        let dir = PathBuf::from(crate::sys::home()).join(HERMES_AGENT_INSTALL_DIR);
        let from_stamp = std::fs::read_to_string(dir.join("install-stamp.json"))
            .map(|stamp| stamp_version(&stamp))
            .unwrap_or_default();
        if !from_stamp.is_empty() {
            return (from_stamp, true);
        }
        return (probe_hermes_agent_version(&bin), true);
    }
    let dir = PathBuf::from(crate::sys::home()).join(HERMES_AGENT_INSTALL_DIR);
    let installed = std::fs::metadata(&dir)
        .map(|info| info.is_dir())
        .unwrap_or(false);
    (String::new(), installed)
}

/// The version Hermes' own install stamp records, without starting its
/// Python launcher (a diagnostic note does not justify a ~300 ms probe).
/// displayVersion wins; baseVersion is the fallback.
fn stamp_version(stamp: &str) -> String {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(stamp) else {
        return String::new();
    };
    for key in ["displayVersion", "baseVersion"] {
        if let Some(value) = parsed.get(key).and_then(|value| value.as_str()) {
            let version = normalize_hermes_agent_version(value);
            if !version.is_empty() {
                return version;
            }
        }
    }
    String::new()
}

fn find_hermes_agent_binary() -> Option<PathBuf> {
    if let Some(found) = crate::sys::look_path("hermes") {
        return Some(PathBuf::from(found));
    }
    let home = crate::sys::home();
    for candidate in [
        PathBuf::from(&home).join(".hermes/bin/hermes"),
        PathBuf::from(&home).join(".local/bin/hermes"),
    ] {
        if let Ok(info) = std::fs::metadata(&candidate) {
            if !info.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

fn probe_hermes_agent_version(bin: &std::path::Path) -> String {
    let mut command = std::process::Command::new(bin);
    command.arg("--version");
    let out =
        super::bounded_probe::run_bounded_probe(&mut command, Duration::from_secs(2), &|text| {
            text.contains('\n')
        });
    let line = out.trim().lines().next().unwrap_or("");
    for field in line.split_whitespace() {
        let candidate = field.trim_matches(|c| matches!(c, '(' | ')' | ',' | ';' | '[' | ']'));
        let version = normalize_hermes_agent_version(candidate);
        if !version.is_empty() {
            return version;
        }
    }
    String::new()
}

pub(crate) fn normalize_hermes_agent_version(value: &str) -> String {
    let version = value.trim().strip_prefix('v').unwrap_or(value.trim());
    if version.is_empty() {
        return String::new();
    }
    let first = version.chars().next().unwrap();
    if !first.is_ascii_digit() || !version.contains('.') {
        return String::new();
    }
    if version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        version.to_string()
    } else {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_version_reads_display_or_base_version() {
        let real =
            r#"{"schemaVersion":2,"baseVersion":"0.23.4","displayVersion":"0.23.4","distance":0}"#;
        assert_eq!(stamp_version(real), "0.23.4");
        let base_only = r#"{"baseVersion":"v1.2.3"}"#;
        assert_eq!(stamp_version(base_only), "1.2.3");
        let future = r#"{"displayVersion":"0.23.4+2.gabc"}"#;
        assert_eq!(stamp_version(future), "0.23.4+2.gabc");
        assert_eq!(stamp_version("not json"), "");
        assert_eq!(stamp_version(r#"{"displayVersion":"unknown"}"#), "");
    }

    #[test]
    fn normalize_hermes_agent_version_cases() {
        assert_eq!(normalize_hermes_agent_version("v1.2.3"), "1.2.3");
        assert_eq!(normalize_hermes_agent_version("1.2.3"), "1.2.3");
        assert_eq!(normalize_hermes_agent_version("(v1.2.3)"), "");
        assert_eq!(normalize_hermes_agent_version("abc"), "");
        assert_eq!(normalize_hermes_agent_version("vabc"), "");
        assert_eq!(normalize_hermes_agent_version("1"), "");
        assert_eq!(
            normalize_hermes_agent_version("1.2rc1+build"),
            "1.2rc1+build"
        );
        assert_eq!(normalize_hermes_agent_version(""), "");
    }
}
