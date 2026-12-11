//! Content-addressed reload-cover asset store. Mirrors `reloadcover.go`:
//! imports are copied through a temp file in the managed dir, named by the
//! SHA-256 of their bytes, and pruning only ever removes manager-owned names
//! outside the committed pointer (brand.json `reloadCover.path`).
//!
//! The Go code opens the managed dir and renames/unlinks through a dirfd with
//! O_NOFOLLOW so a symlinked managed dir can never redirect a write. This port
//! has no libc dependency, so it lstat-verifies the dir and each destination
//! instead; the observable contract (symlink dir rejected, symlink/FIFO/dir
//! destinations rejected, strays kept) is the same.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use crate::paths;

pub const RELOAD_COVER_MAX_BYTES: i64 = 64 << 20;
const LIMIT_MESSAGE: &str = "reload-cover file exceeds 64 MiB (20 MB)";

// --- SHA-256 (no sha2 dependency in this crate) -----------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Default for Sha256 {
    fn default() -> Sha256 {
        Sha256 {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }
}

impl Sha256 {
    pub fn new() -> Sha256 {
        Sha256::default()
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // update() above advanced total; append the length by hand.
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

pub fn sha256_hex_digest(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    sha256_hex_digest(&hasher.finalize())
}

/// Streams a file through SHA-256. None when it cannot be read.
pub fn file_sha256_hex(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(_) => return None,
        }
    }
    Some(sha256_hex_digest(&hasher.finalize()))
}

// --- asset model -------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ReloadCoverAsset {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub bytes: i64,
}

pub fn reload_cover_dir() -> PathBuf {
    paths::data_home().join("redku").join("reload-cover")
}

fn brand_path() -> PathBuf {
    paths::config_home().join("redku").join("brand.json")
}

pub fn reload_cover_kind(path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if crate::rice::is_video_path(&path.to_string_lossy()) {
        return Ok("video".to_string());
    }
    match ext.as_str() {
        ".gif" => Ok("animated".to_string()),
        ".bmp" | ".jpeg" | ".jpg" | ".png" | ".svg" | ".webp" => Ok("image".to_string()),
        _ => Err(format!("unsupported reload-cover file type {ext:?}")),
    }
}

/// Lexical filepath.Clean for the paths this module builds.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out: Vec<std::ffi::OsString> = Vec::new();
    let mut absolute = false;
    for component in path.components() {
        match component {
            Component::RootDir => absolute = true,
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(last) if last != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..".into());
                }
            }
            Component::Normal(part) => out.push(part.to_os_string()),
            Component::Prefix(_) => {}
        }
    }
    let mut cleaned = if absolute {
        PathBuf::from("/")
    } else {
        PathBuf::new()
    };
    for part in out {
        cleaned.push(part);
    }
    if cleaned.as_os_str().is_empty() {
        cleaned = PathBuf::from(".");
    }
    cleaned
}

fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("truncated percent escape".to_string());
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| "invalid percent escape".to_string())?;
            let value =
                u8::from_str_radix(hex, 16).map_err(|_| "invalid percent escape".to_string())?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|err| err.to_string())
}

pub fn resolve_reload_cover_source(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("reload-cover import needs a local file".to_string());
    }
    let mut resolved = trimmed.to_string();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let (host, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        if !host.is_empty() && host != "localhost" {
            return Err("reload-cover import accepts local files only".to_string());
        }
        let decoded =
            percent_decode(path).map_err(|err| format!("invalid file URL path: {err}"))?;
        resolved = decoded;
    } else if trimmed.contains("://") {
        return Err("reload-cover import accepts local files only".to_string());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let joined = if resolved == "~" {
        PathBuf::from(&home)
    } else if let Some(rest) = resolved.strip_prefix("~/") {
        Path::new(&home).join(rest)
    } else {
        PathBuf::from(&resolved)
    };
    let absolute = if joined.is_absolute() {
        joined
    } else {
        std::env::current_dir()
            .map_err(|err| err.to_string())?
            .join(joined)
    };
    Ok(clean_path(&absolute))
}

pub fn is_managed_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 65 || bytes[64] != b'.' {
        return false;
    }
    if !bytes[..64]
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return false;
    }
    matches!(
        &name[65..],
        "bmp" | "gif" | "jpg" | "jpeg" | "mkv" | "mov" | "mp4" | "png" | "svg" | "webm" | "webp"
    )
}

pub fn managed_reload_cover_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let cleaned = clean_path(path);
    let Some(name) = cleaned.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    cleaned.parent() == Some(clean_path(&reload_cover_dir()).as_path()) && is_managed_name(name)
}

enum DirOpen {
    Ready(PathBuf),
    Missing,
    Failed(String),
}

fn open_reload_cover_dir(create: bool) -> DirOpen {
    let dir = clean_path(&reload_cover_dir());
    if create {
        if let Some(parent) = dir.parent() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                return DirOpen::Failed(err.to_string());
            }
        }
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return DirOpen::Failed(err.to_string()),
        }
    }
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                DirOpen::Failed(format!(
                    "reload-cover directory must be a real directory: {}",
                    dir.display()
                ))
            } else {
                DirOpen::Ready(dir)
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => DirOpen::Missing,
        Err(err) => DirOpen::Failed(err.to_string()),
    }
}

fn random_hex16() -> Result<String, String> {
    let mut buf = [0u8; 16];
    let mut file = std::fs::File::open("/dev/urandom").map_err(|err| err.to_string())?;
    file.read_exact(&mut buf).map_err(|err| err.to_string())?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn create_temp(dir: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;
    for _ in 0..10 {
        let name = format!(".import-{}", random_hex16()?);
        let path = dir.join(&name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("couldn't create reload-cover temporary file".to_string())
}

pub fn committed_reload_cover_path() -> String {
    let Ok(body) = std::fs::read(brand_path()) else {
        return String::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return String::new();
    };
    let Some(path) = value
        .get("reloadCover")
        .and_then(|rc| rc.get("path"))
        .and_then(|p| p.as_str())
    else {
        return String::new();
    };
    if !managed_reload_cover_path(Path::new(path)) {
        return String::new();
    }
    clean_path(Path::new(path)).display().to_string()
}

pub fn prune_reload_cover_except(kept: &HashSet<PathBuf>) -> Result<(), String> {
    let dir = clean_path(&reload_cover_dir());
    for kept_path in kept {
        if !managed_reload_cover_path(kept_path) {
            return Err(format!(
                "refusing reload-cover prune outside {}",
                dir.display()
            ));
        }
    }
    let dir = match open_reload_cover_dir(false) {
        DirOpen::Ready(dir) => dir,
        DirOpen::Missing => return Ok(()),
        DirOpen::Failed(err) => return Err(err),
    };
    let entries = std::fs::read_dir(&dir).map_err(|err| err.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let owned = is_managed_name(&name) || name.starts_with(".import-");
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let full = dir.join(&name);
        if is_dir || !owned || kept.contains(&full) {
            continue;
        }
        match std::fs::remove_file(&full) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(())
}

pub fn prune_reload_cover(keep: &str) -> Result<(), String> {
    let mut kept = HashSet::new();
    if !keep.is_empty() {
        kept.insert(clean_path(Path::new(keep)));
    }
    prune_reload_cover_except(&kept)
}

/// None when the destination does not exist yet (caller renames the temp in).
fn reusable_destination(
    dir: &Path,
    name: &str,
    size: i64,
    digest: &str,
) -> Result<Option<bool>, String> {
    let path = dir.join(name);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "reload-cover destination {} must not be a symlink",
            path.display()
        ));
    }
    if !meta.is_file() || meta.len() as i64 != size {
        return Ok(Some(false));
    }
    // Hash at most size+1 bytes the way the Go open does, so a file that grew
    // after it was statted still reads as not reusable.
    let mut file = std::fs::File::open(&path).map_err(|err| err.to_string())?;
    let mut hasher = Sha256::new();
    let mut remaining: i64 = size + 1;
    let mut buf = [0u8; 65536];
    let mut copied: i64 = 0;
    while remaining > 0 {
        let want = remaining.min(buf.len() as i64) as usize;
        let n = file.read(&mut buf[..want]).map_err(|err| err.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        copied += n as i64;
        remaining -= n as i64;
    }
    Ok(Some(
        copied == size && sha256_hex_digest(&hasher.finalize()) == digest,
    ))
}

fn import_with_hook(
    raw: &str,
    after_first_write: Option<&dyn Fn()>,
) -> Result<ReloadCoverAsset, String> {
    let source = resolve_reload_cover_source(raw)?;
    let info = std::fs::metadata(&source).map_err(|err| err.to_string())?;
    if !info.is_file() {
        return Err("reload-cover import needs a regular file".to_string());
    }
    if info.len() as i64 > RELOAD_COVER_MAX_BYTES {
        return Err(LIMIT_MESSAGE.to_string());
    }
    let kind = reload_cover_kind(&source)?;
    let dir = match open_reload_cover_dir(true) {
        DirOpen::Ready(dir) => dir,
        DirOpen::Missing => {
            return Err(format!(
                "reload-cover directory must be a real directory: {}",
                reload_cover_dir().display()
            ))
        }
        DirOpen::Failed(err) => return Err(err),
    };
    let mut input = std::fs::File::open(&source).map_err(|err| err.to_string())?;
    let temp_path = create_temp(&dir)?;
    let (digest, bytes) = match copy_import(&mut input, &temp_path, after_first_write) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
    };
    let ext = source
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let destination_name = format!("{digest}{ext}");
    let destination = dir.join(&destination_name);
    match reusable_destination(&dir, &destination_name, bytes, &digest) {
        Ok(None) => {
            if let Err(err) = std::fs::rename(&temp_path, &destination) {
                let _ = std::fs::remove_file(&temp_path);
                return Err(err.to_string());
            }
        }
        Ok(Some(true)) => {
            let _ = std::fs::remove_file(&temp_path);
        }
        Ok(Some(false)) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err("existing reload-cover destination is not reusable".to_string());
        }
        Err(err) => {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err);
        }
    }
    let mut kept = HashSet::new();
    kept.insert(clean_path(&destination));
    let committed = committed_reload_cover_path();
    if !committed.is_empty() {
        kept.insert(PathBuf::from(committed));
    }
    prune_reload_cover_except(&kept)?;
    Ok(ReloadCoverAsset {
        path: destination.display().to_string(),
        name: source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        kind,
        bytes,
    })
}

/// Copies the source into the temp file (mode 0600 from creation), hashing as
/// it goes and stopping one byte past the limit so a source that grows during
/// the copy is rejected. Returns (digest, bytes) on success.
fn copy_import(
    input: &mut std::fs::File,
    temp_path: &Path,
    after_first_write: Option<&dyn Fn()>,
) -> Result<(String, i64), String> {
    let mut temp = std::fs::OpenOptions::new()
        .write(true)
        .open(temp_path)
        .map_err(|err| err.to_string())?;
    let mut hasher = Sha256::new();
    let mut total: i64 = 0;
    let mut buf = [0u8; 65536];
    let mut hooked = false;
    loop {
        if total > RELOAD_COVER_MAX_BYTES {
            return Err(LIMIT_MESSAGE.to_string());
        }
        let want = ((RELOAD_COVER_MAX_BYTES + 1 - total) as usize).min(buf.len());
        let n = input
            .read(&mut buf[..want])
            .map_err(|err| err.to_string())?;
        if n == 0 {
            break;
        }
        temp.write_all(&buf[..n]).map_err(|err| err.to_string())?;
        hasher.update(&buf[..n]);
        total += n as i64;
        if !hooked {
            hooked = true;
            if let Some(hook) = after_first_write {
                hook();
            }
        }
        if total > RELOAD_COVER_MAX_BYTES {
            return Err(LIMIT_MESSAGE.to_string());
        }
    }
    temp.sync_all().map_err(|err| err.to_string())?;
    let digest = sha256_hex_digest(&hasher.finalize());
    drop(temp);
    std::fs::set_permissions(temp_path, {
        use std::os::unix::fs::PermissionsExt;
        std::fs::Permissions::from_mode(0o644)
    })
    .map_err(|err| err.to_string())?;
    Ok((digest, total))
}

pub fn import_reload_cover(raw: &str) -> Result<ReloadCoverAsset, String> {
    import_with_hook(raw, None)
}

pub fn run_reload_cover(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("reload-cover needs import|prune".to_string());
    }
    match args[0].as_str() {
        "import" => {
            if args.len() != 2 {
                return Err("reload-cover import needs one local path".to_string());
            }
            let asset = import_reload_cover(&args[1])?;
            let encoded = serde_json::json!({
                "path": asset.path,
                "name": asset.name,
                "kind": asset.kind,
                "bytes": asset.bytes,
            });
            out.write_all(encoded.to_string().as_bytes())
                .map_err(|err| err.to_string())?;
            out.write_all(b"\n").map_err(|err| err.to_string())?;
            Ok(())
        }
        "prune" => {
            if args.len() > 2 {
                return Err("reload-cover prune accepts at most one managed path".to_string());
            }
            let keep = args.get(1).map(String::as_str).unwrap_or("");
            prune_reload_cover(keep)
        }
        _ => Err("reload-cover needs import|prune".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(pairs: &[(&'static str, &Path)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            if !pairs.iter().any(|(key, _)| *key == "HOME") {
                saved.push(("HOME", std::env::var_os("HOME")));
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn test_home(label: &str) -> (MutexGuard<'static, ()>, TempRoot) {
        let lock = crate::test_support::env_lock();
        let root = TempRoot::new(label);
        let guard = EnvGuard::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_DATA_HOME", &root.path().join("data")),
        ]);
        let path = root.path().to_path_buf();
        std::mem::forget(root);
        (
            lock,
            TempRoot {
                path,
                _guard: Some(guard),
            },
        )
    }

    struct TempRoot {
        path: PathBuf,
        _guard: Option<EnvGuard>,
    }

    impl TempRoot {
        fn new(label: &str) -> TempRoot {
            let dir = crate::test_support::TempDir::new(label);
            let path = dir.path().to_path_buf();
            std::mem::forget(dir);
            TempRoot { path, _guard: None }
        }
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn write_asset(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let big = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_hex(&big),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn kind_table() {
        for (name, want) in [
            ("mark.bmp", "image"),
            ("mark.jpg", "image"),
            ("mark.png", "image"),
            ("mark.JPEG", "image"),
            ("mark.webp", "image"),
            ("mark.svg", "image"),
            ("loop.gif", "animated"),
            ("loop.MP4", "video"),
            ("loop.webm", "video"),
            ("loop.mkv", "video"),
            ("loop.mov", "video"),
        ] {
            assert_eq!(reload_cover_kind(Path::new(name)).unwrap(), want, "{name}");
        }
        assert!(reload_cover_kind(Path::new("notes.txt")).is_err());
    }

    #[test]
    fn resolve_file_url() {
        let (_lock, root) = test_home("reload-url");
        let source = write_asset(&root.path().join("w"), "ink loop.png", b"ink");
        let raw = format!(
            "file://{}",
            source.display().to_string().replace(' ', "%20")
        );
        assert_eq!(resolve_reload_cover_source(&raw).unwrap(), source);
        assert!(resolve_reload_cover_source("file://remotehost/tmp/ink.png").is_err());
        assert!(resolve_reload_cover_source("https://example.com/ink.png").is_err());
        assert!(resolve_reload_cover_source("").is_err());
        // localhost and empty-host forms resolve.
        let local = format!("file://localhost{}", source.display());
        assert_eq!(resolve_reload_cover_source(&local).unwrap(), source);
    }

    #[test]
    fn import_copies_content_addressed_and_dedupes() {
        let (_lock, root) = test_home("reload-import");
        let body = b"small valid fixture bytes";
        let source = write_asset(&root.path().join("src"), "Ink Loop.PNG", body);
        let got = import_reload_cover(source.to_str().unwrap()).unwrap();
        let want = root
            .path()
            .join("data/redku/reload-cover")
            .join(format!("{}.png", sha256_hex(body)));
        assert_eq!(got.path, want.display().to_string());
        assert_eq!(got.name, "Ink Loop.PNG");
        assert_eq!(got.kind, "image");
        assert_eq!(got.bytes, body.len() as i64);
        assert_eq!(std::fs::read(&got.path).unwrap(), body);
        // Re-import reuses the file: an old mtime survives.
        let times = std::fs::FileTimes::new().set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_234_567_890, 0),
        );
        std::fs::File::options()
            .write(true)
            .open(&got.path)
            .unwrap()
            .set_times(times)
            .unwrap();
        let again = import_reload_cover(source.to_str().unwrap()).unwrap();
        assert_eq!(again, got);
        let modified = std::fs::metadata(&got.path).unwrap().modified().unwrap();
        assert_eq!(
            modified,
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::new(1_234_567_890, 0)
        );
    }

    fn symlinked_dir_fixture(root: &Path) -> (PathBuf, Vec<(String, Vec<u8>)>) {
        let external = root.join("external");
        let files = vec![
            (
                format!("{}.png", "a".repeat(64)),
                b"external image".to_vec(),
            ),
            (
                format!("{}.gif", "b".repeat(64)),
                b"external animation".to_vec(),
            ),
        ];
        for (name, body) in &files {
            write_asset(&external, name, body);
        }
        let managed = root.join("data/redku/reload-cover");
        std::fs::create_dir_all(managed.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&external, &managed).unwrap();
        (external, files)
    }

    fn assert_external_unchanged(dir: &Path, want: &[(String, Vec<u8>)]) {
        let entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), want.len());
        for (name, body) in want {
            assert_eq!(&std::fs::read(dir.join(name)).unwrap(), body);
        }
    }

    #[test]
    fn import_rejects_symlinked_managed_dir() {
        let (_lock, root) = test_home("reload-symlink-dir");
        let (external, files) = symlinked_dir_fixture(root.path());
        let source = write_asset(&root.path().join("src"), "source.png", b"source");
        assert!(import_reload_cover(source.to_str().unwrap()).is_err());
        assert_external_unchanged(&external, &files);
        assert!(prune_reload_cover("").is_err());
        assert_external_unchanged(&external, &files);
    }

    #[test]
    fn import_rejects_destination_collisions() {
        let body = b"collision fixture";
        let digest = sha256_hex(body);
        for case in ["directory", "symlink", "wrong-content", "fifo"] {
            let (_lock, root) = test_home("reload-collision");
            let source = write_asset(&root.path().join("src"), "collision.png", body);
            let dir = root.path().join("data/redku/reload-cover");
            std::fs::create_dir_all(&dir).unwrap();
            let destination = dir.join(format!("{digest}.png"));
            match case {
                "directory" => std::fs::create_dir(&destination).unwrap(),
                "symlink" => {
                    let target = write_asset(&root.path().join("t"), "target.png", b"target");
                    std::os::unix::fs::symlink(&target, &destination).unwrap();
                }
                "wrong-content" => std::fs::write(&destination, b"wrong").unwrap(),
                _ => {
                    let _ = std::process::Command::new("mkfifo")
                        .args(["-m", "0600", destination.to_str().unwrap()])
                        .status()
                        .unwrap();
                }
            }
            let result = import_reload_cover(source.to_str().unwrap());
            assert!(result.is_err(), "{case} collision accepted");
            if case != "wrong-content" {
                assert!(destination.symlink_metadata().is_ok(), "{case} vanished");
            } else {
                assert_eq!(std::fs::read(&destination).unwrap(), b"wrong");
            }
            if case == "fifo" {
                use std::os::unix::fs::FileTypeExt;
                let meta = destination.symlink_metadata().unwrap();
                assert!(meta.file_type().is_fifo(), "fifo changed type");
            }
        }
    }

    #[test]
    fn import_enforces_limit_and_accepts_exact() {
        let (_lock, root) = test_home("reload-limit");
        let src_dir = root.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let over = src_dir.join("large.mp4");
        std::fs::write(&over, b"").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&over).unwrap();
        file.set_len(RELOAD_COVER_MAX_BYTES as u64 + 1).unwrap();
        drop(file);
        let err = import_reload_cover(over.to_str().unwrap()).unwrap_err();
        assert!(err.contains("64 MiB") && err.contains("20 MB"), "{err}");

        let exact = src_dir.join("limit.webm");
        std::fs::write(&exact, b"").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&exact)
            .unwrap();
        file.set_len(RELOAD_COVER_MAX_BYTES as u64).unwrap();
        drop(file);
        let got = import_reload_cover(exact.to_str().unwrap()).unwrap();
        assert_eq!(got.bytes, RELOAD_COVER_MAX_BYTES);
        assert_eq!(got.kind, "video");
    }

    #[test]
    fn import_rejects_invalid_sources() {
        let (_lock, root) = test_home("reload-invalid");
        let dir = root.path().join("src");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(import_reload_cover(dir.join("missing.png").to_str().unwrap()).is_err());
        assert!(import_reload_cover(dir.to_str().unwrap()).is_err());
        let fifo = dir.join("pipe.png");
        let _ = std::process::Command::new("mkfifo")
            .args(["-m", "0600", fifo.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(import_reload_cover(fifo.to_str().unwrap()).is_err());
    }

    #[test]
    fn import_removes_temp_when_source_grows() {
        let (_lock, root) = test_home("reload-growth");
        let source = root.path().join("src/growing.mp4");
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap();
        file.set_len(RELOAD_COVER_MAX_BYTES as u64).unwrap();
        drop(file);
        let source_for_hook = source.clone();
        let appended = std::sync::atomic::AtomicBool::new(false);
        let hook = || {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .append(true)
                .open(&source_for_hook)
            {
                if file.write_all(&[0]).is_ok() {
                    appended.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        };
        let err = import_with_hook(source.to_str().unwrap(), Some(&hook)).unwrap_err();
        assert!(appended.load(std::sync::atomic::Ordering::SeqCst));
        assert!(err.contains("64 MiB"), "{err}");
        let dir = root.path().join("data/redku/reload-cover");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                !is_managed_name(&name) && !name.starts_with(".import-"),
                "failed import left {name} behind"
            );
        }
    }

    #[test]
    fn prune_keeps_only_managed_selection() {
        let (_lock, root) = test_home("reload-prune");
        let dir = root.path().join("data/redku/reload-cover");
        let keep = write_asset(&dir, &format!("{}.png", "a".repeat(64)), b"keep");
        let drop = write_asset(&dir, &format!("{}.gif", "b".repeat(64)), b"drop");
        let stray = write_asset(&dir, "notes.txt", b"user file");
        prune_reload_cover(keep.to_str().unwrap()).unwrap();
        assert!(keep.exists());
        assert!(!drop.exists());
        assert!(stray.exists());
        let external = write_asset(&root.path().join("out"), "outside.png", b"outside");
        assert!(prune_reload_cover(external.to_str().unwrap()).is_err());
        assert!(external.exists());
    }

    #[test]
    fn import_keeps_committed_asset_and_committed_path() {
        let (_lock, root) = test_home("reload-committed");
        let dir = root.path().join("data/redku/reload-cover");
        let committed = write_asset(&dir, &format!("{}.webm", "c".repeat(64)), b"committed");
        let stale = write_asset(&dir, &format!("{}.png", "d".repeat(64)), b"stale");
        let brand = root.path().join("config/redku/brand.json");
        std::fs::create_dir_all(brand.parent().unwrap()).unwrap();
        std::fs::write(
            &brand,
            serde_json::json!({"reloadCover": {"path": committed.display().to_string()}})
                .to_string(),
        )
        .unwrap();
        assert_eq!(
            committed_reload_cover_path(),
            committed.display().to_string()
        );
        std::fs::write(&brand, "{").unwrap();
        assert_eq!(committed_reload_cover_path(), "");
        std::fs::write(
            &brand,
            serde_json::json!({"reloadCover": {"path": committed.display().to_string()}})
                .to_string(),
        )
        .unwrap();
        let source = write_asset(&root.path().join("src"), "new.svg", b"<svg/>");
        let got = import_reload_cover(source.to_str().unwrap()).unwrap();
        assert!(committed.exists());
        assert!(Path::new(&got.path).exists());
        assert!(!stale.exists());
    }

    #[test]
    fn cli_import_writes_descriptor() {
        let (_lock, root) = test_home("reload-cli");
        let source = write_asset(&root.path().join("src"), "cli.gif", b"gif bytes");
        let mut out: Vec<u8> = Vec::new();
        run_reload_cover(
            &["import".to_string(), source.display().to_string()],
            &mut out,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["name"], "cli.gif");
        assert_eq!(value["kind"], "animated");
        assert_eq!(value["bytes"], 9);
        assert!(managed_reload_cover_path(Path::new(
            value["path"].as_str().unwrap()
        )));
        assert!(run_reload_cover(&[], &mut out).is_err());
        assert!(run_reload_cover(&["bogus".to_string()], &mut out).is_err());
    }
}
