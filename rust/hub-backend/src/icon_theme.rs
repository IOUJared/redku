//! Icon-theme enumeration and application: validate an installed
//! theme, remember it, and write it into every toolkit consumer
//! (GTK 3/4, Qt6ct, KDE globals). Mirrors `icon_theme.go`.
//!
//! Go swaps the `runIconCommand` package vars in tests; the Rust seam
//! is [`IconCommandRunner`]: production passes [`RealIconCommands`],
//! tests pass a recording stub to `apply_icon_theme_with` /
//! `current_icon_theme_with`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IconThemeOption {
    pub code: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IconThemeMetadata {
    pub name: String,
    pub hidden: bool,
    pub directories: Vec<String>,
}

/// Runs one external icon-theme command (`gsettings`).
pub trait IconCommandRunner {
    fn run(&self, name: &str, args: &[&str]) -> Result<(), String>;
    fn output(&self, name: &str, args: &[&str]) -> Result<Vec<u8>, String>;
}

/// The real runner: `gsettings` via the shared capture helper, so a
/// failure folds stderr into the error the way Go's `%w` wraps it.
pub struct RealIconCommands;

impl IconCommandRunner for RealIconCommands {
    fn run(&self, name: &str, args: &[&str]) -> Result<(), String> {
        crate::privileged::run_capture(name, args)?;
        Ok(())
    }

    fn output(&self, name: &str, args: &[&str]) -> Result<Vec<u8>, String> {
        crate::privileged::run_capture(name, args)
    }
}

pub fn parse_icon_theme(path: &Path) -> Result<IconThemeMetadata, String> {
    let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let mut meta = IconThemeMetadata::default();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        if section != "Icon Theme" {
            continue;
        }
        let Some(eq) = line.find('=') else {
            continue;
        };
        let key = line[..eq].trim();
        let value = line[eq + 1..].trim();
        match key {
            "Name" => meta.name = value.to_string(),
            "Hidden" => meta.hidden = value.eq_ignore_ascii_case("true"),
            "Directories" | "ScaledDirectories" => {
                for dir in value.split(',') {
                    let dir = dir.trim();
                    if !dir.is_empty() {
                        meta.directories.push(dir.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(meta)
}

pub fn list_icon_themes() -> Vec<IconThemeOption> {
    list_icon_themes_from_dirs(&crate::desktop::desktop_enum::icon_search_dirs())
}

/// A theme applies when any search dir holds its index.theme, offered or
/// hidden: the listing filters hidden themes out (Adwaita ships
/// Hidden=true), but picking one by name must still work.
pub fn icon_theme_installed(theme: &str) -> bool {
    icon_theme_installed_in(theme, &crate::desktop::desktop_enum::icon_search_dirs())
}

pub fn icon_theme_installed_in(theme: &str, roots: &[PathBuf]) -> bool {
    if theme.is_empty() {
        return false;
    }
    roots.iter().any(|root| {
        std::fs::metadata(root.join(theme).join("index.theme")).is_ok_and(|info| !info.is_dir())
    })
}

pub fn list_icon_themes_from_dirs(roots: &[PathBuf]) -> Vec<IconThemeOption> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<IconThemeOption> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let code = entry.file_name().to_string_lossy().into_owned();
            if seen.contains(&code) || code.contains(['\r', '\n']) {
                continue;
            }
            let theme_dir = root.join(&code);
            let Ok(info) = std::fs::metadata(&theme_dir) else {
                continue;
            };
            if !info.is_dir() {
                continue;
            }
            // Go marks the code seen before validation: a hidden or
            // broken first copy shadows a good duplicate in a later root.
            seen.insert(code.clone());
            let Ok(meta) = parse_icon_theme(&theme_dir.join("index.theme")) else {
                continue;
            };
            if meta.hidden || meta.name.is_empty() {
                continue;
            }
            let has_icons = meta.directories.iter().any(|dir| {
                let clean = clean_path(dir);
                if Path::new(dir).is_absolute()
                    || clean == "."
                    || clean == ".."
                    || clean.starts_with("../")
                    || clean
                        .rsplit('/')
                        .next()
                        .is_some_and(|base| base.eq_ignore_ascii_case("cursors"))
                {
                    return false;
                }
                std::fs::metadata(theme_dir.join(dir))
                    .map(|info| info.is_dir())
                    .unwrap_or(false)
            });
            if !has_icons {
                continue;
            }
            out.push(IconThemeOption {
                code,
                name: meta.name,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.code.cmp(&b.code))
    });
    out
}

/// Lexical `filepath.Clean` for the relative checks above: collapses
/// duplicate slashes and `.`/`..` without touching the filesystem.
fn clean_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(&last) if last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            part => parts.push(part),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

pub fn icon_theme_state_path() -> PathBuf {
    crate::desktop::ryoku_config_dir().join("icon-theme")
}

pub fn stored_icon_theme() -> String {
    match std::fs::read_to_string(icon_theme_state_path()) {
        Ok(body) => body.trim().to_string(),
        Err(_) => String::new(),
    }
}

pub fn current_icon_theme() -> String {
    current_icon_theme_with(&RealIconCommands)
}

pub fn current_icon_theme_with(runner: &dyn IconCommandRunner) -> String {
    let stored = stored_icon_theme();
    if !stored.is_empty() {
        return stored;
    }
    if let Ok(theme) = runner.output(
        "gsettings",
        &["get", "org.gnome.desktop.interface", "icon-theme"],
    ) {
        let text = String::from_utf8_lossy(&theme);
        let theme = text.trim().trim_matches(|c| c == '\'' || c == '"');
        if !theme.is_empty() {
            return theme.to_string();
        }
    }
    current_icon_theme_from_files()
}

fn current_icon_theme_from_files() -> String {
    let config = crate::paths::config_home();
    for (path, section, key) in [
        (
            config.join("gtk-3.0").join("settings.ini"),
            "Settings",
            "gtk-icon-theme-name",
        ),
        (
            config.join("qt6ct").join("qt6ct.conf"),
            "Appearance",
            "icon_theme",
        ),
    ] {
        if let Ok(body) = std::fs::read(&path) {
            let value = ini_value(&body, section, key);
            if !value.is_empty() {
                return value.trim_matches(|c| c == '\'' || c == '"').to_string();
            }
        }
    }
    "hicolor".to_string()
}

pub fn sync_default_icon_theme() -> Result<(), String> {
    sync_default_icon_theme_with(&RealIconCommands)
}

/// Covers a box with no remembered pick: GTK4 and libadwaita apps read the
/// icon theme through the settings portal (gsettings), not settings.ini, so
/// gsettings follows the theme the GTK config names. Nothing is remembered,
/// so a later Hub pick or shipped default still wins.
pub fn sync_default_icon_theme_with(runner: &dyn IconCommandRunner) -> Result<(), String> {
    let path = crate::paths::config_home()
        .join("gtk-3.0")
        .join("settings.ini");
    let Ok(body) = std::fs::read(&path) else {
        return Ok(());
    };
    let theme = ini_value(&body, "Settings", "gtk-icon-theme-name")
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .to_string();
    if !icon_theme_installed(&theme) {
        return Ok(());
    }
    runner
        .run(
            "gsettings",
            &["set", "org.gnome.desktop.interface", "icon-theme", &theme],
        )
        .map_err(|err| format!("set org.gnome.desktop.interface icon-theme: {err}"))
}

pub fn apply_icon_theme(theme: &str) -> Result<(), String> {
    apply_icon_theme_with(theme, &RealIconCommands)
}

pub fn apply_icon_theme_with(theme: &str, runner: &dyn IconCommandRunner) -> Result<(), String> {
    if !icon_theme_installed(theme) {
        return Err(format!("icon theme {theme:?} is not installed"));
    }
    let config = crate::paths::config_home();
    let writes: Vec<(PathBuf, &str, &str)> = vec![
        (
            config.join("gtk-3.0").join("settings.ini"),
            "Settings",
            "gtk-icon-theme-name",
        ),
        (
            config.join("gtk-4.0").join("settings.ini"),
            "Settings",
            "gtk-icon-theme-name",
        ),
        (
            config.join("qt6ct").join("qt6ct.conf"),
            "Appearance",
            "icon_theme",
        ),
        (config.join("kdeglobals"), "Icons", "Theme"),
    ];
    // Snapshot every file this writes first: a refusal at any step puts
    // them all back, so the previous theme stays picked everywhere.
    let mut paths: Vec<PathBuf> = vec![icon_theme_state_path()];
    paths.extend(writes.iter().map(|(path, _, _)| path.clone()));
    let before = crate::desktop::snapshot_files(&paths)?;
    let write_all = || -> Result<(), String> {
        for (path, section, key) in &writes {
            set_ini_file_value(path, section, key, theme)
                .map_err(|err| format!("write {}: {err}", path.display()))?;
        }
        crate::desktop::atomic_write_bytes(
            &icon_theme_state_path(),
            format!("{theme}\n").as_bytes(),
            0o644,
        )
        .map_err(|err| format!("remember icon theme: {err}"))?;
        // gsettings runs last, so any failure leaves the session on the
        // previous theme.
        runner
            .run(
                "gsettings",
                &["set", "org.gnome.desktop.interface", "icon-theme", theme],
            )
            .map_err(|err| format!("set org.gnome.desktop.interface icon-theme: {err}"))?;
        Ok(())
    };
    match write_all() {
        Ok(()) => Ok(()),
        Err(err) => {
            if let Err(rerr) = before.restore() {
                return Err(format!("{err}; restore icon theme files: {rerr}"));
            }
            Err(err)
        }
    }
}

pub fn set_ini_file_value(
    path: &Path,
    section: &str,
    key: &str,
    value: &str,
) -> Result<(), String> {
    let body = match std::fs::read(path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err.to_string()),
    };
    crate::desktop::atomic_write_bytes(path, &set_ini_value(&body, section, key, value), 0o644)
}

pub fn ini_value(body: &[u8], wanted_section: &str, wanted_key: &str) -> String {
    let text = String::from_utf8_lossy(body);
    let mut section = String::new();
    for raw in text.split('\n') {
        let trimmed = raw.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
            continue;
        }
        if section != wanted_section || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(eq) = trimmed.find('=') {
            if trimmed[..eq].trim() == wanted_key {
                return trimmed[eq + 1..].trim().to_string();
            }
        }
    }
    String::new()
}

pub fn set_ini_value(body: &[u8], wanted_section: &str, wanted_key: &str, value: &str) -> Vec<u8> {
    let text = String::from_utf8_lossy(body).into_owned();
    let had_newline = text.ends_with('\n');
    let trimmed_text = text.strip_suffix('\n').unwrap_or(&text);
    let mut lines: Vec<String> = if trimmed_text.is_empty() {
        Vec::new()
    } else {
        trimmed_text
            .split('\n')
            .map(|line| line.to_string())
            .collect()
    };

    let mut section = String::new();
    let mut section_found = false;
    let mut insert_at: Option<usize> = None;
    for i in 0..lines.len() {
        let trimmed = lines[i].trim().to_string();
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() >= 2 {
            if section == wanted_section && insert_at.is_none() {
                insert_at = Some(i);
            }
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
            if section == wanted_section {
                section_found = true;
            }
            continue;
        }
        if section != wanted_section || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(eq) = trimmed.find('=') {
            if trimmed[..eq].trim() == wanted_key {
                let indent_len = lines[i]
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .map(|c| c.len_utf8())
                    .sum();
                let indent = lines[i][..indent_len].to_string();
                lines[i] = format!("{indent}{wanted_key}={value}");
                return format!("{}\n", lines.join("\n")).into_bytes();
            }
        }
    }
    if section_found {
        let at = insert_at.unwrap_or(lines.len());
        lines.insert(at, format!("{wanted_key}={value}"));
    } else {
        if !lines.is_empty() && lines.last().map(|line| line.as_str()) != Some("") {
            lines.push(String::new());
        }
        lines.push(format!("[{wanted_section}]"));
        lines.push(format!("{wanted_key}={value}"));
    }
    let mut out = lines.join("\n");
    if had_newline || !out.is_empty() {
        out.push('\n');
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::cell::RefCell;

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

    fn write_icon_theme(root: &Path, code: &str, index: &str, dirs: &[&str]) -> PathBuf {
        let theme = root.join(code);
        std::fs::create_dir_all(&theme).unwrap();
        std::fs::write(theme.join("index.theme"), index).unwrap();
        for dir in dirs {
            std::fs::create_dir_all(theme.join(dir)).unwrap();
        }
        theme
    }

    #[test]
    fn list_icon_themes_filters_labels_and_deduplicates() {
        let first = TempDir::new("icons-first");
        let second = TempDir::new("icons-second");
        write_icon_theme(
            first.path(),
            "papirus",
            "[Icon Theme]\nName=Papirus First\nDirectories=16x16/apps\n",
            &["16x16/apps"],
        );
        write_icon_theme(
            second.path(),
            "papirus",
            "[Icon Theme]\nName=Papirus Duplicate\nDirectories=apps\n",
            &["apps"],
        );
        write_icon_theme(
            first.path(),
            "pretty",
            "[Icon Theme]\nName=Pretty Icons\nScaledDirectories=scalable/apps\n",
            &["scalable/apps"],
        );
        write_icon_theme(
            first.path(),
            "cursor-only",
            "[Icon Theme]\nName=Pointer Only\nDirectories=cursors\n",
            &["cursors"],
        );
        write_icon_theme(
            first.path(),
            "hidden",
            "[Icon Theme]\nName=Hidden Icons\nHidden=TRUE\nDirectories=apps\n",
            &["apps"],
        );
        write_icon_theme(
            first.path(),
            "empty",
            "[Icon Theme]\nName=Missing Directory\nDirectories=apps\n",
            &[],
        );
        let target_root = TempDir::new("icons-target");
        let target = write_icon_theme(
            target_root.path(),
            "linked-target",
            "[Icon Theme]\nName=Linked Icons\nDirectories=apps\n",
            &["apps"],
        );
        std::os::unix::fs::symlink(&target, first.path().join("linked")).unwrap();

        let got =
            list_icon_themes_from_dirs(&[first.path().to_path_buf(), second.path().to_path_buf()]);
        let want = vec![
            IconThemeOption {
                code: "linked".into(),
                name: "Linked Icons".into(),
            },
            IconThemeOption {
                code: "papirus".into(),
                name: "Papirus First".into(),
            },
            IconThemeOption {
                code: "pretty".into(),
                name: "Pretty Icons".into(),
            },
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn parse_icon_theme_uses_icon_theme_section() {
        let dir = TempDir::new("icon-parse");
        let path = dir.write(
            "index.theme",
            b"Name=Wrong\n[Other]\nHidden=true\n[Icon Theme]\nName=Right Name\nHidden=false\nDirectories=apps, places\n",
        );
        let got = parse_icon_theme(&path).unwrap();
        assert_eq!(got.name, "Right Name");
        assert!(!got.hidden);
        assert_eq!(
            got.directories,
            vec!["apps".to_string(), "places".to_string()]
        );
    }

    #[test]
    fn set_ini_value_preserves_other_sections_and_keys() {
        let input = b"# keep\n[Appearance]\nstyle=Fusion\nicon_theme=Old\ncustom_palette=true\n\n[Fonts]\ngeneral=Keep Me\n";
        let got = String::from_utf8_lossy(&set_ini_value(
            input,
            "Appearance",
            "icon_theme",
            "Papirus-Dark",
        ))
        .into_owned();
        for want in [
            "# keep\n",
            "style=Fusion\n",
            "icon_theme=Papirus-Dark\n",
            "custom_palette=true\n",
            "[Fonts]\ngeneral=Keep Me\n",
        ] {
            assert!(
                got.contains(want),
                "updated INI missing {want:?}; got:\n{got}"
            );
        }
        assert!(
            !got.contains("icon_theme=Old"),
            "old value survived:\n{got}"
        );

        let inserted = String::from_utf8_lossy(&set_ini_value(
            b"[Settings]\ngtk-theme-name=Keep\n[Other]\nkey=value\n",
            "Settings",
            "gtk-icon-theme-name",
            "Pretty",
        ))
        .into_owned();
        assert!(
            inserted.contains("gtk-theme-name=Keep\ngtk-icon-theme-name=Pretty\n[Other]"),
            "insert did not stay inside Settings:\n{inserted}"
        );
    }

    struct StubRunner {
        commands: RefCell<Vec<Vec<String>>>,
        output_bytes: Vec<u8>,
    }

    impl IconCommandRunner for StubRunner {
        fn run(&self, name: &str, args: &[&str]) -> Result<(), String> {
            let mut command = vec![name.to_string()];
            command.extend(args.iter().map(|arg| arg.to_string()));
            self.commands.borrow_mut().push(command);
            Ok(())
        }

        fn output(&self, _name: &str, _args: &[&str]) -> Result<Vec<u8>, String> {
            Ok(self.output_bytes.clone())
        }
    }

    #[test]
    fn apply_icon_theme_writes_every_consumer_and_state() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-apply-home");
        let config_root = TempDir::new("icon-apply-config");
        let data = TempDir::new("icon-apply-data");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", ""),
        ]);
        write_icon_theme(
            &data.path().join("icons"),
            "pretty",
            "[Icon Theme]\nName=Pretty Icons\nDirectories=apps\n",
            &["apps"],
        );

        let fixtures: Vec<(PathBuf, &str)> = vec![
            (
                config_root.path().join("gtk-3.0").join("settings.ini"),
                "[Settings]\ngtk-theme-name=KeepGtk3\ngtk-icon-theme-name=Old\n",
            ),
            (
                config_root.path().join("gtk-4.0").join("settings.ini"),
                "[Settings]\ngtk-theme-name=KeepGtk4\n",
            ),
            (
                config_root.path().join("qt6ct").join("qt6ct.conf"),
                "[Appearance]\nstyle=Fusion\nicon_theme=Old\n[Fonts]\ngeneral=KeepQt\n",
            ),
            (
                config_root.path().join("kdeglobals"),
                "[General]\nColorScheme=KeepKDE\n",
            ),
        ];
        for (path, body) in &fixtures {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }

        let runner = StubRunner {
            commands: RefCell::new(Vec::new()),
            output_bytes: b"'Old'\n".to_vec(),
        };
        apply_icon_theme_with("pretty", &runner).unwrap();
        let want_command = vec![
            "gsettings".to_string(),
            "set".to_string(),
            "org.gnome.desktop.interface".to_string(),
            "icon-theme".to_string(),
            "pretty".to_string(),
        ];
        assert_eq!(runner.commands.borrow().clone(), vec![want_command]);
        assert_eq!(stored_icon_theme(), "pretty");
        assert_eq!(current_icon_theme_with(&runner), "pretty");

        let checks: Vec<(PathBuf, Vec<&str>)> = vec![
            (
                config_root.path().join("gtk-3.0").join("settings.ini"),
                vec!["gtk-theme-name=KeepGtk3", "gtk-icon-theme-name=pretty"],
            ),
            (
                config_root.path().join("gtk-4.0").join("settings.ini"),
                vec!["gtk-theme-name=KeepGtk4", "gtk-icon-theme-name=pretty"],
            ),
            (
                config_root.path().join("qt6ct").join("qt6ct.conf"),
                vec!["style=Fusion", "icon_theme=pretty", "general=KeepQt"],
            ),
            (
                config_root.path().join("kdeglobals"),
                vec!["ColorScheme=KeepKDE", "[Icons]", "Theme=pretty"],
            ),
        ];
        for (path, wants) in &checks {
            let body = std::fs::read_to_string(path).unwrap();
            for want in wants {
                assert!(
                    body.contains(want),
                    "{} missing {want:?}; got:\n{body}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn apply_icon_theme_rejects_unknown_theme() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-unknown-home");
        let config_root = TempDir::new("icon-unknown-config");
        let data = TempDir::new("icon-unknown-data");
        let data_dirs = TempDir::new("icon-unknown-dirs");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", data_dirs.path().to_str().unwrap()),
        ]);
        let runner = StubRunner {
            commands: RefCell::new(Vec::new()),
            output_bytes: Vec::new(),
        };
        assert!(apply_icon_theme_with("not-installed", &runner).is_err());
        assert!(
            !icon_theme_state_path().exists(),
            "invalid selection wrote state"
        );
    }

    struct FailingRunner;

    impl IconCommandRunner for FailingRunner {
        fn run(&self, _name: &str, _args: &[&str]) -> Result<(), String> {
            Err("gsettings refused".to_string())
        }

        fn output(&self, _name: &str, _args: &[&str]) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn apply_icon_theme_refusal_puts_every_file_back() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-rollback-home");
        let config_root = TempDir::new("icon-rollback-config");
        let data = TempDir::new("icon-rollback-data");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", ""),
        ]);
        write_icon_theme(
            &data.path().join("icons"),
            "pretty",
            "[Icon Theme]\nName=Pretty Icons\nDirectories=apps\n",
            &["apps"],
        );
        let ini = config_root.path().join("gtk-3.0").join("settings.ini");
        std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
        std::fs::write(&ini, "[Settings]\ngtk-icon-theme-name=Old\n").unwrap();

        let err = apply_icon_theme_with("pretty", &FailingRunner).unwrap_err();
        assert!(err.contains("gsettings refused"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&ini).unwrap(),
            "[Settings]\ngtk-icon-theme-name=Old\n",
            "a refused apply rewrote the GTK config"
        );
        assert!(
            !icon_theme_state_path().exists(),
            "a refused apply remembered the theme anyway"
        );
        assert!(
            !config_root.path().join("gtk-4.0/settings.ini").exists(),
            "a refused apply left new config files behind"
        );
    }

    #[test]
    fn sync_default_icon_theme_sets_gsettings_without_remembering() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-sync-home");
        let config_root = TempDir::new("icon-sync-config");
        let data = TempDir::new("icon-sync-data");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", ""),
        ]);
        write_icon_theme(
            &data.path().join("icons"),
            "pretty",
            "[Icon Theme]\nName=Pretty Icons\nDirectories=apps\n",
            &["apps"],
        );
        let ini = config_root.path().join("gtk-3.0").join("settings.ini");
        std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
        std::fs::write(&ini, "[Settings]\ngtk-icon-theme-name='pretty'\n").unwrap();

        let runner = StubRunner {
            commands: RefCell::new(Vec::new()),
            output_bytes: Vec::new(),
        };
        sync_default_icon_theme_with(&runner).unwrap();
        assert_eq!(
            runner.commands.borrow().clone(),
            vec![vec![
                "gsettings".to_string(),
                "set".to_string(),
                "org.gnome.desktop.interface".to_string(),
                "icon-theme".to_string(),
                "pretty".to_string(),
            ]]
        );
        assert!(
            !icon_theme_state_path().exists(),
            "sync remembered a pick the user never made"
        );
    }

    #[test]
    fn sync_default_icon_theme_noops_without_installed_ini_theme() {
        let _lock = crate::test_support::env_lock();
        let home = TempDir::new("icon-sync2-home");
        let config_root = TempDir::new("icon-sync2-config");
        let data = TempDir::new("icon-sync2-data");
        let _env = EnvGuard::set(&[
            ("HOME", home.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", config_root.path().to_str().unwrap()),
            ("XDG_DATA_HOME", data.path().to_str().unwrap()),
            ("XDG_DATA_DIRS", ""),
        ]);
        // No gtk-3.0/settings.ini at all.
        let runner = StubRunner {
            commands: RefCell::new(Vec::new()),
            output_bytes: Vec::new(),
        };
        sync_default_icon_theme_with(&runner).unwrap();
        assert!(runner.commands.borrow().is_empty());

        // The ini names a theme that is not installed.
        let ini = config_root.path().join("gtk-3.0").join("settings.ini");
        std::fs::create_dir_all(ini.parent().unwrap()).unwrap();
        std::fs::write(&ini, "[Settings]\ngtk-icon-theme-name=missing\n").unwrap();
        sync_default_icon_theme_with(&runner).unwrap();
        assert!(runner.commands.borrow().is_empty());
    }

    #[test]
    fn hidden_theme_is_installed_by_stat() {
        let root = TempDir::new("icon-hidden");
        write_icon_theme(
            root.path(),
            "adwaita-like",
            "[Icon Theme]\nName=Adwaita Like\nHidden=true\nDirectories=apps\n",
            &["apps"],
        );
        assert!(icon_theme_installed_in(
            "adwaita-like",
            &[root.path().to_path_buf()]
        ));
        assert!(!icon_theme_installed_in(
            "missing",
            &[root.path().to_path_buf()]
        ));
        assert!(!icon_theme_installed_in("", &[root.path().to_path_buf()]));
    }
}
