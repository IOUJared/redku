//! Notification server (`org.freedesktop.Notifications`): the daemon
//! owns the well-known name whenever the GPUI shell-ui runs (or
//! `REDKU_NOTIFICATIONS_DAEMON=1` forces it); without either, the
//! Quickshell shell's NotificationServer keeps owning the name. If
//! another server (dunst) already holds it, ownership retries in
//! the background. Tracks notifications in
//! memory, streams `{notifications:[...]}` frames (newest first) on
//! the `notifications` topic, and serves close/invoke intents from
//! the socket calls `notifications.close|clear|invoke|state`.
//! Port of the QS Notifs.qml model: live records drive popups and are
//! capped at 100 non-transient entries (oldest released); replaces_id
//! updates in place, transient entries leave on close/expire only.
//! Separately, every notification is appended to a persisted history
//! store (cache_dir/history.json, atomically rewritten on each change)
//! so the tray panel can list it after popups close and across daemon
//! restarts. Loaded history is published only in the frame's `history`
//! key, never as live `notifications`, so restarts never re-pop popups.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{interface, Connection};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const NOTIF_NAME: &str = "org.freedesktop.Notifications";
pub const NOTIF_PATH: &str = "/org/freedesktop/Notifications";
pub const NOTIF_IFACE: &str = "org.freedesktop.Notifications";
pub const HISTORY_LIMIT: usize = 100;
/// Temporary gate until the GPUI popups land and fold this into the
/// shell-ui enabled check (see lifecycle::shell_ui_enabled).
pub const NOTIFICATIONS_DAEMON_ENV: &str = "REDKU_NOTIFICATIONS_DAEMON";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifAction {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifRecord {
    pub id: u32,
    #[serde(rename = "appName")]
    pub app_name: String,
    #[serde(rename = "appIcon")]
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<NotifAction>,
    pub urgency: u8,
    #[serde(default)]
    pub category: String,
    #[serde(rename = "desktopEntry", default)]
    pub desktop_entry: String,
    #[serde(rename = "expireTimeout")]
    pub expire_timeout: i32,
    pub transient: bool,
    #[serde(
        rename = "imagePath",
        skip_serializing_if = "String::is_empty",
        default
    )]
    pub image_path: String,
    #[serde(
        rename = "soundName",
        skip_serializing_if = "String::is_empty",
        default
    )]
    pub sound_name: String,
    #[serde(rename = "suppressSound", skip_serializing_if = "is_false", default)]
    pub suppress_sound: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub value: Option<i32>,
    #[serde(rename = "arrivalMs")]
    pub arrival_ms: u64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn hint_bool(hints: &HashMap<String, OwnedValue>, key: &str, default: bool) -> bool {
    match hints.get(key).map(|v| &**v) {
        Some(Value::Bool(v)) => *v,
        _ => default,
    }
}

fn hint_str(hints: &HashMap<String, OwnedValue>, key: &str) -> String {
    match hints.get(key).map(|v| &**v) {
        Some(Value::Str(v)) => v.to_string(),
        _ => String::new(),
    }
}

fn hint_i32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    match hints.get(key).map(|v| &**v) {
        Some(Value::I32(v)) => Some(*v),
        Some(Value::U32(v)) => i32::try_from(*v).ok(),
        _ => None,
    }
}

fn hint_u8(hints: &HashMap<String, OwnedValue>, key: &str, default: u8) -> u8 {
    match hints.get(key).map(|v| &**v) {
        Some(Value::U8(v)) => *v,
        _ => default,
    }
}

fn parse_actions(raw: &[String]) -> Vec<NotifAction> {
    raw.chunks(2)
        .filter_map(|pair| {
            pair.first().map(|key| NotifAction {
                key: key.clone(),
                label: pair.get(1).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

/// Upper bound for an image copied into history ownership (and for decoded
/// image-data payloads). Larger attachments keep their original path instead
/// of duplicating unbounded data into the cache.
const HISTORY_IMAGE_LIMIT: u64 = 32 * 1024 * 1024;
/// Highest id accepted from or written to the persisted cache. u32::MAX is
/// reserved so id allocation always has a representable successor.
const MAX_HISTORY_ID: u32 = u32::MAX - 1;
/// JavaScript/QML can only represent integers exactly up to 2^53-1; reject
/// larger timestamps so both writers agree on what a valid cache is.
const MAX_SAFE_TIMESTAMP_MS: u64 = 9_007_199_254_740_991;

/// Decodes the `image-data` hint ((iiibiiay)) to PNG bytes via the tray's
/// stored-block encoder. Only 8-bit RGB/RGBA payloads within a bounded size
/// decode; anything else leaves the notification imageless.
fn decode_image_data(value: &OwnedValue) -> Option<Vec<u8>> {
    let Value::Structure(data) = &**value else {
        return None;
    };
    let fields = data.fields();
    if fields.len() != 7 {
        return None;
    }
    let int_at = |index: usize| -> Option<i32> {
        match fields.get(index) {
            Some(Value::I32(v)) => Some(*v),
            _ => None,
        }
    };
    let width = int_at(0)?;
    let height = int_at(1)?;
    let rowstride = int_at(2)?;
    let bits = int_at(4)?;
    let channels = int_at(5)?;
    if bits != 8 || !(channels == 3 || channels == 4) || width <= 0 || height <= 0 {
        return None;
    }
    let width_u = u32::try_from(width).ok()? as usize;
    let height_u = u32::try_from(height).ok()? as usize;
    let row_bytes = width_u.checked_mul(channels as usize)?;
    let rowstride_u = usize::try_from(rowstride).ok()?;
    if rowstride_u < row_bytes {
        return None;
    }
    let rgba_len = width_u.checked_mul(height_u)?.checked_mul(4)?;
    if rgba_len as u64 > HISTORY_IMAGE_LIMIT {
        return None;
    }
    let needed_bytes = (height_u - 1)
        .checked_mul(rowstride_u)?
        .checked_add(row_bytes)?;
    let Value::Array(bytes) = &fields[6] else {
        return None;
    };
    if bytes.len() < needed_bytes {
        return None;
    }
    let mut rgba: Vec<u8> = Vec::with_capacity(rgba_len);
    let mut index = 0usize;
    let read_byte = |index: &mut usize| -> Option<u8> {
        let value = bytes.get(*index).ok()?;
        *index += 1;
        match value {
            Some(Value::U8(v)) => Some(v),
            _ => None,
        }
    };
    for _row in 0..height_u {
        let row_start = rgba.len();
        for _col in 0..width_u {
            let (Some(r), Some(g), Some(b)) = (
                read_byte(&mut index),
                read_byte(&mut index),
                read_byte(&mut index),
            ) else {
                return None;
            };
            let alpha = if channels == 4 {
                read_byte(&mut index)?
            } else {
                255
            };
            rgba.extend_from_slice(&[r, g, b, alpha]);
        }
        let row_len = rgba.len() - row_start;
        if rowstride_u > row_len {
            let pad = rowstride_u - row_len;
            index = index.checked_add(pad)?;
            if index > bytes.len() {
                return None;
            }
        }
    }
    let png = crate::dbus_services::tray::rgba_to_png(&rgba, width, height)?;
    if png.len() as u64 > HISTORY_IMAGE_LIMIT {
        return None;
    }
    Some(png)
}

/// Creates a directory and restricts it to the owner (0700). Notification
/// history holds private message text, so the cache tree must not be
/// readable by other local users even when the process umask is permissive.
fn private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Writes a file with owner-only permissions (0600), applying the mode even
/// when the destination already existed with broader permissions, and syncs
/// the contents so a crash cannot leave a renamed empty/partial file.
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::fs::PermissionsExt;
        options.mode(0o600);
        let mut file = options.open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }
}

/// Writes a complete private file beside its destination and renames it into
/// place, so a crash or failed write can never truncate or corrupt an existing
/// history file or image that a previous entry still references.
fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "path has no parent")
    })?;
    private_dir(parent)?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad file name"))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp-{}-{seq}", std::process::id()));
    write_private_file(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    #[cfg(unix)]
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn notifications_cache_dir() -> PathBuf {
    let base = match std::env::var("XDG_CACHE_HOME") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"),
    };
    base.join("redku").join("notifications")
}

const HISTORY_FILE: &str = "history.json";
/// History owns a private copy of each notification image so a popup close
/// removing its live file cannot leave history pointing at a dead path.
const HISTORY_IMAGES_DIR: &str = "history-images";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedHistory {
    version: u32,
    #[serde(rename = "nextId")]
    next_id: u32,
    entries: Vec<NotifRecord>,
}

fn history_version() -> u32 {
    1
}

impl Default for PersistedHistory {
    fn default() -> Self {
        PersistedHistory {
            version: history_version(),
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

fn history_path(cache_dir: &std::path::Path) -> PathBuf {
    cache_dir.join(HISTORY_FILE)
}

fn sort_history(entries: &mut [NotifRecord]) {
    entries.sort_by(|a, b| {
        b.arrival_ms
            .cmp(&a.arrival_ms)
            .then_with(|| b.id.cmp(&a.id))
    });
}

fn load_history(cache_dir: &std::path::Path) -> PersistedHistory {
    let path = history_path(cache_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "redku-shell: notification history cache {}: {err}",
                    path.display()
                );
            }
            return PersistedHistory::default();
        }
    };
    match serde_json::from_str::<PersistedHistory>(&text) {
        Ok(mut data) => {
            if data.version != history_version() {
                eprintln!(
                    "redku-shell: notification history cache: unsupported version {}; ignoring",
                    data.version
                );
                return PersistedHistory::default();
            }
            if data.next_id == 0 || data.next_id == u32::MAX {
                eprintln!("redku-shell: notification history cache: invalid next id; ignoring");
                return PersistedHistory::default();
            }
            let mut seen = std::collections::HashSet::new();
            if !data.entries.iter().all(|r| {
                r.id > 0
                    && r.id <= MAX_HISTORY_ID
                    && r.arrival_ms <= MAX_SAFE_TIMESTAMP_MS
                    && seen.insert(r.id)
            }) {
                eprintln!("redku-shell: notification history cache: invalid entry ids; ignoring");
                return PersistedHistory::default();
            }
            sort_history(&mut data.entries);
            data.entries.truncate(HISTORY_LIMIT);
            let max_id = data.entries.iter().map(|r| r.id).max().unwrap_or(0);
            let next_after_max = if max_id < MAX_HISTORY_ID {
                max_id + 1
            } else {
                1
            };
            data.next_id = data.next_id.max(next_after_max).max(1);
            data
        }
        Err(err) => {
            eprintln!("redku-shell: notification history cache unreadable ({err}); starting empty");
            PersistedHistory::default()
        }
    }
}

fn write_history(
    cache_dir: &std::path::Path,
    entries: &[NotifRecord],
    next_id: u32,
) -> std::io::Result<()> {
    let data = PersistedHistory {
        version: history_version(),
        next_id: next_id.clamp(1, MAX_HISTORY_ID),
        entries: entries.to_vec(),
    };
    let json = serde_json::to_vec(&data)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    write_private_file_atomic(&history_path(cache_dir), &json)
}

fn history_images_dir(cache_dir: &Path) -> PathBuf {
    cache_dir.join(HISTORY_IMAGES_DIR)
}

fn same_content(a: &NotifRecord, b: &NotifRecord) -> bool {
    a.app_name == b.app_name && a.summary == b.summary && a.body == b.body
}

/// Deletes a history-owned image copy; never touches sender-supplied paths.
/// Only direct `notif-*` children of `history-images` qualify, so a sender
/// path such as `history-images/../other` cannot redirect a delete.
fn remove_history_image(cache_dir: &Path, image_path: &str) {
    if image_path.is_empty() {
        return;
    }
    let path = Path::new(image_path);
    let dir = history_images_dir(cache_dir);
    let is_owned = path.parent() == Some(dir.as_path())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("notif-"));
    if is_owned {
        let _ = std::fs::remove_file(path);
    }
}

/// True for the decoded `image-data` file the daemon generates in the cache
/// root (`notif-<id>.png`). Kept deliberately narrow so arbitrary user files
/// next to the cache can never be pruned.
fn is_generated_live_image_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("notif-") else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".png") else {
        return false;
    };
    !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit())
}

fn remove_generated_live_image(cache_dir: &Path, image_path: &str) {
    if image_path.is_empty() {
        return;
    }
    let path = Path::new(image_path);
    let generated = path.parent() == Some(cache_dir)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(is_generated_live_image_name);
    if generated {
        let _ = std::fs::remove_file(path);
    }
}

/// Removes a path this module owns (history copy or generated live image).
fn remove_owned_image(cache_dir: &Path, image_path: &str) {
    remove_history_image(cache_dir, image_path);
    remove_generated_live_image(cache_dir, image_path);
}

/// Deletes cache-root generated live images that no retained history or live
/// record references. Runs at startup (live records are empty) and on clear
/// so evicted/abandoned `image-data` PNGs cannot accumulate on disk.
fn prune_generated_live_images(cache_dir: &Path, history: &[NotifRecord], live: &[NotifRecord]) {
    let keep: std::collections::HashSet<PathBuf> = history
        .iter()
        .chain(live.iter())
        .filter(|record| !record.image_path.is_empty())
        .map(|record| PathBuf::from(&record.image_path))
        .collect();
    let Ok(items) = std::fs::read_dir(cache_dir) else {
        return;
    };
    for item in items.flatten() {
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if is_generated_live_image_name(name) && !keep.contains(&item.path()) {
            let _ = std::fs::remove_file(item.path());
        }
    }
}

fn remove_history_image_for_id(cache_dir: &Path, id: u32) {
    let dir = history_images_dir(cache_dir);
    let prefix = format!("notif-{id}.");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn remove_all_history_images(cache_dir: &Path) {
    let _ = std::fs::remove_dir_all(history_images_dir(cache_dir));
}

fn decode_percent(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolves a notification image reference (plain path or file:// URL) to an
/// absolute local path; the opened descriptor is validated in
/// `read_bounded_image` so no stat/open TOCTOU window remains here.
fn local_image_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.strip_prefix("file://").unwrap_or(raw);
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(decode_percent(trimmed));
    if path.is_absolute() {
        Some(path)
    } else {
        None
    }
}

fn history_image_extension(source: &Path) -> String {
    source
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 8
                && value.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .map(|value| format!(".{value}"))
        .unwrap_or_else(|| ".img".to_string())
}

struct HistoryImageSource {
    ext: String,
    bytes: Vec<u8>,
}

/// Reads a sender-provided image (bounded to HISTORY_IMAGE_LIMIT) into memory
/// before taking the state mutex, so a slow/large sender file cannot block
/// other notification operations. Non-regular files (devices, FIFOs, sockets)
/// and files over the cap are rejected without reading them.
fn read_bounded_image(raw: &str) -> Option<HistoryImageSource> {
    use std::io::Read as _;
    let path = local_image_path(raw)?;
    let file = {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_NONBLOCK keeps a FIFO/device opened in a race from blocking
            // the notify task; O_NOFOLLOW refuses symlink targets outright.
            const O_NONBLOCK: i32 = 0o4000;
            const O_NOFOLLOW: i32 = 0o400000;
            options.custom_flags(O_NONBLOCK | O_NOFOLLOW);
        }
        options.open(&path).ok()?
    };
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > HISTORY_IMAGE_LIMIT {
        return None;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut limited = file.take(HISTORY_IMAGE_LIMIT + 1);
    limited.read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > HISTORY_IMAGE_LIMIT {
        return None;
    }
    Some(HistoryImageSource {
        ext: history_image_extension(&path),
        bytes,
    })
}

/// Writes a private history-owned image copy and drops any older extension
/// for the same id. Callers serialize cache-dir mutations on `cache_io`
/// so pruning/dismiss cannot race this write; the state mutex is not held.
fn write_history_image_bytes(cache_dir: &Path, id: u32, ext: &str, bytes: &[u8]) -> Option<String> {
    let dir = history_images_dir(cache_dir);
    let dest = dir.join(format!("notif-{id}{ext}"));
    if write_private_file_atomic(&dest, bytes).is_err() {
        return None;
    }
    let prefix = format!("notif-{id}.");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(&prefix) && entry.path() != dest {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Some(dest.to_string_lossy().into_owned())
}

/// Only removes the decoded image-data file generated for this live id; sender
/// paths and history copies are left alone.
fn remove_live_image(cache_dir: &Path, id: u32, image_path: &str) {
    if image_path.is_empty() {
        return;
    }
    let generated = cache_dir.join(format!("notif-{id}.png"));
    if Path::new(image_path) == generated {
        let _ = std::fs::remove_file(generated);
    }
}

fn prune_history_images(cache_dir: &Path, entries: &[NotifRecord]) {
    let keep: std::collections::HashSet<PathBuf> = entries
        .iter()
        .filter(|record| !record.image_path.is_empty())
        .map(|record| PathBuf::from(&record.image_path))
        .collect();
    let Ok(items) = std::fs::read_dir(history_images_dir(cache_dir)) else {
        return;
    };
    for item in items.flatten() {
        if !keep.contains(&item.path()) {
            let _ = std::fs::remove_file(item.path());
        }
    }
}

struct NotifInner {
    next_id: u32,
    /// Bumped on every history mutation; snapshots carry it so the
    /// history writer can drop stale enqueues (see HistoryWriter).
    history_gen: u64,
    /// Live tracked notifications that back popups and the `notifications` topic.
    records: Vec<NotifRecord>,
    /// Persisted tray history (all notifications, newest first on the wire).
    history: Vec<NotifRecord>,
}

/// Allocates the next unused id, wrapping inside 1..=MAX_HISTORY_ID so a
/// persisted near-u32::MAX id/nextId can never overflow or collide.
fn allocate_id(inner: &mut NotifInner) -> u32 {
    let start = if inner.next_id == 0 || inner.next_id == u32::MAX {
        1
    } else {
        inner.next_id
    };
    let mut candidate = start;
    let attempts = inner.records.len() + inner.history.len() + 1;
    for _ in 0..attempts {
        let used = inner.records.iter().any(|r| r.id == candidate)
            || inner.history.iter().any(|r| r.id == candidate);
        if candidate > 0 && candidate <= MAX_HISTORY_ID && !used {
            inner.next_id = if candidate < MAX_HISTORY_ID {
                candidate + 1
            } else {
                1
            };
            return candidate;
        }
        candidate = if candidate < MAX_HISTORY_ID {
            candidate + 1
        } else {
            1
        };
    }
    1
}

fn image_is_referenced(inner: &NotifInner, image_path: &str) -> bool {
    !image_path.is_empty()
        && inner
            .history
            .iter()
            .chain(inner.records.iter())
            .any(|record| record.image_path == image_path)
}

/// Coalescing background writer for history.json: bursts of Notify
/// collapse to the latest snapshot instead of one fsync pair each.
/// Writes keep the file+dir sync_all of write_private_file_atomic, so
/// the only durability change is a sub-burst window before the queued
/// snapshot lands (flush_history() drains it synchronously).
enum HistoryMsg {
    Save(Vec<NotifRecord>, u32, u64),
    Flush(std::sync::mpsc::Sender<()>),
}

struct HistoryWriter {
    tx: std::sync::mpsc::Sender<HistoryMsg>,
}

impl HistoryWriter {
    fn new(cache_dir: PathBuf) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<HistoryMsg>();
        std::thread::spawn(move || {
            // Watermark of the newest snapshot written: a delayed older
            // enqueue (its producer waited on cache_io) must never
            // overwrite a newer snapshot that landed first.
            let mut written_gen: u64 = 0;
            while let Ok(first) = rx.recv() {
                let mut acks = Vec::new();
                let (entries, next_id, gen) = match first {
                    HistoryMsg::Flush(ack) => {
                        let _ = ack.send(());
                        continue;
                    }
                    HistoryMsg::Save(entries, next_id, gen) => (entries, next_id, gen),
                };
                let mut latest = (entries, next_id, gen);
                let mut disconnected = false;
                loop {
                    match rx.try_recv() {
                        Ok(HistoryMsg::Save(e, n, g)) => {
                            if g > latest.2 {
                                latest = (e, n, g);
                            }
                        }
                        Ok(HistoryMsg::Flush(ack)) => acks.push(ack),
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                if latest.2 > written_gen {
                    written_gen = latest.2;
                    if let Err(err) = write_history(&cache_dir, &latest.0, latest.1) {
                        eprintln!(
                            "redku-shell: notification history cache {}: {err}",
                            history_path(&cache_dir).display()
                        );
                    }
                }
                for ack in acks {
                    let _ = ack.send(());
                }
                if disconnected {
                    return;
                }
            }
        });
        Self { tx }
    }

    fn enqueue(&self, entries: Vec<NotifRecord>, next_id: u32, gen: u64) {
        let _ = self.tx.send(HistoryMsg::Save(entries, next_id, gen));
    }

    fn flush(&self) {
        let (ack_tx, ack_rx) = std::sync::mpsc::channel::<()>();
        if self.tx.send(HistoryMsg::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

pub struct NotifShared {
    topic: Arc<StateTopic>,
    conn: Mutex<Option<Connection>>,
    inner: Mutex<NotifInner>,
    /// Serializes every cache-dir mutation (live/history image writes
    /// and removals). Held only around file I/O, never together with
    /// `inner` outside a brief referenced-recheck (cache_io -> inner
    /// is the only lock order), replacing the old invariant that
    /// callers held `inner` across writes (see the note on
    /// write_history_image_bytes).
    cache_io: Arc<Mutex<()>>,
    history_writer: HistoryWriter,
    cache_dir: PathBuf,
}

impl NotifShared {
    fn new(topic: Arc<StateTopic>, cache_dir: PathBuf) -> Self {
        let loaded = load_history(&cache_dir);
        prune_history_images(&cache_dir, &loaded.entries);
        prune_generated_live_images(&cache_dir, &loaded.entries, &[]);
        NotifShared {
            topic,
            conn: Mutex::new(None),
            inner: Mutex::new(NotifInner {
                next_id: loaded.next_id,
                history_gen: 0,
                records: Vec::new(),
                history: loaded.entries,
            }),
            cache_io: Arc::new(Mutex::new(())),
            history_writer: HistoryWriter::new(cache_dir.clone()),
            cache_dir,
        }
    }

    fn install_connection(&self, conn: Connection) {
        *self.conn.lock().unwrap() = Some(conn);
    }

    #[allow(dead_code)] // query API used by tests; publish snapshots inline
    fn frame_value(&self) -> Vec<NotifRecord> {
        let mut records = self.inner.lock().unwrap().records.clone();
        records.sort_by(|a, b| {
            b.arrival_ms
                .cmp(&a.arrival_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        records
    }

    #[allow(dead_code)] // query API used by tests; publish snapshots inline
    fn history_value(&self) -> Vec<NotifRecord> {
        let mut history = self.inner.lock().unwrap().history.clone();
        sort_history(&mut history);
        history
    }

    fn snapshot_json(&self) -> serde_json::Value {
        // One lock, one clone+sort snapshot for both halves: the old
        // frame_value()+history_value() pair locked twice and could
        // publish a torn records/history combination.
        let (mut notifications, mut history) = {
            let inner = self.inner.lock().unwrap();
            (inner.records.clone(), inner.history.clone())
        };
        notifications.sort_by(|a, b| {
            b.arrival_ms
                .cmp(&a.arrival_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        sort_history(&mut history);
        serde_json::json!({
            "notifications": notifications,
            "history": history,
        })
    }

    /// Blocks until every queued history snapshot has been written.
    /// Tests use it where the old synchronous writes were assumed;
    /// production shutdown does not depend on it (the writer keeps
    /// sync_all per write, this only bounds the coalescing window).
    #[allow(dead_code)] // drained by tests + Drop; prod writes flow async
    pub(crate) fn flush_history(&self) {
        self.history_writer.flush();
    }

    fn image_referenced_now(&self, image_path: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        image_is_referenced(&inner, image_path)
    }

    fn publish(&self) {
        let frame = self.snapshot_json();
        self.topic.publish_json(&frame);
    }

    async fn emit_closed(&self, id: u32, reason: u32) {
        let conn = { self.conn.lock().unwrap().clone() };
        if let Some(conn) = conn {
            let _ = conn
                .emit_signal(
                    None::<&str>,
                    NOTIF_PATH,
                    NOTIF_IFACE,
                    "NotificationClosed",
                    &(id, reason),
                )
                .await;
        }
    }

    async fn emit_action(&self, id: u32, key: &str) {
        let conn = { self.conn.lock().unwrap().clone() };
        if let Some(conn) = conn {
            let _ = conn
                .emit_signal(
                    None::<&str>,
                    NOTIF_PATH,
                    NOTIF_IFACE,
                    "ActionInvoked",
                    &(id, key),
                )
                .await;
        }
    }

    /// Applies one Notify; returns (id, closed signals to emit).
    #[allow(clippy::too_many_arguments)] // the Notify wire shape
    fn apply_notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[String],
        hints: &HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> (u32, Vec<(u32, u32)>) {
        let transient = hint_bool(hints, "transient", false);
        // Read/decode untrusted image data before taking the state lock so a
        // slow or oversized sender cannot block other notification traffic.
        let raw_image_path = hint_str(hints, "image-path");
        let preloaded_history_image = if raw_image_path.is_empty() {
            None
        } else {
            read_bounded_image(&raw_image_path)
        };
        let decoded_png = if raw_image_path.is_empty() {
            hints.get("image-data").and_then(decode_image_data)
        } else {
            None
        };
        // Allocate the id under a brief lock: both image paths derive
        // from it, and the writes happen outside `inner` below.
        let id = {
            let mut inner = self.inner.lock().unwrap();
            if replaces_id != 0
                && (inner.records.iter().any(|r| r.id == replaces_id)
                    || inner.history.iter().any(|r| r.id == replaces_id))
            {
                replaces_id
            } else {
                allocate_id(&mut inner)
            }
        };
        // Image writes outside `inner`, serialized on cache_io. They must
        // land before apply_notify returns so the published frame's image
        // paths already exist on disk.
        let mut image_path = raw_image_path;
        let mut history_image_payload = preloaded_history_image.map(|img| (img.ext, img.bytes));
        if image_path.is_empty() {
            if let Some(png) = decoded_png {
                let dest = self.cache_dir.join(format!("notif-{id}.png"));
                let wrote = {
                    let _cache = self.cache_io.lock().unwrap();
                    write_private_file_atomic(&dest, &png).is_ok()
                };
                if wrote {
                    image_path = dest.to_string_lossy().into_owned();
                    history_image_payload = Some((".png".to_string(), png));
                }
            }
        }
        let record = NotifRecord {
            id,
            app_name: app_name.to_string(),
            app_icon: app_icon.to_string(),
            summary: summary.to_string(),
            body: body.to_string(),
            actions: parse_actions(actions),
            urgency: hint_u8(hints, "urgency", 1),
            category: hint_str(hints, "category"),
            desktop_entry: hint_str(hints, "desktop-entry"),
            expire_timeout,
            transient,
            image_path,
            sound_name: hint_str(hints, "sound-name"),
            suppress_sound: hint_bool(hints, "suppress-sound", false),
            value: hint_i32(hints, "value"),
            arrival_ms: now_ms(),
        };
        // History owns a copy of the image so closing the live popup cannot
        // break the entry. Written here, outside `inner`, under cache_io.
        let mut history_record = record.clone();
        if let Some((ext, bytes)) = &history_image_payload {
            let copied = {
                let _cache = self.cache_io.lock().unwrap();
                write_history_image_bytes(&self.cache_dir, id, ext, bytes)
            };
            if let Some(copied) = copied {
                history_record.image_path = copied;
            }
        }
        let history_image_missing = history_record.image_path.is_empty();

        // Locked phase: record/history mutations only, no file I/O.
        // Stale image removals are collected and executed after the
        // lock drops, under cache_io.
        let (closed, stale_live, stale_history, history_snapshot) = {
            let mut inner = self.inner.lock().unwrap();
            let mut stale_live: Vec<(u32, String)> = Vec::new();
            let previous_live = inner.records.iter().find(|r| r.id == id).cloned();
            if let Some(existing) = inner.records.iter_mut().find(|r| r.id == id) {
                *existing = record.clone();
            } else {
                inner.records.push(record.clone());
            }
            if let Some(previous) = &previous_live {
                if previous.image_path != record.image_path
                    && !image_is_referenced(&inner, &previous.image_path)
                {
                    stale_live.push((id, previous.image_path.clone()));
                }
            }
            // History cap (Notifs.qml trimHistory): release the oldest
            // non-transient entries past the limit, oldest first.
            let mut closed = Vec::new();
            loop {
                let history: Vec<u32> = inner
                    .records
                    .iter()
                    .filter(|r| !r.transient)
                    .collect::<Vec<_>>()
                    .iter()
                    .map(|r| r.id)
                    .collect();
                if history.len() <= HISTORY_LIMIT {
                    break;
                }
                let Some(oldest) = inner
                    .records
                    .iter()
                    .filter(|r| !r.transient)
                    .min_by_key(|r| (r.arrival_ms, r.id))
                    .cloned()
                else {
                    break;
                };
                inner.records.retain(|r| r.id != oldest.id);
                if !image_is_referenced(&inner, &oldest.image_path) {
                    stale_live.push((oldest.id, oldest.image_path.clone()));
                }
                closed.push((oldest.id, 1u32));
            }
            // Every Notify (normal, actions, images, replacements, transient)
            // enters the persisted tray history immediately.
            let mut stale_history: Vec<String> = Vec::new();
            if let Some(previous) = inner.history.iter().find(|r| r.id == id) {
                if previous.image_path != history_record.image_path {
                    stale_history.push(previous.image_path.clone());
                }
            }
            // Dedup-then-front mirrors the popup model: a resend with a new id
            // but the same app/summary/body updates the existing history row
            // instead of flooding the list with identical copies.
            let duplicates: Vec<u32> = inner
                .history
                .iter()
                .filter(|r| r.id != id && same_content(r, &history_record))
                .map(|r| r.id)
                .collect();
            for duplicate in duplicates {
                if let Some(position) = inner.history.iter().position(|r| r.id == duplicate) {
                    let removed = inner.history.remove(position);
                    stale_history.push(removed.image_path);
                }
            }
            if let Some(existing) = inner.history.iter_mut().find(|r| r.id == id) {
                *existing = history_record;
            } else {
                inner.history.push(history_record);
            }
            sort_history(&mut inner.history);
            if inner.history.len() > HISTORY_LIMIT {
                for dropped in inner.history.drain(HISTORY_LIMIT..) {
                    stale_history.push(dropped.image_path);
                }
            }
            inner.history_gen += 1;
            let snapshot = (inner.history.clone(), inner.next_id, inner.history_gen);
            (closed, stale_live, stale_history, snapshot)
        };

        // Post-lock file work, serialized against every other cache-dir
        // mutation on cache_io. Referenced-ness is rechecked under
        // cache_io (brief inner read) because a concurrent Notify may
        // have reused a path since the locked phase collected it.
        {
            let _cache = self.cache_io.lock().unwrap();
            for (live_id, path) in &stale_live {
                if !self.image_referenced_now(path) {
                    remove_live_image(&self.cache_dir, *live_id, path);
                }
            }
            for path in &stale_history {
                if !self.image_referenced_now(path) {
                    remove_owned_image(&self.cache_dir, path);
                }
            }
            if history_image_missing {
                remove_history_image_for_id(&self.cache_dir, id);
            }
        }
        self.history_writer
            .enqueue(history_snapshot.0, history_snapshot.1, history_snapshot.2);
        (id, closed)
    }

    /// Removes one live record and its generated popup image. The
    /// image removal runs under cache_io (after the state lock drops),
    /// serialized against concurrent Notify image writes recreating
    /// the same path — the invariant the old hold-inner-across-I/O
    /// code provided.
    fn remove_record(&self, id: u32) -> Option<NotifRecord> {
        let (record, stale_path) = {
            let mut inner = self.inner.lock().unwrap();
            let position = inner.records.iter().position(|r| r.id == id)?;
            let record = inner.records.remove(position);
            let stale = if !image_is_referenced(&inner, &record.image_path) {
                Some(record.image_path.clone())
            } else {
                None
            };
            (record, stale)
        };
        if let Some(path) = &stale_path {
            let _cache = self.cache_io.lock().unwrap();
            if !self.image_referenced_now(path) {
                remove_live_image(&self.cache_dir, id, path);
            }
        }
        Some(record)
    }

    async fn close_record(&self, id: u32, reason: u32) -> bool {
        if self.remove_record(id).is_none() {
            return false;
        }
        // Closing a live notification/popup never erases its history entry;
        // only an explicit panel dismiss (dismiss_record) or clear does.
        self.publish();
        self.emit_closed(id, reason).await;
        true
    }

    /// Explicit panel dismiss: drop one history entry and close its live
    /// record if still showing. Returns whether a live record was closed.
    fn dismiss_record(&self, id: u32) -> bool {
        let (changed, live_closed, stale_history, stale_live, snapshot) = {
            let mut inner = self.inner.lock().unwrap();
            let mut changed = false;
            let mut live_closed = false;
            let mut stale_history: Vec<String> = Vec::new();
            let mut stale_live: Vec<String> = Vec::new();
            if let Some(position) = inner.history.iter().position(|r| r.id == id) {
                let removed = inner.history.remove(position);
                if !image_is_referenced(&inner, &removed.image_path) {
                    stale_history.push(removed.image_path);
                }
                changed = true;
            }
            if let Some(position) = inner.records.iter().position(|r| r.id == id) {
                let removed = inner.records.remove(position);
                if !image_is_referenced(&inner, &removed.image_path) {
                    stale_live.push(removed.image_path);
                }
                live_closed = true;
                changed = true;
            }
            let snapshot = if changed {
                inner.history_gen += 1;
                Some((inner.history.clone(), inner.next_id, inner.history_gen))
            } else {
                None
            };
            (changed, live_closed, stale_history, stale_live, snapshot)
        };
        if changed {
            {
                let _cache = self.cache_io.lock().unwrap();
                for path in &stale_history {
                    if !self.image_referenced_now(path) {
                        remove_owned_image(&self.cache_dir, path);
                    }
                }
                for path in &stale_live {
                    if !self.image_referenced_now(path) {
                        remove_live_image(&self.cache_dir, id, path);
                    }
                }
            }
            if let Some((entries, next_id, gen)) = snapshot {
                self.history_writer.enqueue(entries, next_id, gen);
            }
            self.publish();
        }
        live_closed
    }

    /// Clear all tray history and collect the non-transient live records
    /// (the caller closes them with NotificationClosed reason 2).
    fn clear_history(&self) -> Vec<u32> {
        let (ids, live_snapshot, snapshot) = {
            let mut inner = self.inner.lock().unwrap();
            let ids: Vec<u32> = inner
                .records
                .iter()
                .filter(|r| !r.transient)
                .map(|r| r.id)
                .collect();
            let live_snapshot = inner.records.clone();
            inner.history.clear();
            inner.history_gen += 1;
            let snapshot = (inner.history.clone(), inner.next_id, inner.history_gen);
            (ids, live_snapshot, snapshot)
        };
        {
            let _cache = self.cache_io.lock().unwrap();
            remove_all_history_images(&self.cache_dir);
            prune_generated_live_images(&self.cache_dir, &[], &live_snapshot);
        }
        self.history_writer
            .enqueue(snapshot.0, snapshot.1, snapshot.2);
        self.publish();
        ids
    }
}

impl Drop for NotifShared {
    /// Drain queued history writes when the last owner goes away, so a
    /// restart (or test drop) never observes a pre-burst cache. The
    /// writer thread itself exits when the channel disconnects.
    fn drop(&mut self) {
        self.history_writer.flush();
    }
}

struct NotificationsService {
    shared: Arc<NotifShared>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    async fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".to_string(),
            "body".to_string(),
            "icon-static".to_string(),
            "icon-theme".to_string(),
            "persistence".to_string(),
            "sound".to_string(),
        ]
    }

    #[allow(clippy::too_many_arguments)] // the Notify wire shape
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let (id, closed) = self.shared.apply_notify(
            &app_name,
            replaces_id,
            &app_icon,
            &summary,
            &body,
            &actions,
            &hints,
            expire_timeout,
        );
        self.shared.publish();
        for (closed_id, reason) in closed {
            self.shared.emit_closed(closed_id, reason).await;
        }
        id
    }

    async fn close_notification(&self, id: u32) {
        self.shared.close_record(id, 3).await;
    }

    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Redku Shell".to_string(),
            "Redku".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            "1.2".to_string(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: String,
    ) -> zbus::Result<()>;
}

fn register_notification_calls(daemon: &Daemon, shared: &Arc<NotifShared>) {
    let s = Arc::clone(shared);
    daemon.register_call("notifications.close", move |args| {
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let reason = args
            .get("reason")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(2) as u32;
        let shared = Arc::clone(&s);
        spawn_close(shared, id, reason);
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.clear", move |_args| {
        let ids = s.clear_history();
        let shared = Arc::clone(&s);
        spawn_close_many(shared, ids);
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.dismiss", move |args| {
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let closed_live = s.dismiss_record(id);
        if closed_live {
            let shared = Arc::clone(&s);
            spawn_future(async move {
                shared.emit_closed(id, 2).await;
            });
        }
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.invoke", move |args| {
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let key = args
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        handle_invoke(&s, id, key);
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.state", move |_args| Ok(s.snapshot_json()));
}

fn spawn_close(shared: Arc<NotifShared>, id: u32, reason: u32) {
    spawn_future(async move {
        shared.close_record(id, reason).await;
    });
}

fn spawn_close_many(shared: Arc<NotifShared>, ids: Vec<u32>) {
    spawn_future(async move {
        for id in ids {
            shared.close_record(id, 2).await;
        }
    });
}

fn spawn_invoke(shared: Arc<NotifShared>, id: u32, key: String) {
    spawn_future(async move {
        shared.emit_action(id, &key).await;
        shared.close_record(id, 2).await;
    });
}

fn spawn_historical_invoke(shared: Arc<NotifShared>, id: u32, key: String) {
    spawn_future(async move {
        shared.emit_action(id, &key).await;
    });
}

/// Routes a panel action click to the live popup path (emit + close) or,
/// when the id only survives in persisted history (after close or restart),
/// emits ActionInvoked to D-Bus without treating it as a live popup.
fn handle_invoke(shared: &Arc<NotifShared>, id: u32, key: String) {
    let (live, known) = {
        let inner = shared.inner.lock().unwrap();
        (
            inner.records.iter().any(|r| r.id == id),
            inner.history.iter().any(|r| r.id == id),
        )
    };
    if live {
        spawn_invoke(Arc::clone(shared), id, key);
    } else if known {
        spawn_historical_invoke(Arc::clone(shared), id, key);
    }
}

/// Runs a close/invoke future on the daemon runtime when called from
/// a sync socket-call handler; falls back to a throwaway runtime.
fn spawn_future<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(future);
        }
        Err(_) => {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(future);
        }
    }
}

/// Whether the daemon should own the notification name: the
/// `REDKU_NOTIFICATIONS_DAEMON=1` env override, or whenever the GPUI
/// shell-ui will run (its popups consume this feed).
pub fn notifications_daemon_enabled() -> bool {
    std::env::var(NOTIFICATIONS_DAEMON_ENV)
        .map(|v| v == "1")
        .unwrap_or(false)
        || crate::lifecycle::shell_ui_enabled()
}

/// Brings the notification server up on the session bus (when
/// enabled), registers the `notifications` topic and control calls,
/// and publishes the initial empty frame. A missing bus or a name
/// held elsewhere logs and disables the service, like the tray.
pub async fn start_notifications(daemon: &Daemon) -> Option<Arc<NotifShared>> {
    if !notifications_daemon_enabled() {
        return None;
    }
    let cache_dir = notifications_cache_dir();
    let _ = private_dir(&cache_dir);
    let shared = Arc::new(NotifShared::new(Arc::new(StateTopic::new()), cache_dir));
    let service = NotificationsService {
        shared: Arc::clone(&shared),
    };
    let builder = match zbus::connection::Builder::session() {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    let builder = match builder.serve_at(NOTIF_PATH, service) {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    let conn = match builder.build().await {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    match conn
        .request_name_with_flags(NOTIF_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
        // With DoNotQueue, a taken name arrives as Err(NameTaken), not
        // as the Ok(Exists) reply: both mean another server (dunst on
        // some boxes) holds the name, handled the same below.
        Ok(_) | Err(zbus::Error::NameTaken) => {
            // Another server (dunst on some boxes) holds the name:
            // keep the object served and retry ownership in the
            // background so it lands cleanly if that holder exits.
            eprintln!("redku-shell: notifications name held elsewhere; retrying in background");
            let retry_shared = Arc::clone(&shared);
            let retry_conn = conn.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    if let Ok(zbus::fdo::RequestNameReply::PrimaryOwner) = retry_conn
                        .request_name_with_flags(
                            NOTIF_NAME,
                            zbus::fdo::RequestNameFlags::DoNotQueue.into(),
                        )
                        .await
                    {
                        retry_shared.install_connection(retry_conn);
                        retry_shared.publish();
                        eprintln!("redku-shell: notifications name acquired");
                        break;
                    }
                }
            });
            daemon
                .topics
                .install("notifications", Arc::clone(&shared.topic));
            register_notification_calls(daemon, &shared);
            shared.publish();
            return Some(shared);
        }
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    }
    shared.install_connection(conn);
    daemon
        .topics
        .install("notifications", Arc::clone(&shared.topic));
    register_notification_calls(daemon, &shared);
    shared.publish();
    Some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "redku-notif-test-{}-{tag}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn shared_with_topic() -> Arc<NotifShared> {
        Arc::new(NotifShared::new(
            Arc::new(StateTopic::new()),
            temp_cache_dir("shared"),
        ))
    }

    fn shared_in(cache_dir: &std::path::Path) -> Arc<NotifShared> {
        Arc::new(NotifShared::new(
            Arc::new(StateTopic::new()),
            cache_dir.to_path_buf(),
        ))
    }

    fn str_hint(value: &str) -> OwnedValue {
        OwnedValue::from(zbus::zvariant::Str::from(value.to_string()))
    }

    fn image_data_hints() -> HashMap<String, OwnedValue> {
        use zbus::zvariant::{Array, StructureBuilder};
        let data = Value::Array(Array::from(vec![255u8, 0, 0, 255]));
        let structure = StructureBuilder::new()
            .add_field(1i32)
            .add_field(1i32)
            .add_field(4i32)
            .add_field(true)
            .add_field(8i32)
            .add_field(4i32)
            .append_field(data)
            .build()
            .unwrap();
        let owned: OwnedValue = OwnedValue::try_from(Value::Structure(structure)).unwrap();
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert("image-data".to_string(), owned);
        hints
    }

    fn generated_root_images(cache_dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(cache_dir)
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                is_generated_live_image_name(&name).then_some(name)
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn notify_assigns_ids_and_replaces() {
        let shared = shared_with_topic();
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify("App", 0, "", "Hi", "Body", &[], &hints, -1);
        assert_eq!(id1, 1);
        let (id2, _) = shared.apply_notify(
            "App",
            id1,
            "",
            "Hi again",
            "Body2",
            &["default".to_string(), "Open".to_string()],
            &hints,
            -1,
        );
        assert_eq!(id2, id1);
        let frame = shared.frame_value();
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].summary, "Hi again");
        assert_eq!(frame[0].actions[0].label, "Open");
    }

    #[test]
    fn history_trim_releases_oldest() {
        let shared = shared_with_topic();
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let mut last_closed = Vec::new();
        for i in 0..(HISTORY_LIMIT + 5) {
            let (_id, closed) =
                shared.apply_notify("App", 0, "", &format!("n{i}"), "", &[], &hints, -1);
            last_closed = closed;
        }
        assert_eq!(shared.frame_value().len(), HISTORY_LIMIT);
        assert_eq!(last_closed.len(), 1);
        assert_eq!(last_closed[0].1, 1);
    }

    #[test]
    fn hints_parse_urgency_transient_value() {
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert("urgency".to_string(), OwnedValue::from(2u8));
        hints.insert("transient".to_string(), OwnedValue::from(true));
        hints.insert("value".to_string(), OwnedValue::from(42i32));
        hints.insert(
            "desktop-entry".to_string(),
            OwnedValue::from(zbus::zvariant::Str::from_static("org.example.App")),
        );
        assert_eq!(hint_u8(&hints, "urgency", 1), 2);
        assert!(hint_bool(&hints, "transient", false));
        assert_eq!(hint_i32(&hints, "value"), Some(42));
        assert_eq!(hint_str(&hints, "desktop-entry"), "org.example.App");
    }

    #[test]
    fn parse_actions_chunks_pairs() {
        let actions = parse_actions(&[
            "default".to_string(),
            "Open".to_string(),
            "dismiss".to_string(),
            "Dismiss".to_string(),
            "orphan".to_string(),
        ]);
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[1].key, "dismiss");
        assert_eq!(actions[2].label, "");
    }

    #[test]
    fn every_notification_is_written_to_history_and_survives_restart() {
        let cache = temp_cache_dir("persist");
        let shared = shared_in(&cache);
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let image_source = temp_cache_dir("persist-image").join("pic.png");
        std::fs::write(&image_source, b"PNGDATA").unwrap();
        let mut image_hints: HashMap<String, OwnedValue> = HashMap::new();
        image_hints.insert(
            "image-path".to_string(),
            str_hint(&image_source.to_string_lossy()),
        );
        let mut transient_hints: HashMap<String, OwnedValue> = HashMap::new();
        transient_hints.insert("transient".to_string(), OwnedValue::from(true));

        let (id1, _) = shared.apply_notify(
            "App",
            0,
            "",
            "Hello",
            "Body",
            &["default".to_string(), "Open".to_string()],
            &hints,
            -1,
        );
        assert_eq!(id1, 1);
        let (id2, _) = shared.apply_notify("Chat", 0, "icon", "Pic", "", &[], &image_hints, 0);
        assert_ne!(id2, id1);
        let (id3, _) =
            shared.apply_notify("Temp", 0, "", "Ephemeral", "", &[], &transient_hints, 5000);
        assert_ne!(id3, id1);
        // The cache is flushed on each Notify, not only on shutdown.
        shared.flush_history();
        let path = history_path(&cache);
        assert!(path.exists(), "history cache written promptly");
        let on_disk: PersistedHistory =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk.entries.len(), 3);

        // Replacing an id updates the existing history entry in place.
        let (replaced, _) = shared.apply_notify(
            "App",
            id1,
            "",
            "Hello updated",
            "Body 2",
            &[
                "default".to_string(),
                "Open".to_string(),
                "dismiss".to_string(),
                "Dismiss".to_string(),
            ],
            &hints,
            -1,
        );
        assert_eq!(replaced, id1);
        let history = shared.history_value();
        assert_eq!(history.len(), 3, "replacement must not append a duplicate");
        let updated = history.iter().find(|r| r.id == id1).unwrap();
        assert_eq!(updated.summary, "Hello updated");
        assert_eq!(updated.body, "Body 2");
        assert_eq!(updated.actions.len(), 2);
        let with_image = history.iter().find(|r| r.id == id2).unwrap();
        assert!(
            with_image
                .image_path
                .starts_with(&history_images_dir(&cache).to_string_lossy().into_owned()),
            "history owns an image copy: {}",
            with_image.image_path
        );
        assert_eq!(std::fs::read(&with_image.image_path).unwrap(), b"PNGDATA");
        assert!(image_source.exists(), "sender image path is never removed");
        assert!(history.iter().any(|r| r.id == id3 && r.transient));

        // Simulated daemon restart: history reloads, next id continues, and
        // loaded history is not re-announced as live notifications/popups.
        drop(shared);
        let restarted = shared_in(&cache);
        let history = restarted.history_value();
        assert_eq!(history.len(), 3);
        assert_eq!(
            history.iter().find(|r| r.id == id1).unwrap().summary,
            "Hello updated"
        );
        assert!(
            restarted.frame_value().is_empty(),
            "restart must not re-pop history"
        );
        let snapshot = restarted.snapshot_json();
        assert_eq!(snapshot["notifications"].as_array().unwrap().len(), 0);
        assert_eq!(snapshot["history"].as_array().unwrap().len(), 3);
        let (fresh_id, _) =
            restarted.apply_notify("App", 0, "", "After restart", "", &[], &hints, -1);
        assert!(
            fresh_id > id3,
            "ids continue past persisted history: {fresh_id}"
        );
        assert_eq!(restarted.history_value().len(), 4);
    }

    #[test]
    fn close_keeps_history_dismiss_and_clear_persist() {
        let cache = temp_cache_dir("semantics");
        let shared = shared_in(&cache);
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify("A", 0, "", "one", "", &[], &hints, -1);
        let (id2, _) = shared.apply_notify("B", 0, "", "two", "", &[], &hints, -1);

        // Dismissing/closing the live popup keeps the history entry.
        assert!(shared.remove_record(id1).is_some());
        shared.publish();
        shared.flush_history();
        let reloaded = shared_in(&cache);
        assert_eq!(reloaded.history_value().len(), 2);
        assert!(reloaded.history_value().iter().any(|r| r.id == id1));

        // Explicit panel dismiss removes one entry and persists.
        assert!(!reloaded.dismiss_record(id1), "only history entry remained");
        assert_eq!(reloaded.history_value().len(), 1);
        assert!(reloaded.history_value().iter().all(|r| r.id != id1));
        reloaded.flush_history();
        let after_dismiss = shared_in(&cache);
        assert_eq!(after_dismiss.history_value().len(), 1);
        assert_eq!(after_dismiss.history_value()[0].id, id2);

        // Clear empties history on disk so a restart stays empty.
        let _ = after_dismiss.clear_history();
        after_dismiss.flush_history();
        let after_clear = shared_in(&cache);
        assert!(after_clear.history_value().is_empty());
        let (next, _) = after_clear.apply_notify("C", 0, "", "three", "", &[], &hints, -1);
        assert!(next > id2, "cleared history still advances ids: {next}");
        assert_eq!(after_clear.history_value().len(), 1);
    }

    #[test]
    fn corrupt_or_missing_cache_degrades_to_empty_history() {
        let cache = temp_cache_dir("corrupt");
        std::fs::write(history_path(&cache), b"{not json").unwrap();
        let shared = shared_in(&cache);
        assert!(shared.history_value().is_empty());
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id, _) = shared.apply_notify("A", 0, "", "fresh", "", &[], &hints, -1);
        assert_eq!(id, 1);
        shared.flush_history();
        let on_disk: PersistedHistory =
            serde_json::from_str(&std::fs::read_to_string(history_path(&cache)).unwrap()).unwrap();
        assert_eq!(on_disk.entries.len(), 1);
        assert_eq!(on_disk.entries[0].summary, "fresh");

        let valid = r#"{"id":1,"appName":"A","appIcon":"","summary":"s","body":"b","actions":[],"urgency":1,"expireTimeout":-1,"transient":false,"arrivalMs":1}"#;
        let zero_id = valid.replace(r#""id":1"#, r#""id":0"#);
        let max_id = valid.replace(r#""id":1"#, &format!(r#""id":{}"#, u32::MAX));
        let float_urgency = valid.replace(r#""urgency":1"#, r#""urgency":1.5"#);
        let huge_arrival = valid.replace(r#""arrivalMs":1"#, r#""arrivalMs":9007199254740992"#);
        let cases = [
            ("not-object", r#"[]"#.to_string()),
            ("empty-json", r#"{}"#.to_string()),
            (
                "empty-object",
                r#"{"version":1,"nextId":1,"entries":[{}]}"#.to_string(),
            ),
            (
                "nextid-string",
                r#"{"version":1,"nextId":"abc","entries":[]}"#.to_string(),
            ),
            (
                "nextid-zero",
                r#"{"version":1,"nextId":0,"entries":[]}"#.to_string(),
            ),
            (
                "nextid-max",
                r#"{"version":1,"nextId":4294967295,"entries":[]}"#.to_string(),
            ),
            (
                "missing-version",
                r#"{"nextId":1,"entries":[]}"#.to_string(),
            ),
            (
                "wrong-version",
                r#"{"version":2,"nextId":1,"entries":[]}"#.to_string(),
            ),
            ("missing-entries", r#"{"version":1,"nextId":1}"#.to_string()),
            (
                "missing-nextid",
                r#"{"version":1,"entries":[]}"#.to_string(),
            ),
            (
                "zero-id",
                format!(r#"{{"version":1,"nextId":2,"entries":[{zero_id}]}}"#),
            ),
            (
                "max-id",
                format!(r#"{{"version":1,"nextId":2,"entries":[{max_id}]}}"#),
            ),
            (
                "float-urgency",
                format!(r#"{{"version":1,"nextId":2,"entries":[{float_urgency}]}}"#),
            ),
            (
                "huge-arrival",
                format!(r#"{{"version":1,"nextId":2,"entries":[{huge_arrival}]}}"#),
            ),
            (
                "duplicate-ids",
                format!(r#"{{"version":1,"nextId":3,"entries":[{valid},{valid}]}}"#),
            ),
        ];
        for (tag, body) in cases {
            let dir = temp_cache_dir(tag);
            std::fs::write(history_path(&dir), body.as_bytes()).unwrap();
            let corrupt = shared_in(&dir);
            assert!(
                corrupt.history_value().is_empty(),
                "{tag} must degrade to empty history"
            );
            let (next, _) = corrupt.apply_notify("A", 0, "", "ok", "", &[], &hints, -1);
            assert_eq!(next, 1, "{tag} restarts ids at 1 after rejection");
        }
    }

    #[test]
    fn history_dedups_same_content_and_replacements_survive_restart() {
        let cache = temp_cache_dir("dedup");
        let shared = shared_in(&cache);
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify(
            "App",
            0,
            "",
            "Ping",
            "body",
            &["dismiss".to_string(), "Dismiss".to_string()],
            &hints,
            -1,
        );
        // A resend with a new id and identical content updates the row in place.
        let (id2, _) = shared.apply_notify(
            "App",
            0,
            "",
            "Ping",
            "body",
            &["reply".to_string(), "Reply".to_string()],
            &hints,
            -1,
        );
        assert_ne!(id2, id1);
        let history = shared.history_value();
        assert_eq!(
            history.len(),
            1,
            "same-content resend must not flood history"
        );
        assert_eq!(history[0].id, id2);
        assert_eq!(history[0].actions[0].label, "Reply");

        // A live replacement with the same id updates in place, no duplicate.
        let (id3, _) =
            shared.apply_notify("App", id2, "", "Ping updated", "body 2", &[], &hints, -1);
        assert_eq!(id3, id2);
        assert_eq!(shared.history_value().len(), 1);
        assert_eq!(shared.history_value()[0].summary, "Ping updated");

        // After a restart (no live record), a replaces_id update still lands
        // on the persisted history row instead of appending a second entry.
        drop(shared);
        let restarted = shared_in(&cache);
        let (id4, _) = restarted.apply_notify(
            "App",
            id2,
            "",
            "Ping post-restart",
            "body 3",
            &[],
            &hints,
            -1,
        );
        assert_eq!(id4, id2);
        let history = restarted.history_value();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].summary, "Ping post-restart");
        assert_eq!(history[0].body, "body 3");
    }

    #[tokio::test]
    async fn image_history_copy_survives_popup_close_and_restart() {
        let cache = temp_cache_dir("image-history");
        let source_dir = temp_cache_dir("image-source");
        let source = source_dir.join("photo.png");
        std::fs::write(&source, b"ORIGINAL-PNG").unwrap();
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert(
            "image-path".to_string(),
            str_hint(&source.to_string_lossy()),
        );
        let shared = shared_in(&cache);
        let (id, _) = shared.apply_notify("Photos", 0, "", "New photo", "", &[], &hints, -1);
        let live = shared.frame_value()[0].clone();
        assert_eq!(live.image_path, source.to_string_lossy());
        let history = shared.history_value()[0].clone();
        assert_ne!(history.image_path, live.image_path);
        assert!(
            Path::new(&history.image_path).starts_with(history_images_dir(&cache)),
            "history image is owned by history: {}",
            history.image_path
        );
        assert_eq!(std::fs::read(&history.image_path).unwrap(), b"ORIGINAL-PNG");

        assert!(shared.close_record(id, 2).await);
        assert!(shared.frame_value().is_empty());
        assert!(source.exists(), "popup close must not delete sender image");
        assert!(
            Path::new(&history.image_path).exists(),
            "history image survives popup close"
        );
        assert_eq!(std::fs::read(&history.image_path).unwrap(), b"ORIGINAL-PNG");

        drop(shared);
        let restarted = shared_in(&cache);
        let restored = restarted.history_value();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].image_path, history.image_path);
        assert!(Path::new(&restored[0].image_path).exists());
        assert!(!restarted.dismiss_record(id));
        assert!(
            !Path::new(&history.image_path).exists(),
            "explicit dismiss removes the history-owned image"
        );
    }

    #[tokio::test]
    async fn decoded_image_data_has_history_copy_after_close() {
        use zbus::zvariant::{Array, StructureBuilder};
        let cache = temp_cache_dir("imagedata");
        let shared = shared_in(&cache);
        let data = Value::Array(Array::from(vec![255u8, 0, 0, 255]));
        let structure = StructureBuilder::new()
            .add_field(1i32)
            .add_field(1i32)
            .add_field(4i32)
            .add_field(true)
            .add_field(8i32)
            .add_field(4i32)
            .append_field(data)
            .build()
            .unwrap();
        let owned: OwnedValue = OwnedValue::try_from(Value::Structure(structure)).unwrap();
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert("image-data".to_string(), owned);
        let (id, _) = shared.apply_notify("Photos", 0, "", "Shot", "", &[], &hints, -1);
        let live = shared.frame_value()[0].clone();
        let live_path = PathBuf::from(&live.image_path);
        assert!(live_path.exists(), "decoded live image exists");
        let history = shared.history_value()[0].clone();
        assert_ne!(history.image_path, live.image_path);
        assert!(Path::new(&history.image_path).exists());
        let before = std::fs::read(&history.image_path).unwrap();
        assert!(before.starts_with(b"\x89PNG"));

        assert!(shared.close_record(id, 2).await);
        assert!(!live_path.exists(), "live decoded image is cleaned up");
        assert!(
            Path::new(&history.image_path).exists(),
            "history image survives popup close"
        );
        assert_eq!(std::fs::read(&history.image_path).unwrap(), before);

        drop(shared);
        let restarted = shared_in(&cache);
        let restored = restarted.history_value();
        assert_eq!(restored.len(), 1);
        assert!(Path::new(&restored[0].image_path).exists());
        assert_eq!(std::fs::read(&restored[0].image_path).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn history_cache_permissions_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let cache = temp_cache_dir("perms");
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        let source_dir = temp_cache_dir("perms-source");
        let source = source_dir.join("pic.png");
        std::fs::write(&source, b"PRIVATE").unwrap();
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert(
            "image-path".to_string(),
            str_hint(&source.to_string_lossy()),
        );
        let shared = shared_in(&cache);
        let (_id, _) = shared.apply_notify("App", 0, "", "private", "code", &[], &hints, -1);
        shared.flush_history();
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&cache), 0o700, "cache dir is owner-only");
        assert_eq!(
            mode(&history_path(&cache)),
            0o600,
            "history file is owner-only"
        );
        let images = history_images_dir(&cache);
        assert_eq!(mode(&images), 0o700, "history image dir is owner-only");
        let image_path = shared.history_value()[0].image_path.clone();
        assert_eq!(
            mode(Path::new(&image_path)),
            0o600,
            "history image is owner-only"
        );

        // Rewriting over a pre-existing broad cache/dir tightens them again.
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(history_path(&cache), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        let (_id, _) = shared.apply_notify("App", 0, "", "second", "code", &[], &hints, -1);
        shared.flush_history();
        assert_eq!(mode(&cache), 0o700);
        assert_eq!(mode(&history_path(&cache)), 0o600);
    }

    struct Reap(std::process::Child);

    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    async fn throwaway_bus() -> Option<(String, Reap)> {
        use std::io::BufRead as _;
        let has_daemon = std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join("dbus-daemon").is_file())
        });
        if !has_daemon {
            eprintln!("dbus-daemon not installed; skipping notification dbus regression test");
            return None;
        }
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut stdout = std::io::BufReader::new(daemon.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        Some((line.trim().to_string(), Reap(daemon)))
    }

    #[tokio::test]
    async fn dbus_notify_popup_records_history_and_survives_restart() {
        let Some((addr, _reap)) = throwaway_bus().await else {
            return;
        };
        let cache = temp_cache_dir("dbus");
        {
            let shared = shared_in(&cache);
            let service = NotificationsService {
                shared: Arc::clone(&shared),
            };
            let server = zbus::connection::Builder::address(addr.as_str())
                .unwrap()
                .serve_at(NOTIF_PATH, service)
                .unwrap()
                .build()
                .await
                .unwrap();
            server
                .request_name_with_flags(NOTIF_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
                .await
                .unwrap();
            let client = zbus::connection::Builder::address(addr.as_str())
                .unwrap()
                .build()
                .await
                .unwrap();
            let hints: HashMap<String, OwnedValue> = HashMap::new();
            let id: u32 = client
                .call_method(
                    Some(NOTIF_NAME),
                    NOTIF_PATH,
                    Some(NOTIF_IFACE),
                    "Notify",
                    &(
                        "Mail",
                        0u32,
                        "",
                        "New message",
                        "From Ada",
                        vec!["default".to_string(), "Open".to_string()],
                        hints,
                        -1i32,
                    ),
                )
                .await
                .unwrap()
                .body()
                .deserialize()
                .unwrap();
            assert_eq!(id, 1);
            // The popup frame and persisted history agree right after Notify.
            shared.flush_history();
            let disk: PersistedHistory =
                serde_json::from_str(&std::fs::read_to_string(history_path(&cache)).unwrap())
                    .unwrap();
            assert_eq!(disk.entries.len(), 1);
            assert_eq!(disk.entries[0].summary, "New message");
            assert_eq!(disk.entries[0].actions[0].label, "Open");
            // CloseNotification removes the live record but keeps history.
            client
                .call_method(
                    Some(NOTIF_NAME),
                    NOTIF_PATH,
                    Some(NOTIF_IFACE),
                    "CloseNotification",
                    &(id,),
                )
                .await
                .unwrap();
            assert!(shared.frame_value().is_empty());
            assert_eq!(shared.history_value().len(), 1);
        }
        // A fresh server (restart) reloads the persisted entry from disk.
        let restarted = shared_in(&cache);
        let history = restarted.history_value();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].summary, "New message");
        assert_eq!(history[0].body, "From Ada");
        assert_eq!(history[0].actions[0].key, "default");
        assert!(restarted.frame_value().is_empty());
    }

    #[tokio::test]
    async fn name_taken_still_installs_notifications_topic() {
        let Some((addr, _reap)) = throwaway_bus().await else {
            return;
        };
        // Another server (dunst) already owns the well-known name.
        let holder = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        holder
            .request_name_with_flags(NOTIF_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .await
            .unwrap();

        // start_notifications connects to the session bus; point it at
        // the throwaway bus and keep its cache inside the test temp dir.
        let cache_home = temp_cache_dir("name-taken-home");
        let saved: Vec<(&str, Option<String>)> = [
            "DBUS_SESSION_BUS_ADDRESS",
            "REDKU_NOTIFICATIONS_DAEMON",
            "XDG_CACHE_HOME",
        ]
        .iter()
        .map(|key| (*key, std::env::var(key).ok()))
        .collect();
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &addr);
        std::env::set_var("REDKU_NOTIFICATIONS_DAEMON", "1");
        std::env::set_var("XDG_CACHE_HOME", &cache_home);

        let daemon = Daemon::new();
        let started = start_notifications(&daemon).await;

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }

        // zbus reports the taken name as Err(NameTaken); the topic must
        // still install (with background ownership retry) instead of
        // leaving subscribers looping on `err unknown topic`.
        assert!(started.is_some(), "name held elsewhere still starts");
        assert!(daemon.topic("notifications").is_some());
    }

    #[tokio::test]
    async fn historical_action_invoke_emits_signal_after_restart() {
        use zbus::export::futures_core::Stream as _;
        let Some((addr, _reap)) = throwaway_bus().await else {
            return;
        };
        let cache = temp_cache_dir("historical-invoke");
        let id = {
            let shared = shared_in(&cache);
            let hints: HashMap<String, OwnedValue> = HashMap::new();
            let (id, _) = shared.apply_notify(
                "Mail",
                0,
                "",
                "New message",
                "",
                &["default".to_string(), "Open".to_string()],
                &hints,
                -1,
            );
            id
        };
        // Restart: no live records remain, only the persisted history row.
        let restarted = shared_in(&cache);
        assert!(restarted.frame_value().is_empty());
        let service = NotificationsService {
            shared: Arc::clone(&restarted),
        };
        let server = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(NOTIF_PATH, service)
            .unwrap()
            .build()
            .await
            .unwrap();
        server
            .request_name_with_flags(NOTIF_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
            .await
            .unwrap();
        restarted.install_connection(server.clone());
        let client = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let rule = zbus::MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(NOTIF_IFACE)
            .unwrap()
            .member("ActionInvoked")
            .unwrap()
            .build();
        let mut signals = zbus::MessageStream::for_match_rule(rule, &client, Some(8))
            .await
            .unwrap();
        handle_invoke(&restarted, id, "Open".to_string());
        let message = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            std::future::poll_fn(|cx| std::pin::Pin::new(&mut signals).poll_next(cx)),
        )
        .await
        .expect("ActionInvoked timeout")
        .expect("signal stream open")
        .expect("ActionInvoked message");
        let body: (u32, String) = message.body().deserialize().unwrap();
        assert_eq!(body.0, id);
        assert_eq!(body.1, "Open");
        assert_eq!(
            restarted.history_value().len(),
            1,
            "restored action invocation keeps the history entry"
        );
    }

    #[test]
    fn near_max_ids_wrap_without_overflow_or_collision() {
        let cache = temp_cache_dir("near-max");
        let entry = format!(
            r#"{{"id":{},"appName":"A","appIcon":"","summary":"old","body":"b","actions":[],"urgency":1,"expireTimeout":-1,"transient":false,"arrivalMs":1}}"#,
            MAX_HISTORY_ID - 1
        );
        let body = format!(
            r#"{{"version":1,"nextId":{},"entries":[{}]}}"#,
            MAX_HISTORY_ID, entry
        );
        std::fs::write(history_path(&cache), body).unwrap();
        let shared = shared_in(&cache);
        assert_eq!(shared.history_value().len(), 1);
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify("App", 0, "", "one", "", &[], &hints, -1);
        assert_eq!(id1, MAX_HISTORY_ID);
        let (id2, _) = shared.apply_notify("App", 0, "", "two", "", &[], &hints, -1);
        let (id3, _) = shared.apply_notify("App", 0, "", "three", "", &[], &hints, -1);
        assert_eq!(id2, 1, "allocation wraps after the reserved max id");
        assert_eq!(id3, 2);
        assert_eq!(
            shared.history_value().len(),
            4,
            "wrapped ids keep the old row and never replace an existing row"
        );
        // The persisted next id stays strictly below u32::MAX and reloads.
        drop(shared);
        let reloaded = shared_in(&cache);
        assert_eq!(reloaded.history_value().len(), 4);
        let (id4, _) = reloaded.apply_notify("App", 0, "", "four", "", &[], &hints, -1);
        assert_eq!(id4, 3);
    }

    #[test]
    fn oversized_nonregular_and_file_uri_images_are_handled_bounded() {
        let cache = temp_cache_dir("image-bounds");
        let shared = shared_in(&cache);

        let big_dir = temp_cache_dir("big-source");
        let big = big_dir.join("big.png");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(HISTORY_IMAGE_LIMIT + 1).unwrap();
        let mut big_hints: HashMap<String, OwnedValue> = HashMap::new();
        big_hints.insert("image-path".to_string(), str_hint(&big.to_string_lossy()));
        let (big_id, _) = shared.apply_notify("A", 0, "", "big", "", &[], &big_hints, -1);
        let big_record = shared
            .history_value()
            .into_iter()
            .find(|r| r.id == big_id)
            .unwrap();
        assert_eq!(
            big_record.image_path,
            big.to_string_lossy(),
            "oversized image keeps its reference instead of being copied"
        );
        let images_dir = history_images_dir(&cache);
        if let Ok(entries) = std::fs::read_dir(&images_dir) {
            assert_eq!(
                entries.flatten().count(),
                0,
                "no partial oversized copy remains"
            );
        }

        if Path::new("/dev/null").exists() {
            let mut dev_hints: HashMap<String, OwnedValue> = HashMap::new();
            dev_hints.insert("image-path".to_string(), str_hint("/dev/null"));
            let (dev_id, _) = shared.apply_notify("A", 0, "", "device", "", &[], &dev_hints, -1);
            let dev_record = shared
                .history_value()
                .into_iter()
                .find(|r| r.id == dev_id)
                .unwrap();
            assert_eq!(
                dev_record.image_path, "/dev/null",
                "non-regular files are never copied"
            );
        }

        let spaced_dir = temp_cache_dir("space-source");
        let spaced = spaced_dir.join("my shot.png");
        std::fs::write(&spaced, b"SPACED-PNG").unwrap();
        let encoded = spaced.to_string_lossy().replace(' ', "%20");
        let uri = format!("file://{encoded}");
        let mut uri_hints: HashMap<String, OwnedValue> = HashMap::new();
        uri_hints.insert("image-path".to_string(), str_hint(&uri));
        let (uri_id, _) = shared.apply_notify("A", 0, "", "uri", "", &[], &uri_hints, -1);
        let history_record = shared
            .history_value()
            .into_iter()
            .find(|r| r.id == uri_id)
            .unwrap();
        assert!(
            Path::new(&history_record.image_path).starts_with(&images_dir),
            "file:// URI is percent-decoded and copied: {}",
            history_record.image_path
        );
        assert_eq!(
            std::fs::read(&history_record.image_path).unwrap(),
            b"SPACED-PNG"
        );
        let live_record = shared
            .frame_value()
            .into_iter()
            .find(|r| r.id == uri_id)
            .unwrap();
        assert_eq!(
            live_record.image_path, uri,
            "live popup keeps original hint"
        );
    }

    #[test]
    fn images_are_cleaned_on_dismiss_replace_clear_and_eviction() {
        let cache = temp_cache_dir("image-cleanup");
        let source_dir = temp_cache_dir("cleanup-source");
        let png_source = source_dir.join("pic.png");
        let jpg_source = source_dir.join("pic.jpg");
        std::fs::write(&png_source, b"PNG").unwrap();
        std::fs::write(&jpg_source, b"JPG").unwrap();
        let mut png_hints: HashMap<String, OwnedValue> = HashMap::new();
        png_hints.insert(
            "image-path".to_string(),
            str_hint(&png_source.to_string_lossy()),
        );
        let mut jpg_hints: HashMap<String, OwnedValue> = HashMap::new();
        jpg_hints.insert(
            "image-path".to_string(),
            str_hint(&jpg_source.to_string_lossy()),
        );
        let shared = shared_in(&cache);
        let (id1, _) = shared.apply_notify("A", 0, "", "one", "", &[], &png_hints, -1);
        let (id2, _) = shared.apply_notify("A", 0, "", "two", "", &[], &png_hints, -1);
        let first = shared
            .history_value()
            .into_iter()
            .find(|r| r.id == id1)
            .unwrap()
            .image_path;
        let second = shared
            .history_value()
            .into_iter()
            .find(|r| r.id == id2)
            .unwrap()
            .image_path;
        assert_ne!(first, second);
        assert!(Path::new(&first).exists() && Path::new(&second).exists());

        assert!(
            shared.dismiss_record(id1),
            "dismiss also closed the live popup"
        );
        assert!(
            !Path::new(&first).exists(),
            "dismiss removes only its image"
        );
        assert!(Path::new(&second).exists(), "other history image remains");

        // Replacing the same id with a different extension removes the old copy.
        let (replaced, _) =
            shared.apply_notify("A", id2, "", "two updated", "", &[], &jpg_hints, -1);
        assert_eq!(replaced, id2);
        let replaced_path = shared
            .history_value()
            .into_iter()
            .find(|r| r.id == id2)
            .unwrap()
            .image_path;
        assert!(replaced_path.ends_with(".jpg"));
        assert!(
            !Path::new(&second).exists(),
            "replacement drops the old-extension copy"
        );
        assert!(Path::new(&replaced_path).exists());

        let _ = shared.clear_history();
        let images_dir = history_images_dir(&cache);
        assert!(
            !images_dir.exists()
                || std::fs::read_dir(&images_dir)
                    .map(|mut entries| entries.next().is_none())
                    .unwrap_or(true),
            "clear removes all owned history images"
        );

        // History cap eviction removes the oldest rows' image copies too.
        let evict_cache = temp_cache_dir("image-evict");
        let evict_shared = shared_in(&evict_cache);
        let mut last_id = 0;
        let mut first_id = 0;
        for i in 0..(HISTORY_LIMIT + 3) {
            let (id, _) = evict_shared.apply_notify(
                "A",
                0,
                "",
                &format!("evict-{i}"),
                "",
                &[],
                &png_hints,
                -1,
            );
            if i == 0 {
                first_id = id;
            }
            last_id = id;
        }
        let history = evict_shared.history_value();
        assert_eq!(history.len(), HISTORY_LIMIT);
        assert!(history.iter().all(|r| r.id != first_id));
        assert!(history.iter().any(|r| r.id == last_id));
        let kept_files = std::fs::read_dir(history_images_dir(&evict_cache))
            .unwrap()
            .flatten()
            .count();
        assert_eq!(
            kept_files, HISTORY_LIMIT,
            "eviction prunes old image copies and keeps one per live history row"
        );
    }

    #[test]
    fn qml_fallback_cache_format_loads_in_daemon() {
        let cache = temp_cache_dir("cross-format");
        let body = r#"{
            "version": 1,
            "nextId": 4,
            "entries": [{
                "id": 3,
                "appName": "Mail",
                "appIcon": "mail",
                "summary": "Hi",
                "body": "Body",
                "actions": [{"key": "default", "label": "Open"}],
                "urgency": 1,
                "category": "",
                "desktopEntry": "",
                "expireTimeout": -1,
                "transient": false,
                "imagePath": "",
                "soundName": "",
                "suppressSound": false,
                "arrivalMs": 3000
            }]
        }"#;
        std::fs::write(history_path(&cache), body).unwrap();
        let shared = shared_in(&cache);
        let history = shared.history_value();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].summary, "Hi");
        assert_eq!(history[0].actions[0].key, "default");
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id, _) = shared.apply_notify("A", 0, "", "next", "", &[], &hints, -1);
        assert_eq!(id, 4, "daemon continues ids after the QML writer's nextId");
    }

    #[test]
    fn socket_calls_expose_state_dismiss_invoke_and_clear() {
        let cache = temp_cache_dir("calls");
        let shared = shared_in(&cache);
        let daemon = Daemon::new();
        register_notification_calls(&daemon, &shared);
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify("A", 0, "", "one", "", &[], &hints, -1);
        let (id2, _) = shared.apply_notify("B", 0, "", "two", "", &[], &hints, -1);

        let state =
            daemon.calls.get("notifications.state").unwrap()(serde_json::json!({})).unwrap();
        assert_eq!(state["notifications"].as_array().unwrap().len(), 2);
        assert_eq!(state["history"].as_array().unwrap().len(), 2);

        daemon.calls.get("notifications.dismiss").unwrap()(serde_json::json!({"id": id1})).unwrap();
        assert_eq!(shared.history_value().len(), 1);
        shared.flush_history();
        let disk: PersistedHistory =
            serde_json::from_str(&std::fs::read_to_string(history_path(&cache)).unwrap()).unwrap();
        assert_eq!(disk.entries.len(), 1);

        assert!(shared.remove_record(id2).is_some());
        daemon.calls.get("notifications.invoke").unwrap()(
            serde_json::json!({"id": id2, "action": "default"}),
        )
        .unwrap();
        assert_eq!(shared.history_value().len(), 1);

        daemon.calls.get("notifications.clear").unwrap()(serde_json::json!({})).unwrap();
        assert!(shared.history_value().is_empty());
        shared.flush_history();
        let disk: PersistedHistory =
            serde_json::from_str(&std::fs::read_to_string(history_path(&cache)).unwrap()).unwrap();
        assert!(disk.entries.is_empty());
    }

    #[test]
    fn live_cap_eviction_clear_and_startup_prune_generated_root_images() {
        let cache = temp_cache_dir("live-cap-images");
        let shared = shared_in(&cache);
        let hints = image_data_hints();
        for i in 0..(HISTORY_LIMIT + 2) {
            shared.apply_notify("Photos", 0, "", &format!("shot-{i}"), "", &[], &hints, -1);
        }
        assert_eq!(shared.frame_value().len(), HISTORY_LIMIT);
        assert_eq!(
            generated_root_images(&cache).len(),
            HISTORY_LIMIT,
            "evicted live records must not leave cache-root PNGs behind"
        );
        for record in shared.frame_value() {
            assert!(shared.remove_record(record.id).is_some());
        }
        assert!(
            generated_root_images(&cache).is_empty(),
            "closing every live popup removes every generated root PNG"
        );
        let history_images = std::fs::read_dir(history_images_dir(&cache))
            .unwrap()
            .flatten()
            .count();
        assert_eq!(history_images, HISTORY_LIMIT);

        // A leftover generated file is pruned by clear, while a non-generated
        // user file in the cache root is never touched.
        make_orphan(&cache, "notif-424242.png");
        std::fs::write(cache.join("user-file.png"), b"keep").unwrap();
        let _ = shared.clear_history();
        assert!(
            !cache.join("notif-424242.png").exists(),
            "clear prunes orphan generated root images"
        );
        assert!(cache.join("user-file.png").exists());

        // Startup prune also removes stale generated root files but keeps one
        // referenced by a history row whose copy failed.
        let restart_cache = temp_cache_dir("startup-root-prune");
        let referenced = restart_cache.join("notif-77.png");
        std::fs::write(&referenced, b"REF").unwrap();
        make_orphan(&restart_cache, "notif-88.png");
        std::fs::write(restart_cache.join("other.png"), b"USER").unwrap();
        let persisted = format!(
            r#"{{"version":1,"nextId":90,"entries":[{{"id":77,"appName":"A","appIcon":"","summary":"s","body":"b","actions":[],"urgency":1,"expireTimeout":-1,"transient":false,"imagePath":"{}","arrivalMs":1}}]}}"#,
            referenced.to_string_lossy()
        );
        std::fs::write(history_path(&restart_cache), persisted).unwrap();
        let restarted = shared_in(&restart_cache);
        assert_eq!(restarted.history_value().len(), 1);
        assert!(referenced.exists(), "referenced root image is kept");
        assert!(
            !restart_cache.join("notif-88.png").exists(),
            "unreferenced generated root image is pruned at startup"
        );
        assert!(restart_cache.join("other.png").exists());
    }

    fn make_orphan(cache: &Path, name: &str) -> PathBuf {
        let path = cache.join(name);
        std::fs::write(&path, b"ORPHAN").unwrap();
        path
    }

    #[test]
    fn failed_history_copy_keeps_root_image_referenced_until_dismiss() {
        let cache = temp_cache_dir("copy-failure");
        // A regular file where history-images/ should be makes private_dir fail.
        std::fs::write(history_images_dir(&cache), b"not-a-directory").unwrap();
        let shared = shared_in(&cache);
        let hints = image_data_hints();
        let (id, _) = shared.apply_notify("Photos", 0, "", "shot", "", &[], &hints, -1);
        let live_path = shared.frame_value()[0].image_path.clone();
        assert_eq!(live_path, cache.join("notif-1.png").to_string_lossy());
        let history = shared.history_value();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].image_path, live_path);

        // Popup close must not unlink a root image history still points at.
        assert!(shared.remove_record(id).is_some());
        assert!(
            Path::new(&live_path).exists(),
            "close keeps a root image referenced by history"
        );

        // Restart keeps it too (referenced by persisted history), then dismiss
        // removes both the row and the owned root image.
        drop(shared);
        let restarted = shared_in(&cache);
        assert_eq!(restarted.history_value().len(), 1);
        assert!(Path::new(&live_path).exists());
        assert!(!restarted.dismiss_record(id));
        assert!(
            !Path::new(&live_path).exists(),
            "dismiss removes the now-unreferenced root image"
        );
    }

    #[test]
    fn atomic_private_write_keeps_existing_target_and_cleans_temp() {
        let dir = temp_cache_dir("atomic-write");
        let target = dir.join("image.png");
        std::fs::write(&target, b"OLD").unwrap();
        write_private_file_atomic(&target, b"NEW-CONTENT").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW-CONTENT");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "atomic writer leaves no temp files");

        // Renaming onto a directory fails; the pre-existing directory and its
        // contents survive and the temp file is cleaned up.
        let dir_target = dir.join("blocked");
        std::fs::create_dir(&dir_target).unwrap();
        std::fs::write(dir_target.join("sentinel"), b"KEEP").unwrap();
        assert!(write_private_file_atomic(&dir_target, b"NEW").is_err());
        assert_eq!(std::fs::read(dir_target.join("sentinel")).unwrap(), b"KEEP");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "failed atomic write cleans its temp file"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_and_symlink_image_sources_are_rejected_without_blocking() {
        let dir = temp_cache_dir("special-sources");
        let fifo = dir.join("pipe.png");
        if std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success())
        {
            let fifo_arg = fifo.to_string_lossy().into_owned();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let rejected = read_bounded_image(&fifo_arg).is_none();
                let _ = tx.send(rejected);
            });
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(2))
                    .expect("opening a FIFO image path must not block"),
                "FIFO image path is rejected"
            );
        }
        let real = dir.join("real.png");
        std::fs::write(&real, b"REAL").unwrap();
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(
            read_bounded_image(&link.to_string_lossy()).is_none(),
            "symlink image path is not followed"
        );
        assert!(read_bounded_image(&real.to_string_lossy()).is_some());
    }
}
