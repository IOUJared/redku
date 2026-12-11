//! Session power actions the confirmation dialog triggers (Go
//! `session.go`): reboot and shutdown through login1, logout through the
//! wm seam. No suspend action exists here by design; suspend is the
//! coordinated sleep transaction in sleepwake.

use serde_json::Value;

use crate::daemon::Daemon;

pub const LOGIN1_BUS: &str = "org.freedesktop.login1";
pub const LOGIN1_PATH: &str = "/org/freedesktop/login1";
pub const LOGIN1_INTERFACE: &str = "org.freedesktop.login1.Manager";

/// The login1 method behind a session action name.
pub fn session_action_method(action: &str) -> Option<&'static str> {
    match action {
        "reboot" => Some("Reboot"),
        "shutdown" => Some("PowerOff"),
        _ => None,
    }
}

/// One login1 power call over a fresh system-bus connection.
pub fn call_login1_power(method: &str) -> Result<(), String> {
    use zbus::blocking::{Connection, Proxy};
    let conn = Connection::system().map_err(|err| format!("connect to the system bus: {err}"))?;
    let proxy = Proxy::new(&conn, LOGIN1_BUS, LOGIN1_PATH, LOGIN1_INTERFACE)
        .map_err(|err| err.to_string())?;
    proxy
        .call_method(method, &true)
        .map_err(|err| err.to_string())?;
    Ok(())
}

/// Sends the login1 request in the background so a slow system bus never
/// blocks the caller.
pub fn run_session_action(action: &str) {
    run_session_action_with(action, std::sync::Arc::new(call_login1_power));
}

type SessionCallFn = dyn Fn(&str) -> Result<(), String> + Send + Sync;

pub fn run_session_action_with(action: &str, call: std::sync::Arc<SessionCallFn>) {
    let method = match session_action_method(action) {
        Some(method) => method,
        None => {
            eprintln!("redku-shell: unknown session action {action:?}");
            return;
        }
    };
    let action_owned = action.to_string();
    std::thread::spawn(move || {
        if let Err(err) = call(method) {
            eprintln!("redku-shell: session {action_owned}: {err}");
        }
    });
}

/// Registers the session power-action calls. Registration only: nothing
/// is spawned here.
pub fn start_session(daemon: &Daemon) {
    let wmc = std::sync::Arc::clone(&daemon.wmc);
    daemon.register_call("session.logout", move |_args: Value| {
        if let Err(err) = wmc.act(redku_wm_protocol::ACTION_SESSION_EXIT, &[]) {
            eprintln!("redku-shell: session logout: {err}");
        }
        Ok(serde_json::json!({"ok": true}))
    });
    for action in ["reboot", "shutdown"] {
        let action = action.to_string();
        daemon.register_call(&format!("session.{action}"), move |_args: Value| {
            run_session_action(&action);
            Ok(serde_json::json!({"ok": true}))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn session_action_method_mapping() {
        // Mirrors session_test.go's TestSessionActionMethod.
        assert_eq!(session_action_method("reboot"), Some("Reboot"));
        assert_eq!(session_action_method("shutdown"), Some("PowerOff"));
        for absent in ["logout", "suspend", "hibernate", "", "poweroff"] {
            assert_eq!(session_action_method(absent), None, "{absent}");
        }
    }

    #[test]
    fn run_session_action_calls_login1() {
        let (tx, rx) = mpsc::channel();
        run_session_action_with(
            "reboot",
            std::sync::Arc::new(move |method: &str| {
                let _ = tx.send(method.to_string());
                Err("test rejection".to_string())
            }),
        );
        let method = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("session action did not call login1");
        assert_eq!(method, "Reboot");
    }

    #[test]
    fn start_session_registers_calls() {
        let daemon = Daemon::new();
        start_session(&daemon);
        for action in ["logout", "reboot", "shutdown"] {
            assert!(
                daemon.calls.get(&format!("session.{action}")).is_some(),
                "session.{action} call not registered"
            );
        }
        assert!(daemon.calls.get("session.suspend").is_none());
    }
}
