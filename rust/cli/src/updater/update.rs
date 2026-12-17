//! Foundations of the update orchestration that `update.go`'s command
//! entry points share: the single-run flock, the packaged-binary lookup,
//! and the ordered step list. The big `Update` flow lands in this module
//! with its own slice.

use std::fs::File;
use std::path::PathBuf;

use crate::sys;
use crate::updater::runstate::RunStep;

/// Takes an exclusive, non-blocking flock so only one `redku update` runs
/// at a time. `Ok(Some(file))` when acquired — the caller keeps the file
/// open for the run's lifetime and closing it releases the lock.
/// `Ok(None)` when the lock file cannot even be created (proceed
/// best-effort). `Err` when another update already holds it. Mirrors
/// Go's `acquireUpdateLock`; the fd is close-on-exec, so a later run
/// re-acquires it cleanly.
pub(crate) fn acquire_update_lock() -> Result<Option<File>, String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::AsRawFd as _;
    let path = PathBuf::from(sys::xdg("XDG_RUNTIME_DIR", ".cache")).join("redku-update.lock");
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o644)
        .open(&path)
    {
        Ok(file) => file,
        Err(_) => return Ok(None), // cannot create a lock file -> never block the update
    };
    // SAFETY: fd is a live file descriptor owned by `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(redku_i18n::t(
            "another redku update is already running; wait for it to finish",
        )
        .to_string());
    }
    Ok(Some(file))
}

/// The packaged binary for `name`: `/usr/bin/<name>` when the package
/// shipped it, else the bare name (a pure checkout falls back to PATH,
/// where the just-deployed build is the right one). Mirrors Go's
/// `pkgBin`.
pub(crate) fn pkg_bin(name: &str) -> String {
    let packaged = format!("/usr/bin/{name}");
    if sys::exists(&packaged) {
        packaged
    } else {
        name.to_string()
    }
}

/// The ordered stages `redku update` publishes (Go's `updateSteps`).
#[allow(dead_code)] // the update slice's step list
pub(crate) fn update_steps() -> Vec<RunStep> {
    [
        ("snapshot", "Taking a snapshot"),
        ("system", "Updating the system packages"),
        ("aur", "Updating AUR packages"),
        ("flatpak", "Updating Flatpak apps"),
        ("apply", "Applying the new configuration"),
        ("reload", "Reloading the desktop"),
        ("doctor", "Healing the system"),
        ("finalize", "Finishing up"),
    ]
    .iter()
    .map(|(key, label)| RunStep {
        key: key.to_string(),
        label: redku_i18n::t(label).to_string(),
        ..RunStep::default()
    })
    .collect()
}

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::updater::bootmenu;
use crate::updater::runstate::{self, progress};
use crate::updater::upgradelog::{self, UpgradeError};
use crate::updater::{package_owner, update_init_system, update_package_manager, Hooks};

const SNAPSHOT_CONFIG: &str = "root";

// RyokuOverwriteGlob names the redku-desktop-owned paths that earlier
// deploys seeded unowned before the package began owning them. Every
// redku-desktop (re)install --overwrites these, or the first upgrade
// aborts the whole transaction. Keep in sync with the doctor's
// ryokuSystemGlobs.
pub(crate) const REDKU_OVERWRITE_GLOB: &str = "/usr/bin/redku-*,\
/usr/lib/systemd/system/redku-*,\
/usr/lib/initcpio/install/redku-*,\
/usr/share/polkit-1/rules.d/*redku*.rules,\
/usr/share/plymouth/themes/redku/*,\
/usr/share/redku/boot/*,\
/usr/share/redku/lockscreen/redku-*,\
/usr/share/redku/lockscreen/install-qylock,\
/etc/systemd/logind.conf.d/10-redku-lid.conf,\
/etc/boot/hooks/post.d/*redku*,\
/etc/modules-load.d/*redku*,\
/usr/lib/udev/rules.d/*redku*.rules,\
/usr/local/share/applications/mimeapps.list,\
/usr/lib/environment.d/*redku*,\
/usr/share/redku/xdg/dbus-1/services/*,\
/usr/share/redku/brand/*,\
/usr/share/redku/npmrc";

/// An update failure: plain (main prints it and exits 1) or already
/// shown in full by the console (main exits 1 silently).
#[derive(Debug, Clone)]
pub enum UpdateError {
    Plain(String),
    Reported(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::Plain(message) | UpdateError::Reported(message) => {
                write!(f, "{message}")
            }
        }
    }
}

impl UpdateError {
    pub fn message(&self) -> &str {
        match self {
            UpdateError::Plain(message) | UpdateError::Reported(message) => message,
        }
    }
}

// The Hub's plumbing options are answered above (only the first
// argument is read), so they are named here too rather than refused in
// any other position.
const UPDATE_OPTIONS: [&str; 8] = [
    "-v",
    "--verbose",
    "--system",
    "--full",
    "--gui",
    "--gui-host",
    "--auth",
    "--cancel",
];

// readUpdateOptions reports whether the run was only asking for help, and
// the first option this command does not know.
fn read_update_options(args: &[String]) -> (bool, String) {
    for arg in args {
        if arg == "-h" || arg == "--help" {
            return (true, String::new());
        }
        if !arg.starts_with('-') || UPDATE_OPTIONS.contains(&arg.as_str()) {
            continue;
        }
        return (false, arg.clone());
    }
    (false, String::new())
}

fn update_usage() -> String {
    redku_i18n::t(
        "usage: redku update [options]\n\nRe-lays the configuration, reloads the desktop and heals what the doctor\nfinds. The packages this box has installed stay as they are unless --system.\n\n  --system, --full    update the system packages too\n  -v, --verbose       keep the full package output on screen\n  -h, --help          show this\n",
    )
    .to_string()
}

/// Whether / has room for an update (the download, the new packages, and
/// a copy-on-write snapshot). A statfs it cannot read never blocks. The
/// returned string is the human-readable free size.
fn enough_free_space() -> (String, bool) {
    let (free, ok) = sys::free_bytes("/");
    if !ok {
        return (String::new(), true);
    }
    (human_bytes(free), free >= (1 << 30))
}

fn human_bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{} MiB", n >> 20)
    } else {
        format!("{n} bytes")
    }
}

/// Caches the sudo credential once, up front, on the real terminal, so
/// every escalation the rest of the update makes finds it instead of
/// prompting. Best-effort.
fn prime_sudo(hooks: &Hooks) {
    if runstate::update_ui() == "hub" || !(hooks.prime_sudo_tty)() {
        return;
    }
    if (hooks.prime_sudo_run)("sudo", &["-n", "true"]).is_ok() {
        return;
    }
    let _ = (hooks.prime_sudo_run)("sudo", &["-v"]);
}

// snapshotDesc labels the pre-update snapshot with the version being
// updated from.
fn snapshot_desc() -> String {
    let version = short_commit(&sys::installed_version());
    if version.is_empty() {
        "redku-update".to_string()
    } else {
        format!("redku-update (from {version})")
    }
}

// releaseLine names what the box runs: the installed package version.
fn release_line() -> String {
    let version = sys::installed_version();
    if !version.is_empty() {
        version
    } else {
        redku_i18n::t("Local").to_string()
    }
}

fn dnf_command_name() -> String {
    if sys::has("dnf5") {
        "dnf5".to_string()
    } else {
        "dnf".to_string()
    }
}

// systemUpgradeArgs is the user's lane, run only by `redku update
// --system`: the full sysupgrade, kernel included.
fn system_upgrade_args() -> Vec<String> {
    match update_package_manager().as_str() {
        "xbps" => vec![
            "sudo".into(),
            "env".into(),
            "REDKU_MANAGED_UPDATE=1".into(),
            "xbps-install".into(),
            "-Syu".into(),
        ],
        "dnf" => vec![
            "sudo".into(),
            "env".into(),
            "REDKU_MANAGED_UPDATE=1".into(),
            dnf_command_name(),
            "upgrade".into(),
            "-y".into(),
            "--refresh".into(),
        ],
        _ => vec![
            "sudo".into(),
            "env".into(),
            "SNAP_PAC_SKIP=y".into(),
            "REDKU_MANAGED_UPDATE=1".into(),
            "pacman".into(),
            "-Syu".into(),
            "--noconfirm".into(),
            "--overwrite".into(),
            REDKU_OVERWRITE_GLOB.to_string(),
        ],
    }
}

fn run_aur_upgrade() -> Result<(), UpgradeError> {
    upgradelog::run_inhibited(
        "AUR package upgrade",
        &[
            "yay".to_string(),
            "-Sua".to_string(),
            "--noconfirm".to_string(),
        ],
    )
}

fn flatpak_updatable() -> bool {
    if !sys::has("flatpak") {
        return false;
    }
    match sys::run_out("flatpak", &["remotes", "--columns=name"]) {
        Ok(out) => !out.trim().is_empty(),
        Err(_) => false,
    }
}

fn run_flatpak_upgrade() -> Result<(), UpgradeError> {
    upgradelog::run_inhibited(
        "Flatpak app upgrade",
        &[
            "flatpak".to_string(),
            "update".to_string(),
            "--noninteractive".to_string(),
            "--assumeyes".to_string(),
        ],
    )
}

const NVIDIA_MODULE_VERSION_PATH: &str = "/sys/module/nvidia/version";

/// The version pair that decides whether newly installed NVIDIA userspace
/// can still talk to the module loaded by the running kernel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NvidiaRestartStatus {
    pub present: bool,
    pub loaded: String,
    pub installed: String,
    pub pending: bool,
}

/// Keeps the filesystem and command probes injectable. A missing loaded
/// module or a failed modinfo lookup is unknown, never a restart warning.
pub(crate) fn detect_nvidia_restart(
    read_file: &dyn Fn(&str) -> Result<String, String>,
    installed_version: &dyn Fn() -> Result<String, String>,
) -> NvidiaRestartStatus {
    let Ok(raw) = read_file(NVIDIA_MODULE_VERSION_PATH) else {
        return NvidiaRestartStatus::default();
    };
    let loaded = raw.trim().to_string();
    if loaded.is_empty() {
        return NvidiaRestartStatus::default();
    }
    let mut status = NvidiaRestartStatus {
        present: true,
        loaded,
        ..NvidiaRestartStatus::default()
    };
    let Ok(installed) = installed_version() else {
        return status;
    };
    status.installed = installed.trim().to_string();
    status.pending = !status.installed.is_empty() && status.installed != status.loaded;
    status
}

/// Asks kmod for the nvidia module installed for the running kernel.
fn installed_nvidia_module_version() -> Result<String, String> {
    let output = std::process::Command::new("modinfo")
        .args(["-F", "version", "nvidia"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(sys::exit_status_string(&output.status))
    }
}

fn update_nvidia_restart_status() -> NvidiaRestartStatus {
    detect_nvidia_restart(
        &|path| std::fs::read_to_string(path).map_err(|e| e.to_string()),
        &installed_nvidia_module_version,
    )
}

/// Shared by the doctor's warning and the update completion result so
/// both surfaces give the same instruction.
pub(crate) fn nvidia_restart_notice(status: &NvidiaRestartStatus) -> String {
    if !status.pending {
        return String::new();
    }
    redku_i18n::tf(
        "The graphics driver was updated from %s to %s; restart the computer before logging out, or the next login opens on a black screen.",
        &[&status.loaded, &status.installed],
    )
}

// dbRejection reports whether a pacman failure is a database/signature
// rejection rather than a dependency, conflict or download error. Only
// pacman's own error: lines count.
#[allow(dead_code)] // uncalled in Go too; kept with its test
pub(crate) fn db_rejection(err: &UpgradeError) -> bool {
    let msg = match err {
        UpgradeError::Transaction(tx) => tx.reasons.join("; "),
        UpgradeError::Plain(message) => message.clone(),
    };
    let msg = msg.to_lowercase();
    [
        "invalid or corrupted",
        "signature",
        "database",
        "could not read db",
    ]
    .iter()
    .any(|needle| msg.contains(needle))
}

// unownedFiles keeps only the paths no installed package owns.
#[allow(dead_code)] // uncalled in Go too; kept with its owner seam
fn unowned_files(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for path in paths {
        if path.is_empty() || !seen.insert(path.as_str()) {
            continue;
        }
        if package_owner(path).is_empty() {
            out.push(path.clone());
        }
    }
    out
}

fn privileged(hooks: &Hooks, argv: &[String]) -> Result<(), String> {
    (hooks.privileged)(argv)
}

// prowlDecide is the pure update decision for prowl. Pinned so the
// dev-vs-packaged branch cannot regress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProwlAction {
    Noop,
    Managed,
    SelfUpdate,
}

fn prowl_decide(on_path: bool, pacman_owned: bool) -> ProwlAction {
    if !on_path {
        return ProwlAction::Noop;
    }
    if pacman_owned {
        return ProwlAction::Managed;
    }
    ProwlAction::SelfUpdate
}

// prowlManagedLine names the package manager that owns prowl.
fn prowl_managed_line(manager: &str) -> String {
    if manager.is_empty() {
        redku_i18n::t("prowl comes from a package; refreshed with the system packages").to_string()
    } else {
        redku_i18n::tf(
            "prowl is managed by %s; refreshed with the system packages",
            &[&manager],
        )
    }
}

fn prowl_package_owned(path: &str) -> bool {
    !package_owner(path).is_empty()
}

// prowlRefresh keeps a dev box's prowl current after an update. A
// packaged box already got it with the rest of the system packages.
fn prowl_refresh() {
    let Some(path) = sys::look_path("prowl") else {
        return;
    };
    match prowl_decide(true, prowl_package_owned(&path)) {
        ProwlAction::Noop => {}
        ProwlAction::Managed => {
            let manager = sys::run_out("redku-host", &["pkgmgr"])
                .map(|out| out.trim().to_string())
                .unwrap_or_default();
            runstate::progress().detailf(prowl_managed_line(&manager));
        }
        ProwlAction::SelfUpdate => {
            runstate::progress().detailf(redku_i18n::t("Updating prowl").to_string());
            if let Err(err) = sys::run(&path, &["update"]) {
                eprintln!(
                    "{}",
                    redku_i18n::tf("warning: prowl update failed: %v", &[&err])
                );
            }
        }
    }
}

// clearStalePacmanLock mirrors the doctor's lock reconciler right before
// the system upgrade: a db.lck left by a crashed pacman would fail the
// very update healing the box. A lock owned by a live pacman is left alone.
#[allow(dead_code)] // uncalled in Go too
fn clear_stale_pacman_lock(hooks: &Hooks) {
    if update_package_manager() != "pacman" {
        return;
    }
    const LOCK: &str = "/var/lib/pacman/db.lck";
    if !sys::exists(LOCK) {
        return;
    }
    let running = std::process::Command::new("pgrep")
        .args(["-x", "pacman"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if running {
        return;
    }
    runstate::progress()
        .logf(redku_i18n::t("Removing a stale pacman lock (no pacman running)").to_string());
    let _ = privileged(
        hooks,
        &["rm".to_string(), "-f".to_string(), LOCK.to_string()],
    );
}

// --- snapper helpers offer ---------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct SnapHelpers {
    pub manager: String,
    pub root_btrfs: bool,
    pub snapper: bool,
    pub snapper_configured: bool,
    pub snap_pac: bool,
    pub limine_sync: bool,
    pub limine: bool,
}

fn gather_snap_helpers() -> SnapHelpers {
    SnapHelpers {
        manager: update_package_manager(),
        root_btrfs: sys::is_btrfs("/"),
        snapper: sys::has("snapper"),
        snapper_configured: sys::exists("/etc/snapper/configs/root"),
        snap_pac: sys::pkg_installed("snap-pac"),
        limine_sync: sys::pkg_installed("limine-snapper-sync"),
        limine: sys::pkg_installed("limine"),
    }
}

// wantedSnapperHelpers: which snapshot helpers to offer, given the
// facts. Pure, so the gating is unit-testable without touching /etc or
// pacman.
pub(crate) fn wanted_snapper_helpers(helpers: &SnapHelpers) -> Vec<String> {
    if helpers.manager == "dnf" || !helpers.root_btrfs || !helpers.snapper {
        return Vec::new();
    }
    if helpers.manager == "xbps" && !helpers.snapper_configured {
        return Vec::new();
    }
    let mut want: Vec<String> = Vec::new();
    if helpers.manager != "xbps" && !helpers.snap_pac {
        want.push("snap-pac".to_string());
    }
    if !helpers.limine_sync && helpers.limine {
        want.push("limine-snapper-sync".to_string());
    }
    want
}

// offerSnapperHelpers: ask before installing the missing helpers, then
// install whoever was picked. Opt-in + best-effort.
fn offer_snapper_helpers(hooks: &Hooks) {
    if !(runstate::snapshot_capability().0) {
        return;
    }
    let want = wanted_snapper_helpers(&gather_snap_helpers());
    if want.is_empty() {
        return;
    }
    let mut blurbs: Vec<String> = Vec::new();
    for name in &want {
        match name.as_str() {
            "snap-pac" => blurbs.push(redku_i18n::t("auto-snapshot every update").to_string()),
            "limine-snapper-sync" => {
                blurbs.push(redku_i18n::t("snapshots in the boot menu").to_string())
            }
            _ => {}
        }
    }
    let detail = format!(
        "{} back the rollback safety net ({}).",
        want.join(" + "),
        blurbs.join(", ")
    );
    if !ask_install(redku_i18n::t("Enable snapshot helpers?"), &detail, &want) {
        runstate::progress().logf(redku_i18n::tf(
            "Snapshot helpers skipped (%s); redku doctor keeps recommending them",
            &[&want.join(", ")],
        ));
        return;
    }
    runstate::progress().logf(redku_i18n::tf(
        "Installing snapshot helpers: %s",
        &[&want.join(", ")],
    ));
    for name in &want {
        if let Err(err) = install_snapshot_helper(name, hooks) {
            eprintln!(
                "{}",
                redku_i18n::tf("warning: installing %s failed: %v", &[&name.as_str(), &err])
            );
        }
    }
}

fn install_snapshot_helper(name: &str, hooks: &Hooks) -> Result<(), String> {
    if update_package_manager() == "xbps" {
        privileged(
            hooks,
            &[
                "redku-host".to_string(),
                "pkg".to_string(),
                "install".to_string(),
                name.to_string(),
            ],
        )?;
        if name == "limine-snapper-sync" {
            return privileged(
                hooks,
                &[
                    "redku-host".to_string(),
                    "svc".to_string(),
                    "--system".to_string(),
                    "enable".to_string(),
                    "--now".to_string(),
                    "limine-snapper-sync.service".to_string(),
                ],
            );
        }
        return Ok(());
    }
    let tool = if name == "limine-snapper-sync" {
        "redku-pkg-aur-add"
    } else {
        "redku-pkg-add"
    };
    sys::run(tool, &[name])
}

// askInstall: consent for installing pkgs. Hub-launched update asks
// through the run-state prompt and waits; plain terminal asks y/N;
// non-interactive declines.
fn ask_install(title: &str, detail: &str, pkgs: &[String]) -> bool {
    if runstate::update_ui() == "hub" {
        runstate::publish_prompt(
            "snapper-helpers",
            title,
            detail,
            vec!["Install".to_string(), "Skip".to_string()],
        );
        let answer = runstate::await_answer(120_000);
        runstate::progress().resume();
        return matches!(answer.as_deref(), Some("Install"));
    }
    if sys::stdin_is_tty() {
        let question = redku_i18n::tf("%s install %s? [y/N]", &[&title, &pkgs.join(", ")]);
        let resp = crate::updater::console::ask_console(&question);
        return resp == "y" || resp == "yes";
    }
    false
}

// runFreshDoctor runs `redku doctor` after the new binary lands, so the
// reconcilers shipped in this release run inside the same update.
// Best-effort: a finding never fails update.
fn run_fresh_doctor(checkout: bool) {
    runstate::progress().detailf(redku_i18n::t("Running redku doctor").to_string());
    let _ = sys::run(&doctor_bin(checkout), &["doctor"]);
}

// doctorBin is the CLI that was just updated. A packaged box's is
// /usr/bin; a checkout box is the reverse (deploy.sh just built it into
// ~/.local/bin).
fn doctor_bin(checkout: bool) -> String {
    if checkout {
        let built = PathBuf::from(sys::home())
            .join(".local")
            .join("bin")
            .join("redku");
        if sys::exists(&built.to_string_lossy()) {
            return built.to_string_lossy().into_owned();
        }
    }
    pkg_bin("redku")
}

// --- rollback / snapshots / status / deploy ----------------------------------

// Rollback is the way back to a snapshot: with an id it guides a
// boot-menu restore; with none it lists the snapshots on disk.
pub(crate) fn rollback(args: &[String]) -> Result<(), String> {
    // A look boot's changes stay in RAM, so a restore cannot start here.
    let (supported, reason) = runstate::snapshot_capability();
    if !supported && runstate::snapshot_preview().is_some() {
        if !args.is_empty() {
            return Err(reason);
        }
        println!("{reason}");
        return Ok(());
    }
    if let Some(first) = args.first() {
        if first.starts_with('-') {
            return Err(redku_i18n::tf(
                "`redku rollback` takes a snapshot id, not %s; `redku rollback` lists them",
                &[&first.as_str()],
            ));
        }
        return restore_guide(first);
    }
    let (supported, reason) = runstate::snapshot_capability();
    if supported {
        println!(
            "{}",
            redku_i18n::t("The whole system, from the boot menu, to a snapshot:")
        );
    } else {
        println!("{}", redku_i18n::t("SNAPSHOTS  not on this box"));
        println!("  {reason}");
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::t("SNAPSHOTS  the whole system, on this disk")
    );
    snapshots()
}

// restoreGuide is `redku rollback <id>`: the boot-menu restore, step by
// step, naming the snapshot when snapper can describe it.
fn restore_guide(id: &str) -> Result<(), String> {
    let (supported, reason) = runstate::snapshot_capability();
    if !supported {
        return Err(reason);
    }
    let mut label = id.to_string();
    if let Ok(rows) = snapshot_rows() {
        for row in &rows {
            if row.number == id {
                label = format!(
                    "{id}  ({}, {} {})",
                    bootmenu::short_snap_date(&row.date),
                    row.kind,
                    or_dash(&row.description)
                );
                break;
            }
        }
    }
    print!("{}\n\n", redku_i18n::tf("Restoring snapshot %s", &[&label]));
    if update_package_manager() == "dnf" {
        fedora_restore_guide(id);
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::t("Redku boots the @ subvolume directly, so a live `snapper rollback` cannot")
    );
    println!(
        "{}",
        redku_i18n::t("restore the system; the restore runs from the boot menu:")
    );
    println!(
        "{}",
        redku_i18n::tf(
            "  1. Reboot, and in the Limine menu open Snapshots -> %s.",
            &[&id]
        )
    );
    println!(
        "{}",
        redku_i18n::t("  2. In that session run:  sudo limine-snapper-restore")
    );
    println!(
        "{}",
        redku_i18n::t("     (it restores the snapshot you booted, matching kernels included)")
    );
    println!("{}", redku_i18n::t("  3. Reboot into the restored system."));
    if !sys::pkg_installed("limine-snapper-sync") {
        println!();
        println!(
            "{}",
            redku_i18n::t(
                "limine-snapper-sync is not installed, so snapshots are missing from the boot"
            )
        );
        println!("{}", redku_i18n::t("menu. Install it first:"));
        if update_package_manager() == "xbps" {
            println!("  redku-host pkg advice limine-snapper-sync");
            println!("  sudo redku-host pkg install limine-snapper-sync &&");
            println!("    sudo redku-host svc --system enable --now limine-snapper-sync.service");
        } else {
            println!("  redku-pkg-aur-add limine-snapper-sync && sudo systemctl enable --now limine-snapper-sync.service");
        }
    }
    Ok(())
}

// fedoraRestoreGuide is the Fedora restore from the GRUB submenu.
fn fedora_restore_guide(id: &str) {
    if !bootmenu::snapshots_listed(&bootmenu::BootMenuPaths::production()) {
        println!(
            "{}",
            redku_i18n::t(
                "The boot menu lists no snapshots (`journalctl -u redku-snapshot-menu` says"
            )
        );
        println!(
            "{}",
            redku_i18n::t("why), so the restore runs on the running system with snapper:")
        );
        println!(
            "{}",
            redku_i18n::tf(
                "  1. See what changed since then:  sudo snapper -c root status %s..0",
                &[&id]
            )
        );
        println!(
            "{}",
            redku_i18n::tf(
                "  2. Put those files back:         sudo snapper -c root undochange %s..0",
                &[&id]
            )
        );
        println!("{}", redku_i18n::t("  3. Reboot."));
        println!(
            "{}",
            redku_i18n::t("Kernels on /boot are not part of the snapshot and stay as they are.")
        );
        return;
    }
    println!("{}", redku_i18n::t("The restore runs from the boot menu:"));
    println!(
        "{}",
        redku_i18n::tf(
            "  1. Boot the snapshot: hold Shift (or press Esc) while the machine starts and\n     pick Redku snapshots -> Snapshot %s, or send only the next boot there:\n       sudo grub2-reboot '%s'",
            &[&id, &bootmenu::snapshot_entry_id(id)]
        )
    );
    println!(
        "{}",
        redku_i18n::t("     The root and /home run read-only, with their changes kept in RAM.")
    );
    println!(
        "{}",
        redku_i18n::t("  2. If it is the one, make it the system:  sudo redku boot-menu restore")
    );
    println!(
        "{}",
        redku_i18n::t(
            "  3. Reboot into the restored system. The one it replaced is kept for two weeks."
        )
    );
}

/// `redku snapshots`: print the root snapshot table when this host
/// provides it.
pub(crate) fn snapshots() -> Result<(), String> {
    let (supported, reason) = runstate::snapshot_capability();
    if !supported {
        return Err(reason);
    }
    if !sys::has("snapper") {
        return Err(redku_i18n::t("snapper is not installed").to_string());
    }
    if !sys::exists("/etc/snapper/configs/root") {
        println!(
            "{}",
            redku_i18n::t("  not configured on this machine; `redku doctor` enables them")
        );
        return Ok(());
    }
    match snapshot_rows() {
        Ok(rows) => {
            print_snapshot_table(&rows);
            Ok(())
        }
        Err(_) => {
            // fall back to snapper's own table rather than showing nothing.
            sys::sudo(&["snapper", "-c", SNAPSHOT_CONFIG, "list"])
        }
    }
}

/// One parsed line of `snapper --csvout list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotRow {
    number: String,
    kind: String,
    date: String,
    description: String,
    #[allow(dead_code)]
    cleanup: String,
}

// snapshotRows lists the root snapshots, parsed, without ever prompting.
pub(crate) fn snapshot_rows() -> Result<Vec<SnapshotRow>, String> {
    let args = [
        "-c",
        SNAPSHOT_CONFIG,
        "--csvout",
        "list",
        "--columns",
        "number,type,date,description,cleanup",
    ];
    if let Ok(out) = sys::run_out("snapper", &args) {
        if is_snapshot_csv(&out) {
            return Ok(parse_snapshot_rows(&out));
        }
    }
    let mut sudo_args: Vec<&str> = vec!["-n", "snapper"];
    sudo_args.extend(args.iter().copied());
    if let Ok(out) = sys::run_out("sudo", &sudo_args) {
        if is_snapshot_csv(&out) {
            return Ok(parse_snapshot_rows(&out));
        }
    }
    Err(redku_i18n::t(
        "snapper root snapshots are not readable (grant access with `redku doctor` or prime sudo)",
    )
    .to_string())
}

// isSnapshotCSV reports whether out is a real `snapper --csvout list`
// listing: its first non-empty line is the column header.
fn is_snapshot_csv(out: &str) -> bool {
    for line in out.split('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return trimmed.starts_with("number,");
        }
    }
    false
}

// parseSnapshotRows parses the CSV list, dropping the header and base
// snapshot 0.
pub(crate) fn parse_snapshot_rows(out: &str) -> Vec<SnapshotRow> {
    let mut rows = Vec::new();
    for record in parse_csv(out) {
        if record.len() < 5 {
            continue;
        }
        let num = record[0].trim().to_string();
        if num.is_empty() || num == "number" || num == "0" {
            continue;
        }
        rows.push(SnapshotRow {
            number: num,
            kind: record[1].trim().to_string(),
            date: record[2].trim().to_string(),
            description: record[3].trim().to_string(),
            cleanup: record[4].trim().to_string(),
        });
    }
    rows
}

/// A small CSV reader (quoted fields, doubled quotes), the shape Go's
/// encoding/csv accepts for snapper's listing.
fn parse_csv(out: &str) -> Vec<Vec<String>> {
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = out.chars().peekable();
    let mut record_started = false;
    while let Some(c) = chars.next() {
        record_started = true;
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => in_quotes = true,
            ',' => record.push(std::mem::take(&mut field)),
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                record_started = false;
            }
            '\r' => {}
            _ => field.push(c),
        }
    }
    if record_started || !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

// printSnapshotTable shows the snapshots plus a summary.
fn print_snapshot_table(rows: &[SnapshotRow]) {
    if rows.is_empty() {
        println!(
            "{}",
            redku_i18n::t("  none yet; `redku update` takes one before and after each update")
        );
        return;
    }
    // tabwriter with minwidth 0, tabwidth 2, padding 2, padchar space.
    let cells: Vec<[String; 4]> = rows
        .iter()
        .map(|s| {
            [
                format!("  {}", s.number),
                bootmenu::short_snap_date(&s.date).to_string(),
                s.kind.clone(),
                or_dash(&s.description),
            ]
        })
        .collect();
    let mut widths = [0usize; 3];
    for row in &cells {
        for (i, cell) in row[..3].iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut table = String::new();
    for row in &cells {
        for (i, cell) in row[..3].iter().enumerate() {
            table.push_str(cell);
            let pad_to = widths[i] + 2;
            let have = cell.chars().count();
            if have < pad_to {
                table.push_str(&" ".repeat(pad_to - have));
            }
        }
        table.push_str(&row[3]);
        table.push('\n');
    }
    print!("{table}");
    println!();
    let mut summary = redku_i18n::tf("  %d snapshots", &[&rows.len()]);
    let free = root_free();
    if !free.is_empty() {
        summary.push_str(&format!(", {}{}", free, redku_i18n::t(" free on /")));
    }
    match update_package_manager().as_str() {
        "dnf" if bootmenu::snapshots_listed(&bootmenu::BootMenuPaths::production()) => {
            summary.push_str(redku_i18n::t(", listed in the GRUB boot menu"));
        }
        "dnf" => {
            summary.push_str(redku_i18n::t(
                ", NOT in the GRUB boot menu (`journalctl -u redku-snapshot-menu` says why)",
            ));
        }
        _ if snapshots_in_boot_menu() => {
            summary.push_str(redku_i18n::t(", listed in the Limine boot menu"));
        }
        _ => {
            summary.push_str(redku_i18n::t(
                ", NOT in the boot menu (redku doctor fixes that)",
            ));
        }
    }
    println!("{summary}");
    println!(
        "{}",
        redku_i18n::t(
            "  redku rollback <#>          shows how to boot into a snapshot and restore it"
        )
    );
}

// snapshotsInBootMenu reports whether limine-snapper-sync is in place to
// list snapshots in the Limine boot menu.
fn snapshots_in_boot_menu() -> bool {
    sys::pkg_installed("limine")
        && sys::pkg_installed("limine-snapper-sync")
        && sys::unit_enabled("limine-snapper-sync.service")
}

// rootFree is the human-readable free space on /, or "" when statfs fails.
fn root_free() -> String {
    match sys::free_bytes("/") {
        (bytes, true) => human_bytes(bytes),
        _ => String::new(),
    }
}

/// `redku status`: the installed version, pending system packages, and
/// the snapshot count.
pub(crate) fn status(args: &[String]) -> Result<(), String> {
    let json_out = args.iter().any(|a| a == "--json");
    let report = build_status();

    if json_out {
        let body = serde_json::to_string(&report).map_err(|e| e.to_string())?;
        println!("{body}");
        return Ok(());
    }

    println!(
        "{}",
        redku_i18n::tf("config base:   %s", &[&sys::base_config_dir()])
    );
    println!(
        "{}",
        redku_i18n::tf("installed:     %s", &[&or_dash(&report.installed)])
    );
    if report.system_pending > 0 {
        match update_package_manager().as_str() {
            "xbps" => println!(
                "{}",
                redku_i18n::tf(
                    "system:        %d package(s) waiting (sudo xbps-install -Syu)",
                    &[&report.system_pending]
                )
            ),
            "dnf" => println!(
                "{}",
                redku_i18n::tf(
                    "system:        %d package(s) waiting (sudo %s upgrade -y --refresh)",
                    &[&report.system_pending, &dnf_command_name()]
                )
            ),
            _ => println!(
                "{}",
                redku_i18n::tf(
                    "system:        %d package(s) waiting (sudo pacman -Syu)",
                    &[&report.system_pending]
                )
            ),
        }
    } else {
        println!("{}", redku_i18n::t("system:        up to date"));
    }
    // Three distinct states, never conflated: no root config at all, a
    // config we could not read, and the real count.
    let (snapshots_supported, snapshots_reason) = runstate::snapshot_capability();
    if !snapshots_supported && runstate::snapshot_preview().is_some() {
        println!(
            "{}",
            redku_i18n::t(
                "snapshots:     this boot runs one read-only (sudo redku boot-menu restore keeps it)"
            )
        );
    } else if !snapshots_supported {
        println!(
            "{}",
            redku_i18n::tf("snapshots:     unavailable (%s)", &[&snapshots_reason])
        );
    } else if !sys::exists("/etc/snapper/configs/root") {
        println!(
            "{}",
            redku_i18n::t("snapshots:     not configured (run redku doctor)")
        );
    } else if !report.snapshots_known {
        println!(
            "{}",
            redku_i18n::t("snapshots:     unavailable (grant read access: run redku doctor)")
        );
    } else {
        println!(
            "{}",
            redku_i18n::tf("snapshots:     %d", &[&report.snapshots])
        );
    }
    Ok(())
}

/// What `redku status --json` reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct StatusReport {
    #[serde(rename = "installedVersion")]
    pub installed: String,
    pub available: bool,
    #[serde(rename = "pendingUpdates")]
    pub behind: i64,
    pub updates: Vec<UpdateItem>,
    pub snapshots: i64,
    #[serde(rename = "snapshotsKnown")]
    pub snapshots_known: bool,
    pub packages: Vec<UpdateItem>,
    #[serde(rename = "systemUpdates")]
    pub system_pending: i64,
}

/// One row in the update list: a package and its old -> new versions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct UpdateItem {
    pub name: String,
    pub old: String,
    pub new: String,
}

fn build_status() -> StatusReport {
    let (snaps, snaps_known) = snapshot_count();
    let packages = system_package_updates();
    let system_pending = packages.len() as i64;
    StatusReport {
        installed: sys::installed_version(),
        available: system_pending > 0,
        behind: system_pending,
        updates: packages.clone(),
        snapshots: snaps,
        snapshots_known: snaps_known,
        packages,
        system_pending,
    }
}

// shortCommit pulls the abbreviated commit hash out of a packaged
// version shaped <core>.r<count>.g<sha>(-pkgrel). No gNNNN token (a
// hand-pinned 0.1.0-3, say) -> input comes back unchanged.
pub(crate) fn short_commit(ver: &str) -> String {
    for tok in ver.split(['.', '-']) {
        if tok.len() >= 8 && tok.starts_with('g') && is_hex(&tok[1..]) {
            return tok[1..].to_string();
        }
    }
    ver.to_string()
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_arrow_updates(lines_iter: &[String]) -> Vec<UpdateItem> {
    let mut updates = Vec::new();
    for line in lines_iter {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 4 && fields[2] == "->" {
            updates.push(UpdateItem {
                name: fields[0].to_string(),
                old: fields[1].to_string(),
                new: fields[3].to_string(),
            });
        }
    }
    updates
}

// lines splits command output into non-empty trimmed lines.
fn lines(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

// pendingUpdates: packages with a newer version available via
// checkupdates (pacman-contrib). Empty when current or absent.
fn pending_updates() -> Vec<UpdateItem> {
    if !sys::has("checkupdates") {
        return Vec::new();
    }
    // Per-call CHECKUPDATES_DB: checkupdates' default shared temp DB
    // (`${TMPDIR}/checkup-db-$UID`) collides when the daemon's
    // background check, a manual bar re-check and an updater run
    // overlap — concurrent runs silently undercount or fail with
    // "Cannot fetch updates". A unique dir per call isolates them.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dbdir =
        std::env::temp_dir().join(format!("redku-checkupdates-{}-{nanos}", std::process::id()));
    let _ = std::fs::create_dir_all(&dbdir);
    let dbdir_str = dbdir.to_string_lossy().into_owned();
    let (out, _code, _err) =
        sys::run_out_timeout_env("checkupdates", &[], 120, &[("CHECKUPDATES_DB", &dbdir_str)]);
    let _ = std::fs::remove_dir_all(&dbdir);
    parse_arrow_updates(&lines(&out))
}

// aurUpdates lists AUR packages with a newer version via `yay -Qua`.
fn aur_updates() -> Vec<UpdateItem> {
    if update_package_manager() != "pacman" {
        return Vec::new();
    }
    if !sys::has("yay") {
        return Vec::new();
    }
    let (out, _code, _err) = sys::run_out_timeout("yay", &["-Qua"], 120);
    parse_arrow_updates(&lines(&out))
}

/// Runs the repo and AUR update lanes at the same time and keeps their
/// output order: repo packages first, then AUR packages. Both lanes are
/// independent process probes, so running them in sequence paid the sum
/// of two network waits.
fn combine_pending_and_aur(
    pending: impl FnOnce() -> Vec<UpdateItem> + Send,
    aur: impl FnOnce() -> Vec<UpdateItem> + Send,
) -> Vec<UpdateItem> {
    let (mut updates, aur_updates) = std::thread::scope(|scope| {
        let pending = scope.spawn(pending);
        let aur = scope.spawn(aur);
        (
            pending.join().unwrap_or_default(),
            aur.join().unwrap_or_default(),
        )
    });
    updates.extend(aur_updates);
    updates
}

// systemPackageUpdates lists what a system upgrade would pull: repo
// packages (checkupdates) and AUR packages (yay -Qua). Check-only.
fn system_package_updates() -> Vec<UpdateItem> {
    match update_package_manager().as_str() {
        "xbps" => xbps_pending_updates(&[]),
        "dnf" => dnf_pending_updates(&[], &Hooks::default()),
        _ => combine_pending_and_aur(pending_updates, aur_updates),
    }
}

// systemLanePending: what the user's lane would take, after our own
// database refresh.
fn system_lane_pending() -> Vec<UpdateItem> {
    match update_package_manager().as_str() {
        "xbps" => return xbps_pending_updates(&[]),
        "dnf" => return dnf_pending_updates(&[], &Hooks::default()),
        _ => {}
    }
    // Bounded: a wedged pacman must not hang the whole update run.
    let (out, code, _err) = sys::run_out_timeout("pacman", &["-Qu"], 30);
    if code == 0 {
        parse_arrow_updates(&lines(&out))
    } else {
        Vec::new()
    }
}

fn xbps_pending_updates(exclude: &[String]) -> Vec<UpdateItem> {
    let Ok(out) = sys::run_out("xbps-install", &["-Mun"]) else {
        return Vec::new();
    };
    let mut updates = Vec::new();
    for line in lines(&out) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[1] != "update" {
            continue;
        }
        let Some((name, _ver)) = xbps_split_pkgver(fields[0]) else {
            continue;
        };
        if exclude.iter().any(|e| e == name) {
            continue;
        }
        let old_raw = sys::run_out("xbps-query", &["-p", "pkgver", name]).unwrap_or_default();
        let old = old_raw
            .trim()
            .strip_prefix(&format!("{name}-"))
            .unwrap_or(old_raw.trim())
            .trim()
            .to_string();
        updates.push(UpdateItem {
            name: name.to_string(),
            old,
            new: _ver.to_string(),
        });
    }
    updates
}

// ^(.+)-([^-]+_[0-9]+)$ as a hand check: the last '-' whose tail has no
// '-' and ends in _<digits>.
fn xbps_split_pkgver(field: &str) -> Option<(&str, &str)> {
    let dash = field.rfind('-')?;
    let (name, ver) = field.split_at(dash);
    let ver = &ver[1..];
    if ver.contains('-') {
        return None;
    }
    let (head, digits) = ver.rsplit_once('_')?;
    if head.is_empty() || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((name, ver))
}

pub(crate) fn dnf_check_update_default() -> (String, i32, Option<String>) {
    let command = dnf_command_name();
    let verb = if sys::path_base(&command) == "dnf5" {
        "check-upgrade"
    } else {
        "check-update"
    };
    let (out, code, err) = sys::run_out_timeout(&command, &[verb, "-y"], 120);
    if code == 100 {
        (out, 100, None)
    } else {
        (out, code, err)
    }
}

pub(crate) fn dnf_installed_versions_default() -> HashMap<String, String> {
    let mut versions = HashMap::new();
    let Ok(out) = sys::run_out(
        "rpm",
        &[
            "-qa",
            "--qf",
            "%{NAME}\\t%{EPOCHNUM}:%{VERSION}-%{RELEASE}\\n",
        ],
    ) else {
        return versions;
    };
    for line in lines(&out) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 2 {
            versions.insert(fields[0].to_string(), fields[1].to_string());
        }
    }
    versions
}

fn dnf_pending_updates(exclude: &[String], hooks: &Hooks) -> Vec<UpdateItem> {
    let (out, code, err) = (hooks.dnf_check_update)();
    if err.is_some() || (code != 0 && code != 100) {
        return Vec::new();
    }
    let mut updates: Vec<UpdateItem> = Vec::new();
    for line in lines(&out) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let name = dnf_update_name(fields[0]);
        if name.is_empty() || exclude.iter().any(|e| e == &name) {
            continue;
        }
        updates.push(UpdateItem {
            name,
            old: String::new(),
            new: fields[1].to_string(),
        });
    }
    if updates.is_empty() {
        return updates;
    }
    let installed = (hooks.dnf_installed_versions)();
    for update in updates.iter_mut() {
        update.old = installed.get(&update.name).cloned().unwrap_or_default();
    }
    updates
}

fn dnf_update_name(value: &str) -> String {
    for suffix in [".x86_64", ".noarch", ".i686", ".aarch64"] {
        if let Some(name) = value.strip_suffix(suffix) {
            return name.to_string();
        }
    }
    String::new()
}

// snapshotCount returns how many snapshots the root store holds and
// whether it could be read at all.
fn snapshot_count() -> (i64, bool) {
    if !runstate::snapshot_capability().0 {
        return (0, false);
    }
    if !sys::has("snapper") {
        return (0, false);
    }
    match snapshot_rows() {
        Ok(rows) => (rows.len() as i64, true),
        Err(_) => (0, false),
    }
}

pub(crate) fn or_dash(s: &str) -> String {
    if s.is_empty() {
        "-".to_string()
    } else {
        s.to_string()
    }
}

/// `redku deploy`: build from a checkout and materialize. DEV ONLY.
pub(crate) fn deploy() -> Result<(), String> {
    let repo = std::env::var("REDKU_REPO").unwrap_or_default();
    if repo.is_empty() {
        return Err(
            redku_i18n::t("set REDKU_REPO to a Redku checkout for `redku deploy`").to_string(),
        );
    }
    let script = PathBuf::from(&repo)
        .join("ryoku/shell/deploy.sh")
        .to_string_lossy()
        .into_owned();
    if !sys::exists(&script) {
        return Err(redku_i18n::tf(
            "not a Redku checkout (missing %s)",
            &[&script],
        ));
    }
    sys::run(&script, &[])
}

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::updater::abort;
use crate::updater::gui::{authorize_gui, deliver_secret, gui_host, gui_update, reopen_hub};

// --- update orchestration ----------------------------------------------------

/// `redku update`: take a snapshot, optionally move the system packages,
/// lay the configuration down again, bring the desktop back, and heal
/// what the doctor finds. Mirrors Go's `Update` in update.go.
pub(crate) fn update(args: &[String], hooks: &Hooks) -> Result<(), UpdateError> {
    // The Hub's plumbing: start a background run, hand it the password,
    // stop it. Answered above, where only the first argument is read.
    if let Some(first) = args.first() {
        match first.as_str() {
            "--gui" => {
                return gui_update(&args[1..]).map_err(UpdateError::Plain);
            }
            "--gui-host" => {
                return gui_host(&args[1..]).map_err(UpdateError::Plain);
            }
            "--auth" => {
                let cancel = args.get(1).map(|a| a.as_str()) == Some("--cancel");
                return deliver_secret(cancel).map_err(UpdateError::Plain);
            }
            "--cancel" => {
                return crate::updater::watch::cancel_run().map_err(UpdateError::Plain);
            }
            _ => {}
        }
    }
    let (help, unknown) = read_update_options(args);
    if !unknown.is_empty() {
        return Err(UpdateError::Plain(redku_i18n::tf(
            "`redku update` does not take %s; `redku update --help` lists what it does take",
            &[&unknown],
        )));
    }
    if help {
        print!("{}", update_usage());
        return Ok(());
    }
    let mut with_system = false;
    for arg in args {
        if arg == "-v" || arg == "--verbose" {
            upgradelog::set_verbose_log(true);
        }
        if arg == "--system" || arg == "--full" {
            with_system = true;
        }
    }

    // One update at a time. Best-effort: a lock we cannot even create
    // never blocks an update, only a held one does.
    let lock_file = acquire_update_lock().map_err(UpdateError::Plain)?;
    let _lock_file = lock_file; // released when this scope ends

    if let (free, false) = enough_free_space() {
        return Err(UpdateError::Plain(redku_i18n::tf(
            "only %s free on /; free up space before updating (an update that runs out of disk can leave the system half-upgraded)",
            &[&free],
        )));
    }

    prime_sudo(hooks);

    // The raw firehose lands in the per-update log on every path.
    upgradelog::start_update_log(false);
    let footer: Arc<dyn Fn() -> String + Send + Sync> =
        Arc::new(|| format!("{}{}", redku_i18n::t("now on "), release_line()));
    let console = crate::updater::console::open_console(
        upgradelog::verbose_log(),
        redku_i18n::t("Local"),
        &release_line(),
        Some(footer),
    );
    // Piece markers are consumed by the captured console; verbose mode
    // has no capture and would expose those protocol lines as raw output.
    if !console.is_verbose() {
        std::env::set_var("REDKU_UPDATE_PROGRESS", "1");
    }

    let mut result = update_body(with_system, hooks);
    settle_console(&mut result);
    upgradelog::stop_update_log();
    result
}

fn update_body(with_system: bool, hooks: &Hooks) -> Result<(), UpdateError> {
    progress().begin(&update_steps());
    abort::trap_stop(Arc::new(|| {
        progress().fail(runstate::ERR_STOPPED);
        if let Some(con) = runstate::con() {
            con.close();
        }
        upgradelog::stop_update_log();
    }));
    if runstate::update_ui() == "hub" {
        if let Err(err) = authorize_gui() {
            progress().fail(&err);
            return Err(UpdateError::Plain(err));
        }
    }
    let mut keepalive = sudo_keepalive();
    let body_result = update_body_inner(with_system, hooks);
    keepalive.stop();
    body_result
}

fn update_body_inner(with_system: bool, hooks: &Hooks) -> Result<(), UpdateError> {
    if runstate::snapshot_preview().is_some() {
        let (_, reason) = runstate::snapshot_capability();
        progress().fail(&reason);
        return Err(UpdateError::Plain(reason));
    }

    progress().at("snapshot");
    let pre = snapper_pre(&snapshot_desc());
    progress().set_snapshot(&pre);
    if pre.is_empty() {
        progress().skip("snapshot");
    }

    // The version the system lane starts from; the boot guard arms only
    // when a --system run actually moves redku-desktop.
    let from = sys::installed_version();
    if !from.is_empty() {
        std::env::set_var("REDKU_UPDATE_FROM", &from);
    }

    // The system lane is the user's: off by default. Either way it is
    // reported here, so nobody has to guess whether something waits.
    let pending = system_lane_pending();
    if with_system {
        run_system_lane(&pending);
    } else {
        progress().skip("system");
        progress().skip("aur");
        progress().skip("flatpak");
        report_system_lane(&pending);
    }
    apply_and_reload(&pre, with_system, hooks).map_err(UpdateError::Plain)
}

// settleConsole ends the console with the run: the terminal gets its
// descriptors back, and a failure the console already showed in full is
// marked so main does not print it a second time. While a stop is
// unwinding, the stop handler owns the exit; returning here would race
// it out of the process before it gives back what the run quiesced.
fn settle_console(result: &mut Result<(), UpdateError>) {
    if abort::is_stopping() {
        loop {
            std::thread::park();
        }
    }
    let failed = runstate::con().map(|c| c.reported()).unwrap_or(false);
    if let Some(con) = runstate::con() {
        con.close();
    }
    if failed {
        if let Err(UpdateError::Plain(message)) = result {
            *result = Err(UpdateError::Reported(std::mem::take(message)));
        }
    }
}

// finishRun publishes the terminal "done" state. A terminal run holds it
// briefly so a watching Hub catches the completion, then clears it.
fn finish_run() -> Result<(), String> {
    let notice = nvidia_restart_notice(&update_nvidia_restart_status());
    if !notice.is_empty() {
        progress().logf(notice);
    }
    progress().finish();
    if runstate::update_ui() == "hub" {
        return Ok(());
    }
    std::thread::sleep(Duration::from_millis(1200));
    progress().idle();
    Ok(())
}

// sudoKeepalive refreshes the cached credential every minute so a long
// transaction cannot let it lapse mid-run.
pub(crate) struct SudoKeepalive {
    sender: Option<std::sync::mpsc::Sender<()>>,
}

impl SudoKeepalive {
    pub fn stop(&mut self) {
        self.sender.take();
    }
}

fn sudo_keepalive() -> SudoKeepalive {
    if !sys::stdin_is_tty() {
        return SudoKeepalive { sender: None };
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || loop {
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if sys::run_out("sudo", &["-n", "-v"]).is_err() {
            if let Some(con) = runstate::con() {
                con.hold();
            }
        }
    });
    SudoKeepalive { sender: Some(tx) }
}

// --- the system lane ---------------------------------------------------------

fn run_system_lane(pending: &[UpdateItem]) {
    progress().at("system");
    let manager = update_package_manager();
    let command = match manager.as_str() {
        "xbps" => "xbps-install -Syu".to_string(),
        "dnf" => format!("{} upgrade -y --refresh", dnf_command_name()),
        _ => "pacman -Syu".to_string(),
    };
    progress().logf(redku_i18n::tf(
        "Updating %d system package(s) (%s, kernel included)",
        &[&pending.len(), &command],
    ));
    if let Err(err) = upgradelog::run_inhibited("System package upgrade", &system_upgrade_args()) {
        eprintln!(
            "{}",
            redku_i18n::tf(
                "warning: the system upgrade reported errors: %v",
                &[&err.to_string()]
            )
        );
    }
    if manager == "pacman" && sys::has("yay") {
        progress().at("aur");
        progress().logf(redku_i18n::t("Updating AUR packages (yay)").to_string());
        if let Err(err) = run_aur_upgrade() {
            eprintln!(
                "{}",
                redku_i18n::tf(
                    "warning: yay update reported errors: %v",
                    &[&err.to_string()]
                )
            );
        }
    } else {
        progress().skip("aur");
    }
    if flatpak_updatable() {
        progress().at("flatpak");
        progress().logf(redku_i18n::t("Updating Flatpak apps").to_string());
        if let Err(err) = run_flatpak_upgrade() {
            eprintln!(
                "{}",
                redku_i18n::tf(
                    "warning: flatpak update reported errors: %v",
                    &[&err.to_string()]
                )
            );
        }
    } else {
        progress().skip("flatpak");
    }
}

fn report_system_lane(pending: &[UpdateItem]) {
    if pending.is_empty() {
        progress().detailf(
            redku_i18n::t("The base system is current; nothing waiting outside the Redku set")
                .to_string(),
        );
        return;
    }
    let command = match update_package_manager().as_str() {
        "xbps" => "sudo xbps-install -Syu".to_string(),
        "dnf" => format!("sudo {} upgrade -y --refresh", dnf_command_name()),
        _ => "sudo pacman -Syu".to_string(),
    };
    progress().logf(redku_i18n::tf(
        "%d system package(s) waiting from your distribution (kernel included): take them with `%s`",
        &[&pending.len(), &command],
    ));
}

// --- applyAndReload ----------------------------------------------------------

fn apply_and_reload(pre: &str, with_system: bool, hooks: &Hooks) -> Result<(), String> {
    // The reopen-once flag: armed at the registration point (after the
    // shell stops), run at every exit from there, like Go's defer.
    let armed = Arc::new(AtomicBool::new(false));
    let reopened = Arc::new(AtomicBool::new(false));
    let result = apply_and_reload_inner(pre, with_system, hooks, &armed, &reopened);
    if armed.load(Ordering::SeqCst) && !reopened.swap(true, Ordering::SeqCst) {
        reopen_hub();
    }
    result
}

fn reopen_once(reopened: &Arc<AtomicBool>) {
    if !reopened.swap(true, Ordering::SeqCst) {
        reopen_hub();
    }
}

fn apply_and_reload_inner(
    pre: &str,
    with_system: bool,
    hooks: &Hooks,
    armed: &Arc<AtomicBool>,
    reopened: &Arc<AtomicBool>,
) -> Result<(), String> {
    // A --system run that moved redku-desktop arms the boot guard.
    if with_system {
        crate::updater::bootguard::arm_boot_guard(
            pre,
            hooks,
            &crate::updater::bootguard::BootGuardPaths::production(),
        );
    }
    progress().at("apply");
    progress().detailf(redku_i18n::t("Applying the new configuration").to_string());
    if let Err(err) = ensure_package_power_cutover(hooks) {
        progress().fail(&err);
        return Err(err);
    }
    let (graphical_present, shell_expected, local_graphical_present) =
        match graphical_session_state() {
            Ok(state) => state,
            Err(err) => {
                progress().fail(&err);
                return Err(err);
            }
        };
    let power_lock = match acquire_power_cutover_lock() {
        Ok(file) => file,
        Err(err) => {
            progress().fail(&err);
            return Err(err);
        }
    };
    let mut power_lock = Some(power_lock);
    let guard = match acquire_update_sleep_guard(
        needs_update_sleep_guard(
            &update_package_manager(),
            &update_init_system(),
            graphical_present,
            local_graphical_present,
        ),
        hooks,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            progress().fail(&err);
            return Err(err);
        }
    };
    let guard = Arc::new(guard);
    {
        let guard_clone = guard.clone();
        abort::on_abort("sleep-guard", move || {
            let svc = |args: &[&str]| run_host_service(args);
            let _ = guard_clone.release(&svc);
        });
    }
    let result = apply_and_reload_body(
        pre,
        hooks,
        armed,
        reopened,
        graphical_present,
        shell_expected,
        &guard,
    );
    // The deferred safety net: release the guard (a no-op once the
    // explicit release ran), warn if that fails, then disconnect.
    if let Err(rerr) = guard.release(&*hooks.service) {
        eprintln!(
            "{}",
            redku_i18n::tf(
                "warning: could not release the update sleep guard: %v",
                &[&rerr]
            )
        );
    }
    guard.disconnect();
    drop(power_lock.take());
    result
}

#[allow(clippy::too_many_arguments)]
fn apply_and_reload_body(
    _pre: &str,
    hooks: &Hooks,
    armed: &Arc<AtomicBool>,
    reopened: &Arc<AtomicBool>,
    graphical_present: bool,
    shell_expected: bool,
    guard: &Arc<UpdateSleepGuard>,
) -> Result<(), String> {
    let reopen = || reopen_once(reopened);
    if let Err(err) = reload_logind_lid_policy() {
        progress().fail(&err);
        return Err(err);
    }
    if let Err(err) = prepare_power_policy_update(hooks) {
        progress().fail(&err);
        return Err(err);
    }
    if graphical_present {
        if let Err(err) = run_power_helper("redku-power-cutover", "generation-guard-start") {
            progress().fail(&err);
            return Err(err);
        }
        abort::on_abort("generation-guard", || {
            let _ = run_power_helper("redku-power-cutover", "generation-guard-stop");
        });
    }
    // Stop the shell first: a live quickshell would hot-reload the
    // half-copied tree mid-swap.
    if let Err(err) = stop_shell() {
        progress().fail(&err);
        return Err(err);
    }
    // From here the Hub comes back however the run ends.
    armed.store(true, Ordering::SeqCst);
    if shell_expected {
        let reopened_clone = reopened.clone();
        abort::on_abort("shell", move || {
            let _ = reload_config();
            let _ = start_shell(&Hooks::default());
            reopen_once(&reopened_clone);
        });
    }
    if graphical_present {
        if let Err(err) = run_power_helper("redku-power-cutover", "wait-lock-clients") {
            progress().fail(&err);
            return Err(err);
        }
    }
    pause_config_autoreload();
    if let Err(err) = crate::updater::materialize::materialize() {
        if shell_expected {
            let _ = reload_config();
            let _ = start_shell(hooks);
            match wait_for_shell_ready(true) {
                Ok(true) => {
                    if let Err(activate_err) = activate_power_policy(hooks) {
                        eprintln!(
                            "{}",
                            redku_i18n::tf(
                                "warning: could not restore the lid policy: %v",
                                &[&activate_err]
                            )
                        );
                    }
                }
                Ok(false) => {}
                Err(ready_err) => {
                    eprintln!(
                        "{}",
                        redku_i18n::tf(
                            "warning: could not restore the shell sleep guard: %v",
                            &[&ready_err]
                        )
                    );
                }
            }
        }
        progress().fail(&err);
        return Err(err);
    }
    if let Err(err) = regenerate_config() {
        progress().logf(redku_i18n::tf(
            "could not re-author the compositor settings: %v",
            &[&err],
        ));
    }
    if graphical_present {
        if let Err(err) = run_power_helper("redku-power-cutover", "session-bind") {
            if shell_expected {
                let _ = reload_config();
                let _ = start_shell(hooks);
            }
            progress().fail(&err);
            return Err(err);
        }
    }

    if shell_expected {
        progress().at("reload");
        progress().detailf(redku_i18n::t("Reloading the desktop").to_string());
        // One clean reload picks up the new config and restores
        // auto-reload. The lid owner comes back as soon as the new shell
        // answers sleep-ready.
        if let Err(err) = reload_config() {
            progress().fail(&err);
            return Err(err);
        }
        let shell_started = Instant::now();
        if let Err(err) = start_shell(hooks) {
            progress().fail(&err);
            return Err(err);
        }
        let ready = match wait_for_shell_ready(true) {
            Ok(ready) => ready,
            Err(err) => {
                progress().fail(&err);
                return Err(err);
            }
        };
        if ready {
            if let Err(err) = activate_power_policy(hooks) {
                progress().fail(&err);
                return Err(err);
            }
        }
        if !wait_for_desktop_loaded(shell_started) {
            progress().logf(
                redku_i18n::t(
                    "the desktop has not reported a finished load yet; `redku doctor` says why",
                )
                .to_string(),
            );
        }
        abort::drop_abort("shell");
        reopen();
    }
    if shell_expected {
        if let Err(err) = run_power_helper("redku-power-cutover", "session-check") {
            progress().fail(&err);
            return Err(err);
        }
    }
    if graphical_present {
        if let Err(err) = run_power_helper("redku-power-cutover", "generation-guard-stop") {
            progress().fail(&err);
            return Err(err);
        }
        abort::drop_abort("generation-guard");
    }
    if let Err(err) = guard.release(&*hooks.service) {
        progress().fail(&err);
        return Err(err);
    }
    abort::drop_abort("sleep-guard");
    prowl_refresh();

    progress().at("doctor");
    offer_snapper_helpers(hooks);
    run_fresh_doctor(false);

    progress().at("finalize");
    snapper_post(_pre, "redku-update");
    finish_run()
}

// --- power cutover machinery -------------------------------------------------

const PACKAGE_CUTOVER_MARKER: &str = "/var/lib/redku/power-cutover-hook-active";
const PACKAGE_CUTOVER_HELPER: &str = "/usr/bin/redku-power-cutover";
const UPDATE_SLEEP_GUARD_UNIT: &str = "redku-power-cutover-guard.service";

fn needs_package_power_cutover(marker_present: bool, root_guard_active: bool) -> bool {
    !marker_present || root_guard_active
}

fn package_cutover_marker_present(marker: &str, hooks: &Hooks) -> bool {
    match std::fs::metadata(marker) {
        Ok(_) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => (hooks.cutover_marker_exists_as_root)(marker),
    }
}

fn ensure_package_power_cutover(hooks: &Hooks) -> Result<(), String> {
    ensure_package_power_cutover_at(hooks, PACKAGE_CUTOVER_MARKER, PACKAGE_CUTOVER_HELPER)
}

pub(crate) fn ensure_package_power_cutover_at(
    hooks: &Hooks,
    marker: &str,
    helper: &str,
) -> Result<(), String> {
    let marker_present = package_cutover_marker_present(marker, hooks);
    let root_guard_active =
        (hooks.service)(&["--system", "is-active", UPDATE_SLEEP_GUARD_UNIT]) == 0;
    if !needs_package_power_cutover(marker_present, root_guard_active) {
        return Ok(());
    }
    if let Err(err) = std::fs::metadata(helper) {
        if err.kind() == std::io::ErrorKind::NotFound && !root_guard_active {
            return Ok(());
        }
        return Err(format!("inspect package power cutover helper: {err}"));
    }
    (hooks.sudo_cutover)(&["env", "REDKU_CUTOVER_STAGED=1", helper, "package"])
        .map_err(|err| format!("adopt packaged power policy in live sessions: {err}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Login1Inhibitor {
    pub what: String,
    pub who: String,
    #[allow(dead_code)]
    pub why: String,
    pub mode: String,
    pub uid: u32,
    #[allow(dead_code)]
    pub pid: u32,
}

fn has_update_sleep_guard(inhibitors: &[Login1Inhibitor], uid: u32) -> bool {
    inhibitors.iter().any(|inhibitor| {
        inhibitor.uid == uid
            && inhibitor.who == "redku-session-cutover"
            && inhibitor.mode == "block"
            && inhibitor.what.split(':').any(|what| what == "sleep")
    })
}

pub(crate) fn needs_update_sleep_guard(
    manager: &str,
    init: &str,
    graphical_present: bool,
    local_graphical_present: bool,
) -> bool {
    if manager == "dnf" {
        return graphical_present || local_graphical_present;
    }
    init != "runit" || graphical_present || local_graphical_present
}

/// The durable login1 sleep block held across the config swap.
pub(crate) struct UpdateSleepGuard {
    conn: std::sync::Mutex<Option<zbus::blocking::Connection>>,
    transient: bool,
}

impl UpdateSleepGuard {
    fn inert() -> UpdateSleepGuard {
        UpdateSleepGuard {
            conn: std::sync::Mutex::new(None),
            transient: false,
        }
    }

    pub(crate) fn release(&self, service: &dyn Fn(&[&str]) -> i32) -> Result<(), String> {
        if self.transient {
            if crate::updater::host_transient(&["is-active", UPDATE_SLEEP_GUARD_UNIT]) == 0 {
                let code = crate::updater::host_transient(&["stop", UPDATE_SLEEP_GUARD_UNIT]);
                if code != 0 {
                    return Err(format!(
                        "release durable update sleep guard: host transient exit {code}"
                    ));
                }
            }
            return Ok(());
        }
        if service(&["--user", "is-active", UPDATE_SLEEP_GUARD_UNIT]) == 0 {
            let code = service(&["--user", "stop", UPDATE_SLEEP_GUARD_UNIT]);
            if code != 0 {
                return Err(format!(
                    "release durable update sleep guard: host service exit {code}"
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn disconnect(&self) {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(conn);
    }
}

fn acquire_update_sleep_guard(
    session_guard_required: bool,
    hooks: &Hooks,
) -> Result<UpdateSleepGuard, String> {
    let init = update_init_system();
    // SSH-only updates have no local suspend owners to replace.
    if !session_guard_required && (init == "runit" || update_package_manager() == "dnf") {
        return Ok(UpdateSleepGuard::inert());
    }
    if init == "systemd" {
        for command in ["systemctl", "systemd-run"] {
            if !sys::has(command) {
                return Err(format!("{command} is required for the update sleep guard"));
            }
        }
    }
    let conn = zbus::blocking::Connection::system()
        .map_err(|err| format!("connect login1 for update sleep guard: {err}"))?;
    let guard = UpdateSleepGuard {
        conn: std::sync::Mutex::new(Some(conn)),
        transient: init == "runit",
    };
    if guard.transient {
        if crate::updater::host_transient(&["is-active", UPDATE_SLEEP_GUARD_UNIT]) != 0 {
            let code = crate::updater::host_transient(&[
                "start",
                UPDATE_SLEEP_GUARD_UNIT,
                "--",
                "redku-host",
                "inhibit",
                "--what=sleep",
                "--mode=block",
                "--who=redku-session-cutover",
                "--why=keep the desktop awake while suspend owners are replaced",
                "/usr/bin/sleep",
                "infinity",
            ]);
            if code != 0 {
                guard.disconnect();
                return Err(format!(
                    "start durable update sleep guard: host transient exit {code}"
                ));
            }
        }
    } else if (hooks.service)(&["--user", "is-active", UPDATE_SLEEP_GUARD_UNIT]) != 0 {
        reset_failed_user_units(&[UPDATE_SLEEP_GUARD_UNIT], hooks);
        let code = crate::updater::host_transient(&[
            "start",
            UPDATE_SLEEP_GUARD_UNIT,
            "--prop",
            "Type=exec",
            "--prop",
            "TimeoutStopSec=5s",
            "--",
            "/usr/bin/systemd-inhibit",
            "--what=sleep",
            "--mode=block",
            "--who=redku-session-cutover",
            "--why=keep the desktop awake while suspend owners are replaced",
            "/usr/bin/sleep",
            "infinity",
        ]);
        if code != 0 && (hooks.service)(&["--user", "is-active", UPDATE_SLEEP_GUARD_UNIT]) != 0 {
            guard.disconnect();
            return Err(format!(
                "start durable update sleep guard: host transient exit {code}"
            ));
        }
    }
    let my_uid = unsafe { libc::getuid() };
    let deadline = Instant::now() + Duration::from_secs(3);
    #[allow(unused_assignments)] // Go's err starts nil; each poll overwrites it
    let mut last_err: Option<String> = None;
    loop {
        match list_inhibitors(&guard) {
            Ok(inhibitors) => {
                last_err = None;
                if has_update_sleep_guard(&inhibitors, my_uid) {
                    return Ok(guard);
                }
            }
            Err(err) => last_err = Some(err),
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if guard.transient {
        let _ = crate::updater::host_transient(&["stop", UPDATE_SLEEP_GUARD_UNIT]);
    } else {
        let _ = (hooks.service)(&["--user", "stop", UPDATE_SLEEP_GUARD_UNIT]);
    }
    guard.disconnect();
    match last_err {
        Some(err) => Err(format!("verify durable update sleep guard: {err}")),
        None => Err("durable update sleep guard did not acquire a login1 block".to_string()),
    }
}

fn list_inhibitors(guard: &UpdateSleepGuard) -> Result<Vec<Login1Inhibitor>, String> {
    let slot = guard.conn.lock().unwrap_or_else(|e| e.into_inner());
    let Some(conn) = slot.as_ref() else {
        return Err("update sleep guard has no login1 connection".to_string());
    };
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "ListInhibitors",
            &(),
        )
        .map_err(|err| err.to_string())?;
    // systemd's ListInhibitors reply changed shape across versions:
    // current systems return `a(ssssuu)` — (what, who, why, mode, uid,
    // pid) — while older ones prepend an `id` string (`a(sssssuu)`).
    // Deserializing only the old 5-string form failed the whole update
    // at the sleep-guard verify step ("Signature mismatch: got
    // `a(ssssuu)`, expected `a(sssssuu)`"). Try the current form
    // first, then the legacy one.
    type RowCurrent = (String, String, String, String, u32, u32);
    type RowLegacy = (String, String, String, String, String, u32, u32);
    if let Ok(rows) = reply.body().deserialize::<Vec<RowCurrent>>() {
        return Ok(rows
            .into_iter()
            .map(|(what, who, why, mode, uid, pid)| Login1Inhibitor {
                what,
                who,
                why,
                mode,
                uid,
                pid,
            })
            .collect());
    }
    let rows: Vec<RowLegacy> = reply.body().deserialize().map_err(|err| err.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(_id, what, who, why, mode, uid, pid)| Login1Inhibitor {
            what,
            who,
            why,
            mode,
            uid,
            pid,
        })
        .collect())
}

// preparePowerPolicyUpdate removes pre-upgrade suspend owners before the
// shell is quiesced.
fn prepare_power_policy_update(hooks: &Hooks) -> Result<(), String> {
    let _ = (hooks.service)(&[
        "--user",
        "stop",
        "redku-clamshell.service",
        "redku-idle.service",
    ]);
    run_power_helper("redku-clamshell", "stop")
        .map_err(|err| format!("stop previous lid policy: {err}"))?;
    run_power_helper("redku-idle", "stop")
        .map_err(|err| format!("stop previous idle policy: {err}"))?;
    Ok(())
}

fn has_status_line(status: &str, want: &str) -> bool {
    status.split('\n').any(|line| line == want)
}

fn reset_failed_user_units(units: &[&str], hooks: &Hooks) {
    if update_init_system() != "systemd" {
        return;
    }
    let failed: Vec<&str> = units
        .iter()
        .copied()
        .filter(|unit| (hooks.service)(&["--user", "is-failed", unit]) == 0)
        .collect();
    if !failed.is_empty() {
        let mut argv: Vec<&str> = vec!["--user", "reset-failed"];
        argv.extend(failed.iter().copied());
        let _ = (hooks.service)(&argv);
    }
}

fn reset_user_unit_start_limits(units: &[&str], hooks: &Hooks) {
    if update_init_system() != "systemd" || units.is_empty() {
        return;
    }
    let mut argv: Vec<&str> = vec!["--user", "reset-failed"];
    argv.extend(units.iter().copied());
    let _ = (hooks.service)(&argv);
}

// activatePowerPolicy starts both policy owners as session services only
// after the new shell can serve its secure suspend transaction.
fn activate_power_policy(hooks: &Hooks) -> Result<(), String> {
    let code = (hooks.service)(&["--user", "daemon-reload"]);
    if code != 0 {
        return crate::updater::service_error("reload user services", code);
    }
    reset_failed_user_units(&["redku-idle.service", "redku-clamshell.service"], hooks);
    let code = (hooks.service)(&["--user", "restart", "redku-idle.service"]);
    if code != 0 {
        return crate::updater::service_error("start idle policy service", code);
    }
    let mut idle_ready = false;
    for _ in 0..40 {
        let status = sys::run_out(&pkg_bin("redku-idle"), &["status"]).unwrap_or_default();
        if has_status_line(&status, "idle=inactive")
            || (has_status_line(&status, "idle=active")
                && has_status_line(&status, "running=yes")
                && (hooks.service)(&["--user", "is-active", "redku-idle.service"]) == 0)
        {
            idle_ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !idle_ready {
        return Err("idle policy service did not acquire its hypridle owner".to_string());
    }
    let code = (hooks.service)(&["--user", "restart", "redku-clamshell.service"]);
    if code != 0 {
        return crate::updater::service_error("start lid policy service", code);
    }
    if sys::run(&pkg_bin("redku-clamshell"), &["is-laptop"]).is_err() {
        return Ok(());
    }
    for _ in 0..40 {
        let status = sys::run_out(&pkg_bin("redku-clamshell"), &["status"]).unwrap_or_default();
        if has_status_line(&status, "owner-monitor=ready")
            && has_status_line(&status, "inhibitor=held")
            && (hooks.service)(&["--user", "is-active", "redku-clamshell.service"]) == 0
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("lid policy service did not acquire its login1 inhibitor".to_string())
}

fn run_power_helper(name: &str, arg: &str) -> Result<(), String> {
    if !sys::has(name) {
        return Err(format!("{name} is not installed"));
    }
    sys::run_quiet(&pkg_bin(name), &[arg])
        .map_err(|err| redku_i18n::tf("%s %s: %v", &[&name, &arg, &err]))
}

fn reload_logind_lid_policy() -> Result<(), String> {
    let result = if update_init_system() == "runit" {
        sys::sudo(&["loginctl", "reload"])
    } else {
        sys::sudo(&["redku-host", "svc", "--system", "reload", "systemd-logind"])
    };
    result.map_err(|err| format!("reload logind lid policy: {err}"))
}

fn acquire_power_cutover_lock() -> Result<File, String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::os::unix::io::AsRawFd as _;
    let dir = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(d) if !d.is_empty() => d,
        _ => std::env::temp_dir().to_string_lossy().into_owned(),
    };
    let path = PathBuf::from(dir).join("redku-power-cutover.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|err| format!("open power cutover lock: {err}"))?;
    // SAFETY: fd is a live file descriptor owned by `file`.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("acquire power cutover lock: {err}"));
    }
    Ok(file)
}

// --- shell lifecycle ---------------------------------------------------------

fn pause_config_autoreload() {
    let client = redku_wm::Client::open();
    if client.detection().live {
        let _ = client.act(redku_wm::protocol::ACTION_CONFIG_AUTORELOAD, &["off"]);
    }
}

fn config_reload_result(err: &redku_wm::WmError) -> Result<(), String> {
    match err {
        redku_wm::WmError::Unsupported(_) => Ok(()),
        other => Err(other.to_string()),
    }
}

fn reload_config() -> Result<(), String> {
    let client = redku_wm::Client::open();
    if !client.detection().live {
        return Ok(());
    }
    match client.act(redku_wm::protocol::ACTION_CONFIG_RELOAD, &[]) {
        Ok(()) => Ok(()),
        Err(err) => config_reload_result(&err),
    }
}

fn regenerate_config() -> Result<(), String> {
    let store = PathBuf::from(sys::config_home())
        .join("redku")
        .join("desktop.json")
        .to_string_lossy()
        .into_owned();
    if !sys::exists(&store) {
        return Ok(());
    }
    redku_wm::Client::open()
        .apply(&store)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

// beginReloadCover raises the reload cover over the still-live desktop
// so a teardown never shows grey. Best-effort.
pub(crate) fn begin_reload_cover() {
    let _ = sys::run_out_timeout(&pkg_bin("redku-reload-cover"), &["begin"], 6);
}

// stopShell quiesces the desktop for a config swap.
fn stop_shell() -> Result<(), String> {
    if !sys::has("redku-shell") {
        return Ok(());
    }
    begin_reload_cover();
    // Stop whichever user-service backend supervises the shell before
    // asking the daemon to quit, so the update cannot race a respawn.
    let _ = run_host_service(&["--user", "stop", "redku-shell"]);
    let shell = pkg_bin("redku-shell");
    let _ = sys::run_quiet(&shell, &["quit"]);
    let mut stopped = false;
    for _ in 0..50 {
        if sys::run_quiet(&shell, &["ping"]).is_err() {
            stopped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !stopped {
        return Err("pre-upgrade redku-shell did not stop".to_string());
    }
    // The pattern is anchored: quickshell is a general-purpose tool, and
    // a bare "qs -c wallpaper" would also match a user's own longer
    // config name ("qs -c wallpaperclock").
    for component in [
        "pill",
        "launcher",
        "visualizer",
        "widgets",
        "overview",
        "plugins",
        "wallpaper",
    ] {
        let _ = sys::run_quiet("pkill", &["-f", &format!("qs -c {component}($| )")]);
    }
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

fn run_host_service(args: &[&str]) -> i32 {
    let mut argv: Vec<&str> = vec!["svc"];
    argv.extend_from_slice(args);
    match std::process::Command::new("redku-host")
        .args(&argv)
        .status()
    {
        Ok(status) => status.code().unwrap_or(-1),
        Err(_) => 1,
    }
}

// startShell brings the shell daemon back up through the host service
// seam where a supervised service exists, else detached on the current
// binary.
fn start_shell(hooks: &Hooks) -> Result<(), String> {
    if !sys::has("redku-shell") {
        return Ok(());
    }
    let _ = (hooks.service)(&["--user", "daemon-reload"]);
    reset_user_unit_start_limits(&["redku-shell.service"], hooks);
    match (hooks.service)(&["--user", "restart", "redku-shell"]) {
        0 => return Ok(()),
        4 => {} // ExitAbsent: no service yet; use the guarded fallback below.
        code => {
            return crate::updater::service_error("restart redku-shell", code);
        }
    }
    let activator = pkg_bin("redku-qylock-activate");
    sys::run(&activator, &[]).map_err(|err| {
        redku_i18n::tf("activate qylock before fallback shell start: %v", &[&err])
    })?;
    let log_path = PathBuf::from(sys::state_dir()).join("redku-shell.log");
    if let Some(parent) = log_path.parent() {
        let _ = sys::make_dir_all_0755(parent);
    }
    let mut cmd = std::process::Command::new("setsid");
    cmd.arg(pkg_bin("redku-shell")).arg("daemon");
    use std::os::unix::fs::OpenOptionsExt as _;
    if let Ok(log) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o644)
        .open(&log_path)
    {
        if let Ok(stdout_clone) = log.try_clone() {
            cmd.stdout(std::process::Stdio::from(stdout_clone))
                .stderr(std::process::Stdio::from(log));
        }
    }
    cmd.spawn()
        .map_err(|err| redku_i18n::tf("start fallback redku-shell: %v", &[&err.to_string()]))?;
    Ok(())
}

const DESKTOP_LOAD_WAIT: Duration = Duration::from_secs(25);

// waitForDesktopLoaded waits until Quickshell reports a finished load.
fn wait_for_desktop_loaded(started: Instant) -> bool {
    let path = PathBuf::from(sys::state_dir())
        .join("surfaces")
        .join("shell.log");
    let deadline = Instant::now() + DESKTOP_LOAD_WAIT;
    let not_before =
        std::time::SystemTime::now().checked_sub(started.elapsed() + Duration::from_secs(1));
    loop {
        let fresh = match std::fs::metadata(&path) {
            Ok(info) => match (info.modified(), not_before) {
                (Ok(modified), Some(earliest)) => modified >= earliest,
                (Ok(_), None) => true,
                _ => false,
            },
            Err(_) => false,
        };
        if fresh {
            if let Ok(body) = std::fs::read_to_string(&path) {
                if body.contains("Configuration Loaded") {
                    return true;
                }
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn wait_for_shell_ready(expected: bool) -> Result<bool, String> {
    if !sys::has("redku-shell") {
        if expected {
            return Err("redku-shell is not installed".to_string());
        }
        return Ok(false);
    }
    let shell = pkg_bin("redku-shell");
    if sys::run_quiet(&shell, &["sleep-ready"]).is_ok() {
        return Ok(true);
    }
    if !expected {
        return Ok(false);
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        if sys::run_quiet(&shell, &["sleep-ready"]).is_ok() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    Err("new redku-shell sleep guard did not become ready after restart".to_string())
}

// --- graphical session state (login1 over D-Bus) -----------------------------

fn prop_str(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    name: &str,
) -> Option<String> {
    match properties.get(name).map(|v| &**v) {
        Some(zbus::zvariant::Value::Str(s)) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn prop_bool(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
    name: &str,
) -> Option<bool> {
    match properties.get(name).map(|v| &**v) {
        Some(zbus::zvariant::Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn login1_graphical_user_properties(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
) -> bool {
    let Some(desktop) = prop_str(properties, "Desktop") else {
        return false;
    };
    let desktop = desktop.to_lowercase();
    let supported = redku_wm::detect::providers()
        .iter()
        .any(|provider| desktop == provider.to_lowercase());
    supported
        && prop_str(properties, "Type").as_deref() == Some("wayland")
        && matches!(
            prop_str(properties, "Class").as_deref(),
            Some("user" | "user-early")
        )
}

fn login1_local_graphical_user_properties(
    properties: &std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
) -> bool {
    let Some(remote) = prop_bool(properties, "Remote") else {
        return false;
    };
    !remote
        && matches!(
            prop_str(properties, "Type").as_deref(),
            Some("wayland" | "x11")
        )
        && matches!(
            prop_str(properties, "Class").as_deref(),
            Some("user" | "user-early")
        )
}

/// (present, active, local): whether a graphical session exists for this
/// user, whether it is active, and whether any local (non-remote)
/// graphical session exists. Mirrors Go's `graphicalSessionState`.
fn graphical_session_state() -> Result<(bool, bool, bool), String> {
    let conn = zbus::blocking::Connection::system()
        .map_err(|err| format!("connect login1 to inspect graphical sessions: {err}"))?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "ListSessions",
            &(),
        )
        .map_err(|err| format!("list login1 sessions: {err}"))?;
    let body = reply.body();
    let sessions: Vec<(String, u32, String, String, zbus::zvariant::ObjectPath)> = body
        .deserialize()
        .map_err(|err| format!("list login1 sessions: {err}"))?;
    let my_uid = unsafe { libc::getuid() };
    let mut present = false;
    let mut local = false;
    let mut inspect_err: Option<String> = None;
    for (id, uid, _user, _seat, path) in &sessions {
        if *uid != my_uid {
            continue;
        }
        let properties: Result<
            std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
            String,
        > = conn
            .call_method(
                Some("org.freedesktop.login1"),
                path,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &("org.freedesktop.login1.Session",),
            )
            .map_err(|err| err.to_string())
            .and_then(|reply| {
                let body = reply.body();
                body.deserialize().map_err(|err| err.to_string())
            });
        let properties = match properties {
            Ok(props) => props,
            Err(err) => {
                inspect_err = Some(err);
                continue;
            }
        };
        if login1_local_graphical_user_properties(&properties) {
            local = true;
        }
        if !login1_graphical_user_properties(&properties) {
            continue;
        }
        present = true;
        match prop_bool(&properties, "Active") {
            Some(true) => return Ok((true, true, local)),
            Some(false) => {}
            None => {
                inspect_err = Some(format!(
                    "login1 session {id} has no boolean Active property"
                ));
            }
        }
    }
    if let Some(err) = inspect_err {
        return Err(format!("inspect login1 sessions: {err}"));
    }
    Ok((present, false, local))
}

// --- snapper pre/post ---------------------------------------------------------

const UPDATE_SNAPSHOT_MARKER: &str = "/run/redku/update-snapshot";

fn snapshot_skip_message(root_btrfs: bool, snapper_installed: bool, root_config: bool) -> String {
    if !root_btrfs {
        return redku_i18n::tf(
            "note: %s",
            &[&redku_i18n::t(
                "root filesystem is not btrfs; snapshot and rollback are unavailable on this machine",
            )],
        );
    }
    if !snapper_installed {
        return redku_i18n::t("note: snapper not installed; skipping pre-update snapshot")
            .to_string();
    }
    if !root_config {
        return redku_i18n::t(
            "note: snapshot skipped, snapper root config missing; run 'redku doctor' to enable snapshots",
        )
        .to_string();
    }
    String::new()
}

fn snapper_pre(desc: &str) -> String {
    if let (false, reason) = runstate::snapshot_capability() {
        eprintln!("warning: {reason}");
        return String::new();
    }
    let note = snapshot_skip_message(
        sys::is_btrfs("/"),
        sys::has("snapper"),
        sys::exists("/etc/snapper/configs/root"),
    );
    if !note.is_empty() {
        eprintln!("{note}");
        return String::new();
    }
    match sys::run_out(
        "sudo",
        &[
            "snapper",
            "-c",
            SNAPSHOT_CONFIG,
            "create",
            "-t",
            "pre",
            "-c",
            "number",
            "-p",
            "-d",
            desc,
        ],
    ) {
        Ok(out) => {
            let start = bootmenu::proc_start_time(std::process::id() as i32);
            if !start.is_empty() && update_package_manager() == "dnf" {
                let _ = sys::write_root_file(
                    UPDATE_SNAPSHOT_MARKER,
                    &format!("{} {start}\n", std::process::id()),
                    "0644",
                );
            }
            out.trim().to_string()
        }
        Err(err) => {
            eprintln!(
                "{}",
                redku_i18n::tf("note: pre-update snapshot skipped: %v", &[&err])
            );
            String::new()
        }
    }
}

fn snapper_post(pre: &str, desc: &str) {
    if !runstate::snapshot_capability().0 || pre.is_empty() {
        return;
    }
    let _ = sys::sudo(&[
        "snapper",
        "-c",
        SNAPSHOT_CONFIG,
        "create",
        "-t",
        "post",
        "--pre-number",
        pre,
        "-c",
        "number",
        "-d",
        desc,
    ]);
    if update_package_manager() == "dnf" {
        let _ = sys::sudo(&["rm", "-f", UPDATE_SNAPSHOT_MARKER]);
    }
    // Prune here, on the path every update takes: snapper-cleanup.timer
    // is unreliable. Best-effort.
    let _ = sys::sudo(&["snapper", "-c", SNAPSHOT_CONFIG, "cleanup", "number"]);
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::rc::Rc;

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn overwrite_glob_covers_seeded_share_payloads() {
        // stage.sh seeds these unowned on a fresh box (brand art, npmrc);
        // the first (re)install must be able to overwrite them.
        for want in ["/usr/share/redku/brand/*", "/usr/share/redku/npmrc"] {
            assert!(
                REDKU_OVERWRITE_GLOB.split(',').any(|g| g.trim() == want),
                "overwrite glob missing {want}: {REDKU_OVERWRITE_GLOB}"
            );
        }
    }

    #[test]
    fn update_lock_excludes_a_second_holder() {
        let _lock = env_lock();
        let runtime = temp_dir("update-lock");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        let first = acquire_update_lock()
            .expect("acquire")
            .expect("lock file created");
        let second = acquire_update_lock();
        assert!(
            second.is_err(),
            "second acquire while held should report busy, got {second:?}"
        );
        drop(first);
        let third = acquire_update_lock().expect("reacquire after release");
        assert!(third.is_some());
    }

    #[test]
    fn pkg_bin_prefers_packaged_path() {
        // ls is packaged at /usr/bin/ls on any Arch install.
        assert_eq!(pkg_bin("ls"), "/usr/bin/ls");
        assert_eq!(
            pkg_bin("redku-no-such-binary-xyz"),
            "redku-no-such-binary-xyz"
        );
    }

    #[test]
    fn wanted_snapper_helpers_gating() {
        let ready = SnapHelpers {
            root_btrfs: true,
            snapper: true,
            ..SnapHelpers::default()
        };
        let mut both = ready.clone();
        both.limine = true;
        assert_eq!(
            wanted_snapper_helpers(&both),
            ["snap-pac", "limine-snapper-sync"]
        );
        assert_eq!(wanted_snapper_helpers(&ready), ["snap-pac"]);

        let mut has_snap_pac = both.clone();
        has_snap_pac.snap_pac = true;
        assert_eq!(
            wanted_snapper_helpers(&has_snap_pac),
            ["limine-snapper-sync"]
        );

        let mut all_present = has_snap_pac;
        all_present.limine_sync = true;
        assert!(wanted_snapper_helpers(&all_present).is_empty());

        assert!(
            wanted_snapper_helpers(&SnapHelpers {
                snapper: true,
                ..SnapHelpers::default()
            })
            .is_empty(),
            "non-btrfs root must offer nothing"
        );
        assert!(
            wanted_snapper_helpers(&SnapHelpers {
                root_btrfs: true,
                ..SnapHelpers::default()
            })
            .is_empty(),
            "snapper absent must offer nothing"
        );

        let mut void_ready = SnapHelpers {
            manager: "xbps".to_string(),
            root_btrfs: true,
            snapper: true,
            snapper_configured: true,
            limine: true,
            ..SnapHelpers::default()
        };
        assert_eq!(wanted_snapper_helpers(&void_ready), ["limine-snapper-sync"]);
        void_ready.snapper_configured = false;
        assert!(wanted_snapper_helpers(&void_ready).is_empty());
    }

    #[test]
    fn reset_failed_user_units_skips_unloaded_units() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_HOST_INIT", "systemd")]);
        let reset_calls: std::rc::Rc<std::cell::RefCell<Vec<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = reset_calls.clone();
        let hooks = Hooks {
            service: Rc::new(move |args: &[&str]| {
                if args.len() >= 3 && args[1] == "is-failed" {
                    return match args[2] {
                        "redku-idle.service" => 4,      // ExitAbsent
                        "redku-clamshell.service" => 3, // ExitFalse
                        "failed.service" => 0,          // ExitOK
                        _ => 0,
                    };
                }
                if args.len() >= 2 && args[1] == "reset-failed" {
                    recorded
                        .borrow_mut()
                        .extend(args[2..].iter().map(|s| s.to_string()));
                }
                0
            }),
            ..Hooks::default()
        };
        reset_failed_user_units(
            &[
                "redku-idle.service",
                "redku-clamshell.service",
                "failed.service",
            ],
            &hooks,
        );
        assert_eq!(reset_calls.borrow().clone(), ["failed.service"]);
    }

    #[test]
    fn start_shell_clears_start_limit_before_restart() {
        let _lock = env_lock();
        let bin = temp_dir("start-shell-bin");
        let shell_stub = bin.join("redku-shell");
        write_file(&shell_stub, "#!/bin/sh\n");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&shell_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _guard = EnvGuard::set(&[
            ("REDKU_HOST_INIT", "systemd"),
            ("PATH", &format!("{}:{}", bin.display(), old_path)),
        ]);
        let calls: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let hooks = Hooks {
            service: Rc::new(move |args: &[&str]| {
                recorded
                    .borrow_mut()
                    .push(args.iter().map(|s| s.to_string()).collect());
                0
            }),
            ..Hooks::default()
        };
        start_shell(&hooks).unwrap();
        let want: Vec<Vec<String>> = [
            vec!["--user", "daemon-reload"],
            vec!["--user", "reset-failed", "redku-shell.service"],
            vec!["--user", "restart", "redku-shell"],
        ]
        .iter()
        .map(|v| v.iter().map(|s| s.to_string()).collect())
        .collect();
        assert_eq!(calls.borrow().clone(), want);
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn void_snapshot_helper_uses_package_and_service_seams() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_HOST_PKGMGR", "xbps")]);
        let calls: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let hooks = Hooks {
            privileged: Rc::new(move |argv: &[String]| {
                recorded.borrow_mut().push(argv.to_vec());
                Ok(())
            }),
            ..Hooks::default()
        };
        install_snapshot_helper("limine-snapper-sync", &hooks).unwrap();
        let want: Vec<Vec<String>> = [
            vec!["redku-host", "pkg", "install", "limine-snapper-sync"],
            vec![
                "redku-host",
                "svc",
                "--system",
                "enable",
                "--now",
                "limine-snapper-sync.service",
            ],
        ]
        .iter()
        .map(|v| v.iter().map(|s| s.to_string()).collect())
        .collect();
        assert_eq!(calls.borrow().clone(), want);
    }

    // publishPrompt/awaitAnswer = the Hub consent back-channel.
    #[test]
    fn prompt_answer_round_trip() {
        let _lock = env_lock();
        let runtime = temp_dir("prompt-runtime");
        let _guard = EnvGuard::set(&[("XDG_RUNTIME_DIR", &runtime.to_string_lossy())]);
        progress().begin(&update_steps());

        // stale answer from a previous prompt must not satisfy this one.
        std::fs::write(crate::updater::runstate::answer_path(), b"Install").unwrap();
        crate::updater::runstate::publish_prompt(
            "snapper-helpers",
            "Enable snapshot helpers?",
            "detail",
            vec!["Install".to_string(), "Skip".to_string()],
        );
        assert!(
            std::fs::metadata(crate::updater::runstate::answer_path()).is_err(),
            "publishPrompt must clear a stale answer"
        );

        let state = crate::updater::runstate::read_state().expect("run-state exists");
        assert_eq!(state.phase, "prompt");
        assert_eq!(
            state.prompt.as_ref().map(|p| p.id.as_str()),
            Some("snapper-helpers")
        );

        // no answer in the window = decline.
        assert_eq!(crate::updater::runstate::await_answer(150), None);

        std::fs::write(crate::updater::runstate::answer_path(), b"Install\n").unwrap();
        assert_eq!(
            crate::updater::runstate::await_answer(2000).as_deref(),
            Some("Install")
        );
        assert!(
            std::fs::metadata(crate::updater::runstate::answer_path()).is_err(),
            "awaitAnswer must consume the answer file"
        );
        progress().idle();
    }

    #[test]
    fn system_upgrade_args_per_manager() {
        let lock = env_lock();
        let _lock = lock;
        for (manager, want) in [
            (
                "pacman",
                format!(
                    "sudo env SNAP_PAC_SKIP=y REDKU_MANAGED_UPDATE=1 pacman -Syu --noconfirm --overwrite {REDKU_OVERWRITE_GLOB}"
                ),
            ),
            ("xbps", "sudo env REDKU_MANAGED_UPDATE=1 xbps-install -Syu".to_string()),
            (
                "dnf",
                "sudo env REDKU_MANAGED_UPDATE=1 dnf5 upgrade -y --refresh".to_string(),
            ),
        ] {
            let bin = temp_dir("sysupgrade-bin");
            for name in ["pacman", "xbps-install", "dnf5", "dnf"] {
                let stub = bin.join(name);
                write_file(&stub, "#!/bin/sh\nexit 0\n");
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            let old_path = std::env::var("PATH").unwrap_or_default();
            let _guard = EnvGuard::set(&[
                ("REDKU_HOST_PKGMGR", manager),
                ("PATH", &format!("{}:{}", bin.display(), old_path)),
            ]);
            assert_eq!(system_upgrade_args().join(" "), want, "manager {manager}");
        }
    }

    #[test]
    fn snapshot_skip_message_distinguishes_non_btrfs_root() {
        let non_btrfs = snapshot_skip_message(false, true, false);
        assert!(non_btrfs.contains("root filesystem is not btrfs"));
        assert!(non_btrfs.contains("unavailable"));
        assert!(
            !non_btrfs.contains("doctor"),
            "non-btrfs note = {non_btrfs:?}"
        );

        let missing_config = snapshot_skip_message(true, true, false);
        assert!(missing_config.contains("root config missing"));
        assert!(missing_config.contains("redku doctor"));

        let got = snapshot_skip_message(true, false, false);
        assert!(
            got.contains("snapper not installed"),
            "missing-snapper note = {got:?}"
        );

        assert_eq!(snapshot_skip_message(true, true, true), "");
    }

    #[test]
    fn prime_sudo_skips_validation_when_noninteractive_works() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_UPDATE_UI", "")]);
        let calls: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let hooks = Hooks {
            prime_sudo_tty: Rc::new(|| true),
            prime_sudo_run: Rc::new(move |name: &str, args: &[&str]| {
                let mut argv = vec![name.to_string()];
                argv.extend(args.iter().map(|s| s.to_string()));
                recorded.borrow_mut().push(argv);
                Ok(())
            }),
            ..Hooks::default()
        };
        prime_sudo(&hooks);
        assert_eq!(calls.borrow().clone(), [vec!["sudo", "-n", "true"]]);
    }

    #[test]
    fn prime_sudo_prompts_after_noninteractive_fails() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_UPDATE_UI", "")]);
        let calls: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let hooks = Hooks {
            prime_sudo_tty: Rc::new(|| true),
            prime_sudo_run: Rc::new(move |name: &str, args: &[&str]| {
                let mut argv = vec![name.to_string()];
                argv.extend(args.iter().map(|s| s.to_string()));
                recorded.borrow_mut().push(argv);
                if args.first() == Some(&"-n") {
                    Err("password required".to_string())
                } else {
                    Ok(())
                }
            }),
            ..Hooks::default()
        };
        prime_sudo(&hooks);
        assert_eq!(
            calls.borrow().clone(),
            [vec!["sudo", "-n", "true"], vec!["sudo", "-v"]]
        );
    }

    #[test]
    fn dnf_pending_updates_accepts_exit_100() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_HOST_PKGMGR", "dnf")]);
        // Real probe against a stub dnf5 on PATH.
        let bin = temp_dir("dnf-bin");
        let dnf5 = bin.join("dnf5");
        write_file(
            &dnf5,
            "#!/bin/sh\n[ \"$*\" = 'check-upgrade -y' ] || exit 2\nprintf 'Last metadata expiration check: 0:00:02 ago\\nredku-desktop.x86_64 0:1.2.4-1.fc44 redku\\nkernel.x86_64 0:6.17.0-1.fc44 updates\\n'\nexit 100\n",
        );
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&dnf5, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _path_guard = EnvGuard::set(&[("PATH", &format!("{}:{}", bin.display(), old_path))]);
        let (out, code, err) = dnf_check_update_default();
        assert!(
            err.is_none() && code == 100 && out.contains("kernel.x86_64"),
            "check-update = code {code}, err {err:?}, output {out:?}"
        );

        let hooks = Hooks {
            dnf_check_update: Rc::new(dnf_check_update_default),
            dnf_installed_versions: Rc::new(|| {
                HashMap::from([
                    ("redku-desktop".to_string(), "0:1.2.3-1.fc44".to_string()),
                    ("kernel".to_string(), "0:6.16.0-1.fc44".to_string()),
                ])
            }),
            ..Hooks::default()
        };
        let got = dnf_pending_updates(&["redku-desktop".to_string()], &hooks);
        assert_eq!(
            got,
            [UpdateItem {
                name: "kernel".to_string(),
                old: "0:6.16.0-1.fc44".to_string(),
                new: "0:6.17.0-1.fc44".to_string(),
            }]
        );

        let failing = Hooks {
            dnf_check_update: Rc::new(|| {
                (String::new(), 1, Some("metadata unavailable".to_string()))
            }),
            ..Hooks::default()
        };
        assert!(dnf_pending_updates(&[], &failing).is_empty());
    }

    #[test]
    fn prowl_decide_table() {
        assert_eq!(prowl_decide(false, false), ProwlAction::Noop);
        assert_eq!(prowl_decide(true, true), ProwlAction::Managed);
        assert_eq!(prowl_decide(true, false), ProwlAction::SelfUpdate);
        assert_eq!(
            prowl_managed_line(""),
            redku_i18n::t("prowl comes from a package; refreshed with the system packages")
        );
        assert_eq!(
            prowl_managed_line("pacman"),
            redku_i18n::tf(
                "prowl is managed by %s; refreshed with the system packages",
                &[&"pacman"]
            )
        );
    }

    fn str_variant(s: &str) -> zbus::zvariant::OwnedValue {
        zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(s)).expect("str variant")
    }

    fn bool_variant(b: bool) -> zbus::zvariant::OwnedValue {
        zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(b)).expect("bool variant")
    }

    #[test]
    fn login1_graphical_user_properties_cases() {
        let props = |session_type: &str, class: &str, desktop: &str| {
            HashMap::from([
                ("Type".to_string(), str_variant(session_type)),
                ("Class".to_string(), str_variant(class)),
                ("Desktop".to_string(), str_variant(desktop)),
            ])
        };
        let cases: Vec<(&str, HashMap<String, zbus::zvariant::OwnedValue>, bool)> = vec![
            (
                "wayland Hyprland user",
                props("wayland", "user", "Hyprland"),
                true,
            ),
            (
                "x11 niri early user",
                props("x11", "user-early", "niri"),
                false,
            ),
            ("tty user", props("tty", "user", "Hyprland"), false),
            (
                "wayland greeter",
                props("wayland", "greeter", "Hyprland"),
                false,
            ),
            (
                "wayland lock screen",
                props("wayland", "lock-screen", "Hyprland"),
                false,
            ),
            ("other desktop", props("wayland", "user", "GNOME"), false),
            ("unnamed desktop", props("wayland", "user", ""), false),
            (
                "missing class",
                HashMap::from([
                    ("Type".to_string(), str_variant("wayland")),
                    ("Desktop".to_string(), str_variant("Hyprland")),
                ]),
                false,
            ),
        ];
        for (name, properties, want) in cases {
            assert_eq!(
                login1_graphical_user_properties(&properties),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn login1_local_graphical_user_properties_cases() {
        let props = |session_type: &str, class: &str, remote: bool| {
            HashMap::from([
                ("Type".to_string(), str_variant(session_type)),
                ("Class".to_string(), str_variant(class)),
                ("Remote".to_string(), bool_variant(remote)),
            ])
        };
        let cases = [
            ("local wayland user", props("wayland", "user", false), true),
            (
                "local x11 early user",
                props("x11", "user-early", false),
                true,
            ),
            ("remote wayland user", props("wayland", "user", true), false),
            ("local tty user", props("tty", "user", false), false),
            (
                "local wayland greeter",
                props("wayland", "greeter", false),
                false,
            ),
        ];
        for (name, properties, want) in cases {
            assert_eq!(
                login1_local_graphical_user_properties(&properties),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn needs_update_sleep_guard_table() {
        let cases = [
            ("runit SSH only", "xbps", "runit", false, false, false),
            (
                "runit unnamed local desktop",
                "xbps",
                "runit",
                false,
                true,
                true,
            ),
            ("runit known desktop", "xbps", "runit", true, true, true),
            ("Fedora SSH only", "dnf", "systemd", false, false, false),
            ("Fedora local desktop", "dnf", "systemd", false, true, true),
            ("Arch SSH only", "pacman", "systemd", false, false, true),
        ];
        for (name, manager, init, graphical, local, want) in cases {
            assert_eq!(
                needs_update_sleep_guard(manager, init, graphical, local),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn runit_sleep_guard_skipped_without_graphical_session() {
        let _lock = env_lock();
        let empty_bin = temp_dir("empty-bin");
        let _guard = EnvGuard::set(&[
            ("REDKU_HOST_INIT", "runit"),
            ("PATH", &empty_bin.to_string_lossy()),
        ]);
        let guard = acquire_update_sleep_guard(false, &Hooks::default())
            .expect("SSH-only guard acquisition");
        assert!(
            guard.conn.lock().unwrap().is_none() && !guard.transient,
            "want inert guard"
        );
        let hooks = Hooks::default();
        guard.release(&*hooks.service).unwrap();

        std::env::set_var("REDKU_HOST_INIT", "systemd");
        let err = acquire_update_sleep_guard(false, &Hooks::default())
            .err()
            .expect("systemd SSH guard without systemctl should fail");
        assert!(
            err.contains("systemctl is required"),
            "systemd SSH guard error = {err:?}, want missing systemctl"
        );
    }

    #[test]
    fn list_inhibitors_parses_live_systemd_reply() {
        // Regression: current systemd returns ListInhibitors as
        // `a(ssssuu)`; deserializing as the legacy `a(sssssuu)` made
        // every update fail at the sleep-guard verify step with
        // "Signature mismatch". Skips when no system bus is reachable.
        let conn = match zbus::blocking::Connection::system() {
            Ok(conn) => conn,
            Err(_) => return,
        };
        let guard = UpdateSleepGuard {
            conn: std::sync::Mutex::new(Some(conn)),
            transient: false,
        };
        let rows = list_inhibitors(&guard).expect("live ListInhibitors reply must parse");
        for row in &rows {
            assert!(!row.mode.is_empty(), "inhibitor mode parsed: {row:?}");
        }
    }

    #[test]
    fn dnf_sleep_guard_skipped_without_graphical_session() {
        let _lock = env_lock();
        let empty_bin = temp_dir("empty-bin-dnf");
        let _guard = EnvGuard::set(&[
            ("REDKU_HOST_PKGMGR", "dnf"),
            ("REDKU_HOST_INIT", "systemd"),
            ("PATH", &empty_bin.to_string_lossy()),
        ]);
        let guard = acquire_update_sleep_guard(false, &Hooks::default())
            .expect("SSH-only Fedora guard acquisition");
        assert!(
            guard.conn.lock().unwrap().is_none() && !guard.transient,
            "want inert guard"
        );
        let hooks = Hooks::default();
        guard.release(&*hooks.service).unwrap();
    }

    #[test]
    fn has_update_sleep_guard_requires_owned_block() {
        let owned = |what: &str, who: &str, mode: &str, uid: u32| Login1Inhibitor {
            what: what.to_string(),
            who: who.to_string(),
            why: String::new(),
            mode: mode.to_string(),
            uid,
            pid: 0,
        };
        let cases: Vec<(&str, Vec<Login1Inhibitor>, bool)> = vec![
            (
                "owned sleep block",
                vec![owned(
                    "sleep:shutdown",
                    "redku-session-cutover",
                    "block",
                    1000,
                )],
                true,
            ),
            (
                "wrong user",
                vec![owned("sleep", "redku-session-cutover", "block", 1001)],
                false,
            ),
            (
                "delay is not a block",
                vec![owned("sleep", "redku-session-cutover", "delay", 1000)],
                false,
            ),
            (
                "lid-only block",
                vec![owned(
                    "handle-lid-switch",
                    "redku-session-cutover",
                    "block",
                    1000,
                )],
                false,
            ),
            (
                "foreign owner",
                vec![owned("sleep", "other", "block", 1000)],
                false,
            ),
        ];
        for (name, inhibitors, want) in cases {
            assert_eq!(has_update_sleep_guard(&inhibitors, 1000), want, "{name}");
        }
    }

    #[test]
    fn package_power_cutover_retry_table() {
        let cases = [
            ("first rollout", false, false, true),
            ("completed hook", true, false, false),
            ("stale marker with emergency guard", true, true, true),
            ("failed unmarked adoption", false, true, true),
        ];
        for (name, marker, guard_active, want) in cases {
            assert_eq!(
                needs_package_power_cutover(marker, guard_active),
                want,
                "{name}"
            );
        }
    }

    #[test]
    fn package_power_cutover_recovery_uses_installed_helper() {
        let bin = temp_dir("cutover-bin");
        let helper = bin.join("redku-power-cutover");
        write_file(&helper, "#!/bin/sh\nexit 0\n");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let marker = bin.join("missing-marker");
        let got: std::rc::Rc<std::cell::RefCell<Vec<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let recorded = got.clone();
        let hooks = Hooks {
            service: Rc::new(|args: &[&str]| {
                if args.len() >= 3 && args[2] == "is-active" && args[1] == "--system" {
                    3
                } else {
                    0
                }
            }),
            sudo_cutover: Rc::new(move |args: &[&str]| {
                recorded
                    .borrow_mut()
                    .extend(args.iter().map(|s| s.to_string()));
                Ok(())
            }),
            ..Hooks::default()
        };
        ensure_package_power_cutover_at(
            &hooks,
            &marker.to_string_lossy(),
            &helper.to_string_lossy(),
        )
        .unwrap();
        assert_eq!(
            got.borrow().clone(),
            [
                "env",
                "REDKU_CUTOVER_STAGED=1",
                &helper.to_string_lossy(),
                "package"
            ]
        );
    }

    #[test]
    fn config_reload_result_accepts_provider_without_reload() {
        assert!(
            config_reload_result(&redku_wm::WmError::Unsupported("config.reload".to_string()))
                .is_ok()
        );
        assert!(config_reload_result(&redku_wm::WmError::NoProvider).is_err());
    }

    // A drifted /var/lib/redku mode (0700) hides the cutover marker from
    // the update's unprivileged stat; that must fall back to asking root.
    #[test]
    fn cutover_marker_falls_back_to_root_when_unreadable() {
        if unsafe { libc::geteuid() } == 0 {
            return; // root bypasses directory permissions
        }
        let _lock = env_lock();
        let closed = temp_dir("cutover-closed");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let guard = ClosedDirGuard(closed.clone());
        let marker = closed.join("power-cutover-hook-active");
        let probed = std::rc::Rc::new(std::cell::Cell::new(0));
        let probed_clone = probed.clone();
        let marker_clone = marker.clone();
        let hooks = Hooks {
            cutover_marker_exists_as_root: Rc::new(move |path: &str| {
                probed_clone.set(probed_clone.get() + 1);
                assert_eq!(path, marker_clone.to_string_lossy().as_ref());
                true
            }),
            ..Hooks::default()
        };
        assert!(package_cutover_marker_present(
            &marker.to_string_lossy(),
            &hooks
        ));
        assert_eq!(probed.get(), 1);

        let hooks = Hooks {
            cutover_marker_exists_as_root: Rc::new(|_| false),
            ..Hooks::default()
        };
        assert!(!package_cutover_marker_present(
            &marker.to_string_lossy(),
            &hooks
        ));

        // ENOENT must not wake the root probe at all.
        let missing = temp_dir("cutover-missing");
        let missing_marker = missing.join("power-cutover-hook-active");
        let probed2 = std::rc::Rc::new(std::cell::Cell::new(0));
        let probed2_clone = probed2.clone();
        let hooks = Hooks {
            cutover_marker_exists_as_root: Rc::new(move |_| {
                probed2_clone.set(probed2_clone.get() + 1);
                true
            }),
            ..Hooks::default()
        };
        assert!(!package_cutover_marker_present(
            &missing_marker.to_string_lossy(),
            &hooks
        ));
        assert_eq!(probed2.get(), 0);
        drop(guard);
    }

    struct ClosedDirGuard(PathBuf);

    impl Drop for ClosedDirGuard {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn db_rejection_cases() {
        let cases = [
            (
                "error: failed to commit transaction (conflicting files)",
                false,
            ),
            ("could not satisfy dependencies", false),
            ("target not found: redku-desktop", false),
            ("redku.db: invalid or corrupted package", true),
            ("signature from repository is unknown", true),
            ("could not read db file", true),
        ];
        for (msg, want) in cases {
            assert_eq!(
                db_rejection(&UpgradeError::Plain(msg.to_string())),
                want,
                "dbRejection({msg:?})"
            );
        }
        // "database" inside a package NAME in the detail lines is not a
        // database rejection: only the reasons count.
        let err =
            UpgradeError::Transaction(Box::new(crate::updater::upgradelog::TransactionError {
                reasons: vec![
                    "failed to prepare transaction (conflicting dependencies)".to_string()
                ],
                details: vec![
                    "unable to satisfy dependency 'python-databases' required by redku-hub"
                        .to_string(),
                ],
                err: "exit status 1".to_string(),
            }));
        assert!(!db_rejection(&err));
    }

    #[test]
    fn parallel_update_lanes_keep_repo_then_aur_order() {
        let ran = std::sync::atomic::AtomicUsize::new(0);
        let item = |name: &str| UpdateItem {
            name: name.to_string(),
            old: "1".to_string(),
            new: "2".to_string(),
        };
        let combined = combine_pending_and_aur(
            || {
                ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                vec![item("repo-a"), item("repo-b")]
            },
            || {
                ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                vec![item("aur-a")]
            },
        );
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 2);
        let names: Vec<&str> = combined.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["repo-a", "repo-b", "aur-a"]);
    }

    // The doctor an update runs is the CLI that update just moved.
    #[test]
    fn doctor_bin_follows_what_the_update_moved() {
        let _lock = env_lock();
        let home = temp_dir("doctor-bin-home");
        let _guard = EnvGuard::set(&[("HOME", &home.to_string_lossy())]);
        let built = home.join(".local/bin/redku");
        write_file(&built, "#!/bin/sh\n");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&built, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(doctor_bin(true), built.to_string_lossy());
        assert_ne!(doctor_bin(false), built.to_string_lossy().as_ref());
    }
}
