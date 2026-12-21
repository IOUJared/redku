//! Bar media segment (GPUI slice 1): transport glyphs, now-playing
//! title and EQ bars, clickable like the QML `MprisWidget` default
//! row it replaces.
//!
//! The QML widget this replaces (`MprisWidget.qml` in the qsbar) paces
//! its marquee and EQ `Behavior`s on the vsync animation clock: while
//! music plays, a `NumberAnimation` is always in flight, so the bar
//! commits a frame per vsync per output (540 Hz on DP-1). This slice
//! keeps the same arithmetic and holds but, like the fixed QML widget
//! (one shared 50 ms `uiTimer`), runs one 50 ms tick that steps the
//! marquee AND samples the latest EQ levels into pixel-quantized
//! heights (13 px of travel): a tick landing in the same pixel commits
//! nothing. Level frames only store the latest levels; they never
//! render by themselves. The tick is a view-local timer task calling
//! `cx.notify()` only when the sampled heights or marquee offset
//! changed, so steady playback renders at most 20 fps per output and
//! idle passages render nothing. (The shared 16 ms slide pacer
//! notifies unconditionally, which would still render at 62 fps.)
//! A view also re-renders when `apply_*` reports a title/playing
//! change.
//!
//! Data sources:
//! - `music` topic frames (daemon enrichment, `MusicFrame::to_value`):
//!   title/artist/art. No playing flag, no EQ there.
//! - `bar-media` topic frames (additive, daemon `bar_media.rs`):
//!   `{title, artist, playing, levels:[f32;40]}` from the single
//!   daemon cava owner. If no frame has arrived yet, `playing` stays
//!   `None` and EQ rests; the segment still renders the title (the
//!   paused look) and never touches the animation clock. The frame
//!   shape is pinned by golden tests on both sides.
//!
//! Gating: the window is created per output only when
//! `REDKU_SHELL_UI_BAR=1` is in this process's environment, which the
//! daemon sets iff its single `bar_enabled()` predicate holds (the
//! same env reaches qs, where the QML widget stands down under the
//! same flag; like the OSD/clipboard/launcher slices). Unset => no
//! window, no bar-media subscription, QML owns the bar exactly as
//! today. This slice draws only the media segment, in the slot the
//! QML widget occupies (`bar_geom`); the rest of the QML bar keeps
//! its geometry.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use gpui::{div, point, prelude::*, px, rgba, Bounds, Context, FontWeight, Render, Size, Window};
use serde_json::Value;

use crate::bar_style::{icon_font, mono_font, ordered_fill_layers, BarPalette, PaintLayer};
use crate::{spawn_daemon_call, spawn_subscribe, WakeHub};

/// Marquee step cadence: one step per 50 ms (20 fps), 2.5 px per step
/// at the QML scroll speed of 50 px/s.
pub const MARQUEE_STEP_MS: u64 = 50;
pub const MARQUEE_PX_PER_STEP: f32 = 2.5;
const MARQUEE_HOLD_START_TICKS: u32 = 40; // 2 s at 50 ms
const MARQUEE_HOLD_END_TICKS: u32 = 18; // 0.9 s at 50 ms
/// Title clip width defaults to the live qsbar `mprisTitleWidth` (116).
pub const TITLE_CLIP_PX: f32 = 116.0;
/// EQ rest height (QML `feedLevel` floor).
pub const EQ_REST: f32 = 0.08;
/// EQ travel in whole pixels (QML `sampleEqLevels`: the EQ item is
/// 14 px tall, minus 1). Quantizing sampled heights to this grid
/// means a tick landing in the same pixel commits nothing.
pub const EQ_TRAVEL_PX: f32 = 13.0;
const EQ_BANDS: [(usize, usize); 3] = [(0, 10), (10, 26), (26, 40)];

/// Transport/idle glyph tokens from `MprisWidget.qml` (`IconText`,
/// Material Symbols Rounded): skip_previous, play_arrow, pause,
/// skip_next, music_note.
pub const GLYPH_PREV: &str = "\u{e045}";
pub const GLYPH_PLAY: &str = "\u{e034}";
pub const GLYPH_PAUSE: &str = "\u{e037}";
pub const GLYPH_NEXT: &str = "\u{e044}";
pub const GLYPH_IDLE: &str = "\u{e405}";
/// Transport glyph pixel size (MprisWidget IconText font.pixelSize 13).
pub const TRANSPORT_PX: f32 = 13.0;
/// Title pixel size (marquee Text font.pixelSize 12).
pub const TITLE_PX: f32 = 12.0;
/// Idle note pixel size (idleNote font.pixelSize 15).
pub const IDLE_PX: f32 = 15.0;
/// Default-row spacing (`Row spacing: 4`).
pub const ROW_SPACING_PX: f32 = 4.0;
/// Content inset inside the slot (compMpris barContentLeftInset 9
/// while a player is active, 8 idle).
pub const CONTENT_INSET_PX: f32 = 9.0;
/// EQ bars box width (eqBars implicitWidth 16).
pub const EQ_BOX_W: f32 = 16.0;
/// Widget height the QML row centres in (`implicitHeight: 28`).
pub const WIDGET_H: f32 = 28.0;

/// Default-row content width for a title clip: three 13px glyphs,
/// four 4px spacings, the clip, and the 16px EQ box. With the 9px
/// content insets this is the slot width `bar_geom::default_widths`
/// models for the media widget (205 at the user's 116px clip).
pub fn media_content_width(title_clip_px: f32) -> f32 {
    3.0 * TRANSPORT_PX + 4.0 * ROW_SPACING_PX + title_clip_px + EQ_BOX_W
}

/// Full-row (muse) core width: vinyl 18 + waveform 96 + transport
/// mark 16 + two 7px row spacings (`MprisWidget.qml` fullRow).
pub const MUSE_CORE_W: f32 = 144.0;
/// Muse waveform band count (`museBands`).
pub const MUSE_BANDS: usize = 24;
/// Muse waveform box (96x22) and band pitch/width.
pub const MUSE_WAVE_W: f32 = 96.0;
pub const MUSE_WAVE_H: f32 = 22.0;
pub const MUSE_BAND_W: f32 = 2.0;

/// Slot width for the current style: default row content + insets,
/// or the fixed muse core + insets (the `bar_geom` model).
pub fn media_slot_width(state: &BarMediaState) -> f32 {
    if state.mpris_full {
        MUSE_CORE_W + 2.0 * CONTENT_INSET_PX
    } else {
        media_content_width(state.title_clip_px) + 2.0 * CONTENT_INSET_PX
    }
}

/// X offset of the centred row inside its slot window (QML
/// `anchors.centerIn`): half the slack, never negative. At the
/// user's geometry (205 slot, 116 clip) this is the 9px inset.
pub fn media_row_x(win_w: f32, title_clip_px: f32) -> f32 {
    let content = media_content_width(title_clip_px) + 2.0 * CONTENT_INSET_PX;
    ((win_w - content) / 2.0).max(0.0)
}

/// QML BarSlot fill surface (`widgetColorSurface`): 24px high,
/// slightly inset from the bar edges, radius `panelButtonRadius`
/// (6) absent a per-widget `widgetGeom` radius override.
pub const FILL_H_PX: f32 = 24.0;
pub const FILL_RADIUS_PX: f32 = 6.0;

/// The G9 fill rect `(x, y, w, h, colour)` drawn behind the media
/// content, or `None` when G9 has no widget fill. QML suppresses
/// the slot fill surface for `gpuiReserved` G9 under the gate, so
/// GPUI owns drawing it: without the rect the fill-aware contrast
/// content colour (e.g. `paper` on a light fill) renders on the
/// transparent surface and is unreadable (M3, round 3).
pub fn media_fill_rect(
    palette: &BarPalette,
    win_w: f32,
    win_h: f32,
    content_w: f32,
) -> Option<(f32, f32, f32, f32, u32)> {
    let fill = palette.fill_color("G9")?;
    let w = content_w.min(win_w);
    let x = ((win_w - w) / 2.0).max(0.0);
    let y = ((win_h - FILL_H_PX) / 2.0).max(0.0);
    Some((x, y, w, FILL_H_PX, fill))
}

/// The G9 fill rect element. Render builds it first (via
/// `ordered_fill_layers`) so it paints and hit-tests behind the
/// transport glyphs/title/EQ it backs: GPUI has no z-index, and
/// appending it last (the round-3 bug) covered the content with
/// an opaque rect and stole the glyph clicks.
fn media_fill_element(rect: (f32, f32, f32, f32, u32)) -> gpui::Div {
    let (x, y, w, h, colour) = rect;
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(FILL_RADIUS_PX))
        .bg(rgba(colour))
}

/// One band level, ported from `MprisWidget.qml` `feedLevel(lo, hi)`:
/// mean of the cava bins in range, `pow(0.7)`, clamped `[EQ_REST, 1]`.
pub fn feed_level(levels: &[f32], lo: usize, hi: usize) -> f32 {
    if levels.is_empty() {
        return EQ_REST;
    }
    let hi = hi.min(levels.len());
    if lo >= hi {
        return EQ_REST;
    }
    let sum: f32 = levels[lo..hi].iter().sum();
    let mean = sum / (hi - lo) as f32;
    mean.powf(0.7).clamp(EQ_REST, 1.0)
}

#[derive(Debug, Clone, PartialEq)]
enum MarqueePhase {
    HoldStart(u32),
    Scroll,
    HoldEnd(u32),
}

/// Timer-stepped marquee: no animation object, so nothing asks the
/// compositor for a frame between steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Marquee {
    overflow_px: f32,
    x: f32,
    phase: MarqueePhase,
}

impl Default for Marquee {
    fn default() -> Self {
        Self {
            overflow_px: 0.0,
            x: 0.0,
            phase: MarqueePhase::HoldStart(MARQUEE_HOLD_START_TICKS),
        }
    }
}

impl Marquee {
    pub fn reset(&mut self, overflow_px: f32) {
        self.overflow_px = overflow_px.max(0.0);
        self.x = 0.0;
        self.phase = MarqueePhase::HoldStart(MARQUEE_HOLD_START_TICKS);
    }

    /// Advance one 50 ms step. Returns true only when `x` changed
    /// (a render is warranted); holds return false.
    pub fn step(&mut self) -> bool {
        if self.overflow_px <= 0.0 {
            return false;
        }
        match self.phase {
            MarqueePhase::HoldStart(left) => {
                if left > 1 {
                    self.phase = MarqueePhase::HoldStart(left - 1);
                } else {
                    self.phase = MarqueePhase::Scroll;
                }
                false
            }
            MarqueePhase::Scroll => {
                self.x = (self.x - MARQUEE_PX_PER_STEP).max(-self.overflow_px);
                if self.x <= -self.overflow_px {
                    self.phase = MarqueePhase::HoldEnd(MARQUEE_HOLD_END_TICKS);
                }
                true
            }
            MarqueePhase::HoldEnd(left) => {
                if left > 0 {
                    self.phase = MarqueePhase::HoldEnd(left - 1);
                    false
                } else {
                    self.x = 0.0;
                    self.phase = MarqueePhase::HoldStart(MARQUEE_HOLD_START_TICKS);
                    true
                }
            }
        }
    }

    pub fn x(&self) -> f32 {
        self.x
    }

    pub fn scrolling(&self) -> bool {
        self.overflow_px > 0.0
    }
}

/// Bar media segment state. `playing: None` means no bar-media frame
/// has arrived yet (title-only mode); EQ rests, marquee holds still.
#[derive(Debug, Clone, Default)]
pub struct BarMediaState {
    pub title: String,
    pub artist: String,
    pub playing: Option<bool>,
    /// Raw 40-bin cava levels from the bar-media publisher. Stored
    /// on arrival; sampled into `sampled` only by `tick`.
    pub levels: Vec<f32>,
    /// Tick-sampled, pixel-quantized EQ heights actually rendered.
    pub sampled: [f32; 3],
    /// Reduce-motion / pill-frozen: marquee static, EQ at rest.
    /// Default true (motion allowed) — the reduce=false path is the
    /// one this slice exists to fix.
    pub motion_allowed: bool,
    pub marquee: Marquee,
    /// Additive `bar-media` fields (`canPrev`/`canNext`): the
    /// selected player's `canGoPrevious`/`canGoNext`, driving the
    /// QML glyph dimming (content @0.7 enabled, @0.22 disabled).
    /// `None` until the first frame pushes them: unknown renders
    /// neutral (@0.45), never silently enabled.
    pub can_prev: Option<bool>,
    pub can_next: Option<bool>,
    /// Title clip width from `qsbar.mprisTitleWidth` (QML clamp
    /// 88..400); drives the clip, marquee and input region.
    pub title_clip_px: f32,
    /// `qsbar.mprisBarStyle == "full"`: render the muse row.
    pub mpris_full: bool,
    /// Tick-sampled muse waveform levels (full row, 24 bands).
    pub muse_sampled: [f32; MUSE_BANDS],
    /// Palette tokens (named-theme/wallpaper chain via settings).
    pub palette: BarPalette,
    /// Bumped on every accepted change; views compare to skip renders.
    pub rev: u64,
    /// Render invocations (bench counter; the view increments it).
    pub renders: u64,
}

impl BarMediaState {
    pub fn new() -> Self {
        Self {
            motion_allowed: true,
            sampled: [EQ_REST; 3],
            can_prev: None,
            can_next: None,
            title_clip_px: TITLE_CLIP_PX,
            muse_sampled: [0.04; MUSE_BANDS],
            ..Self::default()
        }
    }

    /// Daemon method for a transport click: the daemon relays it
    /// onto the shell-surface topic as `mpris:<action>`, where
    /// VariantRoot drives `Media.player` — the same sticky pick
    /// Music.qml pushes for display — with the caps gating.
    pub const TRANSPORT_METHOD: &'static str = "music.transport";
    /// Daemon method for a title/EQ/widget click: relayed as the
    /// `mpris` surface toggle, flipping `Theme.mprisVisible` (the
    /// QML MprisPanel) exactly like the QML widget click.
    pub const PANEL_METHOD: &'static str = "music.panel";

    /// Exact transport call args (`previous` / `toggle-playing` /
    /// `next`, the MprisWidget MouseArea verbs).
    pub fn transport_call_args(action: &str) -> Value {
        serde_json::json!({"action": action})
    }

    /// Exact panel-toggle call args: no args; the daemon stamps the
    /// active monitor when it relays the toggle.
    pub fn panel_call_args() -> Value {
        serde_json::json!({})
    }

    /// Apply a daemon `settings` frame: palette chain plus the
    /// media geometry keys (`mprisTitleWidth` clamped 88..400 like
    /// Theme.qml, `mprisBarStyle`). Pure — no file IO; the view
    /// calls `refresh_palette_files` separately on frame arrival.
    /// Returns true on change.
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        let mut changed = self.palette.apply_settings_frame(frame);
        if let Some(q) = frame.get("qsbar") {
            if let Some(n) = q.get("mprisTitleWidth").and_then(Value::as_f64) {
                if n.is_finite() {
                    let w = n.clamp(88.0, 400.0).round() as f32;
                    if w != self.title_clip_px {
                        self.title_clip_px = w;
                        changed = true;
                    }
                }
            }
            if let Some(style) = q.get("mprisBarStyle").and_then(Value::as_str) {
                let full = style == "full";
                if full != self.mpris_full {
                    self.mpris_full = full;
                    changed = true;
                }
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

    /// QML whole-widget `onWheel` skip: wheel up previous, down
    /// next, each gated on the player's advertised cap.
    pub fn wheel_action(
        delta_y: f32,
        can_prev: Option<bool>,
        can_next: Option<bool>,
    ) -> Option<&'static str> {
        if delta_y < 0.0 && can_prev == Some(true) {
            Some("previous")
        } else if delta_y > 0.0 && can_next == Some(true) {
            Some("next")
        } else {
            None
        }
    }

    /// Rendered muse waveform levels: tick-sampled when the feed
    /// is active, else the QML resting level (0.04).
    pub fn muse_bands(&self) -> [f32; MUSE_BANDS] {
        if self.eq_active() {
            self.muse_sampled
        } else {
            [0.04; MUSE_BANDS]
        }
    }

    pub fn label(&self) -> String {
        if self.artist.is_empty() {
            self.title.clone()
        } else if self.title.is_empty() {
            self.artist.clone()
        } else {
            format!("{}  ·  {}", self.title, self.artist)
        }
    }

    /// Apply a daemon `music` topic frame. Returns true when the
    /// visible state changed. Title/artist only; playing/EQ untouched.
    pub fn apply_music_frame(&mut self, frame: &Value) -> bool {
        let title = frame.get("title").and_then(Value::as_str).unwrap_or("");
        let artist = frame.get("artist").and_then(Value::as_str).unwrap_or("");
        if title == self.title && artist == self.artist {
            return false;
        }
        self.title = title.to_string();
        self.artist = artist.to_string();
        self.rev += 1;
        true
    }

    /// Apply a `bar-media` topic frame (additive shape pinned by the
    /// golden test). Every field is optional; absent fields keep the
    /// current value. Returns true when anything visible changed.
    pub fn apply_bar_frame(&mut self, frame: &Value) -> bool {
        let mut changed = false;
        if let Some(t) = frame.get("title").and_then(Value::as_str) {
            if t != self.title {
                self.title = t.to_string();
                changed = true;
            }
        }
        if let Some(a) = frame.get("artist").and_then(Value::as_str) {
            if a != self.artist {
                self.artist = a.to_string();
                changed = true;
            }
        }
        if let Some(p) = frame.get("playing").and_then(Value::as_bool) {
            if self.playing != Some(p) {
                self.playing = Some(p);
                changed = true;
            }
        }
        // Caps: an explicit null (daemon unknown after a player
        // switch) withdraws a known cap back to unknown; an absent
        // key keeps the prior value (older daemon frames).
        match frame.get("canPrev") {
            Some(Value::Bool(b)) => {
                if self.can_prev != Some(*b) {
                    self.can_prev = Some(*b);
                    changed = true;
                }
            }
            Some(Value::Null) if self.can_prev.is_some() => {
                self.can_prev = None;
                changed = true;
            }
            _ => {}
        }
        match frame.get("canNext") {
            Some(Value::Bool(b)) => {
                if self.can_next != Some(*b) {
                    self.can_next = Some(*b);
                    changed = true;
                }
            }
            Some(Value::Null) if self.can_next.is_some() => {
                self.can_next = None;
                changed = true;
            }
            _ => {}
        }
        if let Some(levels) = frame.get("levels").and_then(Value::as_array) {
            // Store only: rendering waits for the 50 ms tick, which
            // samples these into quantized heights. A levels-only
            // frame never counts as a change by itself.
            let next: Vec<f32> = levels
                .iter()
                .filter_map(Value::as_f64)
                .map(|v| (v as f32).clamp(0.0, 1.0))
                .collect();
            if next != self.levels {
                self.levels = next;
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    /// The QML `eqActive` gate (playing ∧ motion ∧ feed present),
    /// minus visibility (the window is unmapped when the bar
    /// stands down).
    pub fn eq_active(&self) -> bool {
        self.playing == Some(true) && self.motion_allowed && !self.levels.is_empty()
    }

    /// The three rendered EQ bar heights: the tick-sampled quantized
    /// heights, or rest unless `eq_active`.
    pub fn eq_bands(&self) -> [f32; 3] {
        if !self.eq_active() {
            return [EQ_REST; 3];
        }
        self.sampled
    }

    /// Quantize one band height to whole pixels of EQ travel, as
    /// QML `sampleEqLevels` does (`round(h * 13) / 13`).
    pub fn quantize_band(level: f32) -> f32 {
        (level * EQ_TRAVEL_PX).round() / EQ_TRAVEL_PX
    }

    /// The shared 50 ms widget tick: sample the latest levels into
    /// quantized heights and step the marquee. Returns true only
    /// when a rendered value changed (heights or marquee offset),
    /// i.e. when a render is warranted.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if self.eq_active() {
            let next =
                EQ_BANDS.map(|(lo, hi)| Self::quantize_band(feed_level(&self.levels, lo, hi)));
            if next != self.sampled {
                self.sampled = next;
                changed = true;
            }
            if self.mpris_full {
                // Muse bands over the same feed (`museLevels`):
                // 24 bands, each a mean over its bin range,
                // pow(0.7) via feed_level, quantized to 1/18.
                let n = self.levels.len();
                let mut muse = [0.04f32; MUSE_BANDS];
                for (i, band) in muse.iter_mut().enumerate() {
                    let lo = i * n / MUSE_BANDS;
                    let hi = (((i + 1) * n) / MUSE_BANDS).max(lo + 1).min(n);
                    let lvl = feed_level(&self.levels, lo, hi);
                    *band = (lvl * 18.0).round() / 18.0;
                }
                if muse != self.muse_sampled {
                    self.muse_sampled = muse;
                    changed = true;
                }
            }
        }
        if self.marquee_step() {
            changed = true;
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    /// Whether the 50 ms tick should be running: while the marquee
    /// scrolls or the EQ is active (the QML `uiTimer` gate).
    pub fn tick_needed(&self) -> bool {
        self.marquee_deadline().is_some() || self.eq_active()
    }

    /// Overflow for the marquee, from an injected text-width measure
    /// (the view measures via the text system; tests pass a width).
    pub fn refresh_marquee(&mut self, label_px_width: f32, clip_px: f32) {
        let overflow = (label_px_width - clip_px + 4.0).max(0.0);
        let want_scroll = overflow > 0.0 && self.playing == Some(true) && self.motion_allowed;
        if want_scroll {
            if (overflow - self.marquee.overflow_px).abs() > 0.5 {
                self.marquee.reset(overflow);
            }
        } else if self.marquee.scrolling() {
            self.marquee.reset(0.0);
        }
    }

    /// One marquee timer step; true means re-render.
    pub fn marquee_step(&mut self) -> bool {
        if self.playing == Some(true) && self.motion_allowed {
            self.marquee.step()
        } else {
            false
        }
    }

    pub fn marquee_deadline(&self) -> Option<Duration> {
        if self.marquee.scrolling() && self.playing == Some(true) && self.motion_allowed {
            Some(Duration::from_millis(MARQUEE_STEP_MS))
        } else {
            None
        }
    }
}

/// Simulated-feed bench used by the tests: apply `frames` bar-media
/// frames at the feed's own cadence and count how many renders the
/// *changes* cause. Levels-only frames store without rendering
/// (the 50 ms tick renders), so this counts title/playing renders;
/// tests add tick renders via `tick()` at the tick cadence. The QML
/// widget under the same feed rendered once per vsync per output
/// because its 80 ms `Behavior` never idles.
#[cfg(test)]
pub fn simulate_feed(state: &mut BarMediaState, frames: &[Value]) -> u64 {
    let mut renders = 0;
    for frame in frames {
        if state.apply_bar_frame(frame) {
            renders += 1;
            state.renders += 1;
        }
    }
    renders
}

// ── GPUI view ─────────────────────────────────────────────────────────

pub type BarState = Rc<RefCell<BarMediaState>>;
type ValueRx = Rc<std::sync::Mutex<mpsc::Receiver<Value>>>;

pub struct BarMediaView {
    state: BarState,
    music_rx: ValueRx,
    bar_rx: Option<ValueRx>,
    settings_rx: ValueRx,
    last_rev: u64,
    /// The 50 ms tick task is live (it clears this when it ends).
    tick_live: bool,
    /// Last input region installed (window w/h + idle/active), so
    /// renders do not re-set it every frame.
    last_region: Option<(f32, f32, bool, u64, bool)>,
}

pub fn bar_enabled() -> bool {
    std::env::var("REDKU_SHELL_UI_BAR").as_deref() == Ok("1")
}

/// Start the subscriptions a bar view needs. With the gate off this
/// spawns nothing (dummy channels, no daemon connection): the QML
/// bar owns the slot and this process must stay out of the way.
/// With the gate on, `music` (title/artist) and `bar-media`
/// (playing/EQ from the daemon publisher) are both subscribed; the
/// subscribe threads retry with backoff while the daemon is down.
pub fn spawn_bar_subscriptions(
    wake: &WakeHub,
) -> (
    mpsc::Receiver<Value>,
    Option<mpsc::Receiver<Value>>,
    mpsc::Receiver<Value>,
) {
    if !bar_enabled() {
        let (_tx, rx) = mpsc::channel();
        let (_tx2, rx2) = mpsc::channel();
        return (rx, None, rx2);
    }
    let (music_tx, music_rx) = mpsc::channel();
    spawn_subscribe("music", music_tx, Some(wake.clone()));
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("bar-media", tx, Some(wake.clone()));
    // Settings frames carry the named-theme palette tokens.
    let (settings_tx, settings_rx) = mpsc::channel();
    spawn_subscribe("settings", settings_tx, Some(wake.clone()));
    (music_rx, Some(rx), settings_rx)
}

impl BarMediaView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarState,
        music_rx: ValueRx,
        bar_rx: Option<ValueRx>,
        settings_rx: ValueRx,
        wake_hub: WakeHub,
    ) -> Self {
        let mut wake = wake_hub.subscribe();
        // Frame arrivals only: `poll` stores levels and spawns the
        // 50 ms tick task while the tick is needed (EQ active or
        // marquee scrolling); the task samples + steps and notifies
        // only on change. A dedicated 50 ms timer, not the shared
        // 16 ms slide pacer, whose unconditional notify would still
        // render at 62 fps.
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
            music_rx,
            bar_rx,
            settings_rx,
            last_rev: 0,
            tick_live: false,
            last_region: None,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Ok(rx) = self.music_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    changed |= self.state.borrow_mut().apply_music_frame(&frame);
                }
            }
        }
        if let Some(bar_rx) = &self.bar_rx {
            if let Ok(rx) = bar_rx.lock() {
                while let Ok(frame) = rx.try_recv() {
                    if frame != Value::Null {
                        changed |= self.state.borrow_mut().apply_bar_frame(&frame);
                    }
                }
            }
        }
        let mut saw_settings = false;
        if let Ok(rx) = self.settings_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    saw_settings = true;
                    changed |= self.state.borrow_mut().apply_settings_frame(&frame);
                }
            }
        }
        if saw_settings {
            // Wallpaper palette re-read on settings-frame arrival
            // only (no polling): a wallpaper swap that also writes
            // settings lands here; the first frame covers startup.
            changed |= self.state.borrow_mut().refresh_palette_files();
        }
        {
            // Slice-level width estimate (12 px monospace ≈ 7.2 px per
            // char); the cutover must measure via the text system.
            let mut st = self.state.borrow_mut();
            let label = st.label();
            let est = label.chars().count() as f32 * 7.2;
            let clip = st.title_clip_px;
            st.refresh_marquee(est, clip);
        }
        self.ensure_tick_task(cx);
        let rev = self.state.borrow().rev;
        if changed || rev != self.last_rev {
            self.last_rev = rev;
            cx.notify();
        }
    }

    /// Spawn the shared 50 ms tick while needed (EQ active or
    /// marquee scrolling). The task ticks on a 50 ms timer, samples
    /// levels and steps the marquee via `tick`, notifies only on
    /// change, and ends itself (clearing `tick_live`) once the tick
    /// is no longer needed. Timer wakeups without a change cost no
    /// render.
    fn ensure_tick_task(&mut self, cx: &mut Context<Self>) {
        if self.tick_live || !self.state.borrow().tick_needed() {
            return;
        }
        self.tick_live = true;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            executor.timer(Duration::from_millis(MARQUEE_STEP_MS)).await;
            let keep = this.update(cx, |view, cx| {
                let changed = view.state.borrow_mut().tick();
                let needed = view.state.borrow().tick_needed();
                if changed {
                    cx.notify();
                }
                if !needed {
                    view.tick_live = false;
                }
                needed
            });
            match keep {
                Ok(true) => continue,
                _ => break,
            }
        })
        .detach();
    }
}

/// One transport glyph cell: 13px Material glyph, pointing-hand
/// cursor, left-click relays the MPRIS verb through the daemon
/// (`music.transport` -> shell-surface `mpris:<action>` ->
/// VariantRoot -> MprisSelect player), exactly the QML glyph
/// MouseArea actions. The click stops propagation so the
/// whole-widget panel fallback behind it does not also fire.
fn transport_glyph(
    cx: &mut Context<BarMediaView>,
    glyph: &'static str,
    color: u32,
    action: &'static str,
) -> gpui::Div {
    div()
        .w(px(TRANSPORT_PX))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .font(icon_font())
        .text_size(px(TRANSPORT_PX))
        .text_color(rgba(color))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |_this, _event, _window, cx| {
                cx.stop_propagation();
                spawn_daemon_call(
                    cx,
                    BarMediaState::TRANSPORT_METHOD,
                    BarMediaState::transport_call_args(action),
                );
            }),
        )
        .child(glyph)
}

/// Attach the panel-toggle handlers (left and right, QML parity)
/// shared by the title clip, the EQ box, the idle note and the
/// whole-widget fallback: each flips `root.mprisVisible` through
/// the daemon relay. `stop_propagation` keeps a child click from
/// also firing the outer fallback (a double toggle would cancel).
fn attach_panel_toggle<E: 'static>(el: gpui::Div, cx: &mut Context<E>) -> gpui::Div {
    el.on_mouse_down(
        gpui::MouseButton::Left,
        cx.listener(|_this, _event, _window, cx| {
            cx.stop_propagation();
            spawn_daemon_call(
                cx,
                BarMediaState::PANEL_METHOD,
                BarMediaState::panel_call_args(),
            );
        }),
    )
    .on_mouse_down(
        gpui::MouseButton::Right,
        cx.listener(|_this, _event, _window, cx| {
            cx.stop_propagation();
            spawn_daemon_call(
                cx,
                BarMediaState::PANEL_METHOD,
                BarMediaState::panel_call_args(),
            );
        }),
    )
}

/// Attach the QML whole-widget wheel skip: wheel up/down sends
/// previous/next through the transport relay, gated on the caps
/// the player advertised (`wheel_action`).
fn attach_wheel_skip(el: gpui::Div, cx: &mut Context<BarMediaView>) -> gpui::Div {
    el.on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _window, cx| {
        let delta_y = match event.delta {
            gpui::ScrollDelta::Pixels(p) => f32::from(p.y),
            gpui::ScrollDelta::Lines(p) => p.y,
        };
        let (can_prev, can_next) = {
            let s = this.state.borrow();
            (s.can_prev, s.can_next)
        };
        if let Some(action) = BarMediaState::wheel_action(delta_y, can_prev, can_next) {
            cx.stop_propagation();
            spawn_daemon_call(
                cx,
                BarMediaState::TRANSPORT_METHOD,
                BarMediaState::transport_call_args(action),
            );
        }
    }))
}

impl Render for BarMediaView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Draw only: sampling and marquee stepping happen in the
        // 50 ms tick task, which notifies only on change.
        let mut state = self.state.borrow_mut();
        state.renders += 1;
        let label = state.label();
        let palette = state.palette.clone();
        let win_w = f32::from(window.viewport_size().width);
        let win_h = f32::from(window.viewport_size().height);
        let idle = label.is_empty();
        let clip_px = state.title_clip_px;
        let full = state.mpris_full;
        // Input region: the rendered widget rect (28px row centred
        // in the strip), or the centred idle-note cell. The window
        // otherwise stays click-through to the QML bar beneath.
        let region_key = (win_w, win_h, idle, clip_px as u64, full);
        if self.last_region != Some(region_key) {
            self.last_region = Some(region_key);
            let (x, w) = if idle {
                let cell = IDLE_PX + 16.0;
                (((win_w - cell) / 2.0).max(0.0), cell)
            } else if full {
                let slot = media_slot_width(&state);
                let x = ((win_w - slot) / 2.0).max(0.0);
                (x, slot.min(win_w - x))
            } else {
                // The QML widget rect centred in its slot (the row
                // is centred, so the region follows it); in the
                // legacy wide placement the tail stays click-through.
                let x = media_row_x(win_w, clip_px);
                (
                    x,
                    (media_content_width(clip_px) + 2.0 * CONTENT_INSET_PX).min(win_w - x),
                )
            };
            let y = ((win_h - WIDGET_H) / 2.0).max(0.0);
            window.set_input_region(Some(&[Bounds::new(
                point(px(x), px(y)),
                Size::new(px(w), px(WIDGET_H)),
            )]));
        }
        // G9 fill surface (M3): drawn behind the content when G9
        // has a widget fill; QML suppresses its slot surface under
        // the gate for this gpuiReserved slot. The idle branch
        // backs only the idle-note cell, the other branches the
        // full slot width.
        let fill_content_w = if idle {
            IDLE_PX + 16.0
        } else {
            media_slot_width(&state)
        };
        let fill_rect = media_fill_rect(&palette, win_w, win_h, fill_content_w);
        if idle {
            // Idle: the single music-note glyph (content @0.45),
            // clickable to open the no-song panel (QML idleNote).
            // The fill layer builds first, behind the glyph.
            let mut root = div()
                .relative()
                .size_full()
                .flex()
                .items_center()
                .justify_center();
            for layer in ordered_fill_layers(fill_rect.is_some()) {
                root = match layer {
                    PaintLayer::Fill => root.child(media_fill_element(
                        fill_rect.expect("fill layer implies a fill rect"),
                    )),
                    PaintLayer::Content => root.child(attach_panel_toggle(
                        div()
                            .cursor_pointer()
                            .font(icon_font())
                            .text_size(px(IDLE_PX))
                            .text_color(rgba(BarPalette::at(
                                palette.content_color("G9", palette.ink),
                                0.45,
                            )))
                            .child(GLYPH_IDLE),
                        cx,
                    )),
                };
            }
            return root.into_any();
        }
        let bands = state.eq_bands();
        let x = state.marquee.x();
        let playing = state.playing == Some(true);
        // QML colours: content = widgetContentColor(G9, ink);
        // accent = widgetHasFill(G9) ? content : seal (the play
        // glyph and EQ bars ride accent, prev/next/title content).
        let content = palette.content_color("G9", palette.ink);
        let accent = palette.accent_color("G9", content);
        if full {
            // FULL muse row (MprisWidget.qml fullRow): vinyl disc,
            // 24-band centred waveform, transport mark — 144px core
            // centred in the slot. The vinyl does not spin (GPUI
            // has no cheap rotation here); the paused mark is the
            // play glyph where QML draws a canvas triangle.
            let muse = state.muse_bands();
            let mut wave = Some(
                div()
                    .relative()
                    .w(px(MUSE_WAVE_W))
                    .h(px(MUSE_WAVE_H))
                    .children(
                        muse.iter()
                            .enumerate()
                            .map(|(i, lvl)| {
                                let h = 2.0 + lvl * 18.0;
                                div()
                                    .absolute()
                                    .left(px(i as f32 * (MUSE_WAVE_W / MUSE_BANDS as f32)))
                                    .top(px((MUSE_WAVE_H - h) / 2.0))
                                    .w(px(MUSE_BAND_W))
                                    .h(px(h))
                                    .rounded(px(1.0))
                                    .bg(rgba(accent))
                            })
                            .collect::<Vec<_>>(),
                    ),
            );
            let mut mark = Some(if playing {
                div()
                    .flex()
                    .flex_row()
                    .gap(px(3.0))
                    .child(
                        div()
                            .w(px(3.0))
                            .h(px(10.0))
                            .rounded(px(1.0))
                            .bg(rgba(accent)),
                    )
                    .child(
                        div()
                            .w(px(3.0))
                            .h(px(10.0))
                            .rounded(px(1.0))
                            .bg(rgba(accent)),
                    )
            } else {
                div()
                    .font(icon_font())
                    .text_size(px(TRANSPORT_PX))
                    .text_color(rgba(accent))
                    .child(GLYPH_PLAY)
            });
            // Fill first, content after: the rect paints and
            // hit-tests behind the muse row it backs.
            let mut muse_row = div()
                .relative()
                .size_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(7.0));
            for layer in ordered_fill_layers(fill_rect.is_some()) {
                muse_row = match layer {
                    PaintLayer::Fill => muse_row.child(media_fill_element(
                        fill_rect.expect("fill layer implies a fill rect"),
                    )),
                    PaintLayer::Content => muse_row
                        .child(
                            div()
                                .w(px(18.0))
                                .h(px(18.0))
                                .rounded(px(9.0))
                                .border_1()
                                .border_color(rgba(accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .w(px(3.0))
                                        .h(px(3.0))
                                        .rounded(px(1.5))
                                        .bg(rgba(accent)),
                                ),
                        )
                        .child(wave.take().expect("content layer built once"))
                        .child(mark.take().expect("content layer built once")),
                };
            }
            return attach_wheel_skip(attach_panel_toggle(muse_row, cx), cx).into_any();
        }
        let toggle_glyph = if playing { GLYPH_PAUSE } else { GLYPH_PLAY };
        let cap_alpha = |can: Option<bool>| match can {
            Some(true) => 0.7,
            Some(false) => 0.22,
            None => 0.45,
        };
        let prev_color = BarPalette::at(content, cap_alpha(state.can_prev));
        let next_color = BarPalette::at(content, cap_alpha(state.can_next));
        // Default row (MprisWidget.qml): prev / play-pause / next /
        // marquee title / EQ, 4px spacing, centred in the slot.
        // Transport clicks stop propagation; every other click on
        // the widget (title, EQ, padding, right button) toggles
        // the QML music panel through the daemon relay.
        // Fill first, content after: the rect paints and
        // hit-tests behind the glyphs/title/EQ it backs, so
        // transport clicks still reach the glyphs and only the
        // root panel toggle catches background clicks.
        let mut row = div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(ROW_SPACING_PX));
        for layer in ordered_fill_layers(fill_rect.is_some()) {
            row = match layer {
                PaintLayer::Fill => row.child(media_fill_element(
                    fill_rect.expect("fill layer implies a fill rect"),
                )),
                PaintLayer::Content => row
                    .child(transport_glyph(cx, GLYPH_PREV, prev_color, "previous"))
                    .child(transport_glyph(cx, toggle_glyph, accent, "toggle-playing"))
                    .child(transport_glyph(cx, GLYPH_NEXT, next_color, "next"))
                    .child(
                        div()
                            .w(px(clip_px))
                            .overflow_hidden()
                            .cursor_pointer()
                            .child(
                                div()
                                    // x is <= 0 while scrolling (QML text x): a
                                    // negative margin shifts the text left inside
                                    // the clip. (-x shifted it right, blanking the
                                    // clip for the whole scroll phase.)
                                    .ml(px(x))
                                    .whitespace_nowrap()
                                    .font(mono_font(FontWeight::NORMAL))
                                    .text_size(px(TITLE_PX))
                                    .text_color(rgba(content))
                                    .child(label.clone()),
                            ),
                    )
                    .child(
                        // EQ bars at QML x positions (1.5 + index*5, 3px
                        // wide, 14px box), panel-clickable like QML.
                        div()
                            .relative()
                            .w(px(EQ_BOX_W))
                            .h(px(14.0))
                            .cursor_pointer()
                            .children(
                                bands
                                    .iter()
                                    .enumerate()
                                    .map(|(i, b)| {
                                        div()
                                            .absolute()
                                            .left(px(1.5 + i as f32 * 5.0))
                                            .bottom(px(0.0))
                                            .w(px(3.0))
                                            .h(px((b * 13.0).max(2.0)))
                                            .rounded(px(1.5))
                                            .bg(rgba(accent))
                                    })
                                    .collect::<Vec<_>>(),
                            ),
                    ),
            };
        }
        attach_wheel_skip(attach_panel_toggle(row, cx), cx).into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transport_and_panel_call_args_match_the_relay_contract() {
        // Golden: glyph clicks send music.transport {action} for
        // the three MprisWidget verbs; title/EQ/idle clicks send
        // music.panel {} (daemon stamps the monitor).
        assert_eq!(BarMediaState::TRANSPORT_METHOD, "music.transport");
        assert_eq!(BarMediaState::PANEL_METHOD, "music.panel");
        assert_eq!(
            BarMediaState::transport_call_args("previous"),
            json!({"action": "previous"})
        );
        assert_eq!(
            BarMediaState::transport_call_args("toggle-playing"),
            json!({"action": "toggle-playing"})
        );
        assert_eq!(
            BarMediaState::transport_call_args("next"),
            json!({"action": "next"})
        );
        assert_eq!(BarMediaState::panel_call_args(), json!({}));
    }

    #[test]
    fn glyph_and_size_tokens_match_mpris_widget() {
        // MprisWidget.qml IconText glyphs + pixel sizes, verified
        // against the QML source bytes.
        assert_eq!(GLYPH_PREV, "\u{e045}"); // skip_previous
        assert_eq!(GLYPH_PLAY, "\u{e034}"); // play_arrow
        assert_eq!(GLYPH_PAUSE, "\u{e037}"); // pause
        assert_eq!(GLYPH_NEXT, "\u{e044}"); // skip_next
        assert_eq!(GLYPH_IDLE, "\u{e405}"); // music_note
        assert_eq!(TRANSPORT_PX, 13.0);
        assert_eq!(TITLE_PX, 12.0);
        assert_eq!(IDLE_PX, 15.0);
        // Default row at the user's 116px clip: 3*13 + 4*4 + 116 +
        // 16 = 187 content, +2*9 insets = 205 slot (bar_geom).
        assert_eq!(media_content_width(116.0), 187.0);
        assert_eq!(
            media_content_width(TITLE_CLIP_PX) + 2.0 * CONTENT_INSET_PX,
            205.0
        );
    }

    #[test]
    fn g9_fill_rect_drawn_only_with_fill_behind_contrast_content() {
        // M3 (round 3): a G9 fill style must produce the fill rect
        // the contrast content colour is painted on (24px high,
        // centred, slot content width); no fill -> no rect.
        let mut filled = BarPalette::default();
        filled.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G9~color01~fill~auto"
        }}));
        assert!(filled.widget_has_fill("G9"));
        let rect = media_fill_rect(&filled, 205.0, 33.0, 205.0)
            .expect("G9 fill must draw its surface behind the content");
        assert_eq!(rect.0, 0.0);
        assert_eq!(rect.1, 4.5, "24px fill centred in the 33px strip");
        assert_eq!(rect.2, 205.0);
        assert_eq!(rect.3, 24.0);
        // The rect colour is the assigned fill QML paints
        // (color01), and the content colour is its contrast.
        assert_eq!(rect.4, filled.fill_color("G9").expect("fill colour"));
        // Paint/hit order (M3): the render loops build the fill
        // layer before the content layer, so the opaque rect
        // cannot cover the glyphs or steal their clicks.
        assert_eq!(
            ordered_fill_layers(media_fill_rect(&filled, 205.0, 33.0, 205.0).is_some()),
            vec![PaintLayer::Fill, PaintLayer::Content]
        );
        let plain = BarPalette::default();
        assert_eq!(media_fill_rect(&plain, 205.0, 33.0, 205.0), None);
        assert_eq!(
            ordered_fill_layers(media_fill_rect(&plain, 205.0, 33.0, 205.0).is_some()),
            vec![PaintLayer::Content]
        );
    }

    #[test]
    fn bar_frame_can_prev_next_are_additive_and_deduped() {
        let mut s = BarMediaState::new();
        assert_eq!(s.can_prev, None, "unknown until a frame says otherwise");
        assert_eq!(s.can_next, None);
        assert!(s.apply_bar_frame(&json!({"title": "T", "canPrev": false})));
        assert_eq!(s.can_prev, Some(false));
        assert_eq!(s.can_next, None);
        // Identical resend: no change.
        assert!(!s.apply_bar_frame(&json!({"canPrev": false})));
        // Absent fields keep prior values (older daemon frames).
        assert!(s.apply_bar_frame(&json!({"canNext": false, "playing": true})));
        assert_eq!(s.can_prev, Some(false));
        assert_eq!(s.can_next, Some(false));
        // Explicit null (daemon unknown after a player switch) must
        // withdraw a known cap back to unknown, not leave the stale
        // Some(false) dimming in place (M2 round-3).
        assert!(s.apply_bar_frame(&json!({"canPrev": null, "canNext": null})));
        assert_eq!(s.can_prev, None, "null cap must withdraw to unknown");
        assert_eq!(s.can_next, None, "null cap must withdraw to unknown");
        assert!(!s.apply_bar_frame(&json!({"canPrev": null})));
    }

    #[test]
    fn settings_frame_drives_title_clip_and_full_style() {
        // M6: clip follows qsbar.mprisTitleWidth (QML clamp 88..400)
        // and mprisBarStyle full selects the muse row geometry.
        let mut s = BarMediaState::new();
        assert_eq!(s.title_clip_px, 116.0);
        assert!(!s.mpris_full);
        assert!(s.apply_settings_frame(&json!({"qsbar": {"mprisTitleWidth": 88}})));
        assert_eq!(s.title_clip_px, 88.0);
        assert!(s.apply_settings_frame(&json!({"qsbar": {"mprisTitleWidth": 9999}})));
        assert_eq!(s.title_clip_px, 400.0, "clamped like Theme.qml");
        assert!(!s.apply_settings_frame(&json!({"qsbar": {"mprisTitleWidth": 9999}})));
        assert!(s.apply_settings_frame(&json!({"qsbar": {"mprisBarStyle": "full"}})));
        assert!(s.mpris_full);
        assert_eq!(
            media_slot_width(&s),
            162.0,
            "full muse core 144 + 18 insets"
        );
        assert!(s.apply_settings_frame(
            &json!({"qsbar": {"mprisBarStyle": "default", "mprisTitleWidth": 140}})
        ));
        assert!(!s.mpris_full);
        assert_eq!(media_slot_width(&s), media_content_width(140.0) + 18.0);
    }

    #[test]
    fn media_row_is_centred_in_its_slot() {
        // QML defaultRow anchors.centerIn; at the user's geometry
        // (205 slot, 116 clip) the widget rect exactly fills the
        // slot (the 9px content inset is inside it).
        assert_eq!(media_row_x(205.0, 116.0), 0.0);
        assert_eq!(media_row_x(300.0, 116.0), 47.5);
        assert_eq!(media_row_x(162.0, 116.0), 0.0, "never negative");
    }

    #[test]
    fn wheel_skip_gated_on_caps() {
        // QML whole-widget onWheel: up = previous, down = next,
        // only when the player advertises the verb.
        assert_eq!(
            BarMediaState::wheel_action(-1.0, Some(true), Some(true)),
            Some("previous")
        );
        assert_eq!(
            BarMediaState::wheel_action(1.0, Some(true), Some(true)),
            Some("next")
        );
        assert_eq!(
            BarMediaState::wheel_action(-1.0, Some(false), Some(true)),
            None
        );
        assert_eq!(BarMediaState::wheel_action(1.0, Some(true), None), None);
        assert_eq!(
            BarMediaState::wheel_action(0.0, Some(true), Some(true)),
            None
        );
    }

    #[test]
    fn muse_bands_match_full_row_anatomy() {
        // Full row: 24 waveform bands over the 40-bin feed
        // (MprisWidget museBands), heights 2 + lvl*18.
        let mut s = BarMediaState::new();
        s.apply_settings_frame(&json!({"qsbar": {"mprisBarStyle": "full"}}));
        s.apply_bar_frame(&json!({"playing": true, "levels": vec![0.5; 40]}));
        assert!(s.tick(), "full row samples muse bands on the tick");
        let bands = s.muse_bands();
        assert_eq!(bands.len(), 24);
        for b in bands {
            assert!((b - 0.6155).abs() < 0.08, "band {b} near feedLevel(0.5)");
        }
    }

    #[test]
    fn settings_frame_updates_palette_only_on_named_themes() {
        let mut s = BarMediaState::new();
        assert!(!s.apply_settings_frame(&json!({"qsbar": {}})));
        assert!(s.apply_settings_frame(&json!({"themePalette": {
            "onSurface": "#dde3ee", "primary": "#7aa2f7", "surface": "#181616"
        }})));
        assert_eq!(s.palette.ink, 0xdde3eeff);
        assert_eq!(s.palette.accent, 0x7aa2f7ff);
        assert!(!s.apply_settings_frame(&json!({"themePalette": {
            "onSurface": "#dde3ee", "primary": "#7aa2f7", "surface": "#181616"
        }})));
    }

    #[test]
    fn music_frame_sets_title_and_dedupes() {
        let mut s = BarMediaState::new();
        let frame = json!({"title": "Song", "artist": "Band", "artStatus": "ok"});
        assert!(s.apply_music_frame(&frame));
        assert_eq!(s.label(), "Song  ·  Band");
        // Identical resend: no change, no render.
        assert!(!s.apply_music_frame(&frame));
        // Playing/EQ untouched by the music topic.
        assert_eq!(s.playing, None);
        assert_eq!(s.eq_bands(), [EQ_REST; 3]);
    }

    #[test]
    fn bar_frame_golden_shape() {
        // The daemon publisher contract (slice 2): additive fields,
        // levels clamped to [0,1], absent fields keep prior values.
        let mut s = BarMediaState::new();
        assert!(s.apply_bar_frame(&json!({
            "title": "T", "artist": "A", "playing": true,
            "levels": [0.5, 1.4, -0.2]
        })));
        assert_eq!(s.playing, Some(true));
        assert_eq!(s.levels, vec![0.5, 1.0, 0.0]);
        assert!(!s.apply_bar_frame(&json!({"playing": true})));
        assert_eq!(s.title, "T");
    }

    #[test]
    fn eq_bands_port_qml_feed_level() {
        // 40 bins all at 0.5: mean 0.5, pow(0.7) ≈ 0.6155 per band,
        // quantized by the tick to round(0.6155*13)/13 = 8/13 ≈ 0.6154.
        // Before any tick the sampled heights still rest.
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "levels": vec![0.5; 40]}));
        assert_eq!(s.eq_bands(), [EQ_REST; 3], "levels alone never render");
        assert!(s.tick(), "first tick samples the heights");
        for b in s.eq_bands() {
            assert!((b - 8.0 / 13.0).abs() < 0.001, "band {b}");
        }
        assert!(!s.tick(), "steady levels: second tick commits nothing");
        // Paused: rest, even with a live feed.
        s.apply_bar_frame(&json!({"playing": false}));
        assert_eq!(s.eq_bands(), [EQ_REST; 3]);
        // Playing but reduce-motion: rest (no animation clock either).
        s.apply_bar_frame(&json!({"playing": true}));
        s.motion_allowed = false;
        assert_eq!(s.eq_bands(), [EQ_REST; 3]);
        // No feed yet (title-only mode): rest.
        let mut t = BarMediaState::new();
        t.apply_bar_frame(&json!({"playing": true}));
        assert_eq!(t.eq_bands(), [EQ_REST; 3]);
    }

    #[test]
    fn marquee_steps_at_20fps_with_qml_holds() {
        let mut m = Marquee::default();
        m.reset(100.0);
        // 2 s start hold = 40 steps, none moves x.
        for _ in 0..40 {
            assert!(!m.step());
            assert_eq!(m.x(), 0.0);
        }
        // Scroll: 100 px at 2.5 px/step = 40 moving steps.
        let mut moving = 0;
        while m.step() {
            moving += 1;
            if moving == 40 {
                break;
            }
        }
        assert_eq!(moving, 40);
        assert_eq!(m.x(), -100.0);
        // 0.9 s tail hold = 18 steps, then one reset step home.
        for _ in 0..18 {
            assert!(!m.step());
        }
        assert!(m.step());
        assert_eq!(m.x(), 0.0);
        // No overflow: never moves.
        let mut z = Marquee::default();
        for _ in 0..100 {
            assert!(!z.step());
        }
    }

    #[test]
    fn marquee_gated_on_playing_and_motion() {
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"title": "Long ".repeat(30), "playing": false}));
        s.refresh_marquee(600.0, TITLE_CLIP_PX);
        assert!(!s.marquee.scrolling(), "paused: no scroll");
        s.apply_bar_frame(&json!({"playing": true}));
        s.refresh_marquee(600.0, TITLE_CLIP_PX);
        assert!(s.marquee.scrolling(), "playing: scrolls");
        s.motion_allowed = false;
        s.refresh_marquee(600.0, TITLE_CLIP_PX);
        assert!(!s.marquee.scrolling(), "reduce-motion: static");
        assert_eq!(s.marquee.x(), 0.0);
    }

    /// Count renders over `ticks` 50 ms ticks, spreading `frames`
    /// evenly across the ticks as a 30 fps feed would arrive.
    /// Renders = apply-changes (title/playing) + tick changes
    /// (sampled heights / marquee offset).
    fn feed_and_tick_renders(s: &mut BarMediaState, frames: &[Value], ticks: usize) -> u64 {
        let mut renders = 0u64;
        for t in 0..ticks {
            let lo = t * frames.len() / ticks.max(1);
            let hi = ((t + 1) * frames.len()) / ticks.max(1);
            for frame in &frames[lo..hi] {
                if s.apply_bar_frame(frame) {
                    renders += 1;
                }
            }
            if s.tick() {
                renders += 1;
            }
        }
        renders
    }

    #[test]
    fn render_count_feed_vs_vsync() {
        // Render-count bench: 10 s of 30 fps EQ feed (300 frames,
        // all distinct) + a scrolling marquee, ticked at 20 Hz.
        // The QML widget renders per vsync while its Behavior is
        // in flight: 540/s on DP-1.
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "title": "T"}));
        s.refresh_marquee(600.0, TITLE_CLIP_PX);
        let frames: Vec<Value> = (0..300)
            .map(|i| json!({"playing": true, "levels": vec![((i % 10) as f32) / 10.0; 40]}))
            .collect();
        // 200 ticks (20 Hz for 10 s) bound every render source:
        // levels-only applies render nothing, ticks render at most
        // once each (sampled heights and/or marquee step).
        let feed_renders = feed_and_tick_renders(&mut s, &frames, 200);
        assert!(
            feed_renders <= 200,
            "10 s of feed+marquee caused {feed_renders} renders, want <=200 ticks"
        );
        let vsync_10s_dp1 = 540 * 10;
        assert!(
            vsync_10s_dp1 >= feed_renders * 10,
            "vsync {vsync_10s_dp1} must be >=10x GPUI renders {feed_renders}"
        );
    }

    #[test]
    fn marquee_and_eq_share_one_50ms_tick() {
        // The bar tick cadence is the QML uiTimer's 50 ms, and EQ
        // sampling quantizes to whole pixels of the 13 px travel.
        assert_eq!(MARQUEE_STEP_MS, 50);
        assert_eq!(EQ_TRAVEL_PX, 13.0);
        assert!((BarMediaState::quantize_band(0.61557) - 8.0 / 13.0).abs() < 1e-6);
        assert_eq!(BarMediaState::quantize_band(1.0), 1.0);
    }

    #[test]
    fn level_frames_alone_render_at_most_20_per_second() {
        // Acceptance: a 30 Hz feed of distinct levels over 1 s
        // (marquee idle), ticked at 20 Hz, causes at most 20
        // renders, not one per frame (30 on the frame-bound design).
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "title": "T"}));
        let frames: Vec<Value> = (0..30)
            .map(|i| json!({"playing": true, "levels": vec![((i % 10) as f32) / 10.0; 40]}))
            .collect();
        let renders = feed_and_tick_renders(&mut s, &frames, 20);
        assert!(
            renders <= 20,
            "30 distinct level frames/1s caused {renders} renders, want <=20"
        );
    }

    #[test]
    fn identical_quantized_heights_render_nothing() {
        // Steady levels sample to the same pixels every tick:
        // exactly one render for the first sample, then zero.
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "title": "T"}));
        let same = json!({"playing": true, "levels": vec![0.25; 40]});
        assert_eq!(simulate_feed(&mut s, &vec![same.clone(); 30]), 0);
        assert!(s.tick(), "first sample renders the heights");
        let idle = feed_and_tick_renders(&mut s, &vec![same; 300], 200);
        println!("bar bench: 300 identical frames/10s steady -> {idle} renders");
        assert_eq!(idle, 0, "identical quantized heights must not re-render");
    }

    #[test]
    fn feed_renders_capped_at_tick_rate_not_vsync() {
        // Numbers: a 30 fps feed sampled on the 50 ms tick commits
        // at most 20 renders/s however distinct the frames are,
        // never one per frame and never per vsync. Prints the count
        // for the evidence log (`--nocapture`).
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true}));
        let distinct: Vec<Value> = (0..300)
            .map(|i| json!({"playing": true, "levels": vec![(i % 97) as f32 / 97.0; 40]}))
            .collect();
        let renders = feed_and_tick_renders(&mut s, &distinct, 200);
        println!("bar bench: 300 distinct 30fps frames/10s, 20Hz tick -> {renders} renders");
        assert!(
            renders <= 200,
            "renders {renders} exceeds 20 Hz ticks over 10 s"
        );
    }
}
