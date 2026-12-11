//! The vfio bind/unbind that libvirt triggers around the VM's life.
//! Mirrors `gpuhook.go`.
//!
//! The bind/unbind is a pure ordered action list (testable) and it
//! hard-refuses if the dGPU is currently driving the display. It is
//! dynamic (no boot-time vfio binding), so the dGPU is a normal host
//! device whenever the VM is off.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use super::hwcaps::{detect_capability, go_join, sysfs_root, Gpu};

/// One privileged step: a sysfs attribute write or a modprobe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SysAction {
    pub kind: String, // "write" | "write-ok" (ignore errors) | "modprobe"
    pub path: String,
    pub value: String,
    pub args: Vec<String>,
}

impl SysAction {
    pub fn action_string(&self) -> String {
        match self.kind.as_str() {
            "modprobe" => {
                let mut joined = String::new();
                for a in &self.args {
                    joined.push_str(a);
                    joined.push(' ');
                }
                format!("modprobe {} {}", self.value, joined)
            }
            _ => format!("echo {} > {}", self.value, self.path),
        }
    }

    pub fn apply(&self, root: &str) -> Result<(), String> {
        match self.kind.as_str() {
            "modprobe" => {
                let mut argv: Vec<&str> = vec![self.value.as_str()];
                argv.extend(self.args.iter().map(|s| s.as_str()));
                let status = Command::new("modprobe")
                    .args(&argv)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|e| e.to_string())?;
                if status.success() {
                    Ok(())
                } else {
                    Err(super::go_exit_text(&status))
                }
            }
            "write" | "write-ok" => {
                let p: std::path::PathBuf = if !root.is_empty() && root != "/" {
                    go_join(root, &self.path)
                } else {
                    Path::new(&self.path).to_path_buf()
                };
                let result = write_action_file(&p, &self.value);
                if self.kind == "write-ok" {
                    // best-effort: unbinding a device with no driver is fine
                    return Ok(());
                }
                result
            }
            _ => Ok(()),
        }
    }
}

fn write_action_file(p: &Path, value: &str) -> Result<(), String> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(0o200);
    let mut file = opts.open(p).map_err(|e| e.to_string())?;
    file.write_all(format!("{value}\n").as_bytes())
        .map_err(|e| e.to_string())
}

pub fn bind_vfio_actions(funcs: &[String]) -> Vec<SysAction> {
    let mut acts = vec![SysAction {
        kind: "modprobe".to_string(),
        value: "vfio-pci".to_string(),
        ..Default::default()
    }];
    for f in funcs {
        let dev = format!("/sys/bus/pci/devices/{f}");
        acts.push(SysAction {
            kind: "write".to_string(),
            path: format!("{dev}/driver_override"),
            value: "vfio-pci".to_string(),
            args: Vec::new(),
        });
        acts.push(SysAction {
            kind: "write-ok".to_string(),
            path: format!("{dev}/driver/unbind"),
            value: f.clone(),
            args: Vec::new(),
        });
        acts.push(SysAction {
            kind: "write".to_string(),
            path: "/sys/bus/pci/drivers_probe".to_string(),
            value: f.clone(),
            args: Vec::new(),
        });
    }
    acts
}

pub fn unbind_vfio_actions(funcs: &[String]) -> Vec<SysAction> {
    let mut acts = Vec::new();
    for f in funcs {
        let dev = format!("/sys/bus/pci/devices/{f}");
        acts.push(SysAction {
            kind: "write-ok".to_string(),
            path: format!("{dev}/driver/unbind"),
            value: f.clone(),
            args: Vec::new(),
        });
        acts.push(SysAction {
            kind: "write".to_string(),
            path: format!("{dev}/driver_override"),
            value: String::new(),
            args: Vec::new(),
        });
        acts.push(SysAction {
            kind: "write".to_string(),
            path: "/sys/bus/pci/drivers_probe".to_string(),
            value: f.clone(),
            args: Vec::new(),
        });
    }
    acts
}

/// The pure decision: what to do for a hook op, refusing to strip the
/// GPU that is driving the screen. Unknown ops yield no actions.
pub fn hook_actions(op: &str, pass: &Gpu) -> Result<Option<Vec<SysAction>>, String> {
    match op {
        "prepare" | "begin" | "start" | "started" => {
            if pass.drives_display {
                return Err(format!(
                    "refusing: dGPU {} currently drives the display",
                    pass.slot
                ));
            }
            let funcs = pass.functions.clone().unwrap_or_default();
            Ok(Some(bind_vfio_actions(&funcs)))
        }
        "release" | "end" | "stopped" => {
            let funcs = pass.functions.clone().unwrap_or_default();
            Ok(Some(unbind_vfio_actions(&funcs)))
        }
        _ => Ok(None),
    }
}

pub fn run_gpu_hook(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu hook needs prepare|release [vmname]".to_string());
    }
    let op = args[0].as_str();
    let name = args.get(1).map(|s| s.as_str()).unwrap_or("");
    // libvirt hooks fire for every domain; act only on Redku-managed
    // VMs (the "redku-" name prefix).
    if !name.is_empty() && !name.starts_with("redku-") {
        return Ok(());
    }
    let report = detect_capability()?;
    let Some(pass) = report.passthrough.as_ref() else {
        return Err("no discrete GPU to pass through".to_string());
    };
    let acts = hook_actions(op, pass)?;
    let dry_run = std::env::var("REDKU_DRYRUN").is_ok_and(|v| v == "1");
    run_actions(acts.as_deref().unwrap_or(&[]), dry_run, out)
}

pub fn run_actions(acts: &[SysAction], dry_run: bool, out: &mut dyn Write) -> Result<(), String> {
    let root = sysfs_root();
    let root_str = root.to_string_lossy().into_owned();
    for a in acts {
        if dry_run {
            let _ = writeln!(out, "[dry-run] {}", a.action_string());
            continue;
        }
        a.apply(&root_str)
            .map_err(|e| format!("{}: {}", a.action_string(), e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass_gpu(drives: bool, funcs: &[&str]) -> Gpu {
        Gpu {
            slot: "0000:01:00.0".to_string(),
            model: String::new(),
            driver: String::new(),
            class: "discrete".to_string(),
            vram_mb: 0,
            iommu_group: 14,
            drives_display: drives,
            group_isolated: true,
            functions: Some(funcs.iter().map(|s| s.to_string()).collect()),
        }
    }

    fn has_write(acts: &[SysAction], path: &str, val: &str) -> bool {
        acts.iter().any(|a| {
            (a.kind == "write" || a.kind == "write-ok") && a.path == path && a.value == val
        })
    }

    #[test]
    fn hook_actions_bind() {
        let pass = pass_gpu(false, &["0000:01:00.0", "0000:01:00.1"]);
        let acts = hook_actions("prepare", &pass).unwrap().unwrap();
        assert_eq!(acts[0].kind, "modprobe");
        assert_eq!(acts[0].value, "vfio-pci");
        assert!(has_write(
            &acts,
            "/sys/bus/pci/devices/0000:01:00.0/driver_override",
            "vfio-pci"
        ));
        assert!(has_write(
            &acts,
            "/sys/bus/pci/devices/0000:01:00.1/driver_override",
            "vfio-pci"
        ));
        assert!(has_write(
            &acts,
            "/sys/bus/pci/drivers_probe",
            "0000:01:00.0"
        ));
    }

    #[test]
    fn hook_actions_release() {
        let pass = pass_gpu(false, &["0000:01:00.0"]);
        let acts = hook_actions("release", &pass).unwrap().unwrap();
        assert!(has_write(
            &acts,
            "/sys/bus/pci/devices/0000:01:00.0/driver_override",
            ""
        ));
    }

    #[test]
    fn hook_refuses_when_dgpu_drives_display() {
        let pass = pass_gpu(true, &["0000:01:00.0"]);
        assert!(hook_actions("prepare", &pass).is_err());
    }
}
