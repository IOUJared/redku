//! Watch-state cache: deduped frame publishing, section refreshes, and
//! the Hyprland event → refresh-mask mapping. Mirrors
//! `ryoku/wm/hyprland/watch_state.go`.

use std::collections::HashMap;

use redku_wm_protocol as proto;

use crate::session::Compositor;
use crate::watch::{
    monitor_outputs, read_keyboard, read_monitors, read_windows, read_workspaces, HyprMonitor,
};

pub const REFRESH_OUTPUTS: u8 = 1 << 0;
pub const REFRESH_WORKSPACES: u8 = 1 << 1;
pub const REFRESH_WINDOWS: u8 = 1 << 2;
pub const REFRESH_KEYBOARD: u8 = 1 << 3;
pub const REFRESH_ALL: u8 =
    REFRESH_OUTPUTS | REFRESH_WORKSPACES | REFRESH_WINDOWS | REFRESH_KEYBOARD;

pub struct WatchState<'a> {
    pub monitors: Vec<HyprMonitor>,
    monitors_loaded: bool,
    pub windows: Vec<proto::Window>,
    last: HashMap<String, String>,
    emit: &'a mut dyn FnMut(proto::Frame),
    wants: &'a dyn Fn(&str) -> bool,
}

impl<'a> WatchState<'a> {
    pub fn new(
        emit: &'a mut dyn FnMut(proto::Frame),
        wants: &'a dyn Fn(&str) -> bool,
    ) -> WatchState<'a> {
        WatchState {
            monitors: Vec::new(),
            monitors_loaded: false,
            windows: Vec::new(),
            last: HashMap::new(),
            emit,
            wants,
        }
    }

    pub fn wants_kind(&self, kind: &str) -> bool {
        (self.wants)(kind)
    }

    /// Emits without dedup or the wants filter (the ready frame).
    pub fn emit_direct(&mut self, frame: proto::Frame) {
        (self.emit)(frame);
    }

    pub fn publish(&mut self, frame: proto::Frame) {
        if !self.wants_kind(&frame.kind) {
            return;
        }
        let serialized = serde_json::to_string(&frame).unwrap_or_default();
        if self.last.get(&frame.kind) == Some(&serialized) {
            return;
        }
        self.last.insert(frame.kind.clone(), serialized);
        (self.emit)(frame);
    }

    pub fn refresh(&mut self, c: &dyn Compositor, dirty: u8) {
        if dirty & (REFRESH_OUTPUTS | REFRESH_WORKSPACES | REFRESH_WINDOWS) != 0
            && (!self.monitors_loaded || dirty & REFRESH_OUTPUTS != 0)
        {
            match read_monitors(c) {
                Ok(mons) => {
                    self.monitors = mons;
                    self.monitors_loaded = true;
                }
                Err(_) => return,
            }
        }
        if dirty & REFRESH_OUTPUTS != 0 {
            let outputs = monitor_outputs(&self.monitors, false);
            let focused = crate::watch::focused_name(&self.monitors);
            self.publish(proto::Frame {
                kind: proto::FRAME_OUTPUTS.to_string(),
                outputs,
                ..proto::Frame::default()
            });
            self.publish(proto::Frame {
                kind: proto::FRAME_FOCUS.to_string(),
                focused_output: focused,
                ..proto::Frame::default()
            });
        }
        if dirty & REFRESH_WORKSPACES != 0 && self.wants_kind(proto::FRAME_WORKSPACES) {
            if let Some(ws) = read_workspaces(c, &self.monitors) {
                self.publish(proto::Frame {
                    kind: proto::FRAME_WORKSPACES.to_string(),
                    workspaces: ws,
                    ..proto::Frame::default()
                });
            }
        }
        if dirty & REFRESH_WINDOWS != 0 && self.wants_kind(proto::FRAME_WINDOWS) {
            if let Some(wins) = read_windows(c, &self.monitors) {
                self.windows = wins.clone();
                self.publish(proto::Frame {
                    kind: proto::FRAME_WINDOWS.to_string(),
                    windows: wins,
                    ..proto::Frame::default()
                });
            }
        }
        if dirty & REFRESH_KEYBOARD != 0 && self.wants_kind(proto::FRAME_KEYBOARD) {
            let (active, all) = read_keyboard(c);
            if !active.is_empty() {
                self.publish(proto::Frame {
                    kind: proto::FRAME_KEYBOARD.to_string(),
                    keyboard_layout: active,
                    keyboard_layouts: all,
                    ..proto::Frame::default()
                });
            }
        }
    }

    /// Hyprland has no move/resize event: sample the client list and
    /// publish only when geometry actually changed.
    pub fn refresh_window_geometry(&mut self, c: &dyn Compositor) {
        if !self.wants_kind(proto::FRAME_WINDOWS) || !self.monitors_loaded {
            return;
        }
        if let Some(windows) = read_windows(c, &self.monitors) {
            self.windows = windows.clone();
            self.publish(proto::Frame {
                kind: proto::FRAME_WINDOWS.to_string(),
                windows,
                ..proto::Frame::default()
            });
        }
    }

    pub fn event(&mut self, line: &str) -> u8 {
        let Some((name, data)) = line.split_once(">>") else {
            return 0;
        };
        match name {
            // v1 has no address; v2 supplies the unambiguous identity.
            "activewindow" => 0,
            "activewindowv2" => {
                if !self.wants_kind(proto::FRAME_WINDOWS) || self.focus_window(data) {
                    0
                } else {
                    // A newly opened window may precede the debounced snapshot.
                    REFRESH_WINDOWS
                }
            }
            "windowtitle" | "windowtitlev2" | "changefloatingmode" | "urgent" => REFRESH_WINDOWS,
            "openwindow" | "closewindow" | "movewindow" | "movewindowv2" | "fullscreen" => {
                REFRESH_WINDOWS | REFRESH_WORKSPACES
            }
            // consume already published the focused output from this event.
            "focusedmon" | "focusedmonv2" => 0,
            "workspace" | "workspacev2" | "createworkspace" | "createworkspacev2"
            | "destroyworkspace" | "destroyworkspacev2" | "moveworkspace" | "moveworkspacev2"
            | "renameworkspace" | "activespecial" | "activespecialv2" => {
                REFRESH_OUTPUTS | REFRESH_WORKSPACES | REFRESH_WINDOWS
            }
            "monitoradded" | "monitoraddedv2" | "monitorremoved" | "configreloaded" => REFRESH_ALL,
            "activelayout" => REFRESH_KEYBOARD,
            _ => 0,
        }
    }

    /// Promotes the known address without re-querying the compositor.
    /// The window slice is copied: frames already handed to consumers
    /// must remain immutable.
    pub fn focus_window(&mut self, address: &str) -> bool {
        let mut address = address.trim().to_string();
        if !address.is_empty() && !address.starts_with("0x") {
            address = format!("0x{address}");
        }
        let at = self.windows.iter().position(|w| w.id == address);
        if !address.is_empty() && at.is_none() {
            return false;
        }
        let mut wins = self.windows.clone();
        match at {
            None => {
                let any_focused = wins.iter().any(|w| w.focus_order == 0);
                if !any_focused {
                    return true;
                }
                for window in wins.iter_mut() {
                    if window.focus_order >= 0 {
                        window.focus_order += 1;
                    }
                }
            }
            Some(index) => {
                let old = wins[index].focus_order;
                if old == 0 {
                    return true;
                }
                for (i, window) in wins.iter_mut().enumerate() {
                    if i != index
                        && window.focus_order >= 0
                        && (old < 0 || window.focus_order < old)
                    {
                        window.focus_order += 1;
                    }
                }
                wins[index].focus_order = 0;
            }
        }
        self.windows = wins.clone();
        self.publish(proto::Frame {
            kind: proto::FRAME_WINDOWS.to_string(),
            windows: wins,
            ..proto::Frame::default()
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;
    use crate::watch::{monitor_outputs, workspace_key, HyprMonitor};
    use std::cell::RefCell;

    fn monitor(name: &str, focused: bool, disabled: bool, width: i64) -> HyprMonitor {
        HyprMonitor {
            name: name.to_string(),
            focused,
            disabled,
            width,
            height: 1440,
            active_workspace: crate::watch::WsRef {
                id: 1,
                name: "1".to_string(),
            },
            ..HyprMonitor::default()
        }
    }

    #[test]
    fn monitor_outputs_disabled_state_rules() {
        // Active+focused but mis-flagged disabled -> enabled.
        let mons = vec![monitor("DP-1", true, true, 2560)];
        assert!(!monitor_outputs(&mons, false)[0].disabled);
        // Zero mode -> disabled.
        let mut zero = monitor("DP-1", false, false, 2560);
        zero.width = 0;
        assert!(monitor_outputs(&[zero], false)[0].disabled);
        // Disabled flag with no workspace held -> disabled.
        let mut off = monitor("DP-1", false, true, 2560);
        off.active_workspace = crate::watch::WsRef::default();
        assert!(monitor_outputs(&[off], false)[0].disabled);
        // Mirroring -> enabled (a mirror holds no workspace of its own).
        let mut mirror = monitor("DP-2", false, true, 2560);
        mirror.active_workspace = crate::watch::WsRef::default();
        mirror.mirror_of = "DP-1".to_string();
        assert!(!monitor_outputs(&[mirror], false)[0].disabled);
    }

    #[test]
    fn workspace_frames_carry_numeric_rank() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["workspaces"],
            br#"[{"id":3,"name":"3","monitor":"DP-1","windows":1},{"id":1,"name":"1","monitor":"DP-1","windows":0},{"id":2,"name":"2","monitor":"DP-1","windows":2}]"#,
        );
        let mons = vec![monitor("DP-1", true, false, 2560)];
        let ws = crate::watch::read_workspaces(&fake, &mons).unwrap();
        let indexes: Vec<i64> = ws.iter().map(|w| w.index).collect();
        assert_eq!(indexes, vec![3, 1, 2]);
        assert_eq!(ws[0].id, workspace_key(3, "3"));
    }

    #[test]
    fn focus_events_do_not_query_and_preserve_history() {
        let fake = FakeCompositor::new(true);
        let frames: RefCell<Vec<proto::Frame>> = RefCell::new(Vec::new());
        let mut emit = |frame: proto::Frame| frames.borrow_mut().push(frame);
        let wants = |_: &str| true;
        {
            let mut state = WatchState::new(&mut emit, &wants);
            state.windows = vec![
                proto::Window {
                    id: "0xa".to_string(),
                    focus_order: 1,
                    ..proto::Window::default()
                },
                proto::Window {
                    id: "0xb".to_string(),
                    focus_order: 0,
                    ..proto::Window::default()
                },
                proto::Window {
                    id: "0xc".to_string(),
                    focus_order: 2,
                    ..proto::Window::default()
                },
            ];
            // focusedmon / activewindow / known v2: zero queries.
            assert_eq!(state.event("focusedmon>>DP-1,1"), 0);
            assert_eq!(state.event("activewindow>>Foo,bar"), 0);
            assert_eq!(state.event("activewindowv2>>a"), 0);
            assert!(fake.query_calls().is_empty() && fake.ctl_calls().is_empty());
            let published = frames.borrow().clone();
            let orders: Vec<i64> = published[0].windows.iter().map(|w| w.focus_order).collect();
            assert_eq!(orders, vec![0, 1, 2]);
            // Duplicate focus publishes nothing more.
            let count = frames.borrow().len();
            assert_eq!(state.event("activewindowv2>>a"), 0);
            assert_eq!(frames.borrow().len(), count);
            // Unknown window asks for a refresh.
            assert_eq!(state.event("activewindowv2>>0xzz"), REFRESH_WINDOWS);
        }
    }

    #[test]
    fn window_open_queries_only_clients_and_workspaces() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["monitors", "all"],
            br#"[{"id":0,"name":"DP-1","width":2560,"height":1440,"focused":true,"activeWorkspace":{"id":1,"name":"1"}}]"#,
        );
        fake.on_query(
            &["workspaces"],
            br#"[{"id":1,"name":"1","monitor":"DP-1","windows":1}]"#,
        );
        fake.on_query(
            &["clients"],
            br#"[{"address":"0x1","class":"Kitty","title":"t","pid":7,"monitor":0,"floating":false,"focusHistoryID":0,"workspace":{"id":1,"name":"1"}}]"#,
        );
        let frames: RefCell<Vec<proto::Frame>> = RefCell::new(Vec::new());
        let mut emit = |frame: proto::Frame| frames.borrow_mut().push(frame);
        let wants = |_: &str| true;
        {
            let mut state = WatchState::new(&mut emit, &wants);
            state.refresh(&fake, REFRESH_OUTPUTS);
            fake.clear_logs();
            frames.borrow_mut().clear();
            let mask = state.event("openwindow>>0x1,1,Kitty");
            state.refresh(&fake, mask);
        }
        let calls: Vec<String> = fake
            .query_calls()
            .iter()
            .map(|args| args[0].clone())
            .collect();
        assert_eq!(calls, vec!["workspaces".to_string(), "clients".to_string()]);
        let published = frames.borrow();
        let wins_frame = published
            .iter()
            .find(|frame| frame.kind == proto::FRAME_WINDOWS)
            .expect("windows frame published");
        assert_eq!(wins_frame.windows[0].output, "DP-1");
        assert_eq!(wins_frame.windows[0].pid, 7);
    }

    #[test]
    fn keyboard_error_sentinel_is_not_published() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["devices"],
            br#"{"keyboards":[{"active_keymap":"ERROR","layout":"us","main":true}]}"#,
        );
        let frames: RefCell<Vec<proto::Frame>> = RefCell::new(Vec::new());
        let mut emit = |frame: proto::Frame| frames.borrow_mut().push(frame);
        let wants = |_: &str| true;
        {
            let mut state = WatchState::new(&mut emit, &wants);
            state.refresh(&fake, REFRESH_KEYBOARD);
        }
        assert!(
            frames.borrow().is_empty(),
            "ERROR sentinel must not publish"
        );
    }
}
