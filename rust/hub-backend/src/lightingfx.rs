//! The effects Redku paints itself, through a device's per-LED mode. A
//! keyboard often ignores half the effects its firmware advertises, and
//! OpenRGB's own client sends the same bytes, so drawing them is the only way
//! to make them work. `redku-hub lighting animate` renders until nothing wants
//! painting, then exits. Mirrors `lightingfx.go`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use super::openrgb::{OrgbConn, OrgbDevice, OrgbMode, MODE_HAS_BRIGHTNESS, MODE_HAS_PER_LED_COLOR};
use super::{color_values, LightingState};

pub const FX_UNIT: &str = "redku-lighting-fx";
pub const FX_FPS: u32 = 30;

/// One effect Redku can draw. `speed` advertises the speed knob.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FxEffect {
    pub id: &'static str,
    pub label: &'static str,
    pub speed: bool,
}

/// The catalogue, in the order the Hub lists it.
pub static FX_EFFECTS: &[FxEffect] = &[
    FxEffect {
        id: "solid",
        label: "Solid",
        speed: false,
    },
    FxEffect {
        id: "breathe",
        label: "Breathe",
        speed: true,
    },
    FxEffect {
        id: "pulse",
        label: "Pulse",
        speed: true,
    },
    FxEffect {
        id: "spectrum",
        label: "Spectrum",
        speed: true,
    },
    FxEffect {
        id: "wave",
        label: "Rainbow Wave",
        speed: true,
    },
    FxEffect {
        id: "comet",
        label: "Comet",
        speed: true,
    },
    FxEffect {
        id: "scanner",
        label: "Scanner",
        speed: true,
    },
];

pub fn fx_by_id(id: &str) -> Option<FxEffect> {
    FX_EFFECTS.iter().copied().find(|effect| effect.id == id)
}

/// The mode to sit a device in while Redku paints it. Named the way OpenRGB
/// names them, most direct first.
pub fn paint_mode(device: &OrgbDevice) -> Option<(usize, OrgbMode)> {
    for want in ["Direct", "Custom", "Static"] {
        if let Some((idx, mode)) = device.mode(want) {
            if mode.has(MODE_HAS_PER_LED_COLOR) {
                return Some((idx, mode));
            }
        }
    }
    device
        .modes
        .iter()
        .enumerate()
        .find(|(_, mode)| mode.has(MODE_HAS_PER_LED_COLOR))
        .map(|(idx, mode)| (idx, mode.clone()))
}

/// Whether Redku's own effects are available on this device.
pub fn can_paint(device: &OrgbDevice) -> bool {
    paint_mode(device).is_some()
}

/// Where each LED sits across the device, 0 at one edge and 1 at the other. A
/// keyboard reports a grid, so an effect travels left to right the way it
/// looks; a device without one falls back to LED order.
pub fn led_positions(device: &OrgbDevice) -> Vec<f64> {
    let count = if device.led_count < 0 {
        0
    } else {
        device.led_count as usize
    };
    let mut pos = vec![0.0f64; count];
    if count > 1 {
        for (i, slot) in pos.iter_mut().enumerate() {
            *slot = i as f64 / (count - 1) as f64;
        }
    }
    for zone in &device.zones {
        if zone.map.is_empty() || zone.w < 2 {
            continue;
        }
        let width = zone.w as usize;
        let height = zone.h as usize;
        for row in 0..height {
            for col in 0..width {
                let led = zone.map[row * width + col];
                if led == 0xFFFF_FFFF || (led as usize) >= pos.len() {
                    continue;
                }
                pos[led as usize] = col as f64 / (zone.w - 1) as f64;
            }
        }
    }
    pos
}

/// Renders one frame: `t` is seconds since the effect started, `base` the
/// colour it is built from, `bri` a 0..1 scale, `speed` a 0..1 rate.
pub fn fx_frame(id: &str, pos: &[f64], t: f64, speed: f64, bri: f64, base: u32) -> Vec<u32> {
    let mut out = vec![0u32; pos.len()];
    let (red, green, blue) = unpack_rgb(base);
    let (hue, saturation, _value) = rgb_to_hsv(red, green, blue);
    let saturation = if saturation < 0.05 {
        // A white or grey pick still cycles hue for the rainbow effects.
        1.0
    } else {
        saturation
    };
    // 0.25x .. 2x of a one-second beat, so the slow end is calm and the fast
    // end is quick without becoming a strobe.
    let rate = 0.25 + speed * 1.75;

    match id {
        "breathe" => {
            let k = 0.15 + 0.85 * (0.5 - 0.5 * (2.0 * std::f64::consts::PI * t * rate * 0.5).cos());
            fill(&mut out, scale_rgb(base, k * bri));
            out
        }
        "pulse" => {
            let mut k = 0.1;
            if (t * rate) % 1.0 < 0.5 {
                k = 1.0;
            }
            fill(&mut out, scale_rgb(base, k * bri));
            out
        }
        "spectrum" => {
            let shifted = (hue + t * rate * 0.15) % 1.0;
            fill(&mut out, scale_rgb(pack_hsv(shifted, saturation, 1.0), bri));
            out
        }
        "wave" => {
            for (slot, position) in out.iter_mut().zip(pos.iter()) {
                let shifted = (hue + t * rate * 0.15 + position * 0.9) % 1.0;
                *slot = scale_rgb(pack_hsv(shifted, saturation, 1.0), bri);
            }
            out
        }
        "comet" => {
            let head = (t * rate * 0.4) % 1.3 - 0.15;
            for (slot, position) in out.iter_mut().zip(pos.iter()) {
                let distance = head - position;
                let mut k = 0.0;
                if (0.0..0.35).contains(&distance) {
                    k = 1.0 - distance / 0.35;
                }
                *slot = scale_rgb(base, k * k * bri);
            }
            out
        }
        "scanner" => {
            // A band that runs to one edge and back, so a keyboard sweeps
            // rather than jumping to the far side every cycle.
            let phase = (t * rate * 0.4) % 2.0;
            let head = if phase > 1.0 { 2.0 - phase } else { phase };
            for (slot, position) in out.iter_mut().zip(pos.iter()) {
                let distance = (head - position).abs();
                let mut k = 0.0;
                if distance < 0.18 {
                    k = 1.0 - distance / 0.18;
                }
                *slot = scale_rgb(base, k * k * bri);
            }
            out
        }
        _ => {
            fill(&mut out, scale_rgb(base, bri));
            out
        }
    }
}

fn fill(out: &mut [u32], color: u32) {
    for slot in out.iter_mut() {
        *slot = color;
    }
}

/// Unpacks OpenRGB's red-in-the-low-byte packing to 0..1 channels.
pub fn unpack_rgb(color: u32) -> (f64, f64, f64) {
    (
        ((color & 0xFF) as f64) / 255.0,
        (((color >> 8) & 0xFF) as f64) / 255.0,
        (((color >> 16) & 0xFF) as f64) / 255.0,
    )
}

pub fn scale_rgb(color: u32, scale: f64) -> u32 {
    if scale <= 0.0 {
        return 0;
    }
    let scale = if scale > 1.0 { 1.0 } else { scale };
    let red = ((color & 0xFF) as f64 * scale + 0.5) as u32;
    let green = (((color >> 8) & 0xFF) as f64 * scale + 0.5) as u32;
    let blue = (((color >> 16) & 0xFF) as f64 * scale + 0.5) as u32;
    red | (green << 8) | (blue << 16)
}

pub fn rgb_to_hsv(red: f64, green: f64, blue: f64) -> (f64, f64, f64) {
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let hue = if delta == 0.0 {
        0.0
    } else if max == red {
        ((green - blue) / delta / 6.0 + 1.0) % 1.0
    } else if max == green {
        ((blue - red) / delta + 2.0) / 6.0
    } else {
        ((red - green) / delta + 4.0) / 6.0
    };
    let saturation = if max > 0.0 { delta / max } else { 0.0 };
    (hue, saturation, max)
}

pub fn pack_hsv(hue: f64, saturation: f64, value: f64) -> u32 {
    let section = (((hue % 1.0) + 1.0) % 1.0) * 6.0;
    let index = section.floor();
    let fraction = section - index;
    let p = value * (1.0 - saturation);
    let q = value * (1.0 - saturation * fraction);
    let t = value * (1.0 - saturation * (1.0 - fraction));
    let (red, green, blue) = match (index as i32) % 6 {
        0 => (value, t, p),
        1 => (q, value, p),
        2 => (p, value, t),
        3 => (p, q, value),
        4 => (t, p, value),
        _ => (value, p, q),
    };
    ((red * 255.0 + 0.5) as u32)
        | (((green * 255.0 + 0.5) as u32) << 8)
        | (((blue * 255.0 + 0.5) as u32) << 16)
}

/// Paints every managed device that asked for a Redku effect, and exits once
/// none do (the user picked device effects again, handed the devices back, or
/// switched lighting off). One process for every device, so a keyboard and a
/// mouse stay in step.
pub fn run_animate() -> Result<(), String> {
    let mut conn =
        OrgbConn::dial(Duration::from_secs(3)).map_err(|_| "OpenRGB is not running".to_string())?;
    let live = conn.devices()?;

    let mut by_key: HashMap<String, (OrgbDevice, Vec<f64>)> = HashMap::new();
    for device in &live {
        by_key.insert(
            super::device_key(device),
            (device.clone(), led_positions(device)),
        );
    }

    let mut state = super::load_lighting();
    let mut stamp = fx_stamp();
    let mut accent = super::accent_color();
    let mut seated: HashMap<String, String> = HashMap::new();
    let start = Instant::now();
    let tick = Duration::from_secs(1) / FX_FPS;

    loop {
        std::thread::sleep(tick);
        let current = fx_stamp();
        if current != stamp {
            stamp = current;
            state = super::load_lighting();
            accent = super::accent_color();
        }
        let mut work = 0usize;
        for (key, settings) in &state.devices {
            if !state.enabled || !settings.managed || settings.effect.is_empty() {
                seated.remove(key);
                continue;
            }
            let Some((device, pos)) = by_key.get(key) else {
                continue;
            };
            work += 1;
            if seated.get(key) != Some(&settings.effect) {
                let Some((idx, mut mode)) = paint_mode(device) else {
                    continue;
                };
                if mode.has(MODE_HAS_BRIGHTNESS) {
                    mode.bri = mode.bri_max;
                }
                conn.set_mode(device, idx, &mode)?;
                seated.insert(key.clone(), settings.effect.clone());
            }
            let base = color_values(settings, &accent, 1)
                .first()
                .copied()
                .unwrap_or(0x00FF_FFFF);
            let brightness = if settings.brightness >= 0 {
                settings.brightness as f64 / 100.0
            } else {
                1.0
            };
            let speed = if settings.speed >= 0 {
                settings.speed as f64 / 100.0
            } else {
                0.5
            };
            let frame = fx_frame(
                &settings.effect,
                pos,
                start.elapsed().as_secs_f64(),
                speed,
                brightness,
                base,
            );
            conn.set_leds(device, &frame)?;
        }
        if work == 0 {
            return Ok(());
        }
    }
}

/// A cheap fingerprint of the two files the painter follows, so a Hub change
/// or a wallpaper retint reaches the device within a frame or two without
/// watching for signals.
fn fx_stamp() -> String {
    let mut out = String::new();
    for path in [super::lighting_path(), super::palette_path()] {
        if let Ok(metadata) = std::fs::metadata(&path) {
            let nanos = metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0);
            out.push_str(&format!("{nanos}/{};", metadata.len()));
        }
    }
    out
}

/// Starts the painter when a device wants a Redku effect, and leaves it alone
/// otherwise: it exits by itself once nothing needs painting.
pub fn ensure_animator(state: &LightingState) {
    let want = state.enabled
        && state
            .devices
            .values()
            .any(|settings| settings.managed && !settings.effect.is_empty());
    if !want || animator_running() {
        return;
    }
    let self_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("redku-hub"));
    let _ = Command::new("redku-host")
        .args([
            "transient",
            "start",
            FX_UNIT,
            "--prop",
            "Description=Redku lighting effects",
            "--",
        ])
        .arg(&self_exe)
        .args(["lighting", "animate"])
        .status();
}

fn animator_running() -> bool {
    Command::new("redku-host")
        .args(["transient", "is-active", FX_UNIT])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lighting::openrgb::{OrgbZone, MODE_HAS_MODE_COLOR};

    // A two-row grid, so a spatial effect has real positions to travel across.
    fn grid_device() -> OrgbDevice {
        OrgbDevice {
            name: "Grid".to_string(),
            led_count: 6,
            modes: vec![
                OrgbMode {
                    name: "Direct".to_string(),
                    flags: MODE_HAS_PER_LED_COLOR | MODE_HAS_BRIGHTNESS,
                    bri_max: 3,
                    ..OrgbMode::default()
                },
                OrgbMode {
                    name: "Static".to_string(),
                    flags: MODE_HAS_MODE_COLOR,
                    colors_min: 1,
                    colors_max: 1,
                    ..OrgbMode::default()
                },
            ],
            zones: vec![OrgbZone {
                name: "Keys".to_string(),
                leds: 6,
                w: 3,
                h: 2,
                map: vec![0, 1, 2, 3, 4, 5],
                ..OrgbZone::default()
            }],
            ..OrgbDevice::default()
        }
    }

    #[test]
    fn paint_mode_prefers_direct() {
        let (idx, mode) = paint_mode(&grid_device()).expect("paint mode");
        assert_eq!(idx, 0);
        assert_eq!(mode.name, "Direct");
        // A device with no per-LED mode cannot be painted, so no Redku effect
        // is offered for it and the UI shows only its own effects.
        let plain = OrgbDevice {
            modes: vec![OrgbMode {
                name: "Static".to_string(),
                flags: MODE_HAS_MODE_COLOR,
                ..OrgbMode::default()
            }],
            ..OrgbDevice::default()
        };
        assert!(!can_paint(&plain));
    }

    #[test]
    fn led_positions_follow_the_grid() {
        let pos = led_positions(&grid_device());
        assert_eq!(pos, vec![0.0, 0.5, 1.0, 0.0, 0.5, 1.0]);
        // No grid: fall back to LED order, still spanning the device.
        let flat = led_positions(&OrgbDevice {
            led_count: 3,
            ..OrgbDevice::default()
        });
        assert_eq!(flat[0], 0.0);
        assert_eq!(flat[2], 1.0);
    }

    #[test]
    fn solid_paints_one_colour_scaled_by_brightness() {
        let pos = led_positions(&grid_device());
        let full = fx_frame("solid", &pos, 0.0, 0.0, 1.0, 0x2356F2); // #F25623
        for color in &full {
            assert_eq!(*color, 0x2356F2);
        }
        let half = fx_frame("solid", &pos, 0.0, 0.0, 0.5, 0x2356F2);
        assert_eq!(half[0], 0x122B79); // R 242->121, G 86->43, B 35->18
        let dark = fx_frame("solid", &pos, 0.0, 0.0, 0.0, 0x2356F2);
        assert_eq!(dark[0], 0);
    }

    #[test]
    fn wave_varies_across_the_device_and_over_time() {
        let pos = led_positions(&grid_device());
        let a = fx_frame("wave", &pos, 0.0, 0.5, 1.0, 0x0000FF);
        assert_ne!(a[0], a[1]);
        assert_ne!(a[1], a[2]);
        assert_eq!(a[0], a[3]);
        assert_eq!(a[2], a[5]);
        let b = fx_frame("wave", &pos, 1.5, 0.5, 1.0, 0x0000FF);
        assert_ne!(a[0], b[0]);
    }

    #[test]
    fn breathe_rises_to_the_base_colour_and_falls_back() {
        let base: u32 = 0x2356F2;
        let mut brightest: u32 = 0;
        let mut dimmest: u32 = 0xFF_FFFF;
        for step in 0..200 {
            let c = fx_frame("breathe", &[0.0], step as f64 * 0.02, 0.5, 1.0, base)[0];
            if c & 0xFF > brightest & 0xFF {
                brightest = c;
            }
            if c & 0xFF < dimmest & 0xFF {
                dimmest = c;
            }
        }
        assert_eq!(brightest, base, "a breath must reach the base colour");
        assert_ne!(dimmest, base);
        assert_ne!(dimmest, 0);
    }

    #[test]
    fn comet_and_scanner_light_only_a_band() {
        let pos: Vec<f64> = (0..20).map(|i| i as f64 / 19.0).collect();
        for id in ["comet", "scanner"] {
            let frame = fx_frame(id, &pos, 0.8, 1.0, 1.0, 0x0000FF);
            let lit = frame.iter().filter(|color| **color != 0).count();
            assert!(
                lit > 0 && lit < frame.len(),
                "{id} lit {lit} of {}",
                frame.len()
            );
        }
    }

    #[test]
    fn spectrum_is_one_colour_that_cycles() {
        let pos = vec![0.0, 0.5, 1.0];
        let a = fx_frame("spectrum", &pos, 0.0, 1.0, 1.0, 0x0000FF);
        assert_eq!(a[0], a[1]);
        assert_eq!(a[1], a[2]);
        let b = fx_frame("spectrum", &pos, 2.0, 1.0, 1.0, 0x0000FF);
        assert_ne!(a[0], b[0]);
    }

    #[test]
    fn unknown_effect_falls_back_to_solid() {
        let got = fx_frame("nonsense", &[0.0, 1.0], 3.0, 1.0, 1.0, 0x2356F2);
        assert_eq!(got, vec![0x2356F2, 0x2356F2]);
    }

    #[test]
    fn hue_round_trip() {
        for color in [0x0000FFu32, 0x00FF00, 0xFF0000, 0x2356F2] {
            let (r, g, b) = unpack_rgb(color);
            let (h, s, v) = rgb_to_hsv(r, g, b);
            assert_eq!(pack_hsv(h, s, v), color, "round trip of {color:#x}");
        }
    }

    #[test]
    fn effect_catalogue_is_self_consistent() {
        use std::collections::BTreeSet;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for effect in FX_EFFECTS {
            assert!(!effect.id.is_empty() && !effect.label.is_empty());
            assert!(
                seen.insert(effect.id),
                "duplicate effect id {:?}",
                effect.id
            );
            assert!(fx_by_id(effect.id).is_some());
        }
        assert!(fx_by_id("solid").is_some());
        assert!(fx_by_id("does-not-exist").is_none());
    }
}
