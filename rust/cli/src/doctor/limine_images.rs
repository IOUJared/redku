//! Limine per-kernel boot images, mirroring
//! `doctor/reconcile_limine_images.go`: each installed kernel
//! boots from its own image on the ESP. A stale or missing image
//! is rebuilt; an entry for a kernel the box no longer has is
//! pruned. An image left by an interrupted update boots, then
//! drops to an emergency shell after switch-root because its
//! module tree is gone.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use super::limine::{limine_managed_boot, unmanaged_boot_result, LiminePaths};
use super::limine_entries::limine_entry_image_path;
use super::limine_tree::{limine_depth, limine_node_name};

#[derive(Debug, Clone)]
struct InstalledKernel {
    version: String,
    vmlinuz: SystemTime,
}

/// One generated "//<name>" kernel entry and its image state.
#[derive(Debug, Clone, Default)]
struct LimineBootKernel {
    name: String,
    version: String,
    image: String,
    image_exists: bool,
    image_older: bool,
    image_inaccessible: bool,
    image_permission_denied: bool,
}

#[derive(Debug, Clone)]
struct IncompleteKernel {
    #[allow(dead_code)]
    dir: String,
    pkgbase: String,
    #[allow(dead_code)]
    reason: &'static str,
}

/// Maps pkgbase to module-tree version and vmlinuz mtime. Trees
/// with neither pkgbase nor vmlinuz are module-only leftovers.
/// Symlinks to directories are followed; broken links, non-ENOENT
/// inspection errors, or an unavailable modules directory are
/// returned as errors.
fn installed_kernel_versions(
    hooks: &super::Hooks,
    modules_dir: &str,
    read_file: &dyn Fn(&str) -> Result<Vec<u8>, std::io::Error>,
    stat: &dyn Fn(&str) -> Result<std::fs::Metadata, std::io::Error>,
) -> Result<(HashMap<String, InstalledKernel>, Vec<IncompleteKernel>), std::io::Error> {
    if super::xbps_host(hooks) {
        return Ok((installed_void_kernel_versions(modules_dir), Vec::new()));
    }
    let mut out: HashMap<String, InstalledKernel> = HashMap::new();
    let ents = std::fs::read_dir(modules_dir)?;
    let mut incomplete: Vec<IncompleteKernel> = Vec::new();
    for entry in ents {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let dir = std::path::Path::new(modules_dir).join(&name);
        let dir_str = dir.to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            let symlink = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
            if !symlink {
                continue;
            }
            let meta = stat(&dir_str)?;
            if !meta.is_dir() {
                continue;
            }
        }
        let pkgbase_path = dir.join("pkgbase");
        match read_file(&pkgbase_path.to_string_lossy()) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let vmlinuz = dir.join("vmlinuz");
                match stat(&vmlinuz.to_string_lossy()) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                    Ok(_) => incomplete.push(IncompleteKernel {
                        dir: name,
                        pkgbase: String::new(),
                        reason: "missing pkgbase",
                    }),
                }
                continue;
            }
            Err(err) => return Err(err),
            Ok(bytes) => {
                let kernel_name = String::from_utf8_lossy(&bytes).trim().to_string();
                if kernel_name.is_empty() || kernel_name.contains([' ', '\t', '\n', '\r', '/']) {
                    incomplete.push(IncompleteKernel {
                        dir: name,
                        pkgbase: String::new(),
                        reason: "empty pkgbase",
                    });
                    continue;
                }
                let vmlinuz = dir.join("vmlinuz");
                match stat(&vmlinuz.to_string_lossy()) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        incomplete.push(IncompleteKernel {
                            dir: name,
                            pkgbase: kernel_name,
                            reason: "missing vmlinuz",
                        });
                        continue;
                    }
                    Err(e) => return Err(e),
                    Ok(meta) => {
                        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                        out.insert(
                            kernel_name,
                            InstalledKernel {
                                version: name.clone(),
                                vmlinuz: mtime,
                            },
                        );
                    }
                }
            }
        }
    }
    Ok((out, incomplete))
}

fn installed_void_kernel_versions(modules_dir: &str) -> HashMap<String, InstalledKernel> {
    let mut out: HashMap<String, InstalledKernel> = HashMap::new();
    for entry in glob_dir(modules_dir, "*") {
        let version = entry.rsplit('/').next().unwrap_or(&entry).to_string();
        let Some(name) = void_kernel_entry_name(&version) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(format!("/boot/vmlinuz-{version}")) else {
            continue;
        };
        if let Some(previous) = out.get(&name) {
            if previous.version > version {
                continue;
            }
        }
        out.insert(
            name,
            InstalledKernel {
                version,
                vmlinuz: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            },
        );
    }
    out
}

fn void_kernel_entry_name(version: &str) -> Option<String> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() < 2 {
        return None;
    }
    let major = leading_digits(parts[0]);
    let minor = leading_digits(parts[1]);
    if major.is_empty() || minor.is_empty() {
        return None;
    }
    Some(format!("linux{major}.{minor}"))
}

fn leading_digits(value: &str) -> &str {
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    &value[..end]
}

fn glob_dir(dir: &str, _pattern: &str) -> Vec<String> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Reads the kernel entries directly under the OS directory,
/// skipping the Snapshots submenu.
fn gather_limine_boot_kernels(
    conf: &str,
    esp: &str,
    installed: &HashMap<String, InstalledKernel>,
    stat: &dyn Fn(&str) -> Result<std::fs::Metadata, std::io::Error>,
) -> Vec<LimineBootKernel> {
    fn flush(
        out: &mut Vec<LimineBootKernel>,
        cur: &mut Option<LimineBootKernel>,
        installed: &HashMap<String, InstalledKernel>,
        stat: &dyn Fn(&str) -> Result<std::fs::Metadata, std::io::Error>,
    ) {
        let Some(mut entry) = cur.take() else {
            return;
        };
        if !entry.image.is_empty() {
            match stat(&entry.image.clone()) {
                Ok(meta) => {
                    entry.image_exists = true;
                    if let Some(kernel) = installed.get(&entry.name) {
                        if let Ok(mtime) = meta.modified() {
                            if mtime < kernel.vmlinuz {
                                entry.image_older = true;
                            }
                        }
                    }
                }
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    entry.image_inaccessible = true;
                    entry.image_permission_denied =
                        err.kind() == std::io::ErrorKind::PermissionDenied;
                }
                Err(_) => {}
            }
        }
        out.push(entry);
    }

    let mut out = Vec::new();
    let mut current: Option<LimineBootKernel> = None;
    let mut in_dir = false;
    for line in conf.lines() {
        let t = line.trim_start_matches([' ', '\t']);
        if t.starts_with('/') {
            match limine_depth(t) {
                1 => {
                    flush(&mut out, &mut current, installed, stat);
                    in_dir = true;
                }
                2 => {
                    flush(&mut out, &mut current, installed, stat);
                    let name = limine_node_name(t);
                    if in_dir && !name.is_empty() && !name.eq_ignore_ascii_case("Snapshots") {
                        current = Some(LimineBootKernel {
                            name,
                            ..Default::default()
                        });
                    }
                }
                _ => flush(&mut out, &mut current, installed, stat),
            }
            continue;
        }
        let Some(entry) = current.as_mut() else {
            continue;
        };
        if let Some(version) = t.strip_prefix("comment: Kernel version: ") {
            entry.version = version.trim().to_string();
        } else {
            let image = limine_entry_image_path(t, esp);
            if !image.is_empty() {
                entry.image = image;
            }
        }
    }
    flush(&mut out, &mut current, installed, stat);
    out
}

/// stale: an installed kernel whose entry is missing, names
/// another version, or whose image is gone or older; stray: an
/// entry for a kernel that is not installed.
fn plan_limine_kernel_images(
    installed: &HashMap<String, InstalledKernel>,
    entries: &[LimineBootKernel],
) -> (Vec<String>, Vec<String>) {
    let mut seen: HashSet<&str> = HashSet::new();
    let (mut stale, mut stray) = (Vec::new(), Vec::new());
    for entry in entries {
        seen.insert(&entry.name);
        match installed.get(&entry.name) {
            None => stray.push(entry.name.clone()),
            Some(inst) => {
                if (!entry.version.is_empty() && entry.version != inst.version)
                    || (!entry.image.is_empty() && !entry.image_exists && !entry.image_inaccessible)
                    || entry.image_older
                {
                    stale.push(entry.name.clone());
                }
            }
        }
    }
    for name in installed.keys() {
        if !seen.contains(name.as_str()) {
            stale.push(name.clone());
        }
    }
    stale.sort();
    stray.sort();
    (stale, stray)
}

fn incomplete_entry_names(
    incomplete: &[IncompleteKernel],
    entries: &[LimineBootKernel],
) -> Vec<String> {
    let mut by_name: HashSet<&str> = incomplete
        .iter()
        .filter(|k| !k.pkgbase.is_empty())
        .map(|k| k.pkgbase.as_str())
        .collect();
    let mut names = Vec::new();
    for entry in entries {
        if by_name.remove(entry.name.as_str()) {
            names.push(entry.name.clone());
        }
    }
    names.sort();
    names
}

fn remove_root_files(paths: &[String]) -> Result<(), String> {
    let mut argv: Vec<&str> = vec!["rm", "-f"];
    argv.extend(paths.iter().map(String::as_str));
    crate::sys::sudo(&argv)
}

/// Removes the images of kernels the box no longer has and
/// regenerates the menu so their entries drop out.
fn prune_limine_stray_images(hooks: &super::Hooks, names: &[String]) -> Result<(), String> {
    if super::xbps_host(hooks) {
        const HOOK: &str = "/etc/kernel.d/post-install/50-redku-limine";
        if !crate::sys::exists(HOOK) {
            return Err(redku_i18n::t("Void Limine kernel hook is missing").to_string());
        }
        return crate::sys::sudo(&[HOOK]);
    }
    let want: HashSet<&str> = names.iter().map(String::as_str).collect();
    let mut victims: Vec<String> = Vec::new();
    for path in glob_dir("/boot/EFI/Linux", "*.efi") {
        if !path.ends_with(".efi") {
            continue;
        }
        let base = path.rsplit('/').next().unwrap_or(&path);
        let base = base.strip_suffix(".efi").unwrap_or(base);
        if let Some(idx) = base.find('_') {
            if want.contains(&base[idx + 1..]) {
                victims.push(path);
            }
        }
    }
    for path in glob_dir("/boot", "initramfs-*.img") {
        let base = path.rsplit('/').next().unwrap_or(&path);
        let Some(name) = base
            .strip_prefix("initramfs-")
            .and_then(|b| b.strip_suffix(".img"))
            .map(str::to_string)
        else {
            continue;
        };
        if want.contains(name.as_str()) {
            victims.push(path);
            let kernel = format!("/boot/vmlinuz-{name}");
            if crate::sys::exists(&kernel) {
                victims.push(kernel);
            }
        }
    }
    if !victims.is_empty() {
        remove_root_files(&victims)?;
    }
    if crate::sys::has("limine-update") {
        return crate::sys::sudo(&["limine-update"]);
    }
    Ok(())
}

pub(crate) fn reconcile_limine_kernel_images(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !limine_managed_boot(hooks) {
        return unmanaged_boot_result(hooks);
    }
    let paths = LiminePaths::new(hooks);
    reconcile_limine_kernel_images_with(check_only, hooks, &paths)
}

fn reconcile_limine_kernel_images_with(
    check_only: bool,
    hooks: &super::Hooks,
    paths: &LiminePaths,
) -> super::RecResult {
    if !(hooks.package_installed)("limine") {
        return super::ok_res(redku_i18n::t("not a limine-managed boot on this box"));
    }
    let conf = match std::fs::read_to_string(&paths.esp_conf) {
        Ok(conf) => conf,
        Err(_) => {
            return super::note_res(redku_i18n::tf(
                "no readable %s; the layout reconciler owns that",
                &[&paths.esp_conf],
            ))
        }
    };
    let read_file = |p: &str| std::fs::read(p);
    let stat = |p: &str| std::fs::metadata(p);
    let (installed, incomplete) =
        match installed_kernel_versions(hooks, "/usr/lib/modules", &read_file, &stat) {
            Ok(pair) => pair,
            Err(err) => {
                return super::inspection_res(
                    err.kind() == std::io::ErrorKind::PermissionDenied,
                    redku_i18n::tf(
                        "cannot inspect installed kernel metadata: %v",
                        &[&err.to_string()],
                    ),
                )
                .with_fix(redku_i18n::t("sudo redku doctor --check"));
            }
        };
    let entries = gather_limine_boot_kernels(&conf, "/boot", &installed, &stat);
    if entries.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no tool-generated kernel entries yet; the boot tree reconciler owns that",
        ));
    }
    let blocked = incomplete_entry_names(&incomplete, &entries);
    if installed.is_empty() && blocked.is_empty() {
        return super::ok_res(redku_i18n::t("no installed kernels to check"));
    }
    let mut inaccessible: Vec<String> = Vec::new();
    let mut permission_only = true;
    for entry in &entries {
        if entry.image_inaccessible {
            inaccessible.push(entry.name.clone());
            permission_only = permission_only && entry.image_permission_denied;
        }
    }
    if !inaccessible.is_empty() {
        return super::inspection_res(
            permission_only,
            redku_i18n::tf(
                "cannot inspect kernel boot images on /boot to verify versions: %s",
                &[&inaccessible.join(", ")],
            ),
        )
        .with_fix(redku_i18n::t("sudo redku doctor --check"));
    }
    let (mut stale, mut stray) = plan_limine_kernel_images(&installed, &entries);
    let blocked_set: HashSet<&str> = blocked.iter().map(String::as_str).collect();
    stale.retain(|name| !blocked_set.contains(name.as_str()));
    stray.retain(|name| !blocked_set.contains(name.as_str()));
    let blocked_problem = if blocked.is_empty() {
        String::new()
    } else {
        redku_i18n::tf(
            "cannot verify installed kernel metadata for %s; its module tree is incomplete",
            &[&blocked.join(", ")],
        )
    };
    if stale.is_empty() && stray.is_empty() {
        if !blocked_problem.is_empty() {
            return super::warn_res(blocked_problem)
                .with_fix(redku_i18n::t("sudo redku doctor --check"));
        }
        return super::ok_res(redku_i18n::t(
            "every installed kernel has a current boot image",
        ));
    }
    if check_only {
        let mut parts: Vec<String> = Vec::new();
        if !blocked_problem.is_empty() {
            parts.push(blocked_problem.clone());
        }
        if !stale.is_empty() {
            parts.push(redku_i18n::tf(
                "boot image missing, older than its kernel, or built for a version no longer installed: %s (boots into an emergency shell)",
                &[&stale.join(", ")],
            ));
        }
        if !stray.is_empty() {
            parts.push(redku_i18n::tf(
                "boot entry for a kernel that is not installed: %s (a dead menu item)",
                &[&stray.join(", ")],
            ));
        }
        let remedy =
            redku_i18n::t("redku doctor rebuilds the stale image(s) and prunes the stray entry");
        let detail = parts.join("; ");
        return if blocked_problem.is_empty() {
            super::would_res(detail).with_fix(remedy)
        } else {
            super::warn_res(detail).with_fix(remedy)
        };
    }

    let mut done: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    if !blocked_problem.is_empty() {
        problems.push(blocked_problem);
    }
    if !stale.is_empty() {
        if let Err(err) = super::nvidia_modeset::rebuild_initramfs(hooks) {
            return super::fail_res(redku_i18n::tf(
                "kernel boot image stale for %s but the rebuild failed: %v",
                &[&stale.join(", "), &err],
            ))
            .with_fix(super::nvidia_modeset::nvidia_initramfs_advice(hooks));
        }
        done.push(redku_i18n::tf(
            "rebuilt the boot image for %s to match the installed kernel",
            &[&stale.join(", ")],
        ));
    }
    if !stray.is_empty() {
        match prune_limine_stray_images(hooks, &stray) {
            Err(err) => problems.push(redku_i18n::tf(
                "could not prune the stray entry for %s: %v",
                &[&stray.join(", "), &err],
            )),
            Ok(()) => done.push(redku_i18n::tf(
                "pruned the stray boot entry for %s (kernel not installed)",
                &[&stray.join(", ")],
            )),
        }
    }
    if !problems.is_empty() {
        done.extend(problems);
        return super::warn_res(done.join("; "))
            .with_fix(redku_i18n::t("check the ESP and rerun redku doctor"));
    }
    super::fixed_res(done.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(pairs: &[(&str, &str)]) -> HashMap<String, InstalledKernel> {
        pairs
            .iter()
            .map(|(name, version)| {
                (
                    name.to_string(),
                    InstalledKernel {
                        version: version.to_string(),
                        vmlinuz: SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn plan_kernel_images_cases() {
        let installed = installed(&[("linux", "6.9.1-arch1-1"), ("linux-lts", "6.6.1-1")]);
        let entry = |name: &str, version: &str, exists: bool, older: bool| LimineBootKernel {
            name: name.to_string(),
            version: version.to_string(),
            image: "/boot/x.efi".to_string(),
            image_exists: exists,
            image_older: older,
            ..Default::default()
        };
        // Healthy + missing entry for lts is stale.
        let entries = vec![entry("linux", "6.9.1-arch1-1", true, false)];
        let (stale, stray) = plan_limine_kernel_images(&installed, &entries);
        assert_eq!(stale, vec!["linux-lts"]);
        assert!(stray.is_empty());

        // Wrong version comment, missing image, older image: all stale.
        let entries = vec![
            entry("linux", "6.8.0", true, false),
            entry("linux-lts", "6.6.1-1", false, false),
        ];
        let (stale, _) = plan_limine_kernel_images(&installed, &entries);
        assert_eq!(stale, vec!["linux", "linux-lts"]);

        // Unknown kernel entry: stray.
        let entries = vec![entry("linux-zen", "6.9-zen", true, false)];
        let (stale, stray) = plan_limine_kernel_images(&installed, &entries);
        assert_eq!(stray, vec!["linux-zen"]);
        assert_eq!(stale.len(), 2);
    }

    #[test]
    fn gather_kernels_skips_snapshots_and_reads_versions() {
        let conf = "/+Redku\n    //linux\n        comment: Kernel version: 6.9.1-arch1-1\n        path: boot():/EFI/Linux/linux.efi\n    //Snapshots\n        path: boot():/EFI/Linux/snap.efi\n    //linux-lts\n        module_path: boot():/initramfs-linux-lts.img\n";
        let entries = gather_limine_boot_kernels(conf, "/boot", &HashMap::new(), &|p: &str| {
            std::fs::metadata(p)
        });
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0].name, "linux");
        assert_eq!(entries[0].version, "6.9.1-arch1-1");
        assert_eq!(entries[0].image, "/boot/EFI/Linux/linux.efi");
        assert_eq!(entries[1].image, "/boot/initramfs-linux-lts.img");
    }

    #[test]
    fn void_kernel_entry_names() {
        assert_eq!(
            void_kernel_entry_name("6.9.7_1"),
            Some("linux6.9".to_string())
        );
        assert_eq!(
            void_kernel_entry_name("6.12"),
            Some("linux6.12".to_string())
        );
        assert_eq!(void_kernel_entry_name("bogus"), None);
        assert_eq!(leading_digits("12abc"), "12");
    }

    #[test]
    fn incomplete_blocks_only_matching_entry() {
        let incomplete = vec![IncompleteKernel {
            dir: "6.9.1".into(),
            pkgbase: "linux".into(),
            reason: "missing vmlinuz",
        }];
        let entries = vec![
            LimineBootKernel {
                name: "linux".into(),
                ..Default::default()
            },
            LimineBootKernel {
                name: "linux-lts".into(),
                ..Default::default()
            },
        ];
        assert_eq!(incomplete_entry_names(&incomplete, &entries), vec!["linux"]);
    }
}
