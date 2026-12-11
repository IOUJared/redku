//! The `inhibit` verb and the shared environment-name validator, mirroring
//! `ryoku/cli/internal/host/environment.go` (`Inhibit`, `envName`). The rest
//! of that file (`ServiceEnv`, `splitEnvironment`, `filteredEnvironment`)
//! belongs to the `svc env` verb and lands with the `svc` slice.

use crate::app::{command_exit, App};
use crate::exit::{EXIT_ABSENT, EXIT_USAGE};

/// The name part of a `NAME=VALUE` environment entry, or "" when the name is
/// empty or not a valid variable name, mirroring Go's `envName`: `_`, ASCII
/// letters, and (after the first rune) digits.
pub fn env_name(entry: &str) -> String {
    let name = entry.split('=').next().unwrap_or("");
    if name.is_empty() {
        return String::new();
    }
    for (i, ch) in name.char_indices() {
        let ok = ch == '_'
            || ch.is_ascii_uppercase()
            || ch.is_ascii_lowercase()
            || (i > 0 && ch.is_ascii_digit());
        if !ok {
            return String::new();
        }
    }
    name.to_string()
}

/// The `inhibit` verb: run `systemd-inhibit` (preferred) or `elogind-inhibit`
/// as a process replacement, mirroring Go's `Inhibit`. `args[0]` is the verb
/// itself.
pub fn inhibit_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() == 1 {
        return EXIT_USAGE;
    }
    let binary = if app.look_path("systemd-inhibit") {
        "systemd-inhibit"
    } else if app.look_path("elogind-inhibit") {
        "elogind-inhibit"
    } else {
        return EXIT_ABSENT;
    };
    // The inhibitor's owner is the PID login1 lists, and redku-clamshell
    // verifies that exact PID against the supervisor it recorded. Replace this
    // process with the inhibitor binary instead of forking it as a child, so
    // the recorded PID and login1's agree.
    let argv: Vec<&str> = args[1..].iter().map(String::as_str).collect();
    command_exit(&app.run_replace(binary, &argv))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{argv, test_app, FakeRunner};

    #[test]
    fn env_name_accepts_and_rejects() {
        assert_eq!(env_name("FOO=bar"), "FOO");
        assert_eq!(env_name("_X=1"), "_X");
        assert_eq!(env_name("A1b_c"), "A1b_c");
        assert_eq!(env_name("1BAD"), "");
        assert_eq!(env_name(""), "");
        assert_eq!(env_name("A-B"), "");
        assert_eq!(env_name("=value"), "");
    }

    #[test]
    fn inhibit_preference_and_absence() {
        // systemd-inhibit preferred when both exist.
        let runner = FakeRunner::new();
        runner.path("systemd-inhibit", true);
        runner.path("elogind-inhibit", true);
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        assert_eq!(
            inhibit_verb(
                &mut app,
                &[
                    "inhibit".to_string(),
                    "--what=sleep".to_string(),
                    "cat".to_string()
                ]
            ),
            crate::exit::EXIT_OK
        );
        let commands = runner.commands();
        assert_eq!(argv(&commands[0]), "systemd-inhibit --what=sleep cat");
        assert!(commands[0].replace, "inhibit must replace the host process");

        // elogind-inhibit fallback.
        let runner = FakeRunner::new();
        runner.path("elogind-inhibit", true);
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        assert_eq!(
            inhibit_verb(
                &mut app,
                &[
                    "inhibit".to_string(),
                    "--what=sleep".to_string(),
                    "cat".to_string()
                ]
            ),
            crate::exit::EXIT_OK
        );
        let commands = runner.commands();
        assert_eq!(argv(&commands[0]), "elogind-inhibit --what=sleep cat");
        assert!(commands[0].replace);

        // Neither binary present: absent.
        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        assert_eq!(
            inhibit_verb(
                &mut app,
                &[
                    "inhibit".to_string(),
                    "--what=sleep".to_string(),
                    "cat".to_string()
                ]
            ),
            EXIT_ABSENT
        );

        // No arguments: usage.
        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        assert_eq!(inhibit_verb(&mut app, &["inhibit".to_string()]), EXIT_USAGE);
    }
}
