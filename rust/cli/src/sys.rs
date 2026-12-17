//! Low-level process, filesystem and terminal primitives for the `redku`
//! CLI, mirroring `ryoku/cli/internal/sys` function for function: process
//! exec and probing, XDG paths, the release marker, the checkout resolver,
//! btrfs facts and mounts, atomic file writes, the user_edits overlay
//! listing, and terminal styling.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// A process exit status as Go's `*ExitError.Error()` spells it
/// ("exit status 1", "signal: killed").
pub(crate) fn exit_status_string(status: &std::process::ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt as _;
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => {
            let name = match status.signal() {
                Some(1) => "hangup",
                Some(2) => "interrupt",
                Some(3) => "quit",
                Some(6) => "aborted",
                Some(9) => "killed",
                Some(11) => "segmentation fault",
                Some(13) => "broken pipe",
                Some(15) => "terminated",
                Some(n) => {
                    return format!("signal: {n}");
                }
                None => return "exit status -1".to_string(),
            };
            format!("signal: {name}")
        }
    }
}

/// Runs `name` with `args` wired to the parent's stdio, so pacman, git and
/// friends stream straight to the terminal. Mirrors `sys.Run`.
pub fn run(name: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(name)
        .args(args)
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {code}"),
            None => "terminated by signal".to_string(),
        })
    }
}

/// Runs `name` with `args` discarding all stdio, mirroring Go's
/// `exec.Command(...).Run()` with nil streams.
pub(crate) fn run_quiet(name: &str, args: &[&str]) -> Result<(), String> {
    let status = std::process::Command::new(name)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(exit_status_string(&status))
    }
}

/// Runs `name` with `args` and returns its stdout. Mirrors `sys.RunOut`.
pub fn run_out(name: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(name)
        .args(args)
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "exit status {}",
            output.status.code().unwrap_or(-1)
        ))
    }
}

/// The current UTC civil date/time parts (year, month, day, hour, minute,
/// second) from the system clock.
fn civil_now_parts() -> (i64, i64, i64, i64, i64, i64) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    // Civil-from-days (Hinnant): shift epoch to 0000-03-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day, tod / 3600, (tod % 3600) / 60, tod % 60)
}

/// The current UTC time as RFC 3339 (`2006-01-02T15:04:05Z`), mirroring
/// Go's `time.Now().UTC().Format(time.RFC3339)`.
pub fn now_rfc3339_utc() -> String {
    let (year, month, day, hour, minute, second) = civil_now_parts();
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// The current UTC time as `20060102-150405`, mirroring Go's
/// `time.Now().UTC().Format("20060102-150405")`.
pub fn now_compact_utc() -> String {
    let (year, month, day, hour, minute, second) = civil_now_parts();
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Days since 1970-01-01 for a civil date (Hinnant's days_from_civil).
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year.rem_euclid(400);
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The installed `redku-desktop` package version, or "".
pub fn installed_version() -> String {
    match run_out("pacman", &["-Q", "redku-desktop"]) {
        Ok(out) => parse_installed_version(&out),
        Err(_) => String::new(),
    }
}

/// The user's home directory, from `$HOME`.
pub fn home() -> String {
    std::env::var_os("HOME")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `env_var`'s value, or `home()/fallback` when it is unset. Mirrors
/// `sys.Xdg`.
pub fn xdg(env_var: &str, fallback: &str) -> String {
    if let Ok(value) = std::env::var(env_var) {
        if !value.is_empty() {
            return value;
        }
    }
    PathBuf::from(home())
        .join(fallback)
        .to_string_lossy()
        .into_owned()
}

/// The CLI's state root, `$XDG_STATE_HOME/redku` (default
/// `~/.local/state/redku`).
pub fn state_dir() -> String {
    PathBuf::from(xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku")
        .to_string_lossy()
        .into_owned()
}

/// Where the dev deploy records the live-mirror checkout root.
fn repo_path_file() -> PathBuf {
    PathBuf::from(state_dir()).join("repo")
}

/// The Redku checkout root to track, or `None` when there is none (a
/// packaged install). `REDKU_REPO` wins, else the path the last deploy
/// recorded. Anything that is not a git work tree is ignored. Mirrors
/// `sys.ResolveRepo`.
pub fn resolve_repo() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(repo) = std::env::var("REDKU_REPO") {
        candidates.push(repo.trim().to_string());
    }
    let recorded = std::fs::read_to_string(repo_path_file())
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    candidates.push(recorded);
    for candidate in candidates {
        if candidate.is_empty() {
            continue;
        }
        if run_out("git", &["-C", &candidate, "rev-parse", "--git-dir"]).is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// `/etc/redku-release`: the named state a box runs, shipped by
/// `redku-desktop`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release marker.
    pub release: String,
    /// The line's name.
    pub name: String,
}

const RELEASE_FILE: &str = "/etc/redku-release";

/// Parses the release marker file; every field is "" when the file is absent
/// (a box installed before releases were named). Mirrors `sys.ReadRelease`.
pub fn read_release() -> Release {
    let Ok(content) = std::fs::read_to_string(RELEASE_FILE) else {
        return Release::default();
    };
    parse_release(&content)
}

/// The `KEY="value"` line parser behind [`read_release`], split out so a
/// test can feed it a fixture without touching `/etc`.
fn parse_release(content: &str) -> Release {
    let mut release = Release::default();
    for line in content.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "RELEASE" => release.release = value.to_string(),
            "NAME" => release.name = value.to_string(),
            _ => {}
        }
    }
    release
}

/// Whether stdout is a real terminal, via the same TCGETS probe the Go
/// source uses (not fooled by `/dev/null`). `IsTerminal` is `isatty(3)`.
pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

// Colour is Redku vermilion (#F25623), emitted only on a real terminal and
// never under NO_COLOR, so piped/redirected output stays plain text. Go
// computes this once at package init; `OnceLock` mirrors that.

static USE_COLOR: OnceLock<bool> = OnceLock::new();

fn use_color() -> bool {
    *USE_COLOR.get_or_init(color_wanted)
}

fn color_wanted() -> bool {
    if std::env::var("NO_COLOR")
        .map(|value| !value.is_empty())
        .unwrap_or(false)
    {
        return false;
    }
    stdout_is_char_device()
}

/// Whether stdout is a character device, mirroring Go's
/// `os.Stdout.Stat().Mode() & os.ModeCharDevice` (not the stricter TCGETS
/// probe, so `/dev/null` still reads as a char device, exactly as Go).
fn stdout_is_char_device() -> bool {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::FileTypeExt;
    // SAFETY: fd 1 is stdout, owned by this process for its whole life.
    // Wrapping it to read metadata and then `forget`ting the wrapper never
    // closes the real fd.
    let file = unsafe { std::fs::File::from_raw_fd(1) };
    let is_char = file
        .metadata()
        .map(|metadata| metadata.file_type().is_char_device())
        .unwrap_or(false);
    std::mem::forget(file);
    is_char
}

fn paint(code: &str, value: &str) -> String {
    if !use_color() || value.is_empty() {
        return value.to_string();
    }
    format!("\x1b[{code}m{value}\x1b[0m")
}

/// Wraps `value` in the brand colour when stdout is a colour-worthy
/// terminal. Mirrors `sys.Brand`.
pub fn brand(value: &str) -> String {
    paint("38;2;242;86;35", value)
}

/// Runs `name` with `args`, capturing stdout, killing it after `secs`
/// and reporting (stdout, code, err) the way Go's ctx-bounded
/// `cmd.Output()` surfaces them: code 0 on success, the exit code on
/// failure with err set, -1 when the process could not run.
pub(crate) fn run_out_timeout(
    name: &str,
    args: &[&str],
    secs: u64,
) -> (String, i32, Option<String>) {
    run_out_timeout_env(name, args, secs, &[])
}

/// `run_out_timeout` with extra environment variables for the child.
///
/// The child runs in its own session/process group and timeouts kill
/// the whole group: helpers like checkupdates (bash → fakeroot →
/// pacman) otherwise leak grandchildren that keep the stdout pipe
/// open, pinning the reader thread and delaying the return until
/// the full deadline even after the direct child has exited.
pub(crate) fn run_out_timeout_env(
    name: &str,
    args: &[&str],
    secs: u64,
    envs: &[(&str, &str)],
) -> (String, i32, Option<String>) {
    use std::io::Read as _;
    use std::os::unix::process::CommandExt as _;
    let mut cmd = std::process::Command::new(name);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    // SAFETY: setsid is async-signal-safe and only affects the child.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return (String::new(), -1, Some(err.to_string())),
    };
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let mut out: Vec<u8> = Vec::new();
    let mut timed_out = false;
    let mut exited: Option<std::process::ExitStatus> = None;
    let mut exit_at: Option<std::time::Instant> = None;
    'collect: loop {
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if exited.is_none() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            exited = Some(status);
                            exit_at = Some(std::time::Instant::now());
                        }
                        Ok(None) => {
                            if std::time::Instant::now() >= deadline {
                                timed_out = true;
                                break 'collect;
                            }
                        }
                        Err(_) => break 'collect,
                    }
                } else if exit_at
                    .map(|t| t.elapsed() > std::time::Duration::from_secs(1))
                    .unwrap_or(false)
                {
                    // Direct child done; a grandchild is holding the
                    // pipe open. Stop collecting and reap the group.
                    break 'collect;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break 'collect,
        }
    }
    let text = String::from_utf8_lossy(&out).into_owned();
    if timed_out {
        kill_child_group(&child);
        let _ = child.wait();
        return (text, -1, Some(format!("timed out after {secs}s")));
    }
    if exited.is_some() {
        // Child exited but collection broke via the post-exit grace:
        // grandchildren may still hold the pipe — reap the group.
        kill_child_group(&child);
    } else {
        // Pipe reached EOF before we polled the exit: give the child
        // until the deadline to actually exit, then kill the group.
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exited = Some(status);
                    break;
                }
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        kill_child_group(&child);
                        let _ = child.wait();
                        return (text, -1, Some(format!("timed out after {secs}s")));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(err) => return (text, -1, Some(err.to_string())),
            }
        }
    }
    let status = match exited {
        Some(status) => Ok(status),
        None => child.wait(),
    };
    match status {
        Ok(status) if status.success() => (text, 0, None),
        Ok(status) => {
            let err = exit_status_string(&status);
            (text, status.code().unwrap_or(-1), Some(err))
        }
        Err(err) => (text, -1, Some(err.to_string())),
    }
}

fn kill_child_group(child: &std::process::Child) {
    // The child was setsid'd, so its pid is the process-group id.
    // Kill the group (grandchildren included); ignore races where
    // the group is already gone.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
}

/// `Sudo` runs `args` under sudo with the same stdio as [`run`], mirroring
/// Go's `sys.Sudo`.
pub fn sudo(args: &[&str]) -> Result<(), String> {
    run("sudo", args)
}

/// Whether `name` resolves on `$PATH`, mirroring Go's `sys.Has`
/// (`exec.LookPath`).
pub fn has(name: &str) -> bool {
    look_path(name).is_some()
}

/// Resolves `name` on `$PATH` to its full path, mirroring Go's
/// `exec.LookPath`.
pub(crate) fn look_path(name: &str) -> Option<String> {
    fn executable(path: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    if name.contains('/') {
        let path = std::path::Path::new(name);
        return executable(path).then(|| name.to_string());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let dir = if dir.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            dir.as_path()
        };
        let candidate = dir.join(name);
        if executable(&candidate) {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Whether `p` exists (following links), mirroring Go's `sys.Exists`.
pub fn exists(p: &str) -> bool {
    std::fs::metadata(p).is_ok()
}

/// Whether something occupies `p` — a file, a directory, or a symlink,
/// including a dangling one. Unlike [`exists`] it does not follow the link,
/// mirroring Go's `sys.PathPresent` (`os.Lstat`).
pub fn path_present(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Whether a pacman package is installed, mirroring Go's `sys.PkgInstalled`.
pub fn pkg_installed(name: &str) -> bool {
    std::process::Command::new("pacman")
        .args(["-Q", name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether a systemd unit is enabled (or static/alias), mirroring Go's
/// `sys.UnitEnabled`.
pub fn unit_enabled(unit: &str) -> bool {
    std::process::Command::new("systemctl")
        .args(["is-enabled", "--quiet", unit])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Counts the non-blank lines in `s`, mirroring Go's `sys.CountNonEmpty`.
pub fn count_non_empty(s: &str) -> usize {
    s.lines().filter(|line| !line.trim().is_empty()).count()
}

/// The probe behind [`installed_version`], split out so a test can feed it
/// fixed shapes without a pacman DB. Mirrors Go's field split.
fn parse_installed_version(out: &str) -> String {
    let fields: Vec<&str> = out.split_whitespace().collect();
    if fields.len() == 2 {
        fields[1].to_string()
    } else {
        String::new()
    }
}

/// `$XDG_CONFIG_HOME` (default `~/.config`), mirroring Go's `sys.ConfigHome`.
pub fn config_home() -> String {
    xdg("XDG_CONFIG_HOME", ".config")
}

/// The user's Pictures folder: `$XDG_PICTURES_DIR` when the session exports
/// it, else the `XDG_PICTURES_DIR` line of `user-dirs.dirs`, else
/// `~/Pictures`. Mirrors Go's `sys.PicturesDir`.
pub fn pictures_dir() -> String {
    if let Ok(value) = std::env::var("XDG_PICTURES_DIR") {
        if let Some(d) = normalize_pictures_dir(&value) {
            return d;
        }
    }
    let dirs_file = PathBuf::from(config_home()).join("user-dirs.dirs");
    if let Some(d) = user_dirs_pictures(&dirs_file) {
        return d;
    }
    PathBuf::from(home())
        .join("Pictures")
        .to_string_lossy()
        .into_owned()
}

fn normalize_pictures_dir(value: &str) -> Option<String> {
    let mut v = value.trim().trim_matches(['"', '\'']).to_string();
    if v == "$HOME" {
        v = home();
    } else if let Some(rest) = v.strip_prefix("$HOME/") {
        v = PathBuf::from(home())
            .join(rest)
            .to_string_lossy()
            .into_owned();
    }
    if !std::path::Path::new(&v).is_absolute() {
        return None;
    }
    let cleaned = path_clean(&v);
    if cleaned == path_clean(&home()) {
        return None;
    }
    Some(cleaned)
}

fn user_dirs_pictures(path: &std::path::Path) -> Option<String> {
    let body = std::fs::read_to_string(path).ok()?;
    const KEY: &str = "XDG_PICTURES_DIR=";
    for line in body.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix(KEY) {
            if let Some(d) = normalize_pictures_dir(value) {
                return Some(d);
            }
        }
    }
    None
}

/// `filepath.Base`: the last path element (`"/"` → `"/"`, `""` → `"."`).
pub(crate) fn path_base(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.starts_with('/') { "/" } else { "." };
    }
    match trimmed.rfind('/') {
        Some(i) => &trimmed[i + 1..],
        None => trimmed,
    }
}

/// Lexical `filepath.Clean`: collapses `.`/`..`/duplicate separators.
pub(crate) fn path_clean(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            _ => parts.push(part),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

fn statfs(path: &str) -> Option<libc::statfs> {
    let c_path = std::ffi::CString::new(path).ok()?;
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: statfs writes through the pointer; st is a valid statfs_t slot.
    let rc = unsafe { libc::statfs(c_path.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: rc == 0 means statfs filled the struct.
    Some(unsafe { st.assume_init() })
}

/// Whether `path` lives on a btrfs filesystem, mirroring Go's `sys.IsBtrfs`.
pub fn is_btrfs(path: &str) -> bool {
    // BTRFS_SUPER_MAGIC.
    statfs(path).is_some_and(|st| st.f_type == 0x9123_683E)
}

/// The space available to a non-root writer under `path`, and whether the
/// filesystem could be read at all, mirroring Go's `sys.FreeBytes`.
pub fn free_bytes(path: &str) -> (u64, bool) {
    match statfs(path) {
        Some(st) => (st.f_bavail.wrapping_mul(st.f_bsize as u64), true),
        None => (0, false),
    }
}

/// Whether `path` is the root of a btrfs subvolume (inode 256), mirroring
/// Go's `sys.IsBtrfsSubvolumeRoot`.
pub fn is_btrfs_subvolume_root(path: &str) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path) else {
        return false;
    };
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: stat writes through the pointer; st is a valid stat_t slot.
    let rc = unsafe { libc::stat(c_path.as_ptr(), st.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: rc == 0 means stat filled the struct.
    unsafe { st.assume_init().st_ino == 256 }
}

/// The package's base config tree materialize lays into `~/.config`:
/// `$REDKU_CONFIG_BASE` on a dev checkout, else the packaged
/// `/usr/share/redku/config`. Mirrors Go's `sys.BaseConfigDir`.
pub fn base_config_dir() -> String {
    match std::env::var("REDKU_CONFIG_BASE") {
        Ok(v) if !v.is_empty() => v,
        _ => "/usr/share/redku/config".to_string(),
    }
}

/// The user's override tree, `~/.config/redku/user_edits`, mirroring
/// `~/.config`. Mirrors Go's `sys.UserEditsDir`.
pub fn user_edits_dir() -> String {
    PathBuf::from(config_home())
        .join("redku")
        .join("user_edits")
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn make_dir_all_0755(dir: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o755);
    builder.create(dir).map_err(|e| e.to_string())
}

/// Copies `src` to `dst` preserving `src`'s permission bits, via a temp
/// file and atomic rename, mirroring Go's `sys.CopyFile`.
pub fn copy_file(src: &str, dst: &str) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
    let mut input = std::fs::File::open(src).map_err(|e| e.to_string())?;
    let mode = input
        .metadata()
        .map_err(|e| e.to_string())?
        .permissions()
        .mode()
        & 0o777;
    let dst_path = std::path::Path::new(dst);
    if let Some(parent) = dst_path.parent() {
        make_dir_all_0755(parent)?;
    }
    let tmp = format!("{dst}.redku-tmp");
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    if let Err(err) = std::io::copy(&mut input, &mut output) {
        drop(output);
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    drop(output);
    std::fs::rename(&tmp, dst).map_err(|e| e.to_string())
}

/// Writes `contents` to `path` via a temp file in the same directory and an
/// atomic rename. The directory is created when missing. Mirrors Go's
/// `sys.WriteFileAtomic`.
pub fn write_file_atomic(path: &str, contents: &str, mode: u32) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    let path_obj = std::path::Path::new(path);
    let dir = path_obj.parent().unwrap_or(std::path::Path::new("."));
    make_dir_all_0755(dir)?;
    let tmp_path = {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(".redku-tmp-{}-{n}", std::process::id()))
    };
    let result = (|| -> Result<(), String> {
        {
            let mut file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
            file.write_all(contents.as_bytes())
                .map_err(|e| e.to_string())?;
        }
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(mode))
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

/// Writes `contents` to `path` at `mode` (created with that mode,
/// truncated otherwise), mirroring Go's `os.WriteFile`.
pub fn write_file(path: &str, contents: &str, mode: u32) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(contents.as_bytes())
        .map_err(|e| e.to_string())
}

/// Replaces `path` whole with `contents` at the given octal `mode`. A target
/// whose directory we can write is written in place; only a root-owned path
/// falls back to `sudo install`. Mirrors Go's `sys.WriteRootFile`.
pub fn write_root_file(path: &str, contents: &str, mode: &str) -> Result<(), String> {
    use std::io::Write as _;
    let dir = std::path::Path::new(path)
        .parent()
        .unwrap_or(std::path::Path::new("."));
    if writable_dir(dir) {
        return write_file_atomic(path, contents, file_mode(mode));
    }
    let tmp_path = {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("redku-root-{}-{n}", std::process::id()))
    };
    let write_result = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
        file.write_all(contents.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    let result = match write_result {
        Ok(()) => run(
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
                &tmp_path.to_string_lossy(),
                path,
            ],
        ),
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&tmp_path);
    result
}

fn writable_dir(dir: &std::path::Path) -> bool {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(".redku-probe-{}-{n}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Parses an octal mode string ("0644"), defaulting to `0644` for anything
/// unparseable, mirroring Go's `fileMode`.
fn file_mode(mode: &str) -> u32 {
    u32::from_str_radix(mode, 8).unwrap_or(0o644)
}

/// Lists the layable files in the overlay: regular files under
/// [`user_edits_dir`], slash-relative and sorted, skipping symlinks, `.md`
/// notes, and the overlay's own nested path. Absent overlay -> no files.
/// Mirrors Go's `sys.UserEditFiles`.
pub fn user_edit_files() -> Result<Vec<String>, String> {
    let root = user_edits_dir();
    if std::fs::metadata(&root).is_err() {
        return Ok(Vec::new());
    }
    let root_path = std::path::Path::new(&root);
    let mut rels = Vec::new();
    walk_overlay(root_path, root_path, &mut rels)?;
    rels.sort();
    Ok(rels)
}

fn walk_overlay(
    dir: &std::path::Path,
    root: &std::path::Path,
    rels: &mut Vec<String>,
) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        if file_type.is_dir() {
            walk_overlay(&entry.path(), root, rels)?;
            continue;
        }
        if file_type.is_symlink() || entry.file_name().to_string_lossy().ends_with(".md") {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        if rel.starts_with("redku/user_edits/") {
            continue; // never mirror the overlay tree into itself
        }
        rels.push(rel);
    }
    Ok(())
}

/// The live-owned config files: edited at their normal `~/.config` path and
/// loaded there directly. They must never live in the overlay. Mirrors Go's
/// `sys.LiveOwnedConfig` (computed from the wm providers, as there).
pub fn live_owned_config() -> &'static Vec<String> {
    static FILES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    FILES.get_or_init(|| {
        let mut files: Vec<String> = [
            "kitty/user.conf",
            "fastfetch/config.jsonc",
            "fastfetch/redku-colors.json",
            "starship.toml",
            "starship/redku-colors.toml",
            "kitty/current-theme.conf",
            "fish/conf.d/redku-colors.fish",
            "bash/redku-colors.bash",
            "zsh/redku-colors.zsh",
            "ghostty/redku-colors",
            "vesktop/settings/settings.json",
            "equibop/settings/settings.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // The provider's files are kept even when the session is not live,
        // so an update never prunes the seeds a later login needs.
        for name in redku_wm::detect::providers() {
            files.extend(redku_wm::detect::config_user_owned(name));
        }
        files
    })
}

/// Whether `rel` (a slash path relative to `~/.config`) is one of the
/// live-owned user files the overlay must never lay. The nvim tree counts
/// too. Mirrors Go's `sys.IsLiveOwnedConfig`.
pub fn is_live_owned_config(rel: &str) -> bool {
    if rel.starts_with("nvim/") {
        return true;
    }
    live_owned_config().iter().any(|r| r == rel)
}

/// Whether stdin is a real terminal (TCGETS probe, not fooled by
/// `/dev/null`), mirroring Go's `sys.StdinIsTTY`.
pub fn stdin_is_tty() -> bool {
    std::io::stdin().is_terminal()
}

/// The accent colours, mirroring Go's `sys.Green`/`Amber`/`Red`/`Dim`/`Bold`.
pub fn green(value: &str) -> String {
    paint("38;2;152;195;121", value)
}

pub fn amber(value: &str) -> String {
    paint("38;2;229;181;103", value)
}

pub fn red(value: &str) -> String {
    paint("38;2;224;108;117", value)
}

pub fn dim(value: &str) -> String {
    paint("2", value)
}

pub fn bold(value: &str) -> String {
    paint("1", value)
}

fn clamp_width(n: i32) -> i32 {
    match n {
        i32::MIN..=39 => 40,
        111..=i32::MAX => 110,
        _ => n,
    }
}

/// The terminal column count (`COLUMNS`, else the `TIOCGWINSZ` ioctl),
/// clamped to a readable range; 80 when stdout is not a terminal. Mirrors
/// Go's `sys.TermWidth`.
pub fn term_width() -> i32 {
    if let Ok(c) = std::env::var("COLUMNS") {
        let c = c.trim();
        if !c.is_empty() {
            if let Ok(n) = c.parse::<i32>() {
                if n > 0 {
                    return clamp_width(n);
                }
            }
        }
    }
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: ws is a valid winsize slot sized for the ioctl.
    let rc = unsafe { libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 {
        return clamp_width(i32::from(ws.ws_col));
    }
    80
}

/// Word-wraps `s` to `width` and indents each line. Newlines stay as
/// paragraph breaks. Mirrors Go's `sys.Wrap`.
pub fn wrap(s: &str, width: i32, indent: &str) -> String {
    let mut avail = width - indent.len() as i32;
    if avail < 8 {
        avail = 8;
    }
    let mut out = String::new();
    for (i, para) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut line = String::new();
        for word in para.split_whitespace() {
            if line.is_empty() {
                line = word.to_string();
            } else if line.len() + 1 + word.len() <= avail as usize {
                line.push(' ');
                line.push_str(word);
            } else {
                out.push_str(indent);
                out.push_str(&line);
                out.push('\n');
                line = word.to_string();
            }
        }
        out.push_str(indent);
        out.push_str(&line);
    }
    out
}

/// The fields of fstab's first active btrfs entry for `/` that names its
/// subvolume with `subvol=`, and that subvolume; `None` when there is none.
/// Mirrors Go's `sys.FstabBtrfsRoot`.
pub fn fstab_btrfs_root(fstab: &str) -> (Option<Vec<String>>, String) {
    for line in fstab.lines() {
        let fields: Vec<String> = line.split_whitespace().map(str::to_string).collect();
        if fields.len() < 4
            || fields[0].starts_with('#')
            || fields[1] != "/"
            || fields[2] != "btrfs"
        {
            continue;
        }
        for opt in fields[3].split(',') {
            if let Some(v) = opt.strip_prefix("subvol=") {
                let subvol = v.trim_matches('/').to_string();
                return (Some(fields), subvol);
            }
        }
    }
    (None, String::new())
}

/// A mounted btrfs top level; unmounts on drop, mirroring the unmount
/// closure Go's `sys.MountBtrfsTop` returns.
pub struct BtrfsTopMount {
    dir: String,
    sudo: bool,
}

impl BtrfsTopMount {
    /// The mountpoint directory.
    pub fn dir(&self) -> &str {
        &self.dir
    }

    fn run(&self, name: &str, args: &[&str]) -> Result<(), String> {
        if self.sudo {
            let mut argv: Vec<&str> = vec![name];
            argv.extend(args.iter().copied());
            sudo(&argv)
        } else {
            run(name, args)
        }
    }
}

impl Drop for BtrfsTopMount {
    fn drop(&mut self) {
        if self.run("umount", &[&self.dir]).is_ok() {
            let _ = self.run("rmdir", &[&self.dir]);
        }
    }
}

/// Mounts the top level of the btrfs on `dev`, where the subvolumes of a
/// flat layout sit side by side, each call in its own directory under
/// `/run/redku`. Mirrors Go's `sys.MountBtrfsTop`.
pub fn mount_btrfs_top(dev: &str) -> Result<BtrfsTopMount, String> {
    let use_sudo = unsafe { libc::geteuid() } != 0;
    let run_cmd = |name: &str, args: &[&str]| -> Result<(), String> {
        if use_sudo {
            let mut argv: Vec<&str> = vec![name];
            argv.extend(args.iter().copied());
            sudo(&argv)
        } else {
            run(name, args)
        }
    };
    let run_out_cmd = |name: &str, args: &[&str]| -> Result<String, String> {
        if use_sudo {
            let mut argv: Vec<&str> = vec![name];
            argv.extend(args.iter().copied());
            run_out("sudo", &argv)
        } else {
            run_out(name, args)
        }
    };
    run_cmd("mkdir", &["-p", "/run/redku"])?;
    let out = run_out_cmd("mktemp", &["-d", "-p", "/run/redku", "btrfs-top.XXXXXX"]);
    let dir = out
        .as_ref()
        .map(|o| o.trim().to_string())
        .unwrap_or_default();
    if out.is_err() || dir.is_empty() {
        let detail = match &out {
            Err(e) => e.clone(),
            Ok(_) => "<nil>".to_string(),
        };
        return Err(format!(
            "making a mountpoint for the btrfs top level: {detail}"
        ));
    }
    if let Err(err) = run_cmd("mount", &["-t", "btrfs", "-o", "subvolid=5", dev, &dir]) {
        let _ = run_cmd("rmdir", &[&dir]);
        return Err(format!("mounting the btrfs top level: {err}"));
    }
    Ok(BtrfsTopMount {
        dir,
        sudo: use_sudo,
    })
}
/// Shared env-mutating test scaffolding (env is process-global, so tests
/// that set it hold [`env_lock`]).
#[cfg(test)]
pub(crate) mod testenv {
    use std::path::PathBuf;

    /// Serializes tests that mutate process env (HOME, XDG_*): env is
    /// process-global and cargo runs tests on parallel threads.
    pub(crate) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        pub(crate) fn set(vars: &[(&'static str, &str)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    pub(crate) fn temp_dir(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("redku-cli-{label}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_release_reads_both_fields() {
        let release = parse_release("RELEASE=\"1.0.9\"\nNAME=\"Amaterasu\"\n");
        assert_eq!(release.release, "1.0.9");
        assert_eq!(release.name, "Amaterasu");
    }

    #[test]
    fn parse_release_ignores_unknown_lines_and_missing_file_style() {
        // Unquoted values, a stray line, and a value with a quoted `=`.
        let release = parse_release("COMMENT=hi\nRELEASE=1.2.3\nNAME=Onogoro\n");
        assert_eq!(release.release, "1.2.3");
        assert_eq!(release.name, "Onogoro");
        // Empty input yields the zero value, not a panic.
        assert_eq!(parse_release(""), Release::default());
    }

    #[test]
    fn installed_version_parses_two_fields() {
        // The probe shells out to pacman; the field split is the part that
        // can regress, so it is exercised against fixed shapes (the real
        // probe is exercised by `redku version` on a packaged box).
        assert_eq!(
            parse_installed_version("redku-desktop 0.1.0-1\n"),
            "0.1.0-1"
        );
        assert_eq!(parse_installed_version(""), "");
        assert_eq!(parse_installed_version("redku-desktop\n"), "");
        assert_eq!(parse_installed_version("a b c"), "");
    }

    use super::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn fstab_btrfs_root_passes_by_other_root_entries() {
        let fstab = "# UUID=old / btrfs subvol=old 0 0\nUUID=stale / ext4 defaults 1 1\nUUID=ab / btrfs compress=zstd:1,subvolid=256 0 0\nUUID=ab / btrfs subvol=/root,compress=zstd:1 0 0\nUUID=cd /boot ext4 defaults 1 2\n";
        let (fields, subvol) = fstab_btrfs_root(fstab);
        assert_eq!(
            fields,
            Some(
                [
                    "UUID=ab",
                    "/",
                    "btrfs",
                    "subvol=/root,compress=zstd:1",
                    "0",
                    "0"
                ]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<String>>()
            )
        );
        assert_eq!(subvol, "root");
        let (fields, subvol) = fstab_btrfs_root("UUID=ab / btrfs subvolid=256 0 0\n");
        assert!(fields.is_none() && subvol.is_empty());
    }

    #[test]
    fn wrap_width_and_indent() {
        let got = wrap("the quick brown fox jumps over the lazy dog", 24, "  ");
        for line in got.lines() {
            assert!(line.starts_with("  "), "line not indented: {line:?}");
            assert!(line.len() <= 24, "line exceeds width 24: {line:?}");
        }
        assert!(
            got.contains("quick") && got.contains("lazy"),
            "wrap dropped words: {got:?}"
        );
    }

    #[test]
    fn wrap_keeps_paragraph_breaks() {
        assert_eq!(wrap("alpha\nbeta", 40, ""), "alpha\nbeta");
    }

    #[test]
    fn write_root_file_writes_in_place() {
        use std::os::unix::fs::PermissionsExt as _;
        let path = temp_dir("write-root").join("20-redku.conf");
        write_root_file(path.to_string_lossy().as_ref(), "repository=x\n", "0600").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "repository=x\n");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn copy_file_and_atomic_write() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("fsops");
        let src = dir.join("src.conf");
        std::fs::write(&src, "body\n").unwrap();
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o640)).unwrap();
        let dst = dir.join("nested").join("dst.conf");
        copy_file(
            src.to_string_lossy().as_ref(),
            dst.to_string_lossy().as_ref(),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&dst).unwrap(), "body\n");
        let mode = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);

        let atomic = dir.join("deep").join("sub").join("file.conf");
        write_file_atomic(atomic.to_string_lossy().as_ref(), "contents\n", 0o600).unwrap();
        assert_eq!(std::fs::read_to_string(&atomic).unwrap(), "contents\n");
        let mode = std::fs::metadata(&atomic).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn pictures_dir_resolution() {
        let _lock = env_lock();
        let home = temp_dir("pictures-home");
        let home_str = home.to_string_lossy().into_owned();
        let config_home = home.join(".config");
        let _guard = EnvGuard::set(&[
            ("HOME", &home_str),
            ("XDG_CONFIG_HOME", &config_home.to_string_lossy()),
            ("XDG_PICTURES_DIR", ""),
        ]);
        let pictures = home.join("Pictures");
        assert_eq!(pictures_dir(), pictures.to_string_lossy());

        let write = |body: &str| {
            std::fs::create_dir_all(&config_home).unwrap();
            std::fs::write(config_home.join("user-dirs.dirs"), body).unwrap();
        };
        write("# written by xdg-user-dirs-update\nXDG_DOWNLOAD_DIR=\"$HOME/Descargas\"\nXDG_PICTURES_DIR=\"$HOME/My Pictures\"\n");
        assert_eq!(pictures_dir(), home.join("My Pictures").to_string_lossy());
        write("XDG_PICTURES_DIR=$HOME/Imágenes\n");
        assert_eq!(pictures_dir(), home.join("Imágenes").to_string_lossy());
        // xdg-user-dirs writes $HOME itself for a folder the user disabled;
        // that is not a Pictures folder, so the default wins.
        write("XDG_PICTURES_DIR=\"$HOME/\"\n");
        assert_eq!(pictures_dir(), pictures.to_string_lossy());
        write("XDG_PICTURES_DIR=\"$HOME2/not-pictures\"\n");
        assert_eq!(pictures_dir(), pictures.to_string_lossy());

        std::env::set_var("XDG_PICTURES_DIR", &home_str);
        assert_eq!(pictures_dir(), pictures.to_string_lossy());
        std::env::set_var("XDG_PICTURES_DIR", "$HOME/Photos");
        assert_eq!(pictures_dir(), home.join("Photos").to_string_lossy());
        std::env::set_var("XDG_PICTURES_DIR", "/data/pics");
        assert_eq!(pictures_dir(), "/data/pics");
    }

    fn git_init_checkout(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "advice.defaultBranchName=false",
                "-C",
                &dir.to_string_lossy(),
                "init",
                "-q",
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed in {}", dir.display());
    }

    #[test]
    fn resolve_repo_reads_recorded_pointer() {
        let _lock = env_lock();
        let home = temp_dir("repo-home");
        let state_home = home.join(".local").join("state");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("REDKU_REPO", ""),
            ("XDG_STATE_HOME", &state_home.to_string_lossy()),
        ]);
        assert_eq!(resolve_repo(), None);

        let clone = home.join("checkout");
        git_init_checkout(&clone);
        let state_dir = state_dir();
        std::fs::create_dir_all(&state_dir).unwrap();
        let pointer = PathBuf::from(&state_dir).join("repo");
        std::fs::write(&pointer, format!("{}\n", clone.display())).unwrap();
        assert_eq!(resolve_repo(), Some(clone.to_string_lossy().into_owned()));

        std::fs::write(&pointer, format!("{}\n", home.join("not-a-tree").display())).unwrap();
        assert_eq!(resolve_repo(), None);
    }

    #[test]
    fn resolve_repo_prefers_env() {
        let _lock = env_lock();
        let home = temp_dir("repo-env-home");
        let state_home = home.join(".local").join("state");
        let explicit = home.join("explicit");
        git_init_checkout(&explicit);
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_STATE_HOME", &state_home.to_string_lossy()),
            ("REDKU_REPO", &explicit.to_string_lossy()),
        ]);
        assert_eq!(
            resolve_repo(),
            Some(explicit.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn user_edit_files_lists_overlay() {
        let _lock = env_lock();
        let home = temp_dir("overlay-home");
        let config_home = home.join(".config");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config_home.to_string_lossy()),
        ]);
        assert_eq!(user_edit_files().unwrap(), Vec::<String>::new());

        let overlay = config_home.join("redku").join("user_edits");
        std::fs::create_dir_all(overlay.join("kitty")).unwrap();
        std::fs::create_dir_all(overlay.join("deep").join("nested")).unwrap();
        std::fs::create_dir_all(overlay.join("redku").join("user_edits")).unwrap();
        std::fs::write(overlay.join("kitty").join("kitty.conf"), "x\n").unwrap();
        std::fs::write(overlay.join("notes.md"), "note\n").unwrap();
        std::fs::write(overlay.join("deep").join("nested").join("file.lua"), "x\n").unwrap();
        std::fs::write(
            overlay.join("redku").join("user_edits").join("inner.conf"),
            "x\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("kitty/kitty.conf", overlay.join("link.conf")).unwrap();

        assert_eq!(
            user_edit_files().unwrap(),
            ["deep/nested/file.lua", "kitty/kitty.conf"]
        );
    }

    #[test]
    fn live_owned_config_classification() {
        assert!(is_live_owned_config("kitty/user.conf"));
        assert!(is_live_owned_config("starship.toml"));
        assert!(is_live_owned_config("hypr/monitors_user.lua"));
        assert!(is_live_owned_config("nvim/init.lua"));
        assert!(!is_live_owned_config("kitty/kitty.conf"));
        assert!(!is_live_owned_config("hypr/user.lua.bak"));
    }
}
