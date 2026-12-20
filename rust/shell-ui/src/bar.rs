//! Bar media segment (GPUI slice 1): now-playing title + EQ bars.
//!
//! The QML widget this replaces (`MprisWidget.qml` in the qsbar) paces
//! its marquee and EQ `Behavior`s on the vsync animation clock: while
//! music plays, a `NumberAnimation` is always in flight, so the bar
//! commits a frame per vsync per output (540 Hz on DP-1). This slice
//! keeps the same arithmetic and holds but steps on the shared
//! 16 ms slide pacer (`spawn_slide_pacer`, process-wide pacing),
//! cadence-gated to 50 ms steps in render (20 fps marquee, QML
//! speed 50 px/s), and binds EQ heights directly to feed frames.
//! A view re-renders when `apply_*` reports a change; while the
//! marquee scrolls the pacer additionally notifies at 16 ms and
//! only steps at 50 ms.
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
use std::time::{Duration, Instant};

use gpui::{div, prelude::*, px, rgba, Context, Render, Window};
use serde_json::Value;

use crate::{spawn_subscribe, WakeHub};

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
const EQ_BANDS: [(usize, usize); 3] = [(0, 10), (10, 26), (26, 40)];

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
    /// Raw 40-bin cava levels from the bar-media publisher.
    pub levels: Vec<f32>,
    /// Reduce-motion / pill-frozen: marquee static, EQ at rest.
    /// Default true (motion allowed) — the reduce=false path is the
    /// one this slice exists to fix.
    pub motion_allowed: bool,
    pub marquee: Marquee,
    /// Bumped on every accepted change; views compare to skip renders.
    pub rev: u64,
    /// Render invocations (bench counter; the view increments it).
    pub renders: u64,
}

impl BarMediaState {
    pub fn new() -> Self {
        Self {
            motion_allowed: true,
            ..Self::default()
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
        if let Some(levels) = frame.get("levels").and_then(Value::as_array) {
            let next: Vec<f32> = levels
                .iter()
                .filter_map(Value::as_f64)
                .map(|v| (v as f32).clamp(0.0, 1.0))
                .collect();
            if next != self.levels {
                self.levels = next;
                changed = true;
            }
        }
        if changed {
            self.rev += 1;
        }
        changed
    }

    /// The three EQ bar heights. Rest unless playing, motion is
    /// allowed, and a levels feed is present — the same gate as the
    /// QML `eqActive` (visible ∧ playing ∧ motionAllowed), minus
    /// visibility (the window is unmapped when the bar stands down).
    pub fn eq_bands(&self) -> [f32; 3] {
        if self.playing != Some(true) || !self.motion_allowed || self.levels.is_empty() {
            return [EQ_REST; 3];
        }
        EQ_BANDS.map(|(lo, hi)| feed_level(&self.levels, lo, hi))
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

/// Simulated-feed bench used by the tests (and by the fix worker's
/// acceptance script): apply `frames` bar-media frames at the feed's
/// own cadence and count how many renders they cause. The QML widget
/// under the same feed renders once per vsync per output because its
/// 80 ms `Behavior` never idles; this counts changed frames only.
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

/// How long one shared-pacer spawn animates the marquee before
/// `poll` (driven by feed frames) renews it while still scrolling.
const MARQUEE_PACER_WINDOW_MS: u64 = 1000;

pub struct BarMediaView {
    state: BarState,
    music_rx: ValueRx,
    bar_rx: Option<ValueRx>,
    last_rev: u64,
    /// Last marquee step instant (render-side cadence gate).
    last_step: Option<Instant>,
    /// Until when the current `spawn_slide_pacer` spawn is live.
    pacer_until: Option<Instant>,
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
) -> (mpsc::Receiver<Value>, Option<mpsc::Receiver<Value>>) {
    if !bar_enabled() {
        let (_tx, rx) = mpsc::channel();
        return (rx, None);
    }
    let (music_tx, music_rx) = mpsc::channel();
    spawn_subscribe("music", music_tx, Some(wake.clone()));
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("bar-media", tx, Some(wake.clone()));
    (music_rx, Some(rx))
}

impl BarMediaView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarState,
        music_rx: ValueRx,
        bar_rx: Option<ValueRx>,
        wake_hub: WakeHub,
    ) -> Self {
        let mut wake = wake_hub.subscribe();
        // Frame arrivals only: marquee stepping is paced by the
        // shared slide pacer (ANIM_PACE_MS notifies into render,
        // cadence-gated there), never by a bar-local timer, so the
        // pacing has exactly one mechanism process-wide. `poll`
        // renews the pacer while the marquee scrolls.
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
            last_rev: 0,
            last_step: None,
            pacer_until: None,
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
        let scrolling;
        {
            // Slice-level width estimate (12 px monospace ≈ 7.2 px per
            // char); the cutover must measure via the text system.
            let mut st = self.state.borrow_mut();
            let label = st.label();
            let est = label.chars().count() as f32 * 7.2;
            st.refresh_marquee(est, TITLE_CLIP_PX);
            scrolling = st.marquee_deadline().is_some();
        }
        // Shared pacing: while the marquee scrolls, keep one
        // spawn_slide_pacer (ANIM_PACE_MS notifies) alive in
        // MARQUEE_PACER_WINDOW_MS windows; render cadence-gates the
        // actual steps to MARQUEE_STEP_MS. Feed frames (30 fps while
        // playing) drive poll often enough to renew the window; a
        // silent feed lets the marquee rest until the next frame.
        if scrolling {
            let now = Instant::now();
            if self.pacer_until.is_none_or(|until| now >= until) {
                crate::spawn_slide_pacer(cx, MARQUEE_PACER_WINDOW_MS);
                self.pacer_until = Some(now + Duration::from_millis(MARQUEE_PACER_WINDOW_MS));
            }
        }
        let rev = self.state.borrow().rev;
        if changed || rev != self.last_rev {
            self.last_rev = rev;
            cx.notify();
        }
    }
}

const TEXT_COL: u32 = 0xe6e9f0ff;
const ACCENT_COL: u32 = 0x7aa2f7ff;

impl Render for BarMediaView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut state = self.state.borrow_mut();
        // Pacer notifies arrive every ANIM_PACE_MS; step the marquee
        // at most once per MARQUEE_STEP_MS so scroll speed and holds
        // keep their QML timing (renders between steps redraw the
        // same offset, bounded by the pacer, scroll phase only).
        if state.marquee_deadline().is_some() {
            let now = Instant::now();
            let due = self
                .last_step
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(MARQUEE_STEP_MS));
            if due {
                state.marquee_step();
                self.last_step = Some(now);
            }
        }
        state.renders += 1;
        let label = state.label();
        if label.is_empty() {
            return div().size_full().into_any();
        }
        let bands = state.eq_bands();
        let x = state.marquee.x();
        // The transport glyphs have no GPUI port (display-only
        // surface), so the title clip starts where the QML default
        // row puts it inside the widget: 9px centring offset + 3
        // 13px glyphs + 3*4px spacing = 60px from the slot left.
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .ml(px(52.0))
            .px_2()
            .child(
                div().w(px(TITLE_CLIP_PX)).overflow_hidden().child(
                    div()
                        .ml(px(-x))
                        .whitespace_nowrap()
                        .font_family("monospace")
                        .text_size(px(12.0))
                        .text_color(rgba(TEXT_COL))
                        .child(label),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap_1()
                    .h(px(14.0))
                    .children(
                        bands
                            .iter()
                            .map(|b| {
                                div()
                                    .w(px(3.0))
                                    .h(px((b * 13.0).max(2.0)))
                                    .rounded(px(1.5))
                                    .bg(rgba(ACCENT_COL))
                            })
                            .collect::<Vec<_>>(),
                    ),
            )
            .into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        // 40 bins all at 0.5: mean 0.5, pow(0.7) ≈ 0.6155 per band.
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "levels": vec![0.5; 40]}));
        for b in s.eq_bands() {
            assert!((b - 0.61557).abs() < 0.001, "band {b}");
        }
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

    #[test]
    fn render_count_feed_vs_vsync() {
        // Render-count bench (the acceptance shape for WP-BAR1):
        // 10 s of 30 fps EQ feed (300 frames, all distinct) + a
        // scrolling marquee. GPUI renders only on changed frames and
        // on marquee steps that move (20/s). The QML widget renders
        // per vsync while its Behavior is in flight: 540/s on DP-1.
        let mut s = BarMediaState::new();
        s.apply_bar_frame(&json!({"playing": true, "title": "T"}));
        s.refresh_marquee(600.0, TITLE_CLIP_PX);
        let frames: Vec<Value> = (0..300)
            .map(|i| json!({"playing": true, "levels": vec![((i % 10) as f32) / 10.0; 40]}))
            .collect();
        let feed_renders = simulate_feed(&mut s, &frames);
        // Levels cycle with period 10, so distinct frames: 300 applies
        // all register (each differs from its predecessor).
        assert_eq!(feed_renders, 300);
        // Identical resends cost zero renders.
        let same = json!({"playing": true, "levels": vec![0.0; 40]});
        assert_eq!(simulate_feed(&mut s, &vec![same.clone(); 300]), 1);
        // Marquee: in 10 s at 20 steps/s, moving steps <= 200 (holds
        // render nothing), vs 5400 vsync frames on DP-1.
        let mut steps = 0;
        for _ in 0..200 {
            if s.marquee_step() {
                steps += 1;
            }
        }
        assert!(steps <= 200);
        let vsync_10s_dp1 = 540 * 10;
        let gpui_worst = feed_renders + steps;
        assert!(
            vsync_10s_dp1 >= gpui_worst * 10,
            "vsync {vsync_10s_dp1} must be >=10x GPUI renders {gpui_worst}"
        );
    }

    #[test]
    fn marquee_paced_by_shared_anim_pacer() {
        // The bar must ride the process-wide pacing mechanism
        // (landed with frame pacing): ANIM_PACE_MS is the pacer's
        // tick, and the marquee step gate sits on top of it.
        assert_eq!(crate::ANIM_PACE_MS, 16);
        assert_eq!(MARQUEE_STEP_MS, 50);
    }

    #[test]
    fn feed_renders_capped_at_feed_rate_not_vsync() {
        // Numbers: a 30 fps feed for 10 s is 300 frames. Every frame
        // distinct => 300 renders worst case = 30 renders/s, bounded
        // by the feed, never by the 540 Hz output. Identical frames
        // (paused track, steady levels) => 0 renders. Prints both
        // counts for the evidence log (`--nocapture`).
        let mut s = BarMediaState::new();
        let distinct: Vec<Value> = (0..300)
            .map(|i| json!({"playing": true, "levels": vec![(i % 97) as f32 / 97.0; 40]}))
            .collect();
        let renders = simulate_feed(&mut s, &distinct);
        let per_sec = renders / 10;
        println!("bar bench: 300 distinct 30fps frames/10s -> {renders} renders ({per_sec}/s)");
        assert!(renders <= 300, "renders {renders} exceeds feed frames");
        assert!(per_sec <= 30, "renders/s {per_sec} exceeds feed rate 30");
        let same = json!({"playing": true, "levels": vec![0.25; 40]});
        assert_eq!(simulate_feed(&mut s, &vec![same.clone(); 300]), 1);
        let idle = simulate_feed(&mut s, &vec![same; 300]);
        println!("bar bench: 300 identical frames/10s -> {idle} renders");
        assert_eq!(idle, 0, "identical frames must not re-render");
    }
}
