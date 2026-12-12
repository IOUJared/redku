//! Remove the retired Ryogami wallpaper daemon, mirroring
//! `doctor/reconcile_ryogami_removed.go`: its user unit under
//! ~/.config/systemd/user makes systemd try to start the missing
//! binary at every login. Only a unit whose ExecStart really is the
//! ryogami daemon is removed, so a hand-written unit that merely
//! shares the name is left alone. Never touches
//! ~/.config/redku/ryogami.json.

use std::path::PathBuf;

const RYOGAMI_USER_UNIT: &str = "ryogami.service";

/// The per-user unit file a dev deploy or an older package line laid
/// down. The packaged copy lives in /usr/lib/systemd/user and is the
/// package manager's to remove.
fn ryogami_unit_path() -> PathBuf {
    PathBuf::from(crate::sys::config_home())
        .join("systemd/user")
        .join(RYOGAMI_USER_UNIT)
}

/// Whether a unit file's ExecStart lines run the named program,
/// matching on the executable's base name so /usr/bin/ryogami,
/// %h/.local/bin/ryogami and a bare `ryogami` all count. Empty
/// ExecStart= resets and the `-`/`@`/`!`/`:`/`+` prefixes systemd
/// allows are handled; a unit with no ExecStart at all does not
/// match.
pub(crate) fn unit_exec_start_runs(raw: &[u8], program: &str) -> bool {
    let text = String::from_utf8_lossy(raw);
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("ExecStart=") else {
            continue;
        };
        let Some(command) = rest.split_whitespace().next() else {
            continue;
        };
        let command = command.trim_start_matches(['-', '@', '!', ':', '+']);
        if !command.is_empty()
            && std::path::Path::new(command)
                .file_name()
                .map(|name| name == program)
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub(crate) fn reconcile_ryogami_removed(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let unit = ryogami_unit_path();
    if !crate::sys::exists(&unit.to_string_lossy()) {
        return super::ok_res(redku_i18n::t(
            "the retired ryogami wallpaper daemon has no user unit",
        ));
    }
    let raw = match std::fs::read(&unit) {
        Ok(raw) => raw,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read %s (%v); leaving the unit in place",
                &[&unit.to_string_lossy(), &err],
            ))
            .with_fix(redku_i18n::tf(
                "remove %s by hand if it is the retired wallpaper daemon",
                &[&unit.to_string_lossy()],
            ));
        }
    };
    if !unit_exec_start_runs(&raw, "ryogami") {
        return super::ok_res(redku_i18n::tf(
            "%s does not run the retired ryogami daemon; leaving it alone",
            &[&unit.to_string_lossy()],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "the retired ryogami wallpaper daemon still has a user unit; systemd fails it at every login",
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor disables it and removes %s",
            &[&unit.to_string_lossy()],
        ));
    }
    // Best effort: the unit may already be disabled, stopped, or
    // unknown to a systemd that never saw it.
    let _ = (hooks.service)(&["--user", "disable", "--now", RYOGAMI_USER_UNIT]);
    if let Err(err) = std::fs::remove_file(&unit) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return super::fail_res(redku_i18n::tf(
                "could not remove %s: %v",
                &[&unit.to_string_lossy(), &err],
            ));
        }
    }
    let drop_in = PathBuf::from(format!("{}.d", unit.to_string_lossy()));
    if let Err(err) = remove_all(&drop_in) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return super::fail_res(redku_i18n::tf(
                "could not remove %s: %v",
                &[&drop_in.to_string_lossy(), &err],
            ));
        }
    }
    super::fixed_res(redku_i18n::t(
        "removed the retired ryogami wallpaper daemon's user unit; ryogami.json left in place",
    ))
}

fn remove_all(path: &std::path::Path) -> std::io::Result<()> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn unit_exec_start_runs_cases() {
        assert!(unit_exec_start_runs(
            b"[Service]\nExecStart=/usr/bin/ryogami\n",
            "ryogami"
        ));
        assert!(unit_exec_start_runs(
            b"ExecStart=%h/.local/bin/ryogami\n",
            "ryogami"
        ));
        assert!(unit_exec_start_runs(
            b"ExecStart=-ryogami daemon\n",
            "ryogami"
        ));
        assert!(unit_exec_start_runs(
            b"ExecStart=@/usr/bin/ryogami\n",
            "ryogami"
        ));
        assert!(!unit_exec_start_runs(
            b"ExecStart=/usr/bin/other\n",
            "ryogami"
        ));
        assert!(!unit_exec_start_runs(
            b"#ExecStart=/usr/bin/ryogami\n",
            "ryogami"
        ));
        assert!(!unit_exec_start_runs(b"[Service]\n", "ryogami"));
    }

    #[test]
    fn ryogami_removed_removes_real_daemon_unit_only() {
        let _lock = env_lock();
        let home = temp_dir("ryogami-home");
        let config = home.join(".config");
        let _guard = EnvGuard::set(&[("XDG_CONFIG_HOME", &config.to_string_lossy())]);
        let unit_dir = config.join("systemd/user");
        std::fs::create_dir_all(&unit_dir).unwrap();
        let unit = unit_dir.join("ryogami.service");
        let hooks = super::super::Hooks {
            service: Rc::new(|_| super::super::EXIT_OK),
            ..super::super::Hooks::default()
        };

        // A hand-written unit sharing the name is left alone.
        std::fs::write(&unit, "[Service]\nExecStart=/usr/bin/my-ryogami-thing\n").unwrap();
        let result = reconcile_ryogami_removed(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(unit.exists());

        // The real daemon unit goes, with its drop-in dir; ryogami.json stays.
        std::fs::write(&unit, "[Service]\nExecStart=/usr/bin/ryogami\n").unwrap();
        let drop_in = unit_dir.join("ryogami.service.d");
        std::fs::create_dir_all(&drop_in).unwrap();
        std::fs::write(drop_in.join("10-x.conf"), "").unwrap();
        let json_keep = config.join("redku/ryogami.json");
        std::fs::create_dir_all(json_keep.parent().unwrap()).unwrap();
        std::fs::write(&json_keep, "{}").unwrap();

        let result = reconcile_ryogami_removed(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_ryogami_removed(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(!unit.exists());
        assert!(!drop_in.exists());
        assert!(json_keep.exists(), "ryogami.json must be left in place");
    }
}
