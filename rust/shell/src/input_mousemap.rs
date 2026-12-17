//! Mouse remapper (mousemap.go): seize mapped mice (EVIOCGRAB), mirror
//! them through uinput clones, rewrite mapped buttons into chords,
//! buttons, or timed sequences.
//!
//! Deviations: device-change detection polls /sys + /dev/input every
//! 2 s (Go: inotify with a 2 s fallback); readers poll with a 200 ms
//! timeout (Go: poll(2) inline, same idea).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::keypress::{bits_has, parse_key_capabilities, EV_KEY};
use super::mousecatalog::{copy_mouse_labels, match_mouse_catalogue};
use super::mousemacro::{validate_mouse_sequence, MouseMacroExecutor, MouseMacroStep};
use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const MOUSE_EVENT_SIZE: usize = 24;
pub const EV_SYN: u16 = 0x00;
pub const EV_REL: u16 = 0x02;
pub const EV_MSC: u16 = 0x04;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_DIAL: u16 = 0x07;
pub const REL_WHEEL: u16 = 0x08;
pub const MSC_SCAN: u16 = 0x04;
pub const BTN_MOUSE_FIRST: usize = 0x110;
pub const BTN_MOUSE_LAST: usize = 0x11f;
pub const BTN_TRIGGER_FIRST: usize = 0x2c0;
pub const BTN_TRIGGER_LAST: usize = 0x2e7;
pub const BTN_TOOL_FINGER: usize = 0x145;
pub const KEY_MAX: usize = 0x2ff;
pub const KEY_NUMBER_FIRST: usize = 2;
pub const KEY_NUMBER_LAST: usize = 13;
pub const KEY_MACRO_FIRST: usize = 0x290;
pub const KEY_MACRO_LAST: usize = 0x2ad;
pub const BUS_USB: u16 = 0x03;
pub const EV_IOC_GRAB: usize = 0x40044590;
pub const UI_DEV_CREATE: usize = 0x5501;
pub const UI_DEV_DESTROY: usize = 0x5502;
pub const UI_DEV_SETUP: usize = 0x405c5503;
pub const UI_SET_EVBIT: usize = 0x40045564;
pub const UI_SET_KEYBIT: usize = 0x40045565;
pub const UI_SET_RELBIT: usize = 0x40045566;
pub const UI_SET_MSCBIT: usize = 0x40045568;
pub const UINPUT_SETUP_SIZE: usize = 92;
pub const UINPUT_NAME_SIZE: usize = 80;

pub fn chord_key_code(token: &str) -> Option<u16> {
    Some(match token.trim().to_lowercase().as_str() {
        "a" => 30,
        "b" => 48,
        "c" => 46,
        "d" => 32,
        "e" => 18,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "i" => 23,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        "m" => 50,
        "n" => 49,
        "o" => 24,
        "p" => 25,
        "q" => 16,
        "r" => 19,
        "s" => 31,
        "t" => 20,
        "u" => 22,
        "v" => 47,
        "w" => 17,
        "x" => 45,
        "y" => 21,
        "z" => 44,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f4" => 62,
        "f5" => 63,
        "f6" => 64,
        "f7" => 65,
        "f8" => 66,
        "f9" => 67,
        "f10" => 68,
        "f11" => 87,
        "f12" => 88,
        "enter" => 28,
        "esc" => 1,
        "space" => 57,
        "tab" => 15,
        "backspace" => 14,
        "left" => 105,
        "right" => 106,
        "up" => 103,
        "down" => 108,
        "home" => 102,
        "end" => 107,
        "pgup" => 104,
        "pgdn" => 109,
        "insert" => 110,
        "delete" => 111,
        "print" => 99,
        "minus" => 12,
        "equal" => 13,
        "bracketleft" => 26,
        "bracketright" => 27,
        "comma" => 51,
        "period" => 52,
        "slash" => 53,
        "semicolon" => 39,
        "apostrophe" => 40,
        "backslash" => 43,
        "grave" => 41,
        "ctrl" => 29,
        "shift" => 42,
        "alt" => 56,
        "super" => 125,
        _ => return None,
    })
}

pub const CHORD_TOKENS: [&str; 79] = [
    "a",
    "b",
    "c",
    "d",
    "e",
    "f",
    "g",
    "h",
    "i",
    "j",
    "k",
    "l",
    "m",
    "n",
    "o",
    "p",
    "q",
    "r",
    "s",
    "t",
    "u",
    "v",
    "w",
    "x",
    "y",
    "z",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "0",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
    "enter",
    "esc",
    "space",
    "tab",
    "backspace",
    "left",
    "right",
    "up",
    "down",
    "home",
    "end",
    "pgup",
    "pgdn",
    "insert",
    "delete",
    "print",
    "minus",
    "equal",
    "bracketleft",
    "bracketright",
    "comma",
    "period",
    "slash",
    "semicolon",
    "apostrophe",
    "backslash",
    "grave",
    "ctrl",
    "shift",
    "alt",
    "super",
];

pub fn chord_codes(keys: &[String]) -> Result<Vec<u16>, String> {
    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        match chord_key_code(key) {
            Some(c) => out.push(c),
            None => return Err(format!("unknown chord key {key:?}")),
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MouseTarget {
    #[serde(rename = "kind", default)]
    pub kind: String,
    #[serde(rename = "keys", default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    #[serde(rename = "button", default, skip_serializing_if = "is_zero_u16")]
    pub button: u16,
    #[serde(rename = "sequence", default, skip_serializing_if = "Vec::is_empty")]
    pub sequence: Vec<MouseMacroStep>,
    #[serde(rename = "repeat", default, skip_serializing_if = "is_zero_i64")]
    pub repeat: i64,
    #[serde(rename = "cancelOnRelease", default, skip_serializing_if = "is_false")]
    pub cancel_on_release: bool,
}

fn is_zero_u16(v: &u16) -> bool {
    *v == 0
}
fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}
fn is_false(v: &bool) -> bool {
    !*v
}

pub fn validate_target(t: &MouseTarget) -> Result<(), String> {
    match t.kind.as_str() {
        "disabled" => Ok(()),
        "button" => {
            if t.button == 0 {
                Err("button target requires a button code".to_string())
            } else {
                Ok(())
            }
        }
        "chord" => {
            if t.keys.is_empty() {
                return Err("chord target requires at least one key".to_string());
            }
            chord_codes(&t.keys).map(|_| ())
        }
        "sequence" => validate_mouse_sequence(t),
        other => Err(format!("unknown target kind {other:?}")),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SynthEvent {
    pub etype: u16,
    pub code: u16,
    pub value: i32,
}

impl MouseTarget {
    pub fn down_up(&self) -> Result<(Vec<SynthEvent>, Vec<SynthEvent>), String> {
        match self.kind.as_str() {
            "disabled" => Ok((Vec::new(), Vec::new())),
            "button" => Ok((
                vec![SynthEvent {
                    etype: EV_KEY,
                    code: self.button,
                    value: 1,
                }],
                vec![SynthEvent {
                    etype: EV_KEY,
                    code: self.button,
                    value: 0,
                }],
            )),
            "chord" => {
                let codes = chord_codes(&self.keys)?;
                let down: Vec<SynthEvent> = codes
                    .iter()
                    .map(|c| SynthEvent {
                        etype: EV_KEY,
                        code: *c,
                        value: 1,
                    })
                    .collect();
                let up: Vec<SynthEvent> = codes
                    .iter()
                    .rev()
                    .map(|c| SynthEvent {
                        etype: EV_KEY,
                        code: *c,
                        value: 0,
                    })
                    .collect();
                Ok((down, up))
            }
            "sequence" => Ok((Vec::new(), Vec::new())),
            other => Err(format!("unknown target kind {other:?}")),
        }
    }
}

pub struct MouseSubstitutor {
    bindings: HashMap<u16, (Vec<SynthEvent>, Vec<SynthEvent>)>,
    held: HashMap<u16, Vec<SynthEvent>>,
}

impl MouseSubstitutor {
    pub fn new(mapping: &HashMap<u16, MouseTarget>) -> Result<MouseSubstitutor, String> {
        let mut bindings = HashMap::new();
        for (code, target) in mapping {
            bindings.insert(*code, target.down_up()?);
        }
        Ok(MouseSubstitutor {
            bindings,
            held: HashMap::new(),
        })
    }

    pub fn apply(&mut self, etype: u16, code: u16, value: i32) -> (Vec<SynthEvent>, bool) {
        if etype != EV_KEY {
            return (Vec::new(), false);
        }
        let Some((down, up)) = self.bindings.get(&code).cloned() else {
            return (Vec::new(), false);
        };
        match value {
            1 => {
                self.held.insert(code, up);
                (down, true)
            }
            0 => {
                let held_up = self.held.remove(&code);
                match held_up {
                    Some(up) => (up, true),
                    None => (Vec::new(), true),
                }
            }
            _ => (Vec::new(), true),
        }
    }
}

pub type MouseMaps = HashMap<String, HashMap<String, MouseTarget>>;

#[derive(Clone, Debug, Default)]
pub struct MouseInterface {
    pub node: String,
    pub sys_device: String,
    pub buttons: Vec<u16>,
    pub keys: Vec<u16>,
    pub keyboard: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MouseDevice {
    pub id: String,
    pub name: String,
    pub bus: String,
    pub brand: String,
    pub model: String,
    pub labels: HashMap<String, String>,
    pub buttons: Vec<u16>,
    pub side_buttons: Vec<u16>,
    pub vendor: u16,
    pub product: u16,
    pub interfaces: Vec<MouseInterface>,
}

impl MouseDevice {
    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(self.id));
        m.insert("name".into(), json!(self.name));
        m.insert("bus".into(), json!(self.bus));
        m.insert("brand".into(), json!(self.brand));
        m.insert("model".into(), json!(self.model));
        let mut labels = Map::new();
        for (k, v) in &self.labels {
            labels.insert(k.clone(), json!(v));
        }
        m.insert("labels".into(), Value::Object(labels));
        m.insert("buttons".into(), json!(self.buttons));
        if !self.side_buttons.is_empty() {
            m.insert("sideButtons".into(), json!(self.side_buttons));
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, Default)]
pub struct MousePressed {
    pub device: String,
    pub button: u16,
}

pub fn mouse_frame_value(
    devices: &[MouseDevice],
    maps: &MouseMaps,
    pressed: Option<&MousePressed>,
) -> Value {
    let mut maps_obj = Map::new();
    for (dev, buttons) in maps {
        let mut b = Map::new();
        for (code, target) in buttons {
            b.insert(
                code.clone(),
                serde_json::to_value(target).unwrap_or(Value::Null),
            );
        }
        maps_obj.insert(dev.clone(), Value::Object(b));
    }
    let mut m = Map::new();
    m.insert(
        "devices".into(),
        Value::Array(devices.iter().map(|d| d.to_value()).collect()),
    );
    m.insert("maps".into(), Value::Object(maps_obj));
    if let Some(p) = pressed {
        m.insert(
            "pressed".into(),
            json!({"device": p.device, "button": p.button}),
        );
    }
    Value::Object(m)
}

pub fn mouse_settings_path() -> PathBuf {
    let dir = crate::nightlight::config_dir();
    if dir.as_os_str().is_empty() {
        return PathBuf::new();
    }
    dir.join("mousemap.json")
}

pub fn load_mouse_settings(path: &Path) -> MouseMaps {
    let mut out: MouseMaps = HashMap::new();
    let Ok(body) = std::fs::read(path) else {
        return out;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&body) else {
        return out;
    };
    let Some(maps) = v.get("maps").and_then(Value::as_object) else {
        return out;
    };
    for (device, buttons) in maps {
        let Some(buttons) = buttons.as_object() else {
            continue;
        };
        let mut clean: HashMap<String, MouseTarget> = HashMap::new();
        for (code, raw) in buttons {
            if code.parse::<u16>().is_err() {
                continue;
            }
            let Ok(target) = serde_json::from_value::<MouseTarget>(raw.clone()) else {
                continue;
            };
            if validate_target(&target).is_err() {
                continue;
            }
            clean.insert(code.clone(), target);
        }
        if !clean.is_empty() {
            out.insert(device.clone(), clean);
        }
    }
    out
}

pub fn write_mouse_settings(path: &Path, maps: &MouseMaps) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("mouse settings path is unavailable".to_string());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string(&json!({"maps": maps})).map_err(|e| e.to_string())?;
    let tmp = crate::nightlight::tmp_path(path);
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

pub fn clone_mouse_maps(maps: &MouseMaps) -> MouseMaps {
    maps.clone()
}

pub fn patch_mouse_maps(
    maps: &MouseMaps,
    device: &str,
    button: u16,
    target: Option<&MouseTarget>,
) -> MouseMaps {
    let mut out = clone_mouse_maps(maps);
    let key = button.to_string();
    match target {
        None => {
            if let Some(buttons) = out.get_mut(device) {
                buttons.remove(&key);
                if buttons.is_empty() {
                    out.remove(device);
                }
            }
            out
        }
        Some(t) => {
            out.entry(device.to_string())
                .or_default()
                .insert(key, t.clone());
            out
        }
    }
}

pub fn device_map_codes(buttons: &HashMap<String, MouseTarget>) -> HashMap<u16, MouseTarget> {
    let mut out = HashMap::new();
    for (code, target) in buttons {
        if let Ok(n) = code.parse::<u16>() {
            out.insert(n, target.clone());
        }
    }
    out
}

pub fn mouse_interface_map(
    mapping: &HashMap<u16, MouseTarget>,
    buttons: &[u16],
) -> HashMap<u16, MouseTarget> {
    if mapping.is_empty() {
        return HashMap::new();
    }
    let mut out = HashMap::new();
    for b in buttons {
        if let Some(t) = mapping.get(b) {
            out.insert(*b, t.clone());
        }
    }
    out
}

pub fn mouse_code_map_sig(mapping: &HashMap<u16, MouseTarget>) -> String {
    if mapping.is_empty() {
        return String::new();
    }
    let mut keys: Vec<u16> = mapping.keys().copied().collect();
    keys.sort_unstable();
    let mut m = Map::new();
    for k in keys {
        m.insert(
            k.to_string(),
            serde_json::to_value(&mapping[&k]).unwrap_or(Value::Null),
        );
    }
    Value::Object(m).to_string()
}

pub fn mouse_devices_equal(a: &[MouseDevice], b: &[MouseDevice]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (x, y) in a.iter().zip(b.iter()) {
        if x.id != y.id
            || x.name != y.name
            || x.bus != y.bus
            || x.brand != y.brand
            || x.model != y.model
            || x.buttons != y.buttons
            || x.side_buttons != y.side_buttons
            || x.interfaces.len() != y.interfaces.len()
        {
            return false;
        }
        for (ix, iy) in x.interfaces.iter().zip(y.interfaces.iter()) {
            if ix.node != iy.node {
                return false;
            }
        }
    }
    true
}

pub fn mouse_code_in(codes: &[u16], code: u16) -> bool {
    codes.contains(&code)
}

pub fn append_mouse_code(codes: &mut Vec<u16>, code: u16) {
    if !codes.contains(&code) {
        codes.push(code);
    }
}

// ---------------------------------------------------------------------------
// classification (sysfs walk)

#[derive(Clone, Default)]
pub struct MouseInputCandidate {
    pub node: String,
    pub real: String,
    pub name: String,
    pub phys: String,
    pub uniq: String,
    pub bus: String,
    pub usb_root: String,
    pub vendor: u16,
    pub product: u16,
    pub bits: Vec<u64>,
    pub keys: Vec<u16>,
    pub mouse_buttons: Vec<u16>,
    pub side_buttons: Vec<u16>,
}

#[derive(Clone)]
pub struct MouseInputCacheEntry {
    pub inode: u64,
    pub ctime_sec: i64,
    pub ctime_nsec: i64,
    pub candidate: MouseInputCandidate,
    pub usable: bool,
}

pub type MouseInputFactsCache = HashMap<String, MouseInputCacheEntry>;

fn same_cache_key(entry: &MouseInputCacheEntry, meta: &std::fs::Metadata) -> bool {
    entry.inode == meta.ino()
        && entry.ctime_sec == meta.ctime()
        && entry.ctime_nsec == meta.ctime_nsec()
}

pub fn read_mouse_sys_text(path: &Path) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub fn read_sys_hex(path: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(path).ok()?;
    u16::from_str_radix(raw.trim(), 16).ok()
}

pub fn sys_mouse_identity(dir: &Path) -> (u16, u16, String) {
    let mut cur = dir.to_path_buf();
    for _ in 0..12 {
        if cur.as_os_str().is_empty() || cur == Path::new("/") || cur == Path::new(".") {
            break;
        }
        let vendor = read_sys_hex(&cur.join("idVendor"));
        let product = read_sys_hex(&cur.join("idProduct"));
        if let (Some(v), Some(p)) = (vendor, product) {
            return (v, p, cur.to_string_lossy().to_string());
        }
        match cur.parent() {
            Some(parent) => cur = parent.to_path_buf(),
            None => break,
        }
    }
    (0, 0, String::new())
}

pub fn sys_mouse_ids(dir: &Path) -> (u16, u16) {
    let (v, p, _) = sys_mouse_identity(dir);
    if v == 0 || p == 0 {
        (0x0001, 0x0001)
    } else {
        (v, p)
    }
}

pub fn mouse_all_keys(bits: &[u64]) -> Vec<u16> {
    (0..=KEY_MAX as u16)
        .filter(|c| bits_has(bits, *c as usize))
        .collect()
}

pub fn mouse_pointer_buttons(bits: &[u64]) -> Vec<u16> {
    let mut out: Vec<u16> = (BTN_MOUSE_FIRST..=BTN_MOUSE_LAST)
        .filter(|c| bits_has(bits, *c))
        .map(|c| c as u16)
        .collect();
    out.extend(
        (BTN_TRIGGER_FIRST..=BTN_TRIGGER_LAST)
            .filter(|c| bits_has(bits, *c))
            .map(|c| c as u16),
    );
    out
}

pub fn mouse_side_grid_buttons(bits: &[u64]) -> Vec<u16> {
    let mut out: Vec<u16> = Vec::new();
    let add_range = |out: &mut Vec<u16>, first: usize, last: usize| {
        for c in first..=last {
            if bits_has(bits, c) {
                append_mouse_code(out, c as u16);
            }
        }
    };
    add_range(&mut out, KEY_NUMBER_FIRST, KEY_NUMBER_LAST);
    add_range(&mut out, 148, 149);
    add_range(&mut out, 183, 194);
    add_range(&mut out, 202, 203);
    add_range(&mut out, KEY_MACRO_FIRST, KEY_MACRO_LAST);
    if bits_has(bits, 112) {
        append_mouse_code(&mut out, 112);
    }
    out.sort_unstable();
    out
}

pub fn mouse_phys_root(phys: &str) -> String {
    match phys.rfind("/input") {
        Some(at) => phys[..at].to_string(),
        None => phys.to_string(),
    }
}

pub fn same_physical_mouse_input(a: &MouseInputCandidate, b: &MouseInputCandidate) -> bool {
    if !a.usb_root.is_empty() && !b.usb_root.is_empty() {
        return a.usb_root == b.usb_root;
    }
    if !a.uniq.is_empty() && !b.uniq.is_empty() {
        return a.uniq == b.uniq;
    }
    let (ap, bp) = (mouse_phys_root(&a.phys), mouse_phys_root(&b.phys));
    if !ap.is_empty() && !bp.is_empty() {
        return ap == bp;
    }
    a.vendor != 0 && a.vendor == b.vendor && a.product != 0 && a.product == b.product
}

pub fn mouse_bus(realpath: &str) -> &'static str {
    if realpath.contains("/usb") {
        "usb"
    } else if realpath.contains("/bluetooth") {
        "bluetooth"
    } else if realpath.contains("/serio") {
        "ps2"
    } else {
        "other"
    }
}

/// Prefer by-id so existing mappings keep working. Bluetooth mice
/// rarely have that link and can be assigned a different event node on
/// every reconnect, so they key on a hash of the peripheral's own
/// address (phys can be the host adapter shared by several mice).
pub fn mouse_device_id(by_id_root: &Path, device: &MouseInputCandidate) -> String {
    use sha2::Digest as _;
    let node = &device.node;
    let target = std::fs::canonicalize(node)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| node.clone());
    if let Ok(entries) = std::fs::read_dir(by_id_root) {
        for e in entries.flatten() {
            let link = e.path();
            if let Ok(resolved) = std::fs::canonicalize(&link) {
                if resolved.to_string_lossy() == target {
                    return e.file_name().to_string_lossy().to_string();
                }
            }
        }
    }
    if device.bus == "bluetooth" && !device.uniq.is_empty() {
        let key = sha2::Sha256::digest(device.uniq.to_lowercase().as_bytes());
        let hex: String = key[..12].iter().map(|b| format!("{b:02x}")).collect();
        return format!("bt-{:04x}-{:04x}-{hex}", device.vendor, device.product);
    }
    Path::new(node)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| node.clone())
}

pub fn inspect_mouse_input(
    base: &Path,
    node: &str,
    real: &str,
    virtual_prefix: &str,
    test_virtual: bool,
) -> Option<MouseInputCandidate> {
    let cap_raw =
        std::fs::read_to_string(base.join("device").join("capabilities").join("key")).ok()?;
    let bits = parse_key_capabilities(&cap_raw)?;
    let name = read_mouse_sys_text(&base.join("device").join("name"));
    let is_test_virtual = test_virtual && name.starts_with("Redku Test Mouse ");
    if real.starts_with(virtual_prefix) && !is_test_virtual {
        return None;
    }
    if name.starts_with("Redku Mouse") {
        return None;
    }
    let (mut vendor, mut product, usb_root) = sys_mouse_identity(Path::new(real));
    if vendor == 0 || product == 0 {
        vendor = read_sys_hex(&base.join("device").join("id").join("vendor")).unwrap_or(0);
        product = read_sys_hex(&base.join("device").join("id").join("product")).unwrap_or(0);
    }
    let mut bus = mouse_bus(real).to_string();
    // Bluetooth HID devices can be below the virtual UHID bus in sysfs.
    if read_sys_hex(&base.join("device").join("id").join("bustype")) == Some(0x0005) {
        bus = "bluetooth".to_string();
    }
    Some(MouseInputCandidate {
        bus,
        node: node.to_string(),
        real: real.to_string(),
        phys: read_mouse_sys_text(&base.join("device").join("phys")),
        uniq: read_mouse_sys_text(&base.join("device").join("uniq")),
        usb_root,
        vendor,
        product,
        keys: mouse_all_keys(&bits),
        mouse_buttons: mouse_pointer_buttons(&bits),
        side_buttons: mouse_side_grid_buttons(&bits),
        bits,
        name,
    })
}

#[allow(dead_code)]
pub fn classify_mouse_devices(
    sys_root: &Path,
    dev_root: &Path,
    by_id_root: &Path,
) -> Vec<MouseDevice> {
    let mut cache = MouseInputFactsCache::new();
    classify_mouse_devices_cached(sys_root, dev_root, by_id_root, &mut cache)
}

pub fn test_virtual_env() -> bool {
    std::env::var("REDKU_MOUSE_TEST_VIRTUAL")
        .map(|v| v == "1")
        .unwrap_or(false)
}

pub fn classify_mouse_devices_cached(
    sys_root: &Path,
    dev_root: &Path,
    by_id_root: &Path,
    cache: &mut MouseInputFactsCache,
) -> Vec<MouseDevice> {
    classify_with(sys_root, dev_root, by_id_root, cache, test_virtual_env())
}

pub fn classify_with(
    sys_root: &Path,
    dev_root: &Path,
    by_id_root: &Path,
    cache: &mut MouseInputFactsCache,
    test_virtual: bool,
) -> Vec<MouseDevice> {
    let input_dir = sys_root.join("class").join("input");
    let Ok(entries) = std::fs::read_dir(&input_dir) else {
        return Vec::new();
    };
    let virtual_prefix = sys_root.join("devices").join("virtual").join("input");
    let virtual_prefix = virtual_prefix.to_string_lossy().to_string();
    let mut candidates: Vec<MouseInputCandidate> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for e in entries.flatten() {
        let event = e.file_name().to_string_lossy().to_string();
        if !event.starts_with("event") {
            continue;
        }
        let node = dev_root.join(&event);
        let Ok(meta) = std::fs::metadata(&node) else {
            continue;
        };
        seen.insert(event.clone());
        if let Some(cached) = cache.get(&event) {
            if same_cache_key(cached, &meta) {
                if cached.usable {
                    candidates.push(cached.candidate.clone());
                }
                continue;
            }
        }
        let base = input_dir.join(&event);
        let real = std::fs::canonicalize(base.join("device"))
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| base.join("device").to_string_lossy().to_string());
        let inspected = inspect_mouse_input(
            &base,
            &node.to_string_lossy(),
            &real,
            &virtual_prefix,
            test_virtual,
        );
        let (candidate, usable) = match inspected {
            Some(c) => (c, true),
            None => (MouseInputCandidate::default(), false),
        };
        cache.insert(
            event.clone(),
            MouseInputCacheEntry {
                inode: meta.ino(),
                ctime_sec: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                candidate: candidate.clone(),
                usable,
            },
        );
        if usable {
            candidates.push(candidate);
        }
    }
    cache.retain(|event, _| seen.contains(event));

    let mut out: Vec<MouseDevice> = Vec::new();
    for (i, base) in candidates.iter().enumerate() {
        if !bits_has(&base.bits, BTN_MOUSE_FIRST) || bits_has(&base.bits, BTN_TOOL_FINGER) {
            continue;
        }
        let entry = match_mouse_catalogue(base.vendor, base.product, &base.name);
        let mut dev = MouseDevice {
            id: mouse_device_id(by_id_root, base),
            name: base.name.clone(),
            bus: base.bus.clone(),
            labels: HashMap::new(),
            buttons: base.mouse_buttons.clone(),
            vendor: base.vendor,
            product: base.product,
            interfaces: vec![MouseInterface {
                node: base.node.clone(),
                sys_device: base.real.clone(),
                buttons: base.mouse_buttons.clone(),
                keys: base.keys.clone(),
                keyboard: false,
            }],
            ..Default::default()
        };
        if let Some(entry) = &entry {
            dev.brand = entry.brand.clone();
            dev.model = entry.model.clone();
            dev.labels = copy_mouse_labels(&entry.labels);
        }
        for (j, sibling) in candidates.iter().enumerate() {
            if i == j {
                continue;
            }
            if bits_has(&sibling.bits, BTN_MOUSE_FIRST)
                || sibling.side_buttons.is_empty()
                || !same_physical_mouse_input(base, sibling)
            {
                continue;
            }
            dev.interfaces.push(MouseInterface {
                node: sibling.node.clone(),
                sys_device: sibling.real.clone(),
                buttons: sibling.side_buttons.clone(),
                keys: sibling.keys.clone(),
                keyboard: true,
            });
            for code in &sibling.side_buttons {
                append_mouse_code(&mut dev.side_buttons, *code);
                append_mouse_code(&mut dev.buttons, *code);
            }
        }
        dev.buttons.sort_unstable();
        dev.side_buttons.sort_unstable();
        out.push(dev);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

// ---------------------------------------------------------------------------
// evdev/uinput plumbing

pub fn decode_input_event(raw: &[u8]) -> (u16, u16, i32) {
    let u16le = |at: usize| u16::from_le_bytes([raw[at], raw[at + 1]]);
    let u32le = |at: usize| u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
    (u16le(16), u16le(18), u32le(20) as i32)
}

pub fn encode_input_event(event: SynthEvent) -> [u8; MOUSE_EVENT_SIZE] {
    let mut raw = [0u8; MOUSE_EVENT_SIZE];
    raw[16..18].copy_from_slice(&event.etype.to_le_bytes());
    raw[18..20].copy_from_slice(&event.code.to_le_bytes());
    raw[20..24].copy_from_slice(&(event.value as u32).to_le_bytes());
    raw
}

#[allow(dead_code)]
pub fn write_input_event<W: Write>(w: &mut W, event: SynthEvent) -> std::io::Result<()> {
    w.write_all(&encode_input_event(event))
}

fn ioctl_set_int(fd: i32, request: usize, value: i32) -> Result<(), String> {
    extern "C" {
        fn ioctl(fd: i32, request: usize, arg: *mut u8) -> i32;
    }
    let r = unsafe { ioctl(fd, request, &value as *const i32 as *mut u8) };
    if r != 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

fn ioctl_ptr(fd: i32, request: usize, arg: *mut u8) -> Result<(), String> {
    extern "C" {
        fn ioctl(fd: i32, request: usize, arg: *mut u8) -> i32;
    }
    let r = unsafe { ioctl(fd, request, arg) };
    if r != 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(())
    }
}

pub fn build_uinput_setup(name: &str, vendor: u16, product: u16) -> [u8; UINPUT_SETUP_SIZE] {
    let mut buf = [0u8; UINPUT_SETUP_SIZE];
    buf[0..2].copy_from_slice(&BUS_USB.to_le_bytes());
    buf[2..4].copy_from_slice(&vendor.to_le_bytes());
    buf[4..6].copy_from_slice(&product.to_le_bytes());
    buf[6..8].copy_from_slice(&1u16.to_le_bytes());
    let label = name.as_bytes();
    let n = label.len().min(UINPUT_NAME_SIZE - 1);
    buf[8..8 + n].copy_from_slice(&label[..n]);
    buf
}

pub fn mouse_reader_retry_delay(failures: i64) -> Duration {
    let mut delay = Duration::from_secs(1);
    let mut attempt = 1;
    while attempt < failures && delay < Duration::from_secs(60) {
        delay *= 2;
        attempt += 1;
    }
    delay.min(Duration::from_secs(60))
}

/// Directory-change watcher for /dev/input. Tries inotify on the
/// directory first (event-driven, no polling); any inotify setup or
/// read failure falls back to a 250 ms snapshot poll. `wake`, when
/// given, is poked on every detected change so the manager loop can
/// block on a single channel.
pub fn watch_mouse_input_changes_with_wake(
    dev_root: &Path,
    _by_id_root: &Path,
    wake: Option<std::sync::mpsc::Sender<()>>,
) -> (std::sync::mpsc::Receiver<()>, Arc<AtomicBool>) {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    extern "C" {
        fn inotify_init1(flags: i32) -> i32;
        fn inotify_add_watch(fd: i32, pathname: *const u8, mask: u32) -> i32;
    }
    const WATCH_MASK: u32 = 0x0000_0100 // IN_CREATE
        | 0x0000_0200 // IN_DELETE
        | 0x0000_0004 // IN_ATTRIB
        | 0x0000_0080 // IN_MOVED_TO
        | 0x0000_0040; // IN_MOVED_FROM

    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let snapshot = |root: &Path| -> HashSet<String> {
        std::fs::read_dir(root)
            .map(|ents| {
                ents.flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let root = dev_root.to_path_buf();
    let stop2 = Arc::clone(&stop);
    // Baseline captured synchronously, before the thread spawns: a
    // device appearing between spawn and thread start must still be
    // reported (the post-attach comparison below catches it).
    let initial = snapshot(&root);
    std::thread::spawn(move || {
        let notify = |tx: &std::sync::mpsc::Sender<()>| -> bool {
            if tx.send(()).is_err() {
                return false;
            }
            if let Some(w) = &wake {
                let _ = w.send(());
            }
            true
        };
        // Inotify first: event-driven while it works.
        let mut inotify_file: Option<std::fs::File> = None;
        unsafe {
            // SAFETY: inotify_init1(IN_CLOEXEC | IN_NONBLOCK) — O_CLOEXEC
            // 0o2000000, O_NONBLOCK 0o4000 on Linux.
            let fd = inotify_init1(0o2000000 | 0o4000);
            if fd >= 0 {
                let cname = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap_or_default();
                if inotify_add_watch(fd, cname.as_ptr().cast(), WATCH_MASK) >= 0 {
                    // SAFETY: fd is a fresh inotify instance owned by this File.
                    inotify_file = Some(std::fs::File::from_raw_fd(fd));
                } else {
                    let _ = std::io::Error::last_os_error();
                    libc_close_fd(fd);
                }
            }
        }
        let inotify_was_active = inotify_file.is_some();
        if let Some(file) = inotify_file.as_ref() {
            use std::os::unix::io::AsRawFd;
            // Changes that landed before the watch attached produce no
            // event; compare against the caller-time baseline once.
            if snapshot(&root) != initial && !notify(&tx) {
                return;
            }
            let mut buffer = vec![0u8; 4096];
            let mut failed = false;
            while !stop2.load(Ordering::SeqCst) {
                let mut pfd = PollFd {
                    fd: file.as_raw_fd(),
                    events: 0x0001, // POLLIN
                    revents: 0,
                };
                // SAFETY: pfd is a valid single-element pollfd array;
                // the fd stays open (owned by `file`) throughout.
                let ready = unsafe { poll(&mut pfd, 1, 250) };
                if ready > 0 {
                    let mut file = file;
                    match file.read(&mut buffer) {
                        Ok(0) => {}
                        Ok(_) => {
                            if !notify(&tx) {
                                return;
                            }
                        }
                        Err(err)
                            if err.kind() == std::io::ErrorKind::Interrupted
                                || err.kind() == std::io::ErrorKind::WouldBlock =>
                        {
                            continue;
                        }
                        Err(_) => {
                            failed = true;
                            break;
                        }
                    }
                } else if ready < 0 {
                    let err = std::io::Error::last_os_error();
                    if err.kind() != std::io::ErrorKind::Interrupted {
                        failed = true;
                        break;
                    }
                }
            }
            if !failed {
                return;
            }
            // Read failure: fall through to the snapshot poll below.
        }
        // Fallback: snapshot poll. If inotify never engaged, the
        // caller-time baseline still applies; if it ran and then
        // failed, changes up to now were already notified, so the
        // baseline is a fresh snapshot.
        let mut prev = if inotify_was_active {
            snapshot(&root)
        } else {
            initial
        };
        loop {
            if stop2.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
            let cur = snapshot(&root);
            if cur != prev {
                prev = cur;
                if !notify(&tx) {
                    return;
                }
            }
        }
    });
    (rx, stop)
}

fn libc_close_fd(fd: i32) {
    extern "C" {
        fn close(fd: i32) -> i32;
    }
    // SAFETY: fd is a live descriptor owned by this call site.
    unsafe {
        close(fd);
    }
}

// ---------------------------------------------------------------------------
// manager

type OpenUinput = Arc<dyn Fn() -> Result<File, String> + Send + Sync>;
type OpenDevice = Arc<dyn Fn(&str) -> Result<File, String> + Send + Sync>;
type ClassifyFn =
    Arc<dyn Fn(&Path, &Path, &Path, &mut MouseInputFactsCache) -> Vec<MouseDevice> + Send + Sync>;
type ScheduleRetryFn = Arc<
    dyn Fn(Duration, MouseRetryWake, std::sync::mpsc::Sender<MouseRetryWake>, Arc<AtomicBool>)
        + Send
        + Sync,
>;
type LogFn = Arc<dyn Fn(String) + Send + Sync>;

#[derive(Clone)]
pub struct MouseRetryWake {
    pub id: String,
    pub generation: u64,
}

#[derive(Default)]
struct MouseRetryState {
    failures: i64,
    generation: u64,
    logged: bool,
    prompted: bool,
    waiting: bool,
}

struct Hooks {
    open_device: OpenDevice,
    classify: ClassifyFn,
    schedule_retry: ScheduleRetryFn,
    logf: LogFn,
}

enum MouseCmdKind {
    State,
    Map {
        device: String,
        button: u16,
        target: Option<MouseTarget>,
    },
    Capture {
        timeout: Duration,
    },
}

struct MouseCmd {
    kind: MouseCmdKind,
    reply: std::sync::mpsc::Sender<Result<Value, String>>,
}

struct ReaderHandle {
    cancel: Arc<AtomicBool>,
    sig: String,
}

pub struct MouseMapManager {
    topic: Arc<StateTopic>,
    sys_root: PathBuf,
    dev_root: PathBuf,
    by_id_root: PathBuf,
    settings_path: PathBuf,
    open_uinput: OpenUinput,
    hooks: Mutex<Hooks>,
    commands: Mutex<Option<std::sync::mpsc::Sender<MouseCmd>>>,
    /// Poked by every producer (commands, readers, deaths, watcher)
    /// so run_loop can block on one channel instead of polling four
    /// at 10 ms. Set by start() for the run's lifetime.
    wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    running: Arc<AtomicBool>,
    run_cancel: Arc<AtomicBool>,
    join: Mutex<Option<std::thread::JoinHandle<()>>>,
    initial_maps: Mutex<MouseMaps>,
}

fn default_open_uinput() -> Result<File, String> {
    std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| e.to_string())
}

fn default_schedule_retry(
    delay: Duration,
    wake: MouseRetryWake,
    retries: std::sync::mpsc::Sender<MouseRetryWake>,
    cancel: Arc<AtomicBool>,
) {
    std::thread::spawn(move || {
        let deadline = Instant::now() + delay;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            // 250 ms slices: cancellation latency is plenty at this
            // granularity and costs 40x fewer wakeups than 10 ms.
            let left = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(left.min(Duration::from_millis(250)));
        }
        let _ = retries.send(wake);
    });
}

impl MouseMapManager {
    pub fn new(
        topic: Arc<StateTopic>,
        sys_root: PathBuf,
        dev_root: PathBuf,
        by_id_root: PathBuf,
        settings_path: PathBuf,
        open_uinput: OpenUinput,
    ) -> MouseMapManager {
        let initial_maps = load_mouse_settings(&settings_path);
        let classify_root = (sys_root.clone(), dev_root.clone(), by_id_root.clone());
        MouseMapManager {
            topic,
            sys_root,
            dev_root,
            by_id_root,
            settings_path,
            open_uinput,
            hooks: Mutex::new(Hooks {
                open_device: Arc::new(|path: &str| {
                    std::fs::File::open(path).map_err(|e| e.to_string())
                }),
                classify: Arc::new(
                    move |_s: &Path, _d: &Path, _b: &Path, cache: &mut MouseInputFactsCache| {
                        classify_mouse_devices_cached(
                            &classify_root.0,
                            &classify_root.1,
                            &classify_root.2,
                            cache,
                        )
                    },
                ),
                schedule_retry: Arc::new(default_schedule_retry),
                logf: Arc::new(|msg: String| eprintln!("redku-shell: {msg}")),
            }),
            commands: Mutex::new(None),
            wake: Mutex::new(None),
            running: Arc::new(AtomicBool::new(false)),
            run_cancel: Arc::new(AtomicBool::new(false)),
            join: Mutex::new(None),
            initial_maps: Mutex::new(initial_maps),
        }
    }

    #[allow(dead_code)]
    pub fn seed_initial_map(&self, device: &str, code: &str, target: MouseTarget) {
        self.initial_maps
            .lock()
            .unwrap()
            .entry(device.to_string())
            .or_default()
            .insert(code.to_string(), target);
    }

    #[allow(dead_code)]
    pub fn with_hooks(
        &self,
        open_device: OpenDevice,
        classify: ClassifyFn,
        schedule_retry: ScheduleRetryFn,
        logf: LogFn,
    ) {
        let mut h = self.hooks.lock().unwrap();
        h.open_device = open_device;
        h.classify = classify;
        h.schedule_retry = schedule_retry;
        h.logf = logf;
    }

    pub fn start(self: &Arc<Self>) {
        if self.running.load(Ordering::SeqCst) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel::<MouseCmd>();
        let (wake_tx, wake_rx) = std::sync::mpsc::channel::<()>();
        *self.commands.lock().unwrap() = Some(tx);
        *self.wake.lock().unwrap() = Some(wake_tx.clone());
        self.running.store(true, Ordering::SeqCst);
        self.run_cancel.store(false, Ordering::SeqCst);
        let run_cancel = Arc::clone(&self.run_cancel);
        let this = Arc::clone(self);
        let handle = std::thread::spawn(move || {
            this.run_loop(rx, wake_rx, wake_tx, run_cancel);
        });
        *self.join.lock().unwrap() = Some(handle);
    }

    #[allow(dead_code)]
    pub fn stop(&self) {
        self.run_cancel.store(true, Ordering::SeqCst);
        if let Some(h) = self.join.lock().unwrap().take() {
            let _ = h.join();
        }
        self.running.store(false, Ordering::SeqCst);
    }

    fn send_cmd(&self, kind: MouseCmdKind) -> Result<Value, String> {
        let (reply_tx, reply_rx) = std::sync::mpsc::channel::<Result<Value, String>>();
        {
            let guard = self.commands.lock().unwrap();
            let Some(sender) = guard.as_ref() else {
                return Err("mouse remapper is not running".to_string());
            };
            if !self.running.load(Ordering::SeqCst) {
                return Err("mouse remapper is not running".to_string());
            }
            sender
                .send(MouseCmd {
                    kind,
                    reply: reply_tx,
                })
                .map_err(|_| "mouse remapper is not running".to_string())?;
        }
        if let Some(wake) = self.wake.lock().unwrap().as_ref() {
            let _ = wake.send(());
        }
        reply_rx
            .recv()
            .map_err(|_| "mouse remapper is not running".to_string())?
    }

    pub fn state(&self) -> Result<Value, String> {
        self.send_cmd(MouseCmdKind::State)
    }

    pub fn map_button(&self, args: &Value) -> Result<Value, String> {
        let device = args
            .get("device")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if device.is_empty() {
            return Err("device is required".to_string());
        }
        let button = args.get("button").and_then(Value::as_u64).unwrap_or(0);
        if button == 0 {
            return Err("button is required".to_string());
        }
        let target: Option<MouseTarget> = match args.get("target") {
            None | Some(Value::Null) => None,
            Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| e.to_string())?),
        };
        if let Some(t) = &target {
            validate_target(t)?;
        }
        self.send_cmd(MouseCmdKind::Map {
            device,
            button: button as u16,
            target,
        })
    }

    pub fn test_sequence(&self, args: &Value) -> Result<Value, String> {
        let Some(raw) = args.get("target") else {
            return Err("test target must be a sequence".to_string());
        };
        let target: MouseTarget = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
        if target.kind != "sequence" {
            return Err("test target must be a sequence".to_string());
        }
        validate_target(&target)?;
        let dev = MouseDevice {
            name: "Macro Test".to_string(),
            model: "Macro Test".to_string(),
            vendor: 1,
            product: 1,
            ..Default::default()
        };
        let iface = MouseInterface {
            keyboard: true,
            ..Default::default()
        };
        let clone = self.make_clone(&dev, &iface)?;
        let writer = Arc::new(LockedWriter {
            mu: Mutex::new(()),
            file: Mutex::new(Some(clone)),
        });
        let w = Arc::clone(&writer);
        let sink: super::mousemacro::MacroSink = Arc::new(move |e: SynthEvent| w.write_event(e));
        let executor = MouseMacroExecutor::new(sink, None);
        let done = executor.start(0, target);
        std::thread::spawn(move || {
            let _ = done.recv();
            executor.stop();
            destroy_clone_file(&writer);
        });
        Ok(json!({"started": true}))
    }

    pub fn capture(&self, args: &Value) -> Result<Value, String> {
        let mut timeout = Duration::from_secs(5);
        if let Some(ms) = args.get("timeoutMs").and_then(Value::as_i64) {
            if ms > 0 {
                timeout = Duration::from_millis(ms as u64);
            }
        }
        timeout = timeout.clamp(Duration::from_millis(100), Duration::from_secs(120));
        self.send_cmd(MouseCmdKind::Capture { timeout })?;
        Ok(json!({"armed": true}))
    }

    fn make_clone(&self, dev: &MouseDevice, iface: &MouseInterface) -> Result<File, String> {
        let ui = (self.open_uinput)()?;
        let fd = ui.as_raw_fd();
        let fail = |ui: File, e: String| -> Result<File, String> {
            drop(ui);
            Err(e)
        };
        if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_KEY as i32) {
            return fail(ui, e);
        }
        let mut keyset: HashSet<u16> = iface.keys.iter().copied().collect();
        for tok in CHORD_TOKENS {
            if let Some(c) = chord_key_code(tok) {
                keyset.insert(c);
            }
        }
        for code in keyset {
            if let Err(e) = ioctl_set_int(fd, UI_SET_KEYBIT, code as i32) {
                return fail(ui, e);
            }
        }
        if !iface.keyboard {
            if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_REL as i32) {
                return fail(ui, e);
            }
            for axis in [REL_X, REL_Y, REL_HWHEEL, REL_WHEEL, REL_DIAL] {
                if let Err(e) = ioctl_set_int(fd, UI_SET_RELBIT, axis as i32) {
                    return fail(ui, e);
                }
            }
        }
        if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_MSC as i32) {
            return fail(ui, e);
        }
        if let Err(e) = ioctl_set_int(fd, UI_SET_MSCBIT, MSC_SCAN as i32) {
            return fail(ui, e);
        }
        if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_SYN as i32) {
            return fail(ui, e);
        }
        let mut name = if dev.model.is_empty() {
            dev.name.clone()
        } else {
            dev.model.clone()
        };
        if iface.keyboard {
            name.push_str(" Side Grid");
        }
        let (vendor, product) = if dev.vendor == 0 || dev.product == 0 {
            sys_mouse_ids(Path::new(&iface.sys_device))
        } else {
            (dev.vendor, dev.product)
        };
        let mut setup = build_uinput_setup(&format!("Redku Mouse {name}"), vendor, product);
        if let Err(e) = ioctl_ptr(fd, UI_DEV_SETUP, setup.as_mut_ptr()) {
            return fail(ui, e);
        }
        if let Err(e) = ioctl_set_int(fd, UI_DEV_CREATE, 0) {
            return fail(ui, e);
        }
        Ok(ui)
    }

    fn run_loop(
        &self,
        commands: std::sync::mpsc::Receiver<MouseCmd>,
        wake_rx: std::sync::mpsc::Receiver<()>,
        wake_tx: std::sync::mpsc::Sender<()>,
        run_cancel: Arc<AtomicBool>,
    ) {
        let (events_tx, events_rx) = std::sync::mpsc::channel::<(String, u16)>();
        let (deaths_tx, deaths_rx) = std::sync::mpsc::channel::<(String, String, bool)>();
        let (retries_tx, retries_rx) = std::sync::mpsc::channel::<MouseRetryWake>();
        let mut readers: HashMap<String, ReaderHandle> = HashMap::new();
        let mut retries: HashMap<String, MouseRetryState> = HashMap::new();
        let mut cur_maps = self.initial_maps.lock().unwrap().clone();
        let mut cur_devices: Vec<MouseDevice> = Vec::new();
        let mut facts = MouseInputFactsCache::new();
        let mut capture_armed = false;
        let mut capture_deadline: Option<Instant> = None;
        let (watch_rx, watch_stop) = watch_mouse_input_changes_with_wake(
            &self.dev_root,
            &self.by_id_root,
            Some(wake_tx.clone()),
        );
        let mut last_poll = Instant::now();

        macro_rules! classify_now {
            () => {{
                let classify = Arc::clone(&self.hooks.lock().unwrap().classify);
                classify(&self.sys_root, &self.dev_root, &self.by_id_root, &mut facts)
            }};
        }

        macro_rules! reset_retries {
            () => {
                for state in retries.values_mut() {
                    state.generation += 1;
                }
                retries.clear();
            };
        }

        macro_rules! reconcile {
            () => {{
                let devices = classify_now!();
                let mut present: HashSet<String> = HashSet::new();
                let readers_wanted = capture_armed || !cur_maps.is_empty();
                for dev in &devices {
                    let codes_all = cur_maps
                        .get(&dev.id)
                        .map(|m| device_map_codes(m))
                        .unwrap_or_default();
                    for iface in &dev.interfaces {
                        let reader_id = format!("{}\u{0}{}", dev.id, iface.node);
                        if !readers_wanted {
                            continue;
                        }
                        present.insert(reader_id.clone());
                        let codes = mouse_interface_map(&codes_all, &iface.buttons);
                        let sig = mouse_code_map_sig(&codes);
                        if let Some(existing) = readers.get(&reader_id) {
                            if existing.sig == sig {
                                continue;
                            }
                            existing.cancel.store(true, Ordering::SeqCst);
                            readers.remove(&reader_id);
                        }
                        if retries.get(&reader_id).map(|r| r.waiting).unwrap_or(false) {
                            continue;
                        }
                        let cancel = Arc::new(AtomicBool::new(false));
                        readers.insert(
                            reader_id.clone(),
                            ReaderHandle {
                                cancel: Arc::clone(&cancel),
                                sig,
                            },
                        );
                        self.spawn_reader(
                            dev,
                            iface,
                            codes,
                            events_tx.clone(),
                            deaths_tx.clone(),
                            wake_tx.clone(),
                            reader_id,
                            cancel,
                            Arc::clone(&run_cancel),
                        );
                    }
                }
                let stale: Vec<String> = readers
                    .keys()
                    .filter(|id| !present.contains(*id))
                    .cloned()
                    .collect();
                for id in stale {
                    if let Some(r) = readers.remove(&id) {
                        r.cancel.store(true, Ordering::SeqCst);
                    }
                }
                let stale_r: Vec<String> = retries
                    .keys()
                    .filter(|id| !present.contains(*id))
                    .cloned()
                    .collect();
                for id in stale_r {
                    if let Some(s) = retries.get_mut(&id) {
                        s.generation += 1;
                    }
                    retries.remove(&id);
                }
                let changed = !mouse_devices_equal(&cur_devices, &devices);
                cur_devices = devices;
                changed
            }};
        }

        macro_rules! publish {
            ($pressed:expr) => {{
                let frame = mouse_frame_value(&cur_devices, &cur_maps, $pressed);
                self.topic.publish_json(&frame);
            }};
        }

        reconcile!();
        publish!(None);

        loop {
            if run_cancel.load(Ordering::SeqCst) {
                break;
            }
            // Block on the unified wake channel until the next
            // deadline (2 s fallback reconcile, capture deadline, or
            // a pending retry at 250 ms granularity). Every producer
            // pokes `wake`, so no event waits for a poll tick.
            let mut due = last_poll + Duration::from_secs(2);
            if capture_armed {
                if let Some(d) = capture_deadline {
                    due = due.min(d);
                }
            }
            if retries.values().any(|state| state.waiting) {
                due = due.min(Instant::now() + Duration::from_millis(250));
            }
            let wait = due.saturating_duration_since(Instant::now());
            match wake_rx.recv_timeout(wait) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
            // commands (drain all queued)
            while let Ok(cmd) = commands.try_recv() {
                match cmd.kind {
                    MouseCmdKind::State => {
                        reconcile!();
                        let _ =
                            cmd.reply
                                .send(Ok(mouse_frame_value(&cur_devices, &cur_maps, None)));
                    }
                    MouseCmdKind::Map {
                        device,
                        button,
                        target,
                    } => {
                        let next = patch_mouse_maps(&cur_maps, &device, button, target.as_ref());
                        match write_mouse_settings(&self.settings_path, &next) {
                            Ok(()) => {
                                cur_maps = next;
                                reset_retries!();
                                reconcile!();
                                publish!(None);
                                let _ = cmd.reply.send(Ok(mouse_frame_value(
                                    &cur_devices,
                                    &cur_maps,
                                    None,
                                )));
                            }
                            Err(e) => {
                                let _ = cmd.reply.send(Err(e));
                            }
                        }
                    }
                    MouseCmdKind::Capture { timeout } => {
                        capture_armed = true;
                        reset_retries!();
                        reconcile!();
                        capture_deadline = Some(Instant::now() + timeout);
                        let _ = cmd.reply.send(Ok(Value::Null));
                    }
                }
            }
            // input changes + fallback poll
            let mut had_change = false;
            while watch_rx.try_recv().is_ok() {
                had_change = true;
            }
            if had_change {
                reset_retries!();
                if reconcile!() {
                    publish!(None);
                }
            } else if last_poll.elapsed() >= Duration::from_secs(2) {
                last_poll = Instant::now();
                if reconcile!() {
                    publish!(None);
                }
            }
            // deaths
            while let Ok((id, err, ran)) = deaths_rx.try_recv() {
                if !readers.contains_key(&id) {
                    continue;
                }
                if let Some(r) = readers.remove(&id) {
                    r.cancel.store(true, Ordering::SeqCst);
                }
                let state = retries.entry(id.clone()).or_default();
                if !state.logged {
                    let node = id.split('\u{0}').nth(1).unwrap_or("");
                    let logf = Arc::clone(&self.hooks.lock().unwrap().logf);
                    logf(format!("mouse input unavailable: {node}: {err}"));
                    state.logged = true;
                }
                let delay = if ran && !state.prompted {
                    state.prompted = true;
                    state.failures = 0;
                    Duration::ZERO
                } else {
                    state.failures += 1;
                    mouse_reader_retry_delay(state.failures)
                };
                state.generation += 1;
                state.waiting = true;
                let wake = MouseRetryWake {
                    id: id.clone(),
                    generation: state.generation,
                };
                let schedule = Arc::clone(&self.hooks.lock().unwrap().schedule_retry);
                schedule(delay, wake, retries_tx.clone(), Arc::clone(&run_cancel));
            }
            while let Ok(wake) = retries_rx.try_recv() {
                let Some(state) = retries.get_mut(&wake.id) else {
                    continue;
                };
                if state.generation != wake.generation || !state.waiting {
                    continue;
                }
                state.waiting = false;
                reconcile!();
            }
            while let Ok((device, button)) = events_rx.try_recv() {
                if capture_armed {
                    capture_armed = false;
                    capture_deadline = None;
                    reconcile!();
                    publish!(Some(&MousePressed { device, button }));
                }
            }
            if capture_armed {
                if let Some(deadline) = capture_deadline {
                    if Instant::now() >= deadline {
                        capture_armed = false;
                        capture_deadline = None;
                        reconcile!();
                        publish!(Some(&MousePressed::default()));
                    }
                }
            }
        }
        watch_stop.store(true, Ordering::SeqCst);
        for r in readers.values() {
            r.cancel.store(true, Ordering::SeqCst);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_reader(
        &self,
        dev: &MouseDevice,
        iface: &MouseInterface,
        codes: HashMap<u16, MouseTarget>,
        events: std::sync::mpsc::Sender<(String, u16)>,
        deaths: std::sync::mpsc::Sender<(String, String, bool)>,
        wake: std::sync::mpsc::Sender<()>,
        reader_id: String,
        cancel: Arc<AtomicBool>,
        run_cancel: Arc<AtomicBool>,
    ) {
        let grab = !codes.is_empty();
        let dev = dev.clone();
        let iface = iface.clone();
        let open_device = Arc::clone(&self.hooks.lock().unwrap().open_device);
        let open_uinput = Arc::clone(&self.open_uinput);
        std::thread::spawn(move || {
            read_device_loop(
                dev,
                iface,
                grab,
                codes,
                events,
                deaths,
                wake,
                reader_id,
                cancel,
                run_cancel,
                open_device,
                open_uinput,
            );
        });
    }
}

struct LockedWriter {
    mu: Mutex<()>,
    file: Mutex<Option<File>>,
}

impl LockedWriter {
    fn write_event(&self, event: SynthEvent) -> Result<(), String> {
        let raw = encode_input_event(event);
        let _guard = self.mu.lock().unwrap();
        let slot = self.file.lock().unwrap();
        match slot.as_ref() {
            Some(f) => {
                let mut f = f;
                f.write_all(&raw).map_err(|e| e.to_string())
            }
            None => Err("uinput clone closed".to_string()),
        }
    }
    fn write_raw(&self, raw: &[u8]) -> Result<(), String> {
        let _guard = self.mu.lock().unwrap();
        let slot = self.file.lock().unwrap();
        match slot.as_ref() {
            Some(f) => {
                let mut f = f;
                f.write_all(raw).map_err(|e| e.to_string())
            }
            None => Err("uinput clone closed".to_string()),
        }
    }
}

fn destroy_clone_file(writer: &Arc<LockedWriter>) {
    let slot = writer.file.lock().unwrap();
    if let Some(f) = slot.as_ref() {
        let _ = ioctl_set_int(f.as_raw_fd(), UI_DEV_DESTROY, 0);
    }
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

#[allow(clippy::too_many_arguments)]
fn read_device_loop(
    dev: MouseDevice,
    iface: MouseInterface,
    grab: bool,
    codes: HashMap<u16, MouseTarget>,
    events: std::sync::mpsc::Sender<(String, u16)>,
    deaths: std::sync::mpsc::Sender<(String, String, bool)>,
    wake: std::sync::mpsc::Sender<()>,
    reader_id: String,
    cancel: Arc<AtomicBool>,
    run_cancel: Arc<AtomicBool>,
    open_device: OpenDevice,
    open_uinput: OpenUinput,
) {
    let signal_death = |deaths: &std::sync::mpsc::Sender<(String, String, bool)>,
                        id: &str,
                        err: &str,
                        ran: bool,
                        cancel: &Arc<AtomicBool>| {
        if !cancel.load(Ordering::SeqCst) {
            let _ = deaths.send((id.to_string(), err.to_string(), ran));
            let _ = wake.send(());
        }
    };
    let mut src = match open_device(&iface.node) {
        Ok(f) => f,
        Err(e) => {
            signal_death(&deaths, &reader_id, &e, false, &cancel);
            return;
        }
    };
    let mut writer: Option<Arc<LockedWriter>> = None;
    let mut sub: Option<MouseSubstitutor> = None;
    let mut macro_exec: Option<MouseMacroExecutor> = None;
    if grab {
        if let Err(e) = ioctl_set_int(src.as_raw_fd(), EV_IOC_GRAB, 1) {
            signal_death(&deaths, &reader_id, &e, false, &cancel);
            return;
        }
        match MouseSubstitutor::new(&codes) {
            Ok(s) => sub = Some(s),
            Err(e) => {
                signal_death(&deaths, &reader_id, &e, false, &cancel);
                return;
            }
        }
        let clone_file = match make_clone_with(&dev, &iface, &open_uinput) {
            Ok(f) => f,
            Err(e) => {
                signal_death(&deaths, &reader_id, &e, false, &cancel);
                return;
            }
        };
        let w = Arc::new(LockedWriter {
            mu: Mutex::new(()),
            file: Mutex::new(Some(clone_file)),
        });
        writer = Some(Arc::clone(&w));
        let sink: super::mousemacro::MacroSink = Arc::new(move |e: SynthEvent| w.write_event(e));
        macro_exec = Some(MouseMacroExecutor::new(sink, None));
    }
    let mut ran = false;
    let mut raw = [0u8; MOUSE_EVENT_SIZE];
    loop {
        if cancel.load(Ordering::SeqCst) || run_cancel.load(Ordering::SeqCst) {
            break;
        }
        let mut pfd = PollFd {
            fd: src.as_raw_fd(),
            events: 0x1,
            revents: 0,
        };
        let n = unsafe { poll(&mut pfd, 1, 200) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            signal_death(&deaths, &reader_id, "evdev poll failed", ran, &cancel);
            break;
        }
        if n == 0 {
            continue;
        }
        if pfd.revents & 0x18 != 0 {
            signal_death(
                &deaths,
                &reader_id,
                &format!("evdev poll failed (revents {:#x})", pfd.revents),
                ran,
                &cancel,
            );
            break;
        }
        if let Err(e) = src.read_exact(&mut raw) {
            signal_death(&deaths, &reader_id, &e.to_string(), ran, &cancel);
            break;
        }
        ran = true;
        let (etype, code, value) = decode_input_event(&raw);
        if etype == EV_KEY && value == 1 && mouse_code_in(&iface.buttons, code) {
            let _ = events.send((dev.id.clone(), code));
            let _ = wake.send(());
        }
        if !grab {
            continue;
        }
        if etype == EV_KEY {
            if let Some(target) = codes.get(&code) {
                if target.kind == "sequence" {
                    match value {
                        1 => {
                            if let Some(m) = &macro_exec {
                                let _ = m.start(code, target.clone());
                            }
                        }
                        0 => {
                            if let Some(m) = &macro_exec {
                                m.release(code, target.cancel_on_release);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            }
        }
        if let Some(s) = &mut sub {
            let (out, consumed) = s.apply(etype, code, value);
            if consumed {
                let mut failed = false;
                for e in out {
                    if let Some(w) = &writer {
                        if w.write_event(e).is_err() {
                            signal_death(&deaths, &reader_id, "uinput write failed", ran, &cancel);
                            failed = true;
                            break;
                        }
                    }
                }
                if failed {
                    break;
                }
                continue;
            }
        }
        if let Some(w) = &writer {
            if w.write_raw(&raw).is_err() {
                signal_death(&deaths, &reader_id, "uinput write failed", ran, &cancel);
                break;
            }
        }
    }
    if let Some(m) = &macro_exec {
        m.stop();
    }
    if let Some(w) = &writer {
        destroy_clone_file(w);
    }
}

fn make_clone_with(
    dev: &MouseDevice,
    iface: &MouseInterface,
    open_uinput: &OpenUinput,
) -> Result<File, String> {
    let ui = open_uinput()?;
    let fd = ui.as_raw_fd();
    let fail = |ui: File, e: String| -> Result<File, String> {
        drop(ui);
        Err(e)
    };
    if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_KEY as i32) {
        return fail(ui, e);
    }
    let mut keyset: HashSet<u16> = iface.keys.iter().copied().collect();
    for tok in CHORD_TOKENS {
        if let Some(c) = chord_key_code(tok) {
            keyset.insert(c);
        }
    }
    for code in keyset {
        if let Err(e) = ioctl_set_int(fd, UI_SET_KEYBIT, code as i32) {
            return fail(ui, e);
        }
    }
    if !iface.keyboard {
        if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_REL as i32) {
            return fail(ui, e);
        }
        for axis in [REL_X, REL_Y, REL_HWHEEL, REL_WHEEL, REL_DIAL] {
            if let Err(e) = ioctl_set_int(fd, UI_SET_RELBIT, axis as i32) {
                return fail(ui, e);
            }
        }
    }
    if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_MSC as i32) {
        return fail(ui, e);
    }
    if let Err(e) = ioctl_set_int(fd, UI_SET_MSCBIT, MSC_SCAN as i32) {
        return fail(ui, e);
    }
    if let Err(e) = ioctl_set_int(fd, UI_SET_EVBIT, EV_SYN as i32) {
        return fail(ui, e);
    }
    let mut name = if dev.model.is_empty() {
        dev.name.clone()
    } else {
        dev.model.clone()
    };
    if iface.keyboard {
        name.push_str(" Side Grid");
    }
    let (vendor, product) = if dev.vendor == 0 || dev.product == 0 {
        sys_mouse_ids(Path::new(&iface.sys_device))
    } else {
        (dev.vendor, dev.product)
    };
    let mut setup = build_uinput_setup(&format!("Redku Mouse {name}"), vendor, product);
    if let Err(e) = ioctl_ptr(fd, UI_DEV_SETUP, setup.as_mut_ptr()) {
        return fail(ui, e);
    }
    if let Err(e) = ioctl_set_int(fd, UI_DEV_CREATE, 0) {
        return fail(ui, e);
    }
    Ok(ui)
}

pub fn register_mouse_map(daemon: &Daemon) {
    let topic = daemon.register_event_topic("mouse");
    let manager = Arc::new(MouseMapManager::new(
        topic,
        PathBuf::from("/sys"),
        PathBuf::from("/dev/input"),
        PathBuf::from("/dev/input/by-id"),
        mouse_settings_path(),
        Arc::new(default_open_uinput),
    ));
    manager.start();
    // Retained for the daemon's life (the run thread holds this Arc).
    static MANAGER: OnceLock<Arc<MouseMapManager>> = OnceLock::new();
    let _ = MANAGER.set(Arc::clone(&manager));
    {
        let m = Arc::clone(&manager);
        daemon.register_call("mouse.state", move |_args: Value| m.state());
    }
    {
        let m = Arc::clone(&manager);
        daemon.register_call("mouse.map", move |args: Value| m.map_button(&args));
    }
    {
        let m = Arc::clone(&manager);
        daemon.register_call("mouse.test", move |args: Value| m.test_sequence(&args));
    }
    daemon.register_call("mouse.capture", move |args: Value| manager.capture(&args));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AOrd};

    #[test]
    fn bluetooth_mouse_id_is_stable_across_reconnects() {
        // The same peripheral reappearing on a new event node (and with
        // its address cased differently) keeps one id, so its button
        // mappings survive the reconnect.
        let candidate = |node: &str, uniq: &str| MouseInputCandidate {
            node: node.to_string(),
            bus: "bluetooth".to_string(),
            uniq: uniq.to_string(),
            vendor: 0x046d,
            product: 0xc52b,
            ..MouseInputCandidate::default()
        };
        let by_id = Path::new("/definitely/no/by-id-here");
        let a = mouse_device_id(by_id, &candidate("/dev/input/event13", "AA:BB:CC:DD:EE:FF"));
        let b = mouse_device_id(by_id, &candidate("/dev/input/event14", "aa:bb:cc:dd:ee:ff"));
        assert_eq!(a, b);
        assert!(a.starts_with("bt-046d-c52b-"), "{a}");
        assert_eq!(a.len(), "bt-046d-c52b-".len() + 24, "{a}");
        // A different peripheral gets a different id, and a non-BT
        // device without a by-id link falls back to its node name.
        let c = mouse_device_id(by_id, &candidate("/dev/input/event13", "11:22:33:44:55:66"));
        assert_ne!(a, c);
        let usb = MouseInputCandidate {
            node: "/dev/input/event7".to_string(),
            bus: "usb".to_string(),
            uniq: "aa:bb:cc:dd:ee:ff".to_string(),
            ..MouseInputCandidate::default()
        };
        assert_eq!(mouse_device_id(by_id, &usb), "event7");
    }

    fn tempdir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, AOrd::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-mouse-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn cap_key(bits: &[u16]) -> String {
        let max_word = bits.iter().map(|b| *b as usize / 64).max().unwrap_or(0);
        let mut words = vec![0u64; max_word + 1];
        for b in bits {
            words[*b as usize / 64] |= 1u64 << (*b as usize % 64);
        }
        words
            .iter()
            .rev()
            .map(|w| format!("{w:x}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn add_fake_input(
        sys_root: &Path,
        dev_root: &Path,
        event: &str,
        real_sub: &str,
        key: &str,
        name: &str,
        make_node: bool,
    ) {
        let real_dir = sys_root.join(real_sub);
        std::fs::create_dir_all(real_dir.join("capabilities")).unwrap();
        std::fs::write(real_dir.join("capabilities").join("key"), key).unwrap();
        std::fs::write(real_dir.join("name"), name).unwrap();
        let event_dir = sys_root.join("class").join("input").join(event);
        std::fs::create_dir_all(&event_dir).unwrap();
        std::os::unix::fs::symlink(&real_dir, event_dir.join("device")).unwrap();
        if make_node {
            std::fs::create_dir_all(dev_root).unwrap();
            std::fs::write(dev_root.join(event), "").unwrap();
        }
    }

    fn add_fake_usb(sys_root: &Path, sub: &str, vendor: &str, product: &str) {
        let dir = sys_root.join(sub);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("idVendor"), vendor).unwrap();
        std::fs::write(dir.join("idProduct"), product).unwrap();
    }

    #[test]
    fn classify_devices_cases() {
        let root = tempdir("classify");
        let sys_root = root.join("sys");
        let dev_root = root.join("dev").join("input");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        let mouse_key = cap_key(&[272, 273, 274, 275, 276, 286, 287, 704, 743]);
        add_fake_usb(&sys_root, "devices/pci0000/usb1/1-1", "046d", "c08b");
        add_fake_input(
            &sys_root,
            &dev_root,
            "event0",
            "devices/pci0000/usb1/1-1/1-1:1.0/input/input5",
            &mouse_key,
            "Logitech G502 Hero",
            true,
        );
        std::os::unix::fs::symlink(
            dev_root.join("event0"),
            by_id.join("usb-Logitech_G502-event-mouse"),
        )
        .unwrap();
        add_fake_input(
            &sys_root,
            &dev_root,
            "event6",
            "devices/pci0000/bluetooth/hci0/input11",
            &cap_key(&[272, 273]),
            "BT Mouse",
            true,
        );
        add_fake_input(
            &sys_root,
            &dev_root,
            "event1",
            "devices/pci0000/usb1/1-2/input6",
            &cap_key(&[30, 44, 28, 57, 704]),
            "AT Keyboard",
            true,
        );
        add_fake_input(
            &sys_root,
            &dev_root,
            "event2",
            "devices/platform/i2c/input7",
            &cap_key(&[272, 325]),
            "Synaptics TouchPad",
            true,
        );
        add_fake_input(
            &sys_root,
            &dev_root,
            "event3",
            "devices/virtual/input/input8",
            &cap_key(&[272, 273]),
            "Virtual core pointer",
            true,
        );
        add_fake_input(
            &sys_root,
            &dev_root,
            "event5",
            "devices/pci0000/usb1/1-3/input10",
            &cap_key(&[272, 273]),
            "Redku Mouse Logitech G502",
            true,
        );

        let got = classify_mouse_devices(&sys_root, &dev_root, &by_id);
        assert_eq!(got.len(), 2, "{got:?}");
        let logi = got
            .iter()
            .find(|d| d.id == "usb-Logitech_G502-event-mouse")
            .expect("logitech by-id");
        assert_eq!(logi.name, "Logitech G502 Hero");
        assert_eq!(logi.brand, "Logitech");
        assert_eq!(logi.model, "G502 Hero");
        assert_eq!(
            logi.labels.get("277").map(|s| s.as_str()),
            Some("DPI shift")
        );
        assert_eq!(logi.bus, "usb");
        assert_eq!(
            logi.buttons,
            vec![272, 273, 274, 275, 276, 286, 287, 704, 743]
        );
        let bt = got
            .iter()
            .find(|d| d.id == "event6")
            .expect("bt fallback id");
        assert_eq!(bt.bus, "bluetooth");
        assert!(bt.brand.is_empty() && bt.model.is_empty() && bt.labels.is_empty());
    }

    #[test]
    fn classify_pairs_mmo_side_grid() {
        let root = tempdir("mmo");
        let sys_root = root.join("sys");
        let dev_root = root.join("dev").join("input");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        add_fake_usb(&sys_root, "devices/pci0000/usb2/2-1", "1532", "00a7");
        add_fake_input(
            &sys_root,
            &dev_root,
            "event10",
            "devices/pci0000/usb2/2-1/2-1:1.0/input/input10",
            &cap_key(&[272, 273, 274, 275, 276]),
            "Razer Naga V2 Pro",
            true,
        );
        let side: Vec<u16> = vec![2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 30];
        add_fake_input(
            &sys_root,
            &dev_root,
            "event11",
            "devices/pci0000/usb2/2-1/2-1:1.1/input/input11",
            &cap_key(&side),
            "Razer Naga V2 Pro Keyboard",
            true,
        );
        add_fake_usb(&sys_root, "devices/pci0000/usb2/2-2", "1532", "00a7");
        add_fake_input(
            &sys_root,
            &dev_root,
            "event12",
            "devices/pci0000/usb2/2-2/2-2:1.0/input/input12",
            &cap_key(&[2, 3, 30]),
            "Separate keyboard",
            true,
        );

        let got = classify_mouse_devices(&sys_root, &dev_root, &by_id);
        assert_eq!(got.len(), 1, "{got:?}");
        let dev = &got[0];
        assert_eq!(dev.side_buttons, (2..=13).collect::<Vec<u16>>());
        assert_eq!(dev.interfaces.len(), 2);
        assert!(dev.interfaces[1].keyboard);
        assert!(!mouse_code_in(&dev.side_buttons, 30));
        assert!(mouse_code_in(&dev.interfaces[1].keys, 30));
        assert_eq!(dev.labels.get("2").map(|s| s.as_str()), Some("Side 1"));
        assert_eq!(dev.labels.get("13").map(|s| s.as_str()), Some("Side 12"));
    }

    #[test]
    fn virtual_pair_requires_opt_in() {
        let root = tempdir("virtual");
        let sys_root = root.join("sys");
        let dev_root = root.join("dev").join("input");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        add_fake_input(
            &sys_root,
            &dev_root,
            "event20",
            "devices/virtual/input/input20",
            &cap_key(&[272, 273, 274, 275, 276]),
            "Redku Test Mouse Razer Naga V2 Pro",
            true,
        );
        add_fake_input(
            &sys_root,
            &dev_root,
            "event21",
            "devices/virtual/input/input21",
            &cap_key(&[2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]),
            "Redku Test Mouse Razer Naga V2 Pro Keyboard",
            true,
        );
        for (i, phys) in ["usb-redku-naga/input0", "usb-redku-naga/input1"]
            .iter()
            .enumerate()
        {
            let dir = sys_root
                .join("devices")
                .join("virtual")
                .join("input")
                .join(format!("input{}", 20 + i));
            std::fs::write(dir.join("phys"), phys).unwrap();
            std::fs::create_dir_all(dir.join("id")).unwrap();
            std::fs::write(dir.join("id").join("vendor"), "1532").unwrap();
            std::fs::write(dir.join("id").join("product"), "00a7").unwrap();
        }
        let mut cache = MouseInputFactsCache::new();
        assert!(classify_with(&sys_root, &dev_root, &by_id, &mut cache, false).is_empty());
        let mut cache2 = MouseInputFactsCache::new();
        let got = classify_with(&sys_root, &dev_root, &by_id, &mut cache2, true);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].interfaces.len(), 2);
        assert_eq!(got[0].side_buttons.len(), 12);
    }

    #[test]
    fn facts_cache_invalidates_recreated_node() {
        let root = tempdir("cacheinv");
        let sys_root = root.join("sys");
        let dev_root = root.join("dev").join("input");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        add_fake_usb(&sys_root, "devices/pci0000/usb1/1-1", "046d", "c08b");
        add_fake_input(
            &sys_root,
            &dev_root,
            "event4",
            "devices/pci0000/usb1/1-1/1-1:1.0/input/input4",
            &cap_key(&[272, 273, 274, 275]),
            "Logitech G502 Hero",
            true,
        );
        let mut cache = MouseInputFactsCache::new();
        assert_eq!(
            classify_mouse_devices_cached(&sys_root, &dev_root, &by_id, &mut cache).len(),
            1
        );
        let cap_path =
            sys_root.join("devices/pci0000/usb1/1-1/1-1:1.0/input/input4/capabilities/key");
        std::fs::remove_file(&cap_path).unwrap();
        assert_eq!(
            classify_mouse_devices_cached(&sys_root, &dev_root, &by_id, &mut cache).len(),
            1,
            "unchanged node should reuse facts cache"
        );
        std::thread::sleep(Duration::from_millis(5));
        let node = dev_root.join("event4");
        std::fs::remove_file(&node).unwrap();
        std::fs::write(&node, "").unwrap();
        assert_eq!(
            classify_mouse_devices_cached(&sys_root, &dev_root, &by_id, &mut cache).len(),
            0,
            "recreated node must not inherit stale facts"
        );
    }

    #[test]
    fn input_watcher_reports_create_and_delete() {
        let dev_root = tempdir("watch");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        let (rx, stop) = watch_mouse_input_changes_with_wake(&dev_root, &by_id, None);
        let node = dev_root.join("event42");
        std::fs::write(&node, "").unwrap();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("create detected");
        std::fs::remove_file(&node).unwrap();
        rx.recv_timeout(Duration::from_secs(2))
            .expect("delete detected");
        stop.store(true, Ordering::SeqCst);
    }

    #[test]
    fn map_patch_persist_round_trip() {
        let path = tempdir("patch").join("mousemap.json");
        let mut maps: MouseMaps = HashMap::new();
        let chord = MouseTarget {
            kind: "chord".into(),
            keys: vec!["ctrl".into(), "c".into()],
            ..Default::default()
        };
        maps = patch_mouse_maps(&maps, "dev1", 275, Some(&chord));
        maps = patch_mouse_maps(
            &maps,
            "dev1",
            276,
            Some(&MouseTarget {
                kind: "button".into(),
                button: 273,
                ..Default::default()
            }),
        );
        maps = patch_mouse_maps(
            &maps,
            "dev1",
            277,
            Some(&MouseTarget {
                kind: "disabled".into(),
                ..Default::default()
            }),
        );
        let seq = MouseTarget {
            kind: "sequence".into(),
            repeat: 2,
            cancel_on_release: true,
            sequence: vec![
                MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["ctrl".into(), "c".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: 25,
                },
            ],
            ..Default::default()
        };
        maps = patch_mouse_maps(&maps, "dev1", 278, Some(&seq));
        write_mouse_settings(&path, &maps).unwrap();
        let loaded = load_mouse_settings(&path);
        assert_eq!(loaded, maps);
        let trimmed = patch_mouse_maps(&loaded, "dev1", 276, None);
        assert!(!trimmed["dev1"].contains_key("276"));
        assert_eq!(trimmed["dev1"].len(), 3);
        let trimmed = patch_mouse_maps(&trimmed, "dev1", 275, None);
        let trimmed = patch_mouse_maps(&trimmed, "dev1", 277, None);
        let trimmed = patch_mouse_maps(&trimmed, "dev1", 278, None);
        assert!(!trimmed.contains_key("dev1"));
    }

    #[test]
    fn substitution_chord_button_disabled() {
        let mut mapping: HashMap<u16, MouseTarget> = HashMap::new();
        mapping.insert(
            275,
            MouseTarget {
                kind: "chord".into(),
                keys: vec!["ctrl".into(), "c".into()],
                ..Default::default()
            },
        );
        mapping.insert(
            276,
            MouseTarget {
                kind: "button".into(),
                button: 273,
                ..Default::default()
            },
        );
        mapping.insert(
            277,
            MouseTarget {
                kind: "disabled".into(),
                ..Default::default()
            },
        );
        let mut sub = MouseSubstitutor::new(&mapping).unwrap();
        let (out, consumed) = sub.apply(EV_KEY, 275, 1);
        assert!(consumed);
        assert_eq!(
            out,
            vec![
                SynthEvent {
                    etype: EV_KEY,
                    code: 29,
                    value: 1
                },
                SynthEvent {
                    etype: EV_KEY,
                    code: 46,
                    value: 1
                },
            ]
        );
        let (out, consumed) = sub.apply(EV_KEY, 275, 0);
        assert!(consumed);
        assert_eq!(
            out,
            vec![
                SynthEvent {
                    etype: EV_KEY,
                    code: 46,
                    value: 0
                },
                SynthEvent {
                    etype: EV_KEY,
                    code: 29,
                    value: 0
                },
            ]
        );
        let (out, consumed) = sub.apply(EV_KEY, 276, 1);
        assert!(
            consumed
                && out
                    == vec![SynthEvent {
                        etype: EV_KEY,
                        code: 273,
                        value: 1
                    }]
        );
        let (out, consumed) = sub.apply(EV_KEY, 276, 0);
        assert!(
            consumed
                && out
                    == vec![SynthEvent {
                        etype: EV_KEY,
                        code: 273,
                        value: 0
                    }]
        );
        let (out, consumed) = sub.apply(EV_KEY, 277, 1);
        assert!(consumed && out.is_empty());
        let (out, consumed) = sub.apply(EV_KEY, 277, 0);
        assert!(consumed && out.is_empty());
        let (out, consumed) = sub.apply(EV_KEY, 280, 1);
        assert!(!consumed && out.is_empty());
        let (out, consumed) = sub.apply(EV_REL, REL_X, 5);
        assert!(!consumed && out.is_empty());
    }

    #[test]
    fn chord_and_target_validation() {
        assert!(validate_target(&MouseTarget {
            kind: "chord".into(),
            keys: vec!["ctrl".into(), "notakey".into()],
            ..Default::default()
        })
        .is_err());
        assert!(validate_target(&MouseTarget {
            kind: "weird".into(),
            ..Default::default()
        })
        .is_err());
        assert!(validate_target(&MouseTarget {
            kind: "button".into(),
            button: 0,
            ..Default::default()
        })
        .is_err());
        let mut bad: HashMap<u16, MouseTarget> = HashMap::new();
        bad.insert(
            275,
            MouseTarget {
                kind: "chord".into(),
                keys: vec!["ctrl".into(), "notakey".into()],
                ..Default::default()
            },
        );
        assert!(MouseSubstitutor::new(&bad).is_err());
    }

    #[test]
    fn sequence_execution_uses_delays_and_repeat() {
        let events: Arc<Mutex<Vec<(SynthEvent, Duration)>>> = Arc::new(Mutex::new(Vec::new()));
        let delays: Arc<Mutex<Vec<Duration>>> = Arc::new(Mutex::new(Vec::new()));
        let events2 = Arc::clone(&events);
        let elapsed = Arc::new(Mutex::new(Duration::ZERO));
        let elapsed2 = Arc::clone(&elapsed);
        let delays2 = Arc::clone(&delays);
        let wait: super::super::mousemacro::MacroWait =
            Arc::new(move |cancelled: &AtomicBool, delay: Duration| {
                delays2.lock().unwrap().push(delay);
                *elapsed2.lock().unwrap() += delay;
                !cancelled.load(Ordering::SeqCst)
            });
        let sink: super::super::mousemacro::MacroSink = Arc::new(move |e: SynthEvent| {
            let at = *elapsed.lock().unwrap();
            events2.lock().unwrap().push((e, at));
            Ok(())
        });
        let executor = MouseMacroExecutor::new(sink, Some(wait));
        let target = MouseTarget {
            kind: "sequence".into(),
            repeat: 2,
            sequence: vec![
                MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["ctrl".into(), "c".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: 25,
                },
                MouseMacroStep {
                    kind: "down".into(),
                    keys: vec!["shift".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "up".into(),
                    keys: vec!["shift".into()],
                    delay_ms: 0,
                },
            ],
            ..Default::default()
        };
        let done = executor.start(275, target);
        done.recv_timeout(Duration::from_secs(2))
            .expect("sequence finishes");
        executor.stop();
        assert_eq!(
            delays.lock().unwrap().clone(),
            vec![Duration::from_millis(25), Duration::from_millis(25)]
        );
        let ev = events.lock().unwrap();
        let key_events: Vec<SynthEvent> = ev
            .iter()
            .filter(|(e, _)| e.etype == EV_KEY)
            .map(|(e, _)| *e)
            .collect();
        let one = vec![
            SynthEvent {
                etype: EV_KEY,
                code: 29,
                value: 1,
            },
            SynthEvent {
                etype: EV_KEY,
                code: 46,
                value: 1,
            },
            SynthEvent {
                etype: EV_KEY,
                code: 46,
                value: 0,
            },
            SynthEvent {
                etype: EV_KEY,
                code: 29,
                value: 0,
            },
            SynthEvent {
                etype: EV_KEY,
                code: 42,
                value: 1,
            },
            SynthEvent {
                etype: EV_KEY,
                code: 42,
                value: 0,
            },
        ];
        let mut want = one.clone();
        want.extend(one);
        assert_eq!(key_events, want);
        let times: Vec<Duration> = ev
            .iter()
            .filter(|(e, _)| e.etype == EV_KEY)
            .map(|(_, t)| *t)
            .collect();
        assert_eq!(times[0], Duration::ZERO);
        assert_eq!(times[4], Duration::from_millis(25));
        assert_eq!(times[6], Duration::from_millis(25));
        assert_eq!(times[10], Duration::from_millis(50));
    }

    #[test]
    fn sequence_cancel_on_release_unwinds() {
        use std::sync::mpsc;
        let events: Arc<Mutex<Vec<SynthEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let (waiting_tx, waiting_rx) = mpsc::channel::<()>();
        let waiting_tx = Arc::new(Mutex::new(Some(waiting_tx)));
        let events2 = Arc::clone(&events);
        let wait: super::super::mousemacro::MacroWait =
            Arc::new(move |cancelled: &AtomicBool, _delay: Duration| {
                if let Some(tx) = waiting_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                while !cancelled.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(2));
                }
                false
            });
        let sink: super::super::mousemacro::MacroSink = Arc::new(move |e: SynthEvent| {
            events2.lock().unwrap().push(e);
            Ok(())
        });
        let executor = MouseMacroExecutor::new(sink, Some(wait));
        let target = MouseTarget {
            kind: "sequence".into(),
            cancel_on_release: true,
            sequence: vec![
                MouseMacroStep {
                    kind: "down".into(),
                    keys: vec!["ctrl".into()],
                    delay_ms: 0,
                },
                MouseMacroStep {
                    kind: "delay".into(),
                    keys: vec![],
                    delay_ms: 1000,
                },
                MouseMacroStep {
                    kind: "tap".into(),
                    keys: vec!["a".into()],
                    delay_ms: 0,
                },
            ],
            ..Default::default()
        };
        let done = executor.start(275, target.clone());
        waiting_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("sequence reaches delay");
        executor.release(275, target.cancel_on_release);
        done.recv_timeout(Duration::from_secs(2))
            .expect("sequence cancels");
        executor.stop();
        let key_events: Vec<SynthEvent> = events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.etype == EV_KEY)
            .copied()
            .collect();
        assert_eq!(
            key_events,
            vec![
                SynthEvent {
                    etype: EV_KEY,
                    code: 29,
                    value: 1
                },
                SynthEvent {
                    etype: EV_KEY,
                    code: 29,
                    value: 0
                },
            ]
        );
    }

    #[test]
    fn reader_retry_delay_caps() {
        assert_eq!(mouse_reader_retry_delay(1), Duration::from_secs(1));
        assert_eq!(mouse_reader_retry_delay(2), Duration::from_secs(2));
        assert_eq!(mouse_reader_retry_delay(6), Duration::from_secs(32));
        assert_eq!(mouse_reader_retry_delay(7), Duration::from_secs(60));
        assert_eq!(mouse_reader_retry_delay(20), Duration::from_secs(60));
    }

    fn fake_manager() -> (Arc<MouseMapManager>, PathBuf, PathBuf, PathBuf) {
        let root = tempdir("manager");
        let sys_root = root.join("sys");
        let dev_root = root.join("dev").join("input");
        let by_id = dev_root.join("by-id");
        std::fs::create_dir_all(&by_id).unwrap();
        add_fake_input(
            &sys_root,
            &dev_root,
            "event7",
            "devices/pci0000/usb1/1-7/input/input7",
            &cap_key(&[272, 273, 274]),
            "Test Mouse",
            true,
        );
        let manager = Arc::new(MouseMapManager::new(
            Arc::new(StateTopic::new()),
            sys_root.clone(),
            dev_root.clone(),
            by_id.clone(),
            root.join("mousemap.json"),
            Arc::new(|| Err("uinput must not open".to_string())),
        ));
        (manager, sys_root, dev_root, by_id)
    }

    #[test]
    fn manager_open_failure_backs_off_without_rescan_loop() {
        let (manager, _sys, _dev, _by) = fake_manager();
        // Seed a binding so readers are wanted.
        manager.seed_initial_map(
            "event7",
            "272",
            MouseTarget {
                kind: "button".into(),
                button: 273,
                ..Default::default()
            },
        );
        let opens = Arc::new(AtomicU64::new(0));
        let opens2 = Arc::clone(&opens);
        let logs = Arc::new(AtomicU64::new(0));
        let logs2 = Arc::clone(&logs);
        let scans = Arc::new(AtomicU64::new(0));
        let scans2 = Arc::clone(&scans);
        let (sched_tx, sched_rx) = std::sync::mpsc::channel::<(
            Duration,
            MouseRetryWake,
            std::sync::mpsc::Sender<MouseRetryWake>,
        )>();
        manager.with_hooks(
            Arc::new(move |path: &str| {
                opens2.fetch_add(1, AOrd::SeqCst);
                Err(format!("open {path}: permission denied"))
            }),
            {
                let scans3 = Arc::clone(&scans2);
                Arc::new(
                    move |s: &Path, d: &Path, b: &Path, cache: &mut MouseInputFactsCache| {
                        scans3.fetch_add(1, AOrd::SeqCst);
                        classify_mouse_devices_cached(s, d, b, cache)
                    },
                )
            },
            Arc::new(
                move |delay: Duration,
                      wake: MouseRetryWake,
                      retries: std::sync::mpsc::Sender<MouseRetryWake>,
                      _cancel: Arc<AtomicBool>| {
                    let _ = sched_tx.send((delay, wake, retries));
                },
            ),
            Arc::new(move |_msg: String| {
                logs2.fetch_add(1, AOrd::SeqCst);
            }),
        );
        manager.start();
        let (delay1, _wake1, _retries1) = sched_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("retry scheduled");
        assert_eq!(delay1, Duration::from_secs(1));
        assert_eq!(opens.load(AOrd::SeqCst), 1, "open attempts before retry");
        let scans_before = scans.load(AOrd::SeqCst);
        assert_eq!(scans_before, 1, "automatic reconciles before retry");
        assert_eq!(logs.load(AOrd::SeqCst), 1, "logged once per failure streak");
        for _ in 0..4 {
            manager.state().expect("state during backoff");
        }
        assert_eq!(
            opens.load(AOrd::SeqCst),
            1,
            "state reconciles bypassed backoff"
        );
        assert_eq!(
            scans.load(AOrd::SeqCst),
            5,
            "reconciles including state reads"
        );
        manager.stop();
    }

    #[test]
    fn manager_leaves_devices_closed_without_bindings() {
        let (manager, _s, _d, _b) = fake_manager();
        let opens = Arc::new(AtomicU64::new(0));
        let opens2 = Arc::clone(&opens);
        manager.with_hooks(
            Arc::new(move |_path: &str| {
                opens2.fetch_add(1, AOrd::SeqCst);
                Err("permission denied".to_string())
            }),
            Arc::new(classify_mouse_devices_cached),
            Arc::new(|_, _, _, _| {}),
            Arc::new(|_| {}),
        );
        manager.start();
        manager.state().expect("state");
        assert_eq!(
            opens.load(AOrd::SeqCst),
            0,
            "open attempts without bindings"
        );
        manager.stop();
    }
}
