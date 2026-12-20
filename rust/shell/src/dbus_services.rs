//! Exported D-Bus services (StatusNotifierWatcher, SystemPrompter,
//! PolicyKit agent) and the gcr secret exchange. Each service lives in
//! its own submodule file, declared here with `#[path]` so this chunk
//! owns exactly these files.

#[path = "notifications.rs"]
pub mod notifications;
#[path = "polkit.rs"]
pub mod polkit;
#[path = "prompter.rs"]
pub mod prompter;
#[path = "secretexchange.rs"]
pub mod secretexchange;
#[path = "tray.rs"]
pub mod tray;
#[path = "tray_icon_cache.rs"]
pub mod tray_icon_cache;

use std::sync::{Arc, OnceLock};

use crate::daemon::Daemon;

static PROMPTER: OnceLock<Arc<prompter::PrompterInner>> = OnceLock::new();
static TRAY: OnceLock<Arc<tray::TrayShared>> = OnceLock::new();
static NOTIFICATIONS: OnceLock<Arc<notifications::NotifShared>> = OnceLock::new();

/// The live keyring prompter, once started. None until `register_services`
/// brings it up (or when the session bus/name was unavailable).
// Seam for chunks that need the live prompter; no caller yet.
#[allow(dead_code)]
pub fn prompter_handle() -> Option<Arc<prompter::PrompterInner>> {
    PROMPTER.get().cloned()
}

/// The live tray state, once started.
// Seam for chunks that need the live tray state; no caller yet.
#[allow(dead_code)]
pub fn tray_handle() -> Option<Arc<tray::TrayShared>> {
    TRAY.get().cloned()
}

/// The live notification server state, once started (only when
/// `REDKU_NOTIFICATIONS_DAEMON=1`; see notifications.rs).
#[allow(dead_code)]
pub fn notifications_handle() -> Option<Arc<notifications::NotifShared>> {
    NOTIFICATIONS.get().cloned()
}

/// Wires the focused-output provider (the wm watcher's warm cache) into
/// the keyring island payloads. The lifecycle chunk calls this once its
/// cache exists; until then the payload's `mon` reads "" as in Go when cold.
// Seam for the lifecycle chunk's warm-cache wiring; no caller yet.
#[allow(dead_code)]
pub fn set_prompter_mon(mon: Arc<dyn Fn() -> String + Send + Sync>) {
    if let Some(prompter) = PROMPTER.get() {
        prompter.set_mon(mon);
    }
}

/// Wires a pid -> window-id resolver into tray.activate. The default
/// resolver reads a one-shot wm state snapshot per click; the lifecycle
/// chunk may replace it with its warm window cache.
// Seam for the lifecycle chunk's warm-cache wiring; no caller yet.
#[allow(dead_code)]
pub fn set_tray_window_resolver(resolver: Arc<dyn Fn(i64) -> Option<String> + Send + Sync>) {
    if let Some(tray) = TRAY.get() {
        tray.set_window_resolver(resolver);
    }
}

/// Connects the session bus (tray watcher + keyring prompter) and the
/// system bus (PolicyKit agent, when enabled), exports the services,
/// registers the tray/polkit topics and control calls, and publishes the
/// initial frames. As in Go, a missing bus or a name held elsewhere logs
/// and disables that service instead of failing the daemon.
pub async fn register_services(daemon: &Daemon) -> Result<(), String> {
    if let Some(tray) = tray::start_tray(daemon).await {
        let _ = TRAY.set(tray);
    }
    if let Some(prompter) = prompter::start_prompter().await {
        let _ = PROMPTER.set(prompter);
    }
    if let Some(notifications) = notifications::start_notifications(daemon).await {
        let _ = NOTIFICATIONS.set(notifications);
    }
    polkit::start_polkit(daemon);
    Ok(())
}

/// The daemon socket `keyring-respond <id> <action> <choice>` verb. The
/// typed secret rides the following socket line (see daemon framing) and
/// never crosses a command line. Returns the Go reply line: "ok", or an
/// "err ..." diagnostic.
pub fn keyring_respond(_daemon: &Daemon, cmd: &str, secret: &str) -> String {
    let Some(prompter) = PROMPTER.get() else {
        return "err keyring prompter not running".to_string();
    };
    let (id, action, choice) = match prompter::parse_keyring_respond(cmd) {
        Ok(parsed) => parsed,
        Err(err) => return format!("err {err}"),
    };
    prompter.respond(id, &action, choice, secret)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors the Go framing test's daemon half: with no prompter running,
    // a well-formed two-line keyring answer gets the prompter's own error
    // (the socket framing itself lives in daemon.rs).
    #[test]
    fn keyring_respond_without_prompter() {
        let daemon = Daemon::new();
        assert_eq!(
            keyring_respond(
                &daemon,
                "keyring-respond 7 continue 1",
                "hunter2 with spaces"
            ),
            "err keyring prompter not running"
        );
    }
}
