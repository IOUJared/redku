//! GRUB snapshot-menu paths and entry ids shared by the boot guard,
//! mirroring the path helpers of `ryoku/cli/internal/updater/bootmenu.go`.
//! The `boot-menu` command itself lands with its own slice.

use std::fs;
use std::path::PathBuf;

/// The GRUB menu id holding the snapshot look entries.
pub const SNAPSHOT_MENU_ID: &str = "redku-snapshots";

/// The generated GRUB snapshot menu file under `boot_dir`.
pub fn snapshot_menu_cfg(boot_dir: &str) -> String {
    PathBuf::from(boot_dir)
        .join("grub2")
        .join("redku-snapshots.cfg")
        .to_string_lossy()
        .into_owned()
}

/// The GRUB id of a snapshot's look entry; `grub2-reboot` takes it as
/// "<menu>><entry>".
pub fn snapshot_entry_id(num: &str) -> String {
    format!("{SNAPSHOT_MENU_ID}>redku-snapshot-{num}")
}

/// The file's contents, or "" when it cannot be read.
pub fn read_text(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}
