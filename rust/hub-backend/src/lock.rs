//! Lock skin management behind the Hub. Mirrors `lock.go`: `list` scans the
//! qylock themes tree (unioned with store receipts), `set` escalates to
//! install the SDDM greeter theme first and writes the session pref only
//! after the admin password took, and `apply-greeter` is the privileged
//! half run under pkexec.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::rice::atomic_write_bytes;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LockSkin {
    pub slug: String,
    pub name: String,
    pub theme: String,
    pub summary: String,
    pub blurb: String,
    pub tags: Option<Vec<String>>,
    pub preview: String,
    pub installed: bool,
    pub active: bool,
    #[serde(rename = "sizeKB")]
    pub size_kb: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LockResponse {
    pub active: String,
    pub skins: Vec<LockSkin>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

struct Curated {
    name: &'static str,
    theme: &'static str,
    summary: &'static str,
    blurb: &'static str,
    tags: &'static [&'static str],
}

fn curated(slug: &str) -> Option<Curated> {
    match slug {
        "clockwork/orbital" => Some(Curated {
            name: "Orbital",
            theme: "Clockwork",
            tags: &["Clockwork"],
            summary: "An orbital clock that winds up to unlock",
            blurb: "Concentric minute and second rings sweep past a bold hour readout; typing your key winds the mechanism before it springs open.",
        }),
        "clockwork/tape" => Some(Curated {
            name: "Tape",
            theme: "Clockwork",
            tags: &["Clockwork"],
            summary: "Time on warm, scrolling film reels",
            blurb: "Hours, minutes, and seconds roll past on sprocketed tape behind an amber readout beam, like a frame of film paused at now.",
        }),
        _ => None,
    }
}

fn xdg_home(env: &str, sub: &str) -> PathBuf {
    match std::env::var_os(env) {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(sub),
    }
}

pub fn qylock_themes_dir() -> PathBuf {
    xdg_home("XDG_DATA_HOME", ".local/share")
        .join("qylock")
        .join("themes")
}

pub fn qylock_theme_pref() -> PathBuf {
    xdg_home("XDG_CONFIG_HOME", ".config")
        .join("qylock")
        .join("theme")
}

fn lock_receipts_dir() -> PathBuf {
    xdg_home("XDG_STATE_HOME", ".local/state")
        .join("redku")
        .join("store")
        .join("lockscreens")
}

pub fn file_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

pub fn read_lock_pref(path: &Path) -> String {
    match std::fs::read_to_string(path) {
        Ok(body) => body.trim().to_string(),
        Err(_) => String::new(),
    }
}

fn clock_format_24h() -> bool {
    let path = xdg_home("XDG_CONFIG_HOME", ".config")
        .join("redku")
        .join("shell.json");
    let Ok(body) = std::fs::read(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return false;
    };
    value
        .get("general")
        .and_then(|g| g.get("clock_format_24_h"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn list_lock_skins() -> LockResponse {
    list_lock_skins_in(
        &qylock_themes_dir(),
        &read_lock_pref(&qylock_theme_pref()),
        &lock_receipts_dir(),
    )
}

pub fn list_lock_skins_in(dir: &Path, active: &str, receipts_dir: &Path) -> LockResponse {
    let (mut slugs, scan_err) = match scan_lock_slugs(dir) {
        Ok(slugs) => (slugs, None),
        Err(err) => (Vec::new(), Some(err)),
    };
    let mut seen: std::collections::HashSet<String> = slugs.iter().cloned().collect();
    for slug in receipt_lock_slugs(dir, receipts_dir) {
        if seen.insert(slug.clone()) {
            slugs.push(slug);
        }
    }
    let mut skins: Vec<LockSkin> = slugs
        .iter()
        .map(|slug| {
            let mut skin = lock_skin_for(dir, slug);
            skin.active = slug == active;
            skin
        })
        .collect();
    skins.sort_by(|a, b| a.theme.cmp(&b.theme).then_with(|| a.name.cmp(&b.name)));
    LockResponse {
        active: active.to_string(),
        skins,
        error: scan_err.unwrap_or_default(),
    }
}

pub fn scan_lock_slugs(dir: &Path) -> Result<Vec<String>, String> {
    let tops = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.to_string()),
    };
    let mut slugs = Vec::new();
    for top in tops {
        let top = top.map_err(|err| err.to_string())?;
        let top_path = top.path();
        if !top_path.is_dir() {
            continue;
        }
        if file_exists(&top_path.join("Main.qml")) {
            slugs.push(top.file_name().to_string_lossy().into_owned());
            continue;
        }
        if let Ok(subs) = std::fs::read_dir(&top_path) {
            for sub in subs.flatten() {
                let sub_path = sub.path();
                if sub_path.is_dir() && file_exists(&sub_path.join("Main.qml")) {
                    slugs.push(format!(
                        "{}/{}",
                        top.file_name().to_string_lossy(),
                        sub.file_name().to_string_lossy()
                    ));
                }
            }
        }
    }
    Ok(slugs)
}

fn receipt_lock_slugs(dir: &Path, receipts_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(receipts_dir) else {
        return Vec::new();
    };
    let mut slugs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".json") {
            continue;
        }
        let slug = receipt_lock_slug(&path);
        if !slug.is_empty() && file_exists(&dir.join(&slug).join("Main.qml")) {
            slugs.push(slug);
        }
    }
    slugs
}

pub fn receipt_lock_slug(receipt_path: &Path) -> String {
    let Ok(body) = std::fs::read(receipt_path) else {
        return String::new();
    };
    #[derive(serde::Deserialize)]
    struct Receipt {
        #[serde(default)]
        destination: String,
        #[serde(default)]
        files: Vec<FileDest>,
    }
    #[derive(serde::Deserialize)]
    struct FileDest {
        #[serde(default)]
        destination: String,
    }
    let Ok(receipt) = serde_json::from_slice::<Receipt>(&body) else {
        return String::new();
    };
    const PREFIX: &str = "qylock/themes/";
    let Some(base) = receipt.destination.strip_prefix(PREFIX) else {
        return String::new();
    };
    if base.is_empty() {
        return String::new();
    }
    for file in &receipt.files {
        let dest = file.destination.replace('\\', "/");
        if dest == "Main.qml" {
            return base.to_string();
        }
        if let Some(sub) = dest.strip_suffix("/Main.qml") {
            return format!("{base}/{sub}");
        }
    }
    base.to_string()
}

fn lock_skin_for(dir: &Path, slug: &str) -> LockSkin {
    let mut skin = lock_skin_meta(dir, slug);
    skin.installed = true;
    for rel in [Path::new("preview.gif"), Path::new("assets/preview.gif")] {
        let candidate = dir.join(slug).join(rel);
        if file_exists(&candidate) {
            skin.preview = format!("file://{}", candidate.display());
            break;
        }
    }
    skin
}

fn blank_skin(slug: &str) -> LockSkin {
    LockSkin {
        slug: slug.to_string(),
        name: String::new(),
        theme: String::new(),
        summary: String::new(),
        blurb: String::new(),
        tags: None,
        preview: String::new(),
        installed: false,
        active: false,
        size_kb: 0,
    }
}

fn lock_skin_meta(dir: &Path, slug: &str) -> LockSkin {
    if let Some(c) = curated(slug) {
        let mut skin = blank_skin(slug);
        skin.name = c.name.to_string();
        skin.theme = c.theme.to_string();
        skin.summary = c.summary.to_string();
        skin.blurb = c.blurb.to_string();
        skin.tags = Some(c.tags.iter().map(|t| t.to_string()).collect());
        return skin;
    }
    let mut skin = blank_skin(slug);
    skin.name = lock_skin_name(slug);
    skin.tags = lock_skin_tags(slug);
    if let Some(tags) = &skin.tags {
        if let Some(first) = tags.first() {
            skin.theme = first.clone();
        }
    }
    skin.summary = lock_desktop_description(&dir.join(slug).join("metadata.desktop"));
    skin
}

fn lock_skin_name(slug: &str) -> String {
    let leaf = slug.rsplit('/').next().unwrap_or(slug);
    let words: Vec<String> = leaf
        .split(|ch: char| ch == '-' || ch == '_' || ch.is_whitespace())
        .filter(|word| !word.is_empty())
        .map(title_word)
        .collect();
    words.join(" ")
}

fn lock_skin_tags(slug: &str) -> Option<Vec<String>> {
    if slug.starts_with("clockwork") {
        Some(vec!["Clockwork".to_string()])
    } else if slug.starts_with("pixel-") {
        Some(vec!["Pixel".to_string()])
    } else if slug.starts_with("R1999") {
        Some(vec!["Reverse 1999".to_string()])
    } else {
        None
    }
}

fn title_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn lock_desktop_description(path: &Path) -> String {
    let Ok(body) = std::fs::read_to_string(path) else {
        return String::new();
    };
    for line in body.lines() {
        if let Some(value) = line.trim().strip_prefix("Description=") {
            return value.trim().to_string();
        }
    }
    String::new()
}

/// Printed before the admin prompt opens: the Hub stops timing the
/// switch and waits for the person.
pub const LOCK_ADMIN_PROMPT: &str = "admin-prompt";

pub fn set_lock_skin(slug: &str, out: &mut dyn Write) -> Result<(), String> {
    set_lock_skin_with(slug, out, &|s, c| escalate_greeter(s, c))
}

/// Changes the sign-in screen first, because that is the half that needs
/// the admin password. The lock screen's own preference is written only
/// after it took, so a cancelled or refused prompt leaves both screens
/// on the design they had.
pub fn set_lock_skin_with<F>(slug: &str, out: &mut dyn Write, escalate: &F) -> Result<(), String>
where
    F: Fn(&str, bool) -> Result<(), String>,
{
    let dir = qylock_themes_dir();
    if !file_exists(&dir.join(slug).join("Main.qml")) {
        return Err(format!("unknown lock skin: {slug}"));
    }
    out.write_all(format!("{LOCK_ADMIN_PROMPT}\n").as_bytes())
        .map_err(|err| err.to_string())?;
    out.flush().map_err(|err| err.to_string())?;
    escalate(slug, clock_format_24h())?;
    set_lock_skin_in(&dir, &qylock_theme_pref(), slug).map_err(|err| {
        format!(
            "the sign-in screen now uses {}, but the lock screen could not be changed: {err}",
            lock_skin_meta(&dir, slug).name
        )
    })
}

pub fn set_lock_skin_in(dir: &Path, pref: &Path, slug: &str) -> Result<(), String> {
    if !file_exists(&dir.join(slug).join("Main.qml")) {
        return Err(format!("unknown lock skin: {slug}"));
    }
    if let Some(parent) = pref.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    atomic_write_bytes(pref, format!("{slug}\n").as_bytes(), 0o644)
}

const GREETER_THEME: &str = "redku";

fn greeter_theme_installer() -> String {
    match std::env::var("REDKU_GREETER_THEME_INSTALLER") {
        Ok(value) if !value.is_empty() => value,
        _ => "/usr/share/redku/lockscreen/qylock/sddm-host/install-greeter-theme".to_string(),
    }
}

fn sddm_themes_dir() -> PathBuf {
    match std::env::var("REDKU_SDDM_THEMES_DIR") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("/usr/share/sddm/themes"),
    }
}

fn sddm_conf_path() -> PathBuf {
    match std::env::var("REDKU_SDDM_CONF") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("/etc/sddm.conf.d/99-redku.conf"),
    }
}

fn valid_slug(slug: &str) -> Result<(), String> {
    if slug.is_empty() || slug.starts_with('/') || slug.contains("..") {
        return Err(format!("invalid skin slug {slug:?}"));
    }
    Ok(())
}

/// The pkexec child's pid while it runs, so a stop signal to this
/// process goes on to it and an open prompt closes with the Hub's own
/// cancel instead of installing later (Go's `runForwardingStop`).
static ESCALATE_CHILD_PID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

extern "C" fn forward_stop(sig: i32) {
    let pid = ESCALATE_CHILD_PID.load(std::sync::atomic::Ordering::Relaxed);
    if pid > 0 {
        unsafe {
            kill(pid, sig);
        }
    }
}

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn signal(signum: i32, handler: usize) -> usize;
}

fn last_line(text: &str) -> String {
    let line = text.trim().rsplit('\n').next().unwrap_or_default();
    line.trim()
        .strip_prefix("redku-hub: ")
        .unwrap_or(line.trim())
        .to_string()
}

fn escalate_greeter(slug: &str, clock24h: bool) -> Result<(), String> {
    let self_exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let mut cmd = std::process::Command::new("pkexec");
    cmd.arg(&self_exe)
        .args(["lock", "apply-greeter", slug])
        .arg(if clock24h { "true" } else { "false" })
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(
                "pkexec is not installed, so the admin password cannot be asked".to_string(),
            );
        }
        Err(err) => return Err(format!("the sign-in screen could not be installed: {err}")),
    };
    let pid = child.id() as i32;
    ESCALATE_CHILD_PID.store(pid, std::sync::atomic::Ordering::Relaxed);
    // SIGTERM=15, SIGINT=2, SIGHUP=1 on Linux.
    for sig in [1, 2, 15] {
        unsafe {
            signal(sig, forward_stop as *const () as usize);
        }
    }
    fn drain<R: std::io::Read + Send + 'static>(reader: R) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut reader = reader;
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        })
    }
    let stdout_thread = child.stdout.take().map(drain);
    let stderr_thread = child.stderr.take().map(drain);
    let status = child.wait();
    ESCALATE_CHILD_PID.store(0, std::sync::atomic::Ordering::Relaxed);
    // Restore default dispositions (handler address 0 = SIG_DFL).
    for sig in [1, 2, 15] {
        unsafe {
            signal(sig, 0);
        }
    }
    let mut captured = Vec::new();
    if let Some(thread) = stdout_thread {
        if let Ok(bytes) = thread.join() {
            captured.extend(bytes);
        }
    }
    if let Some(thread) = stderr_thread {
        if let Ok(bytes) = thread.join() {
            captured.extend(bytes);
        }
    }
    let status = match status {
        Ok(status) => status,
        Err(err) => return Err(format!("the sign-in screen could not be installed: {err}")),
    };
    if status.success() {
        return Ok(());
    }
    match status.code() {
        Some(126) => {
            return Err("the admin prompt was cancelled".to_string());
        }
        Some(127) => {
            return Err(
                "the admin password was not accepted, or no admin prompt could be shown"
                    .to_string(),
            );
        }
        _ => {}
    }
    let text = String::from_utf8_lossy(&captured);
    let message = last_line(&text);
    if !message.is_empty() {
        return Err(format!(
            "the sign-in screen could not be installed: {message}"
        ));
    }
    Err(format!(
        "the sign-in screen could not be installed: {status}"
    ))
}

fn parse_bool_go(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

fn invoking_user_themes() -> PathBuf {
    let mut uid = std::env::var("PKEXEC_UID").unwrap_or_default();
    if uid.is_empty() {
        uid = std::env::var("SUDO_UID").unwrap_or_default();
    }
    if !uid.is_empty() {
        if let Some(home) = passwd_home(&uid) {
            return Path::new(&home).join(".local/share/qylock/themes");
        }
    }
    qylock_themes_dir()
}

fn passwd_home(uid: &str) -> Option<String> {
    let body = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in body.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 6 && fields[2] == uid {
            return Some(fields[5].to_string());
        }
    }
    None
}

pub fn apply_greeter(slug: &str, clock24h: bool) -> Result<(), String> {
    let src = match std::env::var("REDKU_QYLOCK_THEMES") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => invoking_user_themes(),
    };
    install_greeter(&src, &sddm_themes_dir(), &sddm_conf_path(), slug, clock24h)
}

pub fn install_greeter(
    src_themes: &Path,
    themes_dir: &Path,
    conf_path: &Path,
    slug: &str,
    clock24h: bool,
) -> Result<(), String> {
    valid_slug(slug)?;
    let src = src_themes.join(slug);
    if !file_exists(&src.join("Main.qml")) {
        return Err(format!("not an installed skin: {slug}"));
    }
    let dst = themes_dir.join(GREETER_THEME);
    std::fs::create_dir_all(themes_dir).map_err(|err| err.to_string())?;
    let output = std::process::Command::new(greeter_theme_installer())
        .arg(&src)
        .arg(&dst)
        .arg(if clock24h { "true" } else { "false" })
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "install greeter theme: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        ));
    }
    if let Some(parent) = conf_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    atomic_write_bytes(conf_path, b"[Theme]\nCurrent=redku\n", 0o644)
}

pub fn run_lock(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("lock needs list|set|apply-greeter".to_string());
    }
    match args[0].as_str() {
        "list" => crate::rice::print_json(out, &serde_json::to_value(list_lock_skins()).unwrap()),
        "set" => {
            if args.len() < 2 {
                return Err("lock set needs a slug".to_string());
            }
            set_lock_skin(&args[1], out)
        }
        "apply-greeter" => {
            if args.len() < 3 {
                return Err("lock apply-greeter needs a slug and true or false".to_string());
            }
            let Some(clock24h) = parse_bool_go(&args[2]) else {
                return Err(format!("invalid clock format {:?}", args[2]));
            };
            apply_greeter(&args[1], clock24h)
        }
        _ => Err("lock needs list|set|apply-greeter".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_skin(dir: &Path, slug: &str, with_preview: bool) -> PathBuf {
        let skin = dir.join(slug);
        std::fs::create_dir_all(&skin).unwrap();
        std::fs::write(skin.join("Main.qml"), b"Rectangle{}").unwrap();
        if with_preview {
            std::fs::write(skin.join("preview.gif"), b"GIF89a").unwrap();
        }
        skin
    }

    fn find<'a>(skins: &'a [LockSkin], slug: &str) -> Option<&'a LockSkin> {
        skins.iter().find(|skin| skin.slug == slug)
    }

    #[test]
    fn list_curated_skins() {
        let dir = crate::test_support::TempDir::new("lock-list");
        mk_skin(dir.path(), "clockwork/orbital", true);
        mk_skin(dir.path(), "clockwork/tape", false);
        std::fs::create_dir_all(dir.path().join("clockwork/notes")).unwrap();
        let resp = list_lock_skins_in(dir.path(), "clockwork/tape", Path::new(""));
        assert_eq!(resp.active, "clockwork/tape");
        assert_eq!(resp.skins.len(), 2, "{resp:?}");
        let orb = find(&resp.skins, "clockwork/orbital").unwrap();
        assert_eq!(orb.name, "Orbital");
        assert_eq!(orb.theme, "Clockwork");
        assert!(!orb.preview.is_empty());
        assert!(!orb.active);
        let tape = find(&resp.skins, "clockwork/tape").unwrap();
        assert_eq!(tape.preview, "");
        assert!(tape.active);
    }

    #[test]
    fn list_derives_uncurated() {
        let dir = crate::test_support::TempDir::new("lock-uncurated");
        mk_skin(dir.path(), "nier-automata", false);
        std::fs::write(
            dir.path().join("nier-automata/metadata.desktop"),
            "[SddmGreeterTheme]\nName=nier\nDescription=A lonely android keeps the time\n",
        )
        .unwrap();
        let resp = list_lock_skins_in(dir.path(), "", Path::new(""));
        let skin = find(&resp.skins, "nier-automata").unwrap();
        assert_eq!(skin.name, "Nier Automata");
        assert_eq!(skin.summary, "A lonely android keeps the time");
    }

    #[test]
    fn set_skin_in_validates() {
        let dir = crate::test_support::TempDir::new("lock-set");
        let prefs = crate::test_support::TempDir::new("lock-pref");
        mk_skin(dir.path(), "clockwork/orbital", false);
        let pref = prefs.path().join("qylock/theme");
        set_lock_skin_in(dir.path(), &pref, "clockwork/orbital").unwrap();
        assert_eq!(read_lock_pref(&pref), "clockwork/orbital");
        assert!(set_lock_skin_in(dir.path(), &pref, "ghost/none").is_err());
        assert_eq!(read_lock_pref(&pref), "clockwork/orbital");
    }

    #[test]
    fn valid_slug_cases() {
        for ok in ["clockwork/orbital", "material-you", "pixel-coffee"] {
            assert!(valid_slug(ok).is_ok(), "{ok}");
        }
        for bad in ["", "/etc/passwd", "../../etc", "a/../b"] {
            assert!(valid_slug(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn scan_follows_symlinked_theme_dirs() {
        let dir = crate::test_support::TempDir::new("lock-scan");
        let store = crate::test_support::TempDir::new("lock-store");
        let moon = store.path().join("moon");
        std::fs::create_dir_all(&moon).unwrap();
        std::fs::write(moon.join("Main.qml"), b"Rectangle{}").unwrap();
        std::os::unix::fs::symlink(&moon, dir.path().join("moon")).unwrap();
        std::fs::create_dir_all(dir.path().join("clockwork")).unwrap();
        let tape = store.path().join("tape");
        std::fs::create_dir_all(&tape).unwrap();
        std::fs::write(tape.join("Main.qml"), b"Rectangle{}").unwrap();
        std::os::unix::fs::symlink(&tape, dir.path().join("clockwork/tape")).unwrap();
        let slugs = scan_lock_slugs(dir.path()).unwrap();
        assert!(slugs.iter().any(|s| s == "moon"), "{slugs:?}");
        assert!(slugs.iter().any(|s| s == "clockwork/tape"), "{slugs:?}");
        assert!(scan_lock_slugs(&dir.path().join("absent"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn list_reports_unreadable_dir() {
        if euid() == 0 {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_support::TempDir::new("lock-unreadable");
        let themes = dir.path().join("themes");
        std::fs::create_dir_all(&themes).unwrap();
        std::fs::set_permissions(&themes, std::fs::Permissions::from_mode(0o000)).unwrap();
        let resp = list_lock_skins_in(&themes, "", Path::new(""));
        std::fs::set_permissions(&themes, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!resp.error.is_empty(), "{resp:?}");
        assert!(resp.skins.is_empty());
    }

    fn euid() -> u32 {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Uid:") {
                    if let Some(first) = rest.split_whitespace().next() {
                        return first.parse().unwrap_or(1);
                    }
                }
            }
        }
        1
    }

    fn write_receipt(dir: &Path, id: &str, destination: &str, file_dest: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let files = format!(r#"{{"source":{file_dest:?},"destination":{file_dest:?}}}"#);
        let body = format!(
            r#"{{"category":"lockscreens","id":{id:?},"version":"1.0.0","destination":{destination:?},"files":[{files}]}}"#
        );
        std::fs::write(dir.join(format!("{id}.json")), body).unwrap();
    }

    #[test]
    fn receipts_union_dedupe_and_skip_missing() {
        let dir = crate::test_support::TempDir::new("lock-receipts");
        let receipts = crate::test_support::TempDir::new("lock-receipt-files");
        mk_skin(dir.path(), "pack/inner/deep", false);
        write_receipt(
            receipts.path(),
            "pack",
            "qylock/themes/pack",
            "inner/deep/Main.qml",
        );
        assert!(find(
            &list_lock_skins_in(dir.path(), "", Path::new("")).skins,
            "pack/inner/deep"
        )
        .is_none());
        let resp = list_lock_skins_in(dir.path(), "", receipts.path());
        assert!(find(&resp.skins, "pack/inner/deep").is_some(), "{resp:?}");

        let dir2 = crate::test_support::TempDir::new("lock-receipts2");
        mk_skin(dir2.path(), "clockwork-tape", false);
        write_receipt(
            receipts.path(),
            "clockwork-tape",
            "qylock/themes/clockwork-tape",
            "Main.qml",
        );
        write_receipt(receipts.path(), "ghost", "qylock/themes/ghost", "Main.qml");
        let resp = list_lock_skins_in(dir2.path(), "", receipts.path());
        let listed: Vec<&str> = resp.skins.iter().map(|s| s.slug.as_str()).collect();
        assert!(listed.contains(&"clockwork-tape"), "{resp:?}");
        assert!(!listed.contains(&"ghost"), "{resp:?}");
        assert_eq!(listed.iter().filter(|s| **s == "clockwork-tape").count(), 1);
    }

    #[test]
    fn receipt_slug_cases() {
        let receipts = crate::test_support::TempDir::new("lock-receipt-slug");
        for (id, destination, main_dest, want) in [
            (
                "tape",
                "qylock/themes/clockwork-tape",
                "Main.qml",
                "clockwork-tape",
            ),
            (
                "wrapped",
                "qylock/themes/wrapped",
                "content/Main.qml",
                "wrapped/content",
            ),
            ("foreign", "redku/rices/foo", "Main.qml", ""),
        ] {
            write_receipt(receipts.path(), id, destination, main_dest);
            assert_eq!(
                receipt_lock_slug(&receipts.path().join(format!("{id}.json"))),
                want,
                "{id}"
            );
        }
    }

    fn greeter_installer() -> Option<PathBuf> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ryoku/lockscreen/qylock/sddm-host/install-greeter-theme");
        if path.exists() {
            Some(path)
        } else {
            None
        }
    }

    #[test]
    fn install_greeter_installs_and_validates() {
        let Some(installer) = greeter_installer() else {
            return;
        };
        let _lock = crate::test_support::env_lock();
        let saved = std::env::var_os("REDKU_GREETER_THEME_INSTALLER");
        std::env::set_var("REDKU_GREETER_THEME_INSTALLER", &installer);
        let src = crate::test_support::TempDir::new("lock-greeter-src");
        let themes = crate::test_support::TempDir::new("lock-greeter-themes");
        let conf_d = crate::test_support::TempDir::new("lock-greeter-conf");
        let conf = conf_d.path().join("sddm.conf.d/99-redku.conf");
        mk_skin(src.path(), "material-you", false);
        install_greeter(src.path(), themes.path(), &conf, "material-you", false).unwrap();
        assert!(file_exists(&themes.path().join("redku/Main.qml")));
        assert!(file_exists(&themes.path().join("redku/theme/Main.qml")));
        let theme_conf = std::fs::read_to_string(themes.path().join("redku/theme.conf")).unwrap();
        assert!(theme_conf.contains("clock24h=false"), "{theme_conf}");
        let conf_body = std::fs::read_to_string(&conf).unwrap();
        assert!(conf_body.contains("Current=redku"), "{conf_body}");

        mk_skin(src.path(), "clockwork/orbital", false);
        install_greeter(src.path(), themes.path(), &conf, "clockwork/orbital", true).unwrap();
        let theme_conf = std::fs::read_to_string(themes.path().join("redku/theme.conf")).unwrap();
        assert!(theme_conf.contains("clock24h=true"), "{theme_conf}");
        assert!(install_greeter(src.path(), themes.path(), &conf, "ghost/none", false).is_err());

        // World-readable even when the source skin is owner-only.
        use std::os::unix::fs::PermissionsExt;
        mk_skin(src.path(), "video/tape", false);
        let skin = src.path().join("video/tape");
        std::fs::set_permissions(
            skin.join("Main.qml"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::set_permissions(&skin, std::fs::Permissions::from_mode(0o700)).unwrap();
        install_greeter(src.path(), themes.path(), &conf, "video/tape", false).unwrap();
        let dir_mode = std::fs::metadata(themes.path().join("redku"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o005, 0o005, "greeter dir mode {dir_mode:o}");
        let file_mode = std::fs::metadata(themes.path().join("redku/Main.qml"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(file_mode & 0o004, 0, "Main.qml mode {file_mode:o}");

        match saved {
            Some(value) => std::env::set_var("REDKU_GREETER_THEME_INSTALLER", value),
            None => std::env::remove_var("REDKU_GREETER_THEME_INSTALLER"),
        }
    }

    #[test]
    fn set_prints_admin_prompt_and_writes_pref_only_after_escalation() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("lock-set-marker");
        let data = root.path().join("data");
        let config = root.path().join("config");
        let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
            ("HOME", std::env::var_os("HOME")),
            ("XDG_DATA_HOME", std::env::var_os("XDG_DATA_HOME")),
            ("XDG_CONFIG_HOME", std::env::var_os("XDG_CONFIG_HOME")),
        ]
        .to_vec();
        std::env::set_var("HOME", root.path());
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("XDG_CONFIG_HOME", &config);
        let themes = data.join("qylock/themes");
        mk_skin(&themes, "clockwork/orbital", false);
        // A refused prompt leaves the preference untouched: both screens
        // stay on the design they had.
        let mut out: Vec<u8> = Vec::new();
        let err = set_lock_skin_with("clockwork/orbital", &mut out, &|_, _| {
            Err("the admin prompt was cancelled".to_string())
        })
        .unwrap_err();
        assert_eq!(String::from_utf8(out).unwrap(), "admin-prompt\n");
        assert_eq!(err, "the admin prompt was cancelled");
        assert_eq!(read_lock_pref(&qylock_theme_pref()), "");
        // Once the password took, the preference is written.
        let mut out: Vec<u8> = Vec::new();
        set_lock_skin_with("clockwork/orbital", &mut out, &|_, _| Ok(())).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "admin-prompt\n");
        assert_eq!(read_lock_pref(&qylock_theme_pref()), "clockwork/orbital");
        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}
