//! The updater concern: `materialize` and the account seed it finishes
//! with, mirroring `ryoku/cli/internal/updater` (`materialize.go`,
//! `account_seed.go`, and the `service` seam of `hostlane.go`).
//!
//! Go stubs its process seams as package-level variables (`service`,
//! `reapplyIconTheme`, `applyProvider`, `providerInstalled`,
//! `accountRepo`); the Rust mirror is the [`Hooks`] struct threaded
//! through the entry points, with [`Hooks::default`] carrying the real
//! implementations. `materialize()` is the production entry; tests pass
//! recording stubs.

pub mod abort;
pub mod account_seed;
pub mod bootguard;
pub mod bootmenu;
pub mod capture;
pub mod console;
pub mod gui;
pub mod materialize;
pub mod owner;
pub mod pieces;
pub mod reset;
pub mod runstate;
pub mod update;
pub mod upgradelog;
pub mod watch;

use std::path::PathBuf;
use std::rc::Rc;

use crate::sys;

/// The state file recording what the last materialize laid.
pub fn materialize_state_path() -> String {
    PathBuf::from(sys::state_dir())
        .join("materialized")
        .to_string_lossy()
        .into_owned()
}

/// `service`: runs the host service lane, returning its exit code.
pub(crate) type ServiceFn = Rc<dyn Fn(&[&str]) -> i32>;
/// `reapply_icon_theme`: reapplies Hub icon projections for a config home.
pub(crate) type ReapplyIconThemeFn = Rc<dyn Fn(&str) -> Result<(), String>>;
/// `apply_provider`: renders one provider's generated config from a store.
pub(crate) type ApplyProviderFn = Rc<dyn Fn(&str, &str) -> Result<(), String>>;
/// `remove_pending_file`: deletes the pending-update marker.
pub(crate) type RemovePendingFn = Rc<dyn Fn(&str) -> Result<(), std::io::Error>>;
/// `sudo_cutover`: runs the packaged power-cutover adoption under sudo.
pub(crate) type SudoCutoverFn = Rc<dyn Fn(&[&str]) -> Result<(), String>>;
/// `privileged`: runs argv as root (directly when already root, else sudo).
pub(crate) type PrivilegedFn = Rc<dyn Fn(&[String]) -> Result<(), String>>;
/// `prime_sudo_run`: a sudo invocation for credential priming.
pub(crate) type PrimeSudoRunFn = Rc<dyn Fn(&str, &[&str]) -> Result<(), String>>;
/// `dnf_check_update`: (stdout, exit code, error) of the dnf check run.
pub(crate) type DnfCheckUpdateFn = Rc<dyn Fn() -> (String, i32, Option<String>)>;
/// `dnf_installed_versions`: name -> installed version from rpm -qa.
pub(crate) type DnfInstalledVersionsFn = Rc<dyn Fn() -> std::collections::HashMap<String, String>>;

/// The process seams materialize drives, mirroring Go's stubbable package
/// variables of the same names.
pub struct Hooks {
    /// Runs `redku-host svc <args>`, returning its exit code (Go's
    /// `host.Default().Service`).
    pub service: ServiceFn,
    /// Reapplies the Hub icon-theme projections after a lay (Go's
    /// `reapplyIconTheme`).
    pub reapply_icon_theme: ReapplyIconThemeFn,
    /// Renders one provider's generated config from the neutral store
    /// (Go's `applyProvider`).
    pub apply_provider: ApplyProviderFn,
    /// Whether a provider's binary is installed (Go's `providerInstalled`).
    pub provider_installed: Rc<dyn Fn(&str) -> bool>,
    /// The checkout to seed account art from, "" on a packaged install
    /// (Go's `accountRepo`).
    pub account_repo: Rc<dyn Fn() -> String>,
    /// The effective UID (Go's `effectiveUID`).
    pub euid: Rc<dyn Fn() -> u32>,
    /// The current boot ID (Go's `readBootID`).
    pub read_boot_id: Rc<dyn Fn() -> String>,
    /// Removes the pending-update marker (Go's `removePendingFile`).
    pub remove_pending_file: RemovePendingFn,
    /// The package manager name, "pacman" on any error (Go's
    /// `updatePackageManager`).
    pub package_manager: Rc<dyn Fn() -> String>,
    /// A line of update narrative (Go's `progress.logf`).
    pub progress_log: Rc<dyn Fn(String)>,
    /// Runs argv as root: directly when already root, else through sudo
    /// (Go's `privileged`).
    pub privileged: PrivilegedFn,
    /// A sudo invocation for credential priming (Go's `primeSudoRun`).
    pub prime_sudo_run: PrimeSudoRunFn,
    /// Whether stdin is a terminal (Go's `primeSudoTTY`).
    pub prime_sudo_tty: Rc<dyn Fn() -> bool>,
    /// Runs the packaged power-cutover adoption under sudo (Go's
    /// `sudoPackagePowerCutover`).
    pub sudo_cutover: SudoCutoverFn,
    /// Asks root whether the cutover marker exists (Go's
    /// `cutoverMarkerExistsAsRoot`).
    pub cutover_marker_exists_as_root: Rc<dyn Fn(&str) -> bool>,
    /// The dnf check-update probe (Go's `runDNFCheckUpdate` var).
    pub dnf_check_update: DnfCheckUpdateFn,
    /// Installed versions from rpm -qa (Go's `dnfInstalledVersions` var).
    pub dnf_installed_versions: DnfInstalledVersionsFn,
}

impl Default for Hooks {
    fn default() -> Hooks {
        Hooks {
            service: Rc::new(|args: &[&str]| {
                let mut argv: Vec<&str> = vec!["svc"];
                argv.extend_from_slice(args);
                match std::process::Command::new("redku-host")
                    .args(&argv)
                    .status()
                {
                    Ok(status) => status.code().unwrap_or(-1),
                    Err(_) => 1,
                }
            }),
            reapply_icon_theme: Rc::new(|config_home: &str| {
                let state = PathBuf::from(config_home).join("redku").join("icon-theme");
                if !sys::path_present(&state.to_string_lossy()) {
                    return Ok(());
                }
                sys::run("redku-hub", &["desktop", "icon-theme", "apply"])
            }),
            apply_provider: Rc::new(|name: &str, store: &str| {
                redku_wm::Client::open_named(name)
                    .apply(store)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }),
            provider_installed: Rc::new(|name: &str| {
                redku_wm::Client::open_named(name).available()
            }),
            account_repo: Rc::new(|| sys::resolve_repo().unwrap_or_default()),
            euid: Rc::new(|| unsafe { libc::geteuid() }),
            read_boot_id: Rc::new(crate::updater::bootguard::boot_id),
            remove_pending_file: Rc::new(|path: &str| std::fs::remove_file(path)),
            package_manager: Rc::new(|| match sys::run_out("redku-host", &["pkgmgr"]) {
                Ok(out) => {
                    let name = out.trim().to_string();
                    if name.is_empty() {
                        "pacman".to_string()
                    } else {
                        name
                    }
                }
                Err(_) => "pacman".to_string(),
            }),
            progress_log: Rc::new(|message: String| eprintln!("{message}")),
            privileged: Rc::new(|argv: &[String]| {
                if unsafe { libc::geteuid() } == 0 {
                    let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
                    crate::sys::run(&argv[0], &rest)
                } else {
                    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                    crate::sys::sudo(&refs)
                }
            }),
            prime_sudo_run: Rc::new(|name: &str, args: &[&str]| crate::sys::run(name, args)),
            prime_sudo_tty: Rc::new(crate::sys::stdin_is_tty),
            sudo_cutover: Rc::new(|args: &[&str]| crate::sys::sudo(args)),
            cutover_marker_exists_as_root: Rc::new(|path: &str| {
                std::process::Command::new("sudo")
                    .args(["-n", "test", "-e", path])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            }),
            dnf_check_update: Rc::new(crate::updater::update::dnf_check_update_default),
            dnf_installed_versions: Rc::new(crate::updater::update::dnf_installed_versions_default),
        }
    }
}

/// The native package that owns an absolute path, or "" — asked of the
/// host binary, mirroring Go's `host.Default().PackageOwner`.
pub(crate) fn package_owner(path: &str) -> String {
    match crate::sys::run_out("redku-host", &["pkg", "owner", path]) {
        Ok(out) => out.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// Runs `redku-host transient <args>`, returning its exit code (Go's
/// `host.Default().Transient`).
pub(crate) fn host_transient(args: &[&str]) -> i32 {
    let mut argv: Vec<&str> = vec!["transient"];
    argv.extend_from_slice(args);
    match std::process::Command::new("redku-host")
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

/// The host service failure for a non-zero `service` exit, mirroring Go's
/// `serviceError`.
pub fn service_error(action: &str, code: i32) -> Result<(), String> {
    // host.ExitOK is 0.
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{action}: host service exit {code}"))
    }
}

/// The host's package manager name, asked of the host binary, falling back
/// to pacman when it cannot answer (Go's `updatePackageManager`).
pub fn update_package_manager() -> String {
    // The env override the host binary itself honours wins first, exactly
    // as Go's in-process host PackageManager() reads it before probing.
    if let Ok(manager) = std::env::var("REDKU_HOST_PKGMGR") {
        let manager = manager.trim();
        if matches!(manager, "pacman" | "xbps" | "dnf") {
            return manager.to_string();
        }
        if !manager.is_empty() {
            return "pacman".to_string();
        }
    }
    match crate::sys::run_out("redku-host", &["pkgmgr"]) {
        Ok(out) => {
            let name = out.trim();
            if name.is_empty() {
                "pacman".to_string()
            } else {
                name.to_string()
            }
        }
        Err(_) => "pacman".to_string(),
    }
}

/// The host's init system name, asked of the host binary, falling back to
/// systemd when it cannot answer (Go's `updateInitSystem`).
pub fn update_init_system() -> String {
    if let Ok(init) = std::env::var("REDKU_HOST_INIT") {
        let init = init.trim();
        if matches!(init, "systemd" | "runit") {
            return init.to_string();
        }
        if !init.is_empty() {
            return "systemd".to_string();
        }
    }
    match crate::sys::run_out("redku-host", &["init"]) {
        Ok(out) => {
            let name = out.trim();
            if name.is_empty() {
                "systemd".to_string()
            } else {
                name.to_string()
            }
        }
        Err(_) => "systemd".to_string(),
    }
}
