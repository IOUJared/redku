//! The Displays page backend. Mirrors `outputs.go`: enumeration through the
//! seam, layout apply by temp file, named profiles, and resolution presets.

use std::io::Write;
use std::path::PathBuf;

use redku_wm_protocol::OutputLayout;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize)]
pub struct OutputRow {
    pub name: String,
    pub focused: bool,
    pub disabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub make: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub width: i64,
    pub height: i64,
    pub refresh: i64,
    #[serde(rename = "physicalWidth")]
    pub physical_width: i64,
    pub scale: f64,
    pub x: i64,
    pub y: i64,
    pub transform: i64,
    pub vrr: bool,
    pub mode: String,
    pub modes: Option<Vec<String>>,
    pub mirror: String,
    #[serde(rename = "colorMode")]
    pub color_mode: String,
    #[serde(rename = "sdrBrightness")]
    pub sdr_brightness: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct OutputProfile {
    name: String,
    matches: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct OutputPreset {
    name: String,
    mode: String,
    scale: f64,
}

pub fn run_outputs(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    match args.first().map(String::as_str) {
        None | Some("list") => list_outputs(out),
        Some("apply") => {
            if args.len() < 2 {
                return Err("outputs apply needs a layout JSON".to_string());
            }
            apply_outputs(&args[1], out)
        }
        Some("profiles") => list_profiles(out),
        Some("save") => {
            if args.len() < 3 {
                return Err("outputs save needs a name and a layout JSON".to_string());
            }
            save_profile(&args[1], &args[2], out)
        }
        Some("load") => {
            if args.len() < 2 {
                return Err("outputs load needs a name".to_string());
            }
            load_profile(&args[1], out)
        }
        Some("rm") => {
            if args.len() < 2 {
                return Err("outputs rm needs a name".to_string());
            }
            rm_profile(&args[1], out)
        }
        Some("presets") => list_presets(out),
        Some("preset-save") => {
            if args.len() < 4 {
                return Err("outputs preset-save needs a name, a mode and a scale".to_string());
            }
            save_preset(&args[1], &args[2], &args[3])
        }
        Some("preset-rm") => {
            if args.len() < 2 {
                return Err("outputs preset-rm needs a name".to_string());
            }
            rm_preset(&args[1], out)
        }
        Some(other) => Err(format!("outputs: unknown subcommand {other:?}")),
    }
}

fn desktop_client() -> redku_wm::Client {
    redku_wm::Client::open()
}

fn list_outputs(out: &mut dyn Write) -> Result<(), String> {
    let snap = desktop_client().state().map_err(|err| err.to_string())?;
    let rows: Vec<OutputRow> = snap
        .outputs
        .iter()
        .map(|output| {
            let (mut w, mut h, refresh) = parse_mode_dims(&output.mode);
            if output.mode.is_empty() {
                w = output.width;
                h = output.height;
            }
            OutputRow {
                name: output.name.clone(),
                focused: output.focused,
                disabled: output.disabled,
                make: output.make.clone(),
                model: output.model.clone(),
                width: w,
                height: h,
                refresh,
                physical_width: output.physical_width,
                scale: output.scale,
                x: output.x,
                y: output.y,
                transform: output.transform,
                vrr: output.vrr,
                mode: output.mode.clone(),
                modes: if output.modes.is_empty() {
                    None
                } else {
                    Some(output.modes.clone())
                },
                mirror: output.mirror.clone(),
                color_mode: output.color_mode.clone(),
                sdr_brightness: output.sdr_brightness,
            }
        })
        .collect();
    crate::rice::print_json(out, &serde_json::to_value(&rows).unwrap())
}

fn apply_outputs(raw: &str, out: &mut dyn Write) -> Result<(), String> {
    let layout = parse_layout(raw)?;
    apply_layout(&layout, out)
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn apply_layout(layout: &[OutputLayout], out: &mut dyn Write) -> Result<(), String> {
    let body = serde_json::to_string(layout).map_err(|err| err.to_string())?;
    let unique = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!(
        "redku-outputs-{}-{unique}.json",
        std::process::id()
    ));
    std::fs::write(&temp, body).map_err(|err| err.to_string())?;
    let result = desktop_client()
        .apply_outputs(&temp.display().to_string())
        .map_err(|err| err.to_string());
    let _ = std::fs::remove_file(&temp);
    let report = result?;
    publish_greeter_primary(layout);
    crate::rice::print_json(out, &serde_json::to_value(&report).unwrap())
}

pub fn greeter_primary_path() -> PathBuf {
    match std::env::var("REDKU_GREETER_PRIMARY_FILE") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("/var/lib/redku/greeter-primary"),
    }
}

pub fn publish_greeter_primary(layout: &[OutputLayout]) {
    let mut main: Option<&OutputLayout> = None;
    for candidate in layout {
        if !candidate.enabled {
            continue;
        }
        if candidate.x == 0 && candidate.y == 0 {
            main = Some(candidate);
            break;
        }
        let take = match main {
            None => true,
            Some(current) => {
                candidate.x < current.x || (candidate.x == current.x && candidate.y < current.y)
            }
        };
        if take {
            main = Some(candidate);
        }
    }
    let Some(main) = main else {
        return;
    };
    let _ = std::fs::write(greeter_primary_path(), format!("{}\n", main.name));
}

fn parse_layout(raw: &str) -> Result<Vec<OutputLayout>, String> {
    serde_json::from_str(raw).map_err(|err| format!("outputs: {err}"))
}

fn profiles_dir() -> PathBuf {
    crate::rice::ryoku_config_dir().join("output-profiles")
}

fn presets_dir() -> PathBuf {
    crate::rice::ryoku_config_dir().join("output-presets")
}

fn profile_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("profile name is empty".to_string());
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(format!("invalid profile name {name:?}"));
    }
    Ok(name.to_string())
}

fn save_profile(name: &str, raw: &str, out: &mut dyn Write) -> Result<(), String> {
    let name = profile_name(name)?;
    let layout = parse_layout(raw)?;
    let body = serde_json::to_string(&layout).map_err(|err| err.to_string())?;
    std::fs::create_dir_all(profiles_dir()).map_err(|err| err.to_string())?;
    let path = profiles_dir().join(format!("{name}.json"));
    let before = crate::desktop::snapshot_files(std::slice::from_ref(&path))?;
    crate::rice::atomic_write_bytes(&path, body.as_bytes(), 0o644)?;
    // No re-apply after restore: the provider was handed the layout, not
    // this file, and the old profile was never necessarily live.
    if let Err(err) = apply_layout(&layout, out) {
        if let Err(rerr) = before.restore() {
            return Err(format!("{err}; restore output profile: {rerr}"));
        }
        return Err(err);
    }
    Ok(())
}

fn load_profile(name: &str, out: &mut dyn Write) -> Result<(), String> {
    let layout = read_profile(name)?;
    apply_layout(&layout, out)
}

fn rm_profile(name: &str, out: &mut dyn Write) -> Result<(), String> {
    let name = profile_name(name)?;
    match std::fs::remove_file(profiles_dir().join(format!("{name}.json"))) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.to_string()),
    }
    crate::rice::print_json(out, &serde_json::json!({"removed": true}))
}

fn read_profile(name: &str) -> Result<Vec<OutputLayout>, String> {
    let name = profile_name(name)?;
    let raw = std::fs::read(profiles_dir().join(format!("{name}.json")))
        .map_err(|err| err.to_string())?;
    serde_json::from_slice(&raw).map_err(|err| err.to_string())
}

fn list_profiles(out: &mut dyn Write) -> Result<(), String> {
    let connected = connected_outputs();
    let entries = match std::fs::read_dir(profiles_dir()) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return crate::rice::print_json(out, &serde_json::json!([]));
        }
        Err(err) => return Err(err.to_string()),
    };
    let mut profiles = Vec::new();
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = file_name.strip_suffix(".json") else {
            continue;
        };
        let Ok(layout) = read_profile(name) else {
            continue;
        };
        profiles.push(OutputProfile {
            name: name.to_string(),
            matches: profile_matches(&layout, &connected),
        });
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    crate::rice::print_json(out, &serde_json::to_value(&profiles).unwrap())
}

fn connected_outputs() -> std::collections::HashSet<String> {
    match desktop_client().state() {
        Ok(snap) => snap.outputs.iter().map(|o| o.name.clone()).collect(),
        Err(_) => std::collections::HashSet::new(),
    }
}

fn profile_matches(layout: &[OutputLayout], connected: &std::collections::HashSet<String>) -> bool {
    if layout.is_empty() || connected.is_empty() {
        return false;
    }
    layout.iter().all(|o| connected.contains(&o.name))
}

pub fn parse_mode_dims(mode: &str) -> (i64, i64, i64) {
    if mode.is_empty() {
        return (0, 0, 0);
    }
    let mut refresh = 0;
    let dims = match mode.find('@') {
        Some(at) => {
            if let Ok(freq) = mode[at + 1..].parse::<f64>() {
                refresh = (freq + 0.5) as i64;
            }
            &mode[..at]
        }
        None => mode,
    };
    let (w, h) = match dims.find('x') {
        Some(index) => (
            dims[..index].parse::<i64>().unwrap_or(0),
            dims[index + 1..].parse::<i64>().unwrap_or(0),
        ),
        None => (0, 0),
    };
    (w, h, refresh)
}

fn save_preset(name: &str, mode: &str, scale: &str) -> Result<(), String> {
    let name = profile_name(name)?;
    let (w, h, refresh) = parse_mode_dims(mode);
    if !(320..=16384).contains(&w) || !(200..=16384).contains(&h) || !(20..=480).contains(&refresh)
    {
        return Err(format!("preset mode {mode:?} is out of range"));
    }
    let scale_value: f64 = match scale.parse() {
        Ok(value) if (0.5..=4.0).contains(&value) => value,
        // Go rejects parse failures and out-of-range values alike.
        _ => {
            return Err(format!(
                "preset scale {scale:?} is not a number between 0.5 and 4"
            ))
        }
    };
    let preset = OutputPreset {
        name: name.clone(),
        mode: mode.to_string(),
        scale: scale_value,
    };
    let body = serde_json::to_string(&preset).map_err(|err| err.to_string())?;
    std::fs::create_dir_all(presets_dir()).map_err(|err| err.to_string())?;
    crate::rice::atomic_write_bytes(
        &presets_dir().join(format!("{name}.json")),
        body.as_bytes(),
        0o644,
    )
}

fn rm_preset(name: &str, out: &mut dyn Write) -> Result<(), String> {
    let name = profile_name(name)?;
    match std::fs::remove_file(presets_dir().join(format!("{name}.json"))) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.to_string()),
    }
    crate::rice::print_json(out, &serde_json::json!({"removed": true}))
}

fn list_presets(out: &mut dyn Write) -> Result<(), String> {
    let entries = match std::fs::read_dir(presets_dir()) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return crate::rice::print_json(out, &serde_json::json!([]));
        }
        Err(err) => return Err(err.to_string()),
    };
    let mut presets = Vec::new();
    for entry in entries.flatten() {
        if entry.path().is_dir() {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(name) = file_name.strip_suffix(".json") else {
            continue;
        };
        let Ok(raw) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(mut preset) = serde_json::from_slice::<OutputPreset>(&raw) else {
            continue;
        };
        if preset.mode.is_empty() {
            continue;
        }
        preset.name = name.to_string();
        presets.push(preset);
    }
    presets.sort_by(|a, b| a.name.cmp(&b.name));
    crate::rice::print_json(out, &serde_json::to_value(&presets).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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

    fn layout(name: &str, enabled: bool, x: i64, y: i64) -> OutputLayout {
        OutputLayout {
            name: name.to_string(),
            enabled,
            x,
            y,
            ..OutputLayout::default()
        }
    }

    #[test]
    fn publish_greeter_primary_cases() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("greeter-primary");
        let file = dir.path().join("greeter-primary");
        let _env = EnvSaved::set(&[("REDKU_GREETER_PRIMARY_FILE", &file)]);
        let read = |file: &Path| {
            std::fs::read_to_string(file)
                .map(|body| body.trim().to_string())
                .unwrap_or_default()
        };
        let cases: Vec<(Vec<OutputLayout>, &str)> = vec![
            (
                vec![
                    layout("HDMI-A-1", true, 0, 0),
                    layout("eDP-1", true, 1920, 0),
                ],
                "HDMI-A-1",
            ),
            (
                vec![layout("DP-2", true, 2560, 0), layout("DP-1", true, 1280, 0)],
                "DP-1",
            ),
            (
                vec![layout("DP-9", false, 0, 0), layout("eDP-1", true, 0, 0)],
                "eDP-1",
            ),
            (vec![layout("DP-1", false, 0, 0)], ""),
        ];
        for (candidate, want) in cases {
            let _ = std::fs::remove_file(&file);
            publish_greeter_primary(&candidate);
            assert_eq!(read(&file), want);
        }
    }

    #[test]
    fn resolution_presets_validate_and_round_trip() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("output-presets");
        let _env = EnvSaved::set(&[("XDG_CONFIG_HOME", dir.path()), ("HOME", dir.path())]);
        save_preset("recording", "1280x720@60", "1.25").unwrap();
        let raw = std::fs::read(presets_dir().join("recording.json")).unwrap();
        let preset: OutputPreset = serde_json::from_slice(&raw).unwrap();
        assert_eq!(preset.mode, "1280x720@60");
        assert_eq!(preset.scale, 1.25);
        for (name, mode, scale) in [
            ("../evil", "1280x720@60", "1"),
            ("x", "320x100@60", "1"),
            ("x", "1280x720@10", "1"),
            ("x", "1280x720@60", "4.5"),
            ("x", "1280x720@60", "big"),
        ] {
            assert!(
                save_preset(name, mode, scale).is_err(),
                "accepted {name} {mode} {scale}"
            );
        }
        let mut out: Vec<u8> = Vec::new();
        rm_preset("recording", &mut out).unwrap();
        assert!(!presets_dir().join("recording.json").exists());
        // Removing an absent preset is quiet.
        rm_preset("recording", &mut out).unwrap();
    }

    #[test]
    fn snapshot_restore_puts_profile_files_back() {
        // save_profile snapshots the profile file before writing and
        // restores it when the provider refuses the layout; the helper
        // is exercised directly so no live compositor is involved.
        let dir = crate::test_support::TempDir::new("profile-snapshot");
        let path = dir.path().join("desk.json");
        std::fs::write(&path, "{\"old\":true}").unwrap();
        let before = crate::desktop::snapshot_files(std::slice::from_ref(&path)).unwrap();
        std::fs::write(&path, "{\"new\":true}").unwrap();
        before.restore().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"old\":true}");

        // A profile that did not exist is removed again.
        let fresh = dir.path().join("fresh.json");
        let before = crate::desktop::snapshot_files(std::slice::from_ref(&fresh)).unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        before.restore().unwrap();
        assert!(!fresh.exists());
    }

    #[test]
    fn parse_mode_dims_cases() {
        assert_eq!(parse_mode_dims(""), (0, 0, 0));
        assert_eq!(parse_mode_dims("1920x1080@59.94"), (1920, 1080, 60));
        assert_eq!(parse_mode_dims("2560x1440"), (2560, 1440, 0));
        assert_eq!(parse_mode_dims("garbage"), (0, 0, 0));
        assert_eq!(parse_mode_dims("1280x720@60x"), (1280, 720, 0));
    }

    #[test]
    fn profile_name_and_matches() {
        assert!(profile_name(" desk ").unwrap() == "desk");
        assert!(profile_name("").is_err());
        assert!(profile_name("a/b").is_err());
        assert!(profile_name("..").is_err());
        let connected: std::collections::HashSet<String> =
            ["DP-1".to_string()].into_iter().collect();
        assert!(profile_matches(&[layout("DP-1", true, 0, 0)], &connected));
        assert!(!profile_matches(
            &[layout("HDMI-1", true, 0, 0)],
            &connected
        ));
        assert!(!profile_matches(&[], &connected));
        assert!(!profile_matches(
            &[layout("DP-1", true, 0, 0)],
            &std::collections::HashSet::new()
        ));
    }
}
