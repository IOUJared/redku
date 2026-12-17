//! The capability manifest. Every entry must actually be honoured in
//! act, apply or plugins. Mirrors `ryoku/wm/hyprland/caps.go`.
//!
//! `nativeOverview` is absent because Hyprland ships no overview, and
//! `keyboardGrabSharesPointer` is absent because a layer surface holding
//! exclusive keyboard focus also takes every pointer event.

use std::io::Write;

use redku_wm_protocol as proto;

use crate::session::Compositor;

pub static FOREIGN_APIS: &[&str] = &[
    proto::FOREIGN_API_HYPRCTL,
    proto::FOREIGN_API_HYPRLAND_IPC,
    proto::FOREIGN_API_QUICKSHELL_HYPRLAND,
];

pub static CAPS_MANIFEST: &[&str] = &[
    proto::CAP_WORKSPACES,
    proto::CAP_SPECIAL_WORKSPACE,
    proto::CAP_WORKSPACE_MOVE_TO_OUTPUT,
    proto::CAP_WINDOW_WORKSPACE_MAP,
    proto::CAP_WORKSPACE_FULLSCREEN_STATE,
    proto::CAP_WINDOW_GEOMETRY,
    proto::CAP_FOCUS_HISTORY,
    proto::CAP_WINDOW_RULES,
    proto::CAP_LAYER_RULES,
    proto::CAP_SUBMAP,
    proto::CAP_GLOBAL_SHORTCUTS,
    proto::CAP_FOCUS_GRAB,
    proto::CAP_WORKSPACE_SLIDE_STYLE,
    proto::CAP_SCREEN_SHADER,
    proto::CAP_PLUGINS,
    proto::CAP_LIVE_CONFIG_EVAL,
    proto::CAP_CONFIG_RELOAD,
    proto::CAP_ANIMATIONS,
    proto::CAP_CURSOR_SET,
    proto::CAP_OUTPUT_POWER,
    proto::CAP_KEYBOARD_LAYOUT_SWITCH,
    proto::CAP_MONITOR_CONFIG,
    proto::CAP_OUTPUT_MIRROR,
    proto::CAP_OUTPUT_HDR,
    proto::CAP_WINDOW_FLOAT,
    proto::CAP_WINDOW_PLACE,
    proto::CAP_TILED_LAYOUT,
    proto::CAP_PER_WORKSPACE_LAYOUT,
    proto::CAP_SESSION_EXIT,
    proto::CAP_NIGHT_LIGHT,
    proto::CAP_TOUCHPAD_TOGGLE,
    proto::CAP_PALETTE_BORDER,
    proto::CAP_PERSISTENT_SCREEN_CAPTURE,
];

/// Neutral window-rule action ids the config writer honours, in Hub order.
pub static WINDOW_RULE_ACTIONS: &[&str] = &[
    "float",
    "tile",
    "pin",
    "fullscreen",
    "maximize",
    "center",
    "immediate",
    "pseudo",
    "norounding",
    "noborder",
    "opacity",
    "size",
    "move",
    "workspace",
    "idleinhibit",
    "suppressevent",
    "blur",
    "noanim",
    "blurpopups",
    "xray",
    "abovelock",
    "noshadow",
    "ignorealpha",
    "dimaround",
];

/// The packages a switch away from Hyprland reclaims, most significant
/// first. `redku-desktop` itself is shared and left out.
pub static COMPOSITOR_PACKAGES: &[&str] = &[
    "redku-desktop-hyprland",
    "hyprland",
    "hypr-dynamic-cursors",
    "redku-hypr-plugins",
    "hyprglass",
    "hyprgrass",
    "imgborders",
    "redku-keysounds",
    "hyprpolkitagent",
    "xdg-desktop-portal-hyprland",
    "hyprland-preview-share-picker",
    "hypridle",
    "hyprpicker",
    "hyprsunset",
];

/// The fixed manifest. Hyprland does not gain features while running.
pub fn caps_manifest(c: &dyn Compositor) -> proto::Caps {
    proto::Caps {
        name: proto::PROVIDER_HYPRLAND.to_string(),
        version: probe_version(c),
        instance: instance_handle(c),
        supports: CAPS_MANIFEST.iter().map(|s| s.to_string()).collect(),
        workspace_model: proto::WORKSPACE_MODEL_FIXED.to_string(),
        foreign_apis: FOREIGN_APIS.iter().map(|s| s.to_string()).collect(),
        setting_domains: vec![
            "desktop".to_string(),
            format!("wm.{}", proto::PROVIDER_HYPRLAND),
        ],
        config_files: redku_wm::detect::config_files(proto::PROVIDER_HYPRLAND),
        generated_files: redku_wm::detect::generated_config(proto::PROVIDER_HYPRLAND),
        portal_backend: "hyprland".to_string(),
        night_light_process: "hyprsunset".to_string(),
        packages: COMPOSITOR_PACKAGES.iter().map(|s| s.to_string()).collect(),
        window_rule_actions: WINDOW_RULE_ACTIONS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Opaque to consumers, which only string-compare it.
fn instance_handle(c: &dyn Compositor) -> String {
    if !c.alive() {
        return String::new();
    }
    std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default()
}

/// Probed best-effort: the installer and doctor need a manifest before
/// any compositor is running.
fn probe_version(c: &dyn Compositor) -> String {
    if !c.alive() {
        return String::new();
    }
    let Ok(out) = c.ctl(&["version".to_string(), "-j".to_string()]) else {
        return String::new();
    };
    #[derive(serde::Deserialize)]
    struct Version {
        #[serde(default)]
        tag: String,
    }
    match serde_json::from_slice::<Version>(&out) {
        Ok(v) => v.tag.trim().to_string(),
        Err(_) => String::new(),
    }
}

pub fn run_caps(c: &dyn Compositor, out: &mut dyn Write) -> Result<(), String> {
    let caps = caps_manifest(c);
    let text = serde_json::to_string_pretty(&caps).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;

    #[test]
    fn manifest_is_deliverable() {
        for cap in CAPS_MANIFEST {
            assert!(
                proto::ALL_CAPABILITIES.contains(cap),
                "manifest claims unknown capability {cap}"
            );
        }
    }

    #[test]
    fn claims_and_denies_pinned_capabilities() {
        assert!(CAPS_MANIFEST.contains(&proto::CAP_WORKSPACE_FULLSCREEN_STATE));
        assert!(CAPS_MANIFEST.contains(&proto::CAP_PERSISTENT_SCREEN_CAPTURE));
        assert!(CAPS_MANIFEST.contains(&proto::CAP_WORKSPACE_SLIDE_STYLE));
        assert!(!CAPS_MANIFEST.contains(&proto::CAP_KEYBOARD_GRAB_SHARES_POINTER));
        assert!(!CAPS_MANIFEST.contains(&proto::CAP_NATIVE_OVERVIEW));
    }

    #[test]
    fn serves_foreign_shell_apis_in_order() {
        assert_eq!(
            FOREIGN_APIS,
            &["hyprctl", "hyprland-ipc", "quickshell-hyprland"]
        );
    }

    #[test]
    fn manifest_fields_and_dead_probe() {
        let fake = FakeCompositor::default();
        let caps = caps_manifest(&fake);
        assert_eq!(caps.name, "hyprland");
        assert_eq!(caps.workspace_model, "fixed");
        assert_eq!(caps.portal_backend, "hyprland");
        assert_eq!(caps.night_light_process, "hyprsunset");
        assert_eq!(
            caps.setting_domains,
            vec!["desktop".to_string(), "wm.hyprland".to_string()]
        );
        assert_eq!(caps.version, "", "no live session: no version probe");
        assert_eq!(caps.instance, "");
        assert_eq!(caps.packages.len(), 14);
        assert_eq!(caps.window_rule_actions.len(), 24);
        assert!(caps
            .generated_files
            .contains(&"hypr/settings.lua".to_string()));
        // No version probe reaches the compositor when nothing is alive.
        assert!(fake.ctl_calls().is_empty());
    }
}
