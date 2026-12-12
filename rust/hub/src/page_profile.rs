//! Profile page (GPUI slice): the Profile plate customization from
//! `ryoku/hub/quickshell/pages/ProfilePage.qml` + `ProfileToolbar.qml`,
//! plus the whole-desktop rice manager.
//!
//! What QML actually exposes on the Profile page: the plate is customized
//! through ProfileStore (`~/.config/redku/profile.json`, see
//! `ryoku/ui/Singletons/ProfileStore.qml`) — a FULL/MINIMAL preset
//! (ProfileToolbar `applyPreset`, writes preset + the nine block flags),
//! per-block eye-chip toggles (`blocks.<id>`, default on), inline
//! `text.name` / `text.tagline` edits, `heroSide`, the `vitals` callout
//! list, hero kind/source (HeroEditor), Reset to `{}`, and share actions
//! `redku-hub profile export <path>` / `profile import <path>`. This page
//! ports those as fields/toggles/segmented controls and deep-merges +
//! writes profile.json exactly like ProfileStore.put/reset.
//!
//! Rices have no QML page in this tree (hub README: CLI-only), but the
//! backend verbs exist, so at the brief's request this page also surfaces
//! them: `redku-hub rice list|apply <slug>|capture [--force] <name>|
//! fork <slug>|delete <slug>|restore [previous]|import <folder>|
//! export <slug> <dir>|preflight`. There is no rename verb: `fork` is the
//! duplicate-as-copy path (`<slug>-copy`, name + " copy") and
//! `capture --force` is the replace path; the UI labels say so.
//!
//! The HeroEditor is ported as an inline section (preview frame with
//! draggable focal point, gallery tiles, zoom/dither sliders, invert);
//! profile export/import go through the platform file prompts like
//! QML's PickFile dialogs. Remaining deviations: a custom hero shows
//! raw in the preview (QML's live dither shader has no GPUI analogue;
//! the dither/invert keys still save), there is no drag-drop adopt
//! (the YOUR IMAGE tile opens the file prompt), and the plate itself
//! (live marble/telemetry render, PNG grab export) is not ported yet.

use std::path::PathBuf;

use gpui::{
    div, img, prelude::*, px, rgba, Bounds, Context, Div, ElementId, Entity, FontWeight, ObjectFit,
    Pixels, Point, Render, ScrollHandle, Stateful, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;

// Palette matching main.rs.
const ACCENT: u32 = 0x7aa2f7ff;
const ON_ACCENT: u32 = 0x10131aff;
const PAGE_BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x14161cff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const LINE: u32 = 0x2a2e3aff;
const TRACK: u32 = 0x2e3444ff;
const FIELD_BORDER: u32 = 0x3b4252ff;
const ERR: u32 = 0xe06c75ff;

/// ProfileToolbar preset FULL block set.
const BLOCKS_FULL: &[(&str, &str)] = &[
    ("epithets", "Epithets"),
    ("telemetry", "Telemetry"),
    ("specs", "Specs"),
    ("packages", "Packages"),
    ("palette", "Palette"),
    ("barcode", "Barcode"),
    ("signal", "Signal"),
    ("watermark", "Watermark"),
    ("marginalia", "Marginalia"),
];
/// ProfilePage telemetry pins, in pin order.
const VITALS: &[(&str, &str)] = &[
    ("core", "Core (CPU)"),
    ("gpu", "GPU"),
    ("mem", "Memory"),
    ("net", "Network"),
    ("frac", "Fracture (edition)"),
];

// ---------------------------------------------------------------------------
// profile.json helpers (ProfileStore get/put/reset)
// ---------------------------------------------------------------------------

fn config_home() -> PathBuf {
    if let Some(value) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(value)
    } else {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
    }
}

fn profile_config_path() -> PathBuf {
    config_home().join("redku").join("profile.json")
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn current_user() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string())
}

/// Paths.picturesDir: XDG_PICTURES_DIR (trailing slashes trimmed)
/// unless empty or the home dir itself, else ~/Pictures.
fn pictures_dir() -> PathBuf {
    pictures_dir_from(
        &std::env::var("XDG_PICTURES_DIR").unwrap_or_default(),
        &home_dir(),
    )
}

fn pictures_dir_from(xdg: &str, home: &str) -> PathBuf {
    let clean = xdg.trim_end_matches('/');
    if !clean.is_empty() && clean != home {
        PathBuf::from(clean)
    } else {
        PathBuf::from(home).join("Pictures")
    }
}

fn profile_dir() -> PathBuf {
    config_home().join("redku").join("profile")
}

/// The baked marble hero, installed beside the QML hub art.
fn marble_path() -> PathBuf {
    let rel = "quickshell/hub/art/profile-hero.png";
    let in_config = config_home().join(rel);
    if in_config.exists() {
        return in_config;
    }
    PathBuf::from("/usr/share/redku/config").join(rel)
}

/// The hero preview frame size; focal math divides by these.
const PREVIEW_W: f32 = 320.0;
const PREVIEW_H: f32 = 220.0;

/// The baked gallery set (HeroEditor.qml galleryArt).
const GALLERY_ART: &[&str] = &[
    "david.png",
    "aurelius.png",
    "laocoon.png",
    "moon.png",
    "needle.png",
    "katana.png",
    "hawk.png",
    "mic.png",
    "camera.png",
    "rashin-hero.png",
];

/// Drag payload for the hero sliders.
#[derive(Clone)]
struct HeroSliderDrag {
    which: u8,
    #[allow(dead_code)]
    position: Point<Pixels>,
}

impl HeroSliderDrag {
    fn with_position(mut self, position: Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for HeroSliderDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Drag payload for the focal-point frame drag.
#[derive(Clone)]
struct FocalDrag {
    #[allow(dead_code)]
    position: Point<Pixels>,
}

impl FocalDrag {
    fn with_position(mut self, position: Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for FocalDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Records a slider track's painted bounds each frame.
struct BoundsRecorder {
    inner: gpui::Stateful<gpui::Div>,
    cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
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

/// Reads profile.json the way ProfileStore._load does: missing or torn
/// content is an empty object, not an error the page must surface.
fn read_profile(path: &PathBuf) -> Value {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    }
}

fn write_profile(path: &PathBuf, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    std::fs::write(path, text).map_err(|err| err.to_string())
}

fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

fn get_string(root: &Value, path: &str, default: &str) -> String {
    match get_path(root, path) {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        _ => default.to_string(),
    }
}

/// ProfileStore._merge: objects merge recursively, everything else replaces.
fn merge_into(base: &mut Value, patch: &Value) {
    if !base.is_object() {
        *base = json!({});
    }
    if let Value::Object(patch_map) = patch {
        let base_map = base.as_object_mut().expect("merge_into base is an object");
        for (key, value) in patch_map {
            match base_map.get_mut(key) {
                Some(current) => merge_into(current, value),
                None => {
                    base_map.insert(key.clone(), value.clone());
                }
            }
        }
    } else {
        *base = patch.clone();
    }
}

// ---------------------------------------------------------------------------
// rice list parsing (`redku-hub rice list` entries)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct RiceEntry {
    slug: String,
    name: String,
    author: String,
    blurb: String,
    compat: String,
    created_with: String,
    active: bool,
    live: bool,
}

fn rice_entries(value: &Value) -> Vec<RiceEntry> {
    let Some(rows) = value.as_array() else {
        return Vec::new();
    };
    let text = |row: &Value, key: &str| {
        row.get(key)
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string()
    };
    let flag = |row: &Value, key: &str| {
        row.get(key)
            .and_then(|value| value.as_bool())
            .unwrap_or(false)
    };
    rows.iter()
        .map(|row| RiceEntry {
            slug: text(row, "slug"),
            name: text(row, "name"),
            author: text(row, "author"),
            blurb: text(row, "blurb"),
            compat: text(row, "compat"),
            created_with: text(row, "createdWith"),
            active: flag(row, "active"),
            live: flag(row, "live"),
        })
        .filter(|rice| !rice.slug.is_empty())
        .collect()
}

fn load_rices() -> Result<Vec<RiceEntry>, String> {
    Ok(rice_entries(&backend::run_json(&["rice", "list"])?))
}

/// One-line summary of `redku-hub rice preflight` (the coverage readout
/// the old QML capture card showed before naming a rice).
fn preflight_summary() -> String {
    match backend::run_json(&["rice", "preflight"]) {
        Ok(value) => {
            let flag = |key: &str| value.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
            let layers = value
                .get("layers")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "Capture now saves: wallpaper {} ({}), plugins {}, palette {}, profile {}, layers [{}].",
                if flag("wallpaper") { "yes" } else { "no" },
                if flag("live") { "live video" } else { "still" },
                flag("plugins"),
                if flag("fixed") { "fixed" } else { "follow wallpaper" },
                flag("profile"),
                if layers.is_empty() { "none" } else { &layers },
            )
        }
        Err(err) => format!("Capture coverage unavailable: {err}"),
    }
}

// ---------------------------------------------------------------------------
// TextField plumbing (as in page_lists)
// ---------------------------------------------------------------------------

fn make_field<V: 'static>(
    cx: &mut Context<V>,
    placeholder: &str,
    initial: &str,
) -> Entity<TextField> {
    let field = cx.new(|cx| TextField::new(cx, placeholder));
    if !initial.is_empty() {
        field.update(cx, |field, _cx| field.text = initial.to_string());
    }
    field
}

fn field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>) -> String {
    field.read(cx).text.clone()
}

fn set_field_text<V: 'static>(field: &Entity<TextField>, cx: &mut Context<V>, text: &str) {
    field.update(cx, |field, _cx| field.text = text.to_string());
}

// ---------------------------------------------------------------------------
// Shared hand-rolled controls (palette = main.rs)
// ---------------------------------------------------------------------------

fn solid_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .font_weight(FontWeight::BOLD)
        .bg(rgba(ACCENT))
        .text_color(rgba(ON_ACCENT))
        .child(label.to_string())
}

fn ghost_button(id: impl Into<ElementId>, label: &str) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(FIELD_BORDER))
        .text_color(rgba(DIM))
        .child(label.to_string())
}

/// Segmented member: accent when it is the current value.
fn chip(id: impl Into<ElementId>, label: &str, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .border_1()
        .border_color(rgba(if selected { ACCENT } else { FIELD_BORDER }))
        .bg(rgba(if selected { ACCENT } else { PANEL }))
        .text_color(rgba(if selected { ON_ACCENT } else { DIM }))
        .child(label.to_string())
}

fn toggle_control(
    id: String,
    on: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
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
        .border_color(rgba(FIELD_BORDER))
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

fn notice_line(notice: &str, is_error: bool) -> gpui::AnyElement {
    if notice.is_empty() {
        return div().into_any();
    }
    div()
        .text_size(px(13.))
        .text_color(rgba(if is_error { ERR } else { DIM }))
        .child(notice.to_string())
        .into_any()
}

/// Label + description on the left, control on the right (a settings row).
fn row_shell(label: &str, desc: &str, control: gpui::AnyElement) -> gpui::AnyElement {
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
        .border_color(rgba(LINE))
        .child(left)
        .child(control)
        .into_any()
}

// ---------------------------------------------------------------------------
// ProfilePage
// ---------------------------------------------------------------------------

pub struct ProfilePage {
    scroll: ScrollHandle,
    notice: String,
    notice_error: bool,
    // rices
    rices: Vec<RiceEntry>,
    rice_error: Option<String>,
    preflight: String,
    capture_name: Entity<TextField>,
    capture_force: bool,
    rice_export_dir: Entity<TextField>,
    rice_import_dir: Entity<TextField>,
    armed_delete: Option<String>,
    // profile plate (profile.json)
    profile: Value,
    profile_path: PathBuf,
    name_field: Entity<TextField>,
    tagline_field: Entity<TextField>,
    zoom_cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    dither_cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    hero_drag_start: Option<Point<Pixels>>,
    hero_base_focal: (f64, f64),
    confirming_reset: bool,
}

impl ProfilePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let profile_path = profile_config_path();
        let profile = read_profile(&profile_path);
        let name_initial = get_string(&profile, "text.name", &current_user());
        let tagline_initial = get_string(&profile, "text.tagline", "");

        let (rices, rice_error) = match load_rices() {
            Ok(rice_list) => (rice_list, None),
            Err(err) => (Vec::new(), Some(err)),
        };

        ProfilePage {
            scroll: ScrollHandle::new(),
            notice: String::new(),
            notice_error: false,
            rices,
            rice_error,
            preflight: preflight_summary(),
            capture_name: make_field(cx, "Name for the captured rice (e.g. My Setup)", ""),
            capture_force: false,
            rice_export_dir: make_field(cx, "Export directory for rice export (e.g. ~/rices)", ""),
            rice_import_dir: make_field(cx, "Folder holding a rice.json to import", ""),
            armed_delete: None,
            profile,
            profile_path,
            name_field: make_field(cx, "display name on the plate", &name_initial),
            tagline_field: make_field(
                cx,
                "A live specimen - cracked, shot on black.",
                &tagline_initial,
            ),
            zoom_cell: std::rc::Rc::new(std::cell::RefCell::new(None)),
            dither_cell: std::rc::Rc::new(std::cell::RefCell::new(None)),
            hero_drag_start: None,
            hero_base_focal: (0.5, 0.4),
            confirming_reset: false,
        }
    }

    fn set_notice(&mut self, text: &str, error: bool) {
        self.notice = text.to_string();
        self.notice_error = error;
    }

    fn refresh_rices(&mut self) {
        match load_rices() {
            Ok(list) => {
                self.rices = list;
                self.rice_error = None;
            }
            Err(err) => self.rice_error = Some(err),
        }
        self.preflight = preflight_summary();
    }

    // -- rice actions (exact backend argv) ------------------------------------

    fn rice_done(&mut self, cx: &mut Context<Self>, ok_text: String) {
        self.armed_delete = None;
        self.refresh_rices();
        self.set_notice(&ok_text, false);
        cx.notify();
    }

    fn rice_failed(&mut self, cx: &mut Context<Self>, err: String) {
        self.set_notice(&err, true);
        cx.notify();
    }

    fn apply_rice(&mut self, cx: &mut Context<Self>, slug: String) {
        match backend::run(&["rice", "apply", &slug]) {
            Ok(_) => self.rice_done(cx, format!("Applied rice “{slug}”.")),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn fork_rice(&mut self, cx: &mut Context<Self>, slug: String) {
        match backend::run(&["rice", "fork", &slug]) {
            Ok(_) => self.rice_done(
                cx,
                format!("Forked “{slug}” as a copy (no rename verb exists)."),
            ),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn delete_rice(&mut self, cx: &mut Context<Self>, slug: String) {
        match backend::run(&["rice", "delete", &slug]) {
            Ok(_) => self.rice_done(cx, format!("Deleted rice “{slug}”.")),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn export_rice(&mut self, cx: &mut Context<Self>, slug: String) {
        let dir = field_text(&self.rice_export_dir, cx);
        let dir = dir.trim();
        if dir.is_empty() {
            self.set_notice("Enter an export directory above, then Export.", true);
            cx.notify();
            return;
        }
        match backend::run(&["rice", "export", &slug, dir]) {
            Ok(_) => self.rice_done(cx, format!("Exported “{slug}” to {dir}.")),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn arm_or_delete(&mut self, cx: &mut Context<Self>, slug: String) {
        if self.armed_delete.as_deref() == Some(slug.as_str()) {
            self.delete_rice(cx, slug);
        } else {
            self.armed_delete = Some(slug);
            self.set_notice("Press Delete again to confirm.", false);
            cx.notify();
        }
    }

    fn capture_rice(&mut self, cx: &mut Context<Self>) {
        let name = field_text(&self.capture_name, cx);
        let name = name.trim().to_string();
        if name.is_empty() {
            self.set_notice("Name the rice to capture the current desktop.", true);
            cx.notify();
            return;
        }
        let result = if self.capture_force {
            backend::run(&["rice", "capture", "--force", &name])
        } else {
            backend::run(&["rice", "capture", &name])
        };
        match result {
            Ok(_) => {
                set_field_text(&self.capture_name, cx, "");
                self.rice_done(cx, format!("Captured the current desktop as “{name}”."))
            }
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn restore_rice(&mut self, cx: &mut Context<Self>, previous: bool) {
        let result = if previous {
            backend::run(&["rice", "restore", "previous"])
        } else {
            backend::run(&["rice", "restore"])
        };
        match result {
            Ok(_) => self.rice_done(
                cx,
                if previous {
                    "Restored the previous setup.".to_string()
                } else {
                    "Restored the baseline setup.".to_string()
                },
            ),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    fn import_rice(&mut self, cx: &mut Context<Self>) {
        let folder = field_text(&self.rice_import_dir, cx);
        let folder = folder.trim().to_string();
        if folder.is_empty() {
            self.set_notice("Enter the folder holding rice.json to import.", true);
            cx.notify();
            return;
        }
        match backend::run(&["rice", "import", &folder]) {
            Ok(_) => self.rice_done(cx, format!("Imported rice from {folder}.")),
            Err(err) => self.rice_failed(cx, err),
        }
    }

    // -- profile plate actions (ProfileStore.put / reset) ----------------------

    fn put_profile(&mut self, cx: &mut Context<Self>, patch: Value) -> bool {
        merge_into(&mut self.profile, &patch);
        let ok = match write_profile(&self.profile_path, &self.profile) {
            Ok(()) => {
                self.notice_error = false;
                true
            }
            Err(err) => {
                self.set_notice(&format!("Could not write profile.json: {err}"), true);
                false
            }
        };
        cx.notify();
        ok
    }

    fn reload_profile_fields(&mut self, cx: &mut Context<Self>) {
        self.profile = read_profile(&self.profile_path);
        let name = get_string(&self.profile, "text.name", &current_user());
        let tagline = get_string(&self.profile, "text.tagline", "");
        set_field_text(&self.name_field, cx, &name);
        set_field_text(&self.tagline_field, cx, &tagline);
        self.confirming_reset = false;
    }

    /// ProfileToolbar.applyPreset, verbatim patches.
    fn apply_preset(&mut self, cx: &mut Context<Self>, key: String) {
        let patch = if key == "minimal" {
            json!({
                "preset": "minimal",
                "blocks": {
                    "epithets": false, "telemetry": false, "packages": false,
                    "palette": false, "barcode": false, "signal": false,
                    "watermark": false, "specs": true, "marginalia": true
                }
            })
        } else {
            json!({
                "preset": "full",
                "blocks": {
                    "epithets": true, "telemetry": true, "specs": true,
                    "packages": true, "palette": true, "barcode": true,
                    "signal": true, "watermark": true, "marginalia": true
                }
            })
        };
        self.put_profile(cx, patch);
    }

    fn toggle_block(&mut self, cx: &mut Context<Self>, block: String) {
        let current = get_path(&self.profile, &format!("blocks.{block}"))
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        let mut blocks = serde_json::Map::new();
        blocks.insert(block, json!(!current));
        self.put_profile(cx, json!({"blocks": blocks}));
    }

    fn vital_on(&self, key: &str) -> bool {
        match get_path(&self.profile, "vitals") {
            Some(Value::Array(items)) => items.iter().any(|item| item.as_str() == Some(key)),
            _ => true,
        }
    }

    fn toggle_vital(&mut self, cx: &mut Context<Self>, key: String) {
        let enabled: Vec<Value> = VITALS
            .iter()
            .filter(|(id, _)| {
                let on = self.vital_on(id);
                if *id == key.as_str() {
                    !on
                } else {
                    on
                }
            })
            .map(|(id, _)| json!(id))
            .collect();
        self.put_profile(cx, json!({"vitals": enabled}));
    }

    fn set_hero_side(&mut self, cx: &mut Context<Self>, side: String) {
        self.put_profile(cx, json!({"heroSide": side}));
    }

    fn hero_num(&self, key: &str, default: f64) -> f64 {
        get_path(&self.profile, &format!("hero.{key}"))
            .and_then(|value| value.as_f64())
            .unwrap_or(default)
    }

    fn hero_kind(&self) -> String {
        get_string(&self.profile, "hero.kind", "default")
    }

    fn hero_source(&self) -> String {
        get_path(&self.profile, "hero.source")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string()
    }

    /// HeroEditor.commit: one put with every hero key.
    #[allow(clippy::too_many_arguments)]
    fn commit_hero(
        &mut self,
        cx: &mut Context<Self>,
        kind: &str,
        source: &str,
        focal_x: f64,
        focal_y: f64,
        zoom: f64,
        dither: f64,
        invert: bool,
    ) {
        self.put_profile(
            cx,
            json!({"hero": {
                "kind": kind, "source": source,
                "focalX": focal_x, "focalY": focal_y,
                "zoom": zoom, "dither": dither, "invert": invert
            }}),
        );
    }

    fn pick_marble(&mut self, cx: &mut Context<Self>) {
        self.commit_hero(
            cx,
            "default",
            "",
            self.hero_num("focalX", 0.5),
            self.hero_num("focalY", 0.4),
            self.hero_num("zoom", 1.0),
            self.hero_num("dither", 1.0),
            get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
    }

    fn pick_gallery(&mut self, cx: &mut Context<Self>, name: &str) {
        self.commit_hero(
            cx,
            "gallery",
            name,
            self.hero_num("focalX", 0.5),
            self.hero_num("focalY", 0.4),
            self.hero_num("zoom", 1.0),
            self.hero_num("dither", 1.0),
            get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
    }

    /// adoptCustom: copy the picked image into the profile dir as
    /// hero.<ext>, then adopt it centred at zoom 1.
    fn adopt_custom(&mut self, cx: &mut Context<Self>, path: &std::path::Path) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png")
            .to_lowercase();
        let dir = profile_dir();
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.set_notice(&format!("Could not create the profile folder: {err}"), true);
            cx.notify();
            return;
        }
        let dest = dir.join(format!("hero.{ext}"));
        match std::fs::copy(path, &dest) {
            Ok(_) => {
                let source = format!("hero.{ext}");
                self.commit_hero(
                    cx,
                    "custom",
                    &source,
                    0.5,
                    0.5,
                    1.0,
                    self.hero_num("dither", 1.0),
                    get_path(&self.profile, "hero.invert")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                );
            }
            Err(err) => {
                self.set_notice(&format!("Could not copy the hero image: {err}"), true);
                cx.notify();
            }
        }
    }

    fn set_focal(&mut self, cx: &mut Context<Self>, focal_x: f64, focal_y: f64) {
        self.commit_hero(
            cx,
            &self.hero_kind(),
            &self.hero_source(),
            focal_x.clamp(0.0, 1.0),
            focal_y.clamp(0.0, 1.0),
            self.hero_num("zoom", 1.0),
            self.hero_num("dither", 1.0),
            get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
    }

    fn set_zoom(&mut self, cx: &mut Context<Self>, zoom: f64) {
        self.commit_hero(
            cx,
            &self.hero_kind(),
            &self.hero_source(),
            self.hero_num("focalX", 0.5),
            self.hero_num("focalY", 0.4),
            zoom,
            self.hero_num("dither", 1.0),
            get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
    }

    fn set_dither(&mut self, cx: &mut Context<Self>, dither: f64) {
        self.commit_hero(
            cx,
            &self.hero_kind(),
            &self.hero_source(),
            self.hero_num("focalX", 0.5),
            self.hero_num("focalY", 0.4),
            self.hero_num("zoom", 1.0),
            dither,
            get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        );
    }

    fn set_invert(&mut self, cx: &mut Context<Self>, invert: bool) {
        self.commit_hero(
            cx,
            &self.hero_kind(),
            &self.hero_source(),
            self.hero_num("focalX", 0.5),
            self.hero_num("focalY", 0.4),
            self.hero_num("zoom", 1.0),
            self.hero_num("dither", 1.0),
            invert,
        );
    }

    fn apply_name(&mut self, cx: &mut Context<Self>) {
        let text = field_text(&self.name_field, cx);
        self.put_profile(cx, json!({"text": {"name": text.trim()}}));
    }

    fn apply_tagline(&mut self, cx: &mut Context<Self>) {
        let text = field_text(&self.tagline_field, cx);
        self.put_profile(cx, json!({"text": {"tagline": text.trim()}}));
    }

    fn reset_profile(&mut self, cx: &mut Context<Self>) {
        self.profile = json!({});
        match std::fs::write(&self.profile_path, "{}") {
            Ok(()) => {
                self.set_notice("Reset to the stock plate.", false);
                // Fields fall back to the QML defaults (current user, empty tagline).
                self.reload_profile_fields(cx);
            }
            Err(err) => self.set_notice(&format!("Could not write profile.json: {err}"), true),
        }
        cx.notify();
    }

    fn export_profile_to(&mut self, cx: &mut Context<Self>, path: &str) {
        match backend::run(&["profile", "export", path]) {
            Ok(_) => self.set_notice(&format!("Exported profile to {path}."), false),
            Err(err) => self.set_notice(&err, true),
        }
        cx.notify();
    }

    fn import_profile_from(&mut self, cx: &mut Context<Self>, path: &std::path::Path) {
        match backend::run(&["profile", "import", &path.to_string_lossy()]) {
            Ok(_) => {
                self.reload_profile_fields(cx);
                self.set_notice("Imported profile.", false);
            }
            Err(err) => self.set_notice(&err, true),
        }
        cx.notify();
    }

    // -- rendering -------------------------------------------------------------

    fn segmented(
        &self,
        cx: &mut Context<Self>,
        prefix: &'static str,
        options: &[(&'static str, &'static str)],
        current: &str,
        apply: fn(&mut Self, &mut Context<Self>, String),
    ) -> gpui::AnyElement {
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_1()
            .p_1()
            .rounded_md()
            .bg(rgba(PAGE_BG))
            .border_1()
            .border_color(rgba(LINE));
        for (index, (value, label)) in options.iter().enumerate() {
            let picked = value.to_string();
            row = row.child(
                chip((prefix, index as u64), label, *value == current).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        apply(this, cx, picked.clone());
                    },
                )),
            );
        }
        row.into_any()
    }

    fn text_row(
        &self,
        cx: &mut Context<Self>,
        label: &str,
        desc: &str,
        field: &Entity<TextField>,
        button: (&'static str, &'static str),
        apply: fn(&mut Self, &mut Context<Self>),
    ) -> gpui::AnyElement {
        let (button_label, button_id) = button;
        let control = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().w(px(280.)).child(field.clone()))
            .child(
                ghost_button(button_id, button_label)
                    .on_click(cx.listener(move |this, _event, _window, cx| apply(this, cx))),
            )
            .into_any();
        row_shell(label, desc, control)
    }

    fn hero_art_path(&self) -> Option<PathBuf> {
        match self.hero_kind().as_str() {
            "custom" => {
                let source = self.hero_source();
                if source.is_empty() {
                    None
                } else {
                    Some(profile_dir().join(source))
                }
            }
            "gallery" => {
                let source = self.hero_source();
                if source.is_empty() {
                    None
                } else {
                    Some(pictures_dir().join("ryodecors").join(source))
                }
            }
            _ => Some(marble_path()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hero_slider(
        &self,
        cx: &mut Context<Self>,
        which: u8,
        label: &str,
        lo: f64,
        hi: f64,
        value: f64,
        cell: &std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    ) -> gpui::AnyElement {
        fn apply_at(
            this: &mut ProfilePage,
            cx: &mut Context<ProfilePage>,
            which: u8,
            lo: f64,
            hi: f64,
            cell: &std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
            x: f32,
        ) {
            let bounds_copy = *cell.borrow();
            if let Some(bounds) = bounds_copy {
                let width = f32::from(bounds.size.width);
                if width > 0.0 {
                    let f = ((x - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0);
                    let v = (lo + f64::from(f) * (hi - lo)) * 20.0;
                    let v = v.round() / 20.0;
                    if which == 0 {
                        this.set_zoom(cx, v);
                    } else {
                        this.set_dither(cx, v);
                    }
                }
            }
        }
        let frac = (((value - lo) / (hi - lo)) as f32).clamp(0.0, 1.0);
        let cell_track = cell.clone();
        let cell_drag = cell.clone();
        let track = div()
            .id(("hero-slider", which as u64))
            .relative()
            .w(px(220.))
            .h(px(24.))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _w, cx| {
                    apply_at(
                        this,
                        cx,
                        which,
                        lo,
                        hi,
                        &cell_track,
                        f32::from(event.position.x),
                    );
                }),
            )
            .on_drag(
                HeroSliderDrag {
                    which,
                    position: Point::default(),
                },
                |drag, position, _w, cx| cx.new(|_| drag.clone().with_position(position)),
            )
            .on_drag_move(cx.listener(
                |this, event: &gpui::DragMoveEvent<HeroSliderDrag>, _w, cx| {
                    let drag = event.drag(cx).clone();
                    let cell = if drag.which == 0 {
                        this.zoom_cell.clone()
                    } else {
                        this.dither_cell.clone()
                    };
                    let (lo, hi) = if drag.which == 0 {
                        (1.0, 3.0)
                    } else {
                        (1.0, 6.0)
                    };
                    apply_at(
                        this,
                        cx,
                        drag.which,
                        lo,
                        hi,
                        &cell,
                        f32::from(event.event.position.x),
                    );
                },
            ))
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rgba(LINE))
                    .child(
                        div()
                            .h_full()
                            .w(px(220.0 * frac))
                            .rounded_full()
                            .bg(rgba(ACCENT)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(220.0 * frac - 7.0))
                    .top(px(5.))
                    .size(px(14.))
                    .rounded_full()
                    .bg(rgba(TEXT)),
            );
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(70.))
                    .text_size(px(11.))
                    .text_color(rgba(DIM))
                    .child(label.to_uppercase()),
            )
            .child(BoundsRecorder {
                inner: track,
                cell: cell_drag,
            })
            .child(
                div()
                    .w(px(44.))
                    .font_family("monospace")
                    .text_size(px(12.))
                    .text_color(rgba(TEXT))
                    .child(format!("{value:.2}")),
            )
            .into_any()
    }

    fn hero_tile(
        &self,
        cx: &mut Context<Self>,
        id: u64,
        label: &str,
        art: Option<PathBuf>,
        selected: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        let mut tile = div()
            .id(("hero-tile", id))
            .relative()
            .w(px(78.))
            .h(px(78.))
            .rounded_md()
            .cursor_pointer()
            .bg(rgba(PAGE_BG))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                on_click(this, cx);
            }));
        tile = if selected {
            tile.border_2().border_color(rgba(TEXT))
        } else {
            tile.border_1().border_color(rgba(LINE))
        };
        match art {
            Some(path) => {
                tile = tile.child(
                    div().absolute().inset(px(6.)).child(
                        img(path)
                            .id(("hero-tile-img", id))
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain),
                    ),
                );
            }
            None => {
                tile = tile.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(24.))
                        .text_color(rgba(DIM))
                        .child("+"),
                );
            }
        }
        tile.child(
            div()
                .absolute()
                .bottom(px(2.))
                .left(px(0.))
                .right(px(0.))
                .flex()
                .justify_center()
                .text_size(px(9.))
                .text_color(rgba(FAINT))
                .child(label.to_uppercase()),
        )
        .into_any()
    }

    /// The HeroEditor section (HeroEditor.qml): framed preview with a
    /// draggable focal point, art tiles, zoom/dither/invert.
    fn hero_editor(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let kind = self.hero_kind();
        let zoom = self.hero_num("zoom", 1.0);
        let focal_x = self.hero_num("focalX", 0.5);
        let focal_y = self.hero_num("focalY", 0.4);
        let inner_w = PREVIEW_W * zoom as f32;
        let inner_h = PREVIEW_H * zoom as f32;

        let mut preview_inner = div()
            .absolute()
            .left(px((PREVIEW_W - inner_w) * focal_x as f32))
            .top(px((PREVIEW_H - inner_h) * focal_y as f32))
            .w(px(inner_w))
            .h(px(inner_h));
        match self.hero_art_path() {
            Some(path) => {
                preview_inner = preview_inner.child(
                    img(path)
                        .id("hero-preview-img")
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Cover),
                );
            }
            None => {
                preview_inner = preview_inner.child(
                    div()
                        .w_full()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child("no hero image"),
                );
            }
        }
        let frame = div()
            .id("hero-frame")
            .relative()
            .w(px(PREVIEW_W))
            .h(px(PREVIEW_H))
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PAGE_BG))
            .overflow_hidden()
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _w, cx| {
                    this.hero_drag_start = Some(event.position);
                    this.hero_base_focal =
                        (this.hero_num("focalX", 0.5), this.hero_num("focalY", 0.4));
                    let _ = cx;
                }),
            )
            .on_drag(
                FocalDrag {
                    position: Point::default(),
                },
                |drag, position, _w, cx| cx.new(|_| drag.clone().with_position(position)),
            )
            .on_drag_move(
                cx.listener(|this, event: &gpui::DragMoveEvent<FocalDrag>, _w, cx| {
                    if let Some(start) = this.hero_drag_start {
                        let dx = f64::from(event.event.position.x - start.x) / f64::from(PREVIEW_W);
                        let dy = f64::from(event.event.position.y - start.y) / f64::from(PREVIEW_H);
                        let (bx, by) = this.hero_base_focal;
                        this.set_focal(cx, bx - dx, by - dy);
                    }
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _event, _window, _cx| {
                    this.hero_drag_start = None;
                }),
            )
            .child(preview_inner)
            .child(
                div()
                    .absolute()
                    .left(px(8.))
                    .bottom(px(6.))
                    .text_size(px(10.))
                    .text_color(rgba(FAINT))
                    .child("drag to frame"),
            );

        let mut tiles = div().flex().flex_row().flex_wrap().gap_2();
        let marble_selected = kind == "default";
        tiles = tiles.child(self.hero_tile(
            cx,
            0,
            "Marble",
            Some(marble_path()),
            marble_selected,
            |this, cx| this.pick_marble(cx),
        ));
        let custom_art = if kind == "custom" && !self.hero_source().is_empty() {
            Some(profile_dir().join(self.hero_source()))
        } else {
            None
        };
        tiles = tiles.child(self.hero_tile(
            cx,
            1,
            "Your image",
            custom_art,
            kind == "custom",
            |_this, cx| {
                crate::live::prompt_for_files(
                    cx,
                    gpui::PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: Some("Choose a hero image".into()),
                    },
                    |this, cx, paths| {
                        if let Some(path) = paths.and_then(|mut paths| paths.drain(..).next()) {
                            this.adopt_custom(cx, &path);
                        }
                    },
                );
            },
        ));
        for (index, name) in GALLERY_ART.iter().enumerate() {
            let name_owned = name.to_string();
            let label = name.trim_end_matches(".png").to_uppercase();
            tiles = tiles.child(self.hero_tile(
                cx,
                index as u64 + 2,
                &label,
                Some(pictures_dir().join("ryodecors").join(name)),
                kind == "gallery" && self.hero_source() == *name,
                move |this, cx| this.pick_gallery(cx, &name_owned),
            ));
        }

        let mut controls = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header("HERO"))
            .child(tiles)
            .child(self.hero_slider(cx, 0, "Zoom", 1.0, 3.0, zoom, &self.zoom_cell.clone()));
        if kind == "custom" {
            let invert_on = get_path(&self.profile, "hero.invert")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            controls = controls
                .child(self.hero_slider(
                    cx,
                    1,
                    "Dither",
                    1.0,
                    6.0,
                    self.hero_num("dither", 1.0),
                    &self.dither_cell.clone(),
                ))
                .child(row_shell(
                    "Invert",
                    "Invert the dithered custom hero.",
                    toggle_control(
                        "hero-invert".to_string(),
                        invert_on,
                        cx.listener(|this, _event, _window, cx| {
                            let on = !get_path(&this.profile, "hero.invert")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            this.set_invert(cx, on);
                        }),
                    ),
                ));
        }
        controls = controls.child(
            div()
                .text_size(px(11.))
                .font_family("monospace")
                .text_color(rgba(FAINT))
                .whitespace_normal()
                .child(format!(
                    "A custom image is dithered live. To bake your own art into this gallery:\n  ryodither <image> --out {}/ryodecors\n(needs Pillow; add --invert for a dark subject on a pale ground). Hand-tune any field in ~/.config/redku/profile.json.",
                    pictures_dir().display()
                )),
        );

        div()
            .flex()
            .flex_row()
            .items_start()
            .gap_4()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(PANEL))
            .child(frame)
            .child(controls)
            .into_any()
    }

    fn rice_row(&self, index: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let rice = &self.rices[index];
        let slug = rice.slug.clone();
        let mut left = div().flex_1().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().text_color(rgba(TEXT)).child(rice.name.clone()))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child(rice.slug.clone()),
                )
                .child(if rice.active {
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgba(ACCENT))
                        .text_color(rgba(ON_ACCENT))
                        .text_size(px(11.))
                        .child("CURRENT")
                        .into_any()
                } else if rice.live {
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgba(FIELD_BORDER))
                        .text_color(rgba(DIM))
                        .text_size(px(11.))
                        .child("LIVE WALL")
                        .into_any()
                } else {
                    div().into_any()
                }),
        );
        let mut meta = String::new();
        if !rice.author.is_empty() {
            meta.push_str(&format!("by {}", rice.author));
        }
        if !rice.compat.is_empty() && rice.compat != "ok" {
            if !meta.is_empty() {
                meta.push_str(" · ");
            }
            meta.push_str(&format!("compat: {}", rice.compat));
        }
        if !rice.created_with.is_empty() {
            if !meta.is_empty() {
                meta.push_str(" · ");
            }
            meta.push_str(&format!("made with {}", rice.created_with));
        }
        if !meta.is_empty() {
            left = left.child(div().text_size(px(12.)).text_color(rgba(DIM)).child(meta));
        }
        if !rice.blurb.is_empty() {
            left = left.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(rice.blurb.clone()),
            );
        }

        let armed = self.armed_delete.as_deref() == Some(rice.slug.as_str());
        let apply_slug = slug.clone();
        let fork_slug = slug.clone();
        let delete_slug = slug.clone();
        let export_slug = slug.clone();
        let buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                solid_button(("rice-apply", index as u64), "Apply").on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        this.apply_rice(cx, apply_slug.clone());
                    },
                )),
            )
            .child(
                ghost_button(("rice-fork", index as u64), "Fork copy").on_click(cx.listener(
                    move |this, _event, _window, cx| this.fork_rice(cx, fork_slug.clone()),
                )),
            )
            .child(
                ghost_button(("rice-export", index as u64), "Export").on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        this.export_rice(cx, export_slug.clone());
                    },
                )),
            )
            .child(
                ghost_button(
                    ("rice-delete", index as u64),
                    if armed { "Confirm delete" } else { "Delete" },
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.arm_or_delete(cx, delete_slug.clone());
                })),
            )
            .into_any();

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
            .border_color(rgba(LINE))
            .child(left)
            .child(buttons)
            .into_any()
    }

    fn rice_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        sections.push(section_header("RICES — WHOLE-DESKTOP LOOKS"));
        if let Some(err) = &self.rice_error {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(format!("Could not list rices: {err}"))
                    .into_any(),
            );
        }
        if self.rices.is_empty() && self.rice_error.is_none() {
            sections.push(
                div()
                    .text_color(rgba(FAINT))
                    .child("No rices yet. Capture the current desktop below.")
                    .into_any(),
            );
        }
        for index in 0..self.rices.len() {
            sections.push(self.rice_row(index, cx));
        }

        // Capture current + restore + import/export plumbing.
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(div().text_size(px(12.)).text_color(rgba(DIM)).child(self.preflight.clone()))
                .child(self.text_row(
                    cx,
                    "Capture current desktop",
                    "Saves the look now showing as a rice (redku-hub rice capture).",
                    &self.capture_name,
                    ("Capture", "rice-capture"),
                    ProfilePage::capture_rice,
                ))
                .child(row_shell(
                    "Replace on capture",
                    "Pass --force so an existing rice of this name is replaced.",
                    toggle_control(
                        "rice-capture-force".to_string(),
                        self.capture_force,
                        cx.listener(|this, _event, _window, cx| {
                            this.capture_force = !this.capture_force;
                            cx.notify();
                        }),
                    ),
                ))
                .child(row_shell(
                    "Restore",
                    "Baseline, or the setup the last apply replaced.",
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .child(
                            ghost_button("rice-restore-prev", "Restore previous").on_click(
                                cx.listener(|this, _event, _window, cx| this.restore_rice(cx, true)),
                            ),
                        )
                        .child(
                            ghost_button("rice-restore", "Restore baseline").on_click(
                                cx.listener(|this, _event, _window, cx| this.restore_rice(cx, false)),
                            ),
                        )
                        .into_any(),
                ))
                .child(row_shell(
                    "Export directory",
                    "Used by each rice's Export button (redku-hub rice export <slug> <dir>).",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(280.)).child(self.rice_export_dir.clone()))
                        .child(
                            ghost_button("rice-refresh", "Refresh list").on_click(cx.listener(
                                |this, _event, _window, cx| this.refresh_from_button(cx),
                            )),
                        )
                        .into_any(),
                ))
                .child(row_shell(
                    "Import rice folder",
                    "Installs an exported rice folder (redku-hub rice import <folder>).",
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(280.)).child(self.rice_import_dir.clone()))
                        .child(
                            ghost_button("rice-import", "Import").on_click(
                                cx.listener(|this, _event, _window, cx| this.import_rice(cx)),
                            ),
                        )
                        .into_any(),
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child("No rename verb exists: Fork makes “<slug>-copy”; capture --force replaces a name.")
                        .into_any(),
                )
                .into_any(),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(sections)
            .into_any()
    }

    fn refresh_from_button(&mut self, cx: &mut Context<Self>) {
        self.refresh_rices();
        cx.notify();
    }

    fn plate_section(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        sections.push(section_header("PROFILE PLATE — PROFILE.JSON"));

        let preset = get_string(&self.profile, "preset", "full");
        sections.push(row_shell(
            "Preset",
            "ProfileToolbar FULL/MINIMAL: writes the preset and block flags.",
            self.segmented(
                cx,
                "profile-preset",
                &[("full", "FULL"), ("minimal", "MINIMAL")],
                &preset,
                ProfilePage::apply_preset,
            ),
        ));

        for (block, label) in BLOCKS_FULL {
            let on = get_path(&self.profile, &format!("blocks.{block}"))
                .and_then(|value| value.as_bool())
                .unwrap_or(true);
            let toggle_block = block.to_string();
            sections.push(row_shell(
                label,
                &format!("Show the {label} block on the plate."),
                toggle_control(
                    format!("profile-block-{block}"),
                    on,
                    cx.listener(move |this, _event, _window, cx| {
                        this.toggle_block(cx, toggle_block.clone());
                    }),
                ),
            ));
        }

        for (vital, label) in VITALS {
            let on = self.vital_on(vital);
            let toggle_vital = vital.to_string();
            sections.push(row_shell(
                label,
                "Live telemetry callout pinned to the hero.",
                toggle_control(
                    format!("profile-vital-{vital}"),
                    on,
                    cx.listener(move |this, _event, _window, cx| {
                        this.toggle_vital(cx, toggle_vital.clone());
                    }),
                ),
            ));
        }

        let hero_side = get_string(&self.profile, "heroSide", "right");
        sections.push(row_shell(
            "Hero side",
            "The hero sits right by default (dossier left); this flips both.",
            self.segmented(
                cx,
                "profile-heroside",
                &[("right", "Right"), ("left", "Left")],
                &hero_side,
                ProfilePage::set_hero_side,
            ),
        ));

        sections.push(self.hero_editor(cx));

        sections.push(self.text_row(
            cx,
            "Display name",
            "text.name on the plate (default: your user name).",
            &self.name_field,
            ("Apply", "profile-name-apply"),
            ProfilePage::apply_name,
        ));
        sections.push(self.text_row(
            cx,
            "Tagline",
            "text.tagline under the name on the plate.",
            &self.tagline_field,
            ("Apply", "profile-tagline-apply"),
            ProfilePage::apply_tagline,
        ));
        if self.confirming_reset {
            sections.push(row_shell(
                "Reset to the stock plate?",
                "This clears your customization (profile.json becomes {}).",
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(
                        ghost_button("profile-reset-cancel", "Cancel").on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.confirming_reset = false;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        solid_button("profile-reset-confirm", "Reset").on_click(
                            cx.listener(|this, _event, _window, cx| this.reset_profile(cx)),
                        ),
                    )
                    .into_any(),
            ));
        } else {
            sections.push(row_shell(
                "Reset",
                "Clear every customization back to the stock plate.",
                ghost_button("profile-reset", "Reset")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.confirming_reset = true;
                        cx.notify();
                    }))
                    .into_any(),
            ));
        }

        sections.push(section_header("SHARE PROFILE (.RYOPROFILE)"));
        sections.push(row_shell(
            "Export profile",
            "Packs profile.json (+ custom hero) into redku-<user>.ryoprofile in the folder you pick.",
            ghost_button("profile-export-pick", "Choose folder\u{2026}").on_click(
                cx.listener(|_this, _event, _window, cx| {
                    crate::live::prompt_for_files(
                        cx,
                        gpui::PathPromptOptions {
                            files: false,
                            directories: true,
                            multiple: false,
                            prompt: Some("Export profile to a folder".into()),
                        },
                        |this, cx, paths| {
                            if let Some(dir) =
                                paths.and_then(|mut paths| paths.drain(..).next())
                            {
                                let dest = dir
                                    .join(format!("redku-{}.ryoprofile", current_user()));
                                this.export_profile_to(cx, &dest.to_string_lossy());
                            }
                        },
                    );
                }),
            )
            .into_any(),
        ));
        sections.push(row_shell(
            "Import profile",
            "Unpacks a .ryoprofile, replacing profile.json.",
            ghost_button("profile-import-pick", "Choose file\u{2026}")
                .on_click(cx.listener(|_this, _event, _window, cx| {
                    crate::live::prompt_for_files(
                        cx,
                        gpui::PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Open a Redku profile".into()),
                        },
                        |this, cx, paths| {
                            if let Some(path) = paths.and_then(|mut paths| paths.drain(..).next()) {
                                this.import_profile_from(cx, &path);
                            }
                        },
                    );
                }))
                .into_any(),
        ));

        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(sections)
            .into_any()
    }
}

impl Render for ProfilePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(PAGE_BG))
            .text_color(rgba(TEXT))
            .p_6()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child("Profile"),
                    )
                    .child(
                        div()
                            .text_color(rgba(DIM))
                            .child("Your dossier plate, and the whole-desktop looks (rices) you can save and share."),
                    ),
            )
            .child(notice_line(&self.notice.clone(), self.notice_error))
            .child(
                div()
                    .id("profile-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.rice_section(cx))
                    .child(self.plate_section(cx)),
            )
    }
}

#[cfg(test)]
mod hero_tests {
    use super::*;

    #[test]
    fn pictures_dir_mirrors_paths_qml() {
        assert_eq!(
            pictures_dir_from("/home/u/Imágenes/", "/home/u"),
            PathBuf::from("/home/u/Imágenes")
        );
        assert_eq!(
            pictures_dir_from("", "/home/u"),
            PathBuf::from("/home/u/Pictures")
        );
        assert_eq!(
            pictures_dir_from("/home/u", "/home/u"),
            PathBuf::from("/home/u/Pictures")
        );
        assert_eq!(GALLERY_ART.len(), 10);
        assert!(GALLERY_ART.contains(&"rashin-hero.png"));
    }
}
