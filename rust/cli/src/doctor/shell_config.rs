//! The shell config schema, mirroring `reconcileShellConfig` and
//! `migrateShellConfig` in `doctor/doctor.go`: a persisted shell.json
//! is migrated in place — frame bars seeded/normalized, retired
//! sidebar settings and Atoll-era keys shed. Surgical and idempotent:
//! a current store comes back unchanged.

use serde_json::{Map, Value};

pub(crate) fn shell_json_path() -> String {
    format!("{}/redku/shell.json", crate::sys::config_home())
}

/// Reads shell.json, or the shared "no shell.json yet" ok result.
/// Mirrors the head of every shell.json reconciler in Go.
#[allow(dead_code)] // shared by the shell.json reconciler files
pub(crate) fn read_shell_json(path: &str) -> Result<Vec<u8>, super::RecResult> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(_) => Err(super::ok_res(redku_i18n::t(
            "no shell.json yet (seeded on first shell run)",
        ))),
    }
}

/// The shared parse-failure warn for the shell.json reconcilers.
#[allow(dead_code)] // shared by the shell.json reconciler files
pub(crate) fn shell_json_parse_warn(path: &str, err: &str) -> super::RecResult {
    super::warn_res(redku_i18n::tf(
        "shell.json does not parse (%v); the shell falls back to defaults",
        &[&err],
    ))
    .with_fix(redku_i18n::tf("delete %s to re-seed it", &[&path]))
}

/// Writes the migrated store through the same tmp + rename dance the
/// Go reconcilers use, with their failure wording.
#[allow(dead_code)] // shared by the shell.json reconciler files
pub(crate) fn rewrite_shell_json(path: &str, bytes: &[u8]) -> Result<(), super::RecResult> {
    let tmp = format!("{path}.redku-tmp");
    if let Err(err) = std::fs::write(&tmp, bytes) {
        return Err(super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&tmp, &err],
        )));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(super::fail_res(redku_i18n::tf(
            "could not replace %s: %v",
            &[&path, &err],
        )));
    }
    Ok(())
}

/// Go's MarshalIndent over a map sorts keys at every level and
/// HTML-escapes <, > and &; serde_json does neither by default, so
/// both are applied here to keep migrated stores byte-stable.
pub(crate) fn marshal_indent_sorted(value: &Value) -> String {
    serde_json::to_string_pretty(&sorted_value(value))
        .unwrap_or_default()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// Compact canonical form for equality checks (Go marshals maps
/// sorted, so key order never counts as a change).
pub(crate) fn canonical_json(value: &Value) -> String {
    serde_json::to_string(&sorted_value(value)).unwrap_or_default()
}

fn sorted_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: std::collections::BTreeMap<String, Value> = map
                .iter()
                .map(|(key, val)| (key.clone(), sorted_value(val)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted_value).collect()),
        Value::Number(number) => match number.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Value::from(f as i64),
            _ => value.clone(),
        },
        other => other.clone(),
    }
}

pub(crate) fn parse_top_object(raw: &[u8]) -> Result<Map<String, Value>, String> {
    let parsed: Value = serde_json::from_slice(raw).map_err(|err| err.to_string())?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err("top level is not a JSON object".to_string()),
    }
}

fn frame_map(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

fn frame_rail(enabled: bool, size: i64, zones: &[(&str, Vec<String>)]) -> Value {
    let mut rail = Map::new();
    rail.insert("enabled".to_string(), Value::Bool(enabled));
    rail.insert("size".to_string(), Value::from(size));
    rail.insert("reveal".to_string(), Value::Bool(true));
    for (zone, ids) in zones {
        rail.insert(
            zone.to_string(),
            Value::Array(ids.iter().map(|id| Value::String(id.clone())).collect()),
        );
    }
    Value::Object(rail)
}

fn default_frame_bars() -> Value {
    let empty = |zone: &'static str| (zone, Vec::new());
    let mut menus = Map::new();
    menus.insert(
        "wallpaper".to_string(),
        serde_json::json!({"anchor": "bottom", "minWidth": 1400, "expansion": "always", "widgets": ["theme", "wallpaper"]}),
    );
    menus.insert(
        "theme".to_string(),
        serde_json::json!({"anchor": "right", "minWidth": 320, "expansion": "never", "widgets": ["theme"]}),
    );
    menus.insert(
        "weather".to_string(),
        serde_json::json!({"anchor": "right", "minWidth": 320, "expansion": "never", "widgets": ["weather"]}),
    );
    let mut rails = Map::new();
    rails.insert(
        "top".to_string(),
        frame_rail(false, 32, &[empty("start"), empty("center"), empty("end")]),
    );
    rails.insert(
        "left".to_string(),
        frame_rail(
            true,
            48,
            &[
                (
                    "top",
                    vec!["quick-settings".to_string(), "workspaces".to_string()],
                ),
                empty("center"),
                (
                    "bottom",
                    vec![
                        "recording".to_string(),
                        "tray".to_string(),
                        "audio-input".to_string(),
                        "audio-output".to_string(),
                        "bluetooth".to_string(),
                        "network".to_string(),
                        "clock".to_string(),
                        "battery".to_string(),
                    ],
                ),
            ],
        ),
    );
    rails.insert(
        "bottom".to_string(),
        frame_rail(false, 32, &[empty("start"), empty("center"), empty("end")]),
    );
    rails.insert(
        "right".to_string(),
        frame_rail(false, 48, &[empty("top"), empty("center"), empty("bottom")]),
    );
    let mut frame = Map::new();
    frame.insert("version".to_string(), Value::from(1));
    frame.insert(
        "style".to_string(),
        Value::String("slate-frame".to_string()),
    );
    frame.insert("rails".to_string(), Value::Object(rails));
    frame.insert("menus".to_string(), Value::Object(menus));
    frame.insert("surfaces".to_string(), Value::Object(Map::new()));
    Value::Object(frame)
}

/// frame_bar_axes mirrors ryoku/shell/framebars/BarCatalog.js: the bar
/// widgets the frame renders, with the rail axes each fits. An id
/// absent here is stripped from any rail on normalize, so this list
/// stays in step with the QML catalogue.
fn frame_bar_axes(id: &str) -> Option<(&'static str, &'static str)> {
    const BOTH: &[&str] = &[
        "audio-input",
        "audio-output",
        "battery",
        "bluetooth",
        "clock",
        "workspaces",
        "lock",
        "logout",
        "music",
        "network",
        "notifications",
        "quick-settings",
        "recording",
        "shutdown",
        "tray",
        "vpn",
    ];
    BOTH.contains(&id).then_some(("horizontal", "vertical"))
}

fn frame_rail_list(value: Option<&Value>, axis: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(Value::Array(items)) = value {
        for item in items {
            let Some(id) = item.as_str() else {
                continue;
            };
            if seen.contains(id) {
                continue;
            }
            let supported = frame_bar_axes(id)
                .map(|(horizontal, vertical)| horizontal == axis || vertical == axis)
                .unwrap_or(false);
            if supported {
                seen.insert(id.to_string());
                out.push(Value::String(id.to_string()));
            }
        }
    }
    out
}

fn frame_number(value: Option<&Value>, fallback: f64, low: f64, high: f64) -> Value {
    let number = value
        .and_then(Value::as_f64)
        .unwrap_or(fallback)
        .clamp(low, high);
    if number.fract() == 0.0 {
        Value::from(number as i64)
    } else {
        serde_json::Number::from_f64(number)
            .map(Value::Number)
            .unwrap_or_else(|| Value::from(fallback as i64))
    }
}

fn frame_anchor(value: Option<&Value>, fallback: &str) -> String {
    if let Some(anchor) = value.and_then(Value::as_str) {
        if [
            "bottom",
            "bottom-left",
            "bottom-right",
            "left",
            "right",
            "top",
            "top-left",
            "top-right",
        ]
        .contains(&anchor)
        {
            return anchor.to_string();
        }
    }
    fallback.to_string()
}

fn normalize_frame_bars(value: Option<&Value>) -> (Value, Vec<String>) {
    let base = default_frame_bars();
    let source = frame_map(value);
    let mut out = frame_map(Some(&base));
    if let Some(style) = source.get("style").and_then(Value::as_str) {
        if style == "slate-frame" || style == "ryoku-frame" {
            out.insert("style".to_string(), Value::String(style.to_string()));
        }
    }
    let base_rails = frame_map(base.get("rails"));
    let source_rails = frame_map(source.get("rails"));
    let mut out_rails = frame_map(out.get("rails"));
    for edge in ["top", "left", "bottom", "right"] {
        let fallback = frame_map(base_rails.get(edge));
        let raw = frame_map(source_rails.get(edge));
        let mut rail = frame_map(out_rails.get(edge));
        if let Some(enabled) = raw.get("enabled").and_then(Value::as_bool) {
            rail.insert("enabled".to_string(), Value::Bool(enabled));
        }
        if let Some(reveal) = raw.get("reveal").and_then(Value::as_bool) {
            rail.insert("reveal".to_string(), Value::Bool(reveal));
        }
        let horizontal = edge == "top" || edge == "bottom";
        let (low, high) = if horizontal {
            (16.0, 96.0)
        } else {
            (24.0, 112.0)
        };
        let fallback_size = fallback.get("size").and_then(Value::as_f64).unwrap_or(32.0);
        rail.insert(
            "size".to_string(),
            frame_number(raw.get("size"), fallback_size, low, high),
        );
        let (axis, zones): (&str, &[&str]) = if horizontal {
            ("horizontal", &["start", "center", "end"])
        } else {
            ("vertical", &["top", "center", "bottom"])
        };
        for zone in zones {
            if raw.contains_key(*zone) {
                rail.insert(
                    zone.to_string(),
                    Value::Array(frame_rail_list(raw.get(*zone), axis)),
                );
            }
        }
        out_rails.insert(edge.to_string(), Value::Object(rail));
    }
    out.insert("rails".to_string(), Value::Object(out_rails));

    let base_menus = frame_map(base.get("menus"));
    let source_menus = frame_map(source.get("menus"));
    let mut out_menus = frame_map(out.get("menus"));
    for id in ["wallpaper", "theme", "weather"] {
        let fallback = frame_map(base_menus.get(id));
        let raw = frame_map(source_menus.get(id));
        let mut menu = frame_map(out_menus.get(id));
        let fallback_anchor = fallback
            .get("anchor")
            .and_then(Value::as_str)
            .unwrap_or("bottom")
            .to_string();
        menu.insert(
            "anchor".to_string(),
            Value::String(frame_anchor(raw.get("anchor"), &fallback_anchor)),
        );
        let fallback_width = fallback
            .get("minWidth")
            .and_then(Value::as_f64)
            .unwrap_or(320.0);
        menu.insert(
            "minWidth".to_string(),
            frame_number(raw.get("minWidth"), fallback_width, 1.0, 10000.0),
        );
        if let Some(expansion) = raw.get("expansion").and_then(Value::as_str) {
            if ["always", "never", "both", "up", "down"].contains(&expansion) {
                menu.insert(
                    "expansion".to_string(),
                    Value::String(expansion.to_string()),
                );
            }
        }
        out_menus.insert(id.to_string(), Value::Object(menu));
    }
    // Keep the retired records long enough for their dedicated
    // reconcilers to consume them. reconcileSidebarRework removes
    // them later in the same run.
    if let Some(quick_settings) = source_menus.get("quick-settings") {
        out_menus.insert("quick-settings".to_string(), quick_settings.clone());
    }
    out.insert("menus".to_string(), Value::Object(out_menus));

    let source_surfaces = frame_map(source.get("surfaces"));
    let mut out_surfaces = frame_map(out.get("surfaces"));
    for id in ["stash", "system"] {
        if let Some(surface) = source_surfaces.get(id) {
            out_surfaces.insert(id.to_string(), surface.clone());
        }
    }
    out.insert("surfaces".to_string(), Value::Object(out_surfaces));

    let out_value = Value::Object(out);
    if canonical_json(&Value::Object(source.clone())) == canonical_json(&out_value) {
        return (out_value, Vec::new());
    }
    (
        out_value,
        vec![redku_i18n::t("normalized frameBars").to_string()],
    )
}

/// retired_shell_keys are shell.json keys no shipped surface reads any
/// more: the Atoll bar geometry and skins, its module/toggle lists,
/// the island knobs, the retired sidebar controls, and the interface
/// language the Hub used to pick (Redku ships English only). Current
/// frame bars and fixed corner panels replace that state, so an
/// upgrade sheds it rather than keeping dead settings.
const RETIRED_SHELL_KEYS: &[&str] = &[
    "atollVariant",
    "barEnabled",
    "barHeight",
    "barLayoutCentre",
    "barLayoutLeft",
    "barLayoutRight",
    "barOccupiedWorkspaces",
    "barPosition",
    "barShowMedia",
    "barShowSpecialWs",
    "barShowStatus",
    "barShowTitle",
    "barShowWeather",
    "barToggles",
    "dyadVariant",
    "islandAlong",
    "islandEdge",
    "islandHidden",
    "islandModules",
    "islandRadius",
    "language",
    "ryolayerEnabled",
    "sidebarClickless",
    "sidebarCornerSize",
    "sidebarLeftEnabled",
    "sidebarRightEnabled",
    "washiVariant",
];

fn remove_retired_shell_frame_key(cfg: &mut Map<String, Value>) -> bool {
    let Some(bars) = cfg.get_mut("bars").and_then(Value::as_object_mut) else {
        return false;
    };
    let Some(frame) = bars.get_mut("frame").and_then(Value::as_object_mut) else {
        return false;
    };
    if !frame.contains_key("enable_frame") {
        return false;
    }
    frame.remove("enable_frame");
    if frame.is_empty() {
        bars.remove("frame");
    }
    if bars.is_empty() {
        cfg.remove("bars");
    }
    true
}

/// Migrates a shell store to the current schema. Returns the migrated
/// bytes (None when already current) and the change descriptions.
pub(crate) fn migrate_shell_config(raw: &[u8]) -> Result<(Option<Vec<u8>>, Vec<String>), String> {
    let mut changes: Vec<String> = Vec::new();
    let mut cfg = parse_top_object(raw)?;
    if !cfg.contains_key("frameBars") {
        cfg.insert("frameBars".to_string(), default_frame_bars());
        changes.push(redku_i18n::t("migrated Atoll settings to frame bars").to_string());
    }
    let mut retired_sidebar_settings = false;
    for key in ["sidebarLeftPanes", "sidebarRightPanes", "sidebarWidth"] {
        if cfg.remove(key).is_some() {
            retired_sidebar_settings = true;
        }
    }
    if retired_sidebar_settings {
        changes.push(redku_i18n::t("removed retired sidebar settings").to_string());
    }
    let (normalized, frame_changes) = normalize_frame_bars(cfg.get("frameBars"));
    cfg.insert("frameBars".to_string(), normalized);
    changes.extend(frame_changes);
    let mut removed = false;
    for key in RETIRED_SHELL_KEYS {
        if cfg.remove(*key).is_some() {
            removed = true;
        }
    }
    if removed {
        changes.push(redku_i18n::t("removed retired settings").to_string());
    }
    if remove_retired_shell_frame_key(&mut cfg) {
        changes.push(redku_i18n::t("removed retired bars.frame.enable_frame setting").to_string());
    }
    if changes.is_empty() {
        return Ok((None, Vec::new()));
    }
    let mut text = marshal_indent_sorted(&Value::Object(cfg));
    text.push('\n');
    Ok((Some(text.into_bytes()), changes))
}

pub(crate) fn reconcile_shell_config(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = shell_json_path();
    let raw = match read_shell_json(&path) {
        Ok(bytes) => bytes,
        Err(result) => return result,
    };
    let (migrated, changes) = match migrate_shell_config(&raw) {
        Ok(pair) => pair,
        Err(err) => return shell_json_parse_warn(&path, &err),
    };
    if changes.is_empty() {
        return super::ok_res(redku_i18n::t("shell.json is on the current schema"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "shell.json carries retired state: %s",
            &[&changes.join("; ")],
        ))
        .with_fix(redku_i18n::t("redku doctor migrates it in place"));
    }
    let migrated = migrated.expect("changes imply migrated bytes");
    if let Err(result) = rewrite_shell_json(&path, &migrated) {
        return result;
    }
    super::fixed_res(redku_i18n::tf(
        "migrated shell.json to the current schema: %s",
        &[&changes.join("; ")],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn parse(bytes: &[u8]) -> Value {
        serde_json::from_slice(bytes).expect("output parses")
    }

    #[test]
    fn migrate_shell_config_legacy() {
        let legacy = br#"{
        "barEnabled": false, "barPosition": "bottom", "barHeight": 26, "atollVariant": "redku",
        "sidebarLeftPanes": ["stash"], "sidebarRightPanes": ["weather", "calendar", "media"], "sidebarWidth": 360
    }"#;
        let (out, changes) = migrate_shell_config(legacy).unwrap();
        assert!(!changes.is_empty(), "legacy file should migrate");
        let cfg = parse(out.as_ref().unwrap());
        let frame_bars = cfg
            .get("frameBars")
            .expect("legacy settings must seed frameBars");
        let rails = frame_bars.get("rails").unwrap();
        assert_eq!(rails["top"]["enabled"], Value::Bool(false));
        assert_eq!(rails["left"]["enabled"], Value::Bool(true));
        let menus = frame_bars.get("menus").unwrap();
        assert!(menus.get("quick-settings").is_none());
        let surfaces = frame_bars.get("surfaces").unwrap();
        assert!(surfaces.get("stash").is_none());
        assert!(surfaces.get("system").is_none());
        assert!(cfg.get("sidebars").is_none());
        for key in ["sidebarLeftPanes", "sidebarRightPanes", "sidebarWidth"] {
            assert!(
                cfg.get(key).is_none(),
                "sidebar-only key {key} survived migration"
            );
        }
        for key in RETIRED_SHELL_KEYS {
            assert!(
                cfg.get(*key).is_none(),
                "retired key {key} survived migration"
            );
        }
        // Idempotent.
        let (out2, changes2) = migrate_shell_config(out.as_ref().unwrap()).unwrap();
        assert!(
            out2.is_none() && changes2.is_empty(),
            "legacy migration must be idempotent"
        );
    }

    #[test]
    fn migrate_shell_config_malformed_frame_bars() {
        let malformed = br#"{
        "frameBars": {
            "style": "bad",
            "rails": {
                "top": { "size": 2, "start": ["tray", "tray", "dock", "unknown"] },
                "left": { "size": 999, "top": ["clock", "clock", "unknown"] }
            },
            "menus": { "quick-settings": { "anchor": "wrong", "modules": ["media", "future-module", "media"] } },
            "surfaces": { "stash": { "anchor": "wrong" } }
        }
    }"#;
        let (out, changes) = migrate_shell_config(malformed).unwrap();
        assert!(!changes.is_empty(), "malformed frameBars should normalize");
        let cfg = parse(out.as_ref().unwrap());
        let frame_bars = cfg.get("frameBars").unwrap();
        let rails = frame_bars.get("rails").unwrap();
        assert_eq!(
            rails["top"]["size"],
            Value::from(16),
            "rail sizes were not clamped"
        );
        assert_eq!(rails["left"]["size"], Value::from(112));
        assert_eq!(rails["top"]["start"], serde_json::json!(["tray"]));
        assert_eq!(rails["left"]["top"], serde_json::json!(["clock"]));
        let quick_settings = frame_bars["menus"]["quick-settings"].clone();
        assert_eq!(quick_settings["anchor"], "wrong");
        assert_eq!(
            quick_settings["modules"],
            serde_json::json!(["media", "future-module", "media"])
        );
        assert_eq!(frame_bars["surfaces"]["stash"]["anchor"], "wrong");

        let (out2, changes2) = migrate_shell_config(out.as_ref().unwrap()).unwrap();
        assert!(
            out2.is_none() && changes2.is_empty(),
            "normalized frameBars must be idempotent"
        );
        assert!(
            migrate_shell_config(b"not json").is_err(),
            "garbage must error"
        );
    }

    #[test]
    fn migrate_shell_config_live_frame_bars_fixture() {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../ryoku/cli/internal/doctor/testdata/shell-live-framebars.json");
        let raw = std::fs::read(&fixture).expect("live frameBars fixture");
        let current: Value = serde_json::from_slice(&raw).unwrap();
        let current_frame_bars = current.get("frameBars").cloned().unwrap();

        let (out, changes) = migrate_shell_config(&raw).unwrap();
        assert!(
            out.is_none() && changes.is_empty(),
            "live frameBars must already be current: changes={changes:?}"
        );

        // The same store with frameBars.version deleted must migrate back to
        // exactly the live values.
        let mut stale_config: Value = serde_json::from_slice(&raw).unwrap();
        stale_config
            .get_mut("frameBars")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("version");
        let stale = serde_json::to_vec(&stale_config).unwrap();
        let (migrated, changes) = migrate_shell_config(&stale).unwrap();
        assert!(
            !changes.is_empty(),
            "an unversioned frameBars store must migrate"
        );
        let migrated_cfg = parse(migrated.as_ref().unwrap());
        assert_eq!(
            canonical_json(migrated_cfg.get("frameBars").unwrap()),
            canonical_json(&current_frame_bars),
            "migration changed effective frameBars values"
        );
        let (out2, changes2) = migrate_shell_config(migrated.as_ref().unwrap()).unwrap();
        assert!(
            out2.is_none() && changes2.is_empty(),
            "migrated frameBars must be idempotent"
        );
    }

    #[test]
    fn migrate_shell_config_converges_menus() {
        let before = br#"{
        "frameBars": {
            "style": "slate-frame",
            "menus": {
                "launcher": { "anchor": "left", "minWidth": 420, "expansion": "always", "widgets": ["launcher"] },
                "quick-settings": { "anchor": "left", "minWidth": 410, "expansion": "always", "widgets": ["clock", "network", "audio-output"] },
                "clock": { "anchor": "top", "minWidth": 280, "expansion": "never", "widgets": ["clock"] }
            }
        }
    }"#;
        let (out, changes) = migrate_shell_config(before).unwrap();
        assert!(!changes.is_empty(), "pre-parity menus should converge");
        let cfg = parse(out.as_ref().unwrap());
        let menus = cfg["frameBars"]["menus"].clone();
        assert!(
            menus.get("launcher").is_none(),
            "retired launcher menu survived: {menus}"
        );
        let qs = menus
            .get("quick-settings")
            .expect("quick-settings menu was removed");
        assert_eq!(
            qs["widgets"],
            serde_json::json!(["clock", "network", "audio-output"])
        );
        let (out2, changes2) = migrate_shell_config(out.as_ref().unwrap()).unwrap();
        assert!(
            out2.is_none() && changes2.is_empty(),
            "menu convergence must be idempotent"
        );
    }

    #[test]
    fn migrate_shell_config_drops_every_retired_key() {
        let mut cfg = serde_json::json!({"fontScale": 0.96, "osdOpacity": 0.8});
        for key in RETIRED_SHELL_KEYS {
            cfg[key] = Value::String("carried".to_string());
        }
        let raw = serde_json::to_vec(&cfg).unwrap();
        let (out, changes) = migrate_shell_config(&raw).unwrap();
        assert!(!changes.is_empty(), "retired keys should migrate");
        let got = parse(out.as_ref().unwrap());
        for key in RETIRED_SHELL_KEYS {
            assert!(
                got.get(*key).is_none(),
                "retired key {key} survived migration"
            );
        }
        assert_eq!(got["fontScale"], serde_json::json!(0.96));
        assert_eq!(got["osdOpacity"], serde_json::json!(0.8));
        assert!(got.get("frameBars").is_some());
        let (out2, changes2) = migrate_shell_config(out.as_ref().unwrap()).unwrap();
        assert!(
            out2.is_none() && changes2.is_empty(),
            "retired-key migration must be idempotent"
        );
    }
}
