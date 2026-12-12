//! The xkb rules base read backwards, mirroring Go's
//! `internal/keyboard/xkbrules.go`: a code a compositor compiles
//! ("us", "fr", the variant "azerty") and a human description a
//! picker shows ("English (US)", "French (AZERTY)"). Doctor needs
//! description -> code to repair a store an older writer left
//! holding the description itself.

use std::collections::{HashMap, HashSet};

/// The rules .lst files to read, most complete first.
pub const XKB_RULES_PATHS: &[&str] = &[
    "/usr/share/X11/xkb/rules/base.lst",
    "/usr/share/X11/xkb/rules/evdev.lst",
];

/// The layout and variant tables from the rules base. Variants are
/// scoped by layout, because the same description recurs across
/// layouts.
#[derive(Debug, Default)]
pub struct XkbCatalog {
    layouts: HashSet<String>,
    layout_name: HashMap<String, String>,
    variants: HashMap<String, HashSet<String>>,
    variant_name: HashMap<String, HashMap<String, String>>,
}

impl XkbCatalog {
    /// Parses the first rules file that yields any layout. An
    /// empty catalog (no base readable) reports `empty`, so a
    /// caller declines to judge a value it has no base for.
    pub fn load_at(paths: &[&str]) -> XkbCatalog {
        for path in paths {
            if let Some(catalog) = parse_xkb_catalog(path) {
                if !catalog.layouts.is_empty() {
                    return catalog;
                }
            }
        }
        XkbCatalog::default()
    }

    pub fn load() -> XkbCatalog {
        Self::load_at(XKB_RULES_PATHS)
    }

    /// No rules base could be read, so nothing can be checked.
    pub fn empty(&self) -> bool {
        self.layouts.is_empty()
    }

    pub fn is_layout(&self, code: &str) -> bool {
        self.layouts.contains(code)
    }

    /// Resolves a layout description ("English (US)") to its code.
    pub fn layout_by_name(&self, name: &str) -> Option<String> {
        self.layout_name.get(&name.trim().to_lowercase()).cloned()
    }

    pub fn is_variant(&self, layout: &str, code: &str) -> bool {
        self.variants
            .get(layout)
            .is_some_and(|set| set.contains(code))
    }

    /// Resolves a variant description within one layout to its code.
    pub fn variant_by_name(&self, layout: &str, name: &str) -> Option<String> {
        self.variant_name
            .get(layout)
            .and_then(|names| names.get(&name.trim().to_lowercase()))
            .cloned()
    }
}

#[derive(PartialEq)]
enum Section {
    None,
    Layout,
    Variant,
}

/// Reads the "! layout" and "! variant" blocks of a rules .lst.
/// A layout line is "<code>  <description>"; a variant line is
/// "<code>  <layout[,layout...]>: <description>". None when the
/// file is absent.
fn parse_xkb_catalog(path: &str) -> Option<XkbCatalog> {
    let body = std::fs::read_to_string(path).ok()?;
    let mut catalog = XkbCatalog::default();
    let mut section = Section::None;
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if let Some(marker) = line.strip_prefix('!') {
            section = match marker.trim() {
                "layout" => Section::Layout,
                "variant" => Section::Variant,
                _ => Section::None,
            };
            continue;
        }
        if section == Section::None || line.is_empty() {
            continue;
        }
        let mut fields = line.split_whitespace();
        let Some(code) = fields.next() else {
            continue;
        };
        if fields.next().is_none() {
            continue;
        }
        let rest = line[code.len()..].trim();
        if section == Section::Layout {
            catalog.layouts.insert(code.to_string());
            catalog
                .layout_name
                .insert(rest.to_lowercase(), code.to_string());
            continue;
        }
        let Some((layouts, desc)) = rest.split_once(':') else {
            continue;
        };
        let desc = desc.trim();
        for layout in layouts.split(',') {
            let layout = layout.trim();
            if layout.is_empty() {
                continue;
            }
            catalog
                .variants
                .entry(layout.to_string())
                .or_default()
                .insert(code.to_string());
            if !desc.is_empty() {
                catalog
                    .variant_name
                    .entry(layout.to_string())
                    .or_default()
                    .insert(desc.to_lowercase(), code.to_string());
            }
        }
    }
    Some(catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_catalog() -> (std::path::PathBuf, Vec<String>) {
        let dir = crate::sys::testenv::temp_dir("xkb-rules");
        let path = dir.join("base.lst");
        std::fs::write(
            &path,
            "! layout\nus\tEnglish (US)\nfr\tFrench\nde\tGerman\n\
             ! variant\nazerty  fr: French (AZERTY)\nnodeadkeys  us,de: German (dead keys)\n\
             ! model\npc105\tGeneric 105-key PC\n",
        )
        .unwrap();
        let paths = vec![path.to_string_lossy().into_owned()];
        (dir, paths)
    }

    #[test]
    fn resolves_layout_name_to_code() {
        let (_dir, paths) = fixture_catalog();
        let catalog = XkbCatalog::load_at(&paths.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(!catalog.empty());
        assert!(catalog.is_layout("us"));
        assert!(!catalog.is_layout("xx"));
        assert_eq!(
            catalog.layout_by_name("English (US)").as_deref(),
            Some("us")
        );
        assert_eq!(catalog.layout_by_name("french").as_deref(), Some("fr"));
        assert_eq!(catalog.layout_by_name("Klingon"), None);
    }

    #[test]
    fn resolves_variant_within_layout() {
        let (_dir, paths) = fixture_catalog();
        let catalog = XkbCatalog::load_at(&paths.iter().map(String::as_str).collect::<Vec<_>>());
        assert!(catalog.is_variant("fr", "azerty"));
        assert!(!catalog.is_variant("us", "azerty"));
        assert_eq!(
            catalog.variant_by_name("fr", "French (AZERTY)").as_deref(),
            Some("azerty")
        );
        assert_eq!(catalog.variant_by_name("us", "French (AZERTY)"), None);
        assert!(catalog.is_variant("de", "nodeadkeys"));
    }

    #[test]
    fn empty_when_base_absent() {
        let catalog = XkbCatalog::load_at(&["/nonexistent/base.lst"]);
        assert!(catalog.empty());
        assert_eq!(catalog.layout_by_name("English (US)"), None);
    }
}
