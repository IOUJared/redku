//! The window-manager seam's wire types: capability manifest, state frames
//! and snapshots, the neutral action vocabulary, apply reports, output
//! layouts, and bind rows. Mirrors `ryoku/wm` (`caps.go`, `state.go`,
//! `action.go`, `binds.go`) field for field, including `omitempty`
//! behaviour, so a Go consumer and a Rust consumer read the same bytes.
//!
//! Capabilities, actions, frame kinds and foreign APIs are string types in
//! Go; they stay strings here so an unknown value from a newer provider
//! round-trips instead of failing to decode.

use serde::{Deserialize, Serialize};

fn is_empty_str(value: &str) -> bool {
    value.is_empty()
}

fn is_empty_vec<T>(value: &[T]) -> bool {
    value.is_empty()
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}
fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

// --- capabilities ---------------------------------------------------------

/// A provider capability id, as in `wm.Capability`.
pub type Capability = String;

/// Every capability, so a caps payload can carry an explicit boolean for
/// each one and a consumer never has to tell absent from false.
pub const ALL_CAPABILITIES: &[&str] = &[
    CAP_WORKSPACES,
    CAP_SPECIAL_WORKSPACE,
    CAP_WORKSPACE_MOVE_TO_OUTPUT,
    CAP_WINDOW_WORKSPACE_MAP,
    CAP_WORKSPACE_FULLSCREEN_STATE,
    CAP_WINDOW_GEOMETRY,
    CAP_FOCUS_HISTORY,
    CAP_WINDOW_RULES,
    CAP_LAYER_RULES,
    CAP_SUBMAP,
    CAP_GLOBAL_SHORTCUTS,
    CAP_FOCUS_GRAB,
    CAP_WORKSPACE_SLIDE_STYLE,
    CAP_SCREEN_SHADER,
    CAP_PLUGINS,
    CAP_LIVE_CONFIG_EVAL,
    CAP_CONFIG_RELOAD,
    CAP_ANIMATIONS,
    CAP_CURSOR_SET,
    CAP_NATIVE_OVERVIEW,
    CAP_OVERVIEW_BACKDROP,
    CAP_OVERVIEW_STATE,
    CAP_OUTPUT_POWER,
    CAP_KEYBOARD_LAYOUT_SWITCH,
    CAP_MONITOR_CONFIG,
    CAP_OUTPUT_MIRROR,
    CAP_OUTPUT_HDR,
    CAP_WINDOW_FLOAT,
    CAP_WINDOW_PLACE,
    CAP_TILED_LAYOUT,
    CAP_PER_WORKSPACE_LAYOUT,
    CAP_COLUMN_FILL,
    CAP_DECK_LAYOUT,
    CAP_SESSION_EXIT,
    CAP_NIGHT_LIGHT,
    CAP_TOUCHPAD_TOGGLE,
    CAP_PALETTE_BORDER,
    CAP_PERSISTENT_SCREEN_CAPTURE,
    CAP_KEYBOARD_GRAB_SHARES_POINTER,
    CAP_SYSTEM_LID_EDGE_SOURCE,
];

pub const CAP_WORKSPACES: &str = "workspaces";
pub const CAP_SPECIAL_WORKSPACE: &str = "specialWorkspace";
pub const CAP_WORKSPACE_MOVE_TO_OUTPUT: &str = "workspaceMoveToOutput";
pub const CAP_WINDOW_WORKSPACE_MAP: &str = "windowWorkspaceMap";
/// Workspace frames authoritatively carry their fullscreen bit.
pub const CAP_WORKSPACE_FULLSCREEN_STATE: &str = "workspaceFullscreenState";
pub const CAP_WINDOW_GEOMETRY: &str = "windowGeometry";
pub const CAP_FOCUS_HISTORY: &str = "focusHistory";
pub const CAP_WINDOW_RULES: &str = "windowRules";
pub const CAP_LAYER_RULES: &str = "layerRules";
pub const CAP_SUBMAP: &str = "submap";
pub const CAP_GLOBAL_SHORTCUTS: &str = "globalShortcuts";
pub const CAP_FOCUS_GRAB: &str = "focusGrab";
/// The compositor reports how it slides between workspaces.
pub const CAP_WORKSPACE_SLIDE_STYLE: &str = "workspaceSlideStyle";
pub const CAP_SCREEN_SHADER: &str = "screenShader";
pub const CAP_PLUGINS: &str = "plugins";
pub const CAP_LIVE_CONFIG_EVAL: &str = "liveConfigEval";
pub const CAP_CONFIG_RELOAD: &str = "configReload";
pub const CAP_ANIMATIONS: &str = "animations";
pub const CAP_CURSOR_SET: &str = "cursorSet";
pub const CAP_NATIVE_OVERVIEW: &str = "nativeOverview";
/// The compositor can lift a layer-shell surface into its overview backdrop.
pub const CAP_OVERVIEW_BACKDROP: &str = "overviewBackdrop";
/// The provider reports the native overview opening and closing.
pub const CAP_OVERVIEW_STATE: &str = "overviewState";
pub const CAP_OUTPUT_POWER: &str = "outputPower";
pub const CAP_KEYBOARD_LAYOUT_SWITCH: &str = "keyboardLayoutSwitch";
pub const CAP_MONITOR_CONFIG: &str = "monitorConfig";
pub const CAP_OUTPUT_MIRROR: &str = "outputMirror";
pub const CAP_OUTPUT_HDR: &str = "outputHdr";
pub const CAP_WINDOW_FLOAT: &str = "windowFloat";
/// The provider can also put a floating window at a position/size, which
/// is separate from `windowFloat`: a compositor can float a window
/// without offering any way to position or size one.
pub const CAP_WINDOW_PLACE: &str = "windowPlace";
pub const CAP_TILED_LAYOUT: &str = "tiledLayout";
/// Per-workspace tiling layouts, live.
pub const CAP_PER_WORKSPACE_LAYOUT: &str = "perWorkspaceLayout";
/// The active window spans its output's width (scrolling column).
pub const CAP_COLUMN_FILL: &str = "columnFill";
/// The compositor can arrange a workspace as an overlapping deck.
pub const CAP_DECK_LAYOUT: &str = "deckLayout";
pub const CAP_SESSION_EXIT: &str = "sessionExit";
/// Warm screen through `nightlight.on`/`nightlight.off`.
pub const CAP_NIGHT_LIGHT: &str = "nightLight";
/// Lock the touchpad through `input.touchpad`.
pub const CAP_TOUCHPAD_TOGGLE: &str = "touchpadToggle";
/// Recolour the window border from the live palette.
pub const CAP_PALETTE_BORDER: &str = "paletteBorder";
pub const CAP_PERSISTENT_SCREEN_CAPTURE: &str = "persistentScreenCapture";
/// A layer surface can hold exclusive keyboard focus while the pointer
/// still reaches other surfaces.
pub const CAP_KEYBOARD_GRAB_SHARES_POINTER: &str = "keyboardGrabSharesPointer";
/// Switch devices arrive but no lid binding/IPC event does.
pub const CAP_SYSTEM_LID_EDGE_SOURCE: &str = "systemLidEdgeSource";

/// Foreign shell/IPC interfaces plugins may consume directly.
pub type ForeignApi = String;
pub const FOREIGN_API_HYPRCTL: &str = "hyprctl";
pub const FOREIGN_API_HYPRLAND_IPC: &str = "hyprland-ipc";
pub const FOREIGN_API_QUICKSHELL_HYPRLAND: &str = "quickshell-hyprland";

/// Workspace presentation model: stable numbered slots vs a growing set.
pub type WorkspaceModel = String;
pub const WORKSPACE_MODEL_FIXED: &str = "fixed";
pub const WORKSPACE_MODEL_DYNAMIC: &str = "dynamic";

/// The one provider shipped today. Provider names name a binary
/// (`redku-wm-<name>`) and a settings domain (`wm.<name>.*`), so they are
/// part of the on-disk contract.
pub const PROVIDER_HYPRLAND: &str = "hyprland";

/// A provider's capability manifest (`caps` verb output).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Caps {
    /// Diagnostics only. Branching on Name is the anti-pattern this seam
    /// prevents.
    pub name: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub version: String,
    /// Opaque per-session handle, string-compared and never parsed. Empty
    /// when nothing is running.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub instance: String,
    pub supports: Vec<Capability>,
    #[serde(rename = "workspaceModel")]
    pub workspace_model: WorkspaceModel,
    #[serde(rename = "foreignApis")]
    pub foreign_apis: Vec<ForeignApi>,
    #[serde(rename = "settingDomains")]
    pub setting_domains: Vec<String>,
    #[serde(default, rename = "configFiles", skip_serializing_if = "is_empty_vec")]
    pub config_files: Vec<String>,
    #[serde(
        default,
        rename = "generatedFiles",
        skip_serializing_if = "is_empty_vec"
    )]
    pub generated_files: Vec<String>,
    #[serde(
        default,
        rename = "portalBackend",
        skip_serializing_if = "is_empty_str"
    )]
    pub portal_backend: String,
    #[serde(
        default,
        rename = "nightLightProcess",
        skip_serializing_if = "is_empty_str"
    )]
    pub night_light_process: String,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub packages: Vec<String>,
    #[serde(
        default,
        rename = "windowRuleActions",
        skip_serializing_if = "is_empty_vec"
    )]
    pub window_rule_actions: Vec<String>,
}

impl Caps {
    /// Whether the provider can honour `want`. A zero Caps supports
    /// nothing, so a failed probe degrades rather than assuming.
    pub fn has(&self, want: &str) -> bool {
        self.supports.iter().any(|got| got == want)
    }

    /// Matches on the dotted prefix, so "wm.hyprland" owns
    /// "wm.hyprland.plugins.enabled" without listing every leaf.
    pub fn owns_domain(&self, key: &str) -> bool {
        self.setting_domains.iter().any(|domain| {
            key == domain
                || (key.len() > domain.len()
                    && key.starts_with(domain.as_str())
                    && key.as_bytes()[domain.len()] == b'.')
        })
    }
}

// --- state ----------------------------------------------------------------

/// A watch frame kind.
pub type FrameKind = String;
pub const FRAME_FOCUS: &str = "focus";
pub const FRAME_KEYBOARD: &str = "keyboard";
pub const FRAME_OUTPUTS: &str = "outputs";
pub const FRAME_WORKSPACES: &str = "workspaces";
pub const FRAME_WINDOWS: &str = "windows";
/// The native overview opening or closing (only `overviewOpen` set).
pub const FRAME_OVERVIEW: &str = "overview";
/// The first full sync, so "nothing yet" differs from "nothing now".
pub const FRAME_READY: &str = "ready";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Output {
    pub name: String,
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(
        default,
        rename = "activeWorkspace",
        skip_serializing_if = "is_empty_str"
    )]
    pub active_workspace: String,
    /// Zero make/model/physical width together mean no EDID.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub make: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub model: String,
    #[serde(default, rename = "physicalWidth", skip_serializing_if = "is_zero_i64")]
    pub physical_width: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Logical position, always present. The rest below is full-read detail.
    pub x: i64,
    pub y: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub transform: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub vrr: bool,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub modes: Vec<String>,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub mirror: String,
    #[serde(default, rename = "colorMode", skip_serializing_if = "is_empty_str")]
    pub color_mode: String,
    #[serde(default, rename = "sdrBrightness", skip_serializing_if = "is_zero_f64")]
    pub sdr_brightness: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Workspace {
    /// The provider's handle and the only value an action accepts back.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub output: String,
    /// One-based presentation rank inside Output; 0 = unreported.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub index: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    pub windows: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fullscreen: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub special: bool,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub layout: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Window {
    /// Whatever the state frames used; a caller round-trips it, never parses.
    pub id: String,
    #[serde(default, rename = "appId", skip_serializing_if = "is_empty_str")]
    pub app_id: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub title: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub workspace: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub output: String,
    /// 0 when the provider does not know the owning process.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub pid: i64,
    /// 0 for the focused window, counting back through history.
    #[serde(rename = "focusOrder")]
    pub focus_order: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub floating: bool,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub x: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub y: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub width: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub height: i64,
}

/// One line of watch output. Exactly one payload field is set, so a full
/// resync and an empty list stay distinguishable.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub kind: FrameKind,
    #[serde(
        default,
        rename = "focusedOutput",
        skip_serializing_if = "is_empty_str"
    )]
    pub focused_output: String,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub outputs: Vec<Output>,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub workspaces: Vec<Workspace>,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub windows: Vec<Window>,
    #[serde(
        default,
        rename = "keyboardLayout",
        skip_serializing_if = "is_empty_str"
    )]
    pub keyboard_layout: String,
    #[serde(
        default,
        rename = "keyboardLayouts",
        skip_serializing_if = "is_empty_vec"
    )]
    pub keyboard_layouts: Vec<String>,
    #[serde(default, rename = "overviewOpen", skip_serializing_if = "is_false")]
    pub overview_open: bool,
}

/// One full read, for the one-shot callers (doctor, the CLI).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    #[serde(
        default,
        rename = "focusedOutput",
        skip_serializing_if = "is_empty_str"
    )]
    pub focused_output: String,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub outputs: Vec<Output>,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub workspaces: Vec<Workspace>,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub windows: Vec<Window>,
    #[serde(
        default,
        rename = "keyboardLayout",
        skip_serializing_if = "is_empty_str"
    )]
    pub keyboard_layout: String,
    #[serde(
        default,
        rename = "keyboardLayouts",
        skip_serializing_if = "is_empty_vec"
    )]
    pub keyboard_layouts: Vec<String>,
}

/// What apply prints. `unhonored` names every setting the running
/// compositor cannot express.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ApplyReport {
    pub provider: String,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub written: Vec<String>,
    #[serde(default, skip_serializing_if = "is_empty_vec")]
    pub unhonored: Vec<Unhonored>,
    /// False on a compositor that watches its own config file.
    #[serde(default, rename = "reloadNeeded", skip_serializing_if = "is_false")]
    pub reload_needed: bool,
}

/// One setting apply could not express. `reason` is user copy, shown verbatim.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Unhonored {
    pub key: String,
    pub reason: String,
}

/// One output's requested configuration for `outputs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OutputLayout {
    pub name: String,
    pub enabled: bool,
    /// "WxH@Hz"; empty asks for the panel's preferred mode.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub mode: String,
    /// 0 asks the compositor to choose the scale itself.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub scale: f64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub x: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub y: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub transform: i64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub vrr: bool,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub mirror: String,
    #[serde(default, rename = "colorMode", skip_serializing_if = "is_empty_str")]
    pub color_mode: String,
    #[serde(default, rename = "sdrBrightness", skip_serializing_if = "is_zero_f64")]
    pub sdr_brightness: f64,
}

// --- actions --------------------------------------------------------------

/// A neutral action id. Renaming one breaks user keybinds and scripts;
/// treat these as public.
pub type Action = String;

pub const ACTION_WINDOW_FOCUS: &str = "window.focus";
pub const ACTION_WINDOW_CLOSE: &str = "window.close";
pub const ACTION_WINDOW_FULLSCREEN: &str = "window.fullscreen";
pub const ACTION_WINDOW_FLOAT: &str = "window.float";
/// Args: id, x, y, width, height, output (output-relative rectangle).
pub const ACTION_WINDOW_PLACE: &str = "window.place";
pub const ACTION_WINDOW_MOVE_TO_WORKSPACE: &str = "window.moveToWorkspace";
pub const ACTION_WINDOW_MOVE_TO_WORKSPACE_BY: &str = "window.moveToWorkspaceBy";
pub const ACTION_WINDOW_SUMMON: &str = "window.summon";
pub const ACTION_WINDOW_HIDE: &str = "window.hide";
pub const ACTION_WINDOW_FOCUS_DIRECTION: &str = "window.focusDirection";
pub const ACTION_WINDOW_FOCUS_EDGE: &str = "window.focusEdge";
pub const ACTION_WINDOW_MOVE_BY: &str = "window.moveBy";
pub const ACTION_WINDOW_RESIZE_BY: &str = "window.resizeBy";
pub const ACTION_WINDOW_PRESET_HEIGHT: &str = "window.presetHeight";
pub const ACTION_WINDOW_PRESET_WIDTH: &str = "window.presetWidth";
pub const ACTION_WINDOW_CENTER: &str = "window.center";
pub const ACTION_WINDOW_MAXIMIZE: &str = "window.maximize";
pub const ACTION_OUTPUT_FOCUS_DIRECTION: &str = "output.focusDirection";
pub const ACTION_WINDOW_MOVE_TO_OUTPUT_BY: &str = "window.moveToOutputBy";
pub const ACTION_WORKSPACE_MOVE_TO_OUTPUT_BY: &str = "workspace.moveToOutputBy";
pub const ACTION_APP_FOCUS: &str = "app.focus";
pub const ACTION_WORKSPACE_FOCUS: &str = "workspace.focus";
pub const ACTION_WORKSPACE_CYCLE: &str = "workspace.cycle";
pub const ACTION_WORKSPACE_MOVE_TO_OUTPUT: &str = "workspace.moveToOutput";
pub const ACTION_WORKSPACE_TOGGLE_SPECIAL: &str = "workspace.toggleSpecial";
pub const ACTION_SESSION_EXIT: &str = "session.exit";
pub const ACTION_OUTPUT_POWER: &str = "output.power";
pub const ACTION_KEYBOARD_CYCLE_LAYOUT: &str = "keyboard.cycleLayout";
pub const ACTION_SUBMAP_ENTER: &str = "submap.enter";
pub const ACTION_SUBMAP_RESET: &str = "submap.reset";
pub const ACTION_OVERVIEW_TOGGLE: &str = "overview.toggle";
pub const ACTION_CONFIG_RELOAD: &str = "config.reload";
pub const ACTION_CONFIG_AUTORELOAD: &str = "config.autoreload";
pub const ACTION_CURSOR_SET: &str = "cursor.set";
/// Re-apply the store's cursor theme live; no capability gate.
pub const ACTION_CURSOR_REASSERT: &str = "cursor.reassert";
/// Transient pointer visibility guard; prints the previous state.
pub const ACTION_CURSOR_VISIBILITY: &str = "cursor.visibility";
pub const ACTION_SCREEN_SHADER: &str = "decoration.screenShader";
/// Transient focus-follows-mouse override; prints the previous value.
pub const ACTION_FOCUS_FOLLOWS_MOUSE: &str = "input.focusFollowsMouse";
pub const ACTION_WORKSPACE_LAYOUT: &str = "workspace.layout";
pub const ACTION_BORDER_COLORS: &str = "decoration.borderColors";
pub const ACTION_GAME_MODE: &str = "decoration.gameMode";
pub const ACTION_NIGHT_LIGHT_ON: &str = "nightlight.on";
pub const ACTION_NIGHT_LIGHT_OFF: &str = "nightlight.off";
/// Touchpad lock: on|off|toggle|status|restore.
pub const ACTION_INPUT_TOUCHPAD: &str = "input.touchpad";
pub const ACTION_OUTPUT_CYCLE: &str = "output.cycle";
pub const ACTION_OUTPUT_ENABLE: &str = "output.enable";

/// The capability an action needs, or "" when it needs none, so callers
/// gate on one lookup instead of keeping their own table.
pub fn action_capability(action: &str) -> &'static str {
    match action {
        ACTION_WINDOW_PLACE => CAP_WINDOW_PLACE,
        ACTION_WINDOW_FLOAT
        | ACTION_WINDOW_MOVE_BY
        | ACTION_WINDOW_RESIZE_BY
        | ACTION_WINDOW_PRESET_HEIGHT
        | ACTION_WINDOW_PRESET_WIDTH
        | ACTION_WINDOW_CENTER
        | ACTION_WINDOW_MAXIMIZE
        | ACTION_WINDOW_MOVE_TO_OUTPUT_BY => CAP_WINDOW_FLOAT,
        ACTION_WINDOW_MOVE_TO_WORKSPACE
        | ACTION_WINDOW_MOVE_TO_WORKSPACE_BY
        | ACTION_WINDOW_SUMMON
        | ACTION_WORKSPACE_FOCUS
        | ACTION_WORKSPACE_CYCLE => CAP_WORKSPACES,
        ACTION_WORKSPACE_MOVE_TO_OUTPUT | ACTION_WORKSPACE_MOVE_TO_OUTPUT_BY => {
            CAP_WORKSPACE_MOVE_TO_OUTPUT
        }
        ACTION_WINDOW_HIDE | ACTION_WORKSPACE_TOGGLE_SPECIAL => CAP_SPECIAL_WORKSPACE,
        ACTION_SESSION_EXIT => CAP_SESSION_EXIT,
        ACTION_OUTPUT_POWER => CAP_OUTPUT_POWER,
        ACTION_KEYBOARD_CYCLE_LAYOUT => CAP_KEYBOARD_LAYOUT_SWITCH,
        ACTION_SUBMAP_ENTER | ACTION_SUBMAP_RESET => CAP_SUBMAP,
        ACTION_OVERVIEW_TOGGLE => CAP_NATIVE_OVERVIEW,
        ACTION_CONFIG_RELOAD | ACTION_CONFIG_AUTORELOAD => CAP_CONFIG_RELOAD,
        ACTION_CURSOR_SET => CAP_CURSOR_SET,
        ACTION_BORDER_COLORS => CAP_PALETTE_BORDER,
        ACTION_FOCUS_FOLLOWS_MOUSE | ACTION_GAME_MODE | ACTION_CURSOR_VISIBILITY => {
            CAP_LIVE_CONFIG_EVAL
        }
        ACTION_SCREEN_SHADER => CAP_SCREEN_SHADER,
        ACTION_WORKSPACE_LAYOUT => CAP_TILED_LAYOUT,
        ACTION_NIGHT_LIGHT_ON | ACTION_NIGHT_LIGHT_OFF => CAP_NIGHT_LIGHT,
        ACTION_INPUT_TOUCHPAD => CAP_TOUCHPAD_TOGGLE,
        ACTION_OUTPUT_CYCLE | ACTION_OUTPUT_ENABLE => CAP_MONITOR_CONFIG,
        _ => "",
    }
}

// --- binds ----------------------------------------------------------------

/// Who acts on a bind, so a consumer can section the legend by kind.
pub type BindKind = String;
pub const BIND_WM: &str = "wm";
pub const BIND_SHELL: &str = "shell";
pub const BIND_APP: &str = "app";
pub const BIND_CUSTOM: &str = "custom";

/// One line of the effective bind legend a provider reports.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BindRow {
    pub id: String,
    pub category: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub hint: String,
    /// Display tokens of the effective chord. None (JSON null) is a
    /// switched-off bind, matching Go's nil slice.
    pub keys: Option<Vec<String>>,
    /// The shipped chord the rebind is recorded over (`{n}` for families).
    pub default: String,
    /// The effective chord after the user's rebind; "" when switched off.
    pub chord: String,
    pub kind: BindKind,
    #[serde(default)]
    pub rebindable: bool,
    #[serde(default)]
    pub locked: bool,
    /// Why the running compositor cannot perform this bind.
    #[serde(default, skip_serializing_if = "is_empty_str")]
    pub unhonored: String,
    /// The user's own decision that this bind holds no chord.
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Mirrors the catalogue flag: the bind can move but never be
    /// switched off, so the Hub offers no Turn off for it.
    #[serde(rename = "noDisable", default, skip_serializing_if = "is_false")]
    pub no_disable: bool,
    /// The shipped chord as the active layout sends it, when that
    /// differs (e.g. SUPER + minus on AZERTY); empty otherwise.
    #[serde(rename = "layoutChord", default, skip_serializing_if = "is_empty_str")]
    pub layout_chord: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_round_trip_and_gates() {
        let caps: Caps = serde_json::from_str(
            r#"{"name":"hyprland","version":"v1","instance":"abc","supports":["workspaces","futureCap"],"workspaceModel":"fixed","foreignApis":["hyprctl"],"settingDomains":["desktop","wm.hyprland"],"configFiles":["hypr/user.lua"],"generatedFiles":[],"portalBackend":"hyprland","nightLightProcess":"hyprsunset","packages":["hyprland"],"windowRuleActions":["float"]}"#,
        )
        .unwrap();
        assert!(caps.has("workspaces"));
        assert!(
            caps.has("futureCap"),
            "unknown capabilities round-trip as strings"
        );
        assert!(!caps.has("plugins"));
        assert!(caps.owns_domain("wm.hyprland.plugins.enabled"));
        assert!(caps.owns_domain("desktop"));
        assert!(!caps.owns_domain("desktopx"));
        let encoded = serde_json::to_string(&caps).unwrap();
        assert!(
            !encoded.contains("generatedFiles"),
            "omitempty drops empty generatedFiles: {encoded}"
        );
        assert!(encoded.contains("\"workspaceModel\":\"fixed\""));
    }

    #[test]
    fn frame_and_window_omitempty_shapes() {
        let frame = Frame {
            kind: FRAME_FOCUS.to_string(),
            focused_output: "DP-1".to_string(),
            ..Frame::default()
        };
        assert_eq!(
            serde_json::to_string(&frame).unwrap(),
            r#"{"kind":"focus","focusedOutput":"DP-1"}"#
        );
        let window = Window {
            id: "0x1".to_string(),
            focus_order: 0,
            ..Window::default()
        };
        let encoded = serde_json::to_string(&window).unwrap();
        assert!(
            encoded.contains("\"focusOrder\":0"),
            "focusOrder carries no omitempty: {encoded}"
        );
        assert!(!encoded.contains("floating"), "{encoded}");
        let ready = Frame {
            kind: FRAME_READY.to_string(),
            ..Frame::default()
        };
        assert_eq!(
            serde_json::to_string(&ready).unwrap(),
            r#"{"kind":"ready"}"#
        );
    }

    #[test]
    fn action_capability_table() {
        assert_eq!(action_capability(ACTION_WINDOW_FLOAT), CAP_WINDOW_FLOAT);
        assert_eq!(action_capability(ACTION_WINDOW_PLACE), CAP_WINDOW_PLACE);
        assert!(ALL_CAPABILITIES.contains(&"windowPlace"));
        assert_eq!(action_capability(ACTION_WORKSPACE_FOCUS), CAP_WORKSPACES);
        assert_eq!(action_capability(ACTION_CURSOR_REASSERT), "");
        assert_eq!(action_capability("bogus.action"), "");
        assert_eq!(ALL_CAPABILITIES.len(), 40);
        assert_eq!(ALL_CAPABILITIES[0], "workspaces");
    }

    #[test]
    fn bind_row_keys_null_when_none() {
        let row = BindRow {
            id: "window.close".to_string(),
            keys: None,
            disabled: true,
            ..BindRow::default()
        };
        let encoded = serde_json::to_string(&row).unwrap();
        assert!(encoded.contains("\"keys\":null"), "{encoded}");
        assert!(encoded.contains("\"disabled\":true"), "{encoded}");
    }
}
