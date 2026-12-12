//! Display resolution recovery, mirroring `reconcileDisplayModes`
//! in `doctor/doctor.go`: a degraded link can leave a monitor below
//! its available resolution. `redku-monitor settle` re-asserts each
//! output's intended mode; `settle --check` is the read-only
//! signal. Live-only.

pub(crate) fn reconcile_display_modes(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !(hooks.wm_detect)().1 {
        return super::ok_res(redku_i18n::t(
            "no live session; displays settle at the next login",
        ));
    }
    if crate::sys::look_path("redku-monitor").is_none() {
        return super::ok_res(redku_i18n::t("redku-monitor not installed"));
    }
    if crate::sys::run_quiet("redku-monitor", &["settle", "--check"]).is_ok() {
        return super::ok_res(redku_i18n::t(
            "every display is at its best available resolution",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "a display is below its available resolution (the link came up degraded)",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor (re-asserts each display's intended mode)",
        ));
    }
    if crate::sys::run_quiet("redku-monitor", &["settle"]).is_err() {
        return super::warn_res(redku_i18n::t(
            "a display is below its available resolution and redku-monitor settle did not recover it",
        ))
        .with_fix(redku_i18n::t(
            "open Redku Settings > Displays and pick the resolution, or replug the cable",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "re-asserted a display that came up below its available resolution",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::os::unix::fs::PermissionsExt as _;
    use std::rc::Rc;

    fn monitor_stub(check_ok: bool, settle_ok: bool) -> (EnvGuard, std::path::PathBuf) {
        let bin = temp_dir("redku-monitor-bin");
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$2\" = \"--check\" ]; then exit {}; fi\n\
             exit {}\n",
            if check_ok { 0 } else { 1 },
            if settle_ok { 0 } else { 1 }
        );
        let path = bin.join("redku-monitor");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var("PATH").unwrap_or_default();
        let guard = EnvGuard::set(&[("PATH", &format!("{}:{old_path}", bin.display()))]);
        (guard, bin)
    }

    #[test]
    fn display_modes_cases() {
        let _lock = env_lock();
        // No live session: quiet.
        let hooks = super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), false)),
            ..super::super::Hooks::default()
        };
        let result = reconcile_display_modes(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("no live session"), "{result:?}");

        // Live + settled: ok.
        let (_guard, _bin) = monitor_stub(true, true);
        let hooks = super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), true)),
            ..super::super::Hooks::default()
        };
        let result = reconcile_display_modes(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("best available"), "{result:?}");
        drop(_guard);

        // Live + degraded: check-only would-fix, apply fixes.
        let (_guard, _bin) = monitor_stub(false, true);
        let result = reconcile_display_modes(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_display_modes(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        drop(_guard);

        // Settle fails: warn.
        let (_guard, _bin) = monitor_stub(false, false);
        let result = reconcile_display_modes(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
    }
}
