//! The stale pacman database lock, mirroring `reconcilePacmanLock`
//! in `doctor/doctor.go`.

const LOCK: &str = "/var/lib/pacman/db.lck";

pub(crate) fn reconcile_pacman_lock(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (note, applicable) = super::pacman_host("the pacman database lock check", hooks);
    if !applicable {
        return note.expect("pacmanHost returns a note when not applicable");
    }
    if !crate::sys::exists(LOCK) {
        return super::ok_res(redku_i18n::t("no stale pacman lock"));
    }
    if super::process_running("pacman") {
        return super::ok_res(redku_i18n::t("pacman is running; lock is in use"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "stale pacman lock present (no pacman running)",
        ))
        .with_fix(redku_i18n::tf("sudo rm %s", &[&LOCK]));
    }
    if let Err(err) = crate::sys::run("sudo", &["rm", "-f", LOCK]) {
        return super::fail_res(redku_i18n::tf("could not remove stale lock: %v", &[&err]))
            .with_fix(redku_i18n::tf("sudo rm %s", &[&LOCK]));
    }
    super::fixed_res(redku_i18n::t("removed stale pacman lock"))
}
