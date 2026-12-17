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

/// The `snapshots` verb: report availability (bare `snapshots`), take a
/// numbered snapshot plus cleanup (`snapshots create <description>`), or
/// read/set how many numbered snapshots snapper keeps (`snapshots keep`).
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
    if args[1] == "keep" {
        return snapshots_keep(app, &args[2..]);
    }
    if args.len() != 3 || args[1] != "create" || args[2].trim().is_empty() {
        return EXIT_USAGE;
    }
    if let Some(code) = snapper_ready(app) {
        return code;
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

/// The snapper preflight both verbs share: the tool on PATH and its root
/// config present as a file. `None` is ready; `Some(code)` is the answer.
fn snapper_ready(app: &mut App) -> Option<i32> {
    if !app.look_path("snapper") {
        app.write_stderr_line(redku_i18n::t("snapper is not installed"));
        return Some(EXIT_ABSENT);
    }
    match std::fs::metadata(app.snapper_root_config()) {
        Ok(info) if !info.is_dir() => None,
        _ => {
            app.write_stderr_line(redku_i18n::t(
                "snapper's root configuration is not available",
            ));
            Some(EXIT_ABSENT)
        }
    }
}

// Below two, an update's before and after pair could not both be kept.
const MIN_SNAPSHOTS_KEPT: i64 = 2;
const MAX_SNAPSHOTS_KEPT: i64 = 100;

/// The `snapshots keep` verb: print how many numbered snapshots snapper
/// keeps (bare), or set the number. Snapper's own config is the only
/// copy; its next cleanup applies a new number.
fn snapshots_keep(app: &mut App, args: &[String]) -> i32 {
    if args.len() > 1 {
        return EXIT_USAGE;
    }
    if args.len() == 1 {
        match args[0].parse::<i64>() {
            Ok(n) if (MIN_SNAPSHOTS_KEPT..=MAX_SNAPSHOTS_KEPT).contains(&n) => {}
            _ => return EXIT_USAGE,
        }
    }
    if let Some(code) = snapper_ready(app) {
        return code;
    }
    if args.is_empty() {
        let result = app.run("snapper", &["-c", "root", "--jsonout", "get-config"]);
        if result.code != 0 {
            return command_exit(&result);
        }
        let config: std::collections::HashMap<String, String> =
            match serde_json::from_str(&result.output) {
                Ok(config) => config,
                Err(err) => {
                    return app.failf("read the snapper configuration: %v", &[&err]);
                }
            };
        let mut limit = config.get("NUMBER_LIMIT").cloned().unwrap_or_default();
        // A range keeps at least the first number, and the second where
        // space allows.
        if let Some((_, upper)) = limit.split_once('-') {
            limit = upper.to_string();
        }
        if limit.is_empty() {
            limit = "50".to_string();
        }
        app.write_stdout_line(&limit);
        return EXIT_OK;
    }
    if app.uid() != 0 {
        let result = app.run("pkexec", &["redku-host", "snapshots", "keep", &args[0]]);
        return command_exit(&result);
    }
    let result = app.run(
        "snapper",
        &[
            "-c",
            "root",
            "set-config",
            &format!("NUMBER_LIMIT={}", args[0]),
            &format!("NUMBER_LIMIT_IMPORTANT={}", args[0]),
        ],
    );
    command_exit(&result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, test_app, Capture, FakeRunner};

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

    fn keep_app(runner: FakeRunner) -> (crate::app::App, Capture, Capture) {
        runner.path("snapper", true);
        let (mut app, stdout, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_snapper_root_config(temp_file("snapper-keep-root", "[root]\n"));
        (app, stdout, stderr)
    }

    #[test]
    fn keep_prints_the_upper_bound_of_the_range() {
        let runner = FakeRunner::new();
        runner.result(Result {
            code: 0,
            output: "{\"NUMBER_LIMIT\":\"5-10\"}".to_string(),
            ..Result::default()
        });
        let (mut app, stdout, _) = keep_app(runner.clone());
        assert_eq!(
            snapshot_verb(&mut app, &["snapshots".to_string(), "keep".to_string()]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "10\n");
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["snapper -c root --jsonout get-config"]);
    }

    #[test]
    fn keep_defaults_to_fifty_without_a_limit() {
        for body in ["{}", "{\"NUMBER_LIMIT\":\"\"}"] {
            let runner = FakeRunner::new();
            runner.result(Result {
                code: 0,
                output: body.to_string(),
                ..Result::default()
            });
            let (mut app, stdout, _) = keep_app(runner);
            assert_eq!(
                snapshot_verb(&mut app, &["snapshots".to_string(), "keep".to_string()]),
                EXIT_OK
            );
            assert_eq!(stdout.text(), "50\n", "config {body}");
        }
    }

    #[test]
    fn keep_rejects_out_of_range_and_extra_args() {
        for args in [
            vec!["snapshots", "keep", "1"],
            vec!["snapshots", "keep", "101"],
            vec!["snapshots", "keep", "ten"],
            vec!["snapshots", "keep", "5", "6"],
        ] {
            let runner = FakeRunner::new();
            let (mut app, _, _) = keep_app(runner.clone());
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            assert_eq!(snapshot_verb(&mut app, &owned), EXIT_USAGE, "{args:?}");
            assert!(runner.commands().is_empty(), "{args:?}");
        }
    }

    #[test]
    fn keep_as_root_sets_both_limits() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = keep_app(runner.clone());
        app.set_uid(0);
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "keep".to_string(),
                    "10".to_string()
                ]
            ),
            EXIT_OK
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands,
            vec!["snapper -c root set-config NUMBER_LIMIT=10 NUMBER_LIMIT_IMPORTANT=10"]
        );
    }

    #[test]
    fn keep_as_non_root_escalates_through_pkexec() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = keep_app(runner.clone());
        app.set_uid(1000);
        assert_eq!(
            snapshot_verb(
                &mut app,
                &[
                    "snapshots".to_string(),
                    "keep".to_string(),
                    "10".to_string()
                ]
            ),
            EXIT_OK
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands, vec!["pkexec redku-host snapshots keep 10"]);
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
