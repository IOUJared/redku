//! The boot guard: escalates a `--system` update whose next boots never
//! bring the desktop up, mirroring
//! `ryoku/cli/internal/updater/bootguard.go`. The update arms it, the
//! shell daemon records a good boot, and `redku boot-guard` (run as root
//! by redku-boot-guard.service) judges the boot that just ended.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::limine_efi;
use crate::sys;
use crate::updater::bootmenu::{read_text, snapshot_entry_id, snapshot_menu_cfg};
use crate::updater::Hooks;

/// The guard's on-disk state paths (Go's package vars, so a test can point
/// them at a temp dir instead of /var/lib, /boot, and efivarfs).
#[derive(Debug, Clone)]
pub struct BootGuardPaths {
    pub pending_file: String,
    pub boot_ok_dir: String,
    pub notice_file: String,
    pub limine_conf: String,
    pub restore_marker: String,
    pub limine_efi_vars: String,
    pub boot_dir: String,
}

impl BootGuardPaths {
    pub fn production() -> BootGuardPaths {
        BootGuardPaths {
            pending_file: "/var/lib/redku/update-pending.json".to_string(),
            boot_ok_dir: "/var/lib/redku/boot".to_string(),
            notice_file: "/var/lib/redku/boot/notice.json".to_string(),
            limine_conf: "/boot/limine.conf".to_string(),
            restore_marker: "/run/lock/limine-snapper-restore.lock".to_string(),
            limine_efi_vars: limine_efi::EFI_VARS_DIR.to_string(),
            boot_dir: "/boot".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingUpdate {
    from: String,
    to: String,
    // Snapshot is the pre-update snapshot the boot menu falls back to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    snapshot: String,
    armed_boot: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    checked_boot: String,
    boots: i64,
    at: String,
}

/// What the doctor shows after the guard acted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootNotice {
    pub action: String,
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub snapshot: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub at: String,
}

pub fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|body| body.trim().to_string())
        .unwrap_or_default()
}

fn ok_boot_files(paths: &BootGuardPaths) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(&paths.boot_ok_dir) else {
        return Vec::new();
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("ok-"))
        .map(|e| e.path())
        .collect();
    matches.sort();
    matches
}

// provenAfter reports whether any session recorded a good boot other than
// the one the update ran in; arming clears older records.
fn proven_after(paths: &BootGuardPaths, armed_boot: &str) -> bool {
    for path in ok_boot_files(paths) {
        if let Ok(body) = fs::read_to_string(&path) {
            let id = body.trim();
            if !id.is_empty() && id != armed_boot {
                return true;
            }
        }
    }
    false
}

fn write_pending_update(pending: &PendingUpdate, paths: &BootGuardPaths) -> Result<(), String> {
    let body = serde_json::to_string_pretty(pending).map_err(|e| e.to_string())?;
    sys::write_file(&paths.pending_file, &format!("{body}\n"), 0o644)
}

/// `armBootGuard` is called after a `--system` run's package transactions.
/// `REDKU_UPDATE_FROM` carries the installed redku-desktop version the run
/// read before the system lane moved it; the marker is written only when
/// that version actually changed.
pub fn arm_boot_guard(snapshot: &str, hooks: &Hooks, paths: &BootGuardPaths) {
    if sys::resolve_repo().is_some() {
        return;
    }
    let from = std::env::var("REDKU_UPDATE_FROM")
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    let to = sys::installed_version();
    if from.is_empty() || to.is_empty() || from == to {
        return;
    }
    let armed_boot = (hooks.read_boot_id)();
    let pending = PendingUpdate {
        from: from.clone(),
        to: to.clone(),
        snapshot: snapshot.to_string(),
        armed_boot: armed_boot.clone(),
        checked_boot: armed_boot,
        boots: 0,
        at: sys::now_rfc3339_utc(),
    };
    let body = serde_json::to_string_pretty(&pending).unwrap_or_default();
    let matches = ok_boot_files(paths);
    if !matches.is_empty() {
        let mut argv: Vec<&str> = vec!["rm", "-f"];
        let owned: Vec<String> = matches
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        argv.extend(owned.iter().map(String::as_str));
        let _ = sys::sudo(&argv);
    }
    if let Err(err) = sys::write_root_file(&paths.pending_file, &format!("{body}\n"), "0644") {
        eprintln!(
            "{}",
            redku_i18n::tf("note: boot guard not armed: %v", &[&err])
        );
        return;
    }
    (hooks.progress_log)(redku_i18n::tf("Boot guard armed: %s -> %s", &[&from, &to]));
}

/// `redku boot-guard`, run as root by redku-boot-guard.service.
pub fn boot_guard(args: &[String], hooks: &Hooks, paths: &BootGuardPaths) -> Result<(), String> {
    if (hooks.euid)() != 0 {
        return Err(
            redku_i18n::t("redku boot-guard runs as root (redku-boot-guard.service)").to_string(),
        );
    }
    if let Some(first) = args.first() {
        match first.as_str() {
            "--disarm" => {
                return disarm_boot_guard(redku_i18n::t("disarmed by hand"), hooks, paths)
            }
            "--restored" => return restore_boot_menu_default(hooks, paths),
            _ => {}
        }
    }
    let raw = match fs::read(&paths.pending_file) {
        Ok(raw) => raw,
        Err(_) => return Ok(()), // nothing pending
    };
    let mut pending: PendingUpdate = match serde_json::from_slice(&raw) {
        Ok(p) => p,
        Err(_) => {
            let _ = fs::remove_file(&paths.pending_file);
            return Ok(());
        }
    };
    if proven_after(paths, &pending.armed_boot) {
        println!(
            "{}",
            redku_i18n::tf(
                "boot guard: %s came up after the update; disarmed",
                &[&pending.to]
            )
        );
        return disarm_boot_guard("", hooks, paths);
    }
    let current = (hooks.read_boot_id)();
    let previous = if pending.checked_boot.is_empty() {
        pending.armed_boot.clone()
    } else {
        pending.checked_boot.clone()
    };
    if current.is_empty() || current == previous {
        return Ok(());
    }
    pending.checked_boot = current;
    if previous.is_empty() || previous == pending.armed_boot {
        return write_pending_update(&pending, paths);
    }
    pending.boots += 1;
    write_pending_update(&pending, paths)?;
    println!(
        "{}",
        redku_i18n::tf(
            "boot guard: boot %d after %s -> %s without the desktop coming up",
            &[&pending.boots, &pending.from, &pending.to]
        )
    );
    if pending.boots < 2 {
        return Ok(());
    }
    // The second failed boot is the last resort: send the boot menu to the
    // pre-update snapshot.
    point_boot_menu_at_snapshot(&pending, hooks, paths)
}

fn disarm_boot_guard(why: &str, hooks: &Hooks, paths: &BootGuardPaths) -> Result<(), String> {
    match (hooks.remove_pending_file)(&paths.pending_file) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(redku_i18n::tf(
                "boot guard: could not disarm: %v",
                &[&err.to_string()],
            ));
        }
    }
    if !why.is_empty() {
        println!("boot guard: {why}");
    }
    Ok(())
}

// pointBootMenuAtSnapshot makes the pre-update snapshot the default boot
// entry after two boots failed to bring the desktop up.
fn point_boot_menu_at_snapshot(
    pending: &PendingUpdate,
    hooks: &Hooks,
    paths: &BootGuardPaths,
) -> Result<(), String> {
    if (hooks.package_manager)() == "dnf" {
        return grub_boot_snapshot(pending, paths);
    }
    if pending.snapshot.is_empty() {
        return write_notice(
            &BootNotice {
                action: "snapshot-failed".to_string(),
                from: pending.from.clone(),
                to: pending.to.clone(),
                detail:
                    "no pre-update snapshot to boot; restore from the Limine Snapshots menu by hand"
                        .to_string(),
                at: sys::now_rfc3339_utc(),
                ..BootNotice::default()
            },
            paths,
        );
    }
    let raw = fs::read_to_string(&paths.limine_conf).map_err(|e| e.to_string())?;
    let entry = snapshot_entry_path(&raw, &pending.snapshot);
    if entry.is_empty() {
        return write_notice(
            &BootNotice {
                action: "snapshot-failed".to_string(),
                from: pending.from.clone(),
                to: pending.to.clone(),
                snapshot: pending.snapshot.clone(),
                detail: format!(
                    "snapshot {} has no boot entry; restore from the Limine Snapshots menu by hand",
                    pending.snapshot
                ),
                at: sys::now_rfc3339_utc(),
            },
            paths,
        );
    }
    set_limine_default(&raw, &entry, &paths.limine_conf)?;
    clear_limine_last_booted_entry(paths)?;
    let _ = fs::remove_file(&paths.pending_file);
    write_notice(
        &BootNotice {
            action: "snapshot-default".to_string(),
            from: pending.from.clone(),
            to: pending.to.clone(),
            snapshot: pending.snapshot.clone(),
            detail: format!(
                "two boots failed after the update, so the boot menu now defaults to pre-update snapshot {}. Boot it, then run `sudo limine-snapper-restore` to make it permanent, and `sudo redku boot-guard --disarm` clears this.",
                pending.snapshot
            ),
            at: sys::now_rfc3339_utc(),
        },
        paths,
    )
}

// grubBootSnapshot sends the next boot, once, to the pre-update snapshot's
// look entry. It never restores unattended.
fn grub_boot_snapshot(pending: &PendingUpdate, paths: &BootGuardPaths) -> Result<(), String> {
    let _ = fs::remove_file(&paths.pending_file);
    let fail = |detail: String| -> Result<(), String> {
        write_notice(
            &BootNotice {
                action: "snapshot-failed".to_string(),
                from: pending.from.clone(),
                to: pending.to.clone(),
                snapshot: pending.snapshot.clone(),
                detail,
                at: sys::now_rfc3339_utc(),
            },
            paths,
        )
    };
    if pending.snapshot.is_empty() {
        return fail(redku_i18n::t(
            "no pre-update snapshot to boot; `redku rollback` shows how to recover from another one",
        )
        .to_string());
    }
    let menu_cfg = snapshot_menu_cfg(&paths.boot_dir);
    if !read_text(&menu_cfg).contains(&format!(" --id redku-snapshot-{} ", pending.snapshot)) {
        return fail(redku_i18n::tf(
            "pre-update snapshot %s is not in the boot menu; `redku rollback %s` shows how to recover",
            &[&pending.snapshot, &pending.snapshot],
        ));
    }
    let entry_id = snapshot_entry_id(&pending.snapshot);
    if let Err(err) = sys::run("grub2-reboot", &[&entry_id]) {
        return fail(redku_i18n::tf(
            "could not send the next boot to snapshot %s: %v; `redku rollback %s` shows how to recover",
            &[&pending.snapshot, &err, &pending.snapshot],
        ));
    }
    write_notice(
        &BootNotice {
            action: "snapshot-default".to_string(),
            from: pending.from.clone(),
            to: pending.to.clone(),
            snapshot: pending.snapshot.clone(),
            detail: redku_i18n::tf(
                "two boots failed after the update, so the next boot opens pre-update snapshot %s read-only. If it works, `sudo redku boot-menu restore` there keeps it.",
                &[&pending.snapshot],
            ),
            at: sys::now_rfc3339_utc(),
        },
        paths,
    )
}

fn restore_boot_menu_default(hooks: &Hooks, paths: &BootGuardPaths) -> Result<(), String> {
    if (hooks.package_manager)() == "dnf" {
        return Ok(());
    }
    let raw_marker = match fs::read_to_string(&paths.restore_marker) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    if raw_marker.trim() != "restored" {
        return Ok(());
    }
    let raw = fs::read_to_string(&paths.limine_conf).map_err(|e| e.to_string())?;
    let entry = first_kernel_entry_path(&raw);
    if entry.is_empty() {
        return Err(redku_i18n::t("the Redku Linux menu has no kernel entry").to_string());
    }
    set_limine_default(&raw, &entry, &paths.limine_conf)?;
    clear_limine_last_booted_entry(paths)?;
    println!(
        "{}",
        redku_i18n::tf(
            "boot guard: snapshot restore complete; Limine now defaults to %s",
            &[&entry]
        )
    );
    Ok(())
}

fn set_limine_default(conf: &str, entry: &str, limine_conf: &str) -> Result<(), String> {
    let mut lines: Vec<String> = conf.split('\n').map(str::to_string).collect();
    let mut found = false;
    for line in lines.iter_mut() {
        let trimmed = line.trim();
        if !trimmed.starts_with("default_entry:") {
            continue;
        }
        let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        let indent = line[..indent_len].to_string();
        *line = format!("{indent}default_entry: {entry}");
        found = true;
    }
    if !found {
        return Err(redku_i18n::t("Limine config has no default_entry setting").to_string());
    }
    sys::write_file(limine_conf, &lines.join("\n"), 0o644)
}

fn clear_limine_last_booted_entry(paths: &BootGuardPaths) -> Result<(), String> {
    limine_efi::clear_last_booted_entry(&paths.limine_efi_vars)
}

// snapshotEntryPath follows the generated menu hierarchy so nested
// snapshot entries retain their Redku Linux parent.
fn snapshot_entry_path(conf: &str, id: &str) -> String {
    let want = format!("subvol=/@snapshots/{id}/snapshot");
    let mut path: Vec<String> = Vec::new();
    for raw in conf.split('\n') {
        if let Some((depth, name)) = limine_entry(raw) {
            if depth <= path.len() {
                path.truncate(depth - 1);
            }
            if depth != path.len() + 1 {
                path.clear();
                continue;
            }
            path.push(name);
            continue;
        }
        if !raw.trim().starts_with("cmdline:") || !raw.contains(&want) {
            continue;
        }
        let mut snapshots: Option<usize> = None;
        for (i, component) in path.iter().enumerate() {
            if limine_unescape(component) == "Snapshots" {
                snapshots = Some(i);
                break;
            }
        }
        let Some(snapshots) = snapshots else {
            continue;
        };
        if path.len() != snapshots + 3 {
            continue;
        }
        if snapshots == 0 || (snapshots == 1 && limine_unescape(&path[0]) == "Redku Linux") {
            return limine_entry_path(&path);
        }
    }
    String::new()
}

fn first_kernel_entry_path(conf: &str) -> String {
    let mut in_ryoku = false;
    let mut root = String::new();
    for raw in conf.split('\n') {
        let Some((depth, name)) = limine_entry(raw) else {
            continue;
        };
        match depth {
            1 => {
                in_ryoku = limine_unescape(&name) == "Redku Linux";
                root = name;
            }
            2 if in_ryoku && limine_unescape(&name) != "Snapshots" => {
                return limine_entry_path(&[root, name]);
            }
            _ => {}
        }
    }
    String::new()
}

fn limine_entry(raw: &str) -> Option<(usize, String)> {
    let line = raw.trim();
    let depth = line.bytes().take_while(|b| *b == b'/').count();
    if depth == 0 {
        return None;
    }
    let name = line[depth..].trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some((depth, name))
    }
}

fn limine_entry_path(components: &[String]) -> String {
    components
        .iter()
        .map(|c| limine_escape(&limine_unescape(c)))
        .collect::<Vec<String>>()
        .join("/")
}

fn limine_unescape(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'\\' | b'/' | b'#') {
            i += 1;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn limine_escape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if matches!(ch, '\\' | '/' | '#') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn write_notice(notice: &BootNotice, paths: &BootGuardPaths) -> Result<(), String> {
    write_notice_at(notice, &paths.notice_file, &paths.boot_ok_dir)
}

/// Writes a notice to `notice_file` (creating `boot_ok_dir` at 0o1777),
/// the shared tail of [`write_notice`] for callers holding other paths.
pub(crate) fn write_notice_at(
    notice: &BootNotice,
    notice_file: &str,
    boot_ok_dir: &str,
) -> Result<(), String> {
    let body = serde_json::to_string_pretty(notice).unwrap_or_default();
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o1777);
        let _ = builder.create(boot_ok_dir);
    }
    println!("boot guard: {} {}", notice.action, notice.detail);
    sys::write_file(notice_file, &format!("{body}\n"), 0o644)
}

/// Reads the guard's last notice, or None.
pub fn boot_notice(paths: &BootGuardPaths) -> Option<BootNotice> {
    let body = fs::read_to_string(&paths.notice_file).ok()?;
    serde_json::from_str(&body).ok()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    const OLDER: &str = "v0.94.1-beta.20.dev.11+gaaaaaaa";
    const NEWER: &str = "v0.94.1-beta.20.dev.12+gbbbbbbb";

    const LIMINE_FIXTURE: &str = "timeout: 3\ndefault_entry: Redku Linux/linux\n/Redku Linux\n    //linux\n        comment: kernel-id=linux\n        cmdline: quiet root=UUID=x rootflags=subvol=@ rw\n//Snapshots\n    ### Auto-generated by limine-snapper-sync\n    ///2026-09-03 14:07:46\n        comment: inotify-tools\n        ////linux\n            comment: kernel-id=linux\n            protocol: efi\n            cmdline: quiet root=UUID=x rootflags=subvol=/@snapshots/570/snapshot rw\n        ////linux-cachyos\n            cmdline: quiet root=UUID=x rootflags=subvol=/@snapshots/570/snapshot rw\n    ///2026-09-02 21:00:00\n        ////linux\n            cmdline: quiet root=UUID=x rootflags=subvol=/@snapshots/565/snapshot rw\n";

    const VOID_LIMINE_FIXTURE: &str = "default_entry: Redku Linux/linux6.18\n/Redku Linux\n    //linux6.18\n        comment: Kernel version: 6.18.1_1\n        comment: kernel-id=linux6.18\n        protocol: linux\n        path: boot():/vmlinuz-6.18.1_1\n        module_path: boot():/initramfs-6.18.1_1.img\n        cmdline: root=UUID=x rootflags=subvol=@ rw\n    //Snapshots\n        ### Auto-generated by limine-snapper-sync\n        ///2026-10-10 02:53:22\n            comment: redku-update\n            ////linux6.18\n                comment: Kernel version: 6.18.1_1\n                comment: kernel-id=linux6.18\n                protocol: linux\n                path: boot():/limine_history/vmlinuz-6.18.1_1_sha256_deadbeef\n                module_path: boot():/limine_history/initramfs-6.18.1_1.img_sha256_deadbeef\n                cmdline: root=UUID=x rootflags=subvol=/@snapshots/1362/snapshot rw\n";

    const TOP_LEVEL_SNAPSHOTS_FIXTURE: &str = "default_entry: Redku Linux/linux\n/Redku Linux\n    //linux\n        cmdline: rootflags=subvol=@ rw\n/Snapshots\n    //2026-10-10 03:00:00\n        ///linux\n            cmdline: rootflags=subvol=/@snapshots/1400/snapshot rw\n";

    const ESCAPED_SNAPSHOTS_FIXTURE: &str = "default_entry: Redku Linux/linux\n/Redku Linux\n    //linux\n        cmdline: rootflags=subvol=@ rw\n    //Snapshots\n        ///before \\#1 \\/ root \\\\ safe\n            ////linux\\#fallback\n                cmdline: rootflags=subvol=/@snapshots/1500/snapshot rw\n";

    #[test]
    fn snapshot_entry_path_finds_the_nested_entry() {
        assert_eq!(
            snapshot_entry_path(LIMINE_FIXTURE, "570"),
            "Redku Linux/Snapshots/2026-09-03 14:07:46/linux"
        );
        assert_eq!(
            snapshot_entry_path(LIMINE_FIXTURE, "565"),
            "Redku Linux/Snapshots/2026-09-02 21:00:00/linux"
        );
        assert_eq!(snapshot_entry_path(LIMINE_FIXTURE, "999"), "");
        // a subvol match outside //Snapshots (the live entry) never counts
        assert_eq!(
            snapshot_entry_path(
                "//Live\n    ///x\n        ////linux\n            cmdline: rootflags=subvol=/@snapshots/570/snapshot\n",
                "570"
            ),
            ""
        );
    }

    #[test]
    fn snapshot_entry_path_finds_void_linux_entry() {
        assert_eq!(
            snapshot_entry_path(VOID_LIMINE_FIXTURE, "1362"),
            "Redku Linux/Snapshots/2026-10-10 02:53:22/linux6.18"
        );
    }

    #[test]
    fn snapshot_entry_path_supports_top_level_and_escaping() {
        assert_eq!(
            snapshot_entry_path(TOP_LEVEL_SNAPSHOTS_FIXTURE, "1400"),
            "Snapshots/2026-10-10 03:00:00/linux"
        );
        assert_eq!(
            snapshot_entry_path(ESCAPED_SNAPSHOTS_FIXTURE, "1500"),
            "Redku Linux/Snapshots/before \\#1 \\/ root \\\\ safe/linux\\#fallback"
        );
    }

    fn guard_paths() -> (BootGuardPaths, PathBuf) {
        let dir = temp_dir("bootguard");
        let dir_str = dir.to_string_lossy().into_owned();
        let paths = BootGuardPaths {
            pending_file: dir
                .join("update-pending.json")
                .to_string_lossy()
                .into_owned(),
            boot_ok_dir: dir.join("boot").to_string_lossy().into_owned(),
            notice_file: dir
                .join("boot")
                .join("notice.json")
                .to_string_lossy()
                .into_owned(),
            limine_conf: dir.join("limine.conf").to_string_lossy().into_owned(),
            restore_marker: dir
                .join("limine-snapper-restore.lock")
                .to_string_lossy()
                .into_owned(),
            limine_efi_vars: dir_str,
            boot_dir: "/boot".to_string(),
        };
        (paths, dir)
    }

    fn guard_hooks(current: Rc<RefCell<String>>, manager: &str) -> Hooks {
        let manager = manager.to_string();
        Hooks {
            euid: Rc::new(|| 0),
            read_boot_id: Rc::new(move || current.borrow().clone()),
            package_manager: Rc::new(move || manager.clone()),
            ..Hooks::default()
        }
    }

    fn write_pending(paths: &BootGuardPaths, pending: &PendingUpdate) {
        let body = serde_json::to_string(pending).unwrap();
        std::fs::write(&paths.pending_file, body).unwrap();
    }

    fn read_pending(paths: &BootGuardPaths) -> PendingUpdate {
        let body = std::fs::read_to_string(&paths.pending_file).unwrap();
        serde_json::from_str(&body).unwrap()
    }

    fn pending_file_gone(paths: &BootGuardPaths) -> bool {
        std::fs::metadata(&paths.pending_file)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }

    fn remembered_entry(paths: &BootGuardPaths) -> PathBuf {
        PathBuf::from(&paths.limine_efi_vars)
            .join("LimineLastBootedEntry-03884334-1756-4978-9c8c-86fb8998b4ea")
    }

    #[test]
    fn interrupted_boot_then_good_boot_never_reverts() {
        let (paths, _dir) = guard_paths();
        std::fs::create_dir_all(&paths.boot_ok_dir).unwrap();
        let current = Rc::new(RefCell::new("update-boot".to_string()));
        let hooks = guard_hooks(current.clone(), "pacman");
        write_pending(
            &paths,
            &PendingUpdate {
                from: "v1.0.6".to_string(),
                to: "v1.0.7".to_string(),
                armed_boot: "update-boot".to_string(),
                checked_boot: "update-boot".to_string(),
                ..PendingUpdate::default()
            },
        );

        *current.borrow_mut() = "interrupted-boot".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        let pending = read_pending(&paths);
        assert_eq!(pending.boots, 0);
        assert_eq!(pending.checked_boot, "interrupted-boot");

        *current.borrow_mut() = "good-boot".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        let pending = read_pending(&paths);
        assert_eq!(pending.boots, 1);
        assert_eq!(pending.checked_boot, "good-boot");

        std::fs::write(
            PathBuf::from(&paths.boot_ok_dir).join("ok-1000"),
            "good-boot\n",
        )
        .unwrap();
        *current.borrow_mut() = "boot-after-good".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        assert!(pending_file_gone(&paths), "good boot did not disarm guard");
    }

    #[test]
    fn disarms_on_first_run_when_a_later_boot_proved_the_desktop() {
        let (paths, _dir) = guard_paths();
        std::fs::create_dir_all(&paths.boot_ok_dir).unwrap();
        let current = Rc::new(RefCell::new("this-boot".to_string()));
        let hooks = guard_hooks(current, "pacman");
        write_pending(
            &paths,
            &PendingUpdate {
                from: "v1.0.6".to_string(),
                to: "v1.0.7".to_string(),
                armed_boot: "armed-boot".to_string(),
                ..PendingUpdate::default()
            },
        );
        std::fs::write(
            PathBuf::from(&paths.boot_ok_dir).join("ok-1000"),
            "later-boot\n",
        )
        .unwrap();
        boot_guard(&[], &hooks, &paths).unwrap();
        assert!(
            pending_file_gone(&paths),
            "a boot proven after the update did not disarm the guard"
        );
    }

    #[test]
    fn disarm_reports_readonly_pending_state() {
        let (paths, _dir) = guard_paths();
        write_pending(
            &paths,
            &PendingUpdate {
                from: "v1.0.6".to_string(),
                to: "v1.0.7".to_string(),
                ..PendingUpdate::default()
            },
        );
        let hooks = Hooks {
            euid: Rc::new(|| 0),
            remove_pending_file: Rc::new(|_| Err(std::io::Error::other("read-only file system"))),
            ..Hooks::default()
        };
        let err = boot_guard(&["--disarm".to_string()], &hooks, &paths).unwrap_err();
        assert!(
            err.contains("boot guard: could not disarm"),
            "disarm error = {err:?}"
        );
        assert!(
            err.contains("read-only file system"),
            "disarm error = {err:?}"
        );
        assert!(!pending_file_gone(&paths), "pending marker changed");
    }

    #[test]
    fn point_boot_menu_at_snapshot_writes_full_path_and_clears_efi_entry() {
        let (paths, _dir) = guard_paths();
        std::fs::write(&paths.limine_conf, LIMINE_FIXTURE).unwrap();
        std::fs::write(remembered_entry(&paths), "Redku Linux/linux").unwrap();
        let pending = PendingUpdate {
            from: "v1.0.0".to_string(),
            to: "v1.1.0".to_string(),
            snapshot: "570".to_string(),
            ..PendingUpdate::default()
        };
        let hooks = guard_hooks(Rc::new(RefCell::new(String::new())), "pacman");
        point_boot_menu_at_snapshot(&pending, &hooks, &paths).unwrap();
        let raw = std::fs::read_to_string(&paths.limine_conf).unwrap();
        assert!(
            raw.contains("default_entry: Redku Linux/Snapshots/2026-09-03 14:07:46/linux"),
            "default was not rewritten to the full path:\n{raw}"
        );
        assert!(
            std::fs::metadata(remembered_entry(&paths)).is_err(),
            "remembered EFI entry survived"
        );
    }

    #[test]
    fn clear_limine_last_booted_entry_does_nothing_when_absent() {
        let (paths, _dir) = guard_paths();
        clear_limine_last_booted_entry(&paths).unwrap();
    }

    #[test]
    fn restored_resets_first_kernel_for_both_menus() {
        for (manager, conf, entry) in [
            ("pacman", LIMINE_FIXTURE, "Redku Linux/linux"),
            ("xbps", VOID_LIMINE_FIXTURE, "Redku Linux/linux6.18"),
        ] {
            let (paths, _dir) = guard_paths();
            std::fs::write(&paths.limine_conf, conf).unwrap();
            std::fs::write(&paths.restore_marker, "restored\n").unwrap();
            std::fs::write(remembered_entry(&paths), "snapshot").unwrap();
            let hooks = guard_hooks(Rc::new(RefCell::new(String::new())), manager);
            boot_guard(&["--restored".to_string()], &hooks, &paths).unwrap();
            let raw = std::fs::read_to_string(&paths.limine_conf).unwrap();
            assert!(
                raw.contains(&format!("default_entry: {entry}\n")),
                "restored default =\n{raw}"
            );
            assert!(
                std::fs::metadata(remembered_entry(&paths)).is_err(),
                "remembered EFI entry survived restore handling"
            );
        }
    }

    #[test]
    fn restored_does_nothing_without_restore_marker() {
        let (paths, _dir) = guard_paths();
        std::fs::write(&paths.limine_conf, LIMINE_FIXTURE).unwrap();
        let hooks = guard_hooks(Rc::new(RefCell::new(String::new())), "pacman");
        boot_guard(&["--restored".to_string()], &hooks, &paths).unwrap();
        assert_eq!(
            std::fs::read_to_string(&paths.limine_conf).unwrap(),
            LIMINE_FIXTURE
        );
    }

    struct ArmFixture {
        paths: BootGuardPaths,
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn arm_fixture(from_version: &str) -> ArmFixture {
        let lock = env_lock();
        let home = temp_dir("arm-home");
        let state = temp_dir("arm-state");
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let pacman = bin.join("pacman");
        std::fs::write(
            &pacman,
            format!("#!/bin/sh\necho 'redku-desktop {NEWER}'\n"),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&pacman, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dir = temp_dir("arm-guard");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("REDKU_REPO", ""),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
            ("PATH", &bin.to_string_lossy()),
            ("REDKU_UPDATE_FROM", from_version),
        ]);
        let (mut paths, _dir) = guard_paths();
        paths.pending_file = dir
            .join("update-pending.json")
            .to_string_lossy()
            .into_owned();
        paths.boot_ok_dir = dir.join("boot").to_string_lossy().into_owned();
        std::fs::create_dir_all(&paths.boot_ok_dir).unwrap();
        ArmFixture {
            paths,
            _guard: guard,
            _lock: lock,
        }
    }

    fn arm_hooks() -> Hooks {
        Hooks {
            read_boot_id: Rc::new(|| "armed-boot".to_string()),
            ..Hooks::default()
        }
    }

    #[test]
    fn arm_records_the_version_change() {
        let fx = arm_fixture(OLDER);
        arm_boot_guard("1362", &arm_hooks(), &fx.paths);
        let pending = read_pending(&fx.paths);
        assert_eq!(pending.from, OLDER);
        assert_eq!(pending.to, NEWER);
        assert_eq!(pending.snapshot, "1362");
    }

    #[test]
    fn arm_skips_when_the_version_did_not_change() {
        let fx = arm_fixture(NEWER);
        arm_boot_guard("1362", &arm_hooks(), &fx.paths);
        assert!(
            pending_file_gone(&fx.paths),
            "an unchanged version must not arm the guard"
        );
    }

    #[test]
    fn points_the_menu_at_the_snapshot_after_two_completed_boots_without_ok() {
        let (paths, _dir) = guard_paths();
        std::fs::write(&paths.limine_conf, LIMINE_FIXTURE).unwrap();
        std::fs::create_dir_all(&paths.boot_ok_dir).unwrap();
        let current = Rc::new(RefCell::new("update-boot".to_string()));
        let hooks = guard_hooks(current.clone(), "pacman");
        write_pending(
            &paths,
            &PendingUpdate {
                from: OLDER.to_string(),
                to: NEWER.to_string(),
                snapshot: "570".to_string(),
                armed_boot: "update-boot".to_string(),
                checked_boot: "update-boot".to_string(),
                ..PendingUpdate::default()
            },
        );

        *current.borrow_mut() = "failed-boot-1".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        *current.borrow_mut() = "failed-boot-2".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        assert_eq!(read_pending(&paths).boots, 1);
        let raw = std::fs::read_to_string(&paths.limine_conf).unwrap();
        assert!(
            raw.contains("default_entry: Redku Linux/linux\n"),
            "boot menu moved before the second completed failure:\n{raw}"
        );

        *current.borrow_mut() = "boot-after-two-failures".to_string();
        boot_guard(&[], &hooks, &paths).unwrap();
        assert!(
            pending_file_gone(&paths),
            "pending marker survived escalation"
        );
        let raw = std::fs::read_to_string(&paths.limine_conf).unwrap();
        assert!(
            raw.contains("default_entry: Redku Linux/Snapshots/2026-09-03 14:07:46/linux"),
            "boot menu was not pointed at the snapshot:\n{raw}"
        );
        let notice = std::fs::read_to_string(&paths.notice_file).unwrap();
        assert!(
            notice.contains("\"action\": \"snapshot-default\""),
            "notice = {notice}"
        );
        assert!(notice.contains("570"), "notice = {notice}");
    }

    #[test]
    fn dnf_escalation_stops_without_limine() {
        let (mut paths, dir) = guard_paths();
        paths.boot_dir = dir.join("esp").to_string_lossy().into_owned();
        std::fs::create_dir_all(&paths.boot_ok_dir).unwrap();
        let current = Rc::new(RefCell::new("current-boot".to_string()));
        let hooks = guard_hooks(current, "dnf");
        write_pending(
            &paths,
            &PendingUpdate {
                from: OLDER.to_string(),
                to: NEWER.to_string(),
                armed_boot: "earlier-boot".to_string(),
                checked_boot: "failed-boot".to_string(),
                boots: 2,
                snapshot: "42".to_string(),
                ..PendingUpdate::default()
            },
        );

        boot_guard(&[], &hooks, &paths).unwrap();
        let text = std::fs::read_to_string(&paths.notice_file).unwrap();
        assert!(
            text.contains("\"action\": \"snapshot-failed\"")
                && text.contains("not in the boot menu"),
            "DNF escalation notice = {text}"
        );
        assert!(text.contains("`redku rollback 42`"), "notice = {text}");
        assert!(
            !text.to_lowercase().contains("limine"),
            "DNF escalation names Limine: {text}"
        );
        assert!(
            pending_file_gone(&paths),
            "pending marker survived terminal DNF escalation"
        );
    }
}
