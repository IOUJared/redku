//! The login shell, one source of truth, mirroring
//! `doctor/reconcile_login_shell.go`: /etc/passwd holds the account
//! shell usermod sets; the neutral store's desktop.env SHELL is a
//! derived copy the compositor exports. passwd is the source; the
//! store override only mirrors it. This aligns the derived side
//! back onto the account shell and refreshes the running session.
//! It never touches the account shell, and it leaves an absent
//! override absent.

use serde_json::Value;

/// The shell field of the target user's /etc/passwd row: the real
/// login shell, the value usermod writes. Empty when the user or the
/// file cannot be read.
pub(crate) fn account_login_shell(hooks: &super::Hooks) -> String {
    let Ok(account) = super::user_context::doctor_account(hooks) else {
        return String::new();
    };
    let path = (hooks.account_passwd_path)();
    let Ok(body) = std::fs::read_to_string(&path) else {
        return String::new();
    };
    for line in body.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() == 7 && parts[0] == account.username {
            return parts[6].to_string();
        }
    }
    String::new()
}

/// desktop.env's SHELL value and whether such a pair exists at all.
/// Absence is not drift: with no override the session inherits the
/// account shell, so the two states are told apart by the bool.
pub(crate) fn store_shell_override(raw: &str) -> (String, bool) {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return (String::new(), false);
    };
    let Some(env) = parsed
        .get("desktop")
        .and_then(|desktop| desktop.get("env"))
        .and_then(Value::as_array)
    else {
        return (String::new(), false);
    };
    for item in env {
        if item.get("key").and_then(Value::as_str) == Some("SHELL") {
            let value = item
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return (value, true);
        }
    }
    (String::new(), false)
}

/// Rewrites the existing SHELL pair in desktop.env to `path`, leaving
/// every other pair and store key intact. Only ever updates a pair
/// that is already there; an absent override is never created.
pub(crate) fn set_store_shell_override(raw: &str, path: &str) -> Result<String, String> {
    let mut doc = super::shell_config::parse_top_object(raw.as_bytes())?;
    if let Some(env) = doc
        .get_mut("desktop")
        .and_then(Value::as_object_mut)
        .and_then(|desktop| desktop.get_mut("env"))
        .and_then(Value::as_array_mut)
    {
        for item in env.iter_mut() {
            if item.get("key").and_then(Value::as_str) == Some("SHELL") {
                item.as_object_mut()
                    .expect("object")
                    .insert("value".to_string(), Value::String(path.to_string()));
            }
        }
    }
    Ok(super::shell_config::marshal_indent_sorted(&Value::Object(
        doc,
    )))
}

/// The bare name a user recognises (fish, zsh) out of a shell path.
fn shell_name(path: &str) -> String {
    if path.is_empty() {
        return path.to_string();
    }
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn reconcile_login_shell(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let account = account_login_shell(hooks);
    if account.is_empty() {
        return super::ok_res(redku_i18n::t(
            "could not read the account login shell to check it against the session",
        ));
    }
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    let raw = std::fs::read_to_string(&store).unwrap_or_default();
    let (override_value, present) = store_shell_override(&raw);
    if !present {
        return super::ok_res(redku_i18n::tf(
            "no session shell override; the session inherits the %s account login shell",
            &[&quoted(&shell_name(&account))],
        ));
    }
    if override_value == account {
        return super::ok_res(redku_i18n::tf(
            "login shell is %s on both the account and the session override",
            &[&quoted(&shell_name(&account))],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "the account login shell is %s but the session still exports %s, so anything reading $SHELL runs the wrong one",
            &[&quoted(&shell_name(&account)), &quoted(&shell_name(&override_value))],
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor points the session override back at %s",
            &[&quoted(&shell_name(&account))],
        ));
    }
    let fixed = match set_store_shell_override(&raw, &account) {
        Ok(fixed) => fixed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not align the session shell override to %s: %v",
                &[&quoted(&shell_name(&account)), &err],
            ))
            .with_fix("redku doctor");
        }
    };
    if let Err(err) = super::desktop_store::write_store(&store, fixed.as_bytes()) {
        return super::fail_res(redku_i18n::tf(
            "could not save the session shell override: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    // Refresh the running session through the host service seam.
    let _ = (hooks.service)(&["env", &format!("SHELL={account}")]);
    super::fixed_res(redku_i18n::tf(
        "the session exported %s but the account login shell is %s; pointed the override at %s and refreshed the running session",
        &[
            &quoted(&shell_name(&override_value)),
            &quoted(&shell_name(&account)),
            &quoted(&shell_name(&account)),
        ],
    ))
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn account_login_shell_uses_resolved_sudo_user() {
        let _lock = env_lock();
        let dir = temp_dir("login-shell-passwd");
        let passwd = dir.join("passwd");
        std::fs::write(
            &passwd,
            "root:x:0:0:root:/root:/bin/bash\ndesktop:x:1007:1007::/home/desktop:/usr/bin/zsh\n",
        )
        .unwrap();
        let hooks = super::super::Hooks {
            euid: Rc::new(|| 0),
            lookup_user: Rc::new(|name: &str| {
                Ok(super::super::user_context::DoctorUser {
                    username: name.to_string(),
                    uid: "1007".to_string(),
                    gid: "1007".to_string(),
                    home_dir: "/home/desktop".to_string(),
                })
            }),
            account_passwd_path: Rc::new({
                let passwd = passwd.to_string_lossy().into_owned();
                move || passwd.clone()
            }),
            ..super::super::Hooks::default()
        };
        let _guard = EnvGuard::set(&[("SUDO_USER", "desktop"), ("HOME", "/root")]);
        super::super::user_context::configure_doctor_user(&hooks, true).unwrap();
        assert_eq!(account_login_shell(&hooks), "/usr/bin/zsh");
    }

    fn store_home(
        env_json: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        std::path::PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("login-shell-home");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        let dir = config.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("desktop.json");
        std::fs::write(
            &store,
            format!(r#"{{"desktop":{{"env":{env_json},"cursor":{{"theme":"Bibata"}}}}}}"#),
        )
        .unwrap();
        (lock, guard, store)
    }

    fn shell_hooks(synced: Rc<RefCell<Vec<String>>>) -> super::super::Hooks {
        super::super::Hooks {
            account_passwd_path: Rc::new(|| "/dev/null".to_string()),
            service: Rc::new(move |args: &[&str]| {
                synced.borrow_mut().push(args.join(" "));
                0
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn login_shell_agrees() {
        // account shell /usr/bin/zsh via a passwd fixture is covered by
        // the resolved-user test; here the override matches by stubbing
        // the account shell through the passwd path seam.
        let (_lock, _guard, _store) = store_home(r#"[{"key":"SHELL","value":"/usr/bin/zsh"}]"#);
        let dir = temp_dir("login-shell-agree-passwd");
        let passwd = dir.join("passwd");
        let username = std::env::var("USER").unwrap_or_default();
        std::fs::write(
            &passwd,
            format!("{username}:x:1000:1000::/home/u:/usr/bin/zsh\n"),
        )
        .unwrap();
        let synced = Rc::new(RefCell::new(Vec::new()));
        let mut hooks = shell_hooks(synced);
        hooks.account_passwd_path = Rc::new({
            let passwd = passwd.to_string_lossy().into_owned();
            move || passwd.clone()
        });
        hooks.current_user = Rc::new({
            let username = username.clone();
            move || {
                Ok(super::super::user_context::DoctorUser {
                    username: username.clone(),
                    uid: "1000".to_string(),
                    gid: "1000".to_string(),
                    home_dir: "/home/u".to_string(),
                })
            }
        });
        let result = reconcile_login_shell(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn login_shell_drift_repaired() {
        let (_lock, _guard, store) = store_home(r#"[{"key":"SHELL","value":"/usr/bin/fish"}]"#);
        let dir = temp_dir("login-shell-drift-passwd");
        let passwd = dir.join("passwd");
        let username = std::env::var("USER").unwrap_or_default();
        std::fs::write(
            &passwd,
            format!("{username}:x:1000:1000::/home/u:/usr/bin/zsh\n"),
        )
        .unwrap();
        let synced = Rc::new(RefCell::new(Vec::new()));
        let synced_clone = synced.clone();
        let mut hooks = shell_hooks(synced);
        hooks.account_passwd_path = Rc::new({
            let passwd = passwd.to_string_lossy().into_owned();
            move || passwd.clone()
        });
        hooks.current_user = Rc::new({
            let username = username.clone();
            move || {
                Ok(super::super::user_context::DoctorUser {
                    username: username.clone(),
                    uid: "1000".to_string(),
                    gid: "1000".to_string(),
                    home_dir: "/home/u".to_string(),
                })
            }
        });

        let result = reconcile_login_shell(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        let result = reconcile_login_shell(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let raw = std::fs::read_to_string(&store).unwrap();
        let (value, present) = store_shell_override(&raw);
        assert!(present);
        assert_eq!(value, "/usr/bin/zsh");
        assert_eq!(synced_clone.borrow().clone(), ["env SHELL=/usr/bin/zsh"]);
    }

    #[test]
    fn login_shell_no_override_is_not_drift() {
        let (_lock, _guard, _store) = store_home(r#"[{"key":"EDITOR","value":"nvim"}]"#);
        let dir = temp_dir("login-shell-nooverride-passwd");
        let passwd = dir.join("passwd");
        let username = std::env::var("USER").unwrap_or_default();
        std::fs::write(
            &passwd,
            format!("{username}:x:1000:1000::/home/u:/usr/bin/zsh\n"),
        )
        .unwrap();
        let synced = Rc::new(RefCell::new(Vec::new()));
        let mut hooks = shell_hooks(synced);
        hooks.account_passwd_path = Rc::new({
            let passwd = passwd.to_string_lossy().into_owned();
            move || passwd.clone()
        });
        hooks.current_user = Rc::new({
            let username = username.clone();
            move || {
                Ok(super::super::user_context::DoctorUser {
                    username: username.clone(),
                    uid: "1000".to_string(),
                    gid: "1000".to_string(),
                    home_dir: "/home/u".to_string(),
                })
            }
        });
        let result = reconcile_login_shell(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("no session shell override"),
            "{result:?}"
        );
    }

    #[test]
    fn set_store_shell_override_leaves_other_state_alone() {
        let raw = r#"{"desktop":{"env":[{"key":"SHELL","value":"/usr/bin/fish"},{"key":"EDITOR","value":"nvim"}],"cursor":{"theme":"Bibata"}},"other":1}"#;
        let out = set_store_shell_override(raw, "/usr/bin/zsh").unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        let env = parsed["desktop"]["env"].as_array().unwrap();
        assert_eq!(env[0]["value"], "/usr/bin/zsh");
        assert_eq!(env[1]["value"], "nvim");
        assert_eq!(parsed["desktop"]["cursor"]["theme"], "Bibata");
        assert_eq!(parsed["other"], 1);
    }
}
