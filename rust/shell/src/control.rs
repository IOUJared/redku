//! The reference control surface over the socket transport (Go
//! `control.go`): menu close-all, per-edge bar reveal, audio/brightness
//! steps, lock status, and the Hub open/close verbs. The media keys
//! and the bar's wheel land on the same grid: up/down compute the
//! grid in-process from a live wpctl read (never the OSD cache, which
//! external changes bypass), then fork one `wpctl set-volume`;
//! brightness steps through its shared helper.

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

/// The invocation carrying out an audio subcommand that needs no grid:
/// mute toggles the sink itself. Up/down are computed by
/// [`audio_with`] from a live level read (see [`volume_grid_next`]).
pub fn audio_cmd(sub: &str) -> Option<(&'static str, Vec<String>)> {
    match sub {
        "mute" => Some((
            "wpctl",
            ["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        )),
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

/// Next grid level in whole percent, ported line-for-line from
/// `system/hardware/audio/redku-volume`: snap a reading within one
/// point of a grid level onto it first (step >= 4 only), then step up
/// or down to the next grid line, clamped to 0..max (100, or 150 with
/// boost). `cur` is the live-read level rounded to whole percent.
pub fn volume_grid_next(cur: i64, step: i64, boost: bool, up: bool) -> i64 {
    let step = step.clamp(1, 20);
    let max = if boost { 150 } else { 100 };
    let mut cur = cur;
    if step >= 4 {
        let nearest = ((cur + step / 2) / step) * step;
        if (cur - nearest).abs() <= 1 {
            cur = nearest;
        }
    }
    let next = if up {
        (cur / step) * step + step
    } else {
        ((cur + step - 1) / step) * step - step
    };
    next.clamp(0, max)
}

/// (step, boost) from the settings store, mirroring the script's jq:
/// a numeric volumeStep floors and clamps to 1..20, anything else
/// falls back to the shipped 5; boost is `audio.boost` or the legacy
/// `qsbar.audioBoost`.
fn volume_step_boost() -> (i64, bool) {
    let boost = crate::settings::bool_at_global("audio.boost")
        || crate::settings::bool_at_global("qsbar.audioBoost");
    let step = crate::settings::global_store()
        .and_then(|s| {
            let raw = s.raw_snapshot();
            let v = raw.get("audio").and_then(|a| a.get("volumeStep"));
            match v {
                Some(serde_json::Value::Number(n)) => {
                    n.as_f64().map(|f| (f.floor() as i64).clamp(1, 20))
                }
                _ => None,
            }
        })
        .unwrap_or(5);
    (step, boost)
}

pub fn audio_with<F>(daemon: &Daemon, sub: &str, run: &F) -> String
where
    F: Fn(&str, &[String]) -> Result<(), String>,
{
    if !matches!(sub, "up" | "down" | "mute") {
        return "err audio: expected up, down, or mute".to_string();
    }
    daemon.play_sound("volume-change");
    // Up/down read the sink level live on every press. The OsdState
    // cache is refreshed only after the daemon's own verbs, so an
    // external change (pavucontrol, the mute bind's direct wpctl,
    // hardware knobs) leaves it stale: computing from it would move
    // volume the wrong way on "up". One get-volume fork per press is
    // the script's own cost; the win is dropping jq/awk/bash.
    // `seeded` carries the level this press just set (with the mute
    // state the live read saw, which a volume set does not toggle), so
    // the OSD publish after a successful set needs no second sink
    // read: daemon forks per up/down press are get, set, and the
    // source half of the publish.
    let mut seeded: Option<(f64, bool)> = None;
    let (program, argv) = if sub == "mute" {
        match audio_cmd(sub) {
            Some(cmd) => cmd,
            None => return "err audio: expected up, down, or mute".to_string(),
        }
    } else {
        let Some((value, muted)) = crate::media::osd::read_wpctl_volume("@DEFAULT_AUDIO_SINK@")
        else {
            return "err audio: wpctl get-volume failed".to_string();
        };
        let (step, boost) = volume_step_boost();
        let cur = (value * 100.0 + 0.5) as i64;
        let next = volume_grid_next(cur, step, boost, sub == "up");
        seeded = Some((next as f64 / 100.0, muted));
        let lim = if boost { "1.5" } else { "1" };
        (
            "wpctl",
            vec![
                "set-volume".to_string(),
                "-l".to_string(),
                lim.to_string(),
                "@DEFAULT_AUDIO_SINK@".to_string(),
                format!("{next}%"),
            ],
        )
    };
    match run(program, &argv) {
        Ok(()) => {
            if let Some(osd) = daemon.osd() {
                match seeded {
                    Some((value, muted)) => osd.refresh_audio_after_sink_set(value, muted),
                    None => osd.refresh_audio(),
                }
            }
            "ok".to_string()
        }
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
pub(crate) fn find_executable_on_path(
    name: &str,
    paths: impl Iterator<Item = PathBuf>,
) -> Option<PathBuf> {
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

/// `redku-hub-ui` on PATH: the GPUI Hub is the only frontend.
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

/// Socket of the preloaded Hub instance (see hub-ui `--preload`).
fn hub_sock_path() -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    Some(PathBuf::from(runtime).join("redku-hub-ui.sock"))
}

/// Sends one command line (`show`/`hide`/`quit`) to the preloaded
/// Hub instance. False when no preload listener is reachable (a
/// plain visible instance, or none at all).
fn hub_signal(cmd: &str) -> bool {
    use std::io::Write;
    let Some(path) = hub_sock_path() else {
        return false;
    };
    let Ok(mut conn) = std::os::unix::net::UnixStream::connect(&path) else {
        return false;
    };
    let _ = conn.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    conn.write_all(cmd.as_bytes()).is_ok() && conn.write_all(b"\n").is_ok()
}

/// True when a running Hub process was started with `--preload`
/// (the supervised resident instance; its window starts hidden).
fn gpui_hub_preload_running() -> bool {
    gpui_hub_pids().iter().any(|pid| {
        std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|raw| raw.split(|b| *b == 0).any(|arg| arg == b"--preload"))
            .unwrap_or(false)
    })
}

/// The window id of the Hub window in a wm snapshot, if mapped.
fn hub_window_addr(windows: &[redku_wm_protocol::Window]) -> Option<String> {
    windows
        .iter()
        .find(|window| window.app_id == GPUI_HUB_BIN)
        .map(|window| window.id.clone())
}

fn daemon_hub_window_addr(daemon: &Daemon) -> Option<String> {
    hub_window_addr(&daemon.wm_cache.windows_snapshot())
}

/// Hub open/close. The GPUI Hub (`redku-hub-ui`) is the only frontend:
/// with a preloaded resident instance (the supervised `hub`
/// component, window parked on `special:hub` by rule), open signals
/// show and summons it to the current workspace, close parks it back
/// with window.hide; otherwise open focuses the running instance
/// (app-id) or spawns it detached (then summons), and close SIGTERMs
/// it. The section argument has no GPUI nav ipc yet and is ignored.
/// Fire-and-forget.
pub fn hub(daemon: &Daemon, sub: &str, section: &str) -> String {
    if let Ok(hooks) = daemon.hooks.lock() {
        if let Some(hook) = hooks.hub.clone() {
            return hook(daemon, sub, section);
        }
    }
    match sub {
        "open" => {
            let Some(path) = gpui_hub_path() else {
                return "err hub: redku-hub-ui is not installed".to_string();
            };
            let wmc = std::sync::Arc::clone(&daemon.wmc);
            std::thread::spawn(move || {
                if !gpui_hub_pids().is_empty() {
                    if gpui_hub_preload_running() {
                        // Resident preload parked on special:hub:
                        // signal show (retry briefly while it
                        // finishes starting), then summon it here.
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(5);
                        loop {
                            if hub_signal("show") {
                                break;
                            }
                            if std::time::Instant::now() >= deadline {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                        // Summon may need retries: after an X-close
                        // the show signal recreates the window on
                        // special:hub first, and summon by title
                        // fails until it maps.
                        let summon_deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(5);
                        loop {
                            if wmc
                                .act(redku_wm_protocol::ACTION_WINDOW_SUMMON, &["Redku Hub"])
                                .is_ok()
                            {
                                break;
                            }
                            if std::time::Instant::now() >= summon_deadline {
                                let _ =
                                    wmc.act(redku_wm_protocol::ACTION_APP_FOCUS, &[GPUI_HUB_BIN]);
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                    } else {
                        let _ = wmc.act(redku_wm_protocol::ACTION_APP_FOCUS, &[GPUI_HUB_BIN]);
                    }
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
                // The window rule parks the fresh window on
                // special:hub; summon it as soon as it maps.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    if wmc
                        .act(redku_wm_protocol::ACTION_WINDOW_SUMMON, &["Redku Hub"])
                        .is_ok()
                    {
                        break;
                    }
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                let _ = child.wait();
            });
            "ok".to_string()
        }
        "close" => {
            let daemon_arc = daemon.arc();
            std::thread::spawn(move || {
                if gpui_hub_preload_running() {
                    // Resident preload: park the window back on the
                    // hide workspace; the process stays alive.
                    let _ = hub_signal("hide");
                    if let Some(daemon) = daemon_arc {
                        let wmc = std::sync::Arc::clone(&daemon.wmc);
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(2);
                        loop {
                            match daemon_hub_window_addr(&daemon) {
                                Some(addr)
                                    if wmc
                                        .act(redku_wm_protocol::ACTION_WINDOW_HIDE, &[&addr])
                                        .is_ok() =>
                                {
                                    break;
                                }
                                _ if std::time::Instant::now() >= deadline => break,
                                _ => std::thread::sleep(std::time::Duration::from_millis(150)),
                            }
                        }
                    }
                    return;
                }
                if gpui_hub_path().is_some() {
                    for pid in gpui_hub_pids() {
                        let _ = std::process::Command::new("kill")
                            .args(["-TERM", &pid.to_string()])
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status();
                    }
                }
            });
            "ok".to_string()
        }
        _ => "err hub: expected open [section] or close".to_string(),
    }
}

/// The cheatsheet overlay command (`qs -c keys`). Kept in one place so the
/// daemon verb and QML never carry separate copies of the launch line.
pub fn cheatsheet_command() -> &'static str {
    "pkill -x -f 'qs -c keys' 2>/dev/null || flock -n -o /tmp/redku-keys.lock qs -c keys"
}

/// Toggles the keys overlay straight from the daemon: no Quickshell IPC
/// round-trip is needed, so Super+K works while the main shell is still
/// loading after login. The child is reaped on a detached thread.
pub fn cheatsheet_toggle(daemon: &Daemon) -> String {
    if let Ok(hooks) = daemon.hooks.lock() {
        if let Some(hook) = hooks.cheatsheet.clone() {
            return hook(daemon);
        }
    }
    match std::process::Command::new("sh")
        .arg("-c")
        .arg(cheatsheet_command())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            "ok".to_string()
        }
        Err(err) => format!("err cheatsheet: {err}"),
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
    fn audio_cmd_literals() {
        // Only mute still maps to a fixed invocation; up/down are
        // computed from the live level (see volume_grid_next tests).
        let (program, argv) = audio_cmd("mute").expect("mute sub");
        assert_eq!(program, "wpctl");
        assert_eq!(argv.join(" "), "set-mute @DEFAULT_AUDIO_SINK@ toggle");
        assert!(audio_cmd("up").is_none());
        assert!(audio_cmd("down").is_none());
        assert!(audio_cmd("sideways").is_none());
    }

    #[test]
    fn volume_grid_table_matches_script() {
        // (cur, step, boost, up) -> next, mirroring redku-volume:
        // snap within 1pt for step>=4, next grid line, clamp 0/max.
        let cases: &[(i64, i64, bool, bool, i64)] = &[
            (40, 5, false, true, 45),
            (40, 5, false, false, 35),
            (42, 5, false, true, 45),  // between lines: up to next
            (42, 5, false, false, 40), // between lines: down to prev
            (41, 5, false, true, 45),  // within 1pt of 40: snaps, full step
            (41, 5, false, false, 35), // snapped to 40, then down a step
            (66, 5, false, true, 70),  // one-point read drift snaps to 65
            (41, 3, false, true, 42),  // step<4: no snap tolerance
            (41, 3, false, false, 39),
            (0, 5, false, false, 0),
            (3, 5, false, false, 0),
            (98, 5, false, true, 100),
            (100, 5, false, true, 100),
            (100, 5, true, true, 105),
            (148, 5, true, true, 150),
            (150, 5, true, true, 150),
            (80, 5, false, true, 85), // the stale-cache regression case
        ];
        for (cur, step, boost, up, want) in cases {
            assert_eq!(
                volume_grid_next(*cur, *step, *boost, *up),
                *want,
                "cur={cur} step={step} boost={boost} up={up}"
            );
        }
    }

    /// Install a stub `wpctl` first on PATH for one test. Returns the
    /// temp dir (keep alive); caller restores PATH after.
    fn stub_wpctl(dir_name: &str, get_volume_line: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("redku-vol-test-{}-{dir_name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = format!(
            "#!/bin/bash\necho \"$@\" >>\"${{WPCTL_STUB_LOG:-/dev/null}}\"\ncase \"$1\" in\nget-volume) echo '{get_volume_line}';;\nset-volume) exit 0;;\nesac\n"
        );
        let path = dir.join("wpctl");
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    #[test]
    fn audio_up_reads_live_level_not_cache() {
        // Behavioural fail-before (transplants onto HEAD): the stub
        // reports 80% live while no OsdState cache was ever populated
        // (a cache read would compute from 0%). HEAD delegates to
        // `redku-volume up`, so the recorded invocation differs.
        let _guard = crate::settings::test_support::env_lock();
        let dir = stub_wpctl("live", "Volume: 0.80");
        let saved_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.clone()];
        paths.extend(std::env::split_paths(&saved_path));
        std::env::set_var("PATH", std::env::join_paths(&paths).unwrap());
        std::env::remove_var("WPCTL_STUB_LOG");

        let daemon = Daemon::new();
        let seen: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let reply = audio_with(&daemon, "up", &move |program: &str, argv: &[String]| {
            seen2
                .lock()
                .unwrap()
                .push((program.to_string(), argv.to_vec()));
            Ok(())
        });
        std::env::set_var("PATH", &saved_path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(reply, "ok");
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 1, "exactly one set invocation: {calls:?}");
        assert_eq!(calls[0].0, "wpctl");
        assert_eq!(
            calls[0].1.join(" "),
            "set-volume -l 1 @DEFAULT_AUDIO_SINK@ 85%"
        );
    }

    #[test]
    fn audio_up_seeds_osd_without_rereading_sink() {
        // The OSD publish after a successful set must not re-fork a
        // sink read the press already did live: the stub log shows
        // exactly one sink get-volume (the press) plus one source
        // get-volume (the publish's mic half), and the frame carries
        // the seeded level with the mute state the live read saw.
        // Against a tree that refreshes after the set, the sink count
        // is 2 and this fails.
        let _guard = crate::settings::test_support::env_lock();
        let dir = stub_wpctl("seed", "Volume: 0.80 [MUTED]");
        let log = dir.join("wpctl.log");
        let saved_path = std::env::var_os("PATH").unwrap_or_default();
        let saved_log = std::env::var_os("WPCTL_STUB_LOG");
        let mut paths = vec![dir.clone()];
        paths.extend(std::env::split_paths(&saved_path));
        std::env::set_var("PATH", std::env::join_paths(&paths).unwrap());
        std::env::set_var("WPCTL_STUB_LOG", &log);

        let daemon = Daemon::new();
        let osd = Arc::new(crate::media::osd::OsdState::new(Arc::new(
            crate::topics::StateTopic::new(),
        )));
        *daemon.osd_state.lock().unwrap() = Some(Arc::clone(&osd));
        let seen: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let reply = audio_with(&daemon, "up", &move |program: &str, argv: &[String]| {
            seen2
                .lock()
                .unwrap()
                .push((program.to_string(), argv.to_vec()));
            Ok(())
        });
        let frame = osd.frame_full();
        let calls = seen.lock().unwrap().clone();
        std::env::set_var("PATH", &saved_path);
        match saved_log {
            Some(value) => std::env::set_var("WPCTL_STUB_LOG", value),
            None => std::env::remove_var("WPCTL_STUB_LOG"),
        }
        let log_text = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(reply, "ok");
        assert_eq!(
            calls,
            vec![(
                "wpctl".to_string(),
                vec![
                    "set-volume".to_string(),
                    "-l".to_string(),
                    "1".to_string(),
                    "@DEFAULT_AUDIO_SINK@".to_string(),
                    "85%".to_string(),
                ]
            )]
        );
        let sink_gets = log_text
            .lines()
            .filter(|line| *line == "get-volume @DEFAULT_AUDIO_SINK@")
            .count();
        let source_gets = log_text
            .lines()
            .filter(|line| *line == "get-volume @DEFAULT_AUDIO_SOURCE@")
            .count();
        assert_eq!(sink_gets, 1, "sink read once per press, log: {log_text}");
        assert_eq!(source_gets, 1, "source read once for publish: {log_text}");
        assert_eq!(frame["volume"]["value"], serde_json::json!(0.85), "{frame}");
        assert_eq!(frame["volume"]["muted"], serde_json::json!(true), "{frame}");
        assert_eq!(frame["volume"]["seq"], serde_json::json!(1), "{frame}");
        assert_eq!(frame["mic"]["seq"], serde_json::json!(1), "{frame}");
    }

    #[test]
    fn brightness_argv_literals() {
        assert_eq!(brightness_argv("up").unwrap(), vec!["+5".to_string()]);
        assert_eq!(brightness_argv("down").unwrap(), vec!["-5".to_string()]);
        assert!(brightness_argv("sideways").is_none());
    }

    #[test]
    fn audio_plays_cue_even_when_runner_fails() {
        let _guard = crate::settings::test_support::env_lock();
        let dir = stub_wpctl("cue", "Volume: 0.40");
        let saved_path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![dir.clone()];
        paths.extend(std::env::split_paths(&saved_path));
        std::env::set_var("PATH", std::env::join_paths(&paths).unwrap());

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
        std::env::set_var("PATH", &saved_path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(reply, "err audio: wpctl broke");
        assert_eq!(played.lock().unwrap().as_slice(), ["volume-change"]);
        let calls = seen.lock().unwrap();
        assert_eq!(calls[0].0, "wpctl");
        assert_eq!(
            calls[0].1.join(" "),
            "set-volume -l 1 @DEFAULT_AUDIO_SINK@ 45%"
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
    fn hub_window_addr_by_app_id() {
        let windows = vec![
            redku_wm_protocol::Window {
                id: "0x1".to_string(),
                app_id: "firefox".to_string(),
                ..Default::default()
            },
            redku_wm_protocol::Window {
                id: "0x2".to_string(),
                app_id: GPUI_HUB_BIN.to_string(),
                ..Default::default()
            },
        ];
        assert_eq!(hub_window_addr(&windows).as_deref(), Some("0x2"));
        assert_eq!(hub_window_addr(&windows[..1]), None);
        assert_eq!(hub_window_addr(&[]), None);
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

    #[test]
    fn hub_signal_reaches_listener() {
        use std::io::{BufRead, BufReader};
        let _guard = crate::settings::test_support::env_lock();
        let saved = std::env::var_os("XDG_RUNTIME_DIR");
        let dir = std::env::temp_dir().join(format!("redku-hub-sig-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let sock = dir.join("redku-hub-ui.sock");
        let listener = std::os::unix::net::UnixListener::bind(&sock).expect("bind hub sock");
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        std::thread::spawn(move || {
            if let Ok((conn, _)) = listener.accept() {
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    let _ = tx.send(line.trim().to_string());
                }
            }
        });
        assert!(hub_signal("show"), "signal delivered");
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("listener received command");
        assert_eq!(got, "show");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!hub_signal("show"), "no listener after cleanup");
        match saved {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }
}
