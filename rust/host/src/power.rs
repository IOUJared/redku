//! The power verb, mirroring `ryoku/cli/internal/host/power.go` (`Power`).
//! Shutdown/reboot/suspend/hibernate route to the init system's command
//! (`systemctl` on systemd, `loginctl` on runit); the power-profile controls
//! (`capabilities`, `profile`, `idle`, `charge-limit`, `aspm`) forward
//! verbatim to `redku-power`.

use crate::app::{command_exit, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::EXIT_USAGE;

/// The `power` verb. `args[0]` is the verb itself, so the action is
/// `args[1]`, exactly as Go's `Execute` strips the verb and passes `args[1:]`
/// to `Power`.
pub fn power_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() == 1 {
        return EXIT_USAGE;
    }
    let action = args[1].as_str();
    match action {
        "capabilities" | "profile" | "idle" | "charge-limit" | "aspm" => {
            let subargs: Vec<&str> = args[1..].iter().map(String::as_str).collect();
            return command_exit(&app.run("redku-power", &subargs));
        }
        "poweroff" | "reboot" | "suspend" | "hibernate" => {
            if args.len() != 2 {
                return EXIT_USAGE;
            }
        }
        _ => return EXIT_USAGE,
    }
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let command = if init == InitSystem::Systemd {
        "systemctl"
    } else {
        "loginctl"
    };
    command_exit(&app.run(command, &[action]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, test_app, FakeRunner};

    #[test]
    fn uses_host_init_command() {
        for (init, manager, command) in [
            ("systemd", "pacman", "systemctl"),
            ("runit", "xbps", "loginctl"),
        ] {
            for action in ["poweroff", "reboot", "suspend", "hibernate"] {
                let runner = FakeRunner::new();
                let (mut app, _, _) = test_app(
                    runner.clone(),
                    &[("REDKU_HOST_INIT", init), ("REDKU_HOST_PKGMGR", manager)],
                );
                let args = vec!["power".to_string(), action.to_string()];
                assert_eq!(power_verb(&mut app, &args), 0, "{action}");
                let commands = runner.commands();
                assert_eq!(
                    argv(&commands[0]),
                    format!("{command} {action}"),
                    "{action}"
                );
            }
        }
    }

    #[test]
    fn rejects_unknown_action_and_propagates_failure() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[("REDKU_HOST_INIT", "runit"), ("REDKU_HOST_PKGMGR", "xbps")],
        );
        assert_eq!(
            power_verb(&mut app, &["power".to_string(), "halt".to_string()]),
            EXIT_USAGE
        );
        assert!(runner.commands().is_empty(), "unknown action ran a command");

        runner.result(Result {
            code: 7,
            ..Result::default()
        });
        assert_eq!(
            power_verb(&mut app, &["power".to_string(), "suspend".to_string()]),
            crate::exit::EXIT_FAILURE
        );
    }

    #[test]
    fn routes_profile_controls_through_redku_power() {
        let cases: &[&[&str]] = &[
            &["capabilities", "--json"],
            &["profile", "get", "balanced"],
            &["profile", "set", "balanced", "epp", "balance_power"],
            &["idle", "set", "ac.lockSec", "600"],
            &["charge-limit", "set", "80"],
            &["aspm", "set", "powersave"],
        ];
        for subargs in cases {
            let runner = FakeRunner::new();
            let (mut app, _, _) = test_app(runner.clone(), &[]);
            let mut args = vec!["power".to_string()];
            args.extend(subargs.iter().map(|s| s.to_string()));
            assert_eq!(power_verb(&mut app, &args), 0, "{subargs:?}");
            let want = format!("redku-power {}", subargs.join(" "));
            assert_eq!(argv(&runner.commands()[0]), want, "{subargs:?}");
        }
    }
}
