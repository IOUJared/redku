//! Performance page: the eleven `performance.json` switches from
//! `PerformancePage.qml` (schema `schema/PerformancePage.js`), grouped
//! POWER / EFFECTS / MOTION / MEMORY.
//!
//! The QML page is `performance.json`'s only writer (a Quickshell
//! `FileView` + `JsonAdapter` over `~/.config/redku/performance.json`)
//! with a draft/committed ledger: toggles edit the draft, nothing lands
//! until Save, Save writes the whole file and — only when a compositor
//! key (`lowPowerMode`, `disableBlur`, `disableShadows`) changed — fires
//! `hub.wmAct("config.reload")` after the write. This port mirrors that
//! exactly with plain file IO: `new` loads the file synchronously
//! (seeding factory defaults when it is absent, like the QML
//! `onCompleted` seed write), Reset/Revert/Save manipulate the draft,
//! and Save writes the file then calls `wm.act` through
//! `backend::daemon_call` with the same `{action, args}` shape
//! `Hub.qml`'s `wmAct` sends via `Settings.send`.
//!
//! The QML page calls no `redku-hub perf/cpu/gpu` verb, no
//! `settings.patch` (performance keys are not in the daemon settings
//! tree) and no powerprofiles daemon call, so neither is ported here.
//! The three compositor-read keys carry the QML `liveConfigEval` cap:
//! they are hidden unless the daemon settings snapshot's `caps` says
//! the active compositor evaluates its config live.
//!
//! Deviations from the QML page: every schema row is a switch
//! (`ctl: "sw"`), so no slider, stepper, segmented or text control
//! exists to port. Save prunes undeclared keys and the file is
//! watched live (`adoptExternal`), exactly as the QML adapter does.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, rgba, App, ClickEvent, Context, FontWeight, Render, ScrollHandle, Window,
};
use serde_json::{json, Map, Value};

use crate::backend;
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

// ---------------------------------------------------------------------------
// Schema (PerformancePage.qml `schema` + factory defaults)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct RowDef {
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    factory: bool,
    /// Read by the compositor at config-parse time; QML gates the row on
    /// the `liveConfigEval` capability and a Save touching it reloads.
    compositor: bool,
}

const fn row(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
    factory: bool,
) -> RowDef {
    RowDef {
        group,
        key,
        label,
        desc,
        factory,
        compositor: false,
    }
}

const fn compositor_row(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    desc: &'static str,
) -> RowDef {
    RowDef {
        group,
        key,
        label,
        desc,
        factory: false,
        compositor: true,
    }
}

static ROWS: &[RowDef] = &[
    row(
        "POWER",
        "powerProfileEffects",
        "Follow the power profile",
        "Power Saver strips motion, blur and shadows.",
        true,
    ),
    row(
        "POWER",
        "autoPowerSaverOnBattery",
        "Auto power saver on battery",
        "Switches to Power Saver when you unplug.",
        false,
    ),
    compositor_row(
        "EFFECTS",
        "lowPowerMode",
        "Low power mode",
        "Turns every effect switch here on at once.",
    ),
    row(
        "EFFECTS",
        "reduceMotion",
        "Reduce motion",
        "Shell transitions land instantly.",
        false,
    ),
    compositor_row(
        "EFFECTS",
        "disableBlur",
        "Disable blur",
        "Drops the frosted-glass look everywhere.",
    ),
    compositor_row(
        "EFFECTS",
        "disableShadows",
        "Disable shadows",
        "Surfaces draw without a shadow pass.",
    ),
    row(
        "MOTION",
        "liveWallpaper60",
        "60fps live wallpaper",
        "Smoother video wallpaper, at a decode cost.",
        false,
    ),
    row(
        "MOTION",
        "pauseLiveWallpaperWhenFullscreen",
        "Pause video wallpaper",
        "Stops the video behind a fullscreen window.",
        true,
    ),
    row(
        "MOTION",
        "ambientBarMotion",
        "Bar drifts when silent",
        "The bar keeps drifting while nothing plays.",
        false,
    ),
    row(
        "MEMORY",
        "unloadLauncherWhenIdle",
        "Unload the launcher",
        "Frees ~250 MB a minute after closing.",
        true,
    ),
    row(
        "MEMORY",
        "unloadOverviewWhenIdle",
        "Unload the overview",
        "Frees ~250 MB a minute after Super+Tab closes.",
        true,
    ),
];

/// The keys the compositor itself reads (`compositorKeys` in QML).
const COMPOSITOR_KEYS: &[&str] = &["lowPowerMode", "disableBlur", "disableShadows"];

const GROUPS: &[&str] = &["POWER", "EFFECTS", "MOTION", "MEMORY"];

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested below)
// ---------------------------------------------------------------------------

fn factory_value() -> Value {
    let mut map = Map::new();
    for row in ROWS {
        map.insert(row.key.to_string(), json!(row.factory));
    }
    Value::Object(map)
}

/// The adapter read: each declared key takes its stored bool, or the
/// factory default when absent or not a bool.
fn normalize_perf(value: Option<&Value>) -> Value {
    let mut map = Map::new();
    for row in ROWS {
        let stored = value
            .and_then(|v| v.get(row.key))
            .and_then(|v| v.as_bool())
            .unwrap_or(row.factory);
        map.insert(row.key.to_string(), json!(stored));
    }
    Value::Object(map)
}

fn perf_bool(root: &Value, key: &str, default: bool) -> bool {
    root.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn dirty_count(draft: &Value, committed: &Value) -> usize {
    ROWS.iter()
        .filter(|row| {
            perf_bool(draft, row.key, row.factory) != perf_bool(committed, row.key, row.factory)
        })
        .count()
}

/// RESET is a no-op when the draft already equals stock (`offDefaults`).
fn off_defaults(draft: &Value) -> bool {
    ROWS.iter()
        .any(|row| perf_bool(draft, row.key, row.factory) != row.factory)
}

/// A Save changing one of the compositor keys reloads the compositor.
fn needs_compositor_reload(draft: &Value, committed: &Value) -> bool {
    COMPOSITOR_KEYS.iter().any(|key| {
        let factory = ROWS
            .iter()
            .find(|r| r.key == *key)
            .map(|r| r.factory)
            .unwrap_or(false);
        perf_bool(draft, key, factory) != perf_bool(committed, key, factory)
    })
}

/// Keys the eleven-switch adapter does not declare ride through a Save
/// untouched (see the module-level deviation note).
fn extra_keys(value: &Value) -> Value {
    let mut map = Map::new();
    if let Some(obj) = value.as_object() {
        for (key, item) in obj {
            if !ROWS.iter().any(|row| row.key == key) {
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
    let mut map = Map::new();
    for row in ROWS {
        map.insert(
            row.key.to_string(),
            json!(perf_bool(draft, row.key, row.factory)),
        );
    }
    Value::Object(map)
}

/// QML `adoptExternal` for the switch rows: clean keys track the
/// external value in both ledgers; dirty keys keep the draft.
fn adopt_external_values(draft: &Value, committed: &Value, external: &Value) -> (Value, Value) {
    let mut new_draft = draft.clone();
    let mut new_committed = committed.clone();
    for row in ROWS {
        let ext = json!(perf_bool(external, row.key, row.factory));
        let clean = same_value(
            draft.get(row.key).unwrap_or(&Value::Null),
            committed.get(row.key).unwrap_or(&Value::Null),
        );
        if clean {
            if let Some(obj) = new_draft.as_object_mut() {
                obj.insert(row.key.to_string(), ext.clone());
            }
        }
        if let Some(obj) = new_committed.as_object_mut() {
            obj.insert(row.key.to_string(), ext);
        }
    }
    (new_draft, new_committed)
}

// ---------------------------------------------------------------------------
// performance.json IO (the QML FileView path)
// ---------------------------------------------------------------------------

fn performance_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config")
        });
    base.join("redku").join("performance.json")
}

fn write_performance(path: &PathBuf, body: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(body).map_err(|err| err.to_string())?
    );
    let mut tmp = path.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, path).map_err(|err| err.to_string())
}

/// Loads `(normalized, extra, error)`. A missing file seeds factory
/// defaults to disk, mirroring the QML `if (!cfg.text()) writeAdapter()`.
fn load_performance() -> (Value, Value, Option<String>) {
    let path = performance_path();
    match std::fs::read(&path) {
        Ok(bytes) if !bytes.is_empty() => match serde_json::from_slice::<Value>(&bytes) {
            Ok(value) if value.is_object() => {
                let extra = extra_keys(&value);
                (normalize_perf(Some(&value)), extra, None)
            }
            _ => (
                factory_value(),
                json!({}),
                Some(
                    "performance.json is not a JSON object; showing factory defaults.".to_string(),
                ),
            ),
        },
        Ok(_) => {
            // Empty file: seed it with every default, as QML does.
            let seeded = factory_value();
            let error = write_performance(&path, &seeded).err();
            (seeded, json!({}), error)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let seeded = factory_value();
            let error = write_performance(&path, &seeded).err();
            (seeded, json!({}), error)
        }
        Err(err) => (factory_value(), json!({}), Some(err.to_string())),
    }
}

/// Whether the active compositor evaluates its config live, from the
/// daemon settings snapshot's `caps` frame (Settings.qml `supports`).
fn load_live_config_eval() -> (bool, Option<String>) {
    match backend::daemon_subscribe_snapshot("settings") {
        Ok(frame) => {
            let live = frame
                .get("caps")
                .and_then(|caps| caps.get("liveConfigEval"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            (live, None)
        }
        Err(err) => (false, Some(err)),
    }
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

/// The QML `Sw` switch: a pill track with a knob, accent when on.
/// Every Performance schema row is this control (`ctl: "sw"`).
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

// ---------------------------------------------------------------------------
// PerformancePage
// ---------------------------------------------------------------------------

pub struct PerformancePage {
    committed: Value,
    draft: Value,
    load_error: Option<String>,
    caps_error: Option<String>,
    feedback: String,
    live_config_eval: bool,
    expanded: HashSet<String>,
    scroll: ScrollHandle,
}

impl PerformancePage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (committed, _extra, load_error) = load_performance();
        let (live_config_eval, caps_error) = load_live_config_eval();
        let page = PerformancePage {
            draft: committed.clone(),
            committed,
            load_error,
            caps_error,
            feedback: String::new(),
            live_config_eval,
            // SettingCards start expanded except MEMORY (QML parks the
            // memory knobs folded).
            expanded: GROUPS
                .iter()
                .filter(|group| **group != "MEMORY")
                .map(|g| g.to_string())
                .collect(),
            scroll: ScrollHandle::new(),
        };
        crate::live::watch_file(
            cx,
            performance_path(),
            std::time::Duration::from_millis(800),
            "performance",
            |this, cx, bytes| this.adopt_external(cx, &bytes),
        );
        page
    }

    /// Live file watch (`adoptExternal`): external edits track
    /// into clean keys, dirty drafts are kept.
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
        let external = normalize_perf(Some(&value));
        let (draft, committed) = adopt_external_values(&self.draft, &self.committed, &external);
        self.draft = draft;
        self.committed = committed;
        cx.notify();
    }

    fn edit(&mut self, cx: &mut Context<Self>, key: &str, value: bool) {
        if let Some(obj) = self.draft.as_object_mut() {
            obj.insert(key.to_string(), json!(value));
        }
        cx.notify();
    }

    fn revert(&mut self, cx: &mut Context<Self>) {
        self.draft = self.committed.clone();
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.draft = factory_value();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if dirty_count(&self.draft, &self.committed) == 0 {
            return;
        }
        // Decided against the pre-save committed state, applied only
        // once the write has landed (the QML reloadPending rule).
        let needs_reload = needs_compositor_reload(&self.draft, &self.committed);
        let body = adapter_body(&self.draft);
        match write_performance(&performance_path(), &body) {
            Ok(()) => {
                self.committed = self.draft.clone();
                self.feedback.clear();
                if needs_reload {
                    // Hub.qml wmAct: Settings.send("wm.act", {action, args}) —
                    // async, with the failure surfacing in the feedback line.
                    backend::spawn_daemon_call(
                        cx,
                        "wm.act".to_string(),
                        Some(json!({"action": "config.reload", "args": []})),
                        |this, cx, result| {
                            if let Err(err) = result {
                                this.feedback =
                                    format!("Saved, but the compositor reload failed: {err}");
                                cx.notify();
                            }
                        },
                    );
                }
            }
            Err(err) => {
                self.feedback = format!("Save failed: {err}");
            }
        }
        cx.notify();
    }

    fn toggle_group(&mut self, cx: &mut Context<Self>, group: &str) {
        if !self.expanded.remove(group) {
            self.expanded.insert(group.to_string());
        }
        cx.notify();
    }

    fn visible_rows(&self, group: &str) -> Vec<&'static RowDef> {
        ROWS.iter()
            .filter(|row| row.group == group && (!row.compositor || self.live_config_eval))
            .collect()
    }

    fn render_row(&self, cx: &mut Context<Self>, rowdef: &'static RowDef) -> gpui::AnyElement {
        let key = rowdef.key;
        let on = perf_bool(&self.draft, key, rowdef.factory);
        let committed_on = perf_bool(&self.committed, key, rowdef.factory);
        let changed = on != committed_on;
        let mut subline = format!(
            "performance.json · {}",
            if committed_on { "ON" } else { "OFF" }
        );
        if changed {
            subline.push_str(" · changed");
        }
        row_shell(
            rowdef.label,
            rowdef.desc,
            Some(subline),
            toggle_control(
                format!("perf-toggle-{key}"),
                on,
                cx.listener(move |this, _ev, _w, cx| {
                    let current = perf_bool(&this.draft, key, rowdef.factory);
                    this.edit(cx, key, !current);
                }),
            ),
        )
    }

    fn render_group(&self, cx: &mut Context<Self>, group: &'static str) -> gpui::AnyElement {
        let rows = self.visible_rows(group);
        let count = rows.len();
        let open = self.expanded.contains(group);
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
                    .id(format!("perf-group-{group}"))
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _ev, _w, cx| this.toggle_group(cx, group)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(ACCENT))
                            .child(group.to_string()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgba(DIM))
                                    .child(format!("{count} SWITCHES")),
                            )
                            .child(div().text_color(rgba(DIM)).child(if open {
                                "▾"
                            } else {
                                "▸"
                            })),
                    ),
            );
        if open {
            for rowdef in rows {
                card = card.child(self.render_row(cx, rowdef));
            }
        }
        card.into_any()
    }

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
                        "perf-reset".to_string(),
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
                        "perf-revert".to_string(),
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
                        "perf-save".to_string(),
                        "SAVE",
                        true,
                        dirty > 0,
                        cx.listener(|this, _ev, _w, cx| this.save(cx)),
                    )),
            )
            .into_any()
    }
}

impl Render for PerformancePage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<gpui::AnyElement> = Vec::new();
        if let Some(err) = &self.load_error {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(err.clone())
                    .into_any(),
            );
        }
        if let Some(err) = &self.caps_error {
            sections.push(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(DIM))
                    .child(format!(
                        "Compositor-gated switches hidden; the settings snapshot failed: {err}"
                    ))
                    .into_any(),
            );
        }
        if !self.feedback.is_empty() {
            sections.push(
                div()
                    .text_size(px(13.))
                    .text_color(rgba(ERR))
                    .child(self.feedback.clone())
                    .into_any(),
            );
        }
        for group in GROUPS {
            if self.visible_rows(group).is_empty() {
                continue;
            }
            sections.push(self.render_group(cx, group));
        }

        div()
            .id("perf-root")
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
                            .text_size(px(11.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(DIM))
                            .child(t("SYSTEM")),
                    )
                    .child(
                        div()
                            .text_size(px(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(TEXT))
                            .child(t("Performance")),
                    )
                    .child(
                        div().text_size(px(13.)).text_color(rgba(DIM)).child(
                            "Less eye-candy for lower CPU, GPU and RAM use. Previewed live.",
                        ),
                    ),
            )
            .child(
                div()
                    .id("perf-scroll")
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
// Tests: pure draft/committed logic (no daemon, no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_defaults_mirror_qml() {
        let factory = factory_value();
        assert_eq!(factory.as_object().unwrap().len(), 11);
        assert!(!perf_bool(&factory, "lowPowerMode", true));
        assert!(perf_bool(&factory, "powerProfileEffects", false));
        assert!(!perf_bool(&factory, "autoPowerSaverOnBattery", true));
        assert!(!perf_bool(&factory, "reduceMotion", true));
        assert!(!perf_bool(&factory, "disableBlur", true));
        assert!(!perf_bool(&factory, "disableShadows", true));
        assert!(!perf_bool(&factory, "liveWallpaper60", true));
        assert!(!perf_bool(&factory, "ambientBarMotion", true));
        assert!(perf_bool(
            &factory,
            "pauseLiveWallpaperWhenFullscreen",
            false
        ));
        assert!(perf_bool(&factory, "unloadLauncherWhenIdle", false));
        assert!(perf_bool(&factory, "unloadOverviewWhenIdle", false));
        // normalize of nothing / of junk is the factory.
        assert_eq!(normalize_perf(None), factory);
        assert_eq!(
            normalize_perf(Some(&json!({"lowPowerMode": "yes"}))),
            factory
        );
    }

    #[test]
    fn schema_order_groups_and_compositor_keys() {
        let keys: Vec<&str> = ROWS.iter().map(|r| r.key).collect();
        assert_eq!(
            keys,
            vec![
                "powerProfileEffects",
                "autoPowerSaverOnBattery",
                "lowPowerMode",
                "reduceMotion",
                "disableBlur",
                "disableShadows",
                "liveWallpaper60",
                "pauseLiveWallpaperWhenFullscreen",
                "ambientBarMotion",
                "unloadLauncherWhenIdle",
                "unloadOverviewWhenIdle",
            ]
        );
        let compositor: Vec<&str> = ROWS
            .iter()
            .filter(|r| r.compositor)
            .map(|r| r.key)
            .collect();
        assert_eq!(compositor, COMPOSITOR_KEYS.to_vec());
    }

    #[test]
    fn dirty_and_off_defaults() {
        let committed = factory_value();
        assert_eq!(dirty_count(&committed, &committed), 0);
        assert!(!off_defaults(&committed));
        let mut draft = committed.clone();
        draft["disableBlur"] = json!(true);
        assert_eq!(dirty_count(&draft, &committed), 1);
        assert!(off_defaults(&draft));
        // Reset walks draft back to stock: clean against factory.
        let reset = factory_value();
        assert_eq!(dirty_count(&reset, &committed), 0);
        assert!(!off_defaults(&reset));
    }

    #[test]
    fn compositor_reload_only_for_compositor_keys() {
        let committed = factory_value();
        let mut draft = committed.clone();
        draft["reduceMotion"] = json!(true);
        assert!(!needs_compositor_reload(&draft, &committed));
        draft["lowPowerMode"] = json!(true);
        assert!(needs_compositor_reload(&draft, &committed));
        draft["lowPowerMode"] = json!(false);
        draft["disableShadows"] = json!(true);
        assert!(needs_compositor_reload(&draft, &committed));
    }

    #[test]
    fn unknown_keys_pruned_on_save() {
        let on_disk = json!({
            "lowPowerMode": true,
            "motionSpeed": 1.5,
            "disabledComponents": ["overview"],
            "freezeShellWhenIdle": true
        });
        let extra = extra_keys(&on_disk);
        assert_eq!(extra.get("motionSpeed"), Some(&json!(1.5)));
        assert_eq!(extra.get("disableBlur"), None);
        let draft = normalize_perf(Some(&on_disk));
        let body = adapter_body(&draft);
        assert_eq!(body.get("lowPowerMode"), Some(&json!(true)));
        // The QML adapter drops undeclared keys on save.
        assert_eq!(body.get("motionSpeed"), None);
        assert_eq!(body.get("disabledComponents"), None);
        assert_eq!(body.get("freezeShellWhenIdle"), None);
        assert_eq!(body.as_object().unwrap().len(), ROWS.len());
    }

    #[test]
    fn adopt_external_tracks_clean_keys_only() {
        let committed = normalize_perf(None);
        let mut draft = committed.clone();
        draft["reduceMotion"] = json!(true);
        let external = normalize_perf(Some(&json!({
            "lowPowerMode": true,
            "reduceMotion": false,
            "disableBlur": true,
        })));
        let (adopted_draft, adopted_committed) =
            adopt_external_values(&draft, &committed, &external);
        // Clean key tracks external in both ledgers.
        assert_eq!(adopted_draft["lowPowerMode"], json!(true));
        assert_eq!(adopted_committed["lowPowerMode"], json!(true));
        assert_eq!(adopted_draft["disableBlur"], json!(true));
        // Dirty key keeps the draft; committed tracks the file.
        assert_eq!(adopted_draft["reduceMotion"], json!(true));
        assert_eq!(adopted_committed["reduceMotion"], json!(false));
    }
}
