//! Hub persisted state: TOML at `~/.config/redku/hub.toml`. Mirrors
//! `config.go` (defaults-filled load, atomic save).

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub ui: UiConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiConfig {
    pub section: String,
    pub update_interval: String,
    pub advanced: String,
}

impl Default for UiConfig {
    fn default() -> UiConfig {
        UiConfig {
            section: "displays".to_string(),
            update_interval: "daily".to_string(),
            advanced: String::new(),
        }
    }
}

pub fn default_config() -> Config {
    Config::default()
}

pub fn config_path() -> PathBuf {
    paths::config_home().join("redku").join("hub.toml")
}

pub fn normalize_section(section: &str) -> String {
    if section == "bar" || section == "frame" {
        "bar-studio".to_string()
    } else {
        section.to_string()
    }
}

pub fn load_config() -> Config {
    load_config_at(&config_path())
}

fn load_config_at(path: &Path) -> Config {
    let mut config = default_config();
    if let Ok(body) = std::fs::read_to_string(path) {
        // Go unmarshals onto the default-filled struct: keys the file
        // omits keep their defaults.
        if let Ok(table) = body.parse::<toml::Table>() {
            if let Some(ui) = table.get("ui").and_then(toml::Value::as_table) {
                if let Some(section) = ui.get("section").and_then(toml::Value::as_str) {
                    config.ui.section = section.to_string();
                }
                if let Some(interval) = ui.get("update_interval").and_then(toml::Value::as_str) {
                    config.ui.update_interval = interval.to_string();
                }
                if let Some(advanced) = ui.get("advanced").and_then(toml::Value::as_str) {
                    config.ui.advanced = advanced.to_string();
                }
            }
        }
    }
    if config.ui.section != normalize_section(&config.ui.section) {
        config.ui.section = normalize_section(&config.ui.section);
        let _ = save_config_at(&config, path);
    }
    config
}

/// BurntSushi's encoder indents table keys by two spaces; reproduce its
/// bytes for the one table this file carries.
fn render_config(config: &Config) -> String {
    format!(
        "[ui]\n  section = {}\n  update_interval = {}\n  advanced = {}\n",
        toml_string(&config.ui.section),
        toml_string(&config.ui.update_interval),
        toml_string(&config.ui.advanced)
    )
}

fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            other if (other as u32) < 0x20 || other as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub fn save_config(config: &Config) -> Result<(), String> {
    save_config_at(config, &config_path())
}

fn save_config_at(config: &Config, path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let body = render_config(config);
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("hub-{}-{unique}.toml", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        file.write_all(body.as_bytes())
            .map_err(|err| err.to_string())?;
        file.flush().map_err(|err| err.to_string())?;
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

pub fn config_get(key: &str) -> Option<String> {
    let config = load_config();
    match key {
        "section" => Some(config.ui.section),
        "update_interval" => Some(config.ui.update_interval),
        "advanced" => Some(config.ui.advanced),
        _ => None,
    }
}

pub fn config_set(key: &str, value: &str) -> Result<(), String> {
    let mut config = load_config();
    match key {
        "section" => config.ui.section = normalize_section(value),
        "update_interval" => config.ui.update_interval = value.to_string(),
        "advanced" => config.ui.advanced = value.to_string(),
        _ => return Err(format!("unknown config key: {key}")),
    }
    save_config(&config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_normalize() {
        let config = default_config();
        assert_eq!(config.ui.section, "displays");
        assert_eq!(config.ui.update_interval, "daily");
        assert_eq!(normalize_section("bar"), "bar-studio");
        assert_eq!(normalize_section("frame"), "bar-studio");
        assert_eq!(normalize_section("displays"), "displays");
    }

    #[test]
    fn load_fills_defaults_and_round_trips() {
        let dir = crate::test_support::TempDir::new("hub-config");
        let path = dir.path().join("hub.toml");
        let loaded = load_config_at(&path);
        assert_eq!(loaded.ui.section, "displays");
        let mut config = loaded.clone();
        config.ui.section = "gpu".to_string();
        config.ui.advanced = "on".to_string();
        save_config_at(&config, &path).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("[ui]"), "{body}");
        assert!(body.contains("section = \"gpu\""), "{body}");
        let reloaded = load_config_at(&path);
        assert_eq!(reloaded.ui.section, "gpu");
        assert_eq!(
            reloaded.ui.update_interval, "daily",
            "omitted keys keep defaults"
        );
        assert_eq!(reloaded.ui.advanced, "on");
    }

    #[test]
    fn legacy_section_names_rewrite_on_load() {
        let dir = crate::test_support::TempDir::new("hub-config-legacy");
        let path = dir.path().join("hub.toml");
        std::fs::write(&path, "[ui]\nsection = \"bar\"\n").unwrap();
        let loaded = load_config_at(&path);
        assert_eq!(loaded.ui.section, "bar-studio");
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(
            body.contains("bar-studio"),
            "load must persist normalization: {body}"
        );
    }
}
