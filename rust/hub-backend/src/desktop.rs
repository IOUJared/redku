//! The Hub's `desktop` verb: settings that describe the desktop as a
//! whole. The neutral window-manager store is one part; toolkit
//! appearance shared by every compositor is another. Mirrors
//! `desktop.go`; enumeration lives in `desktop_enum`, icon themes in
//! `icon_theme`, and palette schemes in `schemes`.

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

use redku_wm::Client;
use redku_wm_protocol::{ACTION_CONFIG_RELOAD, ACTION_CURSOR_SET};

#[path = "desktop_enum.rs"]
pub mod desktop_enum;
#[path = "icon_theme.rs"]
pub mod icon_theme;
#[path = "schemes.rs"]
pub mod schemes;

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn getppid() -> i32;
}

const LOCK_EX: i32 = 2;
const LOCK_UN: i32 = 8;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn ryoku_config_dir() -> PathBuf {
    crate::paths::config_home().join("redku")
}

pub fn desktop_store_path() -> PathBuf {
    ryoku_config_dir().join("desktop.json")
}

pub fn desktop_preview_path() -> PathBuf {
    ryoku_config_dir().join(".desktop-preview.json")
}

pub fn shell_store_path() -> PathBuf {
    ryoku_config_dir().join("shell.json")
}

#[allow(dead_code)]
pub fn brand_store_path() -> PathBuf {
    ryoku_config_dir().join("brand.json")
}

/// The compositor config tree the import layerer still writes a
/// user.lua block into; the generated config is the provider's.
#[allow(dead_code)]
pub fn hypr_config_dir() -> PathBuf {
    crate::paths::config_home().join("hypr")
}

fn store_path_string() -> String {
    desktop_store_path().to_string_lossy().into_owned()
}

/// Resolves the active provider through `redku-wm` detection
/// (`REDKU_WM` honoured there). Go caches one client process-wide via
/// `sync.Once`; detection here is env-only, so each call opens fresh
/// and a changed `REDKU_WM` is never masked by a stale binary name.
pub fn desktop_client() -> std::sync::Arc<Client> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(String, String, std::sync::Arc<Client>)>> = Mutex::new(None);
    let key = redku_wm::detect::session_identity();
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((wm_env, his, client)) = &*cache {
        if *wm_env == key.0 && *his == key.1 {
            return client.clone();
        }
    }
    let client = std::sync::Arc::new(Client::open());
    *cache = Some((key.0, key.1, client.clone()));
    client
}

/// The store's compositor split, read from the provider's namespaced
/// `defaults` once per call: the `wm.<provider>` namespace name and
/// the sections that live under it. Rice and import address the store
/// by flat section name; this routes each exclusive into that
/// namespace so it never collides with a GUI save.
#[allow(dead_code)]
type WmSplitCache = std::sync::Mutex<Option<(String, String, (String, HashSet<String>))>>;

pub fn wm_split() -> (String, HashSet<String>) {
    use std::sync::Mutex;
    static CACHE: WmSplitCache = Mutex::new(None);
    let key = (
        std::env::var("REDKU_WM").unwrap_or_default(),
        std::env::var("PATH").unwrap_or_default(),
    );
    {
        let cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((wm_env, path, split)) = &*cache {
            if *wm_env == key.0 && *path == key.1 {
                return split.clone();
            }
        }
    }
    let computed = wm_split_uncached();
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    *cache = Some((key.0, key.1, computed.clone()));
    computed
}

fn wm_split_uncached() -> (String, HashSet<String>) {
    let mut namespace = String::new();
    let mut sections: HashSet<String> = HashSet::new();
    if let Ok(bytes) = desktop_client().defaults() {
        if let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(Value::Object(wm)) = root.get("wm") {
                for (name, provider_sections) in wm {
                    if let Value::Object(map) = provider_sections {
                        namespace = name.clone();
                        sections = map.keys().cloned().collect();
                    }
                }
            }
        }
    }
    (namespace, sections)
}

pub fn run_desktop(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(verb) = args.first().map(String::as_str) else {
        return Err("desktop needs get|defaults|schema|unhonored|save|preview|restore|set-rebind|keybind|cursors|icons|icon-theme|layouts|variants|plugins|scheme|anim-preset".to_string());
    };
    match verb {
        "get" => {
            let merged = effective_store();
            print_json(out, &Value::Object(merged))
        }
        "defaults" => forward_defaults(out),
        "schema" => forward_schema(out),
        "unhonored" => forward_unhonored(out),
        "save" => {
            let Some(raw) = args.get(1) else {
                return Err("desktop save needs a JSON argument".to_string());
            };
            save_desktop(raw)
        }
        "preview" => {
            let Some(raw) = args.get(1) else {
                return Err("desktop preview needs a JSON argument".to_string());
            };
            preview_desktop(raw)
        }
        "restore" => {
            restore_desktop();
            Ok(())
        }
        "set-rebind" => {
            let Some(def) = args.get(1) else {
                return Err("desktop set-rebind needs a default chord".to_string());
            };
            let chosen = args.get(2).map(String::as_str).unwrap_or("");
            set_rebind(def, chosen)
        }
        "keybind" => {
            if args.len() != 4 || (args[1] != "add" && args[1] != "remove") {
                return Err("desktop keybind needs add|remove <keys> <command>".to_string());
            }
            set_custom_keybind(args[1] == "add", &args[2], &args[3])
        }
        "plugins" => plugins_desktop(&args[1..], out),
        "cursors" => print_json(out, &desktop_enum::list_cursor_themes()),
        "icons" => {
            let list = icon_theme::list_icon_themes();
            // Go marshals a nil slice as null when nothing is installed.
            print_json(out, &if list.is_empty() { None } else { Some(&list) })
        }
        "icon-theme" => match args.get(1).map(String::as_str) {
            None => {
                let mut map = Map::new();
                map.insert(
                    "theme".to_string(),
                    Value::String(icon_theme::current_icon_theme()),
                );
                print_json(out, &Value::Object(map))
            }
            Some("set") => {
                let Some(theme) = args.get(2) else {
                    return Err("desktop icon-theme set needs a theme".to_string());
                };
                icon_theme::apply_icon_theme(theme)
            }
            Some("apply") => {
                let theme = icon_theme::stored_icon_theme();
                if theme.is_empty() {
                    icon_theme::sync_default_icon_theme()
                } else {
                    icon_theme::apply_icon_theme(&theme)
                }
            }
            Some(_) => Err("desktop icon-theme needs set <theme>|apply".to_string()),
        },
        "layouts" => print_json(out, &desktop_enum::list_kb_layouts()),
        "variants" => {
            let Some(layout) = args.get(1) else {
                return Err("desktop variants needs a layout code".to_string());
            };
            print_json(out, &desktop_enum::list_kb_variants(layout))
        }
        "scheme" => match args.get(1) {
            None => {
                let mut map = Map::new();
                map.insert(
                    "scheme".to_string(),
                    Value::String(schemes::current_scheme()),
                );
                print_json(out, &Value::Object(map))
            }
            Some(mode) => schemes::apply_scheme(mode),
        },
        "redku-theme" => schemes::apply_ryoku_theme(),
        "theme-apps" => match args.get(1) {
            None => {
                let mut map = Map::new();
                map.insert(
                    "themeApps".to_string(),
                    Value::Bool(schemes::current_theme_apps()),
                );
                print_json(out, &Value::Object(map))
            }
            Some(value) => schemes::apply_theme_apps(value == "on" || value == "true"),
        },
        "gtk-theme" => match args.get(1) {
            None => {
                let mut map = Map::new();
                map.insert(
                    "gtkTheme".to_string(),
                    Value::String(schemes::current_gtk_theme()),
                );
                print_json(out, &Value::Object(map))
            }
            Some(mode) => schemes::apply_gtk_theme(mode),
        },
        "gnome-accent" => match args.get(1) {
            None => {
                let mut map = Map::new();
                map.insert(
                    "gnomeAccent".to_string(),
                    Value::Bool(schemes::current_gnome_accent()),
                );
                print_json(out, &Value::Object(map))
            }
            Some(value) => schemes::apply_gnome_accent(value == "on" || value == "true"),
        },
        "matugen" => crate::matugen::run_matugen_cmd(&args[1..], out),
        "anim-preset" => match args.get(1) {
            None => {
                let mut map = Map::new();
                map.insert("preset".to_string(), Value::String(current_anim_preset()));
                print_json(out, &Value::Object(map))
            }
            Some(name) => apply_anim_preset(name),
        },
        other => Err(format!("unknown desktop subcommand: {other}")),
    }
}

/// The stored values overlaid on the provider defaults, so every leaf
/// the GUI shows is present even before a save.
pub fn effective_store() -> Map<String, Value> {
    let mut base = Map::new();
    if let Ok(bytes) = desktop_client().defaults() {
        if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) {
            base = map;
        }
    }
    json_merge(base, &read_json_map(&desktop_store_path()))
}

fn forward_defaults(out: &mut dyn Write) -> Result<(), String> {
    let bytes = desktop_client().defaults().map_err(|err| err.to_string())?;
    write_raw(out, &bytes)
}

fn forward_schema(out: &mut dyn Write) -> Result<(), String> {
    if !desktop_client().available() {
        return print_json(out, &Vec::<Value>::new());
    }
    let rows = desktop_client().schema().map_err(|err| err.to_string())?;
    print_json(out, &rows)
}

fn forward_unhonored(out: &mut dyn Write) -> Result<(), String> {
    if !desktop_client().available() {
        return print_json(out, &Vec::<redku_wm_protocol::Unhonored>::new());
    }
    let report = desktop_client()
        .dry_run(&store_path_string())
        .map_err(|err| err.to_string())?;
    print_json(out, &report.unhonored)
}

fn parse_draft(raw: &str) -> Result<Map<String, Value>, String> {
    // Decoding into Option<Map> mirrors Go: `null` decodes to a nil
    // map (rejected as "must be a JSON object"), while an array or
    // scalar is a parse type error.
    let parsed: Option<Map<String, Value>> =
        serde_json::from_str(raw).map_err(|err| format!("parse desktop JSON: {err}"))?;
    parsed.ok_or_else(|| "desktop settings must be a JSON object".to_string())
}

/// Files as they were before a multi-step write, so a failed step can
/// put every one back byte for byte and the write leaves no trace.
/// Mirrors `filetx.go` (`snapshotFiles`/`restore`).
pub(crate) type SavedFile = (PathBuf, Option<(Vec<u8>, u32)>);

#[derive(Debug)]
pub(crate) struct FileSnapshot(pub Vec<SavedFile>);

pub(crate) fn snapshot_files(paths: &[PathBuf]) -> Result<FileSnapshot, String> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut snap = Vec::with_capacity(paths.len());
    for path in paths {
        match std::fs::metadata(path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                snap.push((path.clone(), None));
            }
            Err(err) => return Err(err.to_string()),
            Ok(info) => {
                let data = std::fs::read(path).map_err(|err| err.to_string())?;
                snap.push((
                    path.clone(),
                    Some((data, info.permissions().mode() & 0o777)),
                ));
            }
        }
    }
    Ok(FileSnapshot(snap))
}

impl FileSnapshot {
    pub(crate) fn restore(&self) -> Result<(), String> {
        let mut errors: Vec<String> = Vec::new();
        for (path, saved) in &self.0 {
            let result = match saved {
                None => match std::fs::remove_file(path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err.to_string()),
                },
                Some((data, mode)) => atomic_write_bytes(path, data, *mode),
            };
            if let Err(err) = result {
                errors.push(err);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

/// Writes desktop.json and runs `apply`; a refused apply puts the
/// previous store back and re-applies it, so no later session loads
/// the refused value. Mirrors `commitDesktopStore`.
fn commit_desktop_store(
    bytes: &[u8],
    apply: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let store_path = desktop_store_path();
    let before = snapshot_files(std::slice::from_ref(&store_path))?;
    atomic_write_bytes(&store_path, bytes, 0o644)?;
    match apply() {
        Ok(()) => Ok(()),
        Err(err) => {
            if let Err(rerr) = before.restore() {
                return Err(format!("{err}; restore desktop.json: {rerr}"));
            }
            // Re-apply the restored store; its result does not change
            // the refusal being reported.
            let _ = apply();
            Err(err)
        }
    }
}

/// Persists the draft the GUI sent and applies it live.
pub fn save_desktop(raw: &str) -> Result<(), String> {
    let draft = parse_draft(raw)?;
    with_desktop_lock(|| {
        let (before, _) = effective_cursor();
        let bytes = must_json(&Value::Object(draft.clone()));
        commit_desktop_store(&bytes, || {
            let _ = std::fs::remove_file(desktop_preview_path());
            apply_live()
        })?;
        let (after, _) = effective_cursor();
        // Enabling the wallpaper-following pointer needs more than a
        // reload: recolour to the live accent right away. The full
        // build rasterises eleven sizes, so it runs off the save path.
        if after == redku_wm::cursor::CURSOR_THEME_MATERIAL && before != after {
            std::thread::spawn(|| {
                let _ = Command::new("redku-cursor-material-recolor")
                    .args(["--force", "--full"])
                    .status();
            });
        }
        Ok(())
    })
}

/// Pushes the draft live via the provider without persisting; a
/// compositor whose config is file-only simply does nothing.
pub fn preview_desktop(raw: &str) -> Result<(), String> {
    let draft = parse_draft(raw)?;
    let tmp = create_preview_temp()?;
    let result = (|| -> Result<(), String> {
        std::fs::write(&tmp, must_json(&Value::Object(draft.clone())))
            .map_err(|err| err.to_string())?;
        desktop_client()
            .preview(&tmp.to_string_lossy())
            .map_err(|err| err.to_string())?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&tmp);
    result?;
    // Record the live draft so the shell daemon can land it again
    // after a config reload; save/restore clear it. The owner is the
    // calling Hub (our parent), not this short-lived CLI.
    let mut marker = Map::new();
    // SAFETY: getppid has no preconditions.
    marker.insert("pid".to_string(), Value::from(unsafe { getppid() }));
    marker.insert("draft".to_string(), Value::Object(draft));
    let _ = std::fs::create_dir_all(ryoku_config_dir());
    if let Ok(body) = serde_json::to_string(&Value::Object(marker)) {
        let _ = write_file_mode(&desktop_preview_path(), body.as_bytes(), 0o600);
    }
    Ok(())
}

fn create_preview_temp() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir();
    for _ in 0..100 {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "redku-desktop-preview-{}-{unique}.json",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("create desktop preview temp file: too many collisions".to_string())
}

/// Reverts the live session to the saved config: a reload resets
/// every keyword, and the cursor is re-asserted since it is
/// imperative state a reload leaves alone.
pub fn restore_desktop() {
    let _ = std::fs::remove_file(desktop_preview_path());
    let _ = desktop_client().act(ACTION_CONFIG_RELOAD, &[]);
    set_live_cursor_from_store();
}

/// Patches one entry of desktop.keybindRebinds under the file lock,
/// then applies, so a separate app can change its launch chord
/// without becoming a second writer of the store.
pub fn set_rebind(def: &str, chosen: &str) -> Result<(), String> {
    let def = def.trim();
    let chosen = chosen.trim();
    if def.is_empty() {
        return Err("set-rebind: empty default chord".to_string());
    }
    with_desktop_lock(|| {
        let mut store = read_json_map(&desktop_store_path());
        let mut desktop = child_map(&store, "desktop");
        let mut rebinds = match desktop.get("keybindRebinds") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        };
        if chosen.is_empty() || chosen == def {
            rebinds.remove(def);
        } else {
            rebinds.insert(def.to_string(), Value::String(chosen.to_string()));
        }
        if rebinds.is_empty() {
            desktop.remove("keybindRebinds");
        } else {
            desktop.insert("keybindRebinds".to_string(), Value::Object(rebinds));
        }
        store.insert("desktop".to_string(), Value::Object(desktop));
        let bytes = must_json(&Value::Object(store));
        commit_desktop_store(&bytes, apply_desktop_core)
    })
}

/// Adds or removes one exec entry of `desktop.keybinds` under the file
/// lock, then applies, so an app's installer gets a shortcut on every
/// compositor without becoming a second writer of the store. Remove
/// drops only the exact entry add wrote. Add is a no-op when that
/// entry is already there and refuses a chord the effective legend
/// already uses, since a custom bind would silently take it over.
pub fn set_custom_keybind(add: bool, keys: &str, command: &str) -> Result<(), String> {
    let keys = keys.trim();
    let command = command.trim();
    if keys.is_empty() || command.is_empty() {
        return Err("keybind: empty keys or command".to_string());
    }
    with_desktop_lock(|| {
        let mut store = read_json_map(&desktop_store_path());
        let mut desktop = child_map(&store, "desktop");
        let list = match desktop.get("keybinds") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        let legend: Vec<redku_wm::protocol::BindRow> = if add {
            desktop_client().binds().unwrap_or_default()
        } else {
            Vec::new()
        };
        let Some(kept) = patch_custom_keybinds(&list, add, keys, command, &legend)? else {
            return Ok(());
        };
        if kept.is_empty() {
            desktop.remove("keybinds");
        } else {
            desktop.insert("keybinds".to_string(), Value::Array(kept));
        }
        store.insert("desktop".to_string(), Value::Object(desktop));
        let bytes = must_json(&Value::Object(store));
        commit_desktop_store(&bytes, apply_desktop_core)
    })
}

/// The patched `desktop.keybinds` list, or `None` when nothing
/// changes (the exact entry already there, or already gone).
fn patch_custom_keybinds(
    list: &[Value],
    add: bool,
    keys: &str,
    command: &str,
    legend: &[redku_wm::protocol::BindRow],
) -> Result<Option<Vec<Value>>, String> {
    let norm = redku_wm::binds::norm_chord(keys);
    let same = |item: &Value| {
        let Some(map) = item.as_object() else {
            return false;
        };
        let k = map.get("keys").and_then(Value::as_str).unwrap_or("");
        let a = map.get("action").and_then(Value::as_str).unwrap_or("");
        let v = map.get("value").and_then(Value::as_str).unwrap_or("");
        redku_wm::binds::norm_chord(k).eq_ignore_ascii_case(&norm)
            && (a == "exec" || a.is_empty())
            && v.trim() == command
    };
    let mut kept: Vec<Value> = list.iter().filter(|item| !same(item)).cloned().collect();
    if add {
        if kept.len() < list.len() {
            return Ok(None);
        }
        for row in legend {
            if !row.disabled && redku_wm::binds::norm_chord(&row.chord).eq_ignore_ascii_case(&norm)
            {
                return Err(format!("keybind: {keys} is already used by {}", row.label));
            }
        }
        kept.push(serde_json::json!({
            "keys": keys,
            "action": "exec",
            "value": command,
            "release": false,
        }));
    } else if kept.len() == list.len() {
        return Ok(None);
    }
    Ok(Some(kept))
}

/// Forwards to the provider's plugin subsystem. `remove` reports the
/// store key it dropped; the Hub, the single writer, deletes it from
/// desktop.json and re-applies.
fn plugins_desktop(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let bytes = desktop_client()
        .plugins(&arg_refs)
        .map_err(|err| err.to_string())?;
    if args.first().map(String::as_str) == Some("remove") {
        if let Ok(Value::Object(reply)) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(key) = reply.get("storeKey").and_then(Value::as_str) {
                if !key.is_empty() {
                    let key = key.to_string();
                    let _ = with_desktop_lock(|| {
                        let mut store = read_json_map(&desktop_store_path());
                        if delete_dotted_path(&mut store, &key) {
                            atomic_write_json(&desktop_store_path(), &Value::Object(store), 0o644)?;
                            return apply_desktop_core();
                        }
                        Ok(())
                    });
                }
            }
        }
    }
    write_raw(out, &bytes)
}

/// Re-authors the compositor config from desktop.json and reloads,
/// reconciles the plugin set, and re-asserts the cursor (imperative
/// state a reload does not restore). This is Go's `applyLive`, the
/// save path; Go's plain `applyDesktop` (author + reload only) is
/// [`apply_desktop_core`] here.
pub fn apply_desktop() -> Result<(), String> {
    apply_desktop_core()
}

/// Go's `applyLive` (the save path): author + reload, reconcile plugins,
/// re-assert the cursor.
pub fn apply_desktop_live() -> Result<(), String> {
    apply_desktop_core()?;
    let _ = desktop_client().plugins(&["sync"]);
    set_live_cursor_from_store();
    Ok(())
}

fn apply_desktop_core() -> Result<(), String> {
    let client = desktop_client();
    let report = client
        .apply(&store_path_string())
        .map_err(|err| err.to_string())?;
    if report.reload_needed {
        return client
            .act(ACTION_CONFIG_RELOAD, &[])
            .map_err(|err| err.to_string());
    }
    Ok(())
}

fn apply_live() -> Result<(), String> {
    apply_desktop_live()
}

/// Reloads the compositor config in place.
pub fn reload_desktop() {
    let _ = desktop_client().act(ACTION_CONFIG_RELOAD, &[]);
}

pub fn set_live_cursor(theme: &str, size: i64) {
    set_live_cursor_with(theme, size, &icon_theme::RealIconCommands);
}

fn set_live_cursor_with(theme: &str, size: i64, runner: &dyn icon_theme::IconCommandRunner) {
    if theme.trim().is_empty() {
        return;
    }
    let size = size.to_string();
    let _ = desktop_client().act(ACTION_CURSOR_SET, &[theme, &size]);
    // GTK draws its own pointer from GSettings, which not every compositor fills.
    let _ = runner.run(
        "gsettings",
        &["set", "org.gnome.desktop.interface", "cursor-theme", theme],
    );
    let _ = runner.run(
        "gsettings",
        &["set", "org.gnome.desktop.interface", "cursor-size", &size],
    );
}

pub fn set_live_cursor_from_store() {
    let (theme, size) = effective_cursor();
    set_live_cursor(&theme, size);
}

/// The cursor theme and size the store resolves to, over the
/// provider defaults.
pub fn effective_cursor() -> (String, i64) {
    effective_cursor_in(&effective_store())
}

fn effective_cursor_in(store: &Map<String, Value>) -> (String, i64) {
    let cursor = store
        .get("desktop")
        .and_then(Value::as_object)
        .and_then(|desktop| desktop.get("cursor"))
        .and_then(Value::as_object);
    let theme = cursor
        .and_then(|c| c.get("theme"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let size = cursor
        .and_then(|c| c.get("size"))
        .and_then(Value::as_f64)
        .map(|value| value as i64)
        .unwrap_or(24);
    (redku_wm::cursor::resolve_cursor_theme(theme), size)
}

/// Whether shell.json names a fixed catalog palette (not the dynamic
/// Default/Wallpaper variants).
#[allow(dead_code)]
pub fn static_theme_active() -> bool {
    let Ok(bytes) = std::fs::read(shell_store_path()) else {
        return false;
    };
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let theme = root
        .get("theme")
        .and_then(Value::as_object)
        .and_then(|theme| theme.get("theme"))
        .and_then(Value::as_str)
        .unwrap_or("");
    !matches!(theme, "" | "Default" | "Wallpaper")
}

/// Deep-merges `over` onto `base`: maps recurse, everything else
/// (arrays, scalars) replaces. Neither input is mutated.
pub fn json_merge(base: Map<String, Value>, over: &Map<String, Value>) -> Map<String, Value> {
    let mut out = base;
    for (key, value) in over {
        let merged = match (out.get(key), value) {
            (Some(Value::Object(base_map)), Value::Object(over_map)) => {
                Value::Object(json_merge(base_map.clone(), over_map))
            }
            _ => value.clone(),
        };
        out.insert(key.clone(), merged);
    }
    out
}

/// Reads a store file into a generic map; a missing, torn, null, or
/// non-object file reads as an empty map so an overlay still lands
/// on a fresh key set.
pub fn read_json_map(path: &Path) -> Map<String, Value> {
    let Ok(bytes) = std::fs::read(path) else {
        return Map::new();
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// `map[key]` as a map, cloned, or an empty map when absent or the
/// wrong type. Callers insert the result back under `key`.
pub fn child_map(map: &Map<String, Value>, key: &str) -> Map<String, Value> {
    match map.get(key) {
        Some(Value::Object(child)) => child.clone(),
        _ => Map::new(),
    }
}

/// Removes the leaf at a dotted path (e.g.
/// "wm.hyprland.plugins.extra.foo"), reporting whether anything was
/// there.
pub fn delete_dotted_path(map: &mut Map<String, Value>, path: &str) -> bool {
    let parts: Vec<&str> = path.split('.').collect();
    let mut current: &mut Map<String, Value> = map;
    for part in &parts[..parts.len().saturating_sub(1)] {
        match current.get_mut(*part) {
            Some(Value::Object(next)) => current = next,
            _ => return false,
        }
    }
    current.remove(parts[parts.len() - 1]).is_some()
}

/// Reads desktop.json as a flat section map, merging desktop.* and
/// every wm.\<provider\>.* namespace.
#[allow(dead_code)]
pub fn read_hypr_sections() -> Map<String, Value> {
    let namespaced = read_json_map(&desktop_store_path());
    let mut flat = Map::new();
    if let Some(Value::Object(desktop)) = namespaced.get("desktop") {
        for (key, value) in desktop {
            flat.insert(key.clone(), value.clone());
        }
    }
    if let Some(Value::Object(wm)) = namespaced.get("wm") {
        for sub in wm.values() {
            if let Value::Object(map) = sub {
                for (key, value) in map {
                    flat.insert(key.clone(), value.clone());
                }
            }
        }
    }
    flat
}

/// Files one flat section into its namespace within `ns`: an
/// exclusive into wm.\<provider\>, everything else into desktop.
#[allow(dead_code)]
pub fn put_hypr_section(ns: &mut Map<String, Value>, section: &str, value: Value) {
    let (name, set) = wm_split();
    put_hypr_section_with_split(ns, &name, &set, section, value);
}

fn put_hypr_section_with_split(
    ns: &mut Map<String, Value>,
    namespace: &str,
    exclusive: &HashSet<String>,
    section: &str,
    value: Value,
) {
    if !namespace.is_empty() && exclusive.contains(section) {
        let mut wm = child_map(ns, "wm");
        let mut provider = child_map(&wm, namespace);
        provider.insert(section.to_string(), value);
        wm.insert(namespace.to_string(), Value::Object(provider));
        ns.insert("wm".to_string(), Value::Object(wm));
        return;
    }
    let mut desktop = child_map(ns, "desktop");
    desktop.insert(section.to_string(), value);
    ns.insert("desktop".to_string(), Value::Object(desktop));
}

/// Overlays the allowlisted flat sections from `src` into
/// desktop.json, each in its namespace, leaving every other key
/// untouched. A `None` allowlist overlays every key.
#[allow(dead_code)]
pub fn overlay_hypr_sections(
    src: &Map<String, Value>,
    allow: Option<&[&str]>,
) -> Result<(), String> {
    let mut ns = read_json_map(&desktop_store_path());
    let (name, set) = wm_split();
    match allow {
        None => {
            for (key, value) in src {
                put_hypr_section_with_split(&mut ns, &name, &set, key, value.clone());
            }
        }
        Some(keys) => {
            for key in keys {
                if let Some(value) = src.get(*key) {
                    put_hypr_section_with_split(&mut ns, &name, &set, key, value.clone());
                }
            }
        }
    }
    atomic_write_json(&desktop_store_path(), &Value::Object(ns), 0o644)
}

/// Files each named flat section into its namespace and writes.
#[allow(dead_code)]
pub fn set_hypr_sections(sections: &Map<String, Value>) -> Result<(), String> {
    let mut ns = read_json_map(&desktop_store_path());
    let (name, set) = wm_split();
    for (key, value) in sections {
        put_hypr_section_with_split(&mut ns, &name, &set, key, value.clone());
    }
    atomic_write_json(&desktop_store_path(), &Value::Object(ns), 0o644)
}

/// Serializes read-modify-write of desktop.json against the GUI save,
/// so a concurrent write cannot drop the other's change. A lock file
/// that cannot be opened (or flocked) degrades to running unlocked,
/// as Go does.
pub fn with_desktop_lock(f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let _ = std::fs::create_dir_all(ryoku_config_dir());
    let lock_path = ryoku_config_dir().join(".desktop.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(&lock_path);
    let Ok(file) = file else {
        return f();
    };
    // SAFETY: fd is a live file we own for the call.
    let locked = unsafe { flock(file.as_raw_fd(), LOCK_EX) } == 0;
    let result = f();
    if locked {
        // SAFETY: same owned fd as above.
        unsafe {
            flock(file.as_raw_fd(), LOCK_UN);
        }
    }
    result
}

/// Go's `printJSON`: compact JSON plus a newline on `out`.
pub fn print_json<T: serde::Serialize>(out: &mut dyn Write, value: &T) -> Result<(), String> {
    let body = serde_json::to_string(value).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

fn write_raw(out: &mut dyn Write, bytes: &[u8]) -> Result<(), String> {
    out.write_all(bytes).map_err(|err| err.to_string())?;
    if bytes.is_empty() || bytes.last() != Some(&b'\n') {
        out.write_all(b"\n").map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Writes `bytes` to `path` via a temp file in the same directory,
/// chmod, and rename, so a reader never sees a torn file.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    let mut tmp = PathBuf::new();
    let mut file = None;
    for _ in 0..100 {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        tmp = parent.join(format!(".tmp-{}-{unique}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    let Some(mut file) = file else {
        return Err(format!(
            "create temp file in {}: too many collisions",
            parent.display()
        ));
    };
    let write_result = (|| -> Result<(), String> {
        use std::io::Write as _;
        file.write_all(bytes).map_err(|err| err.to_string())?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .map_err(|err| err.to_string())?;
        Ok(())
    })();
    drop(file);
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

/// Indent-2 JSON (Go's `MarshalIndent(v, "", "  ")`) written
/// atomically with `mode`.
pub fn atomic_write_json(path: &Path, value: &Value, mode: u32) -> Result<(), String> {
    atomic_write_bytes(path, &must_json(value), mode)
}

/// Go's `MarshalIndent(v, "", "  ")`; "{}" when serialization fails.
pub fn must_json(value: &Value) -> Vec<u8> {
    serde_json::to_string_pretty(value)
        .map(|text| text.into_bytes())
        .unwrap_or_else(|_| b"{}".to_vec())
}

fn write_file_mode(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    file.write_all(bytes)
}

/// Re-runs this binary as root via pkexec, preserving the invoking
/// user's id (`PKEXEC_UID`) so the privileged half acts on the right
/// user. When already root the binary runs directly with inherited
/// stdio instead of asking pkexec to exec root.
pub fn escalate_self(args: &[&str]) -> Result<(), String> {
    let exe = self_exe();
    // SAFETY: geteuid/getuid have no preconditions.
    if unsafe { geteuid() } == 0 {
        let mut cmd = Command::new(&exe);
        cmd.args(args);
        return run_inherited(&mut cmd);
    }
    let uid = unsafe { getuid() };
    let mut cmd = Command::new("pkexec");
    cmd.arg("env")
        .arg(format!("PKEXEC_UID={uid}"))
        .arg(&exe)
        .args(args);
    run_inherited(&mut cmd)
}

fn run_inherited(cmd: &mut Command) -> Result<(), String> {
    let status = cmd
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}

fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("redku-hub"))
}

// --- anim-preset -----------------------------------------------------------

const ANIM_PRESETS: &[&str] = &[
    "redku",
    "dusky",
    "bounce",
    "fade",
    "fast",
    "mechanical",
    "minimal",
    "rage",
    "slowmotion",
    "air",
    "hallucination",
    "exaggerated",
    "disable",
];

pub fn anim_preset_path() -> PathBuf {
    ryoku_config_dir().join("anim-preset")
}

pub fn current_anim_preset() -> String {
    let Ok(body) = std::fs::read_to_string(anim_preset_path()) else {
        return "redku".to_string();
    };
    let name = body.trim();
    if ANIM_PRESETS.contains(&name) {
        name.to_string()
    } else {
        "redku".to_string()
    }
}

pub fn apply_anim_preset(name: &str) -> Result<(), String> {
    if !ANIM_PRESETS.contains(&name) {
        return Err(format!("unknown animation preset {name:?}"));
    }
    atomic_write_bytes(&anim_preset_path(), format!("{name}\n").as_bytes(), 0o644)?;
    reload_desktop();
    Ok(())
}

/// Probes the provider without a shared client's process-lifetime
/// cache. Import paths run once per invocation and must see the
/// provider matching the current environment.
#[allow(dead_code)]
pub fn fresh_caps() -> Result<redku_wm_protocol::Caps, String> {
    let detection = redku_wm::detect::detect();
    if detection.name.is_empty() {
        return Err(redku_wm::WmError::NoProvider.to_string());
    }
    Client::open_named(&detection.name)
        .caps()
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::os::unix::fs::PermissionsExt;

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
    fn desktop_rejects_null_draft() {
        let _lock = crate::test_support::env_lock();
        let config_root = TempDir::new("desktop-null-config");
        let empty_path = TempDir::new("desktop-null-path");
        let _env = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("PATH", empty_path.path().to_str().unwrap()),
            ("REDKU_WM", ""),
        ]);
        const SAVED: &str = r#"{"desktop":{"cursor":{"size":32}}}"#;
        for (name, run) in [
            ("save", save_desktop as fn(&str) -> Result<(), String>),
            ("preview", preview_desktop as fn(&str) -> Result<(), String>),
        ] {
            atomic_write_bytes(&desktop_store_path(), SAVED.as_bytes(), 0o600).unwrap();
            let err = run("null").unwrap_err();
            assert!(
                err.contains("JSON object"),
                "{name}: expected an invalid-draft error, got {err}"
            );
            let got = std::fs::read_to_string(desktop_store_path()).unwrap();
            assert_eq!(got, SAVED, "{name}: rejected draft changed saved settings");
        }
    }

    #[test]
    fn read_json_map_can_edit_null_store() {
        let dir = TempDir::new("null-store");
        let path = dir.write("store.json", b"null");
        let mut store = read_json_map(&path);
        let mut desktop = child_map(&store, "desktop");
        let mut cursor = Map::new();
        cursor.insert("size".to_string(), Value::from(32));
        desktop.insert("cursor".to_string(), Value::Object(cursor));
        store.insert("desktop".to_string(), Value::Object(desktop));
        assert_eq!(store["desktop"]["cursor"]["size"], 32);
        // Absent and torn files read as an empty map too.
        assert!(read_json_map(Path::new("/nonexistent-xyz-store.json")).is_empty());
        assert!(read_json_map(&dir.write("torn.json", b"{oops")).is_empty());
    }

    #[test]
    fn apply_desktop_returns_reload_error() {
        let _lock = crate::test_support::env_lock();
        let bin_dir = TempDir::new("reload-fails-bin");
        let config_root = TempDir::new("reload-fails-config");
        // The caps/apply replies carry every field the Rust wire
        // types require; Go's decoder tolerates their absence.
        const SCRIPT: &str = r#"#!/bin/sh
case "$1" in
caps)
  printf '%s\n' '{"name":"reload-fails","supports":["configReload"],"workspaceModel":"fixed","foreignApis":[],"settingDomains":["desktop"]}'
  ;;
apply)
  printf '%s\n' '{"provider":"reload-fails","reloadNeeded":true}'
  ;;
act)
  printf '%s\n' 'reload rejected' >&2
  exit 19
  ;;
*)
  exit 2
  ;;
esac
"#;
        let script_path = bin_dir.write("redku-wm-reload-fails", SCRIPT.as_bytes());
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _env = EnvGuard::set(&[
            ("PATH", bin_dir.path().to_str().unwrap()),
            ("REDKU_WM", "reload-fails"),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
        ]);
        let err = apply_desktop().unwrap_err();
        assert!(
            err.contains("reload rejected"),
            "apply_desktop error {err:?} does not include the provider reload error"
        );
    }

    #[test]
    fn json_merge_and_delete_dotted_path() {
        let mut base = Map::new();
        let mut desktop = Map::new();
        desktop.insert("cursor".to_string(), {
            let mut cursor = Map::new();
            cursor.insert("theme".to_string(), Value::String("A".to_string()));
            cursor.insert("size".to_string(), Value::from(24));
            Value::Object(cursor)
        });
        base.insert("desktop".to_string(), Value::Object(desktop));
        let mut over = Map::new();
        over.insert("desktop".to_string(), {
            let mut desktop = Map::new();
            desktop.insert("cursor".to_string(), {
                let mut cursor = Map::new();
                cursor.insert("size".to_string(), Value::from(32));
                Value::Object(cursor)
            });
            Value::Object(desktop)
        });
        let merged = json_merge(base, &over);
        assert_eq!(
            merged["desktop"]["cursor"]["theme"], "A",
            "base leaf survives"
        );
        assert_eq!(merged["desktop"]["cursor"]["size"], 32, "overlay replaces");

        let mut store = Map::new();
        store.insert("wm".to_string(), {
            let mut wm = Map::new();
            wm.insert("hyprland".to_string(), {
                let mut provider = Map::new();
                provider.insert("plugins".to_string(), {
                    let mut plugins = Map::new();
                    plugins.insert("extra".to_string(), {
                        let mut extra = Map::new();
                        extra.insert("foo".to_string(), Value::Bool(true));
                        Value::Object(extra)
                    });
                    Value::Object(plugins)
                });
                Value::Object(provider)
            });
            Value::Object(wm)
        });
        assert!(delete_dotted_path(
            &mut store,
            "wm.hyprland.plugins.extra.foo"
        ));
        assert!(!delete_dotted_path(
            &mut store,
            "wm.hyprland.plugins.extra.foo"
        ));
        assert!(!delete_dotted_path(&mut store, "wm.nope.deep.leaf"));
    }

    struct CursorStubRunner {
        commands: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl icon_theme::IconCommandRunner for CursorStubRunner {
        fn run(&self, name: &str, args: &[&str]) -> Result<(), String> {
            let mut command = vec![name.to_string()];
            command.extend(args.iter().map(|arg| arg.to_string()));
            self.commands.borrow_mut().push(command);
            Ok(())
        }

        fn output(&self, _name: &str, _args: &[&str]) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn set_live_cursor_syncs_gsettings() {
        let runner = CursorStubRunner {
            commands: std::cell::RefCell::new(Vec::new()),
        };
        set_live_cursor_with("Bibata-Modern-Ice", 32, &runner);
        assert_eq!(
            runner.commands.borrow().clone(),
            vec![
                vec![
                    "gsettings".to_string(),
                    "set".to_string(),
                    "org.gnome.desktop.interface".to_string(),
                    "cursor-theme".to_string(),
                    "Bibata-Modern-Ice".to_string(),
                ],
                vec![
                    "gsettings".to_string(),
                    "set".to_string(),
                    "org.gnome.desktop.interface".to_string(),
                    "cursor-size".to_string(),
                    "32".to_string(),
                ],
            ]
        );
        // An empty theme never reaches either sink.
        set_live_cursor_with("  ", 24, &runner);
        assert_eq!(runner.commands.borrow().len(), 2);
    }

    #[test]
    fn commit_desktop_store_restores_refused_writes() {
        let _lock = crate::test_support::env_lock();
        let config = TempDir::new("commit-store");
        let _env = EnvGuard::set(&[("XDG_CONFIG_HOME", config.path().to_str().unwrap())]);
        let store = desktop_store_path();
        std::fs::create_dir_all(store.parent().unwrap()).unwrap();
        std::fs::write(&store, "{\"old\":true}\n").unwrap();

        // A refused apply puts the previous store back and re-applies.
        let calls = std::cell::Cell::new(0usize);
        let refused = commit_desktop_store(b"{\"new\":true}\n", || {
            calls.set(calls.get() + 1);
            Err("compositor refused".to_string())
        });
        assert_eq!(refused, Err("compositor refused".to_string()));
        assert_eq!(calls.get(), 2, "refusal must re-apply the restored store");
        assert_eq!(
            std::fs::read_to_string(&store).unwrap(),
            "{\"old\":true}\n",
            "refused value must not survive to the next sign-in"
        );

        // A successful apply keeps the new store, applied once.
        let calls = std::cell::Cell::new(0usize);
        commit_desktop_store(b"{\"new\":true}\n", || {
            calls.set(calls.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(std::fs::read_to_string(&store).unwrap(), "{\"new\":true}\n");

        // A store that did not exist before is removed again on refusal.
        std::fs::remove_file(&store).unwrap();
        let refused =
            commit_desktop_store(
                b"{\"new\":true}\n",
                || Err("compositor refused".to_string()),
            );
        assert!(refused.is_err());
        assert!(!store.exists(), "refused first write left a store behind");
    }

    #[test]
    fn custom_keybind_patch_idempotent_exact_and_conflict_aware() {
        use redku_wm::protocol::BindRow;
        let entry = |keys: &str, value: &str| serde_json::json!({"keys": keys, "action": "exec", "value": value, "release": false});
        let list = vec![entry("SUPER + F9", "myapp")];

        // Add is a no-op when the exact entry is already there, under
        // any chord spelling.
        assert_eq!(
            patch_custom_keybinds(&list, true, "super+f9", "myapp", &[]).unwrap(),
            None
        );
        // A different command on the same chord is a second entry by
        // the exact-match rule (the legend check is what refuses it).
        let added = patch_custom_keybinds(&list, true, "SUPER + F9", "other", &[])
            .unwrap()
            .unwrap();
        assert_eq!(added.len(), 2);

        // Remove drops only the exact entry; removing again is a no-op.
        let removed = patch_custom_keybinds(&list, false, "SUPER + F9", "myapp", &[])
            .unwrap()
            .unwrap();
        assert!(removed.is_empty());
        assert_eq!(
            patch_custom_keybinds(&list, false, "SUPER + F9", "other", &[]).unwrap(),
            None
        );

        // A chord the effective legend already uses is refused, naming
        // its owner; a disabled legend row does not block.
        let legend = vec![
            BindRow {
                id: "app.term".to_string(),
                label: "Terminal".to_string(),
                chord: "SUPER + F9".to_string(),
                ..BindRow::default()
            },
            BindRow {
                id: "app.off".to_string(),
                label: "Off thing".to_string(),
                chord: "SUPER + F10".to_string(),
                disabled: true,
                ..BindRow::default()
            },
        ];
        let err = patch_custom_keybinds(&list, true, "super+f9", "other", &legend).unwrap_err();
        assert!(err.contains("already used by Terminal"), "{err}");
        assert!(patch_custom_keybinds(&list, true, "SUPER + F10", "x", &legend).is_ok());
    }

    #[test]
    fn must_json_indents_two_spaces() {
        let mut map = Map::new();
        map.insert("a".to_string(), Value::from(1));
        let body = String::from_utf8(must_json(&Value::Object(map))).unwrap();
        assert_eq!(body, "{\n  \"a\": 1\n}");
        assert_eq!(must_json(&Value::Object(Map::new())), b"{}");
    }
}
