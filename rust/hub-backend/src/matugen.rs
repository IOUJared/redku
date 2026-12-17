//! Matugen knobs (`~/.config/redku/matugen.json`) and the app-template
//! render pass. Mirrors `ryoku/hub/backend/matugen.go`.
//!
//! `set` only persists the knobs: the shell daemon watches
//! `matugen.json` and is the sole renderer of the palette, so it
//! retints on the write. `render-apps` (also delegated to from the
//! schemes module) fans the cached palette into the app configs
//! through the `matugen` binary in json mode.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::desktop::{atomic_write_json, print_json, read_json_map};
use crate::paths::{config_home, data_home, home_dir};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatugenConfig {
    #[serde(rename = "mode")]
    pub mode: String,
    #[serde(rename = "contrast")]
    pub contrast: f64,
    #[serde(rename = "lightnessDark")]
    pub lightness_dark: f64,
    #[serde(rename = "lightnessLight")]
    pub lightness_light: f64,
    #[serde(rename = "prefer")]
    pub prefer: String,
    #[serde(rename = "schemeType")]
    pub scheme_type: String,
    #[serde(rename = "sourceColorIndex")]
    pub source_color_index: i64,
    #[serde(rename = "themeRyokuApps")]
    pub theme_ryoku_apps: bool,
    #[serde(rename = "templates")]
    pub templates: BTreeMap<String, bool>,
}

pub fn default_matugen_config() -> MatugenConfig {
    let mut templates = BTreeMap::new();
    for name in [
        "btop",
        "qt",
        "gtk",
        "discord",
        "obs",
        "zed",
        "heroic",
        "hyprland",
        "telegram",
        "steam",
        "kitty",
        "cava",
        "fish",
        "yazi",
        "ghostty",
        "micro",
        "papirus",
        "obsidian",
        "zathura",
        "alacritty",
        "tmux",
        "sidra",
        "ryotunes",
        "zapfast",
    ] {
        templates.insert(name.to_string(), true);
    }
    MatugenConfig {
        mode: "smart".to_string(),
        contrast: 0.0,
        lightness_dark: 0.0,
        lightness_light: 0.0,
        prefer: "saturation".to_string(),
        scheme_type: "scheme-tonal-spot".to_string(),
        source_color_index: 0,
        theme_ryoku_apps: true,
        templates,
    }
}

fn matugen_config_path() -> PathBuf {
    config_home().join("redku").join("matugen.json")
}

/// Go's `cacheHome()`: `$XDG_CACHE_HOME` or `~/.cache`.
fn cache_home() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => home_dir().join(".cache"),
    }
}

fn ryoku_cache_dir() -> PathBuf {
    cache_home().join("redku")
}

fn steam_theme_ready() -> bool {
    let home = std::env::var("HOME").unwrap_or_default();
    if home.is_empty() {
        return false;
    }
    Path::new(&home)
        .join(".steam")
        .join("steam")
        .join("steamui")
        .is_dir()
}

/// Overlays a JSON object onto `cfg` the way Go's `json.Unmarshal`
/// into a pre-filled struct does: omitted keys keep their values, and
/// a `templates` object merges per app into the existing roster.
/// `null` leaves a scalar untouched and (Go's nil map, which the next
/// load re-defaults) resets the roster to the defaults.
fn apply_config_patch(cfg: &mut MatugenConfig, patch: &Map<String, Value>) -> Result<(), String> {
    for (key, value) in patch {
        match key.as_str() {
            "mode" | "prefer" | "schemeType" => {
                if value.is_null() {
                    continue;
                }
                let Some(text) = value.as_str() else {
                    return Err(format!("json: cannot unmarshal value into {key}"));
                };
                match key.as_str() {
                    "mode" => cfg.mode = text.to_string(),
                    "prefer" => cfg.prefer = text.to_string(),
                    _ => cfg.scheme_type = text.to_string(),
                }
            }
            "contrast" | "lightnessDark" | "lightnessLight" => {
                if value.is_null() {
                    continue;
                }
                let Some(number) = value.as_f64() else {
                    return Err(format!("json: cannot unmarshal value into {key}"));
                };
                match key.as_str() {
                    "contrast" => cfg.contrast = number,
                    "lightnessDark" => cfg.lightness_dark = number,
                    _ => cfg.lightness_light = number,
                }
            }
            "sourceColorIndex" => {
                if value.is_null() {
                    continue;
                }
                let Some(number) = value.as_i64() else {
                    return Err("json: cannot unmarshal value into sourceColorIndex".to_string());
                };
                cfg.source_color_index = number;
            }
            "themeRyokuApps" => {
                if value.is_null() {
                    continue;
                }
                let Some(flag) = value.as_bool() else {
                    return Err("json: cannot unmarshal value into themeRyokuApps".to_string());
                };
                cfg.theme_ryoku_apps = flag;
            }
            "templates" => {
                if value.is_null() {
                    cfg.templates = default_matugen_config().templates;
                    continue;
                }
                let Some(apps) = value.as_object() else {
                    return Err("json: cannot unmarshal value into templates".to_string());
                };
                for (app, enabled) in apps {
                    let Some(flag) = enabled.as_bool() else {
                        return Err(format!("json: cannot unmarshal value into templates.{app}"));
                    };
                    cfg.templates.insert(app.clone(), flag);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn load_matugen_config() -> MatugenConfig {
    let mut cfg = default_matugen_config();
    let stored = read_json_map(&matugen_config_path());
    // Go ignores the unmarshal error; keys applied before it stand.
    let _ = apply_config_patch(&mut cfg, &stored);
    if cfg.templates.is_empty() {
        cfg.templates = default_matugen_config().templates;
    }
    cfg
}

fn save_matugen_config(cfg: &MatugenConfig) -> Result<(), String> {
    // Struct order with Go float rendering (0, not 0.0) to match Go's
    // MarshalIndent bytes on disk.
    let text = render_matugen_pretty(cfg);
    crate::desktop::atomic_write_bytes(&matugen_config_path(), text.as_bytes(), 0o644)
}

fn go_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn render_matugen_pretty(cfg: &MatugenConfig) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"mode\": {},\n", quoted(&cfg.mode)));
    out.push_str(&format!("  \"contrast\": {},\n", go_number(cfg.contrast)));
    out.push_str(&format!(
        "  \"lightnessDark\": {},\n",
        go_number(cfg.lightness_dark)
    ));
    out.push_str(&format!(
        "  \"lightnessLight\": {},\n",
        go_number(cfg.lightness_light)
    ));
    out.push_str(&format!("  \"prefer\": {},\n", quoted(&cfg.prefer)));
    out.push_str(&format!(
        "  \"schemeType\": {},\n",
        quoted(&cfg.scheme_type)
    ));
    out.push_str(&format!(
        "  \"sourceColorIndex\": {},\n",
        cfg.source_color_index
    ));
    out.push_str(&format!(
        "  \"themeRyokuApps\": {},\n",
        if cfg.theme_ryoku_apps {
            "true"
        } else {
            "false"
        }
    ));
    if cfg.templates.is_empty() {
        out.push_str("  \"templates\": {}\n");
    } else {
        out.push_str("  \"templates\": {\n");
        let count = cfg.templates.len();
        for (index, (name, enabled)) in cfg.templates.iter().enumerate() {
            let comma = if index + 1 < count { "," } else { "" };
            out.push_str(&format!(
                "    {}: {}{comma}\n",
                quoted(name),
                if *enabled { "true" } else { "false" }
            ));
        }
        out.push_str("  }\n");
    }
    out.push('}');
    out
}

pub fn run_matugen_cmd(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(verb) = args.first().map(String::as_str) else {
        return print_json(out, &load_matugen_config());
    };
    match verb {
        "get" => print_json(out, &load_matugen_config()),
        "set" => {
            let Some(raw) = args.get(1) else {
                return Err("matugen set requires JSON argument".to_string());
            };
            // Merge onto what is stored, never onto a zero struct: the
            // caller sends the knobs its page owns, and a key it omits
            // (themeRyokuApps, the roster) would otherwise be written
            // as the zero value and silently turn app theming off.
            let mut cfg = load_matugen_config();
            let patch: Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
            match &patch {
                Value::Object(map) => apply_config_patch(&mut cfg, map)?,
                Value::Null => {}
                _ => {
                    return Err("json: cannot unmarshal value into matugen config".to_string());
                }
            }
            // Persist knobs only; the daemon renders on this write.
            save_matugen_config(&cfg)
        }
        "render-apps" => {
            if let Some(pal) =
                crate::desktop::schemes::read_palette(&ryoku_cache_dir().join("colors.json"))
            {
                let cfg = load_matugen_config();
                render_active_templates(&cfg, &pal);
            }
            Ok(())
        }
        other => Err(format!("unknown matugen subcommand {other:?}")),
    }
}

fn hex_to_rgb(hex: &str) -> (i64, i64, i64) {
    let stripped = hex.strip_prefix('#').unwrap_or(hex);
    let bytes = stripped.as_bytes();
    if bytes.len() == 6 {
        let pair = |i: usize| {
            i64::from_str_radix(std::str::from_utf8(&bytes[i..i + 2]).unwrap_or(""), 16)
                .unwrap_or(0)
        };
        return (pair(0), pair(2), pair(4));
    }
    (0, 0, 0)
}

/// Light or dark from the surface luma, for templates that pick a
/// default look.
fn palette_mode(pal: &BTreeMap<String, String>) -> String {
    let mut bg: &str = pal.get("surface").map(String::as_str).unwrap_or("");
    if bg.is_empty() {
        bg = pal.get("background").map(String::as_str).unwrap_or("");
    }
    let (r, g, b) = hex_to_rgb(bg);
    if 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64 >= 127.5 {
        "light".to_string()
    } else {
        "dark".to_string()
    }
}

fn palette_put(carrier: &mut Map<String, Value>, name: &str, hex: &str) {
    if hex.is_empty() {
        return;
    }
    let stripped = hex.strip_prefix('#').unwrap_or(hex);
    let (r, g, b) = hex_to_rgb(hex);
    let rgb = format!("{r}, {g}, {b}");
    let color_obj = {
        let mut obj = Map::new();
        obj.insert("hex".to_string(), Value::String(hex.to_string()));
        obj.insert(
            "hex_stripped".to_string(),
            Value::String(stripped.to_string()),
        );
        obj.insert("red".to_string(), Value::String(r.to_string()));
        obj.insert("green".to_string(), Value::String(g.to_string()));
        obj.insert("blue".to_string(), Value::String(b.to_string()));
        obj.insert("rgb".to_string(), Value::String(rgb.clone()));
        obj
    };
    let mut entry = Map::new();
    entry.insert("default".to_string(), Value::Object(color_obj.clone()));
    entry.insert("dark".to_string(), Value::Object(color_obj.clone()));
    entry.insert("light".to_string(), Value::Object(color_obj.clone()));
    entry.insert("hex".to_string(), Value::String(hex.to_string()));
    entry.insert(
        "hex_stripped".to_string(),
        Value::String(stripped.to_string()),
    );
    entry.insert("red".to_string(), Value::String(r.to_string()));
    entry.insert("green".to_string(), Value::String(g.to_string()));
    entry.insert("blue".to_string(), Value::String(b.to_string()));
    entry.insert("rgb".to_string(), Value::String(rgb));
    carrier.insert(name.to_string(), Value::Object(entry));
}

fn palette_carrier(pal: &BTreeMap<String, String>) -> Map<String, Value> {
    let mut carrier = Map::new();
    for (name, hex) in pal {
        palette_put(&mut carrier, name, hex);
        let argb = format!("#ff{}", hex.strip_prefix('#').unwrap_or(hex));
        palette_put(&mut carrier, &format!("{name}_argb"), &argb);
    }
    // A palette may carry only the base16 slots (the light/dark/mono
    // fixed schemes and rice-locked palettes), but the app templates
    // (discord, steam, zed, ghostty, obs, telegram, heroic, micro,
    // cava, papirus) speak Material 3 role names. Map base16 -> M3
    // roles so those templates resolve -- otherwise one unresolved
    // role aborts the whole render and every app freezes on the last
    // theme. Only fill roles the palette did not already define, so a
    // real M3 palette is never overwritten.
    let pick = |keys: &[&str]| -> &str {
        for key in keys {
            if let Some(value) = pal.get(*key) {
                if !value.is_empty() {
                    return value;
                }
            }
        }
        ""
    };
    let accent = pick(&["color4", "foreground"]).to_string();
    let bg = pick(&["background", "color0"]).to_string();
    let fg = pick(&["foreground", "color15", "color7"]).to_string();
    let dim = pick(&["color0", "background"]).to_string();
    let muted = pick(&["color8", "color0"]).to_string();
    let subtle = pick(&["color7", "foreground"]).to_string();
    let secondary = pick(&["color6", "color4"]).to_string();
    let tertiary = pick(&["color5", "color2"]).to_string();
    let error = pick(&["color1", "color9"]).to_string();
    let roles: Vec<(&str, String)> = vec![
        ("primary", accent.clone()),
        ("on_primary", bg.clone()),
        ("primary_container", accent.clone()),
        ("on_primary_container", fg.clone()),
        ("primary_fixed", accent.clone()),
        ("primary_fixed_dim", accent.clone()),
        ("inverse_primary", accent.clone()),
        ("secondary", secondary.clone()),
        ("on_secondary", bg.clone()),
        ("secondary_container", dim.clone()),
        ("on_secondary_container", fg.clone()),
        ("secondary_fixed", secondary.clone()),
        ("secondary_fixed_dim", secondary.clone()),
        ("tertiary", tertiary.clone()),
        ("on_tertiary", bg.clone()),
        ("tertiary_container", dim.clone()),
        ("on_tertiary_container", fg.clone()),
        ("on_primary_fixed", bg.clone()),
        ("on_primary_fixed_variant", bg.clone()),
        ("on_secondary_fixed", bg.clone()),
        ("on_secondary_fixed_variant", bg.clone()),
        ("tertiary_fixed", tertiary.clone()),
        ("tertiary_fixed_dim", tertiary.clone()),
        ("on_tertiary_fixed", bg.clone()),
        ("on_tertiary_fixed_variant", bg.clone()),
        ("surface_tint", accent.clone()),
        ("surface", bg.clone()),
        ("on_surface", fg.clone()),
        ("on_surface_variant", subtle.clone()),
        ("on_background", fg.clone()),
        ("surface_dim", dim.clone()),
        ("surface_bright", muted.clone()),
        ("surface_variant", dim.clone()),
        ("surface_container", dim.clone()),
        ("surface_container_lowest", bg.clone()),
        ("surface_container_low", dim.clone()),
        ("surface_container_high", muted.clone()),
        ("surface_container_highest", muted.clone()),
        ("error", error.clone()),
        ("on_error", bg.clone()),
        ("error_container", error.clone()),
        ("on_error_container", fg.clone()),
        ("outline", muted.clone()),
        ("outline_variant", dim.clone()),
        ("inverse_surface", fg.clone()),
        ("inverse_on_surface", bg.clone()),
        ("scrim", "#000000".to_string()),
        ("shadow", "#000000".to_string()),
    ];
    for (name, hex) in &roles {
        if carrier.contains_key(*name) || hex.is_empty() {
            continue;
        }
        palette_put(&mut carrier, name, hex);
        let argb = format!("#ff{}", hex.strip_prefix('#').unwrap_or(hex));
        palette_put(&mut carrier, &format!("{name}_argb"), &argb);
    }
    if let Some(foreground) = pal.get("foreground") {
        palette_put(&mut carrier, "cursor", foreground);
    } else if let Some(on_surface) = pal.get("on_surface") {
        palette_put(&mut carrier, "cursor", on_surface);
    }
    carrier
}

/// Resolves the shipped `~/.config`, `~/.cache` and `~/.local/share`
/// paths against the XDG dirs: matugen expands `~` to `$HOME` only,
/// so a session that points an XDG variable elsewhere would
/// otherwise look in the wrong place.
fn expand_matugen_home(toml: &str) -> String {
    toml.replace(
        "~/.config/",
        &format!("{}/", config_home().to_string_lossy()),
    )
    .replace("~/.cache/", &format!("{}/", cache_home().to_string_lossy()))
    .replace(
        "~/.local/share/",
        &format!("{}/", data_home().to_string_lossy()),
    )
}

fn run_matugen(cfg: &Path, carrier: &Path) {
    let cfg_text = cfg.to_string_lossy().into_owned();
    let carrier_text = carrier.to_string_lossy().into_owned();
    if let Err(err) =
        crate::privileged::run_capture("matugen", &["-c", &cfg_text, "json", &carrier_text])
    {
        eprintln!("matugen: {err}");
    }
}

fn write_file_0644(path: &Path, bytes: &[u8]) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .open(path)
    {
        let _ = file.write_all(bytes);
    }
}

/// Generates matugen configs for enabled templates.
fn render_active_templates(cfg: &MatugenConfig, pal: &BTreeMap<String, String>) {
    let matugen_dir = config_home().join("matugen");
    let cache_dir = ryoku_cache_dir();
    let _ = std::fs::create_dir_all(&cache_dir);
    let home = home_dir();
    let data = data_home();

    let target_dirs: Vec<PathBuf> = vec![
        config_home().join("kitty"),
        config_home().join("qt6ct").join("colors"),
        config_home().join("qt5ct").join("colors"),
        config_home().join("gtk-3.0"),
        config_home().join("vesktop").join("themes"),
        config_home().join("equibop").join("themes"),
        config_home().join("obs-studio").join("themes"),
        config_home().join("zed").join("themes"),
        config_home().join("heroic").join("store").join("styles"),
        data.join("TelegramDesktop").join("tdata"),
        config_home().join("cava"),
        config_home().join("fish").join("conf.d"),
        config_home().join("yazi"),
        config_home().join("ghostty"),
        config_home().join("micro").join("colorschemes"),
        cache_home().join("matugen"),
    ];
    for dir in &target_dirs {
        let _ = std::fs::create_dir_all(dir);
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

    let carrier_path = cache_dir.join("matugen-carrier.json");
    let mut carrier = Map::new();
    carrier.insert("colors".to_string(), Value::Object(palette_carrier(pal)));
    carrier.insert("mode".to_string(), Value::String(palette_mode(pal)));
    if atomic_write_json(&carrier_path, &Value::Object(carrier), 0o644).is_err() {
        return;
    }

    // Always render core surface.
    if let Ok(core) = std::fs::read_to_string(matugen_dir.join("config.toml")) {
        let active_core = cache_dir.join("active-config.toml");
        write_file_0644(&active_core, expand_matugen_home(&core).as_bytes());
        run_matugen(&active_core, &carrier_path);
    }

    // Filter apps.toml entries based on cfg.templates.
    let Ok(content) = std::fs::read_to_string(matugen_dir.join("apps.toml")) else {
        return;
    };
    let sections: Vec<&str> = content.split("\n[").collect();
    let mut active_sections: Vec<String> = Vec::new();
    for (i, sec) in sections.iter().enumerate() {
        let sec_str = if i > 0 {
            format!("[{sec}")
        } else {
            (*sec).to_string()
        };
        let trimmed = sec_str.trim();
        if trimmed.starts_with("[config]") || trimmed.starts_with("[config\n") {
            active_sections.push(sec_str);
            continue;
        }
        if trimmed.starts_with("[templates.") {
            if let Some(header_end) = trimmed.find(']') {
                if header_end > 11 {
                    let app_name = &trimmed[11..header_end];
                    let mut group_key = app_name;
                    match app_name {
                        "gtk3" | "gtk4" => group_key = "gtk",
                        "vesktop" | "equibop" => group_key = "discord",
                        _ => {}
                    }
                    if app_name == "steam" && !steam_theme_ready() {
                        continue;
                    }
                    match cfg.templates.get(group_key) {
                        None => active_sections.push(sec_str),
                        Some(true) => active_sections.push(sec_str),
                        Some(false) => {}
                    }
                }
            }
        }
    }

    let active_apps_toml = cache_dir.join("active-apps.toml");
    write_file_0644(
        &active_apps_toml,
        expand_matugen_home(&active_sections.join("\n")).as_bytes(),
    );
    run_matugen(&active_apps_toml, &carrier_path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, &str)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }

        fn set_os(vars: &[(&'static str, OsString)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn matugen_default_config_is_pinned() {
        let cfg = default_matugen_config();
        assert_eq!(cfg.mode, "smart");
        assert_eq!(cfg.contrast, 0.0);
        assert_eq!(cfg.lightness_dark, 0.0);
        assert_eq!(cfg.lightness_light, 0.0);
        assert_eq!(cfg.prefer, "saturation");
        assert_eq!(cfg.scheme_type, "scheme-tonal-spot");
        assert_eq!(cfg.source_color_index, 0);
        assert!(cfg.theme_ryoku_apps);
        // The 24 keys pinned in matugen.go.
        assert_eq!(cfg.templates.len(), 24);
        for name in [
            "btop",
            "qt",
            "gtk",
            "discord",
            "obs",
            "zed",
            "heroic",
            "hyprland",
            "telegram",
            "steam",
            "kitty",
            "cava",
            "fish",
            "yazi",
            "ghostty",
            "micro",
            "papirus",
            "obsidian",
            "zathura",
            "alacritty",
            "tmux",
            "sidra",
            "ryotunes",
            "zapfast",
        ] {
            assert_eq!(cfg.templates.get(name), Some(&true), "{name}");
        }
    }

    #[test]
    fn matugen_set_merges_onto_stored_config() {
        let _lock = crate::test_support::env_lock();
        let dir = TempDir::new("matugen-set");
        let _env = EnvGuard::set(&[("XDG_CONFIG_HOME", dir.path().to_str().unwrap())]);
        // Stored config from an earlier save.
        dir.write(
            "redku/matugen.json",
            br#"{"mode":"light","prefer":"vibrant","themeRyokuApps":true,"templates":{"steam":false}}"#,
        );
        let mut sink: Vec<u8> = Vec::new();
        run_matugen_cmd(
            &[
                "set".to_string(),
                r#"{"contrast":0.5,"themeRyokuApps":false}"#.to_string(),
            ],
            &mut sink,
        )
        .unwrap();
        let cfg = load_matugen_config();
        assert_eq!(cfg.mode, "light", "omitted keys keep stored values");
        assert_eq!(cfg.prefer, "vibrant");
        assert!(!cfg.theme_ryoku_apps);
        assert_eq!(cfg.contrast, 0.5);
        assert_eq!(cfg.scheme_type, "scheme-tonal-spot");
        assert_eq!(cfg.templates.get("steam"), Some(&false));
        assert_eq!(cfg.templates.get("kitty"), Some(&true), "roster survives");

        // get prints the stored config as JSON.
        let mut out: Vec<u8> = Vec::new();
        run_matugen_cmd(&["get".to_string()], &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["mode"], "light");
        assert_eq!(value["themeRyokuApps"], false);
        assert_eq!(value["templates"]["steam"], false);

        // Errors: missing argument, bad JSON, unknown subcommand.
        assert_eq!(
            run_matugen_cmd(&["set".to_string()], &mut Vec::new()).unwrap_err(),
            "matugen set requires JSON argument"
        );
        assert!(
            run_matugen_cmd(&["set".to_string(), "{oops".to_string()], &mut Vec::new()).is_err()
        );
        assert_eq!(
            run_matugen_cmd(&["bogus".to_string()], &mut Vec::new()).unwrap_err(),
            "unknown matugen subcommand \"bogus\""
        );
    }

    #[test]
    fn matugen_render_active_templates_follows_xdg_dirs() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("matugen-xdg-home");
        let cfg_home = home.path().join("profile").join(".config");
        let cache_home_dir = home.path().join("profile").join(".cache");
        let bin = TempDir::new("matugen-xdg-bin");
        let log = home.path().join("seen.toml");
        let old_path = std::env::var_os("PATH").unwrap_or_default();
        let mut new_path = bin.path().as_os_str().to_os_string();
        new_path.push(":");
        new_path.push(&old_path);
        let _env = EnvGuard::set_os(&[
            ("HOME", home.path().as_os_str().to_os_string()),
            ("XDG_CONFIG_HOME", cfg_home.as_os_str().to_os_string()),
            ("XDG_CACHE_HOME", cache_home_dir.as_os_str().to_os_string()),
            (
                "XDG_DATA_HOME",
                home.path()
                    .join("profile")
                    .join("data")
                    .as_os_str()
                    .to_os_string(),
            ),
            ("PATH", new_path),
        ]);

        let shim = format!("#!/bin/sh\ncat \"$2\" >> \"{}\"\n", log.display());
        let shim_path = bin.write("matugen", shim.as_bytes());
        std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mg = cfg_home.join("matugen");
        std::fs::create_dir_all(&mg).unwrap();
        let core = "[config]\n\n[templates.kitty]\ninput_path = \"~/.config/matugen/templates/kitty-colors.conf\"\noutput_path = \"~/.config/kitty/current-theme.conf\"\n";
        let apps = "[config]\n\n[templates.gtk3]\ninput_path = \"~/.config/matugen/templates/gtk3-colors.css\"\noutput_path = \"~/.config/gtk-3.0/gtk.css\"\n";
        std::fs::write(mg.join("config.toml"), core).unwrap();
        std::fs::write(mg.join("apps.toml"), apps).unwrap();

        let mut pal = BTreeMap::new();
        pal.insert("primary".to_string(), "#112233".to_string());
        render_active_templates(&default_matugen_config(), &pal);

        let got = std::fs::read_to_string(&log).unwrap();
        for want in [
            format!(
                "input_path = \"{}/matugen/templates/kitty-colors.conf\"",
                cfg_home.display()
            ),
            format!(
                "output_path = \"{}/kitty/current-theme.conf\"",
                cfg_home.display()
            ),
            format!("output_path = \"{}/gtk-3.0/gtk.css\"", cfg_home.display()),
        ] {
            assert!(
                got.contains(&want),
                "matugen was handed a config without {want}:\n{got}"
            );
        }
        assert!(
            !got.contains("~/"),
            "matugen config still has a home-relative path:\n{got}"
        );
    }

    #[test]
    fn matugen_palette_carrier_maps_base16_to_m3_roles() {
        let mut pal = BTreeMap::new();
        pal.insert("background".to_string(), "#101010".to_string());
        pal.insert("foreground".to_string(), "#eeeeee".to_string());
        pal.insert("color4".to_string(), "#88aaff".to_string());
        let carrier = palette_carrier(&pal);
        // Role filled from base16.
        let primary = &carrier["primary"];
        assert_eq!(primary["hex"], "#88aaff");
        assert_eq!(primary["default"]["red"], "136");
        assert_eq!(carrier["primary_argb"]["hex"], "#ff88aaff");
        // A role the palette defines itself is never overwritten.
        let mut pal2 = pal.clone();
        pal2.insert("primary".to_string(), "#010203".to_string());
        assert_eq!(palette_carrier(&pal2)["primary"]["hex"], "#010203");
        assert_eq!(palette_mode(&pal), "dark");
        let mut light = pal.clone();
        light.insert("surface".to_string(), "#ffffff".to_string());
        assert_eq!(palette_mode(&light), "light");
    }
}
