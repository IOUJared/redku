//! GRUB snapshot-menu paths and entry ids shared by the boot guard,
//! mirroring the path helpers of `ryoku/cli/internal/updater/bootmenu.go`.
//! The `boot-menu` command itself lands with its own slice.

use std::fs;
use std::path::PathBuf;

/// The GRUB menu id holding the snapshot look entries.
pub const SNAPSHOT_MENU_ID: &str = "redku-snapshots";

/// The generated GRUB snapshot menu file under `boot_dir`.
pub fn snapshot_menu_cfg(boot_dir: &str) -> String {
    PathBuf::from(boot_dir)
        .join("grub2")
        .join("redku-snapshots.cfg")
        .to_string_lossy()
        .into_owned()
}

/// The GRUB id of a snapshot's look entry; `grub2-reboot` takes it as
/// "<menu>><entry>".
pub fn snapshot_entry_id(num: &str) -> String {
    format!("{SNAPSHOT_MENU_ID}>redku-snapshot-{num}")
}

/// The file's contents, or "" when it cannot be read.
pub fn read_text(path: &str) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Command as ProcCommand;
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use crate::sys;
use crate::updater::bootguard::{write_notice_at, BootNotice};
use crate::updater::Hooks;

const SNAPSHOT_DRACUT_MOD: &str = "redku-snapshot";
// what a new kernel copy must leave free on /boot, so a Fedora kernel
// update still fits after it.
const BOOT_HEADROOM: u64 = 300 << 20;
const RESTORED_ENTRY_ID: &str = "redku-restored";
// where the look boot's initramfs hook mounts the snapshot it shows.
const PREVIEW_LOWER: &str = "/run/redku/preview/lower";
// a set-aside root is deleted this long after a restore; the newest one
// is always kept. Seconds in 14 days.
const BROKEN_ROOT_KEEP_SECS: i64 = 14 * 24 * 3600;
// restoredFlag lives inside the root subvolume, so only the restored root
// sees it.
const RESTORED_FLAG: &str = "/etc/redku/snapshot-restored";

/// Paths the menu reads and writes (Go's package vars, so tests can point
/// them at a scratch tree).
#[derive(Debug, Clone)]
pub struct BootMenuPaths {
    pub boot_dir: String,
    pub snapshots_dir: String,
    pub modules_dir: String,
    pub bls_dir: String,
    pub kernel_cmdline: String,
    pub proc_cmdline: String,
    pub mount_info: String,
    pub dracut_module_dir: String,
    pub dracut_version_file: String,
    pub fstab_file: String,
    pub notice_file: String,
    pub boot_ok_dir: String,
}

impl BootMenuPaths {
    pub fn production() -> BootMenuPaths {
        BootMenuPaths {
            boot_dir: "/boot".to_string(),
            snapshots_dir: "/.snapshots".to_string(),
            modules_dir: "/usr/lib/modules".to_string(),
            bls_dir: "/boot/loader/entries".to_string(),
            kernel_cmdline: "/etc/kernel/cmdline".to_string(),
            proc_cmdline: "/proc/cmdline".to_string(),
            mount_info: "/proc/self/mountinfo".to_string(),
            dracut_module_dir: "/usr/lib/dracut/modules.d/90redku-snapshot".to_string(),
            dracut_version_file: "/usr/lib/dracut/dracut-version.sh".to_string(),
            fstab_file: "/etc/fstab".to_string(),
            notice_file: "/var/lib/redku/boot/notice.json".to_string(),
            boot_ok_dir: "/var/lib/redku/boot".to_string(),
        }
    }
}

pub fn snapshot_kernel_dir(boot_dir: &str) -> String {
    PathBuf::from(boot_dir)
        .join("redku")
        .join("snapshots")
        .to_string_lossy()
        .into_owned()
}

/// `redku boot-menu`, run as root by the snapshot units.
pub fn boot_menu(args: &[String], hooks: &Hooks, paths: &BootMenuPaths) -> Result<(), String> {
    if (hooks.euid)() != 0 {
        return Err(redku_i18n::tf(
            "redku boot-menu runs as root (sudo redku boot-menu %s)",
            &[&args.join(" ")],
        ));
    }
    if args.len() == 1 {
        match args[0].as_str() {
            "sync" => {
                // the path unit fires as soon as snapper starts a snapshot,
                // and systemd does not restart a unit that is still
                // running, so go again until /.snapshots holds still.
                loop {
                    let before = mod_time(&paths.snapshots_dir);
                    sync_snapshot_menu(paths)?;
                    if mod_time(&paths.snapshots_dir) == before {
                        return Ok(());
                    }
                }
            }
            "restore" => return restore_snapshot(paths),
            "restored" => return snapshot_restored(paths),
            _ => {}
        }
    }
    Err(redku_i18n::t("usage: redku boot-menu sync|restore|restored").to_string())
}

/// One snapper snapshot as the menu shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BootSnapshot {
    pub num: String,
    pub kind: String,
    pub date: String,
    pub description: String,
    kver: String,
}

/// What every entry shares: where /boot is for GRUB, the kernel options,
/// and the btrfs subvolume names the cmdlines use.
#[derive(Debug, Clone, Default)]
pub(crate) struct MenuLayout {
    boot_uuid: String,
    // bootPrefix is where /boot sits inside its filesystem as GRUB sees it.
    boot_prefix: String,
    options: String,
    rootflags: Vec<String>,
    root_subvol: String,
    snap_subvol: String,
}

fn sync_snapshot_menu(paths: &BootMenuPaths) -> Result<(), String> {
    let layout = match read_menu_layout(paths) {
        Ok(layout) => layout,
        Err(err) => {
            println!("{}", redku_i18n::tf("boot menu: %v", &[&err]));
            return Ok(());
        }
    };
    let mut listed: Vec<BootSnapshot> = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut fingerprint: Option<String> = None;
    for snapshot in read_boot_snapshots(&paths.snapshots_dir) {
        if snapshot.kver.is_empty() {
            continue;
        }
        let inputs = fingerprint.get_or_insert_with(|| {
            dracut_fingerprint(&[
                paths.dracut_module_dir.clone(),
                paths.dracut_version_file.clone(),
            ])
        });
        if let Err(err) = ensure_snapshot_kernel(&snapshot.kver, inputs, paths) {
            println!(
                "{}",
                redku_i18n::tf(
                    "boot menu: snapshot %s left out: %v",
                    &[&snapshot.num, &err]
                )
            );
            continue;
        }
        used.insert(snapshot.kver.clone());
        listed.push(snapshot);
    }
    sys::write_file_atomic(
        &snapshot_menu_cfg(&paths.boot_dir),
        &render_snapshot_menu(&listed, &layout),
        0o644,
    )?;
    prune_snapshot_kernels(&used, paths);
    prune_broken_roots(&layout.root_subvol, paths);
    println!(
        "{}",
        redku_i18n::tf(
            "boot menu: %d snapshot(s) in the Redku snapshots menu",
            &[&listed.len()]
        )
    );
    Ok(())
}

// readMenuLayout gathers the facts the entries need and refuses a layout
// the restore cannot serve.
fn read_menu_layout(paths: &BootMenuPaths) -> Result<MenuLayout, String> {
    let mounts = parse_mount_info(&read_text(&paths.mount_info));
    let Some(boot) = mounts.get(&paths.boot_dir) else {
        return Err(redku_i18n::t(
            "/boot is not a separate filesystem; snapshots are not bootable",
        )
        .to_string());
    };
    let Some(root) = mounts.get("/") else {
        return Err(redku_i18n::t("/ is not btrfs; no snapshots to boot").to_string());
    };
    if root.fstype != "btrfs" {
        return Err(redku_i18n::t("/ is not btrfs; no snapshots to boot").to_string());
    }
    let Some(snaps) = mounts.get(&paths.snapshots_dir) else {
        return Err(redku_i18n::tf(
            "%s is not mounted from its own top-level btrfs subvolume; snapshots are not bootable (redku doctor moves it there)",
            &[&paths.snapshots_dir],
        ));
    };
    if snaps.fstype != "btrfs" {
        return Err(redku_i18n::tf(
            "%s is not mounted from its own top-level btrfs subvolume; snapshots are not bootable (redku doctor moves it there)",
            &[&paths.snapshots_dir],
        ));
    }
    let mut layout = MenuLayout {
        root_subvol: root.root.trim_matches('/').to_string(),
        snap_subvol: snaps.root.trim_matches('/').to_string(),
        ..MenuLayout::default()
    };
    if layout.root_subvol.is_empty()
        || layout.root_subvol.contains('/')
        || layout
            .snap_subvol
            .starts_with(&format!("{}/", layout.root_subvol))
    {
        return Err(redku_i18n::t(
            "the snapshots live inside the root subvolume; a restore cannot replace it",
        )
        .to_string());
    }
    layout.boot_uuid = block_uuid(&boot.source)?;
    layout.boot_prefix = grub_boot_prefix(boot);
    let (options, rootflags) = base_snapshot_options(&base_cmdline(paths));
    layout.options = options;
    layout.rootflags = rootflags;
    if !format!(" {} ", layout.options).contains(" root=") {
        return Err(redku_i18n::t("no root= in the kernel command line").to_string());
    }
    Ok(layout)
}

fn base_cmdline(paths: &BootMenuPaths) -> String {
    let base = read_text(&paths.kernel_cmdline);
    let base = base.trim();
    if !base.is_empty() {
        return base.to_string();
    }
    read_text(&paths.proc_cmdline).trim().to_string()
}

fn grub_boot_prefix(boot: &MountEntry) -> String {
    if boot.fstype != "btrfs" {
        return String::new();
    }
    boot.root.trim_end_matches('/').to_string()
}

fn block_uuid(dev: &str) -> Result<String, String> {
    // Go: RunOut blkid; Err unless the trimmed output is non-empty.
    match sys::run_out("blkid", &["-s", "UUID", "-o", "value", dev]) {
        Ok(out) if !out.trim().is_empty() => Ok(out.trim().to_string()),
        _ => Err(redku_i18n::tf("no filesystem UUID for /boot (%s)", &[&dev])),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MountEntry {
    pub root: String,
    pub fstype: String,
    pub source: String,
}

// parseMountInfo maps each mount point to its btrfs subvolume path (the
// mountinfo root field), filesystem type and source device.
pub(crate) fn parse_mount_info(text: &str) -> HashMap<String, MountEntry> {
    let mut out: HashMap<String, MountEntry> = HashMap::new();
    for line in text.split('\n') {
        let Some((pre, post)) = line.split_once(" - ") else {
            continue;
        };
        let f: Vec<&str> = pre.split_whitespace().collect();
        let g: Vec<&str> = post.split_whitespace().collect();
        if f.len() < 5 || g.len() < 2 {
            continue;
        }
        out.insert(
            f[4].to_string(),
            MountEntry {
                root: f[3].to_string(),
                fstype: g[0].to_string(),
                source: g[1].to_string(),
            },
        );
    }
    out
}

// baseSnapshotOptions splits a kernel command line into the options every
// entry repeats and the rootflags besides subvol=.
pub(crate) fn base_snapshot_options(cmdline: &str) -> (String, Vec<String>) {
    let mut keep: Vec<&str> = Vec::new();
    let mut rootflags: Vec<String> = Vec::new();
    for tok in cmdline.split_whitespace() {
        if tok == "ro"
            || tok == "rw"
            || tok.starts_with("BOOT_IMAGE=")
            || tok.starts_with("systemd.unit=")
            || tok.starts_with("rd.redku.")
        {
            continue;
        }
        if let Some(flags) = tok.strip_prefix("rootflags=") {
            for opt in flags.split(',') {
                if !opt.is_empty() && !opt.starts_with("subvol=") && !opt.starts_with("subvolid=") {
                    rootflags.push(opt.to_string());
                }
            }
            continue;
        }
        keep.push(tok);
    }
    (keep.join(" "), rootflags)
}

impl MenuLayout {
    fn entry_options(&self, subvol: &str, arg: &str) -> String {
        let mut flags: Vec<String> = vec![format!("subvol={subvol}")];
        flags.extend(self.rootflags.iter().cloned());
        format!("{} ro rootflags={} {}", self.options, flags.join(","), arg)
            .trim()
            .to_string()
    }
}

// readBootSnapshots lists the snapshots newest first, each with the
// newest kernel version its root carries.
pub(crate) fn read_boot_snapshots(dir: &str) -> Vec<BootSnapshot> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<BootSnapshot> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.parse::<i64>().is_err() || name == "0" {
            continue;
        }
        let info_path = PathBuf::from(dir).join(&name).join("info.xml");
        let Ok(raw) = fs::read_to_string(&info_path) else {
            continue;
        };
        let snapshot = BootSnapshot {
            num: xml_field(&raw, "num"),
            kind: xml_field(&raw, "type"),
            date: xml_field(&raw, "date"),
            description: xml_field(&raw, "description"),
            kver: String::new(),
        };
        if snapshot.num != name {
            continue;
        }
        let mut snapshot = snapshot;
        snapshot.kver = newest_kernel(
            &PathBuf::from(dir)
                .join(&name)
                .join("snapshot/usr/lib/modules")
                .to_string_lossy(),
        );
        out.push(snapshot);
    }
    out.sort_by(|a, b| {
        let an: i64 = a.num.parse().unwrap_or(0);
        let bn: i64 = b.num.parse().unwrap_or(0);
        bn.cmp(&an)
    });
    out
}

fn xml_field(body: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let Some(start) = body.find(&open) else {
        return String::new();
    };
    let rest = &body[start + open.len()..];
    let Some(end) = rest.find(&close) else {
        return String::new();
    };
    xml_unescape(&rest[..end])
}

fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let semi = text[i..].find(';').map(|off| i + off);
            if let Some(semi) = semi {
                let entity = &text[i + 1..semi];
                let replacement = match entity {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" => Some("'"),
                    _ => None,
                };
                if let Some(rep) = replacement {
                    out.push_str(rep);
                    i = semi + 1;
                    continue;
                }
            }
        }
        // copy one UTF-8 char
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&text[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else {
        2
    }
}

// newestKernel is the highest kernel version under a modules directory
// that has its vmlinuz.
fn newest_kernel(dir: &str) -> String {
    let Ok(entries) = fs::read_dir(dir) else {
        return String::new();
    };
    let mut best = String::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !sys::exists(
            &PathBuf::from(dir)
                .join(&name)
                .join("vmlinuz")
                .to_string_lossy(),
        ) {
            continue;
        }
        if best.is_empty() || compare_versions(&name, &best) > 0 {
            best = name;
        }
    }
    best
}

// compareVersions orders kernel versions the way rpm does for the cases
// Fedora produces: runs of digits compare as numbers, anything else as
// text.
pub(crate) fn compare_versions(a: &str, b: &str) -> i32 {
    fn split(s: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut rest = s;
        while !rest.is_empty() {
            let digit = rest.as_bytes()[0].is_ascii_digit();
            let mut i = 0;
            while i < rest.len() && rest.as_bytes()[i].is_ascii_digit() == digit {
                i += 1;
            }
            parts.push(rest[..i].to_string());
            rest = &rest[i..];
        }
        parts
    }
    let pa = split(a);
    let pb = split(b);
    for i in 0..pa.len().min(pb.len()) {
        let x: Result<i64, _> = pa[i].parse();
        let y: Result<i64, _> = pb[i].parse();
        match (x, y) {
            (Ok(x), Ok(y)) if x != y => {
                return if x < y { -1 } else { 1 };
            }
            (Ok(_), Ok(_)) => continue,
            _ => {
                if pa[i] != pb[i] {
                    return match pa[i].cmp(&pb[i]) {
                        std::cmp::Ordering::Less => -1,
                        std::cmp::Ordering::Greater => 1,
                        std::cmp::Ordering::Equal => 0,
                    };
                }
            }
        }
    }
    pa.len() as i32 - pb.len() as i32
}

// ensureSnapshotKernel keeps a bootable copy of kver on /boot, rebuilt
// when what dracut builds it from changed.
fn ensure_snapshot_kernel(kver: &str, inputs: &str, paths: &BootMenuPaths) -> Result<(), String> {
    let dir = PathBuf::from(snapshot_kernel_dir(&paths.boot_dir)).join(kver);
    let dir_str = dir.to_string_lossy().into_owned();
    let stamp = dir.join("dracut-inputs");
    let src = PathBuf::from(&paths.modules_dir)
        .join(kver)
        .join("vmlinuz")
        .to_string_lossy()
        .into_owned();
    let have = sys::exists(&dir.join("vmlinuz").to_string_lossy())
        && sys::exists(&dir.join("initramfs.img").to_string_lossy());
    let installed = sys::exists(&src);
    if have && (!installed || read_text(&stamp.to_string_lossy()).trim() == inputs) {
        return Ok(());
    }
    if !installed {
        return Err(redku_i18n::tf(
            "kernel %s is no longer installed and has no copy on /boot",
            &[&kver],
        ));
    }
    if let Err(err) = build_snapshot_kernel(kver, &src, &dir_str, paths) {
        if have {
            println!(
                "{}",
                redku_i18n::tf(
                    "boot menu: kept the copy of kernel %s as it was, rebuilding it failed: %v",
                    &[&kver, &err]
                )
            );
            return Ok(());
        }
        return Err(err);
    }
    let _ = sys::write_file(&stamp.to_string_lossy(), &format!("{inputs}\n"), 0o644);
    Ok(())
}

// buildSnapshotKernel writes kver's vmlinuz and a fresh initramfs into
// dir beside whatever copy is there, and swaps them in once both built.
fn build_snapshot_kernel(
    kver: &str,
    src: &str,
    dir: &str,
    paths: &BootMenuPaths,
) -> Result<(), String> {
    let vmlinuz_new = format!("{dir}/vmlinuz.new");
    let initrd_new = format!("{dir}/initramfs.img.new");
    let result = build_snapshot_kernel_inner(kver, src, dir, paths, &vmlinuz_new, &initrd_new);
    let _ = fs::remove_file(&vmlinuz_new);
    let _ = fs::remove_file(&initrd_new);
    result
}

fn build_snapshot_kernel_inner(
    kver: &str,
    src: &str,
    dir: &str,
    paths: &BootMenuPaths,
    vmlinuz_new: &str,
    initrd_new: &str,
) -> Result<(), String> {
    if let (free, true) = sys::free_bytes(&paths.boot_dir) {
        let need = file_size(src)
            + file_size(&format!("{}/initramfs-{kver}.img", paths.boot_dir))
            + BOOT_HEADROOM;
        if free < need {
            return Err(redku_i18n::tf(
                "/boot has %d MiB free, too little for a copy of kernel %s",
                &[&(free >> 20), &kver],
            ));
        }
    }
    sys::make_dir_all_0755(Path::new(dir))?;
    sys::copy_file(src, vmlinuz_new)?;
    let status = ProcCommand::new("dracut")
        .args([
            "--quiet",
            "--force",
            "--add",
            SNAPSHOT_DRACUT_MOD,
            "--kver",
            kver,
            initrd_new,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .status();
    match status {
        Ok(s) if s.success() => {}
        Ok(s) => {
            return Err(redku_i18n::tf(
                "building the initramfs for %s: %v",
                &[&kver, &exit_status_string(&s)],
            ));
        }
        Err(err) => {
            return Err(redku_i18n::tf(
                "building the initramfs for %s: %v",
                &[&kver, &err.to_string()],
            ));
        }
    }
    let vmlinuz = format!("{dir}/vmlinuz");
    let initrd = format!("{dir}/initramfs.img");
    fs::rename(vmlinuz_new, &vmlinuz).map_err(|e| e.to_string())?;
    fs::rename(initrd_new, &initrd).map_err(|e| e.to_string())
}

fn exit_status_string(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => "signal".to_string(),
    }
}

// dracutFingerprint hashes the contents of every file under paths.
fn dracut_fingerprint(roots: &[String]) -> String {
    let mut hasher = Sha256::new();
    for root in roots {
        fingerprint_walk(Path::new(root), &mut hasher);
    }
    format!("{:x}", hasher.finalize())
}

fn fingerprint_walk(dir: &Path, hasher: &mut Sha256) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            fingerprint_walk(&path, hasher);
            continue;
        }
        if let Ok(body) = fs::read(&path) {
            hasher.update(format!("{} {}\n", path.to_string_lossy(), body.len()).as_bytes());
            hasher.update(&body);
        }
    }
}

fn mod_time(path: &str) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn file_size(path: &str) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

// snapshotsListed reports whether the last sync put any snapshot in the
// menu: a kernel copy exists exactly while a listed snapshot boots it.
#[allow(dead_code)] // used by the update slice's status
pub(crate) fn snapshots_listed(paths: &BootMenuPaths) -> bool {
    let kernel_dir = snapshot_kernel_dir(&paths.boot_dir);
    let Ok(entries) = fs::read_dir(&kernel_dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        sys::exists(
            &PathBuf::from(&kernel_dir)
                .join(entry.file_name())
                .join("initramfs.img")
                .to_string_lossy(),
        )
    })
}

// pruneSnapshotKernels drops the copies no listed snapshot boots.
fn prune_snapshot_kernels(used: &HashSet<String>, paths: &BootMenuPaths) {
    let kernel_dir = snapshot_kernel_dir(&paths.boot_dir);
    let Ok(entries) = fs::read_dir(&kernel_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !used.contains(&name) {
            let _ = fs::remove_dir_all(PathBuf::from(&kernel_dir).join(&name));
        }
    }
}

// renderSnapshotMenu is the whole redku-snapshots.cfg.
pub(crate) fn render_snapshot_menu(snaps: &[BootSnapshot], layout: &MenuLayout) -> String {
    let mut out =
        String::from("# Written by `redku boot-menu sync` after every snapshot; edits are lost.\n");
    if snaps.is_empty() {
        return out;
    }
    out.push_str(&format!(
        "submenu 'Redku snapshots' --id {SNAPSHOT_MENU_ID} {{\n"
    ));
    for snapshot in snaps {
        let snap = format!("{}/{}/snapshot", layout.snap_subvol, snapshot.num);
        out.push_str(&format!(
            "  menuentry '{}' --id redku-snapshot-{} {{\n",
            grub_quote(&snapshot_label(snapshot)),
            snapshot.num
        ));
        write_kernel_lines(
            &mut out,
            "    ",
            layout,
            &snapshot.kver,
            &layout.entry_options(&snap, &format!("rd.redku.preview={snap}")),
        );
        out.push_str("  }\n");
    }
    out.push_str("}\n");
    out
}

fn write_kernel_lines(
    out: &mut String,
    indent: &str,
    layout: &MenuLayout,
    kver: &str,
    options: &str,
) {
    out.push_str(&format!(
        "{indent}search --no-floppy --fs-uuid --set=root {}\n",
        layout.boot_uuid
    ));
    out.push_str(&format!(
        "{indent}linux {}/redku/snapshots/{kver}/vmlinuz {options}\n",
        layout.boot_prefix
    ));
    out.push_str(&format!(
        "{indent}initrd {}/redku/snapshots/{kver}/initramfs.img\n",
        layout.boot_prefix
    ));
}

// snapshotLabel: "Snapshot 42, 2026-09-20 10:11 UTC, before redku update".
pub(crate) fn snapshot_label(snapshot: &BootSnapshot) -> String {
    let mut label = format!(
        "Snapshot {}, {} UTC",
        snapshot.num,
        short_snap_date(&snapshot.date)
    );
    // snapper's type reads as a word only for a pair: a pre snapshot is
    // the state before the change it describes, a post one after it.
    let when = match snapshot.kind.as_str() {
        "pre" => "before",
        "post" => "after",
        _ => "",
    };
    let description = format!("{when} {}", snapshot.description)
        .trim()
        .to_string();
    if !description.is_empty() {
        label.push_str(&format!(", {description}"));
    }
    label
}

// shortSnapDate trims snapper's "2026-09-03 22:10:06" to the minute.
pub(crate) fn short_snap_date(d: &str) -> &str {
    if d.len() >= 16 {
        match d.get(..16) {
            Some(head) => head,
            None => d,
        }
    } else {
        d
    }
}

// grubQuote makes text safe inside GRUB single quotes, which cannot hold
// a quote at all; control characters go too.
fn grub_quote(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\'' && !c.is_control())
        .collect()
}

// procStartTime is field 22 of /proc/<pid>/stat, the process's start time
// in clock ticks since boot, or "".
#[allow(dead_code)] // used by the runstate slice
pub(crate) fn proc_start_time(pid: i32) -> String {
    let stat = read_text(&format!("/proc/{pid}/stat"));
    let Some((_, rest)) = stat.split_once(") ") else {
        return String::new();
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() >= 20 {
        fields[19].to_string()
    } else {
        String::new()
    }
}

// --- restore (bootmenu_restore.go) ---

fn restore_snapshot(paths: &BootMenuPaths) -> Result<(), String> {
    let snap = cmdline_value(&read_text(&paths.proc_cmdline), "rd.redku.preview");
    if snap.is_empty() {
        return Err(redku_i18n::t(
            "this is not a snapshot boot: reboot, open Redku snapshots in the boot menu, pick the snapshot, then run this again",
        )
        .to_string());
    }
    if !safe_subvol_path(&snap) || !snap.ends_with("/snapshot") {
        return Err(redku_i18n::tf("refusing snapshot path %q", &[&snap]));
    }
    let mounts = parse_mount_info(&read_text(&paths.mount_info));
    let Some(lower) = mounts.get(PREVIEW_LOWER).filter(|m| m.fstype == "btrfs") else {
        return Err(redku_i18n::tf(
            "the snapshot is not mounted at %s; this boot cannot restore it",
            &[&PREVIEW_LOWER],
        ));
    };
    let root_subvol = fstab_root_subvol(&read_text(&paths.fstab_file));
    if root_subvol.is_empty() || root_subvol.contains('/') || !safe_subvol_path(&root_subvol) {
        return Err(redku_i18n::tf(
            "%s names no root subvolume this can replace",
            &[&paths.fstab_file],
        ));
    }
    let out = sys::run_out("uname", &["-r"]);
    let kver = out
        .as_ref()
        .map(|o| o.trim().to_string())
        .unwrap_or_default();
    let kernel_copy = snapshot_kernel_dir(&paths.boot_dir);
    if out.is_err()
        || !sys::exists(
            &PathBuf::from(&kernel_copy)
                .join(&kver)
                .join("initramfs.img")
                .to_string_lossy(),
        )
    {
        return Err(redku_i18n::tf(
            "kernel %s has no copy under %s to boot the restored system with",
            &[&kver, &kernel_copy],
        ));
    }
    let Some(boot) = mounts.get(&paths.boot_dir) else {
        return Err(redku_i18n::t("/boot is not mounted").to_string());
    };
    let uuid = block_uuid(&boot.source)?;
    let (opts, flags) = base_snapshot_options(&read_text(&paths.proc_cmdline));
    let layout = MenuLayout {
        boot_uuid: uuid,
        boot_prefix: grub_boot_prefix(boot),
        options: opts,
        rootflags: flags,
        ..MenuLayout::default()
    };

    let top_mount = sys::mount_btrfs_top(&lower.source)?;
    let top = top_mount.dir().to_string();
    let root_path = PathBuf::from(&top).join(&root_subvol);
    if !is_dir(&PathBuf::from(&top).join(&snap)) || !is_dir(&root_path) {
        return Err(redku_i18n::tf(
            "%s or %s is missing from the btrfs top level; nothing was changed",
            &[&snap, &root_subvol],
        ));
    }
    let broken = format!("{}.broken-{}", root_subvol, sys::now_compact_utc());
    let broken_path = PathBuf::from(&top).join(&broken);
    fs::rename(&root_path, &broken_path).map_err(|err| {
        redku_i18n::tf(
            "setting the current root aside: %v; nothing was changed",
            &[&err.to_string()],
        )
    })?;
    if let Err(err) = sys::run(
        "btrfs",
        &[
            "subvolume",
            "snapshot",
            &PathBuf::from(&top).join(&snap).to_string_lossy(),
            &root_path.to_string_lossy(),
        ],
    ) {
        let _ = fs::rename(&broken_path, &root_path);
        return Err(redku_i18n::tf(
            "snapshotting %s failed, the current root is back: %v",
            &[&snap, &err],
        ));
    }
    // From here a failure puts the replaced root back.
    let undo = |root_path: &PathBuf, broken_path: &PathBuf, broken: &str, cause: &str| -> String {
        let mut err = sys::run(
            "btrfs",
            &["subvolume", "delete", &root_path.to_string_lossy()],
        );
        if err.is_ok() {
            err = fs::rename(broken_path, root_path).map_err(|e| e.to_string());
        }
        match err {
            Ok(()) => format!("{cause}; the current root is back"),
            Err(err) => format!(
                "{cause}; putting the replaced root back failed as well ({err}): it is {broken} at the btrfs top level"
            ),
        }
    };
    let flag_path = format!("{}{RESTORED_FLAG}", root_path.to_string_lossy());
    if let Err(err) = sys::write_file_atomic(&flag_path, &format!("{snap} {broken}\n"), 0o644) {
        return Err(undo(&root_path, &broken_path, &broken, &err));
    }
    let menu_cfg = snapshot_menu_cfg(&paths.boot_dir);
    let menu = read_text(&menu_cfg);
    let restored_entry = render_restored_entry(&layout, &root_subvol, &kver);
    if let Err(err) = sys::write_file_atomic(&menu_cfg, &format!("{menu}{restored_entry}"), 0o644) {
        return Err(undo(&root_path, &broken_path, &broken, &err));
    }
    if let Err(err) = sys::run("grub2-reboot", &[RESTORED_ENTRY_ID]) {
        let cause = redku_i18n::tf("pointing the next boot at the restored root: %v", &[&err]);
        let err = undo(&root_path, &broken_path, &broken, &cause);
        if let Err(werr) = sys::write_file_atomic(&menu_cfg, &menu, 0o644) {
            return Err(format!(
                "{err}; the boot menu still lists \"Redku: restored system\" ({werr}), which now boots the current root until the next snapshot removes it"
            ));
        }
        return Err(err);
    }
    println!(
        "{}",
        redku_i18n::tf(
            "Restored %s. The system it replaced is kept as %s for two weeks.",
            &[&snap, &broken]
        )
    );
    println!(
        "{}",
        redku_i18n::t("Reboot now to start the restored system.")
    );
    Ok(())
}

// renderRestoredEntry boots the restored root once, with the kernel copy
// the look boot ran.
fn render_restored_entry(layout: &MenuLayout, root_subvol: &str, kver: &str) -> String {
    let mut out = format!("menuentry 'Redku: restored system' --id {RESTORED_ENTRY_ID} {{\n");
    write_kernel_lines(
        &mut out,
        "  ",
        layout,
        kver,
        &layout.entry_options(root_subvol, ""),
    );
    out.push_str("}\n");
    out
}

// snapshotRestored runs on the first boot of a restored root.
fn snapshot_restored(paths: &BootMenuPaths) -> Result<(), String> {
    let what: Vec<String> = read_text(RESTORED_FLAG)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if what.len() < 2 {
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::tf(
            "boot menu: this root was restored from %s; the one it replaced is %s",
            &[&what[0], &what[1]]
        )
    );
    let listed = bls_kernels(&paths.bls_dir);
    for kver in listed.keys() {
        if !sys::exists(
            &PathBuf::from(&paths.modules_dir)
                .join(kver)
                .to_string_lossy(),
        ) {
            let _ = sys::run("kernel-install", &["remove", kver]);
        }
    }
    if let Ok(entries) = fs::read_dir(&paths.modules_dir) {
        for entry in entries.flatten() {
            let kver = entry.file_name().to_string_lossy().into_owned();
            let img = PathBuf::from(&paths.modules_dir)
                .join(&kver)
                .join("vmlinuz")
                .to_string_lossy()
                .into_owned();
            if sys::exists(&img) && !listed.contains_key(&kver) {
                let _ = sys::run("kernel-install", &["add", &kver, &img]);
            }
        }
    }
    if let Ok(out) = sys::run_out("uname", &["-r"]) {
        if let Some(id) = bls_kernels(&paths.bls_dir).get(out.trim()) {
            let _ = sys::run("grub2-set-default", &[id]);
        }
    }
    let _ = fs::remove_file(RESTORED_FLAG);
    let _ = write_notice_at(
        &BootNotice {
            action: "snapshot-restored".to_string(),
            snapshot: what[0].clone(),
            detail: format!(
                "the system was restored from {}. The root it replaced is kept as {} for two weeks.",
                what[0], what[1]
            ),
            at: sys::now_rfc3339_utc(),
            ..BootNotice::default()
        },
        &paths.notice_file,
        &paths.boot_ok_dir,
    );
    sync_snapshot_menu(paths)
}

// blsKernels maps each kernel version with a plain Fedora BLS entry to
// that entry's id.
pub(crate) fn bls_kernels(dir: &str) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    let mut matches: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "conf"))
        .collect();
    matches.sort();
    for path in matches {
        let file_name = path.file_name().unwrap_or_default().to_string_lossy();
        let id = file_name
            .strip_suffix(".conf")
            .unwrap_or(&file_name)
            .to_string();
        if id.contains('~') || id.contains("-0-rescue-") {
            continue;
        }
        for line in read_text(&path.to_string_lossy()).split('\n') {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() == 2 && fields[0] == "version" {
                out.entry(fields[1].to_string()).or_insert(id);
                break;
            }
        }
    }
    out
}

// pruneBrokenRoots deletes the roots earlier restores set aside once they
// are older than BROKEN_ROOT_KEEP_SECS. It runs on every sync.
fn prune_broken_roots(root_subvol: &str, paths: &BootMenuPaths) {
    let Ok(out) = sys::run_out("btrfs", &["subvolume", "list", "/"]) else {
        return;
    };
    let now_secs = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let due = expired_broken_roots(&out, root_subvol, now_secs);
    if due.is_empty() {
        return;
    }
    let mounts = parse_mount_info(&read_text(&paths.mount_info));
    let Some(root) = mounts.get("/") else {
        return;
    };
    let Ok(top_mount) = sys::mount_btrfs_top(&root.source) else {
        return;
    };
    let top = top_mount.dir().to_string();
    for name in &due {
        let target = PathBuf::from(&top).join(name);
        if sys::run(
            "btrfs",
            &["subvolume", "delete", "-R", &target.to_string_lossy()],
        )
        .is_ok()
        {
            println!(
                "{}",
                redku_i18n::tf("boot menu: deleted %s, set aside by a restore", &[&name])
            );
        }
    }
}

// expiredBrokenRoots picks from `btrfs subvolume list` output the
// set-aside roots older than BROKEN_ROOT_KEEP_SECS, never the newest one.
pub(crate) fn expired_broken_roots(list: &str, root_subvol: &str, now_secs: i64) -> Vec<String> {
    let prefix = format!("{root_subvol}.broken-");
    let mut names: Vec<String> = Vec::new();
    for line in list.split('\n') {
        let Some((_before, path)) = line.split_once(" path ") else {
            continue;
        };
        let path = path
            .trim()
            .strip_prefix("<FS_TREE>/")
            .unwrap_or(path.trim());
        if path.starts_with(&prefix) && !path.contains('/') {
            names.push(path.to_string());
        }
    }
    names.sort();
    let mut due = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if i < names.len() - 1 {
            if let Some(at) = parse_compact_timestamp(name.strip_prefix(&prefix).unwrap_or("")) {
                if now_secs - at >= BROKEN_ROOT_KEEP_SECS {
                    due.push(name.clone());
                }
            }
        }
    }
    due
}

// Parses Go's "20060102-150405" layout to epoch seconds (UTC).
fn parse_compact_timestamp(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('-')?;
    if date.len() != 8 || time.len() != 6 {
        return None;
    }
    let year: i64 = date[0..4].parse().ok()?;
    let month: i64 = date[4..6].parse().ok()?;
    let day: i64 = date[6..8].parse().ok()?;
    let hour: i64 = time[0..2].parse().ok()?;
    let minute: i64 = time[2..4].parse().ok()?;
    let second: i64 = time[4..6].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    Some(sys::days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

// cmdlineValue is the value of key=... on a kernel command line, or "".
pub(crate) fn cmdline_value(cmdline: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    for tok in cmdline.split_whitespace() {
        if let Some(v) = tok.strip_prefix(&prefix) {
            return v.to_string();
        }
    }
    String::new()
}

// fstabRootSubvol is the subvolume the fstab entry for / mounts.
pub(crate) fn fstab_root_subvol(fstab: &str) -> String {
    sys::fstab_btrfs_root(fstab).1
}

// safeSubvolPath accepts a relative btrfs path of plain name characters.
pub(crate) fn safe_subvol_path(p: &str) -> bool {
    if p.is_empty() || p.starts_with('/') || p.contains("..") {
        return false;
    }
    p.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
}

fn is_dir(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::sys::testenv::temp_dir;

    // mountinfo as a Fedora install with a separate /boot and the
    // kickstart's root, home and snapshots subvolumes shows it.
    const FEDORA_MOUNT_INFO: &str = "43 1 0:35 /root / rw,relatime shared:1 - btrfs /dev/mapper/luks-1 rw,seclabel,compress=zstd:1,subvol=/root\n61 43 0:35 /home /home rw,relatime shared:2 - btrfs /dev/mapper/luks-1 rw,seclabel,subvol=/home\n62 43 0:35 /snapshots /.snapshots rw,relatime shared:3 - btrfs /dev/mapper/luks-1 rw,seclabel,subvol=/snapshots\n73 43 259:2 / /boot rw,relatime shared:167 - ext4 /dev/vda2 rw,seclabel\n";

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn parse_mount_info_reads_subvolumes() {
        let mounts = parse_mount_info(FEDORA_MOUNT_INFO);
        let root = &mounts["/"];
        assert_eq!(root.root, "/root");
        assert_eq!(root.fstype, "btrfs");
        assert_eq!(root.source, "/dev/mapper/luks-1");
        assert_eq!(mounts["/.snapshots"].root, "/snapshots");
        let boot = &mounts["/boot"];
        assert_eq!(boot.fstype, "ext4");
        assert_eq!(boot.source, "/dev/vda2");
    }

    #[test]
    fn entry_options_swap_the_subvolume_only() {
        let (opts, flags) = base_snapshot_options("BOOT_IMAGE=(hd0,gpt2)/vmlinuz-6.17 root=UUID=abc ro rootflags=subvol=root,compress=zstd:1 rd.luks.uuid=luks-1 rhgb quiet systemd.unit=multi-user.target rd.redku.preview=x");
        assert_eq!(opts, "root=UUID=abc rd.luks.uuid=luks-1 rhgb quiet");
        assert_eq!(flags, ["compress=zstd:1"]);
        let layout = MenuLayout {
            options: opts,
            rootflags: flags,
            ..MenuLayout::default()
        };
        assert_eq!(
            layout.entry_options(
                "snapshots/42/snapshot",
                "rd.redku.preview=snapshots/42/snapshot"
            ),
            "root=UUID=abc rd.luks.uuid=luks-1 rhgb quiet ro rootflags=subvol=snapshots/42/snapshot,compress=zstd:1 rd.redku.preview=snapshots/42/snapshot"
        );
    }

    #[test]
    fn compare_versions_orders_fedora_kernels() {
        let cases: [(&str, &str, i32); 4] = [
            ("6.17.1-300.fc44.x86_64", "6.9.12-200.fc44.x86_64", 1),
            ("6.17.1-300.fc44.x86_64", "6.17.10-300.fc44.x86_64", -1),
            ("6.17.1-300.fc44.x86_64", "6.17.1-300.fc44.x86_64", 0),
            ("6.17.1-301.fc44.x86_64", "6.17.1-300.fc44.x86_64", 1),
        ];
        for (a, b, want) in cases {
            let got = compare_versions(a, b);
            assert_eq!(
                got.signum(),
                want.signum(),
                "compareVersions({a:?}, {b:?}) = {got}, want sign of {want}"
            );
        }
    }

    fn write_snapshot(dir: &Path, num: &str, kind: &str, desc: &str, kvers: &[&str]) {
        let base = dir.join(num);
        for kver in kvers {
            let module = base.join("snapshot/usr/lib/modules").join(kver);
            std::fs::create_dir_all(&module).unwrap();
            std::fs::write(module.join("vmlinuz"), b"kernel").unwrap();
        }
        let info = format!(
            "<?xml version=\"1.0\"?>\n<snapshot>\n  <type>{kind}</type>\n  <num>{num}</num>\n  <date>2026-09-20 10:11:12</date>\n  <description>{desc}</description>\n  <cleanup>number</cleanup>\n</snapshot>\n"
        );
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("info.xml"), info).unwrap();
    }

    #[test]
    fn snapshot_label_says_when_not_snapper_type() {
        let cases = [
            (
                "single",
                "vm test snapshot",
                "Snapshot 7, 2026-10-16 19:39 UTC, vm test snapshot",
            ),
            (
                "pre",
                "dnf transaction",
                "Snapshot 7, 2026-10-16 19:39 UTC, before dnf transaction",
            ),
            (
                "post",
                "dnf transaction",
                "Snapshot 7, 2026-10-16 19:39 UTC, after dnf transaction",
            ),
            ("single", "", "Snapshot 7, 2026-10-16 19:39 UTC"),
        ];
        for (kind, desc, want) in cases {
            let snapshot = BootSnapshot {
                num: "7".to_string(),
                kind: kind.to_string(),
                date: "2026-10-16 19:39:20".to_string(),
                description: desc.to_string(),
                kver: String::new(),
            };
            assert_eq!(snapshot_label(&snapshot), want, "{kind} {desc:?}");
        }
    }

    #[test]
    fn read_boot_snapshots_newest_first_with_their_kernel() {
        let dir = temp_dir("boot-snapshots");
        write_snapshot(
            &dir,
            "9",
            "pre",
            "redku update",
            &["6.16.9-200.fc44.x86_64"],
        );
        write_snapshot(
            &dir,
            "10",
            "post",
            "redku update",
            &["6.16.9-200.fc44.x86_64", "6.17.1-300.fc44.x86_64"],
        );
        write_snapshot(&dir, "11", "single", "no kernel", &[]);
        std::fs::create_dir_all(dir.join("12")).unwrap();

        let snaps = read_boot_snapshots(&dir.to_string_lossy());
        let got: Vec<String> = snaps
            .iter()
            .map(|s| format!("{}={}", s.num, s.kver))
            .collect();
        assert_eq!(
            got,
            [
                "11=",
                "10=6.17.1-300.fc44.x86_64",
                "9=6.16.9-200.fc44.x86_64"
            ]
        );
        assert_eq!(snaps[1].kind, "post");
        assert_eq!(snaps[1].description, "redku update");
        assert_eq!(snaps[1].date, "2026-09-20 10:11:12");
    }

    fn sample_layout() -> MenuLayout {
        MenuLayout {
            boot_uuid: "b00t".to_string(),
            options: "root=UUID=abc rhgb quiet".to_string(),
            root_subvol: "root".to_string(),
            snap_subvol: ".snapshots".to_string(),
            ..MenuLayout::default()
        }
    }

    fn sample_snapshot() -> BootSnapshot {
        BootSnapshot {
            num: "42".to_string(),
            kind: "pre".to_string(),
            date: "2026-09-20 10:11:12".to_string(),
            description: "it's redku update".to_string(),
            kver: "6.17.1-300.fc44.x86_64".to_string(),
        }
    }

    #[test]
    fn render_snapshot_menu_shape() {
        let cfg = render_snapshot_menu(&[sample_snapshot()], &sample_layout());
        for want in [
            "submenu 'Redku snapshots' --id redku-snapshots {\n",
            "  menuentry 'Snapshot 42, 2026-09-20 10:11 UTC, before its redku update' --id redku-snapshot-42 {\n",
            "    search --no-floppy --fs-uuid --set=root b00t\n",
            "    linux /redku/snapshots/6.17.1-300.fc44.x86_64/vmlinuz root=UUID=abc rhgb quiet ro rootflags=subvol=.snapshots/42/snapshot rd.redku.preview=.snapshots/42/snapshot\n",
            "    initrd /redku/snapshots/6.17.1-300.fc44.x86_64/initramfs.img\n",
        ] {
            assert!(cfg.contains(want), "menu lacks {want:?}\n{cfg}");
        }
        assert!(
            !cfg.contains("restore"),
            "a snapshot restores from the menu instead of from its look boot:\n{cfg}"
        );
        assert_eq!(
            cfg.matches('{').count(),
            cfg.matches('}').count(),
            "unbalanced braces in\n{cfg}"
        );
        let empty = render_snapshot_menu(&[], &sample_layout());
        assert!(
            !empty.contains("submenu"),
            "an empty menu still opens a submenu:\n{empty}"
        );
    }

    #[test]
    fn snapshot_entry_id_is_the_grub_reboot_path() {
        assert_eq!(snapshot_entry_id("42"), "redku-snapshots>redku-snapshot-42");
        let cfg = render_snapshot_menu(&[sample_snapshot()], &MenuLayout::default());
        let id = snapshot_entry_id("42")
            .strip_prefix(&format!("{SNAPSHOT_MENU_ID}>"))
            .unwrap()
            .to_string();
        assert!(
            cfg.contains(&format!(" --id {id} ")),
            "menu has no entry {id}"
        );
    }

    #[test]
    fn restored_entry_boots_the_root_with_the_look_kernel() {
        let (opts, flags) = base_snapshot_options("BOOT_IMAGE=/redku/snapshots/6.17.1/vmlinuz root=UUID=abc rhgb quiet ro rootflags=subvol=.snapshots/42/snapshot,compress=zstd:1 rd.redku.preview=.snapshots/42/snapshot");
        let layout = MenuLayout {
            boot_uuid: "b00t".to_string(),
            options: opts,
            rootflags: flags,
            ..MenuLayout::default()
        };
        let entry = render_restored_entry(&layout, "root", "6.17.1");
        for want in [
            "menuentry 'Redku: restored system' --id redku-restored {\n",
            "  linux /redku/snapshots/6.17.1/vmlinuz root=UUID=abc rhgb quiet ro rootflags=subvol=root,compress=zstd:1\n",
            "  initrd /redku/snapshots/6.17.1/initramfs.img\n",
        ] {
            assert!(entry.contains(want), "restored entry lacks {want:?}\n{entry}");
        }
        assert!(
            !entry.contains("rd.redku."),
            "the restored root boots as a look boot again:\n{entry}"
        );
    }

    #[test]
    fn restore_reads_the_look_boot_and_the_root_subvolume() {
        let cmdline = "BOOT_IMAGE=/x root=UUID=abc ro rootflags=subvol=.snapshots/42/snapshot rd.redku.preview=.snapshots/42/snapshot quiet";
        assert_eq!(
            cmdline_value(cmdline, "rd.redku.preview"),
            ".snapshots/42/snapshot"
        );
        assert_eq!(cmdline_value(cmdline, "rd.redku.restore"), "");
        let fstab = "#UUID=abc / btrfs subvol=old 0 0\nUUID=abc / btrfs subvol=root,compress=zstd:1 0 0\nUUID=abc /home btrfs subvol=home 0 0\n";
        assert_eq!(fstab_root_subvol(fstab), "root");
        for (path, want) in [
            (".snapshots/42/snapshot", true),
            ("root", true),
            ("/root", false),
            ("../root", false),
            ("root;reboot", false),
            ("", false),
        ] {
            assert_eq!(safe_subvol_path(path), want, "safeSubvolPath({path:?})");
        }
    }

    #[test]
    fn bls_kernels_read_the_version_whatever_the_token() {
        let dir = temp_dir("bls");
        let entries = [
            ("0879-7.2.9-201.fc44.x86_64.conf", "7.2.9-201.fc44.x86_64"),
            (
                "b208-6.19.10-300.fc44.x86_64.conf",
                "6.19.10-300.fc44.x86_64",
            ),
            (
                "0879-7.2.9-201.fc44.x86_64~debug.conf",
                "7.2.9-201.fc44.x86_64+debug",
            ),
            ("0879-0-rescue-0879.conf", "0-rescue-0879"),
        ];
        for (name, version) in entries {
            write_file(
                &dir.join(name),
                &format!("title Fedora Linux\nversion {version}\nlinux /vmlinuz\n"),
            );
        }
        let got = bls_kernels(&dir.to_string_lossy());
        assert_eq!(got.len(), 2);
        assert_eq!(
            got.get("7.2.9-201.fc44.x86_64").map(|s| s.as_str()),
            Some("0879-7.2.9-201.fc44.x86_64")
        );
        assert_eq!(
            got.get("6.19.10-300.fc44.x86_64").map(|s| s.as_str()),
            Some("b208-6.19.10-300.fc44.x86_64")
        );
    }

    #[test]
    fn snapshots_listed_needs_a_kernel_copy() {
        let mut paths = BootMenuPaths::production();
        paths.boot_dir = temp_dir("listed-boot").to_string_lossy().into_owned();
        assert!(!snapshots_listed(&paths), "listed with no kernel copies");
        let dir =
            PathBuf::from(snapshot_kernel_dir(&paths.boot_dir)).join("6.17.1-300.fc44.x86_64");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            !snapshots_listed(&paths),
            "listed with an empty kernel directory"
        );
        std::fs::write(dir.join("initramfs.img"), b"").unwrap();
        assert!(snapshots_listed(&paths), "not listed with a kernel copy");
    }

    #[test]
    fn menu_finds_kernel_copies_in_a_boot_subvolume() {
        let cloud = parse_mount_info(
            "43 1 0:35 /root / rw - btrfs /dev/vda3 rw,subvol=/root\n50 43 0:35 /boot /boot rw - btrfs /dev/vda3 rw,subvol=/boot\n",
        );
        assert_eq!(grub_boot_prefix(&cloud["/boot"]), "/boot");
        assert_eq!(
            grub_boot_prefix(&parse_mount_info(FEDORA_MOUNT_INFO)["/boot"]),
            ""
        );
        let layout = MenuLayout {
            boot_uuid: "b00t".to_string(),
            boot_prefix: "/boot".to_string(),
            options: "root=UUID=abc".to_string(),
            snap_subvol: ".snapshots".to_string(),
            ..MenuLayout::default()
        };
        let snapshot = BootSnapshot {
            num: "7".to_string(),
            kver: "k".to_string(),
            ..BootSnapshot::default()
        };
        let cfg = render_snapshot_menu(&[snapshot], &layout);
        for want in [
            "    linux /boot/redku/snapshots/k/vmlinuz ",
            "    initrd /boot/redku/snapshots/k/initramfs.img\n",
        ] {
            assert!(cfg.contains(want), "menu lacks {want:?}\n{cfg}");
        }
    }

    #[test]
    fn expired_broken_roots_keep_the_newest_and_the_recent() {
        let list = "ID 256 gen 90 top level 5 path root\nID 257 gen 90 top level 5 path .snapshots\nID 300 gen 40 top level 5 path <FS_TREE>/root.broken-20260901-100000\nID 301 gen 50 top level 5 path root.broken-20260910-100000\nID 302 gen 60 top level 5 path root.broken-20261010-100000\nID 303 gen 70 top level 5 path root.broken-20261015-100000\nID 304 gen 70 top level 256 path root/var/lib/root.broken-20260101-000000\n";
        let now = parse_compact_timestamp("20261016-000000").unwrap();
        assert_eq!(
            expired_broken_roots(list, "root", now),
            ["root.broken-20260901-100000", "root.broken-20260910-100000"]
        );
        let only = "ID 300 gen 40 top level 5 path root.broken-20250101-000000\n";
        assert!(
            expired_broken_roots(only, "root", now).is_empty(),
            "the only set-aside root was due"
        );
    }

    fn set_mtime_old(path: &Path) {
        use std::os::unix::ffi::OsStrExt as _;
        let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let old = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            - 3600;
        let times = [
            libc::timespec {
                tv_sec: old as _,
                tv_nsec: 0,
            },
            libc::timespec {
                tv_sec: old as _,
                tv_nsec: 0,
            },
        ];
        let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), 0) };
        assert_eq!(rc, 0, "utimensat failed");
    }

    #[test]
    fn dracut_fingerprint_follows_contents_not_times() {
        let dir = temp_dir("fingerprint");
        let hook = dir.join("hook.sh");
        write_file(&hook, "old");
        let roots = vec![
            dir.to_string_lossy().into_owned(),
            dir.join("missing").to_string_lossy().into_owned(),
        ];
        let before = dracut_fingerprint(&roots);
        set_mtime_old(&hook);
        assert_eq!(
            dracut_fingerprint(&roots),
            before,
            "a changed mtime changed the fingerprint"
        );
        write_file(&hook, "new");
        set_mtime_old(&hook);
        assert_ne!(
            dracut_fingerprint(&[dir.to_string_lossy().into_owned()]),
            before,
            "new contents with an old mtime kept the fingerprint"
        );
    }

    #[test]
    fn proc_start_time_reads_this_process() {
        let start = proc_start_time(std::process::id() as i32);
        assert!(
            start.parse::<u64>().is_ok(),
            "start time = {start:?}, want clock ticks"
        );
        assert_eq!(proc_start_time(-1), "");
    }
}
