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
    div, prelude::*, px, rgb, rgba, Context, Entity, FontWeight, KeyDownEvent, Render,
    ScrollHandle, Subscription, Window,
};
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
    CursorTheme,
}

impl CatKind {
    fn hash(self) -> u64 {
        match self {
            CatKind::PrimaryLayout => 1,
            CatKind::PrimaryVariant => 2,
            CatKind::SecondaryLayout => 3,
            CatKind::SecondaryVariant => 4,
            CatKind::CursorTheme => 5,
        }
    }
    fn title(self) -> &'static str {
        match self {
            CatKind::PrimaryLayout => "KEYBOARD LAYOUT",
            CatKind::PrimaryVariant => "LAYOUT STYLE",
            CatKind::SecondaryLayout => "SECOND LAYOUT",
            CatKind::SecondaryVariant => "SECOND LAYOUT STYLE",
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
    repeat_rate: i64,
    repeat_delay: i64,
    swipe_fingers: i64,
    swipe_distance: i64,
    cursor_theme: String,
    cursor_size: i64,
    cursor_inactive_timeout: i64,
    touchpad_status: String,
    mouse_text: String,
    mouse_error: String,
    mouse_result: String,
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

/// "pv" alone, "pv," or ",sv": the slot of each layout, by position.
fn join_variants(primary: &str, secondary: &str, has_second: bool) -> String {
    if !has_second {
        primary.to_string()
    } else if !secondary.is_empty() {
        format!("{primary},{secondary}")
    } else if !primary.is_empty() {
        format!("{primary},")
    } else {
        String::new()
    }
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

fn format_mouse_snapshot(value: &Value) -> String {
    let mut out = String::new();
    if let Some(devices) = value.get("devices").and_then(Value::as_array) {
        out.push_str(&format!("devices: {}\n", devices.len()));
        for device in devices {
            let label = ["brand", "model", "name", "id"]
                .iter()
                .filter_map(|key| device.get(*key))
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" · ");
            if label.is_empty() {
                out.push_str(&format!("- {}\n", truncate(&device.to_string(), 200)));
            } else {
                out.push_str(&format!("- {label}\n"));
            }
        }
    }
    if let Some(maps) = value.get("maps") {
        let pretty = serde_json::to_string_pretty(maps).unwrap_or_default();
        out.push_str(&format!("\nmaps: {}\n", truncate(&pretty, 1500)));
    }
    if out.trim().is_empty() {
        let pretty = serde_json::to_string_pretty(value).unwrap_or_default();
        out.push_str(&pretty);
    }
    truncate(&out, 4000)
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
        let layout_field = make_field(cx, "us", &kb_layout);
        let variant_field = make_field(cx, "Default (empty)", &kb_variant);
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

        let committed = store.clone();
        let mut page = InputPage {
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
            repeat_rate: store_i64(&store, &input("repeatRate"), 25),
            repeat_delay: store_i64(&store, &input("repeatDelay"), 600),
            swipe_fingers: store_i64(&store, &input("swipeFingers"), 3),
            swipe_distance: store_i64(&store, &input("swipeDistance"), 300),
            cursor_theme,
            cursor_size: store_i64(&store, &cursor("size"), 24),
            cursor_inactive_timeout: store_i64(&store, &cursor("inactiveTimeout"), 0),
            touchpad_status: "unknown".to_string(),
            mouse_text: "No mouse snapshot loaded yet.".to_string(),
            mouse_error: String::new(),
            mouse_result: String::new(),
            committed,
            kb_options_full: kb_options.clone(),
            keymap_state: String::new(),
            keymap_clear_at: None,
            second_variants,
            cat_kind: None,
            cat_filter,
            _cat_filter_sub: cat_filter_sub,
            _cat_submit_sub: cat_submit_sub,
            cat_scroll: ScrollHandle::new(),
            store,
        };
        page.load_mouse_snapshot();
        crate::live::poll_ticks(cx, Duration::from_millis(500), |this, cx| {
            if this.keymap_clear_at.is_some_and(|at| Instant::now() >= at) {
                this.keymap_clear_at = None;
                if this.keymap_state == "ok" || this.keymap_state == "err" {
                    this.keymap_state = String::new();
                }
                cx.notify();
            }
            if this.cat_kind.is_some() {
                // keep the ring/filter responsive tick cheap: nothing to do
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

    fn load_mouse_snapshot(&mut self) {
        match backend::daemon_subscribe_snapshot("mouse") {
            Ok(value) => {
                self.mouse_error.clear();
                self.mouse_text = format_mouse_snapshot(&value);
            }
            Err(err) => {
                self.mouse_error = err;
            }
        }
    }

    fn mouse_capture(&mut self, cx: &mut Context<Self>) {
        let args = json!({"timeoutMs": 5000});
        match backend::daemon_call("mouse.capture", Some(&args)) {
            Ok(value) => {
                let pretty = serde_json::to_string_pretty(&value).unwrap_or_default();
                self.mouse_result = format!("capture: {}", truncate(&pretty, 1500));
                self.load_mouse_snapshot();
            }
            Err(err) => {
                self.mouse_result = format!("capture failed: {err}");
            }
        }
        cx.notify();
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

    /// QML setLayouts: swap the comma halves, keep a secondary variant
    /// only while its layout survives.
    fn apply_set_layouts(&mut self, cx: &mut Context<Self>, primary: &str, secondary: &str) {
        let layout_text = self.layout_field.read(cx).text.clone();
        let variant_text = self.variant_field.read(cx).text.clone();
        let old_secondary = secondary_of(&layout_text);
        let layout_value = if secondary.is_empty() {
            primary.to_string()
        } else {
            format!("{primary},{secondary}")
        };
        Self::set_text(&self.layout_field.clone(), &layout_value, cx);
        let secondary_variant = if !secondary.is_empty() && secondary == old_secondary {
            secondary_of(&variant_text)
        } else {
            String::new()
        };
        let variant_value = join_variants(
            &primary_of(&variant_text),
            &secondary_variant,
            !secondary.is_empty(),
        );
        Self::set_text(&self.variant_field.clone(), &variant_value, cx);
        if !secondary.is_empty() && old_secondary.is_empty() {
            self.ensure_switch_key(cx);
        }
        cx.notify();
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
                let value = join_variants(
                    &code,
                    &secondary_of(&variant_text),
                    !secondary_of(&layout_text).is_empty(),
                );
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
                let value = join_variants(&primary_of(&variant_text), &code, true);
                Self::set_text(&self.variant_field.clone(), &value, cx);
                cx.notify();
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
                            .child("\u{25cf}")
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
                .child(div().text_color(rgba(0x565f89ff)).child("\u{25be}"))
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

        let sensitivity_control = self.sensitivity_control(cx);
        let pointer_rows: Vec<gpui::AnyElement> = vec![
            Self::setting_row(
                "Sensitivity",
                "Pointer speed offset; 0 is the device default. Click the track or use -/+.",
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
                "Mouse scroll speed",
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
            self.stepper(
                cx,
                "Touchpad scroll speed",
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

    fn sensitivity_control(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let segments = 20i64;
        let filled = ((self.sensitivity + 1.0) / 2.0 * segments as f64).round() as i64;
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
                    .id(("sensitivity", index as u64))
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
                        this.sensitivity = value;
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .child(Self::action_button(
                cx,
                "sensitivity-minus",
                "-",
                false,
                |this, cx| {
                    this.sensitivity = round2((this.sensitivity - 0.05).clamp(-1.0, 1.0));
                    cx.notify();
                },
            ))
            .child(track)
            .child(Self::action_button(
                cx,
                "sensitivity-plus",
                "+",
                false,
                |this, cx| {
                    this.sensitivity = round2((this.sensitivity + 0.05).clamp(-1.0, 1.0));
                    cx.notify();
                },
            ))
            .child(
                div()
                    .w(px(52.))
                    .flex()
                    .justify_center()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(format!("{:.2}", self.sensitivity)),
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
        let mut rows: Vec<gpui::AnyElement> = vec![
            div()
                .whitespace_normal()
                .text_color(rgba(0x9aa5ceff))
                .child(
                    "Simplified mouse remap: snapshot of the daemon's devices and maps, plus a timed capture. The full chord/macro editor stays in the QML Hub."
                        .to_string(),
                )
                .into_any(),
            Self::setting_row(
                "Mouse state",
                "One subscribe mouse snapshot on open; Refresh re-reads it.",
                div()
                    .flex()
                    .gap_2()
                    .flex_none()
                    .child(Self::action_button(cx, "mouse-refresh", "Refresh", false, |this, cx| {
                        this.load_mouse_snapshot();
                        cx.notify();
                    }))
                    .child(Self::action_button(cx, "mouse-capture", "Capture (5s)", false, |this, cx| {
                        this.mouse_capture(cx);
                    }))
                    .into_any(),
            ),
        ];
        if !self.mouse_result.is_empty() {
            rows.push(
                div()
                    .whitespace_normal()
                    .text_color(rgba(0xe6e9f0ff))
                    .child(self.mouse_result.clone())
                    .into_any(),
            );
        }
        if !self.mouse_error.is_empty() {
            rows.push(
                div()
                    .whitespace_normal()
                    .text_color(rgb(0xe06c75))
                    .child(format!("Mouse state unavailable: {}", self.mouse_error))
                    .into_any(),
            );
        }
        rows.push(
            div()
                .whitespace_normal()
                .text_size(px(12.))
                .text_color(rgba(0x9aa5ceff))
                .child(self.mouse_text.clone())
                .into_any(),
        );
        Self::section("MOUSE REMAP", rows)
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
            .relative()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if this.cat_kind.is_some() && event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close_cat(cx);
                }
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
                            .child("Input"),
                    )
                    .child(
                        div()
                            .text_color(rgba(0x9aa5ceff))
                            .child("Keyboard, pointer, touchpad, cursor, and mouse remaps."),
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
        assert_eq!(join_variants("azerty", "", false), "azerty");
        assert_eq!(join_variants("azerty", "", true), "azerty,");
        assert_eq!(join_variants("azerty", "winkeys", true), "azerty,winkeys");
        assert_eq!(join_variants("", "winkeys", true), ",winkeys");
        assert_eq!(join_variants("", "", true), "");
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
