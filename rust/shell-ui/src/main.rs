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
//! not flash; accepted triggers hold for 1000 ms.
//!
//! Not launched by the daemon yet: run it directly, or with
//! `--preview volume|mic|brightness|keyboard` to flash once and exit
//! (the live-verification path). Deviations from QML: icons are text
//! glyphs (no SymbolIcon font), UI scale is 1.0 (no per-output
//! uiScales yet), the surfaces keep their input region even while
//! transparent (GPUI exposes no input-region control), and external
//! volume changes only appear once the daemon republishes (its audio
//! verbs and preview requests do; a watcher lands with cutover).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    div, img, layer_shell::*, prelude::*, px, rgba, App, Bounds, Context, Entity, FocusHandle,
    FontWeight, KeyBinding, KeyDownEvent, ObjectFit, Pixels, Render, ScrollHandle, Size,
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};
use gpui_platform::application;
use serde_json::Value;

use redku_i18n::t;
use redku_text_field::{Submitted, TextField};

const SHOW_MS: u128 = 1000;
const ARM_MS: u128 = 700;
const ANIM_MS: f32 = 180.0;

const SURFACE_BG: u32 = 0x21252fff;
const DIM: u32 = 0x9aa5ceff;
const SURFACE_LINE: u32 = 0x3b4252ff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const ERR: u32 = 0xe06c75ff;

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
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return 0;
    }
    let name = text.to_lowercase();
    if name.starts_with(&q) {
        return 0;
    }
    let mut best = 99u8;
    for field in [name, mime.to_lowercase(), kind.to_lowercase()] {
        if field.contains(&q) {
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
    notif_empty_since: Option<Instant>,
    pending_chime: Option<String>,
    pending_expire_close: Vec<u32>,
    dnd: bool,
    notif_position: String,
    notif_margin: f32,
    notif_show_images: bool,
    popup_open: bool,
    popup_handles: Vec<Option<gpui::AnyWindowHandle>>,
    tz_offset_secs: i32,
    clock_24h: bool,
    // clipboard surface state (daemon `clipboard` topic + toggle topic)
    entries: Vec<ClipEntryData>,
    clip_toggle_pending: bool,
    clip_open: bool,
    clip_handle: Option<gpui::AnyWindowHandle>,
    clip_layout: ClipLayout,
    focused_output: String,
    wm_outputs: Vec<(String, f32, f32)>,
    // session-confirm requests (daemon `confirm-ui` topic)
    confirm_pending: Option<(String, String)>,
    confirm_open: bool,
    confirm_handle: Option<gpui::AnyWindowHandle>,
    confirm_seq_seen: Option<u64>,
}

impl Shared {
    fn arm_key(kind: OsdKind) -> &'static str {
        match kind {
            OsdKind::Volume => "volume",
            OsdKind::Mic => "mic",
            OsdKind::Brightness => "brightness",
            OsdKind::Keyboard => "keyboard",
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

    fn apply_settings_frame(&mut self, frame: &Value) {
        if let Some(dnd) = frame.get("dnd").and_then(Value::as_bool) {
            self.dnd = dnd;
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
    }

    fn apply_clipboard_ui_frame(&mut self, frame: &Value) {
        if frame.get("action").and_then(Value::as_str) == Some("toggle") {
            self.clip_toggle_pending = true;
        }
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
        for popup in self.popups.iter_mut() {
            let expired = popup.deadline.is_some_and(|d| now >= d) && popup.leaving_since.is_none();
            if expired {
                popup.leaving_since = Some(now);
                if popup.record.transient {
                    self.pending_expire_close.push(popup.record.id);
                }
            }
        }
        self.popups.retain(|p| {
            p.leaving_since
                .is_none_or(|since| now.duration_since(since) < Duration::from_millis(340))
        });
        if self.popups.is_empty() {
            if self.notif_empty_since.is_none() {
                self.notif_empty_since = Some(now);
            }
        } else {
            self.notif_empty_since = None;
        }
        let target = if self.flashing.is_some() { 1.0 } else { 0.0 };
        if let Some(last) = self.last_tick {
            let dt = now.duration_since(last).as_secs_f32() * 1000.0;
            let step = dt / ANIM_MS;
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
            OsdKind::Keyboard => 0.0,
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

fn spawn_subscribe(topic: &str, tx: mpsc::Sender<Value>) {
    let topic = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        loop {
            if tx.send(Value::Null).is_err() {
                return;
            }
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
                        if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
                            if tx.send(value).is_err() {
                                return Ok::<(), std::io::Error>(());
                            }
                        }
                    }
                    Ok::<(), std::io::Error>(())
                });
            if tx.send(Value::Null).is_err() {
                return;
            }
            let _ = connected;
            std::thread::sleep(Duration::from_secs(2));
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

// ── views ───────────────────────────────────────────────────────────────────

struct OsdView {
    shared: Rc<RefCell<Shared>>,
    osd_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    wm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    clip_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    clip_ui_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    confirm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    notif_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    settings_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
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
        top: bool,
    ) -> Self {
        let view_shared = shared.clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(90)).await;
            let alive = this.update(cx, |view, cx| {
                view.poll(cx);
            });
            if alive.is_err() {
                break;
            }
            let _ = &view_shared;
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
            top,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let (quit, toggle, confirm, chime, expire_close) = {
            let mut shared = self.shared.borrow_mut();
            if let Ok(rx) = self.osd_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_osd_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.wm_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_wm_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.clip_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_clipboard_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.clip_ui_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_clipboard_ui_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.confirm_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_confirm_frame(&frame);
                    }
                }
            }
            if let Ok(rx) = self.notif_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_notifications_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.settings_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_settings_frame(&frame);
                    }
                }
            }
            shared.tick(now);
            let toggle = std::mem::take(&mut shared.clip_toggle_pending);
            let confirm = shared.confirm_pending.take();
            let chime = shared.pending_chime.take();
            let expire_close = std::mem::take(&mut shared.pending_expire_close);
            (shared.quit_requested, toggle, confirm, chime, expire_close)
        };
        if toggle {
            self.toggle_clipboard(cx);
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
        if quit {
            std::process::exit(0);
        }
        cx.notify();
    }

    /// Opens the clipboard surface on the focused output, or closes
    /// it when already open (daemon `clipboard` toggle verb).
    fn toggle_clipboard(&mut self, cx: &mut Context<Self>) {
        let (is_open, handle, layout, focused, outputs) = {
            let shared = self.shared.borrow();
            (
                shared.clip_open,
                shared.clip_handle,
                shared.clip_layout,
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
        let focused_xy = outputs
            .iter()
            .find(|(name, _x, _y)| *name == focused)
            .map(|(_name, x, y)| (*x, *y));
        let display = displays
            .iter()
            .find(|d| {
                focused_xy.is_some_and(|(x, y)| {
                    let origin = d.bounds().origin;
                    (f32::from(origin.x) - x).abs() < 1.0 && (f32::from(origin.y) - y).abs() < 1.0
                })
            })
            .or_else(|| displays.first());
        let Some(display) = display else {
            return;
        };
        let display_id = display.id();
        let bounds = display.bounds();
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
                    exclusive_zone: Some(px(0.)),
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
                    exclusive_zone: Some(px(0.)),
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
    /// non-empty and closes them 420 ms after it empties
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
                let height = popup_surface_height(&self.shared.borrow(), bounds.size);
                let (anchor, margin_top, margin_right, margin_bottom, margin_left) =
                    match position.as_str() {
                        "Left" => (
                            Anchor::TOP | Anchor::LEFT,
                            16.0 + margin,
                            0.0,
                            0.0,
                            16.0 + margin,
                        ),
                        "Center" => (Anchor::TOP, 16.0 + margin, 0.0, 0.0, 0.0),
                        "BottomRight" => (
                            Anchor::BOTTOM | Anchor::RIGHT,
                            0.0,
                            16.0 + margin,
                            16.0 + margin,
                            0.0,
                        ),
                        _ => (
                            Anchor::TOP | Anchor::RIGHT,
                            16.0 + margin,
                            16.0 + margin,
                            0.0,
                            0.0,
                        ),
                    };
                let shared = self.shared.clone();
                let position_owned = position.clone();
                let size = bounds.size;
                let opened = cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display.id()),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size: Size::new(px(400.), px(height)),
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
                        ..Default::default()
                    },
                    move |window, cx| {
                        cx.new(|cx| {
                            NotifPopupView::new(window, cx, shared, index, size, position_owned)
                        })
                    },
                );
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
            let cooled =
                empty_since.is_some_and(|since| since.elapsed() >= Duration::from_millis(420));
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
        if kind == OsdKind::Keyboard {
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
                            .font_family("monospace")
                            .text_size(px(13.))
                            .text_color(rgba(with_alpha(if over { ERR } else { TEXT }, prog)))
                            .child(format!("{}%", (value * 100.0).round() as i64)),
                    ),
            )
            .into_any()
    }

    fn render_top(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        if prog <= 0.01 || shared.flashing != Some(OsdKind::Keyboard) {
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
                            .font_family("monospace")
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
        other => {
            eprintln!("redku-shell-ui --preview volume|mic|brightness|keyboard [value]");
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

fn popup_surface_height(shared: &Shared, display_size: Size<Pixels>) -> f32 {
    let content: f32 = shared
        .popups
        .iter()
        .map(|p| {
            estimate_card_height(
                &p.record,
                shared.popups_expanded.contains(&p.record.id),
                shared,
            )
        })
        .sum::<f32>()
        + 14.0 * (shared.popups.len().saturating_sub(1) as f32);
    let max_h = f32::from(display_size.height) - 32.0;
    content.clamp(120.0, max_h.max(120.0))
}

fn estimate_card_height(record: &NotifRecordData, expanded: bool, shared: &Shared) -> f32 {
    let mut h = 28.0 + 8.0; // header + gap
    if shared.notif_show_images && (!record.image_path.is_empty() || !record.app_icon.is_empty()) {
        h += 64.0;
    }
    let summary_lines = estimate_lines(&record.summary, 34);
    h += summary_lines as f32 * 20.0 + 4.0;
    if !record.body.is_empty() {
        let lines = estimate_lines(&record.body, 52);
        let shown = if expanded { lines } else { lines.min(2) };
        h += shown as f32 * 16.0 + 4.0;
    }
    if expanded {
        let actions = record
            .actions
            .iter()
            .filter(|a| a.0 != "default" && !a.1.is_empty())
            .count();
        h += actions as f32 * 38.0;
    }
    h + 24.0 // padding
}

fn estimate_lines(text: &str, chars_per_line: usize) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut lines = 1usize;
    let mut col = 0usize;
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if col > 0 && col + 1 + word_len > chars_per_line {
            lines += 1;
            col = 0;
        }
        if word_len > chars_per_line {
            lines += word_len / chars_per_line;
            col = word_len % chars_per_line;
        } else {
            col += if col == 0 { word_len } else { word_len + 1 };
        }
    }
    lines.max(1)
}

fn main() {
    let preview = parse_preview_args();
    let shared = Rc::new(RefCell::new(Shared::default()));
    if let Some(settings) = snapshot_first_frame("settings") {
        let boost = settings
            .get("qsbar")
            .and_then(|v| v.get("audioBoost"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut state = shared.borrow_mut();
        state.audio_boost = boost;
        state.apply_settings_frame(&settings);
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
    let (osd_tx, osd_rx) = mpsc::channel::<Value>();
    let (wm_tx, wm_rx) = mpsc::channel::<Value>();
    let (clip_tx, clip_rx) = mpsc::channel::<Value>();
    let (clip_ui_tx, clip_ui_rx) = mpsc::channel::<Value>();
    spawn_subscribe("osd", osd_tx);
    spawn_subscribe("wm", wm_tx);
    spawn_subscribe("clipboard", clip_tx);
    spawn_subscribe("clipboard-ui", clip_ui_tx);
    let (notif_tx, notif_rx) = mpsc::channel::<Value>();
    let (settings_tx, settings_rx) = mpsc::channel::<Value>();
    spawn_subscribe("notifications", notif_tx);
    spawn_subscribe("settings", settings_tx);
    let (confirm_tx, confirm_rx) = mpsc::channel::<Value>();
    spawn_subscribe("confirm-ui", confirm_tx);
    let osd_rx = Rc::new(std::sync::Mutex::new(osd_rx));
    let wm_rx = Rc::new(std::sync::Mutex::new(wm_rx));
    let clip_rx = Rc::new(std::sync::Mutex::new(clip_rx));
    let clip_ui_rx = Rc::new(std::sync::Mutex::new(clip_ui_rx));
    let notif_rx = Rc::new(std::sync::Mutex::new(notif_rx));
    let settings_rx = Rc::new(std::sync::Mutex::new(settings_rx));
    let confirm_rx = Rc::new(std::sync::Mutex::new(confirm_rx));
    if let Some(settings) = snapshot_first_frame("settings") {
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
                    move |_window, cx| {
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
                                top,
                            )
                        })
                    },
                )
                .detach_and_log_err(cx);
                opened += 1;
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
            }
            state.flash(spec.kind, true, Instant::now());
        }
        if preview_flag && opened == 0 {
            std::process::exit(0);
        }
    });
}

// ── clipboard surface ───────────────────────────────────────────────────────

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
            cx.notify();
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
        }
    }

    fn entries(&self) -> Vec<ClipEntryData> {
        self.shared.borrow().entries.clone()
    }

    fn history_items(&self, entries: &[ClipEntryData]) -> Vec<ClipEntryData> {
        let history: Vec<ClipEntryData> = entries.iter().filter(|e| !e.starred).cloned().collect();
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return history;
        }
        let mut hits: Vec<(u8, usize, ClipEntryData)> = Vec::new();
        for (index, entry) in history.iter().enumerate() {
            let text = if entry.kind == "text" {
                entry.preview.clone()
            } else {
                entry.mime.clone()
            };
            let score = fuzzy_score_clip(&text, &entry.mime, &entry.kind, &q);
            if score < 99 {
                hits.push((score, index, entry.clone()));
            }
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        hits.into_iter().map(|(_s, _i, e)| e).collect()
    }

    fn starred_items(&self, entries: &[ClipEntryData]) -> Vec<ClipEntryData> {
        entries.iter().filter(|e| e.starred).cloned().collect()
    }

    fn tick_sync(&mut self, cx: &mut Context<Self>) {
        let entries = self.entries();
        let hist = self.history_items(&entries);
        let star = self.starred_items(&entries);
        let hist_ids: Vec<u64> = hist.iter().map(|e| e.id).collect();
        let star_ids: Vec<u64> = star.iter().map(|e| e.id).collect();
        if self.query != self.last_query {
            self.last_query = self.query.clone();
            self.sel_history = if hist.is_empty() { None } else { Some(0) };
        }
        self.sel_history = clamp_selection(self.sel_history, &self.last_hist_ids, &hist_ids);
        self.sel_starred = clamp_selection(self.sel_starred, &self.last_star_ids, &star_ids);
        self.last_hist_ids = hist_ids;
        self.last_star_ids = star_ids;
        cx.notify();
    }

    fn current_items(&self, entries: &[ClipEntryData]) -> Vec<ClipEntryData> {
        if self.active_pane == 0 {
            self.history_items(entries)
        } else {
            self.starred_items(entries)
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

    fn close(&mut self, cx: &mut Context<Self>) {
        let handle = {
            let mut shared = self.shared.borrow_mut();
            shared.clip_open = false;
            shared.clip_handle.take()
        };
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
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
                        .update(cx, |field, _cx| field.text = String::new());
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
            card = card.h(px(150.)).child(if entry.thumb.is_empty() {
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgba(DIM))
                    .child(entry.mime.clone())
                    .into_any()
            } else {
                img(std::path::PathBuf::from(&entry.thumb))
                    .id(("clip-img", entry.id))
                    .w_full()
                    .h_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any()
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
        let entries = self.entries();
        let history = self.history_items(&entries);
        let starred = self.starred_items(&entries);
        let display_w = f32::from(self.display_size.width);
        let display_h = f32::from(self.display_size.height);
        let body_w = (1100.0f32).min(display_w * self.layout.width_pct / 100.0);
        let body_h = (display_h * self.layout.height_pct / 100.0).min(body_w * 0.52);
        let elapsed = self.opened_at.elapsed().as_secs_f32() * 1000.0;
        let t = (elapsed / 220.0).clamp(0.0, 1.0);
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
                                    &history,
                                    self.sel_history,
                                    &self.hist_scroll.clone(),
                                ),
                            ))
                            .child(div().flex_none().w(px(body_w * 0.4 - 18.0)).h_full().child(
                                self.pane_view(
                                    cx,
                                    true,
                                    &starred,
                                    self.sel_starred,
                                    &self.star_scroll.clone(),
                                ),
                            )),
                    ),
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
        let handle = {
            let mut shared = self.shared.borrow_mut();
            shared.confirm_open = false;
            shared.confirm_handle.take()
        };
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_view, window, _cx| window.remove_window());
        }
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

struct NotifPopupView {
    shared: Rc<RefCell<Shared>>,
    _display_idx: usize,
    handle: gpui::AnyWindowHandle,
    display_size: Size<Pixels>,
    position: String,
    last_h: f32,
}

impl NotifPopupView {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        display_idx: usize,
        display_size: Size<Pixels>,
        position: String,
    ) -> Self {
        let handle = window.window_handle();
        {
            let mut state = shared.borrow_mut();
            if state.popup_handles.len() <= display_idx {
                state.popup_handles.resize(display_idx + 1, None);
            }
            state.popup_handles[display_idx] = Some(handle);
        }
        let initial_h = popup_surface_height(&shared.borrow(), display_size);
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(120)).await;
            if this.update(cx, |view, cx| view.tick_resize(cx)).is_err() {
                break;
            }
        })
        .detach();
        NotifPopupView {
            shared,
            _display_idx: display_idx,
            handle,
            display_size,
            position,
            last_h: initial_h,
        }
    }

    fn tick_resize(&mut self, cx: &mut Context<Self>) {
        let want = popup_surface_height(&self.shared.borrow(), self.display_size);
        if (want - self.last_h).abs() > 1.0 {
            self.last_h = want;
            let handle = self.handle;
            let _ = handle.update(cx, |_view, window, _cx| {
                window.resize(Size::new(px(400.), px(want)));
            });
        }
        cx.notify();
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
        &self,
        cx: &mut Context<Self>,
        popup: &PopupEntry,
        now: Instant,
    ) -> gpui::AnyElement {
        let record = &popup.record;
        let expanded = self.shared.borrow().popups_expanded.contains(&record.id);
        let in_t = if popup.arrived_at.elapsed().as_millis() >= 420 {
            1.0f32
        } else {
            let t = (popup.arrived_at.elapsed().as_secs_f32() * 1000.0 / 420.0).clamp(0.0, 1.0);
            1.0 - (1.0 - t).powi(3)
        };
        let out_t = match popup.leaving_since {
            Some(since) => (since.elapsed().as_secs_f32() * 1000.0 / 340.0).clamp(0.0, 1.0),
            None => 0.0,
        };
        let alpha = in_t * (1.0 - out_t);
        let dir: f32 = match self.position.as_str() {
            "Left" => -1.0,
            "Center" => 0.0,
            _ => 1.0,
        };
        let offset = dir * ((1.0 - in_t) + out_t) * 420.0;

        let default_action = record.actions.iter().find(|a| a.0 == "default").cloned();
        let visible_actions: Vec<(String, String)> = record
            .actions
            .iter()
            .filter(|a| a.0 != "default" && !a.1.is_empty())
            .cloned()
            .collect();
        let show_images = self.shared.borrow().notif_show_images;
        let overflow = estimate_lines(&record.body, 52) > 2;
        let expandable = !visible_actions.is_empty() || overflow;

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgba(with_alpha(DIM, alpha)))
                    .child(record.app_name.clone()),
            )
            .child(
                div()
                    .font_family("monospace")
                    .text_size(px(11.))
                    .text_color(rgba(with_alpha(DIM, alpha)))
                    .child({
                        let shared = self.shared.borrow();
                        format_arrival(record.arrival_ms, shared.tz_offset_secs, shared.clock_24h)
                    }),
            );
        let rid = record.id;
        if let Some((key, _label)) = &default_action {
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
                    move |this, _cx| {
                        let mut shared = this.shared.borrow_mut();
                        if !shared.popups_expanded.insert(rid) {
                            shared.popups_expanded.remove(&rid);
                        }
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
                col = col.child(
                    div()
                        .w(px(56.))
                        .h(px(56.))
                        .rounded_md()
                        .overflow_hidden()
                        .border_1()
                        .border_color(rgba(with_alpha(SURFACE_LINE, alpha)))
                        .child(
                            img(file.clone())
                                .id(("notif-img", record.id as u64))
                                .w_full()
                                .h_full()
                                .object_fit(ObjectFit::Cover),
                        ),
                );
            }
        }
        if show_images && thumb_file.is_none() {
            let icon_name = if record.image_path.is_empty() {
                record.app_icon.as_str()
            } else {
                record.image_path.as_str()
            };
            let resolved_icon = icon_path_for(icon_name, &default_icon_dirs());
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
                col = col.child(
                    div()
                        .w(px(56.))
                        .h(px(56.))
                        .rounded_md()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(icon)
                                .id(("notif-icon", record.id as u64))
                                .w(px(40.))
                                .h(px(40.))
                                .object_fit(ObjectFit::Contain),
                        ),
                );
            }
        }
        col = col.child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(with_alpha(TEXT, alpha)))
                .whitespace_normal()
                .child(record.summary.clone()),
        );
        if !record.body.is_empty() {
            let body_div = div()
                .text_size(px(12.))
                .text_color(rgba(with_alpha(DIM, alpha)))
                .whitespace_normal()
                .child(record.body.clone());
            col = col.child(if expanded || !overflow {
                body_div
            } else {
                body_div.line_clamp(2)
            });
        }
        if expanded && !visible_actions.is_empty() {
            for (key, label) in &visible_actions {
                let key = key.clone();
                col = col.child(
                    div()
                        .id((
                            "notif-action",
                            (record.id as u64) * 100 + (key.len() as u64),
                        ))
                        .w_full()
                        .h(px(32.))
                        .rounded_md()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgba(with_alpha(TEXT, alpha)))
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(with_alpha(0x10131aff, alpha)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.invoke_record(cx, rid, &key);
                        }))
                        .child(div().truncate().child(label.clone())),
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
            .child(
                div()
                    .w_full()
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (popups, position) = {
            let shared = self.shared.borrow();
            (shared.popups.clone(), shared.notif_position.clone())
        };
        if popups.is_empty() {
            return div().size_full().into_any();
        }
        let now = Instant::now();
        let ordered: Vec<&PopupEntry> = if position == "BottomRight" {
            popups.iter().rev().collect()
        } else {
            popups.iter().collect()
        };
        let mut col = div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .h_full()
            .overflow_hidden();
        col = if position == "BottomRight" {
            col.justify_end()
        } else {
            col.justify_start()
        };
        for popup in ordered {
            col = col.child(self.card_view(cx, popup, now));
        }
        col.into_any()
    }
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
}
