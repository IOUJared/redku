//! GPUI shell surfaces (phase 7): the OSD first, beside the Quickshell
//! shell it will replace surface by surface.
//!
//! One passive layer-shell window per output for the bottom OSD
//! (volume/mic/brightness, namespace `redku-osd`) and one top-centre
//! window for the keyboard-layout readout (`redku-keyboard-osd`),
//! mirroring `modules/osd/` in the QML shell. State arrives over the
//! daemon socket: `osd` topic frames (brightness/volume/mic/preview
//! sequences) and `wm` topic frames (keyboardLayout). Each source
//! arms after a 700 ms startup grace so login-time initial values do
//! not flash; accepted triggers hold for 1000 ms.
//!
//! Not launched by the daemon yet: run it directly, or with
//! `--preview volume|mic|brightness|keyboard` to flash once and exit
//! (the live-verification path). Deviations from QML: icons are text
//! glyphs (no SymbolIcon font), UI scale is 1.0 (no per-output
//! uiScales yet), the surfaces keep their input region even while
//! transparent (GPUI exposes no input-region control), and external
//! volume changes only appear once the daemon republishes (its audio
//! verbs and preview requests do; a watcher lands with cutover).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gpui::{
    div, layer_shell::*, prelude::*, px, rgba, App, Bounds, Context, Render, Size, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};
use gpui_platform::application;
use serde_json::Value;

use redku_i18n::t;

const SHOW_MS: u128 = 1000;
const ARM_MS: u128 = 700;
const ANIM_MS: f32 = 180.0;

const SURFACE_BG: u32 = 0x21252fff;
const SURFACE_LINE: u32 = 0x3b4252ff;
const TRACK: u32 = 0x2e3444ff;
const ACCENT: u32 = 0x7aa2f7ff;
const TEXT: u32 = 0xe6e9f0ff;
const ERR: u32 = 0xe06c75ff;

fn with_alpha(base: u32, alpha: f32) -> u32 {
    (base & 0xffffff00) | ((alpha.clamp(0.0, 1.0) * 255.0) as u32)
}

/// Which readout a surface draws (QML OsdSource kinds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OsdKind {
    Volume,
    Mic,
    Brightness,
    Keyboard,
}

/// The shared OSD state behind every output's surfaces. Pure state
/// machine (no GPUI) so the arm/flash/hide rules unit-test directly.
#[derive(Debug, Default)]
struct Shared {
    volume: f64,
    volume_muted: bool,
    vol_seq: Option<i64>,
    mic: f64,
    mic_muted: bool,
    mic_seq: Option<i64>,
    mic_request_seq: Option<i64>,
    brightness: f64,
    bright_seq: Option<i64>,
    preview_seq: Option<i64>,
    layout: String,
    layout_seen: bool,
    arm_at: HashMap<&'static str, Instant>,
    armed: HashMap<&'static str, bool>,
    flashing: Option<OsdKind>,
    hide_at: Option<Instant>,
    prog: f32,
    last_tick: Option<Instant>,
    audio_boost: bool,
    preview_mode: bool,
    preview_done: bool,
    quit_requested: bool,
}

impl Shared {
    fn arm_key(kind: OsdKind) -> &'static str {
        match kind {
            OsdKind::Volume => "volume",
            OsdKind::Mic => "mic",
            OsdKind::Brightness => "brightness",
            OsdKind::Keyboard => "keyboard",
        }
    }

    fn note_source(&mut self, kind: OsdKind, now: Instant) {
        let key = Self::arm_key(kind);
        if !self.arm_at.contains_key(key) && !self.armed.get(key).copied().unwrap_or(false) {
            self.arm_at
                .insert(key, now + Duration::from_millis(ARM_MS as u64));
        }
    }

    fn is_armed(&self, kind: OsdKind) -> bool {
        self.armed
            .get(Self::arm_key(kind))
            .copied()
            .unwrap_or(false)
    }

    fn flash(&mut self, kind: OsdKind, bypass_grace: bool, now: Instant) {
        if !bypass_grace && !self.is_armed(kind) {
            return;
        }
        self.flashing = Some(kind);
        self.hide_at = Some(now + Duration::from_millis(SHOW_MS as u64));
    }

    fn apply_osd_frame(&mut self, frame: &Value, now: Instant) {
        if let Some(brightness) = frame.get("brightness") {
            if let Some(value) = brightness.get("value").and_then(Value::as_f64) {
                self.brightness = value.clamp(0.0, 1.0);
            }
            self.note_source(OsdKind::Brightness, now);
            if let Some(seq) = brightness.get("seq").and_then(Value::as_i64) {
                if self.bright_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Brightness, false, now);
                }
                self.bright_seq = Some(seq);
            }
        }
        if let Some(volume) = frame.get("volume") {
            let seq = volume.get("seq").and_then(Value::as_i64);
            if let Some(value) = volume.get("value").and_then(Value::as_f64) {
                self.volume = value;
            }
            if let Some(muted) = volume.get("muted").and_then(Value::as_bool) {
                self.volume_muted = muted;
            }
            self.note_source(OsdKind::Volume, now);
            if let Some(seq) = seq {
                if self.vol_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Volume, false, now);
                }
                self.vol_seq = Some(seq);
            }
        }
        if let Some(mic) = frame.get("mic") {
            let seq = mic.get("seq").and_then(Value::as_i64);
            if let Some(value) = mic.get("value").and_then(Value::as_f64) {
                self.mic = value;
            }
            if let Some(muted) = mic.get("muted").and_then(Value::as_bool) {
                self.mic_muted = muted;
            }
            self.note_source(OsdKind::Mic, now);
            if let Some(seq) = seq {
                if self.mic_seq.is_some_and(|old| seq != old) {
                    self.flash(OsdKind::Mic, false, now);
                }
                self.mic_seq = Some(seq);
            }
            if let Some(request) = mic.get("requestSeq").and_then(Value::as_i64) {
                if self.mic_request_seq.is_some_and(|old| request != old) {
                    self.flash(OsdKind::Mic, true, now);
                }
                self.mic_request_seq = Some(request);
            }
        }
        if let Some(preview) = frame.get("previewSeq").and_then(Value::as_i64) {
            if self.preview_seq.is_some_and(|old| preview != old) {
                self.flash(OsdKind::Volume, true, now);
            }
            self.preview_seq = Some(preview);
        }
    }

    fn apply_wm_frame(&mut self, frame: &Value, now: Instant) {
        let Some(layout) = frame.get("keyboardLayout").and_then(Value::as_str) else {
            return;
        };
        if layout.is_empty() {
            return;
        }
        self.note_source(OsdKind::Keyboard, now);
        if self.layout_seen && layout != self.layout {
            self.layout = layout.to_string();
            self.flash(OsdKind::Keyboard, false, now);
            return;
        }
        self.layout = layout.to_string();
        self.layout_seen = true;
    }

    fn tick(&mut self, now: Instant) {
        // arm timers
        let due: Vec<&'static str> = self
            .arm_at
            .iter()
            .filter(|(_key, at)| now >= **at)
            .map(|(key, _at)| *key)
            .collect();
        for key in due {
            self.arm_at.remove(key);
            self.armed.insert(key, true);
        }
        if let Some(hide_at) = self.hide_at {
            if now >= hide_at {
                self.flashing = None;
                self.hide_at = None;
            }
        }
        let target = if self.flashing.is_some() { 1.0 } else { 0.0 };
        if let Some(last) = self.last_tick {
            let dt = now.duration_since(last).as_secs_f32() * 1000.0;
            let step = dt / ANIM_MS;
            if self.prog < target {
                self.prog = (self.prog + step).min(target);
            } else if self.prog > target {
                self.prog = (self.prog - step).max(target);
            }
        }
        self.last_tick = Some(now);
        if self.preview_mode && self.flashing.is_some() {
            self.preview_done = true;
        }
        if self.preview_mode && self.preview_done && self.flashing.is_none() && self.prog <= 0.01 {
            self.quit_requested = true;
        }
    }

    fn max_value(&self, kind: OsdKind) -> f64 {
        if kind == OsdKind::Volume && self.audio_boost {
            1.5
        } else {
            1.0
        }
    }

    fn value(&self, kind: OsdKind) -> f64 {
        match kind {
            OsdKind::Volume => self.volume,
            OsdKind::Mic => self.mic,
            OsdKind::Brightness => self.brightness,
            OsdKind::Keyboard => 0.0,
        }
    }

    fn muted(&self, kind: OsdKind) -> bool {
        match kind {
            OsdKind::Volume => self.volume_muted,
            OsdKind::Mic => self.mic_muted,
            _ => false,
        }
    }
}

/// The reference icon buckets (OsdSource iconName): muted/zero wins,
/// then 66/33 thresholds (brightness: high above 66, medium above 33).
fn osd_glyph(kind: OsdKind, value: f64, muted: bool) -> &'static str {
    let pct = (value * 100.0).round() as i64;
    match kind {
        OsdKind::Keyboard => "\u{2328}",
        OsdKind::Brightness => {
            if pct > 66 {
                "\u{2600}"
            } else if pct > 33 {
                "\u{1f305}"
            } else {
                "\u{1f319}"
            }
        }
        // All mic buckets share one glyph in text form (the QML
        // SymbolIcon font differentiates them; noted deviation).
        OsdKind::Mic => "\u{1f3a4}",
        OsdKind::Volume => {
            if muted || pct <= 0 {
                "\u{1f507}"
            } else if pct > 66 {
                "\u{1f50a}"
            } else if pct > 33 {
                "\u{1f509}"
            } else {
                "\u{1f508}"
            }
        }
    }
}

// ── daemon socket plumbing (subscribe threads -> mpsc) ─────────────────────

fn sock_path() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("redku-shell.sock")
}

fn spawn_subscribe(topic: &str, tx: mpsc::Sender<Value>) {
    let topic = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        loop {
            if tx.send(Value::Null).is_err() {
                return;
            }
            let connected =
                std::os::unix::net::UnixStream::connect(sock_path()).and_then(|mut conn| {
                    conn.write_all(format!("subscribe {topic}\n").as_bytes())?;
                    let mut reader = BufReader::new(conn);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if reader.read_line(&mut line)? == 0 {
                            break;
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
                            if tx.send(value).is_err() {
                                return Ok::<(), std::io::Error>(());
                            }
                        }
                    }
                    Ok::<(), std::io::Error>(())
                });
            if tx.send(Value::Null).is_err() {
                return;
            }
            let _ = connected;
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn snapshot_first_frame(topic: &str) -> Option<Value> {
    use std::io::{BufRead, BufReader, Write};
    let mut conn = std::os::unix::net::UnixStream::connect(sock_path()).ok()?;
    conn.set_read_timeout(Some(Duration::from_millis(600)))
        .ok()?;
    conn.write_all(format!("subscribe {topic}\n").as_bytes())
        .ok()?;
    let mut reader = BufReader::new(conn);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    serde_json::from_str(line.trim()).ok()
}

// ── views ───────────────────────────────────────────────────────────────────

struct OsdView {
    shared: Rc<RefCell<Shared>>,
    osd_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    wm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
    top: bool,
}

impl OsdView {
    fn new(
        cx: &mut Context<Self>,
        shared: Rc<RefCell<Shared>>,
        osd_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        wm_rx: Rc<std::sync::Mutex<mpsc::Receiver<Value>>>,
        top: bool,
    ) -> Self {
        let view_shared = shared.clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let executor = cx.background_executor().clone();
            executor.timer(Duration::from_millis(90)).await;
            let alive = this.update(cx, |view, cx| {
                view.poll(cx);
            });
            if alive.is_err() {
                break;
            }
            let _ = &view_shared;
        })
        .detach();
        OsdView {
            shared,
            osd_rx,
            wm_rx,
            top,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let quit;
        {
            let mut shared = self.shared.borrow_mut();
            if let Ok(rx) = self.osd_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_osd_frame(&frame, now);
                    }
                }
            }
            if let Ok(rx) = self.wm_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        shared.apply_wm_frame(&frame, now);
                    }
                }
            }
            shared.tick(now);
            quit = shared.quit_requested;
        }
        if quit {
            std::process::exit(0);
        }
        cx.notify();
    }

    fn render_bottom(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        if prog <= 0.01 {
            return div().size_full().into_any();
        }
        let Some(kind) = shared.flashing else {
            return div().size_full().into_any();
        };
        if kind == OsdKind::Keyboard {
            return div().size_full().into_any();
        }
        let value = shared.value(kind);
        let max_value = shared.max_value(kind);
        let muted = shared.muted(kind);
        let over = value > 1.005;
        let trough_w = 132.0f32;
        let fill_w = (value.min(1.0) / max_value * trough_w as f64) as f32;
        let over_left = trough_w / max_value as f32;
        let over_w = ((value - 1.0).max(0.0) / max_value * trough_w as f64) as f32;
        let slide = (1.0 - prog) * 18.0;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pb(px(24.0 + slide))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_4()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * prog)))
                    .bg(rgba(with_alpha(SURFACE_BG, 0.92 * prog)))
                    .child(
                        div()
                            .text_size(px(22.))
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(osd_glyph(kind, value, muted)),
                    )
                    .child(
                        div()
                            .relative()
                            .w(px(trough_w))
                            .h(px(6.))
                            .rounded_full()
                            .bg(rgba(with_alpha(TRACK, prog)))
                            .child(
                                div()
                                    .absolute()
                                    .left(px(0.))
                                    .top(px(0.))
                                    .h_full()
                                    .w(px(fill_w))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(ACCENT, prog))),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .left(px(over_left))
                                    .top(px(0.))
                                    .h_full()
                                    .w(px(over_w))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(ERR, prog))),
                            )
                            .child(if max_value > 1.005 {
                                div()
                                    .absolute()
                                    .left(px(over_left - 1.0))
                                    .top(px(-2.))
                                    .w(px(2.))
                                    .h(px(10.))
                                    .rounded_full()
                                    .bg(rgba(with_alpha(TEXT, 0.55 * prog)))
                                    .into_any()
                            } else {
                                div().into_any()
                            }),
                    )
                    .child(
                        div()
                            .w(px(46.))
                            .text_right()
                            .font_family("monospace")
                            .text_size(px(13.))
                            .text_color(rgba(with_alpha(if over { ERR } else { TEXT }, prog)))
                            .child(format!("{}%", (value * 100.0).round() as i64)),
                    ),
            )
            .into_any()
    }

    fn render_top(&self, shared: &Shared) -> gpui::AnyElement {
        let prog = shared.prog;
        if prog <= 0.01 || shared.flashing != Some(OsdKind::Keyboard) {
            return div().size_full().into_any();
        }
        let slide = (1.0 - prog) * 14.0;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_start()
            .pt(px(20.0 + slide))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_3()
                    .rounded_xl()
                    .border_1()
                    .border_color(rgba(with_alpha(SURFACE_LINE, 0.9 * prog)))
                    .bg(rgba(with_alpha(SURFACE_BG, 0.92 * prog)))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_family("monospace")
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(osd_glyph(OsdKind::Keyboard, 0.0, false)),
                    )
                    .child(
                        div()
                            .font_family("monospace")
                            .text_size(px(14.))
                            .text_color(rgba(with_alpha(TEXT, prog)))
                            .child(if shared.layout.is_empty() {
                                t("Unknown").to_string()
                            } else {
                                shared.layout.clone()
                            }),
                    ),
            )
            .into_any()
    }
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let shared = self.shared.borrow();
        if self.top {
            self.render_top(&shared)
        } else {
            self.render_bottom(&shared)
        }
    }
}

#[derive(Clone, Copy)]
struct PreviewSpec {
    kind: OsdKind,
    value: f64,
}

fn parse_preview_args() -> Option<PreviewSpec> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || args[0] != "--preview" {
        return None;
    }
    let kind = match args[1].as_str() {
        "volume" => OsdKind::Volume,
        "mic" => OsdKind::Mic,
        "brightness" => OsdKind::Brightness,
        "keyboard" => OsdKind::Keyboard,
        other => {
            eprintln!("redku-shell-ui --preview volume|mic|brightness|keyboard [value]");
            let _ = other;
            std::process::exit(2);
        }
    };
    let value = args.get(2).and_then(|v| v.parse().ok()).unwrap_or(0.45);
    Some(PreviewSpec { kind, value })
}

fn main() {
    let preview = parse_preview_args();
    let shared = Rc::new(RefCell::new(Shared::default()));
    if let Some(settings) = snapshot_first_frame("settings") {
        let boost = settings
            .get("qsbar")
            .and_then(|v| v.get("audioBoost"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        shared.borrow_mut().audio_boost = boost;
    }
    let (osd_tx, osd_rx) = mpsc::channel::<Value>();
    let (wm_tx, wm_rx) = mpsc::channel::<Value>();
    spawn_subscribe("osd", osd_tx);
    spawn_subscribe("wm", wm_tx);
    let osd_rx = Rc::new(std::sync::Mutex::new(osd_rx));
    let wm_rx = Rc::new(std::sync::Mutex::new(wm_rx));
    let preview_flag = preview.is_some();
    application().run(move |cx: &mut App| {
        let displays = cx.displays();
        let mut opened = 0usize;
        for display in &displays {
            let display_id = display.id();
            let bounds = display.bounds();
            for top in [false, true] {
                let (namespace, anchor, margin, size) = if top {
                    (
                        "redku-keyboard-osd",
                        Anchor::TOP,
                        (px(0.), px(0.), px(0.), px(0.)),
                        Size::new(px(320.), px(96.)),
                    )
                } else {
                    (
                        "redku-osd",
                        Anchor::BOTTOM,
                        (px(0.), px(0.), px(0.), px(0.)),
                        Size::new(px(320.), px(128.)),
                    )
                };
                let shared = shared.clone();
                let osd_rx = osd_rx.clone();
                let wm_rx = wm_rx.clone();
                cx.open_window(
                    WindowOptions {
                        titlebar: None,
                        focus: false,
                        show: true,
                        display_id: Some(display_id),
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: bounds.origin,
                            size,
                        })),
                        window_background: WindowBackgroundAppearance::Transparent,
                        kind: WindowKind::LayerShell(LayerShellOptions {
                            namespace: namespace.to_string(),
                            layer: Layer::Overlay,
                            anchor,
                            exclusive_zone: Some(px(0.)),
                            exclusive_edge: None,
                            margin: Some(margin),
                            keyboard_interactivity: KeyboardInteractivity::None,
                        }),
                        app_id: Some("redku-shell-ui".to_string()),
                        ..Default::default()
                    },
                    move |_window, cx| cx.new(|cx| OsdView::new(cx, shared, osd_rx, wm_rx, top)),
                )
                .detach_and_log_err(cx);
                opened += 1;
            }
        }
        if let Some(spec) = preview {
            let mut state = shared.borrow_mut();
            state.preview_mode = true;
            match spec.kind {
                OsdKind::Volume => state.volume = spec.value,
                OsdKind::Mic => state.mic = spec.value,
                OsdKind::Brightness => state.brightness = spec.value,
                OsdKind::Keyboard => {
                    state.layout = "us".to_string();
                    state.layout_seen = true;
                }
            }
            state.flash(spec.kind, true, Instant::now());
        }
        if preview_flag && opened == 0 {
            std::process::exit(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn brightness_arms_then_flashes_on_advance() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.apply_osd_frame(&json!({"brightness": {"seq": 1, "value": 0.5}}), t0);
        assert_eq!(shared.flashing, None);
        shared.tick(t0 + Duration::from_millis(800));
        assert!(shared.is_armed(OsdKind::Brightness));
        shared.apply_osd_frame(&json!({"brightness": {"seq": 2, "value": 0.7}}), t0);
        assert_eq!(shared.flashing, Some(OsdKind::Brightness));
        assert_eq!(shared.brightness, 0.7);
    }

    #[test]
    fn preview_bypasses_grace_and_preview_seq_flashes_volume() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.flash(OsdKind::Volume, true, t0);
        assert_eq!(shared.flashing, Some(OsdKind::Volume));
        let mut other = Shared::default();
        other.apply_osd_frame(&json!({"previewSeq": 1}), t0);
        other.apply_osd_frame(&json!({"previewSeq": 2}), t0);
        assert_eq!(other.flashing, Some(OsdKind::Volume));
    }

    #[test]
    fn wm_layout_change_flashes_after_arm() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.apply_wm_frame(&json!({"keyboardLayout": "us"}), t0);
        shared.tick(t0 + Duration::from_millis(800));
        shared.apply_wm_frame(&json!({"keyboardLayout": "de"}), t0);
        assert_eq!(shared.flashing, Some(OsdKind::Keyboard));
        assert_eq!(shared.layout, "de");
    }

    #[test]
    fn hide_after_dwell() {
        let mut shared = Shared::default();
        let t0 = Instant::now();
        shared.flash(OsdKind::Mic, true, t0);
        shared.tick(t0 + Duration::from_millis(500));
        assert_eq!(shared.flashing, Some(OsdKind::Mic));
        shared.tick(t0 + Duration::from_millis(1100));
        assert_eq!(shared.flashing, None);
    }

    #[test]
    fn glyph_buckets() {
        assert_eq!(osd_glyph(OsdKind::Volume, 0.0, false), "\u{1f507}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.5, false), "\u{1f509}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.9, false), "\u{1f50a}");
        assert_eq!(osd_glyph(OsdKind::Volume, 0.9, true), "\u{1f507}");
        assert_eq!(osd_glyph(OsdKind::Brightness, 0.9, false), "\u{2600}");
        assert_eq!(osd_glyph(OsdKind::Brightness, 0.1, false), "\u{1f319}");
    }
}
