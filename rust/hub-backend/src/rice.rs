//! Rice: a named, versioned look document for the whole desktop. Mirrors
//! `rice.go` (+ `rice_capture.go` as the `rice_capture` submodule and the
//! fastfetch readout model as the `fastfetch` submodule).
//!
//! Capture and apply are uniform per-store map overlays gated by a per-store
//! key allowlist/denylist: a capture pulls only look-defining keys, an apply
//! sets only those keys and leaves everything else (keybinds, input, machine
//! state) alone unless a behavior layer is opted into.
//!
//! Shared store/theme/cursor helpers are re-exported from their canonical
//! homes (`crate::desktop`, `crate::schemes`) so sibling modules that
//! imported them from `crate::rice` keep working.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[path = "fastfetch.rs"]
pub mod fastfetch;
#[path = "rice_capture.rs"]
pub mod rice_capture;

pub use fastfetch::fastfetch_config_path;

pub use crate::desktop::schemes::{
    load_theme_state, read_palette, save_theme_state, select_shell_theme, theme_apps_on,
    write_palette, ThemeState,
};
pub use crate::desktop::{
    apply_desktop, atomic_write_bytes, brand_store_path, desktop_store_path, overlay_hypr_sections,
    print_json, read_hypr_sections, reload_desktop, ryoku_config_dir, set_hypr_sections,
    shell_store_path, static_theme_active, wm_split,
};

/// Applies a rice look's theme object onto the loaded theme state.
impl ThemeState {
    fn overlay(&mut self, value: &Value) {
        let Some(map) = value.as_object() else {
            return;
        };
        if let Some(flag) = map.get("followWallpaper").and_then(Value::as_bool) {
            self.follow_wallpaper = flag;
        }
        if let Some(scheme) = map.get("scheme").and_then(Value::as_str) {
            self.scheme = scheme.to_string();
        }
        if let Some(on) = map.get("themeApps").and_then(Value::as_bool) {
            self.theme_apps = Some(on);
        }
        if let Some(theme) = map.get("gtkTheme").and_then(Value::as_str) {
            self.gtk_theme = theme.to_string();
        }
        if let Some(on) = map.get("gnomeAccent").and_then(Value::as_bool) {
            self.gnome_accent = Some(on);
        }
    }
}

const RICE_SCHEMA: i64 = 1;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RiceColor {
    #[serde(default)]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub palette: String,
    #[serde(rename = "themeApps", default, skip_serializing_if = "Option::is_none")]
    pub theme_apps: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RiceAssets {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub wallpaper: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hero: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cursor: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fonts: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fastfetch: String,
    #[serde(
        rename = "fastfetchStyle",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub fastfetch_style: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lock: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Rice {
    #[serde(default)]
    pub schema: i64,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub blurb: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(
        rename = "createdWith",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub created_with: String,
    #[serde(default)]
    pub color: RiceColor,
    #[serde(default)]
    pub assets: RiceAssets,
    #[serde(default)]
    pub look: BTreeMap<String, Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<BTreeMap<String, Value>>,
}

// --- shared store helpers ----------------------------------------------------

pub fn read_map(path: &Path) -> Map<String, Value> {
    crate::desktop::read_json_map(path)
}

pub fn write_map_json(path: &Path, map: &Map<String, Value>, mode: u32) -> Result<(), String> {
    crate::desktop::atomic_write_json(path, &Value::Object(map.clone()), mode)
}

pub fn child_map_mut<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let entry = map
        .entry(key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !matches!(entry, Value::Object(_)) {
        *entry = Value::Object(Map::new());
    }
    match entry {
        Value::Object(child) => child,
        _ => unreachable!(),
    }
}

/// Deep merge: maps recurse, everything else replaces. Neither input mutates.
pub fn json_merge(base: &Map<String, Value>, over: &Map<String, Value>) -> Map<String, Value> {
    let mut out = base.clone();
    for (key, value) in over {
        match (out.get(key), value) {
            (Some(Value::Object(current)), Value::Object(incoming)) => {
                let merged = json_merge(current, incoming);
                out.insert(key.clone(), Value::Object(merged));
            }
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

pub fn is_file(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    std::fs::metadata(path)
        .map(|meta| !meta.is_dir())
        .unwrap_or(false)
}

pub fn copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    let body = std::fs::read(src).map_err(|err| err.to_string())?;
    atomic_write_bytes(dst, &body, 0o644)
}

// --- paths -------------------------------------------------------------------

pub fn rices_dir() -> PathBuf {
    ryoku_config_dir().join("rices")
}

fn system_rices_dir() -> PathBuf {
    match std::env::var("REDKU_SYSTEM_RICES_DIR") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from("/usr/share/redku/rices"),
    }
}

fn launcher_store_path() -> PathBuf {
    ryoku_config_dir().join("launcher.json")
}

fn plugins_store_path() -> PathBuf {
    ryoku_config_dir().join("plugins.json")
}

fn matugen_store_path() -> PathBuf {
    ryoku_config_dir().join("matugen.json")
}

fn theme_state_path() -> PathBuf {
    ryoku_config_dir().join("theme.json")
}

fn profile_config_path() -> PathBuf {
    ryoku_config_dir().join("profile.json")
}

fn profile_hero_dir() -> PathBuf {
    ryoku_config_dir().join("profile")
}

pub fn rice_path(slug: &str) -> PathBuf {
    rices_dir().join(slug).join("rice.json")
}

fn cache_home() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".cache"),
    }
}

fn ryoku_cache_dir() -> PathBuf {
    cache_home().join("redku")
}

fn state_home() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".local/state"),
    }
}

fn wallpaper_dir() -> PathBuf {
    Path::new(&std::env::var("HOME").unwrap_or_default()).join("Pictures/Wallpapers")
}

fn live_wall_dir() -> PathBuf {
    Path::new(&std::env::var("HOME").unwrap_or_default()).join("Pictures/livewalls")
}

fn kitty_theme_path() -> PathBuf {
    crate::paths::config_home().join("kitty/current-theme.conf")
}

fn hypr_config_dir() -> PathBuf {
    crate::paths::config_home().join("hypr")
}

// --- layer tables --------------------------------------------------------------

const RICE_WINDOW_LOOK: &[&str] = &[
    "appearance",
    "cursor",
    "anim",
    "plugins",
    "dwindle",
    "master",
    "windows",
    "frame",
    "borderGradient",
    "gradientFrom",
    "gradientTo",
    "gradientAngle",
    "gradientRelativeTo",
    "urgentColor",
    "backgroundColor",
    "backdropColor",
    "workspaceShadow",
    "workspaceShadowSoftness",
    "workspaceShadowSpread",
    "workspaceShadowOffsetY",
    "workspaceShadowColor",
    "tabIndicatorWidth",
    "tabIndicatorHideSingle",
    "overviewZoom",
    "animationSlowdown",
];
const RICE_HYPR_LAYERS: &[&str] = &[
    "input",
    "windowRules",
    "layerRules",
    "appOverrides",
    "keybinds",
    "autostart",
    "env",
    "apps",
];
const RICE_EXTRA_LAYERS: &[&str] = &["brand"];
const RICE_SHELL_OMIT: &[&str] = &[
    "weatherLocation",
    "weatherUnit",
    "formatLocale",
    "language",
    "general",
    "displays",
];
const RICE_LAUNCHER_OMIT: &[&str] = &["weatherUnit", "heroImage"];

const BACKUP_STORES: &[&str] = &[
    "desktop.json",
    "shell.json",
    "launcher.json",
    "theme.json",
    "brand.json",
    "profile.json",
    "plugins.json",
    "matugen.json",
];

fn pick(src: &Map<String, Value>, allow: Option<&[&str]>) -> Map<String, Value> {
    let mut out = Map::new();
    match allow {
        None => out.clone_from(src),
        Some(keys) => {
            for key in keys {
                if let Some(value) = src.get(*key) {
                    out.insert((*key).to_string(), value.clone());
                }
            }
        }
    }
    out
}

fn omit(src: &Map<String, Value>, deny: &[&str]) -> Map<String, Value> {
    let mut out = src.clone();
    for key in deny {
        out.remove(*key);
    }
    out
}

fn overlay_store(
    path: &Path,
    src: &Map<String, Value>,
    allow: Option<&[&str]>,
) -> Result<(), String> {
    let mut cur = read_map(path);
    match allow {
        None => {
            for (key, value) in src {
                cur.insert(key.clone(), value.clone());
            }
        }
        Some(keys) => {
            for key in keys {
                if let Some(value) = src.get(*key) {
                    cur.insert((*key).to_string(), value.clone());
                }
            }
        }
    }
    write_map_json(path, &cur, 0o644)
}

fn extract_store(path: &Path, allow: Option<&[&str]>) -> Map<String, Value> {
    pick(&read_map(path), allow)
}

fn apply_plugin_roster(path: &Path, src: &Map<String, Value>) -> Result<(), String> {
    let mut cur = read_map(path);
    for (id, entry) in cur.iter_mut() {
        if src.contains_key(id) {
            continue;
        }
        if let Value::Object(fields) = entry {
            fields.insert("enabled".to_string(), Value::Bool(false));
        }
    }
    for (id, entry) in src {
        cur.insert(id.clone(), entry.clone());
    }
    write_map_json(path, &cur, 0o644)
}

fn allowed(key: &str, allow: &[&str]) -> bool {
    allow.contains(&key)
}

fn is_empty_layer(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        _ => false,
    }
}

pub fn load_rice_from(dir: &Path) -> Result<Rice, String> {
    let body = std::fs::read(dir.join("rice.json")).map_err(|err| err.to_string())?;
    serde_json::from_slice(&body).map_err(|err| err.to_string())
}

fn load_rice(slug: &str) -> Result<(Rice, PathBuf), String> {
    let user_dir = rices_dir().join(slug);
    if user_dir.join("rice.json").exists() {
        return Ok((load_rice_from(&user_dir)?, user_dir));
    }
    let system_dir = system_rices_dir().join(slug);
    Ok((load_rice_from(&system_dir)?, system_dir))
}

fn save_rice(rice: &Rice) -> Result<(), String> {
    let value = serde_json::to_value(rice).map_err(|err| err.to_string())?;
    crate::desktop::atomic_write_json(&rice_path(&rice.slug), &value, 0o644)
}

fn rices_in(dir: &Path) -> BTreeMap<String, Rice> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if let Ok(rice) = load_rice_from(&entry.path()) {
            out.insert(rice.slug.clone(), rice);
        }
    }
    out
}

fn list_rices() -> Vec<Rice> {
    let mut by_slug = rices_in(&system_rices_dir());
    for (slug, rice) in rices_in(&rices_dir()) {
        by_slug.insert(slug, rice);
    }
    by_slug.into_values().collect()
}

pub fn slugify(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn current_user() -> String {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return String::new();
    };
    let uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("");
    if uid.is_empty() {
        return String::new();
    }
    let Ok(passwd) = std::fs::read_to_string("/etc/passwd") else {
        return String::new();
    };
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 3 && fields[2] == uid {
            return fields[0].to_string();
        }
    }
    String::new()
}

fn ryoku_version() -> String {
    let Ok(output) = std::process::Command::new("redku").arg("version").output() else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    text.strip_prefix('v')
        .map(|s| s.to_string())
        .unwrap_or(text)
}

fn files_identical(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(ai), Ok(bi)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !ai.is_file() || !bi.is_file() || ai.len() != bi.len() {
        return false;
    }
    if ai.dev() == bi.dev() && ai.ino() == bi.ino() {
        return true;
    }
    match (
        crate::reloadcover::file_sha256_hex(a),
        crate::reloadcover::file_sha256_hex(b),
    ) {
        (Some(ah), Some(bh)) => ah == bh,
        _ => false,
    }
}

fn recorded_wallpaper() -> String {
    match std::fs::read_to_string(state_home().join("redku-wallpaper")) {
        Ok(body) => body.trim().to_string(),
        Err(_) => String::new(),
    }
}

fn launcher_hero() -> String {
    read_map(&launcher_store_path())
        .get("heroImage")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

pub fn is_video_path(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp4" | "webm" | "mkv" | "mov")
}

fn preview_frame_offset(video: &Path) -> String {
    if let Ok(body) = std::fs::read(state_home().join("redku-ryowalls.json")) {
        if let Ok(value) = serde_json::from_slice::<Value>(&body) {
            let image = value.get("image").and_then(|v| v.as_str()).unwrap_or("");
            let frame = value.get("frame").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if image == video.to_string_lossy() && frame > 0.0 {
                return format!("{frame:.2}");
            }
        }
    }
    "1".to_string()
}

fn write_rice_preview(dir: &Path, wall: &Path) {
    let out = dir.join("preview.png");
    let ffmpeg_ok = |args: &[String]| -> bool {
        std::process::Command::new("ffmpeg")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    };
    if is_video_path(&wall.to_string_lossy()) {
        let _ = ffmpeg_ok(&[
            "-y".into(),
            "-ss".into(),
            preview_frame_offset(wall),
            "-i".into(),
            wall.display().to_string(),
            "-frames:v".into(),
            "1".into(),
            "-vf".into(),
            "scale=1280:-2".into(),
            out.display().to_string(),
        ]);
        return;
    }
    if !ffmpeg_ok(&[
        "-y".into(),
        "-i".into(),
        wall.display().to_string(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        "scale=1280:-2".into(),
        out.display().to_string(),
    ]) {
        let _ = copy_file(wall, &out);
    }
}

fn valid_asset_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains('/') && !name.contains('\\')
}

fn rehydrate_rice_asset(rice_dir: &Path, slug: &str, reference: &str) -> Option<PathBuf> {
    let name = reference.strip_prefix("rice://")?;
    let src = rice_dir.join(name);
    if valid_asset_name(name) && is_file(&src) {
        let dst = ryoku_config_dir().join("rice-assets").join(slug).join(name);
        if copy_file(&src, &dst).is_ok() {
            return Some(dst);
        }
    }
    None
}

fn rehydrate_brand_assets(rice_dir: &Path, slug: &str, brand: &mut Map<String, Value>) {
    let mark = brand
        .get("markImage")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if mark.starts_with("rice://") {
        match rehydrate_rice_asset(rice_dir, slug, &mark) {
            Some(dst) => {
                brand.insert(
                    "markImage".to_string(),
                    Value::String(dst.display().to_string()),
                );
            }
            None => {
                brand.remove("markImage");
            }
        }
    }
    let reload_cover = match brand.get("reloadCover") {
        Some(Value::Object(map)) => map.clone(),
        _ => return,
    };
    let src = reload_cover
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if src.starts_with("rice://") {
        match rehydrate_rice_asset(rice_dir, slug, &src) {
            Some(dst) => {
                let mut rc = reload_cover;
                rc.insert("path".to_string(), Value::String(dst.display().to_string()));
                brand.insert("reloadCover".to_string(), Value::Object(rc));
            }
            None => {
                brand.remove("reloadCover");
            }
        }
    } else if !src.is_empty() && !is_file(Path::new(&src)) {
        brand.remove("reloadCover");
    }
}

// --- desktop store plumbing (desktop.go slice rice needs) --------------------

#[cfg(test)]
pub(crate) fn write_desktop_store_for_test(flat_json: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(flat_json).map_err(|err| err.to_string())?;
    let mapvalue = value.as_object().cloned().unwrap_or_default();
    set_hypr_sections(&mapvalue)
}

// --- capture -------------------------------------------------------------------

pub fn capture_rice(name: &str, layers: &[String]) -> Result<Rice, String> {
    let slug = slugify(name);
    if slug.is_empty() {
        return Err("a rice needs a name".to_string());
    }
    let hypr = read_hypr_sections();
    let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    look.insert("hypr".to_string(), pick(&hypr, Some(RICE_WINDOW_LOOK)));
    look.insert(
        "shell".to_string(),
        omit(&read_map(&shell_store_path()), RICE_SHELL_OMIT),
    );
    look.insert(
        "launcher".to_string(),
        omit(&read_map(&launcher_store_path()), RICE_LAUNCHER_OMIT),
    );
    look.insert("theme".to_string(), read_map(&theme_state_path()));
    look.insert(
        "plugins".to_string(),
        extract_store(&plugins_store_path(), None),
    );
    look.insert(
        "matugen".to_string(),
        extract_store(&matugen_store_path(), None),
    );
    look.insert(
        "profile".to_string(),
        extract_store(&profile_config_path(), None),
    );
    let mut rice = Rice {
        schema: RICE_SCHEMA,
        slug: slug.clone(),
        name: name.trim().to_string(),
        author: current_user(),
        created_with: ryoku_version(),
        look,
        ..Rice::default()
    };

    let mut layer_names: Vec<String> = layers.to_vec();
    if layer_names.len() == 1 && layer_names[0] == "all" {
        layer_names = RICE_HYPR_LAYERS
            .iter()
            .chain(RICE_EXTRA_LAYERS.iter())
            .map(|s| s.to_string())
            .collect();
    }
    if !layer_names.is_empty() {
        let mut captured: BTreeMap<String, Value> = BTreeMap::new();
        for layer in &layer_names {
            if allowed(layer, RICE_HYPR_LAYERS) {
                let Some(value) = hypr.get(layer) else {
                    continue;
                };
                if is_empty_layer(value) {
                    continue;
                }
                captured.insert(layer.clone(), value.clone());
                continue;
            }
            if layer == "brand" {
                let brand = read_map(&brand_store_path());
                if !brand.is_empty() {
                    captured.insert("brand".to_string(), Value::Object(brand));
                }
            }
        }
        if !captured.is_empty() {
            rice.layers = Some(captured);
        }
    }

    if let Some(cursor) = hypr.get("cursor").and_then(|v| v.as_object()) {
        if let Some(theme) = cursor.get("theme").and_then(|v| v.as_str()) {
            rice.assets.cursor = theme.to_string();
        }
    }
    let theme_state = load_theme_state();
    if theme_state.follow_wallpaper {
        rice.color = RiceColor {
            mode: "wallpaper".to_string(),
            ..RiceColor::default()
        };
    } else {
        rice.color = RiceColor {
            mode: "fixed".to_string(),
            palette: "palette.json".to_string(),
            ..RiceColor::default()
        };
    }
    rice.color.theme_apps = Some(theme_apps_on(&theme_state));
    save_rice(&rice)?;
    let dir = rices_dir().join(&slug);

    let wallpaper = recorded_wallpaper();
    let wallpaper_path = Path::new(&wallpaper);
    if is_file(wallpaper_path) {
        let asset = format!(
            "wall{}",
            wallpaper_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default()
        );
        if copy_file(wallpaper_path, &dir.join(&asset)).is_ok() {
            rice.assets.wallpaper = asset;
        }
        write_rice_preview(&dir, wallpaper_path);
    } else if !wallpaper.is_empty() {
        eprintln!(
            "redku-hub: rice capture: wallpaper {wallpaper:?} is missing, so the rice carries no wall"
        );
    }

    let hero = launcher_hero();
    if is_file(Path::new(&hero)) {
        let asset = format!(
            "hero{}",
            Path::new(&hero)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default()
        );
        if copy_file(Path::new(&hero), &dir.join(&asset)).is_ok() {
            rice.assets.hero = asset;
        }
    }

    if rice.color.mode == "fixed"
        && copy_file(
            &ryoku_cache_dir().join("colors.json"),
            &dir.join("palette.json"),
        )
        .is_err()
    {
        rice.color.mode = "wallpaper".to_string();
        rice.color.palette = String::new();
    }

    // Profile hero: a custom bake travels as a bundled asset.
    if let Some(profile) = rice.look.get_mut("profile") {
        let hero_info = match profile.get("hero") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        let kind = hero_info
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let src = hero_info
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if kind == "custom" && !src.is_empty() {
            let base = Path::new(&src)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let candidate = profile_hero_dir().join(&base);
            if is_file(&candidate) {
                let asset = format!(
                    "profilehero{}",
                    candidate
                        .extension()
                        .map(|e| format!(".{}", e.to_string_lossy()))
                        .unwrap_or_default()
                );
                if copy_file(&candidate, &dir.join(&asset)).is_ok() {
                    let mut updated = hero_info;
                    updated.insert("source".to_string(), Value::String(asset));
                    profile.insert("hero".to_string(), Value::Object(updated));
                }
            }
        }
    }

    // Brand layer assets travel as rice:// references.
    if let Some(layers) = rice.layers.as_mut() {
        if let Some(Value::Object(mut brand)) = layers.get("brand").cloned() {
            let mut changed = false;
            let mark = brand
                .get("markImage")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !mark.is_empty() && is_file(Path::new(&mark)) {
                let asset = format!(
                    "brandmark{}",
                    Path::new(&mark)
                        .extension()
                        .map(|e| format!(".{}", e.to_string_lossy()))
                        .unwrap_or_default()
                );
                if copy_file(Path::new(&mark), &dir.join(&asset)).is_ok() {
                    brand.insert(
                        "markImage".to_string(),
                        Value::String(format!("rice://{asset}")),
                    );
                    changed = true;
                }
            }
            if let Some(Value::Object(mut cover)) = brand.get("reloadCover").cloned() {
                let cover_path = cover
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !cover_path.is_empty() && is_file(Path::new(&cover_path)) {
                    let asset = format!(
                        "reloadcover{}",
                        Path::new(&cover_path)
                            .extension()
                            .map(|e| format!(".{}", e.to_string_lossy()))
                            .unwrap_or_default()
                    );
                    if copy_file(Path::new(&cover_path), &dir.join(&asset)).is_ok() {
                        cover.insert("path".to_string(), Value::String(format!("rice://{asset}")));
                        brand.insert("reloadCover".to_string(), Value::Object(cover));
                        changed = true;
                    }
                }
            }
            if changed {
                layers.insert("brand".to_string(), Value::Object(brand));
            }
        }
    }

    if copy_file(&fastfetch_config_path(), &dir.join("fastfetch.jsonc")).is_ok() {
        rice.assets.fastfetch_style = "fastfetch.jsonc".to_string();
    }
    if let Ok(model) = fastfetch::load_fastfetch() {
        if model.logo.kind == "image" {
            let src = fastfetch::ff_expand_tilde(&model.logo.source);
            let base = Path::new(&src)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if base != "fastfetch-emblem.png" && is_file(Path::new(&src)) {
                let asset = format!(
                    "emblem{}",
                    Path::new(&src)
                        .extension()
                        .map(|e| format!(".{}", e.to_string_lossy()))
                        .unwrap_or_default()
                );
                if copy_file(Path::new(&src), &dir.join(&asset)).is_ok() {
                    rice.assets.fastfetch = asset;
                }
            }
        }
    }

    let lock_slug = crate::lock::read_lock_pref(&crate::lock::qylock_theme_pref());
    if !lock_slug.is_empty() {
        rice.assets.lock = lock_slug;
    }
    save_rice(&rice)?;
    Ok(rice)
}

// --- backup slots / restore ----------------------------------------------------

fn snapshot_stores(slot: &str) -> Result<(), String> {
    let dir = rices_dir().join(slot);
    for store in BACKUP_STORES {
        let src = ryoku_config_dir().join(store);
        if !is_file(&src) {
            continue;
        }
        copy_file(&src, &dir.join(store))?;
    }
    let wallpaper = recorded_wallpaper();
    if !wallpaper.is_empty() {
        let _ = atomic_write_bytes(&dir.join("wallpaper.path"), wallpaper.as_bytes(), 0o644);
    }
    if is_file(&fastfetch_config_path()) {
        let _ = copy_file(&fastfetch_config_path(), &dir.join("fastfetch.jsonc"));
    }
    let lock_slug = crate::lock::read_lock_pref(&crate::lock::qylock_theme_pref());
    if !lock_slug.is_empty() {
        let _ = atomic_write_bytes(&dir.join("lock.slug"), lock_slug.as_bytes(), 0o644);
    }
    Ok(())
}

fn ensure_baseline() {
    if !is_file(&rices_dir().join(".baseline/desktop.json")) {
        let _ = snapshot_stores(".baseline");
    }
}

pub type RiceRunner<'a> = dyn Fn(&str, &[&str]) -> Result<(), String> + 'a;

fn production_rice_run() -> Box<RiceRunner<'static>> {
    Box::new(|program: &str, args: &[&str]| {
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .map_err(|err| err.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{program} {}: {status}", args.join(" ")))
        }
    })
}

fn restore_rice_with(slot: &str, run: &RiceRunner, _reload: &dyn Fn()) -> Result<(), String> {
    let dir = rices_dir().join(slot);
    let mut restored = false;
    for store in BACKUP_STORES {
        let src = dir.join(store);
        if !is_file(&src) {
            continue;
        }
        copy_file(&src, &ryoku_config_dir().join(store))?;
        restored = true;
    }
    if !restored {
        return Err(format!("no backup to restore at {slot:?}"));
    }
    if let Ok(body) = std::fs::read_to_string(dir.join("wallpaper.path")) {
        let wallpaper = body.trim().to_string();
        if is_file(Path::new(&wallpaper)) {
            let _ = run("redku-shell", &["wallpaper", "set", &wallpaper]);
        }
    }
    let ff_backup = dir.join("fastfetch.jsonc");
    if is_file(&ff_backup) {
        let _ = copy_file(&ff_backup, &fastfetch_config_path());
    }
    if let Ok(body) = std::fs::read_to_string(dir.join("lock.slug")) {
        let slug = body.trim().to_string();
        if !slug.is_empty() {
            let _ = crate::lock::set_lock_skin_in(
                &crate::lock::qylock_themes_dir(),
                &crate::lock::qylock_theme_pref(),
                &slug,
            );
        }
    }
    let _ = apply_desktop();
    Ok(())
}

fn restore_rice(slot: &str) -> Result<(), String> {
    restore_rice_with(slot, &production_rice_run(), &reload_desktop)
}

// --- packaged copy refresh -----------------------------------------------------

const PACKAGED_RICE_RECORD: &str = ".packaged";
const LEGACY_PACKAGED_RICES: &[&str] = &[
    "9fa0c626c7a1a147fcbe8c6fa640e9ceabd40257bf3f25dc1897eeeece526d67",
    "9a0e99672665e358abff6b89cd951e566c16a7e34a2e31420ec5c6bc6c6a2fe5",
    "9bc76f34224282dfb2825b8c6976079a42c424a0a3a6fa2579bb152284dd736f",
    "68d1f892352aa27eeec3a2f7c84c5842f325a53eccba5477665ee1507df95b72",
    "c670376566d9d50e22bf314dec3aab5d84b6288962e3f251337c8995472fe8ca",
    "4ef679f9bf0ed220891492c56376714746c69d0dd78b4aeb7814cc2222ed5f73",
    "355ea2757cb1a69bb00f349bc8052cc867980a1298ec1d659ed1bb62af2ba9da",
    "6484cdcf55bf0ff80454412b49d01790b17b414dd89a3ad845e7400c58a6d430",
];

fn valid_rice_slug(slug: &str) -> bool {
    !slug.is_empty() && !slug.starts_with('.') && !slug.contains('/') && !slug.contains('\\')
}

fn ensure_user_rice(slug: &str) -> Result<(), String> {
    if !valid_rice_slug(slug) {
        return Err(format!("bad rice slug {slug:?}"));
    }
    let src = system_rices_dir().join(slug);
    if load_rice_from(&src).is_err() {
        return Ok(());
    }
    let packaged = std::fs::read(src.join("rice.json")).map_err(|err| err.to_string())?;
    let packaged_sum = crate::reloadcover::sha256_hex(&packaged);
    let dst = rices_dir().join(slug);
    if is_file(&rice_path(slug)) && !stale_packaged_copy(&dst, &packaged_sum) {
        return Ok(());
    }
    let entries = std::fs::read_dir(&src).map_err(|err| err.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir || name.starts_with('.') || name == "rice.json" {
            continue;
        }
        copy_file(&entry.path(), &dst.join(&name))
            .map_err(|err| format!("copy packaged rice asset {name}: {err}"))?;
    }
    copy_file(&src.join("rice.json"), &dst.join("rice.json"))
        .map_err(|err| format!("copy packaged rice manifest: {err}"))?;
    atomic_write_bytes(
        &dst.join(PACKAGED_RICE_RECORD),
        format!("{packaged_sum}\n").as_bytes(),
        0o644,
    )
}

fn stale_packaged_copy(dir: &Path, packaged_sum: &str) -> bool {
    let Ok(current) = std::fs::read(dir.join("rice.json")) else {
        return false;
    };
    let sum = crate::reloadcover::sha256_hex(&current);
    if sum == packaged_sum {
        return false;
    }
    if let Ok(recorded) = std::fs::read_to_string(dir.join(PACKAGED_RICE_RECORD)) {
        return recorded.trim() == sum;
    }
    LEGACY_PACKAGED_RICES.contains(&sum.as_str())
}

fn rice_window_sections(rice: &Rice, provider: &str) -> Map<String, Value> {
    let shared = rice.look.get("hypr").cloned().unwrap_or_default();
    if provider.is_empty() {
        return shared;
    }
    let specific = rice
        .look
        .get("wm")
        .and_then(|wm| wm.get(provider))
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    if specific.is_empty() {
        return shared;
    }
    json_merge(&shared, &specific)
}

fn extension_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default()
}

// --- apply --------------------------------------------------------------------

fn set_launcher_hero(abs: &Path) {
    let path = launcher_store_path();
    let mut map = read_map(&path);
    map.insert(
        "heroImage".to_string(),
        Value::String(abs.display().to_string()),
    );
    let _ = write_map_json(&path, &map, 0o644);
}

fn apply_rice_with(
    slug: &str,
    layers: &[String],
    run: &RiceRunner,
    _reload: &dyn Fn(),
) -> Result<(), String> {
    ensure_user_rice(slug)?;
    let (rice, dir) = load_rice(slug)?;
    let _ = snapshot_stores(".previous");
    ensure_baseline();

    let (provider, _) = wm_split();
    overlay_hypr_sections(
        &rice_window_sections(&rice, &provider),
        Some(RICE_WINDOW_LOOK),
    )
    .map_err(|err| format!("apply window look: {err}"))?;

    let mut layer_names: Vec<String> = layers.to_vec();
    if layer_names.len() == 1 && layer_names[0] == "all" {
        if let Some(captured) = &rice.layers {
            layer_names = captured.keys().cloned().collect();
        }
    }
    if !layer_names.is_empty() {
        if let Some(captured) = &rice.layers {
            let mut sections = Map::new();
            for layer in &layer_names {
                let Some(raw) = captured.get(layer) else {
                    continue;
                };
                if layer == "brand" {
                    if let Value::Object(mut brand) = raw.clone() {
                        if !brand.is_empty() {
                            rehydrate_brand_assets(&dir, &rice.slug, &mut brand);
                            overlay_store(&brand_store_path(), &brand, None)
                                .map_err(|err| format!("apply brand: {err}"))?;
                        }
                    }
                    continue;
                }
                let mut value = raw.clone();
                if layer == "input" {
                    if let Value::Object(incoming) = &value {
                        let current = read_hypr_sections()
                            .get("input")
                            .and_then(|v| v.as_object())
                            .cloned()
                            .unwrap_or_default();
                        value = Value::Object(json_merge(&current, incoming));
                    }
                }
                sections.insert(layer.clone(), value);
            }
            if !sections.is_empty() {
                set_hypr_sections(&sections)
                    .map_err(|err| format!("apply behavior layers: {err}"))?;
            }
        }
    }

    let empty = Map::new();
    let shell_look = rice.look.get("shell").unwrap_or(&empty);
    overlay_store(&shell_store_path(), shell_look, None)
        .map_err(|err| format!("apply shell look: {err}"))?;
    let launcher_look = rice.look.get("launcher").unwrap_or(&empty);
    overlay_store(&launcher_store_path(), launcher_look, None)
        .map_err(|err| format!("apply launcher look: {err}"))?;
    let plugins_look = rice.look.get("plugins").unwrap_or(&empty);
    apply_plugin_roster(&plugins_store_path(), plugins_look)
        .map_err(|err| format!("apply plugins look: {err}"))?;
    if let Some(matugen) = rice.look.get("matugen") {
        if !matugen.is_empty() {
            overlay_store(&matugen_store_path(), matugen, None)
                .map_err(|err| format!("apply matugen look: {err}"))?;
        }
    }

    let theme_apps_choice = rice.color.theme_apps;
    if !rice.assets.wallpaper.is_empty() {
        let dest_dir = if is_video_path(&rice.assets.wallpaper) {
            live_wall_dir()
        } else {
            wallpaper_dir()
        };
        let _ = std::fs::create_dir_all(&dest_dir);
        let dst = dest_dir.join(format!(
            "{}{}",
            rice.slug,
            extension_of(&rice.assets.wallpaper)
        ));
        let src = dir.join(&rice.assets.wallpaper);
        if (files_identical(&src, &dst) || copy_file(&src, &dst).is_ok())
            && !is_video_path(&rice.assets.wallpaper)
        {
            let _ = run(
                "redku-shell",
                &["wallpaper", "set", &dst.display().to_string()],
            );
        }
    }

    let rice_theme_state = |theme_apps: Option<bool>| -> ThemeState {
        let mut state = load_theme_state();
        if let Some(theme) = rice.look.get("theme") {
            if !theme.is_empty() {
                state.overlay(&Value::Object(theme.clone()));
            }
        }
        if let Some(on) = theme_apps {
            state.theme_apps = Some(on);
        }
        state
    };
    if rice.color.mode == "fixed" {
        if !static_theme_active() {
            select_shell_theme("Default");
        }
        let mut state = rice_theme_state(theme_apps_choice);
        state.follow_wallpaper = false;
        let theme_look_empty = rice
            .look
            .get("theme")
            .map(|theme| theme.is_empty())
            .unwrap_or(true);
        if theme_look_empty {
            state.scheme = String::new();
        }
        let _ = save_theme_state(&state);
        if let Some(palette) = read_palette(&dir.join(&rice.color.palette)) {
            write_palette(&palette);
        }
    } else {
        select_shell_theme("Wallpaper");
        let mut state = rice_theme_state(theme_apps_choice);
        state.follow_wallpaper = true;
        let _ = save_theme_state(&state);
    }

    if !rice.assets.hero.is_empty() {
        let dst = ryoku_config_dir().join(format!("rice-hero{}", extension_of(&rice.assets.hero)));
        if copy_file(&dir.join(&rice.assets.hero), &dst).is_ok() {
            set_launcher_hero(&dst);
        }
    }

    if !rice.assets.cursor.is_empty() {
        let store_path = desktop_store_path();
        let mut store = read_map(&store_path);
        let desktop = child_map_mut(&mut store, "desktop");
        let cursor = child_map_mut(desktop, "cursor");
        cursor.insert(
            "theme".to_string(),
            Value::String(rice.assets.cursor.clone()),
        );
        let _ = write_map_json(&store_path, &store, 0o644);
    }

    if !rice.assets.fastfetch_style.is_empty() {
        let _ = copy_file(
            &dir.join(&rice.assets.fastfetch_style),
            &fastfetch_config_path(),
        );
    }
    if !rice.assets.fastfetch.is_empty() {
        let _ = fastfetch::apply_fastfetch_emblem(&dir.join(&rice.assets.fastfetch));
    }
    if !rice.assets.lock.is_empty() {
        let _ = crate::lock::set_lock_skin_in(
            &crate::lock::qylock_themes_dir(),
            &crate::lock::qylock_theme_pref(),
            &rice.assets.lock,
        );
    }

    if let Some(profile) = rice.look.get("profile").cloned() {
        if !profile.is_empty() {
            let mut profile = profile;
            if let Some(Value::Object(mut hero)) = profile.get("hero").cloned() {
                let src = hero
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !src.is_empty() {
                    let hero_dir = profile_hero_dir();
                    let _ = std::fs::create_dir_all(&hero_dir);
                    let name = format!("rice-{}{}", rice.slug, extension_of(&src));
                    if copy_file(&dir.join(&src), &hero_dir.join(&name)).is_ok() {
                        hero.insert("source".to_string(), Value::String(name));
                        profile.insert("hero".to_string(), Value::Object(hero));
                    }
                }
            }
            overlay_store(&profile_config_path(), &profile, None)
                .map_err(|err| format!("apply profile: {err}"))?;
        }
    }

    let _ = apply_desktop();
    Ok(())
}

fn apply_rice(slug: &str, layers: &[String]) -> Result<(), String> {
    apply_rice_with(slug, layers, &production_rice_run(), &reload_desktop)
}

// --- active rice + compat -------------------------------------------------------

fn active_path() -> PathBuf {
    rices_dir().join(".active")
}

fn active_rice() -> String {
    std::fs::read_to_string(active_path())
        .map(|body| body.trim().to_string())
        .unwrap_or_default()
}

fn set_active_rice(slug: &str) {
    let _ = atomic_write_bytes(&active_path(), slug.as_bytes(), 0o644);
}

pub fn reapply_rice_emblem() -> Result<String, String> {
    let slug = active_rice();
    if slug.is_empty() {
        return Ok(String::new());
    }
    let Ok((rice, dir)) = load_rice(&slug) else {
        return Ok(String::new());
    };
    if rice.assets.fastfetch.is_empty() {
        return Ok(String::new());
    }
    if !fastfetch::fastfetch_on_shipped_emblem() {
        return Ok(String::new());
    }
    fastfetch::apply_fastfetch_emblem(&dir.join(&rice.assets.fastfetch))
}

fn is_false_flag(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Serialize)]
struct RiceListEntry {
    #[serde(flatten)]
    rice: Rice,
    compat: String,
    active: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    preview: String,
    #[serde(skip_serializing_if = "is_false_flag")]
    live: bool,
}

fn list_rice_entries() -> Vec<RiceListEntry> {
    let active = active_rice();
    let rices = list_rices();
    // Go probes the running version only to classify entries that exist.
    let running = if rices.is_empty() {
        String::new()
    } else {
        ryoku_version()
    };
    rices
        .into_iter()
        .map(|rice| {
            let live = is_video_path(&rice.assets.wallpaper);
            let (_loaded, dir) = load_rice(&rice.slug)
                .unwrap_or_else(|_| (rice.clone(), rices_dir().join(&rice.slug)));
            let preview_path = dir.join("preview.png");
            let preview = if is_file(&preview_path) {
                format!("file://{}", preview_path.display())
            } else if !rice.assets.wallpaper.is_empty()
                && !live
                && is_file(&dir.join(&rice.assets.wallpaper))
            {
                format!("file://{}", dir.join(&rice.assets.wallpaper).display())
            } else {
                String::new()
            };
            let is_active = rice.slug == active;
            RiceListEntry {
                compat: rice_compat(&rice.created_with, &running),
                rice,
                active: is_active,
                preview,
                live,
            }
        })
        .collect()
}

fn set_rice_wallpaper(slug: &str, src: &Path) -> Result<(), String> {
    if !valid_rice_slug(slug) {
        return Err(format!("bad rice slug {slug:?}"));
    }
    if !is_file(src) {
        return Err(format!("no such file: {}", src.display()));
    }
    let (mut rice, dir) = load_rice(slug)?;
    let asset = format!("wall{}", extension_of(&src.display().to_string()));
    copy_file(src, &dir.join(&asset))?;
    if !rice.assets.wallpaper.is_empty() && rice.assets.wallpaper != asset {
        let _ = std::fs::remove_file(dir.join(&rice.assets.wallpaper));
    }
    rice.assets.wallpaper = asset;
    write_rice_preview(&dir, src);
    save_rice(&rice)
}

// --- files / export --------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
struct RiceTouch {
    path: String,
    kind: String,
    icon: String,
    label: String,
    provided: bool,
}

fn home_rel(path: &Path) -> String {
    let text = path.display().to_string();
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() && text.starts_with(&home) {
        return format!("~{}", &text[home.len()..]);
    }
    text
}

fn touch(path: &Path, kind: &str, icon: &str, label: &str, provided: bool) -> RiceTouch {
    RiceTouch {
        path: home_rel(path),
        kind: kind.to_string(),
        icon: icon.to_string(),
        label: label.to_string(),
        provided,
    }
}

fn rice_touches(rice: &Rice, dir: &Path) -> Vec<RiceTouch> {
    let cfg = ryoku_config_dir();
    let look_len = |store: &str| {
        rice.look
            .get(store)
            .map(|map| !map.is_empty())
            .unwrap_or(false)
    };
    let mut touches = vec![
        touch(
            &cfg.join("hypr.json"),
            "config",
            "window",
            "Windows: decoration and motion",
            look_len("hypr"),
        ),
        touch(
            &cfg.join("shell.json"),
            "config",
            "widgets",
            "Shell: every bar style and its widgets",
            look_len("shell"),
        ),
        touch(
            &cfg.join("theme.json"),
            "config",
            "palette",
            "Colours: palette master",
            !rice.color.mode.is_empty() || look_len("theme"),
        ),
        touch(
            &cfg.join("launcher.json"),
            "config",
            "rocket",
            "Launcher: hero and card",
            look_len("launcher") || !rice.assets.hero.is_empty(),
        ),
        touch(
            &cfg.join("plugins.json"),
            "config",
            "widgets",
            "Bar plugins: placement and settings",
            true,
        ),
        touch(
            &cfg.join("matugen.json"),
            "config",
            "palette",
            "Palette engine: scheme and apps",
            look_len("matugen"),
        ),
        touch(
            &cfg.join("profile.json"),
            "config",
            "image",
            "Profile plate: hero decor",
            look_len("profile"),
        ),
        touch(
            &hypr_config_dir().join("settings.lua"),
            "output",
            "refresh",
            "Hyprland settings (regenerated)",
            true,
        ),
    ];
    if rice.color.mode == "fixed" {
        touches.push(touch(
            &ryoku_cache_dir().join("colors.json"),
            "output",
            "refresh",
            "Colour palette (redku cache)",
            true,
        ));
        touches.push(touch(
            &kitty_theme_path(),
            "output",
            "terminal",
            "kitty colours",
            true,
        ));
    }
    if rice.color.theme_apps.unwrap_or(true) {
        touches.push(touch(
            &crate::paths::config_home().join("gtk-3.0/gtk.css"),
            "output",
            "widgets",
            "GTK / GUI apps (Files, editors)",
            true,
        ));
    }
    if !rice.assets.wallpaper.is_empty() {
        let label = if is_video_path(&rice.assets.wallpaper) {
            "Desktop wallpaper (live video)"
        } else {
            "Desktop wallpaper"
        };
        touches.push(touch(
            &dir.join(&rice.assets.wallpaper),
            "asset",
            "wallpaper",
            label,
            true,
        ));
    }
    if !rice.assets.hero.is_empty() {
        touches.push(touch(
            &dir.join(&rice.assets.hero),
            "asset",
            "image",
            "Launcher hero",
            true,
        ));
    }
    if !rice.color.palette.is_empty() {
        let provided = is_file(&dir.join(&rice.color.palette));
        touches.push(touch(
            &dir.join(&rice.color.palette),
            "asset",
            "palette",
            "Fixed 16-colour palette",
            provided,
        ));
    }
    if !rice.assets.cursor.is_empty() {
        touches.push(RiceTouch {
            path: rice.assets.cursor.clone(),
            kind: "asset".to_string(),
            icon: "mouse".to_string(),
            label: "Cursor theme".to_string(),
            provided: true,
        });
    }
    let layer_rows: [(&str, &str, &str); 8] = [
        ("keybinds", "keyboard", "Keybinds"),
        ("input", "mouse", "Input (pointer, keyboard)"),
        ("windowRules", "window", "Window rules"),
        ("layerRules", "widgets", "Layer rules"),
        ("appOverrides", "window", "Per-app overrides"),
        ("autostart", "rocket", "Autostart"),
        ("env", "variable", "Environment"),
        ("brand", "image", "Brand mark and name"),
    ];
    for (key, icon, label) in layer_rows {
        let present = rice
            .layers
            .as_ref()
            .map(|layers| layers.contains_key(key))
            .unwrap_or(false);
        if present {
            let store = if key == "brand" {
                "brand.json"
            } else {
                "hypr.json"
            };
            touches.push(touch(&cfg.join(store), "config", icon, label, true));
        }
    }
    touches
}

fn rice_files(slug: &str, out: &mut dyn std::io::Write) -> Result<(), String> {
    let (rice, dir) = load_rice(slug)?;
    let config = String::from_utf8_lossy(&crate::desktop::must_json(
        &serde_json::to_value(&rice).map_err(|err| err.to_string())?,
    ))
    .into_owned();
    print_json(
        out,
        &serde_json::json!({
            "touches": rice_touches(&rice, &dir),
            "config": config,
        }),
    )
}

pub fn expand_user_dest(dest: &str) -> PathBuf {
    let trimmed = dest.trim();
    let trimmed = trimmed.strip_prefix("file://").unwrap_or(trimmed);
    let home = std::env::var("HOME").unwrap_or_default();
    if trimmed.is_empty() || trimmed == "~" {
        return Path::new(&home).join("Rices");
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return Path::new(&home).join(rest);
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    Path::new(&home).join(path)
}

fn export_rice(slug: &str, dest: &str) -> Result<PathBuf, String> {
    if !valid_rice_slug(slug) {
        return Err(format!("bad rice slug {slug:?}"));
    }
    let (rice, dir) = load_rice(slug)?;
    let dest = expand_user_dest(dest);
    std::fs::create_dir_all(&dest)
        .map_err(|err| format!("cannot use folder {}: {err}", dest.display()))?;
    let out = dest.join(slug);
    std::fs::create_dir_all(&out).map_err(|err| err.to_string())?;
    let entries = std::fs::read_dir(&dir).map_err(|err| err.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        copy_file(&entry.path(), &out.join(&name))?;
    }
    let cfg_dir = out.join("configs");
    std::fs::create_dir_all(&cfg_dir).map_err(|err| err.to_string())?;
    for (store, values) in &rice.look {
        if values.is_empty() {
            continue;
        }
        crate::desktop::atomic_write_json(
            &cfg_dir.join(format!("{store}.json")),
            &Value::Object(values.clone()),
            0o644,
        )?;
    }
    atomic_write_bytes(
        &out.join("README.txt"),
        export_readme(&rice).as_bytes(),
        0o644,
    )?;
    Ok(out)
}

fn export_readme(rice: &Rice) -> String {
    let name = if rice.name.is_empty() {
        rice.slug.as_str()
    } else {
        rice.name.as_str()
    };
    let mut out = format!("Redku rice: {name}\n");
    if !rice.author.is_empty() {
        out.push_str(&format!("By {}\n", rice.author));
    }
    if !rice.blurb.is_empty() {
        out.push_str(&format!("\n{}\n", rice.blurb));
    }
    out.push_str("\nContents\n");
    out.push_str("  rice.json    the manifest: the look values and asset names\n");
    out.push_str("  configs/     the same look broken out per config file, to read\n");
    if !rice.color.palette.is_empty() {
        out.push_str("  palette.json the fixed 16-colour palette\n");
    }
    if !rice.assets.wallpaper.is_empty() {
        let kind = if is_video_path(&rice.assets.wallpaper) {
            "the live desktop wallpaper (video)"
        } else {
            "the desktop wallpaper"
        };
        out.push_str(&format!("  {}   {}\n", rice.assets.wallpaper, kind));
    }
    if !rice.assets.hero.is_empty() {
        out.push_str(&format!(
            "  {}   the launcher hero image\n",
            rice.assets.hero
        ));
    }
    out.push_str(&format!(
        "\nDrop this folder into ~/.config/redku/rices/ and apply it with\n`redku-hub rice apply {}`.\n",
        rice.slug
    ));
    out
}

fn delete_rice(slug: &str) -> Result<(), String> {
    if !valid_rice_slug(slug) {
        return Err(format!("bad rice slug {slug:?}"));
    }
    if slug == active_rice() {
        set_active_rice("");
    }
    match std::fs::remove_dir_all(rices_dir().join(slug)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

fn save_rice_json(text: &str) -> Result<(), String> {
    let mut rice: Rice =
        serde_json::from_str(text).map_err(|err| format!("parse rice JSON: {err}"))?;
    if !valid_rice_slug(&rice.slug) {
        return Err("rice needs a valid slug".to_string());
    }
    if rice.schema == 0 {
        rice.schema = RICE_SCHEMA;
    }
    save_rice(&rice)
}

fn import_rice(src: &str) -> Result<Rice, String> {
    let src = expand_user_dest(src);
    let body = std::fs::read(src.join("rice.json"))
        .map_err(|_| format!("not a rice folder (no rice.json): {}", src.display()))?;
    let mut rice: Rice =
        serde_json::from_slice(&body).map_err(|err| format!("bad rice.json: {err}"))?;
    let mut slug = slugify(&rice.name);
    if slug.is_empty() {
        slug = slugify(&rice.slug);
    }
    if slug.is_empty() {
        return Err("rice.json names no rice".to_string());
    }
    let base = slug.clone();
    let mut counter = 2;
    while is_file(&rice_path(&slug)) {
        slug = format!("{base}-{counter}");
        counter += 1;
    }
    rice.slug = slug.clone();
    let entries = std::fs::read_dir(&src).map_err(|err| err.to_string())?;
    let dir = rices_dir().join(&slug);
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir || name == "rice.json" || name == "README.txt" || name.starts_with('.') {
            continue;
        }
        copy_file(&entry.path(), &dir.join(&name))?;
    }
    save_rice(&rice)?;
    Ok(rice)
}

fn fork_rice(slug: &str) -> Result<Rice, String> {
    let (mut rice, dir) = load_rice(slug)?;
    let mut new_slug = format!("{slug}-copy");
    let mut counter = 2;
    while is_file(&rice_path(&new_slug)) {
        new_slug = format!("{slug}-copy-{counter}");
        counter += 1;
    }
    let new_dir = rices_dir().join(&new_slug);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_dir || name == "rice.json" {
                continue;
            }
            let _ = copy_file(&entry.path(), &new_dir.join(&name));
        }
    }
    rice.slug = new_slug;
    rice.name = format!("{} copy", rice.name.trim());
    save_rice(&rice)?;
    Ok(rice)
}

fn preflight_data() -> Value {
    let hypr = read_hypr_sections();
    let mut layers: Vec<Value> = Vec::new();
    for layer in RICE_HYPR_LAYERS {
        if let Some(value) = hypr.get(*layer) {
            if !is_empty_layer(value) {
                layers.push(Value::String(layer.to_string()));
            }
        }
    }
    if !read_map(&brand_store_path()).is_empty() {
        layers.push(Value::String("brand".to_string()));
    }
    let wallpaper = recorded_wallpaper();
    let state = load_theme_state();
    serde_json::json!({
        "wallpaper": !wallpaper.is_empty() && is_file(Path::new(&wallpaper)),
        "live": is_video_path(&wallpaper),
        "plugins": !read_map(&plugins_store_path()).is_empty(),
        "matugen": !read_map(&matugen_store_path()).is_empty(),
        "profile": !read_map(&profile_config_path()).is_empty(),
        "fastfetch": is_file(&fastfetch_config_path()),
        "lock": !crate::lock::read_lock_pref(&crate::lock::qylock_theme_pref()).is_empty(),
        "layers": layers,
        "fixed": !state.follow_wallpaper,
        "themeApps": theme_apps_on(&state),
    })
}

// --- dispatch -------------------------------------------------------------------

pub fn run_rice(args: &[String], out: &mut dyn std::io::Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("rice needs list|preflight|capture|apply|restore|save|fork|delete|import|setwall|files|export|emblem".to_string());
    }
    match args[0].as_str() {
        "preflight" => print_json(out, &preflight_data()),
        "list" => {
            let entries = list_rice_entries();
            print_json(out, &serde_json::to_value(&entries).unwrap())
        }
        "capture" => rice_capture::run_rice_capture(&args[1..], out),
        "apply" => {
            if args.len() < 2 {
                return Err("rice apply needs a slug".to_string());
            }
            apply_rice(&args[1], &args[2..])?;
            set_active_rice(&args[1]);
            Ok(())
        }
        "emblem" => {
            let path = reapply_rice_emblem()?;
            if !path.is_empty() {
                out.write_all(format!("{path}\n").as_bytes())
                    .map_err(|err| err.to_string())?;
            }
            Ok(())
        }
        "restore" => {
            let slot = if args.len() >= 2 && args[1] == "previous" {
                ".previous"
            } else {
                ".baseline"
            };
            restore_rice(slot)?;
            set_active_rice("");
            Ok(())
        }
        "save" => {
            if args.len() < 2 {
                return Err("rice save needs a JSON argument".to_string());
            }
            save_rice_json(&args[1])
        }
        "fork" => {
            if args.len() < 2 {
                return Err("rice fork needs a slug".to_string());
            }
            let rice = fork_rice(&args[1])?;
            print_json(out, &serde_json::to_value(&rice).unwrap())
        }
        "delete" => {
            if args.len() < 2 {
                return Err("rice delete needs a slug".to_string());
            }
            delete_rice(&args[1])
        }
        "import" => {
            if args.len() < 2 {
                return Err("rice import needs a folder".to_string());
            }
            let rice = import_rice(&args[1])?;
            print_json(out, &serde_json::to_value(&rice).unwrap())
        }
        "setwall" => {
            if args.len() < 3 {
                return Err("rice setwall needs a slug and an image path".to_string());
            }
            set_rice_wallpaper(&args[1], Path::new(&args[2]))
        }
        "files" => {
            if args.len() < 2 {
                return Err("rice files needs a slug".to_string());
            }
            rice_files(&args[1], out)
        }
        "export" => {
            if args.len() < 3 {
                return Err("rice export needs a slug and a destination folder".to_string());
            }
            let exported = export_rice(&args[1], &args[2])?;
            print_json(
                out,
                &serde_json::json!({"path": exported.display().to_string()}),
            )
        }
        other => Err(format!("unknown rice subcommand: {other}")),
    }
}

pub fn rice_compat(created_with: &str, running: &str) -> String {
    let (cmaj, cmin, cok) = rice_major_minor(created_with);
    let (rmaj, rmin, rok) = rice_major_minor(running);
    if !cok || !rok {
        return "unknown".to_string();
    }
    if cmaj == rmaj && cmin == rmin {
        "ok".to_string()
    } else if cmaj < rmaj || (cmaj == rmaj && cmin < rmin) {
        "older".to_string()
    } else {
        "newer".to_string()
    }
}

fn rice_major_minor(version: &str) -> (i64, i64, bool) {
    let base = version.strip_prefix('v').unwrap_or(version);
    let base = base.split('-').next().unwrap_or(base);
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() < 2 {
        return (0, 0, false);
    }
    let (Ok(major), Ok(minor)) = (parts[0].parse::<i64>(), parts[1].parse::<i64>()) else {
        return (0, 0, false);
    };
    (major, minor, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct EnvSaved {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvSaved {
        fn set(pairs: &[(&'static str, &Path)]) -> EnvSaved {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvSaved { saved }
        }
    }

    impl Drop for EnvSaved {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn setup(label: &str) -> (crate::test_support::TempDir, EnvSaved) {
        let root = crate::test_support::TempDir::new(label);
        let env = EnvSaved::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_CACHE_HOME", &root.path().join("cache")),
            ("XDG_STATE_HOME", &root.path().join("state")),
            ("XDG_DATA_HOME", &root.path().join("data")),
        ]);
        (root, env)
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    type Calls = std::rc::Rc<RefCell<Vec<String>>>;

    fn seams() -> (Calls, Box<RiceRunner<'static>>, Box<dyn Fn() + 'static>) {
        let calls: Calls = std::rc::Rc::new(RefCell::new(Vec::new()));
        let run_calls = calls.clone();
        let run: Box<RiceRunner<'static>> = Box::new(move |program: &str, args: &[&str]| {
            run_calls
                .borrow_mut()
                .push(format!("{} {}", program, args.join(" ")));
            Ok(())
        });
        let reload_calls = calls.clone();
        let reload: Box<dyn Fn()> = Box::new(move || {
            reload_calls.borrow_mut().push("reload".to_string());
        });
        (calls, run, reload)
    }

    fn write_desktop(flat_json: &str) {
        write_desktop_store_for_test(flat_json).unwrap();
    }

    #[test]
    fn shell_capture_omits_personal_and_overlays_whole() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-shell-omit");
        let path = shell_store_path();
        write_file(
            &path,
            r#"{"barStyle":"noctalia","frameBars":{"style":"slate-frame"},"weatherLocation":"Oslo","fontScale":1.3}"#,
        );
        let look = omit(&read_map(&path), RICE_SHELL_OMIT);
        assert_eq!(look["barStyle"], "noctalia");
        assert!(look.get("fontScale").is_some());
        assert!(!look.contains_key("weatherLocation"));
        let recipient = root.path().join("recipient.json");
        write_file(
            &recipient,
            r#"{"barStyle":"caelestia","weatherLocation":"Berlin"}"#,
        );
        overlay_store(&recipient, &look, None).unwrap();
        let got = read_map(&recipient);
        assert_eq!(got["barStyle"], "noctalia");
        assert_eq!(got["frameBars"]["style"], "slate-frame");
        assert_eq!(got["weatherLocation"], "Berlin");
    }

    #[test]
    fn save_load_list_rice_skips_reserved_slots() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-save-load");
        let system = root.path().join("system-rices");
        std::fs::create_dir_all(&system).unwrap();
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", &system);
        let mut look = BTreeMap::new();
        let mut shell = Map::new();
        shell.insert(
            "frameBars".to_string(),
            serde_json::json!({"style": "ryoku-frame"}),
        );
        look.insert("shell".to_string(), shell);
        let rice = Rice {
            schema: RICE_SCHEMA,
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            created_with: "0.6.8".to_string(),
            color: RiceColor {
                mode: "wallpaper".to_string(),
                ..RiceColor::default()
            },
            look,
            ..Rice::default()
        };
        save_rice(&rice).unwrap();
        let (loaded, dir) = load_rice("demo").unwrap();
        assert_eq!(loaded.look["shell"]["frameBars"]["style"], "ryoku-frame");
        assert!(dir.ends_with("demo"));
        std::fs::create_dir_all(rices_dir().join(".baseline")).unwrap();
        let listed = list_rices();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "demo");
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    fn write_manifest(dir: &Path, rice: &Rice) {
        std::fs::create_dir_all(dir).unwrap();
        let value = serde_json::to_value(rice).unwrap();
        write_file(
            &dir.join("rice.json"),
            &String::from_utf8_lossy(&crate::desktop::must_json(&value)),
        );
    }

    #[test]
    fn system_rices_list_with_user_override() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-system-override");
        let system = root.path().join("system-rices");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", &system);
        let base = |slug: &str, name: &str| Rice {
            schema: RICE_SCHEMA,
            slug: slug.to_string(),
            name: name.to_string(),
            ..Rice::default()
        };
        write_manifest(&system.join("default"), &base("default", "Packaged"));
        write_manifest(
            &system.join("system-only"),
            &base("system-only", "System only"),
        );
        write_manifest(&rices_dir().join("default"), &base("default", "User"));
        let got = list_rices();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].slug, "default");
        assert_eq!(got[0].name, "User");
        assert_eq!(got[1].slug, "system-only");
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn applying_system_rice_copies_it_to_user_store() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-system-apply");
        let system = root.path().join("system-rices");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", &system);
        let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        look.insert("hypr".to_string(), Map::new());
        look.insert(
            "shell".to_string(),
            serde_json::json!({"barStyle": "qsbar"})
                .as_object()
                .unwrap()
                .clone(),
        );
        look.insert("launcher".to_string(), Map::new());
        let rice = Rice {
            schema: RICE_SCHEMA,
            slug: "default".to_string(),
            name: "Default".to_string(),
            color: RiceColor {
                mode: "wallpaper".to_string(),
                ..RiceColor::default()
            },
            assets: RiceAssets {
                fastfetch_style: "fastfetch.jsonc".to_string(),
                ..RiceAssets::default()
            },
            look,
            ..Rice::default()
        };
        let system_dir = system.join("default");
        write_manifest(&system_dir, &rice);
        write_file(&system_dir.join("fastfetch.jsonc"), r#"{"modules":[]}"#);
        let (calls, run, reload) = seams();
        apply_rice_with("default", &[], &run, &reload).unwrap();
        let user_dir = rices_dir().join("default");
        assert!(is_file(&user_dir.join("rice.json")));
        assert!(is_file(&user_dir.join("fastfetch.jsonc")));
        for call in calls.borrow().iter() {
            assert!(!call.contains("wallpaper set"), "{call}");
        }
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn input_layer_preserves_installer_keyboard() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-input-layer");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", root.path().join("empty-system"));
        write_desktop(
            r#"{"input":{"kbLayout":"gb","kbVariant":"intl","kbOptions":"caps:escape","naturalScroll":false}}"#,
        );
        let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        for store in ["hypr", "shell", "launcher"] {
            look.insert(store.to_string(), Map::new());
        }
        let mut layers = BTreeMap::new();
        layers.insert(
            "input".to_string(),
            serde_json::json!({"naturalScroll": true, "tapToClick": true}),
        );
        let rice = Rice {
            schema: RICE_SCHEMA,
            slug: "portable".to_string(),
            name: "Portable".to_string(),
            color: RiceColor {
                mode: "wallpaper".to_string(),
                ..RiceColor::default()
            },
            look,
            layers: Some(layers),
            ..Rice::default()
        };
        save_rice(&rice).unwrap();
        let (_calls, run, reload) = seams();
        apply_rice_with("portable", &["input".to_string()], &run, &reload).unwrap();
        let input = read_hypr_sections()["input"].clone();
        assert_eq!(input["kbLayout"], "gb");
        assert_eq!(input["kbVariant"], "intl");
        assert_eq!(input["kbOptions"], "caps:escape");
        assert_eq!(input["naturalScroll"], true);
        assert_eq!(input["tapToClick"], true);
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn window_sections_select_active_provider() {
        let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        look.insert(
            "hypr".to_string(),
            serde_json::json!({"appearance": {"rounding": 8}, "cursor": {"size": 24}})
                .as_object()
                .unwrap()
                .clone(),
        );
        look.insert(
            "wm".to_string(),
            serde_json::json!({
                "first": {"appearance": {"blurEnabled": false}, "anim": {"preset": "first"}},
                "second": {"appearance": {"blurEnabled": true}, "frame": "second"}
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let rice = Rice {
            look,
            ..Rice::default()
        };
        let first = rice_window_sections(&rice, "first");
        assert_eq!(first["appearance"]["rounding"], 8);
        assert_eq!(first["appearance"]["blurEnabled"], false);
        assert!(!first.contains_key("frame"));
        let second = rice_window_sections(&rice, "second");
        assert_eq!(second["frame"], "second");
        assert!(!second.contains_key("anim"));
        assert_eq!(second["cursor"]["size"], 24);

        let legacy_look: BTreeMap<String, Map<String, Value>> = BTreeMap::from([(
            "hypr".to_string(),
            serde_json::json!({"appearance": {"rounding": 8}, "anim": {"speed": 4}})
                .as_object()
                .unwrap()
                .clone(),
        )]);
        let legacy = Rice {
            look: legacy_look.clone(),
            ..Rice::default()
        };
        assert_eq!(
            rice_window_sections(&legacy, "anything"),
            legacy_look["hypr"]
        );
    }

    #[test]
    fn capture_skips_missing_wallpaper() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-missing-wall");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", root.path().join("empty"));
        write_file(
            &root.path().join("state/redku-wallpaper"),
            &format!("{}\n", root.path().join("walls/saved.png").display()),
        );
        write_file(&root.path().join("walls/saved.webp"), "WEBP");
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        let rice = capture_rice("Gone", &[]).unwrap();
        assert_eq!(rice.assets.wallpaper, "");
        assert!(!is_file(&rices_dir().join("gone/wall.webp")));
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn capture_pulls_whole_shell_look_and_layers() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-capture");
        write_desktop(
            r#"{"appearance":{"rounding":10},"cursor":{"theme":"Bibata-Modern-Ice","size":24},"input":{"sensitivity":0.2}}"#,
        );
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"ryoku-frame"},"weatherLocation":"Oslo","sidebarWidth":360}"#,
        );
        write_file(
            &launcher_store_path(),
            r#"{"heroStrength":0.5,"showWeather":true}"#,
        );
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        let rice = capture_rice("My Rice", &[]).unwrap();
        assert_eq!(rice.slug, "my-rice");
        assert!(rice.look["hypr"].contains_key("appearance"));
        assert!(!rice.look["hypr"].contains_key("input"));
        assert_eq!(rice.look["shell"]["frameBars"]["style"], "ryoku-frame");
        assert!(!rice.look["shell"].contains_key("weatherLocation"));
        assert!(rice.look["shell"].contains_key("sidebarWidth"));
        assert_eq!(rice.assets.cursor, "Bibata-Modern-Ice");
        assert_eq!(rice.color.mode, "wallpaper");
        assert!(rice.layers.is_none());
        let with_layer = capture_rice("With Layer", &["input".to_string()]).unwrap();
        assert!(with_layer.layers.as_ref().unwrap().contains_key("input"));
    }

    #[test]
    fn apply_merges_and_restore_reverts() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-apply-restore");
        let (_calls, run, reload) = seams();
        write_desktop(
            r#"{"appearance":{"rounding":2},"cursor":{"theme":"Bibata-Modern-Ice","size":24}}"#,
        );
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"slate-frame","rails":{"top":{"size":44}}},"weatherLocation":"Oslo","sidebarWidth":360}"#,
        );
        write_file(&launcher_store_path(), r#"{"heroStrength":0.6}"#);
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        write_file(
            &rices_dir().join("cool/palette.json"),
            r##"{"background":"#101010","color4":"#ff8800","foreground":"#eeeeee"}"##,
        );
        write_file(
            &rice_path("cool"),
            r#"{"schema":1,"slug":"cool","name":"Cool","color":{"mode":"fixed","palette":"palette.json"},"look":{"hypr":{"appearance":{"rounding":18}},"shell":{"frameBars":{"style":"ryoku-frame","rails":{"top":{"size":38}}}},"launcher":{}}}"#,
        );
        apply_rice_with("cool", &[], &run, &reload).unwrap();
        let shell = read_map(&shell_store_path());
        assert_eq!(shell["frameBars"]["style"], "ryoku-frame");
        assert_eq!(shell["sidebarWidth"], 360);
        assert_eq!(read_hypr_sections()["appearance"]["rounding"], 18);
        assert!(!load_theme_state().follow_wallpaper);
        assert!(crate::rice::is_file(
            &root.path().join("cache/redku/colors.json")
        ));
        // Reload happens inside apply_desktop via the provider act; the
        // injected reload callback is no longer invoked on apply.

        restore_rice_with(".baseline", &run, &reload).unwrap();
        let shell = read_map(&shell_store_path());
        assert_eq!(shell["frameBars"]["style"], "slate-frame");
        assert!(load_theme_state().follow_wallpaper);
    }

    #[test]
    fn theme_apps_round_trip() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-theme-apps");
        let (_calls, run, reload) = seams();
        assert!(theme_apps_on(&load_theme_state()));
        write_desktop(r#"{"appearance":{"rounding":2}}"#);
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"slate-frame"}}"#,
        );
        write_file(&launcher_store_path(), "{}");
        write_file(
            &theme_state_path(),
            r#"{"followWallpaper":true,"themeApps":false}"#,
        );
        let rice = capture_rice("Bare", &[]).unwrap();
        assert_eq!(rice.color.theme_apps, Some(false));
        write_file(
            &theme_state_path(),
            r#"{"followWallpaper":true,"themeApps":true}"#,
        );
        apply_rice_with("bare", &[], &run, &reload).unwrap();
        assert!(!theme_apps_on(&load_theme_state()));
        // An older rice without the key leaves the recipient's setting alone.
        write_file(
            &theme_state_path(),
            r#"{"followWallpaper":true,"themeApps":true}"#,
        );
        write_file(
            &rice_path("legacy"),
            r#"{"schema":1,"slug":"legacy","name":"Legacy","color":{"mode":"wallpaper"},"look":{"hypr":{},"shell":{},"launcher":{}}}"#,
        );
        apply_rice_with("legacy", &[], &run, &reload).unwrap();
        assert!(theme_apps_on(&load_theme_state()));
    }

    #[test]
    fn touches_and_export() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-touches");
        let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        look.insert(
            "hypr".to_string(),
            serde_json::json!({"rounding": 3})
                .as_object()
                .unwrap()
                .clone(),
        );
        look.insert(
            "shell".to_string(),
            serde_json::json!({"frameBars": {"style": "ryoku-frame"}})
                .as_object()
                .unwrap()
                .clone(),
        );
        let rice = Rice {
            schema: RICE_SCHEMA,
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            author: "Redku Team".to_string(),
            created_with: "0.6.8".to_string(),
            color: RiceColor {
                mode: "fixed".to_string(),
                palette: "palette.json".to_string(),
                ..RiceColor::default()
            },
            assets: RiceAssets {
                wallpaper: "wall.png".to_string(),
                ..RiceAssets::default()
            },
            look,
            ..Rice::default()
        };
        let dir = rices_dir().join("demo");
        save_rice(&rice).unwrap();
        write_file(&dir.join("palette.json"), r##"{"color0":"#000"}"##);
        write_file(&dir.join("wall.png"), "img");
        let touches = rice_touches(&rice, &dir);
        let find = |needle: &str| {
            touches
                .iter()
                .find(|t| t.path.contains(needle) || t.label.contains(needle))
        };
        assert!(find("hypr.json").map(|t| t.provided).unwrap_or(false));
        assert!(find("launcher.json").map(|t| !t.provided).unwrap_or(false));
        assert!(find("colors.json").is_some());
        assert!(find("Desktop wallpaper").is_some());
        let dest = root.path().join("export");
        let out = export_rice("demo", dest.to_str().unwrap()).unwrap();
        for file in [
            "rice.json",
            "palette.json",
            "wall.png",
            "README.txt",
            "configs/hypr.json",
            "configs/shell.json",
        ] {
            assert!(is_file(&out.join(file)), "export missing {file}");
        }
    }

    #[test]
    fn capture_all_layers_skips_empty_and_touches_lists() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-all-layers");
        write_desktop(
            r#"{"appearance":{"rounding":0},"keybinds":[{"keys":"SUPER + T","action":"exec","value":"kitty"}],"windowRules":[{"class":"Spotify","action":"float"}],"input":[]}"#,
        );
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        let rice = capture_rice("Full", &["all".to_string()]).unwrap();
        let layers = rice.layers.as_ref().unwrap();
        assert!(layers.contains_key("keybinds"));
        assert!(layers.contains_key("windowRules"));
        assert!(!layers.contains_key("input"));
        let touches = rice_touches(&rice, &rices_dir().join("full"));
        assert!(touches.iter().any(|t| t.label == "Keybinds"));
        let preflight = preflight_data();
        assert!(preflight.get("decors").is_none());
        assert!(preflight.get("widgets").is_none());
    }

    #[test]
    fn capture_brand_and_live_wall() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-brand-live");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", root.path().join("empty"));
        let mark = root.path().join("pics/mark.png");
        let clip = root.path().join("pics/wave.mp4");
        write_file(&mark, "PNG");
        write_file(&clip, "MP4");
        write_desktop(r#"{"appearance":{"rounding":8}}"#);
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"ryoku-frame"}}"#,
        );
        write_file(&launcher_store_path(), r#"{"bgBlur":0.4,"radius":22}"#);
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        write_file(
            &brand_store_path(),
            &format!(
                r#"{{"name":"Berserk","markText":"力","markImage":"{}"}}"#,
                mark.display()
            ),
        );
        write_file(
            &root.path().join("state/redku-wallpaper"),
            &format!("{}\n", clip.display()),
        );
        let rice = capture_rice("Wave", &["all".to_string()]).unwrap();
        assert_eq!(rice.look["launcher"]["bgBlur"], 0.4);
        let brand = rice.layers.as_ref().unwrap()["brand"].to_string();
        assert!(brand.contains("rice://brandmark"), "{brand}");
        assert!(is_file(&rices_dir().join("wave/brandmark.png")));
        assert_eq!(rice.assets.wallpaper, "wall.mp4");
        let entries = list_rice_entries();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].live);
        assert!(!entries[0].preview.ends_with(".mp4"));
        let preflight = preflight_data();
        assert_eq!(preflight["live"], true);
        assert_eq!(preflight["wallpaper"], true);
        assert_eq!(preflight["plugins"], false);
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn apply_brand_and_video_wall_previous_restore() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-apply-brand");
        let (calls, run, reload) = seams();
        write_desktop(r#"{"appearance":{"rounding":2}}"#);
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"slate-frame"}}"#,
        );
        write_file(&launcher_store_path(), "{}");
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        write_file(&brand_store_path(), r#"{"name":"Old"}"#);
        let dir = rices_dir().join("wave");
        write_file(&dir.join("wall.mp4"), "MP4");
        write_file(&dir.join("brandmark.png"), "PNG");
        write_file(
            &rice_path("wave"),
            r#"{"schema":1,"slug":"wave","name":"Wave","color":{"mode":"wallpaper"},"assets":{"wallpaper":"wall.mp4"},"look":{"hypr":{"appearance":{"rounding":18}},"shell":{"frameBars":{"style":"ryoku-frame"}},"launcher":{},"widgets":{"clock24h":true},"visualizer":{"bars":116},"decor":{"input.touchpad":{"shot":6,"src":"rice://decor-input-touchpad.png"}}},"layers":{"brand":{"name":"Berserk","markImage":"rice://brandmark.png"}}}"#,
        );
        apply_rice_with("wave", &["brand".to_string()], &run, &reload).unwrap();
        for retired in [
            "widgets.json",
            "visualizer.json",
            "decor.json",
            "stage.json",
            "ryogami.json",
        ] {
            assert!(
                !is_file(&root.path().join("config/redku").join(retired)),
                "apply wrote retired store {retired}"
            );
        }
        let brand = read_map(&brand_store_path());
        assert_eq!(brand["name"], "Berserk");
        let mark = brand["markImage"].as_str().unwrap_or("").to_string();
        assert!(
            mark.starts_with(&format!(
                "{}/redku/rice-assets/wave",
                root.path().join("config").display()
            )),
            "{mark}"
        );
        assert!(is_file(Path::new(&mark)));
        assert!(is_file(&root.path().join("Pictures/livewalls/wave.mp4")));
        for call in calls.borrow().iter() {
            assert!(!call.starts_with("redku-shell wallpaper set"), "{call}");
        }
        assert!(is_file(&rices_dir().join(".previous/brand.json")));
        restore_rice_with(".previous", &run, &reload).unwrap();
        assert_eq!(read_map(&brand_store_path())["name"], "Old");
    }

    #[test]
    fn setwall_video_and_import_dedupes() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-setwall-import");
        write_file(
            &rice_path("demo"),
            r#"{"schema":1,"slug":"demo","name":"Demo","color":{"mode":"wallpaper"},"assets":{"wallpaper":"wall.png"},"look":{}}"#,
        );
        write_file(&rices_dir().join("demo/wall.png"), "PNG");
        let clip = root.path().join("clip.mp4");
        write_file(&clip, "MP4");
        set_rice_wallpaper("demo", &clip).unwrap();
        let (rice, _dir) = load_rice("demo").unwrap();
        assert_eq!(rice.assets.wallpaper, "wall.mp4");
        assert!(!is_file(&rices_dir().join("demo/wall.png")));

        let exp = root.path().join("shared");
        write_file(&exp.join("configs/shell.json"), "{}");
        write_file(
            &exp.join("rice.json"),
            r#"{"schema":1,"slug":"demo","name":"Demo","color":{"mode":"wallpaper"},"look":{"shell":{"frameBars":{"style":"ryoku-frame"}}}}"#,
        );
        write_file(&exp.join("wall.png"), "PNG");
        write_file(&exp.join("README.txt"), "hi");
        let imported = import_rice(exp.to_str().unwrap()).unwrap();
        assert_eq!(imported.slug, "demo-2");
        let idir = rices_dir().join("demo-2");
        assert!(is_file(&idir.join("wall.png")));
        assert!(!is_file(&idir.join("README.txt")));
        assert!(!is_file(&idir.join("configs/shell.json")));
        assert!(load_rice("demo-2").is_ok());
    }

    #[test]
    fn capture_applies_theme_fastfetch_and_lock() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-identity");
        let (_calls, run, reload) = seams();
        let slug = "clockwork/orbital";
        write_file(
            &crate::lock::qylock_themes_dir().join(slug).join("Main.qml"),
            "import QtQuick",
        );
        write_file(&crate::lock::qylock_theme_pref(), "clockwork/orbital\n");
        write_desktop(r#"{"appearance":{"rounding":6},"dwindle":{"mfact":0.6}}"#);
        write_file(&shell_store_path(), r#"{"barStyle":"qsbar"}"#);
        write_file(&launcher_store_path(), "{}");
        write_file(
            &theme_state_path(),
            r#"{"followWallpaper":false,"scheme":"mono","gtkTheme":"adwaita","themeApps":true}"#,
        );
        write_file(
            &matugen_store_path(),
            r#"{"mode":"dark","schemeType":"scheme-fidelity"}"#,
        );
        let emblem = root.path().join("logo.png");
        write_file(&emblem, "PNG");
        write_file(
            &fastfetch_config_path(),
            &format!(
                r#"{{"logo":{{"type":"kitty-direct","source":"{}"}},"display":{{"key":{{"width":9}}}}}}"#,
                emblem.display()
            ),
        );
        write_file(
            &root.path().join("cache/redku/colors.json"),
            r##"{"background":"#101010"}"##,
        );
        let rice = capture_rice("Identity", &["all".to_string()]).unwrap();
        assert_eq!(rice.look["theme"]["scheme"], "mono");
        assert_eq!(rice.look["theme"]["gtkTheme"], "adwaita");
        assert_eq!(rice.look["matugen"]["schemeType"], "scheme-fidelity");
        let rdir = rices_dir().join(&rice.slug);
        assert_eq!(rice.assets.fastfetch_style, "fastfetch.jsonc");
        assert!(is_file(&rdir.join("fastfetch.jsonc")));
        assert!(!rice.assets.fastfetch.is_empty());
        assert!(is_file(&rdir.join(&rice.assets.fastfetch)));
        assert_eq!(rice.assets.lock, slug);

        write_file(
            &theme_state_path(),
            r#"{"followWallpaper":true,"scheme":"light","gtkTheme":"adw"}"#,
        );
        write_file(
            &matugen_store_path(),
            r#"{"mode":"light","schemeType":"scheme-tonal-spot","contrast":0.5}"#,
        );
        write_file(&fastfetch_config_path(), r#"{"logo":{"type":"builtin"}}"#);
        write_file(&crate::lock::qylock_theme_pref(), "other/skin\n");
        apply_rice_with(&rice.slug, &[], &run, &reload).unwrap();
        let state = load_theme_state();
        assert_eq!(state.scheme, "mono");
        assert_eq!(state.gtk_theme, "adwaita");
        let matugen = read_map(&matugen_store_path());
        assert_eq!(matugen["schemeType"], "scheme-fidelity");
        assert_eq!(matugen["contrast"], 0.5);
        let model = fastfetch::load_fastfetch().unwrap();
        assert_eq!(model.logo.kind, "image");
        assert_eq!(
            crate::lock::read_lock_pref(&crate::lock::qylock_theme_pref()),
            slug
        );
    }

    #[test]
    fn capture_bundles_reload_cover() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-cover-bundle");
        let cover = root.path().join("cover.gif");
        write_file(&cover, "GIF89a");
        write_file(
            &brand_store_path(),
            &format!(
                r#"{{"name":"Berserk","reloadCover":{{"path":"{}","name":"cover.gif","kind":"animated","bytes":6,"enabled":true}}}}"#,
                cover.display()
            ),
        );
        let rice = capture_rice("Cov", &["brand".to_string()]).unwrap();
        let brand = rice.layers.as_ref().unwrap()["brand"].clone();
        assert_eq!(brand["reloadCover"]["path"], "rice://reloadcover.gif");
        assert_eq!(brand["reloadCover"]["kind"], "animated");
        assert_eq!(brand["reloadCover"]["enabled"], true);
        assert!(is_file(&rices_dir().join("cov/reloadcover.gif")));
    }

    #[test]
    fn rehydrate_reload_cover_asset_cases() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-cover-rehydrate");
        let rice_dir = root.path().join("rice");
        write_file(&rice_dir.join("reloadcover.gif"), "GIF89a");
        let present = root.path().join("present.gif");
        write_file(&present, "GIF89a");

        let mut brand = serde_json::json!({"reloadCover": {"path": "rice://reloadcover.gif", "kind": "animated"}})
            .as_object()
            .unwrap()
            .clone();
        rehydrate_brand_assets(&rice_dir, "cov", &mut brand);
        let rc = brand["reloadCover"].clone();
        let got = rc["path"].as_str().unwrap_or("").to_string();
        assert!(
            got.starts_with(&format!(
                "{}/redku/rice-assets/cov",
                root.path().join("config").display()
            )),
            "{got}"
        );
        assert!(is_file(Path::new(&got)));

        let mut missing =
            serde_json::json!({"reloadCover": {"path": "rice://missing.gif", "kind": "animated"}})
                .as_object()
                .unwrap()
                .clone();
        rehydrate_brand_assets(&rice_dir, "cov", &mut missing);
        assert!(!missing.contains_key("reloadCover"));

        let mut foreign = serde_json::json!({"reloadCover": {"path": "/home/someone-else/.local/share/redku/reload-cover/x.gif", "kind": "animated"}})
            .as_object()
            .unwrap()
            .clone();
        rehydrate_brand_assets(&rice_dir, "cov", &mut foreign);
        assert!(!foreign.contains_key("reloadCover"));

        let mut resolvable = serde_json::json!({"reloadCover": {"path": present.display().to_string(), "kind": "animated"}})
            .as_object()
            .unwrap()
            .clone();
        rehydrate_brand_assets(&rice_dir, "cov", &mut resolvable);
        assert_eq!(
            resolvable["reloadCover"]["path"],
            present.display().to_string()
        );
    }

    #[test]
    fn capture_carries_plugins_and_palette() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-plugins-capture");
        write_desktop(r#"{"appearance":{"rounding":2}}"#);
        write_file(&shell_store_path(), "{}");
        write_file(&launcher_store_path(), "{}");
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        write_file(
            &plugins_store_path(),
            r#"{"mjw-calc":{"enabled":true,"host":"topbarGlyph","placement":{"host":"topbarGlyph"},"settings":{"digits":6}}}"#,
        );
        write_file(
            &matugen_store_path(),
            r#"{"schemeType":"scheme-vibrant","themeRyokuApps":true}"#,
        );
        let rice = capture_rice("Whole", &[]).unwrap();
        assert_eq!(rice.look["plugins"]["mjw-calc"]["settings"]["digits"], 6);
        assert_eq!(rice.look["matugen"]["schemeType"], "scheme-vibrant");
        for lane in ["stage", "visualizer", "decor", "ryogami", "widgets"] {
            assert!(
                rice.look.get(lane).map(|m| m.is_empty()).unwrap_or(true),
                "retired lane {lane} captured"
            );
        }
    }

    #[test]
    fn profile_hero_round_trip() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-profile-hero");
        let (_calls, run, reload) = seams();
        write_file(&profile_hero_dir().join("myface.png"), "img");
        write_desktop(r#"{"appearance":{"rounding":2}}"#);
        write_file(
            &profile_config_path(),
            r#"{"hero":{"kind":"custom","source":"myface.png","zoom":1.4}}"#,
        );
        let rice = capture_rice("Face", &[]).unwrap();
        assert_eq!(rice.look["profile"]["hero"]["source"], "profilehero.png");
        assert!(is_file(&rices_dir().join("face/profilehero.png")));
        std::fs::remove_file(profile_config_path()).unwrap();
        apply_rice_with("face", &[], &run, &reload).unwrap();
        let got = read_map(&profile_config_path());
        assert_eq!(got["hero"]["kind"], "custom");
        assert_eq!(got["hero"]["source"], "rice-face.png");
        assert!(is_file(&profile_hero_dir().join("rice-face.png")));
    }

    #[test]
    fn expand_user_dest_cases() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("rice-dest");
        let _env = EnvSaved::set(&[("HOME", root.path())]);
        let home = root.path();
        let cases: Vec<(String, PathBuf)> = vec![
            ("~/rice-out".to_string(), home.join("rice-out")),
            ("~".to_string(), home.join("Rices")),
            ("".to_string(), home.join("Rices")),
            ("rice-out".to_string(), home.join("rice-out")),
            ("/abs/path".to_string(), PathBuf::from("/abs/path")),
            (
                format!("file://{}", home.join("x").display()),
                home.join("x"),
            ),
        ];
        for (input, want) in cases {
            assert_eq!(expand_user_dest(&input), want, "{input}");
        }
    }

    #[test]
    fn export_creates_missing_dest() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-export-missing");
        let mut look: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        look.insert(
            "shell".to_string(),
            serde_json::json!({"frameBars": {"style": "ryoku-frame"}})
                .as_object()
                .unwrap()
                .clone(),
        );
        let rice = Rice {
            schema: RICE_SCHEMA,
            slug: "demo".to_string(),
            name: "Demo".to_string(),
            look,
            ..Rice::default()
        };
        save_rice(&rice).unwrap();
        let out = export_rice("demo", "~/rice-share").unwrap();
        assert_eq!(out, root.path().join("rice-share/demo"));
        assert!(is_file(&out.join("rice.json")));
    }

    #[test]
    fn apply_leaves_exactly_its_plugins() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-plugins-apply");
        let (_calls, run, reload) = seams();
        write_file(
            &plugins_store_path(),
            r#"{"mjw-sticker":{"enabled":true,"host":"topbarGlyph","settings":{"size":200}}}"#,
        );
        write_file(
            &rice_path("desk"),
            r#"{"schema":1,"slug":"desk","name":"Desk","look":{"plugins":{"mjw-calc":{"enabled":true,"host":"topbarGlyph"}}}}"#,
        );
        apply_rice_with("desk", &[], &run, &reload).unwrap();
        let plugins = read_map(&plugins_store_path());
        assert_eq!(plugins["mjw-sticker"]["enabled"], false);
        assert_eq!(plugins["mjw-calc"]["enabled"], true);
        assert!(!is_file(&root.path().join("config/redku/widgets.json")));
    }

    #[test]
    fn square_shell_and_keybind_round_trip() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-square");
        let (_calls, run, reload) = seams();
        write_desktop(r#"{"appearance":{"rounding":12},"keybinds":[]}"#);
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"slate-frame"},"frameRadius":9,"roundness":10,"osdRadius":12}"#,
        );
        write_file(&launcher_store_path(), "{}");
        write_file(&theme_state_path(), r#"{"followWallpaper":true}"#);
        write_file(
            &shell_store_path(),
            r#"{"frameBars":{"style":"slate-frame"},"frameRadius":9,"roundness":10,"osdRadius":12}"#,
        );
        write_file(
            &rice_path("sq"),
            r#"{"schema":1,"slug":"sq","name":"Square","color":{"mode":"wallpaper"},"look":{"hypr":{"appearance":{"rounding":0}},"shell":{"frameRadius":0,"roundness":0,"osdRadius":0},"launcher":{}},"layers":{"keybinds":[{"keys":"SUPER + T","action":"exec","value":"kitty"}]}}"#,
        );
        apply_rice_with("sq", &["keybinds".to_string()], &run, &reload).unwrap();
        let shell = read_map(&shell_store_path());
        for key in ["frameRadius", "roundness", "osdRadius"] {
            assert_eq!(shell[key], 0, "{key}");
        }
        assert_eq!(read_hypr_sections()["appearance"]["rounding"], 0);
        assert_eq!(
            read_hypr_sections()["keybinds"].as_array().unwrap().len(),
            1
        );
        restore_rice_with(".baseline", &run, &reload).unwrap();
        let shell = read_map(&shell_store_path());
        assert_eq!(shell["frameRadius"], 9);
        assert_eq!(
            read_hypr_sections()["keybinds"].as_array().unwrap().len(),
            0
        );
    }

    #[test]
    fn apply_refreshes_only_untouched_packaged_copies() {
        let _lock = crate::test_support::env_lock();
        let (root, _env) = setup("rice-refresh");
        let system = root.path().join("system-rices");
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", &system);
        let manifest = |slug: &str, rev: &str| {
            format!(r#"{{"schema":1,"slug":"{slug}","name":"{rev}","look":{{}}}}"#)
        };
        let cases: Vec<(&str, String, String, bool)> = vec![
            (
                "recorded",
                manifest("recorded", "v1"),
                crate::reloadcover::sha256_hex(manifest("recorded", "v1").as_bytes()),
                true,
            ),
            (
                "edited",
                manifest("edited", "mine"),
                crate::reloadcover::sha256_hex(manifest("edited", "v1").as_bytes()),
                false,
            ),
            ("own", manifest("own", "mine"), String::new(), false),
        ];
        for (slug, user, record, refreshed) in cases {
            write_file(&system.join(slug).join("rice.json"), &manifest(slug, "v2"));
            write_file(&system.join(slug).join("fastfetch.jsonc"), "v2 readout");
            write_file(&rice_path(slug), &user);
            if !record.is_empty() {
                write_file(
                    &rices_dir().join(slug).join(PACKAGED_RICE_RECORD),
                    &format!("{record}\n"),
                );
            }
            ensure_user_rice(slug).unwrap();
            let got = std::fs::read_to_string(rice_path(slug)).unwrap();
            assert_eq!(got == manifest(slug, "v2"), refreshed, "{slug}: {got}");
            if refreshed {
                let readout =
                    std::fs::read_to_string(rices_dir().join(slug).join("fastfetch.jsonc"))
                        .unwrap();
                let record_body =
                    std::fs::read_to_string(rices_dir().join(slug).join(PACKAGED_RICE_RECORD))
                        .unwrap();
                assert_eq!(readout, "v2 readout");
                assert_eq!(
                    record_body.trim(),
                    crate::reloadcover::sha256_hex(manifest(slug, "v2").as_bytes())
                );
            }
        }
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn compatibility_cases() {
        for (created, running, want) in [
            ("0.19.4", "0.19.1", "ok"),
            ("0.18.9", "0.19.1", "older"),
            ("0.20.0", "0.19.1", "newer"),
            ("dev", "0.19.1", "unknown"),
            ("0.19.0-beta.18", "v0.19.9", "ok"),
        ] {
            assert_eq!(rice_compat(created, running), want, "{created}|{running}");
        }
    }

    #[test]
    fn run_rice_rejects_store_commands_and_dispatch_errors() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-dispatch");
        // Packaged rices on a real install would make `list` non-empty.
        std::env::set_var("REDKU_SYSTEM_RICES_DIR", _root.path().join("empty-system"));
        let mut out: Vec<u8> = Vec::new();
        for command in ["catalog", "install"] {
            let err = run_rice(&[command.to_string()], &mut out).unwrap_err();
            assert!(err.contains("unknown rice subcommand"), "{command}: {err}");
        }
        assert!(run_rice(&[], &mut out).is_err());
        assert!(run_rice(&["apply".to_string()], &mut out).is_err());
        assert!(run_rice(&["save".to_string()], &mut out).is_err());
        assert!(run_rice(&["files".to_string()], &mut out).is_err());
        // list prints a JSON array; preflight prints an object.
        run_rice(&["list".to_string()], &mut out).unwrap();
        let listed: Vec<Value> = serde_json::from_slice(&out).unwrap();
        assert!(listed.is_empty());
        out.clear();
        run_rice(&["preflight".to_string()], &mut out).unwrap();
        let preflight: Value = serde_json::from_slice(&out).unwrap();
        assert!(preflight.is_object());
        assert_eq!(preflight["layers"], serde_json::json!([]));
        std::env::remove_var("REDKU_SYSTEM_RICES_DIR");
    }

    #[test]
    fn fork_and_delete_rice() {
        let _lock = crate::test_support::env_lock();
        let (_root, _env) = setup("rice-fork");
        write_file(
            &rice_path("demo"),
            r#"{"schema":1,"slug":"demo","name":"Demo","color":{"mode":"wallpaper"},"look":{}}"#,
        );
        let forked = fork_rice("demo").unwrap();
        assert_eq!(forked.slug, "demo-copy");
        assert_eq!(forked.name, "Demo copy");
        assert!(load_rice("demo-copy").is_ok());
        set_active_rice("demo");
        delete_rice("demo").unwrap();
        assert_eq!(active_rice(), "");
        assert!(!rices_dir().join("demo").exists());
        assert!(delete_rice("../evil").is_err());
    }
}
