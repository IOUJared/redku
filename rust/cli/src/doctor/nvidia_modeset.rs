//! NVIDIA boot reliability, the update guard hook, and sleep
//! units, mirroring the NVIDIA sections of
//! `doctor/reconcile_hardware.go`.

use super::kepler::{
    any_nvidia_package_installed, nvidia_init_system, nvidia_package_installed,
    nvidia_package_manager,
};

const NVIDIA_MODPROBE_CONF: &str = "options nvidia_drm modeset=1 fbdev=1\noptions nvidia NVreg_PreserveVideoMemoryAllocations=1\nblacklist nouveau\noptions nouveau modeset=0\n";
const NVIDIA_MKINITCPIO_CONF: &str = "MODULES=(nvidia nvidia_modeset nvidia_uvm nvidia_drm)\n";
const NVIDIA_DRACUT_CONF: &str =
    "force_drivers+=\" nvidia nvidia_modeset nvidia_drm \"\nadd_drivers+=\" nvidia_uvm \"\n";
const NVIDIA_VOID_SAFE_MODPROBE_CONF: &str = "# Redku keeps this file so it shadows the NVIDIA package default.\n# Nouveau remains available until DKMS produces a loadable nvidia module.\n";
const NVIDIA_VOID_SAFE_DRACUT_CONF: &str =
    "# Redku leaves NVIDIA out of the initramfs until its kernel module exists.\n";

pub(crate) fn nvidia_config_paths(hooks: &super::Hooks) -> (String, String) {
    let manager = nvidia_package_manager(hooks);
    if manager == "xbps" || manager == "dnf" {
        (
            "/etc/modprobe.d/nvidia.conf".to_string(),
            "/etc/dracut.conf.d/nvidia.conf".to_string(),
        )
    } else {
        (
            "/etc/modprobe.d/nvidia.conf".to_string(),
            "/etc/mkinitcpio.conf.d/nvidia.conf".to_string(),
        )
    }
}

fn nvidia_void_modprobe_conf(preserve: bool) -> String {
    let mut out = "options nvidia_drm modeset=1 fbdev=1\n".to_string();
    if preserve {
        out.push_str("options nvidia NVreg_PreserveVideoMemoryAllocations=1\n");
    }
    out.push_str(
        "blacklist nouveau\noptions nouveau modeset=0\nblacklist nova_core\nblacklist nova_drm\n",
    );
    out
}

fn nvidia_host_modprobe_conf(hooks: &super::Hooks) -> String {
    if nvidia_package_manager(hooks) != "xbps" {
        return NVIDIA_MODPROBE_CONF.to_string();
    }
    nvidia_void_modprobe_conf(any_nvidia_package_installed(
        hooks,
        &["nvidia", "nvidia580"],
    ))
}

pub(crate) fn nvidia_config_ok_for(manager: &str, modprobe: &str, initramfs: &str) -> bool {
    if !modprobe.contains("blacklist nouveau") || !modprobe.contains("nvidia_drm modeset=1 fbdev=1")
    {
        return false;
    }
    if manager == "xbps" {
        return modprobe.contains("blacklist nova_core")
            && initramfs.contains("force_drivers+=")
            && initramfs.contains("nvidia_drm")
            && initramfs.contains("add_drivers+=")
            && initramfs.contains("nvidia_uvm");
    }
    initramfs.contains("nvidia_drm")
}

/// Whether the nvidia kernel module exists for the installed
/// kernels. On Void every kernel must carry it; elsewhere one is
/// enough.
fn nvidia_module_on_disk(hooks: &super::Hooks) -> bool {
    let Ok(entries) = std::fs::read_dir("/usr/lib/modules") else {
        return false;
    };
    let require_every = nvidia_package_manager(hooks) == "xbps";
    let mut found = false;
    for entry in entries.flatten() {
        let kv = entry.file_name().to_string_lossy().into_owned();
        let ok = std::process::Command::new("modinfo")
            .args(["-k", &kv, "nvidia"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if ok {
            found = true;
            if !require_every {
                return true;
            }
            continue;
        }
        if require_every {
            return false;
        }
    }
    found
}

fn nvidia_driver_package_present(hooks: &super::Hooks) -> bool {
    match nvidia_package_manager(hooks).as_str() {
        "dnf" => any_nvidia_package_installed(hooks, &["akmod-nvidia", "xorg-x11-drv-nvidia"]),
        "xbps" => any_nvidia_package_installed(hooks, &["nvidia", "nvidia580", "nvidia470"]),
        _ => any_nvidia_package_installed(
            hooks,
            &[
                "nvidia-open-dkms",
                "nvidia-dkms",
                "nvidia-open",
                "nvidia",
                "nvidia-lts",
                "nvidia-open-lts",
                "nvidia-470xx-dkms",
                "nvidia-580xx-dkms",
            ],
        ),
    }
}

pub(crate) fn nvidia_driver_active_for(
    kepler: bool,
    package_present: bool,
    loaded: &[String],
) -> bool {
    if kepler && !package_present {
        return false;
    }
    if loaded.iter().any(|module| module == "nvidia") {
        return true;
    }
    package_present
}

fn nvidia_driver_active(hooks: &super::Hooks) -> bool {
    nvidia_driver_active_for(
        super::kepler::kepler_gpu_present(hooks),
        nvidia_driver_package_present(hooks),
        &super::backlight::gpu_drivers_loaded(),
    )
}

fn remove_root_files(paths: &[&str]) -> Result<(), String> {
    let mut argv: Vec<&str> = vec!["rm", "-f"];
    argv.extend(paths.iter().copied());
    crate::sys::sudo(&argv)
}

pub(crate) fn restore_nouveau_config(hooks: &super::Hooks) -> Result<(), String> {
    let (modprobe, initramfs) = nvidia_config_paths(hooks);
    if nvidia_package_manager(hooks) != "xbps" {
        return remove_root_files(&[&modprobe, &initramfs]);
    }
    super::snapper::write_root_file(&modprobe, NVIDIA_VOID_SAFE_MODPROBE_CONF, "0644")?;
    super::snapper::write_root_file(&initramfs, NVIDIA_VOID_SAFE_DRACUT_CONF, "0644")
}

fn void_kernel_series_from(packages: &str) -> Vec<String> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in packages.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[0] != "ii" {
            continue;
        }
        let name = fields[1];
        let base = name.split('-').next().unwrap_or(name);
        let valid = base.strip_prefix("linux").is_some_and(|rest| {
            // ^linux[0-9]+\.[0-9]+$
            let mut parts = rest.split('.');
            match (parts.next(), parts.next(), parts.next()) {
                (Some(major), Some(minor), None) => {
                    !major.is_empty()
                        && major.chars().all(|c| c.is_ascii_digit())
                        && !minor.is_empty()
                        && minor.chars().all(|c| c.is_ascii_digit())
                }
                _ => false,
            }
        });
        if valid && seen.insert(base.to_string()) {
            out.push(base.to_string());
        }
    }
    out
}

pub(crate) fn rebuild_initramfs(hooks: &super::Hooks) -> Result<(), String> {
    match nvidia_package_manager(hooks).as_str() {
        "dnf" => crate::sys::sudo(&["dracut", "--regenerate-all", "--force"]),
        "xbps" => {
            let packages = (hooks.xbps_package_list)();
            let series = void_kernel_series_from(&packages);
            if series.is_empty() {
                return Err("no installed Void kernel series found".to_string());
            }
            for kernel in &series {
                crate::sys::sudo(&["xbps-reconfigure", "-f", kernel])?;
            }
            Ok(())
        }
        _ => {
            if crate::sys::look_path("limine-mkinitcpio").is_some() {
                crate::sys::sudo(&["limine-mkinitcpio"])
            } else {
                crate::sys::sudo(&["mkinitcpio", "-P"])
            }
        }
    }
}

pub(crate) fn nvidia_initramfs_advice(hooks: &super::Hooks) -> String {
    match nvidia_package_manager(hooks).as_str() {
        "dnf" => redku_i18n::t("sudo dracut --regenerate-all --force").to_string(),
        "xbps" => redku_i18n::t("sudo xbps-reconfigure -fa").to_string(),
        _ => redku_i18n::t("sudo limine-mkinitcpio  (or: sudo mkinitcpio -P)").to_string(),
    }
}

fn nvidia_recommended_void_package(hooks: &super::Hooks) -> &'static str {
    if super::kepler::kepler_gpu_present(hooks) {
        return "nvidia470";
    }
    let pci = (hooks.nvidia_pci_output)().to_lowercase();
    if pci.contains("gm") || pci.contains("gp") || pci.contains("gv") {
        return "nvidia580";
    }
    "nvidia"
}

fn nvidia_missing_module_detail(hooks: &super::Hooks) -> String {
    const RESTORED: &str = "no nvidia module exists for the installed kernel(s); restored nouveau and rebuilt the initramfs so the next boot has a display.";
    let manager = nvidia_package_manager(hooks);
    if manager == "dnf" {
        return redku_i18n::tf(
            "%s Fedora keeps Nouveau active in this release; proprietary driver changes are left to the user",
            &[&RESTORED],
        );
    }
    let pkg = if manager == "xbps" {
        nvidia_recommended_void_package(hooks).to_string()
    } else {
        "nvidia-open".to_string()
    };
    format!(
        "{RESTORED} {}, then run redku doctor again to switch back",
        (hooks.install_advice)(&[pkg])
    )
}

pub(crate) fn reconcile_nvidia_modeset(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let manager = nvidia_package_manager(hooks);
    if manager == "dnf" {
        if !(hooks.nvidia_pci_output)()
            .to_lowercase()
            .contains("nvidia")
        {
            return super::ok_res(redku_i18n::t("no NVIDIA GPU detected"));
        }
        if crate::sys::exists(&(hooks.nvidia_module_dir)()) {
            return super::ok_res(redku_i18n::t(
                "the proprietary NVIDIA driver is loaded; Redku leaves its setup on Fedora to you",
            ));
        }
        return super::note_res(redku_i18n::t(
            "Fedora keeps Nouveau active for NVIDIA graphics in this release; proprietary driver installation is a manual step",
        ))
        .with_fix(redku_i18n::t(
            "enable RPM Fusion, install its `akmod-nvidia` package, wait for the kernel module build, then run `sudo dracut --regenerate-all --force` and reboot",
        ));
    }
    if !nvidia_driver_active(hooks) {
        return super::ok_res(redku_i18n::t("no proprietary NVIDIA driver in use"));
    }
    let (modprobe_path, initramfs_path) = nvidia_config_paths(hooks);
    let modprobe = super::report::read_file_safe(&modprobe_path);
    let blacklist = modprobe.contains("blacklist nouveau");
    let module_missing = !nvidia_module_on_disk(hooks);
    if module_missing && (blacklist || manager == "xbps") {
        if check_only {
            return super::would_res(redku_i18n::t(
                "nouveau is blacklisted but no nvidia module exists for any installed kernel; the session cannot start (the SDDM login loop)",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor  (restores nouveau, rebuilds the initramfs)",
            ));
        }
        if let Err(err) = (hooks.restore_nouveau_config)() {
            if manager == "pacman" {
                return super::fail_res(redku_i18n::tf(
                    "could not remove the stale NVIDIA config: %v",
                    &[&err],
                ))
                .with_fix(redku_i18n::t(
                    "sudo rm /etc/modprobe.d/nvidia.conf /etc/mkinitcpio.conf.d/nvidia.conf && sudo mkinitcpio -P",
                ));
            }
            return super::fail_res(redku_i18n::tf(
                "could not restore the safe NVIDIA config: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::tf(
                "restore Nouveau in %s and %s",
                &[&modprobe_path, &initramfs_path],
            ));
        }
        if let Err(err) = (hooks.rebuild_kepler_nouveau)() {
            return super::warn_res(redku_i18n::tf(
                "restored Nouveau, but the initramfs rebuild failed: %v",
                &[&err],
            ))
            .with_fix(nvidia_initramfs_advice(hooks));
        }
        return super::fixed_res(nvidia_missing_module_detail(hooks));
    }
    let initramfs = super::report::read_file_safe(&initramfs_path);
    if nvidia_config_ok_for(&manager, &modprobe, &initramfs) {
        return super::ok_res(redku_i18n::t(
            "NVIDIA modeset + fbdev + nouveau blacklist in place",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "NVIDIA driver in use but nouveau is not blacklisted / DRM modeset + fbdev not set; the GPU or an external display can fail to come up on some boots",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor  (writes /etc/modprobe.d/nvidia.conf and rebuilds the initramfs)",
        ));
    }
    if let Err(err) =
        super::snapper::write_root_file(&modprobe_path, &nvidia_host_modprobe_conf(hooks), "0644")
    {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&modprobe_path, &err],
        ))
        .with_fix(redku_i18n::t("re-run with sudo access"));
    }
    let initramfs_conf = if manager == "xbps" {
        NVIDIA_DRACUT_CONF
    } else {
        NVIDIA_MKINITCPIO_CONF
    };
    if let Err(err) = super::snapper::write_root_file(&initramfs_path, initramfs_conf, "0644") {
        return super::fail_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&initramfs_path, &err],
        ))
        .with_fix(redku_i18n::t("re-run with sudo access"));
    }
    if let Err(err) = (hooks.rebuild_kepler_nouveau)() {
        return super::warn_res(redku_i18n::tf(
            "wrote the NVIDIA reliability config, but the initramfs rebuild failed: %v",
            &[&err],
        ))
        .with_fix(nvidia_initramfs_advice(hooks));
    }
    super::fixed_res(redku_i18n::t(
        "blacklisted nouveau, enabled NVIDIA DRM modeset, and rebuilt the initramfs",
    ))
}

// ---- NVIDIA update guard hook --------------------------------------------------

const NVIDIA_GUARD_HOOK_PATH: &str = "/etc/pacman.d/hooks/redku-nvidia.hook";
const NVIDIA_GUARD_HOOK: &str = r#"[Trigger]
Operation=Install
Operation=Upgrade
Operation=Remove
Type=Path
Target=usr/lib/modules/*/vmlinuz

[Trigger]
Operation=Install
Operation=Upgrade
Operation=Remove
Type=Package
Target=nvidia*
Target=lib32-nvidia*
Target=libva-nvidia-driver
Target=linux-*-nvidia*

[Action]
Description=Redku: reconciling NVIDIA modules and the initramfs (guards the login loop)...
When=PostTransaction
NeedsTargets
Exec=/usr/bin/redku-nvidia-guard
"#;

const VOID_NVIDIA_GUARD_HOOK_PATH: &str = "/etc/kernel.d/post-install/15-redku-nvidia";
const VOID_NVIDIA_GUARD_HOOK: &str = r##"#!/bin/sh
# Runs after 10-dkms and before 20-initramfs. The latter builds the image from
# the policy this hook writes, so a failed DKMS build cannot hide nouveau.

set -eu

kernel=${2:-}
[ -n "$kernel" ] || exit 0

modprobe_conf=${REDKU_MODPROBE_CONF:-/etc/modprobe.d/nvidia.conf}
dracut_conf=${REDKU_DRACUT_CONF:-/etc/dracut.conf.d/nvidia.conf}
mkdir -p "$(dirname "$modprobe_conf")" "$(dirname "$dracut_conf")"
modules_dir=${REDKU_MODULES_DIR:-/usr/lib/modules}

modules_ready() {
  modinfo -k "$kernel" nvidia >/dev/null 2>&1 || return 1
  for tree in "$modules_dir"/*; do
    [ -d "$tree" ] || continue
    version=${tree##*/}
    modinfo -k "$version" nvidia >/dev/null 2>&1 || return 1
  done
}

preserve=0
if xbps-query nvidia >/dev/null 2>&1 || xbps-query nvidia580 >/dev/null 2>&1; then
  preserve=1
fi

if modules_ready; then
  {
    printf '%s\n' 'options nvidia_drm modeset=1 fbdev=1'
    [ "$preserve" -eq 1 ] && printf '%s\n' 'options nvidia NVreg_PreserveVideoMemoryAllocations=1'
    printf '%s\n' 'blacklist nouveau' 'options nouveau modeset=0' 'blacklist nova_core' 'blacklist nova_drm'
  } >"$modprobe_conf"
  cat >"$dracut_conf" <<'EOF'
force_drivers+=" nvidia nvidia_modeset nvidia_drm "
add_drivers+=" nvidia_uvm "
EOF
else
  cat >"$modprobe_conf" <<'EOF'
# Redku keeps this file so it shadows the NVIDIA package default.
# Nouveau remains available until DKMS produces a loadable nvidia module.
EOF
  cat >"$dracut_conf" <<'EOF'
# Redku leaves NVIDIA out of the initramfs until its kernel module exists.
EOF
  logger -t redku-nvidia "nvidia module missing for $kernel after DKMS; leaving nouveau available" || true
fi
"##;

fn nvidia_guard_hook_ok(got: &str) -> bool {
    got.trim() == NVIDIA_GUARD_HOOK.trim()
}

fn nvidia_guard_hook_ok_for(manager: &str, got: &str, executable: bool) -> bool {
    if manager == "xbps" {
        return executable && got.trim() == VOID_NVIDIA_GUARD_HOOK.trim();
    }
    nvidia_guard_hook_ok(got)
}

fn nvidia_guard_spec(hooks: &super::Hooks) -> (String, String, &'static str, bool) {
    if nvidia_package_manager(hooks) == "xbps" {
        return (
            VOID_NVIDIA_GUARD_HOOK_PATH.to_string(),
            VOID_NVIDIA_GUARD_HOOK.to_string(),
            "0755",
            true,
        );
    }
    (
        NVIDIA_GUARD_HOOK_PATH.to_string(),
        NVIDIA_GUARD_HOOK.to_string(),
        "0644",
        false,
    )
}

pub(crate) fn reconcile_nvidia_guard_hook(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if nvidia_package_manager(hooks) == "dnf" {
        return super::ok_res(redku_i18n::t(
            "Fedora kernel-module packages manage their own update hooks",
        ));
    }
    if !nvidia_driver_active(hooks) {
        return super::ok_res(redku_i18n::t("no proprietary NVIDIA driver in use"));
    }
    let manager = nvidia_package_manager(hooks);
    let (path, content, mode, needs_exec) = nvidia_guard_spec(hooks);
    let mut executable = true;
    if needs_exec {
        executable = std::fs::metadata(&path)
            .map(|info| {
                use std::os::unix::fs::PermissionsExt as _;
                info.permissions().mode() & 0o111 != 0
            })
            .unwrap_or(false);
    }
    if nvidia_guard_hook_ok_for(&manager, &super::report::read_file_safe(&path), executable) {
        return super::ok_res(redku_i18n::t("NVIDIA update guard hook in place"));
    }
    if check_only {
        if manager == "xbps" {
            return super::would_res(redku_i18n::t(
                "the NVIDIA post-install kernel hook is missing, stale, or not executable; a failed DKMS rebuild could leave nouveau blacklisted for the new kernel",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor  (installs /etc/kernel.d/post-install/15-redku-nvidia)",
            ));
        }
        return super::would_res(redku_i18n::t(
            "the NVIDIA update guard pacman hook is missing or stale; a failed DKMS rebuild on a kernel update could strand the box at the SDDM login (the login loop)",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor  (installs /etc/pacman.d/hooks/redku-nvidia.hook)",
        ));
    }
    if let Err(err) = super::snapper::write_root_file(&path, &content, mode) {
        return super::fail_res(redku_i18n::tf("could not write %s: %v", &[&path, &err]))
            .with_fix(redku_i18n::t("re-run with sudo access"));
    }
    super::fixed_res(redku_i18n::t(
        "installed the NVIDIA update guard hook so a failed DKMS rebuild can't strand the login",
    ))
}

// ---- NVIDIA sleep integration --------------------------------------------------

const NVIDIA_SLEEP_UNITS: &[&str] = &[
    "nvidia-suspend.service",
    "nvidia-hibernate.service",
    "nvidia-resume.service",
];
const NVIDIA_UNIT_DIR: &str = "/usr/lib/systemd/system";
const NVIDIA_ELOGIND_SLEEP_HOOK: &str = "/usr/libexec/elogind/system-sleep/nvidia.sh";

pub(crate) fn plan_nvidia_sleep_units(
    nvidia_active: bool,
    exists: &std::collections::HashMap<String, bool>,
    enabled: &std::collections::HashMap<String, bool>,
) -> (Vec<String>, String) {
    if !nvidia_active {
        return (
            Vec::new(),
            "no proprietary NVIDIA driver in use".to_string(),
        );
    }
    for unit in NVIDIA_SLEEP_UNITS {
        if !exists.get(*unit).copied().unwrap_or(false) {
            return (
                Vec::new(),
                "the NVIDIA sleep units are not installed on this machine".to_string(),
            );
        }
    }
    let missing: Vec<String> = NVIDIA_SLEEP_UNITS
        .iter()
        .filter(|unit| !enabled.get(**unit).copied().unwrap_or(false))
        .map(|unit| unit.to_string())
        .collect();
    if missing.is_empty() {
        return (Vec::new(), "the NVIDIA sleep units are enabled".to_string());
    }
    (missing, String::new())
}

pub(crate) fn plan_nvidia_elogind_hook(
    nvidia_active: bool,
    branch_ships_hook: bool,
    hook_exists: bool,
) -> (bool, String) {
    if !nvidia_active {
        return (false, "no proprietary NVIDIA driver in use".to_string());
    }
    if !branch_ships_hook {
        return (
            false,
            "the installed NVIDIA branch uses the kernel suspend path and does not ship an elogind sleep hook"
                .to_string(),
        );
    }
    if hook_exists {
        return (
            false,
            "the NVIDIA elogind sleep hook is installed".to_string(),
        );
    }
    (true, String::new())
}

fn sleep_verdict_text(verdict: &str) -> String {
    match verdict {
        "no proprietary NVIDIA driver in use"
        | "the NVIDIA sleep units are not installed on this machine"
        | "the NVIDIA sleep units are enabled"
        | "the installed NVIDIA branch uses the kernel suspend path and does not ship an elogind sleep hook"
        | "the NVIDIA elogind sleep hook is installed" => redku_i18n::t(verdict_text_key(verdict)).to_string(),
        other => other.to_string(),
    }
}

fn verdict_text_key(verdict: &str) -> &'static str {
    match verdict {
        "no proprietary NVIDIA driver in use" => "no proprietary NVIDIA driver in use",
        "the NVIDIA sleep units are not installed on this machine" => {
            "the NVIDIA sleep units are not installed on this machine"
        }
        "the NVIDIA sleep units are enabled" => "the NVIDIA sleep units are enabled",
        "the installed NVIDIA branch uses the kernel suspend path and does not ship an elogind sleep hook" => {
            "the installed NVIDIA branch uses the kernel suspend path and does not ship an elogind sleep hook"
        }
        _ => "the NVIDIA elogind sleep hook is installed",
    }
}

pub(crate) fn reconcile_nvidia_sleep_units(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if nvidia_init_system(hooks) == "runit" {
        let active = nvidia_driver_active(hooks);
        let ships_hook = any_nvidia_package_installed(hooks, &["nvidia", "nvidia580"]);
        let hook_exists = crate::sys::exists(NVIDIA_ELOGIND_SLEEP_HOOK);
        let (missing, verdict) = plan_nvidia_elogind_hook(active, ships_hook, hook_exists);
        if !verdict.is_empty() {
            return super::ok_res(sleep_verdict_text(&verdict));
        }
        if missing {
            let pkg = if nvidia_package_installed(hooks, "nvidia580") {
                "nvidia580"
            } else {
                "nvidia"
            };
            return super::warn_res(redku_i18n::t(
                "the NVIDIA elogind sleep hook is missing, so VRAM may not survive suspend",
            ))
            .with_fix((hooks.install_advice)(&[pkg.to_string()]));
        }
    }

    let mut exists: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut enabled: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for unit in NVIDIA_SLEEP_UNITS {
        exists.insert(
            unit.to_string(),
            crate::sys::exists(&format!("{NVIDIA_UNIT_DIR}/{unit}")),
        );
        enabled.insert(unit.to_string(), crate::sys::unit_enabled(unit));
    }
    let (missing, verdict) =
        plan_nvidia_sleep_units(nvidia_driver_active(hooks), &exists, &enabled);
    if !verdict.is_empty() {
        return super::ok_res(sleep_verdict_text(&verdict));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "the NVIDIA sleep units (%s) are disabled, so VRAM is not saved across suspend the way the installer sets up; a box with the kernel suspend notifier off wakes to a corrupted session",
            &[&missing.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor  (enables them with sudo systemctl)",
        ));
    }
    let mut argv: Vec<&str> = vec!["systemctl", "enable"];
    argv.extend(missing.iter().map(String::as_str));
    if let Err(err) = crate::sys::sudo(&argv) {
        return super::fail_res(redku_i18n::tf(
            "could not enable %s: %v",
            &[&missing.join(", "), &err],
        ))
        .with_fix(redku_i18n::tf(
            "sudo systemctl enable %s",
            &[&missing.join(" ")],
        ));
    }
    super::fixed_res(redku_i18n::t(
        "enabled the NVIDIA sleep units so VRAM is preserved across suspend, matching the installer's contract",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_config_ok_cases() {
        let good_modprobe = "blacklist nouveau\noptions nvidia_drm modeset=1 fbdev=1\n";
        assert!(nvidia_config_ok_for(
            "pacman",
            good_modprobe,
            "MODULES=(nvidia_drm)"
        ));
        assert!(!nvidia_config_ok_for(
            "pacman",
            "options nvidia_drm modeset=1 fbdev=1\n",
            "nvidia_drm"
        ));
        assert!(!nvidia_config_ok_for(
            "pacman",
            good_modprobe,
            "MODULES=()\n"
        ));
        let void_modprobe =
            "blacklist nouveau\noptions nvidia_drm modeset=1 fbdev=1\nblacklist nova_core\n";
        let void_initramfs = "force_drivers+=\" nvidia_drm \"\nadd_drivers+=\" nvidia_uvm \"\n";
        assert!(nvidia_config_ok_for("xbps", void_modprobe, void_initramfs));
        assert!(!nvidia_config_ok_for("xbps", good_modprobe, void_initramfs));
    }

    #[test]
    fn void_kernel_series_cases() {
        let packages = "ii linux6.12-...\nii linux6.6-...\nii mahoux-1.0\namd64\n";
        assert_eq!(void_kernel_series_from(packages), ["linux6.12", "linux6.6"]);
        assert!(void_kernel_series_from("").is_empty());
    }

    #[test]
    fn sleep_plan_cases() {
        let names: Vec<String> = NVIDIA_SLEEP_UNITS.iter().map(|s| s.to_string()).collect();
        let all: std::collections::HashMap<String, bool> =
            names.iter().map(|n| (n.clone(), true)).collect();
        let (missing, verdict) = plan_nvidia_sleep_units(true, &all, &all);
        assert!(
            missing.is_empty() && verdict.contains("enabled"),
            "{verdict}"
        );

        let mut enabled = all.clone();
        enabled.insert("nvidia-resume.service".to_string(), false);
        let (missing, verdict) = plan_nvidia_sleep_units(true, &all, &enabled);
        assert_eq!(missing, ["nvidia-resume.service"]);
        assert!(verdict.is_empty());

        let (missing, verdict) = plan_nvidia_sleep_units(false, &all, &all);
        assert!(
            missing.is_empty() && verdict.contains("no proprietary"),
            "{verdict}"
        );

        let mut exists = all.clone();
        exists.insert("nvidia-hibernate.service".to_string(), false);
        let (_missing, verdict) = plan_nvidia_sleep_units(true, &exists, &all);
        assert!(verdict.contains("not installed"), "{verdict}");
    }

    #[test]
    fn elogind_hook_plan_cases() {
        let (missing, verdict) = plan_nvidia_elogind_hook(false, true, false);
        assert!(!missing && verdict.contains("no proprietary"), "{verdict}");
        let (missing, verdict) = plan_nvidia_elogind_hook(true, false, false);
        assert!(
            !missing && verdict.contains("kernel suspend path"),
            "{verdict}"
        );
        let (missing, verdict) = plan_nvidia_elogind_hook(true, true, true);
        assert!(!missing && verdict.contains("installed"), "{verdict}");
        let (missing, verdict) = plan_nvidia_elogind_hook(true, true, false);
        assert!(missing && verdict.is_empty());
    }
}
