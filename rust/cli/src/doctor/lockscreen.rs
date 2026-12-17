//! The in-session lockscreen reconciler, mirroring
//! `doctor/reconcile_lockscreen.go`: lay the shipped qylock bundle
//! down where it is missing (staging it for the next shell-daemon
//! start so a live daemon is never swapped under), migrate the
//! legacy Tape skin, and converge an installed bundle — and the
//! SDDM greeter copy of it — onto the shipped one.

use std::collections::HashMap;
use std::os::unix::io::AsRawFd as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::greeter::{GREETER_COMPOSITOR_BIN, GREETER_THEME_DIR};

const DEFAULT_LOCK_SKIN: &str = "clockwork/orbital";

/// The package payload lockscreen tree.
const PACKAGED_LOCKSCREEN: &str = "/usr/share/redku/lockscreen";

/// The lockscreen tree this box runs. A box that updates from a source
/// checkout deploys that checkout's lock, and its packages can be an
/// older line (a stable package under a dev checkout), so the checkout
/// comes first there; measuring against the package would restage the
/// older lock after every update. A packaged box uses the payload.
fn pick_lockscreen_source(repo_dir: Option<&Path>, payload_dir: &Path) -> Option<PathBuf> {
    if let Some(dir) = repo_dir {
        if crate::sys::exists(&dir.join("qylock").to_string_lossy()) {
            return Some(dir.to_path_buf());
        }
    }
    if crate::sys::exists(&payload_dir.join("qylock").to_string_lossy()) {
        return Some(payload_dir.to_path_buf());
    }
    None
}

fn lockscreen_source() -> String {
    let repo_dir =
        crate::sys::resolve_repo().map(|repo| PathBuf::from(repo).join("ryoku/lockscreen"));
    pick_lockscreen_source(repo_dir.as_deref(), Path::new(PACKAGED_LOCKSCREEN))
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The qylock bundle of the lockscreen tree this box runs.
fn lock_bundle() -> String {
    let source = lockscreen_source();
    if source.is_empty() {
        return String::new();
    }
    let bundle = PathBuf::from(source).join("qylock");
    if crate::sys::exists(&bundle.to_string_lossy()) {
        bundle.to_string_lossy().into_owned()
    } else {
        String::new()
    }
}

/// The shipped installer of the lockscreen tree this box runs.
fn lockscreen_installer() -> String {
    let source = lockscreen_source();
    if source.is_empty() {
        return String::new();
    }
    let installer = PathBuf::from(source).join("install-qylock");
    if crate::sys::exists(&installer.to_string_lossy()) {
        installer.to_string_lossy().into_owned()
    } else {
        String::new()
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

fn locker_path() -> PathBuf {
    home().join(".local/share/quickshell-lockscreen/lock.sh")
}

fn staged_locker_path() -> PathBuf {
    home().join(".local/share/redku/qylock-next/lockscreen/lock.sh")
}

/// Whether any regular file under src is missing at, or differs
/// from, the same relative path under dst. Extra files under dst
/// do not count.
fn tree_differs(src: &Path, dst: &Path) -> bool {
    fn walk(dir: &Path, src: &Path, dst: &Path, differs: &mut bool) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if *differs {
                return;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                walk(&path, src, dst, differs);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(src) else {
                continue;
            };
            let want = std::fs::read(&path).ok();
            let got = std::fs::read(dst.join(rel)).ok();
            if want != got {
                *differs = true;
            }
        }
    }
    let mut differs = false;
    walk(src, src, dst, &mut differs);
    differs
}

/// Whether dst is missing or differs byte-for-byte from src. An
/// unreadable src never counts as differing.
fn file_differs(src: &str, dst: &str) -> bool {
    let Ok(a) = std::fs::read(src) else {
        return false;
    };
    match std::fs::read(dst) {
        Err(_) => true,
        Ok(b) => a != b,
    }
}

/// The installed in-session lock (its runner and the default skin)
/// no longer matches what the package ships.
fn lockscreen_stale(bundle: &str) -> bool {
    let bundle = PathBuf::from(bundle);
    tree_differs(
        &bundle.join("quickshell-lockscreen"),
        &home().join(".local/share/quickshell-lockscreen"),
    ) || tree_differs(
        &bundle.join("themes").join(DEFAULT_LOCK_SKIN),
        &home()
            .join(".local/share/qylock/themes")
            .join(DEFAULT_LOCK_SKIN),
    )
}

fn greeter_clock24h() -> bool {
    let path = PathBuf::from(crate::sys::config_home()).join("redku/shell.json");
    let Ok(body) = std::fs::read(&path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return false;
    };
    value
        .get("general")
        .and_then(|general| general.get("clock_format_24_h"))
        .and_then(|flag| flag.as_bool())
        .unwrap_or(false)
}

fn parse_go_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// (value, parsed) for the clock24h key in an installed theme.conf.
fn installed_greeter_clock24h(path: &str) -> (bool, bool) {
    for line in super::report::read_file_safe(path).lines() {
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "clock24h" {
                return match parse_go_bool(value.trim()) {
                    Some(parsed) => (parsed, true),
                    None => (false, false),
                };
            }
        }
    }
    (false, false)
}

/// The shared SDDM host for every skin: stale when the host files
/// differ, the clock format disagrees with shell.json, or (for the
/// shipped default skin only) the skin beneath it differs.
fn greeter_stale(bundle: &str) -> bool {
    let pref = super::report::read_file_safe(
        &PathBuf::from(crate::sys::config_home())
            .join("qylock/theme")
            .to_string_lossy(),
    )
    .trim()
    .to_string();
    if !crate::sys::exists(&format!("{GREETER_THEME_DIR}/Main.qml")) {
        return false;
    }
    let (installed_clock, has_clock_format) =
        installed_greeter_clock24h(&format!("{GREETER_THEME_DIR}/theme.conf"));
    let bundle_path = PathBuf::from(bundle);
    if file_differs(
        &bundle_path.join("sddm-host/Main.qml").to_string_lossy(),
        &format!("{GREETER_THEME_DIR}/Main.qml"),
    ) || file_differs(
        &bundle_path
            .join("sddm-host/metadata.desktop")
            .to_string_lossy(),
        &format!("{GREETER_THEME_DIR}/metadata.desktop"),
    ) || !has_clock_format
        || installed_clock != greeter_clock24h()
    {
        return true;
    }
    if !pref.is_empty() && pref != DEFAULT_LOCK_SKIN {
        return false;
    }
    tree_differs(
        &bundle_path.join("themes").join(DEFAULT_LOCK_SKIN),
        &PathBuf::from(GREETER_THEME_DIR).join("theme"),
    )
}

/// Lays the selected skin beneath the shared SDDM host. An old
/// optional skin installed directly at the greeter root is its own
/// migration source; the default refreshes from the bundle.
fn refresh_greeter(bundle: &str) -> Result<(), String> {
    let pref = super::report::read_file_safe(
        &PathBuf::from(crate::sys::config_home())
            .join("qylock/theme")
            .to_string_lossy(),
    )
    .trim()
    .to_string();
    let mut src = PathBuf::from(bundle).join("themes").join(DEFAULT_LOCK_SKIN);
    if !pref.is_empty() && pref != DEFAULT_LOCK_SKIN {
        let wrapped = PathBuf::from(GREETER_THEME_DIR).join("theme");
        if crate::sys::exists(&wrapped.join("Main.qml").to_string_lossy()) {
            src = wrapped;
        } else {
            src = PathBuf::from(GREETER_THEME_DIR);
        }
    }
    let installer = PathBuf::from(bundle).join("sddm-host/install-greeter-theme");
    crate::sys::run(
        "sudo",
        &[
            &installer.to_string_lossy(),
            &src.to_string_lossy(),
            GREETER_THEME_DIR,
            if greeter_clock24h() { "true" } else { "false" },
        ],
    )
}

/// The shipped greeter compositor script on a dev checkout; ""
/// on a package box, where redku-desktop owns the installed copy
/// and there is nothing to reconcile.
fn greeter_script_source() -> String {
    if let Some(repo) = crate::sys::resolve_repo() {
        let candidate = PathBuf::from(repo).join("ryoku/lockscreen/sddm/redku-greeter");
        if crate::sys::exists(&candidate.to_string_lossy()) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    String::new()
}

/// Whether the installed greeter compositor script is missing or
/// drifted from the checkout copy at `dst`.
fn greeter_script_stale_at(src: &str, dst: &str) -> bool {
    !src.is_empty() && file_differs(src, dst)
}

/// Installs the shipped greeter compositor script, executable and
/// root-owned like the package lays it down.
fn refresh_greeter_script(src: &str) -> Result<(), String> {
    crate::sys::run("sudo", &["install", "-Dm755", src, GREETER_COMPOSITOR_BIN])
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// Runs the shipped installer in stage mode under the power
/// cutover generation guard, staging the whole bundle for the
/// shell daemon to promote at its next start. Errors carry the
/// captured output first (as Go's `([]byte, error)`).
fn stage_lockscreen(installer: &str) -> Result<(), (String, String)> {
    let runtime_dir = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::temp_dir(),
    };
    let lock_path = runtime_dir.join("redku-power-cutover.lock");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let lock_file = options
        .open(&lock_path)
        .map_err(|err| (String::new(), err.to_string()))?;
    // SAFETY: fd is a live file this call owns; flock has no other preconditions.
    let locked = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) };
    if locked != 0 {
        return Err((String::new(), "flock failed".to_string()));
    }
    stage_lockscreen_guarded(installer)
}

fn stage_lockscreen_guarded(installer: &str) -> Result<(), (String, String)> {
    let mut guarded = false;
    if let Some(helper) = crate::sys::look_path("redku-power-cutover") {
        let out = std::process::Command::new(&helper)
            .arg("generation-guard-start")
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|err| (String::new(), err.to_string()))?;
        let combined = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            return Err((combined, format!("exit status {}", out.status)));
        }
        guarded = true;
    }
    let result = run_installer(installer, guarded);
    if guarded {
        if let Some(helper) = crate::sys::look_path("redku-power-cutover") {
            let _ = std::process::Command::new(&helper)
                .arg("generation-guard-stop")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    result
}

fn run_installer(installer: &str, guarded: bool) -> Result<(), (String, String)> {
    let mut cmd = std::process::Command::new(installer);
    cmd.env("REDKU_QYLOCK_USER_ONLY", "1")
        .env("REDKU_QYLOCK_MODE", "stage")
        .stdin(std::process::Stdio::null());
    if guarded {
        cmd.env("REDKU_QYLOCK_GENERATION_GUARDED", "1");
    }
    let out = cmd
        .output()
        .map_err(|err| (String::new(), err.to_string()))?;
    let combined =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    if out.status.success() {
        Ok(())
    } else {
        Err((combined, format!("exit status {}", out.status)))
    }
}

fn legacy_tape_hashes() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        (
            "Main.qml",
            "106fee628bb634e2b7ee87a4851532a42cbe635ae745d385fc5296e9098dc015",
        ),
        (
            "font/Outfit-Black.ttf",
            "f240e6128c31a75aa3f456ea1ff3b0fda382176681788ae3d244d08e3fa7d6cd",
        ),
        (
            "metadata.desktop",
            "37615671bab45ab45979cc9938c0bb8892f58760bd865a5286f58c342dacdf97",
        ),
        (
            "theme.conf",
            "002c24b024b3e0788052f178acd7c6cec25f08e2486b4bfb123c7c8b1b8a4475",
        ),
        (
            "preview.gif",
            "93237dfb00b51b9fcd0bc153e076a03a7315b490052f16756d9fd020057b1a02",
        ),
    ])
}

/// Whether the legacy Tape theme under `home` is byte-exactly the
/// shipped one (and the migrated product theme has not appeared):
/// only then is the one-time Store migration claimed.
fn legacy_tape_needs_migration_at(home: &Path, hashes: &HashMap<&str, &str>) -> bool {
    let theme_root = home.join(".local/share/qylock/themes");
    if crate::sys::exists(&theme_root.join("clockwork-tape").to_string_lossy()) {
        return false;
    }
    let root = theme_root.join("clockwork/tape");
    fn walk(
        dir: &Path,
        root: &Path,
        hashes: &HashMap<&str, &str>,
        count: &mut usize,
        valid: &mut bool,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            *valid = false;
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                *valid = false;
                return;
            };
            if meta.file_type().is_symlink() {
                *valid = false;
                return;
            }
            if meta.is_dir() {
                walk(&path, root, hashes, count, valid);
                if !*valid {
                    return;
                }
                continue;
            }
            if !meta.is_file() {
                *valid = false;
                return;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                *valid = false;
                return;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            let Some(want) = hashes.get(rel.as_str()) else {
                *valid = false;
                return;
            };
            let Ok(body) = std::fs::read(&path) else {
                *valid = false;
                return;
            };
            let got = format!("{:x}", Sha256::digest(&body));
            if got != *want {
                *valid = false;
                return;
            }
            *count += 1;
        }
    }
    let (mut count, mut valid) = (0usize, true);
    walk(&root, &root, hashes, &mut count, &mut valid);
    valid && count == hashes.len()
}

fn needs_lockscreen_installer(locker_present: bool, legacy_tape: bool) -> bool {
    !locker_present || legacy_tape
}

pub(crate) fn reconcile_lockscreen(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let locker_present = crate::sys::exists(&locker_path().to_string_lossy());
    let legacy_tape = legacy_tape_needs_migration_at(&home(), &legacy_tape_hashes());
    if !needs_lockscreen_installer(locker_present, legacy_tape) {
        return reconcile_lockscreen_drift(check_only);
    }
    let installer = lockscreen_installer();
    if installer.is_empty() {
        if legacy_tape {
            return super::warn_res(redku_i18n::t(
                "the legacy Tape lockscreen needs migration and no lockscreen bundle is available",
            ))
            .with_fix(redku_i18n::t(
                "redku update (ships the lockscreen bundle), then redku doctor",
            ));
        }
        return super::warn_res(redku_i18n::t(
            "the in-session lockscreen is missing and no bundle is available to install it; the lock button and lock-on-sleep do nothing",
        ))
        .with_fix(redku_i18n::t(
            "redku update (ships the lockscreen bundle), then redku doctor",
        ));
    }
    if check_only {
        if legacy_tape {
            return super::would_res(redku_i18n::t(
                "the legacy Tape lockscreen needs one-time Store migration",
            ))
            .with_fix(redku_i18n::t("redku doctor"));
        }
        return super::would_res(redku_i18n::t(
            "the in-session lockscreen is missing; the lock button and lock-on-sleep do nothing",
        ))
        .with_fix(redku_i18n::t("redku doctor"));
    }
    // A doctor run must not replace the lock client underneath a
    // live daemon: the two share the proof/unlock protocol. Stage
    // the whole generation for redku-shell.service to promote
    // before its next matching daemon start.
    if let Err((out, err)) = stage_lockscreen(&installer) {
        return super::fail_res(redku_i18n::tf(
            "lockscreen install failed: %v (%s)",
            &[&err, &first_line(&out).to_string()],
        ))
        .with_fix(redku_i18n::tf("run %s by hand to see why", &[&installer]));
    }
    if !crate::sys::exists(&staged_locker_path().to_string_lossy()) {
        return super::fail_res(redku_i18n::tf(
            "lockscreen installer ran but %s did not appear",
            &[&staged_locker_path().to_string_lossy().into_owned()],
        ));
    }
    if legacy_tape {
        return super::fixed_res(redku_i18n::t(
            "staged the legacy Tape migration for the next shell daemon start",
        ));
    }
    if locker_present {
        return super::ok_res(redku_i18n::t(
            "in-session lockscreen staged; custom legacy Tape retained",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "staged the in-session lockscreen for the next shell daemon start",
    ))
}

/// Converges an installed lock onto the shipped bundle. The user
/// half re-runs the installer without the greeter step; the
/// greeter half copies the skin as root, only when it is the
/// shipped default and only when sudo is available without a
/// prompt.
fn reconcile_lockscreen_drift(check_only: bool) -> super::RecResult {
    let bundle = lock_bundle();
    if bundle.is_empty() {
        return super::ok_res(redku_i18n::t("in-session lockscreen installed"));
    }
    let lock_stale = lockscreen_stale(&bundle);
    let greeter = greeter_stale(&bundle);
    let gscript_src = greeter_script_source();
    let gscript_stale = greeter_script_stale_at(&gscript_src, GREETER_COMPOSITOR_BIN);
    if !lock_stale && !greeter && !gscript_stale {
        return super::ok_res(redku_i18n::t("in-session lockscreen installed and current"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "the installed lockscreen predates the shipped one; lock fixes have not reached this box",
        ))
        .with_fix(redku_i18n::t("redku doctor"));
    }
    let mut did: Vec<String> = Vec::new();
    if lock_stale {
        let installer = lockscreen_installer();
        if installer.is_empty() {
            return super::warn_res(redku_i18n::t(
                "the installed lockscreen predates the shipped one and no installer is available",
            ))
            .with_fix(redku_i18n::t("redku update"));
        }
        if let Err((out, err)) = stage_lockscreen(&installer) {
            return super::fail_res(redku_i18n::tf(
                "lockscreen refresh failed: %v (%s)",
                &[&err, &first_line(&out).to_string()],
            ))
            .with_fix(redku_i18n::tf("run %s by hand to see why", &[&installer]));
        }
        did.push(redku_i18n::t("in-session lock (next daemon start)").to_string());
    }
    if greeter || gscript_stale {
        let sudo_ok = std::process::Command::new("sudo")
            .args(["-n", "true"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if !sudo_ok {
            return super::note_res(redku_i18n::t(
                "the SDDM greeter predates the shipped bundle; refreshing it needs sudo",
            ))
            .with_fix(redku_i18n::t("redku doctor (or the next redku update)"));
        }
        if greeter {
            if let Err(err) = refresh_greeter(&bundle) {
                return super::fail_res(redku_i18n::tf(
                    "could not refresh the SDDM greeter skin: %v",
                    &[&err],
                ))
                .with_fix(redku_i18n::tf("sudo %s", &[&lockscreen_installer()]));
            }
            did.push(redku_i18n::t("SDDM greeter").to_string());
        }
        if gscript_stale {
            if let Err(err) = refresh_greeter_script(&gscript_src) {
                return super::fail_res(redku_i18n::tf(
                    "could not refresh the SDDM greeter compositor: %v",
                    &[&err],
                ))
                .with_fix(redku_i18n::t("redku doctor"));
            }
            did.push(redku_i18n::t("greeter compositor").to_string());
        }
    }
    super::fixed_res(redku_i18n::tf(
        "refreshed the %s to the shipped lockscreen bundle",
        &[&did.join(" and ")],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn write_executable(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn lockscreen_source_prefers_the_checkout_on_a_source_box() {
        let repo = crate::sys::testenv::temp_dir("lockscreen-repo");
        let repo_tree = repo.join("ryoku/lockscreen");
        std::fs::create_dir_all(repo_tree.join("qylock")).unwrap();
        let payload = crate::sys::testenv::temp_dir("lockscreen-payload");
        std::fs::create_dir_all(payload.join("qylock")).unwrap();

        // Both present: the checkout wins, so a dev box never restages
        // the older packaged lock over its own tree.
        assert_eq!(
            pick_lockscreen_source(Some(&repo_tree), &payload),
            Some(repo_tree.clone())
        );
        // A checkout without a qylock bundle falls back to the payload.
        let empty_repo = crate::sys::testenv::temp_dir("lockscreen-empty-repo");
        assert_eq!(
            pick_lockscreen_source(Some(&empty_repo), &payload),
            Some(payload.clone())
        );
        assert_eq!(pick_lockscreen_source(None, &payload), Some(payload));
        let missing = crate::sys::testenv::temp_dir("lockscreen-missing");
        assert_eq!(pick_lockscreen_source(Some(&missing), &missing), None);
        assert_eq!(pick_lockscreen_source(None, &missing), None);
    }

    #[test]
    fn needs_lockscreen_installer_cases() {
        assert!(needs_lockscreen_installer(false, false));
        assert!(!needs_lockscreen_installer(true, false));
        assert!(needs_lockscreen_installer(true, true));
    }

    #[test]
    fn legacy_tape_migration_only_exact_shipped_theme() {
        let home = crate::sys::testenv::temp_dir("legacy-tape-home");
        let root = home.join(".local/share/qylock/themes/clockwork/tape");
        std::fs::create_dir_all(root.join("font")).unwrap();
        let files: [(&str, &[u8]); 5] = [
            ("Main.qml", b"main"),
            ("font/Outfit-Black.ttf", b"font"),
            ("metadata.desktop", b"metadata"),
            ("theme.conf", b"theme"),
            ("preview.gif", b"preview"),
        ];
        let mut hashes: HashMap<&str, &str> = HashMap::new();
        let owned: Vec<(String, String)> = files
            .iter()
            .map(|(rel, body)| {
                std::fs::write(root.join(rel), body).unwrap();
                (rel.to_string(), format!("{:x}", Sha256::digest(body)))
            })
            .collect();
        for (rel, hash) in &owned {
            hashes.insert(rel.as_str(), hash.as_str());
        }

        assert!(legacy_tape_needs_migration_at(&home, &hashes));

        std::fs::write(root.join("Main.qml"), b"custom").unwrap();
        assert!(!legacy_tape_needs_migration_at(&home, &hashes));

        std::fs::write(root.join("Main.qml"), b"main").unwrap();
        std::fs::create_dir_all(home.join(".local/share/qylock/themes/clockwork-tape")).unwrap();
        assert!(!legacy_tape_needs_migration_at(&home, &hashes));
    }

    #[test]
    fn greeter_script_stale_cases() {
        let dir = crate::sys::testenv::temp_dir("greeter-script");
        let src = dir.join("src");
        write_executable(&src, "#!/bin/sh\n--renderer=pixman\n");
        let installed = dir.join("installed");

        assert!(!greeter_script_stale_at("", &installed.to_string_lossy()));
        assert!(greeter_script_stale_at(
            &src.to_string_lossy(),
            &installed.to_string_lossy()
        ));

        std::fs::write(&installed, "#!/bin/sh\nold\n").unwrap();
        assert!(greeter_script_stale_at(
            &src.to_string_lossy(),
            &installed.to_string_lossy()
        ));

        std::fs::write(&installed, "#!/bin/sh\n--renderer=pixman\n").unwrap();
        assert!(!greeter_script_stale_at(
            &src.to_string_lossy(),
            &installed.to_string_lossy()
        ));
    }

    #[test]
    fn stage_lockscreen_holds_generation_guard() {
        let _lock = crate::sys::testenv::env_lock();
        let root = crate::sys::testenv::temp_dir("stage-lockscreen");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let log_path = root.join("events");
        write_executable(
            &bin.join("redku-power-cutover"),
            "#!/bin/sh\nprintf 'guard %s\\n' \"$1\" >>\"$EVENTS\"\n",
        );
        let installer_path = root.join("install-qylock");
        write_executable(
            &installer_path,
            "#!/bin/sh\nprintf 'install guarded=%s mode=%s user=%s\\n' \
             \"${REDKU_QYLOCK_GENERATION_GUARDED:-}\" \
             \"${REDKU_QYLOCK_MODE:-}\" \"${REDKU_QYLOCK_USER_ONLY:-}\" >>\"$EVENTS\"\n",
        );
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("PATH", &format!("{}:{old_path}", bin.to_string_lossy())),
            ("XDG_RUNTIME_DIR", &root.to_string_lossy()),
            ("EVENTS", &log_path.to_string_lossy()),
        ]);

        stage_lockscreen(&installer_path.to_string_lossy()).expect("stage lockscreen");

        let got = std::fs::read_to_string(&log_path).unwrap();
        let want = "guard generation-guard-start\n\
                    install guarded=1 mode=stage user=1\n\
                    guard generation-guard-stop\n";
        assert_eq!(got.replace("\r\n", "\n"), want);
    }
}
