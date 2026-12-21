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

/// The GPUI shell-ui toggle topics. They are registered once at daemon start
/// (`register_ui_topics`) so shell-ui's subscription threads attach before the
/// first keypress: topics registered lazily inside `publish_*` were still
/// "unknown topic" while the first press published into the void.
pub const LAUNCHER_UI_TOPIC: &str = "launcher-ui";
pub const POWER_UI_TOPIC: &str = "power-ui";
pub const CLIPBOARD_UI_TOPIC: &str = "clipboard-ui";
/// Ordered surface channel owned by the Quickshell shell (overview, bar,
/// menus, notifications, plugins, stand-down surfaces). Carrying these over a
/// daemon topic instead of spawning `qs ipc` per keypress means a press while
/// the shell is still loading waits in the daemon instead of being dropped.
pub const SHELL_SURFACE_TOPIC: &str = "shell-surface";

/// Registers every surface toggle topic on a fresh daemon. Idempotent: an
/// existing topic is kept, never replaced, so a repeat call cannot drop live
/// subscribers or a held pending press. Called before the control socket binds
/// so no client can observe a daemon whose topics are not yet addressable.
pub fn register_ui_topics(daemon: &Daemon) {
    daemon.ensure_event_topic(LAUNCHER_UI_TOPIC);
    daemon.ensure_event_topic(POWER_UI_TOPIC);
    daemon.ensure_event_topic(CLIPBOARD_UI_TOPIC);
    daemon.ensure_event_topic(SHELL_SURFACE_TOPIC);
    register_panel_relays(daemon);
}

/// GPUI bar panel relays (the `tray.panel` pattern): bar-segment
/// clicks that open QML-hosted qsbar panels land here and ride the
/// shell-surface topic, where VariantRoot flips the matching
/// Theme visibility (`dashboard` via `openDashboard()`, `workspace`
/// via toggle). One-shot opens (`clock.dashboard`) use request
/// semantics; true toggles (`workspace.panel`) use toggle-keyed
/// surface semantics. The daemon stamps the active monitor, so
/// panels anchor on the output being clicked. Idempotent: the
/// calls registry replaces the handler on re-registration, like
/// the topics above.
fn register_panel_relays(daemon: &Daemon) {
    let daemon_arc = daemon.arc();
    daemon.register_concurrent_call("clock.dashboard", move |_raw| {
        if let Some(d) = &daemon_arc {
            // One-shot open (QML openDashboard is not a toggle):
            // request semantics, so a repeat press while the shell
            // is unsubscribed replaces instead of cancelling.
            publish_shell_request(d, "dashboard");
        }
        Ok(Value::Null)
    });
    let daemon_arc = daemon.arc();
    daemon.register_concurrent_call("workspace.panel", move |_raw| {
        if let Some(d) = &daemon_arc {
            publish_shell_surface(d, "workspace");
        }
        Ok(Value::Null)
    });
}

/// Publishes one toggle+idle pair for a shell-ui surface. The seq keeps
/// repeat toggles from being suppressed as byte-identical frames; the
/// trailing idle frame clears the retained state so a later resubscribe
/// cannot replay a stale toggle. A toggle published while shell-ui is not
/// subscribed is held by the topic for the first subscriber instead of being
/// lost (see `StateTopic::publish_toggle_json`).
fn publish_ui_toggle(daemon: &Daemon, topic_name: &str) {
    let topic = daemon.ensure_event_topic(topic_name);
    static TOGGLE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TOGGLE_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    topic.publish_toggle_json(
        &json!({
            "action": "toggle",
            "seq": seq,
            "monitor": daemon.active_monitor()
        }),
        &json!({"action": "idle", "seq": seq}),
    );
}

/// Publishes a toggle for a Quickshell-hosted surface on the shared
/// `shell-surface` topic. Keyed by surface id so presses for two different
/// surfaces while the shell boots are both held; two presses for the same
/// surface still cancel out.
pub(crate) fn publish_shell_surface(daemon: &Daemon, id: &str) {
    let topic = daemon.ensure_event_topic(SHELL_SURFACE_TOPIC);
    static SHELL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SHELL_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    topic.publish_toggle_keyed_json(
        id,
        &json!({
            "action": "toggle",
            "id": id,
            "seq": seq,
            "monitor": daemon.active_monitor()
        }),
        &json!({"action": "idle", "seq": seq}),
    );
}

/// Publishes a non-parity request (`voice` show/off) for a Quickshell
/// surface; the newest request for the same id replaces an older pending one.
pub(crate) fn publish_shell_request(daemon: &Daemon, id: &str) {
    let topic = daemon.ensure_event_topic(SHELL_SURFACE_TOPIC);
    static REQUEST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = REQUEST_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    topic.publish_request_keyed_json(
        id,
        &json!({
            "action": "surface",
            "id": id,
            "seq": seq,
            "monitor": daemon.active_monitor()
        }),
        &json!({"action": "idle", "seq": seq}),
    );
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
                publish_ui_toggle(daemon, LAUNCHER_UI_TOPIC);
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
            // over its topic instead of routing to the QS shell.
            publish_ui_toggle(daemon, CLIPBOARD_UI_TOPIC);
            return "ok".to_string();
        }
        "launcher" if lifecycle::shell_ui_enabled() => {
            // The GPUI shell-ui owns the launcher surface (see the
            // menu app-launcher arm above).
            publish_ui_toggle(daemon, LAUNCHER_UI_TOPIC);
            return "ok".to_string();
        }
        "power" if lifecycle::shell_ui_enabled() => {
            // The GPUI shell-ui owns the power menu; its destructive
            // items still route through the confirm dialog.
            publish_ui_toggle(daemon, POWER_UI_TOPIC);
            return "ok".to_string();
        }
        _ => Some(cmd.clone()),
    };

    if let Some(route_line) = route_cmd.as_deref() {
        if route(route_line) {
            let id = route_surface_id(route_line);
            // The Hub and the keys overlay are launched by the daemon
            // directly: neither depends on Quickshell having finished
            // loading, and spawning `qs ipc` here used to fail after a
            // 1.5 s retry and swallow the first press after login.
            if id == "settings" {
                return control::hub(daemon, "open", "");
            }
            if id == "cheatsheet" {
                return control::cheatsheet_toggle(daemon);
            }
            // `shell` is never disabled; ensure is idempotent, and an
            // explicit open wins over the idle-unload gate. The topic holds
            // the press until the shell's SurfaceFeed subscribes.
            daemon.ensure_component("shell");
            if lifecycle::parkable("shell") {
                daemon.set_gate("shell", true);
            }
            publish_shell_surface(daemon, &id);
            return "ok".to_string();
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
            if args.len() == 2 && args[0] == "set-step" {
                let Ok(step) = args[1].parse::<i64>() else {
                    return "err audio: step must be an integer from 1 to 20".to_string();
                };
                if !(1..=20).contains(&step) {
                    return "err audio: step must be an integer from 1 to 20".to_string();
                }
                return match settings_patch(daemon, "audio.volumeStep", json!(step)) {
                    Ok(()) => "ok".to_string(),
                    Err(err) => format!("err audio: {err}"),
                };
            }
            if args.len() != 1 {
                return "err audio: expected up, down, mute, or set-step <1-20>".to_string();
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
                Some("lock") => match args.get(1).map(String::as_str) {
                    Some(key @ ("caps" | "num" | "scroll")) => match daemon.lockkeys() {
                        Some(lockkeys) => {
                            lockkeys.request(key);
                            "ok".to_string()
                        }
                        None => "err osd: unavailable".to_string(),
                    },
                    _ => "err osd: expected lock caps, num, or scroll".to_string(),
                },
                _ => "err osd: expected preview, volume, mic, or lock <key>".to_string(),
            }
        }
        "hub" => match args.len() {
            1 => control::hub(daemon, &args[0], ""),
            2 => control::hub(daemon, &args[0], &args[1]),
            _ => "err hub: expected open [section] or close".to_string(),
        },
        "wallpaper" => {
            if args.is_empty() {
                // Same daemon-topic route as every other surface: a press
                // while Quickshell is still loading waits in the topic
                // instead of burning ten `qs ipc` retries and vanishing.
                daemon.ensure_component("shell");
                if lifecycle::parkable("shell") {
                    daemon.set_gate("shell", true);
                }
                publish_shell_surface(daemon, "picker:wallpaper");
                return "ok".to_string();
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
            publish_shell_surface(daemon, &format!("plugin:{}", args[0]));
            "ok".to_string()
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
        // audio set-step validates its range before touching settings.
        for cmd in ["audio set-step 0", "audio set-step 21", "audio set-step x"] {
            let got = dispatch_verb(&daemon, cmd).await;
            assert!(
                got.starts_with("err audio: step must be an integer from 1 to 20"),
                "dispatch({cmd:?}) = {got:?}"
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
    async fn surface_verbs_use_the_shell_surface_topic_and_direct_verbs() {
        let daemon = Daemon::new_shared();
        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let hubs: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let hubs_rec = hubs.clone();
        let sheets = Arc::new(Mutex::new(0u32));
        let sheets_rec = sheets.clone();
        daemon.install_hooks(move |hooks| {
            hooks.shell_ipc = Some(Arc::new(move |func: &str, args: &[String]| {
                recorded
                    .lock()
                    .unwrap()
                    .push((func.to_string(), args.to_vec()));
                "ok".to_string()
            }));
            hooks.hub = Some(Arc::new(move |_d, sub: &str, section: &str| {
                hubs_rec
                    .lock()
                    .unwrap()
                    .push((sub.to_string(), vec![section.to_string()]));
                "ok".to_string()
            }));
            hooks.cheatsheet = Some(Arc::new(move |_d| {
                *sheets_rec.lock().unwrap() += 1;
                "ok".to_string()
            }));
        });
        register_ui_topics(&daemon);
        // A press before the QML shell subscribes (boot) waits on the topic.
        assert_eq!(dispatch_verb(&daemon, "overview").await, "ok");
        let mut reader = serve_on_pair(&daemon, SHELL_SURFACE_TOPIC);
        {
            let topic = daemon.topic(SHELL_SURFACE_TOPIC).expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(topic.subscriber_count() > 0, "subscriber never registered");
        }
        let held = next_topic_frame(&mut reader).await;
        assert_eq!(held["action"], json!("idle"));
        let held = next_topic_frame(&mut reader).await;
        assert_eq!(held["action"], json!("toggle"));
        assert_eq!(held["id"], json!("overview"));
        // Another surface is queued independently while the shell is booting.
        assert_eq!(dispatch_verb(&daemon, "menu theme").await, "ok");
        let frame = next_topic_frame(&mut reader).await;
        assert_eq!(frame["action"], json!("toggle"));
        assert_eq!(frame["id"], json!("theme"));
        let _ = next_topic_frame(&mut reader).await; // trailing idle
                                                     // The wallpaper picker (Super+W) uses the same topic, keyed by
                                                     // its picker id, rather than the old blocking `qs ipc` path.
        assert_eq!(dispatch_verb(&daemon, "wallpaper").await, "ok");
        let frame = next_topic_frame(&mut reader).await;
        assert_eq!(frame["action"], json!("toggle"));
        assert_eq!(frame["id"], json!("picker:wallpaper"));
        let _ = next_topic_frame(&mut reader).await; // trailing idle
                                                     // Settings opens the Hub directly; cheatsheet spawns its overlay
                                                     // directly: neither waits on Quickshell IPC.
        assert_eq!(dispatch_verb(&daemon, "quicksettings").await, "ok");
        assert_eq!(dispatch_verb(&daemon, "menu quick-settings").await, "ok");
        assert_eq!(dispatch_verb(&daemon, "cheatsheet").await, "ok");
        assert_eq!(*sheets.lock().unwrap(), 1);
        {
            let seen = hubs.lock().unwrap();
            assert_eq!(seen.len(), 2, "{seen:?}");
            assert!(seen
                .iter()
                .all(|(sub, args)| sub == "open" && args == &vec![String::new()]));
        }
        assert!(
            calls.lock().unwrap().is_empty(),
            "surface verbs must not spawn qs ipc: {:?}",
            calls.lock().unwrap()
        );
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
        tokio::spawn(crate::topics::serve_subscription_named(
            topic_name.to_string(),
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

        // Disabled (no resolvable shell-ui binary): the verbs publish over
        // the QML shell-surface topic instead of spawning qs ipc.
        register_ui_topics(&daemon);
        let mut qml_reader = serve_on_pair(&daemon, SHELL_SURFACE_TOPIC);
        {
            let topic = daemon.topic(SHELL_SURFACE_TOPIC).expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        assert_eq!(dispatch_verb(&daemon, "launcher").await, "ok");
        let qframe = next_topic_frame(&mut qml_reader).await;
        assert_eq!(qframe["action"], json!("toggle"));
        assert_eq!(qframe["id"], json!("launcher"));
        let _ = next_topic_frame(&mut qml_reader).await; // idle
        assert_eq!(dispatch_verb(&daemon, "menu app-launcher").await, "ok");
        let qframe = next_topic_frame(&mut qml_reader).await;
        assert_eq!(qframe["action"], json!("toggle"));
        let _ = next_topic_frame(&mut qml_reader).await; // idle
        assert!(calls.lock().unwrap().is_empty(), "no QS IPC while disabled");

        // Enabled: both verbs publish toggle+idle on launcher-ui and
        // never reach the QS IPC.
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        // Production order: topics exist before any client subscribes or any
        // verb runs; the subscriber is attached before the first press.
        register_ui_topics(&daemon);
        let mut reader = serve_on_pair(&daemon, LAUNCHER_UI_TOPIC);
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
        assert_eq!(calls.lock().unwrap().len(), 0, "no QS IPC at all");

        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn shell_surface_tray_toggle_frame_golden() {
        // The GPUI tray overflow toggle reaches the QML TrayPanel
        // through this relay: tray.panel publishes a keyed toggle
        // for id "tray" (publish_shell_surface), which SurfaceFeed
        // in QML turns into a tray surface request on the active
        // monitor. Frame shape pinned here.
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        let mut reader = serve_on_pair(&daemon, SHELL_SURFACE_TOPIC);
        {
            let topic = daemon.topic(SHELL_SURFACE_TOPIC).expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(topic.subscriber_count() > 0, "subscriber never registered");
        }
        publish_shell_surface(&daemon, "tray");
        let frame = next_topic_frame(&mut reader).await;
        assert_eq!(frame["action"], json!("toggle"));
        assert_eq!(frame["id"], json!("tray"));
        assert!(
            frame["monitor"].is_string(),
            "monitor rides the frame as a string: {frame}"
        );
        assert!(frame["seq"].is_number(), "toggle carries a seq: {frame}");
        let idle = next_topic_frame(&mut reader).await;
        assert_eq!(idle["action"], json!("idle"));
        assert_eq!(idle["seq"], frame["seq"]);
    }

    #[test]
    fn bar_panel_relays_register_and_relay() {
        // GPUI bar clock/workspace clicks reach the QML panels
        // through these relays (VariantRoot dashboard/workspace
        // cases), same shell-surface topic as tray.panel.
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        for method in ["clock.dashboard", "workspace.panel"] {
            assert_eq!(
                daemon.calls.order(method),
                crate::topics::CallOrder::Concurrent,
                "{method} must opt into concurrent execution"
            );
            let handler = daemon.calls.get(method).expect("relay handler");
            handler(json!({})).unwrap();
        }
        assert!(daemon.topic(SHELL_SURFACE_TOPIC).is_some());
    }

    #[tokio::test]
    async fn transport_and_dashboard_double_press_delivers_once_not_cancelled() {
        // M1: one-shot verbs (music.transport, clock.dashboard) use
        // request semantics. Two presses while QS is unsubscribed
        // must deliver the newest request once — never cancel to
        // nothing the way toggle-keyed pending presses do.
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        let bar =
            crate::media::bar_media::BarPublisher::new(Arc::new(crate::topics::StateTopic::new()));
        crate::media::music::register_music(&daemon, bar);
        let transport = daemon.calls.get("music.transport").expect("transport");
        transport(json!({"action": "next"})).unwrap();
        transport(json!({"action": "next"})).unwrap();
        let clock = daemon.calls.get("clock.dashboard").expect("clock");
        clock(json!({})).unwrap();
        clock(json!({})).unwrap();
        let mut reader = serve_on_pair(&daemon, SHELL_SURFACE_TOPIC);
        let mut frames = Vec::new();
        for _ in 0..6 {
            let mut line = String::new();
            use tokio::io::AsyncBufReadExt;
            match tokio::time::timeout(Duration::from_millis(300), reader.read_line(&mut line))
                .await
            {
                Ok(Ok(0)) | Err(_) => break,
                Ok(Ok(_)) => frames.push(serde_json::from_str::<Value>(line.trim()).unwrap()),
                Ok(Err(e)) => panic!("read: {e}"),
            }
        }
        let mut ids: Vec<String> = frames
            .iter()
            .filter(|f| f.get("action") == Some(&json!("surface")))
            .filter_map(|f| f.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            vec!["dashboard".to_string(), "mpris:next".to_string()],
            "frames: {frames:?}"
        );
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
        let hubs: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let hubs_rec = hubs.clone();
        daemon.install_hooks(move |hooks| {
            hooks.shell_ipc = Some(Arc::new(move |func: &str, args: &[String]| {
                recorded
                    .lock()
                    .unwrap()
                    .push((func.to_string(), args.to_vec()));
                "ok".to_string()
            }));
            hooks.hub = Some(Arc::new(move |_d, sub: &str, section: &str| {
                hubs_rec
                    .lock()
                    .unwrap()
                    .push((sub.to_string(), vec![section.to_string()]));
                "ok".to_string()
            }));
        });

        // Disabled: the daemon opens the Hub directly (no Quickshell IPC
        // round-trip that can fail while the shell is loading).
        assert_eq!(dispatch_verb(&daemon, "power").await, "ok");
        {
            let seen = hubs.lock().unwrap();
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(seen[0].0, "open");
        }

        // Enabled: publishes toggle+idle on power-ui, no QS IPC.
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        register_ui_topics(&daemon);
        let mut reader = serve_on_pair(&daemon, POWER_UI_TOPIC);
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
        assert!(calls.lock().unwrap().is_empty(), "no QS IPC at all");

        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    fn save_shell_ui_env() -> Vec<(&'static str, Option<std::ffi::OsString>)> {
        ["HOME", "XDG_CONFIG_HOME", "REDKU_SHELL_UI_BIN", "PATH"]
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect()
    }

    fn restore_env(saved: Vec<(&'static str, Option<std::ffi::OsString>)>) {
        for (key, old) in saved {
            match old {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }

    fn install_shell_ui_fixture(label: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::fs::Permissions;
        use std::os::unix::fs::PermissionsExt;
        let home = std::env::temp_dir().join(format!("redku-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("cfg")).expect("temp cfg");
        let bin = home.join("redku-shell-ui");
        std::fs::write(&bin, "#!/bin/sh\n").expect("temp bin");
        std::fs::set_permissions(&bin, Permissions::from_mode(0o755)).expect("chmod bin");
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CONFIG_HOME", home.join("cfg"));
        std::env::set_var("REDKU_SHELL_UI_BIN", &bin);
        std::env::set_var("PATH", "");
        (home, bin)
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn first_press_reaches_pre_subscribed_shell_ui_for_every_surface() {
        // Production order: register the UI topics at daemon start, let
        // shell-ui subscribe, then press each global keybind once. Every
        // first press must deliver a toggle; none may wait for a second press.
        let _guard = env_guard();
        let saved = save_shell_ui_env();
        let (home, _bin) = install_shell_ui_fixture("first-press");
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        let mut readers = vec![
            (
                "launcher",
                LAUNCHER_UI_TOPIC,
                serve_on_pair(&daemon, LAUNCHER_UI_TOPIC),
            ),
            (
                "power",
                POWER_UI_TOPIC,
                serve_on_pair(&daemon, POWER_UI_TOPIC),
            ),
            (
                "clipboard",
                CLIPBOARD_UI_TOPIC,
                serve_on_pair(&daemon, CLIPBOARD_UI_TOPIC),
            ),
        ];
        for (_, topic, _) in &readers {
            let topic = daemon.topic(topic).expect("topic registered");
            for _ in 0..200 {
                if topic.subscriber_count() > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(topic.subscriber_count() > 0, "subscriber never registered");
        }
        for (verb, _topic, reader) in readers.iter_mut() {
            assert_eq!(dispatch_verb(&daemon, verb).await, "ok", "{verb}");
            let toggle = next_topic_frame(reader).await;
            assert_eq!(toggle["action"], json!("toggle"), "{verb}: {toggle}");
            let idle = next_topic_frame(reader).await;
            assert_eq!(idle["action"], json!("idle"), "{verb}: {idle}");
            assert_eq!(idle["seq"], toggle["seq"], "{verb}");
        }
        restore_env(saved);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn register_ui_topics_twice_keeps_subscribers_and_pending() {
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        let topic = daemon.topic(LAUNCHER_UI_TOPIC).expect("topic registered");
        let mut reader = serve_on_pair(&daemon, LAUNCHER_UI_TOPIC);
        for _ in 0..200 {
            if topic.subscriber_count() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(topic.subscriber_count() > 0, "subscriber never registered");

        // A second call must not replace the topic: doing so would drop the
        // live subscriber's channel and any held press.
        register_ui_topics(&daemon);
        let again = daemon.topic(LAUNCHER_UI_TOPIC).expect("still registered");
        assert!(
            Arc::ptr_eq(&topic, &again),
            "second call replaced the topic"
        );
        assert_eq!(again.subscriber_count(), 1, "subscriber was dropped");
        topic.publish_toggle_json(
            &json!({"action": "toggle", "seq": 1, "monitor": "DP-1"}),
            &json!({"action": "idle", "seq": 1}),
        );
        let toggle = next_topic_frame(&mut reader).await;
        assert_eq!(toggle["action"], json!("toggle"), "{toggle}");
        let idle = next_topic_frame(&mut reader).await;
        assert_eq!(idle["action"], json!("idle"), "{idle}");

        // Pending delivery also survives a repeat registration.
        let power = daemon.topic(POWER_UI_TOPIC).expect("power topic");
        power.publish_toggle_json(
            &json!({"action": "toggle", "seq": 2, "monitor": "DP-2"}),
            &json!({"action": "idle", "seq": 2}),
        );
        register_ui_topics(&daemon);
        assert!(
            Arc::ptr_eq(&power, &daemon.topic(POWER_UI_TOPIC).unwrap()),
            "second call replaced the power topic"
        );
        let mut reader = serve_on_pair(&daemon, POWER_UI_TOPIC);
        let first = next_topic_frame(&mut reader).await;
        let toggle = if first["action"] == json!("toggle") {
            first
        } else {
            next_topic_frame(&mut reader).await
        };
        assert_eq!(toggle["action"], json!("toggle"), "{toggle}");
        assert_eq!(toggle["monitor"], json!("DP-2"));
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn toggle_without_a_subscriber_waits_for_shell_ui() {
        // A keypress in the instant between daemon start and shell-ui's
        // subscribe must be delivered when shell-ui attaches, not lost to
        // the trailing idle frame.
        let _guard = env_guard();
        let saved = save_shell_ui_env();
        let (home, _bin) = install_shell_ui_fixture("pending-toggle");
        let daemon = Daemon::new_shared();
        register_ui_topics(&daemon);
        assert_eq!(dispatch_verb(&daemon, "launcher").await, "ok");
        let mut reader = serve_on_pair(&daemon, LAUNCHER_UI_TOPIC);
        let first = next_topic_frame(&mut reader).await;
        let toggle = if first["action"] == json!("toggle") {
            first
        } else {
            next_topic_frame(&mut reader).await
        };
        assert_eq!(toggle["action"], json!("toggle"), "held toggle: {toggle}");
        restore_env(saved);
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
