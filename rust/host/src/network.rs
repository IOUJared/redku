//! The network verb, mirroring `ryoku/cli/internal/host/network.go`
//! (`Network`). Read commands (`kill status`, `wifi-backend get`) forward to
//! their packaged helpers; writes (`kill on|off`, `wifi-backend set …`) go
//! through `pkexec` unless the caller is already root.

use crate::app::{command_exit, App};
use crate::exit::EXIT_USAGE;

/// The `network` verb. `args[0]` is the verb itself, so the subcommand is
/// `args[1]`, exactly as Go's `Execute` strips the verb and passes `args[1:]`
/// to `Network`.
pub fn network_verb(app: &mut App, args: &[String]) -> i32 {
    let sub = &args[1..];
    if sub.len() < 2 {
        return EXIT_USAGE;
    }
    match sub[0].as_str() {
        "kill" => {
            if sub.len() != 2 || (sub[1] != "status" && sub[1] != "on" && sub[1] != "off") {
                return EXIT_USAGE;
            }
            if app.uid() != 0 {
                return command_exit(
                    &app.run("pkexec", &["/usr/bin/redku-network-kill", sub[1].as_str()]),
                );
            }
            command_exit(&app.run("redku-network-kill", &[sub[1].as_str()]))
        }
        "wifi-backend" => {
            if sub.len() == 2 && sub[1] == "get" {
                return command_exit(&app.run("redku-wifi-backend", &["get"]));
            }
            if sub.len() != 3 || sub[1] != "set" || (sub[2] != "iwd" && sub[2] != "wpa_supplicant")
            {
                return EXIT_USAGE;
            }
            if app.uid() != 0 {
                return command_exit(&app.run("pkexec", &["redku-wifi-backend", sub[2].as_str()]));
            }
            command_exit(&app.run("redku-wifi-backend", &[sub[2].as_str()]))
        }
        _ => EXIT_USAGE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{argv, test_app, FakeRunner};

    /// Prepends the verb, so a test lists the Go `Network` arguments verbatim.
    fn network_args(sub: &[&str]) -> Vec<String> {
        std::iter::once("network")
            .chain(sub.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn read_commands_forward_to_helpers() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        app.set_uid(0);
        for sub in [&["kill", "status"][..], &["wifi-backend", "get"][..]] {
            assert_eq!(network_verb(&mut app, &network_args(sub)), 0, "{sub:?}");
        }
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands[0], "redku-network-kill status");
        assert_eq!(commands[1], "redku-wifi-backend get");
    }

    #[test]
    fn writes_use_packaged_polkit_helpers() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        app.set_uid(1000);
        for sub in [
            &["kill", "on"][..],
            &["wifi-backend", "set", "wpa_supplicant"][..],
        ] {
            assert_eq!(network_verb(&mut app, &network_args(sub)), 0, "{sub:?}");
        }
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands[0], "pkexec /usr/bin/redku-network-kill on");
        assert_eq!(commands[1], "pkexec redku-wifi-backend wpa_supplicant");
    }

    #[test]
    fn root_writes_forward_to_helpers() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        app.set_uid(0);
        assert_eq!(
            network_verb(&mut app, &network_args(&["wifi-backend", "set", "iwd"])),
            0
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(commands[0], "redku-wifi-backend iwd");
    }
}
