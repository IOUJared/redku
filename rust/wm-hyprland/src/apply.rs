//! apply, defaults and session: the write half of the seam. `apply`
//! renders the neutral store into settings.lua, settings_window.lua and
//! rebinds.lua and reports what it could not express; `--preview` pushes
//! live and writes nothing. Mirrors `ryoku/wm/hyprland/apply.go`.

use std::io::Write;
use std::path::Path;

use redku_wm_protocol as proto;

use crate::config_binds::render_rebinds;
use crate::config_plugins::push_eval;
use crate::config_settings::{gen_lua, gen_settings_window_lua, live_lua};
use crate::config_store::{
    border_follows_palette, default_overrides, hypr_config_dir, load_store, read_neutral_store,
    split_store, write_overlay_lua, AnimCurve, AnimItem,
};
use crate::session::Compositor;

/// The desktop.* top-level keys this provider turns into Hyprland config.
const HYPR_DESKTOP_FIELDS: &[&str] = &[
    "appearance",
    "input",
    "cursor",
    "env",
    "windowRules",
    "appOverrides",
    "autostart",
    "keybinds",
    "keybindRebinds",
    "unbinds",
    "apps",
    "keybindDisabled",
    "windows",
];

pub fn run_apply(c: &dyn Compositor, args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let mut preview = false;
    let mut store_path: Option<String> = None;
    for arg in args {
        if arg == "--preview" {
            preview = true;
        } else if store_path.is_none() {
            store_path = Some(arg.clone());
        }
    }
    let Some(store_path) = store_path else {
        return Err("apply: missing store path".to_string());
    };
    let store_path = Path::new(&store_path);
    let overrides = load_store(store_path);

    if preview {
        let pads = crate::act::touchpad_names(c).unwrap_or_default();
        push_eval(
            c,
            &(live_lua(c, &overrides) + &crate::act::pad_speed_lua(&overrides.input, &pads)),
        );
        let report = proto::ApplyReport {
            provider: proto::PROVIDER_HYPRLAND.to_string(),
            written: Vec::new(),
            unhonored: unhonored(store_path),
            reload_needed: false,
        };
        return write_report(&report, out);
    }

    let follow = border_follows_palette(&overrides);
    write_overlay_lua("settings.lua", gen_lua(c, &overrides, follow).as_bytes())?;
    write_overlay_lua(
        "settings_window.lua",
        gen_settings_window_lua(&overrides.settings_window).as_bytes(),
    )?;
    write_overlay_lua("rebinds.lua", &render_rebinds(&overrides))?;
    redku_wm::greeter::publish_greeter_numlock(overrides.input.numlock_by_default);
    let report = proto::ApplyReport {
        provider: proto::PROVIDER_HYPRLAND.to_string(),
        written: vec![
            hypr_config_dir()
                .join("settings.lua")
                .to_string_lossy()
                .into_owned(),
            hypr_config_dir()
                .join("settings_window.lua")
                .to_string_lossy()
                .into_owned(),
            hypr_config_dir()
                .join("rebinds.lua")
                .to_string_lossy()
                .into_owned(),
        ],
        unhonored: unhonored(store_path),
        reload_needed: true,
    };
    write_report(&report, out)
}

fn write_report(report: &proto::ApplyReport, out: &mut dyn Write) -> Result<(), String> {
    let text = serde_json::to_string_pretty(report).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

/// Every desktop.* key the store carries that Hyprland cannot express.
fn unhonored(store_path: &Path) -> Vec<proto::Unhonored> {
    let Some(ns) = read_neutral_store(store_path) else {
        return Vec::new();
    };
    ns.desktop
        .keys()
        .filter(|key| !HYPR_DESKTOP_FIELDS.contains(&key.as_str()))
        .map(|key| proto::Unhonored {
            key: format!("desktop.{key}"),
            reason: "Hyprland has no setting for this.".to_string(),
        })
        .collect()
}

/// The provider's default subtree of the neutral store. Keyboard baseline
/// and animation inventory are probed from the live compositor; hardcoded
/// defaults stand when nothing answers.
pub fn run_defaults(c: &dyn Compositor, out: &mut dyn Write) -> Result<(), String> {
    let mut overrides = default_overrides();
    live_kb_defaults(c, &mut overrides.input);
    let (items, curves) = probe_animations(c);
    overrides.anim.items = items;
    overrides.anim.curves = curves;
    let ns = split_store(&overrides);
    let text = serde_json::to_string_pretty(&ns).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

fn probe_animations(c: &dyn Compositor) -> (Vec<AnimItem>, Vec<AnimCurve>) {
    let mut items: Vec<AnimItem> = Vec::new();
    let mut curves: Vec<AnimCurve> = Vec::new();
    let Ok(out) = c.ctl(&["animations".to_string(), "-j".to_string()]) else {
        return (items, curves);
    };
    let Ok(raw) = serde_json::from_slice::<Vec<serde_json::Value>>(&out) else {
        return (items, curves);
    };
    if raw.len() < 2 {
        return (items, curves);
    }
    #[derive(serde::Deserialize, Default)]
    struct RawAnim {
        #[serde(default)]
        name: String,
        #[serde(default)]
        overridden: bool,
        #[serde(default)]
        enabled: bool,
        #[serde(default)]
        speed: f64,
        #[serde(default)]
        bezier: String,
        #[serde(default)]
        style: String,
    }
    if let Ok(anims) = serde_json::from_value::<Vec<RawAnim>>(raw[0].clone()) {
        for anim in anims {
            if !anim.overridden || anim.name.starts_with("__") {
                continue;
            }
            items.push(AnimItem {
                leaf: anim.name,
                enabled: anim.enabled,
                speed: anim.speed,
                bezier: anim.bezier,
                style: anim.style,
            });
        }
    }
    #[derive(serde::Deserialize, Default)]
    struct RawCurve {
        #[serde(default)]
        name: String,
        #[serde(default, rename = "X0")]
        x0: f64,
        #[serde(default, rename = "Y0")]
        y0: f64,
        #[serde(default, rename = "X1")]
        x1: f64,
        #[serde(default, rename = "Y1")]
        y1: f64,
    }
    if let Ok(cs) = serde_json::from_value::<Vec<RawCurve>>(raw[1].clone()) {
        curves = cs
            .into_iter()
            .map(|curve| AnimCurve {
                name: curve.name,
                x0: curve.x0,
                y0: curve.y0,
                x1: curve.x1,
                y1: curve.y1,
            })
            .collect();
    }
    (items, curves)
}

fn live_kb_defaults(c: &dyn Compositor, input: &mut crate::config_store::Input) {
    let options: [(&str, &mut String); 3] = [
        ("input:kb_layout", &mut input.kb_layout),
        ("input:kb_variant", &mut input.kb_variant),
        ("input:kb_options", &mut input.kb_options),
    ];
    for (name, destination) in options {
        let Ok(out) = c.ctl(&["getoption".to_string(), name.to_string(), "-j".to_string()]) else {
            continue;
        };
        #[derive(serde::Deserialize, Default)]
        struct StrValue {
            #[serde(default, rename = "str")]
            value: String,
        }
        if let Ok(parsed) = serde_json::from_slice::<StrValue>(&out) {
            let trimmed = parsed.value.trim();
            if !trimmed.is_empty() {
                *destination = trimmed.to_string();
            }
        }
    }
}

/// Byte-identical to the entry the installer writes as a fallback when
/// the Hyprland package shipped none. Works with no live compositor.
const SESSION_ENTRY: &str = "[Desktop Entry]\nName=Hyprland\nComment=An intelligent dynamic tiling Wayland compositor\nExec=Hyprland\nType=Application\n";

pub fn run_session(out: &mut dyn Write) -> Result<(), String> {
    out.write_all(SESSION_ENTRY.as_bytes())
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{env_lock, FakeCompositor, TempDir};
    use std::path::Path;

    fn setup_config(label: &str) -> TempDir {
        let dir = TempDir::new(label);
        std::env::set_var("XDG_CONFIG_HOME", dir.path());
        dir
    }

    #[test]
    fn session_entry_exact() {
        let mut out: Vec<u8> = Vec::new();
        run_session(&mut out).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out),
            "[Desktop Entry]\nName=Hyprland\nComment=An intelligent dynamic tiling Wayland compositor\nExec=Hyprland\nType=Application\n"
        );
    }

    #[test]
    fn apply_writes_three_files_to_both_trees() {
        let _guard = env_lock();
        let dir = setup_config("apply-files");
        let store = dir.write(
            "desktop.json",
            br#"{"desktop":{"settingsWindow":{"mode":"custom","width":0.5,"height":0.5}}}"#,
        );
        // settingsWindow lives under wm.hyprland in splits, but loadStore
        // is namespace-agnostic, so a desktop.* placement also loads.
        let fake = FakeCompositor::new(true);
        let mut out: Vec<u8> = Vec::new();
        run_apply(&fake, &[store.to_string_lossy().into_owned()], &mut out).unwrap();
        let report: proto::ApplyReport = serde_json::from_slice(&out).unwrap();
        assert_eq!(report.provider, "hyprland");
        assert!(report.reload_needed);
        assert_eq!(report.written.len(), 3);
        for name in ["settings.lua", "settings_window.lua", "rebinds.lua"] {
            let live = dir.path().join("hypr").join(name);
            let overlay = dir.path().join("redku/user_edits/hypr").join(name);
            assert_eq!(
                std::fs::read(&live).unwrap(),
                std::fs::read(&overlay).unwrap(),
                "{name}"
            );
        }
        let window_body =
            std::fs::read_to_string(dir.path().join("hypr/settings_window.lua")).unwrap();
        assert!(
            window_body.contains("return { mode = \"custom\", width = 0.5, height = 0.5 }"),
            "{window_body}"
        );
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn apply_auto_hdr_reaches_both_trees() {
        let _guard = env_lock();
        let dir = setup_config("apply-hdr");
        let store = dir.write(
            "desktop.json",
            br#"{"wm":{"hyprland":{"render":{"autoHdr":true}}}}"#,
        );
        let fake = FakeCompositor::new(true);
        let mut out: Vec<u8> = Vec::new();
        run_apply(&fake, &[store.to_string_lossy().into_owned()], &mut out).unwrap();
        for tree in ["hypr/settings.lua", "redku/user_edits/hypr/settings.lua"] {
            let body = std::fs::read_to_string(dir.path().join(tree)).unwrap();
            assert!(body.contains("cm_auto_hdr = 1"), "{tree}: {body}");
        }
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn preview_writes_nothing() {
        let _guard = env_lock();
        let dir = setup_config("apply-preview");
        let store = dir.write("desktop.json", br#"{"desktop":{}}"#);
        let fake = FakeCompositor::new(true);
        fake.set_ctl_handler(|_| Ok(b"ok\n".to_vec()));
        let mut out: Vec<u8> = Vec::new();
        run_apply(
            &fake,
            &[store.to_string_lossy().into_owned(), "--preview".into()],
            &mut out,
        )
        .unwrap();
        assert!(!dir.path().join("hypr/settings.lua").exists());
        assert!(!fake.ctl_calls().is_empty(), "preview pushes live eval");
        let report: proto::ApplyReport = serde_json::from_slice(&out).unwrap();
        assert!(!report.reload_needed);
        assert!(report.written.is_empty());
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    #[test]
    fn unhonored_names_unknown_desktop_keys() {
        let dir = TempDir::new("unhonored");
        let store = dir.write(
            "desktop.json",
            br#"{"desktop":{"mysteryKey":1,"appearance":{}}}"#,
        );
        let entries = unhonored(Path::new(&store));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "desktop.mysteryKey");
        assert_eq!(entries[0].reason, "Hyprland has no setting for this.");
        assert!(unhonored(Path::new("/nonexistent.json")).is_empty());
    }

    #[test]
    fn defaults_with_dead_compositor_are_static() {
        let fake = FakeCompositor::new(false);
        let mut out: Vec<u8> = Vec::new();
        run_defaults(&fake, &mut out).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["desktop"]["appearance"]["gapsIn"], 12);
        assert_eq!(value["wm"]["hyprland"]["render"]["autoHdr"], false);
    }

    #[test]
    fn defaults_probe_animations_filters_internal_leaves() {
        let fake = FakeCompositor::new(true);
        fake.on_ctl(
            &["animations", "-j"],
            br#"[[{"name":"windows","overridden":true,"enabled":true,"speed":5,"bezier":"default","style":"popin 80%"},{"name":"__internal","overridden":true,"enabled":false,"speed":1,"bezier":"","style":""},{"name":"fade","overridden":false,"enabled":true,"speed":1,"bezier":"","style":""}],[{"name":"ease","X0":0.25,"Y0":0.1,"X1":0.25,"Y1":1}]]"#,
        );
        let mut out: Vec<u8> = Vec::new();
        run_defaults(&fake, &mut out).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        let items = value["wm"]["hyprland"]["anim"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0]["leaf"], "windows");
        let curves = value["wm"]["hyprland"]["anim"]["curves"]
            .as_array()
            .unwrap();
        assert_eq!(curves[0]["x0"], 0.25);
    }
}
