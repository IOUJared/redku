//! The provisioned-packages ledger, mirroring `doctor/provision.go`:
//! packages Redku installed itself (the shipped apps, the ASUS daemon).
//! A recorded name that is now missing means the user removed it, so
//! nothing puts it back; deleting the name from the file re-arms
//! provisioning.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn provisioned_file() -> PathBuf {
    PathBuf::from(crate::sys::state_dir()).join("provisioned")
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn provisioned() -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(body) = std::fs::read_to_string(provisioned_file()) else {
        return out;
    };
    for line in body.lines() {
        let line = line.trim();
        if !line.is_empty() {
            out.insert(line.to_string());
        }
    }
    out
}

#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn record_provisioned(pkg: &str) {
    if provisioned().contains(pkg) {
        return;
    }
    let path = provisioned_file();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .open(&path)
    else {
        return;
    };
    let _ = writeln!(file, "{pkg}");
}

/// Reports whether `pkg` was provisioned by the doctor before and is gone
/// now, which only a deliberate removal explains.
#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn removed_by_user(hooks: &super::Hooks, pkg: &str) -> bool {
    provisioned().contains(pkg) && !(hooks.package_installed)(pkg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn ledger_records_once_and_reports_removal() {
        let _lock = env_lock();
        let home = temp_dir("provisioned-home");
        let _guard = EnvGuard::set(&[("XDG_STATE_HOME", &home.to_string_lossy())]);

        assert!(!provisioned().contains("somepkg"));
        record_provisioned("somepkg");
        record_provisioned("somepkg");
        let body = std::fs::read_to_string(provisioned_file()).unwrap();
        assert_eq!(body, "somepkg\n");

        let installed = super::super::Hooks {
            package_installed: Rc::new(|_| true),
            ..super::super::Hooks::default()
        };
        assert!(!removed_by_user(&installed, "somepkg"));
        let missing = super::super::Hooks {
            package_installed: Rc::new(|_| false),
            ..super::super::Hooks::default()
        };
        assert!(removed_by_user(&missing, "somepkg"));
        assert!(!removed_by_user(&missing, "never-recorded"));
    }
}
