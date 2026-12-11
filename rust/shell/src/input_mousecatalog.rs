//! Embedded mouse catalogue (mousecatalog.go + mousecatalog.json).

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct MouseCatalogueEntry {
    #[serde(rename = "vendor", default)]
    pub vendor: String,
    #[serde(rename = "products", default)]
    pub products: Vec<String>,
    #[serde(rename = "aliases", default)]
    pub aliases: Vec<String>,
    #[serde(rename = "brand", default)]
    pub brand: String,
    #[serde(rename = "model", default)]
    pub model: String,
    #[serde(rename = "labels", default)]
    pub labels: HashMap<String, String>,
    #[serde(rename = "sideGrid", default)]
    pub side_grid: bool,
}

static CATALOGUE: OnceLock<Result<Vec<MouseCatalogueEntry>, String>> = OnceLock::new();

pub fn load_mouse_catalogue() -> &'static Result<Vec<MouseCatalogueEntry>, String> {
    CATALOGUE.get_or_init(|| {
        let data = include_str!("../../../ryoku/shell/ipc/mousecatalog.json");
        let mut entries: Vec<MouseCatalogueEntry> = serde_json::from_str(data)
            .map_err(|e| format!("decode embedded mouse catalogue: {e}"))?;
        for entry in &mut entries {
            entry.vendor = entry.vendor.to_lowercase();
            for p in &mut entry.products {
                *p = p.to_lowercase();
            }
            for a in &mut entry.aliases {
                *a = normalize_mouse_name(a);
            }
        }
        Ok(entries)
    })
}

pub fn normalize_mouse_name(name: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for r in name.to_lowercase().chars() {
        if r.is_ascii_alphanumeric() {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(r);
        } else {
            space = true;
        }
    }
    out
}

pub fn match_mouse_catalogue(vendor: u16, product: u16, name: &str) -> Option<MouseCatalogueEntry> {
    let catalogue = load_mouse_catalogue().as_ref().ok()?;
    let vid = format!("{vendor:04x}");
    let pid = format!("{product:04x}");
    for entry in catalogue {
        if entry.vendor == vid && entry.products.contains(&pid) {
            return Some(entry.clone());
        }
    }
    let normalized = normalize_mouse_name(name);
    for entry in catalogue {
        for alias in &entry.aliases {
            if !alias.is_empty() && normalized.contains(alias.as_str()) {
                return Some(entry.clone());
            }
        }
    }
    None
}

pub fn copy_mouse_labels(labels: &HashMap<String, String>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (code, label) in labels {
        if code.parse::<u16>().is_ok() && !label.trim().is_empty() {
            out.insert(code.clone(), label.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_matches_popular_models() {
        let tests: Vec<(u16, u16, &str, &str)> = vec![
            (0x046d, 0xc08b, "Logitech", "G502 Hero"),
            (0x046d, 0xc099, "Logitech", "G502 X"),
            (0x046d, 0xc094, "Logitech", "G Pro X Superlight"),
            (0x046d, 0xb034, "Logitech", "MX Master 3S"),
            (0x046d, 0x4074, "Logitech", "G305"),
            (0x1532, 0x00b2, "Razer", "DeathAdder V3"),
            (0x1532, 0x0099, "Razer", "Basilisk V3"),
            (0x1532, 0x00c1, "Razer", "Viper V3 Pro"),
            (0x1532, 0x00a7, "Razer", "Naga V2 / Pro"),
            (0x1038, 0x1824, "SteelSeries", "Rival 3"),
            (0x1038, 0x1836, "SteelSeries", "Aerox 3"),
            (0x1b1c, 0x1b5a, "Corsair", "M65"),
            (0x1b1c, 0x1b8b, "Corsair", "Scimitar RGB Elite"),
            (0x258a, 0x0036, "Glorious", "Model O"),
            (0x258a, 0x0033, "Glorious", "Model D"),
            (0x1af3, 0x0001, "Zowie", "EC2"),
        ];
        for (vendor, product, brand, model) in tests {
            let got = match_mouse_catalogue(vendor, product, "").unwrap_or_else(|| {
                panic!("match {vendor:04x}:{product:04x} = none, want {brand} {model}")
            });
            assert_eq!((got.brand.as_str(), got.model.as_str()), (brand, model));
        }
        let got = match_mouse_catalogue(0xffff, 0xffff, "Logitech MX Master 3S").unwrap();
        assert_eq!(got.model, "MX Master 3S");
        assert!(match_mouse_catalogue(0xffff, 0xffff, "Uncatalogued Mouse").is_none());
    }

    #[test]
    fn copy_labels_filters_bad_codes() {
        let mut labels = HashMap::new();
        labels.insert("277".to_string(), "DPI shift".to_string());
        labels.insert("x".to_string(), "nope".to_string());
        labels.insert("278".to_string(), "  ".to_string());
        let got = copy_mouse_labels(&labels);
        assert_eq!(got.len(), 1);
        assert_eq!(got["277"], "DPI shift");
    }
}
