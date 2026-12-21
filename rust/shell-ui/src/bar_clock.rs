//! Bar clock segment (GPUI slice a): local time, one render per minute.
//!
//! Ports `ClockWidget.qml` in the qsbar: `SystemClock` at
//! `SystemClock.Minutes` precision, `HH:mm` in 24-hour mode or
//! `h:mm AM/PM` otherwise (the `TimeFormat.pattern` strings), a
//! right-click that flips the 24-hour preference through the daemon
//! `settings.patch` call, and a left-click that opens the QML
//! dashboard through the daemon `clock.dashboard` relay onto the
//! shell-surface topic (VariantRoot `openDashboard`), exactly the
//! QML `activated` -> `openDash` path.
//!
//! The view recomputes its text only on a timer armed for the next
//! minute boundary (per second only when the pattern shows seconds,
//! which neither QML pattern does) and notifies solely when the
//! rendered string changes, so an idle clock costs one render a
//! minute and no wakeups in between.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{div, prelude::*, px, rgba, Context, FontWeight, Render, Window};
use serde_json::Value;

use crate::bar_style::{mono_font, BarPalette};
use crate::{spawn_daemon_call, spawn_subscribe, WakeHub};

/// The QML `TimeFormat.pattern` strings, verbatim: the parity test
/// pins them so the GPUI clock cannot drift from the QML contract.
pub fn clock_pattern(is24h: bool, seconds: bool) -> &'static str {
    match (is24h, seconds) {
        (true, true) => "HH:mm:ss",
        (true, false) => "HH:mm",
        (false, true) => "h:mm:ss AP",
        (false, false) => "h:mm AP",
    }
}

/// Whether a QML time pattern shows seconds; tick cadence follows it.
pub fn pattern_has_seconds(pattern: &str) -> bool {
    pattern.contains("ss")
}

/// `ClockWidget.qml` `timeStr`, ported: 24-hour zero-pads the hour,
/// 12-hour drops the pad and appends the meridiem. `epoch_secs` is
/// Unix time; `tz_offset_secs` is the local offset (the process reads
/// it once from `date +%z` at startup, like the notification labels).
pub fn format_clock(epoch_secs: i64, tz_offset_secs: i32, is24h: bool) -> String {
    let day = (epoch_secs + tz_offset_secs as i64).rem_euclid(86400);
    let (hour, minute) = (day / 3600, (day % 3600) / 60);
    if is24h {
        format!("{hour:02}:{minute:02}")
    } else {
        let suffix = if hour < 12 { "AM" } else { "PM" };
        let hour12 = match hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{hour12}:{minute:02} {suffix}")
    }
}

/// Delay until the next tick boundary: the next minute normally, the
/// next second only when the pattern shows seconds. At an exact
/// boundary the next tick is a full period away.
pub fn next_tick_delay(epoch_secs: i64, show_seconds: bool) -> Duration {
    let period: i64 = if show_seconds { 1 } else { 60 };
    let rem = epoch_secs.rem_euclid(period);
    let wait = if rem == 0 { period } else { period - rem };
    Duration::from_secs(wait as u64)
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Clock segment state. `rev` bumps on every accepted change; views
/// compare rendered text to skip renders.
#[derive(Debug, Clone)]
pub struct BarClockState {
    pub is24h: bool,
    pub tz_offset_secs: i32,
    pub text: String,
    /// Palette tokens (named-theme override via settings frames).
    pub palette: BarPalette,
    pub rev: u64,
    /// Render invocations (bench counter; the view increments it).
    pub renders: u64,
}

impl BarClockState {
    pub fn new(tz_offset_secs: i32) -> Self {
        Self {
            is24h: false,
            tz_offset_secs,
            text: String::new(),
            palette: BarPalette::default(),
            rev: 0,
            renders: 0,
        }
    }

    /// Tick cadence follows the configured pattern: seconds only when
    /// the pattern shows them (neither shipped pattern does).
    pub fn show_seconds(&self) -> bool {
        // The rendered pattern carries no seconds component, so the
        // tick is per minute; a seconds pattern would tick per second.
        pattern_has_seconds(clock_pattern(self.is24h, false))
    }

    /// Daemon method for a left click: relayed onto the
    /// shell-surface topic as the `dashboard` surface, where
    /// VariantRoot runs `openDashboard()` on the clicked monitor —
    /// the QML `activated` -> `openDash` path.
    pub const DASHBOARD_METHOD: &'static str = "clock.dashboard";

    /// Exact dashboard call args: no args; the daemon stamps the
    /// active monitor when it relays the request.
    pub fn dashboard_call_args() -> Value {
        serde_json::json!({})
    }

    /// Apply a daemon `settings` frame (`general.clock_format_24_h`,
    /// the key `TimeFormat.set24h` writes, plus named-theme palette
    /// tokens). Returns true on change.
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        let changed = self.palette.apply_settings_frame(frame);
        let Some(is24h) = frame
            .get("general")
            .and_then(|g| g.get("clock_format_24_h"))
            .and_then(Value::as_bool)
        else {
            if changed {
                self.rev += 1;
            }
            return changed;
        };
        if is24h == self.is24h && !self.text.is_empty() {
            if changed {
                self.rev += 1;
            }
            return changed;
        }
        self.is24h = is24h;
        self.rev += 1;
        true
    }

    /// Recompute the rendered text for `epoch_secs`. Returns true
    /// only when the text changed (a render is warranted).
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

    pub fn tick(&mut self, epoch_secs: i64) -> bool {
        let next = format_clock(epoch_secs, self.tz_offset_secs, self.is24h);
        if next == self.text {
            return false;
        }
        self.text = next;
        self.rev += 1;
        true
    }
}

pub type BarClockShared = Rc<RefCell<BarClockState>>;
type ValueRx = Rc<std::sync::Mutex<mpsc::Receiver<Value>>>;

/// Settings subscription for the clock segment. With the bar gate off
/// this spawns nothing (dummy channel): the QML clock owns the slot.
pub fn spawn_clock_settings_subscription(wake: &WakeHub) -> mpsc::Receiver<Value> {
    if !crate::bar::bar_enabled() {
        let (_tx, rx) = mpsc::channel();
        return rx;
    }
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("settings", tx, Some(wake.clone()));
    rx
}

pub struct BarClockView {
    state: BarClockShared,
    settings_rx: ValueRx,
    last_text: String,
    last_palette: BarPalette,
}

impl BarClockView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarClockShared,
        settings_rx: ValueRx,
        wake_hub: WakeHub,
    ) -> Self {
        // Settings frames re-render the clock only when the 24-hour
        // preference flips (state diff), matching `TimeFormat.is24h`.
        let mut wake = wake_hub.subscribe();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| {
            use futures::StreamExt;
            while wake.next().await.is_some() {
                while wake.try_recv().is_ok() {}
                if this.update(cx, |view, cx| view.poll_settings(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // Minute timer: sleep to the next boundary, tick, repeat. No
        // timer runs between boundaries, so idle costs nothing.
        let timer_state = state.clone();
        cx.spawn(async move |this: gpui::WeakEntity<Self>, cx| loop {
            let show_seconds = timer_state.borrow().show_seconds();
            let delay = next_tick_delay(now_epoch_secs(), show_seconds);
            cx.background_executor().timer(delay).await;
            if this.update(cx, |view, cx| view.on_tick(cx)).is_err() {
                break;
            }
        })
        .detach();
        Self {
            state,
            settings_rx,
            last_text: String::new(),
            last_palette: BarPalette::default(),
        }
    }

    fn poll_settings(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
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
            changed |= self.state.borrow_mut().refresh_palette_files();
        }
        if changed {
            // The preference flipped: re-render at the current minute.
            // (Keep `changed` itself: a palette-only change must
            // notify even when the minute text does not move.)
            self.state.borrow_mut().tick(now_epoch_secs());
        }
        self.notify_if_changed(cx, changed);
    }

    fn on_tick(&mut self, cx: &mut Context<Self>) {
        let changed = self.state.borrow_mut().tick(now_epoch_secs());
        self.notify_if_changed(cx, changed);
    }

    fn notify_if_changed(&mut self, cx: &mut Context<Self>, changed: bool) {
        let (text, palette) = {
            let state = self.state.borrow();
            (state.text.clone(), state.palette.clone())
        };
        // A palette-only change (same minute text) still re-renders.
        if changed && (text != self.last_text || palette != self.last_palette) {
            self.last_text = text;
            self.last_palette = palette;
            cx.notify();
        }
    }
}

impl Render for BarClockView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut state = self.state.borrow_mut();
        state.renders += 1;
        let text = state.text.clone();
        let palette = state.palette.clone();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |_this, _event, _window, cx| {
                    // Left-click opens the QML dashboard (the QML
                    // `activated` -> `openDash` path), relayed
                    // through the daemon shell-surface topic.
                    spawn_daemon_call(
                        cx,
                        BarClockState::DASHBOARD_METHOD,
                        BarClockState::dashboard_call_args(),
                    );
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, _event, _window, cx| {
                    // Right-click flips 12h/24h, exactly the QML
                    // `TimeFormat.set24h(root.clock12h)` call.
                    let value = !this.state.borrow().is24h;
                    spawn_daemon_call(
                        cx,
                        "settings.patch",
                        serde_json::json!({
                            "path": "general.clock_format_24_h",
                            "value": value,
                        }),
                    );
                }),
            )
            .child(
                div()
                    .font(mono_font(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    // ClockWidget.qml: widgetContentColor("G8", ink).
                    .text_color(rgba(palette.content_color("G8", palette.ink)))
                    .child(text),
            )
            .into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pattern_parity_with_timeformat_qml() {
        // TimeFormat.qml pattern(): HH:mm:ss / HH:mm / h:mm:ss AP / h:mm AP.
        assert_eq!(clock_pattern(true, false), "HH:mm");
        assert_eq!(clock_pattern(false, false), "h:mm AP");
        assert_eq!(clock_pattern(true, true), "HH:mm:ss");
        assert_eq!(clock_pattern(false, true), "h:mm:ss AP");
    }

    #[test]
    fn format_matches_clock_widget() {
        // Epoch 0 with offset 0 is 00:00 UTC: 12h reads "12:00 AM".
        assert_eq!(format_clock(0, 0, false), "12:00 AM");
        assert_eq!(format_clock(0, 0, true), "00:00");
        // 13:05 -> "1:05 PM" / "TAB13:05" style zero-pad in 24h.
        let t = 13 * 3600 + 5 * 60;
        assert_eq!(format_clock(t, 0, false), "1:05 PM");
        assert_eq!(format_clock(t, 0, true), "13:05");
        // Noon and midnight edges.
        assert_eq!(format_clock(12 * 3600, 0, false), "12:00 PM");
        assert_eq!(format_clock(23 * 3600 + 59 * 60, 0, false), "11:59 PM");
        assert_eq!(format_clock(9 * 3600 + 7 * 60, 0, true), "09:07");
        // UTC+2 shifts into the next hour.
        assert_eq!(format_clock(0, 2 * 3600, true), "02:00");
        // The live config (clock_format_24_h=false) renders 12-hour.
        let frame = json!({"general": {"clock_format_24_h": false}});
        let mut s = BarClockState::new(0);
        s.is24h = true;
        assert!(s.apply_settings_frame(&frame));
        assert!(s.tick(13 * 3600));
        assert_eq!(s.text, "1:00 PM");
    }

    #[test]
    fn dashboard_call_args_match_the_relay_contract() {
        assert_eq!(BarClockState::DASHBOARD_METHOD, "clock.dashboard");
        assert_eq!(BarClockState::dashboard_call_args(), json!({}));
    }

    #[test]
    fn settings_palette_applies_without_clock_flip() {
        // A named-theme palette frame changes the ink even when the
        // 12h/24h preference and minute text are unchanged.
        let mut s = BarClockState::new(0);
        s.apply_settings_frame(&json!({"general": {"clock_format_24_h": true}}));
        assert!(s.tick(3600));
        let frame = json!({
            "general": {"clock_format_24_h": true},
            "themePalette": {"onSurface": "#dde3ee", "primary": "#7aa2f7"}
        });
        assert!(s.apply_settings_frame(&frame), "palette change renders");
        assert_eq!(s.palette.ink, 0xdde3eeff);
        assert!(
            !s.apply_settings_frame(&frame),
            "identical resend: no render"
        );
    }

    #[test]
    fn settings_resend_is_no_render() {
        let mut s = BarClockState::new(0);
        let frame = json!({"general": {"clock_format_24_h": true}});
        assert!(s.apply_settings_frame(&frame));
        assert!(s.tick(3600));
        // Identical resend: no change, no render.
        assert!(!s.apply_settings_frame(&frame));
        assert!(!s.tick(3600));
        // Same minute, later seconds: text unchanged, still no render.
        assert!(!s.tick(3600 + 30));
    }

    #[test]
    fn tick_delay_targets_next_minute_boundary() {
        // 10:00:30 -> 30 s to the next minute.
        assert_eq!(next_tick_delay(36030, false), Duration::from_secs(30));
        // Exactly on the boundary -> a full minute.
        assert_eq!(next_tick_delay(36000, false), Duration::from_secs(60));
        // Seconds only when the pattern shows seconds.
        assert_eq!(next_tick_delay(36030, true), Duration::from_secs(1));
        assert!(!pattern_has_seconds(clock_pattern(false, false)));
        assert!(pattern_has_seconds(clock_pattern(false, true)));
    }

    #[test]
    fn render_count_one_per_minute() {
        // One simulated hour at minute ticks: exactly 60 text changes,
        // and re-ticking inside a minute renders nothing.
        let mut s = BarClockState::new(0);
        let mut renders = 0u64;
        let start = 10 * 3600;
        for minute in 0..60 {
            if s.tick(start + minute * 60) {
                renders += 1;
            }
            // Extra ticks mid-minute cost zero renders.
            assert!(!s.tick(start + minute * 60 + 30));
        }
        assert_eq!(renders, 60);
        assert_eq!(s.renders, 0, "state renders only via the view counter");
        // With a seconds cadence the same hour would render 3600 times;
        // the shipped patterns never show seconds, so the minute
        // cadence above is the contract (<= 1 render/min).
        assert!(!BarClockState::new(0).show_seconds());
    }
}
