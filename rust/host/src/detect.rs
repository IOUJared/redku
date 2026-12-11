//! Init-system and package-manager detection, mirroring
//! `ryoku/cli/internal/host/detect.go` (`InitSystem`, `PackageManager`,
//! `Init`, `PackageManager`). An explicit `REDKU_HOST_INIT` /
//! `REDKU_HOST_PKGMGR` override wins; otherwise the host is probed by stat
//! and `$PATH` lookup.

use serde::Serialize;

use crate::app::{go_quote, App};

/// The running init system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InitSystem {
    Systemd,
    Runit,
}

impl InitSystem {
    pub fn as_str(self) -> &'static str {
        match self {
            InitSystem::Systemd => "systemd",
            InitSystem::Runit => "runit",
        }
    }
}

impl std::fmt::Display for InitSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The package manager the host installs and updates with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Pacman,
    XBPS,
    DNF,
}

impl PackageManager {
    pub fn as_str(self) -> &'static str {
        match self {
            PackageManager::Pacman => "pacman",
            PackageManager::XBPS => "xbps",
            PackageManager::DNF => "dnf",
        }
    }
}

impl std::fmt::Display for PackageManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detects the init system: `REDKU_HOST_INIT`, else systemd when
/// `/run/systemd/system` is a directory, else runit.
pub fn detect_init(app: &App) -> Result<InitSystem, String> {
    let override_value = app.getenv("REDKU_HOST_INIT");
    if !override_value.is_empty() {
        return match override_value.as_str() {
            "systemd" => Ok(InitSystem::Systemd),
            "runit" => Ok(InitSystem::Runit),
            other => Err(format!("invalid REDKU_HOST_INIT {}", go_quote(other))),
        };
    }
    if std::path::Path::new(app.systemd_runtime_dir()).is_dir() {
        return Ok(InitSystem::Systemd);
    }
    Ok(InitSystem::Runit)
}

/// Detects the package manager: `REDKU_HOST_PKGMGR`, else the first of
/// pacman, xbps, or rpm+dnf found on `$PATH`.
pub fn detect_package_manager(app: &App) -> Result<PackageManager, String> {
    let override_value = app.getenv("REDKU_HOST_PKGMGR");
    if !override_value.is_empty() {
        return match override_value.as_str() {
            "pacman" => Ok(PackageManager::Pacman),
            "xbps" => Ok(PackageManager::XBPS),
            "dnf" => Ok(PackageManager::DNF),
            other => Err(format!("invalid REDKU_HOST_PKGMGR {}", go_quote(other))),
        };
    }
    if app.look_path("pacman") {
        return Ok(PackageManager::Pacman);
    }
    if app.look_path("xbps-install") {
        return Ok(PackageManager::XBPS);
    }
    if app.look_path("rpm") && (app.look_path("dnf5") || app.look_path("dnf")) {
        return Ok(PackageManager::DNF);
    }
    Err("no supported package manager found".to_string())
}

/// The `init` verb: print the detected init system, or die on a bad override.
pub fn init_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return crate::exit::EXIT_USAGE;
    }
    match detect_init(app) {
        Ok(init) => {
            app.write_stdout_line(init.as_str());
            0
        }
        Err(err) => app.failf("%v", &[&err]),
    }
}

/// The `pkgmgr` verb: print the detected package manager, or die on a bad
/// override.
pub fn pkgmgr_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 1 {
        return crate::exit::EXIT_USAGE;
    }
    match detect_package_manager(app) {
        Ok(manager) => {
            app.write_stdout_line(manager.as_str());
            0
        }
        Err(err) => app.failf("%v", &[&err]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{argv, test_app, FakeRunner};

    #[test]
    fn init_override_wins_and_rejects_unknown() {
        let (mut app, stdout, stderr) =
            test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "runit")]);
        assert_eq!(init_verb(&mut app, &["init".to_string()]), 0);
        assert_eq!(stdout.text(), "runit\n");
        assert_eq!(stderr.text(), "");

        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "openrc")]);
        assert_eq!(init_verb(&mut app, &["init".to_string()]), 1);
        assert_eq!(
            stderr.text(),
            "redku-host: invalid REDKU_HOST_INIT \"openrc\"\n"
        );
    }

    #[test]
    fn init_without_override_stats_systemd_dir() {
        // A real directory means systemd; a missing one means runit.
        let dir = std::env::temp_dir().join("redku-host-test-systemd");
        let _ = std::fs::create_dir_all(&dir);
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_systemd_runtime_dir(dir.to_string_lossy().into_owned());
        assert_eq!(init_verb(&mut app, &["init".to_string()]), 0);
        assert_eq!(stdout.text(), "systemd\n");

        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[]);
        app.set_systemd_runtime_dir(dir.join("does-not-exist").to_string_lossy().into_owned());
        assert_eq!(init_verb(&mut app, &["init".to_string()]), 0);
        assert_eq!(stdout.text(), "runit\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pkgmgr_override_wins_and_rejects_unknown() {
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "xbps")]);
        assert_eq!(pkgmgr_verb(&mut app, &["pkgmgr".to_string()]), 0);
        assert_eq!(stdout.text(), "xbps\n");

        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "portage")]);
        assert_eq!(pkgmgr_verb(&mut app, &["pkgmgr".to_string()]), 1);
        assert_eq!(
            stderr.text(),
            "redku-host: invalid REDKU_HOST_PKGMGR \"portage\"\n"
        );
    }

    #[test]
    fn pkgmgr_falls_back_to_path() {
        let runner = FakeRunner::new();
        runner.path("rpm", true);
        runner.path("dnf5", true);
        let (mut app, stdout, _) = test_app(runner, &[]);
        assert_eq!(pkgmgr_verb(&mut app, &["pkgmgr".to_string()]), 0);
        assert_eq!(stdout.text(), "dnf\n");
    }

    #[test]
    fn pkgmgr_errors_when_nothing_found() {
        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[]);
        assert_eq!(pkgmgr_verb(&mut app, &["pkgmgr".to_string()]), 1);
        assert_eq!(
            stderr.text(),
            "redku-host: no supported package manager found\n"
        );
    }

    #[test]
    fn verb_surfaces_reject_extra_arguments() {
        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            init_verb(&mut app, &["init".to_string(), "x".to_string()]),
            2
        );
        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            pkgmgr_verb(&mut app, &["pkgmgr".to_string(), "x".to_string()]),
            2
        );
    }

    // Keeps `argv` referenced so the helper stays exercised and not dead.
    #[test]
    fn argv_joins_a_command() {
        assert_eq!(
            argv(&crate::runner::Command::new("snapper", &["-c", "root"])),
            "snapper -c root"
        );
    }
}
