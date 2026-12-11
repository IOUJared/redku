//! The initramfs rebuild verb, mirroring `ryoku/cli/internal/host/initramfs.go`
//! (`Initramfs`, `initramfsMissing`, `xbpsKernelPackages`). A non-root caller
//! re-invokes the verb through `pkexec`; a root caller rebuilds through the
//! package manager's backend (mkinitcpio or limine on Arch, dracut on Fedora,
//! xbps-reconfigure per kernel on Void).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::app::{command_exit, App};
use crate::detect::{detect_package_manager, PackageManager};
use crate::exit::{EXIT_ABSENT, EXIT_OK, EXIT_USAGE};

/// The `initramfs` verb body, mirroring Go's `Initramfs` (which receives
/// `["rebuild"]`). Kept separate from the dispatch entry so `keymap apply`
/// can call it with the same sub-args Go passes.
pub fn initramfs(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 || args[0] != "rebuild" {
        return EXIT_USAGE;
    }
    if app.uid() != 0 {
        return command_exit(&app.run("pkexec", &["redku-host", "initramfs", "rebuild"]));
    }
    let manager = match detect_package_manager(app) {
        Ok(manager) => manager,
        Err(err) => return app.failf("%v", &[&err]),
    };
    match manager {
        PackageManager::Pacman => {
            // the bare mkinitcpio can be limine-mkinitcpio-hook's
            // /usr/local/bin wrapper, which builds nothing on a UKI box and
            // then asks [Y/n]
            if app.look_path("limine-mkinitcpio") {
                return command_exit(&app.run("limine-mkinitcpio", &[]));
            }
            if !app.look_path("mkinitcpio") {
                return initramfs_missing(app, "mkinitcpio");
            }
            command_exit(&app.run("/usr/bin/mkinitcpio", &["-P"]))
        }
        PackageManager::DNF => {
            if !app.look_path("dracut") {
                return initramfs_missing(app, "dracut");
            }
            command_exit(&app.run("dracut", &["--regenerate-all", "--force"]))
        }
        PackageManager::XBPS => {
            if !app.look_path("xbps-query") || !app.look_path("xbps-reconfigure") {
                return initramfs_missing(app, "xbps-reconfigure");
            }
            let result = app.query("xbps-query", &["-l"]);
            if result.code != EXIT_OK {
                return command_exit(&result);
            }
            let kernels = xbps_kernel_packages(&result.output);
            if kernels.is_empty() {
                app.write_stderr_line(redku_i18n::t(
                    "no installed Void kernel series was found for the initramfs rebuild",
                ));
                return EXIT_ABSENT;
            }
            for kernel in kernels {
                let result = app.run("xbps-reconfigure", &["-f", &kernel]);
                if result.code != EXIT_OK {
                    return command_exit(&result);
                }
            }
            EXIT_OK
        }
    }
}

/// The `initramfs` dispatch entry: strips the verb, exactly as Go's `Execute`
/// passes `args[1:]` to `Initramfs`.
pub fn initramfs_verb(app: &mut App, args: &[String]) -> i32 {
    initramfs(app, &args[1..])
}

/// Prints `tool is not installed` to stderr and returns exit 4, mirroring
/// `initramfsMissing`.
fn initramfs_missing(app: &mut App, tool: &str) -> i32 {
    app.write_stderr_line(&format!("{tool} is not installed"));
    EXIT_ABSENT
}

/// The installed Void kernel series named by `xbps-query -l` output: package
/// names matching `^linux[0-9]+\.[0-9]+$` with the version suffix stripped,
/// deduplicated and sorted. Mirrors `xbpsKernelPackages`.
fn xbps_kernel_packages(output: &str) -> Vec<String> {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    static KERNEL: OnceLock<Regex> = OnceLock::new();
    let version = VERSION.get_or_init(|| Regex::new(r"-[0-9][^-]*(?:_[0-9]+)?$").unwrap());
    let kernel = KERNEL.get_or_init(|| Regex::new(r"^linux[0-9]+\.[0-9]+$").unwrap());

    let mut seen: BTreeSet<String> = BTreeSet::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[0] != "ii" {
            continue;
        }
        let name = version.replace_all(fields[1], "");
        if kernel.is_match(&name) {
            seen.insert(name.into_owned());
        }
    }
    seen.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{EXIT_ABSENT, EXIT_OK};
    use crate::runner::Result;
    use crate::testutil::{argv, test_app, FakeRunner};

    #[test]
    fn rebuild_uses_each_backend() {
        // pacman, no limine.
        let runner = FakeRunner::new();
        runner.path("mkinitcpio", true);
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_uid(0);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_OK);
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["/usr/bin/mkinitcpio -P"]);

        // pacman with a limine UKI box: prefer limine-mkinitcpio.
        let runner = FakeRunner::new();
        runner.path("mkinitcpio", true);
        runner.path("limine-mkinitcpio", true);
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_uid(0);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_OK);
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["limine-mkinitcpio"]);

        // dnf via dracut.
        let runner = FakeRunner::new();
        runner.path("dracut", true);
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "dnf")]);
        app.set_uid(0);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_OK);
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["dracut --regenerate-all --force"]);

        // xbps per installed kernel.
        let runner = FakeRunner::new();
        runner.path("xbps-query", true);
        runner.path("xbps-reconfigure", true);
        runner.result(Result {
            code: EXIT_OK,
            output: "ii linux6.12-6.12.54_1 kernel\nii linux6.6-6.6.90_1 kernel\nii linux6.12-headers-6.12.54_1 headers\nii base-system-0.114_1 base\n"
                .to_string(),
            ..Result::default()
        });
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "xbps")]);
        app.set_uid(0);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_OK);
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands,
            vec![
                "xbps-query -l",
                "xbps-reconfigure -f linux6.12",
                "xbps-reconfigure -f linux6.6",
            ]
        );
    }

    #[test]
    fn rebuild_escalates_once_when_not_root() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_uid(1000);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_OK);
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["pkexec redku-host initramfs rebuild"]);
    }

    #[test]
    fn rebuild_rejects_missing_backend() {
        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "dnf")]);
        app.set_uid(0);
        assert_eq!(initramfs(&mut app, &["rebuild".to_string()]), EXIT_ABSENT);
        assert_eq!(stderr.text(), "dracut is not installed\n");
    }

    #[test]
    fn xbps_kernel_packages_dedupes_and_sorts() {
        let got = xbps_kernel_packages(
            "ii linux6.12-6.12.54_1\nii linux6.12-6.12.53_1\nii linux6.6-6.6.90_1\nii linux6.12-headers-6.12.54_1\n",
        );
        assert_eq!(got, vec!["linux6.12", "linux6.6"]);
    }
}
