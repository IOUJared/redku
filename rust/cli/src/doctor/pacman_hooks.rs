//! Installer pacman hook masks, mirroring
//! `doctor/reconcile_pacman_hooks.go`: the installer temporarily
//! masks its own packaged hooks (symlink to /dev/null, or parked
//! as .redku-off) while it runs; doctor restores them afterwards
//! and rebuilds stale boot images through the kernel-images
//! reconciler.

use std::path::PathBuf;

const HOOK_NAMES: &[&str] = &[
    "05-snap-pac-pre.hook",
    "80-limine-efi-deploy.hook",
    "zz-snap-pac-post.hook",
    "60-mkinitcpio-remove.hook",
    "90-mkinitcpio-install.hook",
];
const HOOKS_DIR: &str = "/etc/pacman.d/hooks";

#[derive(Debug, Clone)]
struct HookArtifact {
    name: String,
    path: String,
    present: bool,
    masked: bool,
    parked: bool,
}

/// Does this cmdline belong to the installer (argv[0] or argv[1]
/// of a shell launch)?
fn installer_command(cmdline: &[u8]) -> bool {
    for arg in cmdline.split(|b| *b == 0).take(2) {
        let base = arg.rsplit(|b| *b == b'/').next().unwrap_or(arg);
        if base == b"redku-install" {
            return true;
        }
    }
    false
}

/// Is a redku-install process running right now?
fn installer_pacman_hooks_in_use() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let cmdline_path = entry.path().join("cmdline");
        if let Ok(cmdline) = std::fs::read(&cmdline_path) {
            if installer_command(&cmdline) {
                return true;
            }
        }
    }
    false
}

fn hook_artifacts_in(dir: &std::path::Path) -> Vec<HookArtifact> {
    let mut out = Vec::new();
    for name in HOOK_NAMES {
        let path = dir.join(name);
        let present = path.symlink_metadata().is_ok();
        let masked = std::fs::read_link(&path)
            .is_ok_and(|target| target == std::path::Path::new("/dev/null"));
        let parked = dir
            .join(format!("{name}.redku-off"))
            .symlink_metadata()
            .is_ok();
        if masked || parked {
            out.push(HookArtifact {
                name: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                present,
                masked,
                parked,
            });
        }
    }
    out
}

/// Restores one artifact through the given ops (Go's restore +
/// remove seam vars).
fn restore_hook(
    artifact: &HookArtifact,
    restore: &dyn Fn(&str, &str) -> Result<(), String>,
    remove: &dyn Fn(&[String]) -> Result<(), String>,
) -> Result<(), String> {
    let parked = format!("{}.redku-off", artifact.path);
    match (artifact.parked, artifact.masked, artifact.present) {
        (true, true, _) | (true, _, false) => restore(&parked, &artifact.path),
        (true, false, true) => remove(&[parked]),
        (false, true, _) => remove(std::slice::from_ref(&artifact.path)),
        _ => Ok(()),
    }
}

fn remove_root_files(paths: &[String]) -> Result<(), String> {
    let mut argv: Vec<&str> = vec!["rm", "-f"];
    argv.extend(paths.iter().map(String::as_str));
    crate::sys::sudo(&argv)
}

pub(crate) fn reconcile_installer_pacman_hooks(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !super::has_pacman(hooks) {
        return super::ok_res(redku_i18n::t("this host does not use pacman hooks"));
    }
    let dir = PathBuf::from(HOOKS_DIR);
    reconcile_installer_pacman_hooks_with(
        check_only,
        hooks,
        &dir,
        &installer_pacman_hooks_in_use,
        &|from: &str, to: &str| crate::sys::sudo(&["mv", "-f", "--", from, to]),
        &remove_root_files,
    )
}

fn reconcile_installer_pacman_hooks_with(
    check_only: bool,
    hooks: &super::Hooks,
    dir: &std::path::Path,
    in_use: &dyn Fn() -> bool,
    restore: &dyn Fn(&str, &str) -> Result<(), String>,
    remove: &dyn Fn(&[String]) -> Result<(), String>,
) -> super::RecResult {
    let artifacts = hook_artifacts_in(dir);
    if artifacts.is_empty() {
        return super::ok_res(redku_i18n::t("installer pacman hook overrides are absent"));
    }
    let names = artifacts
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if in_use() {
        return super::note_res(redku_i18n::tf(
            "the installer is still using temporary pacman hook overrides: %s",
            &[&names],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "temporary installer masks still disable kernel, bootloader, or snapshot hooks: %s",
            &[&names],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor restores the packaged hooks and rebuilds stale boot images",
        ));
    }
    for artifact in &artifacts {
        if let Err(err) = restore_hook(artifact, restore, remove) {
            return super::fail_res(redku_i18n::tf(
                "could not restore pacman hook %s: %v",
                &[&artifact.name, &err],
            ))
            .with_fix(redku_i18n::t(
                "remove its /dev/null mask and .redku-off file, then rerun redku doctor",
            ));
        }
    }
    let left = hook_artifacts_in(dir);
    if !left.is_empty() {
        let left_names = left
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return super::fail_res(redku_i18n::tf(
            "temporary installer hook overrides remain after repair: %s",
            &[&left_names],
        ));
    }

    let detail = redku_i18n::tf(
        "restored pacman hooks disabled by the installer: %s",
        &[&names],
    );
    let boot = super::limine_images::reconcile_limine_kernel_images(false, hooks);
    match boot.status {
        super::RecStatus::Fixed => super::fixed_res(format!("{}; {}", detail, boot.detail)),
        super::RecStatus::Warn | super::RecStatus::Failed => super::RecResult {
            status: boot.status,
            detail: format!("{detail}; {}", boot.detail),
            remedy: boot.remedy,
        },
        _ => super::fixed_res(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;

    #[test]
    fn installer_command_recognizes_direct_and_shell_launches() {
        // Direct: argv[0] is redku-install.
        assert!(installer_command(b"redku-install\x00--flag\x00"));
        assert!(installer_command(b"/usr/bin/redku-install\x00"));
        // Shell: argv[1] is the script.
        assert!(installer_command(b"sh\x00/usr/lib/redku-install\x00"));
        assert!(installer_command(b"bash\x00redku-install\x00"));
        // Unrelated processes.
        assert!(!installer_command(b"redku-desktop\x00"));
        assert!(!installer_command(b"sh\x00echo redku-install\x00"));
        assert!(!installer_command(b""));
    }

    #[allow(clippy::type_complexity)]
    fn ops() -> (
        impl Fn(&str, &str) -> Result<(), String>,
        impl Fn(&[String]) -> Result<(), String>,
        std::rc::Rc<RefCell<Vec<String>>>,
    ) {
        let calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let restore = move |from: &str, to: &str| -> Result<(), String> {
            recorded.borrow_mut().push(format!("mv {from} {to}"));
            std::fs::rename(from, to).map_err(|e| e.to_string())
        };
        let recorded2 = calls.clone();
        let remove = move |paths: &[String]| -> Result<(), String> {
            recorded2
                .borrow_mut()
                .push(format!("rm {}", paths.join(" ")));
            for p in paths {
                let _ = std::fs::remove_file(p);
            }
            Ok(())
        };
        (restore, remove, calls)
    }

    #[test]
    fn restores_every_artifact() {
        let dir = crate::sys::testenv::temp_dir("pacman-hooks");
        // Masked by symlink to /dev/null.
        symlink("/dev/null", dir.join("05-snap-pac-pre.hook")).unwrap();
        // Parked beside a present (real) file: park goes, file stays.
        std::fs::write(dir.join("80-limine-efi-deploy.hook"), "real").unwrap();
        std::fs::write(dir.join("80-limine-efi-deploy.hook.redku-off"), "real").unwrap();
        // Parked with no live file: moved back.
        std::fs::write(dir.join("zz-snap-pac-post.hook.redku-off"), "parked").unwrap();

        let hooks = super::super::Hooks::default();
        let (restore, remove, calls) = ops();
        let result = reconcile_installer_pacman_hooks_with(
            false,
            &hooks,
            &dir,
            &|| false,
            &restore,
            &remove,
        );
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(result.detail.contains("05-snap-pac-pre.hook"), "{result:?}");
        assert!(
            !dir.join("05-snap-pac-pre.hook").exists() || {
                // symlink target check: the mask is gone (file may be recreated by restore? no: removed)
                std::fs::read_link(dir.join("05-snap-pac-pre.hook"))
                    .map(|t| t != std::path::Path::new("/dev/null"))
                    .unwrap_or(true)
            }
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("80-limine-efi-deploy.hook")).unwrap(),
            "real"
        );
        assert!(!dir.join("80-limine-efi-deploy.hook.redku-off").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("zz-snap-pac-post.hook")).unwrap(),
            "parked"
        );
        let _ = calls.borrow();
    }

    #[test]
    fn check_and_install_guards() {
        let dir = crate::sys::testenv::temp_dir("pacman-hooks-guards");
        symlink("/dev/null", dir.join("60-mkinitcpio-remove.hook")).unwrap();
        let hooks = super::super::Hooks::default();
        let (restore, remove, _calls) = ops();

        // Installer still running: note, nothing touched.
        let result =
            reconcile_installer_pacman_hooks_with(false, &hooks, &dir, &|| true, &restore, &remove);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");
        assert!(dir.join("60-mkinitcpio-remove.hook").exists());

        // Check-only: would-fix, nothing touched.
        let result =
            reconcile_installer_pacman_hooks_with(true, &hooks, &dir, &|| false, &restore, &remove);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(dir.join("60-mkinitcpio-remove.hook").exists());
    }
}
