//! The NVIDIA driver restart check, mirroring
//! `doctor/reconcile_nvidia_restart.go`: the loaded and installed
//! NVIDIA driver versions are compared through the updater's
//! injectable probes. A machine with no loaded module has no
//! finding at all, rather than an irrelevant healthy row.

pub(crate) fn plan_nvidia_restart(
    status: &crate::updater::update::NvidiaRestartStatus,
) -> super::RecResult {
    if !status.present {
        return super::ok_res(redku_i18n::t("no NVIDIA kernel module is loaded"));
    }
    if status.installed.is_empty() {
        return super::ok_res(redku_i18n::t(
            "the installed NVIDIA driver version could not be compared with the loaded module",
        ));
    }
    if !status.pending {
        return super::ok_res(redku_i18n::tf(
            "the loaded and installed NVIDIA driver versions match (%s)",
            &[&status.loaded],
        ));
    }
    super::warn_res(crate::updater::update::nvidia_restart_notice(status))
        .with_fix(redku_i18n::t("restart the computer"))
}

/// The conditional registry entry: present only when an NVIDIA
/// module is actually loaded.
pub(crate) fn nvidia_restart_check(hooks: &super::Hooks) -> Option<super::Reconciler> {
    let status = (hooks.nvidia_restart_status)();
    if !status.present {
        return None;
    }
    Some(super::Reconciler {
        name: redku_i18n::t("NVIDIA driver restart").to_string(),
        run: std::rc::Rc::new(move |_check_only, _hooks| plan_nvidia_restart(&status)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::update::NvidiaRestartStatus;

    fn status(present: bool, loaded: &str, installed: &str, pending: bool) -> NvidiaRestartStatus {
        NvidiaRestartStatus {
            present,
            loaded: loaded.to_string(),
            installed: installed.to_string(),
            pending,
        }
    }

    #[test]
    fn plan_nvidia_restart_cases() {
        let result = plan_nvidia_restart(&status(false, "", "", false));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("no NVIDIA kernel module"),
            "{result:?}"
        );

        let result = plan_nvidia_restart(&status(true, "580.1", "", false));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("could not be compared"),
            "{result:?}"
        );

        let result = plan_nvidia_restart(&status(true, "580.1", "580.1", false));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("match"), "{result:?}");

        let result = plan_nvidia_restart(&status(true, "580.1", "580.2", true));
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("580.1"), "{result:?}");
        assert!(result.detail.contains("580.2"), "{result:?}");
    }
}
