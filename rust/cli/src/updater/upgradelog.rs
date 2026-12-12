//! Package transactions and the per-update raw log, mirroring
//! `ryoku/cli/internal/updater/upgradelog.go`. A transaction streams its
//! output untouched to stdout (inside an update the console has pointed
//! stdout at the raw log); the scan in between only collects what a
//! failed transaction needs to heal or explain itself.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::unix::io::FromRawFd as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::sys;
use crate::updater::update_init_system;

/// verboseLog forces raw output instead of the curated console; set from
/// `redku update --verbose` / `-v`.
static VERBOSE_LOG: AtomicBool = AtomicBool::new(false);

#[allow(dead_code)] // set by the update slice's flag parsing
pub(crate) fn set_verbose_log(value: bool) {
    VERBOSE_LOG.store(value, Ordering::SeqCst);
}

pub(crate) fn verbose_log() -> bool {
    VERBOSE_LOG.load(Ordering::SeqCst)
}

/// A failed package transaction in pacman's words: the `error:` lines say
/// what kind of failure it was, the detail lines which packages it is
/// about. `Display` carries both so every surface names the culprit.
#[derive(Debug, Clone)]
pub struct TransactionError {
    pub reasons: Vec<String>,
    pub details: Vec<String>,
    pub err: String,
}

impl std::fmt::Display for TransactionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut all = self.reasons.clone();
        all.extend(self.details.iter().cloned());
        write!(f, "{}: {}", dedupe(&all).join("; "), self.err)
    }
}

/// A transaction failure: pacman's own words when it printed any, else
/// the bare process error.
#[derive(Debug, Clone)]
pub enum UpgradeError {
    Plain(String),
    Transaction(Box<TransactionError>),
}

impl std::fmt::Display for UpgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpgradeError::Plain(message) => write!(f, "{message}"),
            UpgradeError::Transaction(err) => write!(f, "{err}"),
        }
    }
}

impl UpgradeError {
    /// The `error:` reason lines, when pacman's words were collected (the
    /// database-signature healing reads these alone).
    pub fn reasons(&self) -> &[String] {
        match self {
            UpgradeError::Transaction(err) => &err.reasons,
            UpgradeError::Plain(_) => &[],
        }
    }
}

/// Test seam mirroring Go's stubbable `sleepInhibitOK` var: the probe
/// shells out to a session inhibitor, which blocks indefinitely where no
/// logind session answers — tests pin the answer instead.
#[cfg(test)]
static SLEEP_INHIBIT_OVERRIDE: Mutex<Option<bool>> = Mutex::new(None);

#[cfg(test)]
fn sleep_inhibit_override() -> Option<bool> {
    *SLEEP_INHIBIT_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(not(test))]
fn sleep_inhibit_override() -> Option<bool> {
    None
}

fn sleep_inhibit_ok() -> bool {
    if let Some(value) = sleep_inhibit_override() {
        return value;
    }
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        let probe = |cmd: &str, args: &[&str]| {
            Command::new(cmd)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        };
        if update_init_system() == "runit" {
            if !sys::has("redku-host") {
                return false;
            }
            return probe(
                "redku-host",
                &[
                    "inhibit",
                    "--what=sleep:idle",
                    "--who=redku update",
                    "--why=probe",
                    "--mode=block",
                    "true",
                ],
            );
        }
        if !sys::has("systemd-inhibit") {
            return false;
        }
        probe(
            "systemd-inhibit",
            &[
                "--what=sleep:idle",
                "--who=redku update",
                "--why=probe",
                "--mode=block",
                "true",
            ],
        )
    })
}

/// Wraps argv in a logind sleep+idle block, so a suspend mid-upgrade
/// cannot interrupt a package transaction; argv runs bare when the
/// session may not take the block, or with the host-seam inhibitor on
/// runit. `inhibited_with` splits the decision out for tests.
pub(crate) fn inhibited(why: &str, argv: &[String]) -> Vec<String> {
    inhibited_with(why, argv, sleep_inhibit_ok(), &update_init_system())
}

pub(crate) fn inhibited_with(
    why: &str,
    argv: &[String],
    inhibitor_ok: bool,
    init: &str,
) -> Vec<String> {
    if !inhibitor_ok {
        return argv.to_vec();
    }
    let mut prefix: Vec<String> = if init == "runit" {
        vec!["redku-host".to_string(), "inhibit".to_string()]
    } else {
        vec!["systemd-inhibit".to_string()]
    };
    prefix.push("--what=sleep:idle".to_string());
    prefix.push("--who=redku update".to_string());
    prefix.push(format!("--why={why}"));
    prefix.push("--mode=block".to_string());
    prefix.extend(argv.iter().cloned());
    prefix
}

/// Runs a package transaction sleep-inhibited, streaming its output, and
/// returns the "exists in filesystem" conflict paths pacman reported.
pub fn run_upgrade_collecting(
    why: &str,
    argv: &[String],
) -> (Vec<String>, Result<(), UpgradeError>) {
    let full = inhibited(why, argv);
    // One pipe for stdout+stderr, as Go wires it: ordering preserved.
    let mut fds = [0; 2];
    // SAFETY: pipe fills fds on success.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        let rest: Vec<&str> = full[1..].iter().map(String::as_str).collect();
        let result = sys::run(&full[0], &rest);
        return (Vec::new(), result.map_err(UpgradeError::Plain));
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    let mut cmd = Command::new(&full[0]);
    cmd.args(&full[1..]);
    // SAFETY: dup'd write ends are owned by the child configuration;
    // the originals are closed in the parent below either way.
    let stdout_file = unsafe { File::from_raw_fd(libc::dup(write_fd)) };
    let stderr_file = unsafe { File::from_raw_fd(libc::dup(write_fd)) };
    unsafe { libc::close(write_fd) };
    cmd.stdin(Stdio::inherit())
        .stdout(stdout_file)
        .stderr(stderr_file);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            unsafe { libc::close(read_fd) };
            return (Vec::new(), Err(UpgradeError::Plain(err.to_string())));
        }
    };
    // The parent's copies of the write ends live in `cmd`; dropping it
    // closes them, so the reader sees EOF when the child exits (Go's
    // exec closes its pipe copies right after Start).
    drop(cmd);
    let mut reader = unsafe { File::from_raw_fd(read_fd) };
    let mut conflicts: Vec<String> = Vec::new();
    let mut reasons: Vec<String> = Vec::new();
    let mut details: Vec<String> = Vec::new();
    read_tokens(&mut reader, &mut |line: String| {
        if let Some(path) = conflict_path(&line) {
            conflicts.push(path);
        }
        let msg = pacman_error(&line);
        if !msg.is_empty() {
            reasons.push(msg);
        }
        let detail = pacman_detail(&line);
        if !detail.is_empty() {
            details.push(detail);
        }
        println!("{line}");
    });
    let wait_err = match child.wait() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(sys::exit_status_string(&status)),
        Err(err) => Some(err.to_string()),
    };
    // pacman exits 1 for every failure, so the bare wait error tells a
    // user nothing: the reason lives in the `error:` lines it printed.
    if let Some(err) = wait_err {
        if !reasons.is_empty() || !details.is_empty() {
            return (
                conflicts,
                Err(UpgradeError::Transaction(Box::new(TransactionError {
                    reasons: dedupe(&reasons),
                    details: dedupe(&details),
                    err,
                }))),
            );
        }
        return (conflicts, Err(UpgradeError::Plain(err)));
    }
    (conflicts, Ok(()))
}

/// Reads `reader` to EOF, handing each `\r`- or `\n`-terminated token to
/// `on_token` (Go's scanLinesCR: a `\r` ends a line too, so each redraw
/// of a progress bar arrives as its own token). Mirrors the scanner's
/// 1 MiB token cap: longer unterminated runs stop the scan.
fn read_tokens(reader: &mut impl io::Read, on_token: &mut dyn FnMut(String)) {
    const MAX_TOKEN: usize = 1 << 20;
    let mut buf = [0u8; 8192];
    let mut partial: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                partial.extend_from_slice(&buf[..n]);
                while let Some(i) = partial.iter().position(|b| *b == b'\r' || *b == b'\n') {
                    let token: Vec<u8> = partial.drain(..=i).collect();
                    on_token(String::from_utf8_lossy(&token[..token.len() - 1]).into_owned());
                }
                if partial.len() > MAX_TOKEN {
                    // scanLinesCR's buffer cap: the scanner stops here.
                    return;
                }
            }
            Err(_) => break,
        }
    }
    if !partial.is_empty() {
        on_token(String::from_utf8_lossy(&partial).into_owned());
    }
}

/// Runs a transaction whose conflicts nobody heals (the system lane, the
/// AUR, Flatpak). With -v it keeps the terminal, so pacman draws its own
/// progress bars.
pub fn run_inhibited(why: &str, argv: &[String]) -> Result<(), UpgradeError> {
    if verbose_log() {
        let full = inhibited(why, argv);
        let rest: Vec<&str> = full[1..].iter().map(String::as_str).collect();
        return sys::run(&full[0], &rest).map_err(UpgradeError::Plain);
    }
    run_upgrade_collecting(why, argv).1
}

/// Pulls the message out of a pacman `error:` line. Empty for any other
/// line. Pure.
pub(crate) fn pacman_error(line: &str) -> String {
    let trimmed = line.strip_suffix('\r').unwrap_or(line).trim();
    for prefix in ["error:", "erreur :"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.trim().to_string();
        }
    }
    String::new()
}

/// Pulls the culprit out of the "::" line pacman prints when it refuses a
/// transaction. Pure.
pub(crate) fn pacman_detail(line: &str) -> String {
    let Some(rest) = line.trim().strip_prefix(":: ") else {
        return String::new();
    };
    const CONFLICT: &str = " are in conflict";
    if let Some(i) = rest.find(CONFLICT) {
        return rest[..i + CONFLICT.len()].to_string();
    }
    for marker in ["unable to satisfy dependency ", " breaks dependency "] {
        if rest.contains(marker) {
            return rest.trim().to_string();
        }
    }
    String::new()
}

/// Keeps first occurrences, so a transaction that repeats one error per
/// package reports it once. Pure.
pub(crate) fn dedupe(items: &[String]) -> Vec<String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if seen.insert(item.as_str()) {
            out.push(item.clone());
        }
    }
    out
}

/// Pulls the path from a pacman file-conflict line. Empty for any other
/// line. Pure.
pub(crate) fn conflict_path(line: &str) -> Option<String> {
    const MARKER: &str = " exists in filesystem";
    let i = line.find(MARKER)?;
    let head = line[..i].trim();
    let c = head.rfind(": ")?;
    let path = head[c + 2..].trim();
    if path.starts_with('/') {
        Some(path.to_string())
    } else {
        None
    }
}

static UPDATE_LOG_FILE: Mutex<Option<File>> = Mutex::new(None);

/// Where the per-update raw log lives.
pub fn update_log_path() -> String {
    PathBuf::from(sys::state_dir())
        .join("update-log.txt")
        .to_string_lossy()
        .into_owned()
}

/// Opens the per-update raw log. The process that starts the update
/// truncates; the stage2 hand-off appends. Returns the path, or "" when
/// it cannot be created (logging is best-effort).
pub fn start_update_log(append_mode: bool) -> String {
    let path = update_log_path();
    let path_obj = std::path::Path::new(&path);
    if let Some(parent) = path_obj.parent() {
        if sys::make_dir_all_0755(parent).is_err() {
            return String::new();
        }
    }
    stop_update_log();
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true)
        .write(true)
        .create(true)
        .append(true)
        .mode(0o644);
    if !append_mode {
        opts.truncate(true);
    }
    match opts.open(&path) {
        Ok(file) => {
            *UPDATE_LOG_FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
            path
        }
        Err(_) => String::new(),
    }
}

/// Whether the raw log is currently open.
pub(crate) fn update_log_is_open() -> bool {
    UPDATE_LOG_FILE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some()
}

/// A second handle on the open raw log for the capture tail (append mode
/// makes the shared offset irrelevant, as in Go's shared *os.File).
pub(crate) fn reopen_update_log() -> Option<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o644)
        .open(update_log_path())
        .ok()
}

pub fn stop_update_log() {
    let mut guard = UPDATE_LOG_FILE.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

/// Mirrors a narrative line into the raw log, marked so the console's tail
/// knows it is ours.
pub fn log_narrative(line: &str) {
    let mut guard = UPDATE_LOG_FILE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(file) = guard.as_mut() {
        let _ = writeln!(file, "▸ {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::env_lock;

    struct SleepOverride(Option<bool>);

    impl SleepOverride {
        fn disable() -> SleepOverride {
            let mut slot = SLEEP_INHIBIT_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let previous = *slot;
            *slot = Some(false);
            SleepOverride(previous)
        }
    }

    impl Drop for SleepOverride {
        fn drop(&mut self) {
            let mut slot = SLEEP_INHIBIT_OVERRIDE
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = self.0;
        }
    }

    #[test]
    fn conflict_path_cases() {
        let cases = [
            (
                "noto-fonts: /usr/share/fontconfig/conf.avail/46-noto-sans.conf exists in filesystem",
                "/usr/share/fontconfig/conf.avail/46-noto-sans.conf",
            ),
            (
                "redku-desktop: /usr/lib/systemd/system/redku-network-kill-guard.service exists in filesystem",
                "/usr/lib/systemd/system/redku-network-kill-guard.service",
            ),
            ("foo: /a/b exists in filesystem (owned by bar)", "/a/b"),
            (" downloading...", ""),
            ("error: failed to commit transaction (conflicting files)", ""),
            (":: Proceed with installation? [Y/n]", ""),
        ];
        for (line, want) in cases {
            assert_eq!(
                conflict_path(line).unwrap_or_default(),
                want,
                "conflictPath({line:?})"
            );
        }
    }

    #[test]
    fn transaction_collects_conflicts_and_reasons() {
        // env is process-global and sibling tests rewrite PATH; hold the
        // lock so a bash spawn never races an emptied PATH.
        let _lock = env_lock();
        let _override = SleepOverride::disable();
        let script = "printf '%s\\n' '(1/2) upgrading redku' 'redku-desktop: /usr/share/plymouth/themes/redku/bullet.png exists in filesystem' 'error: failed to commit transaction (conflicting files)' 'error: failed to commit transaction (conflicting files)'; exit 1";
        let argv: Vec<String> = ["bash", "-c", script]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (conflicts, err) = run_upgrade_collecting("test", &argv);
        assert_eq!(
            conflicts,
            ["/usr/share/plymouth/themes/redku/bullet.png".to_string()]
        );
        let err = err.expect_err("script exits 1");
        assert_eq!(
            err.to_string()
                .matches("failed to commit transaction")
                .count(),
            1,
            "error = {err}, want pacman's reason exactly once"
        );
    }

    #[test]
    fn transaction_error_names_the_conflict() {
        let _lock = env_lock();
        let _override = SleepOverride::disable();
        let script = "printf '%s\\n' ':: limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict. Remove limine-entry-tool? [y/N] error: unresolvable package conflicts detected' 'error: failed to prepare transaction (conflicting dependencies)' '' ':: limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict' \":: unable to satisfy dependency 'python-databases' required by redku-hub\"; exit 1";
        let argv: Vec<String> = ["bash", "-c", script]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let err = run_upgrade_collecting("test", &argv).1.unwrap_err();
        assert_eq!(
            err.to_string(),
            "failed to prepare transaction (conflicting dependencies); limine-mkinitcpio-hook-1.37.1-1 and limine-entry-tool-1.40.0-1 are in conflict; unable to satisfy dependency 'python-databases' required by redku-hub: exit status 1"
        );
    }

    #[test]
    fn void_inhibitor_uses_host_seam() {
        let argv: Vec<String> = ["xbps-install", "-Syu"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let got = inhibited_with("package update", &argv, true, "runit").join(" ");
        let want = "redku-host inhibit --what=sleep:idle --who=redku update --why=package update --mode=block xbps-install -Syu";
        assert_eq!(got, want);
        assert!(!got.contains("systemd"));

        let got = inhibited_with("package update", &argv, true, "systemd").join(" ");
        assert_eq!(
            got,
            "systemd-inhibit --what=sleep:idle --who=redku update --why=package update --mode=block xbps-install -Syu"
        );
        assert_eq!(inhibited_with("why", &argv, false, "runit"), argv);
    }
}
