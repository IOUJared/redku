//! The watch stream and its state readers: monitors, workspaces,
//! windows, keyboard layout, decoded from Hyprland's request socket.
//! Mirrors `ryoku/wm/hyprland/watch.go`.
//!
//! Two properties survive any rewrite: a focus change emits straight
//! from the event line without a compositor query, and other changes
//! debounce into a refresh of only the affected sections.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use redku_wm_protocol as proto;
use serde::Deserialize;

use crate::config_store;
use crate::session::{self, Compositor};
use crate::watch_state::{WatchState, REFRESH_ALL, REFRESH_WINDOWS};

/// Half a 60 Hz frame: folds a burst, never a visible stale beat.
const RESYNC_DEBOUNCE: Duration = Duration::from_millis(8);
/// Hyprland publishes no move/resize event; sample only while a visible
/// floating window exists. Unchanged frames are suppressed downstream.
const GEOMETRY_POLL: Duration = Duration::from_millis(250);
const RECONNECT_BACKOFF: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct WsRef {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct HyprMonitor {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
    #[serde(default)]
    pub scale: f64,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, rename = "physicalWidth")]
    pub physical_width: i64,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub x: i64,
    #[serde(default)]
    pub y: i64,
    #[serde(default, rename = "refreshRate")]
    pub refresh_rate: f64,
    #[serde(default)]
    pub transform: i64,
    #[serde(default)]
    pub vrr: bool,
    #[serde(default, rename = "availableModes")]
    pub available_modes: Vec<String>,
    #[serde(default, rename = "mirrorOf")]
    pub mirror_of: String,
    #[serde(default, rename = "colorManagementPreset")]
    pub color_management_preset: String,
    #[serde(default, rename = "sdrBrightness")]
    pub sdr_brightness: f64,
    #[serde(default, rename = "activeWorkspace")]
    pub active_workspace: WsRef,
    #[serde(default, rename = "specialWorkspace")]
    pub special_workspace: WsRef,
}

/// An output is off when it has no mode, or when Hyprland flags it and it
/// holds no workspace and mirrors nothing. Hyprland's own flag alone is
/// not enough (hyprland-git reported it for a live output).
pub fn monitor_disabled(m: &HyprMonitor) -> bool {
    if m.width <= 0 || m.height <= 0 {
        return true;
    }
    let mirroring = !m.mirror_of.is_empty() && m.mirror_of != "none";
    m.disabled && m.active_workspace.id == 0 && m.active_workspace.name.is_empty() && !mirroring
}

/// Read once per resync and threaded through, so workspaces and windows
/// do not each re-query the monitor list to resolve a name.
pub fn read_monitors(c: &dyn Compositor) -> Result<Vec<HyprMonitor>, String> {
    let out = c.query(&["monitors".to_string(), "all".to_string()])?;
    serde_json::from_slice(&out).map_err(|err| err.to_string())
}

/// The applied-outputs VRR record wins over the live value: the editor's
/// applied file is the durable intent.
fn configured_hypr_vrr() -> HashMap<String, bool> {
    configured_hypr_vrr_at(&configured_vrr_path())
}

fn configured_vrr_path() -> PathBuf {
    match std::env::var("REDKU_MONITORS_APPLIED") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        _ => config_store::config_home()
            .join("redku")
            .join("monitors-applied.json"),
    }
}

fn configured_hypr_vrr_at(path: &Path) -> HashMap<String, bool> {
    let Ok(body) = std::fs::read(path) else {
        return HashMap::new();
    };
    #[derive(Deserialize)]
    struct Saved {
        #[serde(default)]
        monitors: Vec<SavedMonitor>,
    }
    #[derive(Deserialize)]
    struct SavedMonitor {
        #[serde(default, rename = "output")]
        output: String,
        #[serde(default)]
        vrr: i64,
    }
    let Ok(saved) = serde_json::from_slice::<Saved>(&body) else {
        return HashMap::new();
    };
    saved
        .monitors
        .into_iter()
        .filter(|monitor| !monitor.output.is_empty())
        .map(|monitor| (monitor.output, monitor.vrr != 0))
        .collect()
}

/// Position always rides the frame; `full` adds rotation, VRR and modes
/// for the display editor.
pub fn monitor_outputs(mons: &[HyprMonitor], full: bool) -> Vec<proto::Output> {
    let configured_vrr = if full {
        configured_hypr_vrr()
    } else {
        HashMap::new()
    };
    mons.iter()
        .map(|m| {
            let mut output = proto::Output {
                name: m.name.clone(),
                width: m.width,
                height: m.height,
                scale: m.scale,
                focused: m.focused,
                active_workspace: workspace_key(m.active_workspace.id, &m.active_workspace.name),
                make: m.make.clone(),
                model: m.model.clone(),
                physical_width: m.physical_width,
                disabled: monitor_disabled(m),
                x: m.x,
                y: m.y,
                ..proto::Output::default()
            };
            if full {
                output.transform = m.transform;
                output.vrr = configured_vrr.get(&m.name).copied().unwrap_or(m.vrr);
                let modes: Vec<String> = m
                    .available_modes
                    .iter()
                    .map(|mode| hypr_mode_string(mode))
                    .collect();
                output.mode = current_hypr_mode(m, &modes);
                output.modes = modes;
                output.mirror = mirror_name(&m.mirror_of);
                output.color_mode = hypr_color_mode(&m.color_management_preset);
                output.sdr_brightness = m.sdr_brightness;
            }
            output
        })
        .collect()
}

/// Strips Hyprland's trailing "Hz" so a mode reads as "WxH@rate".
fn hypr_mode_string(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed[trimmed.len() - 2..].eq_ignore_ascii_case("Hz") {
        return trimmed[..trimmed.len() - 2].trim().to_string();
    }
    trimmed.to_string()
}

fn current_hypr_mode(m: &HyprMonitor, modes: &[String]) -> String {
    let prefix = format!("{}x{}@", m.width, m.height);
    let want = (m.refresh_rate + 0.5) as i64;
    for mode in modes {
        if let Some(rate) = mode.strip_prefix(&prefix) {
            if let Ok(freq) = rate.parse::<f64>() {
                if (freq + 0.5) as i64 == want {
                    return mode.clone();
                }
            }
        }
    }
    format!("{}x{}@{want}", m.width, m.height)
}

fn mirror_name(s: &str) -> String {
    if s.is_empty() || s == "none" {
        String::new()
    } else {
        s.to_string()
    }
}

fn hypr_color_mode(preset: &str) -> String {
    match preset {
        "hdr" | "hdredid" => "hdr".to_string(),
        "" | "srgb" | "auto" => "srgb".to_string(),
        _ => "wide".to_string(),
    }
}

pub fn focused_name(mons: &[HyprMonitor]) -> String {
    mons.iter()
        .find(|m| m.focused)
        .map(|m| m.name.clone())
        .unwrap_or_default()
}

#[derive(Debug, Deserialize, Default)]
struct RawWorkspace {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    monitor: String,
    #[serde(default)]
    windows: i64,
    #[serde(default, rename = "hasfullscreen")]
    has_fullscreen: bool,
    #[serde(default, rename = "tiledLayout")]
    tiled_layout: String,
}

pub fn read_workspaces(c: &dyn Compositor, mons: &[HyprMonitor]) -> Option<Vec<proto::Workspace>> {
    let out = c.query(&["workspaces".to_string()]).ok()?;
    let raw: Vec<RawWorkspace> = serde_json::from_slice(&out).ok()?;
    let active: std::collections::HashSet<String> = mons
        .iter()
        .map(|m| workspace_key(m.active_workspace.id, &m.active_workspace.name))
        .filter(|key| !key.is_empty())
        .collect();
    Some(
        raw.into_iter()
            .map(|w| {
                let key = workspace_key(w.id, &w.name);
                let index = if w.id > 0 {
                    w.id
                } else {
                    w.name.parse::<i64>().ok().filter(|n| *n > 0).unwrap_or(0)
                };
                proto::Workspace {
                    active: active.contains(&key),
                    // A negative id is how Hyprland marks a scratchpad.
                    special: w.id < 0 || w.name.starts_with("special:"),
                    id: key,
                    name: w.name,
                    output: w.monitor,
                    index,
                    windows: w.windows,
                    fullscreen: w.has_fullscreen,
                    layout: w.tiled_layout,
                }
            })
            .collect(),
    )
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
struct HyprClient {
    #[serde(default)]
    address: String,
    #[serde(default)]
    class: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    pid: i64,
    #[serde(default)]
    monitor: i64,
    #[serde(default)]
    floating: bool,
    #[serde(default)]
    at: Vec<i64>,
    #[serde(default)]
    size: Vec<i64>,
    #[serde(default)]
    workspace: WsRef,
    #[serde(default, rename = "focusHistoryID")]
    focus_history_id: i64,
}

pub fn read_windows(c: &dyn Compositor, mons: &[HyprMonitor]) -> Option<Vec<proto::Window>> {
    let out = c.query(&["clients".to_string()]).ok()?;
    decode_windows(&out, mons)
}

fn decode_windows(raw: &[u8], mons: &[HyprMonitor]) -> Option<Vec<proto::Window>> {
    let clients: Vec<HyprClient> = serde_json::from_slice(raw).ok()?;
    let names: HashMap<i64, String> = mons.iter().map(|m| (m.id, m.name.clone())).collect();
    Some(
        clients
            .into_iter()
            .map(|client| {
                let mut window = proto::Window {
                    id: client.address,
                    app_id: client.class,
                    title: client.title,
                    pid: client.pid,
                    workspace: workspace_key(client.workspace.id, &client.workspace.name),
                    output: names.get(&client.monitor).cloned().unwrap_or_default(),
                    focus_order: client.focus_history_id,
                    floating: client.floating,
                    ..proto::Window::default()
                };
                if client.at.len() == 2 {
                    window.x = client.at[0];
                    window.y = client.at[1];
                }
                if client.size.len() == 2 {
                    window.width = client.size[0];
                    window.height = client.size[1];
                }
                window
            })
            .collect(),
    )
}

/// The main keyboard's active layout and loaded set. Hyprland's
/// transient "ERROR" sentinel is skipped like an empty keymap, so the
/// caller keeps the last-good layout.
pub fn read_keyboard(c: &dyn Compositor) -> (String, Vec<String>) {
    let Ok(out) = c.query(&["devices".to_string()]) else {
        return (String::new(), Vec::new());
    };
    #[derive(Deserialize, Default)]
    struct Devices {
        #[serde(default)]
        keyboards: Vec<Keyboard>,
    }
    #[derive(Deserialize, Default)]
    struct Keyboard {
        #[serde(default, rename = "active_keymap")]
        active_keymap: String,
        #[serde(default)]
        layout: String,
        #[serde(default)]
        main: bool,
    }
    let Ok(devices) = serde_json::from_slice::<Devices>(&out) else {
        return (String::new(), Vec::new());
    };
    for keyboard in &devices.keyboards {
        if !keyboard.main || !usable_keymap(&keyboard.active_keymap) {
            continue;
        }
        let all: Vec<String> = keyboard
            .layout
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        return (keyboard.active_keymap.clone(), all);
    }
    (String::new(), Vec::new())
}

fn usable_keymap(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("error")
}

/// One snapshot for callers that ask once and exit.
pub fn run_state(c: &dyn Compositor, out: &mut dyn Write) -> Result<(), String> {
    if !c.alive() {
        return Err("state: no live Hyprland session".to_string());
    }
    let mons = read_monitors(c)?;
    let (active, all) = read_keyboard(c);
    let snapshot = proto::Snapshot {
        focused_output: focused_name(&mons),
        outputs: monitor_outputs(&mons, true),
        workspaces: read_workspaces(c, &mons).unwrap_or_default(),
        windows: read_windows(c, &mons).unwrap_or_default(),
        keyboard_layout: active,
        keyboard_layouts: all,
    };
    let text = serde_json::to_string_pretty(&snapshot).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

/// The name is what a dispatcher accepts; the id is the unnamed fallback.
pub fn workspace_key(id: i64, name: &str) -> String {
    if !name.is_empty() {
        name.to_string()
    } else if id == 0 {
        String::new()
    } else {
        id.to_string()
    }
}

/// Queried, not guessed: Hyprland refocuses a survivor on unplug.
fn focused_fallback(c: &dyn Compositor, gone: &str) -> String {
    match read_monitors(c) {
        Ok(mons) => {
            let focused = focused_name(&mons);
            if focused != gone {
                focused
            } else {
                String::new()
            }
        }
        Err(_) => String::new(),
    }
}

fn parse_focused_mon(line: &str) -> Option<String> {
    let (event, data) = line.split_once(">>")?;
    if event != "focusedmon" && event != "focusedmonv2" {
        return None;
    }
    let mon = data.split(',').next().unwrap_or_default();
    if mon.is_empty() {
        None
    } else {
        Some(mon.to_string())
    }
}

fn parse_monitor_removed(line: &str) -> Option<String> {
    let (event, data) = line.split_once(">>")?;
    if event != "monitorremoved" {
        return None;
    }
    let name = data.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn refresh_geometry_on_event(line: &str) -> bool {
    let Some((name, _)) = line.split_once(">>") else {
        return false;
    };
    matches!(
        name,
        "activewindow"
            | "activewindowv2"
            | "togglegroup"
            | "moveintogroup"
            | "moveoutofgroup"
            | "pin"
    )
}

fn visible_floating_window(state: &WatchState) -> bool {
    for window in &state.windows {
        if !window.floating {
            continue;
        }
        for monitor in &state.monitors {
            if monitor_disabled(monitor) {
                continue;
            }
            let active_key =
                workspace_key(monitor.active_workspace.id, &monitor.active_workspace.name);
            if window.workspace == active_key && !active_key.is_empty() {
                return true;
            }
            if (monitor.special_workspace.id != 0 || !monitor.special_workspace.name.is_empty())
                && window.workspace
                    == workspace_key(
                        monitor.special_workspace.id,
                        &monitor.special_workspace.name,
                    )
            {
                return true;
            }
        }
    }
    false
}

/// Streams every frame kind, or only the ones named in args.
pub fn run_watch(c: &dyn Compositor, args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let wanted: Vec<String> = args.to_vec();
    let wants = move |kind: &str| wanted.is_empty() || wanted.iter().any(|k| k == kind);
    let mut emit = |frame: proto::Frame| {
        let line = serde_json::to_string(&frame).unwrap_or_default();
        if writeln!(out, "{line}").is_err() || out.flush().is_err() {
            std::process::exit(0);
        }
    };
    loop {
        session::ensure_live_signature();
        let path = session::event_socket_path();
        if path.as_os_str().is_empty() {
            std::thread::sleep(RECONNECT_BACKOFF);
            continue;
        }
        match UnixStream::connect(&path) {
            Ok(conn) => {
                consume(c, conn, &mut emit, &wants, GEOMETRY_POLL);
            }
            Err(_) => std::thread::sleep(RECONNECT_BACKOFF),
        }
    }
}

fn consume(
    c: &dyn Compositor,
    conn: UnixStream,
    emit: &mut dyn FnMut(proto::Frame),
    wants: &dyn Fn(&str) -> bool,
    geometry_poll: Duration,
) {
    let mut state = WatchState::new(emit, wants);
    state.refresh(c, REFRESH_ALL);
    // The ready frame rides direct emit, not publish dedup: a narrowed
    // consumer still learns the first sync landed.
    state.emit_direct(proto::Frame {
        kind: proto::FRAME_READY.to_string(),
        ..proto::Frame::default()
    });

    let read_conn = match conn.try_clone() {
        Ok(clone) => clone,
        Err(_) => return,
    };
    let (sender, receiver) = sync_channel::<String>(256);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(read_conn).lines() {
            match line {
                Ok(text) => {
                    if sender.send(text).is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });

    let mut pending_deadline: Option<Instant> = None;
    let mut dirty: u8 = 0;
    let mut geometry_dirty = false;
    let mut geometry_next = geometry_deadline(&state, wants, geometry_poll);

    loop {
        // Blocking recv is safe: both deadlines are armed only from
        // inside this loop (on a received line or after a timeout), so
        // no other thread can arm one while this thread blocks.
        let deadline = pending_deadline.into_iter().chain(geometry_next).min();
        let received = match deadline {
            Some(deadline) => {
                match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(line) => Ok(line),
                    Err(RecvTimeoutError::Timeout) => Err(false),
                    Err(RecvTimeoutError::Disconnected) => Err(true),
                }
            }
            None => match receiver.recv() {
                Ok(line) => Ok(line),
                Err(_) => Err(true),
            },
        };
        match received {
            Ok(line) => {
                if let Some(mon) = parse_focused_mon(&line) {
                    state.publish(proto::Frame {
                        kind: proto::FRAME_FOCUS.to_string(),
                        focused_output: mon,
                        ..proto::Frame::default()
                    });
                }
                if let Some(gone) = parse_monitor_removed(&line) {
                    // A removed output must not linger until the debounce.
                    let fallback = focused_fallback(c, &gone);
                    state.publish(proto::Frame {
                        kind: proto::FRAME_FOCUS.to_string(),
                        focused_output: fallback,
                        ..proto::Frame::default()
                    });
                }
                let mut event_dirty = state.event(&line);
                if refresh_geometry_on_event(&line) {
                    geometry_dirty = true;
                    event_dirty &= !REFRESH_WINDOWS;
                }
                dirty |= event_dirty;
                if dirty == 0 && !geometry_dirty {
                    continue;
                }
                if pending_deadline.is_none() {
                    pending_deadline = Some(Instant::now() + RESYNC_DEBOUNCE);
                }
            }
            Err(false) => {}
            Err(true) => {
                let _ = reader.join();
                return;
            }
        }
        let now = Instant::now();
        if pending_deadline.is_some_and(|deadline| now >= deadline) {
            pending_deadline = None;
            state.refresh(c, dirty);
            if geometry_dirty && dirty & REFRESH_WINDOWS == 0 {
                state.refresh_window_geometry(c);
            }
            dirty = 0;
            geometry_dirty = false;
            geometry_next = geometry_deadline(&state, wants, geometry_poll);
        }
        if geometry_next.is_some_and(|tick| now >= tick) {
            state.refresh_window_geometry(c);
            geometry_next = geometry_deadline(&state, wants, geometry_poll);
        }
    }
}

fn geometry_deadline(
    state: &WatchState,
    wants: &dyn Fn(&str) -> bool,
    poll: Duration,
) -> Option<Instant> {
    if wants(proto::FRAME_WINDOWS) && visible_floating_window(state) {
        Some(Instant::now() + poll)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;

    #[test]
    fn configured_vrr_file_wins_over_live() {
        let dir = crate::fake::TempDir::new("vrr");
        let path = dir.path().join("monitors-applied.json");
        std::fs::write(&path, br#"{"monitors":[{"output":"DP-1","vrr":1}]}"#).unwrap();
        let configured = configured_hypr_vrr_at(&path);
        let mut monitor = HyprMonitor {
            name: "DP-1".to_string(),
            vrr: false,
            width: 2560,
            height: 1440,
            ..HyprMonitor::default()
        };
        // monitor_outputs reads the env-selected path; exercise the map
        // join the same way full outputs do.
        assert_eq!(configured.get("DP-1"), Some(&true));
        monitor.vrr = configured.get("DP-1").copied().unwrap_or(monitor.vrr);
        assert!(monitor.vrr);
        assert!(configured_hypr_vrr_at(Path::new("/nonexistent/x.json")).is_empty());
    }

    #[test]
    fn mode_strings_strip_hz_and_match_current() {
        assert_eq!(hypr_mode_string("2560x1440@59.95Hz"), "2560x1440@59.95");
        assert_eq!(hypr_mode_string(" 1920x1080@60Hz "), "1920x1080@60");
        let monitor = HyprMonitor {
            width: 2560,
            height: 1440,
            refresh_rate: 119.88,
            ..HyprMonitor::default()
        };
        let modes = vec![
            "2560x1440@59.95".to_string(),
            "2560x1440@119.88".to_string(),
        ];
        assert_eq!(current_hypr_mode(&monitor, &modes), "2560x1440@119.88");
        assert_eq!(current_hypr_mode(&monitor, &[]), "2560x1440@120");
    }

    #[test]
    fn color_mode_folds_presets() {
        assert_eq!(hypr_color_mode("hdr"), "hdr");
        assert_eq!(hypr_color_mode("hdredid"), "hdr");
        assert_eq!(hypr_color_mode("srgb"), "srgb");
        assert_eq!(hypr_color_mode(""), "srgb");
        assert_eq!(hypr_color_mode("wide-gamut"), "wide");
        assert_eq!(mirror_name("none"), "");
        assert_eq!(mirror_name("DP-1"), "DP-1");
    }

    #[test]
    fn event_parsers() {
        assert_eq!(
            parse_focused_mon("focusedmon>>DP-2,3"),
            Some("DP-2".to_string())
        );
        assert_eq!(
            parse_focused_mon("focusedmonv2>>DP-1"),
            Some("DP-1".to_string())
        );
        assert_eq!(parse_focused_mon("focusedmon>>"), None);
        assert_eq!(parse_focused_mon("workspace>>1"), None);
        assert_eq!(
            parse_monitor_removed("monitorremoved>>eDP-1"),
            Some("eDP-1".to_string())
        );
        assert!(refresh_geometry_on_event("activewindowv2>>0x1"));
        assert!(!refresh_geometry_on_event("openwindow>>0x1"));
        assert!(!refresh_geometry_on_event("garbage"));
    }

    #[test]
    fn keyboard_reader_skips_error_and_picks_main() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["devices"],
            br#"{"keyboards":[{"active_keymap":"ERROR","layout":"us","main":true},{"active_keymap":"English (UK)","layout":"gb,us","main":true}]}"#,
        );
        let (active, all) = read_keyboard(&fake);
        assert_eq!(active, "English (UK)");
        assert_eq!(all, vec!["gb".to_string(), "us".to_string()]);
    }

    #[test]
    fn geometry_poll_follows_visible_floating_window() {
        use std::io::Write as _;
        use std::sync::{Arc, Mutex};
        // Fake compositor whose clients payload can be swapped mid-test.
        let clients: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(
            br#"[{"address":"0x1","class":"Kitty","title":"t","pid":7,"monitor":0,"floating":false,"focusHistoryID":0,"workspace":{"id":1,"name":"1"}}]"#
                .to_vec(),
        ));
        let fake = FakeCompositor::new(true);
        fake.on_query(&["monitors", "all"], br#"[{"id":0,"name":"DP-1","width":2560,"height":1440,"focused":true,"activeWorkspace":{"id":1,"name":"1"}}]"#);
        fake.on_query(
            &["workspaces"],
            br#"[{"id":1,"name":"1","monitor":"DP-1","windows":1}]"#,
        );
        let swapped = Arc::clone(&clients);
        fake.set_query_handler(move |args| {
            if args.first().map(String::as_str) == Some("clients") {
                Ok(swapped.lock().unwrap().clone())
            } else {
                Err("unstubbed".to_string())
            }
        });

        let (mut writer, reader) = UnixStream::pair().unwrap();
        let frames: Arc<Mutex<Vec<proto::Frame>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&frames);
        let mut emit = move |frame: proto::Frame| captured.lock().unwrap().push(frame);
        let wants = |kind: &str| kind == proto::FRAME_WINDOWS;
        let poll = Duration::from_millis(30);
        let fake = std::sync::Arc::new(fake);
        let fake_thread = std::sync::Arc::clone(&fake);
        let consume_thread = std::thread::spawn(move || {
            consume(&*fake_thread, reader, &mut emit, &wants, poll);
        });
        let query_count = |fake: &FakeCompositor| {
            fake.query_calls()
                .iter()
                .filter(|args| args.first().map(String::as_str) == Some("clients"))
                .count()
        };
        let mut send = |line: &str| {
            writeln!(writer, "{line}").unwrap();
            writer.flush().unwrap();
        };
        let wait_for = |condition: &dyn Fn() -> bool, what: &str| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !condition() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        // Tiled focused window: geometry polling stays off.
        wait_for(
            &|| frames.lock().unwrap().iter().any(|f| f.kind == "ready"),
            "ready frame",
        );
        send("activewindowv2>>0x1");
        std::thread::sleep(Duration::from_millis(120));
        let baseline = query_count(&fake);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            query_count(&fake),
            baseline,
            "poll must stay off for tiled windows"
        );

        // Float the visible window: polling resumes and re-reads clients.
        *clients.lock().unwrap() = br#"[{"address":"0x1","class":"Kitty","title":"t","pid":7,"monitor":0,"floating":true,"focusHistoryID":0,"workspace":{"id":1,"name":"1"}}]"#.to_vec();
        send("changefloatingmode>>0x1,1");
        wait_for(
            &|| query_count(&fake) > baseline,
            "geometry queries after float",
        );

        // Tile it again: polling stops.
        *clients.lock().unwrap() = br#"[{"address":"0x1","class":"Kitty","title":"t","pid":7,"monitor":0,"floating":false,"focusHistoryID":0,"workspace":{"id":1,"name":"1"}}]"#.to_vec();
        send("changefloatingmode>>0x1,0");
        std::thread::sleep(Duration::from_millis(150));
        let stopped = query_count(&fake);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            query_count(&fake),
            stopped,
            "poll must stop when tiled again"
        );

        drop(writer);
        let _ = consume_thread.join();
    }
}
