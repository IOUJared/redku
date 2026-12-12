//! Doctor's user context, mirroring `doctor/user_context.go`: keep
//! read-only sudo runs pointed at the desktop account, and refuse
//! repairing runs under sudo so files it creates stay owned by the user;
//! individual system repairs ask for sudo themselves.

use std::path::PathBuf;

/// The account fields doctor needs from a passwd entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DoctorUser {
    pub username: String,
    pub uid: String,
    pub gid: String,
    pub home_dir: String,
}

fn parse_passwd(content: &str, predicate: &dyn Fn(&[&str]) -> bool) -> Option<DoctorUser> {
    for line in content.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 6 || !predicate(&fields) {
            continue;
        }
        return Some(DoctorUser {
            username: fields[0].to_string(),
            uid: fields[2].to_string(),
            gid: fields[3].to_string(),
            home_dir: fields[5].to_string(),
        });
    }
    None
}

fn read_passwd() -> String {
    std::fs::read_to_string("/etc/passwd").unwrap_or_default()
}

/// `user.Lookup`, production behaviour.
pub(crate) fn lookup_user(name: &str) -> Result<DoctorUser, String> {
    let content = read_passwd();
    parse_passwd(&content, &|fields| fields[0] == name)
        .ok_or_else(|| format!("user: unknown user {name}"))
}

/// `user.Current`, production behaviour: the passwd entry for our uid,
/// falling back to `$USER`/`$HOME` when there is none.
pub(crate) fn current_user() -> Result<DoctorUser, String> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() }.to_string();
    let content = read_passwd();
    if let Some(user) = parse_passwd(&content, &|fields| fields[2] == uid) {
        return Ok(user);
    }
    let username = std::env::var("USER").unwrap_or_default();
    if username.is_empty() {
        return Err("user: $USER is not set".to_string());
    }
    Ok(DoctorUser {
        username,
        uid,
        gid: String::new(),
        home_dir: crate::sys::home(),
    })
}

/// The resolved sudo account, or the current one when doctor was not
/// pointed at the desktop account. Mirrors `doctorAccount`.
#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn doctor_account(hooks: &super::Hooks) -> Result<DoctorUser, String> {
    if let Some(user) = hooks
        .resolved_user
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(user);
    }
    (hooks.current_user)()
}

/// Keeps read-only sudo runs pointed at the desktop account; a repairing
/// doctor must run as that account so files it creates remain owned by
/// the user. Mirrors `configureDoctorUser`.
pub(crate) fn configure_doctor_user(hooks: &super::Hooks, read_only: bool) -> Result<(), String> {
    *hooks
        .resolved_user
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    if (hooks.euid)() != 0 {
        return Ok(());
    }
    let name = std::env::var("SUDO_USER").unwrap_or_default();
    if name.is_empty() || name == "root" {
        return Err(redku_i18n::t(
            "run `redku doctor` from the desktop user account, not a root shell; it asks for sudo when a system repair needs it",
        )
        .to_string());
    }
    let account = (hooks.lookup_user)(&name)
        .map_err(|err| redku_i18n::tf("resolve sudo user %s: %v", &[&quoted(&name), &err]))?;
    if account.home_dir.is_empty() || account.uid.is_empty() {
        return Err(redku_i18n::tf(
            "sudo user %s has no usable home or uid",
            &[&quoted(&name)],
        ));
    }
    if !read_only {
        return Err(redku_i18n::tf(
            "run `redku doctor` without sudo so user repairs stay owned by %s; it asks for sudo when a system repair needs it",
            &[&name],
        ));
    }
    let root_home = std::env::var("HOME").unwrap_or_default();
    *hooks
        .resolved_user
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(account.clone());
    std::env::set_var("HOME", &account.home_dir);
    std::env::set_var("USER", &account.username);
    std::env::set_var("LOGNAME", &account.username);
    set_doctor_xdg_home(
        "XDG_CONFIG_HOME",
        &root_home,
        PathBuf::from(&account.home_dir).join(".config"),
    );
    set_doctor_xdg_home(
        "XDG_CACHE_HOME",
        &root_home,
        PathBuf::from(&account.home_dir).join(".cache"),
    );
    set_doctor_xdg_home(
        "XDG_DATA_HOME",
        &root_home,
        PathBuf::from(&account.home_dir).join(".local/share"),
    );
    set_doctor_xdg_home(
        "XDG_STATE_HOME",
        &root_home,
        PathBuf::from(&account.home_dir).join(".local/state"),
    );
    let runtime_dir = format!("/run/user/{}", account.uid);
    std::env::set_var("XDG_RUNTIME_DIR", &runtime_dir);
    std::env::set_var(
        "DBUS_SESSION_BUS_ADDRESS",
        format!("unix:path={runtime_dir}/bus"),
    );
    Ok(())
}

fn set_doctor_xdg_home(key: &str, old_home: &str, fallback: PathBuf) {
    let value = std::env::var(key).unwrap_or_default();
    if value.is_empty() || path_within(&value, old_home) || path_within(&value, "/root") {
        std::env::set_var(key, fallback.to_string_lossy().into_owned());
    }
}

/// The lexical `filepath.Clean` both operands get in Go's `pathWithin`.
fn clean_path(path: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    if path.starts_with('/') {
        PathBuf::from("/").join(out)
    } else {
        out
    }
}

fn path_within(path: &str, dir: &str) -> bool {
    if path.is_empty() || dir.is_empty() {
        return false;
    }
    let path = clean_path(path);
    let dir = clean_path(dir);
    path == dir || path.starts_with(&dir)
}

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, EnvGuard};
    use std::rc::Rc;

    fn sudo_hooks() -> super::super::Hooks {
        super::super::Hooks {
            euid: Rc::new(|| 0),
            lookup_user: Rc::new(|name: &str| {
                Ok(DoctorUser {
                    username: name.to_string(),
                    uid: "1007".to_string(),
                    gid: "1007".to_string(),
                    home_dir: "/home/desktop".to_string(),
                })
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn configure_resolves_sudo_user_home() {
        let _lock = env_lock();
        let hooks = sudo_hooks();
        let _guard = EnvGuard::set(&[
            ("SUDO_USER", "desktop"),
            ("HOME", ""),
            ("USER", "root"),
            ("LOGNAME", "root"),
            ("XDG_CONFIG_HOME", "/root/.config"),
            ("XDG_CACHE_HOME", "/root/.cache"),
            ("XDG_DATA_HOME", "/root/.local/share"),
            ("XDG_STATE_HOME", "/root/.local/state"),
            ("XDG_RUNTIME_DIR", ""),
            ("DBUS_SESSION_BUS_ADDRESS", ""),
        ]);
        configure_doctor_user(&hooks, true).unwrap();
        assert_eq!(crate::sys::home(), "/home/desktop");
        assert_eq!(crate::sys::config_home(), "/home/desktop/.config");
        assert_eq!(crate::sys::state_dir(), "/home/desktop/.local/state/redku");
        assert_eq!(
            clean_path(&std::env::var("XDG_RUNTIME_DIR").unwrap()),
            PathBuf::from("/run/user/1007")
        );
        assert_eq!(
            std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
            "unix:path=/run/user/1007/bus"
        );
        assert_eq!(super::super::doctor_user(), "desktop");
        let account = doctor_account(&hooks).unwrap();
        assert_eq!(account.username, "desktop");
        assert_eq!(account.uid, "1007");
    }

    #[test]
    fn configure_refuses_root_owned_repairs() {
        let _lock = env_lock();
        let hooks = sudo_hooks();
        let _guard = EnvGuard::set(&[("SUDO_USER", "desktop"), ("HOME", "/root")]);
        let err = configure_doctor_user(&hooks, false).unwrap_err();
        assert!(
            err.contains("without sudo"),
            "repairing sudo doctor error = {err:?}, want run-without-sudo guidance"
        );
    }

    #[test]
    fn configure_refuses_root_shell() {
        let _lock = env_lock();
        let hooks = sudo_hooks();
        let _guard = EnvGuard::set(&[("SUDO_USER", "")]);
        let err = configure_doctor_user(&hooks, false).unwrap_err();
        assert!(
            err.contains("desktop user account") && err.contains("asks for sudo"),
            "root-shell doctor error = {err:?}, want normal-user guidance"
        );
    }

    #[test]
    fn path_within_cases() {
        assert!(path_within("/root/.config", "/root"));
        assert!(path_within("/root", "/root"));
        assert!(!path_within("/rootx", "/root"));
        assert!(!path_within("/home/desktop/.config", "/root"));
        assert!(path_within("/root/../root/.cache", "/root"));
    }
}
