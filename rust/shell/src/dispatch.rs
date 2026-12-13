//! One-shot verb dispatch (Go `daemon.go` dispatch + surface routing).
//! Framing lives in daemon.rs; subsystem verbs owned by other chunks go
//! through the `DaemonHooks` they install (bar CLI, settings patch,
//! wallpaper, theme removal, gtk reload, record, power profiles, sounds),
//! falling back to Go's not-ready errors until they do.

use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::lifecycle::control;
use crate::lifecycle::{self, actions};

/// Keyring secret return: the typed secret arrives on a second socket
/// line so it never reaches a command line. The exchange itself lives
/// with the D-Bus services chunk.
pub fn keyring_respond(daemon: &Daemon, cmd: &str, secret: &str) -> String {
    crate::dbus_services::keyring_respond(daemon, cmd, secret)
}

/// `clip-copy <text|image-path>`; the clipboard history lives with the
/// clipboard chunk.
pub fn clip_copy(daemon: &Daemon, cmd: &str) -> String {
    crate::clipboard::clip_copy(daemon, cmd)
}

/// Surface verbs resolve to the shell's `openSurface` route id.
const SURFACE_COMMANDS: &[(&str, &str)] = &[
    ("bar-toggle", "barToggle"),
    ("launcher", "launcher"),
    // Fallback when shell-ui is off: the QS quicksettings surface
    // (the Hub), matching the pre-power-menu Super+Escape behavior.
    ("power", "settings"),
    ("overview", "overview"),
    ("clipboard", "clipboard"),
    ("quicksettings", "settings"),
    ("settings", "settings"),
    ("notifications", "notifications"),
    ("cheatsheet", "cheatsheet"),
    ("screenshot", "screenshot"),
    ("menu quick-settings", "settings"),
    ("menu screenshot", "screenshot"),
    ("menu app-launcher", "launcher"),
];

fn surface_command(cmd: &str) -> Option<&'static str> {
    SURFACE_COMMANDS
        .iter()
        .find(|(verb, _)| *verb == cmd)
        .map(|(_, id)| *id)
}

/// Resolves an IPC-style command to the shell's openSurface route.
fn route(cmd: &str) -> bool {
    surface_command(cmd).is_some() || actions::menu_id(cmd).is_some()
}

fn route_surface_id(cmd: &str) -> String {
    if let Some(id) = actions::menu_id(cmd) {
        return id;
    }
    surface_command(cmd).unwrap_or_default().to_string()
}

fn valid_bar_style_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|r| r.is_ascii_lowercase() || r.is_ascii_digit() || r == '-')
}

/// The canonical cue names (sounds.go); an owning chunk may install a
/// predicate hook, in which case it decides.
fn known_sound(daemon: &Daemon, name: &str) -> bool {
    let hook = daemon
        .hooks
        .lock()
        .ok()
        .and_then(|hooks| hooks.known_sound.clone());
    if let Some(hook) = hook {
        return hook(name);
    }
    matches!(
        name,
        "notification"
            | "notification-critical"
            | "power-plug"
            | "power-unplug"
            | "battery-low"
            | "battery-full"
            | "device-added"
            | "device-removed"
            | "shutter"
            | "volume-change"
    )
}

/// Data-layout bar verbs (`bar list|move|...`), owned by the bar chunk.
const BAR_CLI_VERBS: &[&str] = &[
    "list", "catalog", "move", "show", "hide", "set", "position", "form", "defaults", "settings",
];

fn settings_patch(daemon: &Daemon, path: &str, value: Value) -> Result<(), String> {
    let hook = daemon
        .hooks
        .lock()
        .map_err(|_| "settings lock poisoned".to_string())?
        .settings_patch
        .clone();
    match hook {
        Some(hook) => hook(path, value),
        None => Err("settings not ready".to_string()),
    }
}

fn lock_session_via(daemon: &Daemon) -> String {
    let hook = daemon
        .hooks
        .lock()
        .ok()
        .and_then(|hooks| hooks.ensure_locked.clone());
    match hook {
        Some(hook) => match hook() {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("err lock: {err}"),
        },
        None => actions::lock_session(),
    }
}

/// Publishes a launcher toggle on the `launcher-ui` event topic for
/// the GPUI shell-ui. The seq keeps repeat toggles from being
/// suppressed as byte-identical frames, and the trailing idle frame
/// clears the retained toggle so a (re)subscribe cannot replay it
/// (the clipboard toggle contract).
fn publish_launcher_toggle(daemon: &Daemon) {
    let topic = daemon
        .topics
        .get("launcher-ui")
        .unwrap_or_else(|| daemon.register_event_topic("launcher-ui"));
    static TOGGLE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TOGGLE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    topic.publish_json(&json!({
        "action": "toggle",
        "seq": seq,
        "monitor": daemon.active_monitor()
    }));
    topic.publish_json(&json!({"action": "idle", "seq": seq}));
}

/// Publishes a power-menu toggle on the `power-ui` event topic for
/// the GPUI shell-ui (same seq + trailing-idle contract as the
/// launcher toggle).
fn publish_power_toggle(daemon: &Daemon) {
    let topic = daemon
        .topics
        .get("power-ui")
        .unwrap_or_else(|| daemon.register_event_topic("power-ui"));
    static TOGGLE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TOGGLE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    topic.publish_json(&json!({
        "action": "toggle",
        "seq": seq,
        "monitor": daemon.active_monitor()
    }));
    topic.publish_json(&json!({"action": "idle", "seq": seq}));
}

pub async fn dispatch_verb(daemon: &Daemon, line: &str) -> String {
    let fields: Vec<String> = line.split_whitespace().map(|s| s.to_string()).collect();
    if fields.is_empty() {
        return "err empty command".to_string();
    }
    let cmd = fields[0].clone();
    let args: Vec<String> = fields[1..].to_vec();
    let route_cmd: Option<String> = match cmd.as_str() {
        "menu" => {
            if args.len() == 1 && args[0] == "close" {
                return control::menu_close(daemon);
            }
            if args.len() == 1 && args[0] == "app-launcher" && lifecycle::shell_ui_enabled() {
                // The GPUI shell-ui owns the launcher surface: toggle
                // it over its topic instead of routing to the QS shell.
                publish_launcher_toggle(daemon);
                return "ok".to_string();
            }
            if args.len() == 1
                && (args[0] == "app-launcher"
                    || args[0] == "quick-settings"
                    || args[0] == "screenshot")
            {
                Some(line.to_string())
            } else if actions::menu_id(line).is_none() {
                return "err menu: unknown or malformed id".to_string();
            } else {
                Some(line.to_string())
            }
        }
        "bar" => {
            if !args.is_empty() && BAR_CLI_VERBS.contains(&args[0].as_str()) {
                let hook = daemon
                    .hooks
                    .lock()
                    .ok()
                    .and_then(|hooks| hooks.bar_cli.clone());
                return match hook {
                    Some(hook) => hook(daemon, &args),
                    None => "err bar: unavailable".to_string(),
                };
            }
            return match control::parse_bar_edge(&args) {
                Some((edge, action)) => control::bar_toggle(daemon, &edge, &action),
                None => "err bar: expected <top|bottom|left|right|all> <toggle|reveal|hide>, or a widget verb (list|catalog|move|show|hide|set|position|form|defaults|settings)".to_string(),
            };
        }
        "powerprofiles" => {
            let hook = daemon
                .hooks
                .lock()
                .ok()
                .and_then(|hooks| hooks.powerprofiles_cli.clone());
            if let Some(hook) = hook {
                return hook(daemon, &args);
            }
            return match crate::nightlight::powerprofiles::pp_state() {
                Some(state) => {
                    let refs: Vec<&str> = args.iter().map(|arg| arg.as_str()).collect();
                    state.cli(&refs)
                }
                None => "err power profiles unavailable".to_string(),
            };
        }
        "clipboard" if lifecycle::shell_ui_enabled() => {
            // The GPUI shell-ui owns the clipboard surface: toggle it
            // over its topic instead of routing to the QS shell. The
            // seq keeps repeat toggles from being suppressed as
            // byte-identical frames by the topic.
            let topic = daemon
                .topics
                .get("clipboard-ui")
                .unwrap_or_else(|| daemon.register_event_topic("clipboard-ui"));
            static TOGGLE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = TOGGLE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            topic.publish_json(&json!({
                "action": "toggle",
                "seq": seq,
                "monitor": daemon.active_monitor()
            }));
            // Clear the retained frame so a (re)subscribe does not
            // replay the toggle and spuriously flip the surface.
            topic.publish_json(&json!({"action": "idle", "seq": seq}));
            return "ok".to_string();
        }
        "launcher" if lifecycle::shell_ui_enabled() => {
            // The GPUI shell-ui owns the launcher surface (see the
            // menu app-launcher arm above).
            publish_launcher_toggle(daemon);
            return "ok".to_string();
        }
        "power" if lifecycle::shell_ui_enabled() => {
            // The GPUI shell-ui owns the power menu; its destructive
            // items still route through the confirm dialog.
            publish_power_toggle(daemon);
            return "ok".to_string();
        }
        _ => Some(cmd.clone()),
    };

    if let Some(route_line) = route_cmd.as_deref() {
        if route(route_line) {
            // `shell` is never disabled; ensure is idempotent, and an
            // explicit open wins over the idle-unload gate.
            daemon.ensure_component("shell");
            if lifecycle::parkable("shell") {
                daemon.set_gate("shell", true);
            }
            let id = route_surface_id(route_line);
            return control::daemon_shell_ipc(
                daemon,
                "openSurface",
                &[daemon.active_monitor(), id],
            );
        }
    }

    match cmd.as_str() {
        "voice" => lifecycle::voice_toggle(daemon),
        "barstyle" => {
            if args.len() != 1 || !valid_bar_style_id(&args[0]) {
                return "err barstyle: expected one product id".to_string();
            }
            match settings_patch(daemon, "barStyle", Value::String(args[0].clone())) {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("err barstyle: {err}"),
            }
        }
        "lock-quiesce" => {
            if !args.is_empty() {
                return "err lock-quiesce: takes no arguments".to_string();
            }
            daemon.set_lock_quiesced(true);
            "ok".to_string()
        }
        "lock" => {
            if args.len() == 1 && args[0] == "status" {
                return if control::is_locked() {
                    "locked".to_string()
                } else {
                    "unlocked".to_string()
                };
            }
            if daemon.is_lock_quiesced() {
                return "err lock: generation cutover is in progress".to_string();
            }
            if args.len() == 2 && args[0] == "session" {
                if args[1] != actions::lock_session_id() {
                    return "err lock: requested login1 session is not owned by this daemon"
                        .to_string();
                }
                let reply = lock_session_via(daemon);
                if reply == "ok" {
                    daemon.confirm_lock_recovery();
                }
                daemon.kick_qylock_guard_watcher();
                return reply;
            }
            if !args.is_empty() {
                return "err lock: expected no arguments, status, or session <id>".to_string();
            }
            let reply = lock_session_via(daemon);
            if reply == "ok" {
                daemon.confirm_lock_recovery();
            }
            daemon.kick_qylock_guard_watcher();
            reply
        }
        "unlock-prepare" => {
            if args.len() != 2 || args[0] != "session" {
                return "err unlock-prepare: expected session <id>".to_string();
            }
            if args[1] != actions::lock_session_id() {
                return "err unlock-prepare: requested login1 session is not owned by this daemon"
                    .to_string();
            }
            let Some(cycle) = daemon.current_sleep_cycle() else {
                return "err unlock-prepare: sleep guard is unavailable".to_string();
            };
            match cycle.prepare_unlock() {
                Ok(()) => {
                    daemon.kick_qylock_guard_watcher();
                    "ok".to_string()
                }
                Err(err) => format!("err unlock-prepare: {err}"),
            }
        }
        "sleep-ready" => {
            if !args.is_empty() {
                return "err sleep-ready: takes no arguments".to_string();
            }
            match daemon.current_sleep_cycle() {
                Some(cycle) if cycle.ready() => "ok".to_string(),
                _ => "err sleep-ready: guard is not ready".to_string(),
            }
        }
        "suspend" => {
            let Some(cycle) = daemon.current_sleep_cycle() else {
                return "err suspend: sleep guard is unavailable".to_string();
            };
            if args.is_empty() {
                return match cycle.request_suspend() {
                    Ok(()) => "ok".to_string(),
                    Err(err) => format!("err suspend: {err}"),
                };
            }
            if args.len() != 2 || args[0] != "transaction" {
                return "err suspend: expected no arguments or transaction <token>".to_string();
            }
            let (cancel_rx, request) = match daemon.start_suspend_request(&args[1]) {
                Ok(started) => started,
                Err(err) => return format!("err suspend: {err}"),
            };
            let result = cycle.request_suspend_context(cancel_rx);
            daemon.finish_suspend_request(&args[1], &request);
            match result {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("err suspend: {err}"),
            }
        }
        "suspend-cancel" => {
            if args.len() != 2 || args[0] != "transaction" {
                return "err suspend-cancel: expected transaction <token>".to_string();
            }
            match daemon.cancel_suspend_request(&args[1]) {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("err suspend-cancel: {err}"),
            }
        }
        "audio" => {
            if args.len() != 1 {
                return "err audio: expected up, down, or mute".to_string();
            }
            control::audio(daemon, &args[0])
        }
        "brightness" => {
            if args.len() != 1 {
                return "err brightness: expected up or down".to_string();
            }
            control::brightness(&args[0])
        }
        "osd" => {
            let Some(osd) = daemon.osd() else {
                return "err osd: unavailable".to_string();
            };
            match args.first().map(String::as_str) {
                Some("preview") => {
                    osd.publish_preview();
                    "ok".to_string()
                }
                Some("volume") => {
                    osd.refresh_audio();
                    "ok".to_string()
                }
                Some("mic") => {
                    osd.publish_mic_request();
                    "ok".to_string()
                }
                _ => "err osd: expected preview, volume, or mic".to_string(),
            }
        }
        "hub" => match args.len() {
            1 => control::hub(daemon, &args[0], ""),
            2 => control::hub(daemon, &args[0], &args[1]),
            _ => "err hub: expected open [section] or close".to_string(),
        },
        "wallpaper" => {
            if args.is_empty() {
                return actions::ipc_call_n("shell", "picker", "wallpaper", &[]);
            }
            if args[0] == "set" && args.len() >= 2 {
                let path = args[1..].join(" ");
                let hook = daemon
                    .hooks
                    .lock()
                    .ok()
                    .and_then(|hooks| hooks.wallpaper_set.clone());
                return match hook {
                    Some(hook) => hook(daemon, &path),
                    None => "err wallpaper: unavailable".to_string(),
                };
            }
            "err wallpaper: expected no arguments or set <path>".to_string()
        }
        "theme" => {
            if args.is_empty() {
                return "err theme: expected a scheme name (or `catalog`)".to_string();
            }
            if args[0] == "remove" && args.len() >= 2 {
                let id = args[1..].join(" ");
                let remove_hook = daemon
                    .hooks
                    .lock()
                    .ok()
                    .and_then(|hooks| hooks.remove_user_theme.clone());
                let Some(remove_hook) = remove_hook else {
                    return "err theme: unavailable".to_string();
                };
                let current = daemon
                    .hooks
                    .lock()
                    .ok()
                    .and_then(|hooks| hooks.settings_theme_name.clone())
                    .map(|hook| hook())
                    .unwrap_or_default();
                if current == id {
                    if let Err(err) =
                        settings_patch(daemon, "theme.theme", Value::String("Default".to_string()))
                    {
                        return format!("err theme: {err}");
                    }
                }
                return match remove_hook(&id) {
                    Ok(()) => "ok".to_string(),
                    Err(err) => format!("err theme: {err}"),
                };
            }
            match settings_patch(daemon, "theme.theme", Value::String(args.join(" "))) {
                Ok(()) => "ok".to_string(),
                Err(err) => format!("err theme: {err}"),
            }
        }
        "gtk" => {
            if args.len() != 2 || args[0] != "apply" {
                return "err gtk: expected `apply <light|dark>`".to_string();
            }
            if args[1] != "light" && args[1] != "dark" {
                return "err gtk: mode must be light or dark".to_string();
            }
            let hook = daemon
                .hooks
                .lock()
                .ok()
                .and_then(|hooks| hooks.gtk_reload.clone());
            match hook {
                Some(hook) => {
                    hook(&args[1]);
                    "ok".to_string()
                }
                None => "err gtk: unavailable".to_string(),
            }
        }
        "reload" => lifecycle::reload_components(daemon).await,
        "status" => lifecycle::component_status(daemon),
        "ping" => "ok".to_string(),
        "signature" => daemon
            .wmc
            .caps()
            .map(|caps| caps.instance)
            .unwrap_or_default(),
        "quit" => {
            daemon.signal_quit();
            "ok".to_string()
        }
        "plugin" => {
            if args.is_empty() {
                return "err plugin: missing id".to_string();
            }
            daemon.ensure_component("shell");
            control::daemon_shell_ipc(
                daemon,
                "openSurface",
                &[daemon.active_monitor(), format!("plugin:{}", args[0])],
            )
        }
        "plugins" => {
            if !args.is_empty() && args[0] == "reload" {
                "ok".to_string()
            } else {
                "err plugins: unknown action".to_string()
            }
        }
        "state" => {
            if args.len() < 2 {
                return "err state: need <name> <0|1>".to_string();
            }
            daemon.set_palette_visible(&args[0], args[1] == "1");
            "ok".to_string()
        }
        "sound" => {
            if args.len() != 1 || !known_sound(daemon, &args[0]) {
                return "err sound: expected a known event".to_string();
            }
            daemon.play_sound(&args[0]);
            "ok".to_string()
        }
        "record" => {
            let hook = daemon
                .hooks
                .lock()
                .ok()
                .and_then(|hooks| hooks.record_verb.clone());
            match hook {
                Some(hook) => hook(daemon, &args),
                None => crate::media::record_verb(&args),
            }
        }
        _ => format!("err unknown command: {cmd}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::sleepwake::{SleepCycle, SleepDelay, SleepInhibitor};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    // Env-mutating tests in this crate serialize on the one shared
    // lock in settings::test_support (per-module locks raced each
    // other through process-global env).
    fn env_guard() -> std::sync::MutexGuard<'static, ()> {
        crate::settings::test_support::env_lock()
    }

    type RecordedCalls = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    #[tokio::test]
    async fn dispatch_control_errors() {
        // Mirrors control_test.go's TestDispatchControlErrors: every
        // malformed verb answers with its verb-scoped error before any
        // IPC or subprocess.
        let daemon = Daemon::new();
        let cases: &[(&str, &str)] = &[
            ("menu", "err menu"),
            ("menu bogus", "err menu"),
            ("bar", "err bar"),
            ("bar left", "err bar"),
            ("bar sideways toggle", "err bar"),
            ("bar left sideways", "err bar"),
            ("audio", "err audio"),
            ("audio sideways", "err audio"),
            ("brightness", "err brightness"),
            ("brightness sideways", "err brightness"),
            ("hub", "err hub"),
            ("hub bogus", "err hub"),
            ("lock-quiesce now", "err lock-quiesce"),
            ("sleep-ready", "err sleep-ready"),
            ("sleep-ready now", "err sleep-ready"),
            ("suspend", "err suspend"),
            ("suspend now", "err suspend"),
            ("suspend transaction", "err suspend"),
            ("suspend-cancel", "err suspend-cancel"),
            ("suspend-cancel transaction", "err suspend-cancel"),
            ("suspend-cancel transaction bad/", "err suspend-cancel"),
        ];
        for (cmd, prefix) in cases {
            let got = dispatch_verb(&daemon, cmd).await;
            assert!(
                got.starts_with(prefix),
                "dispatch({cmd:?}) = {got:?}, want prefix {prefix}"
            );
        }
    }

    fn set_env(key: &str, value: &str) {
        std::env::set_var(key, value);
    }

    #[tokio::test]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn lock_status_clears_stale_marker() {
        // Mirrors control_test.go's TestLockStatus via the real env seam.
        let _guard = env_guard();
        let dir = std::env::temp_dir().join(format!("redku-dispatch-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_env("XDG_RUNTIME_DIR", dir.to_str().unwrap());
        set_env("XDG_SESSION_ID", "test");
        let daemon = Daemon::new();
        assert_eq!(dispatch_verb(&daemon, "lock status").await, "unlocked");
        let marker = dir.join("qylock.test.locked");
        std::fs::write(&marker, b"").unwrap();
        assert_eq!(dispatch_verb(&daemon, "lock status").await, "unlocked");
        assert!(!marker.exists(), "stale lock marker not cleared");
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test]
    async fn lock_quiesce_rejects_new_launches() {
        let daemon = Daemon::new();
        assert_eq!(dispatch_verb(&daemon, "lock-quiesce").await, "ok");
        assert_eq!(
            dispatch_verb(&daemon, "lock").await,
            "err lock: generation cutover is in progress"
        );
    }

    #[tokio::test]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn lock_session_rejects_another_session() {
        let _guard = env_guard();
        set_env("XDG_SESSION_ID", "session-a");
        let daemon = Daemon::new();
        assert_eq!(
            dispatch_verb(&daemon, "lock session session-b").await,
            "err lock: requested login1 session is not owned by this daemon"
        );
        assert_eq!(
            dispatch_verb(&daemon, "unlock-prepare session session-b").await,
            "err unlock-prepare: requested login1 session is not owned by this daemon"
        );
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn unlock_prepare_kicks_guard_watcher() {
        // Mirrors sleepwake_test.go's kick tests with a fake cycle.
        let _guard = env_guard();
        let dir =
            std::env::temp_dir().join(format!("redku-dispatch-unlock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        set_env("XDG_RUNTIME_DIR", dir.to_str().unwrap());
        set_env("XDG_SESSION_ID", "unlock-kick");
        let cycle = fake_cycle(true, true);
        cycle.set_session_active(true);
        let daemon = Daemon::new_shared();
        daemon.set_sleep_cycle(Some(cycle));
        assert_eq!(
            dispatch_verb(&daemon, "unlock-prepare session unlock-kick").await,
            "ok"
        );
        let kicked =
            tokio::time::timeout(Duration::from_millis(200), daemon.guard_kick().notified()).await;
        assert!(
            kicked.is_ok(),
            "unlock prepare did not kick the guard watcher"
        );
        std::env::remove_var("XDG_SESSION_ID");
    }

    #[tokio::test]
    // env_guard must span the awaits: it serializes env-mutating tests.
    #[allow(clippy::await_holding_lock)]
    async fn lock_dispatch_kicks_guard_watcher() {
        let _guard = env_guard();
        set_env("XDG_SESSION_ID", "lock-kick");
        let daemon = Daemon::new_shared();
        daemon.install_hooks(|hooks| {
            hooks.ensure_locked = Some(Arc::new(|| Ok(())));
        });
        assert_eq!(dispatch_verb(&daemon, "lock").await, "ok");
        let kicked =
            tokio::time::timeout(Duration::from_millis(200), daemon.guard_kick().notified()).await;
        assert!(
            kicked.is_ok(),
            "lock did not kick the fallback guard watcher"
        );
        std::env::remove_var("XDG_SESSION_ID");
    }

    struct FakeInhibitor {
        held: Mutex<bool>,
        max: Duration,
    }

    impl FakeInhibitor {
        fn new(held: bool, max: Duration) -> FakeInhibitor {
            FakeInhibitor {
                held: Mutex::new(held),
                max,
            }
        }
    }

    impl SleepInhibitor for FakeInhibitor {
        fn acquire(&self, _timeout: Duration) -> Result<(), String> {
            *self.held.lock().unwrap() = true;
            Ok(())
        }
        fn release(&self) {
            *self.held.lock().unwrap() = false;
        }
        fn held(&self) -> bool {
            *self.held.lock().unwrap()
        }
    }

    impl SleepDelay for FakeInhibitor {
        fn limit(&self) -> Duration {
            self.max
        }
    }

    fn fake_cycle(block_held: bool, delay_held: bool) -> Arc<SleepCycle> {
        let block: Arc<dyn SleepInhibitor> =
            Arc::new(FakeInhibitor::new(block_held, Duration::ZERO));
        let delay: Arc<dyn SleepDelay> =
            Arc::new(FakeInhibitor::new(delay_held, Duration::from_secs(15)));
        let mut cycle = SleepCycle::new(block, delay);
        cycle.suspend_offset = Some(Arc::new(|| 0));
        cycle.logf = Arc::new(|_| {});
        cycle.lock = Arc::new(|_| Ok(()));
        Arc::new(cycle)
    }

    #[tokio::test]
    async fn sleep_ready_requires_current_protection() {
        // Mirrors sleepwake_test.go's TestSleepReadyRequiresTheCurrentSessionProtection.
        let cycle = fake_cycle(true, true);
        let daemon = Daemon::new_shared();
        daemon.set_sleep_cycle(Some(cycle.clone()));
        assert_eq!(dispatch_verb(&daemon, "sleep-ready").await, "ok");
        cycle.block.release();
        let got = dispatch_verb(&daemon, "sleep-ready").await;
        assert!(got.starts_with("err sleep-ready"), "{got}");
        cycle.set_session_active(false);
        let got = dispatch_verb(&daemon, "sleep-ready").await;
        assert!(got.starts_with("err sleep-ready"), "{got}");
        assert!(cycle.protect());
        assert_eq!(dispatch_verb(&daemon, "sleep-ready").await, "ok");
        cycle.delay.release();
        let got = dispatch_verb(&daemon, "sleep-ready").await;
        assert!(got.starts_with("err sleep-ready"), "{got}");
    }

    #[tokio::test]
    async fn signature_no_provider_is_empty() {
        // Mirrors daemon_test.go's TestSignatureCommandNoProvider.
        let mut daemon = Daemon::new();
        daemon.wmc = Arc::new(redku_wm::Client::open_named("does-not-exist"));
        assert_eq!(dispatch_verb(&daemon, "signature").await, "");
    }

    #[tokio::test]
    async fn surface_verbs_route_to_shell_ipc() {
        let daemon = Daemon::new_shared();
        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        daemon.install_hooks(move |hooks| {
            hooks.shell_ipc = Some(Arc::new(move |func: &str, args: &[String]| {
                recorded
                    .lock()
                    .unwrap()
                    .push((func.to_string(), args.to_vec()));
                "ok".to_string()
            }));
        });
        // The launcher verbs are covered by
        // launcher_verbs_toggle_shell_ui_when_enabled: with shell-ui
        // enabled they publish a topic toggle instead of routing here.
        for (verb, id) in [
            ("menu theme", "theme"),
            ("menu theme#gallery", "theme#gallery"),
            ("quicksettings", "settings"),
        ] {
            calls.lock().unwrap().clear();
            // activeMonitor is "" on a cold cache; the framed call is
            // openSurface(mon, id) either way.
            assert_eq!(dispatch_verb(&daemon, verb).await, "ok", "{verb}");
            let seen = calls.lock().unwrap();
            assert_eq!(seen.len(), 1, "{verb}: {seen:?}");
            assert_eq!(seen[0].0, "openSurface");
            assert_eq!(seen[0].1[1], id, "{verb}");
        }
    }

    /// Serves one subscription on a socketpair and returns the client end
    /// (mirrors wmclient's test helper).
    fn serve_on_pair(
        daemon: &Daemon,
        topic_name: &str,
    ) -> tokio::io::BufReader<tokio::net::unix::OwnedReadHalf> {
        use tokio::io::BufReader;
        let topic = daemon.topic(topic_name).expect("topic registered");
        let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        let (read_half, write_half) = server.into_split();
        let (client_read, client_write) = client.into_split();
        std::mem::forget(client_write);
        tokio::spawn(crate::topics::serve_subscription(
            topic,
            write_half,
            read_half,
            daemon.quit_receiver(),
        ));
        BufReader::new(client_read)
    }

    async fn next_topic_frame(
        reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Value {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("frame timed out")
            .expect("read frame");
        serde_json::from_str(line.trim()).expect("frame is json")
    }

    // The env guard intentionally spans the awaits: dispatch reads
    // the process env it publishes the toggle under.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn launcher_verbs_toggle_shell_ui_when_enabled() {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;
        let _guard = env_guard();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> =
            ["HOME", "XDG_CONFIG_HOME", "REDKU_SHELL_UI_BIN", "PATH"]
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
        let home =
            std::env::temp_dir().join(format!("redku-launcher-dispatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("cfg")).expect("temp cfg");
        let bin = home.join("redku-shell-ui");
        std::fs::write(&bin, "#!/bin/sh\n").expect("temp bin");
        std::fs::set_permissions(&bin, Permissions::from_mode(0o755)).expect("chmod bin");
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join("cfg"));
        std::env::set_var("PATH", "");
        std::env::remove_var("REDKU_SHELL_UI_BIN");

        let daemon = Daemon::new_shared();
        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        daemon.install_hooks(move |hooks| {
            hooks.shell_ipc = Some(Arc::new(move |func: &str, args: &[String]| {
                recorded
                    .lock()
                    .unwrap()
                    .push((func.to_string(), args.to_vec()));
                "ok".to_string()
            }));
        });

        // Disabled (no resolvable shell-ui binary): the verbs route to
        // the QS shell over IPC, as before.
        assert_eq!(dispatch_verb(&daemon, "launcher").await, "ok");
        assert_eq!(dispatch_verb(&daemon, "menu app-launcher").await, "ok");
        {
            let seen = calls.lock().unwrap();
            assert_eq!(seen.len(), 2, "{seen:?}");
            assert!(seen.iter().all(|(func, args)| func == "openSurface"
                && args.get(1).map(String::as_str) == Some("launcher")));
        }

        // Enabled: both verbs publish toggle+idle on launcher-ui and
        // never reach the QS IPC.
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        daemon.register_event_topic("launcher-ui");
        let mut reader = serve_on_pair(&daemon, "launcher-ui");
        // The serving task subscribes asynchronously; publishing before
        // it registers would leave only the trailing idle frame for the
        // replay. Wait for the subscription to land.
        {
            let topic = daemon.topic("launcher-ui").expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(topic.subscriber_count() > 0, "subscriber never registered");
        }
        assert_eq!(dispatch_verb(&daemon, "launcher").await, "ok");
        let toggle = next_topic_frame(&mut reader).await;
        assert_eq!(toggle["action"], json!("toggle"));
        let idle = next_topic_frame(&mut reader).await;
        assert_eq!(idle["action"], json!("idle"));
        assert_eq!(idle["seq"], toggle["seq"]);
        assert_eq!(dispatch_verb(&daemon, "menu app-launcher").await, "ok");
        let toggle2 = next_topic_frame(&mut reader).await;
        assert_eq!(toggle2["action"], json!("toggle"));
        assert!(
            toggle2["seq"].as_u64().unwrap_or(0) > toggle["seq"].as_u64().unwrap_or(0),
            "repeat toggles must carry a fresh seq: {toggle} -> {toggle2}"
        );
        let _ = next_topic_frame(&mut reader).await; // trailing idle
        assert_eq!(calls.lock().unwrap().len(), 2, "no QS IPC while enabled");

        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn power_verb_toggles_shell_ui_when_enabled() {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;
        let _guard = env_guard();
        let saved: Vec<(&str, Option<std::ffi::OsString>)> =
            ["HOME", "XDG_CONFIG_HOME", "REDKU_SHELL_UI_BIN", "PATH"]
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
        let home =
            std::env::temp_dir().join(format!("redku-power-dispatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("cfg")).expect("temp cfg");
        let bin = home.join("redku-shell-ui");
        std::fs::write(&bin, "#!/bin/sh\n").expect("temp bin");
        std::fs::set_permissions(&bin, Permissions::from_mode(0o755)).expect("chmod bin");
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join("cfg"));
        std::env::set_var("PATH", "");
        std::env::remove_var("REDKU_SHELL_UI_BIN");

        let daemon = Daemon::new_shared();
        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        daemon.install_hooks(move |hooks| {
            hooks.shell_ipc = Some(Arc::new(move |func: &str, args: &[String]| {
                recorded
                    .lock()
                    .unwrap()
                    .push((func.to_string(), args.to_vec()));
                "ok".to_string()
            }));
        });

        // Disabled: routes to the QS settings surface (the Hub).
        assert_eq!(dispatch_verb(&daemon, "power").await, "ok");
        {
            let seen = calls.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].0, "openSurface");
            assert_eq!(seen[0].1[1], "settings");
        }

        // Enabled: publishes toggle+idle on power-ui, no QS IPC.
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        daemon.register_event_topic("power-ui");
        let mut reader = serve_on_pair(&daemon, "power-ui");
        {
            let topic = daemon.topic("power-ui").expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(topic.subscriber_count() > 0, "subscriber never registered");
        }
        assert_eq!(dispatch_verb(&daemon, "power").await, "ok");
        let toggle = next_topic_frame(&mut reader).await;
        assert_eq!(toggle["action"], json!("toggle"));
        let idle = next_topic_frame(&mut reader).await;
        assert_eq!(idle["action"], json!("idle"));
        assert_eq!(idle["seq"], toggle["seq"]);
        assert_eq!(calls.lock().unwrap().len(), 1, "no QS IPC while enabled");

        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn misc_verbs() {
        let daemon = Daemon::new();
        assert_eq!(dispatch_verb(&daemon, "ping").await, "ok");
        assert_eq!(dispatch_verb(&daemon, "").await, "err empty command");
        assert_eq!(
            dispatch_verb(&daemon, "frobnicate").await,
            "err unknown command: frobnicate"
        );
        assert_eq!(dispatch_verb(&daemon, "plugins reload").await, "ok");
        assert_eq!(dispatch_verb(&daemon, "sound shutter").await, "ok");
        assert_eq!(
            dispatch_verb(&daemon, "sound bogus").await,
            "err sound: expected a known event"
        );
        assert_eq!(
            dispatch_verb(&daemon, "barstyle BAD_ID").await,
            "err barstyle: expected one product id"
        );
        assert_eq!(
            dispatch_verb(&daemon, "barstyle qsbar").await,
            "err barstyle: settings not ready"
        );
        assert_eq!(
            dispatch_verb(&daemon, "theme").await,
            "err theme: expected a scheme name (or `catalog`)"
        );
        assert_eq!(
            dispatch_verb(&daemon, "gtk apply blue").await,
            "err gtk: mode must be light or dark"
        );
    }
}
