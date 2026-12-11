//! Environment enumeration for the settings pickers: installed
//! icon/cursor themes and X11 keyboard layouts/variants. Pure
//! filesystem reads, no compositor. Mirrors `desktop_enum.go`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KbEntry {
    pub code: String,
    pub name: String,
}

/// Installed cursor themes: icon-theme dirs with a `cursors/` subdir,
/// across the standard search paths, deduped and sorted.
pub fn list_cursor_themes() -> Vec<String> {
    list_cursor_themes_from_dirs(&icon_search_dirs())
}

pub fn list_cursor_themes_from_dirs(dirs: &[PathBuf]) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            // Mirrors Go's DirEntry.IsDir: no symlink following here.
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir {
                continue;
            }
            if std::fs::metadata(entry.path().join("cursors")).is_ok() {
                seen.insert(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    seen.into_iter().collect()
}

pub fn icon_search_dirs() -> Vec<PathBuf> {
    let data_home = crate::paths::data_home();
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let data_dirs = if data_dirs.is_empty() {
        "/usr/local/share:/usr/share".to_string()
    } else {
        data_dirs
    };
    let mut out = vec![
        data_home.join("icons"),
        crate::paths::home_dir().join(".icons"),
    ];
    for dir in data_dirs.split(':') {
        if !dir.is_empty() {
            out.push(PathBuf::from(dir).join("icons"));
        }
    }
    out
}

/// X11 layout codes from the xkb rules base, each as {code, name};
/// falls back to a small common set if the base is absent.
pub fn list_kb_layouts() -> Vec<KbEntry> {
    let mut out = parse_xkb_layouts(Path::new("/usr/share/X11/xkb/rules/base.lst"));
    if out.is_empty() {
        out = parse_xkb_layouts(Path::new("/usr/share/X11/xkb/rules/evdev.lst"));
    }
    if out.is_empty() {
        for c in ["us", "gb", "de", "fr", "es", "it", "ru", "jp"] {
            out.push(KbEntry {
                code: c.to_string(),
                name: c.to_uppercase(),
            });
        }
    }
    out
}

/// X11 variant codes for one layout, each as {code, name}; an unknown
/// layout (or absent base) yields [].
pub fn list_kb_variants(layout: &str) -> Vec<KbEntry> {
    let mut out = parse_xkb_variants(Path::new("/usr/share/X11/xkb/rules/base.lst"), layout);
    if out.is_empty() {
        out = parse_xkb_variants(Path::new("/usr/share/X11/xkb/rules/evdev.lst"), layout);
    }
    out
}

fn read_lines(path: &Path) -> Vec<String> {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| line.to_string())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Reads the "! variant" block, keeping entries for one layout. Lines
/// look like "  <variant>  <layout>: <description>"; the layout field
/// can carry several comma-separated codes, so it is split before
/// matching.
pub fn parse_xkb_variants(path: &Path, layout: &str) -> Vec<KbEntry> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in read_lines(path) {
        let t = line.trim();
        if t.starts_with('!') {
            in_block = t == "! variant";
            continue;
        }
        if !in_block || t.is_empty() {
            continue;
        }
        let fields: Vec<&str> = t.split_whitespace().collect();
        if fields.len() < 2 {
            continue;
        }
        let code = fields[0];
        let rest = t[code.len()..].trim();
        let Some(colon) = rest.find(':') else {
            continue;
        };
        let (layouts, desc) = (&rest[..colon], &rest[colon + 1..]);
        if !layouts.split(',').any(|l| l.trim() == layout) {
            continue;
        }
        out.push(KbEntry {
            code: code.to_string(),
            name: desc.trim().to_string(),
        });
    }
    out
}

/// Reads the "! layout" block of an xkb rules .lst file.
pub fn parse_xkb_layouts(path: &Path) -> Vec<KbEntry> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in read_lines(path) {
        let t = line.trim();
        if t.starts_with('!') {
            in_block = t == "! layout";
            continue;
        }
        if !in_block || t.is_empty() {
            continue;
        }
        let Some(code) = t.split_whitespace().next() else {
            continue;
        };
        out.push(KbEntry {
            code: code.to_string(),
            name: t[code.len()..].trim().to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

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
    fn icon_search_dirs_use_xdg_order() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-search-home");
        let data_home = TempDir::new("icon-search-data");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data_home.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", "/opt/one:/opt/two"),
        ]);
        let want = vec![
            data_home.path().join("icons"),
            home.path().join(".icons"),
            PathBuf::from("/opt/one/icons"),
            PathBuf::from("/opt/two/icons"),
        ];
        assert_eq!(icon_search_dirs(), want);
    }

    #[test]
    fn cursor_themes_need_cursors_subdir() {
        let root = TempDir::new("cursor-themes");
        for (name, with_cursors) in [("alpha", true), ("beta", false)] {
            std::fs::create_dir_all(root.path().join(name)).unwrap();
            if with_cursors {
                std::fs::create_dir_all(root.path().join(name).join("cursors")).unwrap();
            }
        }
        std::fs::create_dir_all(root.path().join("plain-file")).unwrap();
        let got = list_cursor_themes_from_dirs(&[root.path().to_path_buf()]);
        assert_eq!(got, vec!["alpha".to_string()]);
    }

    #[test]
    fn parse_xkb_layouts_and_variants() {
        let dir = TempDir::new("xkb");
        let path = dir.write(
            "rules.lst",
            b"! layout\n  us  English (US)\n  de  German\n! variant\n  dvorak  us,gb: Dvorak\n  nodeadkeys  de: Dead keys\n  colemak  us: Colemak\n",
        );
        assert_eq!(
            parse_xkb_layouts(&path),
            vec![
                KbEntry {
                    code: "us".into(),
                    name: "English (US)".into()
                },
                KbEntry {
                    code: "de".into(),
                    name: "German".into()
                },
            ]
        );
        assert_eq!(
            parse_xkb_variants(&path, "us"),
            vec![
                KbEntry {
                    code: "dvorak".into(),
                    name: "Dvorak".into()
                },
                KbEntry {
                    code: "colemak".into(),
                    name: "Colemak".into()
                },
            ]
        );
        assert!(parse_xkb_variants(&path, "xx").is_empty());
        assert!(parse_xkb_layouts(Path::new("/nonexistent-xyz.lst")).is_empty());
    }
}
