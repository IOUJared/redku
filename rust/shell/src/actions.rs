//! Shell IPC helpers, lock proof, and process scanning (Go `actions.go`,
//! `processscan.go`). The qylock proof is scoped to the selected login1
//! session and one locker generation: a stale process, marker, or delayed
//! callback from another compositor instance can never authorize this
//! session's suspend.
//!
//! The Go process scan compiles the lock-client patterns as regexes. The
//! shell crate has no regex dependency (and its manifest is fixed), so the
//! two known patterns are matched by equivalent scanners over the
//! space-joined command line; `process_record_matches` still takes a
//! predicate, preserving the pgrep-shaped API.

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn getuid() -> u32;
}

pub const LOCK_EX: i32 = 2;
pub const LOCK_UN: i32 = 8;
pub const LOCK_NB: i32 = 4;

/// Sends `sig` to `pid`. The pid is a process we either spawned or found
/// under /proc; ESRCH (already gone) reads as failure, matching `kill(2)`.
pub fn signal_pid(pid: u32, sig: i32) -> bool {
    // SAFETY: kill(2) with a plain pid/signal pair has no memory interface.
    unsafe { kill(pid as i32, sig) == 0 }
}

pub fn current_uid() -> u32 {
    // SAFETY: getuid takes no arguments.
    unsafe { getuid() }
}

/// Blocking exclusive flock on an open file (Go `syscall.Flock(LOCK_EX)`).
pub fn flock_exclusive(file: &File) -> Result<(), String> {
    // SAFETY: fd is a live File owned by the caller for the call duration.
    let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
    if rc != 0 {
        return Err("lock qylock proof guard: flock failed".to_string());
    }
    Ok(())
}

pub fn flock_unlock(file: &File) {
    // SAFETY: as above; unlocking a closed/released fd is a harmless error.
    unsafe {
        flock(file.as_raw_fd(), LOCK_UN);
    }
}

/// Runs `body` under an exclusive flock on `path` (created 0600).
pub fn with_file_lock<F>(path: &std::path::Path, body: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|err| format!("open {}: {err}", path.display()))?;
    flock_exclusive(&file)?;
    let result = body();
    flock_unlock(&file);
    result
}

pub fn with_lock_proof_guard<F>(body: F) -> Result<(), String>
where
    F: FnOnce() -> Result<(), String>,
{
    with_file_lock(&lock_proof_guard(), body).map_err(|err| format!("qylock proof guard: {err}"))
}

// --- shell dir / qs selection / ipc calls ---------------------------------

/// REDKU_SHELL_DIR: run components straight out of a repo checkout
/// (`qs -p <dir>/quickshell/<name>`). Empty in a deployed setup. Read per
/// call so tests can point it at a fixture without process-global state
/// captured at startup (Go captures it in a package var at init).
pub fn shell_dir() -> String {
    std::env::var("REDKU_SHELL_DIR").unwrap_or_default()
}

fn frame_bar_menu_ids(base: &str) -> bool {
    base == "theme" || base == "weather"
}

/// `menu <id>` for an id in the frame-bar menu catalog. A `#page` suffix
/// deep-links a page; the full id is returned for QML.
pub fn menu_id(cmd: &str) -> Option<String> {
    let fields: Vec<&str> = cmd.split_whitespace().collect();
    if fields.len() != 2 || fields[0] != "menu" {
        return None;
    }
    let id = fields[1];
    let base = match id.find('#') {
        Some(h) => &id[..h],
        None => id,
    };
    if frame_bar_menu_ids(base) {
        Some(id.to_string())
    } else {
        None
    }
}

/// qs config selector for a component: by repo path in dev, by config name
/// when deployed.
pub fn qs_select(name: &str) -> Vec<String> {
    let dir = shell_dir();
    if !dir.is_empty() {
        vec![
            "-p".to_string(),
            std::path::Path::new(&dir)
                .join("quickshell")
                .join(name)
                .to_string_lossy()
                .into_owned(),
        ]
    } else {
        vec!["-c".to_string(), name.to_string()]
    }
}

fn run_qs(argv: &[String]) -> Result<Vec<u8>, String> {
    let out = std::process::Command::new("qs")
        .args(argv)
        .output()
        .map_err(|err| err.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        let mut combined = out.stdout;
        combined.extend_from_slice(&out.stderr);
        let msg = String::from_utf8_lossy(&combined).trim().to_string();
        Err(if msg.is_empty() {
            format!("exit status {}", out.status)
        } else {
            msg
        })
    }
}

fn ipc_retry(argv: Vec<String>, config: &str, func: &str) -> String {
    let mut last_err = String::new();
    for _ in 0..10 {
        match run_qs(&argv) {
            Ok(_) => return "ok".to_string(),
            Err(err) => {
                last_err = err;
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    format!("err qs ipc {config}/{func}: {last_err}")
}

/// One qs ipc call with a single optional argument, retrying briefly while
/// a just-started component comes up.
#[allow(dead_code)]
pub fn ipc_call(config: &str, target: &str, func: &str, arg: &str) -> String {
    let mut argv = qs_select(config);
    argv.extend(["ipc".into(), "call".into(), target.into(), func.into()]);
    if !arg.is_empty() {
        argv.push(arg.to_string());
    }
    ipc_retry(argv, config, func)
}

/// `ipc_call` for handlers taking several args (empty trailing args still
/// go positionally).
pub fn ipc_call_n(config: &str, target: &str, func: &str, args: &[&str]) -> String {
    let mut argv = qs_select(config);
    argv.extend(["ipc".into(), "call".into(), target.into(), func.into()]);
    argv.extend(args.iter().map(|arg| arg.to_string()));
    ipc_retry(argv, config, func)
}

#[allow(dead_code)]
pub fn pill_sock_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join("redku-pill.sock")
}

/// Writes one command line to the pill socket; true when it answers "ok".
/// Retained from Go for the retire phase (the consolidated shell serves no
/// command socket); see pillipc_test.go upstream.
#[allow(dead_code)]
pub fn pill_socket_call(line: &str) -> bool {
    use std::io::{Read, Write};
    let mut conn = match std::os::unix::net::UnixStream::connect(pill_sock_path()) {
        Ok(conn) => conn,
        Err(_) => return false,
    };
    let _ = conn.set_read_timeout(Some(Duration::from_secs(1)));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(1)));
    if conn.write_all(line.as_bytes()).is_err() || conn.write_all(b"\n").is_err() {
        return false;
    }
    let mut buf = [0u8; 16];
    match conn.read(&mut buf) {
        Ok(n) => String::from_utf8_lossy(&buf[..n]).trim() == "ok",
        Err(_) => false,
    }
}

#[allow(dead_code)]
pub fn pill_ipc(func: &str, args: &[&str]) -> String {
    let mut line = func.to_string();
    for arg in args {
        if !arg.is_empty() {
            line.push(' ');
            line.push_str(arg);
        }
    }
    if pill_socket_call(&line) {
        return "ok".to_string();
    }
    ipc_call_n("pill", "pill", func, args)
}

/// Invokes a "shell" IpcHandler function through the qs client.
pub fn shell_ipc(func: &str, args: &[&str]) -> String {
    ipc_call_n("shell", "shell", func, args)
}

// --- process scanning (processscan.go) -------------------------------------

/// The in-process equivalent of `pgrep -u <euid> -f` for this user.
pub fn current_user_process_ids(matches: &dyn Fn(&str) -> bool) -> Vec<String> {
    user_process_ids_under(std::path::Path::new("/proc"), current_uid(), matches)
}

#[allow(dead_code)]
pub fn current_user_process_running(matches: &dyn Fn(&str) -> bool) -> bool {
    !current_user_process_ids(matches).is_empty()
}

pub fn user_process_ids_under(
    root: &std::path::Path,
    uid: u32,
    matches: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.parse::<u32>().is_err() {
            continue;
        }
        let base = root.join(&name);
        let status = match std::fs::read(base.join("status")) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let cmdline = match std::fs::read(base.join("cmdline")) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        if process_record_matches(&status, &cmdline, uid, matches) {
            out.push(name);
        }
    }
    out
}

pub fn process_record_matches(
    status: &[u8],
    cmdline: &[u8],
    uid: u32,
    matches: &dyn Fn(&str) -> bool,
) -> bool {
    match process_effective_uid(status) {
        Some(effective) => effective == uid && matches(&space_joined_cmdline(cmdline)),
        None => false,
    }
}

/// The effective uid from a /proc status blob (the third Uid field).
pub fn process_effective_uid(status: &[u8]) -> Option<u32> {
    let text = String::from_utf8_lossy(status);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let fields: Vec<&str> = rest.split_whitespace().collect();
            if fields.len() < 2 {
                return None;
            }
            // Go indexes fields[2] of the whole line ("Uid:", real, effective).
            return fields[1].parse::<u32>().ok();
        }
    }
    None
}

/// pgrep -f joins argv with spaces before matching; /proc writes a trailing
/// NUL after the final argument.
pub fn space_joined_cmdline(cmdline: &[u8]) -> String {
    let mut end = cmdline.len();
    while end > 0 && cmdline[end - 1] == 0 {
        end -= 1;
    }
    let joined: Vec<u8> = cmdline[..end]
        .iter()
        .map(|b| if *b == 0 { b' ' } else { *b })
        .collect();
    String::from_utf8_lossy(&joined).into_owned()
}

// --- lock-client pattern matchers ------------------------------------------

/// Matches Go's `lockClientPattern`:
/// `quickshell.*(quickshell-lockscreen|qylock-next/lockscreen).*/lock_shell[.]qml`
/// over the space-joined command line.
pub fn lock_client_matches(joined: &str) -> bool {
    let mut search = 0;
    while let Some(pos) = joined[search..].find("quickshell") {
        let after = search + pos + "quickshell".len();
        let rest = &joined[after..];
        for alt in ["quickshell-lockscreen", "qylock-next/lockscreen"] {
            if let Some(alt_pos) = rest.find(alt) {
                let tail = &rest[alt_pos + alt.len()..];
                if tail.contains("/lock_shell.qml") {
                    return true;
                }
            }
        }
        search = after;
    }
    false
}

/// One `(^| )([^ ]*/)?<name><suffix>( |$)` alternative of the wrapper
/// pattern: a word-boundary name, optionally path-prefixed, followed by
/// `suffix` and a boundary (empty suffix means the name itself ends the
/// segment).
fn wrapper_alternative(joined: &str, names: &[&str], suffix: &str) -> bool {
    let bytes = joined.as_bytes();
    let mut starts: Vec<usize> = vec![0];
    for (i, b) in bytes.iter().enumerate() {
        if *b == b' ' {
            starts.push(i + 1);
        }
    }
    for start in starts {
        // Candidate name positions: the segment start, and just after each
        // '/' inside the (non-space) segment — the `([^ ]*/)?` prefix.
        let mut candidates = vec![start];
        let mut i = start;
        while i < bytes.len() && bytes[i] != b' ' {
            if bytes[i] == b'/' {
                candidates.push(i + 1);
            }
            i += 1;
        }
        for cand in candidates {
            for name in names {
                if !joined[cand..].starts_with(name) {
                    continue;
                }
                let after_name = cand + name.len();
                if !suffix.is_empty() && !joined[after_name..].starts_with(suffix) {
                    continue;
                }
                let end = after_name + suffix.len();
                if end >= bytes.len() || bytes[end] == b' ' {
                    return true;
                }
            }
        }
    }
    false
}

/// Matches Go's `lockClientOrWrapperPattern` plus the optional lock-script
/// alternation (`script` empty when REDKU_QYLOCK_LOCK_SCRIPT is unset).
pub fn lock_client_or_wrapper_matches(joined: &str, script: &str) -> bool {
    if lock_client_matches(joined) {
        return true;
    }
    let lock_names = ["quickshell-lockscreen", "qylock-next/lockscreen"];
    if wrapper_alternative(joined, &lock_names, "/lock.sh") {
        return true;
    }
    if wrapper_alternative(joined, &["redku-qylock-lock"], "") {
        return true;
    }
    if !script.is_empty() && wrapper_alternative(joined, &[script], "") {
        return true;
    }
    false
}

// --- lock proof --------------------------------------------------------------

#[allow(dead_code)]
pub const LOCK_CLIENT_PATTERN_HINT: &str =
    "quickshell.*(quickshell-lockscreen|qylock-next/lockscreen).*/lock_shell[.]qml";

pub fn valid_session_id(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    id.chars()
        .all(|r| r.is_ascii_alphanumeric() || r == '_' || r == '.' || r == '-')
}

pub fn lock_session_id() -> String {
    let id = std::env::var("XDG_SESSION_ID").unwrap_or_default();
    if valid_session_id(&id) {
        id
    } else {
        String::new()
    }
}

pub fn lock_proof_path(suffix: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(format!("qylock.{}.{}", lock_session_id(), suffix))
}

pub fn lock_marker() -> PathBuf {
    lock_proof_path("locked")
}

pub fn lock_expected() -> PathBuf {
    lock_proof_path("expected")
}

pub fn lock_proof_guard() -> PathBuf {
    lock_proof_path("proof.lock")
}

/// Removes this generation's locked marker under the shared guard. Called
/// while the suspend transaction mutex is held, so no suspend request can
/// accept the authenticated generation mid-invalidation.
pub fn clear_current_lock_proof() -> Result<(), String> {
    with_lock_proof_guard(|| match std::fs::remove_file(lock_marker()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("clear qylock proof: {err}")),
    })
}

/// Rechecks marker, expectation and live owner under the same flock.
pub fn clear_invalid_lock_proof() -> Result<(), String> {
    with_lock_proof_guard(|| {
        let token = read_lock_proof(&lock_marker());
        if !token.is_empty()
            && read_lock_proof(&lock_expected()) == token
            && qylock_process_matches(&lock_session_id(), &token)
        {
            return Ok(());
        }
        match std::fs::remove_file(lock_marker()) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("clear invalid qylock proof: {err}")),
        }
    })
}

pub fn process_environment_value(data: &[u8], key: &str) -> String {
    let prefix = format!("{key}=");
    for field in data.split(|b| *b == 0) {
        if let Some(value) = field.strip_prefix(prefix.as_bytes()) {
            return String::from_utf8_lossy(value).into_owned();
        }
    }
    String::new()
}

pub fn qylock_process_pids(session: &str, token: &str) -> Vec<i32> {
    if session.is_empty() {
        return Vec::new();
    }
    let script = if token.is_empty() {
        std::env::var("REDKU_QYLOCK_LOCK_SCRIPT").unwrap_or_default()
    } else {
        String::new()
    };
    let owned_token = token.to_string();
    let matcher: Box<dyn Fn(&str) -> bool> = if token.is_empty() {
        Box::new(move |joined: &str| lock_client_or_wrapper_matches(joined, &script))
    } else {
        Box::new(move |joined: &str| {
            let _ = &owned_token;
            lock_client_matches(joined)
        })
    };
    let mut out = Vec::new();
    for value in current_user_process_ids(&*matcher) {
        let environ = match std::fs::read(format!("/proc/{value}/environ")) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        if process_environment_value(&environ, "XDG_SESSION_ID") != session {
            continue;
        }
        if !token.is_empty() && process_environment_value(&environ, "QYLOCK_PROOF_TOKEN") != token {
            continue;
        }
        if let Ok(pid) = value.parse::<i32>() {
            out.push(pid);
        }
    }
    out
}

pub fn qylock_process_matches(session: &str, token: &str) -> bool {
    !qylock_process_pids(session, token).is_empty()
}

pub fn read_lock_proof(path: &std::path::Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(_) => String::new(),
    }
}

/// Generation- and session-bound compositor proof: marker token equals the
/// expected token and a live locker in this session carries that token.
pub fn current_lock_proof_valid() -> bool {
    let mut valid = false;
    let result = with_lock_proof_guard(|| {
        let token = read_lock_proof(&lock_marker());
        valid = !token.is_empty()
            && read_lock_proof(&lock_expected()) == token
            && qylock_process_matches(&lock_session_id(), &token);
        Ok(())
    });
    result.is_ok() && valid
}

/// Alias matching the Go name used across the daemon.
pub fn lock_proof_valid() -> bool {
    current_lock_proof_valid()
}

pub fn lock_process_running() -> bool {
    qylock_process_matches(&lock_session_id(), "")
}

pub fn lock_process_pid() -> i32 {
    qylock_process_pids(&lock_session_id(), "")
        .first()
        .copied()
        .unwrap_or(0)
}

pub const LOCK_WAIT: Duration = Duration::from_secs(3);
pub const LOCK_POLL: Duration = Duration::from_millis(50);

static LOCK_REQUEST_MUTEX: Mutex<()> = Mutex::new(());

/// Locks the screen with qylock, the in-session lock Redku ships.
pub fn lock_session() -> String {
    match ensure_session_locked(Instant::now() + LOCK_WAIT) {
        Ok(()) => "ok".to_string(),
        Err(err) => format!("err lock: {err}"),
    }
}

/// Serializes the full launch-to-secure handshake: the process-local mutex
/// closes the daemon race, lock.sh's flock the cross-process one.
pub fn ensure_session_locked(deadline: Instant) -> Result<(), String> {
    ensure_session_locked_with(deadline, &lock_process_running, &lock_proof_valid, &|_| {
        spawn_locker()
    })
}

/// Injectable core of `ensure_session_locked` (Go's package-var seams).
pub fn ensure_session_locked_with(
    deadline: Instant,
    running: &dyn Fn() -> bool,
    proof_valid: &dyn Fn() -> bool,
    starter: &dyn Fn(i32) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = LOCK_REQUEST_MUTEX
        .lock()
        .map_err(|_| "lock request mutex poisoned".to_string())?;
    if lock_session_id().is_empty() {
        return Err("cannot identify the graphical login1 session".to_string());
    }
    let marker = lock_marker();
    if running() && proof_valid() {
        return Ok(());
    }
    if deadline <= Instant::now() {
        return Err("secure lock deadline already expired".to_string());
    }
    let mut started = false;
    if !running() {
        // A marker with no live locker is stale and must not make an
        // unlocked session look secure.
        let _ = clear_invalid_lock_proof();
        starter(0).map_err(|err| format!("start qylock: {err}"))?;
        started = true;
    }
    loop {
        if marker.exists() {
            if proof_valid() {
                return Ok(());
            }
            let _ = clear_invalid_lock_proof();
        }
        if !running() && !started {
            starter(0).map_err(|err| format!("restart qylock after pending unlock: {err}"))?;
            started = true;
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(
                "qylock did not confirm compositor security before the deadline".to_string(),
            );
        }
        let remaining = deadline - now;
        std::thread::sleep(LOCK_POLL.min(remaining));
    }
}

/// Starts the long-lived qylock wrapper; it handles client crashes while it
/// lives and the daemon watchdog relaunches it if it disappears unlocked.
pub fn spawn_locker() -> Result<(), String> {
    let launcher = match find_on_path("redku-qylock-lock") {
        Some(path) => path,
        None => {
            return Err(
                "exec: \"redku-qylock-lock\": executable file not found in $PATH".to_string(),
            )
        }
    };
    let mut child = std::process::Command::new(launcher)
        .spawn()
        .map_err(|err| err.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn find_on_path(bin: &str) -> Option<PathBuf> {
    if bin.is_empty() {
        return None;
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var).find_map(|dir| {
        let candidate = dir.join(bin);
        let executable = std::fs::metadata(&candidate)
            .map(|meta| {
                use std::os::unix::fs::MetadataExt;
                meta.is_file() && meta.mode() & 0o111 != 0
            })
            .unwrap_or(false);
        executable.then_some(candidate)
    })
}

// --- voxtype / host services -------------------------------------------------

/// Starts or stops dictation on the running Voxtype daemon. Absent voxtype
/// is a no-op (the voice surface stays a plain mic meter).
pub fn voxtype_record(verb: &str) {
    if find_on_path("voxtype").is_none() {
        return;
    }
    let mut child = match std::process::Command::new("voxtype")
        .args(["record", verb])
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return,
    };
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

pub fn host_user_service_active(unit: &str) -> bool {
    std::process::Command::new("redku-host")
        .args(["svc", "is-active", unit])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Stops a user service through redku-host; exit code 4 (unit not loaded)
/// counts as already stopped.
#[allow(dead_code)]
pub fn stop_host_user_service(unit: &str) -> Result<(), String> {
    stop_host_user_service_with(unit, &|argv: &[String]| {
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|err| err.to_string())
            .map(|status| status.code())
    })
}

#[allow(dead_code)]
pub fn stop_host_user_service_with<F>(unit: &str, run: &F) -> Result<(), String>
where
    F: Fn(&[String]) -> Result<Option<i32>, String>,
{
    let argv: Vec<String> = ["redku-host", "svc", "stop", unit]
        .iter()
        .map(|s| s.to_string())
        .collect();
    match run(&argv) {
        Ok(Some(0)) | Ok(Some(4)) => Ok(()),
        Ok(Some(code)) => Err(format!("exit status {code}")),
        Ok(None) => Err("exit status signal".to_string()),
        Err(err) => Err(err),
    }
}

/// Whether a Super+` tap can actually dictate: Voxtype installed and its
/// user service running.
pub fn dictation_ready() -> bool {
    find_on_path("voxtype").is_some() && host_user_service_active("voxtype.service")
}

pub fn state_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home).join(".local").join("state")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_record_matches_lock_client() {
        // Mirrors processscan_test.go against the lock-client matcher.
        let own_uid = 1000;
        let cases: &[(&str, &str, &str, bool)] = &[
            (
                "matching effective user and live client",
                "Name:\tquickshell\nUid:\t1000\t1000\t1000\t1000\n",
                "quickshell\0-p\0/home/test/.local/share/quickshell-lockscreen/lock_shell.qml\0",
                true,
            ),
            (
                "retained stage path",
                "Uid:\t1000\t1000\t1000\t1000\n",
                "quickshell\0-p\0/tmp/qylock-next/lockscreen/lock_shell.qml\0",
                true,
            ),
            (
                "effective uid not real uid controls selection",
                "Uid:\t1000\t2000\t1000\t2000\n",
                "quickshell\0-p\0/home/test/.local/share/quickshell-lockscreen/lock_shell.qml\0",
                false,
            ),
            (
                "substring in one argument still matches joined command line",
                "Uid:\t1000\t1000\t1000\t1000\n",
                "sh\0-c\0echo quickshell /tmp/quickshell-lockscreen/lock_shell.qml\0",
                true,
            ),
            (
                "similar lock surface is rejected",
                "Uid:\t1000\t1000\t1000\t1000\n",
                "quickshell\0-p\0/tmp/quickshell-lockscreen/lock.qml\0",
                false,
            ),
            (
                "missing effective uid is rejected",
                "Name:\tquickshell\n",
                "quickshell\0-p\0/tmp/quickshell-lockscreen/lock_shell.qml\0",
                false,
            ),
        ];
        for (name, status, cmdline, want) in cases {
            let got =
                process_record_matches(status.as_bytes(), cmdline.as_bytes(), own_uid, &|joined| {
                    lock_client_matches(joined)
                });
            assert_eq!(got, *want, "{name}");
        }
    }

    #[test]
    fn space_joined_cmdline_preserves_argument_boundaries() {
        assert_eq!(space_joined_cmdline(b"one\0\0three\0"), "one  three");
    }

    #[test]
    fn wrapper_patterns_match_lock_sh_and_binary() {
        assert!(lock_client_or_wrapper_matches(
            "sh /home/u/.local/share/quickshell-lockscreen/lock.sh ",
            ""
        ));
        assert!(lock_client_or_wrapper_matches(
            "redku-qylock-lock --flag",
            ""
        ));
        assert!(lock_client_or_wrapper_matches(
            "/usr/bin/redku-qylock-lock",
            ""
        ));
        assert!(!lock_client_or_wrapper_matches(
            "sh /tmp/not-quickshell-lockscreen/lock.sh ",
            ""
        ));
        assert!(!lock_client_or_wrapper_matches(
            "echo redku-qylock-lockx",
            ""
        ));
        assert!(lock_client_or_wrapper_matches(
            "bash /opt/custom/my-lock.sh ",
            "/opt/custom/my-lock.sh"
        ));
    }

    #[test]
    fn valid_session_id_shape() {
        assert!(valid_session_id("c1"));
        assert!(valid_session_id("session-2.a_b"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("bad/id"));
    }

    #[test]
    fn stop_host_user_service_exit_handling() {
        // Mirrors actions_test.go: exit 4 (absent) is success, exit 1 errors.
        let ok = stop_host_user_service_with("redku-qylock-unlock-guard-test.service", &|argv| {
            assert_eq!(argv[0], "redku-host");
            Ok(Some(4))
        });
        assert!(ok.is_ok());
        let err = stop_host_user_service_with("unit", &|_| Ok(Some(1)));
        assert!(err.is_err());
    }

    #[test]
    fn ensure_locked_with_injected_seams() {
        // With no session id the guard refuses before anything else; pin
        // that precondition instead of depending on the ambient env.
        let old_session = std::env::var_os("XDG_SESSION_ID");
        std::env::remove_var("XDG_SESSION_ID");
        let result = ensure_session_locked_with(
            Instant::now() - Duration::from_secs(1),
            &|| true,
            &|| true,
            &|_| Ok(()),
        );
        if let Some(value) = old_session {
            std::env::set_var("XDG_SESSION_ID", value)
        }
        assert!(result.is_err());
    }
}
