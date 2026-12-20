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
//! Colours: QML resolves ink/seal from the daemon palette (named
//! `themePalette` in the settings frame, else the wallpaper
//! `colors.json` the QML shell reads itself). The GPUI bar has no
//! wallpaper-palette channel yet, so the defaults below are the QML
//! *base* tokens (`Theme.qml:52-61,67`): exact whenever no palette
//! data exists, and overridden from `themePalette` whenever a named
//! theme publishes one (see `BarPalette::apply_settings_frame`).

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
/// Services `Theme.error` base `#de6145` (battery low colour).
pub const ERROR_BASE: u32 = 0xde6145ff;

/// The bar palette one segment renders with. `ink` is QML
/// `contentColor`'s usual fallback (widgets pass `root.ink`), `accent`
/// is `seal` under the user's bar colour (accent → `accentHint` →
/// palette `primary`), `paper` backs badge text on seal fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarPalette {
    pub ink: u32,
    pub accent: u32,
    pub paper: u32,
}

impl Default for BarPalette {
    fn default() -> Self {
        Self {
            ink: INK_BASE,
            accent: SEAL_BASE,
            paper: PAPER_BASE,
        }
    }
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

fn pick<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    // Palette.js folds keys to lowercase; walk the frame object
    // case-insensitively so camelCase Material roles match.
    for key in keys {
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(key) {
                if let Some(s) = v.as_str() {
                    if parse_color(s).is_some() {
                        return Some(s);
                    }
                }
            }
        }
    }
    None
}

impl BarPalette {
    /// Apply a daemon `settings` frame's `themePalette` (present only
    /// for named static themes; keys per `Palette.js` WANTED):
    /// ink ← onSurface/foreground, accent ← primary/accent,
    /// paper ← surface/background. Returns true on any change.
    pub fn apply_settings_frame(&mut self, frame: &Value) -> bool {
        let Some(pal) = frame.get("themePalette").and_then(Value::as_object) else {
            return false;
        };
        let mut changed = false;
        if let Some(s) = pick(pal, &["onsurface", "foreground", "fg"]) {
            if let Some(c) = parse_color(s) {
                if c != self.ink {
                    self.ink = c;
                    changed = true;
                }
            }
        }
        if let Some(s) = pick(pal, &["primary", "accent"]) {
            if let Some(c) = parse_color(s) {
                if c != self.accent {
                    self.accent = c;
                    changed = true;
                }
            }
        }
        if let Some(s) = pick(pal, &["surface", "background", "bg"]) {
            if let Some(c) = parse_color(s) {
                if c != self.paper {
                    self.paper = c;
                    changed = true;
                }
            }
        }
        changed
    }

    /// `color` (`0xRRGGBBAA`) at QML-style alpha (0.0..=1.0):
    /// the alpha byte is replaced, RGB preserved.
    pub fn at(color: u32, alpha: f32) -> u32 {
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
        (color & 0xffff_ff00) | a
    }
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
