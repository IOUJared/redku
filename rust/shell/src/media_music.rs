//! Music enrichment (music.go): art candidates/upgrades, LRCLIB lyrics,
//! Deezer/iTunes fallbacks, local canvas clips. QML pushes the bare
//! track on `music.track`; resolution is generation-guarded.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const MUS_LYRICS_GET_URL: &str = "https://lrclib.net/api/get";
pub const MUS_LYRICS_SEARCH_URL: &str = "https://lrclib.net/api/search";
pub const MUS_DEEZER_URL: &str = "https://api.deezer.com/search";
pub const MUS_ITUNES_URL: &str = "https://itunes.apple.com/search";
pub const MUS_HTTP_TIMEOUT: Duration = Duration::from_secs(12);
pub const MUS_MIN_ART_BYTES: usize = 2048;
pub const MUS_MAX_ART_BYTES: usize = 12 << 20;
pub const MUS_USER_AGENT: &str = "redku-shell (https://github.com/ryoku-arch)";

pub const ST_IDLE: &str = "idle";
pub const ST_LOADING: &str = "loading";
pub const ST_OK: &str = "ok";
pub const ST_PLAIN: &str = "plain";
pub const ST_NONE: &str = "none";
pub const ST_ERROR: &str = "error";

#[derive(Clone, Debug, Default, Deserialize)]
pub struct MusicTrack {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "artUrl")]
    pub art_url: String,
    #[serde(default)]
    pub length: f64,
    #[serde(default)]
    pub player: String,
    /// Playback state from QML `Media.playing`. Additive daemon-call
    /// field only: the `music` topic frame shape is unchanged and
    /// does not carry it; `bar_media` consumes it for `bar-media`.
    #[serde(default)]
    pub playing: bool,
    /// Transport availability from QML `Media.player.canGoPrevious`
    /// / `canGoNext`. Additive daemon-call fields only (never in the
    /// `music` topic frame); `bar_media` forwards them to the
    /// GPUI bar segment for the QML glyph dimming. `None` (absent)
    /// means unknown: no player push has carried caps yet, and it
    /// is distinct from a pushed `false`.
    #[serde(default, rename = "canGoPrevious")]
    pub can_go_previous: Option<bool>,
    #[serde(default, rename = "canGoNext")]
    pub can_go_next: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MusicLine {
    #[serde(rename = "t")]
    pub t: f64,
    #[serde(rename = "text")]
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct MusicFrame {
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub art: String,
    pub art_status: String,
    pub lyrics: Vec<MusicLine>,
    pub plain: Vec<String>,
    pub lyrics_status: String,
    pub canvas: String,
}

impl MusicFrame {
    pub fn to_value(&self) -> Value {
        json!({
            "key": self.key,
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "source": self.source,
            "art": self.art,
            "artStatus": self.art_status,
            "lyrics": self.lyrics,
            "plain": self.plain,
            "lyricsStatus": self.lyrics_status,
            "canvas": self.canvas,
        })
    }
}

// SHA-1 (no sha1 crate in deps); cache names must match Go's hex digest.
pub fn sha1_hex(s: &str) -> String {
    let digest = sha1(s.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[allow(clippy::all)]
fn sha1(msg: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (msg.len() as u64) * 8;
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in data.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let tmp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = tmp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

pub fn music_normalize(s: &str) -> String {
    let mapped: String = s
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c.is_whitespace() {
                c
            } else {
                ' '
            }
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn music_terms_overlap(want: &str, got: &str) -> bool {
    let a = music_normalize(want);
    let b = music_normalize(got);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a.contains(&b) || b.contains(&a) {
        return true;
    }
    let seen: HashSet<&str> = a.split_whitespace().filter(|w| w.len() > 3).collect();
    b.split_whitespace().any(|w| seen.contains(w))
}

const BRACKET_KEYWORDS: [&str; 16] = [
    "official",
    "lyric",
    "audio",
    "video",
    "visualizer",
    "visualiser",
    "remaster",
    "explicit",
    "hd",
    "hq",
    "4k",
    "mv",
    "m/v",
    "full album",
    "live session",
    "lyrics",
];

fn strip_bracket_decorations(title: &str) -> String {
    let chars: Vec<char> = title.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' || chars[i] == '[' {
            // find the next closer of either kind
            let mut j = i + 1;
            while j < chars.len() && chars[j] != ')' && chars[j] != ']' {
                j += 1;
            }
            if j < chars.len() {
                let inner: String = chars[i + 1..j].iter().collect::<String>().to_lowercase();
                if BRACKET_KEYWORDS.iter().any(|k| inner.contains(k)) {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn strip_trailer(title: &str) -> String {
    // `\s*[-|·]\s*(official\s+)?(music\s+)?(video|audio|lyrics?|visualizer|visualiser|hd|hq|4k)\s*$`
    let trimmed = title.trim_end();
    let lower = trimmed.to_lowercase();
    for kw in [
        "video",
        "audio",
        "lyrics",
        "lyric",
        "visualizer",
        "visualiser",
        "hd",
        "hq",
        "4k",
    ] {
        if let Some(rest) = lower.strip_suffix(kw) {
            // rest must end with optional "(music )?(official )?" then separator.
            let mut r = rest.trim_end();
            for pre in ["music", "official"] {
                if r.to_lowercase().ends_with(pre) {
                    r = r[..r.len() - pre.len()].trim_end();
                } else {
                    break;
                }
            }
            // Go order is (official)?(music)? — accept either order leniently,
            // then require a trailing separator char.
            if r.ends_with('-') || r.ends_with('|') || r.ends_with('·') {
                return trimmed[..trimmed.len() - kw.len()]
                    .trim_end()
                    .trim_end_matches(['-', '|', '·'])
                    .trim_end()
                    .to_string();
            }
            // try the other pre-order cut
            let mut r2 = rest.trim_end();
            for pre in ["official", "music"] {
                if r2.to_lowercase().ends_with(pre) {
                    r2 = r2[..r2.len() - pre.len()].trim_end();
                } else {
                    break;
                }
            }
            if r2.ends_with('-') || r2.ends_with('|') || r2.ends_with('·') {
                let cut = trimmed.len() - kw.len();
                let head = &trimmed[..cut];
                return head
                    .trim_end()
                    .trim_end_matches(['-', '|', '·'])
                    .trim_end()
                    .to_string();
            }
        }
    }
    title.to_string()
}

fn strip_feature_suffix(s: &str) -> String {
    // `\s*[\(\[]?\s*(feat\.?|ft\.?|featuring)\s+...$`
    let lower = s.to_lowercase();
    for kw in ["featuring", "feat.", "feat", "ft.", "ft"] {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(kw) {
            let at = search_from + rel;
            let before_ok = at == 0 || {
                let prev = lower.as_bytes()[at - 1];
                prev == b' ' || prev == b'(' || prev == b'[' || prev == b'\t'
            };
            let after = at + kw.len();
            let after_ok = after >= lower.len()
                || lower
                    .as_bytes()
                    .get(after)
                    .map(|b| *b == b' ' || *b == b'\t')
                    .unwrap_or(false);
            if before_ok && after_ok {
                let mut cut = at;
                while cut > 0 && (s.as_bytes()[cut - 1] == b' ' || s.as_bytes()[cut - 1] == b'\t') {
                    cut -= 1;
                }
                if cut > 0 && (s.as_bytes()[cut - 1] == b'(' || s.as_bytes()[cut - 1] == b'[') {
                    cut -= 1;
                    while cut > 0 && s.as_bytes()[cut - 1] == b' ' {
                        cut -= 1;
                    }
                }
                return s[..cut].to_string();
            }
            search_from = at + kw.len();
        }
    }
    s.to_string()
}

fn strip_topic_suffix(artist: &str) -> String {
    // `\s*-\s*topic\s*$` case-insensitive
    let trimmed = artist.trim_end();
    if trimmed.len() >= 5 && trimmed[trimmed.len() - 5..].eq_ignore_ascii_case("topic") {
        let head = trimmed[..trimmed.len() - 5].trim_end();
        if let Some(stripped) = head.strip_suffix('-') {
            return stripped.trim_end().to_string();
        }
    }
    artist.to_string()
}

pub fn music_search_terms(t: &MusicTrack) -> (String, String) {
    let mut title = t.title.trim().to_string();
    let mut artist = strip_topic_suffix(t.artist.trim());
    title = strip_bracket_decorations(&title);
    title = strip_trailer(&title);
    title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    title = title
        .trim_matches(|c| c == '-' || c == '|' || c == '·' || c == ' ')
        .trim()
        .to_string();
    if let Some((lead, rest)) = title.split_once(" - ") {
        let lead = lead.trim();
        let rest = rest.trim();
        if !rest.is_empty()
            && (artist.is_empty() || music_normalize(&artist) == music_normalize(lead))
        {
            artist = lead.to_string();
            title = rest.to_string();
        }
    }
    title = strip_feature_suffix(title.trim()).trim().to_string();
    artist = strip_feature_suffix(artist.trim()).trim().to_string();
    for sep in [", ", " & ", " x ", " X ", " / ", "; "] {
        if let Some(i) = artist.find(sep) {
            if i > 0 {
                artist = artist[..i].trim().to_string();
                break;
            }
        }
    }
    (title, artist)
}

pub fn music_is_browser(player: &str) -> bool {
    [
        "firefox",
        "chrome",
        "chromium",
        "brave",
        "vivaldi",
        "opera",
        "zen",
        "edge",
        "epiphany",
        "plasma-browser-integration",
    ]
    .iter()
    .any(|n| player.contains(n))
}

pub fn music_source_of(t: &MusicTrack) -> String {
    let player = t.player.to_lowercase();
    let link = t.url.to_lowercase();
    if player.contains("spotify") {
        return "spotify".to_string();
    }
    if player.contains("sidra") || player.contains("cider") || link.contains("music.apple.com") {
        return "applemusic".to_string();
    }
    if link.contains("music.youtube.com")
        || player.contains("ytmusic")
        || player.contains("youtube_music")
        || player.contains("youtubemusic")
    {
        return "ytmusic".to_string();
    }
    if link.contains("youtube.com") || link.contains("youtu.be") {
        return "youtube".to_string();
    }
    if link.starts_with("file://") {
        return "local".to_string();
    }
    if music_is_browser(&player) {
        return "browser".to_string();
    }
    "other".to_string()
}

fn yt_id_after(s: &str, marker: &str) -> Option<String> {
    let at = s.find(marker)? + marker.len();
    let id: String = s[at..].chars().take(11).collect();
    if id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(id)
    } else {
        None
    }
}

pub fn music_youtube_id(s: &str) -> Option<String> {
    if s.contains("youtube.com/") {
        if s.contains("watch?") {
            if let Some(id) = {
                let vpos = s.find("v=")?;
                let rest = &s[vpos + 2..];
                let id: String = rest.chars().take(11).collect();
                if id.len() == 11
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    Some(id)
                } else {
                    None
                }
            } {
                return Some(id);
            }
        }
        for marker in [
            "youtube.com/live/",
            "youtube.com/shorts/",
            "youtube.com/embed/",
        ] {
            if let Some(id) = yt_id_after(s, marker) {
                return Some(id);
            }
        }
    }
    yt_id_after(s, "youtu.be/")
}

pub fn music_youtube_id_of(t: &MusicTrack) -> String {
    music_youtube_id(&t.url)
        .or_else(|| music_ytimg_id(&t.art_url))
        .unwrap_or_default()
}

fn music_ytimg_id(raw: &str) -> Option<String> {
    // ^https?://i\d?.ytimg.com/vi(_webp)?/(ID)/
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))?;
    let rest = rest.strip_prefix('i')?;
    let rest = if let Some(r) = rest.strip_prefix(".ytimg.com/") {
        r
    } else {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        rest.strip_prefix(&format!("{digits}.ytimg.com/"))?
    };
    let rest = rest
        .strip_prefix("vi")
        .or_else(|| rest.strip_prefix("vi_webp"))?;
    let rest = rest.strip_prefix('/')?;
    let id: String = rest.chars().take(11).collect();
    if id.len() == 11
        && rest[11..].starts_with('/')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(id)
    } else {
        None
    }
}

pub fn music_upgrade_art(raw_in: &str) -> Vec<String> {
    if raw_in.is_empty() {
        return Vec::new();
    }
    let mut raw = raw_in.to_string();
    if raw.starts_with("file://") || raw.starts_with('/') {
        return vec![raw];
    }
    if let Some(rest) = raw.strip_prefix("https://open.spotify.com/image/") {
        raw = format!("https://i.scdn.co/image/{rest}");
    }
    if let Some(full) = spotify_full(&raw) {
        if full != raw {
            return vec![full, raw];
        }
        return vec![raw];
    }
    if let Some(id) = music_ytimg_id(&raw) {
        return vec![
            format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"),
            format!("https://i.ytimg.com/vi/{id}/sddefault.jpg"),
            format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
            raw,
        ];
    }
    if let Some(base) = google_art_base(&raw) {
        return vec![format!("{base}=w1000-h1000-l90-rj"), raw];
    }
    vec![raw]
}

fn spotify_full(raw: &str) -> Option<String> {
    // ^(https://i\.scdn\.co/image/ab67616d)[0-9a-f]{8}([0-9a-f]+)$
    let prefix = "https://i.scdn.co/image/ab67616d";
    let rest = raw.strip_prefix(prefix)?;
    if rest.len() < 8 {
        return None;
    }
    let (size, id) = rest.split_at(8);
    let hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    };
    if !hex(size) || !hex(id) || id.is_empty() {
        return None;
    }
    Some(format!("{prefix}0000b273{id}"))
}

fn google_art_base(raw: &str) -> Option<String> {
    // ^(https://[a-z0-9]+\.googleusercontent\.com/[^=]+)=.*$
    let rest = raw.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        || !host.ends_with(".googleusercontent.com")
    {
        return None;
    }
    let eq = path.find('=')?;
    if eq == 0 {
        return None;
    }
    Some(format!("https://{host}/{}", &path[..eq]))
}

pub fn music_art_candidates(t: &MusicTrack) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let add = |u: String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if !u.is_empty() && seen.insert(u.clone()) {
            out.push(u);
        }
    };
    for u in music_upgrade_art(t.art_url.trim()) {
        add(u, &mut out, &mut seen);
    }
    let id = music_youtube_id_of(t);
    if !id.is_empty() {
        for name in ["maxresdefault", "sddefault", "hqdefault"] {
            add(
                format!("https://i.ytimg.com/vi/{id}/{name}.jpg"),
                &mut out,
                &mut seen,
            );
        }
    }
    out
}

pub fn music_local_art(raw: &str) -> Option<String> {
    let path: String = if let Some(p) = raw.strip_prefix("file://") {
        // url.Parse(...).Path: strip scheme; drop query/fragment.
        let p = p.split(['?', '#']).next().unwrap_or("");
        p.to_string()
    } else if raw.starts_with('/') {
        raw.to_string()
    } else {
        return None;
    };
    if path.is_empty() {
        return None;
    }
    let meta = std::fs::metadata(&path).ok()?;
    if meta.is_dir() || meta.len() < MUS_MIN_ART_BYTES as u64 {
        return None;
    }
    Some(path)
}

pub fn music_is_image(body: &[u8]) -> bool {
    (body.len() > 3 && body[0] == 0xff && body[1] == 0xd8 && body[2] == 0xff)
        || (body.len() > 8 && &body[..8] == b"\x89PNG\r\n\x1a\n")
        || (body.len() > 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP")
        || (body.len() > 6 && &body[..6] == b"GIF89a")
}

pub fn music_art_ext(remote: &str) -> &'static str {
    let clean = remote.to_lowercase();
    let clean = clean.split(['?', '#']).next().unwrap_or(&clean);
    for ext in [".png", ".webp", ".jpeg", ".jpg", ".gif"] {
        if clean.ends_with(ext) {
            return match ext {
                ".png" => ".png",
                ".webp" => ".webp",
                ".jpeg" => ".jpeg",
                ".gif" => ".gif",
                _ => ".jpg",
            };
        }
    }
    ".jpg"
}

pub fn music_itunes_full_size(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    raw.replacen("/100x100bb.", "/1000x1000bb.", 1)
}

pub fn music_catalog_query(title: &str, artist: &str, album: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !artist.is_empty() {
        parts.push(artist);
    }
    if !album.is_empty() {
        parts.push(album);
    } else if !title.is_empty() {
        parts.push(title);
    }
    parts.join(" ")
}

pub fn parse_lrc(lrc: &str) -> Vec<MusicLine> {
    let mut out = Vec::new();
    for raw in lrc.split('\n') {
        let stamps = lrc_stamps(raw);
        if stamps.is_empty() {
            continue;
        }
        let last_end = stamps.last().unwrap().1;
        let text = raw[last_end..].trim().to_string();
        for (t, _) in &stamps {
            out.push(MusicLine {
                t: (*t * 1000.0).round() / 1000.0,
                text: text.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn lrc_stamps(raw: &str) -> Vec<(f64, usize)> {
    // \[(\d{1,3}):(\d{1,2}(?:[.:]\d{1,3})?)\]
    let b = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'[' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let m_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let m_len = j - m_start;
        if !(1..=3).contains(&m_len) || j >= b.len() || b[j] != b':' {
            i += 1;
            continue;
        }
        let minutes: f64 = raw[m_start..j].parse().unwrap_or(0.0);
        j += 1;
        let s_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let s_len = j - s_start;
        if !(1..=2).contains(&s_len) {
            i += 1;
            continue;
        }
        let mut sec_str = raw[s_start..j].to_string();
        if j < b.len() && (b[j] == b'.' || b[j] == b':') {
            let f_start = j + 1;
            let mut k = f_start;
            while k < b.len() && b[k].is_ascii_digit() {
                k += 1;
            }
            let f_len = k - f_start;
            if !(1..=3).contains(&f_len) {
                i += 1;
                continue;
            }
            sec_str.push('.');
            sec_str.push_str(&raw[f_start..k]);
            j = k;
        }
        if j >= b.len() || b[j] != b']' {
            i += 1;
            continue;
        }
        let seconds: f64 = sec_str.parse().unwrap_or(0.0);
        out.push((minutes * 60.0 + seconds, j + 1));
        i = j + 1;
    }
    out
}

pub fn plain_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut blank = false;
    for raw in text.split('\n') {
        let line = raw.trim();
        if line.is_empty() {
            if blank || out.is_empty() {
                continue;
            }
            blank = true;
            out.push(String::new());
            continue;
        }
        blank = false;
        out.push(line.to_string());
    }
    while out.last().map(|s| s.is_empty()).unwrap_or(false) {
        out.pop();
    }
    out
}

pub fn music_track_key(t: &MusicTrack) -> String {
    sha1_hex(
        &[
            t.title.trim(),
            t.artist.trim(),
            t.album.trim(),
            t.art_url.trim(),
            &format!("{}", t.length.round() as i64),
        ]
        .join("\x1f"),
    )
}

pub fn music_lyrics_cache_name(title: &str, artist: &str, album: &str, length: f64) -> String {
    format!(
        "{}.json",
        sha1_hex(
            &[
                music_normalize(title),
                music_normalize(artist),
                music_normalize(album),
                format!("{}", length.round() as i64),
            ]
            .join("\x1f")
        )
    )
}

pub fn spotify_track_id(t: &MusicTrack) -> String {
    let u = t.url.trim();
    if let Some(i) = u.find("open.spotify.com/track/") {
        let id = &u[i + "open.spotify.com/track/".len()..];
        let end = id.find(['?', '/', '#']).unwrap_or(id.len());
        return id[..end].to_string();
    }
    if let Some(i) = u.find("spotify:track:") {
        return u[i + "spotify:track:".len()..].to_string();
    }
    String::new()
}

pub fn canvas_file_for_in(dir: &Path, id: &str) -> String {
    if id.is_empty() {
        return String::new();
    }
    for ext in ["mp4", "webm", "mkv", "mov", "m4v", "gif"] {
        let p = dir.join(format!("{id}.{ext}"));
        if let Ok(m) = std::fs::metadata(&p) {
            if !m.is_dir() {
                return p.to_string_lossy().to_string();
            }
        }
    }
    String::new()
}

pub fn canvas_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::nightlight::home_dir().join(".config"));
    base.join("redku").join("canvas")
}

// ---------------------------------------------------------------------------
// lyrics: matching/scoring (pure)

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct LrclibTrack {
    #[serde(rename = "trackName", default)]
    pub track_name: String,
    #[serde(rename = "artistName", default)]
    pub artist_name: String,
    #[serde(rename = "albumName", default)]
    pub album_name: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(rename = "plainLyrics", default)]
    pub plain_lyrics: String,
    #[serde(rename = "syncedLyrics", default)]
    pub synced_lyrics: String,
}

pub fn lyrics_match(c: &LrclibTrack, title: &str, artist: &str, length: f64) -> bool {
    if c.instrumental {
        return false;
    }
    if c.synced_lyrics.is_empty() && c.plain_lyrics.trim().is_empty() {
        return false;
    }
    if !music_terms_overlap(title, &c.track_name) {
        return false;
    }
    if !artist.is_empty()
        && !c.artist_name.is_empty()
        && !music_terms_overlap(artist, &c.artist_name)
    {
        return false;
    }
    if length > 0.0 && c.duration > 0.0 && (length - c.duration).abs() > 10.0 {
        return false;
    }
    true
}

pub fn lyrics_score(c: &LrclibTrack, length: f64) -> f64 {
    let mut score = 0.0;
    if !c.synced_lyrics.is_empty() {
        score += 100.0;
    }
    if length > 0.0 && c.duration > 0.0 {
        score += 10.0 - (length - c.duration).abs().min(10.0);
    }
    score
}

pub fn lyrics_queries(title: &str, artist: &str) -> Vec<Vec<(String, String)>> {
    let mut out: Vec<Vec<(String, String)>> = Vec::new();
    if !artist.is_empty() {
        out.push(vec![
            ("track_name".into(), title.to_string()),
            ("artist_name".into(), artist.to_string()),
        ]);
    }
    out.push(vec![(
        "q".into(),
        format!("{} {}", title, artist).trim().to_string(),
    )]);
    if !artist.is_empty() {
        out.push(vec![("track_name".into(), title.to_string())]);
    }
    out
}

// lyrics cache (on-disk, Go musicLyricsCache)

#[derive(Serialize, Deserialize)]
pub struct LyricsCache {
    #[serde(rename = "status")]
    pub status: String,
    #[serde(rename = "lines")]
    pub lines: Option<Vec<MusicLine>>,
    #[serde(rename = "plain")]
    pub plain: Option<Vec<String>>,
    #[serde(rename = "at")]
    pub at: i64,
}

pub const MUSIC_MISS_TTL_SECS: i64 = 7 * 24 * 3600;

pub fn read_lyrics_cache(path: &Path) -> Option<(Vec<MusicLine>, Vec<String>, String)> {
    let raw = std::fs::read(path).ok()?;
    let c: LyricsCache = serde_json::from_slice(&raw).ok()?;
    match c.status.as_str() {
        ST_OK | ST_PLAIN => Some((
            c.lines.unwrap_or_default(),
            c.plain.unwrap_or_default(),
            c.status,
        )),
        ST_NONE => {
            let age = crate::nightlight::civiltime::now_epoch_secs() - c.at;
            if age < MUSIC_MISS_TTL_SECS {
                Some((Vec::new(), Vec::new(), ST_NONE.to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn write_lyrics_cache(path: &Path, lines: &[MusicLine], plain: &[String], status: &str) {
    if ![ST_OK, ST_PLAIN, ST_NONE].contains(&status) {
        return;
    }
    let Some(dir) = path.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let c = LyricsCache {
        status: status.to_string(),
        lines: if lines.is_empty() {
            None
        } else {
            Some(lines.to_vec())
        },
        plain: if plain.is_empty() {
            None
        } else {
            Some(plain.to_vec())
        },
        at: crate::nightlight::civiltime::now_epoch_secs(),
    };
    let Ok(body) = serde_json::to_vec(&c) else {
        return;
    };
    let tmp = {
        let mut s = path.as_os_str().to_os_string();
        s.push(".part");
        PathBuf::from(s)
    };
    if std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------------------
// state + resolution

pub struct MusicEndpoints {
    pub get_url: String,
    pub search_url: String,
    pub deezer_url: String,
    pub itunes_url: String,
}

impl Default for MusicEndpoints {
    fn default() -> Self {
        MusicEndpoints {
            get_url: MUS_LYRICS_GET_URL.to_string(),
            search_url: MUS_LYRICS_SEARCH_URL.to_string(),
            deezer_url: MUS_DEEZER_URL.to_string(),
            itunes_url: MUS_ITUNES_URL.to_string(),
        }
    }
}

struct Inner {
    gen: i64,
    key: String,
    frame: MusicFrame,
}

pub struct MusicState {
    topic: Arc<StateTopic>,
    client: reqwest::Client,
    dir: PathBuf,
    canvas_lib: PathBuf,
    endpoints: MusicEndpoints,
    handle: Option<tokio::runtime::Handle>,
    inner: Mutex<Inner>,
}

pub fn music_cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::nightlight::home_dir().join(".cache"));
    base.join("redku").join("music")
}

impl MusicState {
    pub fn new(topic: Arc<StateTopic>) -> MusicState {
        MusicState::with(
            topic,
            music_cache_dir(),
            canvas_dir(),
            MusicEndpoints::default(),
        )
    }

    pub fn with(
        topic: Arc<StateTopic>,
        dir: PathBuf,
        canvas_lib: PathBuf,
        endpoints: MusicEndpoints,
    ) -> MusicState {
        let client = reqwest::Client::builder()
            .timeout(MUS_HTTP_TIMEOUT)
            .user_agent(MUS_USER_AGENT)
            .build()
            .unwrap_or_default();
        MusicState {
            topic,
            client,
            dir,
            canvas_lib,
            endpoints,
            handle: tokio::runtime::Handle::try_current().ok(),
            inner: Mutex::new(Inner {
                gen: 0,
                key: String::new(),
                frame: MusicFrame::default(),
            }),
        }
    }

    pub fn publish(&self) {
        let frame = self.inner.lock().unwrap().frame.to_value();
        self.topic.publish_json(&frame);
    }

    #[allow(dead_code)]
    pub fn frame_value(&self) -> Value {
        self.inner.lock().unwrap().frame.to_value()
    }

    fn current(&self, gen: i64) -> bool {
        self.inner.lock().unwrap().gen == gen
    }

    fn set_art(&self, gen: i64, path: &str, status: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            if gen != inner.gen {
                return;
            }
            inner.frame.art = path.to_string();
            inner.frame.art_status = status.to_string();
        }
        self.publish();
    }

    fn set_canvas(&self, gen: i64, url: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            if gen != inner.gen {
                return;
            }
            inner.frame.canvas = url.to_string();
        }
        self.publish();
    }

    fn set_lyrics(&self, gen: i64, lines: Vec<MusicLine>, plain: Vec<String>, status: &str) {
        {
            let mut inner = self.inner.lock().unwrap();
            if gen != inner.gen {
                return;
            }
            inner.frame.lyrics = lines;
            inner.frame.plain = plain;
            inner.frame.lyrics_status = status.to_string();
        }
        self.publish();
    }

    async fn resolve_art(self: &Arc<Self>, gen: i64, t: MusicTrack) {
        for cand in music_art_candidates(&t) {
            if !self.current(gen) {
                return;
            }
            if let Some(path) = music_local_art(&cand) {
                self.set_art(gen, &path, ST_OK);
                return;
            }
            if let Ok(path) = self.cache_art(&cand).await {
                self.set_art(gen, &path, ST_OK);
                return;
            }
        }
        if !self.current(gen) {
            return;
        }
        for lookup in 0..2 {
            if !self.current(gen) {
                return;
            }
            let remote = if lookup == 0 {
                self.deezer_cover(&t).await.unwrap_or_default()
            } else {
                self.itunes_cover(&t).await.unwrap_or_default()
            };
            if remote.is_empty() {
                continue;
            }
            if let Ok(path) = self.cache_art(&remote).await {
                self.set_art(gen, &path, ST_OK);
                return;
            }
        }
        self.set_art(gen, "", ST_NONE);
    }

    async fn resolve_canvas(self: &Arc<Self>, gen: i64, t: MusicTrack) {
        let url = {
            let p = canvas_file_for_in(&self.canvas_lib, &spotify_track_id(&t));
            if p.is_empty() {
                String::new()
            } else {
                format!("file://{p}")
            }
        };
        self.set_canvas(gen, &url);
    }

    async fn resolve_lyrics(self: &Arc<Self>, gen: i64, t: MusicTrack) {
        let (title, artist) = music_search_terms(&t);
        if title.is_empty() {
            self.set_lyrics(gen, Vec::new(), Vec::new(), ST_NONE);
            return;
        }
        let cache = self
            .dir
            .join("lyrics")
            .join(music_lyrics_cache_name(&title, &artist, &t.album, t.length));
        if let Some((lines, plain, status)) = read_lyrics_cache(&cache) {
            self.set_lyrics(gen, lines, plain, &status);
            return;
        }
        if !self.current(gen) {
            return;
        }
        match self.fetch_lyrics(&title, &artist, &t.album, t.length).await {
            Ok((lines, plain, status)) => {
                write_lyrics_cache(&cache, &lines, &plain, &status);
                self.set_lyrics(gen, lines, plain, &status);
            }
            Err(_) => self.set_lyrics(gen, Vec::new(), Vec::new(), ST_ERROR),
        }
    }

    pub fn set_track_arc(self: &Arc<Self>, t: MusicTrack) {
        let key = music_track_key(&t);
        let (gen, empty) = {
            let mut inner = self.inner.lock().unwrap();
            if key == inner.key {
                return;
            }
            inner.gen += 1;
            let gen = inner.gen;
            inner.key = key.clone();
            let empty = t.title.trim().is_empty();
            inner.frame = if empty {
                MusicFrame {
                    key,
                    art_status: ST_NONE.to_string(),
                    lyrics_status: ST_IDLE.to_string(),
                    ..Default::default()
                }
            } else {
                MusicFrame {
                    key,
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    source: music_source_of(&t),
                    art_status: ST_LOADING.to_string(),
                    lyrics_status: ST_LOADING.to_string(),
                    ..Default::default()
                }
            };
            (gen, empty)
        };
        self.publish();
        if empty {
            return;
        }
        let Some(handle) = &self.handle else { return };
        let s1 = Arc::clone(self);
        let t1 = t.clone();
        handle.spawn(async move { s1.resolve_art(gen, t1).await });
        let s2 = Arc::clone(self);
        let t2 = t.clone();
        handle.spawn(async move { s2.resolve_lyrics(gen, t2).await });
        let s3 = Arc::clone(self);
        handle.spawn(async move { s3.resolve_canvas(gen, t).await });
    }

    pub async fn cache_art(&self, remote: &str) -> Result<String, String> {
        let dir = self.dir.join("art");
        let path = dir.join(format!("{}{}", sha1_hex(remote), music_art_ext(remote)));
        if let Ok(m) = std::fs::metadata(&path) {
            if m.len() >= MUS_MIN_ART_BYTES as u64 {
                return Ok(path.to_string_lossy().to_string());
            }
        }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let resp = self
            .client
            .get(remote)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("cover status {}", resp.status().as_u16()));
        }
        let mut body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
        if body.len() > MUS_MAX_ART_BYTES {
            body.truncate(MUS_MAX_ART_BYTES);
        }
        if body.len() < MUS_MIN_ART_BYTES || !music_is_image(&body) {
            return Err("cover is not an image".to_string());
        }
        let tmp = {
            let mut s = path.as_os_str().to_os_string();
            s.push(".part");
            PathBuf::from(s)
        };
        std::fs::write(&tmp, &body).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })?;
        Ok(path.to_string_lossy().to_string())
    }

    pub async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Err("not found".to_string());
        }
        if !status.is_success() {
            return Err(format!("provider status {}", status.as_u16()));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let limit = (4usize) << 20;
        let slice = if bytes.len() > limit {
            &bytes[..limit]
        } else {
            &bytes
        };
        serde_json::from_slice(slice).map_err(|e| e.to_string())
    }

    pub async fn fetch_lyrics(
        &self,
        title: &str,
        artist: &str,
        album: &str,
        length: f64,
    ) -> Result<(Vec<MusicLine>, Vec<String>, String), String> {
        self.fetch_lyrics_from(
            &self.endpoints.get_url,
            &self.endpoints.search_url,
            title,
            artist,
            album,
            length,
        )
        .await
    }

    pub async fn fetch_lyrics_from(
        &self,
        get_url: &str,
        search_url: &str,
        title: &str,
        artist: &str,
        album: &str,
        length: f64,
    ) -> Result<(Vec<MusicLine>, Vec<String>, String), String> {
        let mut reached = false;
        let mut best: Option<LrclibTrack> = None;
        let consider = |cands: Vec<LrclibTrack>, best: &mut Option<LrclibTrack>| {
            for c in cands {
                if !lyrics_match(&c, title, artist, length) {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some(b) => lyrics_score(&c, length) > lyrics_score(b, length),
                };
                if better {
                    *best = Some(c);
                }
            }
        };

        if !artist.is_empty() && !album.is_empty() && length > 0.0 {
            let url = format!(
                "{get_url}?track_name={}&artist_name={}&album_name={}&duration={}",
                urlenc(title),
                urlenc(artist),
                urlenc(album),
                length.round() as i64
            );
            if let Ok(one) = self.get_json::<LrclibTrack>(&url).await {
                reached = true;
                consider(vec![one], &mut best);
            }
        }

        if best
            .as_ref()
            .map(|b| b.synced_lyrics.is_empty())
            .unwrap_or(true)
        {
            for q in lyrics_queries(title, artist) {
                let qs = q
                    .iter()
                    .map(|(k, v)| format!("{k}={}", urlenc(v)))
                    .collect::<Vec<_>>()
                    .join("&");
                match self
                    .get_json::<Vec<LrclibTrack>>(&format!("{search_url}?{qs}"))
                    .await
                {
                    Ok(list) => {
                        reached = true;
                        consider(list, &mut best);
                        if best
                            .as_ref()
                            .map(|b| !b.synced_lyrics.is_empty())
                            .unwrap_or(false)
                        {
                            break;
                        }
                    }
                    Err(_) => continue,
                }
            }
        }

        let Some(best) = best else {
            if !reached {
                return Err("lyrics provider unreachable".to_string());
            }
            return Ok((Vec::new(), Vec::new(), ST_NONE.to_string()));
        };
        let lines = parse_lrc(&best.synced_lyrics);
        if !lines.is_empty() {
            return Ok((lines, Vec::new(), ST_OK.to_string()));
        }
        let plain = plain_lines(&best.plain_lyrics);
        if !plain.is_empty() {
            return Ok((Vec::new(), plain, ST_PLAIN.to_string()));
        }
        Ok((Vec::new(), Vec::new(), ST_NONE.to_string()))
    }

    pub async fn deezer_cover(&self, t: &MusicTrack) -> Result<String, String> {
        let (title, artist) = music_search_terms(t);
        let q = music_catalog_query(&title, &artist, &t.album);
        let url = format!("{}?q={}&limit=1", self.endpoints.deezer_url, urlenc(&q));
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            data: Vec<Data>,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            album: Album,
        }
        #[derive(Deserialize, Default)]
        struct Album {
            #[serde(rename = "cover_xl", default)]
            cover_xl: String,
            #[serde(rename = "cover_big", default)]
            cover_big: String,
        }
        let resp: Resp = self.get_json(&url).await?;
        let Some(first) = resp.data.into_iter().next() else {
            return Ok(String::new());
        };
        if !first.album.cover_xl.is_empty() {
            return Ok(first.album.cover_xl);
        }
        Ok(first.album.cover_big)
    }

    pub async fn itunes_cover(&self, t: &MusicTrack) -> Result<String, String> {
        let (title, artist) = music_search_terms(t);
        let q = music_catalog_query(&title, &artist, "");
        let url = format!(
            "{}?term={}&media=music&limit=1",
            self.endpoints.itunes_url,
            urlenc(&q)
        );
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            results: Vec<Result1>,
        }
        #[derive(Deserialize)]
        struct Result1 {
            #[serde(rename = "artworkUrl100", default)]
            artwork_url100: String,
        }
        let resp: Resp = self.get_json(&url).await?;
        let Some(first) = resp.results.into_iter().next() else {
            return Ok(String::new());
        };
        Ok(music_itunes_full_size(&first.artwork_url100))
    }
}

pub fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Shell-surface id for a GPUI bar transport click
/// (`music.transport`): `mpris:<verb>` where the verb is one of
/// the MprisWidget actions. Unknown verbs are rejected (None) so
/// a malformed call never publishes a junk surface id.
pub fn transport_surface_id(action: &str) -> Option<String> {
    match action {
        "previous" | "toggle-playing" | "next" => Some(format!("mpris:{action}")),
        _ => None,
    }
}

/// Shell-surface id for a GPUI bar media-panel click
/// (`music.panel`): the `mpris` toggle VariantRoot answers by
/// flipping `Theme.mprisVisible`.
pub const PANEL_SURFACE_ID: &str = "mpris";

pub fn register_music(daemon: &Daemon, bar: Arc<crate::media::bar_media::BarPublisher>) {
    let topic = daemon.register_topic("music");
    let state = Arc::new(MusicState::new(topic));
    state.publish();
    let s = Arc::clone(&state);
    daemon.register_call("music.track", move |args: Value| {
        let t: MusicTrack = serde_json::from_value(args).unwrap_or_default();
        let (title, artist, playing) = (t.title.clone(), t.artist.clone(), t.playing);
        let (can_prev, can_next) = (t.can_go_previous, t.can_go_next);
        s.set_track_arc(t);
        // Forwarded even when the track key is unchanged: a
        // playing flip alone must republish `bar-media` (the
        // `music` frame publish above dedupes by track key).
        bar.note_track(&title, &artist, playing, can_prev, can_next);
        Ok(json!({"ok": true}))
    });
    // GPUI bar media relays (the tray.panel pattern): the GPUI
    // segment cannot flip QML state or drive the MPRIS player
    // directly, so its clicks land here and ride the established
    // shell-surface topic (SurfaceFeed -> VariantRoot `mpris` /
    // `mpris:<verb>` cases), where the panel toggle and the
    // MprisSelect player verbs live. The daemon stamps the active
    // monitor, so both land on the output being clicked.
    let daemon_arc = daemon.arc();
    daemon.register_concurrent_call("music.panel", move |_raw| {
        if let Some(d) = &daemon_arc {
            crate::dispatch::publish_shell_surface(d, PANEL_SURFACE_ID);
        }
        Ok(Value::Null)
    });
    let daemon_arc = daemon.arc();
    daemon.register_concurrent_call("music.transport", move |raw| {
        let action = raw.get("action").and_then(Value::as_str).unwrap_or("");
        if let Some(id) = transport_surface_id(action) {
            if let Some(d) = &daemon_arc {
                // One-shot verb: request semantics (newest pending
                // replaces, repeats never cancel to nothing while
                // the shell is unsubscribed). Panels stay toggle.
                crate::dispatch::publish_shell_request(d, &id);
            }
        }
        Ok(Value::Null)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn music_track_caps_are_optional_unknown_until_pushed() {
        // M2 (round 3): an absent canGo* field (no player push yet)
        // is unknown (None), distinct from a pushed false; explicit
        // null deserialises to None as well.
        let bare: MusicTrack = serde_json::from_value(json!({"title": "T"})).unwrap();
        assert_eq!(bare.can_go_previous, None);
        assert_eq!(bare.can_go_next, None);
        let known: MusicTrack = serde_json::from_value(
            json!({"title": "T", "canGoPrevious": false, "canGoNext": true}),
        )
        .unwrap();
        assert_eq!(known.can_go_previous, Some(false));
        assert_eq!(known.can_go_next, Some(true));
        let nulled: MusicTrack =
            serde_json::from_value(json!({"title": "T", "canGoPrevious": null})).unwrap();
        assert_eq!(nulled.can_go_previous, None);
    }

    #[test]
    fn transport_surface_id_accepts_only_widget_verbs() {
        assert_eq!(
            transport_surface_id("previous").as_deref(),
            Some("mpris:previous")
        );
        assert_eq!(
            transport_surface_id("toggle-playing").as_deref(),
            Some("mpris:toggle-playing")
        );
        assert_eq!(transport_surface_id("next").as_deref(), Some("mpris:next"));
        assert_eq!(transport_surface_id(""), None);
        assert_eq!(transport_surface_id("seek"), None);
        assert_eq!(transport_surface_id("../escape"), None);
        assert_eq!(PANEL_SURFACE_ID, "mpris");
    }

    #[test]
    fn music_panel_and_transport_calls_relay_to_shell_surface() {
        // The GPUI bar media relays (tray.panel pattern): both
        // calls are concurrent and publish onto the shell-surface
        // topic (panel = keyed toggle, transport = request); an
        // unknown transport verb publishes nothing. Double-press
        // delivery semantics are pinned in dispatch tests.
        let daemon = Daemon::new_shared();
        let bar = crate::media::bar_media::BarPublisher::new(Arc::new(StateTopic::new()));
        register_music(&daemon, bar);
        for method in ["music.panel", "music.transport"] {
            assert_eq!(
                daemon.calls.order(method),
                crate::topics::CallOrder::Concurrent,
                "{method} must opt into concurrent execution"
            );
        }
        let panel = daemon
            .calls
            .get("music.panel")
            .expect("music.panel handler");
        panel(json!({})).unwrap();
        assert!(
            daemon.topic("shell-surface").is_some(),
            "music.panel must relay onto the shell-surface topic"
        );
        let transport = daemon
            .calls
            .get("music.transport")
            .expect("music.transport handler");
        transport(json!({"action": "next"})).unwrap();
        transport(json!({"action": "bogus"})).unwrap();
        transport(json!({})).unwrap();
    }

    // Simpler: each test builds its server with a closure over Arc.
    fn start_server<F>(f: F) -> (String, Arc<std::sync::atomic::AtomicU64>)
    where
        F: Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hits2 = Arc::clone(&hits);
        let f = Arc::new(f);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                hits2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let handler = Arc::clone(&f);
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, body) = handler(&path);
                    let reason = if status == 200 {
                        "OK"
                    } else if status == 404 {
                        "Not Found"
                    } else {
                        "Error"
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn test_state(dir: PathBuf) -> MusicState {
        MusicState::with(
            Arc::new(StateTopic::new()),
            dir,
            std::env::temp_dir(),
            MusicEndpoints::default(),
        )
    }

    #[test]
    fn music_frame_shape_unchanged_by_bar_slice() {
        // The `music` topic frame must keep its HEAD keys exactly:
        // `playing`/`levels` live only on `bar-media`, so the QML
        // subscriber never parses a 30 fps frame. A `playing` field
        // in the incoming call payload is accepted and not echoed.
        let t: MusicTrack = serde_json::from_value(json!({
            "title": "T", "artist": "A", "playing": true
        }))
        .unwrap();
        assert!(t.playing);
        let v = MusicFrame {
            title: t.title.clone(),
            artist: t.artist.clone(),
            ..Default::default()
        }
        .to_value();
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(|k| k.as_str()).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "album",
                "art",
                "artStatus",
                "artist",
                "canvas",
                "key",
                "lyrics",
                "lyricsStatus",
                "plain",
                "source",
                "title"
            ]
        );
        assert!(v.get("playing").is_none() && v.get("levels").is_none());
    }

    #[test]
    fn source_of_cases() {
        let cases: Vec<(MusicTrack, &str)> = vec![
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.spotify".into(),
                    ..Default::default()
                },
                "spotify",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.firefox.instance_1_10".into(),
                    url: "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                    ..Default::default()
                },
                "ytmusic",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.chromium.instance_2".into(),
                    url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                    ..Default::default()
                },
                "youtube",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.mpv".into(),
                    url: "file:///music/a.flac".into(),
                    ..Default::default()
                },
                "local",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.firefox.instance_3".into(),
                    ..Default::default()
                },
                "browser",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.sidra".into(),
                    ..Default::default()
                },
                "applemusic",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.cider.instance1".into(),
                    ..Default::default()
                },
                "applemusic",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.firefox.instance_9".into(),
                    url: "https://music.apple.com/us/album/x/1".into(),
                    ..Default::default()
                },
                "applemusic",
            ),
            (
                MusicTrack {
                    player: "org.mpris.MediaPlayer2.cmus".into(),
                    ..Default::default()
                },
                "other",
            ),
        ];
        for (t, want) in cases {
            assert_eq!(music_source_of(&t), want, "{t:?}");
        }
    }

    #[test]
    fn upgrade_art_spotify() {
        let got =
            music_upgrade_art("https://i.scdn.co/image/ab67616d00001e024a2b1e9b0e8ab0f5f0a3d1c2");
        assert_eq!(got.len(), 2);
        assert_eq!(
            got[0],
            "https://i.scdn.co/image/ab67616d0000b2734a2b1e9b0e8ab0f5f0a3d1c2"
        );
        assert_eq!(
            got[1],
            "https://i.scdn.co/image/ab67616d00001e024a2b1e9b0e8ab0f5f0a3d1c2"
        );
        let full = music_upgrade_art(&got[0].clone());
        assert_eq!(full.len(), 1);
    }

    #[test]
    fn upgrade_art_youtube_google() {
        let got = music_upgrade_art("https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg");
        assert_eq!(
            got[0],
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg"
        );
        let google = music_upgrade_art("https://lh3.googleusercontent.com/abc123=w60-h60-l90-rj");
        assert_eq!(google.len(), 2);
        assert_eq!(
            google[0],
            "https://lh3.googleusercontent.com/abc123=w1000-h1000-l90-rj"
        );
        assert_eq!(music_upgrade_art("file:///home/u/.cache/art.jpg").len(), 1);
        assert!(music_upgrade_art("").is_empty());
    }

    #[test]
    fn art_candidates_derive_youtube_thumb() {
        let got = music_art_candidates(&MusicTrack {
            url: "https://youtu.be/dQw4w9WgXcQ?t=10".into(),
            ..Default::default()
        });
        assert_eq!(
            got,
            vec![
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg".to_string(),
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/sddefault.jpg".to_string(),
                "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg".to_string(),
            ]
        );
    }

    #[test]
    fn search_terms_cases() {
        let cases: Vec<(MusicTrack, &str, &str)> = vec![
            (
                MusicTrack {
                    title: "Nothing But Thieves - Afterlife (Official Video)".into(),
                    ..Default::default()
                },
                "Afterlife",
                "Nothing But Thieves",
            ),
            (
                MusicTrack {
                    title: "Afterlife".into(),
                    artist: "Nothing But Thieves - Topic".into(),
                    ..Default::default()
                },
                "Afterlife",
                "Nothing But Thieves",
            ),
            (
                MusicTrack {
                    title: "Song - Live".into(),
                    artist: "Someone Else".into(),
                    ..Default::default()
                },
                "Song - Live",
                "Someone Else",
            ),
            (
                MusicTrack {
                    title: "Sunrise (feat. Someone)".into(),
                    artist: "Band".into(),
                    ..Default::default()
                },
                "Sunrise",
                "Band",
            ),
            (
                MusicTrack {
                    title: "Duet".into(),
                    artist: "First, Second".into(),
                    ..Default::default()
                },
                "Duet",
                "First",
            ),
            (
                MusicTrack {
                    title: "Afterlife [Lyrics]".into(),
                    artist: "Nothing But Thieves".into(),
                    ..Default::default()
                },
                "Afterlife",
                "Nothing But Thieves",
            ),
        ];
        for (t, want_t, want_a) in cases {
            let (title, artist) = music_search_terms(&t);
            assert_eq!((title.as_str(), artist.as_str()), (want_t, want_a), "{t:?}");
        }
    }

    #[test]
    fn parse_lrc_and_plain() {
        let lines =
            parse_lrc("[ti:x]\n[00:12.50]first\n[01:05.10][02:10.00]chorus\nnoise\n[00:30.00]");
        assert_eq!(
            lines,
            vec![
                MusicLine {
                    t: 12.5,
                    text: "first".into()
                },
                MusicLine {
                    t: 30.0,
                    text: "".into()
                },
                MusicLine {
                    t: 65.1,
                    text: "chorus".into()
                },
                MusicLine {
                    t: 130.0,
                    text: "chorus".into()
                },
            ]
        );
        assert_eq!(
            plain_lines("\n\nfirst\n\n\nsecond\n\n"),
            vec!["first", "", "second"]
        );
    }

    #[test]
    fn lyrics_match_and_score() {
        let base = LrclibTrack {
            track_name: "Afterlife".into(),
            artist_name: "Nothing But Thieves".into(),
            duration: 284.0,
            synced_lyrics: "[00:01.00]x".into(),
            ..Default::default()
        };
        assert!(lyrics_match(
            &base,
            "Afterlife",
            "Nothing But Thieves",
            284.0
        ));
        assert!(!lyrics_match(
            &base,
            "Afterlife",
            "Nothing But Thieves",
            150.0
        ));
        assert!(!lyrics_match(
            &base,
            "Afterlife",
            "Avenged Sevenfold",
            284.0
        ));
        let mut inst = base.clone();
        inst.instrumental = true;
        assert!(!lyrics_match(
            &inst,
            "Afterlife",
            "Nothing But Thieves",
            284.0
        ));
        let mut empty = base.clone();
        empty.synced_lyrics = String::new();
        assert!(!lyrics_match(
            &empty,
            "Afterlife",
            "Nothing But Thieves",
            284.0
        ));

        let synced = LrclibTrack {
            duration: 200.0,
            synced_lyrics: "x".into(),
            ..Default::default()
        };
        let plain = LrclibTrack {
            duration: 200.0,
            plain_lyrics: "x".into(),
            ..Default::default()
        };
        assert!(lyrics_score(&synced, 200.0) > lyrics_score(&plain, 200.0));
        let near = LrclibTrack {
            duration: 201.0,
            synced_lyrics: "x".into(),
            ..Default::default()
        };
        let far = LrclibTrack {
            duration: 208.0,
            synced_lyrics: "x".into(),
            ..Default::default()
        };
        assert!(lyrics_score(&near, 200.0) > lyrics_score(&far, 200.0));
    }

    #[test]
    fn track_key_ignores_repeated_metadata() {
        let a = MusicTrack {
            title: " Afterlife ".into(),
            artist: "Nothing But Thieves".into(),
            album: "Moral Panic".into(),
            length: 284.4,
            ..Default::default()
        };
        let b = MusicTrack {
            length: 284.2,
            ..a.clone()
        };
        assert_eq!(music_track_key(&a), music_track_key(&b));
        let mut c = b.clone();
        c.art_url = "https://i.scdn.co/image/x".into();
        assert_ne!(music_track_key(&b), music_track_key(&c));
    }

    #[test]
    fn lyrics_cache_round_trip() {
        let dir =
            std::env::temp_dir().join(format!("redku-music-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lyrics.json");
        let lines = vec![MusicLine {
            t: 1.0,
            text: "a".into(),
        }];
        write_lyrics_cache(&path, &lines, &[], ST_OK);
        let (got, _, status) = read_lyrics_cache(&path).unwrap();
        assert_eq!(status, ST_OK);
        assert_eq!(got, lines);
        // stale miss refetched
        let stale = LyricsCache {
            status: ST_NONE.into(),
            lines: None,
            plain: None,
            at: crate::nightlight::civiltime::now_epoch_secs() - 8 * 24 * 3600,
        };
        std::fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(read_lyrics_cache(&path).is_none());
    }

    #[tokio::test]
    async fn fetch_lyrics_prefers_synced() {
        let searched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let searched2 = Arc::clone(&searched);
        let (base, _hits) = start_server(move |path: &str| {
            if path.starts_with("/api/get") {
                (
                    200,
                    json!({
                        "trackName": "Afterlife", "artistName": "Nothing But Thieves",
                        "duration": 284, "plainLyrics": "no timestamps"
                    })
                    .to_string()
                    .into_bytes(),
                )
            } else {
                searched2.store(true, std::sync::atomic::Ordering::SeqCst);
                (
                    200,
                    json!([
                        {"trackName":"Afterlife","artistName":"Other Band","duration":284,"syncedLyrics":"[00:02.00]wrong"},
                        {"trackName":"Afterlife","artistName":"Nothing But Thieves","duration":284,"syncedLyrics":"[00:01.00]right"}
                    ])
                    .to_string().into_bytes(),
                )
            }
        });
        let s = test_state(std::env::temp_dir());
        let (lines, plain, status) = s
            .fetch_lyrics_from(
                &format!("{base}/api/get"),
                &format!("{base}/api/search"),
                "Afterlife",
                "Nothing But Thieves",
                "Moral Panic",
                284.0,
            )
            .await
            .unwrap();
        assert!(searched.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(status, ST_OK);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "right");
        assert!(plain.is_empty());
    }

    #[tokio::test]
    async fn fetch_lyrics_falls_back_to_plain() {
        let (base, _hits) = start_server(|path: &str| {
            if path.starts_with("/api/get") {
                (404, Vec::new())
            } else {
                (
                    200,
                    json!([{"trackName":"Afterlife","artistName":"Nothing But Thieves","duration":284,"plainLyrics":"one\ntwo"}])
                        .to_string().into_bytes(),
                )
            }
        });
        let s = test_state(std::env::temp_dir());
        let (lines, plain, status) = s
            .fetch_lyrics_from(
                &format!("{base}/api/get"),
                &format!("{base}/api/search"),
                "Afterlife",
                "Nothing But Thieves",
                "Moral Panic",
                284.0,
            )
            .await
            .unwrap();
        assert_eq!(status, ST_PLAIN);
        assert!(lines.is_empty());
        assert_eq!(plain.len(), 2);
    }

    #[tokio::test]
    async fn fetch_lyrics_unreachable_is_error() {
        let (base, _hits) = start_server(|_path: &str| (500, Vec::new()));
        let s = test_state(std::env::temp_dir());
        let res = s
            .fetch_lyrics_from(
                &format!("{base}/api/get"),
                &format!("{base}/api/search"),
                "Afterlife",
                "Nothing But Thieves",
                "Moral Panic",
                284.0,
            )
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn cache_art_rejects_non_image() {
        let jpeg = {
            let mut b = vec![0u8; MUS_MIN_ART_BYTES + 16];
            b[0] = 0xff;
            b[1] = 0xd8;
            b[2] = 0xff;
            b
        };
        let jpeg2 = jpeg.clone();
        let (base, hits) = start_server(move |path: &str| {
            if path.starts_with("/missing.jpg") {
                (200, b"<html>404</html>".to_vec())
            } else {
                (200, jpeg2.clone())
            }
        });
        let dir = std::env::temp_dir().join(format!("redku-music-art-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = test_state(dir.clone());
        assert!(s.cache_art(&format!("{base}/missing.jpg")).await.is_err());
        let path = s.cache_art(&format!("{base}/cover.jpg")).await.unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert!(meta.len() >= MUS_MIN_ART_BYTES as u64);
        let before = hits.load(std::sync::atomic::Ordering::SeqCst);
        let again = s.cache_art(&format!("{base}/cover.jpg")).await.unwrap();
        assert_eq!(again, path);
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), before);
        let _ = dir;
    }

    #[test]
    fn local_art_needs_real_file() {
        let dir =
            std::env::temp_dir().join(format!("redku-music-local-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cover.jpg");
        let mut body = vec![0u8; MUS_MIN_ART_BYTES + 16];
        body[0] = 0xff;
        body[1] = 0xd8;
        body[2] = 0xff;
        std::fs::write(&path, &body).unwrap();
        assert_eq!(
            music_local_art(&format!("file://{}", path.display())),
            Some(path.to_string_lossy().to_string())
        );
        assert!(music_local_art(&format!("file://{}/gone.jpg", dir.display())).is_none());
        assert!(music_local_art("https://example.com/a.jpg").is_none());
    }

    #[test]
    fn itunes_and_spotify_id_and_canvas() {
        assert_eq!(
            music_itunes_full_size("https://is1-ssl.mzstatic.com/image/thumb/x/100x100bb.jpg"),
            "https://is1-ssl.mzstatic.com/image/thumb/x/1000x1000bb.jpg"
        );
        for (url, want) in [
            (
                "https://open.spotify.com/track/5RBOcBpJXaNnHCGViJmYhh",
                "5RBOcBpJXaNnHCGViJmYhh",
            ),
            (
                "https://open.spotify.com/track/5RBOcBpJXaNnHCGViJmYhh?si=abc",
                "5RBOcBpJXaNnHCGViJmYhh",
            ),
            (
                "spotify:track:5RBOcBpJXaNnHCGViJmYhh",
                "5RBOcBpJXaNnHCGViJmYhh",
            ),
            ("https://music.youtube.com/watch?v=x", ""),
            ("", ""),
        ] {
            let t = MusicTrack {
                url: url.into(),
                ..Default::default()
            };
            assert_eq!(spotify_track_id(&t), want, "{url}");
        }
        let dir = std::env::temp_dir().join(format!("redku-canvas-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let id = "5RBOcBpJXaNnHCGViJmYhh";
        assert_eq!(canvas_file_for_in(&dir, id), "");
        let want = dir.join(format!("{id}.mp4"));
        std::fs::write(&want, "x").unwrap();
        assert_eq!(
            canvas_file_for_in(&dir, id),
            want.to_string_lossy().to_string()
        );
        assert_eq!(canvas_file_for_in(&dir, ""), "");
    }

    #[test]
    fn sha1_known_vectors() {
        assert_eq!(sha1_hex(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex("The quick brown fox jumps over the lazy dog"),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }
}
