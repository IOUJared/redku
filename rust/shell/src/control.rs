//! The reference control surface over the socket transport (Go
//! `control.go`): menu close-all, per-edge bar reveal, audio/brightness
//! steps, lock status, and the Hub open/close verbs. Volume steps 5% of
//! the [0,1] range and brightness 5 of [0,100], the reference literals.

use std::path::PathBuf;

use crate::daemon::Daemon;
use crate::lifecycle::actions;

/// The four frame edges plus "all".
pub const BAR_EDGES: &[&str] = &["top", "bottom", "left", "right", "all"];
/// The three reveal operations a bar edge accepts.
pub const BAR_ACTIONS: &[&str] = &["toggle", "reveal", "hide"];

/// Validates a `bar <edge> <action>` pair.
pub fn parse_bar_edge(args: &[String]) -> Option<(String, String)> {
    if args.len() != 2 {
        return None;
    }
    if !BAR_EDGES.contains(&args[0].as_str()) || !BAR_ACTIONS.contains(&args[1].as_str()) {
        return None;
    }
    Some((args[0].clone(), args[1].clone()))
}

/// wpctl argv for an audio subcommand: up/down step 5%, up clamps at 1.0,
/// mute toggles. Matches the media-key binds.
pub fn audio_argv(sub: &str) -> Option<Vec<String>> {
    match sub {
        "up" => Some(
            ["set-volume", "-l", "1", "@DEFAULT_AUDIO_SINK@", "5%+"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        "down" => Some(
            ["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        "mute" => Some(
            ["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        ),
        _ => None,
    }
}

/// redku-cmd-brightness argv for a brightness subcommand (5 of 0..100).
pub fn brightness_argv(sub: &str) -> Option<Vec<String>> {
    match sub {
        "up" => Some(vec!["+5".to_string()]),
        "down" => Some(vec!["-5".to_string()]),
        _ => None,
    }
}

fn run_command(program: &str, argv: &[String]) -> Result<(), String> {
    let status = std::process::Command::new(program)
        .args(argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("exit status {status}"))
    }
}

/// Runs a volume change. The output cue fires for every up/down/mute, even
/// when the sink change itself fails.
pub fn audio(daemon: &Daemon, sub: &str) -> String {
    audio_with(daemon, sub, &run_command)
}

pub fn audio_with<F>(daemon: &Daemon, sub: &str, run: &F) -> String
where
    F: Fn(&str, &[String]) -> Result<(), String>,
{
    let argv = match audio_argv(sub) {
        Some(argv) => argv,
        None => return "err audio: expected up, down, or mute".to_string(),
    };
    daemon.play_sound("volume-change");
    match run("wpctl", &argv) {
        Ok(()) => "ok".to_string(),
        Err(err) => format!("err audio: {err}"),
    }
}

/// Runs a backlight change through the shared brightness helper.
pub fn brightness(sub: &str) -> String {
    brightness_with(sub, &run_command)
}

pub fn brightness_with<F>(sub: &str, run: &F) -> String
where
    F: Fn(&str, &[String]) -> Result<(), String>,
{
    let argv = match brightness_argv(sub) {
        Some(argv) => argv,
        None => return "err brightness: expected up or down".to_string(),
    };
    match run("redku-cmd-brightness", &argv) {
        Ok(()) => "ok".to_string(),
        Err(err) => format!("err brightness: {err}"),
    }
}

/// Lock status accepts only generation- and session-bound compositor
/// proof. A marker from a killed or different-session locker is stale and
/// removed.
pub fn is_locked() -> bool {
    is_locked_at(&actions::lock_marker(), &actions::lock_proof_valid)
}

pub fn is_locked_at(marker: &std::path::Path, proof_valid: &dyn Fn() -> bool) -> bool {
    if !marker.exists() {
        return false;
    }
    if !proof_valid() {
        let _ = std::fs::remove_file(marker);
        return false;
    }
    true
}

/// Closes every open menu on the active monitor (reference close-all).
pub fn menu_close(daemon: &Daemon) -> String {
    daemon.ensure_component("shell");
    daemon_shell_ipc(daemon, "closeAllMenus", &[daemon.active_monitor()])
}

/// Drives the per-edge bar reveal state. The shell exposes no setBar IPC
/// yet, so this emits the call and it no-ops pending that surface; do not
/// invent a shell IPC function here.
pub fn bar_toggle(daemon: &Daemon, edge: &str, action: &str) -> String {
    daemon.ensure_component("shell");
    daemon_shell_ipc(
        daemon,
        "setBar",
        &[
            daemon.active_monitor(),
            edge.to_string(),
            action.to_string(),
        ],
    )
}

/// The daemon-aware shellIpc: the owning chunk's hook wins, else the qs
/// client (Go's package-var seam, per-daemon here).
pub fn daemon_shell_ipc(daemon: &Daemon, func: &str, args: &[String]) -> String {
    if let Ok(hooks) = daemon.hooks.lock() {
        if let Some(hook) = hooks.shell_ipc.as_ref() {
            return hook(func, args);
        }
    }
    let refs: Vec<&str> = args.iter().map(|arg| arg.as_str()).collect();
    actions::shell_ipc(func, &refs)
}

/// The GPUI Hub binary name (packaged beside the daemon).
pub const GPUI_HUB_BIN: &str = "redku-hub-ui";

/// First executable `name` on `paths`, if any.
fn find_executable_on_path(name: &str, paths: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    for dir in paths {
        let candidate = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&candidate) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some(candidate);
            }
        }
    }
    None
}

/// `redku-hub-ui` on PATH: the GPUI Hub is the shipped frontend when the
/// binary is installed; the QS Hub below remains the fallback.
pub fn gpui_hub_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    find_executable_on_path(GPUI_HUB_BIN, std::env::split_paths(&path_var))
}

/// True when a /proc cmdline's argv0 basename is the GPUI Hub.
fn cmdline_is_gpui_hub(cmdline: &[u8]) -> bool {
    let argv0 = cmdline.split(|b| *b == 0).next().unwrap_or(&[]);
    let base = argv0.rsplit(|b| *b == b'/').next().unwrap_or(&[]);
    std::str::from_utf8(base) == Ok(GPUI_HUB_BIN)
}

/// Pids of running GPUI Hub processes (the daemon itself excluded).
fn gpui_hub_pids() -> Vec<u32> {
    let me = std::process::id();
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) {
            if cmdline_is_gpui_hub(&cmdline) {
                pids.push(pid);
            }
        }
    }
    pids
}

/// qs selector for the Hub: by repo path in a checkout, by config name
/// when deployed.
pub fn hub_select() -> Vec<String> {
    hub_select_with(&actions::shell_dir())
}

pub fn hub_select_with(shell_dir: &str) -> Vec<String> {
    if !shell_dir.is_empty() {
        let path = PathBuf::from(shell_dir)
            .join("..")
            .join("hub")
            .join("quickshell");
        vec!["-p".to_string(), path.to_string_lossy().into_owned()]
    } else {
        vec!["-c".to_string(), "hub".to_string()]
    }
}

fn qs_run(argv: &[String]) -> bool {
    std::process::Command::new("qs")
        .args(argv)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Points a running Hub at a section; true when an instance answered.
pub fn hub_nav(section: &str) -> bool {
    let mut argv = hub_select();
    argv.extend(
        ["ipc", "call", "nav", "open", section]
            .iter()
            .map(|s| s.to_string()),
    );
    qs_run(&argv)
}

/// A running Hub answers its nav ipc.
pub fn hub_alive() -> bool {
    let mut argv = hub_select();
    argv.extend(
        ["ipc", "call", "nav", "section"]
            .iter()
            .map(|s| s.to_string()),
    );
    qs_run(&argv)
}

/// Brings the Hub window to the focused workspace (app-id targeting is
/// unambiguous: the Hub is the only floating org.quickshell client).
#[allow(dead_code)]
pub fn hub_raise(daemon: &Daemon) {
    let _ = daemon
        .wmc
        .act(redku_wm_protocol::ACTION_APP_FOCUS, &["org.quickshell"]);
}

/// Hub open/close. When the GPUI Hub (`redku-hub-ui`) is installed it is
/// the frontend: open focuses the running instance (app-id) or spawns
/// it detached; close SIGTERMs it. The section argument has no GPUI nav
/// ipc yet and is ignored on that path. Without the binary, the QS Hub
/// keeps the reference behavior: open on a running Hub navigates and
/// raises; on a cold Hub it spawns the single flock-guarded instance
/// (-o keeps the lock fd out of the Hub's children) and then navigates.
/// Fire-and-forget.
pub fn hub(daemon: &Daemon, sub: &str, section: &str) -> String {
    match sub {
        "open" => {
            let wmc = std::sync::Arc::clone(&daemon.wmc);
            let section = section.to_string();
            std::thread::spawn(move || {
                if let Some(path) = gpui_hub_path() {
                    if !gpui_hub_pids().is_empty() {
                        let _ = wmc.act(redku_wm_protocol::ACTION_APP_FOCUS, &[GPUI_HUB_BIN]);
                        return;
                    }
                    let mut child = match std::process::Command::new(path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                    {
                        Ok(child) => child,
                        Err(_) => return,
                    };
                    let _ = child.wait();
                    return;
                }
                if hub_alive() {
                    if !section.is_empty() {
                        hub_nav(&section);
                    }
                    let _ = wmc.act(redku_wm_protocol::ACTION_APP_FOCUS, &["org.quickshell"]);
                    return;
                }
                let mut argv: Vec<String> = ["-n", "-o", "/tmp/redku-hub.lock", "qs"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                argv.extend(hub_select());
                let mut child = match std::process::Command::new("flock").args(&argv).spawn() {
                    Ok(child) => child,
                    Err(_) => return,
                };
                if !section.is_empty() {
                    for _ in 0..40 {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        if hub_nav(&section) {
                            break;
                        }
                    }
                }
                let _ = child.wait();
            });
            "ok".to_string()
        }
        "close" => {
            std::thread::spawn(move || {
                if gpui_hub_path().is_some() {
                    for pid in gpui_hub_pids() {
                        let _ = std::process::Command::new("kill")
                            .args(["-TERM", &pid.to_string()])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                    }
                    return;
                }
                let mut argv = hub_select();
                argv.extend(
                    ["ipc", "call", "hub", "close"]
                        .iter()
                        .map(|s| s.to_string()),
                );
                qs_run(&argv);
            });
            "ok".to_string()
        }
        _ => "err hub: expected open [section] or close".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type RecordedCalls = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    #[test]
    fn parse_bar_edge_grammar() {
        // Mirrors control_test.go's TestParseBarEdge.
        for edge in ["top", "bottom", "left", "right", "all"] {
            for action in ["toggle", "reveal", "hide"] {
                let got = parse_bar_edge(&[edge.to_string(), action.to_string()]);
                assert_eq!(got, Some((edge.to_string(), action.to_string())));
            }
        }
        for args in [
            vec![],
            vec!["left".to_string()],
            vec!["left".into(), "toggle".into(), "extra".into()],
            vec!["sideways".into(), "toggle".into()],
            vec!["left".into(), "sideways".into()],
            vec!["toggle".into(), "left".into()],
        ] {
            assert!(parse_bar_edge(&args).is_none(), "{args:?} accepted");
        }
    }

    #[test]
    fn audio_argv_literals() {
        let cases: &[(&str, &[&str])] = &[
            (
                "up",
                &["set-volume", "-l", "1", "@DEFAULT_AUDIO_SINK@", "5%+"],
            ),
            ("down", &["set-volume", "@DEFAULT_AUDIO_SINK@", "5%-"]),
            ("mute", &["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]),
        ];
        for (sub, want) in cases {
            let got = audio_argv(sub).expect("known sub");
            assert_eq!(got.join(" "), want.join(" "), "{sub}");
        }
        assert!(audio_argv("sideways").is_none());
    }

    #[test]
    fn brightness_argv_literals() {
        assert_eq!(brightness_argv("up").unwrap(), vec!["+5".to_string()]);
        assert_eq!(brightness_argv("down").unwrap(), vec!["-5".to_string()]);
        assert!(brightness_argv("sideways").is_none());
    }

    #[test]
    fn audio_plays_cue_even_when_wpctl_fails() {
        let daemon = Daemon::new();
        let played = Arc::new(Mutex::new(Vec::new()));
        let recorded = played.clone();
        daemon.install_hooks(move |hooks| {
            hooks.play_sound = Some(Arc::new(move |name: &str| {
                recorded.lock().unwrap().push(name.to_string());
            }));
        });
        let seen: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let reply = audio_with(&daemon, "up", &move |program: &str, argv: &[String]| {
            seen2
                .lock()
                .unwrap()
                .push((program.to_string(), argv.to_vec()));
            Err("wpctl broke".to_string())
        });
        assert_eq!(reply, "err audio: wpctl broke");
        assert_eq!(played.lock().unwrap().as_slice(), ["volume-change"]);
        let calls = seen.lock().unwrap();
        assert_eq!(calls[0].0, "wpctl");
        assert_eq!(
            calls[0].1.join(" "),
            "set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+"
        );
    }

    #[test]
    fn is_locked_clears_stale_marker() {
        // Mirrors control_test.go's TestLockStatus against temp files.
        let dir = std::env::temp_dir().join(format!("redku-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("qylock.test.locked");
        assert!(!is_locked_at(&marker, &|| false), "no marker is unlocked");
        std::fs::write(&marker, b"").unwrap();
        assert!(
            !is_locked_at(&marker, &|| false),
            "stale marker is unlocked"
        );
        assert!(!marker.exists(), "stale marker cleared");
        std::fs::write(&marker, b"token\n").unwrap();
        assert!(is_locked_at(&marker, &|| true));
        std::fs::remove_file(&marker).ok();
    }

    #[test]
    fn hub_select_by_checkout_and_deployed() {
        let dev = hub_select_with("/repo/ryoku/shell");
        assert_eq!(dev[0], "-p");
        assert!(dev[1].ends_with("hub/quickshell"), "{dev:?}");
        assert_eq!(
            hub_select_with(""),
            vec!["-c".to_string(), "hub".to_string()]
        );
    }

    #[test]
    fn gpui_hub_cmdline_matching() {
        assert!(cmdline_is_gpui_hub(b"/usr/bin/redku-hub-ui\0"));
        assert!(cmdline_is_gpui_hub(b"redku-hub-ui\0--flag\0"));
        assert!(!cmdline_is_gpui_hub(b"/usr/bin/redku-shell\0daemon\0"));
        assert!(!cmdline_is_gpui_hub(b"/usr/bin/redku-hub-ui2\0"));
        assert!(!cmdline_is_gpui_hub(b""));
    }

    #[test]
    fn gpui_hub_path_requires_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("redku-hub-path-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let candidate = dir.join(GPUI_HUB_BIN);
        std::fs::write(&candidate, b"#!/bin/sh\n").expect("write candidate");
        // Not executable yet: not found.
        assert_eq!(
            find_executable_on_path(GPUI_HUB_BIN, std::iter::once(dir.clone())),
            None
        );
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755))
            .expect("chmod candidate");
        assert_eq!(
            find_executable_on_path(GPUI_HUB_BIN, std::iter::once(dir.clone())),
            Some(candidate.clone())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
