//! Swap kept out of snapshots, mirroring `reconcileSwapSubvolume` in
//! `doctor/doctor.go` plus its /proc/swaps helpers: a swapfile inside
//! @ (the snapshotted root) gets moved into its own btrfs subvolume.
//! Btrfs can't snapshot a subvolume that holds an active swapfile, so
//! the old installer layout made every snapper snapshot fail. Auto-fix
//! only on the exact old layout (one swapfile in a plain dir on
//! btrfs); anything else is flagged for a human. No-op once it already
//! sits in its own subvolume. Skipped on machines that don't snapshot
//! root.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwapFile {
    pub path: String,
    pub size_kb: i64,
}

pub(crate) fn reconcile_swap_subvolume(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (supported, reason) = (hooks.snapshots)();
    if !supported {
        return super::note_res(reason);
    }
    if !crate::sys::exists("/etc/snapper/configs/root") {
        return super::ok_res(redku_i18n::t(
            "root snapshots not configured, nothing to keep out of them",
        ));
    }
    for sw in active_swap_files() {
        let dir = Path::new(&sw.path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !crate::sys::is_btrfs(&dir) || crate::sys::is_btrfs_subvolume_root(&dir) {
            continue;
        }
        let base = Path::new(&sw.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !dir_only_contains(&dir, &base) {
            return super::warn_res(redku_i18n::tf(
                "swapfile %s blocks snapshots; %s holds other files",
                &[&sw.path, &dir],
            ))
            .with_fix(redku_i18n::t(
                "move the swapfile into its own subvolume by hand",
            ));
        }
        if check_only {
            return super::would_res(redku_i18n::tf(
                "swapfile %s sits in snapshotted %s",
                &[&sw.path, &dir],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor (moves it into its own btrfs subvolume)",
            ));
        }
        if let Err(err) = relocate_swap_to_subvolume(&sw, &dir) {
            return super::fail_res(redku_i18n::tf("relocating %s: %v", &[&sw.path, &err]));
        }
        return super::fixed_res(redku_i18n::tf(
            "moved %s into its own btrfs subvolume so snapshots work",
            &[&sw.path],
        ));
    }
    super::ok_res(redku_i18n::t("swap is out of snapshots"))
}

fn active_swap_files() -> Vec<SwapFile> {
    match std::fs::read_to_string("/proc/swaps") {
        Ok(body) => parse_proc_swaps(&body),
        Err(_) => Vec::new(),
    }
}

/// File-backed swaps from /proc/swaps content. First line is a header;
/// the path field escapes spaces as \040.
pub(crate) fn parse_proc_swaps(s: &str) -> Vec<SwapFile> {
    let mut out = Vec::new();
    for (index, line) in s.lines().enumerate() {
        if index == 0 {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[1] != "file" {
            continue;
        }
        let Ok(size) = fields[2].parse::<i64>() else {
            continue;
        };
        out.push(SwapFile {
            path: fields[0].replace("\\040", " "),
            size_kb: size,
        });
    }
    out
}

pub(crate) fn dir_only_contains(dir: &str, name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let entries: Vec<_> = entries.flatten().collect();
    entries.len() == 1 && entries[0].file_name().to_string_lossy() == name
}

/// Swapoff the file, turn its dir into a btrfs subvolume, recreate the
/// swapfile inside at the same path + size, swap it back on. Path is
/// unchanged, so the fstab swap entry still resolves and the nested
/// subvolume comes up with its parent — no fstab edit.
fn relocate_swap_to_subvolume(sw: &SwapFile, dir: &str) -> Result<(), String> {
    let size = format!("{}k", sw.size_kb);
    let steps: Vec<Vec<&str>> = vec![
        vec!["swapoff", &sw.path],
        vec!["rm", "-f", &sw.path],
        vec!["rmdir", dir],
        vec!["btrfs", "subvolume", "create", dir],
        vec![
            "btrfs",
            "filesystem",
            "mkswapfile",
            "--size",
            &size,
            &sw.path,
        ],
        vec!["swapon", &sw.path],
    ];
    for step in &steps {
        crate::sys::sudo(step).map_err(|err| format!("{}: {}", step.join(" "), err))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::temp_dir;

    #[test]
    fn parse_proc_swaps_cases() {
        let input = "Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n\
            /swap/swapfile                          file\t\t16777212\t1744224\t\t-1\n\
            /dev/nvme0n1p3                          partition\t8388604\t0\t\t-2\n\
            /var/lib/with\\040space/swapfile         file\t\t1024\t\t0\t\t-3\n";
        let got = parse_proc_swaps(input);
        assert_eq!(got.len(), 2, "want 2 (partition excluded): {got:?}");
        assert_eq!(got[0].path, "/swap/swapfile");
        assert_eq!(got[0].size_kb, 16777212);
        assert_eq!(got[1].path, "/var/lib/with space/swapfile");
        assert_eq!(got[1].size_kb, 1024);
        assert!(parse_proc_swaps("Filename Type Size Used Priority\n").is_empty());
    }

    #[test]
    fn dir_only_contains_cases() {
        let dir = temp_dir("dir-only-contains");
        assert!(!dir_only_contains(&dir.to_string_lossy(), "swapfile"));
        std::fs::write(dir.join("swapfile"), "").unwrap();
        assert!(dir_only_contains(&dir.to_string_lossy(), "swapfile"));
        std::fs::write(dir.join("other"), "").unwrap();
        assert!(!dir_only_contains(&dir.to_string_lossy(), "swapfile"));
        assert!(!dir_only_contains("/nonexistent-redku-dir", "swapfile"));
    }
}
