//! Default Apps: the swappable roles the Default Apps page offers, each
//! with a short list of common candidates. `redku-hub apps` reports which
//! candidates are installed (a binary on PATH) so the page can show them as
//! chips; the field still accepts any command. Mirrors `apps.go`.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use serde::Serialize;

// binds.lua parsing lives in its own file (see binds.rs); `main.rs`
// declares no `binds` module, so it is declared here, its only consumer.
#[path = "binds.rs"]
mod binds;

#[derive(Debug, Clone, PartialEq, Serialize)]
struct AppAlias {
    cmd: String,
    installed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct AppCandidate {
    label: String,
    cmd: String,
    installed: bool,
    aliases: Vec<AppAlias>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct AppRole {
    role: String,
    label: String,
    fallback: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    combo: String,
    candidates: Vec<AppCandidate>,
}

struct RoleDef {
    role: &'static str,
    label: &'static str,
    fallback: &'static str,
    cands: &'static [(&'static str, &'static str)],
}

const APP_ROLE_DEFS: &[RoleDef] = &[
    RoleDef {
        role: "browser",
        label: "Browser",
        fallback: "chromium",
        cands: &[
            ("Firefox", "firefox"),
            ("Chromium", "chromium"),
            ("Chrome", "google-chrome-stable"),
            ("Brave", "brave"),
            ("Vivaldi", "vivaldi-stable"),
            ("Zen", "zen|zen-browser"),
            ("LibreWolf", "librewolf"),
            ("Qutebrowser", "qutebrowser"),
        ],
    },
    RoleDef {
        role: "terminal",
        label: "Terminal",
        fallback: "kitty",
        cands: &[
            ("Kitty", "kitty"),
            ("Alacritty", "alacritty"),
            ("Foot", "foot"),
            ("WezTerm", "wezterm"),
            ("Ghostty", "ghostty"),
            ("Konsole", "konsole"),
        ],
    },
    RoleDef {
        role: "editor",
        label: "Editor",
        fallback: "kitty -e nvim",
        cands: &[
            ("Neovim", "kitty -e nvim"),
            ("Helix", "kitty -e hx"),
            ("Vim", "kitty -e vim"),
            ("VS Code", "code"),
            ("VSCodium", "codium"),
            ("Zed", "zed"),
            ("Sublime Text", "subl"),
        ],
    },
    RoleDef {
        role: "files",
        label: "File manager",
        fallback: "nautilus",
        cands: &[
            ("Files (Nautilus)", "nautilus"),
            ("Thunar", "thunar"),
            ("Dolphin", "dolphin"),
            ("Nemo", "nemo"),
            ("PCManFM", "pcmanfm-qt"),
            ("Yazi", "kitty -e yazi"),
        ],
    },
    RoleDef {
        role: "notes",
        label: "Notes",
        fallback: "",
        cands: &[
            ("Obsidian", "obsidian"),
            ("Logseq", "logseq"),
            ("Joplin", "joplin-desktop"),
            ("Standard Notes", "standard-notes"),
            ("Zettlr", "zettlr"),
        ],
    },
];

/// Must match the browser case in redku-app.
const BROWSER_ORDER: &str = "firefox|chromium|zen|zen-browser";

/// The binary a launch command actually depends on: the token after `-e`
/// for a terminal-wrapped app (kitty -e nvim -> nvim), else the first word.
fn bin_of(cmd: &str) -> &str {
    let fields: Vec<&str> = cmd.split_whitespace().collect();
    for (i, token) in fields.iter().enumerate() {
        if *token == "-e" {
            if let Some(next) = fields.get(i + 1) {
                return next;
            }
        }
    }
    fields.first().copied().unwrap_or("")
}

fn candidate_aliases(spec: &str) -> Vec<AppAlias> {
    spec.split('|')
        .map(|alt| AppAlias {
            installed: redku_wm::look_path(bin_of(alt)),
            cmd: alt.to_string(),
        })
        .collect()
}

fn resolve_aliases(aliases: &[AppAlias]) -> (String, bool) {
    for alias in aliases {
        if alias.installed {
            return (alias.cmd.clone(), true);
        }
    }
    match aliases.first() {
        Some(first) => (first.cmd.clone(), false),
        None => (String::new(), false),
    }
}

fn resolve_candidate(spec: &str) -> (String, bool) {
    resolve_aliases(&candidate_aliases(spec))
}

fn app_roles() -> Vec<AppRole> {
    let combos = role_combos();
    let mut out = Vec::with_capacity(APP_ROLE_DEFS.len());
    for def in APP_ROLE_DEFS {
        let mut fallback = def.fallback.to_string();
        // The browser default follows redku-app's order: Firefox, then
        // Chromium, then Zen (tarball `zen` or AUR `zen-browser`).
        if def.role == "browser" {
            fallback = resolve_candidate(BROWSER_ORDER).0;
        }
        let mut candidates = Vec::with_capacity(def.cands.len());
        for (label, spec) in def.cands {
            let aliases = candidate_aliases(spec);
            let (cmd, installed) = resolve_aliases(&aliases);
            candidates.push(AppCandidate {
                label: label.to_string(),
                cmd,
                installed,
                aliases,
            });
        }
        out.push(AppRole {
            role: def.role.to_string(),
            label: def.label.to_string(),
            fallback,
            combo: combos.get(def.role).cloned().unwrap_or_default(),
            candidates,
        });
    }
    out
}

/// Maps each app role to the shipped combo its `redku-app <role>` launch is
/// bound to in binds.lua, so the Keybinds page can show and rebind the key
/// beside the app. A role with no shipped bind is absent.
fn role_combos() -> HashMap<String, String> {
    role_combos_at(&binds::binds_path())
}

fn role_combos_at(path: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(src) = std::fs::read(path) else {
        return out;
    };
    let src = String::from_utf8_lossy(&src);
    for line in src.split('\n') {
        if !line.contains("hl.bind(") {
            continue;
        }
        let Some((first, rest)) = binds::bind_line(line) else {
            continue;
        };
        let Some(exec) = binds::exec_capture(&rest) else {
            continue;
        };
        let exec = exec.trim();
        let Some(role) = exec.strip_prefix("redku-app ") else {
            continue;
        };
        let role = role.trim();
        let combo = binds::resolve_keys(&first, "").1;
        if !combo.is_empty() {
            out.insert(role.to_string(), combo);
        }
    }
    out
}

pub fn print_apps(out: &mut dyn Write) -> Result<(), String> {
    let body = serde_json::to_string(&app_roles()).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> EnvGuard {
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

    fn executable(dir: &crate::test_support::TempDir, name: &str) {
        let path = dir.write(name, b"#!/bin/sh\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn candidate_aliases_report_installed_alternative() {
        let _lock = crate::test_support::env_lock();
        let bin_dir = crate::test_support::TempDir::new("apps-zen");
        executable(&bin_dir, "zen-browser");
        let _env = EnvGuard::set(&[("PATH", bin_dir.path().as_os_str().to_os_string())]);

        let aliases = candidate_aliases("zen|zen-browser");
        assert_eq!(aliases.len(), 2, "{aliases:?}");
        assert!(!aliases[0].installed, "zen unexpectedly reported installed");
        assert!(
            aliases[1].installed,
            "zen-browser was not reported installed"
        );
        let (cmd, installed) = resolve_aliases(&aliases);
        assert!(installed);
        assert_eq!(cmd, "zen-browser");
    }

    #[test]
    fn bin_of_picks_after_dash_e() {
        assert_eq!(bin_of("kitty -e nvim"), "nvim");
        assert_eq!(bin_of("kitty -e"), "kitty");
        assert_eq!(bin_of("firefox"), "firefox");
        assert_eq!(bin_of(""), "");
        assert_eq!(bin_of("  code  --flag"), "code");
    }

    #[test]
    fn role_combos_reads_redku_app_binds() {
        let dir = crate::test_support::TempDir::new("apps-binds");
        let binds = dir.path().join("binds.lua");
        std::fs::write(
            &binds,
            "hl.bind(K(mod .. \" + B\"), function() hl.exec_cmd(\"redku-app browser\") end)\n\
             hl.bind(\"XF86AudioMute\", function() hl.exec_cmd(\"redku-app terminal\") end)\n\
             hl.bind(K(mod .. \" + Q\"), function() hl.exec_cmd(\"someone-else\") end)\n",
        )
        .unwrap();

        let combos = role_combos_at(&binds);
        assert_eq!(combos.get("browser").map(String::as_str), Some("SUPER + B"));
        assert_eq!(
            combos.get("terminal").map(String::as_str),
            Some("XF86AudioMute")
        );
        assert_eq!(combos.len(), 2);
        assert!(role_combos_at(&dir.path().join("absent.lua")).is_empty());
    }

    #[test]
    fn print_apps_emits_roles_json() {
        let _lock = crate::test_support::env_lock();
        let bin_dir = crate::test_support::TempDir::new("apps-print");
        executable(&bin_dir, "zen");
        let config_dir = crate::test_support::TempDir::new("apps-print-config");
        let _env = EnvGuard::set(&[
            ("PATH", bin_dir.path().as_os_str().to_os_string()),
            (
                "XDG_CONFIG_HOME",
                config_dir.path().as_os_str().to_os_string(),
            ),
        ]);

        let mut out: Vec<u8> = Vec::new();
        print_apps(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n'));
        let roles: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        let roles = roles.as_array().unwrap();
        assert_eq!(roles.len(), 5);
        assert_eq!(roles[0]["role"], "browser");
        // With no Firefox or Chromium on PATH, a PATH-resident zen is the
        // browser fallback, as redku-app picks.
        assert_eq!(roles[0]["fallback"], "zen");
        assert!(roles[0]["candidates"][0]["installed"].as_bool().is_some());
        // Roles without a shipped bind omit combo entirely (Go omitempty).
        assert!(roles[0].get("combo").is_none(), "{text}");
    }

    #[test]
    fn browser_fallback_prefers_firefox_over_zen() {
        let _lock = crate::test_support::env_lock();
        let bin_dir = crate::test_support::TempDir::new("apps-firefox");
        executable(&bin_dir, "firefox");
        executable(&bin_dir, "zen");
        let config_dir = crate::test_support::TempDir::new("apps-firefox-config");
        let _env = EnvGuard::set(&[
            ("PATH", bin_dir.path().as_os_str().to_os_string()),
            (
                "XDG_CONFIG_HOME",
                config_dir.path().as_os_str().to_os_string(),
            ),
        ]);

        let mut out: Vec<u8> = Vec::new();
        print_apps(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let roles: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(roles[0]["fallback"], "firefox");
    }

    #[test]
    fn browser_fallback_without_any_browser_is_firefox() {
        let _lock = crate::test_support::env_lock();
        let bin_dir = crate::test_support::TempDir::new("apps-none");
        let config_dir = crate::test_support::TempDir::new("apps-none-config");
        let _env = EnvGuard::set(&[
            ("PATH", bin_dir.path().as_os_str().to_os_string()),
            (
                "XDG_CONFIG_HOME",
                config_dir.path().as_os_str().to_os_string(),
            ),
        ]);

        let mut out: Vec<u8> = Vec::new();
        print_apps(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let roles: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(roles[0]["fallback"], "firefox");
    }
}
