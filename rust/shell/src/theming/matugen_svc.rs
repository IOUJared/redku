//! matugen.go: the dynamic colour pipeline and sole renderer of the
//! wallpaper palette. Generates the scheme with the installed `matugen`
//! binary (two passes: scheme generation with --dry-run --json, then
//! templating from a carrier JSON), authors ~/.cache/redku/colors.json,
//! and fans the palette into the app templates.
//!
//! DEVIATION (image decoding): Go decodes png/jpeg/gif in-process for the
//! smart-mode luma and achromatic checks, falling back to ffmpeg. This
//! crate has no `image` dependency (Cargo.toml is owned elsewhere), so
//! both measures go through ffmpeg subprocesses for every format —
//! ffmpeg covers webp too, which Go's stdlib path missed anyway. The
//! switches (grid sampling, weights, thresholds) match Go's ffmpeg
//! fallback exactly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::Deserialize;

use super::perfconfig::ryoku_config_dir;
use super::wallpaper::live_frame;

pub(crate) type Palette = BTreeMap<String, String>;
pub(crate) type Tones = BTreeMap<String, BTreeMap<String, String>>;
pub(crate) type KdeEmitFn = dyn Fn() + Send + Sync;

// --- paths -------------------------------------------------------------------

pub(crate) fn matugen_config_home() -> PathBuf {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"),
    }
}

pub(crate) fn matugen_cache_home() -> PathBuf {
    match std::env::var("XDG_CACHE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"),
    }
}

pub(crate) fn matugen_data_home() -> PathBuf {
    match std::env::var("XDG_DATA_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("share"),
    }
}

pub(crate) fn matugen_state_home() -> PathBuf {
    match std::env::var("XDG_STATE_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("state"),
    }
}

pub(crate) fn matugen_template_dir() -> PathBuf {
    matugen_config_home().join("matugen")
}

pub(crate) fn matugen_knobs_path() -> PathBuf {
    ryoku_config_dir().join("matugen.json")
}

pub(crate) fn matugen_colors_path() -> PathBuf {
    matugen_cache_home().join("redku").join("colors.json")
}

pub(crate) fn matugen_tones_path() -> PathBuf {
    matugen_cache_home().join("redku").join("tones.json")
}

pub(crate) fn write_json_file(path: &Path, value: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut bytes = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    bytes.push('\n');
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp_path = PathBuf::from(tmp);
    std::fs::write(&tmp_path, &bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp_path, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

// --- process shims -----------------------------------------------------------

pub(crate) fn run_command(name: &str, args: &[&str]) -> Result<(), String> {
    std::process::Command::new(name)
        .args(args)
        .status()
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn run_command_output(name: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new(name)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!(
            "{} {}: {}",
            name,
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn look_path(bin: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        let cand = dir.join(bin);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

// --- knobs -------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct MatugenKnobs {
    pub mode: String,
    pub contrast: f64,
    pub lightness_dark: f64,
    pub lightness_light: f64,
    pub prefer: String,
    pub scheme_type: String,
    pub source_color_index: i64,
    pub theme_ryoku_apps: bool,
    pub templates: Option<BTreeMap<String, bool>>,
}

const MATUGEN_SCHEME_TYPE: &str = "scheme-tonal-spot";

fn default_matugen_knobs() -> MatugenKnobs {
    MatugenKnobs {
        mode: "smart".to_string(),
        contrast: 0.0,
        lightness_dark: 0.0,
        lightness_light: 0.0,
        prefer: "saturation".to_string(),
        scheme_type: MATUGEN_SCHEME_TYPE.to_string(),
        source_color_index: 0,
        theme_ryoku_apps: true,
        templates: None,
    }
}

#[derive(Debug, Default, Deserialize)]
struct KnobsDoc {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    contrast: Option<f64>,
    #[serde(default, rename = "lightnessDark")]
    lightness_dark: Option<f64>,
    #[serde(default, rename = "lightnessLight")]
    lightness_light: Option<f64>,
    #[serde(default)]
    prefer: Option<String>,
    #[serde(default, rename = "schemeType")]
    scheme_type: Option<String>,
    #[serde(default, rename = "sourceColorIndex")]
    source_color_index: Option<i64>,
    #[serde(default, rename = "themeRyokuApps")]
    theme_ryoku_apps: Option<bool>,
    #[serde(default)]
    templates: Option<BTreeMap<String, bool>>,
}

pub(crate) fn read_matugen_knobs() -> MatugenKnobs {
    let mut k = default_matugen_knobs();
    let bytes = match std::fs::read(matugen_knobs_path()) {
        Ok(b) => b,
        Err(_) => return k,
    };
    let doc: KnobsDoc = match serde_json::from_slice(&bytes) {
        Ok(d) => d,
        Err(_) => return k,
    };
    if let Some(m) = doc.mode.filter(|s| !s.is_empty()) {
        k.mode = m;
    }
    if let Some(s) = doc.scheme_type.filter(|s| !s.is_empty()) {
        k.scheme_type = s;
    }
    if let Some(c) = doc.contrast {
        k.contrast = c;
    }
    if let Some(v) = doc.lightness_dark {
        k.lightness_dark = v;
    }
    if let Some(v) = doc.lightness_light {
        k.lightness_light = v;
    }
    if let Some(p) = doc.prefer.filter(|s| !s.is_empty()) {
        k.prefer = p;
    }
    if let Some(i) = doc.source_color_index {
        k.source_color_index = i;
    }
    if let Some(b) = doc.theme_ryoku_apps {
        k.theme_ryoku_apps = b;
    }
    k.templates = doc.templates;
    k
}

const MATUGEN_PREFERS: &[&str] = &[
    "darkness",
    "lightness",
    "saturation",
    "less-saturation",
    "value",
    "closest-to-fallback",
];
const MATUGEN_SCHEMES: &[&str] = &[
    "scheme-tonal-spot",
    "scheme-vibrant",
    "scheme-expressive",
    "scheme-fidelity",
    "scheme-content",
    "scheme-fruit-salad",
    "scheme-rainbow",
    "scheme-neutral",
    "scheme-monochrome",
];

/// Matugen returns the 2021 dark tones; Android 16 (the 2025 spec) draws
/// its surfaces darker. This shift brings surface and its containers to
/// within a tone or two of those. The reader's `lightness_dark` stays
/// relative to it. Mirrors upstream `matugenDarkBaseline`.
const MATUGEN_DARK_BASELINE: f64 = -0.03;

pub(crate) fn matugen_args(img: &str, k: &MatugenKnobs, mode: &str) -> Result<Vec<String>, String> {
    if mode != "dark" && mode != "light" {
        return Err(format!("unresolved mode {mode:?} (want dark|light)"));
    }
    if !MATUGEN_PREFERS.iter().any(|p| *p == k.prefer) {
        return Err(format!("unknown prefer {:?}", k.prefer));
    }
    let scheme = if k.scheme_type.is_empty() {
        MATUGEN_SCHEME_TYPE
    } else {
        k.scheme_type.as_str()
    };
    if !MATUGEN_SCHEMES.contains(&scheme) {
        return Err(format!("unknown schemeType {scheme:?}"));
    }
    let c = k.contrast.clamp(-1.0, 1.0);
    let f = |v: f64| format!("{v:.2}");
    Ok(vec![
        "image".to_string(),
        img.to_string(),
        "-t".to_string(),
        scheme.to_string(),
        "-m".to_string(),
        mode.to_string(),
        "--contrast".to_string(),
        f(c),
        "--lightness-dark".to_string(),
        f(k.lightness_dark + MATUGEN_DARK_BASELINE),
        "--lightness-light".to_string(),
        f(k.lightness_light),
        "--source-color-index".to_string(),
        k.source_color_index.to_string(),
        "--prefer".to_string(),
        k.prefer.clone(),
        "--json".to_string(),
        "hex".to_string(),
        "--dry-run".to_string(),
    ])
}

// --- sun window (observed by the weather poll, sun.go) -----------------------

static SUN_WINDOW: Mutex<Option<(SystemTime, SystemTime)>> = Mutex::new(None);

// Seam for the weather poll to publish the sun window; test-covered meanwhile.
#[allow(dead_code)]
pub(crate) fn observe_sun_window(sunrise: SystemTime, sunset: SystemTime) {
    *SUN_WINDOW.lock().unwrap_or_else(|e| e.into_inner()) = Some((sunrise, sunset));
}

pub(crate) fn sun_window() -> Option<(SystemTime, SystemTime)> {
    *SUN_WINDOW.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn is_daytime(now: SystemTime, sunrise: SystemTime, sunset: SystemTime) -> bool {
    now >= sunrise && now < sunset
}

// --- mode resolution ---------------------------------------------------------

pub(crate) fn smart_mode(luma: f64) -> &'static str {
    if luma >= 0.5 {
        "light"
    } else {
        "dark"
    }
}

pub(crate) fn resolve_mode(mode: &str, img: &str) -> String {
    match mode {
        "light" | "dark" => return mode.to_string(),
        "sun" => return sun_mode(img),
        _ => {}
    }
    let luma = if super::wallpaper::is_video(img) {
        video_luma(img)
    } else {
        image_luma(img)
    };
    match luma {
        Some(l) => smart_mode(l).to_string(),
        None => "dark".to_string(),
    }
}

fn sun_mode(img: &str) -> String {
    match sun_window() {
        Some((sunrise, sunset)) => {
            if is_daytime(SystemTime::now(), sunrise, sunset) {
                "light".to_string()
            } else {
                "dark".to_string()
            }
        }
        None => resolve_mode("smart", img),
    }
}

pub(crate) fn video_luma(video: &str) -> Option<f64> {
    let out = run_command_output(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-t",
            "60",
            "-i",
            video,
            "-vf",
            "fps=1,scale=32:18",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "-",
        ],
    )
    .ok()?;
    if out.is_empty() {
        return None;
    }
    let sum: i64 = out.iter().map(|b| i64::from(*b)).sum();
    Some(sum as f64 / out.len() as f64 / 255.0)
}

/// Mean perceptual luma via a 1x1 area-averaged ffmpeg downscale (the Go
/// ffmpeg fallback; see the module deviation note).
pub(crate) fn image_luma(img: &str) -> Option<f64> {
    let out = run_command_output(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-i",
            img,
            "-vf",
            "scale=1:1:flags=area",
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ],
    )
    .ok()?;
    if out.len() < 3 {
        return None;
    }
    let (r, g, b) = (f64::from(out[0]), f64::from(out[1]), f64::from(out[2]));
    Some((0.299 * r + 0.587 * g + 0.114 * b) / 255.0)
}

/// Mean HSV saturation over a 32x32 ffmpeg grid, skipping near-black cells.
pub(crate) fn image_chroma(img: &str) -> Option<f64> {
    const N: usize = 32;
    let out = run_command_output(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-i",
            img,
            "-vf",
            &format!("scale={N}:{N}:flags=area"),
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ],
    )
    .ok()?;
    if out.len() < N * N * 3 {
        return None;
    }
    mean_saturation(&out)
}

pub(crate) fn mean_saturation(rgb: &[u8]) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut cnt = 0.0f64;
    for px in rgb.as_chunks::<3>().0 {
        let mx = px[0].max(px[1]).max(px[2]);
        if mx < 24 {
            continue;
        }
        let mn = px[0].min(px[1]).min(px[2]);
        sum += f64::from(mx - mn) / f64::from(mx);
        cnt += 1.0;
    }
    if cnt == 0.0 {
        return Some(0.0);
    }
    Some(sum / cnt)
}

pub(crate) const ACHROMATIC_CHROMA: f64 = 0.05;

pub(crate) fn image_achromatic(img: &str) -> bool {
    match image_chroma(img) {
        Some(c) => c < ACHROMATIC_CHROMA,
        None => false,
    }
}

// --- theme.json shadow keys ----------------------------------------------------

pub(crate) fn sync_follow_wallpaper(theme_name: &str) {
    let path = ryoku_config_dir().join("theme.json");
    let mut doc: serde_json::Map<String, serde_json::Value> = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let scheme = doc.get("scheme").and_then(|v| v.as_str()).unwrap_or("");
    let locked = scheme == "light" || scheme == "dark";
    let follow = !static_name(theme_name) && !locked;
    if doc.get("followWallpaper").and_then(|v| v.as_bool()) == Some(follow) {
        return;
    }
    doc.insert(
        "followWallpaper".to_string(),
        serde_json::Value::Bool(follow),
    );
    let _ = write_json_file(&path, &serde_json::Value::Object(doc));
}

pub(crate) fn match_wallpaper_on() -> bool {
    match std::fs::read(ryoku_config_dir().join("theme.json")) {
        Ok(b) => {
            let v: serde_json::Value = match serde_json::from_slice(&b) {
                Ok(v) => v,
                Err(_) => return true,
            };
            v.get("followWallpaper")
                .and_then(|x| x.as_bool())
                .unwrap_or(true)
        }
        Err(_) => true,
    }
}

pub(crate) fn gtk_theme_setting() -> String {
    let read = |path: &Path| -> String {
        match std::fs::read(path) {
            Ok(b) => {
                let v: serde_json::Value = match serde_json::from_slice(&b) {
                    Ok(v) => v,
                    Err(_) => return "adw".to_string(),
                };
                v.get("gtkTheme")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string()
            }
            Err(_) => "adw".to_string(),
        }
    };
    match read(&ryoku_config_dir().join("theme.json")).as_str() {
        "adw" | "adwaita" | "system" => read(&ryoku_config_dir().join("theme.json")),
        _ => "adw".to_string(),
    }
}

pub(crate) fn resolve_gtk_theme(mode: &str) -> String {
    let dark = mode != "light";
    match gtk_theme_setting().as_str() {
        "system" => String::new(),
        "adwaita" => {
            if dark {
                "Adwaita-dark".to_string()
            } else {
                "Adwaita".to_string()
            }
        }
        _ => {
            if dark {
                "adw-gtk3-dark".to_string()
            } else {
                "adw-gtk3".to_string()
            }
        }
    }
}

pub(crate) fn gnome_accent_on() -> bool {
    match std::fs::read(ryoku_config_dir().join("theme.json")) {
        Ok(b) => {
            let v: serde_json::Value = match serde_json::from_slice(&b) {
                Ok(v) => v,
                Err(_) => return true,
            };
            v.get("gnomeAccent")
                .and_then(|x| x.as_bool())
                .unwrap_or(true)
        }
        Err(_) => true,
    }
}

pub(crate) fn static_theme_name() -> String {
    let path = ryoku_config_dir().join("shell.json");
    let b = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return String::new(),
    };
    let v: serde_json::Value = match serde_json::from_slice(&b) {
        Ok(v) => v,
        Err(_) => return String::new(),
    };
    let name = v
        .get("theme")
        .and_then(|t| t.get("theme"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if static_name(name) {
        name.to_string()
    } else {
        String::new()
    }
}

pub(crate) fn static_theme_active() -> bool {
    !static_theme_name().is_empty()
}

pub(crate) fn static_name(name: &str) -> bool {
    !matches!(name, "" | "Default" | "Wallpaper")
}

pub(crate) fn matugen_follows() -> bool {
    match_wallpaper_on() && !static_theme_active()
}

// --- palette generation --------------------------------------------------------

pub(crate) fn generate_palette_still(
    img: &str,
    source: &str,
) -> Result<(Palette, Palette, Palette, Option<Tones>, String), String> {
    let k = read_matugen_knobs();
    let mode = resolve_mode(&k.mode, source);
    let args = matugen_args(img, &k, &mode)?;
    let out = run_matugen_capture(&args)?;
    let (mut active, mut dark, mut light) = parse_matugen_palette(&out, &mode)?;
    let mut tones = parse_matugen_tones(&out);
    if image_achromatic(img) {
        neutralize_palette(&mut active);
        neutralize_palette(&mut dark);
        neutralize_palette(&mut light);
        if let Some(t) = tones.as_mut() {
            neutralize_tones(t);
        }
    }
    Ok((active, dark, light, tones, mode))
}

fn run_matugen_capture(args: &[String]) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new("matugen")
        .args(args)
        .output()
        .map_err(|e| format!("matugen {}: {}", args[0], e))?;
    if !out.status.success() {
        return Err(format!(
            "matugen {}: exit {}: {}",
            args[0],
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

#[derive(Debug, Deserialize)]
struct MatugenEntry {
    #[serde(default)]
    color: String,
    #[serde(default)]
    hex: String,
}

pub(crate) fn parse_matugen_palette(
    out: &[u8],
    mode_key: &str,
) -> Result<(Palette, Palette, Palette), String> {
    #[derive(Debug, Deserialize)]
    struct Doc {
        #[serde(default)]
        colors: BTreeMap<String, BTreeMap<String, MatugenEntry>>,
    }
    let doc: Doc = serde_json::from_slice(out).map_err(|e| format!("matugen json: {e}"))?;
    if doc.colors.is_empty() {
        return Err("matugen output carried no colors".to_string());
    }
    let pick = |buckets: &BTreeMap<String, MatugenEntry>, keys: &[&str]| -> Option<String> {
        for m in keys {
            if let Some(e) = buckets.get(*m) {
                if !e.color.is_empty() {
                    return Some(e.color.clone());
                }
                if !e.hex.is_empty() {
                    return Some(e.hex.clone());
                }
            }
        }
        None
    };
    let order: [&str; 4] = [mode_key, "default", "dark", "light"];
    let mut active: Palette = BTreeMap::new();
    let mut dark: Palette = BTreeMap::new();
    let mut light: Palette = BTreeMap::new();
    for (role, buckets) in &doc.colors {
        if let Some(v) = pick(buckets, &order) {
            active.insert(role.clone(), v);
        }
        if let Some(v) = pick(buckets, &["dark"]) {
            dark.insert(role.clone(), v);
        }
        if let Some(v) = pick(buckets, &["light"]) {
            light.insert(role.clone(), v);
        }
    }
    if active.is_empty() {
        return Err("matugen output had no usable colors".to_string());
    }
    for (role, hex) in &active {
        dark.entry(role.clone()).or_insert_with(|| hex.clone());
        light.entry(role.clone()).or_insert_with(|| hex.clone());
    }
    Ok((active, dark, light))
}

pub(crate) fn parse_matugen_tones(out: &[u8]) -> Option<Tones> {
    #[derive(Debug, Deserialize)]
    struct Doc {
        #[serde(default)]
        palettes: BTreeMap<String, BTreeMap<String, MatugenEntry>>,
    }
    let doc: Doc = serde_json::from_slice(out).ok()?;
    if doc.palettes.is_empty() {
        return None;
    }
    let mut ramps: Tones = BTreeMap::new();
    for (name, tones) in &doc.palettes {
        let mut ramp: BTreeMap<String, String> = BTreeMap::new();
        for (tone, e) in tones {
            if !e.color.is_empty() {
                ramp.insert(tone.clone(), e.color.clone());
            } else if !e.hex.is_empty() {
                ramp.insert(tone.clone(), e.hex.clone());
            }
        }
        if !ramp.is_empty() {
            ramps.insert(matugen_ramp_name(name).to_string(), ramp);
        }
    }
    if ramps.is_empty() {
        None
    } else {
        Some(ramps)
    }
}

fn matugen_ramp_name(name: &str) -> &str {
    if name == "neutral_variant" {
        "neutralVariant"
    } else {
        name
    }
}

// --- neutralization ------------------------------------------------------------

fn rel_luminance(r8: u8, g8: u8, b8: u8) -> f64 {
    let lin = |v: u8| -> f64 {
        let u = f64::from(v) / 255.0;
        if u <= 0.04045 {
            u / 12.92
        } else {
            ((u + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r8) + 0.7152 * lin(g8) + 0.0722 * lin(b8)
}

fn srgb_from_linear(u: f64) -> f64 {
    if u <= 0.0031308 {
        u * 12.92
    } else {
        1.055 * u.powf(1.0 / 2.4) - 0.055
    }
}

pub(crate) fn neutralize_hex(hex: &str) -> String {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() != 6 {
        return hex.to_string();
    }
    let v = match i64::from_str_radix(h, 16) {
        Ok(v) => v,
        Err(_) => return hex.to_string(),
    };
    let y = rel_luminance(
        ((v >> 16) & 0xff) as u8,
        ((v >> 8) & 0xff) as u8,
        (v & 0xff) as u8,
    );
    let n = (srgb_from_linear(y) * 255.0).round() as i64;
    let n = n.clamp(0, 255);
    format!("#{n:02x}{n:02x}{n:02x}")
}

pub(crate) fn neutralize_palette(pal: &mut Palette) {
    for v in pal.values_mut() {
        *v = neutralize_hex(v);
    }
}

pub(crate) fn neutralize_tones(tones: &mut Tones) {
    for ramp in tones.values_mut() {
        for v in ramp.values_mut() {
            *v = neutralize_hex(v);
        }
    }
}

// --- shell palette shapes ------------------------------------------------------

pub(crate) const MATUGEN_ROLE_KEYS: &[(&str, &str)] = &[
    ("surface", "surface"),
    ("surface_variant", "surfaceVariant"),
    ("surface_container_lowest", "surfaceContainerLowest"),
    ("surface_container_low", "surfaceContainerLow"),
    ("surface_container", "surfaceContainer"),
    ("surface_container_high", "surfaceContainerHigh"),
    ("surface_container_highest", "surfaceContainerHighest"),
    ("inverse_surface", "inverseSurface"),
    ("inverse_on_surface", "inverseOnSurface"),
    ("surface_tint", "surfaceTint"),
    ("primary", "primary"),
    ("primary_container", "primaryContainer"),
    ("secondary", "secondary"),
    ("secondary_container", "secondaryContainer"),
    ("tertiary", "tertiary"),
    ("tertiary_container", "tertiaryContainer"),
    ("error", "error"),
    ("error_container", "errorContainer"),
    ("outline", "outline"),
    ("outline_variant", "outlineVariant"),
    ("on_surface", "onSurface"),
    ("on_surface_variant", "onSurfaceVariant"),
    ("on_primary", "onPrimary"),
    ("on_primary_container", "onPrimaryContainer"),
    ("on_secondary", "onSecondary"),
    ("on_secondary_container", "onSecondaryContainer"),
    ("on_tertiary", "onTertiary"),
    ("on_tertiary_container", "onTertiaryContainer"),
    ("on_error", "onError"),
    ("on_error_container", "onErrorContainer"),
    ("shadow", "shadow"),
    ("scrim", "scrim"),
];

pub(crate) fn matugen_base16(pal: &Palette) -> Palette {
    let pick = |k: &str, fallback: &str| -> String {
        match pal.get(k) {
            Some(v) if !v.is_empty() => v.clone(),
            _ => fallback.to_string(),
        }
    };
    let bg = pick("surface", &pick("background", "#121212"));
    let fg = pick("on_surface", &pick("on_background", "#e6e6e6"));
    let primary = pick("primary", "#a8c7fa");
    let secondary = pick("secondary", "#7cacf8");
    let tertiary = pick("tertiary", "#ffb4a9");
    let errc = pick("error", "#ffb4ab");
    let outline = pick("outline", "#8e918f");
    let on_primary_container = pick("on_primary_container", &fg);
    Palette::from([
        ("background".to_string(), bg.clone()),
        ("foreground".to_string(), fg.clone()),
        ("cursor".to_string(), fg.clone()),
        ("color0".to_string(), bg),
        ("color1".to_string(), errc.clone()),
        ("color2".to_string(), primary.clone()),
        ("color3".to_string(), tertiary.clone()),
        ("color4".to_string(), secondary.clone()),
        ("color5".to_string(), primary.clone()),
        ("color6".to_string(), tertiary.clone()),
        ("color7".to_string(), fg.clone()),
        ("color8".to_string(), outline.clone()),
        ("color9".to_string(), errc),
        ("color10".to_string(), primary.clone()),
        ("color11".to_string(), tertiary.clone()),
        ("color12".to_string(), secondary),
        ("color13".to_string(), primary),
        ("color14".to_string(), outline),
        ("color15".to_string(), on_primary_container),
    ])
}

pub(crate) fn matugen_shell_palette(pal: &Palette) -> Palette {
    let mut m = matugen_base16(pal);
    for (k, v) in pal {
        if !v.is_empty() {
            m.insert(k.clone(), v.clone());
        }
    }
    m
}

pub(crate) fn matugen_colors_json(pal: &Palette) -> Palette {
    let mut out = matugen_base16(pal);
    for (snake, camel) in MATUGEN_ROLE_KEYS {
        if let Some(v) = pal.get(*snake) {
            if !v.is_empty() {
                out.insert(camel.to_string(), v.clone());
            }
        }
    }
    out
}

pub(crate) fn palette_to_value(pal: &Palette) -> serde_json::Value {
    serde_json::Value::Object(
        pal.iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect(),
    )
}

pub(crate) fn tones_to_value(tones: &Option<Tones>) -> serde_json::Value {
    match tones {
        None => serde_json::Value::Null,
        Some(t) => serde_json::Value::Object(
            t.iter()
                .map(|(k, ramp)| (k.clone(), palette_to_value(ramp)))
                .collect(),
        ),
    }
}

fn carrier_color(hex: &str) -> serde_json::Value {
    let stripped = hex.strip_prefix('#').unwrap_or(hex);
    let (r, g, b) = if stripped.len() == 6 {
        (
            i64::from_str_radix(&stripped[0..2], 16).unwrap_or(0),
            i64::from_str_radix(&stripped[2..4], 16).unwrap_or(0),
            i64::from_str_radix(&stripped[4..6], 16).unwrap_or(0),
        )
    } else {
        (0, 0, 0)
    };
    serde_json::json!({
        "hex": hex,
        "hex_stripped": stripped,
        "red": r.to_string(),
        "green": g.to_string(),
        "blue": b.to_string(),
        "rgb": format!("{r}, {g}, {b}"),
    })
}

pub(crate) fn matugen_carrier(
    active: &Palette,
    dark: &Palette,
    light: &Palette,
    mode: &str,
) -> serde_json::Value {
    let mut colors: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    let put = |colors: &mut serde_json::Map<String, serde_json::Value>,
               name: &str,
               hex: &str,
               dark_hex: &str,
               light_hex: &str| {
        let co = carrier_color(hex);
        let mut entry = serde_json::Map::new();
        entry.insert("default".to_string(), co.clone());
        entry.insert("dark".to_string(), carrier_color(dark_hex));
        entry.insert("light".to_string(), carrier_color(light_hex));
        if let serde_json::Value::Object(fields) = co {
            for (k, v) in fields {
                entry.insert(k, v);
            }
        }
        colors.insert(name.to_string(), serde_json::Value::Object(entry));
    };
    let argb = |hex: &str| format!("#ff{}", hex.strip_prefix('#').unwrap_or(hex));
    for (k, v) in active {
        if v.is_empty() {
            continue;
        }
        let d = dark.get(k).filter(|s| !s.is_empty()).unwrap_or(v);
        let l = light.get(k).filter(|s| !s.is_empty()).unwrap_or(v);
        put(&mut colors, k, v, d, l);
        put(
            &mut colors,
            &format!("{k}_argb"),
            &argb(v),
            &argb(d),
            &argb(l),
        );
    }
    serde_json::json!({ "colors": colors, "mode": mode })
}

pub(crate) fn hex_luma(hex: &str) -> Option<f64> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() != 6 {
        return None;
    }
    let v = i64::from_str_radix(h, 16).ok()?;
    let r = ((v >> 16) & 0xff) as f64;
    let g = ((v >> 8) & 0xff) as f64;
    let b = (v & 0xff) as f64;
    Some((0.299 * r + 0.587 * g + 0.114 * b) / 255.0)
}

pub(crate) fn static_palette_mode(shell: &Palette) -> &'static str {
    match shell.get("surface").and_then(|s| hex_luma(s)) {
        Some(l) if l >= 0.5 => "light",
        _ => "dark",
    }
}

pub(crate) fn static_theme_palette(pal: &BTreeMap<String, String>) -> Palette {
    let mut conv: BTreeMap<String, String> = BTreeMap::new();
    conv.insert("background".to_string(), "background".to_string());
    conv.insert("onBackground".to_string(), "on_background".to_string());
    for (snake, camel) in MATUGEN_ROLE_KEYS {
        conv.insert(camel.to_string(), snake.to_string());
    }
    let mut out: Palette = BTreeMap::new();
    for (camel, hex) in pal {
        if let Some(snake) = conv.get(camel) {
            if !hex.is_empty() {
                out.insert(snake.clone(), hex.clone());
            }
        }
    }
    let fill = |out: &mut Palette, k: &str, from: &str| {
        let cur = out.get(k).cloned().unwrap_or_default();
        if cur.is_empty() {
            let v = out.get(from).cloned().unwrap_or_default();
            out.insert(k.to_string(), v);
        }
    };
    fill(&mut out, "surface_bright", "surface_container_high");
    fill(&mut out, "surface_dim", "surface_container_low");
    fill(&mut out, "primary_fixed", "primary");
    fill(&mut out, "primary_fixed_dim", "primary");
    fill(&mut out, "secondary_fixed", "secondary");
    fill(&mut out, "secondary_fixed_dim", "secondary");
    fill(&mut out, "tertiary_fixed", "tertiary");
    fill(&mut out, "tertiary_fixed_dim", "tertiary");
    fill(&mut out, "inverse_primary", "primary");
    fill(&mut out, "on_primary_fixed", "on_primary_container");
    fill(&mut out, "on_primary_fixed_variant", "on_surface_variant");
    fill(&mut out, "on_secondary_fixed", "on_secondary_container");
    fill(&mut out, "on_secondary_fixed_variant", "on_surface_variant");
    fill(&mut out, "on_tertiary_fixed", "on_tertiary_container");
    fill(&mut out, "on_tertiary_fixed_variant", "on_surface_variant");
    out
}

// --- templating ----------------------------------------------------------------

pub(crate) fn template_group(block: &str) -> &str {
    match block {
        "gtk3" | "gtk4" => "gtk",
        "vesktop" | "equibop" => "discord",
        "qt6ct" | "kde" => "qt",
        "hypr" => "hyprland",
        other => other,
    }
}

pub(crate) fn filter_matugen_config(toml: &str, enabled: &dyn Fn(&str) -> bool) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut keep = true;
    for ln in toml.split('\n') {
        let t = ln.trim();
        if let Some(rest) = t.strip_prefix("[templates.") {
            let block = rest.strip_suffix(']').unwrap_or(rest);
            keep = enabled(template_group(block));
        } else if t.starts_with("[config") {
            keep = true;
        }
        if keep {
            out.push(ln);
        }
    }
    out.join("\n")
}

pub(crate) fn expand_matugen_home(toml: &str) -> String {
    toml.replace(
        "~/.config/",
        &format!("{}/", matugen_config_home().display()),
    )
    .replace("~/.cache/", &format!("{}/", matugen_cache_home().display()))
    .replace(
        "~/.local/share/",
        &format!("{}/", matugen_data_home().display()),
    )
}

pub(crate) fn steam_theme_ready() -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home)
        .join(".steam")
        .join("steam")
        .join("steamui")
        .is_dir()
}

pub(crate) fn matugen_ensure_dirs() {
    let cfg = matugen_config_home();
    let cache = matugen_cache_home();
    let data = matugen_data_home();
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let dirs: Vec<PathBuf> = vec![
        cache.join("redku"),
        cache.join("matugen"),
        cfg.join("kitty"),
        cfg.join("btop").join("themes"),
        cfg.join("qt6ct").join("colors"),
        cfg.join("gtk-3.0"),
        cfg.join("gtk-4.0"),
        cfg.join("vesktop").join("themes"),
        cfg.join("equibop").join("themes"),
        cfg.join("obs-studio").join("themes"),
        cfg.join("zed").join("themes"),
        cfg.join("heroic").join("store").join("styles"),
        cfg.join("cava"),
        cfg.join("fish").join("conf.d"),
        cfg.join("bash"),
        cfg.join("zsh"),
        cfg.join("yazi"),
        cfg.join("ghostty"),
        cfg.join("micro").join("colorschemes"),
        cfg.join("matugen").join("generated"),
        cfg.join("zathura"),
        cfg.join("alacritty"),
        cfg.join("tmux"),
        cfg.join("ryotunes").join("skins").join("matugen"),
        cfg.join("zapfast").join("themes"),
        data.join("TelegramDesktop").join("tdata"),
    ];
    for d in &dirs {
        let _ = std::fs::create_dir_all(d);
    }
    if steam_theme_ready() {
        let _ = std::fs::create_dir_all(
            home.join(".steam")
                .join("steam")
                .join("steamui")
                .join("skins")
                .join("Material-Theme")
                .join("css")
                .join("main")
                .join("colors"),
        );
    }
}

pub(crate) fn nudge_obsidian() {
    let path = matugen_config_home().join("obsidian").join("obsidian.json");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return,
    };
    let doc: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return,
    };
    let generated = matugen_config_home()
        .join("matugen")
        .join("generated")
        .join("obsidian.css");
    let Some(vaults) = doc.get("vaults").and_then(|v| v.as_object()) else {
        return;
    };
    for vault in vaults.values() {
        let vault_path = vault
            .get("path")
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if vault_path.is_empty() {
            continue;
        }
        let link = Path::new(&vault_path)
            .join(".obsidian")
            .join("snippets")
            .join("redku.css");
        let is_symlink = std::fs::symlink_metadata(&link)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_symlink {
            continue;
        }
        let mut tmp_os = link.as_os_str().to_os_string();
        tmp_os.push(".redku-tmp");
        let tmp = PathBuf::from(tmp_os);
        let _ = std::fs::remove_file(&tmp);
        if std::os::unix::fs::symlink(&generated, &tmp).is_err() {
            continue;
        }
        if std::fs::rename(&tmp, &link).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn matugen_render(config: &Path, carrier: &Path) -> bool {
    if !config.is_file() {
        return false;
    }
    let out = std::process::Command::new("matugen")
        .arg("-c")
        .arg(config)
        .arg("json")
        .arg(carrier)
        .output();
    match out {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            eprintln!(
                "matugen render {}: exit {}: {}",
                config.file_name().unwrap_or_default().to_string_lossy(),
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            );
            false
        }
        Err(e) => {
            eprintln!(
                "matugen render {}: {}",
                config.file_name().unwrap_or_default().to_string_lossy(),
                e
            );
            false
        }
    }
}

pub(crate) fn matugen_render_filtered(
    config: &Path,
    carrier: &Path,
    enabled: &dyn Fn(&str) -> bool,
) -> bool {
    let bytes = match std::fs::read(config) {
        Ok(b) => b,
        Err(_) => return false,
    };
    let text = String::from_utf8_lossy(&bytes).to_string();
    let base = config.file_name().unwrap_or_default().to_string_lossy();
    let active = matugen_cache_home()
        .join("redku")
        .join(format!("active-{base}"));
    let filtered = expand_matugen_home(&filter_matugen_config(&text, enabled));
    if std::fs::write(&active, filtered).is_err() {
        return false;
    }
    matugen_render(&active, carrier)
}

pub(crate) fn matugen_render_templates(
    shell: &Palette,
    dark: &Palette,
    light: &Palette,
    mode: &str,
    k: &MatugenKnobs,
) -> bool {
    let dir = matugen_template_dir();
    matugen_ensure_dirs();
    let carrier_path = matugen_cache_home()
        .join("redku")
        .join("matugen-carrier.json");
    if let Err(e) = write_json_file(&carrier_path, &matugen_carrier(shell, dark, light, mode)) {
        eprintln!("matugen carrier: {e}");
        return false;
    }
    let templates = k.templates.clone();
    let enabled = |group: &str| -> bool {
        if group == "steam" && !steam_theme_ready() {
            return false;
        }
        match templates.as_ref().and_then(|t| t.get(group)) {
            Some(v) => *v,
            None => true,
        }
    };
    let core_rendered = matugen_render_filtered(&dir.join("config.toml"), &carrier_path, &enabled);
    if k.theme_ryoku_apps && super::theme_apps_enabled() {
        matugen_render_filtered(&dir.join("apps.toml"), &carrier_path, &enabled);
        matugen_render_filtered(
            &ryoku_config_dir()
                .join("palette-bridge")
                .join("matugen.toml"),
            &carrier_path,
            &enabled,
        );
        if enabled("obsidian") {
            nudge_obsidian();
        }
    } else {
        super::blank_gtk(&matugen_config_home());
    }
    core_rendered
}

pub(crate) fn refresh_folder_icons() {
    std::thread::spawn(|| {
        if let Err(e) = run_command("redku-cmd-folders", &[]) {
            eprintln!("matugen: folder icons: {e}");
        }
    });
}

// --- apply paths ---------------------------------------------------------------

pub(crate) fn matugen_apply(img: &str) -> Result<(), String> {
    let mut source_img = img.to_string();
    let mut still = img.to_string();
    if super::wallpaper::is_video(img) {
        let frame = live_frame(img);
        if frame.is_empty() {
            return Err(format!(
                "matugen: could not sample a still frame from {img:?}"
            ));
        }
        still = frame;
    }
    let _ = &mut source_img;
    let (active_pal, dark_pal, light_pal, tones, mode) = generate_palette_still(&still, img)?;
    write_json_file(
        &matugen_colors_path(),
        &palette_to_value(&matugen_colors_json(&active_pal)),
    )
    .map_err(|e| format!("matugen colors.json: {e}"))?;
    refresh_folder_icons();
    std::thread::spawn(|| {
        if run_command("redku-cursor-material-recolor", &[]).is_ok() {
            let client = redku_wm::Client::open();
            let _ = client.act(redku_wm_protocol::ACTION_CURSOR_REASSERT, &[]);
        }
    });
    if let Some(tones) = &tones {
        if let Err(e) =
            write_json_file(&matugen_tones_path(), &tones_to_value(&Some(tones.clone())))
        {
            eprintln!("matugen tones.json: {e}");
        }
    }
    matugen_render_templates(
        &matugen_shell_palette(&active_pal),
        &matugen_shell_palette(&dark_pal),
        &matugen_shell_palette(&light_pal),
        &mode,
        &read_matugen_knobs(),
    );
    matugen_reload(&mode, kde_emitter_signal());
    Ok(())
}

pub(crate) fn matugen_apply_static(name: &str) -> Result<(), String> {
    let pal = super::usertheme::lookup_theme_palette(name)
        .ok_or_else(|| format!("no palette for static theme {name:?}"))?;
    let shell = static_theme_palette(&pal);
    write_json_file(
        &matugen_colors_path(),
        &palette_to_value(&matugen_colors_json(&shell)),
    )
    .map_err(|e| format!("matugen colors.json (static): {e}"))?;
    refresh_folder_icons();
    let mode = static_palette_mode(&shell);
    let fixed = matugen_shell_palette(&shell);
    matugen_render_templates(&fixed, &fixed, &fixed, mode, &read_matugen_knobs());
    matugen_reload(mode, kde_emitter_signal());
    let _ = std::fs::remove_file(matugen_tones_path());
    Ok(())
}

/// matugenPreview: print {colors, tones} JSON for one image to stdout.
pub(crate) fn matugen_preview_print(img: &str) -> Result<(), String> {
    let mut still = img.to_string();
    if super::wallpaper::is_video(img) {
        let frame = live_frame(img);
        if frame.is_empty() {
            return Err(format!(
                "matugen-preview: could not sample a still from {img:?}"
            ));
        }
        still = frame;
    }
    let (active_pal, _, _, tones, _) = generate_palette_still(&still, img)?;
    let out = serde_json::json!({
        "colors": palette_to_value(&matugen_colors_json(&active_pal)),
        "tones": tones_to_value(&tones),
    });
    println!("{out}");
    Ok(())
}

// --- reload (gsettings / KDE / kitty) ------------------------------------------

static KDE_EMIT_TX: OnceLock<std::sync::mpsc::Sender<()>> = OnceLock::new();

/// The production KDE notifyChange emitter: a session-bus connection held by
/// a small dedicated thread (zbus async, tokio current-thread runtime),
/// mirroring Go's reuse of the tray's long-lived connection. Best-effort:
/// without a session bus it quietly never emits.
pub(crate) fn kde_emitter_signal() -> Option<&'static KdeEmitFn> {
    static EMIT: OnceLock<Arc<dyn Fn() + Send + Sync>> = OnceLock::new();
    let emitter = EMIT.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let _ = KDE_EMIT_TX.set(tx);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime.block_on(async move {
                let conn = match zbus::Connection::session().await {
                    Ok(c) => c,
                    Err(_) => return None::<()>,
                };
                while rx.recv().is_ok() {
                    let _ = conn
                        .emit_signal(
                            None::<&str>,
                            "/KGlobalSettings",
                            "org.kde.KGlobalSettings",
                            "notifyChange",
                            &(0i32, 0i32),
                        )
                        .await;
                }
                None
            });
            Some(())
        });
        Arc::new(move || {
            if let Some(tx) = KDE_EMIT_TX.get() {
                let _ = tx.send(());
            }
        }) as Arc<dyn Fn() + Send + Sync>
    });
    Some(emitter.as_ref())
}

pub(crate) fn matugen_reload(mode: &str, emitter: Option<&KdeEmitFn>) {
    let scheme = if mode == "light" {
        "prefer-light"
    } else {
        "prefer-dark"
    };
    let _ = run_command(
        "gsettings",
        &["set", "org.gnome.desktop.interface", "color-scheme", scheme],
    );
    apply_gnome_accent();
    apply_kde_colors(emitter);
    let gtk_name = resolve_gtk_theme(mode);
    if !gtk_name.is_empty() {
        matugen_nudge_gtk(&gtk_name);
    }
    let _ = run_command("pkill", &["-USR1", "-x", "kitty"]);
    nudge_palette();
}

fn nudge_palette() {
    std::thread::spawn(|| {
        let _ = super::ipc_call("shell", "theme", "reload", "");
    });
}

fn matugen_nudge_gtk(want: &str) {
    let mut placeholder = "Adwaita";
    if want == placeholder {
        placeholder = "Adwaita-dark";
    }
    let _ = run_command(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.interface",
            "gtk-theme",
            placeholder,
        ],
    );
    let _ = run_command(
        "gsettings",
        &["set", "org.gnome.desktop.interface", "gtk-theme", want],
    );
}

fn apply_gnome_accent() {
    if !gnome_accent_on() {
        return;
    }
    let bytes = match std::fs::read(matugen_colors_path()) {
        Ok(b) => b,
        Err(_) => return,
    };
    let v: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return,
    };
    let primary = v.get("primary").and_then(|x| x.as_str()).unwrap_or("");
    if let Some(name) = nearest_gnome_accent(primary) {
        let _ = run_command(
            "gsettings",
            &["set", "org.gnome.desktop.interface", "accent-color", &name],
        );
    }
}

pub(crate) fn palette_border_colors() -> Option<(String, String)> {
    let bytes = std::fs::read(matugen_colors_path()).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let color4 = v
        .get("color4")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let background = v
        .get("background")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if color4.is_empty() && background.is_empty() {
        return None;
    }
    Some((color4, background))
}

// KDE colours merge (matugen.go applyKdeColors).

pub(crate) fn kdeglobals_path() -> PathBuf {
    matugen_config_home().join("kdeglobals")
}

pub(crate) fn matugen_kde_colors_path() -> PathBuf {
    matugen_cache_home()
        .join("redku")
        .join("kdeglobals-colors.conf")
}

fn kde_owned_group(name: &str) -> bool {
    name.starts_with("Colors:") || name.starts_with("ColorEffects:") || name == "WM"
}

#[derive(Debug, Clone)]
struct IniGroup {
    name: String,
    rows: Vec<(String, String)>,
}

fn parse_ini_groups(s: &str) -> Vec<IniGroup> {
    let mut groups: Vec<IniGroup> = Vec::new();
    for line in s.split('\n') {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            groups.push(IniGroup {
                name: t[1..t.len() - 1].to_string(),
                rows: Vec::new(),
            });
        } else if let Some(cur) = groups.last_mut() {
            if let Some((k, v)) = t.split_once('=') {
                cur.rows.push((k.to_string(), v.to_string()));
            }
        }
    }
    groups
}

fn render_ini_group(g: &IniGroup) -> String {
    let mut out = format!("[{}]\n", g.name);
    for (k, v) in &g.rows {
        out.push_str(&format!("{k}={v}\n"));
    }
    out
}

pub(crate) fn apply_kde_colors(emitter: Option<&KdeEmitFn>) {
    let rendered = match std::fs::read(matugen_kde_colors_path()) {
        Ok(b) => b,
        Err(_) => return,
    };
    let existing = match std::fs::read(kdeglobals_path()) {
        Ok(b) => String::from_utf8_lossy(&b).to_string(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return,
    };
    let mut out: Vec<String> = Vec::new();
    for mut group in parse_ini_groups(&existing) {
        if kde_owned_group(&group.name) {
            continue;
        }
        if group.name == "General" {
            group
                .rows
                .retain(|(k, v)| !(k == "ColorScheme" && v == "Redku"));
        }
        out.push(render_ini_group(&group));
    }
    for group in parse_ini_groups(&String::from_utf8_lossy(&rendered)) {
        out.push(render_ini_group(&group));
    }
    let target = kdeglobals_path();
    let tmp = {
        let mut s = target.as_os_str().to_os_string();
        s.push(".tmp");
        PathBuf::from(s)
    };
    if std::fs::write(&tmp, out.join("\n")).is_err() {
        return;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if let Some(emit) = emitter {
        emit();
    }
}

// --- GNOME accent (OKLab hue match) --------------------------------------------

const GNOME_NAMED_ACCENTS: &[(&str, &str)] = &[
    ("blue", "#3584e4"),
    ("teal", "#2190a4"),
    ("green", "#3a944a"),
    ("yellow", "#c88800"),
    ("orange", "#ed5b00"),
    ("red", "#e62d42"),
    ("pink", "#d56199"),
    ("purple", "#9141ac"),
    ("slate", "#6f8396"),
];

const GNOME_ACCENT_NEUTRAL_CHROMA: f64 = 0.03;

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn oklab(hex: &str) -> Option<(f64, f64, f64)> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() != 6 {
        return None;
    }
    let v = i64::from_str_radix(h, 16).ok()?;
    let lr = srgb_to_linear(((v >> 16) & 0xff) as f64 / 255.0);
    let lg = srgb_to_linear(((v >> 8) & 0xff) as f64 / 255.0);
    let lb = srgb_to_linear((v & 0xff) as f64 / 255.0);
    let lms0 = 0.4122214708 * lr + 0.5363325363 * lg + 0.0514459929 * lb;
    let lms1 = 0.2119034982 * lr + 0.6806995451 * lg + 0.1073969566 * lb;
    let lms2 = 0.0883024619 * lr + 0.2817188376 * lg + 0.6299787005 * lb;
    let c0 = lms0.cbrt();
    let c1 = lms1.cbrt();
    let c2 = lms2.cbrt();
    let l = 0.2104542553 * c0 + 0.7936177850 * c1 - 0.0040720468 * c2;
    let a = 1.9779984951 * c0 - 2.4285922050 * c1 + 0.4505937099 * c2;
    let b = 0.0259040371 * c0 + 0.7827717662 * c1 - 0.8086757660 * c2;
    Some((l, a, b))
}

fn hue_distance(a: f64, b: f64) -> f64 {
    let mut d = (a - b).abs();
    if d > std::f64::consts::PI {
        d = 2.0 * std::f64::consts::PI - d;
    }
    d
}

pub(crate) fn nearest_gnome_accent(hex: &str) -> Option<String> {
    let (_, pa, pb) = oklab(hex)?;
    if pa.hypot(pb) < GNOME_ACCENT_NEUTRAL_CHROMA {
        return Some("slate".to_string());
    }
    let phue = pb.atan2(pa);
    let mut best = "";
    let mut best_dist = f64::MAX;
    for (name, acc_hex) in GNOME_NAMED_ACCENTS {
        let (_, aa, ab) = oklab(acc_hex)?;
        let d = hue_distance(phue, ab.atan2(aa));
        if d < best_dist {
            best_dist = d;
            best = name;
        }
    }
    Some(best.to_string())
}

// --- frame signatures + fonts ----------------------------------------------------

fn go_float(f: f64) -> String {
    // strconv.FormatFloat(f, 'f', -1, 64): shortest decimal, no exponent
    // for the font sizes in play. Rust's Display matches for these values.
    format!("{f}")
}

/// Both frame signatures from one parse (was: two full parses per
/// frame). Both signatures from the single parse.
pub(crate) fn frame_sigs(frame: &[u8]) -> (String, String) {
    let v: serde_json::Value = serde_json::from_slice(frame).unwrap_or(serde_json::Value::Null);
    let theme = v
        .get("theme")
        .and_then(|t| t.get("theme"))
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let family = v.get("fontFamily").and_then(|x| x.as_str()).unwrap_or("");
    let terminal = v
        .get("terminalFontFamily")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let size = v.get("fontSize").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let font = format!("{family}\u{1f}{terminal}\u{1f}{}", go_float(size));
    (theme, font)
}

fn font_choice(frame: &[u8]) -> (String, String, i64) {
    let v: serde_json::Value = serde_json::from_slice(frame).unwrap_or(serde_json::Value::Null);
    let mut family = v
        .get("fontFamily")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if family.is_empty() {
        family = "Space Grotesk".to_string();
    }
    let mut mono = v
        .get("terminalFontFamily")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if mono.is_empty() {
        mono = "JetBrainsMono Nerd Font".to_string();
    }
    let mut size = v.get("fontSize").and_then(|x| x.as_f64()).unwrap_or(0.0) as i64;
    if size <= 0 {
        size = 11;
    }
    (family, mono, size)
}

pub(crate) fn apply_font(frame: &[u8]) {
    let (family, mono, size) = font_choice(frame);
    let _ = run_command(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.interface",
            "font-name",
            &format!("{family} {size}"),
        ],
    );
    let _ = run_command(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.interface",
            "document-font-name",
            &format!("{family} {size}"),
        ],
    );
    let _ = run_command(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.interface",
            "monospace-font-name",
            &format!("{mono} {size}"),
        ],
    );
    write_qt6ct_font(&family, size);
    write_kitty_font(&mono, size);
    let _ = run_command("pkill", &["-USR1", "-x", "kitty"]);
}

fn write_qt6ct_font(family: &str, size: i64) {
    let path = matugen_config_home().join("qt6ct").join("qt6ct.conf");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return,
    };
    let text = String::from_utf8_lossy(&bytes).to_string();
    let mut lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
    for line in lines.iter_mut() {
        if let Some(rest) = line.strip_prefix("general=") {
            let rest = rest.trim_matches('"');
            let parts: Vec<&str> = rest.splitn(3, ',').collect();
            if parts.len() < 3 {
                return;
            }
            *line = format!("general=\"{family},{size},{}\"", parts[2]);
            let _ = std::fs::write(&path, lines.join("\n"));
            return;
        }
    }
}

fn write_kitty_font(mono: &str, size: i64) {
    let dir = matugen_config_home().join("kitty");
    if !dir.is_dir() {
        return;
    }
    let body = format!("font_family {mono}\nfont_size {size}\n");
    let _ = std::fs::write(dir.join("current-font.conf"), body);
}

pub(crate) fn find_hub_bin() -> String {
    if let Some(p) = look_path("redku-hub") {
        return p.to_string_lossy().to_string();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    for cand in [
        PathBuf::from(&home)
            .join(".local")
            .join("bin")
            .join("redku-hub"),
        PathBuf::from("/usr/local/bin/redku-hub"),
        PathBuf::from("/usr/bin/redku-hub"),
    ] {
        if cand.is_file() {
            return cand.to_string_lossy().to_string();
        }
    }
    "redku-hub".to_string()
}

// __TESTS_APPEND_POINT__
