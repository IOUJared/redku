//! Curated fixed palettes (light/dark/mono baked into the binary),
//! the persisted palette master (`theme.json`), and the Redku
//! signature reset. Mirrors `schemes.go`.
//!
//! App-config rendering itself lives in the matugen module; here the
//! palette is written to the cache `colors.json` and rendering is
//! delegated through `crate::matugen::run_matugen_cmd(["render-apps"])`,
//! which (like Go's `renderActiveTemplates` over the just-written
//! palette) re-reads that file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const LIGHT_SCHEME: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../ryoku/hub/backend/schemes/light.json"
));
const DARK_SCHEME: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../ryoku/hub/backend/schemes/dark.json"
));
const MONO_SCHEME: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../ryoku/hub/backend/schemes/mono.json"
));

pub type Palette = BTreeMap<String, String>;

/// Returns a curated fixed palette (light or dark) baked into the
/// binary: the desktop's "set it light / set it dark" presets.
pub fn load_scheme(mode: &str) -> Result<Palette, String> {
    let body = match mode {
        "light" => LIGHT_SCHEME,
        "dark" => DARK_SCHEME,
        "mono" => MONO_SCHEME,
        other => return Err(format!("open schemes/{other}.json: no such file")),
    };
    let value: Value = serde_json::from_str(body).map_err(|err| err.to_string())?;
    let Some(obj) = value.as_object() else {
        return Err(format!("scheme {mode:?} is not a JSON object"));
    };
    let mut palette = Palette::new();
    for (key, val) in obj {
        let Some(text) = val.as_str() else {
            return Err(format!("scheme {mode:?} key {key:?} is not a string"));
        };
        palette.insert(key.clone(), text.to_string());
    }
    Ok(palette)
}

/// Authors the shell's own palette (the cache colors.json every
/// Quickshell singleton reads) and hands that same palette to matugen,
/// which renders every external app config from it.
pub fn write_palette(pal: &Palette) {
    let _ = std::fs::create_dir_all(ryoku_cache_dir());
    let value = serde_json::to_value(pal).unwrap_or_else(|_| Value::Object(Map::new()));
    let _ =
        crate::desktop::atomic_write_json(&ryoku_cache_dir().join("colors.json"), &value, 0o644);
    render_apps(pal);
}

/// Fans the palette into the app configs through the matugen module.
/// The palette argument is the one just written to colors.json, which
/// the delegated render-apps pass re-reads.
pub fn render_apps(_pal: &Palette) {
    let args = vec!["render-apps".to_string()];
    let mut sink = std::io::sink();
    let _ = crate::matugen::run_matugen_cmd(&args, &mut sink);
}

/// Whether the palette should reach GTK / GUI apps. A theme state
/// without the key (an older theme.json) reads as on.
pub fn theme_apps_on(state: &ThemeState) -> bool {
    state.theme_apps.unwrap_or(true)
}

/// The GTK base-theme choice. Absent (an older theme.json) reads as
/// "adw", the libadwaita-consistent GTK3 theme that follows the palette.
pub fn gtk_theme_choice(state: &ThemeState) -> String {
    if state.gtk_theme.is_empty() {
        "adw".to_string()
    } else {
        state.gtk_theme.clone()
    }
}

/// Whether the GNOME named accent tracks the palette. A theme state
/// without the key (an older theme.json) reads as on.
pub fn gnome_accent_on(state: &ThemeState) -> bool {
    state.gnome_accent.unwrap_or(true)
}

/// Written to the generated GTK stylesheets when app theming is off.
pub const GTK_OFF: &str = "/* Redku: app theming is off; apps use their own colours. */\n";

pub fn blank_gtk() {
    for rel in ["gtk-3.0/gtk.css", "gtk-4.0/gtk.css"] {
        let path = crate::paths::config_home().join(rel);
        let _ = crate::desktop::atomic_write_bytes(&path, GTK_OFF.as_bytes(), 0o644);
    }
}

/// The active palette mode for the UI: light/dark/mono when a curated
/// preset is locked, follow when colours track the wallpaper, custom
/// when a theme owns its own fixed palette.
pub fn current_scheme() -> String {
    let state = load_theme_state();
    if state.follow_wallpaper {
        return "follow".to_string();
    }
    match state.scheme.as_str() {
        "light" | "dark" | "mono" => state.scheme.clone(),
        _ => "custom".to_string(),
    }
}

fn run_best_effort(program: &str, args: &[&str]) {
    let _ = Command::new(program).args(args).status();
}

/// Sets shell.json theme.theme through the daemon, the one writer of
/// that file. Best-effort: with no daemon the caller's theme.json
/// write still persists the choice.
pub fn select_shell_theme(name: &str) {
    run_best_effort("redku-shell", &["theme", name]);
}

/// Sets the desktop palette mode. follow re-derives from the current
/// wallpaper (the reset); light/dark lock a curated preset that
/// survives wallpaper changes.
pub fn apply_scheme(mode: &str) -> Result<(), String> {
    // Mono is retired as a fixed look: a mono request lands on the
    // follow path instead of pinning a palette that never tracks.
    let mode = if mode == "mono" { "follow" } else { mode };
    match mode {
        "follow" => {
            select_shell_theme("Wallpaper");
            let mut state = load_theme_state();
            state.scheme = String::new();
            state.follow_wallpaper = true;
            save_theme_state(&state)?;
            let store = crate::desktop::desktop_store_path()
                .to_string_lossy()
                .into_owned();
            let _ = crate::desktop::desktop_client().apply(&store);
            repaint_palette();
        }
        "light" | "dark" => {
            let pal = load_scheme(mode)?;
            select_shell_theme("Default");
            let mut state = load_theme_state();
            state.scheme = mode.to_string();
            state.follow_wallpaper = false;
            save_theme_state(&state)?;
            let store = crate::desktop::desktop_store_path()
                .to_string_lossy()
                .into_owned();
            let _ = crate::desktop::desktop_client().apply(&store);
            write_palette(&pal);
            let gtk_mode = if mode == "light" { "light" } else { "dark" };
            run_best_effort("redku-shell", &["gtk", "apply", gtk_mode]);
        }
        other => {
            return Err(format!("unknown scheme {other:?} (want follow|light|dark)"));
        }
    }
    crate::desktop::reload_desktop();
    run_best_effort("pkill", &["-USR1", "-x", "kitty"]);
    Ok(())
}

/// The app-theming toggle for the UI.
pub fn current_theme_apps() -> bool {
    theme_apps_on(&load_theme_state())
}

/// The GTK base-theme choice for the UI.
pub fn current_gtk_theme() -> String {
    gtk_theme_choice(&load_theme_state())
}

/// The GNOME-accent sync toggle for the UI.
pub fn current_gnome_accent() -> bool {
    gnome_accent_on(&load_theme_state())
}

/// Sets whether the palette reaches GTK / GUI apps and re-fans the
/// live palette at once.
pub fn apply_theme_apps(on: bool) -> Result<(), String> {
    let mut state = load_theme_state();
    state.theme_apps = Some(on);
    save_theme_state(&state)?;
    if let Some(pal) = read_palette(&ryoku_cache_dir().join("colors.json")) {
        render_apps(&pal);
    } else if !on {
        blank_gtk();
    }
    repaint_palette();
    Ok(())
}

/// Records the GTK base-theme choice and asks the daemon to re-apply.
pub fn apply_gtk_theme(mode: &str) -> Result<(), String> {
    match mode {
        "adw" | "adwaita" | "system" => {}
        _ => {
            return Err(format!(
                "unknown gtk theme {mode:?} (want adw|adwaita|system)"
            ))
        }
    }
    let mut state = load_theme_state();
    state.gtk_theme = mode.to_string();
    save_theme_state(&state)?;
    repaint_palette();
    Ok(())
}

/// Records whether the desktop accent-color tracks the palette and
/// asks the daemon to re-apply.
pub fn apply_gnome_accent(on: bool) -> Result<(), String> {
    let mut state = load_theme_state();
    state.gnome_accent = Some(on);
    save_theme_state(&state)?;
    repaint_palette();
    Ok(())
}

/// Re-lands the toolkit settings the daemon derives from the current
/// palette (gtk-theme, color-scheme, GNOME accent) via `redku-shell
/// gtk apply`. Best-effort.
pub fn repaint_palette() {
    run_best_effort("redku-shell", &["gtk", "apply", &toolkit_mode()]);
}

/// Light or dark for the palette on screen: a locked curated scheme
/// names it, and a wallpaper-following palette reads it off the
/// background luminance the shell last wrote.
pub fn toolkit_mode() -> String {
    let state = load_theme_state();
    if state.scheme == "light" || state.scheme == "dark" {
        return state.scheme.clone();
    }
    if let Some(pal) = read_palette(&ryoku_cache_dir().join("colors.json")) {
        if let Some(hex) = pal.get("background") {
            if let Some((r, g, b)) = parse_hex_color(hex) {
                if (299 * r + 587 * g + 114 * b) / 1000 >= 128 {
                    return "light".to_string();
                }
            }
        }
    }
    "dark".to_string()
}

fn parse_hex_color(hex: &str) -> Option<(i64, i64, i64)> {
    if !hex.is_ascii() || hex.len() != 7 || !hex.starts_with('#') {
        return None;
    }
    let r = i64::from_str_radix(&hex[1..3], 16).ok()?;
    let g = i64::from_str_radix(&hex[3..5], 16).ok()?;
    let b = i64::from_str_radix(&hex[5..7], 16).ok()?;
    Some((r, g, b))
}

/// The palette master: whether colours follow the wallpaper and, when
/// they don't, which curated scheme is locked. Lives at
/// `~/.config/redku/theme.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemeState {
    #[serde(rename = "followWallpaper")]
    pub follow_wallpaper: bool,
    #[serde(default)]
    pub scheme: String,
    #[serde(rename = "themeApps", default, skip_serializing_if = "Option::is_none")]
    pub theme_apps: Option<bool>,
    /// "adw" (default), "adwaita" or "system". Absent reads as "adw".
    #[serde(rename = "gtkTheme", default, skip_serializing_if = "String::is_empty")]
    pub gtk_theme: String,
    /// Absent reads as on.
    #[serde(
        rename = "gnomeAccent",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub gnome_accent: Option<bool>,
}

impl Default for ThemeState {
    fn default() -> ThemeState {
        ThemeState {
            follow_wallpaper: true,
            scheme: "mono".to_string(),
            theme_apps: None,
            gtk_theme: String::new(),
            gnome_accent: None,
        }
    }
}

pub fn theme_state_path() -> PathBuf {
    crate::paths::config_home().join("redku").join("theme.json")
}

/// Defaults to following the wallpaper on a missing or blank file;
/// an existing file wins. Unknown keys are ignored, the way Go's
/// struct decode ignores them.
pub fn load_theme_state() -> ThemeState {
    let mut state = ThemeState::default();
    let Ok(bytes) = std::fs::read(theme_state_path()) else {
        return state;
    };
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&bytes) else {
        return state;
    };
    if let Some(v) = obj.get("followWallpaper").and_then(Value::as_bool) {
        state.follow_wallpaper = v;
    }
    if let Some(v) = obj.get("scheme").and_then(Value::as_str) {
        state.scheme = v.to_string();
    }
    // Explicit null must not clear the absent-reads-as-on default.
    if let Some(v) = obj.get("themeApps").and_then(Value::as_bool) {
        state.theme_apps = Some(v);
    }
    if let Some(v) = obj.get("gtkTheme").and_then(Value::as_str) {
        state.gtk_theme = v.to_string();
    }
    if let Some(v) = obj.get("gnomeAccent").and_then(Value::as_bool) {
        state.gnome_accent = Some(v);
    }
    state
}

pub fn save_theme_state(state: &ThemeState) -> Result<(), String> {
    let value = serde_json::to_value(state).map_err(|err| err.to_string())?;
    crate::desktop::atomic_write_json(&theme_state_path(), &value, 0o644)
}

pub fn cache_home() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => crate::paths::home_dir().join(".cache"),
    }
}

pub fn ryoku_cache_dir() -> PathBuf {
    cache_home().join("redku")
}

#[allow(dead_code)]
pub fn kitty_theme_path() -> PathBuf {
    crate::paths::config_home()
        .join("kitty")
        .join("current-theme.conf")
}

/// Reads a palette file; a missing or unparseable file (or one with a
/// non-string value) reads as no palette.
pub fn read_palette(path: &Path) -> Option<Palette> {
    let bytes = std::fs::read(path).ok()?;
    let Value::Object(obj) = serde_json::from_slice::<Value>(&bytes).ok()? else {
        return None;
    };
    let mut palette = Palette::new();
    for (key, val) in obj {
        palette.insert(key, val.as_str()?.to_string());
    }
    Some(palette)
}

/// Resets the desktop to the Redku signature in one move: the
/// frame-bars style, square corners everywhere, Space Grotesk type
/// across the shell and apps, and colours following the wallpaper.
pub fn apply_ryoku_theme() -> Result<(), String> {
    // Merge so sizing, weather and preserved sidebar content survive.
    let shell = crate::desktop::read_json_map(&crate::desktop::shell_store_path());
    let mut frame_bars = match shell.get("frameBars") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    frame_bars.insert(
        "style".to_string(),
        Value::String("ryoku-frame".to_string()),
    );
    // The terminal family is an independent user choice and is
    // intentionally absent from this patch.
    let mut patch = Map::new();
    patch.insert("frameBars".to_string(), Value::Object(frame_bars));
    patch.insert("roundness".to_string(), Value::from(0));
    patch.insert("frameRadius".to_string(), Value::from(0));
    patch.insert("osdRadius".to_string(), Value::from(0));
    patch.insert(
        "fontFamily".to_string(),
        Value::String("Space Grotesk".to_string()),
    );
    merge_shell_json(&patch);
    // Square window corners: pin the appearance override the provider reads.
    let _ = crate::desktop::with_desktop_lock(|| {
        let mut ns = crate::desktop::read_json_map(&crate::desktop::desktop_store_path());
        let mut desktop = crate::desktop::child_map(&ns, "desktop");
        let mut appearance = crate::desktop::child_map(&desktop, "appearance");
        appearance.insert("rounding".to_string(), Value::from(0));
        desktop.insert("appearance".to_string(), Value::Object(appearance));
        ns.insert("desktop".to_string(), Value::Object(desktop));
        crate::desktop::atomic_write_json(
            &crate::desktop::desktop_store_path(),
            &Value::Object(ns),
            0o644,
        )
    });
    run_best_effort(
        "gsettings",
        &[
            "set",
            "org.gnome.desktop.interface",
            "font-name",
            "Space Grotesk 11",
        ],
    );
    set_active_rice("");
    // The Redku mark: the power glyph, no custom logo, tinted to the
    // accent, so the signature brand reads as Redku.
    let mut brand_patch = Map::new();
    brand_patch.insert("markText".to_string(), Value::String("力".to_string()));
    brand_patch.insert("markImage".to_string(), Value::String(String::new()));
    brand_patch.insert("markTint".to_string(), Value::Bool(true));
    merge_brand_json(&brand_patch);
    apply_scheme("follow")
}

fn set_active_rice(slug: &str) {
    let path = crate::desktop::ryoku_config_dir()
        .join("rices")
        .join(".active");
    let _ = crate::desktop::atomic_write_bytes(&path, slug.as_bytes(), 0o644);
}

/// Overlays keys onto shell.json / brand.json, preserving every key
/// already present.
pub fn merge_shell_json(keys: &Map<String, Value>) {
    merge_store("shell.json", keys);
}

pub fn merge_brand_json(keys: &Map<String, Value>) {
    merge_store("brand.json", keys);
}

pub fn merge_store(name: &str, keys: &Map<String, Value>) {
    let path = crate::paths::config_home().join("redku").join(name);
    let mut store = crate::desktop::read_json_map(&path);
    for (key, value) in keys {
        store.insert(key.clone(), value.clone());
    }
    let _ = crate::desktop::atomic_write_json(&path, &Value::Object(store), 0o644);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    struct EnvGuard(Vec<(&'static str, Option<String>)>);

    impl EnvGuard {
        fn set(vars: &[(&'static str, &str)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var(key).ok()));
                std::env::set_var(key, value);
            }
            EnvGuard(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn current_scheme_reports_follow() {
        let _lock = crate::test_support::env_lock();
        let dir = TempDir::new("scheme-follow");
        let _env = EnvGuard::set(&[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]);
        let tp = dir.path().join("redku").join("theme.json");
        std::fs::create_dir_all(tp.parent().unwrap()).unwrap();
        for (file, want) in [
            (r#"{"followWallpaper":true}"#, "follow"),
            (r#"{"followWallpaper":true,"scheme":""}"#, "follow"),
            (r#"{"followWallpaper":false,"scheme":"mono"}"#, "mono"),
            (r#"{"followWallpaper":false,"scheme":"light"}"#, "light"),
            (r#"{"followWallpaper":false,"scheme":"dark"}"#, "dark"),
        ] {
            std::fs::write(&tp, file).unwrap();
            assert_eq!(current_scheme(), want, "file: {file}");
        }
        std::fs::remove_file(&tp).unwrap();
        assert_eq!(
            current_scheme(),
            "follow",
            "missing file follows the wallpaper"
        );
    }

    #[test]
    fn scheme_follow_round_trips() {
        let _lock = crate::test_support::env_lock();
        let dir = TempDir::new("scheme-roundtrip");
        let _env = EnvGuard::set(&[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]);
        save_theme_state(&ThemeState {
            follow_wallpaper: true,
            scheme: String::new(),
            ..ThemeState::default()
        })
        .unwrap();
        assert_eq!(current_scheme(), "follow");
        let loaded = load_theme_state();
        assert!(loaded.follow_wallpaper);
        assert_eq!(loaded.scheme, "");
        assert_eq!(
            gtk_theme_choice(&loaded),
            "adw",
            "absent gtk theme reads as adw"
        );
        assert!(theme_apps_on(&loaded), "absent themeApps reads as on");
        assert!(gnome_accent_on(&loaded), "absent gnomeAccent reads as on");
    }

    #[test]
    fn embedded_schemes_load() {
        let light = load_scheme("light").unwrap();
        assert_eq!(light.get("background").map(String::as_str), Some("#f3ede4"));
        let dark = load_scheme("dark").unwrap();
        assert_eq!(dark.get("background").map(String::as_str), Some("#16120f"));
        let mono = load_scheme("mono").unwrap();
        assert_eq!(mono.len(), light.len());
        assert!(load_scheme("bogus").is_err());
    }

    #[test]
    fn apply_ryoku_theme_uses_ryoku_frame_bar_look() {
        let _lock = crate::test_support::env_lock();
        let dir = TempDir::new("apply-theme");
        let config = dir.path().join("config");
        let cache = dir.path().join("cache");
        let _env = EnvGuard::set(&[
            ("HOME", dir.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config.to_str().unwrap()),
            ("XDG_CACHE_HOME", cache.to_str().unwrap()),
            ("PATH", ""),
            ("REDKU_WM", ""),
        ]);
        let shell_path = config.join("redku").join("shell.json");
        std::fs::create_dir_all(shell_path.parent().unwrap()).unwrap();
        std::fs::write(
            &shell_path,
            r#"{"barStyle":"stele","frameBars":{"style":"slate-frame","rails":{"top":{"size":44}}},"sidebarWidth":420}"#,
        )
        .unwrap();

        apply_ryoku_theme().unwrap();
        let got = crate::desktop::read_json_map(&shell_path);
        let frame_bars = got.get("frameBars").and_then(Value::as_object).unwrap();
        assert_eq!(
            frame_bars.get("style"),
            Some(&Value::String("ryoku-frame".to_string()))
        );
        let rails_top_size = frame_bars
            .get("rails")
            .and_then(Value::as_object)
            .and_then(|rails| rails.get("top"))
            .and_then(Value::as_object)
            .and_then(|top| top.get("size"));
        assert_eq!(
            rails_top_size,
            Some(&Value::from(44)),
            "frameBars was not preserved"
        );
        assert_eq!(got.get("sidebarWidth"), Some(&Value::from(420)));
        assert_eq!(
            got.get("fontFamily"),
            Some(&Value::String("Space Grotesk".to_string()))
        );
        assert_eq!(got.get("roundness"), Some(&Value::from(0)));
    }
}
