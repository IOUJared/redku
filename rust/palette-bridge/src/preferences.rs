//! Bridge preferences (the Spotify colour controls): defaults, decode of
//! the user's `ryogami.json`, and range validation. Mirrors
//! `ryoku/palette-bridge/preferences.go`, including its output field order
//! and error strings for the cases callers surface.

use std::path::Path;

use crate::hub::{PaletteHub, Snapshot, SnapshotSource};
use crate::json::{self, Value};

/// The twelve Spotify controls. Field order here is the JSON output order,
/// as with the Go struct.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotifyPreferences {
    pub neutral_style: bool,
    pub accent_strength: f64,
    pub surface_tint: f64,
    pub neutral_text: bool,
    pub remove_gradients: bool,
    pub surface_brightness: f64,
    pub sidebar_tint: f64,
    pub player_tint: f64,
    pub card_tint: f64,
    pub accent_buttons: bool,
    pub accent_progress: bool,
    pub accent_links: bool,
}

impl Default for SpotifyPreferences {
    fn default() -> SpotifyPreferences {
        SpotifyPreferences {
            neutral_style: false,
            accent_strength: 100.0,
            surface_tint: 5.0,
            neutral_text: true,
            remove_gradients: true,
            surface_brightness: 50.0,
            sidebar_tint: 100.0,
            player_tint: 100.0,
            card_tint: 100.0,
            accent_buttons: true,
            accent_progress: true,
            accent_links: true,
        }
    }
}

/// Preferences with the same validity rules as the palette: an accepted
/// decode publishes; a rejected one leaves the last valid value standing.
pub struct PreferencesHub {
    inner: PaletteHub,
}

impl PreferencesHub {
    /// Starts at the defaults, already published as version 1, so the
    /// endpoint answers before any user file exists.
    pub fn new() -> PreferencesHub {
        let hub = PreferencesHub {
            inner: PaletteHub::new(),
        };
        hub.inner
            .publish_snapshot(encode(&SpotifyPreferences::default()));
        hub
    }

    /// Reads the preferences file; a missing file means the defaults.
    pub fn read_file(&self, path: &Path) -> Result<(), String> {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => b"{}".to_vec(),
            Err(err) => return Err(err.to_string()),
        };
        let valid = decode_preferences(&data)?;
        self.inner.publish_snapshot(valid);
        Ok(())
    }
}

impl SnapshotSource for PreferencesHub {
    fn snapshot(&self) -> Snapshot {
        self.inner.snapshot()
    }

    fn register_client(&self) -> (u64, std::sync::Arc<crate::hub::ClientQueue>, Snapshot) {
        self.inner.register_client()
    }

    fn unregister_client(&self, id: u64) {
        self.inner.unregister_client(id)
    }
}

fn encode(preferences: &SpotifyPreferences) -> Vec<u8> {
    format!(
        "{{\"spotify\":{{\"neutralStyle\":{},\"accentStrength\":{},\"surfaceTint\":{},\"neutralText\":{},\"removeGradients\":{},\"surfaceBrightness\":{},\"sidebarTint\":{},\"playerTint\":{},\"cardTint\":{},\"accentButtons\":{},\"accentProgress\":{},\"accentLinks\":{}}}}}",
        preferences.neutral_style,
        go_number(preferences.accent_strength),
        go_number(preferences.surface_tint),
        preferences.neutral_text,
        preferences.remove_gradients,
        go_number(preferences.surface_brightness),
        go_number(preferences.sidebar_tint),
        go_number(preferences.player_tint),
        go_number(preferences.card_tint),
        preferences.accent_buttons,
        preferences.accent_progress,
        preferences.accent_links,
    )
    .into_bytes()
}

/// `encoding/json` renders integral float64 values without a fraction
/// (`100`, not `100.0`); the golden fixtures pin that shape.
fn go_number(value: f64) -> String {
    if value == value.trunc() && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn preferences_object(value: &Value) -> Result<&Vec<(String, Value)>, String> {
    match value {
        Value::Object(members) => Ok(members),
        Value::Null => Err("preferences must be an object".to_string()),
        other => Err(format!(
            "json: cannot unmarshal {} into Go value of type map[string]json.RawMessage",
            other.kind()
        )),
    }
}

enum Field {
    Bool(fn(&mut SpotifyPreferences, bool)),
    Number(fn(&mut SpotifyPreferences, f64)),
}

fn bool_field(setter: fn(&mut SpotifyPreferences, bool)) -> Field {
    Field::Bool(setter)
}

fn number_field(setter: fn(&mut SpotifyPreferences, f64)) -> Field {
    Field::Number(setter)
}

/// Decodes a preferences document over the defaults, exactly as the Go
/// bridge does: unknown keys ignored, known keys type-checked, null
/// rejected, ranges enforced.
pub fn decode_preferences(data: &[u8]) -> Result<Vec<u8>, String> {
    let parsed = json::parse(data)?;
    let mut preferences = SpotifyPreferences::default();
    preferences_object(&parsed)?;
    if let Some(bridge_value) = parsed.get("paletteBridge") {
        preferences_object(bridge_value).map_err(|err| format!("paletteBridge: {err}"))?;
        if let Some(spotify_value) = bridge_value.get("spotify") {
            preferences_object(spotify_value)
                .map_err(|err| format!("paletteBridge.spotify: {err}"))?;
            let fields: [(&str, Field); 12] = [
                ("neutralStyle", bool_field(|p, v| p.neutral_style = v)),
                ("accentStrength", number_field(|p, v| p.accent_strength = v)),
                ("surfaceTint", number_field(|p, v| p.surface_tint = v)),
                ("neutralText", bool_field(|p, v| p.neutral_text = v)),
                ("removeGradients", bool_field(|p, v| p.remove_gradients = v)),
                (
                    "surfaceBrightness",
                    number_field(|p, v| p.surface_brightness = v),
                ),
                ("sidebarTint", number_field(|p, v| p.sidebar_tint = v)),
                ("playerTint", number_field(|p, v| p.player_tint = v)),
                ("cardTint", number_field(|p, v| p.card_tint = v)),
                ("accentButtons", bool_field(|p, v| p.accent_buttons = v)),
                ("accentProgress", bool_field(|p, v| p.accent_progress = v)),
                ("accentLinks", bool_field(|p, v| p.accent_links = v)),
            ];
            for (key, field) in fields {
                let Some(value) = spotify_value.get(key) else {
                    continue;
                };
                if matches!(value, Value::Null) {
                    return Err(format!("spotify.{key} must not be null"));
                }
                match (value, &field) {
                    (Value::Bool(flag), Field::Bool(set)) => set(&mut preferences, *flag),
                    (Value::Number(lexeme), Field::Number(set)) => {
                        let number: f64 = lexeme
                            .parse()
                            .map_err(|_| format!("spotify.{key}: json: cannot unmarshal number {lexeme} into Go value of type float64"))?;
                        set(&mut preferences, number);
                    }
                    (other, Field::Bool(_)) => {
                        return Err(format!(
                            "spotify.{key}: json: cannot unmarshal {} into Go value of type bool",
                            other.kind()
                        ));
                    }
                    (other, Field::Number(_)) => {
                        return Err(format!(
                            "spotify.{key}: json: cannot unmarshal {} into Go value of type float64",
                            other.kind()
                        ));
                    }
                }
            }
        }
    }
    let spotify = &preferences;
    if spotify.accent_strength < 0.0 || spotify.accent_strength > 100.0 {
        return Err("spotify.accentStrength must be between 0 and 100".to_string());
    }
    if spotify.surface_tint < 0.0 || spotify.surface_tint > 20.0 {
        return Err("spotify.surfaceTint must be between 0 and 20".to_string());
    }
    for (name, value) in [
        ("surfaceBrightness", spotify.surface_brightness),
        ("sidebarTint", spotify.sidebar_tint),
        ("playerTint", spotify.player_tint),
        ("cardTint", spotify.card_tint),
    ] {
        if value < 0.0 || value > 100.0 {
            return Err(format!("spotify.{name} must be between 0 and 100"));
        }
    }
    Ok(encode(&preferences))
}

#[cfg(test)]
mod tests {
    use super::{decode_preferences, PreferencesHub};
    use crate::hub::SnapshotSource;
    use crate::test_support;

    const DEFAULT_PREFERENCES: &str = r#"{"spotify":{"neutralStyle":false,"accentStrength":100,"surfaceTint":5,"neutralText":true,"removeGradients":true,"surfaceBrightness":50,"sidebarTint":100,"playerTint":100,"cardTint":100,"accentButtons":true,"accentProgress":true,"accentLinks":true}}"#;

    // Mirrors TestPreferencesDefaultsToggleAndInvalidUpdates.
    #[test]
    fn defaults_toggle_and_invalid_updates() {
        let dir = test_support::TempDir::new("preferences");
        let path = dir.path().join("ryogami.json");
        let hub = PreferencesHub::new();
        assert_eq!(
            hub.snapshot().data,
            DEFAULT_PREFERENCES.as_bytes(),
            "defaults"
        );
        hub.read_file(&path).unwrap();
        let data = r#"{"unrelated":{"private":"secret"},"paletteBridge":{"spotify":{"neutralStyle":true,"accentStrength":40,"surfaceTint":12,"neutralText":false,"removeGradients":false}}}"#;
        std::fs::write(&path, data).unwrap();
        hub.read_file(&path).unwrap();
        let want = r#"{"spotify":{"neutralStyle":true,"accentStrength":40,"surfaceTint":12,"neutralText":false,"removeGradients":false,"surfaceBrightness":50,"sidebarTint":100,"playerTint":100,"cardTint":100,"accentButtons":true,"accentProgress":true,"accentLinks":true}}"#;
        assert_eq!(hub.snapshot().data, want.as_bytes());
        for invalid in [
            "{",
            "null",
            "[]",
            r#"{"paletteBridge":{"spotify":true}}"#,
            r#"{"paletteBridge":{"spotify":{"neutralStyle":"true"}}}"#,
            r#"{"paletteBridge":{"spotify":{"neutralText":null}}}"#,
            r#"{"paletteBridge":{"spotify":{"accentStrength":101}}}"#,
            r#"{"paletteBridge":{"spotify":{"accentStrength":-1}}}"#,
            r#"{"paletteBridge":{"spotify":{"surfaceTint":21}}}"#,
            r#"{"paletteBridge":{"spotify":{"surfaceTint":-1}}}"#,
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(hub.read_file(&path).is_err(), "accepted {invalid}");
            assert_eq!(
                hub.snapshot().data,
                want.as_bytes(),
                "invalid update replaced last valid"
            );
        }
        std::fs::remove_file(&path).unwrap();
        hub.read_file(&path).unwrap();
        assert_eq!(
            hub.snapshot().data,
            DEFAULT_PREFERENCES.as_bytes(),
            "removed file"
        );
    }

    #[test]
    fn read_failure_retains_defaults_and_last_valid() {
        let dir = test_support::TempDir::new("preferences-read");
        let hub = PreferencesHub::new();
        assert!(
            hub.read_file(dir.path()).is_err(),
            "reading a directory succeeded"
        );
        assert_eq!(hub.snapshot().data, DEFAULT_PREFERENCES.as_bytes());
        let path = dir.path().join("ryogami.json");
        std::fs::write(
            &path,
            r#"{"paletteBridge":{"spotify":{"neutralStyle":true}}}"#,
        )
        .unwrap();
        hub.read_file(&path).unwrap();
        let prior = hub.snapshot().data;
        assert!(hub.read_file(dir.path()).is_err());
        assert_eq!(hub.snapshot().data, prior);
    }

    // Mirrors TestPreferencesGranularControls.
    #[test]
    fn granular_controls() {
        for field in ["surfaceBrightness", "sidebarTint", "playerTint", "cardTint"] {
            for value in ["0", "42.5", "100"] {
                let data = decode_preferences(
                    format!(r#"{{"paletteBridge":{{"spotify":{{"{field}":{value}}}}}}}"#)
                        .as_bytes(),
                )
                .unwrap_or_else(|err| panic!("{field}={value}: {err}"));
                assert!(
                    String::from_utf8_lossy(&data).contains(&format!(r#""{field}":{value}"#)),
                    "{field} = {data:?}, want {value}"
                );
            }
            for value in ["-1", "101", "\"50\"", "true", "null"] {
                let input = format!(r#"{{"paletteBridge":{{"spotify":{{"{field}":{value}}}}}}}"#);
                assert!(
                    decode_preferences(input.as_bytes()).is_err(),
                    "accepted {input}"
                );
            }
        }
        for field in ["accentButtons", "accentProgress", "accentLinks"] {
            for value in ["true", "false"] {
                let data = decode_preferences(
                    format!(r#"{{"paletteBridge":{{"spotify":{{"{field}":{value}}}}}}}"#)
                        .as_bytes(),
                )
                .unwrap();
                assert!(
                    String::from_utf8_lossy(&data).contains(&format!(r#""{field}":{value}"#)),
                    "toggle missing from {data:?}"
                );
            }
            for value in ["0", "\"true\"", "null"] {
                let input = format!(r#"{{"paletteBridge":{{"spotify":{{"{field}":{value}}}}}}}"#);
                assert!(
                    decode_preferences(input.as_bytes()).is_err(),
                    "accepted {input}"
                );
            }
        }
    }
}
