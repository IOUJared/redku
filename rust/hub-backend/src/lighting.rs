//! `redku-hub lighting ...`: the control plane for RGB devices. The wallpaper
//! picker's Lighting settings drive it through the Ryogami daemon, the shell
//! calls `accent` on a palette change, and every compositor's autostart calls
//! `apply` once a session. Mirrors `lighting.go`.
//!
//! Every path is opt-in. OpenRGB can reconfigure every controller while
//! probing, and native providers write firmware-backed laptop lighting
//! directly. Off means no detection and no writes; a device is written only
//! once adopted; the mode it was found on is recorded so handing it back
//! restores it; and its own memory is written only on request. Settings live
//! in `~/.config/redku/lighting.json`, which no update or shell restart
//! touches.

#[path = "aura.rs"]
pub mod aura;
#[path = "lightingfx.rs"]
pub mod lightingfx;
#[path = "openrgb.rs"]
pub mod openrgb;
#[path = "qmk.rs"]
pub mod qmk;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use openrgb::{
    OrgbConn, OrgbDevice, OrgbMode, MODE_HAS_BRIGHTNESS, MODE_HAS_PER_LED_COLOR, ORGB_ADDR,
};

pub const LIGHTING_UNIT: &str = "redku-openrgb";
/// A device with no accent of its own falls back to the Redku signature.
pub const LIGHTING_FALLBACK: &str = "#F25623";
/// A palette this dark reads as "off" on a keyboard, so the accent is lifted
/// until its brightest channel clears this.
pub const LIGHTING_MIN_CHANNEL: i32 = 96;
/// A bright accent whose channels are bunched near the top washes out to
/// near-white on an LED; `punch_color` pulls the non-dominant channels down
/// until the hue shows. Thresholds tuned on real keyboard hardware.
pub const LIGHTING_WASH_MAX: i32 = 180;
pub const LIGHTING_WASH_SPREAD: i32 = 70;
pub const LIGHTING_WASH_GAIN: i32 = 2;

/// Lighting providers, as a bitmask.
pub const PROVIDER_OPENRGB: u8 = 1 << 0;
pub const PROVIDER_AURA: u8 = 1 << 1;
pub const PROVIDER_QMK: u8 = 1 << 2;
pub const PROVIDER_ALL: u8 = PROVIDER_OPENRGB | PROVIDER_AURA | PROVIDER_QMK;

// ── state: ~/.config/redku/lighting.json ────────────────────────────────────

/// What the user chose for one device. Percentages are stored
/// device-independently and scaled into whatever range the mode advertises;
/// -1 means "leave the device's own value alone", which is the default so
/// adopting a device does not silently change knobs the user never touched.
///
/// Exactly one of `mode`/`effect` drives the device: `effect` is one Redku
/// paints (and needs Redku running), `mode` is one of the device's own (which
/// keeps running without it). Picking one clears the other.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightingSettings {
    pub name: String,
    pub managed: bool,
    pub mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub effect: String,
    pub source: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub colors: Vec<String>,
    #[serde(rename = "zoneColors", skip_serializing_if = "BTreeMap::is_empty")]
    pub zone_colors: BTreeMap<String, String>,
    pub brightness: i32,
    pub speed: i32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub direction: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub restore: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LightingState {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub devices: BTreeMap<String, LightingSettings>,
}

pub fn lighting_path() -> PathBuf {
    crate::paths::config_home()
        .join("redku")
        .join("lighting.json")
}

/// Load: a missing or unreadable file is the off state, never an error.
/// Lighting must fail closed; a broken file cannot become "write to
/// everything".
pub fn load_lighting() -> LightingState {
    load_lighting_at(&lighting_path())
}

fn load_lighting_at(path: &Path) -> LightingState {
    let Ok(bytes) = std::fs::read(path) else {
        return LightingState::default();
    };
    serde_json::from_slice::<LightingState>(&bytes).unwrap_or_default()
}

/// Writes atomically, so a crash mid-write cannot leave a half file the next
/// load would read as "lighting off, nothing adopted".
pub fn save_lighting(state: &LightingState) -> Result<(), String> {
    save_lighting_at(state, &lighting_path())
}

fn save_lighting_at(state: &LightingState, path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let mut body = serde_json::to_string_pretty(state).map_err(|err| err.to_string())?;
    body.push('\n');
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("lighting-{}-{unique}.json", std::process::id()));
    {
        use std::os::unix::fs::PermissionsExt;
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        file.write_all(body.as_bytes())
            .map_err(|err| err.to_string())?;
        file.flush().map_err(|err| err.to_string())?;
        drop(file);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644))
            .map_err(|err| err.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

/// An identity that survives a reboot. The USB path and the SDK index both
/// move, so the name plus the serial is the stable pair. An SMBus device (RAM
/// sticks, some boards and graphics cards) reports no serial, but its adapter
/// and address are fixed by the slot it sits in, so that pair tells identical
/// sticks apart. Two identical devices with neither share one entry, which is
/// honest: nothing about them distinguishes one from the other between
/// sessions.
pub fn device_key(device: &OrgbDevice) -> String {
    if !device.serial.is_empty() {
        return format!("{}#{}", device.name, device.serial);
    }
    if let Some(slot) = smbus_slot(&device.location) {
        return format!("{}#{slot}", device.name);
    }
    device.name.clone()
}

/// Reads "smbus:<adapter>@<address>" out of an OpenRGB I2C location. The bus
/// number follows driver load order, so it can move between boots while the
/// adapter name and the address stay put.
pub fn smbus_slot(location: &str) -> Option<String> {
    let rest = location.strip_prefix("I2C: ")?;
    let (adapter, address) = rest.rsplit_once(", address ")?;
    if !address.starts_with("0x")
        || address.len() <= 2
        || !address[2..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let adapter = remove_smbus_bus_node(adapter).trim().to_string();
    Some(format!("smbus:{adapter}@{}", address.to_lowercase()))
}

fn remove_smbus_bus_node(adapter: &str) -> String {
    // The Go pattern is `\s*\(?/dev/i2c-\d+\)?` replaced everywhere.
    let bytes = adapter.as_bytes();
    let needle: &[u8] = b"/dev/i2c-";
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut pushed = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let mut end = i + needle.len();
            let digits_start = end;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > digits_start {
                let mut start = i;
                if start > 0 && bytes[start - 1] == b'(' {
                    start -= 1;
                }
                while start > 0 && bytes[start - 1].is_ascii_whitespace() {
                    start -= 1;
                }
                out.extend_from_slice(&bytes[pushed..start]);
                if end < bytes.len() && bytes[end] == b')' {
                    end += 1;
                }
                pushed = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out.extend_from_slice(&bytes[pushed..]);
    String::from_utf8_lossy(&out).into_owned()
}

/// The keys this device's settings may still be stored under. An SMBus device
/// was once keyed by its bare name, shared by every identical stick.
pub fn legacy_keys(device: &OrgbDevice) -> Vec<String> {
    let mut keys = device.aliases.clone();
    if device.serial.is_empty() && smbus_slot(&device.location).is_some() {
        keys.push(device.name.clone());
    }
    keys
}

pub fn clone_settings(settings: &LightingSettings) -> LightingSettings {
    settings.clone()
}

// ── the wire shape the Hub renders ──────────────────────────────────────────

/// One mode reduced to the knobs it actually offers, so the UI can draw
/// exactly the controls the device supports and nothing else.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LightMode {
    pub name: String,
    pub speed: bool,
    pub brightness: bool,
    /// Mode-specific colour slots.
    pub colors: i32,
    #[serde(rename = "perLed")]
    pub per_led: bool,
    #[serde(rename = "canSave")]
    pub can_save: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directions: Option<Vec<String>>,
    /// What the device itself is set to, as a share of the range it reports,
    /// so an untouched knob shows the device's own value.
    #[serde(rename = "speedPct")]
    pub speed_pct: i32,
    #[serde(rename = "briPct")]
    pub bri_pct: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LightZone {
    pub name: String,
    pub leds: i32,
}

/// One effect Redku paints, listed only for devices that can be painted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LightFx {
    pub id: String,
    pub label: String,
    pub speed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LightDevice {
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vendor: String,
    #[serde(rename = "type", default, skip_serializing_if = "String::is_empty")]
    pub device_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub location: String,
    pub online: bool,
    /// Mode the device is on now.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub active: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<LightMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<LightFx>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<LightZone>,
    pub managed: bool,
    pub following: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effect: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<Vec<String>>,
    #[serde(
        rename = "zoneColors",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub zone_colors: Option<BTreeMap<String, String>>,
    pub brightness: i32,
    pub speed: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub direction: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub restore: String,
}

/// Go marshals a nil device slice as `null`; an empty scan is nil there.
fn serialize_devices<S>(devices: &[LightDevice], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::Serialize;
    if devices.is_empty() {
        serializer.serialize_none()
    } else {
        devices.serialize(serializer)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LightReport {
    /// At least one lighting provider is installed.
    pub available: bool,
    pub enabled: bool,
    /// At least one provider is reachable.
    pub server: bool,
    pub accent: String,
    #[serde(serialize_with = "serialize_devices")]
    pub devices: Vec<LightDevice>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

// ── providers and the serialized access pass ───────────────────────────────

/// The one serialized pass over whichever providers a call needs. The default
/// is the real flock + OpenRGB-server path; tests install fakes the way the
/// Go suite replaced its `lightingAccess` variable.
#[derive(Clone)]
pub struct Deps {
    pub aura: Arc<dyn aura::AuraOps>,
    pub qmk: Arc<dyn qmk::QmkOps>,
    pub access: AccessArc,
}

pub type AccessFn = dyn Fn(
        &Deps,
        bool,
        bool,
        u8,
        &mut dyn FnMut(Option<OrgbConn>, Vec<OrgbDevice>) -> Result<(), String>,
    ) -> Result<(), String>
    + Send
    + Sync;
pub type AccessArc = Arc<AccessFn>;

impl Deps {
    pub fn real() -> Deps {
        Deps {
            aura: Arc::new(aura::RealAura),
            qmk: Arc::new(qmk::RealQmk::default()),
            access: Arc::new(real_access),
        }
    }

    pub fn access(
        &self,
        wait: bool,
        may_start: bool,
        providers: u8,
        job: &mut dyn FnMut(Option<OrgbConn>, Vec<OrgbDevice>) -> Result<(), String>,
    ) -> Result<(), String> {
        (self.access)(self, wait, may_start, providers, job)
    }
}

impl Default for Deps {
    fn default() -> Deps {
        Deps::real()
    }
}

fn real_access(
    deps: &Deps,
    wait: bool,
    may_start: bool,
    providers: u8,
    job: &mut dyn FnMut(Option<OrgbConn>, Vec<OrgbDevice>) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = match lighting_lock(wait) {
        Ok(guard) => guard,
        Err(err) => {
            if !wait {
                return Ok(());
            }
            return Err(err);
        }
    };

    let mut conn: Option<OrgbConn> = None;
    let mut openrgb: Vec<OrgbDevice> = Vec::new();
    let mut openrgb_err: Option<String> = None;
    if providers & PROVIDER_OPENRGB != 0 && openrgb_installed() {
        let mut started = false;
        let connected = if may_start {
            connect_server()
        } else {
            OrgbConn::dial(Duration::from_secs(2))
                .map(|conn| (conn, false))
                .map_err(|_| "OpenRGB is not running. Press Rescan devices to start it".to_string())
        };
        match connected {
            Ok((open, was_started)) => {
                started = was_started;
                conn = Some(open);
            }
            Err(err) => openrgb_err = Some(err),
        }
        if let Some(open) = conn.as_mut() {
            match open.devices() {
                Ok(devices) => {
                    openrgb = devices;
                    if started && openrgb.is_empty() {
                        let deadline = Instant::now() + Duration::from_secs(25);
                        while openrgb.is_empty()
                            && !open.list_changed()
                            && Instant::now() < deadline
                        {
                            std::thread::sleep(Duration::from_millis(500));
                            match open.devices() {
                                Ok(devices) => openrgb = devices,
                                Err(err) => {
                                    openrgb_err = Some(err);
                                    break;
                                }
                            }
                        }
                        if openrgb_err.is_none() && openrgb.is_empty() && open.list_changed() {
                            match open.devices() {
                                Ok(devices) => openrgb = devices,
                                Err(err) => openrgb_err = Some(err),
                            }
                        }
                    }
                }
                Err(err) => openrgb_err = Some(err),
            }
        }
    }

    let mut aura_devices: Vec<OrgbDevice> = Vec::new();
    let mut aura_err: Option<String> = None;
    if providers & PROVIDER_AURA != 0 {
        match aura::read_aura_devices_with(deps.aura.as_ref()) {
            Ok(devices) => aura_devices = devices,
            Err(err) => aura_err = Some(err),
        }
    }
    let mut qmk_devices: Vec<OrgbDevice> = Vec::new();
    let mut qmk_err: Option<String> = None;
    if providers & PROVIDER_QMK != 0 {
        match qmk::read_qmk_devices_with(deps.qmk.as_ref()) {
            Ok(devices) => qmk_devices = devices,
            Err(err) => qmk_err = Some(err),
        }
    }
    let mut live = aura::combine_lighting_devices(&openrgb, &aura_devices);
    live.extend(qmk_devices);
    if live.is_empty() {
        if let Some(err) = openrgb_err {
            return Err(err);
        }
        if let Some(err) = aura_err {
            return Err(err);
        }
        if let Some(err) = qmk_err {
            return Err(err);
        }
    }
    job(conn, live)
}

/// Serializes device writes across the Hub, the palette hook and the session
/// restore, so two of them cannot interleave on one keyboard.
struct LightingLockGuard {
    file: std::fs::File,
}

impl Drop for LightingLockGuard {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: the guard owns the file for exactly this scope and the fd
        // is live until the File field drops right after.
        unsafe {
            flock(self.file.as_raw_fd(), LOCK_UN);
        }
    }
}

// SAFETY: flock(2)'s signature; called only on live lock-file descriptors.
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;

fn lighting_lock(wait: bool) -> Result<LightingLockGuard, String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("redku-lighting.lock"))
        .map_err(|err| err.to_string())?;
    let mut how = LOCK_EX;
    if !wait {
        how |= LOCK_NB;
    }
    // SAFETY: `file` owns the descriptor for this call.
    let result = unsafe { flock(file.as_raw_fd(), how) };
    if result != 0 {
        return Err("another lighting change is in flight".to_string());
    }
    Ok(LightingLockGuard { file })
}

// ── command entry point ─────────────────────────────────────────────────────

pub fn openrgb_installed() -> bool {
    look_path("openrgb").is_some()
}

pub fn look_path(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let candidate = PathBuf::from(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

pub fn lighting_available_with(deps: &Deps) -> bool {
    openrgb_installed() || aura::aura_installed() || qmk::qmk_installed_with(deps.qmk.as_ref())
}

pub fn run_lighting(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    run_lighting_with(&Deps::real(), args, out)
}

pub fn run_lighting_with(deps: &Deps, args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("lighting needs a subcommand: \
             state|scan|enable|disable|set|follow|apply|accent|save|release|animate"
            .to_string());
    }
    match args[0].as_str() {
        "state" => print_json(out, &lighting_state_report_with(deps)),
        "scan" => print_json(out, &lighting_scan_with(deps)),
        "enable" => lighting_enable_with(deps, true, out),
        "disable" => lighting_enable_with(deps, false, out),
        "set" => {
            if args.len() < 3 {
                return Err("lighting set needs <key> <json>".to_string());
            }
            lighting_set_with(deps, &args[1], &args[2], out)
        }
        "follow" => {
            if args.len() != 3 {
                return Err("lighting follow needs <key>|--all on|off".to_string());
            }
            match args[2].as_str() {
                "on" => lighting_follow_with(deps, &args[1], true, out),
                "off" => lighting_follow_with(deps, &args[1], false, out),
                _ => Err("lighting follow needs on or off".to_string()),
            }
        }
        "apply" => lighting_apply_with(deps, ""),
        "accent" => {
            let accent = args.get(1).map(String::as_str).unwrap_or("");
            lighting_apply_with(deps, accent)
        }
        "save" => {
            if args.len() < 2 {
                return Err("lighting save needs <key>".to_string());
            }
            lighting_save_to_device_with(deps, &args[1], out)
        }
        "release" => {
            if args.len() < 2 {
                return Err("lighting release needs <key>".to_string());
            }
            lighting_release_with(deps, &args[1], out)
        }
        "animate" => lightingfx::run_animate(),
        other => Err(format!("unknown lighting subcommand: {other}")),
    }
}

fn print_json<T: Serialize>(out: &mut dyn Write, value: &T) -> Result<(), String> {
    let body = serde_json::to_string(value).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

/// Answers without touching hardware: what the user chose and whether any
/// provider is installed and running. This is what the Hub opens with, so
/// opening the page never enumerates a device.
pub fn lighting_state_report_with(deps: &Deps) -> LightReport {
    let state = load_lighting();
    let mut devices: Vec<LightDevice> = state
        .devices
        .iter()
        .map(|(key, settings)| saved_view(key, settings))
        .collect();
    sort_devices(&mut devices);
    LightReport {
        available: lighting_available_with(deps),
        enabled: state.enabled,
        server: (aura::aura_installed() && aura::aura_server_up())
            || server_up()
            || qmk::qmk_installed_with(deps.qmk.as_ref()),
        accent: accent_color(),
        devices,
        error: String::new(),
    }
}

/// Looks for devices, bringing OpenRGB up if it is not already running and
/// reading any active native provider. Enumeration happens only after the
/// user switched lighting on or pressed Rescan.
pub fn lighting_scan_with(deps: &Deps) -> LightReport {
    let mut report = lighting_state_report_with(deps);
    if !report.enabled {
        return report;
    }
    if !report.available {
        report.error = "No supported lighting provider is installed.".to_string();
        return report;
    }
    let err = deps.access(true, true, PROVIDER_ALL, &mut |_conn, live| {
        report = live_report(&remember_first_sight(&live), &live);
        Ok(())
    });
    if let Err(err) = err {
        report.error = err;
    }
    report
}

/// Records, once per device, the mode it was already on, so handing it back
/// later is a restore and not a guess.
pub fn remember_first_sight(live: &[OrgbDevice]) -> LightingState {
    let mut state = load_lighting();
    let mut dirty = false;
    // A legacy entry is dropped only after every device it stood for has
    // taken its own copy, so identical sticks that shared one all keep the
    // look.
    let mut claimed: BTreeSet<String> = BTreeSet::new();
    for device in live {
        let key = device_key(device);
        for alias in legacy_keys(device) {
            if alias == key || !state.devices.contains_key(&alias) {
                continue;
            }
            let needs_move = match state.devices.get(&key) {
                None => true,
                Some(existing) => first_sight_defaults(existing),
            };
            if needs_move {
                let mut moved = clone_settings(&state.devices[&alias]);
                moved.name = device.name.clone();
                if device.provider == aura::AURA_PROVIDER {
                    if !moved.effect.is_empty() {
                        moved.mode = aura::aura_mode_for_effect(&moved.effect, device);
                        moved.effect = String::new();
                    } else {
                        moved.mode = aura::aura_mode_for_legacy_mode(&moved.mode, device);
                    }
                }
                state.devices.insert(key.clone(), moved);
            }
            claimed.insert(alias);
            dirty = true;
        }
        if !state.devices.contains_key(&key) {
            state.devices.insert(
                key.clone(),
                LightingSettings {
                    name: device.name.clone(),
                    brightness: -1,
                    speed: -1,
                    source: "accent".to_string(),
                    ..LightingSettings::default()
                },
            );
            dirty = true;
        }
        let needs_restore = {
            let settings = &state.devices[&key];
            !device.modes.is_empty() && device.mode(&settings.restore).is_none()
        };
        if needs_restore {
            let settings = state.devices.get_mut(&key).expect("settings just inserted");
            settings.restore = device.modes[device.active_index()].name.clone();
            dirty = true;
        }
    }
    for alias in &claimed {
        if !live_key(live, alias) {
            state.devices.remove(alias);
        }
    }
    if dirty {
        let _ = save_lighting(&state);
    }
    state
}

fn first_sight_defaults(settings: &LightingSettings) -> bool {
    !settings.managed
        && settings.mode.is_empty()
        && settings.effect.is_empty()
        && (settings.source.is_empty() || settings.source == "accent")
        && settings.colors.is_empty()
        && settings.zone_colors.is_empty()
        && settings.brightness < 0
        && settings.speed < 0
        && settings.direction.is_empty()
}

/// The whole picture from a device list already in hand, so acting on a
/// device answers from the same connection instead of scanning a second
/// time. A fresh scan per click is what makes a settings page flicker.
pub fn live_report(state: &LightingState, live: &[OrgbDevice]) -> LightReport {
    LightReport {
        available: true,
        enabled: state.enabled,
        server: true,
        accent: accent_color(),
        devices: merge_views(live, state),
        error: String::new(),
    }
}

/// Re-reads every reachable provider, so the Hub is told what the device is
/// on now rather than what it was on a moment ago. The old list stands if
/// neither provider can be refreshed.
pub fn after_write_with(
    deps: &Deps,
    conn: Option<&mut OrgbConn>,
    live: &[OrgbDevice],
) -> Vec<OrgbDevice> {
    let openrgb = match conn {
        Some(open) => open.devices().unwrap_or_default(),
        None => Vec::new(),
    };
    let aura_devices = aura::read_aura_devices_with(deps.aura.as_ref()).unwrap_or_default();
    let fresh = aura::combine_lighting_devices(&openrgb, &aura_devices);
    if fresh.is_empty() {
        live.to_vec()
    } else {
        fresh
    }
}

/// Joins what the hardware reports with what the user chose, and lists
/// saved-but-absent devices as offline so unplugging a keyboard does not
/// silently drop its settings.
pub fn merge_views(live: &[OrgbDevice], state: &LightingState) -> Vec<LightDevice> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<LightDevice> = Vec::new();
    for device in live {
        let key = device_key(device);
        seen.insert(key.clone());
        let settings = state
            .devices
            .get(&key)
            .cloned()
            .unwrap_or(LightingSettings {
                brightness: -1,
                speed: -1,
                ..LightingSettings::default()
            });
        let mut view = saved_view(&key, &settings);
        view.following = view.managed && view.source == "accent";
        view.name = device.name.clone();
        view.vendor = device.vendor.clone();
        view.device_type = device.device_type.clone();
        view.description = device.description.clone();
        view.location = device.location.clone();
        view.online = true;
        if !device.modes.is_empty() {
            view.active = device.modes[device.active_index()].name.clone();
        }
        if view.mode.is_empty() {
            view.mode = view.active.clone();
        }
        for mode in &device.modes {
            let directions = mode.directions();
            view.modes.push(LightMode {
                name: mode.name.clone(),
                speed: mode.has(openrgb::MODE_HAS_SPEED),
                brightness: mode.has(openrgb::MODE_HAS_BRIGHTNESS),
                colors: mode.colors_max as i32,
                per_led: mode.has(openrgb::MODE_HAS_PER_LED_COLOR),
                can_save: mode.can_save(),
                directions: if directions.is_empty() {
                    None
                } else {
                    Some(directions)
                },
                speed_pct: as_percent(mode.speed, mode.speed_min, mode.speed_max),
                bri_pct: as_percent(mode.bri, mode.bri_min, mode.bri_max),
            });
        }
        for zone in &device.zones {
            view.zones.push(LightZone {
                name: zone.name.clone(),
                leds: zone.leds as i32,
            });
        }
        // Redku's own effects, but only where the device can be painted.
        if lightingfx::can_paint(device) {
            for effect in lightingfx::FX_EFFECTS {
                view.effects.push(LightFx {
                    id: effect.id.to_string(),
                    label: effect.label.to_string(),
                    speed: effect.speed,
                });
            }
        }
        out.push(view);
    }
    for (key, settings) in &state.devices {
        if !seen.contains(key) {
            out.push(saved_view(key, settings));
        }
    }
    sort_devices(&mut out);
    out
}

pub fn saved_view(key: &str, settings: &LightingSettings) -> LightDevice {
    let name = if settings.name.is_empty() {
        key.split('#').next().unwrap_or(key).to_string()
    } else {
        settings.name.clone()
    };
    let source = if settings.source.is_empty() {
        "accent".to_string()
    } else {
        settings.source.clone()
    };
    LightDevice {
        key: key.to_string(),
        name,
        managed: settings.managed,
        following: settings.managed && source == "accent",
        source,
        mode: settings.mode.clone(),
        effect: settings.effect.clone(),
        colors: if settings.colors.is_empty() {
            None
        } else {
            Some(settings.colors.clone())
        },
        zone_colors: if settings.zone_colors.is_empty() {
            None
        } else {
            Some(settings.zone_colors.clone())
        },
        brightness: settings.brightness,
        speed: settings.speed,
        direction: settings.direction.clone(),
        restore: settings.restore.clone(),
        ..LightDevice::default()
    }
}

/// Online devices first, then by name, so the list a user sees does not
/// reshuffle between scans. Identical sticks fall back to their key.
pub fn sort_devices(devices: &mut [LightDevice]) {
    devices.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Flips the master switch. Turning it off hands every adopted device back to
/// the mode it was on before Redku touched it and stops the server Redku
/// started, so "off" means the desktop is not in the loop at all. The
/// per-device choices are kept, so turning it back on restores the look.
pub fn lighting_enable_with(deps: &Deps, on: bool, out: &mut dyn Write) -> Result<(), String> {
    let mut state = load_lighting();
    if state.enabled == on {
        if on {
            return print_json(out, &lighting_scan_with(deps));
        }
        return print_json(out, &lighting_state_report_with(deps));
    }
    if !on {
        release_all_with(deps, &state);
        stop_server();
    }
    state.enabled = on;
    save_lighting(&state)?;
    if on {
        return print_json(out, &lighting_scan_with(deps));
    }
    print_json(out, &lighting_state_report_with(deps))
}

/// Merges one device's settings and applies them at once, the way every other
/// live control in the Hub behaves. Adopting a device (managed true) applies
/// what is stored; dropping it hands the device back.
pub fn lighting_set_with(
    deps: &Deps,
    key: &str,
    patch: &str,
    out: &mut dyn Write,
) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Patch {
        managed: Option<bool>,
        mode: Option<String>,
        effect: Option<String>,
        source: Option<String>,
        colors: Option<Vec<String>>,
        #[serde(rename = "zoneColors")]
        zone_colors: Option<BTreeMap<String, String>>,
        brightness: Option<i32>,
        speed: Option<i32>,
        direction: Option<String>,
    }
    let patch: Patch = serde_json::from_str(patch).map_err(|err| format!("lighting set: {err}"))?;
    if patch.managed == Some(false) {
        return lighting_release_with(deps, key, out);
    }

    let mut state = load_lighting();
    let settings = state
        .devices
        .entry(key.to_string())
        .or_insert_with(|| LightingSettings {
            brightness: -1,
            speed: -1,
            source: "accent".to_string(),
            ..LightingSettings::default()
        });
    if settings.name.is_empty() {
        settings.name = key.split('#').next().unwrap_or(key).to_string();
    }
    if let Some(managed) = patch.managed {
        settings.managed = managed;
    }
    // A device runs one thing at a time: picking its own effect drops
    // Redku's, and picking Redku's leaves the device mode as fallback.
    if let Some(mode) = &patch.mode {
        settings.mode = mode.clone();
        settings.effect = String::new();
    }
    if let Some(effect) = &patch.effect {
        if lightingfx::fx_by_id(effect).is_some() || effect.is_empty() {
            settings.effect = effect.clone();
        }
    }
    if let Some(source) = &patch.source {
        if source == "accent" || source == "fixed" {
            settings.source = source.clone();
        }
    }
    if let Some(colors) = &patch.colors {
        settings.colors = normalize_hexes(colors);
    }
    if let Some(zone_colors) = &patch.zone_colors {
        let mut normalized: BTreeMap<String, String> = BTreeMap::new();
        for (zone, hex) in zone_colors {
            if let Some(valid) = normalize_hex(hex) {
                normalized.insert(zone.clone(), valid);
            }
        }
        settings.zone_colors = normalized;
    }
    if let Some(brightness) = patch.brightness {
        settings.brightness = clamp_percent(brightness);
    }
    if let Some(speed) = patch.speed {
        settings.speed = clamp_percent(speed);
    }
    if let Some(direction) = &patch.direction {
        settings.direction = direction.clone();
    }
    save_lighting(&state)?;
    // A Redku-painted effect needs the painter running; it exits by itself
    // once no device wants one, so this is the only place that has to ask.
    lightingfx::ensure_animator(&state);
    if !state.enabled {
        return print_json(out, &lighting_state_report_with(deps));
    }
    let mut report = lighting_state_report_with(deps);
    let err = deps.access(true, false, providers_for_key(key), &mut |conn, live| {
        let mut conn = conn;
        let managed = state
            .devices
            .get(key)
            .map(|settings| settings.managed)
            .unwrap_or(false);
        let mut live = live;
        if managed {
            let snapshot = state.devices.get(key).expect("settings just saved").clone();
            apply_one_with(deps, conn.as_mut(), &live, key, &snapshot, &accent_color())?;
            live = after_write_with(deps, conn.as_mut(), &live);
        }
        report = live_report(&state, &live);
        Ok(())
    });
    if let Err(err) = err {
        report.error = err;
    }
    print_json(out, &report)
}

/// Adopts a device into palette following or hands it back. The all-device
/// forms share one provider pass so a batch cannot interleave with a palette
/// update or repeatedly reconnect to the SDK server.
pub fn lighting_follow_with(
    deps: &Deps,
    key: &str,
    on: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    if key.is_empty() {
        return Err("lighting follow needs <key>|--all".to_string());
    }
    if !on {
        if key == "--all" {
            return lighting_release_managed_with(deps, out);
        }
        return lighting_release_with(deps, key, out);
    }

    let mut state = load_lighting();
    if !state.enabled {
        return print_json(
            out,
            &failed(
                lighting_state_report_with(deps),
                Err("Lighting is off.".to_string()),
            ),
        );
    }

    let mut report = lighting_state_report_with(deps);
    let mut issues: Vec<String> = Vec::new();
    let err = deps.access(true, true, follow_providers(key), &mut |conn, live| {
        let mut conn = conn;
        state = remember_first_sight(&live);
        let mut targets: Vec<OrgbDevice> = Vec::new();
        if key == "--all" {
            targets = live.clone();
        } else if let Some(device) = find_live(&live, key) {
            targets.push(device);
        } else {
            issues.push(format!("{key} is not connected"));
        }

        let mut adopted: Vec<OrgbDevice> = Vec::new();
        for device in &targets {
            let id = device_key(device);
            let Some(settings) = state.devices.get_mut(&id) else {
                continue;
            };
            if !prepare_follow(device, settings) {
                issues.push(format!("{} has no colour-capable mode", device.name));
                continue;
            }
            adopted.push(device.clone());
        }
        if !adopted.is_empty() {
            save_lighting(&state)?;
            lightingfx::ensure_animator(&state);
        }
        let accent = accent_color();
        for device in &adopted {
            let id = device_key(device);
            let settings = state.devices.get(&id).expect("adopted settings");
            if let Err(err) = apply_one_with(deps, conn.as_mut(), &live, &id, settings, &accent) {
                issues.push(format!("{}: {err}", device.name));
            }
        }
        report = live_report(&state, &after_write_with(deps, conn.as_mut(), &live));
        Ok(())
    });
    if let Err(err) = err {
        issues.push(err);
    }
    if !issues.is_empty() {
        report.error = issues.join("; ");
    }
    print_json(out, &report)
}

fn follow_providers(key: &str) -> u8 {
    if key == "--all" {
        PROVIDER_ALL
    } else {
        providers_for_key(key)
    }
}

pub fn prepare_follow(device: &OrgbDevice, settings: &mut LightingSettings) -> bool {
    let firmware_only =
        device.provider == aura::AURA_PROVIDER || device.provider == qmk::QMK_PROVIDER;
    if !settings.effect.is_empty() && !firmware_only && lightingfx::can_paint(device) {
        settings.managed = true;
        settings.source = "accent".to_string();
        return true;
    }

    let Some(mode) = colour_mode(device, &settings.mode) else {
        return false;
    };
    settings.managed = true;
    settings.source = "accent".to_string();
    settings.mode = mode.name;
    settings.effect = String::new();
    true
}

pub fn colour_mode(device: &OrgbDevice, stored: &str) -> Option<OrgbMode> {
    if let Some((_, mode)) = device.mode(stored) {
        if mode_shows_colour(&mode) {
            return Some(mode);
        }
    }
    if !device.modes.is_empty() {
        let active = &device.modes[device.active_index()];
        if mode_shows_colour(active) {
            return Some(active.clone());
        }
    }
    for mode in &device.modes {
        if mode.name == "Static" && mode.colors_max > 0 {
            return Some(mode.clone());
        }
    }
    for mode in &device.modes {
        if mode.name == "Direct" && mode_shows_colour(mode) {
            return Some(mode.clone());
        }
    }
    for mode in &device.modes {
        if mode.name == "Custom" && mode.has(MODE_HAS_PER_LED_COLOR) {
            return Some(mode.clone());
        }
    }
    for mode in &device.modes {
        if mode.colors_max > 0 {
            return Some(mode.clone());
        }
    }
    for mode in &device.modes {
        if mode.has(MODE_HAS_PER_LED_COLOR) {
            return Some(mode.clone());
        }
    }
    None
}

fn mode_shows_colour(mode: &OrgbMode) -> bool {
    mode.colors_max > 0 || mode.has(MODE_HAS_PER_LED_COLOR)
}

pub fn lighting_release_managed_with(deps: &Deps, out: &mut dyn Write) -> Result<(), String> {
    let mut state = load_lighting();
    if !any_managed(&state) {
        return print_json(out, &lighting_state_report_with(deps));
    }
    if !state.enabled {
        for settings in state.devices.values_mut() {
            settings.managed = false;
        }
        save_lighting(&state)?;
        lightingfx::ensure_animator(&state);
        return print_json(out, &lighting_state_report_with(deps));
    }

    let mut report = lighting_state_report_with(deps);
    let mut issues: Vec<String> = Vec::new();
    let err = deps.access(
        true,
        false,
        providers_for_state(&state),
        &mut |conn, live| {
            let mut conn = conn;
            let mut keys: Vec<String> = state
                .devices
                .iter()
                .filter(|(_, settings)| settings.managed)
                .map(|(key, _)| key.clone())
                .collect();
            keys.sort();
            let mut released: Vec<String> = Vec::new();
            for key in &keys {
                let snapshot = state.devices.get(key).expect("managed settings").clone();
                if let Err(err) = restore_device_with(deps, conn.as_mut(), &live, key, &snapshot) {
                    let name = if snapshot.name.is_empty() {
                        key.clone()
                    } else {
                        snapshot.name.clone()
                    };
                    issues.push(format!("{name}: {err}"));
                    continue;
                }
                if let Some(settings) = state.devices.get_mut(key) {
                    settings.managed = false;
                }
                released.push(key.clone());
            }
            if !released.is_empty() {
                if let Err(err) = save_lighting(&state) {
                    for key in &released {
                        if let Some(settings) = state.devices.get_mut(key) {
                            settings.managed = true;
                        }
                    }
                    return Err(err);
                }
                lightingfx::ensure_animator(&state);
            }
            report = live_report(&state, &after_write_with(deps, conn.as_mut(), &live));
            Ok(())
        },
    );
    if let Err(err) = err {
        issues.push(err);
    }
    if !issues.is_empty() {
        report.error = issues.join("; ");
    }
    print_json(out, &report)
}

/// Pushes stored settings at every adopted device. Called with an accent by
/// the shell when the palette changes (only accent-following devices are
/// touched then) and bare once a session by the Hyprland autostart.
///
/// It prints nothing: it runs behind the desktop, and a device that has gone
/// missing is not an error worth a log line on every wallpaper change.
pub fn lighting_apply_with(deps: &Deps, accent_in: &str) -> Result<(), String> {
    let mut state = load_lighting();
    if !state.enabled || !any_managed(&state) || !lighting_available_with(deps) {
        return Ok(());
    }
    let accent = if accent_in.is_empty() {
        accent_color()
    } else if let Some(hex) = normalize_hex(accent_in) {
        punch_color(&lift_color(&hex))
    } else {
        accent_color()
    };
    // Session restore may bring OpenRGB up; native providers are already
    // supervised by the system. Either way, yield to a user action in flight.
    let err = deps.access(
        false,
        true,
        providers_for_state(&state),
        &mut |conn, live| {
            let mut conn = conn;
            state = apply_live_settings_with(deps, conn.as_mut(), &live, &accent);
            Ok(())
        },
    );
    // At login this is what brings a painted effect back; on a palette change
    // the painter is normally already up and just picks the new accent out of
    // the state it re-reads.
    lightingfx::ensure_animator(&state);
    err
}

pub fn apply_live_settings_with(
    deps: &Deps,
    conn: Option<&mut OrgbConn>,
    live: &[OrgbDevice],
    accent: &str,
) -> LightingState {
    let mut conn = conn;
    let state = remember_first_sight(live);
    if !state.enabled {
        return state;
    }
    let entries: Vec<(String, LightingSettings)> = state
        .devices
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (key, settings) in &entries {
        if settings.managed {
            let _ = apply_one_with(deps, conn.as_deref_mut(), live, key, settings, accent);
        }
    }
    state
}

/// Stores the current look in the device's own memory, so it survives OpenRGB
/// quitting and the machine powering off. Explicit only: on a device with
/// onboard profiles this replaces the one in the active slot.
pub fn lighting_save_to_device_with(
    deps: &Deps,
    key: &str,
    out: &mut dyn Write,
) -> Result<(), String> {
    let state = load_lighting();
    match state.devices.get(key) {
        Some(settings) if settings.managed => {}
        _ => {
            return print_json(
                out,
                &failed(
                    lighting_state_report_with(deps),
                    Err(format!("{key} is not under Redku control")),
                ),
            );
        }
    }
    let mut report = lighting_state_report_with(deps);
    let err = deps.access(true, false, providers_for_key(key), &mut |conn, live| {
        let mut conn = conn;
        let device = find_live(&live, key).ok_or_else(|| format!("{key} is not connected"))?;
        let settings = state.devices.get(key).expect("managed settings");
        let (idx, mode) = resolve_mode(&device, &settings.mode)
            .ok_or_else(|| format!("{key} cannot store a mode"))?;
        if !mode.can_save() {
            return Err(format!(
                "{} does not offer saving {} to the device",
                device.name, mode.name
            ));
        }
        let tuned = tune_mode(&mode, settings, &accent_color());
        // Only OpenRGB modes advertise a manual save (Aura/QMK modes fail the
        // check above), and those keys route through PROVIDER_ALL, so a
        // connection is present here in practice.
        let open = conn
            .as_mut()
            .ok_or_else(|| "OpenRGB is not running".to_string())?;
        open.set_mode(&device, idx, &tuned)?;
        open.save_mode(&device, idx, &tuned)?;
        report = live_report(&state, &after_write_with(deps, conn.as_mut(), &live));
        Ok(())
    });
    print_json(out, &failed(report, err))
}

/// Attaches a reason to a report without dropping the devices it carries, so
/// a refused action leaves the page as it was with an explanation on it.
fn failed(mut report: LightReport, cause: Result<(), String>) -> LightReport {
    if let Err(cause) = cause {
        if report.error.is_empty() {
            report.error = cause;
        }
    }
    report
}

/// Hands one device back: the mode it was on before Redku ever wrote to it,
/// then out of the managed set. Its settings stay on disk, so adopting it
/// again restores the look the user built.
pub fn lighting_release_with(deps: &Deps, key: &str, out: &mut dyn Write) -> Result<(), String> {
    let mut state = load_lighting();
    let managed = state
        .devices
        .get(key)
        .map(|settings| settings.managed)
        .unwrap_or(false);
    if !managed {
        return print_json(out, &lighting_state_report_with(deps));
    }
    if !state.enabled {
        if let Some(settings) = state.devices.get_mut(key) {
            settings.managed = false;
        }
        save_lighting(&state)?;
        lightingfx::ensure_animator(&state);
        return print_json(out, &lighting_state_report_with(deps));
    }

    let mut report = lighting_state_report_with(deps);
    let err = deps.access(true, false, providers_for_key(key), &mut |conn, live| {
        let mut conn = conn;
        let snapshot = state.devices.get(key).expect("managed settings").clone();
        restore_device_with(deps, conn.as_mut(), &live, key, &snapshot)?;
        if let Some(settings) = state.devices.get_mut(key) {
            settings.managed = false;
        }
        if let Err(err) = save_lighting(&state) {
            if let Some(settings) = state.devices.get_mut(key) {
                settings.managed = true;
            }
            return Err(err);
        }
        lightingfx::ensure_animator(&state);
        report = live_report(&state, &after_write_with(deps, conn.as_mut(), &live));
        Ok(())
    });
    print_json(out, &failed(report, err))
}

/// The master switch going off puts every adopted device back. Best effort by
/// design; if the server is already gone there is nothing holding the devices
/// and nothing to restore through.
fn release_all_with(deps: &Deps, state: &LightingState) {
    let providers = providers_for_state(state);
    let mut reachable =
        providers & PROVIDER_AURA != 0 && aura::aura_installed() && aura::aura_server_up();
    if !reachable && providers & PROVIDER_OPENRGB != 0 {
        reachable = server_up();
    }
    if !reachable && providers & PROVIDER_QMK != 0 && qmk::qmk_installed_with(deps.qmk.as_ref()) {
        reachable = true;
    }
    if !reachable {
        return;
    }
    let _ = deps.access(true, false, providers, &mut |conn, live| {
        let mut conn = conn;
        let entries: Vec<(String, LightingSettings)> = state
            .devices
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (key, settings) in &entries {
            if settings.managed {
                let _ = restore_device_with(deps, conn.as_mut(), &live, key, settings);
            }
        }
        Ok(())
    });
}

pub fn restore_device_with(
    deps: &Deps,
    conn: Option<&mut OrgbConn>,
    live: &[OrgbDevice],
    key: &str,
    settings: &LightingSettings,
) -> Result<(), String> {
    let device = find_live(live, key).ok_or_else(|| format!("{key} is not connected"))?;
    if settings.restore.is_empty() {
        return Err(format!("{} has no previous mode to restore", device.name));
    }
    let (idx, mode) = device
        .mode(&settings.restore)
        .ok_or_else(|| format!("{} no longer offers {}", device.name, settings.restore))?;
    if device.provider == aura::AURA_PROVIDER {
        return deps
            .aura
            .write_mode(&device.provider_path, mode.value as u32);
    }
    if device.provider == qmk::QMK_PROVIDER {
        // The board keeps its last colour; no pre-adoption state was captured
        // to restore.
        return Ok(());
    }
    let open = conn.ok_or_else(|| "OpenRGB is not running".to_string())?;
    open.set_mode(&device, idx, &mode)
}

pub fn any_managed(state: &LightingState) -> bool {
    state.devices.values().any(|settings| settings.managed)
}

pub fn providers_for_key(key: &str) -> u8 {
    if key.contains(&format!("#{}:", aura::AURA_PROVIDER)) {
        return PROVIDER_AURA;
    }
    if key.contains(&format!("#{}:", qmk::QMK_PROVIDER)) {
        return PROVIDER_QMK;
    }
    PROVIDER_ALL
}

pub fn providers_for_state(state: &LightingState) -> u8 {
    let mut providers: u8 = 0;
    for (key, settings) in &state.devices {
        if settings.managed {
            providers |= providers_for_key(key);
        }
    }
    providers
}

pub fn find_live(live: &[OrgbDevice], key: &str) -> Option<OrgbDevice> {
    live.iter()
        .find(|device| device_key(device) == key)
        .cloned()
}

pub fn live_key(live: &[OrgbDevice], key: &str) -> bool {
    live.iter().any(|device| device_key(device) == key)
}

// ── applying one device ─────────────────────────────────────────────────────

pub fn apply_one_with(
    deps: &Deps,
    conn: Option<&mut OrgbConn>,
    live: &[OrgbDevice],
    key: &str,
    settings: &LightingSettings,
    accent: &str,
) -> Result<(), String> {
    let device = find_live(live, key).ok_or_else(|| format!("{key} is not connected"))?;
    if device.provider == aura::AURA_PROVIDER {
        if !settings.effect.is_empty() {
            return Err(format!(
                "{} offers its firmware effects, not Redku per-key effects",
                device.name
            ));
        }
        let (_, mode) = resolve_mode(&device, &settings.mode)
            .ok_or_else(|| format!("{} reports no modes", device.name))?;
        return deps.aura.write_effect(
            &device.provider_path,
            &aura::aura_effect_from_mode(&tune_mode(&mode, settings, accent)),
            settings.brightness,
        );
    }
    if device.provider == qmk::QMK_PROVIDER {
        if !settings.effect.is_empty() {
            return Err(format!(
                "{} offers its firmware effects, not Redku per-key effects",
                device.name
            ));
        }
        let (_, mode) = resolve_mode(&device, &settings.mode)
            .ok_or_else(|| format!("{} reports no modes", device.name))?;
        return qmk::qmk_apply_with(
            deps.qmk.as_ref(),
            &tune_mode(&mode, settings, accent),
            settings.brightness,
        );
    }
    // A Redku effect: sit the device in its per-LED mode and paint. An
    // animated one is then drawn frame by frame by the painter; a still one
    // is this one write, so a fixed colour needs no process behind it.
    if !settings.effect.is_empty() {
        let open = conn.ok_or_else(|| "OpenRGB is not running".to_string())?;
        let (idx, mut mode) = lightingfx::paint_mode(&device).ok_or_else(|| {
            format!(
                "{} cannot be painted by Redku; pick one of its own effects",
                device.name
            )
        })?;
        if mode.has(MODE_HAS_BRIGHTNESS) {
            mode.bri = mode.bri_max; // the effect scales the colour itself
        }
        open.set_mode(&device, idx, &mode)?;
        if settings.effect != "solid" {
            return Ok(());
        }
        let base = color_values(settings, accent, 1)
            .first()
            .copied()
            .unwrap_or(0x00FF_FFFF);
        let bri = if settings.brightness >= 0 {
            settings.brightness as f64 / 100.0
        } else {
            1.0
        };
        let positions = vec![0.0f64; device.led_count.max(0) as usize];
        return open.set_leds(
            &device,
            &lightingfx::fx_frame("solid", &positions, 0.0, 0.0, bri, base),
        );
    }
    let (idx, mode) = resolve_mode(&device, &settings.mode)
        .ok_or_else(|| format!("{} reports no modes", device.name))?;
    let tuned = tune_mode(&mode, settings, accent);
    let has_per_led = mode.has(MODE_HAS_PER_LED_COLOR);
    let open = conn.ok_or_else(|| "OpenRGB is not running".to_string())?;
    open.set_mode(&device, idx, &tuned)?;
    if !has_per_led {
        return Ok(());
    }
    paint_leds(open, &device, settings, accent)
}

/// The stored mode by name, or the mode the device is on now when a firmware
/// update renamed or dropped it. A vanished mode must not stop the rest of
/// the settings from applying.
pub fn resolve_mode(device: &OrgbDevice, name: &str) -> Option<(usize, OrgbMode)> {
    if device.modes.is_empty() {
        return None;
    }
    if !name.is_empty() {
        if let Some(found) = device.mode(name) {
            return Some(found);
        }
    }
    let idx = device.active_index();
    Some((idx, device.modes[idx].clone()))
}

/// Folds the user's choices into the mode the device reported. Anything the
/// user did not set, or the mode does not offer, is echoed back untouched.
pub fn tune_mode(mode: &OrgbMode, settings: &LightingSettings, accent: &str) -> OrgbMode {
    let mut out = mode.clone();
    if mode.colors_max > 0 {
        let colors = color_values(settings, accent, mode.colors_max as usize);
        if colors.len() >= mode.colors_min as usize {
            out.colors = colors;
            out.color_mode = 2; // MODE_COLORS_MODE_SPECIFIC
        }
    }
    if mode.has(MODE_HAS_BRIGHTNESS) && settings.brightness >= 0 {
        out.bri = scale_to(settings.brightness, mode.bri_min, mode.bri_max);
    }
    if mode.has(openrgb::MODE_HAS_SPEED) && settings.speed >= 0 {
        out.speed = scale_to(settings.speed, mode.speed_min, mode.speed_max);
    }
    if let Some(value) = direction_value(mode, &settings.direction) {
        out.direction = value;
    }
    out
}

/// Colours a per-LED mode: each zone separately when the user coloured them
/// apart, otherwise the whole device in one colour.
fn paint_leds(
    conn: &mut OrgbConn,
    device: &OrgbDevice,
    settings: &LightingSettings,
    accent: &str,
) -> Result<(), String> {
    let base = color_values(settings, accent, 1);
    let Some(first) = base.first().copied() else {
        return Ok(());
    };
    if device.zones.len() > 1 && !settings.zone_colors.is_empty() {
        for (i, zone) in device.zones.iter().enumerate() {
            let mut color = first;
            if let Some(hex) = settings.zone_colors.get(&zone.name) {
                if let Some(value) = color_value(hex) {
                    color = value;
                }
            }
            conn.set_zone_leds(device, i, &repeat(color, zone.leds as usize))?;
        }
        return Ok(());
    }
    if device.led_count == 0 {
        return Ok(());
    }
    conn.set_leds(device, &repeat(first, device.led_count.max(0) as usize))
}

fn repeat(color: u32, count: usize) -> Vec<u32> {
    vec![color; count]
}

/// The colours to send, from the palette accent or the fixed colours the user
/// picked, padded to the count the mode wants.
pub fn color_values(settings: &LightingSettings, accent: &str, want: usize) -> Vec<u32> {
    let hexes: Vec<String> = if settings.source == "fixed" && !settings.colors.is_empty() {
        settings.colors.clone()
    } else if settings.source == "fixed" {
        vec![LIGHTING_FALLBACK.to_string()]
    } else {
        let mut with_accent = vec![accent.to_string()];
        with_accent.extend(settings.colors.iter().cloned());
        with_accent
    };
    let mut out: Vec<u32> = Vec::with_capacity(want);
    for hex in &hexes {
        if out.len() == want {
            break;
        }
        if let Some(value) = color_value(hex) {
            out.push(value);
        }
    }
    while out.len() < want {
        let Some(last) = out.last().copied() else {
            break;
        };
        out.push(last);
    }
    out
}

/// Packs #RRGGBB the way OpenRGB does: red in the low byte.
pub fn color_value(hex: &str) -> Option<u32> {
    let normalized = normalize_hex(hex)?;
    let value = u32::from_str_radix(&normalized[1..], 16).ok()?;
    let red = (value >> 16) & 0xFF;
    let green = (value >> 8) & 0xFF;
    let blue = value & 0xFF;
    Some(red | (green << 8) | (blue << 16))
}

pub fn direction_value(mode: &OrgbMode, name: &str) -> Option<u32> {
    openrgb::ORGB_DIRECTIONS
        .iter()
        .find(|entry| entry.name == name && mode.has(entry.flag))
        .map(|entry| entry.val)
}

/// Maps a percentage onto whatever range the mode advertises. Some devices
/// report min above max (a bigger raw number is slower), and the same
/// arithmetic keeps 0% slowest and 100% fastest on those too.
pub fn scale_to(percent: i32, min: u32, max: u32) -> u32 {
    let percent = clamp_percent(percent);
    let lo = min as f64;
    let hi = max as f64;
    (lo + (hi - lo) * (percent as f64) / 100.0 + 0.5) as u32
}

/// `scale_to`'s inverse, for showing a device's own value as a share of its
/// range.
pub fn as_percent(raw: u32, min: u32, max: u32) -> i32 {
    if min == max {
        return 100;
    }
    let percent = ((raw as f64) - (min as f64)) / ((max as f64) - (min as f64)) * 100.0;
    clamp_percent((percent + 0.5) as i32)
}

pub fn clamp_percent(value: i32) -> i32 {
    value.clamp(0, 100)
}

pub fn normalize_hexes(input: &[String]) -> Vec<String> {
    input.iter().filter_map(|hex| normalize_hex(hex)).collect()
}

pub fn normalize_hex(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_uppercase()))
}

// ── the palette accent ──────────────────────────────────────────────────────

/// Where matugen writes the desktop palette on every wallpaper change. The
/// painter watches it too, so a retint reaches the keyboard.
pub fn palette_path() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::paths::home_dir().join(".cache"));
    base.join("redku").join("hypr-colors.lua")
}

/// The desktop's current accent, lifted to something a keyboard can show.
pub fn accent_color() -> String {
    let Ok(bytes) = std::fs::read(palette_path()) else {
        return LIGHTING_FALLBACK.to_string();
    };
    match find_active_hex(&bytes) {
        Some(hex) => punch_color(&lift_color(&format!("#{hex}"))),
        None => LIGHTING_FALLBACK.to_string(),
    }
}

/// `active = "#RRGGBB"` in the palette Lua, first match, the way the Go
/// regexp `active\s*=\s*"#?([0-9a-fA-F]{6})"` reads it — hand-scanned because
/// this crate carries no regex dependency.
fn find_active_hex(bytes: &[u8]) -> Option<String> {
    let needle: &[u8] = b"active";
    let mut search_from = 0usize;
    loop {
        let start = find_subslice(&bytes[search_from..], needle)? + search_from;
        let mut i = start + needle.len();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            search_from = start + 1;
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'"') {
            search_from = start + 1;
            continue;
        }
        i += 1;
        if bytes.get(i) == Some(&b'#') {
            i += 1;
        }
        if i + 6 > bytes.len()
            || !bytes[i..i + 6].iter().all(|b| b.is_ascii_hexdigit())
            || bytes.get(i + 6) != Some(&b'"')
        {
            search_from = start + 1;
            continue;
        }
        return Some(String::from_utf8_lossy(&bytes[i..i + 6]).to_uppercase());
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Scales a very dark accent up until its brightest channel is visible. A
/// near-black palette would otherwise read as a broken keyboard rather than a
/// dark theme.
pub fn lift_color(hex: &str) -> String {
    let Some(normalized) = normalize_hex(hex) else {
        return LIGHTING_FALLBACK.to_string();
    };
    let Ok(value) = u32::from_str_radix(&normalized[1..], 16) else {
        return LIGHTING_FALLBACK.to_string();
    };
    let mut red = ((value >> 16) & 0xFF) as i32;
    let mut green = ((value >> 8) & 0xFF) as i32;
    let mut blue = (value & 0xFF) as i32;
    let max = red.max(green).max(blue);
    if max == 0 {
        return LIGHTING_FALLBACK.to_string();
    }
    if max < LIGHTING_MIN_CHANNEL {
        red = red * LIGHTING_MIN_CHANNEL / max;
        green = green * LIGHTING_MIN_CHANNEL / max;
        blue = blue * LIGHTING_MIN_CHANNEL / max;
    }
    format!(
        "#{:02X}{:02X}{:02X}",
        red.min(255),
        green.min(255),
        blue.min(255)
    )
}

/// Restores saturation in a washed-out bright accent so an LED shows the hue,
/// not near-white. It pulls the non-dominant channels away from the top one,
/// lifting chroma while keeping the hue (the gaps scale together) and the
/// brightness (the top channel is fixed). A near-grey accent passes through.
pub fn punch_color(hex: &str) -> String {
    let Some(normalized) = normalize_hex(hex) else {
        return LIGHTING_FALLBACK.to_string();
    };
    let Ok(value) = u32::from_str_radix(&normalized[1..], 16) else {
        return LIGHTING_FALLBACK.to_string();
    };
    let mut red = ((value >> 16) & 0xFF) as i32;
    let mut green = ((value >> 8) & 0xFF) as i32;
    let mut blue = (value & 0xFF) as i32;
    let hi = red.max(green).max(blue);
    let lo = red.min(green).min(blue);
    if hi > LIGHTING_WASH_MAX && hi - lo < LIGHTING_WASH_SPREAD {
        red = (hi - (hi - red) * LIGHTING_WASH_GAIN).clamp(0, 255);
        green = (hi - (hi - green) * LIGHTING_WASH_GAIN).clamp(0, 255);
        blue = (hi - (hi - blue) * LIGHTING_WASH_GAIN).clamp(0, 255);
    }
    format!("#{red:02X}{green:02X}{blue:02X}")
}

// ── the OpenRGB server ──────────────────────────────────────────────────────

/// Is an SDK server listening now? A user running the OpenRGB GUI has one,
/// and Redku uses it rather than starting a second.
fn server_up() -> bool {
    let Ok(addr) = ORGB_ADDR.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

/// Uses the running server, or starts Redku's own as a transient host job so
/// it is supervised, logged, and stoppable by name. The second return says
/// Redku started it, which matters: OpenRGB accepts connections before it has
/// finished finding devices, so a cold start needs a moment more before the
/// empty device list can be believed.
fn connect_server() -> Result<(OrgbConn, bool), String> {
    if let Ok(conn) = OrgbConn::dial(Duration::from_secs(2)) {
        return Ok((conn, false));
    }
    start_server()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(conn) = OrgbConn::dial(Duration::from_secs(2)) {
            return Ok((conn, true));
        }
        if Instant::now() > deadline {
            return Err(format!("OpenRGB did not answer on {ORGB_ADDR}"));
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// Runs OpenRGB headless, bound to loopback: no window, no tray, and nothing
/// reachable from the network.
fn start_server() -> Result<(), String> {
    let output = Command::new("redku-host")
        .args([
            "transient",
            "start",
            LIGHTING_UNIT,
            "--prop",
            "Description=OpenRGB SDK server for Redku lighting",
            "--env",
            "QT_QPA_PLATFORM=offscreen",
            "--",
            "openrgb",
            "--server",
            "--server-host",
            "127.0.0.1",
        ])
        .output()
        .map_err(|err| format!("could not start OpenRGB: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
    combined.push_str(&String::from_utf8_lossy(&output.stderr));
    Err(format!("could not start OpenRGB: {}", combined.trim()))
}

/// Stops only the unit Redku starts. A server the user runs themselves is
/// theirs; Redku never takes it down.
fn stop_server() {
    let _ = Command::new("redku-host")
        .args(["transient", "stop", LIGHTING_UNIT])
        .status();
}

// ── test environment ────────────────────────────────────────────────────────

/// Serialised env + temp config/cache/runtime/bin for tests that touch the
/// lighting state file or probe PATH. Restores the environment on drop.
#[cfg(test)]
pub(crate) struct TestEnv {
    dir: crate::test_support::TempDir,
    _lock: std::sync::MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

#[cfg(test)]
impl TestEnv {
    pub fn new(label: &str) -> TestEnv {
        let lock = crate::test_support::env_lock();
        let keys = [
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_RUNTIME_DIR",
            "PATH",
        ];
        let saved: Vec<(&'static str, Option<std::ffi::OsString>)> = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        let dir = crate::test_support::TempDir::new(label);
        for sub in ["config", "cache", "runtime", "bin"] {
            std::fs::create_dir_all(dir.path().join(sub)).expect("create env subdir");
        }
        std::env::set_var("XDG_CONFIG_HOME", dir.path().join("config"));
        std::env::set_var("XDG_CACHE_HOME", dir.path().join("cache"));
        std::env::set_var("XDG_RUNTIME_DIR", dir.path().join("runtime"));
        std::env::set_var("PATH", dir.path().join("bin"));
        let palette_dir = dir.path().join("cache").join("redku");
        std::fs::create_dir_all(&palette_dir).expect("palette dir");
        std::fs::write(
            palette_dir.join("hypr-colors.lua"),
            "return { active = \"#F25623\" }\n",
        )
        .expect("write palette");
        TestEnv {
            dir,
            _lock: lock,
            saved,
        }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }
}

#[cfg(test)]
impl Drop for TestEnv {
    fn drop(&mut self) {
        for (key, value) in self.saved.iter().rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::openrgb::test_fixtures::fixture_device;
    use super::*;
    use std::io::Read;
    use std::sync::{Arc, Mutex};

    fn settings_with(name: &str) -> LightingSettings {
        LightingSettings {
            name: name.to_string(),
            brightness: -1,
            speed: -1,
            source: "accent".to_string(),
            ..LightingSettings::default()
        }
    }

    fn dram_stick(address: u32, bus: i32, slot: &str) -> OrgbDevice {
        OrgbDevice {
            name: "ENE DRAM".to_string(),
            vendor: "ENE".to_string(),
            device_type: "DRAM".to_string(),
            address,
            location: format!(
                "I2C: SMBus PIIX4 adapter port 0 at 0b00 (/dev/i2c-{bus}), address {slot}"
            ),
            modes: vec![
                OrgbMode {
                    name: "Direct".to_string(),
                    flags: openrgb::MODE_HAS_PER_LED_COLOR,
                    ..OrgbMode::default()
                },
                OrgbMode {
                    name: "Breathing".to_string(),
                    value: 2,
                    flags: openrgb::MODE_HAS_SPEED | openrgb::MODE_HAS_PER_LED_COLOR,
                    ..OrgbMode::default()
                },
                OrgbMode {
                    name: "Rainbow".to_string(),
                    value: 5,
                    flags: openrgb::MODE_HAS_SPEED,
                    ..OrgbMode::default()
                },
            ],
            ..OrgbDevice::default()
        }
    }

    fn follow_test_device(name: &str, modes: Vec<OrgbMode>) -> OrgbDevice {
        OrgbDevice {
            provider: aura::AURA_PROVIDER.to_string(),
            provider_path: format!("/test/{}", name.replace(' ', "-")),
            name: name.to_string(),
            serial: format!("{}:{name}", aura::AURA_PROVIDER),
            active_mode: 0,
            modes,
            ..OrgbDevice::default()
        }
    }

    fn fake_access_deps(
        live: Vec<OrgbDevice>,
        aura_ops: Arc<dyn aura::AuraOps>,
    ) -> (Deps, Arc<Mutex<Vec<u8>>>) {
        let providers_seen: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let record = providers_seen.clone();
        let deps = Deps {
            aura: aura_ops,
            qmk: Arc::new(qmk::FakeQmk::default()),
            access: Arc::new(move |_deps, _wait, _may_start, providers, job| {
                record.lock().expect("providers lock").push(providers);
                job(None, live.clone())
            }),
        };
        (deps, providers_seen)
    }

    fn run_report(deps: &Deps, args: &[&str]) -> LightReport {
        let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let mut out: Vec<u8> = Vec::new();
        run_lighting_with(deps, &owned, &mut out).expect("run lighting command");
        serde_json::from_slice(&out).expect("parse light report")
    }

    fn save_state(enabled: bool, devices: BTreeMap<String, LightingSettings>) {
        save_lighting(&LightingState { enabled, devices }).expect("save lighting");
    }

    #[test]
    fn color_value_packs_red_low() {
        assert_eq!(color_value("#F25623"), Some(0x2356F2));
        assert_eq!(color_value("nope"), None);
    }

    #[test]
    fn tune_mode_only_touches_what_the_mode_offers() {
        let device = fixture_device();
        let settings = LightingSettings {
            source: "fixed".to_string(),
            colors: vec!["#F25623".to_string()],
            brightness: 100,
            speed: 0,
            ..LightingSettings::default()
        };
        let (_, static_mode) = device.mode("Static").expect("Static");
        let got = tune_mode(&static_mode, &settings, "#000000");
        assert_eq!(got.colors, vec![0x2356F2]);
        assert_eq!(got.bri, static_mode.bri_max);
        assert_eq!(
            got.speed, static_mode.speed,
            "no-speed mode keeps device value"
        );

        let (_, wave) = device.mode("Wave").expect("Wave");
        let got = tune_mode(&wave, &settings, "#000000");
        assert!(got.colors.is_empty());
        // The device reports speed_min above speed_max, so 0% is its slow end.
        assert_eq!(got.speed, wave.speed_min);
        assert_eq!(got.bri, wave.bri);

        let mut unset = settings.clone();
        unset.brightness = -1;
        unset.speed = -1;
        assert_eq!(
            tune_mode(&static_mode, &unset, "#000000").bri,
            static_mode.bri
        );
    }

    #[test]
    fn tune_mode_direction_must_be_offered() {
        let device = fixture_device();
        let (_, wave) = device.mode("Wave").expect("Wave");
        let (_, static_mode) = device.mode("Static").expect("Static");
        let down = LightingSettings {
            direction: "Down".to_string(),
            brightness: -1,
            speed: -1,
            ..LightingSettings::default()
        };
        assert_eq!(tune_mode(&wave, &down, "").direction, 3);
        let horizontal = LightingSettings {
            direction: "Horizontal".to_string(),
            brightness: -1,
            speed: -1,
            ..LightingSettings::default()
        };
        assert_eq!(tune_mode(&wave, &horizontal, "").direction, wave.direction);
        let left = LightingSettings {
            direction: "Left".to_string(),
            brightness: -1,
            speed: -1,
            ..LightingSettings::default()
        };
        assert_eq!(
            tune_mode(&static_mode, &left, "").direction,
            static_mode.direction
        );
    }

    #[test]
    fn accent_source_follows_the_palette() {
        let mut settings = LightingSettings {
            source: "accent".to_string(),
            brightness: -1,
            speed: -1,
            ..LightingSettings::default()
        };
        assert_eq!(color_values(&settings, "#112233", 1), vec![0x332211]);
        settings.source = "fixed".to_string();
        settings.colors = vec!["#F25623".to_string()];
        assert_eq!(color_values(&settings, "#112233", 1), vec![0x2356F2]);
        // A two-colour mode with one stored colour repeats it, not black.
        let padded = color_values(&settings, "#112233", 2);
        assert_eq!(padded.len(), 2);
        assert_eq!(padded[1], padded[0]);
    }

    #[test]
    fn scale_to_handles_inverted_ranges() {
        assert_eq!(scale_to(100, 0, 3), 3);
        assert_eq!(scale_to(50, 0, 100), 50);
        assert_eq!(scale_to(100, 245, 225), 225);
        assert_eq!(as_percent(225, 245, 225), 100);
        assert_eq!(as_percent(2, 0, 3), 67);
    }

    #[test]
    fn lift_color_keeps_dark_palettes_visible() {
        assert_eq!(lift_color("#0A0806"), "#604C39");
        assert_eq!(lift_color("#DEC2A2"), "#DEC2A2");
        assert_eq!(lift_color("#000000"), LIGHTING_FALLBACK);
        assert_eq!(lift_color("garbage"), LIGHTING_FALLBACK);
    }

    #[test]
    fn punch_color_restores_washed_out_accents() {
        assert_eq!(punch_color("#E6D2C8"), "#E6BEAA");
        assert_eq!(punch_color("#F25623"), "#F25623");
        assert_eq!(punch_color("#C8C8C8"), "#C8C8C8");
        assert_eq!(punch_color("#303030"), "#303030");
        assert_eq!(punch_color("garbage"), LIGHTING_FALLBACK);
    }

    #[test]
    fn device_key_ignores_the_port() {
        let a = OrgbDevice {
            name: "Board".to_string(),
            serial: "SN1".to_string(),
            location: "HID: /dev/hidraw0".to_string(),
            ..OrgbDevice::default()
        };
        let b = OrgbDevice {
            location: "HID: /dev/hidraw3".to_string(),
            ..a.clone()
        };
        assert_eq!(device_key(&a), device_key(&b));
        let serial_less = OrgbDevice {
            name: "Board".to_string(),
            ..OrgbDevice::default()
        };
        assert_ne!(device_key(&serial_less), device_key(&a));
    }

    #[test]
    fn device_key_separates_identical_smbus_sticks() {
        let first = dram_stick(0, 8, "0x71");
        let second = dram_stick(1, 8, "0x73");
        assert_ne!(device_key(&first), device_key(&second));
        let moved = dram_stick(0, 9, "0x71");
        assert_eq!(device_key(&moved), device_key(&first));
        assert_eq!(
            device_key(&first),
            "ENE DRAM#smbus:SMBus PIIX4 adapter port 0 at 0b00@0x71"
        );
        let pad = OrgbDevice {
            name: "Pad".to_string(),
            location: "HID: /dev/hidraw4".to_string(),
            ..OrgbDevice::default()
        };
        assert_eq!(device_key(&pad), "Pad");
    }

    #[test]
    fn state_defaults_to_off_and_survives_garbage() {
        let env = TestEnv::new("lighting-state-defaults");
        let initial = load_lighting();
        assert!(!initial.enabled && initial.devices.is_empty());

        let mut devices = BTreeMap::new();
        devices.insert(
            "Board#SN1".to_string(),
            LightingSettings {
                name: "Board".to_string(),
                managed: true,
                mode: "Static".to_string(),
                source: "fixed".to_string(),
                colors: vec!["#F25623".to_string()],
                brightness: 80,
                speed: -1,
                restore: "Direct".to_string(),
                ..LightingSettings::default()
            },
        );
        save_state(true, devices);
        let got = load_lighting();
        assert!(got.enabled);
        let board = &got.devices["Board#SN1"];
        assert_eq!(board.mode, "Static");
        assert_eq!(board.restore, "Direct");

        std::fs::write(lighting_path(), b"{{{").expect("write garbage");
        let st = load_lighting();
        assert!(!st.enabled && st.devices.is_empty(), "must fail closed");
        let _ = env.path();
    }

    #[test]
    fn first_sight_gives_every_shared_stick_its_own_copy() {
        let _env = TestEnv::new("lighting-first-sight");
        save_state(
            true,
            BTreeMap::from([(
                "ENE DRAM".to_string(),
                LightingSettings {
                    name: "ENE DRAM".to_string(),
                    managed: true,
                    mode: "Breathing".to_string(),
                    effect: "pulse".to_string(),
                    source: "accent".to_string(),
                    colors: vec!["#E79389".to_string()],
                    brightness: -1,
                    speed: 40,
                    restore: "Rainbow".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );
        let first = dram_stick(0, 8, "0x71");
        let second = dram_stick(1, 8, "0x73");

        let mut st = remember_first_sight(&[first.clone(), second.clone()]);
        assert!(!st.devices.contains_key("ENE DRAM"));
        let a = st.devices.get(&device_key(&first)).expect("first stick");
        let b = st.devices.get(&device_key(&second)).expect("second stick");
        for settings in [a, b] {
            assert!(settings.managed);
            assert_eq!(settings.mode, "Breathing");
            assert_eq!(settings.effect, "pulse");
            assert_eq!(settings.speed, 40);
            assert_eq!(settings.restore, "Rainbow");
            assert_eq!(settings.colors.len(), 1);
        }
        st.devices
            .get_mut(&device_key(&first))
            .expect("first stick mut")
            .colors[0] = "#000000".to_string();
        assert_eq!(
            st.devices[&device_key(&second)].colors[0],
            "#E79389",
            "sticks must not share one settings value"
        );
        assert_eq!(load_lighting().devices.len(), 2);
    }

    #[test]
    fn release_restores_only_the_chosen_stick() {
        let _env = TestEnv::new("lighting-release-stick");
        let first = dram_stick(4, 8, "0x71");
        let second = dram_stick(7, 8, "0x73");
        let managed = || LightingSettings {
            name: "ENE DRAM".to_string(),
            managed: true,
            mode: "Breathing".to_string(),
            source: "accent".to_string(),
            brightness: -1,
            speed: -1,
            restore: "Rainbow".to_string(),
            ..LightingSettings::default()
        };
        save_state(
            true,
            BTreeMap::from([
                (device_key(&first), managed()),
                (device_key(&second), managed()),
            ]),
        );

        // Scripted OpenRGB server: reads one packet and reports it back.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");
        let (sender, receiver) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut header = [0u8; 16];
            stream.read_exact(&mut header).expect("read header");
            let device = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let id = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
            let size = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
            let mut body = vec![0u8; size as usize];
            stream.read_exact(&mut body).expect("read body");
            sender.send((device, id)).expect("send packet");
        });

        let live = vec![first.clone(), second.clone()];
        let record = Arc::new(Mutex::new(Vec::new()));
        let record_clone = record.clone();
        let deps = Deps {
            aura: Arc::new(aura::FakeAura::new(Vec::new())),
            qmk: Arc::new(qmk::FakeQmk::default()),
            access: Arc::new(move |_deps, _wait, _may, providers, job| {
                record_clone.lock().expect("record lock").push(providers);
                let stream = TcpStream::connect(addr).expect("connect scripted server");
                let conn = OrgbConn::from_stream(stream, Duration::from_secs(1), 5);
                job(Some(conn), live.clone())
            }),
        };
        let key = device_key(&second);
        run_report(&deps, &["release", &key]);
        let (device, id) = receiver.recv().expect("captured packet");
        server.join().expect("join server");
        assert_eq!(id, openrgb::PKT_UPDATE_MODE);
        assert_eq!(device, second.address);

        let st = load_lighting();
        assert!(!st.devices[&device_key(&second)].managed);
        assert!(
            st.devices[&device_key(&first)].managed,
            "releasing one stick released the other"
        );
    }

    #[test]
    fn set_merges_without_clobbering() {
        let _env = TestEnv::new("lighting-set-merge");
        save_state(
            false,
            BTreeMap::from([(
                "Board#SN1".to_string(),
                LightingSettings {
                    name: "Board".to_string(),
                    mode: "Static".to_string(),
                    source: "accent".to_string(),
                    brightness: -1,
                    speed: -1,
                    restore: "Direct".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );
        let report = run_report(
            &Deps::real(),
            &[
                "set",
                "Board#SN1",
                r#"{"colors":["f25623"],"source":"fixed","brightness":40}"#,
            ],
        );
        assert!(report.error.is_empty(), "report error: {}", report.error);
        let got = &load_lighting().devices["Board#SN1"];
        assert_eq!(got.source, "fixed");
        assert_eq!(got.colors, vec!["#F25623".to_string()]);
        assert_eq!(got.brightness, 40);
        assert_eq!(got.speed, -1);
        assert_eq!(got.mode, "Static");
        assert_eq!(got.restore, "Direct");
        assert_eq!(got.name, "Board");
        assert!(!got.managed, "patching settings must not adopt a device");
    }

    #[test]
    fn release_keeps_settings_and_drops_control() {
        let _env = TestEnv::new("lighting-release-keeps");
        save_state(
            false,
            BTreeMap::from([(
                "Board#SN1".to_string(),
                LightingSettings {
                    name: "Board".to_string(),
                    managed: true,
                    mode: "Static".to_string(),
                    source: "fixed".to_string(),
                    colors: vec!["#F25623".to_string()],
                    brightness: 80,
                    speed: -1,
                    restore: "Direct".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );
        run_report(&Deps::real(), &["set", "Board#SN1", r#"{"managed":false}"#]);
        let got = &load_lighting().devices["Board#SN1"];
        assert!(!got.managed);
        assert_eq!(got.mode, "Static");
        assert_eq!(got.brightness, 80);
        assert_eq!(got.colors.len(), 1);
    }

    #[test]
    fn aura_release_failure_keeps_device_managed() {
        let _env = TestEnv::new("lighting-aura-release-fail");
        let state = aura::AuraState {
            path: "/xyz/ljones/aura/keyboard".to_string(),
            name: "Keyboard".to_string(),
            mode: aura::AURA_STATIC,
            modes: vec![aura::AURA_STATIC],
            brightness: 3,
            ..aura::AuraState::default()
        };
        let device = aura::aura_device_view(&state);
        let key = device_key(&device);
        save_state(
            true,
            BTreeMap::from([(
                key.clone(),
                LightingSettings {
                    name: device.name.clone(),
                    managed: true,
                    mode: "Static".to_string(),
                    source: "accent".to_string(),
                    brightness: 90,
                    speed: -1,
                    restore: "Static".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );

        let fake = Arc::new(aura::FakeAura::failing_restore(
            vec![state],
            "restore failed",
        ));
        let live = vec![device];
        let deps = Deps {
            aura: fake,
            qmk: Arc::new(qmk::FakeQmk::default()),
            access: Arc::new(move |_deps, _wait, _may, _providers, job| job(None, live.clone())),
        };
        let report = run_report(&deps, &["release", &key]);
        assert_eq!(report.error, "restore failed");
        assert!(
            load_lighting().devices[&key].managed,
            "failed hand-back must stay managed so it can be retried"
        );
    }

    #[test]
    fn apply_is_a_no_op_until_the_user_opts_in() {
        let _env = TestEnv::new("lighting-apply-noop");
        // Lighting off: nothing to do even with a device on file.
        save_state(
            false,
            BTreeMap::from([(
                "Board#SN1".to_string(),
                LightingSettings {
                    name: "Board".to_string(),
                    managed: true,
                    mode: "Static".to_string(),
                    brightness: -1,
                    speed: -1,
                    ..LightingSettings::default()
                },
            )]),
        );
        lighting_apply_with(&Deps::real(), "").expect("apply with lighting off");
        // Lighting on, but no device adopted: still nothing to do.
        save_state(
            true,
            BTreeMap::from([(
                "Board#SN1".to_string(),
                LightingSettings {
                    name: "Board".to_string(),
                    mode: "Static".to_string(),
                    brightness: -1,
                    speed: -1,
                    ..LightingSettings::default()
                },
            )]),
        );
        lighting_apply_with(&Deps::real(), "").expect("apply with nothing adopted");
    }

    #[test]
    fn state_report_does_not_touch_hardware() {
        let env = TestEnv::new("lighting-state-report");
        std::fs::write(palette_path(), "return {\n    active = \"#dec2a2\",\n}\n")
            .expect("write palette");
        save_state(
            false,
            BTreeMap::from([("Board#SN1".to_string(), settings_with("Board"))]),
        );
        let report = lighting_state_report_with(&Deps::real());
        assert!(!report.available, "openrgb is not on PATH here");
        assert!(!report.enabled);
        // accentColor punches a washed-out accent; punchColor is idempotent,
        // so this does not drift on a re-read.
        assert_eq!(report.accent, "#DEA666");
        assert_eq!(report.devices.len(), 1);
        assert_eq!(report.devices[0].key, "Board#SN1");
        assert!(
            !report.devices[0].online,
            "saved devices should list offline"
        );
        assert!(report.devices[0].modes.is_empty());
        let _ = env.path();
    }

    #[test]
    fn aura_only_apply_skips_openrgb() {
        let env = TestEnv::new("lighting-aura-only-apply");
        // Fake provider binaries on PATH so the available check passes, the
        // way the Go test stubs asusd/openrgb onto PATH.
        for name in ["asusd", "openrgb"] {
            use std::os::unix::fs::PermissionsExt;
            let script = env.path().join("bin").join(name);
            std::fs::write(&script, "#!/bin/sh\n").expect("write fake provider");
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake provider");
        }
        let state = aura::AuraState {
            path: "/xyz/ljones/aura/keyboard".to_string(),
            name: "Keyboard".to_string(),
            mode: aura::AURA_STATIC,
            modes: vec![aura::AURA_STATIC],
            brightness: 3,
            ..aura::AuraState::default()
        };
        let device = aura::aura_device_view(&state);
        save_state(
            true,
            BTreeMap::from([(
                device_key(&device),
                LightingSettings {
                    name: device.name.clone(),
                    managed: true,
                    mode: "Static".to_string(),
                    source: "accent".to_string(),
                    brightness: 90,
                    speed: -1,
                    ..LightingSettings::default()
                },
            )]),
        );

        let fake = Arc::new(aura::FakeAura::new(vec![state]));
        let writes = fake.writes.clone();
        let live = vec![device];
        let (deps, providers_seen) = {
            let fake_dyn: Arc<dyn aura::AuraOps> = fake.clone();
            let record = Arc::new(Mutex::new(Vec::new()));
            let recorded = record.clone();
            let inner_live = live.clone();
            let deps = Deps {
                aura: fake_dyn,
                qmk: Arc::new(qmk::FakeQmk::default()),
                access: Arc::new(move |_deps, _wait, _may, providers, job| {
                    recorded.lock().expect("record lock").push(providers);
                    job(None, inner_live.clone())
                }),
            };
            (deps, record)
        };
        lighting_apply_with(&deps, "#112233").expect("apply");
        assert!(
            !writes.lock().expect("writes lock").is_empty(),
            "Aura-only apply did not write the native keyboard"
        );
        assert_eq!(
            providers_seen.lock().expect("providers lock").as_slice(),
            &[PROVIDER_AURA],
            "Aura-only apply must not route through OpenRGB"
        );
        let _ = providers_seen;
    }

    #[test]
    fn lighting_lock_serializes_writers() {
        let _env = TestEnv::new("lighting-lock");
        let guard = lighting_lock(true).expect("first lock");
        let contended = lighting_lock(false);
        assert_eq!(
            contended.err().as_deref(),
            Some("another lighting change is in flight")
        );
        drop(guard);
        let _again = lighting_lock(false).expect("lock after release");
    }

    // ── follow ──────────────────────────────────────────────────────────────

    fn colour_mode_of(name: &str, value: i32, flags: u32, colors: u32) -> OrgbMode {
        OrgbMode {
            name: name.to_string(),
            value,
            flags,
            colors_min: colors,
            colors_max: colors,
            ..OrgbMode::default()
        }
    }

    #[test]
    fn follow_chooses_static_and_paints_accent() {
        let _env = TestEnv::new("follow-static");
        save_state(true, BTreeMap::new());
        let device = follow_test_device(
            "Colourless board",
            vec![
                colour_mode_of("Wave", 3, openrgb::MODE_HAS_SPEED, 0),
                colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1),
            ],
        );
        let key = device_key(&device);
        let fake = Arc::new(aura::FakeAura::new(Vec::new()));
        let writes = fake.writes.clone();
        let (deps, _seen) = fake_access_deps(vec![device], fake);
        let report = run_report(&deps, &["follow", &key, "on"]);

        let settings = &load_lighting().devices[&key];
        assert!(settings.managed);
        assert_eq!(settings.source, "accent");
        assert_eq!(settings.mode, "Static");
        assert_eq!(settings.restore, "Wave");
        {
            let writes = writes.lock().expect("writes lock");
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].1.mode, 0);
            assert_eq!(
                writes[0].1.colour1,
                aura::AuraColour {
                    r: 0xF2,
                    g: 0x56,
                    b: 0x23
                }
            );
        }
        assert_eq!(report.devices.len(), 1);
        assert!(report.devices[0].following);
    }

    #[test]
    fn follow_keeps_stored_colour_mode() {
        let _env = TestEnv::new("follow-keeps-mode");
        let device = follow_test_device(
            "Mode keeper",
            vec![
                colour_mode_of("Wave", 3, openrgb::MODE_HAS_SPEED, 0),
                colour_mode_of("Glow", 7, openrgb::MODE_HAS_MODE_COLOR, 1),
                colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1),
            ],
        );
        let key = device_key(&device);
        save_state(
            true,
            BTreeMap::from([(
                key.clone(),
                LightingSettings {
                    name: device.name.clone(),
                    mode: "Glow".to_string(),
                    source: "fixed".to_string(),
                    brightness: -1,
                    speed: -1,
                    restore: "Wave".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );
        let fake = Arc::new(aura::FakeAura::new(Vec::new()));
        let writes = fake.writes.clone();
        let (deps, _seen) = fake_access_deps(vec![device], fake);
        run_report(&deps, &["follow", &key, "on"]);

        let settings = &load_lighting().devices[&key];
        assert_eq!(settings.mode, "Glow");
        assert_eq!(settings.source, "accent");
        assert!(settings.managed);
        let writes = writes.lock().expect("writes lock");
        assert_eq!(writes.len(), 1);
        assert_eq!(
            writes[0].1.mode, 7,
            "applied mode must be stored Glow mode 7"
        );
    }

    #[test]
    fn follow_all_skips_devices_without_colour() {
        let _env = TestEnv::new("follow-all-skips");
        save_state(true, BTreeMap::new());
        let good = follow_test_device(
            "Colour board",
            vec![colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1)],
        );
        let bad = follow_test_device(
            "No-colour board",
            vec![colour_mode_of("Wave", 3, openrgb::MODE_HAS_SPEED, 0)],
        );
        let fake = Arc::new(aura::FakeAura::new(Vec::new()));
        let writes = fake.writes.clone();
        let (deps, _seen) = fake_access_deps(vec![good.clone(), bad.clone()], fake);
        let report = run_report(&deps, &["follow", "--all", "on"]);

        assert_eq!(writes.lock().expect("writes lock").len(), 1);
        assert!(
            report.error.contains(&bad.name),
            "error {:?} must name the skipped device",
            report.error
        );
        let state = load_lighting();
        assert!(state.devices[&device_key(&good)].managed);
        assert!(!state.devices[&device_key(&bad)].managed);
    }

    #[test]
    fn follow_while_lighting_off_does_not_write() {
        let _env = TestEnv::new("follow-off");
        let device = follow_test_device(
            "Off board",
            vec![colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1)],
        );
        let key = device_key(&device);
        save_state(
            false,
            BTreeMap::from([(
                key.clone(),
                LightingSettings {
                    name: device.name.clone(),
                    mode: "Static".to_string(),
                    source: "fixed".to_string(),
                    brightness: -1,
                    speed: -1,
                    ..LightingSettings::default()
                },
            )]),
        );
        let before = std::fs::read(lighting_path()).expect("read state before");

        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_clone = called.clone();
        let deps = Deps {
            aura: Arc::new(aura::FakeAura::new(Vec::new())),
            qmk: Arc::new(qmk::FakeQmk::default()),
            access: Arc::new(move |_deps, _wait, _may, _providers, _job| {
                called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }),
        };
        let report = run_report(&deps, &["follow", &key, "on"]);
        assert_eq!(report.error, "Lighting is off.");
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        let after = std::fs::read(lighting_path()).expect("read state after");
        assert_eq!(after, before, "lighting-off follow changed saved state");
    }

    #[test]
    fn follow_off_restores_and_releases_device() {
        let _env = TestEnv::new("follow-off-release");
        let device = follow_test_device(
            "Release board",
            vec![
                colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1),
                colour_mode_of("Wave", 9, openrgb::MODE_HAS_SPEED, 0),
            ],
        );
        let key = device_key(&device);
        save_state(
            true,
            BTreeMap::from([(
                key.clone(),
                LightingSettings {
                    name: device.name.clone(),
                    managed: true,
                    mode: "Static".to_string(),
                    source: "accent".to_string(),
                    brightness: -1,
                    speed: -1,
                    restore: "Wave".to_string(),
                    ..LightingSettings::default()
                },
            )]),
        );
        let fake = Arc::new(aura::FakeAura::new(Vec::new()));
        let restores = fake.restores.clone();
        let (deps, _seen) = fake_access_deps(vec![device], fake);
        let report = run_report(&deps, &["follow", &key, "off"]);

        {
            let restores = restores.lock().expect("restores lock");
            assert_eq!(restores.len(), 1);
            assert_eq!(restores[0].1, 9);
        }
        assert!(!load_lighting().devices[&key].managed);
        assert_eq!(report.devices.len(), 1);
        assert!(!report.devices[0].following);
    }

    #[test]
    fn follow_off_all_releases_every_managed_device() {
        let _env = TestEnv::new("follow-off-all");
        let first = follow_test_device(
            "First board",
            vec![
                colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1),
                colour_mode_of("Wave", 4, openrgb::MODE_HAS_SPEED, 0),
            ],
        );
        let second = follow_test_device(
            "Second board",
            vec![
                colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1),
                colour_mode_of("Wave", 8, openrgb::MODE_HAS_SPEED, 0),
            ],
        );
        save_state(
            true,
            BTreeMap::from([
                (
                    device_key(&first),
                    LightingSettings {
                        name: first.name.clone(),
                        managed: true,
                        mode: "Static".to_string(),
                        source: "accent".to_string(),
                        brightness: -1,
                        speed: -1,
                        restore: "Wave".to_string(),
                        ..LightingSettings::default()
                    },
                ),
                (
                    device_key(&second),
                    LightingSettings {
                        name: second.name.clone(),
                        managed: true,
                        mode: "Static".to_string(),
                        source: "accent".to_string(),
                        brightness: -1,
                        speed: -1,
                        restore: "Wave".to_string(),
                        ..LightingSettings::default()
                    },
                ),
            ]),
        );
        let fake = Arc::new(aura::FakeAura::new(Vec::new()));
        let restores = fake.restores.clone();
        let (deps, _seen) = fake_access_deps(vec![first.clone(), second.clone()], fake);
        let report = run_report(&deps, &["follow", "--all", "off"]);

        {
            let restores = restores.lock().expect("restores lock");
            assert_eq!(restores.len(), 2);
            let by_path: std::collections::BTreeMap<&str, u32> = restores
                .iter()
                .map(|(path, mode)| (path.as_str(), *mode))
                .collect();
            assert_eq!(by_path[first.provider_path.as_str()], 4);
            assert_eq!(by_path[second.provider_path.as_str()], 8);
        }
        let state = load_lighting();
        assert!(state.enabled);
        assert!(!state.devices[&device_key(&first)].managed);
        assert!(!state.devices[&device_key(&second)].managed);
        assert!(report.error.is_empty(), "release error: {}", report.error);
    }

    #[test]
    fn follow_keeps_openrgb_effect() {
        let device = OrgbDevice {
            name: "Effect board".to_string(),
            modes: vec![OrgbMode {
                name: "Direct".to_string(),
                flags: openrgb::MODE_HAS_PER_LED_COLOR,
                ..OrgbMode::default()
            }],
            ..OrgbDevice::default()
        };
        let mut settings = LightingSettings {
            effect: "breathe".to_string(),
            mode: "Direct".to_string(),
            source: "fixed".to_string(),
            ..LightingSettings::default()
        };
        assert!(prepare_follow(&device, &mut settings));
        assert_eq!(settings.effect, "breathe");
        assert_eq!(settings.mode, "Direct");
        assert!(settings.managed);
        assert_eq!(settings.source, "accent");
    }

    #[test]
    fn follow_uses_firmware_modes_for_native_devices() {
        let device = follow_test_device(
            "Native board",
            vec![colour_mode_of("Static", 0, openrgb::MODE_HAS_MODE_COLOR, 1)],
        );
        let mut settings = LightingSettings {
            effect: "breathe".to_string(),
            mode: "Wave".to_string(),
            source: "fixed".to_string(),
            ..LightingSettings::default()
        };
        assert!(prepare_follow(&device, &mut settings));
        assert!(settings.effect.is_empty());
        assert_eq!(settings.mode, "Static");
        assert!(settings.managed);
        assert_eq!(settings.source, "accent");
    }

    #[test]
    fn following_flag_requires_accent_managed_device() {
        let state = LightingState {
            devices: BTreeMap::from([
                (
                    "Accent".to_string(),
                    LightingSettings {
                        name: "Accent".to_string(),
                        managed: true,
                        source: "accent".to_string(),
                        brightness: -1,
                        speed: -1,
                        ..LightingSettings::default()
                    },
                ),
                (
                    "Fixed".to_string(),
                    LightingSettings {
                        name: "Fixed".to_string(),
                        managed: true,
                        source: "fixed".to_string(),
                        brightness: -1,
                        speed: -1,
                        ..LightingSettings::default()
                    },
                ),
                (
                    "Released".to_string(),
                    LightingSettings {
                        name: "Released".to_string(),
                        source: "accent".to_string(),
                        brightness: -1,
                        speed: -1,
                        ..LightingSettings::default()
                    },
                ),
            ]),
            ..LightingState::default()
        };
        let views = merge_views(
            &[OrgbDevice {
                name: "Accent".to_string(),
                ..OrgbDevice::default()
            }],
            &state,
        );
        let following: BTreeMap<&str, bool> = views
            .iter()
            .map(|device| (device.key.as_str(), device.following))
            .collect();
        assert!(following["Accent"]);
        assert!(!following["Fixed"]);
        assert!(!following["Released"]);
    }

    #[test]
    fn usage_errors_are_errors() {
        let deps = Deps::real();
        let mut out: Vec<u8> = Vec::new();
        assert!(run_lighting_with(&deps, &[], &mut out).is_err());
        assert!(run_lighting_with(&deps, &["bogus".to_string()], &mut out).is_err());
        assert!(run_lighting_with(&deps, &["set".to_string()], &mut out).is_err());
        assert!(run_lighting_with(
            &deps,
            &["follow".to_string(), "k".to_string(), "maybe".to_string()],
            &mut out
        )
        .is_err());
    }
}
