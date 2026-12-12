//! The alongside UEFI boot entry watch, mirroring
//! `doctor/reconcile_alongside.go`: warn when an alongside box
//! has lost the NVRAM entry that boots the stage-1 hop. Warn-only:
//! re-registering NVRAM reorders the firmware boot menu.

use super::limine::{efibootmgr_verbose, is_hex4, limine_managed_boot, unmanaged_boot_result};

const ALONGSIDE_HOP_PATH: &str = "/efi/EFI/redku/limine.conf";
const ALONGSIDE_LOADER_PATH: &str = "\\EFI\\redku\\BOOTX64.EFI";

/// An alongside box has the shared ESP mounted at /efi AND our
/// stage-1 hop present on it. Both must hold.
fn is_alongside_system(fstab: &str, hop_present: bool) -> bool {
    hop_present && fstab_has_mount(fstab, "/efi")
}

/// Is there an uncommented fstab line whose mount point (field 2)
/// is exactly `mp`?
fn fstab_has_mount(fstab: &str, mp: &str) -> bool {
    for line in fstab.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = t.split_whitespace().collect();
        if fields.len() >= 2 && fields[1] == mp {
            return true;
        }
    }
    false
}

/// Does any active NVRAM entry load our stage-1 hop? Matching the
/// LOADER PATH, not the label, disambiguates from a whole-disk
/// entry. Pure, so the watch is testable with fixture output.
fn has_alongside_boot_entry(efibootmgr: &str) -> bool {
    let needle = ALONGSIDE_LOADER_PATH.to_lowercase();
    for line in efibootmgr.lines() {
        if line.len() < 9
            || !line.starts_with("Boot")
            || !is_hex4(&line[4..8])
            || !line[8..].starts_with('*')
        {
            continue;
        }
        if line.to_lowercase().contains(&needle) {
            return true;
        }
    }
    false
}

pub(crate) fn reconcile_alongside_boot_entry(
    _check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    if !is_alongside_system(
        &super::report::read_file_safe("/etc/fstab"),
        crate::sys::exists(ALONGSIDE_HOP_PATH),
    ) {
        return super::ok_res(redku_i18n::t(
            "not an alongside install (no shared ESP at /efi with our stage-1 hop)",
        ));
    }
    if !crate::sys::has("efibootmgr") {
        return super::ok_res(redku_i18n::t("no efibootmgr to inspect the UEFI boot menu"));
    }
    let out = efibootmgr_verbose();
    if out.is_empty() {
        return super::ok_res(redku_i18n::t("no UEFI boot entries to check"));
    }
    if has_alongside_boot_entry(&out) {
        return super::ok_res(redku_i18n::t(
            "alongside UEFI boot entry present (loads \\EFI\\redku\\BOOTX64.EFI)",
        ));
    }
    super::warn_res(redku_i18n::t(
        "the alongside 'Redku' UEFI boot entry (\\EFI\\redku\\BOOTX64.EFI on the shared ESP) is missing; some firmware drops NVRAM entries across updates, so the machine now boots only via the removable EFI/BOOT fallback, if at all",
    ))
    .with_fix(redku_i18n::t(
        "sudo efibootmgr --create --disk <shared-ESP disk> --part <shared-ESP part> --label Redku --loader '\\EFI\\redku\\BOOTX64.EFI' --unicode",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alongside_detection() {
        let fstab =
            "UUID=x / ext4 defaults 0 1\nUUID=y /efi vfat defaults 0 2\n#UUID=z /efi vfat\n";
        assert!(is_alongside_system(fstab, true));
        assert!(!is_alongside_system(fstab, false));
        assert!(!is_alongside_system("UUID=x / ext4 defaults 0 1\n", true));
    }

    #[test]
    fn alongside_entry_matching() {
        let present = "Boot0001* Redku\tHD(1)/File(\\EFI\\redku\\BOOTX64.efi)\n";
        assert!(has_alongside_boot_entry(present));
        // Inactive (no star) does not count.
        assert!(!has_alongside_boot_entry(
            "Boot0001  Redku\tHD(1)/File(\\EFI\\redku\\BOOTX64.efi)\n"
        ));
        assert!(!has_alongside_boot_entry(
            "Boot0001* Windows Boot Manager\n"
        ));
        assert!(has_alongside_boot_entry(
            "Boot000A* Redku\tHD(1)/File(\\efi\\REDKU\\bootx64.EFI)\n"
        ));
    }
}
