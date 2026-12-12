//! The update checkout pointer, mirroring
//! `doctor/reconcile_channel.go`: unstick a box whose update-checkout
//! record broke by converting a symlinked state dir (the retired
//! dev-switch layout) to a real directory. Packaged installs carry
//! no pointer, so there is nothing else to converge.

use std::path::Path;

pub(crate) fn reconcile_repo_pointer(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let state = crate::sys::state_dir();
    let mut actions: Vec<String> = Vec::new();

    let is_symlink = std::fs::symlink_metadata(&state)
        .map(|info| info.file_type().is_symlink())
        .unwrap_or(false);
    if is_symlink {
        if check_only {
            return super::would_res(redku_i18n::tf(
                "the state dir %s is a symlink (retired dev-switch layout); it must be a real directory or the update pointer cannot be recorded",
                &[&state],
            ))
            .with_fix("redku doctor");
        }
        if let Err(err) = desymlink_state_dir(&state) {
            return super::fail_res(redku_i18n::tf(
                "could not convert the state dir symlink %s to a directory: %v",
                &[&state, &err],
            ))
            .with_fix(redku_i18n::tf(
                "remove the symlink and recreate %s as a directory by hand",
                &[&state],
            ));
        }
        actions
            .push(redku_i18n::t("converted the state dir symlink to a real directory").to_string());
    }

    if actions.is_empty() {
        return super::ok_res(redku_i18n::t(
            "update-checkout pointer and state dir are healthy",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "%s; run `redku update` to advance",
        &[&actions.join("; ")],
    ))
}

/// Turns a symlinked state dir into a real one, migrating the
/// (possibly dangling) target's contents so the recorded pointer is
/// not lost.
fn desymlink_state_dir(state: &str) -> Result<(), String> {
    let target = std::fs::canonicalize(state)
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::remove_file(state).map_err(|err| err.to_string())?;
    std::fs::create_dir_all(state).map_err(|err| err.to_string())?;
    if target.is_empty() || target == state {
        return Ok(());
    }
    let Ok(entries) = std::fs::read_dir(&target) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let dst = Path::new(state).join(&name);
        if crate::sys::exists(&dst.to_string_lossy()) {
            continue;
        }
        let src = Path::new(&target).join(&name);
        let _ = crate::sys::run(
            "cp",
            &["-a", &src.to_string_lossy(), &dst.to_string_lossy()],
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn repo_pointer_converts_symlinked_state_dir() {
        let _lock = env_lock();
        let home = temp_dir("repo-pointer");
        let state_home = home.join(".local/state");
        std::fs::create_dir_all(&state_home).unwrap();
        let real = home.join("real-state");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("repo"), "/checkout\n").unwrap();
        std::os::unix::fs::symlink(&real, state_home.join("redku")).unwrap();
        let _guard = EnvGuard::set(&[("XDG_STATE_HOME", &state_home.to_string_lossy())]);
        let hooks = super::super::Hooks::default();

        let result = reconcile_repo_pointer(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        let result = reconcile_repo_pointer(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let state = state_home.join("redku");
        assert!(state.is_dir());
        assert!(!std::fs::symlink_metadata(&state)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(state.join("repo")).unwrap(),
            "/checkout\n"
        );

        // Healthy now.
        let result = reconcile_repo_pointer(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
