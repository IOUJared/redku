//! User service activation, mirroring
//! `doctor/reconcile_service_manifest.go`: the user and system-wide
//! services must match the activation manifest the host owns.

pub(crate) fn reconcile_service_manifest(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let user_code = (hooks.service_manifest_reconcile)(true);
    let system_code = (hooks.service_manifest_system_check)();
    if user_code == super::EXIT_OK && system_code == super::EXIT_OK {
        return super::ok_res(redku_i18n::t(
            "user and system-wide services match the activation manifest",
        ));
    }
    let fix =
        redku_i18n::t("sudo redku-host svc reconcile --system && redku-host svc reconcile --user")
            .to_string();
    if user_code != super::EXIT_OK && user_code != super::EXIT_FALSE {
        return super::warn_res(redku_i18n::tf(
            "could not inspect the user service activation manifest (exit %d)",
            &[&user_code],
        ))
        .with_fix(fix);
    }
    if system_code != super::EXIT_OK && system_code != super::EXIT_FALSE {
        return super::warn_res(redku_i18n::tf(
            "could not inspect system-wide service activation (exit %d)",
            &[&system_code],
        ))
        .with_fix(fix);
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "user or system-wide service activation needs reconciliation",
        ))
        .with_fix(fix);
    }
    if system_code == super::EXIT_FALSE {
        if let Err(err) = (hooks.service_manifest_system_reconcile)() {
            return super::fail_res(redku_i18n::tf(
                "could not reconcile system-wide service activation: %v",
                &[&err],
            ))
            .with_fix(fix);
        }
    }
    if user_code == super::EXIT_FALSE {
        let code = (hooks.service_manifest_reconcile)(false);
        if code != super::EXIT_OK {
            return super::fail_res(redku_i18n::tf(
                "could not reconcile user service activation (exit %d)",
                &[&code],
            ))
            .with_fix(fix);
        }
    }
    super::fixed_res(redku_i18n::t(
        "reconciled user and system-wide services from the activation manifest",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    fn manifest_hooks(user: Rc<dyn Fn(bool) -> i32>) -> super::super::Hooks {
        super::super::Hooks {
            service_manifest_reconcile: user,
            service_manifest_system_check: Rc::new(|| super::super::EXIT_OK),
            service_manifest_system_reconcile: Rc::new(|| Ok(())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn service_manifest_already_converged() {
        let hooks = manifest_hooks(Rc::new(|check| {
            assert!(check, "converged manifest was changed");
            super::super::EXIT_OK
        }));
        let result = reconcile_service_manifest(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn service_manifest_check_only_reports_drift() {
        let hooks = manifest_hooks(Rc::new(|_| super::super::EXIT_FALSE));
        let result = reconcile_service_manifest(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!result.remedy.is_empty());
    }

    #[test]
    fn service_manifest_repairs_drift() {
        let calls = Rc::new(RefCell::new(Vec::<bool>::new()));
        let recorded = calls.clone();
        let hooks = manifest_hooks(Rc::new(move |check| {
            recorded.borrow_mut().push(check);
            if check {
                super::super::EXIT_FALSE
            } else {
                super::super::EXIT_OK
            }
        }));
        let result = reconcile_service_manifest(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(calls.borrow().clone(), [true, false]);
    }

    #[test]
    fn service_manifest_repairs_system_wide_drift() {
        let called = Rc::new(Cell::new(false));
        let called_flag = called.clone();
        let mut hooks = manifest_hooks(Rc::new(|_| super::super::EXIT_OK));
        hooks.service_manifest_system_check = Rc::new(|| super::super::EXIT_FALSE);
        hooks.service_manifest_system_reconcile = Rc::new(move || {
            called_flag.set(true);
            Ok(())
        });
        let result = reconcile_service_manifest(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(called.get(), "system reconcile called");
    }
}
