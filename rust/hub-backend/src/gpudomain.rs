//! The pure libvirt-domain builder for passthrough VMs, plus the
//! CPU-pinning planner. Mirrors `gpudomain.go`.
//!
//! The generated domain is tuned for near-native passthrough: host-passthrough
//! CPU with vCPU pinning (emulator/iothreads on host-reserved cores), Hyper-V
//! enlightenments + hidden KVM for Windows, virtio disk with cache=none/
//! io=native, the dGPU (and sibling functions) as vfio hostdevs, and the
//! Looking Glass kvmfr shared-memory device. SPICE carries input only. The
//! domain is named redku-<name> so the vfio hook binds.

use std::path::Path;

use super::gputune::read_trim;
use super::hwcaps::{sys_root, Gpu};

/// Everything build_domain_xml needs.
#[derive(Debug, Clone)]
pub struct VmSpec {
    pub domain: String,
    pub mem_mb: i32,
    pub pin: PinPlan,
    pub disk: String,
    pub install_iso: String,
    pub virtio_iso: String,
    pub gpu: Gpu,
    pub kvmfr_mb: i32,
    pub windows: bool,
    pub amd: bool,
}

/// Maps guest vCPUs to host logical CPUs and reserves cores for the
/// emulator/iothreads. vcpus[i] is the host CPU guest vCPU i pins to.
#[derive(Debug, Clone, Default)]
pub struct PinPlan {
    pub vcpus: Vec<i32>,
    pub emulator: String, // host cpuset; "" = unpinned
    pub cores: i32,       // guest topology: physical cores
    pub threads: i32,     // guest topology: threads per core
}

/// The pure planner: reserve the first physical core for the host/emulator
/// and pin the rest to vCPUs, keeping thread siblings together. On a tiny
/// CPU (<2 cores) it reserves nothing.
pub fn build_pin_plan(cores: &[Vec<i32>], want_cores: i32) -> PinPlan {
    if cores.is_empty() {
        return PinPlan {
            vcpus: vec![0, 1],
            cores: 1,
            threads: 2,
            ..Default::default()
        };
    }
    let mut reserved = String::new();
    let mut usable: &[Vec<i32>] = cores;
    if cores.len() >= 2 {
        reserved = cpuset_join(&cores[0]);
        usable = &cores[1..];
    }
    if want_cores > 0 && (want_cores as usize) < usable.len() {
        usable = &usable[..want_cores as usize];
    }
    let mut threads = usable[0].len();
    for c in usable {
        if c.len() < threads {
            threads = c.len();
        }
    }
    if threads < 1 {
        threads = 1;
    }
    let mut vcpus = Vec::new();
    for core in usable {
        vcpus.extend(core.iter().take(threads).copied());
    }
    PinPlan {
        vcpus,
        emulator: reserved,
        cores: usable.len() as i32,
        threads: threads as i32,
    }
}

/// Reads the host's physical cores from sysfs, grouping logical CPUs by
/// their thread-sibling set. Cores are ordered by their lowest CPU id.
/// Root comes from REDKU_SYS_ROOT (this reader's own env name in Go).
pub fn detect_topology() -> Vec<Vec<i32>> {
    let root = sys_root();
    let base = root.join("sys/devices/system/cpu");
    let entries = match std::fs::read_dir(&base) {
        Ok(e) => e.count(),
        Err(_) => return Vec::new(),
    };
    let mut seen: Vec<String> = Vec::new();
    let mut cores: Vec<Vec<i32>> = Vec::new();
    let mut n = 0usize;
    loop {
        let name = format!("cpu{n}");
        if !dir_exists(&base.join(&name)) {
            if n > entries + 8 {
                break;
            }
            n += 1;
            continue;
        }
        let sibs_raw = read_trim(&base.join(&name).join("topology/thread_siblings_list"));
        if sibs_raw.is_empty() {
            n += 1;
            continue;
        }
        if seen.iter().any(|s| s == &sibs_raw) {
            n += 1;
            continue;
        }
        seen.push(sibs_raw.clone());
        let sibs = parse_cpu_list(&sibs_raw);
        if !sibs.is_empty() {
            cores.push(sibs);
        }
        n += 1;
    }
    cores
}

/// Renders the tuned libvirt domain. Pure: same spec, same bytes.
pub fn build_domain_xml(s: &VmSpec) -> String {
    let mut b = String::new();
    let mut p = |text: String| b.push_str(&text);

    p("<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>\n".to_string());
    p(format!("  <name>{}</name>\n", s.domain));
    p(format!("  <memory unit='MiB'>{}</memory>\n", s.mem_mb));
    p(format!(
        "  <currentMemory unit='MiB'>{}</currentMemory>\n",
        s.mem_mb
    ));

    p(format!(
        "  <vcpu placement='static'>{}</vcpu>\n",
        s.pin.vcpus.len()
    ));
    p("  <cputune>\n".to_string());
    for (i, host) in s.pin.vcpus.iter().enumerate() {
        p(format!("    <vcpupin vcpu='{i}' cpuset='{host}'/>\n"));
    }
    if !s.pin.emulator.is_empty() {
        p(format!("    <emulatorpin cpuset='{}'/>\n", s.pin.emulator));
    }
    p("  </cputune>\n".to_string());

    // UEFI via firmware auto-select; secure boot off so it always boots
    // without key enrollment. TPM below satisfies Windows 11.
    p("  <os firmware='efi'>\n".to_string());
    p("    <type arch='x86_64' machine='q35'>hvm</type>\n".to_string());
    p("    <firmware>\n      <feature enabled='no' name='enrolled-keys'/>\n      <feature enabled='no' name='secure-boot'/>\n    </firmware>\n".to_string());
    p("    <boot dev='cdrom'/>\n    <boot dev='hd'/>\n".to_string());
    p("  </os>\n".to_string());

    p("  <features>\n    <acpi/>\n    <apic/>\n".to_string());
    if s.windows {
        p("    <hyperv mode='custom'>\n".to_string());
        p("      <relaxed state='on'/>\n      <vapic state='on'/>\n      <spinlocks state='on' retries='8191'/>\n".to_string());
        p(
            "      <vpindex state='on'/>\n      <runtime state='on'/>\n      <synic state='on'/>\n"
                .to_string(),
        );
        p("      <stimer state='on'/>\n      <reset state='on'/>\n      <frequencies state='on'/>\n".to_string());
        p("      <tlbflush state='on'/>\n      <ipi state='on'/>\n      <vendor_id state='on' value='ryokuvm'/>\n".to_string());
        p("    </hyperv>\n".to_string());
        p("    <kvm>\n      <hidden state='on'/>\n    </kvm>\n".to_string());
        p("    <vmport state='off'/>\n".to_string());
    }
    p("    <ioapic driver='kvm'/>\n".to_string());
    p("  </features>\n".to_string());

    p("  <cpu mode='host-passthrough' check='none' migratable='off'>\n".to_string());
    p(format!(
        "    <topology sockets='1' dies='1' cores='{}' threads='{}'/>\n",
        s.pin.cores, s.pin.threads
    ));
    if s.amd && s.pin.threads > 1 {
        p("    <feature policy='require' name='topoext'/>\n".to_string());
    }
    p("  </cpu>\n".to_string());

    if s.windows {
        p("  <clock offset='localtime'>\n".to_string());
        p("    <timer name='rtc' tickpolicy='catchup'/>\n    <timer name='pit' tickpolicy='delay'/>\n".to_string());
        p("    <timer name='hpet' present='no'/>\n    <timer name='hypervclock' present='yes'/>\n".to_string());
        p("  </clock>\n".to_string());
    } else {
        p("  <clock offset='utc'/>\n".to_string());
    }

    p("  <on_poweroff>destroy</on_poweroff>\n  <on_reboot>restart</on_reboot>\n  <on_crash>destroy</on_crash>\n".to_string());

    p("  <devices>\n".to_string());
    p("    <emulator>/usr/bin/qemu-system-x86_64</emulator>\n".to_string());
    // virtio system disk, tuned for passthrough throughput.
    p("    <disk type='file' device='disk'>\n".to_string());
    p(
        "      <driver name='qemu' type='qcow2' cache='none' io='native' discard='unmap'/>\n"
            .to_string(),
    );
    p(format!("      <source file='{}'/>\n", s.disk));
    p("      <target dev='vda' bus='virtio'/>\n".to_string());
    p("    </disk>\n".to_string());
    // install media + the virtio driver CD (so a Windows install sees the disk).
    p(format!(
        "    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='{}'/>\n      <target dev='sda' bus='sata'/>\n      <readonly/>\n    </disk>\n",
        s.install_iso
    ));
    if !s.virtio_iso.is_empty() {
        p(format!(
            "    <disk type='file' device='cdrom'>\n      <driver name='qemu' type='raw'/>\n      <source file='{}'/>\n      <target dev='sdb' bus='sata'/>\n      <readonly/>\n    </disk>\n",
            s.virtio_iso
        ));
    }
    // the dGPU and its sibling functions as vfio hostdevs. managed no: the
    // Redku libvirt hook binds them to vfio-pci on start and back on stop.
    for fun in hostdev_functions(&s.gpu) {
        p(format!(
            "    <hostdev mode='subsystem' type='pci' managed='no'>\n      <source>\n        {}\n      </source>\n    </hostdev>\n",
            pci_source_address(&fun)
        ));
    }
    // SPICE for input/clipboard, with a small emulated display so the OS and
    // drivers install before the Looking Glass host app takes over the dGPU.
    p("    <graphics type='spice' autoport='yes'>\n      <listen type='address' address='127.0.0.1'/>\n      <gl enable='no'/>\n    </graphics>\n".to_string());
    p("    <video>\n      <model type='virtio' heads='1'/>\n    </video>\n".to_string());
    p(
        "    <input type='tablet' bus='usb'/>\n    <input type='keyboard' bus='usb'/>\n"
            .to_string(),
    );
    p("    <interface type='network'>\n      <source network='default'/>\n      <model type='virtio'/>\n    </interface>\n".to_string());
    p(
        "    <tpm model='tpm-crb'>\n      <backend type='emulator' version='2.0'/>\n    </tpm>\n"
            .to_string(),
    );
    // balloon off: a passthrough guest wants its RAM fixed, not reclaimable.
    p("    <memballoon model='none'/>\n".to_string());
    p("  </devices>\n".to_string());

    // Looking Glass shared memory via kvmfr, wired through the qemu namespace.
    let size = s.kvmfr_mb * 1024 * 1024;
    p("  <qemu:commandline>\n".to_string());
    p("    <qemu:arg value='-device'/>\n    <qemu:arg value='ivshmem-plain,id=shmem0,memdev=looking-glass'/>\n".to_string());
    p(format!(
        "    <qemu:arg value='-object'/>\n    <qemu:arg value='memory-backend-file,id=looking-glass,mem-path=/dev/kvmfr0,size={size},share=yes'/>\n"
    ));
    p("  </qemu:commandline>\n".to_string());
    p("</domain>\n".to_string());
    b
}

/// The PCI functions to pass: the sibling list when present, else the slot.
pub fn hostdev_functions(g: &Gpu) -> Vec<String> {
    if let Some(fns) = &g.functions {
        if !fns.is_empty() {
            return fns.clone();
        }
    }
    if !g.slot.is_empty() {
        return vec![g.slot.clone()];
    }
    Vec::new()
}

/// Turns "0000:01:00.0" into a libvirt <address> element.
pub fn pci_source_address(slot: &str) -> String {
    let (dom, bus, dev, fun) = parse_pci_slot(slot);
    format!("<address domain='0x{dom}' bus='0x{bus}' slot='0x{dev}' function='0x{fun}'/>")
}

/// Splits "0000:01:00.0" into domain, bus, slot, function (hex, no 0x).
/// Tolerates a missing domain ("01:00.0" -> domain 0000).
pub fn parse_pci_slot(slot: &str) -> (String, String, String, String) {
    let mut dom = "0000".to_string();
    let mut rest = slot.to_string();
    let parts: Vec<&str> = slot.split(':').collect();
    if parts.len() == 3 {
        dom = parts[0].to_string();
        rest = format!("{}:{}", parts[1], parts[2]);
    }
    let mut bus = String::new();
    if let Some(pos) = rest.find(':') {
        bus = rest[..pos].to_string();
        rest = rest[pos + 1..].to_string();
    }
    let mut dev = rest.clone();
    let mut fun = "0".to_string();
    if let Some(pos) = rest.find('.') {
        dev = rest[..pos].to_string();
        fun = rest[pos + 1..].to_string();
    }
    (dom, bus, dev, fun)
}

/// Renders a cpu-id list as a libvirt cpuset ("0,8").
pub fn cpuset_join(cpus: &[i32]) -> String {
    cpus.iter()
        .map(|c| c.to_string())
        .collect::<Vec<String>>()
        .join(",")
}

/// Expands a sysfs cpu list ("0-1", "0,8", "0-3,8-11") to ids.
pub fn parse_cpu_list(s: &str) -> Vec<i32> {
    let mut out = Vec::new();
    for tok in s.split(',') {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        if let Some(pos) = tok.find('-') {
            let lo = tok[..pos].trim();
            let hi = tok[pos + 1..].trim();
            if let (Ok(a), Ok(z)) = (lo.parse::<i32>(), hi.parse::<i32>()) {
                let mut v = a;
                while v <= z {
                    out.push(v);
                    v += 1;
                }
            }
            continue;
        }
        if let Ok(v) = tok.parse::<i32>() {
            out.push(v);
        }
    }
    out
}

pub fn dir_exists(p: &Path) -> bool {
    p.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::hwcaps::Gpu;

    fn sample_gpu() -> Gpu {
        Gpu {
            slot: "0000:01:00.0".to_string(),
            model: String::new(),
            driver: String::new(),
            class: String::new(),
            vram_mb: 0,
            iommu_group: -1,
            drives_display: false,
            group_isolated: false,
            functions: Some(vec!["0000:01:00.0".to_string(), "0000:01:00.1".to_string()]),
        }
    }

    fn sample_spec(windows: bool) -> VmSpec {
        VmSpec {
            domain: "redku-win11".to_string(),
            mem_mb: 16384,
            pin: build_pin_plan(
                &[(0, 1), (2, 3), (4, 5), (6, 7)]
                    .iter()
                    .map(|(a, b)| vec![*a, *b])
                    .collect::<Vec<_>>(),
                0,
            ),
            disk: "/home/nero/.local/share/redku/vm/win11/disk.qcow2".to_string(),
            install_iso: "/tmp/win11.iso".to_string(),
            virtio_iso: "/usr/share/virtio-win/virtio-win.iso".to_string(),
            gpu: sample_gpu(),
            kvmfr_mb: 128,
            windows,
            amd: true,
        }
    }

    #[test]
    fn pin_plan_reserves_first_core() {
        let cores = vec![vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7]];
        let p = build_pin_plan(&cores, 0);
        assert_eq!(p.emulator, "0,1");
        assert_eq!(p.vcpus, vec![2, 3, 4, 5, 6, 7]);
        assert_eq!((p.cores, p.threads), (3, 2));
    }

    #[test]
    fn pin_plan_core_cap() {
        let cores = vec![vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7]];
        let p = build_pin_plan(&cores, 2);
        assert_eq!(p.cores, 2);
        assert_eq!(p.vcpus.len(), 4);
    }

    #[test]
    fn pin_plan_tiny_cpu() {
        let p = build_pin_plan(&[vec![0, 1]], 0);
        assert_eq!(p.emulator, "");
        assert_eq!(p.vcpus.len(), 2);
        assert_eq!(p.cores, 1);
    }

    #[test]
    fn domain_xml_well_formed_shape() {
        let xml = build_domain_xml(&sample_spec(true));
        assert!(
            xml.starts_with("<domain "),
            "generated domain missing root:\n{xml}"
        );
        assert!(
            xml.ends_with("</domain>\n"),
            "generated domain not closed:\n{xml}"
        );
        // Manual balance asserts stand in for Go's XML decoder walk.
        assert_eq!(xml.matches("<hostdev ").count(), 2, "{xml}");
        assert_eq!(xml.matches("</hostdev>").count(), 2, "{xml}");
        assert_eq!(xml.matches("<disk ").count(), 3, "{xml}");
        assert_eq!(xml.matches("</disk>").count(), 3, "{xml}");
        assert_eq!(xml.matches("<vcpupin ").count(), 6, "{xml}");
        for tag in [
            "domain",
            "os",
            "features",
            "cpu",
            "devices",
            "cputune",
            "qemu:commandline",
        ] {
            assert!(xml.contains(&format!("<{tag}")), "missing <{tag}>:\n{xml}");
            assert!(
                xml.contains(&format!("</{tag}>")),
                "missing </{tag}>:\n{xml}"
            );
        }
    }

    #[test]
    fn domain_xml_windows() {
        let x = build_domain_xml(&sample_spec(true));
        for s in [
            "<name>redku-win11</name>",
            "mode='host-passthrough'",
            "<hyperv mode='custom'>",
            "<hidden state='on'/>",
            "function='0x0'",
            "function='0x1'",
            "managed='no'",
            "mem-path=/dev/kvmfr0,size=134217728,share=yes",
            "<tpm model='tpm-crb'>",
            "name='secure-boot'",
            "<feature policy='require' name='topoext'/>",
        ] {
            assert!(x.contains(s), "windows domain missing {s:?}\n{x}");
        }
        assert!(x.contains("enabled='no' name='secure-boot'"));
    }

    #[test]
    fn domain_xml_linux_has_no_hyperv() {
        let mut spec = sample_spec(true);
        spec.windows = false;
        spec.amd = false;
        let x = build_domain_xml(&spec);
        assert!(
            !x.contains("<hyperv"),
            "a Linux guest must not carry Hyper-V enlightenments"
        );
        assert!(!x.contains("topoext"), "topoext must be gated on AMD hosts");
        assert!(
            x.contains("<clock offset='utc'/>"),
            "a Linux guest should use a UTC clock"
        );
    }

    #[test]
    fn parse_pci_slot_cases() {
        let cases = [
            ("0000:01:00.0", "0000", "01", "00", "0"),
            ("0000:65:00.1", "0000", "65", "00", "1"),
            ("01:00.0", "0000", "01", "00", "0"),
        ];
        for (input, dom, bus, dev, fun) in cases {
            assert_eq!(
                parse_pci_slot(input),
                (
                    dom.to_string(),
                    bus.to_string(),
                    dev.to_string(),
                    fun.to_string()
                ),
                "parse_pci_slot({input:?})"
            );
        }
    }

    #[test]
    fn parse_cpu_list_cases() {
        assert_eq!(parse_cpu_list("0-3,8-11"), vec![0, 1, 2, 3, 8, 9, 10, 11]);
    }
}
