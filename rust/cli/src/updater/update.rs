//! Foundations of the update orchestration that `update.go`'s command
//! entry points share: the single-run flock, the packaged-binary lookup,
//! and the ordered step list. The big `Update` flow lands in this module
//! with its own slice.

use std::fs::File;
use std::path::PathBuf;

use crate::sys;
use crate::updater::runstate::RunStep;

/// Takes an exclusive, non-blocking flock so only one `redku update` runs
/// at a time. `Ok(Some(file))` when acquired — the caller keeps the file
/// open for the run's lifetime and closing it releases the lock.
/// `Ok(None)` when the lock file cannot even be created (proceed
/// best-effort). `Err` when another update already holds it. Mirrors
/// Go's `acquireUpdateLock`; the fd is close-on-exec, so a later run
/// re-acquires it cleanly.
pub(crate) fn acquire_update_lock() -> Result<Option<File>, String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::AsRawFd as _;
    let path = PathBuf::from(sys::xdg("XDG_RUNTIME_DIR", ".cache")).join("redku-update.lock");
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o644)
        .open(&path)
    {
        Ok(file) => file,
        Err(_) => return Ok(None), // cannot create a lock file -> never block the update
    };
    // SAFETY: fd is a live file descriptor owned by `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(redku_i18n::t(
            "another redku update is already running; wait for it to finish",
        )
        .to_string());
    }
    Ok(Some(file))
}

/// The packaged binary for `name`: `/usr/bin/<name>` when the package
/// shipped it, else the bare name (a pure checkout falls back to PATH,
/// where the just-deployed build is the right one). Mirrors Go's
/// `pkgBin`.
pub(crate) fn pkg_bin(name: &str) -> String {
    let packaged = format!("/usr/bin/{name}");
    if sys::exists(&packaged) {
        packaged
    } else {
        name.to_string()
    }
}

/// The ordered stages `redku update` publishes (Go's `updateSteps`).
#[allow(dead_code)] // the update slice's step list
pub(crate) fn update_steps() -> Vec<RunStep> {
    [
        ("snapshot", "Taking a snapshot"),
        ("system", "Updating the system packages"),
        ("aur", "Updating AUR packages"),
        ("flatpak", "Updating Flatpak apps"),
        ("apply", "Applying the new configuration"),
        ("reload", "Reloading the desktop"),
        ("doctor", "Healing the system"),
        ("finalize", "Finishing up"),
    ]
    .iter()
    .map(|(key, label)| RunStep {
        key: key.to_string(),
        label: redku_i18n::t(label).to_string(),
        ..RunStep::default()
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn update_lock_excludes_a_second_holder() {
        let _lock = env_lock();
        let runtime = temp_dir("update-lock");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        let first = acquire_update_lock()
            .expect("acquire")
            .expect("lock file created");
        let second = acquire_update_lock();
        assert!(
            second.is_err(),
            "second acquire while held should report busy, got {second:?}"
        );
        drop(first);
        let third = acquire_update_lock().expect("reacquire after release");
        assert!(third.is_some());
    }

    #[test]
    fn pkg_bin_prefers_packaged_path() {
        // ls is packaged at /usr/bin/ls on any Arch install.
        assert_eq!(pkg_bin("ls"), "/usr/bin/ls");
        assert_eq!(
            pkg_bin("redku-no-such-binary-xyz"),
            "redku-no-such-binary-xyz"
        );
    }
}
