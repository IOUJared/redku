//! The stale update run-state, mirroring `reconcileStaleUpdateRun` in
//! `doctor/doctor.go`: clear the run-state file a crashed
//! `redku update` left in "running" (or an unanswered "prompt" or
//! password request): the Hub keeps rendering that phantom run for
//! the rest of the session. The file names the pid that owns it; a
//! live `redku update` under that pid is left alone. A document with
//! no pid has no owner at all.

use serde::Deserialize;

#[derive(Debug, Deserialize, Default)]
struct RunStateHead {
    #[serde(default)]
    phase: String,
    #[serde(default)]
    pid: i32,
}

pub(crate) fn reconcile_stale_update_run(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let dir = if dir.is_empty() {
        "/tmp".to_string()
    } else {
        dir
    };
    let path = format!("{dir}/redku-update.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return super::ok_res(redku_i18n::t("no update run-state"));
    };
    let state: Result<RunStateHead, _> = serde_json::from_str(&body);
    let state = match state {
        Ok(state) => state,
        Err(_) => return super::ok_res(redku_i18n::t("update run-state is settled")),
    };
    if !matches!(state.phase.as_str(), "running" | "prompt" | "auth") {
        return super::ok_res(redku_i18n::t("update run-state is settled"));
    }
    if (hooks.run_owner_live)(state.pid) {
        return super::ok_res(redku_i18n::t("an update is running; run-state is live"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "update island stuck on a crashed run (phase %s)",
            &[&state.phase],
        ))
        .with_fix(redku_i18n::tf("rm %s", &[&path]));
    }
    // Idle it in place first (the Hub watches this file); fall back to
    // removing it.
    let idle = format!("{path}.tmp");
    if std::fs::write(&idle, "{\"phase\":\"idle\"}").is_ok()
        && std::fs::rename(&idle, &path).is_ok()
    {
        return super::fixed_res(redku_i18n::t("cleared a crashed update's run-state"));
    }
    let _ = std::fs::remove_file(&idle);
    if let Err(err) = std::fs::remove_file(&path) {
        return super::fail_res(redku_i18n::tf(
            "could not clear the stale run-state: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::tf("rm %s", &[&path]));
    }
    super::fixed_res(redku_i18n::t("cleared a crashed update's run-state"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn stale_update_run_cases() {
        let _lock = env_lock();
        let dir = temp_dir("stale-run");
        let path = dir.join("redku-update.json");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &dir.to_string_lossy())]);
        let hooks = super::super::Hooks {
            run_owner_live: Rc::new(|_| false),
            ..super::super::Hooks::default()
        };

        // No run-state at all: nothing to do.
        let res = reconcile_stale_update_run(true, &hooks);
        assert_eq!(res.status, super::super::RecStatus::Ok, "{res:?}");

        // A settled phase is left alone.
        std::fs::write(&path, "{\"phase\":\"idle\"}").unwrap();
        let res = reconcile_stale_update_run(true, &hooks);
        assert_eq!(res.status, super::super::RecStatus::Ok, "{res:?}");

        // A crashed run is flagged, then idled in place by the fix pass.
        std::fs::write(&path, "{\"phase\":\"running\",\"label\":\"x\"}").unwrap();
        let res = reconcile_stale_update_run(true, &hooks);
        assert_eq!(res.status, super::super::RecStatus::WouldFix, "{res:?}");
        let res = reconcile_stale_update_run(false, &hooks);
        assert_eq!(res.status, super::super::RecStatus::Fixed, "{res:?}");
        let body = std::fs::read_to_string(&path).unwrap();
        let state: RunStateHead = serde_json::from_str(&body).unwrap();
        assert_eq!(state.phase, "idle", "run-state after fix = {body}");

        // A live owner leaves it alone.
        std::fs::write(&path, "{\"phase\":\"prompt\",\"pid\":4242}").unwrap();
        let live_hooks = super::super::Hooks {
            run_owner_live: Rc::new(|pid| pid == 4242),
            ..super::super::Hooks::default()
        };
        let res = reconcile_stale_update_run(false, &live_hooks);
        assert_eq!(res.status, super::super::RecStatus::Ok, "{res:?}");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"prompt\""));
    }
}
