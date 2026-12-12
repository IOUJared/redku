//! Session target units, mirroring
//! `doctor/reconcile_session_target.go`: the session target was
//! renamed, and an existing box still wants its units under the old
//! name — after an update the new target owns nothing, so starting
//! it starts no shell and the desktop comes up black. This moves
//! each stale want onto the new target. Idempotent; retired once
//! every box has migrated.

use std::path::PathBuf;

/// The retired target, named only to migrate off it.
const RETIRED_SESSION_TARGET: &str = "hyprland-session.target";
const SESSION_TARGET: &str = "redku-session.target";

fn user_unit_dir() -> PathBuf {
    PathBuf::from(crate::sys::config_home()).join("systemd/user")
}

fn retired_wants_dir() -> PathBuf {
    user_unit_dir().join(format!("{RETIRED_SESSION_TARGET}.wants"))
}

/// The unit names still symlinked under the retired target's .wants
/// dir, sorted; empty when the dir is absent or holds nothing.
fn stale_session_wants() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(retired_wants_dir()) else {
        return Vec::new();
    };
    let mut units: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    units.sort();
    units
}

pub(crate) fn reconcile_session_target(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let init_system = match (hooks.init_system)() {
        Ok(init) => init,
        Err(_) => {
            return super::note_res(redku_i18n::t(
                "could not identify the session supervisor; retired systemd targets were not checked",
            ));
        }
    };
    if init_system != "systemd" {
        return super::ok_res(redku_i18n::t(
            "the runit session roster replaces systemd session targets",
        ));
    }
    let stale = stale_session_wants();
    if stale.is_empty() {
        return super::ok_res(redku_i18n::t(
            "session units are wanted by the current target",
        ));
    }
    let list = stale.join(", ");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "session units are still wanted by the retired target, so the desktop comes up with no shell: %s",
            &[&list],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor re-enables them under the current session target",
        ));
    }
    let dir = retired_wants_dir();
    let mut migrated: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for unit in &stale {
        match std::fs::remove_file(dir.join(unit)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                failed.push(unit.clone());
                continue;
            }
        }
        if (hooks.service)(&["--user", "enable", unit]) != super::EXIT_OK {
            failed.push(unit.clone());
            continue;
        }
        migrated.push(unit.clone());
    }
    // Drop the now-empty retired .wants dir so a second run is a
    // clean no-op.
    let _ = std::fs::remove_dir(&dir);
    let _ = (hooks.service)(&["--user", "daemon-reload"]);
    if !failed.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not migrate every session unit onto %s: %s",
            &[&SESSION_TARGET, &failed.join(", ")],
        ))
        .with_fix(redku_i18n::tf(
            "redku-host svc --user enable %s",
            &[&failed.join(" ")],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "re-enabled session units under %s: %s",
        &[&SESSION_TARGET, &migrated.join(", ")],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::Cell;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn wants_dir(home: &std::path::Path) -> PathBuf {
        home.join(".config/systemd/user")
            .join(format!("{RETIRED_SESSION_TARGET}.wants"))
    }

    #[test]
    fn session_target_migrates_stale_wants() {
        let _lock = env_lock();
        let home = temp_dir("session-target");
        let config = home.join(".config");
        let _guard = EnvGuard::set(&[("XDG_CONFIG_HOME", &config.to_string_lossy())]);
        let wants = wants_dir(&home);
        std::fs::create_dir_all(&wants).unwrap();
        for unit in ["redku-shell.service", "redku-bt-agent.service"] {
            std::fs::write(wants.join(unit), "stale symlink stand-in\n").unwrap();
        }
        let enabled = Rc::new(RefCell::new(Vec::<String>::new()));
        let recorded = enabled.clone();
        let reloaded = Rc::new(Cell::new(false));
        let reloaded_flag = reloaded.clone();
        let hooks = super::super::Hooks {
            init_system: Rc::new(|| Ok("systemd".to_string())),
            service: Rc::new(move |args: &[&str]| {
                match args[1] {
                    "enable" => recorded.borrow_mut().push(args[2].to_string()),
                    "daemon-reload" => reloaded_flag.set(true),
                    _ => {}
                }
                super::super::EXIT_OK
            }),
            ..super::super::Hooks::default()
        };

        let result = reconcile_session_target(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            wants.exists(),
            "check-only must not touch the stale wants dir"
        );

        let result = reconcile_session_target(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(enabled.borrow().len(), 2, "both units must be re-enabled");
        assert!(reloaded.get(), "repair must daemon-reload");
        assert!(
            !wants.exists(),
            "the retired wants dir must be gone after migration"
        );

        let result = reconcile_session_target(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn session_target_uses_runit_roster() {
        let _lock = env_lock();
        let home = temp_dir("session-target-runit");
        let config = home.join(".config");
        let _guard = EnvGuard::set(&[("XDG_CONFIG_HOME", &config.to_string_lossy())]);
        let wants = wants_dir(&home);
        std::fs::create_dir_all(&wants).unwrap();
        std::fs::write(wants.join("redku-shell.service"), "").unwrap();
        let hooks = super::super::Hooks {
            init_system: Rc::new(|| Ok("runit".to_string())),
            ..super::super::Hooks::default()
        };
        let result = reconcile_session_target(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("runit session roster"), "{result:?}");
        assert!(
            wants.exists(),
            "runit check must not alter retired systemd state"
        );
    }
}
