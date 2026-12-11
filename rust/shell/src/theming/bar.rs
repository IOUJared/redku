//! bar.go: the `redku-shell bar ...` CLI verbs over the qsbar layout in
//! shell.json (qsbar.layout). The layout algebra is pure; the verbs read
//! the widget catalogue and installed plugins, validate against them,
//! and write through the settings store (or redku-plugins-place for
//! plugins). No plugin code executes here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::SettingsStore;

const BAR_FORMS: &[&str] = &["full", "fit", "dock", "notch", "islands"];
const SHIPPED_OFF: &[&str] = &["power", "bluetooth"];

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct CatalogWidget {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub gloss: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default, rename = "visKey")]
    pub vis_key: String,
    #[serde(default)]
    pub settings: Vec<CatalogSetting>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(crate) struct CatalogSetting {
    #[serde(default)]
    pub key: String,
    #[serde(rename = "type", default)]
    pub typ: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default, rename = "visKey")]
    pub vis_key: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub(crate) struct BarLayout {
    #[serde(default)]
    pub version: i64,
    #[serde(default)]
    pub left: Vec<String>,
    #[serde(default)]
    pub center: Vec<String>,
    #[serde(default)]
    pub right: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct KnownWidget {
    pub id: String,
    pub section: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Placement {
    pub has_index: bool,
    pub index: i64,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct ListRow {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "label")]
    pub label: String,
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "section")]
    pub section: String,
    #[serde(rename = "index")]
    pub index: usize,
    #[serde(rename = "shown")]
    pub shown: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct WidgetMeta {
    pub label: String,
    pub kind: String,
    pub shown: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PluginInfo {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default)]
struct PluginState {
    enabled: bool,
    host: String,
}

pub(crate) fn shipped_layout() -> BarLayout {
    BarLayout {
        version: 1,
        left: ["launcher", "workspaces", "status", "vitals", "volume"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        center: vec!["clock".to_string()],
        right: [
            "media",
            "quick",
            "network",
            "power",
            "storage",
            "bluetooth",
            "layout",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    }
}

pub(crate) fn layout_defaults(cat: &[CatalogWidget]) -> BarLayout {
    let ids: HashSet<&str> = cat.iter().map(|w| w.id.as_str()).collect();
    let filter = |xs: &[String]| -> Vec<String> {
        xs.iter()
            .filter(|id| ids.contains(id.as_str()))
            .cloned()
            .collect()
    };
    let ship = shipped_layout();
    BarLayout {
        version: 1,
        left: filter(&ship.left),
        center: filter(&ship.center),
        right: filter(&ship.right),
    }
}

pub(crate) fn visibility_defaults(cat: &[CatalogWidget]) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    for w in cat {
        if !w.vis_key.is_empty() {
            out.insert(
                w.vis_key.clone(),
                !SHIPPED_OFF.iter().any(|x| *x == w.vis_key),
            );
        }
        for s in &w.settings {
            if s.vis_key == Some(true) {
                out.insert(s.key.clone(), !SHIPPED_OFF.iter().any(|x| *x == s.key));
            }
        }
    }
    out
}

fn remove_id(ids: &[String], id: &str) -> Vec<String> {
    ids.iter().filter(|x| x.as_str() != id).cloned().collect()
}

fn index_of(ids: &[String], id: &str) -> Option<usize> {
    ids.iter().position(|x| x == id)
}

fn insert_at(ids: &[String], idx: i64, id: &str) -> Vec<String> {
    let idx = idx.clamp(0, ids.len() as i64) as usize;
    let mut out: Vec<String> = ids[..idx].to_vec();
    out.push(id.to_string());
    out.extend_from_slice(&ids[idx..]);
    out
}

pub(crate) fn valid_section(s: &str) -> bool {
    matches!(s, "left" | "center" | "right")
}

pub(crate) fn layout_move(
    l: &BarLayout,
    id: &str,
    section: &str,
    p: &Placement,
) -> Result<BarLayout, String> {
    if !valid_section(section) {
        return Err(format!("unknown section {section:?}"));
    }
    let mut out = BarLayout {
        version: if l.version == 0 { 1 } else { l.version },
        left: remove_id(&l.left, id),
        center: remove_id(&l.center, id),
        right: remove_id(&l.right, id),
    };
    let target: Vec<String> = match section {
        "left" => out.left.clone(),
        "center" => out.center.clone(),
        _ => out.right.clone(),
    };
    let mut idx = target.len() as i64;
    if !p.before.is_empty() {
        match index_of(&target, &p.before) {
            Some(i) => idx = i as i64,
            None => {
                return Err(format!(
                    "unknown anchor {:?} in section {}",
                    p.before, section
                ))
            }
        }
    } else if !p.after.is_empty() {
        match index_of(&target, &p.after) {
            Some(i) => idx = i as i64 + 1,
            None => {
                return Err(format!(
                    "unknown anchor {:?} in section {}",
                    p.after, section
                ))
            }
        }
    } else if p.has_index {
        idx = p.index;
    }
    let target = insert_at(&target, idx, id);
    match section {
        "left" => out.left = target,
        "center" => out.center = target,
        _ => out.right = target,
    }
    Ok(out)
}

pub(crate) fn normalize_layout(l: &BarLayout, known: &[KnownWidget]) -> BarLayout {
    let mut section_of: HashMap<String, String> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for k in known {
        if !section_of.contains_key(&k.id) {
            order.push(k.id.clone());
        }
        let sec = if valid_section(&k.section) {
            k.section.clone()
        } else {
            "right".to_string()
        };
        section_of.insert(k.id.clone(), sec);
    }
    let mut seen: HashSet<String> = HashSet::new();
    let keep = |ids: &[String], seen: &mut HashSet<String>| -> Vec<String> {
        let mut out = Vec::new();
        for id in ids {
            if seen.contains(id) || !section_of.contains_key(id) {
                continue;
            }
            seen.insert(id.clone());
            out.push(id.clone());
        }
        out
    };
    let mut out = BarLayout {
        version: if l.version == 0 { 1 } else { l.version },
        left: keep(&l.left, &mut seen),
        center: keep(&l.center, &mut seen),
        right: keep(&l.right, &mut seen),
    };
    for id in &order {
        if seen.contains(id) {
            continue;
        }
        seen.insert(id.clone());
        match section_of.get(id).map(|s| s.as_str()) {
            Some("left") => out.left.push(id.clone()),
            Some("center") => out.center.push(id.clone()),
            _ => out.right.push(id.clone()),
        }
    }
    out
}

pub(crate) fn bar_list_rows(l: &BarLayout, meta: &HashMap<String, WidgetMeta>) -> Vec<ListRow> {
    let mut rows = Vec::new();
    for (section, ids) in [
        ("left", &l.left),
        ("center", &l.center),
        ("right", &l.right),
    ] {
        for (i, id) in ids.iter().enumerate() {
            let Some(md) = meta.get(id) else {
                continue;
            };
            rows.push(ListRow {
                id: id.clone(),
                label: md.label.clone(),
                kind: md.kind.clone(),
                section: section.to_string(),
                index: i,
                shown: md.shown,
            });
        }
    }
    rows
}

// --- catalogue and plugin loading ----------------------------------------------

fn shell_dir() -> String {
    std::env::var("REDKU_SHELL_DIR").unwrap_or_default()
}

pub(crate) fn shell_catalog_path() -> PathBuf {
    let base = if !shell_dir().is_empty() {
        PathBuf::from(shell_dir()).join("quickshell").join("shell")
    } else {
        let config_root = match std::env::var("XDG_CONFIG_HOME") {
            Ok(d) if !d.is_empty() => PathBuf::from(d),
            _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"),
        };
        config_root.join("quickshell").join("shell")
    };
    base.join("modules")
        .join("bar")
        .join("barstyles")
        .join("qsbar")
        .join("core")
        .join("widgets.json")
}

pub(crate) fn load_catalog(path: &Path) -> Result<Vec<CatalogWidget>, String> {
    let bytes =
        std::fs::read(path).map_err(|_| format!("catalogue not found at {}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("parse catalogue: {e}"))
}

fn data_home() -> PathBuf {
    match std::env::var("XDG_DATA_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("share"),
    }
}

fn plugins_place_tool() -> String {
    if !shell_dir().is_empty() {
        return PathBuf::from(shell_dir())
            .join("quickshell")
            .join("plugins")
            .join("redku-plugins-place")
            .to_string_lossy()
            .to_string();
    }
    "redku-plugins-place".to_string()
}

pub(crate) fn load_installed_plugins() -> Vec<PluginInfo> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(pd) = std::env::var("REDKU_PLUGINS_DIR") {
        for d in pd.split(':') {
            if !d.is_empty() {
                dirs.push(PathBuf::from(d));
            }
        }
    }
    dirs.push(data_home().join("redku").join("plugins"));
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<PluginInfo> = Vec::new();
    for dir in &dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let man_path = entry.path().join("manifest.json");
            let bytes = match std::fs::read(&man_path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let manifest: serde_json::Map<String, serde_json::Value> =
                match serde_json::from_slice(&bytes) {
                    Ok(m) => m,
                    Err(_) => continue,
                };
            let id = manifest
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            out.push(PluginInfo {
                id,
                dir: entry.path(),
                manifest,
            });
        }
    }
    out
}

pub(crate) fn bar_capable_plugins(all: &[PluginInfo]) -> Vec<PluginInfo> {
    all.iter()
        .filter(|p| plugin_hosts(p).iter().any(|h| h == "topbarGlyph"))
        .cloned()
        .collect()
}

fn load_plugins_state() -> HashMap<String, PluginState> {
    let mut out = HashMap::new();
    let path = super::perfconfig::ryoku_config_dir().join("plugins.json");
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return out,
    };
    let raw: serde_json::Map<String, serde_json::Value> = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(_) => return out,
    };
    for (id, v) in raw {
        let Some(m) = v.as_object() else {
            continue;
        };
        out.insert(
            id,
            PluginState {
                enabled: m.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false),
                host: m
                    .get("host")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    out
}

fn str_field(m: &serde_json::Map<String, serde_json::Value>, key: &str) -> String {
    m.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn plugin_name(p: &PluginInfo) -> String {
    let n = str_field(&p.manifest, "name");
    if n.is_empty() {
        p.id.clone()
    } else {
        n
    }
}

fn plugin_hosts(p: &PluginInfo) -> Vec<String> {
    to_string_slice(p.manifest.get("hosts"))
}

fn plugin_default_section(p: &PluginInfo) -> String {
    let bar = p
        .manifest
        .get("defaults")
        .and_then(|d| d.get("bar"))
        .and_then(|b| b.as_object());
    match bar.and_then(|b| b.get("section")).and_then(|v| v.as_str()) {
        Some(s) if valid_section(s) => s.to_string(),
        _ => "right".to_string(),
    }
}

fn plugin_settings_list(p: &PluginInfo) -> Vec<serde_json::Value> {
    p.manifest
        .get("metadata")
        .and_then(|m| m.get("settings"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

fn plugin_setting<'a>(
    p: &'a PluginInfo,
    settings: &'a [serde_json::Value],
    key: &str,
) -> Option<&'a serde_json::Value> {
    let _ = p;
    settings.iter().find(|s| {
        s.as_object()
            .and_then(|m| m.get("key"))
            .and_then(|v| v.as_str())
            == Some(key)
    })
}

fn known_widgets(cat: &[CatalogWidget], plugins: &[PluginInfo]) -> Vec<KnownWidget> {
    let mut out: Vec<KnownWidget> = cat
        .iter()
        .map(|w| KnownWidget {
            id: w.id.clone(),
            section: "right".to_string(),
        })
        .collect();
    for p in plugins {
        out.push(KnownWidget {
            id: p.id.clone(),
            section: plugin_default_section(p),
        });
    }
    out
}

fn find_widget<'a>(cat: &'a [CatalogWidget], id: &str) -> Option<&'a CatalogWidget> {
    cat.iter().find(|w| w.id == id)
}

fn find_setting<'a>(w: &'a CatalogWidget, key: &str) -> Option<&'a CatalogSetting> {
    w.settings.iter().find(|s| s.key == key)
}

fn find_plugin<'a>(plugins: &'a [PluginInfo], id: &str) -> Option<&'a PluginInfo> {
    plugins.iter().find(|p| p.id == id)
}

pub(crate) fn to_string_slice(v: Option<&serde_json::Value>) -> Vec<String> {
    match v.and_then(|x| x.as_array()) {
        Some(arr) => arr
            .iter()
            .filter_map(|e| e.as_str().map(|s| s.to_string()))
            .collect(),
        None => Vec::new(),
    }
}

// --- settings frame access -----------------------------------------------------

pub(crate) fn parse_layout(frame: &serde_json::Map<String, serde_json::Value>) -> BarLayout {
    let Some(qs) = frame.get("qsbar").and_then(|v| v.as_object()) else {
        return shipped_layout();
    };
    let Some(lm) = qs.get("layout").and_then(|v| v.as_object()) else {
        return shipped_layout();
    };
    BarLayout {
        version: lm.get("version").and_then(|v| v.as_i64()).unwrap_or(1),
        left: to_string_slice(lm.get("left")),
        center: to_string_slice(lm.get("center")),
        right: to_string_slice(lm.get("right")),
    }
}

pub(crate) fn parse_widgets(
    frame: &serde_json::Map<String, serde_json::Value>,
) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    if let Some(w) = frame
        .get("qsbar")
        .and_then(|v| v.as_object())
        .and_then(|qs| qs.get("widgets"))
        .and_then(|v| v.as_object())
    {
        for (k, v) in w {
            if let Some(b) = v.as_bool() {
                out.insert(k.clone(), b);
            }
        }
    }
    out
}

// --- verb dispatch ---------------------------------------------------------------

pub(crate) fn bar_cli(args: &[String]) -> String {
    match crate::settings::global_store() {
        Some(store) => bar_cli_with_store(args, &store),
        None => bar_cli_no_store(args),
    }
}

fn bar_cli_no_store(args: &[String]) -> String {
    // Go without a settings store: list/catalog still work on an empty
    // frame; mutating verbs report "settings not ready" at their patch.
    match args[0].as_str() {
        "list" => bar_list_empty(args),
        "catalog" => bar_catalog_empty(args),
        "move" | "show" | "hide" | "set" | "position" | "form" | "defaults" => {
            // Validate shape first like Go, then the not-ready error at the
            // point Go patches.
            match args[0].as_str() {
                "position" => {
                    if args.len() != 2 || (args[1] != "top" && args[1] != "bottom") {
                        "err bar: position expects top or bottom".to_string()
                    } else {
                        "err bar: settings not ready".to_string()
                    }
                }
                "form" => {
                    if args.len() != 2 || !BAR_FORMS.iter().any(|f| *f == args[1]) {
                        "err bar: form expects full|fit|dock|notch|islands".to_string()
                    } else {
                        "err bar: settings not ready".to_string()
                    }
                }
                _ => "err bar: settings not ready".to_string(),
            }
        }
        "settings" => bar_settings(&args[1..]),
        other => format!("err bar: unknown verb {other}"),
    }
}

fn bar_list_empty(args: &[String]) -> String {
    let frame = serde_json::Map::new();
    bar_list(&frame, has_json_flag(&args[1..]))
}

fn bar_catalog_empty(args: &[String]) -> String {
    bar_catalog(has_json_flag(&args[1..]))
}

pub(crate) fn bar_cli_with_store(args: &[String], store: &SettingsStore) -> String {
    match args[0].as_str() {
        "list" => bar_list(&store.raw_snapshot(), has_json_flag(&args[1..])),
        "catalog" => bar_catalog(has_json_flag(&args[1..])),
        "move" => bar_move(store, &args[1..]),
        "show" => bar_show_hide(store, &args[1..], true),
        "hide" => bar_show_hide(store, &args[1..], false),
        "set" => bar_set(store, &args[1..]),
        "position" => bar_position(store, &args[1..]),
        "form" => bar_form(store, &args[1..]),
        "defaults" => bar_defaults(store),
        "settings" => bar_settings(&args[1..]),
        other => format!("err bar: unknown verb {other}"),
    }
}

fn has_json_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
}

fn bar_list(frame: &serde_json::Map<String, serde_json::Value>, as_json: bool) -> String {
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    let plugins = bar_capable_plugins(&load_installed_plugins());
    let known = known_widgets(&cat, &plugins);
    let layout = normalize_layout(&parse_layout(frame), &known);
    let widgets = parse_widgets(frame);
    let state = load_plugins_state();
    let mut meta: HashMap<String, WidgetMeta> = HashMap::new();
    for w in &cat {
        let mut shown = true;
        if !w.vis_key.is_empty() {
            shown = match widgets.get(&w.vis_key) {
                Some(v) => *v,
                None => !SHIPPED_OFF.iter().any(|x| *x == w.vis_key),
            };
        }
        meta.insert(
            w.id.clone(),
            WidgetMeta {
                label: w.label.clone(),
                kind: "builtin".to_string(),
                shown,
            },
        );
    }
    for p in &plugins {
        let st = state.get(&p.id).cloned().unwrap_or_default();
        meta.insert(
            p.id.clone(),
            WidgetMeta {
                label: plugin_name(p),
                kind: "plugin".to_string(),
                shown: st.enabled && st.host == "topbarGlyph",
            },
        );
    }
    let rows = bar_list_rows(&layout, &meta);
    if as_json {
        return serde_json::to_string(&rows).unwrap_or_default();
    }
    let mut out = String::new();
    for r in &rows {
        let shown = if r.shown { "shown" } else { "hidden" };
        out.push_str(&format!(
            "{:<6} {:>2}  {:<12} {:<8} {:<6}  {}\n",
            r.section, r.index, r.id, r.kind, shown, r.label
        ));
    }
    out.trim_end_matches('\n').to_string()
}

fn catalog_settings_view(ss: &[CatalogSetting]) -> Vec<serde_json::Value> {
    ss.iter()
        .map(|s| {
            let mut m = serde_json::Map::new();
            m.insert("key".to_string(), serde_json::json!(s.key));
            m.insert("type".to_string(), serde_json::json!(s.typ));
            if !s.label.is_empty() {
                m.insert("label".to_string(), serde_json::json!(s.label));
            }
            if !s.options.is_empty() {
                m.insert("options".to_string(), serde_json::json!(s.options));
            }
            if let Some(min) = s.min {
                m.insert("min".to_string(), serde_json::json!(min));
            }
            if let Some(max) = s.max {
                m.insert("max".to_string(), serde_json::json!(max));
            }
            serde_json::Value::Object(m)
        })
        .collect()
}

fn bar_catalog(as_json: bool) -> String {
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    let plugins = bar_capable_plugins(&load_installed_plugins());
    let mut entries: Vec<serde_json::Value> = Vec::new();
    for w in &cat {
        entries.push(serde_json::json!({
            "id": w.id, "label": w.label, "gloss": w.gloss, "category": w.category,
            "desc": w.desc, "kind": "builtin", "official": true, "pluginDir": "",
            "settings": catalog_settings_view(&w.settings),
        }));
    }
    for p in &plugins {
        entries.push(serde_json::json!({
            "id": p.id, "label": plugin_name(p), "gloss": "", "category": "Plugin",
            "desc": p.manifest.get("description").and_then(|v| v.as_str()).unwrap_or(""),
            "kind": "plugin",
            "official": p.manifest.get("official").and_then(|v| v.as_bool()).unwrap_or(false),
            "author": p.manifest.get("author").and_then(|v| v.as_str()).unwrap_or(""),
            "version": p.manifest.get("version").and_then(|v| v.as_str()).unwrap_or(""),
            "pluginDir": p.dir.to_string_lossy(),
            "hosts": plugin_hosts(p),
            "settings": plugin_settings_list(p),
        }));
    }
    if as_json {
        return serde_json::to_string(&entries).unwrap_or_default();
    }
    let mut out = String::new();
    for e in &entries {
        out.push_str(&format!(
            "{:<12} {:<8} {}\n",
            e.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            e.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
            e.get("label").and_then(|v| v.as_str()).unwrap_or("")
        ));
    }
    out.trim_end_matches('\n').to_string()
}

fn bar_move(store: &SettingsStore, args: &[String]) -> String {
    if args.is_empty() {
        return "err bar: move needs a widget id".to_string();
    }
    let id = args[0].clone();
    let mut section = String::new();
    let mut p = Placement::default();
    let rest = &args[1..];
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--section" => {
                i += 1;
                if i >= rest.len() {
                    return "err bar: --section needs a value".to_string();
                }
                section = rest[i].clone();
            }
            "--index" => {
                i += 1;
                if i >= rest.len() {
                    return "err bar: --index needs a value".to_string();
                }
                match rest[i].parse::<i64>() {
                    Ok(n) => {
                        p.has_index = true;
                        p.index = n;
                    }
                    Err(_) => return "err bar: --index must be an integer".to_string(),
                }
            }
            "--before" => {
                i += 1;
                if i >= rest.len() {
                    return "err bar: --before needs a value".to_string();
                }
                p.before = rest[i].clone();
            }
            "--after" => {
                i += 1;
                if i >= rest.len() {
                    return "err bar: --after needs a value".to_string();
                }
                p.after = rest[i].clone();
            }
            other => return format!("err bar: unknown flag {other}"),
        }
        i += 1;
    }
    if section.is_empty() {
        return "err bar: move needs --section <left|center|right>".to_string();
    }
    if !valid_section(&section) {
        return format!("err bar: unknown section {section}");
    }
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    let plugins = bar_capable_plugins(&load_installed_plugins());
    let known = known_widgets(&cat, &plugins);
    if !known.iter().any(|k| k.id == id) {
        return format!("err bar: unknown widget {id}");
    }
    let frame = store.raw_snapshot();
    let layout = normalize_layout(&parse_layout(&frame), &known);
    match layout_move(&layout, &id, &section, &p) {
        Ok(moved) => patch_layout(store, moved),
        Err(e) => format!("err bar: {e}"),
    }
}

fn patch_layout(store: &SettingsStore, l: BarLayout) -> String {
    let value = serde_json::to_value(&l).unwrap_or(serde_json::Value::Null);
    match store.patch("qsbar.layout", Some(value)) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err bar: {e}"),
    }
}

fn bar_show_hide(store: &SettingsStore, args: &[String], on: bool) -> String {
    if args.is_empty() {
        return "err bar: expected a widget id".to_string();
    }
    let id = &args[0];
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    if let Some(w) = find_widget(&cat, id) {
        if w.vis_key.is_empty() {
            return format!("err bar: {id} is always shown and has no visibility toggle");
        }
        return match store.patch(
            &format!("qsbar.widgets.{}", w.vis_key),
            Some(serde_json::json!(on)),
        ) {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err bar: {e}"),
        };
    }
    let plugins = bar_capable_plugins(&load_installed_plugins());
    if find_plugin(&plugins, id).is_some() {
        return plugin_show(id, on);
    }
    format!("err bar: unknown widget {id}")
}

fn run_place(args: &[String]) -> Result<String, String> {
    let tool = plugins_place_tool();
    match std::process::Command::new(&tool).args(args).output() {
        Ok(out) => {
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            if out.status.success() {
                Ok(text)
            } else {
                Err(place_err(
                    &text,
                    &format!("exit {}", out.status.code().unwrap_or(-1)),
                ))
            }
        }
        Err(e) => Err(place_err("", &e.to_string())),
    }
}

fn place_err(out: &str, err: &str) -> String {
    let out = out.trim();
    if !out.is_empty() {
        format!("redku-plugins-place: {out}")
    } else {
        format!("redku-plugins-place: {err}")
    }
}

fn plugin_show(id: &str, on: bool) -> String {
    if on {
        if let Err(e) = run_place(&[id.to_string(), "enabled".to_string(), "true".to_string()]) {
            return format!("err bar: {e}");
        }
        if let Err(e) = run_place(&[
            id.to_string(),
            "host".to_string(),
            "topbarGlyph".to_string(),
        ]) {
            return format!("err bar: {e}");
        }
        return "ok".to_string();
    }
    match run_place(&[id.to_string(), "enabled".to_string(), "false".to_string()]) {
        Ok(_) => "ok".to_string(),
        Err(e) => format!("err bar: {e}"),
    }
}

fn bar_set(store: &SettingsStore, args: &[String]) -> String {
    if args.len() < 3 {
        return "err bar: set needs <id> <key> <value>".to_string();
    }
    let id = &args[0];
    let key = &args[1];
    let value = args[2..].join(" ");
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    if let Some(w) = find_widget(&cat, id) {
        let Some(s) = find_setting(w, key) else {
            return format!("err bar: unknown setting {key} for {id}");
        };
        let v = match validate_builtin_setting(s, &value) {
            Ok(v) => v,
            Err(e) => return format!("err bar: {e}"),
        };
        let mut path = format!("qsbar.{key}");
        let mut v = v;
        if key == "clock12h" {
            path = "general.clock_format_24_h".to_string();
            let twelve = v.as_bool().unwrap_or(false);
            v = serde_json::json!(!twelve);
        }
        return match store.patch(&path, Some(v)) {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err bar: {e}"),
        };
    }
    let plugins = bar_capable_plugins(&load_installed_plugins());
    if let Some(p) = find_plugin(&plugins, id) {
        let settings = plugin_settings_list(p);
        let Some(ms) = plugin_setting(p, &settings, key) else {
            return format!("err bar: unknown setting {key} for {id}");
        };
        let v = match validate_plugin_setting(ms, &value) {
            Ok(v) => v,
            Err(e) => return format!("err bar: {e}"),
        };
        let obj = serde_json::json!({ key: v });
        return match run_place(&[id.clone(), "settings".to_string(), obj.to_string()]) {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("err bar: {e}"),
        };
    }
    format!("err bar: unknown widget {id}")
}

pub(crate) fn validate_builtin_setting(
    s: &CatalogSetting,
    raw: &str,
) -> Result<serde_json::Value, String> {
    match s.typ.as_str() {
        "choice" => {
            if !s.options.iter().any(|o| o == raw) {
                return Err(format!("{raw:?} is not one of: {}", s.options.join(", ")));
            }
            Ok(serde_json::json!(raw))
        }
        "toggle" => match parse_bool_arg(raw) {
            Some(b) => Ok(serde_json::json!(b)),
            None => Err(format!(
                "{raw:?} is not a boolean (use on/off or true/false)"
            )),
        },
        "multi" => {
            let parts = split_csv(raw);
            for p in &parts {
                if !s.options.iter().any(|o| o == p) {
                    return Err(format!("{p:?} is not one of: {}", s.options.join(", ")));
                }
            }
            Ok(serde_json::json!(parts))
        }
        "int" => {
            let n: i64 = match raw.trim().parse() {
                Ok(n) => n,
                Err(_) => return Err(format!("{raw:?} is not an integer")),
            };
            if let Some(min) = s.min {
                if n < min {
                    return Err(format!("{n} is below the minimum {min}"));
                }
            }
            if let Some(max) = s.max {
                if n > max {
                    return Err(format!("{n} is above the maximum {max}"));
                }
            }
            Ok(serde_json::json!(n))
        }
        "text" => Ok(serde_json::json!(raw)),
        other => Err(format!("unsupported setting type {other:?}")),
    }
}

fn go_g(f: f64) -> String {
    // Go %g for the magnitudes in play: shortest form, no exponent.
    if f == f.trunc() && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        format!("{f}")
    }
}

pub(crate) fn validate_plugin_setting(
    ms: &serde_json::Value,
    raw: &str,
) -> Result<serde_json::Value, String> {
    let typ = ms.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match typ {
        "toggle" => match parse_bool_arg(raw) {
            Some(b) => Ok(serde_json::json!(b)),
            None => Err(format!(
                "{raw:?} is not a boolean (use on/off or true/false)"
            )),
        },
        "choice" => {
            let opts = plugin_choice_values(ms.get("options"));
            if !opts.iter().any(|o| o == raw) {
                return Err(format!("{raw:?} is not one of: {}", opts.join(", ")));
            }
            Ok(serde_json::json!(raw))
        }
        "slider" => {
            let f: f64 = match raw.trim().parse() {
                Ok(f) => f,
                Err(_) => return Err(format!("{raw:?} is not a number")),
            };
            if let Some(mn) = ms.get("min").and_then(|v| v.as_f64()) {
                if f < mn {
                    return Err(format!("{} is below the minimum {}", go_g(f), go_g(mn)));
                }
            }
            if let Some(mx) = ms.get("max").and_then(|v| v.as_f64()) {
                if f > mx {
                    return Err(format!("{} is above the maximum {}", go_g(f), go_g(mx)));
                }
            }
            Ok(serde_json::json!(f))
        }
        "int" => {
            let n: i64 = match raw.trim().parse() {
                Ok(n) => n,
                Err(_) => return Err(format!("{raw:?} is not an integer")),
            };
            Ok(serde_json::json!(n))
        }
        _ => Ok(serde_json::json!(raw)),
    }
}

fn plugin_choice_values(v: Option<&serde_json::Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.and_then(|x| x.as_array()) {
        for e in arr {
            match e {
                serde_json::Value::String(s) => out.push(s.clone()),
                serde_json::Value::Object(m) => {
                    if let Some(val) = m.get("value").and_then(|x| x.as_str()) {
                        out.push(val.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    out
}

pub(crate) fn parse_bool_arg(s: &str) -> Option<bool> {
    match s.trim().to_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

pub(crate) fn split_csv(s: &str) -> Vec<String> {
    s.split(',')
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn bar_position(store: &SettingsStore, args: &[String]) -> String {
    if args.len() != 1 || (args[0] != "top" && args[0] != "bottom") {
        return "err bar: position expects top or bottom".to_string();
    }
    match store.patch("qsbar.barPosition", Some(serde_json::json!(args[0]))) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err bar: {e}"),
    }
}

fn bar_form(store: &SettingsStore, args: &[String]) -> String {
    if args.len() != 1 || !BAR_FORMS.iter().any(|f| *f == args[0]) {
        return "err bar: form expects full|fit|dock|notch|islands".to_string();
    }
    match store.patch("qsbar.barShellStyle", Some(serde_json::json!(args[0]))) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err bar: {e}"),
    }
}

fn bar_defaults(store: &SettingsStore) -> String {
    let cat = match load_catalog(&shell_catalog_path()) {
        Ok(c) => c,
        Err(e) => return format!("err bar: {e}"),
    };
    let layout = serde_json::to_value(layout_defaults(&cat)).unwrap_or(serde_json::Value::Null);
    if let Err(e) = store.patch("qsbar.layout", Some(layout)) {
        return format!("err bar: {e}");
    }
    let vis = visibility_defaults(&cat);
    let vis_value = serde_json::Value::Object(
        vis.iter()
            .map(|(k, v)| (k.clone(), serde_json::json!(v)))
            .collect(),
    );
    if let Err(e) = store.patch("qsbar.widgets", Some(vis_value)) {
        return format!("err bar: {e}");
    }
    "ok".to_string()
}

fn bar_settings(args: &[String]) -> String {
    let route = args.first().cloned().unwrap_or_default();
    let mut argv: Vec<String> = super::qs_select("shell");
    argv.extend([
        "ipc".to_string(),
        "call".to_string(),
        "qsbar".to_string(),
        "settings".to_string(),
        route,
    ]);
    std::thread::spawn(move || {
        let _ = std::process::Command::new("qs").args(&argv).status();
    });
    "ok".to_string()
}
