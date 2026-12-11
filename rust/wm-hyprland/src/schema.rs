//! The Hyprland-exclusive settings rows, embedded verbatim from
//! `schema.json` (the single source the Hub renders from). Mirrors
//! `ryoku/wm/hyprland/schema.go`.

use std::io::Write;

static SCHEMA_ROWS: &[u8] = include_bytes!("schema.json");

pub fn run_schema(out: &mut dyn Write) -> Result<(), String> {
    out.write_all(SCHEMA_ROWS).map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_rows_are_the_embedded_json_array() {
        let mut out: Vec<u8> = Vec::new();
        run_schema(&mut out).unwrap();
        assert_eq!(out, SCHEMA_ROWS);
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&out).unwrap();
        assert!(!rows.is_empty());
        // The settingsWindow rows the defaults contract names.
        let keys: Vec<&str> = rows
            .iter()
            .filter_map(|row| row.get("key").and_then(|key| key.as_str()))
            .collect();
        for key in [
            "wm.hyprland.settingsWindow.mode",
            "wm.hyprland.settingsWindow.width",
            "wm.hyprland.settingsWindow.height",
        ] {
            assert!(keys.contains(&key), "missing {key}");
        }
    }
}
