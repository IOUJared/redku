//! Named bundles of tuning knobs for the Hub GPU page. Mirrors
//! `gpupreset.go`.
//!
//! Built-ins are symbolic (min/max/low/high/quiet/...) and resolve
//! against whatever the current machine actually exposes, so they are
//! hardware-generic and silently skip a knob a box lacks. Custom
//! presets store concrete values the user saved. A preset applies as
//! one privileged batch: `preset apply` escalates once and writes
//! every knob in a single root process.

use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::gpuapply::{escalate_self, get_euid};
use super::gputune::{apply_knob, build_tunables, detect_tune, fmt_f64, in_list, Tunable};
use super::{go_quote, print_json};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetEntry {
    pub gpu: String, // "" means every GPU that has the knob; "platform" for ACPI
    pub id: String,
    pub value: String, // symbolic (built-in) or concrete (custom)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub builtin: bool,
    pub entries: Vec<PresetEntry>,
}

/// The three shipped intents. Order matters: perf_level before sclk_od,
/// so the overdrive edit (which forces manual mode) is the last word
/// on an OD-capable card while perf_level still applies without OD.
pub fn builtin_presets() -> Vec<Preset> {
    let entry = |gpu: &str, id: &str, value: &str| PresetEntry {
        gpu: gpu.to_string(),
        id: id.to_string(),
        value: value.to_string(),
    };
    vec![
        Preset {
            name: "Quiet".to_string(),
            builtin: true,
            entries: vec![
                entry("platform", "thermal", "quiet"),
                entry("", "perf_level", "low"),
            ],
        },
        Preset {
            name: "Balanced".to_string(),
            builtin: true,
            entries: vec![
                entry("platform", "thermal", "balanced"),
                entry("", "perf_level", "auto"),
            ],
        },
        Preset {
            name: "Performance".to_string(),
            builtin: true,
            entries: vec![
                entry("platform", "thermal", "performance"),
                entry("", "perf_level", "high"),
                entry("", "power_limit", "max"),
                entry("", "sclk_od", "max"),
            ],
        },
    ]
}

pub fn run_gpu_preset(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu tune preset needs list|apply|save|delete".to_string());
    }
    match args[0].as_str() {
        "list" => print_json(out, &all_presets()),
        "apply" => {
            if args.len() < 2 {
                return Err("preset apply needs a name".to_string());
            }
            preset_apply(&args[1], out)
        }
        "save" => {
            if args.len() < 2 {
                return Err("preset save needs a name".to_string());
            }
            preset_save(&args[1], out)
        }
        "delete" => {
            if args.len() < 2 {
                return Err("preset delete needs a name".to_string());
            }
            preset_delete(&args[1], out)
        }
        _ => Err("gpu tune preset needs list|apply|save|delete".to_string()),
    }
}

pub fn all_presets() -> Vec<Preset> {
    let mut out = builtin_presets();
    out.extend(load_custom_presets());
    out
}

pub fn find_preset(name: &str) -> Option<Preset> {
    all_presets().into_iter().find(|p| p.name == name)
}

/// Turns a preset's (possibly symbolic) entries into concrete, clamped
/// {gpu,id,value} jobs against the machine's live knobs. Anything a
/// knob cannot satisfy is skipped, never guessed.
pub fn resolve_jobs(p: &Preset, tunables: &[Tunable]) -> Vec<PresetEntry> {
    let mut jobs: Vec<PresetEntry> = Vec::new();
    for e in &p.entries {
        for t in tunables {
            if t.id != e.id {
                continue;
            }
            if !e.gpu.is_empty() && t.gpu != e.gpu {
                continue;
            }
            let v = resolve_preset_value(t, &e.value);
            if v.is_empty() {
                continue;
            }
            jobs.push(PresetEntry {
                gpu: t.gpu.clone(),
                id: t.id.clone(),
                value: v,
            });
        }
    }
    jobs
}

/// Maps a symbolic or concrete value onto one knob, or "" (skip) when
/// it does not apply to this knob's kind.
pub fn resolve_preset_value(t: &Tunable, sym: &str) -> String {
    match t.kind.as_str() {
        "segment" | "toggle" => {
            if in_list(&t.options, sym) {
                return sym.to_string();
            }
            if t.kind == "toggle" && (sym == "on" || sym == "off") {
                return sym.to_string();
            }
            String::new()
        }
        "slider" => match sym {
            "min" => fmt_f64(t.min),
            "max" => fmt_f64(t.max),
            _ => {
                if sym.trim().parse::<f64>().is_ok() {
                    sym.to_string() // a concrete number from a custom preset
                } else {
                    String::new()
                }
            }
        },
        _ => String::new(),
    }
}

pub fn preset_apply(name: &str, out: &mut dyn Write) -> Result<(), String> {
    let Some(p) = find_preset(name) else {
        return Err(format!("no preset {}", go_quote(name)));
    };
    let in_ = detect_tune();
    let jobs = resolve_jobs(&p, &build_tunables(&in_));
    if jobs.is_empty() {
        return Err(format!(
            "preset {} touches nothing this hardware exposes",
            go_quote(name)
        ));
    }
    if get_euid() != 0 {
        return escalate_self(&["gpu", "tune", "preset", "apply", name]);
    }
    for j in &jobs {
        apply_knob(&in_, &j.gpu, &j.id, &j.value)
            .map_err(|e| format!("preset {}: {} {}: {}", go_quote(name), j.gpu, j.id, e))?;
    }
    print_json(out, &serde_json::json!({"applied": name, "jobs": jobs}))
}

/// Snapshots the current live knob values into a named custom preset.
/// No privilege needed: it only reads knobs and writes user config.
pub fn preset_save(name: &str, out: &mut dyn Write) -> Result<(), String> {
    if is_builtin(name) {
        return Err(format!(
            "{} is a built-in preset name; pick another",
            go_quote(name)
        ));
    }
    let tunables = build_tunables(&detect_tune());
    let entries: Vec<PresetEntry> = tunables
        .iter()
        .map(|t| PresetEntry {
            gpu: t.gpu.clone(),
            id: t.id.clone(),
            value: current_value(t),
        })
        .collect();
    let mut customs = load_custom_presets();
    let mut replaced = false;
    for c in customs.iter_mut() {
        if c.name == name {
            c.entries = entries.clone();
            replaced = true;
        }
    }
    if !replaced {
        customs.push(Preset {
            name: name.to_string(),
            builtin: false,
            entries,
        });
    }
    save_custom_presets(&customs)?;
    print_json(out, &serde_json::json!({"saved": name}))
}

pub fn preset_delete(name: &str, out: &mut dyn Write) -> Result<(), String> {
    let customs = load_custom_presets();
    let kept: Vec<Preset> = customs.into_iter().filter(|p| p.name != name).collect();
    save_custom_presets(&kept)?;
    print_json(out, &serde_json::json!({"deleted": name}))
}

pub fn current_value(t: &Tunable) -> String {
    if t.kind == "slider" {
        fmt_f64(t.current)
    } else {
        t.value.clone()
    }
}

pub fn is_builtin(name: &str) -> bool {
    builtin_presets().iter().any(|p| p.name == name)
}

// ── storage: ~/.config/redku/gpu-presets.json ───────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PresetFile {
    presets: Vec<Preset>,
}

pub fn presets_path() -> PathBuf {
    crate::paths::config_home()
        .join("redku")
        .join("gpu-presets.json")
}

pub fn load_custom_presets() -> Vec<Preset> {
    let body = match std::fs::read_to_string(presets_path()) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let mut file: PresetFile = match serde_json::from_str(&body) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    for p in file.presets.iter_mut() {
        p.builtin = false;
    }
    file.presets
}

pub fn save_custom_presets(ps: &[Preset]) -> Result<(), String> {
    let p = presets_path();
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_string_pretty(&PresetFile {
        presets: ps.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    std::fs::write(&p, body).map_err(|e| e.to_string())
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

    fn find_builtin(name: &str) -> Option<Preset> {
        builtin_presets().into_iter().find(|p| p.name == name)
    }

    #[test]
    fn resolve_preset_value_cases() {
        let seg = Tunable {
            kind: "segment".to_string(),
            options: vec!["auto".to_string(), "low".to_string(), "high".to_string()],
            ..Default::default()
        };
        assert_eq!(resolve_preset_value(&seg, "low"), "low");
        assert_eq!(resolve_preset_value(&seg, "turbo"), "");
        let sl = Tunable {
            kind: "slider".to_string(),
            min: 5.0,
            max: 125.0,
            ..Default::default()
        };
        assert_eq!(resolve_preset_value(&sl, "max"), "125");
        assert_eq!(resolve_preset_value(&sl, "min"), "5");
        assert_eq!(resolve_preset_value(&sl, "70"), "70");
        assert_eq!(resolve_preset_value(&sl, "quiet"), "");
    }

    /// A built-in preset resolves only against the knobs a machine
    /// has: Performance on an AMD-only box hits perf_level + sclk_od.
    #[test]
    fn resolve_jobs_generic() {
        let perf = find_builtin("Performance").expect("Performance built-in");
        let amd = vec![
            Tunable {
                gpu: "0000:65:00.0".to_string(),
                id: "perf_level".to_string(),
                kind: "segment".to_string(),
                options: vec!["auto".to_string(), "low".to_string(), "high".to_string()],
                ..Default::default()
            },
            Tunable {
                gpu: "0000:65:00.0".to_string(),
                id: "sclk_od".to_string(),
                kind: "slider".to_string(),
                min: 800.0,
                max: 2799.0,
                ..Default::default()
            },
        ];
        let jobs = resolve_jobs(&perf, &amd);
        assert_eq!(jobs.len(), 2, "want 2 jobs (perf_level, sclk_od): {jobs:?}");
        // perf_level must resolve before sclk_od so manual-mode sticks.
        assert_eq!(jobs[0].id, "perf_level");
        assert_eq!(jobs[1].id, "sclk_od");
        assert_eq!(jobs[1].value, "2799");
        // A machine with no matching knobs yields nothing, never a guess.
        let none = resolve_jobs(
            &perf,
            &[Tunable {
                gpu: "x".to_string(),
                id: "gt_freq".to_string(),
                kind: "slider".to_string(),
                min: 300.0,
                max: 1900.0,
                ..Default::default()
            }],
        );
        assert!(none.is_empty(), "no matching knob should yield 0 jobs");
    }

    #[test]
    fn preset_save_list_delete() {
        let _guard = env_lock();
        let dir = TempDir::new("gpupreset-store");
        let _env = EnvVar::set("XDG_CONFIG_HOME", dir.path().to_str().unwrap());
        // no file yet: only the three built-ins
        assert_eq!(all_presets().len(), 3);
        save_custom_presets(&[Preset {
            name: "My OC".to_string(),
            builtin: false,
            entries: vec![PresetEntry {
                gpu: "0000:65:00.0".to_string(),
                id: "sclk_od".to_string(),
                value: "2700".to_string(),
            }],
        }])
        .unwrap();
        let all = all_presets();
        assert_eq!(all.len(), 4);
        assert_eq!(all[3].name, "My OC");
        assert!(!all[3].builtin);
        assert!(!is_builtin("My OC"));
        // delete leaves only built-ins
        let customs = load_custom_presets();
        let kept: Vec<Preset> = customs.into_iter().filter(|p| p.name != "My OC").collect();
        save_custom_presets(&kept).unwrap();
        assert_eq!(all_presets().len(), 3);
    }
}
