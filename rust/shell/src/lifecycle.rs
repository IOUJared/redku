//! Daemon lifecycle (Go `daemon.go` core, `idlewatch.go`, `memwatch.go`,
//! `presence.go`, `voicewatch.go`, `lockrecovery.go`, `bootok.go`,
//! `filewatch.go`, `inotify.go`, `perfconfig.go`): crash-env scrubbing,
//! lock/takeover bootstrap, QML import path, component supervision with
//! stray reaping and the memory guard, palette idle-parking, presence,
//! the voxtype watcher, lock recovery, the boot-ok marker, and the
//! `register` entry that wires wm/session/sleepwake/presence/lock
//! recovery loops into a running daemon.

#[path = "actions.rs"]
pub mod actions;
#[path = "control.rs"]
pub mod control;
#[path = "qsruntime.rs"]
pub mod qsruntime;
#[path = "session.rs"]
pub mod session;
#[path = "sleepwake.rs"]
pub mod sleepwake;
#[path = "wmclient.rs"]
pub mod wmclient;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::watch;

use crate::daemon::{sock_path, Daemon};
use crate::topics::StateTopic;

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn prctl(option: i32, ...) -> i32;
}

const PR_SET_PDEATHSIG: i32 = 1;
const SIGKILL_PDEATH: i32 = 9;

// --- crash env --------------------------------------------------------------

/// Strips Quickshell's inherited crash-recovery handles so every `qs` we
/// spawn honours its `-c` config instead of relaunching the desktop's.
pub fn scrub_quickshell_crash_env() {
    for name in [
        "__QUICKSHELL_CRASH_INFO_FD",
        "__QUICKSHELL_CRASH_DUMP_PID",
        "__QUICKSHELL_CRASH_DUMP_FD",
        "__QUICKSHELL_CRASH_LOG_FD",
        "__QUICKSHELL_CRASH_SIGNAL",
    ] {
        std::env::remove_var(name);
    }
}

// --- performance.json helpers (perfconfig.go) -------------------------------

/// Reads one boolean opt-in from a performance.json body; anything
/// malformed or the wrong type is false.
#[allow(dead_code)]
pub fn parse_perf_flag(body: &[u8], key: &str) -> bool {
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(serde_json::Value::Object(map)) => {
            map.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
        }
        _ => false,
    }
}

/// `~/.config/redku`, honouring XDG_CONFIG_HOME. Empty only when the home
/// dir is unknowable.
pub fn ryoku_config_dir() -> String {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => match std::env::var_os("HOME") {
            Some(home) if !home.is_empty() => PathBuf::from(home).join(".config"),
            _ => return String::new(),
        },
    };
    base.join("redku").to_string_lossy().into_owned()
}

pub fn perf_path() -> String {
    let dir = ryoku_config_dir();
    if dir.is_empty() {
        return String::new();
    }
    Path::new(&dir)
        .join("performance.json")
        .to_string_lossy()
        .into_owned()
}

/// Reads one opt-in out of performance.json. A missing file is off.
#[allow(dead_code)]
pub fn perf_flag(key: &str) -> bool {
    let path = perf_path();
    if path.is_empty() {
        return false;
    }
    match std::fs::read(&path) {
        Ok(body) => parse_perf_flag(&body, key),
        Err(_) => false,
    }
}

/// `perf_flag` with an explicit default for optimisations that ship on.
pub fn perf_flag_default(key: &str, def: bool) -> bool {
    let path = perf_path();
    if path.is_empty() {
        return def;
    }
    let body = match std::fs::read(&path) {
        Ok(body) => body,
        Err(_) => return def,
    };
    match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(serde_json::Value::Object(map)) => match map.get(key).and_then(|v| v.as_bool()) {
            Some(value) => value,
            None => def,
        },
        _ => def,
    }
}

// --- components ---------------------------------------------------------------

pub struct Component {
    pub name: &'static str,
    pub persistent: bool,
}

/// One consolidated instance renders every surface in-process, replacing
/// the old per-surface configs. Always-on.
pub const COMPONENTS: &[Component] = &[
    Component {
        name: "shell",
        persistent: true,
    },
    // GPUI shell surfaces (redku-shell-ui): supervises beside the QS
    // shell and owns the OSD until the QS OSD stands down via env.
    Component {
        name: "shell-ui",
        persistent: true,
    },
    // GPUI Hub (redku-hub-ui --preload): resident hidden instance so
    // the first `hub open` shows instantly instead of paying a cold
    // process spawn; open/close signal it over its socket.
    Component {
        name: "hub",
        persistent: true,
    },
];

pub const SHELL_UI_BIN: &str = "redku-shell-ui";
/// Set to 1 in the QS shell's environment when the GPUI OSD owns
/// feedback, so the QML OSD stands down (Config.styleOwnsFeedback).
pub const SHELL_UI_OSD_ENV: &str = "REDKU_SHELL_UI_OSD";

/// Resolves the GPUI shell-ui binary: $REDKU_SHELL_UI_BIN, else a
/// sibling of the running daemon binary, else PATH.
pub fn shell_ui_binary() -> Option<PathBuf> {
    shell_ui_binary_in(
        std::env::var_os("REDKU_SHELL_UI_BIN").map(PathBuf::from),
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf)),
        std::env::var_os("PATH"),
    )
}

fn shell_ui_binary_in(
    override_path: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
    path_var: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let usable = |candidate: &Path| {
        std::fs::metadata(candidate)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if let Some(path) = override_path {
        if usable(&path) {
            return Some(path);
        }
    }
    if let Some(dir) = exe_dir {
        let sibling = dir.join(SHELL_UI_BIN);
        if usable(&sibling) {
            return Some(sibling);
        }
    }
    let path_var = path_var?;
    crate::lifecycle::control::find_executable_on_path(
        SHELL_UI_BIN,
        std::env::split_paths(&path_var),
    )
}

/// Resolves the GPUI Hub binary: a sibling of the running daemon
/// binary, else PATH (the packaged layout puts both in /usr/bin).
pub fn hub_ui_binary() -> Option<PathBuf> {
    hub_ui_binary_in(
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(PathBuf::from)),
        std::env::var_os("PATH"),
    )
}

fn hub_ui_binary_in(
    exe_dir: Option<PathBuf>,
    path_var: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = exe_dir {
        let sibling = dir.join(crate::lifecycle::control::GPUI_HUB_BIN);
        if std::fs::metadata(&sibling)
            .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
        {
            return Some(sibling);
        }
    }
    let path_var = path_var?;
    crate::lifecycle::control::find_executable_on_path(
        crate::lifecycle::control::GPUI_HUB_BIN,
        std::env::split_paths(&path_var),
    )
}

/// The GPUI OSD owns feedback when shell-ui will actually run.
pub fn shell_ui_enabled() -> bool {
    !component_disabled("shell-ui") && shell_ui_binary().is_some()
}

/// The one gate for the GPUI bar slice, used by every side: the
/// daemon sets `REDKU_SHELL_UI_BAR=1` in the qs and shell-ui
/// environments iff this holds (`qs_env`), the daemon's bar-media
/// publisher runs iff this holds (`bar_media::register_bar_media`),
/// its battery-topic watcher likewise (`battery::register_bar_battery`),
/// and shell-ui creates its bar windows from that same env. Pure, so
/// the rule is testable without touching env or disk.
fn bar_gate(shell_ui_on: bool, bar_disabled: bool, env_enabled: bool) -> bool {
    shell_ui_on && !bar_disabled && env_enabled
}

/// The bar is on unless the daemon env opts out (`0` or `false`).
fn bar_env_enabled(value: Option<&str>) -> bool {
    !matches!(value, Some("0") | Some("false"))
}

fn bar_env_opt_in() -> bool {
    bar_env_enabled(
        std::env::var(crate::media::bar_media::BAR_MEDIA_ENV)
            .ok()
            .as_deref(),
    )
}

/// Whether the GPUI bar owns the bar slots this session: shell-ui will
/// actually run, the `bar` component is not disabled in performance.json,
/// and the daemon env did not opt out (`REDKU_SHELL_UI_BAR=0`). Default
/// on; a missing shell-ui binary or a disabled component still leaves
/// QML owning the bar unchanged.
pub fn bar_enabled() -> bool {
    bar_gate(
        shell_ui_enabled(),
        component_disabled("bar"),
        bar_env_opt_in(),
    )
}

/// Pulls the "disabledComponents" array from a performance.json body.
/// `shell` is never returned: it is the whole desktop.
pub fn parse_disabled_components(body: &[u8]) -> HashSet<String> {
    let mut out = HashSet::new();
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(items) = value.get("disabledComponents").and_then(|v| v.as_array()) {
            for item in items {
                if let Some(name) = item.as_str() {
                    if name != "shell" {
                        out.insert(name.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Whether a component is turned off via performance.json. Missing file
/// disables nothing; `shell` is always on.
pub fn component_disabled(name: &str) -> bool {
    if name == "shell" {
        return false;
    }
    let path = perf_path();
    if path.is_empty() {
        return false;
    }
    match std::fs::read(&path) {
        Ok(body) => parse_disabled_components(&body).contains(name),
        Err(_) => false,
    }
}

fn starts_at_boot(component: &Component) -> bool {
    !component_disabled(component.name) && component.persistent
}

pub fn cap_dur(d: Duration, max: Duration) -> Duration {
    d.min(max)
}

// --- supervised process environment -------------------------------------------

pub const JEMALLOC_CONF: &str =
    "narenas:2,background_thread:true,dirty_decay_ms:5000,muzzy_decay_ms:5000";
pub const FRAME_CALLBACK_TIMEOUT_ENV: &str = "QT_WAYLAND_FRAME_CALLBACK_TIMEOUT";
pub const GC_TIME_LIMIT_ENV: &str = "QV4_GC_TIMELIMIT";

/// The environment for a supervised quickshell process: the daemon's own
/// plus the jemalloc tuning (unless pinned), Qt's frame-callback timeout
/// off (unless set), and the QML GC run-to-completion (unless set).
pub fn qs_env() -> Vec<String> {
    qs_env_with(shell_ui_enabled())
}

fn qs_env_with(enabled: bool) -> Vec<String> {
    // `enabled` is shell_ui_enabled() at the qs_env call site, so
    // this is exactly bar_enabled() without resolving twice.
    qs_env_inner(
        enabled,
        bar_gate(enabled, component_disabled("bar"), bar_env_opt_in()),
    )
}

fn qs_env_inner(enabled: bool, bar: bool) -> Vec<String> {
    let mut env: Vec<String> = std::env::vars_os()
        .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
        .collect();
    if std::env::var("MALLOC_CONF").unwrap_or_default().is_empty() {
        env.push(format!("MALLOC_CONF={JEMALLOC_CONF}"));
    }
    if std::env::var_os(FRAME_CALLBACK_TIMEOUT_ENV).is_none() {
        env.push(format!("{FRAME_CALLBACK_TIMEOUT_ENV}=0"));
    }
    if std::env::var_os(GC_TIME_LIMIT_ENV).is_none() {
        env.push(format!("{GC_TIME_LIMIT_ENV}=0"));
    }
    if enabled {
        env.retain(|entry| !entry.starts_with(&format!("{SHELL_UI_OSD_ENV}=")));
        env.push(format!("{SHELL_UI_OSD_ENV}=1"));
        env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_CLIPBOARD="));
        env.push("REDKU_SHELL_UI_CLIPBOARD=1".to_string());
        env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_CONFIRM="));
        env.push("REDKU_SHELL_UI_CONFIRM=1".to_string());
        env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_LAUNCHER="));
        env.push("REDKU_SHELL_UI_LAUNCHER=1".to_string());
        env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_POWER="));
        env.push("REDKU_SHELL_UI_POWER=1".to_string());
        if crate::dbus_services::notifications::notifications_daemon_enabled() {
            env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_NOTIFICATIONS="));
            env.push("REDKU_SHELL_UI_NOTIFICATIONS=1".to_string());
        }
        // Bar slice: set under the single `bar_enabled` predicate
        // (shell-ui resolving, `bar` not disabled, daemon env not
        // opting out), in both the qs and shell-ui environments (this
        // env goes to every supervised component). QML stands its
        // slots down only under this flag, and shell-ui creates bar
        // windows only from it, so gate-off (opt-out) leaves QML
        // owning the bar and gate-on without a resolvable shell-ui
        // strips it again below.
        if bar {
            env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_BAR="));
            env.push("REDKU_SHELL_UI_BAR=1".to_string());
        } else {
            env.retain(|entry| !entry.starts_with("REDKU_SHELL_UI_BAR="));
        }
    } else {
        for key in [
            SHELL_UI_OSD_ENV,
            "REDKU_SHELL_UI_CLIPBOARD",
            "REDKU_SHELL_UI_CONFIRM",
            "REDKU_SHELL_UI_LAUNCHER",
            "REDKU_SHELL_UI_POWER",
            "REDKU_SHELL_UI_NOTIFICATIONS",
            "REDKU_SHELL_UI_BAR",
        ] {
            env.retain(|entry| !entry.starts_with(&format!("{key}=")));
        }
    }
    env
}

pub fn surface_log(name: &str) -> PathBuf {
    let dir = actions::state_dir().join("redku").join("surfaces");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("{name}.log"))
}

pub fn tail_line(path: &Path) -> String {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return String::new(),
    };
    for line in text.trim_end_matches('\n').lines().rev() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    String::new()
}

pub fn tail_lines(path: &Path, n: usize) -> String {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return String::new(),
    };
    let lines: Vec<&str> = text.trim_end_matches('\n').lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

// --- QML import path ------------------------------------------------------------

/// Puts the shell config root (and home-installed plugins when the binary
/// runs from home or no system Ryoku.Ui plugin exists) on the import path
/// inherited by supervised Quickshell processes.
pub fn setup_qml_import_path() {
    let home = match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => return,
    };
    let config_root = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.join(".config"),
    };
    let shell_root = {
        let dir = actions::shell_dir();
        if dir.is_empty() {
            config_root.join("quickshell")
        } else {
            PathBuf::from(dir).join("quickshell")
        }
    };
    let mut dirs = vec![shell_root];
    let home_local = home.join(".local").join("lib").join("qt6").join("qml");
    let exe_home = std::env::current_exe()
        .map(|exe| exe.starts_with(&home))
        .unwrap_or(false);
    if exe_home || std::fs::metadata("/usr/lib/qt6/qml/Ryoku/Blobs/qmldir").is_err() {
        dirs.push(home_local);
    }
    let prefix = dirs
        .iter()
        .map(|dir| dir.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(":");
    for name in ["QML2_IMPORT_PATH", "QML_IMPORT_PATH"] {
        let mut value = prefix.clone();
        if let Ok(current) = std::env::var(name) {
            if !current.is_empty() {
                value.push(':');
                value.push_str(&current);
            }
        }
        std::env::set_var(name, value);
    }
}

// --- takeover / lock ------------------------------------------------------------

/// Whether a starting daemon displaces the incumbent: only a provably
/// stale one (identified, different instance, and we have an instance).
pub fn should_take_over(my_sig: &str, inc_sig: &str, ok: bool) -> bool {
    ok && !my_sig.is_empty() && inc_sig != my_sig
}

fn try_connect(path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

/// Asks the daemon at `path` for its compositor instance handle. `ok` is
/// false for an older binary that predates the verb.
pub fn daemon_signature(path: &Path) -> (String, bool) {
    use std::io::Write as _;
    let mut conn = match std::os::unix::net::UnixStream::connect(path) {
        Ok(conn) => conn,
        Err(_) => return (String::new(), false),
    };
    let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(1)));
    if conn.write_all(b"signature\n").is_err() {
        return (String::new(), false);
    }
    let mut buf = vec![0u8; 4096];
    let n = match conn.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return (String::new(), false),
    };
    let resp = String::from_utf8_lossy(&buf[..n]).trim().to_string();
    if resp.starts_with("err ") {
        return (String::new(), false);
    }
    (resp, true)
}

/// Tells the incumbent to quit and waits, bounded, for it to release the
/// socket. The incumbent reaps its supervised children on quit.
pub fn quit_stale_daemon(path: &Path) {
    use std::io::Write as _;
    if let Ok(mut conn) = std::os::unix::net::UnixStream::connect(path) {
        let _ = conn.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = conn.write_all(b"quit\n");
    }
    for _ in 0..30 {
        if !try_connect(path) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Takes the exclusive single-daemon lock, retrying briefly while a stale
/// daemon we just asked to quit lets go. The file must stay open for the
/// daemon's life (held in `Daemon`).
pub fn hold_daemon_lock(path: &Path) -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|err| format!("open {}: {err}", path.display()))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // SAFETY: fd is our lock file.
        let rc = unsafe { flock(file.as_raw_fd(), actions::LOCK_EX | actions::LOCK_NB) };
        if rc == 0 {
            return Ok(file);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "another redku-shell daemon holds {}",
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

// --- bootstrap / register --------------------------------------------------------

pub async fn bootstrap(daemon: &Daemon) -> Result<(), String> {
    // The provider (not this daemon) binds to the live compositor; its
    // opaque per-session instance handle is what takeover compares.
    let path = sock_path();
    if try_connect(&path) {
        let caps = daemon.wmc.caps().unwrap_or_default();
        let (inc_instance, ok) = daemon_signature(&path);
        if !should_take_over(&caps.instance, &inc_instance, ok) {
            return Err(format!("a daemon is already running at {}", path.display()));
        }
        quit_stale_daemon(&path);
    }
    // A lock, not just the socket: a runtime dir cleaned under a live
    // daemon (or a removed socket file) must not yield two supervisors.
    let lock_path = PathBuf::from(format!("{}.lock", path.display()));
    let lock = hold_daemon_lock(&lock_path)?;
    daemon.hold_lock_file(lock);
    let _ = std::fs::remove_file(&path);

    setup_qml_import_path();
    qsruntime::spawn_runtime_janitor(daemon);
    if let Some(arc) = daemon.arc() {
        tokio::spawn(async move {
            start_components(arc).await;
        });
    }
    Ok(())
}

const STARTUP_STAGGER: Duration = Duration::from_millis(250);

async fn start_components(daemon: Arc<Daemon>) {
    reap_strays(&daemon).await;
    for component in COMPONENTS {
        if !starts_at_boot(component) {
            continue;
        }
        daemon.ensure_component(component.name);
        let mut quit_rx = daemon.quit_receiver();
        tokio::select! {
            _ = tokio::time::sleep(STARTUP_STAGGER) => {}
            changed = quit_rx.changed() => {
                if changed.is_err() || *quit_rx.borrow() {
                    return;
                }
            }
        }
    }
}

/// Wires the lifecycle-owned loops: wm topic watch, session calls,
/// presence, lock recovery, palette idle park, and the login1 sleep
/// guard. The voice watcher is per-dictation-session (voice_toggle) and
/// the memory watcher per supervised process.
pub fn register(daemon: &Daemon) {
    wmclient::start_wm(daemon);
    session::start_session(daemon);
    start_presence(daemon);
    start_lock_recovery(daemon);
    if let Some(arc) = daemon.arc() {
        if tokio::runtime::Handle::try_current().is_ok() {
            let park_daemon = arc.clone();
            tokio::spawn(async move {
                idle_park_loop(park_daemon).await;
            });
        }
    }
    sleepwake::start_sleep_wake(daemon);
}

// --- supervision --------------------------------------------------------------

fn configure_tokio_pdeathsig(command: &mut tokio::process::Command) {
    // SAFETY: as above.
    unsafe {
        command.pre_exec(|| {
            setpgid(0, 0);
            prctl(PR_SET_PDEATHSIG, SIGKILL_PDEATH as usize);
            Ok(())
        });
    }
}

/// Guarantees a supervisor task exists for a component.
pub fn ensure_component(daemon: &Daemon, name: &str) {
    if component_disabled(name) {
        return;
    }
    {
        let mut sup = match daemon.sup_state.lock() {
            Ok(sup) => sup,
            Err(_) => return,
        };
        if sup.sup.contains(name) {
            return;
        }
        sup.sup.insert(name.to_string());
    }
    let Some(arc) = daemon.arc() else {
        // Not owned by an Arc (a bare Daemon::new in a test): nothing can
        // outlive this call to supervise with.
        remove_supervisor(daemon, name);
        return;
    };
    if tokio::runtime::Handle::try_current().is_err() {
        remove_supervisor(daemon, name);
        return;
    }
    tokio::spawn(supervise(arc, name.to_string()));
}

fn remove_supervisor(daemon: &Daemon, name: &str) {
    if let Ok(mut sup) = daemon.sup_state.lock() {
        sup.sup.remove(name);
    }
}

async fn sleep_or_quit(daemon: &Daemon, dur: Duration) {
    let mut quit = daemon.quit_receiver();
    tokio::select! {
        _ = tokio::time::sleep(dur) => {}
        changed = quit.changed() => { let _ = changed; }
    }
}

async fn supervise(daemon: Arc<Daemon>, name: String) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if daemon.is_quit() {
            return;
        }
        // Park while the gate is closed; a fresh open wakes us.
        while !daemon.gate_allows(&name) {
            let mut quit = daemon.quit_receiver();
            tokio::select! {
                _ = daemon.gate_notify().notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                changed = quit.changed() => {
                    if changed.is_err() || *quit.borrow() {
                        return;
                    }
                }
            }
        }
        // Never start a second copy of a surface.
        reap_strays(&daemon).await;

        let mut cmd = if name == "shell-ui" {
            match shell_ui_binary() {
                Some(bin) => tokio::process::Command::new(bin),
                None => {
                    sleep_or_quit(&daemon, backoff).await;
                    backoff = cap_dur(backoff * 2, Duration::from_secs(30));
                    continue;
                }
            }
        } else if name == "hub" {
            match hub_ui_binary() {
                Some(bin) => {
                    let mut cmd = tokio::process::Command::new(bin);
                    cmd.arg("--preload");
                    cmd
                }
                None => {
                    sleep_or_quit(&daemon, backoff).await;
                    backoff = cap_dur(backoff * 2, Duration::from_secs(30));
                    continue;
                }
            }
        } else {
            let mut cmd = tokio::process::Command::new("qs");
            cmd.args(actions::qs_select(&name));
            cmd
        };
        for entry in qs_env() {
            if let Some((key, value)) = entry.split_once('=') {
                cmd.env(key, value);
            }
        }
        cmd.stdin(std::process::Stdio::null());
        let log_path = surface_log(&name);
        if let Ok(log_file) = std::fs::File::create(&log_path) {
            if let Ok(stderr_file) = log_file.try_clone() {
                cmd.stdout(log_file);
                cmd.stderr(stderr_file);
            }
        }
        configure_tokio_pdeathsig(&mut cmd);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(_) => {
                sleep_or_quit(&daemon, backoff).await;
                backoff = cap_dur(backoff * 2, Duration::from_secs(30));
                continue;
            }
        };
        let pid = child.id().unwrap_or(0);
        {
            let mut sup = daemon.sup_state.lock().unwrap();
            sup.proc.insert(name.clone(), pid);
        }
        if parkable(&name) {
            daemon.record_hidden(&name);
            daemon.kick_palette_park();
        }
        let (exited_tx, exited_rx) = watch::channel(false);
        if name == "shell" {
            let boot_rx = exited_rx.clone();
            tokio::spawn(async move {
                record_boot_ok_with(boot_rx, BOOT_OK_SETTLE, Path::new(BOOT_OK_DIR)).await;
            });
        }
        let memory_limit = memory_ceiling(system_memory());
        let (held_tx, held_rx) = tokio::sync::oneshot::channel::<u64>();
        {
            let sample_pid = pid;
            let kill_pid = pid;
            let watch_rx = exited_rx.clone();
            tokio::spawn(async move {
                let used = watch_memory(
                    watch_rx,
                    memory_limit,
                    MEMORY_IDLE_INTERVAL,
                    move || read_process_memory(sample_pid),
                    move || {
                        actions::signal_pid(kill_pid, crate::daemon::SIGKILL);
                    },
                )
                .await;
                let _ = held_tx.send(used);
            });
        }

        let start = Instant::now();
        let status = child.wait().await;
        let _ = exited_tx.send(true);
        let killed_holding = held_rx.await.unwrap_or(0);
        if name == "shell" {
            if let Ok(hooks) = daemon.hooks.lock() {
                if let Some(hook) = hooks.on_shell_down.as_ref() {
                    hook();
                }
            }
            let (text, signal) = match &status {
                Ok(status) => {
                    use std::os::unix::process::ExitStatusExt;
                    let signal = status
                        .signal()
                        .map(|sig| format!("signal {sig}"))
                        .unwrap_or_else(|| "none".to_string());
                    (status.to_string(), signal)
                }
                Err(err) => (err.to_string(), "none".to_string()),
            };
            eprintln!("shell exited: {text} (signal: {signal})");
            let tail = tail_lines(&log_path, 20);
            if !tail.is_empty() {
                eprintln!("shell stderr tail:\n{tail}");
            }
        }
        {
            let mut sup = daemon.sup_state.lock().unwrap();
            sup.proc.remove(&name);
        }

        if daemon.is_quit() {
            return;
        }
        if killed_holding > 0 {
            let why = format!(
                "killed holding {} MiB, over its {} MiB memory ceiling",
                killed_holding >> 20,
                memory_limit >> 20
            );
            record_failure(&daemon, &name, &why);
            eprintln!("{name} {why}");
            // A leak that returns on every start must not kill-loop.
            backoff = cap_dur(backoff * 2, Duration::from_secs(30));
            sleep_or_quit(&daemon, backoff).await;
        } else if start.elapsed() < Duration::from_secs(3) {
            let line = tail_line(&log_path);
            if !line.is_empty() {
                record_failure(&daemon, &name, &line);
                eprintln!("{name} died at once: {line}");
            }
            backoff = cap_dur(backoff * 2, Duration::from_secs(30));
            sleep_or_quit(&daemon, backoff).await;
        } else {
            // Healthy run that exited (reload): respawn at once.
            backoff = Duration::from_secs(1);
        }
    }
}

fn record_failure(daemon: &Daemon, name: &str, why: &str) {
    if let Ok(mut sup) = daemon.sup_state.lock() {
        sup.last_fail.insert(name.to_string(), why.to_string());
    }
}

/// Opens or closes a component's run gate. Opening wakes a parked
/// supervisor; closing SIGTERMs the live process so it parks instead of
/// respawning. Only real state changes act.
pub fn set_gate(daemon: &Daemon, name: &str, want: bool) {
    let previous = {
        let mut gates = match daemon.gate_want_lock() {
            Some(gates) => gates,
            None => return,
        };
        gates.insert(name.to_string(), want)
    };
    if previous == Some(want) {
        return;
    }
    if want {
        daemon.gate_notify().notify_waiters();
        return;
    }
    let pid = daemon
        .sup_state
        .lock()
        .ok()
        .and_then(|sup| sup.proc.get(name).copied());
    if let Some(pid) = pid {
        actions::signal_pid(pid, crate::daemon::SIGTERM);
    }
}

// --- strays ---------------------------------------------------------------------

/// Removes quickshell instances left by a previous daemon (whole
/// subtrees, then orphaned helpers), SIGTERM then SIGKILL. Returns how
/// many strays there were.
pub async fn reap_strays(daemon: &Daemon) -> usize {
    let strays = stray_pids(daemon);
    let n = strays.len();
    let mut targets = with_descendants(&strays);
    targets.extend(orphaned_watchers());
    if targets.is_empty() {
        return 0;
    }
    signal_all(&targets, crate::daemon::SIGTERM);
    let left = wait_gone(&targets, Duration::from_secs(3)).await;
    if !left.is_empty() {
        signal_all(&left, crate::daemon::SIGKILL);
        wait_gone(&left, Duration::from_secs(1)).await;
    }
    n
}

/// Live quickshell processes rendering our components that are not our
/// children. A different HOME/XDG_CONFIG_HOME is a deliberately isolated
/// instance and is left alone.
pub fn stray_pids(daemon: &Daemon) -> Vec<u32> {
    let entries = match std::fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let owned: HashSet<u32> = daemon
        .sup_state
        .lock()
        .map(|sup| sup.proc.values().copied().collect())
        .unwrap_or_default();
    let self_pid = std::process::id();
    let my_home = std::env::var("HOME").unwrap_or_default();
    let my_cfg = match std::env::var("XDG_CONFIG_HOME") {
        Ok(cfg) if !cfg.is_empty() => cfg,
        _ => format!("{my_home}/.config"),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let pid: u32 = match entry.file_name().to_string_lossy().parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        if pid == self_pid || owned.contains(&pid) {
            continue;
        }
        let raw = match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        let argv = split_cmdline(&raw);
        let matches = COMPONENTS
            .iter()
            .any(|component| selects_component(&argv, &actions::qs_select(component.name)));
        if !matches {
            continue;
        }
        let environ = match std::fs::read(format!("/proc/{pid}/environ")) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        if !same_session_env(&environ, &my_home, &my_cfg) {
            continue;
        }
        out.push(pid);
    }
    out
}

fn split_cmdline(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim_end_matches('\0');
    trimmed.split('\0').map(|s| s.to_string()).collect()
}

/// Whether a /proc environ blob belongs to this daemon's session.
pub fn same_session_env(environ: &[u8], home: &str, cfg_dir: &str) -> bool {
    let text = String::from_utf8_lossy(environ);
    let mut env_home = String::new();
    let mut env_cfg = String::new();
    for kv in text.split('\0') {
        if let Some((key, value)) = kv.split_once('=') {
            match key {
                "HOME" => env_home = value.to_string(),
                "XDG_CONFIG_HOME" => env_cfg = value.to_string(),
                _ => {}
            }
        }
    }
    if !env_home.is_empty() && env_home != home {
        return false;
    }
    let effective = if env_cfg.is_empty() {
        format!("{home}/.config")
    } else {
        env_cfg
    };
    effective == cfg_dir
}

/// Whether argv is a quickshell instance rendering the component `sel`
/// names. Both selector forms count; a subcommand after the selector
/// makes the process a client, not an instance.
pub fn selects_component(argv: &[String], sel: &[String]) -> bool {
    if argv.len() < 3 || sel.len() < 2 {
        return false;
    }
    let base0 = Path::new(&argv[0])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base0 != "qs" && base0 != "quickshell" {
        return false;
    }
    let name = Path::new(&sel[1])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut i = 1;
    while i + 1 < argv.len() {
        match argv[i].as_str() {
            "-c" | "--config" => {
                if argv[i + 1] == name {
                    return instance_tail(&argv[i + 2..]);
                }
            }
            "-p" | "--path" => {
                let arg_base = Path::new(&argv[i + 1])
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if arg_base == name {
                    return instance_tail(&argv[i + 2..]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn instance_tail(tail: &[String]) -> bool {
    let mut i = 0;
    while i < tail.len() {
        match tail[i].as_str() {
            "-m" | "--manifest" | "--log-rules" => {
                i += 1;
            }
            word => {
                if !word.starts_with('-') {
                    return false;
                }
            }
        }
        i += 1;
    }
    true
}

/// Expands a pid set to include every process under it.
pub fn with_descendants(roots: &[u32]) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let pid: u32 = match entry.file_name().to_string_lossy().parse() {
                Ok(pid) => pid,
                Err(_) => continue,
            };
            if let Some(ppid) = parent_pid(pid) {
                children.entry(ppid).or_default().push(pid);
            }
        }
    }
    let mut out = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    fn walk(
        pid: u32,
        children: &HashMap<u32, Vec<u32>>,
        seen: &mut HashSet<u32>,
        out: &mut Vec<u32>,
    ) {
        if !seen.insert(pid) {
            return;
        }
        out.push(pid);
        if let Some(kids) = children.get(&pid) {
            for kid in kids.clone() {
                walk(kid, children, seen, out);
            }
        }
    }
    for root in roots {
        walk(*root, &children, &mut seen, &mut out);
    }
    out
}

/// Helper processes a dead surface left behind (watchers reparented to
/// init), recognized by signature.
pub fn orphaned_watchers() -> Vec<u32> {
    let entries = match std::fs::read_dir("/proc") {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let pid: u32 = match entry.file_name().to_string_lossy().parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let raw = match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        if !is_shell_watcher(&raw) || !orphaned_from_shell(pid) {
            continue;
        }
        out.push(pid);
    }
    out
}

pub fn is_shell_watcher(cmdline: &[u8]) -> bool {
    let argv = split_cmdline(cmdline);
    if argv.is_empty() {
        return false;
    }
    let base0 = Path::new(&argv[0])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rest = &argv[1..];
    match base0.as_str() {
        "inotifywait" => rest
            .iter()
            .any(|a| a.contains("redku-python") || a.contains("redku/python")),
        "python3" | "python" => rest.iter().any(|a| {
            a.contains("keyboard_lock_state_daemon.py")
                || a.contains("redku-python")
                || a.contains("/sys/class/leds/*capslock*")
        }),
        "bash" => rest.iter().any(|a| a.contains("kb_locks.sh")),
        "cava" => rest.iter().any(|a| a.contains("redku-cava")),
        _ => false,
    }
}

fn orphaned_from_shell(pid: u32) -> bool {
    let mut cur = pid;
    for _ in 0..8 {
        let Some(ppid) = parent_pid(cur) else {
            return true;
        };
        if ppid <= 1 {
            return true;
        }
        let comm = std::fs::read_to_string(format!("/proc/{ppid}/comm")).unwrap_or_default();
        match comm.trim() {
            "qs" | "quickshell" => return false,
            "systemd" | "systemd-userwr" => return true,
            _ => {}
        }
        cur = ppid;
    }
    false
}

/// The parent pid from a /proc stat (the field after the parenthesised
/// comm, which may contain spaces).
pub fn parent_pid(pid: u32) -> Option<u32> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &raw[raw.rfind(')')? + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 2 {
        return None;
    }
    fields[1].parse().ok()
}

fn proc_state(pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &raw[raw.rfind(')')? + 1..];
    rest.split_whitespace().next().map(|s| s.to_string())
}

pub fn signal_all(pids: &[u32], sig: i32) {
    for pid in pids {
        actions::signal_pid(*pid, sig);
    }
}

/// Signal 0 probes without delivering; a zombie still answers, so the
/// /proc state is checked too.
pub fn pid_alive(pid: u32) -> bool {
    if !actions::signal_pid(pid, 0) {
        return false;
    }
    match proc_state(pid) {
        None => false,
        Some(state) => state != "Z",
    }
}

pub async fn wait_gone(pids: &[u32], dur: Duration) -> Vec<u32> {
    let deadline = Instant::now() + dur;
    let mut left: Vec<u32> = pids.to_vec();
    loop {
        left.retain(|pid| pid_alive(*pid));
        if left.is_empty() || Instant::now() >= deadline {
            return left;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Stops the supervised Quickshell processes and does not return until
/// they are gone (SIGTERM, then SIGKILL).
pub async fn shutdown_components(daemon: &Daemon) {
    let pids: Vec<u32> = daemon
        .sup_state
        .lock()
        .map(|sup| sup.proc.values().copied().collect())
        .unwrap_or_default();
    if pids.is_empty() {
        return;
    }
    signal_all(&pids, crate::daemon::SIGTERM);
    let left = wait_gone(&pids, Duration::from_secs(3)).await;
    if !left.is_empty() {
        signal_all(&left, crate::daemon::SIGKILL);
        wait_gone(&left, Duration::from_secs(1)).await;
    }
}

// --- reload -------------------------------------------------------------------

pub fn reload_cover_path() -> PathBuf {
    let dir = actions::shell_dir();
    if !dir.is_empty() {
        return PathBuf::from(dir)
            .join("scripts")
            .join("redku-reload-cover");
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("redku-reload-cover");
        }
    }
    PathBuf::from("redku-reload-cover")
}

fn reload_cover_output() -> Result<Vec<u8>, String> {
    let output = std::process::Command::new(reload_cover_path())
        .arg("begin")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!("exit status {}", output.status))
    }
}

fn reload_cover_begin_with<F>(run: F) -> String
where
    F: FnOnce() -> Result<Vec<u8>, String>,
{
    match run() {
        Ok(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(_) => String::new(),
    }
}

/// Asks the reload-cover helper to map; bounded at six seconds so a stuck
/// helper cannot strand the reload (the launcher polls ~4.4s itself).
pub fn begin_reload_cover() -> String {
    reload_cover_begin_with(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(reload_cover_output());
        });
        match rx.recv_timeout(Duration::from_secs(6)) {
            Ok(result) => result,
            Err(_) => Err("reload cover timed out".to_string()),
        }
    })
}

/// Restarts every supervised component by terminating it and waits for
/// the replacement to stay up, answering the failure reason otherwise.
pub async fn reload_components(daemon: &Daemon) -> String {
    let _ = begin_reload_cover();
    let was: HashMap<String, u32> = daemon
        .sup_state
        .lock()
        .map(|sup| sup.proc.clone())
        .unwrap_or_default();
    for pid in was.values() {
        actions::signal_pid(*pid, crate::daemon::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    for component in COMPONENTS {
        if !starts_at_boot(component) {
            continue;
        }
        let mut fresh: u32 = 0;
        let mut fresh_at: Option<Instant> = None;
        loop {
            let pid = daemon
                .sup_state
                .lock()
                .ok()
                .and_then(|sup| sup.proc.get(component.name).copied())
                .unwrap_or(0);
            if pid != 0 && pid != was.get(component.name).copied().unwrap_or(0) {
                if pid != fresh {
                    fresh = pid;
                    fresh_at = Some(Instant::now());
                }
            } else {
                fresh = 0;
                fresh_at = None;
            }
            if fresh != 0
                && fresh_at
                    .map(|at| at.elapsed() > Duration::from_secs(3))
                    .unwrap_or(false)
            {
                break;
            }
            if Instant::now() >= deadline {
                let why = daemon
                    .sup_state
                    .lock()
                    .ok()
                    .and_then(|sup| sup.last_fail.get(component.name).cloned())
                    .filter(|why| !why.is_empty())
                    .unwrap_or_else(|| format!("see {}", surface_log(component.name).display()));
                return format!("err reload: {} did not stay up: {why}", component.name);
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    "ok".to_string()
}

pub fn component_status(daemon: &Daemon) -> String {
    let (proc, sup) = match daemon.sup_state.lock() {
        Ok(sup) => (sup.proc.clone(), sup.sup.clone()),
        Err(_) => (HashMap::new(), HashSet::new()),
    };
    let mut lines = Vec::new();
    for component in COMPONENTS {
        let state = if proc.contains_key(component.name) {
            "running"
        } else if sup.contains(component.name) {
            "starting"
        } else {
            "stopped"
        };
        lines.push(format!("{}: {state}", component.name));
    }
    lines.join("\n")
}

// --- idle palette park (idlewatch.go) -------------------------------------------

pub const PALETTE_IDLE_GRACE: Duration = Duration::from_secs(60);
pub const PALETTE_RECONCILE_WAIT: Duration = Duration::from_secs(5 * 60);

/// Whether a component is one of the idle-freeable palettes.
pub fn parkable(name: &str) -> bool {
    name == "launcher" || name == "overview"
}

/// The per-palette idle-free control. On by default: the user opts OUT in
/// performance.json to keep a palette warm between opens.
pub fn unload_palette_when_idle(name: &str) -> bool {
    match name {
        "launcher" => perf_flag_default("unloadLauncherWhenIdle", true),
        "overview" => perf_flag_default("unloadOverviewWhenIdle", true),
        _ => false,
    }
}

pub fn mark_hidden(daemon: &Daemon, name: &str) {
    daemon.record_hidden(name);
    daemon.kick_palette_park();
}

pub fn mark_shown(daemon: &Daemon, name: &str) {
    if let Some(mut hidden) = daemon.hidden_lock() {
        hidden.remove(name);
    }
    daemon.kick_palette_park();
}

/// The `state <name> <0|1>` handler: visible cancels the park grace,
/// hidden starts it.
pub fn set_palette_visible(daemon: &Daemon, name: &str, visible: bool) {
    if visible {
        mark_shown(daemon, name);
    } else {
        mark_hidden(daemon, name);
    }
}

/// Pure park decision: hidden for at least the grace.
pub fn park_due(since: Instant, hidden: bool, grace: Duration, now: Instant) -> bool {
    hidden && now.duration_since(since) >= grace
}

pub fn next_palette_park_wait(
    hidden: &HashMap<String, Instant>,
    eligible: &HashMap<String, bool>,
    grace: Duration,
    now: Instant,
) -> Duration {
    let mut wait = PALETTE_RECONCILE_WAIT;
    for (name, since) in hidden {
        if !eligible.get(name).copied().unwrap_or(false) {
            continue;
        }
        let elapsed = now.duration_since(*since);
        if elapsed >= grace {
            return Duration::ZERO;
        }
        let left = grace - elapsed;
        if left < wait {
            wait = left;
        }
    }
    wait
}

async fn idle_park_loop(daemon: Arc<Daemon>) {
    let mut quit = daemon.quit_receiver();
    loop {
        if daemon.is_quit() {
            return;
        }
        let now = Instant::now();
        let saver_active = daemon
            .hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.saver_active.clone())
            .map(|hook| hook())
            .unwrap_or(false);
        let mut eligible: HashMap<String, bool> = HashMap::new();
        for name in ["launcher", "overview"] {
            eligible.insert(
                name.to_string(),
                unload_palette_when_idle(name) || saver_active,
            );
        }
        let mut hidden = daemon.hidden_since();
        for name in ["launcher", "overview"] {
            let Some(since) = hidden.get(name).copied() else {
                continue;
            };
            if !eligible.get(name).copied().unwrap_or(false)
                || !park_due(since, true, PALETTE_IDLE_GRACE, now)
            {
                continue;
            }
            let running = daemon
                .sup_state
                .lock()
                .map(|sup| sup.proc.contains_key(name))
                .unwrap_or(false);
            if running {
                daemon.set_gate(name, false);
            }
            daemon.remove_hidden(name);
            hidden.remove(name);
        }
        let wait = next_palette_park_wait(&hidden, &eligible, PALETTE_IDLE_GRACE, now);
        tokio::select! {
            changed = quit.changed() => {
                if changed.is_err() || *quit.borrow() {
                    return;
                }
            }
            _ = daemon.park_notify().notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

// --- memory guard (memwatch.go) ---------------------------------------------------

pub const MEMORY_NEAR_INTERVAL: Duration = Duration::from_secs(1);
pub const MEMORY_IDLE_INTERVAL: Duration = Duration::from_secs(15);
pub const MEMORY_CEILING_FLOOR: u64 = 3 << 30;
pub const MEMORY_WORST_GROWTH_BYTES_PER_SECOND: u64 = 5 << 29;

/// A quarter of the machine's memory, never less than the floor.
pub fn memory_ceiling(mem_total: u64) -> u64 {
    let quarter = mem_total / 4;
    if quarter > MEMORY_CEILING_FLOOR {
        quarter
    } else {
        MEMORY_CEILING_FLOOR
    }
}

pub fn read_kb_field(text: &str, field: &str) -> Option<u64> {
    let prefix = format!("{field}:");
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(&prefix) else {
            continue;
        };
        let first = rest.split_whitespace().next()?;
        let kb: u64 = first.parse().ok()?;
        return Some(kb << 10);
    }
    None
}

pub fn system_memory() -> u64 {
    match std::fs::read_to_string("/proc/meminfo") {
        Ok(text) => read_kb_field(&text, "MemTotal").unwrap_or(0),
        Err(_) => 0,
    }
}

/// Resident plus swapped-out memory: a leak pushed to swap is still a leak.
pub fn process_memory(status: &str) -> (u64, bool) {
    let mut rss = 0u64;
    let mut swap = 0u64;
    let mut have_rss = false;
    let mut have_swap = false;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            if let Some(value) = parse_status_kb(rest) {
                rss = value;
                have_rss = true;
            }
        } else if let Some(rest) = line.strip_prefix("VmSwap:") {
            if let Some(value) = parse_status_kb(rest) {
                swap = value;
                have_swap = true;
            }
        }
        if have_rss && have_swap {
            break;
        }
    }
    (rss + swap, have_rss)
}

fn parse_status_kb(value: &str) -> Option<u64> {
    let first = value.split_whitespace().next()?;
    let kb: u64 = first.parse().ok()?;
    Some(kb << 10)
}

pub fn read_process_memory(pid: u32) -> (u64, bool) {
    match std::fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(text) => process_memory(&text),
        Err(_) => (0, false),
    }
}

/// The smaller of the observed time-to-ceiling estimate and the worst
/// leak rate seen in production, clamped to the near/idle bounds.
pub fn memory_sample_interval(
    limit: u64,
    previous: u64,
    current: u64,
    elapsed: Duration,
) -> Duration {
    if current >= limit {
        return MEMORY_NEAR_INTERVAL;
    }
    let headroom = limit - current;
    let mut next =
        Duration::from_secs_f64(headroom as f64 / MEMORY_WORST_GROWTH_BYTES_PER_SECOND as f64);
    if !elapsed.is_zero() && current > previous {
        let growth = current - previous;
        let observed =
            Duration::from_secs_f64(elapsed.as_secs_f64() * headroom as f64 / growth as f64 / 4.0);
        if observed < next {
            next = observed;
        }
    }
    if next < MEMORY_NEAR_INTERVAL {
        return MEMORY_NEAR_INTERVAL;
    }
    if next > MEMORY_IDLE_INTERVAL {
        return MEMORY_IDLE_INTERVAL;
    }
    next
}

/// Samples until `exited`; the first sample over the limit kills and
/// returns what it held, a natural exit returns 0.
pub async fn watch_memory<F, G>(
    mut exited: watch::Receiver<bool>,
    limit: u64,
    max_interval: Duration,
    sample: F,
    kill: G,
) -> u64
where
    F: Fn() -> (u64, bool),
    G: Fn(),
{
    let mut previous: u64 = 0;
    let mut sampled_at: Option<Instant> = None;
    let mut wait = Duration::ZERO;
    loop {
        if !wait.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                changed = exited.changed() => {
                    if changed.is_err() || *exited.borrow() {
                        return 0;
                    }
                }
            }
        } else if *exited.borrow() {
            return 0;
        }
        let now = Instant::now();
        let (used, ok) = sample();
        if ok && used > limit {
            kill();
            return used;
        }
        if !ok {
            wait = MEMORY_NEAR_INTERVAL;
        } else if let Some(at) = sampled_at {
            wait = memory_sample_interval(limit, previous, used, now.duration_since(at));
            previous = used;
            sampled_at = Some(now);
        } else {
            previous = used;
            sampled_at = Some(now);
            wait = MEMORY_NEAR_INTERVAL;
        }
        if !max_interval.is_zero() && wait > max_interval {
            wait = max_interval;
        }
    }
}

// --- boot-ok marker (bootok.go) -----------------------------------------------------

pub const BOOT_OK_DIR: &str = "/var/lib/redku/boot";
pub const BOOT_OK_SETTLE: Duration = Duration::from_secs(45);

/// Waits out the settle window in a live shell, then records this boot's
/// id for the boot guard. Best effort throughout.
pub async fn record_boot_ok_with(mut exited: watch::Receiver<bool>, settle: Duration, dir: &Path) {
    tokio::select! {
        _ = tokio::time::sleep(settle) => {}
        changed = exited.changed() => {
            let _ = changed;
            return;
        }
    }
    if *exited.borrow() {
        return;
    }
    let boot_id = match std::fs::read_to_string("/proc/sys/kernel/random/boot_id") {
        Ok(id) => id.trim().to_string(),
        Err(_) => return,
    };
    write_boot_ok_marker(dir, actions::current_uid(), &boot_id);
}

pub fn write_boot_ok_marker(dir: &Path, uid: u32, boot_id: &str) -> bool {
    if !dir.is_dir() {
        return false;
    }
    std::fs::write(dir.join(format!("ok-{uid}")), format!("{boot_id}\n")).is_ok()
}

// --- lock recovery (lockrecovery.go) --------------------------------------------------

pub const LOCK_RECOVERY_SCHEDULE: &[Duration] = &[
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(6),
    Duration::from_secs(14),
    Duration::from_secs(26),
    Duration::from_secs(42),
];
pub const LOCK_RECOVERY_POLL: Duration = Duration::from_secs(1);

struct RecoveryInner {
    held: bool,
    recovering: bool,
    started: Instant,
    attempts: usize,
    /// Bumped by every state wake (confirmed/unlocked/wake) so the
    /// parked recovery thread can tell a real wake from a timeout.
    wake_gen: u64,
}

/// Relaunches qylock on a bounded schedule while a confirmed lock's
/// proof has disappeared (compositor churn), stopping at confirmation
/// or unlock.
pub struct LockRecoveryPolicy {
    inner: Mutex<RecoveryInner>,
    wake: std::sync::Condvar,
    now: Arc<dyn Fn() -> Instant + Send + Sync>,
    launch: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
}

impl LockRecoveryPolicy {
    pub fn new(
        now: Arc<dyn Fn() -> Instant + Send + Sync>,
        launch: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    ) -> LockRecoveryPolicy {
        LockRecoveryPolicy {
            inner: Mutex::new(RecoveryInner {
                held: false,
                recovering: false,
                started: Instant::now(),
                attempts: 0,
                wake_gen: 0,
            }),
            wake: std::sync::Condvar::new(),
            now,
            launch,
        }
    }

    fn bump_wake(&self, inner: &mut RecoveryInner) {
        inner.wake_gen += 1;
        self.wake.notify_all();
    }

    pub fn confirmed(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.held = true;
            inner.recovering = false;
            inner.attempts = 0;
            self.bump_wake(&mut inner);
        }
    }

    pub fn unlocked(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.held = false;
            inner.recovering = false;
            inner.attempts = 0;
            self.bump_wake(&mut inner);
        }
    }

    /// Wakes the parked recovery thread without changing state (the
    /// daemon quit path uses it so shutdown never waits on a park).
    pub fn wake(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            self.bump_wake(&mut inner);
        }
    }

    /// Parks until the next state wake, or `timeout` elapses when one
    /// is given. With no timeout the thread sleeps until confirmed(),
    /// unlocked() or wake() — the idle state costs zero wakeups.
    pub fn wait_for_wake(&self, timeout: Option<Duration>) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(_) => {
                std::thread::sleep(
                    timeout
                        .unwrap_or(Duration::from_secs(1))
                        .min(Duration::from_secs(1)),
                );
                return;
            }
        };
        let gen = inner.wake_gen;
        let deadline = timeout.map(|d| Instant::now() + d);
        loop {
            if inner.wake_gen != gen {
                return;
            }
            match deadline {
                None => match self.wake.wait(inner) {
                    Ok(guard) => inner = guard,
                    Err(_) => return,
                },
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return;
                    }
                    match self.wake.wait_timeout(inner, d - now) {
                        Ok((guard, _)) => inner = guard,
                        Err(_) => return,
                    }
                }
            }
        }
    }

    pub fn active(&self) -> bool {
        self.inner.lock().map(|inner| inner.held).unwrap_or(false)
    }

    pub fn step(&self, secure: bool) -> Result<bool, String> {
        let launch = {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "lock recovery lock poisoned".to_string())?;
            if !inner.held {
                return Ok(false);
            }
            if secure {
                inner.recovering = false;
                inner.attempts = 0;
                return Ok(false);
            }
            let now = (self.now)();
            if !inner.recovering {
                inner.recovering = true;
                inner.started = now;
                inner.attempts = 0;
            }
            if inner.attempts >= LOCK_RECOVERY_SCHEDULE.len()
                || now < inner.started + LOCK_RECOVERY_SCHEDULE[inner.attempts]
            {
                return Ok(false);
            }
            inner.attempts += 1;
            self.launch.clone()
        };
        launch()?;
        Ok(true)
    }
}

pub fn start_lock_recovery(daemon: &Daemon) {
    let policy = Arc::new(LockRecoveryPolicy::new(
        Arc::new(Instant::now),
        Arc::new(actions::spawn_locker),
    ));
    if actions::lock_proof_valid() {
        policy.confirmed();
    }
    daemon.set_lock_recovery(policy.clone());
    let quit = daemon.quit_receiver();
    let quiesced = Arc::clone(&daemon.lock_quiesced);
    let proof_valid: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(actions::lock_proof_valid);
    let _ = std::thread::Builder::new()
        .name("redku-lockrec".to_string())
        .spawn(move || run_lock_recovery_loop(policy, quit, quiesced, proof_valid));
}

/// Recovery loop: parked (zero wakeups) while no lock is held, woken
/// immediately by confirmed()/unlocked(); while a lock is held it
/// keeps the bounded 1 s cadence the launch schedule was tuned for.
fn run_lock_recovery_loop(
    policy: Arc<LockRecoveryPolicy>,
    quit: watch::Receiver<bool>,
    quiesced: Arc<std::sync::atomic::AtomicBool>,
    proof_valid: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    loop {
        if *quit.borrow() {
            return;
        }
        if !policy.active() {
            policy.wait_for_wake(None);
            continue;
        }
        if !quiesced.load(Ordering::SeqCst) {
            match policy.step(proof_valid()) {
                Err(err) => {
                    eprintln!("redku-shell: relaunch qylock while session lock is held: {err}")
                }
                Ok(true) => {
                    eprintln!(
                        "redku-shell: qylock proof disappeared while session lock is held; relaunching"
                    )
                }
                Ok(false) => {}
            }
        }
        policy.wait_for_wake(Some(LOCK_RECOVERY_POLL));
    }
}

// --- presence (presence.go) -----------------------------------------------------------

pub fn idle_output_state_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("REDKU_IDLE_OUTPUT_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join("redku-idle-output");
        }
    }
    std::env::temp_dir().join("redku-idle-output")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PresenceFrame {
    pub locked: bool,
    pub displays_off: bool,
}

pub struct PresenceState {
    topic: Arc<StateTopic>,
    marker: PathBuf,
    generation: PathBuf,
    lock_proof_valid: Arc<dyn Fn() -> bool + Send + Sync>,
    frame: Mutex<PresenceFrame>,
}

impl PresenceState {
    pub fn new(
        topic: Arc<StateTopic>,
        marker: PathBuf,
        generation: PathBuf,
        lock_proof_valid: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> PresenceState {
        PresenceState {
            topic,
            marker,
            generation,
            lock_proof_valid,
            frame: Mutex::new(PresenceFrame::default()),
        }
    }

    pub fn refresh(&self, lock_changed: bool, display_changed: bool) {
        let frame = {
            let mut frame = match self.frame.lock() {
                Ok(frame) => frame,
                Err(_) => return,
            };
            if lock_changed {
                frame.locked = self.marker.exists() && (self.lock_proof_valid)();
            }
            if display_changed {
                frame.displays_off = self.generation.exists();
            }
            *frame
        };
        self.topic.publish_json(&serde_json::json!({
            "locked": frame.locked,
            "displaysOff": frame.displays_off,
        }));
    }
}

/// Poll cadence for a presence parent that inotify cannot watch yet
/// (missing at spawn, or removed): that side is never unwatched, it
/// just polls mtimes until the watch installs.
pub const PRESENCE_POLL_FALLBACK: Duration = Duration::from_millis(250);
/// Full refresh period while inotify is live (Go parity: the
/// 5-minute fallback reconciliation).
pub const PRESENCE_RESYNC: Duration = Duration::from_secs(300);
const PRESENCE_MASK: u32 = crate::event_wake::IN_CLOSE_WRITE
    | crate::event_wake::IN_CREATE
    | crate::event_wake::IN_DELETE
    | crate::event_wake::IN_MOVED_TO
    | crate::event_wake::IN_MOVED_FROM
    | crate::event_wake::IN_MOVE_SELF
    | crate::event_wake::IN_DELETE_SELF;

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

pub fn start_presence(daemon: &Daemon) {
    let output_dir = idle_output_state_dir();
    if let Err(err) = std::fs::create_dir_all(&output_dir) {
        eprintln!("redku-shell: create idle output state directory: {err}");
    } else {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&output_dir, std::fs::Permissions::from_mode(0o700));
    }
    let state = Arc::new(PresenceState::new(
        daemon.register_topic("presence"),
        actions::lock_marker(),
        output_dir.join("generation"),
        Arc::new(actions::lock_proof_valid),
    ));
    let quit = daemon.quit_receiver();
    let handle = tokio::runtime::Handle::try_current().ok();
    let _ = std::thread::Builder::new()
        .name("redku-presence".to_string())
        .spawn(move || run_presence_watch(state, quit, handle));
}

/// Presence watch: inotify on both files' parent directories plus a
/// 300 s resync. Watches install BEFORE the initial refresh so a
/// change racing startup queues as an event instead of being lost
/// between the refresh and the watch. A parent that cannot be
/// watched (missing at spawn) polls mtimes at PRESENCE_POLL_FALLBACK
/// and retries the watch each tick: never unwatched. Quit arrives on
/// an eventfd fed by a forwarder parked on the quit watch, so the
/// idle thread costs zero wakeups; without a runtime handle it
/// degrades to a 1 s poll slice for the quit check only.
fn run_presence_watch(
    state: Arc<PresenceState>,
    quit: watch::Receiver<bool>,
    handle: Option<tokio::runtime::Handle>,
) {
    use crate::event_wake::{add_watch, drain_events, inotify_init, poll_fds, PollFd, POLLIN};
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let mut inotify_file: Option<std::fs::File> = match inotify_init() {
        Ok(fd) => {
            // SAFETY: fd is a fresh inotify instance from
            // inotify_init1; this File owns it from here.
            Some(unsafe { std::fs::File::from_raw_fd(fd) })
        }
        Err(err) => {
            eprintln!("redku-shell: presence inotify unavailable, polling mtimes: {err}");
            None
        }
    };
    let parent_of = |path: &Path| {
        path.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    let try_watch = |file: &std::fs::File, path: &Path| -> Option<i32> {
        add_watch(file.as_raw_fd(), &parent_of(path), PRESENCE_MASK).ok()
    };
    let mut marker_wd = inotify_file
        .as_ref()
        .and_then(|f| try_watch(f, &state.marker));
    let mut generation_wd = inotify_file
        .as_ref()
        .and_then(|f| try_watch(f, &state.generation));

    let quit_rx = quit;
    let quit_file: Option<std::fs::File> = match (handle, crate::event_wake::new_eventfd()) {
        (Some(handle), Ok(file)) => {
            let write_file = file.try_clone().ok();
            let mut rx = quit_rx.clone();
            std::thread::spawn(move || {
                handle.block_on(async move {
                    let _ = rx.wait_for(|held| *held).await;
                });
                if let Some(w) = write_file {
                    crate::event_wake::write_event(&w);
                }
            });
            Some(file)
        }
        _ => None,
    };

    state.refresh(true, true);
    let mut last_marker = file_mtime(&state.marker);
    let mut last_generation = file_mtime(&state.generation);
    let marker_name = state
        .marker
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let generation_name = state
        .generation
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut next_resync = Instant::now() + PRESENCE_RESYNC;

    loop {
        if *quit_rx.borrow() {
            return;
        }
        let any_unwatched =
            inotify_file.is_none() || marker_wd.is_none() || generation_wd.is_none();
        let mut timeout = next_resync.saturating_duration_since(Instant::now());
        if any_unwatched {
            timeout = timeout.min(PRESENCE_POLL_FALLBACK);
        }
        if quit_file.is_none() {
            timeout = timeout.min(Duration::from_secs(1));
        }

        let mut pfds: Vec<PollFd> = Vec::new();
        if let Some(f) = inotify_file.as_ref() {
            pfds.push(PollFd {
                fd: f.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            });
        }
        let inotify_idx = if pfds.is_empty() { None } else { Some(0) };
        if let Some(f) = quit_file.as_ref() {
            pfds.push(PollFd {
                fd: f.as_raw_fd(),
                events: POLLIN,
                revents: 0,
            });
        }
        let quit_idx = if quit_file.is_some() {
            Some(pfds.len() - 1)
        } else {
            None
        };
        if pfds.is_empty() {
            std::thread::sleep(timeout);
        } else {
            let ready = poll_fds(&mut pfds, timeout);
            if ready < 0 && crate::event_wake::errno() == crate::event_wake::EINTR {
                continue;
            }
            if let Some(qi) = quit_idx {
                if pfds[qi].revents != 0 {
                    return;
                }
            }
        }

        let mut lock_changed = false;
        let mut display_changed = false;
        if let Some(idx) = inotify_idx {
            if pfds[idx].revents != 0 {
                if let Some(f) = inotify_file.as_ref() {
                    match drain_events(f) {
                        Ok(events) => {
                            for event in events {
                                if event.mask & crate::event_wake::IN_Q_OVERFLOW != 0 {
                                    lock_changed = true;
                                    display_changed = true;
                                }
                                if Some(event.wd) == marker_wd {
                                    if event.mask
                                        & (crate::event_wake::IN_DELETE_SELF
                                            | crate::event_wake::IN_MOVE_SELF
                                            | crate::event_wake::IN_IGNORED)
                                        != 0
                                    {
                                        marker_wd = None;
                                        lock_changed = true;
                                    } else if event.name == marker_name {
                                        lock_changed = true;
                                    }
                                }
                                if Some(event.wd) == generation_wd {
                                    if event.mask
                                        & (crate::event_wake::IN_DELETE_SELF
                                            | crate::event_wake::IN_MOVE_SELF
                                            | crate::event_wake::IN_IGNORED)
                                        != 0
                                    {
                                        generation_wd = None;
                                        display_changed = true;
                                    } else if event.name == generation_name {
                                        display_changed = true;
                                    }
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "redku-shell: presence inotify read failed ({err}); polling mtimes"
                            );
                            inotify_file = None;
                            marker_wd = None;
                            generation_wd = None;
                            lock_changed = true;
                            display_changed = true;
                        }
                    }
                }
            }
        }
        // Unwatched sides poll mtimes and retry their watch.
        if marker_wd.is_none() {
            let now = file_mtime(&state.marker);
            if now != last_marker {
                lock_changed = true;
                last_marker = now;
            }
            if let Some(f) = inotify_file.as_ref() {
                marker_wd = try_watch(f, &state.marker);
            }
        }
        if generation_wd.is_none() {
            let now = file_mtime(&state.generation);
            if now != last_generation {
                display_changed = true;
                last_generation = now;
            }
            if let Some(f) = inotify_file.as_ref() {
                generation_wd = try_watch(f, &state.generation);
            }
        }
        if Instant::now() >= next_resync {
            lock_changed = true;
            display_changed = true;
            next_resync = Instant::now() + PRESENCE_RESYNC;
        }
        if lock_changed || display_changed {
            state.refresh(lock_changed, display_changed);
            last_marker = file_mtime(&state.marker);
            last_generation = file_mtime(&state.generation);
        }
    }
}

// --- voxtype watcher (voicewatch.go) ----------------------------------------------------

pub fn voxtype_active(class: &str) -> bool {
    matches!(
        class.trim().to_lowercase().as_str(),
        "recording" | "transcribing"
    )
}

pub fn parse_voxtype_class(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    if let Some(class) = value.get("class").and_then(|v| v.as_str()) {
        if !class.is_empty() {
            return Some(class.to_string());
        }
    }
    if let Some(alt) = value.get("alt").and_then(|v| v.as_str()) {
        if !alt.is_empty() {
            return Some(alt.to_string());
        }
    }
    None
}

/// The close decision (#244): an idle frame earns a close only after an
/// active state was seen, so the transient idle right after record start
/// cannot hide the card.
pub fn voice_stop_on_idle(saw_active: bool, class: &str) -> (bool, bool) {
    if voxtype_active(class) {
        (false, true)
    } else {
        (saw_active, saw_active)
    }
}

/// The Super+` tap: toggles dictation and its surface together, or
/// flashes the "off" note when dictation cannot run.
pub fn voice_toggle(daemon: &Daemon) -> String {
    let mut voice = match daemon.voice.lock() {
        Ok(voice) => voice,
        Err(_) => return "err voice: state poisoned".to_string(),
    };
    if !actions::dictation_ready() {
        voice.on = false;
        if let Some(stop) = voice.stop_tx.take() {
            let _ = stop.send(true);
        }
        drop(voice);
        daemon.ensure_component("shell");
        crate::dispatch::publish_shell_request(daemon, "voice-off");
        return "ok".to_string();
    }
    voice.on = !voice.on;
    if voice.on {
        daemon.ensure_component("shell");
        if let Some(old) = voice.stop_tx.take() {
            let _ = old.send(true);
        }
        voice.generation += 1;
        let generation = voice.generation;
        let (stop_tx, stop_rx) = watch::channel(false);
        voice.stop_tx = Some(stop_tx);
        drop(voice);
        if let Some(arc) = daemon.arc() {
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::spawn(watch_voice(arc, generation, stop_rx));
            }
        }
        actions::voxtype_record("start");
        crate::dispatch::publish_shell_request(daemon, "voice");
        return "ok".to_string();
    }
    if let Some(stop) = voice.stop_tx.take() {
        let _ = stop.send(true);
    }
    drop(voice);
    actions::voxtype_record("stop");
    crate::dispatch::publish_shell_request(daemon, "voice-off");
    "ok".to_string()
}

pub async fn watch_voice(daemon: Arc<Daemon>, generation: u64, stop_rx: watch::Receiver<bool>) {
    watch_voice_with(daemon, generation, stop_rx, "voxtype".to_string()).await
}

/// Streams voxtype state for one dictation session. Only one stream owns
/// the follow connection at a time (the watch lock); a cancelled session
/// is killed and reaped before the next can start.
pub async fn watch_voice_with(
    daemon: Arc<Daemon>,
    generation: u64,
    mut stop_rx: watch::Receiver<bool>,
    bin: String,
) {
    let _watch_guard = daemon.voice_watch_lock.lock().await;
    if daemon.is_quit() || *stop_rx.borrow() {
        return;
    }
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["status", "--follow", "--format", "json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    configure_tokio_pdeathsig(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            eprintln!("redku-shell: spawn voxtype watcher: {err}");
            return;
        }
    };
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => return,
    };
    let (class_tx, mut class_rx) = tokio::sync::mpsc::channel::<String>(8);
    let reader = tokio::spawn(async move {
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(class) = parse_voxtype_class(&line) {
                let _ = class_tx.try_send(class);
            }
        }
    });

    let mut quit_rx = daemon.quit_receiver();
    let mut saw_active = false;
    loop {
        let mut close_now = false;
        tokio::select! {
            changed = quit_rx.changed() => {
                let _ = changed;
                kill_and_wait(&mut child).await;
                reader.abort();
                return;
            }
            changed = stop_rx.changed() => {
                let _ = changed;
                if *stop_rx.borrow() {
                    kill_and_wait(&mut child).await;
                    reader.abort();
                    return;
                }
            }
            class = class_rx.recv() => {
                match class {
                    None => close_now = true,
                    Some(class) => {
                        let (close, next) = voice_stop_on_idle(saw_active, &class);
                        close_now = close;
                        saw_active = next;
                    }
                }
            }
        }
        if close_now {
            kill_and_wait(&mut child).await;
            reader.abort();
            voice_ended(&daemon, generation);
            return;
        }
    }
}

async fn kill_and_wait(child: &mut tokio::process::Child) {
    let _ = child.kill().await;
    let _ = child.wait().await;
}

/// Tears the surface down after voxtype finished without a second tap.
/// A no-op if a manual tap already closed it.
pub fn voice_ended(daemon: &Daemon, generation: u64) {
    {
        let mut voice = match daemon.voice.lock() {
            Ok(voice) => voice,
            Err(_) => return,
        };
        if !voice.on || voice.generation != generation {
            return;
        }
        voice.on = false;
        voice.stop_tx = None;
    }
    daemon.ensure_component("shell");
    control::daemon_shell_ipc(
        daemon,
        "closeSurface",
        &[daemon.active_monitor(), "voice".to_string()],
    );
}

// --- file watch (filewatch.go / inotify.go) --------------------------------------------

#[allow(dead_code)]
pub struct FileEvent {
    pub watch: i32,
    pub mask: u32,
    pub name: String,
}

/// Decodes raw inotify event buffers (16-byte header: wd, mask, cookie,
/// name length, then the NUL-padded name).
#[allow(dead_code)]
pub fn decode_file_events(buf: &[u8]) -> Vec<FileEvent> {
    let mut events = Vec::new();
    let mut rest = buf;
    while rest.len() >= 16 {
        let watch = i32::from_ne_bytes(rest[0..4].try_into().unwrap());
        let mask = u32::from_ne_bytes(rest[4..8].try_into().unwrap());
        let name_len = u32::from_ne_bytes(rest[12..16].try_into().unwrap()) as usize;
        let size = 16 + name_len;
        if size > rest.len() {
            break;
        }
        let name = String::from_utf8_lossy(&rest[16..size])
            .trim_end_matches('\0')
            .to_string();
        events.push(FileEvent { watch, mask, name });
        rest = &rest[size..];
    }
    events
}

/// Watches a file for changes (parent-dir semantics: saves replace by
/// rename). Go uses inotify with a 30s fallback poll; this port polls
/// the mtime, deciding identically.
#[allow(dead_code)]
pub fn watch_file(daemon: &Daemon, path: PathBuf, on_change: Arc<dyn Fn() + Send + Sync>) {
    let quit = daemon.quit_receiver();
    std::thread::spawn(move || {
        let modified = |path: &Path| -> Option<SystemTime> {
            std::fs::metadata(path)
                .ok()
                .and_then(|meta| meta.modified().ok())
        };
        let mut last = modified(&path);
        loop {
            let deadline = Instant::now() + Duration::from_millis(250);
            while Instant::now() < deadline {
                if *quit.borrow() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if *quit.borrow() {
                return;
            }
            let now = modified(&path);
            if now.is_some() && now != last {
                let changed = last.is_some();
                last = now;
                if changed {
                    on_change();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::settings::test_support::env_lock()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("redku-life-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shell_ui_binary_resolution_order() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("shell-ui-bin");
        let mk_bin = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join(SHELL_UI_BIN);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let override_bin = mk_bin(&base.join("override"));
        let sibling_bin = mk_bin(&base.join("sibling"));
        let path_bin = mk_bin(&base.join("pathbin"));
        let path_var = path_bin.parent().unwrap().as_os_str().to_owned();
        // override wins over sibling and PATH
        assert_eq!(
            shell_ui_binary_in(
                Some(override_bin.clone()),
                Some(base.join("sibling")),
                Some(path_var.clone())
            ),
            Some(override_bin)
        );
        // sibling wins over PATH
        assert_eq!(
            shell_ui_binary_in(None, Some(base.join("sibling")), Some(path_var.clone())),
            Some(sibling_bin.clone())
        );
        // PATH fallback
        assert_eq!(
            shell_ui_binary_in(None, Some(base.join("nowhere")), Some(path_var)),
            Some(path_bin)
        );
        // nothing anywhere
        assert_eq!(
            shell_ui_binary_in(
                None,
                Some(base.join("nowhere")),
                Some(std::ffi::OsString::new())
            ),
            None
        );
        // non-executable override falls through
        let plain = base.join("plain");
        std::fs::write(&plain, "x").unwrap();
        assert_eq!(
            shell_ui_binary_in(
                Some(plain),
                Some(base.join("sibling")),
                Some(std::ffi::OsString::new())
            ),
            Some(sibling_bin)
        );
    }

    #[test]
    fn hub_ui_binary_resolution_order() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("hub-ui-bin");
        let mk_bin = |dir: &Path| {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join(crate::lifecycle::control::GPUI_HUB_BIN);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let sibling_bin = mk_bin(&base.join("sibling"));
        let path_bin = mk_bin(&base.join("pathbin"));
        let path_var = path_bin.parent().unwrap().as_os_str().to_owned();
        // sibling wins over PATH
        assert_eq!(
            hub_ui_binary_in(Some(base.join("sibling")), Some(path_var.clone())),
            Some(sibling_bin)
        );
        // PATH fallback
        assert_eq!(
            hub_ui_binary_in(Some(base.join("nowhere")), Some(path_var)),
            Some(path_bin)
        );
        // nothing anywhere
        assert_eq!(
            hub_ui_binary_in(Some(base.join("nowhere")), Some(std::ffi::OsString::new())),
            None
        );
    }

    #[test]
    fn qs_env_sets_osd_flag_when_shell_ui_enabled() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = env_guard();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> =
            ["HOME", "XDG_CONFIG_HOME", "REDKU_SHELL_UI_BIN", "PATH"]
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
        let home = temp_dir("shell-ui-env");
        let bin = home.join(SHELL_UI_BIN);
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join("cfg"));
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        let want = "REDKU_SHELL_UI_OSD=1".to_string();
        let n = qs_env_with(true).iter().filter(|e| *e == &want).count();
        assert_eq!(n, 1);
        // Notifications flag folds into the same shell-ui gate:
        // present whenever shell-ui is enabled (bin set above), no
        // separate daemon env needed anymore.
        assert!(qs_env_with(true)
            .iter()
            .any(|e| e == "REDKU_SHELL_UI_NOTIFICATIONS=1"));
        // the launcher flag folds into the same gate (QS stands its
        // launcher down and forwards the toggle to the daemon verb)
        assert!(qs_env_with(true)
            .iter()
            .any(|e| e == "REDKU_SHELL_UI_LAUNCHER=1"));
        assert!(qs_env_with(true)
            .iter()
            .any(|e| e == "REDKU_SHELL_UI_POWER=1"));
        // Bar flag: shell-ui resolving alone never sets it; only the
        // full `bar_enabled` predicate does, and never when shell-ui
        // is off (QML keeps the bar in every off case).
        assert!(!qs_env_inner(true, false)
            .iter()
            .any(|e| e.starts_with("REDKU_SHELL_UI_BAR=")));
        assert_eq!(
            qs_env_inner(true, true)
                .iter()
                .filter(|e| *e == &"REDKU_SHELL_UI_BAR=1".to_string())
                .count(),
            1
        );
        assert!(!qs_env_inner(false, true)
            .iter()
            .any(|e| e.starts_with("REDKU_SHELL_UI_BAR=")));
        assert!(bar_gate(true, false, true));
        assert!(!bar_gate(true, true, true), "disabled bar component");
        assert!(!bar_gate(true, false, false), "explicit opt-out");
        assert!(!bar_gate(false, false, true), "shell-ui absent/disabled");
        // Default on: an unset or unrecognised env value enables the bar;
        // only "0"/"false" opt out.
        assert!(bar_env_enabled(None));
        assert!(bar_env_enabled(Some("1")));
        assert!(bar_env_enabled(Some("")));
        assert!(!bar_env_enabled(Some("0")));
        assert!(!bar_env_enabled(Some("false")));
        // without a resolvable binary the flag stays unset (QML keeps OSD)
        std::env::remove_var("REDKU_SHELL_UI_BIN");
        std::env::set_var("PATH", "");
        let absent = !qs_env_with(false)
            .iter()
            .any(|e| e.starts_with("REDKU_SHELL_UI_OSD="))
            && !qs_env_with(false)
                .iter()
                .any(|e| e.starts_with("REDKU_SHELL_UI_LAUNCHER="))
            && !qs_env_with(false)
                .iter()
                .any(|e| e.starts_with("REDKU_SHELL_UI_POWER="));
        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        assert!(absent);
    }

    // --- daemon_test.go: qsEnv ---

    #[test]
    fn qs_env_adds_malloc_conf() {
        let _guard = env_guard();
        let old = std::env::var_os("MALLOC_CONF");
        std::env::remove_var("MALLOC_CONF");
        let want = format!("MALLOC_CONF={JEMALLOC_CONF}");
        let n = qs_env().iter().filter(|e| *e == &want).count();
        if let Some(value) = old {
            std::env::set_var("MALLOC_CONF", value)
        }
        assert_eq!(n, 1);
    }

    #[test]
    fn qs_env_respects_existing_malloc_conf() {
        let _guard = env_guard();
        let old = std::env::var_os("MALLOC_CONF");
        std::env::set_var("MALLOC_CONF", "narenas:8");
        let bad = !qs_env().contains(&format!("MALLOC_CONF={JEMALLOC_CONF}"));
        match old {
            Some(value) => std::env::set_var("MALLOC_CONF", value),
            None => std::env::remove_var("MALLOC_CONF"),
        }
        assert!(bad);
    }

    #[test]
    fn qs_env_turns_off_incremental_gc() {
        let _guard = env_guard();
        let old = std::env::var_os(GC_TIME_LIMIT_ENV);
        std::env::remove_var(GC_TIME_LIMIT_ENV);
        let want = format!("{GC_TIME_LIMIT_ENV}=0");
        let n = qs_env().iter().filter(|e| *e == &want).count();
        if let Some(value) = old {
            std::env::set_var(GC_TIME_LIMIT_ENV, value);
        }
        assert_eq!(n, 1);
    }

    #[test]
    fn qs_env_respects_existing_gc_time_limit() {
        let _guard = env_guard();
        let old = std::env::var_os(GC_TIME_LIMIT_ENV);
        std::env::set_var(GC_TIME_LIMIT_ENV, "5");
        let entries: Vec<String> = qs_env()
            .into_iter()
            .filter(|e| e.starts_with(&format!("{GC_TIME_LIMIT_ENV}=")))
            .collect();
        match old {
            Some(value) => std::env::set_var(GC_TIME_LIMIT_ENV, value),
            None => std::env::remove_var(GC_TIME_LIMIT_ENV),
        }
        assert_eq!(entries, vec![format!("{GC_TIME_LIMIT_ENV}=5")]);
    }

    #[test]
    fn parse_disabled_components_cases() {
        // Mirrors daemon_test.go's TestParseDisabledComponents.
        let cases: &[(&str, &[&str])] = &[
            (r#"{"disabledComponents":["overview"]}"#, &["overview"]),
            (
                r#"{"disabledComponents":["launcher","visualizer"]}"#,
                &["launcher", "visualizer"],
            ),
            (
                r#"{"disabledComponents":["shell","widgets"]}"#,
                &["widgets"],
            ),
            (r#"{"unloadWidgetsWhenCovered":true}"#, &[]),
            (r#"{"disabledComponents":[]}"#, &[]),
            ("not json", &[]),
            ("", &[]),
        ];
        for (body, want) in cases {
            let got = parse_disabled_components(body.as_bytes());
            let want_set: HashSet<String> = want.iter().map(|s| s.to_string()).collect();
            assert_eq!(got, want_set, "{body}");
        }
    }

    #[test]
    fn component_disabled_cases() {
        let _guard = env_guard();
        let dir = temp_dir("disabled");
        let old_cfg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        std::fs::create_dir_all(dir.join("redku")).unwrap();
        std::fs::write(
            dir.join("redku").join("performance.json"),
            r#"{"disabledComponents":["overview","shell"]}"#,
        )
        .unwrap();
        assert!(component_disabled("overview"));
        assert!(!component_disabled("launcher"));
        assert!(!component_disabled("shell"));
        std::fs::remove_file(dir.join("redku").join("performance.json")).unwrap();
        assert!(
            !component_disabled("overview"),
            "missing file disables nothing"
        );
        match old_cfg {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_take_over_cases() {
        // Mirrors daemon_test.go's TestShouldTakeOver.
        let cases: &[(&str, &str, bool, bool)] = &[
            ("live", "dead", true, true),
            ("live", "", true, true),
            ("live", "live", true, false),
            ("live", "", false, false),
            ("", "dead", true, false),
        ];
        for (mine, inc, ok, want) in cases {
            assert_eq!(should_take_over(mine, inc, *ok), *want, "{mine} {inc} {ok}");
        }
    }

    // --- crashenv_test.go ---

    #[test]
    fn crash_env_scrub() {
        let _guard = env_guard();
        let vars = [
            "__QUICKSHELL_CRASH_INFO_FD",
            "__QUICKSHELL_CRASH_DUMP_PID",
            "__QUICKSHELL_CRASH_DUMP_FD",
            "__QUICKSHELL_CRASH_LOG_FD",
            "__QUICKSHELL_CRASH_SIGNAL",
        ];
        for name in vars {
            std::env::set_var(name, "42");
        }
        std::env::set_var("REDKU_CRASHENV_KEEP", "keep-me");
        scrub_quickshell_crash_env();
        for name in vars {
            assert!(std::env::var_os(name).is_none(), "{name} inherited");
        }
        assert_eq!(std::env::var("REDKU_CRASHENV_KEEP").unwrap(), "keep-me");
        std::env::remove_var("REDKU_CRASHENV_KEEP");
    }

    // --- idlewatch_test.go ---

    #[test]
    fn parkable_cases() {
        for n in ["launcher", "overview"] {
            assert!(parkable(n), "{n}");
        }
        for n in ["shell", "visualizer", "widgets", "hub", ""] {
            assert!(!parkable(n), "{n}");
        }
    }

    #[test]
    fn park_due_cases() {
        let now = Instant::now();
        let grace = Duration::from_secs(60);
        assert!(!park_due(now, false, grace, now));
        assert!(!park_due(now - Duration::from_secs(30), true, grace, now));
        assert!(park_due(now - grace, true, grace, now));
        assert!(park_due(now - Duration::from_secs(90), true, grace, now));
    }

    #[test]
    fn next_palette_park_wait_cases() {
        let now = Instant::now();
        let grace = Duration::from_secs(60);
        assert_eq!(
            next_palette_park_wait(&HashMap::new(), &HashMap::new(), grace, now),
            PALETTE_RECONCILE_WAIT
        );
        let hidden: HashMap<String, Instant> =
            [("launcher".into(), now - Duration::from_secs(3600))].into();
        assert_eq!(
            next_palette_park_wait(&hidden, &HashMap::new(), grace, now),
            PALETTE_RECONCILE_WAIT
        );
        let hidden: HashMap<String, Instant> =
            [("launcher".into(), now - Duration::from_secs(20))].into();
        let eligible: HashMap<String, bool> = [("launcher".into(), true)].into();
        assert_eq!(
            next_palette_park_wait(&hidden, &eligible, grace, now),
            Duration::from_secs(40)
        );
        let hidden: HashMap<String, Instant> = [("overview".into(), now - grace)].into();
        let eligible: HashMap<String, bool> = [("overview".into(), true)].into();
        assert_eq!(
            next_palette_park_wait(&hidden, &eligible, grace, now),
            Duration::ZERO
        );
    }

    #[test]
    fn set_palette_visible_cases() {
        let daemon = Daemon::new();
        daemon.set_palette_visible("launcher", false);
        assert!(daemon.hidden_since().contains_key("launcher"));
        daemon.set_palette_visible("launcher", true);
        assert!(!daemon.hidden_since().contains_key("launcher"));
    }

    #[test]
    fn unload_palette_when_idle_cases() {
        let _guard = env_guard();
        let dir = temp_dir("perf");
        let old_cfg = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        std::fs::create_dir_all(dir.join("redku")).unwrap();
        std::fs::write(
            dir.join("redku").join("performance.json"),
            r#"{"unloadLauncherWhenIdle":false}"#,
        )
        .unwrap();
        assert!(!unload_palette_when_idle("launcher"), "explicit opt-out");
        assert!(unload_palette_when_idle("overview"), "unset ships on");
        assert!(!unload_palette_when_idle("shell"));
        match old_cfg {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- memwatch_test.go ---

    #[test]
    fn memory_ceiling_cases() {
        let cases: &[(u64, u64)] = &[
            (8 << 30, 3 << 30),
            (12 << 30, 3 << 30),
            (44 << 30, 11 << 30),
            (0, 3 << 30),
        ];
        for (total, want) in cases {
            assert_eq!(memory_ceiling(*total), *want, "{}", total >> 30);
        }
    }

    #[test]
    fn process_memory_counts_swap() {
        let status =
            "Name:\tqs\nVmPeak:\t 9999999 kB\nVmRSS:\t  1048576 kB\nVmSwap:\t  524288 kB\n";
        let (got, ok) = process_memory(status);
        assert!(ok && got == (1 << 30) + (512 << 20), "{got}");
        let (got, ok) = process_memory("Name:\tqs\nVmRSS:\t2048 kB\n");
        assert!(ok && got == 2 << 20, "{got} {ok}");
        let (_, ok) = process_memory("Name:\tqs\nState:\tZ (zombie)\n");
        assert!(!ok, "a status without VmRSS must not count");
    }

    #[test]
    fn memory_sample_interval_cases() {
        assert_eq!(
            memory_sample_interval(64 << 30, 1 << 30, 1 << 30, Duration::from_secs(1)),
            MEMORY_IDLE_INTERVAL
        );
        let limit = 4u64 << 30;
        assert_eq!(
            memory_sample_interval(limit, 7 << 29, 7 << 29, Duration::from_secs(1)),
            MEMORY_NEAR_INTERVAL
        );
        assert_eq!(
            memory_sample_interval(limit, 3 << 30, (7 << 29) + 1, Duration::from_secs(1)),
            MEMORY_NEAR_INTERVAL
        );
        assert_eq!(
            memory_sample_interval(limit, 1 << 30, 2 << 30, Duration::from_secs(1)),
            MEMORY_NEAR_INTERVAL
        );
    }

    #[tokio::test]
    async fn watch_memory_kills_only_past_ceiling() {
        let samples: Arc<Mutex<Vec<(u64, bool)>>> = Arc::new(Mutex::new(vec![
            (100, true),
            (0, false),
            (200, true),
            (900, true),
        ]));
        let index = Arc::new(Mutex::new(0usize));
        let killed = Arc::new(Mutex::new(0u32));
        let (_tx, rx) = watch::channel(false);
        let s2 = samples.clone();
        let i2 = index.clone();
        let k2 = killed.clone();
        let used = watch_memory(
            rx,
            500,
            Duration::from_millis(1),
            move || {
                let mut idx = i2.lock().unwrap();
                let value = s2.lock().unwrap()[*idx];
                *idx += 1;
                value
            },
            move || {
                *k2.lock().unwrap() += 1;
            },
        )
        .await;
        assert_eq!(used, 900);
        assert_eq!(*killed.lock().unwrap(), 1);
        assert_eq!(*index.lock().unwrap(), 4);
    }

    #[tokio::test]
    async fn watch_memory_returns_when_process_exits() {
        let (_tx, rx) = watch::channel(true);
        let used = watch_memory(
            rx,
            500,
            Duration::from_secs(3600),
            || (1u64 << 40, true),
            || panic!("killed a process that already exited"),
        )
        .await;
        assert_eq!(used, 0);
    }

    // --- presence_test.go (via the real subscription wire) ---

    async fn read_presence_frame(
        reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> PresenceFrame {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("timed out waiting for presence frame")
            .expect("read presence frame");
        let value: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        PresenceFrame {
            locked: value["locked"].as_bool().unwrap_or(false),
            displays_off: value["displaysOff"].as_bool().unwrap_or(false),
        }
    }

    async fn assert_no_presence_frame(
        reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    ) {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        let got =
            tokio::time::timeout(Duration::from_millis(30), reader.read_line(&mut line)).await;
        assert!(got.is_err(), "unexpected duplicate presence frame: {line}");
    }

    #[tokio::test]
    async fn presence_derivation_and_transitions() {
        let dir = temp_dir("presence");
        let marker = dir.join("qylock.test.locked");
        let generation = dir.join("generation");
        let valid = Arc::new(Mutex::new(false));
        let valid2 = valid.clone();
        let topic = Arc::new(StateTopic::new());
        let state = PresenceState::new(
            topic.clone(),
            marker.clone(),
            generation.clone(),
            Arc::new(move || *valid2.lock().unwrap()),
        );
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read_half, write_half) = server.into_split();
        let (client_read, _client_write) = client.into_split();
        let (_quit_tx, quit_rx) = watch::channel(false);
        tokio::spawn(crate::topics::serve_subscription_named(
            "presence".to_string(),
            topic,
            write_half,
            read_half,
            quit_rx,
        ));
        let mut reader = tokio::io::BufReader::new(client_read);

        state.refresh(true, true);
        assert_eq!(
            read_presence_frame(&mut reader).await,
            PresenceFrame::default()
        );
        std::fs::write(&marker, b"token\n").unwrap();
        state.refresh(true, false);
        assert_no_presence_frame(&mut reader).await;
        *valid.lock().unwrap() = true;
        state.refresh(true, false);
        let frame = read_presence_frame(&mut reader).await;
        assert!(frame.locked && !frame.displays_off, "{frame:?}");
        state.refresh(true, false);
        assert_no_presence_frame(&mut reader).await;
        std::fs::write(&generation, b"1\n").unwrap();
        state.refresh(false, true);
        let frame = read_presence_frame(&mut reader).await;
        assert!(frame.locked && frame.displays_off, "{frame:?}");
        std::fs::remove_file(&marker).unwrap();
        state.refresh(true, false);
        let frame = read_presence_frame(&mut reader).await;
        assert!(!frame.locked && frame.displays_off, "{frame:?}");
        std::fs::remove_file(&generation).unwrap();
        state.refresh(false, true);
        assert_eq!(
            read_presence_frame(&mut reader).await,
            PresenceFrame::default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- lockrecovery_test.go ---

    #[test]
    fn lock_recovery_relaunches_and_stops() {
        let base = Instant::now();
        let now = Arc::new(Mutex::new(base));
        let launches = Arc::new(Mutex::new(0u32));
        let now2 = now.clone();
        let launches2 = launches.clone();
        let policy = LockRecoveryPolicy::new(
            Arc::new(move || *now2.lock().unwrap()),
            Arc::new(move || {
                *launches2.lock().unwrap() += 1;
                Ok(())
            }),
        );
        policy.confirmed();
        for elapsed in [0u64, 2, 6, 14] {
            *now.lock().unwrap() = base + Duration::from_secs(elapsed);
            let launched = policy.step(false).expect("step");
            assert!(launched, "recovery at {elapsed}s");
        }
        assert_eq!(*launches.lock().unwrap(), 4);
        *now.lock().unwrap() = base + Duration::from_secs(15);
        assert!(!policy.step(true).expect("step"));
        for _ in 0..3 {
            let next = *now.lock().unwrap() + Duration::from_secs(60);
            *now.lock().unwrap() = next;
            assert!(!policy.step(true).expect("step"));
        }
        assert_eq!(*launches.lock().unwrap(), 4);
    }

    #[test]
    fn lock_recovery_is_bounded() {
        let base = Instant::now();
        let now = Arc::new(Mutex::new(base));
        let launches = Arc::new(Mutex::new(0u32));
        let now2 = now.clone();
        let launches2 = launches.clone();
        let policy = LockRecoveryPolicy::new(
            Arc::new(move || *now2.lock().unwrap()),
            Arc::new(move || {
                *launches2.lock().unwrap() += 1;
                Ok(())
            }),
        );
        policy.confirmed();
        for elapsed in [0u64, 2, 6, 14, 26, 42, 60, 300] {
            *now.lock().unwrap() = base + Duration::from_secs(elapsed);
            let _ = policy.step(false);
        }
        assert_eq!(
            *launches.lock().unwrap() as usize,
            LOCK_RECOVERY_SCHEDULE.len()
        );
    }

    #[test]
    fn lock_recovery_stops_when_unlock_starts() {
        let base = Instant::now();
        let now = Arc::new(Mutex::new(base));
        let launches = Arc::new(Mutex::new(0u32));
        let now2 = now.clone();
        let launches2 = launches.clone();
        let policy = LockRecoveryPolicy::new(
            Arc::new(move || *now2.lock().unwrap()),
            Arc::new(move || {
                *launches2.lock().unwrap() += 1;
                Ok(())
            }),
        );
        policy.confirmed();
        assert!(policy.step(false).expect("initial"));
        policy.unlocked();
        for _ in 0..4 {
            let next = *now.lock().unwrap() + Duration::from_secs(60);
            *now.lock().unwrap() = next;
            assert!(!policy.step(false).expect("step"));
        }
        assert_eq!(*launches.lock().unwrap(), 1);
    }

    fn thread_ctxt(name: &str) -> Option<u64> {
        let tasks = std::fs::read_dir("/proc/self/task").ok()?;
        for entry in tasks.flatten() {
            let comm = std::fs::read_to_string(entry.path().join("comm")).ok()?;
            if comm.trim() == name {
                let status = std::fs::read_to_string(entry.path().join("status")).ok()?;
                for line in status.lines() {
                    if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
                        return rest.trim().parse().ok();
                    }
                }
            }
        }
        None
    }

    fn spawn_named<F>(name: &str, f: F) -> std::thread::JoinHandle<()>
    where
        F: FnOnce() + Send + 'static,
    {
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(f)
            .unwrap()
    }

    #[test]
    fn lock_recovery_parked_thread_wakes_on_confirmed() {
        let launches = Arc::new(Mutex::new(0u32));
        let launches2 = launches.clone();
        let policy = Arc::new(LockRecoveryPolicy::new(
            Arc::new(Instant::now),
            Arc::new(move || {
                *launches2.lock().unwrap() += 1;
                Ok(())
            }),
        ));
        let (quit_tx, quit_rx) = watch::channel(false);
        let quiesced = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let proof: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| false);
        let policy2 = Arc::clone(&policy);
        let thread = spawn_named("redku-lockrec", move || {
            run_lock_recovery_loop(policy2, quit_rx, quiesced, proof)
        });
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            *launches.lock().unwrap(),
            0,
            "parked thread launched while inactive"
        );
        let before = thread_ctxt("redku-lockrec").expect("lock-recovery thread missing");
        std::thread::sleep(Duration::from_secs(1));
        let after = thread_ctxt("redku-lockrec").expect("lock-recovery thread vanished");
        assert!(
            after - before <= 1,
            "parked lock-recovery thread woke {} times in 1s idle",
            after - before
        );
        let started = Instant::now();
        policy.confirmed();
        while *launches.lock().unwrap() == 0 && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            *launches.lock().unwrap() >= 1,
            "confirmed() did not wake the parked thread"
        );
        assert!(
            started.elapsed() <= Duration::from_millis(100),
            "confirmed() wake took {:?}, want <=100ms",
            started.elapsed()
        );
        let _ = quit_tx.send(true);
        policy.wake();
        thread.join().unwrap();
    }

    #[tokio::test]
    async fn presence_watch_publishes_on_touch_and_parks_idle() {
        use tokio::io::AsyncBufReadExt;
        let dir = temp_dir("presence-watch");
        let marker_dir = dir.join("runtime");
        let gen_dir = dir.join("idle-out");
        std::fs::create_dir_all(&marker_dir).unwrap();
        std::fs::create_dir_all(&gen_dir).unwrap();
        let marker = marker_dir.join("qylock.test.locked");
        let generation = gen_dir.join("generation");
        let topic = Arc::new(StateTopic::new());
        let state = Arc::new(PresenceState::new(
            topic.clone(),
            marker.clone(),
            generation.clone(),
            Arc::new(|| true),
        ));
        let (quit_tx, quit_rx) = watch::channel(false);
        let handle = tokio::runtime::Handle::current();
        let state2 = Arc::clone(&state);
        let thread = spawn_named("redku-presence", move || {
            run_presence_watch(state2, quit_rx, Some(handle))
        });
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read_half, write_half) = server.into_split();
        let (client_read, _client_write) = client.into_split();
        let (_serve_quit_tx, serve_quit_rx) = watch::channel(false);
        tokio::spawn(crate::topics::serve_subscription_named(
            "presence".to_string(),
            topic,
            write_half,
            read_half,
            serve_quit_rx,
        ));
        let mut reader = tokio::io::BufReader::new(client_read);
        assert_eq!(
            read_presence_frame(&mut reader).await,
            PresenceFrame::default()
        );
        std::fs::write(&marker, b"token\n").unwrap();
        // The watch thread's startup refresh can land after the subscriber's
        // first frame, so an unlocked frame may precede the locked one.
        let deadline = Instant::now() + Duration::from_secs(1);
        let frame = loop {
            let frame = tokio::time::timeout_at(deadline.into(), read_presence_frame(&mut reader))
                .await
                .expect("no locked presence frame within 1s of the touch");
            if frame.locked {
                break frame;
            }
        };
        assert!(frame.locked && !frame.displays_off, "{frame:?}");
        let before = thread_ctxt("redku-presence").expect("presence thread missing");
        let mut line = String::new();
        let got = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await;
        assert!(got.is_err(), "unexpected presence frame while idle: {line}");
        let after = thread_ctxt("redku-presence").expect("presence thread vanished");
        assert!(
            after - before <= 2,
            "presence thread woke {} times in 2s idle",
            after - before
        );
        let _ = quit_tx.send(true);
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn presence_watch_polls_when_a_parent_is_missing() {
        let dir = temp_dir("presence-missing-parent");
        let marker_dir = dir.join("runtime-not-yet");
        let gen_dir = dir.join("idle-out");
        std::fs::create_dir_all(&gen_dir).unwrap();
        let marker = marker_dir.join("qylock.test.locked");
        let generation = gen_dir.join("generation");
        let topic = Arc::new(StateTopic::new());
        let state = Arc::new(PresenceState::new(
            topic.clone(),
            marker.clone(),
            generation.clone(),
            Arc::new(|| true),
        ));
        let (quit_tx, quit_rx) = watch::channel(false);
        let handle = tokio::runtime::Handle::current();
        let state2 = Arc::clone(&state);
        let thread = spawn_named("redku-pres2", move || {
            run_presence_watch(state2, quit_rx, Some(handle))
        });
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read_half, write_half) = server.into_split();
        let (client_read, _client_write) = client.into_split();
        let (_serve_quit_tx, serve_quit_rx) = watch::channel(false);
        tokio::spawn(crate::topics::serve_subscription_named(
            "presence".to_string(),
            topic,
            write_half,
            read_half,
            serve_quit_rx,
        ));
        let mut reader = tokio::io::BufReader::new(client_read);
        assert_eq!(
            read_presence_frame(&mut reader).await,
            PresenceFrame::default()
        );
        std::fs::create_dir_all(&marker_dir).unwrap();
        std::fs::write(&marker, b"token\n").unwrap();
        // The watch thread's startup refresh can land after the subscriber's
        // first frame, so an unlocked frame may precede the locked one.
        let deadline = Instant::now() + Duration::from_secs(1);
        let frame = loop {
            let frame = tokio::time::timeout_at(deadline.into(), read_presence_frame(&mut reader))
                .await
                .expect("no locked presence frame within 1s of the touch");
            if frame.locked {
                break frame;
            }
        };
        assert!(frame.locked && !frame.displays_off, "{frame:?}");
        std::fs::write(&generation, b"1\n").unwrap();
        let frame = read_presence_frame(&mut reader).await;
        assert!(frame.locked && frame.displays_off, "{frame:?}");
        let _ = quit_tx.send(true);
        thread.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- voicewatch_test.go (pure parts) ---

    #[test]
    fn voice_stop_on_idle_waits_for_active() {
        let cases: &[(&str, bool, &str, bool, bool)] = &[
            ("initial idle ignored", false, "idle", false, false),
            ("recording arms", false, "recording", false, true),
            (
                "transcribing keeps armed",
                true,
                "transcribing",
                false,
                true,
            ),
            ("idle after active closes", true, "idle", true, true),
            ("stopped after active closes", true, "stopped", true, true),
            ("case insensitive", true, "IDLE", true, true),
        ];
        for (name, saw, class, want_close, want_act) in cases {
            let (close, next) = voice_stop_on_idle(*saw, class);
            assert_eq!((close, next), (*want_close, *want_act), "{name}");
        }
    }

    #[test]
    fn parse_voxtype_class_cases() {
        assert_eq!(
            parse_voxtype_class(r#"{"text":"x","class":"recording","alt":"recording"}"#).as_deref(),
            Some("recording")
        );
        assert_eq!(
            parse_voxtype_class(r#"{"class":"","alt":"idle"}"#).as_deref(),
            Some("idle")
        );
        for junk in ["", "not json", "[1,2]", r#"{"text":"x"}"#] {
            assert!(parse_voxtype_class(junk).is_none(), "{junk}");
        }
    }

    const FAKE_VOXTYPE: &str = "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" >> \"$VOXTYPE_PID_FILE\"\nprintf '{\"class\":\"recording\"}\\n'\nif [ \"${VOXTYPE_MODE:-forever}\" = idle ]; then\n  printf '{\"class\":\"idle\"}\\n'\nfi\nexec sleep 300\n";

    fn install_fake_voxtype(tag: &str, mode: &str) -> (PathBuf, PathBuf) {
        let dir = temp_dir(tag);
        let bin = dir.join("voxtype");
        std::fs::write(&bin, FAKE_VOXTYPE).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let pid_file = dir.join("pids");
        // The fake reads its pid file/mode from the environment; bake this
        // test's values into a wrapper instead of mutating process env.
        let wrapper = dir.join("voxtype-run");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport VOXTYPE_PID_FILE={}\nexport VOXTYPE_MODE={}\nexec {}\n",
                pid_file.display(),
                mode,
                bin.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        (wrapper, pid_file)
    }

    fn wait_voxtype_pid(pid_file: &Path, count: usize) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(data) = std::fs::read_to_string(pid_file) {
                let fields: Vec<&str> = data.split_whitespace().collect();
                if fields.len() >= count {
                    return fields[count - 1].parse().expect("fake pid");
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("fake voxtype did not start process {count}");
    }

    fn process_alive(pid: u32) -> bool {
        actions::signal_pid(pid, 0)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watch_voice_reaps_follow_process_on_stop() {
        let (bin, pid_file) = install_fake_voxtype("voice-stop", "forever");
        let daemon = Daemon::new_shared();
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = tokio::spawn(watch_voice_with(
            daemon.clone(),
            1,
            stop_rx,
            bin.to_str().unwrap().to_string(),
        ));
        let pid = wait_voxtype_pid(&pid_file, 1);
        let _ = stop_tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watchVoice did not reap voxtype after stop")
            .ok();
        assert!(
            !process_alive(pid),
            "voxtype process {pid} remains after stop"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watch_voice_reaps_follow_process_on_idle() {
        let (bin, pid_file) = install_fake_voxtype("voice-idle", "idle");
        let daemon = Daemon::new_shared();
        let (_stop_tx, stop_rx) = watch::channel(false);
        let handle = tokio::spawn(watch_voice_with(
            daemon.clone(),
            1,
            stop_rx,
            bin.to_str().unwrap().to_string(),
        ));
        let pid = wait_voxtype_pid(&pid_file, 1);
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("watchVoice did not reap voxtype after idle")
            .ok();
        assert!(
            !process_alive(pid),
            "voxtype process {pid} remains after idle"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watch_voice_consecutive_sessions_do_not_overlap() {
        let (bin, pid_file) = install_fake_voxtype("voice-seq", "forever");
        let daemon = Daemon::new_shared();
        let (stop1_tx, stop1_rx) = watch::channel(false);
        let first = tokio::spawn(watch_voice_with(
            daemon.clone(),
            1,
            stop1_rx,
            bin.to_str().unwrap().to_string(),
        ));
        let first_pid = wait_voxtype_pid(&pid_file, 1);
        let _ = stop1_tx.send(true);
        let (_stop2_tx, stop2_rx) = watch::channel(false);
        let second = tokio::spawn(watch_voice_with(
            daemon.clone(),
            2,
            stop2_rx,
            bin.to_str().unwrap().to_string(),
        ));
        let second_pid = wait_voxtype_pid(&pid_file, 2);
        assert!(
            !process_alive(first_pid),
            "first voxtype process {first_pid} still alive when session two started"
        );
        let _ = _stop2_tx.send(true);
        tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .expect("first watcher did not exit")
            .ok();
        tokio::time::timeout(Duration::from_secs(2), second)
            .await
            .expect("second watcher did not exit")
            .ok();
        assert!(!process_alive(second_pid));
    }

    // --- bootok ---

    #[test]
    fn write_boot_ok_marker_cases() {
        let dir = temp_dir("bootok");
        assert!(write_boot_ok_marker(&dir, 1000, "boot-123"));
        assert_eq!(
            std::fs::read_to_string(dir.join("ok-1000")).unwrap(),
            "boot-123\n"
        );
        assert!(!write_boot_ok_marker(&dir.join("missing"), 1000, "x"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // --- reload cover (reload_cover_test.go seams) ---

    #[test]
    fn reload_cover_begin_uses_output_and_fallback() {
        let got = reload_cover_begin_with(|| Ok(b"token-123\n".to_vec()));
        assert_eq!(got, "token-123");
        let got = reload_cover_begin_with(|| Err("boom".to_string()));
        assert_eq!(got, "");
    }

    // --- inotify decode ---

    #[test]
    fn decode_file_events_cases() {
        let mut buf = Vec::new();
        let mut record = |wd: i32, mask: u32, name: &str| {
            buf.extend_from_slice(&wd.to_ne_bytes());
            buf.extend_from_slice(&mask.to_ne_bytes());
            buf.extend_from_slice(&0u32.to_ne_bytes());
            let mut padded = name.as_bytes().to_vec();
            padded.push(0);
            buf.extend_from_slice(&(padded.len() as u32).to_ne_bytes());
            buf.extend_from_slice(&padded);
        };
        record(3, 0x8, "locked");
        record(4, 0x100, "generation");
        let events = decode_file_events(&buf);
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].watch, events[0].name.as_str()), (3, "locked"));
        assert_eq!(
            (events[1].watch, events[1].name.as_str()),
            (4, "generation")
        );
        assert!(decode_file_events(&buf[..8]).is_empty());
    }

    // keep mpsc referenced for symmetry with the Go channel-based tests
    #[allow(dead_code)]
    fn _channel_marker(_: mpsc::Sender<String>) {}
}
