//! Displays page (GPUI slice): a port of `DisplaysPage.qml`.
//!
//! The QML page is full-bleed and does NOT use the shared desktop store:
//! its backend is the window-manager seam's output list. So this page
//! deliberately deviates from the wave-1 `desktop get/preview/save`
//! pattern copied by the other pages — monitor entries are not a store
//! key, they are the seam's live output list:
//!
//! - Load: `redku-hub outputs`, `outputs profiles`, `outputs presets`.
//! - Edits stage in a local draft (the QML `draft` array); nothing touches
//!   real screens until Apply (`redku-hub outputs apply <specsJSON>`),
//!   which is also how EXTEND / DPI AUTO-SCALE / MIRROR work — each
//!   computes a layout from the draft and applies it immediately.
//! - Profiles ride `outputs save|load|rm`; resolution presets ride
//!   `outputs preset-save|preset-rm`.
//! - Interface scale and per-display bar visibility are NOT part of the
//!   output draft: they live-patch through the daemon
//!   (`settings.patch` with `displays.ui_scale.<name>` /
//!   `displays.bar.<name>`), exactly like QML `Settings.patch`.
//! - Night light rides the daemon `nightlight` topic: snapshot on open
//!   (`subscribe nightlight` first frame), edits via
//!   `daemon_call("nightlight.set", …)`.
//! - Capability gating (`outputMirror` / `outputHdr` / `nightLight`)
//!   comes from the `settings` snapshot frame's `caps` map. QML hides a
//!   gated row when the cap is absent; here an *absent* cap (no daemon
//!   frame) leaves the row visible so the controls stay reachable in
//!   this slice, while an explicit `false` hides it. Documented deviation.
//!
//! Slice deviations from the QML page:
//! - Per-output tiling is a read-only status line
//!   (`redku-output-tiling get`, std Command); link writes stay in QML.
//! - Position fields apply on SET / nudge buttons, never mid-render,
//!   so typing is never fought by a re-render.

use std::collections::HashMap;
use std::process::Command;

use gpui::{
    div, prelude::*, px, rgba, Bounds, Context, Entity, FontWeight, Pixels, Render, ScrollHandle,
    Window,
};
use serde_json::{json, Value};

use crate::backend;
use crate::text_field::TextField;
use redku_i18n::t;

// Palette shared with main.rs.
const BG: u32 = 0x1a1d24ff;
const PANEL: u32 = 0x21252fff;
const BORDER: u32 = 0x2a2e3aff;
const BORDER_STRONG: u32 = 0x3b4252ff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const DIM: u32 = 0x9aa5ceff;
const FAINT: u32 = 0x565f89ff;
const ON_ACCENT: u32 = 0x10131aff;
const ERR: u32 = 0xe06c75ff;

/// JS-style number text: integers without `.0`, ladder values at 4 dp.
fn fmt_trim(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        return format!("{}", value as i64);
    }
    let text = format!("{value:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn make_field(
    cx: &mut Context<DisplaysPage>,
    initial: &str,
    placeholder: &str,
) -> Entity<TextField> {
    let initial = initial.to_string();
    let placeholder = placeholder.to_string();
    cx.new(move |cx| {
        let mut field = TextField::new(cx, &placeholder);
        field.text = initial;
        field
    })
}

fn set_field_text(field: &Entity<TextField>, cx: &mut Context<DisplaysPage>, text: &str) {
    let text = text.to_string();
    field.update(cx, |tf, _cx| tf.text = text);
}

// ---------------------------------------------------------------------------
// Monitor model (mirrors DisplaysPage.qml clone/specsAll)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Monitor {
    name: String,
    modes: Vec<String>,
    width: i64,
    height: i64,
    refresh: f64,
    physical_width: f64,
    mode: String,
    scale: f64,
    x: i64,
    y: i64,
    transform: i64,
    vrr: bool,
    mirror: String,
    color_mode: String,
    sdr_brightness: f64,
    disabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct ParsedMode {
    key: String,
    label: String,
    w: i64,
    h: i64,
    rate: f64,
}

fn parse_mode(s: &str) -> Option<ParsedMode> {
    let (dims, rate) = s.split_once('@')?;
    let (w, h) = dims.split_once('x')?;
    let w: i64 = w.trim().parse().ok()?;
    let h: i64 = h.trim().parse().ok()?;
    let rate: f64 = rate.trim().parse().ok()?;
    Some(ParsedMode {
        key: format!("{w}x{h}@{}", fmt_trim(rate)),
        label: format!("{w} × {h}  ·  {} Hz", rate.round() as i64),
        w,
        h,
        rate,
    })
}

fn mode_options(mon: &Monitor) -> Vec<ParsedMode> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<ParsedMode> = Vec::new();
    for raw in &mon.modes {
        let Some(p) = parse_mode(raw) else { continue };
        if seen.insert(p.key.clone()) {
            out.push(p);
        }
    }
    out.sort_by(|a, b| {
        (b.w * b.h).cmp(&(a.w * a.h)).then_with(|| {
            b.rate
                .partial_cmp(&a.rate)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    out
}

fn pick_current_mode(mon: &Monitor) -> String {
    let opts = mode_options(mon);
    for o in &opts {
        if o.w == mon.width && o.h == mon.height && (o.rate - mon.refresh).abs().round() == 0.0 {
            return o.key.clone();
        }
    }
    for o in &opts {
        if o.w == mon.width && o.h == mon.height {
            return o.key.clone();
        }
    }
    format!("{}x{}@{}", mon.width, mon.height, fmt_trim(mon.refresh))
}

fn monitor_from_value(v: &Value) -> Option<Monitor> {
    let name = v.get("name").and_then(|x| x.as_str())?.to_string();
    let modes: Vec<String> = v
        .get("modes")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut mon = Monitor {
        name,
        modes,
        width: v.get("width").and_then(|x| x.as_i64()).unwrap_or(0),
        height: v.get("height").and_then(|x| x.as_i64()).unwrap_or(0),
        refresh: v.get("refresh").and_then(|x| x.as_f64()).unwrap_or(0.0),
        physical_width: v
            .get("physicalWidth")
            .and_then(|x| x.as_f64())
            .unwrap_or(0.0),
        mode: String::new(),
        scale: v.get("scale").and_then(|x| x.as_f64()).unwrap_or(1.0),
        x: v.get("x").and_then(|x| x.as_i64()).unwrap_or(0),
        y: v.get("y").and_then(|x| x.as_i64()).unwrap_or(0),
        transform: v.get("transform").and_then(|x| x.as_i64()).unwrap_or(0),
        vrr: v.get("vrr").and_then(|x| x.as_bool()).unwrap_or(false),
        mirror: v
            .get("mirror")
            .and_then(|x| x.as_str())
            .filter(|m| !m.is_empty() && *m != "none")
            .unwrap_or_default()
            .to_string(),
        color_mode: v
            .get("colorMode")
            .and_then(|x| x.as_str())
            .filter(|m| !m.is_empty())
            .unwrap_or("srgb")
            .to_string(),
        sdr_brightness: v
            .get("sdrBrightness")
            .and_then(|x| x.as_f64())
            .filter(|n| *n > 0.0)
            .unwrap_or(1.0),
        disabled: v.get("disabled").and_then(|x| x.as_bool()).unwrap_or(false),
    };
    mon.mode = v
        .get("mode")
        .and_then(|x| x.as_str())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| pick_current_mode(&mon));
    Some(mon)
}

fn specs_all(draft: &[Monitor]) -> Vec<Value> {
    draft
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "enabled": !m.disabled,
                "mode": m.mode,
                "scale": m.scale,
                "x": m.x,
                "y": m.y,
                "transform": m.transform,
                "vrr": m.vrr,
                "mirror": m.mirror,
                "colorMode": m.color_mode,
                "sdrBrightness": m.sdr_brightness,
            })
        })
        .collect()
}

fn specs_json(draft: &[Monitor]) -> String {
    serde_json::to_string(&specs_all(draft)).unwrap_or_else(|_| "[]".to_string())
}

/// Whole-logical-pixel scales for a mode (QML computeLadder).
fn compute_ladder(w: i64, h: i64, rotated: bool) -> Vec<f64> {
    let (lw, lh) = if rotated { (h, w) } else { (w, h) };
    let mut out = Vec::new();
    for k in 30i64..=720 {
        if (w * 120) % k != 0 || (h * 120) % k != 0 {
            continue;
        }
        let s = (k as f64 / 120.0 * 10000.0).round() / 10000.0;
        if (1.0..=3.0).contains(&s) && (lw as f64 / s) >= 640.0 && (lh as f64 / s) >= 360.0 {
            out.push(s);
        }
    }
    if out.is_empty() {
        vec![1.0]
    } else {
        out
    }
}

fn scale_ladder(mon: &Monitor) -> Vec<f64> {
    compute_ladder(mon.width, mon.height, mon.transform & 1 == 1)
}

fn nearest_idx(ladder: &[f64], value: f64) -> usize {
    let mut best = 0usize;
    let mut bd = f64::INFINITY;
    for (i, v) in ladder.iter().enumerate() {
        let d = (v - value).abs();
        if d < bd {
            bd = d;
            best = i;
        }
    }
    best
}

fn foot_w(mon: &Monitor) -> i64 {
    let lw = (mon.width as f64 / mon.scale).round() as i64;
    let lh = (mon.height as f64 / mon.scale).round() as i64;
    if mon.transform & 1 == 1 {
        lh
    } else {
        lw
    }
}

fn foot_h(mon: &Monitor) -> i64 {
    let lw = (mon.width as f64 / mon.scale).round() as i64;
    let lh = (mon.height as f64 / mon.scale).round() as i64;
    if mon.transform & 1 == 1 {
        lw
    } else {
        lh
    }
}

fn has_custom_mode(draft: &[Monitor]) -> bool {
    draft.iter().any(|m| {
        if m.disabled || parse_mode(&m.mode).is_none() {
            return false;
        }
        !mode_options(m).iter().any(|o| o.key == m.mode)
    })
}

fn dpi_scale(mon: &Monitor) -> f64 {
    let mut target = 1.0f64;
    if mon.physical_width > 0.0 && mon.width > 0 {
        let dpi = mon.width as f64 * 25.4 / mon.physical_width;
        target = if !(40.0..=700.0).contains(&dpi) || dpi <= 120.0 {
            1.0
        } else if dpi <= 150.0 {
            1.25
        } else if dpi <= 230.0 {
            1.5
        } else if dpi <= 290.0 {
            1.75
        } else {
            2.0
        };
    }
    let ladder = scale_ladder(mon);
    ladder[nearest_idx(&ladder, target)]
}

// --- arrange geometry (port of pages/lib/arrange.js) -----------------------

#[derive(Debug, Clone)]
struct ViewMon {
    name: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    disabled: bool,
}

fn mons_view(draft: &[Monitor]) -> Vec<ViewMon> {
    draft
        .iter()
        .map(|m| ViewMon {
            name: m.name.clone(),
            x: m.x,
            y: m.y,
            w: foot_w(m),
            h: foot_h(m),
            disabled: m.disabled,
        })
        .collect()
}

fn apply_view(draft: &mut [Monitor], view: &[ViewMon]) {
    for mon in draft.iter_mut() {
        if let Some(v) = view.iter().find(|v| v.name == mon.name) {
            mon.x = v.x;
            mon.y = v.y;
        }
    }
}

fn touches_any(mons: &[ViewMon], i: usize) -> bool {
    let m = &mons[i];
    let (mx2, my2) = (m.x + m.w, m.y + m.h);
    let mut lone = true;
    for (j, o) in mons.iter().enumerate() {
        if j == i || o.disabled {
            continue;
        }
        lone = false;
        let (ox2, oy2) = (o.x + o.w, o.y + o.h);
        let h_touch = (mx2 == o.x || ox2 == m.x) && (my2.min(oy2) - m.y.max(o.y)) > 0;
        let v_touch = (my2 == o.y || oy2 == m.y) && (mx2.min(ox2) - m.x.max(o.x)) > 0;
        if h_touch || v_touch {
            return true;
        }
    }
    lone
}

fn attach_flush(mons: &mut [ViewMon], i: usize) {
    let (mcx, mcy, mw, mh, mx, my) = {
        let m = &mons[i];
        (
            m.x as f64 + m.w as f64 / 2.0,
            m.y as f64 + m.h as f64 / 2.0,
            m.w,
            m.h,
            m.x,
            m.y,
        )
    };
    let mut best: Option<usize> = None;
    let mut bd = f64::INFINITY;
    for (j, o) in mons.iter().enumerate() {
        if j == i || o.disabled {
            continue;
        }
        let d = (o.x as f64 + o.w as f64 / 2.0 - mcx).powi(2)
            + (o.y as f64 + o.h as f64 / 2.0 - mcy).powi(2);
        if d < bd {
            bd = d;
            best = Some(j);
        }
    }
    let Some(best) = best else { return };
    let n = mons[best].clone();
    let (dx, dy) = (
        mcx - (n.x as f64 + n.w as f64 / 2.0),
        mcy - (n.y as f64 + n.h as f64 / 2.0),
    );
    let m = &mut mons[i];
    if dx.abs() >= dy.abs() {
        m.x = if dx >= 0.0 { n.x + n.w } else { n.x - mw };
        let ovy = ((mh.min(n.h) as f64) * 0.25).max(1.0) as i64;
        m.y = (n.y - mh + ovy).max((n.y + n.h - ovy).min(my));
    } else {
        m.y = if dy >= 0.0 { n.y + n.h } else { n.y - mh };
        let ovx = ((mw.min(n.w) as f64) * 0.25).max(1.0) as i64;
        m.x = (n.x - mw + ovx).max((n.x + n.w - ovx).min(mx));
    }
}

fn tidy_gaps(view: &mut [ViewMon]) -> bool {
    let mut changed = false;
    for _ in 0..view.len() {
        let mut any = false;
        for i in 0..view.len() {
            if view[i].disabled {
                continue;
            }
            if !touches_any(view, i) {
                attach_flush(view, i);
                any = true;
                changed = true;
            }
        }
        if !any {
            break;
        }
    }
    changed
}

fn derive_main(view: &[ViewMon]) -> String {
    let mut exact = String::new();
    let (mut best, mut bx, mut by) = (String::new(), i64::MAX, i64::MAX);
    for m in view {
        if m.disabled {
            continue;
        }
        if m.x == 0 && m.y == 0 {
            exact = m.name.clone();
        }
        if m.x < bx || (m.x == bx && m.y < by) {
            bx = m.x;
            by = m.y;
            best = m.name.clone();
        }
    }
    if exact.is_empty() {
        best
    } else {
        exact
    }
}

fn rebase_to_main(view: &mut [ViewMon], main_name: &str) {
    let origin = view
        .iter()
        .find(|m| !m.disabled && m.name == main_name)
        .map(|m| (m.x, m.y));
    let (ox, oy) = match origin {
        Some(o) => o,
        None => {
            let enabled: Vec<&ViewMon> = view.iter().filter(|m| !m.disabled).collect();
            match enabled.iter().map(|m| m.x).min() {
                Some(v) => v,
                None => return,
            };
            (
                enabled.iter().map(|m| m.x).min().unwrap_or(0),
                enabled.iter().map(|m| m.y).min().unwrap_or(0),
            )
        }
    };
    for m in view.iter_mut() {
        m.x -= ox;
        m.y -= oy;
    }
}

/// Canvas fit (QML computeView): scale + offsets fitting the
/// ENABLED monitors' bounding box into 84% of the canvas, centred.
#[derive(Debug, Clone, Copy)]
struct Fit {
    k: f64,
    ox: f64,
    oy: f64,
}

fn compute_view(canvas_w: f64, canvas_h: f64, view: &[ViewMon]) -> Fit {
    let enabled: Vec<&ViewMon> = view.iter().filter(|m| !m.disabled).collect();
    if canvas_w <= 0.0 || canvas_h <= 0.0 || enabled.is_empty() {
        return Fit {
            k: 0.05,
            ox: 0.0,
            oy: 0.0,
        };
    }
    let min_x = enabled.iter().map(|m| m.x).min().unwrap_or(0);
    let min_y = enabled.iter().map(|m| m.y).min().unwrap_or(0);
    let max_x = enabled.iter().map(|m| m.x + m.w).max().unwrap_or(min_x + 1);
    let max_y = enabled.iter().map(|m| m.y + m.h).max().unwrap_or(min_y + 1);
    let bw = (max_x - min_x).max(1) as f64;
    let bh = (max_y - min_y).max(1) as f64;
    let mut k = (canvas_w * 0.84 / bw).min(canvas_h * 0.84 / bh);
    if !k.is_finite() || k <= 0.0 {
        k = 0.05;
    }
    Fit {
        k,
        ox: (canvas_w - bw * k) / 2.0 - min_x as f64 * k,
        oy: (canvas_h - bh * k) / 2.0 - min_y as f64 * k,
    }
}

fn nearest_snap(val: i64, candidates: &[i64], threshold: i64) -> i64 {
    let mut best = val;
    let mut best_dist = threshold;
    for cand in candidates {
        let dist = (val - cand).abs();
        if dist < best_dist {
            best_dist = dist;
            best = *cand;
        }
    }
    best
}

// --- night-light clock helpers (DisplaysPage.qml) --------------------------

fn hour_label(mins: i64) -> String {
    let h24 = (mins.div_euclid(60)).rem_euclid(24);
    let m = mins.rem_euclid(60);
    let mut h12 = h24 % 12;
    if h12 == 0 {
        h12 = 12;
    }
    format!("{h12}:{m:02}")
}

fn is_pm(mins: i64) -> bool {
    (mins.div_euclid(60)).rem_euclid(24) >= 12
}

fn parse_clock(text: &str) -> i64 {
    let t = text.trim().to_lowercase();
    let (num, meridiem) = if let Some(s) = t.strip_suffix("pm") {
        (s.trim(), Some(true))
    } else if let Some(s) = t.strip_suffix("am") {
        (s.trim(), Some(false))
    } else if let Some(s) = t.strip_suffix('p') {
        (s.trim(), Some(true))
    } else if let Some(s) = t.strip_suffix('a') {
        (s.trim(), Some(false))
    } else {
        (t.as_str(), None)
    };
    let (h_s, m_s) = match num.split_once(':') {
        Some((h, m)) => (h, Some(m)),
        None => (num, None),
    };
    let Ok(h) = h_s.trim().parse::<i64>() else {
        return -1;
    };
    let mm = match m_s {
        None => 0,
        Some(m) => match m.trim().parse::<i64>() {
            Ok(v) if (0..=59).contains(&v) => v,
            _ => return -1,
        },
    };
    let hour = match meridiem {
        Some(pm) => {
            if !(1..=12).contains(&h) {
                return -1;
            }
            h % 12 + if pm { 12 } else { 0 }
        }
        None => {
            if !(0..=23).contains(&h) {
                return -1;
            }
            h
        }
    };
    hour * 60 + mm
}

const SDR_LADDER: &[f64] = &[
    1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 1.8, 1.9, 2.0, 2.25, 2.5, 2.75, 3.0, 3.5, 4.0, 4.5,
    5.0, 5.5, 6.0,
];

fn tiling_status_text(success: bool, stdout: &str) -> String {
    if !success {
        return "Per-output tiling status unavailable (helper not found).".to_string();
    }
    match serde_json::from_str::<Value>(stdout.trim()) {
        Ok(doc) if doc.get("linked").and_then(|v| v.as_bool()) == Some(false) => {
            "Per-output tiling: unlinked (each output keeps its own layout). Change it in the QML Hub."
                .to_string()
        }
        Ok(_) => {
            "Per-output tiling: linked (outputs share one layout). Change it in the QML Hub."
                .to_string()
        }
        Err(_) => "Per-output tiling status unavailable.".to_string(),
    }
}

fn load_tiling_status() -> String {
    match Command::new("redku-output-tiling").arg("get").output() {
        Ok(out) => tiling_status_text(out.status.success(), &String::from_utf8_lossy(&out.stdout)),
        Err(_) => tiling_status_text(false, ""),
    }
}

// --- settings snapshot reads (caps / displays.*) ---------------------------

fn settings_nested<'a>(frame: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = frame;
    for part in path {
        cur = cur.get(*part)?;
    }
    Some(cur)
}

fn snapshot_ui_scale(frame: &Value, name: &str) -> f64 {
    if let Some(v) =
        settings_nested(frame, &["displays", "ui_scale", name]).and_then(|x| x.as_f64())
    {
        return v.clamp(0.5, 2.0);
    }
    if let Some(v) = frame
        .get(format!("displays.ui_scale.{name}"))
        .and_then(|x| x.as_f64())
    {
        return v.clamp(0.5, 2.0);
    }
    1.0
}

fn snapshot_bar_enabled(frame: &Value, name: &str) -> bool {
    if let Some(v) = settings_nested(frame, &["displays", "bar", name]) {
        return v.as_bool() != Some(false);
    }
    if let Some(v) = frame.get(format!("displays.bar.{name}")) {
        return v.as_bool() != Some(false);
    }
    true
}

fn patch_settings(path: &str, value: &Value) -> Result<Value, String> {
    backend::daemon_call(
        "settings.patch",
        Some(&json!({"path": path, "value": value})),
    )
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

/// Drag payload for a canvas tile (GPUI drag image).
#[derive(Clone)]
struct MonitorDrag {
    index: usize,
    name: String,
    position: gpui::Point<Pixels>,
}

impl MonitorDrag {
    fn with_position(mut self, position: gpui::Point<Pixels>) -> Self {
        self.position = position;
        self
    }
}

impl Render for MonitorDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.position.x - px(45.))
            .pt(self.position.y - px(16.))
            .child(
                div()
                    .w(px(90.))
                    .py_1()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(ACCENT))
                    .text_color(rgba(TEXT))
                    .text_center()
                    .text_size(px(12.))
                    .child(self.name.clone()),
            )
    }
}

/// Records the canvas's painted bounds each frame (page_gpu pattern).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickKind {
    Mode,
    Mirror,
    Custom,
}

pub struct DisplaysPage {
    scroll: ScrollHandle,
    pick_scroll: ScrollHandle,
    draft: Vec<Monitor>,
    committed: String,
    selected: usize,
    main_name: String,
    profiles: Vec<Value>,
    presets: Vec<Value>,
    listed: bool,
    list_failed: bool,
    feedback: String,
    expanded_pick: Option<PickKind>,
    caps: Value,
    settings_frame: Value,
    ui_scale_live: HashMap<String, i64>,
    bar_live: HashMap<String, bool>,
    x_field: Entity<TextField>,
    y_field: Entity<TextField>,
    custom_w_field: Entity<TextField>,
    custom_h_field: Entity<TextField>,
    custom_hz_field: Entity<TextField>,
    profile_field: Entity<TextField>,
    preset_field: Entity<TextField>,
    night_start_field: Entity<TextField>,
    night_stop_field: Entity<TextField>,
    night_on: bool,
    night_temp: i64,
    night_schedule: String,
    night_margin: i64,
    night_start: i64,
    night_stop: i64,
    tiling_status: String,
    canvas_bounds: std::rc::Rc<std::cell::RefCell<Option<Bounds<Pixels>>>>,
    drag_live: Option<(usize, i64, i64)>,
    drag_fit: Option<Fit>,
    grab_offset: (f32, f32),
    revert_baseline: String,
    revert_deadline: Option<std::time::Instant>,
}

type SegmentedHandler<E> = std::rc::Rc<dyn Fn(&mut E, &mut Context<E>, String)>;

impl DisplaysPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut page = DisplaysPage {
            scroll: ScrollHandle::new(),
            pick_scroll: ScrollHandle::new(),
            draft: Vec::new(),
            committed: "[]".to_string(),
            selected: 0,
            main_name: String::new(),
            profiles: Vec::new(),
            presets: Vec::new(),
            listed: false,
            list_failed: false,
            feedback: String::new(),
            expanded_pick: None,
            caps: json!({}),
            settings_frame: json!({}),
            ui_scale_live: HashMap::new(),
            bar_live: HashMap::new(),
            x_field: make_field(cx, t("0"), "0"),
            y_field: make_field(cx, t("0"), "0"),
            custom_w_field: make_field(cx, t(""), "Width"),
            custom_h_field: make_field(cx, t(""), "Height"),
            custom_hz_field: make_field(cx, t(""), "Hz"),
            profile_field: make_field(cx, t(""), "Profile name…"),
            preset_field: make_field(cx, t(""), "Preset name…"),
            night_start_field: make_field(cx, t(""), "e.g. 22:00"),
            night_stop_field: make_field(cx, t(""), "e.g. 7:00"),
            night_on: false,
            night_temp: 4000,
            night_schedule: "off".to_string(),
            night_margin: 60,
            night_start: 22 * 60,
            night_stop: 7 * 60,
            tiling_status: load_tiling_status(),
            canvas_bounds: std::rc::Rc::new(std::cell::RefCell::new(None)),
            drag_live: None,
            drag_fit: None,
            grab_offset: (0.0, 0.0),
            revert_baseline: String::new(),
            revert_deadline: None,
        };
        // Keep-or-revert countdown (QML revertTimer): ticking at
        // 4 Hz while armed; expiry re-applies the baseline.
        crate::live::poll_ticks_gated(
            cx,
            std::time::Duration::from_millis(250),
            "displays",
            |this, cx| {
                if let Some(until) = this.revert_deadline {
                    if std::time::Instant::now() >= until {
                        this.revert_now(cx);
                    } else {
                        cx.notify();
                    }
                }
            },
        );
        page.load_settings_snapshot();
        page.load_outputs();
        page.load_profiles();
        page.load_presets();
        page.load_night();
        page.sync_selection_fields(cx);
        page
    }

    // --- loading -----------------------------------------------------------

    fn load_settings_snapshot(&mut self) {
        if let Ok(frame) = backend::daemon_subscribe_snapshot("settings") {
            self.caps = frame.get("caps").cloned().unwrap_or_else(|| json!({}));
            self.settings_frame = frame;
        }
    }

    fn supports(&self, cap: &str) -> bool {
        // Explicit false hides the row (QML); absent cap keeps it (see doc).
        self.caps.get(cap).and_then(|v| v.as_bool()) != Some(false)
    }

    fn load_outputs(&mut self) {
        let selected_name = self
            .draft
            .get(self.selected)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        match backend::run_json(&["outputs"]) {
            Ok(Value::Array(arr)) => {
                let mut draft: Vec<Monitor> = arr.iter().filter_map(monitor_from_value).collect();
                let mut view = mons_view(&draft);
                self.main_name = derive_main(&view);
                // Committed is the live baseline BEFORE tidying (QML), so
                // the proposed tidy reads as pending changes.
                self.committed = specs_json(&draft);
                if tidy_gaps(&mut view) {
                    apply_view(&mut draft, &view);
                    let mut view2 = mons_view(&draft);
                    rebase_to_main(&mut view2, &self.main_name.clone());
                    apply_view(&mut draft, &view2);
                }
                self.draft = draft;
                if let Some(idx) = self
                    .draft
                    .iter()
                    .position(|m| m.name == selected_name && !selected_name.is_empty())
                {
                    self.selected = idx;
                } else if self.selected >= self.draft.len() {
                    self.selected = 0;
                }
                self.list_failed = false;
                self.listed = true;
            }
            Ok(_) => {
                self.list_failed = true;
                self.listed = true;
            }
            Err(err) => {
                self.list_failed = true;
                self.listed = true;
                self.feedback = format!("Display enumeration failed: {err}");
            }
        }
    }

    fn load_profiles(&mut self) {
        if let Ok(Value::Array(arr)) = backend::run_json(&["outputs", "profiles"]) {
            self.profiles = arr;
        }
    }

    fn load_presets(&mut self) {
        if let Ok(Value::Array(arr)) = backend::run_json(&["outputs", "presets"]) {
            self.presets = arr;
        }
    }

    fn load_night(&mut self) {
        if let Ok(f) = backend::daemon_subscribe_snapshot("nightlight") {
            self.apply_night_frame(&f);
        }
    }

    fn apply_night_frame(&mut self, f: &Value) {
        if !f.is_object() {
            return;
        }
        self.night_on = f.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
        if let Some(t) = f.get("temperature").and_then(|v| v.as_f64()) {
            if t > 0.0 {
                self.night_temp = t as i64;
            }
        }
        if let Some(s) = f.get("schedule").and_then(|v| v.as_str()) {
            if ["off", "sun", "clock"].contains(&s) {
                self.night_schedule = s.to_string();
            }
        }
        if let Some(m) = f.get("marginMin").and_then(|v| v.as_i64()) {
            if m >= 0 {
                self.night_margin = m;
            }
        }
        if let Some(s) = f.get("startAt").and_then(|v| v.as_i64()) {
            if (0..1440).contains(&s) {
                self.night_start = s;
            }
        }
        if let Some(s) = f.get("stopAt").and_then(|v| v.as_i64()) {
            if (0..1440).contains(&s) {
                self.night_stop = s;
            }
        }
    }

    fn reload_all(&mut self, cx: &mut Context<Self>) {
        self.load_outputs();
        self.load_profiles();
        self.load_presets();
        self.sync_selection_fields(cx);
        cx.notify();
    }

    // --- derived state -----------------------------------------------------

    fn sel(&self) -> Option<&Monitor> {
        self.draft.get(self.selected)
    }

    fn dirty(&self) -> bool {
        !self.draft.is_empty() && specs_json(&self.draft) != self.committed
    }

    fn ui_scale_pct(&self, name: &str) -> i64 {
        if let Some(p) = self.ui_scale_live.get(name) {
            return (*p).clamp(50, 200);
        }
        (snapshot_ui_scale(&self.settings_frame, name) * 100.0).round() as i64
    }

    fn set_ui_scale(&mut self, name: &str, pct: i64, cx: &mut Context<Self>) {
        if name.is_empty() {
            return;
        }
        let pct = pct.clamp(50, 200);
        self.ui_scale_live.insert(name.to_string(), pct);
        let path = format!("displays.ui_scale.{name}");
        if let Err(err) = patch_settings(&path, &json!(pct as f64 / 100.0)) {
            self.feedback = err;
        }
        cx.notify();
    }

    fn bar_enabled(&self, name: &str) -> bool {
        if let Some(v) = self.bar_live.get(name) {
            return *v;
        }
        snapshot_bar_enabled(&self.settings_frame, name)
    }

    fn set_bar(&mut self, name: &str, enabled: bool, cx: &mut Context<Self>) {
        if name.is_empty() {
            return;
        }
        self.bar_live.insert(name.to_string(), enabled);
        let path = format!("displays.bar.{name}");
        if let Err(err) = patch_settings(&path, &json!(enabled)) {
            self.feedback = err;
        }
        cx.notify();
    }

    fn mode_label(&self, mon: &Monitor) -> String {
        if let Some(p) = self.presets.iter().find(|p| {
            p.get("mode").and_then(|v| v.as_str()) == Some(mon.mode.as_str())
                && (p.get("scale").and_then(|v| v.as_f64()).unwrap_or(-1.0) - mon.scale).abs()
                    < 0.0001
        }) {
            let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let mode = p.get("mode").and_then(|v| v.as_str()).unwrap_or("");
            let scale = p.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
            return format!(
                "{name}  ·  {}  ·  {}×",
                mode.replace('@', "  ·  "),
                fmt_trim(scale)
            );
        }
        mode_options(mon)
            .iter()
            .find(|o| o.key == mon.mode)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| mon.mode.clone())
    }

    fn mirror_options(&self) -> Vec<(String, String)> {
        let mut out = vec![(String::new(), "None".to_string())];
        for (i, m) in self.draft.iter().enumerate() {
            if i == self.selected || m.disabled {
                continue;
            }
            out.push((m.name.clone(), m.name.clone()));
        }
        out
    }

    // --- field sync --------------------------------------------------------

    fn sync_selection_fields(&mut self, cx: &mut Context<Self>) {
        if let Some(mon) = self.sel().cloned() {
            set_field_text(&self.x_field, cx, &mon.x.to_string());
            set_field_text(&self.y_field, cx, &mon.y.to_string());
            set_field_text(&self.custom_w_field, cx, &mon.width.to_string());
            set_field_text(&self.custom_h_field, cx, &mon.height.to_string());
            set_field_text(
                &self.custom_hz_field,
                cx,
                &(mon.refresh.round() as i64).to_string(),
            );
        }
        set_field_text(&self.night_start_field, cx, &hour_label(self.night_start));
        set_field_text(&self.night_stop_field, cx, &hour_label(self.night_stop));
    }

    fn select_monitor(&mut self, idx: usize, cx: &mut Context<Self>) {
        if idx < self.draft.len() {
            self.selected = idx;
            self.expanded_pick = None;
            self.sync_selection_fields(cx);
            cx.notify();
        }
    }

    // --- draft mutations ---------------------------------------------------

    fn set_mode(&mut self, idx: usize, key: &str) {
        let Some(p) = parse_mode(key) else { return };
        let Some(mon) = self.draft.get_mut(idx) else {
            return;
        };
        mon.mode = key.to_string();
        mon.width = p.w;
        mon.height = p.h;
        mon.refresh = p.rate;
        let ladder = scale_ladder(mon);
        let cur = mon.scale;
        mon.scale = ladder[nearest_idx(&ladder, cur)];
    }

    fn set_custom_mode(&mut self, idx: usize, w: i64, h: i64, hz: i64) -> bool {
        if !(320..=16384).contains(&w) || !(200..=16384).contains(&h) || !(20..=480).contains(&hz) {
            return false;
        }
        let Some(mon) = self.draft.get_mut(idx) else {
            return false;
        };
        mon.mode = format!("{w}x{h}@{hz}");
        mon.width = w;
        mon.height = h;
        mon.refresh = hz as f64;
        let ladder = scale_ladder(mon);
        let cur = mon.scale;
        mon.scale = ladder[nearest_idx(&ladder, cur)];
        true
    }

    fn apply_preset(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(p) = self
            .presets
            .iter()
            .find(|p| p.get("name").and_then(|v| v.as_str()) == Some(name))
            .cloned()
        else {
            return;
        };
        let mode = p
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let scale = p.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
        self.set_mode(self.selected, &mode);
        if let Some(mon) = self.draft.get_mut(self.selected) {
            let ladder = scale_ladder(mon);
            mon.scale = ladder[nearest_idx(&ladder, scale)];
        }
        self.sync_selection_fields(cx);
        cx.notify();
    }

    fn normalize_view(&mut self) {
        let mut view = mons_view(&self.draft);
        let main = self.main_name.clone();
        rebase_to_main(&mut view, &main);
        apply_view(&mut self.draft, &view);
    }

    fn tidy_view(&mut self) -> bool {
        let mut view = mons_view(&self.draft);
        let changed = tidy_gaps(&mut view);
        if changed {
            apply_view(&mut self.draft, &view);
            self.normalize_view();
        }
        changed
    }

    fn set_main(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(mon) = self.draft.get(idx) else {
            return;
        };
        if mon.disabled {
            return;
        }
        self.main_name = mon.name.clone();
        self.normalize_view();
        self.sync_selection_fields(cx);
        cx.notify();
    }

    // --- apply / revert ----------------------------------------------------

    fn apply_layout(&mut self, cx: &mut Context<Self>) {
        if self.draft.is_empty() {
            return;
        }
        let prev = self.committed.clone();
        let next = specs_json(&self.draft);
        match backend::run(&["outputs", "apply", &next]) {
            Ok(_) => {
                self.committed = next;
                self.feedback = "Layout applied to your displays.".to_string();
                if has_custom_mode(&self.draft) {
                    self.revert_baseline = prev;
                    self.revert_deadline =
                        Some(std::time::Instant::now() + std::time::Duration::from_secs(15));
                }
                // Read back what the compositor actually accepted (QML
                // reloads after a beat; here we reload right away).
                self.load_outputs();
                self.sync_selection_fields(cx);
            }
            Err(err) => {
                self.feedback = format!("Apply failed: {err}");
            }
        }
        cx.notify();
    }

    fn keep_changes(&mut self, cx: &mut Context<Self>) {
        self.revert_baseline.clear();
        self.revert_deadline = None;
        cx.notify();
    }

    fn revert_now(&mut self, cx: &mut Context<Self>) {
        if self.revert_baseline.is_empty() {
            return;
        }
        let baseline = self.revert_baseline.clone();
        match backend::run(&["outputs", "apply", &baseline]) {
            Ok(_) => {
                self.committed = baseline;
                self.revert_baseline.clear();
                self.revert_deadline = None;
                self.feedback = "Reverted to the previous layout.".to_string();
                self.load_outputs();
                self.sync_selection_fields(cx);
            }
            Err(err) => self.feedback = format!("Revert failed: {err}"),
        }
        cx.notify();
    }

    fn quick_extend(&mut self, cx: &mut Context<Self>) {
        let mut order: Vec<usize> = (0..self.draft.len()).collect();
        order.sort_by_key(|&i| self.draft[i].x);
        let mut x = 0i64;
        for i in order {
            let mon = &mut self.draft[i];
            mon.mirror = String::new();
            if mon.disabled {
                continue;
            }
            mon.x = x;
            mon.y = 0;
            x += foot_w(mon);
        }
        self.main_name = derive_main(&mons_view(&self.draft));
        self.apply_layout(cx);
    }

    fn quick_dpi_autoscale(&mut self, cx: &mut Context<Self>) {
        for mon in self.draft.iter_mut() {
            if mon.disabled {
                continue;
            }
            mon.scale = dpi_scale(mon);
        }
        self.tidy_view();
        self.apply_layout(cx);
    }

    fn quick_mirror_all(&mut self, cx: &mut Context<Self>) {
        let mut src = self.main_name.clone();
        if src.is_empty() {
            src = self
                .draft
                .iter()
                .find(|m| !m.disabled)
                .map(|m| m.name.clone())
                .unwrap_or_default();
        }
        if src.is_empty() {
            return;
        }
        for mon in self.draft.iter_mut() {
            if mon.disabled {
                continue;
            }
            mon.mirror = if mon.name == src {
                String::new()
            } else {
                src.clone()
            };
        }
        self.apply_layout(cx);
    }

    // --- profiles & presets ------------------------------------------------

    fn save_profile(&mut self, cx: &mut Context<Self>) {
        let name = self.profile_field.read(cx).text.trim().to_string();
        if name.is_empty() {
            self.feedback = "Type a profile name first.".to_string();
            cx.notify();
            return;
        }
        let specs = specs_json(&self.draft);
        match backend::run(&["outputs", "save", &name, &specs]) {
            Ok(_) => {
                // QML sets committed on profile save (the saved layout
                // becomes the baseline, hiding the dirty flag).
                self.committed = specs.clone();
                self.feedback = format!("Saved profile '{name}'.");
                set_field_text(&self.profile_field, cx, "");
                self.load_profiles();
            }
            Err(err) => self.feedback = format!("Save profile failed: {err}"),
        }
        cx.notify();
    }

    fn load_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        match backend::run(&["outputs", "load", name]) {
            Ok(_) => {
                self.feedback = format!("Applied profile '{name}'.");
                self.reload_all(cx);
            }
            Err(err) => {
                self.feedback = format!("Load profile failed: {err}");
                cx.notify();
            }
        }
    }

    fn delete_profile(&mut self, name: &str, cx: &mut Context<Self>) {
        match backend::run(&["outputs", "rm", name]) {
            Ok(_) => {
                self.feedback = format!("Removed profile '{name}'.");
                self.load_profiles();
            }
            Err(err) => self.feedback = format!("Remove profile failed: {err}"),
        }
        cx.notify();
    }

    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let name = self.preset_field.read(cx).text.trim().to_string();
        let Some(mon) = self.sel().cloned() else {
            self.feedback = "Select a display first.".to_string();
            cx.notify();
            return;
        };
        if name.is_empty() {
            self.feedback = "Type a preset name first.".to_string();
            cx.notify();
            return;
        }
        let scale = fmt_trim(mon.scale);
        match backend::run(&["outputs", "preset-save", &name, &mon.mode, &scale]) {
            Ok(_) => {
                self.feedback = format!("Saved preset '{name}'.");
                set_field_text(&self.preset_field, cx, "");
                self.load_presets();
            }
            Err(err) => self.feedback = format!("Save preset failed: {err}"),
        }
        cx.notify();
    }

    fn delete_preset(&mut self, name: &str, cx: &mut Context<Self>) {
        match backend::run(&["outputs", "preset-rm", name]) {
            Ok(_) => {
                self.feedback = format!("Removed preset '{name}'.");
                self.load_presets();
            }
            Err(err) => self.feedback = format!("Remove preset failed: {err}"),
        }
        cx.notify();
    }

    // --- position / custom fields ------------------------------------------

    fn apply_position_from_fields(&mut self, cx: &mut Context<Self>) {
        let x_text = self.x_field.read(cx).text.clone();
        let y_text = self.y_field.read(cx).text.clone();
        let x: Option<i64> = x_text.trim().parse().ok();
        let y: Option<i64> = y_text.trim().parse().ok();
        if let Some(mon) = self.draft.get_mut(self.selected) {
            if let Some(v) = x {
                mon.x = v;
            }
            if let Some(v) = y {
                mon.y = v;
            }
        }
        cx.notify();
    }

    fn nudge_position(&mut self, dx: i64, dy: i64, cx: &mut Context<Self>) {
        if let Some(mon) = self.draft.get_mut(self.selected) {
            mon.x += dx;
            mon.y += dy;
        }
        self.sync_selection_fields(cx);
        cx.notify();
    }

    fn apply_custom_from_fields(&mut self, cx: &mut Context<Self>) {
        let w: i64 = self
            .custom_w_field
            .read(cx)
            .text
            .trim()
            .parse()
            .unwrap_or(-1);
        let h: i64 = self
            .custom_h_field
            .read(cx)
            .text
            .trim()
            .parse()
            .unwrap_or(-1);
        let hz: i64 = self
            .custom_hz_field
            .read(cx)
            .text
            .trim()
            .parse()
            .unwrap_or(-1);
        if self.set_custom_mode(self.selected, w, h, hz) {
            self.feedback = "Custom resolution staged; press APPLY.".to_string();
            self.sync_selection_fields(cx);
        } else {
            self.feedback =
                "Custom resolution needs 320–16384 × 200–16384 at 20–480 Hz.".to_string();
        }
        cx.notify();
    }

    // --- night light --------------------------------------------------------

    fn send_night(&mut self, obj: Value, cx: &mut Context<Self>) {
        if let Err(err) = backend::daemon_call("nightlight.set", Some(&obj)) {
            self.feedback = err;
        }
        cx.notify();
    }

    fn set_night(&mut self, on: bool, cx: &mut Context<Self>) {
        self.night_on = on;
        let temp = self.night_temp;
        self.send_night(json!({"on": on, "temperature": temp}), cx);
    }

    fn set_night_temp(&mut self, temp: i64, cx: &mut Context<Self>) {
        self.night_temp = temp.clamp(1000, 6500);
        if self.night_on {
            let t = self.night_temp;
            self.send_night(json!({"on": true, "temperature": t}), cx);
        } else {
            cx.notify();
        }
    }

    fn set_night_sun(&mut self, sun: bool, cx: &mut Context<Self>) {
        self.night_schedule = if sun { "sun" } else { "off" }.to_string();
        let obj = json!({"schedule": self.night_schedule, "marginMin": self.night_margin});
        self.send_night(obj, cx);
    }

    fn set_night_clock(&mut self, on: bool, cx: &mut Context<Self>) {
        self.night_schedule = if on { "clock" } else { "off" }.to_string();
        let ends = (self.night_start, self.night_stop);
        let obj = json!({"schedule": self.night_schedule, "startAt": ends.0, "stopAt": ends.1});
        self.send_night(obj, cx);
    }

    fn set_night_start(&mut self, mins: i64, cx: &mut Context<Self>) {
        self.night_start = mins.rem_euclid(1440);
        let sched = self.night_schedule.clone();
        let v = self.night_start;
        self.send_night(json!({"schedule": sched, "startAt": v}), cx);
        set_field_text(&self.night_start_field, cx, &hour_label(self.night_start));
    }

    fn set_night_stop(&mut self, mins: i64, cx: &mut Context<Self>) {
        self.night_stop = mins.rem_euclid(1440);
        let sched = self.night_schedule.clone();
        let v = self.night_stop;
        self.send_night(json!({"schedule": sched, "stopAt": v}), cx);
        set_field_text(&self.night_stop_field, cx, &hour_label(self.night_stop));
    }

    // --- controls ------------------------------------------------------------

    fn action_button(
        cx: &mut Context<Self>,
        id: String,
        label: &str,
        primary: bool,
        handler: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .px_3()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .border_1()
            .border_color(rgba(if primary { ACCENT } else { BORDER_STRONG }))
            .bg(rgba(if primary { ACCENT } else { PANEL }))
            .text_size(px(12.))
            .font_weight(FontWeight::BOLD)
            .text_color(rgba(if primary { ON_ACCENT } else { TEXT }))
            .on_click(cx.listener(move |this, _ev, _w, cx| handler(this, cx)))
            .child(label.to_string())
            .into_any()
    }

    fn toggle_control(
        cx: &mut Context<Self>,
        id: String,
        on: bool,
        handler: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        let track = div()
            .id(id)
            .w(px(48.))
            .h(px(26.))
            .rounded_full()
            .cursor_pointer()
            .flex()
            .items_center()
            .px_1()
            .bg(rgba(if on { ACCENT } else { TRACK }))
            .border_1()
            .border_color(rgba(BORDER_STRONG))
            .on_click(cx.listener(move |this, _ev, _w, cx| handler(this, cx)));
        let track = if on {
            track.justify_end()
        } else {
            track.justify_start()
        };
        track
            .child(div().size(px(18.)).rounded_full().bg(rgba(0xffffffff)))
            .into_any()
    }

    fn stepper_control(
        cx: &mut Context<Self>,
        prefix: &str,
        shown: String,
        on_dec: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        on_inc: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::AnyElement {
        let dec_id = format!("{prefix}-dec");
        let inc_id = format!("{prefix}-inc");
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(Self::action_button(cx, dec_id, "−", false, on_dec))
            .child(
                div()
                    .w(px(84.))
                    .flex()
                    .justify_center()
                    .text_color(rgba(TEXT))
                    .font_family("monospace")
                    .child(shown),
            )
            .child(Self::action_button(cx, inc_id, "+", false, on_inc))
            .into_any()
    }

    fn segmented_control(
        cx: &mut Context<Self>,
        prefix: &str,
        options: &[(&str, &str)],
        current: &str,
        handler: impl Fn(&mut Self, &mut Context<Self>, String) + 'static,
    ) -> gpui::AnyElement {
        let handler: SegmentedHandler<Self> = std::rc::Rc::new(handler);
        let mut row = div().flex().flex_wrap().gap_1();
        for (i, (key, label)) in options.iter().enumerate() {
            let active = *key == current;
            let value = key.to_string();
            let handler = handler.clone();
            row = row.child(
                div()
                    .id(format!("{prefix}-{i}"))
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if active { ACCENT } else { BORDER }))
                    .bg(rgba(if active { ACCENT } else { PANEL }))
                    .text_color(rgba(if active { ON_ACCENT } else { DIM }))
                    .text_size(px(13.))
                    .on_click(
                        cx.listener(move |this, _ev, _w, cx| handler(this, cx, value.clone())),
                    )
                    .child(label.to_string()),
            );
        }
        row.into_any()
    }

    fn row_shell(
        label: &str,
        desc: &str,
        value: Option<String>,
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
                    .whitespace_normal()
                    .text_color(rgba(DIM))
                    .child(desc.to_string()),
            );
        }
        if let Some(value) = value {
            left = left.child(
                div()
                    .text_size(px(12.))
                    .font_family("monospace")
                    .text_color(rgba(DIM))
                    .child(value),
            );
        }
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgba(BORDER))
            .child(left)
            .child(control)
            .into_any()
    }

    fn section_card(title: &str, rows: Vec<gpui::AnyElement>) -> gpui::AnyElement {
        let mut card = div()
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(rgba(BORDER))
            .bg(rgba(PANEL))
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .pb_2()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(DIM))
                    .child(title.to_string()),
            );
        for row in rows {
            card = card.child(row);
        }
        card.into_any()
    }

    fn pick_bar(
        &self,
        cx: &mut Context<Self>,
        id: &str,
        shown: &str,
        kind: PickKind,
    ) -> gpui::AnyElement {
        let shown = shown.to_string();
        let id = id.to_string();
        div()
            .id(id)
            .w(px(280.))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_md()
            .cursor_pointer()
            .bg(rgba(BG))
            .border_1()
            .border_color(rgba(BORDER_STRONG))
            .text_color(rgba(TEXT))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                this.expanded_pick = if this.expanded_pick == Some(kind) {
                    None
                } else {
                    Some(kind)
                };
                cx.notify();
            }))
            .child(shown)
            .child(div().text_color(rgba(DIM)).child(t("▾")))
            .into_any()
    }

    fn custom_pick_row(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        div()
            .id("disp-mode-custom")
            .px_2()
            .py_1()
            .rounded_md()
            .cursor_pointer()
            .bg(rgba(BG))
            .text_color(rgba(TEXT))
            .on_click(cx.listener(move |this, _ev, _w, cx| {
                this.expanded_pick = Some(PickKind::Custom);
                cx.notify();
            }))
            .child(t("Custom…"))
            .into_any()
    }

    fn picker_list(&self, cx: &mut Context<Self>, kind: PickKind) -> gpui::AnyElement {
        let Some(mon) = self.sel().cloned() else {
            return div().into_any();
        };
        let mut list = div()
            .id(format!("disp-picklist-{}", kind as u8))
            .w_full()
            .h(px(220.))
            .overflow_y_scroll()
            .track_scroll(&self.pick_scroll)
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(rgba(BG))
            .border_1()
            .border_color(rgba(BORDER));
        match kind {
            PickKind::Mode => {
                for (i, p) in self.presets.iter().enumerate() {
                    let name = p
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let mode = p
                        .get("mode")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let scale = p.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
                    let label = format!(
                        "{name}  ·  {}  ·  {}×",
                        mode.replace('@', "  ·  "),
                        fmt_trim(scale)
                    );
                    let active = mode == mon.mode && (scale - mon.scale).abs() < 0.0001;
                    let click_name = name.clone();
                    list = list.child(
                        div()
                            .id(format!("disp-mode-preset-{i}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { BG }))
                            .text_color(rgba(if active { ON_ACCENT } else { TEXT }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.apply_preset(&click_name, cx);
                                this.expanded_pick = None;
                            }))
                            .child(label),
                    );
                }
                for (i, opt) in mode_options(&mon).iter().enumerate() {
                    let active = opt.key == mon.mode;
                    let key = opt.key.clone();
                    list = list.child(
                        div()
                            .id(format!("disp-mode-{i}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { BG }))
                            .text_color(rgba(if active { ON_ACCENT } else { TEXT }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                this.set_mode(this.selected, &key);
                                this.expanded_pick = None;
                                this.sync_selection_fields(cx);
                                cx.notify();
                            }))
                            .child(opt.label.clone()),
                    );
                }
                list = list.child(self.custom_pick_row(cx));
                if mon.modes.is_empty() && self.presets.is_empty() {
                    list = list.child(
                        div()
                            .text_color(rgba(DIM))
                            .child(t("No advertised modes; use Custom below.")),
                    );
                }
            }
            PickKind::Custom => {
                // The custom form renders in the overlay, not the list.
            }
            PickKind::Mirror => {
                for (i, (key, label)) in self.mirror_options().iter().enumerate() {
                    let active = *key == mon.mirror;
                    let click_key = key.clone();
                    list = list.child(
                        div()
                            .id(format!("disp-mirror-{i}"))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .cursor_pointer()
                            .bg(rgba(if active { ACCENT } else { BG }))
                            .text_color(rgba(if active { ON_ACCENT } else { TEXT }))
                            .on_click(cx.listener(move |this, _ev, _w, cx| {
                                if let Some(m) = this.draft.get_mut(this.selected) {
                                    m.mirror = click_key.clone();
                                }
                                this.expanded_pick = None;
                                cx.notify();
                            }))
                            .child(label.clone()),
                    );
                }
            }
        }
        list.into_any()
    }

    /// Modal picker overlay (QML's scrim picker): a dimmed scrim
    /// with a centered card; clicking the scrim closes.
    fn picker_overlay(&self, cx: &mut Context<Self>, kind: PickKind) -> gpui::AnyElement {
        let (title, body): (&str, gpui::AnyElement) = match kind {
            PickKind::Mode => ("Resolution", self.picker_list(cx, PickKind::Mode)),
            PickKind::Mirror => ("Mirror", self.picker_list(cx, PickKind::Mirror)),
            PickKind::Custom => {
                let form = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(92.)).child(self.custom_w_field.clone()))
                    .child(div().text_color(rgba(DIM)).child(t("×")))
                    .child(div().w(px(92.)).child(self.custom_h_field.clone()))
                    .child(div().w(px(72.)).child(self.custom_hz_field.clone()))
                    .child(div().text_color(rgba(DIM)).child(t("Hz")));
                let body = div().flex().flex_col().gap_3().child(form).child(
                    div()
                        .flex()
                        .gap_2()
                        .justify_end()
                        .child(Self::action_button(
                            cx,
                            "disp-custom-cancel".to_string(),
                            "CANCEL",
                            false,
                            |this, cx| {
                                this.expanded_pick = None;
                                cx.notify();
                            },
                        ))
                        .child(Self::action_button(
                            cx,
                            "disp-custom-add".to_string(),
                            "ADD CUSTOM",
                            true,
                            |this, cx| {
                                this.expanded_pick = None;
                                this.apply_custom_from_fields(cx);
                            },
                        )),
                );
                ("Custom resolution", body.into_any())
            }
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
                cx.listener(|this, _ev, _w, cx| {
                    this.expanded_pick = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .w(px(440.))
                    .max_h(px(560.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .rounded_md()
                    .bg(rgba(PANEL))
                    .border_1()
                    .border_color(rgba(BORDER_STRONG))
                    .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                        cx.stop_propagation()
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(ACCENT))
                            .child(title.to_string()),
                    )
                    .child(body),
            )
            .into_any()
    }

    // --- sections ------------------------------------------------------------

    /// QML endDrag: fine-snap the near edges (0 or neighbour
    /// edges, ~22 screen px), attach flush if stranded, then
    /// rebase onto the main display.
    fn end_drag(&mut self, index: usize, cx: &mut Context<Self>) {
        self.drag_live = None;
        self.drag_fit = None;
        let Some(mon) = self.draft.get(index).cloned() else {
            return;
        };
        let k = self
            .canvas_bounds
            .borrow()
            .map(|b| {
                let view = mons_view(&self.draft);
                compute_view(
                    f32::from(b.size.width) as f64,
                    f32::from(b.size.height) as f64,
                    &view,
                )
                .k
            })
            .unwrap_or(0.05);
        let threshold = (22.0 / k.max(0.0001)).max(8.0) as i64;
        let (mut xs, mut ys) = (vec![0], vec![0]);
        for (j, other) in self.draft.iter().enumerate() {
            if j == index || other.disabled {
                continue;
            }
            xs.push(other.x);
            xs.push(other.x + foot_w(other));
            xs.push(other.x - foot_w(&mon));
            ys.push(other.y);
            ys.push(other.y + foot_h(other));
            ys.push(other.y - foot_h(&mon));
        }
        if let Some(m) = self.draft.get_mut(index) {
            m.x = nearest_snap(m.x, &xs, threshold);
            m.y = nearest_snap(m.y, &ys, threshold);
        }
        let mut view = mons_view(&self.draft);
        if !touches_any(&view, index) {
            attach_flush(&mut view, index);
            apply_view(&mut self.draft, &view);
        }
        self.normalize_view();
        self.sync_selection_fields(cx);
        cx.notify();
    }

    fn current_fit(&self) -> Fit {
        if let Some(fit) = self.drag_fit {
            return fit;
        }
        let view = mons_view(&self.draft);
        let (cw, ch) = self
            .canvas_bounds
            .borrow()
            .map(|b| {
                (
                    f32::from(b.size.width) as f64,
                    f32::from(b.size.height) as f64,
                )
            })
            .unwrap_or((720.0, 240.0));
        compute_view(cw, ch, &view)
    }

    /// The drag-arrange canvas (QML's): enabled monitors as tiles
    /// fitted into the area; dragging reports logical positions
    /// into the draft live, drop fine-snaps via `end_drag`.
    fn render_canvas(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let fit = self.current_fit();
        let mut canvas = div()
            .id("disp-canvas")
            .relative()
            .w_full()
            .h(px(240.))
            .rounded_md()
            .border_1()
            .border_color(rgba(BORDER))
            .bg(rgba(BG))
            .on_drag_move(
                cx.listener(|this, event: &gpui::DragMoveEvent<MonitorDrag>, _w, cx| {
                    let drag = event.drag(cx);
                    let index = drag.index;
                    let Some(bounds) = *this.canvas_bounds.borrow() else {
                        return;
                    };
                    let fit = this.current_fit();
                    let rel_x = f32::from(event.event.position.x);
                    let rel_y = f32::from(event.event.position.y);
                    let logical_x = ((rel_x - f32::from(bounds.origin.x) - this.grab_offset.0)
                        / fit.k as f32
                        - fit.ox as f32 / fit.k as f32) as i64;
                    let logical_y = ((rel_y - f32::from(bounds.origin.y) - this.grab_offset.1)
                        / fit.k as f32
                        - fit.oy as f32 / fit.k as f32) as i64;
                    this.drag_live = Some((index, logical_x, logical_y));
                    cx.notify();
                }),
            )
            .on_drop(cx.listener(move |this, drag: &MonitorDrag, _w, cx| {
                if let Some((live_index, lx, ly)) = this.drag_live {
                    if live_index == drag.index {
                        if let Some(m) = this.draft.get_mut(drag.index) {
                            m.x = lx;
                            m.y = ly;
                        }
                    }
                }
                this.end_drag(drag.index, cx);
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _w, cx| {
                    if this.drag_live.is_some() {
                        this.draft_position_revert(cx);
                    }
                }),
            );

        for (i, mon) in self.draft.iter().enumerate() {
            let (lx, ly) = match self.drag_live {
                Some((di, dx, dy)) if di == i => (dx, dy),
                _ => (mon.x, mon.y),
            };
            let left = (lx as f64 * fit.k + fit.ox).max(0.0) as f32;
            let top = (ly as f64 * fit.k + fit.oy).max(0.0) as f32;
            let width = (foot_w(mon) as f64 * fit.k).max(36.0) as f32;
            let height = (foot_h(mon) as f64 * fit.k).max(28.0) as f32;
            let on = i == self.selected;
            let is_main = mon.name == self.main_name && !mon.disabled;
            let dims = if mon.disabled {
                "OFF".to_string()
            } else {
                format!("{}×{}", mon.width, mon.height)
            };
            let bounds_cell = self.canvas_bounds.clone();
            let mut tile = div()
                .id(format!("disp-tile-{i}"))
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .px_1()
                .rounded_md()
                .cursor_move()
                .border_1()
                .border_color(rgba(if on { ACCENT } else { BORDER }))
                .bg(rgba(if on { PANEL } else { BG }))
                .opacity(if mon.disabled { 0.5 } else { 1.0 });
            tile = tile
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _w, cx| {
                        this.select_monitor(i, cx);
                        let fit = this.current_fit();
                        this.drag_fit = Some(fit);
                        if let Some(bounds) = *bounds_cell.borrow() {
                            let tile_x = f32::from(bounds.origin.x) + left;
                            let tile_y = f32::from(bounds.origin.y) + top;
                            this.grab_offset = (
                                f32::from(event.position.x) - tile_x,
                                f32::from(event.position.y) - tile_y,
                            );
                        }
                    }),
                )
                .on_drag(
                    MonitorDrag {
                        index: i,
                        name: mon.name.clone(),
                        position: gpui::Point::default(),
                    },
                    |drag, position, _w, cx| cx.new(|_| drag.clone().with_position(position)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(12.))
                        .text_color(rgba(TEXT))
                        .child(mon.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .font_family("monospace")
                        .text_color(rgba(DIM))
                        .child(dims),
                );
            if !mon.mirror.is_empty() {
                tile = tile.child(
                    div()
                        .text_size(px(10.))
                        .font_family("monospace")
                        .text_color(rgba(FAINT))
                        .child(t("MIRROR")),
                );
            }
            if is_main {
                tile = tile.child(
                    div()
                        .absolute()
                        .left(px(4.))
                        .top(px(2.))
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgba(ACCENT))
                        .child(t("MAIN")),
                );
            }
            canvas = canvas.child(tile);
        }

        BoundsRecorder {
            inner: canvas,
            cell: self.canvas_bounds.clone(),
        }
        .into_any()
    }

    /// A drag released off-target (or cancelled): drop the live
    /// preview position without applying it.
    fn draft_position_revert(&mut self, cx: &mut Context<Self>) {
        self.drag_live = None;
        self.drag_fit = None;
        cx.notify();
    }
    fn render_arrangement(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        if self.draft.is_empty() {
            let msg = if !self.listed {
                "Detecting displays…".to_string()
            } else if self.list_failed {
                "Couldn't read your displays. The display backend looks out of date — run 'redku deploy' (or update the desktop) and retry."
                    .to_string()
            } else {
                "No displays detected.".to_string()
            };
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .px_4()
                    .py_4()
                    .child(div().whitespace_normal().text_color(rgba(DIM)).child(msg))
                    .child(Self::action_button(
                        cx,
                        "disp-retry".to_string(),
                        "RETRY",
                        false,
                        |this, cx| {
                            this.reload_all(cx);
                        },
                    ))
                    .into_any(),
            );
            return Self::section_card("ARRANGEMENT", rows);
        }

        let mut chips = div().flex().flex_wrap().gap_3().px_4().pb_3();
        for (i, mon) in self.draft.iter().enumerate() {
            let active = i == self.selected;
            let mut tags = String::new();
            if mon.name == self.main_name && !mon.disabled {
                tags.push_str("MAIN ");
            }
            if mon.disabled {
                tags.push_str("OFF ");
            }
            if !mon.mirror.is_empty() {
                tags.push_str(&format!("MIRROR→{} ", mon.mirror));
            }
            if !tags.is_empty() && !mon.mirror.is_empty() {
                // keep as-is; chip label below carries the detail
            }
            let label_suffix = if mon.disabled {
                "OFF".to_string()
            } else {
                format!("{}×{}", mon.width, mon.height)
            };
            chips = chips.child(
                div()
                    .id(format!("disp-chip-{i}"))
                    .w(px(168.))
                    .px_3()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgba(if active { ACCENT } else { BORDER }))
                    .bg(rgba(if active { PANEL } else { BG }))
                    .opacity(if mon.disabled { 0.55 } else { 1.0 })
                    .on_click(cx.listener(move |this, _ev, _w, cx| {
                        this.select_monitor(i, cx);
                    }))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(if active { TEXT } else { DIM }))
                            .child(mon.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_family("monospace")
                            .text_color(rgba(DIM))
                            .child(label_suffix),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(FAINT))
                            .child(format!(
                                "{tags}({},{}) · {}×",
                                mon.x,
                                mon.y,
                                fmt_trim(mon.scale)
                            )),
                    ),
            );
        }
        rows.push(self.render_canvas(cx));
        rows.push(chips.into_any());
        rows.push(
            div()
                .px_4()
                .pb_3()
                .text_size(px(12.))
                .whitespace_normal()
                .text_color(rgba(FAINT))
                .child(
                    "Select a display, then tune it below. There is no drag canvas in this \
                     slice: use POSITION fields or EXTEND, and TIDY pulls detached displays flush."
                        .to_string(),
                )
                .into_any(),
        );
        rows.push(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .px_4()
                .pb_4()
                .child(Self::action_button(
                    cx,
                    "disp-tidy".to_string(),
                    "TIDY GAPS",
                    false,
                    |this, cx| {
                        this.tidy_view();
                        this.sync_selection_fields(cx);
                        cx.notify();
                    },
                ))
                .into_any(),
        );
        Self::section_card("ARRANGEMENT", rows)
    }

    fn render_selected(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(mon) = self.sel().cloned() else {
            return div()
                .text_color(rgba(DIM))
                .child(t("Select a display to configure it."))
                .into_any();
        };
        let idx = self.selected;
        let name = mon.name.clone();
        let mut rows: Vec<gpui::AnyElement> = Vec::new();

        // MAIN DISPLAY
        let is_main = mon.name == self.main_name;
        let main_control: gpui::AnyElement = if is_main {
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(ACCENT))
                .child(t("MAIN"))
                .into_any()
        } else if mon.disabled {
            div().text_color(rgba(FAINT)).child(t("—")).into_any()
        } else {
            Self::action_button(
                cx,
                format!("disp-setmain-{idx}"),
                "SET AS MAIN",
                false,
                move |this, cx| this.set_main(idx, cx),
            )
        };
        rows.push(Self::row_shell(t("MAIN DISPLAY"), "", None, main_control));

        // ENABLED
        {
            let name_c = name.clone();
            rows.push(Self::row_shell(
                "ENABLED",
                "",
                None,
                Self::toggle_control(
                    cx,
                    format!("disp-enabled-{idx}"),
                    !mon.disabled,
                    move |this, cx| {
                        if let Some(m) = this.draft.get_mut(this.selected) {
                            m.disabled = !m.disabled;
                        }
                        let _ = &name_c;
                        cx.notify();
                    },
                ),
            ));
        }

        // RESOLUTION
        {
            let kind = PickKind::Mode;
            rows.push(Self::row_shell(
                "RESOLUTION",
                "",
                Some(self.mode_label(&mon)),
                self.pick_bar(
                    cx,
                    &format!("disp-modebar-{idx}"),
                    &self.mode_label(&mon),
                    kind,
                ),
            ));
            // Custom mode lives in the picker modal's Custom row
            // (QML opens the custom form from the same list).
        }

        // SCALE (compositor ladder)
        {
            let ladder = scale_ladder(&mon);
            let cur_idx = nearest_idx(&ladder, mon.scale);
            let shown = format!("{:.2}×", mon.scale);
            let ladder_dec = ladder.clone();
            let ladder_inc = ladder.clone();
            rows.push(Self::row_shell(
                "SCALE",
                "",
                Some(shown.clone()),
                Self::stepper_control(
                    cx,
                    &format!("disp-scale-{idx}"),
                    shown,
                    move |this, cx| {
                        if let Some(m) = this.draft.get_mut(this.selected) {
                            let l = scale_ladder(m);
                            let i = nearest_idx(&l, m.scale);
                            m.scale = l[i.saturating_sub(1)];
                            let _ = &ladder_dec;
                        }
                        cx.notify();
                    },
                    move |this, cx| {
                        if let Some(m) = this.draft.get_mut(this.selected) {
                            let l = scale_ladder(m);
                            let i = nearest_idx(&l, m.scale);
                            m.scale = l[(i + 1).min(l.len() - 1)];
                            let _ = &ladder_inc;
                        }
                        cx.notify();
                    },
                ),
            ));
            let _ = cur_idx;
        }

        // INTERFACE SCALE (live shell setting)
        {
            let pct = self.ui_scale_pct(&name);
            let name_dec = name.clone();
            let name_inc = name.clone();
            rows.push(Self::row_shell(
                "INTERFACE SCALE",
                "Shell chrome scale on this display (live, not part of Apply).",
                Some(format!("{pct}%")),
                Self::stepper_control(
                    cx,
                    &format!("disp-uiscale-{idx}"),
                    format!("{pct}%"),
                    move |this, cx| {
                        let cur = this.ui_scale_pct(&name_dec);
                        this.set_ui_scale(&name_dec, cur - 5, cx);
                    },
                    move |this, cx| {
                        let cur = this.ui_scale_pct(&name_inc);
                        this.set_ui_scale(&name_inc, cur + 5, cx);
                    },
                ),
            ));
        }

        // SHOW BAR (live)
        {
            let name_c = name.clone();
            let on = self.bar_enabled(&name);
            rows.push(Self::row_shell(
                "SHOW BAR",
                "Show the active Redku bar style on this display.",
                None,
                Self::toggle_control(cx, format!("disp-bar-{idx}"), on, move |this, cx| {
                    let cur = this.bar_enabled(&name_c);
                    this.set_bar(&name_c, !cur, cx);
                }),
            ));
        }

        // ROTATION
        rows.push(Self::row_shell(
            "ROTATION",
            "",
            None,
            Self::segmented_control(
                cx,
                &format!("disp-rot-{idx}"),
                &[("0", "0°"), ("1", "90°"), ("2", "180°"), ("3", "270°")],
                &mon.transform.to_string(),
                |this, cx, value| {
                    if let Some(m) = this.draft.get_mut(this.selected) {
                        m.transform = value.parse().unwrap_or(0);
                    }
                    cx.notify();
                },
            ),
        ));

        // ADAPTIVE SYNC
        rows.push(Self::row_shell(
            "ADAPTIVE SYNC",
            "",
            None,
            Self::toggle_control(cx, format!("disp-vrr-{idx}"), mon.vrr, |this, cx| {
                if let Some(m) = this.draft.get_mut(this.selected) {
                    m.vrr = !m.vrr;
                }
                cx.notify();
            }),
        ));

        // COLOUR + SDR (HDR-gated)
        if self.supports("outputHdr") {
            let cm = mon.color_mode.clone();
            rows.push(Self::row_shell(
                "COLOUR",
                "",
                None,
                Self::segmented_control(
                    cx,
                    &format!("disp-cm-{idx}"),
                    &[("srgb", "sRGB"), ("wide", "Wide"), ("hdr", "HDR")],
                    &cm,
                    |this, cx, value| {
                        if let Some(m) = this.draft.get_mut(this.selected) {
                            m.color_mode = value;
                        }
                        cx.notify();
                    },
                ),
            ));
            if mon.color_mode == "hdr" {
                let shown = format!("{:.1}×", mon.sdr_brightness);
                rows.push(Self::row_shell(
                    "SDR BRIGHTNESS",
                    "",
                    Some(shown.clone()),
                    Self::stepper_control(
                        cx,
                        &format!("disp-sdr-{idx}"),
                        shown,
                        |this, cx| {
                            if let Some(m) = this.draft.get_mut(this.selected) {
                                let i = nearest_idx(SDR_LADDER, m.sdr_brightness);
                                m.sdr_brightness = SDR_LADDER[i.saturating_sub(1)];
                            }
                            cx.notify();
                        },
                        |this, cx| {
                            if let Some(m) = this.draft.get_mut(this.selected) {
                                let i = nearest_idx(SDR_LADDER, m.sdr_brightness);
                                m.sdr_brightness = SDR_LADDER[(i + 1).min(SDR_LADDER.len() - 1)];
                            }
                            cx.notify();
                        },
                    ),
                ));
            }
        }

        // MIRROR OF (gated)
        if self.supports("outputMirror") {
            let shown = if mon.mirror.is_empty() {
                "None".to_string()
            } else {
                mon.mirror.clone()
            };
            rows.push(Self::row_shell(
                "MIRROR OF",
                "",
                Some(shown.clone()),
                self.pick_bar(
                    cx,
                    &format!("disp-mirrorbar-{idx}"),
                    &shown,
                    PickKind::Mirror,
                ),
            ));
            // Mirror choices open in the picker modal (below).
        }

        Self::section_card(&mon.name.to_uppercase(), rows)
    }

    fn render_position(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(mon) = self.sel().cloned() else {
            return div().into_any();
        };
        let idx = self.selected;
        let x_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(110.)).child(self.x_field.clone()))
            .child(div().text_color(rgba(DIM)).child(t("px")))
            .child(Self::action_button(
                cx,
                format!("disp-x-dec-{idx}"),
                "−10",
                false,
                |this, cx| this.nudge_position(-10, 0, cx),
            ))
            .child(Self::action_button(
                cx,
                format!("disp-x-inc-{idx}"),
                "+10",
                false,
                |this, cx| this.nudge_position(10, 0, cx),
            ));
        let y_row = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(110.)).child(self.y_field.clone()))
            .child(div().text_color(rgba(DIM)).child(t("px")))
            .child(Self::action_button(
                cx,
                format!("disp-y-dec-{idx}"),
                "−10",
                false,
                |this, cx| this.nudge_position(0, -10, cx),
            ))
            .child(Self::action_button(
                cx,
                format!("disp-y-inc-{idx}"),
                "+10",
                false,
                |this, cx| this.nudge_position(0, 10, cx),
            ));
        let _ = mon;
        Self::section_card(
            "POSITION",
            vec![
                Self::row_shell(
                    "X",
                    "",
                    None,
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .items_end()
                        .child(x_row)
                        .child(Self::action_button(
                            cx,
                            format!("disp-pos-set-{idx}"),
                            "SET POSITION",
                            false,
                            |this, cx| this.apply_position_from_fields(cx),
                        ))
                        .into_any(),
                ),
                Self::row_shell(t("Y"), "", None, y_row.into_any()),
            ],
        )
    }

    fn render_profiles(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(
            div()
                .px_4()
                .py_2()
                .text_size(px(12.))
                .whitespace_normal()
                .text_color(rgba(DIM))
                .child(
                    "Save this layout under a name so it returns when you plug the same displays in again."
                        .to_string(),
                )
                .into_any(),
        );
        rows.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .child(div().flex_1().child(self.profile_field.clone()))
                .child(Self::action_button(
                    cx,
                    "disp-profile-save".to_string(),
                    "SAVE",
                    false,
                    |this, cx| this.save_profile(cx),
                ))
                .into_any(),
        );
        if self.profiles.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .pb_3()
                    .text_color(rgba(FAINT))
                    .child(t("(no saved profiles)"))
                    .into_any(),
            );
        }
        for (i, p) in self.profiles.iter().enumerate() {
            let pname = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let matches = p.get("matches").and_then(|v| v.as_bool()).unwrap_or(false);
            let apply_name = pname.clone();
            let del_name = pname.clone();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgba(BORDER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(TEXT))
                                    .child(pname),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgba(if matches { ACCENT } else { FAINT }))
                                    .child(if matches { "CONNECTED" } else { "" }.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Self::action_button(
                                cx,
                                format!("disp-profile-apply-{i}"),
                                "APPLY",
                                false,
                                move |this, cx| this.load_profile(&apply_name, cx),
                            ))
                            .child(Self::action_button(
                                cx,
                                format!("disp-profile-del-{i}"),
                                "−",
                                false,
                                move |this, cx| this.delete_profile(&del_name, cx),
                            )),
                    )
                    .into_any(),
            );
        }
        Self::section_card("PROFILES", rows)
    }

    fn render_presets(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(
            div()
                .px_4()
                .py_2()
                .text_size(px(12.))
                .whitespace_normal()
                .text_color(rgba(DIM))
                .child(
                    "Save the selected display's resolution and scale under a name, then pick it from the Resolution list."
                        .to_string(),
                )
                .into_any(),
        );
        rows.push(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .child(div().flex_1().child(self.preset_field.clone()))
                .child(Self::action_button(
                    cx,
                    "disp-preset-save".to_string(),
                    "SAVE",
                    false,
                    |this, cx| this.save_preset(cx),
                ))
                .into_any(),
        );
        if self.presets.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .pb_3()
                    .text_color(rgba(FAINT))
                    .child(t("(no resolution presets)"))
                    .into_any(),
            );
        }
        for (i, p) in self.presets.iter().enumerate() {
            let pname = p
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mode = p
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let scale = p.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
            let pick_name = pname.clone();
            let del_name = pname.clone();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(rgba(BORDER))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(TEXT))
                                    .child(pname),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_family("monospace")
                                    .text_color(rgba(DIM))
                                    .child(format!("{mode} · {}×", fmt_trim(scale))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(Self::action_button(
                                cx,
                                format!("disp-preset-pick-{i}"),
                                "PICK",
                                false,
                                move |this, cx| this.apply_preset(&pick_name, cx),
                            ))
                            .child(Self::action_button(
                                cx,
                                format!("disp-preset-del-{i}"),
                                "−",
                                false,
                                move |this, cx| this.delete_preset(&del_name, cx),
                            )),
                    )
                    .into_any(),
            );
        }
        Self::section_card("RESOLUTION PRESETS", rows)
    }

    fn night_clock_row(
        &self,
        cx: &mut Context<Self>,
        label: &str,
        mins: i64,
        is_start: bool,
    ) -> gpui::AnyElement {
        let field = if is_start {
            self.night_start_field.clone()
        } else {
            self.night_stop_field.clone()
        };
        let pm = is_pm(mins);
        let current_meridiem = if pm { "PM" } else { "AM" };
        let hour24 = mins.div_euclid(60).rem_euclid(24);
        let minute = mins.rem_euclid(60);
        let base = mins;
        let seg = Self::segmented_control(
            cx,
            if is_start {
                "disp-night-start-ampm"
            } else {
                "disp-night-stop-ampm"
            },
            &[("AM", "AM"), ("PM", "PM")],
            current_meridiem,
            move |this, cx, value| {
                let want_pm = value == "PM";
                if want_pm != is_pm(base) {
                    let flipped = (base + 720).rem_euclid(1440);
                    if is_start {
                        this.set_night_start(flipped, cx);
                    } else {
                        this.set_night_stop(flipped, cx);
                    }
                }
            },
        );
        let step = Self::stepper_control(
            cx,
            if is_start {
                "disp-night-start-hour"
            } else {
                "disp-night-stop-hour"
            },
            hour_label(mins),
            move |this, cx| {
                let h = (hour24 + 23).rem_euclid(24);
                let v = h * 60 + minute;
                if is_start {
                    this.set_night_start(v, cx);
                } else {
                    this.set_night_stop(v, cx);
                }
            },
            move |this, cx| {
                let h = (hour24 + 1).rem_euclid(24);
                let v = h * 60 + minute;
                if is_start {
                    this.set_night_start(v, cx);
                } else {
                    this.set_night_stop(v, cx);
                }
            },
        );
        let set_id = if is_start {
            "disp-night-start-set"
        } else {
            "disp-night-stop-set"
        };
        let control = div()
            .flex()
            .flex_col()
            .gap_2()
            .items_end()
            .child(div().w(px(130.)).child(field))
            .child(div().flex().items_center().gap_2().child(seg).child(step))
            .child(Self::action_button(
                cx,
                set_id.to_string(),
                "SET TIME",
                false,
                move |this, cx| {
                    let text = if is_start {
                        this.night_start_field.read(cx).text.clone()
                    } else {
                        this.night_stop_field.read(cx).text.clone()
                    };
                    let parsed = parse_clock(&text);
                    if parsed >= 0 {
                        if is_start {
                            this.set_night_start(parsed, cx);
                        } else {
                            this.set_night_stop(parsed, cx);
                        }
                    } else {
                        this.feedback = format!("Couldn't read '{text}' as a time.");
                        cx.notify();
                    }
                },
            ));
        Self::row_shell(label, "", Some(hour_label(mins)), control.into_any())
    }

    fn render_night(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if !self.supports("nightLight") {
            return div().into_any();
        }
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(Self::row_shell(
            "WARM SCREEN",
            "Cut blue light with a warmer screen tint.",
            None,
            Self::toggle_control(
                cx,
                "disp-night-on".to_string(),
                self.night_on,
                |this, cx| {
                    let on = this.night_on;
                    this.set_night(!on, cx);
                },
            ),
        ));
        {
            let temp = self.night_temp;
            rows.push(Self::row_shell(
                "TEMPERATURE",
                if self.night_on {
                    ""
                } else {
                    "Applies while the warm screen is on."
                },
                Some(format!("{temp} K")),
                Self::stepper_control(
                    cx,
                    "disp-night-temp",
                    format!("{temp} K"),
                    move |this, cx| this.set_night_temp(temp - 100, cx),
                    move |this, cx| this.set_night_temp(temp + 100, cx),
                ),
            ));
        }
        rows.push(Self::row_shell(
            "FOLLOW THE SUN",
            "Warm the screen from sunset to sunrise, using your real sun times.",
            None,
            Self::toggle_control(
                cx,
                "disp-night-sun".to_string(),
                self.night_schedule == "sun",
                |this, cx| {
                    let sun = this.night_schedule != "sun";
                    this.set_night_sun(sun, cx);
                },
            ),
        ));
        rows.push(Self::row_shell(
            "AT THE CLOCK",
            "Warm the screen between the hours you choose, every night.",
            None,
            Self::toggle_control(
                cx,
                "disp-night-clock".to_string(),
                self.night_schedule == "clock",
                |this, cx| {
                    let on = this.night_schedule != "clock";
                    this.set_night_clock(on, cx);
                },
            ),
        ));
        rows.push(self.night_clock_row(cx, "START AT", self.night_start, true));
        rows.push(self.night_clock_row(cx, "OFF AT", self.night_stop, false));
        {
            let margin = self.night_margin;
            rows.push(Self::row_shell(
                "EDGE MARGIN",
                if self.night_schedule == "sun" {
                    ""
                } else {
                    "Only while FOLLOW THE SUN is on."
                },
                Some(format!("{margin} min")),
                Self::stepper_control(
                    cx,
                    "disp-night-margin",
                    format!("{margin} min"),
                    move |this, cx| {
                        this.night_margin = (margin - 15).clamp(0, 180);
                        if this.night_schedule == "sun" {
                            let v = this.night_margin;
                            this.send_night(json!({"schedule": "sun", "marginMin": v}), cx);
                        } else {
                            cx.notify();
                        }
                    },
                    move |this, cx| {
                        this.night_margin = (margin + 15).clamp(0, 180);
                        if this.night_schedule == "sun" {
                            let v = this.night_margin;
                            this.send_night(json!({"schedule": "sun", "marginMin": v}), cx);
                        } else {
                            cx.notify();
                        }
                    },
                ),
            ));
        }
        Self::section_card("NIGHT LIGHT", rows)
    }

    fn render_action_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let dirty = self.dirty();
        let status = if dirty {
            "● UNAPPLIED LAYOUT CHANGES"
        } else {
            "LAYOUT MATCHES YOUR DISPLAYS"
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .px_6()
            .py_3()
            .border_t_1()
            .border_color(rgba(BORDER))
            .bg(rgba(BG))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgba(if dirty { ACCENT } else { DIM }))
                    .child(status.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(12.))
                    .whitespace_normal()
                    .text_color(rgba(if self.feedback.is_empty() { FAINT } else { DIM }))
                    .child(self.feedback.clone()),
            )
            .child(Self::action_button(
                cx,
                "disp-revert".to_string(),
                "REVERT",
                false,
                |this, cx| this.reload_all(cx),
            ))
            .child(Self::action_button(
                cx,
                "disp-apply".to_string(),
                "APPLY",
                true,
                |this, cx| this.apply_layout(cx),
            ))
            .into_any()
    }
}

impl Render for DisplaysPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detected = if self.draft.len() == 1 {
            "1 DISPLAY DETECTED".to_string()
        } else {
            format!("{} DISPLAYS DETECTED", self.draft.len())
        };

        let mut content = div().flex().flex_col().gap_5().px_6().pb_6();
        if self.list_failed {
            content = content.child(
                div()
                    .text_size(px(13.))
                    .whitespace_normal()
                    .text_color(rgba(ERR))
                    .child(
                        "Couldn't read your displays. Run 'redku deploy' (or update the desktop) and retry."
                            .to_string(),
                    ),
            );
        }
        content = content.child(
            div()
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .text_color(rgba(DIM))
                .child(detected),
        );
        content = content.child(self.render_arrangement(cx));
        if self.sel().is_some() {
            content = content.child(self.render_selected(cx));
            content = content.child(self.render_position(cx));
        }
        content = content.child(self.render_profiles(cx));
        content = content.child(self.render_presets(cx));
        content = content.child(self.render_night(cx));
        content = content.child(
            div()
                .text_size(px(12.))
                .whitespace_normal()
                .text_color(rgba(FAINT))
                .child(self.tiling_status.clone()),
        );

        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(rgba(TEXT))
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
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgba(DIM))
                                            .child(t("— DEVICES")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(22.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgba(TEXT))
                                            .child(t("Displays")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .when(self.supports("outputMirror"), |row| {
                                        row.child(Self::action_button(
                                            cx,
                                            "disp-quick-mirror".to_string(),
                                            "MIRROR",
                                            false,
                                            |this, cx| this.quick_mirror_all(cx),
                                        ))
                                    })
                                    .child(Self::action_button(
                                        cx,
                                        "disp-quick-extend".to_string(),
                                        "EXTEND",
                                        false,
                                        |this, cx| this.quick_extend(cx),
                                    ))
                                    .child(Self::action_button(
                                        cx,
                                        "disp-quick-dpi".to_string(),
                                        "DPI AUTO-SCALE",
                                        false,
                                        |this, cx| this.quick_dpi_autoscale(cx),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .whitespace_normal()
                            .text_color(rgba(DIM))
                            .child(
                                "Arrange your displays and set each one's mode. Save a layout to reuse it."
                                    .to_string(),
                            ),
                    ),
            )
            .child(
                div()
                    .id("disp-page-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            );

        if !self.revert_baseline.is_empty() {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .py_3()
                    .border_t_1()
                    .border_color(rgba(ACCENT))
                    .bg(rgba(PANEL))
                    .child(
                        div()
                            .flex_1()
                            .whitespace_normal()
                            .text_color(rgba(TEXT))
                            .child(
                                "Keep this resolution? A custom mode can come up wrong."
                                    .to_string(),
                            ),
                    )
                    .child(Self::action_button(
                        cx,
                        "disp-revert-now".to_string(),
                        "REVERT NOW",
                        false,
                        |this, cx| this.revert_now(cx),
                    ))
                    .child(Self::action_button(
                        cx,
                        "disp-keep".to_string(),
                        "KEEP",
                        true,
                        |this, cx| this.keep_changes(cx),
                    )),
            );
        }

        if let Some(kind) = self.expanded_pick {
            root = root.child(self.picker_overlay(cx, kind));
        }

        root.child(self.render_action_bar(cx))
    }
}

// ---------------------------------------------------------------------------
// Tests: pure model / geometry logic only (no daemon, no GPUI runtime).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(width: i64, height: i64, refresh: f64, modes: &[&str]) -> Monitor {
        let mut m = Monitor {
            name: "DP-1".to_string(),
            modes: modes.iter().map(|s| s.to_string()).collect(),
            width,
            height,
            refresh,
            physical_width: 0.0,
            mode: String::new(),
            scale: 1.0,
            x: 0,
            y: 0,
            transform: 0,
            vrr: false,
            mirror: String::new(),
            color_mode: "srgb".to_string(),
            sdr_brightness: 1.0,
            disabled: false,
        };
        m.mode = pick_current_mode(&m);
        m
    }

    #[test]
    fn compute_view_fits_and_centres() {
        let mons = vec![
            view("DP-1", 0, 0, 1920, 1080, false),
            view("DP-2", 1920, 0, 1920, 1080, false),
        ];
        let fit = compute_view(840.0, 420.0, &mons);
        // 84% of 840 across 3840 logical px.
        assert!(
            (fit.k - (840.0 * 0.84 / 3840.0)).abs() < 1e-9,
            "k={}",
            fit.k
        );
        assert!((fit.ox - (840.0 - 3840.0 * fit.k) / 2.0).abs() < 1e-9);
        // Disabled monitors do not stretch the box.
        let mut mons2 = mons.clone();
        mons2.push(view("DP-3", 10000, 0, 500, 500, true));
        let fit2 = compute_view(840.0, 420.0, &mons2);
        assert!((fit2.k - fit.k).abs() < 1e-9);
        // Empty canvas falls back to the default scale.
        assert_eq!(compute_view(0.0, 0.0, &mons).k, 0.05);
    }

    #[test]
    fn nearest_snap_within_threshold() {
        assert_eq!(nearest_snap(100, &[0, 90, 200], 22), 90);
        assert_eq!(nearest_snap(100, &[0, 200], 22), 100);
        assert_eq!(nearest_snap(5, &[0], 22), 0);
    }

    fn view(name: &str, x: i64, y: i64, w: i64, h: i64, disabled: bool) -> ViewMon {
        ViewMon {
            name: name.to_string(),
            x,
            y,
            w,
            h,
            disabled,
        }
    }

    #[test]
    fn mode_parse_dedupes_and_sorts() {
        let m = mon(
            1920,
            1080,
            60.0,
            &[
                "1920x1080@60.000",
                "1920x1080@144.000",
                "1920x1080@60",
                "2560x1440@60.000",
                "nonsense",
            ],
        );
        let opts = mode_options(&m);
        assert_eq!(opts.len(), 3);
        assert_eq!(opts[0].key, "2560x1440@60");
        assert_eq!(opts[1].key, "1920x1080@144");
        assert_eq!(opts[1].label, "1920 × 1080  ·  144 Hz");
        assert_eq!(pick_current_mode(&m), "1920x1080@60");
        let p = parse_mode("3840x2160@59.94").expect("parse");
        assert_eq!((p.w, p.h), (3840, 2160));
        assert!((p.rate - 59.94).abs() < 1e-9);
        assert!(parse_mode("1920@60").is_none());
    }

    #[test]
    fn ladder_contains_crisp_scales_and_snaps() {
        let ladder = compute_ladder(2560, 1440, false);
        assert!(ladder.contains(&1.0));
        assert!(ladder.contains(&1.25));
        assert!(ladder.contains(&2.0));
        assert!(!ladder.contains(&1.1));
        // nearest crisp scale to 1.1 for 2560x1440 is 1.0667 (k=128 ladder rung)
        assert_eq!(ladder[nearest_idx(&ladder, 1.1)], 1.0667);
        let rotated = compute_ladder(1920, 1080, true);
        assert!(rotated.iter().all(|s| *s >= 1.0));
        assert_eq!(compute_ladder(100, 100, false), vec![1.0]);
    }

    #[test]
    fn specs_shape_mirrors_qml() {
        let mut a = mon(1920, 1080, 60.0, &["1920x1080@60"]);
        a.name = "DP-1".to_string();
        a.x = 1920;
        a.scale = 1.25;
        a.vrr = true;
        let mut b = mon(2560, 1440, 144.0, &["2560x1440@144"]);
        b.name = "HDMI-A-1".to_string();
        b.disabled = true;
        b.mirror = "DP-1".to_string();
        let specs = specs_all(&[a, b]);
        assert_eq!(specs[0].get("enabled"), Some(&json!(true)));
        assert_eq!(specs[0].get("x"), Some(&json!(1920)));
        assert_eq!(specs[1].get("enabled"), Some(&json!(false)));
        assert_eq!(specs[1].get("mirror"), Some(&json!("DP-1")));
        assert!(specs_json(&[]).eq("[]"));
    }

    #[test]
    fn custom_mode_detected_only_when_not_advertised() {
        let m = mon(1920, 1080, 60.0, &["1920x1080@60"]);
        assert!(!has_custom_mode(std::slice::from_ref(&m)));
        let mut c = m.clone();
        c.mode = "1600x900@75".to_string();
        assert!(has_custom_mode(&[c]));
        let mut d = m;
        d.mode = "1600x900@75".to_string();
        d.disabled = true;
        assert!(!has_custom_mode(&[d]));
    }

    #[test]
    fn arrange_tidy_derive_and_rebase() {
        let mut v = vec![
            view("A", 100, 100, 100, 100, false),
            view("B", 500, 100, 100, 100, false),
        ];
        assert!(!touches_any(&v, 0));
        assert!(tidy_gaps(&mut v));
        assert!(touches_any(&v, 0));
        assert_eq!(derive_main(&v), "A");
        rebase_to_main(&mut v, "B");
        let b = v.iter().find(|m| m.name == "B").expect("B");
        assert_eq!((b.x, b.y), (0, 0));
        let lone = vec![view("S", 10, 10, 50, 50, false)];
        assert!(touches_any(&lone, 0));
    }

    #[test]
    fn footprints_swap_when_rotated() {
        let mut m = mon(1920, 1080, 60.0, &["1920x1080@60"]);
        m.scale = 2.0;
        assert_eq!((foot_w(&m), foot_h(&m)), (960, 540));
        m.transform = 1;
        assert_eq!((foot_w(&m), foot_h(&m)), (540, 960));
    }

    #[test]
    fn dpi_scale_buckets_snap_to_ladder() {
        let mut m = mon(2560, 1440, 60.0, &["2560x1440@60"]);
        m.physical_width = 600.0; // ~108 dpi → 1.0
        assert_eq!(dpi_scale(&m), 1.0);
        m.physical_width = 340.0; // ~191 dpi → 1.5 bucket, snapped to crisp 1.6
        assert_eq!(dpi_scale(&m), 1.6);
    }

    #[test]
    fn clock_helpers_roundtrip() {
        assert_eq!(hour_label(22 * 60), "10:00");
        assert_eq!(hour_label(0), "12:00");
        assert!(is_pm(13 * 60));
        assert!(!is_pm(0));
        assert_eq!(parse_clock("9"), 540);
        assert_eq!(parse_clock("9:30 pm"), 21 * 60 + 30);
        assert_eq!(parse_clock("21:30"), 21 * 60 + 30);
        assert_eq!(parse_clock("25:00"), -1);
        assert_eq!(parse_clock("13pm"), -1);
        assert_eq!(parse_clock("nonsense"), -1);
        assert_eq!(parse_clock(&hour_label(22 * 60 + 15)), 10 * 60 + 15);
    }

    #[test]
    fn tiling_and_snapshot_reads() {
        assert!(tiling_status_text(true, "{\"linked\":false}").contains("unlinked"));
        assert!(tiling_status_text(true, "{\"linked\":true}").contains("linked ("));
        assert!(tiling_status_text(false, "").contains("unavailable"));
        let frame = json!({"displays": {"ui_scale": {"DP-1": 1.5}, "bar": {"DP-1": false}}});
        assert_eq!(snapshot_ui_scale(&frame, "DP-1"), 1.5);
        assert_eq!(snapshot_ui_scale(&frame, "HDMI-A-1"), 1.0);
        assert!(!snapshot_bar_enabled(&frame, "DP-1"));
        assert!(snapshot_bar_enabled(&frame, "HDMI-A-1"));
        assert_eq!(fmt_trim(1.0), "1");
        assert_eq!(fmt_trim(1.25), "1.25");
        assert_eq!(fmt_trim(59.94), "59.94");
    }
}
