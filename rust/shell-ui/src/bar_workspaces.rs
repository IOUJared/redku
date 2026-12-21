//! Bar workspaces segment (GPUI slice a): per-output workspace pills.
//!
//! Ports the state half of `WorkspaceWidget.qml` (numbers style, the
//! live configuration) and `WorkspaceIsolation.js`: the pill list for
//! an output in `active`/`5`/`10` mode or the dynamic model, the
//! focused/occupied/urgent flags, and the click action
//! (`Wm.focusWorkspace` -> daemon `wm.act` `workspace.focus`, gated on
//! the `workspaces` capability exactly as `Wm.qml` gates it).
//!
//! Data comes only from the daemon `wm` topic (versioned sections,
//! applied as `Wm.qml` `_apply` applies them) and the `settings`
//! topic (`qsbar.workspaceMode` / `qsbar.isolateMonitors`). Nothing
//! here names a compositor: the daemon seam owns that.
//!
//! Rendering is on change only: identical frames (same section
//! versions) apply nothing, and the view notifies solely when the
//! resolved pill list differs. The daemon residue carries no
//! `urgent` field today (QML enriches it from the display protocol),
//! so urgent renders only when a frame provides it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

use gpui::{div, point, prelude::*, px, rgba, Bounds, Context, FontWeight, Render, Size, Window};
use serde_json::{Map, Value};

use crate::bar_style::{mono_font, ordered_fill_layers, BarPalette, PaintLayer};
use crate::{spawn_daemon_call, spawn_subscribe, WakeHub};

/// One workspace row from the daemon residue (`wm` topic).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WsRow {
    pub id: String,
    pub name: String,
    pub output: String,
    pub active: bool,
    pub special: bool,
    pub windows: i64,
    pub urgent: bool,
}

impl WsRow {
    /// `Wm.qml` workspace id: the residue id, else the name.
    pub fn ws_id(&self) -> String {
        if self.id.is_empty() {
            self.name.clone()
        } else {
            self.id.clone()
        }
    }
}

/// One output row from the daemon residue, for bounds matching.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutputRow {
    pub name: String,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
}

/// One rendered pill: identity plus the three display states.
#[derive(Debug, Clone, PartialEq)]
pub struct Pill {
    /// Daemon action identity (`workspace.id`, else the name).
    pub id: String,
    pub name: String,
    pub focused: bool,
    pub occupied: bool,
    pub urgent: bool,
}

/// Workspaces segment state (shared across per-output views).
#[derive(Debug, Clone)]
pub struct BarWorkspacesState {
    /// `qsbar.workspaceMode`: "active" (default), "5" or "10".
    pub mode: String,
    pub isolate_monitors: bool,
    caps_workspaces: bool,
    workspace_model: String,
    focused_output: String,
    workspaces: Vec<WsRow>,
    outputs: Vec<OutputRow>,
    versions: Map<String, Value>,
    /// Palette tokens (named-theme override via settings frames).
    pub palette: BarPalette,
    pub rev: u64,
    /// Render invocations (bench counter; views increment it).
    pub renders: u64,
}

impl Default for BarWorkspacesState {
    fn default() -> Self {
        Self {
            mode: "active".to_string(),
            isolate_monitors: false,
            caps_workspaces: false,
            workspace_model: "fixed".to_string(),
            focused_output: String::new(),
            workspaces: Vec::new(),
            outputs: Vec::new(),
            versions: Map::new(),
            palette: BarPalette::default(),
            rev: 0,
            renders: 0,
        }
    }
}

impl BarWorkspacesState {
    pub fn new() -> Self {
        Self::default()
    }

    fn newer(&self, versions: &Map<String, Value>, key: &str) -> bool {
        match versions.get(key).and_then(Value::as_i64) {
            Some(v) => v > self.versions.get(key).and_then(Value::as_i64).unwrap_or(-1),
            None => false,
        }
    }

    fn mark(&mut self, versions: &Map<String, Value>, key: &str) {
        if let Some(v) = versions.get(key) {
            self.versions.insert(key.to_string(), v.clone());
        }
    }

    /// Apply one daemon `wm` topic frame, section by section, gated
    /// on the frame versions (the `Wm.qml` `_apply` contract mirrors
    /// it). Returns true when any stored section moved; a resend at
    /// the same versions returns false and renders nothing.
    pub fn apply_wm_frame(&mut self, frame: &Value) -> bool {
        let Some(obj) = frame.as_object() else {
            return false;
        };
        let mut changed = false;
        match obj.get("versions").and_then(Value::as_object) {
            None => {
                changed |= self.apply_ready_section(obj);
                changed |= self.apply_workspaces_section(obj);
                changed |= self.apply_focus_section(obj);
                changed |= self.apply_outputs_section(obj);
                self.versions.clear();
            }
            Some(versions) => {
                if self.newer(versions, "ready") {
                    changed |= self.apply_ready_section(obj);
                    self.mark(versions, "ready");
                }
                if self.newer(versions, "workspaces") {
                    changed |= self.apply_workspaces_section(obj);
                    self.mark(versions, "workspaces");
                }
                if self.newer(versions, "focus") {
                    changed |= self.apply_focus_section(obj);
                    self.mark(versions, "focus");
                }
                if self.newer(versions, "outputs") {
                    changed |= self.apply_outputs_section(obj);
                    self.mark(versions, "outputs");
                }
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    fn apply_ready_section(&mut self, obj: &Map<String, Value>) -> bool {
        let mut changed = false;
        if let Some(caps) = obj.get("caps").and_then(Value::as_object) {
            let on = caps
                .get("workspaces")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if on != self.caps_workspaces {
                self.caps_workspaces = on;
                changed = true;
            }
        }
        if let Some(model) = obj.get("workspaceModel").and_then(Value::as_str) {
            if model != self.workspace_model {
                self.workspace_model = model.to_string();
                changed = true;
            }
        }
        changed |= self.apply_focus_section(obj);
        changed |= self.apply_outputs_section(obj);
        changed
    }

    fn apply_focus_section(&mut self, obj: &Map<String, Value>) -> bool {
        match obj.get("focusedOutput").and_then(Value::as_str) {
            Some(name) if name != self.focused_output => {
                self.focused_output = name.to_string();
                true
            }
            _ => false,
        }
    }

    fn apply_outputs_section(&mut self, obj: &Map<String, Value>) -> bool {
        let Some(rows) = obj.get("outputs").and_then(Value::as_array) else {
            return false;
        };
        let next: Vec<OutputRow> = rows
            .iter()
            .filter_map(|r| {
                Some(OutputRow {
                    name: r.get("name")?.as_str()?.to_string(),
                    x: r.get("x").and_then(Value::as_i64).unwrap_or(0),
                    y: r.get("y").and_then(Value::as_i64).unwrap_or(0),
                    width: r.get("width").and_then(Value::as_i64).unwrap_or(0),
                    height: r.get("height").and_then(Value::as_i64).unwrap_or(0),
                })
            })
            .collect();
        if next == self.outputs {
            return false;
        }
        self.outputs = next;
        true
    }

    fn apply_workspaces_section(&mut self, obj: &Map<String, Value>) -> bool {
        let Some(rows) = obj.get("workspaces").and_then(Value::as_array) else {
            return false;
        };
        let next: Vec<WsRow> = rows
            .iter()
            .filter_map(|r| {
                Some(WsRow {
                    id: r
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    name: r.get("name")?.as_str()?.to_string(),
                    output: r
                        .get("output")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    active: r.get("active").and_then(Value::as_bool).unwrap_or(false),
                    special: r.get("special").and_then(Value::as_bool).unwrap_or(false),
                    windows: r.get("windows").and_then(Value::as_i64).unwrap_or(0),
                    urgent: r.get("urgent").and_then(Value::as_bool).unwrap_or(false),
                })
            })
            .collect();
        if next == self.workspaces {
            return false;
        }
        self.workspaces = next;
        true
    }

    /// Daemon method for a right-click anywhere on the widget:
    /// relayed as the `workspace` surface toggle, flipping
    /// `Theme.workspaceVisible` (the QML WorkspacePanel) exactly
    /// like the QML widget's right-click MouseArea.
    pub const PANEL_METHOD: &'static str = "workspace.panel";

    /// Exact panel call args: no args; the daemon stamps the
    /// active monitor when it relays the toggle.
    pub fn panel_call_args() -> Value {
        serde_json::json!({})
    }

    /// Apply a daemon `settings` frame (`qsbar.workspaceMode`,
    /// `qsbar.isolateMonitors`, plus named-theme palette tokens).
    /// Returns true on change.
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        let mut changed = self.palette.apply_settings_frame(frame);
        let Some(qsbar) = frame.get("qsbar").and_then(Value::as_object) else {
            if changed {
                self.rev += 1;
            }
            return changed;
        };
        if let Some(m) = qsbar.get("workspaceMode").and_then(Value::as_str) {
            // Theme.qml ingestion: only "5"/"active" survive, else "10".
            let mode = if m == "5" || m == "active" { m } else { "10" };
            if mode != self.mode {
                self.mode = mode.to_string();
                changed = true;
            }
        }
        if let Some(iso) = qsbar.get("isolateMonitors").and_then(Value::as_bool) {
            if iso != self.isolate_monitors {
                self.isolate_monitors = iso;
                changed = true;
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    /// Re-read the wallpaper palette files (settings-frame arrival
    /// only; see `BarPalette::refresh_from_disk`).
    pub fn refresh_palette_files(&mut self) -> bool {
        if self.palette.refresh_from_disk() {
            self.rev += 1;
            true
        } else {
            false
        }
    }

    /// `Wm.focusedWorkspace`: the active workspace on the focused
    /// output, else the first active one.
    pub fn focused_workspace(&self) -> Option<&WsRow> {
        self.workspaces
            .iter()
            .find(|w| w.active && w.output == self.focused_output)
            .or_else(|| self.workspaces.iter().find(|w| w.active))
    }

    /// `WorkspaceIsolation.activeWorkspace` for one output.
    pub fn monitor_active_workspace(&self, screen_name: &str) -> Option<&WsRow> {
        self.workspaces
            .iter()
            .find(|w| !w.special && w.active && w.output == screen_name)
    }

    /// `WorkspaceIsolation.workspaceOn` for one pill key.
    pub fn workspace_on(&self, name: &str, screen_name: &str) -> Option<&WsRow> {
        let isolated = self.isolate_monitors && !screen_name.is_empty();
        self.workspaces.iter().find(|w| {
            !w.special
                && w.name == name
                && (!isolated || w.output.is_empty() || w.output == screen_name)
        })
    }

    /// The pill list for one output (`workspaceList` + delegate
    /// flags), in display order.
    pub fn pills_for(&self, screen_name: &str) -> Vec<Pill> {
        let dynamic = self.workspace_model == "dynamic";
        // WorkspaceWidget.workspaceData: live rows only when the mode
        // needs them; fixed modes without isolation render from slots.
        let needs_data = dynamic || self.mode == "active" || self.isolate_monitors;
        let data: &[WsRow] = if needs_data { &self.workspaces } else { &[] };
        let focused_row = if self.isolate_monitors {
            self.monitor_active_workspace(screen_name)
        } else {
            self.focused_workspace()
        };
        let list_active: Option<&WsRow> = if self.mode == "active" {
            focused_row
        } else {
            None
        };
        let extra = if self.mode == "active" || dynamic {
            String::new()
        } else {
            extra_workspace_name(focused_row, &self.mode)
        };
        let keys = workspace_list(
            data,
            &self.mode,
            dynamic,
            screen_name,
            self.isolate_monitors,
            list_active,
            &extra,
        );
        keys.into_iter()
            .map(|key| {
                let ws = self.workspace_on(&key, screen_name);
                let focused = focused_row.map(|w| w.name == key).unwrap_or(false);
                Pill {
                    id: ws.map(|w| w.ws_id()).unwrap_or_else(|| key.clone()),
                    name: key,
                    focused,
                    occupied: !focused && ws.map(|w| w.windows > 0).unwrap_or(false),
                    urgent: !focused && ws.map(|w| w.urgent).unwrap_or(false),
                }
            })
            .collect()
    }

    /// Match a GPUI display to its daemon output name by bounds:
    /// display order is unstable between runs, geometry is not.
    pub fn output_name_for_bounds(
        &self,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
    ) -> Option<String> {
        self.outputs
            .iter()
            .find(|o| o.x == x && o.y == y && o.width == width && o.height == height)
            .map(|o| o.name.clone())
    }

    /// The exact daemon call a pill click makes: `Wm.focusWorkspace`
    /// rides `wm.act` with `{action: "workspace.focus", args: [id]}`,
    /// gated on the `workspaces` capability. Returns the call args.
    pub fn focus_call_args(&self, pill: &Pill) -> Option<Value> {
        if !self.caps_workspaces {
            return None;
        }
        Some(serde_json::json!({
            "action": "workspace.focus",
            "args": [pill.id.clone()],
        }))
    }

    /// Daemon method for workspace actions (the `Wm.qml` `_act` path).
    pub const FOCUS_METHOD: &'static str = "wm.act";
}

/// `WorkspaceIsolation.extraWorkspace`: the focused name when it
/// sorts beyond the fixed slot range, else empty.
fn extra_workspace_name(focused: Option<&WsRow>, mode: &str) -> String {
    let count: f64 = if mode == "5" { 5.0 } else { 10.0 };
    match focused {
        Some(w) => match w.name.parse::<f64>() {
            Ok(n) if n > count => w.name.clone(),
            _ => String::new(),
        },
        None => String::new(),
    }
}

/// `WorkspaceIsolation.workspaceList`, ported line for line.
fn workspace_list(
    data: &[WsRow],
    mode: &str,
    dynamic: bool,
    screen_name: &str,
    isolate_monitors: bool,
    active: Option<&WsRow>,
    extra: &str,
) -> Vec<String> {
    let other_output = |w: &WsRow| {
        isolate_monitors
            && !screen_name.is_empty()
            && !w.output.is_empty()
            && w.output != screen_name
    };
    if dynamic {
        return data
            .iter()
            .filter(|w| !w.special && !other_output(w))
            .map(|w| w.name.clone())
            .collect();
    }
    if mode == "active" {
        let mut names: Vec<String> = Vec::new();
        for w in data {
            if w.special || other_output(w) {
                continue;
            }
            if !names.contains(&w.name) {
                names.push(w.name.clone());
            }
        }
        if let Some(w) = active {
            let eligible = !w.special
                && (!isolate_monitors
                    || screen_name.is_empty()
                    || w.output.is_empty()
                    || w.output == screen_name);
            if eligible && !names.contains(&w.name) {
                names.push(w.name.clone());
            }
        }
        names.sort_by(|a, b| {
            let rank = |s: &String| s.parse::<f64>().unwrap_or(f64::INFINITY);
            rank(a).total_cmp(&rank(b)).then_with(|| a.cmp(b))
        });
        return names;
    }
    let count: i64 = if mode == "5" { 5 } else { 10 };
    let mut fixed = Vec::new();
    for k in 1..=count {
        let name = k.to_string();
        let existing = data.iter().find(|w| w.name == name);
        if isolate_monitors
            && !screen_name.is_empty()
            && existing.map(other_output).unwrap_or(false)
        {
            continue;
        }
        fixed.push(name);
    }
    if !extra.is_empty() {
        fixed.push(extra.to_string());
    }
    fixed
}

pub type BarWorkspacesShared = Rc<RefCell<BarWorkspacesState>>;
type ValueRx = Rc<std::sync::Mutex<mpsc::Receiver<Value>>>;

/// Numbers-style cell geometry (`WorkspaceWidget.qml`): 22 px cells,
/// 5 px row spacing, a 20 px rounded rect per cell.
pub const PILL_CELL_W: f32 = 22.0;
pub const PILL_SPACING: f32 = 5.0;
pub const PILL_RECT: f32 = 20.0;
pub const BAR_ROW_H: f32 = 28.0;
/// Left inset for the workspaces window: the QML left row leads with
/// the launcher slot, so the pills start past it. Slice
/// approximation (the launcher width is a QML-side measure); the
/// cutover computes it from the bar layout model.
pub const WORKSPACE_LEFT_INSET_PX: f32 = 48.0;

/// G2 fill surface geometry (`BarSlot.qml` widgetColorSurface: 24px
/// high, vertically centred, radius `panelButtonRadius` 6).
pub const WORKSPACE_FILL_H: f32 = 24.0;
pub const WORKSPACE_FILL_RADIUS_PX: f32 = 6.0;

/// The G2 fill rect `(x, y, w, h, colour)` drawn behind the
/// workspace pills, or `None` when G2 has no widget fill (or there
/// are no pills to back). QML suppresses the BarSlot fill surface
/// for the `gpuiReserved` G2 slot under the gate, so GPUI owns the
/// rect; the pills' contrast content colour
/// (`widgetContentColor(G2, seal)`, see `pill_colors`) is only
/// legible on top of it (M4).
pub fn workspace_fill_rect(
    palette: &BarPalette,
    row_width: f32,
) -> Option<(f32, f32, f32, f32, u32)> {
    let fill = palette.fill_color("G2")?;
    if row_width <= 0.0 {
        return None;
    }
    Some((
        0.0,
        (BAR_ROW_H - WORKSPACE_FILL_H) / 2.0,
        row_width,
        WORKSPACE_FILL_H,
        fill,
    ))
}

/// Total width of a pill row (the window input region follows it, so
/// the transparent remainder of the window stays click-through).
pub fn pill_row_width(count: usize) -> f32 {
    if count == 0 {
        0.0
    } else {
        count as f32 * PILL_CELL_W + (count - 1) as f32 * PILL_SPACING
    }
}

/// Subscriptions for the workspaces segment (`wm` + `settings`).
/// With the bar gate off this spawns nothing (dummy channels): the
/// QML widget owns the slot and this process stays out of the way.
pub fn spawn_workspaces_subscriptions(
    wake: &WakeHub,
) -> (mpsc::Receiver<Value>, mpsc::Receiver<Value>) {
    if !crate::bar::bar_enabled() {
        let (_tx, wm_rx) = mpsc::channel();
        let (_tx, settings_rx) = mpsc::channel();
        return (wm_rx, settings_rx);
    }
    let (wm_tx, wm_rx) = mpsc::channel();
    spawn_subscribe("wm", wm_tx, Some(wake.clone()));
    let (settings_tx, settings_rx) = mpsc::channel();
    spawn_subscribe("settings", settings_tx, Some(wake.clone()));
    (wm_rx, settings_rx)
}

pub struct BarWorkspacesView {
    state: BarWorkspacesShared,
    wm_rx: ValueRx,
    settings_rx: ValueRx,
    /// This window's display bounds, for output matching.
    bounds: (i64, i64, i64, i64),
    last_pills: Vec<Pill>,
    last_palette: BarPalette,
    last_region_w: f32,
}

impl BarWorkspacesView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarWorkspacesShared,
        wm_rx: ValueRx,
        settings_rx: ValueRx,
        wake_hub: WakeHub,
        bounds: (i64, i64, i64, i64),
    ) -> Self {
        let mut wake = wake_hub.subscribe();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            use futures::StreamExt;
            while wake.next().await.is_some() {
                while wake.try_recv().is_ok() {}
                if this.update(cx, |view, cx| view.poll(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            state,
            wm_rx,
            settings_rx,
            bounds,
            last_pills: Vec::new(),
            last_palette: BarPalette::default(),
            last_region_w: -1.0,
        }
    }

    fn screen_name(&self) -> String {
        let (x, y, w, h) = self.bounds;
        self.state
            .borrow()
            .output_name_for_bounds(x, y, w, h)
            .unwrap_or_default()
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        if let Ok(rx) = self.wm_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    self.state.borrow_mut().apply_wm_frame(&frame);
                }
            }
        }
        let mut saw_settings = false;
        if let Ok(rx) = self.settings_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    saw_settings = true;
                    self.state.borrow_mut().apply_settings_frame(&frame);
                }
            }
        }
        if saw_settings {
            self.state.borrow_mut().refresh_palette_files();
        }
        // Notify only when this output's pills actually changed:
        // identical frames and other-output changes render nothing.
        // A palette change re-renders the same pills in new colours.
        let (pills, palette) = {
            let state = self.state.borrow();
            (state.pills_for(&self.screen_name()), state.palette.clone())
        };
        if pills != self.last_pills || palette != self.last_palette {
            self.last_pills = pills;
            self.last_palette = palette;
            cx.notify();
        }
    }
}

/// Numbers-style pill colours (`WorkspaceWidget.qml:264-285`): the
/// content colour is `widgetContentColor(G2, seal)` — accent-based
/// alpha steps, not ink. Background @0.30/0.12/0.04, foreground
/// @1.0 bold 13px / @0.5 / @0.28 at 12px. The QML numbers style has
/// no urgent treatment: an urgent workspace renders occupied.
fn pill_colors(palette: &BarPalette, pill: &Pill) -> (u32, u32, bool, f32) {
    // WorkspaceWidget.qml: contentColor = widgetContentColor(G2, seal).
    let content = palette.content_color("G2", palette.seal());
    if pill.focused {
        (BarPalette::at(content, 0.30), content, true, 13.0)
    } else if pill.occupied || pill.urgent {
        (
            BarPalette::at(content, 0.12),
            BarPalette::at(content, 0.5),
            false,
            12.0,
        )
    } else {
        (
            BarPalette::at(content, 0.04),
            BarPalette::at(content, 0.28),
            false,
            12.0,
        )
    }
}

impl Render for BarWorkspacesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.state.borrow_mut().renders += 1;
        let pills = self.last_pills.clone();
        let width = pill_row_width(pills.len());
        if (width - self.last_region_w).abs() > 0.5 {
            self.last_region_w = width;
            window.set_input_region(Some(&[Bounds::new(
                point(px(0.0), px(0.0)),
                Size::new(px(width), px(BAR_ROW_H)),
            )]));
        }
        let palette = self.state.borrow().palette.clone();
        let mut row = div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(PILL_SPACING))
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |_this, _event, _window, cx| {
                    // Right-click anywhere toggles the QML workspace
                    // panel, exactly the QML widget's right-click
                    // MouseArea (`workspaceVisible` flip).
                    spawn_daemon_call(
                        cx,
                        BarWorkspacesState::PANEL_METHOD,
                        BarWorkspacesState::panel_call_args(),
                    );
                }),
            );
        // G2 fill (M4): built before the pills (the Content layer),
        // so it paints and hit-tests behind them; pill click
        // handlers are appended after it and keep firing.
        let fill_rect = workspace_fill_rect(&palette, width);
        for layer in ordered_fill_layers(fill_rect.is_some()) {
            if layer == PaintLayer::Fill {
                let (fx, fy, fw, fh, fc) = fill_rect.expect("fill layer implies a fill rect");
                row = row.child(
                    div()
                        .absolute()
                        .left(px(fx))
                        .top(px(fy))
                        .w(px(fw))
                        .h(px(fh))
                        .rounded(px(WORKSPACE_FILL_RADIUS_PX))
                        .bg(rgba(fc)),
                );
            }
        }
        for pill in pills {
            let (bg, fg, bold, size) = pill_colors(&palette, &pill);
            let click_pill = pill.clone();
            row = row.child(
                div()
                    .w(px(PILL_CELL_W))
                    .h(px(BAR_ROW_H))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _event, _window, cx| {
                            let args = this.state.borrow().focus_call_args(&click_pill);
                            if let Some(args) = args {
                                spawn_daemon_call(cx, BarWorkspacesState::FOCUS_METHOD, args);
                            }
                        }),
                    )
                    .child(
                        div()
                            .w(px(PILL_RECT))
                            .h(px(PILL_RECT))
                            .rounded(px(6.0))
                            .bg(rgba(bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .font(mono_font(if bold {
                                        FontWeight::BOLD
                                    } else {
                                        FontWeight::NORMAL
                                    }))
                                    .text_size(px(size))
                                    .text_color(rgba(fg))
                                    .child(pill.name.clone()),
                            ),
                    ),
            );
        }
        row.into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ws(name: &str, output: &str, active: bool, windows: i64) -> Value {
        json!({"id": name, "name": name, "output": output,
               "active": active, "special": false, "windows": windows})
    }

    fn full_frame(workspaces: Value) -> Value {
        json!({
            "ready": true,
            "caps": {"workspaces": true},
            "workspaceModel": "fixed",
            "focusedOutput": "DP-1",
            "outputs": [
                {"name": "DP-1", "x": 0, "y": 0, "width": 2560, "height": 1440},
                {"name": "HDMI-A-1", "x": 2560, "y": 0, "width": 2560, "height": 1440},
            ],
            "workspaces": workspaces,
        })
    }

    #[test]
    fn active_mode_pills_focus_occupied_empty() {
        // Live mode: only present workspaces, numeric-sorted; the
        // focused workspace is `focused`, windowed others `occupied`.
        let mut s = BarWorkspacesState::new();
        let frame = full_frame(json!([
            ws("2", "DP-1", false, 1),
            ws("1", "DP-1", true, 1),
            ws("10", "DP-1", false, 0),
        ]));
        assert!(s.apply_wm_frame(&frame));
        let pills = s.pills_for("DP-1");
        let names: Vec<&str> = pills.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["1", "2", "10"], "numeric sort, not lexical");
        assert!(pills[0].focused && !pills[0].occupied);
        assert!(pills[1].occupied && !pills[1].focused);
        assert!(!pills[2].occupied && !pills[2].focused && !pills[2].urgent);
        assert_eq!(pills[0].id, "1");
    }

    #[test]
    fn identical_frame_versions_render_nothing() {
        // Render-count pin: versioned resends apply nothing; an
        // unversioned resend with equal content changes no pills.
        let mut s = BarWorkspacesState::new();
        let mut frame = full_frame(json!([ws("1", "DP-1", true, 0)]));
        frame["versions"] = json!({"ready": 1, "workspaces": 1, "focus": 1, "outputs": 1});
        assert!(s.apply_wm_frame(&frame));
        let before = s.pills_for("DP-1");
        assert!(!s.apply_wm_frame(&frame), "same versions must not re-apply");
        assert_eq!(s.pills_for("DP-1"), before);
        // 100 identical unversioned frames: pills identical every time
        // (the view-level diff is pills equality).
        let plain = full_frame(json!([ws("1", "DP-1", true, 0)]));
        let mut renders = 0;
        let mut last = s.pills_for("DP-1");
        for _ in 0..100 {
            s.apply_wm_frame(&plain);
            let pills = s.pills_for("DP-1");
            if pills != last {
                renders += 1;
                last = pills;
            }
        }
        assert_eq!(renders, 0, "identical frames must cause zero renders");
    }

    #[test]
    fn focus_switch_moves_the_focus_pill() {
        let mut s = BarWorkspacesState::new();
        s.apply_wm_frame(&full_frame(json!([
            ws("1", "DP-1", true, 1),
            ws("2", "DP-1", false, 0),
        ])));
        s.apply_wm_frame(&full_frame(json!([
            ws("1", "DP-1", false, 1),
            ws("2", "DP-1", true, 0),
        ])));
        let pills = s.pills_for("DP-1");
        assert!(!pills[0].focused && pills[0].occupied);
        assert!(pills[1].focused);
    }

    #[test]
    fn click_sends_exact_wm_act_focus_call() {
        // Golden: the QML path is _act("workspace.focus", "workspaces",
        // [_wsId(ws)]) over the daemon `wm.act` method.
        let mut s = BarWorkspacesState::new();
        s.apply_wm_frame(&full_frame(json!([ws("3", "DP-1", false, 2)])));
        let pill = s.pills_for("DP-1").into_iter().next().unwrap();
        assert_eq!(BarWorkspacesState::FOCUS_METHOD, "wm.act");
        assert_eq!(
            s.focus_call_args(&pill),
            Some(json!({"action": "workspace.focus", "args": ["3"]}))
        );
        // Capability gate: without caps.workspaces the QML _act drops
        // the call; the GPUI pill must drop it too.
        let mut gated = BarWorkspacesState::new();
        let mut frame = full_frame(json!([ws("3", "DP-1", false, 2)]));
        frame["caps"] = json!({"workspaces": false});
        gated.apply_wm_frame(&frame);
        let pill = gated.pills_for("DP-1").into_iter().next().unwrap();
        assert_eq!(gated.focus_call_args(&pill), None);
    }

    #[test]
    fn fixed_mode_shows_stable_slots_plus_extra() {
        // workspaceMode "10": slots 1..=10 plus a focused-beyond-range
        // workspace appended (`extraWorkspace`).
        let mut s = BarWorkspacesState::new();
        s.apply_settings_frame(&json!({"qsbar": {"workspaceMode": "10"}}));
        s.apply_wm_frame(&full_frame(json!([ws("12", "DP-1", true, 0)])));
        let names: Vec<String> = s.pills_for("DP-1").iter().map(|p| p.name.clone()).collect();
        assert_eq!(names.len(), 11);
        assert_eq!(names[0], "1");
        assert_eq!(names[10], "12");
        assert!(s.pills_for("DP-1")[10].focused);
        // Mode "5" caps at five slots.
        s.apply_settings_frame(&json!({"qsbar": {"workspaceMode": "5"}}));
        assert_eq!(s.pills_for("DP-1").len(), 6, "5 slots + focused 12");
    }

    #[test]
    fn isolate_monitors_scopes_pills_to_the_output() {
        let mut s = BarWorkspacesState::new();
        s.apply_settings_frame(&json!({"qsbar": {"isolateMonitors": true}}));
        s.apply_wm_frame(&full_frame(json!([
            ws("1", "DP-1", true, 1),
            ws("2", "HDMI-A-1", true, 1),
            ws("3", "DP-1", false, 0),
        ])));
        let dp: Vec<String> = s.pills_for("DP-1").iter().map(|p| p.name.clone()).collect();
        let hdmi: Vec<String> = s
            .pills_for("HDMI-A-1")
            .iter()
            .map(|p| p.name.clone())
            .collect();
        assert_eq!(dp, ["1", "3"]);
        assert_eq!(hdmi, ["2"]);
        assert!(s.pills_for("HDMI-A-1")[0].focused, "per-output active wins");
    }

    #[test]
    fn bounds_match_output_by_geometry_not_index() {
        let mut s = BarWorkspacesState::new();
        s.apply_wm_frame(&full_frame(json!([])));
        assert_eq!(
            s.output_name_for_bounds(2560, 0, 2560, 1440).as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            s.output_name_for_bounds(0, 0, 2560, 1440).as_deref(),
            Some("DP-1")
        );
        assert_eq!(s.output_name_for_bounds(9, 9, 10, 10), None);
    }

    #[test]
    fn urgent_flag_surfaces_on_the_pill() {
        let mut s = BarWorkspacesState::new();
        let mut row = ws("2", "DP-1", false, 1);
        row["urgent"] = json!(true);
        s.apply_wm_frame(&full_frame(json!([ws("1", "DP-1", true, 0), row])));
        let pills = s.pills_for("DP-1");
        assert!(pills[1].urgent && pills[1].occupied);
        assert!(!pills[0].urgent);
    }

    #[test]
    fn pill_colors_match_numbers_style_tokens() {
        // WorkspaceWidget.qml numbers: content = seal (accent here),
        // bg @0.30/0.12/0.04, fg @1.0 bold 13 / @0.5 / @0.28 at 12.
        let mut pal = BarPalette::default();
        pal.colors[0] = 0x112233ff; // seal under default barColor color01
        let focused = Pill {
            id: "1".into(),
            name: "1".into(),
            focused: true,
            occupied: false,
            urgent: false,
        };
        let occupied = Pill {
            focused: false,
            occupied: true,
            urgent: true, // urgent renders occupied (no QML urgent style)
            ..focused.clone()
        };
        let empty = Pill {
            focused: false,
            occupied: false,
            urgent: false,
            ..focused.clone()
        };
        assert_eq!(
            pill_colors(&pal, &focused),
            (0x1122334d, 0x112233ff, true, 13.0)
        );
        assert_eq!(
            pill_colors(&pal, &occupied),
            (0x1122331f, 0x11223380, false, 12.0)
        );
        assert_eq!(
            pill_colors(&pal, &empty),
            (0x1122330a, 0x11223347, false, 12.0)
        );
        assert_eq!(BarWorkspacesState::PANEL_METHOD, "workspace.panel");
        assert_eq!(BarWorkspacesState::panel_call_args(), json!({}));
    }

    #[test]
    fn pill_row_width_matches_numbers_geometry() {
        // Numbers cells: 22 px + 5 px gaps (10 slots = 265 px).
        assert_eq!(pill_row_width(0), 0.0);
        assert_eq!(pill_row_width(1), 22.0);
        assert_eq!(pill_row_width(10), 265.0);
    }

    #[test]
    fn g2_fill_drawn_only_when_configured_and_behind_pills() {
        // M4: with a G2 fill style the segment draws the fill rect
        // behind the pills (24px, radius 6, centred in the row);
        // without one there is no rect. Either way the fill layer
        // builds before the pill content, and the pill click
        // action (focus_call_args) is unchanged.
        let plain = BarPalette::default();
        assert_eq!(workspace_fill_rect(&plain, pill_row_width(5)), None);
        assert_eq!(
            ordered_fill_layers(workspace_fill_rect(&plain, pill_row_width(5)).is_some()),
            vec![PaintLayer::Content]
        );
        let mut filled = BarPalette::default();
        filled.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G2~color04~fill~foreground"
        }}));
        assert!(filled.widget_has_fill("G2"));
        let width = pill_row_width(5);
        let rect = workspace_fill_rect(&filled, width)
            .expect("G2 fill must draw its surface behind the pills");
        assert_eq!(rect.0, 0.0);
        assert_eq!(rect.1, (BAR_ROW_H - WORKSPACE_FILL_H) / 2.0);
        assert_eq!(rect.2, width);
        assert_eq!(rect.3, WORKSPACE_FILL_H);
        assert_eq!(rect.4, filled.fill_color("G2").expect("fill colour"));
        assert_eq!(
            ordered_fill_layers(workspace_fill_rect(&filled, width).is_some()),
            vec![PaintLayer::Fill, PaintLayer::Content],
            "fill must build before the pills it backs"
        );
        // No pills -> nothing to back.
        assert_eq!(workspace_fill_rect(&filled, 0.0), None);
        // The pill click handler's action is unaffected by the fill:
        // the appended pill still resolves its focus call args.
        let mut s = BarWorkspacesState::new();
        s.apply_wm_frame(&full_frame(json!([ws("3", "DP-1", false, 1)])));
        let pills = s.pills_for("DP-1");
        let pill = pills
            .iter()
            .find(|p| p.id == "3")
            .expect("workspace 3 pill renders behind/above the fill");
        assert_eq!(
            s.focus_call_args(pill),
            Some(json!({"action": "workspace.focus", "args": ["3"]}))
        );
    }

    #[test]
    fn special_workspaces_never_render() {
        let mut s = BarWorkspacesState::new();
        let mut sp = ws("special:scratch", "", false, 1);
        sp["special"] = json!(true);
        s.apply_wm_frame(&full_frame(json!([sp])));
        assert!(s.pills_for("DP-1").is_empty());
        assert!(s.focused_workspace().is_none());
    }
}
