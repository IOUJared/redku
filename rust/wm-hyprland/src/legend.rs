//! The Hyprland bind legend: parse the shipped Lua binds, match each
//! against the neutral catalogue by chord, and report the full effective
//! legend (catalogue rows marked unhonored where Hyprland cannot perform
//! them, then compositor-exclusive binds, then the user's custom binds).
//! Mirrors `ryoku/wm/hyprland/legend.go`.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use redku_wm_protocol::{BindRow, BIND_CUSTOM, BIND_WM};
use regex::Regex;

use crate::act::hypr_modules_dir;
use crate::config_store::{desktop_store_path, load_store, Keybind, Overrides};

/// Catalogue binds Hyprland cannot honour, and why. A bind neither
/// registered nor named here falls through to a generic reason, which
/// the parity test rejects.
fn hypr_unhonored(id: &str) -> Option<&'static str> {
    Some(match id {
        "window.presetHeight" => "The resize mode covers this.",
        "column.first" | "column.last" => "Hyprland has no column model.",
        "resize.resetHeight" => "The resize mode covers this.",
        "workspace.reorderUp" | "workspace.reorderDown" => {
            "Hyprland workspaces are numbered slots and cannot be reordered."
        }
        "shell.inhibitShortcuts" => "Hyprland has no shortcut inhibit toggle.",
        _ => return None,
    })
}

pub fn run_binds(_args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let rows = build_bind_rows(&hypr_modules_dir(), &load_store(&desktop_store_path()));
    let text = serde_json::to_string_pretty(&rows).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

pub fn build_bind_rows(modules_dir: &Path, overrides: &Overrides) -> Vec<BindRow> {
    let parsed = parse_binds_dir(modules_dir);
    let mut bound: HashMap<String, ParsedBind> = HashMap::new();
    for bind in &parsed {
        bound
            .entry(redku_wm::binds::norm_chord(&bind.combo))
            .or_insert_with(|| bind.clone());
    }
    let mut consumed: HashSet<String> = HashSet::new();
    let off = redku_wm::binds::disabled_set(&overrides.keybind_disabled);
    let rebinds: BTreeMapLike = overrides.keybind_rebinds.clone().unwrap_or_default();

    let number_row = crate::config_binds::number_row(overrides);
    let mut rows: Vec<BindRow> = Vec::new();
    for catalog in redku_wm::binds::shipped_binds() {
        let matched = match_catalog(catalog, &bound, &mut consumed);
        let mut row = catalog_row(catalog, matched, &rebinds, &off);
        let shipped = number_row.shipped(catalog.chord);
        if shipped != catalog.chord {
            row.layout_chord = shipped.clone();
            if row.chord == catalog.chord {
                row.chord = shipped.clone();
                row.keys = Some(redku_wm::binds::display_keys(&shipped));
            }
        }
        rows.push(row);
    }
    for bind in &parsed {
        let norm = redku_wm::binds::norm_chord(&bind.combo);
        if consumed.contains(&norm) {
            continue;
        }
        consumed.insert(norm);
        rows.push(exclusive_row(bind, &off));
    }
    for (index, keybind) in overrides.keybinds.iter().enumerate() {
        if let Some(row) = custom_row(index, keybind) {
            rows.push(row);
        }
    }
    rows
}

type BTreeMapLike = std::collections::BTreeMap<String, String>;

fn match_catalog(
    catalog: &redku_wm::binds::CatalogBind,
    bound: &HashMap<String, ParsedBind>,
    consumed: &mut HashSet<String>,
) -> bool {
    let mut required: Vec<String> = Vec::new();
    let mut extra: Vec<String> = Vec::new();
    if !catalog.family {
        required.push(redku_wm::binds::norm_chord(catalog.chord));
    } else {
        for expanded in catalog.expand() {
            required.push(redku_wm::binds::norm_chord(&expanded));
            if catalog.numpad {
                for alias in redku_wm::binds::numpad_aliases(&expanded) {
                    extra.push(redku_wm::binds::norm_chord(&alias));
                }
            }
        }
    }
    let mut matched = true;
    for chord in &required {
        if bound.contains_key(chord) {
            consumed.insert(chord.clone());
        } else {
            matched = false;
        }
    }
    for chord in &extra {
        if bound.contains_key(chord) {
            consumed.insert(chord.clone());
        }
    }
    matched
}

fn catalog_row(
    catalog: &redku_wm::binds::CatalogBind,
    matched: bool,
    rebinds: &BTreeMapLike,
    off: &HashSet<String>,
) -> BindRow {
    let mut chord = catalog.chord.to_string();
    if catalog.family {
        let hash_rebinds: HashMap<String, String> = rebinds
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        chord = redku_wm::binds::family_rebind(catalog.chord, &hash_rebinds).0;
    } else if let Some(to) = rebinds.get(catalog.chord) {
        let trimmed = to.trim();
        if !trimmed.is_empty() {
            chord = trimmed.to_string();
        }
    }
    let disabled = off.contains(catalog.chord);
    let mut row = BindRow {
        id: catalog.id.to_string(),
        category: catalog.category.to_string(),
        label: catalog.label.to_string(),
        hint: catalog.hint.to_string(),
        keys: Some(redku_wm::binds::display_keys(&chord)),
        default: catalog.chord.to_string(),
        chord: chord.clone(),
        kind: catalog.kind.to_string(),
        rebindable: rebindable_combo(catalog.chord),
        locked: catalog.locked,
        unhonored: String::new(),
        disabled,
        no_disable: catalog.no_disable,
        layout_chord: String::new(),
    };
    if disabled {
        row.keys = None;
        row.chord = String::new();
    }
    if let Some(note) = numpad_rebind_hint(&chord) {
        if row.hint.is_empty() {
            row.hint = note.to_string();
        } else {
            row.hint = format!("{}. {note}", row.hint);
        }
    }
    if !matched {
        row.unhonored = hypr_unhonored(catalog.id)
            .unwrap_or("Not bound on Hyprland.")
            .to_string();
    }
    row
}

fn numpad_off_names() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut off = HashSet::new();
        for digit in 0..=9 {
            let key = format!("KP_{digit}");
            for alias in redku_wm::binds::numpad_aliases(&key) {
                for token in alias.split(" + ") {
                    if token != key {
                        off.insert(token.to_string());
                    }
                }
            }
        }
        off
    })
}

fn numpad_rebind_hint(chord: &str) -> Option<&'static str> {
    if !redku_wm::binds::numpad_aliases(chord).is_empty() {
        return Some("Works with NumLock on");
    }
    let off_names = numpad_off_names();
    if chord.split(" + ").any(|token| off_names.contains(token)) {
        return Some("Works with NumLock off");
    }
    None
}

/// Whether the Hub may record a new chord over a bind: a plain keyboard
/// chord can be recorded; pointer/media keys cannot.
fn rebindable_combo(combo: &str) -> bool {
    if combo.trim().is_empty() {
        return false;
    }
    !combo
        .split(" + ")
        .any(|token| token.starts_with("mouse") || token.starts_with("XF86"))
}

fn exclusive_row(bind: &ParsedBind, off: &HashSet<String>) -> BindRow {
    let mut label = bind.comment.trim().to_string();
    if label.is_empty() {
        label = describe_dispatcher(&bind.dispatcher);
    }
    let disabled = off.contains(&bind.combo);
    BindRow {
        id: format!("hyprland.{}", chord_slug(&bind.combo)),
        category: "Hyprland".to_string(),
        label: capitalize(&label),
        hint: String::new(),
        keys: if disabled {
            None
        } else {
            Some(redku_wm::binds::display_keys(&bind.combo))
        },
        default: bind.combo.clone(),
        chord: if disabled {
            String::new()
        } else {
            bind.combo.clone()
        },
        kind: BIND_WM.to_string(),
        rebindable: rebindable_combo(&bind.combo),
        locked: false,
        unhonored: String::new(),
        disabled,
        no_disable: false,
        layout_chord: String::new(),
    }
}

fn custom_row(index: usize, keybind: &Keybind) -> Option<BindRow> {
    if (keybind.action == "exec" || keybind.action.is_empty()) && keybind.value.trim().is_empty() {
        return None;
    }
    let mut row = BindRow {
        id: format!("custom.{index}"),
        category: "Custom".to_string(),
        label: custom_label(keybind),
        hint: String::new(),
        keys: Some(redku_wm::binds::display_keys(&keybind.keys)),
        default: keybind.keys.clone(),
        chord: keybind.keys.clone(),
        kind: BIND_CUSTOM.to_string(),
        rebindable: false,
        locked: false,
        unhonored: custom_unhonored(keybind).unwrap_or_default(),
        disabled: false,
        no_disable: false,
        layout_chord: String::new(),
    };
    if row.unhonored.is_empty() {
        row.unhonored = String::new();
    }
    Some(row)
}

fn custom_label(keybind: &Keybind) -> String {
    match keybind.action.as_str() {
        "exec" | "" => format!("Run: {}", keybind.value.trim()),
        "close" => "Close window".to_string(),
        "fullscreen" => "Fullscreen".to_string(),
        "togglefloating" => "Float or tile".to_string(),
        "workspace" => format!("Focus workspace {}", keybind.value.trim()),
        "movetoworkspace" => format!("Send to workspace {}", keybind.value.trim()),
        "movetoworkspacesilent" => {
            format!("Send to workspace {} quietly", keybind.value.trim())
        }
        other => capitalize(other),
    }
}

fn custom_unhonored(keybind: &Keybind) -> Option<String> {
    match keybind.action.as_str() {
        "exec" | "" | "close" | "fullscreen" | "togglefloating" => None,
        other => Some(format!("Hyprland has no bind action for {other:?}.")),
    }
}

#[derive(Debug, Clone, Default)]
pub struct ParsedBind {
    pub combo: String,
    pub comment: String,
    pub dispatcher: String,
}

fn re_bind_k() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"hl\.bind\(\s*K\((.*?)\)\s*,\s*(.+)$"#).unwrap())
}
fn re_trail_comment() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\s--\s+(.+?)\s*$"#).unwrap())
}
fn re_lua_list() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^local\s+([A-Za-z_]\w*)\s*=\s*\{(.*)\}\s*$"#).unwrap())
}
fn re_index() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"^([A-Za-z_]\w*)\[([A-Za-z_]\w*)\]$"#).unwrap())
}
fn re_exec_cmd() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"exec_cmd\("([^"]*)""#).unwrap())
}

/// Parses every Lua module in `dir` that registers binds through K(), in
/// file-name order.
pub fn parse_binds_dir(dir: &Path) -> Vec<ParsedBind> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.to_string_lossy() == "lua")
        })
        .collect();
    files.sort();
    let mut out = Vec::new();
    for file in files {
        let Ok(body) = std::fs::read_to_string(&file) else {
            continue;
        };
        if !body.contains("hl.bind(K(") {
            continue;
        }
        out.extend(parse_binds_src(&body));
    }
    out
}

pub fn parse_binds_src(src: &str) -> Vec<ParsedBind> {
    let mut out: Vec<ParsedBind> = Vec::new();
    let mut tables: HashMap<String, Vec<String>> = HashMap::new();
    let mut in_loop = false;
    for line in src.lines() {
        let trimmed = line.trim();
        if let Some(captures) = re_lua_list().captures(trimmed) {
            tables.insert(captures[1].to_string(), parse_string_list(&captures[2]));
            continue;
        }
        if trimmed.starts_with("for ") && trimmed.ends_with(" do") {
            in_loop = true;
            continue;
        }
        if in_loop && trimmed == "end" {
            in_loop = false;
            continue;
        }
        if !trimmed.contains("hl.bind(K(") {
            continue;
        }
        let Some(captures) = re_bind_k().captures(line) else {
            continue;
        };
        let comment = re_trail_comment()
            .captures(line)
            .map(|captures| captures[1].to_string())
            .unwrap_or_default();
        for combo in resolve_chords(&captures[1], in_loop, &tables) {
            if combo.is_empty() {
                continue;
            }
            out.push(ParsedBind {
                combo,
                comment: comment.clone(),
                dispatcher: captures[2].to_string(),
            });
        }
    }
    out
}

fn resolve_chords(arg: &str, in_loop: bool, tables: &HashMap<String, Vec<String>>) -> Vec<String> {
    let arg = arg.trim();
    if !in_loop {
        return vec![eval_concat(arg, 0, tables)];
    }
    (1..=10).map(|i| eval_concat(arg, i, tables)).collect()
}

fn eval_concat(arg: &str, i: i64, tables: &HashMap<String, Vec<String>>) -> String {
    if arg.starts_with('"') && !arg.contains("..") {
        return unquote_lua(arg);
    }
    let mut out = String::new();
    for part in arg.split("..") {
        let part = part.trim();
        match part {
            "mod" => out.push_str("SUPER"),
            "key" => out.push_str(&(i % 10).to_string()),
            "i" => out.push_str(&i.to_string()),
            _ if part.starts_with('"') => out.push_str(&unquote_lua(part)),
            _ => {
                if let Some(captures) = re_index().captures(part) {
                    let n = if &captures[2] == "key" { i % 10 } else { i };
                    if let Some(list) = tables.get(&captures[1]) {
                        if n >= 1 && (n as usize) <= list.len() {
                            out.push_str(&list[(n - 1) as usize]);
                        }
                    }
                } else {
                    out.push_str(part);
                }
            }
        }
    }
    out
}

fn unquote_lua(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

fn parse_string_list(s: &str) -> Vec<String> {
    s.split(',').map(|part| unquote_lua(part.trim())).collect()
}

fn describe_dispatcher(dispatcher: &str) -> String {
    if let Some(captures) = re_exec_cmd().captures(dispatcher) {
        return captures[1].to_string();
    }
    for (needle, label) in [
        ("window.close", "close window"),
        ("window.fullscreen", "fullscreen"),
        ("window.center", "centre window"),
        ("group", "group"),
        ("window.move", "move window"),
        ("focus", "focus"),
    ] {
        if dispatcher.contains(needle) {
            return label.to_string();
        }
    }
    dispatcher.trim().to_string()
}

fn chord_slug(chord: &str) -> String {
    let mut out = String::new();
    let mut prev_dot = false;
    for ch in chord.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dot = false;
        } else if !prev_dot {
            out.push('.');
            prev_dot = true;
        }
    }
    out.trim_matches('.').to_string()
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{Keybind, Overrides};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn repo_modules() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ryoku/hyprland/modules");
        if path.join("binds.lua").exists() {
            Some(path)
        } else {
            None
        }
    }

    #[test]
    fn fixture_loop_expands_digit_kp_and_twin() {
        let src = r#"
local kp_off = { "KP_End", "KP_Down", "KP_Next", "KP_Left", "KP_Begin", "KP_Right", "KP_Home", "KP_Up", "KP_Prior", "KP_Insert" }
for i = 1, 10 do
  hl.bind(K(mod .. " + " .. key), hl.dsp.focus({ workspace = i })) -- focus ws
  hl.bind(K(mod .. " + KP_" .. key), hl.dsp.focus({ workspace = i }))
  hl.bind(K(mod .. " + " .. kp_off[i]), hl.dsp.focus({ workspace = i }))
end
hl.bind(K("SUPER + Q"), hl.dsp.window.close()) -- close
"#;
        let parsed = parse_binds_src(src);
        let combos: Vec<&str> = parsed.iter().map(|b| b.combo.as_str()).collect();
        assert!(combos.contains(&"SUPER + 3"), "{combos:?}");
        assert!(combos.contains(&"SUPER + KP_3"), "{combos:?}");
        assert!(combos.contains(&"SUPER + KP_Next"), "{combos:?}");
        assert!(combos.contains(&"SUPER + 0"), "{combos:?}");
        assert!(combos.contains(&"SUPER + KP_0"), "{combos:?}");
        assert!(combos.contains(&"SUPER + KP_Insert"), "{combos:?}");
        assert!(combos.contains(&"SUPER + Q"));
        assert_eq!(parsed.last().unwrap().comment, "close");
    }

    #[test]
    fn real_tree_parity_and_kp_count() {
        let Some(modules) = repo_modules() else {
            eprintln!("skipping: shipped hyprland modules not found");
            return;
        };
        let parsed = parse_binds_dir(&modules);
        let kp_count = parsed
            .iter()
            .filter(|bind| bind.combo.contains("KP_"))
            .count();
        assert_eq!(kp_count, 60, "numpad loop must yield 60 binds");

        let rows = build_bind_rows(&modules, &Overrides::default());
        // Every catalogue id produces a row.
        for catalog in redku_wm::binds::shipped_binds() {
            assert!(
                rows.iter().any(|row| row.id == catalog.id),
                "catalogue bind {} has no row",
                catalog.id
            );
        }
        // Unhonored rows carry exactly the named reasons, nothing generic.
        for row in &rows {
            if !row.unhonored.is_empty() {
                assert!(
                    hypr_unhonored(&row.id).is_some(),
                    "unexpected unhonored row {}: {}",
                    row.id,
                    row.unhonored
                );
            }
        }
        for id in [
            "window.presetHeight",
            "column.first",
            "column.last",
            "resize.resetHeight",
            "workspace.reorderUp",
            "workspace.reorderDown",
            "shell.inhibitShortcuts",
        ] {
            let row = rows.iter().find(|r| r.id == id).expect(id);
            assert!(!row.unhonored.is_empty(), "{id} must be unhonored");
        }
        let exclusives = rows
            .iter()
            .filter(|r| r.id.starts_with("hyprland."))
            .count();
        assert_eq!(exclusives, 0, "no exclusive rows on the shipped tree");
        let customs = rows.iter().filter(|r| r.kind == BIND_CUSTOM).count();
        assert_eq!(customs, 0);
        assert_eq!(rows.len(), redku_wm::binds::shipped_binds().len());
    }

    #[test]
    fn family_rebind_row_keeps_default_placeholder() {
        let dir = crate::fake::TempDir::new("legend-rebind");
        let overrides = Overrides {
            keybind_rebinds: Some(BTreeMap::from([(
                "SUPER + {n}".to_string(),
                "SUPER + CTRL + {n}".to_string(),
            )])),
            ..Overrides::default()
        };
        let rows = build_bind_rows(dir.path(), &overrides);
        let row = rows.iter().find(|r| r.id == "workspace.focus").unwrap();
        assert_eq!(row.default, "SUPER + {n}");
        assert_eq!(row.chord, "SUPER + CTRL + {n}");
        assert_eq!(row.keys.as_ref().unwrap().last().unwrap(), "1 \u{2026} 0");
    }

    #[test]
    fn plain_rebind_moves_chord_not_default_and_names_numpad_limit() {
        let dir = crate::fake::TempDir::new("legend-plain");
        let overrides = Overrides {
            keybind_rebinds: Some(BTreeMap::from([(
                "SUPER + Q".to_string(),
                "SUPER + KP_5".to_string(),
            )])),
            ..Overrides::default()
        };
        let rows = build_bind_rows(dir.path(), &overrides);
        let row = rows.iter().find(|r| r.id == "window.close").unwrap();
        assert_eq!(row.default, "SUPER + Q");
        assert_eq!(row.chord, "SUPER + KP_5");
        assert!(
            row.hint.contains("Works with NumLock on"),
            "hint={}",
            row.hint
        );
        assert_eq!(
            row.keys.as_ref().unwrap(),
            &vec!["Super".to_string(), "Num 5".to_string()]
        );
    }

    #[test]
    fn custom_binds_rows_and_drops() {
        let dir = crate::fake::TempDir::new("legend-custom");
        let overrides = Overrides {
            keybinds: vec![
                Keybind {
                    keys: "SUPER + M".into(),
                    action: "exec".into(),
                    value: "kitty".into(),
                    release: false,
                },
                Keybind {
                    keys: "SUPER + 3".into(),
                    action: "workspace".into(),
                    value: "3".into(),
                    release: false,
                },
                Keybind {
                    keys: "SUPER + X".into(),
                    action: "exec".into(),
                    value: "  ".into(),
                    release: false,
                },
            ],
            ..Overrides::default()
        };
        let rows = build_bind_rows(dir.path(), &overrides);
        let custom: Vec<&BindRow> = rows.iter().filter(|row| row.kind == BIND_CUSTOM).collect();
        assert_eq!(custom.len(), 2, "empty exec must be dropped");
        assert_eq!(custom[0].id, "custom.0");
        assert_eq!(custom[0].label, "Run: kitty");
        assert!(custom[0].unhonored.is_empty());
        assert_eq!(custom[1].label, "Focus workspace 3");
        assert!(!custom[1].unhonored.is_empty());
    }

    #[test]
    fn recovery_escape_line_carries_dont_inhibit() {
        // The shipped binds.lua escape bind must bypass the shortcut
        // inhibitor while SUPER+Q must not (parity with legend_test.go).
        let Some(modules) = repo_modules() else {
            return;
        };
        let body = std::fs::read_to_string(modules.join("binds.lua")).unwrap();
        let escape_lines: Vec<&str> = body
            .lines()
            .filter(|line| line.contains("Escape"))
            .collect();
        assert!(
            escape_lines
                .iter()
                .any(|line| line.contains("dont_inhibit = true")),
            "escape bind must carry dont_inhibit = true: {escape_lines:?}"
        );
        let q_lines: Vec<&str> = body
            .lines()
            .filter(|line| line.contains("\"SUPER + Q\""))
            .collect();
        assert!(
            q_lines.iter().all(|line| !line.contains("dont_inhibit")),
            "SUPER + Q must not carry dont_inhibit: {q_lines:?}"
        );
    }
}
