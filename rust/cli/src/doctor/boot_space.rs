//! Boot partition headroom, mirroring
//! `doctor/reconcile_boot_space.go`: a rebuild needs room for two
//! of the largest image. Nothing here frees space safely on its
//! own — this names the wall and what to remove.

use super::limine::{limine_managed_boot, unmanaged_boot_result};

/// The state the plan needs: free bytes on /boot and the size of
/// the largest image already there.
#[derive(Debug, Default, Clone)]
struct BootImageSpace {
    free: u64,
    free_measured: bool,
    largest: u64,
    name: String,
    inaccessible: bool,
    permission_denied: bool,
    other_inspection_error: bool,
}

impl BootImageSpace {
    fn record_inspection_error(&mut self, err: &std::io::Error) {
        self.inaccessible = true;
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            self.permission_denied = true;
        } else {
            self.other_inspection_error = true;
        }
    }
}

/// Where a kernel image lands: the UKI directory, and /boot
/// itself for the vmlinuz + initramfs layout.
const BOOT_IMAGE_ROOTS: &[&str] = &["/boot/EFI/Linux", "/boot"];

/// Is this a kernel image (a UKI, or an initramfs beside its
/// vmlinuz)? The microcode image deliberately is not one.
fn boot_image_name(name: &str) -> bool {
    if name.ends_with(".efi") {
        return true;
    }
    name.ends_with(".img") && name.starts_with("initramfs-")
}

/// Free space on /boot plus the biggest kernel image on it. An
/// inaccessible path marks the state so the plan warns instead
/// of reporting false headroom or false success.
fn measure_boot_images(roots: &[&str], free_bytes: &dyn Fn(&str) -> (u64, bool)) -> BootImageSpace {
    let mut st = BootImageSpace::default();
    let (free, ok) = free_bytes("/boot");
    if ok {
        st.free = free;
        st.free_measured = true;
    }
    for dir in roots {
        let ents = match std::fs::read_dir(dir) {
            Ok(ents) => ents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                st.record_inspection_error(&err);
                continue;
            }
        };
        for entry in ents {
            let Ok(entry) = entry else { continue };
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_dir || !boot_image_name(&name) {
                continue;
            }
            match entry.metadata() {
                Ok(info) => {
                    let size = info.len();
                    if size > st.largest {
                        st.largest = size;
                        st.name = format!("{}/{name}", dir.trim_end_matches('/'));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => st.record_inspection_error(&err),
            }
        }
    }
    st
}

/// A rebuild writes one new image and copies the outgoing one to
/// the history directory, so room for two of the largest image
/// is the floor.
fn enough_boot_headroom(st: &BootImageSpace) -> bool {
    if st.largest == 0 {
        return true;
    }
    st.free >= 2 * st.largest
}

/// MiB up to a gibibyte, then GiB with one decimal.
pub(crate) fn human_size(n: u64) -> String {
    if n >= (1 << 30) {
        format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MiB", n >> 20)
    }
}

pub(crate) fn reconcile_boot_space(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let _ = check_only;
    if super::dnf_host(hooks) {
        return super::ok_res(redku_i18n::t(
            "Fedora uses GRUB; Redku's boot-image headroom check does not apply",
        ));
    }
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    if !(hooks.package_installed)("limine") {
        return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"));
    }
    let st = measure_boot_images(BOOT_IMAGE_ROOTS, &crate::sys::free_bytes);
    if st.inaccessible {
        return super::inspection_res(
            st.permission_denied && !st.other_inspection_error,
            redku_i18n::t("cannot inspect kernel images on /boot to verify headroom"),
        )
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    if !st.free_measured {
        return super::warn_res(redku_i18n::t(
            "cannot measure free space on /boot to verify headroom",
        ))
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    if st.largest == 0 {
        return super::ok_res(redku_i18n::t("no kernel images on /boot to size against"));
    }
    if enough_boot_headroom(&st) {
        return super::ok_res(redku_i18n::tf(
            "/boot has %s free, room for a %s image rebuild",
            &[&human_size(st.free), &human_size(st.largest)],
        ));
    }
    if super::xbps_host(hooks) {
        return super::warn_res(redku_i18n::tf(
            "/boot has only %s free but a kernel image is %s: the next kernel update cannot write the new dracut image, so the box can keep booting the old kernel",
            &[&human_size(st.free), &human_size(st.largest)],
        ))
        .with_fix(redku_i18n::t(
            "run `redku doctor`, then remove a kernel you do not boot (`sudo redku-host pkg remove <kernel>`) or lower MAX_SNAPSHOT_ENTRIES in /etc/default/limine",
        ));
    }
    super::warn_res(redku_i18n::tf(
        "/boot has only %s free but a kernel image is %s: the next kernel update builds its image and cannot copy it in, and pacman reports success anyway (the box then keeps booting the old kernel)",
        &[&human_size(st.free), &human_size(st.largest)],
    ))
    .with_fix(redku_i18n::t(
        "run `redku doctor` to trim the initramfs, then remove a kernel you do not boot (`pacman -Rns <kernel>`) or lower MAX_SNAPSHOT_ENTRIES in /etc/default/limine",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_image(dir: &std::path::Path, name: &str, size: usize) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), vec![0u8; size]).unwrap();
    }

    #[test]
    fn boot_image_name_cases() {
        assert!(boot_image_name("ryoku_linux.efi"));
        assert!(boot_image_name("initramfs-linux.img"));
        assert!(!boot_image_name("initramfs-linux-fallback.img.tmp"));
        assert!(!boot_image_name("intel-ucode.img"));
        assert!(!boot_image_name("vmlinuz-linux"));
    }

    #[test]
    fn enough_headroom_cases() {
        let st = BootImageSpace {
            free_measured: true,
            largest: 100,
            free: 200,
            ..Default::default()
        };
        assert!(enough_boot_headroom(&st));
        let st = BootImageSpace {
            free: 199,
            ..st.clone()
        };
        assert!(!enough_boot_headroom(&st));
        assert!(enough_boot_headroom(&BootImageSpace::default()));
    }

    #[test]
    fn human_size_cases() {
        assert_eq!(human_size(90 << 20), "90 MiB");
        assert_eq!(human_size((1 << 30) + (1 << 29)), "1.5 GiB");
        assert_eq!(human_size(2 << 30), "2.0 GiB");
    }

    #[test]
    fn measure_finds_largest_and_free() {
        let root = crate::sys::testenv::temp_dir("boot-space");
        write_image(&root, "small.efi", 10);
        write_image(&root, "initramfs-linux.img", 5000);
        write_image(&root, "readme.txt", 999_999);
        let roots = [root.to_string_lossy().into_owned()];
        let st = measure_boot_images(
            &roots.iter().map(String::as_str).collect::<Vec<_>>(),
            &|_| (1_000_000, true),
        );
        assert_eq!(st.largest, 5000);
        assert!(st.name.ends_with("initramfs-linux.img"), "{}", st.name);
        assert!(st.free_measured && st.free == 1_000_000);
        assert!(!st.inaccessible);
    }

    #[test]
    fn measure_missing_root_is_not_inaccessible() {
        let roots = ["/nonexistent/boot-images-xyz".to_string()];
        let st = measure_boot_images(
            &roots.iter().map(String::as_str).collect::<Vec<_>>(),
            &|_| (0, false),
        );
        assert!(!st.inaccessible && st.largest == 0 && !st.free_measured);
    }
}
