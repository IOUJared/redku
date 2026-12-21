//! Bar tray segment (GPUI slice a-tray): StatusNotifier icons in
//! the G3 status slot.
//!
//! Ports the interaction model of `TrayWidget.qml` in the qsbar:
//! only pinned items render in the bar, left-click activates the
//! item through the daemon `tray.activate` call, right-click
//! toggles the pin (`Theme.trayToggleHide`), and unpinned items
//! count behind the overflow toggle. The pin list's single source
//! is the daemon (the `pinned` field of every tray frame, written
//! through the `tray.pin` call both shells share), so QML and GPUI
//! bar visibility cannot drift. The hidden-items panel and the
//! dbusmenu panel stay QML-hosted (WP10 slice d): the overflow
//! toggle opens the QML TrayPanel through the daemon `tray.panel`
//! relay onto the shell-surface topic, which VariantRoot answers
//! exactly like a QML widget click on that monitor. GPUI-originated
//! unpins do not close the panel the way the QML widget does (the
//! panel auto-closes when its last hidden item leaves, and stays
//! otherwise); menu opening remains a panel-slice concern.
//!
//! Data comes only from the daemon `tray` topic (full
//! `{items:[...]}` frames on every change; icon paths already
//! cached at tray size by the daemon). Icons resolve through
//! `thumb.rs` like every other surface image, never raw
//! `img(path)`, so a stream of distinct tray icons stays inside
//! the bounded cache. Rendering is on change only: an identical
//! frame applies nothing and renders nothing.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;

use gpui::{
    div, img, point, prelude::*, px, rgba, Bounds, Context, FontWeight, ObjectFit, Render, Size,
    Window,
};
use serde_json::Value;

use crate::bar_style::{icon_font, mono_font, BarPalette};
use crate::{spawn_daemon_call, spawn_subscribe, WakeHub};

/// Tray cell width (`Theme.v2ActionIconCellWidth`): a 22px action
/// cell on a 24px centre pitch with the 2px cluster spacing.
pub const TRAY_CELL_W: f32 = 22.0;
/// Cluster spacing between tray cells (`Theme.v2IconClusterSpacing`).
pub const TRAY_CLUSTER_SPACING: f32 = 2.0;
/// Icon box inside the cell (`TrayWidget.qml` Image 14x14).
pub const TRAY_ICON_BOX: f32 = 14.0;
/// Thumbnail decode size: the 14px box at 2x.
pub const TRAY_ICON_PX: u32 = 28;
/// Overflow `more_horiz` glyph (`TrayWidget.qml` toggleBtn IconText).
pub const OVERFLOW_GLYPH: &str = "\u{e5d3}";
/// Overflow icon pixel size (toggleBtn moreIcon font.pixelSize 16).
pub const OVERFLOW_PX: f32 = 16.0;
/// Count badge text size (toggleBadgeTxt font.pixelSize 7, bold mono).
pub const BADGE_PX: f32 = 7.0;
/// Badge minimum/maximum box: height 12, width at least 12
/// (`Math.max(12, text.implicitWidth + 6)`, radius 6).
pub const BADGE_H: f32 = 12.0;
pub const BADGE_MIN_W: f32 = 12.0;
/// Badge centre offset from the icon centre (+7, -6 in QML anchors).
pub const BADGE_OFFSET_X: f32 = 7.0;
pub const BADGE_OFFSET_Y: f32 = -6.0;

/// Badge box width for a hidden count: mono 7px advance (0.6em)
/// plus 6px of badge padding, minimum 12 (`TrayWidget.qml`).
pub fn badge_width(hidden: usize) -> f32 {
    let text_w = hidden.to_string().chars().count() as f32 * BADGE_PX * 0.6;
    (text_w + 6.0).max(BADGE_MIN_W)
}

/// One row of the daemon `tray` topic frame, reduced to what the
/// segment renders and acts on.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrayItemView {
    /// Daemon item key (`Tray.qml` `modelData.service`).
    pub service: String,
    pub title: String,
    pub status: String,
    /// Resolved icon file (frame `iconPath`, else the theme lookup
    /// of `iconName`); empty when neither resolves, like the QML
    /// delegate's empty source.
    pub icon_path: String,
    pub has_menu: bool,
    pub item_is_menu: bool,
}

/// Tray segment state. `pinned` is the daemon pin list carried
/// on every tray frame (`Theme.trayPinned` binds the same list in
/// QML): frame order is kept, and a departed item's entry lingers
/// harmlessly (the hidden count iterates live items, so stale
/// pins never inflate it).
#[derive(Debug, Clone, Default)]
pub struct BarTrayState {
    pub items: Vec<TrayItemView>,
    pub pinned: Vec<String>,
    /// Palette tokens (named-theme override via settings frames).
    pub palette: BarPalette,
    pub rev: u64,
    /// Render invocations (bench counter; the view increments it).
    pub renders: u64,
}

impl BarTrayState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Daemon method for a left click (`TrayWidget.qml`
    /// `Tray.activate`, which sends `tray.activate`).
    pub const ACTIVATE_METHOD: &'static str = "tray.activate";
    /// Daemon method for a right-click pin toggle. The daemon owns
    /// the pin list; QML writes through the same call
    /// (`Tray.setPin`), and this segment re-reads `pinned` from
    /// the next tray frame rather than mutating local state.
    pub const PIN_METHOD: &'static str = "tray.pin";
    /// Daemon method for the overflow toggle: the daemon relays
    /// it onto the shell-surface topic, where VariantRoot flips
    /// `theme.trayVisible` exactly like the QML widget click.
    pub const PANEL_METHOD: &'static str = "tray.panel";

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

    /// Apply one daemon `tray` topic frame (`{items:[...],
    /// pinned:[...]}`). Returns true only when items or pins
    /// moved; an identical resend renders nothing. A frame
    /// without the additive `pinned` field keeps the last list.
    pub fn apply_tray_frame(&mut self, frame: &Value) -> bool {
        let Some(rows) = frame.get("items").and_then(Value::as_array) else {
            return false;
        };
        let mut next = Vec::with_capacity(rows.len());
        for row in rows {
            next.push(parse_item(row));
        }
        let next_pinned = match frame.get("pinned").and_then(Value::as_array) {
            Some(list) => list
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<String>>(),
            None => self.pinned.clone(),
        };
        if next == self.items && next_pinned == self.pinned {
            return false;
        }
        self.items = next;
        self.pinned = next_pinned;
        self.rev += 1;
        true
    }

    /// Items the bar renders: pinned ones, in frame order
    /// (`TrayWidget.qml` delegate `visible` gate).
    pub fn visible_items(&self) -> Vec<TrayItemView> {
        self.items
            .iter()
            .filter(|item| self.pinned.contains(&item.service))
            .cloned()
            .collect()
    }

    /// Live items behind the overflow toggle (`TrayWidget.qml`
    /// `hiddenCount`, iterated over `Tray.items`).
    pub fn hidden_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| !self.pinned.contains(&item.service))
            .count()
    }

    /// The exact daemon call a right-click makes
    /// (`Theme.trayToggleHide` through `Tray.setPin`): write the
    /// opposite of the item's current pin state and let the tray
    /// frame round-trip move the rendered set.
    pub fn pin_call_args(service: &str, pinned_now: bool) -> Value {
        serde_json::json!({
            "service": service,
            "pinned": !pinned_now,
        })
    }

    /// The exact daemon call the overflow toggle makes: no args;
    /// the daemon stamps the active monitor when it relays the
    /// toggle onto the shell-surface topic.
    pub fn panel_call_args() -> Value {
        serde_json::json!({})
    }

    /// The exact daemon call a left click makes. `x`/`y` are the
    /// click point the daemon forwards to SNI `Activate` as a
    /// fallback; its primary path focuses the item's window by
    /// pid, so window-local coordinates are sufficient here.
    pub fn activate_args(service: &str, x: f32, y: f32) -> Value {
        serde_json::json!({
            "service": service,
            "x": x.round() as i64,
            "y": y.round() as i64,
        })
    }
}

fn parse_item(row: &Value) -> TrayItemView {
    let icon_path = row
        .get("iconPath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let icon_name = row
        .get("iconName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // The daemon resolves the precedence chain server-side (QML
    // reads a ready `iconPath`); only the theme-name fallback needs
    // the same lookup the launcher uses.
    let icon_path = if !icon_path.is_empty() || icon_name.is_empty() {
        icon_path
    } else {
        crate::icon_path_for(icon_name, &crate::default_icon_dirs())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    TrayItemView {
        service: row
            .get("service")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        title: row
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        status: row
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        icon_path,
        has_menu: row.get("hasMenu").and_then(Value::as_bool).unwrap_or(false),
        item_is_menu: row
            .get("itemIsMenu")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub type BarTrayShared = Rc<RefCell<BarTrayState>>;
type ValueRx = Rc<std::sync::Mutex<mpsc::Receiver<Value>>>;

/// Tray subscription (plus the settings subscription carrying
/// palette tokens). With the bar gate off this spawns nothing
/// (dummy channels): the QML widget owns the slot.
pub fn spawn_tray_subscription(wake: &WakeHub) -> (mpsc::Receiver<Value>, mpsc::Receiver<Value>) {
    if !crate::bar::bar_enabled() {
        let (_tx, rx) = mpsc::channel();
        let (_tx2, rx2) = mpsc::channel();
        return (rx, rx2);
    }
    let (tx, rx) = mpsc::channel();
    spawn_subscribe("tray", tx, Some(wake.clone()));
    let (settings_tx, settings_rx) = mpsc::channel();
    spawn_subscribe("settings", settings_tx, Some(wake.clone()));
    (rx, settings_rx)
}

pub struct BarTrayView {
    state: BarTrayShared,
    tray_rx: ValueRx,
    settings_rx: ValueRx,
    thumbs: crate::thumb::ThumbCache,
    last_rev: u64,
    last_region: Option<(f32, f32)>,
}

impl BarTrayView {
    pub fn new(
        cx: &mut Context<Self>,
        state: BarTrayShared,
        tray_rx: ValueRx,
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
            tray_rx,
            settings_rx,
            thumbs: crate::thumb::ThumbCache::default(),
            last_rev: 0,
            last_region: None,
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let Ok(rx) = self.tray_rx.lock() {
            while let Ok(frame) = rx.try_recv() {
                if frame != Value::Null {
                    changed |= self.state.borrow_mut().apply_tray_frame(&frame);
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
        if changed {
            // Evict icons no live item references, like the
            // notification surfaces prune their thumbnails.
            let keep: HashSet<crate::thumb::ThumbKey> = self
                .state
                .borrow()
                .items
                .iter()
                .filter(|item| !item.icon_path.is_empty())
                .map(|item| crate::thumb::ThumbKey {
                    path: PathBuf::from(&item.icon_path),
                    max_px: TRAY_ICON_PX,
                })
                .collect();
            self.thumbs.prune_unreferenced(&keep);
            self.drain_thumb_removals(cx);
        }
        let rev = self.state.borrow().rev;
        if rev != self.last_rev {
            self.last_rev = rev;
            cx.notify();
        }
    }

    /// Flush thumb-cache evictions into GPUI's asset/sprite caches
    /// (the tray-local twin of main.rs `drain_thumb_removals`).
    fn drain_thumb_removals(&mut self, cx: &mut gpui::App) {
        for path in self.thumbs.take_removals() {
            gpui::ImageSource::from(path.as_path()).remove_asset(cx);
        }
        for image in self.thumbs.take_dropped_images() {
            cx.drop_image(image, None);
        }
    }
}

/// Rendered row width: one cell per visible (pinned) item plus the
/// overflow toggle when hidden items exist, cluster spacing
/// between cells. The window input region follows it, so the
/// transparent remainder stays click-through to the QML bell.
pub fn row_width(visible: usize, hidden: usize) -> f32 {
    let cells = visible + usize::from(hidden > 0);
    row_width_for_cells(cells)
}

/// Row width for a bare cell count (pinned cells + overflow
/// toggle): the width `TrayWidget.reservedWidth` reserves in QML
/// and `bar_geom::tray_row_width` models. Zero cells reserve 0.
pub fn row_width_for_cells(cells: usize) -> f32 {
    if cells == 0 {
        0.0
    } else {
        cells as f32 * TRAY_CELL_W + (cells - 1) as f32 * TRAY_CLUSTER_SPACING
    }
}

/// Cells the tray window is created for. GPUI windows cannot
/// reflow mid-session, so the window is created wide and the row
/// right-aligns in it (see `tray_row_x`): up to this many cells
/// stay fully visible/clickable as pins change, and the QML slot
/// reserves the matching dynamic width so the bell never moves
/// under the row. Beyond the cap the leftmost cells clip.
pub const TRAY_MAX_CELLS: usize = 6;

/// Created tray window width (`bar_geom` places its right edge at
/// the default cell's right edge).
pub const fn tray_window_width() -> f32 {
    TRAY_MAX_CELLS as f32 * TRAY_CELL_W + (TRAY_MAX_CELLS - 1) as f32 * TRAY_CLUSTER_SPACING
}

/// X offset of the right-aligned row inside the tray window: the
/// row's right edge is pinned to the window's right edge, which
/// `bar_geom` aligns one cluster spacing left of the QML bell.
pub fn tray_row_x(win_w: f32, row_w: f32) -> f32 {
    (win_w - row_w).max(0.0)
}

impl Render for BarTrayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.state.borrow_mut().renders += 1;
        let (visible, hidden) = {
            let state = self.state.borrow();
            (state.visible_items(), state.hidden_count())
        };
        let width = row_width(visible.len(), hidden);
        let win_w = f32::from(window.viewport_size().width);
        let region_key = (win_w, width);
        if self.last_region != Some(region_key) {
            self.last_region = Some(region_key);
            let height = f32::from(window.viewport_size().height);
            window.set_input_region(Some(&[Bounds::new(
                point(px(tray_row_x(win_w, width)), px(0.0)),
                Size::new(px(width), px(height)),
            )]));
        }

        let mut row = div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            // Right-aligned: the window's right edge sits one
            // cluster spacing left of the QML bell at any pin
            // count (the QML slot reserves the same row width).
            .justify_end()
            .gap(px(TRAY_CLUSTER_SPACING));
        for (index, item) in visible.iter().enumerate() {
            let thumb_ref = if item.icon_path.is_empty() {
                None
            } else {
                self.thumbs
                    .resolve(Path::new(&item.icon_path), TRAY_ICON_PX)
            };
            self.drain_thumb_removals(cx);
            let icon = match thumb_ref.as_ref() {
                Some(crate::thumb::ThumbRef::Image(image)) => Some(
                    img(image.clone())
                        .id(("bar-tray-icon", index as u64))
                        .w(px(TRAY_ICON_BOX))
                        .h(px(TRAY_ICON_BOX))
                        .object_fit(ObjectFit::Contain),
                ),
                Some(crate::thumb::ThumbRef::Passthrough(path)) => Some(
                    img(path.clone())
                        .id(("bar-tray-icon", index as u64))
                        .w(px(TRAY_ICON_BOX))
                        .h(px(TRAY_ICON_BOX))
                        .object_fit(ObjectFit::Contain),
                ),
                None => None,
            };
            let service = item.service.clone();
            let activate_service = service.clone();
            let mut cell = div()
                .w(px(TRAY_CELL_W))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |_this, event: &gpui::MouseDownEvent, _window, cx| {
                        spawn_daemon_call(
                            cx,
                            BarTrayState::ACTIVATE_METHOD,
                            BarTrayState::activate_args(
                                &activate_service,
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                            ),
                        );
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, _event, _window, cx| {
                        // What the QML widget does on right-click:
                        // toggle the pin through the shared daemon
                        // write; the tray frame round-trip moves
                        // the rendered set on both shells at once.
                        let pinned_now = this.state.borrow().pinned.contains(&service);
                        spawn_daemon_call(
                            cx,
                            BarTrayState::PIN_METHOD,
                            BarTrayState::pin_call_args(&service, pinned_now),
                        );
                    }),
                );
            if let Some(icon) = icon {
                cell = cell.child(icon);
            }
            row = row.child(cell.into_any());
        }
        if hidden > 0 {
            // Overflow toggle, mirroring `TrayWidget.qml` toggleBtn:
            // the Material more_horiz glyph at 16px in ink @0.7
            // (full ink on hover), with the hidden count as a seal
            // badge (paper text, 7px bold mono) whose centre sits
            // +7/−6 from the icon centre. Either button relays to
            // the QML-hosted TrayPanel through the daemon
            // `tray.panel` call, exactly like the QML toggle's
            // `trayVisible = !trayVisible` flip (VariantRoot).
            let palette = self.state.borrow().palette.clone();
            // TrayWidget.qml: contentColor = widgetContentColor(G3, ink);
            // badge fill-aware (fill ? content/assigned : seal/paper).
            let content = palette.content_color("G3", palette.ink);
            let badge_bg = if palette.widget_has_fill("G3") {
                content
            } else {
                palette.seal()
            };
            let badge_fg = if palette.widget_has_fill("G3") {
                palette.assigned_color("G3")
            } else {
                palette.paper
            };
            let win_h = f32::from(window.viewport_size().height);
            let bw = badge_width(hidden);
            let toggle = div()
                .relative()
                .w(px(TRAY_CELL_W))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(
                    div()
                        .font(icon_font())
                        .text_size(px(OVERFLOW_PX))
                        .text_color(rgba(BarPalette::at(content, 0.7)))
                        .hover(|style| style.text_color(rgba(content)))
                        .child(OVERFLOW_GLYPH),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(TRAY_CELL_W / 2.0 + BADGE_OFFSET_X - bw / 2.0))
                        .top(px(win_h / 2.0 + BADGE_OFFSET_Y - BADGE_H / 2.0))
                        .w(px(bw))
                        .h(px(BADGE_H))
                        .rounded(px(BADGE_H / 2.0))
                        .bg(rgba(badge_bg))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .font(mono_font(FontWeight::BOLD))
                                .text_size(px(BADGE_PX))
                                .text_color(rgba(badge_fg))
                                .child(hidden.to_string()),
                        ),
                )
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|_this, _event, _window, cx| {
                        spawn_daemon_call(
                            cx,
                            BarTrayState::PANEL_METHOD,
                            BarTrayState::panel_call_args(),
                        );
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|_this, _event, _window, cx| {
                        spawn_daemon_call(
                            cx,
                            BarTrayState::PANEL_METHOD,
                            BarTrayState::panel_call_args(),
                        );
                    }),
                );
            row = row.child(toggle);
        }
        row.into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame() -> Value {
        json!({
            "items": [
                {
                    "service": ":1.42/StatusNotifierItem",
                    "id": "alpha",
                    "title": "Alpha",
                    "status": "Active",
                    "iconPath": "/tmp/opencode/bar-tray-alpha.png",
                    "itemIsMenu": false,
                    "hasMenu": true,
                    "tooltip": {"title": "Alpha", "description": ""}
                },
                {
                    "service": ":1.43/StatusNotifierItem",
                    "id": "beta",
                    "title": "Beta",
                    "status": "NeedsAttention",
                    "iconName": "no-such-icon-xyz-bar-status",
                    "itemIsMenu": true,
                    "hasMenu": false,
                    "tooltip": {"title": "Beta", "description": ""}
                }
            ]
        })
    }

    #[test]
    fn frame_parses_items_and_dedupes_identical() {
        let mut s = BarTrayState::new();
        assert!(s.apply_tray_frame(&frame()));
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.items[0].service, ":1.42/StatusNotifierItem");
        assert_eq!(
            s.items[0].icon_path, "/tmp/opencode/bar-tray-alpha.png",
            "daemon iconPath passes through verbatim"
        );
        assert!(s.items[0].has_menu);
        assert!(!s.items[0].item_is_menu);
        assert_eq!(s.items[1].status, "NeedsAttention");
        assert_eq!(
            s.items[1].icon_path, "",
            "unresolvable iconName leaves an empty path like QML's empty source"
        );
        // Nothing pinned yet (Theme.trayPinned starts empty): the
        // bar shows no icons, both items sit behind the toggle.
        assert!(s.visible_items().is_empty());
        assert_eq!(s.hidden_count(), 2);
        // Identical resend: no change, no render.
        assert!(!s.apply_tray_frame(&frame()));
        assert!(!s.apply_tray_frame(&json!({"nope": true})));
    }

    #[test]
    fn pins_come_from_the_shared_frame_field() {
        // The daemon owns the pin list (tray topic `pinned`); the
        // segment renders exactly that set, in frame order, and a
        // frame without the additive field keeps the last list.
        let mut s = BarTrayState::new();
        s.apply_tray_frame(&frame());
        assert!(s.visible_items().is_empty());
        let mut pinned_frame = frame();
        pinned_frame["pinned"] = json!([":1.42/StatusNotifierItem"]);
        assert!(s.apply_tray_frame(&pinned_frame));
        assert_eq!(s.visible_items().len(), 1);
        assert_eq!(s.visible_items()[0].service, ":1.42/StatusNotifierItem");
        assert_eq!(s.hidden_count(), 1);
        // Identical pinned resend: no change.
        assert!(!s.apply_tray_frame(&pinned_frame));
        // A pre-pinned-field frame keeps the list (older daemon).
        assert!(!s.apply_tray_frame(&frame()));
        assert_eq!(s.visible_items().len(), 1);
        // Unpin round-trips through the frame like the write does.
        let mut unpinned = frame();
        unpinned["pinned"] = json!([]);
        assert!(s.apply_tray_frame(&unpinned));
        assert!(s.visible_items().is_empty());
        assert_eq!(s.hidden_count(), 2);
    }

    #[test]
    fn pin_and_panel_call_args_match_the_relay_contract() {
        // Right-click on a pinned item unpins it (the toggle-hide
        // write QML makes through Tray.setPin); on a hidden item
        // it pins. The overflow toggle relays with no args.
        assert_eq!(
            BarTrayState::pin_call_args("svc", true),
            json!({"service": "svc", "pinned": false})
        );
        assert_eq!(
            BarTrayState::pin_call_args("svc", false),
            json!({"service": "svc", "pinned": true})
        );
        assert_eq!(BarTrayState::PANEL_METHOD, "tray.panel");
        assert_eq!(BarTrayState::PIN_METHOD, "tray.pin");
        assert_eq!(BarTrayState::panel_call_args(), json!({}));
    }

    #[test]
    fn activate_args_match_tray_activate_call() {
        assert_eq!(
            BarTrayState::activate_args("svc", 12.4, 7.6),
            json!({"service": "svc", "x": 12, "y": 8})
        );
    }

    #[test]
    fn overflow_badge_geometry_matches_tray_widget() {
        // TrayWidget.qml toggleBadge: width max(12, text + 6) at
        // 7px bold mono (0.6em advance), height 12, radius 6.
        assert_eq!(OVERFLOW_GLYPH, "\u{e5d3}"); // more_horiz
        assert_eq!(OVERFLOW_PX, 16.0);
        assert_eq!(badge_width(5), 12.0); // 4.2 + 6 < 12 minimum
        assert!((badge_width(42) - 14.4).abs() < 0.01); // 8.4 + 6
        assert!((badge_width(123) - 18.6).abs() < 0.01); // 12.6 + 6
        assert_eq!(BADGE_H, 12.0);
        assert_eq!((BADGE_OFFSET_X, BADGE_OFFSET_Y), (7.0, -6.0));
    }

    #[test]
    fn tray_window_and_row_geometry_for_pinned_counts() {
        // M4: the window is created TRAY_MAX_CELLS wide and the row
        // right-aligns in it, so its right edge always lands one
        // cluster spacing left of the QML bell cell for 0/1/2 pins
        // (bell x = window right edge + spacing, by slot_rects).
        let win_w = tray_window_width();
        assert_eq!(win_w, 6.0 * TRAY_CELL_W + 5.0 * TRAY_CLUSTER_SPACING);
        for (visible, hidden) in [(0usize, 3usize), (1, 1), (2, 1), (2, 0), (0, 0)] {
            let row = row_width(visible, hidden);
            let x = tray_row_x(win_w, row);
            assert_eq!(x + row, win_w, "row right edge pinned to window right edge");
            assert!(x >= 0.0 && row <= win_w, "row {row} fits window {win_w}");
        }
        assert_eq!(tray_row_x(win_w, 22.0), win_w - 22.0);
        assert_eq!(row_width(1, 1), 46.0);
        assert_eq!(row_width(2, 1), 70.0);
    }

    #[test]
    fn render_count_identical_frames_cost_nothing() {
        let mut s = BarTrayState::new();
        let mut renders = 0u64;
        for _ in 0..100 {
            if s.apply_tray_frame(&frame()) {
                renders += 1;
            }
        }
        assert_eq!(renders, 1, "100 identical frames render once");
        // A pin-list change arriving on the frame renders once.
        let mut pinned_frame = frame();
        pinned_frame["pinned"] = json!([":1.42/StatusNotifierItem"]);
        assert!(s.apply_tray_frame(&pinned_frame));
        assert!(!s.apply_tray_frame(&pinned_frame));
        assert_eq!(row_width(1, 1), 22.0 * 2.0 + 2.0);
        assert_eq!(row_width(0, 0), 0.0);
        assert_eq!(row_width(0, 3), 22.0);
    }
}
