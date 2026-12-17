//! Launcher page for the GPUI Hub (crate `redku-hub-ui`).
//!
//! Rows mirror `ryoku/hub/quickshell/pages/LauncherPage.qml` and its
//! schema `ryoku/hub/quickshell/schema/LauncherPage.js` (in `schema/`,
//! beside `pages/`, not `pages/schema/`), grouped as the QML cards:
//! LAUNCHER (variant), PALETTE, OVERLAY, GRID, RESULT MOTION, HERO,
//! HERO IMAGE, HIDDEN APPS, FAVORITES.
//!
//! Persistence mirrors the QML page exactly: state is
//! `~/.config/redku/launcher.json` (`$XDG_CONFIG_HOME/redku/launcher.json`,
//! falling back to `$HOME/.config/...`, as the QML `FileView` resolves
//! it), edited behind a draft/committed ledger. `new` loads the file
//! synchronously, seeding factory defaults when it is absent (the QML
//! adapter's `adopt()` on load failure); controls mutate only the
//! draft; the footer mirrors `page_performance.rs` (dirty dot, count,
//! RESET/REVERT/SAVE). SAVE writes the whole file atomically (temp +
//! rename) and makes the draft committed; REVERT reloads from disk.
//! No daemon call is involved: `launcher.json` keys are not in the
//! daemon settings tree, so `settings.patch` would write passthrough
//! keys nothing reads.
//!
//! Deviations from the QML page:
//! - The file is watched live (`adoptExternal`): clean keys track
//!   external edits, dirty keys keep the draft, like QML. Unknown
//!   keys are pruned on Save, exactly as the QML adapter drops them.
//! - No live preview pane, hero-image file picker, or colour picker:
//!   heroImage/horizonColor are TextField rows (Apply button), and
//!   heroPosX/heroPosY are plain sliders (schema `slid` rows; QML
//!   reframes by dragging the preview).
//! - hiddenApps/pinnedApps have no AppSetPicker: a comma-separated
//!   TextField plus Show-all/Clear replaces CHOOSE.
//! - Capability gating (`supports("shape")` etc.) is not applied:
//!   every schema row stays visible. With the shipped catalogue the
//!   QML page hides OVERLAY, GRID and FAVORITES entirely (no shipped
//!   variant declares those capabilities).
//! - `sectionOrder`/`hiddenSections` ride along in draft/committed and
//!   survive a Save, but have no UI row (as in QML).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::backend;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, rgba, App, Bounds, ClickEvent, Context, Entity, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, ScrollHandle, Window,
};
use redku_i18n::t;
use serde_json::{json, Map, Value};

use crate::text_field::TextField;

// Palette (parent provides the window background).
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const PANEL: u32 = 0x21252fff;
const BORDER: u32 = 0x333a4dff;
const TRACK: u32 = 0x2e3444ff;
const ON_ACCENT: u32 = 0x10131aff;
const ERR: u32 = 0xe06c75ff;

const SLIDER_WIDTH: f32 = 280.;

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested below): draft tree, defaults, slider math.
// Slider/drag helpers duplicate page_global.rs by design (brief), keeping
// the same prepaint-bounds capture and click-to-jump behaviour.
// ---------------------------------------------------------------------------

fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

/// Sets one flat `launcher.json` leaf in the draft object.
fn set_leaf(root: &mut Value, key: &str, value: Value) {
    if !root.is_object() {
        *root = json!({});
    }
    root.as_object_mut()
        .expect("object")
        .insert(key.to_string(), value);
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

fn clamp_f64(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}

fn round_to(v: f64, decimals: u32) -> f64 {
    let factor = 10f64.powi(decimals as i32);
    (v * factor).round() / factor
}

/// Stepper rows speak whole numbers with a per-row step (QML `Step`:
/// explicit `stepBy`, else 4 when the range exceeds 60, else 1).
fn stepper_value(current: f64, delta: i64, step_by: i64, lo: f64, hi: f64) -> f64 {
    clamp_f64((current.round() as i64 + delta * step_by) as f64, lo, hi)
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

fn slider_up(dragging: &mut Option<DragState>) -> Option<DragState> {
    dragging.take()
}

fn bounds_of(
    map: &Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    key: &str,
) -> Option<Bounds<Pixels>> {
    map.borrow().get(key).cloned()
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// Comma-separated id list (the TextField replacement for AppSetPicker):
/// trims, drops empties and duplicates, preserves order.
fn parse_id_list(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in text.split(',') {
        let id = part.trim();
        if !id.is_empty() && seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    out
}

fn id_list_of(root: &Value, path: &str) -> Vec<String> {
    get_path(root, path)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// QML factory defaults (`LauncherPage.qml` `factory`), shown whenever
/// `launcher.json` carries no value for the key yet.
fn default_for(key: &str) -> Value {
    match key {
        "variant" => json!("hero"),
        "radius" => json!(16),
        "bgBlur" => json!(2),
        "weatherUnit" => json!("auto"),
        "heroImage" => json!(""),
        "heroStrength" => json!(0.6),
        "heroPosX" => json!(0.5),
        "heroPosY" => json!(0.5),
        "showWeather" => json!(true),
        "showGreeting" => json!(true),
        "resultSettleMs" => json!(360),
        "horizonMode" => json!("auto"),
        "horizonColor" => json!("#ffc777"),
        "overlayOpacity" => json!(0.94),
        "hiddenApps" => json!([]),
        "columns" => json!(8),
        "matWidth" => json!(144),
        "sectionOrder" => json!([]),
        "hiddenSections" => json!([]),
        "pinnedApps" => json!([]),
        _ => Value::Null,
    }
}

// ---------------------------------------------------------------------------
// launcher.json draft/committed ledger (QML `keys`/`factory`/`adopt`/`save`)
// ---------------------------------------------------------------------------

/// The QML adapter's declared keys, in `LauncherPage.qml` order.
const KEYS: &[&str] = &[
    "variant",
    "radius",
    "bgBlur",
    "weatherUnit",
    "heroImage",
    "heroStrength",
    "heroPosX",
    "heroPosY",
    "showWeather",
    "showGreeting",
    "resultSettleMs",
    "horizonMode",
    "horizonColor",
    "overlayOpacity",
    "hiddenApps",
    "columns",
    "matWidth",
    "sectionOrder",
    "hiddenSections",
    "pinnedApps",
];

fn factory_value() -> Value {
    let mut map = Map::new();
    for key in KEYS {
        map.insert(key.to_string(), default_for(key));
    }
    Value::Object(map)
}

/// One stored list element as QML's `norm` maps it (`String(v)`).
fn list_string(item: &Value) -> Option<String> {
    match item {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The adapter read: each declared key takes its stored value when it has
/// the declared type, else the factory default.
fn normalize_launcher(value: Option<&Value>) -> Value {
    let mut map = Map::new();
    for key in KEYS {
        let factory = default_for(key);
        let stored = value.and_then(|v| v.get(*key));
        let normalized = match *key {
            // string adapter properties
            "variant" | "weatherUnit" | "heroImage" | "horizonMode" | "horizonColor" => stored
                .and_then(|v| v.as_str())
                .map(|s| json!(s))
                .unwrap_or_else(|| factory.clone()),
            // bool adapter properties
            "showWeather" | "showGreeting" => stored
                .and_then(|v| v.as_bool())
                .map(|b| json!(b))
                .unwrap_or_else(|| factory.clone()),
            // int adapter properties
            "bgBlur" | "resultSettleMs" | "columns" | "matWidth" => stored
                .and_then(|v| v.as_f64())
                .map(|n| json!(n.round() as i64))
                .unwrap_or_else(|| factory.clone()),
            // real adapter properties
            "radius" | "heroStrength" | "heroPosX" | "heroPosY" | "overlayOpacity" => stored
                .and_then(|v| v.as_f64())
                .map(|n| json!(n))
                .unwrap_or_else(|| factory.clone()),
            // var (list) adapter properties
            _ => stored
                .and_then(|v| v.as_array())
                .map(|items| {
                    Value::Array(
                        items
                            .iter()
                            .filter_map(list_string)
                            .map(Value::String)
                            .collect(),
                    )
                })
                .unwrap_or_else(|| factory.clone()),
        };
        map.insert(key.to_string(), normalized);
    }
    Value::Object(map)
}

/// Keys the adapter does not declare ride through a Save untouched (see
/// the module-level deviation note).
fn extra_keys(value: &Value) -> Value {
    let mut map = Map::new();
    if let Some(obj) = value.as_object() {
        for (key, item) in obj {
            if !KEYS.contains(&key.as_str()) {
                map.insert(key.clone(), item.clone());
            }
        }
    }
    Value::Object(map)
}

/// The QML adapter's write shape: declared keys only. Unknown
/// keys the file carried are pruned on Save, as `writeAdapter`
/// drops them.
fn adapter_body(draft: &Value) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(obj) = draft.as_object() {
        for key in KEYS {
            if let Some(item) = obj.get(*key) {
                map.insert(key.to_string(), item.clone());
            }
        }
    }
    Value::Object(map)
}

/// QML `adoptExternal`: per key, a clean draft (== committed)
/// tracks the external value in both ledgers; a dirty key keeps
/// its draft while committed tracks the file.
fn adopt_external_values(draft: &Value, committed: &Value, external: &Value) -> (Value, Value) {
    let mut new_draft = draft.clone();
    let mut new_committed = committed.clone();
    for key in KEYS {
        let ext = external.get(*key).cloned().unwrap_or(Value::Null);
        let clean = same_value(
            draft.get(*key).unwrap_or(&Value::Null),
            committed.get(*key).unwrap_or(&Value::Null),
        );
        if clean {
            if let Some(obj) = new_draft.as_object_mut() {
                obj.insert(key.to_string(), ext.clone());
            }
        }
        if let Some(obj) = new_committed.as_object_mut() {
            obj.insert(key.to_string(), ext);
        }
    }
    (new_draft, new_committed)
}

/// Numeric-tolerant equality for the dirty ledger: the file may carry
/// `16` where a control wrote `16.0` (and vice versa).
fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| same_value(x, y))
        }
        _ => a == b,
    }
}

fn dirty_count(draft: &Value, committed: &Value) -> usize {
    KEYS.iter()
        .filter(|key| {
            !same_value(
                draft.get(**key).unwrap_or(&Value::Null),
                committed.get(**key).unwrap_or(&Value::Null),
            )
        })
        .count()
}

/// RESET is a no-op when the draft already equals stock.
fn off_defaults(draft: &Value) -> bool {
    let factory = factory_value();
    KEYS.iter().any(|key| {
        !same_value(
            draft.get(*key).unwrap_or(&Value::Null),
            factory.get(*key).unwrap_or(&Value::Null),
        )
    })
}

// --- launcher.json IO (the QML FileView path; page_performance pattern) ----

fn launcher_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config")
        });
    base.join("redku").join("launcher.json")
}

fn write_launcher(path: &Path, body: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(body).map_err(|err| err.to_string())?
    );
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, path).map_err(|err| err.to_string())
}

/// Loads `(normalized, extra, error)`. A missing or empty file seeds
/// factory defaults in memory (the QML adapter's `adopt()` on load
/// failure); the file itself is only written by SAVE.
fn load_launcher(path: &Path) -> (Value, Value, Option<String>) {
    match std::fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) if value.is_object() => {
                let extra = extra_keys(&value);
                (normalize_launcher(Some(&value)), extra, None)
            }
            _ => (
                factory_value(),
                json!({}),
                Some("launcher.json is not a JSON object; showing factory defaults.".to_string()),
            ),
        },
        Ok(_) => (factory_value(), json!({}), None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            (factory_value(), json!({}), None)
        }
        Err(err) => (factory_value(), json!({}), Some(err.to_string())),
    }
}

// ---------------------------------------------------------------------------
// Variant catalogue (launcher/catalog.json, with the shipped list as
// fallback). Only id/name/description are used; QML capability gating is
// deliberately not applied (see module docs).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct LauncherVariant {
    id: String,
    name: String,
    description: String,
}

fn fallback_variants() -> Vec<LauncherVariant> {
    vec![
        LauncherVariant {
            id: "main".to_string(),
            name: "Main".to_string(),
            description: "Compact command palette with a centered RestDashboard image card."
                .to_string(),
        },
        LauncherVariant {
            id: "hero".to_string(),
            name: "Hero".to_string(),
            description: "Full HeroShutter image header with modes, actions, and provider results."
                .to_string(),
        },
        LauncherVariant {
            id: "okshell".to_string(),
            name: "OkShell".to_string(),
            description: "Fast applications-only list in Redku's live palette.".to_string(),
        },
    ]
}

fn catalog_path() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("REDKU_SHELL_DIR") {
        if !dir.is_empty() {
            return std::path::Path::new(&dir)
                .join("quickshell/shell/modules/launcher/catalog.json");
        }
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config")
        });
    config.join("quickshell/shell/modules/launcher/catalog.json")
}

fn parse_variants(value: &Value) -> Vec<LauncherVariant> {
    let mut out = Vec::new();
    if let Some(items) = value.get("variants").and_then(|v| v.as_array()) {
        for item in items {
            let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(id);
            out.push(LauncherVariant {
                id: id.to_string(),
                name: name.to_string(),
                description: item
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    out
}

fn load_variants() -> (Vec<LauncherVariant>, Option<String>) {
    let path = catalog_path();
    match std::fs::read(&path) {
        Ok(body) => match serde_json::from_slice::<Value>(&body) {
            Ok(doc) => {
                let variants = parse_variants(&doc);
                if variants.is_empty() {
                    (
                        fallback_variants(),
                        Some(format!(
                            "launcher catalogue at {} has no variants; using the shipped list.",
                            path.display()
                        )),
                    )
                } else {
                    (variants, None)
                }
            }
            Err(err) => (
                fallback_variants(),
                Some(format!(
                    "launcher catalogue unreadable ({err}); using the shipped list."
                )),
            ),
        },
        Err(_) => (
            fallback_variants(),
            Some(format!(
                "no launcher catalogue at {}; using the shipped list.",
                path.display()
            )),
        ),
    }
}

// ---------------------------------------------------------------------------
// Row table (LauncherPage.qml cards, labels/descs from QML + schema JS).
// Segmented opts are (stored value, display label), matching QML's
// unitLabel/horizonModeLabel mapping functions.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctl {
    Variant,
    Toggle,
    Stepper,
    Segmented,
    Slider,
    TextImage,
    TextColor,
    ListHidden,
    ListPinned,
}

#[derive(Debug, Clone, Copy)]
struct RowDef {
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    ctl: Ctl,
    opts: &'static [(&'static str, &'static str)],
    lo: f64,
    hi: f64,
    unit: &'static str,
    pct: bool,
    step_by: i64,
}

const fn row(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    ctl: Ctl,
) -> RowDef {
    RowDef {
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
        step_by: 1,
    }
}

static LAUNCHER_ROWS: &[RowDef] = &[
    row(
        "LAUNCHER",
        "variant",
        "Style",
        "Picks the launcher Super+Space opens.",
        Ctl::Variant,
    ),
    RowDef {
        lo: 0.0,
        hi: 28.0,
        unit: "px",
        ..row(
            "PALETTE",
            "radius",
            "Corner radius",
            "Rounds the palette corners; inner cards 4 px tighter.",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 30.0,
        unit: "px",
        ..row(
            "PALETTE",
            "bgBlur",
            "Backdrop frost",
            "Frosts the frozen desktop behind the result drawer.",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 0.3,
        hi: 1.0,
        unit: "%",
        pct: true,
        ..row(
            "OVERLAY",
            "overlayOpacity",
            "Overlay opacity",
            "How opaque the backdrop behind the launcher is.",
            Ctl::Slider,
        )
    },
    RowDef {
        lo: 3.0,
        hi: 16.0,
        ..row(
            "GRID",
            "columns",
            "Columns",
            "Apps per row. Fewer fit on a narrow screen.",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 90.0,
        hi: 240.0,
        unit: "px",
        step_by: 6,
        ..row(
            "GRID",
            "matWidth",
            "Tile width",
            "Width of each app tile; the grid is columns times this.",
            Ctl::Stepper,
        )
    },
    RowDef {
        lo: 120.0,
        hi: 700.0,
        unit: "ms",
        // QML Step default: range > 60 steps by 4.
        step_by: 4,
        ..row(
            "RESULT MOTION",
            "resultSettleMs",
            "Type settle",
            "Pause before the results fade in.",
            Ctl::Stepper,
        )
    },
    row(
        "HERO",
        "showGreeting",
        "Show greeting",
        "Time-of-day greeting above the hero clock.",
        Ctl::Toggle,
    ),
    row(
        "HERO",
        "showWeather",
        "Show weather",
        "Weather and temperature on the hero; off shows the date.",
        Ctl::Toggle,
    ),
    RowDef {
        opts: &[("auto", "Auto"), ("C", "°C"), ("F", "°F")],
        ..row(
            "HERO",
            "weatherUnit",
            "Weather units",
            "Temperature scale on the hero; Auto follows your locale.",
            Ctl::Segmented,
        )
    },
    RowDef {
        opts: &[("auto", "Palette"), ("fixed", "Fixed"), ("off", "Off")],
        ..row(
            "HERO",
            "horizonMode",
            "Solar line",
            "Warm line under the clock: Palette, Fixed or Off.",
            Ctl::Segmented,
        )
    },
    row(
        "HERO",
        "horizonColor",
        "Line colour",
        "Colour of the solar line when it is set to Fixed.",
        Ctl::TextColor,
    ),
    row(
        "HERO IMAGE",
        "heroImage",
        "Image",
        "Wide banner behind the palette; drag to reframe it.",
        Ctl::TextImage,
    ),
    RowDef {
        lo: 0.0,
        hi: 1.0,
        unit: "%",
        pct: true,
        ..row(
            "HERO IMAGE",
            "heroStrength",
            "Strength",
            "How visible the hero image is.",
            Ctl::Slider,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 1.0,
        ..row(
            "HERO IMAGE",
            "heroPosX",
            "Hero focal point X",
            "Horizontal crop point; 0 left, 1 right.",
            Ctl::Slider,
        )
    },
    RowDef {
        lo: 0.0,
        hi: 1.0,
        ..row(
            "HERO IMAGE",
            "heroPosY",
            "Hero focal point Y",
            "Vertical crop point; 0 top, 1 bottom.",
            Ctl::Slider,
        )
    },
    row(
        "HIDDEN APPS",
        "hiddenApps",
        "Apps hidden from the launcher",
        "They stay installed; only the launcher stops listing them.",
        Ctl::ListHidden,
    ),
    row(
        "FAVORITES",
        "pinnedApps",
        "Pinned apps",
        "Listed first in every section and in search, marked with a star.",
        Ctl::ListPinned,
    ),
];

fn format_row_value(rowdef: &RowDef, value: &Value) -> String {
    let v = value.as_f64().unwrap_or(0.0);
    match rowdef.ctl {
        Ctl::Stepper => format!("{}{}", v.round() as i64, rowdef.unit),
        Ctl::Slider if rowdef.pct => format!("{}%", (v * 100.0).round() as i64),
        Ctl::Slider => format!("{:.2}", v),
        _ => match value {
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        },
    }
}

// ---------------------------------------------------------------------------
// Shared hand-rolled controls (divs only), copied in style from page_global.rs.
// ---------------------------------------------------------------------------

fn load_app_entries() -> Vec<Value> {
    backend::run_json(&["apps", "entries"])
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// An id no entry uses, from the name; the desktop file is named after it.
fn entry_new_id(name: &str, entries: &[Value]) -> String {
    let mut slug = String::new();
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let base = format!(
        "redku-entry-{}",
        if slug.is_empty() {
            "app".to_string()
        } else {
            slug.chars()
                .take(60)
                .collect::<String>()
                .trim_end_matches('-')
                .to_string()
        }
    );
    let mut id = base.clone();
    let mut n = 2;
    while entries
        .iter()
        .any(|e| e.get("id").and_then(|v| v.as_str()) == Some(id.as_str()))
    {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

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
    armed: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let button = div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(BORDER))
        .bg(rgba(if primary { ACCENT } else { 0x00000000 }))
        .text_color(rgba(if primary { ON_ACCENT } else { TEXT }))
        .on_click(on_click)
        .child(label.to_string());
    if armed {
        button.into_any()
    } else {
        div().opacity(0.45).child(button).into_any()
    }
}

fn toggle_control(
    id: String,
    on: bool,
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
    track
        .child(div().size(px(20.)).rounded_full().bg(rgba(0xffffffff)))
        .into_any()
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
        .child(small_button(
            format!("{prefix}-dec"),
            "<",
            false,
            true,
            on_dec,
        ))
        .child(
            div()
                .w(px(84.))
                .text_center()
                .text_color(rgba(TEXT))
                .child(label),
        )
        .child(small_button(
            format!("{prefix}-inc"),
            ">",
            false,
            true,
            on_inc,
        ))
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
// LauncherPage
// ---------------------------------------------------------------------------

pub struct LauncherPage {
    path: PathBuf,
    draft: Value,
    committed: Value,
    load_error: Option<String>,
    feedback: String,
    scroll: ScrollHandle,
    variants: Vec<LauncherVariant>,
    catalog_note: Option<String>,
    dragging: Option<DragState>,
    slider_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    hero_image_field: Entity<TextField>,
    horizon_color_field: Entity<TextField>,
    hidden_field: Entity<TextField>,
    pinned_field: Entity<TextField>,
    entries: Vec<Value>,
    entry_name_field: Entity<TextField>,
    entry_command_field: Entity<TextField>,
    entry_icon_field: Entity<TextField>,
    entry_terminal: bool,
    entry_editing: Option<String>,
}

impl LauncherPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let path = launcher_path();
        let (committed, _extra, load_error) = load_launcher(&path);
        let draft = committed.clone();
        let (variants, catalog_note) = load_variants();

        let make_field = |cx: &mut Context<Self>, placeholder: &'static str, text: String| {
            cx.new(move |cx| {
                let mut field = TextField::new(cx, placeholder);
                field.text = text;
                field
            })
        };
        let hero_image_field = make_field(
            cx,
            "Image path or file:// URL (empty = shipped art)",
            get_string(&draft, "heroImage", ""),
        );
        let horizon_color_field =
            make_field(cx, t("#ffc777"), get_string(&draft, "horizonColor", ""));
        let hidden_field = make_field(
            cx,
            "Comma-separated app ids",
            id_list_of(&draft, "hiddenApps").join(", "),
        );
        let pinned_field = make_field(
            cx,
            "Comma-separated app ids",
            id_list_of(&draft, "pinnedApps").join(", "),
        );
        let entries = load_app_entries();
        let entry_name_field = make_field(cx, "Name", String::new());
        let entry_command_field = make_field(cx, "Command", String::new());
        let entry_icon_field = make_field(cx, "Icon (optional)", String::new());

        let page = LauncherPage {
            path: path.clone(),
            draft,
            committed,
            load_error,
            feedback: String::new(),
            scroll: ScrollHandle::new(),
            variants,
            catalog_note,
            dragging: None,
            slider_bounds: Rc::new(RefCell::new(HashMap::new())),
            hero_image_field,
            horizon_color_field,
            hidden_field,
            pinned_field,
            entries,
            entry_name_field,
            entry_command_field,
            entry_icon_field,
            entry_terminal: false,
            entry_editing: None,
        };
        // Live file watch (`adoptExternal`): external edits track
        // into clean keys, dirty drafts are kept.
        crate::live::watch_file(
            cx,
            path,
            std::time::Duration::from_millis(800),
            "launcher",
            |this, cx, bytes| this.adopt_external(cx, &bytes),
        );
        page
    }

    fn default_bool(&self, key: &str) -> bool {
        default_for(key).as_bool().unwrap_or(false)
    }

    fn default_f64(&self, key: &str) -> f64 {
        default_for(key).as_f64().unwrap_or(0.0)
    }

    fn default_string(&self, key: &str) -> String {
        match default_for(key) {
            Value::String(s) => s,
            other => other.to_string(),
        }
    }

    fn entry_field_text(field: &Entity<TextField>, cx: &Context<Self>) -> String {
        field.read(cx).text.trim().to_string()
    }

    fn save_app_entries(&mut self, cx: &mut Context<Self>, entries: Vec<Value>) {
        let body = serde_json::to_string(&entries).unwrap_or_else(|_| "[]".to_string());
        match backend::run(&["apps", "entries", "set", &body]) {
            Ok(_) => {
                self.entries = load_app_entries();
                self.entry_editing = None;
                self.entry_terminal = false;
                for field in [
                    &self.entry_name_field,
                    &self.entry_command_field,
                    &self.entry_icon_field,
                ] {
                    field.update(cx, |tf, _cx| tf.text = String::new());
                }
                self.feedback = t("Launcher entry saved.").to_string();
            }
            Err(err) => {
                self.feedback = format!("{} {}", t("The launcher entry could not be saved."), err);
            }
        }
        cx.notify();
    }

    fn submit_app_entry(&mut self, cx: &mut Context<Self>) {
        let name = Self::entry_field_text(&self.entry_name_field, cx);
        let command = Self::entry_field_text(&self.entry_command_field, cx);
        let icon = Self::entry_field_text(&self.entry_icon_field, cx);
        if name.is_empty() || command.is_empty() {
            self.feedback = t("A launcher entry needs a name and a command.").to_string();
            cx.notify();
            return;
        }
        let id = match &self.entry_editing {
            Some(id) => id.clone(),
            None => entry_new_id(&name, &self.entries),
        };
        let entry = json!({
            "id": id,
            "name": name,
            "command": command,
            "icon": icon,
            "terminal": self.entry_terminal,
        });
        let mut next: Vec<Value> = self
            .entries
            .iter()
            .filter(|e| e.get("id").and_then(|v| v.as_str()) != Some(id.as_str()))
            .cloned()
            .collect();
        next.push(entry);
        self.save_app_entries(cx, next);
    }

    fn edit_app_entry(&mut self, cx: &mut Context<Self>, id: &str) {
        let Some(entry) = self
            .entries
            .iter()
            .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(id))
            .cloned()
        else {
            return;
        };
        let mut set = |field: &Entity<TextField>, text: String| {
            field.update(cx, move |tf, _cx| tf.text = text);
        };
        set(
            &self.entry_name_field,
            entry
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        set(
            &self.entry_command_field,
            entry
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        set(
            &self.entry_icon_field,
            entry
                .get("icon")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        );
        self.entry_terminal = entry.get("terminal").and_then(|v| v.as_bool()) == Some(true);
        self.entry_editing = Some(id.to_string());
        cx.notify();
    }

    fn delete_app_entry(&mut self, cx: &mut Context<Self>, id: &str) {
        let next: Vec<Value> = self
            .entries
            .iter()
            .filter(|e| e.get("id").and_then(|v| v.as_str()) != Some(id))
            .cloned()
            .collect();
        self.save_app_entries(cx, next);
    }

    fn render_entries_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut col = div().flex().flex_col().gap_2();
        col = col.child(section_header(t("Your entries")));
        if self.entries.is_empty() {
            col = col.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(t("No entries of your own yet.")),
            );
        }
        for entry in &self.entries {
            let id = entry
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = entry
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let command = entry
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let edit_id = id.clone();
            let delete_id = id.clone();
            col = col.child(row_shell(
                &name,
                &command,
                None,
                div()
                    .flex()
                    .gap_2()
                    .child(small_button(
                        format!("entry-edit-{id}"),
                        "Edit",
                        false,
                        true,
                        cx.listener(move |this, _event, _window, cx| {
                            this.edit_app_entry(cx, &edit_id);
                        }),
                    ))
                    .child(small_button(
                        format!("entry-delete-{id}"),
                        "Delete",
                        false,
                        true,
                        cx.listener(move |this, _event, _window, cx| {
                            this.delete_app_entry(cx, &delete_id);
                        }),
                    ))
                    .into_any(),
            ));
        }
        let editing = self.entry_editing.is_some();
        col = col
            .child(div().w(px(320.)).child(self.entry_name_field.clone()))
            .child(div().w(px(420.)).child(self.entry_command_field.clone()))
            .child(div().w(px(260.)).child(self.entry_icon_field.clone()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(small_button(
                        "entry-terminal".to_string(),
                        if self.entry_terminal {
                            "Terminal: On"
                        } else {
                            "Terminal: Off"
                        },
                        self.entry_terminal,
                        true,
                        cx.listener(|this, _event, _window, cx| {
                            this.entry_terminal = !this.entry_terminal;
                            cx.notify();
                        }),
                    ))
                    .child(small_button(
                        "entry-submit".to_string(),
                        if editing { "Save entry" } else { "Add entry" },
                        true,
                        true,
                        cx.listener(|this, _event, _window, cx| {
                            this.submit_app_entry(cx);
                        }),
                    )),
            );
        if editing {
            col = col.child(small_button(
                "entry-cancel".to_string(),
                "Cancel edit",
                false,
                true,
                cx.listener(|this, _event, _window, cx| {
                    this.entry_editing = None;
                    this.entry_terminal = false;
                    for field in [
                        this.entry_name_field.clone(),
                        this.entry_command_field.clone(),
                        this.entry_icon_field.clone(),
                    ] {
                        field.update(cx, |tf, _cx| tf.text = String::new());
                    }
                    cx.notify();
                }),
            ));
        }
        col.into_any()
    }

    /// QML `edit(k, v)`: mutate the draft only; nothing lands on disk
    /// until SAVE.
    fn edit(&mut self, cx: &mut Context<Self>, key: &str, value: Value) {
        set_leaf(&mut self.draft, key, value);
        self.feedback.clear();
        cx.notify();
    }

    /// Pushes the draft's text-row values into their fields (Revert/Reset
    /// have no QML binding equivalent in GPUI; fields are unbound here).
    fn sync_text_fields(&self, cx: &mut Context<Self>) {
        let mut set = |field: &Entity<TextField>, text: String| {
            field.update(cx, |tf, _cx| tf.text = text);
        };
        set(
            &self.hero_image_field,
            get_string(&self.draft, "heroImage", ""),
        );
        set(
            &self.horizon_color_field,
            get_string(&self.draft, "horizonColor", ""),
        );
        set(
            &self.hidden_field,
            id_list_of(&self.draft, "hiddenApps").join(", "),
        );
        set(
            &self.pinned_field,
            id_list_of(&self.draft, "pinnedApps").join(", "),
        );
    }

    /// REVERT reloads from disk (`launcher.json` as it now stands), so an
    /// external edit made while the page was open is adopted too.
    fn revert(&mut self, cx: &mut Context<Self>) {
        let (committed, _extra, load_error) = load_launcher(&self.path);
        self.draft = committed.clone();
        self.committed = committed;
        self.load_error = load_error;
        self.feedback.clear();
        self.sync_text_fields(cx);
        cx.notify();
    }

    /// Live file watch (`adoptExternal`): adopt external edits per
    /// key, keeping dirty drafts. Text fields for clean keys are
    /// re-synced; dirty fields keep the user's typed text.
    fn adopt_external(&mut self, cx: &mut Context<Self>, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        if !value.is_object() {
            return;
        }
        let external = normalize_launcher(Some(&value));
        let was_clean: std::collections::HashMap<&str, bool> = KEYS
            .iter()
            .map(|key| {
                (
                    *key,
                    same_value(
                        self.draft.get(*key).unwrap_or(&Value::Null),
                        self.committed.get(*key).unwrap_or(&Value::Null),
                    ),
                )
            })
            .collect();
        let (draft, committed) = adopt_external_values(&self.draft, &self.committed, &external);
        self.draft = draft;
        self.committed = committed;
        // Re-sync only the fields whose key was clean.
        let sync = |this: &Self, cx: &mut Context<Self>, key: &str, field: &Entity<TextField>| {
            if was_clean.get(key).copied().unwrap_or(false) {
                let text = match key {
                    "hiddenApps" | "pinnedApps" => id_list_of(&this.draft, key).join(", "),
                    _ => get_string(&this.draft, key, ""),
                };
                field.update(cx, |tf, _cx| tf.text = text);
            }
        };
        sync(self, cx, "heroImage", &self.hero_image_field.clone());
        sync(self, cx, "horizonColor", &self.horizon_color_field.clone());
        sync(self, cx, "hiddenApps", &self.hidden_field.clone());
        sync(self, cx, "pinnedApps", &self.pinned_field.clone());
        cx.notify();
    }

    /// RESET TO DEFAULTS: draft back to the QML factory (unsaved).
    fn reset(&mut self, cx: &mut Context<Self>) {
        self.draft = factory_value();
        self.feedback.clear();
        self.sync_text_fields(cx);
        cx.notify();
    }

    /// SAVE writes the adapter shape (declared keys only, unknown
    /// keys pruned like QML's `writeAdapter`) atomically and makes
    /// the draft committed.
    fn save(&mut self, cx: &mut Context<Self>) {
        if dirty_count(&self.draft, &self.committed) == 0 {
            return;
        }
        let body = adapter_body(&self.draft);
        match write_launcher(&self.path, &body) {
            Ok(()) => {
                self.committed = self.draft.clone();
                self.load_error = None;
                self.feedback.clear();
            }
            Err(err) => {
                self.feedback = format!("Save failed: {err}");
            }
        }
        cx.notify();
    }

    fn apply_hero_image(&mut self, cx: &mut Context<Self>) {
        let text = self.hero_image_field.read(cx).text.trim().to_string();
        self.edit(cx, "heroImage", json!(text));
    }

    fn apply_horizon_color(&mut self, cx: &mut Context<Self>) {
        let text = self.horizon_color_field.read(cx).text.trim().to_string();
        if text.is_empty() {
            self.feedback = "Line colour must not be empty.".to_string();
            cx.notify();
            return;
        }
        self.edit(cx, "horizonColor", json!(text));
    }

    fn apply_id_list(&mut self, cx: &mut Context<Self>, key: &'static str) {
        let field = if key == "hiddenApps" {
            &self.hidden_field
        } else {
            &self.pinned_field
        };
        let ids = parse_id_list(&field.read(cx).text);
        self.edit(cx, key, json!(ids));
    }

    fn on_slider_down(&mut self, cx: &mut Context<Self>, key: String, x: f32, lo: f64, hi: f64) {
        let current = get_f64(&self.draft, &key, self.default_f64(&key));
        let bounds = bounds_of(&self.slider_bounds, &key);
        let v = slider_down(&mut self.dragging, bounds, &key, x, current, lo, hi);
        set_leaf(&mut self.draft, &key, json!(round_to(v, 2)));
        cx.notify();
    }

    fn on_slider_move(&mut self, cx: &mut Context<Self>, x: f32) {
        let Some(drag) = self.dragging.clone() else {
            return;
        };
        let bounds = bounds_of(&self.slider_bounds, &drag.key);
        let v = slider_move(&drag, bounds, x);
        set_leaf(&mut self.draft, &drag.key, json!(round_to(v, 2)));
        cx.notify();
    }

    fn on_slider_up(&mut self, cx: &mut Context<Self>) {
        // The drag preview already wrote the draft (QML edits on move);
        // release only ends the drag. SAVE is what persists it.
        if slider_up(&mut self.dragging).is_some() {
            cx.notify();
        }
    }

    fn render_row(&self, cx: &mut Context<Self>, rowdef: &'static RowDef) -> gpui::AnyElement {
        let key = rowdef.key;
        match rowdef.ctl {
            Ctl::Variant => {
                let current = get_string(&self.draft, key, &self.default_string(key));
                let mut tiles = div().flex().flex_row().flex_wrap().gap_2().w(px(360.));
                for (i, variant) in self.variants.iter().enumerate() {
                    let active = variant.id == current;
                    let picked = variant.id.clone();
                    tiles = tiles.child(
                        div()
                            .id(format!("launcher-variant-{i}"))
                            .w(px(170.))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { 0x00000000 }))
                            .border_1()
                            .border_color(rgba(if active { ACCENT } else { BORDER }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.edit(cx, "variant", json!(picked.clone()));
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgba(if active { ON_ACCENT } else { TEXT }))
                                            .child(variant.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(rgba(if active { ON_ACCENT } else { DIM }))
                                            .child(variant.description.clone()),
                                    ),
                            ),
                    );
                }
                row_shell(rowdef.label, rowdef.desc, None, tiles.into_any())
            }
            Ctl::Toggle => {
                let on = get_bool(&self.draft, key, self.default_bool(key));
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    toggle_control(
                        format!("launcher-toggle-{key}"),
                        on,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_bool(&this.draft, key, this.default_bool(key));
                            this.edit(cx, key, json!(!cur));
                        }),
                    ),
                )
            }
            Ctl::Stepper => {
                let cur = get_f64(&self.draft, key, self.default_f64(key));
                let label = format_row_value(rowdef, &json!(cur));
                let (lo, hi, step_by) = (rowdef.lo, rowdef.hi, rowdef.step_by);
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    None,
                    stepper_control(
                        &format!("launcher-step-{key}"),
                        label,
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.draft, key, this.default_f64(key));
                            let next = stepper_value(cur, -1, step_by, lo, hi) as i64;
                            this.edit(cx, key, json!(next));
                        }),
                        cx.listener(move |this, _ev, _w, cx| {
                            let cur = get_f64(&this.draft, key, this.default_f64(key));
                            let next = stepper_value(cur, 1, step_by, lo, hi) as i64;
                            this.edit(cx, key, json!(next));
                        }),
                    ),
                )
            }
            Ctl::Slider => {
                let cur = get_f64(&self.draft, key, self.default_f64(key));
                let frac = slider_fraction(cur, rowdef.lo, rowdef.hi);
                let label = format_row_value(rowdef, &json!(cur));
                let (lo, hi) = (rowdef.lo, rowdef.hi);
                let down_key = key.to_string();
                let control = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .child(slider_control(
                        format!("launcher-slider-{key}"),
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
                let current = get_string(&self.draft, key, &self.default_string(key));
                let mut seg = div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .p_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgba(BORDER));
                let mut children: Vec<gpui::AnyElement> = Vec::new();
                for (i, (value, label)) in rowdef.opts.iter().enumerate() {
                    let active = *value == current;
                    let opt_value = value.to_string();
                    children.push(
                        div()
                            .id(format!("launcher-seg-{key}-{i}"))
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { PANEL }))
                            .text_color(rgba(if active { ON_ACCENT } else { DIM }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.edit(cx, key, json!(opt_value.clone()));
                            }))
                            .child(label.to_string())
                            .into_any(),
                    );
                }
                seg = seg.children(children);
                row_shell(rowdef.label, rowdef.desc, None, seg.into_any())
            }
            Ctl::TextImage => {
                let image = get_string(&self.draft, key, &self.default_string(key));
                let hint = if image.is_empty() {
                    "Shipped art".to_string()
                } else {
                    file_name(&image)
                };
                let mut buttons =
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(small_button(
                            "launcher-heroimage-apply".to_string(),
                            "Apply",
                            false,
                            true,
                            cx.listener(|this, _ev, _w, cx| this.apply_hero_image(cx)),
                        ));
                if !image.is_empty() {
                    buttons = buttons.child(small_button(
                        "launcher-heroimage-clear".to_string(),
                        "Use shipped art",
                        false,
                        true,
                        cx.listener(|this, _ev, _w, cx| {
                            let field = this.hero_image_field.clone();
                            field.update(cx, |tf, _cx| tf.text.clear());
                            this.edit(cx, "heroImage", json!(""));
                        }),
                    ));
                }
                let control = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_end()
                    .child(div().w(px(280.)).child(self.hero_image_field.clone()))
                    .child(buttons)
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, Some(hint), control)
            }
            Ctl::TextColor => {
                let hint = get_string(&self.draft, key, &self.default_string(key));
                let control = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(200.)).child(self.horizon_color_field.clone()))
                    .child(small_button(
                        "launcher-horizoncolor-apply".to_string(),
                        "Apply",
                        false,
                        true,
                        cx.listener(|this, _ev, _w, cx| this.apply_horizon_color(cx)),
                    ))
                    .into_any();
                row_shell(rowdef.label, rowdef.desc, Some(hint), control)
            }
            Ctl::ListHidden | Ctl::ListPinned => {
                let ids = id_list_of(&self.draft, key);
                let (noun, field, clear_label) = if rowdef.ctl == Ctl::ListHidden {
                    ("hidden", &self.hidden_field, "Show all")
                } else {
                    ("pinned", &self.pinned_field, "Clear")
                };
                let mut buttons =
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(small_button(
                            format!("launcher-{key}-apply"),
                            "Apply",
                            false,
                            true,
                            cx.listener(move |this, _ev, _w, cx| {
                                this.apply_id_list(cx, key);
                            }),
                        ));
                if !ids.is_empty() {
                    buttons = buttons.child(small_button(
                        format!("launcher-{key}-clear"),
                        clear_label,
                        false,
                        true,
                        cx.listener(move |this, _ev, _w, cx| {
                            let field = if key == "hiddenApps" {
                                this.hidden_field.clone()
                            } else {
                                this.pinned_field.clone()
                            };
                            field.update(cx, |tf, _cx| tf.text.clear());
                            this.edit(cx, key, json!([]));
                        }),
                    ));
                }
                let control = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .items_end()
                    .child(div().w(px(280.)).child(field.clone()))
                    .child(buttons)
                    .into_any();
                row_shell(
                    rowdef.label,
                    rowdef.desc,
                    Some(format!("{} {noun}", ids.len())),
                    control,
                )
            }
        }
    }

    /// Footer save bar, mirroring QML's `bar` (and page_performance.rs):
    /// dirty dot + count on the left, RESET/REVERT/SAVE on the right.
    fn render_action_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let dirty = dirty_count(&self.draft, &self.committed);
        let status = if dirty > 0 {
            format!(
                "{} {} · PREVIEWING · NOT SAVED",
                dirty,
                if dirty == 1 { "CHANGE" } else { "CHANGES" }
            )
        } else {
            "SAVED · LIVE ON YOUR DESKTOP".to_string()
        };
        div()
            .flex()
            .flex_row()
            .justify_between()
            .items_center()
            .gap_4()
            .px_5()
            .py_3()
            .border_t_1()
            .border_color(rgba(BORDER))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(6.)).rounded_full().bg(rgba(if dirty > 0 {
                        ACCENT
                    } else {
                        TRACK
                    })))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(if dirty > 0 { TEXT } else { DIM }))
                            .child(status),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(small_button(
                        "launcher-reset".to_string(),
                        "RESET TO DEFAULTS",
                        false,
                        off_defaults(&self.draft),
                        cx.listener(|this, _ev, _w, cx| {
                            if off_defaults(&this.draft) {
                                this.reset(cx);
                            }
                        }),
                    ))
                    .child(small_button(
                        "launcher-revert".to_string(),
                        "REVERT",
                        false,
                        dirty > 0,
                        cx.listener(|this, _ev, _w, cx| {
                            if dirty_count(&this.draft, &this.committed) > 0 {
                                this.revert(cx);
                            }
                        }),
                    ))
                    .child(small_button(
                        "launcher-save".to_string(),
                        "SAVE",
                        true,
                        dirty > 0,
                        cx.listener(|this, _ev, _w, cx| this.save(cx)),
                    )),
            )
            .into_any()
    }
}

impl Render for LauncherPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(20.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(TEXT))
                        .child(t("App Launcher")),
                )
                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(t(
                    "The command palette on Super+Space; nothing saves until you do.",
                )))
                .into_any(),
        );
        if let Some(err) = &self.load_error {
            sections.push(feedback_line(err));
        }
        if !self.feedback.is_empty() {
            sections.push(feedback_line(&self.feedback.clone()));
        }
        if let Some(note) = &self.catalog_note {
            sections.push(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(note.clone())
                    .into_any(),
            );
        }
        let horizon_mode = get_string(
            &self.draft,
            "horizonMode",
            &self.default_string("horizonMode"),
        );
        let mut prev_group = "";
        for rowdef in LAUNCHER_ROWS {
            // QML shows the colour row only for a fixed solar line.
            if rowdef.key == "horizonColor" && horizon_mode != "fixed" {
                continue;
            }
            if rowdef.group != prev_group {
                sections.push(section_header(rowdef.group));
                prev_group = rowdef.group;
            }
            sections.push(self.render_row(cx, rowdef));
        }
        sections.push(self.render_entries_section(cx));
        div()
            .id("launcher-root")
            .size_full()
            .flex()
            .flex_col()
            .text_color(rgba(TEXT))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _w, cx| {
                this.on_slider_move(cx, ev.position.x.into());
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _w, cx| this.on_slider_up(cx)),
            )
            .child(
                div()
                    .id("launcher-scroll")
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
            .child(self.render_action_bar(cx))
    }
}

// ---------------------------------------------------------------------------
// Tests: pure draft/committed logic + tempdir file round-trips (no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_new_id_slugs_and_dedupes() {
        assert_eq!(entry_new_id("My Cool App!", &[]), "redku-entry-my-cool-app");
        assert_eq!(entry_new_id("!!!", &[]), "redku-entry-app");
        assert_eq!(
            entry_new_id("  Spaced  Out  ", &[]),
            "redku-entry-spaced-out"
        );
        let taken = vec![
            json!({"id": "redku-entry-my-app"}),
            json!({"id": "redku-entry-my-app-2"}),
        ];
        assert_eq!(entry_new_id("My App", &taken), "redku-entry-my-app-3");
        assert!(entry_new_id(&"x".repeat(100), &[]).len() <= "redku-entry-".len() + 60);
    }

    #[test]
    fn adopt_external_tracks_clean_keys_only() {
        let committed = factory_value();
        let mut draft = committed.clone();
        set_leaf(&mut draft, "radius", json!(24));
        let external = normalize_launcher(Some(&json!({
            "radius": 16,
            "columns": 7,
            "bgBlur": 5,
        })));
        let (adopted_draft, adopted_committed) =
            adopt_external_values(&draft, &committed, &external);
        assert_eq!(adopted_draft["columns"], json!(7));
        assert_eq!(adopted_committed["columns"], json!(7));
        assert!(same_value(&adopted_draft["bgBlur"], &json!(5)));
        assert!(same_value(&adopted_draft["radius"], &json!(24)));
        assert!(same_value(&adopted_committed["radius"], &json!(16)));
    }

    #[test]
    fn defaults_mirror_qml_factory() {
        assert_eq!(default_for("variant"), json!("hero"));
        assert_eq!(default_for("radius"), json!(16));
        assert_eq!(default_for("bgBlur"), json!(2));
        assert_eq!(default_for("columns"), json!(8));
        assert_eq!(default_for("matWidth"), json!(144));
        assert_eq!(default_for("resultSettleMs"), json!(360));
        assert_eq!(default_for("overlayOpacity"), json!(0.94));
        assert_eq!(default_for("heroStrength"), json!(0.6));
        assert_eq!(default_for("horizonColor"), json!("#ffc777"));
        assert_eq!(default_for("hiddenApps"), json!([]));
        assert_eq!(default_for("sectionOrder"), json!([]));
        assert_eq!(default_for("hiddenSections"), json!([]));
        // The factory object carries every declared key exactly once.
        let factory = factory_value();
        assert_eq!(factory.as_object().unwrap().len(), KEYS.len());
        assert_eq!(KEYS.len(), 20);
    }

    #[test]
    fn row_table_mirrors_schema_and_qml_keys() {
        let keys: Vec<&str> = LAUNCHER_ROWS.iter().map(|r| r.key).collect();
        assert_eq!(
            keys,
            vec![
                "variant",
                "radius",
                "bgBlur",
                "overlayOpacity",
                "columns",
                "matWidth",
                "resultSettleMs",
                "showGreeting",
                "showWeather",
                "weatherUnit",
                "horizonMode",
                "horizonColor",
                "heroImage",
                "heroStrength",
                "heroPosX",
                "heroPosY",
                "hiddenApps",
                "pinnedApps",
            ]
        );
        let weather = LAUNCHER_ROWS
            .iter()
            .find(|r| r.key == "weatherUnit")
            .expect("weatherUnit row");
        assert_eq!(weather.opts, &[("auto", "Auto"), ("C", "°C"), ("F", "°F")]);
        let horizon = LAUNCHER_ROWS
            .iter()
            .find(|r| r.key == "horizonMode")
            .expect("horizonMode row");
        assert_eq!(
            horizon.opts,
            &[("auto", "Palette"), ("fixed", "Fixed"), ("off", "Off")]
        );
    }

    #[test]
    fn stepper_uses_qml_step_by_and_clamps() {
        // matWidth: explicit stepBy 6 (QML), columns: 1, settle: 4 (range > 60).
        assert_eq!(stepper_value(144.0, 1, 6, 90.0, 240.0), 150.0);
        assert_eq!(stepper_value(92.0, -1, 6, 90.0, 240.0), 90.0);
        assert_eq!(stepper_value(240.0, 1, 6, 90.0, 240.0), 240.0);
        assert_eq!(stepper_value(360.0, 1, 4, 120.0, 700.0), 364.0);
        assert_eq!(stepper_value(16.0, -1, 1, 3.0, 16.0), 15.0);
    }

    #[test]
    fn slider_math_is_clamped() {
        assert_eq!(slider_fraction(0.94, 0.3, 1.0), (0.94 - 0.3) / 0.7);
        assert_eq!(slider_fraction(0.0, 0.3, 1.0), 0.0);
        assert_eq!(slider_fraction(2.0, 0.0, 1.0), 1.0);
        assert_eq!(
            slider_value_from_position(200.0, 100.0, 200.0, 0.0, 100.0),
            50.0
        );
        let dragged = slider_value_from_drag(50.0, 100.0, 240.0, SLIDER_WIDTH, 0.0, 100.0);
        assert!((dragged - 100.0).abs() < 1e-9);
    }

    #[test]
    fn slider_formats_mirror_qml_percent_rows() {
        let overlay = LAUNCHER_ROWS
            .iter()
            .find(|r| r.key == "overlayOpacity")
            .expect("overlay row");
        assert_eq!(format_row_value(overlay, &json!(0.94)), "94%");
        assert_eq!(format_row_value(overlay, &json!(0.3)), "30%");
        let pos_x = LAUNCHER_ROWS
            .iter()
            .find(|r| r.key == "heroPosX")
            .expect("heroPosX row");
        assert_eq!(format_row_value(pos_x, &json!(0.5)), "0.50");
        let columns = LAUNCHER_ROWS
            .iter()
            .find(|r| r.key == "columns")
            .expect("columns row");
        assert_eq!(format_row_value(columns, &json!(8)), "8");
    }

    #[test]
    fn id_lists_parse_like_the_picker_replacement() {
        assert_eq!(
            parse_id_list(" firefox , ,kitty,firefox,code "),
            vec![
                "firefox".to_string(),
                "kitty".to_string(),
                "code".to_string()
            ]
        );
        assert!(parse_id_list("").is_empty());
        let mut root = json!({});
        set_leaf(&mut root, "pinnedApps", json!(["code", "kitty"]));
        assert_eq!(
            id_list_of(&root, "pinnedApps"),
            vec!["code".to_string(), "kitty".to_string()]
        );
        assert!(id_list_of(&root, "hiddenApps").is_empty());
    }

    #[test]
    fn draft_leaf_and_dirty_ledger() {
        let committed = factory_value();
        assert_eq!(dirty_count(&committed, &committed), 0);
        assert!(!off_defaults(&committed));
        let mut draft = committed.clone();
        set_leaf(&mut draft, "columns", json!(12));
        assert_eq!(dirty_count(&draft, &committed), 1);
        assert!(off_defaults(&draft));
        // Numeric representation (16 vs 16.0) is not a change.
        let mut same = committed.clone();
        set_leaf(&mut same, "radius", json!(16.0));
        assert_eq!(dirty_count(&same, &committed), 0);
        // Reverting the draft to committed clears the ledger.
        set_leaf(&mut draft, "columns", json!(8));
        assert_eq!(dirty_count(&draft, &committed), 0);
        assert_eq!(file_name("/home/u/Pictures/hero.png"), "hero.png");
        assert_eq!(file_name("hero.png"), "hero.png");
    }

    #[test]
    fn normalize_falls_back_on_junk_types() {
        let junk = json!({
            "variant": 42,
            "radius": "wide",
            "showWeather": "yes",
            "columns": 12.6,
            "hiddenApps": "firefox",
            "pinnedApps": ["code", 7, true],
            "sectionOrder": ["main", "hero"]
        });
        let normalized = normalize_launcher(Some(&junk));
        assert_eq!(normalized.get("variant"), Some(&json!("hero")));
        assert_eq!(normalized.get("radius"), Some(&json!(16)));
        assert_eq!(normalized.get("showWeather"), Some(&json!(true)));
        assert_eq!(normalized.get("columns"), Some(&json!(13)));
        assert_eq!(normalized.get("hiddenApps"), Some(&json!([])));
        assert_eq!(
            normalized.get("pinnedApps"),
            Some(&json!(["code", "7", "true"]))
        );
        // Unedited list keys ride along untouched.
        assert_eq!(
            normalized.get("sectionOrder"),
            Some(&json!(["main", "hero"]))
        );
        assert_eq!(normalize_launcher(None), factory_value());
    }

    #[test]
    fn launcher_json_roundtrip_preserves_unknown_keys() {
        let dir = std::env::temp_dir().join(format!(
            "redku-launcher-test-{}-roundtrip",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tempdir");
        let path = dir.join("launcher.json");

        // Absent file: factory draft/committed, no error, nothing written.
        let (loaded, extra, err) = load_launcher(&path);
        assert_eq!(loaded, factory_value());
        assert_eq!(extra, json!({}));
        assert_eq!(err, None);
        assert!(!path.exists());

        // Seed a file with a known key changed + an unknown key.
        let seeded = json!({
            "variant": "main",
            "columns": 5,
            "futureKnob": {"enabled": true},
            "sectionOrder": ["hero", "main"]
        });
        write_launcher(&path, &seeded).expect("seed write");
        let (committed, extra, err) = load_launcher(&path);
        assert_eq!(err, None);
        assert_eq!(committed.get("variant"), Some(&json!("main")));
        assert_eq!(committed.get("columns"), Some(&json!(5)));
        assert_eq!(committed.get("radius"), Some(&json!(16)));
        assert_eq!(
            committed.get("sectionOrder"),
            Some(&json!(["hero", "main"]))
        );
        assert_eq!(extra.get("futureKnob"), Some(&json!({"enabled": true})));

        // Edit the draft, save (adapter shape), reload: the edit lands,
        // the unknown key is pruned like QML's writeAdapter, and the
        // reloaded draft is clean against committed.
        let mut draft = committed.clone();
        set_leaf(&mut draft, "columns", json!(9));
        set_leaf(&mut draft, "showWeather", json!(false));
        assert_eq!(dirty_count(&draft, &committed), 2);
        let body = adapter_body(&draft);
        write_launcher(&path, &body).expect("save write");
        assert!(!dir.join("launcher.json.tmp").exists());
        let (reloaded, extra2, err) = load_launcher(&path);
        assert_eq!(err, None);
        // Clean against the saved draft (numeric representation may differ:
        // the file's `16` reloads as the real `16.0` for radius).
        assert_eq!(dirty_count(&reloaded, &draft), 0);
        assert_eq!(dirty_count(&reloaded, &reloaded), 0);
        assert_eq!(
            extra2.get("futureKnob"),
            None,
            "unknown keys prune on save, like QML"
        );
        assert_eq!(extra2.get("columns"), None);

        // Corrupt file: factory defaults + a surfaced error, file untouched.
        std::fs::write(&path, "not json").expect("corrupt write");
        let (fallback, extra3, err) = load_launcher(&path);
        assert_eq!(fallback, factory_value());
        assert_eq!(extra3, json!({}));
        assert!(err.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn variant_catalog_parses_and_falls_back() {
        let doc = json!({
            "variants": [
                {"id": "hero", "name": "Hero", "description": "Full."},
                {"id": "", "name": "Broken"},
                {"id": "okshell"}
            ]
        });
        let variants = parse_variants(&doc);
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0].name, "Hero");
        assert_eq!(variants[1].name, "okshell");
        assert_eq!(fallback_variants()[1].id, "hero");
    }
}
