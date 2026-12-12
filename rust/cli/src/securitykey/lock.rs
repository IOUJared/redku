//! The lock-screen key half, mirroring Go's
//! `internal/securitykey/lock.go`: the lock screen runs its own
//! PAM conversations as the user, from files it owns under
//! ~/.config/qylock/pam/, validated strictly (owner, mode, no
//! symlinks, exact policy content) before being trusted.

use std::ffi::CString;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::config::{actor_config_home, read_policy, Policy, MODE_MFA};
use super::pam::pam_line;

/// The lock conversation the key half arms.
const LOCK_PAM_SERVICE: &str = "redku-lock-key";

pub fn lock_pam_path() -> PathBuf {
    actor_config_home()
        .join("qylock/pam")
        .join(LOCK_PAM_SERVICE)
}

pub fn lock_enabled() -> bool {
    validate_lock_pam().is_ok()
}

fn lock_pam_exists() -> bool {
    lock_pam_path().symlink_metadata().is_ok()
}

fn lock_owner_uid() -> u32 {
    for key in ["SUDO_UID", "PKEXEC_UID"] {
        if let Ok(raw) = std::env::var(key) {
            if let Ok(uid) = raw.trim().parse::<i64>() {
                if uid >= 0 {
                    return uid as u32;
                }
            }
        }
    }
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn validate_lock_path(path: &Path, want_dir: bool, exact_mode: Option<u32>) -> Result<(), String> {
    let info = path.symlink_metadata().map_err(|err| err.to_string())?;
    let display = path.to_string_lossy().into_owned();
    if info.file_type().is_symlink() {
        return Err(format!("{display} is a symbolic link"));
    }
    let type_ok = if want_dir {
        info.is_dir()
    } else {
        info.is_file()
    };
    if !type_ok {
        return Err(format!("{display} has the wrong file type"));
    }
    if info.uid() != lock_owner_uid() {
        return Err(format!("{display} is not owned by the lock user"));
    }
    let perm = info.permissions().mode() & 0o777;
    if perm & 0o022 != 0 {
        return Err(format!("{display} is writable by another user"));
    }
    if let Some(want) = exact_mode {
        if perm != want {
            return Err(format!("{display} has mode {perm:04o}, want {want:04o}"));
        }
    }
    Ok(())
}

use std::os::unix::fs::PermissionsExt as _;

fn chown_to_lock_user(path: &Path) -> Result<(), String> {
    let cstr = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "path contains NUL".to_string())?;
    // SAFETY: cstr is a valid NUL-terminated path; uid is the lock owner.
    let rc = unsafe { libc::chown(cstr.as_ptr(), lock_owner_uid(), u32::MAX) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

fn ensure_dir_owned(dir: &Path, create: bool) -> Result<(), String> {
    if create {
        match std::fs::create_dir(dir) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                }
                chown_to_lock_user(dir)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    validate_lock_path(dir, true, None)
}

fn lock_pam_dir(create: bool) -> Result<PathBuf, String> {
    let config_home = actor_config_home();
    let config_home = std::path::Path::new(&config_home);
    if !config_home.is_absolute() {
        return Err("security-key config home must be absolute".to_string());
    }
    if create && !config_home.exists() {
        match std::fs::create_dir(config_home) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    let _ = std::fs::set_permissions(
                        config_home,
                        std::fs::Permissions::from_mode(0o700),
                    );
                }
                chown_to_lock_user(config_home)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    validate_lock_path(config_home, true, None)?;
    let mut dir = config_home.to_path_buf();
    for name in ["qylock", "pam"] {
        dir.push(name);
        ensure_dir_owned(&dir, create)?;
    }
    Ok(dir)
}

fn validate_lock_pam() -> Result<(), String> {
    let reason = lock_unsupported_reason(&read_policy());
    if !reason.is_empty() {
        return Err(reason);
    }
    lock_pam_dir(false)?;
    let path = lock_pam_path();
    validate_lock_path(&path, false, Some(0o600))?;
    let mut file = std::fs::File::open(&path).map_err(|err| err.to_string())?;
    let info = file.metadata().map_err(|err| err.to_string())?;
    let path_info = path.symlink_metadata().map_err(|err| err.to_string())?;
    if (info.dev(), info.ino()) != (path_info.dev(), path_info.ino()) {
        return Err(format!(
            "{} changed while it was checked",
            path.to_string_lossy()
        ));
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw).map_err(|err| err.to_string())?;
    if raw != lock_pam_text().as_bytes() {
        return Err(format!(
            "{} does not contain Redku's lock PAM policy",
            path.to_string_lossy()
        ));
    }
    Ok(())
}

pub fn run_check_lock(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: redku security-key check-lock".to_string());
    }
    validate_lock_pam()
}

/// A key-only conversation can only ever be an alternative to
/// the password, never a second factor.
pub fn lock_unsupported_reason(policy: &Policy) -> String {
    if policy.mode == MODE_MFA {
        redku_i18n::t("not supported in security key + password mode").to_string()
    } else {
        String::new()
    }
}

/// An enrolled credential carries its own flags (+pin), which
/// pam_u2f enforces whatever the PAM line says.
pub fn lock_asks_pin(policy: &Policy, creds: &[String]) -> bool {
    if policy.pin_verification {
        return true;
    }
    creds.iter().any(|cred| {
        cred.rsplit(',')
            .next()
            .is_some_and(|last| last.contains("+pin"))
    })
}

pub fn lock_pam_text() -> String {
    format!(
        "#%PAM-1.0\n# Written by `redku security-key set lock on`; regenerated when the policy changes.\n{}\nauth        required    pam_deny.so\naccount     required    pam_unix.so\npassword    required    pam_deny.so\nsession     required    pam_unix.so\n",
        pam_line()
    )
}

fn write_lock_pam() -> Result<(), String> {
    let dir = lock_pam_dir(true)?;
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = dir.join(format!(
        ".{LOCK_PAM_SERVICE}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write = (|| -> Result<(), String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(|err| err.to_string())?;
        chown_to_lock_user(&tmp)?;
        file.write_all(lock_pam_text().as_bytes())
            .map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, lock_pam_path()).map_err(|err| err.to_string())?;
    // Fsync the directory so the rename itself is durable.
    if let Ok(handle) = std::fs::File::open(&dir) {
        let _ = handle.sync_all();
    }
    Ok(())
}

pub fn set_lock(on: bool) -> Result<(), String> {
    if !on {
        if !lock_pam_exists() {
            return Ok(());
        }
        lock_pam_dir(false)?;
        return std::fs::remove_file(lock_pam_path()).map_err(|err| err.to_string());
    }
    let reason = lock_unsupported_reason(&read_policy());
    if !reason.is_empty() {
        return Err(redku_i18n::tf(
            "cannot enable the lock screen: %s",
            &[&reason],
        ));
    }
    super::set::require_enrollment("lock")?;
    write_lock_pam()
}

/// Keeps an enabled lock in step with the policy. A policy the
/// lock cannot honour turns it off rather than leaving a stack
/// that would ignore it.
pub fn rewrite_lock() -> Result<(), String> {
    if !lock_pam_exists() {
        return Ok(());
    }
    let reason = lock_unsupported_reason(&read_policy());
    if !reason.is_empty() {
        set_lock(false)?;
        println!(
            "{}",
            redku_i18n::tf(
                "note: security key turned off for the lock screen (%s)",
                &[&reason]
            )
        );
        return Ok(());
    }
    write_lock_pam()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::securitykey::authfile::load_auth_file;

    fn sandbox() -> (std::path::PathBuf, crate::sys::testenv::EnvGuard) {
        let cfg = crate::sys::testenv::temp_dir("u2f-lock-cfg");
        let guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("USER", "jared"),
        ]);
        // Ensure no stale auth file env leaks in.
        (cfg, guard)
    }

    fn enroll_one() {
        let path = super::super::auth_file_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, "jared:cred1,es256,+presence\n").unwrap();
    }

    #[test]
    fn set_lock_needs_enrollment() {
        let _lock = crate::sys::testenv::env_lock();
        let (_cfg, _guard) = sandbox();
        // require_enrollment also needs pamu2fcfg; where it is
        // absent the error still fires (either way set_lock fails).
        assert!(set_lock(true).is_err());
    }

    #[test]
    fn set_lock_writes_user_pam_file() {
        let _lock = crate::sys::testenv::env_lock();
        let (_cfg, _guard) = sandbox();
        enroll_one();
        // requireEnrollment checks pamu2fcfg presence + creds; on
        // a box without pamu2fcfg this errors before writing.
        if !crate::sys::has("pamu2fcfg") {
            return;
        }
        set_lock(true).unwrap();
        assert!(lock_pam_exists());
        assert!(lock_enabled());
        let text = std::fs::read_to_string(lock_pam_path()).unwrap();
        assert!(text.contains("pam_u2f.so"), "{text}");
        assert!(
            text.contains("auth        required    pam_deny.so"),
            "{text}"
        );
        // And it turns off cleanly.
        set_lock(false).unwrap();
        assert!(!lock_pam_exists());
    }

    #[test]
    fn lock_pam_text_and_pin_detection() {
        let _lock = crate::sys::testenv::env_lock();
        let (_cfg, _guard) = sandbox();
        let text = lock_pam_text();
        assert!(text.starts_with("#%PAM-1.0\n"));
        assert!(text.contains("pam_u2f.so"));
        let policy = Policy::default();
        assert!(lock_asks_pin(&policy, &["cred,es256,+pin".to_string()]));
        assert!(!lock_asks_pin(
            &policy,
            &["cred,es256,+presence".to_string()]
        ));
        let pin_policy = Policy {
            pin_verification: true,
            ..Policy::default()
        };
        assert!(lock_asks_pin(&pin_policy, &[]));
        let _ = load_auth_file();
    }

    #[test]
    fn mfa_mode_refuses_lock() {
        let _lock = crate::sys::testenv::env_lock();
        let (_cfg, _guard) = sandbox();
        enroll_one();
        crate::securitykey::config::write_policy(&Policy {
            mode: MODE_MFA.to_string(),
            ..Policy::default()
        })
        .unwrap();
        let err = set_lock(true).unwrap_err();
        assert!(err.contains("cannot enable"), "{err}");
    }
}
