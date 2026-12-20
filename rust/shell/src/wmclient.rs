//! The compositor state cache and the `wm`/`wm.focus` topics (Go
//! `wmclient.go`). The daemon reaches the compositor only through the wm
//! client and the state its watcher keeps warm; `active_monitor` resolves
//! on the keybind hot path as a mutex read with no fork.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use crate::daemon::Daemon;

#[derive(Default)]
struct WmInner {
    active_mon: String,
    outputs: Vec<redku_wm_protocol::Output>,
    workspaces: Vec<redku_wm_protocol::Workspace>,
    windows: Vec<redku_wm_protocol::Window>,
    kbd_layout: String,
    kbd_list: Vec<String>,
    overview: bool,
    ready: bool,
    versions: HashMap<String, u64>,
}

/// The warm compositor cache `watchWindowManager` folds frames into.
#[derive(Default)]
pub struct WmCache {
    inner: Mutex<WmInner>,
}

impl WmCache {
    /// Clone of the cached window list (empty on a poisoned lock).
    pub fn windows_snapshot(&self) -> Vec<redku_wm_protocol::Window> {
        self.inner
            .lock()
            .map(|inner| inner.windows.clone())
            .unwrap_or_default()
    }

    pub fn active_monitor(&self) -> String {
        self.inner
            .lock()
            .map(|inner| inner.active_mon.clone())
            .unwrap_or_default()
    }
}

/// Registers the wm topics and the `wm.act` call, publishes the initial
/// empty snapshot, and starts the supervised watch stream.
pub fn start_wm(daemon: &Daemon) {
    daemon.register_topic("wm");
    daemon.register_topic("wm.focus");
    publish_wm(daemon);
    publish_wm_focus(daemon);
    let wmc = Arc::clone(&daemon.wmc);
    daemon.register_call("wm.act", move |raw: Value| {
        let action = raw.get("action").and_then(|v| v.as_str()).unwrap_or("");
        let args: Vec<String> = raw
            .get("args")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let arg_refs: Vec<&str> = args.iter().map(|arg| arg.as_str()).collect();
        wmc.act_output(action, &arg_refs)
            .map(Value::String)
            .map_err(|err| err.to_string())
    });
    if let Some(arc) = daemon.arc() {
        std::thread::spawn(move || watch_window_manager_blocking(arc));
    }
}

/// Folds one watch frame into the cache. Focus has its own compact topic:
/// cursor crossing is a hot path, and the full snapshot lists are parsed
/// again only when a non-focus section changes.
pub fn on_wm_frame(daemon: &Daemon, frame: &redku_wm_protocol::Frame) {
    let kind = frame.kind.clone();
    let (changed, outputs_changed, keyboard_changed) = {
        let mut inner = match daemon.wm_cache.inner.lock() {
            Ok(inner) => inner,
            Err(_) => return,
        };
        let changed = match kind.as_str() {
            redku_wm_protocol::FRAME_FOCUS => {
                let changed = inner.active_mon != frame.focused_output;
                inner.active_mon = frame.focused_output.clone();
                changed
            }
            redku_wm_protocol::FRAME_OUTPUTS => {
                inner.outputs = frame.outputs.clone();
                true
            }
            redku_wm_protocol::FRAME_WORKSPACES => {
                inner.workspaces = frame.workspaces.clone();
                true
            }
            redku_wm_protocol::FRAME_WINDOWS => {
                inner.windows = frame.windows.clone();
                true
            }
            redku_wm_protocol::FRAME_KEYBOARD => {
                inner.kbd_layout = frame.keyboard_layout.clone();
                inner.kbd_list = frame.keyboard_layouts.clone();
                true
            }
            redku_wm_protocol::FRAME_OVERVIEW => {
                inner.overview = frame.overview_open;
                true
            }
            redku_wm_protocol::FRAME_READY => {
                // A reconnect refreshes provider-static capabilities even
                // though ready was already true.
                inner.ready = true;
                true
            }
            _ => return,
        };
        if !changed {
            return;
        }
        *inner.versions.entry(kind.clone()).or_insert(0) += 1;
        (
            changed,
            kind == redku_wm_protocol::FRAME_OUTPUTS,
            kind == redku_wm_protocol::FRAME_KEYBOARD,
        )
    };

    // A hotplug moves the output set; subscribers self-heal from it.
    if outputs_changed {
        let snapshot: Vec<redku_wm_protocol::Output> = daemon
            .wm_cache
            .inner
            .lock()
            .map(|inner| inner.outputs.clone())
            .unwrap_or_default();
        let hook = daemon
            .hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.on_wm_outputs.clone());
        if let Some(hook) = hook {
            hook(daemon, &snapshot);
        }
    }
    if keyboard_changed {
        let (layout, list) = daemon
            .wm_cache
            .inner
            .lock()
            .map(|inner| (inner.kbd_layout.clone(), inner.kbd_list.clone()))
            .unwrap_or_default();
        let hook = daemon
            .hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.on_wm_keyboard.clone());
        if let Some(hook) = hook {
            hook(daemon, &layout, &list);
        }
    }
    if kind == redku_wm_protocol::FRAME_FOCUS {
        publish_wm_focus(daemon);
    } else {
        publish_wm(daemon);
    }
    let _ = changed;
}

pub fn publish_wm_focus(daemon: &Daemon) {
    let Some(topic) = daemon.topic("wm.focus") else {
        return;
    };
    let (focused, version) = match daemon.wm_cache.inner.lock() {
        Ok(inner) => (
            inner.active_mon.clone(),
            inner
                .versions
                .get(redku_wm_protocol::FRAME_FOCUS)
                .copied()
                .unwrap_or(0),
        ),
        Err(_) => return,
    };
    topic.publish_json(&json!({
        "focusedOutput": focused,
        "version": version,
    }));
}

/// The coalesced full-snapshot frame: caps and state in one, every
/// capability present with an explicit boolean, lists never null, and a
/// version per section so a consumer rebinds only what moved.
pub fn build_wm_frame(daemon: &Daemon) -> Value {
    let caps = daemon.wmc.caps().unwrap_or_default();
    let mut caps_map = serde_json::Map::new();
    for cap in redku_wm_protocol::ALL_CAPABILITIES {
        caps_map.insert(cap.to_string(), Value::Bool(caps.has(cap)));
    }
    let (ready, focused, overview, layout, list, outputs, workspaces, windows, versions) =
        match daemon.wm_cache.inner.lock() {
            Ok(inner) => (
                inner.ready,
                inner.active_mon.clone(),
                inner.overview,
                inner.kbd_layout.clone(),
                inner.kbd_list.clone(),
                inner.outputs.clone(),
                inner.workspaces.clone(),
                inner.windows.clone(),
                inner.versions.clone(),
            ),
            Err(_) => (
                false,
                String::new(),
                false,
                String::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                HashMap::new(),
            ),
        };
    let mut versions_map = serde_json::Map::new();
    for (kind, count) in &versions {
        versions_map.insert(kind.clone(), json!(*count));
    }
    json!({
        "provider": caps.name,
        "workspaceModel": caps.workspace_model,
        "ready": ready,
        "caps": Value::Object(caps_map),
        "focusedOutput": focused,
        "outputs": outputs,
        "workspaces": workspaces,
        "windows": windows,
        "configFiles": caps.config_files,
        "overviewOpen": overview,
        "keyboardLayout": layout,
        "keyboardLayouts": list,
        "versions": Value::Object(versions_map),
    })
}

pub fn publish_wm(daemon: &Daemon) {
    let Some(topic) = daemon.topic("wm") else {
        return;
    };
    topic.publish_json(&build_wm_frame(daemon));
}

/// Supervises the provider's watch stream for the daemon's life,
/// reconnecting with backoff; the backoff resets once a stream delivers a
/// frame. Blocking (the provider stream is a blocking pipe), so it runs
/// on its own thread; the provider dies with the watcher on drop.
fn watch_window_manager_blocking(daemon: Arc<Daemon>) {
    let mut backoff = Duration::from_millis(150);
    let max_backoff = Duration::from_secs(5);
    loop {
        if daemon.is_quit() {
            return;
        }
        let mut got_frame = false;
        if let Ok(mut watcher) = daemon.wmc.watch(&[]) {
            while let Some(frame) = watcher.next_frame() {
                got_frame = true;
                on_wm_frame(&daemon, &frame);
                if daemon.is_quit() {
                    break;
                }
            }
        }
        if daemon.is_quit() {
            return;
        }
        if got_frame {
            backoff = Duration::from_millis(150);
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(max_backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc as StdArc;
    use tokio::io::{AsyncBufReadExt, BufReader};

    /// Serves one subscription on a socketpair and returns the client end.
    fn serve_on_pair(
        daemon: &Daemon,
        topic_name: &str,
    ) -> BufReader<tokio::net::unix::OwnedReadHalf> {
        let topic = daemon.topic(topic_name).expect("topic registered");
        let (client, server) = tokio::net::UnixStream::pair().expect("socketpair");
        let (read_half, write_half) = server.into_split();
        let (client_read, client_write) = client.into_split();
        // Dropping the write half reads as EOF to the serving loop.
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

    async fn next_frame(reader: &mut BufReader<tokio::net::unix::OwnedReadHalf>) -> Value {
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            reader.read_line(&mut line),
        )
        .await
        .expect("frame timed out")
        .expect("read frame");
        serde_json::from_str(line.trim()).expect("frame is json")
    }

    fn named_daemon() -> Daemon {
        let mut daemon = Daemon::new();
        daemon.wmc = StdArc::new(redku_wm::Client::open_named("does-not-exist"));
        daemon
    }

    #[test]
    fn focus_frame_updates_cache() {
        // Mirrors wmclient_test.go.
        let daemon = Daemon::new();
        let frame = redku_wm_protocol::Frame {
            kind: redku_wm_protocol::FRAME_FOCUS.to_string(),
            focused_output: "DP-1".to_string(),
            ..Default::default()
        };
        on_wm_frame(&daemon, &frame);
        assert_eq!(daemon.active_monitor(), "DP-1");
        let empty = redku_wm_protocol::Frame {
            kind: redku_wm_protocol::FRAME_FOCUS.to_string(),
            ..Default::default()
        };
        on_wm_frame(&daemon, &empty);
        assert_eq!(daemon.active_monitor(), "");
    }

    #[test]
    fn active_monitor_cold_cache_empty() {
        assert_eq!(Daemon::new().active_monitor(), "");
    }

    #[test]
    fn overview_frame_updates_cache() {
        let daemon = Daemon::new();
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_OVERVIEW.to_string(),
                overview_open: true,
                ..Default::default()
            },
        );
        daemon.register_topic("wm");
        assert_eq!(build_wm_frame(&daemon)["overviewOpen"], json!(true));
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_OVERVIEW.to_string(),
                ..Default::default()
            },
        );
        assert_eq!(build_wm_frame(&daemon)["overviewOpen"], json!(false));
    }

    #[tokio::test]
    async fn publish_carries_keyboard_and_versions() {
        let daemon = named_daemon();
        daemon.register_topic("wm");
        daemon.register_topic("wm.focus");
        let mut reader = serve_on_pair(&daemon, "wm");
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_KEYBOARD.to_string(),
                keyboard_layout: "English (US)".to_string(),
                keyboard_layouts: vec!["us".into(), "dvorak".into()],
                ..Default::default()
            },
        );
        let frame = next_frame(&mut reader).await;
        assert_eq!(frame["keyboardLayout"], json!("English (US)"));
        assert_eq!(frame["keyboardLayouts"].as_array().unwrap().len(), 2);
        assert_eq!(frame["versions"]["keyboard"], json!(1));
    }

    #[tokio::test]
    async fn publish_carries_every_capability() {
        let daemon = named_daemon();
        daemon.register_topic("wm");
        let mut reader = serve_on_pair(&daemon, "wm");
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_READY.to_string(),
                ..Default::default()
            },
        );
        let frame = next_frame(&mut reader).await;
        let caps = frame["caps"].as_object().expect("caps object");
        for cap in redku_wm_protocol::ALL_CAPABILITIES {
            assert!(caps.contains_key(*cap), "caps frame omits {cap}");
        }
        assert_eq!(
            caps[redku_wm_protocol::CAP_PERSISTENT_SCREEN_CAPTURE],
            json!(false)
        );
        for key in [
            "outputs",
            "workspaces",
            "windows",
            "configFiles",
            "keyboardLayouts",
        ] {
            assert!(frame[key].is_array(), "{key}");
        }
    }

    #[tokio::test]
    async fn focus_uses_compact_topic() {
        let daemon = named_daemon();
        daemon.register_topic("wm");
        daemon.register_topic("wm.focus");
        let mut full = serve_on_pair(&daemon, "wm");
        let mut focus = serve_on_pair(&daemon, "wm.focus");
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_FOCUS.to_string(),
                focused_output: "DP-1".to_string(),
                ..Default::default()
            },
        );
        let frame = next_frame(&mut focus).await;
        assert_eq!(frame["focusedOutput"], json!("DP-1"));
        assert_eq!(frame["version"], json!(1));
        assert!(serde_json::to_string(&frame).unwrap().len() < 128);
        // The full wm topic is not woken by a focus-only change.
        let mut line = String::new();
        let got = tokio::time::timeout(
            std::time::Duration::from_millis(150),
            full.read_line(&mut line),
        )
        .await;
        assert!(got.is_err(), "focus change woke full wm topic: {line}");
        // A duplicate focus frame publishes nothing.
        on_wm_frame(
            &daemon,
            &redku_wm_protocol::Frame {
                kind: redku_wm_protocol::FRAME_FOCUS.to_string(),
                focused_output: "DP-1".to_string(),
                ..Default::default()
            },
        );
        let mut line = String::new();
        let got = tokio::time::timeout(
            std::time::Duration::from_millis(150),
            focus.read_line(&mut line),
        )
        .await;
        assert!(got.is_err(), "duplicate focus published: {line}");
    }
}
