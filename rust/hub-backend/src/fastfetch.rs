//! The fastfetch readout model: `config.jsonc` parsed (comments stripped for
//! parsing, the two `redku:` marker comments preserved across a rewrite),
//! normalised into rows, and rebuilt. Mirrors `fastfetch.go`. Only the parts
//! the rice capture/apply path uses are ported; the Hub's readout editor is
//! not part of this backend slice.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::atomic_write_bytes;

pub const FF_TAN: &str = "143;135;112";
pub const FF_BRIGHT: &str = "243;237;225";
pub const FF_DIM: &str = "58;46;36";
pub const FF_ACCENT: &str = "226;52;42";
pub const FF_PALETTE_FIXED: &str = "fixed";
pub const FF_PALETTE_WALLPAPER: &str = "wallpaper";
pub const FF_BASE_OS_TOKEN: &str = "{$REDKU_BASE_OS}";
const FF_DITHER_SUFFIX: &str = ".1bit.png";

pub fn fastfetch_dir() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base).join("fastfetch"),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config/fastfetch"),
    }
}

pub fn fastfetch_config_path() -> PathBuf {
    fastfetch_dir().join("config.jsonc")
}

fn cache_home() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default()).join(".cache"),
    }
}

fn fastfetch_palette_path() -> PathBuf {
    cache_home().join("redku/colors.json")
}

fn fastfetch_palette_state_path() -> PathBuf {
    // filepath.Dir(fastfetchDir()) is the config home.
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base).join("redku/fastfetch.json"),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".config/redku/fastfetch.json"),
    }
}

fn ff_renderer_line(config: &[u8]) -> String {
    let text = String::from_utf8_lossy(config);
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("//") else {
            continue;
        };
        let rest = rest.trim_start_matches(['\t', ' ']);
        let Some(rest) = rest.strip_prefix("redku:renderer") else {
            continue;
        };
        if !rest.starts_with(['\t', ' ']) {
            continue;
        }
        let token = rest.trim();
        if !token.is_empty() && !token.contains(['\t', ' ']) {
            return token.to_string();
        }
    }
    String::new()
}

fn ff_recolor_line(config: &[u8]) -> String {
    let text = String::from_utf8_lossy(config);
    for line in text.lines() {
        let trimmed = line.trim_start_matches(['\t', ' ']);
        let Some(rest) = trimmed.strip_prefix("//") else {
            continue;
        };
        let rest = rest.trim_start_matches(['\t', ' ']);
        let Some(rest) = rest.strip_prefix("redku:recolor") else {
            continue;
        };
        if rest.starts_with(['\t', ' ']) {
            return rest.trim().to_string();
        }
    }
    String::new()
}

fn ff_with_markers(config: &[u8], renderer: &str, recolor: &str) -> Vec<u8> {
    let mut head = String::new();
    if !renderer.is_empty() {
        head.push_str(&format!("// redku:renderer {renderer}\n"));
    }
    if !recolor.is_empty() {
        head.push_str(&format!("// redku:recolor {recolor}\n"));
    }
    let mut out = head.into_bytes();
    out.extend_from_slice(config);
    out
}

pub fn ff_base_os() -> String {
    if let Ok(base) = std::env::var("REDKU_BASE_OS") {
        return base;
    }
    if let Ok(output) = std::process::Command::new("redku-base-os").output() {
        if output.status.success() {
            let base = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !base.is_empty() {
                return base;
            }
        }
    }
    "Linux".to_string()
}

/// Strips // line and /* */ block comments, leaving comment-like text inside
/// string literals intact.
pub fn strip_jsonc(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let (mut in_str, mut esc, mut in_line, mut in_block, mut skip) =
        (false, false, false, false, false);
    for (i, &c) in input.iter().enumerate() {
        if skip {
            skip = false;
            continue;
        }
        let next = input.get(i + 1).copied();
        if in_line {
            if c == b'\n' {
                in_line = false;
                out.push(c);
            }
        } else if in_block {
            if c == b'*' && next == Some(b'/') {
                in_block = false;
                skip = true;
            }
        } else if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
        } else if c == b'"' {
            in_str = true;
            out.push(c);
        } else if c == b'/' && next == Some(b'/') {
            in_line = true;
            skip = true;
        } else if c == b'/' && next == Some(b'*') {
            in_block = true;
            skip = true;
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FfLogo {
    pub kind: String,
    pub source: String,
    pub width: i64,
    pub height: i64,
    pub padding: i64,
    #[serde(rename = "paddingRight")]
    pub padding_right: i64,
    #[serde(rename = "paddingTop")]
    pub padding_top: i64,
    pub dither: bool,
}

impl Default for FfLogo {
    fn default() -> FfLogo {
        FfLogo {
            kind: "none".to_string(),
            source: String::new(),
            width: 28,
            height: 14,
            padding: 3,
            padding_right: 5,
            padding_top: 5,
            dither: false,
        }
    }
}

fn is_false_flag(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FfRow {
    pub kind: String,
    pub enabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub module: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(rename = "storedText", skip_serializing_if = "String::is_empty")]
    pub stored_text: String,
    #[serde(rename = "textEdited", skip_serializing_if = "is_false_flag")]
    pub text_edited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FfModel {
    pub logo: FfLogo,
    pub accent: String,
    pub palette: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub renderer: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recolor: String,
    pub rows: Vec<FfRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub schema: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct FfPalette {
    pub keys: String,
    pub title: String,
    pub muted: String,
    pub section: String,
    pub rule: String,
    pub percent_green: String,
    pub percent_yellow: String,
    pub percent_red: String,
    pub roles: std::collections::BTreeMap<String, String>,
}

fn ff_palette_mode(mode: &str) -> String {
    if mode == FF_PALETTE_WALLPAPER {
        FF_PALETTE_WALLPAPER.to_string()
    } else {
        FF_PALETTE_FIXED.to_string()
    }
}

pub fn read_fastfetch_palette_mode() -> String {
    if let Ok(body) = std::fs::read(fastfetch_palette_state_path()) {
        if let Ok(state) = serde_json::from_slice::<Value>(&body) {
            let mode = state.get("palette").and_then(|v| v.as_str()).unwrap_or("");
            return ff_palette_mode(mode);
        }
    }
    if load_fastfetch_palette().is_err() {
        return FF_PALETTE_FIXED.to_string();
    }
    FF_PALETTE_WALLPAPER.to_string()
}

fn ff_hex_rgb(value: &str) -> Option<String> {
    let valid = value.len() == 7
        && value.starts_with('#')
        && value[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !valid {
        return None;
    }
    let r = u8::from_str_radix(&value[1..3], 16).ok()?;
    let g = u8::from_str_radix(&value[3..5], 16).ok()?;
    let b = u8::from_str_radix(&value[5..7], 16).ok()?;
    Some(format!("{r};{g};{b}"))
}

pub fn load_fastfetch_palette() -> Result<FfPalette, String> {
    let body = std::fs::read(fastfetch_palette_path())
        .map_err(|err| format!("read Fastfetch wallpaper palette: {err}"))?;
    let value: Value = serde_json::from_slice(&body)
        .map_err(|err| format!("parse Fastfetch wallpaper palette: {err}"))?;
    let Some(map) = value.as_object() else {
        return Err("parse Fastfetch wallpaper palette: not an object".to_string());
    };
    let mut roles = std::collections::BTreeMap::new();
    for (name, raw) in map {
        let Some(text) = raw.as_str() else {
            return Err(format!(
                "Fastfetch wallpaper palette has invalid {name} colour"
            ));
        };
        if ff_hex_rgb(text).is_none() {
            return Err(format!(
                "Fastfetch wallpaper palette has invalid {name} colour"
            ));
        }
        roles.insert(name.clone(), text.to_string());
    }
    let pick = |names: &[&str]| -> Result<String, String> {
        for name in names {
            if let Some(rgb) = roles.get(*name).and_then(|v| ff_hex_rgb(v)) {
                return Ok(rgb);
            }
        }
        Err(format!(
            "Fastfetch wallpaper palette is missing {}",
            names[0]
        ))
    };
    Ok(FfPalette {
        keys: pick(&["primary", "color4", "foreground"])?,
        title: pick(&["foreground", "onSurface", "color15", "color7"])?,
        muted: pick(&["onSurfaceVariant", "color8", "foreground"])?,
        section: pick(&["primary", "color4", "foreground"])?,
        rule: pick(&["outlineVariant", "color0", "background"])?,
        percent_green: pick(&["tertiary", "color2", "primary"])?,
        percent_yellow: pick(&["secondary", "color3", "primary"])?,
        percent_red: pick(&["error", "color1", "primary"])?,
        roles,
    })
}

pub fn load_fastfetch() -> Result<FfModel, String> {
    let raw = match std::fs::read(fastfetch_config_path()) {
        Ok(raw) => raw,
        Err(_) => {
            let mut model = default_fastfetch_model();
            model.palette = read_fastfetch_palette_mode();
            return Ok(model);
        }
    };
    // Go unmarshals onto a struct; unknown keys are ignored.
    let doc: Value = serde_json::from_slice(&strip_jsonc(&raw))
        .map_err(|err| format!("parse config.jsonc: {err}"))?;
    let schema = doc
        .get("$schema")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let display = doc.get("display").cloned();
    let logo = doc
        .get("logo")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    let modules: Vec<Value> = doc
        .get("modules")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let base_os = ff_base_os();
    let rows = modules
        .iter()
        .map(|m| ff_normalize_module(m, &base_os))
        .collect();
    Ok(FfModel {
        schema,
        display: display.clone(),
        accent: ff_display_accent(display.as_ref()),
        palette: read_fastfetch_palette_mode(),
        logo: ff_normalize_logo(&logo),
        renderer: ff_renderer_line(&raw),
        recolor: ff_recolor_line(&raw),
        rows,
    })
}

fn ff_normalize_logo(logo: &Map<String, Value>) -> FfLogo {
    let mut out = FfLogo::default();
    if logo.is_empty() {
        return out;
    }
    let kind = logo.get("type").and_then(|v| v.as_str()).unwrap_or("");
    out.kind = match kind {
        "kitty" | "kitty-direct" | "kitty-icat" | "chafa" | "sixel" | "iterm" | "raw" => "image",
        "file" | "file-raw" | "data" | "data-raw" => "ascii",
        "builtin" | "small" => "builtin",
        _ => "none",
    }
    .to_string();
    if let Some(source) = logo.get("source").and_then(|v| v.as_str()) {
        out.source = source.to_string();
    }
    if let Some(width) = logo.get("width").and_then(|v| v.as_i64()) {
        out.width = width;
    }
    if let Some(height) = logo.get("height").and_then(|v| v.as_i64()) {
        out.height = height;
    }
    match logo.get("padding") {
        Some(Value::Number(n)) => out.padding = n.as_i64().unwrap_or(out.padding),
        Some(Value::Object(padding)) => {
            if let Some(left) = padding.get("left").and_then(|v| v.as_i64()) {
                out.padding = left;
            }
            if let Some(right) = padding.get("right").and_then(|v| v.as_i64()) {
                out.padding_right = right;
            }
            if let Some(top) = padding.get("top").and_then(|v| v.as_i64()) {
                out.padding_top = top;
            }
        }
        _ => {}
    }
    out.dither = ff_is_dithered(&out.source);
    out
}

fn ff_normalize_module(raw: &Value, base_os: &str) -> FfRow {
    let bare = |kind: &str, label: &str| FfRow {
        kind: kind.to_string(),
        enabled: true,
        label: label.to_string(),
        module: String::new(),
        key: String::new(),
        text: String::new(),
        stored_text: String::new(),
        text_edited: false,
        raw: Some(raw.clone()),
    };
    if raw.as_str().is_some() {
        return bare("break", "Spacer");
    }
    let module_type = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let key = raw.get("key").and_then(|v| v.as_str()).unwrap_or("");
    let format = raw.get("format").and_then(|v| v.as_str()).unwrap_or("");
    match module_type {
        "title" => bare("title", "Host / user"),
        "custom" => {
            if ff_strip_ansi(format).contains('─') {
                let mut row = bare("header", "Section header");
                row.text = ff_header_label(format);
                row
            } else {
                let text = ff_tagline_text(format);
                let mut row = bare("tagline", "Tagline");
                row.text = text.replace(FF_BASE_OS_TOKEN, base_os);
                row.stored_text = text;
                row
            }
        }
        "colors" => bare("colors", "Colour swatches"),
        _ => {
            let label = if key.is_empty() {
                ff_title_case(module_type)
            } else {
                key.to_string()
            };
            let mut row = bare("module", &label);
            row.module = module_type.to_string();
            row.key = key.to_string();
            row
        }
    }
}

pub fn ff_strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next == 'm' {
                    break;
                }
                if !next.is_ascii_digit() && next != ';' {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn styled_span(format: &str, opener: &str) -> Option<String> {
    let start = format.find(opener)? + opener.len();
    let rest = &format[start..];
    let end = rest.find("\x1b[0m")?;
    Some(rest[..end].to_string())
}

fn ff_tagline_text(format: &str) -> String {
    if let Some(captured) = styled_span(format, &format!("\x1b[38;2;{FF_TAN}m")) {
        return captured;
    }
    let stripped = ff_strip_ansi(format);
    stripped.trim().trim_start_matches('■').trim().to_string()
}

fn ff_header_label(format: &str) -> String {
    if let Some(captured) = styled_span(format, &format!("\x1b[1;38;2;{FF_BRIGHT}m")) {
        return captured;
    }
    ff_strip_ansi(format)
        .trim_matches(['─', ' '])
        .trim()
        .to_string()
}

fn rgb_triple_at(bytes: &[u8], start: usize) -> Option<String> {
    let mut groups = 0;
    let mut j = start;
    while j < bytes.len() {
        let group_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j == group_start {
            return None;
        }
        groups += 1;
        if groups == 3 {
            return std::str::from_utf8(&bytes[start..j])
                .ok()
                .map(|s| s.to_string());
        }
        if j < bytes.len() && bytes[j] == b';' {
            j += 1;
        } else {
            return None;
        }
    }
    None
}

/// First `R;G;B` triple in `input` (the readout keys colour). Mirrors
/// `(?:38;2;)?([0-9]+;[0-9]+;[0-9]+)`: at each position the optional
/// true-colour prefix is consumed before the bare triple is tried.
fn ff_first_rgb_triple(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            if input[i..].starts_with("38;2;") {
                if let Some(triple) = rgb_triple_at(bytes, i + 5) {
                    return Some(triple);
                }
            }
            if let Some(triple) = rgb_triple_at(bytes, i) {
                return Some(triple);
            }
        }
        i += 1;
    }
    None
}

fn ff_display_accent(display: Option<&Value>) -> String {
    let Some(display) = display else {
        return FF_ACCENT.to_string();
    };
    let color = display.get("color");
    let keys = color
        .and_then(|c| c.get("keys"))
        .and_then(|k| k.as_str())
        .map(|s| s.to_string())
        .or_else(|| color.and_then(|c| c.as_str()).map(|s| s.to_string()))
        .unwrap_or_default();
    ff_first_rgb_triple(&keys).unwrap_or_else(|| FF_ACCENT.to_string())
}

struct FfOutLogo {
    logo_type: String,
    source: String,
    width: i64,
    height: i64,
    padding: Option<Map<String, Value>>,
}

fn ff_build_logo(logo: &FfLogo) -> FfOutLogo {
    let mut out = FfOutLogo {
        logo_type: String::new(),
        source: String::new(),
        width: logo.width,
        height: logo.height,
        padding: None,
    };
    match logo.kind.as_str() {
        "image" => {
            out.logo_type = "kitty-direct".to_string();
            out.source = logo.source.clone();
        }
        "ascii" => {
            out.logo_type = "file".to_string();
            out.source = logo.source.clone();
        }
        "builtin" => {
            out.logo_type = "builtin".to_string();
            out.width = 0;
            out.height = 0;
        }
        _ => {
            out.logo_type = "none".to_string();
            out.width = 0;
            out.height = 0;
        }
    }
    if out.logo_type != "none" && out.logo_type != "builtin" {
        let mut padding = Map::new();
        padding.insert("top".to_string(), Value::from(logo.padding_top));
        padding.insert("right".to_string(), Value::from(logo.padding_right));
        padding.insert("left".to_string(), Value::from(logo.padding));
        out.padding = Some(padding);
    }
    out
}

fn ff_apply_accent_to_display(display: &Option<Value>, accent: &str) -> Value {
    let mut doc = match display {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let mut color = match doc.get("color") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    color.insert("keys".to_string(), Value::String(format!("38;2;{accent}")));
    doc.insert("color".to_string(), Value::Object(color));
    Value::Object(doc)
}

pub fn build_fastfetch(model: &FfModel) -> Result<Vec<u8>, String> {
    let accent = if ff_first_rgb_triple(&model.accent).is_some() {
        model.accent.clone()
    } else {
        FF_ACCENT.to_string()
    };
    let mut modules: Vec<Value> = Vec::new();
    for row in &model.rows {
        if !row.enabled {
            continue;
        }
        if let Some(built) = ff_build_row(row, &accent)? {
            modules.push(built);
        }
    }
    let logo = ff_build_logo(&model.logo);
    let mut logo_value = Map::new();
    logo_value.insert("type".to_string(), Value::String(logo.logo_type.clone()));
    if !logo.source.is_empty() {
        logo_value.insert("source".to_string(), Value::String(logo.source));
    }
    if logo.width != 0 {
        logo_value.insert("width".to_string(), Value::from(logo.width));
    }
    if logo.height != 0 {
        logo_value.insert("height".to_string(), Value::from(logo.height));
    }
    if let Some(padding) = logo.padding {
        logo_value.insert("padding".to_string(), Value::Object(padding));
    }
    let mut config = Map::new();
    if !model.schema.is_empty() {
        config.insert("$schema".to_string(), Value::String(model.schema.clone()));
    }
    config.insert("logo".to_string(), Value::Object(logo_value));
    config.insert(
        "display".to_string(),
        ff_apply_accent_to_display(&model.display, &accent),
    );
    config.insert("modules".to_string(), Value::Array(modules));
    let body =
        serde_json::to_string_pretty(&Value::Object(config)).map_err(|err| err.to_string())?;
    let mut bytes = ff_with_markers(body.as_bytes(), &model.renderer, &model.recolor);
    bytes.push(b'\n');
    Ok(bytes)
}

fn ff_build_row(row: &FfRow, accent: &str) -> Result<Option<Value>, String> {
    match row.kind.as_str() {
        "break" => Ok(Some(
            row.raw
                .clone()
                .unwrap_or_else(|| Value::String("break".to_string())),
        )),
        "tagline" => Ok(Some(ff_custom_module(&ff_tagline_format(
            accent,
            &ff_tagline_build_text(row),
        )))),
        "header" => Ok(Some(ff_custom_module(&ff_header_format(accent, &row.text)))),
        "module" => {
            let mut obj = match &row.raw {
                Some(Value::Object(map)) => map.clone(),
                _ => Map::new(),
            };
            if !obj.contains_key("type") {
                obj.insert("type".to_string(), Value::String(row.module.clone()));
            }
            if !row.key.is_empty() {
                obj.insert("key".to_string(), Value::String(row.key.clone()));
            }
            Ok(Some(Value::Object(obj)))
        }
        _ => Ok(row.raw.clone()),
    }
}

fn ff_custom_module(format: &str) -> Value {
    serde_json::json!({"type": "custom", "format": format})
}

fn ff_tagline_build_text(row: &FfRow) -> String {
    if !row.text_edited && !row.stored_text.is_empty() {
        row.stored_text.clone()
    } else {
        row.text.clone()
    }
}

fn ff_tagline_format(accent: &str, text: &str) -> String {
    ff_tagline_styled(accent, FF_TAN, text)
}

fn ff_tagline_styled(section: &str, muted: &str, text: &str) -> String {
    format!("\x1b[38;2;{section}m■\x1b[0m \x1b[38;2;{muted}m{text}\x1b[0m")
}

fn ff_header_format(accent: &str, label: &str) -> String {
    ff_header_styled(accent, FF_BRIGHT, FF_DIM, label)
}

fn ff_header_styled(section: &str, title: &str, rule_color: &str, label: &str) -> String {
    let count = label.chars().count() as i64;
    let n = (32 - count).max(4);
    let rule = "─".repeat(n as usize);
    format!(
        "\x1b[38;2;{section}m──\x1b[0m \x1b[1;38;2;{title}m{label}\x1b[0m \x1b[38;2;{rule_color}m{rule}\x1b[0m"
    )
}

pub fn import_fastfetch_logo(src: &str) -> Result<String, String> {
    let stripped = src.strip_prefix("file://").unwrap_or(src);
    let source = ff_expand_tilde(stripped);
    if std::fs::metadata(&source).is_err() {
        return Err(format!("logo not found: {source}"));
    }
    let dir = fastfetch_dir();
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    let ext = Path::new(&source)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if ext == "svg" {
        let out = dir.join("redku-logo.png");
        ff_rasterize_svg(Path::new(&source), &out)?;
        return Ok(out.display().to_string());
    }
    let dst = dir.join(format!("redku-logo.{ext}"));
    let body = std::fs::read(&source).map_err(|err| err.to_string())?;
    atomic_write_bytes(&dst, &body, 0o644)?;
    Ok(dst.display().to_string())
}

pub fn ff_is_dithered(source: &str) -> bool {
    source.ends_with(FF_DITHER_SUFFIX)
}

pub fn apply_fastfetch_emblem(src: &Path) -> Result<String, String> {
    let installed = import_fastfetch_logo(&src.display().to_string())?;
    let mut model = load_fastfetch().unwrap_or_else(|_| default_fastfetch_model());
    model.logo.kind = "image".to_string();
    model.logo.source = installed.clone();
    model.logo.dither = false;
    let body = build_fastfetch(&model)?;
    atomic_write_bytes(&fastfetch_config_path(), &body, 0o644)?;
    Ok(installed)
}

pub fn fastfetch_on_shipped_emblem() -> bool {
    let Ok(model) = load_fastfetch() else {
        return true;
    };
    if model.logo.kind != "image" || model.logo.source.is_empty() {
        return true;
    }
    let expanded = ff_expand_tilde(&model.logo.source);
    Path::new(&expanded)
        .file_name()
        .map(|name| name == "fastfetch-emblem.png")
        .unwrap_or(false)
}

fn ff_rasterize_svg(src: &Path, out: &Path) -> Result<(), String> {
    let run = |program: &str, args: &[&str]| -> Result<(), String> {
        let status = std::process::Command::new(program)
            .args(args)
            .status()
            .map_err(|err| err.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{program}: {status}"))
        }
    };
    if redku_wm::look_path("rsvg-convert") {
        return run(
            "rsvg-convert",
            &[
                "-w",
                "512",
                "-h",
                "512",
                "-o",
                &out.display().to_string(),
                &src.display().to_string(),
            ],
        );
    }
    if redku_wm::look_path("magick") {
        return run(
            "magick",
            &[
                "-background",
                "none",
                "-density",
                "384",
                &src.display().to_string(),
                "-resize",
                "512x512",
                &out.display().to_string(),
            ],
        );
    }
    if redku_wm::look_path("convert") {
        return run(
            "convert",
            &[
                "-background",
                "none",
                "-density",
                "384",
                &src.display().to_string(),
                "-resize",
                "512x512",
                &out.display().to_string(),
            ],
        );
    }
    Err("no SVG rasterizer found (install librsvg or imagemagick)".to_string())
}

pub fn ff_expand_tilde(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if path == "~" {
        return home;
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return Path::new(&home).join(rest).display().to_string();
    }
    path.to_string()
}

fn ff_title_case(input: &str) -> String {
    let mut chars = input.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

pub fn default_fastfetch_model() -> FfModel {
    let mk = |module: &str, key: &str| FfRow {
        kind: "module".to_string(),
        enabled: true,
        label: key.to_string(),
        module: module.to_string(),
        key: key.to_string(),
        text: String::new(),
        stored_text: String::new(),
        text_edited: false,
        raw: Some(serde_json::json!({"type": module, "key": key})),
    };
    FfModel {
        accent: FF_ACCENT.to_string(),
        palette: FF_PALETTE_FIXED.to_string(),
        logo: FfLogo {
            kind: "builtin".to_string(),
            source: String::new(),
            width: 28,
            height: 14,
            padding: 3,
            padding_right: 5,
            padding_top: 5,
            dither: false,
        },
        renderer: String::new(),
        recolor: String::new(),
        rows: vec![
            mk("os", "OS"),
            mk("kernel", "KERNEL"),
            mk("cpu", "CPU"),
            mk("memory", "MEMORY"),
            mk("uptime", "UPTIME"),
        ],
        display: None,
        schema: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvSaved {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvSaved {
        fn set(pairs: &[(&'static str, &Path)]) -> EnvSaved {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvSaved { saved }
        }
    }

    impl Drop for EnvSaved {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn strip_jsonc_keeps_schema_url_and_strings() {
        let input = b"{\n  // a comment\n  \"$schema\": \"https://example.com/a//b\",\n  /* block */ \"x\": \"/* not a comment */\"\n}\n";
        let stripped = strip_jsonc(input);
        let value: Value = serde_json::from_slice(&stripped).unwrap();
        assert_eq!(value["$schema"], "https://example.com/a//b");
        assert_eq!(value["x"], "/* not a comment */");
    }

    #[test]
    fn marker_lines_round_trip() {
        let config = b"// redku:renderer kitty-direct\n// redku:recolor section=primary keys=foreground\n{\"modules\":[]}\n";
        assert_eq!(ff_renderer_line(config), "kitty-direct");
        assert_eq!(ff_recolor_line(config), "section=primary keys=foreground");
        let rebuilt = ff_with_markers(b"body\n", "kitty-direct", "section=primary");
        assert!(String::from_utf8_lossy(&rebuilt)
            .starts_with("// redku:renderer kitty-direct\n// redku:recolor section=primary\n"));
    }

    #[test]
    fn missing_config_loads_default_model() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("ff-default");
        let _env = EnvSaved::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_CACHE_HOME", &root.path().join("cache")),
        ]);
        let model = load_fastfetch().unwrap();
        assert_eq!(model.logo.kind, "builtin");
        assert_eq!(model.palette, "fixed");
        assert_eq!(model.rows.len(), 5);
        assert!(fastfetch_on_shipped_emblem());
    }

    #[test]
    fn load_normalizes_and_build_preserves_modules() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("ff-load");
        let _env = EnvSaved::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_CACHE_HOME", &root.path().join("cache")),
        ]);
        let config_path = fastfetch_config_path();
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let tagline =
            "\x1b[38;2;226;52;42m■\x1b[0m \x1b[38;2;143;135;112mhello {$REDKU_BASE_OS}\x1b[0m";
        let body = serde_json::json!({
            "$schema": "https://example.com/schema.json",
            "logo": {
                "type": "kitty-direct",
                "source": "~/emblem.png",
                "width": 30,
                "height": 15,
                "padding": {"left": 2, "right": 4, "top": 6}
            },
            "display": {"color": {"keys": "38;2;10;20;30"}, "separator": "-"},
            "modules": [
                {"type": "title"},
                "break",
                {"type": "custom", "format": tagline},
                {"type": "os", "key": "OS ", "detectionMethod": "x"}
            ]
        })
        .to_string();
        std::fs::write(&config_path, body).unwrap();
        let model = load_fastfetch().unwrap();
        assert_eq!(model.schema, "https://example.com/schema.json");
        assert_eq!(model.accent, "10;20;30");
        assert_eq!(model.logo.kind, "image");
        assert_eq!(model.logo.source, "~/emblem.png");
        assert_eq!(model.logo.padding, 2);
        let tagline_row = model.rows.iter().find(|r| r.kind == "tagline").unwrap();
        assert!(
            tagline_row.stored_text.contains("{$REDKU_BASE_OS}"),
            "{tagline_row:?}"
        );
        let built = build_fastfetch(&model).unwrap();
        let text = String::from_utf8_lossy(&built);
        assert!(text.contains("\"detectionMethod\": \"x\""), "{text}");
        assert!(text.contains("38;2;10;20;30"), "{text}");
        let reparsed: Value = serde_json::from_slice(&strip_jsonc(&built)).unwrap();
        assert_eq!(reparsed["modules"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn apply_emblem_copies_and_repoints() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("ff-emblem");
        let _env = EnvSaved::set(&[
            ("HOME", root.path()),
            ("XDG_CONFIG_HOME", &root.path().join("config")),
            ("XDG_CACHE_HOME", &root.path().join("cache")),
        ]);
        let emblem = root.path().join("logo.png");
        std::fs::write(&emblem, b"PNG").unwrap();
        let installed = apply_fastfetch_emblem(&emblem).unwrap();
        assert!(installed.ends_with("redku-logo.png"), "{installed}");
        assert!(Path::new(&installed).exists());
        let model = load_fastfetch().unwrap();
        assert_eq!(model.logo.kind, "image");
        assert_eq!(model.logo.source, installed);
        assert!(!fastfetch_on_shipped_emblem());
    }
}
