//! Account seed, mirroring `doctor/reconcile_account_seed.go`: an
//! account the installer never set up (a second user, one added in
//! the Hub) gets what the first account got; the default rice only
//! if its shell never ran.

use crate::updater::account_seed::AccountSeedPlan;

fn account_seed_detail(plan: &AccountSeedPlan) -> String {
    if !plan.copies.is_empty() && plan.queue_rice {
        return redku_i18n::tf(
            "%d Redku file(s) missing from this account (brand art, decor art, npm prefix), and the default rice was never applied",
            &[&plan.copies.len()],
        );
    }
    if plan.queue_rice {
        return redku_i18n::t("this new account never had the default rice applied").to_string();
    }
    redku_i18n::tf(
        "%d Redku file(s) missing from this account (brand art, decor art, npm prefix)",
        &[&plan.copies.len()],
    )
}

pub(crate) fn reconcile_account_seed(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let plan = (hooks.account_seed_plan)();
    if plan.empty() {
        return super::ok_res(redku_i18n::t(
            "this account has its brand art, decor art and npm prefix",
        ));
    }
    if check_only {
        return super::would_res(account_seed_detail(&plan)).with_fix("redku doctor");
    }
    if let Err(err) = (hooks.apply_account_seed)(&plan) {
        return super::fail_res(redku_i18n::tf(
            "could not set up this account's Redku files: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    if plan.queue_rice {
        return super::fixed_res(redku_i18n::tf(
            "seeded %d Redku file(s) into this account; the default rice is applied when the desktop starts",
            &[&plan.copies.len()],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "seeded %d Redku file(s) into this account",
        &[&plan.copies.len()],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::account_seed::AccountSeedCopy;
    use std::cell::Cell;
    use std::rc::Rc;

    fn seed_hooks(copies: usize, queue_rice: bool) -> super::super::Hooks {
        super::super::Hooks {
            account_seed_plan: Rc::new(move || AccountSeedPlan {
                copies: (0..copies)
                    .map(|_| AccountSeedCopy {
                        src: "/src".to_string(),
                        dst: "/dst".to_string(),
                    })
                    .collect(),
                queue_rice,
            }),
            apply_account_seed: Rc::new(|_| Ok(())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn account_seed_cases() {
        let hooks = seed_hooks(0, false);
        let result = reconcile_account_seed(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        let hooks = seed_hooks(2, true);
        let result = reconcile_account_seed(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            result.detail.contains("default rice was never applied"),
            "{result:?}"
        );

        let result = reconcile_account_seed(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(result.detail.contains("desktop starts"), "{result:?}");

        let mut failing = seed_hooks(1, false);
        failing.apply_account_seed = Rc::new(|_| Err("boom".to_string()));
        let result = reconcile_account_seed(false, &failing);
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
        let _ = Cell::new(0);
    }
}
