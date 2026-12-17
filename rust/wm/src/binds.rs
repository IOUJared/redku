//! The shipped Redku bind catalogue and chord arithmetic: normalisation,
//! family expansion, numpad twins, display tokens. Mirrors
//! `ryoku/wm/binds.go` (the catalogue table lives in `binds_catalogue.rs`).

use std::collections::{HashMap, HashSet};

use redku_wm_protocol::BindRow;

mod catalogue_data {
    include!("binds_catalogue.rs");
}
pub use catalogue_data::CATALOGUE;

/// One shipped Redku bind, compositor-neutral.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogBind {
    pub id: &'static str,
    pub category: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub chord: &'static str,
    pub kind: &'static str,
    pub locked: bool,
    /// The bind can move to another chord but never be switched off:
    /// Settings stays one shortcut away whatever else changed.
    pub no_disable: bool,
    /// Chord carries `{n}` and stands for ten binds, n = 1..10 on n%10.
    pub family: bool,
    /// Numpad family: KP_1..KP_9 then KP_0.
    pub numpad: bool,
}

impl CatalogBind {
    pub const PLAIN: CatalogBind = CatalogBind {
        id: "",
        category: "",
        label: "",
        hint: "",
        chord: "",
        kind: "",
        locked: false,
        no_disable: false,
        family: false,
        numpad: false,
    };

    /// The ten chords of a family, or the single chord of a plain bind.
    pub fn expand(&self) -> Vec<String> {
        if !self.family {
            return vec![self.chord.to_string()];
        }
        (1..=10).map(|n| expand_chord(self.chord, n)).collect()
    }
}

/// The module path a bind-spawned qs surface needs.
pub const QML_ENV: &str =
    r#"env QML_IMPORT_PATH="$HOME/.local/lib/qt6/qml" QML2_IMPORT_PATH="$HOME/.local/lib/qt6/qml""#;

/// The catalogue, in legend order.
pub fn shipped_binds() -> &'static [CatalogBind] {
    CATALOGUE
}

/// Distinct category names in catalogue order.
pub fn categories() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for bind in CATALOGUE {
        if !out.contains(&bind.category) {
            out.push(bind.category);
        }
    }
    out
}

/// Substitutes a family placeholder: `{n}` becomes n%10 (tenth on 0).
pub fn expand_chord(chord: &str, n: i64) -> String {
    chord.replacen("{n}", &((n % 10).to_string()), 1)
}

/// Resolves a family's stored rebind, guarding the value shape: the last
/// token must be the default's own `{n}` token and every earlier token a
/// modifier, so a stray entry cannot collapse ten keys onto one chord.
pub fn family_rebind(def: &str, rebinds: &HashMap<String, String>) -> (String, bool) {
    let to = rebinds
        .get(def)
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    if to.is_empty() || to == def {
        return (def.to_string(), false);
    }
    let parts: Vec<&str> = to.split(" + ").collect();
    let def_parts: Vec<&str> = def.split(" + ").collect();
    if parts.last() != def_parts.last() {
        return (def.to_string(), false);
    }
    for token in &parts[..parts.len().saturating_sub(1)] {
        if modifier_order(token.to_uppercase().as_str()).is_none() {
            return (def.to_string(), false);
        }
    }
    (to, true)
}

const NUMPAD_NUMLOCK_OFF: &[(&str, &str)] = &[
    ("KP_1", "KP_End"),
    ("KP_2", "KP_Down"),
    ("KP_3", "KP_Next"),
    ("KP_4", "KP_Left"),
    ("KP_5", "KP_Begin"),
    ("KP_6", "KP_Right"),
    ("KP_7", "KP_Home"),
    ("KP_8", "KP_Up"),
    ("KP_9", "KP_Prior"),
    ("KP_0", "KP_Insert"),
];

/// The chord again with its number-pad digit swapped for the NumLock-off
/// keysym, or empty when the chord holds no number-pad digit.
pub fn numpad_aliases(chord: &str) -> Vec<String> {
    let parts: Vec<&str> = chord.split(" + ").collect();
    for (index, part) in parts.iter().enumerate() {
        if let Some(off) = NUMPAD_NUMLOCK_OFF
            .iter()
            .find(|(digit, _)| digit == part)
            .map(|(_, off)| *off)
        {
            let mut aliased = parts.clone();
            aliased[index] = off;
            return vec![aliased.join(" + ")];
        }
    }
    Vec::new()
}

fn display_name(token: &str) -> Option<&'static str> {
    Some(match token {
        "SUPER" => "Super",
        "SHIFT" => "Shift",
        "CTRL" => "Ctrl",
        "ALT" => "Alt",
        "Return" => "Enter",
        "Escape" => "Esc",
        "space" => "Space",
        "Prior" => "Page Up",
        "Next" => "Page Down",
        "grave" => "`",
        "comma" => ",",
        "minus" => "-",
        "equal" => "=",
        "bracketleft" => "[",
        "bracketright" => "]",
        "parenright" => ")",
        "mouse:272" => "LMB",
        "mouse:273" => "RMB",
        "mouse_up" => "Scroll Up",
        "mouse_down" => "Scroll Down",
        "XF86AudioRaiseVolume" => "Vol +",
        "XF86AudioLowerVolume" => "Vol -",
        "XF86AudioMute" => "Mute",
        "XF86AudioMicMute" => "Mic mute",
        "XF86AudioPlay" => "Play",
        "XF86AudioPause" => "Pause",
        "XF86AudioNext" => "Next",
        "XF86AudioPrev" => "Prev",
        "XF86MonBrightnessUp" => "Brightness +",
        "XF86MonBrightnessDown" => "Brightness -",
        "XF86TouchpadToggle" => "Touchpad",
        "XF86TouchpadOn" => "Touchpad On",
        "XF86TouchpadOff" => "Touchpad Off",
        _ => return None,
    })
}

fn display_token(token: &str) -> String {
    if let Some(name) = display_name(token) {
        return name.to_string();
    }
    match token {
        "{n}" => "1 \u{2026} 0".to_string(),
        "KP_{n}" => "Num 1 \u{2026} 0".to_string(),
        _ => {
            if let Some(digit) = token.strip_prefix("KP_") {
                if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() {
                    return format!("Num {digit}");
                }
            }
            token.to_string()
        }
    }
}

/// Splits a chord into the tokens the sheet renders.
pub fn display_keys(chord: &str) -> Vec<String> {
    chord.split(" + ").map(display_token).collect()
}

fn modifier_order(token: &str) -> Option<i64> {
    match token {
        "SUPER" => Some(0),
        "CTRL" => Some(1),
        "ALT" => Some(2),
        "SHIFT" => Some(3),
        _ => None,
    }
}

/// A chord's clash-detection form: modifiers upper-cased in canonical
/// order, the key last with its case preserved.
pub fn norm_chord(chord: &str) -> String {
    let mut mods: Vec<String> = Vec::new();
    let mut keys: Vec<&str> = Vec::new();
    for raw in chord.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let upper = token.to_uppercase();
        if modifier_order(&upper).is_some() {
            mods.push(upper);
        } else {
            keys.push(token);
        }
    }
    mods.sort_by_key(|m| modifier_order(m).unwrap_or(99));
    let mut all: Vec<String> = mods;
    all.extend(keys.iter().map(|key| key.to_string()));
    all.join(" + ")
}

/// The switched-off chords a provider honours: trimmed, blanks
/// dropped, and every entry for a NoDisable bind ignored, so a
/// hand-edited store or an old Hub cannot take that bind's chord away.
/// The stored key is always the shipped default, the stable id a
/// rebind is recorded over, so a bind that is both moved and switched
/// off is found by the same key either way.
pub fn disabled_chords(list: &[String]) -> Vec<String> {
    let fixed: HashSet<String> = CATALOGUE
        .iter()
        .filter(|bind| bind.no_disable)
        .map(|bind| norm_chord(bind.chord))
        .collect();
    list.iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && !fixed.contains(&norm_chord(value)))
        .collect()
}

/// The switched-off chords as a lookup.
pub fn disabled_set(list: &[String]) -> HashSet<String> {
    disabled_chords(list).into_iter().collect()
}

/// Decodes a provider's binds answer; blank input is an empty list.
pub fn decode_binds(out: &[u8]) -> crate::Result<Vec<BindRow>> {
    let text = String::from_utf8_lossy(out);
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_slice(out).map_err(|err| crate::WmError::Provider(format!("binds: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(id: &str) -> &'static CatalogBind {
        CATALOGUE.iter().find(|bind| bind.id == id).expect(id)
    }

    // Mirrors binds_test.go.
    #[test]
    fn shipped_ids_unique_and_chords_normal() {
        let mut seen = HashSet::new();
        for bind in CATALOGUE {
            assert!(seen.insert(bind.id), "duplicate bind id {}", bind.id);
            assert_eq!(
                norm_chord(bind.chord),
                bind.chord,
                "chord not normal: {}",
                bind.id
            );
        }
    }

    #[test]
    fn categories_order() {
        assert_eq!(
            categories(),
            vec![
                "Windows",
                "Focus",
                "Move",
                "Resize",
                "Workspaces",
                "Displays",
                "Apps",
                "Shell",
                "Media",
                "Hardware",
                "Mouse"
            ]
        );
    }

    #[test]
    fn expand_families() {
        let focus = find("workspace.focus");
        let expanded = focus.expand();
        assert_eq!(expanded.len(), 10);
        assert_eq!(expanded[0], "SUPER + 1");
        assert_eq!(expanded[9], "SUPER + 0");
        let pad = find("workspace.focus.numpad");
        assert_eq!(pad.expand()[9], "SUPER + KP_0");
        assert_eq!(find("app.terminal").expand(), vec!["SUPER + Return"]);
        for bind in CATALOGUE.iter().filter(|b| b.family) {
            assert_eq!(bind.expand().len(), 10, "{}", bind.id);
        }
    }

    #[test]
    fn expand_chord_cases() {
        assert_eq!(expand_chord("SUPER + {n}", 10), "SUPER + 0");
        assert_eq!(expand_chord("SUPER + KP_{n}", 3), "SUPER + KP_3");
        assert_eq!(expand_chord("SUPER + Q", 3), "SUPER + Q");
    }

    #[test]
    fn family_rebind_cases() {
        let def = "SUPER + {n}";
        let with = |value: &str| {
            let mut map = HashMap::new();
            map.insert(def.to_string(), value.to_string());
            map
        };
        assert_eq!(
            family_rebind(def, &HashMap::new()),
            (def.to_string(), false)
        );
        assert_eq!(family_rebind(def, &with(def)), (def.to_string(), false));
        assert_eq!(
            family_rebind(def, &with("SUPER + CTRL + {n}")),
            ("SUPER + CTRL + {n}".to_string(), true)
        );
        // Placeholder dropped, digit-to-numpad, non-modifier token: rejected.
        for bad in ["SUPER + CTRL + X", "SUPER + KP_{n}", "SUPER + X + {n}", ""] {
            assert!(!family_rebind(def, &with(bad)).1, "accepted {bad:?}");
        }
    }

    #[test]
    fn numpad_aliases_round_trip() {
        assert_eq!(numpad_aliases("SUPER + KP_1"), vec!["SUPER + KP_End"]);
        assert_eq!(numpad_aliases("SUPER + KP_0"), vec!["SUPER + KP_Insert"]);
        assert!(numpad_aliases("SUPER + Q").is_empty());
        assert!(numpad_aliases("SUPER + KP_{n}").is_empty());
        // Bijective over the digit map.
        for (digit, off) in NUMPAD_NUMLOCK_OFF.iter() {
            let alias = numpad_aliases(&format!("SUPER + {digit}"));
            assert_eq!(alias, vec![format!("SUPER + {off}")]);
        }
    }

    #[test]
    fn display_keys_golden() {
        assert_eq!(display_keys("SUPER + Q"), vec!["Super", "Q"]);
        assert_eq!(display_keys("SUPER + grave"), vec!["Super", "`"]);
        assert_eq!(display_keys("SUPER + {n}"), vec!["Super", "1 \u{2026} 0"]);
        assert_eq!(
            display_keys("SUPER + KP_{n}"),
            vec!["Super", "Num 1 \u{2026} 0"]
        );
        assert_eq!(display_keys("SUPER + KP_3"), vec!["Super", "Num 3"]);
        assert_eq!(display_keys("SUPER + mouse:272"), vec!["Super", "LMB"]);
        assert_eq!(display_keys("XF86AudioMute"), vec!["Mute"]);
        assert_eq!(display_keys("Print"), vec!["Print"]);
    }

    #[test]
    fn disabled_chords_ignores_no_disable_binds() {
        // Settings (SUPER + comma) can move but never be switched off,
        // whatever spelling a hand-edited store uses.
        let list = vec![
            "SUPER + comma".to_string(),
            "super+comma".to_string(),
            "SUPER + Q".to_string(),
            "  ".to_string(),
        ];
        assert_eq!(disabled_chords(&list), vec!["SUPER + Q".to_string()]);
        let set = disabled_set(&list);
        assert!(set.contains("SUPER + Q"));
        assert!(!set.iter().any(|c| norm_chord(c) == "SUPER + comma"));
        assert!(find("shell.settings").no_disable);
    }

    #[test]
    fn norm_chord_collapses_spelling() {
        assert_eq!(norm_chord("shift+super+q"), "SUPER + SHIFT + q");
        assert_eq!(norm_chord("CTRL + SUPER + X"), "SUPER + CTRL + X");
        assert_eq!(norm_chord("alt+Tab"), "ALT + Tab");
        assert_eq!(
            norm_chord("SUPER + CTRL + ALT + Left"),
            "SUPER + CTRL + ALT + Left"
        );
    }

    #[test]
    fn decode_binds_empty_and_rows() {
        assert_eq!(decode_binds(b"  ").unwrap(), Vec::<BindRow>::new());
        let rows = decode_binds(
            br#"[{"id":"window.close","category":"Windows","label":"Close window","keys":["Super","Q"],"default":"SUPER + Q","chord":"SUPER + Q","kind":"wm","rebindable":true,"locked":false}]"#,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "window.close");
        assert_eq!(rows[0].unhonored, "");
    }
}
