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
//! QML's PickFile dialogs. The plate renders as a structured poster
//! above the controls: same blocks and live data (redku-sysinfo,
//! redku-profile-stats, the LiveStats script), without QML's absolute
//! pin/leader geometry, kinetic epithet dissolve, scan sweep, rotated
//! marginalia spine, or EDIT-mode ghosting/eye-chips/inline text
//! (the controls below edit the same keys). A custom hero shows raw
//! (QML's live dither shader has no GPUI analogue; the dither/invert
//! keys still save), there is no drag-drop adopt (the YOUR IMAGE tile
//! opens the file prompt), and PNG grab export is unavailable (GPUI
//! has no window-grab API).

use std::path::PathBuf;

use gpui::{
    canvas, div, img, prelude::*, px, rgba, Bounds, Context, Div, ElementId, Entity, FontWeight,
    ObjectFit, PathBuilder, Pixels, Point, Render, ScrollHandle, Stateful, Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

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

fn run_capture(program: &str, args: &[&str]) -> (i32, String, String) {
    match std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(err) => (1, String::new(), err.to_string()),
    }
}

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
    // Shipped at /usr/share/redku/profile-hero.png (dev: XDG data dir);
    // the legacy quickshell hub config path covers pre-retirement installs.
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share")
        });
    let in_data = data_home.join("redku/profile-hero.png");
    if in_data.exists() {
        return in_data;
    }
    let shipped = PathBuf::from("/usr/share/redku/profile-hero.png");
    if shipped.exists() {
        return shipped;
    }
    config_home().join("quickshell/hub/art/profile-hero.png")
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

/// Atomic write via a temp sibling and rename, so a failed save never
/// tears profile.json: the old file stands until the new one is whole.
fn write_profile(path: &PathBuf, value: &Value) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = serde_json::to_string_pretty(value).map_err(|err| err.to_string())?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".profile-tmp-{}-{stamp}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|err| err.to_string())?;
        file.write_all(text.as_bytes())
            .map_err(|err| err.to_string())?;
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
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

// ── plate data: SysInfo / LiveStats mirrors (pure parsers) ─────────────────

#[allow(dead_code)] // full SysInfo.qml field mirror; the plate reads a subset
#[derive(Debug, Clone, Default)]
struct SysInfoData {
    user: String,
    host: String,
    distro: String,
    arch: String,
    kernel: String,
    shell: String,
    cpu: String,
    cpu_cores: String,
    gpu: String,
    gpu2: String,
    ram: String,
    ram_pct: i64,
    disk: String,
    disk_pct: i64,
    uptime: String,
    packages: String,
    resolution: String,
    refresh: String,
    codename: String,
    package_manager: String,
    load: String,
    temp: String,
    procs: String,
    swap: String,
    battery: String,
    wm_ver: String,
    monitors: String,
    pkg_explicit: String,
    pkg_aur: String,
    cursor: String,
    palette: String,
}

fn fv_sys(value: &str) -> String {
    if value.is_empty() || value == "-" {
        "unknown".to_string()
    } else {
        value.to_string()
    }
}

/// redku-sysinfo: one field per line (SysInfo.qml poller mapping).
fn parse_sysinfo(out: &str) -> SysInfoData {
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() < 17 {
        return SysInfoData::default();
    }
    let get = |index: usize, default: &str| {
        let value = lines.get(index).copied().unwrap_or("").trim();
        if value.is_empty() {
            default.to_string()
        } else {
            value.to_string()
        }
    };
    SysInfoData {
        user: get(0, "user"),
        host: get(1, "host"),
        distro: get(2, "Linux"),
        arch: get(3, "x86_64"),
        kernel: get(4, "-"),
        shell: get(5, "sh"),
        cpu: get(6, "-"),
        cpu_cores: get(7, "-"),
        gpu: get(8, "-"),
        gpu2: get(9, ""),
        ram: get(10, "- / -"),
        ram_pct: lines
            .get(11)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0),
        disk: get(12, "- / -"),
        disk_pct: lines
            .get(13)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0),
        uptime: get(14, "-"),
        packages: get(15, "-"),
        resolution: get(16, "-"),
        refresh: get(17, ""),
        codename: {
            let cn = get(18, "");
            if cn.is_empty() {
                "OPERATOR".to_string()
            } else {
                cn
            }
        },
        package_manager: get(19, ""),
        ..SysInfoData::default()
    }
}

/// redku-profile-stats: the extended dossier lines.
fn apply_profile_stats(sys: &mut SysInfoData, out: &str) {
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() < 11 {
        return;
    }
    let get = |index: usize, default: &str| {
        let value = lines.get(index).copied().unwrap_or("").trim();
        if value.is_empty() {
            default.to_string()
        } else {
            value.to_string()
        }
    };
    sys.load = get(0, "-");
    sys.temp = get(1, "-");
    sys.procs = get(2, "-");
    sys.swap = get(3, "-");
    sys.battery = get(4, "-");
    sys.wm_ver = get(5, "-");
    sys.monitors = get(6, "-");
    sys.pkg_explicit = get(7, "-");
    sys.pkg_aur = get(8, "-");
    sys.cursor = get(9, "-");
    sys.palette = get(10, "");
}

#[derive(Debug, Clone, Default)]
struct LiveStatsData {
    cpu: i64,
    ram: i64,
    cpu_temp: i64,
    load: f64,
    net_down: i64,
    net_up: i64,
    gpu_util: i64,
    gpu_temp: i64,
    vram_used: i64,
    vram_total: i64,
    gpu_ok: bool,
    clock_hm: String,
    clock_h12: String,
    clock_ampm: String,
}

/// In-process replacement for the old bash LIVESTATS_SCRIPT
/// (~20 external commands per sample: awk/sensors/nvidia-smi/
/// sleep/date). Samples /proc/stat and /proc/net/dev either side
/// of a 300 ms sleep, reads meminfo/loadavg directly, resolves
/// CPU temperature from hwmon (Tctl) or thermal_zone0, and GPU
/// stats from amdgpu sysfs — with nvidia-smi kept only as a
/// fallback for NVIDIA cards (this only runs while the Hub page
/// is visible, via the gated tick). Output text shape is identical
/// to the script's, so parse_live stays the single mapping.
fn collect_live_stats_text() -> String {
    fn cpu_totals() -> (u64, u64) {
        let Ok(text) = std::fs::read_to_string("/proc/stat") else {
            return (0, 0);
        };
        let Some(line) = text.lines().find(|l| l.starts_with("cpu ")) else {
            return (0, 0);
        };
        let fields: Vec<u64> = line
            .split_whitespace()
            .skip(1)
            .filter_map(|f| f.parse().ok())
            .collect();
        let total: u64 = fields.iter().sum();
        let idle = fields.get(3).copied().unwrap_or(0) + fields.get(4).copied().unwrap_or(0);
        (total, idle)
    }

    fn net_totals() -> (u64, u64) {
        let Ok(text) = std::fs::read_to_string("/proc/net/dev") else {
            return (0, 0);
        };
        let (mut rx, mut tx) = (0u64, 0u64);
        for line in text.lines().skip(2) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 {
                continue;
            }
            if fields[0].trim_end_matches(':') == "lo" {
                continue;
            }
            rx += fields[1].parse::<u64>().unwrap_or(0);
            tx += fields[9].parse::<u64>().unwrap_or(0);
        }
        (rx, tx)
    }

    fn cpu_percent(before: (u64, u64), after: (u64, u64)) -> i64 {
        let dt = after.0 as i64 - before.0 as i64;
        let di = after.1 as i64 - before.1 as i64;
        if dt > 0 {
            (100.0 * (dt - di) as f64 / dt as f64 + 0.5) as i64
        } else {
            0
        }
    }

    fn rate_per_sec(before: u64, after: u64, secs: f64) -> i64 {
        let d = (after as i128 - before as i128) as f64 / secs;
        if d > 0.0 {
            d as i64
        } else {
            0
        }
    }

    let s1 = cpu_totals();
    let n1 = net_totals();
    let started = std::time::Instant::now();
    std::thread::sleep(std::time::Duration::from_millis(300));
    let s2 = cpu_totals();
    let n2 = net_totals();
    let elapsed = started.elapsed().as_secs_f64();
    let cpu = cpu_percent(s1, s2);
    let down = rate_per_sec(n1.0, n2.0, elapsed);
    let up = rate_per_sec(n1.1, n2.1, elapsed);

    let mut mem_total = 0u64;
    let mut mem_avail = 0u64;
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("MemTotal:") => {
                    mem_total = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0)
                }
                Some("MemAvailable:") => {
                    mem_avail = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0)
                }
                _ => {}
            }
        }
    }
    let ram = if mem_total > 0 {
        (100.0 * (mem_total - mem_avail) as f64 / mem_total as f64 + 0.5) as i64
    } else {
        0
    };
    let load = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|t| t.split_whitespace().next().map(str::to_string))
        .unwrap_or_else(|| "0.00".to_string());

    // CPU temperature: hwmon Tctl first (what `sensors` showed),
    // then thermal_zone0. "0" when unknown (the script emitted an
    // empty field here, which shifted every following column).
    let mut cpu_temp: Option<i64> = None;
    if let Ok(entries) = std::fs::read_dir("/sys/class/hwmon") {
        'hwmon: for entry in entries.flatten() {
            let hwmon = entry.path();
            if let Ok(labels) = std::fs::read_dir(&hwmon) {
                for label in labels.flatten() {
                    let name = label.file_name().to_string_lossy().into_owned();
                    if !name.starts_with("temp") || !name.ends_with("_label") {
                        continue;
                    }
                    if std::fs::read_to_string(label.path())
                        .map(|v| v.trim() == "Tctl")
                        .unwrap_or(false)
                    {
                        let input_path = hwmon.join(name.replace("_label", "_input"));
                        if let Ok(raw) = std::fs::read_to_string(&input_path) {
                            if let Ok(milli) = raw.trim().parse::<i64>() {
                                cpu_temp = Some(milli / 1000);
                                break 'hwmon;
                            }
                        }
                    }
                }
            }
        }
    }
    if cpu_temp.is_none() {
        if let Ok(raw) = std::fs::read_to_string("/sys/class/thermal/thermal_zone0/temp") {
            cpu_temp = raw.trim().parse::<i64>().ok().map(|milli| milli / 1000);
        }
    }
    let cpu_temp = cpu_temp.unwrap_or(0);

    // GPU: asleep NVIDIA cards report nothing; amdgpu sysfs first,
    // nvidia-smi only as the NVIDIA fallback (visible-only path).
    let mut gpu_fields: Option<String> = None;
    let mut asleep = false;
    if let Ok(entries) = std::fs::read_dir("/sys/bus/pci/drivers/nvidia") {
        for entry in entries.flatten() {
            let status_path = entry.path().join("power/runtime_status");
            if let Ok(status) = std::fs::read_to_string(&status_path) {
                if status.trim() == "suspended" {
                    asleep = true;
                }
                break;
            }
        }
    }
    if !asleep {
        if let Ok(cards) = std::fs::read_dir("/sys/class/drm") {
            'cards: for entry in cards.flatten() {
                let device = entry.path().join("device");
                let is_amdgpu = std::fs::read_link(device.join("driver"))
                    .ok()
                    .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .is_some_and(|name| name == "amdgpu");
                if !is_amdgpu {
                    continue;
                }
                let read_int = |name: &str| -> Option<i64> {
                    std::fs::read_to_string(device.join(name))
                        .ok()
                        .and_then(|v| v.trim().parse::<i64>().ok())
                };
                let (Some(gu), Some(gt_raw)) = (
                    read_int("gpu_busy_percent"),
                    std::fs::read_dir(device.join("hwmon")).ok().and_then(|rd| {
                        rd.flatten().find_map(|e| {
                            std::fs::read_to_string(e.path().join("temp1_input"))
                                .ok()
                                .and_then(|v| v.trim().parse::<i64>().ok())
                        })
                    }),
                ) else {
                    continue 'cards;
                };
                let vu = read_int("mem_info_vram_used")
                    .map(|b| b / 1_048_576)
                    .unwrap_or(0);
                let vt = read_int("mem_info_vram_total")
                    .map(|b| b / 1_048_576)
                    .unwrap_or(1);
                gpu_fields = Some(format!("{gu} {} {vu} {vt}", gt_raw / 1000));
                break;
            }
        }
        if gpu_fields.is_none() {
            let (_code, out, _err) = run_capture(
                "nvidia-smi",
                &[
                    "--query-gpu=utilization.gpu,temperature.gpu,memory.used,memory.total",
                    "--format=csv,noheader,nounits",
                ],
            );
            let first = out.lines().next().unwrap_or("").trim().replace(',', " ");
            let fields: Vec<&str> = first.split_whitespace().collect();
            if fields.len() >= 4 {
                gpu_fields = Some(fields.join(" "));
            }
        }
    }

    let mut stats = format!("{cpu} {ram} {cpu_temp} {load} {down} {up}");
    if let Some(gpu) = gpu_fields {
        stats.push(' ');
        stats.push_str(&gpu);
    }
    format!("{stats}\n{}", clock_plate_line())
}

/// Local clock lines for the plate: "HH:MM|hh:MM|AM" via libc
/// localtime/strftime (no chrono dependency in this crate).
fn clock_plate_line() -> String {
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: i64,
        tm_zone: *const u8,
    }
    extern "C" {
        fn time(timer: *mut i64) -> i64;
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        fn strftime(s: *mut u8, max: usize, format: *const u8, tm: *const Tm) -> usize;
    }
    let mut buf = vec![0u8; 64];
    let fmt = b"%H:%M|%I:%M|%p\0";
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    let now = unsafe { time(std::ptr::null_mut()) };
    let got = unsafe { localtime_r(&now, &mut tm) };
    if got.is_null() {
        return String::new();
    }
    let written = unsafe { strftime(buf.as_mut_ptr(), buf.len(), fmt.as_ptr(), &tm) };
    if written == 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..written]).into_owned()
}

/// Parses one LiveStats output (stats line + date line).
fn parse_live(out: &str) -> LiveStatsData {
    let mut live = LiveStatsData::default();
    for line in out.lines() {
        if line.contains('|') {
            let parts: Vec<&str> = line.trim().split('|').collect();
            if parts.len() >= 3 {
                live.clock_hm = parts[0].trim().to_string();
                live.clock_h12 = parts[1].trim().to_string();
                live.clock_ampm = parts[2].trim().to_string();
            }
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 6 {
            continue;
        }
        let parse_i = |index: usize| parts.get(index).and_then(|v| v.parse().ok()).unwrap_or(0);
        live.cpu = parse_i(0);
        live.ram = parse_i(1);
        live.cpu_temp = parse_i(2);
        live.load = parts.get(3).and_then(|v| v.parse().ok()).unwrap_or(0.0);
        live.net_down = parse_i(4);
        live.net_up = parse_i(5);
        if parts.len() >= 10 {
            live.gpu_util = parse_i(6);
            live.gpu_temp = parse_i(7);
            live.vram_used = parse_i(8);
            live.vram_total = parse_i(9);
            live.gpu_ok = true;
        }
    }
    live
}

fn fmt_rate(bytes: f64) -> String {
    if bytes < 1024.0 {
        format!("{} B/s", bytes as i64)
    } else if bytes < 1048576.0 {
        let kb = bytes / 1024.0;
        if bytes < 10240.0 {
            format!("{kb:.1} KB/s")
        } else {
            format!("{kb:.0} KB/s")
        }
    } else {
        format!("{:.1} MB/s", bytes / 1048576.0)
    }
}

/// Version.parseVersion: ("STABLE", "") or the prerelease head/tail.
fn parse_version(text: &str) -> (String, String) {
    let clean = text.trim();
    let Some(dash) = clean.find('-') else {
        return ("STABLE".to_string(), String::new());
    };
    let prerelease = clean[dash + 1..].trim();
    let parts: Vec<&str> = prerelease.split('.').collect();
    let tail = parts.last().copied().unwrap_or("");
    let head = parts[..parts.len().saturating_sub(1)]
        .join(" ")
        .trim()
        .to_string();
    if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_digit()) || head.is_empty() {
        return ("STABLE".to_string(), String::new());
    }
    (head.to_uppercase(), tail.to_string())
}

fn edition_summary(raw_version: &str) -> String {
    let (index, number) = parse_version(raw_version);
    if number.is_empty() {
        index
    } else {
        format!("{index} \u{00b7} {number}")
    }
}

/// FNV-1a edition number over machine-id + install date (QML editionNo).
fn edition_no(machine_id: &str, install_date: &str) -> String {
    let basis = format!("{machine_id}{install_date}");
    let mut hash: u32 = 2166136261;
    for byte in basis.encode_utf16() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(16777619);
    }
    format!("{:04}", hash % 10000)
}

/// Code 39 bars for the barcode block: (is_bar, width_in_units).
fn barcode_bars(text: &str) -> Vec<(bool, u32)> {
    fn glyph(ch: char) -> Option<&'static str> {
        Some(match ch {
            '0' => "bwbWBwBwb",
            '1' => "BwbWbwbwB",
            '2' => "bwBWbwbwB",
            '3' => "BwBWbwbwb",
            '4' => "bwbWBwbwB",
            '5' => "BwbWBwbwb",
            '6' => "bwBWBwbwb",
            '7' => "bwbWbwBwB",
            '8' => "BwbWbwBwb",
            '9' => "bwBWbwBwb",
            'A' => "BwbwbWbwB",
            'B' => "bwBwbWbwB",
            'C' => "BwBwbWbwb",
            'D' => "bwbwBWbwB",
            'E' => "BwbwBWbwb",
            'F' => "bwBwBWbwb",
            'G' => "bwbwbWBwB",
            'H' => "BwbwbWBwb",
            'I' => "bwBwbWBwb",
            'J' => "bwbwBWBwb",
            'K' => "BwbwbwbWB",
            'L' => "bwBwbwbWB",
            'M' => "BwBwbwBWB",
            'N' => "bwbwBwbWB",
            'O' => "BwbwBwbWb",
            'P' => "bwBwBwbWb",
            'Q' => "bwbwbwBWB",
            'R' => "BwbwbwBWb",
            'S' => "bwBwbwBWb",
            'T' => "bwbwBwBWb",
            'U' => "BWbwbwbwB",
            'V' => "bWBwbwbwB",
            'W' => "BWBwbwbwb",
            'X' => "bWbwBwbwB",
            'Y' => "BWbwBwbwb",
            'Z' => "bWBwBwbwb",
            '-' => "bWbwbwBwB",
            '.' => "BWbwbwBwb",
            ' ' => "bWbwBwBwb",
            '*' => "bWbwBwBwb",
            _ => return None,
        })
    }
    let mut out = Vec::new();
    let full = format!("*{text}*");
    for ch in full.chars() {
        let Some(pattern) = glyph(ch.to_ascii_uppercase()) else {
            continue;
        };
        for element in pattern.chars() {
            let wide = element == 'B' || element == 'W';
            let bar = element == 'b' || element == 'B';
            out.push((bar, if wide { 3 } else { 1 }));
        }
        out.push((false, 1));
    }
    out
}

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
    // plate live data
    sys: SysInfoData,
    live: LiveStatsData,
    machine_id: String,
    install_date: String,
    raw_version: String,
    aur_supported: bool,
    clock_24h: bool,
    epithet_idx: usize,
    next_live_at: Option<std::time::Instant>,
    next_sys_at: Option<std::time::Instant>,
    next_epithet_at: Option<std::time::Instant>,
    zoom_cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    dither_cell: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    hero_drag_start: Option<Point<Pixels>>,
    hero_base_focal: (f64, f64),
    confirming_reset: bool,
}

/// The session compositor's own word (SysInfo.sysWM).
fn wm_name() -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop.is_empty() {
        "-".to_string()
    } else {
        let mut chars = desktop.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => "-".to_string(),
        }
    }
}

fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(|v| v << 8 | 0xff)
}

/// The packages sine wave (ProfilePage Wave): base line plus the
/// explicit-share portion stroked in ink.
fn wave_canvas(frac: f32) -> gpui::AnyElement {
    canvas(
        move |_bounds, _window, _cx| frac,
        move |bounds: Bounds<Pixels>, frac: f32, window: &mut Window, _cx| {
            let width = f32::from(bounds.size.width);
            let origin_x = f32::from(bounds.origin.x);
            let mid = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
            let stroke = |window: &mut Window, upto: f32, color: u32| {
                let mut builder = PathBuilder::stroke(px(2.));
                let mut t = 0.0f32;
                let mut first = true;
                while t <= upto {
                    let point = Point {
                        x: px(origin_x + t),
                        y: px(mid + 3.0 * (t * 0.45).sin()),
                    };
                    if first {
                        builder.move_to(point);
                        first = false;
                    } else {
                        builder.line_to(point);
                    }
                    t += 1.5;
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, rgba(color));
                }
            };
            stroke(window, width, LINE);
            let fill = frac.clamp(0.0, 1.0) * width;
            if fill > 1.0 {
                stroke(window, fill, TEXT);
            }
        },
    )
    .w_full()
    .h(px(24.))
    .into_any()
}

const FALLBACK_RAMP: &[u32] = &[
    0x1a1d24ff, 0x2a2e3aff, 0x3b4252ff, 0x565f89ff, 0x7aa2f7ff, 0x9aa5ceff, 0xc0caf5ff, 0xe6e9f0ff,
];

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

        let mut page = ProfilePage {
            scroll: ScrollHandle::new(),
            notice: String::new(),
            notice_error: false,
            rices,
            rice_error,
            preflight: preflight_summary(),
            capture_name: make_field(cx, t("Name for the captured rice (e.g. My Setup)"), ""),
            capture_force: false,
            rice_export_dir: make_field(
                cx,
                t("Export directory for rice export (e.g. ~/rices)"),
                "",
            ),
            rice_import_dir: make_field(cx, t("Folder holding a rice.json to import"), ""),
            armed_delete: None,
            profile,
            profile_path,
            name_field: make_field(cx, t("display name on the plate"), &name_initial),
            tagline_field: make_field(
                cx,
                "A live specimen - cracked, shot on black.",
                &tagline_initial,
            ),
            sys: SysInfoData::default(),
            live: LiveStatsData::default(),
            machine_id: String::new(),
            install_date: String::new(),
            raw_version: String::new(),
            aur_supported: false,
            clock_24h: false,
            epithet_idx: 0,
            next_live_at: None,
            next_sys_at: None,
            next_epithet_at: None,
            zoom_cell: std::rc::Rc::new(std::cell::RefCell::new(None)),
            dither_cell: std::rc::Rc::new(std::cell::RefCell::new(None)),
            hero_drag_start: None,
            hero_base_focal: (0.5, 0.4),
            confirming_reset: false,
        };
        page.load_plate_async(cx);
        crate::live::poll_ticks_gated(
            cx,
            std::time::Duration::from_millis(500),
            "profile",
            |this, cx| {
                this.plate_tick(cx);
            },
        );
        page
    }

    fn load_plate_async(&mut self, cx: &mut Context<Self>) {
        self.next_live_at = None;
        self.next_sys_at = None;
        self.next_epithet_at = None;
        // In preload the window starts hidden: don't fire even the
        // initial telemetry round — the gated tick refreshes on show.
        if crate::live::window_visible() {
            self.refresh_sysinfo_async(cx);
            self.refresh_live_async(cx);
        }
        // clock preference from the daemon settings snapshot
        if let Ok(frame) = backend::daemon_subscribe_snapshot("settings") {
            self.clock_24h = frame
                .get("general")
                .and_then(|v| v.get("clock_format_24_h"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        }
    }

    fn refresh_sysinfo_async(&mut self, cx: &mut Context<Self>) {
        backend::spawn_work(
            cx,
            || {
                let (_c1, out1, _e1) = run_capture("redku-sysinfo", &[]);
                let (_c2, out2, _e2) = run_capture("redku-profile-stats", &[]);
                let (_c3, version, _e3) = run_capture("sh", &["-c", "redku version 2>/dev/null"]);
                let (_c4, ids, _e4) = run_capture(
                    "sh",
                    &[
                        "-c",
                        "id=$(cat /etc/machine-id 2>/dev/null); echo $id; b=$(stat -c %W / 2>/dev/null); if [ ${b:-0} -gt 0 ]; then date -d @$b +%Y%m%d; else redku-host pkg installed-at redku-desktop 2>/dev/null; fi",
                    ],
                );
                let (_c5, caps, _e5) = run_capture("redku-host", &["capabilities"]);
                (out1, out2, version, ids, caps)
            },
            |this, cx, (out1, out2, version, ids, caps)| {
                this.sys = parse_sysinfo(&out1);
                apply_profile_stats(&mut this.sys, &out2);
                this.raw_version = version.trim().to_string();
                let mut lines = ids.lines();
                this.machine_id = lines.next().unwrap_or("").trim().to_string();
                this.install_date = lines.next().unwrap_or("").trim().to_string();
                if let Ok(value) = serde_json::from_str::<Value>(&caps) {
                    this.aur_supported = value
                        .get("aur")
                        .and_then(|aur| aur.get("supported"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                }
                cx.notify();
            },
        );
    }

    fn refresh_live_async(&mut self, cx: &mut Context<Self>) {
        backend::spawn_work(cx, collect_live_stats_text, |this, cx, out| {
            this.live = parse_live(&out);
            cx.notify();
        });
    }

    fn plate_tick(&mut self, cx: &mut Context<Self>) {
        let now = std::time::Instant::now();
        if self.next_live_at.is_none_or(|at| now >= at) {
            self.next_live_at = Some(now + std::time::Duration::from_millis(1500));
            self.refresh_live_async(cx);
        }
        if self.next_sys_at.is_none_or(|at| now >= at) {
            self.next_sys_at = Some(now + std::time::Duration::from_secs(30));
            self.refresh_sysinfo_async(cx);
        }
        if self.next_epithet_at.is_none_or(|at| now >= at) {
            self.next_epithet_at = Some(now + std::time::Duration::from_millis(1780));
            let words = self.epithet_words();
            if !words.is_empty() {
                self.epithet_idx = (self.epithet_idx + 1) % words.len();
            }
            cx.notify();
        }
    }

    fn epithet_words(&self) -> Vec<String> {
        match get_path(&self.profile, "text.epithets") {
            Some(Value::Array(items)) if !items.is_empty() => items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => ["POWER", "BEAUTY", "GRACE", "RUIN", "DEMISE", "VOID"]
                .iter()
                .map(|w| w.to_string())
                .collect(),
        }
    }

    fn block_on(&self, id: &str) -> bool {
        get_path(&self.profile, &format!("blocks.{id}"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    fn clock_text(&self) -> String {
        if self.clock_24h {
            if self.live.clock_hm.is_empty() {
                "--:--".to_string()
            } else {
                self.live.clock_hm.clone()
            }
        } else if self.live.clock_h12.is_empty() {
            "--:--".to_string()
        } else {
            format!("{} {}", self.live.clock_h12, self.live.clock_ampm)
        }
    }

    fn stat_big(&self, key: &str) -> String {
        match key {
            "core" => {
                if self.live.cpu_temp > 0 {
                    format!("{}\u{00b0}C", self.live.cpu_temp)
                } else {
                    format!("{}%", self.live.cpu)
                }
            }
            "gpu" => {
                if self.live.gpu_ok {
                    format!("{}\u{00b0}C", self.live.gpu_temp)
                } else {
                    format!("{}%", self.live.gpu_util)
                }
            }
            "mem" => format!("{}%", self.live.ram),
            "net" => format!("\u{2193} {}", fmt_rate(self.live.net_down as f64)),
            "frac" => edition_summary(&self.raw_version),
            _ => String::new(),
        }
    }

    fn stat_sub(&self, key: &str) -> String {
        match key {
            "core" => format!("CPU \u{00b7} {}%", self.live.cpu),
            "gpu" => {
                if self.live.gpu_ok {
                    format!("GPU \u{00b7} {}%", self.live.gpu_util)
                } else {
                    "GPU \u{00b7} n/a".to_string()
                }
            }
            "mem" => fv_sys(&self.sys.ram),
            "net" => format!("\u{2191} {}", fmt_rate(self.live.net_up as f64)),
            "frac" => parse_version(&self.raw_version).0,
            _ => String::new(),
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
                // The disk still holds the last good profile (the write
                // is atomic); reload it rather than keep a draft that
                // never landed.
                self.reload_profile_fields(cx);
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
        match write_profile(&self.profile_path, &json!({})) {
            Ok(()) => {
                self.profile = json!({});
                self.set_notice("Reset to the stock plate.", false);
                // Fields fall back to the QML defaults (current user, empty tagline).
                self.reload_profile_fields(cx);
            }
            Err(err) => {
                self.reload_profile_fields(cx);
                self.set_notice(&format!("Could not write profile.json: {err}"), true);
            }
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
                        .child(t("+")),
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
                        .child(t("no hero image")),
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
                    .child(t("drag to frame")),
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
            .child(section_header(t("HERO")))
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

    fn spec_row(&self, label: &str, value: &str) -> gpui::AnyElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(18.))
            .child(
                div()
                    .w(px(92.))
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(rgba(FAINT))
                    .child(label.to_uppercase()),
            )
            .child(div().flex_1().h(px(1.)).bg(rgba(LINE)))
            .child(
                div()
                    .font_family("monospace")
                    .text_size(px(11.))
                    .text_color(rgba(TEXT))
                    .truncate()
                    .child(value.to_string()),
            )
            .into_any()
    }

    /// The dossier plate (ProfilePage.qml): a structured poster with
    /// the same blocks and live data, in flex layout rather than
    /// QML's absolute pin geometry.
    fn plate_preview(&self, _cx: &mut Context<Self>) -> gpui::AnyElement {
        let hero_left = get_string(&self.profile, "heroSide", "right") == "left";
        let user_fallback = fv_sys(&self.sys.user);
        let name = get_string(&self.profile, "text.name", &user_fallback);
        let tagline = get_string(
            &self.profile,
            "text.tagline",
            "A live specimen - cracked, shot on black.",
        );
        let watermark = get_path(&self.profile, "text.watermarkGlyph")
            .and_then(Value::as_str)
            .unwrap_or("\u{8996}")
            .to_string();
        let marginalia = get_path(&self.profile, "text.marginalia")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "REDKU \u{00b7} {} \u{00b7} KERNEL {} \u{00b7} SHOT ON BLACK",
                    fv_sys(&self.sys.codename),
                    fv_sys(&self.sys.kernel)
                )
            });

        // Hero (right by default; heroSide flips).
        let zoom = self.hero_num("zoom", 1.0) as f32;
        let focal_x = self.hero_num("focalX", 0.5) as f32;
        let focal_y = self.hero_num("focalY", 0.4) as f32;
        let mut hero_inner = div().absolute().inset_0().overflow_hidden();
        match self.hero_kind().as_str() {
            "custom" => {
                let inner_w = 342.0 * zoom;
                let inner_h = 600.0 * zoom;
                let mut framed = div()
                    .absolute()
                    .left(px((342.0 - inner_w) * focal_x))
                    .top(px((600.0 - inner_h) * focal_y))
                    .w(px(inner_w))
                    .h(px(inner_h));
                if let Some(path) = self.hero_art_path() {
                    framed = framed.child(
                        img(path)
                            .id("plate-hero-custom")
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Cover),
                    );
                }
                hero_inner = hero_inner.child(framed);
            }
            _ => {
                if let Some(path) = self.hero_art_path() {
                    hero_inner = hero_inner.child(
                        img(path)
                            .id("plate-hero")
                            .w_full()
                            .h_full()
                            .object_fit(ObjectFit::Contain),
                    );
                }
            }
        }
        // static scan bar over the bust
        hero_inner = hero_inner.child(
            div()
                .absolute()
                .left(px(190.))
                .top(px(270.))
                .w(px(110.))
                .h(px(62.))
                .bg(rgba(0xe6e9f01f))
                .child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .right(px(0.))
                        .top(px(31.))
                        .h(px(1.))
                        .bg(rgba(0xe6e9f073)),
                ),
        );
        let mut hero_box = div()
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .w(px(342.))
            .overflow_hidden();
        hero_box = if hero_left {
            hero_box.left(px(0.))
        } else {
            hero_box.right(px(0.))
        };
        let hero_box = hero_box.child(hero_inner);

        // Telemetry callouts.
        let pins: [(&str, &str, bool); 5] = [
            ("core", "CORE", true),
            ("gpu", "GPU", true),
            ("mem", "MEMORY", true),
            ("net", "NETWORK", true),
            ("frac", "FRACTURE", false),
        ];
        let mut callouts = div().flex().flex_col().gap_2();
        for (key, label, big) in pins {
            if !self.vital_on(key) {
                continue;
            }
            callouts = callouts.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(6.)).rounded_full().flex_none().bg(rgba(TEXT)))
                    .child(div().w(px(24.)).h(px(1.)).flex_none().bg(rgba(LINE)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(px(10.))
                                    .text_color(rgba(FAINT))
                                    .child(label.to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(if big { 26. } else { 18. }))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(TEXT))
                                    .child(self.stat_big(key)),
                            )
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(px(10.))
                                    .text_color(rgba(DIM))
                                    .child(self.stat_sub(key)),
                            ),
                    ),
            );
        }

        // Foot blocks.
        let mut foot = div().flex().flex_col().gap_3();
        if self.block_on("specs") {
            let resolution = {
                let base = fv_sys(&self.sys.resolution);
                if self.sys.refresh.is_empty() {
                    base
                } else {
                    format!("{base} @ {}", self.sys.refresh)
                }
            };
            let wm_ver = self.sys.wm_ver.trim();
            let compositor = if wm_ver.is_empty() || wm_ver == "-" {
                wm_name()
            } else {
                format!("{} v{}", wm_name(), wm_ver.trim_start_matches('v'))
            };
            foot = foot
                .child(self.spec_row("Resolution", &resolution))
                .child(self.spec_row("Compositor", &compositor))
                .child(self.spec_row("Uptime", &fv_sys(&self.sys.uptime)));
        }
        if self.block_on("packages") {
            let total: i64 = self.sys.packages.parse().unwrap_or(1).max(1);
            let foreign: i64 = if self.aur_supported {
                self.sys.pkg_aur.parse().unwrap_or(0)
            } else {
                0
            };
            let mine: i64 = self.sys.pkg_explicit.parse().unwrap_or(0) + foreign;
            let frac = (mine as f32 / total as f32).clamp(0.0, 1.0);
            let counts = if self.aur_supported {
                format!(
                    "{} EXPLICIT \u{00b7} {} AUR \u{00b7} {} TOTAL",
                    self.sys.pkg_explicit, self.sys.pkg_aur, self.sys.packages
                )
            } else {
                format!(
                    "{} EXPLICIT \u{00b7} {} TOTAL",
                    self.sys.pkg_explicit, self.sys.packages
                )
            };
            foot = foot.child(wave_canvas(frac)).child(
                div()
                    .font_family("monospace")
                    .text_size(px(10.))
                    .text_color(rgba(DIM))
                    .child(counts),
            );
        }
        if self.block_on("palette") {
            let colors: Vec<u32> = if self.sys.palette.is_empty() {
                FALLBACK_RAMP.to_vec()
            } else {
                self.sys
                    .palette
                    .split(',')
                    .filter_map(parse_hex_color)
                    .collect()
            };
            let mut strip = div()
                .id("plate-palette")
                .flex()
                .flex_row()
                .h(px(18.))
                .rounded_md()
                .overflow_hidden()
                .border_1()
                .border_color(rgba(LINE));
            for color in colors {
                strip = strip.child(div().flex_1().h_full().bg(rgba(color)));
            }
            foot = foot.child(strip);
        }
        if self.block_on("barcode") {
            let barcode_text = format!(
                "REDKU-{}-{}",
                self.sys.codename.to_uppercase(),
                if self.install_date.is_empty() {
                    "UNKNOWN".to_string()
                } else {
                    self.install_date.clone()
                }
            );
            let mut bars = div().flex().flex_row().h(px(28.)).items_stretch();
            for (is_bar, units) in barcode_bars(&barcode_text) {
                bars = bars.child(div().w(px(units as f32)).h_full().bg(rgba(if is_bar {
                    0xcdc4baff
                } else {
                    0x00000000
                })));
            }
            foot = foot.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_end()
                            .justify_between()
                            .child(bars)
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(px(10.))
                                    .text_color(rgba(DIM))
                                    .child(format!(
                                        "No. {}",
                                        edition_no(&self.machine_id, &self.install_date)
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .font_family("monospace")
                            .text_size(px(9.))
                            .text_color(rgba(FAINT))
                            .child(barcode_text),
                    ),
            );
        }

        let mut dossier = div()
            .w(px(330.))
            .flex_none()
            .h_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(DIM))
                            .child(t("\u{529b}")),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgba(DIM))
                            .child(t("\u{00b7}  SYSTEM DOSSIER")),
                    ),
            )
            .child(
                div()
                    .text_size(px(44.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(TEXT))
                    .whitespace_normal()
                    .child(name),
            )
            .child(
                div()
                    .font_family("monospace")
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(format!(
                        "@{}   \u{00b7}   {}",
                        fv_sys(&self.sys.host),
                        self.clock_text()
                    )),
            )
            .child(
                div()
                    .text_size(px(14.))
                    .text_color(rgba(DIM))
                    .whitespace_normal()
                    .child(tagline),
            );
        if self.block_on("telemetry") {
            dossier = dossier
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .pt_2()
                        .child(div().size(px(6.)).rounded_full().bg(rgba(ACCENT)))
                        .child(
                            div()
                                .text_size(px(10.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgba(FAINT))
                                .child(t("LIVE TELEMETRY")),
                        ),
                )
                .child(callouts);
        }
        dossier = dossier.child(div().flex_1()).child(foot);

        let mut content_row = div().relative().flex().flex_row().h_full();
        if hero_left {
            content_row = content_row.child(div().flex_1()).child(dossier);
        } else {
            content_row = content_row.child(dossier).child(div().flex_1());
        }

        let words = self.epithet_words();
        let word = words
            .get(self.epithet_idx % words.len().max(1))
            .cloned()
            .unwrap_or_default();
        let signal_path = pictures_dir().join("ryodecors").join("wave.gif");

        let mut poster = div()
            .id("plate-poster")
            .relative()
            .w_full()
            .h(px(600.))
            .rounded_md()
            .border_1()
            .border_color(rgba(LINE))
            .bg(rgba(0x14161cff))
            .overflow_hidden()
            .child(hero_box);
        if self.block_on("watermark") {
            poster = poster.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(220.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(0xe6e9f014))
                            .child(watermark.clone()),
                    ),
            );
        }
        if self.block_on("epithets") {
            let mut epithet_box = div()
                .absolute()
                .top(px(12.))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(px(54.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(0xe6e9f033))
                        .child(word),
                );
            epithet_box = if hero_left {
                epithet_box.right(px(24.))
            } else {
                epithet_box.left(px(24.))
            };
            poster = poster.child(epithet_box);
            let verse_words: Vec<String> = match get_path(&self.profile, "text.verse") {
                Some(Value::Array(items)) if !items.is_empty() => items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                _ => ["\u{529b}", "\u{7f8e}", "\u{6ec5}", "\u{865a}"]
                    .iter()
                    .map(|w| w.to_string())
                    .collect(),
            };
            let mut verse = div().absolute().top(px(180.)).flex().flex_col().gap_2();
            verse = if hero_left {
                verse.left(px(370.))
            } else {
                verse.right(px(370.))
            };
            for glyph in verse_words {
                verse = verse.child(
                    div()
                        .text_size(px(26.))
                        .text_color(rgba(0xe6e9f033))
                        .child(glyph),
                );
            }
            poster = poster.child(verse);
        }
        if self.block_on("marginalia") {
            let mut marg = div()
                .absolute()
                .bottom(px(10.))
                .font_family("monospace")
                .text_size(px(10.))
                .text_color(rgba(FAINT))
                .truncate()
                .child(marginalia);
            marg = if hero_left {
                marg.right(px(16.))
            } else {
                marg.left(px(16.))
            };
            poster = poster.child(marg);
        }
        if self.block_on("signal") {
            poster = poster.child(
                div()
                    .absolute()
                    .right(px(16.))
                    .bottom(px(16.))
                    .w(px(240.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(FAINT))
                            .child(t("SIGNAL")),
                    )
                    .child(
                        img(signal_path)
                            .id("plate-signal")
                            .w(px(240.))
                            .h(px(34.))
                            .object_fit(ObjectFit::Cover),
                    ),
            );
        }
        poster.child(content_row).into_any()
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
                        .child(t("CURRENT"))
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
                        .child(t("LIVE WALL"))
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
        sections.push(section_header(t("RICES — WHOLE-DESKTOP LOOKS")));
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
                    .child(t("No rices yet. Capture the current desktop below."))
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
                            ghost_button("rice-restore-prev", t("Restore previous")).on_click(
                                cx.listener(|this, _event, _window, cx| this.restore_rice(cx, true)),
                            ),
                        )
                        .child(
                            ghost_button("rice-restore", t("Restore baseline")).on_click(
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
                            ghost_button("rice-refresh", t("Refresh list")).on_click(cx.listener(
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
                            ghost_button("rice-import", t("Import")).on_click(
                                cx.listener(|this, _event, _window, cx| this.import_rice(cx)),
                            ),
                        )
                        .into_any(),
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(FAINT))
                        .child(t("No rename verb exists: Fork makes “<slug>-copy”; capture --force replaces a name."))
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
        sections.push(section_header(t("PROFILE PLATE — PROFILE.JSON")));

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
                        ghost_button("profile-reset-cancel", t("Cancel")).on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.confirming_reset = false;
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        solid_button("profile-reset-confirm", t("Reset")).on_click(
                            cx.listener(|this, _event, _window, cx| this.reset_profile(cx)),
                        ),
                    )
                    .into_any(),
            ));
        } else {
            sections.push(row_shell(
                "Reset",
                "Clear every customization back to the stock plate.",
                ghost_button("profile-reset", t("Reset"))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.confirming_reset = true;
                        cx.notify();
                    }))
                    .into_any(),
            ));
        }

        sections.push(section_header(t("SHARE PROFILE (.RYOPROFILE)")));
        sections.push(row_shell(
            "Export profile",
            "Packs profile.json (+ custom hero) into redku-<user>.ryoprofile in the folder you pick.",
            ghost_button("profile-export-pick", t("Choose folder\u{2026}")).on_click(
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
            ghost_button("profile-import-pick", t("Choose file\u{2026}"))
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
                            .child(t("Profile")),
                    )
                    .child(
                        div()
                            .text_color(rgba(DIM))
                            .child(t("Your dossier plate, and the whole-desktop looks (rices) you can save and share.")),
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
                    .child(self.plate_preview(cx))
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

#[cfg(test)]
mod plate_tests {
    use super::*;

    #[test]
    fn sysinfo_parses_like_qml_mapping() {
        let out = "jared\nhost1\nArch Linux\nx86_64\n6.9\nzsh\nRyzen\n16\nGPU X\nGPU Y\n4 / 16\n25\n40 / 200\n20\n3 days\n1500\n2560x1440\n165\nREDKU\npacman\n";
        let sys = parse_sysinfo(out);
        assert_eq!(sys.user, "jared");
        assert_eq!(sys.host, "host1");
        assert_eq!(sys.kernel, "6.9");
        assert_eq!(sys.ram, "4 / 16");
        assert_eq!(sys.ram_pct, 25);
        assert_eq!(sys.refresh, "165");
        assert_eq!(sys.codename, "REDKU");
        assert_eq!(sys.package_manager, "pacman");
        assert!(parse_sysinfo("short\n").user.is_empty());
        let mut sys2 = SysInfoData::default();
        apply_profile_stats(
            &mut sys2,
            "0.42\n61\n310\n0 / 8\n88%\nv0.57\n2\n900\n12\nBibata\n#111111,#222222\n",
        );
        assert_eq!(sys2.load, "0.42");
        assert_eq!(sys2.wm_ver, "v0.57");
        assert_eq!(sys2.palette, "#111111,#222222");
    }

    #[test]
    fn live_parses_stats_and_clock() {
        let live = parse_live("12 34 61 0.42 1024 2048 55 70 900 8192\n14:03|2:03|PM\n");
        assert_eq!(live.cpu, 12);
        assert_eq!(live.ram, 34);
        assert_eq!(live.cpu_temp, 61);
        assert!((live.load - 0.42).abs() < 1e-9);
        assert_eq!(live.net_down, 1024);
        assert!(live.gpu_ok);
        assert_eq!(live.gpu_util, 55);
        assert_eq!(live.clock_hm, "14:03");
        assert_eq!(live.clock_h12, "2:03");
        assert_eq!(live.clock_ampm, "PM");
        let bare = parse_live("12 34 61 0.42 1024 2048\n");
        assert!(!bare.gpu_ok);
    }

    #[test]
    fn version_and_edition_mirror_qml() {
        assert_eq!(
            parse_version("1.2.3"),
            ("STABLE".to_string(), String::new())
        );
        assert_eq!(
            parse_version("0.57.2-beta.3"),
            ("BETA".to_string(), "3".to_string())
        );
        assert_eq!(parse_version(""), ("STABLE".to_string(), String::new()));
        assert_eq!(edition_summary("0.57.2-beta.3"), "BETA \u{00b7} 3");
        assert_eq!(edition_no("ab", "12"), "2009");
        assert_eq!(fmt_rate(512.0), "512 B/s");
        assert_eq!(fmt_rate(2048.0), "2.0 KB/s");
        assert_eq!(fmt_rate(102400.0), "100 KB/s");
        assert_eq!(fmt_rate(2097152.0), "2.0 MB/s");
    }

    #[test]
    fn barcode_bars_code39_shape() {
        let one = barcode_bars("A");
        // "*A*" -> 3 glyphs x (9 elements + 1 gap)
        assert_eq!(one.len(), 30);
        // start and stop are the same pattern
        let first: Vec<(bool, u32)> = one[..9].to_vec();
        let last: Vec<(bool, u32)> = one[20..29].to_vec();
        assert_eq!(first, last);
        assert_eq!(barcode_bars("").len(), 20);
    }

    fn profile_temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "redku-hub-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_profile_is_atomic_and_preserves_unknown_keys() {
        let dir = profile_temp_dir("profile-write");
        let path = dir.join("nested").join("profile.json");
        write_profile(&path, &json!({"text": {"name": "Jared"}, "keep": 1})).unwrap();
        assert_eq!(
            read_profile(&path),
            json!({"text": {"name": "Jared"}, "keep": 1})
        );
        // No temp files survive a successful write.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers, vec!["profile.json".to_string()]);
    }

    #[test]
    fn write_profile_failure_keeps_the_old_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = profile_temp_dir("profile-write-fail");
        let path = dir.join("profile.json");
        std::fs::write(&path, "{\"old\":true}").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = write_profile(&path, &json!({"old": false}));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err(), "read-only dir must refuse the write");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"old\":true}",
            "a failed write must not tear the profile"
        );
    }
}
