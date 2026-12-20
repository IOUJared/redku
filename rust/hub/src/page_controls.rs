//! Controls page: the Super+Escape quick-settings panel layout from
//! `ControlsPage.qml` (schema `schema/ControlsPage.js`).
//!
//! The QML page edits one daemon setting, `controls`, and saves
//! immediately on every edit: `Settings.patch("controls", candidate)`
//! sends `settings.patch` with `path: "controls"` and the whole
//! normalized candidate as `value`. This port keeps that contract —
//! load the current value from the daemon settings snapshot
//! (`Settings.get("controls")`), normalize it with the JS schema's
//! `normalize()`, and patch the whole object through
//! `backend::daemon_call("settings.patch", ...)` on every change.
//! A failed patch reverts to the last confirmed value and offers RETRY
//! with the candidate, mirroring the QML `finishWrite` ledger.
//!
//! QML behaviour ported: section visibility toggles, per-element
//! visibility chips for the selected section (`controls.hidden`),
//! drag-to-reorder of the preview blocks (`controls.sections`), and
//! Restore panel (`defaults()`).
//!
//! Deviations from the QML page:
//! `position` and `edgeGap` ride through `normalize()` in QML without
//! an editor, so here they get rows of their own (Segmented position,
//! slider/stepper/text edge gap) editing the same fields inside the
//! same whole-object patch; patches are synchronous daemon round trips
//! is live: a `settings` subscription adopts frames adoptExternal-style
//! (clean drafts track the daemon, dirty drafts are kept).

use std::collections::HashSet;

use gpui::{
    div, prelude::*, px, rgba, App, ClickEvent, Context, Entity, FontWeight, Render, ScrollHandle,
    Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

// Palette shared with main.rs / page_global.rs.
const BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x21252fff;
const BORDER: u32 = 0x333a4dff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const ON_ACCENT: u32 = 0x10131aff;
const ERR: u32 = 0xe06c75ff;

const EDGE_GAP_MAX: i64 = 96;

// ---------------------------------------------------------------------------
// Schema (schema/ControlsPage.js `sections`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct ElementDef {
    id: &'static str,
    label: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct SectionDef {
    id: &'static str,
    label: &'static str,
    kana: &'static str,
    visible: bool,
    elements: &'static [ElementDef],
}

const fn el(id: &'static str, label: &'static str) -> ElementDef {
    ElementDef { id, label }
}

static SECTIONS: &[SectionDef] = &[
    SectionDef {
        id: "connections",
        label: "Connections",
        kana: "接続",
        visible: true,
        elements: &[
            el("wifi", "Wi-Fi"),
            el("bluetooth", "Bluetooth"),
            el("ethernet", "Ethernet"),
            el("vpn", "VPN"),
        ],
    },
    SectionDef {
        id: "levels",
        label: "Levels",
        kana: "音量",
        visible: true,
        elements: &[el("volume", "Volume"), el("brightness", "Brightness")],
    },
    SectionDef {
        id: "media",
        label: "Now playing",
        kana: "音楽",
        visible: false,
        elements: &[
            el("mediaArtwork", "Artwork"),
            el("mediaTrack", "Track details"),
            el("mediaTransport", "Transport"),
        ],
    },
    SectionDef {
        id: "powerProfile",
        label: "Power profile",
        kana: "電力",
        visible: true,
        elements: &[],
    },
    SectionDef {
        id: "vitals",
        label: "Vitals",
        kana: "状態",
        visible: true,
        elements: &[
            el("identity", "Identity & clock"),
            el("cpu", "CPU"),
            el("cpuTemperature", "Temperature"),
            el("liveGraph", "Live graph"),
            el("memory", "Memory"),
            el("gpu", "GPU"),
            el("network", "Network"),
            el("disk", "Disk"),
            el("battery", "Battery"),
        ],
    },
    SectionDef {
        id: "bottomControls",
        label: "Bottom controls",
        kana: "操作",
        visible: true,
        elements: &[
            el("lock", "Lock"),
            el("sleep", "Sleep"),
            el("logout", "Log out"),
            el("restart", "Restart"),
            el("powerOff", "Power off"),
            el("nightLight", "Night light"),
            el("keepAwake", "Keep awake"),
            el("doNotDisturb", "Do not disturb"),
            el("micMute", "Mic mute"),
            el("gamingMode", "Gaming mode"),
            el("panelSettings", "Panel settings"),
            el("pluginCards", "Plugin cards"),
        ],
    },
];

const POSITIONS: &[(&str, &str)] = &[
    ("top-left", "Top-left"),
    ("top-center", "Top-center"),
    ("top-right", "Top-right"),
    ("center", "Center"),
];

fn section_def(id: &str) -> Option<&'static SectionDef> {
    SECTIONS.iter().find(|section| section.id == id)
}

fn allowed_elements() -> HashSet<&'static str> {
    SECTIONS
        .iter()
        .flat_map(|section| section.elements.iter().map(|element| element.id))
        .collect()
}

// ---------------------------------------------------------------------------
// Pure helpers: the JS normalize()/defaults() and the QML edit operations.
// ---------------------------------------------------------------------------

/// JS `Number(value)` for the shapes `edgeGap` can arrive in; NaN for
/// anything else, which the caller maps to the 12px default.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => text.trim().parse::<f64>().unwrap_or(f64::NAN),
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Null) => 0.0,
        _ => f64::NAN,
    }
}

fn clamp_edge_gap(value: f64) -> i64 {
    if !value.is_finite() {
        return 12;
    }
    value.round().clamp(0.0, EDGE_GAP_MAX as f64) as i64
}

/// Mirrors `ControlsPage.js normalize()`: known sections in incoming
/// order (duplicates and unknowns dropped, missing ones appended with
/// their shipped visibility), hidden filtered to known elements and
/// deduped, position whitelisted, edgeGap clamped to 0..96.
fn normalize_controls(value: Option<&Value>) -> Value {
    let source = value.filter(|item| item.is_object());

    let position = match source
        .and_then(|item| item.get("position"))
        .and_then(|item| item.as_str())
    {
        Some("top-center") => "top-center",
        Some("top-left") => "top-left",
        Some("center") => "center",
        _ => "top-right",
    };

    let edge_gap = clamp_edge_gap(js_number(source.and_then(|item| item.get("edgeGap"))));

    let mut seen: HashSet<&str> = HashSet::new();
    let mut ordered: Vec<Value> = Vec::new();
    if let Some(incoming) = source
        .and_then(|item| item.get("sections"))
        .and_then(|item| item.as_array())
    {
        for item in incoming {
            let (id, visible) = match item {
                Value::String(text) => (text.as_str(), true),
                Value::Object(obj) => {
                    let id = obj.get("id").and_then(|id| id.as_str()).unwrap_or("");
                    let visible = match obj.get("visible") {
                        Some(Value::Bool(flag)) => *flag,
                        Some(_) => false,
                        None => true,
                    };
                    (id, visible)
                }
                _ => continue,
            };
            let Some(def) = section_def(id) else {
                continue;
            };
            if !seen.insert(def.id) {
                continue;
            }
            ordered.push(json!({"id": def.id, "visible": visible}));
        }
    }
    for def in SECTIONS {
        if !seen.contains(def.id) {
            ordered.push(json!({"id": def.id, "visible": def.visible}));
        }
    }

    let allowed = allowed_elements();
    let mut hidden_seen: HashSet<String> = HashSet::new();
    let mut hidden: Vec<Value> = Vec::new();
    if let Some(raw_hidden) = source
        .and_then(|item| item.get("hidden"))
        .and_then(|item| item.as_array())
    {
        for item in raw_hidden {
            // JS coerces with String(...); only known ids survive anyway.
            let key = match item {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            if allowed.contains(key.as_str()) && hidden_seen.insert(key.clone()) {
                hidden.push(json!(key));
            }
        }
    }

    json!({
        "position": position,
        "edgeGap": edge_gap,
        "sections": ordered,
        "hidden": hidden,
    })
}

/// Mirrors `ControlsPage.js defaults()`.
fn defaults_controls() -> Value {
    let ordered: Vec<Value> = SECTIONS
        .iter()
        .map(|section| json!({"id": section.id, "visible": section.visible}))
        .collect();
    json!({
        "position": "top-right",
        "edgeGap": 12,
        "sections": ordered,
        "hidden": [],
    })
}

/// The JS `sameConfig` comparison: stringify both normalized trees.
fn same_config(a: &Value, b: &Value) -> bool {
    let left = serde_json::to_string(&normalize_controls(Some(a))).unwrap_or_default();
    let right = serde_json::to_string(&normalize_controls(Some(b))).unwrap_or_default();
    left == right
}

fn control_sections(config: &Value) -> Vec<(String, bool)> {
    let normalized = normalize_controls(Some(config));
    normalized
        .get("sections")
        .and_then(|sections| sections.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some((
                        item.get("id")?.as_str()?.to_string(),
                        item.get("visible")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn control_hidden(config: &Value) -> Vec<String> {
    let normalized = normalize_controls(Some(config));
    normalized
        .get("hidden")
        .and_then(|hidden| hidden.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn control_position(config: &Value) -> String {
    normalize_controls(Some(config))
        .get("position")
        .and_then(|value| value.as_str())
        .unwrap_or("top-right")
        .to_string()
}

fn control_edge_gap(config: &Value) -> i64 {
    normalize_controls(Some(config))
        .get("edgeGap")
        .and_then(|value| value.as_i64())
        .unwrap_or(12)
}

/// QML `setSectionVisible` on a normalized clone.
fn with_section_visible(config: &Value, id: &str, visible: bool) -> Value {
    let mut next = normalize_controls(Some(config));
    if let Some(sections) = next
        .get_mut("sections")
        .and_then(|sections| sections.as_array_mut())
    {
        for section in sections.iter_mut() {
            if section.get("id").and_then(|item| item.as_str()) == Some(id) {
                if let Some(obj) = section.as_object_mut() {
                    obj.insert("visible".to_string(), json!(visible));
                }
            }
        }
    }
    next
}

/// QML `moveSection` (drag release target) on a normalized clone.
fn with_section_moved(config: &Value, id: &str, target: usize) -> Value {
    let mut next = normalize_controls(Some(config));
    if let Some(sections) = next
        .get_mut("sections")
        .and_then(|sections| sections.as_array_mut())
    {
        let Some(from) = sections
            .iter()
            .position(|item| item.get("id").and_then(|item| item.as_str()) == Some(id))
        else {
            return next;
        };
        let target = target.min(sections.len().saturating_sub(1));
        if from == target {
            return next;
        }
        let moved = sections.remove(from);
        sections.insert(target, moved);
    }
    next
}

/// QML `setElementVisible`: visible removes from `hidden`, hidden appends.
/// Unknown ids are dropped here rather than by the patch-time normalize.
fn with_element_visible(config: &Value, id: &str, visible: bool) -> Value {
    if !allowed_elements().contains(id) {
        return normalize_controls(Some(config));
    }
    let mut next = normalize_controls(Some(config));
    if let Some(hidden) = next
        .get_mut("hidden")
        .and_then(|items| items.as_array_mut())
    {
        let at = hidden.iter().position(|item| item.as_str() == Some(id));
        match (visible, at) {
            (true, Some(index)) => {
                hidden.remove(index);
            }
            (false, None) => hidden.push(json!(id)),
            _ => {}
        }
    }
    next
}

fn with_position(config: &Value, position: &str) -> Value {
    let mut next = normalize_controls(Some(config));
    if let Some(obj) = next.as_object_mut() {
        obj.insert("position".to_string(), json!(position));
    }
    next
}

fn with_edge_gap(config: &Value, edge_gap: i64) -> Value {
    let mut next = normalize_controls(Some(config));
    if let Some(obj) = next.as_object_mut() {
        obj.insert(
            "edgeGap".to_string(),
            json!(clamp_edge_gap(edge_gap as f64)),
        );
    }
    next
}

// ---------------------------------------------------------------------------
// Shared hand-rolled controls (duplicated small helpers, sibling style)
// ---------------------------------------------------------------------------

fn row_shell(
    label: &str,
    desc: &str,
    subline: Option<String>,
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
    if let Some(subline) = subline {
        left = left.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(subline),
        );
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
        .bg(rgba(if primary { ACCENT } else { BG }))
        .text_color(rgba(if primary { ON_ACCENT } else { TEXT }))
        .on_click(on_click)
        .child(label.to_string());
    if armed {
        button.into_any()
    } else {
        div().opacity(0.45).child(button).into_any()
    }
}

/// Pill switch track (the QML `Sw`/eye-toggle equivalent).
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

/// The QML `VisibilityChip`: accent-filled when the part is included.
fn chip_control(
    id: String,
    label: &str,
    checked: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .id(id)
        .px_3()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(if checked { ACCENT } else { BORDER }))
        .bg(rgba(if checked { ACCENT } else { BG }))
        .font_weight(FontWeight::BOLD)
        .text_size(px(12.))
        .text_color(rgba(if checked { ON_ACCENT } else { DIM }))
        .on_click(on_click)
        .child(label.to_string())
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
                .w(px(64.))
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

// ---------------------------------------------------------------------------
// Section drag payload (GPUI drag: the row follows the cursor as a
// chip, drops reorder — QML drags the block itself).
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SectionDrag {
    id: String,
    label: String,
    position: gpui::Point<gpui::Pixels>,
}

impl SectionDrag {
    fn new(id: &str, label: &str) -> Self {
        SectionDrag {
            id: id.to_string(),
            label: label.to_string(),
            position: gpui::Point::default(),
        }
    }

    fn with_position(mut self, position: gpui::Point<gpui::Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for SectionDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.position.x - px(60.))
            .pt(self.position.y - px(14.))
            .child(
                div()
                    .w(px(120.))
                    .py_1()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(ACCENT))
                    .text_color(rgba(TEXT))
                    .text_center()
                    .text_size(px(12.))
                    .child(self.label.clone()),
            )
    }
}

// ---------------------------------------------------------------------------
// ControlsPage
// ---------------------------------------------------------------------------

pub struct ControlsPage {
    config: Value,
    confirmed: Value,
    retry: Value,
    selected_section: String,
    write_pending: bool,
    write_error: String,
    snapshot_error: Option<String>,
    edge_gap_field: Entity<TextField>,
    scroll: ScrollHandle,
}

impl ControlsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (snapshot, snapshot_error) = match backend::daemon_subscribe_snapshot("settings") {
            Ok(value) => (value, None),
            Err(err) => (json!({}), Some(err)),
        };
        // Settings.qml: Settings.get("controls") — undefined normalizes
        // to the shipped defaults.
        let confirmed = normalize_controls(snapshot.get("controls"));
        let edge_gap_text = control_edge_gap(&confirmed).to_string();
        let edge_gap_field = cx.new(|cx| {
            let mut field = TextField::new(cx, "12");
            field.text = edge_gap_text;
            field
        });
        let page = ControlsPage {
            config: confirmed.clone(),
            confirmed: confirmed.clone(),
            retry: confirmed,
            selected_section: "vitals".to_string(),
            write_pending: false,
            write_error: String::new(),
            snapshot_error,
            edge_gap_field,
            scroll: ScrollHandle::new(),
        };
        // Live settings subscription (QML Settings.revision): frames
        // adopt adoptExternal-style — clean drafts track the daemon,
        // a dirty draft is kept while confirmed tracks the frame.
        crate::live::subscribe_topic(cx, "settings", "controls", |this, cx, frame| {
            this.adopt_settings_frame(cx, &frame);
        });
        page
    }

    fn adopt_settings_frame(&mut self, cx: &mut Context<Self>, frame: &Value) {
        let Some(controls) = frame.get("controls") else {
            return;
        };
        let new_confirmed = normalize_controls(Some(controls));
        let was_clean = same_config(&self.config, &self.confirmed);
        self.confirmed = new_confirmed;
        if was_clean {
            self.config = self.confirmed.clone();
            self.sync_edge_gap_field(cx);
        }
        self.snapshot_error = None;
        cx.notify();
    }

    fn footer_text(&self) -> String {
        if self.write_pending {
            "SAVING CONTROLS…".to_string()
        } else if !self.write_error.is_empty() {
            "CONTROLS NOT SAVED · RETRY IN PAGE".to_string()
        } else {
            "SAVED · LIVE ON YOUR DESKTOP".to_string()
        }
    }

    fn sync_edge_gap_field(&self, cx: &mut Context<Self>) {
        let text = control_edge_gap(&self.config).to_string();
        self.edge_gap_field
            .update(cx, |field, _cx| field.text = text);
    }

    /// QML `patch(next)` + `finishWrite`: normalize, skip the no-op
    /// round trip, then one `settings.patch` on path `controls` with
    /// the whole candidate. Errors revert to the confirmed config and
    /// keep the candidate for RETRY.
    fn patch(&mut self, cx: &mut Context<Self>, next: Value) {
        if self.write_pending {
            return;
        }
        let candidate = normalize_controls(Some(&next));
        if same_config(&candidate, &self.confirmed) {
            self.config = self.confirmed.clone();
            self.write_error.clear();
            cx.notify();
            return;
        }
        self.retry = candidate.clone();
        self.write_error.clear();
        self.write_pending = true;
        cx.notify();
        // Async send like QML's: the editor sits in its pending
        // (SAVING…) state until the daemon acks, and further
        // patches are refused meanwhile (see the guard above).
        backend::spawn_daemon_call(
            cx,
            "settings.patch".to_string(),
            Some(json!({"path": "controls", "value": candidate})),
            |this, cx, result| {
                this.write_pending = false;
                match result {
                    Ok(_) => {
                        this.confirmed = normalize_controls(Some(&this.retry.clone()));
                        this.config = this.confirmed.clone();
                        this.write_error.clear();
                        this.sync_edge_gap_field(cx);
                    }
                    Err(err) => {
                        this.config = this.confirmed.clone();
                        this.write_error = if err.is_empty() {
                            "The shell daemon rejected the change.".to_string()
                        } else {
                            err
                        };
                        this.sync_edge_gap_field(cx);
                    }
                }
                cx.notify();
            },
        );
    }

    fn set_section_visible(&mut self, cx: &mut Context<Self>, id: &str, visible: bool) {
        let next = with_section_visible(&self.config, id, visible);
        self.patch(cx, next);
    }

    fn move_section_to(&mut self, cx: &mut Context<Self>, id: &str, target: usize) {
        let sections = control_sections(&self.config);
        let Some(from_idx) = sections.iter().position(|(section_id, _)| section_id == id) else {
            return;
        };
        let target = target.min(sections.len().saturating_sub(1));
        if from_idx == target {
            return;
        }
        let next = with_section_moved(&self.config, id, target);
        self.patch(cx, next);
    }

    fn set_element_visible(&mut self, cx: &mut Context<Self>, id: &str, visible: bool) {
        let next = with_element_visible(&self.config, id, visible);
        self.patch(cx, next);
    }

    fn set_position(&mut self, cx: &mut Context<Self>, position: &str) {
        let next = with_position(&self.config, position);
        self.patch(cx, next);
    }

    fn step_edge_gap(&mut self, cx: &mut Context<Self>, delta: i64) {
        let next = with_edge_gap(&self.config, control_edge_gap(&self.config) + delta);
        self.patch(cx, next);
    }

    fn set_edge_gap(&mut self, cx: &mut Context<Self>, edge_gap: i64) {
        let next = with_edge_gap(&self.config, edge_gap);
        self.patch(cx, next);
    }

    fn apply_edge_gap_text(&mut self, cx: &mut Context<Self>) {
        let text = self.edge_gap_field.read(cx).text.clone();
        match text.trim().parse::<f64>() {
            Ok(value) => self.set_edge_gap(cx, clamp_edge_gap(value)),
            Err(_) => {
                self.write_error = format!("Edge gap \"{}\" is not a number.", text.trim());
                cx.notify();
            }
        }
    }

    /// QML `resetLayout`: select Vitals, patch the shipped defaults.
    fn reset_layout(&mut self, cx: &mut Context<Self>) {
        self.selected_section = "vitals".to_string();
        self.patch(cx, defaults_controls());
    }

    fn selected_def(&self) -> Option<&'static SectionDef> {
        section_def(&self.selected_section)
    }

    // -- control builders ---------------------------------------------------

    /// Segmented position picker (deviation: QML carries `position`
    /// through normalize without an editor; see module notes).
    fn segmented_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let current = control_position(&self.config);
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        for (index, (value, label)) in POSITIONS.iter().enumerate() {
            let active = *value == current;
            let picked = value.to_string();
            children.push(
                div()
                    .id(format!("controls-position-{index}"))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(if active { ACCENT } else { PANEL }))
                    .text_color(rgba(if active { ON_ACCENT } else { DIM }))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.set_position(cx, &picked);
                    }))
                    .child(label.to_string())
                    .into_any(),
            );
        }
        row_shell(
            "Panel position",
            "Where the controls panel opens on screen.",
            Some(format!("controls.position = {current}")),
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .p_1()
                .rounded_md()
                .bg(rgba(BG))
                .border_1()
                .border_color(rgba(BORDER))
                .children(children)
                .into_any(),
        )
    }

    /// Clickable segment track for the edge gap (0..96 in steps of 4),
    /// flanked by the stepper — siblings' segment-track slider shape.
    fn slider_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let gap = control_edge_gap(&self.config);
        let segments = 25i64;
        let mut track = div()
            .flex()
            .flex_row()
            .gap_1()
            .items_center()
            .w(px(220.))
            .h(px(28.));
        for index in 0..segments {
            let value = index * (EDGE_GAP_MAX / (segments - 1));
            let filled = value <= gap;
            track = track.child(
                div()
                    .id(format!("controls-gap-seg-{index}"))
                    .flex_1()
                    .h_full()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(if filled { ACCENT } else { TRACK }))
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.set_edge_gap(cx, value);
                    })),
            );
        }
        let control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .child(track)
            .child(stepper_control(
                "controls-gap-step",
                format!("{gap} px"),
                cx.listener(|this, _ev, _w, cx| this.step_edge_gap(cx, -1)),
                cx.listener(|this, _ev, _w, cx| this.step_edge_gap(cx, 1)),
            ))
            .into_any();
        row_shell(
            "Panel edge gap",
            "How far the panel rests from the screen edge.",
            Some(format!("controls.edgeGap = {gap}")),
            control,
        )
    }

    /// Typed edge-gap entry through the shared TextField.
    fn text_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().w(px(160.)).child(self.edge_gap_field.clone()))
            .child(small_button(
                "controls-gap-apply".to_string(),
                "Apply",
                true,
                true,
                cx.listener(|this, _ev, _w, cx| this.apply_edge_gap_text(cx)),
            ))
            .into_any();
        row_shell(
            "Edge gap (px)",
            "Type a gap from 0 to 96, then Apply.",
            Some("controls.edgeGap".to_string()),
            control,
        )
    }

    fn section_row(
        &self,
        cx: &mut Context<Self>,
        index: usize,
        id: &str,
        visible: bool,
    ) -> gpui::AnyElement {
        let def = section_def(id);
        let label = def.map(|def| def.label).unwrap_or(id).to_string();
        let kana = def.map(|def| def.kana).unwrap_or("").to_string();
        let selected = self.selected_section == id;
        let picked = id.to_string();
        let toggle_id = id.to_string();
        let drag_payload = SectionDrag::new(id, &label);
        let drag_id = id.to_string();

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .rounded_md()
            .border_1()
            .border_color(rgba(if selected { ACCENT } else { BORDER }))
            .bg(rgba(if selected { PANEL } else { BG }))
            .opacity(if visible { 1.0 } else { 0.6 })
            .on_drop(cx.listener(move |this, drag: &SectionDrag, _ev, cx| {
                this.selected_section = drag.id.clone();
                this.move_section_to(cx, &drag.id, index);
            }))
            .child(
                div()
                    .id(format!("controls-select-{id}"))
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .cursor_move()
                    .on_drag(drag_payload, |drag, position, _window, cx| {
                        cx.new(|_| drag.clone().with_position(position))
                    })
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.selected_section = drag_id.clone();
                            cx.notify();
                        }),
                    )
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.selected_section = picked.clone();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(24.))
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(format!("{}", index + 1)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(label),
                    )
                    .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(kana)),
            )
            .child(toggle_control(
                format!("controls-visible-{toggle_id}"),
                visible,
                cx.listener(move |this, _ev, _w, cx| {
                    let current = control_sections(&this.config)
                        .iter()
                        .find(|(section_id, _)| *section_id == toggle_id)
                        .map(|(_, shown)| *shown)
                        .unwrap_or(false);
                    this.set_section_visible(cx, &toggle_id, !current);
                }),
            ))
            .into_any()
    }

    fn render_preview_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_md()
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(BORDER))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(ACCENT))
                            .child(t("PANEL PREVIEW")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("表示")),
                    ),
            );
        for (index, (id, visible)) in control_sections(&self.config).iter().enumerate() {
            card = card.child(self.section_row(cx, index, id, *visible));
        }
        card.child(
            div()
                .text_size(px(12.))
                .text_color(rgba(DIM))
                .child(t("Hidden blocks are not created by the shell, so their probes and animation stay stopped.")),
        )
        .into_any()
    }

    fn render_details_card(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let def = self.selected_def();
        let title = def
            .map(|def| def.label.to_uppercase())
            .unwrap_or_else(|| "DETAILS".to_string());
        let kana = def.map(|def| def.kana).unwrap_or("").to_string();
        let hidden = control_hidden(&self.config);

        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .rounded_md()
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(BORDER))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(ACCENT))
                            .child(title),
                    )
                    .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(kana)),
            );
        match def {
            Some(def) if !def.elements.is_empty() => {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("Tap a chip to include or remove that part.")),
                );
                let mut chips = div().flex().flex_row().flex_wrap().gap_2();
                for element in def.elements {
                    let checked = !hidden.iter().any(|id| id == element.id);
                    let element_id = element.id.to_string();
                    let shown = checked;
                    chips = chips.child(chip_control(
                        format!("controls-elem-{}", element.id),
                        element.label,
                        checked,
                        cx.listener(move |this, _ev, _w, cx| {
                            this.set_element_visible(cx, &element_id, !shown);
                        }),
                    ));
                }
                card = card.child(chips);
            }
            _ => {
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(DIM))
                        .child(t("This block has no smaller parts.")),
                );
            }
        }
        card.into_any()
    }
}

impl Render for ControlsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        if let Some(err) = &self.snapshot_error {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(format!(
                        "Settings snapshot unavailable; showing shipped defaults. {err}"
                    ))
                    .into_any(),
            );
        }
        if !self.write_error.is_empty() {
            let error = self.write_error.clone();
            sections.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(BORDER))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgba(ERR))
                            .child(format!("Controls were not saved. {error}")),
                    )
                    .child(small_button(
                        "controls-retry".to_string(),
                        "RETRY",
                        false,
                        true,
                        cx.listener(|this, _ev, _w, cx| {
                            let candidate = this.retry.clone();
                            this.patch(cx, candidate);
                        }),
                    ))
                    .into_any(),
            );
        }

        sections.push(self.render_preview_card(cx));
        sections.push(self.render_details_card(cx));

        sections.push(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(ACCENT))
                        .child(t("PLACEMENT")),
                )
                .child(self.segmented_row(cx))
                .child(self.slider_row(cx))
                .child(self.text_row(cx))
                .into_any(),
        );

        sections.push(row_shell(
            "Restore panel",
            "Show the original blocks in their shipped order.",
            Some("shell.json".to_string()),
            small_button(
                "controls-reset".to_string(),
                "RESET",
                false,
                true,
                cx.listener(|this, _ev, _w, cx| this.reset_layout(cx)),
            ),
        ));

        div()
            .id("controls-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_5()
                    .pt_5()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(DIM))
                                    .child(t("DESKTOP")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgba(DIM))
                                    .child(t("CONTROL / LAYOUT")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(t("Controls")),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgba(DIM))
                            .child(t("Choose what Super+Escape shows. Drag the miniature blocks into order, then refine the selected block.")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(DIM))
                            .child(self.footer_text()),
                    ),
            )
            .child(
                div()
                    .id("controls-scroll")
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
// Tests: pure normalize/edit logic (no daemon, no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_js() {
        let defaults = defaults_controls();
        assert_eq!(defaults["position"], json!("top-right"));
        assert_eq!(defaults["edgeGap"], json!(12));
        assert_eq!(defaults["hidden"], json!([]));
        let sections = control_sections(&defaults);
        assert_eq!(
            sections,
            vec![
                ("connections".to_string(), true),
                ("levels".to_string(), true),
                ("media".to_string(), false),
                ("powerProfile".to_string(), true),
                ("vitals".to_string(), true),
                ("bottomControls".to_string(), true),
            ]
        );
        // normalize(undefined) is the shipped defaults (JS behaviour).
        assert_eq!(normalize_controls(None), defaults);
        assert_eq!(normalize_controls(Some(&json!({}))), defaults);
    }

    #[test]
    fn normalize_dedupes_orders_and_appends_missing() {
        let value = json!({
            "sections": [
                {"id": "media", "visible": true},
                "levels",
                {"id": "media", "visible": false},
                {"id": "nope", "visible": true},
                {"id": "vitals"}
            ]
        });
        let sections = control_sections(&value);
        assert_eq!(
            sections,
            vec![
                ("media".to_string(), true),
                ("levels".to_string(), true),
                ("vitals".to_string(), true), // missing visible defaults true
                ("connections".to_string(), true),
                ("powerProfile".to_string(), true),
                ("bottomControls".to_string(), true),
            ]
        );
        // Non-bool visible is not === true in JS.
        let value = json!({"sections": [{"id": "vitals", "visible": "yes"}]});
        assert_eq!(control_sections(&value)[0], ("vitals".to_string(), false));
    }

    #[test]
    fn normalize_filters_hidden_and_clamps() {
        let value = json!({
            "position": "middle",
            "edgeGap": 250.6,
            "hidden": ["cpu", "cpu", "nope", "gpu", 42]
        });
        let normalized = normalize_controls(Some(&value));
        assert_eq!(normalized["position"], json!("top-right"));
        assert_eq!(normalized["edgeGap"], json!(96));
        assert_eq!(normalized["hidden"], json!(["cpu", "gpu"]));
        // String numbers coerce like JS Number("24"); junk falls to 12.
        assert_eq!(control_edge_gap(&json!({"edgeGap": "24"})), 24);
        assert_eq!(control_edge_gap(&json!({"edgeGap": "junk"})), 12);
        assert_eq!(control_edge_gap(&json!({"edgeGap": -5})), 0);
        assert_eq!(control_position(&json!({"position": "center"})), "center");
    }

    #[test]
    fn section_visibility_move_and_elements() {
        let base = defaults_controls();
        let hidden_media = with_section_visible(&base, "media", true);
        assert_eq!(
            control_sections(&hidden_media)[2],
            ("media".to_string(), true)
        );

        let moved = with_section_moved(&base, "vitals", 2);
        let ids: Vec<String> = control_sections(&moved)
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        assert_eq!(
            ids,
            vec![
                "connections",
                "levels",
                "vitals",
                "media",
                "powerProfile",
                "bottomControls"
            ]
        );
        // Moving to the current spot is a no-op; out-of-range clamps.
        assert_eq!(with_section_moved(&base, "vitals", 4), base);
        let clamped = with_section_moved(&base, "vitals", 99);
        assert_eq!(control_sections(&clamped).last().unwrap().0, "vitals");

        let no_cpu = with_element_visible(&base, "cpu", false);
        assert_eq!(no_cpu["hidden"], json!(["cpu"]));
        let back = with_element_visible(&no_cpu, "cpu", true);
        assert_eq!(back["hidden"], json!([]));
        // Unknown elements never enter hidden.
        assert_eq!(
            with_element_visible(&base, "nope", false)["hidden"],
            json!([])
        );
    }

    #[test]
    fn placement_edits_and_same_config() {
        let base = defaults_controls();
        assert_eq!(
            control_position(&with_position(&base, "top-right")),
            "top-right"
        );
        assert_eq!(
            control_position(&with_position(&base, "bogus")),
            "top-right"
        );
        assert_eq!(control_edge_gap(&with_edge_gap(&base, 500)), 96);
        assert!(same_config(&base, &defaults_controls()));
        assert!(!same_config(&base, &with_edge_gap(&base, 13)));
    }
}
