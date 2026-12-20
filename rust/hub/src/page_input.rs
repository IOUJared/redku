//! Input settings page: keyboard layout/variants/options, cursor,
//! pointer, touchpad, and key repeat, plus the mouse-remap tab.
//! Mirrors `ryoku/hub/quickshell/pages/InputPage.qml` and its schema
//! (`schema/InputPage.js`): kb_layout/kb_variant are positional comma
//! strings edited half-by-half through catalogue pickers, kb_options
//! is multiplexed across the remap families (Caps, Swap Alt/Super,
//! Compose, Switch) plus a free-text Extra options field, and Apply
//! system-wide is gated on the keyboard keys being saved. The mouse
//! tab drives the daemon's evdev remapper over the shell socket.
//!
//! Persistence is the QML Hub's: load the effective store with
//! `redku-hub desktop get`, mutate it in place, save the whole store
//! with `redku-hub desktop save <json>`. Typed control state is synced
//! back into the store on Save; text fields are read verbatim then.

use gpui::{
    div, prelude::*, px, rgb, rgba, Context, Entity, FocusHandle, FontWeight, KeyDownEvent,
    KeyUpEvent, Render, ScrollHandle, Subscription, Window,
};
use redku_i18n::t;
use serde_json::{json, Value};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::{
    backend,
    text_field::{Submitted, TextField},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Keyboard,
    Mouse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Toggle {
    Numlock,
    LeftHanded,
    MouseNaturalScroll,
    MiddleClickPaste,
    NaturalScroll,
    TapToClick,
    TapAndDrag,
    Clickfinger,
    MiddleEmulation,
    DisableWhileTyping,
    WorkspaceSwipe,
    SwipeInvert,
    SwipeCreateNew,
    HideOnKeyPress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    CursorSize,
    CursorInactiveTimeout,
    RepeatRate,
    RepeatDelay,
    SwipeDistance,
    MouseScrollFactor,
    TouchScrollFactor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegInt {
    FollowMouse,
    SwipeFingers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatKind {
    PrimaryLayout,
    PrimaryVariant,
    SecondaryLayout,
    SecondaryVariant,
    ThirdLayout,
    ThirdVariant,
    FourthLayout,
    FourthVariant,
    CursorTheme,
}

impl CatKind {
    fn hash(self) -> u64 {
        match self {
            CatKind::PrimaryLayout => 1,
            CatKind::PrimaryVariant => 2,
            CatKind::SecondaryLayout => 3,
            CatKind::SecondaryVariant => 4,
            CatKind::ThirdLayout => 6,
            CatKind::ThirdVariant => 7,
            CatKind::FourthLayout => 8,
            CatKind::FourthVariant => 9,
            CatKind::CursorTheme => 5,
        }
    }
    fn title(self) -> &'static str {
        match self {
            CatKind::PrimaryLayout => "KEYBOARD LAYOUT",
            CatKind::PrimaryVariant => "LAYOUT STYLE",
            CatKind::SecondaryLayout => "SECOND LAYOUT",
            CatKind::SecondaryVariant => "SECOND LAYOUT STYLE",
            CatKind::ThirdLayout => "THIRD LAYOUT",
            CatKind::ThirdVariant => "THIRD LAYOUT STYLE",
            CatKind::FourthLayout => "FOURTH LAYOUT",
            CatKind::FourthVariant => "FOURTH LAYOUT STYLE",
            CatKind::CursorTheme => "POINTER THEME",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Named {
    code: String,
    name: String,
}

pub struct InputPage {
    tab: Tab,
    scroll: ScrollHandle,
    store: Value,
    committed: Value,
    kb_options_full: String,
    keymap_state: String,
    keymap_clear_at: Option<Instant>,
    second_variants: Vec<Named>,
    third_variants: Vec<Named>,
    fourth_variants: Vec<Named>,
    cat_kind: Option<CatKind>,
    cat_filter: Entity<TextField>,
    _cat_filter_sub: Subscription,
    _cat_submit_sub: Subscription,
    cat_scroll: ScrollHandle,
    store_loaded: bool,
    load_error: Option<String>,
    save_result: String,
    layout_field: Entity<TextField>,
    variant_field: Entity<TextField>,
    options_field: Entity<TextField>,
    layouts: Vec<Named>,
    variants: Vec<Named>,
    cursors: Vec<Named>,
    catalog_note: String,
    numlock: bool,
    left_handed: bool,
    mouse_natural_scroll: bool,
    middle_click_paste: bool,
    natural_scroll: bool,
    tap_to_click: bool,
    tap_and_drag: bool,
    clickfinger: bool,
    middle_emulation: bool,
    disable_while_typing: bool,
    workspace_swipe: bool,
    swipe_invert: bool,
    swipe_create_new: bool,
    hide_on_key_press: bool,
    sensitivity: f64,
    follow_mouse: i64,
    accel_profile: String,
    mouse_scroll_factor: f64,
    touch_scroll_factor: f64,
    /// The touchpad's own speed; `None` follows `sensitivity` until moved.
    touch_sensitivity: Option<f64>,
    repeat_rate: i64,
    repeat_delay: i64,
    swipe_fingers: i64,
    swipe_distance: i64,
    cursor_theme: String,
    cursor_size: i64,
    cursor_inactive_timeout: i64,
    touchpad_status: String,
    // mouse remapper tab (daemon-owned state over the shell socket)
    mouse_devices: Vec<Value>,
    mouse_maps: serde_json::Map<String, Value>,
    mouse_daemon_seen: bool,
    mouse_error: String,
    capture_for: Option<(String, i64)>,
    capture_wait_click: bool,
    capture_forming: String,
    macro_editor: Option<MacroEditor>,
    macro_key_capture: bool,
    macro_recording: bool,
    macro_action: String,
    macro_modifier_only: String,
    macro_last_at: Option<Instant>,
    record_deadline: Option<Instant>,
    record_supported: bool,
    record_focus: FocusHandle,
}

// --- store helpers ---------------------------------------------------------

fn get_path<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path {
        cur = cur.get(*seg)?;
    }
    Some(cur)
}

fn set_path(root: &mut Value, path: &[&str], val: Value) {
    debug_assert!(!path.is_empty());
    let mut cur = root;
    for seg in &path[..path.len() - 1] {
        if !cur.is_object() {
            *cur = json!({});
        }
        let obj = cur.as_object_mut().expect("object checked above");
        let entry = obj.entry((*seg).to_string()).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        cur = entry;
    }
    if !cur.is_object() {
        *cur = json!({});
    }
    cur.as_object_mut()
        .expect("object checked above")
        .insert(path[path.len() - 1].to_string(), val);
}

fn store_str(store: &Value, path: &[&str]) -> String {
    get_path(store, path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn store_bool(store: &Value, path: &[&str], default: bool) -> bool {
    get_path(store, path)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn store_i64(store: &Value, path: &[&str], default: i64) -> i64 {
    get_path(store, path)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(default)
}

fn store_f64(store: &Value, path: &[&str], default: f64) -> f64 {
    get_path(store, path)
        .and_then(Value::as_f64)
        .unwrap_or(default)
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        let head: String = text.chars().take(max).collect();
        format!("{head}…")
    }
}

fn parse_entries(value: &Value) -> Vec<Named> {
    let mut out = Vec::new();
    let Some(items) = value.as_array() else {
        return out;
    };
    for item in items {
        match item {
            Value::Object(obj) => {
                let code = obj
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&code)
                    .to_string();
                if !code.is_empty() {
                    out.push(Named { code, name });
                }
            }
            Value::String(text) => out.push(Named {
                code: text.clone(),
                name: text.clone(),
            }),
            _ => {}
        }
    }
    out
}

// ── kb_layout / kb_variant / kb_options string model (InputPage.qml) ───────

fn primary_of(text: &str) -> String {
    text.split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn secondary_of(text: &str) -> String {
    let mut parts = text.split(',');
    let _ = parts.next();
    parts.next().unwrap_or_default().trim().to_string()
}

/// One layout slot: its code and the style that stands in its position.
/// Mirrors `Keymap.slots` in the QML keyboard page: the layout and
/// variant strings hold up to four layouts by position ("fr,us,de"),
/// and a blank slot after the first takes its style with it.
fn layout_variant_slots(layouts: &str, variants: &str) -> Vec<(String, String)> {
    let variant_parts: Vec<String> = variants.split(',').map(|p| p.trim().to_string()).collect();
    layouts
        .split(',')
        .enumerate()
        .filter(|(i, code)| *i == 0 || !code.trim().is_empty())
        .map(|(i, code)| {
            (
                code.trim().to_string(),
                variant_parts.get(i).cloned().unwrap_or_default(),
            )
        })
        .collect()
}

fn slots_layout_string(slots: &[(String, String)]) -> String {
    slots
        .iter()
        .map(|(code, _)| code.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// Xkb aligns variants to layouts by position; no style at all anywhere
/// is an empty string.
fn slots_variant_string(slots: &[(String, String)]) -> String {
    if slots.iter().any(|(_, variant)| !variant.is_empty()) {
        slots
            .iter()
            .map(|(_, variant)| variant.as_str())
            .collect::<Vec<_>>()
            .join(",")
    } else {
        String::new()
    }
}

/// The new (layout, variant) strings after the primary or the second
/// layout is picked, keeping every later slot (and its style) the pick
/// does not displace. Mirrors the QML store's layout/second writes:
/// changing the first layout drops a later copy of it, changing the
/// second drops the rest when it clears, and a style belongs to its
/// layout, so a different second layout starts on its default style.
fn apply_layouts_edit(
    old_layouts: &str,
    old_variants: &str,
    primary: &str,
    secondary: &str,
) -> (String, String) {
    let old = layout_variant_slots(old_layouts, old_variants);
    let first_variant = old.first().map(|slot| slot.1.clone()).unwrap_or_default();
    let first_code = old.first().map(|slot| slot.0.clone()).unwrap_or_default();
    let mut slots: Vec<(String, String)> = vec![(primary.to_string(), first_variant)];
    if primary != first_code {
        // The first layout changed: later layouts stand, except a copy
        // of the new first (its style was the first slot's to keep).
        for slot in old.into_iter().skip(1) {
            if slot.0 != primary {
                slots.push(slot);
            }
        }
    } else if !secondary.is_empty() && secondary != primary {
        let second_variant = match old.get(1) {
            Some(slot) if slot.0 == secondary => slot.1.clone(),
            _ => String::new(),
        };
        slots.push((secondary.to_string(), second_variant));
        for slot in old.into_iter().skip(2) {
            if slot.0 != secondary {
                slots.push(slot);
            }
        }
    }
    (slots_layout_string(&slots), slots_variant_string(&slots))
}

/// The layout code in slot `idx` (0-based), "" when absent.
fn slot_layout(text: &str, idx: usize) -> String {
    layout_variant_slots(text, "")
        .get(idx)
        .map(|slot| slot.0.clone())
        .unwrap_or_default()
}

/// Sets (or clears) the layout in slot `idx`, keeping every other
/// slot and each surviving layout's own style. Clearing a slot drops
/// it and everything after it; a code already used by an earlier
/// slot drops the later copy instead of duplicating it.
fn set_layout_slot(layouts: &str, variants: &str, idx: usize, code: &str) -> (String, String) {
    let mut slots = layout_variant_slots(layouts, variants);
    if code.trim().is_empty() {
        slots.truncate(idx);
    } else {
        while slots.len() <= idx {
            slots.push((String::new(), String::new()));
        }
        let variant = if slots[idx].0 == code {
            slots[idx].1.clone()
        } else {
            String::new()
        };
        slots[idx] = (code.to_string(), variant);
        let mut seen: Vec<String> = Vec::new();
        slots.retain(|slot| {
            if slot.0.is_empty() || seen.contains(&slot.0) {
                false
            } else {
                seen.push(slot.0.clone());
                true
            }
        });
    }
    (slots_layout_string(&slots), slots_variant_string(&slots))
}

fn opt_tokens(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

const CAPS_IDS: &[&str] = &["caps:escape", "ctrl:nocaps", "caps:swapescape", "caps:none"];
const COMPOSE_IDS: &[&str] = &["compose:ralt", "compose:menu"];
// grp:caps_toggle is a family member (stripped from Extra) but never
// offered by the Switch seg: the asymmetry is deliberate.
const GRP_IDS: &[&str] = &[
    "grp:alt_shift_toggle",
    "grp:win_space_toggle",
    "grp:caps_toggle",
];
const SWAP_ID: &str = "altwin:swap_alt_win";

fn known_ids() -> Vec<&'static str> {
    CAPS_IDS
        .iter()
        .copied()
        .chain(COMPOSE_IDS.iter().copied())
        .chain(GRP_IDS.iter().copied())
        .chain(std::iter::once(SWAP_ID))
        .collect()
}

/// The first recognised token of a family wins.
fn pick_from(ids: &[&str], options: &str) -> String {
    opt_tokens(options)
        .into_iter()
        .find(|token| ids.contains(&token.as_str()))
        .unwrap_or_default()
}

fn extra_options_str(options: &str) -> String {
    let known = known_ids();
    opt_tokens(options)
        .into_iter()
        .filter(|token| !known.contains(&token.as_str()))
        .collect::<Vec<_>>()
        .join(",")
}

/// Rebuild kb_options with one family replaced; "" drops the family.
fn set_option_str(options: &str, ids: &[&str], value: &str) -> String {
    let mut out: Vec<String> = opt_tokens(options)
        .into_iter()
        .filter(|token| !ids.contains(&token.as_str()))
        .collect();
    if !value.is_empty() {
        out.push(value.to_string());
    }
    out.join(",")
}

/// Extra options edit: known family tokens keep their place, the free
/// text tokens append.
fn set_extra_str(options: &str, text: &str) -> String {
    let known = known_ids();
    let mut keep: Vec<String> = opt_tokens(options)
        .into_iter()
        .filter(|token| known.contains(&token.as_str()))
        .collect();
    keep.extend(opt_tokens(text));
    keep.join(",")
}

fn tokens_equal(a: &str, b: &str) -> bool {
    let mut left = opt_tokens(a);
    let mut right = opt_tokens(b);
    left.sort();
    right.sort();
    left == right
}

/// Xkb variant names repeat the language ("French (AZERTY)"); inside an
/// already-chosen layout keep only the qualifier, capitalised.
fn variant_label(name: &str) -> String {
    if let Some(open) = name.find('(') {
        if name.ends_with(')') && open > 0 {
            let qualifier = name[open + 1..name.len() - 1].trim();
            if !qualifier.is_empty() {
                let mut chars = qualifier.chars();
                if let Some(first) = chars.next() {
                    return first.to_uppercase().collect::<String>() + chars.as_str();
                }
            }
        }
    }
    name.to_string()
}

fn name_in(list: &[Named], code: &str) -> String {
    list.iter()
        .find(|entry| entry.code == code)
        .map(|entry| entry.name.clone())
        .unwrap_or_else(|| code.to_string())
}

fn load_variants(layout: &str) -> Vec<Named> {
    let mut out = vec![Named {
        code: String::new(),
        name: "Default".to_string(),
    }];
    if layout.is_empty() {
        return out;
    }
    if let Ok(value) = backend::run_json(&["desktop", "variants", layout]) {
        out.extend(parse_entries(&value));
    }
    out
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

// ── mouse remapper pure helpers (InputPage.qml mouse tab) ──────────────────

fn button_label(code: i64, labels: Option<&serde_json::Map<String, Value>>) -> String {
    if let Some(labels) = labels {
        if let Some(text) = labels.get(&code.to_string()).and_then(Value::as_str) {
            return text.to_string();
        }
    }
    if (2..=13).contains(&code) {
        let n = match code {
            11 => 10,
            12 => 11,
            13 => 12,
            _ => code - 1,
        };
        return format!("Side {n}");
    }
    if (656..=685).contains(&code) {
        return format!("G{}", code - 655);
    }
    if (183..=194).contains(&code) {
        return format!("F{}", code - 170);
    }
    if code == 148 || code == 149 {
        return format!("G{}", code - 147);
    }
    if code == 202 || code == 203 {
        return format!("G{}", code - 199);
    }
    match code {
        275 => "Side".to_string(),
        276 => "Extra".to_string(),
        277 => "Thumb".to_string(),
        278 => "Thumb 2".to_string(),
        704..=743 => format!("Macro {}", code - 703),
        _ => format!("Button {code}"),
    }
}

fn button_default(code: i64) -> &'static str {
    match code {
        275 => "Back",
        276 => "Forward",
        _ => "",
    }
}

fn binding_text(target: &Value) -> String {
    match target.get("kind").and_then(Value::as_str).unwrap_or("") {
        "disabled" => "Off".to_string(),
        "button" => format!(
            "{} click",
            button_label(
                target.get("button").and_then(Value::as_i64).unwrap_or(0),
                None
            )
        ),
        "sequence" => {
            let len = target
                .get("sequence")
                .and_then(Value::as_array)
                .map(|items| items.len())
                .unwrap_or(0);
            let repeat = target.get("repeat").and_then(Value::as_i64).unwrap_or(1);
            if repeat > 1 {
                format!("{len} steps ×{repeat}")
            } else {
                format!("{len} steps")
            }
        }
        _ => target
            .get("keys")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(Value::as_str)
                    .map(|key| key.to_uppercase())
                    .collect::<Vec<_>>()
                    .join(" + ")
            })
            .unwrap_or_default(),
    }
}

/// KeyEvent tokens (Combos.chordFrom) -> daemon key names; "" refuses.
fn key_token(token: &str) -> String {
    let named = match token {
        "SUPER" => "super",
        "CTRL" => "ctrl",
        "ALT" => "alt",
        "SHIFT" => "shift",
        "Return" => "enter",
        "Space" => "space",
        "Tab" => "tab",
        "BackSpace" => "backspace",
        "Prior" => "pgup",
        "Next" => "pgdn",
        "Left" => "left",
        "Right" => "right",
        "Up" => "up",
        "Down" => "down",
        "Home" => "home",
        "End" => "end",
        "Insert" => "insert",
        "Delete" => "delete",
        "Print" => "print",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    let single = token.len() == 1
        && token
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    let function_key = token.starts_with('F')
        && token[1..].chars().all(|c| c.is_ascii_digit())
        && matches!(token[1..].parse::<u32>(), Ok(1..=12));
    if single || function_key {
        return token.to_lowercase();
    }
    if [
        "minus",
        "equal",
        "bracketleft",
        "bracketright",
        "comma",
        "period",
        "slash",
        "semicolon",
        "apostrophe",
        "backslash",
        "grave",
    ]
    .contains(&token)
    {
        return token.to_string();
    }
    String::new()
}

fn chord_to_keys(chord: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for part in chord.split('+') {
        let key = key_token(part.trim());
        if key.is_empty() {
            return None;
        }
        out.push(key);
    }
    Some(out)
}

fn macro_step_text(step: &Value) -> String {
    let kind = step.get("kind").and_then(Value::as_str).unwrap_or("");
    if kind == "delay" {
        return format!(
            "Wait {} ms",
            step.get("delayMs").and_then(Value::as_i64).unwrap_or(0)
        );
    }
    let keys = step
        .get("keys")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|key| key.to_uppercase())
                .collect::<Vec<_>>()
                .join(" + ")
        })
        .unwrap_or_default();
    let label = match kind {
        "down" => "Key down",
        "up" => "Key up",
        _ => "Tap",
    };
    format!("{label} · {keys}")
}

struct MacroEditor {
    device: String,
    button: i64,
    target: Value,
}

fn touchpad_status_text(value: &Value) -> String {
    match value {
        Value::String(text) if !text.trim().is_empty() => text.trim().to_string(),
        Value::Null => "unknown".to_string(),
        other => other
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| truncate(&other.to_string(), 160)),
    }
}

/// Modifier token for a lone modifier key press (QML modifierKeyToken).
fn modifier_key_token(key: &str) -> &'static str {
    match key.to_lowercase().as_str() {
        "shift" => "SHIFT",
        "control" => "CTRL",
        "alt" => "ALT",
        "super" | "meta" => "SUPER",
        _ => "",
    }
}

/// The forming readout while only modifiers are held (Combos.formingChord).
fn modifier_forming(keystroke: &gpui::Keystroke) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if keystroke.modifiers.platform {
        parts.push("SUPER");
    }
    if keystroke.modifiers.control {
        parts.push("CTRL");
    }
    if keystroke.modifiers.alt {
        parts.push("ALT");
    }
    if keystroke.modifiers.shift {
        parts.push("SHIFT");
    }
    parts.join(" + ")
}

impl InputPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (store, store_loaded, load_error) = match backend::run_json(&["desktop", "get"]) {
            Ok(value) if value.is_object() => (value, true, None),
            Ok(_) => (
                json!({}),
                false,
                Some("desktop get did not return a settings object".to_string()),
            ),
            Err(err) => (json!({}), false, Some(err)),
        };
        let input = |key: &'static str| ["desktop", "input", key];
        let cursor = |key: &'static str| ["desktop", "cursor", key];

        let kb_layout = store_str(&store, &input("kbLayout"));
        let kb_variant = store_str(&store, &input("kbVariant"));
        let kb_options = store_str(&store, &input("kbOptions"));
        let primary_layout = kb_layout
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();

        let make_field = |cx: &mut Context<Self>, placeholder: &'static str, text: &str| {
            let text = text.to_string();
            cx.new(move |cx| {
                let mut field = TextField::new(cx, placeholder);
                field.text = text;
                field
            })
        };
        let layout_field = make_field(cx, t("us"), &kb_layout);
        let variant_field = make_field(cx, t("Default (empty)"), &kb_variant);
        let options_field = make_field(
            cx,
            "raw xkb options, comma separated",
            &extra_options_str(&kb_options),
        );
        let secondary_layout_initial = secondary_of(&kb_layout);
        let second_variants = if secondary_layout_initial.is_empty() {
            load_variants("")
        } else {
            load_variants(&secondary_layout_initial)
        };
        let third_variants = load_variants(&slot_layout(&kb_layout, 2));
        let fourth_variants = load_variants(&slot_layout(&kb_layout, 3));
        let cat_filter = cx.new(|cx| TextField::new(cx, "Filter\u{2026}"));
        let cat_filter_sub = cx.observe(&cat_filter, |_this, _entity, cx| {
            cx.notify();
        });
        let cat_submit_sub = cx.subscribe(
            &cat_filter,
            |this: &mut Self, _field, _event: &Submitted, cx| {
                this.pick_first_cat(cx);
            },
        );

        let mut catalog_note = String::new();
        let layouts = match backend::run_json(&["desktop", "layouts"]) {
            Ok(value) => parse_entries(&value),
            Err(err) => {
                catalog_note = format!("layouts unavailable: {err}");
                Vec::new()
            }
        };
        let variants = load_variants(&primary_layout);
        let mut cursors = vec![Named {
            code: "DYNAMIC".to_string(),
            name: "DYNAMIC (follow the wallpaper)".to_string(),
        }];
        match backend::run_json(&["desktop", "cursors"]) {
            Ok(value) => {
                for entry in parse_entries(&value) {
                    if entry.code != "DYNAMIC" {
                        cursors.push(entry);
                    }
                }
            }
            Err(err) => {
                if catalog_note.is_empty() {
                    catalog_note = format!("cursor themes unavailable: {err}");
                }
            }
        }

        let mut cursor_theme = store_str(&store, &cursor("theme"));
        if cursor_theme.is_empty() {
            cursor_theme = "DYNAMIC".to_string();
        }

        let (record_caps, _dead) = crate::page_window::load_gate_snapshot();
        let record_supported_flag = record_caps
            .get("submap")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let record_focus_handle = cx.focus_handle();
        let committed = store.clone();
        let page = InputPage {
            tab: Tab::Keyboard,
            scroll: ScrollHandle::new(),
            store_loaded,
            load_error,
            save_result: String::new(),
            layout_field,
            variant_field,
            options_field,
            layouts,
            variants,
            cursors,
            catalog_note,
            numlock: store_bool(&store, &input("numlockByDefault"), false),
            left_handed: store_bool(&store, &input("leftHanded"), false),
            mouse_natural_scroll: store_bool(&store, &input("mouseNaturalScroll"), false),
            middle_click_paste: store_bool(&store, &input("middleClickPaste"), true),
            natural_scroll: store_bool(&store, &input("naturalScroll"), false),
            tap_to_click: store_bool(&store, &input("tapToClick"), true),
            tap_and_drag: store_bool(&store, &input("tapAndDrag"), true),
            clickfinger: store_bool(&store, &input("clickfinger"), true),
            middle_emulation: store_bool(&store, &input("middleEmulation"), false),
            disable_while_typing: store_bool(&store, &input("disableWhileTyping"), true),
            workspace_swipe: store_bool(&store, &input("workspaceSwipe"), false),
            swipe_invert: store_bool(&store, &input("swipeInvert"), true),
            swipe_create_new: store_bool(&store, &input("swipeCreateNew"), true),
            hide_on_key_press: store_bool(&store, &cursor("hideOnKeyPress"), false),
            sensitivity: store_f64(&store, &input("sensitivity"), 0.0).clamp(-1.0, 1.0),
            follow_mouse: store_i64(&store, &input("followMouse"), 1),
            accel_profile: store_str(&store, &input("accelProfile")),
            mouse_scroll_factor: round1(store_f64(&store, &input("mouseScrollFactor"), 1.0))
                .clamp(0.2, 3.0),
            touch_scroll_factor: round1(store_f64(&store, &input("touchScrollFactor"), 1.0))
                .clamp(0.2, 3.0),
            touch_sensitivity: get_path(&store, &input("touchSensitivity"))
                .and_then(Value::as_f64)
                .map(|v| v.clamp(-1.0, 1.0)),
            repeat_rate: store_i64(&store, &input("repeatRate"), 25),
            repeat_delay: store_i64(&store, &input("repeatDelay"), 600),
            swipe_fingers: store_i64(&store, &input("swipeFingers"), 3),
            swipe_distance: store_i64(&store, &input("swipeDistance"), 300),
            cursor_theme,
            cursor_size: store_i64(&store, &cursor("size"), 24),
            cursor_inactive_timeout: store_i64(&store, &cursor("inactiveTimeout"), 0),
            touchpad_status: "unknown".to_string(),
            mouse_devices: Vec::new(),
            mouse_maps: serde_json::Map::new(),
            mouse_daemon_seen: false,
            mouse_error: String::new(),
            capture_for: None,
            capture_wait_click: false,
            capture_forming: String::new(),
            macro_editor: None,
            macro_key_capture: false,
            macro_recording: false,
            macro_action: "tap".to_string(),
            macro_modifier_only: String::new(),
            macro_last_at: None,
            record_deadline: None,
            record_supported: record_supported_flag,
            record_focus: record_focus_handle,
            committed,
            kb_options_full: kb_options.clone(),
            keymap_state: String::new(),
            keymap_clear_at: None,
            second_variants,
            third_variants,
            fourth_variants,
            cat_kind: None,
            cat_filter,
            _cat_filter_sub: cat_filter_sub,
            _cat_submit_sub: cat_submit_sub,
            cat_scroll: ScrollHandle::new(),
            store,
        };
        crate::live::subscribe_topic(cx, "mouse", "input", |this, cx, frame| {
            this.apply_mouse_frame(cx, &frame);
        });
        crate::live::poll_ticks_gated(cx, Duration::from_millis(500), "input", |this, cx| {
            if this.keymap_clear_at.is_some_and(|at| Instant::now() >= at) {
                this.keymap_clear_at = None;
                if this.keymap_state == "ok" || this.keymap_state == "err" {
                    this.keymap_state = String::new();
                }
                cx.notify();
            }
            if this.record_deadline.is_some_and(|at| Instant::now() >= at) && this.capturing() {
                if this.macro_key_capture || this.macro_recording {
                    this.stop_macro_capture(cx);
                } else {
                    this.stop_bind(cx, false, "");
                }
            }
        });
        page
    }

    // --- state sync / persistence ------------------------------------------

    fn sync_store(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout_field.read(cx).text.clone();
        let variant = self.variant_field.read(cx).text.clone();
        let options = set_extra_str(&self.kb_options_full, &self.options_field.read(cx).text);
        self.kb_options_full = options.clone();
        let input = |key: &'static str| ["desktop", "input", key];
        set_path(&mut self.store, &input("kbLayout"), json!(layout));
        set_path(&mut self.store, &input("kbVariant"), json!(variant));
        set_path(&mut self.store, &input("kbOptions"), json!(options));
        set_path(
            &mut self.store,
            &input("numlockByDefault"),
            json!(self.numlock),
        );
        set_path(
            &mut self.store,
            &input("sensitivity"),
            json!(self.sensitivity),
        );
        set_path(
            &mut self.store,
            &input("followMouse"),
            json!(self.follow_mouse),
        );
        set_path(
            &mut self.store,
            &input("accelProfile"),
            json!(self.accel_profile),
        );
        set_path(
            &mut self.store,
            &input("leftHanded"),
            json!(self.left_handed),
        );
        set_path(
            &mut self.store,
            &input("mouseNaturalScroll"),
            json!(self.mouse_natural_scroll),
        );
        set_path(
            &mut self.store,
            &input("mouseScrollFactor"),
            json!(self.mouse_scroll_factor),
        );
        set_path(
            &mut self.store,
            &input("middleClickPaste"),
            json!(self.middle_click_paste),
        );
        set_path(
            &mut self.store,
            &input("naturalScroll"),
            json!(self.natural_scroll),
        );
        set_path(
            &mut self.store,
            &input("tapToClick"),
            json!(self.tap_to_click),
        );
        set_path(
            &mut self.store,
            &input("tapAndDrag"),
            json!(self.tap_and_drag),
        );
        set_path(
            &mut self.store,
            &input("clickfinger"),
            json!(self.clickfinger),
        );
        set_path(
            &mut self.store,
            &input("middleEmulation"),
            json!(self.middle_emulation),
        );
        set_path(
            &mut self.store,
            &input("touchScrollFactor"),
            json!(self.touch_scroll_factor),
        );
        // Unset writes null, never the followed sensitivity: moving
        // the mouse slider must not materialize a touchpad value.
        set_path(
            &mut self.store,
            &input("touchSensitivity"),
            match self.touch_sensitivity {
                Some(v) => json!(v),
                None => Value::Null,
            },
        );
        set_path(
            &mut self.store,
            &input("disableWhileTyping"),
            json!(self.disable_while_typing),
        );
        set_path(
            &mut self.store,
            &input("repeatRate"),
            json!(self.repeat_rate),
        );
        set_path(
            &mut self.store,
            &input("repeatDelay"),
            json!(self.repeat_delay),
        );
        set_path(
            &mut self.store,
            &input("workspaceSwipe"),
            json!(self.workspace_swipe),
        );
        set_path(
            &mut self.store,
            &input("swipeFingers"),
            json!(self.swipe_fingers),
        );
        set_path(
            &mut self.store,
            &input("swipeInvert"),
            json!(self.swipe_invert),
        );
        set_path(
            &mut self.store,
            &input("swipeCreateNew"),
            json!(self.swipe_create_new),
        );
        set_path(
            &mut self.store,
            &input("swipeDistance"),
            json!(self.swipe_distance),
        );
        let cursor = |key: &'static str| ["desktop", "cursor", key];
        set_path(&mut self.store, &cursor("theme"), json!(self.cursor_theme));
        set_path(&mut self.store, &cursor("size"), json!(self.cursor_size));
        set_path(
            &mut self.store,
            &cursor("inactiveTimeout"),
            json!(self.cursor_inactive_timeout),
        );
        set_path(
            &mut self.store,
            &cursor("hideOnKeyPress"),
            json!(self.hide_on_key_press),
        );
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.store_loaded {
            let detail = self
                .load_error
                .clone()
                .unwrap_or_else(|| "settings did not load".to_string());
            self.save_result = format!("Save refused: {detail}");
            cx.notify();
            return;
        }
        self.sync_store(cx);
        let payload = serde_json::to_string(&self.store).unwrap_or_default();
        self.save_result = match backend::run(&["desktop", "save", &payload]) {
            Ok(_) => {
                self.committed = self.store.clone();
                "Saved. Settings applied live.".to_string()
            }
            Err(err) => format!("Save failed: {err}"),
        };
        cx.notify();
    }

    /// The canonical kb_options the draft would save right now.
    fn canonical_options(&self, cx: &mut Context<Self>) -> String {
        set_extra_str(
            &self.kb_options_full,
            &self.options_field.read(cx).text.clone(),
        )
    }

    /// Keyboard keys saved? (QML kbClean: draft equals committed.)
    fn kb_clean(&self, cx: &mut Context<Self>) -> bool {
        let input = |key: &'static str| ["desktop", "input", key];
        self.layout_field.read(cx).text.clone() == store_str(&self.committed, &input("kbLayout"))
            && self.variant_field.read(cx).text.clone()
                == store_str(&self.committed, &input("kbVariant"))
            && tokens_equal(
                &self.canonical_options(cx),
                &store_str(&self.committed, &input("kbOptions")),
            )
    }

    fn apply_keymap(&mut self, cx: &mut Context<Self>) {
        if !self.kb_clean(cx) {
            return;
        }
        let layout_raw = self.layout_field.read(cx).text.clone();
        let variant = self.variant_field.read(cx).text.clone();
        let options = self.canonical_options(cx);
        let joined = layout_raw
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        let layout = if joined.is_empty() {
            "us".to_string()
        } else {
            joined
        };
        let output = Command::new("redku-host")
            .args(["keymap", "apply", &layout, &variant, &options])
            .output();
        self.keymap_state = match output {
            Ok(output) if output.status.success() => "ok".to_string(),
            _ => "err".to_string(),
        };
        self.keymap_clear_at = Some(Instant::now() + Duration::from_secs(6));
        cx.notify();
    }

    // --- touchpad live state (wm.act, not the store) ------------------------

    fn refresh_touchpad_status(&mut self) {
        let args = json!({"action": "input.touchpad", "args": ["status"]});
        self.touchpad_status = match backend::daemon_call("wm.act", Some(&args)) {
            Ok(value) => touchpad_status_text(&value),
            Err(err) => format!("unavailable: {err}"),
        };
    }

    fn touchpad_set(&mut self, mode: &str, cx: &mut Context<Self>) {
        let args = json!({"action": "input.touchpad", "args": [mode]});
        match backend::daemon_call("wm.act", Some(&args)) {
            Ok(_) => self.refresh_touchpad_status(),
            Err(err) => self.touchpad_status = format!("{mode} failed: {err}"),
        }
        cx.notify();
    }

    // --- mouse tab (simplified) ---------------------------------------------

    fn capturing(&self) -> bool {
        self.capture_for.is_some() || self.macro_key_capture || self.macro_recording
    }

    fn apply_mouse_frame(&mut self, cx: &mut Context<Self>, frame: &Value) {
        let Some(devices) = frame.get("devices").and_then(Value::as_array) else {
            return;
        };
        self.mouse_daemon_seen = true;
        self.mouse_devices = devices.clone();
        if let Some(maps) = frame.get("maps").and_then(Value::as_object) {
            self.mouse_maps = maps.clone();
        }
        if let Some(pressed) = frame.get("pressed") {
            if self.capturing() && self.capture_wait_click {
                let device = pressed
                    .get("device")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let button = pressed.get("button").and_then(Value::as_i64).unwrap_or(0);
                if device.is_empty() && button == 0 {
                    // Waiter expired: re-arm until press or cancel.
                    self.mouse_send(cx, "mouse.capture", json!({"timeoutMs": 8000}));
                    return;
                }
                self.capture_for = Some((device, button));
                self.capture_wait_click = false;
            }
        }
        cx.notify();
    }

    fn mouse_send(&mut self, cx: &mut Context<Self>, method: &str, args: Value) {
        let method_owned = method.to_string();
        backend::spawn_daemon_call(
            cx,
            method.to_string(),
            Some(args),
            move |this, cx, result| {
                match result {
                    Ok(res) => {
                        this.mouse_error.clear();
                        if res.get("devices").is_some() {
                            this.apply_mouse_frame(cx, &res);
                        }
                    }
                    Err(err) => {
                        let stripped = err
                            .strip_prefix(&format!("{method_owned}: "))
                            .map(str::to_string);
                        let message = stripped.unwrap_or(err);
                        this.mouse_error = if message.is_empty() {
                            "The mouse remapper refused the change.".to_string()
                        } else {
                            message
                        };
                    }
                }
                cx.notify();
            },
        );
    }

    fn enter_record_submap(&mut self, cx: &mut Context<Self>) {
        if self.record_supported {
            backend::spawn_daemon_call(
                cx,
                "wm.act".to_string(),
                Some(json!({"action": "submap.enter", "args": ["record"]})),
                |_this, _cx, _result| {},
            );
        }
    }

    fn exit_record_submap(&mut self, cx: &mut Context<Self>) {
        if self.record_supported {
            backend::spawn_daemon_call(
                cx,
                "wm.act".to_string(),
                Some(json!({"action": "submap.reset", "args": []})),
                |_this, _cx, _result| {},
            );
        }
    }

    fn arm_record_deadline(&mut self) {
        self.record_deadline = Some(Instant::now() + Duration::from_secs(12));
    }

    fn focus_recorder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.record_focus.clone();
        window.focus(&handle, cx);
    }

    fn start_bind(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        device: String,
        button: i64,
    ) {
        self.capture_for = Some((device, button));
        self.capture_wait_click = false;
        self.capture_forming = String::new();
        self.enter_record_submap(cx);
        self.arm_record_deadline();
        self.focus_recorder(window, cx);
        cx.notify();
    }

    fn start_detect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_for = Some((String::new(), 0));
        self.capture_wait_click = true;
        self.capture_forming = String::new();
        self.mouse_send(cx, "mouse.capture", json!({"timeoutMs": 8000}));
        self.enter_record_submap(cx);
        self.arm_record_deadline();
        self.focus_recorder(window, cx);
        cx.notify();
    }

    fn stop_bind(&mut self, cx: &mut Context<Self>, commit: bool, chord: &str) {
        self.record_deadline = None;
        self.exit_record_submap(cx);
        let captured = self.capture_for.take();
        self.capture_wait_click = false;
        self.capture_forming = String::new();
        let Some((device, button)) = captured else {
            cx.notify();
            return;
        };
        if !commit {
            cx.notify();
            return;
        }
        let Some(keys) = chord_to_keys(chord) else {
            self.mouse_error = "That key is outside the bindable set.".to_string();
            cx.notify();
            return;
        };
        self.mouse_send(
            cx,
            "mouse.map",
            json!({"device": device, "button": button,
                   "target": {"kind": "chord", "keys": keys}}),
        );
        cx.notify();
    }

    fn clear_binding(&mut self, cx: &mut Context<Self>, device: &str, button: i64) {
        self.mouse_send(
            cx,
            "mouse.map",
            json!({"device": device, "button": button, "target": null}),
        );
    }

    fn mouse_device(&self, device: &str) -> Option<&Value> {
        self.mouse_devices
            .iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(device))
    }

    fn mouse_display_name(&self, device: &str) -> String {
        match self.mouse_device(device) {
            Some(dev) => {
                let brand = dev.get("brand").and_then(Value::as_str).unwrap_or("");
                let model = dev.get("model").and_then(Value::as_str).unwrap_or("");
                if !brand.is_empty() && !model.is_empty() {
                    format!("{brand} \u{00b7} {model}")
                } else {
                    let name = dev.get("name").and_then(Value::as_str).unwrap_or("");
                    if name.is_empty() {
                        device.to_string()
                    } else {
                        name.to_string()
                    }
                }
            }
            None => device.to_string(),
        }
    }

    fn button_label_dev(&self, code: i64, device: &str) -> String {
        let labels = self
            .mouse_device(device)
            .and_then(|dev| dev.get("labels"))
            .and_then(Value::as_object);
        button_label(code, labels)
    }

    fn map_for(&self, device: &str, code: i64) -> Option<Value> {
        self.mouse_maps
            .get(device)
            .and_then(|entry| entry.get(code.to_string()))
            .cloned()
    }

    fn target_text(&self, device: &str, code: i64) -> String {
        match self.map_for(device, code) {
            Some(target) => binding_text(&target),
            None => {
                let default = button_default(code);
                if default.is_empty() {
                    "Default".to_string()
                } else {
                    format!("Default ({default})")
                }
            }
        }
    }

    // -- macro editor ---------------------------------------------------------

    fn open_macro(&mut self, cx: &mut Context<Self>, device: &str, button: i64) {
        let target = match self.map_for(device, button) {
            Some(current) if current.get("kind").and_then(Value::as_str) == Some("sequence") => {
                current
            }
            _ => json!({"kind": "sequence", "sequence": [], "repeat": 1, "cancelOnRelease": false}),
        };
        self.macro_editor = Some(MacroEditor {
            device: device.to_string(),
            button,
            target,
        });
        cx.notify();
    }

    fn macro_sequence_len(&self) -> usize {
        self.macro_editor
            .as_ref()
            .and_then(|editor| editor.target.get("sequence"))
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap_or(0)
    }

    fn add_macro_step(&mut self, cx: &mut Context<Self>, step: Value) {
        if let Some(editor) = &mut self.macro_editor {
            if let Some(seq) = editor
                .target
                .get_mut("sequence")
                .and_then(Value::as_array_mut)
            {
                seq.push(step);
            }
        }
        cx.notify();
    }

    fn remove_macro_step(&mut self, cx: &mut Context<Self>, index: usize) {
        if let Some(editor) = &mut self.macro_editor {
            if let Some(seq) = editor
                .target
                .get_mut("sequence")
                .and_then(Value::as_array_mut)
            {
                if index < seq.len() {
                    seq.remove(index);
                }
            }
        }
        cx.notify();
    }

    fn move_macro_step(&mut self, cx: &mut Context<Self>, index: usize, delta: i64) {
        if let Some(editor) = &mut self.macro_editor {
            if let Some(seq) = editor
                .target
                .get_mut("sequence")
                .and_then(Value::as_array_mut)
            {
                let len = seq.len() as i64;
                let other = index as i64 + delta;
                if other < 0 || other >= len {
                    return;
                }
                let step = seq.remove(index);
                seq.insert(other as usize, step);
            }
        }
        cx.notify();
    }

    fn adjust_macro_delay(&mut self, cx: &mut Context<Self>, index: usize, delta: i64) {
        if let Some(editor) = &mut self.macro_editor {
            if let Some(step) = editor
                .target
                .get_mut("sequence")
                .and_then(Value::as_array_mut)
                .and_then(|seq| seq.get_mut(index))
            {
                let current = step.get("delayMs").and_then(Value::as_i64).unwrap_or(100);
                let next = (current + delta).clamp(10, 60000);
                step.as_object_mut()
                    .expect("delay step object")
                    .insert("delayMs".to_string(), json!(next));
            }
        }
        cx.notify();
    }

    fn set_macro_repeat(&mut self, cx: &mut Context<Self>, delta: i64) {
        if let Some(editor) = &mut self.macro_editor {
            let current = editor
                .target
                .get("repeat")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            let next = (current + delta).clamp(1, 100);
            editor
                .target
                .as_object_mut()
                .expect("macro target object")
                .insert("repeat".to_string(), json!(next));
        }
        cx.notify();
    }

    fn toggle_macro_release(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.macro_editor {
            let current = editor
                .target
                .get("cancelOnRelease")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            editor
                .target
                .as_object_mut()
                .expect("macro target object")
                .insert("cancelOnRelease".to_string(), json!(!current));
        }
        cx.notify();
    }

    fn start_macro_key(&mut self, window: &mut Window, cx: &mut Context<Self>, action: &str) {
        self.macro_action = action.to_string();
        self.macro_key_capture = true;
        self.macro_recording = false;
        self.capture_forming = String::new();
        self.macro_modifier_only = String::new();
        self.enter_record_submap(cx);
        self.arm_record_deadline();
        self.focus_recorder(window, cx);
        cx.notify();
    }

    fn start_macro_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.macro_editor {
            if let Some(seq) = editor
                .target
                .get_mut("sequence")
                .and_then(Value::as_array_mut)
            {
                seq.clear();
            }
        }
        self.macro_recording = true;
        self.macro_key_capture = false;
        self.capture_forming = String::new();
        self.macro_last_at = Some(Instant::now());
        self.macro_modifier_only = String::new();
        self.enter_record_submap(cx);
        self.arm_record_deadline();
        self.focus_recorder(window, cx);
        cx.notify();
    }

    fn stop_macro_capture(&mut self, cx: &mut Context<Self>) {
        self.record_deadline = None;
        self.exit_record_submap(cx);
        self.macro_key_capture = false;
        self.macro_recording = false;
        self.capture_forming = String::new();
        self.macro_modifier_only = String::new();
        cx.notify();
    }

    fn accept_macro_chord(&mut self, cx: &mut Context<Self>, chord: &str) {
        self.macro_modifier_only = String::new();
        let Some(keys) = chord_to_keys(chord) else {
            self.mouse_error = "That key is outside the bindable set.".to_string();
            cx.notify();
            return;
        };
        if self.macro_recording {
            let now = Instant::now();
            if self.macro_sequence_len() > 0 {
                if let Some(last) = self.macro_last_at {
                    let delay = now.duration_since(last).as_millis().clamp(1, 60000) as i64;
                    self.add_macro_step(cx, json!({"kind": "delay", "delayMs": delay}));
                }
            }
            self.add_macro_step(cx, json!({"kind": "tap", "keys": keys}));
            self.macro_last_at = Some(now);
            self.arm_record_deadline();
            cx.notify();
            return;
        }
        let action = self.macro_action.clone();
        self.add_macro_step(cx, json!({"kind": action, "keys": keys}));
        self.stop_macro_capture(cx);
    }

    fn save_macro(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.macro_editor.take() else {
            return;
        };
        if editor
            .target
            .get("sequence")
            .and_then(Value::as_array)
            .is_some_and(|seq| seq.is_empty())
        {
            return;
        }
        self.mouse_send(
            cx,
            "mouse.map",
            json!({"device": editor.device, "button": editor.button, "target": editor.target}),
        );
        cx.notify();
    }

    fn test_macro(&mut self, cx: &mut Context<Self>) {
        if self.macro_sequence_len() == 0 {
            return;
        }
        if let Some(editor) = &self.macro_editor {
            let target = editor.target.clone();
            self.mouse_send(cx, "mouse.test", json!({"target": target}));
        }
    }

    fn add_macro_delay(&mut self, cx: &mut Context<Self>) {
        self.add_macro_step(cx, json!({"kind": "delay", "delayMs": 100}));
    }

    // -- recorder keys --------------------------------------------------------

    fn on_record_key(&mut self, event: &gpui::KeyDownEvent, cx: &mut Context<Self>) {
        if !self.capturing() {
            return;
        }
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        if event.keystroke.key == "escape" {
            if self.macro_key_capture || self.macro_recording {
                self.stop_macro_capture(cx);
            } else {
                self.stop_bind(cx, false, "");
            }
            return;
        }
        if self.capture_wait_click {
            return;
        }
        let chord = crate::page_keybinds::chord_from(&event.keystroke);
        self.capture_forming = match &chord {
            Some(_) => String::new(),
            None => modifier_forming(&event.keystroke),
        };
        let Some(chord) = chord else {
            if self.macro_key_capture || self.macro_recording {
                let modifier = modifier_key_token(&event.keystroke.key);
                self.macro_modifier_only =
                    if !modifier.is_empty() && self.capture_forming == modifier {
                        modifier.to_string()
                    } else {
                        String::new()
                    };
            }
            cx.notify();
            return;
        };
        self.macro_modifier_only = String::new();
        if self.macro_key_capture || self.macro_recording {
            self.accept_macro_chord(cx, &chord);
        } else {
            self.stop_bind(cx, true, &chord);
        }
    }

    fn on_record_key_up(&mut self, event: &gpui::KeyUpEvent, cx: &mut Context<Self>) {
        if !(self.macro_key_capture || self.macro_recording) {
            return;
        }
        cx.stop_propagation();
        let modifier = modifier_key_token(&event.keystroke.key);
        if !modifier.is_empty() && modifier == self.macro_modifier_only {
            self.capture_forming = String::new();
            let held = modifier.to_string();
            self.accept_macro_chord(cx, &held);
        }
    }

    // --- toggle / step dispatch ----------------------------------------------

    fn toggle_value(&self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::Numlock => self.numlock,
            Toggle::LeftHanded => self.left_handed,
            Toggle::MouseNaturalScroll => self.mouse_natural_scroll,
            Toggle::MiddleClickPaste => self.middle_click_paste,
            Toggle::NaturalScroll => self.natural_scroll,
            Toggle::TapToClick => self.tap_to_click,
            Toggle::TapAndDrag => self.tap_and_drag,
            Toggle::Clickfinger => self.clickfinger,
            Toggle::MiddleEmulation => self.middle_emulation,
            Toggle::DisableWhileTyping => self.disable_while_typing,
            Toggle::WorkspaceSwipe => self.workspace_swipe,
            Toggle::SwipeInvert => self.swipe_invert,
            Toggle::SwipeCreateNew => self.swipe_create_new,
            Toggle::HideOnKeyPress => self.hide_on_key_press,
        }
    }

    fn set_toggle(&mut self, toggle: Toggle, value: bool) {
        match toggle {
            Toggle::Numlock => self.numlock = value,
            Toggle::LeftHanded => self.left_handed = value,
            Toggle::MouseNaturalScroll => self.mouse_natural_scroll = value,
            Toggle::MiddleClickPaste => self.middle_click_paste = value,
            Toggle::NaturalScroll => self.natural_scroll = value,
            Toggle::TapToClick => self.tap_to_click = value,
            Toggle::TapAndDrag => self.tap_and_drag = value,
            Toggle::Clickfinger => self.clickfinger = value,
            Toggle::MiddleEmulation => self.middle_emulation = value,
            Toggle::DisableWhileTyping => self.disable_while_typing = value,
            Toggle::WorkspaceSwipe => self.workspace_swipe = value,
            Toggle::SwipeInvert => self.swipe_invert = value,
            Toggle::SwipeCreateNew => self.swipe_create_new = value,
            Toggle::HideOnKeyPress => self.hide_on_key_press = value,
        }
    }

    fn apply_toggle(&mut self, toggle: Toggle, cx: &mut Context<Self>) {
        let value = !self.toggle_value(toggle);
        self.set_toggle(toggle, value);
        cx.notify();
    }

    fn apply_step(&mut self, step: Step, dir: i64, cx: &mut Context<Self>) {
        match step {
            Step::CursorSize => {
                self.cursor_size = (self.cursor_size + dir * 2).clamp(12, 64);
            }
            Step::CursorInactiveTimeout => {
                self.cursor_inactive_timeout = (self.cursor_inactive_timeout + dir).clamp(0, 30);
            }
            Step::RepeatRate => {
                self.repeat_rate = (self.repeat_rate + dir).clamp(1, 100);
            }
            Step::RepeatDelay => {
                self.repeat_delay = (self.repeat_delay + dir * 50).clamp(100, 2000);
            }
            Step::SwipeDistance => {
                self.swipe_distance = (self.swipe_distance + dir * 50).clamp(100, 600);
            }
            Step::MouseScrollFactor => {
                self.mouse_scroll_factor =
                    round1((self.mouse_scroll_factor + dir as f64 * 0.2).clamp(0.2, 3.0));
            }
            Step::TouchScrollFactor => {
                self.touch_scroll_factor =
                    round1((self.touch_scroll_factor + dir as f64 * 0.2).clamp(0.2, 3.0));
            }
        }
        cx.notify();
    }

    // --- control builders ------------------------------------------------------

    fn action_button<F>(
        cx: &mut Context<Self>,
        id: impl Into<gpui::ElementId>,
        label: &str,
        primary: bool,
        handler: F,
    ) -> gpui::Stateful<gpui::Div>
    where
        F: Fn(&mut Self, &mut Context<Self>) + 'static,
    {
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(if primary {
                rgba(0x7aa2f7ff)
            } else {
                rgba(0x2a2e3aff)
            })
            .text_color(if primary {
                rgba(0x10131aff)
            } else {
                rgba(0xe6e9f0ff)
            })
            .on_click(cx.listener(move |this, _event, _window, cx| handler(this, cx)))
            .child(label.to_string())
    }

    fn section(title: &str, rows: Vec<gpui::AnyElement>) -> gpui::AnyElement {
        let mut col = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_md()
            .border_1()
            .border_color(rgba(0x2a2e3aff))
            .bg(rgba(0x1f232eff))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(0x7aa2f7))
                    .child(title.to_string()),
            );
        for row in rows {
            col = col.child(row);
        }
        col.into_any()
    }

    fn setting_row(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_color(rgba(0xe6e9f0ff)).child(label.to_string()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .whitespace_normal()
                            .text_color(rgba(0x9aa5ceff))
                            .child(desc.to_string()),
                    ),
            )
            .child(control)
            .into_any()
    }

    fn toggle_row(
        &self,
        cx: &mut Context<Self>,
        toggle: Toggle,
        label: &str,
        desc: &str,
    ) -> gpui::AnyElement {
        let on = self.toggle_value(toggle);
        let mut pill = div()
            .id(("input-toggle", toggle as u64))
            .w(px(48.))
            .h(px(26.))
            .px_1()
            .py_1()
            .flex()
            .items_center()
            .rounded_md()
            .cursor_pointer()
            .bg(if on {
                rgba(0x7aa2f7ff)
            } else {
                rgba(0x2a2e3aff)
            });
        pill = if on {
            pill.justify_end()
        } else {
            pill.justify_start()
        };
        let pill = pill
            .child(div().w(px(20.)).h_full().rounded_md().bg(rgba(0xe6e9f0ff)))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.apply_toggle(toggle, cx);
            }));
        Self::setting_row(label, desc, pill.into_any())
    }

    fn stepper(
        &self,
        cx: &mut Context<Self>,
        label: &str,
        desc: &str,
        step: Step,
        value_text: &str,
    ) -> gpui::AnyElement {
        let control = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(Self::action_button(
                cx,
                ("step-minus", step as u64),
                "-",
                false,
                move |this, cx| this.apply_step(step, -1, cx),
            ))
            .child(
                div()
                    .w(px(76.))
                    .flex()
                    .justify_center()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(value_text.to_string()),
            )
            .child(Self::action_button(
                cx,
                ("step-plus", step as u64),
                "+",
                false,
                move |this, cx| this.apply_step(step, 1, cx),
            ));
        Self::setting_row(label, desc, control.into_any())
    }

    #[allow(clippy::too_many_arguments)] // one row-builder per segmented int setting; call sites stay readable
    fn seg_int(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        label: &str,
        desc: &str,
        options: &[(&str, i64)],
        selected: i64,
        key: SegInt,
    ) -> gpui::AnyElement {
        let mut row = div().flex().flex_wrap().gap_2().flex_none();
        for (index, (text, value)) in options.iter().enumerate() {
            let value = *value;
            let active = value == selected;
            row = row.child(
                div()
                    .id((prefix, index as u64))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        rgba(0x7aa2f7ff)
                    } else {
                        rgba(0x2a2e3aff)
                    })
                    .text_color(if active {
                        rgba(0x10131aff)
                    } else {
                        rgba(0xe6e9f0ff)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        match key {
                            SegInt::FollowMouse => this.follow_mouse = value,
                            SegInt::SwipeFingers => this.swipe_fingers = value,
                        }
                        cx.notify();
                    }))
                    .child(text.to_string()),
            );
        }
        Self::setting_row(label, desc, row.into_any())
    }

    fn set_text(field: &Entity<TextField>, text: &str, cx: &mut Context<Self>) {
        field.update(cx, |tf, _cx| tf.text = text.to_string());
    }

    fn refresh_extra_field(&mut self, cx: &mut Context<Self>) {
        let extra = extra_options_str(&self.kb_options_full);
        Self::set_text(&self.options_field.clone(), &extra, cx);
    }

    fn set_family_option(&mut self, cx: &mut Context<Self>, ids: &[&str], value: &str) {
        self.kb_options_full = set_option_str(&self.kb_options_full, ids, value);
        self.refresh_extra_field(cx);
        cx.notify();
    }

    fn set_caps_option(&mut self, cx: &mut Context<Self>, key: String) {
        self.set_family_option(cx, CAPS_IDS, &key);
    }

    fn set_compose_option(&mut self, cx: &mut Context<Self>, key: String) {
        self.set_family_option(cx, COMPOSE_IDS, &key);
    }

    fn set_grp_option(&mut self, cx: &mut Context<Self>, key: String) {
        self.set_family_option(cx, GRP_IDS, &key);
    }

    /// A second layout nobody can reach locks people out at the login
    /// screen; only add a switch key when no grp: token is set.
    fn ensure_switch_key(&mut self, cx: &mut Context<Self>) {
        if opt_tokens(&self.kb_options_full)
            .iter()
            .any(|token| token.starts_with("grp:"))
        {
            return;
        }
        self.set_family_option(cx, GRP_IDS, "grp:alt_shift_toggle");
    }

    /// QML setLayouts: swap the leading comma halves, keep a secondary
    /// variant only while its layout survives, and keep every later
    /// slot the pick does not displace.
    fn apply_set_layouts(&mut self, cx: &mut Context<Self>, primary: &str, secondary: &str) {
        let layout_text = self.layout_field.read(cx).text.clone();
        let variant_text = self.variant_field.read(cx).text.clone();
        let old_secondary = secondary_of(&layout_text);
        let (layout_value, variant_value) =
            apply_layouts_edit(&layout_text, &variant_text, primary, secondary);
        Self::set_text(&self.layout_field.clone(), &layout_value, cx);
        Self::set_text(&self.variant_field.clone(), &variant_value, cx);
        self.refresh_slot_variants(&layout_value);
        if !secondary.is_empty() && old_secondary.is_empty() {
            self.ensure_switch_key(cx);
        }
        cx.notify();
    }

    fn set_slot_layout(&mut self, cx: &mut Context<Self>, idx: usize, code: &str) {
        let layout_text = self.layout_field.read(cx).text.clone();
        let variant_text = self.variant_field.read(cx).text.clone();
        let (layout_value, variant_value) = set_layout_slot(&layout_text, &variant_text, idx, code);
        Self::set_text(&self.layout_field.clone(), &layout_value, cx);
        Self::set_text(&self.variant_field.clone(), &variant_value, cx);
        self.refresh_slot_variants(&layout_value);
        cx.notify();
    }

    fn set_slot_variant(&mut self, cx: &mut Context<Self>, idx: usize, code: &str) {
        let layout_text = self.layout_field.read(cx).text.clone();
        let variant_text = self.variant_field.read(cx).text.clone();
        let mut slots = layout_variant_slots(&layout_text, &variant_text);
        if let Some(slot) = slots.get_mut(idx) {
            slot.1 = code.to_string();
        }
        let value = slots_variant_string(&slots);
        Self::set_text(&self.variant_field.clone(), &value, cx);
        cx.notify();
    }

    fn refresh_slot_variants(&mut self, layout_text: &str) {
        self.third_variants = load_variants(&slot_layout(layout_text, 2));
        self.fourth_variants = load_variants(&slot_layout(layout_text, 3));
    }

    fn cat_options(&self) -> Vec<(String, String)> {
        match self.cat_kind.unwrap_or(CatKind::PrimaryLayout) {
            CatKind::PrimaryLayout => self
                .layouts
                .iter()
                .map(|e| (e.code.clone(), e.name.clone()))
                .collect(),
            CatKind::PrimaryVariant => self
                .variants
                .iter()
                .map(|e| (e.code.clone(), variant_label(&e.name)))
                .collect(),
            CatKind::SecondaryLayout => std::iter::once((String::new(), "None".to_string()))
                .chain(
                    self.layouts
                        .iter()
                        .map(|e| (e.code.clone(), e.name.clone())),
                )
                .collect(),
            CatKind::SecondaryVariant => self
                .second_variants
                .iter()
                .map(|e| (e.code.clone(), variant_label(&e.name)))
                .collect(),
            CatKind::ThirdLayout | CatKind::FourthLayout => {
                std::iter::once((String::new(), "None".to_string()))
                    .chain(
                        self.layouts
                            .iter()
                            .map(|e| (e.code.clone(), e.name.clone())),
                    )
                    .collect()
            }
            CatKind::ThirdVariant => self
                .third_variants
                .iter()
                .map(|e| (e.code.clone(), variant_label(&e.name)))
                .collect(),
            CatKind::FourthVariant => self
                .fourth_variants
                .iter()
                .map(|e| (e.code.clone(), variant_label(&e.name)))
                .collect(),
            CatKind::CursorTheme => self
                .cursors
                .iter()
                .map(|e| (e.code.clone(), e.name.clone()))
                .collect(),
        }
    }

    fn cat_current(&self, cx: &mut Context<Self>) -> String {
        match self.cat_kind.unwrap_or(CatKind::PrimaryLayout) {
            CatKind::PrimaryLayout => primary_of(&self.layout_field.read(cx).text),
            CatKind::PrimaryVariant => primary_of(&self.variant_field.read(cx).text),
            CatKind::SecondaryLayout => secondary_of(&self.layout_field.read(cx).text),
            CatKind::SecondaryVariant => secondary_of(&self.variant_field.read(cx).text),
            CatKind::ThirdLayout => slot_layout(&self.layout_field.read(cx).text, 2),
            CatKind::ThirdVariant => slot_layout(&self.variant_field.read(cx).text, 2),
            CatKind::FourthLayout => slot_layout(&self.layout_field.read(cx).text, 3),
            CatKind::FourthVariant => slot_layout(&self.variant_field.read(cx).text, 3),
            CatKind::CursorTheme => self.cursor_theme.clone(),
        }
    }

    fn pick_cat(&mut self, cx: &mut Context<Self>, code: String) {
        let Some(kind) = self.cat_kind else {
            return;
        };
        self.cat_kind = None;
        match kind {
            CatKind::PrimaryLayout => {
                self.variants = load_variants(&code);
                let secondary = secondary_of(&self.layout_field.read(cx).text.clone());
                self.apply_set_layouts(cx, &code, &secondary);
            }
            CatKind::PrimaryVariant => {
                let variant_text = self.variant_field.read(cx).text.clone();
                let layout_text = self.layout_field.read(cx).text.clone();
                let mut slots = layout_variant_slots(&layout_text, &variant_text);
                if let Some(first) = slots.first_mut() {
                    first.1 = code.clone();
                }
                let value = slots_variant_string(&slots);
                Self::set_text(&self.variant_field.clone(), &value, cx);
                cx.notify();
            }
            CatKind::SecondaryLayout => {
                self.second_variants = load_variants(&code);
                let primary = primary_of(&self.layout_field.read(cx).text.clone());
                self.apply_set_layouts(cx, &primary, &code);
            }
            CatKind::SecondaryVariant => {
                let variant_text = self.variant_field.read(cx).text.clone();
                let layout_text = self.layout_field.read(cx).text.clone();
                let mut slots = layout_variant_slots(&layout_text, &variant_text);
                if let Some(second) = slots.get_mut(1) {
                    second.1 = code.clone();
                }
                let value = slots_variant_string(&slots);
                Self::set_text(&self.variant_field.clone(), &value, cx);
                cx.notify();
            }
            CatKind::ThirdLayout => {
                self.set_slot_layout(cx, 2, &code);
            }
            CatKind::FourthLayout => {
                self.set_slot_layout(cx, 3, &code);
            }
            CatKind::ThirdVariant => {
                self.set_slot_variant(cx, 2, &code);
            }
            CatKind::FourthVariant => {
                self.set_slot_variant(cx, 3, &code);
            }
            CatKind::CursorTheme => {
                self.cursor_theme = code;
                cx.notify();
            }
        }
    }

    fn pick_first_cat(&mut self, cx: &mut Context<Self>) {
        if self.cat_kind.is_none() {
            return;
        }
        let query = self.cat_filter.read(cx).text.to_lowercase();
        let first = self
            .cat_options()
            .into_iter()
            .find(|(code, label)| {
                query.is_empty()
                    || code.to_lowercase().contains(&query)
                    || label.to_lowercase().contains(&query)
            })
            .map(|(code, _label)| code);
        if let Some(code) = first {
            self.pick_cat(cx, code);
        }
    }

    fn open_cat(&mut self, window: &mut Window, cx: &mut Context<Self>, kind: CatKind) {
        self.cat_kind = Some(kind);
        Self::set_text(&self.cat_filter.clone(), "", cx);
        let handle = self.cat_filter.read(cx).focus_handle();
        window.focus(&handle, cx);
        cx.notify();
    }

    fn close_cat(&mut self, cx: &mut Context<Self>) {
        self.cat_kind = None;
        cx.notify();
    }

    /// The catalogue overlay (QML Picker over the xkb lists).
    fn cat_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let kind = self.cat_kind.unwrap_or(CatKind::PrimaryLayout);
        let options = self.cat_options();
        let current = self.cat_current(cx);
        let query = self.cat_filter.read(cx).text.to_lowercase();
        let shown: Vec<(String, String)> = options
            .iter()
            .filter(|(code, label)| {
                query.is_empty()
                    || code.to_lowercase().contains(&query)
                    || label.to_lowercase().contains(&query)
            })
            .cloned()
            .collect();
        let shown_count = shown.len();
        let total = options.len();
        let mut list = div()
            .id("input-cat-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.cat_scroll)
            .flex()
            .flex_col()
            .gap_1();
        for (index, (code, label)) in shown.iter().enumerate() {
            let selected = *code == current;
            let picked = code.clone();
            list = list.child(
                div()
                    .id(("input-cat-pick", index as u64))
                    .h(px(30.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(rgba(if selected { 0x7aa2f7ff } else { 0x14161cff }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.pick_cat(cx, picked.clone());
                    }))
                    .child(
                        div()
                            .truncate()
                            .text_color(rgba(if selected { 0x10131aff } else { 0xe6e9f0ff }))
                            .child(label.clone()),
                    )
                    .child(if selected {
                        div()
                            .text_size(px(9.))
                            .text_color(rgba(0x10131aff))
                            .child(t("\u{25cf}"))
                    } else {
                        div()
                    }),
            );
        }
        div()
            .absolute()
            .inset_0()
            .bg(rgba(0x000000a6))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, cx| this.close_cat(cx)),
            )
            .child(
                div()
                    .id("input-cat-card")
                    .w(px(330.))
                    .h(px(330.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(rgba(0x21252fff))
                    .border_1()
                    .border_color(rgba(0x3b4252ff))
                    .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(0xe6e9f0ff))
                                    .child(kind.title().to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_family("monospace")
                                    .text_color(rgba(0x565f89ff))
                                    .child(format!("{shown_count} / {total}")),
                            ),
                    )
                    .child(div().child(self.cat_filter.clone()))
                    .child(list),
            )
            .into_any()
    }

    /// A catalogue PickCell row: label/desc left, PickBar right, dirty edge.
    #[allow(clippy::too_many_arguments)]
    fn pick_row(
        &self,
        cx: &mut Context<Self>,
        label: &str,
        desc: &str,
        entries: &[Named],
        current: &str,
        committed: &str,
        kind: CatKind,
    ) -> gpui::AnyElement {
        let dirty = current != committed;
        let shown_name = name_in(entries, current);
        Self::setting_row(
            label,
            desc,
            div()
                .id(("input-pickbar", kind.hash()))
                .w(px(340.))
                .h(px(26.))
                .px_2()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .border_1()
                .border_color(rgba(if dirty { 0xe6e9f0ff } else { 0x3b4252ff }))
                .text_color(rgba(0xe6e9f0ff))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.open_cat(window, cx, kind);
                }))
                .child(div().truncate().child(shown_name))
                .child(div().text_color(rgba(0x565f89ff)).child(t("\u{25be}")))
                .into_any(),
        )
    }

    fn family_chips(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        options: &[(&'static str, &'static str)],
        selected: &str,
        apply: fn(&mut Self, &mut Context<Self>, String),
    ) -> gpui::AnyElement {
        let mut row = div().flex().flex_row().flex_wrap().gap_1().flex_none();
        for (index, (value, label)) in options.iter().enumerate() {
            let picked = value.to_string();
            let active = *value == selected;
            row = row.child(
                div()
                    .id((prefix, index as u64))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if active { 0x7aa2f7ff } else { 0x3b4252ff }))
                    .bg(rgba(if active { 0x7aa2f7ff } else { 0x2a2e3aff }))
                    .text_color(if active {
                        rgba(0x10131aff)
                    } else {
                        rgba(0xe6e9f0ff)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        apply(this, cx, picked.clone());
                    }))
                    .child(label.to_string()),
            );
        }
        row.into_any()
    }

    fn field_row(label: &str, desc: &str, field: Entity<TextField>) -> gpui::AnyElement {
        Self::setting_row(
            label,
            desc,
            div().w(px(340.)).flex_none().child(field).into_any(),
        )
    }

    // --- sections ----------------------------------------------------------------

    fn render_keyboard(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let layout_text = self.layout_field.read(cx).text.clone();
        let variant_text = self.variant_field.read(cx).text.clone();

        let committed_layout = store_str(&self.committed, &["desktop", "input", "kbLayout"]);
        let committed_variant = store_str(&self.committed, &["desktop", "input", "kbVariant"]);
        let variants_display: Vec<Named> = self
            .variants
            .iter()
            .map(|e| Named {
                code: e.code.clone(),
                name: variant_label(&e.name),
            })
            .collect();
        let second_display: Vec<Named> = self
            .second_variants
            .iter()
            .map(|e| Named {
                code: e.code.clone(),
                name: variant_label(&e.name),
            })
            .collect();
        let secondary = secondary_of(&layout_text);
        let mut keyboard_rows: Vec<gpui::AnyElement> = vec![
            self.pick_row(
                cx,
                "Layout",
                "What your keys type: QWERTY, AZERTY, Dvorak.",
                &self.layouts.clone(),
                &primary_of(&layout_text),
                &primary_of(&committed_layout),
                CatKind::PrimaryLayout,
            ),
            self.pick_row(
                cx,
                "Style",
                "A tweak on the layout, like intl or Colemak.",
                &variants_display,
                &primary_of(&variant_text),
                &primary_of(&committed_variant),
                CatKind::PrimaryVariant,
            ),
            self.pick_row(
                cx,
                "Second layout",
                "A spare layout kept loaded; a chord switches to it.",
                &std::iter::once(Named {
                    code: String::new(),
                    name: "None".to_string(),
                })
                .chain(self.layouts.iter().cloned())
                .collect::<Vec<_>>(),
                &secondary,
                &secondary_of(&committed_layout),
                CatKind::SecondaryLayout,
            ),
        ];
        if !secondary.is_empty() {
            keyboard_rows.push(self.pick_row(
                cx,
                "Second layout style",
                "A tweak on the second layout, like Persian (Windows).",
                &second_display,
                &secondary_of(&variant_text),
                &secondary_of(&committed_variant),
                CatKind::SecondaryVariant,
            ));
            let third = slot_layout(&layout_text, 2);
            let fourth = slot_layout(&layout_text, 3);
            let layout_choices = |page: &Self| {
                std::iter::once(Named {
                    code: String::new(),
                    name: "None".to_string(),
                })
                .chain(page.layouts.iter().cloned())
                .collect::<Vec<_>>()
            };
            if !secondary.is_empty() {
                let choices = layout_choices(self);
                keyboard_rows.push(self.pick_row(
                    cx,
                    "Third layout",
                    "A third layout kept loaded (four is the most xkb can hold).",
                    &choices,
                    &third,
                    &slot_layout(&committed_layout, 2),
                    CatKind::ThirdLayout,
                ));
                if !third.is_empty() {
                    let third_display: Vec<Named> = self
                        .third_variants
                        .iter()
                        .map(|e| Named {
                            code: e.code.clone(),
                            name: variant_label(&e.name),
                        })
                        .collect();
                    keyboard_rows.push(self.pick_row(
                        cx,
                        "Third layout style",
                        "A tweak on the third layout.",
                        &third_display,
                        &slot_layout(&variant_text, 2),
                        &slot_layout(&committed_variant, 2),
                        CatKind::ThirdVariant,
                    ));
                    let choices = layout_choices(self);
                    keyboard_rows.push(self.pick_row(
                        cx,
                        "Fourth layout",
                        "A fourth layout kept loaded.",
                        &choices,
                        &fourth,
                        &slot_layout(&committed_layout, 3),
                        CatKind::FourthLayout,
                    ));
                    if !fourth.is_empty() {
                        let fourth_display: Vec<Named> = self
                            .fourth_variants
                            .iter()
                            .map(|e| Named {
                                code: e.code.clone(),
                                name: variant_label(&e.name),
                            })
                            .collect();
                        keyboard_rows.push(self.pick_row(
                            cx,
                            "Fourth layout style",
                            "A tweak on the fourth layout.",
                            &fourth_display,
                            &slot_layout(&variant_text, 3),
                            &slot_layout(&committed_variant, 3),
                            CatKind::FourthVariant,
                        ));
                    }
                }
            }
            let grp_cur = pick_from(GRP_IDS, &self.kb_options_full);
            let switch_desc = if grp_cur == "grp:win_space_toggle" {
                "Super+Space takes over the Space key, so Shift+Space and AltGr+Space type a plain space. Alt+Shift keeps them."
            } else {
                "The chord that flips between your two layouts."
            };
            keyboard_rows.push(Self::setting_row(
                "Switch layouts",
                switch_desc,
                self.family_chips(
                    cx,
                    "grp-switch",
                    &[
                        ("", "Off"),
                        ("grp:alt_shift_toggle", "Alt+Shift"),
                        ("grp:win_space_toggle", "Super+Space"),
                    ],
                    &grp_cur,
                    Self::set_grp_option,
                ),
            ));
        }
        keyboard_rows.push(self.toggle_row(
            cx,
            Toggle::Numlock,
            "Numlock on at login",
            "Start each session with the keypad typing digits.",
        ));

        let full_options = self.kb_options_full.clone();
        let swap_on = opt_tokens(&full_options)
            .iter()
            .any(|token| token == SWAP_ID);
        let kb_clean = self.kb_clean(cx);
        let (state_word, state_desc) = match self.keymap_state.as_str() {
            "ok" => (
                "APPLIED",
                "Applied to the login screen, console, and boot prompt.",
            ),
            "err" => ("FAILED", "Not applied. Cancelled or failed."),
            _ => ("READY", "They keep their own keymap until you apply."),
        };
        let remap_rows: Vec<gpui::AnyElement> = vec![
            Self::setting_row(
                "Caps Lock",
                "Remap it to Escape, Ctrl, or switch it off.",
                self.family_chips(
                    cx,
                    "caps-map",
                    &[
                        ("", "Default"),
                        ("caps:escape", "Escape"),
                        ("ctrl:nocaps", "Ctrl"),
                        ("caps:swapescape", "Swap Esc"),
                        ("caps:none", "Off"),
                    ],
                    &pick_from(CAPS_IDS, &full_options),
                    Self::set_caps_option,
                ),
            ),
            Self::setting_row(
                "Swap Alt and Super",
                "Trade the two keys for macOS-style shortcuts.",
                div()
                    .id("swap-alt-super")
                    .w(px(52.))
                    .h(px(28.))
                    .rounded_full()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .px_1()
                    .bg(rgba(if swap_on { 0x7aa2f7ff } else { 0x2e3444ff }))
                    .border_1()
                    .border_color(rgba(0x3b4252ff))
                    .justify_center()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let on = pick_from(&[SWAP_ID], &this.kb_options_full.clone()) == SWAP_ID;
                        this.set_family_option(
                            cx,
                            &[SWAP_ID],
                            if on { "" } else { SWAP_ID },
                        );
                    }))
                    .child(div().size(px(20.)).rounded_full().bg(rgba(0xffffffff)))
                    .into_any(),
            ),
            Self::setting_row(
                "Compose key",
                "Starts a sequence for accents like é and ñ.",
                self.family_chips(
                    cx,
                    "compose-map",
                    &[
                        ("", "Off"),
                        ("compose:ralt", "Right Alt"),
                        ("compose:menu", "Menu"),
                    ],
                    &pick_from(COMPOSE_IDS, &full_options),
                    Self::set_compose_option,
                ),
            ),
            Self::field_row(
                "Extra options",
                "Raw xkb options, comma separated, for power users.",
                self.options_field.clone(),
            ),
            Self::setting_row(
                "Apply system-wide",
                "Match the login screen, TTYs, and boot prompt too. (Save the keyboard keys first.)",
                div()
                    .flex_none()
                    .child(
                        Self::action_button(cx, "apply-keymap", "APPLY", false, |this, cx| {
                            this.apply_keymap(cx);
                        })
                        .opacity(if kb_clean { 1.0 } else { 0.45 }),
                    )
                    .into_any(),
            ),
            Self::setting_row(
                "Login screen, TTY, and boot",
                state_desc,
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(0xe6e9f0ff))
                    .child(state_word.to_string())
                    .into_any(),
            ),
        ];
        if !self.catalog_note.is_empty() {
            keyboard_rows.push(
                div()
                    .whitespace_normal()
                    .text_color(rgba(0x9aa5ceff))
                    .child(self.catalog_note.clone())
                    .into_any(),
            );
        }

        let cursor_rows: Vec<gpui::AnyElement> = vec![
            self.pick_row(
                cx,
                "Theme",
                "The installed pointer set; applies now and to new apps.",
                &self.cursors.clone(),
                &self.cursor_theme.clone(),
                &{
                    let committed_theme =
                        store_str(&self.committed, &["desktop", "cursor", "theme"]);
                    if committed_theme.is_empty() {
                        "DYNAMIC".to_string()
                    } else {
                        committed_theme
                    }
                },
                CatKind::CursorTheme,
            ),
            self.stepper(
                cx,
                "Size",
                "How large the pointer is drawn.",
                Step::CursorSize,
                &format!("{} px", self.cursor_size),
            ),
            self.stepper(
                cx,
                "Hide after idle",
                "Seconds of stillness before it hides; 0 never hides.",
                Step::CursorInactiveTimeout,
                &format!("{} s", self.cursor_inactive_timeout),
            ),
            self.toggle_row(
                cx,
                Toggle::HideOnKeyPress,
                "Hide while typing",
                "It vanishes on a keypress and returns when moved.",
            ),
        ];

        let sensitivity_control = self.sensitivity_control(cx, false);
        let pointer_rows: Vec<gpui::AnyElement> = vec![
            Self::setting_row(
                "Sensitivity",
                "Pointer speed offset; 0 is the device default. Click the track or use -/+. The touchpad has its own below.",
                sensitivity_control,
            ),
            self.seg_int(
                cx,
                "follow-mouse",
                "Focus behavior",
                "How windows take focus as the pointer moves.",
                &[
                    ("Ignore pointer movement", 0),
                    ("Focus under pointer", 1),
                    ("Click to focus", 2),
                    ("Focus follows mouse", 3),
                ],
                self.follow_mouse,
                SegInt::FollowMouse,
            ),
            self.accel_row(cx),
            self.toggle_row(
                cx,
                Toggle::LeftHanded,
                "Left-handed buttons",
                "Swap the left and right mouse buttons.",
            ),
            self.toggle_row(
                cx,
                Toggle::MouseNaturalScroll,
                "Mouse natural scroll",
                "Roll the wheel up and the page moves up.",
            ),
            self.stepper(
                cx,
                "Wheel scroll speed",
                "Multiplier on each wheel notch.",
                Step::MouseScrollFactor,
                &format!("{:.1}×", self.mouse_scroll_factor),
            ),
            self.toggle_row(
                cx,
                Toggle::MiddleClickPaste,
                "Middle-click pastes",
                "Press the wheel to insert the last highlighted text.",
            ),
        ];

        let mut touchpad_rows: Vec<gpui::AnyElement> = vec![
            Self::setting_row(
                "Touchpad power",
                "Live device state through wm.act (not saved in the store).",
                div()
                    .flex()
                    .gap_2()
                    .flex_none()
                    .child(Self::action_button(
                        cx,
                        "touchpad-check",
                        "Check status",
                        false,
                        |this, cx| {
                            this.refresh_touchpad_status();
                            cx.notify();
                        },
                    ))
                    .child(Self::action_button(
                        cx,
                        "touchpad-toggle",
                        "Toggle",
                        false,
                        |this, cx| {
                            this.touchpad_set("toggle", cx);
                        },
                    ))
                    .child(Self::action_button(
                        cx,
                        "touchpad-on",
                        "On",
                        false,
                        |this, cx| {
                            this.touchpad_set("on", cx);
                        },
                    ))
                    .child(Self::action_button(
                        cx,
                        "touchpad-off",
                        "Off",
                        false,
                        |this, cx| {
                            this.touchpad_set("off", cx);
                        },
                    ))
                    .into_any(),
            ),
            div()
                .text_color(rgba(0xe6e9f0ff))
                .child(format!("Touchpad: {}", self.touchpad_status))
                .into_any(),
            self.toggle_row(
                cx,
                Toggle::NaturalScroll,
                "Natural scroll (touchpad)",
                "Two fingers drag the content like a touchscreen.",
            ),
            self.toggle_row(
                cx,
                Toggle::TapToClick,
                "Tap to click",
                "A tap counts as a click; two fingers right, three middle.",
            ),
            self.toggle_row(
                cx,
                Toggle::TapAndDrag,
                "Tap and drag",
                "Tap, then hold the finger down to drag what you tapped.",
            ),
            self.toggle_row(
                cx,
                Toggle::Clickfinger,
                "Click by finger count",
                "One finger clicks left, two right, three middle.",
            ),
            self.toggle_row(
                cx,
                Toggle::MiddleEmulation,
                "Emulate middle click",
                "Press left and right together for a middle click.",
            ),
            self.toggle_row(
                cx,
                Toggle::DisableWhileTyping,
                "Disable while typing",
                "Ignore the pad while typing so a palm can't nudge it.",
            ),
            Self::setting_row(
                "Touchpad speed",
                "Pointer speed on the touchpad; follows Sensitivity until you move it.",
                self.sensitivity_control(cx, true),
            ),
            self.stepper(
                cx,
                "Two-finger scroll speed",
                "Multiplier on two-finger scroll distance.",
                Step::TouchScrollFactor,
                &format!("{:.1}×", self.touch_scroll_factor),
            ),
            self.toggle_row(
                cx,
                Toggle::WorkspaceSwipe,
                "Swipe between workspaces",
                "A horizontal swipe slides to the next workspace.",
            ),
        ];
        if self.workspace_swipe {
            touchpad_rows.push(self.seg_int(
                cx,
                "swipe-fingers",
                "Swipe fingers",
                "How many fingers count as a workspace swipe.",
                &[("3", 3), ("4", 4)],
                self.swipe_fingers,
                SegInt::SwipeFingers,
            ));
            touchpad_rows.push(self.toggle_row(
                cx,
                Toggle::SwipeInvert,
                "Natural swipe direction",
                "The workspace row follows your fingers.",
            ));
            touchpad_rows.push(self.toggle_row(
                cx,
                Toggle::SwipeCreateNew,
                "Swipe past the last workspace to add one",
                "Swiping past the end opens a fresh workspace.",
            ));
            touchpad_rows.push(self.stepper(
                cx,
                "Swipe distance",
                "Finger travel for a full switch; lower flips sooner.",
                Step::SwipeDistance,
                &format!("{} px", self.swipe_distance),
            ));
        }

        let repeat_rows: Vec<gpui::AnyElement> = vec![
            self.stepper(
                cx,
                "Repeat rate",
                "Characters per second while a key is held.",
                Step::RepeatRate,
                &format!("{}/s", self.repeat_rate),
            ),
            self.stepper(
                cx,
                "Repeat delay",
                "Pause before a held key starts repeating.",
                Step::RepeatDelay,
                &format!("{} ms", self.repeat_delay),
            ),
        ];

        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(Self::section("KEYBOARD", keyboard_rows))
            .child(Self::section("KEY REMAPS", remap_rows))
            .child(Self::section("CURSOR", cursor_rows))
            .child(Self::section("POINTER", pointer_rows))
            .child(Self::section("TOUCHPAD", touchpad_rows))
            .child(Self::section("KEY REPEAT", repeat_rows))
            .into_any()
    }

    /// The touchpad speed shown on its track: its own value once set,
    /// the mouse sensitivity it follows until then.
    fn effective_touch_sensitivity(&self) -> f64 {
        self.touch_sensitivity.unwrap_or(self.sensitivity)
    }

    fn sensitivity_control(&self, cx: &mut Context<Self>, touchpad: bool) -> gpui::AnyElement {
        let current = if touchpad {
            self.effective_touch_sensitivity()
        } else {
            self.sensitivity
        };
        let prefix = if touchpad {
            "touch-sensitivity"
        } else {
            "sensitivity"
        };
        let segments = 20i64;
        let filled = ((current + 1.0) / 2.0 * segments as f64).round() as i64;
        let filled = filled.clamp(0, segments);
        let mut track = div()
            .flex()
            .gap_1()
            .items_center()
            .w(px(220.))
            .h(px(28.))
            .flex_none();
        for index in 0..segments {
            let value = round2(index as f64 / segments as f64 * 2.0 - 1.0);
            track = track.child(
                div()
                    .id((prefix, index as u64))
                    .flex_1()
                    .h_full()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if index <= filled {
                        rgba(0x7aa2f7ff)
                    } else {
                        rgba(0x2a2e3aff)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if touchpad {
                            this.touch_sensitivity = Some(value);
                        } else {
                            this.sensitivity = value;
                        }
                        cx.notify();
                    })),
            );
        }
        let (minus_id, plus_id): (&'static str, &'static str) = if touchpad {
            ("touch-sensitivity-minus", "touch-sensitivity-plus")
        } else {
            ("sensitivity-minus", "sensitivity-plus")
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(Self::action_button(
                cx,
                minus_id,
                "-",
                false,
                move |this, cx| {
                    if touchpad {
                        let v =
                            round2((this.effective_touch_sensitivity() - 0.05).clamp(-1.0, 1.0));
                        this.touch_sensitivity = Some(v);
                    } else {
                        this.sensitivity = round2((this.sensitivity - 0.05).clamp(-1.0, 1.0));
                    }
                    cx.notify();
                },
            ))
            .child(track)
            .child(Self::action_button(
                cx,
                plus_id,
                "+",
                false,
                move |this, cx| {
                    if touchpad {
                        let v =
                            round2((this.effective_touch_sensitivity() + 0.05).clamp(-1.0, 1.0));
                        this.touch_sensitivity = Some(v);
                    } else {
                        this.sensitivity = round2((this.sensitivity + 0.05).clamp(-1.0, 1.0));
                    }
                    cx.notify();
                },
            ))
            .child(
                div()
                    .w(px(52.))
                    .flex()
                    .justify_center()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(format!("{current:.2}")),
            )
            .into_any()
    }

    fn accel_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut row = div().flex().flex_wrap().gap_2().flex_none();
        for (index, (label, value)) in [("Default", ""), ("Flat", "flat"), ("Adaptive", "adaptive")]
            .iter()
            .enumerate()
        {
            let value = (*value).to_string();
            let active = self.accel_profile == value;
            row = row.child(
                div()
                    .id(("accel-profile", index as u64))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        rgba(0x7aa2f7ff)
                    } else {
                        rgba(0x2a2e3aff)
                    })
                    .text_color(if active {
                        rgba(0x10131aff)
                    } else {
                        rgba(0xe6e9f0ff)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.accel_profile = value.clone();
                        cx.notify();
                    }))
                    .child(label.to_string()),
            );
        }
        Self::setting_row(
            "Acceleration",
            "Flat ties travel to the hand; Adaptive speeds quick moves.",
            row.into_any(),
        )
    }

    fn render_mouse(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut cards: Vec<gpui::AnyElement> = Vec::new();

        if !self.mouse_devices.is_empty() {
            let mut bind_rows: Vec<gpui::AnyElement> = vec![Self::setting_row(
                "Press to detect",
                "Click an extra button on the mouse, then the key chord you want it to send.",
                div()
                    .id("mouse-detect")
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(0x3b4252ff))
                    .bg(rgba(0x2a2e3aff))
                    .text_color(rgba(0xe6e9f0ff))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.start_detect(window, cx);
                    }))
                    .child(t("DETECT"))
                    .into_any(),
            )];
            if !self.mouse_error.is_empty() {
                bind_rows.push(Self::setting_row(
                    "Last change",
                    &self.mouse_error.clone(),
                    div().into_any(),
                ));
            }
            cards.push(Self::section("BIND A BUTTON", bind_rows));
        }

        if let Some(editor) = &self.macro_editor {
            let device = editor.device.clone();
            let button = editor.button;
            let target = editor.target.clone();
            let sequence = target
                .get("sequence")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let repeat = target.get("repeat").and_then(Value::as_i64).unwrap_or(1);
            let cancel_on_release = target
                .get("cancelOnRelease")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut rows: Vec<gpui::AnyElement> = vec![
                Self::setting_row(
                    &self.button_label_dev(button, &device),
                    "Runs these steps in order without holding up pointer input.",
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(0x9aa5ceff))
                        .child(self.mouse_display_name(&device))
                        .into_any(),
                ),
                Self::setting_row(
                    "Record timing",
                    "Play a key sequence naturally; pauses are kept as delay steps.",
                    div()
                        .id("macro-record")
                        .px_3()
                        .py_1()
                        .rounded_md()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgba(0x3b4252ff))
                        .bg(rgba(0x2a2e3aff))
                        .text_color(rgba(0xe6e9f0ff))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.start_macro_recording(window, cx);
                        }))
                        .child(t("RECORD"))
                        .into_any(),
                ),
                Self::setting_row(
                    "Add manually",
                    "Add a tap, held edge, release edge, or a 100 ms wait.",
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .flex_none()
                        .child(
                            div()
                                .id("macro-add-tap")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgba(0x3b4252ff))
                                .bg(rgba(0x2a2e3aff))
                                .text_color(rgba(0xe6e9f0ff))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.start_macro_key(window, cx, "tap");
                                }))
                                .child(t("TAP")),
                        )
                        .child(
                            div()
                                .id("macro-add-down")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgba(0x3b4252ff))
                                .bg(rgba(0x2a2e3aff))
                                .text_color(rgba(0xe6e9f0ff))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.start_macro_key(window, cx, "down");
                                }))
                                .child(t("DOWN")),
                        )
                        .child(
                            div()
                                .id("macro-add-up")
                                .px_3()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgba(0x3b4252ff))
                                .bg(rgba(0x2a2e3aff))
                                .text_color(rgba(0xe6e9f0ff))
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.start_macro_key(window, cx, "up");
                                }))
                                .child(t("UP")),
                        )
                        .child(Self::action_button(cx, "macro-add-wait", "WAIT", false, {
                            move |this, cx| {
                                this.add_macro_delay(cx);
                            }
                        }))
                        .into_any(),
                ),
            ];
            for (index, step) in sequence.iter().enumerate() {
                let is_delay = step.get("kind").and_then(Value::as_str) == Some("delay");
                let mut controls = div().flex().flex_row().gap_1().flex_none();
                if is_delay {
                    let dec_index = index;
                    controls = controls.child(Self::action_button(
                        cx,
                        ("macro-delay-dec", index as u64),
                        "-",
                        false,
                        move |this, cx| this.adjust_macro_delay(cx, dec_index, -10),
                    ));
                    let inc_index = index;
                    controls = controls.child(Self::action_button(
                        cx,
                        ("macro-delay-inc", index as u64),
                        "+",
                        false,
                        move |this, cx| this.adjust_macro_delay(cx, inc_index, 10),
                    ));
                }
                let up_index = index;
                controls = controls.child(Self::action_button(
                    cx,
                    ("macro-step-up", index as u64),
                    "UP",
                    false,
                    move |this, cx| this.move_macro_step(cx, up_index, -1),
                ));
                let down_index = index;
                controls = controls.child(Self::action_button(
                    cx,
                    ("macro-step-down", index as u64),
                    "DOWN",
                    false,
                    move |this, cx| this.move_macro_step(cx, down_index, 1),
                ));
                let remove_index = index;
                controls = controls.child(Self::action_button(
                    cx,
                    ("macro-step-remove", index as u64),
                    "REMOVE",
                    false,
                    move |this, cx| this.remove_macro_step(cx, remove_index),
                ));
                rows.push(Self::setting_row(
                    &format!("{}. {}", index + 1, macro_step_text(step)),
                    if is_delay {
                        "Adjust the pause in 10 ms steps."
                    } else {
                        "Chord keys are emitted together."
                    },
                    controls.into_any(),
                ));
            }
            rows.push(Self::setting_row(
                "Repeat",
                "Number of times the full sequence runs.",
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .flex_none()
                    .child(Self::action_button(
                        cx,
                        "macro-repeat-dec",
                        "-",
                        false,
                        |this, cx| {
                            this.set_macro_repeat(cx, -1);
                        },
                    ))
                    .child(
                        div()
                            .font_family("monospace")
                            .text_color(rgba(0xe6e9f0ff))
                            .child(repeat.to_string()),
                    )
                    .child(Self::action_button(
                        cx,
                        "macro-repeat-inc",
                        "+",
                        false,
                        |this, cx| {
                            this.set_macro_repeat(cx, 1);
                        },
                    ))
                    .into_any(),
            ));
            rows.push(Self::setting_row(
                "On button release",
                "Cancel immediately and release any held keys, or let the sequence finish.",
                Self::action_button(
                    cx,
                    "macro-release-toggle",
                    if cancel_on_release {
                        "CANCEL"
                    } else {
                        "FINISH"
                    },
                    false,
                    |this, cx| this.toggle_macro_release(cx),
                )
                .into_any(),
            ));
            rows.push(Self::setting_row(
                "Sequence",
                "Test sends the draft now. Save assigns it to the mouse button.",
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .flex_none()
                    .child(Self::action_button(
                        cx,
                        "macro-test",
                        "TEST",
                        false,
                        |this, cx| {
                            this.test_macro(cx);
                        },
                    ))
                    .child(Self::action_button(
                        cx,
                        "macro-close",
                        "CLOSE",
                        false,
                        |this, cx| {
                            this.macro_editor = None;
                            cx.notify();
                        },
                    ))
                    .child(Self::action_button(
                        cx,
                        "macro-save",
                        "SAVE",
                        true,
                        |this, cx| {
                            this.save_macro(cx);
                        },
                    ))
                    .into_any(),
            ));
            cards.push(Self::section("MACRO SEQUENCE", rows));
        }

        for (device_index, device) in self.mouse_devices.iter().enumerate() {
            let device_id = device
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let brand = device.get("brand").and_then(Value::as_str).unwrap_or("");
            let model = device.get("model").and_then(Value::as_str).unwrap_or("");
            let name = device.get("name").and_then(Value::as_str).unwrap_or("");
            let title = format!(
                "{}{}",
                if brand.is_empty() {
                    String::new()
                } else {
                    format!("{brand} \u{00b7} ")
                },
                if !model.is_empty() {
                    model
                } else if !name.is_empty() {
                    name
                } else {
                    &device_id
                }
            )
            .to_uppercase();
            let has_model = !model.is_empty();
            let bus = device
                .get("bus")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_uppercase();
            let side: Vec<i64> = device
                .get("sideButtons")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let extra: Vec<i64> = device
                .get("buttons")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_i64)
                        .filter(|code| *code >= 275 && !side.contains(code))
                        .collect()
                })
                .unwrap_or_default();

            let mut rows: Vec<gpui::AnyElement> = vec![Self::setting_row(
                if has_model {
                    "Recognized model"
                } else {
                    "Generic mouse"
                },
                if has_model {
                    "Friendly names come from the built-in device catalogue."
                } else {
                    "Every Linux mouse remains bindable even when it is not in the catalogue."
                },
                div()
                    .text_size(px(12.))
                    .text_color(rgba(0x9aa5ceff))
                    .child(bus)
                    .into_any(),
            )];

            if !side.is_empty() {
                rows.push(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(0x9aa5ceff))
                        .child(t("SIDE GRID"))
                        .into_any(),
                );
                for chunk in side.chunks(3) {
                    let mut row = div().flex().flex_row().gap_2();
                    for code in chunk {
                        let code = *code;
                        let mapped = self.map_for(&device_id, code).is_some();
                        let cell_device = device_id.clone();
                        let cell_device2 = device_id.clone();
                        let cell_device3 = device_id.clone();
                        row = row.child(
                            div()
                                .id((
                                    "mouse-side-cell",
                                    (device_index * 16) as u64 + (code as u64 % 1000),
                                ))
                                .relative()
                                .flex_1()
                                .h(px(78.))
                                .p_2()
                                .rounded_md()
                                .cursor_pointer()
                                .border_1()
                                .border_color(rgba(if mapped { 0xe6e9f0ff } else { 0x2a2e3aff }))
                                .bg(rgba(0x14161cff))
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    this.start_bind(window, cx, cell_device.clone(), code);
                                }))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(rgba(0xe6e9f0ff))
                                        .child(self.button_label_dev(code, &device_id)),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_family("monospace")
                                        .text_color(rgba(0x9aa5ceff))
                                        .child(self.target_text(&device_id, code)),
                                )
                                .child(div().absolute().left(px(4.)).bottom(px(4.)).child(
                                    Self::action_button(
                                        cx,
                                        (
                                            "mouse-side-macro",
                                            (device_index * 16) as u64 + (code as u64 % 1000),
                                        ),
                                        "MACRO",
                                        false,
                                        move |this, cx| {
                                            cx.stop_propagation();
                                            this.open_macro(cx, &cell_device2, code);
                                        },
                                    ),
                                ))
                                .child(if mapped {
                                    div()
                                        .absolute()
                                        .right(px(4.))
                                        .bottom(px(4.))
                                        .child(Self::action_button(
                                            cx,
                                            (
                                                "mouse-side-clear",
                                                (device_index * 16) as u64 + (code as u64 % 1000),
                                            ),
                                            "CLEAR",
                                            false,
                                            move |this, cx| {
                                                cx.stop_propagation();
                                                this.clear_binding(cx, &cell_device3, code);
                                            },
                                        ))
                                        .into_any()
                                } else {
                                    div().into_any()
                                }),
                        );
                    }
                    rows.push(row.into_any());
                }
            }

            for code in &extra {
                let code = *code;
                let mapped = self.map_for(&device_id, code).is_some();
                let chord_device = device_id.clone();
                let macro_device = device_id.clone();
                let clear_device = device_id.clone();
                let mut controls = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .flex_none()
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_family("monospace")
                            .text_color(rgba(if mapped { 0xe6e9f0ff } else { 0x9aa5ceff }))
                            .child(self.target_text(&device_id, code)),
                    )
                    .child(
                        div()
                            .id((
                                "mouse-chord",
                                (device_index * 512) as u64 + (code as u64 % 1000),
                            ))
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .border_1()
                            .border_color(rgba(0x3b4252ff))
                            .bg(rgba(0x2a2e3aff))
                            .text_color(rgba(0xe6e9f0ff))
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.start_bind(window, cx, chord_device.clone(), code);
                            }))
                            .child(t("CHORD")),
                    )
                    .child(Self::action_button(
                        cx,
                        (
                            "mouse-extra-macro",
                            (device_index * 512) as u64 + (code as u64 % 1000),
                        ),
                        "MACRO",
                        false,
                        move |this, cx| this.open_macro(cx, &macro_device, code),
                    ));
                if mapped {
                    controls = controls.child(Self::action_button(
                        cx,
                        (
                            "mouse-extra-clear",
                            (device_index * 512) as u64 + (code as u64 % 1000),
                        ),
                        "CLEAR",
                        false,
                        move |this, cx| this.clear_binding(cx, &clear_device, code),
                    ));
                }
                rows.push(Self::setting_row(
                    &self.button_label_dev(code, &device_id),
                    if mapped {
                        "Rewritten before the focused app receives it."
                    } else {
                        "Still sends its default to apps."
                    },
                    controls.into_any(),
                ));
            }

            if side.is_empty() && extra.is_empty() {
                rows.push(Self::setting_row(
                    "No extra buttons",
                    "Left, right and wheel only; nothing here to rebind.",
                    div().into_any(),
                ));
            }
            cards.push(Self::section(&title, rows));
        }

        if !self.mouse_devices.is_empty() {
            cards.push(Self::section(
                "HOW IT WORKS",
                vec![
                    Self::setting_row(
                        "Compositor-neutral",
                        "The keypress is rewritten before the desktop sees it, so it works in every app, on either window manager, and on the lock screen.",
                        div().into_any(),
                    ),
                    Self::setting_row(
                        "Per mouse",
                        "Each device keeps its own bindings; unplug it and nothing else changes.",
                        div().into_any(),
                    ),
                    Self::setting_row(
                        "Left-handed",
                        "Bindings follow the physical button, so the Left-handed switch does not move them.",
                        div().into_any(),
                    ),
                ],
            ));
        } else {
            let mut rows: Vec<gpui::AnyElement> = vec![
                Self::setting_row(
                    "Extra buttons",
                    if self.mouse_daemon_seen {
                        "No mouse is connected. A laptop's own pad is never a mouse, so it stays out of this page."
                    } else {
                        "The shell daemon is not answering; redku doctor can repair the session."
                    },
                    div().into_any(),
                ),
                Self::setting_row(
                    "Re-detect",
                    "Plug a mouse in and ask again; hotplugs are noticed on their own too.",
                    Self::action_button(cx, "mouse-redetect", "RE-DETECT", false, |this, cx| {
                        this.mouse_send(cx, "mouse.state", json!({}));
                    })
                    .opacity(if self.mouse_daemon_seen { 1.0 } else { 0.45 })
                    .into_any(),
                ),
            ];
            if !self.mouse_error.is_empty() {
                rows.push(Self::setting_row(
                    "Last change",
                    &self.mouse_error.clone(),
                    div().into_any(),
                ));
            }
            cards.push(Self::section("NO MOUSE DETECTED", rows));
        }

        div().flex().flex_col().gap_5().children(cards).into_any()
    }

    /// The chord/macro recorder overlay (QML recorder Item).
    fn render_recorder_overlay(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let title = if self.capture_wait_click {
            "PRESS THE MOUSE BUTTON"
        } else if self.macro_recording {
            "RECORD KEYS \u{00b7} ESC TO FINISH"
        } else if self.macro_key_capture {
            "PRESS A KEY CHORD"
        } else {
            "PRESS THE KEY CHORD"
        };
        let subtext = if self.capture_wait_click {
            String::new()
        } else if self.macro_recording {
            format!("{} steps recorded", self.macro_sequence_len())
        } else if self.macro_key_capture {
            self.macro_action.to_uppercase()
        } else {
            match &self.capture_for {
                Some((device, button)) => {
                    let label = self.button_label_dev(*button, device);
                    if device.is_empty() {
                        label
                    } else {
                        format!("{label} \u{00b7} {device}")
                    }
                }
                None => String::new(),
            }
        };
        let forming = if !self.capture_forming.is_empty() {
            self.capture_forming.clone()
        } else if self.macro_recording {
            "Esc saves the recording".to_string()
        } else {
            "Esc to cancel".to_string()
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
                cx.listener(|this, _event, _window, cx| {
                    if this.macro_key_capture || this.macro_recording {
                        this.stop_macro_capture(cx);
                    } else {
                        this.stop_bind(cx, false, "");
                    }
                }),
            )
            .child(
                div()
                    .id("mouse-recorder-card")
                    .w(px(380.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .bg(rgba(0x21252fff))
                    .border_1()
                    .border_color(rgba(0x3b4252ff))
                    .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_size(px(12.))
                            .text_color(rgba(0xe6e9f0ff))
                            .child(title.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(0x9aa5ceff))
                            .child(subtext),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_family("monospace")
                            .text_color(rgba(if self.capture_forming.is_empty() {
                                0x565f89ff
                            } else {
                                0xe6e9f0ff
                            }))
                            .child(forming),
                    ),
            )
            .into_any()
    }
}

impl Render for InputPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.tab {
            Tab::Keyboard => self.render_keyboard(cx),
            Tab::Mouse => self.render_mouse(cx),
        };
        let save_failed =
            self.save_result.contains("failed") || self.save_result.contains("refused");
        let mut root = div()
            .id("input-root")
            .relative()
            .track_focus(&self.record_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if this.capturing() {
                    this.on_record_key(event, cx);
                } else if this.cat_kind.is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_cat(cx);
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _window, cx| {
                this.on_record_key_up(event, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(0x1a1d24ff))
            .text_color(rgba(0xe6e9f0ff))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_5()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::white())
                            .child(t("Input")),
                    )
                    .child(
                        div()
                            .text_color(rgba(0x9aa5ceff))
                            .child(t("Keyboard, pointer, touchpad, cursor, and mouse remaps.")),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .pt_2()
                            .child(Self::action_button(
                                cx,
                                "input-tab-keyboard",
                                "Keyboard",
                                self.tab == Tab::Keyboard,
                                |this, cx| {
                                    this.tab = Tab::Keyboard;
                                    cx.notify();
                                },
                            ))
                            .child(Self::action_button(
                                cx,
                                "input-tab-mouse",
                                "Mouse",
                                self.tab == Tab::Mouse,
                                |this, cx| {
                                    this.tab = Tab::Mouse;
                                    this.mouse_send(cx, "mouse.state", json!({}));
                                    cx.notify();
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .pt_2()
                            .child(Self::action_button(
                                cx,
                                "input-save",
                                "Save",
                                true,
                                |this, cx| {
                                    this.save(cx);
                                },
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .whitespace_normal()
                                    .text_color(if save_failed {
                                        rgb(0xe06c75)
                                    } else {
                                        rgba(0x9aa5ceff)
                                    })
                                    .child(self.save_result.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .id("input-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(div().p_5().pt_0().flex().flex_col().gap_5().child(content)),
            );
        if self.cat_kind.is_some() {
            root = root.child(self.cat_overlay(cx));
        }
        if self.capturing() {
            root = root.child(self.render_recorder_overlay(cx));
        }
        root
    }
}

#[cfg(test)]
mod kb_model_tests {
    use super::*;

    #[test]
    fn layout_variant_slots_mirror_qml() {
        assert_eq!(primary_of("fr,us"), "fr");
        assert_eq!(secondary_of("fr,us"), "us");
        assert_eq!(secondary_of("us"), "");
    }

    #[test]
    fn layout_slots_mirror_keymap_js() {
        let styles = |layouts: &str, variants: &str| {
            slots_variant_string(&layout_variant_slots(layouts, variants))
        };
        assert_eq!(styles("fr", "azerty"), "azerty");
        assert_eq!(styles("fr", ",winkeys"), "");
        assert_eq!(styles("fr,ir", "azerty"), "azerty,");
        assert_eq!(styles("fr,ir", ",winkeys"), ",winkeys");
        assert_eq!(styles("fr,ir", "azerty, winkeys"), "azerty,winkeys");
        assert_eq!(styles("fr,ir", ","), "");
        assert_eq!(styles("fr,ir,de", ",,nodeadkeys"), ",,nodeadkeys");
        // A blank slot takes its style with it.
        let slots = layout_variant_slots("us,,de", ",x,nodeadkeys");
        assert_eq!(slots_layout_string(&slots), "us,de");
        assert_eq!(slots_variant_string(&slots), ",nodeadkeys");
        assert_eq!(slots_layout_string(&layout_variant_slots("", "")), "");
    }

    #[test]
    fn set_layouts_preserves_later_slots() {
        // Editing the primary keeps slots 3/4 (and their styles).
        let (layout, variant) =
            apply_layouts_edit("fr,us,de,tr", "azerty,winkeys,nodeadkeys,", "es", "us");
        assert_eq!(layout, "es,us,de,tr");
        assert_eq!(variant, "azerty,winkeys,nodeadkeys,");
        // Editing the second keeps slots 3/4 too.
        let (layout, variant) =
            apply_layouts_edit("fr,us,de", "azerty,winkeys,nodeadkeys", "fr", "ir");
        assert_eq!(layout, "fr,ir,de");
        assert_eq!(variant, "azerty,,nodeadkeys");
        // Clearing the second layout drops everything after the first.
        let (layout, variant) =
            apply_layouts_edit("fr,us,de", "azerty,winkeys,nodeadkeys", "fr", "");
        assert_eq!(layout, "fr");
        assert_eq!(variant, "azerty");
        // A later layout equal to the new primary goes, style included.
        let (layout, variant) =
            apply_layouts_edit("fr,de,us", "azerty,nodeadkeys,winkeys", "de", "us");
        assert_eq!(layout, "de,us");
        assert_eq!(variant, "azerty,winkeys");
    }

    #[test]
    fn set_layout_slot_cases() {
        // Setting slot 3 keeps slots 1-2 and their styles.
        let (layout, variant) = set_layout_slot("us,fr", "winkeys,oss", 2, "de");
        assert_eq!(layout, "us,fr,de");
        assert_eq!(variant, "winkeys,oss,");
        // Re-picking the same slot layout keeps its style.
        let (layout, variant) = set_layout_slot("us,fr,de", "winkeys,oss,nodeadkeys", 2, "de");
        assert_eq!(
            (layout.as_str(), variant.as_str()),
            ("us,fr,de", "winkeys,oss,nodeadkeys")
        );
        // A different slot-3 layout starts on its default style (the
        // empty third slot keeps its positional comma).
        let (_, variant) = set_layout_slot("us,fr,de", "winkeys,oss,nodeadkeys", 2, "es");
        assert_eq!(variant, "winkeys,oss,");
        // Clearing slot 3 drops it and the fourth with it.
        let (layout, variant) = set_layout_slot("us,fr,de,es", "a,b,c,d", 2, "");
        assert_eq!((layout.as_str(), variant.as_str()), ("us,fr", "a,b"));
        // An earlier slot's code wins over a later duplicate.
        let (layout, _) = set_layout_slot("us,fr,de", "", 2, "fr");
        assert_eq!(layout, "us,fr");
        assert_eq!(slot_layout("us,fr,de", 1), "fr");
        assert_eq!(slot_layout("us,fr,de", 3), "");
        assert_eq!(slot_layout("", 0), "");
    }

    #[test]
    fn option_families_mirror_qml() {
        let opts = "caps:escape,compose:ralt,foo:bar,grp:alt_shift_toggle";
        assert_eq!(pick_from(CAPS_IDS, opts), "caps:escape");
        assert_eq!(pick_from(COMPOSE_IDS, opts), "compose:ralt");
        assert_eq!(pick_from(GRP_IDS, opts), "grp:alt_shift_toggle");
        assert_eq!(pick_from(&[SWAP_ID], opts), "");
        assert_eq!(extra_options_str(opts), "foo:bar");
        assert_eq!(extra_options_str("grp:caps_toggle,x:1"), "x:1");
        assert_eq!(
            set_option_str(opts, CAPS_IDS, "caps:none"),
            "compose:ralt,foo:bar,grp:alt_shift_toggle,caps:none"
        );
        assert_eq!(
            set_option_str(opts, CAPS_IDS, ""),
            "compose:ralt,foo:bar,grp:alt_shift_toggle"
        );
        assert_eq!(
            set_extra_str("caps:escape,old:extra", "new:extra"),
            "caps:escape,new:extra"
        );
        assert!(tokens_equal("a,b,c", "c,a,b"));
        assert!(!tokens_equal("a,b", "a,c"));
    }

    #[test]
    fn variant_label_strips_language_prefix() {
        assert_eq!(variant_label("French (AZERTY)"), "AZERTY");
        assert_eq!(variant_label("Persian (Windows)"), "Windows");
        assert_eq!(variant_label("Colemak"), "Colemak");
        assert_eq!(variant_label("English (intl.)"), "Intl.");
    }
}

#[cfg(test)]
mod mouse_model_tests {
    use super::*;

    #[test]
    fn button_labels_mirror_qml() {
        assert_eq!(button_label(275, None), "Side");
        assert_eq!(button_label(276, None), "Extra");
        assert_eq!(button_label(277, None), "Thumb");
        assert_eq!(button_label(278, None), "Thumb 2");
        assert_eq!(button_label(2, None), "Side 1");
        assert_eq!(button_label(11, None), "Side 10");
        assert_eq!(button_label(13, None), "Side 12");
        assert_eq!(button_label(656, None), "G1");
        assert_eq!(button_label(685, None), "G30");
        assert_eq!(button_label(183, None), "F13");
        assert_eq!(button_label(148, None), "G1");
        assert_eq!(button_label(202, None), "G3");
        assert_eq!(button_label(704, None), "Macro 1");
        assert_eq!(button_label(743, None), "Macro 40");
        assert_eq!(button_label(999, None), "Button 999");
        let labels: serde_json::Map<String, Value> =
            serde_json::from_str(r#"{"275":"Backwards"}"#).unwrap();
        assert_eq!(button_label(275, Some(&labels)), "Backwards");
        assert_eq!(button_default(275), "Back");
        assert_eq!(button_default(276), "Forward");
        assert_eq!(button_default(277), "");
    }

    #[test]
    fn binding_and_step_texts_mirror_qml() {
        assert_eq!(binding_text(&json!({"kind": "disabled"})), "Off");
        assert_eq!(
            binding_text(&json!({"kind": "button", "button": 275})),
            "Side click"
        );
        assert_eq!(
            binding_text(&json!({"kind": "chord", "keys": ["ctrl", "c"]})),
            "CTRL + C"
        );
        assert_eq!(
            binding_text(&json!({"kind": "sequence", "sequence": [1, 2], "repeat": 3})),
            "2 steps ×3"
        );
        assert_eq!(
            binding_text(&json!({"kind": "sequence", "sequence": [1]})),
            "1 steps"
        );
        assert_eq!(
            macro_step_text(&json!({"kind": "delay", "delayMs": 250})),
            "Wait 250 ms"
        );
        assert_eq!(
            macro_step_text(&json!({"kind": "tap", "keys": ["ctrl", "a"]})),
            "Tap · CTRL + A"
        );
        assert_eq!(
            macro_step_text(&json!({"kind": "down", "keys": ["shift"]})),
            "Key down · SHIFT"
        );
    }

    #[test]
    fn chord_tokens_mirror_qml_table() {
        assert_eq!(key_token("SUPER"), "super");
        assert_eq!(key_token("Return"), "enter");
        assert_eq!(key_token("BackSpace"), "backspace");
        assert_eq!(key_token("Prior"), "pgup");
        assert_eq!(key_token("A"), "a");
        assert_eq!(key_token("5"), "5");
        assert_eq!(key_token("F12"), "f12");
        assert_eq!(key_token("F13"), "");
        assert_eq!(key_token("minus"), "minus");
        assert_eq!(key_token("Hyper"), "");
        assert_eq!(
            chord_to_keys("CTRL + SHIFT + A"),
            Some(vec![
                "ctrl".to_string(),
                "shift".to_string(),
                "a".to_string()
            ])
        );
        assert_eq!(chord_to_keys("CTRL + Hyper"), None);
        assert_eq!(modifier_key_token("shift"), "SHIFT");
        assert_eq!(modifier_key_token("super"), "SUPER");
        assert_eq!(modifier_key_token("a"), "");
    }
}
