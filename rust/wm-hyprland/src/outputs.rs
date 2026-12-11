//! The display write half: renders the neutral output layout into the
//! spec `redku-monitor` applies (the one place the DPI ladder, scale
//! snapping and modeline forcing live). Mirrors
//! `ryoku/wm/hyprland/outputs.go`.

use std::io::Write;

use redku_wm_protocol as proto;
use serde::Serialize;

use crate::config_store::hypr_config_dir;

/// One entry of the layout `redku-monitor apply` reads.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MonitorSpec {
    pub output: String,
    pub mode: String,
    pub position: String,
    pub scale: f64,
    pub transform: i64,
    pub vrr: i64,
    pub mirror: String,
    pub cm: String,
    pub sdrbrightness: f64,
    pub disabled: bool,
}

pub fn run_outputs(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(path) = args.first() else {
        return Err("outputs: missing layout path".to_string());
    };
    let raw = std::fs::read(path).map_err(|err| err.to_string())?;
    let layout: Vec<proto::OutputLayout> =
        serde_json::from_slice(&raw).map_err(|err| format!("outputs: {err}"))?;
    let body = serde_json::to_string(&layout_to_specs(&layout)).map_err(|err| err.to_string())?;
    run_monitor(&["apply", &body])?;
    let report = proto::ApplyReport {
        provider: proto::PROVIDER_HYPRLAND.to_string(),
        written: vec![hypr_config_dir()
            .join("monitors.lua")
            .to_string_lossy()
            .into_owned()],
        unhonored: Vec::new(),
        reload_needed: false,
    };
    let text = serde_json::to_string_pretty(&report).map_err(|err| err.to_string())?;
    out.write_all(text.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

/// Maps the neutral layout onto monitor specs: empty mode becomes
/// preferred, zero scale becomes 1, bool VRR becomes 0/1. Disabled
/// outputs keep their complete layout for the hotplug guard.
pub fn layout_to_specs(layout: &[proto::OutputLayout]) -> Vec<MonitorSpec> {
    layout
        .iter()
        .filter(|output| !output.name.is_empty())
        .map(|output| MonitorSpec {
            output: output.name.clone(),
            mode: mode_or_preferred(&output.mode),
            position: format!("{}x{}", output.x, output.y),
            scale: scale_or_one(output.scale),
            transform: output.transform,
            vrr: i64::from(output.vrr),
            mirror: output.mirror.clone(),
            cm: output.color_mode.clone(),
            sdrbrightness: sdr_or_one(output.sdr_brightness),
            disabled: !output.enabled,
        })
        .collect()
}

fn mode_or_preferred(mode: &str) -> String {
    if mode.is_empty() {
        "preferred".to_string()
    } else {
        mode.to_string()
    }
}

fn scale_or_one(scale: f64) -> f64 {
    if scale <= 0.0 {
        1.0
    } else {
        scale
    }
}

fn sdr_or_one(value: f64) -> f64 {
    if value == 0.0 {
        1.0
    } else {
        value
    }
}

/// Drives `redku-monitor`, discarding its stdout so its progress line
/// never mixes with the JSON report the seam prints.
pub fn run_monitor(args: &[&str]) -> Result<(), String> {
    let output = std::process::Command::new("redku-monitor")
        .args(args)
        .stdout(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("redku-monitor apply: {err}"))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    let message = message.trim();
    if message.is_empty() {
        Err(format!("redku-monitor apply: {}", output.status))
    } else {
        Err(format!("redku-monitor apply: {}: {message}", output.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(name: &str) -> proto::OutputLayout {
        proto::OutputLayout {
            name: name.to_string(),
            enabled: true,
            ..proto::OutputLayout::default()
        }
    }

    #[test]
    fn layout_to_specs_mapping() {
        let mut full = layout("DP-1");
        full.mode = "2560x1440@120".into();
        full.scale = 1.25;
        full.x = 2560;
        full.y = 0;
        full.transform = 1;
        full.vrr = true;
        full.mirror = "DP-2".into();
        full.color_mode = "hdr".into();
        full.sdr_brightness = 0.9;
        let auto = layout("eDP-1");
        let mut disabled = layout("HDMI-A-1");
        disabled.enabled = false;
        disabled.mode = "1920x1080@60".into();
        disabled.scale = 2.0;
        disabled.x = 100;
        disabled.y = 200;
        disabled.transform = 3;
        let specs = layout_to_specs(&[layout(""), full, auto, disabled]);
        assert_eq!(specs.len(), 3, "nameless entries dropped");
        let first = &specs[0];
        assert_eq!(first.output, "DP-1");
        assert_eq!(first.mode, "2560x1440@120");
        assert_eq!(first.position, "2560x0");
        assert_eq!(first.scale, 1.25);
        assert_eq!(first.vrr, 1);
        assert_eq!(first.mirror, "DP-2");
        assert_eq!(first.cm, "hdr");
        assert_eq!(first.sdrbrightness, 0.9);
        assert!(!first.disabled);
        let auto = &specs[1];
        assert_eq!(auto.mode, "preferred");
        assert_eq!(auto.scale, 1.0);
        assert_eq!(auto.vrr, 0);
        assert_eq!(auto.sdrbrightness, 1.0);
    }

    #[test]
    fn layout_to_specs_keeps_disabled_panel_layout() {
        let mut disabled = layout("HDMI-A-1");
        disabled.enabled = false;
        disabled.mode = "1920x1080@60".into();
        disabled.scale = 2.0;
        disabled.x = 100;
        disabled.y = 200;
        disabled.transform = 3;
        let specs = layout_to_specs(&[disabled]);
        assert!(specs[0].disabled);
        assert_eq!(specs[0].mode, "1920x1080@60");
        assert_eq!(specs[0].position, "100x200");
        assert_eq!(specs[0].scale, 2.0);
        assert_eq!(specs[0].transform, 3);
    }
}
