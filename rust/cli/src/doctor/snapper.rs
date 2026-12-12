//! The snapper "root" config reconciler, mirroring the snapper section
//! of `doctor/doctor.go`: the safety net behind every redku update —
//! the pre/post snapshot pair plus the Limine boot-menu entries that
//! make rollback work. Written by doctor when the installer's config
//! is missing (a deploy box, an upgrade from an older release, or
//! drift); warns honestly on a non-btrfs root; stays idempotent on a
//! healthy box.

use std::os::unix::fs::PermissionsExt as _;

// snapper_root_config mirrors installation/backend/lib/snapshots.sh
// verbatim: keep the two in sync so a doctored box matches a fresh install.
const SNAPPER_ROOT_CONFIG: &str = r#"# Redku snapper config for the root filesystem. Written by redku doctor when
# the installer's config is missing (a deploy box, an upgrade from an older
# release, or drift). Keys not listed here fall back to snapper's built-in
# defaults.
SUBVOLUME="/"
FSTYPE="btrfs"
QGROUP=""
SPACE_LIMIT="0.5"
FREE_LIMIT="0.2"
ALLOW_USERS=""
ALLOW_GROUPS=""
SYNC_ACL="no"
BACKGROUND_COMPARISON="yes"
NUMBER_CLEANUP="yes"
NUMBER_MIN_AGE="1800"
NUMBER_LIMIT="10"
NUMBER_LIMIT_IMPORTANT="10"
TIMELINE_CREATE="no"
TIMELINE_CLEANUP="yes"
TIMELINE_MIN_AGE="1800"
TIMELINE_LIMIT_HOURLY="10"
TIMELINE_LIMIT_DAILY="7"
TIMELINE_LIMIT_WEEKLY="0"
TIMELINE_LIMIT_MONTHLY="0"
TIMELINE_LIMIT_YEARLY="0"
EMPTY_PRE_POST_CLEANUP="yes"
EMPTY_PRE_POST_MIN_AGE="1800"
"#;

const SNAPPER_CONFD_ROOT: &str = r#"## Path: System/Snapper
## Type: string
## Default: ""
# Snapper configs the systemd units and pacman hooks operate on.
SNAPPER_CONFIGS="root"
"#;

/// Where snapper's units read SNAPPER_CONFIGS: Fedora keeps it under
/// /etc/sysconfig.
pub(crate) fn snapper_confd_path(manager: &str) -> &'static str {
    if manager == "dnf" {
        "/etc/sysconfig/snapper"
    } else {
        "/etc/conf.d/snapper"
    }
}

/// What [`plan_snapper`] hands to [`reconcile_snapper`]: ok = leave the
/// box alone; the warn variants surface as-is; create writes the
/// canonical layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnapperOutcome {
    Ok,
    WarnNotBtrfs,
    WarnInconsistent,
    Create,
    WarnMissingPkgs,
    OptedOut,
    MoveSnapshots,
}

/// The slice of the filesystem the snapper reconciler looks at, lifted
/// to a value so [`plan_snapper`] is unit-testable without real /etc or
/// running snapper/btrfs.
#[derive(Debug, Clone, Default)]
pub(crate) struct SnapperState {
    pub manager: String,
    pub root_is_btrfs: bool,
    pub config_exists: bool,
    pub opted_out: bool,
    pub snapshots_exists: bool,
    pub snapshots_is_subvol: bool,
    /// A /.snapshots subvolume inside the root subvolume, the layout
    /// `snapper create-config /` makes. Fedora's needs its own
    /// top-level one.
    pub snapshots_nested: bool,
    /// A /.snapshots mounted, through fstab, from a subvolume inside
    /// the root.
    pub snapshots_mounted_in_root: bool,
    pub snapshots_mode: u32,
    pub confd_exists: bool,
    pub confd_contents: String,
    pub snapper_installed: bool,
    pub snap_pac_installed: bool,
    pub limine_installed: bool,
    pub limine_sync_installed: bool,
    pub limine_sync_enabled: bool,
}

/// Picks the branch from observed state. Pure, no IO (the install
/// advice and service enable advice come through the hooks, as Go's
/// package vars do).
pub(crate) fn plan_snapper(
    state: &SnapperState,
    hooks: &super::Hooks,
) -> (SnapperOutcome, Vec<String>) {
    let manager = if state.manager.is_empty() {
        "pacman".to_string()
    } else {
        state.manager.clone()
    };
    if !state.config_exists {
        if !state.root_is_btrfs {
            return (SnapperOutcome::WarnNotBtrfs, Vec::new());
        }
        // The installer records an explicit "no snapshots" choice
        // (REDKU_SUBVOL_SNAPSHOTS=0) as /etc/redku/snapshots-disabled;
        // creating the layout anyway would silently revert it on the
        // first update. An existing config always wins over a stale
        // marker.
        if state.opted_out {
            return (SnapperOutcome::OptedOut, Vec::new());
        }
        if !state.snapper_installed {
            return (SnapperOutcome::WarnMissingPkgs, Vec::new());
        }
        return (SnapperOutcome::Create, Vec::new());
    }
    if state.snapshots_nested {
        return (SnapperOutcome::MoveSnapshots, Vec::new());
    }
    let mut problems: Vec<String> = Vec::new();
    if state.snapshots_exists && !state.snapshots_is_subvol {
        problems.push(
            redku_i18n::t("/.snapshots is a plain directory, not a btrfs subvolume").to_string(),
        );
    }
    if state.snapshots_mounted_in_root {
        problems.push(redku_i18n::t("/.snapshots is mounted from a subvolume inside the root subvolume, so a restore would take the snapshots with it and the boot menu leaves them out").to_string());
    }
    if state.snapshots_exists && state.snapshots_mode != 0o750 {
        problems.push(redku_i18n::tf(
            "/.snapshots is mode %s, expected 0750",
            &[&format!("{:04o}", state.snapshots_mode)],
        ));
    }
    if state.confd_exists && !state.confd_contents.contains("root") {
        problems.push(redku_i18n::tf(
            "%s does not list the root config (timers and hooks will skip it)",
            &[&snapper_confd_path(&manager)],
        ));
    }
    if !state.snapper_installed {
        problems.push(redku_i18n::tf(
            "snapper is not installed; the root config exists but cannot be used (%s)",
            &[&(hooks.install_advice)(&["snapper".to_string()])],
        ));
    }
    if manager == "pacman" && !state.snap_pac_installed {
        problems.push(redku_i18n::t("snap-pac is not installed, so pacman transactions are not auto-snapshotted (sudo pacman -S snap-pac)").to_string());
    }
    // Only meaningful under Limine; a GRUB box (converted CachyOS and
    // the like) is healthy without it and must not warn forever.
    if state.limine_installed {
        if !state.limine_sync_installed {
            let advice = if manager == "xbps" {
                (hooks.install_advice)(&["limine-snapper-sync".to_string()])
            } else {
                "redku-pkg-aur-add limine-snapper-sync".to_string()
            };
            problems.push(redku_i18n::tf(
                "limine-snapper-sync is not installed, so snapshots are not in the Limine boot menu (%s)",
                &[&advice],
            ));
        } else if !state.limine_sync_enabled {
            problems.push(redku_i18n::tf(
                "limine-snapper-sync.service is disabled, so new snapshots never reach the Limine boot menu (%s)",
                &[&super::system_service_enable_advice(
                    hooks,
                    "limine-snapper-sync.service",
                    true,
                )],
            ));
        }
    }
    if problems.is_empty() {
        return (SnapperOutcome::Ok, Vec::new());
    }
    (SnapperOutcome::WarnInconsistent, problems)
}

/// Reads /etc + /.snapshots into a [`SnapperState`]. All non-privileged
/// stats and world-readable files; privileged writes happen later in
/// the create branch under sudo, like every other reconciler.
pub(crate) fn gather_snapper_state(hooks: &super::Hooks) -> SnapperState {
    let manager = (hooks.package_manager)().unwrap_or_default();
    let mut state = SnapperState {
        manager: manager.clone(),
        root_is_btrfs: crate::sys::is_btrfs("/"),
        config_exists: crate::sys::exists("/etc/snapper/configs/root"),
        opted_out: crate::sys::exists("/etc/redku/snapshots-disabled"),
        snapper_installed: (hooks.package_installed)("snapper"),
        snap_pac_installed: manager == "pacman" && (hooks.package_installed)("snap-pac"),
        limine_installed: (hooks.package_installed)("limine"),
        limine_sync_installed: (hooks.package_installed)("limine-snapper-sync"),
        limine_sync_enabled: super::system_service_enabled(hooks, "limine-snapper-sync.service"),
        ..SnapperState::default()
    };
    if let Ok(info) = std::fs::metadata("/.snapshots") {
        state.snapshots_exists = true;
        state.snapshots_mode = info.permissions().mode() & 0o777;
        state.snapshots_is_subvol = crate::sys::is_btrfs_subvolume_root("/.snapshots");
        if manager == "dnf" && state.snapshots_is_subvol {
            let snaps = super::snapshots_toplevel::mount_fs_root("/.snapshots");
            state.snapshots_nested = snaps.is_empty();
            state.snapshots_mounted_in_root = super::snapshots_toplevel::inside_subvol(
                &snaps,
                &super::snapshots_toplevel::mount_fs_root("/"),
            );
        }
    }
    if let Ok(body) = std::fs::read_to_string(snapper_confd_path(&manager)) {
        state.confd_exists = true;
        state.confd_contents = body;
    }
    state
}

/// Converges the snapper "root" config. Btrfs root + no config → write
/// the canonical installer layout. Non-btrfs root → warn honestly
/// instead of silently ok. Healthy box → consistency checks gate "ok".
pub(crate) fn reconcile_snapper(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (supported, reason) = (hooks.snapshots)();
    if !supported {
        return super::note_res(reason);
    }
    let state = gather_snapper_state(hooks);
    let (outcome, problems) = plan_snapper(&state, hooks);
    match outcome {
        SnapperOutcome::WarnNotBtrfs => super::warn_res(redku_i18n::t(
            "root filesystem is not btrfs; snapshot and rollback are unavailable on this machine",
        )),
        SnapperOutcome::WarnMissingPkgs => super::warn_res(redku_i18n::t(
            "root is btrfs but snapper is not installed; snapshots and rollback are off",
        ))
        .with_fix(redku_i18n::tf(
            "%s, then redku doctor",
            &[&(hooks.install_advice)(&["snapper".to_string()])],
        )),
        SnapperOutcome::OptedOut => super::ok_res(redku_i18n::t(
            "snapshots were declined at install (/etc/redku/snapshots-disabled); delete the marker and run `redku doctor` to enable them",
        )),
        SnapperOutcome::Create => {
            if check_only {
                return super::would_res(redku_i18n::t(
                    "snapper root config is missing; snapshots and rollback are off",
                ))
                .with_fix(redku_i18n::t("redku doctor (creates the snapper root config)"));
            }
            create_snapper_root_config(&state, hooks)
        }
        SnapperOutcome::MoveSnapshots => {
            if check_only {
                return super::would_res(redku_i18n::t(
                    "/.snapshots sits inside the root subvolume, so snapshots cannot be booted or restored",
                ))
                .with_fix(redku_i18n::t(
                    "redku doctor (moves it to its own top-level btrfs subvolume)",
                ));
            }
            if let Err(err) = super::snapshots_toplevel::move_nested_snapshots() {
                return super::snapshots_toplevel::snapshots_move_failed(&err);
            }
            let _ = crate::sys::sudo(&["chmod", "0750", "/.snapshots"]);
            let _ = crate::sys::sudo(&["chown", "root:root", "/.snapshots"]);
            super::fixed_res(redku_i18n::t(
                "moved /.snapshots to its own top-level btrfs subvolume, so snapshots can be booted and restored",
            ))
        }
        SnapperOutcome::WarnInconsistent => {
            let mut remedy =
                redku_i18n::t("see https://wiki.archlinux.org/title/Snapper").to_string();
            match state.manager.as_str() {
                "xbps" => {
                    remedy = redku_i18n::t("run `redku doctor`; use `redku-host pkg advice <package>` for a missing snapshot package").to_string();
                }
                "dnf" => {
                    remedy = redku_i18n::t(
                        "see https://docs.fedoraproject.org/en-US/quick-docs/snapper/",
                    )
                    .to_string();
                    if state.snapshots_mounted_in_root {
                        remedy = redku_i18n::t("drop the /.snapshots line from /etc/fstab and run `sudo umount /.snapshots`; redku doctor then moves it to its own top-level subvolume").to_string();
                    }
                }
                _ => {}
            }
            super::warn_res(problems.join("; ")).with_fix(remedy)
        }
        SnapperOutcome::Ok => super::ok_res(redku_i18n::t("snapper root config is consistent")),
    }
}

/// Lays the installer's layout down on a live box. A pre-existing
/// plain-directory /.snapshots is left to a human: it might hold user
/// data, and the risk of rmdir clobbering it isn't worth saving the
/// extra command.
fn create_snapper_root_config(state: &SnapperState, hooks: &super::Hooks) -> super::RecResult {
    let mut actions: Vec<String> = Vec::new();

    if !state.snapshots_exists && state.manager == "dnf" {
        if let Err(err) = super::snapshots_toplevel::create_top_level_snapshots() {
            return super::fail_res(redku_i18n::tf("setting up /.snapshots: %v", &[&err]))
                .with_fix(redku_i18n::t(
                    "give /.snapshots its own top-level btrfs subvolume in /etc/fstab, then re-run redku doctor",
                ));
        }
        actions.push("/.snapshots subvolume".to_string());
    } else if state.snapshots_nested {
        if let Err(err) = super::snapshots_toplevel::move_nested_snapshots() {
            return super::snapshots_toplevel::snapshots_move_failed(&err);
        }
        actions.push("/.snapshots subvolume".to_string());
    } else if !state.snapshots_exists {
        if let Err(err) = crate::sys::run("sudo", &["btrfs", "subvolume", "create", "/.snapshots"])
        {
            return super::fail_res(redku_i18n::tf(
                "creating /.snapshots subvolume: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "sudo btrfs subvolume create /.snapshots, then re-run redku doctor",
            ));
        }
        actions.push("/.snapshots subvolume".to_string());
    } else if !state.snapshots_is_subvol {
        return super::warn_res(redku_i18n::t("/.snapshots exists as a plain directory; remove or convert it before the snapper config can be created"))
            .with_fix(redku_i18n::t("inspect /.snapshots, then `sudo rmdir /.snapshots && sudo btrfs subvolume create /.snapshots` and re-run redku doctor"));
    }

    if let Err(err) = crate::sys::run("sudo", &["chmod", "0750", "/.snapshots"]) {
        return super::fail_res(redku_i18n::tf("chmod /.snapshots: %v", &[&err]));
    }
    if let Err(err) = crate::sys::run("sudo", &["chown", "root:root", "/.snapshots"]) {
        return super::fail_res(redku_i18n::tf("chown /.snapshots: %v", &[&err]));
    }

    if let Err(err) = write_root_file("/etc/snapper/configs/root", SNAPPER_ROOT_CONFIG, "0640") {
        return super::fail_res(redku_i18n::tf(
            "writing /etc/snapper/configs/root: %v",
            &[&err],
        ));
    }
    actions.push("/etc/snapper/configs/root".to_string());

    let (new_confd, changed) = merged_confd_root(state.confd_exists, &state.confd_contents);
    if changed {
        let confd = snapper_confd_path(&state.manager);
        if let Err(err) = write_root_file(confd, &new_confd, "0644") {
            return super::fail_res(redku_i18n::tf("writing %s: %v", &[&confd, &err]));
        }
        actions.push(confd.to_string());
    }

    // Service enablement is best-effort. A healthy install has both; a
    // package mirror outage can leave limine-snapper-sync absent
    // without invalidating the root config just written.
    let _ = super::run_system_service(hooks, &["enable", "--now", "snapper-cleanup.timer"]);
    if (hooks.package_installed)("limine-snapper-sync") {
        let _ =
            super::run_system_service(hooks, &["enable", "--now", "limine-snapper-sync.service"]);
    }

    super::fixed_res(redku_i18n::tf(
        "created snapper root config: %s",
        &[&actions.join(", ")],
    ))
}

/// The desired /etc/conf.d/snapper contents + whether they differ from
/// the current file. Missing file → canonical snippet.
/// SNAPPER_CONFIGS already lists root → unchanged. SNAPPER_CONFIGS
/// lists other configs → append "root", keep them. File present, no
/// SNAPPER_CONFIGS line → add one. Split-on-whitespace tolerates both
/// "a b" and single-name styles snapper accepts in the wild.
pub(crate) fn merged_confd_root(present: bool, current: &str) -> (String, bool) {
    if !present {
        return (SNAPPER_CONFD_ROOT.to_string(), true);
    }
    let mut lines: Vec<String> = current.split('\n').map(|s| s.to_string()).collect();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let Some(value) = trimmed.strip_prefix("SNAPPER_CONFIGS=") else {
            continue;
        };
        let value = value.trim_matches('"');
        let mut configs: Vec<&str> = value.split_whitespace().collect();
        if configs.contains(&"root") {
            return (current.to_string(), false);
        }
        configs.push("root");
        lines[index] = format!("SNAPPER_CONFIGS=\"{}\"", configs.join(" "));
        return (lines.join("\n"), true);
    }
    let mut out = current.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("SNAPPER_CONFIGS=\"root\"\n");
    (out, true)
}

/// Stages contents in a temp file, then `sudo install -D` into place
/// at the given mode, owned root:root, so a regular-user `redku doctor`
/// still converges /etc. `install -D` makes the parent dir in one
/// shot, same pattern as the other privileged reconcilers that go
/// through sudo. Mirrors `writeRootFile`.
pub(crate) fn write_root_file(path: &str, contents: &str, mode: &str) -> Result<(), String> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let tmp = std::env::temp_dir().join(format!(
        "redku-snapper-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp).map_err(|err| err.to_string())?;
        file.write_all(contents.as_bytes())
            .map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    let result = crate::sys::run(
        "sudo",
        &[
            "install",
            "-D",
            "-m",
            mode,
            "-o",
            "root",
            "-g",
            "root",
            &tmp.to_string_lossy(),
            path,
        ],
    );
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Records a one-shot seed under the state dir, atomically, so a
/// reconciler that plants a default plants it exactly once and a later
/// removal by the user stands. Mirrors `markMigration`.
#[allow(dead_code)] // used by reconciler batches as they land
pub(crate) fn mark_migration(marker: &str) -> Result<(), String> {
    crate::sys::write_file_atomic(marker, "done\n", 0o644)
}

/// Reads the root snapper config. It is 0640 root:root, so fall back to
/// a cached sudo read; an unreadable config reads as empty, which is
/// neither number-only nor leaking, so the reconciler never acts on
/// files it cannot see.
pub(crate) fn snapper_root_config_contents() -> String {
    if let Ok(body) = std::fs::read_to_string("/etc/snapper/configs/root") {
        return body;
    }
    crate::sys::run_out("sudo", &["-n", "cat", "/etc/snapper/configs/root"]).unwrap_or_default()
}

/// One snapper config key, quotes trimmed; "" when absent.
pub(crate) fn config_value(contents: &str, key: &str) -> String {
    let prefix = format!("{key}=");
    for line in contents.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(&prefix) {
            return rest.trim_matches('"').to_string();
        }
    }
    String::new()
}

pub(crate) fn with_config_value(contents: &str, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = contents.split('\n').map(|s| s.to_string()).collect();
    let prefix = format!("{key}=");
    for line in &mut lines {
        if line.trim().starts_with(&prefix) {
            *line = format!("{key}=\"{value}\"");
            return lines.join("\n");
        }
    }
    format!("{}\n{key}=\"{value}\"\n", contents.trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn test_hooks() -> super::super::Hooks {
        super::super::Hooks {
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            ..super::super::Hooks::default()
        }
    }

    fn consistent() -> SnapperState {
        SnapperState {
            manager: "pacman".to_string(),
            root_is_btrfs: true,
            config_exists: true,
            snapshots_exists: true,
            snapshots_is_subvol: true,
            snapshots_mode: 0o750,
            confd_exists: true,
            confd_contents: "SNAPPER_CONFIGS=\"root\"\n".to_string(),
            snapper_installed: true,
            snap_pac_installed: true,
            limine_installed: true,
            limine_sync_installed: true,
            limine_sync_enabled: true,
            ..SnapperState::default()
        }
    }

    #[test]
    fn plan_snapper_table() {
        let hooks = test_hooks();
        let base = consistent();
        let with = |mutate: &dyn Fn(&mut SnapperState)| {
            let mut state = base.clone();
            mutate(&mut state);
            state
        };
        let cases: Vec<(&str, SnapperState, SnapperOutcome, &str)> = vec![
            (
                "missing config + btrfs + snapper installed converges with create",
                SnapperState {
                    root_is_btrfs: true,
                    snapper_installed: true,
                    ..SnapperState::default()
                },
                SnapperOutcome::Create,
                "",
            ),
            (
                "missing config + btrfs + snapper not installed recommends install",
                SnapperState {
                    root_is_btrfs: true,
                    ..SnapperState::default()
                },
                SnapperOutcome::WarnMissingPkgs,
                "",
            ),
            (
                "missing config + non-btrfs root warns honestly",
                SnapperState::default(),
                SnapperOutcome::WarnNotBtrfs,
                "",
            ),
            (
                "missing config + install-time opt-out marker is respected, not converged",
                SnapperState {
                    root_is_btrfs: true,
                    snapper_installed: true,
                    opted_out: true,
                    ..SnapperState::default()
                },
                SnapperOutcome::OptedOut,
                "",
            ),
            (
                "existing config wins over a stale opt-out marker",
                with(&|s| s.opted_out = true),
                SnapperOutcome::Ok,
                "",
            ),
            (
                "present + consistent reads ok",
                base.clone(),
                SnapperOutcome::Ok,
                "",
            ),
            (
                "/.snapshots wrong mode warns inconsistent",
                with(&|s| s.snapshots_mode = 0o755),
                SnapperOutcome::WarnInconsistent,
                "mode 0755",
            ),
            (
                "conf.d missing root warns inconsistent",
                with(&|s| s.confd_contents = "SNAPPER_CONFIGS=\"home\"\n".to_string()),
                SnapperOutcome::WarnInconsistent,
                "does not list the root config",
            ),
            (
                "/.snapshots is plain dir warns inconsistent",
                with(&|s| s.snapshots_is_subvol = false),
                SnapperOutcome::WarnInconsistent,
                "plain directory",
            ),
            (
                "configured but snap-pac missing recommends it",
                with(&|s| s.snap_pac_installed = false),
                SnapperOutcome::WarnInconsistent,
                "snap-pac",
            ),
            (
                "configured but limine-snapper-sync missing recommends it",
                with(&|s| s.limine_sync_installed = false),
                SnapperOutcome::WarnInconsistent,
                "limine-snapper-sync",
            ),
            (
                "sync installed but service disabled tells the exact enable",
                with(&|s| s.limine_sync_enabled = false),
                SnapperOutcome::WarnInconsistent,
                "limine-snapper-sync.service is disabled",
            ),
            (
                "non-limine box is healthy without the sync package",
                with(&|s| {
                    s.limine_installed = false;
                    s.limine_sync_installed = false;
                    s.limine_sync_enabled = false;
                }),
                SnapperOutcome::Ok,
                "",
            ),
        ];
        for (name, state, want, want_problem) in cases {
            let (got, problems) = plan_snapper(&state, &hooks);
            assert_eq!(got, want, "{name}: problems={problems:?}");
            if want_problem.is_empty() {
                assert!(
                    problems.is_empty(),
                    "{name}: unexpected problems: {problems:?}"
                );
            } else {
                let joined = problems.join(" | ");
                assert!(
                    joined.contains(want_problem),
                    "{name}: problems = {joined:?}, want one containing {want_problem:?}"
                );
            }
        }
    }

    #[test]
    fn plan_snapper_void_uses_host_snapshot_stack() {
        let mut hooks = test_hooks();
        hooks.package_manager = Rc::new(|| Ok("xbps".to_string()));
        let base = SnapperState {
            manager: "xbps".to_string(),
            root_is_btrfs: true,
            config_exists: true,
            snapshots_exists: true,
            snapshots_is_subvol: true,
            snapshots_mode: 0o750,
            confd_exists: true,
            confd_contents: "SNAPPER_CONFIGS=\"root\"\n".to_string(),
            snapper_installed: true,
            limine_installed: true,
            limine_sync_installed: true,
            limine_sync_enabled: true,
            ..SnapperState::default()
        };
        let (got, problems) = plan_snapper(&base, &hooks);
        assert_eq!(
            got,
            SnapperOutcome::Ok,
            "Void without snap-pac: {problems:?}"
        );
        assert!(problems.is_empty());

        let mut missing_sync = base.clone();
        missing_sync.limine_sync_installed = false;
        let (got, problems) = plan_snapper(&missing_sync, &hooks);
        let joined = problems.join(" ");
        assert_eq!(got, SnapperOutcome::WarnInconsistent);
        assert!(joined.contains("limine-snapper-sync"), "{joined}");
        for forbidden in ["pacman", "AUR", "systemctl"] {
            assert!(
                !joined.contains(forbidden),
                "Void advice mentions {forbidden:?}: {joined}"
            );
        }

        let mut disabled = base;
        disabled.limine_sync_enabled = false;
        let (got, problems) = plan_snapper(&disabled, &hooks);
        let joined = problems.join(" ");
        assert_eq!(got, SnapperOutcome::WarnInconsistent);
        assert!(
            joined.contains("redku-host svc --system enable --now limine-snapper-sync.service"),
            "disabled sync = {joined:?}, want host service advice"
        );
        assert!(
            !joined.contains("systemctl"),
            "Void service advice leaked systemctl: {joined}"
        );
    }

    #[test]
    fn fedora_snapper_plan_cases() {
        let hooks = test_hooks();
        let (outcome, _) = plan_snapper(
            &SnapperState {
                manager: "dnf".to_string(),
                root_is_btrfs: true,
                snapper_installed: true,
                ..SnapperState::default()
            },
            &hooks,
        );
        assert_eq!(outcome, SnapperOutcome::Create);

        let (outcome, problems) = plan_snapper(
            &SnapperState {
                manager: "dnf".to_string(),
                root_is_btrfs: true,
                config_exists: true,
                snapper_installed: true,
                snapshots_exists: true,
                snapshots_is_subvol: true,
                snapshots_mode: 0o750,
                confd_exists: true,
                confd_contents: "SNAPPER_CONFIGS=\"\"".to_string(),
                snap_pac_installed: true,
                ..SnapperState::default()
            },
            &hooks,
        );
        assert_eq!(outcome, SnapperOutcome::WarnInconsistent);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("/etc/sysconfig/snapper"),
            "{problems:?}"
        );
        let lowered = problems.join("; ").to_lowercase();
        for forbidden in ["pacman", "aur", "limine", "xbps"] {
            assert!(
                !lowered.contains(forbidden),
                "Fedora problem mentions {forbidden:?}"
            );
        }

        let (outcome, _) = plan_snapper(
            &SnapperState {
                manager: "dnf".to_string(),
                root_is_btrfs: true,
                config_exists: true,
                snapper_installed: true,
                snapshots_exists: true,
                snapshots_is_subvol: true,
                snapshots_nested: true,
                snapshots_mode: 0o750,
                ..SnapperState::default()
            },
            &hooks,
        );
        assert_eq!(outcome, SnapperOutcome::MoveSnapshots);

        let (outcome, problems) = plan_snapper(
            &SnapperState {
                manager: "dnf".to_string(),
                root_is_btrfs: true,
                config_exists: true,
                snapper_installed: true,
                snapshots_exists: true,
                snapshots_is_subvol: true,
                snapshots_mounted_in_root: true,
                snapshots_mode: 0o750,
                snap_pac_installed: true,
                ..SnapperState::default()
            },
            &hooks,
        );
        assert_eq!(outcome, SnapperOutcome::WarnInconsistent);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("inside the root"), "{problems:?}");
    }

    #[test]
    fn merged_confd_root_cases() {
        let (out, changed) = merged_confd_root(false, "");
        assert!(
            changed && out.contains("SNAPPER_CONFIGS=\"root\""),
            "{out:?}"
        );

        let input = "SNAPPER_CONFIGS=\"root\"\n";
        let (out, changed) = merged_confd_root(true, input);
        assert!(!changed && out == input, "present+root changed");

        let (out, changed) = merged_confd_root(true, "SNAPPER_CONFIGS=\"home\"\n");
        assert!(
            changed && out.contains("SNAPPER_CONFIGS=\"home root\""),
            "{out:?}"
        );

        let (out, changed) = merged_confd_root(true, "# user comment\n");
        assert!(
            changed && out.contains("SNAPPER_CONFIGS=\"root\"") && out.contains("# user comment"),
            "{out:?}"
        );
    }

    #[test]
    fn mode_problem_is_octal_padded() {
        let hooks = test_hooks();
        let mut state = consistent();
        state.snapshots_mode = 0o755;
        let (_, problems) = plan_snapper(&state, &hooks);
        assert!(
            problems.iter().any(|p| p.contains("mode 0755")),
            "{problems:?}"
        );
    }
}
