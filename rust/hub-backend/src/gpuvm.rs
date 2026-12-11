//! `redku-hub gpu vm ...`: the passthrough-VM manager behind Ryoport's
//! Looking Glass lane. Mirrors `gpuvm.go`.
//!
//! Generates a performance-tuned libvirt domain named `redku-<name>`
//! (so the vfio hook binds the dGPU on start), defines/starts/stops/
//! removes it via virsh, and launches looking-glass-client on start.
//! Runs as the invoking user against qemu:///system; no pkexec here.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::gpuapply::KVMFR_STATIC_MB;
use super::gpudomain::{build_domain_xml, build_pin_plan, detect_topology, VmSpec};
use super::gputune::run_err;
use super::hwcaps::{detect_capability, file_exists, Capability};
use super::{go_quote, print_json};

/// The small record kept beside each VM's disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmMeta {
    pub name: String, // user-facing, without the redku- prefix
    pub os: String,   // windows | linux
    #[serde(rename = "ramMb")]
    pub ram_mb: i32,
    pub vcpus: i32,
    #[serde(rename = "diskGb")]
    pub disk_gb: i32,
    pub iso: String, // install media, for reference
}

/// One row the app renders: metadata plus live libvirt state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VmMachine {
    #[serde(flatten)]
    pub meta: VmMeta,
    pub domain: String, // redku-<name>
    pub state: String,  // running | shutoff | paused | absent
    pub disk: String,
}

/// The `list` payload: readiness plus the machines.
#[derive(Debug, Clone, Serialize)]
pub struct VmList {
    pub ready: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub blocker: String,
    pub machines: Vec<VmMachine>,
}

pub const VM_DOMAIN_PREFIX: &str = "redku-";
const VIRSH_CONNECT: &str = "qemu:///system";

pub fn run_gpu_vm(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu vm needs a subcommand: list|create|start|stop|remove|status".to_string());
    }
    let flags = parse_vm_flags(&args[1..]);
    match args[0].as_str() {
        "list" => vm_do_list(out),
        "status" => vm_do_status(flags.get("name").map(|s| s.as_str()).unwrap_or(""), out),
        "create" => vm_do_create(&flags, out),
        "start" => vm_do_start(flags.get("name").map(|s| s.as_str()).unwrap_or(""), out),
        "stop" => vm_do_stop(
            flags.get("name").map(|s| s.as_str()).unwrap_or(""),
            flags.get("force").is_some_and(|v| !v.is_empty()),
            out,
        ),
        "remove" => vm_do_remove(
            flags.get("name").map(|s| s.as_str()).unwrap_or(""),
            flags.get("delete-disk").is_some_and(|v| !v.is_empty()),
            out,
        ),
        other => Err(format!("unknown gpu vm subcommand: {other}")),
    }
}

/// Reads --key value (and bare --flag) pairs.
pub fn parse_vm_flags(args: &[String]) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !a.starts_with("--") {
            i += 1;
            continue;
        }
        let key = &a[2..];
        if let Some(eq) = key.find('=') {
            out.insert(key[..eq].to_string(), key[eq + 1..].to_string());
            i += 1;
            continue;
        }
        if i + 1 < args.len() && !args[i + 1].starts_with("--") {
            out.insert(key.to_string(), args[i + 1].clone());
            i += 2;
        } else {
            out.insert(key.to_string(), "true".to_string());
            i += 1;
        }
    }
    out
}

// ── readiness ───────────────────────────────────────────────────────────────

/// Whether a passthrough VM can actually launch right now, and a human
/// blocker when not. Reuses the caps engine.
pub fn vm_readiness() -> (bool, String, Option<Capability>) {
    let cap = match detect_capability() {
        Ok(c) => c,
        Err(e) => {
            return (
                false,
                format!("could not read the GPU passthrough state: {e}"),
                None,
            );
        }
    };
    if cap.passthrough.is_none() {
        return (
            false,
            "no discrete GPU is free for passthrough on this machine".to_string(),
            Some(cap),
        );
    }
    let blocker = match cap.verdict.as_str() {
        "incapable" => {
            Some("this machine cannot pass a GPU through (see Redku Settings > GPU)".to_string())
        }
        "needs-setup" => Some("turn on GPU passthrough first in Redku Settings > GPU".to_string()),
        "needs-reboot" => {
            Some("reboot to finish enabling passthrough, then launch the VM".to_string())
        }
        "needs-relogin" => Some(
            "log out and back in (or reboot) to activate the libvirt group, then launch"
                .to_string(),
        ),
        v if v != "ready" => {
            Some("passthrough is not ready yet (see Redku Settings > GPU)".to_string())
        }
        _ => None,
    };
    match blocker {
        Some(b) => (false, b, Some(cap)),
        None => (true, String::new(), Some(cap)),
    }
}

// ── list / status ───────────────────────────────────────────────────────────

pub fn vm_do_list(out: &mut dyn Write) -> Result<(), String> {
    let (ready, blocker, _cap) = vm_readiness();
    let mut result = VmList {
        ready,
        blocker,
        machines: Vec::new(),
    };
    let root = vm_root();
    if let Ok(entries) = std::fs::read_dir(&root) {
        let mut names: Vec<String> = Vec::new();
        for e in entries.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                names.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        names.sort();
        for name in &names {
            if let Some(m) = load_machine(name) {
                result.machines.push(m);
            }
        }
    }
    result
        .machines
        .sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
    print_json(out, &result)
}

pub fn vm_do_status(name: &str, out: &mut dyn Write) -> Result<(), String> {
    if name.is_empty() {
        return Err("gpu vm status needs --name".to_string());
    }
    let Some(m) = load_machine(name) else {
        return Err(format!("no Redku passthrough VM named {}", go_quote(name)));
    };
    print_json(out, &m)
}

pub fn load_machine(name: &str) -> Option<VmMachine> {
    let meta = read_meta(name).ok()?;
    let domain = format!("{VM_DOMAIN_PREFIX}{name}");
    let state = domain_state(&domain);
    Some(VmMachine {
        meta,
        domain,
        state,
        disk: disk_path(name).to_string_lossy().into_owned(),
    })
}

/// Maps virsh's state to our vocabulary; a domain that was never
/// defined reads as absent.
pub fn domain_state(domain: &str) -> String {
    let output = match Command::new("virsh")
        .arg("--connect")
        .arg(VIRSH_CONNECT)
        .arg("domstate")
        .arg(domain)
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return "absent".to_string(),
    };
    let s = String::from_utf8_lossy(&output).trim().to_string();
    match s.as_str() {
        "running" => "running".to_string(),
        "shut off" => "shutoff".to_string(),
        "paused" => "paused".to_string(),
        _ => s,
    }
}

// ── create ───────────────────────────────────────────────────────────────────

pub fn vm_do_create(
    f: &std::collections::HashMap<String, String>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let name = f.get("name").map(|s| s.as_str()).unwrap_or("");
    valid_vm_name(name)?;
    if read_meta(name).is_ok() {
        return Err(format!(
            "a Redku passthrough VM named {} already exists",
            go_quote(name)
        ));
    }
    let (ready, blocker, cap) = vm_readiness();
    if !ready {
        return Err(blocker);
    }
    let cap = cap.expect("ready implies a capability report");
    let guest = f.get("os").map(|s| s.to_lowercase()).unwrap_or_default();
    if guest != "windows" && guest != "linux" {
        return Err("gpu vm create needs --os windows|linux".to_string());
    }
    let iso = f.get("iso").map(|s| s.as_str()).unwrap_or("");
    if iso.is_empty() || !file_exists(Path::new(iso)) {
        return Err(format!(
            "gpu vm create needs --iso <path to an install ISO> (got {})",
            go_quote(iso)
        ));
    }
    let disk_gb = atoi_or(f.get("disk-gb").map(|s| s.as_str()).unwrap_or(""), 64);
    let ram_mb = atoi_or(
        f.get("ram-mb").map(|s| s.as_str()).unwrap_or(""),
        default_ram_mb(Some(&cap)),
    );
    let want_cores = atoi_or(f.get("cores").map(|s| s.as_str()).unwrap_or(""), 0);

    let topo = detect_topology();
    let pin = build_pin_plan(&topo, want_cores);

    let dir = vm_dir(name);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let disk = disk_path(name);
    if !file_exists(&disk) {
        run_err(
            "qemu-img",
            &[
                "create",
                "-f",
                "qcow2",
                &disk.to_string_lossy(),
                &format!("{disk_gb}G"),
            ],
        )
        .map_err(|e| format!("creating the disk image failed: {e}"))?;
    }

    let gpu = cap.passthrough.clone().expect("ready implies passthrough");
    let spec = VmSpec {
        domain: format!("{VM_DOMAIN_PREFIX}{name}"),
        mem_mb: ram_mb,
        pin: pin.clone(),
        disk: disk.to_string_lossy().into_owned(),
        install_iso: iso.to_string(),
        virtio_iso: find_virtio_iso(),
        gpu,
        kvmfr_mb: KVMFR_STATIC_MB,
        windows: guest == "windows",
        amd: false,
    };
    let xml = build_domain_xml(&spec);
    let xml_path = dir.join("domain.xml");
    std::fs::write(&xml_path, xml).map_err(|e| e.to_string())?;
    run_err(
        "virsh",
        &[
            "--connect",
            VIRSH_CONNECT,
            "define",
            &xml_path.to_string_lossy(),
        ],
    )
    .map_err(|e| {
        format!(
            "defining the VM with libvirt failed: {e} (is the libvirt group active? a reboot may be needed)"
        )
    })?;

    let meta = VmMeta {
        name: name.to_string(),
        os: guest,
        ram_mb,
        vcpus: pin.vcpus.len() as i32,
        disk_gb,
        iso: iso.to_string(),
    };
    write_meta(name, &meta)?;
    print_json(
        out,
        &serde_json::json!({
            "name": name,
            "domain": spec.domain,
            "defined": true,
            "vcpus": pin.vcpus.len(),
            "ramMb": ram_mb,
            "virtio": !spec.virtio_iso.is_empty(),
        }),
    )
}

// ── start / stop / remove ────────────────────────────────────────────────────

pub fn vm_do_start(name: &str, out: &mut dyn Write) -> Result<(), String> {
    if name.is_empty() {
        return Err("gpu vm start needs --name".to_string());
    }
    if read_meta(name).is_err() {
        return Err(format!("no Redku passthrough VM named {}", go_quote(name)));
    }
    let (ready, blocker, _cap) = vm_readiness();
    if !ready {
        return Err(blocker);
    }
    let domain = format!("{VM_DOMAIN_PREFIX}{name}");
    if domain_state(&domain) != "running" {
        // virsh start triggers the libvirt hook, which binds the dGPU
        // to vfio-pci before qemu comes up and hands it back on shutdown.
        run_err("virsh", &["--connect", VIRSH_CONNECT, "start", &domain])
            .map_err(|e| format!("starting the VM failed: {e}"))?;
    }
    let launched = launch_looking_glass(&domain);
    print_json(
        out,
        &serde_json::json!({
            "name": name, "domain": domain, "started": true, "lookingGlass": launched,
        }),
    )
}

pub fn vm_do_stop(name: &str, force: bool, out: &mut dyn Write) -> Result<(), String> {
    if name.is_empty() {
        return Err("gpu vm stop needs --name".to_string());
    }
    let domain = format!("{VM_DOMAIN_PREFIX}{name}");
    let verb = if force { "destroy" } else { "shutdown" };
    run_err("virsh", &["--connect", VIRSH_CONNECT, verb, &domain])
        .map_err(|e| format!("stopping the VM failed: {e}"))?;
    print_json(
        out,
        &serde_json::json!({"name": name, "domain": domain, "stopped": true}),
    )
}

pub fn vm_do_remove(name: &str, delete_disk: bool, out: &mut dyn Write) -> Result<(), String> {
    if name.is_empty() {
        return Err("gpu vm remove needs --name".to_string());
    }
    let domain = format!("{VM_DOMAIN_PREFIX}{name}");
    if domain_state(&domain) == "running" {
        return Err(format!("stop {} before removing it", go_quote(name)));
    }
    // undefine --nvram drops the per-domain UEFI vars libvirt created;
    // ignore a failure so a half-defined VM can still be cleaned up.
    let _ = run_err(
        "virsh",
        &["--connect", VIRSH_CONNECT, "undefine", "--nvram", &domain],
    );
    if delete_disk {
        let _ = std::fs::remove_dir_all(vm_dir(name));
    } else {
        // keep the disk; drop only our metadata so the machine leaves the list.
        let _ = std::fs::remove_file(vm_dir(name).join("meta.json"));
        let _ = std::fs::remove_file(vm_dir(name).join("domain.xml"));
    }
    print_json(
        out,
        &serde_json::json!({
            "name": name, "removed": true, "diskDeleted": delete_disk,
        }),
    )
}

/// Starts looking-glass-client detached. Best effort: the VM is
/// already up, so a missing client is reported, not fatal.
pub fn launch_looking_glass(domain: &str) -> bool {
    let Some(client) = super::hwcaps::look_path_path("looking-glass-client") else {
        return false;
    };
    let mut args: Vec<String> = vec!["-f".to_string(), "/dev/kvmfr0".to_string()];
    let (host, port) = spice_endpoint(domain);
    if !port.is_empty() {
        args.push("spice:host".to_string());
        args.push(host);
        args.push("spice:port".to_string());
        args.push(port);
    }
    let mut cmd = Command::new(&client);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(_child) => {
            // Don't reap it: the client outlives this short-lived helper.
            true
        }
        Err(_) => false,
    }
}

/// Reads the domain's live SPICE host:port from virsh domdisplay.
/// Empty port when SPICE is not up yet.
pub fn spice_endpoint(domain: &str) -> (String, String) {
    let output = match Command::new("virsh")
        .arg("--connect")
        .arg(VIRSH_CONNECT)
        .arg("domdisplay")
        .arg("--type")
        .arg("spice")
        .arg(domain)
        .stdin(Stdio::null())
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return (String::new(), String::new()),
    };
    let uri = String::from_utf8_lossy(&output).trim().to_string();
    let uri = uri.strip_prefix("spice://").unwrap_or(&uri);
    let Some(pos) = uri.find(':') else {
        return (String::new(), String::new());
    };
    let mut host = uri[..pos].to_string();
    let port = uri[pos + 1..].to_string();
    if host.is_empty() {
        host = "127.0.0.1".to_string();
    }
    (host, port)
}

// ── paths / metadata ─────────────────────────────────────────────────────────

pub fn vm_root() -> PathBuf {
    if let Ok(d) = std::env::var("REDKU_VM_ROOT") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    crate::paths::data_home().join("redku").join("vm")
}

pub fn vm_dir(name: &str) -> PathBuf {
    vm_root().join(name)
}

pub fn disk_path(name: &str) -> PathBuf {
    vm_dir(name).join("disk.qcow2")
}

pub fn read_meta(name: &str) -> Result<VmMeta, String> {
    let body =
        std::fs::read_to_string(vm_dir(name).join("meta.json")).map_err(|e| e.to_string())?;
    serde_json::from_str::<VmMeta>(&body).map_err(|e| e.to_string())
}

pub fn write_meta(name: &str, m: &VmMeta) -> Result<(), String> {
    let body = serde_json::to_string_pretty(m).map_err(|e| e.to_string())?;
    std::fs::write(vm_dir(name).join("meta.json"), body).map_err(|e| e.to_string())
}

// ── small helpers ────────────────────────────────────────────────────────────

/// Keeps names to a safe, libvirt-friendly slug so redku-<name> is a
/// valid domain name and a safe directory.
pub fn valid_vm_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("gpu vm needs --name".to_string());
    }
    for r in name.chars() {
        let ok = r.is_ascii_lowercase()
            || r.is_ascii_uppercase()
            || r.is_ascii_digit()
            || r == '-'
            || r == '_';
        if !ok {
            return Err(format!(
                "VM name {} must be letters, digits, - or _",
                go_quote(name)
            ));
        }
    }
    Ok(())
}

pub fn default_ram_mb(cap: Option<&Capability>) -> i32 {
    // half the host's RAM, clamped to a sane floor, rounded to 1 GiB.
    let mut half = 8192;
    if let Some(cap) = cap {
        if cap.ram_total_mb > 0 {
            half = cap.ram_total_mb / 2;
        }
    }
    if half < 4096 {
        half = 4096;
    }
    (half / 1024) * 1024
}

pub fn atoi_or(s: &str, def: i32) -> i32 {
    if s.is_empty() {
        return def;
    }
    match s.parse::<i32>() {
        Ok(n) if n > 0 => n,
        _ => def,
    }
}

/// Locates a virtio-win ISO so a Windows install sees the virtio disk.
/// Empty when none is present (Linux guests need none).
pub fn find_virtio_iso() -> String {
    let base = crate::paths::data_home();
    for p in [
        base.join("redku")
            .join("vms")
            .join(".images")
            .join("virtio-win.iso"),
        PathBuf::from("/usr/share/virtio-win/virtio-win.iso"),
        PathBuf::from("/var/lib/libvirt/images/virtio-win.iso"),
    ] {
        if file_exists(&p) {
            return p.to_string_lossy().into_owned();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_vm_flags_cases() {
        let args: Vec<String> = [
            "--name",
            "win11",
            "--os",
            "windows",
            "--disk-gb",
            "80",
            "--force",
            "--iso=/tmp/w.iso",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let f = parse_vm_flags(&args);
        assert_eq!(f.get("name").map(|s| s.as_str()), Some("win11"));
        assert_eq!(f.get("os").map(|s| s.as_str()), Some("windows"));
        assert_eq!(f.get("disk-gb").map(|s| s.as_str()), Some("80"));
        assert_eq!(f.get("force").map(|s| s.as_str()), Some("true"));
        assert_eq!(f.get("iso").map(|s| s.as_str()), Some("/tmp/w.iso"));
    }

    #[test]
    fn valid_vm_name_cases() {
        for ok in ["win11", "arch-gaming", "vm_1"] {
            assert!(valid_vm_name(ok).is_ok(), "{ok:?} should be valid");
        }
        for bad in ["", "has space", "slash/name", "bad;rm"] {
            assert!(valid_vm_name(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn default_ram_mb_cases() {
        let big = Capability {
            ram_total_mb: 32768,
            ..Default::default()
        };
        assert_eq!(default_ram_mb(Some(&big)), 16384);
        // floor at 4 GiB on a tiny host, rounded to a whole GiB.
        let tiny = Capability {
            ram_total_mb: 4096,
            ..Default::default()
        };
        assert!(default_ram_mb(Some(&tiny)) >= 4096);
        assert_eq!(default_ram_mb(None) % 1024, 0);
    }
}
