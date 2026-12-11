//! Provider detection and the provider-owned file maps. The only place
//! allowed to care which compositor is running; it resolves an identity
//! into a provider name once, every later decision reads Caps. Mirrors
//! `ryoku/wm/detect.go`.

use std::path::{Path, PathBuf};

/// The one provider shipped today.
pub const PROVIDER_HYPRLAND: &str = "hyprland";

/// Retired compositor residue a switch cleans up. Not selectable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredCompositorArtifacts {
    pub variant_package: String,
    pub packages: Vec<String>,
    pub config_dir: String,
    pub provider_binary: String,
    pub session_handle: String,
}

pub fn retired_compositor() -> RetiredCompositorArtifacts {
    let name = "mango";
    RetiredCompositorArtifacts {
        variant_package: format!("redku-desktop-{name}"),
        packages: vec![format!("{name}wm")],
        config_dir: name.to_string(),
        provider_binary: format!("redku-wm-{name}"),
        session_handle: format!("{}_INSTANCE_SIGNATURE", name.to_uppercase()),
    }
}

/// Deliberately conservative: a process carrying the retired session
/// handle may still belong to that session, so cleanup waits.
pub fn retired_compositor_live() -> bool {
    !env_trimmed(&retired_compositor().session_handle).is_empty()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detection {
    pub name: String,
    /// Live means the compositor is running for this user. False means
    /// configured-only (doctor in a chroot): caps and apply are safe.
    pub live: bool,
    /// What answered, for doctor output and bug reports.
    pub source: String,
}

fn env_trimmed(key: &str) -> String {
    std::env::var(key)
        .map(|value| value.trim().to_string())
        .unwrap_or_default()
}

fn env_value(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

/// Hyprland's socket dir survives the instance that made it, so the path
/// existing is not proof; only a dial is.
fn hyprland_sockets(signature: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let runtime = env_value("XDG_RUNTIME_DIR");
    if !runtime.is_empty() {
        out.push(
            Path::new(&runtime)
                .join("hypr")
                .join(signature)
                .join(".socket.sock"),
        );
    }
    out.push(
        Path::new("/tmp")
            .join("hypr")
            .join(signature)
            .join(".socket.sock"),
    );
    out
}

struct EnvProvider {
    env: &'static str,
    name: &'static str,
    sockets: fn(&str) -> Vec<PathBuf>,
}

const ENV_PROVIDERS: &[EnvProvider] = &[EnvProvider {
    env: "HYPRLAND_INSTANCE_SIGNATURE",
    name: PROVIDER_HYPRLAND,
    sockets: hyprland_sockets,
}];

/// The environment variables a compositor session carries as its live IPC
/// handle. Consumers that clean the session environment derive the names
/// here instead of repeating them.
pub fn session_handles() -> Vec<&'static str> {
    ENV_PROVIDERS.iter().map(|provider| provider.env).collect()
}

/// A cache-invalidation key for consumers that hold a provider client
/// across calls: the forced provider override plus each live session
/// handle. A changed compositor session is then never masked by a stale
/// client, without the caller naming a compositor handle itself.
pub fn session_identity() -> (String, String) {
    let handles = ENV_PROVIDERS
        .iter()
        .map(|provider| format!("{}={}", provider.env, env_value(provider.env)))
        .collect::<Vec<_>>()
        .join(";");
    (env_trimmed("REDKU_WM"), handles)
}

fn handle_alive(sockets: &[PathBuf]) -> bool {
    sockets
        .iter()
        .any(|path| std::os::unix::net::UnixStream::connect(path).is_ok())
}

fn live_for(name: &str) -> bool {
    ENV_PROVIDERS.iter().any(|provider| {
        provider.name == name
            && !env_value(provider.env).is_empty()
            && handle_alive(&(provider.sockets)(&env_value(provider.env)))
    })
}

fn config_dir(name: &str) -> Option<&'static str> {
    match name {
        PROVIDER_HYPRLAND => Some("hypr"),
        _ => None,
    }
}

/// The provider's config dir relative to `~/.config`.
pub fn config_dir_of(name: &str) -> String {
    config_dir(name).unwrap_or_default().to_string()
}

/// Where a provider keeps the standalone programs its config calls by bare
/// name, relative to the repository root. "" when it ships none.
pub fn leaf_scripts_dir(name: &str) -> String {
    if name.is_empty() {
        String::new()
    } else {
        format!("ryoku/{name}/scripts")
    }
}

fn config_entry_leaf(name: &str) -> Option<&'static str> {
    match name {
        PROVIDER_HYPRLAND => Some("hyprland.lua"),
        _ => None,
    }
}

/// The entry point of a provider's config tree relative to `~/.config`,
/// or "" for an unknown provider.
pub fn config_entry(name: &str) -> String {
    match (config_dir(name), config_entry_leaf(name)) {
        (Some(dir), Some(leaf)) => format!("{dir}/{leaf}"),
        _ => String::new(),
    }
}

/// The provider's render-pin file inside its config dir, or "" when it has
/// no redku-gpu writer.
pub fn gpu_pin_file(name: &str) -> String {
    match name {
        PROVIDER_HYPRLAND => "gpu.lua".to_string(),
        _ => String::new(),
    }
}

/// The canonical policy store every GPU mode write lands in.
pub fn gpu_pin_store() -> String {
    format!("{}/gpu.lua", config_dir_of(PROVIDER_HYPRLAND))
}

fn config_seed_leaves(name: &str) -> &'static [&'static str] {
    match name {
        PROVIDER_HYPRLAND => &["monitors.lua", "gpu.lua", "keyboard.lua", "user.lua"],
        _ => &[],
    }
}

/// Seeded, machine-owned files under a provider's config dir, relative to
/// `~/.config`. Empty for an unknown provider.
pub fn config_seeds(name: &str) -> Vec<String> {
    let dir = config_dir_of(name);
    if dir.is_empty() {
        return Vec::new();
    }
    config_seed_leaves(name)
        .iter()
        .map(|leaf| format!("{dir}/{leaf}"))
        .collect()
}

/// Files a user edits in place; the overlay must never lay a frozen copy
/// over one.
pub fn config_user_owned(name: &str) -> Vec<String> {
    let mut out = config_seeds(name);
    if name == PROVIDER_HYPRLAND {
        out.push("hypr/monitors_user.lua".to_string());
    }
    out
}

fn config_files_of(name: &str) -> &'static [&'static str] {
    match name {
        PROVIDER_HYPRLAND => &["hypr/user.lua", "hypr/monitors_user.lua", "hypr/modules"],
        _ => &[],
    }
}

/// A provider's user-editable config paths, relative to `~/.config`.
pub fn config_files(name: &str) -> Vec<String> {
    config_files_of(name)
        .iter()
        .map(|s| s.to_string())
        .collect()
}

fn generated_of(name: &str) -> &'static [&'static str] {
    match name {
        PROVIDER_HYPRLAND => &[
            "hypr/settings.lua",
            "hypr/settings_window.lua",
            "hypr/rebinds.lua",
            "redku/user_edits/hypr/settings.lua",
            "redku/user_edits/hypr/settings_window.lua",
            "redku/user_edits/hypr/rebinds.lua",
        ],
        _ => &[],
    }
}

/// Config files a provider's apply authors, relative to `~/.config`.
pub fn generated_config(name: &str) -> Vec<String> {
    generated_of(name).iter().map(|s| s.to_string()).collect()
}

/// Config files a factory reset removes: generated config plus hand-edit
/// files, never the per-machine seeds.
pub fn reset_paths(name: &str) -> Vec<String> {
    let mut out = generated_config(name);
    out.extend(config_files(name));
    out
}

/// Every provider, in stable order.
pub fn providers() -> Vec<&'static str> {
    vec![PROVIDER_HYPRLAND]
}

fn compositor_bin(name: &str) -> &'static str {
    match name {
        PROVIDER_HYPRLAND => "Hyprland",
        _ => "",
    }
}

/// The package that owns a known provider's desktop variant.
pub fn variant_package(name: &str) -> String {
    if compositor_bin(name).is_empty() {
        String::new()
    } else {
        format!("redku-desktop-{name}")
    }
}

fn desktop_entry_launches(body: &[u8], bin: &str) -> bool {
    let mut in_desktop_entry = false;
    for raw_line in body.split(|byte| *byte == b'\n') {
        let line = trim_ascii(raw_line);
        if line.len() >= 2 && line[0] == b'[' && line[line.len() - 1] == b']' {
            in_desktop_entry = line == b"[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry || line.is_empty() || line[0] == b'#' {
            continue;
        }
        let Some(eq) = line.iter().position(|byte| *byte == b'=') else {
            continue;
        };
        let (key, value) = (&line[..eq], trim_ascii(&line[eq + 1..]));
        if key != b"TryExec" && key != b"Exec" {
            continue;
        }
        let end = value
            .iter()
            .position(|byte| *byte == b' ' || *byte == b'\t')
            .unwrap_or(value.len());
        let mut executable = trim_ascii(&value[..end]);
        while executable.len() >= 2
            && (executable[0] == b'"' || executable[0] == b'\'')
            && (executable[executable.len() - 1] == b'"'
                || executable[executable.len() - 1] == b'\'')
        {
            executable = &executable[1..executable.len() - 1];
        }
        let basename = executable
            .rsplit(|byte| *byte == b'/')
            .next()
            .unwrap_or(executable);
        if basename == bin.as_bytes() {
            return true;
        }
    }
    false
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map(|index| index + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

/// Whether a greeter entry in `dirs` launches the provider's compositor.
pub fn session_offered(name: &str, dirs: &[PathBuf]) -> bool {
    let bin = compositor_bin(name);
    if bin.is_empty() || !crate::look_path(bin) {
        return false;
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || path.extension().is_none_or(|ext| ext != "desktop") {
                continue;
            }
            if let Ok(body) = std::fs::read(&path) {
                if desktop_entry_launches(&body, bin) {
                    return true;
                }
            }
        }
    }
    false
}

fn session_entry_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/local/share/wayland-sessions"),
        PathBuf::from("/usr/share/wayland-sessions"),
    ];
    for dir in std::env::split_paths(&env_value("XDG_DATA_DIRS")) {
        dirs.push(dir.join("wayland-sessions"));
    }
    dirs
}

/// What stops this provider being entered at the greeter: "compositor",
/// "entry", or "" when ready.
pub fn session_gap(name: &str) -> String {
    session_gap_in(name, &session_entry_dirs())
}

fn session_gap_in(name: &str, dirs: &[PathBuf]) -> String {
    if !crate::look_path(compositor_bin(name)) {
        return "compositor".to_string();
    }
    let entry = format!("{name}.desktop");
    for dir in dirs {
        if dir.join(&entry).exists() {
            return String::new();
        }
    }
    "entry".to_string()
}

/// Whether picking this provider at the greeter now would start a session.
pub fn session_ready(name: &str) -> bool {
    session_gap(name).is_empty()
}

/// Resolves the active provider: REDKU_WM, then a live session handle,
/// then XDG_CURRENT_DESKTOP, then a config tree.
pub fn detect() -> Detection {
    detect_with(&session_entry_dirs())
}

fn detect_with(_dirs: &[PathBuf]) -> Detection {
    let forced = env_trimmed("REDKU_WM");
    if !forced.is_empty() {
        return Detection {
            live: live_for(&forced),
            name: forced,
            source: "REDKU_WM".to_string(),
        };
    }
    for provider in ENV_PROVIDERS {
        let handle = env_value(provider.env);
        if !handle.is_empty() && handle_alive(&(provider.sockets)(&handle)) {
            return Detection {
                name: provider.name.to_string(),
                live: true,
                source: provider.env.to_string(),
            };
        }
    }
    let desktop = env_value("XDG_CURRENT_DESKTOP").to_lowercase();
    for name in providers() {
        for part in desktop.split(':') {
            if part.trim() == name {
                return Detection {
                    name: name.to_string(),
                    live: true,
                    source: "XDG_CURRENT_DESKTOP".to_string(),
                };
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            for name in providers() {
                if let Some(dir) = config_dir(name) {
                    if Path::new(&home).join(".config").join(dir).exists() {
                        return Detection {
                            name: name.to_string(),
                            live: false,
                            source: "config tree".to_string(),
                        };
                    }
                }
            }
        }
    }
    Detection::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_scripts_dir_names() {
        assert_eq!(leaf_scripts_dir("hyprland"), "ryoku/hyprland/scripts");
        assert_eq!(leaf_scripts_dir(""), "");
    }

    #[test]
    fn session_identity_matches_env() {
        let expected_override = std::env::var("REDKU_WM").unwrap_or_default();
        let expected_handle = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
        let (override_, handles) = session_identity();
        assert_eq!(override_, expected_override);
        assert_eq!(
            handles,
            format!("HYPRLAND_INSTANCE_SIGNATURE={expected_handle}")
        );
    }

    #[test]
    fn config_maps_match_go() {
        assert_eq!(config_entry("hyprland"), "hypr/hyprland.lua");
        assert_eq!(config_entry("nope"), "");
        assert_eq!(gpu_pin_file("hyprland"), "gpu.lua");
        assert_eq!(gpu_pin_store(), "hypr/gpu.lua");
        assert_eq!(
            config_seeds("hyprland"),
            vec![
                "hypr/monitors.lua",
                "hypr/gpu.lua",
                "hypr/keyboard.lua",
                "hypr/user.lua"
            ]
        );
        assert_eq!(config_seeds("nope"), Vec::<String>::new());
        assert!(config_user_owned("hyprland").contains(&"hypr/monitors_user.lua".to_string()));
        assert_eq!(config_files("hyprland")[0], "hypr/user.lua");
        assert_eq!(generated_config("hyprland").len(), 6);
        assert_eq!(reset_paths("hyprland").len(), 9);
        assert_eq!(variant_package("hyprland"), "redku-desktop-hyprland");
        assert_eq!(variant_package("nope"), "");
        assert_eq!(providers(), vec!["hyprland"]);
        assert_eq!(session_handles(), vec!["HYPRLAND_INSTANCE_SIGNATURE"]);
    }

    #[test]
    fn session_gap_distinguishes_missing_binary_and_entry() {
        // Unknown provider: no compositor binary is named for it.
        assert_eq!(session_gap_in("nope", &[]), "compositor");
        // hyprland binary presence depends on the test box; the entry arm
        // is exercised when it exists, otherwise compositor is correct too.
        let gap = session_gap_in("hyprland", &[PathBuf::from("/nonexistent-dir-xyz")]);
        assert!(gap == "compositor" || gap == "entry", "gap={gap}");
    }

    #[test]
    fn desktop_entry_launch_parsing() {
        let body = b"[Desktop Entry]\nName=X\nExec=/usr/bin/Hyprland --config foo\n";
        assert!(desktop_entry_launches(body, "Hyprland"));
        let other = b"[Desktop Entry]\nExec=river\nTryExec=\"Hyprland\"\n";
        assert!(desktop_entry_launches(other, "Hyprland"));
        let wrong = b"[Other]\nExec=Hyprland\n";
        assert!(!desktop_entry_launches(wrong, "Hyprland"));
    }
}
