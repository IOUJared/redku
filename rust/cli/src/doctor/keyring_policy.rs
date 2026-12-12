//! The keyring unlock policy reconciler, mirroring
//! `doctor/reconcile_keyring.go`: render the keyring package's
//! drift (fixes applied or pending, warnings that need a
//! privileged command) as one finding.

pub(crate) fn reconcile_keyring(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let d = crate::keyring::reconcile::reconcile(check_only);
    if !d.warnings.is_empty() {
        let mut detail = d.warnings.join("; ");
        if !d.fixes.is_empty() {
            detail.push_str(&redku_i18n::tf(" (converged: %s)", &[&d.fixes.join("; ")]));
        }
        let mut result = super::warn_res(detail);
        if !d.remedy.is_empty() {
            result = result.with_fix(d.remedy);
        }
        return result;
    }
    if !d.fixes.is_empty() {
        let joined = d.fixes.join("; ");
        return if check_only {
            super::would_res(joined)
        } else {
            super::fixed_res(joined)
        };
    }
    super::ok_res(redku_i18n::tf(
        "keyring mode %s is consistent with the system wiring",
        &[&d.mode],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyring_policy_bare_box_records_inferred_mode() {
        let _lock = crate::sys::testenv::env_lock();
        let data = crate::sys::testenv::temp_dir("keyring-policy-data");
        let cfg = crate::sys::testenv::temp_dir("keyring-policy-cfg");
        let conf_root = crate::sys::testenv::temp_dir("keyring-policy-conf");
        std::fs::create_dir_all(data.join("keyrings")).unwrap();
        let pam = crate::sys::testenv::temp_dir("keyring-policy-pam").join("sddm");
        std::fs::write(&pam, "#%PAM-1.0\n").unwrap();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_SDDM_CONF_ROOT", &conf_root.to_string_lossy()),
            ("REDKU_PAM_FILE", &pam.to_string_lossy()),
        ]);

        // Check-only: would record the inferred never-ask.
        let result = reconcile_keyring(true, &super::super::Hooks::default());
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(
            result
                .detail
                .contains("record the inferred mode (never-ask)"),
            "{result:?}"
        );

        // Apply: records it; a second pass is consistent.
        let result = reconcile_keyring(false, &super::super::Hooks::default());
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let result = reconcile_keyring(false, &super::super::Hooks::default());
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("never-ask"), "{result:?}");
    }
}
