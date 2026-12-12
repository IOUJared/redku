//! Boot volumes mounted read-only, mirroring
//! `doctor/reconcile_boot_rw.go`: /boot (and /efi on an alongside
//! install) are FAT volumes that can come up read-only. The
//! repair is mechanical: remount read-write, and if the kernel
//! refuses, unmount, fsck.fat -a, and mount again.

use super::limine::{limine_managed_boot, unmanaged_boot_result};

/// The mounts this reconciler owns, in report order.
const BOOT_RW_MOUNTS: &[&str] = &["/boot", "/efi"];

/// One mount's findmnt answer.
#[derive(Debug, Clone, PartialEq)]
struct BootRWState {
    target: String,
    source: String,
    fstype: String,
    ro: bool,
}

/// Reads the OPTIONS column: the mount flags, comma-joined,
/// where the first is rw or ro.
fn boot_rw_options_ro(opts: &str) -> bool {
    opts.trim().split(',').next() == Some("ro")
}

/// Parses one `findmnt -n -o OPTIONS,SOURCE,FSTYPE <target>`
/// line. Anything but three fields reads as absent.
fn read_boot_rw_state(out: &str, target: &str) -> Option<BootRWState> {
    let fields: Vec<&str> = out.split_whitespace().collect();
    if fields.len() != 3 {
        return None;
    }
    Some(BootRWState {
        target: target.to_string(),
        source: fields[1].to_string(),
        fstype: fields[2].to_string(),
        ro: boot_rw_options_ro(fields[0]),
    })
}

/// The live-box seams repair runs against.
trait BootRWSeams {
    fn findmnt(&self, target: &str) -> Result<String, String>;
    fn remount(&self, target: &str) -> Result<(), String>;
    fn umount(&self, target: &str) -> Result<(), String>;
    fn fsck(&self, source: &str) -> Result<(), String>;
    fn mount(&self, target: &str) -> Result<(), String>;
}

struct LiveBootRWSeams;

impl BootRWSeams for LiveBootRWSeams {
    fn findmnt(&self, target: &str) -> Result<String, String> {
        crate::sys::run_out("findmnt", &["-n", "-o", "OPTIONS,SOURCE,FSTYPE", target])
    }
    fn remount(&self, target: &str) -> Result<(), String> {
        crate::sys::run("sudo", &["mount", "-o", "remount,rw", target])
    }
    fn umount(&self, target: &str) -> Result<(), String> {
        crate::sys::run("sudo", &["umount", target])
    }
    fn fsck(&self, source: &str) -> Result<(), String> {
        crate::sys::run("sudo", &["fsck.fat", "-a", source])
    }
    fn mount(&self, target: &str) -> Result<(), String> {
        crate::sys::run("sudo", &["mount", target])
    }
}

/// Brings one read-only FAT mount back read-write.
fn repair_boot_rw(seams: &dyn BootRWSeams, st: &BootRWState) -> (bool, String) {
    if seams.remount(&st.target).is_ok() {
        if let Ok(out) = seams.findmnt(&st.target) {
            if let Some(now) = read_boot_rw_state(&out, &st.target) {
                if !now.ro {
                    return (
                        true,
                        redku_i18n::tf("remounted %s read-write", &[&st.target]),
                    );
                }
            }
        }
    }
    if st.fstype != "vfat" {
        return (
            false,
            redku_i18n::tf(
                "%s is read-only and not a FAT volume; check it by hand",
                &[&st.target],
            ),
        );
    }
    if seams.umount(&st.target).is_err() {
        return (
            false,
            redku_i18n::tf(
                "%s is read-only and busy, so it could not be unmounted for a repair; close what holds it (or reboot) and run `sudo fsck.fat -a %s`, then `sudo mount %s`",
                &[&st.target, &st.source, &st.target],
            ),
        );
    }
    let _ = seams.fsck(&st.source);
    if seams.mount(&st.target).is_err() {
        return (
            false,
            redku_i18n::tf(
                "%s was unmounted for a repair and would not mount again; run `sudo fsck.fat -a %s` and `sudo mount %s`",
                &[&st.target, &st.source, &st.target],
            ),
        );
    }
    let out = match seams.findmnt(&st.target) {
        Ok(out) => out,
        Err(_) => {
            return (
                false,
                redku_i18n::tf(
                    "%s mounted but its state could not be re-read",
                    &[&st.target],
                ),
            )
        }
    };
    match read_boot_rw_state(&out, &st.target) {
        Some(now) if !now.ro => (
            true,
            redku_i18n::tf("repaired and remounted %s read-write", &[&st.target]),
        ),
        _ => (
            false,
            redku_i18n::tf(
                "%s came back read-only after fsck.fat: the volume has errors the repair could not clear, back it up and recreate it",
                &[&st.target],
            ),
        ),
    }
}

pub(crate) fn reconcile_boot_rw(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let seams = LiveBootRWSeams;
    reconcile_boot_rw_with(check_only, &seams)
}

fn reconcile_boot_rw_with(check_only: bool, seams: &dyn BootRWSeams) -> super::RecResult {
    let mut ro: Vec<BootRWState> = Vec::new();
    for target in BOOT_RW_MOUNTS {
        let Ok(out) = seams.findmnt(target) else {
            continue; // not a mount point on this box
        };
        if let Some(st) = read_boot_rw_state(&out, target) {
            if st.ro {
                ro.push(st);
            }
        }
    }
    if ro.is_empty() {
        return super::ok_res(redku_i18n::t("boot volumes are mounted read-write"));
    }
    if check_only {
        let targets: Vec<&str> = ro.iter().map(|st| st.target.as_str()).collect();
        return super::would_res(redku_i18n::tf(
            "%s mounted read-only; a repair would remount it read-write",
            &[&targets.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "run `redku doctor` to repair the boot volume",
        ));
    }
    let (mut fixed, mut stuck) = (Vec::new(), Vec::new());
    for st in &ro {
        let (ok, detail) = repair_boot_rw(seams, st);
        if ok {
            fixed.push(detail);
        } else {
            stuck.push(detail);
        }
    }
    match (!stuck.is_empty(), !fixed.is_empty()) {
        (true, true) => super::warn_res(stuck.join("; ")).with_fix(redku_i18n::tf(
            "the repaired volume(s): %s",
            &[&fixed.join("; ")],
        )),
        (true, false) => super::warn_res(stuck.join("; ")).with_fix(redku_i18n::t(
            "repair the volume from a live session if it stays read-only",
        )),
        _ => super::fixed_res(fixed.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeSeams {
        // findmnt answers in order.
        answers: RefCell<Vec<Result<String, String>>>,
        remount_ok: bool,
        umount_ok: bool,
        mount_ok: bool,
        calls: RefCell<Vec<String>>,
    }

    impl BootRWSeams for FakeSeams {
        fn findmnt(&self, target: &str) -> Result<String, String> {
            self.calls.borrow_mut().push(format!("findmnt {target}"));
            let mut answers = self.answers.borrow_mut();
            if answers.is_empty() {
                Ok("rw /dev/sda1 vfat".to_string())
            } else {
                answers.remove(0)
            }
        }
        fn remount(&self, target: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("remount {target}"));
            if self.remount_ok {
                Ok(())
            } else {
                Err("no".into())
            }
        }
        fn umount(&self, target: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("umount {target}"));
            if self.umount_ok {
                Ok(())
            } else {
                Err("busy".into())
            }
        }
        fn fsck(&self, source: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("fsck {source}"));
            Ok(())
        }
        fn mount(&self, target: &str) -> Result<(), String> {
            self.calls.borrow_mut().push(format!("mount {target}"));
            if self.mount_ok {
                Ok(())
            } else {
                Err("no".into())
            }
        }
    }

    fn state() -> BootRWState {
        BootRWState {
            target: "/boot".into(),
            source: "/dev/sda1".into(),
            fstype: "vfat".into(),
            ro: true,
        }
    }

    #[test]
    fn read_state_and_options() {
        assert!(boot_rw_options_ro("ro,relatime"));
        assert!(!boot_rw_options_ro("rw,relatime"));
        assert!(!boot_rw_options_ro(""));
        let st = read_boot_rw_state("ro,relatime /dev/sda1 vfat\n", "/boot").unwrap();
        assert!(st.ro && st.source == "/dev/sda1" && st.fstype == "vfat");
        assert!(read_boot_rw_state("rw only-two", "/boot").is_none());
        assert!(read_boot_rw_state("", "/boot").is_none());
    }

    #[test]
    fn repair_remount_suffices() {
        let seams = FakeSeams {
            answers: RefCell::new(vec![Ok("rw /dev/sda1 vfat".into())]),
            remount_ok: true,
            umount_ok: false,
            mount_ok: false,
            calls: RefCell::new(Vec::new()),
        };
        let (ok, detail) = repair_boot_rw(&seams, &state());
        assert!(ok, "{detail}");
        assert!(detail.contains("remounted /boot"), "{detail}");
        assert!(!seams.calls.borrow().iter().any(|c| c.starts_with("umount")));
    }

    #[test]
    fn repair_fsck_path() {
        let seams = FakeSeams {
            answers: RefCell::new(vec![
                Ok("rw /dev/sda1 vfat".into()), // after mount
            ]),
            remount_ok: false,
            umount_ok: true,
            mount_ok: true,
            calls: RefCell::new(Vec::new()),
        };
        let (ok, detail) = repair_boot_rw(&seams, &state());
        assert!(ok, "{detail}");
        assert!(detail.contains("repaired and remounted"), "{detail}");
        assert!(seams.calls.borrow().iter().any(|c| c == "fsck /dev/sda1"));
    }

    #[test]
    fn repair_busy_mount_is_left_alone() {
        let seams = FakeSeams {
            answers: RefCell::new(Vec::new()),
            remount_ok: false,
            umount_ok: false,
            mount_ok: true,
            calls: RefCell::new(Vec::new()),
        };
        let (ok, detail) = repair_boot_rw(&seams, &state());
        assert!(!ok);
        assert!(detail.contains("busy"), "{detail}");
        assert!(!seams.calls.borrow().iter().any(|c| c.starts_with("fsck")));
    }

    #[test]
    fn reconcile_reports_readonly_and_rw() {
        // /boot ro, /efi not a mount point.
        let seams = FakeSeams {
            answers: RefCell::new(vec![
                Ok("ro /dev/sda1 vfat".into()),
                Err("not mounted".into()),
            ]),
            remount_ok: true,
            umount_ok: true,
            mount_ok: true,
            calls: RefCell::new(Vec::new()),
        };
        let result = reconcile_boot_rw_with(true, &seams);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(result.detail.contains("/boot"), "{result:?}");

        // All rw: ok.
        let seams = FakeSeams {
            answers: RefCell::new(vec![
                Ok("rw /dev/sda1 vfat".into()),
                Err("not mounted".into()),
            ]),
            remount_ok: true,
            umount_ok: true,
            mount_ok: true,
            calls: RefCell::new(Vec::new()),
        };
        let result = reconcile_boot_rw_with(true, &seams);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
