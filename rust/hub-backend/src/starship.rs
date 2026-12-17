//! Starship prompt layouts and palettes. Mirrors
//! `ryoku/hub/backend/starship.go`.
//!
//! `set` copies a layout file byte-exact to `~/.config/starship.toml`
//! after TOML validation; a wallpaper palette composes a
//! `[palettes.wallpaper]` section without touching the layout bytes
//! outside it. TOML is only ever parsed to validate, never
//! re-encoded.

use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::desktop::{atomic_write_bytes, must_json, print_json, read_json_map};
use crate::paths::config_home;

const DEFAULT_STARSHIP_LAYOUT: &str = "pill";
const DEFAULT_STARSHIP_PALETTE: &str = "fixed";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarshipState {
    pub layout: String,
    pub palette: String,
}

impl Default for StarshipState {
    fn default() -> StarshipState {
        StarshipState {
            layout: DEFAULT_STARSHIP_LAYOUT.to_string(),
            palette: DEFAULT_STARSHIP_PALETTE.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarshipLayout {
    pub id: String,
}

/// `^[a-z0-9]+(?:-[a-z0-9]+)*$` without a regex dependency.
fn starship_layout_id_valid(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    id.split('-').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    })
}

fn starship_layouts_dir() -> PathBuf {
    match std::env::var_os("REDKU_STARSHIP_LAYOUTS") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => config_home().join("starship").join("layouts"),
    }
}

fn starship_config_path() -> PathBuf {
    config_home().join("starship.toml")
}

fn starship_palette_path() -> PathBuf {
    config_home().join("starship").join("redku-colors.toml")
}

fn starship_state_path() -> PathBuf {
    config_home().join("redku").join("starship.json")
}

fn starship_layout_path(id: &str) -> PathBuf {
    starship_layouts_dir().join(format!("{id}.toml"))
}

pub fn read_starship_state() -> StarshipState {
    let mut state = StarshipState::default();
    let stored = read_json_map(&starship_state_path());
    if let Some(layout) = stored.get("layout").and_then(Value::as_str) {
        state.layout = layout.to_string();
    }
    if let Some(palette) = stored.get("palette").and_then(Value::as_str) {
        state.palette = palette.to_string();
    }
    if !starship_layout_id_valid(&state.layout) {
        state.layout = DEFAULT_STARSHIP_LAYOUT.to_string();
    }
    if state.palette != "fixed" && state.palette != "wallpaper" {
        state.palette = DEFAULT_STARSHIP_PALETTE.to_string();
    }
    if std::fs::metadata(starship_layout_path(&state.layout)).is_err() {
        state.layout = DEFAULT_STARSHIP_LAYOUT.to_string();
    }
    state
}

fn list_starship_layouts() -> Result<Vec<StarshipLayout>, String> {
    let entries = std::fs::read_dir(starship_layouts_dir())
        .map_err(|err| format!("read Starship layouts: {err}"))?;
    let mut layouts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| format!("read Starship layouts: {err}"))?;
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // filepath.Ext(name) == ".toml"
        let Some(dot) = name.rfind('.') else {
            continue;
        };
        if &name[dot..] != ".toml" {
            continue;
        }
        let id = &name[..dot];
        if starship_layout_id_valid(id) {
            layouts.push(StarshipLayout { id: id.to_string() });
        }
    }
    layouts.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(layouts)
}

fn validate_starship_toml(data: &str) -> Result<(), String> {
    toml::from_str::<toml::Value>(data)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

fn read_starship_layout(id: &str) -> Result<Vec<u8>, String> {
    if !starship_layout_id_valid(id) {
        return Err(format!("invalid Starship layout {id:?}"));
    }
    let bytes = std::fs::read(starship_layout_path(id))
        .map_err(|err| format!("read Starship layout {id:?}: {err}"))?;
    validate_starship_toml(&String::from_utf8_lossy(&bytes))
        .map_err(|err| format!("parse Starship layout {id:?}: {err}"))?;
    Ok(bytes)
}

/// Go's `strings.SplitAfter(s, "\n")`: a trailing empty piece when
/// `s` ends with the separator (or is empty) is included.
fn split_after_newline(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, byte) in s.bytes().enumerate() {
        if byte == b'\n' {
            parts.push(&s[start..=index]);
            start = index + 1;
        }
    }
    parts.push(&s[start..]);
    parts
}

fn compose_starship_wallpaper(layout: &[u8], palette: &[u8]) -> Result<Vec<u8>, String> {
    let palette_text = String::from_utf8_lossy(palette).into_owned();
    validate_starship_toml(&palette_text)
        .map_err(|err| format!("parse Starship wallpaper palette: {err}"))?;
    let layout_text = String::from_utf8_lossy(layout).into_owned();
    let mut out = String::new();
    let mut in_palette = false;
    let mut replaced_palette = false;
    for line in split_after_newline(&layout_text) {
        let trimmed = line.strip_suffix('\n').unwrap_or(line).trim();
        if trimmed.starts_with("[palettes.") && trimmed.ends_with(']') {
            in_palette = true;
            continue;
        }
        if in_palette {
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_palette = false;
            } else {
                continue;
            }
        }
        if !replaced_palette && trimmed.starts_with("palette") && trimmed.contains('=') {
            out.push_str("palette = \"wallpaper\"\n");
            replaced_palette = true;
            continue;
        }
        out.push_str(line);
    }
    if !replaced_palette {
        return Err("Starship layout has no named palette".to_string());
    }
    let body = format!(
        "{}\n\n{}\n",
        out.trim_end_matches('\n'),
        palette_text.trim()
    );
    validate_starship_toml(&body).map_err(|err| format!("compose Starship config: {err}"))?;
    Ok(body.into_bytes())
}

fn render_starship(state: &StarshipState) -> Result<Vec<u8>, String> {
    let layout = read_starship_layout(&state.layout)?;
    if state.palette == "fixed" {
        return Ok(layout);
    }
    let palette_path = starship_palette_path();
    let palette = std::fs::read(&palette_path).map_err(|err| {
        format!(
            "read Starship wallpaper palette: open {}: {}",
            palette_path.display(),
            go_io_error(&err)
        )
    })?;
    compose_starship_wallpaper(&layout, &palette)
}

fn apply_starship(state: &StarshipState, persist: bool) -> Result<(), String> {
    let bytes = render_starship(state)?;
    let paths = [starship_config_path(), starship_state_path()];
    let before = crate::desktop::snapshot_files(&paths)?;
    atomic_write_bytes(&starship_config_path(), &bytes, 0o644)
        .map_err(|err| format!("write Starship config: {err}"))?;
    if !persist {
        return Ok(());
    }
    let value = serde_json::to_value(state).map_err(|err| err.to_string())?;
    let mut state_bytes = must_json(&value);
    state_bytes.push(b'\n');
    if let Err(err) = atomic_write_bytes(&starship_state_path(), &state_bytes, 0o644) {
        return match before.restore() {
            Ok(()) => Err(err),
            Err(rerr) => Err(format!("{err}; restore Starship config: {rerr}")),
        };
    }
    Ok(())
}

pub fn run_starship(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(verb) = args.first().map(String::as_str) else {
        return Err("starship needs list|get|set|palette".to_string());
    };
    match verb {
        "list" => {
            if args.len() != 1 {
                return Err("starship list takes no arguments".to_string());
            }
            let layouts = list_starship_layouts()?;
            print_json(out, &layouts)
        }
        "get" => {
            if args.len() != 1 {
                return Err("starship get takes no arguments".to_string());
            }
            print_json(out, &read_starship_state())
        }
        "set" => {
            if args.len() != 2 {
                return Err("starship set needs a layout id".to_string());
            }
            let mut state = read_starship_state();
            state.layout = args[1].clone();
            apply_starship(&state, true)
        }
        "palette" => {
            if args.len() != 2 || (args[1] != "fixed" && args[1] != "wallpaper") {
                return Err("starship palette needs fixed or wallpaper".to_string());
            }
            let mut state = read_starship_state();
            state.palette = args[1].clone();
            apply_starship(&state, true)
        }
        "refresh" => {
            if args.len() != 1 {
                return Err("starship refresh takes no arguments".to_string());
            }
            let state = read_starship_state();
            if state.palette == DEFAULT_STARSHIP_PALETTE {
                return Ok(());
            }
            apply_starship(&state, false)
        }
        other => Err(format!("unknown starship subcommand: {other}")),
    }
}

/// Go io error text for the common errno kinds ("no such file or
/// directory" where Rust prints "No such file or directory (os error 2)").
fn go_io_error(err: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::NotFound => "no such file or directory".to_string(),
        ErrorKind::PermissionDenied => "permission denied".to_string(),
        ErrorKind::AlreadyExists => "file exists".to_string(),
        _ => err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::ffi::OsString;
    use std::path::Path;

    const STARSHIP_TEST_LAYOUT: &str = r##"add_newline = false
palette = "mythos"
format = "$directory$character"

[palettes.mythos]
dir_bg = "#111111"
dir_fg = "#eeeeee"
crimson = "#ff0000"

[directory]
style = "fg:dir_fg bg:dir_bg"

[character]
success_symbol = "[λ](fg:dir_fg)"
error_symbol = "[λ](fg:crimson)"
"##;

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

    fn setup_starship_test(label: &str) -> (TempDir, EnvGuard) {
        let config = TempDir::new(label);
        let layouts = config.path().join("layouts");
        std::fs::create_dir_all(&layouts).unwrap();
        std::fs::write(layouts.join("pill.toml"), STARSHIP_TEST_LAYOUT).unwrap();
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", config.path().to_str().unwrap()),
            ("REDKU_STARSHIP_LAYOUTS", layouts.to_str().unwrap()),
        ]);
        (config, guard)
    }

    fn write_wallpaper_palette(config: &Path, dir_fg: &str) {
        let palette_path = config.join("starship").join("redku-colors.toml");
        std::fs::create_dir_all(palette_path.parent().unwrap()).unwrap();
        let body = format!(
            "[palettes.wallpaper]\ndir_bg = \"#222222\"\ndir_fg = \"{dir_fg}\"\ncrimson = \"#ff0000\"\n"
        );
        std::fs::write(&palette_path, body).unwrap();
    }

    #[test]
    fn starship_fixed_layout_is_copied_exactly() {
        let _lock = crate::test_support::env_lock();
        let (config, _env) = setup_starship_test("starship-fixed");
        let state = StarshipState {
            layout: "pill".to_string(),
            palette: "fixed".to_string(),
        };
        apply_starship(&state, true).unwrap();
        let got = std::fs::read(config.path().join("starship.toml")).unwrap();
        assert_eq!(got, STARSHIP_TEST_LAYOUT.as_bytes());
        assert_eq!(read_starship_state(), state);
    }

    #[test]
    fn starship_wallpaper_palette_composes_without_changing_layout() {
        let _lock = crate::test_support::env_lock();
        let (config, _env) = setup_starship_test("starship-wallpaper");
        write_wallpaper_palette(config.path(), "#abcdef");
        apply_starship(
            &StarshipState {
                layout: "pill".to_string(),
                palette: "wallpaper".to_string(),
            },
            true,
        )
        .unwrap();
        let got = std::fs::read_to_string(config.path().join("starship.toml")).unwrap();
        for want in [
            "palette = \"wallpaper\"",
            "[palettes.wallpaper]",
            "dir_fg = \"#abcdef\"",
            "[directory]",
            "success_symbol = \"[λ](fg:dir_fg)\"",
        ] {
            assert!(
                got.contains(want),
                "composed config missing {want:?}:\n{got}"
            );
        }
        assert!(
            !got.contains("[palettes.mythos]") && !got.contains("#111111"),
            "fixed palette leaked into wallpaper config:\n{got}"
        );
        let layouts = std::env::var_os("REDKU_STARSHIP_LAYOUTS").unwrap();
        let original = std::fs::read_to_string(Path::new(&layouts).join("pill.toml")).unwrap();
        assert_eq!(original, STARSHIP_TEST_LAYOUT, "source layout was modified");
    }

    #[test]
    fn starship_rejects_unknown_and_traversal_layouts() {
        let _lock = crate::test_support::env_lock();
        let (_config, _env) = setup_starship_test("starship-rejects");
        for id in ["missing", "../pill", "Pill"] {
            assert!(
                read_starship_layout(id).is_err(),
                "read_starship_layout({id:?}) succeeded"
            );
        }
        assert_eq!(
            read_starship_layout("../pill").unwrap_err(),
            "invalid Starship layout \"../pill\""
        );
        assert_eq!(
            read_starship_layout("Pill").unwrap_err(),
            "invalid Starship layout \"Pill\""
        );
        assert!(
            read_starship_layout("missing")
                .unwrap_err()
                .starts_with("read Starship layout \"missing\": "),
            "missing layout error"
        );
        // The run path rejects with the same errors and takes no
        // arguments beyond the id.
        let mut sink: Vec<u8> = Vec::new();
        assert!(run_starship(&["set".to_string(), "../pill".to_string()], &mut sink).is_err());
        assert_eq!(
            run_starship(&[], &mut sink).unwrap_err(),
            "starship needs list|get|set|palette"
        );
        assert_eq!(
            run_starship(&["list".to_string(), "extra".to_string()], &mut sink).unwrap_err(),
            "starship list takes no arguments"
        );
        assert_eq!(
            run_starship(&["bogus".to_string()], &mut sink).unwrap_err(),
            "unknown starship subcommand: bogus"
        );
    }

    #[test]
    fn starship_list_is_sorted_and_filters_other_files() {
        let _lock = crate::test_support::env_lock();
        let (_config, _env) = setup_starship_test("starship-list");
        let layouts_dir = PathBuf::from(std::env::var_os("REDKU_STARSHIP_LAYOUTS").unwrap());
        std::fs::write(layouts_dir.join("lean.toml"), STARSHIP_TEST_LAYOUT).unwrap();
        std::fs::write(layouts_dir.join("notes.txt"), b"ignore").unwrap();
        // An invalid id and a directory named like a layout are skipped.
        std::fs::write(layouts_dir.join("Bad.toml"), STARSHIP_TEST_LAYOUT).unwrap();
        std::fs::create_dir_all(layouts_dir.join("folder.toml")).unwrap();

        let layouts = list_starship_layouts().unwrap();
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].id, "lean");
        assert_eq!(layouts[1].id, "pill");

        let mut out: Vec<u8> = Vec::new();
        run_starship(&["list".to_string()], &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed[0]["id"], "lean");
        assert_eq!(parsed[1]["id"], "pill");
    }

    #[test]
    fn starship_refresh_tracks_wallpaper_only_in_wallpaper_mode() {
        let _lock = crate::test_support::env_lock();
        let (config, _env) = setup_starship_test("starship-refresh");
        write_wallpaper_palette(config.path(), "#aaaaaa");
        apply_starship(
            &StarshipState {
                layout: "pill".to_string(),
                palette: "wallpaper".to_string(),
            },
            true,
        )
        .unwrap();
        write_wallpaper_palette(config.path(), "#bbbbbb");
        let mut sink: Vec<u8> = Vec::new();
        run_starship(&["refresh".to_string()], &mut sink).unwrap();
        let active = std::fs::read_to_string(config.path().join("starship.toml")).unwrap();
        assert!(
            active.contains("#bbbbbb"),
            "wallpaper refresh did not update the active palette:\n{active}"
        );

        apply_starship(
            &StarshipState {
                layout: "pill".to_string(),
                palette: "fixed".to_string(),
            },
            true,
        )
        .unwrap();
        std::fs::write(config.path().join("starship.toml"), b"user edit\n").unwrap();
        write_wallpaper_palette(config.path(), "#cccccc");
        run_starship(&["refresh".to_string()], &mut sink).unwrap();
        let active = std::fs::read_to_string(config.path().join("starship.toml")).unwrap();
        assert_eq!(
            active, "user edit\n",
            "fixed-mode refresh rewrote the active config"
        );
    }
}
