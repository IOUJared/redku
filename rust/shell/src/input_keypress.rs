//! Keypress visualiser (keypress.go): evdev readers per keyboard,
//! source-isolated modifier composition, ordered event topic.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum KeyModifier {
    #[default]
    None,
    Ctrl,
    Alt,
    AltGr,
    Shift,
    Super,
}

pub const MODIFIER_DISPLAY_ORDER: [KeyModifier; 5] = [
    KeyModifier::Super,
    KeyModifier::Ctrl,
    KeyModifier::Alt,
    KeyModifier::AltGr,
    KeyModifier::Shift,
];

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyInfo {
    pub label: &'static str,
    pub shifted: &'static str,
    pub printable: bool,
    pub modifier: KeyModifier,
}

const fn k(label: &'static str) -> KeyInfo {
    KeyInfo {
        label,
        shifted: "",
        printable: false,
        modifier: KeyModifier::None,
    }
}
const fn kp(label: &'static str, shifted: &'static str) -> KeyInfo {
    KeyInfo {
        label,
        shifted,
        printable: true,
        modifier: KeyModifier::None,
    }
}
const fn m(label: &'static str, modifier: KeyModifier) -> KeyInfo {
    KeyInfo {
        label,
        shifted: "",
        printable: false,
        modifier,
    }
}

/// Linux input key codes -> display info (Go inputKeys table, verbatim).
pub fn key_for_code(code: u16) -> Option<KeyInfo> {
    Some(match code {
        1 => k("Esc"),
        2 => kp("1", "!"),
        3 => kp("2", "@"),
        4 => kp("3", "#"),
        5 => kp("4", "$"),
        6 => kp("5", "%"),
        7 => kp("6", "^"),
        8 => kp("7", "&"),
        9 => kp("8", "*"),
        10 => kp("9", "("),
        11 => kp("0", ")"),
        12 => kp("-", "_"),
        13 => kp("=", "+"),
        14 => k("Backspace"),
        15 => k("Tab"),
        16 => kp("Q", ""),
        17 => kp("W", ""),
        18 => kp("E", ""),
        19 => kp("R", ""),
        20 => kp("T", ""),
        21 => kp("Y", ""),
        22 => kp("U", ""),
        23 => kp("I", ""),
        24 => kp("O", ""),
        25 => kp("P", ""),
        26 => kp("[", "{"),
        27 => kp("]", "}"),
        28 => k("Enter"),
        29 => m("Ctrl", KeyModifier::Ctrl),
        30 => kp("A", ""),
        31 => kp("S", ""),
        32 => kp("D", ""),
        33 => kp("F", ""),
        34 => kp("G", ""),
        35 => kp("H", ""),
        36 => kp("J", ""),
        37 => kp("K", ""),
        38 => kp("L", ""),
        39 => kp(";", ":"),
        40 => kp("'", "\""),
        41 => kp("`", "~"),
        42 => m("Shift", KeyModifier::Shift),
        43 => kp("\\", "|"),
        44 => kp("Z", ""),
        45 => kp("X", ""),
        46 => kp("C", ""),
        47 => kp("V", ""),
        48 => kp("B", ""),
        49 => kp("N", ""),
        50 => kp("M", ""),
        51 => kp(",", "<"),
        52 => kp(".", ">"),
        53 => kp("/", "?"),
        54 => m("Shift", KeyModifier::Shift),
        55 => kp("Num ×", ""),
        56 => m("Alt", KeyModifier::Alt),
        57 => kp("Space", ""),
        58 => k("Caps Lock"),
        59 => k("F1"),
        60 => k("F2"),
        61 => k("F3"),
        62 => k("F4"),
        63 => k("F5"),
        64 => k("F6"),
        65 => k("F7"),
        66 => k("F8"),
        67 => k("F9"),
        68 => k("F10"),
        69 => k("Num Lock"),
        70 => k("Scroll Lock"),
        71 => kp("Num 7", ""),
        72 => kp("Num 8", ""),
        73 => kp("Num 9", ""),
        74 => kp("Num -", ""),
        75 => kp("Num 4", ""),
        76 => kp("Num 5", ""),
        77 => kp("Num 6", ""),
        78 => kp("Num +", ""),
        79 => kp("Num 1", ""),
        80 => kp("Num 2", ""),
        81 => kp("Num 3", ""),
        82 => kp("Num 0", ""),
        83 => kp("Num .", ""),
        87 => k("F11"),
        88 => k("F12"),
        96 => k("Num Enter"),
        97 => m("Ctrl", KeyModifier::Ctrl),
        98 => kp("Num /", ""),
        99 => k("Print Screen"),
        100 => m("AltGr", KeyModifier::AltGr),
        102 => k("Home"),
        103 => k("↑"),
        104 => k("PgUp"),
        105 => k("←"),
        106 => k("→"),
        107 => k("End"),
        108 => k("↓"),
        109 => k("PgDn"),
        110 => k("Insert"),
        111 => k("Delete"),
        113 => k("Mute"),
        114 => k("Volume −"),
        115 => k("Volume +"),
        116 => k("Power"),
        119 => k("Pause"),
        125 => m("Super", KeyModifier::Super),
        126 => m("Super", KeyModifier::Super),
        127 => k("Compose"),
        128 => k("Stop"),
        130 => k("Properties"),
        131 => k("Undo"),
        133 => k("Copy"),
        134 => k("Open"),
        135 => k("Paste"),
        136 => k("Find"),
        137 => k("Cut"),
        138 => k("Help"),
        139 => k("Menu"),
        140 => k("Calculator"),
        142 => k("Sleep"),
        143 => k("Wake"),
        155 => k("Mail"),
        156 => k("Bookmarks"),
        157 => k("Computer"),
        158 => k("Back"),
        159 => k("Forward"),
        163 => k("Next"),
        164 => k("Play / Pause"),
        165 => k("Previous"),
        166 => k("Media Stop"),
        172 => k("Home Page"),
        173 => k("Refresh"),
        207 => k("Play"),
        208 => k("Fast Forward"),
        212 => k("Camera"),
        215 => k("Email"),
        217 => k("Search"),
        224 => k("Brightness −"),
        225 => k("Brightness +"),
        226 => k("Media"),
        229 => k("Keyboard Light −"),
        230 => k("Keyboard Light +"),
        237 => k("Bluetooth"),
        238 => k("Wi-Fi"),
        248 => k("Mic Mute"),
        _ => return None,
    })
}

/// sysfs capabilities words, least-significant word first (Go big.Int bits).
pub fn parse_key_capabilities(raw: &str) -> Option<Vec<u64>> {
    let fields: Vec<&str> = raw.split_whitespace().collect();
    if fields.is_empty() {
        return None;
    }
    let mut words = Vec::with_capacity(fields.len());
    for f in &fields {
        words.push(u64::from_str_radix(f, 16).ok()?);
    }
    words.reverse();
    Some(words)
}

pub fn bits_has(words: &[u64], code: usize) -> bool {
    let wi = code / 64;
    wi < words.len() && (words[wi] >> (code % 64)) & 1 == 1
}

pub fn is_keyboard_capabilities(raw: &str) -> bool {
    let Some(bits) = parse_key_capabilities(raw) else {
        return false;
    };
    [28usize, 30, 44, 57].iter().all(|c| bits_has(&bits, *c))
}

pub fn normalize_keypress_mode(mode: &str) -> &'static str {
    if mode == "shortcuts" {
        "shortcuts"
    } else {
        "all"
    }
}

#[derive(Default, Clone, Copy)]
struct HeldModifier {
    count: i64,
    used: bool,
}

#[derive(Default)]
struct ModifierState {
    ctrl: HeldModifier,
    alt: HeldModifier,
    alt_gr: HeldModifier,
    shift: HeldModifier,
    super_: HeldModifier,
}

impl ModifierState {
    fn modifier(&mut self, which: KeyModifier) -> Option<&mut HeldModifier> {
        Some(match which {
            KeyModifier::Ctrl => &mut self.ctrl,
            KeyModifier::Alt => &mut self.alt,
            KeyModifier::AltGr => &mut self.alt_gr,
            KeyModifier::Shift => &mut self.shift,
            KeyModifier::Super => &mut self.super_,
            KeyModifier::None => return None,
        })
    }
    fn held(&self, which: KeyModifier) -> &HeldModifier {
        match which {
            KeyModifier::Ctrl => &self.ctrl,
            KeyModifier::Alt => &self.alt,
            KeyModifier::AltGr => &self.alt_gr,
            KeyModifier::Shift => &self.shift,
            KeyModifier::Super => &self.super_,
            KeyModifier::None => &self.ctrl,
        }
    }
}

pub fn modifier_label(which: KeyModifier) -> &'static str {
    match which {
        KeyModifier::Ctrl => "Ctrl",
        KeyModifier::Alt => "Alt",
        KeyModifier::AltGr => "AltGr",
        KeyModifier::Shift => "Shift",
        KeyModifier::Super => "Super",
        KeyModifier::None => "",
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeypressEvent {
    pub keys: Vec<String>,
    pub repeat: bool,
    pub state: String,
}

fn same_labels(a: &[String], b: &[String]) -> bool {
    a == b
}

#[derive(Default)]
pub struct KeyComposer {
    sources: HashMap<u64, ModifierState>,
    held: HashMap<(u64, u16), Vec<String>>,
}

impl KeyComposer {
    pub fn new() -> KeyComposer {
        KeyComposer::default()
    }

    fn source(&mut self, id: u64) -> &mut ModifierState {
        self.sources.entry(id).or_default()
    }

    pub fn remove_source(&mut self, id: u64) -> Vec<KeypressEvent> {
        self.sources.remove(&id);
        let mut removed: Vec<Vec<String>> = Vec::new();
        self.held.retain(|(src, _), labels| {
            if *src == id {
                removed.push(labels.clone());
                false
            } else {
                true
            }
        });
        let mut released: Vec<KeypressEvent> = Vec::new();
        for labels in removed {
            let still_held = self
                .held
                .values()
                .any(|active| same_labels(active, &labels));
            if still_held {
                continue;
            }
            if !released.iter().any(|e| same_labels(&e.keys, &labels)) {
                released.push(KeypressEvent {
                    keys: labels,
                    repeat: false,
                    state: "released".to_string(),
                });
            }
        }
        released
    }

    fn modifier_held(&self, which: KeyModifier) -> bool {
        self.sources.values().any(|s| s.held(which).count > 0)
    }

    fn append_modifiers(&mut self, keys: &mut Vec<String>, mark_used: bool) {
        for which in MODIFIER_DISPLAY_ORDER {
            let mut down = false;
            for source in self.sources.values_mut() {
                if let Some(held) = source.modifier(which) {
                    if held.count == 0 {
                        continue;
                    }
                    down = true;
                    if mark_used {
                        held.used = true;
                    }
                }
            }
            if down {
                keys.push(modifier_label(which).to_string());
            }
        }
    }

    fn shortcut_held(&self) -> bool {
        self.sources
            .values()
            .any(|s| s.ctrl.count > 0 || s.alt.count > 0 || s.super_.count > 0)
    }

    pub fn handle_source(
        &mut self,
        source_id: u64,
        code: u16,
        value: i32,
        mode: &str,
    ) -> Option<KeypressEvent> {
        let key = key_for_code(code)?;
        if !(0..=2).contains(&value) {
            return None;
        }
        self.source(source_id);
        if key.modifier != KeyModifier::None {
            let src = self.sources.get_mut(&source_id)?;
            let held = src.modifier(key.modifier)?;
            match value {
                1 => {
                    if held.count == 0 {
                        held.used = false;
                    }
                    held.count += 1;
                }
                0 => {
                    if held.count == 0 {
                        return None;
                    }
                    let was_standalone = held.count == 1 && !held.used;
                    held.count -= 1;
                    if held.count == 0 {
                        held.used = false;
                    }
                    if was_standalone {
                        return Some(KeypressEvent {
                            keys: vec![key.label.to_string()],
                            repeat: false,
                            state: "tap".to_string(),
                        });
                    }
                }
                _ => {}
            }
            return None;
        }
        let id = (source_id, code);
        if value == 0 {
            let keys = self.held.remove(&id)?;
            if self.held.values().any(|active| same_labels(active, &keys)) {
                return None;
            }
            return Some(KeypressEvent {
                keys,
                repeat: false,
                state: "released".to_string(),
            });
        }
        if let Some(keys) = self.held.get(&id) {
            if value != 2 {
                return None;
            }
            return Some(KeypressEvent {
                keys: keys.clone(),
                repeat: true,
                state: "pressed".to_string(),
            });
        }
        let mut label = key.label.to_string();
        if !key.shifted.is_empty() && self.modifier_held(KeyModifier::Shift) {
            label = key.shifted.to_string();
        }
        let shortcut = self.shortcut_held();
        let mut keys: Vec<String> = Vec::new();
        self.append_modifiers(&mut keys, true);
        if normalize_keypress_mode(mode) == "shortcuts" && key.printable && !shortcut {
            return None;
        }
        keys.push(label);
        self.held.insert(id, keys.clone());
        Some(KeypressEvent {
            keys,
            repeat: value == 2,
            state: "pressed".to_string(),
        })
    }

    #[allow(dead_code)]
    pub fn handle(&mut self, code: u16, value: i32, mode: &str) -> Option<KeypressEvent> {
        self.handle_source(0, code, value, mode)
    }
}

pub const LINUX_INPUT_EVENT_SIZE: usize = 24;
pub const EV_KEY: u16 = 1;
pub const EV_IOCS_CLOCK_ID: usize = 0x400445a0;
pub const KEY_EVENT_REORDER_DELAY: Duration = Duration::from_millis(8);

#[derive(Clone, Debug, Default)]
pub struct LinuxKeyEvent {
    pub code: u16,
    pub value: i32,
    pub timestamp_us: i64,
}

pub fn decode_linux_input_event(raw: &[u8]) -> Option<LinuxKeyEvent> {
    if raw.len() != LINUX_INPUT_EVENT_SIZE {
        return None;
    }
    let u16le = |at: usize| u16::from_le_bytes([raw[at], raw[at + 1]]);
    let u32le = |at: usize| u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
    let u64le = |at: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&raw[at..at + 8]);
        u64::from_le_bytes(b)
    };
    if u16le(16) != EV_KEY {
        return None;
    }
    Some(LinuxKeyEvent {
        code: u16le(18),
        value: u32le(20) as i32,
        timestamp_us: (u64le(0) as i64) * 1_000_000 + u64le(8) as i64,
    })
}

pub fn monotonic_timestamp_us() -> i64 {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clk: i32, ts: *mut Timespec) -> i32;
    }
    let mut ts = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { clock_gettime(1, &mut ts) } != 0 {
        return 0;
    }
    ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
}

fn ioctl_set_pointer_int(fd: i32, request: usize, value: i32) -> Result<(), String> {
    extern "C" {
        fn ioctl(fd: i32, request: usize, arg: *mut u8) -> i32;
    }
    let r = unsafe { ioctl(fd, request, &value as *const i32 as *mut u8) };
    if r != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

pub fn configure_key_event_clock(file: &std::fs::File) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::io::AsRawFd;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.file_type().is_char_device() {
        return Ok(());
    }
    // CLOCK_MONOTONIC = 1
    ioctl_set_pointer_int(file.as_raw_fd(), EV_IOCS_CLOCK_ID, 1)
}

pub fn keyboard_event_paths(sys_root: &Path, dev_root: &Path) -> Result<Vec<String>, String> {
    let entries = std::fs::read_dir(sys_root).map_err(|e| e.to_string())?;
    let mut paths = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with("event") {
            continue;
        }
        let raw = std::fs::read_to_string(
            sys_root
                .join(&name)
                .join("device")
                .join("capabilities")
                .join("key"),
        )
        .unwrap_or_default();
        if !is_keyboard_capabilities(&raw) {
            continue;
        }
        let dev_path = dev_root.join(&name);
        if dev_path.exists() {
            paths.push(dev_path.to_string_lossy().to_string());
        }
    }
    Ok(paths)
}

pub fn decode_keypress_configure(args: &Value) -> Result<(bool, String), String> {
    let enabled = match args.get("enabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("enabled must be a bool".to_string()),
    };
    let mode = match args.get("mode") {
        None | Some(Value::Null) => "all".to_string(),
        Some(Value::String(s)) => normalize_keypress_mode(s).to_string(),
        Some(_) => return Err("mode must be a string".to_string()),
    };
    Ok((enabled, mode))
}

#[derive(Clone, Debug)]
pub struct KeypressFrame {
    pub status: String,
    pub keys: Vec<String>,
    pub repeat: bool,
    pub state: String,
    pub serial: u64,
    pub time: i64,
    pub error: String,
}

impl KeypressFrame {
    pub fn to_value(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("status".into(), json!(self.status));
        m.insert("keys".into(), json!(self.keys));
        if self.repeat {
            m.insert("repeat".into(), json!(true));
        }
        if !self.state.is_empty() {
            m.insert("state".into(), json!(self.state));
        }
        if self.serial != 0 {
            m.insert("serial".into(), json!(self.serial));
        }
        if self.time != 0 {
            m.insert("time".into(), json!(self.time));
        }
        if !self.error.is_empty() {
            m.insert("error".into(), json!(self.error));
        }
        Value::Object(m)
    }
}

pub fn marshal_keypress_event(event: &KeypressEvent, now_ms: i64, serial: u64) -> Vec<u8> {
    let frame = KeypressFrame {
        status: "ready".to_string(),
        keys: event.keys.clone(),
        repeat: event.repeat,
        state: event.state.clone(),
        serial,
        time: now_ms,
        error: String::new(),
    };
    serde_json::to_vec(&frame.to_value()).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeypressSettings {
    #[serde(rename = "theme")]
    pub theme: String,
    #[serde(rename = "mode")]
    pub mode: String,
    #[serde(rename = "px", skip_serializing_if = "Option::is_none")]
    pub px: Option<f64>,
    #[serde(rename = "py", skip_serializing_if = "Option::is_none")]
    pub py: Option<f64>,
    #[serde(rename = "monitor", skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
}

impl Default for KeypressSettings {
    fn default() -> Self {
        KeypressSettings {
            theme: "dark".to_string(),
            mode: "all".to_string(),
            px: None,
            py: None,
            monitor: None,
        }
    }
}

impl KeypressSettings {
    /// Go marshals monitor with omitempty but px/py with pointers: when
    /// placement is set monitor may be "" and is dropped; normalize to
    /// the frame shape: emit monitor only when non-empty.
    pub fn to_value(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("theme".into(), json!(self.theme));
        m.insert("mode".into(), json!(self.mode));
        if let Some(px) = self.px {
            m.insert("px".into(), json!(px));
        }
        if let Some(py) = self.py {
            m.insert("py".into(), json!(py));
        }
        if let Some(mon) = &self.monitor {
            if !mon.is_empty() {
                m.insert("monitor".into(), json!(mon));
            }
        }
        Value::Object(m)
    }
}

pub fn keypress_settings_path() -> PathBuf {
    let dir = crate::nightlight::config_dir();
    if dir.as_os_str().is_empty() {
        return PathBuf::new();
    }
    dir.join("keypresses.json")
}

pub fn load_keypress_settings(path: &Path) -> KeypressSettings {
    let mut settings = KeypressSettings::default();
    let Ok(body) = std::fs::read(path) else {
        return settings;
    };
    let Ok(saved) = serde_json::from_slice::<Value>(&body) else {
        return settings;
    };
    if let Some(t) = saved.get("theme").and_then(Value::as_str) {
        if t == "dark" || t == "light" {
            settings.theme = t.to_string();
        }
    }
    if let Some(m) = saved.get("mode").and_then(Value::as_str) {
        if m == "all" || m == "shortcuts" {
            settings.mode = m.to_string();
        }
    }
    if let (Some(px), Some(py)) = (
        saved.get("px").and_then(Value::as_f64),
        saved.get("py").and_then(Value::as_f64),
    ) {
        settings.px = Some(px);
        settings.py = Some(py);
        settings.monitor = saved
            .get("monitor")
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    settings
}

pub fn write_keypress_settings(path: &Path, settings: &KeypressSettings) -> Result<(), String> {
    if path.as_os_str().is_empty() {
        return Err("keypress settings path is unavailable".to_string());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string(&settings.to_value()).map_err(|e| e.to_string())?;
    let tmp = crate::nightlight::tmp_path(path);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        f.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[derive(Deserialize, Default)]
struct KeypressSettingsPatch {
    #[serde(rename = "theme")]
    theme: Option<String>,
    #[serde(rename = "mode")]
    mode: Option<String>,
    #[serde(rename = "px")]
    px: Option<f64>,
    #[serde(rename = "py")]
    py: Option<f64>,
    #[serde(rename = "monitor")]
    monitor: Option<String>,
    #[serde(rename = "resetPlacement", default)]
    reset_placement: bool,
}

#[derive(Clone, Debug)]
pub struct KeyDeviceMessage {
    pub path: String,
    pub reader_id: u64,
    pub opened: bool,
    pub has_event: bool,
    pub event: LinuxKeyEvent,
    pub timestamp_us: i64,
    pub err: Option<String>,
}

pub fn insert_ordered_key_message(pending: &mut Vec<KeyDeviceMessage>, message: KeyDeviceMessage) {
    pending.push(message);
    let mut i = pending.len();
    while i > 1 {
        let current = pending[i - 1].timestamp_us;
        let previous = pending[i - 2].timestamp_us;
        if current == 0 || previous == 0 || current >= previous {
            break;
        }
        pending.swap(i - 1, i - 2);
        i -= 1;
    }
}

pub fn append_key_device_batch(pending: &mut Vec<KeyDeviceMessage>, message: KeyDeviceMessage) {
    insert_ordered_key_message(pending, message);
}

pub struct KeyDeviceReader {
    pub id: u64,
    pub cancel: Arc<AtomicBool>,
    pub opened: bool,
    pub removing: bool,
}

pub fn healthy_key_device_count(active: &HashMap<String, KeyDeviceReader>) -> usize {
    active.values().filter(|r| r.opened && !r.removing).count()
}

pub fn key_device_removal_frame(err: Option<&str>, remaining: usize) -> KeypressFrame {
    if remaining > 0 {
        return KeypressFrame {
            status: "ready".to_string(),
            keys: Vec::new(),
            repeat: false,
            state: String::new(),
            serial: 0,
            time: 0,
            error: String::new(),
        };
    }
    let message = match err {
        Some(e) => format!("Cannot read keyboard input: {e}"),
        None => "No keyboard input device found".to_string(),
    };
    KeypressFrame {
        status: "error".to_string(),
        keys: Vec::new(),
        repeat: false,
        state: String::new(),
        serial: 0,
        time: 0,
        error: message,
    }
}

struct ManagerInner {
    cancel: Option<Arc<AtomicBool>>,
    enabled: bool,
    mode: String,
    settings: KeypressSettings,
    generation: u64,
    event_serial: u64,
}

pub struct KeypressManager {
    topic: Arc<StateTopic>,
    sys_root: PathBuf,
    dev_root: PathBuf,
    settings_path: PathBuf,
    inner: Arc<Mutex<ManagerInner>>,
}

impl KeypressManager {
    pub fn new(
        topic: Arc<StateTopic>,
        sys_root: PathBuf,
        dev_root: PathBuf,
        settings_path: PathBuf,
    ) -> KeypressManager {
        let settings = load_keypress_settings(&settings_path);
        let mode = settings.mode.clone();
        KeypressManager {
            topic,
            sys_root,
            dev_root,
            settings_path,
            inner: Arc::new(Mutex::new(ManagerInner {
                cancel: None,
                enabled: false,
                mode,
                settings,
                generation: 0,
                event_serial: 0,
            })),
        }
    }

    pub fn current_mode(&self) -> String {
        self.inner.lock().unwrap().mode.clone()
    }

    pub fn configure(&self, enabled: bool, mode: &str) {
        let mode = normalize_keypress_mode(mode).to_string();
        let (started, generation, quiet) = {
            let mut inner = self.inner.lock().unwrap();
            inner.mode = mode.clone();
            inner.enabled = enabled;
            let quiet = !enabled;
            let (started, generation) = self.restart_locked(&mut inner);
            (started, generation, quiet)
        };
        if started {
            self.publish(
                generation,
                KeypressFrame {
                    status: "starting".to_string(),
                    keys: Vec::new(),
                    repeat: false,
                    state: String::new(),
                    serial: 0,
                    time: 0,
                    error: String::new(),
                },
            );
        } else if quiet {
            self.publish_disabled();
        }
    }

    fn restart_locked(&self, inner: &mut ManagerInner) -> (bool, u64) {
        let want = inner.enabled;
        if want == inner.cancel.is_some() {
            return (false, 0);
        }
        if !want {
            if let Some(c) = inner.cancel.take() {
                c.store(true, Ordering::SeqCst);
            }
            return (false, 0);
        }
        inner.generation += 1;
        let generation = inner.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        inner.cancel = Some(Arc::clone(&cancel));
        let shared = Arc::clone(&self.inner);
        let topic = Arc::clone(&self.topic);
        let sys_root = self.sys_root.clone();
        let dev_root = self.dev_root.clone();
        std::thread::spawn(move || {
            run_loop(shared, topic, sys_root, dev_root, cancel, generation);
        });
        (true, generation)
    }

    pub fn patch_settings(&self, args: &Value) -> Result<KeypressSettings, String> {
        let patch: KeypressSettingsPatch =
            serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
        if let Some(t) = &patch.theme {
            if t != "dark" && t != "light" {
                return Err("theme must be dark or light".to_string());
            }
        }
        if let Some(m) = &patch.mode {
            if m != "all" && m != "shortcuts" {
                return Err("mode must be all or shortcuts".to_string());
            }
        }
        if patch.px.is_none() != patch.py.is_none() {
            return Err("px and py must be set together".to_string());
        }
        if patch.reset_placement && patch.px.is_some() {
            return Err("placement cannot be set and reset together".to_string());
        }
        let mut inner = self.inner.lock().unwrap();
        let mut next = inner.settings.clone();
        if let Some(t) = &patch.theme {
            next.theme = t.clone();
        }
        if let Some(m) = &patch.mode {
            next.mode = m.clone();
        }
        if patch.reset_placement {
            next.px = None;
            next.py = None;
            next.monitor = None;
        } else if let (Some(px), Some(py)) = (patch.px, patch.py) {
            next.px = Some(px);
            next.py = Some(py);
            if let Some(mon) = &patch.monitor {
                next.monitor = Some(mon.clone());
            }
        }
        write_keypress_settings(&self.settings_path, &next)?;
        inner.settings = next.clone();
        if patch.mode.is_some() {
            inner.mode = next.mode.clone();
        }
        Ok(next)
    }

    fn publish(&self, generation: u64, frame: KeypressFrame) {
        let current = {
            let inner = self.inner.lock().unwrap();
            inner.enabled && inner.generation == generation
        };
        if !current {
            return;
        }
        self.topic.publish_json(&frame.to_value());
    }

    fn publish_disabled(&self) {
        let frame = KeypressFrame {
            status: "disabled".to_string(),
            keys: Vec::new(),
            repeat: false,
            state: String::new(),
            serial: 0,
            time: 0,
            error: String::new(),
        };
        self.topic.publish_json(&frame.to_value());
    }
}

// ---------------------------------------------------------------------------
// device readers + run loop (Go keypressManager.run / readKeyDevice)

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

fn poll_readable(fd: i32, timeout_ms: i32) -> bool {
    let mut pfd = PollFd {
        fd,
        events: 0x1,
        revents: 0,
    };
    let r = unsafe { poll(&mut pfd, 1, timeout_ms) };
    r > 0 && pfd.revents != 0
}

pub fn read_key_device(
    run_cancel: Arc<AtomicBool>,
    device_cancel: Arc<AtomicBool>,
    path: String,
    reader_id: u64,
    tx: std::sync::mpsc::SyncSender<KeyDeviceMessage>,
) {
    use std::os::unix::io::AsRawFd;
    let send = |msg: KeyDeviceMessage, tx: &std::sync::mpsc::SyncSender<KeyDeviceMessage>| {
        if run_cancel.load(Ordering::SeqCst) {
            return;
        }
        let _ = tx.send(msg);
    };
    let mut file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => {
            send(
                KeyDeviceMessage {
                    path,
                    reader_id,
                    opened: false,
                    has_event: false,
                    event: LinuxKeyEvent::default(),
                    timestamp_us: monotonic_timestamp_us(),
                    err: Some(e.to_string()),
                },
                &tx,
            );
            return;
        }
    };
    if let Err(e) = configure_key_event_clock(&file) {
        send(
            KeyDeviceMessage {
                path,
                reader_id,
                opened: false,
                has_event: false,
                event: LinuxKeyEvent::default(),
                timestamp_us: monotonic_timestamp_us(),
                err: Some(e),
            },
            &tx,
        );
        return;
    }
    send(
        KeyDeviceMessage {
            path: path.clone(),
            reader_id,
            opened: true,
            has_event: false,
            event: LinuxKeyEvent::default(),
            timestamp_us: monotonic_timestamp_us(),
            err: None,
        },
        &tx,
    );
    let fd = file.as_raw_fd();
    let mut raw = [0u8; LINUX_INPUT_EVENT_SIZE];
    loop {
        if device_cancel.load(Ordering::SeqCst) || run_cancel.load(Ordering::SeqCst) {
            send(
                KeyDeviceMessage {
                    path,
                    reader_id,
                    opened: false,
                    has_event: false,
                    event: LinuxKeyEvent::default(),
                    timestamp_us: monotonic_timestamp_us(),
                    err: None,
                },
                &tx,
            );
            return;
        }
        if !poll_readable(fd, 200) {
            continue;
        }
        match file.read_exact(&mut raw) {
            Ok(()) => {}
            Err(e) => {
                let cancelled = device_cancel.load(Ordering::SeqCst);
                let err = if cancelled || e.kind() == std::io::ErrorKind::UnexpectedEof {
                    None
                } else {
                    Some(e.to_string())
                };
                send(
                    KeyDeviceMessage {
                        path,
                        reader_id,
                        opened: false,
                        has_event: false,
                        event: LinuxKeyEvent::default(),
                        timestamp_us: monotonic_timestamp_us(),
                        err,
                    },
                    &tx,
                );
                return;
            }
        }
        let Some(event) = decode_linux_input_event(&raw) else {
            continue;
        };
        let ts = event.timestamp_us;
        send(
            KeyDeviceMessage {
                path: path.clone(),
                reader_id,
                opened: false,
                has_event: true,
                event,
                timestamp_us: ts,
                err: None,
            },
            &tx,
        );
    }
}

fn kp_publish(
    shared: &Mutex<ManagerInner>,
    topic: &StateTopic,
    generation: u64,
    frame: &KeypressFrame,
) {
    let current = {
        let inner = shared.lock().unwrap();
        inner.enabled && inner.generation == generation
    };
    if current {
        topic.publish_json(&frame.to_value());
    }
}

fn run_loop(
    shared: Arc<Mutex<ManagerInner>>,
    topic: Arc<StateTopic>,
    sys_root: PathBuf,
    dev_root: PathBuf,
    run_cancel: Arc<AtomicBool>,
    generation: u64,
) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<KeyDeviceMessage>(80);
    let mut active: HashMap<String, KeyDeviceReader> = HashMap::new();
    let mut composer = KeyComposer::new();
    let mut next_reader_id: u64 = 0;
    let mut pending: Vec<KeyDeviceMessage> = Vec::new();
    let mut reorder_at: Option<Instant> = None;
    let mut batch_removal = false;
    let mut batch_err: Option<String> = None;
    let mut last_refresh: Instant;

    let mut publish_event =
        |shared: &Arc<Mutex<ManagerInner>>, topic: &Arc<StateTopic>, event: &KeypressEvent| {
            let (current, serial) = {
                let mut inner = shared.lock().unwrap();
                let current = inner.enabled && inner.generation == generation;
                if current {
                    inner.event_serial += 1;
                }
                (current, inner.event_serial)
            };
            if !current {
                return;
            }
            let bytes = marshal_keypress_event(event, now_ms(), serial);
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                topic.publish_json(&v);
            }
        };

    macro_rules! refresh {
        () => {{
            last_refresh = Instant::now();
            match keyboard_event_paths(&sys_root, &dev_root) {
                Err(_) => {
                    kp_publish(
                        &shared,
                        &topic,
                        generation,
                        &KeypressFrame {
                            status: "error".into(),
                            keys: Vec::new(),
                            repeat: false,
                            state: String::new(),
                            serial: 0,
                            time: 0,
                            error: "Keyboard devices are unavailable".into(),
                        },
                    );
                }
                Ok(paths) => {
                    let mut present: HashMap<String, bool> = HashMap::new();
                    for path in &paths {
                        present.insert(path.clone(), true);
                        if active.contains_key(path) {
                            continue;
                        }
                        next_reader_id += 1;
                        let cancel = Arc::new(AtomicBool::new(false));
                        let reader = KeyDeviceReader {
                            id: next_reader_id,
                            cancel: Arc::clone(&cancel),
                            opened: false,
                            removing: false,
                        };
                        active.insert(path.clone(), reader);
                        let tx2 = tx.clone();
                        let rc = Arc::clone(&run_cancel);
                        let p2 = path.clone();
                        let rid = next_reader_id;
                        std::thread::spawn(move || read_key_device(rc, cancel, p2, rid, tx2));
                    }
                    let to_cancel: Vec<String> = active
                        .iter()
                        .filter(|(path, r)| !present.contains_key(*path) && !r.removing)
                        .map(|(path, _)| path.clone())
                        .collect();
                    for path in to_cancel {
                        if let Some(r) = active.get_mut(&path) {
                            r.removing = true;
                            r.cancel.store(true, Ordering::SeqCst);
                        }
                    }
                    if paths.is_empty() {
                        kp_publish(
                            &shared,
                            &topic,
                            generation,
                            &KeypressFrame {
                                status: "error".into(),
                                keys: Vec::new(),
                                repeat: false,
                                state: String::new(),
                                serial: 0,
                                time: 0,
                                error: "No keyboard input device found".into(),
                            },
                        );
                    }
                }
            }
        }};
    }

    refresh!();
    loop {
        if run_cancel.load(Ordering::SeqCst) {
            for r in active.values() {
                r.cancel.store(true, Ordering::SeqCst);
            }
            return;
        }
        // Sleep until the next real deadline instead of polling at
        // 5 ms (200 wakes/s): the reorder point while a batch is
        // pending, otherwise the 2 s device refresh — capped at
        // 250 ms so run_cancel is still honoured promptly.
        let mut due = last_refresh + Duration::from_secs(2);
        if let Some(at) = reorder_at {
            due = due.min(at);
        }
        due = due.min(Instant::now() + Duration::from_millis(250));
        match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(message) => {
                let valid = active
                    .get(&message.path)
                    .map(|r| r.id == message.reader_id)
                    .unwrap_or(false);
                if !valid {
                    continue;
                }
                let was_empty = pending.is_empty();
                append_key_device_batch(&mut pending, message);
                if was_empty {
                    reorder_at = Some(Instant::now() + KEY_EVENT_REORDER_DELAY);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if let Some(at) = reorder_at {
            if Instant::now() >= at {
                reorder_at = None;
                // drain anything already queued, still ordered
                while let Ok(message) = rx.try_recv() {
                    let valid = active
                        .get(&message.path)
                        .map(|r| r.id == message.reader_id)
                        .unwrap_or(false);
                    if valid {
                        append_key_device_batch(&mut pending, message);
                    }
                }
                let batch = std::mem::take(&mut pending);
                for message in batch {
                    process_message(
                        &shared,
                        &topic,
                        generation,
                        &mut active,
                        &mut composer,
                        message,
                        &mut publish_event,
                        &mut batch_removal,
                        &mut batch_err,
                    );
                }
                if batch_removal {
                    let frame = key_device_removal_frame(
                        batch_err.as_deref(),
                        healthy_key_device_count(&active),
                    );
                    kp_publish(&shared, &topic, generation, &frame);
                    batch_removal = false;
                    batch_err = None;
                }
            }
        }
        if last_refresh.elapsed() >= Duration::from_secs(2) {
            refresh!();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_message(
    shared: &Arc<Mutex<ManagerInner>>,
    topic: &Arc<StateTopic>,
    generation: u64,
    active: &mut HashMap<String, KeyDeviceReader>,
    composer: &mut KeyComposer,
    message: KeyDeviceMessage,
    publish_event: &mut impl FnMut(&Arc<Mutex<ManagerInner>>, &Arc<StateTopic>, &KeypressEvent),
    batch_removal: &mut bool,
    batch_err: &mut Option<String>,
) {
    let current = active
        .get(&message.path)
        .map(|r| r.id == message.reader_id)
        .unwrap_or(false);
    if !current {
        return;
    }
    if message.has_event {
        let mode = shared.lock().unwrap().mode.clone();
        if let Some(ev) = composer.handle_source(
            message.reader_id,
            message.event.code,
            message.event.value,
            &mode,
        ) {
            publish_event(shared, topic, &ev);
        }
        return;
    }
    if message.opened {
        if let Some(r) = active.get_mut(&message.path) {
            r.opened = true;
        }
        composer.source(message.reader_id);
        let removing = active
            .get(&message.path)
            .map(|r| r.removing)
            .unwrap_or(false);
        if !removing {
            kp_publish(
                shared,
                topic,
                generation,
                &KeypressFrame {
                    status: "ready".into(),
                    keys: Vec::new(),
                    repeat: false,
                    state: String::new(),
                    serial: 0,
                    time: 0,
                    error: String::new(),
                },
            );
        }
        return;
    }
    // removal
    if let Some(r) = active.remove(&message.path) {
        r.cancel.store(true, Ordering::SeqCst);
    }
    for ev in composer.remove_source(message.reader_id) {
        publish_event(shared, topic, &ev);
    }
    *batch_removal = true;
    if let Some(e) = &message.err {
        *batch_err = Some(e.clone());
    }
}

pub fn register_keypress(daemon: &Daemon) {
    let topic = daemon.register_event_topic("keypress");
    let manager = Arc::new(KeypressManager::new(
        topic,
        PathBuf::from("/sys/class/input"),
        PathBuf::from("/dev/input"),
        keypress_settings_path(),
    ));
    manager.configure(false, &manager.current_mode().clone());
    {
        let m = Arc::clone(&manager);
        daemon.register_call("keypress.configure", move |args: Value| {
            let (enabled, mode) = decode_keypress_configure(&args)?;
            m.configure(enabled, &mode);
            Ok(json!({"enabled": enabled, "mode": mode}))
        });
    }
    {
        let m = Arc::clone(&manager);
        daemon.register_call("keypress.settings", move |args: Value| {
            let saved = m.patch_settings(&args)?;
            Ok(saved.to_value())
        });
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_capabilities_cases() {
        for (raw, want) in [
            ("200100050000000", true),
            ("1", false),
            ("100050000000", false),
            ("not-hex", false),
            ("", false),
        ] {
            assert_eq!(is_keyboard_capabilities(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn key_for_code_cases() {
        for (code, label, printable, ok) in [
            (30u16, "A", true, true),
            (2, "1", true, true),
            (12, "-", true, true),
            (57, "Space", true, true),
            (103, "↑", false, true),
            (125, "Super", false, true),
            (248, "Mic Mute", false, true),
            (600, "", false, false),
        ] {
            let got = key_for_code(code);
            assert_eq!(got.is_some(), ok, "code {code}");
            if ok {
                let g = got.unwrap();
                assert_eq!(g.label, label, "code {code}");
                assert_eq!(g.printable, printable, "code {code}");
            }
        }
    }

    #[test]
    fn composer_chord_and_order() {
        let mut c = KeyComposer::new();
        assert!(c.handle(42, 1, "all").is_none());
        assert!(c.handle(29, 1, "all").is_none());
        let got = c.handle(19, 1, "all").unwrap();
        assert_eq!(got.keys, vec!["Ctrl", "Shift", "R"]);
        assert!(!got.repeat);
    }

    #[test]
    fn composer_hold_release() {
        let mut c = KeyComposer::new();
        let p = c.handle(30, 1, "all").unwrap();
        assert_eq!(p.state, "pressed");
        assert_eq!(p.keys, vec!["A"]);
        let r = c.handle(30, 2, "all").unwrap();
        assert!(r.repeat && r.state == "pressed");
        let rel = c.handle(30, 0, "all").unwrap();
        assert_eq!(rel.state, "released");
        assert!(!rel.repeat);
        assert!(c.handle(30, 0, "all").is_none());
    }

    #[test]
    fn composer_release_keeps_chord() {
        let mut c = KeyComposer::new();
        c.handle(42, 1, "all");
        let pressed = c.handle(2, 1, "all").unwrap();
        c.handle(42, 0, "all");
        let released = c.handle(2, 0, "all").unwrap();
        assert_eq!(pressed.keys, vec!["Shift", "!"]);
        assert_eq!(released.keys, vec!["Shift", "!"]);
    }

    #[test]
    fn composer_source_removal() {
        let mut c = KeyComposer::new();
        c.handle_source(7, 30, 1, "all");
        let released = c.remove_source(7);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].keys, vec!["A"]);
        assert_eq!(released[0].state, "released");
    }

    #[test]
    fn composer_modifier_order_and_shifted() {
        let mut c = KeyComposer::new();
        c.handle(125, 1, "shortcuts");
        c.handle(42, 1, "shortcuts");
        let got = c.handle(19, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["Super", "Shift", "R"]);

        for (code, want) in [
            (2u16, "!"),
            (3, "@"),
            (4, "#"),
            (5, "$"),
            (6, "%"),
            (7, "^"),
            (8, "&"),
            (9, "*"),
            (10, "("),
            (11, ")"),
        ] {
            let mut c = KeyComposer::new();
            c.handle(42, 1, "all");
            let got = c.handle(code, 1, "all").unwrap();
            assert_eq!(got.keys, vec!["Shift", want], "code {code}");
        }
    }

    #[test]
    fn composer_cross_device_and_both_sides() {
        let mut c = KeyComposer::new();
        c.handle_source(1, 29, 1, "shortcuts");
        let got = c.handle_source(2, 46, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["Ctrl", "C"]);
        c.remove_source(1);
        assert!(c.handle_source(2, 30, 1, "shortcuts").is_none());

        let mut c = KeyComposer::new();
        c.handle(29, 1, "shortcuts");
        c.handle(97, 1, "shortcuts");
        c.handle(29, 0, "shortcuts");
        let got = c.handle(30, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["Ctrl", "A"]);
        c.handle(30, 0, "shortcuts");
        assert!(c.handle(97, 0, "shortcuts").is_none());
    }

    #[test]
    fn composer_shortcut_filtering() {
        let mut c = KeyComposer::new();
        c.handle(42, 1, "shortcuts");
        assert!(c.handle(30, 1, "shortcuts").is_none());
        c.handle(30, 0, "shortcuts");
        c.handle(42, 0, "shortcuts");
        c.handle(29, 1, "shortcuts");
        let got = c.handle(30, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["Ctrl", "A"]);
        c.handle(30, 0, "shortcuts");
        c.handle(29, 0, "shortcuts");
        let got = c.handle(103, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["↑"]);
    }

    #[test]
    fn composer_altgr_is_text() {
        let mut c = KeyComposer::new();
        c.handle(100, 1, "shortcuts");
        assert!(c.handle(16, 1, "shortcuts").is_none());
        assert!(c.handle(100, 0, "shortcuts").is_none());

        let mut c = KeyComposer::new();
        c.handle(56, 1, "shortcuts");
        let got = c.handle(16, 1, "shortcuts").unwrap();
        assert_eq!(got.keys, vec!["Alt", "Q"]);
    }

    #[test]
    fn composer_standalone_modifier_and_repeats() {
        let mut c = KeyComposer::new();
        assert!(c.handle(29, 1, "all").is_none());
        let got = c.handle(29, 0, "all").unwrap();
        assert_eq!(got.keys, vec!["Ctrl"]);
        assert_eq!(got.state, "tap");

        let mut c = KeyComposer::new();
        let first = c.handle(30, 1, "all").unwrap();
        assert!(!first.repeat);
        let repeat = c.handle(30, 2, "all").unwrap();
        assert!(repeat.repeat);
        let _ = c.handle(30, 0, "all");
    }

    #[test]
    fn normalize_mode_cases() {
        assert_eq!(normalize_keypress_mode("shortcuts"), "shortcuts");
        for raw in ["", "all", "unexpected"] {
            assert_eq!(normalize_keypress_mode(raw), "all");
        }
    }

    fn tempdir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-kp-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn keyboard_event_paths_cases() {
        let sys_root = tempdir("sys").join("sys").join("class").join("input");
        let dev_root = tempdir("dev").join("dev").join("input");
        for (name, caps) in [
            ("event0", "200100050000000"),
            ("event1", "1"),
            ("event2", "200100050000000"),
        ] {
            let dir = sys_root.join(name).join("device").join("capabilities");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("key"), caps).unwrap();
        }
        std::fs::create_dir_all(&dev_root).unwrap();
        for name in ["event0", "event1"] {
            std::fs::write(dev_root.join(name), "").unwrap();
        }
        let got = keyboard_event_paths(&sys_root, &dev_root).unwrap();
        assert_eq!(
            got,
            vec![dev_root.join("event0").to_string_lossy().to_string()]
        );
    }

    #[test]
    fn decode_input_event_cases() {
        let mut raw = [0u8; 24];
        raw[0..8].copy_from_slice(&123u64.to_le_bytes());
        raw[8..16].copy_from_slice(&456u64.to_le_bytes());
        raw[16..18].copy_from_slice(&1u16.to_le_bytes());
        raw[18..20].copy_from_slice(&103u16.to_le_bytes());
        raw[20..24].copy_from_slice(&2u32.to_le_bytes());
        let got = decode_linux_input_event(&raw).unwrap();
        assert_eq!(got.code, 103);
        assert_eq!(got.value, 2);
        assert_eq!(got.timestamp_us, 123000456);
        raw[16..18].copy_from_slice(&0u16.to_le_bytes());
        assert!(decode_linux_input_event(&raw).is_none());
        assert!(decode_linux_input_event(&raw[..23]).is_none());
    }

    #[test]
    fn ordered_batch_composes_by_kernel_time() {
        let mut pending: Vec<KeyDeviceMessage> = Vec::new();
        let mk = |reader: u64, ts: i64, code: u16| KeyDeviceMessage {
            path: String::new(),
            reader_id: reader,
            opened: false,
            has_event: true,
            event: LinuxKeyEvent {
                code,
                value: 1,
                timestamp_us: ts,
            },
            timestamp_us: ts,
            err: None,
        };
        append_key_device_batch(&mut pending, mk(2, 200, 46));
        append_key_device_batch(&mut pending, mk(1, 100, 29));
        let mut composer = KeyComposer::new();
        let mut got: Option<KeypressEvent> = None;
        for m in &pending {
            if let Some(ev) =
                composer.handle_source(m.reader_id, m.event.code, m.event.value, "shortcuts")
            {
                got = Some(ev);
            }
        }
        assert_eq!(got.unwrap().keys, vec!["Ctrl", "C"]);
    }

    #[test]
    fn removal_frame_cases() {
        let f = key_device_removal_frame(Some("not exist"), 1);
        assert_eq!(f.status, "ready");
        assert!(f.error.is_empty());
        let f = key_device_removal_frame(Some("not exist"), 0);
        assert_eq!(f.status, "error");
        assert!(!f.error.is_empty());
        let f = key_device_removal_frame(None, 0);
        assert_eq!(f.status, "error");
        assert!(!f.error.is_empty());

        let mut readers: HashMap<String, KeyDeviceReader> = HashMap::new();
        readers.insert(
            "removed".into(),
            KeyDeviceReader {
                id: 1,
                cancel: Arc::new(AtomicBool::new(false)),
                opened: true,
                removing: true,
            },
        );
        readers.insert(
            "removing".into(),
            KeyDeviceReader {
                id: 2,
                cancel: Arc::new(AtomicBool::new(false)),
                opened: true,
                removing: true,
            },
        );
        readers.insert(
            "opening".into(),
            KeyDeviceReader {
                id: 3,
                cancel: Arc::new(AtomicBool::new(false)),
                opened: false,
                removing: false,
            },
        );
        readers.remove("removed");
        assert_eq!(healthy_key_device_count(&readers), 0);
    }

    #[test]
    fn decode_configure_cases() {
        let (enabled, mode) =
            decode_keypress_configure(&json!({"enabled": true, "mode": "shortcuts"})).unwrap();
        assert!(enabled && mode == "shortcuts");
        let (enabled, mode) = decode_keypress_configure(&json!({"enabled": false})).unwrap();
        assert!(!enabled && mode == "all");
        assert!(decode_keypress_configure(&json!({"enabled": "yes"})).is_err());
    }

    #[test]
    fn marshal_event_frame_shape() {
        let ev = KeypressEvent {
            keys: vec!["Super".into(), "Shift".into(), "R".into()],
            repeat: true,
            state: "pressed".into(),
        };
        let bytes = marshal_keypress_event(&ev, 1234, 42);
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["status"], "ready");
        assert_eq!(v["keys"], json!(["Super", "Shift", "R"]));
        assert_eq!(v["repeat"], true);
        assert_eq!(v["state"], "pressed");
        assert_eq!(v["time"], 1234);
        assert_eq!(v["serial"], 42);
        assert!(v.get("code").is_none());
    }

    #[test]
    fn settings_patch_preserves_placement() {
        let dir = tempdir("settings");
        let path = dir.join("redku").join("keypresses.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"theme":"dark","mode":"all","px":-320,"py":42,"monitor":"DP-1"}"#,
        )
        .unwrap();
        let manager = KeypressManager::new(
            Arc::new(StateTopic::new()),
            PathBuf::new(),
            PathBuf::new(),
            path.clone(),
        );
        manager.patch_settings(&json!({"theme": "light"})).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        let got: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(got["theme"], "light");
        assert_eq!(got["mode"], "all");
        assert_eq!(got["px"], -320.0);
        assert_eq!(got["py"], 42.0);
        assert_eq!(got["monitor"], "DP-1");
        let before = body;
        assert!(manager.patch_settings(&json!({"theme": "neon"})).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn settings_patch_updates_live_mode() {
        let dir = tempdir("mode");
        let manager = KeypressManager::new(
            Arc::new(StateTopic::new()),
            PathBuf::new(),
            PathBuf::new(),
            dir.join("keypresses.json"),
        );
        assert_eq!(manager.current_mode(), "all");
        manager
            .patch_settings(&json!({"mode": "shortcuts"}))
            .unwrap();
        assert_eq!(manager.current_mode(), "shortcuts");
    }

    #[test]
    fn placement_patch_preserves_preview_mode() {
        let dir = tempdir("preview");
        let manager = KeypressManager::new(
            Arc::new(StateTopic::new()),
            PathBuf::new(),
            PathBuf::new(),
            dir.join("keypresses.json"),
        );
        manager.inner.lock().unwrap().mode = "shortcuts".to_string();
        let saved = manager
            .patch_settings(&json!({"px": 320, "py": 240, "monitor": "eDP-1"}))
            .unwrap();
        assert_eq!(saved.mode, "all");
        assert_eq!(manager.current_mode(), "shortcuts");
    }
}

#[cfg(test)]
mod e2e_tests {
    use super::*;
    use std::io::Write as IoWrite;

    fn tempdir_e2e(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-kp-e2e-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn subscribe_client(topic: Arc<StateTopic>) -> tokio::net::UnixStream {
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read_half, write_half) = server.into_split();
        let (_quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(crate::topics::serve_subscription_named(
            "presence".to_string(),
            topic,
            write_half,
            read_half,
            quit_rx,
        ));
        client
    }

    async fn next_frame(
        reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Value {
        use tokio::io::AsyncBufReadExt;
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(line.trim()).unwrap()
    }

    #[tokio::test]
    async fn manager_enable_read_disable() {
        let dir = tempdir_e2e("e2e");
        let sys_root = dir.join("sys").join("class").join("input");
        let dev_root = dir.join("dev").join("input");
        let cap_dir = sys_root.join("event0").join("device").join("capabilities");
        std::fs::create_dir_all(&cap_dir).unwrap();
        std::fs::create_dir_all(&dev_root).unwrap();
        std::fs::write(cap_dir.join("key"), "200100050000000").unwrap();
        let mut raw = [0u8; LINUX_INPUT_EVENT_SIZE];
        raw[16..18].copy_from_slice(&EV_KEY.to_le_bytes());
        raw[18..20].copy_from_slice(&30u16.to_le_bytes()); // A
        raw[20..24].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(dev_root.join("event0"), raw).unwrap();

        let topic = Arc::new(StateTopic::new_event());
        let client = subscribe_client(topic.clone());
        let (read_half, _write_half) = client.into_split();
        let mut reader = tokio::io::BufReader::new(read_half);

        let manager = Arc::new(KeypressManager::new(
            topic,
            sys_root,
            dev_root,
            dir.join("keypresses.json"),
        ));
        manager.configure(true, "all");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                tokio::time::Instant::now() < deadline,
                "manager did not publish the keyboard event"
            );
            let frame = tokio::time::timeout(Duration::from_millis(200), next_frame(&mut reader))
                .await
                .ok();
            let Some(frame) = frame else { continue };
            let keys: Vec<&str> = frame["keys"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if keys == ["A"] && frame["state"] == "pressed" {
                assert_eq!(frame["status"], "ready");
                assert!(frame["time"].as_i64().unwrap_or(0) > 0);
                manager.configure(false, "all");
                break;
            }
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            assert!(
                tokio::time::Instant::now() < deadline,
                "disable did not publish a stopped frame"
            );
            let frame = tokio::time::timeout(Duration::from_millis(200), next_frame(&mut reader))
                .await
                .ok();
            let Some(frame) = frame else { continue };
            if frame["status"] == "disabled" {
                assert_eq!(frame["keys"].as_array().unwrap().len(), 0);
                break;
            }
        }
        let _ = std::io::stdout().flush();
    }

    #[test]
    fn read_key_device_orders_lifecycle_and_events() {
        let dir = tempdir_e2e("reader");
        let mut raw = [0u8; LINUX_INPUT_EVENT_SIZE];
        raw[16..18].copy_from_slice(&EV_KEY.to_le_bytes());
        raw[18..20].copy_from_slice(&30u16.to_le_bytes());
        raw[20..24].copy_from_slice(&1u32.to_le_bytes());
        let path = dir.join("event0");
        std::fs::write(&path, raw).unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel::<KeyDeviceMessage>(3);
        let cancel = Arc::new(AtomicBool::new(false));
        let rc = Arc::clone(&cancel);
        let p = path.to_string_lossy().to_string();
        let handle = std::thread::spawn(move || read_key_device(rc, cancel, p, 7, tx));
        let want = [(true, false), (false, true), (false, false)];
        for (i, (opened, has_event)) in want.iter().enumerate() {
            let msg = rx
                .recv_timeout(Duration::from_secs(3))
                .unwrap_or_else(|_| panic!("timeout waiting for message {i}"));
            assert_eq!(msg.reader_id, 7, "message {i}");
            assert_eq!(msg.opened, *opened, "message {i}: {msg:?}");
            assert_eq!(msg.has_event, *has_event, "message {i}: {msg:?}");
            if msg.has_event {
                assert_eq!(msg.event.code, 30);
                assert_eq!(msg.event.value, 1);
            }
        }
        let _ = handle.join();
    }

    #[test]
    fn start_keypress_registers_calls() {
        let daemon = Daemon::new();
        register_keypress(&daemon);
        assert!(daemon.topic("keypress").is_some());
        let handler = daemon
            .calls
            .get("keypress.configure")
            .expect("configure registered");
        let result =
            handler(serde_json::json!({"enabled": false, "mode": "shortcuts", "id": 7})).unwrap();
        assert_eq!(
            result,
            serde_json::json!({"enabled": false, "mode": "shortcuts"})
        );
        assert!(daemon.calls.get("keypress.settings").is_some());
    }
}
