//! The Hyprland compositor plugins the desktop manages: three tiers
//! (package, local build, hyprpm), ABI receipts beside every copy, the
//! roster `plugins list` reports, and settings detection. Mirrors
//! `ryoku/wm/hyprland/config_plugins_tier.go`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config_plugins_build::{checkout_root, local_source_dir, needs_build};
use crate::config_store::{atomic_write, desktop_store_path, file_exists, load_store, Overrides};
use crate::session::Compositor;

/// Where the package installs optional plugin .so files.
pub const PLUGIN_DIR: &str = "/usr/lib/hyprland/plugins";
/// Where packaged boxes find Redku-authored plugin sources.
pub const SHARED_RECIPE_DIR: &str = "/usr/share/redku/hypr-plugins";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PluginDef {
    pub id: String,
    pub name: String,
    pub desc: String,
    /// Upstream git URL; "" for a plugin authored in this repo.
    pub repo: String,
    /// The [table] in the repo's hyprpm.toml.
    pub plugin: String,
    /// In-tree source dir for a Redku-authored plugin.
    pub local: String,
    /// The native package that ships the .so.
    pub package: String,
    pub docs: String,
    pub sounds: String,
    /// The name the plugin reports in `hyprctl plugins list`.
    pub loaded: String,
    /// The option namespace Hyprland exposes in Lua.
    pub config_section: String,
}

pub fn bundled_plugins() -> Vec<PluginDef> {
    vec![
    PluginDef {
        id: "hyprbars".into(),
        name: "Title bars".into(),
        desc: "A bar with the window's title and close/maximise buttons above every window.".into(),
        repo: "https://github.com/hyprwm/hyprland-plugins".into(),
        plugin: "hyprbars".into(),
        local: String::new(),
        package: "redku-hypr-plugins".into(),
        docs: "https://github.com/hyprwm/hyprland-plugins/tree/main/hyprbars".into(),
        sounds: String::new(),
        loaded: "hyprbars".into(),
        config_section: "hyprbars".into(),
    },
    PluginDef {
        id: "hyprglass".into(),
        name: "Glass".into(),
        desc: "Liquid-glass blur and refraction on windows.".into(),
        repo: "https://github.com/hyprnux/hyprglass".into(),
        plugin: "hyprglass".into(),
        local: String::new(),
        package: "hyprglass".into(),
        docs: "https://github.com/hyprnux/hyprglass#configuration".into(),
        sounds: String::new(),
        loaded: "hyprglass".into(),
        config_section: "hyprglass".into(),
    },
    PluginDef {
        id: "imgborders".into(),
        name: "Image borders".into(),
        desc: "Tiles an image of your choosing around each window as its border.".into(),
        repo: "https://codeberg.org/zacoons/imgborders".into(),
        plugin: "imgborders".into(),
        local: String::new(),
        package: "imgborders".into(),
        docs: "https://codeberg.org/zacoons/imgborders#configuration".into(),
        sounds: String::new(),
        loaded: "imgborders".into(),
        config_section: "imgborders".into(),
    },
    PluginDef {
        id: "dynamic-cursors".into(),
        name: "Cursor motion".into(),
        desc: "Realistic pointer motion (rotate, tilt, stretch) and shake-to-find magnify.".into(),
        repo: "https://github.com/VirtCode/hypr-dynamic-cursors".into(),
        plugin: "dynamic-cursors".into(),
        local: String::new(),
        package: "hypr-dynamic-cursors".into(),
        docs: "https://github.com/VirtCode/hypr-dynamic-cursors#configuration".into(),
        sounds: String::new(),
        loaded: "dynamic-cursors".into(),
        config_section: "dynamic_cursors".into(),
    },
    PluginDef {
        id: "hyprfocus".into(),
        name: "Focus flash".into(),
        desc: "Flashes, shrinks or slides a window as it takes focus.".into(),
        repo: "https://github.com/hyprwm/hyprland-plugins".into(),
        plugin: "hyprfocus".into(),
        local: String::new(),
        package: "redku-hypr-plugins".into(),
        docs: "https://github.com/hyprwm/hyprland-plugins/tree/main/hyprfocus".into(),
        sounds: String::new(),
        loaded: "hyprfocus".into(),
        config_section: "hyprfocus".into(),
    },
    PluginDef {
        id: "borders-plus-plus".into(),
        name: "Extra borders".into(),
        desc: "One or two static borders outside the window's own, each with its colour and width.".into(),
        repo: "https://github.com/hyprwm/hyprland-plugins".into(),
        plugin: "borders-plus-plus".into(),
        local: String::new(),
        package: "redku-hypr-plugins".into(),
        docs: "https://github.com/hyprwm/hyprland-plugins/tree/main/borders-plus-plus".into(),
        sounds: String::new(),
        loaded: "borders-plus-plus".into(),
        config_section: "borders_plus_plus".into(),
    },
    PluginDef {
        id: "hyprgrass".into(),
        name: "Touch gestures".into(),
        desc: "Swipe, pinch, and long-press touchscreen gestures that drive windows and workspaces.".into(),
        repo: "https://github.com/horriblename/hyprgrass".into(),
        plugin: "hyprgrass".into(),
        local: String::new(),
        package: "hyprgrass".into(),
        docs: "https://github.com/horriblename/hyprgrass/blob/master/docs/configuration.md".into(),
        sounds: String::new(),
        loaded: "hyprgrass".into(),
        config_section: "hyprgrass".into(),
    },
    PluginDef {
        id: "keysounds".into(),
        name: "Key sounds".into(),
        desc: "Plays a keyboard sound on every key press: real switch recordings, or your own samples.".into(),
        repo: String::new(),
        plugin: "keysounds".into(),
        local: "ryoku/hyprland/plugins/keysounds".into(),
        package: "redku-keysounds".into(),
        docs: "https://github.com/ryoku-dev/ryoku/blob/unstable-dev/ryoku/hyprland/plugins/keysounds/README.md".into(),
        sounds: "https://github.com/hainguyents13/mechvibes/tree/main/src/audio".into(),
        loaded: "keysounds".into(),
        config_section: "keysounds".into(),
    },
    ]
}

pub fn bundled_by_id(id: &str) -> Option<PluginDef> {
    bundled_plugins().into_iter().find(|def| def.id == id)
}

pub fn user_plugin_dir() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home)
        .join(".local")
        .join("lib")
        .join("hyprland")
        .join("plugins")
}

pub fn hyprpm_dir() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base).join("hyprpm"),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("share")
            .join("hyprpm"),
    }
}

/// Where the user's own key sound profiles go, created on demand with a
/// README so "My sounds" explains itself.
pub fn keysounds_user_dir() -> PathBuf {
    let base = match std::env::var_os("XDG_DATA_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("share"),
    };
    let dir = base.join("redku").join("keysounds");
    if std::fs::create_dir_all(&dir).is_ok() {
        let readme = dir.join("README");
        if !file_exists(&readme) {
            let _ = std::fs::write(
                &readme,
                b"Your key sound profiles. Each folder here is one profile, picked by name in\nSettings > Plugins > Key sounds; a folder named like a shipped profile\nreplaces it.\n\nFrom a Mechvibes pack (mechvibes.com, or github.com/hainguyents13/mechvibes\nsrc/audio): unpack it anywhere, then\n\n    redku-keysounds-import <pack-dir> --name <profile>\n\ncuts it into a folder here. Or make one by hand: short .wav/.ogg files named\n\n    down-1.wav down-2.wav ...     any key press (one is picked at random)\n    up-1.wav ...                  key release\n    space-1.wav enter-1.wav backspace-1.wav       those keys\n    space-up-1.wav enter-up-1.wav backspace-up-1.wav   their releases\n\nA missing role falls back to down (or up). The shipped profiles are a good\nstarting point to copy from: /usr/share/redku/keysounds.\n",
            );
        }
    }
    dir
}

pub fn keysounds_shipped_dir() -> PathBuf {
    let local = user_plugin_dir().join("keysounds");
    if file_exists(&local.join("cherry-mx-brown")) {
        local
    } else {
        PathBuf::from("/usr/share/redku/keysounds")
    }
}

// --- ABI ------------------------------------------------------------------

/// Hyprland's plugin ABI string, split: compositor commit plus the
/// major.minor of each library the plugin API leaks through its headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HyprAbi {
    pub commit: String,
    pub aquamarine: String,
    pub hyprutils: String,
    pub hyprgraphics: String,
    pub hyprcursor: String,
    pub hyprlang: String,
}

impl HyprAbi {
    pub fn string(&self) -> String {
        if self.commit.is_empty() {
            return String::new();
        }
        format!(
            "{}_aq_{}_hu_{}_hg_{}_hc_{}_hlg_{}",
            self.commit,
            self.aquamarine,
            self.hyprutils,
            self.hyprgraphics,
            self.hyprcursor,
            self.hyprlang
        )
    }

    pub fn ok(&self) -> bool {
        !self.commit.is_empty()
    }
}

fn abi_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"^([0-9a-f]+)_aq_([^_]+)_hu_([^_]+)_hg_([^_]+)_hc_([^_]+)_hlg_([^_\s]+)$",
        )
        .unwrap()
    })
}

pub fn parse_abi(s: &str) -> HyprAbi {
    match abi_regex().captures(s.trim()) {
        Some(captures) => HyprAbi {
            commit: captures[1].to_string(),
            aquamarine: captures[2].to_string(),
            hyprutils: captures[3].to_string(),
            hyprgraphics: captures[4].to_string(),
            hyprcursor: captures[5].to_string(),
            hyprlang: captures[6].to_string(),
        },
        None => HyprAbi::default(),
    }
}

/// Names what moved between two ABIs, in words a user can act on.
pub fn abi_diff(built: &HyprAbi, running: &HyprAbi) -> String {
    let mut parts: Vec<String> = Vec::new();
    if built.commit != running.commit {
        parts.push(format!(
            "Hyprland {}, running {}",
            short_commit(&built.commit),
            short_commit(&running.commit)
        ));
    }
    for (name, built_version, running_version) in [
        ("aquamarine", &built.aquamarine, &running.aquamarine),
        ("hyprutils", &built.hyprutils, &running.hyprutils),
        ("hyprgraphics", &built.hyprgraphics, &running.hyprgraphics),
        ("hyprcursor", &built.hyprcursor, &running.hyprcursor),
        ("hyprlang", &built.hyprlang, &running.hyprlang),
    ] {
        if built_version != running_version {
            parts.push(format!("{name} {built_version}, running {running_version}"));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("built for {}", parts.join("; "))
    }
}

pub fn short_commit(commit: &str) -> String {
    if commit.len() > 7 {
        commit[..7].to_string()
    } else {
        commit.to_string()
    }
}

/// Mirrors the plugin API's version trimming: "0.15.0" -> "0.15".
pub fn strip_patch(version: &str) -> String {
    match version.rfind('.') {
        Some(index) if index > 0 => version[..index].to_string(),
        _ => version.to_string(),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CompositorInfo {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default, rename = "abi")]
    pub abi_string: String,
    #[serde(default, rename = "live")]
    pub is_live: bool,
    #[serde(default)]
    pub headers: String,
    #[serde(skip)]
    pub abi: HyprAbi,
}

/// Asks the running compositor for its version and ABI hash.
pub fn live_compositor(c: &dyn Compositor) -> CompositorInfo {
    let Ok(out) = c.ctl(&["version".to_string(), "-j".to_string()]) else {
        return CompositorInfo::default();
    };
    #[derive(Deserialize, Default)]
    struct Version {
        #[serde(default)]
        version: String,
        #[serde(default)]
        commit: String,
        #[serde(default, rename = "abiHash")]
        abi_hash: String,
    }
    let Ok(version) = serde_json::from_slice::<Version>(&out) else {
        return CompositorInfo::default();
    };
    let abi = parse_abi(&version.abi_hash);
    CompositorInfo {
        version: version.version,
        commit: version.commit,
        abi_string: abi.string(),
        is_live: abi.ok(),
        headers: String::new(),
        abi,
    }
}

fn headers_version_path() -> PathBuf {
    if let Ok(output) = std::process::Command::new("pkg-config")
        .args(["--variable=prefix", "hyprland"])
        .output()
    {
        if output.status.success() {
            let prefix = String::from_utf8_lossy(&output.stdout);
            let prefix = prefix.trim();
            if !prefix.is_empty() {
                return Path::new(prefix)
                    .join("hyprland")
                    .join("src")
                    .join("version.h");
            }
        }
    }
    PathBuf::from("/usr/include/hyprland/src/version.h")
}

/// The ABI a build against the installed headers produces, plus its tag.
pub fn headers_abi() -> (HyprAbi, String) {
    match std::fs::read_to_string(headers_version_path()) {
        Ok(source) => parse_version_header(&source),
        Err(_) => (HyprAbi::default(), String::new()),
    }
}

fn version_define_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r#"(?m)^#define\s+(\w+)\s+"([^"]*)""#).unwrap())
}

pub fn parse_version_header(src: &str) -> (HyprAbi, String) {
    let mut defines: HashMap<String, String> = HashMap::new();
    for captures in version_define_regex().captures_iter(src) {
        defines.insert(captures[1].to_string(), captures[2].to_string());
    }
    let Some(commit) = defines.get("GIT_COMMIT_HASH").filter(|v| !v.is_empty()) else {
        return (HyprAbi::default(), String::new());
    };
    let get = |key: &str| strip_patch(defines.get(key).map(String::as_str).unwrap_or(""));
    (
        HyprAbi {
            commit: commit.clone(),
            aquamarine: get("AQUAMARINE_VERSION"),
            hyprutils: get("HYPRUTILS_VERSION"),
            hyprgraphics: get("HYPRGRAPHICS_VERSION"),
            hyprcursor: get("HYPRCURSOR_VERSION"),
            hyprlang: get("HYPRLANG_VERSION"),
        },
        defines
            .get("GIT_TAG")
            .map(|tag| tag.strip_prefix('v').unwrap_or(tag).to_string())
            .unwrap_or_default(),
    )
}

pub fn abi_sidecar(so: &Path) -> PathBuf {
    let text = so.to_string_lossy();
    PathBuf::from(text.strip_suffix(".so").unwrap_or(&text).to_string() + ".abi")
}

pub fn read_abi(so: &Path) -> HyprAbi {
    match std::fs::read_to_string(abi_sidecar(so)) {
        Ok(body) => parse_abi(&body),
        Err(_) => HyprAbi::default(),
    }
}

// --- copies ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct SoCopy {
    pub path: PathBuf,
    /// built | package | hyprpm
    pub tier: String,
    pub abi: HyprAbi,
}

pub fn plugin_copies(id: &str) -> Vec<SoCopy> {
    let mut out: Vec<SoCopy> = Vec::new();
    for (path, tier) in [
        (user_plugin_dir().join(format!("{id}.so")), "built"),
        (Path::new(PLUGIN_DIR).join(format!("{id}.so")), "package"),
    ] {
        if path.is_file() {
            out.push(SoCopy {
                abi: read_abi(&path),
                path,
                tier: tier.to_string(),
            });
        }
    }
    for path in hyprpm_copies() {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if stem == id {
            out.push(SoCopy {
                path,
                tier: "hyprpm".to_string(),
                abi: HyprAbi::default(),
            });
        }
    }
    out
}

pub fn hyprpm_copies() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(hyprpm_dir()) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            if let Ok(inner) = std::fs::read_dir(&dir) {
                for file in inner.flatten() {
                    let path = file.path();
                    if path.extension().is_some_and(|ext| ext == "so") {
                        out.push(path);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// Chooses the copy settings.lua should load for `target`: first matching
/// receipt, else first unreceipted; stale when every receipt differs.
pub fn pick_copy(copies: &[SoCopy], target: &HyprAbi) -> (Option<SoCopy>, bool, bool) {
    let Some(first) = copies.first() else {
        return (None, false, false);
    };
    if !target.ok() {
        return (Some(first.clone()), true, false);
    }
    for copy in copies {
        if copy.abi.ok() && &copy.abi == target {
            return (Some(copy.clone()), true, false);
        }
    }
    for copy in copies {
        if !copy.abi.ok() {
            return (Some(copy.clone()), true, false);
        }
    }
    (Some(first.clone()), true, true)
}

// --- loaded plugins -------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct LoadedPlugin {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub version: String,
}

pub fn loaded_plugins(c: &dyn Compositor) -> HashMap<String, LoadedPlugin> {
    let mut map: HashMap<String, LoadedPlugin> = HashMap::new();
    let Ok(out) = c.ctl(&["plugins".to_string(), "list".to_string(), "-j".to_string()]) else {
        return map;
    };
    let Ok(list) = serde_json::from_slice::<Vec<LoadedPlugin>>(&out) else {
        return map;
    };
    for plugin in list {
        map.insert(plugin.name.clone(), plugin);
    }
    map
}

pub fn hyprctl_plugin_load(c: &dyn Compositor, path: &Path) -> Result<(), String> {
    let result = c.ctl(&[
        "plugin".to_string(),
        "load".to_string(),
        path.to_string_lossy().into_owned(),
    ]);
    match result {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out);
            let text = text.trim();
            if !text.is_empty() && text != "ok" {
                Err(text.to_string())
            } else {
                Ok(())
            }
        }
        Err(err) => {
            // The refusal text rides stdout on some builds; ctl folds
            // stderr only, so a bare error passes through.
            Err(err)
        }
    }
}

pub fn unload_plugin_copies(c: &dyn Compositor, id: &str) {
    for copy in plugin_copies(id) {
        let _ = c.ctl(&[
            "plugin".to_string(),
            "unload".to_string(),
            copy.path.to_string_lossy().into_owned(),
        ]);
    }
}

/// Loads every enabled plugin the compositor does not hold. True when
/// something was loaded.
pub fn load_enabled_plugins(c: &dyn Compositor, overrides: &Overrides) -> bool {
    let loaded = loaded_plugins(c);
    let mut want: Vec<PluginDef> = Vec::new();
    for def in &bundled_plugins() {
        if plugin_enabled(overrides, &def.id) {
            want.push(def.clone());
        }
    }
    for id in sorted_extra_ids(overrides) {
        let enabled = overrides
            .plugins
            .extra
            .as_ref()
            .and_then(|extra| extra.get(&id))
            .map(|plugin| plugin.enabled)
            .unwrap_or(false);
        if !enabled {
            continue;
        }
        let def = match read_receipt(&id) {
            Some(receipt) => receipt_def(&receipt),
            None => PluginDef {
                id: id.clone(),
                loaded: id.clone(),
                ..PluginDef::default()
            },
        };
        want.push(def);
    }
    let mut any = false;
    for def in &want {
        if loaded.contains_key(&def.loaded) {
            continue;
        }
        let so = crate::config_plugins::plugin_so_path(c, &def.id);
        if !so.is_empty() && hyprctl_plugin_load(c, Path::new(&so)).is_ok() {
            any = true;
        }
    }
    any
}

fn mismatch_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"built against: (\S+), running compositor: (\S+)").unwrap()
    })
}

/// Turns Hyprland's load error into the line the Hub shows.
pub fn load_failure_detail(err: &str) -> String {
    if let Some(captures) = mismatch_regex().captures(err) {
        let diff = abi_diff(&parse_abi(&captures[1]), &parse_abi(&captures[2]));
        if !diff.is_empty() {
            return diff;
        }
    }
    let text = match err.find("could not be loaded: ") {
        Some(index) => &err[index + "could not be loaded: ".len()..],
        None => err,
    };
    text.trim().to_string()
}

// --- detected settings ----------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DetectedSetting {
    pub key: String,
    #[serde(default, rename = "type", skip_serializing_if = "String::is_empty")]
    pub setting_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

fn plugin_key_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^plugin:[A-Za-z0-9_-]+(?::[A-Za-z0-9_-]+)+$").unwrap())
}

/// Pulls the config keys a plugin registers out of its .so bytes.
pub fn scan_plugin_keys(so: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(so) else {
        return Vec::new();
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut keys: Vec<String> = Vec::new();
    for chunk in bytes.split(|byte| *byte == 0) {
        if chunk.len() < 8 || !chunk.starts_with(b"plugin:") {
            continue;
        }
        let Ok(text) = std::str::from_utf8(chunk) else {
            continue;
        };
        if !plugin_key_regex().is_match(text) || !seen.insert(text.to_string()) {
            continue;
        }
        keys.push(text.strip_prefix("plugin:").unwrap().to_string());
    }
    keys.sort();
    keys
}

fn type_setting(c: &dyn Compositor, key: &str) -> Option<(String, Value)> {
    let out = c
        .ctl(&[
            "-j".to_string(),
            "getoption".to_string(),
            format!("plugin:{key}"),
        ])
        .ok()?;
    let map: HashMap<String, Value> = serde_json::from_slice(&out).ok()?;
    for kind in ["bool", "int", "float", "str", "color", "custom"] {
        if let Some(value) = map.get(kind) {
            return Some((kind.to_string(), value.clone()));
        }
    }
    None
}

/// Merges .so keys with compositor typing, keeping earlier typing when
/// the plugin is not loaded.
pub fn detect_settings(
    c: &dyn Compositor,
    so: &Path,
    loaded: bool,
    prior: &[DetectedSetting],
) -> Option<Vec<DetectedSetting>> {
    let known: HashMap<String, DetectedSetting> = prior
        .iter()
        .map(|setting| (setting.key.clone(), setting.clone()))
        .collect();
    let mut out: Vec<DetectedSetting> = Vec::new();
    for key in scan_plugin_keys(so) {
        let mut setting = known.get(&key).cloned().unwrap_or(DetectedSetting {
            key: key.clone(),
            ..DetectedSetting::default()
        });
        if loaded {
            if let Some((kind, value)) = type_setting(c, &key) {
                setting.setting_type = kind;
                if setting.default.is_none() {
                    setting.default = Some(value);
                }
            }
        }
        out.push(setting);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

// --- receipts -------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PluginReceipt {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub desc: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub repo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub local: String,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub commit: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hyprland: String,
    #[serde(rename = "builtAt")]
    pub built_at: String,
    #[serde(
        default,
        rename = "loadedName",
        skip_serializing_if = "String::is_empty"
    )]
    pub loaded: String,
    #[serde(default, deserialize_with = "null_as_empty_vec")]
    pub settings: Vec<DetectedSetting>,
}

pub fn receipt_path(id: &str) -> PathBuf {
    user_plugin_dir().join(format!("{id}.json"))
}

fn null_as_empty_vec<'de, D>(deserializer: D) -> Result<Vec<DetectedSetting>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Vec<DetectedSetting>>::deserialize(deserializer)?;
    Ok(value.unwrap_or_default())
}

pub fn read_receipt(id: &str) -> Option<PluginReceipt> {
    let body = std::fs::read(receipt_path(id)).ok()?;
    let receipt: PluginReceipt = serde_json::from_slice(&body).ok()?;
    if receipt.id.is_empty() {
        return None;
    }
    Some(receipt)
}

pub fn write_receipt(receipt: &PluginReceipt) -> Result<(), String> {
    let text = serde_json::to_string_pretty(receipt).map_err(|err| err.to_string())?;
    atomic_write(
        &receipt_path(&receipt.id),
        format!("{text}\n").as_bytes(),
        0o644,
    )
}

pub fn local_receipts() -> Vec<PluginReceipt> {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(user_plugin_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths
        .iter()
        .filter_map(|path| {
            let id = path.file_stem()?.to_string_lossy().into_owned();
            read_receipt(&id)
        })
        .collect()
}

pub fn receipt_def(receipt: &PluginReceipt) -> PluginDef {
    PluginDef {
        id: receipt.id.clone(),
        name: if receipt.name.is_empty() {
            receipt.id.clone()
        } else {
            receipt.name.clone()
        },
        desc: receipt.desc.clone(),
        repo: receipt.repo.clone(),
        plugin: receipt.plugin.clone(),
        local: receipt.local.clone(),
        package: String::new(),
        docs: receipt.repo.clone(),
        sounds: String::new(),
        loaded: if receipt.loaded.is_empty() {
            receipt.id.clone()
        } else {
            receipt.loaded.clone()
        },
        config_section: String::new(),
    }
}

pub fn sorted_extra_ids(overrides: &Overrides) -> Vec<String> {
    match &overrides.plugins.extra {
        Some(extra) => extra.keys().cloned().collect(),
        None => Vec::new(),
    }
}

// --- roster ---------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub desc: String,
    pub docs: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sounds: String,
    #[serde(
        default,
        rename = "userSounds",
        skip_serializing_if = "String::is_empty"
    )]
    pub user_sounds: String,
    #[serde(
        default,
        rename = "shippedSounds",
        skip_serializing_if = "String::is_empty"
    )]
    pub shipped_sounds: String,
    pub repo: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub package: String,
    pub bundled: bool,
    /// package | built | hyprpm | none
    pub source: String,
    pub path: String,
    pub installed: bool,
    pub version: String,
    #[serde(default, rename = "builtAt", skip_serializing_if = "String::is_empty")]
    pub built_at: String,
    #[serde(rename = "abi")]
    pub abi_string: String,
    pub enabled: bool,
    pub loaded: bool,
    /// running | ready | unreachable | stale | missing | failed
    pub status: String,
    pub detail: String,
    pub current: bool,
    pub rebuildable: bool,
    pub removable: bool,
    pub settings: Option<Vec<DetectedSetting>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ToolchainInfo {
    #[serde(rename = "ok")]
    pub ok: bool,
    pub missing: Vec<String>,
}

pub fn toolchain() -> ToolchainInfo {
    let mut missing: Vec<String> = Vec::new();
    for bin in ["git", "make", "c++", "pkg-config", "cmake"] {
        if !redku_wm::look_path(bin) {
            missing.push(bin.to_string());
        }
    }
    let headers_ok = std::process::Command::new("pkg-config")
        .args(["--exists", "hyprland"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !headers_ok {
        missing.push("hyprland headers".to_string());
    }
    ToolchainInfo {
        ok: missing.is_empty(),
        missing,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PluginRoster {
    pub compositor: CompositorInfo,
    pub toolchain: ToolchainInfo,
    pub plugins: Vec<PluginInfo>,
}

pub fn plugin_enabled(overrides: &Overrides, id: &str) -> bool {
    let plugins = &overrides.plugins;
    match id {
        "hyprbars" => plugins.hyprbars.enabled,
        "hyprglass" => plugins.hyprglass.enabled,
        "imgborders" => plugins.imgborders.enabled,
        "dynamic-cursors" => plugins.dynamic_cursors.enabled,
        "hyprfocus" => plugins.hyprfocus.enabled,
        "keysounds" => plugins.keysounds.enabled,
        "borders-plus-plus" => plugins.borders_plus_plus.enabled,
        "hyprgrass" => plugins.hyprgrass.enabled,
        _ => plugins
            .extra
            .as_ref()
            .and_then(|extra| extra.get(id))
            .map(|plugin| plugin.enabled)
            .unwrap_or(false),
    }
}

fn package_version(package: &str) -> String {
    if package.is_empty() {
        return String::new();
    }
    match std::process::Command::new("redku-host")
        .args(["pkg", "version", package])
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

/// Builds the full roster against the live compositor. With `load`, an
/// enabled, installed, not-stale plugin is loaded here so its row
/// carries the compositor's own verdict; without it, nothing is loaded
/// or rewritten and staleness is told from the build commit alone.
pub fn plugin_roster_now(c: &dyn Compositor, load: bool) -> PluginRoster {
    let overrides = load_store(&desktop_store_path());
    let mut comp = live_compositor(c);
    let (hdr, hdr_tag) = headers_abi();
    comp.headers = hdr.string();
    if !comp.is_live && hdr.ok() {
        comp.version = hdr_tag;
        comp.commit = hdr.commit.clone();
    }
    let target = if comp.abi.ok() {
        comp.abi.clone()
    } else {
        hdr.clone()
    };
    let loaded = if comp.is_live {
        loaded_plugins(c)
    } else {
        HashMap::new()
    };
    let mut roster = PluginRoster {
        compositor: comp.clone(),
        toolchain: toolchain(),
        plugins: Vec::new(),
    };
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for def in &bundled_plugins() {
        seen.insert(def.id.clone());
        roster.plugins.push(describe_plugin(
            c,
            def,
            &overrides,
            &target,
            &loaded,
            comp.is_live,
            load,
        ));
    }
    for receipt in local_receipts() {
        if !seen.insert(receipt.id.clone()) {
            continue;
        }
        let def = receipt_def(&receipt);
        roster.plugins.push(describe_plugin(
            c,
            &def,
            &overrides,
            &target,
            &loaded,
            comp.is_live,
            load,
        ));
    }
    for path in hyprpm_copies() {
        let id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !seen.insert(id.clone()) {
            continue;
        }
        let parent_name = path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let def = PluginDef {
            id: id.clone(),
            name: id.clone(),
            plugin: id.clone(),
            loaded: id.clone(),
            desc: format!("Installed by hyprpm from {parent_name}."),
            ..PluginDef::default()
        };
        roster.plugins.push(describe_plugin(
            c,
            &def,
            &overrides,
            &target,
            &loaded,
            comp.is_live,
            load,
        ));
    }
    roster
}

fn describe_plugin(
    c: &dyn Compositor,
    def: &PluginDef,
    overrides: &Overrides,
    target: &HyprAbi,
    loaded: &HashMap<String, LoadedPlugin>,
    compositor_live: bool,
    load: bool,
) -> PluginInfo {
    let bundled = bundled_by_id(&def.id).is_some();
    let mut info = PluginInfo {
        id: def.id.clone(),
        name: def.name.clone(),
        desc: def.desc.clone(),
        docs: def.docs.clone(),
        sounds: def.sounds.clone(),
        user_sounds: String::new(),
        shipped_sounds: String::new(),
        repo: def.repo.clone(),
        package: def.package.clone(),
        bundled,
        source: "none".to_string(),
        path: String::new(),
        installed: false,
        version: String::new(),
        built_at: String::new(),
        abi_string: String::new(),
        enabled: plugin_enabled(overrides, &def.id),
        loaded: false,
        status: String::new(),
        detail: String::new(),
        current: false,
        rebuildable: !def.repo.is_empty() || !def.local.is_empty(),
        removable: !bundled,
        settings: Some(Vec::new()),
    };
    if !def.local.is_empty() {
        let (src, found) = local_source_dir(def, &checkout_root(""));
        if found {
            let readme = src.join("README.md");
            if file_exists(&readme) {
                info.docs = readme.to_string_lossy().into_owned();
            }
        }
    }
    if def.id == "keysounds" {
        info.user_sounds = keysounds_user_dir().to_string_lossy().into_owned();
        info.shipped_sounds = keysounds_shipped_dir().to_string_lossy().into_owned();
    }
    let receipt = read_receipt(&def.id);
    let copies = plugin_copies(&def.id);
    let (copy, ok, stale) = pick_copy(&copies, target);
    let Some(copy) = copy.filter(|_| ok) else {
        info.status = "missing".to_string();
        info.detail = if !def.package.is_empty() {
            format!("Not installed: the {} package is missing.", def.package)
        } else {
            "Not installed on this machine.".to_string()
        };
        return info;
    };
    info.installed = true;
    info.path = copy.path.to_string_lossy().into_owned();
    info.source = copy.tier.clone();
    info.abi_string = copy.abi.string();
    let (hdr, _) = headers_abi();
    if hdr.ok() {
        let (need, _) = needs_build(def, &hdr, &checkout_root(""));
        info.current = !need;
    }
    match copy.tier.as_str() {
        "package" => info.version = package_version(&def.package),
        "built" => {
            if let Some(receipt) = &receipt {
                info.version = short_commit(&receipt.commit);
                info.built_at = receipt.built_at.clone();
                if !receipt.hyprland.is_empty() {
                    info.version = format!(
                        "{} for Hyprland {}",
                        info.version.trim(),
                        receipt.hyprland.trim()
                    )
                    .trim()
                    .to_string();
                }
            }
        }
        "hyprpm" => info.version = "hyprpm".to_string(),
        _ => {}
    }
    let loaded_entry = loaded.get(&def.loaded);
    if let Some(entry) = loaded_entry {
        if !entry.version.is_empty() {
            info.version = format!("{} (reports {})", info.version.trim(), entry.version)
                .trim()
                .to_string();
        }
    }
    let is_loaded = loaded_entry.is_some();
    info.loaded = is_loaded;

    if !bundled {
        let prior_settings = receipt
            .as_ref()
            .map(|receipt| receipt.settings.clone())
            .unwrap_or_default();
        info.settings = detect_settings(c, &copy.path, is_loaded, &prior_settings);
        if let (Some(receipt), true) = (&receipt, is_loaded && load) {
            if !settings_equal(&receipt.settings, &info.settings) {
                let mut updated = receipt.clone();
                updated.settings = info.settings.clone().unwrap_or_default();
                let _ = write_receipt(&updated);
            }
        }
    }

    match (
        is_loaded,
        info.enabled && !compositor_live,
        stale,
        info.enabled && target.ok(),
    ) {
        (true, _, _, _) => {
            info.status = "running".to_string();
            info.detail = "Loaded in the running compositor.".to_string();
        }
        (_, true, _, _) => {
            info.status = "unreachable".to_string();
            info.detail = "The Hyprland compositor instance is not reachable. Start or restart the session, then refresh.".to_string();
        }
        (_, _, true, _) => {
            info.status = "stale".to_string();
            info.detail = format!(
                "{}. Rebuild it for this Hyprland.",
                abi_diff(&copy.abi, target)
            );
        }
        // Inspect-only: never load. A hyprpm copy has no ABI receipt, so
        // pick_copy trusts it; the commit baked into the .so still tells
        // a compositor update from a build that matches.
        (_, _, _, true) if !load => {
            let other = crate::config_plugins_build::foreign_hyprland(&copy.path, &target.commit);
            if other.is_empty() {
                info.status = "ready".to_string();
                info.detail = "Enabled; loads when the compositor starts.".to_string();
            } else {
                info.status = "stale".to_string();
                info.detail = format!(
                    "Built for Hyprland {}, running {}. Rebuild it for this Hyprland.",
                    short_commit(&other),
                    short_commit(&target.commit)
                );
            }
        }
        (_, _, _, true) => match hyprctl_plugin_load(c, &copy.path) {
            Err(err) => {
                info.status = "failed".to_string();
                info.detail = load_failure_detail(&err);
                if mismatch_regex().is_match(&err) {
                    info.status = "stale".to_string();
                    info.detail = format!("{}. Rebuild it for this Hyprland.", info.detail);
                }
            }
            Ok(()) => {
                info.loaded = true;
                info.status = "running".to_string();
                info.detail = "Loaded in the running compositor.".to_string();
                crate::config_plugins::push_eval(
                    c,
                    &crate::config_plugins::gen_plugin_config(c, overrides),
                );
                if !bundled {
                    let after = loaded_plugins(c);
                    if let (Some(receipt), loaded_map) = (&receipt, &after) {
                        let mut updated = receipt.clone();
                        for name in loaded_map.keys() {
                            if !loaded.contains_key(name) {
                                updated.loaded = name.clone();
                            }
                        }
                        let prior_settings = info.settings.clone().unwrap_or_default();
                        info.settings = detect_settings(c, &copy.path, true, &prior_settings);
                        updated.settings = info.settings.clone().unwrap_or_default();
                        let _ = write_receipt(&updated);
                    }
                }
            }
        },
        (_, _, _, false) if info.enabled => {
            info.status = "ready".to_string();
            info.detail = "Enabled; loads when the compositor starts.".to_string();
        }
        _ => {
            info.status = "ready".to_string();
            info.detail = if copy.abi.ok() {
                "Installed for this Hyprland. Turn it on and Save to load it.".to_string()
            } else {
                "Installed. Turn it on and Save to load it.".to_string()
            };
        }
    }
    if let Some(note) = plugin_nvidia_note(&def.id, info.loaded, nvidia_gpu()) {
        info.detail = format!("{} {note}", info.detail);
    }
    info
}

fn settings_equal(a: &[DetectedSetting], b: &Option<Vec<DetectedSetting>>) -> bool {
    // Go marshals both slices: nil renders null, empty renders [].
    serde_json::to_string(a).unwrap_or_default()
        == serde_json::to_string(&b.as_deref().map(|v| v.to_vec())).unwrap_or_default()
        || (a.is_empty() && b.as_deref() == Some(&[]))
}

/// Honest caveats for plugins with a known cost on NVIDIA.
pub fn plugin_nvidia_note(id: &str, loaded: bool, nvidia: bool) -> Option<String> {
    if !nvidia {
        return None;
    }
    match id {
        "dynamic-cursors" => Some(
            if loaded {
                "On NVIDIA this plugin renders the cursor in software, which can stutter when the pointer crosses monitors: turn it off if the desktop feels laggy."
            } else {
                "On NVIDIA this plugin forces software cursor rendering and can stutter across monitors."
            }
            .to_string(),
        ),
        "hyprglass" => Some(
            if loaded {
                "On NVIDIA, especially with several monitors, the glass pass can lag: lower the blur strength or turn it off if windows feel heavy to move."
            } else {
                "On NVIDIA, especially with several monitors, this plugin's blur and refraction can lag."
            }
            .to_string(),
        ),
        _ => None,
    }
}

pub fn nvidia_gpu() -> bool {
    ["/dev/nvidia0", "/dev/nvidiactl"]
        .iter()
        .any(|dev| Path::new(dev).exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_parse_diff_and_string() {
        let abi = parse_abi("abc123_aq_0.15_hu_0.2_hg_0.1_hc_0.1_hlg_0.13");
        assert!(abi.ok());
        assert_eq!(abi.string(), "abc123_aq_0.15_hu_0.2_hg_0.1_hc_0.1_hlg_0.13");
        assert!(!parse_abi("garbage").ok());
        let running = parse_abi("def456_aq_0.15_hu_0.2_hg_0.1_hc_0.1_hlg_0.13");
        let diff = abi_diff(&abi, &running);
        assert!(diff.starts_with("built for Hyprland abc123"), "{diff}");
        let bumped = parse_abi("abc123_aq_0.16_hu_0.2_hg_0.1_hc_0.1_hlg_0.13");
        assert_eq!(
            abi_diff(&abi, &bumped),
            "built for aquamarine 0.15, running 0.16"
        );
        assert_eq!(abi_diff(&abi, &abi), "");
    }

    #[test]
    fn version_header_parse() {
        let src = r##"
#define GIT_COMMIT_HASH "11cbc6c577b84ffb1edf4df3fc5b6128c3ae6947"
#define GIT_TAG "v0.56.2"
#define AQUAMARINE_VERSION "0.15.0"
#define HYPRUTILS_VERSION "0.2.1"
#define HYPRGRAPHICS_VERSION "0.1.0"
#define HYPRCURSOR_VERSION "0.1.2"
#define HYPRLANG_VERSION "0.13.0"
"##;
        let (abi, tag) = parse_version_header(src);
        assert_eq!(abi.commit, "11cbc6c577b84ffb1edf4df3fc5b6128c3ae6947");
        assert_eq!(abi.aquamarine, "0.15");
        assert_eq!(abi.hyprlang, "0.13");
        assert_eq!(tag, "0.56.2");
        let (bad, _) = parse_version_header("#define FOO \"x\"\n");
        assert!(!bad.ok());
    }

    fn copy(tier: &str, abi: HyprAbi) -> SoCopy {
        SoCopy {
            path: PathBuf::from(format!("/{tier}.so")),
            tier: tier.to_string(),
            abi,
        }
    }

    #[test]
    fn pick_copy_rules() {
        let current = parse_abi("aaa_aq_1_hu_1_hg_1_hc_1_hlg_1");
        let stale = parse_abi("bbb_aq_1_hu_1_hg_1_hc_1_hlg_1");
        let copies = vec![
            copy("built", stale.clone()),
            copy("package", current.clone()),
        ];
        let (picked, ok, is_stale) = pick_copy(&copies, &current);
        assert!(ok && !is_stale);
        assert_eq!(
            picked.unwrap().tier,
            "package",
            "matching package beats stale local"
        );
        let copies = vec![
            copy("built", current.clone()),
            copy("package", stale.clone()),
        ];
        let (picked, _, _) = pick_copy(&copies, &current);
        assert_eq!(picked.unwrap().tier, "built");
        // Unreceipted trusted.
        let copies = vec![copy("built", HyprAbi::default())];
        let (picked, ok, is_stale) = pick_copy(&copies, &current);
        assert!(ok && !is_stale && picked.is_some());
        // Lone stale.
        let copies = vec![copy("built", stale.clone())];
        let (_, ok, is_stale) = pick_copy(&copies, &current);
        assert!(ok && is_stale);
        // No target ABI: first copy wins, not stale.
        let (_, ok, is_stale) = pick_copy(&copies, &HyprAbi::default());
        assert!(ok && !is_stale);
        // Empty.
        let (picked, ok, _) = pick_copy(&[], &current);
        assert!(picked.is_none() && !ok);
    }

    #[test]
    fn load_failure_detail_extraction() {
        let err = "plugin could not be loaded: built against: aaa_aq_0.14_hu_1_hg_1_hc_1_hlg_1, running compositor: aaa_aq_0.15_hu_1_hg_1_hc_1_hlg_1";
        let detail = load_failure_detail(err);
        assert_eq!(
            detail, "built for aquamarine 0.14, running 0.15",
            "{detail}"
        );
        assert_eq!(
            load_failure_detail("could not be loaded: symbol missing"),
            "symbol missing"
        );
        assert_eq!(load_failure_detail("  other reason  "), "other reason");
    }

    #[test]
    fn scan_plugin_keys_dedupes_and_sorts() {
        let dir = crate::fake::TempDir::new("scan-keys");
        let path = dir.path().join("fake.so");
        let mut blob: Vec<u8> = Vec::new();
        for chunk in [
            &b"plugin:hyprexpo:columns\0"[..],
            b"plugin:hyprexpo:bg_col\0",
            b"plugin:hyprexpo:columns\0",
            b"plugin:notakey\0",
            b"xxplugin:hyprexpo:gap_size\0",
            b"plugin:hyprexpo:gap_size\0",
        ] {
            blob.extend_from_slice(chunk);
        }
        std::fs::write(&path, blob).unwrap();
        assert_eq!(
            scan_plugin_keys(&path),
            vec![
                "hyprexpo:bg_col".to_string(),
                "hyprexpo:columns".to_string(),
                "hyprexpo:gap_size".to_string()
            ]
        );
    }

    #[test]
    fn plugin_enabled_covers_bundled() {
        let mut overrides = Overrides::default();
        for def in &bundled_plugins() {
            assert!(!plugin_enabled(&overrides, &def.id), "{}", def.id);
        }
        overrides.plugins.hyprbars.enabled = true;
        overrides.plugins.keysounds.enabled = true;
        overrides.plugins.dynamic_cursors.enabled = true;
        assert!(plugin_enabled(&overrides, "hyprbars"));
        assert!(plugin_enabled(&overrides, "keysounds"));
        assert!(plugin_enabled(&overrides, "dynamic-cursors"));
        assert!(!plugin_enabled(&overrides, "hyprglass"));
        assert!(!plugin_enabled(&overrides, "never-heard-of-it"));
    }

    #[test]
    fn nvidia_notes_text() {
        assert!(plugin_nvidia_note("dynamic-cursors", true, true)
            .unwrap()
            .contains("software"));
        assert!(plugin_nvidia_note("dynamic-cursors", false, true)
            .unwrap()
            .contains("forces software"));
        assert!(plugin_nvidia_note("hyprglass", true, true)
            .unwrap()
            .contains("several monitors"));
        assert!(plugin_nvidia_note("hyprglass", false, false).is_none());
        assert!(plugin_nvidia_note("hyprbars", true, true).is_none());
    }

    #[test]
    fn strip_patch_and_short_commit() {
        assert_eq!(strip_patch("0.15.0"), "0.15");
        assert_eq!(strip_patch("0.15"), "0", "mirrors the Go last-dot trim");
        assert_eq!(strip_patch(".5"), ".5");
        assert_eq!(short_commit("1234567890abcdef"), "1234567");
        assert_eq!(short_commit("abc"), "abc");
    }
}
