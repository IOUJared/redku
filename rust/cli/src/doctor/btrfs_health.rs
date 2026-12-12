//! Btrfs device health, mirroring `reconcileBtrfsHealth` in
//! `doctor/doctor.go`: a read-only root mount or non-zero device
//! error counters are surfaced with the scrub remedy.

pub(crate) fn reconcile_btrfs_health(_check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    if !crate::sys::is_btrfs("/") {
        return super::ok_res(redku_i18n::t("root is not btrfs"));
    }
    let opts = crate::sys::run_out("findmnt", &["-n", "-o", "OPTIONS", "/"]).unwrap_or_default();
    if opts.trim().split(',').next() == Some("ro") {
        return super::warn_res(redku_i18n::t(
            "root filesystem is mounted read-only (btrfs may be protecting itself)",
        ))
        .with_fix(redku_i18n::t(
            "check `btrfs filesystem usage /`; may need `btrfs balance` or more free space",
        ));
    }
    let stats = crate::sys::run_out("sudo", &["-n", "btrfs", "device", "stats", "/"]);
    let Ok(stats) = stats else {
        return super::ok_res(redku_i18n::t(
            "btrfs ok (device error counters need root for full detail)",
        ));
    };
    if stats.trim().is_empty() {
        return super::ok_res(redku_i18n::t(
            "btrfs ok (device error counters need root for full detail)",
        ));
    }
    for line in super::non_empty_lines(&stats) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() == 2 && fields[1] != "0" {
            return super::warn_res(redku_i18n::tf(
                "btrfs reports device errors: %s",
                &[&line.trim()],
            ))
            .with_fix(redku_i18n::t(
                "back up, then `sudo btrfs scrub start /`; a non-zero counter can mean a failing disk",
            ));
        }
    }
    super::ok_res(redku_i18n::t("btrfs device error counters clean"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btrfs_health_not_btrfs_is_ok() {
        // The dev box root may or may not be btrfs; the reconciler
        // must never panic either way.
        let hooks = super::super::Hooks::default();
        let result = reconcile_btrfs_health(false, &hooks);
        assert!(
            matches!(
                result.status,
                super::super::RecStatus::Ok | super::super::RecStatus::Warn
            ),
            "{result:?}"
        );
    }
}
