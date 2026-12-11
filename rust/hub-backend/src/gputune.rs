//! `redku-hub gpu tune ...`: the per-session GPU tuning surface.
//! Mirrors `gputune.go`.
//!
//! Everything here is runtime state (sysfs / nvidia-smi): it applies
//! live and is gone on the next reboot, which is the whole safety
//! model. `build_tunables` is a pure function of gathered inputs;
//! `detect_tune` does the live probing. A knob appears only if the
//! machine actually exposes it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use super::gpuapply::{escalate_self, get_euid, run_best_effort};
use super::hwcaps::{file_exists, gpu_records_from_tool, pretty_model, sysfs_root};
use super::print_json;

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

/// One knob the page can render. kind picks the control: slider
/// (min/max/current + unit), stepper (min/max/current/stepBy), segment
/// (options + value) or toggle. Shared shape with the CPU tunables.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Tunable {
    pub gpu: String, // pci slot, or "platform"
    pub id: String,  // power_limit | perf_level | ...
    pub label: String,
    pub kind: String, // slider | stepper | segment | toggle
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub min: f64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub max: f64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub current: f64,
    #[serde(rename = "stepBy", skip_serializing_if = "is_zero_f64")]
    pub step_by: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub value: String, // segment/toggle current
    pub risk: String, // safe | advanced
    pub src: String,  // source tag (sysfs path or cmd)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub desc: String, // persistence note the page renders
}

/// The pp_od_clk_voltage sclk overdrive window and its current top.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OdRange {
    pub min_mhz: i32, // OD_RANGE SCLK bounds
    pub max_mhz: i32,
    pub cur_min: i32, // OD_SCLK level 0 / 1
    pub cur_max: i32,
}

/// The amdgpu hwmon power cap, microwatts as sysfs reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AmdCap {
    pub cur_uw: i32,
    pub max_uw: i32,
    pub def_uw: i32,
}

/// What nvidia-smi reports for one NVIDIA GPU.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NvInfo {
    pub power_supported: bool,
    pub power_min_w: f64,
    pub power_max_w: f64,
    pub power_cur_w: f64,
    pub power_def_w: f64,
    pub persistence: bool,
    pub clock_max_gr: i32,
    pub clock_cur_gr: i32,
}

/// One GPU as the tuner sees it: identity from `redku-gpu detect` plus
/// whatever knobs its driver exposes (nil/zero when absent). model/class
/// are recorded for parity with the Go probe; the builder keys off the
/// driver and the probed knob fields.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)]
pub struct GpuProbe {
    pub slot: String,
    pub card: String,
    pub driver: String,
    pub model: String,
    pub class: String,
    pub amd_perf_level: String, // "" if absent
    pub amd_cap: Option<AmdCap>,
    pub amd_od: Option<OdRange>,
    pub amd_fan: bool,      // pwm1_enable present
    pub intel_min_mhz: i32, // 0 if not Intel/absent
    pub intel_max_mhz: i32,
    pub intel_rp0: i32,
    pub nv: Option<Box<NvInfo>>,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // fields read only for presence, as in Go's tuneReset
pub struct PlatformProfile {
    pub choices: Vec<String>,
    pub current: String,
}

#[derive(Debug, Clone, Default)]
pub struct TuneInputs {
    pub gpus: Vec<GpuProbe>,
    pub platform: Option<PlatformProfile>,
}

pub fn run_gpu_tune(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu tune needs caps|get|set|reset".to_string());
    }
    match args[0].as_str() {
        "caps" | "get" => print_json(out, &build_tunables(&detect_tune())),
        "set" => {
            if args.len() < 4 {
                return Err("gpu tune set needs <gpu> <id> <value>".to_string());
            }
            tune_set(&args[1], &args[2], &args[3], out)
        }
        "reset" => {
            let gpu = args.get(1).cloned().unwrap_or_default();
            tune_reset(&gpu, out)
        }
        "preset" => super::gpupreset::run_gpu_preset(&args[1..], out),
        _ => Err("gpu tune needs caps|get|set|reset|preset".to_string()),
    }
}

// ── the pure builder: gathered inputs -> the knob list ──────────────────────

pub fn build_tunables(in_: &TuneInputs) -> Vec<Tunable> {
    let mut out: Vec<Tunable> = Vec::new();
    for g in &in_.gpus {
        if g.nv.is_some() {
            out.extend(nvidia_tunables(g));
        }
        if g.driver == "amdgpu" {
            out.extend(amd_tunables(g));
        }
        if g.driver == "i915" || g.driver == "xe" {
            out.extend(intel_tunables(g));
        }
    }
    // The ACPI platform profile is deliberately NOT offered here. ppd
    // rewrites it on every profile change, so a live session knob
    // silently loses; it belongs to a CPU power-profile definition.
    // desc was hardcoded in GpuPage.qml; carry it in the payload so the
    // page renders these rows unchanged while CPU rows state their own
    // persistence.
    for t in &mut out {
        if t.risk == "advanced" {
            t.desc = "Advanced · per session, can misbehave".to_string();
        } else {
            t.desc = "Applies now, resets on reboot".to_string();
        }
    }
    out
}

fn nvidia_tunables(g: &GpuProbe) -> Vec<Tunable> {
    let mut out: Vec<Tunable> = Vec::new();
    let nv = g.nv.as_ref().expect("nvidia probe");
    if nv.power_supported && nv.power_max_w > nv.power_min_w {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "power_limit".to_string(),
            label: "Power limit".to_string(),
            kind: "slider".to_string(),
            unit: "W".to_string(),
            min: nv.power_min_w,
            max: nv.power_max_w,
            current: nv.power_cur_w,
            risk: "safe".to_string(),
            src: "nvidia-smi -pl".to_string(),
            ..Default::default()
        });
    }
    out.push(Tunable {
        gpu: g.slot.clone(),
        id: "persistence".to_string(),
        label: "Persistence mode".to_string(),
        kind: "toggle".to_string(),
        value: bool_str(nv.persistence),
        risk: "safe".to_string(),
        src: "nvidia-smi -pm".to_string(),
        ..Default::default()
    });
    if nv.clock_max_gr > 0 {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "clock_lock".to_string(),
            label: "Max core clock".to_string(),
            kind: "slider".to_string(),
            unit: "MHz".to_string(),
            min: 300.0,
            max: nv.clock_max_gr as f64,
            current: nv.clock_cur_gr as f64,
            risk: "advanced".to_string(),
            src: "nvidia-smi -lgc".to_string(),
            ..Default::default()
        });
    }
    out
}

fn amd_tunables(g: &GpuProbe) -> Vec<Tunable> {
    let mut out: Vec<Tunable> = Vec::new();
    if !g.amd_perf_level.is_empty() {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "perf_level".to_string(),
            label: "Performance level".to_string(),
            kind: "segment".to_string(),
            options: vec!["auto".to_string(), "low".to_string(), "high".to_string()],
            value: normalize_perf(&g.amd_perf_level),
            risk: "safe".to_string(),
            src: "power_dpm_force_performance_level".to_string(),
            ..Default::default()
        });
    }
    if let Some(cap) = g.amd_cap.filter(|c| c.max_uw > 0) {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "power_cap".to_string(),
            label: "Power cap".to_string(),
            kind: "slider".to_string(),
            unit: "W".to_string(),
            min: 1.0,
            max: cap.max_uw as f64 / 1e6,
            current: cap.cur_uw as f64 / 1e6,
            risk: "safe".to_string(),
            src: "hwmon/power1_cap".to_string(),
            ..Default::default()
        });
    }
    if let Some(od) = g.amd_od.filter(|o| o.max_mhz > o.min_mhz) {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "sclk_od".to_string(),
            label: "Max GPU clock".to_string(),
            kind: "slider".to_string(),
            unit: "MHz".to_string(),
            min: od.min_mhz as f64,
            max: od.max_mhz as f64,
            current: od.cur_max as f64,
            risk: "advanced".to_string(),
            src: "pp_od_clk_voltage".to_string(),
            ..Default::default()
        });
    }
    if g.amd_fan {
        out.push(Tunable {
            gpu: g.slot.clone(),
            id: "fan_pct".to_string(),
            label: "Fan speed".to_string(),
            kind: "slider".to_string(),
            unit: "%".to_string(),
            min: 0.0,
            max: 100.0,
            current: 0.0,
            risk: "advanced".to_string(),
            src: "hwmon/pwm1".to_string(),
            ..Default::default()
        });
    }
    out
}

pub fn intel_tunables(g: &GpuProbe) -> Vec<Tunable> {
    if g.intel_max_mhz <= 0 {
        return Vec::new();
    }
    let mut top = g.intel_rp0;
    if top <= 0 {
        top = g.intel_max_mhz;
    }
    vec![Tunable {
        gpu: g.slot.clone(),
        id: "gt_freq".to_string(),
        label: "Max GPU clock".to_string(),
        kind: "slider".to_string(),
        unit: "MHz".to_string(),
        min: g.intel_min_mhz as f64,
        max: top as f64,
        current: g.intel_max_mhz as f64,
        risk: "advanced".to_string(),
        src: "gt_max_freq_mhz".to_string(),
        ..Default::default()
    }]
}

// ── live probing ────────────────────────────────────────────────────────────

pub fn detect_tune() -> TuneInputs {
    let root = sysfs_root();
    let mut in_ = TuneInputs::default();
    if let Ok(recs) = gpu_records_from_tool() {
        for r in &recs {
            let mut g = GpuProbe {
                slot: r.slot.clone(),
                card: r.card.clone(),
                driver: r.driver.clone(),
                model: pretty_model(&r.model),
                class: r.class.clone(),
                ..Default::default()
            };
            match r.driver.as_str() {
                "amdgpu" => read_amd(&root, &mut g),
                "i915" | "xe" => read_intel(&root, &mut g),
                "nvidia" => g.nv = Some(Box::new(read_nvidia(&r.slot))),
                _ => {}
            }
            in_.gpus.push(g);
        }
    }
    in_.platform = read_platform(&root);
    in_
}

pub fn amd_dev_dir(root: &Path, card: &str) -> PathBuf {
    root.join("sys/class/drm").join(card).join("device")
}

fn read_amd(root: &Path, g: &mut GpuProbe) {
    let dev = amd_dev_dir(root, &g.card);
    g.amd_perf_level = read_trim(&dev.join("power_dpm_force_performance_level"));
    g.amd_od = parse_od(&read_file(&dev.join("pp_od_clk_voltage")));
    // hwmon knobs live one level down under an opaque hwmonN dir.
    let hw = first_hwmon(&dev);
    if !hw.is_empty() {
        let cur = atoi_trim(&read_trim(&Path::new(&hw).join("power1_cap")));
        let max = atoi_trim(&read_trim(&Path::new(&hw).join("power1_cap_max")));
        let def = atoi_trim(&read_trim(&Path::new(&hw).join("power1_cap_default")));
        if max > 0 {
            g.amd_cap = Some(AmdCap {
                cur_uw: cur,
                max_uw: max,
                def_uw: def,
            });
        }
        if file_exists(&Path::new(&hw).join("pwm1_enable")) {
            g.amd_fan = true;
        }
    }
}

fn read_intel(root: &Path, g: &mut GpuProbe) {
    let dev = amd_dev_dir(root, &g.card); // same /sys/class/drm/<card>/device layout
    g.intel_min_mhz = atoi_trim(&read_trim(&dev.join("gt_min_freq_mhz")));
    g.intel_max_mhz = atoi_trim(&read_trim(&dev.join("gt_max_freq_mhz")));
    g.intel_rp0 = atoi_trim(&read_trim(&dev.join("gt_RP0_freq_mhz")));
}

/// Asks nvidia-smi one CSV line for this GPU. Any failure returns a zero
/// NvInfo with power_supported false, so the knob simply does not appear.
pub fn read_nvidia(slot: &str) -> NvInfo {
    let mut nv = NvInfo::default();
    let out = match Command::new("nvidia-smi")
        .arg("-i")
        .arg(slot)
        .arg("--query-gpu=power.management,power.limit,power.min_limit,power.max_limit,power.default_limit,persistence_mode,clocks.current.graphics,clocks.max.graphics")
        .arg("--format=csv,noheader,nounits")
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return nv,
    };
    let text = String::from_utf8_lossy(&out);
    let mut f: Vec<String> = text
        .trim()
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    if f.len() < 8 {
        return nv;
    }
    f.truncate(8);
    nv.power_supported = f[0].eq_ignore_ascii_case("Supported");
    nv.power_cur_w = atof_trim(&f[1]);
    nv.power_min_w = atof_trim(&f[2]);
    nv.power_max_w = atof_trim(&f[3]);
    nv.power_def_w = atof_trim(&f[4]);
    nv.persistence = f[5].eq_ignore_ascii_case("Enabled");
    nv.clock_cur_gr = atoi_trim(&f[6]);
    nv.clock_max_gr = atoi_trim(&f[7]);
    nv
}

pub fn read_platform(root: &Path) -> Option<PlatformProfile> {
    let choices: Vec<String> = read_trim(&root.join("sys/firmware/acpi/platform_profile_choices"))
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    let cur = read_trim(&root.join("sys/firmware/acpi/platform_profile"));
    if choices.is_empty() {
        return None;
    }
    Some(PlatformProfile {
        choices,
        current: cur,
    })
}

// ── apply: set one knob live, escalating to root for the write ──────────────

pub fn tune_set(gpu: &str, id: &str, value: &str, out: &mut dyn Write) -> Result<(), String> {
    let in_ = detect_tune();
    let tunables = build_tunables(&in_);
    let Some(t) = find_tunable(&tunables, gpu, id) else {
        return Err(format!(
            "no tunable {} on {} (this hardware does not expose it)",
            super::go_quote(id),
            gpu
        ));
    };
    let (t_kind, t_options, t_min, t_max) = (t.kind.clone(), t.options.clone(), t.min, t.max);
    // Validate + clamp against the probed envelope before any
    // privileged write.
    let value: String = if t_kind == "segment" {
        if !in_list(&t_options, value) {
            return Err(format!("{} must be one of {}", id, t_options.join("|")));
        }
        value.to_string()
    } else {
        let v: f64 = value
            .trim()
            .parse()
            .map_err(|_| format!("{id} needs a number"))?;
        fmt_f64(clampf(v, t_min, t_max))
    };
    if get_euid() != 0 {
        return escalate_self(&["gpu", "tune", "set", gpu, id, &value]);
    }
    apply_knob(&in_, gpu, id, &value)?;
    print_json(
        out,
        &serde_json::json!({"gpu": gpu, "id": id, "value": value}),
    )
}

pub fn tune_reset(gpu: &str, out: &mut dyn Write) -> Result<(), String> {
    if get_euid() != 0 {
        if gpu.is_empty() {
            return escalate_self(&["gpu", "tune", "reset"]);
        }
        return escalate_self(&["gpu", "tune", "reset", gpu]);
    }
    let in_ = detect_tune();
    for g in &in_.gpus {
        if !gpu.is_empty() && g.slot != gpu {
            continue;
        }
        reset_gpu(g);
    }
    if (gpu.is_empty() || gpu == "platform") && in_.platform.is_some() {
        // no factory default is exported; leave the profile as the
        // firmware set it. A reboot restores it. Nothing to do here
        // beyond the GPUs.
    }
    print_json(out, &serde_json::json!({"reset": or_all(gpu)}))
}

/// Dispatches one validated write. Runs as root (tune_set escalated).
pub fn apply_knob(in_: &TuneInputs, gpu: &str, id: &str, value: &str) -> Result<(), String> {
    if gpu == "platform" {
        return write_sysfs(
            &sysfs_root()
                .join("sys/firmware/acpi/platform_profile")
                .to_string_lossy(),
            value,
        );
    }
    let Some(g) = find_gpu(&in_.gpus, gpu) else {
        return Err(format!("unknown gpu {gpu}"));
    };
    let dev = amd_dev_dir(&sysfs_root(), &g.card);
    let dev_str = dev.to_string_lossy().into_owned();
    match id {
        "power_limit" => run_err("nvidia-smi", &["-i", &g.slot, "-pl", trim_dot(value)]),
        "persistence" => run_err("nvidia-smi", &["-pm", bool_num(value)]),
        "clock_lock" => run_err(
            "nvidia-smi",
            &["-i", &g.slot, "-lgc", &format!("0,{}", trim_dot(value))],
        ),
        "perf_level" => write_sysfs(
            &dev.join("power_dpm_force_performance_level")
                .to_string_lossy(),
            value,
        ),
        "power_cap" => {
            let uw = (atof_trim(value) * 1e6) as i32;
            write_sysfs(
                &format!("{}/power1_cap", first_hwmon(&dev)),
                &uw.to_string(),
            )
        }
        "sclk_od" => amd_set_max_sclk(&dev_str, trim_dot(value)),
        "fan_pct" => amd_set_fan(&dev_str, atoi_trim(trim_dot(value))),
        _ => Err(format!("cannot apply {id}")),
    }
}

pub fn reset_gpu(g: &GpuProbe) {
    let dev = amd_dev_dir(&sysfs_root(), &g.card);
    let dev_str = dev.to_string_lossy().into_owned();
    match g.driver.as_str() {
        "nvidia" => {
            if let Some(nv) = &g.nv {
                if nv.power_def_w > 0.0 {
                    run_best_effort(
                        "nvidia-smi",
                        &["-i", &g.slot, "-pl", &format!("{}", nv.power_def_w as i32)],
                    );
                }
            }
            run_best_effort("nvidia-smi", &["-i", &g.slot, "-rgc"]);
            run_best_effort("nvidia-smi", &["-i", &g.slot, "-rmc"]);
            run_best_effort("nvidia-smi", &["-pm", "0"]);
        }
        "amdgpu" => {
            if g.amd_od.is_some() {
                let _ = write_sysfs(&dev.join("pp_od_clk_voltage").to_string_lossy(), "r");
                let _ = write_sysfs(&dev.join("pp_od_clk_voltage").to_string_lossy(), "c");
            }
            if g.amd_fan {
                let _ = write_sysfs(
                    &format!("{}/pwm1_enable", first_hwmon(&dev)),
                    "2", // 2 = auto
                );
            }
            if let Some(cap) = g.amd_cap.filter(|c| c.def_uw > 0) {
                let _ = write_sysfs(
                    &format!("{}/power1_cap", first_hwmon(&dev)),
                    &cap.def_uw.to_string(),
                );
            }
            let _ = write_sysfs(
                &dev.join("power_dpm_force_performance_level")
                    .to_string_lossy(),
                "auto",
            );
            let _ = dev_str;
        }
        _ => {}
    }
}

/// Raises the sclk overdrive ceiling: OD needs manual mode, then a
/// "s 1 <mhz>" edit committed with "c" (kernel pp_od_clk_voltage protocol).
pub fn amd_set_max_sclk(dev: &str, mhz: &str) -> Result<(), String> {
    write_sysfs(
        &format!("{dev}/power_dpm_force_performance_level"),
        "manual",
    )?;
    write_sysfs(&format!("{dev}/pp_od_clk_voltage"), &format!("s 1 {mhz}"))?;
    write_sysfs(&format!("{dev}/pp_od_clk_voltage"), "c")
}

/// Switches pwm1 to manual and writes the 0..255 duty for a 0..100 pct.
pub fn amd_set_fan(dev: &str, pct: i32) -> Result<(), String> {
    let hw = first_hwmon(Path::new(dev));
    if hw.is_empty() {
        return Err("no hwmon fan on this GPU".to_string());
    }
    write_sysfs(&format!("{hw}/pwm1_enable"), "1")?; // 1 = manual
    let duty = clamp_int(pct * 255 / 100, 0, 255);
    write_sysfs(&format!("{hw}/pwm1"), &duty.to_string())
}

// ── small helpers ───────────────────────────────────────────────────────────

pub fn parse_od(s: &str) -> Option<OdRange> {
    if s.is_empty() {
        return None;
    }
    let mut od = OdRange::default();
    let mut seen = false;
    let mut section = "";
    for raw in s.split('\n') {
        let line = raw.trim();
        if line.starts_with("OD_SCLK") {
            section = "sclk";
        } else if line.starts_with("OD_RANGE") {
            section = "range";
        } else if section == "sclk" && line.starts_with("0:") {
            od.cur_min = mhz_of(line);
        } else if section == "sclk" && line.starts_with("1:") {
            od.cur_max = mhz_of(line);
        } else if section == "range" && line.starts_with("SCLK:") {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() >= 3 {
                od.min_mhz = mhz_word(f[1]);
                od.max_mhz = mhz_word(f[2]);
                seen = true;
            }
        }
    }
    if !seen {
        return None;
    }
    Some(od)
}

/// Pulls the MHz figure from "1:  2799Mhz" style lines.
pub fn mhz_of(line: &str) -> i32 {
    let f: Vec<&str> = line.split_whitespace().collect();
    if f.len() < 2 {
        return 0;
    }
    mhz_word(f[1])
}

pub fn mhz_word(w: &str) -> i32 {
    let mut w = w.trim();
    if let Some(stripped) = w.strip_suffix("Mhz") {
        w = stripped;
    }
    if let Some(stripped) = w.strip_suffix("MHz") {
        w = stripped;
    }
    if let Some(stripped) = w.strip_suffix("mhz") {
        w = stripped;
    }
    // Go TrimFunc over non-digits at both ends, then Atoi (0 on error).
    let bytes = w.as_bytes();
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && !bytes[start].is_ascii_digit() {
        start += 1;
    }
    while end > start && !bytes[end - 1].is_ascii_digit() {
        end -= 1;
    }
    w[start..end].parse::<i32>().unwrap_or(0)
}

pub fn first_hwmon(dev: &Path) -> String {
    let dir = dev.join("hwmon");
    let mut names: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("hwmon") {
                names.push(name);
            }
        }
    }
    names.sort();
    match names.first() {
        Some(name) => dir.join(name).to_string_lossy().into_owned(),
        None => String::new(),
    }
}

pub fn write_sysfs(path: &str, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| format!("write {path}: {e}"))
}

/// Runs a command capturing combined output; on failure the error is
/// `{name}: {exit}: {combined}` like Go's runErr.
pub fn run_err(name: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new(name)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{name}: {e}: "))?;
    if output.status.success() {
        return Ok(());
    }
    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    let text = String::from_utf8_lossy(&combined);
    Err(format!(
        "{name}: {}: {}",
        super::go_exit_text(&output.status),
        text.trim()
    ))
}

pub fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

pub fn read_trim(path: &Path) -> String {
    read_file(path).trim().to_string()
}

pub fn atoi_trim(s: &str) -> i32 {
    s.trim().parse::<i32>().unwrap_or(0)
}

pub fn atof_trim(s: &str) -> f64 {
    s.trim().parse::<f64>().unwrap_or(0.0)
}

pub fn clampf(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        return lo;
    }
    if v > hi {
        return hi;
    }
    v
}

pub fn clamp_int(v: i32, lo: i32, hi: i32) -> i32 {
    if v < lo {
        return lo;
    }
    if v > hi {
        return hi;
    }
    v
}

pub fn normalize_perf(s: &str) -> String {
    match s.trim() {
        "auto" | "low" | "high" => s.trim().to_string(),
        // manual/profile_* collapse to auto for the segment
        _ => "auto".to_string(),
    }
}

pub fn bool_str(b: bool) -> String {
    if b {
        "on".to_string()
    } else {
        "off".to_string()
    }
}

pub fn bool_num(v: &str) -> &'static str {
    if v == "on" || v == "1" || v == "true" {
        "1"
    } else {
        "0"
    }
}

/// Drops a trailing ".0" so "70.0" writes as "70" to tools that want
/// ints. Mirrors Go: everything from the first '.' is cut.
pub fn trim_dot(v: &str) -> &str {
    match v.find('.') {
        Some(i) => &v[..i],
        None => v,
    }
}

/// Go strconv.FormatFloat(f, 'f', -1, 64): shortest decimal, no exponent.
pub fn fmt_f64(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    format!("{v}")
}

pub fn find_tunable<'a>(ts: &'a [Tunable], gpu: &str, id: &str) -> Option<&'a Tunable> {
    ts.iter().find(|t| t.gpu == gpu && t.id == id)
}

pub fn find_gpu<'a>(gs: &'a [GpuProbe], slot: &str) -> Option<&'a GpuProbe> {
    gs.iter().find(|g| g.slot == slot)
}

pub fn in_list(ss: &[String], s: &str) -> bool {
    ss.iter().any(|x| x == s)
}

pub fn or_all(s: &str) -> String {
    if s.is_empty() {
        "all".to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{env_lock, TempDir};

    struct EnvVar {
        name: &'static str,
        old: Option<String>,
    }

    impl EnvVar {
        fn set(name: &'static str, value: &str) -> EnvVar {
            let old = std::env::var(name).ok();
            std::env::set_var(name, value);
            EnvVar { name, old }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match &self.old {
                Some(v) => std::env::set_var(self.name, v),
                None => std::env::remove_var(self.name),
            }
        }
    }

    fn ids(ts: &[Tunable], gpu: &str) -> Vec<String> {
        ts.iter()
            .filter(|t| t.gpu == gpu)
            .map(|t| t.id.clone())
            .collect()
    }

    fn has<'a>(ts: &'a [Tunable], gpu: &str, id: &str) -> Option<&'a Tunable> {
        find_tunable(ts, gpu, id)
    }

    #[test]
    fn build_tunables_nvidia() {
        let in_ = TuneInputs {
            gpus: vec![GpuProbe {
                slot: "0000:01:00.0".to_string(),
                driver: "nvidia".to_string(),
                nv: Some(Box::new(NvInfo {
                    power_supported: true,
                    power_min_w: 5.0,
                    power_max_w: 125.0,
                    power_cur_w: 80.0,
                    persistence: false,
                    clock_max_gr: 3105,
                    clock_cur_gr: 675,
                    ..Default::default()
                })),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ts = build_tunables(&in_);
        let pl = has(&ts, "0000:01:00.0", "power_limit").expect("power_limit");
        assert_eq!(pl.max, 125.0);
        assert_eq!(pl.kind, "slider");
        assert!(has(&ts, "0000:01:00.0", "persistence").is_some());
        let cl = has(&ts, "0000:01:00.0", "clock_lock").expect("clock_lock");
        assert_eq!(cl.risk, "advanced");
        // Shared JSON shape: gpu/id/label/kind/min/max/current/risk/src.
        let value: serde_json::Value = serde_json::to_value(pl).unwrap();
        for key in [
            "gpu", "id", "label", "kind", "unit", "min", "max", "current", "risk", "src", "desc",
        ] {
            assert!(
                value.get(key).is_some(),
                "missing tunable key {key} in {value}"
            );
        }
    }

    #[test]
    fn build_tunables_nvidia_no_power() {
        let in_ = TuneInputs {
            gpus: vec![GpuProbe {
                slot: "0000:01:00.0".to_string(),
                driver: "nvidia".to_string(),
                nv: Some(Box::new(NvInfo::default())),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ts = build_tunables(&in_);
        assert!(has(&ts, "0000:01:00.0", "power_limit").is_none());
        assert!(has(&ts, "0000:01:00.0", "clock_lock").is_none());
    }

    #[test]
    fn build_tunables_amd() {
        let in_ = TuneInputs {
            gpus: vec![GpuProbe {
                slot: "0000:65:00.0".to_string(),
                driver: "amdgpu".to_string(),
                amd_perf_level: "auto".to_string(),
                amd_od: Some(OdRange {
                    min_mhz: 800,
                    max_mhz: 2799,
                    cur_min: 800,
                    cur_max: 2799,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ts = build_tunables(&in_);
        let pl = has(&ts, "0000:65:00.0", "perf_level").expect("perf_level");
        assert_eq!(pl.kind, "segment");
        let od = has(&ts, "0000:65:00.0", "sclk_od").expect("sclk_od");
        assert_eq!(
            (od.min, od.max, od.risk.as_str()),
            (800.0, 2799.0, "advanced")
        );
        // No power1_cap and no pwm1 on this APU: neither knob may appear.
        assert!(has(&ts, "0000:65:00.0", "power_cap").is_none());
        assert!(has(&ts, "0000:65:00.0", "fan_pct").is_none());
    }

    /// The ACPI platform profile must NOT appear among the GPU session
    /// knobs; ppd rewrites that file, so it belongs to a CPU definition.
    #[test]
    fn build_tunables_platform_not_offered() {
        let in_ = TuneInputs {
            platform: Some(PlatformProfile {
                choices: vec![
                    "quiet".to_string(),
                    "balanced".to_string(),
                    "performance".to_string(),
                ],
                current: "balanced".to_string(),
            }),
            ..Default::default()
        };
        let ts = build_tunables(&in_);
        assert!(has(&ts, "platform", "thermal").is_none());
        assert!(
            ts.is_empty(),
            "a platform profile alone must yield no knobs"
        );
    }

    #[test]
    fn build_tunables_empty() {
        let in_ = TuneInputs {
            gpus: vec![GpuProbe {
                slot: "x".to_string(),
                driver: "nouveau".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let ts = build_tunables(&in_);
        assert!(
            ts.is_empty(),
            "unsupported driver must yield no knobs: {:?}",
            ids(&ts, "x")
        );
    }

    #[test]
    fn parse_od_cases() {
        let s = "OD_SCLK:\n0:        800Mhz\n1:       2799Mhz\nOD_RANGE:\nSCLK:     800Mhz       2799Mhz\n";
        let od = parse_od(s).expect("valid OD_RANGE");
        assert_eq!((od.min_mhz, od.max_mhz, od.cur_max), (800, 2799, 2799));
        assert!(parse_od("").is_none());
        assert!(parse_od("OD_SCLK:\n0: 800Mhz\n").is_none());
    }

    #[test]
    fn clamp_and_validate() {
        assert_eq!(clampf(200.0, 5.0, 125.0), 125.0);
        assert_eq!(clampf(1.0, 5.0, 125.0), 5.0);
        let opts = vec!["auto".to_string(), "low".to_string(), "high".to_string()];
        assert!(in_list(&opts, "low"));
        assert!(!in_list(&opts, "turbo"));
    }

    /// Exercises the real write dispatch against a temp sysfs tree, so
    /// the privileged half is proven without root. The nvidia knobs go
    /// through nvidia-smi and are not covered here.
    #[test]
    fn apply_knob_fake_sysfs() {
        let _guard = env_lock();
        let root = TempDir::new("gputune-sysfs");
        let _env = EnvVar::set("REDKU_SYSFS_ROOT", root.path().to_str().unwrap());
        let dev = root.path().join("sys/class/drm/card0/device");
        let hw = dev.join("hwmon/hwmon3");
        std::fs::create_dir_all(&hw).unwrap();
        root.write(
            "sys/class/drm/card0/device/power_dpm_force_performance_level",
            b"auto",
        );
        root.write(
            "sys/class/drm/card0/device/pp_od_clk_voltage",
            b"OD_SCLK:\n0: 800Mhz\n1: 2799Mhz\nOD_RANGE:\nSCLK: 800Mhz 2799Mhz\n",
        );
        root.write(
            "sys/class/drm/card0/device/hwmon/hwmon3/power1_cap",
            b"15000000",
        );
        root.write("sys/class/drm/card0/device/hwmon/hwmon3/pwm1_enable", b"2");
        root.write("sys/class/drm/card0/device/hwmon/hwmon3/pwm1", b"0");
        root.write("sys/firmware/acpi/platform_profile", b"balanced");

        let in_ = TuneInputs {
            gpus: vec![GpuProbe {
                slot: "0000:65:00.0".to_string(),
                card: "card0".to_string(),
                driver: "amdgpu".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };

        apply_knob(&in_, "0000:65:00.0", "perf_level", "high").unwrap();
        assert_eq!(
            read_trim(&dev.join("power_dpm_force_performance_level")),
            "high"
        );

        // power_cap takes watts and must land as microwatts.
        apply_knob(&in_, "0000:65:00.0", "power_cap", "12").unwrap();
        assert_eq!(read_trim(&hw.join("power1_cap")), "12000000");

        // fan_pct switches to manual (1) and writes the scaled duty.
        apply_knob(&in_, "0000:65:00.0", "fan_pct", "50").unwrap();
        assert_eq!(read_trim(&hw.join("pwm1_enable")), "1");
        assert_eq!(read_trim(&hw.join("pwm1")), "127", "50% of 255");

        // sclk_od ends the commit protocol with "c" left in the file.
        apply_knob(&in_, "0000:65:00.0", "sclk_od", "2600").unwrap();
        assert_eq!(read_trim(&dev.join("pp_od_clk_voltage")), "c");
        assert_eq!(
            read_trim(&dev.join("power_dpm_force_performance_level")),
            "manual"
        );

        // platform thermal writes the profile file directly.
        apply_knob(&in_, "platform", "thermal", "quiet").unwrap();
        assert_eq!(
            read_trim(&root.path().join("sys/firmware/acpi/platform_profile")),
            "quiet"
        );
    }

    #[test]
    fn normalize_perf_cases() {
        for (input, want) in [
            ("auto", "auto"),
            ("low", "low"),
            ("high", "high"),
            ("manual", "auto"),
            ("profile_peak", "auto"),
        ] {
            assert_eq!(normalize_perf(input), want, "normalize_perf({input:?})");
        }
    }
}
