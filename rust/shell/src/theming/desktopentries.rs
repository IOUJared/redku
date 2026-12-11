//! desktopentries.go: the `redku-shell no-display-entries` CLI — every
//! .desktop entry with NoDisplay=true, first root wins on duplicate ids.

use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct DesktopEntryMetadata {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub icon: String,
    #[serde(
        rename = "startupClass",
        skip_serializing_if = "String::is_empty",
        default
    )]
    pub startup_class: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub comment: String,
    #[serde(skip)]
    pub no_display: bool,
}

#[derive(Debug, Serialize)]
struct NoDisplayEntryIndex {
    entries: Vec<DesktopEntryMetadata>,
}

pub(crate) fn run_no_display_entries() -> i32 {
    let entries = no_display_desktop_entries(&desktop_entry_roots());
    let index = NoDisplayEntryIndex { entries };
    match serde_json::to_string(&index) {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("redku-shell: no-display-entries: {e}");
            1
        }
    }
}

pub(crate) fn desktop_entry_roots() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let data_home = match std::env::var("XDG_DATA_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(&home).join(".local").join("share"),
    };
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    let mut roots = vec![data_home.join("applications")];
    for dir in data_dirs.split(':') {
        if !dir.is_empty() {
            roots.push(PathBuf::from(dir).join("applications"));
        }
    }
    roots
}

pub(crate) fn no_display_desktop_entries(roots: &[PathBuf]) -> Vec<DesktopEntryMetadata> {
    use std::collections::HashSet;
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<DesktopEntryMetadata> = Vec::new();
    for root in roots {
        let mut found: Vec<(String, PathBuf)> = Vec::new();
        fn walk(dir: &Path, root: &Path, found: &mut Vec<(String, PathBuf)>) {
            let rd = match std::fs::read_dir(dir) {
                Ok(r) => r,
                Err(_) => return,
            };
            for entry in rd.flatten() {
                let path = entry.path();
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    walk(&path, root, found);
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.ends_with(".desktop") {
                    continue;
                }
                if let Ok(rel) = path.strip_prefix(root) {
                    let id = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().to_string())
                        .collect::<Vec<_>>()
                        .join("-");
                    found.push((id, path));
                }
            }
        }
        walk(root, root, &mut found);
        found.sort_by(|a, b| a.0.cmp(&b.0));
        for (id, path) in found {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(mut entry) = read_desktop_entry(&path) else {
                continue;
            };
            if !entry.no_display {
                continue;
            }
            entry.id = id;
            entries.push(entry);
        }
    }
    entries
}

pub(crate) fn read_desktop_entry(path: &Path) -> Option<DesktopEntryMetadata> {
    let bytes = std::fs::read(path).ok()?;
    let mut entry = DesktopEntryMetadata::default();
    let mut in_entry = false;
    let mut found_section = false;
    for raw in String::from_utf8_lossy(&bytes).lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            found_section = found_section || in_entry;
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Name" => entry.name = value.trim().to_string(),
            "Icon" => entry.icon = value.trim().to_string(),
            "StartupWMClass" => entry.startup_class = value.trim().to_string(),
            "Comment" => entry.comment = value.trim().to_string(),
            "NoDisplay" => entry.no_display = value.trim().eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    if found_section {
        Some(entry)
    } else {
        None
    }
}
