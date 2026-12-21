//! Shared GPUI bar typography and palette tokens, ported from the QML
//! qsbar (`Theme.qml` + `Palette.js` WANTED mapping).
//!
//! Fonts: the QML bar mono face is `"JetBrainsMono Nerd Font"`
//! (`Theme.qml:125`); icon glyphs are `"Material Symbols Rounded"`
//! (`IconText.qml:10`). GPUI (cosmic-text fontdb on Linux) resolves
//! family names against the system font database and walks the
//! per-font fallback list before its built-in stack, so every font
//! here carries an explicit fallback chain ending in faces that also
//! carry Nerd-Font/symbol coverage.
//!
//! Colours follow the QML layer chain (`Palette.applyResolved`):
//! a fixed named theme's `themePalette` (settings frame) wins per
//! slot, then the wallpaper palette at
//! `$XDG_CACHE_HOME/redku/colors.json` while follow-wallpaper is on
//! (`theme.json`), then the compiled QML base defaults below
//! (`Theme.qml:52-61,67`). Resolution is pure (`apply_*` methods take
//! already-read text/frames); file IO happens only in
//! `refresh_from_disk`/`refresh_from_paths`, which segment views call
//! when a settings frame arrives — never on a poll or render path.
//! Per-widget content colour is `widgetContentColor(gid, fallback)`
//! from `qsbar.widgetColorStyles`: the contrast colour of the
//! widget's assigned fill when it has one, else the caller's
//! fallback (ink for most widgets, seal for workspaces).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::{Font, FontStyle, FontWeight};
use serde_json::Value;

/// QML `Theme.mono` (`qsbar/Theme.qml:125`).
pub const FONT_MONO: &str = "JetBrainsMono Nerd Font";
/// QML `IconText` family (`qsbar/modules/IconText.qml:10`).
pub const FONT_ICON: &str = "Material Symbols Rounded";

/// Mono font at `weight`, with the Nerd-Font-Mono twin and generic
/// mono faces as fallbacks for glyphs the primary face lacks.
pub fn mono_font(weight: FontWeight) -> Font {
    Font {
        family: FONT_MONO.into(),
        features: Default::default(),
        fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
            "JetBrainsMono Nerd Font Mono".to_string(),
            "Noto Sans Mono".to_string(),
            "DejaVu Sans Mono".to_string(),
        ])),
        weight,
        style: FontStyle::Normal,
    }
}

/// Material Symbols icon font. The QML `IconText` sets the FILL axis
/// via `font.variableAxes`; GPUI's cosmic-text path does not expose
/// variable axes, so glyphs render at the font's default (regular)
/// fill — the shapes match, only the optical fill weight differs.
pub fn icon_font() -> Font {
    Font {
        family: FONT_ICON.into(),
        features: Default::default(),
        fallbacks: Some(gpui::FontFallbacks::from_fonts(vec![
            FONT_MONO.to_string(),
            "Noto Sans Symbols 2".to_string(),
            "DejaVu Sans".to_string(),
        ])),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
    }
}

/// QML base palette tokens (ARGB): ink `#c5c9c5`, sumi `#a6a69c`,
/// paper `#181616`, colour01/seal base `#c4746e` (`Theme.qml:52-61`).
pub const INK_BASE: u32 = 0xc5c9c5ff;
pub const PAPER_BASE: u32 = 0x181616ff;
pub const SEAL_BASE: u32 = 0xc4746eff;
pub const SUMI_BASE: u32 = 0xa6a69cff;
/// QML base color01..color07 (`Theme.qml:54-60`).
pub const COLORS_BASE: [u32; 7] = [
    0xc4746eff, 0x8a9a73ff, 0xc8b36aff, 0x658594ff, 0x957fb8ff, 0x7aa89fff, 0xc8c093ff,
];
/// Services `Theme.error` base `#de6145` (battery low colour).
pub const ERROR_BASE: u32 = 0xde6145ff;

/// Palette slot keys, ported from `Palette.js` WANTED: semantic
/// slot -> candidate keys in precedence order (keys lowercased).
const WANTED: [(&str, &[&str]); 11] = [
    ("paper", &["surface", "background", "bg"]),
    ("ink", &["onsurface", "foreground", "fg"]),
    ("color01", &["primary", "color1", "red"]),
    ("color02", &["color2", "green"]),
    ("color03", &["color3", "yellow"]),
    ("color04", &["color4", "blue"]),
    ("color05", &["color5", "magenta"]),
    ("color06", &["color6", "cyan"]),
    ("color07", &["color7", "bright_fg", "light_fg"]),
    (
        "sumi",
        &["onsurfacevariant", "outline", "color8", "muted", "dark_fg"],
    ),
    ("accentHint", &["primary", "accent"]),
];

/// One `widgetColorStyles` entry (`gid~color~mode~tone[~bw~borderKey]`).
#[derive(Debug, Clone, PartialEq)]
struct WidgetStyle {
    color_id: String,
    tone: String,
}

/// The bar palette one segment renders with. Resolved fields (`ink`,
/// `paper`, `sumi`, `colors`, `accent` = accentHint) are derived by
/// `resolve()` from the stored inputs (named palette, wallpaper
/// palette, follow flag, barColor, widget styles) over the QML base
/// defaults. `accent` is kept as the accentHint slot for existing
/// callers; the seal most widgets want is `seal()`.
#[derive(Debug, Clone, PartialEq)]
pub struct BarPalette {
    pub ink: u32,
    pub accent: u32,
    pub paper: u32,
    pub sumi: u32,
    /// color01..color07.
    pub colors: [u32; 7],
    /// `qsbar.barColor` (normalized: red -> color01).
    pub bar_color: String,
    named: Option<HashMap<String, String>>,
    wall: HashMap<String, String>,
    follow: bool,
    styles: HashMap<String, WidgetStyle>,
}

impl Default for BarPalette {
    fn default() -> Self {
        Self {
            ink: INK_BASE,
            accent: SEAL_BASE,
            paper: PAPER_BASE,
            sumi: SUMI_BASE,
            colors: COLORS_BASE,
            bar_color: "color01".to_string(),
            named: None,
            wall: HashMap::new(),
            follow: true,
            styles: HashMap::new(),
        }
    }
}

/// Resolved-field snapshot for change detection (rendered values
/// only; input-only churn that resolves identically is no change).
type Resolved = (
    u32,
    u32,
    u32,
    [u32; 7],
    u32,
    String,
    Vec<(String, String, String)>,
);

impl BarPalette {
    fn resolved(&self) -> Resolved {
        let mut styles: Vec<(String, String, String)> = self
            .styles
            .iter()
            .map(|(g, s)| (g.clone(), s.color_id.clone(), s.tone.clone()))
            .collect();
        styles.sort();
        (
            self.ink,
            self.paper,
            self.sumi,
            self.colors,
            self.accent,
            self.bar_color.clone(),
            styles,
        )
    }

    fn set_slot(&mut self, slot: &str, value: u32) {
        match slot {
            "paper" => self.paper = value,
            "ink" => self.ink = value,
            "sumi" => self.sumi = value,
            "color01" => self.colors[0] = value,
            "color02" => self.colors[1] = value,
            "color03" => self.colors[2] = value,
            "color04" => self.colors[3] = value,
            "color05" => self.colors[4] = value,
            "color06" => self.colors[5] = value,
            "color07" => self.colors[6] = value,
            "accentHint" => self.accent = value,
            _ => {}
        }
    }

    fn base_slot(&self, slot: &str) -> u32 {
        match slot {
            "paper" => PAPER_BASE,
            "ink" => INK_BASE,
            "sumi" => SUMI_BASE,
            "color01" => COLORS_BASE[0],
            "color02" => COLORS_BASE[1],
            "color03" => COLORS_BASE[2],
            "color04" => COLORS_BASE[3],
            "color05" => COLORS_BASE[4],
            "color06" => COLORS_BASE[5],
            "color07" => COLORS_BASE[6],
            _ => SEAL_BASE,
        }
    }

    /// `Palette.applyResolved`: per slot, named wins, then the
    /// wallpaper layer while follow is on, then the base default.
    fn resolve(&mut self) {
        for (slot, keys) in WANTED {
            let mut value = None;
            if let Some(named) = &self.named {
                value = pick_raw(named, keys);
            }
            if value.is_none() && self.follow {
                value = pick_raw(&self.wall, keys);
            }
            match value {
                Some(c) => self.set_slot(slot, c),
                None => {
                    let b = self.base_slot(slot);
                    self.set_slot(slot, b);
                }
            }
        }
    }

    /// `Theme.paletteColor(id)`: the seal source colour.
    pub fn palette_color(&self, id: &str) -> u32 {
        match id {
            "color02" => self.colors[1],
            "color03" => self.colors[2],
            "color04" => self.colors[3],
            "color05" => self.colors[4],
            "color06" => self.colors[5],
            "color07" => self.colors[6],
            // foregroundSoft: ink*0.88 + paper*0.12 (Theme.qml).
            "foreground" => {
                let mix = |x: u32, y: u32| -> u32 { ((x * 88 + y * 12 + 50) / 100).min(0xff) };
                let r = mix((self.ink >> 24) & 0xff, (self.paper >> 24) & 0xff);
                let g = mix((self.ink >> 16) & 0xff, (self.paper >> 16) & 0xff);
                let b = mix((self.ink >> 8) & 0xff, (self.paper >> 8) & 0xff);
                (r << 24) | (g << 16) | (b << 8) | 0xff
            }
            "accent" => self.accent,
            _ => self.colors[0],
        }
    }

    /// `Theme.seal`: the bar accent colour under `barColor`.
    pub fn seal(&self) -> u32 {
        self.palette_color(&self.bar_color)
    }

    /// `Theme.widgetHasFill(gid)`: a non-inherit assigned colour.
    pub fn widget_has_fill(&self, gid: &str) -> bool {
        self.styles
            .get(gid)
            .is_some_and(|s| s.color_id != "inherit")
    }

    /// `Theme.widgetAssignedColor(gid)`.
    pub fn assigned_color(&self, gid: &str) -> u32 {
        match self.styles.get(gid) {
            Some(s) if s.color_id != "inherit" => self.palette_color(&s.color_id),
            _ => self.seal(),
        }
    }

    /// `Theme.widgetFillColor(gid)`: the assigned fill colour when
    /// the widget has a fill, else `None` (no rect). The GPUI
    /// segments draw this behind their contrast content because
    /// QML suppresses the BarSlot fill surface for `gpuiReserved`
    /// slots (G2/G9) under the gate: porting only the content
    /// colour left dark-on-dark text for filled widgets (M3/M4).
    pub fn fill_color(&self, gid: &str) -> Option<u32> {
        self.widget_has_fill(gid).then(|| self.assigned_color(gid))
    }

    /// `Theme.widgetContentColor(gid, fallback)`: contrast colour
    /// on the assigned fill, else the caller's fallback.
    pub fn content_color(&self, gid: &str, fallback: u32) -> u32 {
        if !self.widget_has_fill(gid) {
            return fallback;
        }
        let fill = self.assigned_color(gid);
        match self.styles.get(gid).map(|s| s.tone.as_str()) {
            Some("background") => self.paper,
            Some("foreground") => self.ink,
            _ => {
                if contrast_ratio(fill, self.paper) >= contrast_ratio(fill, self.ink) {
                    self.paper
                } else {
                    self.ink
                }
            }
        }
    }

    /// The `accentColor` binding MprisWidget uses: content colour
    /// under a fill, else the seal.
    pub fn accent_color(&self, gid: &str, content: u32) -> u32 {
        if self.widget_has_fill(gid) {
            content
        } else {
            self.seal()
        }
    }
}

/// One paint layer of a filled bar segment, in build order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PaintLayer {
    /// The widget fill rect: must be built (and so painted and
    /// hit-tested) before the content it backs.
    Fill,
    /// The segment's own content (glyphs, pills, title, EQ).
    Content,
}

/// Paint/hit order for a segment that may draw a fill behind its
/// content: `[Fill, Content]` when a fill is configured, else
/// `[Content]`. GPUI has no z-index — children paint and hit-test
/// in tree order — so appending the fill after the content (the
/// round-3 M3 bug) covers the glyphs with an opaque rect and
/// steals their clicks. Every filled segment builds its element
/// tree by iterating this order, which is what the order tests
/// pin.
pub(crate) fn ordered_fill_layers(has_fill: bool) -> Vec<PaintLayer> {
    let mut layers = Vec::with_capacity(2);
    if has_fill {
        layers.push(PaintLayer::Fill);
    }
    layers.push(PaintLayer::Content);
    layers
}

fn linear_channel(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(colour: u32) -> f32 {
    let r = ((colour >> 24) & 0xff) as f32 / 255.0;
    let g = ((colour >> 16) & 0xff) as f32 / 255.0;
    let b = ((colour >> 8) & 0xff) as f32 / 255.0;
    0.2126 * linear_channel(r) + 0.7152 * linear_channel(g) + 0.0722 * linear_channel(b)
}

fn contrast_ratio(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `Theme.barColorValid`: palette ids plus legacy "red" and "accent".
fn bar_color_valid(id: &str) -> bool {
    matches!(
        id,
        "color01"
            | "color02"
            | "color03"
            | "color04"
            | "color05"
            | "color06"
            | "color07"
            | "foreground"
            | "accent"
            | "red"
    )
}

/// `Theme.normalizedPaletteId`: red collapses to color01, accent
/// survives, anything else invalid becomes color01.
fn normalize_palette_id(id: &str) -> String {
    match id {
        "accent" => "accent".to_string(),
        "red" | "color01" => "color01".to_string(),
        "color02" | "color03" | "color04" | "color05" | "color06" | "color07" | "foreground" => {
            id.to_string()
        }
        _ => "color01".to_string(),
    }
}

/// `Theme.paletteColorValid` (widget fill colours; excludes "accent").
fn palette_color_valid(id: &str) -> bool {
    matches!(
        id,
        "color01"
            | "color02"
            | "color03"
            | "color04"
            | "color05"
            | "color06"
            | "color07"
            | "foreground"
    )
}

/// `Theme.parseWidgetColorStyles` spelling rules: G1–G19, colour
/// inherit or a valid palette id, mode fill/border/both, tone
/// auto/background/foreground; entries are 4 or 6 `~` fields.
fn parse_widget_styles(raw: &str) -> HashMap<String, WidgetStyle> {
    let mut out = HashMap::new();
    if raw.is_empty() || raw == "-" {
        return out;
    }
    for entry in raw.split(',') {
        let f: Vec<&str> = entry.split('~').collect();
        if f.len() != 4 && f.len() != 6 {
            continue;
        }
        let gid = f[0];
        let valid_gid = gid
            .strip_prefix('G')
            .is_some_and(|n| n.parse::<u32>().is_ok_and(|v| (1..=19).contains(&v)));
        let valid_color = f[1] == "inherit" || palette_color_valid(f[1]);
        let valid_mode = matches!(f[2], "fill" | "border" | "both");
        let valid_tone = matches!(f[3], "auto" | "background" | "foreground");
        if valid_gid && valid_color && valid_mode && valid_tone {
            out.insert(
                gid.to_string(),
                WidgetStyle {
                    color_id: f[1].to_string(),
                    tone: f[3].to_string(),
                },
            );
        }
    }
    out
}

fn lower_palette(map: &serde_json::Map<String, Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (k, v) in map {
        if let Some(s) = v.as_str() {
            if parse_color(s).is_some() {
                out.insert(k.to_lowercase(), s.to_string());
            }
        }
    }
    out
}

fn pick_raw(raw: &HashMap<String, String>, keys: &[&str]) -> Option<u32> {
    for key in keys {
        if let Some(s) = raw.get(*key) {
            if let Some(c) = parse_color(s) {
                return Some(c);
            }
        }
    }
    None
}

/// `#rrggbb` / `#rrggbbaa` → GPUI `0xRRGGBBAA` u32, QML
/// `Palette.validColor` shape (QML accepts both forms).
pub fn parse_color(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() == 6 {
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        Some((rgb << 8) | 0xff)
    } else if hex.len() == 8 {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

impl BarPalette {
    /// Apply a daemon `settings` frame (pure; no file IO): named
    /// palette, `qsbar.barColor` and `qsbar.widgetColorStyles`.
    /// Absent `barColor`/`widgetColorStyles` keep the current values
    /// (QML `applyStudioSettings` semantics); an absent or empty
    /// `themePalette` clears the named layer. Returns true when the
    /// resolved colours moved (a render is warranted).
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        let before = self.resolved();
        let qsbar = frame.get("qsbar");
        if let Some(id) = qsbar
            .and_then(|q| q.get("barColor"))
            .and_then(Value::as_str)
        {
            if bar_color_valid(id) {
                self.bar_color = normalize_palette_id(id);
            }
        }
        if let Some(raw) = qsbar
            .and_then(|q| q.get("widgetColorStyles"))
            .and_then(Value::as_str)
        {
            self.styles = parse_widget_styles(raw);
        }
        self.named = match frame.get("themePalette").and_then(Value::as_object) {
            Some(m) if !m.is_empty() => Some(lower_palette(m)),
            _ => None,
        };
        self.resolve();
        self.resolved() != before
    }

    /// Apply a wallpaper `colors.json` document (already read by the
    /// caller). Returns true when the resolved colours moved.
    pub fn apply_wallpaper_json(&mut self, text: &str) -> bool {
        let before = self.resolved();
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
            self.wall = lower_palette(&map);
            self.resolve();
        }
        self.resolved() != before
    }

    /// Apply a `theme.json` document's `followWallpaper` (explicit
    /// false locks the wallpaper layer out; absent defaults on,
    /// `Palette.parseFollow`). Returns true on resolved change.
    pub fn apply_theme_json(&mut self, text: &str) -> bool {
        let before = self.resolved();
        if let Ok(v) = serde_json::from_str::<Value>(text) {
            self.follow = v
                .get("followWallpaper")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            self.resolve();
        }
        self.resolved() != before
    }

    /// Re-read the wallpaper palette files from explicit paths.
    /// Called only on settings-frame arrival (and once at startup
    /// via the first frame), never from a poll/render path.
    pub fn refresh_from_paths(&mut self, colors_path: &Path, theme_path: &Path) -> bool {
        let mut changed = false;
        if let Ok(text) = std::fs::read_to_string(colors_path) {
            changed |= self.apply_wallpaper_json(&text);
        }
        if let Ok(text) = std::fs::read_to_string(theme_path) {
            changed |= self.apply_theme_json(&text);
        }
        changed
    }

    /// `refresh_from_paths` at the QML locations:
    /// `$XDG_CACHE_HOME/redku/colors.json` and
    /// `$XDG_CONFIG_HOME/redku/theme.json`.
    pub fn refresh_from_disk(&mut self) -> bool {
        self.refresh_from_paths(&colors_json_path(), &theme_json_path())
    }

    /// `color` (`0xRRGGBBAA`) at QML-style alpha (0.0..=1.0):
    /// the alpha byte is replaced, RGB preserved.
    pub fn at(color: u32, alpha: f32) -> u32 {
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
        (color & 0xffff_ff00) | a
    }
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(fallback)
        })
}

/// `Theme.colorsPath`: `$XDG_CACHE_HOME/redku/colors.json`.
fn colors_json_path() -> PathBuf {
    xdg_dir("XDG_CACHE_HOME", ".cache")
        .join("redku")
        .join("colors.json")
}

/// `$XDG_CONFIG_HOME/redku/theme.json` (follow-wallpaper master).
fn theme_json_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config")
        .join("redku")
        .join("theme.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mono_and_icon_fonts_carry_qml_families_with_fallbacks() {
        let mono = mono_font(FontWeight::BOLD);
        assert_eq!(mono.family.as_ref(), "JetBrainsMono Nerd Font");
        assert_eq!(mono.weight, FontWeight::BOLD);
        let fallbacks = mono.fallbacks.expect("mono fallbacks");
        assert_eq!(fallbacks.fallback_list()[0], "JetBrainsMono Nerd Font Mono");
        let icon = icon_font();
        assert_eq!(icon.family.as_ref(), "Material Symbols Rounded");
        assert!(icon
            .fallbacks
            .expect("icon fallbacks")
            .fallback_list()
            .iter()
            .any(|f| f == "JetBrainsMono Nerd Font"));
    }

    #[test]
    fn palette_defaults_are_qml_base_tokens() {
        let p = BarPalette::default();
        assert_eq!(p.ink, 0xc5c9c5ff); // Theme.qml ink #c5c9c5
        assert_eq!(p.accent, 0xc4746eff); // color01 / accentHint base
        assert_eq!(p.paper, 0x181616ff); // Theme.qml paper #181616
    }

    #[test]
    fn palette_parses_theme_palette_frame() {
        // Named-theme frame shape (settings.rs resolve_theme_palette):
        // camelCase Material roles, WANTED key order from Palette.js.
        let mut p = BarPalette::default();
        let frame = json!({"themePalette": {
            "surface": "#101315",
            "onSurface": "#cacccc",
            "primary": "#85b8d8"
        }});
        assert!(p.apply_settings_frame(&frame));
        assert_eq!(p.ink, 0xcaccccff);
        assert_eq!(p.accent, 0x85b8d8ff);
        assert_eq!(p.paper, 0x101315ff);
        // Identical resend: no change (no render).
        assert!(!p.apply_settings_frame(&frame));
        // Background/foreground fallbacks and 8-digit hex.
        let mut q = BarPalette::default();
        assert!(q.apply_settings_frame(&json!({"themePalette": {
            "background": "#00000080", "foreground": "#ffffff", "accent": "#ff0000"
        }})));
        assert_eq!(q.paper, 0x00000080);
        assert_eq!(q.ink, 0xffffffff);
        assert_eq!(q.accent, 0xff0000ff);
        // No themePalette (dynamic wallpaper): untouched.
        let mut r = BarPalette::default();
        assert!(!r.apply_settings_frame(&json!({"qsbar": {}})));
        assert_eq!(r, BarPalette::default());
    }

    #[test]
    fn wallpaper_palette_drives_seal_when_bar_color_is_accent() {
        // Live user shape (fixture copy of the colors.json roles):
        // barColor "accent" -> seal follows primary; ink follows
        // onSurface; paper follows surface. Per-slot chain.
        let mut p = BarPalette::default();
        assert!(p.apply_wallpaper_json(
            r##"{"surface":"#090c0e","onSurface":"#dee2e6","primary":"#8dccf0","onSurfaceVariant":"#bec5cb","color2":"#8dccf0"}"##
        ));
        assert_eq!(p.paper, 0x090c0eff);
        assert_eq!(p.ink, 0xdee2e6ff);
        assert_eq!(p.sumi, 0xbec5cbff);
        assert_eq!(p.colors[1], 0x8dccf0ff);
        // barColor still default color01 -> color01 <- primary.
        assert_eq!(p.seal(), 0x8dccf0ff);
        assert!(!p.apply_wallpaper_json(
            r##"{"surface":"#090c0e","onSurface":"#dee2e6","primary":"#8dccf0","onSurfaceVariant":"#bec5cb","color2":"#8dccf0"}"##
        ));
        // Malformed document: untouched.
        assert!(!p.apply_wallpaper_json("{nope"));
    }

    #[test]
    fn named_palette_wins_per_slot_over_wallpaper() {
        let mut p = BarPalette::default();
        p.apply_wallpaper_json(r##"{"onSurface":"#111111","primary":"#222222"}"##);
        // Partial named palette: ink from named, colour01 from the
        // wallpaper layer (per-slot fallthrough, Palette.applyResolved).
        assert!(p.apply_settings_frame(&json!({
            "qsbar": {"barColor": "accent"},
            "themePalette": {"onSurface": "#eeeeee"}
        })));
        assert_eq!(p.ink, 0xeeeeeeff);
        assert_eq!(
            p.seal(),
            0x222222ff,
            "accentHint falls through to wallpaper primary"
        );
        // Clearing the named palette (absent key) reverts ink to wall.
        assert!(p.apply_settings_frame(&json!({"qsbar": {"barColor": "accent"}})));
        assert_eq!(p.ink, 0x111111ff);
    }

    #[test]
    fn follow_wallpaper_false_locks_wallpaper_out() {
        let mut p = BarPalette::default();
        p.apply_wallpaper_json(r##"{"onSurface":"#123456"}"##);
        assert_eq!(p.ink, 0x123456ff);
        assert!(p.apply_theme_json(r##"{"followWallpaper":false}"##));
        assert_eq!(p.ink, INK_BASE, "base default when follow is off");
        assert!(p.apply_theme_json(r##"{"followWallpaper":true}"##));
        assert_eq!(p.ink, 0x123456ff);
        // Absent key / absent file defaults on.
        assert!(!p.apply_theme_json(r##"{}"##));
    }

    #[test]
    fn widget_fill_switches_content_to_contrast() {
        // G9 fill (accent colour01 = white via named primary):
        // content becomes paper (higher contrast), accent follows
        // content. G2 without a style keeps the seal fallback.
        let mut p = BarPalette::default();
        let frame = json!({
            "qsbar": {
                "barColor": "accent",
                "widgetColorStyles": "G9~accent~fill~auto"
            },
            "themePalette": {"primary": "#ffffff", "onSurface": "#c5c9c5", "surface": "#181616"}
        });
        // QML parse drops "accent" as a widget colour (paletteColorValid
        // excludes it): the style must NOT register a fill.
        assert!(p.apply_settings_frame(&frame));
        assert!(
            !p.widget_has_fill("G9"),
            "accent is not a valid widget fill colour in QML"
        );
        // Valid fill colour01 (white): content = paper.
        let frame2 = json!({
            "qsbar": {
                "barColor": "accent",
                "widgetColorStyles": "G9~color01~fill~auto,G2~color04~fill~foreground"
            },
            "themePalette": {"primary": "#ffffff", "onSurface": "#c5c9c5", "surface": "#181616"}
        });
        assert!(p.apply_settings_frame(&frame2));
        assert!(p.widget_has_fill("G9"));
        assert_eq!(p.content_color("G9", p.ink), p.paper);
        assert_eq!(p.accent_color("G9", p.paper), p.paper);
        // M3: the fill colour the content is contrasted against.
        // color01 resolved from named primary #ffffff.
        assert_eq!(p.fill_color("G9"), Some(0xffffffff));
        assert_eq!(
            p.fill_color("G2"),
            Some(0x658594ff),
            "G2 fill = color04 base"
        );
        assert_eq!(
            p.content_color("G2", p.seal()),
            p.ink,
            "tone foreground -> ink"
        );
        assert_eq!(p.content_color("G8", p.ink), p.ink, "no style -> fallback");
        assert_eq!(p.fill_color("G8"), None, "no style -> no fill rect");
        // Invalid entries dropped: G20 (out of G1..G19), bad tone.
        let mut q = BarPalette::default();
        q.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G20~color01~fill~auto,G2~color01~fill~bogus"
        }}));
        assert!(!q.widget_has_fill("G20"));
        assert!(!q.widget_has_fill("G2"));
    }

    #[test]
    fn fill_color_is_assigned_colour_only_when_widget_has_fill() {
        // Theme.widgetFillColor: Some(assigned) iff the widget has
        // a fill (non-inherit colour, any mode); None = no rect.
        let mut p = BarPalette::default();
        assert_eq!(p.fill_color("G9"), None, "no style -> no fill rect");
        p.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G9~color04~fill~auto"
        }}));
        assert_eq!(
            p.fill_color("G9"),
            Some(p.colors[3]),
            "fill rect is the assigned colour (color04)"
        );
        // Border mode with a colour still has a fill in QML
        // (widgetHasFill is colour-based).
        p.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G9~color04~both~auto"
        }}));
        assert_eq!(p.fill_color("G9"), Some(p.colors[3]));
        // Inherit colour: no fill rect even in border mode.
        p.apply_settings_frame(&json!({"qsbar": {
            "widgetColorStyles": "G9~inherit~border~auto"
        }}));
        assert_eq!(p.fill_color("G9"), None);
    }

    #[test]
    fn fill_layer_is_built_before_content() {
        // M3 paint/hit order: GPUI builds, paints and hit-tests in
        // tree order, so the fill must precede the content; with
        // no fill configured the content builds alone.
        assert_eq!(
            ordered_fill_layers(true),
            vec![PaintLayer::Fill, PaintLayer::Content]
        );
        assert_eq!(ordered_fill_layers(false), vec![PaintLayer::Content]);
    }

    #[test]
    fn bar_color_red_and_foreground_seal_match_theme_qml() {
        let mut p = BarPalette::default();
        p.apply_settings_frame(&json!({"qsbar": {"barColor": "red"}}));
        assert_eq!(p.seal(), 0xc4746eff, "red normalises to color01");
        p.apply_settings_frame(&json!({"qsbar": {"barColor": "foreground"}}));
        // foregroundSoft = ink*0.88 + paper*0.12.
        assert_eq!(p.seal(), 0xb0b4b0ff);
        p.apply_settings_frame(&json!({"qsbar": {"barColor": "bogus"}}));
        assert_eq!(
            p.bar_color, "foreground",
            "invalid barColor is ignored (QML keeps current)"
        );
        assert_eq!(p.seal(), 0xb0b4b0ff);
    }

    #[test]
    fn refresh_from_paths_reads_color_and_theme_files() {
        let dir = std::env::temp_dir().join(format!("redku-bar-palette-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let colors = dir.join("colors.json");
        let theme = dir.join("theme.json");
        std::fs::write(&colors, r##"{"onSurface":"#0a0b0c","primary":"#102030"}"##).unwrap();
        std::fs::write(&theme, r##"{"followWallpaper":true}"##).unwrap();
        let mut p = BarPalette::default();
        assert!(p.refresh_from_paths(&colors, &theme));
        assert_eq!(p.ink, 0x0a0b0cff);
        assert_eq!(p.seal(), 0x102030ff);
        assert!(
            !p.refresh_from_paths(&colors, &theme),
            "unchanged files: no render"
        );
        std::fs::write(&theme, r##"{"followWallpaper":false}"##).unwrap();
        assert!(p.refresh_from_paths(&colors, &theme));
        assert_eq!(p.ink, INK_BASE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn color_parse_and_alpha_match_qml_rgba() {
        assert_eq!(parse_color("#c5c9c5"), Some(0xc5c9c5ff));
        assert_eq!(parse_color("#c5c9c580"), Some(0xc5c9c580));
        assert_eq!(parse_color("c5c9c5"), None);
        assert_eq!(parse_color("#xyz"), None);
        // QML Qt.rgba(content, 0.7) replaces the alpha byte.
        assert_eq!(BarPalette::at(INK_BASE, 0.7), 0xc5c9c5b3);
        assert_eq!(BarPalette::at(INK_BASE, 0.22), 0xc5c9c538);
        assert_eq!(BarPalette::at(INK_BASE, 1.0), INK_BASE);
    }
}
