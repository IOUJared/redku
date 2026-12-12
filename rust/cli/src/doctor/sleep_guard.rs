//! The leaked update sleep guard, mirroring
//! `doctor/reconcile_sleep_guard.go`: the update cutover takes a
//! durable sleep inhibitor (redku-power-cutover-guard.service) and
//! holds redku-power-cutover.lock for the whole run. Builds before
//! the guard-release fix could exit on a mid-cutover failure with the
//! inhibitor still live, and logind then denied every later suspend
//! until logout or a reboot. The lock is the ownership proof: a guard
//! that is active while the lock is free belongs to a process that is
//! already gone. The one honest gap is the deferred generation
//! cutover, whose waiter owns the guard and is left alone.

use std::os::unix::io::AsRawFd as _;

const UPDATE_SLEEP_GUARD_UNIT: &str = "redku-power-cutover-guard.service";
const CUTOVER_WAITER_UNIT: &str = "redku-qylock-cutover-wait.service";

/// Whether this user's power-cutover lock can be taken right now.
pub(crate) fn cutover_lock_free() -> bool {
    use std::os::unix::fs::OpenOptionsExt as _;
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let dir = if dir.is_empty() {
        std::env::temp_dir()
    } else {
        std::path::PathBuf::from(dir)
    };
    let path = dir.join("redku-power-cutover.lock");
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)
    else {
        return false;
    };
    // SAFETY: fd is a live file this call owns; flock has no other preconditions.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// The host seam maps these names to systemd user units or the
/// services supervised under ~/.config/service. Mirrors
/// `userUnitActive` over `sleepGuardService`.
pub(crate) fn user_unit_active(hooks: &super::Hooks, unit: &str) -> bool {
    (hooks.user_unit_active)(unit)
}

/// Stops the orphaned guard through the host service seam.
pub(crate) fn stop_leaked_sleep_guard(hooks: &super::Hooks) -> Result<(), String> {
    (hooks.stop_leaked_sleep_guard)()
}

pub(crate) fn reconcile_leaked_sleep_guard(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !user_unit_active(hooks, UPDATE_SLEEP_GUARD_UNIT) {
        return super::ok_res(redku_i18n::t("no update sleep guard is holding suspend"));
    }
    if !(hooks.cutover_lock_free)() {
        return super::ok_res(redku_i18n::t(
            "an update cutover is running; its sleep guard is live",
        ));
    }
    if user_unit_active(hooks, CUTOVER_WAITER_UNIT) {
        return super::ok_res(redku_i18n::t(
            "a deferred generation cutover owns the sleep guard",
        ));
    }
    let fix = format!("redku-host svc --user stop {UPDATE_SLEEP_GUARD_UNIT}");
    if check_only {
        return super::would_res(redku_i18n::t(
            "a crashed update left its sleep guard active; suspend is denied",
        ))
        .with_fix(fix);
    }
    if let Err(err) = stop_leaked_sleep_guard(hooks) {
        return super::fail_res(redku_i18n::tf(
            "could not release the leaked sleep guard: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::t(
        "released a leaked update sleep guard; suspend works again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::rc::Rc;

    fn guard_hooks(
        active: &[&str],
        lock_free: bool,
        stop_fails: bool,
        stops: Rc<Cell<i32>>,
    ) -> super::super::Hooks {
        let active: HashSet<String> = active.iter().map(|s| s.to_string()).collect();
        super::super::Hooks {
            user_unit_active: Rc::new(move |unit: &str| active.contains(unit)),
            cutover_lock_free: Rc::new(move || lock_free),
            stop_leaked_sleep_guard: Rc::new(move || {
                stops.set(stops.get() + 1);
                if stop_fails {
                    Err("boom".to_string())
                } else {
                    Ok(())
                }
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn leaked_sleep_guard_reclaim() {
        let stops = Rc::new(Cell::new(0));

        let hooks = guard_hooks(&[], false, false, stops.clone());
        let result = reconcile_leaked_sleep_guard(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        let hooks = guard_hooks(&[UPDATE_SLEEP_GUARD_UNIT], false, false, stops.clone());
        let result = reconcile_leaked_sleep_guard(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            stops.get(),
            0,
            "a live cutover's guard must never be stopped"
        );

        let hooks = guard_hooks(
            &[UPDATE_SLEEP_GUARD_UNIT, CUTOVER_WAITER_UNIT],
            true,
            false,
            stops.clone(),
        );
        let result = reconcile_leaked_sleep_guard(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            stops.get(),
            0,
            "a deferred cutover's guard must never be stopped"
        );

        let hooks = guard_hooks(&[UPDATE_SLEEP_GUARD_UNIT], true, false, stops.clone());
        let result = reconcile_leaked_sleep_guard(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(stops.get(), 0, "check-only must not stop the guard");
        let result = reconcile_leaked_sleep_guard(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(stops.get(), 1, "leak repair: stops, want exactly 1");

        let hooks = guard_hooks(&[UPDATE_SLEEP_GUARD_UNIT], true, true, stops.clone());
        let result = reconcile_leaked_sleep_guard(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
    }
}
