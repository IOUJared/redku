//! `redku-hub gpu ...`: read the passthrough capability verdict, switch
//! graphics mode, manage the hardware MUX, enable/disable the
//! passthrough stack, tune live knobs, and drive the passthrough VM
//! manager. gpumode.go and gpumux.go fold in here; the rest of the
//! surface lives in the sibling modules. Mirrors `gpu.go`, `gpumode.go`
//! and `gpumux.go`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

#[path = "gpuapply.rs"]
pub mod gpuapply;
#[path = "gpudomain.rs"]
pub mod gpudomain;
#[path = "gpuhook.rs"]
pub mod gpuhook;
#[path = "gpupreset.rs"]
pub mod gpupreset;
#[path = "gputune.rs"]
pub mod gputune;
#[path = "gpuvm.rs"]
pub mod gpuvm;
#[path = "hwcaps.rs"]
pub mod hwcaps;

use hwcaps::{detect_capability, Capability};

/// Compact JSON plus a trailing newline: the page's stdout channel
/// (Go's printJSON). The HTML escapes Go's json.Marshal applies are
/// reproduced so the bytes match.
pub fn print_json<T: Serialize>(out: &mut dyn Write, v: &T) -> Result<(), String> {
    let body = serde_json::to_string(v).map_err(|e| e.to_string())?;
    let mut escaped = String::with_capacity(body.len());
    for ch in body.chars() {
        match ch {
            '&' => escaped.push_str("\\u0026"),
            '<' => escaped.push_str("\\u003c"),
            '>' => escaped.push_str("\\u003e"),
            _ => escaped.push(ch),
        }
    }
    out.write_all(escaped.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|e| e.to_string())
}

/// Go's %q quoting for the simple ASCII labels error messages carry.
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Go's *exec.ExitError text: "exit status N" for a coded exit.
pub fn go_exit_text(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => status.to_string().replace("exit status: ", ""),
    }
}

/// REDKU_GPU_BIN override shared by the detector and the mode layer.
pub fn gpu_bin() -> String {
    match std::env::var("REDKU_GPU_BIN") {
        Ok(b) if !b.is_empty() => b,
        _ => "redku-gpu".to_string(),
    }
}

pub fn run_gpu(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu needs a subcommand: caps|mode|mux|apply|tune|hook|vm".to_string());
    }
    match args[0].as_str() {
        "caps" => {
            let report = detect_capability()?;
            print_json(out, &report)
        }
        "mode" => run_gpu_mode(&args[1..], out),
        "mux" => run_gpu_mux(&args[1..], out),
        "apply" => gpuapply::run_gpu_apply(&args[1..], out),
        "tune" => gputune::run_gpu_tune(&args[1..], out),
        "hook" => gpuhook::run_gpu_hook(&args[1..], out),
        "vm" => gpuvm::run_gpu_vm(&args[1..], out),
        other => Err(format!("unknown gpu subcommand: {other}")),
    }
}

// ── gpumode: read + set which GPU Redku renders on ──────────────────────────
// Hybrid (no pin), Performance (pin the dGPU), Passthrough (pin the iGPU
// alone so the dGPU is free for a VM). The gpu.lua write goes to
// `redku-gpu mode`, the single owner of AQ_DRM_DEVICES.

#[derive(Debug, Clone, Default, Serialize)]
pub struct GpuModeReport {
    pub mode: String,
    pub performance_available: bool,
    pub performance_reason: String,
    pub performance_route: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GpuPolicyReport {
    #[serde(default)]
    pub performance_available: Option<bool>,
    #[serde(default)]
    pub performance_reason: String,
    #[serde(default)]
    pub performance_route: String,
}

pub fn gpu_policy_status_output() -> Result<Vec<u8>, String> {
    let output = Command::new(gpu_bin())
        .arg("status")
        .arg("--json")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(go_exit_text(&output.status))
    }
}

/// The performance gate from `redku-gpu status --json`; any failure
/// falls back to the compatible "available" default (an older
/// redku-gpu predates the gate fields).
pub fn gpu_performance_policy() -> GpuModeReport {
    let open = GpuModeReport {
        performance_available: true,
        ..Default::default()
    };
    let Ok(out) = gpu_policy_status_output() else {
        return open;
    };
    policy_from_status(&out).unwrap_or(open)
}

fn policy_from_status(out: &[u8]) -> Option<GpuModeReport> {
    let report: GpuPolicyReport = serde_json::from_slice(out).ok()?;
    let available = report.performance_available?;
    Some(GpuModeReport {
        mode: String::new(),
        performance_available: available,
        performance_reason: report.performance_reason,
        performance_route: report.performance_route,
    })
}

pub fn run_gpu_mode(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu mode needs get|set".to_string());
    }
    match args[0].as_str() {
        "get" => {
            let mut report = gpu_performance_policy();
            report.mode = current_gpu_mode();
            print_json(out, &report)
        }
        "set" => {
            if args.len() < 2 {
                return Err("gpu mode set needs hybrid|performance|passthrough".to_string());
            }
            set_gpu_mode(&args[1], out)
        }
        _ => Err("gpu mode needs get|set".to_string()),
    }
}

pub fn set_gpu_mode(mode: &str, out: &mut dyn Write) -> Result<(), String> {
    match mode {
        "hybrid" | "performance" | "passthrough" => {}
        _ => return Err("mode must be hybrid|performance|passthrough".to_string()),
    }
    let report = detect_capability().unwrap_or_default();
    if mode == "passthrough" && would_strand_display(&report) {
        return Err("passthrough needs the discrete GPU free, but it is driving your screen right now. Switch the laptop to Hybrid GPU mode in the BIOS/firmware setup (often labelled GPU Mode, MUX, or Hybrid/Optimus) and reboot first, so the built-in GPU drives the display".to_string());
    }
    let output = Command::new(gpu_bin())
        .arg("mode")
        .arg(mode)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("redku-gpu mode {mode}: {e}: "))?;
    if !output.status.success() {
        let mut combined = output.stdout.clone();
        combined.extend_from_slice(&output.stderr);
        return Err(format!(
            "redku-gpu mode {mode}: {}: {}",
            go_exit_text(&output.status),
            String::from_utf8_lossy(&combined).trim()
        ));
    }
    print_json(
        out,
        &serde_json::json!({"mode": mode, "cost": gpu_mode_cost(mode, &report)}),
    )
}

/// Would pinning the iGPU alone (passthrough mode) leave the desktop
/// without a screen? True when the dGPU drives the display and the
/// iGPU does not; the MUX has to flip to hybrid (reboot) first.
pub fn would_strand_display(c: &Capability) -> bool {
    let Some(pass) = &c.passthrough else {
        return false;
    };
    if !pass.drives_display {
        return false;
    }
    match &c.host {
        Some(h) => !h.drives_display,
        None => true,
    }
}

pub fn current_gpu_mode() -> String {
    let value = read_aq_value(&gpu_lua_path());
    if value.is_empty() {
        return "hybrid".to_string();
    }
    let report = match detect_capability() {
        Ok(r) => r,
        Err(_) => return "hybrid".to_string(),
    };
    let dgpu = report
        .passthrough
        .as_ref()
        .map(|g| g.slot.clone())
        .unwrap_or_default();
    let igpu = report
        .host
        .as_ref()
        .map(|g| g.slot.clone())
        .unwrap_or_default();
    classify_mode(&value, &dgpu, &igpu).to_string()
}

/// A written AQ_DRM_DEVICES value -> a mode, given the dGPU and iGPU
/// PCI slots. Segments are colon-separated device names, primary first.
pub fn classify_mode(value: &str, dgpu_slot: &str, igpu_slot: &str) -> &'static str {
    if value.trim().is_empty() {
        return "hybrid";
    }
    let segs: Vec<&str> = value.split(':').collect();
    let primary = segs[0];
    if !dgpu_slot.is_empty() && primary.contains(&slot_token(dgpu_slot)) {
        return "performance";
    }
    if !igpu_slot.is_empty() && segs.len() == 1 && primary.contains(&slot_token(igpu_slot)) {
        return "passthrough";
    }
    "hybrid"
}

/// What entering a mode costs the user right now: any pin change takes
/// effect on the next login; passthrough on a MUX laptop needs a reboot.
pub fn gpu_mode_cost(mode: &str, report: &Capability) -> &'static str {
    if mode == "passthrough" && report.strategy == "mux-reboot" {
        return "reboot";
    }
    "relogin"
}

/// Renders a PCI slot the way the udev symlink does:
/// 0000:01:00.0 -> 0000-01-00-0.
pub fn slot_token(slot: &str) -> String {
    slot.replace([':', '.'], "-")
}

/// Reads the AQ_DRM_DEVICES value out of a Hyprland gpu.lua (Go's
/// regex `AQ_DRM_DEVICES",\s*"([^"]*)"`, done by hand).
pub fn read_aq_value(path: &Path) -> String {
    let body = match std::fs::read_to_string(path) {
        Ok(b) => b,
        Err(_) => return String::new(),
    };
    let needle = "AQ_DRM_DEVICES\",";
    let Some(start) = body.find(needle) else {
        return String::new();
    };
    let rest = &body[start + needle.len()..];
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace());
    let Some(rest) = rest.strip_prefix('"') else {
        return String::new();
    };
    match rest.find('"') {
        Some(end) => rest[..end].to_string(),
        None => String::new(),
    }
}

pub fn gpu_lua_path() -> PathBuf {
    if let Ok(p) = std::env::var("REDKU_GPU_CONF") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::paths::config_home().join("hypr").join("gpu.lua")
}

// ── gpumux: the Machine page's display-routing surface ──────────────────────
// The hardware MUX decides which GPU the built-in panel is wired to.
// `redku-gpu-mux` owns the knob; this layer reshapes its JSON and
// forwards an explicit switch (the helper escalates internally).

/// Mirrors `redku-gpu-mux status --json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MuxState {
    pub capable: bool,
    pub mode: String,
    pub panel_on_dgpu: bool,
    pub dgpu_watts: f64,
    pub reboot_pending: bool,
}

pub fn run_gpu_mux(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu mux needs get|set".to_string());
    }
    match args[0].as_str() {
        "get" => {
            let st = read_mux_state()?;
            print_json(out, &st)
        }
        "set" => {
            if args.len() < 2 || (args[1] != "hybrid" && args[1] != "discrete") {
                return Err("gpu mux set needs hybrid|discrete".to_string());
            }
            let target = args[1].clone();
            let mut st = read_mux_state()?;
            if !st.capable {
                return Err("this machine has no display-routing switch; its screen is wired to one GPU by design".to_string());
            }
            if st.mode == target && !st.reboot_pending {
                return print_json(out, &st);
            }
            let output = Command::new("redku-gpu-mux")
                .arg("set")
                .arg(&target)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("redku-gpu-mux set {target}: {e}: "))?;
            if !output.status.success() {
                let mut combined = output.stdout.clone();
                combined.extend_from_slice(&output.stderr);
                return Err(format!(
                    "redku-gpu-mux set {target}: {}: {}",
                    go_exit_text(&output.status),
                    String::from_utf8_lossy(&combined).trim()
                ));
            }
            st.reboot_pending = true;
            st.mode = target;
            print_json(out, &st)
        }
        _ => Err("gpu mux needs get|set".to_string()),
    }
}

/// Asks the owning tool. `status --json` answers the whole picture in
/// one call; if it cannot run at all, the cheap `get` still says
/// whether a knob exists. No knob is a normal state, not a failure.
pub fn read_mux_state() -> Result<MuxState, String> {
    if hwcaps::look_path_path("redku-gpu-mux").is_none() {
        return Ok(MuxState::default());
    }
    if let Ok(full) = Command::new("redku-gpu-mux")
        .arg("status")
        .arg("--json")
        .stdin(Stdio::null())
        .output()
    {
        if full.status.success() {
            if let Ok(s) = serde_json::from_slice::<MuxState>(&full.stdout) {
                return Ok(s);
            }
        }
    }
    let (mode, failed) = match Command::new("redku-gpu-mux")
        .arg("get")
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) => (
            String::from_utf8_lossy(&o.stdout).trim().to_string(),
            !o.status.success(),
        ),
        Err(_) => (String::new(), true),
    };
    if (failed && mode.is_empty()) || mode == "unknown" {
        return Ok(MuxState::default());
    }
    Ok(MuxState {
        capable: true,
        mode,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::hwcaps::Gpu;
    use crate::test_support::TempDir;

    fn gpu(slot: &str, drives: bool) -> Gpu {
        Gpu {
            slot: slot.to_string(),
            model: String::new(),
            driver: String::new(),
            class: String::new(),
            vram_mb: 0,
            iommu_group: -1,
            drives_display: drives,
            group_isolated: false,
            functions: None,
        }
    }

    #[test]
    fn classify_mode_cases() {
        const DGPU: &str = "0000:01:00.0";
        const IGPU: &str = "0000:65:00.0";
        let cases = [
            ("empty is hybrid", "", "hybrid"),
            (
                "dgpu primary is performance",
                "/dev/dri/redku-gpu-0000-01-00-0:/dev/dri/redku-gpu-0000-65-00-0",
                "performance",
            ),
            (
                "igpu solo is passthrough",
                "/dev/dri/redku-gpu-0000-65-00-0",
                "passthrough",
            ),
            (
                "igpu primary but not solo is hybrid",
                "/dev/dri/redku-gpu-0000-65-00-0:/dev/dri/redku-gpu-0000-01-00-0",
                "hybrid",
            ),
            (
                "cardN form is unclassified (hybrid)",
                "/dev/dri/card1:/dev/dri/card0",
                "hybrid",
            ),
        ];
        for (name, value, want) in cases {
            assert_eq!(classify_mode(value, DGPU, IGPU), want, "{name}");
        }
    }

    #[test]
    fn slot_token_cases() {
        assert_eq!(slot_token("0000:01:00.0"), "0000-01-00-0");
    }

    #[test]
    fn performance_policy_from_status() {
        let gated = policy_from_status(
            br#"{"performance_available":false,"performance_reason":"Switch the laptop's graphics MUX to discrete first.","performance_route":""}"#,
        )
        .expect("gated policy");
        assert!(!gated.performance_available);
        assert_eq!(
            gated.performance_reason,
            "Switch the laptop's graphics MUX to discrete first."
        );
        assert_eq!(gated.performance_route, "");

        let external = policy_from_status(
            br#"{"performance_available":true,"performance_reason":"","performance_route":"external"}"#,
        )
        .expect("external policy");
        assert!(external.performance_available);
        assert_eq!(external.performance_route, "external");

        // Failed status (older redku-gpu): compatible available default
        // comes from gpu_performance_policy's fallback, pinned here by
        // the None result the wrapper substitutes.
        assert!(policy_from_status(b"not json").is_none());
    }

    #[test]
    fn mode_cost_cases() {
        let mux = Capability {
            strategy: "mux-reboot".to_string(),
            ..Default::default()
        };
        let live = Capability {
            strategy: "live-bind".to_string(),
            ..Default::default()
        };
        assert_eq!(gpu_mode_cost("passthrough", &mux), "reboot");
        assert_eq!(gpu_mode_cost("passthrough", &live), "relogin");
        assert_eq!(gpu_mode_cost("performance", &mux), "relogin");
    }

    #[test]
    fn read_aq_value_cases() {
        let dir = TempDir::new("gpumode-aq");
        let p = dir.path().join("gpu.lua");
        std::fs::write(
            &p,
            "-- managed\nhl.env(\"AQ_DRM_DEVICES\", \"/dev/dri/redku-gpu-0000-01-00-0\")\nhl.config({})\n",
        )
        .unwrap();
        assert_eq!(read_aq_value(&p), "/dev/dri/redku-gpu-0000-01-00-0");
        assert_eq!(read_aq_value(&dir.path().join("missing.lua")), "");
    }

    #[test]
    fn would_strand_display_cases() {
        let dgpu_drives = Capability {
            passthrough: Some(gpu("0000:01:00.0", true)),
            host: Some(gpu("0000:65:00.0", false)),
            ..Default::default()
        };
        assert!(would_strand_display(&dgpu_drives));
        let dgpu_free = Capability {
            passthrough: Some(gpu("0000:01:00.0", false)),
            host: Some(gpu("0000:65:00.0", true)),
            ..Default::default()
        };
        assert!(!would_strand_display(&dgpu_free));
        let both_drive = Capability {
            passthrough: Some(gpu("0000:01:00.0", true)),
            host: Some(gpu("0000:65:00.0", true)),
            ..Default::default()
        };
        assert!(!would_strand_display(&both_drive));
    }
}
