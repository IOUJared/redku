//! Keybind, unbind and rebind emission for the generated Hyprland config.
//! Mirrors `ryoku/wm/hyprland/config_binds.go`.

use std::collections::{BTreeMap, HashMap};

use crate::config_store::{lua_str, Keybind, Overrides};

pub fn gen_keybind(k: &Keybind) -> String {
    if k.keys.trim().is_empty() {
        return String::new();
    }
    let dsp = match k.action.as_str() {
        "exec" | "" => {
            if k.value.trim().is_empty() {
                return String::new();
            }
            format!("hl.dsp.exec_cmd({})", lua_str(&k.value))
        }
        "close" => "hl.dsp.window.close()".to_string(),
        "fullscreen" => "hl.dsp.window.fullscreen()".to_string(),
        "togglefloating" => "hl.dsp.window.float({ action = \"toggle\" })".to_string(),
        _ => return String::new(),
    };
    let bind_one = |keys: &str| {
        if k.release {
            format!("hl.bind({}, {dsp}, {{ release = true }})\n", lua_str(keys))
        } else {
            format!("hl.bind({}, {dsp})\n", lua_str(keys))
        }
    };
    let mut out = bind_one(&k.keys);
    // The number pad fires whichever way NumLock sits: bind the twin too.
    for twin in redku_wm::binds::numpad_aliases(&k.keys) {
        out.push_str(&bind_one(&twin));
    }
    out
}

/// The active layout's number row. Until Settings saves an input
/// section, the hand-written keyboard.lua has the last word: its
/// last `kb_layout`/`kb_variant` assignment wins.
pub fn number_row(o: &Overrides) -> redku_wm::numberrow::NumberRow {
    let (mut layout, mut variant) = (o.input.kb_layout.clone(), o.input.kb_variant.clone());
    if !o.input_saved {
        let path = crate::config_store::hypr_config_dir().join("keyboard.lua");
        if let Ok(body) = std::fs::read_to_string(&path) {
            for line in body.lines() {
                let line = line.trim_start();
                for (key, slot) in [("kb_layout", &mut layout), ("kb_variant", &mut variant)] {
                    let Some(rest) = line.strip_prefix(key) else {
                        continue;
                    };
                    let Some(eq) = rest.find('=') else {
                        continue;
                    };
                    let value = rest[eq + 1..].trim();
                    if let Some(end) = value.find('"') {
                        if let Some(close) = value[end + 1..].find('"') {
                            *slot = value[end + 1..end + 1 + close].to_string();
                        }
                    }
                }
            }
        }
    }
    redku_wm::numberrow::NumberRow::for_layouts(&layout, &variant)
}

/// Drops shipped chords a config import must release; emitted before the
/// binds so the imported bind re-adds its chord after. On a layout
/// whose number row is not digits, the pressed symbol goes too: the
/// recorded digit chord and the key as it actually sends differ.
pub fn gen_unbinds(o: &Overrides) -> String {
    let row = number_row(o);
    let mut b = String::new();
    for chord in &o.unbinds {
        let chord = chord.trim();
        if chord.is_empty() {
            continue;
        }
        b.push_str(&format!("hl.unbind({})\n", lua_str(chord)));
        let pressed = row.main(chord);
        if pressed != chord {
            b.push_str(&format!("hl.unbind({})\n", lua_str(&pressed)));
        }
    }
    b
}

/// Respell digit chords the way the active layout sends them. Every
/// digit in a shipped or rebound chord becomes the layout's symbol
/// for that key, unless the symbol is already claimed by another
/// shipped default or the user's own keybind: Hyprland runs every
/// bind a key matches, so a collision leaves the holder alone. On a
/// digit-sending layout the output is byte-identical.
fn layout_rebinds(entries: &mut BTreeMap<String, String>, o: &Overrides) {
    let row = number_row(o);
    let mut effective: HashMap<String, String> = HashMap::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    for bind in redku_wm::binds::shipped_binds() {
        for chord in bind.expand() {
            let to = match entries.get(&chord) {
                Some(to) => to.clone(),
                None => row.shipped(&chord),
            };
            taken.insert(redku_wm::binds::norm_chord(&to));
            effective.insert(chord, to);
        }
    }
    for k in &o.keybinds {
        taken.insert(redku_wm::binds::norm_chord(&row.main(k.keys.trim())));
    }
    for (chord, to) in effective {
        let pressed = row.main(&to);
        let to = if pressed != to && !taken.contains(&redku_wm::binds::norm_chord(&pressed)) {
            pressed
        } else {
            to
        };
        if to != chord {
            entries.insert(chord, to);
        }
    }
}

/// The K() lookup binds.lua consults: `[default chord] = chosen chord`,
/// or false for a switched-off bind. Always a full table.
pub fn render_rebinds(o: &Overrides) -> Vec<u8> {
    let mut entries: BTreeMap<String, String> = BTreeMap::new();
    let rebinds: BTreeMap<String, String> = o.keybind_rebinds.clone().unwrap_or_default();
    let rebinds_hash: HashMap<String, String> = rebinds
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (raw_from, raw_to) in &rebinds {
        let from = raw_from.trim().to_string();
        let to = raw_to.trim().to_string();
        if from.is_empty() || to.is_empty() || from == to {
            continue;
        }
        if let (effective, true) = redku_wm::binds::family_rebind(&from, &rebinds_hash) {
            for n in 1..=10 {
                let from_n = redku_wm::binds::expand_chord(&from, n);
                let to_n = redku_wm::binds::expand_chord(&effective, n);
                entries.insert(from_n.clone(), to_n.clone());
                // The keypad sends a second keysym with NumLock off; the
                // lookup asks for that face too.
                let from_aliases = redku_wm::binds::numpad_aliases(&from_n);
                let to_aliases = redku_wm::binds::numpad_aliases(&to_n);
                if let (Some(fa), Some(ta)) = (from_aliases.first(), to_aliases.first()) {
                    entries.insert(fa.clone(), ta.clone());
                }
            }
            continue;
        }
        entries.insert(from, to);
    }

    // Disabled binds win over rebinds: applied last so switching a bind
    // off overrides its family entry and any legacy per-member entry.
    // A NoDisable bind's entry is ignored even in a hand-edited store.
    for raw_from in &redku_wm::binds::disabled_chords(&o.keybind_disabled) {
        let from = raw_from.trim();
        if from.is_empty() {
            continue;
        }
        if from.contains("{n}") {
            for n in 1..=10 {
                let from_n = redku_wm::binds::expand_chord(from, n);
                entries.insert(from_n.clone(), String::new());
                for twin in redku_wm::binds::numpad_aliases(&from_n) {
                    entries.insert(twin, String::new());
                }
            }
            continue;
        }
        entries.insert(from.to_string(), String::new());
    }

    layout_rebinds(&mut entries, o);

    let mut b = String::new();
    b.push_str("-- Generated by Redku Settings (Keybinds page); change it in the GUI, not here.\nreturn {\n");
    for (from, to) in &entries {
        if !to.is_empty() {
            b.push_str(&format!("\t[{}] = {},\n", lua_str(from), lua_str(to)));
        } else {
            b.push_str(&format!("\t[{}] = false,\n", lua_str(from)));
        }
    }
    b.push_str("}\n");
    b.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::{Keybind, Overrides};

    fn keybind(keys: &str, action: &str, value: &str) -> Keybind {
        Keybind {
            keys: keys.into(),
            action: action.into(),
            value: value.into(),
            release: false,
        }
    }

    #[test]
    fn gen_keybind_release_flag() {
        let mut bind = keybind("SUPER + M", "exec", "kitty");
        assert_eq!(
            gen_keybind(&bind),
            "hl.bind(\"SUPER + M\", hl.dsp.exec_cmd(\"kitty\"))\n"
        );
        bind.release = true;
        assert_eq!(
            gen_keybind(&bind),
            "hl.bind(\"SUPER + M\", hl.dsp.exec_cmd(\"kitty\"), { release = true })\n"
        );
    }

    #[test]
    fn gen_keybind_numpad_twin() {
        let two = gen_keybind(&keybind("SUPER + KP_5", "exec", "x"));
        assert!(
            two.contains("SUPER + KP_5") && two.contains("SUPER + KP_Begin"),
            "{two}"
        );
        let one = gen_keybind(&keybind("SUPER + M", "exec", "x"));
        assert_eq!(one.lines().count(), 1);
    }

    #[test]
    fn render_rebinds_expands_family() {
        let overrides = Overrides {
            keybind_rebinds: Some(BTreeMap::from([(
                "SUPER + {n}".to_string(),
                "SUPER + CTRL + {n}".to_string(),
            )])),
            ..Overrides::default()
        };
        let out = String::from_utf8_lossy(&render_rebinds(&overrides)).into_owned();
        assert_eq!(out.matches("SUPER + CTRL +").count(), 10, "{out}");

        let pad = Overrides {
            keybind_rebinds: Some(BTreeMap::from([(
                "SUPER + KP_{n}".to_string(),
                "SUPER + CTRL + KP_{n}".to_string(),
            )])),
            ..Overrides::default()
        };
        let out = String::from_utf8_lossy(&render_rebinds(&pad)).into_owned();
        // 10 digit entries + 10 NumLock-off twins carry the CTRL value.
        assert_eq!(out.matches("= \"SUPER + CTRL + KP_").count(), 20, "{out}");
        assert!(out.contains("KP_End"), "{out}");

        let plain = Overrides {
            keybind_rebinds: Some(BTreeMap::from([(
                "SUPER + Q".to_string(),
                "SUPER + W".to_string(),
            )])),
            ..Overrides::default()
        };
        let out = String::from_utf8_lossy(&render_rebinds(&plain)).into_owned();
        assert!(out.contains("[\"SUPER + Q\"] = \"SUPER + W\""), "{out}");
    }

    #[test]
    fn disabled_family_overrides_rebinds_and_twins() {
        let overrides = Overrides {
            keybind_rebinds: Some(BTreeMap::from([
                (
                    "SUPER + KP_{n}".to_string(),
                    "SUPER + CTRL + KP_{n}".to_string(),
                ),
                ("SUPER + KP_1".to_string(), "SUPER + ALT + KP_1".to_string()),
            ])),
            keybind_disabled: vec!["SUPER + KP_{n}".to_string()],
            ..Overrides::default()
        };
        let out = String::from_utf8_lossy(&render_rebinds(&overrides)).into_owned();
        // Every member and NumLock-off twin ends disabled, exactly once.
        assert!(out.contains("[\"SUPER + KP_1\"] = false"), "{out}");
        assert!(out.contains("[\"SUPER + KP_End\"] = false"), "{out}");
        assert!(!out.contains("SUPER + CTRL + KP_"), "{out}");
        assert!(!out.contains("SUPER + ALT + KP_1\"] = \"SUPER"), "{out}");
        assert_eq!(out.matches("[\"SUPER + KP_1\"]").count(), 1, "{out}");
        assert_eq!(gen_unbinds(&overrides), "", "disabled is not an unbind");
    }

    fn fr_overrides() -> Overrides {
        let mut o = Overrides::default();
        o.input.kb_layout = "fr".to_string();
        o.input_saved = true;
        o
    }

    #[test]
    fn number_row_follows_the_layout() {
        let mut overrides = fr_overrides();
        overrides.keybind_rebinds = Some(BTreeMap::from([(
            "SUPER + {n}".to_string(),
            "SUPER + CTRL + {n}".to_string(),
        )]));
        overrides.keybinds = vec![
            keybind("SUPER + eacute", "exec", "mine"),
            keybind("CTRL + ALT + 3", "exec", "term"),
        ];
        let out = String::from_utf8_lossy(&render_rebinds(&overrides)).into_owned();
        assert!(
            out.contains("[\"SUPER + 1\"] = \"SUPER + CTRL + ampersand\""),
            "{out}"
        );
        assert!(
            out.contains("[\"SUPER + 6\"] = \"SUPER + CTRL + minus\""),
            "{out}"
        );
        assert!(
            out.contains("[\"SUPER + minus\"] = \"SUPER + parenright\""),
            "{out}"
        );
        // The user's own eacute bind keeps the symbol; workspace 2 does
        // not steal it.
        assert!(
            !out.contains("[\"SUPER + 2\"] = \"SUPER + eacute\""),
            "{out}"
        );
        assert!(
            !out.contains("[\"SUPER + CTRL + 2\"] = \"SUPER + CTRL + eacute\""),
            "{out}"
        );
        // Custom digit binds respell to the pressed symbol.
        assert_eq!(
            number_row(&overrides).main("CTRL + ALT + 3"),
            "CTRL + ALT + quotedbl"
        );
        // Unbinds release both the recorded chord and the pressed one.
        let mut unbind = fr_overrides();
        unbind.unbinds = vec!["SUPER + 1".to_string()];
        let unbinds = gen_unbinds(&unbind);
        assert!(unbinds.contains("hl.unbind(\"SUPER + 1\")"), "{unbinds}");
        assert!(
            unbinds.contains("hl.unbind(\"SUPER + ampersand\")"),
            "{unbinds}"
        );
        // US: no twin, byte-identical shape.
        let unbind_us = Overrides {
            unbinds: vec!["SUPER + 1".to_string()],
            ..Overrides::default()
        };
        assert_eq!(gen_unbinds(&unbind_us), "hl.unbind(\"SUPER + 1\")\n");
    }

    #[test]
    fn number_row_reads_keyboard_lua_until_input_saved() {
        use crate::fake::{env_lock, TempDir};
        let _guard = env_lock();
        let dir = TempDir::new("numberrow-keyboard-lua");
        std::fs::create_dir_all(dir.path().join("hypr")).unwrap();
        std::fs::write(
            dir.path().join("hypr/keyboard.lua"),
            "-- kb_layout = \"us,ru\"\nkb_layout = \"be\"\n",
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        let overrides = Overrides::default();
        assert!(!overrides.input_saved);
        assert_eq!(number_row(&overrides).main("SUPER + 6"), "SUPER + section");
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn disabled_plain_bind_is_false_lookup_entry() {
        let overrides = Overrides {
            keybind_disabled: vec!["SUPER + Q".to_string()],
            ..Overrides::default()
        };
        let out = String::from_utf8_lossy(&render_rebinds(&overrides)).into_owned();
        assert!(out.contains("[\"SUPER + Q\"] = false"), "{out}");
    }
}
