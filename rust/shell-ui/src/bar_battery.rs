//! Bar battery segment (GPUI slice c-battery): charge percentage
//! in its own strip beside the G3 status slot.
//!
//! The qsbar has no battery catalogue slot: the only bar battery
//! rendering in QML is the rail styles' `RailStatus` glyph, which
//! self-hides when `Battery.present` is false and buckets the
//! level by tens with a charging variant. This segment ports the
//! state half of that contract (`present` gates visibility at
//! all) over the daemon `battery` topic, whose frame mirrors the
//! `Battery.qml` singleton fields (see `rust/shell/src/battery.rs`).
//! The readout renders the percentage text (the `BatteryPopout`
//! figure) in the battery colour rules (error colour while low)
//! because the rail glyph is a themed SVG this slice cannot
//! resolve yet; the bucket icons arrive with the panel slice.
//!
//! Rendering is on change only: identical frames apply nothing.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

use gpui::{div, prelude::*, px, rgba, Context, FontWeight, Render, Window};
use serde_json::Value;

use crate::bar_style::{mono_font, BarPalette, ERROR_BASE};
use crate::{spawn_subscribe, WakeHub};

/// Bar battery segment state, mirroring the rendered `Battery.qml`
/// fields. `present: false` renders exactly what QML renders on a
/// desktop without a battery: nothing.
#[derive(Debug, Clone, Default)]
pub struct BarBatteryState {
    pub present: bool,
    pub pct: i32,
    pub charging: bool,
    pub full: bool,
    pub discharging: bool,
    pub low: bool,
    pub on_ac: bool,
    /// Palette tokens (named-theme override via settings frames).
    pub palette: BarPalette,
    pub rev: u64,
    /// Render invocations (bench counter; the view increments it).
    pub renders: u64,
}

impl BarBatteryState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a daemon `settings` frame for palette tokens
    /// (`themePalette`, named themes). Returns true on change.
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        if self.palette.apply_settings_frame(frame) {
            self.rev += 1;
            true
        } else {
            false
        }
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

    /// Apply one daemon `battery` topic frame (fields mirror
    /// `Battery.qml`). Returns true only when a rendered field
    /// moved; `onAc` rides along without rendering on its own
    /// (the bar readout does not show it).
    pub fn apply_battery_frame(&mut self, frame: &Value) -> bool {
        let present = frame
            .get("present")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let pct = frame.get("pct").and_then(Value::as_i64).unwrap_or(0) as i32;
        let charging = frame
            .get("charging")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let full = frame.get("full").and_then(Value::as_bool).unwrap_or(false);
        let discharging = frame
            .get("discharging")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let low = frame.get("low").and_then(Value::as_bool).unwrap_or(false);
        let on_ac = frame.get("onAc").and_then(Value::as_bool).unwrap_or(false);
        if present == self.present
            && pct == self.pct
            && charging == self.charging
            && full == self.full
            && discharging == self.discharging
            && low == self.low
            && on_ac == self.on_ac
        {
            return false;
        }
        self.present = present;
        self.pct = pct.clamp(0, 100);
        self.charging = charging;
        self.full = full;
        self.discharging = discharging;
        self.low = low;
        self.on_ac = on_ac;
        self.rev += 1;
        true
    }

    /// The rendered readout: `None` when no battery is present
    /// (the `RailStatus` self-hide), else the percentage figure.
    pub fn label(&self) -> Option<String> {
        if self.present {
            Some(format!("{}%", self.pct))
        } else {
            None
        }
    }
}

pub type BarBatteryShared = Rc<RefCell<BarBatteryState>>;
type ValueRx = Rc<std::sync::Mutex<mpsc::Receiver<Value>>>;

/// Battery subscription (plus the settings subscription carrying
/// palette tokens). With the bar gate off this spawns nothing
/// (dummy channels): QML owns the bar unchanged, and the daemon
/// publishes no battery frames either.
pub fn spawn_battery_subscription(
    wake: &WakeHub,
) -> (mpsc::Receiver<Value>, mpsc::Receiver<Value>) {
    if !crate::bar::bar_enabled() {
        let (_tx, rx) = mpsc::channel();
        let (_tx2, rx2) = mpsc::channel();
        return (rx, rx2);
    }
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("battery", tx, Some(wake.clone()));
    let (settings_tx, settings_rx) = mpsc::channel();
    spawn_subscribe("settings", settings_tx, Some(wake.clone()));
    (rx, settings_rx)
}

pub struct BarBatteryView {
    state: BarBatteryShared,
    battery_rx: ValueRx,
    settings_rx: ValueRx,
    last_rev: u64,
}

impl BarBatteryView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarBatteryShared,
        battery_rx: ValueRx,
        settings_rx: ValueRx,
        wake_hub: WakeHub,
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
            battery_rx,
            settings_rx,
            last_rev: 0,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Ok(rx) = self.battery_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    changed |= self.state.borrow_mut().apply_battery_frame(&frame);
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
            changed |= self.state.borrow_mut().refresh_palette_files();
        }
        let rev = self.state.borrow().rev;
        if changed && rev != self.last_rev {
            self.last_rev = rev;
            cx.notify();
        }
    }
}

impl Render for BarBatteryView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut state = self.state.borrow_mut();
        state.renders += 1;
        let Some(label) = state.label() else {
            return div().size_full().into_any();
        };
        // Low battery takes the services-Theme error base (#de6145);
        // otherwise the bar ink, at the bar mono 12px.
        let colour = if state.low {
            ERROR_BASE
        } else {
            state.palette.ink
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .font(mono_font(FontWeight::NORMAL))
                    .text_size(px(12.0))
                    .text_color(rgba(colour))
                    .child(label),
            )
            .into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_battery_renders_nothing() {
        // The no-battery frame (daemon on a desktop): present
        // false is the RailStatus self-hide, label stays None.
        let mut s = BarBatteryState::new();
        assert_eq!(s.label(), None);
        let frame = json!({"present": false, "pct": 0, "charging": false, "full": false,
                           "discharging": false, "low": true, "onAc": true});
        s.apply_battery_frame(&frame);
        assert_eq!(s.label(), None);
        assert!(!s.apply_battery_frame(&frame));
    }

    #[test]
    fn present_battery_label_and_dedupe() {
        let mut s = BarBatteryState::new();
        let frame = json!({"present": true, "pct": 82, "charging": false,
                           "full": false, "discharging": true, "low": false,
                           "onAc": false});
        assert!(s.apply_battery_frame(&frame));
        assert_eq!(s.label(), Some("82%".to_string()));
        assert!(s.discharging && !s.charging && !s.low);
        // Identical resend: no change, no render.
        assert!(!s.apply_battery_frame(&frame));
        // Level-only move renders; AC-only move also re-renders
        // through the shared rev (the frame changed as a whole).
        let next = json!({"present": true, "pct": 81, "charging": false,
                          "full": false, "discharging": true, "low": false,
                          "onAc": false});
        assert!(s.apply_battery_frame(&next));
        assert_eq!(s.label(), Some("81%".to_string()));
        // Clamp an out-of-range daemon value.
        let wild = json!({"present": true, "pct": 140});
        assert!(s.apply_battery_frame(&wild));
        assert_eq!(s.label(), Some("100%".to_string()));
        let neg = json!({"present": true, "pct": -5});
        assert!(s.apply_battery_frame(&neg));
        assert_eq!(s.label(), Some("0%".to_string()));
    }

    #[test]
    fn render_count_identical_frames_cost_nothing() {
        let mut s = BarBatteryState::new();
        let frame = json!({"present": true, "pct": 50, "low": false});
        let mut renders = 0u64;
        for _ in 0..100 {
            if s.apply_battery_frame(&frame) {
                renders += 1;
            }
        }
        assert_eq!(renders, 1, "100 identical frames render once");
        assert_eq!(s.renders, 0, "state renders only via the view counter");
    }
}
