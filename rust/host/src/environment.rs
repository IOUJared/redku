//! The `inhibit` and `svc env` verbs, mirroring
//! `ryoku/cli/internal/host/environment.go`
//! (`Inhibit`, `ServiceEnv`, `envName`, `splitEnvironment`,
//! `filteredEnvironment`).

use crate::app::{command_exit, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_ABSENT, EXIT_FAILURE, EXIT_USAGE};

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

/// The `svc env` verb: push entries into the session environment (systemd:
/// dbus activation environment; runit: per-name files under the env dir plus
/// the dbus call). Mirrors Go's `ServiceEnv`. `args` is everything after
/// the `env` verb.
pub fn service_env(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return EXIT_USAGE;
    }
    let all = args.len() == 1 && args[0] == "--all";
    if !all {
        for arg in args {
            if arg == "--all" || env_name(arg).is_empty() {
                return EXIT_USAGE;
            }
        }
    }
    let init = match detect_init(app) {
        Ok(i) => i,
        Err(err) => return app.failf("%v", &[&err]),
    };
    if init == InitSystem::Systemd {
        let mut argv: Vec<&str> = vec!["--systemd"];
        argv.extend(args.iter().map(|s| s.as_str()));
        let result = app.run("dbus-update-activation-environment", &argv);
        return command_exit(&result);
    }
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        if builder.create(app.env_dir()).is_err() {
            return EXIT_FAILURE;
        }
    }
    let entries: Vec<String> = if all {
        filtered_environment()
    } else {
        args.to_vec()
    };
    for entry in &entries {
        let (name, value) = split_environment(entry, |key| app.getenv(key));
        if name.is_empty() {
            return EXIT_USAGE;
        }
        let path = std::path::Path::new(&app.env_dir()).join(&name);
        if write_env_file(&path, &value).is_err() {
            return EXIT_FAILURE;
        }
    }
    let argv: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let result = app.run("dbus-update-activation-environment", &argv);
    command_exit(&result)
}

fn write_env_file(path: &std::path::Path, value: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(value.as_bytes()).map_err(|e| e.to_string())
}

fn split_environment<F: Fn(&str) -> String>(entry: &str, getenv: F) -> (String, String) {
    let name = env_name(entry);
    match entry.split_once('=') {
        Some((_, value)) => (name.clone(), value.to_string()),
        None => {
            let value = getenv(&name);
            (name, value)
        }
    }
}

fn filtered_environment() -> Vec<String> {
    let mut out = Vec::new();
    for (key, value) in std::env::vars_os() {
        let entry = format!("{}={}", key.to_string_lossy(), value.to_string_lossy());
        let name = env_name(&entry);
        if name == "PWD"
            || name == "OLDPWD"
            || name == "SHLVL"
            || name == "_"
            || name.starts_with("TURNSTILE_")
        {
            continue;
        }
        out.push(entry);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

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

    #[test]
    fn service_env_backends() {
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            crate::service::svc_verb(
                &mut app,
                &[
                    "svc".to_string(),
                    "env".to_string(),
                    "DISPLAY=:1".to_string(),
                    "WAYLAND_DISPLAY".to_string()
                ]
            ),
            crate::exit::EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "dbus-update-activation-environment --systemd DISPLAY=:1 WAYLAND_DISPLAY"
        );

        let dir = temp_dir("svc-env");
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_INIT", "runit"),
                ("WAYLAND_DISPLAY", "wayland-2"),
                ("TURNSTILE_ENV_DIR", dir.to_str().unwrap()),
            ],
        );
        assert_eq!(
            crate::service::svc_verb(
                &mut app,
                &[
                    "svc".to_string(),
                    "env".to_string(),
                    "DISPLAY=:2".to_string(),
                    "WAYLAND_DISPLAY".to_string()
                ]
            ),
            crate::exit::EXIT_OK
        );
        assert_eq!(std::fs::read_to_string(dir.join("DISPLAY")).unwrap(), ":2");
        assert_eq!(
            std::fs::read_to_string(dir.join("WAYLAND_DISPLAY")).unwrap(),
            "wayland-2"
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "dbus-update-activation-environment DISPLAY=:2 WAYLAND_DISPLAY"
        );
    }
}
