//! The GPU-passthrough capability engine: can this machine hand its
//! discrete GPU to a VM, and what would that cost (nothing, a relogin, or
//! a reboot)? `build_capability` is a pure function of gathered inputs;
//! `detect_capability` does the live probing. Mirrors `hwcaps.go`.

use std::collections::HashMap;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

extern "C" {
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// One row of the capability dossier the Hub shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub id: String,
    pub level: String, // ok | warn | fail
    pub label: String,
    pub value: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

/// A graphics device as the passthrough feature sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gpu {
    pub slot: String, // PCI slot, e.g. 0000:01:00.0
    pub model: String,
    pub driver: String,
    pub class: String, // integrated | discrete | egpu
    #[serde(rename = "vramMb")]
    pub vram_mb: i32,
    #[serde(rename = "iommuGroup")]
    pub iommu_group: i32,
    #[serde(rename = "drivesDisplay")]
    pub drives_display: bool,
    #[serde(rename = "groupIsolated")]
    pub group_isolated: bool,
    pub functions: Option<Vec<String>>, // sibling PCI funcs to pass together
}

/// The whole verdict, JSON for the Hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct Capability {
    pub chassis: String, // laptop | desktop
    pub mux: String,     // none | present-igpu | present-dgpu | unknown
    pub cpu: String,
    pub host: Option<Gpu>,        // the GPU Redku keeps
    pub passthrough: Option<Gpu>, // the candidate dGPU for the VM
    pub enabled: bool,            // the passthrough stack is installed
    pub strategy: String,         // live-bind | relogin-then-bind | mux-reboot | setup | none
    pub verdict: String,          // ready | needs-relogin | needs-reboot | needs-setup | incapable
    pub checks: Vec<Check>,
    #[serde(rename = "ramTotalMb")]
    pub ram_total_mb: i32,
    #[serde(rename = "ramFreeMb")]
    pub ram_free_mb: i32,
    #[serde(rename = "vmReady")]
    pub vm_ready: bool, // qemu + kvm present: a plain (non-passthrough) VM can run
    pub qemu: bool, // qemu-desktop installed (a plain VM's only hard need)
    pub kvm: bool,  // /dev/kvm present
}

/// One entry from `redku-gpu detect --json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GpuRecord {
    #[serde(default)]
    pub slot: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub card: String,
    #[serde(default)]
    pub driver: String,
    #[serde(default)]
    pub vram: i64,
    #[serde(default)]
    pub connected: i32,
    #[serde(default)]
    pub model: String,
}

/// Which pieces of the passthrough stack are present.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tooling {
    pub qemu: bool,
    pub libvirt: bool,
    pub ovmf: bool,
    pub swtpm: bool,
    pub looking_glass: bool,
    pub kvmfr: bool,
    pub hook: bool,
}

/// Everything build_capability needs, already gathered.
#[derive(Debug, Clone, Default)]
pub struct CapInputs {
    pub records: Vec<GpuRecord>,
    pub cpu_vendor: String,
    pub cpu_virt: bool,
    pub kvm: bool,
    pub iommu_on: bool,
    pub group_of: HashMap<String, i32>, // slot -> IOMMU group number
    pub group_members: HashMap<i32, Vec<String>>, // IOMMU group -> member PCI slots
    pub chassis: String,                // laptop | desktop
    pub ram_total_mb: i32,
    pub ram_free_mb: i32,
    pub tooling: Tooling,
    pub in_libvirt_group: bool,
}

/// The pure verdict: gathered inputs in, Capability out.
pub fn build_capability(in_: &CapInputs) -> Capability {
    let mut c = Capability {
        chassis: in_.chassis.clone(),
        cpu: in_.cpu_vendor.clone(),
        ram_total_mb: in_.ram_total_mb,
        ram_free_mb: in_.ram_free_mb,
        mux: "none".to_string(),
        ..Default::default()
    };

    let mut igpu: Vec<Gpu> = Vec::new();
    let mut dgpu: Vec<Gpu> = Vec::new();
    for r in &in_.records {
        let g = gpu_from_record(r, in_);
        if g.class == "discrete" || g.class == "egpu" {
            dgpu.push(g);
        } else {
            igpu.push(g);
        }
    }
    let mut dgpu_iter = dgpu.into_iter();
    let passthrough = dgpu_iter.next();
    let second_dgpu = dgpu_iter.next();
    if !igpu.is_empty() {
        c.host = igpu.into_iter().next();
    } else {
        c.host = second_dgpu;
    }
    c.passthrough = passthrough;

    if in_.chassis == "laptop" {
        if let Some(pass) = &c.passthrough {
            if pass.drives_display {
                c.mux = "present-dgpu".to_string();
            } else if c.host.as_ref().is_some_and(|h| h.drives_display) {
                c.mux = "present-igpu".to_string();
            } else {
                c.mux = "unknown".to_string();
            }
        }
    }

    let (checks, hard_fail) = build_checks(in_, c.host.as_ref(), c.passthrough.as_ref());
    c.checks = checks;
    c.enabled = tooling_missing(&in_.tooling).is_empty() && in_.iommu_on;
    c.vm_ready = in_.tooling.qemu && in_.kvm;
    c.qemu = in_.tooling.qemu;
    c.kvm = in_.kvm;
    let (strategy, verdict) = decide(in_, c.host.as_ref(), c.passthrough.as_ref(), hard_fail);
    c.strategy = strategy;
    c.verdict = verdict;
    c
}

fn gpu_from_record(r: &GpuRecord, in_: &CapInputs) -> Gpu {
    let mut g = Gpu {
        slot: r.slot.clone(),
        model: pretty_model(&r.model),
        driver: r.driver.clone(),
        class: r.class.clone(),
        vram_mb: (r.vram / 1024 / 1024) as i32,
        drives_display: r.connected == 1,
        iommu_group: -1,
        group_isolated: false,
        functions: None,
    };
    if let Some(grp) = in_.group_of.get(&r.slot) {
        g.iommu_group = *grp;
        let prefix = pci_prefix(&r.slot);
        let mut funcs: Vec<String> = Vec::new();
        let mut others = false;
        if let Some(members) = in_.group_members.get(grp) {
            for m in members {
                if pci_prefix(m) == prefix {
                    funcs.push(m.clone());
                } else {
                    others = true;
                }
            }
        }
        funcs.sort();
        // Go leaves Functions nil unless a sibling matched; mirror null vs list.
        if !funcs.is_empty() {
            g.functions = Some(funcs);
        }
        g.group_isolated = !others;
    }
    g
}

fn ascii_lower(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().map(|b| b.to_ascii_lowercase()).collect()
}

const MODEL_BRACKET_KEYWORDS: [&str; 9] = [
    "GeForce",
    "Radeon",
    "RX",
    "RTX",
    "GTX",
    "Arc",
    "Iris",
    "UHD",
    "HD Graphics",
];

fn find_bracket_model(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == b']') {
                let content = &s[i + 1..i + 1 + rel];
                if MODEL_BRACKET_KEYWORDS.iter().any(|k| {
                    content
                        .as_bytes()
                        .windows(k.len())
                        .any(|w| w == k.as_bytes())
                }) {
                    return Some(content.to_string());
                }
                i = i + 1 + rel + 1;
                continue;
            }
            return None;
        }
        i += 1;
    }
    None
}

const MODEL_VENDORS: [&str; 4] = [
    "nvidia corporation",
    "advanced micro devices, inc.",
    "intel corporation",
    "[amd/ati]",
];

fn strip_model_vendor(s: &str) -> String {
    let bytes = s.as_bytes();
    let lower = ascii_lower(bytes);
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let mut matched: Option<usize> = None;
        for v in MODEL_VENDORS {
            if lower[i..].starts_with(v.as_bytes()) {
                matched = Some(v.len());
                break;
            }
        }
        match matched {
            Some(len) => {
                i += len;
                while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn is_go_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

fn strip_model_rev(s: &str) -> String {
    let mut out = s.to_string();
    loop {
        let bytes = out.as_bytes().to_vec();
        let mut found: Option<(usize, usize)> = None;
        let mut i = 0;
        while i + 5 <= bytes.len() {
            if &bytes[i..i + 5] == b"(rev " {
                if let Some(rel) = bytes[i + 5..].iter().position(|&b| b == b')') {
                    let mut start = i;
                    while start > 0 && is_go_space(bytes[start - 1]) {
                        start -= 1;
                    }
                    found = Some((start, i + 5 + rel + 1));
                }
                break;
            }
            i += 1;
        }
        match found {
            Some((start, end)) => {
                out.replace_range(start..end, "");
            }
            None => return out,
        }
    }
}

fn strip_model_suffix(s: &str) -> String {
    let bytes = s.as_bytes();
    let lower = ascii_lower(bytes);
    let mut best: Option<usize> = None;
    for token in ["max-q", "mobile"] {
        if let Some(pos) = lower
            .windows(token.len())
            .position(|w| w == token.as_bytes())
        {
            best = Some(match best {
                Some(b) => b.min(pos),
                None => pos,
            });
        }
    }
    let Some(mut cut) = best else {
        return s.to_string();
    };
    while cut > 0 && is_go_space(bytes[cut - 1]) {
        cut -= 1;
    }
    if cut > 0 && bytes[cut - 1] == b'/' {
        cut -= 1;
        while cut > 0 && is_go_space(bytes[cut - 1]) {
            cut -= 1;
        }
    }
    s[..cut].to_string()
}

/// Turns a raw lspci device string into a clean product name for the UI;
/// mirrors the Go regex chain (no `regex` crate in this workspace).
pub fn pretty_model(s: &str) -> String {
    let orig = s.trim().to_string();
    let mut out = match find_bracket_model(&orig) {
        Some(m) => m,
        None => strip_model_vendor(&orig),
    };
    out = strip_model_rev(&out);
    out = strip_model_suffix(&out);
    let trimmed = out.trim().to_string();
    if trimmed.is_empty() {
        orig
    } else {
        trimmed
    }
}

/// Drops the function digit: 0000:01:00.0 -> 0000:01:00.
pub fn pci_prefix(slot: &str) -> String {
    match slot.rfind('.') {
        Some(i) => slot[..i].to_string(),
        None => slot.to_string(),
    }
}

fn build_checks(in_: &CapInputs, host: Option<&Gpu>, pass: Option<&Gpu>) -> (Vec<Check>, bool) {
    let mut checks: Vec<Check> = Vec::new();
    let mut hard_fail = false;
    let add = |c: Check, checks: &mut Vec<Check>| checks.push(c);

    if in_.cpu_virt {
        add(
            Check {
                id: "cpu-virt".to_string(),
                level: "ok".to_string(),
                label: "CPU virtualization".to_string(),
                value: format!("{} enabled", in_.cpu_vendor),
                hint: String::new(),
            },
            &mut checks,
        );
    } else {
        hard_fail = true;
        add(
            Check {
                id: "cpu-virt".to_string(),
                level: "fail".to_string(),
                label: "CPU virtualization".to_string(),
                value: "unavailable".to_string(),
                hint: "Enable SVM (AMD) or VT-x (Intel) in firmware.".to_string(),
            },
            &mut checks,
        );
    }

    if in_.kvm {
        add(
            Check {
                id: "kvm".to_string(),
                level: "ok".to_string(),
                label: "KVM".to_string(),
                value: "/dev/kvm present".to_string(),
                hint: String::new(),
            },
            &mut checks,
        );
    } else {
        hard_fail = true;
        add(
            Check {
                id: "kvm".to_string(),
                level: "fail".to_string(),
                label: "KVM".to_string(),
                value: "/dev/kvm missing".to_string(),
                hint: "Enable virtualization in firmware; load the kvm modules.".to_string(),
            },
            &mut checks,
        );
    }

    if in_.iommu_on {
        add(
            Check {
                id: "iommu".to_string(),
                level: "ok".to_string(),
                label: "IOMMU".to_string(),
                value: "enabled".to_string(),
                hint: String::new(),
            },
            &mut checks,
        );
    } else {
        // IOMMU groups absent = VT-d/AMD-Vi is off in firmware; a kernel
        // cmdline token cannot substitute for the firmware switch.
        hard_fail = true;
        add(
            Check {
                id: "iommu".to_string(),
                level: "fail".to_string(),
                label: "IOMMU".to_string(),
                value: "off".to_string(),
                hint: "Enable IOMMU / VT-d / AMD-Vi in firmware.".to_string(),
            },
            &mut checks,
        );
    }

    if let (Some(host), Some(pass)) = (host, pass) {
        add(
            Check {
                id: "two-gpus".to_string(),
                level: "ok".to_string(),
                label: "Two GPUs".to_string(),
                value: format!("{} + {}", host.class, pass.class),
                hint: String::new(),
            },
            &mut checks,
        );
    } else {
        hard_fail = true;
        add(
            Check {
                id: "two-gpus".to_string(),
                level: "fail".to_string(),
                label: "Two GPUs".to_string(),
                value: "single GPU".to_string(),
                hint: "Passthrough needs a second GPU to keep the host alive; single-GPU is not supported."
                    .to_string(),
            },
            &mut checks,
        );
    }

    if let Some(pass) = pass {
        if pass.group_isolated {
            add(
                Check {
                    id: "iommu-isolation".to_string(),
                    level: "ok".to_string(),
                    label: "dGPU isolation".to_string(),
                    value: format!("group {} isolated", pass.iommu_group),
                    hint: String::new(),
                },
                &mut checks,
            );
        } else {
            add(
                Check {
                    id: "iommu-isolation".to_string(),
                    level: "warn".to_string(),
                    label: "dGPU isolation".to_string(),
                    value: format!("group {} shared", pass.iommu_group),
                    hint: "Other devices share the dGPU's IOMMU group; they would be pulled into the VM."
                        .to_string(),
                },
                &mut checks,
            );
        }
    }

    if let Some(pass) = pass {
        if !pass.drives_display {
            add(
                Check {
                    id: "display-owner".to_string(),
                    level: "ok".to_string(),
                    label: "Display".to_string(),
                    value: format!("host runs on {}", host_label(host)),
                    hint: String::new(),
                },
                &mut checks,
            );
        } else if in_.chassis == "laptop" {
            add(
                Check {
                    id: "display-owner".to_string(),
                    level: "warn".to_string(),
                    label: "Display".to_string(),
                    value: "dGPU drives the panel".to_string(),
                    hint: "Your screen is wired to the discrete GPU. Switch to Hybrid GPU mode in the BIOS/firmware (look for GPU Mode, MUX, or Hybrid/Optimus) and reboot, so the built-in GPU drives it."
                        .to_string(),
                },
                &mut checks,
            );
        } else if host.is_some_and(|h| h.drives_display) {
            add(
                Check {
                    id: "display-owner".to_string(),
                    level: "warn".to_string(),
                    label: "Display".to_string(),
                    value: "dGPU drives a monitor".to_string(),
                    hint: "Redku moves to the other GPU on the next login.".to_string(),
                },
                &mut checks,
            );
        } else {
            hard_fail = true;
            add(
                Check {
                    id: "display-owner".to_string(),
                    level: "fail".to_string(),
                    label: "Display".to_string(),
                    value: "only display is on the dGPU".to_string(),
                    hint: "Connect a monitor to the other GPU, or the host would go headless."
                        .to_string(),
                },
                &mut checks,
            );
        }
    }

    if in_.ram_total_mb >= 8192 && in_.ram_free_mb >= 4096 {
        add(
            Check {
                id: "ram".to_string(),
                level: "ok".to_string(),
                label: "Memory".to_string(),
                value: format!("{} MB free", in_.ram_free_mb),
                hint: String::new(),
            },
            &mut checks,
        );
    } else {
        add(
            Check {
                id: "ram".to_string(),
                level: "warn".to_string(),
                label: "Memory".to_string(),
                value: format!("{} MB free", in_.ram_free_mb),
                hint: "A VM wants 8 GB+; close apps or lower the VM's RAM.".to_string(),
            },
            &mut checks,
        );
    }

    let miss = tooling_missing(&in_.tooling);
    if miss.is_empty() {
        add(
            Check {
                id: "tooling".to_string(),
                level: "ok".to_string(),
                label: "Virtualization stack".to_string(),
                value: "installed".to_string(),
                hint: String::new(),
            },
            &mut checks,
        );
    } else if !in_.tooling.qemu {
        add(
            Check {
                id: "tooling".to_string(),
                level: "warn".to_string(),
                label: "Virtualization stack".to_string(),
                value: "QEMU not installed".to_string(),
                hint: "A plain VM needs QEMU. Install it with `sudo redku-host pkg install qemu-desktop`."
                    .to_string(),
            },
            &mut checks,
        );
    } else {
        add(
            Check {
                id: "tooling".to_string(),
                level: "warn".to_string(),
                label: "Passthrough stack".to_string(),
                value: format!("missing: {} (passthrough only)", miss.join(", ")),
                hint: "Only for the GPU-passthrough VM; plain VMs need none of it. Run `redku-host pkg advice <package>` for host-specific install help."
                    .to_string(),
            },
            &mut checks,
        );
    }
    if in_.tooling.libvirt {
        if in_.in_libvirt_group {
            add(
                Check {
                    id: "session".to_string(),
                    level: "ok".to_string(),
                    label: "libvirt access".to_string(),
                    value: "active".to_string(),
                    hint: String::new(),
                },
                &mut checks,
            );
        } else {
            add(
                Check {
                    id: "session".to_string(),
                    level: "warn".to_string(),
                    label: "libvirt access".to_string(),
                    value: "log in again".to_string(),
                    hint: "You were added to the libvirt group; log out and back in before launching the VM."
                        .to_string(),
                },
                &mut checks,
            );
        }
    }
    (checks, hard_fail)
}

fn decide(
    in_: &CapInputs,
    host: Option<&Gpu>,
    pass: Option<&Gpu>,
    hard_fail: bool,
) -> (String, String) {
    if hard_fail || host.is_none() || pass.is_none() {
        return ("none".to_string(), "incapable".to_string());
    }
    let pass = pass.unwrap();
    let host = host.unwrap();
    let strategy: &str = if !pass.drives_display {
        "live-bind"
    } else if in_.chassis == "laptop" {
        "mux-reboot"
    } else if host.drives_display {
        "relogin-then-bind"
    } else {
        return ("none".to_string(), "incapable".to_string());
    };
    if !tooling_missing(&in_.tooling).is_empty() || !in_.iommu_on {
        return (strategy.to_string(), "needs-setup".to_string());
    }
    match strategy {
        "live-bind" => {
            if !in_.in_libvirt_group {
                // stack ready, group needs a fresh login
                return (strategy.to_string(), "needs-relogin".to_string());
            }
            (strategy.to_string(), "ready".to_string())
        }
        "relogin-then-bind" => (strategy.to_string(), "needs-relogin".to_string()),
        "mux-reboot" => (strategy.to_string(), "needs-reboot".to_string()),
        _ => (strategy.to_string(), "needs-setup".to_string()),
    }
}

pub fn tooling_missing(t: &Tooling) -> Vec<&'static str> {
    let mut m = Vec::new();
    if !t.qemu {
        m.push("qemu");
    }
    if !t.libvirt {
        m.push("libvirt");
    }
    if !t.ovmf {
        m.push("ovmf");
    }
    if !t.swtpm {
        m.push("swtpm");
    }
    if !t.looking_glass {
        m.push("looking-glass");
    }
    if !t.kvmfr {
        m.push("kvmfr");
    }
    if !t.hook {
        m.push("libvirt-hook");
    }
    m
}

fn host_label(host: Option<&Gpu>) -> String {
    match host {
        None => "the other GPU".to_string(),
        Some(h) if h.class == "integrated" => "the iGPU".to_string(),
        Some(h) => h.model.clone(),
    }
}

// ── system probing (detect_capability) ──────────────────────────────────────

pub fn sysfs_root() -> PathBuf {
    match std::env::var_os("REDKU_SYSFS_ROOT") {
        Some(r) if !r.is_empty() => PathBuf::from(r),
        _ => PathBuf::from("/"),
    }
}

/// REDKU_SYS_ROOT: the topology reader's own root name (gpudomain.go).
/// Kept distinct from REDKU_SYSFS_ROOT exactly as Go has it.
pub fn sys_root() -> PathBuf {
    match std::env::var_os("REDKU_SYS_ROOT") {
        Some(r) if !r.is_empty() => PathBuf::from(r),
        _ => PathBuf::from("/"),
    }
}

/// Go's filepath.Join for the hook's absolute paths: Join(root, "/sys/...")
/// nests under root instead of replacing it the way Path::join does.
pub fn go_join(base: &str, rel: &str) -> PathBuf {
    if base.is_empty() {
        return PathBuf::from(rel);
    }
    let b = base.trim_end_matches('/');
    let r = rel.trim_start_matches('/');
    PathBuf::from(format!("{b}/{r}"))
}

pub fn file_exists(p: &Path) -> bool {
    p.exists()
}

pub fn dir_has_entries(p: &Path) -> bool {
    match std::fs::read_dir(p) {
        Ok(mut entries) => entries.next().is_some(),
        Err(_) => false,
    }
}

/// Probe the live system and return the verdict.
pub fn detect_capability() -> Result<Capability, String> {
    let root = sysfs_root();
    let mut in_ = CapInputs::default();
    let recs = gpu_records_from_tool()?;
    in_.records = recs;
    let (vendor, virt) = read_cpu_virt(&root);
    in_.cpu_vendor = vendor;
    in_.cpu_virt = virt;
    in_.kvm = file_exists(&root.join("dev/kvm"));
    in_.iommu_on = dir_has_entries(&root.join("sys/kernel/iommu_groups"));
    in_.chassis = read_chassis(&root);
    let (total, free) = read_meminfo(&root);
    in_.ram_total_mb = total;
    in_.ram_free_mb = free;
    for r in &in_.records {
        if let Some(grp) = read_iommu_group(&root, &r.slot) {
            in_.group_of.insert(r.slot.clone(), grp);
            in_.group_members
                .entry(grp)
                .or_insert_with(|| read_group_members(&root, grp));
        }
    }
    in_.tooling = detect_tooling(&root);
    in_.in_libvirt_group = user_in_group("libvirt");
    Ok(build_capability(&in_))
}

/// Is this process actually a member of the named group? Lets us tell a
/// freshly-enabled passthrough (group added but the session predates it)
/// apart from one that's actually ready to launch.
pub fn user_in_group(name: &str) -> bool {
    let groups = match std::fs::read_to_string("/etc/group") {
        Ok(body) => body,
        Err(_) => return false,
    };
    let mut gid: Option<i32> = None;
    for line in groups.lines() {
        let mut fields = line.split(':');
        let gname = fields.next().unwrap_or("");
        let _passwd = fields.next();
        let ggid = fields.next();
        if gname == name {
            gid = ggid.and_then(|g| g.trim().parse::<i32>().ok());
            break;
        }
    }
    let Some(gid) = gid else { return false };
    let status = match std::fs::read_to_string("/proc/self/status") {
        Ok(s) => s,
        Err(_) => return false,
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Groups:") {
            return rest
                .split_whitespace()
                .any(|g| g.parse::<i32>().ok() == Some(gid));
        }
    }
    false
}

/// Caps the wait on `redku-gpu detect` (Go's gpuDetectTimeout, 12s). A test
/// overrides it via the atomic.
pub(crate) static GPU_DETECT_TIMEOUT_MS: AtomicU64 = AtomicU64::new(12_000);

pub(crate) fn gpu_detect_timeout() -> Duration {
    Duration::from_millis(GPU_DETECT_TIMEOUT_MS.load(Ordering::Relaxed))
}

pub fn gpu_records_from_tool() -> Result<Vec<GpuRecord>, String> {
    let bin = super::gpu_bin();
    let timeout = gpu_detect_timeout();
    // A wedged detector can spawn a host probe (nvidia-smi) that outlives a
    // plain kill and holds the stdout pipe open. Run it in its own process
    // group, kill the whole group on timeout, and cap the pipe wait.
    let mut cmd = Command::new(&bin);
    cmd.arg("detect")
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    // SAFETY: setpgid(0, 0) only puts the child in its own group.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            if setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id() as i32;
    let mut stdout = child.stdout.take();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(out) = stdout.as_mut() {
            let _ = out.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    let mut status: Option<std::process::ExitStatus> = None;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => {
                status = Some(s);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    if timed_out {
        // SAFETY: negative pid targets the child's process group.
        unsafe {
            kill(-pid, 9);
        }
        let grace = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= grace {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        return Err(format!("{bin} detect timed out after {timeout:?}"));
    }
    let status = status.expect("status captured");
    if !status.success() {
        let _ = reader.join();
        return Err(super::go_exit_text(&status));
    }
    let out = match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(bytes) => bytes,
        Err(_) => {
            return Err(format!("{bin} detect timed out after {timeout:?}"));
        }
    };
    let _ = reader.join();
    // An out-of-date redku-gpu predates `detect --json` and prints its table
    // instead, which is not JSON. Say so plainly rather than leaking a
    // cryptic parser error.
    let trimmed = String::from_utf8_lossy(&out).trim().to_string();
    if trimmed.is_empty() || !trimmed.starts_with('[') {
        let head: String = trimmed.chars().take(80).collect();
        return Err(format!(
            "{bin} detect --json did not return JSON (out-of-date {bin}?): {}",
            super::go_quote(&head)
        ));
    }
    serde_json::from_slice::<Vec<GpuRecord>>(&out).map_err(|e| e.to_string())
}

pub fn read_cpu_virt(root: &Path) -> (String, bool) {
    let file = match std::fs::File::open(root.join("proc/cpuinfo")) {
        Ok(f) => f,
        Err(_) => return (String::new(), false),
    };
    let reader = std::io::BufReader::new(file);
    let mut vendor = String::new();
    let mut virt = false;
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if vendor.is_empty() && line.starts_with("vendor_id") {
            if line.contains("AuthenticAMD") {
                vendor = "AMD".to_string();
            } else if line.contains("GenuineIntel") {
                vendor = "Intel".to_string();
            }
        }
        if !virt && line.starts_with("flags") && (line.contains(" svm") || line.contains(" vmx")) {
            virt = true;
        }
    }
    (vendor, virt)
}

pub fn read_chassis(root: &Path) -> String {
    if let Ok(b) = std::fs::read_to_string(root.join("sys/class/dmi/id/chassis_type")) {
        match b.trim() {
            "8" | "9" | "10" | "11" | "14" | "30" | "31" | "32" => {
                return "laptop".to_string();
            }
            "3" | "4" | "5" | "6" | "7" | "13" | "23" | "24" | "25" => {
                return "desktop".to_string();
            }
            _ => {}
        }
    }
    let dir = root.join("sys/class/power_supply");
    if dir_has_entries(&dir) {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("BAT") {
                    return "laptop".to_string();
                }
            }
        }
    }
    "desktop".to_string()
}

pub fn read_meminfo(root: &Path) -> (i32, i32) {
    let body = match std::fs::read_to_string(root.join("proc/meminfo")) {
        Ok(b) => b,
        Err(_) => return (0, 0),
    };
    let (mut total_mb, mut free_mb) = (0i32, 0i32);
    for line in body.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next() else { continue };
        let Some(value) = fields.next() else { continue };
        let kb: i32 = value.parse().unwrap_or(0);
        match name {
            "MemTotal:" => total_mb = kb / 1024,
            "MemAvailable:" => free_mb = kb / 1024,
            _ => {}
        }
    }
    (total_mb, free_mb)
}

pub fn read_iommu_group(root: &Path, slot: &str) -> Option<i32> {
    let link = root
        .join("sys/bus/pci/devices")
        .join(slot)
        .join("iommu_group");
    let target = std::fs::read_link(&link).ok()?;
    let base = target.file_name()?.to_string_lossy();
    base.parse::<i32>().ok()
}

pub fn read_group_members(root: &Path, group: i32) -> Vec<String> {
    let dir = root
        .join("sys/kernel/iommu_groups")
        .join(group.to_string())
        .join("devices");
    let mut members = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            members.push(e.file_name().to_string_lossy().into_owned());
        }
    }
    members.sort();
    members
}

pub fn detect_tooling(root: &Path) -> Tooling {
    Tooling {
        qemu: look_path("qemu-system-x86_64"),
        libvirt: look_path("virsh"),
        ovmf: ovmf_present(root),
        swtpm: look_path("swtpm"),
        looking_glass: look_path("looking-glass-client"),
        kvmfr: kvmfr_present(root),
        hook: hook_installed(root),
    }
}

pub fn ovmf_present(root: &Path) -> bool {
    [
        "usr/share/edk2/x64/OVMF_CODE.4m.fd",
        "usr/share/edk2/x64/OVMF_CODE.fd",
        "usr/share/edk2-ovmf/x64/OVMF_CODE.fd",
        "usr/share/OVMF/OVMF_CODE.fd",
    ]
    .iter()
    .any(|p| file_exists(&root.join(p)))
}

pub fn kvmfr_present(root: &Path) -> bool {
    if file_exists(&root.join("dev/kvmfr0")) || dir_has_entries(&root.join("sys/module/kvmfr")) {
        return true;
    }
    look_path("looking-glass-client")
        && Command::new("modinfo")
            .arg("kvmfr")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
}

pub fn hook_installed(root: &Path) -> bool {
    match std::fs::read_to_string(root.join("etc/libvirt/hooks/qemu")) {
        Ok(b) => b.contains("redku"),
        Err(_) => false,
    }
}

pub fn look_path(name: &str) -> bool {
    look_path_path(name).is_some()
}

/// PATH lookup with an executable-bit check (Go exec.LookPath).
pub fn look_path_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = |p: &Path| -> bool {
        match std::fs::metadata(p) {
            Ok(md) => md.is_file() && md.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    };
    if name.contains('/') {
        let p = PathBuf::from(name);
        return if is_exec(&p) { Some(p) } else { None };
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_exec(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{env_lock, TempDir};
    use std::os::unix::fs::PermissionsExt;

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

    fn base_inputs() -> CapInputs {
        let mut in_ = CapInputs {
            cpu_vendor: "AMD".to_string(),
            cpu_virt: true,
            kvm: true,
            iommu_on: true,
            chassis: "desktop".to_string(),
            ram_total_mb: 32000,
            ram_free_mb: 16000,
            in_libvirt_group: true,
            tooling: Tooling {
                qemu: true,
                libvirt: true,
                ovmf: true,
                swtpm: true,
                looking_glass: true,
                kvmfr: true,
                hook: true,
            },
            ..Default::default()
        };
        in_.records = vec![
            GpuRecord {
                slot: "0000:01:00.0".to_string(),
                class: "discrete".to_string(),
                driver: "nvidia".to_string(),
                vram: 8 << 30,
                connected: 0,
                model: "RTX 4060".to_string(),
                ..Default::default()
            },
            GpuRecord {
                slot: "0000:00:02.0".to_string(),
                class: "integrated".to_string(),
                driver: "amdgpu".to_string(),
                vram: 512 << 20,
                connected: 1,
                model: "Radeon 780M".to_string(),
                ..Default::default()
            },
        ];
        in_.group_of.insert("0000:01:00.0".to_string(), 14);
        in_.group_members.insert(
            14,
            vec!["0000:01:00.0".to_string(), "0000:01:00.1".to_string()],
        );
        in_
    }

    fn level_of<'a>(checks: &'a [Check], _id: &str) -> &'a str {
        checks
            .iter()
            .find(|c| c.id == _id)
            .map(|c| c.level.as_str())
            .unwrap_or("")
    }

    #[test]
    fn verdicts() {
        struct Case {
            name: &'static str,
            mutate: fn(&mut CapInputs),
            want_strategy: &'static str,
            want_verdict: &'static str,
        }
        fn noop(_: &mut CapInputs) {}
        fn laptop(in_: &mut CapInputs) {
            in_.chassis = "laptop".to_string();
        }
        fn laptop_mux(in_: &mut CapInputs) {
            in_.chassis = "laptop".to_string();
            in_.records[0].connected = 1;
            in_.records[1].connected = 0;
        }
        fn desktop_both_display(in_: &mut CapInputs) {
            in_.records[0].connected = 1;
            in_.records[1].connected = 1;
        }
        fn only_dgpu_display(in_: &mut CapInputs) {
            in_.records[0].connected = 1;
            in_.records[1].connected = 0;
        }
        fn single_gpu(in_: &mut CapInputs) {
            in_.records.truncate(1);
        }
        fn no_virt(in_: &mut CapInputs) {
            in_.cpu_virt = false;
        }
        fn intel_iommu_off(in_: &mut CapInputs) {
            in_.cpu_vendor = "Intel".to_string();
            in_.iommu_on = false;
        }
        fn stack_missing(in_: &mut CapInputs) {
            in_.tooling.qemu = false;
            in_.tooling.looking_glass = false;
        }
        fn not_in_group(in_: &mut CapInputs) {
            in_.in_libvirt_group = false;
        }
        let cases = [
            Case {
                name: "desktop dgpu free, stack ready",
                mutate: noop,
                want_strategy: "live-bind",
                want_verdict: "ready",
            },
            Case {
                name: "laptop hybrid, dgpu free",
                mutate: laptop,
                want_strategy: "live-bind",
                want_verdict: "ready",
            },
            Case {
                name: "laptop mux on dgpu",
                mutate: laptop_mux,
                want_strategy: "mux-reboot",
                want_verdict: "needs-reboot",
            },
            Case {
                name: "desktop dgpu drives a monitor, igpu also has one",
                mutate: desktop_both_display,
                want_strategy: "relogin-then-bind",
                want_verdict: "needs-relogin",
            },
            Case {
                name: "desktop, only display is on the dgpu",
                mutate: only_dgpu_display,
                want_strategy: "none",
                want_verdict: "incapable",
            },
            Case {
                name: "single gpu",
                mutate: single_gpu,
                want_strategy: "none",
                want_verdict: "incapable",
            },
            Case {
                name: "no cpu virtualization",
                mutate: no_virt,
                want_strategy: "none",
                want_verdict: "incapable",
            },
            Case {
                name: "intel iommu off is a firmware fix",
                mutate: intel_iommu_off,
                want_strategy: "none",
                want_verdict: "incapable",
            },
            Case {
                name: "stack not installed",
                mutate: stack_missing,
                want_strategy: "live-bind",
                want_verdict: "needs-setup",
            },
            Case {
                name: "stack installed but not yet in libvirt group",
                mutate: not_in_group,
                want_strategy: "live-bind",
                want_verdict: "needs-relogin",
            },
        ];
        for tc in &cases {
            let mut in_ = base_inputs();
            (tc.mutate)(&mut in_);
            let got = build_capability(&in_);
            assert_eq!(got.strategy, tc.want_strategy, "{}", tc.name);
            assert_eq!(got.verdict, tc.want_verdict, "{}", tc.name);
        }
    }

    #[test]
    fn iommu_isolation_and_functions() {
        let mut in_ = base_inputs();
        in_.group_members.insert(
            14,
            vec![
                "0000:01:00.0".to_string(),
                "0000:01:00.1".to_string(),
                "0000:02:00.0".to_string(),
            ],
        );
        let got = build_capability(&in_);
        let pass = got.passthrough.as_ref().expect("passthrough GPU");
        assert!(!pass.group_isolated);
        assert_eq!(
            pass.functions,
            Some(vec!["0000:01:00.0".to_string(), "0000:01:00.1".to_string()])
        );
        // A shared group is a warning, not a hard fail: still launchable.
        assert_eq!(got.verdict, "ready");
        assert_eq!(level_of(&got.checks, "iommu-isolation"), "warn");
    }

    #[test]
    fn host_and_passthrough_selection() {
        let got = build_capability(&base_inputs());
        assert_eq!(
            got.host.as_ref().map(|g| g.slot.as_str()),
            Some("0000:00:02.0")
        );
        assert_eq!(
            got.passthrough.as_ref().map(|g| g.slot.as_str()),
            Some("0000:01:00.0")
        );
    }

    #[test]
    fn sysfs_readers() {
        let root = TempDir::new("hwcaps-sysfs");
        root.write(
            "proc/cpuinfo",
            b"vendor_id\t: AuthenticAMD\nflags\t\t: fpu vme svm lahf_lm\n",
        );
        root.write(
            "proc/meminfo",
            b"MemTotal:       32000000 kB\nMemAvailable:   16000000 kB\n",
        );
        root.write("sys/class/dmi/id/chassis_type", b"10\n");
        root.write("sys/kernel/iommu_groups/14/devices/0000:01:00.0", b"");
        root.write("sys/kernel/iommu_groups/14/devices/0000:01:00.1", b"");
        let dev = root.path().join("sys/bus/pci/devices/0000:01:00.0");
        std::fs::create_dir_all(&dev).unwrap();
        std::os::unix::fs::symlink("/x/kernel/iommu_groups/14", dev.join("iommu_group")).unwrap();
        root.write("dev/kvm", b"");

        assert_eq!(read_cpu_virt(root.path()), ("AMD".to_string(), true));
        assert_eq!(read_meminfo(root.path()), (31250, 15625));
        assert_eq!(read_chassis(root.path()), "laptop");
        assert_eq!(read_iommu_group(root.path(), "0000:01:00.0"), Some(14));
        assert_eq!(read_group_members(root.path(), 14).len(), 2);
        assert!(file_exists(&root.path().join("dev/kvm")));
    }

    #[test]
    fn pretty_model_cases() {
        let cases = [
            (
                "NVIDIA Corporation AD107M [GeForce RTX 4060 Max-Q / Mobile]",
                "GeForce RTX 4060",
            ),
            (
                "Advanced Micro Devices, Inc. [AMD/ATI] Phoenix1",
                "Phoenix1",
            ),
            (
                "Intel Corporation Raptor Lake-S GT1 [UHD Graphics 770]",
                "UHD Graphics 770",
            ),
            (
                "Advanced Micro Devices, Inc. [AMD/ATI] Navi 31 [Radeon RX 7900 XTX]",
                "Radeon RX 7900 XTX",
            ),
            ("GeForce RTX 4060", "GeForce RTX 4060"),
            ("", ""),
        ];
        for (input, want) in cases {
            assert_eq!(pretty_model(input), want, "pretty_model({input:?})");
        }
    }

    fn write_exe(dir: &Path, body: &str) -> PathBuf {
        let bin = dir.join("redku-gpu");
        std::fs::write(&bin, body).unwrap();
        let mut mode = std::fs::metadata(&bin).unwrap().permissions();
        mode.set_mode(0o755);
        std::fs::set_permissions(&bin, mode).unwrap();
        bin
    }

    #[test]
    fn records_from_tool_timeout() {
        let _guard = env_lock();
        let dir = TempDir::new("hwcaps-timeout");
        let bin = write_exe(dir.path(), "#!/bin/sh\nsleep 30\n");
        let _env = EnvVar::set("REDKU_GPU_BIN", bin.to_str().unwrap());
        let old = GPU_DETECT_TIMEOUT_MS.swap(150, Ordering::Relaxed);
        let start = Instant::now();
        let result = gpu_records_from_tool();
        let elapsed = start.elapsed();
        GPU_DETECT_TIMEOUT_MS.store(old, Ordering::Relaxed);
        assert!(result.is_err(), "expected an error when the detector hangs");
        assert!(
            elapsed < Duration::from_secs(5),
            "gpu_records_from_tool blocked for {elapsed:?}"
        );
    }

    #[test]
    fn records_from_tool_rejects_non_json() {
        let _guard = env_lock();
        let dir = TempDir::new("hwcaps-nonjson");
        let bin = write_exe(dir.path(), "#!/bin/sh\necho 'CARD    PCI    CLASS'\n");
        let _env = EnvVar::set("REDKU_GPU_BIN", bin.to_str().unwrap());
        let err = gpu_records_from_tool().unwrap_err();
        assert!(
            err.contains("did not return JSON"),
            "error = {err:?}, want it to flag the out-of-date detector"
        );
    }
}
