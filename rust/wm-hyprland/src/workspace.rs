//! Desktop-relative workspace navigation: the one implementation of the
//! "desktop" concept the Redku overview shows. A desktop is a block of
//! `WORKSPACES_PER_DESKTOP` workspace ids; the current desktop is derived from
//! the focused monitor's active workspace, so Super+N always targets the Nth
//! workspace of the desktop the user is on.
//!
//! The keybind hot path used to run `ryoku/hyprland/scripts/redku-workspace`,
//! which forked bash, `redku wm status`, sed, tr, `hyprctl`, jq and another
//! `hyprctl dispatch` per press. This verb does the same work in-process over
//! Hyprland's request socket, so a press costs one provider start and two
//! socket round trips. The neutral `redku-workspace` name stays for the
//! command catalog and external callers: the package symlinks it to this
//! binary (dispatched on argv[0]) and the shipped script is a thin checkout
//! shim.
//!
//! `WORKSPACES_PER_DESKTOP` must match the overview's `perDesktop`; it is the
//! one design constant, so it lives here and nowhere else in Rust.

use std::io::Write;

use serde::Deserialize;

use redku_wm_protocol as proto;

use crate::config_store::lua_str;
use crate::session::{self, Compositor};

pub const WORKSPACES_PER_DESKTOP: i64 = 10;

/// Must match the special workspace `binds.lua` toggles on Super+Alt+H.
const SCRATCH_NAME: &str = "scratch";
const GRID_DOWN: &str = "redku-workspace: this window manager manages its own workspaces; the desktop grid is fixed-model only";
const NO_SCRATCHPAD: &str = "redku-workspace: this window manager has no scratchpad";

#[derive(Debug, Default, Deserialize)]
struct WsRef {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
struct ActiveWindow {
    #[serde(default)]
    address: String,
    #[serde(default)]
    workspace: WsRef,
}

#[derive(Debug, Default, Deserialize)]
struct FocusedMonitor {
    #[serde(default)]
    focused: bool,
    #[serde(default, rename = "specialWorkspace")]
    special_workspace: WsRef,
}

#[derive(Debug, Default, Deserialize)]
struct Client {
    #[serde(default)]
    address: String,
    #[serde(default)]
    workspace: WsRef,
    #[serde(default, rename = "focusHistoryID")]
    focus_history_id: i64,
}

fn usage() -> String {
    format!(
        "usage: redku-workspace {{desktop|focus <1..{PER}>|move <1..{PER}>|hide|scratch}}",
        PER = WORKSPACES_PER_DESKTOP
    )
}

fn query<T: Default + for<'de> Deserialize<'de>>(c: &dyn Compositor, args: &[&str]) -> T {
    let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    c.query(&owned)
        .ok()
        .and_then(|raw| serde_json::from_slice::<T>(&raw).ok())
        .unwrap_or_default()
}

fn active_ws(c: &dyn Compositor) -> i64 {
    query::<WsRef>(c, &["activeworkspace"]).id
}

fn special_ws(c: &dyn Compositor) -> String {
    query::<Vec<FocusedMonitor>>(c, &["monitors"])
        .into_iter()
        .find(|monitor| monitor.focused)
        .map(|monitor| monitor.special_workspace.name)
        .unwrap_or_default()
}

fn current_desktop(c: &dyn Compositor) -> i64 {
    let active = active_ws(c);
    if active < 1 {
        0
    } else {
        (active - 1) / WORKSPACES_PER_DESKTOP
    }
}

fn target_ws(c: &dyn Compositor, slot: i64) -> i64 {
    current_desktop(c) * WORKSPACES_PER_DESKTOP + slot
}

fn dispatch(c: &dyn Compositor, expr: &str, err: &mut dyn Write) -> Result<(), i32> {
    session::dispatch(c, expr).map_err(|reason| {
        let _ = writeln!(err, "redku-workspace: {reason}");
        1
    })
}

/// A grid command is only valid on a fixed workspace model; the Hyprland
/// provider reports that model while its session is live, and stands down
/// silently (status 0) when another compositor owns the session.
fn require_grid(c: &dyn Compositor, err: &mut dyn Write) -> Result<(), i32> {
    if c.alive() {
        return Ok(());
    }
    let _ = writeln!(err, "{GRID_DOWN}");
    Err(0)
}

fn require_scratchpad(c: &dyn Compositor, err: &mut dyn Write) -> Result<(), i32> {
    if c.alive() && crate::caps::CAPS_MANIFEST.contains(&proto::CAP_SPECIAL_WORKSPACE) {
        return Ok(());
    }
    let _ = writeln!(err, "{NO_SCRATCHPAD}");
    Err(0)
}

fn slot_arg(args: &[String], err: &mut dyn Write) -> Result<i64, i32> {
    let raw = args.get(1).map(String::as_str).unwrap_or("");
    match raw.trim().parse::<i64>() {
        Ok(slot) => Ok(slot),
        Err(_) => {
            let _ = writeln!(
                err,
                "redku-workspace: slot 1..{WORKSPACES_PER_DESKTOP} required"
            );
            Err(1)
        }
    }
}

fn focus(c: &dyn Compositor, args: &[String], err: &mut dyn Write) -> i32 {
    if let Err(code) = require_grid(c, err) {
        return code;
    }
    let slot = match slot_arg(args, err) {
        Ok(slot) => slot,
        Err(code) => return code,
    };
    let ws = target_ws(c, slot);
    let expr = format!("hl.dsp.focus({{ workspace = {ws} }})");
    match dispatch(c, &expr, err) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn move_to(c: &dyn Compositor, args: &[String], err: &mut dyn Write) -> i32 {
    if let Err(code) = require_grid(c, err) {
        return code;
    }
    let slot = match slot_arg(args, err) {
        Ok(slot) => slot,
        Err(code) => return code,
    };
    let ws = target_ws(c, slot);
    let expr = format!("hl.dsp.window.move({{ workspace = {ws} }})");
    match dispatch(c, &expr, err) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn movesilent(c: &dyn Compositor, args: &[String], err: &mut dyn Write) -> i32 {
    if let Err(code) = require_grid(c, err) {
        return code;
    }
    let slot = match slot_arg(args, err) {
        Ok(slot) => slot,
        Err(code) => return code,
    };
    let ws = target_ws(c, slot);
    let window = query::<ActiveWindow>(c, &["activewindow"]);
    if window.address.is_empty() {
        return 0;
    }
    let expr = format!(
        "hl.dsp.window.move({{ workspace = {}, window = {}, follow = false }})",
        lua_str(&ws.to_string()),
        lua_str(&format!("address:{}", window.address))
    );
    match dispatch(c, &expr, err) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn hide(c: &dyn Compositor, err: &mut dyn Write) -> i32 {
    if let Err(code) = require_scratchpad(c, err) {
        return code;
    }
    let window = query::<ActiveWindow>(c, &["activewindow"]);
    if window.workspace.name.is_empty() {
        return 0;
    }
    let back = active_ws(c);
    if back < 1 {
        return 0;
    }
    if window.workspace.name.starts_with("special:") {
        // Not silent: following the window restores focus to where it came from.
        let expr = format!("hl.dsp.window.move({{ workspace = {back} }})");
        return match dispatch(c, &expr, err) {
            Ok(()) => 0,
            Err(code) => code,
        };
    }
    // No float/resize/centre: rewriting geometry would return a tiled window
    // as a centred float instead of to its slot.
    let expr =
        format!("hl.dsp.window.move({{ workspace = \"special:{SCRATCH_NAME}\", silent = true }})");
    if let Err(code) = dispatch(c, &expr, err) {
        return code;
    }
    // A silent move still drags focus into the scratchpad, which shows it.
    // Undo both, or the window stays on screen and typing goes somewhere
    // invisible.
    if special_ws(c) == format!("special:{SCRATCH_NAME}") {
        let expr = format!("hl.dsp.workspace.toggle_special({})", lua_str(SCRATCH_NAME));
        if let Err(code) = dispatch(c, &expr, err) {
            return code;
        }
    }
    let expr = format!("hl.dsp.focus({{ workspace = {back} }})");
    match dispatch(c, &expr, err) {
        Ok(()) => 0,
        Err(code) => code,
    }
}

fn scratch(c: &dyn Compositor, err: &mut dyn Write) -> i32 {
    if let Err(code) = require_scratchpad(c, err) {
        return code;
    }
    let back = active_ws(c);
    let expr = format!("hl.dsp.workspace.toggle_special({})", lua_str(SCRATCH_NAME));
    if let Err(code) = dispatch(c, &expr, err) {
        return code;
    }
    // Hiding leaves keyboard focus on the hidden window. The next surface
    // that releases a keyboard grab hands focus back to it, which re-shows
    // the scratchpad, so hand focus to a visible window on the normal
    // workspace. Focusing an empty workspace leaves nothing focused and
    // re-reveals the scratchpad, so only focus a real window.
    if special_ws(c).is_empty() && back >= 1 {
        let clients = query::<Vec<Client>>(c, &["clients"]);
        let top = clients
            .into_iter()
            .filter(|client| client.workspace.id == back)
            .min_by_key(|client| client.focus_history_id);
        if let Some(client) = top.filter(|client| !client.address.is_empty()) {
            let expr = format!(
                "hl.dsp.focus({{ window = {} }})",
                lua_str(&format!("address:{}", client.address))
            );
            return match dispatch(c, &expr, err) {
                Ok(()) => 0,
                Err(code) => code,
            };
        }
    }
    0
}

/// Runs one `redku-workspace` verb with the original script's exit codes:
/// 0 success (including a stand-down), 1 a failed compositor call or slot
/// parse, 2 usage. Outputs and diagnostics go through writable streams so
/// tests can assert both.
pub fn run(c: &dyn Compositor, args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    match args.first().map(String::as_str) {
        Some("desktop") => {
            let desktop = if c.alive() { current_desktop(c) } else { 0 };
            let _ = writeln!(out, "{desktop}");
            0
        }
        Some("focus") => focus(c, args, err),
        Some("move") => move_to(c, args, err),
        Some("movesilent") => movesilent(c, args, err),
        Some("hide") => hide(c, err),
        Some("scratch") => scratch(c, err),
        _ => {
            let _ = writeln!(err, "{}", usage());
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;

    fn run_verb(fake: &FakeCompositor, args: &[&str]) -> (i32, String, String, Vec<Vec<String>>) {
        let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(fake, &owned, &mut out, &mut err);
        (
            code,
            String::from_utf8_lossy(&out).into_owned(),
            String::from_utf8_lossy(&err).into_owned(),
            fake.ctl_calls(),
        )
    }

    fn fake_live() -> FakeCompositor {
        let fake = FakeCompositor::new(true);
        fake.set_ctl_handler(|_| Ok(b"ok\n".to_vec()));
        fake
    }

    #[test]
    fn desktop_is_derived_from_focused_workspace() {
        for (ws, desktop) in [(1, 0), (10, 0), (11, 1), (20, 1), (25, 2), (0, 0), (-99, 0)] {
            let fake = fake_live();
            fake.on_query(&["activeworkspace"], format!("{{\"id\":{ws}}}").as_bytes());
            let (code, out, err, ctl) = run_verb(&fake, &["desktop"]);
            assert_eq!(code, 0, "ws {ws}");
            assert_eq!(out.trim(), desktop.to_string(), "ws {ws}");
            assert_eq!(err, "", "ws {ws}");
            assert!(ctl.is_empty(), "ws {ws} dispatched");
        }
    }

    #[test]
    fn focus_targets_the_current_desktops_slot() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":11}"#);
        let (code, out, err, ctl) = run_verb(&fake, &["focus", "3"]);
        assert_eq!(code, 0);
        assert_eq!(out, "");
        assert_eq!(err, "");
        assert_eq!(
            ctl,
            vec![vec![
                "dispatch".to_string(),
                "hl.dsp.focus({ workspace = 13 })".to_string()
            ]]
        );
    }

    #[test]
    fn move_targets_the_current_desktops_slot() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":21}"#);
        let (code, _, _, ctl) = run_verb(&fake, &["move", "2"]);
        assert_eq!(code, 0);
        assert_eq!(
            ctl,
            vec![vec![
                "dispatch".to_string(),
                "hl.dsp.window.move({ workspace = 22 })".to_string()
            ]]
        );
    }

    #[test]
    fn movesilent_pins_the_active_window_and_follows_nothing() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":1}"#);
        fake.on_query(&["activewindow"], br#"{"address":"0xabc"}"#);
        let (code, _, _, ctl) = run_verb(&fake, &["movesilent", "7"]);
        assert_eq!(code, 0);
        assert_eq!(
            ctl,
            vec![vec![
                "dispatch".to_string(),
                "hl.dsp.window.move({ workspace = \"7\", window = \"address:0xabc\", follow = false })"
                    .to_string()
            ]]
        );
    }

    #[test]
    fn movesilent_without_an_active_window_does_nothing() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":1}"#);
        fake.on_query(&["activewindow"], br#"{}"#);
        let (code, _, _, ctl) = run_verb(&fake, &["movesilent", "7"]);
        assert_eq!(code, 0);
        assert!(ctl.is_empty());
    }

    #[test]
    fn hide_stashes_a_normal_window_and_restores_focus() {
        let fake = fake_live();
        fake.on_query(&["activewindow"], br#"{"workspace":{"id":4,"name":"4"}}"#);
        fake.on_query(&["activeworkspace"], br#"{"id":4}"#);
        fake.on_query(
            &["monitors"],
            br#"[{"focused":true,"specialWorkspace":{"id":-99,"name":"special:scratch"}}]"#,
        );
        let (code, _, err, ctl) = run_verb(&fake, &["hide"]);
        assert_eq!(code, 0);
        assert_eq!(err, "");
        assert_eq!(
            ctl,
            vec![
                vec![
                    "dispatch".to_string(),
                    "hl.dsp.window.move({ workspace = \"special:scratch\", silent = true })"
                        .to_string()
                ],
                vec![
                    "dispatch".to_string(),
                    "hl.dsp.workspace.toggle_special(\"scratch\")".to_string()
                ],
                vec![
                    "dispatch".to_string(),
                    "hl.dsp.focus({ workspace = 4 })".to_string()
                ],
            ]
        );
    }

    #[test]
    fn hide_leaves_an_already_hidden_window_alone_to_toggle_special() {
        let fake = fake_live();
        fake.on_query(
            &["activewindow"],
            br#"{"workspace":{"id":-99,"name":"special:scratch"}}"#,
        );
        fake.on_query(&["activeworkspace"], br#"{"id":4}"#);
        let (code, _, _, ctl) = run_verb(&fake, &["hide"]);
        assert_eq!(code, 0);
        assert_eq!(
            ctl,
            vec![vec![
                "dispatch".to_string(),
                "hl.dsp.window.move({ workspace = 4 })".to_string()
            ]]
        );
    }

    #[test]
    fn hide_without_a_focused_window_is_a_noop() {
        let fake = fake_live();
        fake.on_query(&["activewindow"], br#"{}"#);
        let (code, _, _, ctl) = run_verb(&fake, &["hide"]);
        assert_eq!(code, 0);
        assert!(ctl.is_empty());
    }

    #[test]
    fn scratch_hands_focus_to_the_most_recent_window_on_the_workspace() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":4}"#);
        fake.on_query(
            &["monitors"],
            br#"[{"focused":true,"specialWorkspace":{"id":0,"name":""}}]"#,
        );
        fake.on_query(
            &["clients"],
            br#"[
                {"address":"0xold","focusHistoryID":9,"workspace":{"id":4,"name":"4"}},
                {"address":"0xtop","focusHistoryID":1,"workspace":{"id":4,"name":"4"}},
                {"address":"0xother","focusHistoryID":0,"workspace":{"id":5,"name":"5"}}
            ]"#,
        );
        let (code, _, _, ctl) = run_verb(&fake, &["scratch"]);
        assert_eq!(code, 0);
        assert_eq!(
            ctl,
            vec![
                vec![
                    "dispatch".to_string(),
                    "hl.dsp.workspace.toggle_special(\"scratch\")".to_string()
                ],
                vec![
                    "dispatch".to_string(),
                    "hl.dsp.focus({ window = \"address:0xtop\" })".to_string()
                ],
            ]
        );
    }

    #[test]
    fn scratch_leaves_focus_alone_when_an_overlay_is_still_open() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":4}"#);
        fake.on_query(
            &["monitors"],
            br#"[{"focused":true,"specialWorkspace":{"id":-99,"name":"special:scratch"}}]"#,
        );
        let (code, _, _, ctl) = run_verb(&fake, &["scratch"]);
        assert_eq!(code, 0);
        assert_eq!(
            ctl,
            vec![vec![
                "dispatch".to_string(),
                "hl.dsp.workspace.toggle_special(\"scratch\")".to_string()
            ]]
        );
    }

    #[test]
    fn dead_session_stands_down_without_dispatching() {
        let dead = FakeCompositor::new(false);
        let (code, out, _, ctl) = run_verb(&dead, &["desktop"]);
        assert_eq!((code, out.trim()), (0, "0"));
        assert!(ctl.is_empty());

        let (code, _, err, ctl) = run_verb(&dead, &["focus", "1"]);
        assert_eq!(code, 0);
        assert_eq!(err.trim(), GRID_DOWN);
        assert!(ctl.is_empty());

        let (code, _, err, ctl) = run_verb(&dead, &["scratch"]);
        assert_eq!(code, 0);
        assert_eq!(err.trim(), NO_SCRATCHPAD);
        assert!(ctl.is_empty());
    }

    #[test]
    fn missing_or_bad_slot_and_unknown_verb_have_the_scripts_exit_codes() {
        let fake = fake_live();
        fake.on_query(&["activeworkspace"], br#"{"id":1}"#);
        let (code, _, err, ctl) = run_verb(&fake, &["focus"]);
        assert_eq!(code, 1);
        assert!(err.contains("slot 1..10 required"), "{err}");
        assert!(ctl.is_empty());

        let (code, _, err, ctl) = run_verb(&fake, &["focus", "abc"]);
        assert_eq!(code, 1);
        assert!(err.contains("slot 1..10 required"), "{err}");
        assert!(ctl.is_empty());

        let (code, _, err, ctl) = run_verb(&fake, &["bogus"]);
        assert_eq!(code, 2);
        assert_eq!(
            err.trim(),
            "usage: redku-workspace {desktop|focus <1..10>|move <1..10>|hide|scratch}"
        );
        assert!(ctl.is_empty());
    }

    #[test]
    fn compositor_dispatch_failure_is_reported_as_exit_one() {
        let fake = FakeCompositor::new(true);
        fake.on_query(&["activeworkspace"], br#"{"id":1}"#);
        let (code, _, err, _) = run_verb(&fake, &["focus", "1"]);
        assert_eq!(code, 1);
        assert!(err.contains("unstubbed ctl"), "{err}");
    }
}
