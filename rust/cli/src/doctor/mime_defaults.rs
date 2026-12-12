//! Unfreeze the default-app map, mirroring
//! `doctor/reconcile_mime_defaults.go`: Redku used to materialize
//! its own map into ~/.config/mimeapps.list, so each update
//! overwrote the user's picks. The map ships to the site layer now;
//! this drops the entries left frozen in the user's file that are
//! only copies of Redku's values, and keeps whatever they chose.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

const MIME_DEFAULTS_SECTION: &str = "Default Applications";

/// Every mimeapps.list below the user's own file, nearest layer
/// first, as the XDG spec orders them.
fn vendor_mime_lists() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let data_home = crate::sys::xdg("XDG_DATA_HOME", ".local/share");
    out.push(PathBuf::from(data_home).join("applications/mimeapps.list"));
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let dirs = if dirs.is_empty() {
        "/usr/local/share:/usr/share".to_string()
    } else {
        dirs
    };
    for dir in dirs.split(':') {
        if dir.is_empty() {
            continue;
        }
        out.push(PathBuf::from(dir).join("applications/mimeapps.list"));
    }
    out
}

fn user_mime_list() -> PathBuf {
    PathBuf::from(crate::sys::config_home()).join("mimeapps.list")
}

pub(crate) fn reconcile_mime_defaults(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = user_mime_list();
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return super::ok_res(redku_i18n::t(
                "no user mimeapps.list; default apps come from the shipped map",
            ));
        }
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read %s: %v",
                &[&path.to_string_lossy(), &err],
            ))
            .with_fix(redku_i18n::t(
                "fix the file permissions, then run `redku doctor`",
            ));
        }
    };

    let mut vendor: HashMap<String, String> = HashMap::new();
    for candidate in vendor_mime_lists() {
        let Ok(body) = std::fs::read_to_string(&candidate) else {
            continue;
        };
        for (mime, app) in mime_defaults(&body) {
            vendor.entry(mime).or_insert(app);
        }
    }
    if vendor.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no shipped default-app map is installed; the user's mimeapps.list is left alone",
        ));
    }

    let (next, dropped) = strip_redundant_defaults(&raw, &vendor);
    if dropped == 0 {
        return super::ok_res(redku_i18n::t(
            "mimeapps.list holds only the defaults you chose",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "mimeapps.list still carries %d default(s) copied from Redku's map",
            &[&dropped],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor drops them, so your own picks are what remains and Redku's defaults come from the shipped map",
        ));
    }

    if strip_comments(&next).trim().is_empty() {
        if let Err(err) = std::fs::remove_file(&path) {
            return super::fail_res(redku_i18n::tf(
                "could not remove the stale %s: %v",
                &[&path.to_string_lossy(), &err],
            ));
        }
        return super::fixed_res(redku_i18n::t(
            "removed a mimeapps.list that only copied Redku's map; default apps now follow the shipped one",
        ));
    }
    if let Err(err) = replace_file_keeping_mode(&path, next.as_bytes()) {
        return super::fail_res(redku_i18n::tf(
            "could not rewrite %s: %v",
            &[&path.to_string_lossy(), &err],
        ))
        .with_fix(redku_i18n::t(
            "fix the file permissions, then run `redku doctor`",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "dropped %d default(s) copied from Redku's map; the apps you picked yourself are untouched",
        &[&dropped],
    ))
}

/// The [Default Applications] table out of a mimeapps.list.
pub(crate) fn mime_defaults(text: &str) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let mut section = "";
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim();
            continue;
        }
        if section != MIME_DEFAULTS_SECTION {
            continue;
        }
        if let Some((mime, app)) = split_entry(trimmed) {
            out.insert(mime, app);
        }
    }
    out
}

/// Parses `mime=app.desktop;` into its two halves. The value is a
/// desktop-id list; the trailing separator the spec allows is not
/// part of it.
pub(crate) fn split_entry(line: &str) -> Option<(String, String)> {
    let (mime, app) = line.split_once('=')?;
    let mime = mime.trim();
    let app = app.trim().trim_end_matches(';').trim();
    if mime.is_empty() || app.is_empty() {
        return None;
    }
    Some((mime.to_string(), app.to_string()))
}

/// Removes the [Default Applications] entries whose value a lower
/// layer already provides, keeping the file's own order, comments
/// and other sections. An emptied section header goes with them.
pub(crate) fn strip_redundant_defaults(
    text: &str,
    vendor: &HashMap<String, String>,
) -> (String, usize) {
    let mut kept: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    let mut section = "";
    let mut header_at: Option<usize> = None;
    let mut section_kept = false;

    let close_section =
        |kept: &mut Vec<String>, header_at: &mut Option<usize>, section_kept: &mut bool| {
            if let Some(index) = *header_at {
                if !*section_kept {
                    kept.remove(index);
                }
            }
            *header_at = None;
            *section_kept = false;
        };

    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            close_section(&mut kept, &mut header_at, &mut section_kept);
            section = trimmed[1..trimmed.len() - 1].trim();
            kept.push(line.to_string());
            if section == MIME_DEFAULTS_SECTION {
                header_at = Some(kept.len() - 1);
            }
            continue;
        }
        if section == MIME_DEFAULTS_SECTION && !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((mime, app)) = split_entry(trimmed) {
                if vendor
                    .get(&mime)
                    .map(|value| value == &app)
                    .unwrap_or(false)
                {
                    dropped += 1;
                    continue;
                }
                section_kept = true;
            }
        }
        kept.push(line.to_string());
    }
    close_section(&mut kept, &mut header_at, &mut section_kept);

    let mut out = kept.join("\n");
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    (out, dropped)
}

/// What is left once comments and blank lines go, used only to ask
/// whether a file still says anything.
fn strip_comments(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            continue;
        }
        out.push_str(trimmed);
    }
    out
}

/// Writes data over path atomically, keeping its mode.
fn replace_file_keeping_mode(path: &std::path::Path, data: &[u8]) -> Result<(), String> {
    let info = std::fs::metadata(path).map_err(|err| err.to_string())?;
    let dir = path.parent().unwrap_or(std::path::Path::new("."));
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        ".{base}.redku-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        std::fs::set_permissions(
            &tmp,
            std::fs::Permissions::from_mode(info.permissions().mode() & 0o777),
        )
        .map_err(|err| err.to_string())?;
        file.write_all(data).map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        format!("replace {}: {err}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    const SHIPPED_MAP: &str = "[Default Applications]\ntext/plain=redku-nvim.desktop\ntext/html=redku-nvim.desktop\nvideo/mp4=mpv.desktop\n";

    fn mime_sandbox(user_file: &str) -> (std::sync::MutexGuard<'static, ()>, EnvGuard, PathBuf) {
        let lock = env_lock();
        let dir = temp_dir("mime-sandbox");
        let cfg = dir.join("config");
        let data = dir.join("data");
        let vendor = dir.join("vendor");
        for path in [
            &cfg,
            &data.join("applications"),
            &vendor.join("applications"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(vendor.join("applications/mimeapps.list"), SHIPPED_MAP).unwrap();
        let path = cfg.join("mimeapps.list");
        if !user_file.is_empty() {
            std::fs::write(&path, user_file).unwrap();
        }
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_DATA_DIRS", &vendor.to_string_lossy()),
        ]);
        (lock, guard, path)
    }

    #[test]
    fn mime_defaults_frozen_copy_is_removed() {
        let (_lock, _guard, path) = mime_sandbox(SHIPPED_MAP);
        let hooks = super::super::Hooks::default();
        let result = reconcile_mime_defaults(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(path.exists(), "check-only must not touch the file");

        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            !path.exists(),
            "a pure copy of the shipped map should be gone"
        );

        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn mime_defaults_keeps_users_own_picks() {
        let user = "[Default Applications]\ntext/plain=redku-nvim.desktop\ntext/html=firefox.desktop\nx-scheme-handler/http=firefox.desktop\nimage/png=org.gnome.Loupe.desktop\nvideo/mp4=mpv.desktop\n";
        let (_lock, _guard, path) = mime_sandbox(user);
        let hooks = super::super::Hooks::default();
        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let got = std::fs::read_to_string(&path).unwrap();
        let left = mime_defaults(&got);
        assert_eq!(
            left.get("text/html").map(String::as_str),
            Some("firefox.desktop")
        );
        assert_eq!(
            left.get("x-scheme-handler/http").map(String::as_str),
            Some("firefox.desktop")
        );
        assert_eq!(
            left.get("image/png").map(String::as_str),
            Some("org.gnome.Loupe.desktop")
        );
        assert!(
            !left.contains_key("text/plain"),
            "copied default must be gone: {got}"
        );
        assert!(!left.contains_key("video/mp4"), "{got}");
        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn mime_defaults_leaves_other_sections_and_comments() {
        let user = "# my associations\n[Added Associations]\ntext/plain=redku-nvim.desktop;kate.desktop;\n\n[Default Applications]\ntext/plain=redku-nvim.desktop\napplication/pdf=org.gnome.Evince.desktop\n\n[Removed Associations]\ntext/html=chromium.desktop;\n";
        let (_lock, _guard, path) = mime_sandbox(user);
        let hooks = super::super::Hooks::default();
        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let got = std::fs::read_to_string(&path).unwrap();
        assert!(got.contains("# my associations"), "{got}");
        assert!(got.contains("[Added Associations]"), "{got}");
        assert!(
            got.contains("application/pdf=org.gnome.Evince.desktop"),
            "{got}"
        );
        assert!(got.contains("[Removed Associations]"), "{got}");
        assert!(
            got.contains("[Default Applications]"),
            "header stays while a pick remains under it: {got}"
        );
    }

    #[test]
    fn mime_defaults_empty_section_header_goes_too() {
        let user = "[Default Applications]\ntext/plain=redku-nvim.desktop\n\n[Added Associations]\ntext/html=chromium.desktop;\n";
        let (_lock, _guard, path) = mime_sandbox(user);
        let hooks = super::super::Hooks::default();
        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let got = std::fs::read_to_string(&path).unwrap();
        assert!(
            !got.contains("[Default Applications]"),
            "emptied header must go: {got}"
        );
        assert!(got.contains("[Added Associations]"), "{got}");
    }

    #[test]
    fn mime_defaults_no_user_file_and_no_vendor_map() {
        let (_lock, _guard, _path) = mime_sandbox("");
        let hooks = super::super::Hooks::default();
        let result = reconcile_mime_defaults(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("no user mimeapps.list"),
            "{result:?}"
        );
    }

    #[test]
    fn split_entry_handles_spec_shape() {
        assert_eq!(
            split_entry("text/plain=redku-nvim.desktop;"),
            Some(("text/plain".to_string(), "redku-nvim.desktop".to_string()))
        );
        assert_eq!(split_entry("noequals"), None);
        assert_eq!(split_entry("=app.desktop"), None);
        assert_eq!(split_entry("text/plain="), None);
    }
}
