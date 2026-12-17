//! Keyboard-layout, keypress and mouse topics (kblayout.go, keypress.go,
//! mousemap*.go). Ported from Go `keypress.go`, `kblayout.go`,
//! `mousemap.go`, `mousecatalog.go`, `mousemacro.go`.
//!
//! Deviations: evdev readers poll with a 200 ms timeout instead of
//! blocking reads closed from another thread; ioctls use direct
//! extern "C" declarations (no libc crate). The keyboard-layout
//! memory and night-light re-arm consume outputs/keyboard frames
//! from the daemon's single wm watch via hooks.

use crate::daemon::Daemon;

#[path = "input_kblayout.rs"]
pub(crate) mod kblayout;
#[path = "input_keypress.rs"]
pub(crate) mod keypress;
#[path = "input_mousecatalog.rs"]
pub(crate) mod mousecatalog;
#[path = "input_mousemacro.rs"]
pub(crate) mod mousemacro;
#[path = "input_mousemap.rs"]
pub(crate) mod mousemap;

pub fn register(daemon: &Daemon) {
    keypress::register_keypress(daemon);
    mousemap::register_mouse_map(daemon);
    kblayout::start_kb_layout_watcher(daemon);
}
