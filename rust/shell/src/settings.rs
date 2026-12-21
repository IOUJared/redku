//! The settings topic + store (settings.go): the daemon is the sole writer
//! of ~/.config/redku/shell.json. Subscribers receive the whole file as one
//! JSON frame (plus caps/deadKeys/windowRuleActions gating keys when a
//! provider has been probed); edits arrive as settings.patch /
//! settings.reset calls, acked through the shared call framing (id echo,
//! {ok,error} replies). Schema keys are validated/clamped exactly as Go;
//! unowned top-level keys pass through verbatim.
//!
//! Differences from Go, deliberate: the store keeps the file as a
//! serde_json tree instead of a typed struct + raw map pair (normalize
//! walks the tree with the same rules and Go-shaped error strings).
//! The file watch (settings_watch) is ancestor inotify plus a 5 s
//! content resync, with the pre-inotify 50 ms content poll as the
//! failure fallback — rename-replace, missing-parent and same-stat
//! rewrites behave the same from outside either way.

use std::collections::{BTreeMap, HashSet};
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::daemon::Daemon;
use crate::theming::perfconfig::ryoku_config_dir;

type OnChange = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

static GLOBAL_STORE: Mutex<Option<Arc<SettingsStore>>> = Mutex::new(None);

pub(crate) fn set_global_store(store: Arc<SettingsStore>) {
    *GLOBAL_STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
}

pub(crate) fn global_store() -> Option<Arc<SettingsStore>> {
    GLOBAL_STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub(crate) fn bool_at_global(path: &str) -> bool {
    global_store().map(|s| s.bool_at(path)).unwrap_or(false)
}

// --- schema constants (settings.go) ----------------------------------------

pub(crate) const CONTRACT_KEYS: &[&str] = &[
    "deckFrostEnabled",
    "deckFrost",
    "showJapaneseGloss",
    "general",
    "theme",
    "bars",
    "menus",
    "notifications",
    "controls",
    "batteryAlerts",
    "sounds",
    "audio",
];

/// Schema namespaces other writers share: their typed fields are
/// validated, and any other key in them is kept as written (the audio
/// object also holds `audio.boost`, which no schema here models).
pub(crate) const OPEN_CONTRACT_KEYS: &[&str] = &["audio"];

fn retired_message(key: &str) -> Option<&'static str> {
    match key {
        "sidebars" => Some("sidebars settings are retired"),
        "ask" => Some("ask settings are retired"),
        "phone" => Some("phone settings are retired"),
        "gamebar" => Some("gamebar settings are retired"),
        "wallpaper" => {
            Some("wallpaper settings are retired; the wallpaper picker sets the still directly")
        }
        _ => None,
    }
}

const POSITION_VALUES: &[&str] = &[
    "Left",
    "Right",
    "Top",
    "TopLeft",
    "TopRight",
    "Bottom",
    "BottomLeft",
    "BottomRight",
];
const NOTIFICATION_POS_VALUES: &[&str] = &["Left", "Right", "Center", "BottomRight"];
const MENU_EXPANSION_VALUES: &[&str] =
    &["AlwaysExpanded", "ExpandBothWays", "ExpandUp", "ExpandDown"];
const TEMP_UNIT_VALUES: &[&str] = &["Metric", "Imperial"];
const QUICK_SETTINGS_ICON_VALS: &[&str] = &["Arch", "Fedora", "Hyprland", "Nix"];
const MATUGEN_PREF_VALUES: &[&str] = &[
    "Darkness",
    "Lightness",
    "Saturation",
    "LessSaturation",
    "Value",
];
const MATUGEN_TYPE_VALUES: &[&str] = &[
    "Content",
    "Expressive",
    "Fidelity",
    "FruitSalad",
    "Monochrome",
    "Neutral",
    "Rainbow",
    "TonalSpot",
    "Vibrant",
];
const MATUGEN_MODE_VALUES: &[&str] = &["Light", "Dark"];
const ORIENTATION_VALUES: &[&str] = &["Horizontal", "Vertical"];
const LOC_QUERY_TYPE_VALUES: &[&str] = &["Coordinates", "City"];
const CONTROL_SECTION_IDS: &[&str] = &[
    "vitals",
    "connections",
    "powerProfile",
    "media",
    "levels",
    "bottomControls",
];
const CONTROL_POSITION_VALUES: &[&str] = &["top-left", "top-center", "top-right", "center"];
const CONTROL_ELEMENT_IDS: &[&str] = &[
    "identity",
    "cpu",
    "cpuTemperature",
    "liveGraph",
    "memory",
    "gpu",
    "network",
    "disk",
    "battery",
    "wifi",
    "bluetooth",
    "ethernet",
    "vpn",
    "mediaArtwork",
    "mediaTrack",
    "mediaTransport",
    "volume",
    "brightness",
    "lock",
    "sleep",
    "logout",
    "restart",
    "powerOff",
    "nightLight",
    "keepAwake",
    "doNotDisturb",
    "micMute",
    "gamingMode",
    "panelSettings",
    "pluginCards",
];
const BAR_WIDGET_VALUES: &[&str] = &[
    "AudioInput",
    "AudioOutput",
    "Battery",
    "Bluetooth",
    "Clipboard",
    "Clock",
    "HyprlandDock",
    "HyprlandLayoutSwitcher",
    "HyprlandWorkspaces",
    "HyprPicker",
    "Lock",
    "Logout",
    "Network",
    "Notifications",
    "PowerProfile",
    "QuickSettings",
    "Reboot",
    "RecordingIndicator",
    "Screenshot",
    "Shutdown",
    "Tray",
    "VpnIndicator",
    "Wallpaper",
];
const MENU_WIDGET_VALUES: &[&str] = &[
    "AudioInput",
    "AudioOutput",
    "Bluetooth",
    "Calendar",
    "Clipboard",
    "Clock",
    "Container",
    "Divider",
    "MediaPlayer",
    "Network",
    "Notifications",
    "PowerProfiles",
    "QuickActions",
    "Spacer",
    "ThemePicker",
    "Wallpaper",
    "Weather",
];
const QUICK_ACTION_VALUES: &[&str] = &[
    "AirplaneMode",
    "DoNotDisturb",
    "ColorPicker",
    "IdleInhibitor",
    "Lock",
    "Logout",
    "NightLight",
    "Reboot",
    "Settings",
    "Shutdown",
];

pub(crate) const SOUND_NAMES: &[&str] = &[
    "notification",
    "notification-critical",
    "power-plug",
    "power-unplug",
    "battery-low",
    "battery-full",
    "device-added",
    "device-removed",
    "shutter",
    "volume-change",
];
const SOUND_FILE_EXTS: &[&str] = &[".oga", ".ogg", ".opus", ".wav", ".flac", ".mp3"];

fn mw(kind: &str) -> Value {
    json!({ "type": kind })
}
fn spc(size: i64) -> Value {
    json!({ "type": "Spacer", "size": size })
}
fn qa(actions: &[&str]) -> Value {
    json!({ "type": "QuickActions", "actions": actions })
}

pub(crate) fn default_settings_map() -> Map<String, Value> {
    let menu = |pos: &str, width: i64, widgets: Vec<Value>| json!({ "position": pos, "minimum_width": width, "widgets": widgets });
    let hbar = json!({
        "minimum_height": 0, "reveal_by_default": true,
        "left_widgets": [], "center_widgets": [], "right_widgets": []
    });
    let vbar_empty = json!({
        "minimum_width": 0, "reveal_by_default": true,
        "top_widgets": [], "center_widgets": [], "bottom_widgets": []
    });
    let sound_on = json!({ "enabled": true, "file": "" });
    let sound_off = json!({ "enabled": false, "file": "" });
    let value = json!({
        "deckFrostEnabled": true,
        "deckFrost": 0.45,
        "showJapaneseGloss": true,
        "general": {
            "clock_format_24_h": false,
            "weather_location_query": { "type": "Coordinates", "lat": 0, "lon": 0, "name": "", "country": "" },
            "temperature_unit": "Metric"
        },
        "theme": {
            "theme": "Default",
            "matugen": { "preference": "Darkness", "scheme_type": "TonalSpot", "mode": "Dark", "contrast": 0 },
            "motion": { "scale": 1, "reduce": false },
            "effects": { "glass": true, "shadows": true },
            "attributes": {
                "font": { "primary": "", "secondary": "", "tertiary": "" },
                "sizing": { "radius_widget": 8, "radius_window": 8, "border_width": 2 },
                "window_opacity": 1
            }
        },
        "bars": {
            "frame": { "monitor_filter": [] },
            "widgets": { "quick_settings": { "icon": "Arch" } },
            "top_bar": hbar,
            "bottom_bar": hbar,
            "left_bar": {
                "minimum_width": 0, "reveal_by_default": true,
                "top_widgets": ["QuickSettings", "HyprlandWorkspaces"],
                "center_widgets": ["HyprlandDock"],
                "bottom_widgets": ["RecordingIndicator", "Tray", "Screenshot", "Wallpaper", "Clipboard",
                    "Notifications", "AudioInput", "AudioOutput", "Bluetooth", "Network", "Battery", "Clock"]
            },
            "right_bar": vbar_empty
        },
        "menus": {
            "clock_menu": menu("Left", 410, vec![mw("Calendar"), spc(20), mw("Weather")]),
            "clipboard_menu": menu("Left", 410, vec![mw("Clipboard")]),
            "quick_settings_menu": menu("Left", 410, vec![
                mw("Clock"), mw("Network"), mw("Bluetooth"), mw("AudioOutput"), mw("AudioInput"),
                mw("PowerProfiles"), mw("MediaPlayer"),
                spc(20), qa(&["AirplaneMode", "NightLight", "ColorPicker", "Settings"]),
                spc(20), qa(&["Logout", "Lock", "Reboot", "Shutdown"]),
            ]),
            "notification_menu": menu("Left", 410, vec![mw("Notifications")]),
            "left_menu_expansion_type": "AlwaysExpanded",
            "right_menu_expansion_type": "AlwaysExpanded"
        },
        "notifications": { "notification_position": "Right", "popup_window_margins": 0, "show_images": false },
        "controls": {
            "position": "top-right",
            "edgeGap": 12,
            "sections": [
                { "id": "connections", "visible": true },
                { "id": "levels", "visible": true },
                { "id": "media", "visible": false },
                { "id": "powerProfile", "visible": true },
                { "id": "vitals", "visible": true },
                { "id": "bottomControls", "visible": true }
            ],
            "hidden": []
        },
        "batteryAlerts": {
            "warningEnabled": true, "criticalEnabled": true, "enabled": true,
            "warningPercent": 25, "criticalPercent": 10
        },
        "sounds": {
            "enabled": true,
            "volume": 100,
            "events": {
                "notification": sound_on.clone(),
                "notification-critical": sound_on.clone(),
                "power-plug": sound_on.clone(),
                "power-unplug": sound_on.clone(),
                "battery-low": sound_on.clone(),
                "battery-full": sound_on.clone(),
                "device-added": sound_off.clone(),
                "device-removed": sound_off.clone(),
                "shutter": sound_on.clone(),
                "volume-change": sound_on
            }
        },
        "audio": { "volumeStep": 5 }
    });
    value.as_object().cloned().unwrap_or_default()
}

// --- path helpers ------------------------------------------------------------

pub(crate) fn split_path(path: &str) -> Result<Vec<String>, String> {
    if path.is_empty() {
        return Err("empty path".to_string());
    }
    let segs: Vec<String> = path.split('.').map(|s| s.to_string()).collect();
    if segs.iter().any(|s| s.is_empty()) {
        return Err(format!("malformed path {path:?}: empty segment"));
    }
    Ok(segs)
}

fn get_by_path_value<'a>(root: &'a Value, segs: &[String]) -> Result<&'a Value, String> {
    let mut cur = root;
    for seg in segs {
        match cur.as_object() {
            Some(obj) => {
                cur = obj
                    .get(seg)
                    .ok_or_else(|| format!("unknown setting {:?}", segs.join(".")))?;
            }
            None => {
                return Err(format!(
                    "path {:?}: {:?} is not an object",
                    segs.join("."),
                    seg
                ))
            }
        }
    }
    Ok(cur)
}

fn set_by_path(
    m: &mut Map<String, Value>,
    segs: &[String],
    value: Value,
    create: bool,
) -> Result<(), String> {
    fn descend<'a>(
        cur: &'a mut Map<String, Value>,
        segs: &[String],
        idx: usize,
        create: bool,
    ) -> Result<&'a mut Map<String, Value>, String> {
        if idx + 1 == segs.len() {
            return Ok(cur);
        }
        let seg = &segs[idx];
        if !cur.contains_key(seg) {
            if !create {
                return Err(format!("unknown setting {:?}", segs.join(".")));
            }
            cur.insert(seg.clone(), Value::Object(Map::new()));
        }
        match cur.get_mut(seg) {
            Some(Value::Object(next)) => descend(next, segs, idx + 1, create),
            _ => Err(format!("cannot descend into {seg:?}: not an object")),
        }
    }
    let last = segs[segs.len() - 1].clone();
    // Passthrough whole-object overlay (single segment): absent subtrees of
    // the existing value survive; present keys replace wholesale.
    let mut value = value;
    if create && segs.len() == 1 {
        if let (Some(Value::Object(existing)), Value::Object(incoming)) =
            (m.get(&last).cloned(), value.clone())
        {
            let mut merged = existing;
            for (k, v) in incoming {
                merged.insert(k, v);
            }
            value = Value::Object(merged);
        }
    }
    let parent = descend(m, segs, 0, create)?;
    if !create && !parent.contains_key(&last) {
        return Err(format!("unknown setting {:?}", segs.join(".")));
    }
    parent.insert(last, value);
    Ok(())
}

fn deep_merge(default: &Value, raw: &Value, path: &[String]) -> Value {
    match (default, raw) {
        (Value::Object(def_obj), Value::Object(raw_obj)) => {
            let mut out = def_obj.clone();
            for (k, v) in raw_obj {
                // Go: JSON null into a non-pointer field leaves the default;
                // controls.edgeGap is a pointer, so null reaches normalize.
                let is_edge_gap = path.len() == 1 && path[0] == "controls" && k == "edgeGap";
                if v.is_null() && !is_edge_gap {
                    continue;
                }
                let mut child_path = path.to_vec();
                child_path.push(k.clone());
                let merged = match out.get(k) {
                    Some(def_v) => deep_merge(def_v, v, &child_path),
                    None => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => raw.clone(),
    }
}

// --- normalize (the Go validator, on the tree) -------------------------------

fn kind_of(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_err(root: &str, path: &str, v: &Value, ty: &str) -> String {
    format!(
        "{root}: json: cannot unmarshal {} into Go struct field settings.{path} of type {ty}",
        kind_of(v)
    )
}

fn at<'a>(tree: &'a mut Map<String, Value>, path: &[&str]) -> Option<&'a mut Value> {
    fn go<'a>(cur: &'a mut Value, path: &[&str]) -> Option<&'a mut Value> {
        if path.is_empty() {
            return Some(cur);
        }
        match cur.as_object_mut() {
            Some(obj) => go(obj.get_mut(path[0])?, &path[1..]),
            None => None,
        }
    }
    go(tree.get_mut(path[0])?, &path[1..])
}

fn path_str(path: &[&str]) -> String {
    path.join(".")
}

fn expect_bool(tree: &mut Map<String, Value>, path: &[&str]) -> Result<bool, String> {
    let root = path[0];
    match at(tree, path) {
        Some(v @ Value::Bool(_)) => Ok(v.as_bool().unwrap()),
        Some(v) => Err(type_err(root, &path_str(path), v, "bool")),
        None => Err(type_err(root, &path_str(path), &Value::Null, "bool")),
    }
}

fn expect_string(tree: &mut Map<String, Value>, path: &[&str]) -> Result<String, String> {
    match at(tree, path) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(v) => Err(type_err(path[0], &path_str(path), v, "string")),
        None => Err(type_err(path[0], &path_str(path), &Value::Null, "string")),
    }
}

fn clamp_float(
    tree: &mut Map<String, Value>,
    path: &[&str],
    lo: f64,
    hi: f64,
) -> Result<(), String> {
    let root = path[0];
    let p = path_str(path);
    match at(tree, path) {
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(0.0).clamp(lo, hi);
            if let Some(slot) = at(tree, path) {
                *slot = json!(f);
            }
            Ok(())
        }
        Some(v) => Err(type_err(root, &p, v, "float64")),
        None => Err(type_err(root, &p, &Value::Null, "float64")),
    }
}

fn check_float_type(tree: &Map<String, Value>, path: &[&str]) -> Result<f64, String> {
    fn go<'a>(cur: &'a Value, path: &[&str]) -> Option<&'a Value> {
        if path.is_empty() {
            return Some(cur);
        }
        match cur.as_object() {
            Some(obj) => go(obj.get(path[0])?, &path[1..]),
            None => None,
        }
    }
    match go(&Value::Object(tree.clone()), path) {
        Some(Value::Number(n)) => Ok(n.as_f64().unwrap_or(0.0)),
        Some(v) => Err(type_err(path[0], &path_str(path), v, "float64")),
        None => Err(type_err(path[0], &path_str(path), &Value::Null, "float64")),
    }
}

fn float_at(tree: &Map<String, Value>, path: &[&str]) -> f64 {
    check_float_type(tree, path).unwrap_or(0.0)
}

fn range_int(
    tree: &mut Map<String, Value>,
    path: &[&str],
    lo: i64,
    hi: i64,
    strict: bool,
) -> Result<i64, String> {
    let root = path[0];
    let p = path_str(path);
    let value = match at(tree, path) {
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) => i,
            None => match n.as_f64() {
                Some(f) if f.fract() == 0.0 && f >= i64::MIN as f64 && f <= i64::MAX as f64 => {
                    f as i64
                }
                _ => return Err(type_err(root, &p, &Value::Number(n.clone()), "int")),
            },
        },
        Some(v) => return Err(type_err(root, &p, v, "int")),
        None => return Err(type_err(root, &p, &Value::Null, "int")),
    };
    if value >= lo && value <= hi {
        return Ok(value);
    }
    if strict {
        return Err(format!("{p}: {value} is out of range [{lo}, {hi}]"));
    }
    let clamped = value.clamp(lo, hi);
    if let Some(slot) = at(tree, path) {
        *slot = json!(clamped);
    }
    Ok(clamped)
}

fn enum_check(tree: &mut Map<String, Value>, path: &[&str], set: &[&str]) -> Result<(), String> {
    let val = expect_string(tree, path)?;
    if set.iter().any(|s| *s == val) {
        Ok(())
    } else {
        Err(format!(
            "{}: {:?} is not one of {}",
            path_str(path),
            val,
            set.join(", ")
        ))
    }
}

fn widget_list_check(
    tree: &mut Map<String, Value>,
    path: &[&str],
    set: &[&str],
) -> Result<(), String> {
    let root = path[0];
    let items = match at(tree, path) {
        Some(Value::Array(a)) => a.clone(),
        Some(v) => return Err(type_err(root, &path_str(path), v, "[]string")),
        None => return Err(type_err(root, &path_str(path), &Value::Null, "[]string")),
    };
    for (i, item) in items.iter().enumerate() {
        match item.as_str() {
            Some(s) => {
                if !set.contains(&s) {
                    return Err(format!(
                        "{}[{}]: {:?} is not one of {}",
                        path_str(path),
                        i,
                        s,
                        set.join(", ")
                    ));
                }
            }
            None => return Err(type_err(root, &path_str(path), item, "string")),
        }
    }
    Ok(())
}

fn prune_keys(obj: &mut Map<String, Value>, allowed: &[&str]) {
    obj.retain(|k, _| allowed.iter().any(|a| *a == k));
}

fn obj_at<'a>(
    tree: &'a mut Map<String, Value>,
    path: &[&str],
) -> Result<&'a mut Map<String, Value>, String> {
    match at(tree, path) {
        Some(Value::Object(o)) => Ok(o),
        Some(v) => Err(type_err(path[0], &path_str(path), v, "object")),
        None => Err(type_err(path[0], &path_str(path), &Value::Null, "object")),
    }
}

fn normalize_menu_widget(w: &mut Value, path: &str, strict: bool) -> Result<(), String> {
    let obj = match w.as_object_mut() {
        Some(o) => o,
        None => {
            return Err(format!(
                "{path}: json: cannot unmarshal {} into Go struct field settings.{path} of type main.menuWidget",
                kind_of(w)
            ))
        }
    };
    let ty = obj
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if !MENU_WIDGET_VALUES.iter().any(|x| *x == ty) {
        return Err(format!(
            "{path}.type: {:?} is not one of {}",
            ty,
            MENU_WIDGET_VALUES.join(", ")
        ));
    }
    // Canonicalise: a variant carries only its own fields. Pointer fields
    // (size/spacing/minimum_width/orientation) default when absent or null,
    // range-checked like Go's *int fields.
    let int_field = |obj: &mut Map<String, Value>,
                     key: &str,
                     default: i64,
                     lo: i64,
                     hi: i64|
     -> Result<(), String> {
        let raw = obj.get(key).cloned();
        let value = match raw {
            Some(Value::Number(n)) => match n.as_i64() {
                Some(i) => i,
                None => match n.as_f64() {
                    Some(f) if f.fract() == 0.0 => f as i64,
                    _ => {
                        return Err(format!(
                            "{path}.{key}: json: cannot unmarshal number into Go struct field settings.{path}.{key} of type int"
                        ))
                    }
                },
            },
            Some(Value::Null) | None => default,
            Some(other) => {
                return Err(format!(
                    "{path}.{key}: json: cannot unmarshal {} into Go struct field settings.{path}.{key} of type int",
                    kind_of(&other)
                ))
            }
        };
        if !(lo..=hi).contains(&value) {
            if strict {
                return Err(format!(
                    "{path}.{key}: {value} is out of range [{lo}, {hi}]"
                ));
            }
            obj.insert(key.to_string(), json!(value.clamp(lo, hi)));
            return Ok(());
        }
        obj.insert(key.to_string(), json!(value));
        Ok(())
    };
    match ty.as_str() {
        "Spacer" => {
            int_field(obj, "size", 16, 0, 500)?;
            for k in [
                "spacing",
                "minimum_width",
                "orientation",
                "widgets",
                "actions",
            ] {
                obj.remove(k);
            }
        }
        "Container" => {
            int_field(obj, "spacing", 0, 0, 100)?;
            int_field(obj, "minimum_width", 0, 0, 2000)?;
            let orient = match obj.get("orientation").cloned() {
                Some(Value::String(s)) => s,
                Some(Value::Null) | None => "Horizontal".to_string(),
                Some(other) => {
                    return Err(format!(
                        "{path}.orientation: json: cannot unmarshal {} into Go struct field settings.{path}.orientation of type string",
                        kind_of(&other)
                    ))
                }
            };
            if !ORIENTATION_VALUES.iter().any(|x| *x == orient) {
                return Err(format!(
                    "{path}.orientation: {:?} is not one of {}",
                    orient,
                    ORIENTATION_VALUES.join(", ")
                ));
            }
            obj.insert("orientation".to_string(), json!(orient));
            if let Some(Value::Array(widgets)) = obj.get_mut("widgets") {
                let mut i = 0;
                while i < widgets.len() {
                    let child_path = format!("{path}.widgets[{i}]");
                    normalize_menu_widget(&mut widgets[i], &child_path, strict)?;
                    i += 1;
                }
                if widgets.is_empty() {
                    obj.remove("widgets");
                }
            } else if obj.contains_key("widgets") {
                let v = obj.remove("widgets").unwrap();
                if !v.is_null() {
                    return Err(format!(
                        "{path}.widgets: json: cannot unmarshal {} into Go struct field settings.{path}.widgets of type []main.menuWidget",
                        kind_of(&v)
                    ));
                }
            }
            obj.remove("size");
            obj.remove("actions");
        }
        "QuickActions" => {
            if let Some(Value::Array(actions)) = obj.get("actions").cloned() {
                for (i, a) in actions.iter().enumerate() {
                    match a.as_str() {
                        Some(s) if QUICK_ACTION_VALUES.contains(&s) => {}
                        Some(s) => {
                            return Err(format!(
                                "{path}.actions[{i}]: {:?} is not one of {}",
                                s,
                                QUICK_ACTION_VALUES.join(", ")
                            ))
                        }
                        None => {
                            return Err(format!(
                                "{path}.actions[{i}]: json: cannot unmarshal {} into Go struct field settings.{path}.actions[{i}] of type string",
                                kind_of(a)
                            ))
                        }
                    }
                }
                if actions.is_empty() {
                    obj.remove("actions");
                }
            } else if obj.contains_key("actions") {
                let v = obj.remove("actions").unwrap();
                if !v.is_null() {
                    return Err(format!(
                        "{path}.actions: json: cannot unmarshal {} into Go struct field settings.{path}.actions of type []string",
                        kind_of(&v)
                    ));
                }
            }
            for k in ["size", "spacing", "minimum_width", "orientation", "widgets"] {
                obj.remove(k);
            }
        }
        _ => {
            for k in [
                "size",
                "spacing",
                "minimum_width",
                "orientation",
                "widgets",
                "actions",
            ] {
                obj.remove(k);
            }
        }
    }
    Ok(())
}

fn normalize_menu(
    tree: &mut Map<String, Value>,
    path: &[&str],
    strict: bool,
) -> Result<(), String> {
    {
        let o = obj_at(tree, path)?;
        prune_keys(o, &["position", "minimum_width", "widgets"]);
    }
    enum_check(tree, &[path[0], path[1], "position"], POSITION_VALUES)?;
    range_int(tree, &[path[0], path[1], "minimum_width"], 0, 10000, strict)?;
    let widgets = match at(tree, &[path[0], path[1], "widgets"]) {
        Some(Value::Array(a)) => std::mem::take(a),
        Some(v) => {
            return Err(type_err(
                path[0],
                &format!("{}.widgets", path_str(&[path[0], path[1]])),
                v,
                "[]main.menuWidget",
            ))
        }
        None => Vec::new(),
    };
    let mut normalized: Vec<Value> = Vec::with_capacity(widgets.len());
    for (i, mut w) in widgets.into_iter().enumerate() {
        normalize_menu_widget(
            &mut w,
            &format!("{}.widgets[{i}]", path_str(&[path[0], path[1]])),
            strict,
        )?;
        normalized.push(w);
    }
    if let Some(slot) = at(tree, &[path[0], path[1], "widgets"]) {
        *slot = Value::Array(normalized);
    }
    Ok(())
}

/// normalize_settings validates/clamps the merged contract tree in place.
/// strict=true is a patch; strict=false is a file load (ranges clamp,
/// retired theme/controls position coerce, sound files clear).
pub(crate) fn normalize_settings(
    tree: &mut Map<String, Value>,
    strict: bool,
) -> Result<(), String> {
    // Root shapes first (Go unmarshal would fail here).
    for key in [
        "general",
        "theme",
        "bars",
        "menus",
        "notifications",
        "controls",
        "batteryAlerts",
        "sounds",
        "audio",
    ] {
        match tree.get(key) {
            Some(Value::Object(_)) => {}
            Some(v) => return Err(type_err(key, key, v, "object")),
            None => return Err(type_err(key, key, &Value::Null, "object")),
        }
    }
    expect_bool(tree, &["deckFrostEnabled"])?;
    clamp_float(tree, &["deckFrost"], 0.0, 1.0)?;
    expect_bool(tree, &["showJapaneseGloss"])?;

    // general
    {
        let o = obj_at(tree, &["general"])?;
        prune_keys(
            o,
            &[
                "clock_format_24_h",
                "weather_location_query",
                "temperature_unit",
            ],
        );
        let q = obj_at(tree, &["general", "weather_location_query"])?;
        prune_keys(q, &["type", "lat", "lon", "name", "country"]);
    }
    expect_bool(tree, &["general", "clock_format_24_h"])?;
    enum_check(tree, &["general", "temperature_unit"], TEMP_UNIT_VALUES)?;
    enum_check(
        tree,
        &["general", "weather_location_query", "type"],
        LOC_QUERY_TYPE_VALUES,
    )?;
    check_float_type(tree, &["general", "weather_location_query", "lat"])?;
    check_float_type(tree, &["general", "weather_location_query", "lon"])?;
    expect_string(tree, &["general", "weather_location_query", "name"])?;
    expect_string(tree, &["general", "weather_location_query", "country"])?;

    // theme
    {
        let o = obj_at(tree, &["theme"])?;
        prune_keys(o, &["theme", "matugen", "attributes", "motion", "effects"]);
        let m = obj_at(tree, &["theme", "matugen"])?;
        prune_keys(m, &["preference", "scheme_type", "mode", "contrast"]);
        let a = obj_at(tree, &["theme", "attributes"])?;
        prune_keys(a, &["font", "sizing", "window_opacity"]);
        let f = obj_at(tree, &["theme", "attributes", "font"])?;
        prune_keys(f, &["primary", "secondary", "tertiary"]);
        let s = obj_at(tree, &["theme", "attributes", "sizing"])?;
        prune_keys(s, &["radius_widget", "radius_window", "border_width"]);
        let mo = obj_at(tree, &["theme", "motion"])?;
        prune_keys(mo, &["scale", "reduce"]);
        let ef = obj_at(tree, &["theme", "effects"])?;
        prune_keys(ef, &["glass", "shadows"]);
    }
    let theme_val = expect_string(tree, &["theme", "theme"])?;
    if theme_val.is_empty() {
        return Err("theme.theme: must not be empty".to_string());
    }
    {
        let set = crate::theming::usertheme::effective_theme_theme_values();
        if !set.contains(&theme_val) {
            if strict {
                return Err(format!(
                    "theme.theme: {:?} is not one of {}",
                    theme_val,
                    set.join(", ")
                ));
            }
            if let Some(slot) = at(tree, &["theme", "theme"]) {
                *slot = json!("Wallpaper");
            }
        }
    }
    enum_check(
        tree,
        &["theme", "matugen", "preference"],
        MATUGEN_PREF_VALUES,
    )?;
    enum_check(
        tree,
        &["theme", "matugen", "scheme_type"],
        MATUGEN_TYPE_VALUES,
    )?;
    enum_check(tree, &["theme", "matugen", "mode"], MATUGEN_MODE_VALUES)?;
    clamp_float(tree, &["theme", "matugen", "contrast"], -1.0, 1.0)?;
    range_int(
        tree,
        &["theme", "attributes", "sizing", "radius_widget"],
        0,
        1000,
        strict,
    )?;
    range_int(
        tree,
        &["theme", "attributes", "sizing", "radius_window"],
        0,
        1000,
        strict,
    )?;
    range_int(
        tree,
        &["theme", "attributes", "sizing", "border_width"],
        0,
        20,
        strict,
    )?;
    clamp_float(tree, &["theme", "attributes", "window_opacity"], 0.0, 1.0)?;
    clamp_float(tree, &["theme", "motion", "scale"], 0.25, 3.0)?;
    expect_bool(tree, &["theme", "motion", "reduce"])?;
    expect_bool(tree, &["theme", "effects", "glass"])?;
    expect_bool(tree, &["theme", "effects", "shadows"])?;
    for f in ["primary", "secondary", "tertiary"] {
        expect_string(tree, &["theme", "attributes", "font", f])?;
    }

    // bars
    {
        let o = obj_at(tree, &["bars"])?;
        prune_keys(
            o,
            &[
                "frame",
                "widgets",
                "top_bar",
                "bottom_bar",
                "left_bar",
                "right_bar",
            ],
        );
        let fr = obj_at(tree, &["bars", "frame"])?;
        prune_keys(fr, &["monitor_filter"]);
        let w = obj_at(tree, &["bars", "widgets"])?;
        prune_keys(w, &["quick_settings"]);
        let qs = obj_at(tree, &["bars", "widgets", "quick_settings"])?;
        prune_keys(qs, &["icon"]);
        for bar in ["top_bar", "bottom_bar"] {
            let b = obj_at(tree, &["bars", bar])?;
            prune_keys(
                b,
                &[
                    "minimum_height",
                    "reveal_by_default",
                    "left_widgets",
                    "center_widgets",
                    "right_widgets",
                ],
            );
        }
        for bar in ["left_bar", "right_bar"] {
            let b = obj_at(tree, &["bars", bar])?;
            prune_keys(
                b,
                &[
                    "minimum_width",
                    "reveal_by_default",
                    "top_widgets",
                    "center_widgets",
                    "bottom_widgets",
                ],
            );
        }
    }
    enum_check(
        tree,
        &["bars", "widgets", "quick_settings", "icon"],
        QUICK_SETTINGS_ICON_VALS,
    )?;
    // monitor_filter is []string with no value validation in Go.
    match at(tree, &["bars", "frame", "monitor_filter"]) {
        Some(Value::Array(a)) => {
            for item in a.iter() {
                if !item.is_string() {
                    return Err(type_err(
                        "bars",
                        "bars.frame.monitor_filter",
                        item,
                        "string",
                    ));
                }
            }
        }
        Some(v) => return Err(type_err("bars", "bars.frame.monitor_filter", v, "[]string")),
        None => {
            return Err(type_err(
                "bars",
                "bars.frame.monitor_filter",
                &Value::Null,
                "[]string",
            ))
        }
    }
    for bar in ["top_bar", "bottom_bar"] {
        range_int(tree, &["bars", bar, "minimum_height"], 0, 500, strict)?;
        expect_bool(tree, &["bars", bar, "reveal_by_default"])?;
        for list in ["left_widgets", "center_widgets", "right_widgets"] {
            widget_list_check(tree, &["bars", bar, list], BAR_WIDGET_VALUES)?;
        }
        let _ = float_at(tree, &["bars", bar, "minimum_height"]); // type already checked
    }
    for bar in ["left_bar", "right_bar"] {
        range_int(tree, &["bars", bar, "minimum_width"], 0, 500, strict)?;
        expect_bool(tree, &["bars", bar, "reveal_by_default"])?;
        for list in ["top_widgets", "center_widgets", "bottom_widgets"] {
            widget_list_check(tree, &["bars", bar, list], BAR_WIDGET_VALUES)?;
        }
    }

    // menus
    {
        let o = obj_at(tree, &["menus"])?;
        prune_keys(
            o,
            &[
                "clock_menu",
                "clipboard_menu",
                "quick_settings_menu",
                "notification_menu",
                "left_menu_expansion_type",
                "right_menu_expansion_type",
            ],
        );
    }
    for menu in [
        "clock_menu",
        "clipboard_menu",
        "quick_settings_menu",
        "notification_menu",
    ] {
        normalize_menu(tree, &["menus", menu], strict)?;
    }
    enum_check(
        tree,
        &["menus", "left_menu_expansion_type"],
        MENU_EXPANSION_VALUES,
    )?;
    enum_check(
        tree,
        &["menus", "right_menu_expansion_type"],
        MENU_EXPANSION_VALUES,
    )?;

    // notifications
    {
        let o = obj_at(tree, &["notifications"])?;
        prune_keys(
            o,
            &[
                "notification_position",
                "popup_window_margins",
                "show_images",
            ],
        );
    }
    enum_check(
        tree,
        &["notifications", "notification_position"],
        NOTIFICATION_POS_VALUES,
    )?;
    range_int(
        tree,
        &["notifications", "popup_window_margins"],
        0,
        1000,
        strict,
    )?;
    expect_bool(tree, &["notifications", "show_images"])?;

    // controls
    {
        let o = obj_at(tree, &["controls"])?;
        prune_keys(o, &["position", "edgeGap", "sections", "hidden"]);
    }
    {
        let pos = expect_string(tree, &["controls", "position"])?;
        if !CONTROL_POSITION_VALUES.iter().any(|x| *x == pos) {
            if strict {
                return Err(format!(
                    "controls.position: {:?} is not one of {}",
                    pos,
                    CONTROL_POSITION_VALUES.join(", ")
                ));
            }
            if let Some(slot) = at(tree, &["controls", "position"]) {
                *slot = json!("top-right");
            }
        }
    }
    // edgeGap: *int — null/missing is the strict error; lenient defaults 12.
    {
        let raw = at(tree, &["controls", "edgeGap"]).cloned();
        match raw {
            Some(Value::Number(n)) => match n.as_i64() {
                Some(_) => {
                    range_int(tree, &["controls", "edgeGap"], 0, 96, strict)?;
                }
                None => match n.as_f64() {
                    Some(f) if f.fract() == 0.0 => {
                        range_int(tree, &["controls", "edgeGap"], 0, 96, strict)?;
                    }
                    _ => {
                        return Err(type_err(
                            "controls",
                            "controls.edgeGap",
                            &Value::Number(n),
                            "int",
                        ))
                    }
                },
            },
            Some(Value::Null) | None => {
                if strict {
                    return Err("controls.edgeGap: must be an integer".to_string());
                }
                if let Some(slot) = at(tree, &["controls", "edgeGap"]) {
                    *slot = json!(12);
                } else if let Some(o) = at(tree, &["controls"]) {
                    if let Some(obj) = o.as_object_mut() {
                        obj.insert("edgeGap".to_string(), json!(12));
                    }
                }
            }
            Some(other) => return Err(type_err("controls", "controls.edgeGap", &other, "int")),
        }
    }
    // sections: keep first occurrence of each known id, append missing defaults.
    {
        let sections_raw = match at(tree, &["controls", "sections"]) {
            Some(Value::Array(a)) => a.clone(),
            Some(v) => {
                return Err(type_err(
                    "controls",
                    "controls.sections",
                    v,
                    "[]main.controlsSection",
                ))
            }
            None => Vec::new(),
        };
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for sec in &sections_raw {
            let obj = match sec.as_object() {
                Some(o) => o,
                None => {
                    return Err(type_err(
                        "controls",
                        "controls.sections",
                        sec,
                        "main.controlsSection",
                    ))
                }
            };
            let id = match obj.get("id") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => {
                    return Err(type_err(
                        "controls",
                        "controls.sections.id",
                        other,
                        "string",
                    ))
                }
            };
            let visible = match obj.get("visible") {
                Some(Value::Bool(b)) => *b,
                Some(Value::Null) | None => false,
                Some(other) => {
                    return Err(type_err(
                        "controls",
                        "controls.sections.visible",
                        other,
                        "bool",
                    ))
                }
            };
            if !CONTROL_SECTION_IDS.iter().any(|x| *x == id) || !seen.insert(id.clone()) {
                continue;
            }
            out.push(json!({ "id": id, "visible": visible }));
        }
        for def in default_settings_map()["controls"]["sections"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let id = def["id"].as_str().unwrap_or("").to_string();
            if seen.insert(id) {
                out.push(def);
            }
        }
        if let Some(slot) = at(tree, &["controls", "sections"]) {
            *slot = Value::Array(out);
        }
    }
    // hidden: keep known, deduped.
    {
        let hidden_raw = match at(tree, &["controls", "hidden"]) {
            Some(Value::Array(a)) => a.clone(),
            Some(v) => return Err(type_err("controls", "controls.hidden", v, "[]string")),
            None => Vec::new(),
        };
        let mut out: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for item in &hidden_raw {
            match item.as_str() {
                Some(s) => {
                    if CONTROL_ELEMENT_IDS.contains(&s) && seen.insert(s.to_string()) {
                        out.push(json!(s));
                    }
                }
                None => return Err(type_err("controls", "controls.hidden", item, "string")),
            }
        }
        if let Some(slot) = at(tree, &["controls", "hidden"]) {
            *slot = Value::Array(out);
        }
    }

    // batteryAlerts
    {
        let o = obj_at(tree, &["batteryAlerts"])?;
        prune_keys(
            o,
            &[
                "warningEnabled",
                "criticalEnabled",
                "enabled",
                "warningPercent",
                "criticalPercent",
            ],
        );
    }
    expect_bool(tree, &["batteryAlerts", "warningEnabled"])?;
    expect_bool(tree, &["batteryAlerts", "criticalEnabled"])?;
    expect_bool(tree, &["batteryAlerts", "enabled"])?;
    let warning = range_int(tree, &["batteryAlerts", "warningPercent"], 5, 50, strict)?;
    let critical = range_int(tree, &["batteryAlerts", "criticalPercent"], 1, 49, strict)?;
    if critical >= warning {
        if strict {
            return Err("batteryAlerts.criticalPercent: must be below warningPercent".to_string());
        }
        if let Some(slot) = at(tree, &["batteryAlerts", "criticalPercent"]) {
            *slot = json!(warning - 1);
        }
    }

    // sounds
    {
        let o = obj_at(tree, &["sounds"])?;
        prune_keys(o, &["enabled", "volume", "events"]);
        let ev = obj_at(tree, &["sounds", "events"])?;
        prune_keys(ev, SOUND_NAMES);
    }
    expect_bool(tree, &["sounds", "enabled"])?;
    range_int(tree, &["sounds", "volume"], 0, 100, strict)?;

    // audio: an open namespace — volumeStep is typed and validated,
    // every other key (boost) is kept as written, never pruned.
    range_int(tree, &["audio", "volumeStep"], 1, 20, strict)?;
    for name in SOUND_NAMES {
        let cue = obj_at(tree, &["sounds", "events", name])?;
        prune_keys(cue, &["enabled", "file"]);
        expect_bool(tree, &["sounds", "events", name, "enabled"])?;
        let file = expect_string(tree, &["sounds", "events", name, "file"])?;
        let trimmed = file
            .trim()
            .strip_prefix("file://")
            .unwrap_or(file.trim())
            .to_string();
        if let Some(slot) = at(tree, &["sounds", "events", name, "file"]) {
            *slot = json!(trimmed.clone());
        }
        if trimmed.is_empty() {
            continue;
        }
        let bad = if !Path::new(&trimmed).is_absolute() {
            Some("must be an absolute path".to_string())
        } else {
            let ext = Path::new(&trimmed)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            if SOUND_FILE_EXTS.iter().any(|x| *x == ext) {
                None
            } else {
                Some(format!("must be one of {}", SOUND_FILE_EXTS.join(", ")))
            }
        };
        if let Some(bad) = bad {
            if strict {
                return Err(format!("sounds.events.{name}.file: {bad}"));
            }
            if let Some(slot) = at(tree, &["sounds", "events", name, "file"]) {
                *slot = json!("");
            }
        }
    }
    Ok(())
}

/// build_settings merges raw's contract keys over the shipped defaults and
/// normalizes, returning the contract subtree map (schema keys only).
pub(crate) fn build_settings(
    raw: &Map<String, Value>,
    strict: bool,
) -> Result<Map<String, Value>, String> {
    let defaults = default_settings_map();
    let mut merged: Map<String, Value> = Map::new();
    for key in CONTRACT_KEYS {
        let def_v = defaults.get(*key).cloned().unwrap_or(Value::Null);
        let value = match raw.get(*key) {
            Some(raw_v) => deep_merge(&def_v, raw_v, &[(*key).to_string()]),
            None => def_v,
        };
        merged.insert(key.to_string(), value);
    }
    normalize_settings(&mut merged, strict)?;
    Ok(merged)
}

fn write_contract(full: &mut Map<String, Value>, contract: &Map<String, Value>) {
    for k in CONTRACT_KEYS {
        if let Some(v) = contract.get(*k) {
            // Open namespaces merge the typed view onto the stored
            // object, so keys no schema models (audio.boost) survive
            // a typed write.
            if OPEN_CONTRACT_KEYS.contains(k) {
                if let (Some(Value::Object(cur)), Value::Object(typed)) = (full.get(*k), v) {
                    let mut merged = cur.clone();
                    for (kk, vv) in typed {
                        merged.insert(kk.clone(), vv.clone());
                    }
                    full.insert(k.to_string(), Value::Object(merged));
                    continue;
                }
            }
            full.insert(k.to_string(), v.clone());
        }
    }
}

fn resolve_theme_palette(full: &mut Map<String, Value>) {
    let theme_name = full
        .get("theme")
        .and_then(|t| t.get("theme"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    crate::theming::matugen_svc::sync_follow_wallpaper(&theme_name);
    match crate::theming::usertheme::lookup_theme_palette(&theme_name) {
        Some(pal) => {
            let mut obj = Map::new();
            for (k, v) in pal {
                obj.insert(k, Value::String(v));
            }
            full.insert("themePalette".to_string(), Value::Object(obj));
        }
        None => {
            full.remove("themePalette");
        }
    }
}

// --- file lock (flock via FFI; no libc crate in deps) ------------------------

mod ffi {
    // SAFETY of the declarations themselves is the caller's; signatures match
    // the Linux libc ABI (flock takes int fd + int op).
    #[allow(non_camel_case_types)]
    pub type c_int = i32;
    extern "C" {
        pub fn flock(fd: c_int, operation: c_int) -> c_int;
    }
}

const LOCK_EX: i32 = 2;
const LOCK_UN: i32 = 8;

struct FileLock(File);

impl FileLock {
    fn acquire(path: &Path) -> Result<FileLock, String> {
        if path.as_os_str().is_empty() {
            return Err("no config path".to_string());
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let mut lock_path = path.as_os_str().to_os_string();
        lock_path.push(".lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| e.to_string())?;
        use std::os::unix::io::AsRawFd;
        let rc = unsafe { ffi::flock(file.as_raw_fd(), LOCK_EX) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(FileLock(file))
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe {
            ffi::flock(self.0.as_raw_fd(), LOCK_UN);
        }
    }
}

fn persist(path: &Path, full: &Map<String, Value>) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("no config path".to_string());
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let mut bytes = serde_json::to_string_pretty(full).map_err(|e| e.to_string())?;
    bytes.push('\n');
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o644)
            .open(&tmp_path)
            .map_err(|e| e.to_string())?;
        use std::io::Write;
        f.write_all(bytes.as_bytes()).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

fn load_patch_base(
    path: &Path,
    fallback: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut raw = fallback.clone();
            let contract = build_settings(&raw, false)?;
            write_contract(&mut raw, &contract);
            resolve_theme_palette(&mut raw);
            Ok(raw)
        }
        Err(e) => Err(e.to_string()),
        Ok(b) => {
            let value: Value =
                serde_json::from_slice(&b).map_err(|e| format!("parse settings: {e}"))?;
            let mut raw = match value.as_object() {
                Some(o) => o.clone(),
                None => return Err("parse settings: root must be an object".to_string()),
            };
            let contract =
                build_settings(&raw, false).map_err(|e| format!("validate settings: {e}"))?;
            write_contract(&mut raw, &contract);
            resolve_theme_palette(&mut raw);
            Ok(raw)
        }
    }
}

fn load_settings_file(path: &Path) -> Map<String, Value> {
    let defaults = default_settings_map();
    let mut bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return defaults,
    };
    let parse = |b: &[u8]| -> Option<Map<String, Value>> {
        let v: Value = serde_json::from_slice(b).ok()?;
        v.as_object().cloned()
    };
    let mut parsed = parse(&bytes);
    for _ in 0..3 {
        if parsed.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        if let Ok(b2) = std::fs::read(path) {
            bytes = b2;
            parsed = parse(&bytes);
        }
    }
    let mut raw = match parsed {
        Some(r) => r,
        None => {
            if !bytes.is_empty() {
                let mut corrupt = path.as_os_str().to_os_string();
                corrupt.push(".corrupt");
                let _ = std::fs::write(PathBuf::from(corrupt), &bytes);
            }
            return defaults;
        }
    };
    let contract = build_settings(&raw, false).unwrap_or_else(|_| {
        // Schema reset to defaults; passthrough keys stay (load is lenient
        // about everything except what normalize already coerced/clamped).
        let d = default_settings_map();
        let mut only: Map<String, Value> = Map::new();
        for k in CONTRACT_KEYS {
            if let Some(v) = d.get(*k) {
                only.insert(k.to_string(), v.clone());
            }
        }
        only
    });
    write_contract(&mut raw, &contract);
    resolve_theme_palette(&mut raw);
    raw
}

// --- the store ---------------------------------------------------------------

#[derive(Clone, Default)]
pub(crate) struct Gating {
    pub caps: Map<String, Value>,
    pub dead_keys: Vec<String>,
    pub window_rule_actions: Vec<String>,
}

/// (len, mtime sec, mtime nsec, inode) of the store file as last
/// loaded by us (patch persist or reload). The patch fast path may
/// only reuse the in-memory raw map when the file still matches it.
type MetaSig = (u64, i64, i64, u64);

fn file_meta(path: &Path) -> Option<MetaSig> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.mtime(), meta.mtime_nsec(), meta.ino()))
}

struct Inner {
    raw: Map<String, Value>,
    gating: Option<Gating>,
    on_change: Option<OnChange>,
    last_meta: Option<MetaSig>,
}

pub(crate) struct SettingsStore {
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl SettingsStore {
    pub(crate) fn new(path: &Path) -> SettingsStore {
        let raw = load_settings_file(path);
        SettingsStore {
            path: path.to_path_buf(),
            inner: Mutex::new(Inner {
                raw,
                gating: None,
                on_change: None,
                // Established by the first patch persist / reload; until
                // then every patch takes the full load_patch_base path.
                last_meta: None,
            }),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_gating(&self, gating: Gating) {
        self.lock_inner().gating = Some(gating);
    }

    pub(crate) fn set_on_change(&self, cb: OnChange) {
        self.lock_inner().on_change = Some(cb);
    }

    fn frame_of(inner: &Inner) -> Vec<u8> {
        match &inner.gating {
            None => serde_json::to_vec(&inner.raw).unwrap_or_default(),
            Some(g) => {
                let mut out = inner.raw.clone();
                out.insert("caps".to_string(), Value::Object(g.caps.clone()));
                out.insert(
                    "deadKeys".to_string(),
                    Value::Array(g.dead_keys.iter().map(|s| json!(s)).collect()),
                );
                out.insert(
                    "windowRuleActions".to_string(),
                    Value::Array(g.window_rule_actions.iter().map(|s| json!(s)).collect()),
                );
                serde_json::to_vec(&Value::Object(out)).unwrap_or_default()
            }
        }
    }

    pub(crate) fn frame(&self) -> Vec<u8> {
        let inner = self.lock_inner();
        Self::frame_of(&inner)
    }

    #[allow(dead_code)]
    pub(crate) fn frame_value(&self) -> Value {
        serde_json::from_slice(&self.frame()).unwrap_or(Value::Null)
    }

    pub(crate) fn raw_snapshot(&self) -> Map<String, Value> {
        self.lock_inner().raw.clone()
    }

    pub(crate) fn theme_name(&self) -> String {
        let inner = self.lock_inner();
        inner
            .raw
            .get("theme")
            .and_then(|t| t.get("theme"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    }

    pub(crate) fn bool_at(&self, path: &str) -> bool {
        // Walk the tree by reference: one bool lookup must not clone
        // the whole raw map (the old implementation did).
        let inner = self.lock_inner();
        let mut segs = path.split('.');
        let Some(first) = segs.next() else {
            return false;
        };
        let Some(mut cur) = inner.raw.get(first) else {
            return false;
        };
        for seg in segs {
            let Some(next) = cur.as_object().and_then(|o| o.get(seg)) else {
                return false;
            };
            cur = next;
        }
        matches!(cur, Value::Bool(true))
    }

    fn notify(&self, frame: Vec<u8>) {
        let cb = self.lock_inner().on_change.clone();
        if let Some(cb) = cb {
            cb(frame);
        }
    }

    pub(crate) fn patch(&self, path: &str, value: Option<Value>) -> Result<(), String> {
        let segs = split_path(path)?;
        if let Some(msg) = retired_message(&segs[0]) {
            return Err(msg.to_string());
        }
        let value = value.ok_or_else(|| "missing value".to_string())?;
        let _file_lock = FileLock::acquire(&self.path)?;
        let mut inner = self.lock_inner();
        // Fast path: the file is byte-identical (by metadata) to the
        // one our last persist/reload loaded, so the in-memory raw map
        // already is the validated base — skip the read+parse+validate
        // round trip. Any external rewrite that changes len/mtime/ino
        // (or a watcher reload, which refreshes last_meta) misses this
        // and takes the full load below.
        let before = file_meta(&self.path);
        let mut full = if before.is_some() && before == inner.last_meta {
            inner.raw.clone()
        } else {
            load_patch_base(&self.path, &inner.raw)?
        };
        let contract = CONTRACT_KEYS.iter().any(|k| *k == segs[0]);
        let open = OPEN_CONTRACT_KEYS.contains(&segs[0].as_str());
        set_by_path(&mut full, &segs, value, !contract || open)?;
        if contract {
            let normalized = build_settings(&full, true)?;
            write_contract(&mut full, &normalized);
            resolve_theme_palette(&mut full);
        }
        persist(&self.path, &full)?;
        inner.raw = full;
        inner.last_meta = file_meta(&self.path);
        let frame = Self::frame_of(&inner);
        let cb = inner.on_change.clone();
        drop(inner);
        if let Some(cb) = cb {
            cb(frame);
        }
        Ok(())
    }

    pub(crate) fn reset(&self, path: &str) -> Result<(), String> {
        let segs = split_path(path)?;
        if !CONTRACT_KEYS.iter().any(|k| *k == segs[0]) {
            return Err(format!(
                "reset {path:?}: passthrough key has no shipped default; patch its value instead"
            ));
        }
        let defaults = default_settings_map();
        let value = get_by_path_value(&Value::Object(defaults), &segs)?.clone();
        self.patch(path, Some(value))
    }

    pub(crate) fn reload(&self) {
        // Capture metadata before the read so a concurrent external
        // rewrite cannot be claimed as the loaded state by last_meta.
        let meta_before = file_meta(&self.path);
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(_) => return,
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => return,
        };
        let mut raw = match value.as_object() {
            Some(o) => o.clone(),
            None => return,
        };
        let contract = match build_settings(&raw, false) {
            Ok(c) => c,
            Err(_) => return,
        };
        write_contract(&mut raw, &contract);
        resolve_theme_palette(&mut raw);
        let frame = {
            let mut inner = self.lock_inner();
            inner.raw = raw;
            inner.last_meta = meta_before;
            Self::frame_of(&inner)
        };
        self.notify(frame);
    }

    /// Watches the file for external edits: ancestor inotify with a
    /// 5 s content resync, falling back to the original 50 ms content
    /// poll whenever inotify cannot be established or fails (see
    /// settings_watch). Observable behaviour matches the old poll:
    /// rename-replace, missing parent and same-stat rewrites are all
    /// detected. Returns the watcher thread handle.
    pub(crate) fn start_watch(
        self: &Arc<Self>,
        quit: tokio::sync::watch::Receiver<bool>,
    ) -> std::thread::JoinHandle<()> {
        let store = Arc::clone(self);
        // Baseline captured synchronously here, before the thread
        // spawns — a write racing thread startup must not be absorbed.
        let initial_last = std::fs::read(&store.path).ok();
        std::thread::spawn(move || {
            crate::settings_watch::watch_settings(
                store.path.clone(),
                quit,
                crate::settings_watch::WatchConfig::PRODUCTION,
                crate::settings_watch::Inject::default(),
                Arc::new(Mutex::new(crate::settings_watch::WatchStats::default())),
                initial_last,
                move || store.reload(),
            );
        })
    }

    /// Palette-file watch: the current settings frame is
    /// republished whenever a palette file (`colors.json` /
    /// `theme.json`) changes content, for any writer — the daemon's
    /// own matugen paint, the hub backend's direct palette/theme
    /// writes, or an external edit. GPUI bar segments re-read the
    /// palette files on every settings frame, so the republish is
    /// the trigger QML gets from its `FileView { watchChanges }`
    /// (Scheme.qml). The frame bytes are unchanged, so the
    /// register on_change callback sees no theme/font signature
    /// change and the republish cannot loop into another publish
    /// cycle; the watcher itself only fires on a content change.
    ///
    /// The config uses a long poll slice: inotify events (ancestor
    /// watch, so atomic rename-replace is covered) wake the poll
    /// immediately, so the slice only bounds quit latency of these
    /// never-joined daemon-lifetime threads, keeping idle wakeups
    /// near zero. The 30 s resync read is the safety net for a
    /// missed event.
    pub(crate) fn start_palette_file_watch(
        self: &Arc<Self>,
        path: &Path,
        quit: tokio::sync::watch::Receiver<bool>,
    ) -> std::thread::JoinHandle<()> {
        self.start_palette_file_watch_with_config(
            path,
            quit,
            crate::settings_watch::WatchConfig {
                poll_slice: std::time::Duration::from_secs(5),
                resync: std::time::Duration::from_secs(30),
                retry: std::time::Duration::from_secs(5),
                fallback_poll: std::time::Duration::from_millis(500),
            },
        )
    }

    pub(crate) fn start_palette_file_watch_with_config(
        self: &Arc<Self>,
        path: &Path,
        quit: tokio::sync::watch::Receiver<bool>,
        config: crate::settings_watch::WatchConfig,
    ) -> std::thread::JoinHandle<()> {
        let store = Arc::clone(self);
        // Baseline captured synchronously here, before the thread
        // spawns — same race guard as start_watch.
        let initial_last = std::fs::read(path).ok();
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            crate::settings_watch::watch_settings(
                path,
                quit,
                config,
                crate::settings_watch::Inject::default(),
                Arc::new(Mutex::new(crate::settings_watch::WatchStats::default())),
                initial_last,
                move || {
                    let frame = store.frame();
                    store.notify(frame);
                },
            );
        })
    }
}

// --- provider gating (caps / deadKeys / windowRuleActions) -------------------

pub(crate) fn flatten_leaves(prefix: &str, obj: &Map<String, Value>, out: &mut HashSet<String>) {
    for (k, child) in obj {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match child.as_object() {
            Some(next) => flatten_leaves(&path, next, out),
            None => {
                out.insert(path);
            }
        }
    }
}

fn provider_leaf_keys(client: &redku_wm::Client) -> HashSet<String> {
    let mut out = HashSet::new();
    let bytes = match client.defaults() {
        Ok(b) => b,
        Err(_) => return out,
    };
    let value: Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return out,
    };
    if let Some(obj) = value.as_object() {
        flatten_leaves("", obj, &mut out);
    }
    out
}

fn probe_gating(daemon: &Daemon) -> Gating {
    // The daemon's cached wm probe (the Go d.wmc), so the frame's caps
    // match the wm topic's source.
    let caps_res = daemon.wmc.caps();
    let mut caps = Map::new();
    for cap in redku_wm_protocol::ALL_CAPABILITIES {
        let has = caps_res.as_ref().map(|c| c.has(cap)).unwrap_or(false);
        caps.insert(cap.to_string(), Value::Bool(has));
    }
    let active_name = caps_res
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_default();
    let window_rule_actions = caps_res
        .as_ref()
        .map(|c| c.window_rule_actions.clone())
        .unwrap_or_default();
    let mut owned: HashSet<String> = HashSet::new();
    let mut active: HashSet<String> = HashSet::new();
    for name in redku_wm::detect::providers() {
        let c = redku_wm::Client::open_named(name);
        if !c.available() {
            continue;
        }
        let leaves = provider_leaf_keys(&c);
        owned.extend(leaves.iter().cloned());
        if name == active_name {
            active = leaves;
        }
    }
    let mut dead: Vec<String> = owned.difference(&active).cloned().collect();
    dead.sort();
    Gating {
        caps,
        dead_keys: dead,
        window_rule_actions,
    }
}

// --- sounds (the settings-owned sound prefs; playback seams) -----------------

const SOUND_ASSETS: &[(&str, &[u8])] = &[
    (
        "notification",
        include_bytes!("../../../ryoku/shell/ipc/assets/notification.oga"),
    ),
    (
        "notification-critical",
        include_bytes!("../../../ryoku/shell/ipc/assets/notification-critical.oga"),
    ),
    (
        "power-plug",
        include_bytes!("../../../ryoku/shell/ipc/assets/power-plug.oga"),
    ),
    (
        "power-unplug",
        include_bytes!("../../../ryoku/shell/ipc/assets/power-unplug.oga"),
    ),
    (
        "battery-low",
        include_bytes!("../../../ryoku/shell/ipc/assets/battery-low.oga"),
    ),
    (
        "battery-full",
        include_bytes!("../../../ryoku/shell/ipc/assets/battery-full.oga"),
    ),
    (
        "device-added",
        include_bytes!("../../../ryoku/shell/ipc/assets/device-added.oga"),
    ),
    (
        "device-removed",
        include_bytes!("../../../ryoku/shell/ipc/assets/device-removed.oga"),
    ),
    (
        "shutter",
        include_bytes!("../../../ryoku/shell/ipc/assets/shutter.oga"),
    ),
    (
        "volume-change",
        include_bytes!("../../../ryoku/shell/ipc/assets/volume-change.oga"),
    ),
];

const SOUND_GAPS_MS: &[(&str, u64)] = &[
    ("notification", 400),
    ("notification-critical", 400),
    ("device-added", 1000),
    ("device-removed", 1000),
];

static SOUND_LAST: Mutex<Option<BTreeMap<String, std::time::Instant>>> = Mutex::new(None);

fn look_path(bin: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn sound_cache_dir() -> PathBuf {
    if let Ok(d) = std::env::var("XDG_CACHE_HOME") {
        if !d.is_empty() {
            return PathBuf::from(d).join("redku").join("sounds");
        }
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".cache")
        .join("redku")
        .join("sounds")
}

fn sound_file(name: &str) -> Option<PathBuf> {
    let data = SOUND_ASSETS.iter().find(|(n, _)| *n == name)?.1;
    let dir = sound_cache_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let dst = dir.join(format!("{name}.oga"));
    let stale = std::fs::metadata(&dst)
        .map(|m| m.len() != data.len() as u64)
        .unwrap_or(true);
    if stale {
        std::fs::write(&dst, data).ok()?;
    }
    Some(dst)
}

fn resolve_sound(name: &str, custom: &str) -> Option<PathBuf> {
    if !custom.is_empty() && Path::new(custom).is_file() {
        return Some(PathBuf::from(custom));
    }
    sound_file(name)
}

fn sound_player_argv(file: &Path, volume: i64) -> Option<Vec<String>> {
    if let Some(p) = look_path("pw-play") {
        return Some(vec![
            p.to_string_lossy().to_string(),
            format!("--volume={:.2}", volume as f64 / 100.0),
            file.to_string_lossy().to_string(),
        ]);
    }
    if let Some(p) = look_path("paplay") {
        return Some(vec![
            p.to_string_lossy().to_string(),
            format!("--volume={}", volume * 65536 / 100),
            file.to_string_lossy().to_string(),
        ]);
    }
    None
}

fn play_sound_file(name: &str, custom: &str, volume: i64) {
    let name = name.to_string();
    let custom = custom.to_string();
    std::thread::spawn(move || {
        if name == "volume-change" {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let Some(file) = resolve_sound(&name, &custom) else {
            return;
        };
        let Some(argv) = sound_player_argv(&file, volume) else {
            return;
        };
        let _ = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status();
    });
}

pub(crate) fn known_sound(name: &str) -> bool {
    SOUND_NAMES.contains(&name)
}

fn sounds_prefs(store: &SettingsStore) -> Value {
    let raw = store.raw_snapshot();
    let defaults = default_settings_map();
    let def_sounds = defaults.get("sounds").cloned().unwrap_or(Value::Null);
    match raw.get("sounds") {
        Some(s) => deep_merge(&def_sounds, s, &["sounds".to_string()]),
        None => def_sounds,
    }
}

fn play_sound(store: &SettingsStore, name: &str) {
    let prefs = sounds_prefs(store);
    let enabled = prefs
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let volume = prefs.get("volume").and_then(|v| v.as_i64()).unwrap_or(100);
    let ev = prefs.get("events").and_then(|e| e.get(name));
    let (ev_enabled, ev_file) = match ev {
        Some(e) => (
            e.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
            e.get("file")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        ),
        None => return,
    };
    if !enabled || !ev_enabled || volume == 0 {
        return;
    }
    if let Some((_, gap_ms)) = SOUND_GAPS_MS.iter().find(|(n, _)| *n == name) {
        let mut last = SOUND_LAST.lock().unwrap_or_else(|e| e.into_inner());
        let map = last.get_or_insert_with(BTreeMap::new);
        let now = std::time::Instant::now();
        if let Some(prev) = map.get(name) {
            if now.duration_since(*prev) < std::time::Duration::from_millis(*gap_ms) {
                return;
            }
        }
        map.insert(name.to_string(), now);
    }
    play_sound_file(name, &ev_file, volume);
}

// --- registration --------------------------------------------------------------

pub fn register(daemon: &Daemon) {
    let path = ryoku_config_dir().join("shell.json");
    let store = Arc::new(SettingsStore::new(&path));
    set_global_store(Arc::clone(&store));
    let topic = daemon.register_topic("settings");
    store.set_gating(probe_gating(daemon));
    // Dispatch hooks (dispatch.rs): barstyle/theme patch through the store.
    let hook_store = Arc::clone(&store);
    daemon.install_hooks(|hooks| {
        let patch_store = Arc::clone(&hook_store);
        hooks.settings_patch = Some(Arc::new(move |path: &str, value: Value| {
            patch_store.patch(path, Some(value))
        }));
        let name_store = Arc::clone(&hook_store);
        hooks.settings_theme_name = Some(Arc::new(move || name_store.theme_name()));
        let sound_store = Arc::clone(&hook_store);
        hooks.play_sound = Some(Arc::new(move |name: &str| play_sound(&sound_store, name)));
        hooks.known_sound = Some(Arc::new(|name: &str| known_sound(name)));
    });
    let frame0 = store.frame();
    let last_sigs: Arc<Mutex<(String, String)>> =
        Arc::new(Mutex::new(crate::theming::matugen_svc::frame_sigs(&frame0)));
    let sig_topic = Arc::clone(&topic);
    store.set_on_change(Arc::new(move |frame: Vec<u8>| {
        // One parse yields both signatures; the frame itself moves
        // into publish (no clone) unless the font actually changed.
        let (theme_sig, font) = crate::theming::matugen_svc::frame_sigs(&frame);
        let (theme_changed, font_changed) = {
            let mut sigs = last_sigs.lock().unwrap_or_else(|e| e.into_inner());
            let theme_changed = theme_sig != sigs.0;
            let font_changed = font != sigs.1;
            if theme_changed {
                sigs.0 = theme_sig;
            }
            if font_changed {
                sigs.1 = font;
            }
            (theme_changed, font_changed)
        };
        if font_changed {
            let frame_for_font = frame.clone();
            std::thread::spawn(move || crate::theming::matugen_svc::apply_font(&frame_for_font));
        }
        sig_topic.publish(frame);
        if theme_changed {
            crate::theming::schedule_theme();
        }
    }));
    topic.publish(frame0.clone());
    let initial = frame0.clone();
    std::thread::spawn(move || crate::theming::matugen_svc::apply_font(&initial));

    let patch_store = Arc::clone(&store);
    daemon.register_call("settings.patch", move |args: Value| {
        if !args.is_object() && !args.is_null() {
            return Err("json: cannot unmarshal value into Go struct field settings.patch of type main.settingsPatchArgs".to_string());
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let value = args.get("value").cloned();
        patch_store.patch(&path, value)?;
        Ok(Value::Null)
    });
    let reset_store = Arc::clone(&store);
    daemon.register_call("settings.reset", move |args: Value| {
        if !args.is_object() && !args.is_null() {
            return Err("json: cannot unmarshal value into Go struct field settings.reset of type main.settingsResetArgs".to_string());
        }
        let path = args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        reset_store.reset(&path)?;
        Ok(Value::Null)
    });
    daemon.register_call("battery-alerts.test", |_args: Value| {
        let result = crate::theming::ipc_call("shell", "battery-alerts-native", "test", "");
        if result != "ok" {
            return Err(result.strip_prefix("err ").unwrap_or(&result).to_string());
        }
        Ok(Value::Null)
    });
    let preview_store = Arc::clone(&store);
    daemon.register_call("sounds.preview", move |args: Value| {
        let event = args
            .get("event")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !known_sound(&event) {
            return Err(format!("unknown sound {event:?}"));
        }
        let prefs = sounds_prefs(&preview_store);
        let volume = prefs.get("volume").and_then(|v| v.as_i64()).unwrap_or(100);
        let ev_file = prefs
            .get("events")
            .and_then(|e| e.get(&event))
            .and_then(|e| e.get("file"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut file = args
            .get("file")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .strip_prefix("file://")
            .unwrap_or(args.get("file").and_then(|v| v.as_str()).unwrap_or(""))
            .to_string();
        if file.is_empty() {
            file = ev_file;
        }
        play_sound_file(&event, &file, volume);
        Ok(Value::Null)
    });

    let _watcher = store.start_watch(daemon.quit_receiver());
    std::mem::forget(_watcher);
    // Palette files are written after the settings publish that
    // schedules matugen (and by the hub backend directly), so watch
    // them and republish the frame on change (see
    // start_palette_file_watch). Watching the files themselves —
    // via the settings watcher's ancestor inotify — covers every
    // writer by construction, unlike a daemon-paint-only hook.
    let colors_path = crate::theming::matugen_svc::matugen_colors_path();
    let theme_path = ryoku_config_dir().join("theme.json");
    for palette_path in [colors_path, theme_path] {
        let palette_watcher = store.start_palette_file_watch(&palette_path, daemon.quit_receiver());
        std::mem::forget(palette_watcher);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::ffi::OsString;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard};

    pub static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub fn env_lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub struct TempDir(pub PathBuf);

    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub fn temp_dir(tag: &str) -> TempDir {
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("redku-shell-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("temp dir");
        TempDir(path)
    }

    impl TempDir {
        pub fn path(&self) -> &Path {
            &self.0
        }
        pub fn join(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Sets env vars for the scope and restores the previous values after.
    pub struct EnvGuard {
        saved: Vec<(String, Option<OsString>)>,
    }

    impl EnvGuard {
        pub fn new() -> EnvGuard {
            EnvGuard { saved: Vec::new() }
        }
        pub fn set(&mut self, key: &str, value: &str) -> &mut Self {
            self.save(key);
            std::env::set_var(key, value);
            self
        }
        pub fn remove(&mut self, key: &str) -> &mut Self {
            self.save(key);
            std::env::remove_var(key);
            self
        }
        fn save(&mut self, key: &str) {
            if !self.saved.iter().any(|(k, _)| k == key) {
                self.saved.push((key.to_string(), std::env::var_os(key)));
            }
        }
        pub fn prepend_path(&mut self, dir: &Path) -> &mut Self {
            let old = std::env::var("PATH").unwrap_or_default();
            self.set("PATH", &format!("{}:{}", dir.display(), old))
        }
    }

    impl Default for EnvGuard {
        fn default() -> Self {
            EnvGuard::new()
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    pub fn write_shim(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o755)
            .open(&path)
            .expect("write shim");
        writeln!(f, "#!/bin/sh\n{body}").expect("write shim body");
    }

    pub fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, body).expect("write file");
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xffff_ffff;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xedb88320 & mask);
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b): (u32, u32) = (1, 0);
        for &x in data {
            a = (a + u32::from(x)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc_data = Vec::with_capacity(4 + data.len());
        crc_data.extend_from_slice(kind);
        crc_data.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
    }

    /// Minimal PNG encoder (zlib stored blocks) for test fixtures.
    pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let mut raw: Vec<u8> = Vec::new();
        let row = width as usize * 4;
        for y in 0..height as usize {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
        }
        let mut zlib: Vec<u8> = vec![0x78, 0x01];
        let mut off = 0usize;
        loop {
            let take = (raw.len() - off).min(65535);
            let last = off + take >= raw.len();
            zlib.push(if last { 1 } else { 0 });
            zlib.extend_from_slice(&(take as u16).to_le_bytes());
            zlib.extend_from_slice(&(!(take as u16)).to_le_bytes());
            zlib.extend_from_slice(&raw[off..off + take]);
            off += take;
            if last {
                break;
            }
        }
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
        let mut out: Vec<u8> = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr: Vec<u8> = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &zlib);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    pub fn solid_rgba(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut v = vec![0u8; (width * height * 4) as usize];
        for px in v.as_chunks_mut::<4>().0 {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = 255;
        }
        v
    }

    pub fn solid_png(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        encode_png(width, height, &solid_rgba(width, height, r, g, b))
    }

    pub fn write_file_bytes(path: &Path, body: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, body).expect("write file");
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use serde_json::json;
    use std::sync::Arc;

    fn test_store() -> (TempDir, Arc<SettingsStore>) {
        let dir = temp_dir("shell");
        let path = dir.join("shell.json");
        (
            TempDir(dir.path().to_path_buf()),
            Arc::new(SettingsStore::new(&path)),
        )
    }

    fn frame_get(frame: &[u8], path: &str) -> Value {
        let v: Value = serde_json::from_slice(frame).expect("frame json");
        let segs: Vec<String> = path.split('.').map(|s| s.to_string()).collect();
        get_by_path_value(&v, &segs)
            .unwrap_or_else(|e| panic!("frame {path:?}: {e}"))
            .clone()
    }

    fn frame_num(frame: &[u8], path: &str) -> f64 {
        frame_get(frame, path).as_f64().expect("frame number")
    }

    fn frame_has(frame: &[u8], key: &str) -> bool {
        let v: Value = serde_json::from_slice(frame).expect("frame json");
        v.as_object().map(|o| o.contains_key(key)).unwrap_or(false)
    }

    fn j(s: &str) -> Value {
        serde_json::from_str(s).expect("literal json")
    }

    #[test]
    fn settings_defaults_validate() {
        let store = test_store().1;
        let _ = store;
        assert!(build_settings(&Map::new(), true).is_ok());
        let defaults = default_settings_map();
        assert!(build_settings(&defaults, true).is_ok());
    }

    #[test]
    fn settings_audio_open_namespace_merges_and_validates() {
        let (_d, s) = test_store();
        // Unknown audio keys are patchable and survive typed writes.
        s.patch("audio.boost", Some(json!(true))).unwrap();
        s.patch("audio.volumeStep", Some(json!(10))).unwrap();
        assert_eq!(frame_get(&s.frame(), "audio.volumeStep"), json!(10));
        assert_eq!(frame_get(&s.frame(), "audio.boost"), json!(true));
        assert_eq!(
            s.raw_snapshot()["audio"]["boost"],
            json!(true),
            "typed write dropped the unmodeled key"
        );
        // The typed field stays range-checked on patch.
        assert!(s.patch("audio.volumeStep", Some(json!(99))).is_err());
        assert!(s.patch("audio.volumeStep", Some(json!(0))).is_err());
        assert_eq!(frame_get(&s.frame(), "audio.volumeStep"), json!(10));
        // Reset returns the typed field to its shipped default.
        s.reset("audio.volumeStep").unwrap();
        assert_eq!(frame_get(&s.frame(), "audio.volumeStep"), json!(5));
    }

    #[test]
    fn settings_notification_and_gloss_defaults() {
        let (_d, s) = test_store();
        assert_eq!(
            frame_get(&s.frame(), "notifications.show_images"),
            json!(false)
        );
        assert_eq!(frame_get(&s.frame(), "showJapaneseGloss"), json!(true));
    }

    #[test]
    fn settings_patch_rejects_invalid() {
        let cases: &[(&str, &str, &str)] = &[
            ("bad enum mode", "theme.matugen.mode", "\"Blue\""),
            ("bad position", "menus.clock_menu.position", "\"Sideways\""),
            (
                "bad quick icon",
                "bars.widgets.quick_settings.icon",
                "\"Ubuntu\"",
            ),
            ("bad bar widget", "bars.top_bar.left_widgets", "[\"Nope\"]"),
            (
                "bad menu widget",
                "menus.clock_menu.widgets",
                "[{\"type\":\"Bogus\"}]",
            ),
            (
                "border too high",
                "theme.attributes.sizing.border_width",
                "999",
            ),
            (
                "margin negative",
                "notifications.popup_window_margins",
                "-5",
            ),
            ("bad image switch", "notifications.show_images", "1"),
            ("min height too high", "bars.top_bar.minimum_height", "9000"),
            ("empty theme", "theme.theme", "\"\""),
            ("retired ask namespace", "ask.bubble.enabled", "true"),
            ("retired phone namespace", "phone.enabled", "true"),
            ("retired gamebar namespace", "gamebar.dim", "0.5"),
            (
                "retired wallpaper namespace",
                "wallpaper.content_fit",
                "\"Cover\"",
            ),
            (
                "retired wallpaper menu",
                "menus.wallpaper_menu.position",
                "\"Left\"",
            ),
            ("bad controls position", "controls.position", "\"left\""),
            ("controls gap too high", "controls.edgeGap", "97"),
            ("controls gap is null", "controls.edgeGap", "null"),
            ("retired sidebar layout", "sidebars.layout", "\"classic\""),
            ("retired sidebar subtree", "sidebars.left.width", "930"),
            (
                "retired sidebar root",
                "sidebars",
                "{\"layout\":\"modern\"}",
            ),
        ];
        let wants: &[&str] = &[
            "is not one of",
            "is not one of",
            "is not one of",
            "is not one of",
            "is not one of",
            "out of range",
            "out of range",
            "cannot unmarshal",
            "out of range",
            "must not be empty",
            "ask settings are retired",
            "phone settings are retired",
            "gamebar settings are retired",
            "wallpaper settings are retired",
            "unknown setting",
            "is not one of",
            "out of range",
            "must be an integer",
            "sidebars settings are retired",
            "sidebars settings are retired",
            "sidebars settings are retired",
        ];
        for ((name, path, val), want) in cases.iter().zip(wants.iter()) {
            let (_d, s) = test_store();
            let err = s.patch(path, Some(j(val))).unwrap_err();
            assert!(
                err.contains(want),
                "{name}: patch {path}={val}: error {err:?}, want substring {want:?}"
            );
            assert!(!s.path().exists(), "{name}: rejected patch wrote the file");
        }
    }

    #[test]
    fn settings_patch_clamps_floats() {
        let cases: &[(&str, &str, f64)] = &[
            ("deckFrost", "2", 1.0),
            ("deckFrost", "-1", 0.0),
            ("theme.matugen.contrast", "9", 1.0),
            ("theme.matugen.contrast", "-9", -1.0),
            ("theme.attributes.window_opacity", "2", 1.0),
            ("theme.attributes.window_opacity", "-1", 0.0),
            ("theme.motion.scale", "9", 3.0),
            ("theme.motion.scale", "0.1", 0.25),
        ];
        for (path, val, want) in cases {
            let (_d, s) = test_store();
            s.patch(path, Some(j(val))).unwrap();
            assert_eq!(frame_num(&s.frame(), path), *want, "patch {path}={val}");
        }
    }

    #[test]
    fn settings_patch_accepts_valid() {
        let (_d, s) = test_store();
        for (path, val) in [
            ("theme.matugen.mode", "\"Light\""),
            ("theme.attributes.sizing.border_width", "15"),
            ("menus.clock_menu.position", "\"Right\""),
            ("bars.top_bar.left_widgets", "[\"Clock\",\"Battery\"]"),
        ] {
            s.patch(path, Some(j(val))).unwrap();
        }
        let frame = s.frame();
        assert_eq!(frame_get(&frame, "theme.matugen.mode"), json!("Light"));
        assert_eq!(
            frame_num(&frame, "theme.attributes.sizing.border_width"),
            15.0
        );
        assert_eq!(
            frame_get(&frame, "menus.clock_menu.position"),
            json!("Right")
        );
        assert_eq!(
            frame_get(&frame, "bars.top_bar.left_widgets"),
            json!(["Clock", "Battery"])
        );
    }

    #[test]
    fn settings_patch_path_resolution() {
        let cases: &[(&str, &str, Option<&str>, &str)] = &[
            (
                "unknown schema leaf",
                "theme.bogus",
                Some("1"),
                "unknown setting",
            ),
            (
                "unknown nested leaf",
                "theme.matugen.nope",
                Some("1"),
                "unknown setting",
            ),
            (
                "descend through string",
                "theme.theme.x",
                Some("1"),
                "cannot descend",
            ),
            ("empty path", "", Some("1"), "empty path"),
            (
                "empty segment",
                "theme..mode",
                Some("\"Dark\""),
                "empty segment",
            ),
            ("trailing dot", "menus.", Some("1"), "empty segment"),
            ("missing value", "theme.theme", None, "missing value"),
        ];
        for (name, path, val, want) in cases {
            let (_d, s) = test_store();
            let err = s.patch(path, val.map(j)).unwrap_err();
            assert!(err.contains(want), "{name}: error {err:?}, want {want:?}");
        }
        let (_d, s) = test_store();
        s.patch("frameRadius", Some(json!(9))).unwrap();
        s.patch("sidebar.width", Some(json!(340))).unwrap();
        let frame = s.frame();
        assert_eq!(frame_num(&frame, "frameRadius"), 9.0);
        assert_eq!(frame_num(&frame, "sidebar.width"), 340.0);
    }

    #[test]
    fn settings_passthrough_preserves_keys() {
        let (_d, s) = test_store();
        for (path, val) in [
            ("frameRadius", "9"),
            ("weatherLocation", "\"Tokyo\""),
            ("sidebarWidth", "340"),
            ("displays.bar.DP-1", "true"),
            ("displays.bar.DP-2", "false"),
            ("displays.widgets.DP-1", "true"),
            ("displays.widgets.DP-2", "false"),
        ] {
            s.patch(path, Some(j(val))).unwrap();
        }
        s.patch("theme.matugen.mode", Some(j("\"Light\""))).unwrap();
        let frame = s.frame();
        assert_eq!(frame_num(&frame, "frameRadius"), 9.0);
        assert_eq!(frame_get(&frame, "weatherLocation"), json!("Tokyo"));
        assert_eq!(frame_get(&frame, "theme.matugen.mode"), json!("Light"));
        assert_eq!(
            frame_get(&frame, "general.temperature_unit"),
            json!("Metric")
        );
        assert_eq!(frame_get(&frame, "displays.bar.DP-1"), json!(true));
        assert_eq!(frame_get(&frame, "displays.bar.DP-2"), json!(false));
        assert_eq!(frame_get(&frame, "displays.widgets.DP-1"), json!(true));
        assert_eq!(frame_get(&frame, "displays.widgets.DP-2"), json!(false));
        s.patch("frameRadius", Some(json!(12))).unwrap();
        let frame = s.frame();
        assert_eq!(frame_get(&frame, "theme.matugen.mode"), json!("Light"));
        assert_eq!(frame_get(&frame, "weatherLocation"), json!("Tokyo"));
    }

    #[test]
    fn settings_atomic_write() {
        let (_d, s) = test_store();
        s.patch("theme.matugen.mode", Some(j("\"Light\""))).unwrap();
        let bytes = std::fs::read(s.path()).unwrap();
        assert_eq!(frame_get(&bytes, "theme.matugen.mode"), json!("Light"));
        assert_eq!(bytes.last(), Some(&b'\n'));
        let mut tmp = s.path().as_os_str().to_os_string();
        tmp.push(".tmp");
        assert!(!Path::new(&tmp).exists());
        let err = s.patch("theme.theme", Some(j("\"\""))).unwrap_err();
        assert!(err.contains("must not be empty"));
        assert_eq!(std::fs::read(s.path()).unwrap(), bytes);
    }

    #[test]
    fn settings_load_clamps() {
        let cases: &[(&str, &str, i64)] = &[
            (
                "{\"theme\":{\"attributes\":{\"sizing\":{\"border_width\":999}}}}",
                "theme.attributes.sizing.border_width",
                20,
            ),
            (
                "{\"theme\":{\"attributes\":{\"sizing\":{\"border_width\":-5}}}}",
                "theme.attributes.sizing.border_width",
                0,
            ),
            (
                "{\"notifications\":{\"popup_window_margins\":5000}}",
                "notifications.popup_window_margins",
                1000,
            ),
        ];
        for (body, path, want) in cases {
            let dir = temp_dir("loadclamp");
            let p = dir.join("shell.json");
            write_file(&p, body);
            let s = SettingsStore::new(&p);
            assert_eq!(frame_num(&s.frame(), path), *want as f64, "{path}");
        }
    }

    #[test]
    fn settings_load_coerces_retired_theme() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let data_home = temp_dir("datahome");
        env.set("XDG_DATA_HOME", data_home.path().to_str().unwrap());
        let dir = temp_dir("retired");
        let p = dir.join("shell.json");
        write_file(
            &p,
            "{\"theme\":{\"theme\":\"Nightfox\",\"attributes\":{\"sizing\":{\"border_width\":5}}}}",
        );
        let s = SettingsStore::new(&p);
        assert_eq!(s.theme_name(), "Wallpaper");
        assert_eq!(
            frame_num(&s.frame(), "theme.attributes.sizing.border_width"),
            5.0
        );
    }

    #[test]
    fn settings_malformed_first_load() {
        // Unparseable -> defaults only (schema roots, no passthrough).
        let dir = temp_dir("bad1");
        let p = dir.join("shell.json");
        write_file(&p, "not json {{{");
        let s = SettingsStore::new(&p);
        assert_eq!(s.raw_snapshot().len(), CONTRACT_KEYS.len());
        for k in CONTRACT_KEYS {
            assert!(s.raw_snapshot().contains_key(*k), "missing {k}");
        }
        // Bad schema keeps passthrough, resets schema.
        let dir2 = temp_dir("bad2");
        let p2 = dir2.join("shell.json");
        write_file(
            &p2,
            "{\"theme\":{\"theme\":\"\"},\"frameRadius\":42,\"weatherLocation\":\"X\"}",
        );
        let s2 = SettingsStore::new(&p2);
        assert_eq!(s2.theme_name(), "Default");
        assert_eq!(frame_num(&s2.frame(), "frameRadius"), 42.0);
        assert_eq!(frame_get(&s2.frame(), "weatherLocation"), json!("X"));
        assert_eq!(frame_get(&s2.frame(), "theme.theme"), json!("Default"));
    }

    #[test]
    fn settings_load_corrupt_backed_up() {
        let dir = temp_dir("corrupt");
        let p = dir.join("shell.json");
        let junk = "{\"barStyle\":\"qsbar\",\"qsbar\":{\"barShellStyle\":\"full\"}";
        write_file(&p, junk);
        let raw = load_settings_file(&p);
        assert!(!raw.contains_key("qsbar"));
        let mut corrupt = p.as_os_str().to_os_string();
        corrupt.push(".corrupt");
        assert_eq!(std::fs::read(Path::new(&corrupt)).unwrap(), junk.as_bytes());
    }

    #[test]
    fn settings_reload_keeps_last_good() {
        let (_d, s) = test_store();
        let notifies = Arc::new(std::sync::Mutex::new(0usize));
        let n2 = Arc::clone(&notifies);
        s.set_on_change(Arc::new(move |_f| {
            *n2.lock().unwrap() += 1;
        }));
        s.patch("theme.matugen.mode", Some(j("\"Light\""))).unwrap();
        assert_eq!(*notifies.lock().unwrap(), 1);
        write_file(s.path(), "garbage }{");
        s.reload();
        assert_eq!(frame_get(&s.frame(), "theme.matugen.mode"), json!("Light"));
        assert_eq!(*notifies.lock().unwrap(), 1);
        write_file(s.path(), "{\"theme\":{\"matugen\":{\"mode\":\"Dark\"}}}");
        s.reload();
        assert_eq!(frame_get(&s.frame(), "theme.matugen.mode"), json!("Dark"));
        assert_eq!(*notifies.lock().unwrap(), 2);
    }

    #[test]
    fn settings_reset_semantics() {
        let (_d, s) = test_store();
        s.patch("theme.matugen.mode", Some(j("\"Light\""))).unwrap();
        s.patch("notifications.popup_window_margins", Some(json!(50)))
            .unwrap();
        s.reset("theme.matugen.mode").unwrap();
        s.reset("notifications.popup_window_margins").unwrap();
        let frame = s.frame();
        assert_eq!(frame_get(&frame, "theme.matugen.mode"), json!("Dark"));
        assert_eq!(frame_num(&frame, "notifications.popup_window_margins"), 0.0);
        s.patch("frameRadius", Some(json!(9))).unwrap();
        let err = s.reset("frameRadius").unwrap_err();
        assert!(
            err.contains("passthrough key has no shipped default"),
            "{err}"
        );
        let err = s.reset("theme.bogus").unwrap_err();
        assert!(err.contains("unknown setting"), "{err}");
        let err = s.reset("").unwrap_err();
        assert!(err.contains("empty path"), "{err}");
    }

    #[test]
    fn settings_reset_restores_widget_list() {
        let (_d, s) = test_store();
        s.patch(
            "menus.clipboard_menu.widgets",
            Some(j("[{\"type\":\"Clock\"}]")),
        )
        .unwrap();
        s.reset("menus.clipboard_menu.widgets").unwrap();
        let frame = s.frame();
        assert_eq!(
            frame_get(&frame, "menus.clipboard_menu.widgets"),
            json!([{ "type": "Clipboard" }])
        );
    }

    #[test]
    fn settings_controls_normalization() {
        let (_d, s) = test_store();
        s.patch(
            "controls",
            Some(j("{\"sections\":[{\"id\":\"levels\",\"visible\":false},{\"id\":\"unknown\",\"visible\":true},{\"id\":\"levels\",\"visible\":true}],\"hidden\":[\"liveGraph\",\"unknown\",\"liveGraph\"]}")),
        )
        .unwrap();
        let frame = s.frame();
        let controls = frame_get(&frame, "controls");
        let sections = controls["sections"].as_array().unwrap();
        assert_eq!(sections.len(), CONTROL_SECTION_IDS.len());
        assert_eq!(sections[0]["id"], json!("levels"));
        assert_eq!(sections[0]["visible"], json!(false));
        assert!(sections.iter().all(|x| x["id"] != json!("unknown")));
        assert_eq!(controls["hidden"], json!(["liveGraph"]));
        assert_eq!(controls["position"], json!("top-right"));
        assert_eq!(controls["edgeGap"], json!(12));
    }

    #[test]
    fn settings_controls_geometry() {
        let (_d, s) = test_store();
        assert_eq!(
            frame_get(&s.frame(), "controls.position"),
            json!("top-right")
        );
        assert_eq!(frame_num(&s.frame(), "controls.edgeGap"), 12.0);
        s.patch("controls.position", Some(j("\"top-center\"")))
            .unwrap();
        s.patch("controls.edgeGap", Some(json!(0))).unwrap();
        assert_eq!(
            frame_get(&s.frame(), "controls.position"),
            json!("top-center")
        );
        assert_eq!(frame_num(&s.frame(), "controls.edgeGap"), 0.0);
    }

    #[test]
    fn settings_framebars_subtrees_preserved() {
        let (_d, s) = test_store();
        let full = "{\"version\":1,\"style\":\"slate-frame\",\"rails\":{\"left\":{\"enabled\":true,\"size\":48}},\"menus\":{\"wallpaper\":{\"anchor\":\"bottom-left\",\"minWidth\":1200},\"clock\":{\"anchor\":\"left\"}},\"surfaces\":{\"stash\":{\"anchor\":\"left\"}},\"dock\":{\"pinned\":[\"firefox\"]}}";
        s.patch("frameBars", Some(j(full))).unwrap();
        s.patch(
            "frameBars",
            Some(j("{\"rails\":{\"left\":{\"enabled\":true,\"size\":64}}}")),
        )
        .unwrap();
        let frame = s.frame();
        assert_eq!(frame_num(&frame, "frameBars.rails.left.size"), 64.0);
        assert_eq!(
            frame_get(&frame, "frameBars.menus.wallpaper.anchor"),
            json!("bottom-left")
        );
        assert_eq!(
            frame_get(&frame, "frameBars.surfaces.stash.anchor"),
            json!("left")
        );
        assert!(!frame_get(&frame, "frameBars.dock.pinned").is_null());
        assert_eq!(frame_get(&frame, "frameBars.style"), json!("slate-frame"));
        assert_eq!(frame_num(&frame, "frameBars.version"), 1.0);
        // A carried subtree is replaced wholesale.
        s.patch(
            "frameBars",
            Some(j(
                "{\"menus\":{\"wallpaper\":{\"anchor\":\"bottom-left\",\"minWidth\":1200}}}",
            )),
        )
        .unwrap();
        let frame = s.frame();
        let menus = frame_get(&frame, "frameBars.menus");
        let menus = menus.as_object().unwrap();
        assert!(!menus.contains_key("clock"));
        assert!(menus.contains_key("wallpaper"));
    }

    #[test]
    fn settings_concurrent_writer_merge() {
        let dir = temp_dir("conc");
        let p = dir.join("shell.json");
        write_file(&p, "{\"barStyle\":\"obi\",\"keep\":true}\n");
        let s = SettingsStore::new(&p);
        write_file(&p, "{\"barStyle\":\"sumi\",\"keep\":true,\"external\":1}\n");
        s.patch("weatherLocation", Some(json!("Oslo"))).unwrap();
        let raw: Value = serde_json::from_slice(&std::fs::read(&p).unwrap()).unwrap();
        assert_eq!(raw["barStyle"], json!("sumi"));
        assert_eq!(raw["keep"], json!(true));
        assert_eq!(raw["external"], json!(1));
        assert_eq!(raw["weatherLocation"], json!("Oslo"));
    }

    #[test]
    fn settings_patch_rejects_malformed_concurrent_writer() {
        let dir = temp_dir("conc2");
        let p = dir.join("shell.json");
        write_file(&p, "{\"barStyle\":\"obi\",\"keep\":true}\n");
        let s = SettingsStore::new(&p);
        write_file(&p, "{");
        assert!(s.patch("weatherLocation", Some(json!("Oslo"))).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"{");
        assert_eq!(
            s.raw_snapshot().get("barStyle").cloned(),
            Some(json!("obi"))
        );
        assert_eq!(s.raw_snapshot().get("keep").cloned(), Some(json!(true)));
    }

    #[test]
    fn settings_frame_window_rule_actions() {
        let (_d, s) = test_store();
        assert!(!frame_has(&s.frame(), "windowRuleActions"));
        assert!(!frame_has(&s.frame(), "caps"));
        let mut caps = Map::new();
        caps.insert("windowRules".to_string(), json!(true));
        s.set_gating(Gating {
            caps,
            dead_keys: vec![],
            window_rule_actions: vec![
                "float".to_string(),
                "tile".to_string(),
                "opacity".to_string(),
            ],
        });
        assert_eq!(
            frame_get(&s.frame(), "windowRuleActions"),
            json!(["float", "tile", "opacity"])
        );
        s.set_gating(Gating {
            caps: Map::new(),
            dead_keys: vec![],
            window_rule_actions: vec![],
        });
        assert_eq!(frame_get(&s.frame(), "windowRuleActions"), json!([]));
    }

    #[test]
    fn settings_flatten_leaves_counts_lists() {
        let tree: Value =
            j("{\"desktop\":{\"appearance\":{\"rounding\":8},\"windowRules\":[]},\"wm\":{\"x\":{\"layerRules\":[],\"anim\":{\"items\":[{\"name\":\"a\"}]}}}}");
        let mut got = HashSet::new();
        flatten_leaves("", tree.as_object().unwrap(), &mut got);
        for want in [
            "desktop.appearance.rounding",
            "desktop.windowRules",
            "wm.x.layerRules",
            "wm.x.anim.items",
        ] {
            assert!(got.contains(want), "missing {want} in {got:?}");
        }
        assert!(!got.contains("wm.x.anim.items.name"));
    }

    #[test]
    fn settings_bool_at() {
        let dir = temp_dir("boolat");
        let p = dir.join("shell.json");
        write_file(&p, "{\"clipboard\":{\"pruneWeekly\":true,\"widthPercent\":65},\"weatherLocation\":\"Berlin\"}");
        let s = SettingsStore::new(&p);
        assert!(s.bool_at("clipboard.pruneWeekly"));
        assert!(!s.bool_at("clipboard.missing"));
        assert!(!s.bool_at("clipboard.widthPercent"));
        assert!(!s.bool_at("clipboard"));
        assert!(!s.bool_at("weatherLocation"));
        s.patch("clipboard.pruneWeekly", Some(json!(false)))
            .unwrap();
        assert!(!s.bool_at("clipboard.pruneWeekly"));
    }

    #[test]
    fn settings_frame_sigs_match_wrappers() {
        // frame_sigs replaces the old pair of one-purpose parses; its
        // outputs must stay byte-identical to what they produced.
        use crate::theming::matugen_svc::frame_sigs;
        assert_eq!(
            frame_sigs(
                br#"{"theme":{"theme":"Nord Dark"},"fontFamily":"Inter","terminalFontFamily":"JetBrains Mono","fontSize":13}"#
            ),
            (
                "Nord Dark".to_string(),
                "Inter\u{1f}JetBrains Mono\u{1f}13".to_string()
            )
        );
        assert_eq!(
            frame_sigs(br#"{}"#),
            (String::new(), "\u{1f}\u{1f}0".to_string())
        );
        assert_eq!(
            frame_sigs(br#"{"theme":{"theme":"Atmospheric"},"fontSize":12.5}"#),
            ("Atmospheric".to_string(), "\u{1f}\u{1f}12.5".to_string())
        );
    }

    #[test]
    fn settings_patch_fast_path_misses_external_rewrite() {
        let dir = temp_dir("patchmeta");
        let p = dir.join("shell.json");
        write_file(
            &p,
            "{\"clipboard\":{\"pruneWeekly\":true,\"widthPercent\":65}}",
        );
        let s = SettingsStore::new(&p);
        // First patch establishes last_meta from our own persist.
        s.patch("clipboard.pruneWeekly", Some(json!(false)))
            .unwrap();
        // External writer flips pruneWeekly back on (different file
        // length, so metadata must miss the fast path).
        write_file(
            &p,
            "{\"clipboard\":{\"pruneWeekly\":true,\"widthPercent\":65},\"weatherLocation\":\"Oslo\"}",
        );
        s.patch("clipboard.widthPercent", Some(json!(66))).unwrap();
        // The patch applied on top of the external state, not our
        // stale in-memory raw map.
        assert!(s.bool_at("clipboard.pruneWeekly"));
        assert_eq!(frame_get(&s.frame(), "weatherLocation"), json!("Oslo"));
    }

    #[test]
    fn settings_theme_palette_patch() {
        let (_d, s) = test_store();
        s.patch("theme.theme", Some(j("\"Nord Dark\""))).unwrap();
        let pal = frame_get(&s.frame(), "themePalette");
        assert_eq!(pal["surface"], json!("#2E3440"));
        assert_eq!(pal["onSurface"], json!("#ECEFF4"));
        assert_eq!(pal["outline"], json!("#4C566A"));
    }

    #[test]
    fn settings_theme_palette_dynamic_removes() {
        for dyn_name in ["Default", "Wallpaper"] {
            let (_d, s) = test_store();
            s.patch("theme.theme", Some(j("\"Tokyo Night\""))).unwrap();
            assert!(frame_has(&s.frame(), "themePalette"));
            s.patch("theme.theme", Some(json!(dyn_name))).unwrap();
            assert!(!frame_has(&s.frame(), "themePalette"), "{dyn_name}");
        }
    }

    #[test]
    fn settings_theme_palette_unknown_rejected() {
        let (_d, s) = test_store();
        s.patch("theme.theme", Some(j("\"Nord Dark\""))).unwrap();
        let before = std::fs::read(s.path()).unwrap();
        let err = s
            .patch("theme.theme", Some(j("\"Nonexistent Theme\"")))
            .unwrap_err();
        assert!(err.contains("is not one of"), "{err}");
        assert_eq!(std::fs::read(s.path()).unwrap(), before);
        assert_eq!(frame_get(&s.frame(), "theme.theme"), json!("Nord Dark"));
        assert_eq!(
            frame_get(&s.frame(), "themePalette.surface"),
            json!("#2E3440")
        );
    }

    #[test]
    fn settings_theme_palette_reset_refreshes() {
        let (_d, s) = test_store();
        s.patch("theme.theme", Some(j("\"Tokyo Night\""))).unwrap();
        assert!(frame_has(&s.frame(), "themePalette"));
        s.reset("theme.theme").unwrap();
        assert_eq!(frame_get(&s.frame(), "theme.theme"), json!("Default"));
        assert!(!frame_has(&s.frame(), "themePalette"));
    }

    #[test]
    fn settings_theme_palette_load() {
        let dir = temp_dir("paload");
        let p = dir.join("shell.json");
        write_file(&p, "{\"theme\":{\"theme\":\"Nord Dark\"}}");
        let s = SettingsStore::new(&p);
        assert_eq!(
            frame_get(&s.frame(), "themePalette.surface"),
            json!("#2E3440")
        );
        write_file(
            &p,
            "{\"theme\":{\"theme\":\"Default\"},\"themePalette\":{\"surface\":\"#ffffff\"}}",
        );
        let s = SettingsStore::new(&p);
        assert!(!frame_has(&s.frame(), "themePalette"));
    }

    #[test]
    fn settings_theme_palette_reload() {
        let (_d, s) = test_store();
        s.patch("theme.theme", Some(j("\"Nord Dark\""))).unwrap();
        write_file(
            s.path(),
            "{\"theme\":{\"theme\":\"Default\"},\"themePalette\":{\"surface\":\"#123456\"}}",
        );
        s.reload();
        assert!(!frame_has(&s.frame(), "themePalette"));
        write_file(s.path(), "{\"theme\":{\"theme\":\"Tokyo Night\"}}");
        s.reload();
        assert_eq!(
            frame_get(&s.frame(), "themePalette.surface"),
            json!("#1a1b26")
        );
    }

    fn wait_for_frame(
        frames: &Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        path: &str,
        want: &str,
    ) -> Vec<u8> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            {
                let guard = frames.lock().unwrap();
                for f in guard.iter().rev() {
                    if frame_get(f, path) == json!(want) {
                        return f.clone();
                    }
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {path}={want}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    type WatchedStore = (
        Arc<SettingsStore>,
        Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        tokio::sync::watch::Sender<bool>,
        std::thread::JoinHandle<()>,
    );

    fn watched_store(path: &Path) -> WatchedStore {
        let s = Arc::new(SettingsStore::new(path));
        let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let f2 = Arc::clone(&frames);
        s.set_on_change(Arc::new(move |frame: Vec<u8>| {
            f2.lock().unwrap().push(frame);
        }));
        let (quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        let handle = s.start_watch(quit_rx);
        (s, frames, quit_tx, handle)
    }

    #[test]
    fn settings_watch_rename_replace() {
        let dir = temp_dir("watch");
        let path = dir.join("shell.json");
        let (s, frames, quit, handle) = watched_store(&path);
        s.patch("weatherLocation", Some(j("\"before\""))).unwrap();
        // rename-replace the file with a new value
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        doc.as_object_mut()
            .unwrap()
            .insert("weatherLocation".into(), json!("after"));
        let tmp = dir.join("shell.json.editor");
        write_file_bytes(&tmp, &serde_json::to_vec(&doc).unwrap());
        std::fs::rename(&tmp, &path).unwrap();
        wait_for_frame(&frames, "weatherLocation", "after");
        let _ = quit.send(true);
        let _ = handle.join();
    }

    #[test]
    fn settings_watch_missing_parent() {
        let dir = temp_dir("watchmiss");
        let path = dir.join("missing/redku/shell.json");
        let (_s, frames, quit, handle) = watched_store(&path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_file(&path, "{\"weatherLocation\":\"after\"}");
        wait_for_frame(&frames, "weatherLocation", "after");
        let _ = quit.send(true);
        let _ = handle.join();
    }

    #[test]
    fn settings_watch_reloads_same_stat_rewrite() {
        let dir = temp_dir("watchsame");
        let path = dir.join("shell.json");
        let (_s, frames, quit, handle) = watched_store(&path);
        write_file(&path, "{\"weatherLocation\":\"alpha\"}");
        wait_for_frame(&frames, "weatherLocation", "alpha");
        // Settle: drain any duplicate frames the create may have published.
        std::thread::sleep(std::time::Duration::from_millis(200));
        frames.lock().unwrap().clear();
        write_file(&path, "{\"weatherLocation\":\"bravo\"}");
        wait_for_frame(&frames, "weatherLocation", "bravo");
        let _ = quit.send(true);
        let _ = handle.join();
    }

    #[test]
    fn palette_file_change_republishes_settings_frame_exactly_once() {
        // M1: a write to colors.json (daemon matugen, hub-backend
        // atomic write_palette, or an external edit) or to
        // theme.json (hub save_theme_state) must republish the
        // current settings frame exactly once, byte-identical, so
        // GPUI segments re-read the palette files. No settings
        // patch is involved, and the unchanged frame must not loop.
        let dir = temp_dir("palettewatch");
        let path = dir.join("shell.json");
        let colors = dir.join("redku").join("colors.json");
        std::fs::create_dir_all(colors.parent().unwrap()).unwrap();
        write_file(&colors, "{\"primary\":\"#111111\"}");
        let theme = dir.join("redku").join("theme.json");
        write_file(&theme, "{\"name\":\"before\"}");
        let s = Arc::new(SettingsStore::new(&path));
        let expected_frame = s.frame();
        let frames: Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let f2 = Arc::clone(&frames);
        s.set_on_change(Arc::new(move |frame: Vec<u8>| {
            f2.lock().unwrap().push(frame);
        }));
        let (quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        let fast = crate::settings_watch::WatchConfig {
            poll_slice: std::time::Duration::from_millis(50),
            resync: std::time::Duration::from_millis(400),
            retry: std::time::Duration::from_millis(300),
            fallback_poll: std::time::Duration::from_millis(20),
        };
        let quit2 = quit_rx.clone();
        let colors_handle = s.start_palette_file_watch_with_config(&colors, quit_rx, fast);
        let theme_handle = s.start_palette_file_watch_with_config(&theme, quit2, fast);
        // Let both watchers engage and settle, then drain any
        // startup frames so the counts below measure only the
        // palette writes.
        std::thread::sleep(std::time::Duration::from_millis(300));
        frames.lock().unwrap().clear();

        let wait_count = |want: usize, what: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            loop {
                let n = frames.lock().unwrap().len();
                if n >= want {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "no settings frame republished after {what} (got {n}, want {want})"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Settle past the resync cadence: a loop or a duplicate
            // delivery would show up as extra frames here.
            std::thread::sleep(std::time::Duration::from_millis(700));
        };

        // In-place rewrite (external edit / daemon matugen write).
        write_file(&colors, "{\"primary\":\"#222222\"}");
        wait_count(1, "colors.json rewrite");
        assert_eq!(
            frames.lock().unwrap().len(),
            1,
            "one colors.json write must republish exactly once"
        );
        // Atomic rename-replace (hub-backend write_palette shape).
        let tmp = colors.with_extension("json.tmp");
        write_file(&tmp, "{\"primary\":\"#333333\"}");
        std::fs::rename(&tmp, &colors).unwrap();
        wait_count(2, "colors.json rename-replace");
        assert_eq!(
            frames.lock().unwrap().len(),
            2,
            "one atomic colors.json replace must republish exactly once more"
        );
        // theme.json-only write (hub save_theme_state shape).
        write_file(&theme, "{\"name\":\"after\"}");
        wait_count(3, "theme.json rewrite");
        assert_eq!(
            frames.lock().unwrap().len(),
            3,
            "one theme.json write must republish exactly once more"
        );
        for frame in frames.lock().unwrap().iter() {
            assert_eq!(
                *frame, expected_frame,
                "palette watch must republish the unchanged settings frame"
            );
        }
        let _ = quit_tx.send(true);
        let _ = colors_handle.join();
        let _ = theme_handle.join();
    }
}
