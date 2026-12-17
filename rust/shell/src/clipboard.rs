//! Clipboard history topic + calls (clipboard.go, clipboard_restore.go):
//! 100 entries newest-first, hash dedup promoting in place, 10 MiB per
//! entry, bounded image thumbnails, persisted index + payload files,
//! wl-copy to re-set the selection, wl-clip-persist to keep it alive,
//! and a weekly unstarred prune behind the clipboard.pruneWeekly key.
//!
//! DEVIATION (thumbnails): Go decodes images in-process
//! (png/jpeg/gif) and scales with nearest-neighbour. This crate has no
//! `image` dependency, so dimensions come from PNG/JPEG/GIF headers and
//! the scaled PNG is produced by an ffmpeg subprocess (`pipe:` in/out).
//! An undecodable image still degrades to a binary entry, as in Go.

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

#[path = "clipboard/clipwatch.rs"]
pub(crate) mod clipwatch;

pub(crate) const CLIP_MAX_ENTRIES: usize = 100;
pub(crate) const CLIP_MAX_ENTRY_BYTES: usize = 10 << 20;
pub(crate) const CLIP_MAX_STARRED_BYTES: i64 = 100 << 20;
pub(crate) const CLIP_TEXT_PREVIEW_LEN: usize = 200;
pub(crate) const CLIP_THUMBNAIL_SIZE: i64 = 512;
const CLIP_PERSIST_ENV: &str = "REDKU_CLIP_PERSIST";
const CLIP_PERSIST_BIN: &str = "wl-clip-persist";

static CLIP_STATE: Mutex<Option<Arc<ClipState>>> = Mutex::new(None);

pub(crate) fn set_global_clip(state: Arc<ClipState>) {
    *CLIP_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state);
}

pub(crate) fn global_clip() -> Option<Arc<ClipState>> {
    CLIP_STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ClipEntry {
    #[serde(rename = "id")]
    pub id: u64,
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "mime")]
    pub mime: String,
    #[serde(rename = "size")]
    pub size: i64,
    #[serde(rename = "preview", skip_serializing_if = "String::is_empty", default)]
    pub preview: String,
    #[serde(rename = "thumb", skip_serializing_if = "String::is_empty", default)]
    pub thumb_path: String,
    #[serde(rename = "thumbW", skip_serializing_if = "is_zero_i64", default)]
    pub thumb_w: i64,
    #[serde(rename = "thumbH", skip_serializing_if = "is_zero_i64", default)]
    pub thumb_h: i64,
    #[serde(rename = "w", skip_serializing_if = "is_zero_i64", default)]
    pub w: i64,
    #[serde(rename = "h", skip_serializing_if = "is_zero_i64", default)]
    pub h: i64,
    #[serde(rename = "starred")]
    pub starred: bool,
    #[serde(skip)]
    pub hash: u64,
    #[serde(skip)]
    pub ts: SystemTime,
    #[serde(skip)]
    pub thumb_bytes: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

impl ClipEntry {
    pub(crate) fn stored_bytes(&self) -> i64 {
        self.size + self.thumb_bytes
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct ClipStats {
    #[serde(rename = "items")]
    pub items: i64,
    #[serde(rename = "starred")]
    pub starred: i64,
    #[serde(rename = "bytes")]
    pub bytes: i64,
    #[serde(rename = "textBytes")]
    pub text_bytes: i64,
    #[serde(rename = "imageBytes")]
    pub image_bytes: i64,
    #[serde(rename = "otherBytes")]
    pub other_bytes: i64,
    #[serde(rename = "lastPrune", skip_serializing_if = "is_zero_i64", default)]
    pub last_prune: i64,
}

struct ClipInner {
    entries: Vec<ClipEntry>,
    next_id: u64,
    last_prune: Option<SystemTime>,
}

pub(crate) struct ClipState {
    topic: Option<Arc<StateTopic>>,
    cache_dir: PathBuf,
    state_dir: PathBuf,
    data_dir: PathBuf,
    inner: Mutex<ClipInner>,
}

#[derive(Debug, Deserialize, Serialize)]
struct PersistedClip {
    #[serde(rename = "nextID")]
    next_id: u64,
    #[serde(rename = "lastPrune", skip_serializing_if = "is_zero_i64", default)]
    last_prune: i64,
    #[serde(rename = "entries")]
    entries: Vec<PersistedEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
struct PersistedEntry {
    #[serde(rename = "id")]
    id: u64,
    #[serde(rename = "kind")]
    kind: String,
    #[serde(rename = "mime")]
    mime: String,
    #[serde(rename = "size")]
    size: i64,
    #[serde(rename = "preview", skip_serializing_if = "String::is_empty", default)]
    preview: String,
    #[serde(rename = "thumb", skip_serializing_if = "String::is_empty", default)]
    thumb_path: String,
    #[serde(rename = "thumbW", skip_serializing_if = "is_zero_i64", default)]
    thumb_w: i64,
    #[serde(rename = "thumbH", skip_serializing_if = "is_zero_i64", default)]
    thumb_h: i64,
    #[serde(rename = "w", skip_serializing_if = "is_zero_i64", default)]
    w: i64,
    #[serde(rename = "h", skip_serializing_if = "is_zero_i64", default)]
    h: i64,
    #[serde(rename = "thumbBytes", skip_serializing_if = "is_zero_i64", default)]
    thumb_bytes: i64,
    #[serde(
        rename = "starred",
        skip_serializing_if = "std::ops::Not::not",
        default
    )]
    starred: bool,
    #[serde(rename = "hash")]
    hash: u64,
    #[serde(rename = "ts")]
    ts: i64,
}

pub(crate) fn clip_cache_dir() -> PathBuf {
    base_from_env("XDG_CACHE_HOME", ".cache")
        .join("redku")
        .join("clipboard")
}

pub(crate) fn clip_state_dir() -> PathBuf {
    base_from_env("XDG_STATE_HOME", ".local/state")
        .join("redku")
        .join("clipboard")
}

fn base_from_env(var: &str, fallback: &str) -> PathBuf {
    match std::env::var(var) {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(fallback),
    }
}

fn unix_nanos(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

fn system_from_nanos(ns: i64) -> SystemTime {
    if ns <= 0 {
        SystemTime::UNIX_EPOCH
    } else {
        SystemTime::UNIX_EPOCH + Duration::from_nanos(ns as u64)
    }
}

impl ClipState {
    pub(crate) fn new(
        topic: Option<Arc<StateTopic>>,
        cache_dir: PathBuf,
        state_dir: PathBuf,
        data_dir: PathBuf,
    ) -> ClipState {
        ClipState {
            topic,
            cache_dir,
            state_dir,
            data_dir,
            inner: Mutex::new(ClipInner {
                entries: Vec::new(),
                next_id: 0,
                last_prune: None,
            }),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, ClipInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn index_path(&self) -> PathBuf {
        self.state_dir.join("index.json")
    }

    pub(crate) fn data_path(&self, hash: u64) -> PathBuf {
        self.data_dir.join(format!("{hash:016x}.bin"))
    }

    fn data_dir_enabled(&self) -> bool {
        !self.data_dir.as_os_str().is_empty()
    }

    #[allow(dead_code)]
    fn entries_len(&self) -> usize {
        self.lock_inner().entries.len()
    }

    #[allow(dead_code)]
    pub(crate) fn ids(&self) -> Vec<u64> {
        self.lock_inner().entries.iter().map(|e| e.id).collect()
    }

    pub(crate) fn write_data(&self, hash: u64, data: &[u8]) {
        if !self.data_dir_enabled() {
            return;
        }
        let p = self.data_path(hash);
        if p.exists() {
            return;
        }
        let mut tmp_os = p.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        if write_file_mode(&tmp, data, 0o600).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn persist_inner(&self, inner: &ClipInner) {
        if self.state_dir.as_os_str().is_empty() {
            return;
        }
        let entries: Vec<PersistedEntry> = inner
            .entries
            .iter()
            .map(|e| PersistedEntry {
                id: e.id,
                kind: e.kind.clone(),
                mime: e.mime.clone(),
                size: e.size,
                preview: e.preview.clone(),
                thumb_path: e.thumb_path.clone(),
                thumb_w: e.thumb_w,
                thumb_h: e.thumb_h,
                w: e.w,
                h: e.h,
                thumb_bytes: e.thumb_bytes,
                starred: e.starred,
                hash: e.hash,
                ts: unix_nanos(e.ts),
            })
            .collect();
        let doc = PersistedClip {
            next_id: inner.next_id,
            last_prune: inner
                .last_prune
                .map(|t| {
                    t.duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                })
                .unwrap_or(0),
            entries,
        };
        let bytes = match serde_json::to_vec(&doc) {
            Ok(b) => b,
            Err(_) => return,
        };
        let mut tmp_os = self.index_path().as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp = PathBuf::from(tmp_os);
        if write_file_mode(&tmp, &bytes, 0o600).is_ok() {
            let _ = std::fs::rename(&tmp, self.index_path());
        }
    }

    pub(crate) fn load(&self) {
        if self.state_dir.as_os_str().is_empty() {
            return;
        }
        let bytes = match std::fs::read(self.index_path()) {
            Ok(b) => b,
            Err(_) => return,
        };
        let doc: PersistedClip = match serde_json::from_slice(&bytes) {
            Ok(d) => d,
            Err(_) => return,
        };
        let mut inner = self.lock_inner();
        inner.next_id = doc.next_id;
        if doc.last_prune > 0 {
            inner.last_prune = Some(system_from_nanos(doc.last_prune * 1_000_000_000));
        }
        let mut keep: HashSet<u64> = HashSet::new();
        let mut thumbs: HashSet<String> = HashSet::new();
        let mut changed = false;
        let mut starred_bytes: i64 = 0;
        for pe in doc.entries {
            let data_file = self.data_path(pe.hash);
            let meta = match std::fs::metadata(&data_file) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.len() == 0 {
                continue;
            }
            if pe.kind != "text" && meta.len() as usize == CLIP_MAX_ENTRY_BYTES {
                let _ = std::fs::remove_file(&data_file);
                if !pe.thumb_path.is_empty() {
                    let _ = std::fs::remove_file(&pe.thumb_path);
                }
                changed = true;
                continue;
            }
            let mut e = ClipEntry {
                id: pe.id,
                kind: pe.kind.clone(),
                mime: pe.mime.clone(),
                size: pe.size,
                preview: pe.preview.clone(),
                thumb_path: pe.thumb_path.clone(),
                thumb_w: pe.thumb_w,
                thumb_h: pe.thumb_h,
                w: pe.w,
                h: pe.h,
                starred: pe.starred,
                hash: pe.hash,
                ts: system_from_nanos(pe.ts),
                thumb_bytes: pe.thumb_bytes,
            };
            if e.size <= 0 {
                e.size = meta.len() as i64;
                changed = true;
            }
            if !e.thumb_path.is_empty() {
                match std::fs::metadata(&e.thumb_path) {
                    Err(_) => {
                        e.thumb_path = String::new();
                        e.thumb_bytes = 0;
                        if e.kind == "image" {
                            e.kind = "binary".to_string();
                        }
                    }
                    Ok(tm) => {
                        if e.thumb_bytes == 0 {
                            e.thumb_bytes = tm.len() as i64;
                        }
                    }
                }
            }
            if e.starred {
                let n = starred_bytes + e.stored_bytes();
                if n <= CLIP_MAX_STARRED_BYTES {
                    starred_bytes = n;
                } else {
                    e.starred = false;
                    changed = true;
                }
            }
            if e.id > inner.next_id {
                inner.next_id = e.id;
            }
            keep.insert(pe.hash);
            if !e.thumb_path.is_empty() {
                if let Some(base) = Path::new(&e.thumb_path).file_name() {
                    thumbs.insert(base.to_string_lossy().to_string());
                }
            }
            inner.entries.push(e);
        }
        drop(inner);
        if self.data_dir_enabled() {
            if let Ok(files) = std::fs::read_dir(&self.data_dir) {
                for f in files.flatten() {
                    let name = f.file_name().to_string_lossy().to_string();
                    if let Some(stem) = name.strip_suffix(".bin") {
                        if let Ok(h) = u64::from_str_radix(stem, 16) {
                            if !keep.contains(&h) {
                                let _ = std::fs::remove_file(f.path());
                            }
                        }
                    }
                }
            }
        }
        {
            let cache_rd = if self.cache_dir.as_os_str().is_empty() {
                None
            } else {
                std::fs::read_dir(&self.cache_dir).ok()
            };
            if let Some(files) = cache_rd {
                for f in files.flatten() {
                    let name = f.file_name().to_string_lossy().to_string();
                    if name.ends_with(".png") && !thumbs.contains(&name) {
                        let _ = std::fs::remove_file(f.path());
                    }
                }
            }
        }
        if changed {
            let inner = self.lock_inner();
            self.persist_inner(&inner);
        }
    }

    pub(crate) fn publish(&self) {
        let Some(topic) = self.topic.clone() else {
            return;
        };
        let frame = {
            let inner = self.lock_inner();
            let value = serde_json::json!({ "entries": inner.entries });
            serde_json::to_vec(&value).unwrap_or_default()
        };
        if !frame.is_empty() {
            topic.publish(frame);
        }
    }

    fn starred_bytes(inner: &ClipInner) -> i64 {
        inner
            .entries
            .iter()
            .filter(|e| e.starred)
            .map(|e| e.stored_bytes())
            .sum()
    }

    #[allow(dead_code)]
    pub(crate) fn push_locked(&self, e: &mut ClipEntry) {
        let mut inner = self.lock_inner();
        if let Some(pos) = inner.entries.iter().position(|ex| ex.hash == e.hash) {
            let ex = inner.entries.remove(pos);
            e.id = ex.id;
            e.starred = ex.starred;
            inner.entries.insert(0, e.clone());
            return;
        }
        inner.next_id += 1;
        e.id = inner.next_id;
        inner.entries.insert(0, e.clone());
        if inner.entries.len() > CLIP_MAX_ENTRIES {
            self.drop_oldest_unstarred_locked(&mut inner);
        }
    }

    fn drop_oldest_unstarred_locked(&self, inner: &mut ClipInner) {
        let mut idx = None;
        for i in (0..inner.entries.len()).rev() {
            if !inner.entries[i].starred {
                idx = Some(i);
                break;
            }
        }
        let Some(i) = idx else { return };
        let old = inner.entries.remove(i);
        if !old.thumb_path.is_empty() {
            let _ = std::fs::remove_file(&old.thumb_path);
        }
        if self.data_dir_enabled() {
            let _ = std::fs::remove_file(self.data_path(old.hash));
        }
    }

    #[allow(dead_code)]
    pub(crate) fn promote_locked(&self, id: u64) -> bool {
        let mut inner = self.lock_inner();
        promote_in(&mut inner, id).is_some()
    }

    pub(crate) fn build_entry(&self, mime: &str, data: &[u8]) -> ClipEntry {
        let c = classify_clip(mime, data);
        let mut e = ClipEntry {
            id: 0,
            kind: c.kind,
            mime: mime.to_string(),
            size: data.len() as i64,
            preview: c.preview,
            thumb_path: String::new(),
            thumb_w: c.thumb_w,
            thumb_h: c.thumb_h,
            w: c.w,
            h: c.h,
            starred: false,
            hash: clip_hash(data),
            ts: SystemTime::now(),
            thumb_bytes: 0,
        };
        if let Some(thumb) = c.thumb {
            let p = self.cache_dir.join(format!("thumb-{:016x}.png", e.hash));
            if write_file_mode(&p, &thumb, 0o600).is_ok() {
                e.thumb_path = p.to_string_lossy().to_string();
                e.thumb_bytes = thumb.len() as i64;
            } else {
                e.kind = "binary".to_string();
                e.thumb_w = 0;
                e.thumb_h = 0;
                e.w = 0;
                e.h = 0;
            }
        }
        e
    }

    pub(crate) fn ingest(&self, mime: &str, data: &[u8]) {
        if data.is_empty() || data.len() > CLIP_MAX_ENTRY_BYTES {
            return;
        }
        let mut e = self.build_entry(mime, data);
        self.write_data(e.hash, data);
        {
            let mut inner = self.lock_inner();
            // pushLocked equivalent under the held lock.
            if let Some(pos) = inner.entries.iter().position(|ex| ex.hash == e.hash) {
                let ex = inner.entries.remove(pos);
                e.id = ex.id;
                e.starred = ex.starred;
                inner.entries.insert(0, e);
            } else {
                inner.next_id += 1;
                e.id = inner.next_id;
                inner.entries.insert(0, e);
                if inner.entries.len() > CLIP_MAX_ENTRIES {
                    self.drop_oldest_unstarred_locked(&mut inner);
                }
            }
            self.persist_inner(&inner);
        }
        self.publish();
    }

    pub(crate) fn star(&self, id: u64, starred: bool) -> Result<(), String> {
        let mut inner = self.lock_inner();
        let Some(pos) = inner.entries.iter().position(|e| e.id == id) else {
            return Err(format!("no clipboard entry {id}"));
        };
        let found = &inner.entries[pos];
        if starred
            && !found.starred
            && Self::starred_bytes(&inner) + found.stored_bytes() > CLIP_MAX_STARRED_BYTES
        {
            return Err(format!(
                "starred clipboard limit reached ({} MiB); unstar an item first",
                CLIP_MAX_STARRED_BYTES >> 20
            ));
        }
        inner.entries[pos].starred = starred;
        self.persist_inner(&inner);
        drop(inner);
        self.publish();
        Ok(())
    }

    pub(crate) fn copy(&self, id: u64) -> Result<(), String> {
        let (mime, payload) = {
            let mut inner = self.lock_inner();
            let Some(found) = inner.entries.iter().find(|e| e.id == id) else {
                return Err(format!("no clipboard entry {id}"));
            };
            let hash = found.hash;
            let mime = found.mime.clone();
            if !self.data_dir_enabled() {
                return Err(format!(
                    "open clipboard entry {id}: clipboard payload is not persisted"
                ));
            }
            let file = std::fs::File::open(self.data_path(hash)).map_err(|e| {
                format!(
                    "open clipboard entry {id}: open {}: {e}",
                    self.data_path(hash).display()
                )
            })?;
            promote_in(&mut inner, id);
            self.persist_inner(&inner);
            (mime, file)
        };
        self.publish();
        let mut child = std::process::Command::new("wl-copy")
            .args(["--type", &mime])
            .stdin(Stdio::from(payload))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        child.wait().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(crate) fn copy_file(&self, mime: &str, path: &str) -> Result<(), String> {
        let payload = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let meta = payload.metadata().map_err(|e| e.to_string())?;
        if meta.len() == 0 {
            return Err(format!("clip-copy: empty file {path}"));
        }
        let mut child = std::process::Command::new("wl-copy")
            .args(["--type", mime])
            .stdin(Stdio::from(payload))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        child.wait().map_err(|e| e.to_string())?;
        if meta.len() as usize <= CLIP_MAX_ENTRY_BYTES {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            self.ingest(mime, &data);
        }
        Ok(())
    }

    pub(crate) fn del(&self, id: u64) {
        let mut inner = self.lock_inner();
        if let Some(pos) = inner.entries.iter().position(|e| e.id == id) {
            let old = inner.entries.remove(pos);
            if !old.thumb_path.is_empty() {
                let _ = std::fs::remove_file(&old.thumb_path);
            }
            if self.data_dir_enabled() {
                let _ = std::fs::remove_file(self.data_path(old.hash));
            }
        }
        self.persist_inner(&inner);
        drop(inner);
        self.publish();
    }

    pub(crate) fn clear(&self) {
        let mut inner = self.lock_inner();
        let old_entries = std::mem::take(&mut inner.entries);
        let mut kept: Vec<ClipEntry> = Vec::new();
        for e in old_entries {
            if e.starred {
                kept.push(e);
                continue;
            }
            if !e.thumb_path.is_empty() {
                let _ = std::fs::remove_file(&e.thumb_path);
            }
            if self.data_dir_enabled() {
                let _ = std::fs::remove_file(self.data_path(e.hash));
            }
        }
        inner.entries = kept;
        self.persist_inner(&inner);
        drop(inner);
        self.publish();
    }

    pub(crate) fn stats(&self) -> ClipStats {
        let inner = self.lock_inner();
        let mut st = ClipStats {
            items: inner.entries.len() as i64,
            starred: 0,
            bytes: 0,
            text_bytes: 0,
            image_bytes: 0,
            other_bytes: 0,
            last_prune: inner
                .last_prune
                .map(|t| {
                    t.duration_since(SystemTime::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                })
                .unwrap_or(0),
        };
        for e in &inner.entries {
            let n = e.stored_bytes();
            st.bytes += n;
            if e.starred {
                st.starred += 1;
            }
            match e.kind.as_str() {
                "text" => st.text_bytes += n,
                "image" => st.image_bytes += n,
                _ => st.other_bytes += n,
            }
        }
        st
    }

    pub(crate) fn prune_if_due(&self, on: bool, now: SystemTime) -> bool {
        if !on {
            return false;
        }
        {
            let mut inner = self.lock_inner();
            match inner.last_prune {
                None => {
                    inner.last_prune = Some(now);
                    self.persist_inner(&inner);
                    return false;
                }
                Some(last) => {
                    if now.duration_since(last).unwrap_or(Duration::ZERO)
                        < Duration::from_secs(7 * 24 * 3600)
                    {
                        return false;
                    }
                    inner.last_prune = Some(now);
                }
            }
        }
        self.clear();
        true
    }
}

fn promote_in(inner: &mut ClipInner, id: u64) -> Option<()> {
    let pos = inner.entries.iter().position(|e| e.id == id)?;
    let mut e = inner.entries.remove(pos);
    e.ts = SystemTime::now();
    inner.entries.insert(0, e);
    Some(())
}

pub(crate) fn write_file_mode(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(mode)
        .open(path)?;
    f.write_all(data)
}

pub(crate) fn clip_hash(data: &[u8]) -> u64 {
    // FNV-1a 64.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn next_rune(b: &[u8]) -> (char, usize) {
    if b.is_empty() {
        return ('\u{fffd}', 0);
    }
    if b[0] < 0x80 {
        return (b[0] as char, 1);
    }
    for len in 2..=4usize {
        if b.len() >= len {
            if let Ok(s) = std::str::from_utf8(&b[..len]) {
                let mut chars = s.chars();
                if let (Some(c), None) = (chars.next(), chars.next()) {
                    return (c, len);
                }
            }
        }
    }
    ('\u{fffd}', 1)
}

pub(crate) fn truncate_bytes_runes(data: &[u8], n: usize) -> String {
    let mut out = String::new();
    let mut rest = data;
    for _ in 0..n {
        if rest.is_empty() {
            break;
        }
        let (c, size) = next_rune(rest);
        out.push(c);
        rest = &rest[size..];
    }
    out
}

pub(crate) struct Classified {
    pub kind: String,
    pub preview: String,
    pub thumb: Option<Vec<u8>>,
    pub thumb_w: i64,
    pub thumb_h: i64,
    pub w: i64,
    pub h: i64,
}

pub(crate) fn classify_clip(mime: &str, data: &[u8]) -> Classified {
    if mime.starts_with("text/") {
        return Classified {
            kind: "text".to_string(),
            preview: truncate_bytes_runes(data, CLIP_TEXT_PREVIEW_LEN),
            thumb: None,
            thumb_w: 0,
            thumb_h: 0,
            w: 0,
            h: 0,
        };
    }
    if mime.starts_with("image/") {
        if let Some((thumb, tw, th, sw, sh)) = thumbnail_png(data, CLIP_THUMBNAIL_SIZE) {
            return Classified {
                kind: "image".to_string(),
                preview: String::new(),
                thumb: Some(thumb),
                thumb_w: tw,
                thumb_h: th,
                w: sw,
                h: sh,
            };
        }
    }
    Classified {
        kind: "binary".to_string(),
        preview: String::new(),
        thumb: None,
        thumb_w: 0,
        thumb_h: 0,
        w: 0,
        h: 0,
    }
}

pub(crate) fn fit_box(w: i64, h: i64, max: i64) -> (i64, i64) {
    if w <= max && h <= max {
        return (w, h);
    }
    if w >= h {
        let nh = (max * h / w).max(1);
        return (max, nh);
    }
    let nw = (max * w / h).max(1);
    (nw, max)
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn be16(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
}

/// Source dimensions for the formats Go's image.Decode accepts here
/// (png/jpeg/gif), read from the headers.
pub(crate) fn image_dims(data: &[u8]) -> Option<(i64, i64)> {
    // PNG
    if data.len() >= 24 && &data[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = be32(data, 16)? as i64;
        let h = be32(data, 20)? as i64;
        return Some((w, h));
    }
    // GIF
    if data.len() >= 10 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        let w = le16(data, 6)? as i64;
        let h = le16(data, 8)? as i64;
        return Some((w, h));
    }
    // JPEG: walk segments to SOF0/1/2.
    if data.len() >= 4 && data[0] == 0xff && data[1] == 0xd8 {
        let mut i = 2usize;
        while i + 9 < data.len() {
            if data[i] != 0xff {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            if matches!(marker, 0xc0..=0xc2) {
                let h = be16(data, i + 5)? as i64;
                let w = be16(data, i + 7)? as i64;
                return Some((w, h));
            }
            if marker == 0xd8 || (0xd0..=0xd9).contains(&marker) || marker == 0x01 {
                i += 2;
                continue;
            }
            let seg_len = be16(data, i + 2).unwrap_or(0) as usize;
            if seg_len < 2 {
                return None;
            }
            i += 2 + seg_len;
        }
    }
    None
}

pub(crate) fn thumbnail_png(data: &[u8], max: i64) -> Option<(Vec<u8>, i64, i64, i64, i64)> {
    let (sw, sh) = image_dims(data)?;
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let (nw, nh) = fit_box(sw, sh, max);
    let mut child = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-i",
            "pipe:0",
            "-vf",
            &format!("scale={nw}:{nh}"),
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let owned = data.to_vec();
    std::thread::spawn(move || {
        let _ = stdin.write_all(&owned);
    });
    let out = child.wait_with_output().ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    Some((out.stdout, nw, nh, sw, sh))
}

pub(crate) fn browser_internal_mime(t: &str) -> bool {
    t.starts_with("chromium/x-")
}

pub(crate) fn pick_best_mime(offered: &[String]) -> String {
    let mut usable: Vec<&str> = Vec::new();
    for t in offered {
        if !browser_internal_mime(t) {
            usable.push(t.as_str());
        }
    }
    for t in [
        "text/plain;charset=utf-8",
        "text/plain",
        "UTF8_STRING",
        "STRING",
        "TEXT",
    ] {
        if usable.contains(&t) {
            return t.to_string();
        }
    }
    for t in ["image/png", "image/jpeg", "image/bmp", "image/tiff"] {
        if usable.contains(&t) {
            return t.to_string();
        }
    }
    usable.first().map(|s| s.to_string()).unwrap_or_default()
}

// --- selection keeper (wl-clip-persist) -------------------------------------------

mod kill_ffi {
    #[allow(non_camel_case_types)]
    pub type c_int = i32;
    extern "C" {
        pub fn kill(pid: c_int, sig: c_int) -> c_int;
        pub fn prctl(option: c_int, ...) -> c_int;
    }
}

const SIGKILL: i32 = 9;

pub(crate) fn is_clip_persist_cmdline(argv: &[String]) -> bool {
    argv.iter().any(|a| {
        Path::new(a)
            .file_name()
            .map(|n| n == CLIP_PERSIST_BIN)
            .unwrap_or(false)
    })
}

fn reap_stray_clip_persist() {
    let me = std::process::id() as i32;
    let entries = match std::fs::read_dir("/proc") {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(raw) = std::fs::read(format!("/proc/{name}/cmdline")) else {
            continue;
        };
        let argv: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|p| String::from_utf8_lossy(p).to_string())
            .collect();
        if !is_clip_persist_cmdline(&argv) {
            continue;
        }
        let Ok(env_raw) = std::fs::read(format!("/proc/{name}/environ")) else {
            continue;
        };
        if !String::from_utf8_lossy(&env_raw).contains(&format!("{CLIP_PERSIST_ENV}=1")) {
            continue;
        }
        unsafe {
            kill_ffi::kill(pid, SIGKILL);
        }
    }
}

pub(crate) fn keep_selection_loop() {
    reap_stray_clip_persist();
    loop {
        let mut cmd = std::process::Command::new(CLIP_PERSIST_BIN);
        cmd.args(["--clipboard", "regular"])
            .env(CLIP_PERSIST_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        use std::os::unix::process::CommandExt;
        // SAFETY: prctl(PR_SET_PDEATHSIG=1, SIGKILL) in the child only.
        unsafe {
            cmd.pre_exec(|| {
                if kill_ffi::prctl(1, SIGKILL) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        match cmd.spawn() {
            Err(_) => return, // not installed; the copy keeps the old lifetime
            Ok(mut child) => {
                let _ = child.wait();
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

// --- restore on start (clipboard_restore.go) ---------------------------------------

const CLIP_SESSION_FILE: &str = "redku-clip-session";

pub(crate) fn clip_session_key() -> String {
    let sock = match std::env::var("WAYLAND_DISPLAY") {
        Ok(s) if !s.is_empty() => s,
        _ => return String::new(),
    };
    let path = if Path::new(&sock).is_absolute() {
        PathBuf::from(&sock)
    } else {
        match std::env::var("XDG_RUNTIME_DIR") {
            Ok(d) if !d.is_empty() => PathBuf::from(d).join(&sock),
            _ => return String::new(),
        }
    };
    match std::fs::metadata(&path) {
        Ok(m) => format!("{}:{}.{}", m.ino(), m.ctime(), m.ctime_nsec()),
        Err(_) => String::new(),
    }
}

pub(crate) fn clip_session_path() -> PathBuf {
    match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d).join(CLIP_SESSION_FILE),
        _ => PathBuf::new(),
    }
}

pub(crate) fn should_restore_selection(
    recorded: &str,
    current: &str,
    have_entry: bool,
    selection_empty: &dyn Fn() -> bool,
) -> bool {
    // Asked last: selectionEmpty spawns wl-paste.
    !current.is_empty() && recorded == current && have_entry && selection_empty()
}

pub(crate) fn selection_empty() -> bool {
    let mut child = match std::process::Command::new("wl-paste")
        .args(["--list-types"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code() == Some(1),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
}

impl ClipState {
    pub(crate) fn restore_selection(&self) {
        let path = clip_session_path();
        let current = clip_session_key();
        if path.as_os_str().is_empty() || current.is_empty() {
            return;
        }
        let recorded = std::fs::read_to_string(&path).unwrap_or_default();
        let (mime, hash, have_entry) = {
            let inner = self.lock_inner();
            match inner.entries.first() {
                Some(e) => (e.mime.clone(), e.hash, e.size > 0),
                None => (String::new(), 0, false),
            }
        };
        if should_restore_selection(&recorded, &current, have_entry, &selection_empty)
            && self.data_dir_enabled()
        {
            if let Ok(payload) = std::fs::File::open(self.data_path(hash)) {
                let _ = std::process::Command::new("wl-copy")
                    .args(["--type", &mime])
                    .stdin(Stdio::from(payload))
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let _ = write_file_mode(&path, current.as_bytes(), 0o600);
    }
}

// --- registration ---------------------------------------------------------------------

fn mkdir_0700(path: &Path) {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    let _ = builder.create(path);
}

pub fn register(daemon: &Daemon) {
    let cache = clip_cache_dir();
    mkdir_0700(&cache);
    let state_dir = clip_state_dir();
    let data_dir = state_dir.join("data");
    mkdir_0700(&data_dir);
    let topic = daemon.register_topic("clipboard");
    let state = Arc::new(ClipState::new(Some(topic), cache, state_dir, data_dir));
    state.load();
    set_global_clip(Arc::clone(&state));
    state.publish();

    let copy_state = Arc::clone(&state);
    daemon.register_call("clipboard.copy", move |args: serde_json::Value| {
        let entry = args.get("entry").and_then(|v| v.as_u64()).unwrap_or(0);
        copy_state.copy(entry)?;
        Ok(serde_json::Value::Null)
    });
    let del_state = Arc::clone(&state);
    daemon.register_call("clipboard.delete", move |args: serde_json::Value| {
        let entry = args.get("entry").and_then(|v| v.as_u64()).unwrap_or(0);
        del_state.del(entry);
        Ok(serde_json::Value::Null)
    });
    let clear_state = Arc::clone(&state);
    daemon.register_call("clipboard.clear", move |_args: serde_json::Value| {
        clear_state.clear();
        Ok(serde_json::Value::Null)
    });
    let star_state = Arc::clone(&state);
    daemon.register_call("clipboard.star", move |args: serde_json::Value| {
        let entry = args.get("entry").and_then(|v| v.as_u64()).unwrap_or(0);
        let starred = args
            .get("starred")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        star_state.star(entry, starred)?;
        Ok(serde_json::Value::Null)
    });
    let stats_state = Arc::clone(&state);
    daemon.register_call("clipboard.stats", move |_args: serde_json::Value| {
        Ok(serde_json::to_value(stats_state.stats()).unwrap_or(serde_json::Value::Null))
    });

    let restore_state = Arc::clone(&state);
    std::thread::spawn(move || restore_state.restore_selection());
    clipwatch::start_watch(Arc::clone(&state));
    std::thread::spawn(keep_selection_loop);
    let prune_state = Arc::clone(&state);
    let quit = daemon.quit_receiver();
    std::thread::spawn(move || {
        let mut last_check = std::time::Instant::now() - Duration::from_secs(901);
        loop {
            if *quit.borrow() {
                return;
            }
            if last_check.elapsed() >= Duration::from_secs(900) {
                last_check = std::time::Instant::now();
                let on = crate::settings::bool_at_global("clipboard.pruneWeekly");
                prune_state.prune_if_due(on, SystemTime::now());
            }
            // Sleep until the next due prune instead of waking every
            // second to re-check the same condition. The thread is
            // detached (handle dropped); process exit does not join it.
            let due_in = Duration::from_secs(900).saturating_sub(last_check.elapsed());
            std::thread::sleep(due_in);
        }
    });
}

/// The `clip-copy <mime> <path>` socket verb (clipboard.go clipCopy).
pub fn clip_copy(_daemon: &Daemon, cmd: &str) -> String {
    let Some(state) = global_clip() else {
        return "err clipboard not running".to_string();
    };
    let mut fields = cmd.splitn(3, ' ');
    let _verb = fields.next();
    let mime = fields.next().unwrap_or("");
    let path = fields.next().unwrap_or("");
    if mime.is_empty() || path.is_empty() {
        return "err clip-copy: usage clip-copy <mime> <path>".to_string();
    }
    match state.copy_file(mime, path) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err clip-copy: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::clipwatch::*;
    use super::*;
    use crate::settings::test_support::*;
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    fn bare_state() -> ClipState {
        ClipState::new(None, PathBuf::new(), PathBuf::new(), PathBuf::new())
    }

    fn persisted_state() -> (TempDir, TempDir, ClipState) {
        let dir = temp_dir("clipstate");
        let cache = temp_dir("clipcache");
        let state = ClipState::new(
            None,
            cache.path().to_path_buf(),
            dir.path().to_path_buf(),
            dir.join("data"),
        );
        std::fs::create_dir_all(dir.join("data")).unwrap();
        (dir, cache, state)
    }

    fn reload_state(dir: &TempDir, cache: &TempDir) -> ClipState {
        ClipState::new(
            None,
            cache.path().to_path_buf(),
            dir.path().to_path_buf(),
            dir.join("data"),
        )
    }

    fn entry(hash: u64, preview: &str) -> ClipEntry {
        let mut e = bare_entry(hash);
        e.preview = preview.to_string();
        e
    }

    fn bare_entry(hash: u64) -> ClipEntry {
        ClipEntry {
            id: 0,
            kind: "text".to_string(),
            mime: "text/plain".to_string(),
            size: 0,
            preview: String::new(),
            thumb_path: String::new(),
            thumb_w: 0,
            thumb_h: 0,
            w: 0,
            h: 0,
            starred: false,
            hash,
            ts: SystemTime::now(),
            thumb_bytes: 0,
        }
    }

    #[test]
    fn clipboard_history_rules() {
        let s = bare_state();
        for (i, h) in [100u64, 200, 300].iter().enumerate() {
            let mut e = entry(*h, &format!("e{i}"));
            s.push_locked(&mut e);
        }
        assert_eq!(s.ids(), vec![3, 2, 1]);
        let mut dup = entry(100, "dup");
        s.push_locked(&mut dup);
        assert_eq!(s.ids(), vec![1, 3, 2]);
        assert_eq!(s.lock_inner().entries[0].preview, "dup");
        // Cap drops oldest.
        let s = bare_state();
        let n = CLIP_MAX_ENTRIES + 5;
        for i in 0..n {
            let mut e = bare_entry(1000 + i as u64);
            s.push_locked(&mut e);
        }
        let inner = s.lock_inner();
        assert_eq!(inner.entries.len(), CLIP_MAX_ENTRIES);
        assert_eq!(inner.entries[0].id, n as u64);
        assert_eq!(inner.entries[inner.entries.len() - 1].id, 6);
    }

    #[test]
    fn clipboard_promote() {
        let s = bare_state();
        for h in [10u64, 20, 30] {
            let mut e = bare_entry(h);
            s.push_locked(&mut e);
        }
        assert!(s.promote_locked(1));
        assert_eq!(s.ids(), vec![1, 3, 2]);
        assert!(!s.promote_locked(99));
    }

    #[test]
    fn clipboard_classify() {
        let c = classify_clip("text/plain", &vec![b'a'; 250]);
        assert_eq!(c.kind, "text");
        assert_eq!(c.preview.chars().count(), CLIP_TEXT_PREVIEW_LEN);
        assert!(c.thumb.is_none());
        // PNG: needs ffmpeg for the thumbnail half; dims are header-read.
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok()
        {
            let png = solid_png(8, 4, 200, 30, 30);
            let c = classify_clip("image/png", &png);
            assert_eq!(c.kind, "image", "{:?}", c.kind);
            assert!(c.thumb.is_some());
            assert_eq!((c.thumb_w, c.thumb_h, c.w, c.h), (8, 4, 8, 4));
        }
        let c = classify_clip("image/png", b"not a png");
        assert_eq!(c.kind, "binary");
        assert!(c.thumb.is_none());
        let c = classify_clip("application/pdf", b"%PDF");
        assert_eq!(c.kind, "binary");
    }

    #[test]
    fn clipboard_pick_best_mime() {
        let cases: Vec<(Vec<String>, &str)> = vec![
            (
                vec![
                    "text/html".into(),
                    "text/plain".into(),
                    "text/plain;charset=utf-8".into(),
                ],
                "text/plain;charset=utf-8",
            ),
            (vec!["text/html".into(), "text/plain".into()], "text/plain"),
            (
                vec!["image/bmp".into(), "STRING".into(), "TEXT".into()],
                "STRING",
            ),
            (vec!["image/bmp".into(), "image/png".into()], "image/png"),
            (vec!["image/tiff".into(), "image/jpeg".into()], "image/jpeg"),
            (vec!["application/x-thing".into()], "application/x-thing"),
            (vec!["chromium/x-internal-source-rfh-token".into()], ""),
            (vec!["chromium/x-source-url".into()], ""),
            (vec!["chromium/x-web-custom-data".into()], ""),
            (
                vec!["chromium/x-source-url".into(), "image/png".into()],
                "image/png",
            ),
            (
                vec!["chromium/x-source-url".into(), "text/plain".into()],
                "text/plain",
            ),
            (
                vec![
                    "chromium/x-source-url".into(),
                    "chromium/x-internal-source-rfh-token".into(),
                ],
                "",
            ),
            (
                vec![
                    "chromium/x-internal-source-rfh-token".into(),
                    "image/png".into(),
                ],
                "image/png",
            ),
            (vec![], ""),
        ];
        for (offered, want) in cases {
            assert_eq!(pick_best_mime(&offered), want, "{offered:?}");
        }
    }

    #[test]
    fn clipboard_ingest_size_rules() {
        let s = bare_state();
        s.ingest("text/plain", &[]);
        s.ingest("text/plain", &vec![b'a'; CLIP_MAX_ENTRY_BYTES + 1]);
        assert_eq!(s.entries_len(), 0);
    }

    #[test]
    fn clipboard_copy_file_oversized() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let bin = temp_dir("clipbin");
        let stdin_dir = temp_dir("clipstdin");
        let len_dir = temp_dir("cliplen");
        let hash_dir = temp_dir("cliphash");
        let stdin_path = stdin_dir.join("stdin");
        let length_path = len_dir.join("length");
        let hash_path = hash_dir.join("hash");
        write_shim(
            bin.path(),
            "wl-copy",
            "cat > \"$CLIP_COPY_STDIN\"\nwc -c < \"$CLIP_COPY_STDIN\" > \"$CLIP_COPY_LENGTH\"\nsha256sum \"$CLIP_COPY_STDIN\" > \"$CLIP_COPY_HASH\"",
        );
        env.prepend_path(bin.path());
        env.set("CLIP_COPY_STDIN", stdin_path.to_str().unwrap());
        env.set("CLIP_COPY_LENGTH", length_path.to_str().unwrap());
        env.set("CLIP_COPY_HASH", hash_path.to_str().unwrap());
        let data = vec![b'x'; CLIP_MAX_ENTRY_BYTES + 19];
        // Build the same repeating "complete-selection-" payload length-wise.
        let mut expected = Vec::new();
        while expected.len() < data.len() {
            expected.extend_from_slice(b"complete-selection-");
        }
        expected.truncate(data.len());
        let img_dir = temp_dir("clipimg");
        let path = img_dir.join("capture.png");
        write_file_bytes(&path, &expected);
        let s = bare_state();
        s.copy_file("image/png", &path.to_string_lossy()).unwrap();
        let length = std::fs::read_to_string(&length_path).unwrap();
        assert_eq!(length.trim(), expected.len().to_string());
        assert_eq!(s.entries_len(), 0, "oversized selection was stored");
    }

    #[test]
    fn clipboard_load_drops_cap_length_image() {
        let (dir, cache, legacy) = persisted_state();
        let data = vec![0x89u8; CLIP_MAX_ENTRY_BYTES];
        let hash = clip_hash(&data);
        let thumb_path = cache.join("thumb-legacy.png");
        write_file_bytes(&thumb_path, b"thumb");
        {
            let mut inner = legacy.lock_inner();
            let mut e = bare_entry(hash);
            e.id = 1;
            e.kind = "image".into();
            e.mime = "image/png".into();
            e.size = data.len() as i64;
            e.thumb_path = thumb_path.to_string_lossy().to_string();
            inner.entries.push(e);
            inner.next_id = 1;
            legacy.persist_inner(&inner);
        }
        legacy.write_data(hash, &data);
        let loaded = reload_state(&dir, &cache);
        loaded.load();
        assert_eq!(loaded.entries_len(), 0);
        assert!(!legacy.data_path(hash).exists());
        assert!(!thumb_path.exists());
    }

    #[test]
    fn clipboard_truncate_runes() {
        assert_eq!(truncate_bytes_runes("héllo".as_bytes(), 3), "hél");
        assert_eq!(truncate_bytes_runes(b"hi", 5), "hi");
    }

    #[test]
    fn clipboard_persistence() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let (dir, cache, s) = persisted_state();
        let image_data = solid_png(1205, 417, 90, 120, 200);
        s.ingest("image/png", &image_data);
        {
            let inner = s.lock_inner();
            let e = &inner.entries[0];
            assert_eq!((e.w, e.h), (1205, 417), "source size");
            assert_eq!((e.thumb_w, e.thumb_h), (512, 177), "thumbnail size");
        }
        s.ingest("text/plain", b"hello");
        s.ingest("text/plain", b"world");
        let s2 = reload_state(&dir, &cache);
        s2.load();
        {
            let inner = s2.lock_inner();
            assert_eq!(inner.entries.len(), 3);
            assert_eq!(inner.entries[0].preview, "world");
            let payload = std::fs::read(s2.data_path(inner.entries[0].hash)).unwrap();
            assert_eq!(payload, b"world");
            let img = &inner.entries[2];
            assert_eq!((img.w, img.h), (1205, 417));
            assert_eq!((img.thumb_w, img.thumb_h), (512, 177));
            assert_eq!(inner.next_id, s.lock_inner().next_id);
        }
    }

    #[test]
    fn clipboard_copy_reads_payload_from_disk() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let (dir, cache, s) = persisted_state();
        let bin = temp_dir("copybin");
        let copied_dir = temp_dir("copieddir");
        let copied = copied_dir.join("copied");
        write_shim(bin.path(), "wl-copy", "cat > \"$CLIP_COPY_STDIN\"");
        env.prepend_path(bin.path());
        env.set("CLIP_COPY_STDIN", copied.to_str().unwrap());
        s.ingest("text/plain", b"from disk");
        s.ingest("text/plain", b"newer");
        s.copy(1).unwrap();
        assert_eq!(std::fs::read(&copied).unwrap(), b"from disk");
        assert_eq!(s.ids(), vec![1, 2]);
        let _ = (dir, cache);
    }

    #[test]
    fn clipboard_star_persistence_and_duplicate() {
        let (dir, cache, s) = persisted_state();
        s.ingest("text/plain", b"keep");
        s.ingest("text/plain", b"junk");
        s.star(1, true).unwrap();
        let s2 = reload_state(&dir, &cache);
        s2.load();
        {
            let inner = s2.lock_inner();
            let keep = inner.entries.iter().find(|e| e.preview == "keep").unwrap();
            let junk = inner.entries.iter().find(|e| e.preview == "junk").unwrap();
            assert!(keep.starred);
            assert!(!junk.starred);
        }
        // Duplicate of starred content keeps the star.
        let s = bare_state();
        let mut e = entry(100, "keep");
        s.push_locked(&mut e);
        s.star(1, true).unwrap();
        let mut e2 = entry(100, "keep-again");
        s.push_locked(&mut e2);
        let inner = s.lock_inner();
        assert_eq!(inner.entries.len(), 1);
        assert!(inner.entries[0].starred);
        assert_eq!(inner.entries[0].id, 1);
    }

    #[test]
    fn clipboard_star_toggle_and_budget() {
        let s = bare_state();
        let mut e = entry(1, "a");
        s.push_locked(&mut e);
        s.star(1, true).unwrap();
        assert!(s.lock_inner().entries[0].starred);
        s.star(1, false).unwrap();
        assert!(!s.lock_inner().entries[0].starred);
        assert!(s.star(999, true).is_err());
        // Byte budget: 60 MiB + 50 MiB > 100 MiB.
        let s = bare_state();
        let mut a = bare_entry(1);
        a.size = 60 << 20;
        s.push_locked(&mut a);
        let mut b = bare_entry(2);
        b.size = 50 << 20;
        s.push_locked(&mut b);
        s.star(1, true).unwrap();
        let err = s.star(2, true).unwrap_err();
        assert!(err.contains("unstar an item first"), "{err}");
        // ids: newest first -> entries[0] is id 2, not starred.
        assert!(!s.lock_inner().entries[0].starred);
        s.star(1, false).unwrap();
        s.star(2, true).unwrap();
    }

    #[test]
    fn clipboard_load_keeps_newest_stars() {
        let (dir, cache, s) = persisted_state();
        // Seed three starred entries newest-first with 40 MiB sizes; only
        // the two newest fit the 100 MiB budget (2*40 <= 100 < 3*40).
        {
            let mut inner = s.lock_inner();
            for i in 1..=3u64 {
                let data = vec![i as u8];
                let hash = clip_hash(&data);
                s.write_data(hash, &data);
                let mut e = bare_entry(hash);
                e.id = i;
                e.kind = "binary".into();
                e.mime = "application/octet-stream".into();
                e.size = 40 << 20;
                e.starred = true;
                e.ts = SystemTime::UNIX_EPOCH + Duration::from_secs(i);
                inner.entries.insert(0, e);
                inner.next_id = i;
            }
            s.persist_inner(&inner);
        }
        let loaded = reload_state(&dir, &cache);
        loaded.load();
        let inner = loaded.lock_inner();
        assert_eq!(inner.entries.len(), 3);
        assert!(inner.entries[0].starred && inner.entries[1].starred && !inner.entries[2].starred);
        for e in &inner.entries {
            assert!(
                loaded.data_path(e.hash).exists(),
                "payload for {} removed",
                e.id
            );
        }
    }

    #[test]
    fn clipboard_clear_preserves_starred() {
        let (_dir, _cache, s) = persisted_state();
        s.ingest("text/plain", b"keep");
        s.ingest("text/plain", b"drop");
        let (keep_hash, drop_hash) = {
            let inner = s.lock_inner();
            let keep = inner
                .entries
                .iter()
                .find(|e| e.preview == "keep")
                .unwrap()
                .hash;
            let drop = inner
                .entries
                .iter()
                .find(|e| e.preview == "drop")
                .unwrap()
                .hash;
            (keep, drop)
        };
        s.star(1, true).unwrap();
        s.clear();
        {
            let inner = s.lock_inner();
            assert_eq!(inner.entries.len(), 1);
            assert_eq!(inner.entries[0].preview, "keep");
            assert!(inner.entries[0].starred);
        }
        assert!(s.data_path(keep_hash).exists());
        assert!(!s.data_path(drop_hash).exists());
    }

    #[test]
    fn clipboard_overflow_spares_starred() {
        let s = bare_state();
        for i in 0..CLIP_MAX_ENTRIES {
            let mut e = bare_entry(i as u64 + 1);
            s.push_locked(&mut e);
        }
        s.star(1, true).unwrap();
        for i in 0..5 {
            let mut e = bare_entry(1000 + i);
            s.push_locked(&mut e);
        }
        {
            let inner = s.lock_inner();
            assert_eq!(inner.entries.len(), CLIP_MAX_ENTRIES);
            assert!(inner.entries.iter().any(|e| e.id == 1), "starred evicted");
        }
        let prev_ids = s.ids();
        {
            let mut inner = s.lock_inner();
            for e in inner.entries.iter_mut() {
                e.starred = true;
            }
        }
        let mut fresh = bare_entry(9999);
        s.push_locked(&mut fresh);
        let present: HashSet<u64> = s.ids().into_iter().collect();
        for id in &prev_ids {
            assert!(
                present.contains(id),
                "starred {id} evicted with only starred present"
            );
        }
    }

    #[test]
    fn clipboard_eviction_removes_payload() {
        let (_dir, _cache, s) = persisted_state();
        for i in 0..CLIP_MAX_ENTRIES {
            s.ingest("text/plain", format!("entry-{i}").as_bytes());
        }
        let (oldest_path, len) = {
            let inner = s.lock_inner();
            let e = inner.entries.last().unwrap();
            (s.data_path(e.hash), inner.entries.len())
        };
        assert_eq!(len, CLIP_MAX_ENTRIES);
        s.ingest("text/plain", b"overflow");
        assert_eq!(s.entries_len(), CLIP_MAX_ENTRIES);
        assert!(!oldest_path.exists());
    }

    #[test]
    fn clipboard_stats() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let (dir, cache, s) = persisted_state();
        let png = solid_png(8, 8, 10, 20, 30);
        s.ingest("text/plain", b"hello");
        s.ingest("image/png", &png);
        s.star(1, true).unwrap();
        let st = s.stats();
        assert_eq!((st.items, st.starred), (2, 1));
        assert_eq!(st.text_bytes, 5);
        assert!(
            st.image_bytes > png.len() as i64,
            "thumbnail not counted: {}",
            st.image_bytes
        );
        assert_eq!(st.bytes, st.text_bytes + st.image_bytes + st.other_bytes);
        let s2 = reload_state(&dir, &cache);
        s2.load();
        let st2 = s2.stats();
        assert_eq!(
            (
                st2.items,
                st2.starred,
                st2.bytes,
                st2.text_bytes,
                st2.image_bytes,
                st2.other_bytes
            ),
            (
                st.items,
                st.starred,
                st.bytes,
                st.text_bytes,
                st.image_bytes,
                st.other_bytes
            )
        );
    }

    #[test]
    fn clipboard_auto_prune() {
        let (dir, cache, s) = persisted_state();
        s.ingest("text/plain", b"junk");
        s.ingest("text/plain", b"keep");
        s.star(2, true).unwrap();
        let now = SystemTime::now();
        let week = Duration::from_secs(7 * 24 * 3600);
        assert!(!s.prune_if_due(false, now));
        assert!(!s.prune_if_due(true, now), "pruned on first look");
        assert_eq!(s.entries_len(), 2);
        assert!(!s.prune_if_due(true, now + week - Duration::from_secs(60)));
        assert_eq!(s.entries_len(), 2);
        assert!(s.prune_if_due(true, now + week));
        {
            let inner = s.lock_inner();
            assert_eq!(inner.entries.len(), 1);
            assert_eq!(inner.entries[0].preview, "keep");
        }
        let s2 = reload_state(&dir, &cache);
        s2.load();
        assert!(!s2.prune_if_due(true, now + week + Duration::from_secs(60)));
    }

    #[test]
    fn clipboard_sweeps_orphan_thumbnails() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let (dir, cache, s) = persisted_state();
        s.ingest("image/png", &solid_png(8, 8, 1, 2, 3));
        let live = {
            let inner = s.lock_inner();
            assert_eq!(inner.entries.len(), 1);
            assert!(!inner.entries[0].thumb_path.is_empty());
            inner.entries[0].thumb_path.clone()
        };
        let orphan = cache.join("thumb-00000000deadbeef.png");
        write_file_bytes(&orphan, b"stale thumbnail bytes");
        let s2 = reload_state(&dir, &cache);
        s2.load();
        assert!(!orphan.exists(), "orphan thumbnail survived");
        assert!(Path::new(&live).exists(), "live thumbnail swept");
    }

    #[test]
    fn clipboard_is_persist_cmdline() {
        let cases: Vec<(Vec<String>, bool)> = vec![
            (
                vec![
                    "wl-clip-persist".into(),
                    "--clipboard".into(),
                    "regular".into(),
                ],
                true,
            ),
            (
                vec![
                    "/usr/bin/wl-clip-persist".into(),
                    "--clipboard".into(),
                    "regular".into(),
                ],
                true,
            ),
            (
                vec![
                    "wl-paste".into(),
                    "--watch".into(),
                    "/home/u/.local/bin/redku-shell".into(),
                    "__clip-ingest".into(),
                ],
                false,
            ),
            (
                vec!["/home/u/.local/bin/redku-shell".into(), "daemon".into()],
                false,
            ),
            (vec![], false),
        ];
        for (argv, want) in cases {
            assert_eq!(is_clip_persist_cmdline(&argv), want, "{argv:?}");
        }
    }

    #[test]
    fn clipboard_should_restore_selection() {
        // (recorded, current, have_entry, empty, want, wants_asked)
        let cases: &[(&str, &str, bool, bool, bool, bool)] = &[
            ("7:1.2", "7:1.2", true, true, true, true),
            ("7:1.2", "7:1.2", true, false, false, true),
            ("7:1.2", "9:3.4", true, true, false, false),
            ("", "9:3.4", true, true, false, false),
            ("", "", true, true, false, false),
            ("7:1.2", "7:1.2", false, true, false, false),
        ];
        for (recorded, current, have, empty, want, wants_asked) in cases {
            let asked = std::sync::atomic::AtomicBool::new(false);
            let asked_ref = &asked;
            let got = should_restore_selection(recorded, current, *have, &move || {
                asked_ref.store(true, std::sync::atomic::Ordering::SeqCst);
                *empty
            });
            assert_eq!(got, *want, "{recorded} {current}");
            assert_eq!(
                asked.load(std::sync::atomic::Ordering::SeqCst),
                *wants_asked,
                "{recorded} {current} asked"
            );
        }
    }

    #[test]
    fn clipboard_restore_reads_payload() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let runtime = temp_dir("clipruntime");
        env.set("XDG_RUNTIME_DIR", runtime.path().to_str().unwrap());
        env.set("WAYLAND_DISPLAY", "wayland-test");
        write_file_bytes(&runtime.join("wayland-test"), b"socket");
        let current = clip_session_key();
        assert!(!current.is_empty());
        write_file(&clip_session_path(), &current);
        let bin = temp_dir("restorebin");
        let copied_dir = temp_dir("restorecopy");
        let copied = copied_dir.join("copied");
        write_shim(bin.path(), "wl-paste", "exit 1");
        write_shim(bin.path(), "wl-copy", "cat > \"$CLIP_COPY_STDIN\"");
        env.prepend_path(bin.path());
        env.set("CLIP_COPY_STDIN", copied.to_str().unwrap());
        let data_dir = temp_dir("restoredata");
        let s = ClipState::new(
            None,
            PathBuf::new(),
            PathBuf::new(),
            data_dir.path().to_path_buf(),
        );
        let data = b"restored from disk";
        let hash = clip_hash(data);
        {
            let mut inner = s.lock_inner();
            let mut e = bare_entry(hash);
            e.id = 1;
            e.kind = "text".into();
            e.mime = "text/plain".into();
            e.size = data.len() as i64;
            inner.entries.push(e);
        }
        s.write_data(hash, data);
        s.restore_selection();
        assert_eq!(std::fs::read(&copied).unwrap(), data);
    }

    #[test]
    fn clipboard_clip_copy_verb() {
        let _guard = env_lock();
        let mut env = EnvGuard::new();
        let daemon = Daemon::new();
        // Not running: no global state installed in this test process yet —
        // other tests may have installed one, so only assert the usage and
        // empty-file shapes after installing our own state.
        let (dir, cache, s) = persisted_state();
        let bin2 = temp_dir("verbbin");
        write_shim(bin2.path(), "wl-copy", "cat > /dev/null");
        env.prepend_path(bin2.path());
        set_global_clip(Arc::new(s));
        assert_eq!(
            clip_copy(&daemon, "clip-copy"),
            "err clip-copy: usage clip-copy <mime> <path>"
        );
        assert_eq!(
            clip_copy(&daemon, "clip-copy text/plain"),
            "err clip-copy: usage clip-copy <mime> <path>"
        );
        let empty_dir = temp_dir("verbempty");
        let empty = empty_dir.join("empty.txt");
        write_file_bytes(&empty, b"");
        assert_eq!(
            clip_copy(
                &daemon,
                &format!("clip-copy text/plain {}", empty.display())
            ),
            format!("err clip-copy: clip-copy: empty file {}", empty.display())
        );
        let real = cache.join("real.txt");
        write_file_bytes(&real, b"copied text");
        assert_eq!(
            clip_copy(&daemon, &format!("clip-copy text/plain {}", real.display())),
            "ok"
        );
        let _ = dir;
        // Leave the global installed; other tests construct their own state.
    }

    // --- clipwatch protocol (fake compositor over a socketpair) ----------------

    fn fake_send(stream: &UnixStream, object: u32, opcode: u16, payload: &[u8]) {
        let msg = wl_encode_message(object, opcode, payload);
        let mut w = stream;
        w.write_all(&msg).expect("fake send");
    }

    fn fake_global(name: u32, iface: &str, version: u32) -> Vec<u8> {
        let mut p = wl_uint(name);
        p.extend(wl_encode_string(iface));
        p.extend(wl_uint(version));
        p
    }

    fn fake_read_request(stream: &UnixStream, object: u32, opcode: u16) -> WlMessage {
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let msg = read_wl_message(stream).expect("fake read");
        let _ = stream.set_read_timeout(None);
        assert_eq!(msg.object, object, "request object: {msg:?}");
        assert_eq!(msg.opcode, opcode, "request opcode: {msg:?}");
        msg
    }

    fn fake_handshake(server: &UnixStream, advertise_ext: bool) -> String {
        fake_read_request(server, 1, 1); // get_registry
        fake_read_request(server, 1, 0); // sync
        fake_send(server, 2, 0, &fake_global(10, "wl_seat", 9));
        fake_send(
            server,
            2,
            0,
            &fake_global(11, "zwlr_data_control_manager_v1", 2),
        );
        if advertise_ext {
            fake_send(
                server,
                2,
                0,
                &fake_global(12, "ext_data_control_manager_v1", 1),
            );
        }
        fake_send(server, 3, 0, &wl_uint(0));
        fake_send(server, 1, 1, &wl_uint(3));
        let seat_bind = fake_read_request(server, 2, 0);
        let (seat_name, seat_iface, _, seat_id) = fake_decode_bind(&seat_bind.payload);
        assert_eq!(
            (seat_name, seat_iface.as_str(), seat_id),
            (10, "wl_seat", 4)
        );
        let manager_bind = fake_read_request(server, 2, 0);
        let (mgr_name, mgr_iface, mgr_version, mgr_id) = fake_decode_bind(&manager_bind.payload);
        let want_name = if advertise_ext { 12 } else { 11 };
        assert_eq!(mgr_name, want_name);
        assert_eq!(mgr_id, 5);
        if mgr_iface == "ext_data_control_manager_v1" {
            assert_eq!(mgr_version, 1);
        }
        let device = fake_read_request(server, 5, 1);
        let (device_id, rest) = wl_pop_uint(&device.payload).unwrap();
        let (seat_id2, _) = wl_pop_uint(rest).unwrap();
        assert_eq!((device_id, seat_id2), (6, 4));
        mgr_iface
    }

    fn fake_decode_bind(payload: &[u8]) -> (u32, String, u32, u32) {
        let (name, rest) = wl_pop_uint(payload).unwrap();
        let (iface, rest) = wl_string(rest).unwrap();
        let (version, rest) = wl_pop_uint(rest).unwrap();
        let (id, _) = wl_pop_uint(rest).unwrap();
        (name, iface, version, id)
    }

    fn fake_offer_packet(
        id: u32,
        types: &[&str],
        selection_opcode: u16,
        device_opcode: u16,
    ) -> Vec<u8> {
        let (offer_op, sel_op) = (device_opcode, selection_opcode);
        let mut packet = wl_encode_message(6, offer_op, &wl_uint(id));
        for t in types {
            packet.extend(wl_encode_message(id, 0, &wl_encode_string(t)));
        }
        packet.extend(wl_encode_message(6, sel_op, &wl_uint(id)));
        packet
    }

    fn fake_send_offer(stream: &UnixStream, id: u32, types: &[&str], selection_opcode: u16) {
        let packet = fake_offer_packet(id, types, selection_opcode, 0);
        let mut w = stream;
        w.write_all(&packet).expect("offer");
    }

    fn fake_serve_receive(server: &UnixStream, offer_id: u32, want_mime: &str, data: &[u8]) {
        // Read with fd: the request may arrive split; loop until we have the
        // full message.
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (mut bytes, fds) = recv_with_fd(server).expect("recv fd request");
        while bytes.len() < 8 {
            let mut more = vec![0u8; 4096];
            let n = {
                let mut r = server;
                r.read(&mut more).expect("recv rest")
            };
            bytes.extend_from_slice(&more[..n]);
        }
        let size = (u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) >> 16) as usize;
        while bytes.len() < size {
            let mut more = vec![0u8; 4096];
            let n = {
                let mut r = server;
                r.read(&mut more).expect("recv rest")
            };
            bytes.extend_from_slice(&more[..n]);
        }
        let _ = server.set_read_timeout(None);
        let msg = {
            let mut cur = std::io::Cursor::new(&bytes[..size]);
            let object = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            let word = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let _ = &mut cur;
            WlMessage {
                object,
                opcode: (word & 0xffff) as u16,
                payload: bytes[8..size].to_vec(),
            }
        };
        assert_eq!(msg.object, offer_id, "receive object");
        assert_eq!(msg.opcode, 0, "receive opcode");
        assert_eq!(fds.len(), 1, "receive carried {} fds", fds.len());
        let fd = fds[0];
        let (mime, _) = wl_string(&msg.payload).unwrap();
        assert_eq!(mime, want_mime);
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        file.write_all(data).expect("serve data");
        drop(file);
        fake_expect_destroy(server, offer_id);
    }

    fn fake_expect_destroy(server: &UnixStream, offer_id: u32) {
        let msg = fake_read_request(server, offer_id, 1);
        assert!(msg.payload.is_empty(), "destroy payload");
    }

    #[test]
    fn clipboard_watch_captures_offers() {
        let (client, server) = UnixStream::pair().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel::<(String, Vec<u8>)>(16);
        let handle = std::thread::spawn(move || {
            let ingest = move |mime: String, data: Vec<u8>| {
                let _ = tx.send((mime, data));
            };
            run_clip_watch_session(client, &ingest)
        });
        assert_eq!(fake_handshake(&server, true), "ext_data_control_manager_v1");
        fake_send_offer(
            &server,
            0xff000001,
            &[
                "chromium/x-source-url",
                "text/plain",
                "text/plain;charset=utf-8",
            ],
            1,
        );
        fake_serve_receive(&server, 0xff000001, "text/plain;charset=utf-8", b"alpha");
        fake_send_offer(&server, 0xff000002, &["text/html", "image/png"], 1);
        fake_serve_receive(&server, 0xff000002, "image/png", b"png-bytes");
        fake_send_offer(
            &server,
            0xff000003,
            &["x-kde-passwordManagerHint", "text/plain"],
            1,
        );
        fake_expect_destroy(&server, 0xff000003);
        fake_send_offer(&server, 0xff000004, &["chromium/x-source-url"], 1);
        fake_expect_destroy(&server, 0xff000004);
        fake_send_offer(&server, 0xff000005, &["text/plain"], 3);
        fake_expect_destroy(&server, 0xff000005);
        // Two offers queued in one write, served in order.
        let mut packet = fake_offer_packet(0xff000006, &["text/plain"], 1, 0);
        packet.extend(fake_offer_packet(0xff000007, &["image/jpeg"], 1, 0));
        {
            let mut w = &server;
            w.write_all(&packet).unwrap();
        }
        fake_serve_receive(&server, 0xff000006, "text/plain", b"first queued");
        fake_serve_receive(&server, 0xff000007, "image/jpeg", b"second queued");
        fake_send_offer(&server, 0xff000008, &["application/octet-stream"], 1);
        fake_serve_receive(
            &server,
            0xff000008,
            "application/octet-stream",
            &vec![b'x'; CLIP_MAX_ENTRY_BYTES + 1],
        );
        let want: Vec<(String, Vec<u8>)> = vec![
            ("text/plain;charset=utf-8".into(), b"alpha".to_vec()),
            ("image/png".into(), b"png-bytes".to_vec()),
            ("text/plain".into(), b"first queued".to_vec()),
            ("image/jpeg".into(), b"second queued".to_vec()),
        ];
        for (want_mime, want_data) in &want {
            let (mime, data) = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("capture timed out");
            assert_eq!(&mime, want_mime);
            assert_eq!(&data, want_data);
        }
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "unexpected extra capture"
        );
        fake_send(&server, 6, 2, &[]);
        let result = handle.join().unwrap();
        assert_eq!(result, Err(ClipWatchError::Finished));
    }

    #[test]
    fn clipboard_watch_wlr_fallback() {
        let (client, server) = UnixStream::pair().unwrap();
        let (tx, rx) = std::sync::mpsc::sync_channel::<(String, Vec<u8>)>(4);
        let handle = std::thread::spawn(move || {
            let ingest = move |mime: String, data: Vec<u8>| {
                let _ = tx.send((mime, data));
            };
            run_clip_watch_session(client, &ingest)
        });
        assert_eq!(
            fake_handshake(&server, false),
            "zwlr_data_control_manager_v1"
        );
        fake_send_offer(&server, 0xff000011, &["text/plain"], 1);
        fake_serve_receive(&server, 0xff000011, "text/plain", b"fallback");
        let (mime, data) = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("fallback capture");
        assert_eq!(mime, "text/plain");
        assert_eq!(data, b"fallback");
        fake_send(&server, 6, 2, &[]);
        assert_eq!(handle.join().unwrap(), Err(ClipWatchError::Finished));
    }

    #[test]
    fn clipboard_watch_stops_without_control() {
        let (client, server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            run_clip_watch_session(client, &|_m: String, _d: Vec<u8>| {})
        });
        fake_read_request(&server, 1, 1);
        fake_read_request(&server, 1, 0);
        fake_send(&server, 2, 0, &fake_global(10, "wl_seat", 9));
        fake_send(&server, 3, 0, &wl_uint(0));
        assert_eq!(handle.join().unwrap(), Err(ClipWatchError::NoControl));
    }

    #[test]
    fn clipboard_is_legacy_watcher_cmdline() {
        const SELF: &str = "/home/u/.local/bin/redku-shell";
        let cases: Vec<(Vec<String>, bool)> = vec![
            (
                vec![
                    "wl-paste".into(),
                    "--watch".into(),
                    SELF.into(),
                    "__clip-ingest".into(),
                ],
                true,
            ),
            (
                vec![
                    "/usr/bin/wl-paste".into(),
                    "--watch".into(),
                    SELF.into(),
                    "__clip-ingest".into(),
                ],
                true,
            ),
            (
                vec![
                    "wl-paste".into(),
                    "--watch".into(),
                    "/usr/bin/cliphist".into(),
                    "store".into(),
                ],
                false,
            ),
            (
                vec![
                    "wl-paste".into(),
                    "-n".into(),
                    "-t".into(),
                    "image/png".into(),
                ],
                false,
            ),
            (vec![SELF.into(), "daemon".into()], false),
        ];
        for (argv, want) in cases {
            assert_eq!(is_clip_watcher_cmdline(&argv, SELF), want, "{argv:?}");
        }
    }
}
