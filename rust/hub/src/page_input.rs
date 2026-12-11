//! Input settings page: keyboard layout/variants/options, cursor,
//! pointer, touchpad, and key repeat, plus the simplified mouse-remap
//! tab. Mirrors `ryoku/hub/quickshell/pages/InputPage.qml` and its
//! schema (`schema/InputPage.js`), except where the brief simplifies:
//! single layout/variant pickers write the whole comma string in the
//! text fields (the fields themselves preserve comma strings verbatim),
//! and the mouse tab is a snapshot + capture, not the full remapper UI.
//!
//! Persistence is the QML Hub's: load the effective store with
//! `redku-hub desktop get`, mutate it in place, save the whole store
//! with `redku-hub desktop save <json>`. Typed control state is synced
//! back into the store on Save; text fields are read verbatim then.

use gpui::{
    div, prelude::*, px, rgb, rgba, Context, Entity, EntityInputHandler, FontWeight, Render,
    ScrollHandle, Window,
};
use serde_json::{json, Value};
use std::process::Command;

use crate::{backend, text_field::TextField};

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
enum PickKind {
    Layout,
    Variant,
    CursorTheme,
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
    store_loaded: bool,
    load_error: Option<String>,
    save_result: String,
    keymap_result: String,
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

fn set_field(
    field: &Entity<TextField>,
    text: &str,
    window: &mut Window,
    cx: &mut Context<InputPage>,
) {
    let text = text.to_string();
    field.update(cx, |tf, tf_cx| {
        let end = tf.text.encode_utf16().count();
        tf.replace_text_in_range(Some(0..end), &text, window, tf_cx);
    });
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
        let options_field = make_field(cx, "e.g. caps:escape,compose:ralt", &kb_options);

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

        let mut page = InputPage {
            tab: Tab::Keyboard,
            scroll: ScrollHandle::new(),
            store_loaded,
            load_error,
            save_result: String::new(),
            keymap_result: String::new(),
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
            store,
        };
        page.load_mouse_snapshot();
        page
    }

    // --- state sync / persistence ------------------------------------------

    fn sync_store(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout_field.read(cx).text.clone();
        let variant = self.variant_field.read(cx).text.clone();
        let options = self.options_field.read(cx).text.clone();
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
            Ok(_) => "Saved. Settings applied live.".to_string(),
            Err(err) => format!("Save failed: {err}"),
        };
        cx.notify();
    }

    fn apply_keymap(&mut self, cx: &mut Context<Self>) {
        let layout_raw = self.layout_field.read(cx).text.clone();
        let variant = self.variant_field.read(cx).text.clone();
        let options = self.options_field.read(cx).text.clone();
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
        self.keymap_result = match output {
            Ok(output) => {
                let mut text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if !stderr.is_empty() {
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&stderr);
                }
                if output.status.success() {
                    if text.is_empty() {
                        "Applied to the login screen, TTYs, and boot prompt.".to_string()
                    } else {
                        format!("Applied: {text}")
                    }
                } else if text.is_empty() {
                    format!("Apply failed: {}", output.status)
                } else {
                    format!("Apply failed ({}): {text}", output.status)
                }
            }
            Err(err) => format!("Apply failed: redku-host: {err}"),
        };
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

    fn picker_list(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        entries: &[Named],
        selected: &str,
        kind: PickKind,
    ) -> gpui::AnyElement {
        let mut list = div()
            .flex()
            .flex_col()
            .gap_1()
            .rounded_md()
            .border_1()
            .border_color(rgba(0x2a2e3aff))
            .bg(rgba(0x14161cff))
            .p_2();
        if entries.is_empty() {
            list = list.child(
                div()
                    .text_color(rgba(0x9aa5ceff))
                    .child("(none available)".to_string()),
            );
            return list.into_any();
        }
        for (index, entry) in entries.iter().enumerate() {
            let code = entry.code.clone();
            let active = entry.code == selected;
            list = list.child(
                div()
                    .id((prefix, index as u64))
                    .flex()
                    .gap_3()
                    .items_center()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .bg(if active {
                        rgba(0x7aa2f7ff)
                    } else {
                        rgba(0x00000000)
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        match kind {
                            PickKind::Layout => {
                                set_field(&this.layout_field, &code, window, cx);
                                this.variants = load_variants(&code);
                            }
                            PickKind::Variant => {
                                set_field(&this.variant_field, &code, window, cx);
                            }
                            PickKind::CursorTheme => {
                                this.cursor_theme = code.clone();
                            }
                        }
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(110.))
                            .flex_none()
                            .text_color(if active {
                                rgba(0x10131aff)
                            } else {
                                rgba(0xe6e9f0ff)
                            })
                            .child(code_display(&entry.code)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .whitespace_normal()
                            .text_color(if active {
                                rgba(0x10131aff)
                            } else {
                                rgba(0x9aa5ceff)
                            })
                            .child(entry.name.clone()),
                    ),
            );
        }
        list.into_any()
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
        let primary_layout = layout_text
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let variant_text = self.variant_field.read(cx).text.clone();

        let mut keyboard_rows: Vec<gpui::AnyElement> = vec![
            Self::field_row(
                "Layout",
                "What your keys type: QWERTY, AZERTY, Dvorak. Comma-separated layouts are saved verbatim.",
                self.layout_field.clone(),
            ),
            div()
                .text_size(px(12.))
                .text_color(rgba(0x9aa5ceff))
                .child("Layout picker".to_string())
                .into_any(),
            self.picker_list(cx, "layout", &self.layouts, &primary_layout, PickKind::Layout),
            Self::field_row(
                "Style (variant)",
                "A tweak on the layout, like intl or Colemak. Comma-separated variants are saved verbatim.",
                self.variant_field.clone(),
            ),
            div()
                .text_size(px(12.))
                .text_color(rgba(0x9aa5ceff))
                .child("Variant picker".to_string())
                .into_any(),
            self.picker_list(cx, "variant", &self.variants, &variant_text, PickKind::Variant),
            Self::field_row(
                "Options",
                "Raw xkb options, comma separated, saved verbatim (e.g. caps:escape,compose:ralt).",
                self.options_field.clone(),
            ),
            self.toggle_row(
                cx,
                Toggle::Numlock,
                "Numlock on at login",
                "Start each session with the keypad typing digits.",
            ),
            Self::setting_row(
                "Apply system-wide",
                "Run redku-host keymap apply with the field values above: login screen, TTYs, and boot prompt.",
                Self::action_button(cx, "apply-keymap", "Apply Keymap", false, |this, cx| {
                    this.apply_keymap(cx);
                })
                .into_any(),
            ),
        ];
        if !self.keymap_result.is_empty() {
            let failed = self.keymap_result.contains("failed");
            keyboard_rows.push(
                div()
                    .whitespace_normal()
                    .text_color(if failed {
                        rgb(0xe06c75)
                    } else {
                        rgba(0x9aa5ceff)
                    })
                    .child(self.keymap_result.clone())
                    .into_any(),
            );
        }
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
            self.picker_list(
                cx,
                "cursor-theme",
                &self.cursors,
                &self.cursor_theme,
                PickKind::CursorTheme,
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

fn code_display(code: &str) -> String {
    if code.is_empty() {
        "(default)".to_string()
    } else {
        code.to_string()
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
        div()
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
            )
    }
}
