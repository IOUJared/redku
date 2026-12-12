//! Turnstile session bus, mirroring `doctor/reconcile_turnstile.go`:
//! on systemd the user session bus is systemd's business; on runit
//! the Turnstile setup is checked and repaired through the host
//! session verbs.

pub(crate) fn reconcile_turnstile(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let init = match (hooks.init_system)() {
        Ok(init) => init,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not identify the session service manager: %v",
                &[&err],
            ));
        }
    };
    if init == "systemd" {
        return super::ok_res(redku_i18n::t("systemd owns the user session bus"));
    }
    let (mut code, mut findings) = (hooks.turnstile_check)();
    if code == super::EXIT_OK {
        return super::ok_res(redku_i18n::t(
            "Turnstile and the user D-Bus session are configured",
        ));
    }
    let fix = "redku-host session ensure --user && sudo redku-host session ensure --system && redku-host session fix-wrappers";
    if check_only {
        return super::would_res(redku_i18n::tf(
            "Turnstile session setup needs repair: %s",
            &[&findings],
        ))
        .with_fix(fix);
    }
    if code != super::EXIT_FALSE {
        return super::fail_res(redku_i18n::t("could not inspect Turnstile session setup"))
            .with_fix(fix);
    }
    let code_user = (hooks.turnstile_ensure_user)();
    if code_user != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not repair the user Turnstile services (exit %d)",
            &[&code_user],
        ))
        .with_fix(fix);
    }
    if let Err(err) = (hooks.turnstile_ensure_system)() {
        return super::fail_res(redku_i18n::tf(
            "could not repair the system Turnstile services: %v",
            &[&err],
        ))
        .with_fix(fix);
    }
    let code_wrappers = (hooks.turnstile_fix_wrappers)();
    if code_wrappers != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not remove nested session bus wrappers (exit %d)",
            &[&code_wrappers],
        ))
        .with_fix(fix);
    }
    (code, findings) = (hooks.turnstile_check)();
    if code != super::EXIT_OK {
        if findings.is_empty() {
            findings = redku_i18n::t("the session check still fails").to_string();
        }
        return super::warn_res(redku_i18n::tf(
            "Turnstile repairs landed, but problems remain: %s",
            &[&findings],
        ))
        .with_fix(fix);
    }
    super::fixed_res(redku_i18n::t(
        "configured Turnstile, the user D-Bus service, and direct compositor startup",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    fn turnstile_hooks() -> super::super::Hooks {
        super::super::Hooks {
            init_system: Rc::new(|| Ok("runit".to_string())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn turnstile_is_noop_on_systemd() {
        let mut hooks = turnstile_hooks();
        hooks.init_system = Rc::new(|| Ok("systemd".to_string()));
        hooks.turnstile_check = Rc::new(|| panic!("systemd ran Turnstile check"));
        let result = reconcile_turnstile(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn turnstile_check_only_reports_fix() {
        let mut hooks = turnstile_hooks();
        hooks.turnstile_check = Rc::new(|| {
            (
                super::super::EXIT_FALSE,
                "turnstile-pam: missing -> repair".to_string(),
            )
        });
        hooks.turnstile_ensure_user = Rc::new(|| panic!("check-only repaired user state"));
        let result = reconcile_turnstile(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!result.remedy.is_empty());
    }

    #[test]
    fn turnstile_repairs_and_rechecks() {
        let checks = Rc::new(Cell::new(0));
        let checks_run = checks.clone();
        let order = Rc::new(RefCell::new(Vec::<String>::new()));
        let mut hooks = turnstile_hooks();
        hooks.turnstile_check = Rc::new(move || {
            checks_run.set(checks_run.get() + 1);
            if checks_run.get() == 1 {
                (super::super::EXIT_FALSE, "broken".to_string())
            } else {
                (super::super::EXIT_OK, String::new())
            }
        });
        let order_user = order.clone();
        hooks.turnstile_ensure_user = Rc::new(move || {
            order_user.borrow_mut().push("user".to_string());
            super::super::EXIT_OK
        });
        let order_system = order.clone();
        hooks.turnstile_ensure_system = Rc::new(move || {
            order_system.borrow_mut().push("system".to_string());
            Ok(())
        });
        let order_wrappers = order.clone();
        hooks.turnstile_fix_wrappers = Rc::new(move || {
            order_wrappers.borrow_mut().push("wrappers".to_string());
            super::super::EXIT_OK
        });
        let result = reconcile_turnstile(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(checks.get(), 2);
        assert_eq!(order.borrow().clone(), ["user", "system", "wrappers"]);
    }

    #[test]
    fn turnstile_reports_failed_root_repair() {
        let mut hooks = turnstile_hooks();
        hooks.turnstile_check = Rc::new(|| (super::super::EXIT_FALSE, "broken".to_string()));
        hooks.turnstile_ensure_user = Rc::new(|| super::super::EXIT_OK);
        hooks.turnstile_ensure_system = Rc::new(|| Err("no authorization".to_string()));
        let result = reconcile_turnstile(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
        assert!(!result.remedy.is_empty());
    }
}
