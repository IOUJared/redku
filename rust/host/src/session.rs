//! The `session` verb, mirroring `ryoku/cli/internal/host/session.go`
//! (`Session`): the `session start` path that either execs the runit
//! `session-start` helper in place of this process or drives systemd's
//! `dbus-update-activation-environment` / `redku-power-cutover` /
//! `systemctl try-restart` chain. The `ensure`, `check` and `fix-wrappers`
//! subcommands live in Go's `turnstile.go` and are not ported yet; they keep
//! Go's argument-shape checks and then die with the "not yet ported" message.

use crate::app::{command_exit, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_FAILURE, EXIT_USAGE};

/// The `session` verb. `args[0]` is the verb itself, so the subcommand is
/// `args[1]`, exactly as Go's `Execute` routes `ensure`/`check`/
/// `fix-wrappers` to the turnstile helpers and everything else to `Session`.
pub fn session_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() >= 2 {
        match args[1].as_str() {
            "ensure" => {
                if args.len() != 3 {
                    return EXIT_USAGE;
                }
                return app.failf(
                    "the session ensure command is not yet ported to the Rust host",
                    &[],
                );
            }
            "check" => {
                if args.len() != 2 {
                    return EXIT_USAGE;
                }
                return app.failf(
                    "the session check command is not yet ported to the Rust host",
                    &[],
                );
            }
            "fix-wrappers" => {
                return app.failf(
                    "the session fix-wrappers command is not yet ported to the Rust host",
                    &[],
                );
            }
            _ => {}
        }
    }
    session_start(app, args)
}

/// Mirrors Go's `Session`: only `start` is a real subcommand; anything else
/// is usage. `extra` holds the extra portal units to restart.
fn session_start(app: &mut App, args: &[String]) -> i32 {
    let sub = &args[1..];
    if sub.is_empty() || sub[0] != "start" {
        return EXIT_USAGE;
    }
    let extra = &sub[1..];
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    if init == InitSystem::Runit {
        let mut lib = app.getenv("REDKU_INIT_LIB");
        if lib.is_empty() {
            lib = app.init_lib_dir().to_string();
        }
        let name = std::path::Path::new(&lib)
            .join("session-start")
            .to_string_lossy()
            .into_owned();
        return command_exit(&app.run_replace(&name, &[]));
    }
    // These first steps deliberately continue after failure. The session's
    // original shell chain only gated portal restart on power cutover.
    let _ = app.run(
        "dbus-update-activation-environment",
        &["--systemd", "--all"],
    );
    let _ = app.run("redku-reload-cover", &["begin", "boot"]);
    if app
        .run("redku-power-cutover", &["session-start-logged"])
        .code
        != 0
    {
        return EXIT_FAILURE;
    }
    let mut units: Vec<&str> = vec!["--user", "try-restart", "xdg-desktop-portal.service"];
    units.extend(extra.iter().map(String::as_str));
    command_exit(&app.run("systemctl", &units))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    /// Prepends the verb, so a test lists the Go `Session` arguments verbatim.
    fn session_args(sub: &[&str]) -> Vec<String> {
        std::iter::once("session")
            .chain(sub.iter().copied())
            .map(String::from)
            .collect()
    }

    fn names(runner: &FakeRunner) -> Vec<String> {
        runner.commands().iter().map(argv).collect()
    }

    #[test]
    fn start_is_the_only_real_subcommand() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(session_verb(&mut app, &session_args(&[])), EXIT_USAGE);
        assert_eq!(session_verb(&mut app, &session_args(&["stop"])), EXIT_USAGE);
    }

    #[test]
    fn start_on_systemd_runs_the_session_chain() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(session_verb(&mut app, &session_args(&["start"])), 0);
        assert_eq!(
            names(&runner),
            vec![
                "dbus-update-activation-environment --systemd --all",
                "redku-reload-cover begin boot",
                "redku-power-cutover session-start-logged",
                "systemctl --user try-restart xdg-desktop-portal.service",
            ]
        );
    }

    #[test]
    fn start_appends_extra_portal_units() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            session_verb(
                &mut app,
                &session_args(&["start", "foo.service", "bar.service"])
            ),
            0
        );
        let commands = names(&runner);
        assert_eq!(
            commands.last().unwrap(),
            "systemctl --user try-restart xdg-desktop-portal.service foo.service bar.service"
        );
    }

    #[test]
    fn start_stops_when_power_cutover_fails() {
        let runner = FakeRunner::new();
        // First two commands succeed, power cutover fails, systemctl never runs.
        runner.result(Result::default());
        runner.result(Result::default());
        runner.result(Result {
            code: 1,
            ..Result::default()
        });
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            session_verb(&mut app, &session_args(&["start"])),
            EXIT_FAILURE
        );
        let commands = names(&runner);
        assert_eq!(commands.len(), 3);
        assert!(!commands.iter().any(|c| c.starts_with("systemctl")));
    }

    #[test]
    fn start_on_runit_replaces_with_the_session_start_helper() {
        let runner = FakeRunner::new();
        let dir = temp_dir("session-lib");
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_init_lib_dir(dir.to_string_lossy().into_owned());
        assert_eq!(session_verb(&mut app, &session_args(&["start"])), 0);
        let command = &runner.commands()[0];
        assert_eq!(command.name, dir.join("session-start").to_string_lossy());
        assert!(command.replace, "the runit helper must replace the process");
        assert!(command.args.is_empty());
    }

    #[test]
    fn start_on_runit_honors_the_init_lib_override() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[
                ("REDKU_HOST_INIT", "runit"),
                ("REDKU_INIT_LIB", "/opt/runit-lib"),
            ],
        );
        assert_eq!(session_verb(&mut app, &session_args(&["start"])), 0);
        assert_eq!(runner.commands()[0].name, "/opt/runit-lib/session-start");
    }

    #[test]
    fn ensure_check_and_fix_wrappers_are_not_ported_yet() {
        for (sub, want) in [
            (vec!["ensure", "--system"], "the session ensure command"),
            (vec!["check"], "the session check command"),
            (vec!["fix-wrappers"], "the session fix-wrappers command"),
        ] {
            let (mut app, _, stderr) = test_app(FakeRunner::new(), &[]);
            assert_eq!(session_verb(&mut app, &session_args(&sub)), 1, "{sub:?}");
            assert_eq!(
                stderr.text(),
                format!("redku-host: {want} is not yet ported to the Rust host\n"),
                "{sub:?}"
            );
        }
    }

    #[test]
    fn ensure_still_checks_its_argument_shape() {
        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[]);
        assert_eq!(
            session_verb(&mut app, &session_args(&["ensure"])),
            EXIT_USAGE
        );
        assert_eq!(stderr.text(), "");
    }
}
