//! `redku-hub cpu ...`: the Machine page's CPU power-profile and
//! battery surface. Mirrors `cputune.go`.
//!
//! The host power seam owns every redku-power call, and this backend
//! reshapes its capability report into the []Tunable the page renders
//! (the same Tunable shape as the GPU tunables). Profile switches go
//! through the shell daemon, never straight at ppd: the daemon is the
//! single owner of the user's pick.

use std::io::Write;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::daemonclient::daemon_call;
use crate::gpu::gpuapply::tty_run;
use crate::gpu::gputune::Tunable;
use crate::gpu::{go_exit_text, go_quote, print_json};

const HOST_BIN: &str = "redku-host";

/// Mirrors `redku-power capabilities --json`. Battery/aspm/idle are
/// Option so an absent key drops its Tunable rather than rendering an
/// empty row.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CpuCaps {
    #[serde(rename = "activeProfile", default)]
    pub active_profile: String,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub cpu: CpuKnobCaps,
    #[serde(default)]
    pub battery: Option<BatteryCaps>,
    #[serde(default)]
    pub aspm: Option<SegmentCap>,
    #[serde(default)]
    pub idle: Option<IdleCaps>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CpuKnobCaps {
    #[serde(default)]
    pub governor: Option<SegmentCap>,
    #[serde(default)]
    pub epp: Option<SegmentCap>,
    #[serde(rename = "maxFreqPct", default)]
    pub max_freq_pct: Option<SliderCap>,
    #[serde(rename = "platformProfile", default)]
    pub platform_profile: Option<SegmentCap>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SegmentCap {
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub current: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SliderCap {
    #[serde(default)]
    pub min: f64,
    #[serde(default)]
    pub max: f64,
    #[serde(default)]
    pub current: f64,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BatteryCaps {
    #[serde(rename = "chargeLimit", default)]
    pub charge_limit: Option<SliderCap>,
}

/// The merged idle policy (defaults overlaid with power.json). Seconds
/// are the stored unit; the page shows minutes.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct IdleCaps {
    #[serde(default)]
    pub enabled: bool,
    #[serde(rename = "onDesktops", default)]
    pub on_desktops: bool,
    #[serde(default)]
    pub battery: IdleStages,
    #[serde(default)]
    pub ac: IdleStages,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct IdleStages {
    #[serde(rename = "dimSec", default)]
    pub dim_sec: i32,
    #[serde(rename = "lockSec", default)]
    pub lock_sec: i32,
    #[serde(rename = "screenOffSec", default)]
    pub screen_off_sec: i32,
    #[serde(rename = "suspendSec", default)]
    pub suspend_sec: i32,
}

/// One profile's stored definition from `redku-power profile get`. A
/// missing key means "unset": the reshape falls back to the live value.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProfileDef {
    #[serde(default)]
    pub governor: String,
    #[serde(default)]
    pub epp: String,
    #[serde(rename = "maxFreqPct", default)]
    pub max_freq_pct: Option<i32>,
    #[serde(rename = "platformProfile", default)]
    pub platform_profile: String,
}

#[derive(Debug, Serialize)]
struct CpuActiveReport {
    #[serde(rename = "activeProfile")]
    active_profile: String,
    profiles: Vec<String>,
}

pub fn run_cpu(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("cpu needs caps|active|switch|set".to_string());
    }
    match args[0].as_str() {
        "caps" => {
            let profile = args.get(1).map(|s| s.as_str()).unwrap_or("");
            cpu_caps_report(profile, out)
        }
        "active" => cpu_active_report(out),
        "switch" => {
            if args.len() < 2 {
                return Err("cpu switch needs <profile>".to_string());
            }
            cpu_switch(&args[1])
        }
        "set" => {
            if args.len() < 4 {
                return Err("cpu set needs <scope> <id> <value>".to_string());
            }
            cpu_set(&args[1], &args[2], &args[3])
        }
        _ => Err("cpu needs caps|active|switch|set".to_string()),
    }
}

/// Changes the LIVE power profile through the shell daemon (the
/// single owner of the user's pick), not straight at ppd.
pub fn cpu_switch(profile: &str) -> Result<(), String> {
    daemon_call(
        "powerprofiles.setProfile",
        Some(&serde_json::json!({"profile": profile})),
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn cpu_caps_report(profile: &str, out: &mut dyn Write) -> Result<(), String> {
    let caps = read_capabilities()?;
    let profile = if profile.is_empty() {
        caps.active_profile.clone()
    } else {
        profile.to_string()
    };
    print_json(out, &cpu_tunables(&caps, &read_profile_def(&profile)))
}

/// The live profile name and the list to edit; caps stays a bare
/// []Tunable, which has no room for these.
pub fn cpu_active_report(out: &mut dyn Write) -> Result<(), String> {
    let caps = read_capabilities()?;
    print_json(
        out,
        &CpuActiveReport {
            active_profile: caps.active_profile,
            profiles: caps.profiles,
        },
    )
}

pub fn read_capabilities() -> Result<CpuCaps, String> {
    let output = Command::new(HOST_BIN)
        .arg("power")
        .arg("capabilities")
        .arg("--json")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("redku-host power capabilities: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "redku-host power capabilities: {}",
            go_exit_text(&output.status)
        ));
    }
    serde_json::from_slice::<CpuCaps>(&output.stdout)
        .map_err(|e| format!("parse capabilities: {e}"))
}

/// The stored definition, or an empty def when the profile has none
/// yet: an undefined profile is not an error.
pub fn read_profile_def(profile: &str) -> ProfileDef {
    if profile.is_empty() {
        return ProfileDef::default();
    }
    let output = match Command::new(HOST_BIN)
        .arg("power")
        .arg("profile")
        .arg("get")
        .arg(profile)
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return ProfileDef::default(),
    };
    serde_json::from_slice::<ProfileDef>(&output.stdout).unwrap_or_default()
}

/// The pure reshape: capabilities plus one profile's definition into
/// the knob list the page renders. Stored definition wins over the
/// live current; an absent capability key omits its knob entirely.
pub fn cpu_tunables(caps: &CpuCaps, def: &ProfileDef) -> Vec<Tunable> {
    const CPU_DESC: &str = "Persists · re-applies on profile switch";
    const BAT_DESC: &str = "Persists · re-applies at login";
    let mut out: Vec<Tunable> = Vec::new();

    if let Some(c) = &caps.cpu.governor {
        out.push(Tunable {
            gpu: "cpu".to_string(),
            id: "governor".to_string(),
            label: "Governor".to_string(),
            kind: "segment".to_string(),
            options: c.options.clone(),
            value: first_non_empty(&def.governor, &c.current),
            risk: "safe".to_string(),
            src: "scaling_governor".to_string(),
            desc: CPU_DESC.to_string(),
            ..Default::default()
        });
    }
    if let Some(c) = &caps.cpu.epp {
        out.push(Tunable {
            gpu: "cpu".to_string(),
            id: "epp".to_string(),
            label: "Energy preference".to_string(),
            kind: "segment".to_string(),
            options: c.options.clone(),
            value: first_non_empty(&def.epp, &c.current),
            risk: "safe".to_string(),
            src: "energy_performance_preference".to_string(),
            desc: CPU_DESC.to_string(),
            ..Default::default()
        });
    }
    if let Some(c) = &caps.cpu.max_freq_pct {
        let cur = def.max_freq_pct.map(|v| v as f64).unwrap_or(c.current);
        out.push(Tunable {
            gpu: "cpu".to_string(),
            id: "maxFreqPct".to_string(),
            label: "Max frequency".to_string(),
            kind: "slider".to_string(),
            unit: "%".to_string(),
            min: c.min,
            max: c.max,
            current: cur,
            risk: "safe".to_string(),
            src: "scaling_max_freq".to_string(),
            desc: CPU_DESC.to_string(),
            ..Default::default()
        });
    }
    if let Some(c) = &caps.cpu.platform_profile {
        out.push(Tunable {
            gpu: "cpu".to_string(),
            id: "platformProfile".to_string(),
            label: "Thermal profile".to_string(),
            kind: "segment".to_string(),
            options: c.options.clone(),
            value: first_non_empty(&def.platform_profile, &c.current),
            risk: "safe".to_string(),
            src: "platform_profile".to_string(),
            desc: CPU_DESC.to_string(),
            ..Default::default()
        });
    }
    if let Some(cl) = caps.battery.as_ref().and_then(|b| b.charge_limit.as_ref()) {
        let mut tunable = Tunable {
            gpu: "battery".to_string(),
            id: "chargeLimit".to_string(),
            label: "Charge limit".to_string(),
            kind: "slider".to_string(),
            unit: "%".to_string(),
            min: cl.min,
            max: cl.max,
            current: cl.current,
            risk: "safe".to_string(),
            src: "battery charge threshold".to_string(),
            desc: BAT_DESC.to_string(),
            ..Default::default()
        };
        if !cl.options.is_empty() {
            tunable.kind = "segment".to_string();
            tunable.options = cl.options.clone();
            tunable.value = format!("{}", cl.current as i32);
        }
        out.push(tunable);
    }
    if let Some(c) = &caps.aspm {
        out.push(Tunable {
            gpu: "battery".to_string(),
            id: "aspm".to_string(),
            label: "PCIe ASPM".to_string(),
            kind: "segment".to_string(),
            options: c.options.clone(),
            value: c.current.clone(),
            risk: "safe".to_string(),
            src: "pcie_aspm/parameters/policy".to_string(),
            desc: BAT_DESC.to_string(),
            ..Default::default()
        });
    }
    if let Some(idle) = &caps.idle {
        out.extend([
            Tunable {
                gpu: "idle".to_string(),
                id: "enabled".to_string(),
                label: "Idle timeouts".to_string(),
                kind: "toggle".to_string(),
                value: on_off(idle.enabled),
                risk: "safe".to_string(),
                src: "power.json idle.enabled".to_string(),
                desc: "Dim, lock, blank and suspend the machine when it sits idle".to_string(),
                ..Default::default()
            },
            Tunable {
                gpu: "idle".to_string(),
                id: "onDesktops".to_string(),
                label: "Also on desktops".to_string(),
                kind: "toggle".to_string(),
                value: on_off(idle.on_desktops),
                risk: "safe".to_string(),
                src: "power.json idle.onDesktops".to_string(),
                desc: "Run these timeouts on this desktop too, not only on laptops".to_string(),
                ..Default::default()
            },
            idle_stepper("battery.dimSec", "Dim", idle.battery.dim_sec, 60),
            idle_stepper("battery.lockSec", "Lock", idle.battery.lock_sec, 120),
            idle_stepper(
                "battery.screenOffSec",
                "Screen off",
                idle.battery.screen_off_sec,
                120,
            ),
            idle_stepper(
                "battery.suspendSec",
                "Suspend",
                idle.battery.suspend_sec,
                240,
            ),
            idle_stepper("ac.dimSec", "Dim", idle.ac.dim_sec, 60),
            idle_stepper("ac.lockSec", "Lock", idle.ac.lock_sec, 120),
            idle_stepper("ac.screenOffSec", "Screen off", idle.ac.screen_off_sec, 120),
            idle_stepper("ac.suspendSec", "Suspend", idle.ac.suspend_sec, 240),
        ]);
    }
    out
}

pub fn cpu_set(scope: &str, id: &str, value: &str) -> Result<(), String> {
    match scope {
        "battery" => match id {
            "chargeLimit" => tty_run(HOST_BIN, &["power", "charge-limit", "set", value]),
            "aspm" => tty_run(HOST_BIN, &["power", "aspm", "set", value]),
            _ => Err(format!("unknown battery knob: {id}")),
        },
        "idle" => idle_set(id, value),
        _ => tty_run(HOST_BIN, &["power", "profile", "set", scope, id, value]),
    }
}

pub fn on_off(b: bool) -> String {
    if b {
        "on".to_string()
    } else {
        "off".to_string()
    }
}

/// One idle timeout as a minute stepper. Seconds are the stored unit,
/// so the current value is rounded to whole minutes; 0 stays 0 (off).
pub fn idle_stepper(id: &str, label: &str, sec: i32, max_min: i32) -> Tunable {
    Tunable {
        gpu: "idle".to_string(),
        id: id.to_string(),
        label: label.to_string(),
        kind: "stepper".to_string(),
        unit: "min".to_string(),
        min: 0.0,
        max: max_min as f64,
        step_by: 1.0,
        current: (sec as f64 / 60.0).round(),
        risk: "safe".to_string(),
        src: format!("power.json idle.{id}"),
        desc: "0 disables this stage".to_string(),
        ..Default::default()
    }
}

/// Maps a page value to what power.json stores: a toggle becomes
/// true/false, and a minute stepper is multiplied back into seconds.
pub fn idle_stored_value(id: &str, value: &str) -> Result<String, String> {
    match id {
        "enabled" | "onDesktops" => {
            if value == "on" || value == "true" {
                Ok("true".to_string())
            } else {
                Ok("false".to_string())
            }
        }
        _ => {
            // a {battery,ac}.<stage>Sec path, in minutes from the page
            let mins = value.parse::<i32>().map_err(|_| {
                format!(
                    "idle {id} needs a whole minute value: strconv.Atoi: parsing {}: invalid syntax",
                    go_quote(value)
                )
            })?;
            let mins = if mins < 0 { 0 } else { mins };
            Ok(format!("{}", mins * 60))
        }
    }
}

/// Persists one idle key through the host power seam and re-renders
/// hypridle so the change takes effect this session.
pub fn idle_set(id: &str, value: &str) -> Result<(), String> {
    let stored = idle_stored_value(id, value)?;
    tty_run(HOST_BIN, &["power", "idle", "set", id, &stored])?;
    let status = Command::new("redku-idle")
        .arg("apply")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(go_exit_text(&status))
    }
}

/// First non-empty value: a stored policy falls back to what the
/// hardware currently reports.
pub fn first_non_empty(a: &str, b: &str) -> String {
    if !a.is_empty() {
        a.to_string()
    } else {
        b.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const FULL_CAPS: &str = r#"{
  "activeProfile": "power-saver",
  "profiles": ["power-saver","balanced","performance"],
  "cpu": {
    "governor":        {"options":["performance","powersave"],"current":"powersave"},
    "epp":             {"options":["default","performance","balance_performance","balance_power","power"],"current":"power"},
    "maxFreqPct":      {"min":20,"max":100,"current":76},
    "platformProfile": {"options":["quiet","balanced","performance"],"current":"quiet"}
  },
  "battery": {"chargeLimit":{"min":50,"max":100,"current":80}},
  "aspm":    {"options":["default","performance","powersave","powersupersave"],"current":"default"}
}"#;

    const NO_PLATFORM_CAPS: &str = r#"{
  "activeProfile": "balanced",
  "profiles": ["power-saver","balanced","performance"],
  "cpu": {
    "governor":   {"options":["performance","powersave"],"current":"powersave"},
    "epp":        {"options":["default","power"],"current":"power"},
    "maxFreqPct": {"min":20,"max":100,"current":100}
  },
  "battery": {"chargeLimit":{"min":50,"max":100,"current":80}},
  "aspm":    {"options":["default","powersave"],"current":"default"}
}"#;

    const NO_BATTERY_CAPS: &str = r#"{
  "activeProfile": "performance",
  "cpu": {
    "governor":   {"options":["performance","powersave"],"current":"performance"},
    "epp":        {"options":["performance","power"],"current":"performance"},
    "maxFreqPct": {"min":20,"max":100,"current":100}
  },
  "aspm": {"options":["default","powersave"],"current":"default"}
}"#;

    const NO_ASPM_CAPS: &str = r#"{
  "activeProfile": "balanced",
  "cpu": {
    "governor":   {"options":["performance","powersave"],"current":"powersave"},
    "epp":        {"options":["default","power"],"current":"power"},
    "maxFreqPct": {"min":20,"max":100,"current":85}
  },
  "battery": {"chargeLimit":{"min":50,"max":100,"current":60}}
}"#;

    const FIXED_CHARGE_CAPS: &str = r#"{
  "cpu": {},
  "battery": {"chargeLimit":{"min":50,"max":100,"current":80,"options":["80","100"]}}
}"#;

    const IDLE_CAPS_JSON: &str = r#"{
  "profiles": ["power-saver","balanced","performance"],
  "cpu": {},
  "idle": {
    "enabled": true,
    "onDesktops": false,
    "battery": {"dimSec": 120, "lockSec": 300, "screenOffSec": 330, "suspendSec": 900},
    "ac": {"dimSec": 300, "lockSec": 600, "screenOffSec": 660, "suspendSec": 1800}
  }
}"#;

    fn must_caps(text: &str) -> CpuCaps {
        serde_json::from_str(text).expect("caps fixture parses")
    }

    fn by_id(ts: &[Tunable]) -> HashMap<String, Tunable> {
        ts.iter().map(|t| (t.id.clone(), t.clone())).collect()
    }

    #[test]
    fn tunables_shape() {
        let cases: [(&str, &str, &[&str]); 4] = [
            (
                "full",
                FULL_CAPS,
                &[
                    "governor",
                    "epp",
                    "maxFreqPct",
                    "platformProfile",
                    "chargeLimit",
                    "aspm",
                ],
            ),
            (
                "noPlatform",
                NO_PLATFORM_CAPS,
                &["governor", "epp", "maxFreqPct", "chargeLimit", "aspm"],
            ),
            (
                "noBattery",
                NO_BATTERY_CAPS,
                &["governor", "epp", "maxFreqPct", "aspm"],
            ),
            (
                "noAspm",
                NO_ASPM_CAPS,
                &["governor", "epp", "maxFreqPct", "chargeLimit"],
            ),
        ];
        for (_, caps_json, want_ids) in cases {
            let got = cpu_tunables(&must_caps(caps_json), &ProfileDef::default());
            assert_eq!(got.len(), want_ids.len(), "tunables: {got:?}");
            for (i, id) in want_ids.iter().enumerate() {
                assert_eq!(&got[i].id, id, "tunable {i}");
            }
        }
    }

    #[test]
    fn tunables_kinds_units_slots() {
        let m = by_id(&cpu_tunables(&must_caps(FULL_CAPS), &ProfileDef::default()));
        // (gpu, kind, unit)
        let want: [(&str, &str, &str, &str); 6] = [
            ("governor", "cpu", "segment", ""),
            ("epp", "cpu", "segment", ""),
            ("maxFreqPct", "cpu", "slider", "%"),
            ("platformProfile", "cpu", "segment", ""),
            ("chargeLimit", "battery", "slider", "%"),
            ("aspm", "battery", "segment", ""),
        ];
        for (id, gpu, kind, unit) in want {
            let tu = m.get(id).unwrap_or_else(|| panic!("missing tunable {id}"));
            assert_eq!(
                (tu.gpu.as_str(), tu.kind.as_str(), tu.unit.as_str()),
                (gpu, kind, unit),
                "{id}"
            );
            assert_eq!(tu.risk, "safe", "{id}");
            assert!(!tu.desc.is_empty() && !tu.src.is_empty(), "{id}");
        }
        let gov = &m["governor"].options;
        assert_eq!(gov.len(), 2);
        assert_eq!(gov[0], "performance");
        assert_eq!(gov[1], "powersave");
        assert_eq!(m["aspm"].options.len(), 4);
        assert_eq!(m["aspm"].options[0], "default");
        let s = &m["maxFreqPct"];
        assert_eq!((s.min, s.max), (20.0, 100.0));
        let s = &m["chargeLimit"];
        assert_eq!((s.min, s.max), (50.0, 100.0));
    }

    #[test]
    fn fixed_charge_limit_uses_available_choices() {
        let m = by_id(&cpu_tunables(
            &must_caps(FIXED_CHARGE_CAPS),
            &ProfileDef::default(),
        ));
        let tunable = &m["chargeLimit"];
        assert_eq!(tunable.kind, "segment");
        assert_eq!(tunable.value, "80");
        assert_eq!(tunable.options, vec!["80".to_string(), "100".to_string()]);
    }

    #[test]
    fn stored_value_overrides_live() {
        let def = ProfileDef {
            governor: "performance".to_string(),
            max_freq_pct: Some(60),
            ..Default::default()
        };
        let m = by_id(&cpu_tunables(&must_caps(FULL_CAPS), &def));
        assert_eq!(m["governor"].value, "performance");
        assert_eq!(m["maxFreqPct"].current, 60.0);
        // epp and platformProfile were not in the definition: live values.
        assert_eq!(m["epp"].value, "power");
        assert_eq!(m["platformProfile"].value, "quiet");
    }

    #[test]
    fn battery_knobs_ignore_profile_def() {
        // A profile definition must never change the global battery knobs.
        let def = ProfileDef {
            governor: "performance".to_string(),
            max_freq_pct: Some(55),
            ..Default::default()
        };
        let m = by_id(&cpu_tunables(&must_caps(FULL_CAPS), &def));
        assert_eq!(m["chargeLimit"].current, 80.0);
        assert_eq!(m["aspm"].value, "default");
    }

    #[test]
    fn tunables_idle() {
        let m = by_id(&cpu_tunables(
            &must_caps(IDLE_CAPS_JSON),
            &ProfileDef::default(),
        ));
        let en = &m["enabled"];
        assert_eq!(
            (en.gpu.as_str(), en.kind.as_str(), en.value.as_str()),
            ("idle", "toggle", "on")
        );
        let od = &m["onDesktops"];
        assert_eq!((od.kind.as_str(), od.value.as_str()), ("toggle", "off"));
        // Stored seconds render as whole minutes; 330s (5.5m) rounds up to 6.
        for (id, cur, max) in [
            ("battery.dimSec", 2.0, 60.0),
            ("battery.screenOffSec", 6.0, 120.0),
            ("battery.suspendSec", 15.0, 240.0),
            ("ac.lockSec", 10.0, 120.0),
        ] {
            let tu = m.get(id).unwrap_or_else(|| panic!("{id} missing"));
            assert_eq!(
                (
                    tu.gpu.as_str(),
                    tu.kind.as_str(),
                    tu.unit.as_str(),
                    tu.step_by,
                    tu.min
                ),
                ("idle", "stepper", "min", 1.0, 0.0),
                "{id}"
            );
            assert_eq!((tu.current, tu.max), (cur, max), "{id}");
        }
    }

    #[test]
    fn idle_stored_value_cases() {
        let cases: [(&str, &str, &str, bool); 7] = [
            ("enabled", "on", "true", false),
            ("enabled", "off", "false", false),
            ("onDesktops", "on", "true", false),
            ("battery.dimSec", "5", "300", false), // minutes -> seconds
            ("ac.suspendSec", "0", "0", false),    // 0 stays 0 (stage off)
            ("battery.lockSec", "-3", "0", false), // clamped to 0
            ("battery.dimSec", "notanumber", "", true),
        ];
        for (id, input, want, want_err) in cases {
            let got = idle_stored_value(id, input);
            if want_err {
                assert!(
                    got.is_err(),
                    "idle_stored_value({id:?},{input:?}) = {got:?}"
                );
                continue;
            }
            assert_eq!(
                got,
                Ok(want.to_string()),
                "idle_stored_value({id:?},{input:?})"
            );
        }
    }
}
