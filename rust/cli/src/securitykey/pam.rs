//! pam_u2f wiring for sudo/polkit/login, mirroring Go's
//! `internal/securitykey/pam.go`.

use std::io::Write as _;
use std::path::PathBuf;

use super::config::{read_policy, MODE_MFA};

pub const TARGET_SUDO: &str = "sudo";
pub const TARGET_POLKIT: &str = "polkit";
pub const TARGET_LOGIN: &str = "login";

fn pam_root() -> PathBuf {
    match std::env::var("REDKU_SECURITY_KEY_PAM_ROOT") {
        Ok(root) if !root.is_empty() => PathBuf::from(root),
        _ => PathBuf::from("/etc/pam.d"),
    }
}

pub fn target_name(target: &str) -> Result<&'static str, String> {
    match target {
        "sudo" => Ok("sudo"),
        "polkit" | "polkit-1" => Ok("polkit-1"),
        "login" | "sddm" => Ok("sddm"),
        other => Err(redku_i18n::tf("unknown target %q", &[&other])),
    }
}

fn pam_path(target: &str) -> Result<PathBuf, String> {
    Ok(pam_root().join(target_name(target)?))
}

pub fn default_origin() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let host = if host.is_empty() {
        "localhost".to_string()
    } else {
        host
    };
    format!("pam://{host}")
}

/// The pam_u2f line the current policy produces.
pub fn pam_line() -> String {
    let origin = default_origin();
    let policy = read_policy();
    let control = if policy.mode == MODE_MFA {
        "required"
    } else {
        "sufficient"
    };
    let mut parts: Vec<String> = vec![
        "auth".to_string(),
        control.to_string(),
        "pam_u2f.so".to_string(),
        "openasuser".to_string(),
        "cue".to_string(),
        format!("origin={origin}"),
        format!("appid={origin}"),
    ];
    parts.push(if policy.touch_required {
        "userpresence=1".to_string()
    } else {
        "userpresence=0".to_string()
    });
    if policy.pin_verification {
        parts.push("pinverification=1".to_string());
    }
    if policy.user_verification {
        parts.push("userverification=1".to_string());
    } else {
        parts.push("userverification=0".to_string());
    }
    parts.join(" ")
}

pub fn pam_enabled(target: &str) -> bool {
    let Ok(path) = pam_path(target) else {
        return false;
    };
    match std::fs::read_to_string(path) {
        Ok(raw) => raw.contains("pam_u2f.so"),
        Err(_) => false,
    }
}

/// Removes every pam_u2f line, then (when enabling) prepends the
/// current policy line.
pub fn apply_pam_text(content: &str, on: bool) -> String {
    let text: Vec<&str> = content
        .split('\n')
        .filter(|line| !line.contains("pam_u2f.so"))
        .collect();
    let text = text.join("\n");
    if !on {
        return text;
    }
    if text.is_empty() {
        return format!("{}\n", pam_line());
    }
    format!("{}\n{}", pam_line(), text)
}

pub fn apply_pam_file(path: &std::path::Path, on: bool) -> Result<(), String> {
    let raw = std::fs::read_to_string(path).map_err(|err| {
        redku_i18n::tf(
            "read %s: %v",
            &[&path.to_string_lossy().into_owned(), &err.to_string()],
        )
    })?;
    let out = apply_pam_text(&raw, on);
    if out == raw {
        return Ok(());
    }
    let info = std::fs::metadata(path).map_err(|err| err.to_string())?;
    // tmp+rename in the same directory, preserving the mode.
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = dir.join(format!(
        ".redku-u2f-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write = (|| -> Result<(), String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
            options.mode(info.permissions().mode() & 0o7777);
        }
        let mut file = options.open(&tmp).map_err(|err| err.to_string())?;
        file.write_all(out.as_bytes())
            .map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(())
}

pub fn pam_writable(path: &std::path::Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

fn enabled_targets() -> Vec<&'static str> {
    [TARGET_SUDO, TARGET_POLKIT, TARGET_LOGIN]
        .into_iter()
        .filter(|target| pam_enabled(target))
        .collect()
}

/// Rewrites the pam_u2f line in every enabled target so a policy
/// change (mode/touch/PIN/UV) reaches the live stacks.
pub fn rewrite_enabled_targets() -> Result<(), String> {
    let mut errs: Vec<String> = Vec::new();
    for target in enabled_targets() {
        match pam_path(target) {
            Ok(path) => {
                if let Err(err) = apply_pam_file(&path, true) {
                    errs.push(err);
                }
            }
            Err(err) => errs.push(err),
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("; "))
    }
}

/// Converges one target's stack: in place on the fixture path,
/// otherwise escalates through pkexec.
pub fn apply_pam_half(target: &str, on: bool) -> Result<(), String> {
    let path = pam_path(target)?;
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if apply_pam_text(&raw, on) == raw {
            return Ok(());
        }
    }
    let fixture = std::env::var_os("REDKU_SECURITY_KEY_PAM_ROOT").is_some_and(|v| !v.is_empty());
    if fixture && pam_writable(&path) {
        return apply_pam_file(&path, on);
    }
    escalate_apply_pam(target, on)
}

fn escalate_apply_pam(target: &str, on: bool) -> Result<(), String> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let state = if on { "on" } else { "off" };
    let exe = super::self_exe();
    let status = std::process::Command::new("pkexec")
        .args([
            "env",
            &format!("PKEXEC_UID={uid}"),
            &exe,
            "security-key",
            "apply-pam",
            target,
            state,
        ])
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .stdin(std::process::Stdio::inherit())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {code}"),
            None => "signal terminated".to_string(),
        })
    }
}

pub fn run_apply_pam(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err(redku_i18n::t(
            "usage: redku security-key apply-pam <sudo|polkit|login> <on|off>",
        )
        .to_string());
    }
    let on = super::set::parse_on_off(&args[1])?;
    let path = pam_path(&args[0])?;
    if !pam_writable(&path) {
        return Err(redku_i18n::tf(
            "%s is not writable (run via pkexec/root)",
            &[&path.to_string_lossy().into_owned()],
        ));
    }
    apply_pam_file(&path, on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::securitykey::config::Policy;

    fn sandbox(pam_body: &str) -> (std::path::PathBuf, crate::sys::testenv::EnvGuard) {
        let dir = crate::sys::testenv::temp_dir("u2f-pam-root");
        std::fs::write(dir.join("sudo"), pam_body).unwrap();
        let guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_SECURITY_KEY_PAM_ROOT", &dir.to_string_lossy()),
            ("XDG_CONFIG_HOME", &dir.to_string_lossy()),
        ]);
        (dir, guard)
    }

    #[test]
    fn pam_line_follows_policy() {
        let _lock = crate::sys::testenv::env_lock();
        let (_dir, _guard) = sandbox("auth required pam_unix.so\n");
        crate::securitykey::config::write_policy(&Policy::default()).unwrap();
        let line = pam_line();
        assert!(line.contains("auth sufficient pam_u2f.so"), "{line}");
        assert!(line.contains("userpresence=1"), "{line}");
        assert!(line.contains("userverification=0"), "{line}");
        assert!(!line.contains("pinverification"), "{line}");

        crate::securitykey::config::write_policy(&Policy {
            mode: "mfa".into(),
            touch_required: false,
            pin_verification: true,
            user_verification: true,
        })
        .unwrap();
        let line = pam_line();
        assert!(line.contains("auth required pam_u2f.so"), "{line}");
        assert!(line.contains("userpresence=0"), "{line}");
        assert!(line.contains("pinverification=1"), "{line}");
        assert!(line.contains("userverification=1"), "{line}");
    }

    #[test]
    fn apply_pam_text_insert_and_strip() {
        let _lock = crate::sys::testenv::env_lock();
        let (_dir, _guard) = sandbox("");
        let stock = "auth required pam_unix.so\naccount required pam_unix.so\n";
        let wired = apply_pam_text(stock, true);
        assert!(wired.starts_with("auth sufficient pam_u2f.so"), "{wired}");
        assert!(wired.contains("pam_unix.so"));
        // Idempotent.
        assert_eq!(apply_pam_text(&wired, true), wired);
        // Strip restores the stock text byte-for-byte.
        assert_eq!(apply_pam_text(&wired, false), stock);
        // Empty file gets just the line.
        assert!(apply_pam_text("", true).ends_with('\n'));
    }

    #[test]
    fn run_apply_pam_uses_fixture_root() {
        let _lock = crate::sys::testenv::env_lock();
        let (dir, _guard) = sandbox("auth required pam_unix.so\n");
        run_apply_pam(&["sudo".to_string(), "on".to_string()]).unwrap();
        assert!(pam_enabled("sudo"));
        run_apply_pam(&["sudo".to_string(), "off".to_string()]).unwrap();
        assert!(!pam_enabled("sudo"));
        let _ = dir;
    }
}
