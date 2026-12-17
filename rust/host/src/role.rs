//! Desktop app-role launch (`redku-app`): resolves the Hub's Default Apps
//! store (`~/.config/redku/desktop.json`, legacy `hypr.json`) and launches the
//! chosen program for a role, or the shipped fallback. Replaces the bash +
//! `jq` script that sat on every app keybind (`Super+E`, `Super+Return`, ...).
//! The file-manager keybind also uses the running GApplication service (kept
//! warm by `redku-file-prewarm` at login) via the standard xdg Activate call,
//! so a warm window maps home without paying a cold Nautilus process start.

use std::path::Path;

use serde_json::Value;

use crate::app::{command_exit, restore_app_environment, scrub_app_environment, App};
use crate::exit::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};

/// Mirrors the `redku-app` script's fallback table. The browser order is the
/// script's (`firefox`, then `chromium`, then either Zen binary); the other
/// roles are fixed defaults the Default Apps page shows.
fn fallback_for(app: &App, role: &str) -> String {
    match role {
        "browser" => ["firefox", "chromium", "zen", "zen-browser"]
            .into_iter()
            .find(|candidate| app.look_path(candidate))
            .unwrap_or("")
            .to_string(),
        "terminal" => "kitty".to_string(),
        "editor" => "kitty -e nvim".to_string(),
        "files" => "nautilus".to_string(),
        _ => String::new(),
    }
}

fn config_dir(app: &App) -> String {
    let xdg = app.getenv("XDG_CONFIG_HOME");
    let base = if !xdg.is_empty() {
        xdg
    } else {
        format!("{}/.config", app.getenv("HOME"))
    };
    format!("{base}/redku")
}

/// Reads a string at `path` (object keys) out of a JSON file; missing files,
/// malformed JSON, missing keys and non-string values all yield None, the
/// same result the script's `jq -r '... // empty'` produced.
fn read_json_string(file: &str, keys: &[&str]) -> Option<String> {
    let raw = std::fs::read(file).ok()?;
    let value: Value = serde_json::from_slice(&raw).ok()?;
    let mut at = &value;
    for key in keys {
        at = at.get(*key)?;
    }
    let text = at.as_str()?;
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Resolves the launch command for `role` and whether it came from the store
/// (a stored command must exist on PATH before launch; a fallback is trusted
/// so an unconfigured box behaves exactly as before).
pub(crate) fn resolve_role(app: &App, role: &str) -> (String, bool) {
    let conf = config_dir(app);
    let store = format!("{conf}/desktop.json");
    if let Some(cmd) = read_json_string(&store, &["desktop", "apps", role]) {
        return (cmd, true);
    }
    let legacy = format!("{conf}/hypr.json");
    if let Some(cmd) = read_json_string(&legacy, &["apps", role]) {
        return (cmd, true);
    }
    (fallback_for(app, role), false)
}

/// Whitespace word splitting, matching bash's `read -r -a`.
pub(crate) fn split_words(command: &str) -> Vec<String> {
    command.split_whitespace().map(str::to_string).collect()
}

fn base_name(command: &str) -> &str {
    Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command)
}

fn notify(app: &mut App, message: &str) {
    let _ = app.run_detached("notify-send", &["Redku", message], &[], "");
}

/// Asks an already-running Nautilus GApplication service to open its window
/// over the standard xdg `org.freedesktop.Application.Activate` interface.
/// The service is the one `app-prewarm files` keeps warm at login; skipping the cold
/// Nautilus client process saves its whole GTK/GApplication startup. Returns
/// false when no service owns the name (never triggers D-Bus activation, so a
/// missing service costs one cheap NameHasOwner call and then the normal exec).
pub fn activate_nautilus_service() -> bool {
    // A live Nautilus window construction takes ~0.3-0.6 s on the session bus;
    // 3 s leaves headroom on a slow boot while still falling back if the bus
    // or service is wedged.
    let Ok(conn) = zbus::blocking::connection::Builder::session().and_then(|builder| {
        builder
            .method_timeout(std::time::Duration::from_secs(3))
            .build()
    }) else {
        return false;
    };
    let owned = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &("org.gnome.Nautilus",),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<bool>().ok())
        .unwrap_or(false);
    if !owned {
        return false;
    }
    let platform_data: std::collections::HashMap<String, zbus::zvariant::Value<'static>> =
        std::collections::HashMap::new();
    conn.call_method(
        Some("org.gnome.Nautilus"),
        "/org/gnome/Nautilus",
        Some("org.freedesktop.Application"),
        "Activate",
        &(platform_data,),
    )
    .is_ok()
}

/// A parsed Nautilus launch: the executable to fork (the desktop id is
/// normalized to the `nautilus` binary so a cold launch never tries to exec
/// `org.gnome.Nautilus`), plus the only flags the role accepts (`-w`,
/// `--new-window`). Anything else keeps the stored shell semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NautilusLaunch {
    pub program: String,
    pub args: Vec<String>,
}

pub(crate) fn parse_nautilus(command: &str) -> Option<NautilusLaunch> {
    let argv = split_words(command);
    let (bin, args) = argv.split_first()?;
    if bin.is_empty() {
        return None;
    }
    let name = base_name(bin);
    let desktop_id = name == "org.gnome.Nautilus";
    if name != "nautilus" && !desktop_id {
        return None;
    }
    if !args.iter().all(|arg| arg == "-w" || arg == "--new-window") {
        return None;
    }
    Some(NautilusLaunch {
        program: if desktop_id {
            "nautilus".to_string()
        } else {
            bin.clone()
        },
        args: args.to_vec(),
    })
}

/// A bare Nautilus launch (fallback `nautilus`, an absolute path such as
/// `/usr/bin/nautilus`, or the desktop id) can be answered by the running warm
/// service instead of forking a cold client. Flags (`--new-window`, `-w`) and
/// `-- <program>` inner commands keep their meaning and take the cold path.
fn can_activate_service(role: &str, cmd: &str, inner: &[String], has_flags: bool) -> bool {
    role == "files"
        && inner.is_empty()
        && !has_flags
        && parse_nautilus(cmd).is_some_and(|launch| launch.args.is_empty())
}

/// Whether `app-role files` should surface a parked warm window before
/// asking Nautilus to navigate. `--new-window` deliberately wants a fresh
/// window, so it skips the claim (the watcher then adopts the new window and
/// closes the parked one).
fn can_claim_parked(role: &str, cmd: &str, inner: &[String], has_flags: bool) -> bool {
    can_activate_service(role, cmd, inner, has_flags)
}

/// Launches the resolved command, mirroring the script's exec paths.
fn launch(app: &mut App, cmd: &str, stored: bool, inner: &[String], extra_args: &[String]) -> i32 {
    if inner.is_empty() {
        if stored {
            // Stored commands are arbitrary shell strings typed in the Hub;
            // keep the shell for compatibility with what users configured.
            return command_exit(&app.run_replace("sh", &["-c", cmd]));
        }
        let mut argv = split_words(cmd);
        argv.extend(extra_args.iter().cloned());
        let Some((name, args)) = argv.split_first() else {
            return EXIT_FAILURE;
        };
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        return command_exit(&app.run_replace(name, &refs));
    }
    let mut argv = split_words(cmd);
    let Some(first) = argv.first().cloned() else {
        return EXIT_FAILURE;
    };
    match base_name(&first) {
        "kitty" | "foot" => argv.extend(inner.iter().cloned()),
        "wezterm" => {
            argv.push("start".to_string());
            argv.push("--".to_string());
            argv.extend(inner.iter().cloned());
        }
        _ => {
            argv.push("-e".to_string());
            argv.extend(inner.iter().cloned());
        }
    }
    let name = argv.remove(0);
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    command_exit(&app.run_replace(&name, &refs))
}

/// `redku-host app-role <role> [-- <program> [args...]]`, selected by the
/// `redku-app` compatibility shim. `args[0]` is the verb.
pub fn app_role_verb(app: &mut App, args: &[String]) -> i32 {
    let Some(role) = args.get(1).filter(|role| !role.is_empty()) else {
        app.write_stderr("usage: redku-app <role> [-- <program> [arg...]]\n");
        return EXIT_USAGE;
    };
    let mut inner: Vec<String> = Vec::new();
    if args.get(2).map(String::as_str) == Some("--") {
        inner = args[3..].to_vec();
        if inner.is_empty() {
            app.write_stderr("redku-app: -- needs a program to run\n");
            return EXIT_USAGE;
        }
    }
    let (stored_cmd, stored) = resolve_role(app, role);
    if stored_cmd.is_empty() {
        notify(
            app,
            &format!("No app set for \"{role}\". Pick one in Settings > Default Apps."),
        );
        return EXIT_FAILURE;
    }
    // A stored files command that is Nautilus (bare, absolute, desktop id,
    // optionally with -w/--new-window) is normalized to a direct argv launch;
    // the desktop id is not an executable and must never reach `sh -c`.
    let nautilus = if role == "files" {
        parse_nautilus(&stored_cmd)
    } else {
        None
    };
    let (cmd, stored, launch_args) = if let Some(launch) = nautilus {
        if !app.look_path(&launch.program) && !app.look_path("nautilus") {
            notify(
                app,
                &format!(
                    "The app set for \"{role}\" is unavailable. Pick another in Settings > Default Apps."
                ),
            );
            return EXIT_FAILURE;
        }
        let program = if app.look_path(&launch.program) {
            launch.program
        } else {
            "nautilus".to_string()
        };
        (program, false, launch.args)
    } else {
        if stored {
            let argv = split_words(&stored_cmd);
            let bin = argv.first().map(String::as_str).unwrap_or("");
            if bin.is_empty() || !app.look_path(bin) {
                notify(
                    app,
                    &format!(
                        "The app set for \"{role}\" is unavailable. Pick another in Settings > Default Apps."
                    ),
                );
                return EXIT_FAILURE;
            }
        }
        (stored_cmd, stored, Vec::new())
    };
    let has_flags = !launch_args.is_empty();
    let saved = scrub_app_environment();
    let warm = can_claim_parked(role, &cmd, &inner, has_flags) && {
        // Surface the parked warm window first: a killed watcher would
        // otherwise leave the parked window hidden while Activate navigates
        // it. The claim is bounded and synchronous. If the claim move
        // fails, do NOT Activate the still-hidden window — fall through
        // to the cold launch below so the user still gets a window.
        app.role_claim_parked() && app.role_activate()
    };
    let code = if warm {
        EXIT_OK
    } else {
        launch(app, &cmd, stored, &inner, &launch_args)
    };
    restore_app_environment(saved);
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::EXIT_OK;
    use crate::testutil::{process_lock, temp_dir, test_app, FakeRunner};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn conf_env(dir: &Path) -> String {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let cfg = dir.join(format!("cfg-{n}"));
        std::fs::create_dir_all(cfg.join("redku")).expect("cfg dir");
        cfg.to_string_lossy().into_owned()
    }

    fn write_store(cfg: &str, file: &str, body: &str) {
        std::fs::write(Path::new(cfg).join("redku").join(file), body).expect("store");
    }

    fn last_command(runner: &FakeRunner) -> crate::runner::Command {
        runner.commands().last().cloned().expect("a command ran")
    }

    #[test]
    fn fallback_resolution_matches_redku_app() {
        let dir = temp_dir("role-fallback");
        let cfg = conf_env(&dir);
        let runner = FakeRunner::new();
        runner.path("firefox", true);
        runner.path("chromium", true);
        let (app, _, _) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            resolve_role(&app, "browser"),
            ("firefox".to_string(), false)
        );
        assert_eq!(resolve_role(&app, "terminal"), ("kitty".to_string(), false));
        assert_eq!(
            resolve_role(&app, "editor"),
            ("kitty -e nvim".to_string(), false)
        );
        assert_eq!(resolve_role(&app, "files"), ("nautilus".to_string(), false));
        assert_eq!(resolve_role(&app, "notes"), (String::new(), false));

        let runner2 = FakeRunner::new();
        runner2.path("chromium", true);
        runner2.path("zen", true);
        let (app2, _, _) = test_app(
            runner2,
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            resolve_role(&app2, "browser"),
            ("chromium".to_string(), false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stored_role_prefers_store_then_legacy() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-store");
        let cfg = conf_env(&dir);
        write_store(
            &cfg,
            "desktop.json",
            r#"{"desktop":{"apps":{"files":"thunar -w"}}}"#,
        );
        write_store(
            &cfg,
            "hypr.json",
            r#"{"apps":{"files":"nemo","notes":"obsidian"}}"#,
        );
        let runner = FakeRunner::new();
        runner.path("thunar", true);
        runner.path("nemo", true);
        runner.path("obsidian", true);
        let (mut app, stdout, stderr) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "sh");
        assert_eq!(cmd.args, vec!["-c", "thunar -w"]);
        assert!(cmd.replace);
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "notes".to_string()]),
            EXIT_OK
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "sh");
        assert_eq!(cmd.args, vec!["-c", "obsidian"]);
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_stored_binary_notifies_and_fails() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-missing");
        let cfg = conf_env(&dir);
        write_store(
            &cfg,
            "desktop.json",
            r#"{"desktop":{"apps":{"files":"does-not-exist"}}}"#,
        );
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_FAILURE
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "notify-send");
        assert_eq!(
            cmd.args,
            vec![
                "Redku",
                "The app set for \"files\" is unavailable. Pick another in Settings > Default Apps."
            ]
        );
        assert!(!runner.commands().iter().any(|c| c.name == "sh"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_role_notifies_and_usage_is_checked_first() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-unknown");
        let cfg = conf_env(&dir);
        let runner = FakeRunner::new();
        let (mut app, _, stderr) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string()]),
            EXIT_USAGE
        );
        assert!(stderr.text().contains("usage: redku-app <role>"));
        assert_eq!(
            app_role_verb(
                &mut app,
                &[
                    "app-role".to_string(),
                    "terminal".to_string(),
                    "--".to_string()
                ]
            ),
            EXIT_USAGE
        );
        assert!(runner.commands().is_empty());
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "notes".to_string()]),
            EXIT_FAILURE
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "notify-send");
        assert_eq!(
            cmd.args,
            vec![
                "Redku",
                "No app set for \"notes\". Pick one in Settings > Default Apps."
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn terminal_inner_program_takes_trailing_argv_and_wezterm_gets_start() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-inner");
        let cfg = conf_env(&dir);
        let runner = FakeRunner::new();
        runner.path("kitty", true);
        runner.path("wezterm", true);
        write_store(
            &cfg,
            "desktop.json",
            r#"{"desktop":{"apps":{"terminal":"wezterm"}}}"#,
        );
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert_eq!(
            app_role_verb(
                &mut app,
                &[
                    "app-role".to_string(),
                    "terminal".to_string(),
                    "--".to_string(),
                    "btop".to_string()
                ]
            ),
            EXIT_OK
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "wezterm");
        assert_eq!(cmd.args, vec!["start", "--", "btop"]);
        assert!(cmd.replace);
        // Fallback (not stored) editor launches without a shell.
        let runner2 = FakeRunner::new();
        runner2.path("kitty", true);
        let (mut app2, _, _) = test_app(
            runner2.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        write_store(&cfg, "desktop.json", r#"{"desktop":{"apps":{}}}"#);
        assert_eq!(
            app_role_verb(&mut app2, &["app-role".to_string(), "editor".to_string()]),
            EXIT_OK
        );
        let cmd = last_command(&runner2);
        assert_eq!(cmd.name, "kitty");
        assert_eq!(cmd.args, vec!["-e", "nvim"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn warm_nautilus_service_answers_files_instead_of_cold_exec() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-activate");
        let cfg = conf_env(&dir);
        let runner = FakeRunner::new();
        runner.path("nautilus", true);
        runner.path("thunar", true);
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        app.set_role_activate(|| true);
        app.set_role_claim_parked(|| true);
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        assert!(
            runner.commands().is_empty(),
            "warm service path must not fork a cold client: {:?}",
            runner.commands()
        );
        // Not warm -> normal direct exec of the fallback.
        app.set_role_activate(|| false);
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "nautilus");
        assert!(cmd.args.is_empty());
        // A configured other file manager never takes the Nautilus path.
        write_store(
            &cfg,
            "desktop.json",
            r#"{"desktop":{"apps":{"files":"thunar"}}}"#,
        );
        runner.clear_commands();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let calls_hook = calls.clone();
        app.set_role_activate(move || {
            calls_hook.set(calls_hook.get() + 1);
            true
        });
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        let cmd = last_command(&runner);
        assert_eq!(cmd.name, "sh");
        assert_eq!(cmd.args, vec!["-c", "thunar"]);
        assert_eq!(calls.get(), 0);
        // Parked window whose claim move failed: never Activate the
        // hidden window — fall through to the cold launch.
        write_store(&cfg, "desktop.json", r#"{"desktop":{"apps":{}}}"#);
        runner.clear_commands();
        let acts = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let acts_hook = acts.clone();
        app.set_role_activate(move || {
            acts_hook.set(acts_hook.get() + 1);
            true
        });
        app.set_role_claim_parked(|| false);
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        assert_eq!(acts.get(), 0, "failed claim must not Activate");
        assert_eq!(last_command(&runner).name, "nautilus");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absolute_nautilus_path_uses_warm_service_but_args_do_not() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-activate-path");
        let cfg = conf_env(&dir);
        let runner = FakeRunner::new();
        runner.path("nautilus", true);
        runner.path("/usr/bin/nautilus", true);
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
        );
        assert!(can_activate_service(
            "files",
            "/usr/bin/nautilus",
            &[],
            false
        ));
        assert!(can_activate_service("files", "  nautilus  ", &[], false));
        assert!(can_activate_service(
            "files",
            "org.gnome.Nautilus",
            &[],
            false
        ));
        // Flags keep their meaning: --new-window is not the warm-service path.
        assert!(!can_activate_service("files", "nautilus", &[], true));
        assert!(!can_activate_service(
            "files",
            "nautilus --new-window",
            &[],
            false
        ));
        assert!(!can_activate_service("files", "thunar", &[], false));
        assert!(!can_activate_service(
            "files",
            "nautilus",
            &["-e".to_string()],
            false
        ));

        write_store(
            &cfg,
            "desktop.json",
            r#"{"desktop":{"apps":{"files":"/usr/bin/nautilus"}}}"#,
        );
        let calls = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let calls_hook = calls.clone();
        app.set_role_activate(move || {
            calls_hook.set(calls_hook.get() + 1);
            true
        });
        app.set_role_claim_parked(|| true);
        assert_eq!(
            app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
            EXIT_OK
        );
        assert_eq!(
            calls.get(),
            1,
            "absolute nautilus path must use the warm service"
        );
        assert!(runner.commands().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn desktop_id_with_new_window_normalizes_and_launches_nautilus() {
        let _guard = process_lock().lock().unwrap();
        let dir = temp_dir("role-desktop-id");
        let cfg = conf_env(&dir);
        for flags in ["", " --new-window", " -w"] {
            let runner = FakeRunner::new();
            runner.path("nautilus", true);
            let (mut app, _, _) = test_app(
                runner.clone(),
                &[("HOME", dir.to_str().unwrap()), ("XDG_CONFIG_HOME", &cfg)],
            );
            let acts = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let acts_hook = acts.clone();
            app.set_role_activate(move || {
                acts_hook.set(acts_hook.get() + 1);
                true
            });
            let claims = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let claims_hook = claims.clone();
            app.set_role_claim_parked(move || {
                claims_hook.set(claims_hook.get() + 1);
                true
            });
            write_store(
                &cfg,
                "desktop.json",
                &format!(r#"{{"desktop":{{"apps":{{"files":"org.gnome.Nautilus{flags}"}}}}}}"#),
            );
            assert_eq!(
                app_role_verb(&mut app, &["app-role".to_string(), "files".to_string()]),
                EXIT_OK,
                "flags={flags:?}"
            );
            if flags.is_empty() {
                assert_eq!(claims.get(), 1, "bare desktop id claims the parked window");
                assert_eq!(acts.get(), 1, "bare desktop id activates the service");
                assert!(runner.commands().is_empty(), "{:?}", runner.commands());
            } else {
                // --new-window/-w want a fresh window: no claim/activate, but
                // the cold argv must be the normalized binary, never the
                // non-executable desktop id through a shell.
                assert_eq!(claims.get(), 0);
                assert_eq!(acts.get(), 0);
                let cmd = last_command(&runner);
                assert_eq!(cmd.name, "nautilus", "flags={flags:?}");
                let expect = if flags.trim() == "-w" {
                    "-w"
                } else {
                    "--new-window"
                };
                assert_eq!(cmd.args, vec![expect], "flags={flags:?}");
            }
        }
        // The prewarm script accepts the same grammar; it resolves to nautilus.
        assert_eq!(
            parse_nautilus("org.gnome.Nautilus")
                .map(|l| l.program)
                .as_deref(),
            Some("nautilus")
        );
        assert_eq!(
            parse_nautilus("org.gnome.Nautilus --new-window")
                .map(|l| l.program)
                .as_deref(),
            Some("nautilus")
        );
        assert!(parse_nautilus("org.gnome.Nautilus --quit").is_none());
        assert!(parse_nautilus("thunar").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
