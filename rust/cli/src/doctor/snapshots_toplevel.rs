//! Top-level /.snapshots placement, mirroring
//! `doctor/snapshots_toplevel.go`: on Fedora the snapshots live in
//! their own top-level btrfs subvolume, mounted at /.snapshots beside
//! the root subvolume rather than nested inside it. A whole-system
//! restore swaps the root subvolume out; snapshots nested in it would
//! leave with the old root.

const TOP_LEVEL_SNAPSHOTS_SUBVOL: &str = ".snapshots";
const FSTAB_PATH: &str = "/etc/fstab";

/// Derives the /.snapshots fstab entry from the btrfs root's: the same
/// device and options with its own subvolume. "" when fstab has no
/// btrfs root that names a subvolume, a layout this cannot extend.
pub(crate) fn snapshots_fstab_line(fstab: &str) -> String {
    let (Some(fields), _) = crate::sys::fstab_btrfs_root(fstab) else {
        return String::new();
    };
    if fields.len() < 4 {
        return String::new();
    }
    let mut opts: Vec<String> = Vec::new();
    for opt in fields[3].split(',') {
        if opt.starts_with("subvol=") {
            opts.push(format!("subvol={TOP_LEVEL_SNAPSHOTS_SUBVOL}"));
        } else if opt.starts_with("subvolid=") {
            // dropped: the top-level subvolume gets a fresh id
        } else {
            opts.push(opt.to_string());
        }
    }
    [
        fields[0].to_string(),
        "/.snapshots".to_string(),
        "btrfs".to_string(),
        opts.join(","),
        "0".to_string(),
        "0".to_string(),
    ]
    .join(" ")
}

/// Whether fstab has an active entry for target.
pub(crate) fn fstab_mounts(fstab: &str, target: &str) -> bool {
    for line in fstab.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 && !fields[0].starts_with('#') && fields[1] == target {
            return true;
        }
    }
    false
}

/// Creates the top-level snapshots subvolume, adds its fstab entry,
/// and mounts it at /.snapshots. A subvolume or fstab entry an earlier
/// run left behind is adopted, not recreated.
pub(crate) fn create_top_level_snapshots() -> Result<(), String> {
    let fstab =
        std::fs::read_to_string(FSTAB_PATH).map_err(|err| format!("open {FSTAB_PATH}: {err}"))?;
    let line = snapshots_fstab_line(&fstab);
    if line.is_empty() {
        return Err(redku_i18n::tf(
            "the root entry in %s names no btrfs subvolume",
            &[&FSTAB_PATH],
        ));
    }
    let dev = crate::sys::run_out("findmnt", &["-nvo", "SOURCE", "/"])?;
    let dev = dev.trim();
    if dev.is_empty() {
        return Err(redku_i18n::t("no device for the root filesystem").to_string());
    }
    let create_result = {
        let top = crate::sys::mount_btrfs_top(dev)?;
        let sub = format!("{}/{TOP_LEVEL_SNAPSHOTS_SUBVOL}", top.dir());
        if crate::sys::run("sudo", &["test", "-d", &sub]).is_err() {
            crate::sys::run("sudo", &["btrfs", "subvolume", "create", &sub])
        } else {
            Ok(())
        }
    }; // the top-level mount drops (unmounts) here, as Go's unmount() runs.
    if let Err(err) = create_result {
        return Err(redku_i18n::tf(
            "creating the %s subvolume: %v",
            &[&TOP_LEVEL_SNAPSHOTS_SUBVOL, &err],
        ));
    }
    if !fstab_mounts(&fstab, "/.snapshots") {
        let mut next = fstab.clone();
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&line);
        next.push('\n');
        super::snapper::write_root_file(FSTAB_PATH, &next, "0644")
            .map_err(|err| redku_i18n::tf("adding /.snapshots to %s: %v", &[&FSTAB_PATH, &err]))?;
        let _ = crate::sys::run("sudo", &["restorecon", FSTAB_PATH]);
    }
    let _ = crate::sys::run("sudo", &["systemctl", "daemon-reload"]);
    crate::sys::run("sudo", &["mkdir", "-p", "/.snapshots"])?;
    // systemd mounts it through the unit its fstab generator made,
    // which the snapshot menu's RequiresMountsFor may already have
    // started; a plain mount on top of that would stack a second one.
    let unit = crate::sys::run_out("systemd-escape", &["-p", "--suffix=mount", "/.snapshots"])
        .map_err(|err| redku_i18n::tf("naming the /.snapshots mount unit: %v", &[&err]))?;
    crate::sys::run("sudo", &["systemctl", "start", unit.trim()])
        .map_err(|err| redku_i18n::tf("mounting /.snapshots: %v", &[&err]))?;
    let _ = crate::sys::run("sudo", &["restorecon", "-R", "/.snapshots"]);
    Ok(())
}

/// A nested /.snapshots that already holds snapshots is not moved.
/// They are read-only subvolumes of the old layout, and only the user
/// decides whether they go.
pub(crate) const ERR_SNAPSHOTS_IN_USE: &str = "/.snapshots holds snapshots";

/// Replaces an empty /.snapshots subvolume nested in the root with
/// the top-level one. The fstab entry it needs is worked out first,
/// and a nested one is made again if the move fails halfway, so
/// snapper is never left without /.snapshots.
pub(crate) fn move_nested_snapshots() -> Result<(), String> {
    let raw =
        std::fs::read_to_string(FSTAB_PATH).map_err(|err| format!("open {FSTAB_PATH}: {err}"))?;
    if snapshots_fstab_line(&raw).is_empty() {
        return Err(redku_i18n::tf(
            "the root entry in %s names no btrfs subvolume",
            &[&FSTAB_PATH],
        ));
    }
    let out = crate::sys::run_out(
        "sudo",
        &[
            "find",
            "/.snapshots",
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-print",
            "-quit",
        ],
    )
    .map_err(|err| redku_i18n::tf("reading /.snapshots: %v", &[&err]))?;
    if !out.trim().is_empty() {
        return Err(ERR_SNAPSHOTS_IN_USE.to_string());
    }
    crate::sys::run("sudo", &["btrfs", "subvolume", "delete", "/.snapshots"])
        .map_err(|err| redku_i18n::tf("removing the nested /.snapshots subvolume: %v", &[&err]))?;
    if let Err(err) = create_top_level_snapshots() {
        if !is_mount_point("/.snapshots") {
            let _ = crate::sys::run("sudo", &["rmdir", "/.snapshots"]);
            let _ = crate::sys::run("sudo", &["btrfs", "subvolume", "create", "/.snapshots"]);
        }
        return Err(err);
    }
    Ok(())
}

pub(crate) fn snapshots_move_failed(err: &str) -> super::RecResult {
    if err == ERR_SNAPSHOTS_IN_USE {
        return super::warn_res(redku_i18n::t("/.snapshots sits inside the root subvolume and already holds snapshots, so they cannot be booted or restored"))
            .with_fix(redku_i18n::t("delete them (sudo snapper -c root list, then sudo snapper -c root delete <first>-<last>), then run redku doctor to move /.snapshots"));
    }
    super::fail_res(redku_i18n::tf(
        "moving /.snapshots to its own subvolume: %v",
        &[&err],
    ))
    .with_fix(redku_i18n::t(
        "give /.snapshots its own top-level btrfs subvolume in /etc/fstab, then re-run redku doctor",
    ))
}

/// Whether something is mounted exactly at path.
pub(crate) fn is_mount_point(path: &str) -> bool {
    !mount_fs_root(path).is_empty()
}

/// The subvolume path of what is mounted exactly at path, or "" when
/// nothing is.
pub(crate) fn mount_fs_root(path: &str) -> String {
    match crate::sys::run_out("findmnt", &["-n", "-o", "FSROOT", "--mountpoint", path]) {
        Ok(out) => out.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// Whether subvolume path `sub` lies inside `parent`.
pub(crate) fn inside_subvol(sub: &str, parent: &str) -> bool {
    let parent = parent.strip_suffix('/').unwrap_or(parent);
    !parent.is_empty() && sub.starts_with(&format!("{parent}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_subvol_cases() {
        for (sub, parent, want) in [
            ("/root/.snapshots", "/root", true),
            ("/.snapshots", "/root", false),
            ("/rootfs/.snapshots", "/root", false),
            ("/.snapshots", "/", false),
            ("/.snapshots", "", false),
        ] {
            assert_eq!(
                inside_subvol(sub, parent),
                want,
                "insideSubvol({sub:?}, {parent:?})"
            );
        }
    }

    #[test]
    fn snapshots_fstab_line_follows_the_root_entry() {
        let fstab = "# comment\nUUID=ab / btrfs subvol=root,compress=zstd:1,x-systemd.device-timeout=0 0 0\nUUID=cd /boot ext4 defaults 1 2\n";
        let want = "UUID=ab /.snapshots btrfs subvol=.snapshots,compress=zstd:1,x-systemd.device-timeout=0 0 0";
        assert_eq!(snapshots_fstab_line(fstab), want);
        assert_eq!(
            snapshots_fstab_line("UUID=ab / btrfs subvolid=256,compress=zstd:1 0 0\n"),
            ""
        );
        assert_eq!(snapshots_fstab_line("UUID=ab / ext4 defaults 1 1\n"), "");
    }

    #[test]
    fn fstab_mounts_ignores_comments() {
        let fstab =
            "#UUID=ab /.snapshots btrfs subvol=.snapshots 0 0\nUUID=ab / btrfs subvol=root 0 0\n";
        assert!(
            !fstab_mounts(fstab, "/.snapshots"),
            "a commented entry counted as a mount"
        );
        assert!(fstab_mounts(fstab, "/"), "the root entry was not found");
    }
}
