//! Window Manager + Animations Hub pages (GPUI slice).
//!
//! Ports of `WindowManagerPage.qml` and `AnimationsPage.qml` onto the shared
//! desktop store: load the effective store with `desktop get`, mutate the
//! local copy on edit, Preview/Save/Restore through `desktop preview|save|
//! restore`. Provider-exclusive rows arrive as data from `desktop schema`
//! and render generically; the compositor switch reads `wm list` /
//! `wm preview` and confirms behind a two-click arm before spawning
//! `redku wm use <name> --keep-previous` detached.
//!
//! Slice deviations from the QML pages (deliberate):
//! - Bracket keys (`...items[leaf=x].bezier`) are skipped in the
//!   generic provider renderer — the bespoke animation editors own them.
//!   Caps/dead-key/adv gating matches QML's capsSchema filter.
//! - The compositor switch confirms in a scrim sheet with the
//!   keep/remove choice; deployed no-install switches run
//!   in-process, installs open in a kitty terminal like QML.
//! - Per-output tiling mirrors QML: link toggle + output tabs when
//!   the provider models per-workspace layouts; an unlinked
//!   non-main output scopes the page to its live layout row.
//! - The shell-motion card (`theme.motion`/`theme.effects` via the
//!   settings daemon) sits above the curve workshop; the Animations
//!   page carries its own Preview/Save/Restore bar because the GPUI
//!   shell has no shared action bar yet.
//! - Sliders track by mouse position against bounds captured in prepaint
//!   (the registry `drag_drop` pattern needs a dragged view with a payload,
//!   which is heavier than a slider and cannot click-to-jump).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, rgba, Bounds, Context, Entity, FontWeight, MouseButton, Pixels, Render,
    ScrollHandle, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

// --- palette (mirrors main.rs) -------------------------------------------

fn accent() -> gpui::Rgba {
    rgba(0x7aa2f7ff)
}
fn dark_on_accent() -> gpui::Rgba {
    rgba(0x10131aff)
}
fn card_bg() -> gpui::Rgba {
    rgba(0x14161cff)
}
fn line_c() -> gpui::Rgba {
    rgba(0x2a2e3aff)
}
fn line_strong() -> gpui::Rgba {
    rgba(0x3b4252ff)
}
fn text_c() -> gpui::Rgba {
    rgba(0xe6e9f0ff)
}
fn dim_c() -> gpui::Rgba {
    rgba(0x9aa5ceff)
}
fn faint_c() -> gpui::Rgba {
    rgba(0x565f89ff)
}
fn track_off() -> gpui::Rgba {
    rgba(0x2a2e3aff)
}
fn error_c() -> gpui::Rgba {
    rgba(0xe06c75ff)
}

// --- store helpers (the QML Hub's pathGet/pathSet) ------------------------

fn path_get<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

fn path_set(root: &mut Value, path: &str, value: Value) {
    if !root.is_object() {
        *root = Value::Object(serde_json::Map::new());
    }
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for part in &parts[..parts.len() - 1] {
        if !cur.get(part).is_some_and(|v| v.is_object()) {
            cur[part.to_string()] = Value::Object(serde_json::Map::new());
        }
        cur = &mut cur[*part];
    }
    cur[parts[parts.len() - 1].to_string()] = value;
}

fn get_bool(root: &Value, path: &str, default: bool) -> bool {
    path_get(root, path)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

fn get_f64(root: &Value, path: &str, default: f64) -> f64 {
    path_get(root, path)
        .and_then(|v| v.as_f64())
        .unwrap_or(default)
}

fn fmt_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(num) => num.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn get_string(root: &Value, path: &str) -> String {
    path_get(root, path).map(fmt_value).unwrap_or_default()
}

/// Stores integral floats as integers so steppers round-trip cleanly.
fn num_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::from(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::from(0))
    }
}

fn fmt_num_trim(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        let text = format!("{value:.2}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// FNV-1a hash for element ids built from dotted store keys.
fn hash_key(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// `#rrggbb` (a leading `#` optional on input, always added on output).
fn normalize_hex(text: &str) -> Option<String> {
    let stripped = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if (stripped.len() == 6 || stripped.len() == 8)
        && stripped.bytes().all(|b| b.is_ascii_hexdigit())
    {
        Some(format!("#{}", stripped.to_lowercase()))
    } else {
        None
    }
}

fn parse_hex_rgb(text: &str) -> Option<u32> {
    let normalized = normalize_hex(text)?;
    u32::from_str_radix(&normalized[1..7], 16).ok()
}

fn human_size(bytes: f64) -> String {
    if bytes >= 1_073_741_824.0 {
        format!("{:.2} GiB", bytes / 1_073_741_824.0)
    } else {
        format!("{:.2} MiB", bytes / 1_048_576.0)
    }
}

/// A provider row's `when` gate: every named sibling key must currently
/// hold one of its allowed JSON values.
fn passes_when(draft: &Value, row: &Value) -> bool {
    let Some(when) = row.get("when").and_then(|v| v.as_object()) else {
        return true;
    };
    when.iter().all(|(key, allowed)| {
        let Some(current) = path_get(draft, key) else {
            return false;
        };
        let Some(allowed) = allowed.as_array() else {
            return false;
        };
        allowed.iter().any(|candidate| {
            candidate == current
                || match (candidate.as_f64(), current.as_f64()) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                }
        })
    })
}

/// (caps, deadKeys) from one settings snapshot frame (the
/// QML Settings singleton's caps/deadKeys properties).
pub(crate) fn caps_from_frame(frame: &Value) -> (Value, Vec<String>) {
    let caps = frame.get("caps").cloned().unwrap_or_else(|| json!({}));
    let dead_keys = frame
        .get("deadKeys")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (caps, dead_keys)
}

pub(crate) fn load_gate_snapshot() -> (Value, Vec<String>) {
    match backend::daemon_subscribe_snapshot("settings") {
        Ok(frame) => caps_from_frame(&frame),
        Err(_) => (json!({}), Vec::new()),
    }
}

/// The shell-motion look from the settings snapshot: reduce-motion,
/// motion scale, and the panels' glass/shadows switches, at their
/// shipped defaults when the daemon or the keys are absent.
fn load_shell_look() -> (bool, f64, bool, bool) {
    let snap = backend::daemon_subscribe_snapshot("settings").unwrap_or_else(|_| json!({}));
    shell_look_from(&snap)
}

fn shell_look_from(snap: &Value) -> (bool, f64, bool, bool) {
    let reduce = snap
        .pointer("/theme/motion/reduce")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let scale = snap
        .pointer("/theme/motion/scale")
        .and_then(Value::as_f64)
        .filter(|v| *v > 0.0)
        .unwrap_or(1.0)
        .clamp(0.25, 3.0);
    let glass = snap.pointer("/theme/effects/glass") != Some(&Value::Bool(false));
    let shadows = snap.pointer("/theme/effects/shadows") != Some(&Value::Bool(false));
    (reduce, scale, glass, shadows)
}

/// (linked, output names in order, live layout per output) from
/// the tiling helper + the wm topic snapshot. Unavailable pieces
/// fall back to linked/empty, like QML's defaults.
/// The layout a chip shows: the helper's applied layout wins; a
/// layout set outside the helper (the bar) has no saved entry, so
/// the workspace list answers for those outputs.
fn merge_live_layouts(
    applied: &std::collections::HashMap<String, String>,
    workspace_layouts: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<String, String> {
    let mut out = workspace_layouts.clone();
    for (output, layout) in applied {
        if !layout.is_empty() {
            out.insert(output.clone(), layout.clone());
        }
    }
    out.retain(|_, layout| !layout.is_empty());
    out
}

fn load_tiling_state() -> (bool, Vec<String>, std::collections::HashMap<String, String>) {
    let (linked, applied) = std::process::Command::new("redku-output-tiling")
        .arg("get")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .and_then(|out| {
            serde_json::from_slice::<Value>(&out.stdout)
                .ok()
                .map(|doc| {
                    let linked = doc.get("linked").and_then(|v| v.as_bool()).unwrap_or(true);
                    let mut applied = std::collections::HashMap::new();
                    if let Some(outputs) = doc.get("outputs").and_then(|v| v.as_object()) {
                        for (name, layout) in outputs {
                            if let Some(layout) = layout.as_str() {
                                applied.insert(name.clone(), layout.to_string());
                            }
                        }
                    }
                    (linked, applied)
                })
        })
        .unwrap_or((true, std::collections::HashMap::new()));
    let outputs = backend::run_json(&["outputs"])
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|o| o.get("disabled").and_then(|d| d.as_bool()) != Some(true))
        .filter_map(|o| o.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .collect();
    let mut workspace_layouts = std::collections::HashMap::new();
    if let Ok(frame) = backend::daemon_subscribe_snapshot("wm") {
        if let Some(workspaces) = frame.get("workspaces").and_then(|v| v.as_array()) {
            for ws in workspaces {
                let output = ws.get("output").and_then(|v| v.as_str()).unwrap_or("");
                let layout = ws.get("layout").and_then(|v| v.as_str()).unwrap_or("");
                if !output.is_empty() && !layout.is_empty() {
                    workspace_layouts
                        .entry(output.to_string())
                        .or_insert_with(|| layout.to_string());
                }
            }
        }
    }
    let layouts = merge_live_layouts(&applied, &workspace_layouts);
    (linked, outputs, layouts)
}

fn load_store() -> (Value, Option<String>) {
    match backend::run_json(&["desktop", "get"]) {
        Ok(value) if value.is_object() => (value, None),
        Ok(_) => (
            Value::Object(serde_json::Map::new()),
            Some("desktop get did not return a settings object".to_string()),
        ),
        Err(err) => (Value::Object(serde_json::Map::new()), Some(err)),
    }
}

fn make_text_field<T>(cx: &mut Context<T>, initial: &str, placeholder: &str) -> Entity<TextField> {
    cx.new(|cx| {
        let mut field = TextField::new(cx, placeholder);
        field.text = initial.to_string();
        field
    })
}

fn set_field_text<T>(field: &Entity<TextField>, cx: &mut Context<T>, text: &str) {
    field.update(cx, |field, _cx| {
        field.text = text.to_string();
    });
}

// --- shared page trait + controls -----------------------------------------

/// Both pages edit a local copy of the effective desktop store by dotted
/// key; the control builders below are generic over this trait.
pub(crate) trait PageStore {
    fn draft(&self) -> &Value;
    fn draft_mut(&mut self) -> &mut Value;
    fn active_drag(&self) -> Option<&str>;
    fn set_active_drag(&mut self, key: Option<String>);

    fn pull_fields(&mut self, cx: &mut Context<Self>)
    where
        Self: Sized;
    fn preview_busy(&self) -> bool;
    fn set_preview_busy(&mut self, busy: bool);
    fn last_previewed(&self) -> Option<&String>;
    fn set_last_previewed(&mut self, json: Option<String>);

    /// QML's 140 ms throttled live preview (Hub.qml
    /// hyprPreviewThrottle): when the draft moved since the last
    /// preview, push it to the compositor in the background.
    /// Silent — failures surface on the manual Preview button.
    fn tick_preview(&mut self, cx: &mut Context<Self>)
    where
        Self: Sized + 'static,
    {
        if self.preview_busy() {
            return;
        }
        self.pull_fields(cx);
        let json = self.draft().to_string();
        if self.last_previewed() == Some(&json) {
            return;
        }
        self.set_last_previewed(Some(json.clone()));
        self.set_preview_busy(true);
        backend::spawn_work(
            cx,
            move || backend::run(&["desktop", "preview", &json]),
            |this, cx, _result| {
                this.set_preview_busy(false);
                // A draft change that landed mid-preview previews now,
                // never concurrently with the one that just finished.
                this.tick_preview(cx);
            },
        );
    }

    fn set_value(&mut self, cx: &mut Context<Self>, key: &str, value: Value)
    where
        Self: Sized + 'static,
    {
        path_set(self.draft_mut(), key, value);
        cx.notify();
    }

    fn set_number(&mut self, cx: &mut Context<Self>, key: &str, value: f64)
    where
        Self: Sized + 'static,
    {
        self.set_value(cx, key, num_value(value));
    }
}

/// Records a slider track's painted bounds each frame (mirrors the
/// `TextFieldElement` wrapper in text_field.rs) so mouse handlers can map
/// window coordinates to a 0..1 fraction.
struct BoundsRecorder {
    inner: gpui::Stateful<gpui::Div>,
    cell: Rc<RefCell<Option<Bounds<Pixels>>>>,
}

impl gpui::Element for BoundsRecorder {
    type RequestLayoutState = <gpui::Stateful<gpui::Div> as gpui::Element>::RequestLayoutState;
    type PrepaintState = <gpui::Stateful<gpui::Div> as gpui::Element>::PrepaintState;

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> Self::PrepaintState {
        *self.cell.borrow_mut() = Some(bounds);
        self.inner
            .prepaint(id, inspector_id, bounds, request_layout, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&gpui::GlobalElementId>,
        inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        self.inner.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

const TRACK_W: f32 = 200.0;

fn slider_fraction(
    cell: &Rc<RefCell<Option<Bounds<Pixels>>>>,
    x: Pixels,
    lo: f64,
    hi: f64,
) -> Option<f64> {
    let bounds = (*cell.borrow())?;
    let width = bounds.size.width.as_f32();
    if width <= 0.0 {
        return None;
    }
    let frac = ((x - bounds.origin.x).as_f32() / width).clamp(0.0, 1.0);
    let value = lo + f64::from(frac) * (hi - lo);
    Some((value * 1000.0).round() / 1000.0)
}

fn slider_control<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    key: &str,
    lo: f64,
    hi: f64,
    pct: bool,
) -> gpui::AnyElement {
    let key_owned = key.to_string();
    let current = get_f64(draft, key, lo).clamp(lo, hi);
    let frac = if hi > lo {
        ((current - lo) / (hi - lo)) as f32
    } else {
        0.0
    };
    let fill_w = frac * TRACK_W;
    let cell: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));

    let down_cell = cell.clone();
    let down_key = key_owned.clone();
    let move_cell = cell.clone();
    let move_key = key_owned.clone();
    let up_key = key_owned.clone();
    let out_key = key_owned.clone();

    let track = div()
        .id(("slid-track", hash_key(key)))
        .relative()
        .w(px(TRACK_W))
        .h(px(28.))
        .cursor_pointer()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                this.set_active_drag(Some(down_key.clone()));
                if let Some(value) = slider_fraction(&down_cell, event.position.x, lo, hi) {
                    this.set_number(cx, &down_key, value);
                }
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                if !event.dragging() {
                    if this.active_drag() == Some(move_key.as_str()) {
                        this.set_active_drag(None);
                    }
                    return;
                }
                if this.active_drag() == Some(move_key.as_str()) {
                    if let Some(value) = slider_fraction(&move_cell, event.position.x, lo, hi) {
                        this.set_number(cx, &move_key, value);
                    }
                }
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                if this.active_drag() == Some(up_key.as_str()) {
                    this.set_active_drag(None);
                    cx.notify();
                }
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(move |this, _event, _window, cx| {
                if this.active_drag() == Some(out_key.as_str()) {
                    this.set_active_drag(None);
                    cx.notify();
                }
            }),
        )
        .child(
            div()
                .absolute()
                .left(px(0.))
                .right(px(0.))
                .top(px(12.))
                .h(px(4.))
                .rounded_full()
                .bg(track_off()),
        )
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px(12.))
                .w(px(fill_w.max(0.0)))
                .h(px(4.))
                .rounded_full()
                .bg(accent()),
        )
        .child(
            div()
                .absolute()
                .left(px((fill_w - 8.0).max(0.0)))
                .top(px(6.))
                .w(px(16.))
                .h(px(16.))
                .rounded_full()
                .bg(text_c()),
        );

    let shown = if pct {
        format!("{}%", (current * 100.0).round() as i64)
    } else {
        fmt_num_trim(current)
    };
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(BoundsRecorder {
            inner: track,
            cell: cell.clone(),
        })
        .child(
            div()
                .w(px(48.))
                .flex()
                .justify_end()
                .text_color(dim_c())
                .text_size(px(13.))
                .font_family("monospace")
                .child(shown),
        )
        .into_any()
}

#[allow(clippy::too_many_arguments)] // mirrors the schema row fields; call sites stay readable
fn stepper_control<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    key: &str,
    lo: f64,
    hi: f64,
    step: f64,
    decimals: u32,
    unit: &str,
) -> gpui::AnyElement {
    let key_owned = key.to_string();
    let current = get_f64(draft, key, lo);
    let shown = if decimals == 0 {
        format!("{}{unit}", current.round() as i64)
    } else {
        format!("{}{unit}", fmt_num_trim(current))
    };

    let dec_key = key_owned.clone();
    let inc_key = key_owned.clone();
    let dec_btn = div()
        .id(("step-dec", hash_key(key)))
        .w(px(28.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(line_c())
        .cursor_pointer()
        .text_color(dim_c())
        .on_click(cx.listener(move |this, _event, _window, cx| {
            let cur = get_f64(this.draft(), &dec_key, lo);
            let next = (cur - step).clamp(lo, hi);
            let next = (next * 1000.0).round() / 1000.0;
            this.set_number(cx, &dec_key, next);
        }))
        .child(t("−"));
    let inc_btn = div()
        .id(("step-inc", hash_key(key)))
        .w(px(28.))
        .h(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .border_1()
        .border_color(line_c())
        .cursor_pointer()
        .text_color(dim_c())
        .on_click(cx.listener(move |this, _event, _window, cx| {
            let cur = get_f64(this.draft(), &inc_key, lo);
            let next = (cur + step).clamp(lo, hi);
            let next = (next * 1000.0).round() / 1000.0;
            this.set_number(cx, &inc_key, next);
        }))
        .child(t("+"));

    div()
        .flex()
        .items_center()
        .gap_1()
        .child(dec_btn)
        .child(
            div()
                .w(px(56.))
                .flex()
                .justify_center()
                .text_color(text_c())
                .text_size(px(13.))
                .font_family("monospace")
                .child(shown),
        )
        .child(inc_btn)
        .into_any()
}

fn switch_control<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    key: &str,
) -> gpui::AnyElement {
    let key_owned = key.to_string();
    let on = get_bool(draft, key, false);
    let knob_left = if on { 23.0 } else { 3.0 };
    div()
        .id(("sw", hash_key(key)))
        .relative()
        .w(px(44.))
        .h(px(24.))
        .rounded_full()
        .cursor_pointer()
        .bg(if on { accent() } else { track_off() })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            let cur = get_bool(this.draft(), &key_owned, false);
            this.set_value(cx, &key_owned, Value::Bool(!cur));
        }))
        .child(
            div()
                .absolute()
                .top(px(3.))
                .left(px(knob_left))
                .w(px(18.))
                .h(px(18.))
                .rounded_full()
                .bg(text_c()),
        )
        .into_any()
}

fn segmented_control<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    key: &str,
    opts: &[(String, String)],
) -> gpui::AnyElement {
    let current = get_string(draft, key);
    let mut row = div().flex().flex_wrap().gap_1();
    for (value, label) in opts {
        let active = &current == value;
        let click_key = key.to_string();
        let click_value = value.clone();
        let id_hash = hash_key(&format!("{key}={value}"));
        row = row.child(
            div()
                .id(("seg", id_hash))
                .px_3()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(if active { accent() } else { line_c() })
                .cursor_pointer()
                .bg(if active { accent() } else { card_bg() })
                .text_color(if active { dark_on_accent() } else { dim_c() })
                .text_size(px(13.))
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.set_value(cx, &click_key, Value::String(click_value.clone()));
                }))
                .child(label.clone()),
        );
    }
    row.into_any()
}

fn readout_control(text: &str) -> gpui::AnyElement {
    div()
        .text_color(dim_c())
        .text_size(px(13.))
        .font_family("monospace")
        .child(text.to_string())
        .into_any()
}

fn section_card(title: &str, rows: Vec<gpui::AnyElement>) -> gpui::AnyElement {
    div()
        .flex()
        .flex_col()
        .rounded_md()
        .border_1()
        .border_color(line_c())
        .bg(card_bg())
        .child(
            div()
                .px_4()
                .pt_3()
                .pb_2()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(dim_c())
                .child(title.to_string()),
        )
        .children(rows)
        .into_any()
}

fn labelled_row(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
    let mut left = div().flex_1().flex().flex_col().gap_1().child(
        div()
            .text_size(px(14.))
            .text_color(text_c())
            .child(label.to_string()),
    );
    if !desc.is_empty() {
        left = left.child(
            div()
                .text_size(px(12.))
                .text_color(dim_c())
                .child(desc.to_string()),
        );
    }
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(line_c())
        .child(left)
        .child(control)
        .into_any()
}

fn seg_chip<T: 'static>(
    cx: &mut Context<T>,
    label: &str,
    id: &'static str,
    active: bool,
    on_click: impl Fn(&mut T, &mut Context<T>) + 'static,
) -> gpui::AnyElement {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(if active { accent() } else { line_c() })
        .bg(if active { accent() } else { rgba(0x00000000) })
        .text_color(if active { dark_on_accent() } else { text_c() })
        .on_click(cx.listener(move |this, _ev, _w, cx| on_click(this, cx)))
        .child(label.to_string())
        .into_any()
}

fn action_button<T: 'static>(
    cx: &mut Context<T>,
    label: &str,
    id: &'static str,
    primary: bool,
    action: fn(&mut T, &mut Context<T>),
) -> gpui::AnyElement {
    div()
        .id(id)
        .px_4()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(if primary { accent() } else { line_strong() })
        .cursor_pointer()
        .bg(if primary { accent() } else { card_bg() })
        .text_color(if primary { dark_on_accent() } else { text_c() })
        .text_size(px(13.))
        .on_click(cx.listener(move |this, _event, _window, cx| action(this, cx)))
        .child(label.to_string())
        .into_any()
}

/// One provider-exclusive schema row, drawn by its `ctl`. Returns `None`
/// when the row's `when` gate fails or its key cannot be addressed by the
/// dotted-path store (bracket keys belong to the bespoke editors).
#[allow(clippy::too_many_arguments)]
fn provider_row<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    row: &Value,
    text_fields: &[(String, Entity<TextField>, bool)],
) -> Option<gpui::AnyElement> {
    let key = row.get("key").and_then(|v| v.as_str())?;
    if key.contains('[') || !passes_when(draft, row) {
        return None;
    }
    let label = row
        .get("label")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(key)
        .to_string();
    let desc = row
        .get("desc")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let ctl = row.get("ctl").and_then(|v| v.as_str()).unwrap_or("");
    let lo = row.get("lo").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let hi_default = if row.get("pct").and_then(|v| v.as_bool()) == Some(true) {
        1.0
    } else {
        100.0
    };
    let hi = row.get("hi").and_then(|v| v.as_f64()).unwrap_or(hi_default);
    let pct = row.get("pct").and_then(|v| v.as_bool()) == Some(true);
    let unit = row.get("unit").and_then(|v| v.as_str()).unwrap_or("");

    let field_for_key = |key: &str| {
        text_fields
            .iter()
            .find(|(field_key, _, _)| field_key == key)
            .map(|(_, entity, _)| entity.clone())
    };

    let control: gpui::AnyElement = match ctl {
        "sw" => switch_control(cx, draft, key),
        "step" => {
            let span = hi - lo;
            let (step, decimals) = if span <= 1.0 {
                (0.05, 2)
            } else if span <= 10.0 {
                (0.5, 1)
            } else {
                (1.0, 0)
            };
            let unit_text = if pct { "%" } else { unit };
            stepper_control(cx, draft, key, lo, hi, step, decimals, unit_text)
        }
        "slid" => slider_control(cx, draft, key, lo, hi, pct),
        "seg" | "chips" => {
            let opts = seg_options(row);
            if opts.is_empty() {
                readout_control(&get_string(draft, key))
            } else {
                segmented_control(cx, draft, key, &opts)
            }
        }
        "pick" => {
            let opts = seg_options(row);
            if !opts.is_empty() {
                segmented_control(cx, draft, key, &opts)
            } else if let Some(field) = field_for_key(key) {
                div().w(px(200.)).child(field).into_any()
            } else {
                readout_control(&get_string(draft, key))
            }
        }
        "text" | "color" => match field_for_key(key) {
            Some(field) => div().w(px(200.)).child(field).into_any(),
            None => readout_control(&get_string(draft, key)),
        },
        _ => readout_control(&get_string(draft, key)),
    };
    Some(labelled_row(&label, &desc, control))
}

pub(crate) fn seg_options(row: &Value) -> Vec<(String, String)> {
    let labels = row.get("optLabels").and_then(|v| v.as_object());
    row.get("opts")
        .and_then(|v| v.as_array())
        .map(|opts| {
            opts.iter()
                .filter_map(|opt| opt.as_str())
                .map(|opt| {
                    let label = labels
                        .and_then(|map| map.get(opt))
                        .and_then(|v| v.as_str())
                        .unwrap_or(opt)
                        .to_string();
                    (opt.to_string(), label)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the host gate (Host.supports) backs `name`: the
/// `redku-host capabilities` entry must say supported.
fn host_supports(host_caps: &Value, name: &str) -> bool {
    host_caps
        .get(name)
        .and_then(|cap| cap.get("supported"))
        .and_then(|v| v.as_bool())
        == Some(true)
}

/// The four QML capsSchema gates' inputs, bundled.
pub(crate) struct Gate<'a> {
    pub(crate) caps: &'a Value,
    pub(crate) dead_keys: &'a [String],
    pub(crate) host_caps: &'a Value,
    pub(crate) advanced: bool,
}

/// QML capsSchema gate (SchemaPage.qml): compositor caps, host
/// caps, the layoutdemo illustration's tiledLayout need, dead
/// keys nothing would write, and adv rows behind Advanced mode.
fn row_visible(row: &Value, gate: &Gate) -> bool {
    let Gate {
        caps,
        dead_keys,
        host_caps,
        advanced,
    } = gate;
    let caps = *caps;
    let host_caps = *host_caps;
    if row.get("adv").and_then(|v| v.as_bool()) == Some(true) && !advanced {
        return false;
    }
    if let Some(cap) = row.get("caps").and_then(|v| v.as_str()) {
        if caps.get(cap).and_then(|v| v.as_bool()) != Some(true) {
            return false;
        }
    }
    match row.get("hostCaps") {
        Some(Value::String(name)) => {
            if !host_supports(host_caps, name) {
                return false;
            }
        }
        Some(Value::Array(names)) => {
            for name in names {
                if let Some(name) = name.as_str() {
                    if !host_supports(host_caps, name) {
                        return false;
                    }
                }
            }
        }
        _ => {}
    }
    if row.get("ctl").and_then(|v| v.as_str()) == Some("layoutdemo")
        && caps.get("tiledLayout").and_then(|v| v.as_bool()) != Some(true)
    {
        return false;
    }
    if let Some(key) = row.get("key").and_then(|v| v.as_str()) {
        if dead_keys.iter().any(|dead| dead == key) {
            return false;
        }
    }
    true
}

/// Loads `redku-host capabilities` (the Host.qml gate source).
pub(crate) fn load_host_caps() -> Value {
    match std::process::Command::new("redku-host")
        .arg("capabilities")
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => {
            serde_json::from_slice(&out.stdout).unwrap_or_else(|_| json!({}))
        }
        _ => json!({}),
    }
}

/// Provider rows grouped by their declared `group`, in first-appearance
/// order (the QML sheet's section headings).
pub(crate) fn grouped_provider_sections<T: PageStore + 'static>(
    cx: &mut Context<T>,
    draft: &Value,
    rows: &[Value],
    text_fields: &[(String, Entity<TextField>, bool)],
    gate: &Gate,
) -> Vec<gpui::AnyElement> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: Vec<(String, Vec<Value>)> = Vec::new();
    for row in rows {
        if !row_visible(row, gate) {
            continue;
        }
        let group = row
            .get("group")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        match groups.iter_mut().find(|(name, _)| *name == group) {
            Some((_, members)) => members.push(row.clone()),
            None => {
                order.push(group.clone());
                groups.push((group, vec![row.clone()]));
            }
        }
    }
    let mut sections = Vec::new();
    for (group, members) in &groups {
        let rendered: Vec<gpui::AnyElement> = members
            .iter()
            .filter_map(|row| provider_row(cx, draft, row, text_fields))
            .collect();
        if rendered.is_empty() {
            continue;
        }
        let title = if group.is_empty() {
            "PROVIDER".to_string()
        } else {
            group.to_uppercase()
        };
        sections.push(section_card(&title, rendered));
    }
    sections
}

/// Schema rows for one Hub page: untagged rows belong to the shared
/// window-manager page (ProviderSchema.rowsFor).
pub(crate) fn schema_rows_for(rows: &[Value], page: &str) -> Vec<Value> {
    rows.iter()
        .filter(|row| {
            let row_page = row
                .get("page")
                .and_then(|v| v.as_str())
                .unwrap_or("windowmanager");
            row_page == page && row.get("key").and_then(|v| v.as_str()).is_some()
        })
        .cloned()
        .collect()
}

pub(crate) fn pull_provider_fields<T: PageStore>(
    page: &mut T,
    cx: &mut Context<T>,
    text_fields: &[(String, Entity<TextField>, bool)],
) {
    for (key, entity, is_color) in text_fields {
        let text = entity.read(cx).text.clone();
        if *is_color {
            if let Some(normalized) = normalize_hex(&text) {
                if get_string(page.draft(), key) != normalized {
                    path_set(page.draft_mut(), key, Value::String(normalized));
                }
            }
        } else if get_string(page.draft(), key) != text {
            path_set(page.draft_mut(), key, Value::String(text));
        }
    }
}

pub(crate) fn sync_provider_fields<T: PageStore>(
    page: &T,
    cx: &mut Context<T>,
    text_fields: &[(String, Entity<TextField>, bool)],
) {
    for (key, entity, _) in text_fields {
        set_field_text(entity, cx, &get_string(page.draft(), key));
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn cap_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

// --- WindowManagerPage -----------------------------------------------------

/// Keys the page draws with its own bespoke rows; provider rows naming one
/// of them are skipped so nothing is drawn twice.
const WM_BUILT_IN_KEYS: &[&str] = &[
    "desktop.appearance.layout",
    "desktop.appearance.gapsIn",
    "desktop.appearance.gapsOut",
    "desktop.appearance.borderSize",
    "desktop.appearance.rounding",
    "desktop.appearance.activeOpacity",
    "desktop.appearance.inactiveOpacity",
    "desktop.appearance.dimInactive",
    "desktop.appearance.resizeOnBorder",
    "desktop.appearance.snapEnabled",
    "desktop.appearance.blurEnabled",
    "desktop.appearance.shadowEnabled",
    "desktop.appearance.activeBorder",
    "desktop.appearance.inactiveBorder",
];

pub struct WindowManagerPage {
    store: Value,
    committed: Value,
    load_error: Option<String>,
    status: String,
    scroll: ScrollHandle,
    active_drag: Option<String>,
    schema_rows: Vec<Value>,
    providers: Vec<Value>,
    tiling_linked: bool,
    tiling_error: String,
    tiling_outputs: Vec<String>,
    selected_output: String,
    live_layouts: std::collections::HashMap<String, String>,
    active_border_field: Entity<TextField>,
    inactive_border_field: Entity<TextField>,
    provider_text_fields: Vec<(String, Entity<TextField>, bool)>,
    switch_target: Option<String>,
    switch_report: Option<Value>,
    switch_error: Option<String>,
    switch_keep: bool,
    switch_busy: bool,
    switch_scroll: ScrollHandle,
    switch_done: bool,
    preview_busy: bool,
    last_previewed: Option<String>,
    caps: Value,
    dead_keys: Vec<String>,
    host_caps: Value,
}

impl PageStore for WindowManagerPage {
    fn draft(&self) -> &Value {
        &self.store
    }
    fn draft_mut(&mut self) -> &mut Value {
        &mut self.store
    }
    fn active_drag(&self) -> Option<&str> {
        self.active_drag.as_deref()
    }
    fn set_active_drag(&mut self, key: Option<String>) {
        self.active_drag = key;
    }
    fn preview_busy(&self) -> bool {
        self.preview_busy
    }
    fn set_preview_busy(&mut self, busy: bool) {
        self.preview_busy = busy;
    }
    fn last_previewed(&self) -> Option<&String> {
        self.last_previewed.as_ref()
    }
    fn set_last_previewed(&mut self, json: Option<String>) {
        self.last_previewed = json;
    }
    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        WindowManagerPage::pull_fields(self, cx);
    }
}

impl WindowManagerPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (store, load_error) = load_store();
        let committed = store.clone();

        let all_rows = backend::run_json(&["desktop", "schema"])
            .and_then(|value| {
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| "desktop schema did not return a row list".to_string())
            })
            .unwrap_or_default();
        let schema_rows: Vec<Value> = schema_rows_for(&all_rows, "windowmanager")
            .into_iter()
            .filter(|row| {
                let key = row.get("key").and_then(|v| v.as_str()).unwrap_or("");
                !WM_BUILT_IN_KEYS.contains(&key)
            })
            .collect();

        let providers = backend::run_json(&["wm", "list"])
            .and_then(|value| {
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| "wm list did not return a provider list".to_string())
            })
            .unwrap_or_default();

        let (tiling_linked, tiling_outputs, live_layouts) = load_tiling_state();

        let active_border_field = make_text_field(
            cx,
            &get_string(&store, "desktop.appearance.activeBorder"),
            "#rrggbb",
        );
        let inactive_border_field = make_text_field(
            cx,
            &get_string(&store, "desktop.appearance.inactiveBorder"),
            "#rrggbb",
        );

        let mut provider_text_fields: Vec<(String, Entity<TextField>, bool)> = Vec::new();
        for row in &schema_rows {
            let ctl = row.get("ctl").and_then(|v| v.as_str()).unwrap_or("");
            if ctl == "text" || ctl == "color" || (ctl == "pick" && seg_options(row).is_empty()) {
                let key = row
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if key.is_empty() || key.contains('[') {
                    continue;
                }
                let placeholder = row
                    .get("eg")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let initial = get_string(&store, &key);
                let field = make_text_field(cx, &initial, &placeholder);
                provider_text_fields.push((key, field, ctl == "color"));
            }
        }

        let (caps, dead_keys) = load_gate_snapshot();
        let host_caps = load_host_caps();
        let store_json = store.to_string();
        let page = WindowManagerPage {
            store,
            committed,
            load_error,
            status: String::new(),
            scroll: ScrollHandle::new(),
            active_drag: None,
            schema_rows,
            providers,
            tiling_linked,
            tiling_error: String::new(),
            tiling_outputs,
            selected_output: String::new(),
            live_layouts,
            active_border_field,
            inactive_border_field,
            provider_text_fields,
            switch_target: None,
            switch_report: None,
            switch_error: None,
            switch_keep: true,
            switch_busy: false,
            switch_scroll: ScrollHandle::new(),
            switch_done: false,
            preview_busy: false,
            last_previewed: Some(store_json),
            caps,
            dead_keys,
            host_caps,
        };
        crate::live::poll_ticks_gated(
            cx,
            std::time::Duration::from_millis(140),
            "window_manager",
            |this, cx| {
                this.tick_preview(cx);
            },
        );
        crate::live::subscribe_topic(cx, "settings", "window_manager", |this, cx, frame| {
            let (caps, dead_keys) = caps_from_frame(&frame);
            this.caps = caps;
            this.dead_keys = dead_keys;
            cx.notify();
        });
        crate::live::subscribe_topic(cx, "wm", "window_manager", |this, cx, frame| {
            if let Some(outputs) = frame.get("outputs").and_then(|v| v.as_array()) {
                let names: Vec<String> = outputs
                    .iter()
                    .filter(|o| o.get("disabled").and_then(|d| d.as_bool()) != Some(true))
                    .filter_map(|o| o.get("name").and_then(|n| n.as_str()).map(str::to_string))
                    .collect();
                if !names.is_empty() {
                    this.tiling_outputs = names;
                }
            }
            if let Some(workspaces) = frame.get("workspaces").and_then(|v| v.as_array()) {
                let mut layouts = std::collections::HashMap::new();
                for ws in workspaces {
                    let output = ws.get("output").and_then(|v| v.as_str()).unwrap_or("");
                    let layout = ws.get("layout").and_then(|v| v.as_str()).unwrap_or("");
                    if !output.is_empty() && !layout.is_empty() {
                        layouts
                            .entry(output.to_string())
                            .or_insert_with(|| layout.to_string());
                    }
                }
                this.live_layouts = layouts;
            }
            cx.notify();
        });
        page
    }

    fn per_output(&self) -> bool {
        self.caps
            .get("perWorkspaceLayout")
            .and_then(|v| v.as_bool())
            == Some(true)
    }

    fn active_output(&self) -> String {
        if self
            .tiling_outputs
            .iter()
            .any(|name| name == &self.selected_output)
        {
            self.selected_output.clone()
        } else {
            self.tiling_outputs.first().cloned().unwrap_or_default()
        }
    }

    /// Unlinked + a non-main output selected: the page scopes to
    /// that output's live layout row (QML scopedView).
    fn scoped_view(&self) -> bool {
        let active = self.active_output();
        self.per_output()
            && !self.tiling_linked
            && !active.is_empty()
            && self.tiling_outputs.first().map(String::as_str) != Some(active.as_str())
    }

    fn refresh_tiling_async(&mut self, cx: &mut Context<Self>) {
        backend::spawn_work(
            cx,
            load_tiling_state,
            |this, cx, (linked, outputs, layouts)| {
                this.tiling_linked = linked;
                if !outputs.is_empty() {
                    this.tiling_outputs = outputs;
                }
                this.live_layouts = layouts;
                cx.notify();
            },
        );
    }

    fn set_tiling_layout(&mut self, cx: &mut Context<Self>, output: &str, layout: &str) {
        let output = output.to_string();
        let layout = layout.to_string();
        backend::spawn_work(
            cx,
            move || {
                let out = std::process::Command::new("redku-output-tiling")
                    .args(["set", &output, &layout])
                    .stdin(std::process::Stdio::null())
                    .output();
                match out {
                    Ok(out) if out.status.success() => Ok::<(), String>(()),
                    Ok(out) => {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Err(if err.is_empty() {
                            "Couldn't set the layout.".to_string()
                        } else {
                            err
                        })
                    }
                    Err(err) => Err(err.to_string()),
                }
            },
            |this, cx, result| {
                this.tiling_error = result.err().unwrap_or_default();
                this.refresh_tiling_async(cx);
                cx.notify();
            },
        );
    }

    fn set_tiling_link(&mut self, cx: &mut Context<Self>, on: bool) {
        self.tiling_linked = on;
        backend::spawn_work(
            cx,
            move || {
                let arg = if on { "on" } else { "off" };
                let out = std::process::Command::new("redku-output-tiling")
                    .args(["link", arg])
                    .stdin(std::process::Stdio::null())
                    .output();
                match out {
                    Ok(out) if out.status.success() => Ok::<(), String>(()),
                    Ok(out) => {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Err(if err.is_empty() {
                            "Couldn't change the display link.".to_string()
                        } else {
                            err
                        })
                    }
                    Err(err) => Err(err.to_string()),
                }
            },
            |this, cx, result| {
                this.tiling_error = result.err().unwrap_or_default();
                this.refresh_tiling_async(cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    /// OutputTabs row (QML headerExtra): link button + one tab per
    /// output. Linked: only the first tab is live. Unlinked: every
    /// tab is live and edits its own scope.
    fn render_tiling_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !self.per_output() || self.tiling_outputs.len() < 2 {
            return div().into_any();
        }
        let active = self.active_output();
        let mut row = div().flex().flex_row().items_center().gap_2();
        let linked = self.tiling_linked;
        row = row.child(
            div()
                .id("tiling-link")
                .w(px(34.))
                .h(px(34.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(if linked { line_strong() } else { line_c() })
                .on_click(cx.listener(|this, _ev, _w, cx| {
                    let on = !this.tiling_linked;
                    if !on && this.selected_output.is_empty() {
                        this.selected_output =
                            this.tiling_outputs.get(1).cloned().unwrap_or_default();
                    }
                    this.set_tiling_link(cx, on);
                }))
                .child(if linked { "link" } else { "link_off" }),
        );
        for (i, name) in self.tiling_outputs.iter().enumerate() {
            let live = !linked || i == 0;
            let on = if linked { i == 0 } else { active == *name };
            let chip_name = name.clone();
            row = row.child(
                div()
                    .id(("tiling-out", i as u64))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if on { line_strong() } else { line_c() })
                    .bg(if on { accent() } else { rgba(0x00000000) })
                    .opacity(if live { 1.0 } else { 0.4 })
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if on { dark_on_accent() } else { text_c() })
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        if !this.tiling_linked {
                            this.selected_output = chip_name.clone();
                            cx.notify();
                        }
                    }))
                    .child(name.to_uppercase()),
            );
        }
        let mut col = div().flex().flex_col().gap_2().child(row);
        if !self.tiling_error.is_empty() {
            col = col.child(
                div()
                    .text_size(px(12.))
                    .text_color(error_c())
                    .child(self.tiling_error.clone()),
            );
        }
        col.into_any()
    }

    /// Scoped layout row: the unlinked non-main output's own live
    /// layout, written through the tiling helper, not the draft.
    fn scoped_layout_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let output = self.active_output();
        let current = self
            .live_layouts
            .get(&output)
            .cloned()
            .unwrap_or_else(|| get_string(&self.store, "desktop.appearance.layout"));
        let mut chips = div().flex().gap_1();
        for (value, label) in [
            ("dwindle", "Dwindle"),
            ("master", "Master"),
            ("scrolling", "Scrolling"),
        ] {
            let layout = value.to_string();
            let out = output.clone();
            chips = chips.child(seg_chip(
                cx,
                label,
                // seg_chip ids are &'static str locals; leak-free ids per option:
                match value {
                    "dwindle" => "tiling-layout-dwindle",
                    "master" => "tiling-layout-master",
                    _ => "tiling-layout-scrolling",
                },
                current == value,
                move |this, cx| {
                    this.set_tiling_layout(cx, &out, &layout);
                },
            ));
        }
        section_card(
            "TILING",
            vec![labelled_row(
                "Tiling layout",
                &format!("{output}'s own layout, applied live"),
                chips.into_any(),
            )],
        )
    }

    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        for (key, field) in [
            ("desktop.appearance.activeBorder", &self.active_border_field),
            (
                "desktop.appearance.inactiveBorder",
                &self.inactive_border_field,
            ),
        ] {
            let text = field.read(cx).text.clone();
            if let Some(normalized) = normalize_hex(&text) {
                if get_string(&self.store, key) != normalized {
                    path_set(&mut self.store, key, Value::String(normalized));
                }
            }
        }
        pull_provider_fields(self, cx, &self.provider_text_fields.clone());
    }

    fn sync_fields(&mut self, cx: &mut Context<Self>) {
        set_field_text(
            &self.active_border_field,
            cx,
            &get_string(&self.store, "desktop.appearance.activeBorder"),
        );
        set_field_text(
            &self.inactive_border_field,
            cx,
            &get_string(&self.store, "desktop.appearance.inactiveBorder"),
        );
        let fields = self.provider_text_fields.clone();
        sync_provider_fields(self, cx, &fields);
    }

    fn do_preview(&mut self, cx: &mut Context<Self>) {
        self.pull_fields(cx);
        let json = self.store.to_string();
        self.status = match backend::run(&["desktop", "preview", &json]) {
            Ok(_) => "Preview applied live (not saved).".to_string(),
            Err(err) => err,
        };
        cx.notify();
    }

    fn do_save(&mut self, cx: &mut Context<Self>) {
        self.pull_fields(cx);
        let json = self.store.to_string();
        self.status = match backend::run(&["desktop", "save", &json]) {
            Ok(_) => {
                self.committed = self.store.clone();
                "Saved.".to_string()
            }
            Err(err) => err,
        };
        cx.notify();
    }

    fn do_restore(&mut self, cx: &mut Context<Self>) {
        self.status = match backend::run(&["desktop", "restore"]) {
            Ok(_) => {
                let (store, err) = load_store();
                self.store = store;
                self.committed = self.store.clone();
                self.load_error = err;
                self.sync_fields(cx);
                "Restored the saved settings.".to_string()
            }
            Err(err) => err,
        };
        cx.notify();
    }

    fn provider_title(&self) -> String {
        self.providers
            .iter()
            .find(|row| row.get("active").and_then(|v| v.as_bool()) == Some(true))
            .and_then(|row| row.get("name").and_then(|v| v.as_str()))
            .map(cap_first)
            .unwrap_or_else(|| "Window Manager".to_string())
    }

    fn select_switch(&mut self, name: &str, cx: &mut Context<Self>) {
        self.switch_target = Some(name.to_string());
        self.switch_keep = true;
        self.switch_done = false;
        match backend::run_json(&["wm", "preview", name]) {
            Ok(report) => {
                self.switch_report = Some(report);
                self.switch_error = None;
            }
            Err(err) => {
                self.switch_report = None;
                self.switch_error = Some(err);
            }
        }
        cx.notify();
    }

    /// QML CompositorSwitchSheet.confirm: a deployed target that
    /// installs/removes nothing runs in-process; anything that
    /// installs the desktop packages gets a terminal for progress
    /// and the privilege prompt.
    fn confirm_switch(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.switch_target.clone() else {
            return;
        };
        let report = self.switch_report.clone().unwrap_or_else(|| json!({}));
        let reclaim = report.get("reclaim").cloned().unwrap_or_else(|| json!({}));
        let removing =
            !self.switch_keep && reclaim.get("removable").and_then(|v| v.as_bool()) == Some(true);
        let deployed = self
            .providers
            .iter()
            .find(|provider| provider.get("name").and_then(|v| v.as_str()) == Some(name.as_str()))
            .and_then(|provider| provider.get("deployed"))
            .and_then(|v| v.as_bool())
            == Some(true);
        if deployed && !removing {
            self.switch_busy = true;
            cx.notify();
            let failure =
                format!("The switch did not complete. Run redku wm use {name} to see why.");
            backend::spawn_run(
                cx,
                vec![
                    "wm".to_string(),
                    "use".to_string(),
                    name.clone(),
                    "--keep-previous".to_string(),
                ],
                move |this, cx, result| {
                    this.switch_busy = false;
                    match result {
                        Ok(_) => this.switch_done = true,
                        Err(_) => {
                            this.switch_error = Some(failure.clone());
                        }
                    }
                    cx.notify();
                },
            );
            return;
        }
        let flag = if removing {
            "--remove-previous"
        } else {
            "--keep-previous"
        };
        let line = format!(
            "redku wm use {} {}; echo; read -n1 -rsp 'Done. Press any key to close.'; echo",
            shell_quote(&name),
            flag
        );
        let _ = std::process::Command::new("kitty")
            .args(["--class", "redku-wm-switch", "-e", "sh", "-c", &line])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        self.cancel_switch(cx);
    }

    fn log_out_switch(&mut self, _cx: &mut Context<Self>) {
        let _ = std::process::Command::new("redku")
            .args(["wm", "act", "session.exit"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }

    fn cancel_switch(&mut self, cx: &mut Context<Self>) {
        self.switch_target = None;
        self.switch_report = None;
        self.switch_error = None;
        self.switch_keep = true;
        self.switch_done = false;
        cx.notify();
    }

    fn hex_row(
        &self,
        _cx: &mut Context<Self>,
        label: &str,
        desc: &str,
        key: &str,
        field: &Entity<TextField>,
    ) -> gpui::AnyElement {
        let swatch_color = parse_hex_rgb(&get_string(&self.store, key));
        let mut control = div().flex().items_center().gap_2();
        if let Some(rgb) = swatch_color {
            control = control.child(
                div()
                    .w(px(20.))
                    .h(px(20.))
                    .rounded_sm()
                    .border_1()
                    .border_color(line_strong())
                    .bg(rgba((rgb << 8) | 0xff))
                    .child(div().w_full().h_full()),
            );
        }
        control = control.child(div().w(px(150.)).child(field.clone()));
        labelled_row(label, desc, control.into_any())
    }

    fn render_switch_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        for provider in &self.providers {
            let name = provider
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                continue;
            }
            let active = provider.get("active").and_then(|v| v.as_bool()) == Some(true);
            let selectable = provider.get("selectable").and_then(|v| v.as_bool()) == Some(true);
            let installed = provider.get("installed").and_then(|v| v.as_bool()) == Some(true);
            let deployed = provider.get("deployed").and_then(|v| v.as_bool()) == Some(true);
            let reason = provider
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let status_line = if active {
                "RUNNING NOW".to_string()
            } else if selectable {
                if installed {
                    "INSTALLED".to_string()
                } else if deployed {
                    "READY".to_string()
                } else {
                    "NOT INSTALLED".to_string()
                }
            } else if reason.is_empty() {
                "Not available on this system.".to_string()
            } else {
                format!("Not available on this system: {reason}")
            };

            let mut row_div = div()
                .id(("wm-row", hash_key(&name)))
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .px_4()
                .py_3()
                .rounded_md()
                .border_1()
                .border_color(if active { line_strong() } else { line_c() })
                .bg(if active { card_bg() } else { rgba(0x00000000) })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(15.))
                                .text_color(if active || selectable {
                                    text_c()
                                } else {
                                    dim_c()
                                })
                                .child(cap_first(&name)),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_family("monospace")
                                .text_color(dim_c())
                                .child(status_line),
                        ),
                );
            if active {
                row_div = row_div.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(accent())
                        .text_color(dark_on_accent())
                        .text_size(px(11.))
                        .font_weight(FontWeight::BOLD)
                        .child(t("CURRENT")),
                );
            } else if selectable {
                let click_name = name.clone();
                row_div = row_div
                    .cursor_pointer()
                    .text_color(accent())
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.select_switch(&click_name, cx);
                    }))
                    .child(t("REVIEW SWITCH →"));
            }
            rows.push(row_div.into_any());
        }

        if self.providers.is_empty() {
            rows.push(
                div()
                    .text_color(dim_c())
                    .text_size(px(13.))
                    .child(t("No compositors reported by the backend."))
                    .into_any(),
            );
        }

        let section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(dim_c())
                    .child(t("COMPOSITOR")),
            )
            .children(rows);

        section.into_any()
    }

    /// The switch confirmation sheet (QML CompositorSwitchSheet):
    /// a scrim modal over the page; clicking outside cancels.
    fn switch_sheet_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let body: gpui::AnyElement = match &self.switch_report {
            Some(report) => self.render_switch_report(report, cx),
            None => div()
                .text_size(px(13.))
                .text_color(if self.switch_error.is_some() {
                    error_c()
                } else {
                    dim_c()
                })
                .child(
                    self.switch_error
                        .clone()
                        .unwrap_or_else(|| "Reading the switch report…".to_string()),
                )
                .into_any(),
        };
        div()
            .absolute()
            .inset_0()
            .bg(rgba(0x000000a6))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| this.cancel_switch(cx)),
            )
            .child(
                div()
                    .id("wm-switch-sheet")
                    .w(px(560.))
                    .max_h(px(640.))
                    .flex()
                    .flex_col()
                    .rounded_md()
                    .bg(card_bg())
                    .border_1()
                    .border_color(line_c())
                    .overflow_y_scroll()
                    .track_scroll(&self.switch_scroll)
                    .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                        cx.stop_propagation()
                    })
                    .child(body),
            )
            .into_any()
    }

    fn render_switch_report(&self, report: &Value, cx: &mut Context<Self>) -> gpui::AnyElement {
        let target = self.switch_target.clone().unwrap_or_default();
        let target_title = cap_first(&target);
        let active_name = report
            .get("active")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let package = report
            .get("package")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let exact = report.get("exact").and_then(|v| v.as_bool()) == Some(true);
        let selectable = report.get("selectable").and_then(|v| v.as_bool()) == Some(true);
        let keybind_count = report
            .get("keybindCount")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        let mut body = div().flex().flex_col().gap_2().px_4().py_3();
        body = body.child(
            div()
                .text_size(px(15.))
                .font_weight(FontWeight::BOLD)
                .text_color(text_c())
                .child(format!("Switch to {target_title}")),
        );

        if self.switch_done {
            body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
                "The switch to {target_title} has started and takes effect at \
                             your next login. Log out, then pick it at the greeter."
            )));
            return body
                .rounded_md()
                .border_1()
                .border_color(line_c())
                .bg(card_bg())
                .into_any();
        }

        body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
            "Every desktop.* setting carries over; {target_title} honours what it can."
        )));
        if keybind_count > 0 {
            body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
                "{keybind_count} keybinds carry over unchanged (compositor-neutral)."
            )));
        }
        if !active_name.is_empty() && active_name != target {
            body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
                "Your wm.{active_name}.* settings stay in the store and return if \
                         you switch back. The previous compositor is kept installed."
            )));
        }

        body = body.child(
            div()
                .pt_2()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(dim_c())
                .child(format!("UNAVAILABLE ON {}", target_title.to_uppercase())),
        );
        if !exact {
            body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
                "Install {package} to see the exact list of unavailable settings."
            )));
        } else {
            let unhonored = report
                .get("unhonored")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if unhonored.is_empty() {
                body = body.child(div().text_size(px(13.)).text_color(dim_c()).child(format!(
                    "None. {target_title} honours every current setting."
                )));
            }
            for entry in &unhonored {
                let key = entry.get("key").and_then(|v| v.as_str()).unwrap_or("");
                let reason = entry.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                body = body.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().text_color(faint_c()).child(t("–")))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .font_family("monospace")
                                        .text_color(text_c())
                                        .child(key.to_string()),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(dim_c())
                                        .child(reason.to_string()),
                                ),
                        ),
                );
            }
        }

        if !active_name.is_empty() && active_name != target {
            let reclaim = report.get("reclaim").cloned().unwrap_or_else(|| json!({}));
            let removable = reclaim.get("removable").and_then(|v| v.as_bool()) == Some(true);
            let count = reclaim.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
            let size = human_size(reclaim.get("size").and_then(|v| v.as_i64()).unwrap_or(0) as f64);
            body = body.child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(dim_c())
                    .child(format!("LEAVING {}", active_name.to_uppercase())),
            );
            if removable {
                let keep = self.switch_keep;
                let seg = div()
                    .flex()
                    .gap_1()
                    .child(seg_chip(cx, "wm-switch-keep", "Keep", keep, |this, cx| {
                        this.switch_keep = true;
                        cx.notify();
                    }))
                    .child(seg_chip(
                        cx,
                        "wm-switch-remove",
                        "Remove",
                        !keep,
                        |this, cx| {
                            this.switch_keep = false;
                            cx.notify();
                        },
                    ));
                body = body.child(seg);
                body = body.child(
                    div()
                        .text_size(px(13.))
                        .text_color(dim_c())
                        .child(if keep {
                            format!(
                                "Keep {} installed: switch back with no download, at the cost of {} packages ({}) staying on disk.",
                                cap_first(&active_name),
                                count,
                                size
                            )
                        } else {
                            format!(
                                "Remove {}: frees {} packages ({}) and drops its session entry; switching back later reinstalls them.",
                                cap_first(&active_name),
                                count,
                                size
                            )
                        }),
                );
                body = body.child(
                    div()
                        .text_size(px(12.))
                        .text_color(faint_c())
                        .child(format!(
                            "Either way your wm.{active_name}.* settings and its config files stay put, so a switch back restores them."
                        )),
                );
            } else {
                body = body.child(
                    div()
                        .text_size(px(13.))
                        .text_color(dim_c())
                        .child(format!(
                            "Nothing to remove: none of {}'s packages are installed to reclaim here, so both compositors stay available and switching back costs nothing.",
                            cap_first(&active_name)
                        )),
                );
            }
        }

        if !selectable {
            body = body.child(div().text_size(px(13.)).text_color(error_c()).child(
                "The desktop packages are not available on this system, so this \
                         switch cannot be started here.",
            ));
        }

        let mut actions = div().flex().gap_3().pt_2().justify_between();
        if self.switch_done {
            actions = actions.child(action_button(
                cx,
                "LATER",
                "wm-switch-cancel",
                false,
                Self::cancel_switch,
            ));
            actions = actions.child(action_button(
                cx,
                "LOG OUT NOW",
                "wm-switch-logout",
                true,
                Self::log_out_switch,
            ));
        } else {
            actions = actions.child(action_button(
                cx,
                "CANCEL",
                "wm-switch-cancel",
                false,
                Self::cancel_switch,
            ));
            if selectable {
                let label = if self.switch_busy {
                    "SWITCHING…".to_string()
                } else {
                    format!("SWITCH TO {}", target_title.to_uppercase())
                };
                actions = actions.child(action_button(
                    cx,
                    &label,
                    "wm-switch-confirm",
                    true,
                    Self::confirm_switch,
                ));
            }
        }
        body = body.child(actions);

        body.rounded_md()
            .border_1()
            .border_color(line_c())
            .bg(card_bg())
            .into_any()
    }

    fn render_action_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let dirty = self.store != self.committed;
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(line_c())
            .child(action_button(
                cx,
                "Preview",
                "wm-preview",
                false,
                Self::do_preview,
            ))
            .child(action_button(cx, "Save", "wm-save", true, Self::do_save))
            .child(action_button(
                cx,
                "Restore",
                "wm-restore",
                false,
                Self::do_restore,
            ))
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .child(self.status.clone()),
            )
            .when(dirty, |bar| {
                bar.child(
                    div()
                        .text_size(px(12.))
                        .text_color(accent())
                        .child(t("● unsaved")),
                )
            })
            .into_any()
    }
}

impl Render for WindowManagerPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.pull_fields(cx);

        let title = self.provider_title();
        let mut content = div().flex().flex_col().gap_5().px_6().pb_6();

        if let Some(err) = &self.load_error {
            content = content.child(
                div()
                    .text_size(px(13.))
                    .text_color(error_c())
                    .child(format!("Couldn't load settings: {err}")),
            );
        }

        if self.scoped_view() {
            content = content.child(self.scoped_layout_card(cx));
        } else {
            content = content.child(section_card(
                "TILING & SHAPE",
                vec![
                    labelled_row(
                        "Tiling layout",
                        "Binary splits, master and stack, or a scrolling strip",
                        segmented_control(
                            cx,
                            &self.store,
                            "desktop.appearance.layout",
                            &[
                                ("dwindle".to_string(), "Dwindle".to_string()),
                                ("master".to_string(), "Master".to_string()),
                                ("scrolling".to_string(), "Scrolling".to_string()),
                            ],
                        ),
                    ),
                    labelled_row(
                        "Inner (between windows)",
                        "Space between neighbouring tiled windows",
                        stepper_control(
                            cx,
                            &self.store,
                            "desktop.appearance.gapsIn",
                            0.0,
                            40.0,
                            1.0,
                            0,
                            "px",
                        ),
                    ),
                    labelled_row(
                        "Outer (screen edge)",
                        "Space between windows and the screen edge",
                        stepper_control(
                            cx,
                            &self.store,
                            "desktop.appearance.gapsOut",
                            0.0,
                            60.0,
                            1.0,
                            0,
                            "px",
                        ),
                    ),
                    labelled_row(
                        "Corner radius",
                        "How rounded window corners are, 0 keeps them square",
                        stepper_control(
                            cx,
                            &self.store,
                            "desktop.appearance.rounding",
                            0.0,
                            30.0,
                            1.0,
                            0,
                            "px",
                        ),
                    ),
                ],
            ));

            content = content.child(section_card(
                "OPACITY & BEHAVIOUR",
                vec![
                    labelled_row(
                        "Active opacity",
                        "Solidity of the focused window; under 100% shows through",
                        slider_control(
                            cx,
                            &self.store,
                            "desktop.appearance.activeOpacity",
                            0.4,
                            1.0,
                            true,
                        ),
                    ),
                    labelled_row(
                        "Inactive opacity",
                        "How solid unfocused windows are drawn",
                        slider_control(
                            cx,
                            &self.store,
                            "desktop.appearance.inactiveOpacity",
                            0.4,
                            1.0,
                            true,
                        ),
                    ),
                    labelled_row(
                        "Dim inactive windows",
                        "Darkens every window except the focused one",
                        switch_control(cx, &self.store, "desktop.appearance.dimInactive"),
                    ),
                    labelled_row(
                        "Drag to resize at window edges",
                        "Grab a window's edge with the mouse to resize it",
                        switch_control(cx, &self.store, "desktop.appearance.resizeOnBorder"),
                    ),
                    labelled_row(
                        "Snap floating windows",
                        "Floating windows stick to edges and other windows",
                        switch_control(cx, &self.store, "desktop.appearance.snapEnabled"),
                    ),
                ],
            ));

            content = content.child(section_card(
                "LOOK",
                vec![
                    labelled_row(
                        "Blur",
                        "Frosted-glass blur behind translucent windows and the shell",
                        switch_control(cx, &self.store, "desktop.appearance.blurEnabled"),
                    ),
                    labelled_row(
                        "Window shadows",
                        "A soft drop shadow under every window",
                        switch_control(cx, &self.store, "desktop.appearance.shadowEnabled"),
                    ),
                ],
            ));

            content = content.child(section_card(
                "BORDERS",
                vec![
                    labelled_row(
                        "Border thickness",
                        "Width of the frame around every window, 0 removes it",
                        stepper_control(
                            cx,
                            &self.store,
                            "desktop.appearance.borderSize",
                            0.0,
                            12.0,
                            1.0,
                            0,
                            "px",
                        ),
                    ),
                    self.hex_row(
                        cx,
                        "Active border",
                        "Colour of the frame around the window you are using (#rrggbb)",
                        "desktop.appearance.activeBorder",
                        &self.active_border_field,
                    ),
                    self.hex_row(
                        cx,
                        "Inactive border",
                        "Colour of the frame around windows you are not using (#rrggbb)",
                        "desktop.appearance.inactiveBorder",
                        &self.inactive_border_field,
                    ),
                ],
            ));

            let provider_fields = self.provider_text_fields.clone();
            for section in grouped_provider_sections(
                cx,
                &self.store,
                &self.schema_rows.clone(),
                &provider_fields,
                &Gate {
                    caps: &self.caps,
                    dead_keys: &self.dead_keys,
                    host_caps: &self.host_caps,
                    advanced: true,
                },
            ) {
                content = content.child(section);
            }

            content = content.child(self.render_switch_section(cx));
        }

        content = content.child(self.render_tiling_row(cx));

        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(text_c())
            .child(
                div()
                    .px_6()
                    .pt_6()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(dim_c())
                            .child(t("DESKTOP · COMPOSITOR")),
                    )
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_c())
                            .child(title),
                    )
                    .child(div().text_size(px(13.)).text_color(dim_c()).child(t(
                        "How windows look and behave here. Save applies changes now.",
                    ))),
            )
            .child(
                div()
                    .id("wm-page-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            .child(self.render_action_bar(cx));
        if self.switch_target.is_some() {
            root = root.child(self.switch_sheet_overlay(cx));
        }
        root
    }
}

// --- AnimationsPage ---------------------------------------------------------

const FEELS: &[(&str, [f64; 4])] = &[
    ("Linear", [0.0, 0.0, 1.0, 1.0]),
    ("Gentle", [0.45, 0.0, 0.25, 1.0]),
    ("Smooth", [0.25, 0.1, 0.25, 1.0]),
    ("Snappy", [0.3, 0.0, 0.1, 1.0]),
    ("Bouncy", [0.34, 1.5, 0.64, 1.0]),
];

const ANIM_PRESET_IDS: &str =
    "redku, dusky, bounce, fade, fast, mechanical, minimal, air, slowmotion, \
     exaggerated, hallucination, rage, disable";

fn anim_array(root: &Value, key: &str) -> Vec<Value> {
    path_get(root, key)
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

fn draft_curves(store: &Value) -> Vec<Value> {
    anim_array(store, "wm.hyprland.anim.curves")
}

fn draft_items(store: &Value) -> Vec<Value> {
    anim_array(store, "wm.hyprland.anim.items")
}

fn default_curves(defaults: &Value) -> Vec<Value> {
    anim_array(defaults, "wm.hyprland.anim.curves")
}

fn default_items(defaults: &Value) -> Vec<Value> {
    anim_array(defaults, "wm.hyprland.anim.items")
}

fn curve_names(draft: &[Value], defaults: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for curve in defaults.iter().chain(draft.iter()) {
        if let Some(name) = curve.get("name").and_then(|v| v.as_str()) {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

fn find_by_attr<'a>(list: &'a [Value], attr: &str, wanted: &str) -> Option<&'a Value> {
    list.iter()
        .find(|entry| entry.get(attr).and_then(|v| v.as_str()) == Some(wanted))
}

fn effective_curve(draft: &[Value], defaults: &[Value], name: &str) -> [f64; 4] {
    let source = find_by_attr(draft, "name", name).or_else(|| find_by_attr(defaults, "name", name));
    match source {
        Some(curve) => [
            curve.get("x0").and_then(|v| v.as_f64()).unwrap_or(0.25),
            curve.get("y0").and_then(|v| v.as_f64()).unwrap_or(0.1),
            curve.get("x1").and_then(|v| v.as_f64()).unwrap_or(0.25),
            curve.get("y1").and_then(|v| v.as_f64()).unwrap_or(1.0),
        ],
        None => [0.25, 0.1, 0.25, 1.0],
    }
}

fn upsert_curve(store: &mut Value, name: &str, coords: [f64; 4]) {
    if name.is_empty() {
        return;
    }
    let mut curves = draft_curves(store);
    let entry = serde_json::json!({
        "name": name,
        "x0": coords[0],
        "y0": coords[1],
        "x1": coords[2],
        "y1": coords[3],
    });
    match curves
        .iter_mut()
        .find(|c| c.get("name").and_then(|v| v.as_str()) == Some(name))
    {
        Some(existing) => *existing = entry,
        None => curves.push(entry),
    }
    path_set(store, "wm.hyprland.anim.curves", Value::Array(curves));
}

fn remove_curve_override(store: &mut Value, name: &str) {
    let curves: Vec<Value> = draft_curves(store)
        .into_iter()
        .filter(|c| c.get("name").and_then(|v| v.as_str()) != Some(name))
        .collect();
    path_set(store, "wm.hyprland.anim.curves", Value::Array(curves));
}

fn leaves(draft: &[Value], defaults: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in defaults.iter().chain(draft.iter()) {
        if let Some(leaf) = item.get("leaf").and_then(|v| v.as_str()) {
            if !out.iter().any(|l| l == leaf) {
                out.push(leaf.to_string());
            }
        }
    }
    out
}

fn effective_item(draft: &[Value], defaults: &[Value], leaf: &str) -> Value {
    let source = find_by_attr(draft, "leaf", leaf).or_else(|| find_by_attr(defaults, "leaf", leaf));
    let field = |key: &str| source.and_then(|item| item.get(key)).cloned();
    serde_json::json!({
        "leaf": leaf,
        "enabled": field("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
        "speed": field("speed").and_then(|v| v.as_f64()).unwrap_or(1.0),
        "bezier": field("bezier").map(|v| fmt_value(&v)).unwrap_or_default(),
        "style": field("style").map(|v| fmt_value(&v)).unwrap_or_default(),
    })
}

/// The draft anim items with one leaf's override dropped, so the row
/// falls back to the (re-probed) preset baseline instead of pinning
/// the probed values as a new entry.
fn with_item_removed(items: &[Value], leaf: &str) -> Vec<Value> {
    items
        .iter()
        .filter(|i| i.get("leaf").and_then(|v| v.as_str()) != Some(leaf))
        .cloned()
        .collect()
}

fn item_overridden(items: &[Value], leaf: &str) -> bool {
    find_by_attr(items, "leaf", leaf).is_some()
}

fn window_leaves(draft: &[Value], defaults: &[Value]) -> Vec<String> {
    leaves(draft, defaults)
        .into_iter()
        .filter(|leaf| leaf.starts_with("windows"))
        .collect()
}

fn curve_on_window_items(draft: &[Value], defaults: &[Value], curve: &str) -> bool {
    window_leaves(draft, defaults)
        .iter()
        .all(|leaf| effective_item(draft, defaults, leaf)["bezier"].as_str() == Some(curve))
}

/// One draft write setting `curve` on every window animation; each
/// row keeps its speed, style and switch.
fn items_with_curve_applied(
    items: &[Value],
    draft: &[Value],
    defaults: &[Value],
    curve: &str,
) -> Vec<Value> {
    let mut out = items.to_vec();
    for leaf in window_leaves(draft, defaults) {
        let cur = effective_item(draft, defaults, &leaf);
        let next = json!({
            "leaf": leaf,
            "enabled": cur["enabled"],
            "speed": cur["speed"],
            "bezier": curve,
            "style": cur["style"],
        });
        match out
            .iter_mut()
            .find(|i| i.get("leaf").and_then(|v| v.as_str()) == Some(leaf.as_str()))
        {
            Some(existing) => *existing = next,
            None => out.push(next),
        }
    }
    out
}

fn upsert_item(store: &mut Value, leaf: &str, mut entry: Value) {
    if let Some(obj) = entry.as_object_mut() {
        obj.insert("leaf".to_string(), Value::String(leaf.to_string()));
    }
    let mut items = draft_items(store);
    match items
        .iter_mut()
        .find(|i| i.get("leaf").and_then(|v| v.as_str()) == Some(leaf))
    {
        Some(existing) => *existing = entry,
        None => items.push(entry),
    }
    path_set(store, "wm.hyprland.anim.items", Value::Array(items));
}

fn style_options_for(leaf: &str) -> Vec<(String, String)> {
    let owned = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, label)| (k.to_string(), label.to_string()))
            .collect()
    };
    if leaf.starts_with("windows") {
        owned(&[
            ("", "Default"),
            ("slide", "Slide"),
            ("popin 80%", "Pop in"),
            ("gnomed", "Gnomed"),
        ])
    } else if leaf.starts_with("workspaces") || leaf.starts_with("specialWorkspace") {
        owned(&[
            ("", "Default"),
            ("slide", "Slide"),
            ("slidevert", "Slide vertical"),
            ("fade", "Fade"),
            ("slidefade", "Slide + fade"),
            ("slidefadevert", "Slide + fade vertical"),
        ])
    } else if leaf.starts_with("layers") {
        owned(&[
            ("", "Default"),
            ("slide", "Slide"),
            ("popin 90%", "Pop in"),
            ("fade", "Fade"),
        ])
    } else {
        Vec::new()
    }
}

fn cycle_option(options: &[String], current: &str, delta: i32) -> String {
    if options.is_empty() {
        return current.to_string();
    }
    let idx = options.iter().position(|o| o == current).unwrap_or(0) as i32;
    let next = (idx + delta).rem_euclid(options.len() as i32) as usize;
    options[next].clone()
}

fn parse_coord(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse::<f64>().ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookField {
    Reduce,
    Glass,
    Shadows,
}

pub struct AnimationsPage {
    store: Value,
    committed: Value,
    load_error: Option<String>,
    status: String,
    scroll: ScrollHandle,
    active_drag: Option<String>,
    defaults: Value,
    has_hypr_anims: bool,
    schema_rows: Vec<Value>,
    provider_text_fields: Vec<(String, Entity<TextField>, bool)>,
    selected_curve: String,
    curve_fields: [Entity<TextField>; 4],
    preset_field: Entity<TextField>,
    preset_current: String,
    preview_busy: bool,
    last_previewed: Option<String>,
    caps: Value,
    dead_keys: Vec<String>,
    host_caps: Value,
    motion_reduce: bool,
    motion_scale: f64,
    effects_glass: bool,
    effects_shadows: bool,
    motion_error: Option<String>,
}

impl PageStore for AnimationsPage {
    fn draft(&self) -> &Value {
        &self.store
    }
    fn draft_mut(&mut self) -> &mut Value {
        &mut self.store
    }
    fn active_drag(&self) -> Option<&str> {
        self.active_drag.as_deref()
    }
    fn set_active_drag(&mut self, key: Option<String>) {
        self.active_drag = key;
    }
    fn preview_busy(&self) -> bool {
        self.preview_busy
    }
    fn set_preview_busy(&mut self, busy: bool) {
        self.preview_busy = busy;
    }
    fn last_previewed(&self) -> Option<&String> {
        self.last_previewed.as_ref()
    }
    fn set_last_previewed(&mut self, json: Option<String>) {
        self.last_previewed = json;
    }
    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        AnimationsPage::pull_fields(self, cx);
    }
}

impl AnimationsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (store, load_error) = load_store();
        let committed = store.clone();

        let defaults = backend::run_json(&["desktop", "defaults"])
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new()));
        let has_hypr_anims = path_get(&defaults, "wm.hyprland.anim").is_some_and(|v| v.is_object());

        let preset_current = backend::run_json(&["desktop", "anim-preset"])
            .ok()
            .and_then(|doc| {
                doc.get("preset")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "redku".to_string());

        let names = curve_names(&draft_curves(&store), &default_curves(&defaults));
        let selected_curve = names.first().cloned().unwrap_or_default();
        let coords = effective_curve(
            &draft_curves(&store),
            &default_curves(&defaults),
            &selected_curve,
        );
        let placeholders = ["0.25", "0.10", "0.25", "1.00"];
        let curve_fields: [Entity<TextField>; 4] = std::array::from_fn(|i| {
            make_text_field(cx, &format!("{:.2}", coords[i]), placeholders[i])
        });

        let preset_field = make_text_field(cx, &preset_current, "e.g. redku");

        let all_rows = backend::run_json(&["desktop", "schema"])
            .and_then(|value| {
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| "desktop schema did not return a row list".to_string())
            })
            .unwrap_or_default();
        let schema_rows: Vec<Value> = if has_hypr_anims {
            Vec::new()
        } else {
            schema_rows_for(&all_rows, "animations")
                .into_iter()
                .filter(|row| {
                    let key = row.get("key").and_then(|v| v.as_str()).unwrap_or("");
                    let ctl = row.get("ctl").and_then(|v| v.as_str()).unwrap_or("");
                    !key.contains('[') && ctl != "action" && ctl != "list"
                })
                .collect()
        };

        let mut provider_text_fields: Vec<(String, Entity<TextField>, bool)> = Vec::new();
        for row in &schema_rows {
            let ctl = row.get("ctl").and_then(|v| v.as_str()).unwrap_or("");
            if ctl == "text" || ctl == "color" || (ctl == "pick" && seg_options(row).is_empty()) {
                let key = row
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if key.is_empty() || key.contains('[') {
                    continue;
                }
                let placeholder = row
                    .get("eg")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let initial = get_string(&store, &key);
                let field = make_text_field(cx, &initial, &placeholder);
                provider_text_fields.push((key, field, ctl == "color"));
            }
        }

        let (caps, dead_keys) = load_gate_snapshot();
        let host_caps = load_host_caps();
        let (motion_reduce, motion_scale, effects_glass, effects_shadows) = load_shell_look();
        let store_json = store.to_string();
        let page = AnimationsPage {
            store,
            committed,
            load_error,
            status: String::new(),
            scroll: ScrollHandle::new(),
            active_drag: None,
            defaults,
            has_hypr_anims,
            schema_rows,
            provider_text_fields,
            selected_curve,
            curve_fields,
            preset_field,
            preset_current,
            preview_busy: false,
            last_previewed: Some(store_json),
            caps,
            dead_keys,
            host_caps,
            motion_reduce,
            motion_scale,
            effects_glass,
            effects_shadows,
            motion_error: None,
        };
        crate::live::poll_ticks_gated(
            cx,
            std::time::Duration::from_millis(140),
            "animations",
            |this, cx| {
                this.tick_preview(cx);
            },
        );
        crate::live::subscribe_topic(cx, "settings", "animations", |this, cx, frame| {
            let (caps, dead_keys) = caps_from_frame(&frame);
            this.caps = caps;
            this.dead_keys = dead_keys;
            if frame.pointer("/theme/motion").is_some() || frame.pointer("/theme/effects").is_some()
            {
                let (reduce, scale, glass, shadows) = shell_look_from(&frame);
                this.motion_reduce = reduce;
                this.motion_scale = scale;
                this.effects_glass = glass;
                this.effects_shadows = shadows;
            }
            cx.notify();
        });

        page
    }

    /// One `settings.patch` round trip for the shell-motion card;
    /// false (and the error text kept) when the daemon refuses.
    fn patch_look(&mut self, path: &str, value: Value) -> bool {
        match backend::daemon_call(
            "settings.patch",
            Some(&json!({"path": path, "value": value})),
        ) {
            Ok(_) => {
                self.motion_error = None;
                true
            }
            Err(err) => {
                self.motion_error = Some(err);
                false
            }
        }
    }

    fn look_switch(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        on: bool,
        path: &'static str,
        field: LookField,
    ) -> gpui::AnyElement {
        let knob_left = if on { 23.0 } else { 3.0 };
        div()
            .id(id)
            .relative()
            .w(px(44.))
            .h(px(24.))
            .rounded_full()
            .cursor_pointer()
            .bg(if on { accent() } else { track_off() })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let next = !on;
                if this.patch_look(path, json!(next)) {
                    match field {
                        LookField::Reduce => this.motion_reduce = next,
                        LookField::Glass => this.effects_glass = next,
                        LookField::Shadows => this.effects_shadows = next,
                    }
                }
                cx.notify();
            }))
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(knob_left))
                    .w(px(18.))
                    .h(px(18.))
                    .rounded_full()
                    .bg(text_c()),
            )
            .into_any()
    }

    fn step_motion_scale(&mut self, cx: &mut Context<Self>, delta: f64) {
        let next = (self.motion_scale + delta).clamp(0.25, 3.0);
        let next = (next * 100.0).round() / 100.0;
        if (next - self.motion_scale).abs() < f64::EPSILON {
            return;
        }
        if self.patch_look("theme.motion.scale", json!(next)) {
            self.motion_scale = next;
        }
        cx.notify();
    }

    fn pull_fields(&mut self, cx: &mut Context<Self>) {
        self.pull_curve_fields(cx);
        let fields = self.provider_text_fields.clone();
        pull_provider_fields(self, cx, &fields);
    }

    fn pull_curve_fields(&mut self, cx: &mut Context<Self>) {
        if self.selected_curve.is_empty() {
            return;
        }
        let texts: Vec<String> = self
            .curve_fields
            .iter()
            .map(|field| field.read(cx).text.clone())
            .collect();
        let mut coords = [0.0; 4];
        for (i, text) in texts.iter().enumerate() {
            let Some(value) = parse_coord(text) else {
                return;
            };
            coords[i] = if i % 2 == 0 {
                value.clamp(0.0, 1.0)
            } else {
                value.clamp(-1.0, 2.0)
            };
        }
        let current = effective_curve(
            &draft_curves(&self.store),
            &default_curves(&self.defaults),
            &self.selected_curve,
        );
        let changed = coords
            .iter()
            .zip(current.iter())
            .any(|(a, b)| (a - b).abs() > 1e-9);
        if changed {
            let name = self.selected_curve.clone();
            upsert_curve(&mut self.store, &name, coords);
        }
    }

    fn sync_curve_fields(&mut self, cx: &mut Context<Self>) {
        let coords = effective_curve(
            &draft_curves(&self.store),
            &default_curves(&self.defaults),
            &self.selected_curve,
        );
        for (i, field) in self.curve_fields.iter().enumerate() {
            set_field_text(field, cx, &format!("{:.2}", coords[i]));
        }
    }

    fn select_curve(&mut self, name: &str, cx: &mut Context<Self>) {
        self.pull_curve_fields(cx);
        self.selected_curve = name.to_string();
        self.sync_curve_fields(cx);
        cx.notify();
    }

    fn add_curve(&mut self, cx: &mut Context<Self>) {
        self.pull_curve_fields(cx);
        let names = curve_names(&draft_curves(&self.store), &default_curves(&self.defaults));
        let mut name = "custom".to_string();
        let mut n = 1;
        while names.contains(&name) {
            name = format!("custom{n}");
            n += 1;
        }
        upsert_curve(&mut self.store, &name, [0.25, 0.1, 0.25, 1.0]);
        self.selected_curve = name;
        self.sync_curve_fields(cx);
        cx.notify();
    }

    fn delete_curve(&mut self, cx: &mut Context<Self>) {
        if self.selected_curve.is_empty() {
            return;
        }
        let name = self.selected_curve.clone();
        remove_curve_override(&mut self.store, &name);
        let names = curve_names(&draft_curves(&self.store), &default_curves(&self.defaults));
        self.selected_curve = names.first().cloned().unwrap_or_default();
        self.sync_curve_fields(cx);
        cx.notify();
    }

    fn apply_feel(&mut self, coords: [f64; 4], cx: &mut Context<Self>) {
        if self.selected_curve.is_empty() {
            return;
        }
        let name = self.selected_curve.clone();
        upsert_curve(&mut self.store, &name, coords);
        self.sync_curve_fields(cx);
        cx.notify();
    }

    fn edit_item(&mut self, leaf: &str, field: &str, value: Value, cx: &mut Context<Self>) {
        let mut entry = effective_item(
            &draft_items(&self.store),
            &default_items(&self.defaults),
            leaf,
        );
        if let Some(obj) = entry.as_object_mut() {
            obj.insert(field.to_string(), value);
        }
        upsert_item(&mut self.store, leaf, entry);
        cx.notify();
    }

    fn do_preview(&mut self, cx: &mut Context<Self>) {
        self.pull_fields(cx);
        let json = self.store.to_string();
        self.status = match backend::run(&["desktop", "preview", &json]) {
            Ok(_) => "Preview applied live (not saved).".to_string(),
            Err(err) => err,
        };
        cx.notify();
    }

    fn do_save(&mut self, cx: &mut Context<Self>) {
        self.pull_fields(cx);
        let json = self.store.to_string();
        self.status = match backend::run(&["desktop", "save", &json]) {
            Ok(_) => {
                self.committed = self.store.clone();
                self.refresh_defaults();
                "Saved.".to_string()
            }
            Err(err) => err,
        };
        cx.notify();
    }

    fn do_restore(&mut self, cx: &mut Context<Self>) {
        self.status = match backend::run(&["desktop", "restore"]) {
            Ok(_) => {
                let (store, err) = load_store();
                self.store = store;
                self.committed = self.store.clone();
                self.load_error = err;
                self.sync_curve_fields(cx);
                let fields = self.provider_text_fields.clone();
                sync_provider_fields(self, cx, &fields);
                "Restored the saved settings.".to_string()
            }
            Err(err) => err,
        };
        cx.notify();
    }

    /// Re-probes the compositor defaults: inherited animation rows
    /// follow the preset that is running now, not the one at open.
    fn refresh_defaults(&mut self) {
        if let Ok(defaults) = backend::run_json(&["desktop", "defaults"]) {
            self.defaults = defaults;
        }
    }

    fn reset_item(&mut self, leaf: &str, cx: &mut Context<Self>) {
        let items = with_item_removed(&draft_items(&self.store), leaf);
        path_set(
            &mut self.store,
            "wm.hyprland.anim.items",
            Value::Array(items),
        );
        cx.notify();
    }

    fn reset_all_items(&mut self, cx: &mut Context<Self>) {
        path_set(
            &mut self.store,
            "wm.hyprland.anim.items",
            Value::Array(Vec::new()),
        );
        cx.notify();
    }

    fn apply_curve_to_windows(&mut self, cx: &mut Context<Self>) {
        if self.selected_curve.is_empty() {
            return;
        }
        let items = items_with_curve_applied(
            &draft_items(&self.store),
            &draft_items(&self.store),
            &default_items(&self.defaults),
            &self.selected_curve.clone(),
        );
        path_set(
            &mut self.store,
            "wm.hyprland.anim.items",
            Value::Array(items),
        );
        cx.notify();
    }

    fn do_set_preset(&mut self, cx: &mut Context<Self>) {
        let name = self.preset_field.read(cx).text.trim().to_string();
        if name.is_empty() {
            self.status = "Type a preset name first.".to_string();
            cx.notify();
            return;
        }
        if name == self.preset_current {
            return;
        }
        self.status = match backend::run(&["desktop", "anim-preset", &name]) {
            Ok(_) => {
                self.preset_current = name.clone();
                self.refresh_defaults();
                format!("Animation preset '{name}' applied.")
            }
            Err(err) => {
                if let Some(current) = backend::run_json(&["desktop", "anim-preset"])
                    .ok()
                    .and_then(|doc| {
                        doc.get("preset")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                    })
                {
                    self.preset_current = current;
                }
                err
            }
        };
        cx.notify();
    }

    fn small_button(
        &self,
        cx: &mut Context<Self>,
        label: &str,
        id_hash: u64,
        id_prefix: &'static str,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        div()
            .id((id_prefix, id_hash))
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(line_c())
            .cursor_pointer()
            .text_color(text_c())
            .text_size(px(12.))
            .font_weight(FontWeight::BOLD)
            .on_click(cx.listener(move |this, _event, _window, cx| on_click(this, cx)))
            .child(label.to_string())
            .into_any()
    }

    fn render_curve_workshop(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let names = curve_names(&draft_curves(&self.store), &default_curves(&self.defaults));
        let coords = effective_curve(
            &draft_curves(&self.store),
            &default_curves(&self.defaults),
            &self.selected_curve,
        );
        let is_custom = !self.selected_curve.is_empty()
            && !default_curves(&self.defaults).iter().any(|c| {
                c.get("name").and_then(|v| v.as_str()) == Some(self.selected_curve.as_str())
            });

        let mut chips = div().flex().flex_wrap().gap_2().px_4().pt_3();
        for name in &names {
            let selected = *name == self.selected_curve;
            let click_name = name.clone();
            chips = chips.child(
                div()
                    .id(("curve-chip", hash_key(name)))
                    .px_3()
                    .py_1()
                    .rounded_full()
                    .border_1()
                    .border_color(if selected { accent() } else { line_c() })
                    .cursor_pointer()
                    .bg(if selected { accent() } else { card_bg() })
                    .text_color(if selected { dark_on_accent() } else { dim_c() })
                    .text_size(px(12.))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.select_curve(&click_name, cx);
                    }))
                    .child(name.clone()),
            );
        }
        if names.is_empty() {
            chips = chips.child(
                div()
                    .text_size(px(12.))
                    .text_color(faint_c())
                    .child(t("no curves reported")),
            );
        }

        let mut feels = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .pt_3()
            .child(
                div()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(faint_c())
                    .child(t("FEEL")),
            );
        for (label, feel_coords) in FEELS {
            let active = (coords[0] - feel_coords[0]).abs() < 0.03
                && (coords[1] - feel_coords[1]).abs() < 0.03
                && (coords[2] - feel_coords[2]).abs() < 0.03
                && (coords[3] - feel_coords[3]).abs() < 0.03;
            let feel = *feel_coords;
            feels = feels.child(
                div()
                    .id(("feel-chip", hash_key(label)))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if active { accent() } else { line_c() })
                    .cursor_pointer()
                    .bg(if active { accent() } else { card_bg() })
                    .text_color(if active { dark_on_accent() } else { dim_c() })
                    .text_size(px(12.))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.apply_feel(feel, cx);
                    }))
                    .child(label.to_string()),
            );
        }

        let field_labels = ["x0", "y0", "x1", "y1"];
        let mut fields_row = div().flex().gap_3().px_4().pt_3();
        for (i, label) in field_labels.iter().enumerate() {
            fields_row = fields_row.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(faint_c())
                            .child(label.to_string()),
                    )
                    .child(div().w(px(76.)).child(self.curve_fields[i].clone())),
            );
        }

        div()
            .flex()
            .flex_col()
            .child(chips)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .px_4()
                    .pt_2()
                    .child(
                        self.small_button(cx, "NEW", 1, "curve-new", |this, cx| this.add_curve(cx)),
                    )
                    .child(
                        if !self.selected_curve.is_empty()
                            && !curve_on_window_items(
                                &draft_items(&self.store),
                                &default_items(&self.defaults),
                                &self.selected_curve,
                            )
                        {
                            self.small_button(
                                cx,
                                "APPLY TO WINDOWS",
                                3,
                                "curve-apply",
                                |this, cx| this.apply_curve_to_windows(cx),
                            )
                        } else {
                            div().into_any()
                        },
                    )
                    .child(self.small_button(
                        cx,
                        if is_custom { "DELETE" } else { "RESET" },
                        2,
                        "curve-del",
                        |this, cx| this.delete_curve(cx),
                    )),
            )
            .child(feels)
            .child(fields_row)
            .child(
                div()
                    .px_4()
                    .pb_4()
                    .pt_1()
                    .text_size(px(12.))
                    .text_color(faint_c())
                    .child(format!(
                        "P1 ({:.2}, {:.2}) · P2 ({:.2}, {:.2}) · X clamps 0..1, Y −1..2 · \
                         curves are shared by name",
                        coords[0], coords[1], coords[2], coords[3]
                    )),
            )
            .into_any()
    }

    fn chevron_button(
        &self,
        cx: &mut Context<Self>,
        glyph: &'static str,
        id_prefix: &'static str,
        hash: u64,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        div()
            .id((id_prefix, hash))
            .w(px(22.))
            .h(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(line_c())
            .cursor_pointer()
            .text_color(dim_c())
            .on_click(cx.listener(move |this, _event, _window, cx| on_click(this, cx)))
            .child(glyph)
            .into_any()
    }

    fn cycle_control(
        &self,
        cx: &mut Context<Self>,
        leaf: &str,
        field: &'static str,
        options: Vec<String>,
        labels: Vec<String>,
        current: &str,
    ) -> gpui::AnyElement {
        let shown = options
            .iter()
            .position(|o| o == current)
            .map(|i| labels[i].clone())
            .unwrap_or_else(|| "(none)".to_string());
        let leaf_prev = leaf.to_string();
        let leaf_next = leaf.to_string();
        let opts_prev = options.clone();
        let opts_next = options.clone();
        let cur_prev = current.to_string();
        let cur_next = current.to_string();

        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                self.chevron_button(cx, "‹", "item-prev", hash_key(leaf), move |this, cx| {
                    let next = cycle_option(&opts_prev, &cur_prev, -1);
                    this.edit_item(&leaf_prev, field, Value::String(next), cx);
                }),
            )
            .child(
                div()
                    .w(px(104.))
                    .flex()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .child(shown),
            )
            .child(
                self.chevron_button(cx, "›", "item-next", hash_key(leaf), move |this, cx| {
                    let next = cycle_option(&opts_next, &cur_next, 1);
                    this.edit_item(&leaf_next, field, Value::String(next), cx);
                }),
            )
            .into_any()
    }

    fn render_item_row(
        &self,
        cx: &mut Context<Self>,
        leaf: &str,
        entry: &Value,
    ) -> gpui::AnyElement {
        let enabled = entry
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let speed = entry.get("speed").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let bezier = entry
            .get("bezier")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let style = entry
            .get("style")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let leaf_sw = leaf.to_string();
        let toggle = div()
            .id(("item-sw", hash_key(leaf)))
            .relative()
            .w(px(40.))
            .h(px(22.))
            .rounded_full()
            .cursor_pointer()
            .bg(if enabled { accent() } else { track_off() })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                let current = effective_item(
                    &draft_items(&this.store),
                    &default_items(&this.defaults),
                    &leaf_sw,
                );
                let now = current
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                this.edit_item(&leaf_sw, "enabled", Value::Bool(!now), cx);
            }))
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(if enabled { 20.0 } else { 3.0 }))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .bg(text_c()),
            )
            .into_any();

        let leaf_dec = leaf.to_string();
        let leaf_inc = leaf.to_string();
        let speed_stepper = div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id(("item-speed-dec", hash_key(leaf)))
                    .w(px(22.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .border_1()
                    .border_color(line_c())
                    .cursor_pointer()
                    .text_color(dim_c())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let current = effective_item(
                            &draft_items(&this.store),
                            &default_items(&this.defaults),
                            &leaf_dec,
                        );
                        let speed = current.get("speed").and_then(|v| v.as_f64()).unwrap_or(1.0);
                        let next = ((speed - 0.1) * 10.0).round() / 10.0;
                        this.edit_item(&leaf_dec, "speed", num_value(next.clamp(0.1, 10.0)), cx);
                    }))
                    .child(t("−")),
            )
            .child(
                div()
                    .w(px(36.))
                    .flex()
                    .justify_center()
                    .text_size(px(12.))
                    .font_family("monospace")
                    .text_color(text_c())
                    .child(format!("{speed:.1}")),
            )
            .child(
                div()
                    .id(("item-speed-inc", hash_key(leaf)))
                    .w(px(22.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .border_1()
                    .border_color(line_c())
                    .cursor_pointer()
                    .text_color(dim_c())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let current = effective_item(
                            &draft_items(&this.store),
                            &default_items(&this.defaults),
                            &leaf_inc,
                        );
                        let speed = current.get("speed").and_then(|v| v.as_f64()).unwrap_or(1.0);
                        let next = ((speed + 0.1) * 10.0).round() / 10.0;
                        this.edit_item(&leaf_inc, "speed", num_value(next.clamp(0.1, 10.0)), cx);
                    }))
                    .child(t("+")),
            )
            .into_any();

        let curve_names = curve_names(&draft_curves(&self.store), &default_curves(&self.defaults));
        let mut bezier_options = vec![String::new()];
        bezier_options.extend(curve_names.iter().cloned());
        let mut bezier_labels = vec!["(none)".to_string()];
        bezier_labels.extend(curve_names.iter().cloned());

        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(line_c())
            .child(
                div()
                    .w(px(140.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(if enabled { text_c() } else { faint_c() })
                    .child(leaf.to_string()),
            )
            .child(toggle)
            .child(speed_stepper)
            .child(self.cycle_control(cx, leaf, "bezier", bezier_options, bezier_labels, &bezier));

        let style_opts = style_options_for(leaf);
        if !style_opts.is_empty() {
            let keys: Vec<String> = style_opts.iter().map(|(k, _)| k.clone()).collect();
            let labels: Vec<String> = style_opts.iter().map(|(_, label)| label.clone()).collect();
            row = row.child(self.cycle_control(cx, leaf, "style", keys, labels, &style));
        }
        if item_overridden(&draft_items(&self.store), leaf) {
            let leaf_reset = leaf.to_string();
            row = row.child(self.small_button(
                cx,
                "RESET",
                hash_key(leaf) ^ 0x5eed,
                "item-reset",
                move |this, cx| this.reset_item(&leaf_reset, cx),
            ));
        }
        row.into_any()
    }

    fn render_action_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let dirty = self.store != self.committed;
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(line_c())
            .child(action_button(
                cx,
                "Preview",
                "anim-preview",
                false,
                Self::do_preview,
            ))
            .child(action_button(cx, "Save", "anim-save", true, Self::do_save))
            .child(action_button(
                cx,
                "Restore",
                "anim-restore",
                false,
                Self::do_restore,
            ))
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .child(self.status.clone()),
            )
            .when(dirty, |bar| {
                bar.child(
                    div()
                        .text_size(px(12.))
                        .text_color(accent())
                        .child(t("● unsaved")),
                )
            })
            .into_any()
    }
}

impl Render for AnimationsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.pull_fields(cx);

        let layout = get_string(&self.store, "desktop.appearance.layout");
        let mut content = div().flex().flex_col().gap_5().px_6().pb_6();

        if let Some(err) = &self.load_error {
            content = content.child(
                div()
                    .text_size(px(13.))
                    .text_color(error_c())
                    .child(format!("Couldn't load settings: {err}")),
            );
        }

        // MOTION — the master switch plus the scrolling-layout guard note.
        let mut motion_rows = vec![labelled_row(
            "Animations",
            "Master switch for desktop motion",
            switch_control(cx, &self.store, "desktop.appearance.animations"),
        )];
        if layout == "scrolling" {
            motion_rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(dim_c())
                    .child(
                        "Scrolling layout is active: workspace and layer motion follows \
                         the strip, so some per-leaf styles below may have little visible \
                         effect.",
                    )
                    .into_any(),
            );
        }
        content = content.child(section_card("MOTION", motion_rows));

        // SHELL MOTION — theme.motion and theme.effects via the settings
        // daemon. These write shell.json live (no Preview/Save cycle).
        let speed_step =
            |cx: &mut Context<Self>, id: &'static str, label: &'static str, delta: f64| {
                div()
                    .id(id)
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(card_bg())
                    .text_size(px(13.))
                    .text_color(text_c())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.step_motion_scale(cx, delta);
                    }))
                    .child(label)
                    .into_any()
            };
        let mut look_rows = vec![
            labelled_row(
                "Reduce motion",
                "Shell transitions land instantly.",
                self.look_switch(
                    cx,
                    "motion-reduce",
                    self.motion_reduce,
                    "theme.motion.reduce",
                    LookField::Reduce,
                ),
            ),
            labelled_row(
                "Motion speed",
                "How fast shell transitions play.",
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(speed_step(cx, "motion-speed-dec", "-", -0.25))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(text_c())
                            .child(format!("{:.2}x", self.motion_scale)),
                    )
                    .child(speed_step(cx, "motion-speed-inc", "+", 0.25))
                    .into_any(),
            ),
            labelled_row(
                "Panel glass",
                "Frosted blur on shell panels and the dock.",
                self.look_switch(
                    cx,
                    "effects-glass",
                    self.effects_glass,
                    "theme.effects.glass",
                    LookField::Glass,
                ),
            ),
            labelled_row(
                "Panel shadows",
                "Shadows under shell panels and the dock.",
                self.look_switch(
                    cx,
                    "effects-shadows",
                    self.effects_shadows,
                    "theme.effects.shadows",
                    LookField::Shadows,
                ),
            ),
        ];
        if let Some(err) = &self.motion_error {
            look_rows.push(
                div()
                    .px_4()
                    .py_2()
                    .text_size(px(12.))
                    .text_color(error_c())
                    .child(err.clone())
                    .into_any(),
            );
        }
        content = content.child(section_card("SHELL MOTION", look_rows));

        if self.has_hypr_anims {
            content = content.child(section_card(
                "CURVE WORKSHOP",
                vec![self.render_curve_workshop(cx)],
            ));

            let leaf_list = leaves(&draft_items(&self.store), &default_items(&self.defaults));
            let mut item_rows: Vec<gpui::AnyElement> = Vec::new();
            if leaf_list.is_empty() {
                item_rows.push(
                    div()
                        .px_4()
                        .py_2()
                        .text_size(px(12.))
                        .text_color(faint_c())
                        .child(t("No tunable animations reported by this provider."))
                        .into_any(),
                );
            }
            for leaf in &leaf_list {
                let entry = effective_item(
                    &draft_items(&self.store),
                    &default_items(&self.defaults),
                    leaf,
                );
                item_rows.push(self.render_item_row(cx, leaf, &entry));
            }
            content = content.child(section_card("ADVANCED ANIMATIONS", item_rows));

            // FOCUS FLASH (hyprfocus plugin knobs).
            let ff_key = "wm.hyprland.plugins.hyprfocus";
            let ff_on = get_bool(&self.store, &format!("{ff_key}.enabled"), false);
            let ff_mode = get_string(&self.store, &format!("{ff_key}.mode"));
            let mut ff_rows = vec![labelled_row(
                "Animate the focused window",
                "A short effect on the focused window",
                switch_control(cx, &self.store, &format!("{ff_key}.enabled")),
            )];
            if ff_on {
                ff_rows.push(labelled_row(
                    "Style",
                    "Flash dips, Bounce springs, Slide nudges",
                    segmented_control(
                        cx,
                        &self.store,
                        &format!("{ff_key}.mode"),
                        &[
                            ("flash".to_string(), "Flash".to_string()),
                            ("bounce".to_string(), "Bounce".to_string()),
                            ("slide".to_string(), "Slide".to_string()),
                        ],
                    ),
                ));
                if ff_mode == "bounce" {
                    ff_rows.push(labelled_row(
                        "Bounce strength",
                        "How far the window shrinks; Bounce style only",
                        slider_control(
                            cx,
                            &self.store,
                            &format!("{ff_key}.bounce"),
                            0.5,
                            1.0,
                            true,
                        ),
                    ));
                } else if ff_mode == "slide" {
                    ff_rows.push(labelled_row(
                        "Slide height",
                        "How far the window hops, in pixels; Slide style only",
                        stepper_control(
                            cx,
                            &self.store,
                            &format!("{ff_key}.slide"),
                            0.0,
                            150.0,
                            1.0,
                            0,
                            "px",
                        ),
                    ));
                } else {
                    ff_rows.push(labelled_row(
                        "Flash opacity",
                        "How far the flash dips; Flash style only",
                        slider_control(
                            cx,
                            &self.store,
                            &format!("{ff_key}.opacity"),
                            0.0,
                            1.0,
                            true,
                        ),
                    ));
                }
            }
            content = content.child(section_card("FOCUS FLASH", ff_rows));
        }

        // ANIMATION PRESET — the loader's personality, applied immediately.
        let mut preset_rows: Vec<gpui::AnyElement> = vec![
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(line_c())
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(14.))
                                .text_color(text_c())
                                .child(t("Preset")),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(dim_c())
                                .child(format!("Active: {}", self.preset_current)),
                        ),
                )
                .child(div().w(px(180.)).child(self.preset_field.clone()))
                .child(
                    self.small_button(cx, "SET", 99, "anim-preset-set", |this, cx| {
                        this.do_set_preset(cx)
                    }),
                )
                .into_any(),
            div()
                .px_4()
                .py_2()
                .text_size(px(12.))
                .text_color(faint_c())
                .child(format!(
                    "One of: {ANIM_PRESET_IDS}. Setting a preset reloads the desktop; \
                         animations you changed under Advanced keep your values on top."
                ))
                .into_any(),
        ];
        let kept = draft_items(&self.store).len();
        if kept > 0 {
            preset_rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .text_color(text_c())
                                    .child(t("Your animations")),
                            )
                            .child(div().text_size(px(12.)).text_color(dim_c()).child(
                                t("{n} kept over the preset").replace("{n}", &kept.to_string()),
                            )),
                    )
                    .child(
                        self.small_button(cx, "RESET ALL", 100, "anim-reset-all", |this, cx| {
                            this.reset_all_items(cx)
                        }),
                    )
                    .into_any(),
            );
        }
        content = content.child(section_card("ANIMATION PRESET", preset_rows));

        if !self.has_hypr_anims {
            let provider_fields = self.provider_text_fields.clone();
            let rendered = grouped_provider_sections(
                cx,
                &self.store,
                &self.schema_rows.clone(),
                &provider_fields,
                &Gate {
                    caps: &self.caps,
                    dead_keys: &self.dead_keys,
                    host_caps: &self.host_caps,
                    advanced: true,
                },
            );
            if rendered.is_empty() {
                content = content.child(div().text_size(px(12.)).text_color(faint_c()).child(
                    "The active provider does not model window animations here; \
                             its own rows, when it ships them, appear on this page.",
                ));
            }
            for section in rendered {
                content = content.child(section);
            }
        }

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(text_c())
            .child(
                div()
                    .px_6()
                    .pt_6()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(dim_c())
                            .child(t("DESKTOP")),
                    )
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(text_c())
                            .child(t("Animations")),
                    )
                    .child(div().text_size(px(13.)).text_color(dim_c()).child(
                        "Pick a feel and watch it live; fine-tune any one \
                                 animation below.",
                    )),
            )
            .child(
                div()
                    .id("anim-page-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            .child(self.render_action_bar(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_layouts_prefer_applied_and_fall_back_to_workspaces() {
        let applied = std::collections::HashMap::from([
            ("HDMI-A-1".to_string(), "scrolling".to_string()),
            ("DP-1".to_string(), String::new()),
        ]);
        let workspaces = std::collections::HashMap::from([
            ("HDMI-A-1".to_string(), "master".to_string()),
            ("DP-1".to_string(), "dwindle".to_string()),
            ("eDP-1".to_string(), "master".to_string()),
        ]);
        let merged = merge_live_layouts(&applied, &workspaces);
        // Applied wins where saved; an empty applied value never
        // shadows the live layout; unsaved outputs use the fallback.
        assert_eq!(
            merged.get("HDMI-A-1").map(String::as_str),
            Some("scrolling")
        );
        assert_eq!(merged.get("DP-1").map(String::as_str), Some("dwindle"));
        assert_eq!(merged.get("eDP-1").map(String::as_str), Some("master"));
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn anim_item_reset_and_apply_curve_cases() {
        let defaults = vec![
            json!({"leaf": "windowsIn", "enabled": true, "speed": 4.0, "bezier": "default", "style": ""}),
            json!({"leaf": "windowsMove", "enabled": true, "speed": 6.0, "bezier": "default", "style": ""}),
            json!({"leaf": "fade", "enabled": true, "speed": 3.0, "bezier": "default", "style": ""}),
        ];
        let draft = vec![
            json!({"leaf": "windowsIn", "enabled": false, "speed": 9.0, "bezier": "overshoot", "style": "slide"}),
        ];
        assert!(item_overridden(&draft, "windowsIn"));
        assert!(!item_overridden(&draft, "windowsMove"));
        assert_eq!(with_item_removed(&draft, "windowsIn").len(), 0);
        assert_eq!(with_item_removed(&draft, "fade").len(), 1);

        assert!(!curve_on_window_items(&draft, &defaults, "overshoot"));
        let applied = items_with_curve_applied(&draft, &draft, &defaults, "overshoot");
        assert!(curve_on_window_items(&applied, &defaults, "overshoot"));
        // Each window row keeps its speed, style and switch; the
        // non-window leaf is untouched and gets no new entry.
        let wins = applied.iter().find(|i| i["leaf"] == "windowsIn").unwrap();
        assert_eq!(wins["enabled"], json!(false));
        assert_eq!(wins["speed"], json!(9.0));
        assert_eq!(wins["style"], json!("slide"));
        assert_eq!(wins["bezier"], json!("overshoot"));
        let move_row = applied.iter().find(|i| i["leaf"] == "windowsMove").unwrap();
        assert_eq!(move_row["speed"], json!(6.0));
        assert_eq!(move_row["bezier"], json!("overshoot"));
        assert_eq!(applied.len(), 2);
    }

    #[test]
    fn row_visible_gates() {
        let caps = json!({"tiledLayout": true, "animations": false});
        let dead = vec!["wm.hyprland.dead".to_string()];
        let host_caps = json!({"aur": {"supported": true}, "users": {"supported": false}});
        let gate = Gate {
            caps: &caps,
            dead_keys: &dead,
            host_caps: &host_caps,
            advanced: false,
        };
        let gate_adv = Gate {
            advanced: true,
            ..gate
        };

        // Ungated row passes.
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw"});
        assert!(row_visible(&row, &gate));
        // Compositor cap present.
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw", "caps": "tiledLayout"});
        assert!(row_visible(&row, &gate));
        // Compositor cap explicitly false hides.
        let row = json!({"key": "wm.hyprland.anim.x", "ctl": "sw", "caps": "animations"});
        assert!(!row_visible(&row, &gate));
        // Cap absent from frame hides (QML supports()).
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw", "caps": "plugins"});
        assert!(!row_visible(&row, &gate));
        // Dead key hides.
        let row = json!({"key": "wm.hyprland.dead", "ctl": "sw"});
        assert!(!row_visible(&row, &gate));
        // Adv row needs Advanced mode.
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw", "adv": true});
        assert!(!row_visible(&row, &gate));
        assert!(row_visible(&row, &gate_adv));
        // Host caps: string and list forms.
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw", "hostCaps": "aur"});
        assert!(row_visible(&row, &gate));
        let row = json!({"key": "wm.hyprland.x", "ctl": "sw", "hostCaps": ["aur", "users"]});
        assert!(!row_visible(&row, &gate));
        // layoutdemo needs tiledLayout.
        let row = json!({"key": "", "ctl": "layoutdemo"});
        assert!(row_visible(&row, &gate));
        let no_tiled = json!({});
        assert!(!row_visible(
            &row,
            &Gate {
                caps: &no_tiled,
                ..gate
            }
        ));
    }
}
