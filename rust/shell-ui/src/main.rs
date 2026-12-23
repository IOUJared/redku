//! GPUI shell surfaces (phase 7): the OSD first, beside the Quickshell
//! shell it will replace surface by surface.
//!
//! One passive layer-shell window per output for the bottom OSD
//! (volume/mic/brightness, namespace `redku-osd`) and one top-centre
//! window for the keyboard-layout readout (`redku-keyboard-osd`),
//! mirroring `modules/osd/` in the QML shell. State arrives over the
//! daemon socket: `osd` topic frames (brightness/volume/mic/preview
//! sequences) and `wm` topic frames (keyboardLayout). Each source
//! arms after a 700 ms startup grace so login-time initial values do
//! not flash; accepted triggers hold for 1000 ms. The power menu
//! (Super+Escape via the daemon `power` verb) reuses the confirm
//! dialog for destructive actions.
//!
//! Not launched by the daemon yet: run it directly, or with
//! `--preview volume|mic|brightness|keyboard` to flash once and exit
//! (the live-verification path). Deviations from QML: icons are text
//! glyphs (no SymbolIcon font), UI scale is 1.0 (no per-output
//! uiScales yet), the surfaces keep their input region even while
//! transparent (GPUI exposes no input-region control), and external
//! volume changes only appear once the daemon republishes (its audio
//! verbs and preview requests do; a watcher lands with cutover).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    div, img, layer_shell::*, point, prelude::*, px, rgba, uniform_list, App, Bounds, Context,
    Entity, FocusHandle, FontWeight, KeyBinding, KeyDownEvent, ObjectFit, Pixels, Render,
    ScrollHandle, ScrollStrategy, Size, Subscription, TextStyle, UniformListScrollHandle, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, WindowTextSystem,
};
use gpui_platform::application;
use serde_json::Value;

use redku_i18n::t;
use redku_text_field::{Submitted, TextField};

mod thumb;

const SHOW_MS: u128 = 1000;
const ARM_MS: u128 = 700;
const ANIM_MS: f32 = 180.0;
/// Popup enter and exit motion durations; elapsed-time easing paced by
/// 16 ms timer steps (see ANIM_PACE_MS), not by vsync frames.
const POPUP_ENTER_MS: u64 = 420;
const POPUP_LEAVE_MS: u64 = 340;
/// Animation pace for every shell-ui motion: one step per 16 ms (~60 Hz)
/// regardless of output refresh. At 540 Hz a vsync-paced slide rendered
/// 227 frames for a 420 ms popup enter; pacing steps it 27 times — the
/// easing is elapsed-time based, so the motion duration is unchanged.
/// The drivers are timers that already exist: the OsdView ingress loop
/// (next_deadline) for OSD + popups, and bounded pacer spawns in the
/// launcher/clipboard constructors for their slide-ins. Future GPUI
/// surfaces in this crate (the bar) reuse this pace and the pacer.
pub(crate) const ANIM_PACE_MS: u64 = 16;
/// Launcher/clipboard slide-in durations (their renders ease over these).
const LAUNCHER_SLIDE_MS: u64 = 180;
const CLIP_SLIDE_MS: u64 = 220;
/// How long a transparent popup layer surface lingers after the last card
/// leaves (NotificationPopups unmap hold), matching the QML fallback.
const POPUP_UNMAP_HOLD_MS: u64 = 420;

const SURFACE_BG: u32 = 0x21252fff;
const DIM: u32 = 0x9aa5ceff;
const SURFACE_LINE: u32 = 0x3b4252ff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const ERR: u32 = 0xe06c75ff;

type IconWarmRx = Rc<std::sync::Mutex<mpsc::Receiver<(String, Option<std::path::PathBuf>)>>>;
type WakeTx = futures::channel::mpsc::UnboundedSender<()>;
type WakeRx = futures::channel::mpsc::UnboundedReceiver<()>;

/// Fan-out wakeup: topic/icon threads notify once and every subscribed
/// view gets its own token. The old single channel was taken by the
/// first OsdView only, leaving the other views on their idle timer.
#[derive(Clone)]
struct WakeHub {
    senders: std::sync::Arc<std::sync::Mutex<Vec<WakeTx>>>,
}

impl WakeHub {
    fn new() -> Self {
        Self {
            senders: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn subscribe(&self) -> WakeRx {
        let (tx, rx) = futures::channel::mpsc::unbounded::<()>();
        self.senders.lock().unwrap().push(tx);
        rx
    }

    fn notify(&self) {
        let mut senders = self.senders.lock().unwrap();
        senders.retain(|tx| tx.unbounded_send(()).is_ok());
    }
}

impl std::fmt::Debug for WakeHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeHub").finish_non_exhaustive()
    }
}

/// The one-shot surfaces whose own handlers ask OsdView to drop them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellSurface {
    Clipboard,
    Launcher,
    Power,
    Confirm,
}

/// Reconnect delay for a daemon topic subscription. A healthy connection
/// that drops (daemon restart) reconnects in 250 ms; repeated connect
/// failures back off to 2 s. The previous 2 s → 30 s backoff meant a daemon
/// topic unknown at startup was unattached for half a minute.
const SUBSCRIBE_RETRY_MIN: Duration = Duration::from_millis(250);
const SUBSCRIBE_RETRY_MAX: Duration = Duration::from_secs(2);

fn subscribe_delay(connected: bool, current: Duration) -> Duration {
    if connected {
        SUBSCRIBE_RETRY_MIN
    } else {
        (current * 2).min(SUBSCRIBE_RETRY_MAX)
    }
}

fn with_alpha(base: u32, alpha: f32) -> u32 {
    (base & 0xffffff00) | ((alpha.clamp(0.0, 1.0) * 255.0) as u32)
}

/// Which readout a surface draws (QML OsdSource kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OsdKind {
    Volume,
    Mic,
    Brightness,
    Keyboard,
    Lock,
}

#[derive(Debug, Clone, Default)]
struct ClipEntryData {
    id: u64,
    kind: String,
    mime: String,
    size: i64,
    preview: String,
    thumb: String,
    starred: bool,
}

fn parse_clip_entries(frame: &Value) -> Vec<ClipEntryData> {
    frame
        .get("entries")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_u64)?;
                    Some(ClipEntryData {
                        id,
                        kind: item
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        mime: item
                            .get("mime")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        size: item.get("size").and_then(Value::as_i64).unwrap_or(0),
                        preview: item
                            .get("preview")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        thumb: item
                            .get("thumb")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        starred: item
                            .get("starred")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Clipboard card geometry from shell.json `clipboard` (QML defaults).
#[derive(Debug, Clone, Copy)]
struct ClipLayout {
    width_pct: f32,
    height_pct: f32,
    bottom_pct: f32,
    panel_radius: f32,
    pane_radius: f32,
    card_radius: f32,
}

impl Default for ClipLayout {
    fn default() -> Self {
        ClipLayout {
            width_pct: 65.0,
            height_pct: 42.0,
            bottom_pct: 0.0,
            panel_radius: 18.0,
            pane_radius: 12.0,
            card_radius: 9.0,
        }
    }
}

fn parse_clip_layout(frame: &Value) -> ClipLayout {
    let clamp = |key: &str, lo: f32, hi: f32, default: f32| {
        frame
            .get(key)
            .and_then(Value::as_f64)
            .map(|v| (v as f32).clamp(lo, hi))
            .unwrap_or(default)
    };
    ClipLayout {
        width_pct: clamp("widthPercent", 40.0, 90.0, 65.0),
        height_pct: clamp("heightPercent", 24.0, 72.0, 42.0),
        bottom_pct: clamp("bottomPercent", 0.0, 20.0, 0.0),
        panel_radius: clamp("panelRadius", 0.0, 32.0, 18.0),
        pane_radius: clamp("paneRadius", 0.0, 32.0, 12.0),
        card_radius: clamp("cardRadius", 0.0, 32.0, 9.0),
    }
}

/// ClipboardCard.humanSize: bytes below 1 KiB, one decimal KB/MB above.
fn human_size(bytes: i64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1048576 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / 1048576.0)
    }
}

/// The launcher fuzzy tiers for one clipboard entry (fuzzy.js score):
/// 0 prefix, 1 substring, 2 subsequence, 99 no match.
fn fuzzy_score_clip(text: &str, mime: &str, kind: &str, query: &str) -> u8 {
    // `query` arrives trimmed+lowercased from filter_history (the only
    // caller); re-lowering it per entry was pure allocation churn.
    let q = query;
    if q.is_empty() {
        return 0;
    }
    let name = text.to_lowercase();
    if name.starts_with(q) {
        return 0;
    }
    let mut best = 99u8;
    for field in [name, mime.to_lowercase(), kind.to_lowercase()] {
        if field.contains(q) {
            best = best.min(1);
            continue;
        }
        let mut j = 0;
        let mut chars = q.chars();
        let mut needle = chars.next();
        for ch in field.chars() {
            if Some(ch) == needle {
                j += 1;
                needle = chars.next();
                if needle.is_none() {
                    break;
                }
            }
        }
        if j == q.chars().count() {
            best = best.min(2);
        }
    }
    best
}

/// One daemon `call` round trip (the hub backend's daemon_call, inline).
fn daemon_call_blocking(method: &str, args: &Value) -> Result<Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let mut conn = std::os::unix::net::UnixStream::connect(sock_path())
        .map_err(|_| "the shell daemon is not answering".to_string())?;
    let _ = conn.set_read_timeout(Some(Duration::from_secs(10)));
    let line = format!(
        "call {method} {}",
        serde_json::to_string(args).map_err(|e| e.to_string())?
    );
    conn.write_all(line.as_bytes())
        .and_then(|_| conn.write_all(b"\n"))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(conn);
    let mut reply = String::new();
    reader.read_line(&mut reply).map_err(|e| e.to_string())?;
    let doc: Value = serde_json::from_str(reply.trim())
        .map_err(|_| format!("{method}: unreadable daemon reply"))?;
    if doc.get("ok").and_then(Value::as_bool) != Some(true) {
        let message = doc
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the daemon refused the request");
        return Err(message.to_string());
    }
    Ok(doc.get("result").cloned().unwrap_or(Value::Null))
}

fn spawn_daemon_call<E>(cx: &mut Context<E>, method: &str, args: Value)
where
    E: 'static,
{
    let method = method.to_string();
    cx.spawn(async move |_this: gpui::WeakEntity<E>, cx| {
        let _ = cx
            .background_executor()
            .spawn(async move { daemon_call_blocking(&method, &args) })
            .await;
    })
    .detach();
}

/// Flush thumb-cache evictions into GPUI: a dropped pass-through
/// image (SVG/undecodable) must be removed from the asset cache,
/// and a dropped in-memory image from every window's sprite atlas,
/// or those copies live on for the process lifetime. Renders call
/// this right after resolving a thumbnail.
fn drain_thumb_removals(shared: &mut Shared, cx: &mut gpui::App) {
    for path in shared.thumbs.take_removals() {
        gpui::ImageSource::from(path.as_path()).remove_asset(cx);
    }
    for image in shared.thumbs.take_dropped_images() {
        cx.drop_image(image, None);
    }
}

#[derive(Debug, Clone, Default)]
struct NotifRecordData {
    id: u32,
    app_name: String,
    app_icon: String,
    summary: String,
    body: String,
    actions: Vec<(String, String)>,
    urgency: u8,
    expire_timeout: i32,
    transient: bool,
    image_path: String,
    suppress_sound: bool,
    arrival_ms: u64,
}

#[derive(Debug, Clone)]
struct PopupEntry {
    record: NotifRecordData,
    arrived_at: Instant,
    deadline: Option<Instant>,
    ttl_ms: u64,
    leaving_since: Option<Instant>,
}

fn parse_notif_records(frame: &Value) -> Vec<NotifRecordData> {
    frame
        .get("notifications")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_u64)? as u32;
                    Some(NotifRecordData {
                        id,
                        app_name: item
                            .get("appName")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        app_icon: item
                            .get("appIcon")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        summary: item
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        body: item
                            .get("body")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        actions: item
                            .get("actions")
                            .and_then(Value::as_array)
                            .map(|actions| {
                                actions
                                    .iter()
                                    .filter_map(|a| {
                                        Some((
                                            a.get("key")?.as_str()?.to_string(),
                                            a.get("label")
                                                .and_then(Value::as_str)
                                                .unwrap_or_default()
                                                .to_string(),
                                        ))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        urgency: item.get("urgency").and_then(Value::as_u64).unwrap_or(1) as u8,
                        expire_timeout: item
                            .get("expireTimeout")
                            .and_then(Value::as_i64)
                            .unwrap_or(-1) as i32,
                        transient: item
                            .get("transient")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        image_path: item
                            .get("imagePath")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        suppress_sound: item
                            .get("suppressSound")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        arrival_ms: item.get("arrivalMs").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Notifs.popupTtl: critical or 0 persists (None); -1 uses the popup
/// duration; n>0 uses min(duration, n). Duration is 5000 (no bar
/// style overrides it today; Config.styleNotificationMs is 0).
fn popup_ttl_ms(record: &NotifRecordData) -> Option<u64> {
    const DURATION: u64 = 5000;
    if record.urgency == 2 || record.expire_timeout == 0 {
        return None;
    }
    if record.expire_timeout < 0 {
        return Some(DURATION);
    }
    Some(DURATION.min(record.expire_timeout as u64))
}

fn same_content(a: &NotifRecordData, b: &NotifRecordData) -> bool {
    a.app_name == b.app_name && a.summary == b.summary && a.body == b.body
}

/// Notifs.timeLabel: local arrival time from epoch ms + tz offset.
fn format_arrival(arrival_ms: u64, tz_offset_secs: i32, h24: bool) -> String {
    let secs = (arrival_ms / 1000) as i64 + tz_offset_secs as i64;
    let day = secs.rem_euclid(86400);
    let (hour, minute) = (day / 3600, (day % 3600) / 60);
    if h24 {
        format!("{hour:02}:{minute:02}")
    } else {
        let suffix = if hour < 12 { "am" } else { "pm" };
        let hour12 = match hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{hour12}:{minute:02} {suffix}")
    }
}

/// Resolves an app-icon name/path to a file (the Icons.path subset
/// the popup thumbnail needs): absolute paths pass through, theme
/// names search the standard hicolor/pixmaps locations.
fn icon_path_for(name: &str, data_dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    if name.is_empty() {
        return None;
    }
    let path = std::path::Path::new(name);
    if path.is_absolute() {
        return path.exists().then(|| path.to_path_buf());
    }
    let theme = current_icon_theme();
    icon_path_in(name, data_dirs, theme.as_deref())
}

/// Theme-aware icon lookup: the active GTK icon theme (and its
/// Inherits chain), then hicolor, then any installed theme.
fn icon_path_in(
    name: &str,
    data_dirs: &[std::path::PathBuf],
    theme: Option<&str>,
) -> Option<std::path::PathBuf> {
    const SIZES: &[&str] = &[
        "256x256", "128x128", "64x64", "48x48", "32x32", "24x24", "22x22", "16x16", "scalable",
    ];
    const CONTEXTS: &[&str] = &["apps", "status", "devices", "emblems", "actions", "places"];
    let find_in = |base: &std::path::Path, theme_name: &str| -> Option<std::path::PathBuf> {
        // Skip absent themes entirely: probing 162 paths under a
        // nonexistent theme dir dominated lookup cost (~1.4k wasted
        // stats per hit on this machine's data dirs).
        if !base.join("icons").join(theme_name).is_dir() {
            return None;
        }
        for size in SIZES {
            for context in CONTEXTS {
                for ext in ["png", "svg", "xpm"] {
                    let candidate = base
                        .join("icons")
                        .join(theme_name)
                        .join(size)
                        .join(context)
                        .join(format!("{name}.{ext}"));
                    if candidate.exists() {
                        return Some(candidate);
                    }
                }
            }
        }
        None
    };
    if let Some(theme_name) = theme {
        for base in data_dirs {
            if let Some(hit) = find_in(base, theme_name) {
                return Some(hit);
            }
        }
        // Inherits chain (one level, plus hicolor at the end).
        let mut chain: Vec<String> = Vec::new();
        for base in data_dirs {
            let index = base.join("icons").join(theme_name).join("index.theme");
            if let Ok(text) = std::fs::read_to_string(&index) {
                for line in text.lines() {
                    if let Some(rest) = line.trim().strip_prefix("Inherits=") {
                        chain.extend(
                            rest.split(',')
                                .map(|part| part.trim().to_string())
                                .filter(|part| !part.is_empty()),
                        );
                    }
                }
            }
        }
        for inherited in &chain {
            for base in data_dirs {
                if let Some(hit) = find_in(base, inherited) {
                    return Some(hit);
                }
            }
        }
    }
    for base in data_dirs {
        if let Some(hit) = find_in(base, "hicolor") {
            return Some(hit);
        }
    }
    // Last resort: any installed theme carrying this icon.
    for base in data_dirs {
        let icons_root = base.join("icons");
        let Ok(entries) = std::fs::read_dir(&icons_root) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                let theme_name = entry.file_name().to_string_lossy().into_owned();
                if let Some(hit) = find_in(base, &theme_name) {
                    return Some(hit);
                }
            }
        }
    }
    None
}

/// The active GTK icon theme from gtk-3.0/4.0 settings.ini.
fn current_icon_theme() -> Option<String> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
        });
    for version in ["gtk-3.0", "gtk-4.0"] {
        let path = config_home.join(version).join("settings.ini");
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some(rest) = line.trim().strip_prefix("gtk-icon-theme-name=") {
                    let name = rest.trim().to_string();
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
        }
    }
    None
}

fn default_icon_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(std::path::PathBuf::from(xdg));
    } else if let Ok(home) = std::env::var("HOME") {
        dirs.push(std::path::PathBuf::from(home).join(".local/share"));
    }
    if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
        dirs.extend(std::env::split_paths(&xdg_dirs));
    } else {
        dirs.push(std::path::PathBuf::from("/usr/local/share"));
        dirs.push(std::path::PathBuf::from("/usr/share"));
    }
    dirs
}

/// The shared OSD state behind every output's surfaces. Pure state
/// machine (no GPUI) so the arm/flash/hide rules unit-test directly.
#[derive(Debug, Default)]
struct Shared {
    volume: f64,
    volume_muted: bool,
    vol_seq: Option<i64>,
    mic: f64,
    mic_muted: bool,
    mic_seq: Option<i64>,
    mic_request_seq: Option<i64>,
    brightness: f64,
    bright_seq: Option<i64>,
    lock_seq: Option<i64>,
    lock_key: String,
    lock_on: bool,
    preview_seq: Option<i64>,
    layout: String,
    layout_seen: bool,
    arm_at: HashMap<&'static str, Instant>,
    armed: HashMap<&'static str, bool>,
    flashing: Option<OsdKind>,
    hide_at: Option<Instant>,
    prog: f32,
    last_tick: Option<Instant>,
    audio_boost: bool,
    preview_mode: bool,
    preview_done: bool,
    quit_requested: bool,
    // notification popups (daemon `notifications` topic; the model
    // mirrors services/Notifs.qml: dedup-then-front popups with TTL
    // timers, leaving cards held for the exit animation)
    notif_records: Vec<NotifRecordData>,
    notif_seen: std::collections::HashSet<u32>,
    popups: Vec<PopupEntry>,
    popups_expanded: std::collections::HashSet<u32>,
    popup_rev: u64,
    notif_empty_since: Option<Instant>,
    pending_chime: Option<String>,
    pending_expire_close: Vec<u32>,
    dnd: bool,
    notif_position: String,
    notif_margin: f32,
    notif_show_images: bool,
    /// Notification card face (`Config.fontFamily` from the settings
    /// frame; empty resolves to the QML default "Space Grotesk").
    notif_font_family: String,
    popup_open: bool,
    popup_handles: Vec<Option<gpui::AnyWindowHandle>>,
    tz_offset_secs: i32,
    clock_24h: bool,
    // clipboard surface state (daemon `clipboard` topic + toggle topic)
    entries: Vec<ClipEntryData>,
    clip_rev: u64,
    clip_toggle_count: u32,
    clip_monitor: String,
    clip_close_pending: bool,
    clip_open: bool,
    clip_handle: Option<gpui::AnyWindowHandle>,
    clip_layout: ClipLayout,
    focused_output: String,
    wm_outputs: Vec<(String, f32, f32)>,
    // session-confirm requests (daemon `confirm-ui` topic)
    confirm_pending: Option<(String, String)>,
    confirm_close_pending: bool,
    confirm_open: bool,
    confirm_handle: Option<gpui::AnyWindowHandle>,
    confirm_seq_seen: Option<u64>,
    // launcher surface (daemon `launcher-ui` toggle topic; window
    // and capability state rides the `wm` topic for the providers)
    launcher_toggle_count: u32,
    launcher_monitor: String,
    launcher_close_pending: bool,
    launcher_open: bool,
    launcher_handle: Option<gpui::AnyWindowHandle>,
    wm_windows: Vec<WinData>,
    wm_special_workspaces: std::collections::HashSet<String>,
    wm_caps: HashMap<String, bool>,
    // power menu (daemon `power-ui` toggle topic)
    power_toggle_count: u32,
    power_close_pending: bool,
    power_open: bool,
    power_handle: Option<gpui::AnyWindowHandle>,
    power_monitor: String,
    // Icon name -> resolved path (None = miss). Resolution reads
    // theme files and stats many candidates; per-render resolution
    // cost ~200 ms on a 40-row launcher open, so memoize for the
    // process lifetime.
    icon_cache: HashMap<String, Option<std::path::PathBuf>>,
    // Downscaled surface images (notification/clipboard/launcher).
    // GPUI's path-keyed asset cache never evicts, so images resolve
    // through this bounded cache instead; see thumb.rs.
    thumbs: thumb::ThumbCache,
    // Wakes the OsdView poll loops, which park with no deadline when
    // idle: a view-requested close must land now, not on the next
    // unrelated topic frame.
    poll_wake: Option<WakeHub>,
}

impl Shared {
    /// Marks a surface closed and wakes the poll that drops its window.
    fn request_close(&mut self, surface: ShellSurface) {
        match surface {
            ShellSurface::Clipboard => {
                self.clip_open = false;
                self.clip_close_pending = true;
            }
            ShellSurface::Launcher => {
                self.launcher_open = false;
                self.launcher_close_pending = true;
            }
            ShellSurface::Power => {
                self.power_open = false;
                self.power_close_pending = true;
            }
            ShellSurface::Confirm => {
                self.confirm_open = false;
                self.confirm_close_pending = true;
            }
        }
        if let Some(wake) = &self.poll_wake {
            wake.notify();
        }
    }

    fn arm_key(kind: OsdKind) -> &'static str {
        match kind {
            OsdKind::Volume => "volume",
            OsdKind::Mic => "mic",
            OsdKind::Brightness => "brightness",
            OsdKind::Keyboard => "keyboard",
            OsdKind::Lock => "lock",
        }
    }

    fn note_source(&mut self, kind: OsdKind, now: Instant) {
        let key = Self::arm_key(kind);
        if !self.arm_at.contains_key(key) && !self.armed.get(key).copied().unwrap_or(false) {
            self.arm_at
                .insert(key, now + Duration::from_millis(ARM_MS as u64));
        }
    }

    fn is_armed(&self, kind: OsdKind) -> bool {
        self.armed
            .get(Self::arm_key(kind))
            .copied()
            .unwrap_or(false)
    }

    fn flash(&mut self, kind: OsdKind, bypass_grace: bool, now: Instant) {
        if !bypass_grace && !self.is_armed(kind) {
            return;
        }
        self.flashing = Some(kind);
        self.hide_at = Some(now + Duration::from_millis(SHOW_MS as u64));
    }

    fn apply_osd_frame(&mut self, frame: &Value, now: Instant) {
        if let Some(brightness) = frame.get("brightness") {
            if let Some(value) = brightness.get("value").and_then(Value::as_f64) {
                self.brightness = value.clamp(0.0, 1.0);
            }
            self.note_source(OsdKind::Brightness, now);
            if let Some(seq) = brightness.get("seq").and_then(Value::as_i64) {
                if self.bright_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Brightness, false, now);
                }
                self.bright_seq = Some(seq);
            }
        }
        if let Some(volume) = frame.get("volume") {
            let seq = volume.get("seq").and_then(Value::as_i64);
            if let Some(value) = volume.get("value").and_then(Value::as_f64) {
                self.volume = value;
            }
            if let Some(muted) = volume.get("muted").and_then(Value::as_bool) {
                self.volume_muted = muted;
            }
            self.note_source(OsdKind::Volume, now);
            if let Some(seq) = seq {
                if self.vol_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Volume, false, now);
                }
                self.vol_seq = Some(seq);
            }
        }
        if let Some(mic) = frame.get("mic") {
            let seq = mic.get("seq").and_then(Value::as_i64);
            if let Some(value) = mic.get("value").and_then(Value::as_f64) {
                self.mic = value;
            }
            if let Some(muted) = mic.get("muted").and_then(Value::as_bool) {
                self.mic_muted = muted;
            }
            self.note_source(OsdKind::Mic, now);
            if let Some(seq) = seq {
                if self.mic_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Mic, false, now);
                }
                self.mic_seq = Some(seq);
            }
            if let Some(request) = mic.get("requestSeq").and_then(Value::as_i64) {
                if self.mic_request_seq.is_some_and(|old| request != old) {
                    self.flash(OsdKind::Mic, true, now);
                }
                self.mic_request_seq = Some(request);
            }
        }
        if let Some(lock) = frame.get("lock") {
            if let Some(key) = lock.get("key").and_then(Value::as_str) {
                self.lock_key = key.to_string();
            }
            if let Some(on) = lock.get("on").and_then(Value::as_bool) {
                self.lock_on = on;
            }
            self.note_source(OsdKind::Lock, now);
            if let Some(seq) = lock.get("seq").and_then(Value::as_i64) {
                if self.lock_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Lock, true, now);
                }
                self.lock_seq = Some(seq);
            }
        }
        if let Some(preview) = frame.get("previewSeq").and_then(Value::as_i64) {
            if self.preview_seq.is_some_and(|old| preview != old) {
                self.flash(OsdKind::Volume, true, now);
            }
            self.preview_seq = Some(preview);
        }
    }

    fn apply_confirm_frame(&mut self, frame: &Value) {
        let action = frame.get("action").and_then(Value::as_str).unwrap_or("");
        if !matches!(action, "logout" | "reboot" | "shutdown") {
            return;
        }
        if let Some(seq) = frame.get("seq").and_then(Value::as_u64) {
            if self.confirm_seq_seen == Some(seq) {
                return;
            }
            self.confirm_seq_seen = Some(seq);
        }
        let monitor = frame
            .get("monitor")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.confirm_pending = Some((action.to_string(), monitor));
    }

    fn apply_notifications_frame(&mut self, frame: &Value, now: Instant) {
        let records = parse_notif_records(frame);
        // Refresh live popup contents; mark vanished ones leaving.
        for popup in self.popups.iter_mut() {
            match records.iter().find(|r| r.id == popup.record.id) {
                Some(fresh) => popup.record = fresh.clone(),
                None => {
                    if popup.leaving_since.is_none() {
                        popup.leaving_since = Some(now);
                    }
                }
            }
        }
        // New arrivals (oldest first so the newest ends up front).
        for record in records.iter().rev() {
            if self.notif_seen.contains(&record.id) {
                continue;
            }
            self.notif_seen.insert(record.id);
            if !self.dnd {
                self.add_popup(record.clone(), now);
                if !record.suppress_sound {
                    self.pending_chime = Some(
                        if record.urgency == 2 {
                            "notification-critical"
                        } else {
                            "notification"
                        }
                        .to_string(),
                    );
                }
            }
        }
        self.notif_records = records;
        self.prune_thumbs();
        self.popup_rev = self.popup_rev.wrapping_add(1);
        if self.popups.is_empty() {
            if self.notif_empty_since.is_none() {
                self.notif_empty_since = Some(now);
            }
        } else {
            self.notif_empty_since = None;
        }
    }

    fn add_popup(&mut self, record: NotifRecordData, now: Instant) {
        self.popups.retain(|p| {
            p.leaving_since.is_some()
                || (p.record.id != record.id && !same_content(&p.record, &record))
        });
        let ttl_ms = popup_ttl_ms(&record).unwrap_or(0);
        let deadline = if ttl_ms > 0 {
            Some(now + Duration::from_millis(ttl_ms))
        } else {
            None
        };
        self.popups.insert(
            0,
            PopupEntry {
                record,
                arrived_at: now,
                deadline,
                ttl_ms,
                leaving_since: None,
            },
        );
        self.notif_empty_since = None;
    }

    /// The resolved notification-card font family (QML
    /// `Theme.fontPrimary`: user `fontFamily`, else "Space Grotesk").
    fn notif_font(&self) -> String {
        if self.notif_font_family.is_empty() {
            "Space Grotesk".to_string()
        } else {
            self.notif_font_family.clone()
        }
    }

    fn apply_settings_frame(&mut self, frame: &Value) {
        if let Some(dnd) = frame.get("dnd").and_then(Value::as_bool) {
            self.dnd = dnd;
        }
        if let Some(font) = frame.get("fontFamily").and_then(Value::as_str) {
            self.notif_font_family = font.to_string();
        }
        if let Some(notif) = frame.get("notifications") {
            if let Some(position) = notif.get("notification_position").and_then(Value::as_str) {
                self.notif_position = position.to_string();
            }
            if let Some(margin) = notif.get("popup_window_margins").and_then(Value::as_f64) {
                self.notif_margin = margin as f32;
            }
            if let Some(show) = notif.get("show_images").and_then(Value::as_bool) {
                self.notif_show_images = show;
            }
        }
    }

    fn apply_clipboard_frame(&mut self, frame: &Value) {
        self.entries = parse_clip_entries(frame);
        self.prune_thumbs();
        self.clip_rev += 1;
    }

    fn apply_clipboard_ui_frame(&mut self, frame: &Value) {
        if frame.get("action").and_then(Value::as_str) == Some("toggle") {
            if let Some(monitor) = frame.get("monitor").and_then(Value::as_str) {
                if !monitor.is_empty() {
                    self.clip_monitor = monitor.to_string();
                }
            }
            self.clip_toggle_count = self.clip_toggle_count.saturating_add(1);
        }
    }

    fn apply_launcher_ui_frame(&mut self, frame: &Value) {
        if frame.get("action").and_then(Value::as_str) == Some("toggle") {
            if let Some(monitor) = frame.get("monitor").and_then(Value::as_str) {
                if !monitor.is_empty() {
                    self.launcher_monitor = monitor.to_string();
                }
            }
            self.launcher_toggle_count = self.launcher_toggle_count.saturating_add(1);
        }
    }

    fn apply_power_ui_frame(&mut self, frame: &Value) {
        if frame.get("action").and_then(Value::as_str) == Some("toggle") {
            if let Some(monitor) = frame.get("monitor").and_then(Value::as_str) {
                if !monitor.is_empty() {
                    self.power_monitor = monitor.to_string();
                }
            }
            self.power_toggle_count = self.power_toggle_count.saturating_add(1);
        }
    }

    /// Drains a queued toggle count into one parity decision. Two presses
    /// that land between polls cancel; three leave the surface toggled.
    fn take_toggle(count: &mut u32) -> bool {
        let presses = std::mem::take(count);
        presses % 2 == 1
    }

    fn apply_wm_frame(&mut self, frame: &Value, now: Instant) {
        if let Some(focused) = frame.get("focusedOutput").and_then(Value::as_str) {
            self.focused_output = focused.to_string();
        }
        if let Some(outputs) = frame.get("outputs").and_then(Value::as_array) {
            self.wm_outputs = outputs
                .iter()
                .filter_map(|output| {
                    let name = output.get("name").and_then(Value::as_str)?.to_string();
                    let x = output.get("x").and_then(Value::as_i64)? as f32;
                    let y = output.get("y").and_then(Value::as_i64)? as f32;
                    Some((name, x, y))
                })
                .collect();
        }
        if let Some(windows) = frame.get("windows").and_then(Value::as_array) {
            self.wm_windows = windows
                .iter()
                .filter_map(|window| {
                    let id = window.get("id").and_then(Value::as_str)?;
                    if id.is_empty() {
                        return None;
                    }
                    Some(WinData {
                        id: id.to_string(),
                        title: window
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        app_id: window
                            .get("appId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        workspace: window
                            .get("workspace")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect();
        }
        if let Some(workspaces) = frame.get("workspaces").and_then(Value::as_array) {
            self.wm_special_workspaces = workspaces
                .iter()
                .filter(|ws| ws.get("special").and_then(Value::as_bool) == Some(true))
                .filter_map(|ws| ws.get("id").and_then(Value::as_str))
                .map(str::to_string)
                .collect();
        }
        if let Some(caps) = frame.get("caps").and_then(Value::as_object) {
            self.wm_caps = caps
                .iter()
                .filter_map(|(name, value)| value.as_bool().map(|flag| (name.clone(), flag)))
                .collect();
        }
        let Some(layout) = frame.get("keyboardLayout").and_then(Value::as_str) else {
            return;
        };
        if layout.is_empty() {
            return;
        }
        self.note_source(OsdKind::Keyboard, now);
        if self.layout_seen && layout != self.layout {
            self.layout = layout.to_string();
            self.flash(OsdKind::Keyboard, false, now);
            return;
        }
        self.layout = layout.to_string();
        self.layout_seen = true;
    }

    /// Resolves (and memoizes) an icon name to a file path.
    fn icon_for(&mut self, name: &str) -> Option<std::path::PathBuf> {
        if name.is_empty() {
            return None;
        }
        if let Some(hit) = self.icon_cache.get(name) {
            return hit.clone();
        }
        let resolved = icon_path_for(name, &default_icon_dirs());
        self.icon_cache.insert(name.to_string(), resolved.clone());
        resolved
    }

    /// Drop cached thumbnails no live popup or clipboard entry
    /// references, so a popup's image is released when its card
    /// leaves instead of living for the process lifetime.
    fn prune_thumbs(&mut self) {
        if self.thumbs.is_empty() {
            return;
        }
        let mut keep: std::collections::HashSet<thumb::ThumbKey> = std::collections::HashSet::new();
        let mut icon_names: Vec<String> = Vec::new();
        for popup in &self.popups {
            let record = &popup.record;
            if record.image_path.starts_with('/') {
                keep.insert(thumb::ThumbKey {
                    path: std::path::PathBuf::from(&record.image_path),
                    max_px: thumb::NOTIF_IMAGE_PX,
                });
            } else {
                let name = if record.image_path.is_empty() {
                    &record.app_icon
                } else {
                    &record.image_path
                };
                if !name.is_empty() {
                    icon_names.push(name.to_string());
                }
            }
        }
        for entry in &self.entries {
            if !entry.thumb.is_empty() {
                keep.insert(thumb::ThumbKey {
                    path: std::path::PathBuf::from(&entry.thumb),
                    max_px: thumb::CLIP_IMAGE_PX,
                });
            }
        }
        for name in icon_names {
            if let Some(path) = self.icon_for(&name) {
                keep.insert(thumb::ThumbKey {
                    path,
                    max_px: thumb::NOTIF_ICON_PX,
                });
            }
        }
        self.thumbs.prune_unreferenced(&keep);
    }

    /// True while an OSD fade is in flight. next_deadline paces the
    /// ingress loop at ANIM_PACE_MS for as long as this holds, so
    /// animations step at ~60 Hz on any output refresh.
    /// Popup countdowns/leaving transitions are deliberately NOT
    /// included: they are paced by the popup views' own timers,
    /// and including them made every OSD window redraw at vsync
    /// for the whole 5s a notification was visible.
    fn animation_active(&self) -> bool {
        let target = if self.flashing.is_some() { 1.0 } else { 0.0 };
        (self.prog - target).abs() > 0.001
    }

    /// Time until the next popup state transition (countdown expiry entering
    /// the exit transition, an exiting card being dropped, or the empty
    /// surface unmap hold ending), so the state ingress loop can wake at that
    /// instant instead of quantizing popup state changes to its idle poll
    /// interval.
    fn next_popup_transition_in(&self, now: Instant) -> Option<Duration> {
        let leave = Duration::from_millis(POPUP_LEAVE_MS);
        let mut next = self
            .popups
            .iter()
            .filter_map(|popup| match popup.leaving_since {
                Some(since) => Some((since + leave).saturating_duration_since(now)),
                None => popup
                    .deadline
                    .map(|deadline| deadline.saturating_duration_since(now)),
            })
            .min();
        if self.popups.is_empty() && self.popup_open {
            if let Some(since) = self.notif_empty_since {
                let hold = Duration::from_millis(POPUP_UNMAP_HOLD_MS);
                let unmap = (since + hold).saturating_duration_since(now);
                next = Some(next.map_or(unmap, |current| current.min(unmap)));
            }
        }
        next
    }

    /// Earliest instant at which tick-relevant state changes on its
    /// own: popup transitions, arm timers, the OSD hide time, and —
    /// while a fade is in flight — the next 16 ms animation frame.
    /// None means park until the next wake token.
    fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let mut next = self.next_popup_transition_in(now);
        let mut merge = |d: Duration| {
            next = Some(next.map_or(d, |cur| cur.min(d)));
        };
        for at in self.arm_at.values() {
            merge(at.saturating_duration_since(now));
        }
        if let Some(hide_at) = self.hide_at {
            merge(hide_at.saturating_duration_since(now));
        }
        if self.animation_active() || popup_animation_active(&self.popups, now) {
            merge(Duration::from_millis(ANIM_PACE_MS));
        }
        next
    }

    fn tick(&mut self, now: Instant) {
        // arm timers
        let due: Vec<&'static str> = self
            .arm_at
            .iter()
            .filter(|(_key, at)| now >= **at)
            .map(|(key, _at)| *key)
            .collect();
        for key in due {
            self.arm_at.remove(key);
            self.armed.insert(key, true);
        }
        if let Some(hide_at) = self.hide_at {
            if now >= hide_at {
                self.flashing = None;
                self.hide_at = None;
            }
        }
        // Popup expiry: transient releases entirely (daemon close,
        // reason expired); normal popups just leave the list. Both
        // animate out via leaving_since.
        let mut popups_changed = false;
        for popup in self.popups.iter_mut() {
            let expired = popup.deadline.is_some_and(|d| now >= d) && popup.leaving_since.is_none();
            if expired {
                popup.leaving_since = Some(now);
                popups_changed = true;
                if popup.record.transient {
                    self.pending_expire_close.push(popup.record.id);
                }
            }
        }
        let before_len = self.popups.len();
        self.popups.retain(|p| {
            p.leaving_since.is_none_or(|since| {
                now.duration_since(since) < Duration::from_millis(POPUP_LEAVE_MS)
            })
        });
        if self.popups.len() != before_len {
            popups_changed = true;
        }
        if popups_changed {
            self.prune_thumbs();
            self.popup_rev = self.popup_rev.wrapping_add(1);
        }
        if self.popups.is_empty() {
            if self.notif_empty_since.is_none() {
                self.notif_empty_since = Some(now);
            }
        } else {
            self.notif_empty_since = None;
        }
        let target = if self.flashing.is_some() { 1.0 } else { 0.0 };
        if let Some(last) = self.last_tick {
            // Clamp to one 16 ms frame: after an idle gap the step must
            // not jump prog straight to the target (that skipped the
            // fade when the loop stopped polling every 100 ms).
            let dt = now.duration_since(last).as_secs_f32() * 1000.0;
            let step = dt.min(16.0) / ANIM_MS;
            if self.prog < target {
                self.prog = (self.prog + step).min(target);
            } else if self.prog > target {
                self.prog = (self.prog - step).max(target);
            }
        }
        self.last_tick = Some(now);
        if self.preview_mode && self.flashing.is_some() {
            self.preview_done = true;
        }
        if self.preview_mode && self.preview_done && self.flashing.is_none() && self.prog <= 0.01 {
            self.quit_requested = true;
        }
    }

    fn max_value(&self, kind: OsdKind) -> f64 {
        if kind == OsdKind::Volume && self.audio_boost {
            1.5
        } else {
            1.0
        }
    }

    fn value(&self, kind: OsdKind) -> f64 {
        match kind {
            OsdKind::Volume => self.volume,
            OsdKind::Mic => self.mic,
            OsdKind::Brightness => self.brightness,
            OsdKind::Keyboard | OsdKind::Lock => 0.0,
        }
    }

    fn muted(&self, kind: OsdKind) -> bool {
        match kind {
            OsdKind::Volume => self.volume_muted,
            OsdKind::Mic => self.mic_muted,
            _ => false,
        }
    }
}

/// The reference icon buckets (OsdSource iconName): muted/zero wins,
/// then 66/33 thresholds (brightness: high above 66, medium above 33).
fn osd_glyph(kind: OsdKind, value: f64, muted: bool) -> &'static str {
    let pct = (value * 100.0).round() as i64;
    match kind {
        OsdKind::Keyboard => "\u{2328}",
        // Lock glyphs key on the lock name, not the kind; render_top
        // picks them through lock_glyph.
        OsdKind::Lock => "",
        OsdKind::Brightness => {
            if pct > 66 {
                "\u{2600}"
            } else if pct > 33 {
                "\u{1f305}"
            } else {
                "\u{1f319}"
            }
        }
        // All mic buckets share one glyph in text form (the QML
        // SymbolIcon font differentiates them; noted deviation).
        OsdKind::Mic => "\u{1f3a4}",
        OsdKind::Volume => {
            if muted || pct <= 0 {
                "\u{1f507}"
            } else if pct > 66 {
                "\u{1f50a}"
            } else if pct > 33 {
                "\u{1f509}"
            } else {
                "\u{1f508}"
            }
        }
    }
}

// ── daemon socket plumbing (subscribe threads -> mpsc) ─────────────────────

fn sock_path() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("redku-shell.sock")
}

fn is_subscription_error(line: &str) -> bool {
    line.trim().starts_with("err ")
}

fn spawn_subscribe(topic: &str, tx: mpsc::Sender<Value>, wake: Option<WakeHub>) {
    let topic = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let mut delay = SUBSCRIBE_RETRY_MIN;
        loop {
            if tx.send(Value::Null).is_err() {
                return;
            }
            let mut healthy = false;
            let connected =
                std::os::unix::net::UnixStream::connect(sock_path()).and_then(|mut conn| {
                    conn.write_all(format!("subscribe {topic}\n").as_bytes())?;
                    let mut reader = BufReader::new(conn);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line)? == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        // `err unknown topic: ...` is a failed attach, not a
                        // live subscription; do not wake the UI for it and do
                        // not treat it as a healthy stdout line.
                        if is_subscription_error(trimmed) {
                            return Err(std::io::Error::other(trimmed.to_string()));
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                            healthy = true;
                            if tx.send(value).is_err() {
                                return Ok::<(), std::io::Error>(());
                            }
                            if let Some(wake) = &wake {
                                wake.notify();
                            }
                        }
                    }
                    Ok::<(), std::io::Error>(())
                });
            if tx.send(Value::Null).is_err() {
                return;
            }
            delay = subscribe_delay(connected.is_ok() && healthy, delay);
            std::thread::sleep(delay);
        }
    });
}

fn snapshot_first_frame(topic: &str) -> Option<Value> {
    use std::io::{BufRead, BufReader, Write};
    let mut conn = std::os::unix::net::UnixStream::connect(sock_path()).ok()?;
    conn.set_read_timeout(Some(Duration::from_millis(600)))
        .ok()?;
    conn.write_all(format!("subscribe {topic}\n").as_bytes())
        .ok()?;
    let mut reader = BufReader::new(conn);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    serde_json::from_str(line.trim()).ok()
}

// ── launcher providers (apps / windows / calculator / actions) ─────────────
//
// Slice 1 of the QML launcher port: the four core providers, the
// dispatcher's prefix routing and fan-out merge, and the frecency
// store. Deviations from the hero variant: no modes (all/image/file/
// recent tabs), no action shelf (secondary actions incl. desktop
// actions), no frost/window-rail chrome — a plain centred palette.
// The remaining providers (find, recent, media, web, ...) land with
// their surfaces.

/// One open window from the `wm` topic (providers/windows).
#[derive(Debug, Clone, Default)]
struct WinData {
    id: String,
    title: String,
    app_id: String,
    workspace: String,
}

/// One parsed XDG desktop entry (providers/apps).
#[derive(Debug, Clone, Default)]
struct DesktopApp {
    id: String,
    name: String,
    generic_name: String,
    icon_name: String,
    categories: Vec<String>,
    keywords: Vec<String>,
    argv: Vec<String>,
    terminal: bool,
    cwd: String,
}

/// Desktop-entry Exec tokenization: whitespace splits honoring double
/// quotes and backslash escapes, then field codes are stripped
/// (%f/%F/%u/%U/%i/%k dropped, %c = the entry name, %% = %).
fn split_exec(exec: &str, app_name: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut has_token = false;
    for ch in exec.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if has_token {
                    tokens.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(cur);
    }
    tokens
        .iter()
        .filter_map(|token| {
            let cleaned = strip_field_codes(token, app_name);
            (!cleaned.is_empty()).then_some(cleaned)
        })
        .collect()
}

fn strip_field_codes(token: &str, app_name: &str) -> String {
    let mut out = String::new();
    let mut chars = token.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('c') => out.push_str(app_name),
            Some('%') => out.push('%'),
            Some('f' | 'F' | 'u' | 'U' | 'i' | 'k') => {}
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Parses one .desktop file; None for non-applications and for
/// NoDisplay/Hidden entries (the QS DesktopEntries filter).
fn parse_desktop_entry(text: &str, id: &str) -> Option<DesktopApp> {
    let mut app = DesktopApp {
        id: id.to_string(),
        ..Default::default()
    };
    let mut exec_raw = String::new();
    let mut localized_name: Option<String> = None;
    let mut in_entry = false;
    let mut seen_entry = false;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            seen_entry = seen_entry || in_entry;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "Type" => {
                if !value.is_empty() && value != "Application" {
                    return None;
                }
            }
            "Name" => app.name = value.to_string(),
            "GenericName" => app.generic_name = value.to_string(),
            "Icon" => app.icon_name = value.to_string(),
            "Categories" => {
                app.categories = value
                    .split([';', ','])
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "Keywords" => {
                app.keywords = value
                    .split(';')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "Exec" => exec_raw = value.to_string(),
            "Terminal" => app.terminal = value.eq_ignore_ascii_case("true"),
            "Path" => app.cwd = value.to_string(),
            "NoDisplay" | "Hidden" => {
                if value.eq_ignore_ascii_case("true") {
                    return None;
                }
            }
            _ if key.starts_with("Name[") && localized_name.is_none() => {
                localized_name = Some(value.to_string());
            }
            _ => {}
        }
    }
    if !seen_entry {
        return None;
    }
    if app.name.is_empty() {
        app.name = localized_name.unwrap_or_else(|| id.trim_end_matches(".desktop").to_string());
    }
    app.argv = split_exec(&exec_raw, &app.name);
    Some(app)
}

/// Scans `applications/` under each data dir (first dir wins per
/// desktop id), the way QS DesktopEntries builds its list.
fn desktop_apps_in(dirs: &[std::path::PathBuf]) -> Vec<DesktopApp> {
    fn walk(
        dir: &std::path::Path,
        root: &std::path::Path,
        seen: &mut std::collections::HashSet<String>,
        apps: &mut Vec<DesktopApp>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, seen, apps);
                continue;
            }
            if path.extension().map(|ext| ext != "desktop").unwrap_or(true) {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('/', "-");
            if !seen.insert(rel.clone()) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if let Some(app) = parse_desktop_entry(&text, &rel) {
                apps.push(app);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for base in dirs {
        let root = base.join("applications");
        walk(&root, &root, &mut seen, &mut apps);
    }
    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

fn load_desktop_apps() -> Vec<DesktopApp> {
    desktop_apps_in(&default_icon_dirs())
}

/// The subtitle category label key (Apps.qml mapCategory order).
fn app_category_key(categories: &[String]) -> &'static str {
    const ORDER: &[(&str, &str)] = &[
        ("TerminalEmulator", "Terminal"),
        ("WebBrowser", "Browser"),
        ("InstantMessaging", "Chat"),
        ("Audio", "Media"),
        ("AudioVideo", "Media"),
        ("Video", "Media"),
        ("Game", "Game"),
        ("Development", "Dev"),
        ("Graphics", "Graphics"),
        ("Office", "Office"),
        ("Settings", "System"),
        ("System", "System"),
        ("Utility", "Tool"),
        ("Network", "Net"),
    ];
    for (category, label) in ORDER {
        if categories.iter().any(|entry| entry == category) {
            return label;
        }
    }
    "App"
}

fn subsequence(needle: &str, haystack: &str) -> bool {
    let mut wanted = needle.chars();
    let mut next = wanted.next();
    for ch in haystack.chars() {
        if Some(ch) == next {
            next = wanted.next();
            if next.is_none() {
                return true;
            }
        }
    }
    next.is_none()
}

/// fuzzy.js score(): 0 name prefix, 1 substring in any field,
/// 2 subsequence in any field, 99 no match. `q` is trimmed lowercase.
fn fuzzy_best(name: &str, fields: &[String], q: &str) -> u8 {
    let name_lower = name.to_lowercase();
    if !q.is_empty() && name_lower.starts_with(q) {
        return 0;
    }
    let mut best = 99u8;
    for field in std::iter::once(name_lower.as_str()).chain(fields.iter().map(String::as_str)) {
        let lowered = field.to_lowercase();
        if lowered.contains(q) {
            best = best.min(1);
            continue;
        }
        if subsequence(q, &lowered) {
            best = best.min(2);
        }
    }
    best
}

/// Apps.qml query(): Fuzzy.rank with the frecency map as tiebreak.
fn rank_apps(
    apps: &[DesktopApp],
    hidden: &std::collections::HashSet<String>,
    usage: &HashMap<String, i64>,
    query: &str,
) -> Vec<usize> {
    let uses = |index: usize| usage.get(&apps[index].id).copied().unwrap_or(0);
    let by_render = |a: &usize, b: &usize| {
        uses(*b)
            .cmp(&uses(*a))
            .then_with(|| {
                apps[*a]
                    .name
                    .to_lowercase()
                    .cmp(&apps[*b].name.to_lowercase())
            })
            .then_with(|| apps[*a].id.cmp(&apps[*b].id))
    };
    let visible: Vec<usize> = apps
        .iter()
        .enumerate()
        .filter(|(_index, app)| !hidden.contains(&app.id))
        .map(|(index, _app)| index)
        .collect();
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        let mut ranked = visible;
        ranked.sort_by(by_render);
        return ranked;
    }
    let mut scored: Vec<(u8, usize)> = visible
        .iter()
        .filter_map(|&index| {
            let app = &apps[index];
            let mut fields = vec![app.generic_name.clone()];
            fields.extend(app.keywords.iter().cloned());
            let tier = fuzzy_best(&app.name, &fields, &q);
            (tier < 99).then_some((tier, index))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| by_render(&a.1, &b.1)));
    scored.into_iter().map(|(_tier, index)| index).collect()
}

/// dispatch.js looksNumeric: conservative digit/math head test.
fn looks_numeric(text: &str) -> bool {
    let s = text.trim_start();
    let Some(first) = s.chars().next() else {
        return false;
    };
    let second = s.chars().nth(1);
    if first.is_ascii_digit() {
        return true;
    }
    if first == '.' && second.is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }
    if first == '(' {
        return true;
    }
    if first == '+' || first == '-' {
        return match second {
            Some(c) if c.is_ascii_digit() || c == '(' => true,
            Some('.') => s[2..].chars().next().is_some_and(|c| c.is_ascii_digit()),
            _ => false,
        };
    }
    const TOKENS: &[&str] = &[
        "factorial",
        "radians",
        "degrees",
        "hypot",
        "floor",
        "round",
        "asin",
        "acos",
        "atan",
        "sqrt",
        "sin",
        "cos",
        "tan",
        "log2",
        "log10",
        "log",
        "ln",
        "exp",
        "abs",
        "ceil",
        "pow",
        "tau",
        "pi",
        "e",
    ];
    for token in TOKENS {
        if let Some(rest) = s.strip_prefix(token) {
            return match rest.chars().next() {
                None => true,
                Some('(') => true,
                Some(c) => !(c.is_ascii_alphanumeric() || c == '_'),
            };
        }
    }
    false
}

/// Prefix routing (dispatch.js routePrefix, slice-1 prefix set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchRoute {
    Fanout,
    Calc,
    Actions,
}

fn route_launcher_query(text: &str) -> (LaunchRoute, String) {
    for (prefix, route) in [("=", LaunchRoute::Calc), ("/", LaunchRoute::Actions)] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return (route, rest.trim_start().to_string());
        }
    }
    (LaunchRoute::Fanout, text.to_string())
}

/// One merged result row (the dispatcher-normalized shape).
#[derive(Debug, Clone)]
struct LaunchRow {
    title: String,
    subtitle: String,
    icon_name: String,
    badge: String,
    score: i32,
    kind: LaunchKind,
}

#[derive(Debug, Clone)]
enum LaunchKind {
    App(DesktopApp),
    Window(String),
    Calc(String),
    Action(&'static str),
}

impl LaunchRow {
    fn key(&self) -> String {
        match &self.kind {
            LaunchKind::App(app) => format!("app:{}", app.id),
            LaunchKind::Window(address) => format!("window:{address}"),
            LaunchKind::Calc(result) => format!("calc:{result}"),
            LaunchKind::Action(id) => format!("action:{id}"),
        }
    }
}

/// providers/actions catalog.js, verbatim (exec argv run detached).
struct ActionEntry {
    id: &'static str,
    name: &'static str,
    category: &'static str,
    caps: Option<&'static str>,
    exec: &'static [&'static str],
}

const ACTION_CATALOG: &[ActionEntry] = &[
    ActionEntry {
        id: "lock-screen",
        name: "Lock Screen",
        category: "System",
        caps: None,
        exec: &["redku-shell", "lock"],
    },
    ActionEntry {
        id: "open-clipboard",
        name: "Clipboard History",
        category: "System",
        caps: None,
        exec: &["redku-shell", "clipboard"],
    },
    ActionEntry {
        id: "open-sysinfo",
        name: "System Info",
        category: "System",
        caps: None,
        exec: &["redku-shell", "quicksettings"],
    },
    ActionEntry {
        id: "open-toolkit",
        name: "Control Deck",
        category: "System",
        caps: None,
        exec: &["redku-shell", "quicksettings"],
    },
    ActionEntry {
        id: "toggle-caffeine",
        name: "Keep Awake",
        category: "System",
        caps: None,
        exec: &["redku-cmd-caffeine"],
    },
    ActionEntry {
        id: "toggle-game-mode",
        name: "Game Mode",
        category: "System",
        caps: Some("liveConfigEval"),
        exec: &["redku-cmd-game-mode"],
    },
    ActionEntry {
        id: "mirror-displays",
        name: "Mirror Displays",
        category: "System",
        caps: Some("outputMirror"),
        exec: &["redku-monitor", "toggle"],
    },
    ActionEntry {
        id: "pick-wallpaper",
        name: "Wallpaper Picker",
        category: "Appearance",
        caps: None,
        exec: &["redku-shell", "wallpaper"],
    },
    ActionEntry {
        id: "toggle-nightlight",
        name: "Night Light",
        category: "Appearance",
        caps: Some("nightLight"),
        exec: &["redku-cmd-nightlight"],
    },
    ActionEntry {
        id: "screenshot",
        name: "Screenshot",
        category: "Tools",
        caps: None,
        exec: &["redku-cmd-ryoshot"],
    },
    ActionEntry {
        id: "screen-record",
        name: "Screen Record",
        category: "Tools",
        caps: None,
        exec: &["redku-shell", "record"],
    },
    ActionEntry {
        id: "color-picker",
        name: "Color Picker",
        category: "Tools",
        caps: None,
        exec: &["redku-cmd-color-picker"],
    },
    ActionEntry {
        id: "ocr",
        name: "OCR Text Grab",
        category: "Tools",
        caps: None,
        exec: &["redku-cmd-ocr"],
    },
    ActionEntry {
        id: "qr-scan",
        name: "Scan QR Code",
        category: "Tools",
        caps: None,
        exec: &["redku-cmd-qr-scan"],
    },
    ActionEntry {
        id: "google-lens",
        name: "Google Lens",
        category: "Tools",
        caps: None,
        exec: &["redku-cmd-google-lens"],
    },
    ActionEntry {
        id: "media-play-pause",
        name: "Play / Pause",
        category: "Media",
        caps: None,
        exec: &["playerctl", "play-pause"],
    },
    ActionEntry {
        id: "media-next",
        name: "Next Track",
        category: "Media",
        caps: None,
        exec: &["playerctl", "next"],
    },
    ActionEntry {
        id: "media-previous",
        name: "Previous Track",
        category: "Media",
        caps: None,
        exec: &["playerctl", "previous"],
    },
    ActionEntry {
        id: "recognize-music",
        name: "Recognize Music",
        category: "Media",
        caps: None,
        exec: &["redku-cmd-songrec"],
    },
    ActionEntry {
        id: "open-settings",
        name: "Redku Settings",
        category: "Settings",
        caps: None,
        exec: &["sh", "-c", "flock -n -o /tmp/redku-hub.lock qs -c hub"],
    },
    ActionEntry {
        id: "keybind-legend",
        name: "Keybind Reference",
        category: "Settings",
        caps: None,
        exec: &["sh", "-c", "flock -n -o /tmp/redku-keys.lock qs -c keys"],
    },
    ActionEntry {
        id: "reload-shell",
        name: "Reload Shell",
        category: "Settings",
        caps: None,
        exec: &["redku-shell", "reload"],
    },
];

fn calc_row(expr: &str, result: &str) -> LaunchRow {
    LaunchRow {
        title: result.to_string(),
        subtitle: expr.to_string(),
        icon_name: String::new(),
        badge: "Calc".to_string(),
        score: -10,
        kind: LaunchKind::Calc(result.to_string()),
    }
}

fn action_row(entry: &'static ActionEntry) -> LaunchRow {
    LaunchRow {
        title: t(entry.name).to_string(),
        subtitle: entry.category.to_string(),
        icon_name: String::new(),
        badge: entry.category.to_string(),
        score: 0,
        kind: LaunchKind::Action(entry.id),
    }
}

/// The dispatcher merge: prefix routes to one provider, unprefixed
/// fans out across apps (+windows, +calc when numeric), sorted by
/// (score, emission order), window rows hidden when any app row is
/// present, capped at Metrics.maxResults (40).
#[allow(clippy::too_many_arguments)]
fn build_launcher_results(
    query: &str,
    apps: &[DesktopApp],
    hidden: &std::collections::HashSet<String>,
    usage: &HashMap<String, i64>,
    windows: &[WinData],
    special_workspaces: &std::collections::HashSet<String>,
    caps: &HashMap<String, bool>,
    calc_cached: Option<&(String, String)>,
) -> Vec<LaunchRow> {
    const MAX_RESULTS: usize = 40;
    let (route, routed) = route_launcher_query(query);
    match route {
        LaunchRoute::Calc => {
            let expr = routed.trim();
            if expr.is_empty() {
                return Vec::new();
            }
            return match calc_cached {
                Some((cached_expr, result)) if cached_expr == expr && !result.is_empty() => {
                    vec![calc_row(expr, result)]
                }
                _ => Vec::new(),
            };
        }
        LaunchRoute::Actions => {
            let q = routed.trim().to_lowercase();
            let mut rows = Vec::new();
            for entry in ACTION_CATALOG {
                if let Some(cap) = entry.caps {
                    if !caps.get(cap).copied().unwrap_or(false) {
                        continue;
                    }
                }
                if q.is_empty() || fuzzy_best(entry.name, &[entry.category.to_string()], &q) < 99 {
                    rows.push(action_row(entry));
                }
            }
            rows.truncate(MAX_RESULTS);
            return rows;
        }
        LaunchRoute::Fanout => {}
    }

    let mut decorated: Vec<(usize, LaunchRow)> = Vec::new();
    let mut order = 0usize;
    let mut has_app = false;
    for index in rank_apps(apps, hidden, usage, query) {
        let app = &apps[index];
        has_app = true;
        let subtitle = if !app.generic_name.is_empty() {
            app.generic_name.clone()
        } else {
            t(app_category_key(&app.categories)).to_string()
        };
        decorated.push((
            order,
            LaunchRow {
                title: app.name.clone(),
                subtitle,
                icon_name: app.icon_name.clone(),
                badge: "App".to_string(),
                score: 0,
                kind: LaunchKind::App(app.clone()),
            },
        ));
        order += 1;
    }
    if !has_app {
        let q = query.trim().to_lowercase();
        for window in windows {
            if window.id.is_empty() || special_workspaces.contains(&window.workspace) {
                continue;
            }
            let title = if !window.title.is_empty() {
                window.title.clone()
            } else if !window.app_id.is_empty() {
                window.app_id.clone()
            } else {
                t("Window").to_string()
            };
            if !q.is_empty() && fuzzy_best(&title, std::slice::from_ref(&window.app_id), &q) >= 99 {
                continue;
            }
            decorated.push((
                order,
                LaunchRow {
                    title,
                    subtitle: window.app_id.clone(),
                    icon_name: window.app_id.clone(),
                    badge: "Window".to_string(),
                    score: 5,
                    kind: LaunchKind::Window(window.id.clone()),
                },
            ));
            order += 1;
        }
    }
    if looks_numeric(query) {
        let expr = query.trim();
        if let Some((cached_expr, result)) = calc_cached {
            if cached_expr == expr && !result.is_empty() {
                decorated.push((order, calc_row(expr, result)));
            }
        }
    }
    decorated.sort_by(|a, b| a.1.score.cmp(&b.1.score).then_with(|| a.0.cmp(&b.0)));
    decorated.truncate(MAX_RESULTS);
    decorated.into_iter().map(|(_order, row)| row).collect()
}

/// calc.js parseResult: drop a leading "=" or approximate sign.
fn parse_calc_result(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix('=')
        .or_else(|| trimmed.strip_prefix('\u{2248}'))
        .unwrap_or(trimmed)
        .trim();
    (!stripped.is_empty()).then(|| stripped.to_string())
}

fn run_calc(expr: &str) -> Option<String> {
    let out = std::process::Command::new("redku-cmd-calc")
        .arg(expr)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_calc_result(&String::from_utf8_lossy(&out.stdout))
}

fn state_home() -> std::path::PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        std::path::PathBuf::from(xdg)
    } else if let Ok(home) = std::env::var("HOME") {
        std::path::PathBuf::from(home).join(".local/state")
    } else {
        std::path::PathBuf::from(".local/state")
    }
}

fn launcher_usage_path() -> std::path::PathBuf {
    state_home().join("redku/launcher-usage.json")
}

fn parse_usage(text: &str) -> HashMap<String, i64> {
    let mut usage = HashMap::new();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
        for (id, count) in map {
            if let Some(count) = count.as_i64() {
                usage.insert(id, count);
            }
        }
    }
    usage
}

fn load_usage() -> HashMap<String, i64> {
    std::fs::read_to_string(launcher_usage_path())
        .map(|text| parse_usage(&text))
        .unwrap_or_default()
}

/// Frecency.bump: increment and persist the flat {id: count} map.
fn bump_usage(usage: &mut HashMap<String, i64>, id: &str) {
    if id.is_empty() {
        return;
    }
    *usage.entry(id.to_string()).or_insert(0) += 1;
    let path = launcher_usage_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = serde_json::to_string(usage).unwrap_or_else(|_| "{}".to_string());
    let _ = std::fs::write(&path, body);
}

fn launcher_config_path() -> std::path::PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        std::path::PathBuf::from(xdg)
    } else if let Ok(home) = std::env::var("HOME") {
        std::path::PathBuf::from(home).join(".config")
    } else {
        std::path::PathBuf::from(".config")
    }
    .join("redku/launcher.json")
}

fn parse_hidden_apps(text: &str) -> std::collections::HashSet<String> {
    let mut hidden = std::collections::HashSet::new();
    if let Ok(doc) = serde_json::from_str::<Value>(text) {
        if let Some(items) = doc.get("hiddenApps").and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item.as_str() {
                    hidden.insert(id.to_string());
                }
            }
        }
    }
    hidden
}

fn load_hidden_apps() -> std::collections::HashSet<String> {
    std::fs::read_to_string(launcher_config_path())
        .map(|text| parse_hidden_apps(&text))
        .unwrap_or_default()
}

/// Detached spawn with the Quickshell crash handles scrubbed
/// (Spawn.qml semantics), so children never inherit them.
/// Spawns without waiting; returns the child's pid (0 for an empty argv).
fn spawn_detached(argv: &[String], cwd: &str) -> std::io::Result<u32> {
    let Some((program, args)) = argv.split_first() else {
        return Ok(0);
    };
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if !cwd.is_empty() {
        cmd.current_dir(cwd);
    }
    for var in [
        "__QUICKSHELL_CRASH_INFO_FD",
        "__QUICKSHELL_CRASH_DUMP_PID",
        "__QUICKSHELL_CRASH_DUMP_FD",
        "__QUICKSHELL_CRASH_LOG_FD",
        "__QUICKSHELL_CRASH_SIGNAL",
    ] {
        cmd.env_remove(var);
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    // Reap off the UI thread: a dropped Child stays a zombie until
    // shell-ui exits, one per launch.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

/// AppLaunch.run via redku-host app (Spawn.runApp), falling back to a
/// direct spawn when the host helper is unavailable.
fn launch_desktop_app(app: &DesktopApp) {
    let target: Vec<String> = if app.argv.is_empty() {
        vec!["gtk-launch".to_string(), app.id.clone()]
    } else if app.terminal {
        let mut wrapped = vec![
            "redku-app".to_string(),
            "terminal".to_string(),
            "--".to_string(),
        ];
        wrapped.extend(app.argv.iter().cloned());
        wrapped
    } else {
        app.argv.clone()
    };
    let mut hosted = vec!["redku-host".to_string(), "app".to_string()];
    if !app.cwd.is_empty() {
        hosted.push("--cwd".to_string());
        hosted.push(app.cwd.clone());
    }
    if !app.id.is_empty() {
        hosted.push("--label".to_string());
        hosted.push(app.id.clone());
    }
    hosted.push("--".to_string());
    hosted.extend(target.iter().cloned());
    if spawn_detached(&hosted, "").is_err() {
        let _ = spawn_detached(&target, &app.cwd);
    }
}

/// Calc copy action: wl-copy on its own thread (the daemon's
/// clipboard setter path, minus the history bookkeeping).
fn copy_text_detached(text: &str) {
    let text = text.to_string();
    std::thread::spawn(move || {
        use std::io::Write;
        let Ok(mut child) = std::process::Command::new("wl-copy")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            return;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    });
}

/// Window focus after the close lands (Windows.qml focusDelay).
fn focus_window_delayed(address: &str) {
    let address = address.to_string();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let _ = daemon_call_blocking(
            "wm.act",
            &serde_json::json!({"action": "window.focus", "args": [address]}),
        );
    });
}

// ── views ───────────────────────────────────────────────────────────────────

/// Picks the GPUI display matching a daemon output name (by bounds
/// origin — `cx.displays()` order is unstable), falling back to the
/// first display.
fn pick_display(
    displays: &[std::rc::Rc<dyn gpui::PlatformDisplay>],
    outputs: &[(String, f32, f32)],
    preferred_name: &str,
) -> Option<(gpui::DisplayId, Bounds<Pixels>)> {
    let target = outputs
        .iter()
        .find(|(name, _x, _y)| name == preferred_name)
        .map(|(_name, x, y)| (*x, *y));
    let display = displays
        .iter()
        .find(|d| {
            target.is_some_and(|(x, y)| {
                let origin = d.bounds().origin;
                (f32::from(origin.x) - x).abs() < 1.0 && (f32::from(origin.y) - y).abs() < 1.0
            })
        })
        .or_else(|| displays.first())?;
    Some((display.id(), display.bounds()))
}

struct OsdView {
    shared: Rc<RefCell<Shared>>,
    osd_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    wm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    clip_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    clip_ui_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    confirm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    notif_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    settings_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    launcher_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    icon_warm_rx: IconWarmRx,
    power_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    last_popup_rev: u64,
    top: bool,
}

impl OsdView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        osd_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        wm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        clip_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        clip_ui_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        confirm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        notif_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        settings_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        launcher_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        icon_warm_rx: IconWarmRx,
        power_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        wake_hub: WakeHub,
        top: bool,
    ) -> Self {
        // Every view subscribes to the hub fan-out and parks on its
        // own receiver; the only timer is the next state deadline
        // (popup transition, arm/hide instant, or 16 ms animation
        // frame while a fade is in flight). No idle poll.
        let mut wake = wake_hub.subscribe();
        let shared_for_poll = Rc::clone(&shared);
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            use futures::StreamExt;
            let delay = shared_for_poll.borrow().next_deadline(Instant::now());
            let executor = executor.clone();
            let timer = async move {
                match delay {
                    Some(d) => executor.timer(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let timer = Box::pin(timer);
            let next = Box::pin(wake.next());
            match futures::future::select(timer, next).await {
                futures::future::Either::Left((_, _pending)) => {}
                futures::future::Either::Right((item, _pending)) => {
                    if item.is_none() {
                        break;
                    }
                    while wake.try_recv().is_ok() {}
                }
            }
            if this.update(cx, |view, cx| view.poll(cx)).is_err() {
                break;
            }
        })
        .detach();
        OsdView {
            shared,
            osd_rx,
            wm_rx,
            clip_rx,
            clip_ui_rx,
            confirm_rx,
            notif_rx,
            settings_rx,
            launcher_rx,
            icon_warm_rx,
            power_rx,
            last_popup_rev: 0,
            top,
        }
    }

    /// Popup surfaces are separate view entities: a notification frame or a
    /// popup expiry changes the shared model but does not wake them. Notify
    /// every live popup view whenever the model revision advances.
    fn notify_popup_views(&self, cx: &mut Context<Self>) {
        let handles: Vec<gpui::AnyWindowHandle> = self
            .shared
            .borrow()
            .popup_handles
            .iter()
            .flatten()
            .copied()
            .collect();
        for handle in handles {
            let _ = handle.update(cx, |view, _window, cx| {
                cx.notify(view.entity_id());
            });
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        let (
            quit,
            dirty,
            popup_animating,
            popup_settled,
            toggle,
            clip_close,
            launcher_toggle,
            launcher_close,
            confirm,
            chime,
            expire_close,
            power_toggle,
            power_close,
            confirm_close,
        ) = {
            let mut shared = self.shared.borrow_mut();
            let mut drained = false;
            if let Ok(rx) = self.osd_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_osd_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.wm_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_wm_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.clip_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_clipboard_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.clip_ui_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_clipboard_ui_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.confirm_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_confirm_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.notif_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_notifications_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.settings_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_settings_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.launcher_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_launcher_ui_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.power_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        drained = true;
                        shared.apply_power_ui_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.icon_warm_rx.lock() {
                while let Ok((name, path)) = rx.try_recv() {
                    shared.icon_cache.entry(name).or_insert(path);
                    drained = true;
                }
            }
            let osd_was_animating = shared.animation_active();
            let popup_was_animating = popup_animation_active(&shared.popups, now);
            shared.tick(now);
            let toggle = Shared::take_toggle(&mut shared.clip_toggle_count);
            let clip_close = std::mem::take(&mut shared.clip_close_pending);
            let launcher_toggle = Shared::take_toggle(&mut shared.launcher_toggle_count);
            let launcher_close = std::mem::take(&mut shared.launcher_close_pending);
            let power_toggle = Shared::take_toggle(&mut shared.power_toggle_count);
            let power_close = std::mem::take(&mut shared.power_close_pending);
            let confirm_close = std::mem::take(&mut shared.confirm_close_pending);
            let confirm = shared.confirm_pending.take();
            let chime = shared.pending_chime.take();
            let expire_close = std::mem::take(&mut shared.pending_expire_close);
            let popup_animating = popup_animation_active(&shared.popups, now);
            let osd_animating = shared.animation_active();
            let popup_settled = anim_settled(popup_was_animating, popup_animating);
            let osd_settled = anim_settled(osd_was_animating, osd_animating);
            let dirty = drained
                || toggle
                || clip_close
                || launcher_toggle
                || launcher_close
                || power_toggle
                || power_close
                || confirm_close
                || confirm.is_some()
                || chime.is_some()
                || !expire_close.is_empty()
                || osd_animating
                || osd_settled
                || popup_animating;
            (
                shared.quit_requested,
                dirty,
                popup_animating,
                popup_settled,
                toggle,
                clip_close,
                launcher_toggle,
                launcher_close,
                confirm,
                chime,
                expire_close,
                power_toggle,
                power_close,
                confirm_close,
            )
        };
        // View-requested closes land here, where handle.update works
        // (it fails from inside the closing view's own handlers).
        if clip_close {
            self.remove_clip_window(cx);
        }
        if launcher_close {
            self.remove_launcher_window(cx);
        }
        if power_close {
            self.remove_power_window(cx);
        }
        if confirm_close {
            self.remove_confirm_window(cx);
        }
        if toggle {
            self.toggle_clipboard(cx);
        }
        if launcher_toggle {
            self.toggle_launcher(cx);
        }
        if power_toggle {
            self.toggle_power(cx);
        }
        if let Some((action, monitor)) = confirm {
            self.open_confirm(cx, &action, &monitor);
        }
        if let Some(event) = chime {
            spawn_sound(&event);
        }
        for id in expire_close {
            spawn_daemon_call(
                cx,
                "notifications.close",
                serde_json::json!({"id": id, "reason": 1}),
            );
        }
        self.sync_popup_windows(cx);
        let popup_rev = self.shared.borrow().popup_rev;
        // Popup enter/leave motion is paced by this loop's 16 ms deadline
        // (next_deadline), so popup views repaint on the same cadence
        // instead of requesting a frame per vsync.
        if popup_rev != self.last_popup_rev || popup_animating || popup_settled {
            self.last_popup_rev = popup_rev;
            self.notify_popup_views(cx);
        }
        if quit {
            std::process::exit(0);
        }
        if dirty {
            cx.notify();
        }
        dirty
    }

    /// Drops the clipboard window the view asked to close (its own
    /// handlers cannot: handle.update reports "window not found"
    /// from inside the closing view's update).
    fn remove_clip_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.shared.borrow_mut().clip_handle.take();
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
    }

    /// Drops the launcher window (see remove_clip_window).
    fn remove_launcher_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.shared.borrow_mut().launcher_handle.take();
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
    }

    /// Drops the confirm dialog window (see remove_clip_window).
    fn remove_confirm_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.shared.borrow_mut().confirm_handle.take();
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
    }

    /// Drops the power menu window (see remove_clip_window).
    fn remove_power_window(&mut self, cx: &mut Context<Self>) {
        let handle = self.shared.borrow_mut().power_handle.take();
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
    }

    /// Opens the clipboard surface on the focused output, or closes
    /// it when already open (daemon `clipboard` toggle verb).
    fn toggle_clipboard(&mut self, cx: &mut Context<Self>) {
        let (is_open, handle, layout, monitor, focused, outputs) = {
            let shared = self.shared.borrow();
            (
                shared.clip_open,
                shared.clip_handle,
                shared.clip_layout,
                shared.clip_monitor.clone(),
                shared.focused_output.clone(),
                shared.wm_outputs.clone(),
            )
        };
        if is_open {
            if let Some(handle) = handle {
                let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
            }
            let mut shared = self.shared.borrow_mut();
            shared.clip_open = false;
            shared.clip_handle = None;
            return;
        }
        let displays = cx.displays();
        let target = if monitor.is_empty() {
            focused.as_str()
        } else {
            monitor.as_str()
        };
        let Some((display_id, bounds)) = pick_display(&displays, &outputs, target) else {
            return;
        };
        // A view-close may still be in flight; drop its window first
        // so its handle cannot be orphaned by the overwrite below.
        self.remove_clip_window(cx);
        self.shared.borrow_mut().clip_open = true;
        let shared = self.shared.clone();
        let shared_for_handle = self.shared.clone();
        let size = bounds.size;
        let opened = cx.open_window(
            WindowOptions {
                titlebar: None,
                focus: true,
                show: true,
                display_id: Some(display_id),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                kind: WindowKind::LayerShell(LayerShellOptions {
                    namespace: "clipboard".to_string(),
                    layer: Layer::Overlay,
                    anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    // -1: ignore other surfaces' exclusive zones so the
                    // dim backdrop covers the bar strip at the top too.
                    exclusive_zone: Some(px(-1.)),
                    exclusive_edge: None,
                    margin: None,
                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                }),
                app_id: Some("redku-shell-ui".to_string()),
                ..Default::default()
            },
            move |window, cx| {
                // Capture the handle synchronously: in an entity
                // context open_window resolves asynchronously.
                shared_for_handle.borrow_mut().clip_handle = Some(window.window_handle());
                cx.new(|cx| ClipboardView::new(window, cx, shared, size, layout))
            },
        );
        let shared_err = self.shared.clone();
        cx.spawn(async move |_this: gpui::WeakEntity<Self>, cx| {
            if opened.await.is_err() {
                cx.update(|_cx| {
                    shared_err.borrow_mut().clip_open = false;
                });
            }
        })
        .detach();
    }

    /// Opens the launcher on the focused output, or closes it when
    /// already open (daemon `launcher` / `menu app-launcher` verbs
    /// publish the toggle when shell-ui owns the surface).
    fn toggle_launcher(&mut self, cx: &mut Context<Self>) {
        let (is_open, handle, monitor, focused, outputs) = {
            let shared = self.shared.borrow();
            (
                shared.launcher_open,
                shared.launcher_handle,
                shared.launcher_monitor.clone(),
                shared.focused_output.clone(),
                shared.wm_outputs.clone(),
            )
        };
        if is_open {
            if let Some(handle) = handle {
                let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
            }
            let mut shared = self.shared.borrow_mut();
            shared.launcher_open = false;
            shared.launcher_handle = None;
            return;
        }
        let displays = cx.displays();
        let target = if monitor.is_empty() {
            focused.as_str()
        } else {
            monitor.as_str()
        };
        let Some((display_id, bounds)) = pick_display(&displays, &outputs, target) else {
            return;
        };
        self.remove_launcher_window(cx);
        self.shared.borrow_mut().launcher_open = true;
        let shared = self.shared.clone();
        let shared_for_handle = self.shared.clone();
        let size = bounds.size;
        let opened = cx.open_window(
            WindowOptions {
                titlebar: None,
                focus: true,
                show: true,
                display_id: Some(display_id),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                kind: WindowKind::LayerShell(LayerShellOptions {
                    namespace: "launcher".to_string(),
                    layer: Layer::Overlay,
                    anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    // -1: ignore other surfaces' exclusive zones so the
                    // dim backdrop covers the bar strip at the top too.
                    exclusive_zone: Some(px(-1.)),
                    exclusive_edge: None,
                    margin: None,
                    keyboard_interactivity: KeyboardInteractivity::Exclusive,
                }),
                app_id: Some("redku-shell-ui".to_string()),
                ..Default::default()
            },
            move |window, cx| {
                shared_for_handle.borrow_mut().launcher_handle = Some(window.window_handle());
                cx.new(|cx| LauncherView::new(window, cx, shared, size))
            },
        );
        let shared_err = self.shared.clone();
        cx.spawn(async move |_this: gpui::WeakEntity<Self>, cx| {
            if opened.await.is_err() {
                cx.update(|_cx| {
                    let mut shared = shared_err.borrow_mut();
                    if shared.launcher_handle.is_none() {
                        shared.launcher_open = false;
                    }
                });
            }
        })
        .detach();
    }

    /// Opens the power menu on the focused output, or closes it
    /// when already open (daemon `power` verb, Super+Escape via QS).
    fn toggle_power(&mut self, cx: &mut Context<Self>) {
        let (is_open, handle, monitor, focused, outputs) = {
            let shared = self.shared.borrow();
            (
                shared.power_open,
                shared.power_handle,
                shared.power_monitor.clone(),
                shared.focused_output.clone(),
                shared.wm_outputs.clone(),
            )
        };
        if is_open {
            if let Some(handle) = handle {
                let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
            }
            let mut shared = self.shared.borrow_mut();
            shared.power_open = false;
            shared.power_handle = None;
            return;
        }
        let displays = cx.displays();
        let target = if monitor.is_empty() {
            focused.as_str()
        } else {
            monitor.as_str()
        };
        let Some((display_id, bounds)) = pick_display(&displays, &outputs, target) else {
            return;
        };
        self.remove_power_window(cx);
        self.shared.borrow_mut().power_open = true;
        let shared = self.shared.clone();
        let shared_for_handle = self.shared.clone();
        let size = bounds.size;
        let opened = cx.open_window(
            WindowOptions {
                titlebar: None,
                focus: true,
                show: true,
                display_id: Some(display_id),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                kind: WindowKind::LayerShell(LayerShellOptions {
                    namespace: "redku-dialog".to_string(),
                    layer: Layer::Top,
                    anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    // -1: ignore other surfaces' exclusive zones so the
                    // dim backdrop covers the bar strip at the top too.
                    exclusive_zone: Some(px(-1.)),
                    exclusive_edge: None,
                    margin: None,
                    keyboard_interactivity: KeyboardInteractivity::Exclusive,
                }),
                app_id: Some("redku-shell-ui".to_string()),
                ..Default::default()
            },
            move |window, cx| {
                shared_for_handle.borrow_mut().power_handle = Some(window.window_handle());
                cx.new(|cx| PowerMenuView::new(window, cx, shared, size))
            },
        );
        let shared_err = self.shared.clone();
        cx.spawn(async move |_this: gpui::WeakEntity<Self>, cx| {
            if opened.await.is_err() {
                cx.update(|_cx| {
                    let mut shared = shared_err.borrow_mut();
                    if shared.power_handle.is_none() {
                        shared.power_open = false;
                    }
                });
            }
        })
        .detach();
    }

    /// Opens the session-confirm dialog for a daemon request,
    /// replacing any dialog already open (QML askSessionAction
    /// rebinds the same way).
    fn open_confirm(&mut self, cx: &mut Context<Self>, action: &str, monitor: &str) {
        let (already_open, old_handle, focused, outputs) = {
            let shared = self.shared.borrow();
            (
                shared.confirm_open,
                shared.confirm_handle,
                shared.focused_output.clone(),
                shared.wm_outputs.clone(),
            )
        };
        if already_open {
            if let Some(handle) = old_handle {
                let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
            }
            self.shared.borrow_mut().confirm_handle = None;
        }
        let displays = cx.displays();
        let target_name = if monitor.is_empty() {
            focused.as_str()
        } else {
            monitor
        };
        let target_xy = outputs
            .iter()
            .find(|(name, _x, _y)| name == target_name)
            .map(|(_name, x, y)| (*x, *y));
        let display = displays
            .iter()
            .find(|d| {
                target_xy.is_some_and(|(x, y)| {
                    let origin = d.bounds().origin;
                    (f32::from(origin.x) - x).abs() < 1.0 && (f32::from(origin.y) - y).abs() < 1.0
                })
            })
            .or_else(|| displays.first());
        let Some(display) = display else {
            self.shared.borrow_mut().confirm_open = false;
            return;
        };
        let display_id = display.id();
        let bounds = display.bounds();
        self.shared.borrow_mut().confirm_open = true;
        let shared = self.shared.clone();
        let shared_for_handle = self.shared.clone();
        let action_owned = action.to_string();
        let size = bounds.size;
        let opened = cx.open_window(
            WindowOptions {
                titlebar: None,
                focus: true,
                show: true,
                display_id: Some(display_id),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                kind: WindowKind::LayerShell(LayerShellOptions {
                    namespace: "redku-dialog".to_string(),
                    layer: Layer::Top,
                    anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                    // -1: ignore other surfaces' exclusive zones so the
                    // dim backdrop covers the bar strip at the top too.
                    exclusive_zone: Some(px(-1.)),
                    exclusive_edge: None,
                    margin: None,
                    keyboard_interactivity: KeyboardInteractivity::Exclusive,
                }),
                app_id: Some("redku-shell-ui".to_string()),
                ..Default::default()
            },
            move |window, cx| {
                shared_for_handle.borrow_mut().confirm_handle = Some(window.window_handle());
                cx.new(|cx| ConfirmView::new(window, cx, shared, action_owned, size))
            },
        );
        let shared_err = self.shared.clone();
        cx.spawn(async move |_this: gpui::WeakEntity<Self>, cx| {
            if opened.await.is_err() {
                cx.update(|_cx| {
                    let mut shared = shared_err.borrow_mut();
                    if shared.confirm_handle.is_none() {
                        shared.confirm_open = false;
                    }
                });
            }
        })
        .detach();
    }

    /// Opens per-output popup windows when the popup list becomes
    /// non-empty and closes them POPUP_UNMAP_HOLD_MS after it empties
    /// (NotificationPopups unmap hold).
    fn sync_popup_windows(&mut self, cx: &mut Context<Self>) {
        let (has_popups, is_open, empty_since, position, margin) = {
            let shared = self.shared.borrow();
            (
                !shared.popups.is_empty(),
                shared.popup_open,
                shared.notif_empty_since,
                shared.notif_position.clone(),
                shared.notif_margin,
            )
        };
        if has_popups && !is_open {
            let displays = cx.displays();
            let count = displays.len();
            self.shared.borrow_mut().popup_handles = vec![None; count];
            self.shared.borrow_mut().popup_open = true;
            for (index, display) in displays.iter().enumerate() {
                let bounds = display.bounds();
                let options = popup_window_options(Some(display.id()), bounds, &position, margin);
                let shared = self.shared.clone();
                let position_owned = position.clone();
                let size = bounds.size;
                let opened = cx.open_window(options, move |window, cx| {
                    cx.new(|cx| {
                        NotifPopupView::new(window, cx, shared, index, size, position_owned, margin)
                    })
                });
                let shared_err = self.shared.clone();
                let idx = index;
                cx.spawn(async move |_this: gpui::WeakEntity<Self>, cx| {
                    if opened.await.is_err() {
                        cx.update(|_cx| {
                            let mut shared = shared_err.borrow_mut();
                            if let Some(slot) = shared.popup_handles.get_mut(idx) {
                                *slot = None;
                            }
                        });
                    }
                })
                .detach();
            }
        } else if !has_popups && is_open {
            let cooled = empty_since
                .is_some_and(|since| since.elapsed() >= Duration::from_millis(POPUP_UNMAP_HOLD_MS));
            if cooled {
                let handles: Vec<Option<gpui::AnyWindowHandle>> = {
                    let mut shared = self.shared.borrow_mut();
                    shared.popup_open = false;
                    std::mem::take(&mut shared.popup_handles)
                };
                for handle in handles.into_iter().flatten() {
                    let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
                }
            }
        }
    }

    fn render_bottom(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        if prog <= 0.01 {
            return div().size_full().into_any();
        }
        let Some(kind) = shared.flashing else {
            return div().size_full().into_any();
        };
        if kind == OsdKind::Keyboard || kind == OsdKind::Lock {
            return div().size_full().into_any();
        }
        let value = shared.value(kind);
        let max_value = shared.max_value(kind);
        let muted = shared.muted(kind);
        let over = value > 1.005;
        let trough_w = 132.0f32;
        let fill_w = (value.min(1.0) / max_value * trough_w as f64) as f32;
        let over_left = trough_w / max_value as f32;
        let over_w = ((value - 1.0).max(0.0) / max_value * trough_w as f64) as f32;
        let slide = (1.0 - prog) * 18.0;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pb(px(24.0 + slide))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_4()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * prog)))
                    .bg(rgba(with_alpha(SURFACE_BG, 0.92 * prog)))
                    .child(
                        div()
                            .text_size(px(22.))
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(osd_glyph(kind, value, muted)),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(trough_w))
                            .h(px(6.))
                            .rounded_full()
                            .bg(rgba(with_alpha(TRACK, prog)))
                            .child(
                                div()
                                    .absolute()
                                    .left(px(0.))
                                    .top(px(0.))
                                    .h_full()
                                    .w(px(fill_w))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(ACCENT, prog))),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(px(over_left))
                                    .top(px(0.))
                                    .h_full()
                                    .w(px(over_w))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(ERR, prog))),
                            )
                            .child(if max_value > 1.005 {
                                div()
                                    .absolute()
                                    .left(px(over_left - 1.0))
                                    .top(px(-2.))
                                    .w(px(2.))
                                    .h(px(10.))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(TEXT, 0.55 * prog)))
                                    .into_any()
                            } else {
                                div().into_any()
                            }),
                    )
                    .child(
                        div()
                            .w(px(46.))
                            .text_right()
                            .font(bar_style::mono_font(FontWeight::NORMAL))
                            .text_size(px(13.))
                            .text_color(rgba(with_alpha(if over { ERR } else { TEXT }, prog)))
                            .child(format!("{}%", (value * 100.0).round() as i64)),
                    ),
            )
            .into_any()
    }

    fn render_lock_top(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        let slide = (1.0 - prog) * 14.0;
        let glyph = lock_glyph(&shared.lock_key);
        let mut card = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_5()
            .py_3()
            .rounded_xl()
            .border_1()
            .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * prog)))
            .bg(rgba(with_alpha(SURFACE_BG, 0.92 * prog)));
        if !glyph.is_empty() {
            card = card.child(
                div()
                    .text_size(px(16.))
                    .font_family("monospace")
                    .text_color(rgba(with_alpha(TEXT, prog)))
                    .child(glyph),
            );
        }
        card = card.child(
            div()
                .font(bar_style::mono_font(FontWeight::NORMAL))
                .text_size(px(14.))
                .text_color(rgba(with_alpha(TEXT, prog)))
                .child(lock_text(&shared.lock_key, shared.lock_on)),
        );
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_start()
            .pt(px(20.0 + slide))
            .child(card)
            .into_any()
    }

    fn render_top(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        if prog <= 0.01 {
            return div().size_full().into_any();
        }
        let Some(kind) = shared.flashing else {
            return div().size_full().into_any();
        };
        if kind == OsdKind::Lock {
            return self.render_lock_top(shared);
        }
        if kind != OsdKind::Keyboard {
            return div().size_full().into_any();
        }
        let slide = (1.0 - prog) * 14.0;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_start()
            .pt(px(20.0 + slide))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * prog)))
                    .bg(rgba(with_alpha(SURFACE_BG, 0.92 * prog)))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_family("monospace")
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(osd_glyph(OsdKind::Keyboard, 0.0, false)),
                    )
                    .child(
                        div()
                            .font(bar_style::mono_font(FontWeight::NORMAL))
                            .text_size(px(14.))
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(if shared.layout.is_empty() {
                                t("Unknown").to_string()
                            } else {
                                shared.layout.clone()
                            }),
                    ),
            )
            .into_any()
    }
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // Advance time-based state at frame pace. While a fade is in
        // flight the ingress loop wakes every ANIM_PACE_MS (see
        // next_deadline) and notifies, so the fade steps at ~60 Hz on
        // any output instead of once per vsync (540 Hz here).
        self.shared.borrow_mut().tick(Instant::now());
        let shared = self.shared.borrow();
        if self.top {
            self.render_top(&shared)
        } else {
            self.render_bottom(&shared)
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewSpec {
    kind: OsdKind,
    value: f64,
}

/// The lock glyphs OsdFeed names, drawn as text; an unknown key
/// shows no glyph rather than one that describes the wrong key.
fn lock_glyph(key: &str) -> &'static str {
    match key {
        "caps" => "\u{21ea}",
        "num" => "#",
        "scroll" => "\u{2195}",
        "win" => "\u{229e}",
        "fn" => "\u{0192}",
        _ => "",
    }
}

fn lock_text(key: &str, on: bool) -> String {
    match (key, on) {
        ("caps", true) => t("Caps Lock On").to_string(),
        ("caps", false) => t("Caps Lock Off").to_string(),
        ("num", true) => t("Num Lock On").to_string(),
        ("num", false) => t("Num Lock Off").to_string(),
        ("scroll", true) => t("Scroll Lock On").to_string(),
        ("scroll", false) => t("Scroll Lock Off").to_string(),
        ("win", true) => t("Win Lock On").to_string(),
        ("win", false) => t("Win Lock Off").to_string(),
        ("fn", true) => t("Fn Lock On").to_string(),
        ("fn", false) => t("Fn Lock Off").to_string(),
        _ => String::new(),
    }
}

fn parse_preview_args() -> Option<PreviewSpec> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || args[0] != "--preview" {
        return None;
    }
    let kind = match args[1].as_str() {
        "volume" => OsdKind::Volume,
        "mic" => OsdKind::Mic,
        "brightness" => OsdKind::Brightness,
        "keyboard" => OsdKind::Keyboard,
        "lock" => OsdKind::Lock,
        other => {
            eprintln!("redku-shell-ui --preview volume|mic|brightness|keyboard|lock [value]");
            let _ = other;
            std::process::exit(2);
        }
    };
    let value = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(0.45);
    Some(PreviewSpec { kind, value })
}

/// Fire-and-forget daemon sound cue on its own thread (the QML
/// chime execs `redku-shell sound <event>`; the daemon owns the
/// sound prefs and files).
fn spawn_sound(event: &str) {
    let event = event.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let Ok(mut conn) = std::os::unix::net::UnixStream::connect(sock_path()) else {
            return;
        };
        let _ = conn.set_read_timeout(Some(Duration::from_secs(2)));
        if conn
            .write_all(format!("sound {event}\n").as_bytes())
            .is_ok()
        {
            let mut line = String::new();
            let _ = BufReader::new(conn).read_line(&mut line);
        }
    });
}

const POPUP_WIDTH: f32 = 400.0;
const POPUP_INSET: f32 = 16.0;
/// Card width minus the 1px border on each side and p_3 (12px) padding.
const CARD_TEXT_WIDTH: f32 = POPUP_WIDTH - 2.0 - 24.0;

fn popup_anchor(position: &str, margin: f32) -> (Anchor, f32, f32, f32, f32) {
    let inset = POPUP_INSET + margin;
    match position {
        "Left" => (Anchor::TOP | Anchor::LEFT, inset, 0.0, 0.0, inset),
        "Center" => (Anchor::TOP, inset, 0.0, 0.0, 0.0),
        "BottomRight" => (Anchor::BOTTOM | Anchor::RIGHT, 0.0, inset, inset, 0.0),
        _ => (Anchor::TOP | Anchor::RIGHT, inset, inset, 0.0, 0.0),
    }
}

/// The popup surface spans the full available height so GPUI lays cards out
/// at their measured height. No estimate and no window resize: a card can
/// grow, shrink, or expand without ever being clipped by a stale window box.
fn popup_surface_size(display_size: Size<Pixels>, margin: f32) -> Size<Pixels> {
    let vertical = 2.0 * (POPUP_INSET + margin);
    let max_h = (f32::from(display_size.height) - vertical).max(120.0);
    Size::new(px(POPUP_WIDTH), px(max_h))
}

fn popup_window_options(
    display_id: Option<gpui::DisplayId>,
    bounds: Bounds<Pixels>,
    position: &str,
    margin: f32,
) -> WindowOptions {
    let (anchor, margin_top, margin_right, margin_bottom, margin_left) =
        popup_anchor(position, margin);
    WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        display_id,
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: bounds.origin,
            size: popup_surface_size(bounds.size, margin),
        })),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "redku-notifications".to_string(),
            layer: Layer::Overlay,
            anchor,
            exclusive_zone: Some(px(0.)),
            exclusive_edge: None,
            margin: Some((
                px(margin_top),
                px(margin_right),
                px(margin_bottom),
                px(margin_left),
            )),
            keyboard_interactivity: KeyboardInteractivity::None,
        }),
        app_id: Some("redku-shell-ui".to_string()),
        // Layer-shell notification toasts never take keyboard focus, so GPUI
        // treats the window as inactive and throttles frames to its default
        // 30 fps inactive cap unless these are cleared. The surface only
        // exists while toasts are on screen; let the compositor pace frames
        // at the output refresh rate (540 Hz here).
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        ..Default::default()
    }
}

/// Notification card type sizes from `NotificationCard.qml` +
/// services `Theme.qml`: header/body/actions at fontSm (14),
/// summary at fontMd (16) bold — all in `Theme.fontPrimary`.
pub const NOTIF_HEADER_PX: f32 = 14.0;
pub const NOTIF_SUMMARY_PX: f32 = 16.0;
pub const NOTIF_BODY_PX: f32 = 14.0;

/// Exact body overflow check using the same GPUI text shaper, size
/// and family as the card body. A character-count estimate misses
/// proportional fonts, wide glyphs, and unbreakable URLs, so the
/// expand chevron could be hidden on clamped text.
fn body_overflows_with(
    text: &str,
    text_system: &WindowTextSystem,
    base_style: &TextStyle,
    font_family: &str,
) -> bool {
    if text.is_empty() {
        return false;
    }
    let mut style = base_style.clone();
    style.font_family = font_family.into();
    style.font_size = px(NOTIF_BODY_PX).into();
    let run = style.to_run(text.len());
    let Ok(lines) = text_system.shape_text(
        text.to_string().into(),
        px(NOTIF_BODY_PX),
        &[run],
        Some(px(CARD_TEXT_WIDTH)),
        None,
    ) else {
        return true;
    };
    let total: usize = lines
        .iter()
        .map(|line| line.wrap_boundaries.len() + 1)
        .sum();
    total > 2
}

fn body_overflows(text: &str, window: &Window, font_family: &str) -> bool {
    body_overflows_with(
        text,
        window.text_system(),
        &window.text_style(),
        font_family,
    )
}

/// What the card shows for a given expansion state. Pulled out of `card_view`
/// so the growth/collapse decisions are covered by tests without a platform
/// window: overflow or actions reveal the chevron; collapsed overflow clamps
/// to two lines; expanding removes the clamp and reveals the action rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NotificationCardPlan {
    expandable: bool,
    body_clamped: bool,
    actions_visible: bool,
}

fn notification_card_plan(
    has_body: bool,
    overflow: bool,
    action_count: usize,
    expanded: bool,
) -> NotificationCardPlan {
    NotificationCardPlan {
        expandable: action_count > 0 || overflow,
        body_clamped: has_body && overflow && !expanded,
        actions_visible: expanded && action_count > 0,
    }
}

/// Visible card extent as a full-width horizontal strip; `None` when no card
/// intersects the surface (so the whole layer surface stays click-through).
fn popup_input_region<'a>(
    bounds: impl IntoIterator<Item = &'a Bounds<Pixels>>,
    surface_bounds: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let union = bounds
        .into_iter()
        .filter_map(|b| {
            let clipped = b.intersect(&surface_bounds);
            (clipped.size.width > px(0.) && clipped.size.height > px(0.)).then_some(clipped)
        })
        .reduce(|a, b| a.union(&b));
    union.map(|u| {
        Bounds::new(
            point(px(0.), u.origin.y),
            Size::new(px(POPUP_WIDTH), u.size.height),
        )
    })
}

/// Returns true when a previously installed input region had to be cleared.
fn clear_popup_input_region(region: &mut Option<Bounds<Pixels>>) -> bool {
    region.take().is_some()
}

/// GPUI's vendored Wayland backend ignores `WindowOptions.show` when it
/// creates a layer-shell surface and commits it unconditionally, so a warm
/// window configured like the real surface maps fullscreen and can take
/// exclusive keyboard focus for the whole warm-up. Turn every warm surface
/// into a 1x1 transparent Background layer with no keyboard interactivity;
/// `warm_window` also clears its input region.
fn harden_warm_options(mut options: WindowOptions) -> WindowOptions {
    options.show = false;
    options.focus = false;
    if let WindowKind::LayerShell(ref mut layer_options) = options.kind {
        layer_options.layer = Layer::Background;
        layer_options.keyboard_interactivity = KeyboardInteractivity::None;
        layer_options.anchor = Anchor::TOP | Anchor::LEFT;
        layer_options.exclusive_zone = Some(px(0.));
        layer_options.exclusive_edge = None;
        layer_options.margin = None;
    }
    let origin = match options.window_bounds.as_ref() {
        Some(WindowBounds::Windowed(bounds))
        | Some(WindowBounds::Fullscreen(bounds))
        | Some(WindowBounds::Maximized(bounds)) => bounds.origin,
        None => Default::default(),
    };
    options.window_bounds = Some(WindowBounds::Windowed(Bounds {
        origin,
        size: Size::new(px(1.), px(1.)),
    }));
    options
}

/// Builds one inert surface window to pay GPUI's per-process cold-start
/// (pipelines, glyphs, image decode) at startup, then drops it shortly
/// after. `build` mirrors the view constructor the real open path passes
/// to `open_window`.
fn warm_window<V>(
    cx: &mut App,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
) where
    V: Render + 'static,
{
    let options = harden_warm_options(options);
    let slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> = Rc::new(RefCell::new(None));
    let slot2 = slot.clone();
    cx.open_window(options, move |window, cx| {
        window.set_input_region(Some(&[]));
        *slot2.borrow_mut() = Some(window.window_handle());
        cx.new(|cx| build(window, cx))
    })
    .detach_and_log_err(cx);
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(600))
            .await;
        if let Some(handle) = *slot.borrow() {
            cx.update(|cx| {
                let _ = handle.update(cx, |_view, window, _cx| {
                    window.remove_window();
                });
            });
        }
    })
    .detach();
}

mod bar;
mod bar_battery;
mod bar_clock;
mod bar_geom;
mod bar_style;
mod bar_tray;
mod bar_workspaces;

/// Layer-shell margins `(top, right, bottom, left)` placing a
/// segment window at `rect`: the left margin is its x, the margin
/// on its anchored vertical edge its distance from that edge.
fn bar_layer_margins(
    r: bar_geom::SlotRect,
    display_h: f32,
    top: bool,
) -> (Pixels, Pixels, Pixels, Pixels) {
    if top {
        (px(r.y), px(0.0), px(0.0), px(r.x))
    } else {
        (
            px(0.0),
            px(0.0),
            px((display_h - r.y - r.height).max(0.0)),
            px(r.x),
        )
    }
}

/// Offscreen margins for a fullscreen-covered segment: shift the
/// window fully past its anchored edge (negative margin on that
/// edge by height + 16). Desktop compositing is untouched; only the
/// fullscreen case moves.
fn bar_hidden_margins(r: bar_geom::SlotRect, top: bool) -> (Pixels, Pixels, Pixels, Pixels) {
    let off = px(-(r.height + 16.0));
    if top {
        (off, px(0.0), px(0.0), px(r.x))
    } else {
        (px(0.0), px(0.0), off, px(r.x))
    }
}

/// One GPUI bar segment kind (a `redku-bar-*` layer window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarSegment {
    Media,
    Workspaces,
    Clock,
    Tray,
    Battery,
}

impl BarSegment {
    fn rect(self, slots: &bar_geom::BarSlots) -> Option<bar_geom::SlotRect> {
        match self {
            BarSegment::Media => slots.media,
            BarSegment::Workspaces => slots.workspaces,
            BarSegment::Clock => slots.clock,
            BarSegment::Tray => slots.tray,
            BarSegment::Battery => slots.battery,
        }
    }
}

/// A live bar segment window whose placement a `bar-anchors`
/// frame may move. `handle` is filled by the window builder;
/// `applied` is the rect last placed (startup placement first),
/// so unchanged anchors never re-commission the compositor.
struct BarWindowEntry {
    origin: (f32, f32),
    size: (f32, f32),
    top: bool,
    segment: BarSegment,
    handle: Rc<RefCell<Option<gpui::AnyWindowHandle>>>,
    applied: Rc<RefCell<Option<bar_geom::SlotRect>>>,
    /// True while a fullscreen window covers this entry's output:
    /// the segment is parked offscreen by layer margin (the segment
    /// windows ride the overlay layer, above fullscreen windows, so
    /// without this they peek over fullscreen apps).
    hidden: Rc<Cell<bool>>,
}

type BarWindows = Rc<RefCell<Vec<BarWindowEntry>>>;

/// One pending segment move: window, new layer margins, and a
/// resize when the segment's width/height changed.
type BarMove = (
    gpui::AnyWindowHandle,
    (Pixels, Pixels, Pixels, Pixels),
    Option<Size<Pixels>>,
);

/// Subscribe to the daemon `bar-anchors` topic under the bar
/// gate. The gated core takes the predicate explicitly so the
/// gate-off path (no thread, no daemon connection) is testable
/// without mutating the process environment.
fn spawn_bar_anchors_gated(enabled: bool, wake: &WakeHub) -> Option<mpsc::Receiver<Value>> {
    if !enabled {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("bar-anchors", tx, Some(wake.clone()));
    Some(rx)
}

/// Apply one `bar-anchors` frame: for each segment window whose
/// current display matches a screen in the frame, move/resize
/// the layer window to its live QML rect. Segments absent from
/// the frame keep their current placement.
/// Fold one wm frame into the output-name -> origin map and return
/// the set of outputs with an active fullscreen workspace, when the
/// frame carried workspaces. Partial frames (outputs only) update
/// the map and return None.
fn fullscreen_outputs_from_frame(
    frame: &Value,
    outputs: &mut std::collections::HashMap<String, (f32, f32)>,
) -> Option<std::collections::HashSet<String>> {
    if let Some(list) = frame.get("outputs").and_then(Value::as_array) {
        outputs.clear();
        for output in list {
            let (Some(name), Some(x), Some(y)) = (
                output.get("name").and_then(Value::as_str),
                output.get("x").and_then(Value::as_f64),
                output.get("y").and_then(Value::as_f64),
            ) else {
                continue;
            };
            outputs.insert(name.to_string(), (x as f32, y as f32));
        }
    }
    let workspaces = frame.get("workspaces").and_then(Value::as_array)?;
    Some(
        workspaces
            .iter()
            .filter(|ws| {
                ws.get("fullscreen").and_then(Value::as_bool) == Some(true)
                    && ws.get("active").and_then(Value::as_bool) == Some(true)
            })
            .filter_map(|ws| ws.get("output").and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
    )
}

/// Park or restore every segment window whose output's fullscreen
/// state flipped: hidden segments shift offscreen by layer margin,
/// visible ones move back to their applied rect's margins.
fn apply_bar_fullscreen(
    windows: &BarWindows,
    fullscreen: &std::collections::HashSet<String>,
    outputs: &std::collections::HashMap<String, (f32, f32)>,
    cx: &mut gpui::AsyncApp,
) {
    let mut moves: Vec<BarMove> = Vec::new();
    {
        let windows = windows.borrow();
        for entry in windows.iter() {
            let hidden_now = outputs
                .iter()
                .any(|(name, origin)| *origin == entry.origin && fullscreen.contains(name));
            if hidden_now == entry.hidden.get() {
                continue;
            }
            let (Some(&rect), Some(handle)) =
                (entry.applied.borrow().as_ref(), *entry.handle.borrow())
            else {
                continue;
            };
            entry.hidden.set(hidden_now);
            let margin = if hidden_now {
                bar_hidden_margins(rect, entry.top)
            } else {
                bar_layer_margins(rect, entry.size.1, entry.top)
            };
            moves.push((handle, margin, None));
        }
    }
    if moves.is_empty() {
        return;
    }
    cx.update(|app| {
        for (handle, margin, _size) in moves {
            let _ = handle.update(app, |_view, window: &mut Window, _cx| {
                window.set_layer_margin(margin);
            });
        }
    });
}

fn apply_bar_anchors(windows: &BarWindows, frame: &Value, cx: &mut gpui::AsyncApp) {
    let mut moves: Vec<BarMove> = Vec::new();
    {
        let windows = windows.borrow();
        for entry in windows.iter() {
            let Some(slots) = bar_geom::anchors_slots(frame, entry.origin, entry.size) else {
                continue;
            };
            let Some(rect) = entry.segment.rect(&slots) else {
                continue;
            };
            if entry.applied.borrow().as_ref() == Some(&rect) {
                continue;
            }
            // A window whose builder has not run yet keeps its
            // rect unapplied, so the next frame retries the move.
            let Some(handle) = *entry.handle.borrow() else {
                continue;
            };
            let old = entry.applied.borrow().to_owned();
            *entry.applied.borrow_mut() = Some(rect);
            let top = bar_geom::anchors_top(frame, entry.origin, entry.size).unwrap_or(entry.top);
            let resize = match old {
                Some(o) if o.width == rect.width && o.height == rect.height => None,
                _ => Some(Size::new(px(rect.width), px(rect.height))),
            };
            let margin = if entry.hidden.get() {
                bar_hidden_margins(rect, top)
            } else {
                bar_layer_margins(rect, entry.size.1, top)
            };
            moves.push((handle, margin, resize));
        }
    }
    if moves.is_empty() {
        return;
    }
    cx.update(|app| {
        for (handle, margin, size) in moves {
            let _ = handle.update(app, |_view, window: &mut Window, _cx| {
                window.set_layer_margin(margin);
                if let Some(size) = size {
                    window.resize(size);
                }
            });
        }
    });
}

/// Placement for one GPUI bar segment window. With a computed slot
/// rect the window overlays the strip the QML bar reserves
/// (exclusive zone -1 ignores the QML exclusive zone instead of
/// being pushed below it, overlay layer sits above the QML bar);
/// without one (compact shell or no settings snapshot) the legacy
/// top-left placement is kept.
fn bar_segment_placement(
    rect: Option<bar_geom::SlotRect>,
    display_w: f32,
    display_h: f32,
    top: bool,
    legacy_size: (f32, f32),
    legacy_x: f32,
) -> (
    f32,
    f32,
    Layer,
    Anchor,
    Pixels,
    (Pixels, Pixels, Pixels, Pixels),
) {
    match rect {
        Some(r) => {
            let anchor = if top {
                Anchor::TOP | Anchor::LEFT
            } else {
                Anchor::BOTTOM | Anchor::LEFT
            };
            (
                r.width.min(display_w),
                r.height,
                Layer::Overlay,
                anchor,
                px(-1.0),
                bar_layer_margins(r, display_h, top),
            )
        }
        None => (
            legacy_size.0,
            legacy_size.1,
            Layer::Top,
            Anchor::TOP | Anchor::LEFT,
            px(0.0),
            (px(0.0), px(0.0), px(0.0), px(legacy_x)),
        ),
    }
}

fn main() {
    let preview = parse_preview_args();
    let shared = Rc::new(RefCell::new(Shared::default()));
    // One wake hub per process: a topic frame fans a token out to every
    // OsdView's receiver, so keypresses reach each poll loop immediately
    // instead of waiting for an idle timer (and secondary displays get
    // wake tokens too, not just the first view).
    let wake_hub = WakeHub::new();
    shared.borrow_mut().poll_wake = Some(wake_hub.clone());
    let subscribe =
        |topic: &str, tx: mpsc::Sender<Value>| spawn_subscribe(topic, tx, Some(wake_hub.clone()));
    // Start every subscription before the blocking settings snapshot and
    // date lookup so a keypress during startup has a live subscriber; the
    // daemon also holds a pre-subscribe press, so either order is safe.
    let (osd_tx, osd_rx) = mpsc::channel::<Value>();
    let (wm_tx, wm_rx) = mpsc::channel::<Value>();
    let (clip_tx, clip_rx) = mpsc::channel::<Value>();
    let (clip_ui_tx, clip_ui_rx) = mpsc::channel::<Value>();
    subscribe("osd", osd_tx);
    subscribe("wm", wm_tx);
    subscribe("clipboard", clip_tx);
    subscribe("clipboard-ui", clip_ui_tx);
    let (notif_tx, notif_rx) = mpsc::channel::<Value>();
    let (settings_tx, settings_rx) = mpsc::channel::<Value>();
    // Only the daemon notification server publishes this topic; subscribing
    // when QML owns notifications would retry an unknown topic forever.
    if std::env::var("REDKU_SHELL_UI_NOTIFICATIONS").as_deref() == Ok("1") {
        subscribe("notifications", notif_tx);
    }
    subscribe("settings", settings_tx);
    let (confirm_tx, confirm_rx) = mpsc::channel::<Value>();
    subscribe("confirm-ui", confirm_tx);
    let (launcher_tx, launcher_rx) = mpsc::channel::<Value>();
    subscribe("launcher-ui", launcher_tx);
    let (power_tx, power_rx) = mpsc::channel::<Value>();
    subscribe("power-ui", power_tx);
    // Bar media segment (slice 1): subscriptions only under
    // REDKU_SHELL_UI_BAR=1 (daemon-set iff its bar_enabled gate
    // holds); gate off => no threads, no bar-media subscriber.
    let (bar_music_rx, bar_media_rx, bar_media_settings_rx) =
        bar::spawn_bar_subscriptions(&wake_hub);
    // Bar slice (a): workspaces + clock subscriptions, same gate.
    let (bar_ws_wm_rx, bar_ws_settings_rx) =
        bar_workspaces::spawn_workspaces_subscriptions(&wake_hub);
    let bar_clock_settings_rx = bar_clock::spawn_clock_settings_subscription(&wake_hub);
    // Bar slices (a-tray)/(c-battery): tray + battery subscriptions,
    // same gate.
    let (bar_tray_rx, bar_tray_settings_rx) = bar_tray::spawn_tray_subscription(&wake_hub);
    let (bar_battery_rx, bar_battery_settings_rx) =
        bar_battery::spawn_battery_subscription(&wake_hub);
    // Live QML bar geometry: moves the segment windows when the
    // QML layout reflows (same gate; no thread when off).
    let bar_anchors_rx = spawn_bar_anchors_gated(bar::bar_enabled(), &wake_hub);
    // One settings snapshot reused below (was two socket roundtrips,
    // each with a 600 ms blocking read before the event loop starts).
    let settings_snapshot = snapshot_first_frame("settings");
    if let Some(settings) = &settings_snapshot {
        let boost = settings
            .get("qsbar")
            .and_then(|v| v.get("audioBoost"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut state = shared.borrow_mut();
        state.audio_boost = boost;
        state.apply_settings_frame(settings);
        state.clock_24h = settings
            .get("general")
            .and_then(|v| v.get("clock_format_24_h"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }
    if let Ok(out) = std::process::Command::new("date")
        .arg("+%z")
        .stdin(std::process::Stdio::null())
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        shared.borrow_mut().tz_offset_secs = parse_tz_offset(&text);
    }
    // Bar slot geometry from the same settings snapshot (the QML
    // bar's layout document and tokens). Gate off or no snapshot:
    // the bar windows below fall back to their legacy placement and
    // are never created without the gate anyway.
    let bar_geom_settings = if bar::bar_enabled() {
        settings_snapshot.as_ref().map(|settings| {
            let epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let state = shared.borrow();
            bar_geom::settings_from_frame(settings, epoch, state.tz_offset_secs, state.clock_24h)
        })
    } else {
        None
    };
    // Pre-resolve the icons the empty-query ranking shows first, so
    // the first launcher open never pays resolution cost.
    let (warm_tx, warm_rx) = mpsc::channel::<(String, Option<std::path::PathBuf>)>();
    let wake_hub_warm = wake_hub.clone();
    std::thread::spawn(move || {
        let apps = load_desktop_apps();
        let usage = load_usage();
        let hidden = std::collections::HashSet::new();
        let dirs = default_icon_dirs();
        let mut seen = std::collections::HashSet::new();
        for index in rank_apps(&apps, &hidden, &usage, "").into_iter().take(64) {
            let name = &apps[index].icon_name;
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            if warm_tx
                .send((name.clone(), icon_path_for(name, &dirs)))
                .is_err()
            {
                break;
            }
            wake_hub_warm.notify();
        }
    });
    let osd_rx = Rc::new(std::sync::Mutex::new(osd_rx));
    let wm_rx = Rc::new(std::sync::Mutex::new(wm_rx));
    let clip_rx = Rc::new(std::sync::Mutex::new(clip_rx));
    let clip_ui_rx = Rc::new(std::sync::Mutex::new(clip_ui_rx));
    let notif_rx = Rc::new(std::sync::Mutex::new(notif_rx));
    let settings_rx = Rc::new(std::sync::Mutex::new(settings_rx));
    let confirm_rx = Rc::new(std::sync::Mutex::new(confirm_rx));
    let launcher_rx = Rc::new(std::sync::Mutex::new(launcher_rx));
    let power_rx = Rc::new(std::sync::Mutex::new(power_rx));
    let bar_music_rx = Rc::new(std::sync::Mutex::new(bar_music_rx));
    let bar_media_settings_rx = Rc::new(std::sync::Mutex::new(bar_media_settings_rx));
    let bar_media_rx: Option<Rc<std::sync::Mutex<mpsc::Receiver<Value>>>> =
        bar_media_rx.map(|rx| Rc::new(std::sync::Mutex::new(rx)));
    let bar_anchors_rx: Option<Rc<std::sync::Mutex<mpsc::Receiver<Value>>>> =
        bar_anchors_rx.map(|rx| Rc::new(std::sync::Mutex::new(rx)));
    let bar_windows: BarWindows = Rc::new(RefCell::new(Vec::new()));
    let bar_state: bar::BarState = Rc::new(RefCell::new(bar::BarMediaState::new()));
    let bar_ws_wm_rx = Rc::new(std::sync::Mutex::new(bar_ws_wm_rx));
    let bar_ws_settings_rx = Rc::new(std::sync::Mutex::new(bar_ws_settings_rx));
    let bar_clock_settings_rx = Rc::new(std::sync::Mutex::new(bar_clock_settings_rx));
    let bar_ws_state: bar_workspaces::BarWorkspacesShared =
        Rc::new(RefCell::new(bar_workspaces::BarWorkspacesState::new()));
    let bar_clock_state: bar_clock::BarClockShared = Rc::new(RefCell::new(
        bar_clock::BarClockState::new(shared.borrow().tz_offset_secs),
    ));
    let bar_tray_rx = Rc::new(std::sync::Mutex::new(bar_tray_rx));
    let bar_tray_settings_rx = Rc::new(std::sync::Mutex::new(bar_tray_settings_rx));
    let bar_battery_rx = Rc::new(std::sync::Mutex::new(bar_battery_rx));
    let bar_battery_settings_rx = Rc::new(std::sync::Mutex::new(bar_battery_settings_rx));
    let bar_tray_state: bar_tray::BarTrayShared =
        Rc::new(RefCell::new(bar_tray::BarTrayState::new()));
    let bar_battery_state: bar_battery::BarBatteryShared =
        Rc::new(RefCell::new(bar_battery::BarBatteryState::new()));
    let icon_warm_rx = Rc::new(std::sync::Mutex::new(warm_rx));
    if let Some(settings) = &settings_snapshot {
        if let Some(clip) = settings.get("clipboard") {
            shared.borrow_mut().clip_layout = parse_clip_layout(clip);
        }
    }
    let preview_flag = preview.is_some();
    application().run(move |cx: &mut App| {
        cx.bind_keys([
            KeyBinding::new("backspace", redku_text_field::Backspace, None),
            KeyBinding::new("delete", redku_text_field::Delete, None),
            KeyBinding::new("left", redku_text_field::Left, None),
            KeyBinding::new("right", redku_text_field::Right, None),
            KeyBinding::new("home", redku_text_field::Home, None),
            KeyBinding::new("end", redku_text_field::End, None),
            KeyBinding::new("ctrl-a", redku_text_field::SelectAll, None),
            KeyBinding::new("cmd-a", redku_text_field::SelectAll, None),
            KeyBinding::new("enter", redku_text_field::Submit, None),
        ]);
        let displays = cx.displays();
        let mut opened = 0usize;
        for display in &displays {
            let display_id = display.id();
            let bounds = display.bounds();
            for top in [false, true] {
                let (namespace, anchor, margin, size) = if top {
                    (
                        "redku-keyboard-osd",
                        Anchor::TOP,
                        (px(0.), px(0.), px(0.), px(0.)),
                        Size::new(px(320.), px(96.)),
                    )
                } else {
                    (
                        "redku-osd",
                        Anchor::BOTTOM,
                        (px(0.), px(0.), px(0.), px(0.)),
                        Size::new(px(320.), px(128.)),
                    )
                };
                let shared = shared.clone();
                let osd_rx = osd_rx.clone();
                let wm_rx = wm_rx.clone();
                let clip_rx = clip_rx.clone();
                let clip_ui_rx = clip_ui_rx.clone();
                let confirm_rx = confirm_rx.clone();
                let notif_rx = notif_rx.clone();
                let settings_rx = settings_rx.clone();
                let launcher_rx = launcher_rx.clone();
                let icon_warm_rx = icon_warm_rx.clone();
                let power_rx = power_rx.clone();
                let wake_hub = wake_hub.clone();
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size,
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: namespace.to_string(),
                            layer: Layer::Overlay,
                            anchor,
                            exclusive_zone: Some(px(0.)),
                            exclusive_edge: None,
                            margin: Some(margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        // Display-only surface: never claim its rect as an
                        // input region, or clicks (e.g. a fullscreen
                        // video seek bar at the bottom centre) are eaten
                        // by this invisible always-mapped window.
                        window.set_input_region(Some(&[]));
                        cx.new(|cx| {
                            OsdView::new(
                                cx,
                                shared,
                                osd_rx,
                                wm_rx,
                                clip_rx,
                                clip_ui_rx,
                                confirm_rx,
                                notif_rx,
                                settings_rx,
                                launcher_rx,
                                icon_warm_rx,
                                power_rx,
                                wake_hub,
                                top,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                opened += 1;
            }
        }
        // Bar media segment window (slice 1): one strip per output
        // at the computed QML media slot (bar_geom), sized from
        // display bounds (GPUI caveat: an L+R-anchored surface
        // keeps the explicit width, so size from bounds, never
        // index), created only under REDKU_SHELL_UI_BAR=1. The QML
        // bar keeps reserving its exclusive zone; this window
        // overlays the strip (zone -1, overlay layer) instead of
        // being pushed below it.
        if bar::bar_enabled() {
            for display in &displays {
                let display_id = display.id();
                let bounds = display.bounds();
                let display_w = f32::from(bounds.size.width);
                let display_h = f32::from(bounds.size.height);
                let slots = bar_geom_settings
                    .as_ref()
                    .and_then(|g| bar_geom::slot_rects(display_w, display_h, g));
                let top_edge = bar_geom_settings.as_ref().map(|g| g.top).unwrap_or(true);
                let (width, height, layer, anchor, exclusive_zone, margin) = bar_segment_placement(
                    slots.as_ref().and_then(|s| s.media),
                    display_w,
                    display_h,
                    top_edge,
                    (display_w.min(480.0), 28.0),
                    0.0,
                );
                let state = bar_state.clone();
                let music_rx = bar_music_rx.clone();
                let media_rx = bar_media_rx.clone();
                let media_settings_rx = bar_media_settings_rx.clone();
                let wake_hub = wake_hub.clone();
                let handle_slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> =
                    Rc::new(RefCell::new(None));
                let win_handle = handle_slot.clone();
                let applied: Rc<RefCell<Option<bar_geom::SlotRect>>> =
                    Rc::new(RefCell::new(slots.as_ref().and_then(|s| s.media)));
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(width), px(height)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-bar-media".to_string(),
                            layer,
                            anchor,
                            exclusive_zone: Some(exclusive_zone),
                            exclusive_edge: None,
                            margin: Some(margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        *win_handle.borrow_mut() = Some(window.window_handle());
                        // Start click-through; the view installs its
                        // widget rect as the input region on first render.
                        window.set_input_region(Some(&[]));
                        cx.new(|cx| {
                            bar::BarMediaView::new(
                                cx,
                                state,
                                music_rx,
                                media_rx,
                                media_settings_rx,
                                wake_hub,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                bar_windows.borrow_mut().push(BarWindowEntry {
                    origin: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    size: (display_w, display_h),
                    top: top_edge,
                    segment: BarSegment::Media,
                    handle: handle_slot,
                    applied,
                    hidden: Rc::new(Cell::new(false)),
                });
            }
        }
        // Bar slice (a): workspaces (left row, past the launcher slot)
        // and clock (inside the QML G8 centre group) windows, one set
        // per output under the same single gate, at the computed
        // slot rects (bar_geom). Sizes derive from display bounds
        // (matched by geometry, never by cx.displays() index). The
        // QML bar keeps reserving the strip; these windows overlay
        // it (zone -1, overlay layer).
        if bar::bar_enabled() {
            for display in &displays {
                let display_id = display.id();
                let bounds = display.bounds();
                let display_w = f32::from(bounds.size.width);
                let display_h = f32::from(bounds.size.height);
                let slots = bar_geom_settings
                    .as_ref()
                    .and_then(|g| bar_geom::slot_rects(display_w, display_h, g));
                let top_edge = bar_geom_settings.as_ref().map(|g| g.top).unwrap_or(true);
                let diag_bounds = (
                    f32::from(bounds.origin.x) as i64,
                    f32::from(bounds.origin.y) as i64,
                    f32::from(bounds.size.width) as i64,
                    f32::from(bounds.size.height) as i64,
                );
                let ws_state = bar_ws_state.clone();
                let ws_wm_rx = bar_ws_wm_rx.clone();
                let ws_settings_rx = bar_ws_settings_rx.clone();
                let ws_wake = wake_hub.clone();
                let (ws_width, ws_height, ws_layer, ws_anchor, ws_zone, ws_margin) =
                    bar_segment_placement(
                        slots.as_ref().and_then(|s| s.workspaces),
                        display_w,
                        display_h,
                        top_edge,
                        (
                            display_w.min(
                                bar_workspaces::pill_row_width(10)
                                    + bar_workspaces::WORKSPACE_LEFT_INSET_PX,
                            ),
                            bar_workspaces::BAR_ROW_H,
                        ),
                        bar_workspaces::WORKSPACE_LEFT_INSET_PX,
                    );
                let handle_slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> =
                    Rc::new(RefCell::new(None));
                let win_handle = handle_slot.clone();
                let applied: Rc<RefCell<Option<bar_geom::SlotRect>>> =
                    Rc::new(RefCell::new(slots.as_ref().and_then(|s| s.workspaces)));
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(ws_width), px(ws_height)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-bar-workspaces".to_string(),
                            layer: ws_layer,
                            anchor: ws_anchor,
                            exclusive_zone: Some(ws_zone),
                            exclusive_edge: None,
                            margin: Some(ws_margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        *win_handle.borrow_mut() = Some(window.window_handle());
                        cx.new(|cx| {
                            bar_workspaces::BarWorkspacesView::new(
                                cx,
                                ws_state,
                                ws_wm_rx,
                                ws_settings_rx,
                                ws_wake,
                                diag_bounds,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                bar_windows.borrow_mut().push(BarWindowEntry {
                    origin: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    size: (display_w, display_h),
                    top: top_edge,
                    segment: BarSegment::Workspaces,
                    handle: handle_slot,
                    applied,
                    hidden: Rc::new(Cell::new(false)),
                });
                let clock_state = bar_clock_state.clone();
                let clock_settings_rx = bar_clock_settings_rx.clone();
                let clock_wake = wake_hub.clone();
                let clock_w = 110.0f32.min(display_w);
                let clock_left = ((display_w - clock_w) / 2.0).max(0.0);
                let (clock_w, clock_h, clock_layer, clock_anchor, clock_zone, clock_margin) =
                    bar_segment_placement(
                        slots.as_ref().and_then(|s| s.clock),
                        display_w,
                        display_h,
                        top_edge,
                        (clock_w, 28.0),
                        clock_left,
                    );
                let handle_slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> =
                    Rc::new(RefCell::new(None));
                let win_handle = handle_slot.clone();
                let applied: Rc<RefCell<Option<bar_geom::SlotRect>>> =
                    Rc::new(RefCell::new(slots.as_ref().and_then(|s| s.clock)));
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(clock_w), px(clock_h)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-bar-clock".to_string(),
                            layer: clock_layer,
                            anchor: clock_anchor,
                            exclusive_zone: Some(clock_zone),
                            exclusive_edge: None,
                            margin: Some(clock_margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        *win_handle.borrow_mut() = Some(window.window_handle());
                        cx.new(|cx| {
                            bar_clock::BarClockView::new(
                                cx,
                                clock_state,
                                clock_settings_rx,
                                clock_wake,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                bar_windows.borrow_mut().push(BarWindowEntry {
                    origin: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    size: (display_w, display_h),
                    top: top_edge,
                    segment: BarSegment::Clock,
                    handle: handle_slot,
                    applied,
                    hidden: Rc::new(Cell::new(false)),
                });
            }
        }
        // Bar slices (a-tray)/(c-battery): tray cell row inside the
        // G3 status slot and the battery percentage cell left of
        // it, one set per output under the same single gate at the
        // computed slot rects (bar_geom). The tray window takes
        // clicks (its view sets the input region to the rendered
        // row); the battery window stays display-only.
        if bar::bar_enabled() {
            for display in &displays {
                let display_id = display.id();
                let bounds = display.bounds();
                let display_w = f32::from(bounds.size.width);
                let display_h = f32::from(bounds.size.height);
                let slots = bar_geom_settings
                    .as_ref()
                    .and_then(|g| bar_geom::slot_rects(display_w, display_h, g));
                let top_edge = bar_geom_settings.as_ref().map(|g| g.top).unwrap_or(true);
                let tray_state = bar_tray_state.clone();
                let tray_rx = bar_tray_rx.clone();
                let tray_settings_rx = bar_tray_settings_rx.clone();
                let tray_wake = wake_hub.clone();
                let (tray_w, tray_h, tray_layer, tray_anchor, tray_zone, tray_margin) =
                    bar_segment_placement(
                        slots.as_ref().and_then(|s| s.tray),
                        display_w,
                        display_h,
                        top_edge,
                        (88.0f32.min(display_w), 28.0),
                        (display_w - 120.0).max(0.0),
                    );
                let handle_slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> =
                    Rc::new(RefCell::new(None));
                let win_handle = handle_slot.clone();
                let applied: Rc<RefCell<Option<bar_geom::SlotRect>>> =
                    Rc::new(RefCell::new(slots.as_ref().and_then(|s| s.tray)));
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(tray_w), px(tray_h)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-bar-tray".to_string(),
                            layer: tray_layer,
                            anchor: tray_anchor,
                            exclusive_zone: Some(tray_zone),
                            exclusive_edge: None,
                            margin: Some(tray_margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        *win_handle.borrow_mut() = Some(window.window_handle());
                        cx.new(|cx| {
                            bar_tray::BarTrayView::new(
                                cx,
                                tray_state,
                                tray_rx,
                                tray_settings_rx,
                                tray_wake,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                bar_windows.borrow_mut().push(BarWindowEntry {
                    origin: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    size: (display_w, display_h),
                    top: top_edge,
                    segment: BarSegment::Tray,
                    handle: handle_slot,
                    applied,
                    hidden: Rc::new(Cell::new(false)),
                });
                let battery_state = bar_battery_state.clone();
                let battery_rx = bar_battery_rx.clone();
                let battery_settings_rx = bar_battery_settings_rx.clone();
                let battery_wake = wake_hub.clone();
                let (bat_w, bat_h, bat_layer, bat_anchor, bat_zone, bat_margin) =
                    bar_segment_placement(
                        slots.as_ref().and_then(|s| s.battery),
                        display_w,
                        display_h,
                        top_edge,
                        (36.0f32.min(display_w), 28.0),
                        (display_w - 200.0).max(0.0),
                    );
                let handle_slot: Rc<RefCell<Option<gpui::AnyWindowHandle>>> =
                    Rc::new(RefCell::new(None));
                let win_handle = handle_slot.clone();
                let applied: Rc<RefCell<Option<bar_geom::SlotRect>>> =
                    Rc::new(RefCell::new(slots.as_ref().and_then(|s| s.battery)));
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(bat_w), px(bat_h)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-bar-battery".to_string(),
                            layer: bat_layer,
                            anchor: bat_anchor,
                            exclusive_zone: Some(bat_zone),
                            exclusive_edge: None,
                            margin: Some(bat_margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        *win_handle.borrow_mut() = Some(window.window_handle());
                        // Display-only surface: never claim its rect
                        // as an input region (media segment rule).
                        window.set_input_region(Some(&[]));
                        cx.new(|cx| {
                            bar_battery::BarBatteryView::new(
                                cx,
                                battery_state,
                                battery_rx,
                                battery_settings_rx,
                                battery_wake,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                bar_windows.borrow_mut().push(BarWindowEntry {
                    origin: (f32::from(bounds.origin.x), f32::from(bounds.origin.y)),
                    size: (display_w, display_h),
                    top: top_edge,
                    segment: BarSegment::Battery,
                    handle: handle_slot,
                    applied,
                    hidden: Rc::new(Cell::new(false)),
                });
            }
        }
        // Live geometry sync: the QML bar publishes its slot
        // rects through the daemon whenever its layout reflows;
        // move the segment windows to match (tray follows bell).
        if let Some(rx) = &bar_anchors_rx {
            let windows = bar_windows.clone();
            let rx = rx.clone();
            let mut wake = wake_hub.subscribe();
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while wake.next().await.is_some() {
                    while wake.try_recv().is_ok() {}
                    let mut frames = Vec::new();
                    if let Ok(rx) = rx.lock() {
                        while let Ok(frame) = rx.try_recv() {
                            if frame != Value::Null {
                                frames.push(frame);
                            }
                        }
                    }
                    for frame in &frames {
                        apply_bar_anchors(&windows, frame, cx);
                    }
                }
            })
            .detach();
        }
        // Fullscreen cover: the segment windows ride the overlay
        // layer (above the QML bar they mirror), which also puts
        // them above fullscreen windows. Park each output's segments
        // offscreen while a fullscreen window is active there.
        if bar::bar_enabled() {
            let (fs_tx, fs_rx) = mpsc::channel::<Value>();
            let fs_rx = Rc::new(std::sync::Mutex::new(fs_rx));
            spawn_subscribe("wm", fs_tx, Some(wake_hub.clone()));
            let windows = bar_windows.clone();
            let mut wake = wake_hub.subscribe();
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                let mut outputs: std::collections::HashMap<String, (f32, f32)> =
                    std::collections::HashMap::new();
                let mut fullscreen: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                while wake.next().await.is_some() {
                    while wake.try_recv().is_ok() {}
                    let mut frames = Vec::new();
                    if let Ok(rx) = fs_rx.lock() {
                        while let Ok(frame) = rx.try_recv() {
                            if frame != Value::Null {
                                frames.push(frame);
                            }
                        }
                    }
                    let mut changed = false;
                    for frame in &frames {
                        if let Some(set) = fullscreen_outputs_from_frame(frame, &mut outputs) {
                            if set != fullscreen {
                                fullscreen = set;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        apply_bar_fullscreen(&windows, &fullscreen, &outputs, cx);
                    }
                }
            })
            .detach();
        }
        // Warm-up: the first focused-surface window in a fresh
        // process pays ~100 ms of pipeline/glyph/image cold-start.
        // Build (never show) one hidden window per dynamic surface
        // at startup and drop each shortly after, so every first
        // real open is instant.
        if let Some(display) = displays.first() {
            let bounds = display.bounds();
            let display_id = display.id();
            let warm_size = bounds.size;
            let full_options = |namespace: &str,
                                layer: Layer,
                                interactivity: KeyboardInteractivity|
             -> WindowOptions {
                WindowOptions {
                    titlebar: None,
                    display_id: Some(display_id),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Transparent,
                    kind: WindowKind::LayerShell(LayerShellOptions {
                        namespace: namespace.to_string(),
                        layer,
                        anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                        // -1: ignore other surfaces' exclusive zones so the
                        // dim backdrop covers the bar strip at the top too.
                        exclusive_zone: Some(px(-1.)),
                        exclusive_edge: None,
                        margin: None,
                        keyboard_interactivity: interactivity,
                    }),
                    app_id: Some("redku-shell-ui".to_string()),
                    ..Default::default()
                }
            };
            {
                let s = shared.clone();
                warm_window(
                    cx,
                    full_options("launcher", Layer::Overlay, KeyboardInteractivity::Exclusive),
                    move |window, cx| LauncherView::new(window, cx, s, warm_size),
                );
            }
            {
                let s = shared.clone();
                let layout = s.borrow().clip_layout;
                warm_window(
                    cx,
                    full_options("clipboard", Layer::Overlay, KeyboardInteractivity::OnDemand),
                    move |window, cx| ClipboardView::new(window, cx, s, warm_size, layout),
                );
            }
            {
                let s = shared.clone();
                warm_window(
                    cx,
                    full_options("redku-dialog", Layer::Top, KeyboardInteractivity::Exclusive),
                    move |window, cx| PowerMenuView::new(window, cx, s, warm_size),
                );
            }
            {
                let s = shared.clone();
                warm_window(
                    cx,
                    full_options("redku-dialog", Layer::Top, KeyboardInteractivity::Exclusive),
                    move |window, cx| {
                        ConfirmView::new(window, cx, s, "shutdown".to_string(), warm_size)
                    },
                );
            }
            {
                let s = shared.clone();
                let position = s.borrow().notif_position.clone();
                warm_window(
                    cx,
                    WindowOptions {
                        titlebar: None,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(400.), px(160.)),
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: "redku-notifications".to_string(),
                            layer: Layer::Overlay,
                            anchor: Anchor::TOP | Anchor::RIGHT,
                            exclusive_zone: Some(px(0.)),
                            exclusive_edge: None,
                            margin: Some((px(16.), px(16.), px(0.), px(0.))),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |window, cx| {
                        NotifPopupView::new(window, cx, s, 0, warm_size, position, 0.0)
                    },
                );
            }
        }
        if let Some(spec) = preview {
            let mut state = shared.borrow_mut();
            state.preview_mode = true;
            match spec.kind {
                OsdKind::Volume => state.volume = spec.value,
                OsdKind::Mic => state.mic = spec.value,
                OsdKind::Brightness => state.brightness = spec.value,
                OsdKind::Keyboard => {
                    state.layout = "us".to_string();
                    state.layout_seen = true;
                }
                OsdKind::Lock => {
                    state.lock_key = "caps".to_string();
                    state.lock_on = true;
                }
            }
            state.flash(spec.kind, true, Instant::now());
        }
        if preview_flag && opened == 0 {
            std::process::exit(0);
        }
    });
}

/// Settle edge of the ingress pacer: animating at the previous poll,
/// settled now. The settling wake owes exactly one final frame (and,
/// for popups, the render that starts the countdown loop); after it
/// the pacer parks until the next real deadline.
fn anim_settled(was_animating: bool, animating: bool) -> bool {
    was_animating && !animating
}

/// True while a bounded pacer still owes steps. At or past the bound
/// the pacer task ends, so a settled surface gets no further wakeups.
fn anim_step_due(elapsed: Duration, dur_ms: u64) -> bool {
    elapsed < Duration::from_millis(dur_ms)
}

/// Bounded slide-in pacer for one-shot surfaces (launcher, clipboard):
/// notifies every ANIM_PACE_MS for `dur_ms`, then stops. Replaces the
/// per-vsync `request_animation_frame` those renders used to request
/// while their slide was in flight (97–119 frames at 540 Hz for an
/// 11–14 step slide).
pub(crate) fn spawn_slide_pacer<V>(cx: &mut Context<V>, dur_ms: u64)
where
    V: Render + 'static,
{
    let executor = cx.background_executor().clone();
    cx.spawn(async move |this: gpui::WeakEntity<V>, cx| {
        let start = Instant::now();
        while anim_step_due(start.elapsed(), dur_ms) {
            executor.timer(Duration::from_millis(ANIM_PACE_MS)).await;
            if this.update(cx, |_view, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
    .detach();
}

// ── clipboard surface ───────────────────────────────────────────────────────

/// History pane contents for `query`: non-starred entries, fuzzy
/// scored when the query is non-empty. The query is lowercased once
/// here (was: once per entry inside fuzzy_score_clip).
fn filter_history(entries: &[ClipEntryData], query: &str) -> Vec<ClipEntryData> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return entries.iter().filter(|e| !e.starred).cloned().collect();
    }
    let mut hits: Vec<(u8, usize, ClipEntryData)> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry.starred {
            continue;
        }
        let text = if entry.kind == "text" {
            &entry.preview
        } else {
            &entry.mime
        };
        let score = fuzzy_score_clip(text, &entry.mime, &entry.kind, &q);
        if score < 99 {
            hits.push((score, index, entry.clone()));
        }
    }
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    hits.into_iter().map(|(_s, _i, e)| e).collect()
}

struct ClipboardView {
    shared: Rc<RefCell<Shared>>,
    search: Entity<TextField>,
    _search_obs: Subscription,
    _search_submit: Subscription,
    focus: FocusHandle,
    active_pane: u8, // 0 history, 1 starred
    query: String,
    last_query: String,
    sel_history: Option<usize>,
    sel_starred: Option<usize>,
    last_hist_ids: Vec<u64>,
    last_star_ids: Vec<u64>,
    hist_scroll: ScrollHandle,
    star_scroll: ScrollHandle,
    display_size: Size<Pixels>,
    layout: ClipLayout,
    opened_at: Instant,
    last_rev: u64,
    // Filtered lists cached per (clip_rev, query): render used to
    // clone+filter+lowercase every entry on every frame.
    hist_items: Vec<ClipEntryData>,
    star_items: Vec<ClipEntryData>,
}

impl ClipboardView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        display_size: Size<Pixels>,
        layout: ClipLayout,
    ) -> Self {
        let search = cx.new(|cx| TextField::new(cx, "Search"));
        let search_obs = cx.observe(&search, |this, _entity, cx| {
            let text = this.search.read(cx).text.clone();
            if !text.is_empty() {
                this.active_pane = 0;
            }
            this.query = text;
            // Filter now (tick_sync also catches external clip_rev
            // changes on its 90 ms timer).
            this.tick_sync(cx);
        });
        let search_submit = cx.subscribe(
            &search,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.activate_selected(cx);
            },
        );
        let focus = cx.focus_handle();
        let view_shared = shared.clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(90)).await;
            if this.update(cx, |view, cx| view.tick_sync(cx)).is_err() {
                break;
            }
            let _ = &view_shared;
        })
        .detach();
        spawn_slide_pacer(cx, CLIP_SLIDE_MS);
        let handle = search.read(cx).focus_handle();
        window.focus(&handle, cx);
        ClipboardView {
            shared,
            search,
            _search_obs: search_obs,
            _search_submit: search_submit,
            focus,
            active_pane: 0,
            query: String::new(),
            last_query: String::new(),
            sel_history: None,
            sel_starred: None,
            last_hist_ids: Vec::new(),
            last_star_ids: Vec::new(),
            hist_scroll: ScrollHandle::new(),
            star_scroll: ScrollHandle::new(),
            display_size,
            layout,
            opened_at: Instant::now(),
            last_rev: u64::MAX,
            hist_items: Vec::new(),
            star_items: Vec::new(),
        }
    }

    fn entries(&self) -> Vec<ClipEntryData> {
        self.shared.borrow().entries.clone()
    }

    fn refresh_filtered(&mut self) -> bool {
        let rev = self.shared.borrow().clip_rev;
        if rev == self.last_rev && self.query == self.last_query {
            return false;
        }
        self.last_rev = rev;
        self.last_query.clone_from(&self.query);
        let shared = Rc::clone(&self.shared);
        let entries = &shared.borrow().entries;
        self.hist_items = filter_history(entries, &self.query);
        self.star_items = entries.iter().filter(|e| e.starred).cloned().collect();
        true
    }

    fn tick_sync(&mut self, cx: &mut Context<Self>) {
        // Idle fast path is inside refresh_filtered: no new clipboard
        // frame and no query edit -> no recompute, no notify (was a
        // full clone/filter + notify every 90 ms).
        let query_changed = self.query != self.last_query;
        if !self.refresh_filtered() {
            return;
        }
        let hist_ids: Vec<u64> = self.hist_items.iter().map(|e| e.id).collect();
        let star_ids: Vec<u64> = self.star_items.iter().map(|e| e.id).collect();
        if query_changed {
            self.sel_history = if hist_ids.is_empty() { None } else { Some(0) };
        }
        self.sel_history = clamp_selection(self.sel_history, &self.last_hist_ids, &hist_ids);
        self.sel_starred = clamp_selection(self.sel_starred, &self.last_star_ids, &star_ids);
        self.last_hist_ids = hist_ids;
        self.last_star_ids = star_ids;
        cx.notify();
    }

    fn current_items(&self, entries: &[ClipEntryData]) -> Vec<ClipEntryData> {
        if self.active_pane == 0 {
            filter_history(entries, &self.query)
        } else {
            entries.iter().filter(|e| e.starred).cloned().collect()
        }
    }

    fn current_selection(&self) -> Option<usize> {
        if self.active_pane == 0 {
            self.sel_history
        } else {
            self.sel_starred
        }
    }

    fn set_current_selection(&mut self, selection: Option<usize>) {
        if self.active_pane == 0 {
            self.sel_history = selection;
        } else {
            self.sel_starred = selection;
        }
    }

    fn move_selection(&mut self, delta: i64) {
        let entries = self.entries();
        let items = self.current_items(&entries);
        if items.is_empty() {
            self.set_current_selection(None);
            return;
        }
        let next = match self.current_selection() {
            None => {
                if delta > 0 {
                    0usize
                } else {
                    items.len() - 1
                }
            }
            Some(current) => (current as i64 + delta).clamp(0, items.len() as i64 - 1) as usize,
        };
        self.set_current_selection(Some(next));
        if self.active_pane == 0 {
            self.hist_scroll.scroll_to_item(next);
        } else {
            self.star_scroll.scroll_to_item(next);
        }
    }

    fn close(&mut self, _cx: &mut Context<Self>) {
        // Deferred: removing the window from inside its own key/mouse
        // handler fails ("window not found"); the OsdView poll drops
        // the handle on its next tick instead.
        self.shared
            .borrow_mut()
            .request_close(ShellSurface::Clipboard);
    }

    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries();
        let items = self.current_items(&entries);
        let Some(index) = self.current_selection() else {
            return;
        };
        let Some(entry) = items.get(index) else {
            return;
        };
        let id = entry.id;
        spawn_daemon_call(cx, "clipboard.copy", serde_json::json!({"entry": id}));
        self.close(cx);
    }

    fn star_selected(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries();
        let items = self.current_items(&entries);
        let Some(index) = self.current_selection() else {
            return;
        };
        let Some(entry) = items.get(index) else {
            return;
        };
        spawn_daemon_call(
            cx,
            "clipboard.star",
            serde_json::json!({"entry": entry.id, "starred": !entry.starred}),
        );
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries();
        let items = self.current_items(&entries);
        let Some(index) = self.current_selection() else {
            return;
        };
        let Some(entry) = items.get(index) else {
            return;
        };
        spawn_daemon_call(
            cx,
            "clipboard.delete",
            serde_json::json!({"entry": entry.id}),
        );
    }

    fn copy_entry(&mut self, cx: &mut Context<Self>, id: u64) {
        spawn_daemon_call(cx, "clipboard.copy", serde_json::json!({"entry": id}));
        self.close(cx);
    }

    fn star_entry(&mut self, cx: &mut Context<Self>, entry: &ClipEntryData) {
        spawn_daemon_call(
            cx,
            "clipboard.star",
            serde_json::json!({"entry": entry.id, "starred": !entry.starred}),
        );
    }

    fn delete_entry(&mut self, cx: &mut Context<Self>, id: u64) {
        spawn_daemon_call(cx, "clipboard.delete", serde_json::json!({"entry": id}));
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = &event.keystroke.modifiers;
        match key {
            "escape" => {
                cx.stop_propagation();
                if self.active_pane != 0 {
                    self.active_pane = 0;
                } else if !self.query.is_empty() {
                    self.query = String::new();
                    self.search
                        .update(cx, |field, _cx| field.set_text(String::new()));
                    self.sel_history = Some(0);
                } else {
                    self.close(cx);
                    return;
                }
            }
            "tab" => {
                cx.stop_propagation();
                self.active_pane = 1 - self.active_pane;
            }
            "down" => {
                cx.stop_propagation();
                self.move_selection(1);
            }
            "up" => {
                cx.stop_propagation();
                self.move_selection(-1);
            }
            "pagedown" => {
                cx.stop_propagation();
                self.move_selection(5);
            }
            "pageup" => {
                cx.stop_propagation();
                self.move_selection(-5);
            }
            "home" => {
                cx.stop_propagation();
                self.set_current_selection(Some(0));
            }
            "end" => {
                let entries = self.entries();
                let items = self.current_items(&entries);
                cx.stop_propagation();
                self.set_current_selection(if items.is_empty() {
                    None
                } else {
                    Some(items.len() - 1)
                });
            }
            "delete" => {
                cx.stop_propagation();
                self.delete_selected(cx);
            }
            "s" if modifiers.control || modifiers.alt => {
                cx.stop_propagation();
                self.star_selected(cx);
            }
            "n" | "j" if modifiers.control => {
                cx.stop_propagation();
                self.move_selection(1);
            }
            "p" | "k" if modifiers.control => {
                cx.stop_propagation();
                self.move_selection(-1);
            }
            "right" if self.active_pane == 0 && (modifiers.alt || self.query.trim().is_empty()) => {
                cx.stop_propagation();
                self.active_pane = 1;
            }
            "left" if self.active_pane == 1 || modifiers.alt => {
                cx.stop_propagation();
                self.active_pane = 0;
            }
            _ => return,
        }
        cx.notify();
    }

    fn card_view(
        &self,
        cx: &mut Context<Self>,
        entry: &ClipEntryData,
        selected: bool,
    ) -> gpui::AnyElement {
        let is_image = entry.kind == "image";
        let is_text = entry.kind == "text";
        let copy_id = entry.id;
        let star_entry = entry.clone();
        let delete_id = entry.id;
        let mut card = div()
            .id(("clip-card", entry.id))
            .relative()
            .w_full()
            .rounded(px(self.layout.card_radius))
            .cursor_pointer()
            .overflow_hidden()
            .border_1()
            .border_color(rgba(if selected {
                ACCENT
            } else if entry.starred {
                DIM
            } else {
                SURFACE_LINE
            }))
            .bg(rgba(if selected { 0x2a2e3aff } else { 0x21252fff }))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.copy_entry(cx, copy_id);
            }));
        if is_image {
            let thumb_ref = if entry.thumb.is_empty() {
                None
            } else {
                let mut shared = self.shared.borrow_mut();
                let resolved = shared
                    .thumbs
                    .resolve(std::path::Path::new(&entry.thumb), thumb::CLIP_IMAGE_PX);
                drain_thumb_removals(&mut shared, cx);
                resolved
            };
            card = card.h(px(150.)).child(match thumb_ref {
                Some(thumb::ThumbRef::Image(image)) => img(image)
                    .id(("clip-img", entry.id))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any(),
                Some(thumb::ThumbRef::Passthrough(path)) => img(path)
                    .id(("clip-img", entry.id))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgba(DIM))
                    .child(entry.mime.clone())
                    .into_any(),
            });
        } else {
            let meta = if is_text {
                format!("#{}", entry.id)
            } else {
                entry.mime.clone()
            };
            let mut col = div().flex().flex_col().gap_1().p_3().pr(px(56.));
            col = col.child(
                div()
                    .text_size(px(10.))
                    .text_color(rgba(DIM))
                    .truncate()
                    .child(meta),
            );
            if is_text {
                col = col.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(TEXT))
                        .whitespace_normal()
                        .child(entry.preview.clone()),
                );
            } else {
                col = col.child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(human_size(entry.size)),
                );
            }
            card = card.child(col);
        }
        if selected {
            card = card.child(
                div()
                    .absolute()
                    .left(px(4.))
                    .top(px(12.))
                    .w(px(3.))
                    .h(px(36.))
                    .rounded_full()
                    .bg(rgba(ACCENT)),
            );
        }
        card = card.child(
            div().absolute().top(px(6.)).right(px(34.)).child(
                div()
                    .id(("clip-delete", entry.id))
                    .size(px(24.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.delete_entry(cx, delete_id);
                    }))
                    .child("\u{2715}"),
            ),
        );
        card = card.child(
            div().absolute().top(px(6.)).right(px(6.)).child(
                div()
                    .id(("clip-star", entry.id))
                    .size(px(26.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(15.))
                    .text_color(rgba(if entry.starred { ACCENT } else { DIM }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.star_entry(cx, &star_entry);
                    }))
                    .child(if entry.starred {
                        "\u{2605}"
                    } else {
                        "\u{2606}"
                    }),
            ),
        );
        card.into_any()
    }

    fn pane_view(
        &self,
        cx: &mut Context<Self>,
        starred: bool,
        items: &[ClipEntryData],
        selected: Option<usize>,
        scroll: &ScrollHandle,
    ) -> gpui::AnyElement {
        let active = (starred && self.active_pane == 1) || (!starred && self.active_pane == 0);
        let pane_index: u64 = if starred { 1 } else { 0 };
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.active_pane = pane_index as u8;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .text_size(px(16.))
                    .text_color(rgba(TEXT))
                    .child(if starred { "\u{2605}" } else { "\u{1f4cb}" }),
            )
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .child(if starred {
                        t("Starred").to_string()
                    } else {
                        t("Clipboard").to_string()
                    }),
            );
        if !starred {
            header = header.child(div().w(px(260.)).max_w(px(260.)).child(self.search.clone()));
        }
        if !items.is_empty() {
            header = header.child(
                div()
                    .ml_auto()
                    .px_2()
                    .py_0()
                    .rounded_full()
                    .bg(rgba(0x2a2e3aff))
                    .text_size(px(11.))
                    .text_color(rgba(DIM))
                    .child(items.len().to_string()),
            );
        }
        let mut pane = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(px(self.layout.pane_radius))
            .border_1()
            .border_color(rgba(if active { ACCENT } else { SURFACE_LINE }))
            .bg(rgba(0x14161cff))
            .child(header);
        if items.is_empty() {
            let empty_text = if starred {
                "Tap the star on an item to keep it here."
            } else if !self.query.trim().is_empty() {
                "Nothing here matches that search."
            } else {
                "Copy something and it lands here."
            };
            pane = pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_4()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(empty_text.to_string()),
            );
        } else {
            pane = pane.child(div().h(px(1.)).bg(rgba(SURFACE_LINE)));
            let mut list = div()
                .id(if starred {
                    "clip-star-list"
                } else {
                    "clip-hist-list"
                })
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .flex()
                .flex_col()
                .gap_2();
            for (index, entry) in items.iter().enumerate() {
                list = list.child(self.card_view(cx, entry, selected == Some(index)));
            }
            pane = pane.child(list);
        }
        pane.into_any()
    }
}

fn clamp_selection(current: Option<usize>, previous_ids: &[u64], new_ids: &[u64]) -> Option<usize> {
    if new_ids.is_empty() {
        return None;
    }
    if let Some(index) = current {
        if let Some(id) = previous_ids.get(index) {
            if let Some(pos) = new_ids.iter().position(|candidate| candidate == id) {
                return Some(pos);
            }
        }
        return Some(index.min(new_ids.len() - 1));
    }
    None
}

impl Render for ClipboardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_filtered();
        let history = &self.hist_items;
        let starred = &self.star_items;
        let display_w = f32::from(self.display_size.width);
        let display_h = f32::from(self.display_size.height);
        let body_w = (1100.0f32).min(display_w * self.layout.width_pct / 100.0);
        let body_h = (display_h * self.layout.height_pct / 100.0).min(body_w * 0.52);
        let elapsed = self.opened_at.elapsed().as_secs_f32() * 1000.0;
        let t = (elapsed / CLIP_SLIDE_MS as f32).clamp(0.0, 1.0);
        // Slide steps are paced by spawn_slide_pacer (16 ms), not vsync.
        let prog = 1.0 - (1.0 - t).powi(3);
        let slide = (1.0 - prog) * body_h;
        let bottom_pad = display_h * self.layout.bottom_pct / 100.0 + slide;

        div()
            .id("clipboard-root")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.close(cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_end()
                    .pb(px(bottom_pad))
                    .child(
                        div()
                            .id("clipboard-card")
                            .w(px(body_w))
                            .h(px(body_h))
                            .rounded(px(self.layout.panel_radius))
                            .border_1()
                            .border_color(rgba(SURFACE_LINE))
                            .bg(rgba(0x21252ff2))
                            .flex()
                            .flex_row()
                            .gap_3()
                            .p_4()
                            .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                                cx.stop_propagation();
                            })
                            .child(div().flex_none().w(px(body_w * 0.6 - 18.0)).h_full().child(
                                self.pane_view(
                                    cx,
                                    false,
                                    history,
                                    self.sel_history,
                                    &self.hist_scroll.clone(),
                                ),
                            ))
                            .child(div().flex_none().w(px(body_w * 0.4 - 18.0)).h_full().child(
                                self.pane_view(
                                    cx,
                                    true,
                                    starred,
                                    self.sel_starred,
                                    &self.star_scroll.clone(),
                                ),
                            )),
                    ),
            )
    }
}

// ── launcher surface ────────────────────────────────────────────────────────

/// calc.js/dispatch.js: the expression a query needs evaluated, for
/// the "=" route and for numeric fan-out queries.
fn calc_expr_for(query: &str) -> Option<String> {
    let (route, routed) = route_launcher_query(query);
    match route {
        LaunchRoute::Calc => {
            let expr = routed.trim().to_string();
            (!expr.is_empty()).then_some(expr)
        }
        LaunchRoute::Fanout if looks_numeric(query) => Some(query.trim().to_string()),
        _ => None,
    }
}

fn clamp_named_selection(
    current: Option<usize>,
    previous_ids: &[String],
    new_ids: &[String],
) -> Option<usize> {
    if new_ids.is_empty() {
        return None;
    }
    if let Some(index) = current {
        if let Some(id) = previous_ids.get(index) {
            if let Some(position) = new_ids.iter().position(|candidate| candidate == id) {
                return Some(position);
            }
        }
        return Some(index.min(new_ids.len() - 1));
    }
    None
}

/// The launcher's query/results/selection state, apart from the GPUI
/// view so the keystroke-to-result path unit-tests directly.
struct LauncherModel {
    query: String,
    last_query: String,
    apps: Vec<DesktopApp>,
    hidden: std::collections::HashSet<String>,
    usage: HashMap<String, i64>,
    results: Vec<LaunchRow>,
    last_sig: String,
    sel: Option<usize>,
    last_keys: Vec<String>,
    calc_cached: Option<(String, String)>,
    // True until the user picks a row (arrows or pointer): while set,
    // every re-rank selects the top row; after, the pick is followed
    // by key across window-list and calc refreshes.
    pinned_top: bool,
}

impl LauncherModel {
    fn new(
        apps: Vec<DesktopApp>,
        hidden: std::collections::HashSet<String>,
        usage: HashMap<String, i64>,
        shared: &Shared,
    ) -> Self {
        let mut model = LauncherModel {
            query: String::new(),
            last_query: String::new(),
            apps,
            hidden,
            usage,
            results: Vec::new(),
            last_sig: String::new(),
            sel: None,
            last_keys: Vec::new(),
            calc_cached: None,
            pinned_top: true,
        };
        model.recompute(shared);
        model
    }

    fn signature(&self, shared: &Shared) -> String {
        let mut sig = self.query.clone();
        sig.push('\u{1f}');
        for window in &shared.wm_windows {
            sig.push_str(&window.id);
            sig.push(':');
            sig.push_str(&window.title);
            sig.push('\u{1e}');
        }
        for cap in ["liveConfigEval", "outputMirror", "nightLight"] {
            if shared.wm_caps.get(cap).copied().unwrap_or(false) {
                sig.push_str(cap);
            }
        }
        if let Some((expr, result)) = &self.calc_cached {
            sig.push_str(expr);
            sig.push_str(result);
        }
        sig
    }

    fn recompute(&mut self, shared: &Shared) {
        self.last_sig = self.signature(shared);
        self.results = build_launcher_results(
            &self.query,
            &self.apps,
            &self.hidden,
            &self.usage,
            &shared.wm_windows,
            &shared.wm_special_workspaces,
            &shared.wm_caps,
            self.calc_cached.as_ref(),
        );
        if self.query != self.last_query {
            self.last_query = self.query.clone();
            self.pinned_top = true;
        }
        let keys: Vec<String> = self.results.iter().map(LaunchRow::key).collect();
        self.sel = if self.pinned_top || self.sel.is_none() {
            (!keys.is_empty()).then_some(0)
        } else {
            clamp_named_selection(self.sel, &self.last_keys, &keys)
        };
        self.last_keys = keys;
    }

    /// Recomputes only when the inputs moved; true when it did.
    fn refresh(&mut self, shared: &Shared) -> bool {
        if self.signature(shared) == self.last_sig {
            return false;
        }
        self.recompute(shared);
        true
    }

    /// Typing ranks at once: Enter right after a keystroke must act
    /// on the rows for the text just typed, not the previous query's.
    fn set_query(&mut self, text: &str, shared: &Shared) -> bool {
        if text == self.query {
            return false;
        }
        self.query = text.to_string();
        self.recompute(shared);
        true
    }

    fn move_selection(&mut self, delta: i64) -> Option<usize> {
        if self.results.is_empty() {
            self.sel = None;
            return None;
        }
        let next = match self.sel {
            None => {
                if delta > 0 {
                    0usize
                } else {
                    self.results.len() - 1
                }
            }
            Some(current) => {
                (current as i64 + delta).clamp(0, self.results.len() as i64 - 1) as usize
            }
        };
        self.sel = Some(next);
        self.pinned_top = false;
        Some(next)
    }

    /// Pointer pick; true when the selection changed.
    fn hover(&mut self, index: usize) -> bool {
        if index >= self.results.len() || self.sel == Some(index) {
            return false;
        }
        self.sel = Some(index);
        self.pinned_top = false;
        true
    }
}

struct LauncherView {
    shared: Rc<RefCell<Shared>>,
    search: Entity<TextField>,
    _search_obs: Subscription,
    _search_submit: Subscription,
    focus: FocusHandle,
    model: LauncherModel,
    scroll: UniformListScrollHandle,
    display_size: Size<Pixels>,
    calc_rx: Option<mpsc::Receiver<(u64, Option<String>)>>,
    calc_pending: Option<(u64, String)>,
    calc_gen: u64,
    opened_at: Instant,
    closing: bool,
    last_pointer: Option<gpui::Point<Pixels>>,
}

impl LauncherView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        display_size: Size<Pixels>,
    ) -> Self {
        let search = cx.new(|cx| TextField::new(cx, "Search"));
        // The caret blink notifies the field too; set_query ignores
        // those (text unchanged) so only real edits re-rank.
        let search_obs = cx.observe(&search, |this, _entity, cx| {
            let text = this.search.read(cx).text.clone();
            let changed = {
                let shared = this.shared.borrow();
                this.model.set_query(&text, &shared)
            };
            if changed {
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        });
        let search_submit = cx.subscribe(
            &search,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.activate_selected(cx);
            },
        );
        let focus = cx.focus_handle();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(90)).await;
            if this.update(cx, |view, cx| view.tick_sync(cx)).is_err() {
                break;
            }
        })
        .detach();
        spawn_slide_pacer(cx, LAUNCHER_SLIDE_MS);
        let handle = search.read(cx).focus_handle();
        window.focus(&handle, cx);
        let model = LauncherModel::new(
            load_desktop_apps(),
            load_hidden_apps(),
            load_usage(),
            &shared.borrow(),
        );
        LauncherView {
            shared,
            search,
            _search_obs: search_obs,
            _search_submit: search_submit,
            focus,
            model,
            scroll: UniformListScrollHandle::new(),
            display_size,
            calc_rx: None,
            calc_pending: None,
            calc_gen: 0,
            opened_at: Instant::now(),
            closing: false,
            last_pointer: None,
        }
    }

    fn tick_sync(&mut self, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let mut dirty = false;
        // Drain a landed calculator result (generation-guarded).
        if let Some(rx) = self.calc_rx.take() {
            match rx.try_recv() {
                Ok((generation, result)) => {
                    if self
                        .calc_pending
                        .as_ref()
                        .map(|(pending_gen, _expr)| *pending_gen)
                        == Some(generation)
                    {
                        let expr = self
                            .calc_pending
                            .take()
                            .map(|(_gen, expr)| expr)
                            .unwrap_or_default();
                        self.model.calc_cached = result.map(|value| (expr, value));
                        dirty = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => self.calc_rx = Some(rx),
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        // Schedule evaluation for the current expression (debounced
        // by the 90 ms tick, one in flight at a time).
        if let Some(expr) = calc_expr_for(&self.model.query) {
            let cached_ok = self
                .model
                .calc_cached
                .as_ref()
                .is_some_and(|(cached, _result)| cached == &expr);
            let pending_ok = self
                .calc_pending
                .as_ref()
                .is_some_and(|(_gen, pending)| pending == &expr);
            if !cached_ok && !pending_ok && self.calc_rx.is_none() {
                self.calc_gen += 1;
                let generation = self.calc_gen;
                let (tx, rx) = mpsc::channel();
                let expr_thread = expr.clone();
                std::thread::spawn(move || {
                    let _ = tx.send((generation, run_calc(&expr_thread)));
                });
                self.calc_rx = Some(rx);
                self.calc_pending = Some((generation, expr));
            }
        }
        // Window list / capability changes (and landed calc results)
        // re-rank here; typed text re-ranks in the search observer.
        if self.model.refresh(&self.shared.borrow()) {
            dirty = true;
        }
        // Was an unconditional notify every 90 ms tick (11 redraws/s
        // while the launcher sat open and idle).
        if dirty {
            cx.notify();
        }
    }

    fn move_selection(&mut self, delta: i64) {
        if let Some(next) = self.model.move_selection(delta) {
            self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        }
    }

    fn close(&mut self, _cx: &mut Context<Self>) {
        // Deferred for the same reason as ClipboardView::close; a
        // second press before the poll lands must not launch twice.
        self.closing = true;
        self.shared
            .borrow_mut()
            .request_close(ShellSurface::Launcher);
    }

    fn activate_selected(&mut self, cx: &mut Context<Self>) {
        // Rank against the live inputs first so a press that lands
        // before the 90 ms tick still acts on what is on screen.
        self.model.refresh(&self.shared.borrow());
        if let Some(index) = self.model.sel {
            self.activate_at(index, cx);
        }
    }

    fn activate_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(row) = self.model.results.get(index).cloned() else {
            return;
        };
        // Close first: the surface drops on the next poll while the
        // spawn and the usage write happen behind it.
        self.close(cx);
        match &row.kind {
            LaunchKind::App(app) => {
                launch_desktop_app(app);
                bump_usage(&mut self.model.usage, &app.id);
            }
            LaunchKind::Window(address) => {
                focus_window_delayed(address);
            }
            LaunchKind::Calc(result) => {
                copy_text_detached(result);
            }
            LaunchKind::Action(id) => {
                if let Some(entry) = ACTION_CATALOG.iter().find(|entry| entry.id == *id) {
                    let argv: Vec<String> = entry.exec.iter().map(|arg| arg.to_string()).collect();
                    let _ = spawn_detached(&argv, "");
                }
            }
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = &event.keystroke.modifiers;
        match key {
            // SearchRow.qml: Escape dismisses at once, typed or not.
            "escape" => {
                cx.stop_propagation();
                self.close(cx);
                return;
            }
            "down" => {
                cx.stop_propagation();
                self.move_selection(1);
            }
            "up" => {
                cx.stop_propagation();
                self.move_selection(-1);
            }
            "pagedown" => {
                cx.stop_propagation();
                self.move_selection(5);
            }
            "pageup" => {
                cx.stop_propagation();
                self.move_selection(-5);
            }
            "n" | "j" if modifiers.control => {
                cx.stop_propagation();
                self.move_selection(1);
            }
            "p" | "k" if modifiers.control => {
                cx.stop_propagation();
                self.move_selection(-1);
            }
            _ => return,
        }
        cx.notify();
    }

    fn row_view(
        &self,
        cx: &mut Context<Self>,
        row: &LaunchRow,
        index: usize,
        selected: bool,
    ) -> gpui::AnyElement {
        let mut icon_box = div()
            .flex_none()
            .w(px(28.))
            .h(px(28.))
            .rounded_md()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.))
            .text_color(rgba(ACCENT));
        let thumb_ref = {
            let mut shared = self.shared.borrow_mut();
            let resolved = shared
                .icon_for(&row.icon_name)
                .and_then(|path| shared.thumbs.resolve(&path, thumb::LAUNCHER_ICON_PX));
            drain_thumb_removals(&mut shared, cx);
            resolved
        };
        match thumb_ref.as_ref() {
            Some(thumb::ThumbRef::Image(image)) => {
                icon_box = icon_box.child(
                    img(image.clone())
                        .id(("launcher-icon", index as u64))
                        .w(px(26.))
                        .h(px(26.))
                        .object_fit(ObjectFit::Contain),
                );
            }
            Some(thumb::ThumbRef::Passthrough(path)) => {
                icon_box = icon_box.child(
                    img(path.clone())
                        .id(("launcher-icon", index as u64))
                        .w(px(26.))
                        .h(px(26.))
                        .object_fit(ObjectFit::Contain),
                );
            }
            None => {
                let glyph: String = match &row.kind {
                    LaunchKind::Calc(_) => "=".to_string(),
                    LaunchKind::Window(_) => "\u{25a3}".to_string(),
                    LaunchKind::Action(_) => "\u{203a}".to_string(),
                    LaunchKind::App(_) => row
                        .title
                        .chars()
                        .next()
                        .map(|ch| ch.to_uppercase().collect::<String>())
                        .unwrap_or_else(|| "?".to_string()),
                };
                icon_box = icon_box.child(glyph);
            }
        }
        let mut col = div().flex().flex_col().gap(px(1.)).min_w(px(0.)).flex_1();
        col = col
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(if selected {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgba(TEXT))
                    .truncate()
                    .child(row.title.clone()),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .truncate()
                    .child(row.subtitle.clone()),
            );
        div()
            .id(("launcher-row", index as u64))
            .relative()
            .w_full()
            .h(px(56.))
            .px_3()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(if selected { ACCENT } else { SURFACE_LINE }))
            .bg(rgba(if selected { 0x2a2e3aff } else { 0x21252fff }))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.activate_at(index, cx);
            }))
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                    // Only real motion picks a row: the pointer-enter on map
                    // and compositor re-sends at a still position would
                    // otherwise steal the top selection while typing.
                    let previous = this.last_pointer.replace(event.position);
                    if previous.is_some_and(|at| at != event.position) && this.model.hover(index) {
                        cx.notify();
                    }
                }),
            )
            .child(icon_box)
            .child(col)
            .child(
                div()
                    .ml_auto()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(rgba(DIM))
                    .child(row.badge.clone()),
            )
            .into_any_element()
    }
}

impl Render for LauncherView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let display_w = f32::from(self.display_size.width);
        let display_h = f32::from(self.display_size.height);
        let panel_w = (680.0f32).min(display_w * 0.92);
        let elapsed = self.opened_at.elapsed().as_secs_f32() * 1000.0;
        let phase = (elapsed / LAUNCHER_SLIDE_MS as f32).clamp(0.0, 1.0);
        // Slide steps are paced by spawn_slide_pacer (16 ms), not vsync.
        let prog = 1.0 - (1.0 - phase).powi(3);
        let slide = (1.0 - prog) * 36.0;

        let (route, _routed) = route_launcher_query(&self.model.query);
        let route_hint = match route {
            LaunchRoute::Calc => "= calc",
            LaunchRoute::Actions => "/ actions",
            LaunchRoute::Fanout if looks_numeric(&self.model.query) => "calc +",
            LaunchRoute::Fanout => "",
        };

        let mut body = div()
            .flex()
            .flex_col()
            .rounded(px(16.))
            .border_1()
            .border_color(rgba(SURFACE_LINE))
            .bg(rgba(0x21252ff2))
            .overflow_hidden()
            .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            });
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .child(
                    div()
                        .text_size(px(18.))
                        .text_color(rgba(ACCENT))
                        .child("\u{2315}"),
                )
                .child(div().flex_1().child(self.search.clone()))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgba(DIM))
                        .child(route_hint.to_string()),
                ),
        );
        body = body.child(div().h(px(1.)).bg(rgba(SURFACE_LINE)));
        if self.model.results.is_empty() {
            let label = if self.calc_pending.is_some() {
                t("Searching…").to_string()
            } else {
                t("No matches").to_string()
            };
            body = body.child(
                div()
                    .px_4()
                    .py_8()
                    .flex()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(rgba(DIM))
                    .child(label),
            );
        } else {
            // Virtualized: only viewport rows build (and resolve /
            // decode icons), keeping first paint off the full list.
            let results = Rc::new(self.model.results.clone());
            let sel = self.model.sel;
            let list_h = (results.len() as f32 * 60.0).min(452.0);
            body = body.child(
                div().p_2().child(
                    uniform_list(
                        "launcher-results",
                        results.len(),
                        cx.processor(
                            move |this: &mut Self,
                                  range: std::ops::Range<usize>,
                                  _window: &mut Window,
                                  cx: &mut Context<Self>| {
                                range
                                    .map(|index| {
                                        let row = &results[index];
                                        div().h(px(60.)).child(this.row_view(
                                            cx,
                                            row,
                                            index,
                                            sel == Some(index),
                                        ))
                                    })
                                    .collect::<Vec<_>>()
                            },
                        ),
                    )
                    .track_scroll(&self.scroll)
                    .h(px(list_h)),
                ),
            );
        }
        body = body.child(div().h(px(1.)).bg(rgba(SURFACE_LINE))).child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px_4()
                .py_2()
                .text_size(px(11.))
                .text_color(rgba(DIM))
                .child(t("↑↓ navigate · ↵ launch · esc close").to_string())
                .child(format!("{} {}", self.model.results.len(), t("results"))),
        );

        div()
            .id("launcher-root")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.close(cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x0d0f1480))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_start()
                    .pt(px(display_h * 0.14 - slide))
                    .child(div().w(px(panel_w)).child(body)),
            )
    }
}

// ── session-confirm dialog ──────────────────────────────────────────────────

fn session_copy(action: &str) -> (&'static str, &'static str, &'static str) {
    // (message, positive label, icon glyph) — ShellState.sessionCopy.
    match action {
        "reboot" => ("Are you sure you want to reboot?", "Reboot", "\u{21bb}"),
        "shutdown" => (
            "Are you sure you want to shut down?",
            "Shutdown",
            "\u{23fb}",
        ),
        _ => ("Are you sure you want to log out?", "Logout", "\u{23cf}"),
    }
}

struct ConfirmView {
    shared: Rc<RefCell<Shared>>,
    action: String,
    focused_confirm: bool,
    focus: FocusHandle,
    display_size: Size<Pixels>,
}

impl ConfirmView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        action: String,
        display_size: Size<Pixels>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        ConfirmView {
            shared,
            action,
            focused_confirm: true,
            focus,
            display_size,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // Deferred like the other surfaces: handle.update fails
        // from inside this view's own key/mouse handlers.
        self.shared
            .borrow_mut()
            .request_close(ShellSurface::Confirm);
        cx.notify();
    }

    fn activate(&mut self, cx: &mut Context<Self>, confirm: bool) {
        if confirm {
            let action = self.action.clone();
            spawn_daemon_call(cx, &format!("session.{action}"), serde_json::json!({}));
        }
        self.close(cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.activate(cx, false);
            }
            "enter" | "return" => {
                cx.stop_propagation();
                let confirm = self.focused_confirm;
                self.activate(cx, confirm);
            }
            "tab" => {
                cx.stop_propagation();
                self.focused_confirm = !self.focused_confirm;
                cx.notify();
            }
            _ => {}
        }
    }

    fn button(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        label: &str,
        focused: bool,
        bone: bool,
        confirm: bool,
    ) -> gpui::AnyElement {
        let bg = if bone { TEXT } else { SURFACE_BG };
        let ink = if bone { 0x10131aff } else { TEXT };
        div()
            .id(id)
            .min_w(px(96.))
            .h(px(32.))
            .px_4()
            .rounded_md()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgba(if focused {
                SURFACE_LINE
            } else if bone {
                TEXT
            } else {
                SURFACE_LINE
            }))
            .bg(rgba(bg))
            .text_size(px(11.))
            .font_weight(FontWeight::BOLD)
            .text_color(rgba(ink))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.activate(cx, confirm);
            }))
            .child(label.to_uppercase())
            .into_any()
    }
}

impl Render for ConfirmView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (message, positive, glyph) = session_copy(&self.action);
        let card_w = 512.0f32.min(f32::from(self.display_size.width) - 32.0);
        div()
            .id("confirm-root")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    // Outside the card: QML passes the press through
                    // (mask is the card only); GPUI surfaces capture
                    // it, so it cancels instead.
                    this.activate(cx, false);
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("confirm-card")
                            .w(px(card_w))
                            .p_5()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .rounded_md()
                            .border_1()
                            .border_color(rgba(SURFACE_LINE))
                            .bg(rgba(0x21252fff))
                            .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .text_color(rgba(DIM))
                                            .child("\u{5353}\u{4e0a}"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgba(DIM))
                                            .child(t("Desktop").to_uppercase()),
                                    )
                                    .child(div().flex_1().h(px(1.)).bg(rgba(SURFACE_LINE))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .size(px(48.))
                                            .flex_none()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(rgba(SURFACE_LINE))
                                            .bg(rgba(0x14161cff))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(22.))
                                            .text_color(rgba(TEXT))
                                            .child(glyph),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(20.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgba(TEXT))
                                                    .truncate()
                                                    .child(t(positive)),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.))
                                                    .text_color(rgba(DIM))
                                                    .whitespace_normal()
                                                    .child(t(message)),
                                            ),
                                    ),
                            )
                            .child(div().w_full().h(px(1.)).bg(rgba(SURFACE_LINE)))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .justify_end()
                                    .child(self.button(
                                        cx,
                                        "confirm-cancel",
                                        t("Cancel"),
                                        !self.focused_confirm,
                                        false,
                                        false,
                                    ))
                                    .child(self.button(
                                        cx,
                                        "confirm-ok",
                                        t(positive),
                                        self.focused_confirm,
                                        true,
                                        true,
                                    )),
                            ),
                    ),
            )
    }
}

// ── notification popups ─────────────────────────────────────────────────────

// ── power menu ──────────────────────────────────────────────────────────────

/// (id, label, glyph). Destructive items (logout/reboot/shutdown)
/// route through the existing confirm dialog via the daemon's
/// `confirm.request` call; lock runs the daemon lock verb directly.
const POWER_ITEMS: &[(&str, &str, &str)] = &[
    ("lock", "Lock", "\u{1f512}"),
    ("logout", "Log Out", "\u{23cf}"),
    ("reboot", "Restart", "\u{21bb}"),
    ("shutdown", "Shut Down", "\u{23fb}"),
    ("cancel", "Cancel", "\u{2715}"),
];
const POWER_DEFAULT_SEL: usize = 3; // Shut Down

struct PowerMenuView {
    shared: Rc<RefCell<Shared>>,
    focus: FocusHandle,
    sel: usize,
    display_size: Size<Pixels>,
}

impl PowerMenuView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        display_size: Size<Pixels>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        PowerMenuView {
            shared,
            focus,
            sel: POWER_DEFAULT_SEL,
            display_size,
        }
    }

    fn close(&mut self) {
        self.shared.borrow_mut().request_close(ShellSurface::Power);
    }

    fn activate(&mut self, cx: &mut Context<Self>, index: usize) {
        let Some(&(action, _label, _glyph)) = POWER_ITEMS.get(index) else {
            return;
        };
        match action {
            "lock" => {
                let _ = spawn_detached(&["redku-shell".to_string(), "lock".to_string()], "");
            }
            "cancel" => {}
            _ => {
                let monitor = self.shared.borrow().power_monitor.clone();
                spawn_daemon_call(
                    cx,
                    "confirm.request",
                    serde_json::json!({"action": action, "monitor": monitor}),
                );
            }
        }
        self.close();
    }

    fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let len = POWER_ITEMS.len() as i64;
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.close();
                return;
            }
            "enter" | "return" => {
                cx.stop_propagation();
                let sel = self.sel;
                self.activate(cx, sel);
                return;
            }
            "down" | "j" => {
                cx.stop_propagation();
                self.sel = (self.sel as i64 + 1).clamp(0, len - 1) as usize;
            }
            "up" | "k" => {
                cx.stop_propagation();
                self.sel = (self.sel as i64 - 1).clamp(0, len - 1) as usize;
            }
            _ => return,
        }
        cx.notify();
    }
}

impl Render for PowerMenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card_w = 420.0f32.min(f32::from(self.display_size.width) - 32.0);
        let mut list = div().flex().flex_col().gap_1();
        for (index, (_id, label, glyph)) in POWER_ITEMS.iter().enumerate() {
            let selected = self.sel == index;
            list = list.child(
                div()
                    .id(("power-item", index as u64))
                    .h(px(52.))
                    .px_4()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if selected { ACCENT } else { SURFACE_LINE }))
                    .bg(rgba(if selected { 0x2a2e3a } else { 0x21252fff }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.activate(cx, index);
                    }))
                    .on_mouse_move(cx.listener(move |this, _event, _window, cx| {
                        if this.sel != index {
                            this.sel = index;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .w(px(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(16.))
                            .text_color(rgba(ACCENT))
                            .child(glyph.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(if selected {
                                FontWeight::BOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgba(TEXT))
                            .child(label.to_string()),
                    ),
            );
        }
        div()
            .id("power-root")
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.on_key(event, cx);
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.close();
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(rgba(0x0d0f1480))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(card_w))
                            .rounded(px(16.))
                            .border_1()
                            .border_color(rgba(SURFACE_LINE))
                            .bg(rgba(0x21252ff2))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                                cx.stop_propagation();
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_3()
                                    .px_5()
                                    .pt_4()
                                    .pb_3()
                                    .child(
                                        div()
                                            .text_size(px(20.))
                                            .text_color(rgba(ACCENT))
                                            .child("\u{23fb}"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(16.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(rgba(TEXT))
                                                    .child(t("Power").to_string()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(DIM))
                                                    .child(t("Choose an action").to_string()),
                                            ),
                                    ),
                            )
                            .child(div().h(px(1.)).bg(rgba(SURFACE_LINE)))
                            .child(div().p_3().child(list))
                            .child(div().h(px(1.)).bg(rgba(SURFACE_LINE)))
                            .child(
                                div()
                                    .px_4()
                                    .py_2()
                                    .text_size(px(11.))
                                    .text_color(rgba(DIM))
                                    .child(t("↑↓ navigate · ↵ select · esc cancel").to_string()),
                            ),
                    ),
            )
    }
}

struct NotifPopupView {
    /// Per-record body-overflow shaping results, keyed by
    /// (id, arrival_ms, font family) so a mid-session font change
    /// re-shapes instead of serving stale chevrons. Shaping is the
    /// expensive part of card_view and was redone every vsync
    /// frame; cleared whenever the stack empties so a new burst
    /// re-shapes with the current style.
    overflow_cache: std::collections::HashMap<(u32, u64, String), bool>,
    /// Formatted arrival labels, same keying.
    arrival_cache: std::collections::HashMap<(u32, u64, bool, i32), String>,
    /// A 50 ms countdown repaint loop is running (spawned from render
    /// while any popup has a deadline; vsync frames are only for
    /// enter/leave motion now).
    countdown_loop_active: bool,
    shared: Rc<RefCell<Shared>>,
    display_idx: usize,
    display_size: Size<Pixels>,
    position: String,
    margin: f32,
    scroll: ScrollHandle,
    seen_ids: Vec<u32>,
    input_region: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Last prepainted bounds of the direct card children, for layout tests.
    #[cfg(test)]
    card_bounds: Rc<RefCell<Vec<Bounds<Pixels>>>>,
}

impl NotifPopupView {
    fn new(
        window: &mut Window,
        _cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        display_idx: usize,
        display_size: Size<Pixels>,
        position: String,
        margin: f32,
    ) -> Self {
        let handle = window.window_handle();
        {
            let mut state = shared.borrow_mut();
            if state.popup_handles.len() <= display_idx {
                state.popup_handles.resize(display_idx + 1, None);
            }
            state.popup_handles[display_idx] = Some(handle);
        }
        // Start with no hit area; the first prepaint installs the real card
        // bounds. The surface is full-height/transparent but clicks outside
        // the card stack must pass through to the desktop.
        window.set_input_region(Some(&[]));
        NotifPopupView {
            overflow_cache: std::collections::HashMap::new(),
            arrival_cache: std::collections::HashMap::new(),
            countdown_loop_active: false,
            shared,
            display_idx,
            display_size,
            position,
            margin,
            scroll: ScrollHandle::new(),
            seen_ids: Vec::new(),
            input_region: Rc::new(RefCell::new(None)),
            #[cfg(test)]
            card_bounds: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn close_record(&self, cx: &mut Context<Self>, id: u32, reason: u32) {
        spawn_daemon_call(
            cx,
            "notifications.close",
            serde_json::json!({"id": id, "reason": reason}),
        );
    }

    fn invoke_record(&self, cx: &mut Context<Self>, id: u32, key: &str) {
        spawn_daemon_call(
            cx,
            "notifications.invoke",
            serde_json::json!({"id": id, "action": key}),
        );
    }

    fn header_button(
        &self,
        cx: &mut Context<Self>,
        id: (u32, u8),
        label: &str,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        div()
            .id(("notif-hbtn", (id.0 as u64) * 10 + id.1 as u64))
            .flex_shrink_0()
            .size(px(24.))
            .rounded_md()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(13.))
            .text_color(rgba(DIM))
            .hover(|style| style.text_color(rgba(TEXT)))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }))
            .child(label.to_string())
            .into_any()
    }

    fn card_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        popup: &PopupEntry,
        now: Instant,
    ) -> gpui::AnyElement {
        let record = &popup.record;
        let expanded = self.shared.borrow().popups_expanded.contains(&record.id);
        let in_t = if popup.arrived_at.elapsed().as_millis() >= POPUP_ENTER_MS as u128 {
            1.0f32
        } else {
            let t = (popup.arrived_at.elapsed().as_secs_f32() * 1000.0 / POPUP_ENTER_MS as f32)
                .clamp(0.0, 1.0);
            1.0 - (1.0 - t).powi(3)
        };
        let out_t = match popup.leaving_since {
            Some(since) => {
                (since.elapsed().as_secs_f32() * 1000.0 / POPUP_LEAVE_MS as f32).clamp(0.0, 1.0)
            }
            None => 0.0,
        };
        let alpha = in_t * (1.0 - out_t);
        let dir: f32 = match self.position.as_str() {
            "Left" => -1.0,
            "Center" => 0.0,
            _ => 1.0,
        };
        let offset = dir * ((1.0 - in_t) + out_t) * POPUP_ENTER_MS as f32;

        // Borrow actions: only the key is cloned, once, into its
        // click closure (was: tuple clone + full visible Vec clone
        // every frame).
        let default_action_key = record
            .actions
            .iter()
            .find(|a| a.0 == "default")
            .map(|a| a.0.clone());
        let visible_actions: Vec<&(String, String)> = record
            .actions
            .iter()
            .filter(|a| a.0 != "default" && !a.1.is_empty())
            .collect();
        let show_images = self.shared.borrow().notif_show_images;
        let card_font = self.shared.borrow().notif_font();
        let overflow = *self
            .overflow_cache
            .entry((record.id, record.arrival_ms, card_font.clone()))
            .or_insert_with(|| body_overflows(&record.body, window, &card_font));
        let plan = notification_card_plan(
            !record.body.is_empty(),
            overflow,
            visible_actions.len(),
            expanded,
        );
        let expandable = plan.expandable;

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .font_family(card_font.clone())
                    .text_size(px(NOTIF_HEADER_PX))
                    .text_color(rgba(with_alpha(DIM, alpha)))
                    .child(record.app_name.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(card_font.clone())
                    .text_size(px(NOTIF_HEADER_PX))
                    .text_color(rgba(with_alpha(DIM, alpha)))
                    .child({
                        let (tz, h24) = {
                            let shared = self.shared.borrow();
                            (shared.tz_offset_secs, shared.clock_24h)
                        };
                        self.arrival_cache
                            .entry((record.id, record.arrival_ms, h24, tz))
                            .or_insert_with(|| format_arrival(record.arrival_ms, tz, h24))
                            .clone()
                    }),
            );
        let rid = record.id;
        if let Some(key) = &default_action_key {
            let key = key.clone();
            header = header.child(self.header_button(cx, (rid, 1), "\u{2197}", {
                move |this, cx| this.invoke_record(cx, rid, &key)
            }));
        }
        if expandable {
            header = header.child(self.header_button(
                cx,
                (rid, 2),
                if expanded { "\u{2303}" } else { "\u{2304}" },
                {
                    move |this, cx| {
                        {
                            let mut shared = this.shared.borrow_mut();
                            if !shared.popups_expanded.insert(rid) {
                                shared.popups_expanded.remove(&rid);
                            }
                            shared.popup_rev = shared.popup_rev.wrapping_add(1);
                        }
                        cx.notify();
                    }
                },
            ));
        }
        header = header.child(self.header_button(cx, (rid, 3), "\u{2715}", {
            move |this, cx| this.close_record(cx, rid, 2)
        }));

        let mut col = div().flex().flex_col().gap_2().p_3().child(header);
        // libnotify puts themed icon names in the image-path hint
        // too: a value that is not a file path resolves as an icon.
        let thumb_file = if record.image_path.starts_with('/') {
            Some(std::path::PathBuf::from(&record.image_path))
        } else {
            None
        };
        if show_images {
            if let Some(file) = &thumb_file {
                let thumb_ref = {
                    let mut shared = self.shared.borrow_mut();
                    let resolved = shared.thumbs.resolve(file, thumb::NOTIF_IMAGE_PX);
                    drain_thumb_removals(&mut shared, cx);
                    resolved
                };
                if let Some(thumb_ref) = thumb_ref {
                    col = col.child(
                        div()
                            .w(px(56.))
                            .h(px(56.))
                            .rounded_md()
                            .overflow_hidden()
                            .border_1()
                            .border_color(rgba(with_alpha(SURFACE_LINE, alpha)))
                            .child(match thumb_ref {
                                thumb::ThumbRef::Image(image) => img(image)
                                    .id(("notif-img", record.id as u64))
                                    .w_full()
                                    .h_full()
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element(),
                                thumb::ThumbRef::Passthrough(path) => img(path)
                                    .id(("notif-img", record.id as u64))
                                    .w_full()
                                    .h_full()
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element(),
                            }),
                    );
                }
            }
        }
        if show_images && thumb_file.is_none() {
            let icon_name = if record.image_path.is_empty() {
                record.app_icon.as_str()
            } else {
                record.image_path.as_str()
            };
            let resolved_icon = self.shared.borrow_mut().icon_for(icon_name);
            if resolved_icon.is_none() {
                col = col.child(
                    div()
                        .w(px(56.))
                        .h(px(56.))
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(with_alpha(SURFACE_LINE, alpha)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(24.))
                        .text_color(rgba(with_alpha(DIM, alpha)))
                        .child(if record.urgency == 2 {
                            "\u{26a0}"
                        } else {
                            "\u{1f514}"
                        }),
                );
            }
            if let Some(icon) = resolved_icon {
                let thumb_ref = {
                    let mut shared = self.shared.borrow_mut();
                    let resolved = shared.thumbs.resolve(&icon, thumb::NOTIF_ICON_PX);
                    drain_thumb_removals(&mut shared, cx);
                    resolved
                };
                if let Some(thumb_ref) = thumb_ref {
                    col = col.child(
                        div()
                            .w(px(56.))
                            .h(px(56.))
                            .rounded_md()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(match thumb_ref {
                                thumb::ThumbRef::Image(image) => img(image)
                                    .id(("notif-icon", record.id as u64))
                                    .w(px(40.))
                                    .h(px(40.))
                                    .object_fit(ObjectFit::Contain)
                                    .into_any_element(),
                                thumb::ThumbRef::Passthrough(path) => img(path)
                                    .id(("notif-icon", record.id as u64))
                                    .w(px(40.))
                                    .h(px(40.))
                                    .object_fit(ObjectFit::Contain)
                                    .into_any_element(),
                            }),
                    );
                }
            }
        }
        col = col.child(
            div()
                .w_full()
                .font_family(card_font.clone())
                .text_size(px(NOTIF_SUMMARY_PX))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(with_alpha(TEXT, alpha)))
                .whitespace_normal()
                .child(record.summary.clone()),
        );
        if !record.body.is_empty() {
            let body_div = div()
                .w_full()
                .font_family(card_font.clone())
                .text_size(px(NOTIF_BODY_PX))
                .text_color(rgba(with_alpha(DIM, alpha)))
                .whitespace_normal()
                .child(record.body.clone());
            col = col.child(if plan.body_clamped {
                body_div.line_clamp(2)
            } else {
                body_div
            });
        }
        if plan.actions_visible {
            for (key, label) in &visible_actions {
                let key = key.clone();
                col = col.child(
                    div()
                        .id((
                            "notif-action",
                            (record.id as u64) * 100 + (key.len() as u64),
                        ))
                        .w_full()
                        .min_h(px(32.))
                        .py_1()
                        .px_2()
                        .rounded_md()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgba(with_alpha(TEXT, alpha)))
                        .font_family(card_font.clone())
                        .text_size(px(NOTIF_HEADER_PX))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(with_alpha(0x10131aff, alpha)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.invoke_record(cx, rid, &key);
                        }))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .text_center()
                                .child(label.clone()),
                        ),
                );
            }
        }
        if let Some(deadline) = popup.deadline {
            let total = popup.ttl_ms.max(1) as f32;
            let remaining = deadline.duration_since(now.min(deadline)).as_millis() as f32;
            let frac = (remaining / total).clamp(0.0, 1.0);
            col = col.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(3.))
                    .rounded_full()
                    .bg(rgba(with_alpha(0x2a2e3aff, alpha)))
                    .child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(0.))
                            .h_full()
                            .w(px(368.0 * frac))
                            .rounded_full()
                            .bg(rgba(with_alpha(ACCENT, alpha))),
                    ),
            );
        }

        div()
            .relative()
            .left(px(offset))
            .w_full()
            // Cards are measured intrinsically inside the scroll column; never
            // let a constrained surface (many toasts) flex-shrink a card and
            // clip its wrapped text/actions.
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * alpha)))
                    .bg(rgba(with_alpha(SURFACE_BG, 0.92 * alpha)))
                    .child(col),
            )
            .into_any()
    }
}

impl Render for NotifPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (popups, position) = {
            let shared = self.shared.borrow();
            (shared.popups.clone(), shared.notif_position.clone())
        };
        if popups.is_empty() {
            self.overflow_cache.clear();
            self.arrival_cache.clear();
            // The window lingers ~420 ms for the exit when the last card
            // leaves; clear its hit area immediately so the invisible
            // full-height surface never swallows clicks.
            {
                let mut last = self.input_region.borrow_mut();
                if clear_popup_input_region(&mut last) {
                    window.set_input_region(Some(&[]));
                }
            }
            return div().size_full().into_any();
        }
        // Enter/leave motion is paced at ANIM_PACE_MS by the OsdView
        // ingress loop (next_deadline + poll notify), not by vsync
        // frames: at 540 Hz the old code rendered ~410 frames per
        // toast enter+leave; 16 ms pacing renders ~48. A draining
        // countdown bar repaints on a 50 ms loop instead (the bar is
        // 3 px). A settled persistent card requests no frames.
        let now = Instant::now();
        if !popup_animation_active(&popups, now)
            && popups
                .iter()
                .any(|p| p.deadline.is_some() && p.leaving_since.is_none())
            && !self.countdown_loop_active
        {
            self.countdown_loop_active = true;
            let executor = cx.background_executor().clone();
            cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
                executor.timer(Duration::from_millis(50)).await;
                let active = this.update(cx, |view, cx| {
                    let active = view
                        .shared
                        .borrow()
                        .popups
                        .iter()
                        .any(|p| p.deadline.is_some() && p.leaving_since.is_none());
                    if active {
                        cx.notify();
                    }
                    active
                });
                match active {
                    Ok(true) => {}
                    _ => {
                        let _ = this.update(cx, |view, _cx| {
                            view.countdown_loop_active = false;
                        });
                        break;
                    }
                }
            })
            .detach();
        }
        let ordered: Vec<&PopupEntry> = if position == "BottomRight" {
            popups.iter().rev().collect()
        } else {
            popups.iter().collect()
        };
        let ids: Vec<u32> = ordered.iter().map(|p| p.record.id).collect();
        if self.seen_ids != ids {
            self.seen_ids = ids;
            if position == "BottomRight" {
                self.scroll.scroll_to_bottom();
            } else if !self.seen_ids.is_empty() {
                self.scroll.scroll_to_top_of_item(0);
            }
        }
        let mut cards = div().flex().flex_col().gap_3().w_full().flex_shrink_0();
        for popup in ordered {
            cards = cards.child(self.card_view(window, cx, popup, now));
        }
        let surface_size = popup_surface_size(self.display_size, self.margin);
        let surface_h = f32::from(surface_size.height);
        let surface_bounds = Bounds::new(point(px(0.), px(0.)), surface_size);
        let region_state = self.input_region.clone();
        #[cfg(test)]
        let card_bounds_state = self.card_bounds.clone();
        cards = cards.on_children_prepainted(move |bounds, window, _cx| {
            // Span the full column width and only the vertical card extent:
            // the horizontal slide animation then never thrashes the input
            // region, and empty space around the stack stays click-through.
            #[cfg(test)]
            {
                *card_bounds_state.borrow_mut() = bounds.clone();
            }
            let region = popup_input_region(bounds.iter(), surface_bounds);
            let mut last = region_state.borrow_mut();
            if *last != region {
                *last = region;
                match region {
                    Some(region) => window.set_input_region(Some(&[region])),
                    None => window.set_input_region(Some(&[])),
                }
            }
        });
        let scroll_area = div()
            .id(("notif-scroll", self.display_idx as u64))
            .w_full()
            .max_h(px(surface_h))
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(cards);
        let mut col = div().flex().flex_col().w_full().h_full();
        col = if position == "BottomRight" {
            col.justify_end()
        } else {
            col.justify_start()
        };
        col.child(scroll_area).into_any()
    }
}

/// True while any popup needs the next vsync frame: arrival slide/fade
/// or exit slide/fade only. Countdown bars are paced by the popup
/// view's 50 ms loop (see render), not by vsync — that distinction is
/// worth ~5x fewer frames per expiring toast at high refresh rates.
fn popup_animation_active(popups: &[PopupEntry], now: Instant) -> bool {
    popups.iter().any(|popup| {
        popup.leaving_since.is_some()
            || now.saturating_duration_since(popup.arrived_at)
                < Duration::from_millis(POPUP_ENTER_MS)
    })
}

fn parse_tz_offset(out: &str) -> i32 {
    // `date +%z` -> "+0200" / "-0530"
    let text = out.trim();
    let mut chars = text.chars();
    let sign = match chars.next() {
        Some('-') => -1,
        _ => 1,
    };
    let digits: String = chars.filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return 0;
    }
    let hours: i32 = digits[..2].parse().unwrap_or(0);
    let mins: i32 = digits[2..4].parse().unwrap_or(0);
    sign * (hours * 3600 + mins * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn bar_anchors_subscription_stays_off_with_the_gate() {
        // Gate off: no receiver, no subscribe thread. Gate on: a
        // receiver exists (the thread retries against the absent
        // daemon socket in tests, which is harmless).
        let wake = WakeHub::new();
        assert!(spawn_bar_anchors_gated(false, &wake).is_none());
        assert!(spawn_bar_anchors_gated(true, &wake).is_some());
    }

    #[test]
    fn fullscreen_outputs_track_active_fullscreen_workspaces() {
        let mut outputs = std::collections::HashMap::new();
        // Outputs-only frame: map learned, no verdict.
        let frame = json!({"outputs": [
            {"name": "DP-1", "x": 0, "y": 0},
            {"name": "DP-2", "x": 2560, "y": 0},
        ]});
        assert_eq!(fullscreen_outputs_from_frame(&frame, &mut outputs), None);
        assert_eq!(outputs.get("DP-2"), Some(&(2560.0, 0.0)));

        // Active fullscreen on DP-1 only: DP-2's fullscreen workspace
        // is inactive (another workspace is shown there), and DP-1's
        // second workspace is not fullscreen.
        let frame = json!({"workspaces": [
            {"id": "1", "output": "DP-1", "active": true, "fullscreen": true},
            {"id": "2", "output": "DP-1", "active": false, "fullscreen": false},
            {"id": "3", "output": "DP-2", "active": false, "fullscreen": true},
            {"id": "4", "output": "DP-2", "active": true, "fullscreen": false},
        ]});
        let set = fullscreen_outputs_from_frame(&frame, &mut outputs).unwrap();
        assert_eq!(set, std::collections::HashSet::from(["DP-1".to_string()]));

        // Fullscreen exits: no active fullscreen workspace anywhere.
        let frame = json!({"workspaces": [
            {"id": "1", "output": "DP-1", "active": true, "fullscreen": false},
        ]});
        let set = fullscreen_outputs_from_frame(&frame, &mut outputs).unwrap();
        assert!(set.is_empty());
    }

    #[test]
    fn bar_hidden_margins_park_offscreen_on_the_anchored_edge() {
        let rect = bar_geom::SlotRect {
            x: 100.0,
            y: 4.0,
            width: 200.0,
            height: 36.0,
        };
        let (top_m, right, bottom_m, left) = bar_hidden_margins(rect, true);
        assert_eq!(top_m, px(-52.0));
        assert_eq!((right, bottom_m, left), (px(0.0), px(0.0), px(100.0)));
        let (top_m, right, bottom_m, left) = bar_hidden_margins(rect, false);
        assert_eq!((top_m, right, left), (px(0.0), px(0.0), px(100.0)));
        assert_eq!(bottom_m, px(-52.0));
    }

    #[test]
    fn subscribe_retry_recovers_fast_and_caps() {
        // A live subscription whose daemon restarted must reattach in 250 ms,
        // not sit out a multi-second backoff; failed connects cap at 2 s.
        let mut delay = SUBSCRIBE_RETRY_MIN;
        delay = subscribe_delay(false, delay);
        assert_eq!(delay, Duration::from_millis(500));
        delay = subscribe_delay(false, delay);
        assert_eq!(delay, Duration::from_millis(1000));
        delay = subscribe_delay(false, delay);
        assert_eq!(delay, SUBSCRIBE_RETRY_MAX);
        delay = subscribe_delay(false, delay);
        assert_eq!(delay, SUBSCRIBE_RETRY_MAX);
        assert_eq!(subscribe_delay(true, delay), SUBSCRIBE_RETRY_MIN);
    }

    #[test]
    fn brightness_arms_then_flashes_on_advance() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.apply_osd_frame(&json!({"brightness": {"seq": 1, "value": 0.5}}), t0);
        assert_eq!(shared.flashing, None);
        shared.tick(t0 + Duration::from_millis(800));
        assert!(shared.is_armed(OsdKind::Brightness));
        shared.apply_osd_frame(&json!({"brightness": {"seq": 2, "value": 0.7}}), t0);
        assert_eq!(shared.flashing, Some(OsdKind::Brightness));
        assert_eq!(shared.brightness, 0.7);
    }

    #[test]
    fn preview_bypasses_grace_and_preview_seq_flashes_volume() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.flash(OsdKind::Volume, true, t0);
        assert_eq!(shared.flashing, Some(OsdKind::Volume));
        let mut other = Shared::default();
        other.apply_osd_frame(&json!({"previewSeq": 1}), t0);
        other.apply_osd_frame(&json!({"previewSeq": 2}), t0);
        assert_eq!(other.flashing, Some(OsdKind::Volume));
    }

    #[test]
    fn lock_frame_flashes_and_stores_state() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.apply_osd_frame(&json!({"lock": {"seq": 1, "key": "caps", "on": true}}), t0);
        assert_eq!(shared.flashing, None);
        shared.apply_osd_frame(&json!({"lock": {"seq": 2, "key": "num", "on": false}}), t0);
        assert_eq!(shared.flashing, Some(OsdKind::Lock));
        assert_eq!(shared.lock_key, "num");
        assert!(!shared.lock_on);
        assert_eq!(lock_glyph("caps"), "\u{21ea}");
        assert_eq!(lock_glyph("bogus"), "");
        assert_eq!(lock_text("scroll", true), t("Scroll Lock On").to_string());
    }

    #[test]
    fn wm_layout_change_flashes_after_arm() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.apply_wm_frame(&json!({"keyboardLayout": "us"}), t0);
        shared.tick(t0 + Duration::from_millis(800));
        shared.apply_wm_frame(&json!({"keyboardLayout": "de"}), t0);
        assert_eq!(shared.flashing, Some(OsdKind::Keyboard));
        assert_eq!(shared.layout, "de");
    }

    #[test]
    fn hide_after_dwell() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.flash(OsdKind::Mic, true, t0);
        shared.tick(t0 + Duration::from_millis(500));
        assert_eq!(shared.flashing, Some(OsdKind::Mic));
        shared.tick(t0 + Duration::from_millis(1100));
        assert_eq!(shared.flashing, None);
    }

    #[test]
    fn glyph_buckets() {
        assert_eq!(osd_glyph(OsdKind::Volume, 0.0, false), "\u{1f507}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.5, false), "\u{1f509}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.9, false), "\u{1f50a}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.9, true), "\u{1f507}");
        assert_eq!(osd_glyph(OsdKind::Brightness, 0.9, false), "\u{2600}");
        assert_eq!(osd_glyph(OsdKind::Brightness, 0.1, false), "\u{1f319}");
    }
    #[test]
    fn clip_entries_parse_and_split() {
        let frame = json!({"entries": [
            {"id": 3, "kind": "text", "mime": "text/plain", "size": 42, "preview": "hello world", "starred": true},
            {"id": 2, "kind": "image", "mime": "image/png", "size": 9000, "thumb": "/tmp/t.png", "thumbW": 320, "starred": false},
            {"id": 1, "kind": "binary", "mime": "application/pdf", "size": 2048},
            {"kind": "text"}
        ]});
        let entries = parse_clip_entries(&frame);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].preview, "hello world");
        assert!(entries[0].starred);
        assert_eq!(entries[1].thumb, "/tmp/t.png");
        assert_eq!(entries[2].mime, "application/pdf");
    }

    #[test]
    fn clip_layout_clamps_like_qml() {
        let frame = json!({"widthPercent": 200, "heightPercent": 10, "panelRadius": 99});
        let layout = parse_clip_layout(&frame);
        assert_eq!(layout.width_pct, 90.0);
        assert_eq!(layout.height_pct, 24.0);
        assert_eq!(layout.panel_radius, 32.0);
        assert_eq!(layout.card_radius, 9.0);
        let fallback = parse_clip_layout(&json!({}));
        assert_eq!(fallback.width_pct, 65.0);
    }

    #[test]
    fn fuzzy_tiers_and_human_size() {
        assert_eq!(
            fuzzy_score_clip("hello world", "text/plain", "text", "hello"),
            0
        );
        assert_eq!(
            fuzzy_score_clip("hello world", "text/plain", "text", "world"),
            1
        );
        assert_eq!(
            fuzzy_score_clip("hello world", "text/plain", "text", "hlo"),
            2
        );
        assert_eq!(fuzzy_score_clip("hello", "image/png", "image", "png"), 1);
        assert_eq!(fuzzy_score_clip("hello", "text/plain", "text", "zzz"), 99);
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
        assert_eq!(human_size(2097152), "2.0 MB");
    }

    #[test]
    fn selection_clamps_and_preserves_by_id() {
        assert_eq!(clamp_selection(Some(1), &[10, 20, 30], &[30, 20]), Some(1));
        assert_eq!(clamp_selection(Some(2), &[10, 20, 30], &[10]), Some(0));
        assert_eq!(clamp_selection(Some(0), &[10], &[]), None);
        assert_eq!(clamp_selection(None, &[], &[1, 2]), None);
    }
    #[test]
    fn confirm_frame_dedupes_and_validates() {
        let mut shared = Shared::default();
        shared.apply_confirm_frame(&json!({"action": "shutdown", "monitor": "DP-1", "seq": 7}));
        assert_eq!(
            shared.confirm_pending,
            Some(("shutdown".to_string(), "DP-1".to_string()))
        );
        shared.confirm_pending = None;
        // replay of the same seq is ignored
        shared.apply_confirm_frame(&json!({"action": "shutdown", "monitor": "DP-1", "seq": 7}));
        assert_eq!(shared.confirm_pending, None);
        // idle frames never queue
        shared.apply_confirm_frame(&json!({"action": "idle", "seq": 8}));
        assert_eq!(shared.confirm_pending, None);
        // unknown actions ignored
        shared.apply_confirm_frame(&json!({"action": "explode", "seq": 9}));
        assert_eq!(shared.confirm_pending, None);
        shared.apply_confirm_frame(&json!({"action": "logout", "seq": 10}));
        assert_eq!(
            shared.confirm_pending,
            Some(("logout".to_string(), String::new()))
        );
    }
    #[test]
    fn popup_model_dedup_ttl_dnd() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        let frame = |seq: u64, summary: &str, urgency: u64, transient: bool, et: i64| {
            json!({"notifications": [
                {"id": 5, "appName": "App", "summary": summary, "body": "b", "actions": [], "urgency": urgency, "expireTimeout": et, "transient": transient, "arrivalMs": 1000},
                {"id": seq, "appName": "App", "summary": "dup", "body": "b", "actions": [], "urgency": 1, "expireTimeout": et, "transient": transient, "arrivalMs": 900}
            ]})
        };
        shared.apply_notifications_frame(&frame(6, "first", 1, false, -1), t0);
        // record 5 arrived first in stream order handling: both popups present, newest (5) front
        assert_eq!(shared.popups.len(), 2);
        assert_eq!(shared.popups[0].record.id, 5);
        assert!(shared.pending_chime.is_some());
        // same-content resend with a new id replaces the live card
        shared.pending_chime = None;
        shared.apply_notifications_frame(&frame(7, "first", 1, false, -1), t0);
        let dupes = shared
            .popups
            .iter()
            .filter(|p| p.record.summary == "first")
            .count();
        assert_eq!(dupes, 1);
        // critical persists: no deadline
        let mut crit = Shared::default();
        crit.apply_notifications_frame(
            &json!({"notifications": [{"id": 1, "appName": "A", "summary": "s", "body": "", "actions": [], "urgency": 2, "expireTimeout": 100, "arrivalMs": 1}]}),
            t0,
        );
        assert!(crit.popups[0].deadline.is_none());
        // ttl expiry marks leaving and queues transient close
        let mut exp = Shared::default();
        exp.apply_notifications_frame(
            &json!({"notifications": [{"id": 9, "appName": "A", "summary": "s", "body": "", "actions": [], "urgency": 1, "expireTimeout": 100, "transient": true, "arrivalMs": 1}]}),
            t0,
        );
        assert_eq!(exp.popups.len(), 1);
        exp.tick(t0 + Duration::from_millis(150));
        assert_eq!(exp.pending_expire_close, vec![9]);
        assert!(exp.popups[0].leaving_since.is_some());
        exp.tick(t0 + Duration::from_millis(600));
        assert!(exp.popups.is_empty());
        // dnd suppresses popup + chime but records still track
        let mut dnd_shared = Shared {
            dnd: true,
            ..Shared::default()
        };
        dnd_shared.apply_notifications_frame(&frame(8, "quiet", 1, false, -1), t0);
        assert!(dnd_shared.popups.is_empty());
        assert!(dnd_shared.pending_chime.is_none());
        assert_eq!(dnd_shared.notif_records.len(), 2);
    }

    #[test]
    fn arrival_format_and_tz_parse() {
        assert_eq!(parse_tz_offset("+0530"), 19800);
        assert_eq!(parse_tz_offset("-0400"), -14400);
        assert_eq!(parse_tz_offset("junk"), 0);
        // 1700000000000 ms = 2023-11-14T22:13:20Z
        assert_eq!(format_arrival(1700000000000, 0, true), "22:13");
        assert_eq!(format_arrival(1700000000000, 0, false), "10:13 pm");
        assert_eq!(format_arrival(1700000000000, 7200, true), "00:13");
    }

    #[test]
    fn icon_path_searches_theme_dirs() {
        let base = std::env::temp_dir().join("redku-icon-test");
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("icons/hicolor/48x48/apps");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("myapp.png"), b"x").unwrap();
        assert_eq!(
            icon_path_for("myapp", std::slice::from_ref(&base)),
            Some(dir.join("myapp.png"))
        );
        assert_eq!(
            icon_path_for("missing-app", std::slice::from_ref(&base)),
            None
        );
    }
    #[test]
    fn icon_theme_inherits_chain() {
        let base = std::env::temp_dir().join("redku-icon-theme-test");
        let _ = std::fs::remove_dir_all(&base);
        // child theme inherits parent; icon only exists in parent status dir
        let child = base.join("icons/MyTheme");
        let parent_status = base.join("icons/ParentTheme/32x32/status");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&parent_status).unwrap();
        std::fs::write(
            child.join("index.theme"),
            "[Icon Theme]\nName=MyTheme\nInherits=ParentTheme,hicolor\n",
        )
        .unwrap();
        std::fs::write(parent_status.join("dialog-information.svg"), "<svg/>").unwrap();
        let dirs = vec![base.clone()];
        assert_eq!(
            icon_path_in("dialog-information", &dirs, Some("MyTheme")),
            Some(parent_status.join("dialog-information.svg"))
        );
        // unknown theme still falls back to any-theme scan
        assert_eq!(
            icon_path_in("dialog-information", &dirs, Some("NoSuchTheme")),
            Some(parent_status.join("dialog-information.svg"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    fn sample_app(id: &str, name: &str, generic: &str) -> DesktopApp {
        DesktopApp {
            id: id.to_string(),
            name: name.to_string(),
            generic_name: generic.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn request_close_wakes_the_idle_poll() {
        // The OsdView poll parks with no deadline when idle; a close
        // that only set the pending flag sat until an unrelated topic
        // frame arrived (Escape/Enter looked ignored).
        for surface in [
            ShellSurface::Launcher,
            ShellSurface::Clipboard,
            ShellSurface::Power,
            ShellSurface::Confirm,
        ] {
            let hub = WakeHub::new();
            let mut rx = hub.subscribe();
            let mut shared = Shared {
                poll_wake: Some(hub),
                launcher_open: true,
                clip_open: true,
                power_open: true,
                confirm_open: true,
                ..Default::default()
            };
            assert_eq!(shared.next_deadline(Instant::now()), None, "idle parks");
            shared.request_close(surface);
            assert!(rx.try_recv().is_ok(), "{surface:?} close wakes the poll");
            let (open, pending) = match surface {
                ShellSurface::Launcher => (shared.launcher_open, shared.launcher_close_pending),
                ShellSurface::Clipboard => (shared.clip_open, shared.clip_close_pending),
                ShellSurface::Power => (shared.power_open, shared.power_close_pending),
                ShellSurface::Confirm => (shared.confirm_open, shared.confirm_close_pending),
            };
            assert!(!open && pending, "{surface:?} marked closed and pending");
        }
    }

    #[test]
    fn launcher_query_ranks_on_the_keystroke() {
        // Enter right after typing acts on the new query's rows, not
        // the rows the 90 ms tick last computed.
        let shared = Shared::default();
        let apps = vec![
            sample_app("alacritty.desktop", "Alacritty", "Terminal"),
            sample_app("firefox.desktop", "Firefox", "Web Browser"),
        ];
        let mut model = LauncherModel::new(
            apps,
            std::collections::HashSet::new(),
            HashMap::new(),
            &shared,
        );
        assert_eq!(model.sel, Some(0));
        assert!(model.set_query("fire", &shared));
        let row = model.sel.and_then(|index| model.results.get(index));
        assert!(
            matches!(row.map(|row| &row.kind), Some(LaunchKind::App(app)) if app.id == "firefox.desktop"),
            "selection follows the typed query at once"
        );
        assert!(
            !model.set_query("fire", &shared),
            "caret blink is not an edit"
        );
        assert!(!model.refresh(&shared), "tick finds nothing stale");
        assert!(model.set_query("zzzzqqq", &shared));
        assert_eq!(model.sel, None, "no rows, nothing to launch");
    }

    #[test]
    fn launcher_typing_keeps_the_top_row_selected() {
        // "fi" ranks Files first; "fir" moves it below Firefox. The old
        // named clamp followed Files down the list instead of the top.
        let shared = Shared::default();
        let apps = vec![
            sample_app("files.desktop", "Files", ""),
            sample_app("firefox.desktop", "Firefox", ""),
        ];
        let mut model = LauncherModel::new(
            apps,
            std::collections::HashSet::new(),
            HashMap::new(),
            &shared,
        );
        let top_id = |model: &LauncherModel| match model.results.first().map(|row| &row.kind) {
            Some(LaunchKind::App(app)) => app.id.clone(),
            _ => String::new(),
        };
        for query in ["f", "fi", "fir", "fire", "fi", "fil"] {
            model.set_query(query, &shared);
            assert_eq!(model.sel, Some(0), "{query}: top row selected");
        }
        model.set_query("fi", &shared);
        let first = top_id(&model);
        model.set_query("fir", &shared);
        assert_eq!(top_id(&model), "firefox.desktop");
        assert_ne!(first, "", "rows exist");
        assert_eq!(model.sel, Some(0));

        // A picked row is followed by key across a background re-rank.
        model.set_query("fi", &shared);
        let picked = model.move_selection(1).expect("second row");
        let picked_key = model.results[picked].key();
        model.recompute(&shared);
        assert_eq!(model.results[model.sel.unwrap()].key(), picked_key);
        // Typing again re-pins the top.
        model.set_query("f", &shared);
        assert_eq!(model.sel, Some(0));
        assert!(model.hover(1));
        assert!(!model.hover(1), "same row is no change");
        assert!(!model.hover(99), "out of range ignored");
    }

    #[test]
    fn launcher_selection_moves_and_clamps() {
        let shared = Shared::default();
        let apps = vec![
            sample_app("a.desktop", "Alpha", ""),
            sample_app("b.desktop", "Beta", ""),
            sample_app("c.desktop", "Gamma", ""),
        ];
        let mut model = LauncherModel::new(
            apps,
            std::collections::HashSet::new(),
            HashMap::new(),
            &shared,
        );
        assert_eq!(model.move_selection(1), Some(1));
        assert_eq!(model.move_selection(5), Some(2));
        assert_eq!(model.move_selection(-9), Some(0));
    }

    #[test]
    fn spawn_detached_reaps_its_child() {
        let pid = spawn_detached(&["true".to_string()], "").expect("spawn true");
        assert!(pid > 0);
        let stat = format!("/proc/{pid}/stat");
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::path::Path::new(&stat).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !std::path::Path::new(&stat).exists(),
            "launched child is reaped, not left a zombie"
        );
    }

    #[test]
    fn parse_desktop_entry_filters_and_fields() {
        let text = "[Desktop Entry]\nType=Application\nName=Firefox\nGenericName=Web Browser\nIcon=firefox\nCategories=Network;WebBrowser;\nKeywords=web;browser;\nExec=firefox %U\nTerminal=false\nPath=/home/u\n";
        let app = parse_desktop_entry(text, "firefox.desktop").expect("valid entry");
        assert_eq!(app.name, "Firefox");
        assert_eq!(app.generic_name, "Web Browser");
        assert_eq!(app.icon_name, "firefox");
        assert_eq!(app.argv, vec!["firefox"]);
        assert_eq!(app.cwd, "/home/u");
        assert_eq!(app_category_key(&app.categories), "Browser");

        for rejected in [
            "[Desktop Entry]\nName=X\nNoDisplay=true\n",
            "[Desktop Entry]\nName=X\nHidden=true\n",
            "[Desktop Entry]\nType=Link\nName=X\n",
            "[Desktop Action New]\nName=Y\n",
        ] {
            assert!(
                parse_desktop_entry(rejected, "x.desktop").is_none(),
                "{rejected:?}"
            );
        }

        let localized = parse_desktop_entry(
            "[Desktop Entry]\nName[en_US]=Editor\nExec=ed\n",
            "ed.desktop",
        )
        .expect("localized name fallback");
        assert_eq!(localized.name, "Editor");
        assert_eq!(localized.argv, vec!["ed"]);
    }

    #[test]
    fn split_exec_strips_field_codes() {
        let argv = split_exec("foo %f --bar=%u %% %c \"a b\" rest", "My App");
        assert_eq!(argv, vec!["foo", "--bar=", "%", "My App", "a b", "rest"]);
    }

    #[test]
    fn desktop_apps_in_dedups_first_dir_wins() {
        let base = std::env::temp_dir().join("redku-launcher-scan-test");
        let _ = std::fs::remove_dir_all(&base);
        let first = base.join("one/applications");
        let second = base.join("two/applications");
        let second_sub = second.join("sub");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second_sub).unwrap();
        std::fs::write(
            first.join("foo.desktop"),
            "[Desktop Entry]\nName=First\nExec=one\n",
        )
        .unwrap();
        std::fs::write(
            second.join("foo.desktop"),
            "[Desktop Entry]\nName=Second\nExec=two\n",
        )
        .unwrap();
        std::fs::write(
            second_sub.join("baz.desktop"),
            "[Desktop Entry]\nName=Baz\nExec=baz\nNoDisplay=true\n",
        )
        .unwrap();
        let dirs = vec![base.join("one"), base.join("two")];
        let apps = desktop_apps_in(&dirs);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "foo.desktop");
        assert_eq!(apps[0].name, "First");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rank_apps_tiers_usage_and_hidden() {
        let apps = vec![
            sample_app("firefox.desktop", "Firefox", "Web Browser"),
            sample_app("org.gnome.Files.desktop", "Files", "File Manager"),
            sample_app("firetools.desktop", "Fire Tools", ""),
        ];
        let mut usage = HashMap::new();
        usage.insert("firefox.desktop".to_string(), 5);
        usage.insert("org.gnome.Files.desktop".to_string(), 9);
        let hidden = std::collections::HashSet::new();

        // Empty query: usage first, then name.
        let ranked = rank_apps(&apps, &hidden, &usage, "");
        assert_eq!(ranked[0], 1, "Files has the highest usage");
        assert_eq!(ranked[1], 0);

        // Prefix tier beats the usage tiebreak order.
        let ranked = rank_apps(&apps, &hidden, &usage, "fire");
        assert_eq!(ranked, vec![0, 2]);

        // Subsequence tier still matches.
        let ranked = rank_apps(&apps, &hidden, &usage, "ffox");
        assert_eq!(ranked, vec![0]);

        // Generic name is a searchable field.
        let ranked = rank_apps(&apps, &hidden, &usage, "browser");
        assert_eq!(ranked, vec![0]);

        let mut hidden = std::collections::HashSet::new();
        hidden.insert("firefox.desktop".to_string());
        let ranked = rank_apps(&apps, &hidden, &usage, "fire");
        assert_eq!(ranked, vec![2]);
    }

    #[test]
    fn routing_and_numeric_guards() {
        assert_eq!(
            route_launcher_query("= 1+2"),
            (LaunchRoute::Calc, "1+2".to_string())
        );
        assert_eq!(
            route_launcher_query("/lock"),
            (LaunchRoute::Actions, "lock".to_string())
        );
        assert_eq!(
            route_launcher_query("fire"),
            (LaunchRoute::Fanout, "fire".to_string())
        );

        for numeric in ["2+2", ".5", "-3", "(1", "sqrt(4)", "pi*2", "log2(8)", "+.5"] {
            assert!(looks_numeric(numeric), "{numeric} should look numeric");
        }
        for not_numeric in ["route66", "sine", "expert", "", "firefox"] {
            assert!(!looks_numeric(not_numeric), "{not_numeric} must not");
        }

        assert_eq!(calc_expr_for("=1+2").as_deref(), Some("1+2"));
        assert_eq!(calc_expr_for("1+2").as_deref(), Some("1+2"));
        assert_eq!(calc_expr_for("fire"), None);
        assert_eq!(calc_expr_for("/"), None);
        assert_eq!(calc_expr_for("="), None);
    }

    #[test]
    fn build_results_fanout_merges_and_hides_windows() {
        let apps = vec![sample_app("firefox.desktop", "Firefox", "Web Browser")];
        let windows = vec![WinData {
            id: "0x1".to_string(),
            title: "GitHub — Firefox".to_string(),
            app_id: "firefox".to_string(),
            workspace: "1".to_string(),
        }];
        let hidden = std::collections::HashSet::new();
        let special = std::collections::HashSet::new();
        let usage = HashMap::new();
        let caps = HashMap::new();

        // App row present: the duplicate window row is hidden.
        let rows = build_launcher_results(
            "fire", &apps, &hidden, &usage, &windows, &special, &caps, None,
        );
        assert_eq!(rows.len(), 1);
        assert!(matches!(rows[0].kind, LaunchKind::App(_)));

        // App hidden by config: the window row surfaces instead.
        let mut hidden = std::collections::HashSet::new();
        hidden.insert("firefox.desktop".to_string());
        let rows = build_launcher_results(
            "fire", &apps, &hidden, &usage, &windows, &special, &caps, None,
        );
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0].kind, LaunchKind::Window(addr) if addr == "0x1"));

        // Windows on special workspaces never surface.
        let mut special = std::collections::HashSet::new();
        special.insert("1".to_string());
        let rows = build_launcher_results(
            "fire", &apps, &hidden, &usage, &windows, &special, &caps, None,
        );
        assert!(rows.is_empty());

        // A settled calc result outranks everything in the fan-out.
        let calc = ("2+2".to_string(), "4".to_string());
        let rows = build_launcher_results(
            "2+2",
            &apps,
            &hidden,
            &usage,
            &windows,
            &std::collections::HashSet::new(),
            &caps,
            Some(&calc),
        );
        assert!(!rows.is_empty());
        assert!(matches!(&rows[0].kind, LaunchKind::Calc(result) if result == "4"));
        assert_eq!(rows[0].score, -10);
    }

    #[test]
    fn build_results_routes_calc_and_actions() {
        let apps: Vec<DesktopApp> = Vec::new();
        let windows: Vec<WinData> = Vec::new();
        let hidden = std::collections::HashSet::new();
        let special = std::collections::HashSet::new();
        let usage = HashMap::new();

        let calc = ("1+2".to_string(), "3".to_string());
        let rows = build_launcher_results(
            "=1+2",
            &apps,
            &hidden,
            &usage,
            &windows,
            &special,
            &HashMap::new(),
            Some(&calc),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "3");
        assert_eq!(rows[0].subtitle, "1+2");

        // Unsettled calc shows nothing yet.
        let rows = build_launcher_results(
            "=1+2",
            &apps,
            &hidden,
            &usage,
            &windows,
            &special,
            &HashMap::new(),
            None,
        );
        assert!(rows.is_empty());

        // Caps-gated actions hide without the capability.
        let rows = build_launcher_results(
            "/game",
            &apps,
            &hidden,
            &usage,
            &windows,
            &special,
            &HashMap::new(),
            None,
        );
        assert!(rows.is_empty(), "game mode needs liveConfigEval");
        let mut caps = HashMap::new();
        caps.insert("liveConfigEval".to_string(), true);
        let rows = build_launcher_results(
            "/game", &apps, &hidden, &usage, &windows, &special, &caps, None,
        );
        assert_eq!(rows.len(), 1);
        assert!(matches!(&rows[0].kind, LaunchKind::Action(id) if *id == "toggle-game-mode"));
    }

    #[test]
    fn parse_calc_result_strips_prefixes() {
        assert_eq!(parse_calc_result("= 42\n").as_deref(), Some("42"));
        assert_eq!(parse_calc_result("\u{2248} 3.14").as_deref(), Some("3.14"));
        assert_eq!(parse_calc_result("7"), Some("7".to_string()));
        assert_eq!(parse_calc_result(""), None);
        assert_eq!(parse_calc_result("  \n"), None);
    }

    #[test]
    fn usage_and_hidden_parsing() {
        let usage = parse_usage("{\"a.desktop\": 3, \"b.desktop\": 1, \"bad\": \"x\"}");
        assert_eq!(usage.get("a.desktop"), Some(&3));
        assert_eq!(usage.get("b.desktop"), Some(&1));
        assert!(!usage.contains_key("bad"));
        assert!(parse_usage("not json").is_empty());

        let hidden = parse_hidden_apps("{\"hiddenApps\": [\"x.desktop\", 4]}");
        assert!(hidden.contains("x.desktop"));
        assert_eq!(hidden.len(), 1);
    }

    #[test]
    fn action_catalog_is_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for entry in ACTION_CATALOG {
            assert!(seen.insert(entry.id), "duplicate action id {}", entry.id);
            assert!(!entry.name.is_empty(), "{} missing name", entry.id);
            assert!(!entry.exec.is_empty(), "{} has empty exec", entry.id);
            assert!(
                ["System", "Appearance", "Tools", "Media", "Settings"].contains(&entry.category),
                "{} has unknown category {}",
                entry.id,
                entry.category
            );
        }
        assert_eq!(ACTION_CATALOG.len(), 22);
    }

    #[test]
    fn thumbs_follow_live_popups_and_clipboard_entries() {
        let mut shared = Shared::default();
        let notif_key = thumb::ThumbKey {
            path: std::path::PathBuf::from("/tmp/redku-test-notif.png"),
            max_px: thumb::NOTIF_IMAGE_PX,
        };
        let clip_key = thumb::ThumbKey {
            path: std::path::PathBuf::from("/tmp/redku-test-clip.png"),
            max_px: thumb::CLIP_IMAGE_PX,
        };
        shared.thumbs.insert(
            notif_key.clone(),
            thumb::ThumbRef::Passthrough(notif_key.path.clone()),
        );
        shared.thumbs.insert(
            clip_key.clone(),
            thumb::ThumbRef::Passthrough(clip_key.path.clone()),
        );
        shared.entries = vec![ClipEntryData {
            id: 1,
            kind: "image".to_string(),
            mime: "image/png".to_string(),
            size: 1,
            preview: String::new(),
            thumb: "/tmp/redku-test-clip.png".to_string(),
            starred: false,
        }];

        let t0 = Instant::now();
        shared.apply_notifications_frame(
            &json!({"notifications": [{
                "id": 7,
                "appName": "rig",
                "summary": "hi",
                "imagePath": "/tmp/redku-test-notif.png"
            }]}),
            t0,
        );
        assert!(
            shared.thumbs.contains(&notif_key),
            "live popup keeps its image cached"
        );
        assert!(
            shared.thumbs.contains(&clip_key),
            "live clipboard entry keeps its thumbnail cached"
        );

        // The record vanishes and the leaving card drops out: its
        // image must be released, the clipboard thumbnail stays.
        shared.apply_notifications_frame(&json!({"notifications": []}), t0);
        shared.tick(t0 + Duration::from_secs(6));
        shared.tick(t0 + Duration::from_secs(7));
        assert!(shared.popups.is_empty(), "popup fully left");
        assert!(
            !shared.thumbs.contains(&notif_key),
            "image released when its popup leaves"
        );
        assert!(shared.thumbs.contains(&clip_key));
        assert_eq!(
            shared.thumbs.take_removals(),
            vec![std::path::PathBuf::from("/tmp/redku-test-notif.png")],
            "released pass-through queues GPUI asset removal"
        );
    }

    #[test]
    fn animation_active_tracks_prog_and_popups() {
        let mut shared = Shared::default();
        assert!(!shared.animation_active(), "idle surface");

        shared.flashing = Some(OsdKind::Volume);
        assert!(shared.animation_active(), "fading in");
        shared.prog = 1.0;
        assert!(!shared.animation_active(), "settled shown");
        shared.flashing = None;
        assert!(shared.animation_active(), "fading out");
        shared.prog = 0.0;
        assert!(!shared.animation_active());

        shared.popups.push(PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: Instant::now(),
            deadline: Some(Instant::now() + Duration::from_secs(5)),
            ttl_ms: 5000,
            leaving_since: None,
        });
        // Popup countdown/leaving must not drive OSD animation: the
        // popup views pace themselves, OSD windows would otherwise
        // redraw at vsync for the whole notification lifetime.
        assert!(!shared.animation_active(), "countdown does not drive OSD");
        shared.popups[0].deadline = None;
        assert!(!shared.animation_active(), "settled popup card");
        shared.popups[0].leaving_since = Some(Instant::now());
        assert!(!shared.animation_active(), "leaving does not drive OSD");
    }

    #[test]
    fn icon_cache_memoizes_resolution() {
        let mut shared = Shared::default();
        assert_eq!(shared.icon_for(""), None);
        shared.icon_cache.insert(
            "probe-icon".to_string(),
            Some(std::path::PathBuf::from("/probe/icon.png")),
        );
        assert_eq!(
            shared.icon_for("probe-icon"),
            Some(std::path::PathBuf::from("/probe/icon.png"))
        );
    }

    #[test]
    fn power_items_are_well_formed() {
        let mut seen = std::collections::HashSet::new();
        for (id, label, _glyph) in POWER_ITEMS {
            assert!(seen.insert(*id), "duplicate power item {id}");
            assert!(!label.is_empty());
        }
        assert_eq!(POWER_ITEMS[POWER_DEFAULT_SEL].0, "shutdown");
        assert!(POWER_ITEMS.iter().any(|(id, _, _)| *id == "lock"));
        assert!(POWER_ITEMS.iter().any(|(id, _, _)| *id == "cancel"));
    }

    #[test]
    fn toggle_frames_count_and_keep_the_target_monitor() {
        let mut shared = Shared::default();
        shared.apply_launcher_ui_frame(&json!({"action": "toggle", "monitor": "DP-2"}));
        shared.apply_launcher_ui_frame(&json!({"action": "toggle", "monitor": ""}));
        assert_eq!(
            shared.launcher_toggle_count, 2,
            "two quick presses stay two events"
        );
        assert_eq!(
            shared.launcher_monitor, "DP-2",
            "empty monitor does not erase the target"
        );
        assert!(
            !Shared::take_toggle(&mut shared.launcher_toggle_count),
            "two toggles net to no change"
        );
        assert_eq!(shared.launcher_toggle_count, 0, "drained");

        shared.apply_launcher_ui_frame(&json!({"action": "toggle", "monitor": "DP-2"}));
        assert!(Shared::take_toggle(&mut shared.launcher_toggle_count));
        shared.apply_launcher_ui_frame(&json!({"action": "toggle"}));
        shared.apply_launcher_ui_frame(&json!({"action": "toggle"}));
        shared.apply_launcher_ui_frame(&json!({"action": "toggle"}));
        assert!(
            Shared::take_toggle(&mut shared.launcher_toggle_count),
            "three toggles leave the surface toggled"
        );

        shared.apply_clipboard_ui_frame(&json!({"action": "toggle", "monitor": "DP-1"}));
        shared.apply_power_ui_frame(&json!({"action": "toggle", "monitor": "DP-1"}));
        assert_eq!(shared.clip_toggle_count, 1);
        assert_eq!(shared.clip_monitor, "DP-1");
        assert_eq!(shared.power_toggle_count, 1);
        assert_eq!(shared.power_monitor, "DP-1");
        // Unknown frames (and the retired idle frame) are ignored.
        shared.apply_launcher_ui_frame(&json!({"action": "idle", "seq": 4}));
        assert_eq!(shared.launcher_toggle_count, 0);
    }

    #[test]
    fn warm_surfaces_are_invisible_background_and_non_interactive() {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: Default::default(),
                size: Size::new(px(2560.), px(1440.)),
            })),
            kind: WindowKind::LayerShell(LayerShellOptions {
                namespace: "launcher".to_string(),
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                exclusive_zone: Some(px(-1.)),
                exclusive_edge: None,
                margin: None,
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
            }),
            ..Default::default()
        };
        let hardened = harden_warm_options(options);
        match hardened.kind {
            WindowKind::LayerShell(layer) => {
                assert_eq!(layer.layer, Layer::Background);
                assert_eq!(layer.keyboard_interactivity, KeyboardInteractivity::None);
                // Warm copies are hardened back to a neutral exclusive
                // zone; the real fullscreen windows use -1 so their dim
                // backdrop covers the bar strip too.
                assert_eq!(layer.exclusive_zone, Some(px(0.)));
            }
            _ => panic!("warm surfaces must stay layer-shell"),
        }
        match hardened.window_bounds {
            Some(WindowBounds::Windowed(bounds)) => {
                assert_eq!(bounds.size.width, px(1.));
                assert_eq!(bounds.size.height, px(1.));
            }
            _ => panic!("warm surfaces must be a 1x1 windowed surface"),
        }
    }

    fn popup_entry(
        id: u32,
        app: &str,
        summary: &str,
        body: &str,
        actions: Vec<(String, String)>,
    ) -> PopupEntry {
        PopupEntry {
            record: NotifRecordData {
                id,
                app_name: app.to_string(),
                summary: summary.to_string(),
                body: body.to_string(),
                actions,
                ..Default::default()
            },
            arrived_at: Instant::now() - Duration::from_secs(1),
            deadline: None,
            ttl_ms: 0,
            leaving_since: None,
        }
    }

    fn headless_region(
        cx: &mut gpui::AsyncApp,
        window: gpui::WindowHandle<NotifPopupView>,
    ) -> Result<Option<Bounds<Pixels>>, String> {
        cx.update(|app_cx| window.update(app_cx, |view, _window, _cx| *view.input_region.borrow()))
            .map_err(|err| format!("read input region: {err:#}"))
    }

    fn headless_card_bounds(
        cx: &mut gpui::AsyncApp,
        window: gpui::WindowHandle<NotifPopupView>,
    ) -> Result<Vec<Bounds<Pixels>>, String> {
        cx.update(|app_cx| {
            window.update(app_cx, |view, _window, _cx| {
                view.card_bounds.borrow().clone()
            })
        })
        .map_err(|err| format!("read card bounds: {err:#}"))
    }

    fn headless_redraw(
        cx: &mut gpui::AsyncApp,
        window: gpui::WindowHandle<NotifPopupView>,
        wcx: &mut gpui::AsyncWindowContext,
    ) -> Result<(), String> {
        cx.update(|app_cx| window.update(app_cx, |_view, _window, cx| cx.notify()))
            .map_err(|err| format!("notify popup view: {err:#}"))?;
        wcx.update(|window, app_cx| {
            let clear = window.draw(app_cx);
            clear.clear(app_cx);
        })
        .map_err(|err| format!("redraw popup window: {err:#}"))
    }

    /// Drives the real `NotifPopupView` render path on GPUI's headless
    /// platform: real layout, text shaping, entity rendering and
    /// `on_children_prepainted` input-region bookkeeping on a 400x1408
    /// surface. A child test process is spawned because gpui_platform's
    /// headless application is process-global.
    #[test]
    fn notifications_render_wrap_grow_scroll_and_clear_headlessly() {
        const ENV: &str = "REDKU_HEADLESS_NOTIF_LAYOUT";
        if std::env::var(ENV).as_deref() == Ok("1") {
            run_headless_notification_layout_scenario();
            return;
        }
        let module = module_path!()
            .split_once("::")
            .map_or(module_path!(), |(_, module)| module);
        let test_name =
            format!("{module}::notifications_render_wrap_grow_scroll_and_clear_headlessly");
        let output =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", &test_name, "--nocapture"])
                .env(ENV, "1")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("WAYLAND_SOCKET")
                .env_remove("DISPLAY")
                .output()
                .expect("spawn headless layout child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "headless notification layout scenario failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    fn run_headless_notification_layout_scenario() {
        use std::cell::Cell;
        let completed = std::rc::Rc::new(Cell::new(false));
        let outcome: std::rc::Rc<std::cell::RefCell<Option<Result<(), String>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let shared = std::rc::Rc::new(std::cell::RefCell::new(Shared::default()));
        shared.borrow_mut().notif_position = "Right".to_string();
        let long_body = "This notification body is deliberately long so that it wraps \
                         over many lines and must remain completely readable once the card \
                         is expanded. "
            .repeat(4);
        shared.borrow_mut().popups = vec![popup_entry(
            1,
            "A Long Application Name That Wraps",
            "Summary text also wraps instead of clipping",
            &long_body,
            vec![(
                "reply".to_string(),
                "Reply with a deliberately long action label that should wrap".to_string(),
            )],
        )];
        let bounds = Bounds::new(point(px(0.), px(0.)), Size::new(px(2560.), px(1440.)));
        let options = popup_window_options(None, bounds, "Right", 0.0);
        let surface_size = popup_surface_size(bounds.size, 0.0);
        let surface_h = f32::from(surface_size.height);
        let holder: std::rc::Rc<std::cell::RefCell<Option<gpui::AsyncWindowContext>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));

        let completed_for_run = std::rc::Rc::clone(&completed);
        let outcome_for_run = std::rc::Rc::clone(&outcome);
        let shared_for_run = std::rc::Rc::clone(&shared);
        let holder_for_run = std::rc::Rc::clone(&holder);
        gpui_platform::headless()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                cx.spawn(async move |cx: &mut gpui::AsyncApp| {
                    macro_rules! require {
                        ($cond:expr, $($arg:tt)*) => {{
                            let passed: bool = $cond;
                            if !passed {
                                return Err(format!($($arg)*));
                            }
                        }};
                    }
                    let result: Result<(), String> = async {
                        let window = cx
                            .update(|app_cx| {
                                let shared = std::rc::Rc::clone(&shared_for_run);
                                let holder = std::rc::Rc::clone(&holder_for_run);
                                app_cx.open_window(options, move |window, cx| {
                                    *holder.borrow_mut() = Some(window.to_async(cx));
                                    cx.new(|cx| {
                                        NotifPopupView::new(
                                            window,
                                            cx,
                                            shared,
                                            0,
                                            surface_size,
                                            "Right".to_string(),
                                            0.0,
                                        )
                                    })
                                })
                            })
                            .await
                            .map_err(|err| format!("open headless window: {err:#}"))?;
                        let mut wcx = holder_for_run
                            .borrow_mut()
                            .take()
                            .ok_or_else(|| "missing AsyncWindowContext".to_string())?;

                        // Exercise the exact GPUI shaper behind overflow detection
                        // with real font shaping, including a long unbreakable URL.
                        wcx.update(|window, _app_cx| -> Result<(), String> {
                            if body_overflows("", window, "Space Grotesk") {
                                return Err("empty body must not overflow".into());
                            }
                            if body_overflows("Short single line body.", window, "Space Grotesk") {
                                return Err("short body must not overflow".into());
                            }
                            let wrapped = "wrapping notification body text ".repeat(12);
                            if !body_overflows(&wrapped, window, "Space Grotesk") {
                                return Err("multi-line body must overflow".into());
                            }
                            let url = format!("https://example.invalid/{}", "x".repeat(400));
                            if !body_overflows(&url, window, "Space Grotesk") {
                                return Err("long unbreakable URL must overflow".into());
                            }
                            Ok(())
                        })
                        .map_err(|err| format!("window update: {err:#}"))??;

                        let collapsed = headless_region(cx, window)?
                            .ok_or_else(|| "no input region after initial paint".to_string())?;
                        require!(
                            collapsed.size.width == px(400.),
                            "collapsed region width {} != 400",
                            collapsed.size.width
                        );
                        require!(
                            collapsed.size.height > px(60.) && collapsed.size.height < px(320.),
                            "collapsed long-body card height {} outside sane bounds",
                            collapsed.size.height
                        );

                        shared_for_run.borrow_mut().popups_expanded.insert(1);
                        headless_redraw(cx, window, &mut wcx)?;
                        let expanded = headless_region(cx, window)?
                            .ok_or_else(|| "no input region after expand".to_string())?;
                        require!(
                            expanded.size.height >= collapsed.size.height + px(60.),
                            "expand did not grow the card enough: {} -> {}",
                            collapsed.size.height,
                            expanded.size.height
                        );
                        // Collapsing returns both the card and the hit area to
                        // their compact measured height with no stale growth.
                        shared_for_run.borrow_mut().popups_expanded.remove(&1);
                        headless_redraw(cx, window, &mut wcx)?;
                        let recollapsed = headless_region(cx, window)?
                            .ok_or_else(|| "no input region after collapse".to_string())?;
                        require!(
                            (f32::from(recollapsed.size.height) - f32::from(collapsed.size.height))
                                .abs()
                                <= 1.0,
                            "collapse did not restore the compact height: {} -> {}",
                            collapsed.size.height,
                            recollapsed.size.height
                        );

                        // A very long single word must wrap and expand too.
                        shared_for_run.borrow_mut().popups_expanded.clear();
                        shared_for_run.borrow_mut().popups = vec![popup_entry(
                            2,
                            "URL App",
                            "Link",
                            &format!("https://example.invalid/{}", "W".repeat(360)),
                            Vec::new(),
                        )];
                        headless_redraw(cx, window, &mut wcx)?;
                        let url_collapsed = headless_region(cx, window)?
                            .ok_or_else(|| "no input region for URL".to_string())?;
                        shared_for_run.borrow_mut().popups_expanded.insert(2);
                        headless_redraw(cx, window, &mut wcx)?;
                        let url_expanded = headless_region(cx, window)?
                            .ok_or_else(|| "no input region for expanded URL".to_string())?;
                        require!(
                            url_expanded.size.height >= url_collapsed.size.height + px(30.),
                            "long-word expand did not grow: {} -> {}",
                            url_collapsed.size.height,
                            url_expanded.size.height
                        );

                        // Twenty toasts must cap at the surface height (scrollable)
                        // instead of painting past the output or clipping the stack.
                        shared_for_run.borrow_mut().popups_expanded.clear();
                        shared_for_run.borrow_mut().popups = (10..30)
                            .map(|id| {
                                popup_entry(
                                    id,
                                    "App",
                                    &format!("Toast {id}"),
                                    "Body line that wraps across the card width.",
                                    Vec::new(),
                                )
                            })
                            .collect();
                        headless_redraw(cx, window, &mut wcx)?;
                        let many = headless_region(cx, window)?
                            .ok_or_else(|| "no input region for many cards".to_string())?;
                        require!(
                            many.size.height <= px(surface_h) + px(0.5),
                            "many-card region {} exceeds surface {}",
                            many.size.height,
                            surface_h
                        );
                        require!(
                            many.size.height >= px(surface_h - 96.),
                            "many-card region {} should nearly fill the scroll viewport {}",
                            many.size.height,
                            surface_h
                        );
                        // Intrinsic card height (flex_shrink_0): the scroll column
                        // must not compress the 20 cards to fit the viewport, so
                        // every card keeps its measured height and consecutive
                        // cards never overlap.
                        let card_bounds = headless_card_bounds(cx, window)?;
                        require!(
                            card_bounds.len() == 20,
                            "expected 20 prepainted cards, got {}",
                            card_bounds.len()
                        );
                        for (index, card) in card_bounds.iter().enumerate() {
                            let height = f32::from(card.size.height);
                            require!(
                                height >= 60.0,
                                "card {index} was flex-shrunk to {height}px: {card:?}"
                            );
                        }
                        for pair in card_bounds.windows(2) {
                            let top = f32::from(pair[0].origin.y);
                            let bottom = top + f32::from(pair[0].size.height);
                            let next_top = f32::from(pair[1].origin.y);
                            require!(
                                next_top >= bottom - 0.5,
                                "cards overlap: card ends at {bottom}, next starts at {next_top}"
                            );
                        }

                        // Short toasts keep their compact card height.
                        shared_for_run.borrow_mut().popups =
                            vec![popup_entry(99, "App", "Short", "Hi", Vec::new())];
                        headless_redraw(cx, window, &mut wcx)?;
                        let short = headless_region(cx, window)?
                            .ok_or_else(|| "no input region for short card".to_string())?;
                        require!(
                            short.size.height > px(30.) && short.size.height < px(150.),
                            "short card height {} changed unexpectedly",
                            short.size.height
                        );

                        // Removing every popup clears the hit area immediately.
                        shared_for_run.borrow_mut().popups.clear();
                        headless_redraw(cx, window, &mut wcx)?;
                        require!(
                            headless_region(cx, window)?.is_none(),
                            "empty popup stack must clear the input region"
                        );
                        Ok(())
                    }
                    .await;
                    *outcome_for_run.borrow_mut() = Some(result);
                    completed_for_run.set(true);
                    cx.update(|app_cx| app_cx.quit());
                })
                .detach();
            });
        assert!(completed.get(), "headless layout scenario did not complete");
        let failure = {
            let guard = outcome.borrow();
            guard
                .as_ref()
                .and_then(|result| result.as_ref().err().cloned())
        };
        if let Some(err) = failure {
            panic!("headless layout scenario failed: {err}");
        }
    }

    #[test]
    fn popup_window_unthrottles_frames_and_spans_available_height() {
        let bounds = Bounds::new(point(px(0.), px(0.)), Size::new(px(2560.), px(1440.)));
        let options = popup_window_options(None, bounds, "Right", 0.0);
        assert!(
            options.inactive_frame_interval.is_none(),
            "focused=false layer toasts must not hit the 30 fps inactive cap"
        );
        assert!(options.low_power_frame_interval.is_none());
        assert!(options.thermal_frame_interval.is_none());
        assert!(!options.focus);
        match options.kind {
            WindowKind::LayerShell(layer) => {
                assert_eq!(layer.keyboard_interactivity, KeyboardInteractivity::None);
                assert_eq!(layer.anchor, Anchor::TOP | Anchor::RIGHT);
                // User config (notification_position Right,
                // popup_window_margins 0): QML NotificationPopups
                // floats the 400px column 16px off the corner
                // (inset + margin); the compositor shifts it below
                // the bar's exclusive zone, so it never overlaps
                // the bar or tray.
                assert_eq!(layer.margin, Some((px(16.), px(16.), px(0.), px(0.))));
                assert_eq!(layer.exclusive_zone, Some(px(0.)));
            }
            _ => panic!("notification popup must stay layer-shell"),
        }
        match options.window_bounds {
            Some(WindowBounds::Windowed(b)) => {
                assert_eq!(b.size.width, px(400.));
                assert_eq!(b.size.height, px(1408.));
            }
            _ => panic!("popup window must be windowed with the full stack height"),
        }

        let bottom = popup_window_options(None, bounds, "BottomRight", 8.0);
        match bottom.kind {
            WindowKind::LayerShell(layer) => {
                assert_eq!(layer.anchor, Anchor::BOTTOM | Anchor::RIGHT);
                assert_eq!(layer.margin, Some((px(0.), px(24.), px(24.), px(0.))));
            }
            _ => panic!("layer shell"),
        }
        match bottom.window_bounds {
            Some(WindowBounds::Windowed(b)) => {
                assert_eq!(b.size.height, px(1440. - 48.));
            }
            _ => panic!("windowed"),
        }
    }

    fn test_text_system() -> WindowTextSystem {
        let text_system = gpui::TextSystem::new(Arc::new(gpui::NoopTextSystem::new()));
        WindowTextSystem::new(Arc::new(text_system))
    }

    #[test]
    fn body_overflows_shapes_text_including_long_words_and_wide_glyphs() {
        let text_system = test_text_system();
        let style = TextStyle::default();
        let fam = "Space Grotesk";
        assert!(!body_overflows_with("", &text_system, &style, fam));
        assert!(!body_overflows_with(
            "short body",
            &text_system,
            &style,
            fam
        ));
        // At the 14px card body size the Noop shaper fits 85 ASCII
        // glyphs in two 374px lines; 90 spill to a third line.
        assert!(!body_overflows_with(
            &"a".repeat(85),
            &text_system,
            &style,
            fam
        ));
        assert!(body_overflows_with(
            &"a".repeat(90),
            &text_system,
            &style,
            fam
        ));
        // A long unbreakable URL wraps at glyph boundaries and is detected.
        let url = format!("https://example.com/{}", "x".repeat(240));
        assert!(body_overflows_with(&url, &text_system, &style, fam));
        // 60 wide glyphs count as 60 chars (the old estimator said 2 lines)
        // but occupy 3 shaped lines in a double-width font.
        assert!(body_overflows_with(
            &"\u{1f600}".repeat(60),
            &text_system,
            &style,
            fam
        ));
    }

    #[test]
    fn notification_card_plan_covers_clamp_growth_and_action_reveal() {
        let short = notification_card_plan(true, false, 0, false);
        assert!(!short.expandable);
        assert!(!short.body_clamped);
        assert!(!short.actions_visible);

        let long_collapsed = notification_card_plan(true, true, 0, false);
        assert!(long_collapsed.expandable, "overflow shows the chevron");
        assert!(
            long_collapsed.body_clamped,
            "collapsed long body clamps to 2 lines"
        );
        assert!(!long_collapsed.actions_visible);

        let long_expanded = notification_card_plan(true, true, 2, true);
        assert!(long_expanded.expandable);
        assert!(
            !long_expanded.body_clamped,
            "expanded body shows every line"
        );
        assert!(
            long_expanded.actions_visible,
            "expanded card grows action rows"
        );

        let actions_only = notification_card_plan(true, false, 1, false);
        assert!(actions_only.expandable, "actions alone reveal the chevron");
        assert!(!actions_only.body_clamped);
        assert!(!actions_only.actions_visible);

        let no_body = notification_card_plan(false, false, 0, false);
        assert_eq!(
            no_body,
            NotificationCardPlan {
                expandable: false,
                body_clamped: false,
                actions_visible: false,
            }
        );
    }

    #[test]
    fn popup_input_region_tracks_only_visible_cards_and_clears() {
        let surface = Bounds::new(point(px(0.), px(0.)), Size::new(px(400.), px(1408.)));
        assert!(popup_input_region([].iter(), surface).is_none());

        let card = Bounds::new(point(px(0.), px(40.)), Size::new(px(400.), px(120.)));
        assert_eq!(
            popup_input_region([card].iter(), surface),
            Some(Bounds::new(
                point(px(0.), px(40.)),
                Size::new(px(400.), px(120.))
            ))
        );

        // Cards clipped at the bottom/top only contribute their visible strip.
        let below = Bounds::new(point(px(0.), px(1400.)), Size::new(px(400.), px(80.)));
        assert_eq!(
            popup_input_region([below].iter(), surface),
            Some(Bounds::new(
                point(px(0.), px(1400.)),
                Size::new(px(400.), px(8.))
            ))
        );
        let offscreen = Bounds::new(point(px(0.), px(1500.)), Size::new(px(400.), px(80.)));
        assert!(popup_input_region([offscreen].iter(), surface).is_none());

        // Two cards union into one strip from the first top to the last foot.
        let top = Bounds::new(point(px(0.), px(16.)), Size::new(px(400.), px(100.)));
        let bottom = Bounds::new(point(px(0.), px(130.)), Size::new(px(400.), px(100.)));
        assert_eq!(
            popup_input_region([top, bottom].iter(), surface),
            Some(Bounds::new(
                point(px(0.), px(16.)),
                Size::new(px(400.), px(214.))
            ))
        );

        let mut region = Some(Bounds::new(
            point(px(0.), px(40.)),
            Size::new(px(400.), px(120.)),
        ));
        assert!(clear_popup_input_region(&mut region));
        assert!(region.is_none());
        assert!(!clear_popup_input_region(&mut region), "already clear");
    }

    #[test]
    fn popup_transitions_wake_at_the_deadline_instead_of_the_idle_poll() {
        let now = Instant::now();
        let mut shared = Shared::default();
        assert_eq!(
            shared.next_popup_transition_in(now),
            None,
            "no popups is idle"
        );
        let mut popup = PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: now,
            deadline: Some(now + Duration::from_millis(250)),
            ttl_ms: 5000,
            leaving_since: None,
        };
        shared.popups.push(PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: popup.arrived_at,
            deadline: popup.deadline,
            ttl_ms: popup.ttl_ms,
            leaving_since: popup.leaving_since,
        });
        let wait = shared
            .next_popup_transition_in(now)
            .expect("countdown deadline schedules a wake");
        assert!(
            wait <= Duration::from_millis(250) && wait >= Duration::from_millis(240),
            "deadline wake {wait:?} should target the countdown expiry"
        );
        // While exiting, the wake targets the leave-completion instant.
        popup.deadline = None;
        popup.leaving_since = Some(now - Duration::from_millis(100));
        shared.popups = vec![popup];
        let wait = shared
            .next_popup_transition_in(now)
            .expect("leaving card schedules a removal wake");
        assert!(
            wait <= Duration::from_millis(240) && wait >= Duration::from_millis(230),
            "leave wake {wait:?} should target the exit end (340 ms - 100 ms)"
        );
        // Once the last card is dropped the transparent window still lingers
        // for the unmap hold; the wake targets that hold deadline instead of
        // the 100 ms idle poll.
        shared.popups.clear();
        shared.popup_open = true;
        shared.notif_empty_since = Some(now - Duration::from_millis(100));
        let wait = shared
            .next_popup_transition_in(now)
            .expect("empty open popup surface schedules an unmap wake");
        assert!(
            wait <= Duration::from_millis(320) && wait >= Duration::from_millis(310),
            "unmap wake {wait:?} should target the hold end (420 ms - 100 ms)"
        );
        // After the windows are removed the surface is idle again.
        shared.popup_open = false;
        assert_eq!(shared.next_popup_transition_in(now), None);
        // A popup arriving during the hold cancels the unmap wake and is
        // governed by its own deadline.
        shared.popup_open = true;
        shared.popups.push(PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: now,
            deadline: Some(now + Duration::from_millis(40)),
            ttl_ms: 5000,
            leaving_since: None,
        });
        let wait = shared
            .next_popup_transition_in(now)
            .expect("popup deadline wins over unmap hold");
        assert!(
            wait <= Duration::from_millis(40) && wait >= Duration::from_millis(30),
            "popup deadline wake {wait:?} should not wait for the unmap hold"
        );
    }

    #[test]
    fn popup_animation_requests_frames_only_while_motion_is_in_flight() {
        let now = Instant::now();
        let mut popup = PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: now,
            deadline: None,
            ttl_ms: 0,
            leaving_since: None,
        };
        assert!(!popup_animation_active(&[], now), "no popups is idle");
        assert!(
            popup_animation_active(std::slice::from_ref(&popup), now),
            "fresh arrival animates"
        );
        // A settled persistent card asks for no further vsync frames.
        popup.arrived_at = now - Duration::from_millis(500);
        assert!(
            !popup_animation_active(std::slice::from_ref(&popup), now),
            "settled persistent card must not request frames"
        );
        // A settled card draining its countdown bar does NOT request
        // vsync frames (the 50 ms countdown loop repaints it instead);
        // exit transitions still animate at vsync.
        popup.deadline = Some(now + Duration::from_secs(5));
        assert!(
            !popup_animation_active(std::slice::from_ref(&popup), now),
            "countdown-only card must not request vsync frames"
        );
        popup.deadline = None;
        popup.leaving_since = Some(now - Duration::from_millis(100));
        assert!(
            popup_animation_active(std::slice::from_ref(&popup), now),
            "leaving card animates out"
        );
    }

    #[test]
    fn next_deadline_paces_popup_motion_at_anim_pace() {
        // Popup enter/leave motion must be driven by the 16 ms ingress
        // deadline (the renders no longer request vsync frames), and a
        // settled persistent card must park with no deadline at all.
        let t0 = Instant::now();
        let mut shared = Shared::default();
        assert_eq!(
            shared.next_deadline(t0),
            None,
            "idle surface parks with no deadline"
        );
        shared.popups.push(PopupEntry {
            record: NotifRecordData::default(),
            arrived_at: t0,
            deadline: None,
            ttl_ms: 0,
            leaving_since: None,
        });
        assert_eq!(
            shared.next_deadline(t0),
            Some(Duration::from_millis(16)),
            "entering popup paces at 16ms"
        );
        let settled_at = t0 + Duration::from_millis(POPUP_ENTER_MS + 50);
        assert_eq!(
            shared.next_deadline(settled_at),
            None,
            "settled persistent card parks (no deadline, no arm/hide set)"
        );
        shared.popups[0].leaving_since = Some(settled_at);
        assert_eq!(
            shared.next_deadline(settled_at),
            Some(Duration::from_millis(16)),
            "leaving popup paces at 16ms"
        );
        // The win this pacer buys on a 540 Hz output, in frames per
        // popup enter+leave: ceil(duration/pace) vs duration*540/1000.
        let paced = (POPUP_ENTER_MS + POPUP_LEAVE_MS).div_ceil(16);
        let vsync_540 = (POPUP_ENTER_MS + POPUP_LEAVE_MS) * 540 / 1000;
        assert!(
            vsync_540 >= paced * 8,
            "540 Hz vsync frames ({vsync_540}) must be >=8x paced steps ({paced})"
        );
    }

    #[test]
    fn bounded_slide_pacer_stops_at_its_duration() {
        // The one-shot pacer owes a step only while elapsed < duration:
        // at the bound it stops, so settled launcher/clipboard surfaces
        // receive no timer wakeups (and a zero duration never wakes).
        assert!(anim_step_due(Duration::ZERO, LAUNCHER_SLIDE_MS));
        assert!(anim_step_due(
            Duration::from_millis(LAUNCHER_SLIDE_MS - 1),
            LAUNCHER_SLIDE_MS
        ));
        assert!(!anim_step_due(
            Duration::from_millis(LAUNCHER_SLIDE_MS),
            LAUNCHER_SLIDE_MS
        ));
        assert!(!anim_step_due(
            Duration::from_millis(CLIP_SLIDE_MS + ANIM_PACE_MS),
            CLIP_SLIDE_MS
        ));
        assert!(
            !anim_step_due(Duration::ZERO, 0),
            "zero duration never steps"
        );
        // Steps owed at the ANIM_PACE_MS cadence per slide, vsync frames
        // at 540 Hz: the steps pin the unchanged slide durations too.
        for (dur_ms, expected_steps) in [(LAUNCHER_SLIDE_MS, 12_u64), (CLIP_SLIDE_MS, 14)] {
            let steps = (0..)
                .take_while(|i| anim_step_due(Duration::from_millis(i * ANIM_PACE_MS), dur_ms))
                .count() as u64;
            assert_eq!(steps, expected_steps, "paced steps for {dur_ms}ms slide");
            assert!(
                dur_ms * 540 / 1000 >= steps * 8,
                "540 Hz frames for {dur_ms}ms slide must be >=8x paced steps"
            );
        }
    }

    #[test]
    fn anim_settled_fires_once_at_the_end_of_motion() {
        // Poll computes "animating" after tick, so the wake that reaches
        // the target would paint no final frame (and a settled popup
        // would never start its countdown loop) without the settle
        // edge. The edge must fire exactly once, then park.
        assert!(!anim_settled(false, false), "idle stays parked");
        assert!(!anim_settled(false, true), "starting is not settling");
        assert!(!anim_settled(true, true), "still moving");
        assert!(anim_settled(true, false), "the settling wake");
        let cadence = [false, true, true, true, false, false];
        let edges = cadence
            .windows(2)
            .filter(|pair| anim_settled(pair[0], pair[1]))
            .count();
        assert_eq!(edges, 1, "one final frame, then no wakeups");
    }

    #[test]
    fn no_render_requests_a_vsync_frame() {
        // Regression guard (attacker minor 8): re-adding a per-vsync
        // frame request in any render must fail here even if every
        // behavioural test still passes.
        let needle = concat!(".request_animation_", "frame()");
        let hits = include_str!("main.rs").matches(needle).count();
        assert_eq!(hits, 0, "render sites requesting vsync frames: {hits}");
    }

    #[test]
    fn unknown_topic_error_is_not_a_frame() {
        // The subscription parser rejects "err ..." lines rather than
        // waking the UI or counting the attachment as healthy.
        assert!(is_subscription_error("err unknown topic: launcher-ui"));
        assert!(!is_subscription_error("{\"action\":\"toggle\"}"));
    }
}
