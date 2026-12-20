//! GPUI Hub pages: Global (incl. the IconTheme section), Desktop and
//! Sounds, as Entity views the root window embeds. Each page loads its
//! state synchronously in `new` (matching the existing pages in main.rs)
//! and writes settings live through the daemon `settings.patch` call,
//! mirroring Singletons/Settings.qml: the daemon ack carries an optional
//! id echo plus ok/error/result; `backend::daemon_call` surfaces ok/error
//! and returns the result, so the id echo is ignored here.
//!
//! Wiring (main agent): declare `mod page_global;` beside `mod backend;`
//! in main.rs and embed `Entity<GlobalPage>` / `Entity<DesktopPage>` /
//! `Entity<SoundsPage>` for the matching nav sections. This file does
//! not edit main.rs, backend.rs, text_field.rs or Cargo.toml.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, rgba, App, Bounds, ClickEvent, Context, Entity, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, ScrollHandle, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

// Palette shared with main.rs.
const BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x21252fff;
const BORDER: u32 = 0x333a4dff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const ON_ACCENT: u32 = 0x10131aff;
const ERR: u32 = 0xe06c75ff;

const SLIDER_WIDTH: f32 = 280.;

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested below): settings tree, schema values, formats.
// ---------------------------------------------------------------------------

fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

fn set_path_rec(root: &mut Value, parts: &[&str], value: Value) {
    if !root.is_object() {
        *root = json!({});
    }
    if parts.len() == 1 {
        root.as_object_mut()
            .expect("object")
            .insert(parts[0].to_string(), value);
        return;
    }
    let next = root
        .as_object_mut()
        .expect("object")
        .entry(parts[0].to_string())
        .or_insert_with(|| json!({}));
    set_path_rec(next, &parts[1..], value);
}

fn set_path(root: &mut Value, path: &str, value: Value) {
    let parts: Vec<&str> = path.split('.').collect();
    set_path_rec(root, &parts, value);
}

fn get_bool(root: &Value, path: &str, default: bool) -> bool {
    get_path(root, path)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn get_f64(root: &Value, path: &str, default: f64) -> f64 {
    get_path(root, path)
        .and_then(|v| v.as_f64())
        .unwrap_or(default)
}

fn get_string(root: &Value, path: &str, default: &str) -> String {
    match get_path(root, path) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => default.to_string(),
    }
}

/// One `settings.patch` round trip, exactly the daemon call Settings.qml
/// sends (`{path, value}`); errors surface the daemon's ack error text.
fn patch_settings(path: &str, value: &Value) -> Result<Value, String> {
    backend::daemon_call(
        "settings.patch",
        Some(&json!({"path": path, "value": value})),
    )
}

#[allow(dead_code)] // no page in this slice resets a key yet; kept beside patch
fn reset_settings(path: &str) -> Result<Value, String> {
    backend::daemon_call("settings.reset", Some(&json!({"path": path})))
}

fn load_settings_snapshot() -> (Value, Option<String>) {
    match backend::daemon_subscribe_snapshot("settings") {
        Ok(v) => (v, None),
        Err(e) => (json!({}), Some(e)),
    }
}

fn clamp_f64(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

fn round_to(v: f64, decimals: u32) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    (v * factor).round() / factor
}

/// Stepper rows speak whole numbers (SettingsSheet commitNumber rounds).
fn stepper_value(current: f64, delta: i64, lo: f64, hi: f64) -> f64 {
    clamp_f64((current.round() as i64 + delta) as f64, lo, hi)
}

fn slider_fraction(value: f64, lo: f64, hi: f64) -> f64 {
    if hi <= lo {
        return 0.0;
    }
    clamp_f64((value - lo) / (hi - lo), 0.0, 1.0)
}

fn slider_value_from_position(x: f32, origin: f32, width: f32, lo: f64, hi: f64) -> f64 {
    if width <= 0.0 {
        return lo;
    }
    let frac = ((x - origin) / width).clamp(0.0, 1.0) as f64;
    lo + frac * (hi - lo)
}

fn slider_value_from_drag(
    start_value: f64,
    start_x: f32,
    cur_x: f32,
    width: f32,
    lo: f64,
    hi: f64,
) -> f64 {
    if width <= 0.0 {
        return clamp_f64(start_value, lo, hi);
    }
    clamp_f64(
        start_value + ((cur_x - start_x) / width) as f64 * (hi - lo),
        lo,
        hi,
    )
}

#[derive(Clone, Debug)]
struct DragState {
    key: String,
    start_x: f32,
    start_value: f64,
    lo: f64,
    hi: f64,
}

/// Starts a drag and returns the value at the press position (click-to-jump
/// when the track bounds are known, otherwise the current value).
fn slider_down(
    dragging: &mut Option<DragState>,
    bounds: Option<Bounds<Pixels>>,
    key: &str,
    x: f32,
    current: f64,
    lo: f64,
    hi: f64,
) -> f64 {
    *dragging = Some(DragState {
        key: key.to_string(),
        start_x: x,
        start_value: current,
        lo,
        hi,
    });
    match bounds {
        Some(b) if f32::from(b.size.width) > 0.0 => {
            slider_value_from_position(x, f32::from(b.origin.x), f32::from(b.size.width), lo, hi)
        }
        _ => current,
    }
}

fn slider_move(dragging: &DragState, bounds: Option<Bounds<Pixels>>, x: f32) -> f64 {
    match bounds {
        Some(b) if f32::from(b.size.width) > 0.0 => slider_value_from_position(
            x,
            f32::from(b.origin.x),
            f32::from(b.size.width),
            dragging.lo,
            dragging.hi,
        ),
        _ => slider_value_from_drag(
            dragging.start_value,
            dragging.start_x,
            x,
            SLIDER_WIDTH,
            dragging.lo,
            dragging.hi,
        ),
    }
}

fn slider_up(dragging: &mut Option<DragState>) -> Option<String> {
    dragging.take().map(|d| d.key)
}

fn bounds_of(
    map: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &str,
) -> Option<Bounds<Pixels>> {
    map.borrow().get(key).cloned()
}

fn opt_label(opt: &str) -> String {
    if opt.is_empty() {
        "System".to_string()
    } else {
        opt.to_string()
    }
}

fn cap_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// Mirrors DesktopPage.qml humanBytes.
fn human_bytes(n: i64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1_048_576 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1_073_741_824 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else {
        format!("{:.2} GB", n as f64 / 1_073_741_824.0)
    }
}

fn parse_font_list(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let name = line.trim();
        if !name.is_empty() && seen.insert(name.to_string()) {
            out.push(name.to_string());
        }
    }
    out
}

/// The font drawer list. Was the QML pipeline
/// `fc-list : family | cut -d, -f1 | sort -u` via bash (four
/// processes); now one direct fc-list exec with the family format,
/// first-family-per-line + sort-u replicated in Rust.
fn fonts_via_fc_list() -> Vec<String> {
    match Command::new("fc-list")
        .args(["--format=%{family}\\n", ":", "family"])
        .output()
    {
        Ok(out) => {
            let raw = String::from_utf8_lossy(&out.stdout).into_owned();
            let mut names: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for line in raw.lines() {
                let first = line.split(',').next().unwrap_or("").trim();
                if !first.is_empty() {
                    names.insert(first);
                }
            }
            let joined = names.into_iter().collect::<Vec<_>>().join("\n");
            parse_font_list(&joined)
        }
        Err(_) => Vec::new(),
    }
}

fn run_capture(program: &str, args: &[&str]) -> (i32, String, String) {
    match Command::new(program).args(args).output() {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ),
        Err(e) => (1, String::new(), e.to_string()),
    }
}

fn read_timezone() -> String {
    let (code, out, _) = run_capture("redku-host", &["time", "zone"]);
    if code == 0 {
        out.trim().to_string()
    } else {
        String::new()
    }
}

/// GlobalPage.qml shellRestart: `redku-host svc restart redku-shell`,
/// falling back to `redku-shell reload` only on exit code 4.
fn needs_shell_reload(code: i32) -> bool {
    code == 4
}

fn restart_shell_after_timezone() {
    let (code, _, _) = run_capture("redku-host", &["svc", "restart", "redku-shell"]);
    if needs_shell_reload(code) {
        let _ = run_capture("redku-shell", &["reload"]);
    }
}

// --- reload cover (DesktopPage "reload-cover" row, ReloadCoverModel.js) ---

fn empty_reload_cover() -> Value {
    json!({"path": "", "name": "", "kind": "default", "bytes": 0, "enabled": true})
}

fn normalize_reload_cover(value: Option<&Value>) -> Value {
    let Some(v) = value.filter(|x| x.is_object()) else {
        return empty_reload_cover();
    };
    let path = v
        .get("path")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let kind = v
        .get("kind")
        .and_then(|x| x.as_str())
        .unwrap_or("default")
        .to_string();
    if path.is_empty() || !["image", "animated", "video"].contains(&kind.as_str()) {
        return empty_reload_cover();
    }
    let name = match v.get("name").and_then(|x| x.as_str()) {
        Some(n) if !n.is_empty() => n.to_string(),
        _ => file_name(&path),
    };
    let bytes = v
        .get("bytes")
        .and_then(|x| x.as_f64())
        .unwrap_or(0.0)
        .floor()
        .max(0.0) as i64;
    let enabled = v.get("enabled") != Some(&Value::Bool(false));
    json!({"path": path, "name": name, "kind": kind, "bytes": bytes, "enabled": enabled})
}

fn reload_cover_kind_label(desc: &Value) -> String {
    let path = desc.get("path").and_then(|x| x.as_str()).unwrap_or("");
    let enabled = desc
        .get("enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(true);
    let kind = desc
        .get("kind")
        .and_then(|x| x.as_str())
        .unwrap_or("default");
    if !path.is_empty() && !enabled {
        "CUSTOM OFF".to_string()
    } else {
        match kind {
            "video" => "VIDEO · MUTED",
            "animated" => "ANIMATED IMAGE",
            "image" => "IMAGE",
            _ => "DEFAULT",
        }
        .to_string()
    }
}

// --- clipboard storage (DesktopPage.qml) -----------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ClipboardStats {
    items: i64,
    bytes: i64,
    text_bytes: i64,
    image_bytes: i64,
    last_prune: i64,
}

fn clipboard_stats_from_value(v: &Value) -> ClipboardStats {
    let get = |k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    ClipboardStats {
        items: get("items"),
        bytes: get("bytes"),
        text_bytes: get("textBytes"),
        image_bytes: get("imageBytes"),
        last_prune: get("lastPrune"),
    }
}

fn storage_size(stats: &ClipboardStats) -> String {
    human_bytes(stats.bytes)
}

fn storage_desc(stats: &ClipboardStats) -> String {
    format!(
        "{} items · text {} · images {}",
        stats.items,
        human_bytes(stats.text_bytes),
        human_bytes(stats.image_bytes)
    )
}

fn weekly_desc(stats: &ClipboardStats, now_secs: i64) -> String {
    let base = "Drops unstarred items once a week, without asking.";
    if stats.last_prune > 0 {
        let days = (now_secs - stats.last_prune) / 86_400;
        if days <= 0 {
            format!("{base} Last run today.")
        } else {
            format!("{base} Last run {days} day(s) ago.")
        }
    } else {
        format!("{base} Has not run yet.")
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// --- icon themes (IconThemeSettings.qml) -----------------------------------

fn icon_themes_from_value(v: &Value) -> Vec<(String, String)> {
    let Some(rows) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows {
        let code = row.get("code").and_then(|x| x.as_str()).unwrap_or("");
        if code.is_empty() {
            continue;
        }
        let name = row
            .get("name")
            .and_then(|x| x.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(code);
        out.push((code.to_string(), name.to_string()));
    }
    out
}

// --- sound events (SoundsSettings.qml groups + snapshot state) -------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct SoundEventData {
    event: String,
    label: String,
    desc: String,
    file: String,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SoundGroupData {
    title: String,
    events: Vec<SoundEventData>,
}

/// (title, [(event, label, desc)]) mirroring SoundsSettings.qml `groups`.
type SoundGroupDef = (
    &'static str,
    &'static [(&'static str, &'static str, &'static str)],
);

static SOUND_GROUPS: &[SoundGroupDef] = &[
    (
        "NOTIFICATIONS",
        &[
            (
                "notification",
                "New notification",
                "Plays when a notification arrives. Do Not Disturb keeps it quiet.",
            ),
            (
                "notification-critical",
                "Urgent notification",
                "Plays for notifications an app marks as critical.",
            ),
        ],
    ),
    (
        "POWER",
        &[
            (
                "power-plug",
                "Charger plugged in",
                "Plays when the power cable is connected.",
            ),
            (
                "power-unplug",
                "Charger unplugged",
                "Plays when the power cable is removed.",
            ),
            (
                "battery-low",
                "Battery critically low",
                "Repeats every minute while the battery is under 4% and discharging.",
            ),
            (
                "battery-full",
                "Battery full",
                "Plays once when the battery finishes charging.",
            ),
        ],
    ),
    (
        "DEVICES & SYSTEM",
        &[
            (
                "device-added",
                "USB device connected",
                "Plays when a USB device is plugged in.",
            ),
            (
                "device-removed",
                "USB device removed",
                "Plays when a USB device is unplugged.",
            ),
            (
                "shutter",
                "Screenshot",
                "The shutter when a capture is taken.",
            ),
            (
                "volume-change",
                "Volume change",
                "A tick when the volume keys change the output level.",
            ),
        ],
    ),
];

fn sound_event_data(snapshot: &Value, event: &str, label: &str, desc: &str) -> SoundEventData {
    let setting = get_path(snapshot, &format!("sounds.events.{event}"));
    let file = setting
        .and_then(|s| s.get("file"))
        .and_then(|f| f.as_str())
        .unwrap_or("")
        .to_string();
    let enabled = setting
        .and_then(|s| s.get("enabled"))
        .and_then(|e| e.as_bool())
        .unwrap_or(false);
    SoundEventData {
        event: event.to_string(),
        label: label.to_string(),
        desc: desc.to_string(),
        file,
        enabled,
    }
}

/// Known groups from QML merged with snapshot file/enabled; events the
/// daemon reports that QML does not list still surface, under OTHER.
fn build_sound_groups(snapshot: &Value) -> Vec<SoundGroupData> {
    let mut known: HashSet<&str> = HashSet::new();
    let mut groups = Vec::new();
    for (title, events) in SOUND_GROUPS {
        let mut rows = Vec::new();
        for (event, label, desc) in *events {
            known.insert(event);
            rows.push(sound_event_data(snapshot, event, label, desc));
        }
        groups.push(SoundGroupData {
            title: title.to_string(),
            events: rows,
        });
    }
    if let Some(events) = get_path(snapshot, "sounds.events").and_then(|v| v.as_object()) {
        let mut extra: Vec<&String> = events
            .keys()
            .filter(|k| !known.contains(k.as_str()))
            .collect();
        extra.sort();
        if !extra.is_empty() {
            let rows = extra
                .iter()
                .map(|event| sound_event_data(snapshot, event, event, ""))
                .collect();
            groups.push(SoundGroupData {
                title: "OTHER".to_string(),
                events: rows,
            });
        }
    }
    groups
}

// ---------------------------------------------------------------------------
// Schema row tables (mirroring schema/GlobalPage.js and DesktopPage.js)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctl {
    Toggle,
    Slider,
    Stepper,
    Segmented,
    Picker,
    Text,
    Timezone,
    ReloadCover,
}

#[derive(Debug, Clone, Copy)]
struct RowDef {
    tab: &'static str,
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    ctl: Ctl,
    opts: &'static [&'static str],
    lo: f64,
    hi: f64,
    unit: &'static str,
    pct: bool,
    precision: u32,
}

const fn row(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    ctl: Ctl,
) -> RowDef {
    RowDef {
        tab: tab_of_group(group),
        group,
        key,
        label,
        desc,
        ctl,
        opts: &[],
        lo: 0.0,
        hi: 0.0,
        unit: "",
        pct: false,
        precision: 2,
    }
}

/// The schema tab a group belongs to (GlobalPage.js `tab`): the
/// DESKTOP group rides the Appearance tab, everything else sits on
/// Region & fonts. Sounds/Users are tail tabs (SchemaPage tailTabs).
const fn tab_of_group(group: &str) -> &'static str {
    const fn eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    if eq(group, "DESKTOP") {
        "Appearance"
    } else {
        "Region & fonts"
    }
}

const GLOBAL_TABS: &[&str] = &["Region & fonts", "Appearance", "Sounds", "Users"];

static GLOBAL_ROWS: &[RowDef] = &[
    RowDef {
        opts: &[
            "", "en_US", "en_GB", "ar_SA", "bn_IN", "cs_CZ", "de_DE", "el_GR", "es_ES", "fa_IR",
            "fi_FI", "fr_FR", "he_IL", "hi_IN", "hu_HU", "id_ID", "it_IT", "ja_JP", "ko_KR",
            "ml_IN", "mr_IN", "nb_NO", "nl_NL", "pl_PL", "pt_PT", "pt_BR", "ro_RO", "ru_RU",
            "sv_SE", "ta_IN", "te_IN", "th_TH", "tr_TR", "uk_UA", "vi_VN", "zh_CN", "zh_TW",
        ],
        ..row(
            "REGION",
            "formatLocale",
            "Regional formats",
            "Dates, numbers and month names use this region.",
            Ctl::Picker,
        )
    },
    row(
        "REGION",
        "general.clock_format_24_h",
        "24-hour time",
        "Use 24-hour time everywhere in Redku. Turn off for 12-hour time with AM/PM.",
        Ctl::Toggle,
    ),
    row(
        "LOCATION",
        "weatherLocation",
        "Location",
        "Search a city; empty reads it from your IP.",
        Ctl::Text,
    ),
    row(
        "LOCATION",
        "timezone",
        "Time zone",
        "The system clock's time zone; applied live.",
        Ctl::Timezone,
    ),
    RowDef {
        opts: &["auto", "celsius", "fahrenheit"],
        ..row(
            "LOCATION",
            "weatherUnit",
            "Temperature units",
            "Auto follows your locale.",
            Ctl::Segmented,
        )
    },
    row(
        "INTERFACE",
        "showJapaneseGloss",
        "Japanese glosses",
        "Show Redku's Japanese glosses, decorative text and mark across the desktop. Off keeps English and Latin marks; CJK fonts, language support and your content are unaffected.",
        Ctl::Toggle,
    ),
    row(
        "FONT",
        "fontFamily",
        "System font",
        "The proportional face used by the shell and apps.",
        Ctl::Picker,
    ),
    row(
        "FONT",
        "terminalFontFamily",
        "Terminal font",
        "The monospace face used by terminals and code.",
        Ctl::Picker,
    ),
    RowDef {
        lo: 8.0,
        hi: 24.0,
        unit: " pt",
        precision: 0,
        ..row(
            "FONT",
            "fontSize",
            "Font size",
            "Base text size in points for apps and the terminal.",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.8,
        hi: 1.5,
        pct: true,
        precision: 2,
        ..row(
            "FONT",
            "fontScale",
            "Interface scale",
            "Scales the shell surfaces and popouts together.",
            Ctl::Slider,
        )
    },
    row(
        "DESKTOP",
        "deckFrostEnabled",
        "Blur and dim behind windows",
        "With an app open, the desktop around it blurs and darkens. Turn off to keep it clear.",
        Ctl::Toggle,
    ),
    RowDef {
        lo: 0.0,
        hi: 1.0,
        unit: "%",
        pct: true,
        precision: 2,
        ..row(
            "DESKTOP",
            "deckFrost",
            "Blur and dim strength",
            "How strong the blur and darkening get.",
            Ctl::Slider,
        )
    },
];

static DESKTOP_ROWS: &[RowDef] = &[
    row(
        "SHELL RELOAD",
        "reloadCover",
        "Reload cover",
        "Shown while the desktop shell restarts",
        Ctl::ReloadCover,
    ),
    row(
        "APPEARANCE",
        "notifications.show_images",
        "Show images in notifications",
        "Shows a sent image, or the app icon when no image is attached",
        Ctl::Toggle,
    ),
    RowDef {
        lo: 40.0,
        hi: 90.0,
        unit: "%",
        precision: 0,
        ..row(
            "LAYOUT",
            "clipboard.widthPercent",
            "Width",
            "How much of the screen the clipboard panel spans",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 24.0,
        hi: 72.0,
        unit: "%",
        precision: 0,
        ..row(
            "LAYOUT",
            "clipboard.heightPercent",
            "Height",
            "How tall the clipboard panel can be",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 20.0,
        unit: "%",
        precision: 0,
        ..row(
            "LAYOUT",
            "clipboard.bottomPercent",
            "Bottom offset",
            "How far the panel rests above the screen edge; zero sits it on the edge",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 32.0,
        unit: "px",
        precision: 0,
        ..row(
            "CORNERS",
            "clipboard.panelRadius",
            "Panel rounding",
            "Roundness of the outer clipboard panel",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 32.0,
        unit: "px",
        precision: 0,
        ..row(
            "CORNERS",
            "clipboard.paneRadius",
            "Pane rounding",
            "Roundness of the Clipboard and Starred panes",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 32.0,
        unit: "px",
        precision: 0,
        ..row(
            "CORNERS",
            "clipboard.cardRadius",
            "Card rounding",
            "Roundness of individual clipboard cards",
            Ctl::Stepper,
        )
    },
];

fn format_row_value(rowdef: &RowDef, value: &Value) -> String {
    let v = value.as_f64().unwrap_or(0.0);
    match rowdef.ctl {
        Ctl::Stepper => format!("{}{}", v.round() as i64, rowdef.unit),
        Ctl::Slider if rowdef.pct => format!("{}%", (v * 100.0).round() as i64),
        Ctl::Slider => format!("{:.*}{}", rowdef.precision as usize, v, rowdef.unit),
        _ => get_string_from_value(value),
    }
}

fn get_string_from_value(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// Shared hand-rolled controls (divs only)
// ---------------------------------------------------------------------------

fn section_header(title: &str) -> gpui::AnyElement {
    div()
        .pt_2()
        .pb_1()
        .text_size(px(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(ACCENT))
        .child(title.to_string())
        .into_any()
}

fn feedback_line(text: &str) -> gpui::AnyElement {
    div()
        .text_size(px(13.))
        .text_color(rgba(ERR))
        .child(text.to_string())
        .into_any()
}

fn row_shell(
    label: &str,
    desc: &str,
    value: Option<String>,
    control: gpui::AnyElement,
) -> gpui::AnyElement {
    let mut left = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_color(rgba(TEXT)).child(label.to_string()));
    if !desc.is_empty() {
        left = left.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(desc.to_string()),
        );
    }
    if let Some(value) = value {
        left = left.child(div().text_size(px(12.)).text_color(rgba(DIM)).child(value));
    }
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_4()
        .px_4()
        .py_3()
        .rounded_md()
        .bg(rgba(PANEL))
        .border_1()
        .border_color(rgba(BORDER))
        .child(left)
        .child(control)
        .into_any()
}

fn small_button(
    id: String,
    label: &str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(BORDER))
        .bg(rgba(if primary { ACCENT } else { BG }))
        .text_color(rgba(if primary { ON_ACCENT } else { TEXT }))
        .on_click(on_click)
        .child(label.to_string())
        .into_any()
}

fn toggle_control(
    id: String,
    on: bool,
    dimmed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let track = div()
        .id(id)
        .w(px(52.))
        .h(px(28.))
        .rounded_full()
        .cursor_pointer()
        .flex()
        .items_center()
        .px_1()
        .bg(rgba(if on { ACCENT } else { TRACK }))
        .border_1()
        .border_color(rgba(BORDER))
        .on_click(on_click);
    let track = if on {
        track.justify_end()
    } else {
        track.justify_start()
    };
    let track = track.child(div().size(px(20.)).rounded_full().bg(rgba(0xffffffff)));
    if dimmed {
        track.opacity(0.45).into_any()
    } else {
        track.into_any()
    }
}

fn stepper_control(
    prefix: &str,
    label: String,
    on_dec: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_inc: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(small_button(format!("{prefix}-dec"), "<", false, on_dec))
        .child(
            div()
                .w(px(76.))
                .text_center()
                .text_color(rgba(TEXT))
                .child(label),
        )
        .child(small_button(format!("{prefix}-inc"), ">", false, on_inc))
        .into_any()
}

/// Slider track with a fixed width; bounds are captured on prepaint into
/// a shared map so press/move handlers map window x to a value. The
/// capture wrapper is a plain div whose single child is the track (the
/// on_children_prepainted bounds are its children's bounds).
fn slider_control(
    id: String,
    key: &str,
    fraction: f64,
    bounds_map: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let capture_map = bounds_map.clone();
    let capture_key = key.to_string();
    let fill = (SLIDER_WIDTH * fraction.clamp(0.0, 1.0) as f32).max(0.0);
    let thumb_left = (fill - 7.0).max(0.0);
    let track = div()
        .id(id)
        .relative()
        .w(px(SLIDER_WIDTH))
        .h(px(26.))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, on_down)
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .bg(rgba(TRACK))
                .child(div().h_full().w(px(fill)).rounded_full().bg(rgba(ACCENT))),
        )
        .child(
            div()
                .absolute()
                .left(px(thumb_left))
                .top(px(6.))
                .size(px(14.))
                .rounded_full()
                .bg(rgba(0xffffffff))
                .border_1()
                .border_color(rgba(BORDER)),
        );
    div()
        .on_children_prepainted(move |bounds_list, _window, _app| {
            if let Some(b) = bounds_list.first() {
                capture_map.borrow_mut().insert(capture_key.clone(), *b);
            }
        })
        .child(track)
        .into_any()
}

// ---------------------------------------------------------------------------
// GlobalPage (schema rows + timezone apply + injected fonts + IconTheme)
// ---------------------------------------------------------------------------

pub struct GlobalPage {
    tab: String,
    sounds_page: Option<Entity<SoundsPage>>,
    users_page: Option<Entity<crate::page_users::UsersPage>>,
    settings: Value,
    snapshot_error: Option<String>,
    feedback: String,
    scroll: ScrollHandle,
    pick_scroll: ScrollHandle,
    fonts: Vec<String>,
    current_timezone: String,
    tz_field: Entity<TextField>,
    location_field: Entity<TextField>,
    expanded_pick: Option<String>,
    icons: Vec<(String, String)>,
    icon_current: String,
    icon_error: Option<String>,
    dragging: Option<DragState>,
    slider_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl GlobalPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (settings, snapshot_error) = load_settings_snapshot();
        let fonts = fonts_via_fc_list();
        let current_timezone = read_timezone();

        let tz_field = cx.new(|cx| TextField::new(cx, "e.g. Europe/Berlin"));
        // Programmatic set leaves the field cursor at 0 (no setter in
        // text_field.rs); pressing End moves to the end. The typed value
        // is read whole on Apply, so edits stay correct either way.
        let tz_text = current_timezone.clone();
        tz_field.update(cx, |tf, _cx| tf.text = tz_text);

        let location_field = cx.new(|cx| TextField::new(cx, "City, or empty for IP location"));
        let location_text = get_string(&settings, "weatherLocation", "");
        location_field.update(cx, |tf, _cx| tf.text = location_text);

        let (icons, mut icon_error) = match backend::run_json(&["desktop", "icons"]) {
            Ok(v) => (icon_themes_from_value(&v), None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let icon_current = match backend::run_json(&["desktop", "icon-theme"]) {
            Ok(v) => v
                .get("theme")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string(),
            Err(e) => {
                if icon_error.is_none() {
                    icon_error = Some(e);
                }
                String::new()
            }
        };

        let page = GlobalPage {
            tab: "Region & fonts".to_string(),
            sounds_page: None,
            users_page: None,
            settings,
            snapshot_error,
            feedback: String::new(),
            scroll: ScrollHandle::new(),
            pick_scroll: ScrollHandle::new(),
            fonts,
            current_timezone,
            tz_field,
            location_field,
            expanded_pick: None,
            icons,
            icon_current,
            icon_error,
            dragging: None,
            slider_bounds: Rc::new(RefCell::new(HashMap::new())),
        };
        // Live settings subscription (QML Settings.revision): frames
        // replace the tree; the timezone/location fields keep their
        // typed text (they apply on Apply, like QML's local drafts).
        crate::live::subscribe_topic(cx, "settings", "global", |this, cx, frame| {
            this.settings = frame;
            this.snapshot_error = None;
            cx.notify();
        });
        page
    }

    /// Lazily builds the tail-tab pages on first open (QML loads
    /// SoundsSettings/UsersTab as part of GlobalPage).
    fn ensure_tab_pages(&mut self, cx: &mut Context<Self>) {
        if self.tab == "Sounds" && self.sounds_page.is_none() {
            self.sounds_page = Some(cx.new(SoundsPage::new));
        }
        if self.tab == "Users" && self.users_page.is_none() {
            self.users_page = Some(cx.new(crate::page_users::UsersPage::new));
        }
    }

    fn patch(&mut self, cx: &mut Context<Self>, path: &str, value: Value) -> bool {
        let ok = match patch_settings(path, &value) {
            Ok(_) => {
                set_path(&mut self.settings, path, value);
                self.feedback.clear();
                true
            }
            Err(e) => {
                self.feedback = e;
                false
            }
        };
        cx.notify();
        ok
    }

    fn apply_timezone(&mut self, cx: &mut Context<Self>) {
        let zone = self.tz_field.read(cx).text.trim().to_string();
        if zone.is_empty() {
            return;
        }
        let (code, _out, err) = run_capture("redku-host", &["time", "set-zone", &zone]);
        if code != 0 {
            self.feedback = if err.is_empty() {
                format!("redku-host time set-zone exited with code {code}")
            } else {
                err
            };
            cx.notify();
            return;
        }
        // Zone landed: refresh the shown value, then restart/reload the
        // shell exactly like GlobalPage.qml applyDone does.
        self.current_timezone = read_timezone();
        let shown = self.current_timezone.clone();
        self.tz_field.update(cx, |tf, _cx| tf.text = shown);
        restart_shell_after_timezone();
        self.feedback.clear();
        cx.notify();
    }

    fn apply_location(&mut self, cx: &mut Context<Self>) {
        let text = self.location_field.read(cx).text.trim().to_string();
        self.patch(cx, "weatherLocation", json!(text));
    }

    fn apply_icon_theme(&mut self, cx: &mut Context<Self>, code: String) {
        match backend::run(&["desktop", "icon-theme", "set", &code]) {
            Ok(_) => {
                self.icon_error = None;
                if let Ok(v) = backend::run_json(&["desktop", "icon-theme"]) {
                    if let Some(theme) = v.get("theme").and_then(|t| t.as_str()) {
                        self.icon_current = theme.to_string();
                    }
                }
            }
            Err(e) => self.icon_error = Some(e),
        }
        cx.notify();
    }

    fn row_precision(key: &str) -> u32 {
        GLOBAL_ROWS
            .iter()
            .find(|r| r.key == key)
            .map(|r| r.precision)
            .unwrap_or(2)
    }

    fn on_slider_down(&mut self, cx: &mut Context<Self>, key: String, x: f32, lo: f64, hi: f64) {
        let current = get_f64(&self.settings, &key, lo);
        let bounds = bounds_of(&self.slider_bounds, &key);
        let v = slider_down(&mut self.dragging, bounds, &key, x, current, lo, hi);
        let rounded = round_to(v, Self::row_precision(&key));
        set_path(&mut self.settings, &key, json!(rounded));
        cx.notify();
    }

    fn on_slider_move(&mut self, cx: &mut Context<Self>, x: f32) {
        let Some(drag) = self.dragging.clone() else {
            return;
        };
        let bounds = bounds_of(&self.slider_bounds, &drag.key);
        let v = slider_move(&drag, bounds, x);
        let rounded = round_to(v, Self::row_precision(&drag.key));
        set_path(&mut self.settings, &drag.key, json!(rounded));
        cx.notify();
    }

    fn on_slider_up(&mut self, cx: &mut Context<Self>) {
        let Some(key) = slider_up(&mut self.dragging) else {
            return;
        };
        let value = get_path(&self.settings, &key)
            .cloned()
            .unwrap_or(Value::Null);
        self.patch(cx, &key, value);
    }

    fn opts_for(&self, rowdef: &RowDef) -> Vec<String> {
        if rowdef.key == "fontFamily" || rowdef.key == "terminalFontFamily" {
            self.fonts.clone()
        } else {
            rowdef.opts.iter().map(|o| o.to_string()).collect()
        }
    }

    fn render_row(&self, cx: &mut Context<Self>, rowdef: &'static RowDef) -> gpui::AnyElement {
        let key = rowdef.key;
        match rowdef.ctl {
            Ctl::Toggle => {
                let on = get_bool(&self.settings, key, false);
                let handler_key = key.to_string();
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    toggle_control(
                        format!("global-toggle-{key}"),
                        on,
                        false,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_bool(&this.settings, &handler_key, false);
                            this.patch(cx, &handler_key, json!(!cur));
                        }),
                    ),
                )
            }
            Ctl::Stepper => {
                let cur = get_f64(&self.settings, key, rowdef.lo);
                let label = format_row_value(rowdef, &json!(cur));
                let dec_key = key.to_string();
                let inc_key = key.to_string();
                let (lo, hi) = (rowdef.lo, rowdef.hi);
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    stepper_control(
                        &format!("global-step-{key}"),
                        label,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.settings, &dec_key, lo);
                            let next = stepper_value(cur, -1, lo, hi) as i64;
                            this.patch(cx, &dec_key, json!(next));
                        }),
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.settings, &inc_key, lo);
                            let next = stepper_value(cur, 1, lo, hi) as i64;
                            this.patch(cx, &inc_key, json!(next));
                        }),
                    ),
                )
            }
            Ctl::Slider => {
                let cur = get_f64(&self.settings, key, rowdef.lo);
                let frac = slider_fraction(cur, rowdef.lo, rowdef.hi);
                let label = format_row_value(rowdef, &json!(cur));
                let down_key = key.to_string();
                let (lo, hi) = (rowdef.lo, rowdef.hi);
                let control = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(slider_control(
                        format!("global-slider-{key}"),
                        key,
                        frac,
                        self.slider_bounds.clone(),
                        cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                            this.on_slider_down(cx, down_key.clone(), ev.position.x.into(), lo, hi);
                        }),
                    ))
                    .child(div().w(px(52.)).text_color(rgba(TEXT)).child(label))
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, None, control)
            }
            Ctl::Segmented => {
                let current = get_string(&self.settings, key, "");
                let mut seg = div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .bg(rgba(BG))
                    .border_1()
                    .border_color(rgba(BORDER));
                let mut children: Vec<gpui::AnyElement> = Vec::new();
                for (i, opt) in rowdef.opts.iter().enumerate() {
                    let active = *opt == current;
                    let opt_key = key.to_string();
                    let opt_value = opt.to_string();
                    children.push(
                        div()
                            .id(format!("global-seg-{key}-{i}"))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { PANEL }))
                            .text_color(rgba(if active { ON_ACCENT } else { DIM }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.patch(cx, &opt_key, json!(opt_value.clone()));
                            }))
                            .child(cap_first(opt))
                            .into_any(),
                    );
                }
                seg = seg.children(children);
                row_shell(rowdef.label, rowdef.desc, None, seg.into_any())
            }
            Ctl::Picker => {
                let current = get_string(&self.settings, key, "");
                let opts = self.opts_for(rowdef);
                let expanded = self.expanded_pick.as_deref() == Some(key);
                let toggle_key = key.to_string();
                let mut list_children: Vec<gpui::AnyElement> = Vec::new();
                if expanded {
                    for (i, opt) in opts.iter().enumerate() {
                        let active = *opt == current;
                        let opt_key = key.to_string();
                        let opt_value = opt.clone();
                        list_children.push(
                            div()
                                .id(format!("global-pick-{key}-{i}"))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .bg(rgba(if active { PANEL } else { BG }))
                                .text_color(rgba(if active { ACCENT } else { TEXT }))
                                .on_click(cx.listener(move |this, _ev, _w, cx| {
                                    this.expanded_pick = None;
                                    this.patch(cx, &opt_key, json!(opt_value));
                                }))
                                .child(opt_label(opt))
                                .into_any(),
                        );
                    }
                }
                let mut control = div().flex().flex_col().gap_2().w(px(280.)).child(
                    div()
                        .id(format!("global-pickbtn-{key}"))
                        .w_full()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .px_3()
                        .py_2()
                        .rounded_md()
                        .cursor_pointer()
                        .bg(rgba(BG))
                        .border_1()
                        .border_color(rgba(BORDER))
                        .text_color(rgba(TEXT))
                        .on_click(cx.listener(move |this, _ev, _w, cx| {
                            this.expanded_pick =
                                if this.expanded_pick.as_deref() == Some(toggle_key.as_str()) {
                                    None
                                } else {
                                    Some(toggle_key.clone())
                                };
                            cx.notify();
                        }))
                        .child(opt_label(&current))
                        .child(div().text_color(rgba(DIM)).child(t("▾"))),
                );
                if expanded {
                    control = control.child(
                        div()
                            .id(format!("global-picklist-{key}"))
                            .w_full()
                            .h(px(190.))
                            .overflow_y_scroll()
                            .track_scroll(&self.pick_scroll)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_1()
                            .rounded_md()
                            .bg(rgba(BG))
                            .border_1()
                            .border_color(rgba(BORDER))
                            .children(list_children),
                    );
                }
                row_shell(rowdef.label, rowdef.desc, None, control.into_any())
            }
            Ctl::Text => {
                let control = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(280.)).child(self.location_field.clone()))
                    .child(small_button(
                        "global-location-apply".to_string(),
                        "Apply",
                        false,
                        cx.listener(|this, _ev, _w, cx| this.apply_location(cx)),
                    ))
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, None, control)
            }
            Ctl::Timezone => {
                let zone_hint = if self.current_timezone.is_empty() {
                    None
                } else {
                    Some(format!("Current: {}", self.current_timezone))
                };
                let control = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(280.)).child(self.tz_field.clone()))
                    .child(small_button(
                        "global-tz-apply".to_string(),
                        "Apply",
                        true,
                        cx.listener(|this, _ev, _w, cx| this.apply_timezone(cx)),
                    ))
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, zone_hint, control)
            }
            Ctl::ReloadCover => row_shell(
                rowdef.label,
                rowdef.desc,
                None,
                div().text_color(rgba(DIM)).child(t("—")).into_any(),
            ),
        }
    }

    fn render_icon_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        children.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(ACCENT))
                        .child(t("ICONS")),
                )
                .child(div().text_color(rgba(TEXT)).child(t("App icon theme")))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(if self.icon_error.is_some() { ERR } else { DIM }))
                        .child(self.icon_error.clone().unwrap_or_else(|| {
                            "The installed icon set used by apps and the Redku shell.".to_string()
                        })),
                )
                .into_any(),
        );
        if self.icons.is_empty() {
            children.push(
                div()
                    .text_color(rgba(DIM))
                    .child(t("No icon themes found."))
                    .into_any(),
            );
        }
        for (i, (code, name)) in self.icons.iter().enumerate() {
            let active = *code == self.icon_current;
            let picked = code.clone();
            let mut radio = div()
                .w(px(18.))
                .h(px(18.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(rgba(ACCENT));
            if active {
                radio = radio.child(div().size(px(10.)).rounded_full().bg(rgba(ACCENT)));
            }
            children.push(
                div()
                    .id(format!("global-icon-{i}"))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(if active { BG } else { PANEL }))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.apply_icon_theme(cx, picked.clone());
                    }))
                    .child(radio)
                    .child(div().text_color(rgba(TEXT)).child(name.clone()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(code.clone()),
                    )
                    .into_any(),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_md()
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(BORDER))
            .children(children)
            .into_any()
    }
}

impl Render for GlobalPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        if let Some(err) = &self.snapshot_error {
            sections.push(feedback_line(err));
        }
        if !self.feedback.is_empty() {
            sections.push(feedback_line(&self.feedback.clone()));
        }
        let mut prev_group = "";
        // Clone the row list references up front so rendering borrows stay
        // simple; GLOBAL_ROWS is 'static.
        let rows: Vec<&'static RowDef> = GLOBAL_ROWS.iter().collect();
        for rowdef in rows {
            if rowdef.tab != self.tab.as_str() {
                continue;
            }
            if rowdef.key == "deckFrost" && !get_bool(&self.settings, "deckFrostEnabled", false) {
                continue;
            }
            if rowdef.group != prev_group {
                sections.push(section_header(rowdef.group));
                prev_group = rowdef.group;
            }
            sections.push(self.render_row(cx, rowdef));
            // IconThemeSettings sits at the end of the Region & fonts tab
            // in QML (after the FONT group, before Appearance).
            if rowdef.key == "fontScale" {
                sections.push(self.render_icon_section(cx));
            }
        }
        // SchemaPage tab bar: schema tabs first, then the Sounds and
        // Users tail tabs.
        let mut tabbar = div().flex().flex_row().flex_wrap().gap_1().px_5().pt_4();
        for (index, tab) in GLOBAL_TABS.iter().enumerate() {
            let selected = self.tab == *tab;
            let picked = tab.to_string();
            tabbar = tabbar.child(
                div()
                    .id(("global-tab", index as u64))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if selected { ACCENT } else { BORDER }))
                    .bg(rgba(if selected { ACCENT } else { PANEL }))
                    .text_color(rgba(if selected { ON_ACCENT } else { DIM }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.tab = picked.clone();
                        this.ensure_tab_pages(cx);
                        cx.notify();
                    }))
                    .child(tab.to_string()),
            );
        }

        let mut root = div()
            .id("global-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                this.on_slider_move(cx, ev.position.x.into());
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _w, cx| this.on_slider_up(cx)),
            )
            .child(tabbar);
        if self.tab == "Sounds" {
            if let Some(page) = &self.sounds_page {
                root = root.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(page.clone()),
                );
            }
        } else if self.tab == "Users" {
            if let Some(page) = &self.users_page {
                root = root.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(page.clone()),
                );
            }
        } else {
            root = root.child(
                div()
                    .id("global-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_5()
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(sections),
            );
        }
        root
    }
}

// ---------------------------------------------------------------------------
// DesktopPage (schema rows + clipboard storage card)
// ---------------------------------------------------------------------------

pub struct DesktopPage {
    settings: Value,
    snapshot_error: Option<String>,
    feedback: String,
    scroll: ScrollHandle,
    clip_stats: Option<ClipboardStats>,
    clip_error: Option<String>,
    clip_busy: bool,
}

impl DesktopPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (settings, snapshot_error) = load_settings_snapshot();
        let mut page = DesktopPage {
            settings,
            snapshot_error,
            feedback: String::new(),
            scroll: ScrollHandle::new(),
            clip_stats: None,
            clip_error: None,
            clip_busy: false,
        };
        page.load_clip_stats();
        crate::live::subscribe_topic(cx, "settings", "desktop", |this, cx, frame| {
            this.settings = frame;
            this.snapshot_error = None;
            cx.notify();
        });
        page
    }

    fn patch(&mut self, cx: &mut Context<Self>, path: &str, value: Value) -> bool {
        let ok = match patch_settings(path, &value) {
            Ok(_) => {
                set_path(&mut self.settings, path, value);
                self.feedback.clear();
                true
            }
            Err(e) => {
                self.feedback = e;
                false
            }
        };
        cx.notify();
        ok
    }

    fn load_clip_stats(&mut self) {
        if self.clip_busy {
            return;
        }
        self.clip_busy = true;
        match backend::run_json(&["clipboard", "stats"]) {
            Ok(v) => {
                self.clip_stats = Some(clipboard_stats_from_value(&v));
                self.clip_error = None;
            }
            Err(e) => {
                self.clip_error = Some(if e.is_empty() {
                    "Couldn't read the clipboard size: the shell daemon is not answering."
                        .to_string()
                } else {
                    e
                });
            }
        }
        self.clip_busy = false;
    }

    fn prune_history(&mut self, cx: &mut Context<Self>) {
        if self.clip_busy {
            return;
        }
        self.clip_busy = true;
        // The prune prints the report it just refreshed (DesktopPage.qml),
        // so one command updates the row; fall back to stats if unreadable.
        match backend::run_json(&["clipboard", "prune"]) {
            Ok(v) if v.is_object() => {
                self.clip_stats = Some(clipboard_stats_from_value(&v));
                self.clip_error = None;
            }
            Ok(_) => {
                self.clip_busy = false;
                self.load_clip_stats();
            }
            Err(e) => {
                self.clip_error = Some(if e.is_empty() {
                    "Couldn't prune the clipboard history.".to_string()
                } else {
                    e
                });
            }
        }
        self.clip_busy = false;
        cx.notify();
    }

    fn render_row(&self, cx: &mut Context<Self>, rowdef: &'static RowDef) -> gpui::AnyElement {
        let key = rowdef.key;
        match rowdef.ctl {
            Ctl::Toggle => {
                let on = get_bool(&self.settings, key, false);
                let handler_key = key.to_string();
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    toggle_control(
                        format!("desktop-toggle-{key}"),
                        on,
                        false,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_bool(&this.settings, &handler_key, false);
                            this.patch(cx, &handler_key, json!(!cur));
                        }),
                    ),
                )
            }
            Ctl::Stepper => {
                let cur = get_f64(&self.settings, key, rowdef.lo);
                let label = format_row_value(rowdef, &json!(cur));
                let (lo, hi) = (rowdef.lo, rowdef.hi);
                let dec_key = key.to_string();
                let inc_key = key.to_string();
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    stepper_control(
                        &format!("desktop-step-{key}"),
                        label,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.settings, &dec_key, lo);
                            let next = stepper_value(cur, -1, lo, hi) as i64;
                            this.patch(cx, &dec_key, json!(next));
                        }),
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.settings, &inc_key, lo);
                            let next = stepper_value(cur, 1, lo, hi) as i64;
                            this.patch(cx, &inc_key, json!(next));
                        }),
                    ),
                )
            }
            Ctl::ReloadCover => {
                // Simplified slice of ReloadCoverControl: kind chip, asset
                // name, enabled toggle and Default. No preview/import yet.
                let desc = normalize_reload_cover(get_path(&self.settings, "reloadCover"));
                let chip = reload_cover_kind_label(&desc);
                let path = desc
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = desc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let enabled = desc
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let value = if path.is_empty() { None } else { Some(name) };
                let toggle_desc = desc.clone();
                let control = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_end()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgba(BG))
                            .border_1()
                            .border_color(rgba(BORDER))
                            .text_size(px(11.))
                            .text_color(rgba(TEXT))
                            .child(chip),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(toggle_control(
                                "desktop-reloadcover-toggle".to_string(),
                                enabled,
                                path.is_empty(),
                                cx.listener(move |this, _ev, _w, cx| {
                                    let mut next = toggle_desc.clone();
                                    let was_enabled = next
                                        .get("enabled")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(true);
                                    if let Some(obj) = next.as_object_mut() {
                                        obj.insert("enabled".to_string(), json!(!was_enabled));
                                    }
                                    this.patch(cx, "reloadCover", next);
                                }),
                            ))
                            .child(small_button(
                                "desktop-reloadcover-default".to_string(),
                                "DEFAULT",
                                false,
                                cx.listener(|this, _ev, _w, cx| {
                                    this.patch(cx, "reloadCover", empty_reload_cover());
                                }),
                            )),
                    )
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, value, control)
            }
            _ => {
                let value = get_path(&self.settings, key)
                    .map(get_string_from_value)
                    .unwrap_or_default();
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    div().text_color(rgba(DIM)).child(value).into_any(),
                )
            }
        }
    }

    fn render_storage_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let (size, desc) = match (&self.clip_error, &self.clip_stats) {
            (Some(e), _) => (String::new(), e.clone()),
            (None, Some(s)) => (storage_size(s), storage_desc(s)),
            (None, None) => (
                String::new(),
                "Measuring what the history holds…".to_string(),
            ),
        };
        let weekly = match &self.clip_stats {
            Some(s) => weekly_desc(s, now_secs()),
            None => {
                "Drops unstarred items once a week, without asking. Has not run yet.".to_string()
            }
        };
        let prune_weekly = get_bool(&self.settings, "clipboard.pruneWeekly", false);
        let storage_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(t("STORAGE")))
            .child(row_shell(
                "History size",
                &desc,
                if size.is_empty() { None } else { Some(size) },
                div().into_any(),
            ))
            .child(row_shell(
                "Prune history",
                "Drops every item you have not starred. Favorites are never pruned.",
                None,
                small_button(
                    "desktop-clip-prune".to_string(),
                    "PRUNE",
                    true,
                    cx.listener(|this, _ev, _w, cx| this.prune_history(cx)),
                ),
            ))
            .child(row_shell(
                "Prune weekly",
                &weekly,
                None,
                toggle_control(
                    "desktop-clip-prune-weekly".to_string(),
                    prune_weekly,
                    false,
                    cx.listener(|this, _ev, _w, cx| {
                        let cur = get_bool(&this.settings, "clipboard.pruneWeekly", false);
                        this.patch(cx, "clipboard.pruneWeekly", json!(!cur));
                    }),
                ),
            ))
            .into_any();
        storage_card
    }
}

impl Render for DesktopPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        if let Some(err) = &self.snapshot_error {
            sections.push(feedback_line(err));
        }
        if !self.feedback.is_empty() {
            sections.push(feedback_line(&self.feedback.clone()));
        }
        let mut prev_group = "";
        for rowdef in DESKTOP_ROWS {
            if rowdef.group != prev_group {
                sections.push(section_header(rowdef.group));
                prev_group = rowdef.group;
            }
            sections.push(self.render_row(cx, rowdef));
        }
        sections.push(self.render_storage_section(cx));
        div()
            .id("desktop-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .child(
                div()
                    .id("desktop-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_5()
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(sections),
            )
    }
}

// ---------------------------------------------------------------------------
// SoundsPage (master switch + volume + per-event rows)
// ---------------------------------------------------------------------------

struct SoundEventRowState {
    event: String,
    label: String,
    desc: String,
    file: String,
    enabled: bool,
    field: Entity<TextField>,
}

struct SoundGroupState {
    title: String,
    rows: Vec<SoundEventRowState>,
}

pub struct SoundsPage {
    settings: Value,
    snapshot_error: Option<String>,
    feedback: String,
    scroll: ScrollHandle,
    groups: Vec<SoundGroupState>,
    dragging: Option<DragState>,
    slider_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
}

impl SoundsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (settings, snapshot_error) = load_settings_snapshot();
        let data = build_sound_groups(&settings);
        let mut groups = Vec::new();
        for group in data {
            let mut rows = Vec::new();
            for ev in group.events {
                let field = cx.new(|cx| TextField::new(cx, "Custom sound file (empty = built-in)"));
                let text = ev.file.clone();
                // See GlobalPage::new on the cursor-at-0 caveat.
                field.update(cx, |tf, _cx| tf.text = text);
                rows.push(SoundEventRowState {
                    event: ev.event,
                    label: ev.label,
                    desc: ev.desc,
                    file: ev.file,
                    enabled: ev.enabled,
                    field,
                });
            }
            groups.push(SoundGroupState {
                title: group.title,
                rows,
            });
        }
        let page = SoundsPage {
            settings,
            snapshot_error,
            feedback: String::new(),
            scroll: ScrollHandle::new(),
            groups,
            dragging: None,
            slider_bounds: Rc::new(RefCell::new(HashMap::new())),
        };
        // Live settings subscription: clean rows track the frame;
        // a row whose field holds typed-unapplied text is kept.
        // Gated on "global": Sounds is a tab inside the General page.
        crate::live::subscribe_topic(cx, "settings", "global", |this, cx, frame| {
            this.adopt_settings_frame(cx, &frame);
        });
        page
    }

    fn adopt_settings_frame(&mut self, cx: &mut Context<Self>, frame: &Value) {
        self.settings = frame.clone();
        self.snapshot_error = None;
        for group in self.groups.iter_mut() {
            for row in group.rows.iter_mut() {
                let data = sound_event_data(frame, &row.event, &row.label, &row.desc);
                row.enabled = data.enabled;
                let field_text = row.field.read(cx).text.clone();
                if field_text == row.file {
                    if field_text != data.file {
                        let text = data.file.clone();
                        row.field.update(cx, |tf, _cx| tf.text = text);
                    }
                    row.file = data.file;
                }
            }
        }
        cx.notify();
    }

    fn master_on(&self) -> bool {
        // QML: Settings.get("sounds.enabled") !== false
        get_path(&self.settings, "sounds.enabled") != Some(&Value::Bool(false))
    }

    fn volume(&self) -> i64 {
        let v = get_f64(&self.settings, "sounds.volume", 100.0);
        clamp_f64(v.round(), 0.0, 100.0) as i64
    }

    fn patch(&mut self, cx: &mut Context<Self>, path: &str, value: Value) -> bool {
        let ok = match patch_settings(path, &value) {
            Ok(_) => {
                set_path(&mut self.settings, path, value);
                self.feedback.clear();
                true
            }
            Err(e) => {
                self.feedback = e;
                false
            }
        };
        cx.notify();
        ok
    }

    fn preview(&mut self, cx: &mut Context<Self>, event: &str, file: &str, report: bool) {
        match backend::daemon_call(
            "sounds.preview",
            Some(&json!({"event": event, "file": file})),
        ) {
            Ok(_) => {
                if report {
                    self.feedback.clear();
                }
            }
            Err(e) => {
                if report {
                    self.feedback = e;
                }
            }
        }
        cx.notify();
    }

    fn set_event_file(&mut self, cx: &mut Context<Self>, gi: usize, ri: usize) {
        if !self.master_on() {
            return;
        }
        let (event, text) = {
            let row = &self.groups[gi].rows[ri];
            (
                row.event.clone(),
                row.field.read(cx).text.trim().to_string(),
            )
        };
        let path = format!("sounds.events.{event}.file");
        if self.patch(cx, &path, json!(text.clone())) {
            self.groups[gi].rows[ri].file = text.clone();
            // Mirrors SoundEventRow.qml picker accept: save, then preview it.
            self.preview(cx, &event, &text, true);
        }
    }

    fn reset_event_file(&mut self, cx: &mut Context<Self>, gi: usize, ri: usize) {
        if !self.master_on() {
            return;
        }
        let event = self.groups[gi].rows[ri].event.clone();
        let path = format!("sounds.events.{event}.file");
        if self.patch(cx, &path, json!("")) {
            self.groups[gi].rows[ri].file = String::new();
            let field = self.groups[gi].rows[ri].field.clone();
            field.update(cx, |tf, _cx| tf.text.clear());
            cx.notify();
        }
    }

    fn on_slider_down(&mut self, cx: &mut Context<Self>, x: f32) {
        let bounds = bounds_of(&self.slider_bounds, "sounds.volume");
        let current = self.volume() as f64;
        let v = slider_down(
            &mut self.dragging,
            bounds,
            "sounds.volume",
            x,
            current,
            0.0,
            100.0,
        );
        set_path(&mut self.settings, "sounds.volume", json!(v.round() as i64));
        cx.notify();
    }

    fn on_slider_move(&mut self, cx: &mut Context<Self>, x: f32) {
        let Some(drag) = self.dragging.clone() else {
            return;
        };
        let bounds = bounds_of(&self.slider_bounds, &drag.key);
        let v = slider_move(&drag, bounds, x);
        set_path(&mut self.settings, "sounds.volume", json!(v.round() as i64));
        cx.notify();
    }

    fn on_slider_up(&mut self, cx: &mut Context<Self>) {
        let Some(_key) = slider_up(&mut self.dragging) else {
            return;
        };
        let volume = self.volume();
        // Volume settles once on release (QML 350ms timer), then previews.
        if self.patch(cx, "sounds.volume", json!(volume)) {
            self.preview(cx, "notification", "", false);
        }
    }

    fn render_event_row(
        &self,
        cx: &mut Context<Self>,
        gi: usize,
        ri: usize,
        row: &SoundEventRowState,
    ) -> gpui::AnyElement {
        let master = self.master_on();
        let value = if row.file.is_empty() {
            "Built-in".to_string()
        } else {
            file_name(&row.file)
        };
        let desc = if row.desc.is_empty() {
            value.clone()
        } else {
            format!("{} · {}", row.desc, value)
        };
        let event = row.event.clone();

        let play_event = event.clone();
        let set_gi = gi;
        let set_ri = ri;
        let reset_gi = gi;
        let reset_ri = ri;
        let toggle_event = event.clone();
        let toggle_file = row.file.clone();
        let toggle_enabled = row.enabled;

        let mut buttons = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(small_button(
                format!("sounds-play-{gi}-{ri}"),
                "Play",
                false,
                cx.listener(move |this, _ev, _w, cx| {
                    if this.master_on() {
                        this.preview(cx, &play_event, "", true);
                    }
                }),
            ))
            .child(small_button(
                format!("sounds-set-{gi}-{ri}"),
                if row.file.is_empty() {
                    "Set file"
                } else {
                    "Change"
                },
                false,
                cx.listener(move |this, _ev, _w, cx| {
                    this.set_event_file(cx, set_gi, set_ri);
                }),
            ));
        if !row.file.is_empty() {
            buttons = buttons.child(small_button(
                format!("sounds-remove-{gi}-{ri}"),
                "Remove",
                false,
                cx.listener(move |this, _ev, _w, cx| {
                    this.reset_event_file(cx, reset_gi, reset_ri);
                }),
            ));
        }
        buttons = buttons.child(toggle_control(
            format!("sounds-toggle-{gi}-{ri}"),
            toggle_enabled,
            false,
            cx.listener(move |this, _ev, _w, cx| {
                if !this.master_on() {
                    return;
                }
                let path = format!("sounds.events.{toggle_event}.enabled");
                if this.patch(cx, &path, json!(!toggle_enabled)) {
                    if let Some(g) = this.groups.get_mut(gi) {
                        if let Some(r) = g.rows.get_mut(ri) {
                            r.enabled = !toggle_enabled;
                            let _ = &toggle_file;
                        }
                    }
                }
            }),
        ));

        let control_inner = div()
            .flex()
            .flex_col()
            .gap_2()
            .items_end()
            .child(buttons)
            .child(div().w(px(280.)).child(row.field.clone()))
            .into_any();
        let control = if master {
            control_inner
        } else {
            div().opacity(0.45).child(control_inner).into_any()
        };
        row_shell(&row.label, &desc, None, control)
    }
}

impl Render for SoundsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        if let Some(err) = &self.snapshot_error {
            sections.push(feedback_line(err));
        }
        if !self.feedback.is_empty() {
            sections.push(feedback_line(&self.feedback.clone()));
        }

        let master = self.master_on();
        let volume = self.volume();
        let volume_frac = slider_fraction(volume as f64, 0.0, 100.0);
        sections.push(section_header(t("SOUNDS")));
        let master_desc = if self.feedback.is_empty() {
            "Turn every sound below on or off at once. Apps and media are not affected.".to_string()
        } else {
            self.feedback.clone()
        };
        sections.push(row_shell(
            "Desktop sounds",
            &master_desc,
            None,
            toggle_control(
                "sounds-master".to_string(),
                master,
                false,
                cx.listener(|this, _ev, _w, cx| {
                    let next = !this.master_on();
                    this.patch(cx, "sounds.enabled", json!(next));
                }),
            ),
        ));
        let volume_control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(slider_control(
                "sounds-volume".to_string(),
                "sounds.volume",
                volume_frac,
                self.slider_bounds.clone(),
                cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                    if this.master_on() {
                        this.on_slider_down(cx, ev.position.x.into());
                    }
                }),
            ))
            .child(
                div()
                    .w(px(52.))
                    .text_color(rgba(TEXT))
                    .child(format!("{volume}%")),
            )
            .into_any();
        let volume_desc =
            format!("How loud these sounds play, relative to the output volume: {volume}%.");
        sections.push(row_shell("Volume", &volume_desc, None, volume_control));

        for (gi, group) in self.groups.iter().enumerate() {
            sections.push(section_header(&group.title));
            for (ri, row) in group.rows.iter().enumerate() {
                sections.push(self.render_event_row(cx, gi, ri, row));
            }
        }

        div()
            .id("sounds-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                this.on_slider_move(cx, ev.position.x.into());
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| this.on_slider_up(cx)),
            )
            .child(
                div()
                    .id("sounds-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px_5()
                    .py_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(sections),
            )
    }
}

// ---------------------------------------------------------------------------
// Tests: pure row-state logic only (no daemon, no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_path_roundtrip() {
        let mut root = json!({});
        set_path(&mut root, "sounds.events.shutter.file", json!("/tmp/a.ogg"));
        set_path(&mut root, "sounds.events.shutter.enabled", json!(true));
        set_path(&mut root, "sounds.volume", json!(40));
        assert_eq!(
            get_path(&root, "sounds.events.shutter.file"),
            Some(&json!("/tmp/a.ogg"))
        );
        assert!(get_bool(&root, "sounds.events.shutter.enabled", false));
        assert_eq!(get_f64(&root, "sounds.volume", 0.0), 40.0);
        assert_eq!(get_path(&root, "sounds.missing.deep"), None);
        // Overwriting a scalar with a subtree replaces it, and vice versa.
        set_path(&mut root, "sounds.volume.max", json!(9));
        assert_eq!(get_path(&root, "sounds.volume.max"), Some(&json!(9)));
    }

    #[test]
    fn stepper_clamps_and_rounds() {
        assert_eq!(stepper_value(39.6, 1, 40.0, 90.0), 41.0);
        assert_eq!(stepper_value(40.0, -1, 40.0, 90.0), 40.0);
        assert_eq!(stepper_value(90.0, 1, 40.0, 90.0), 90.0);
        assert_eq!(stepper_value(24.0, -1, 8.0, 24.0), 23.0);
    }

    #[test]
    fn slider_math_is_clamped() {
        assert_eq!(slider_fraction(0.5, 0.0, 1.0), 0.5);
        assert_eq!(slider_fraction(-1.0, 0.0, 1.0), 0.0);
        assert_eq!(slider_fraction(2.0, 0.0, 1.0), 1.0);
        assert_eq!(slider_fraction(5.0, 5.0, 5.0), 0.0);
        assert_eq!(
            slider_value_from_position(50.0, 100.0, 200.0, 0.0, 100.0),
            0.0
        );
        assert_eq!(
            slider_value_from_position(200.0, 100.0, 200.0, 0.0, 100.0),
            50.0
        );
        assert_eq!(
            slider_value_from_position(400.0, 100.0, 200.0, 0.0, 100.0),
            100.0
        );
        let dragged = slider_value_from_drag(50.0, 100.0, 240.0, SLIDER_WIDTH, 0.0, 100.0);
        assert!((dragged - 100.0).abs() < 1e-9);
    }

    #[test]
    fn drag_state_lifecycle() {
        let mut dragging = None;
        let v = slider_down(&mut dragging, None, "sounds.volume", 10.0, 25.0, 0.0, 100.0);
        assert_eq!(v, 25.0); // no bounds yet: press alone does not jump
        let drag = dragging.clone().expect("dragging");
        let moved = slider_move(&drag, None, 10.0 + SLIDER_WIDTH / 4.0);
        assert!((moved - 50.0).abs() < 1e-9);
        assert_eq!(slider_up(&mut dragging), Some("sounds.volume".to_string()));
        assert_eq!(slider_up(&mut dragging), None);
    }

    #[test]
    fn human_bytes_mirrors_qml() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(1_048_576), "1.0 MB");
        assert_eq!(human_bytes(1_073_741_824), "1.00 GB");
    }

    #[test]
    fn clipboard_rows_format() {
        let stats = clipboard_stats_from_value(&json!({
            "items": 3, "bytes": 2048, "textBytes": 1024, "imageBytes": 1024, "lastPrune": 1000
        }));
        assert_eq!(storage_size(&stats), "2.0 KB");
        assert_eq!(
            storage_desc(&stats),
            "3 items · text 1.0 KB · images 1.0 KB"
        );
        assert!(weekly_desc(&stats, 1000).ends_with("Last run today."));
        assert!(weekly_desc(&stats, 1000 + 3 * 86_400).ends_with("Last run 3 day(s) ago."));
        let never = ClipboardStats::default();
        assert!(weekly_desc(&never, 999_999).ends_with("Has not run yet."));
    }

    #[test]
    fn font_list_dedupes_and_filters() {
        let fonts = parse_font_list("Inter\n\n JetBrains Mono \nInter\n");
        assert_eq!(
            fonts,
            vec!["Inter".to_string(), "JetBrains Mono".to_string()]
        );
    }

    #[test]
    fn file_name_and_opt_labels() {
        assert_eq!(file_name("/home/u/a/b.ogg"), "b.ogg");
        assert_eq!(file_name("b.ogg"), "b.ogg");
        assert_eq!(opt_label(""), "System");
        assert_eq!(opt_label("en_US"), "en_US");
        assert_eq!(cap_first("celsius"), "Celsius");
        assert_eq!(cap_first(""), "");
    }

    #[test]
    fn reload_cover_normalizes_like_js() {
        assert_eq!(normalize_reload_cover(None), empty_reload_cover());
        assert_eq!(
            normalize_reload_cover(Some(&json!({"path": "/x.png", "kind": "nope"}))),
            empty_reload_cover()
        );
        let v = normalize_reload_cover(Some(&json!({
            "path": "/media/cover.mp4", "kind": "video", "bytes": 12.9, "enabled": false
        })));
        assert_eq!(v.get("name").and_then(|x| x.as_str()), Some("cover.mp4"));
        assert_eq!(v.get("bytes").and_then(|x| x.as_i64()), Some(12));
        assert_eq!(reload_cover_kind_label(&v), "CUSTOM OFF");
        assert_eq!(reload_cover_kind_label(&empty_reload_cover()), "DEFAULT");
    }

    #[test]
    fn icon_themes_skip_empty_codes() {
        let v = json!([
            {"code": "Papirus", "name": "Papirus"},
            {"code": "", "name": "Broken"},
            {"code": "Adwaita"}
        ]);
        assert_eq!(
            icon_themes_from_value(&v),
            vec![
                ("Papirus".to_string(), "Papirus".to_string()),
                ("Adwaita".to_string(), "Adwaita".to_string()),
            ]
        );
        assert!(icon_themes_from_value(&Value::Null).is_empty());
    }

    #[test]
    fn sound_groups_merge_snapshot_state() {
        let snapshot = json!({
            "sounds": {
                "enabled": false,
                "volume": 42,
                "events": {
                    "shutter": {"file": "/tmp/pop.ogg", "enabled": true},
                    "mystery-event": {"file": "", "enabled": true}
                }
            }
        });
        let groups = build_sound_groups(&snapshot);
        assert_eq!(groups.len(), 4); // 3 QML groups + OTHER
        assert_eq!(groups[0].title, "NOTIFICATIONS");
        assert_eq!(groups[0].events.len(), 2);
        let shutter = groups[2]
            .events
            .iter()
            .find(|e| e.event == "shutter")
            .expect("shutter row");
        assert_eq!(shutter.file, "/tmp/pop.ogg");
        assert!(shutter.enabled);
        let notification = &groups[0].events[0];
        assert_eq!(notification.file, "");
        assert!(!notification.enabled);
        let other = &groups[3];
        assert_eq!(other.title, "OTHER");
        assert_eq!(other.events[0].event, "mystery-event");
        assert!(other.events[0].enabled);
    }

    #[test]
    fn timezone_restart_fallback_only_on_code_4() {
        assert!(needs_shell_reload(4));
        assert!(!needs_shell_reload(0));
        assert!(!needs_shell_reload(1));
    }

    #[test]
    fn row_value_formatting() {
        let step = DESKTOP_ROWS
            .iter()
            .find(|r| r.key == "clipboard.widthPercent")
            .expect("width row");
        assert_eq!(format_row_value(step, &json!(55)), "55%");
        let slid = GLOBAL_ROWS
            .iter()
            .find(|r| r.key == "fontScale")
            .expect("fontScale row");
        assert_eq!(format_row_value(slid, &json!(1.25)), "125%");
        let frost = GLOBAL_ROWS
            .iter()
            .find(|r| r.key == "deckFrost")
            .expect("deckFrost row");
        assert_eq!(format_row_value(frost, &json!(0.5)), "50%");
        let size = GLOBAL_ROWS
            .iter()
            .find(|r| r.key == "fontSize")
            .expect("fontSize row");
        assert_eq!(format_row_value(size, &json!(12)), "12 pt");
    }

    #[test]
    fn schema_tables_mirror_js_keys() {
        let gkeys: Vec<&str> = GLOBAL_ROWS.iter().map(|r| r.key).collect();
        assert_eq!(
            gkeys,
            vec![
                "formatLocale",
                "general.clock_format_24_h",
                "weatherLocation",
                "timezone",
                "weatherUnit",
                "showJapaneseGloss",
                "fontFamily",
                "terminalFontFamily",
                "fontSize",
                "fontScale",
                "deckFrostEnabled",
                "deckFrost",
            ]
        );
        let dkeys: Vec<&str> = DESKTOP_ROWS.iter().map(|r| r.key).collect();
        assert_eq!(
            dkeys,
            vec![
                "reloadCover",
                "notifications.show_images",
                "clipboard.widthPercent",
                "clipboard.heightPercent",
                "clipboard.bottomPercent",
                "clipboard.panelRadius",
                "clipboard.paneRadius",
                "clipboard.cardRadius",
            ]
        );
        // The formats enum from GlobalPage.js leads with "".
        assert_eq!(GLOBAL_ROWS[0].opts[0], "");
        assert_eq!(GLOBAL_ROWS[0].opts.len(), 37);
    }
    #[test]
    fn global_tabs_cover_every_row_group() {
        assert_eq!(tab_of_group("DESKTOP"), "Appearance");
        assert_eq!(tab_of_group("REGION"), "Region & fonts");
        assert_eq!(tab_of_group("FONT"), "Region & fonts");
        for row in GLOBAL_ROWS {
            assert!(
                GLOBAL_TABS.contains(&row.tab),
                "row {} tab {} not in GLOBAL_TABS",
                row.key,
                row.tab
            );
        }
        assert_eq!(
            GLOBAL_TABS,
            &["Region & fonts", "Appearance", "Sounds", "Users"]
        );
    }
}
