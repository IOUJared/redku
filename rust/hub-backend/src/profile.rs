//! The Profile page's share backend. profile.json (user-owned,
//! hand-editable) stays the source of truth; a custom hero image lives
//! beside it in profile/. "export" packs both into one self-contained,
//! portable .ryoprofile envelope (the hero base64-embedded so there is no
//! archive tooling), and "import" validates that envelope and unpacks it
//! back, applying nothing when the file is not a valid .ryoprofile.
//! Mirrors `profile.go`.
//!
//! The profile document travels verbatim (Go `json.RawMessage`): export
//! embeds its compacted bytes and import writes the envelope's raw
//! `profile` segment back, so a round-trip is byte-exact for the compact
//! document the Go test pins.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

fn profile_dir() -> PathBuf {
    crate::paths::config_home().join("redku")
}

fn profile_config_path() -> PathBuf {
    profile_dir().join("profile.json")
}

fn profile_hero_dir() -> PathBuf {
    profile_dir().join("profile")
}

/// Peeks at just the hero fields export needs; the rest of the document
/// is carried verbatim so nothing is lost or reformatted on a round-trip.
#[derive(Debug, Default, Deserialize)]
struct ProfileModel {
    #[serde(default)]
    hero: HeroRef,
}

#[derive(Debug, Default, Deserialize)]
struct HeroRef {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    source: String,
}

/// The embedded custom hero image inside an envelope: the bare file name
/// plus the base64 of its raw bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct RyoHero {
    name: String,
    b64: String,
}

/// The validated view of a .ryoprofile envelope. The `profile` member is
/// deliberately not decoded into a `Value` (which would reorder keys and
/// reformat numbers); import re-extracts it as a raw segment instead
/// (see `raw_profile_segment`), mirroring Go's `json.RawMessage`.
#[derive(Debug, Deserialize)]
struct RyoEnvelope {
    #[serde(default)]
    ryoprofile: i64,
    #[serde(default)]
    hero: Option<RyoHero>,
}

/// Packs profile.json (and a custom hero image, if any) into a single
/// .ryoprofile envelope at `dst_path`. A missing profile.json is treated
/// as an empty object.
fn export_profile(dst_path: &Path) -> Result<(), String> {
    let raw = match std::fs::read(profile_config_path()) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => b"{}".to_vec(),
        Err(err) => return Err(err.to_string()),
    };
    let model: ProfileModel = serde_json::from_slice(&raw)
        .map_err(|err| format!("profile.json is not valid JSON: {err}"))?;

    let mut hero: Option<RyoHero> = None;
    if model.hero.kind == "custom" && !model.hero.source.is_empty() {
        let name = go_base(&model.hero.source);
        if let Ok(img) = std::fs::read(profile_hero_dir().join(&name)) {
            hero = Some(RyoHero {
                name,
                b64: base64_encode(&img),
            });
        }
    }

    // Assemble the envelope by hand so the profile segment is the
    // verbatim (compacted) document, the way Go marshals a RawMessage.
    let mut out = Vec::new();
    out.extend_from_slice(br#"{"ryoprofile":1,"profile":"#);
    out.extend_from_slice(&compact_json(&raw));
    out.extend_from_slice(br#","hero":"#);
    match &hero {
        Some(hero) => {
            out.extend_from_slice(
                serde_json::to_string(hero)
                    .map_err(|err| err.to_string())?
                    .as_bytes(),
            );
        }
        None => out.extend_from_slice(b"null"),
    }
    out.extend_from_slice(b"}");
    atomic_write(dst_path, &out, 0o644)
}

/// Validates a .ryoprofile at `src_path` and unpacks it: the embedded
/// hero image into profile/, then the settings into profile.json.
/// Everything is decoded and validated before any write, so a
/// parse/validation failure leaves the existing profile untouched.
fn import_profile(src_path: &Path) -> Result<(), String> {
    let raw = std::fs::read(src_path).map_err(|err| err.to_string())?;
    let env: RyoEnvelope = serde_json::from_slice(&raw)
        .map_err(|err| format!("not a valid .ryoprofile file: {err}"))?;
    if env.ryoprofile != 1 {
        return Err("not a .ryoprofile file (ryoprofile != 1)".to_string());
    }
    let mut hero_bytes: Vec<u8> = Vec::new();
    if let Some(hero) = &env.hero {
        if hero.name.is_empty() {
            return Err(".ryoprofile hero is missing a name".to_string());
        }
        hero_bytes = base64_decode(&hero.b64)
            .map_err(|err| format!(".ryoprofile hero image is not valid base64: {err}"))?;
    }
    let profile = raw_profile_segment(&raw).unwrap_or_else(|| b"{}".to_vec());
    // Snapshot both files first: a failure on the second write puts
    // the first back, so a refused import leaves the old profile.
    let hero_path = env
        .hero
        .as_ref()
        .map(|hero| profile_hero_dir().join(go_base(&hero.name)));
    let mut paths = vec![profile_config_path()];
    if let Some(hero_path) = &hero_path {
        paths.push(hero_path.clone());
    }
    let before = crate::desktop::snapshot_files(&paths)?;
    if let Some(hero_path) = &hero_path {
        if let Err(err) = atomic_write(hero_path, &hero_bytes, 0o644) {
            return match before.restore() {
                Ok(()) => Err(err),
                Err(rerr) => Err(format!("{err}; restore profile: {rerr}")),
            };
        }
    }
    if let Err(err) = atomic_write(&profile_config_path(), &profile, 0o644) {
        return match before.restore() {
            Ok(()) => Err(err),
            Err(rerr) => Err(format!("{err}; restore profile: {rerr}")),
        };
    }
    Ok(())
}

pub fn run_profile(args: &[String], _out: &mut dyn std::io::Write) -> Result<(), String> {
    let Some(action) = args.first() else {
        return Err("profile needs export|import".to_string());
    };
    match action.as_str() {
        "export" => {
            let Some(path) = args.get(1) else {
                return Err("profile export needs a path".to_string());
            };
            export_profile(Path::new(path))
        }
        "import" => {
            let Some(path) = args.get(1) else {
                return Err("profile import needs a path".to_string());
            };
            import_profile(Path::new(path))
        }
        other => Err(format!("unknown profile subcommand: {other}")),
    }
}

/// `filepath.Base`: the last path element, "." for empty, "/" for root.
fn go_base(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(index) => trimmed[index + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Strips insignificant whitespace outside strings, as Go's encoder does
/// for a RawMessage. Input must already be validated JSON.
fn compact_json(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut in_string = false;
    let mut escaped = false;
    for &byte in raw {
        if in_string {
            out.push(byte);
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        if byte == b'"' {
            in_string = true;
            out.push(byte);
        } else if !byte.is_ascii_whitespace() {
            out.push(byte);
        }
    }
    out
}

/// Extracts the raw bytes of the top-level `profile` value from an
/// envelope, string-aware, mirroring Go's `json.RawMessage` capture.
fn raw_profile_segment(raw: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(raw).ok()?;
    let bytes = text.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(bytes, i);
        match bytes.get(i) {
            Some(b'}') | None => return None,
            _ => {}
        }
        let (key, next) = parse_json_string(text, i)?;
        i = skip_ws(bytes, next);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        let start = i;
        let end = scan_value(bytes, i)?;
        if key == "profile" {
            return Some(bytes[start..end].to_vec());
        }
        i = skip_ws(bytes, end);
        match bytes.get(i) {
            Some(b',') => i += 1,
            _ => return None,
        }
    }
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Parses one JSON string at `start`, returning its decoded value and the
/// offset just past the closing quote.
fn parse_json_string(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let byte = bytes[i];
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            let decoded: String = serde_json::from_str(&text[start..=i]).ok()?;
            return Some((decoded, i + 1));
        }
        i += 1;
    }
    None
}

/// Returns the offset just past the JSON value starting at `start`
/// (already at its first byte).
fn scan_value(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start)? {
        b'"' => {
            let text = std::str::from_utf8(bytes).ok()?;
            parse_json_string(text, start).map(|(_, next)| next)
        }
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut in_string = false;
            let mut escaped = false;
            let mut i = start;
            while i < bytes.len() {
                let byte = bytes[i];
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        in_string = false;
                    }
                } else {
                    match byte {
                        b'"' => in_string = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                return Some(i + 1);
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b'}' {
                i += 1;
            }
            let mut end = i;
            while end > start && bytes[end - 1].is_ascii_whitespace() {
                end -= 1;
            }
            Some(end)
        }
    }
}

/// Writes `bytes` to `path` atomically (temp file in the same directory,
/// chmod, rename), mirroring `atomicWrite` in desktop.go.
fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{unique}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        file.write_all(bytes).map_err(|err| err.to_string())?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
            .map_err(|err| err.to_string())?;
        file.flush().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let merged = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ALPHABET[(merged >> 18) as usize & 63] as char);
        out.push(B64_ALPHABET[(merged >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(merged >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[merged as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
        b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    // Go's StdEncoding ignores newlines; other whitespace is an error.
    let clean: Vec<u8> = text
        .bytes()
        .filter(|b| *b != b'\n' && *b != b'\r')
        .collect();
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for (index, chunk) in clean.chunks(4).enumerate() {
        let at = index * 4;
        if chunk.len() < 4 {
            return Err(format!("illegal base64 data at input byte {at}"));
        }
        let mut values = [0u32; 4];
        let mut padding = 0usize;
        for (i, &byte) in chunk.iter().enumerate() {
            if byte == b'=' {
                padding += 1;
                values[i] = 0;
            } else if padding > 0 {
                return Err(format!("illegal base64 data at input byte {}", at + i));
            } else {
                values[i] = base64_value(byte)
                    .ok_or_else(|| format!("illegal base64 data at input byte {}", at + i))?;
            }
        }
        if padding > 2 {
            return Err(format!("illegal base64 data at input byte {at}"));
        }
        let merged = (values[0] << 18) | (values[1] << 12) | (values[2] << 6) | values[3];
        out.push((merged >> 16) as u8);
        if padding < 2 {
            out.push((merged >> 8) as u8);
        }
        if padding < 1 {
            out.push(merged as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    // A compact profile.json: hero.kind=custom with a bare source name,
    // plus a few other fields. Compact so the verbatim-carry round-trip
    // is byte-exact.
    const SAMPLE_PROFILE: &str = r#"{"preset":"full","heroSide":"right","hero":{"kind":"custom","source":"hero.png","focalX":0.5,"focalY":0.4,"zoom":1,"invert":false},"text":{"name":"Nero","tagline":"力"},"vitals":["core","gpu"]}"#;

    // A short blob of arbitrary bytes standing in for the custom hero
    // image; the round-trip must restore these exactly.
    const SAMPLE_HERO: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x01, 0x02, 0xff, 0xfe,
    ];

    fn config_env(dir: &crate::test_support::TempDir) -> EnvGuard {
        EnvGuard::set(&[("XDG_CONFIG_HOME", dir.path().as_os_str().to_os_string())])
    }

    #[test]
    fn profile_round_trip() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("profile-config");
        let _env = config_env(&dir);

        std::fs::create_dir_all(profile_dir()).unwrap();
        std::fs::write(profile_config_path(), SAMPLE_PROFILE).unwrap();
        std::fs::create_dir_all(profile_hero_dir()).unwrap();
        let hero_path = profile_hero_dir().join("hero.png");
        std::fs::write(&hero_path, SAMPLE_HERO).unwrap();

        let out_dir = crate::test_support::TempDir::new("profile-out");
        let dst = out_dir.path().join("share.ryoprofile");
        export_profile(&dst).unwrap();

        // Wipe the live state so import has to restore it from the
        // envelope alone.
        std::fs::remove_file(profile_config_path()).unwrap();
        std::fs::remove_file(&hero_path).unwrap();

        import_profile(&dst).unwrap();

        let got = std::fs::read_to_string(profile_config_path()).unwrap();
        assert_eq!(got, SAMPLE_PROFILE);
        // No trailing newline is added by the import write.
        assert_eq!(std::fs::read(&hero_path).unwrap(), SAMPLE_HERO);
    }

    #[test]
    fn profile_import_rejects_garbage() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("profile-bad-config");
        let _env = config_env(&dir);

        let bad_dir = crate::test_support::TempDir::new("profile-bad");
        let garbage = bad_dir.path().join("bad.ryoprofile");
        std::fs::write(&garbage, r#"{"profile":{"preset":"full"}}"#).unwrap();

        let err = import_profile(&garbage).unwrap_err();
        assert!(err.contains("ryoprofile != 1"), "unexpected error: {err}");
        assert!(
            !profile_config_path().exists(),
            "profile.json must not exist after a rejected import"
        );
    }

    #[test]
    fn import_rejects_bad_hero_base64_without_touching_profile() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("profile-badb64");
        let _env = config_env(&dir);
        std::fs::create_dir_all(profile_dir()).unwrap();
        std::fs::write(profile_config_path(), SAMPLE_PROFILE).unwrap();

        let bad_dir = crate::test_support::TempDir::new("profile-badb64-src");
        let src = bad_dir.path().join("bad.ryoprofile");
        std::fs::write(
            &src,
            r#"{"ryoprofile":1,"profile":{"preset":"other"},"hero":{"name":"hero.png","b64":"!!!"}}"#,
        )
        .unwrap();
        let err = import_profile(&src).unwrap_err();
        assert!(err.contains("not valid base64"), "{err}");
        assert_eq!(
            std::fs::read_to_string(profile_config_path()).unwrap(),
            SAMPLE_PROFILE
        );
    }

    #[test]
    fn export_without_profile_packs_empty_object() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("profile-empty");
        let _env = config_env(&dir);
        let out_dir = crate::test_support::TempDir::new("profile-empty-out");
        let dst = out_dir.path().join("empty.ryoprofile");

        export_profile(&dst).unwrap();
        let envelope = std::fs::read_to_string(&dst).unwrap();
        assert_eq!(envelope, r#"{"ryoprofile":1,"profile":{},"hero":null}"#);

        import_profile(&dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(profile_config_path()).unwrap(),
            "{}"
        );
    }

    #[test]
    fn compact_json_and_base64() {
        assert_eq!(
            compact_json(b"{ \"a\" : [ 1, 2 ], \"b\" : \"x y\" }"),
            b"{\"a\":[1,2],\"b\":\"x y\"}"
        );
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVs\nbG8=").unwrap(), b"hello");
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_decode("").unwrap(), Vec::<u8>::new());
        assert!(base64_decode("====").is_err());
        assert!(base64_decode("aGVsbG8").is_err());
    }

    #[test]
    fn raw_profile_segment_spans_nested_values() {
        let envelope =
            br#"{"ryoprofile":1, "profile" : {"a":"} not end","b":[1,{"c":2}]}, "hero":null}"#;
        assert_eq!(
            raw_profile_segment(envelope).unwrap(),
            br#"{"a":"} not end","b":[1,{"c":2}]}"#
        );
        assert!(raw_profile_segment(br#"{"ryoprofile":1}"#).is_none());
    }
}
