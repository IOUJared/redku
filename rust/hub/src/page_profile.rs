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
//! Deviations (GPUI slice): no file pickers (export/import paths are text
//! fields; the export field is prefilled with the QML-built default
//! `$HOME/redku-<user>.ryoprofile`), no HeroEditor sliders/gallery tiles
//! (kind is segmented, source is a text field; focal/zoom/dither/invert
//! keys in profile.json ride through untouched), and none of the plate's
//! live visuals (marble hero, telemetry, PNG grab export).

use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, rgba, Context, Div, ElementId, Entity, FontWeight, Render, ScrollHandle,
    Stateful, Window,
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
    hero_source_field: Entity<TextField>,
    export_path_field: Entity<TextField>,
    import_path_field: Entity<TextField>,
    confirming_reset: bool,
}

impl ProfilePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let profile_path = profile_config_path();
        let profile = read_profile(&profile_path);
        let name_initial = get_string(&profile, "text.name", &current_user());
        let tagline_initial = get_string(&profile, "text.tagline", "");
        let hero_source_initial = get_string(&profile, "hero.source", "");
        let export_initial = format!("{}/redku-{}.ryoprofile", home_dir(), current_user());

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
            hero_source_field: make_field(
                cx,
                "hero image file name (gallery) or blank",
                &hero_source_initial,
            ),
            export_path_field: make_field(cx, "destination .ryoprofile path", &export_initial),
            import_path_field: make_field(cx, "path to a .ryoprofile file", ""),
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
        let hero_source = get_string(&self.profile, "hero.source", "");
        set_field_text(&self.name_field, cx, &name);
        set_field_text(&self.tagline_field, cx, &tagline);
        set_field_text(&self.hero_source_field, cx, &hero_source);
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

    fn set_hero_kind(&mut self, cx: &mut Context<Self>, kind: String) {
        self.put_profile(cx, json!({"hero": {"kind": kind}}));
    }

    fn apply_name(&mut self, cx: &mut Context<Self>) {
        let text = field_text(&self.name_field, cx);
        self.put_profile(cx, json!({"text": {"name": text.trim()}}));
    }

    fn apply_tagline(&mut self, cx: &mut Context<Self>) {
        let text = field_text(&self.tagline_field, cx);
        self.put_profile(cx, json!({"text": {"tagline": text.trim()}}));
    }

    fn apply_hero_source(&mut self, cx: &mut Context<Self>) {
        let text = field_text(&self.hero_source_field, cx);
        self.put_profile(cx, json!({"hero": {"source": text.trim()}}));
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

    fn export_profile(&mut self, cx: &mut Context<Self>) {
        let path = field_text(&self.export_path_field, cx);
        let path = path.trim().to_string();
        if path.is_empty() {
            self.set_notice("Enter a destination path for the .ryoprofile export.", true);
            cx.notify();
            return;
        }
        match backend::run(&["profile", "export", &path]) {
            Ok(_) => self.set_notice(&format!("Exported profile to {path}."), false),
            Err(err) => self.set_notice(&err, true),
        }
        cx.notify();
    }

    fn import_profile(&mut self, cx: &mut Context<Self>) {
        let path = field_text(&self.import_path_field, cx);
        let path = path.trim().to_string();
        if path.is_empty() {
            self.set_notice("Enter the path of a .ryoprofile file to import.", true);
            cx.notify();
            return;
        }
        match backend::run(&["profile", "import", &path]) {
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

        let hero_kind = get_string(&self.profile, "hero.kind", "default");
        sections.push(row_shell(
            "Hero kind",
            "Marble default, a gallery image by file name, or your own image in ~/.config/redku/profile/.",
            self.segmented(
                cx,
                "profile-herokind",
                &[("default", "Marble"), ("gallery", "Gallery"), ("custom", "Your image")],
                &hero_kind,
                ProfilePage::set_hero_kind,
            ),
        ));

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
        sections.push(self.text_row(
            cx,
            "Hero source",
            "hero.source file name (gallery art or your image in the profile folder).",
            &self.hero_source_field,
            ("Apply", "profile-hero-apply"),
            ProfilePage::apply_hero_source,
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
        sections.push(self.text_row(
            cx,
            "Export profile to",
            "redku-hub profile export <path> packs profile.json (+ custom hero).",
            &self.export_path_field,
            ("Export", "profile-export"),
            ProfilePage::export_profile,
        ));
        sections.push(self.text_row(
            cx,
            "Import profile from",
            "redku-hub profile import <path> unpacks a .ryoprofile, replacing profile.json.",
            &self.import_path_field,
            ("Import", "profile-import"),
            ProfilePage::import_profile,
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
