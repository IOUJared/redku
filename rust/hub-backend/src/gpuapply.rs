//! The one-time, reversible "enable passthrough" + its undo, and the
//! pkexec escalation the GPU tune paths share. Mirrors `gpuapply.go`.
//!
//! Everything `enable` writes, `disable` removes. Runs under pkexec; a
//! --dry-run prints the exact plan (`[plan] ...` lines) without touching
//! anything, which is what the Hub shows before the user OKs. Applied
//! runs print `[apply] ...` lines.

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::hwcaps::look_path_path;
use super::print_json;

#[derive(Debug, Clone, Default, Serialize)]
pub struct GpuPassthroughAvailability {
    pub available: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub package: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GpuHostCapabilities {
    #[serde(default)]
    pub aur: AurCap,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AurCap {
    #[serde(default)]
    pub supported: bool,
    // Carried for parity with the host JSON; only `supported` gates here.
    #[allow(dead_code)]
    #[serde(default)]
    pub reason: String,
}

/// The passthrough stack uses Arch package names as the stable
/// interface; redku-host translates them for the host package manager.
pub const CORE_PASSTHROUGH_PKGS: [&str; 5] =
    ["qemu-desktop", "libvirt", "edk2-ovmf", "swtpm", "dnsmasq"];
pub const EXTRA_PASSTHROUGH_PKGS: [&str; 2] = ["looking-glass", "looking-glass-module-dkms"];

/// Looking Glass shared-memory size in MiB, written to kvmfr's
/// static_size_mb. 128 MiB covers SDR panels up to 2160p and most
/// ultrawides; bumping it just locks down that RAM.
pub const KVMFR_STATIC_MB: i32 = 128;

pub const POLKIT_RULE: &str = "// Managed by Redku. Let the libvirt group manage libvirt without a password so the\n// Redku VM launches straight from the app launcher.\npolkit.addRule(function(action, subject) {\n  if (action.id == \"org.libvirt.unix.manage\" && subject.isInGroup(\"libvirt\")) {\n    return polkit.Result.YES;\n  }\n});\n";

pub fn run_gpu_apply(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    if args.is_empty() {
        return Err("gpu apply needs enable|disable [--dry-run]".to_string());
    }
    if args[0] == "availability" {
        return print_json(out, &passthrough_availability());
    }
    let action = args[0].as_str();
    if action != "enable" && action != "disable" {
        return Err("gpu apply: action must be enable or disable".to_string());
    }
    let dry_run = args[1..].iter().any(|a| a == "--dry-run");
    if action == "enable" {
        let availability = passthrough_availability();
        if !availability.available {
            if !availability.reason.is_empty() {
                return Err(availability.reason.clone());
            }
            return Err(format!(
                "{} is not available on this system",
                availability.package
            ));
        }
    }
    if dry_run {
        return apply_plan(action, &invoking_user(), &self_exe(), true, out);
    }
    if action == "enable" && get_euid() != 0 {
        // Looking Glass + the kvmfr module are AUR-only and build as the
        // user (makepkg refuses root), so install them before escalating.
        install_passthrough_aur(out);
    }
    if get_euid() != 0 {
        return escalate_apply(args);
    }
    apply_plan(action, &invoking_user(), &self_exe(), false, out)
}

/// Re-runs the gpu-apply subcommand as root via pkexec.
pub fn escalate_apply(args: &[String]) -> Result<(), String> {
    let mut full: Vec<String> = vec!["gpu".to_string(), "apply".to_string()];
    full.extend(args.iter().cloned());
    let refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
    escalate_self(&refs)
}

/// Re-runs this binary as root via pkexec, preserving the invoking
/// user's id (PKEXEC_UID) so the privileged half acts on the right user.
pub fn escalate_self(args: &[&str]) -> Result<(), String> {
    let exe = self_exe();
    let uid = get_uid();
    let mut cmd = Command::new("pkexec");
    cmd.arg("env")
        .arg(format!("PKEXEC_UID={uid}"))
        .arg(&exe)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let status = cmd.status().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(super::go_exit_text(&status))
    }
}

/// Real uid from /proc/self/status (no libc in this crate).
pub fn get_uid() -> i32 {
    proc_uids().map(|u| u[0]).unwrap_or(0)
}

/// Effective uid from /proc/self/status.
pub fn get_euid() -> i32 {
    proc_uids().map(|u| u[1]).unwrap_or(0)
}

fn proc_uids() -> Option<[i32; 4]> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let vals: Vec<i32> = rest
                .split_whitespace()
                .filter_map(|v| v.parse::<i32>().ok())
                .collect();
            if vals.len() >= 4 {
                return Some([vals[0], vals[1], vals[2], vals[3]]);
            }
            return None;
        }
    }
    None
}

/// Runs a command inheriting stdin/stdout/stderr (the tty path AUR
/// builds and host power/profile sets need). Returns the exit code;
/// Err carries a spawn failure.
pub fn tty_run_code(program: &str, args: &[&str]) -> Result<i32, String> {
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(-1))
}

/// tty_run with Go's cmd.Run() error text on a non-zero exit.
pub fn tty_run(program: &str, args: &[&str]) -> Result<(), String> {
    match tty_run_code(program, args)? {
        0 => Ok(()),
        code if code >= 0 => Err(format!("exit status {code}")),
        _ => Err(format!("{program} {}: signalled", args.join(" "))),
    }
}

/// Best-effort run inheriting stdout/stderr; one missing tool never
/// aborts the rest (Go's `run`).
pub fn run_best_effort(program: &str, args: &[&str]) {
    let _ = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
}

/// Installs Looking Glass + the kvmfr module as the invoking user.
pub fn install_passthrough_aur(out: &mut dyn Write) {
    let missing = missing_pkgs(&EXTRA_PASSTHROUGH_PKGS, pkg_installed);
    if missing.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "Installing Looking Glass + the kvmfr module (this can take a few minutes)..."
    );
    let mut argv: Vec<&str> = vec!["pkg", "install", "--aur"];
    argv.extend(missing.iter().map(|s| s.as_str()));
    match tty_run_code("redku-host", &argv) {
        Ok(0) => {}
        Ok(code) => {
            if gpu_host_unavailable_code(code) {
                let _ = writeln!(
                    out,
                    "Looking Glass and the kvmfr module are not available on this host; passthrough will stay off."
                );
                return;
            }
            let joined = missing.join(" ");
            let _ = writeln!(out, "Could not install {joined}: exit status {code}");
            let _ = writeln!(
                out,
                "Passthrough will stay off until they are available; try: redku-host pkg install --aur {joined}"
            );
        }
        Err(e) => {
            let joined = missing.join(" ");
            let _ = writeln!(out, "Could not install {joined}: {e}");
            let _ = writeln!(
                out,
                "Passthrough will stay off until they are available; try: redku-host pkg install --aur {joined}"
            );
        }
    }
}

/// Packages not yet installed, order preserved.
pub fn missing_pkgs<F: Fn(&str) -> bool>(pkgs: &[&str], installed: F) -> Vec<String> {
    pkgs.iter()
        .filter(|p| !installed(p))
        .map(|p| p.to_string())
        .collect()
}

pub fn self_exe() -> String {
    match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(_) => "redku-hub".to_string(),
    }
}

/// The human behind the action: PKEXEC_UID when escalated, else the
/// current user's name.
pub fn invoking_user() -> String {
    if let Ok(u) = std::env::var("PKEXEC_UID") {
        if !u.is_empty() {
            let name = user_name_by_id(&u);
            if !name.is_empty() {
                return name;
            }
        }
    }
    if let Ok(u) = std::env::var("SUDO_USER") {
        if !u.is_empty() {
            return u;
        }
    }
    std::env::var("USER").unwrap_or_default()
}

pub fn user_name_by_id(uid: &str) -> String {
    match Command::new("id")
        .arg("-nu")
        .arg(uid)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Clone)]
pub struct ManagedFile {
    pub rel: String,
    pub content: String,
    pub mode: u32,
    pub needs_kvmfr: bool, // only after the kvmfr module is installed
}

pub fn managed_files(user: &str, exe: &str) -> Vec<ManagedFile> {
    let gpu_bin = exe; // redku-hub. the hook also needs redku-gpu, resolved below.
    let ryoku_gpu = match look_path_path("redku-gpu") {
        Some(p) => p.to_string_lossy().into_owned(),
        None => "redku-gpu".to_string(),
    };
    let hook = "#!/bin/bash\n".to_string()
        + "# Managed by Redku (redku-hub gpu apply). libvirt calls this for every domain;\n"
        + "# we forward the Redku VM's prepare/release to redku-hub, which binds the dGPU to\n"
        + "# vfio-pci on start and hands it back on stop.\n"
        + &format!("export REDKU_GPU_BIN={}\n", shell_quote(&ryoku_gpu))
        + "guest=\"$1\"; op=\"$2\"\n"
        + "case \"$op\" in\n"
        + &format!(
            "  prepare) {} gpu hook prepare \"$guest\" ;;\n",
            shell_quote(gpu_bin)
        )
        + &format!(
            "  release|stopped) {} gpu hook release \"$guest\" ;;\n",
            shell_quote(gpu_bin)
        )
        + "esac\n"
        + "exit 0\n";
    let udev = format!("SUBSYSTEM==\"kvmfr\", OWNER=\"{user}\", GROUP=\"kvm\", MODE=\"0660\"\n");
    vec![
        ManagedFile {
            rel: "etc/modules-load.d/redku-kvmfr.conf".to_string(),
            content: "kvmfr\n".to_string(),
            mode: 0o644,
            needs_kvmfr: true,
        },
        ManagedFile {
            rel: "etc/modprobe.d/redku-kvmfr.conf".to_string(),
            content: format!("options kvmfr static_size_mb={KVMFR_STATIC_MB}\n"),
            mode: 0o644,
            needs_kvmfr: true,
        },
        ManagedFile {
            rel: "etc/udev/rules.d/99-redku-kvmfr.rules".to_string(),
            content: udev,
            mode: 0o644,
            needs_kvmfr: true,
        },
        ManagedFile {
            rel: "etc/polkit-1/rules.d/50-redku-libvirt.rules".to_string(),
            content: POLKIT_RULE.to_string(),
            mode: 0o644,
            needs_kvmfr: false,
        },
        ManagedFile {
            rel: "etc/libvirt/hooks/qemu".to_string(),
            content: hook,
            mode: 0o755,
            needs_kvmfr: false,
        },
    ]
}

/// Is the kvmfr kernel module actually installed? A partial enable (no
/// Looking Glass yet) must not write a modules-load entry that would
/// fail at every boot.
pub fn kvmfr_module_available() -> bool {
    Command::new("modinfo")
        .arg("kvmfr")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn passthrough_availability() -> GpuPassthroughAvailability {
    if let Some(unavailable) = first_unavailable_package(&CORE_PASSTHROUGH_PKGS, false) {
        return unavailable;
    }
    let caps: GpuHostCapabilities = match Command::new("redku-host")
        .arg("capabilities")
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => {
            match serde_json::from_slice::<GpuHostCapabilities>(&out.stdout) {
                Ok(c) => c,
                Err(_) => return GpuPassthroughAvailability::default(),
            }
        }
        _ => return GpuPassthroughAvailability::default(),
    };
    if let Some(unavailable) =
        first_unavailable_package(&EXTRA_PASSTHROUGH_PKGS, caps.aur.supported)
    {
        return unavailable;
    }
    GpuPassthroughAvailability {
        available: true,
        ..Default::default()
    }
}

/// Package names pacman printed a `Name :` header for in `pacman -Si`
/// output. pacman prints the found entries even when it exits non-zero
/// because another requested package is missing, so absence from this
/// set, not the exit status, is what marks a package unavailable.
pub fn pacman_si_found_packages(output: &str) -> HashSet<String> {
    let mut found = HashSet::new();
    for line in output.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim() == "Name" {
                let name = value.trim();
                if !name.is_empty() {
                    found.insert(name.to_string());
                }
            }
        }
    }
    found
}

fn unavailable_package(pkg: &str) -> GpuPassthroughAvailability {
    let mut reason = String::new();
    if let Ok(out) = Command::new("redku-host")
        .arg("pkg")
        .arg("why")
        .arg(pkg)
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            reason = text.trim().lines().next().unwrap_or("").trim().to_string();
        }
    }
    GpuPassthroughAvailability {
        available: false,
        package: pkg.to_string(),
        reason,
    }
}

/// One-package availability probe through redku-host, kept for hosts
/// without pacman and for naming the first miss after a failed batch.
fn pkg_available_via_host(pkg: &str, aur: bool) -> bool {
    let mut cmd = Command::new("redku-host");
    cmd.arg("pkg").arg("available");
    if aur {
        cmd.arg("--aur");
    }
    cmd.arg(pkg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

pub fn first_unavailable_package(
    packages: &[&str],
    aur: bool,
) -> Option<GpuPassthroughAvailability> {
    if packages.is_empty() {
        return None;
    }
    if aur {
        // AUR packages are not in the pacman repos, so `pacman -Si`
        // cannot answer for them. redku-host accepts every name in one
        // call; only a failure falls through to the per-package probe
        // that names the first unavailable package.
        let mut cmd = Command::new("redku-host");
        cmd.arg("pkg").arg("available").arg("--aur").args(packages);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if cmd.status().is_ok_and(|s| s.success()) {
            return None;
        }
    } else {
        // One batched probe replaces one `redku-host pkg available`
        // (and its own `pacman -Si`) per package. The exit status is
        // deliberately ignored: a missing package makes pacman exit
        // non-zero while still printing every found entry.
        match Command::new("pacman")
            .arg("-Si")
            .args(packages)
            .stdin(Stdio::null())
            .output()
        {
            Ok(out) => {
                let found = pacman_si_found_packages(&String::from_utf8_lossy(&out.stdout));
                for pkg in packages {
                    if !found.contains(*pkg) {
                        return Some(unavailable_package(pkg));
                    }
                }
                return None;
            }
            Err(_) => {
                // No pacman on this host (the Void/Fedora lanes):
                // keep answering through redku-host's translation.
            }
        }
    }
    for pkg in packages {
        if !pkg_available_via_host(pkg, aur) {
            return Some(unavailable_package(pkg));
        }
    }
    None
}

pub fn apply_plan(
    action: &str,
    user: &str,
    exe: &str,
    dry_run: bool,
    out: &mut dyn Write,
) -> Result<(), String> {
    let files = managed_files(user, exe);
    let root = etc_root();
    let say = |out: &mut dyn Write, s: &str| {
        let _ = writeln!(out, "{}{s}", plan_prefix(dry_run));
    };

    if action == "enable" {
        say(
            out,
            &format!("install packages: {}", CORE_PASSTHROUGH_PKGS.join(" ")),
        );
        if !dry_run {
            snapshot("redku gpu passthrough enable");
            let code = package_install_code(&CORE_PASSTHROUGH_PKGS)?;
            if code != 0 {
                if gpu_host_unavailable_code(code) {
                    return Err("the passthrough stack is not available on this host".to_string());
                }
                return Err(format!(
                    "installing the passthrough stack failed: exit status {code} (update the system with `redku update`, then retry)"
                ));
            }
        }
        // Install optional packages as the user before this privileged
        // step, so here we only report state.
        for p in &EXTRA_PASSTHROUGH_PKGS {
            if pkg_installed(p) {
                say(out, &format!("{p}: installed"));
            } else if dry_run {
                say(out, &format!("install optional package: {p}"));
            } else {
                say(out, &format!("{p}: not installed -- optional package install skipped or failed; passthrough stays off until it is"));
            }
        }
        let kvmfr_ok = dry_run || kvmfr_module_available();
        for f in &files {
            if f.needs_kvmfr && !kvmfr_ok {
                say(out, &format!("skip /{} (kvmfr module not installed; re-run enable after adding Looking Glass)", f.rel));
                continue;
            }
            say(out, &format!("write /{}", f.rel));
            if !dry_run {
                write_managed(&root, f)?;
            }
        }
        say(out, &format!("add {user} to groups: libvirt, kvm"));
        say(out, "enable libvirtd.socket and the default network");
        if !dry_run {
            run_best_effort("gpasswd", &["-a", user, "libvirt"]);
            run_best_effort("gpasswd", &["-a", user, "kvm"]);
            run_best_effort(
                "redku-host",
                &["svc", "--system", "enable", "--now", "libvirtd.socket"],
            );
            run_best_effort("udevadm", &["control", "--reload-rules"]);
            run_best_effort("virsh", &["net-autostart", "default"]);
        }
        if kvmfr_ok {
            say(
                out,
                "done. Log out and back in for group membership to take effect.",
            );
        } else {
            say(out, "core stack installed, but Looking Glass / kvmfr are missing, so passthrough stays off. Install them, then run enable again.");
        }
        return Ok(());
    }

    // disable: remove exactly what enable wrote.
    for f in &files {
        say(out, &format!("remove /{}", f.rel));
        if !dry_run {
            let _ = std::fs::remove_file(root.join(&f.rel));
        }
    }
    say(out, &format!("remove {user} from groups: libvirt, kvm"));
    if !dry_run {
        run_best_effort("gpasswd", &["-d", user, "libvirt"]);
        run_best_effort("gpasswd", &["-d", user, "kvm"]);
        run_best_effort("udevadm", &["control", "--reload-rules"]);
    }
    say(
        out,
        "done. The discrete GPU returns to the host on the next boot.",
    );
    Ok(())
}

pub fn plan_prefix(dry_run: bool) -> &'static str {
    if dry_run {
        "[plan] "
    } else {
        "[apply] "
    }
}

pub fn write_managed(root: &Path, f: &ManagedFile) -> Result<(), String> {
    let p = root.join(&f.rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    if let Ok(existing) = std::fs::read_to_string(&p) {
        if existing == f.content {
            return Ok(()); // idempotent: already correct
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(f.mode);
    let mut file = opts.open(&p).map_err(|e| e.to_string())?;
    file.write_all(f.content.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn etc_root() -> PathBuf {
    match std::env::var_os("REDKU_ETC_ROOT") {
        Some(r) if !r.is_empty() => PathBuf::from(r),
        _ => PathBuf::from("/"),
    }
}

/// redku-host pkg install inheriting stdout/stderr; returns the exit
/// code (0 on success) so callers can tell an unavailable host (4/5).
pub fn package_install_code(pkgs: &[&str]) -> Result<i32, String> {
    let mut argv: Vec<&str> = vec!["pkg", "install"];
    argv.extend(pkgs.iter().copied());
    let status = Command::new("redku-host")
        .args(&argv)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| e.to_string())?;
    Ok(status.code().unwrap_or(-1))
}

/// Quiet package-state probe Go's callers use.
pub fn pkg_installed(p: &str) -> bool {
    Command::new("redku-host")
        .arg("pkg")
        .arg("installed")
        .arg(p)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// redku-host exit codes 4/5 mean the host cannot resolve the package.
pub fn gpu_host_unavailable_code(code: i32) -> bool {
    code == 4 || code == 5
}

pub fn snapshot(desc: &str) {
    run_best_effort("redku-host", &["snapshots", "create", desc]);
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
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

    fn write_exe(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        let mut mode = std::fs::metadata(&p).unwrap().permissions();
        mode.set_mode(0o755);
        std::fs::set_permissions(&p, mode).unwrap();
        p
    }

    fn contains_file(files: &[ManagedFile], rel: &str, want: &str) -> bool {
        files
            .iter()
            .any(|f| f.rel == rel && f.content.contains(want))
    }

    #[test]
    fn managed_files_content() {
        let files = managed_files("nero", "/usr/bin/redku-hub");
        let hook = files
            .iter()
            .find(|f| f.rel == "etc/libvirt/hooks/qemu")
            .expect("libvirt hook");
        assert!(
            hook.content.contains("redku"),
            "hook must contain the redku marker (hook_installed checks for it)"
        );
        assert_eq!(hook.mode, 0o755);
        assert!(contains_file(
            &files,
            "etc/udev/rules.d/99-redku-kvmfr.rules",
            "OWNER=\"nero\""
        ));
    }

    #[test]
    fn write_managed_idempotent() {
        let root = TempDir::new("gpuapply-write");
        let f = ManagedFile {
            rel: "etc/modules-load.d/redku-kvmfr.conf".to_string(),
            content: "kvmfr\n".to_string(),
            mode: 0o644,
            needs_kvmfr: true,
        };
        write_managed(root.path(), &f).unwrap();
        write_managed(root.path(), &f).unwrap(); // same content = no-op
        let b = std::fs::read_to_string(root.path().join(&f.rel)).unwrap();
        assert_eq!(b, "kvmfr\n");
    }

    #[test]
    fn apply_plan_dry_run_writes_nothing() {
        let _guard = env_lock();
        let root = TempDir::new("gpuapply-dryrun");
        let _env = EnvVar::set("REDKU_ETC_ROOT", root.path().to_str().unwrap());
        let mut out: Vec<u8> = Vec::new();
        apply_plan("enable", "nero", "/usr/bin/redku-hub", true, &mut out).unwrap();
        assert!(
            !root.path().join("etc/libvirt/hooks/qemu").exists(),
            "a dry-run must not write any file"
        );
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("[plan] write /etc/libvirt/hooks/qemu"),
            "{text}"
        );
    }

    #[test]
    fn missing_pkgs_cases() {
        let have = ["looking-glass"];
        let got = missing_pkgs(&["looking-glass", "looking-glass-module-dkms"], |p| {
            have.contains(&p)
        });
        assert_eq!(got, vec!["looking-glass-module-dkms".to_string()]);
        let none = missing_pkgs(&["a", "b"], |_| true);
        assert!(none.is_empty());
    }

    #[test]
    fn snapshot_skips_unsupported_host() {
        let _guard = env_lock();
        let bin = TempDir::new("gpuapply-snap");
        let marker = bin.path().join("snapper-called");
        write_exe(bin.path(), "redku-host", "#!/bin/sh\nexit 5\n");
        write_exe(
            bin.path(),
            "snapper",
            &format!("#!/bin/sh\nprintf called >> {}\n", marker.display()),
        );
        let old_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{}:{}", bin.path().display(), old_path);
        let _env = EnvVar::set("PATH", &new_path);
        snapshot("gpu change");
        assert!(!marker.exists(), "snapper ran on an unsupported host");
    }

    #[test]
    fn passthrough_availability_uses_aur_gate_on_arch() {
        let _guard = env_lock();
        let bin = TempDir::new("gpuapply-aur");
        let script = concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = capabilities ]; then\n",
            "  printf '%s\\n' '{\"aur\":{\"supported\":true,\"reason\":\"\"}}'\n",
            "  exit 0\nfi\n",
            "if [ \"$1\" = pkg ] && [ \"$2\" = available ] && [ \"$3\" = --aur ]; then\n  exit 0\nfi\n",
            "if [ \"$1\" = pkg ] && [ \"$2\" = available ] && { [ \"$3\" = looking-glass ] || [ \"$3\" = looking-glass-module-dkms ]; }; then\n  exit 3\nfi\n",
            "exit 0\n",
        );
        write_exe(bin.path(), "redku-host", script);
        let _env = EnvVar::set("PATH", bin.path().to_str().unwrap());
        let got = passthrough_availability();
        assert!(
            got.available && got.package.is_empty() && got.reason.is_empty(),
            "availability = {got:?}, want available"
        );
    }

    #[test]
    fn passthrough_availability_reports_void_package_reason() {
        let _guard = env_lock();
        let bin = TempDir::new("gpuapply-void");
        let script = concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = capabilities ]; then\n",
            "  printf '%s\\n' '{\"aur\":{\"supported\":false,\"reason\":\"The AUR is an Arch Linux service; Void installs come from XBPS.\"}}'\n",
            "  exit 0\nfi\n",
            "if [ \"$1\" = pkg ] && [ \"$2\" = available ] && [ \"$3\" = looking-glass ]; then\n  exit 5\nfi\n",
            "if [ \"$1\" = pkg ] && [ \"$2\" = why ] && [ \"$3\" = looking-glass ]; then\n",
            "  printf '%s\\n' \"Looking Glass is not packaged for this system.\"\n",
            "  exit 0\nfi\n",
            "exit 0\n",
        );
        write_exe(bin.path(), "redku-host", script);
        let _env = EnvVar::set("PATH", bin.path().to_str().unwrap());
        let got = passthrough_availability();
        assert!(!got.available, "passthrough reported available");
        assert_eq!(got.package, "looking-glass");
        assert_eq!(got.reason, "Looking Glass is not packaged for this system.");
        let mut out: Vec<u8> = Vec::new();
        let err =
            run_gpu_apply(&["enable".to_string(), "--dry-run".to_string()], &mut out).unwrap_err();
        assert_eq!(err, got.reason);
    }

    #[test]
    fn pacman_si_found_packages_parses_found_headers_only() {
        // `pacman -Si qemu-desktop libvirt dnsmasq` with dnsmasq missing
        // prints the two found entries and exits non-zero; the headers
        // present are the availability signal, the exit code is not.
        let output = concat!(
            "Repository      : extra\n",
            "Name            : qemu-desktop\n",
            "Version         : 10.0\n",
            "\n",
            "Repository      : extra\n",
            "Name            : libvirt\n",
            "Version         : 11.0\n",
        );
        let found = pacman_si_found_packages(output);
        assert!(found.contains("qemu-desktop"), "{found:?}");
        assert!(found.contains("libvirt"), "{found:?}");
        assert!(
            !found.contains("dnsmasq"),
            "a package with no header must read as unavailable: {found:?}"
        );
        assert_eq!(found.len(), 2, "{found:?}");
    }

    #[test]
    fn first_unavailable_package_batches_pacman_si() {
        let _guard = env_lock();
        let bin = TempDir::new("gpuapply-batch");
        let calls = bin.path().join("pacman-calls");
        write_exe(
            bin.path(),
            "pacman",
            &format!(
                concat!(
                    "#!/bin/sh\n",
                    "printf '%s\\n' \"$*\" >> {}\n",
                    "printf 'Repository : extra\\nName : qemu-desktop\\nVersion : 1\\n\\n'\n",
                    "exit 1\n",
                ),
                calls.display()
            ),
        );
        write_exe(
            bin.path(),
            "redku-host",
            concat!(
                "#!/bin/sh\n",
                "if [ \"$1\" = pkg ] && [ \"$2\" = why ] && [ \"$3\" = libvirt ]; then\n",
                "  printf '%s\\n' 'libvirt is not in the repos.'\n",
                "  exit 0\nfi\n",
                "exit 0\n",
            ),
        );
        let _env = EnvVar::set("PATH", bin.path().to_str().unwrap());
        let got = first_unavailable_package(&["qemu-desktop", "libvirt", "dnsmasq"], false)
            .expect("libvirt must be reported unavailable");
        assert_eq!(got.package, "libvirt");
        assert_eq!(got.reason, "libvirt is not in the repos.");
        let calls = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            calls.lines().count(),
            1,
            "pacman must run exactly once: {calls}"
        );
        assert_eq!(calls.trim(), "-Si qemu-desktop libvirt dnsmasq");
    }
}
