//! Clearing Limine's remembered menu selection from efivars, mirroring
//! `ryoku/cli/internal/limineefi` (`remembered.go`).

use std::fs;
use std::path::PathBuf;

/// Where Limine's EFI variables live.
pub const EFI_VARS_DIR: &str = "/sys/firmware/efi/efivars";

// limine 12.9.5 moved it from vendor guid 513ee0d0 to 03884334; older menus
// still hold the old one
const LAST_BOOTED_ENTRY_GLOB: &str = "LimineLastBootedEntry-*";

const FS_IMMUTABLE_FLAG: i32 = 0x10;

fn last_booted_entry_paths(efivars_dir: &str) -> Vec<PathBuf> {
    let prefix = LAST_BOOTED_ENTRY_GLOB.trim_end_matches('*');
    let Ok(entries) = fs::read_dir(efivars_dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// Removes Limine's remembered menu selection. efivarfs commonly marks
/// variables immutable, so callers must run this as root.
pub fn clear_last_booted_entry(efivars_dir: &str) -> Result<(), String> {
    for path in last_booted_entry_paths(efivars_dir) {
        clear_variable(&path)?;
    }
    Ok(())
}

fn clear_variable(path: &PathBuf) -> Result<(), String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.to_string()),
    };
    use std::os::unix::io::AsRawFd as _;
    let fd = file.as_raw_fd();
    let mut flags: libc::c_int = 0;
    // SAFETY: fd is a live file descriptor; flags is a valid c_int slot.
    let get_rc = unsafe { libc::ioctl(fd, libc::FS_IOC_GETFLAGS, &mut flags) };
    let mut ioctl_err: Option<String> = None;
    if get_rc == -1 {
        ioctl_err = Some(std::io::Error::last_os_error().to_string());
    } else if flags & FS_IMMUTABLE_FLAG != 0 {
        let cleared = flags & !FS_IMMUTABLE_FLAG;
        // SAFETY: SETFLAGS takes an int* pointing at the new flags.
        let set_rc = unsafe { libc::ioctl(fd, libc::FS_IOC_SETFLAGS, &cleared) };
        if set_rc == -1 {
            ioctl_err = Some(std::io::Error::last_os_error().to_string());
        }
    }
    drop(file);
    if let Some(err) = ioctl_err {
        return Err(redku_i18n::tf(
            "clear Limine remembered-entry attributes: %v",
            &[&err],
        ));
    }
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(redku_i18n::tf(
                "clear Limine remembered entry: %v",
                &[&err.to_string()],
            ));
        }
    }
    Ok(())
}

/// The regular-user path: `chattr -i` clears the immutable flag inside the
/// privileged process before `rm` removes the root-owned EFI variable.
pub fn clear_last_booted_entry_with_sudo(
    efivars_dir: &str,
    sudo: &dyn Fn(&[&str]) -> Result<(), String>,
) -> Result<(), String> {
    for path in last_booted_entry_paths(efivars_dir) {
        let path_str = path.to_string_lossy().into_owned();
        sudo(&["chattr", "-i", &path_str]).map_err(|err| {
            redku_i18n::tf("clear Limine remembered-entry attributes: %v", &[&err])
        })?;
        sudo(&["rm", "-f", &path_str])
            .map_err(|err| redku_i18n::tf("clear Limine remembered entry: %v", &[&err]))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use super::*;
    use crate::sys::testenv::temp_dir;

    const OLD_GUID_ENTRY: &str = "LimineLastBootedEntry-513ee0d0-6e43-cb05-b272-f146a2fcb88a";
    const NEW_GUID_ENTRY: &str = "LimineLastBootedEntry-03884334-1756-4978-9c8c-86fb8998b4ea";
    const UNRELATED_VAR: &str = "SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";

    fn fake_efi_vars(present: &[&str]) -> PathBuf {
        let dir = temp_dir("efivars");
        let mut names = vec![UNRELATED_VAR];
        names.extend_from_slice(present);
        for name in names {
            std::fs::write(dir.join(name), b"Redku Linux").unwrap();
        }
        dir
    }

    fn assert_only_unrelated_left(dir: &PathBuf) {
        let mut left: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, [UNRELATED_VAR]);
    }

    const LAYOUTS: &[&[&str]] = &[
        &[OLD_GUID_ENTRY],
        &[NEW_GUID_ENTRY],
        &[OLD_GUID_ENTRY, NEW_GUID_ENTRY],
        &[],
    ];

    #[test]
    fn clear_last_booted_entry_removes_every_guid() {
        for present in LAYOUTS {
            let dir = fake_efi_vars(present);
            clear_last_booted_entry(&dir.to_string_lossy()).unwrap();
            assert_only_unrelated_left(&dir);
        }
    }

    #[test]
    fn clear_last_booted_entry_with_sudo_removes_every_guid() {
        for present in LAYOUTS {
            let dir = fake_efi_vars(present);
            let commands: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
            let recorded = commands.clone();
            let sudo = move |args: &[&str]| -> Result<(), String> {
                recorded.borrow_mut().push(args.join(" "));
                if args[0] == "rm" {
                    std::fs::remove_file(args[args.len() - 1]).map_err(|e| e.to_string())?;
                }
                Ok(())
            };
            clear_last_booted_entry_with_sudo(&dir.to_string_lossy(), &sudo).unwrap();
            assert_only_unrelated_left(&dir);

            let mut want: Vec<String> = Vec::new();
            for name in *present {
                let path = dir.join(name).to_string_lossy().into_owned();
                want.push(format!("chattr -i {path}"));
                want.push(format!("rm -f {path}"));
            }
            let mut got = commands.borrow().clone();
            let mut want_sorted = want.clone();
            want_sorted.sort();
            got.sort();
            assert_eq!(got, want_sorted);

            let commands = commands.borrow();
            for pair in commands.chunks(2) {
                assert!(
                    pair[0].starts_with("chattr -i ")
                        && pair[1] == format!("rm -f {}", &pair[0]["chattr -i ".len()..]),
                    "privileged commands = {commands:?}, want immutable flag cleared before each removal"
                );
            }
        }
    }
}
