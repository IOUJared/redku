//! Launcher entries a person adds in Settings: ordinary .desktop
//! files in their own applications folder, so every launcher lists
//! them. The marker key says which files are ours; a file without
//! it is never read, changed or removed. Mirrors
//! `ryoku/hub/backend/appentries.go`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const ENTRY_MARKER: &str = "X-Redku-Entry";
const ENTRY_PREFIX: &str = "redku-entry-";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub terminal: bool,
}

fn entry_id_ok(id: &str) -> bool {
    match id.strip_prefix(ENTRY_PREFIX) {
        Some(rest) => {
            !rest.is_empty()
                && rest.chars().count() <= 80
                && rest
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        }
        None => false,
    }
}

pub fn app_entries_dir() -> PathBuf {
    crate::paths::data_home().join("applications")
}

/// Go's `strings.NewReplacer("\\", "\\", "\s", " ")`: a left-to-right
/// scan where `\\` collapses to `\` and `\s` to a space; any other
/// backslash is kept verbatim.
fn entry_plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some('s') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn entry_escape(text: &str) -> String {
    text.replace('\\', "\\\\")
}

/// A percent that starts no field code is literal, written twice.
/// Quoted spans are left alone (the shell there owns the percent).
fn escape_loose_percents(command: &str) -> String {
    let bytes = command.as_bytes();
    let mut out = String::with_capacity(command.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(quote as char);
            i += 1;
            while i < bytes.len() && bytes[i] != quote {
                // Copy one UTF-8 char.
                let ch_len = utf8_len(bytes[i]);
                out.push_str(&command[i..i + ch_len]);
                i += ch_len;
            }
            if i < bytes.len() {
                out.push(quote as char);
                i += 1;
            }
        } else if b == b'%' {
            let next = bytes.get(i + 1).copied();
            let is_field_code = matches!(next, Some(c) if matches!(c, b'f' | b'F' | b'u' | b'U' | b'i' | b'c' | b'k' | b'%'));
            if is_field_code {
                out.push('%');
            } else {
                out.push_str("%%");
            }
            i += 1;
        } else {
            let ch_len = utf8_len(b);
            out.push_str(&command[i..i + ch_len]);
            i += ch_len;
        }
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else {
        2
    }
}

fn desktop_entry_keys(text: &str) -> std::collections::HashMap<String, String> {
    let mut keys = std::collections::HashMap::new();
    let mut in_entry = false;
    for raw_line in text.split('\n') {
        let line = raw_line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if in_entry && !line.starts_with('#') {
            if let Some(eq) = line.find('=') {
                keys.insert(
                    line[..eq].trim().to_string(),
                    line[eq + 1..].trim().to_string(),
                );
            }
        }
    }
    keys
}

pub fn read_app_entries(dir: &Path) -> Result<Vec<AppEntry>, String> {
    let mut entries = Vec::new();
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Ok(entries);
    };
    let mut paths: Vec<PathBuf> = read_dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(ENTRY_PREFIX) && n.ends_with(".desktop"))
        })
        .collect();
    paths.sort();
    for path in paths {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        let keys = desktop_entry_keys(&body);
        let Some(id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".desktop"))
            .map(str::to_string)
        else {
            continue;
        };
        if keys.get(ENTRY_MARKER).map(String::as_str) != Some("true") || !entry_id_ok(&id) {
            continue;
        }
        let get = |key: &str| keys.get(key).cloned().unwrap_or_default();
        entries.push(AppEntry {
            id,
            name: entry_plain(&get("Name")),
            command: entry_plain(&get("Exec")).replace("%%", "%"),
            icon: entry_plain(&get("Icon")),
            terminal: get("Terminal") == "true",
        });
    }
    entries.sort_by_key(|e| e.name.to_lowercase());
    Ok(entries)
}

impl AppEntry {
    fn check(&self) -> Result<(), String> {
        if !entry_id_ok(&self.id) {
            return Err(format!("{:?} is not a launcher entry id", self.id));
        }
        if self.name.trim().is_empty() || self.command.trim().is_empty() {
            return Err("a launcher entry needs a name and a command".to_string());
        }
        for value in [&self.name, &self.command, &self.icon] {
            if value.len() > 4096 || value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
                return Err("a launcher entry holds one line of text in each field".to_string());
            }
        }
        Ok(())
    }

    fn desktop_file(&self) -> String {
        let mut command = self.command.trim().to_string();
        // Nothing expands ~ in a desktop file.
        if let Some(rest) = command.strip_prefix("~/") {
            if let Ok(home) = std::env::var("HOME") {
                command = format!("{home}/{rest}");
            }
        }
        let command = escape_loose_percents(&command);
        let mut body = format!(
            "[Desktop Entry]\nType=Application\nName={}\nExec={}\n",
            entry_escape(self.name.trim()),
            entry_escape(&command)
        );
        let icon = self.icon.trim();
        if !icon.is_empty() {
            body.push_str(&format!("Icon={}\n", entry_escape(icon)));
        }
        body.push_str(&format!(
            "Terminal={}\n{ENTRY_MARKER}=true\n",
            self.terminal
        ));
        body
    }
}

/// Makes the entries on disk the ones given: a new or changed one is
/// written, one left out is removed, and an unchanged file is not
/// touched.
pub fn set_app_entries(dir: &Path, wanted: &[AppEntry]) -> Result<(), String> {
    let mut keep = std::collections::HashSet::new();
    for entry in wanted {
        entry.check()?;
        if !keep.insert(entry.id.clone()) {
            return Err(format!("the launcher entry {:?} is listed twice", entry.id));
        }
    }
    let current = read_app_entries(dir)?;
    let have: std::collections::HashMap<String, AppEntry> =
        current.iter().map(|e| (e.id.clone(), e.clone())).collect();
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    for entry in wanted {
        let path = dir.join(format!("{}.desktop", entry.id));
        match have.get(&entry.id) {
            Some(known) if known == entry => continue,
            Some(_) => {}
            None => {
                if std::fs::symlink_metadata(&path).is_ok() {
                    return Err(format!(
                        "{} was not made by Redku Settings, so it stays as it is",
                        path.display()
                    ));
                }
            }
        }
        crate::desktop::atomic_write_bytes(&path, entry.desktop_file().as_bytes(), 0o644)?;
    }
    for entry in &current {
        if !keep.contains(&entry.id) {
            match std::fs::remove_file(dir.join(format!("{}.desktop", entry.id))) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.to_string()),
            }
        }
    }
    Ok(())
}

pub fn run_app_entries(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let mut rest = args;
    if rest.len() == 2 && rest[0] == "set" {
        let wanted: Vec<AppEntry> = serde_json::from_str(&rest[1])
            .map_err(|err| format!("read the launcher entries: {err}"))?;
        set_app_entries(&app_entries_dir(), &wanted)?;
        rest = &[];
    }
    if !rest.is_empty() {
        return Err("usage: redku-hub apps entries [set <json>]".to_string());
    }
    let entries = read_app_entries(&app_entries_dir())?;
    let body = serde_json::to_string(&entries).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    out.write_all(b"\n").map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn entry(id: &str, name: &str, command: &str) -> AppEntry {
        AppEntry {
            id: id.to_string(),
            name: name.to_string(),
            command: command.to_string(),
            ..AppEntry::default()
        }
    }

    #[test]
    fn entries_round_trip_and_leave_other_files_alone() {
        let dir = TempDir::new("app-entries").path().join("applications");
        let mail = AppEntry {
            icon: "mail".to_string(),
            ..entry(
                "redku-entry-mail",
                "Mail",
                "xdg-open https://mail.test/a%20b \"c%20d\" %u",
            )
        };
        let tool = AppEntry {
            terminal: true,
            ..entry("redku-entry-tool", "a\\b", "htop")
        };
        set_app_entries(&dir, &[tool.clone(), mail.clone()]).unwrap();
        let got = read_app_entries(&dir).unwrap();
        assert_eq!(got, vec![tool, mail]);

        let body = std::fs::read_to_string(dir.join("redku-entry-mail.desktop")).unwrap();
        assert!(
            body.contains("Exec=xdg-open https://mail.test/a%%20b \"c%20d\" %u"),
            "{body}"
        );

        let foreign = dir.join("redku-entry-own.desktop");
        std::fs::write(&foreign, "[Desktop Entry]\nName=Own\nExec=own\n").unwrap();
        assert!(set_app_entries(&dir, &[entry("redku-entry-own", "x", "y")]).is_err());
        set_app_entries(&dir, &[]).unwrap();
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(left[0].path(), foreign);
    }

    #[test]
    fn entries_refuse_unsafe_values_without_writing() {
        for bad in [
            entry("../evil", "x", "y"),
            entry("redku-entry-x", "", "y"),
            entry("redku-entry-x", "x", " "),
            entry("redku-entry-x", "x\nExec=evil", "y"),
        ] {
            let dir = TempDir::new("app-entries-bad").path().to_path_buf();
            assert!(
                set_app_entries(&dir, std::slice::from_ref(&bad)).is_err(),
                "{bad:?}"
            );
            let left = std::fs::read_dir(&dir)
                .map(|d| d.flatten().count())
                .unwrap_or(0);
            assert_eq!(left, 0, "{bad:?} wrote files");
        }
    }
}
