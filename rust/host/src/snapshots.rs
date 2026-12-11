//! The snapper-based rollback net, mirroring
//! `ryoku/cli/internal/host/snapshots.go` (`Snapshots`, `SnapshotPreview`,
//! `snapshotLabel`, `Snapshot`). A snapshot-look boot (`rd.redku.preview=`
//! on the kernel command line) reports snapshots unsupported: its root is an
//! overlay snapper cannot open, so anything taken there would vanish on the
//! next boot.

use crate::app::{command_exit, App};
use crate::detect::{detect_package_manager, PackageManager};
use crate::exit::{EXIT_ABSENT, EXIT_NOT_PROVIDED, EXIT_OK, EXIT_USAGE};

/// The reason an ordinary unsupported host gets (English-only; the i18n
/// wrapper is the identity).
const SNAPSHOTS_UNAVAILABLE_REASON: &str =
    "Snapshots are not available on this host, so updates cannot be rolled back.";

/// The reason a snapshot-look boot gets; `%s` is the looked-at snapshot label.
const SNAPSHOT_PREVIEW_REASON: &str = "This boot runs %s read-only and keeps its changes in RAM. Run `sudo redku boot-menu restore` to make it the system, or reboot to go back.";

/// Whether this host provides the snapper safety net, and why not when it
/// does not.
pub fn snapshots(app: &App) -> (bool, String) {
    match detect_package_manager(app) {
        Ok(manager)
            if manager == PackageManager::Pacman
                || manager == PackageManager::XBPS
                || manager == PackageManager::DNF => {}
        _ => {
            return (
                false,
                redku_i18n::t(SNAPSHOTS_UNAVAILABLE_REASON).to_string(),
            )
        }
    }
    let preview = snapshot_preview(app);
    if !preview.is_empty() {
        return (
            false,
            redku_i18n::tf(SNAPSHOT_PREVIEW_REASON, &[&snapshot_label(&preview)]),
        );
    }
    (true, String::new())
}

/// Names the subvolume this boot looks at (`rd.redku.preview=`), or "" for an
/// ordinary boot.
pub fn snapshot_preview(app: &App) -> String {
    let data = match std::fs::read_to_string(app.proc_cmdline()) {
        Ok(data) => data,
        Err(_) => return String::new(),
    };
    for field in data.split_whitespace() {
        if let Some(value) = field.strip_prefix("rd.redku.preview=") {
            return value.to_string();
        }
    }
    String::new()
}

/// Turns snapper's `.snapshots/<n>/snapshot` into `snapshot <n>`, keeping any
/// unfamiliar path verbatim.
pub fn snapshot_label(path: &str) -> String {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    if parts.len() == 3 && parts[0] == ".snapshots" && parts[2] == "snapshot" {
        redku_i18n::tf("snapshot %s", &[&parts[1]])
    } else {
        path.to_string()
    }
}

/// The `snapshots` verb: report availability (bare `snapshots`), or take a
/// numbered snapshot plus cleanup (`snapshots create <description>`).
/// `args[0]` is the verb, exactly as Go's `Execute` dispatch passes the full
/// argument list to each case.
pub fn snapshot_verb(app: &mut App, args: &[String]) -> i32 {
    let (supported, reason) = snapshots(app);
    if !supported {
        if !reason.is_empty() {
            app.write_stdout_line(&reason);
        }
        return EXIT_NOT_PROVIDED;
    }
    if args.len() == 1 {
        return EXIT_OK;
    }
    if args.len() != 3 || args[1] != "create" || args[2].trim().is_empty() {
        return EXIT_USAGE;
    }
    if !app.look_path("snapper") {
        app.write_stderr_line(redku_i18n::t("snapper is not installed"));
        return EXIT_ABSENT;
    }
    match std::fs::metadata(app.snapper_root_config()) {
        Ok(info) if !info.is_dir() => {}
        _ => {
            app.write_stderr_line(redku_i18n::t(
                "snapper's root configuration is not available",
            ));
            return EXIT_ABSENT;
        }
    }
    let create = app.run(
        "snapper",
        &[
            "-c",
            "root",
            "create",
            "-c",
            "number",
            "--description",
            &args[2],
        ],
    );
    if create.code != 0 {
        return command_exit(&create);
    }
    let cleanup = app.run("snapper", &["-c", "root", "cleanup", "number"]);
    command_exit(&cleanup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, test_app, FakeRunner};

    fn temp_file(name: &str, body: &str) -> String {
        let path = std::env::temp_dir().join(format!("redku-host-test-{name}"));
        std::fs::write(&path, body).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn supported_managers_reason_empty_and_bare_command_exits_ok() {
        for manager in ["pacman", "xbps", "dnf"] {
            let (mut app, stdout, stderr) =
                test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", manager)]);
            let (supported, reason) = snapshots(&app);
            assert!(supported, "manager {manager}");
            assert_eq!(reason, "");
            assert_eq!(snapshot_verb(&mut app, &["snapshots".to_string()]), EXIT_OK);
            assert_eq!(stdout.text(), "");
            assert_eq!(stderr.text(), "");
        }
    }

    #[test]
    fn unknown_manager_reports_unavailable() {
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "other")]);
        let (supported, reason) = snapshots(&app);
        assert!(!supported);
        assert_eq!(reason, SNAPSHOTS_UNAVAILABLE_REASON);
        assert_eq!(
            snapshot_verb(&mut app, &["snapshots".to_string()]),
            EXIT_NOT_PROVIDED
        );
        assert_eq!(stdout.text(), format!("{SNAPSHOTS_UNAVAILABLE_REASON}\n"));
    }

    #[test]
    fn snapshots_command_rejects_arguments() {
        let (mut app, stdout, stderr) =
            test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            snapshot_verb(&mut app, &["snapshots".to_string(), "extra".to_string()]),
            EXIT_USAGE
        );
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
    }

    #[test]
    fn create_runs_numbered_snapshot_and_cleanup() {
        let runner = FakeRunner::new();
        runner.path("snapper", true);
        let (mut app, stdout, stderr) =
            test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_snapper_root_config(temp_file("snapper-root", "[root]\n"));

        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "GPU passthrough enable".to_string()
                ]
            ),
            EXIT_OK
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands,
            vec![
                "snapper -c root create -c number --description GPU passthrough enable",
                "snapper -c root cleanup number",
            ]
        );
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
    }

    #[test]
    fn create_stops_after_snapper_failure() {
        let runner = FakeRunner::new();
        runner.path("snapper", true);
        runner.result(Result {
            code: 7,
            ..Result::default()
        });
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "xbps")]);
        app.set_snapper_root_config(temp_file("snapper-root2", "[root]\n"));

        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "before import".to_string()
                ]
            ),
            crate::exit::EXIT_FAILURE
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands,
            vec!["snapper -c root create -c number --description before import"]
        );
    }

    #[test]
    fn create_requires_tool_and_root_config() {
        // Missing snapper.
        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "before change".to_string()
                ]
            ),
            EXIT_ABSENT
        );
        assert_eq!(stderr.text(), "snapper is not installed\n");

        // snapper present, root config missing.
        let runner = FakeRunner::new();
        runner.path("snapper", true);
        let (mut app, _, stderr) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_snapper_root_config(
            std::env::temp_dir()
                .join("redku-host-test-missing-root")
                .to_string_lossy()
                .into_owned(),
        );
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "before change".to_string()
                ]
            ),
            EXIT_ABSENT
        );
        assert_eq!(
            stderr.text(),
            "snapper's root configuration is not available\n"
        );
        assert!(runner.commands().is_empty());
    }

    #[test]
    fn create_keeps_unsupported_reason() {
        let runner = FakeRunner::new();
        runner.path("snapper", true);
        let (mut app, stdout, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "other")]);
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "before change".to_string()
                ]
            ),
            EXIT_NOT_PROVIDED
        );
        assert_eq!(stdout.text(), format!("{SNAPSHOTS_UNAVAILABLE_REASON}\n"));
        assert!(runner.commands().is_empty());
    }

    #[test]
    fn snapshots_unavailable_in_snapshot_look_boot() {
        let runner = FakeRunner::new();
        runner.path("snapper", true);
        let (mut app, stdout, _) = test_app(runner.clone(), &[("REDKU_HOST_PKGMGR", "dnf")]);
        let cmdline = temp_file(
            "cmdline",
            "BOOT_IMAGE=/redku/snapshots/7.2/vmlinuz ro rootflags=subvol=.snapshots/12/snapshot rd.redku.preview=.snapshots/12/snapshot quiet\n",
        );
        app.set_proc_cmdline(cmdline);

        assert_eq!(snapshot_preview(&app), ".snapshots/12/snapshot");
        let (supported, reason) = snapshots(&app);
        assert!(!supported);
        assert_eq!(
            reason,
            "This boot runs snapshot 12 read-only and keeps its changes in RAM. Run `sudo redku boot-menu restore` to make it the system, or reboot to go back."
        );
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "create".to_string(),
                    "inside the look".to_string()
                ]
            ),
            EXIT_NOT_PROVIDED
        );
        assert_eq!(stdout.text(), format!("{reason}\n"));
        assert!(runner.commands().is_empty());
    }

    #[test]
    fn snapshot_label_keeps_unfamiliar_paths() {
        assert_eq!(
            snapshot_label("@/.snapshots/3/snapshot"),
            "@/.snapshots/3/snapshot"
        );
        assert_eq!(snapshot_label(".snapshots/12/snapshot"), "snapshot 12");
    }
}
