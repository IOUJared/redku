//! binds.lua parsing shared by the readers that still walk the file: the apps
//! page maps a launcher role to its shipped chord. The keybind legend the Hub
//! and cheatsheet draw no longer comes from here; the active provider reports
//! it. Mirrors `ryoku/hub/backend/binds.go`.
//!
//! This file is declared from `apps.rs` (`#[path = "binds.rs"] mod binds;`)
//! because `main.rs` declares no `binds` module of its own.

use std::path::PathBuf;

/// The live binds.lua the desktop loads, under the user's config home, so a
/// read here matches what the running session binds.
pub(crate) fn binds_path() -> PathBuf {
    crate::paths::config_home()
        .join("hypr")
        .join("modules")
        .join("binds.lua")
}

/// The `reBind` capture (`hl\.bind\((.*?),\s*(.+)$`) without a regex engine:
/// the first argument runs to the first comma after `hl.bind(`, the rest is
/// what follows that comma and any whitespace.
pub(crate) fn bind_line(line: &str) -> Option<(String, String)> {
    let start = line.find("hl.bind(")? + "hl.bind(".len();
    let rest = &line[start..];
    let comma = rest.find(',')?;
    let first = &rest[..comma];
    let second = rest[comma + 1..].trim_start();
    if second.is_empty() {
        return None;
    }
    Some((first.to_string(), second.to_string()))
}

/// The `reExec` capture (`exec_cmd\("([^"]*)"`): the quoted argument of the
/// first `exec_cmd("…")` in `s`.
pub(crate) fn exec_capture(s: &str) -> Option<String> {
    let marker = "exec_cmd(\"";
    let start = s.find(marker)? + marker.len();
    let rest = &s[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// First hl.bind arg -> (display tokens, raw combo). The arg may be wrapped
/// in the K() rebind helper (K(mod .. " + Q")); unwrap it first. Then it is
/// either a quoted key literal ("XF86AudioRaiseVolume") or a Lua concat
/// (mod .. " + SHIFT + A"); inside the workspace loop the key/i identifier
/// becomes the loop variable. The raw combo is what K() keys on at runtime,
/// i.e. the rebind id.
pub(crate) fn resolve_keys(arg: &str, loop_var: &str) -> (Vec<String>, String) {
    let mut arg = arg.trim();
    if arg.starts_with("K(") && arg.ends_with(')') && arg.len() >= 3 {
        arg = arg[2..arg.len() - 1].trim();
    }
    if arg.starts_with('"') {
        let s = unquote(arg);
        return (split_combo(&s), s);
    }
    let mut raw = String::new();
    for part in arg.split("..") {
        let part = part.trim();
        match part {
            "mod" => raw.push_str("SUPER"),
            "key" | "i" => raw.push_str(loop_var),
            _ if part.starts_with('"') => raw.push_str(&unquote(part)),
            _ => raw.push_str(part),
        }
    }
    (split_combo(&raw), raw)
}

pub(crate) fn split_combo(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in s.split('+') {
        let part = part.trim();
        if !part.is_empty() {
            out.push(pretty_key(part).to_string());
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

fn pretty_key(tok: &str) -> &str {
    match tok {
        "SUPER" => "Super",
        "SHIFT" => "Shift",
        "ALT" => "Alt",
        "CTRL" | "CONTROL" => "Ctrl",
        "Return" => "Enter",
        "comma" => ",",
        "grave" => "`",
        "Left" => "\u{2190}",
        "Right" => "\u{2192}",
        "Up" => "\u{2191}",
        "Down" => "\u{2193}",
        "mouse:272" => "LMB",
        "mouse:273" => "RMB",
        "mouse_up" => "Scroll \u{2191}",
        "mouse_down" => "Scroll \u{2193}",
        "XF86AudioRaiseVolume" => "Vol +",
        "XF86AudioLowerVolume" => "Vol \u{2212}",
        "XF86AudioMute" => "Mute",
        "XF86AudioPlay" => "Play",
        "XF86AudioPause" => "Pause",
        "XF86AudioNext" => "Next",
        "XF86AudioPrev" => "Prev",
        "XF86TouchpadToggle" => "Touchpad",
        "XF86TouchpadOn" => "Touchpad On",
        "XF86TouchpadOff" => "Touchpad Off",
        _ => tok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_keys_unwraps_k_and_concat() {
        let (keys, raw) = resolve_keys("K(mod .. \" + Q\")", "");
        assert_eq!(keys, vec!["Super", "Q"]);
        assert_eq!(raw, "SUPER + Q");

        let (keys, raw) = resolve_keys("mod .. \" + SHIFT + A\"", "");
        assert_eq!(keys, vec!["Super", "Shift", "A"]);
        assert_eq!(raw, "SUPER + SHIFT + A");
    }

    #[test]
    fn resolve_keys_quoted_literal_and_loop_var() {
        let (keys, raw) = resolve_keys("\"XF86AudioRaiseVolume\"", "");
        assert_eq!(keys, vec!["Vol +"]);
        assert_eq!(raw, "XF86AudioRaiseVolume");

        let (keys, raw) = resolve_keys("mod .. \" + \" .. key", "3");
        assert_eq!(keys, vec!["Super", "3"]);
        assert_eq!(raw, "SUPER + 3");
    }

    #[test]
    fn pretty_keys_match_go_table() {
        assert_eq!(split_combo("CTRL + Return"), vec!["Ctrl", "Enter"]);
        assert_eq!(split_combo("CONTROL + comma"), vec!["Ctrl", ","]);
        assert_eq!(split_combo("SUPER + Left"), vec!["Super", "\u{2190}"]);
        assert_eq!(split_combo("mouse:272"), vec!["LMB"]);
        assert_eq!(split_combo(""), Vec::<String>::new());
    }

    #[test]
    fn bind_line_and_exec_capture() {
        let line =
            "hl.bind(K(mod .. \" + B\"), opts, function() hl.exec_cmd(\"redku-app browser\") end)";
        let (first, rest) = bind_line(line).unwrap();
        assert_eq!(first, "K(mod .. \" + B\")");
        assert!(rest.starts_with("opts,"));
        assert_eq!(exec_capture(&rest).as_deref(), Some("redku-app browser"));

        assert!(bind_line("hl.bind()").is_none());
        assert!(bind_line("no bind here").is_none());
        assert!(exec_capture("hl.exec_cmd('x')").is_none());
    }

    #[test]
    fn binds_path_under_config_home() {
        let _guard = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("binds-path");
        let old = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        let got = binds_path();
        match old {
            Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        assert_eq!(
            got,
            dir.path().join("hypr").join("modules").join("binds.lua")
        );
    }
}
