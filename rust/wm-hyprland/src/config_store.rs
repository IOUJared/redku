//! The neutral settings store as Hyprland reads it: the typed override
//! model the Lua generators consume, the desktop.json codec splitting it
//! across `desktop.*` and `wm.hyprland.*`, and the shared paths/helpers.
//! Mirrors `ryoku/wm/hyprland/config_store.go`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

fn is_false(value: &bool) -> bool {
    !*value
}

// Appearance: general / decoration / animations keywords.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Appearance {
    pub gaps_in: i64,
    pub gaps_out: i64,
    pub border_size: i64,
    pub rounding: i64,
    pub rounding_power: f64,
    pub active_opacity: f64,
    pub inactive_opacity: f64,
    pub dim_inactive: bool,
    pub dim_strength: f64,
    pub blur_enabled: bool,
    pub blur_size: i64,
    pub blur_passes: i64,
    pub blur_xray: bool,
    pub blur_vibrancy: f64,
    pub blur_noise: f64,
    pub shadow_enabled: bool,
    pub shadow_range: i64,
    pub shadow_power: i64,
    pub glow_enabled: bool,
    pub glow_range: i64,
    pub glow_color: String,
    pub animations: bool,
    pub layout: String,
    pub active_border: String,
    pub inactive_border: String,
    pub border_follows_palette: bool,
    pub resize_on_border: bool,
    pub snap_enabled: bool,
    pub wobbly_windows: bool,
    pub window_style: String,
    pub animated_border: bool,
    pub border_angle_speed: f64,
    pub fullscreen_opacity: f64,
    pub dim_special: f64,
    pub dim_around: f64,
    pub dim_modal: bool,
    pub border_part_of_window: bool,
    pub blur_contrast: f64,
    pub blur_brightness: f64,
    pub blur_special: bool,
    pub blur_popups: bool,
    pub blur_ignore_opacity: bool,
    pub blur_new_optimizations: bool,
    pub blur_vibrancy_darkness: f64,
    pub shadow_sharp: bool,
    pub shadow_scale: f64,
    pub shadow_color: String,
    pub extend_border_grab: i64,
    pub hover_icon_on_border: bool,
    pub no_focus_fallback: bool,
    pub resize_corner: i64,
    pub gaps_workspaces: i64,
}

impl Default for Appearance {
    fn default() -> Appearance {
        // The shipped defaults live in default_overrides(); a bare derive
        // default here is only the deserialize-missing-field floor and is
        // immediately overlaid by load_store's per-field merge.
        Appearance {
            gaps_in: 0,
            gaps_out: 0,
            border_size: 0,
            rounding: 0,
            rounding_power: 0.0,
            active_opacity: 0.0,
            inactive_opacity: 0.0,
            dim_inactive: false,
            dim_strength: 0.0,
            blur_enabled: false,
            blur_size: 0,
            blur_passes: 0,
            blur_xray: false,
            blur_vibrancy: 0.0,
            blur_noise: 0.0,
            shadow_enabled: false,
            shadow_range: 0,
            shadow_power: 0,
            glow_enabled: false,
            glow_range: 0,
            glow_color: String::new(),
            animations: false,
            layout: String::new(),
            active_border: String::new(),
            inactive_border: String::new(),
            border_follows_palette: false,
            resize_on_border: false,
            snap_enabled: false,
            wobbly_windows: false,
            window_style: String::new(),
            animated_border: false,
            border_angle_speed: 0.0,
            fullscreen_opacity: 0.0,
            dim_special: 0.0,
            dim_around: 0.0,
            dim_modal: false,
            border_part_of_window: false,
            blur_contrast: 0.0,
            blur_brightness: 0.0,
            blur_special: false,
            blur_popups: false,
            blur_ignore_opacity: false,
            blur_new_optimizations: false,
            blur_vibrancy_darkness: 0.0,
            shadow_sharp: false,
            shadow_scale: 0.0,
            shadow_color: String::new(),
            extend_border_grab: 0,
            hover_icon_on_border: false,
            no_focus_fallback: false,
            resize_corner: 0,
            gaps_workspaces: 0,
        }
    }
}

/// Render: compositor-owned colour-management behaviour.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Render {
    pub auto_hdr: bool,
}

/// Dwindle layout keywords, emitted diffed against the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Dwindle {
    pub preserve_split: bool,
    pub smart_split: bool,
    pub smart_resizing: bool,
    pub default_split_ratio: f64,
    /// follow | left/top | right/bottom
    pub force_split: String,
    pub use_active_for_splits: bool,
}

impl Default for Dwindle {
    fn default() -> Dwindle {
        Dwindle {
            preserve_split: false,
            smart_split: false,
            smart_resizing: false,
            default_split_ratio: 0.0,
            force_split: String::new(),
            use_active_for_splits: false,
        }
    }
}

/// Master layout keywords.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Master {
    pub mfact: f64,
    /// master | slave | inherit
    pub new_status: String,
    pub new_on_top: bool,
    /// left | right | top | bottom | center
    pub orientation: String,
    pub smart_resizing: bool,
}

impl Default for Master {
    fn default() -> Master {
        Master {
            mfact: 0.0,
            new_status: String::new(),
            new_on_top: false,
            orientation: String::new(),
            smart_resizing: false,
        }
    }
}

/// Input: the input keyword plus pointer-adjacent misc/gestures keys.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Input {
    pub kb_layout: String,
    pub kb_variant: String,
    pub kb_options: String,
    pub numlock_by_default: bool,
    pub follow_mouse: i64,
    pub sensitivity: f64,
    pub accel_profile: String,
    pub left_handed: bool,
    pub mouse_natural_scroll: bool,
    pub mouse_scroll_factor: f64,
    pub middle_click_paste: bool,
    pub natural_scroll: bool,
    pub tap_to_click: bool,
    pub tap_and_drag: bool,
    pub clickfinger: bool,
    pub middle_emulation: bool,
    pub touch_scroll_factor: f64,
    /// The touchpad's own pointer speed; `None` follows `sensitivity`
    /// (Hyprland has no touchpad-only leaf, so the provider pushes it
    /// per device instead of writing config).
    pub touch_sensitivity: Option<f64>,
    pub disable_while_typing: bool,
    pub repeat_rate: i64,
    pub repeat_delay: i64,
    pub workspace_swipe: bool,
    pub swipe_fingers: i64,
    pub swipe_invert: bool,
    pub swipe_create_new: bool,
    pub swipe_distance: i64,
}

impl Default for Input {
    fn default() -> Input {
        Input {
            kb_layout: String::new(),
            kb_variant: String::new(),
            kb_options: String::new(),
            numlock_by_default: false,
            follow_mouse: 0,
            sensitivity: 0.0,
            accel_profile: String::new(),
            left_handed: false,
            mouse_natural_scroll: false,
            mouse_scroll_factor: 0.0,
            middle_click_paste: false,
            natural_scroll: false,
            tap_to_click: false,
            tap_and_drag: false,
            clickfinger: false,
            middle_emulation: false,
            touch_scroll_factor: 0.0,
            touch_sensitivity: None,
            disable_while_typing: false,
            repeat_rate: 0,
            repeat_delay: 0,
            workspace_swipe: false,
            swipe_fingers: 0,
            swipe_invert: false,
            swipe_create_new: false,
            swipe_distance: 0,
        }
    }
}

/// Cursor: theme + size + the cursor-section niceties.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cursor {
    pub theme: String,
    pub size: i64,
    pub inactive_timeout: i64,
    pub hide_on_key_press: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvVar {
    pub key: String,
    pub value: String,
}

/// Neutral window-behaviour block.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Windows {
    pub tame_maximize_on_open: bool,
}

/// The provider-owned size of the Hub window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsWindow {
    pub mode: String,
    pub width: f64,
    pub height: f64,
}

impl Default for SettingsWindow {
    fn default() -> SettingsWindow {
        SettingsWindow {
            mode: String::new(),
            width: 0.0,
            height: 0.0,
        }
    }
}

pub fn normalize_settings_window(v: SettingsWindow) -> SettingsWindow {
    let mut v = v;
    if v.mode != "custom" {
        v.mode = "full".to_string();
    }
    v.width = v.width.clamp(0.25, 1.0);
    v.height = v.height.clamp(0.25, 1.0);
    v
}

/// One user window rule: optional class/title match + one action.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowRule {
    pub class: String,
    pub title: String,
    pub action: String,
    pub value: String,
}

/// Target a layer-shell surface by namespace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerRule {
    pub namespace: String,
    pub action: String,
    pub value: String,
}

/// Per-app appearance overrides. Numeric -1 and toggle "inherit" mean
/// leave alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppOverride {
    pub class: String,
    pub title: String,
    pub opacity: f64,
    pub rounding: i64,
    pub border_size: i64,
    pub blur: String,
    pub shadow: String,
    pub dim: String,
    pub anim: String,
    pub opaque: String,
}

impl Default for AppOverride {
    fn default() -> AppOverride {
        AppOverride {
            class: String::new(),
            title: String::new(),
            opacity: 0.0,
            rounding: 0,
            border_size: 0,
            blur: String::new(),
            shadow: String::new(),
            dim: String::new(),
            anim: String::new(),
            opaque: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Autostart {
    pub command: String,
}

/// A user shortcut. Action "exec" runs value; dispatcher actions take none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keybind {
    pub keys: String,
    pub action: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub release: bool,
}

/// A user bezier; only the two control points are stored.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimCurve {
    pub name: String,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

/// Override one animation leaf.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimItem {
    pub leaf: String,
    pub enabled: bool,
    pub speed: f64,
    pub bezier: String,
    pub style: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Anim {
    pub items: Vec<AnimItem>,
    pub curves: Vec<AnimCurve>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DynamicCursors {
    pub enabled: bool,
    /// rotate | tilt | stretch
    pub mode: String,
    pub shake: bool,
    pub magnify: f64,
}

impl Default for DynamicCursors {
    fn default() -> DynamicCursors {
        DynamicCursors {
            enabled: false,
            mode: String::new(),
            shake: false,
            magnify: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hyprbars {
    pub enabled: bool,
    pub height: i64,
    pub text_size: i64,
    pub blur: bool,
    pub buttons: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Imgborders {
    pub enabled: bool,
    pub image: String,
    pub sizes: String,
    pub insets: String,
    pub scale: f64,
    pub smooth: bool,
    pub blur: bool,
}

impl Default for Imgborders {
    fn default() -> Imgborders {
        Imgborders {
            enabled: false,
            image: String::new(),
            sizes: String::new(),
            insets: String::new(),
            scale: 0.0,
            smooth: false,
            blur: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hyprglass {
    pub enabled: bool,
    pub preset: String,
    pub blur_strength: f64,
    pub opacity: f64,
    pub tint: String,
    pub brightness: f64,
    pub theme: String,
}

impl Default for Hyprglass {
    fn default() -> Hyprglass {
        Hyprglass {
            enabled: false,
            preset: String::new(),
            blur_strength: 0.0,
            opacity: 0.0,
            tint: String::new(),
            brightness: 0.0,
            theme: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hyprfocus {
    pub enabled: bool,
    pub mode: String,
    pub opacity: f64,
    pub bounce: f64,
    pub slide: f64,
}

impl Default for Hyprfocus {
    fn default() -> Hyprfocus {
        Hyprfocus {
            enabled: false,
            mode: String::new(),
            opacity: 0.0,
            bounce: 0.0,
            slide: 0.0,
        }
    }
}

/// The official borders-plus-plus plugin: extra static borders.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BordersPlusPlus {
    pub enabled: bool,
    pub count: i64,
    pub natural_rounding: bool,
    pub color: String,
    pub size: i64,
}

/// Hyprgrass touch gestures.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hyprgrass {
    pub enabled: bool,
    pub sensitivity: f64,
    #[serde(rename = "longPressDelay")]
    pub long_press_delay: i64,
    #[serde(rename = "edgeMargin")]
    pub edge_margin: i64,
    #[serde(rename = "resizeOnBorderLongPress")]
    pub resize_on_border_long_press: bool,
    #[serde(rename = "threeFingerTap")]
    pub three_finger_tap: bool,
}

impl Default for Hyprgrass {
    fn default() -> Hyprgrass {
        Hyprgrass {
            enabled: false,
            sensitivity: 0.0,
            long_press_delay: 0,
            edge_margin: 0,
            resize_on_border_long_press: false,
            three_finger_tap: false,
        }
    }
}

/// Hyprland core scrolling layout config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hyprscrolling {
    pub column_width: f64,
    pub follow_focus: bool,
}

impl Default for Hyprscrolling {
    fn default() -> Hyprscrolling {
        Hyprscrolling {
            column_width: 0.0,
            follow_focus: false,
        }
    }
}

/// Redku's own keysounds plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keysounds {
    pub enabled: bool,
    pub profile: String,
    pub volume: f64,
    pub release: bool,
}

impl Default for Keysounds {
    fn default() -> Keysounds {
        Keysounds {
            enabled: false,
            profile: String::new(),
            volume: 0.0,
            release: false,
        }
    }
}

/// A plugin the user added from a git repository; config keys stored by
/// their full `plugin:` path.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtraPlugin {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<BTreeMap<String, Value>>,
}

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Plugins {
    #[serde(rename = "dynamicCursors")]
    pub dynamic_cursors: DynamicCursors,
    pub hyprbars: Hyprbars,
    pub imgborders: Imgborders,
    pub hyprglass: Hyprglass,
    pub hyprfocus: Hyprfocus,
    pub keysounds: Keysounds,
    pub hyprscrolling: Hyprscrolling,
    #[serde(rename = "borders-plus-plus")]
    pub borders_plus_plus: BordersPlusPlus,
    pub hyprgrass: Hyprgrass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<BTreeMap<String, ExtraPlugin>>,
}

/// The full override model the generators consume.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Overrides {
    pub appearance: Appearance,
    pub render: Render,
    pub dwindle: Dwindle,
    pub master: Master,
    pub input: Input,
    pub cursor: Cursor,
    pub windows: Windows,
    pub settings_window: SettingsWindow,
    pub env: Vec<EnvVar>,
    pub window_rules: Vec<WindowRule>,
    pub autostart: Vec<Autostart>,
    pub keybinds: Vec<Keybind>,
    pub anim: Anim,
    pub layer_rules: Vec<LayerRule>,
    pub app_overrides: Vec<AppOverride>,
    pub plugins: Plugins,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybind_rebinds: Option<BTreeMap<String, String>>,
    /// Default chords a config import must drop. Rendered before binds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbinds: Vec<String>,
    /// Shipped chords the user switched off, distinct from `unbinds`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keybind_disabled: Vec<String>,
    /// The store carries an explicit input section, so genConfig pins the
    /// kb_* keys unconditionally. Not persisted.
    #[serde(skip)]
    pub input_saved: bool,
}

/// Mirrors the shipped Hyprland modules so a diff against it writes only
/// real divergences.
pub fn default_overrides() -> Overrides {
    Overrides {
        appearance: Appearance {
            gaps_in: 12,
            gaps_out: 18,
            border_size: 2,
            rounding: 0,
            rounding_power: 4.0,
            active_opacity: 1.0,
            inactive_opacity: 0.94,
            dim_inactive: false,
            dim_strength: 0.5,
            blur_enabled: true,
            blur_size: 4,
            blur_passes: 1,
            blur_xray: false,
            blur_vibrancy: 0.17,
            blur_noise: 0.01,
            shadow_enabled: true,
            shadow_range: 45,
            shadow_power: 4,
            glow_enabled: false,
            glow_range: 10,
            glow_color: "#ee33cc".to_string(),
            animations: true,
            layout: "dwindle".to_string(),
            active_border: "#e0563b".to_string(),
            inactive_border: "#313a4d".to_string(),
            border_follows_palette: true,
            resize_on_border: true,
            snap_enabled: false,
            wobbly_windows: false,
            window_style: "pop".to_string(),
            animated_border: false,
            border_angle_speed: 3.0,
            fullscreen_opacity: 1.0,
            dim_special: 0.2,
            dim_around: 0.4,
            dim_modal: true,
            border_part_of_window: true,
            blur_contrast: 0.8916,
            blur_brightness: 1.0,
            blur_special: false,
            blur_popups: false,
            blur_ignore_opacity: true,
            blur_new_optimizations: true,
            blur_vibrancy_darkness: 0.0,
            shadow_sharp: false,
            shadow_scale: 1.0,
            shadow_color: "#000000".to_string(),
            extend_border_grab: 15,
            hover_icon_on_border: true,
            no_focus_fallback: false,
            resize_corner: 0,
            gaps_workspaces: 0,
        },
        render: Render { auto_hdr: false },
        dwindle: Dwindle {
            preserve_split: false,
            smart_split: false,
            smart_resizing: true,
            default_split_ratio: 1.0,
            force_split: "follow".to_string(),
            use_active_for_splits: true,
        },
        master: Master {
            mfact: 0.55,
            new_status: "slave".to_string(),
            new_on_top: false,
            orientation: "left".to_string(),
            smart_resizing: true,
        },
        input: Input {
            kb_layout: "us".to_string(),
            kb_variant: String::new(),
            kb_options: String::new(),
            numlock_by_default: false,
            follow_mouse: 1,
            sensitivity: 0.0,
            accel_profile: String::new(),
            left_handed: false,
            mouse_natural_scroll: false,
            mouse_scroll_factor: 1.0,
            middle_click_paste: true,
            natural_scroll: false,
            tap_to_click: true,
            tap_and_drag: true,
            clickfinger: true,
            middle_emulation: false,
            touch_scroll_factor: 1.0,
            touch_sensitivity: None,
            disable_while_typing: true,
            repeat_rate: 25,
            repeat_delay: 600,
            workspace_swipe: false,
            swipe_fingers: 3,
            swipe_invert: true,
            swipe_create_new: true,
            swipe_distance: 300,
        },
        cursor: Cursor {
            theme: "Bibata-Modern-Ice".to_string(),
            size: 24,
            inactive_timeout: 0,
            hide_on_key_press: false,
        },
        windows: Windows {
            tame_maximize_on_open: true,
        },
        settings_window: SettingsWindow {
            mode: "full".to_string(),
            width: 0.5,
            height: 0.5,
        },
        env: Vec::new(),
        window_rules: Vec::new(),
        autostart: Vec::new(),
        keybinds: Vec::new(),
        anim: Anim {
            items: Vec::new(),
            curves: Vec::new(),
        },
        layer_rules: Vec::new(),
        app_overrides: Vec::new(),
        plugins: Plugins {
            dynamic_cursors: DynamicCursors {
                enabled: false,
                mode: "tilt".to_string(),
                shake: true,
                magnify: 4.0,
            },
            hyprbars: Hyprbars {
                enabled: false,
                height: 26,
                text_size: 11,
                blur: true,
                buttons: true,
            },
            imgborders: Imgborders {
                enabled: false,
                image: String::new(),
                sizes: "8,8,8,8".to_string(),
                insets: "0,0,0,0".to_string(),
                scale: 1.0,
                smooth: true,
                blur: false,
            },
            hyprglass: Hyprglass {
                enabled: false,
                preset: "clear".to_string(),
                blur_strength: 2.0,
                opacity: 1.0,
                tint: "8899aa22".to_string(),
                brightness: 1.0,
                theme: "dark".to_string(),
            },
            hyprfocus: Hyprfocus {
                enabled: false,
                mode: "flash".to_string(),
                opacity: 0.8,
                bounce: 0.95,
                slide: 20.0,
            },
            keysounds: Keysounds {
                enabled: false,
                profile: "cherry-mx-brown".to_string(),
                volume: 0.6,
                release: true,
            },
            hyprscrolling: Hyprscrolling {
                column_width: 0.5,
                follow_focus: true,
            },
            borders_plus_plus: BordersPlusPlus {
                enabled: false,
                count: 1,
                natural_rounding: true,
                color: "#e0563b".to_string(),
                size: 2,
            },
            hyprgrass: Hyprgrass {
                enabled: false,
                sensitivity: 1.0,
                long_press_delay: 400,
                edge_margin: 10,
                resize_on_border_long_press: false,
                three_finger_tap: false,
            },
            extra: None,
        },
        apps: None,
        keybind_rebinds: None,
        unbinds: Vec::new(),
        keybind_disabled: Vec::new(),
        input_saved: false,
    }
}

/// Top-level Overrides fields with no neutral meaning; persist under
/// `wm.hyprland.*`. The one split table, driving reader and writer.
pub const WM_HYPRLAND_FIELDS: &[&str] = &[
    "dwindle",
    "render",
    "master",
    "anim",
    "layerRules",
    "plugins",
    "settingsWindow",
];

/// desktop.json on disk: `{ "desktop": {...}, "wm": { "hyprland": {...} } }`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NeutralStore {
    #[serde(default)]
    pub desktop: BTreeMap<String, Value>,
    pub wm: NeutralWm,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NeutralWm {
    #[serde(default)]
    pub hyprland: BTreeMap<String, Value>,
}

/// Reads desktop.json, None when absent or unparseable.
pub fn read_neutral_store(path: &Path) -> Option<NeutralStore> {
    let body = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&body).ok()?;
    let object = value.as_object()?;
    let namespace = |key: &str| -> Option<BTreeMap<String, Value>> {
        match object.get(key) {
            None | Some(Value::Null) => Some(BTreeMap::new()),
            Some(Value::Object(map)) => {
                Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            }
            Some(_) => None,
        }
    };
    let desktop = namespace("desktop")?;
    let wm_value = object.get("wm").cloned().unwrap_or(Value::Null);
    let hyprland = match &wm_value {
        Value::Null => BTreeMap::new(),
        Value::Object(map) => match map.get("hyprland") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(Value::Object(inner)) => {
                inner.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            }
            Some(_) => return None,
        },
        _ => return None,
    };
    Some(NeutralStore {
        desktop,
        wm: NeutralWm { hyprland },
    })
}

/// Reads desktop.json into the override model with defaults filled. The
/// merge is namespace-agnostic, so a key under the wrong namespace is
/// still honoured; `wm.hyprland` wins over `desktop` on a clash.
pub fn load_store(path: &Path) -> Overrides {
    let mut overrides = default_overrides();
    let Some(ns) = read_neutral_store(path) else {
        return normalize_overrides(overrides);
    };
    let mut flat: BTreeMap<String, Value> = BTreeMap::new();
    flat.extend(ns.desktop.iter().map(|(k, v)| (k.clone(), v.clone())));
    flat.extend(ns.wm.hyprland.iter().map(|(k, v)| (k.clone(), v.clone())));
    if let Some(input) = flat.get("input") {
        if !input.is_null() {
            overrides.input_saved = true;
        }
    }
    merge_flat_into(&mut overrides, &flat);
    overrides.cursor.theme = redku_wm::cursor::resolve_cursor_theme(&overrides.cursor.theme);
    normalize_overrides(overrides)
}

/// Deep-merges the user section over the default section value, the way
/// Go's unmarshal-onto-a-filled-struct keeps defaults for fields a
/// partial section omits. Objects merge key by key; anything else (and
/// arrays) replaces wholesale.
fn overlay_value(base: Value, overlay: &Value) -> Value {
    match (base, overlay) {
        (Value::Object(mut base_map), Value::Object(overlay_map)) => {
            for (key, value) in overlay_map {
                let merged = match base_map.remove(key) {
                    Some(existing) => overlay_value(existing, value),
                    None => value.clone(),
                };
                base_map.insert(key.clone(), merged);
            }
            Value::Object(base_map)
        }
        (_, overlay) => overlay.clone(),
    }
}

fn merge_flat_into(overrides: &mut Overrides, flat: &BTreeMap<String, Value>) {
    let defaults = serde_json::to_value(default_overrides()).unwrap_or(Value::Null);
    let defaults_obj = defaults.as_object().cloned().unwrap_or_default();
    macro_rules! field {
        ($key:literal, $slot:expr) => {
            if let Some(value) = flat.get($key) {
                let base = defaults_obj.get($key).cloned().unwrap_or(Value::Null);
                if let Ok(decoded) = serde_json::from_value::<_>(overlay_value(base, value)) {
                    $slot = decoded;
                }
            }
        };
    }
    field!("appearance", overrides.appearance);
    field!("render", overrides.render);
    field!("dwindle", overrides.dwindle);
    field!("master", overrides.master);
    field!("input", overrides.input);
    field!("cursor", overrides.cursor);
    field!("windows", overrides.windows);
    field!("settingsWindow", overrides.settings_window);
    field!("env", overrides.env);
    field!("windowRules", overrides.window_rules);
    field!("autostart", overrides.autostart);
    field!("keybinds", overrides.keybinds);
    field!("anim", overrides.anim);
    field!("layerRules", overrides.layer_rules);
    field!("appOverrides", overrides.app_overrides);
    field!("plugins", overrides.plugins);
    field!("apps", overrides.apps);
    field!("keybindRebinds", overrides.keybind_rebinds);
    field!("unbinds", overrides.unbinds);
    field!("keybindDisabled", overrides.keybind_disabled);
}

/// Replaces partial-store gaps so generators never see a missing slice;
/// clamps the settings window.
pub fn normalize_overrides(mut overrides: Overrides) -> Overrides {
    overrides.settings_window = normalize_settings_window(overrides.settings_window);
    overrides
}

/// Renders an Overrides as the namespaced desktop.json tree.
pub fn split_store(overrides: &Overrides) -> NeutralStore {
    let flat: Value = serde_json::to_value(overrides).unwrap_or(Value::Null);
    let mut ns = NeutralStore::default();
    if let Value::Object(map) = flat {
        for (key, value) in map {
            if WM_HYPRLAND_FIELDS.contains(&key.as_str()) {
                ns.wm.hyprland.insert(key, value);
            } else {
                ns.desktop.insert(key, value);
            }
        }
    }
    ns
}

// --- paths ----------------------------------------------------------------

pub fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config"),
    }
}

pub fn ryoku_config_dir() -> PathBuf {
    config_home().join("redku")
}

pub fn desktop_store_path() -> PathBuf {
    ryoku_config_dir().join("desktop.json")
}

pub fn hypr_config_dir() -> PathBuf {
    config_home().join("hypr")
}

pub fn user_edits_hypr_dir() -> PathBuf {
    ryoku_config_dir().join("user_edits").join("hypr")
}

pub fn shell_store_path() -> PathBuf {
    ryoku_config_dir().join("shell.json")
}

pub fn theme_state_path() -> PathBuf {
    ryoku_config_dir().join("theme.json")
}

// --- theme state ----------------------------------------------------------

/// Whether window colours come from a live palette rather than the
/// user's fixed border choice.
pub fn palette_driven() -> bool {
    load_follow_wallpaper() || static_theme_active()
}

/// Border tracks the live palette only when the theme drives colours and
/// the user has not pinned a fixed border colour in the store.
pub fn border_follows_palette(overrides: &Overrides) -> bool {
    palette_driven() && overrides.appearance.border_follows_palette
}

pub fn load_follow_wallpaper() -> bool {
    load_follow_wallpaper_at(&theme_state_path())
}

fn load_follow_wallpaper_at(path: &Path) -> bool {
    let mut follow = true;
    if let Ok(body) = std::fs::read(path) {
        if let Ok(value) = serde_json::from_slice::<Value>(&body) {
            if let Some(flag) = value.get("followWallpaper").and_then(Value::as_bool) {
                follow = flag;
            }
        }
    }
    follow
}

fn static_theme_active() -> bool {
    static_theme_active_at(&shell_store_path())
}

fn static_theme_active_at(path: &Path) -> bool {
    let Ok(body) = std::fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&body) else {
        return false;
    };
    let theme = value
        .get("theme")
        .and_then(|theme| theme.get("theme"))
        .and_then(Value::as_str)
        .unwrap_or("");
    !matches!(theme, "" | "Default" | "Wallpaper")
}

// --- disk + lua helpers ---------------------------------------------------

pub fn file_exists(path: &Path) -> bool {
    path.exists()
}

pub fn atomic_write(path: &Path, body: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::DirBuilder::new()
        .mode(0o755)
        .recursive(true)
        .create(dir)
        .map_err(|err| err.to_string())?;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{unique}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|err| err.to_string())?;
        file.write_all(body).map_err(|err| err.to_string())?;
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(mode))
                .map_err(|err| err.to_string())?;
        }
        file.flush().map_err(|err| err.to_string())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

/// Authors a generated file in the user_edits tree and reflects the same
/// bytes into the live hypr dir so a reload picks them up at once.
pub fn write_overlay_lua(name: &str, body: &[u8]) -> Result<(), String> {
    atomic_write(&user_edits_hypr_dir().join(name), body, 0o644)?;
    atomic_write(&hypr_config_dir().join(name), body, 0o644)
}

pub fn lua_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Go's `%g` for the magnitudes Lua config carries, then luaNum's `.0`
/// rule for integral renderings.
pub fn lua_num(value: f64) -> String {
    let mut rendered = go_g(value);
    if !rendered.contains(['.', 'e', 'E']) {
        rendered.push_str(".0");
    }
    rendered
}

fn go_g(value: f64) -> String {
    if value == 0.0 {
        return if value.is_sign_negative() && value.is_infinite() {
            "-Inf".to_string()
        } else {
            "0".to_string()
        };
    }
    let abs = value.abs();
    if !(1e-4..1e21).contains(&abs) {
        // Go %g exponent form: mantissa (shortest), then e±NN.
        let sci = format!("{value:e}");
        if let Some((mantissa, exponent)) = sci.split_once('e') {
            let exp: i32 = exponent.parse().unwrap_or(0);
            return format!("{mantissa}e{exp:+03}");
        }
        return sci;
    }
    format!("{value}")
}

/// "#rrggbb" (or "rrggbb") -> Hyprland's rgb(rrggbb) form.
pub fn lua_rgb(hex: &str) -> String {
    let h = hex.trim().strip_prefix('#').unwrap_or_else(|| hex.trim());
    format!("rgb({h})")
}

/// Parses a leading float the way Go's Sscanf "%g" does.
pub fn parse_float(text: &str, fallback: f64) -> f64 {
    let trimmed = text.trim();
    for end in (1..=trimmed.len()).rev() {
        if let Ok(value) = trimmed[..end].parse::<f64>() {
            return value;
        }
    }
    fallback
}

/// "1500x850" (or "1500 850" / "1500,850") -> two ints.
pub fn parse_wxh(text: &str) -> (i64, i64) {
    let replaced: String = text
        .chars()
        .map(|ch| {
            if ch == 'x' || ch == 'X' || ch == ',' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let mut numbers = replaced.split_whitespace();
    let parse_one = |slot: Option<&str>| slot.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    let first = numbers.next();
    let second = numbers.next();
    (parse_one(first), parse_one(second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_store_merges_defaults_and_namespaces() {
        let dir = crate::fake::TempDir::new("store-merge");
        let path = dir.write(
            "desktop.json",
            br#"{"desktop":{"appearance":{"gapsIn":7},"input":{"kbLayout":"de"}},"wm":{"hyprland":{"appearance":{"borderSize":5},"render":{"autoHdr":true}}}}"#,
        );
        let overrides = load_store(&path);
        // wm.hyprland.appearance replaces desktop.appearance wholesale in
        // Go's flat merge, so gapsIn falls back to the shipped default.
        assert_eq!(overrides.appearance.gaps_in, 12);
        assert_eq!(overrides.appearance.border_size, 5, "wm.hyprland wins");
        assert!(overrides.render.auto_hdr);
        assert_eq!(
            overrides.appearance.gaps_out,
            default_overrides().appearance.gaps_out,
            "unspecified leaves keep defaults"
        );
        assert!(overrides.input_saved);
        assert_eq!(overrides.input.kb_layout, "de");
    }

    #[test]
    fn load_store_missing_file_is_defaults() {
        let overrides = load_store(Path::new("/nonexistent/desktop.json"));
        assert_eq!(overrides, {
            let mut expected = default_overrides();
            expected.settings_window = normalize_settings_window(expected.settings_window);
            expected
        });
    }

    #[test]
    fn load_store_resolves_dynamic_cursor() {
        let dir = crate::fake::TempDir::new("store-cursor");
        let path = dir.write(
            "desktop.json",
            br#"{"desktop":{"cursor":{"theme":"DYNAMIC","size":18}}}"#,
        );
        let overrides = load_store(&path);
        assert_eq!(overrides.cursor.theme, "Bibata-Material-Redku");
        assert_eq!(overrides.cursor.size, 18);
    }

    #[test]
    fn split_store_partitions_fields() {
        let mut overrides = default_overrides();
        overrides.appearance.gaps_in = 3;
        overrides.render.auto_hdr = true;
        let ns = split_store(&overrides);
        assert!(ns.desktop.contains_key("appearance"));
        assert!(!ns.wm.hyprland.contains_key("appearance"));
        assert!(ns.wm.hyprland.contains_key("render"));
        assert!(ns.wm.hyprland.contains_key("dwindle"));
        assert!(ns.desktop.contains_key("input"));
    }

    #[test]
    fn settings_window_normalizes() {
        let full = normalize_settings_window(SettingsWindow {
            mode: "weird".into(),
            width: 0.1,
            height: 2.0,
        });
        assert_eq!(full.mode, "full");
        assert_eq!(full.width, 0.25);
        assert_eq!(full.height, 1.0);
        let custom = normalize_settings_window(SettingsWindow {
            mode: "custom".into(),
            width: 0.5,
            height: 0.5,
        });
        assert_eq!(custom.mode, "custom");
    }

    #[test]
    fn lua_helpers_golden() {
        assert_eq!(lua_str("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(lua_num(4.0), "4.0");
        assert_eq!(lua_num(0.5), "0.5");
        assert_eq!(lua_num(0.8916), "0.8916");
        assert_eq!(lua_num(0.0), "0.0");
        assert_eq!(lua_rgb("#e0563b"), "rgb(e0563b)");
        assert_eq!(lua_rgb("e0563b"), "rgb(e0563b)");
        assert_eq!(parse_float("12.5junk", 1.0), 12.5);
        assert_eq!(parse_float("junk", 1.0), 1.0);
        assert_eq!(parse_wxh("1500x850"), (1500, 850));
        assert_eq!(parse_wxh("1500 850"), (1500, 850));
        assert_eq!(parse_wxh("1500,850"), (1500, 850));
        assert_eq!(parse_wxh("junk"), (0, 0));
    }

    #[test]
    fn theme_state_readers() {
        let dir = crate::fake::TempDir::new("theme-state");
        let theme_path = dir.path().join("theme.json");
        assert!(
            load_follow_wallpaper_at(&theme_path),
            "missing defaults to follow"
        );
        std::fs::write(&theme_path, br#"{"followWallpaper":false}"#).unwrap();
        assert!(!load_follow_wallpaper_at(&theme_path));
        let shell_path = dir.path().join("shell.json");
        assert!(!static_theme_active_at(&shell_path));
        std::fs::write(&shell_path, br#"{"theme":{"theme":"Default"}}"#).unwrap();
        assert!(!static_theme_active_at(&shell_path));
        std::fs::write(&shell_path, br#"{"theme":{"theme":"Catppuccin"}}"#).unwrap();
        assert!(static_theme_active_at(&shell_path));
    }

    #[test]
    fn atomic_write_replaces_and_modes() {
        use std::os::unix::fs::MetadataExt;
        let dir = crate::fake::TempDir::new("atomic");
        let path = dir.path().join("sub").join("file.lua");
        atomic_write(&path, b"one", 0o644).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        atomic_write(&path, b"two", 0o600).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    }
}
