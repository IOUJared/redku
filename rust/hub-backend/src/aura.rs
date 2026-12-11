//! ASUS Aura devices through asusd's system-bus D-Bus API. Mirrors
//! `aura.go`: introspect `/xyz/ljones/aura` children (fallback
//! `/xyz/ljones/Aura`), read the `xyz.ljones.Aura` properties and
//! `AllModeData`, and write `LedModeData`/`Brightness`/`LedMode` the way the
//! Go client does.
//!
//! The bus operations sit behind [`AuraOps`] so the lighting tests can drive
//! the same code paths with a recording fake; production uses the zbus
//! blocking client in [`RealAura`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Type, Value};

use super::clamp_percent;
use super::openrgb::{
    OrgbDevice, OrgbMode, MODE_HAS_BRIGHTNESS, MODE_HAS_DIR_LR, MODE_HAS_DIR_UD,
    MODE_HAS_MODE_COLOR, MODE_HAS_SPEED, ORGB_DIRECTIONS,
};

pub const AURA_PROVIDER: &str = "asus-aura";
pub const AURA_SERVICE: &str = "xyz.ljones.Asusd";
pub const AURA_ROOT: &str = "/xyz/ljones/aura";
pub const AURA_LEGACY_PATH: &str = "/xyz/ljones/Aura";
pub const AURA_IFACE: &str = "xyz.ljones.Aura";

pub const AURA_STATIC: u32 = 0;
pub const AURA_BREATHE: u32 = 1;
pub const AURA_RAINBOW_CYCLE: u32 = 2;
pub const AURA_RAINBOW_WAVE: u32 = 3;
pub const AURA_STARS: u32 = 4;
pub const AURA_RAIN: u32 = 5;
pub const AURA_HIGHLIGHT: u32 = 6;
pub const AURA_LASER: u32 = 7;
pub const AURA_RIPPLE: u32 = 8;
pub const AURA_PULSE: u32 = 10;
pub const AURA_COMET: u32 = 11;
pub const AURA_FLASH: u32 = 12;

/// One Aura colour channel triple, in wire order R, G, B.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type, Value, OwnedValue,
)]
pub struct AuraColour {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// The `LedModeData` struct, in wire order: mode, zone, colour1, colour2,
/// speed, direction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type, Value, OwnedValue)]
pub struct AuraEffect {
    pub mode: u32,
    pub zone: u32,
    pub colour1: AuraColour,
    pub colour2: AuraColour,
    pub speed: String,
    pub direction: String,
}

impl AuraEffect {
    /// The preset a read starts from / a write with no stored tunables uses.
    pub fn with_defaults(mode: u32) -> AuraEffect {
        AuraEffect {
            mode,
            zone: 0,
            colour1: AuraColour::default(),
            colour2: AuraColour::default(),
            speed: "Med".to_string(),
            direction: "Right".to_string(),
        }
    }
}

impl Default for AuraEffect {
    fn default() -> AuraEffect {
        AuraEffect::with_defaults(0)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AuraState {
    pub path: String,
    pub name: String,
    pub device_type: u32,
    pub mode: u32,
    pub modes: Vec<u32>,
    pub brightness: u32,
    pub mode_data: BTreeMap<u32, AuraEffect>,
}

/// The system-bus operations the lighting code needs from asusd.
pub trait AuraOps: Send + Sync {
    fn read_states(&self) -> Result<Vec<AuraState>, String>;
    fn write_effect(&self, path: &str, effect: &AuraEffect, brightness: i32) -> Result<(), String>;
    fn write_mode(&self, path: &str, mode: u32) -> Result<(), String>;
}

/// Production Aura access: zbus blocking over the system bus. (zbus 5 keeps
/// the blocking API behind its default `blocking-api` feature; the
/// `blocking` feature named in Cargo.toml is the async-io support crate that
/// feature's runtime uses.)
#[derive(Debug, Default)]
pub struct RealAura;

impl AuraOps for RealAura {
    fn read_states(&self) -> Result<Vec<AuraState>, String> {
        let conn = Connection::system().map_err(|err| err.to_string())?;
        let paths = aura_object_paths(&conn);
        let mut states = Vec::with_capacity(paths.len());
        let mut last_err: Option<String> = None;
        for path in &paths {
            match read_aura_at(&conn, path) {
                Ok(state) => states.push(state),
                Err(err) => last_err = Some(err),
            }
        }
        if states.is_empty() {
            if let Some(err) = last_err {
                return Err(err);
            }
        }
        Ok(states)
    }

    fn write_effect(&self, path: &str, effect: &AuraEffect, brightness: i32) -> Result<(), String> {
        let conn = Connection::system().map_err(|err| err.to_string())?;
        let proxy = aura_proxy(&conn, path)?;
        proxy
            .set_property("LedModeData", effect.clone())
            .map_err(|err| err.to_string())?;
        if brightness >= 0 {
            let level = ((clamp_percent(brightness) * 3 + 50) / 100) as u32;
            proxy
                .set_property("Brightness", level)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    fn write_mode(&self, path: &str, mode: u32) -> Result<(), String> {
        let conn = Connection::system().map_err(|err| err.to_string())?;
        let proxy = aura_proxy(&conn, path)?;
        proxy
            .set_property("LedMode", mode)
            .map_err(|err| err.to_string())
    }
}

fn aura_proxy<'a>(conn: &'a Connection, path: &'a str) -> Result<Proxy<'a>, String> {
    Proxy::new(conn, AURA_SERVICE, path, AURA_IFACE).map_err(|err| err.to_string())
}

/// Child object paths under the Aura root, from its introspection XML, or
/// the legacy single-object path when that yields nothing.
fn aura_object_paths(conn: &Connection) -> Vec<String> {
    if let Ok(proxy) = Proxy::new(conn, AURA_SERVICE, AURA_ROOT, AURA_IFACE) {
        if let Ok(raw) = proxy.introspect() {
            let mut paths = Vec::new();
            for name in introspection_node_names(&raw) {
                if !name.is_empty() && !name.contains('/') {
                    paths.push(format!("{AURA_ROOT}/{name}"));
                }
            }
            if !paths.is_empty() {
                return paths;
            }
        }
    }
    vec![AURA_LEGACY_PATH.to_string()]
}

/// The `name` attributes of `<node>` elements, in document order.
fn introspection_node_names(xml: &str) -> Vec<String> {
    let mut names = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && xml[i + 1..].starts_with("node") {
            let after = i + 5;
            let is_tag = after >= bytes.len()
                || matches!(bytes[after], b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/');
            if is_tag {
                let end = xml[after..].find('>').map(|offset| after + offset);
                if let Some(end) = end {
                    if let Some(name) = xml_attr(&xml[i..end], "name") {
                        names.push(name);
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    names
}

fn xml_attr(tag: &str, attr: &str) -> Option<String> {
    let mut from = 0;
    while let Some(relative) = tag[from..].find(attr) {
        let pos = from + relative;
        let preceded = pos == 0
            || tag[..pos]
                .chars()
                .next_back()
                .map(|c| c.is_whitespace())
                .unwrap_or(false);
        if preceded {
            if let Some(rest) = tag[pos + attr.len()..]
                .trim_start_matches(|c: char| c.is_whitespace())
                .strip_prefix('=')
            {
                let rest = rest.trim_start_matches(|c: char| c.is_whitespace());
                if let Some(quote) = rest.chars().next() {
                    if quote == '"' || quote == '\'' {
                        let rest = &rest[quote.len_utf8()..];
                        if let Some(end) = rest.find(quote) {
                            return Some(rest[..end].to_string());
                        }
                    }
                }
            }
        }
        from = pos + attr.len();
    }
    None
}

fn read_aura_at(conn: &Connection, path: &str) -> Result<AuraState, String> {
    let proxy = aura_proxy(conn, path)?;
    let modes: Vec<u32> = proxy
        .get_property("SupportedBasicModes")
        .map_err(|err| err.to_string())?;
    let mode: u32 = proxy
        .get_property("LedMode")
        .map_err(|err| err.to_string())?;
    let brightness: u32 = proxy
        .get_property("Brightness")
        .map_err(|err| err.to_string())?;
    let device_type: u32 = proxy
        .get_property("DeviceType")
        .map_err(|err| err.to_string())?;
    let effect: AuraEffect = proxy
        .get_property("LedModeData")
        .map_err(|err| err.to_string())?;
    let mut mode_data: BTreeMap<u32, AuraEffect> = proxy
        .call("AllModeData", &())
        .map_err(|err| err.to_string())?;
    mode_data.insert(mode, effect);
    Ok(AuraState {
        path: path.to_string(),
        name: aura_device_name(device_type),
        device_type,
        mode,
        modes,
        brightness,
        mode_data,
    })
}

pub fn aura_installed() -> bool {
    super::look_path("asusd").is_some()
}

pub fn aura_server_up() -> bool {
    crate::privileged::host_output(&["svc", "--system", "is-active", "asusd"]).is_ok()
}

pub fn aura_device_name(device_type: u32) -> String {
    let mut base = "ASUS".to_string();
    for path in [
        "/sys/class/dmi/id/product_family",
        "/sys/class/dmi/id/product_name",
    ] {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let name = raw.trim();
            if !name.is_empty() {
                base = name.to_string();
                break;
            }
        }
    }
    match device_type {
        0..=2 => format!("{base} keyboard"),
        3 => format!("{base} external lighting"),
        4 => format!("{base} handheld lighting"),
        _ => format!("{base} Aura lighting"),
    }
}

pub fn aura_device_view(state: &AuraState) -> OrgbDevice {
    let mut modes = Vec::with_capacity(state.modes.len());
    let mut active: i32 = 0;
    for id in &state.modes {
        let mode = aura_mode_view(*id, state);
        if *id == state.mode {
            active = modes.len() as i32;
        }
        modes.push(mode);
    }
    let path = if state.path.is_empty() {
        AURA_LEGACY_PATH.to_string()
    } else {
        state.path.clone()
    };
    let name = if state.name.is_empty() {
        aura_device_name(state.device_type)
    } else {
        state.name.clone()
    };
    let class = aura_device_class(state.device_type);
    let mut serial = format!("{AURA_PROVIDER}:{path}");
    let mut aliases = Vec::new();
    if class == "Keyboard" {
        aliases.push(format!("{name}#{serial}"));
        serial = format!("{AURA_PROVIDER}:keyboard");
    }
    OrgbDevice {
        provider: AURA_PROVIDER.to_string(),
        provider_path: path,
        aliases,
        device_type: class.to_string(),
        name,
        vendor: "ASUS".to_string(),
        description: "ASUS Aura lighting".to_string(),
        serial,
        location: "asusd".to_string(),
        active_mode: active,
        modes,
        ..OrgbDevice::default()
    }
}

pub fn aura_device_class(device_type: u32) -> &'static str {
    if device_type <= 2 {
        "Keyboard"
    } else {
        "Lighting"
    }
}

pub fn aura_mode_view(id: u32, state: &AuraState) -> OrgbMode {
    let mut flags = MODE_HAS_MODE_COLOR | MODE_HAS_BRIGHTNESS;
    let mut colors: u32 = 1;
    if id != AURA_STATIC {
        flags |= MODE_HAS_SPEED;
    }
    if id == AURA_BREATHE || id == AURA_STARS {
        colors = 2;
    }
    if id == AURA_RAINBOW_WAVE {
        flags |= MODE_HAS_DIR_LR | MODE_HAS_DIR_UD;
    }
    let mut effect = AuraEffect::with_defaults(id);
    if let Some(stored) = state.mode_data.get(&id) {
        effect = stored.clone();
        effect.mode = id;
    }
    let mut mode_colors = vec![aura_packed_colour(effect.colour1)];
    if colors == 2 {
        mode_colors.push(aura_packed_colour(effect.colour2));
    }
    OrgbMode {
        name: aura_mode_name(id).to_string(),
        value: id as i32,
        flags,
        speed_min: 0,
        speed_max: 100,
        bri_min: 0,
        bri_max: 100,
        colors_min: colors,
        colors_max: colors,
        speed: aura_speed_percent(&effect.speed),
        bri: state.brightness * 100 / 3,
        direction: aura_direction_value(&effect.direction),
        color_mode: 2,
        colors: mode_colors,
    }
}

pub fn aura_mode_name(id: u32) -> &'static str {
    match id {
        AURA_BREATHE => "Breathe",
        AURA_RAINBOW_CYCLE => "RainbowCycle",
        AURA_RAINBOW_WAVE => "RainbowWave",
        AURA_STARS => "Stars",
        AURA_RAIN => "Rain",
        AURA_HIGHLIGHT => "Highlight",
        AURA_LASER => "Laser",
        AURA_RIPPLE => "Ripple",
        AURA_PULSE => "Pulse",
        AURA_COMET => "Comet",
        AURA_FLASH => "Flash",
        _ => "Static",
    }
}

pub fn aura_mode_for_effect(effect: &str, device: &OrgbDevice) -> String {
    let mode = match effect {
        "breathe" => "Breathe",
        "pulse" => "Pulse",
        "spectrum" => "RainbowCycle",
        "wave" => "RainbowWave",
        "comet" => "Comet",
        "scanner" => "Laser",
        _ => "Static",
    };
    supported_aura_mode(mode, device)
}

pub fn aura_mode_for_legacy_mode(mode: &str, device: &OrgbDevice) -> String {
    let mapped = match mode {
        "Breathing" => "Breathe",
        "Flashing" => "Pulse",
        "Spectrum Cycle" => "RainbowCycle",
        "Rainbow Wave" => "RainbowWave",
        "Starry Night" => "Stars",
        "Reactive - Fade" => "Highlight",
        "Reactive - Laser" => "Laser",
        "Reactive - Ripple" => "Ripple",
        "Flash N Dash" => "Flash",
        "Direct" | "Off" | "Keystone" | "" => "Static",
        other => other,
    };
    supported_aura_mode(mapped, device)
}

pub fn supported_aura_mode(mode: &str, device: &OrgbDevice) -> String {
    if device.mode(mode).is_some() {
        return mode.to_string();
    }
    if device.mode("Static").is_some() {
        return "Static".to_string();
    }
    if let Some(first) = device.modes.first() {
        return first.name.clone();
    }
    String::new()
}

pub fn aura_effect_from_mode(mode: &OrgbMode) -> AuraEffect {
    let mut effect = AuraEffect {
        mode: mode.value as u32,
        zone: 0,
        colour1: AuraColour::default(),
        colour2: AuraColour::default(),
        speed: aura_speed_name(mode.speed),
        direction: aura_direction_name(mode.direction).to_string(),
    };
    if let Some(first) = mode.colors.first() {
        effect.colour1 = aura_unpack_colour(*first);
    }
    if let Some(second) = mode.colors.get(1) {
        effect.colour2 = aura_unpack_colour(*second);
    }
    effect
}

pub fn aura_packed_colour(colour: AuraColour) -> u32 {
    (colour.r as u32) | ((colour.g as u32) << 8) | ((colour.b as u32) << 16)
}

pub fn aura_unpack_colour(value: u32) -> AuraColour {
    AuraColour {
        r: value as u8,
        g: (value >> 8) as u8,
        b: (value >> 16) as u8,
    }
}

pub fn aura_speed_percent(speed: &str) -> u32 {
    match speed {
        "Low" => 0,
        "High" => 100,
        _ => 50,
    }
}

pub fn aura_speed_name(percent: u32) -> String {
    if percent < 34 {
        "Low"
    } else if percent > 66 {
        "High"
    } else {
        "Med"
    }
    .to_string()
}

pub fn aura_direction_value(direction: &str) -> u32 {
    for entry in ORGB_DIRECTIONS {
        if entry.name == direction {
            return entry.val;
        }
    }
    1
}

pub fn aura_direction_name(value: u32) -> &'static str {
    for entry in ORGB_DIRECTIONS {
        if entry.val == value {
            return entry.name;
        }
    }
    "Right"
}

pub fn combine_lighting_devices(openrgb: &[OrgbDevice], aura: &[OrgbDevice]) -> Vec<OrgbDevice> {
    let has_aura_keyboard = aura.iter().any(|device| device.device_type == "Keyboard");
    let mut aliases: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(openrgb.len() + aura.len());
    for device in openrgb {
        if has_aura_keyboard && is_openrgb_asus_laptop_alias(device) {
            aliases.push(super::device_key(device));
            continue;
        }
        out.push(device.clone());
    }
    for device in aura {
        let mut device = device.clone();
        if device.device_type == "Keyboard" {
            device.aliases.extend(aliases.iter().cloned());
        }
        out.push(device);
    }
    out
}

pub fn is_openrgb_asus_laptop_alias(device: &OrgbDevice) -> bool {
    if !device.vendor.eq_ignore_ascii_case("ASUS") {
        return false;
    }
    device.device_type == "Laptop" || device.description.to_uppercase().contains("N-KEY")
}

pub fn read_aura_devices_with(ops: &dyn AuraOps) -> Result<Vec<OrgbDevice>, String> {
    if !aura_installed() {
        return Ok(Vec::new());
    }
    let states = ops
        .read_states()
        .map_err(|err| format!("ASUS Aura: {err}"))?;
    Ok(states.iter().map(aura_device_view).collect())
}

/// Records bus writes for tests; reads return a fixed state list.
#[cfg(test)]
pub(crate) struct FakeAura {
    pub states: Vec<AuraState>,
    pub writes: std::sync::Arc<std::sync::Mutex<Vec<(String, AuraEffect, i32)>>>,
    pub restores: std::sync::Arc<std::sync::Mutex<Vec<(String, u32)>>>,
    pub restore_error: Option<String>,
}

#[cfg(test)]
impl FakeAura {
    pub fn new(states: Vec<AuraState>) -> FakeAura {
        FakeAura {
            states,
            writes: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            restores: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            restore_error: None,
        }
    }

    pub fn failing_restore(states: Vec<AuraState>, message: &str) -> FakeAura {
        FakeAura {
            restore_error: Some(message.to_string()),
            ..FakeAura::new(states)
        }
    }
}

#[cfg(test)]
impl AuraOps for FakeAura {
    fn read_states(&self) -> Result<Vec<AuraState>, String> {
        Ok(self.states.clone())
    }

    fn write_effect(&self, path: &str, effect: &AuraEffect, brightness: i32) -> Result<(), String> {
        self.writes.lock().expect("writes lock").push((
            path.to_string(),
            effect.clone(),
            brightness,
        ));
        Ok(())
    }

    fn write_mode(&self, path: &str, mode: u32) -> Result<(), String> {
        if let Some(message) = &self.restore_error {
            return Err(message.clone());
        }
        self.restores
            .lock()
            .expect("restores lock")
            .push((path.to_string(), mode));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::openrgb::test_fixtures::fixture_device;
    use crate::lighting::{
        apply_live_settings_with, load_lighting, save_lighting, Deps, LightingState,
    };

    fn aura_state(name: &str, modes: &[u32]) -> AuraState {
        AuraState {
            name: name.to_string(),
            mode: AURA_STATIC,
            modes: modes.to_vec(),
            brightness: 3,
            ..AuraState::default()
        }
    }

    #[test]
    fn aura_device_joins_openrgb_controllers() {
        let motherboard = OrgbDevice {
            name: "G533ZM".to_string(),
            device_type: "Motherboard".to_string(),
            serial: "mb".to_string(),
            ..OrgbDevice::default()
        };
        let aura = aura_device_view(&aura_state(
            "ROG Zephyrus G14 keyboard",
            &[AURA_STATIC, AURA_BREATHE, AURA_RAINBOW_WAVE],
        ));
        let got = combine_lighting_devices(&[motherboard], &[aura]);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "G533ZM");
        assert_eq!(got[1].device_type, "Keyboard");
        assert_eq!(got[1].provider, AURA_PROVIDER);
    }

    #[test]
    fn aura_keyboard_identity_ignores_dbus_child_path() {
        let mut first_state = aura_state("ROG Zephyrus G14 keyboard", &[AURA_STATIC]);
        first_state.path = "/xyz/ljones/aura/19b6_2_3".to_string();
        let first = aura_device_view(&first_state);
        let mut moved_state = aura_state("ROG Zephyrus G14 keyboard", &[AURA_STATIC]);
        moved_state.path = "/xyz/ljones/aura/19b6_4_7".to_string();
        let moved = aura_device_view(&moved_state);
        assert_eq!(
            super::super::device_key(&first),
            super::super::device_key(&moved)
        );
    }

    #[test]
    fn aura_replaces_openrgb_asus_laptop_alias() {
        let alias = OrgbDevice {
            name: "G533ZM".to_string(),
            device_type: "Laptop".to_string(),
            vendor: "Asus".to_string(),
            description: "ASUSTek Computer Inc. N-KEY Device".to_string(),
            ..OrgbDevice::default()
        };
        let aura = aura_device_view(&aura_state("ROG Zephyrus G14 keyboard", &[AURA_STATIC]));
        let got = combine_lighting_devices(&[alias], &[aura]);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].provider, AURA_PROVIDER);
    }

    #[test]
    fn aura_carries_openrgb_alias_settings_forward() {
        let _env = crate::lighting::TestEnv::new("aura-alias");
        let alias = OrgbDevice {
            name: "G533ZM".to_string(),
            device_type: "Laptop".to_string(),
            vendor: "Asus".to_string(),
            description: "ASUSTek Computer Inc. N-KEY Device".to_string(),
            ..OrgbDevice::default()
        };
        let aura = aura_device_view(&aura_state(
            "ROG Zephyrus G14 keyboard",
            &[AURA_STATIC, AURA_BREATHE],
        ));
        let old_key = super::super::device_key(&alias);
        let mut devices = std::collections::BTreeMap::new();
        devices.insert(
            old_key.clone(),
            crate::lighting::LightingSettings {
                name: alias.name.clone(),
                managed: true,
                mode: "Breathing".to_string(),
                source: "accent".to_string(),
                brightness: 90,
                speed: 60,
                restore: "Static".to_string(),
                ..crate::lighting::LightingSettings::default()
            },
        );
        save_lighting(&LightingState {
            enabled: true,
            devices,
        })
        .expect("save lighting");

        let live = combine_lighting_devices(&[alias], std::slice::from_ref(&aura));
        let got = super::super::remember_first_sight(&live);
        let settings = got
            .devices
            .get(&super::super::device_key(&aura))
            .expect("migrated settings");
        assert!(settings.managed);
        assert_eq!(settings.source, "accent");
        assert_eq!(settings.brightness, 90);
        assert_eq!(settings.name, aura.name);
        assert_eq!(settings.mode, "Breathe");
        assert!(!got.devices.contains_key(&old_key));
        let _ = fixture_device();
        let _ = load_lighting();
    }

    #[test]
    fn palette_apply_migrates_openrgb_alias_before_writing() {
        let _env = crate::lighting::TestEnv::new("aura-palette-apply");
        let alias = OrgbDevice {
            name: "G533ZM".to_string(),
            device_type: "Laptop".to_string(),
            vendor: "Asus".to_string(),
            description: "ASUSTek Computer Inc. N-KEY Device".to_string(),
            ..OrgbDevice::default()
        };
        let mut state = aura_state("ROG Zephyrus G14 keyboard", &[AURA_STATIC]);
        state.path = "/xyz/ljones/aura/19b6_2_3".to_string();
        let aura = aura_device_view(&state);
        let old_key = super::super::device_key(&alias);
        let mut devices = std::collections::BTreeMap::new();
        devices.insert(
            old_key.clone(),
            crate::lighting::LightingSettings {
                name: alias.name.clone(),
                managed: true,
                mode: "Direct".to_string(),
                effect: "solid".to_string(),
                source: "accent".to_string(),
                brightness: 90,
                speed: -1,
                restore: "Direct".to_string(),
                ..crate::lighting::LightingSettings::default()
            },
        );
        save_lighting(&LightingState {
            enabled: true,
            devices,
        })
        .expect("save lighting");

        let fake = std::sync::Arc::new(FakeAura::new(Vec::new()));
        let writes_handle = fake.writes.clone();
        let deps = Deps {
            aura: fake,
            ..Deps::real()
        };
        let live = combine_lighting_devices(&[alias], std::slice::from_ref(&aura));
        let got = apply_live_settings_with(&deps, None, &live, "#112233");
        {
            let writes = writes_handle.lock().expect("writes lock");
            assert_eq!(writes.len(), 1);
            assert_eq!(writes[0].0, aura.provider_path);
        }
        let settings = got
            .devices
            .get(&super::super::device_key(&aura))
            .expect("native Aura settings");
        assert!(settings.effect.is_empty());
        assert_eq!(settings.mode, "Static");
        assert_eq!(settings.restore, "Static");
        assert!(!got.devices.contains_key(&old_key));
    }

    #[test]
    fn aura_painted_effects_choose_firmware_modes() {
        let device = aura_device_view(&aura_state(
            "Keyboard",
            &[
                AURA_STATIC,
                AURA_BREATHE,
                AURA_RAINBOW_CYCLE,
                AURA_RAINBOW_WAVE,
                AURA_PULSE,
                AURA_COMET,
                AURA_LASER,
            ],
        ));
        for (effect, want) in [
            ("solid", "Static"),
            ("breathe", "Breathe"),
            ("pulse", "Pulse"),
            ("spectrum", "RainbowCycle"),
            ("wave", "RainbowWave"),
            ("comet", "Comet"),
            ("scanner", "Laser"),
            ("unknown", "Static"),
        ] {
            assert_eq!(aura_mode_for_effect(effect, &device), want, "{effect}");
        }
    }

    #[test]
    fn openrgb_firmware_modes_map_to_aura() {
        let device = aura_device_view(&aura_state(
            "Keyboard",
            &[
                AURA_STATIC,
                AURA_BREATHE,
                AURA_RAINBOW_CYCLE,
                AURA_RAINBOW_WAVE,
                AURA_STARS,
                AURA_RAIN,
                AURA_HIGHLIGHT,
                AURA_LASER,
                AURA_RIPPLE,
                AURA_PULSE,
                AURA_COMET,
                AURA_FLASH,
            ],
        ));
        for (legacy, want) in [
            ("Direct", "Static"),
            ("Static", "Static"),
            ("Breathing", "Breathe"),
            ("Flashing", "Pulse"),
            ("Spectrum Cycle", "RainbowCycle"),
            ("Rainbow Wave", "RainbowWave"),
            ("Starry Night", "Stars"),
            ("Rain", "Rain"),
            ("Reactive - Fade", "Highlight"),
            ("Reactive - Laser", "Laser"),
            ("Reactive - Ripple", "Ripple"),
            ("Comet", "Comet"),
            ("Flash N Dash", "Flash"),
            ("Keystone", "Static"),
            ("Off", "Static"),
        ] {
            assert_eq!(aura_mode_for_legacy_mode(legacy, &device), want, "{legacy}");
        }
    }

    #[test]
    fn aura_accent_mode_uses_wallpaper_colour() {
        let device = aura_device_view(&aura_state("ROG Zephyrus G14 keyboard", &[AURA_STATIC]));
        let key = super::super::device_key(&device);
        let settings = crate::lighting::LightingSettings {
            managed: true,
            mode: "Static".to_string(),
            source: "accent".to_string(),
            brightness: 67,
            speed: -1,
            ..crate::lighting::LightingSettings::default()
        };
        let fake = std::sync::Arc::new(FakeAura::new(Vec::new()));
        let writes_handle = fake.writes.clone();
        let deps = Deps {
            aura: fake,
            ..Deps::real()
        };
        super::super::apply_one_with(
            &deps,
            None,
            std::slice::from_ref(&device),
            &key,
            &settings,
            "#F25623",
        )
        .expect("apply aura accent");
        let writes = writes_handle.lock().expect("writes lock");
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, device.provider_path);
        assert_eq!(writes[0].1.mode, AURA_STATIC);
        assert_eq!(
            writes[0].1.colour1,
            AuraColour {
                r: 0xF2,
                g: 0x56,
                b: 0x23
            }
        );
        assert_eq!(writes[0].2, 67);
    }

    #[test]
    fn aura_mode_uses_its_stored_tunables() {
        let mut mode_data = BTreeMap::new();
        mode_data.insert(
            AURA_RAINBOW_WAVE,
            AuraEffect {
                mode: AURA_RAINBOW_WAVE,
                colour1: AuraColour {
                    r: 0x44,
                    g: 0x55,
                    b: 0x66,
                },
                speed: "High".to_string(),
                direction: "Left".to_string(),
                ..AuraEffect::default()
            },
        );
        let state = AuraState {
            mode: AURA_STATIC,
            mode_data,
            ..AuraState::default()
        };
        let got = aura_mode_view(AURA_RAINBOW_WAVE, &state);
        assert_eq!(got.speed, 100);
        assert_eq!(aura_direction_name(got.direction), "Left");
        assert_eq!(got.colors, vec![0x665544]);
    }

    #[test]
    fn aura_effect_wire_signature_and_round_trip() {
        let effect = AuraEffect {
            mode: 3,
            zone: 0,
            colour1: AuraColour {
                r: 0x44,
                g: 0x55,
                b: 0x66,
            },
            colour2: AuraColour::default(),
            speed: "High".to_string(),
            direction: "Left".to_string(),
        };
        let value = Value::from(effect.clone());
        assert!(matches!(value, Value::Structure(_)));
        assert_eq!(
            <AuraEffect as Type>::SIGNATURE.to_string(),
            "(uu(yyy)(yyy)ss)"
        );
        let owned = OwnedValue::try_from(effect.clone()).expect("owned value");
        let back: AuraEffect = owned.try_into().expect("aura effect from owned value");
        assert_eq!(back, effect);
    }

    #[test]
    fn introspection_node_names_skip_nested_paths() {
        let xml = "<node><interface name=\"xyz.ljones.Aura\"/><node \
                   name=\"19b6_2_3\"/><node name=\"a/b\"/></node>";
        assert_eq!(introspection_node_names(xml), vec!["19b6_2_3", "a/b"]);
    }
}
