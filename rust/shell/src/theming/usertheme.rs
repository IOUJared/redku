//! usertheme.go: user-installed Noctalia colour schemes projected into the
//! static-theme world. A scheme lives under userThemeDir()/<id>/ as
//! scheme.json ({dark?, light?} of mPrimary/... roles) plus meta.json
//! ({label, provider}). The chosen block converts to the 34-role catalog
//! palette; a built-in id always wins over a library entry of the same id.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;

use super::matugen_svc::{hex_luma, matugen_data_home};
use super::themes_data::{THEME_CATALOG_NAMES, THEME_PALETTES};
use super::{theme_card, ThemeCard};

pub(crate) fn user_theme_dir() -> PathBuf {
    matugen_data_home().join("redku").join("themes")
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct NoctaliaColors {
    #[serde(default, rename = "mPrimary")]
    pub primary: String,
    #[serde(default, rename = "mOnPrimary")]
    pub on_primary: String,
    #[serde(default, rename = "mSecondary")]
    pub secondary: String,
    #[serde(default, rename = "mOnSecondary")]
    pub on_secondary: String,
    #[serde(default, rename = "mTertiary")]
    pub tertiary: String,
    #[serde(default, rename = "mOnTertiary")]
    pub on_tertiary: String,
    #[serde(default, rename = "mError")]
    pub error: String,
    #[serde(default, rename = "mOnError")]
    pub on_error: String,
    #[serde(default, rename = "mSurface")]
    pub surface: String,
    #[serde(default, rename = "mOnSurface")]
    pub on_surface: String,
    #[serde(default, rename = "mSurfaceVariant")]
    pub surface_variant: String,
    #[serde(default, rename = "mOnSurfaceVariant")]
    pub on_surface_variant: String,
    #[serde(default, rename = "mOutline")]
    pub outline: String,
    #[serde(default, rename = "mShadow")]
    pub shadow: String,
}

#[derive(Debug, Default, Deserialize)]
struct NoctaliaScheme {
    dark: Option<NoctaliaColors>,
    light: Option<NoctaliaColors>,
}

#[derive(Debug, Default, Deserialize)]
struct UserThemeMeta {
    #[serde(default)]
    label: String,
    #[serde(default)]
    provider: String,
}

#[derive(Debug, Clone)]
pub(crate) struct UserTheme {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub palette: BTreeMap<String, String>,
}

/// Every installed scheme, id-sorted. A malformed entry is skipped, never
/// fatal.
pub(crate) fn user_themes() -> Vec<UserTheme> {
    let dir = user_theme_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<UserTheme> = Vec::new();
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let id = entry.file_name().to_string_lossy().to_string();
        if THEME_PALETTES.iter().any(|(n, _)| *n == id) {
            continue; // a built-in id always wins
        }
        let scheme_dir = dir.join(&id);
        let scheme_raw = match std::fs::read(scheme_dir.join("scheme.json")) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let scheme: NoctaliaScheme = match serde_json::from_slice(&scheme_raw) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let block = scheme.dark.or(scheme.light);
        let block = match block {
            Some(b) => b,
            None => continue,
        };
        let pal = match noctalia_to34(&block) {
            Some(p) => p,
            None => continue,
        };
        let meta: UserThemeMeta = std::fs::read(scheme_dir.join("meta.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let label = if meta.label.is_empty() {
            id.clone()
        } else {
            meta.label
        };
        out.push(UserTheme {
            id,
            label,
            provider: meta.provider,
            palette: pal,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub(crate) fn noctalia_to34(c: &NoctaliaColors) -> Option<BTreeMap<String, String>> {
    if c.surface.is_empty() || c.on_surface.is_empty() || c.primary.is_empty() {
        return None;
    }
    let role = |v: &str, fallback: String| -> String {
        if !v.is_empty() {
            v.to_string()
        } else {
            fallback
        }
    };
    let sv = role(&c.surface_variant, mix_hex(&c.surface, &c.on_surface, 0.12));
    let outline = role(&c.outline, mix_hex(&c.surface, &c.on_surface, 0.4));
    let shadow = role(&c.shadow, "#000000".to_string());
    let secondary = role(&c.secondary, c.primary.clone());
    let tertiary = role(&c.tertiary, c.primary.clone());
    let error = role(&c.error, c.primary.clone());
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut put = |k: &str, v: String| {
        out.insert(k.to_string(), v);
    };
    put("surface", c.surface.clone());
    put("background", c.surface.clone());
    put("scrim", shadow.clone());
    put("shadow", shadow.clone());
    put("surfaceContainerLowest", c.surface.clone());
    put("inverseOnSurface", c.surface.clone());
    put("onSurface", c.on_surface.clone());
    put("onBackground", c.on_surface.clone());
    put("inverseSurface", c.on_surface.clone());
    put("surfaceVariant", sv.clone());
    put(
        "onSurfaceVariant",
        role(&c.on_surface_variant, c.on_surface.clone()),
    );
    put("surfaceContainerLow", mix_hex(&c.surface, &sv, 0.5));
    put("surfaceContainer", sv.clone());
    put("surfaceContainerHigh", mix_hex(&sv, &outline, 0.35));
    put("surfaceContainerHighest", mix_hex(&sv, &outline, 0.6));
    put("surfaceTint", c.primary.clone());
    put("primary", c.primary.clone());
    put("onPrimary", role(&c.on_primary, c.surface.clone()));
    put("primaryContainer", sv.clone());
    put("onPrimaryContainer", c.primary.clone());
    put("secondary", secondary.clone());
    put("onSecondary", role(&c.on_secondary, c.surface.clone()));
    put("secondaryContainer", sv.clone());
    put("onSecondaryContainer", secondary.clone());
    put("tertiary", tertiary.clone());
    put("onTertiary", role(&c.on_tertiary, c.surface.clone()));
    put("tertiaryContainer", sv.clone());
    put("onTertiaryContainer", tertiary.clone());
    put("error", error.clone());
    put("onError", role(&c.on_error, c.surface.clone()));
    put("errorContainer", sv.clone());
    put("onErrorContainer", error.clone());
    put("outline", outline.clone());
    put("outlineVariant", mix_hex(&outline, &c.surface, 0.5));
    Some(out)
}

/// Built-in first, then the installed library.
pub(crate) fn lookup_theme_palette(name: &str) -> Option<BTreeMap<String, String>> {
    for (n, roles) in THEME_PALETTES {
        if *n == name {
            return Some(
                roles
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            );
        }
    }
    for t in user_themes() {
        if t.id == name {
            return Some(t.palette);
        }
    }
    None
}

pub(crate) fn user_theme_ids() -> Vec<String> {
    user_themes().into_iter().map(|t| t.id).collect()
}

pub(crate) fn remove_user_theme(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("expected a scheme id".to_string());
    }
    for x in user_theme_ids() {
        if x == id {
            return std::fs::remove_dir_all(user_theme_dir().join(id)).map_err(|e| e.to_string());
        }
    }
    Err(format!("{id:?} is not an installed scheme"))
}

pub(crate) fn effective_theme_theme_values() -> Vec<String> {
    let mut out: Vec<String> = vec!["Default".to_string(), "Wallpaper".to_string()];
    out.extend(THEME_CATALOG_NAMES.iter().map(|s| s.to_string()));
    out.extend(user_theme_ids());
    out
}

pub(crate) fn user_theme_cards() -> Vec<ThemeCard> {
    user_themes()
        .iter()
        .map(|t| {
            let sw: Vec<String> = super::THEME_SWATCH_ROLES
                .iter()
                .map(|r| t.palette.get(*r).cloned().unwrap_or_default())
                .collect();
            let dark = match t.palette.get("surface").and_then(|s| hex_luma(s)) {
                Some(l) => l < 0.5,
                None => true,
            };
            theme_card(
                &t.id,
                &t.label,
                Some(&t.provider),
                false,
                "",
                dark,
                sw,
                &user_theme_preview(&t.id),
            )
        })
        .collect()
}

pub(crate) fn user_theme_preview(id: &str) -> String {
    for name in ["preview.jpg", "preview.png", "preview.jpeg", "preview.webp"] {
        let p = user_theme_dir().join(id).join(name);
        if p.is_file() {
            return p.to_string_lossy().to_string();
        }
    }
    String::new()
}

pub(crate) fn mix_hex(a: &str, b: &str, t: f64) -> String {
    let (Some((ar, ag, ab)), Some((br, bg, bb))) = (parse_hex_rgb(a), parse_hex_rgb(b)) else {
        return a.to_string();
    };
    // Go clamps before rounding: int(clamped + 0.5), truncating toward zero.
    let mix = |x: i64, y: i64| -> i64 {
        let v = (x as f64 + (y as f64 - x as f64) * t).clamp(0.0, 255.0);
        (v + 0.5) as i64
    };
    format!("#{:02x}{:02x}{:02x}", mix(ar, br), mix(ag, bg), mix(ab, bb))
}

pub(crate) fn parse_hex_rgb(hex: &str) -> Option<(i64, i64, i64)> {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    if h.len() != 6 {
        return None;
    }
    let r = i64::from_str_radix(&h[0..2], 16).ok()?;
    let g = i64::from_str_radix(&h[2..4], 16).ok()?;
    let b = i64::from_str_radix(&h[4..6], 16).ok()?;
    Some((r, g, b))
}
