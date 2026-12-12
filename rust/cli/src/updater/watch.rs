//! The run watches itself: the heartbeat walks the run's process tree
//! and reads its CPU time to tell a quiet compile from a hung step,
//! mirroring `ryoku/cli/internal/updater/watch.go` (the pieces the
//! run-state publisher consumes; `cancelRun` lands with runstate).

use std::collections::{HashMap, VecDeque};
use std::fs;

use serde::{Deserialize, Serialize};

use crate::sys;

const QUIET_AFTER_MS: i64 = 20_000;
const STALL_AFTER_MS: i64 = 3 * 60_000;

/// The watchdog's verdict, published with every heartbeat.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchState {
    pub state: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub current: String,
    pub quiet: i64,
    #[serde(skip_serializing_if = "is_false")]
    pub pkg: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProcInfo {
    pub pid: i32,
    pub ppid: i32,
    pub comm: String,
    pub start: u64,
    pub cpu: u64,
}

/// Parses `/proc/<pid>/stat`. `comm` sits in parentheses and may itself
/// hold spaces or parentheses, so the fields are read after the last ')'.
pub(crate) fn read_proc(pid: i32) -> Option<ProcInfo> {
    let body = fs::read(format!("/proc/{pid}/stat")).ok()?;
    let open = body.iter().position(|b| *b == b'(')?;
    let end = body.iter().rposition(|b| *b == b')')?;
    if end < open {
        return None;
    }
    let text = String::from_utf8_lossy(&body[end + 1..]).into_owned();
    let fields: Vec<&str> = text.split_whitespace().collect();
    // after comm: state(0) ppid(1) ... utime(11) stime(12) ... starttime(19)
    if fields.len() < 20 {
        return None;
    }
    let parse_i32 = |s: &str| s.parse::<i32>().unwrap_or(0);
    let parse_u64 = |s: &str| s.parse::<u64>().unwrap_or(0);
    Some(ProcInfo {
        pid,
        ppid: parse_i32(fields[1]),
        comm: String::from_utf8_lossy(&body[open + 1..end]).into_owned(),
        cpu: parse_u64(fields[11]).wrapping_add(parse_u64(fields[12])),
        start: parse_u64(fields[19]),
    })
}

/// Every live process under `root` (root excluded).
pub(crate) fn descendants(root: i32) -> Vec<ProcInfo> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut children: HashMap<i32, Vec<ProcInfo>> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        if let Some(info) = read_proc(pid) {
            children.entry(info.ppid).or_default().push(info);
        }
    }
    let mut out = Vec::new();
    let mut queue: VecDeque<i32> = VecDeque::new();
    queue.push_back(root);
    while let Some(next) = queue.pop_front() {
        if let Some(kids) = children.get(&next) {
            for child in kids {
                out.push(child.clone());
                queue.push_back(child.pid);
            }
        }
    }
    out
}

/// The commands whose interruption can leave packages half-installed.
fn is_package_manager(comm: &str) -> bool {
    matches!(
        comm,
        "pacman"
            | "xbps-install"
            | "xbps-remove"
            | "dnf"
            | "dnf5"
            | "rpm"
            | "yay"
            | "paru"
            | "makepkg"
            | "flatpak"
    )
}

/// Wrappers carry the real work rather than doing it; the command named
/// to the user is the work they wrap.
fn is_wrapper(comm: &str) -> bool {
    matches!(
        comm,
        "sudo"
            | "systemd-inhibit"
            | "elogind-inhibit"
            | "redku-host"
            | "env"
            | "sh"
            | "bash"
            | "script"
    )
}

pub(crate) struct Watchdog {
    root: i32,
    last_cpu: u64,
    progress_at_ms: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

impl Watchdog {
    pub(crate) fn new(root: i32) -> Watchdog {
        Watchdog {
            root,
            last_cpu: 0,
            progress_at_ms: now_ms(),
        }
    }

    // sample walks the tree once. CPU counts as progress past a small
    // floor, so the watchdog's own /proc walk and an idle wait loop do
    // not read as work.
    pub(crate) fn sample(&mut self, activity_at_ms: i64) -> WatchState {
        let tree = descendants(self.root);
        let mut cpu = read_proc(self.root).map(|me| me.cpu).unwrap_or(0);
        let mut newest: Option<ProcInfo> = None;
        let mut pkg = false;
        for info in &tree {
            cpu = cpu.wrapping_add(info.cpu);
            if is_package_manager(&info.comm) {
                pkg = true;
            }
            if !is_wrapper(&info.comm) && newest.as_ref().is_none_or(|n| info.start >= n.start) {
                newest = Some(info.clone());
            }
        }
        if self.last_cpu != 0 && cpu > self.last_cpu + 5 {
            self.progress_at_ms = now_ms();
        }
        self.last_cpu = cpu;
        let mut last = self.progress_at_ms;
        if activity_at_ms > 0 && activity_at_ms > last {
            last = activity_at_ms;
        }
        let current = newest.map(|n| command_line(n.pid)).unwrap_or_default();
        verdict(now_ms() - last, current, pkg)
    }
}

// verdict maps the time since the last sign of progress to a state. pure.
pub(crate) fn verdict(quiet_ms: i64, current: String, pkg: bool) -> WatchState {
    let state = if quiet_ms >= STALL_AFTER_MS {
        "stalled"
    } else if quiet_ms >= QUIET_AFTER_MS {
        "quiet"
    } else {
        "working"
    };
    WatchState {
        state: state.to_string(),
        current,
        quiet: quiet_ms / 1000,
        pkg,
    }
}

// commandLine renders a pid's argv as a short, readable command: the
// binary's base name and its first few arguments, never more than 64 runes.
pub(crate) fn command_line(pid: i32) -> String {
    if pid <= 0 {
        return String::new();
    }
    let Ok(body) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return String::new();
    };
    if body.is_empty() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&body);
    let trimmed = text.trim_end_matches('\0');
    let mut args: Vec<String> = trimmed.split('\0').map(str::to_string).collect();
    if args.is_empty() {
        return String::new();
    }
    args[0] = sys::path_base(&args[0]).to_string();
    if args.len() > 4 {
        args.truncate(4);
        args.push("…".to_string());
    }
    clip(&args.join(" "), 64)
}

// isUpdateProcess reports whether pid is a live `redku update`, so a
// recycled pid is never mistaken for the run that published it.
pub(crate) fn is_update_process(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    let Ok(body) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    if body.is_empty() {
        return false;
    }
    let text = String::from_utf8_lossy(&body);
    let trimmed = text.trim_end_matches('\0');
    let args: Vec<&str> = trimmed.split('\0').collect();
    args.len() >= 2 && sys::path_base(args[0]).starts_with("redku") && args[1] == "update"
}

/// Signals every descendant except package managers, which are left to
/// complete or roll back their own transaction.
pub(crate) fn terminate_tree(root: i32) {
    for info in descendants(root) {
        if !is_package_manager(&info.comm) {
            // SAFETY: pid/signum are plain integers; kill(2) is
            // async-signal-safe.
            unsafe { libc::kill(info.pid, libc::SIGTERM) };
        }
    }
}

/// Shortens `s` to at most `n` runes, marking the cut. Mirrors Go's
/// `clip` (console.go); the console slice reuses it through here.
pub(crate) fn clip(s: &str, n: usize) -> String {
    if n <= 1 || s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n - 1).collect();
    out.push('…');
    out
}

/// `redku update --cancel`: stop the run the run-state names. The update
/// traps the signal, hands back what it quiesced, and records the stop; a
/// package transaction already committing is left to finish on its own.
#[allow(dead_code)] // dispatched by the update slice (--cancel)
pub(crate) fn cancel_run() -> Result<(), String> {
    let Some(state) = crate::updater::runstate::read_state() else {
        return Err(redku_i18n::t("no update is running").to_string());
    };
    if !matches!(state.phase.as_str(), "running" | "prompt" | "auth") {
        return Err(redku_i18n::t("no update is running").to_string());
    }
    if !is_update_process(state.pid as i32) {
        clear_orphaned_run(state, redku_i18n::t("The update was no longer running."));
        return Ok(());
    }
    // SAFETY: pid/signum are plain integers; kill(2) is async-signal-safe.
    let rc = unsafe { libc::kill(state.pid as i32, libc::SIGTERM) };
    if rc != 0 {
        return Err(redku_i18n::tf(
            "could not stop the update (pid %d): %v",
            &[&state.pid, &std::io::Error::last_os_error().to_string()],
        ));
    }
    for _ in 0..50 {
        if !is_update_process(state.pid as i32) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(redku_i18n::tf(
        "the update (pid %d) did not stop; it is still finishing a step",
        &[&state.pid],
    ))
}

/// Settles a run-state whose owner is gone into an error the Hub can show
/// and dismiss, keeping the steps it reached.
pub(crate) fn clear_orphaned_run(mut state: crate::updater::runstate::RunState, why: &str) {
    state.phase = "error".to_string();
    state.error = why.to_string();
    state.prompt = None;
    state.watch = None;
    for step in state.steps.iter_mut() {
        if step.state == crate::updater::runstate::STEP_RUNNING {
            step.state = crate::updater::runstate::STEP_FAILED.to_string();
        }
    }
    state.beat = crate::updater::runstate::now_ms();
    crate::updater::runstate::write_state(&state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_proc_reads_this_process() {
        let me = read_proc(std::process::id() as i32).expect("self proc");
        assert_eq!(me.pid, std::process::id() as i32);
        assert!(!me.comm.is_empty());
        assert!(me.ppid > 0);
    }

    #[test]
    fn read_proc_missing_pid() {
        assert!(read_proc(-1).is_none());
    }

    #[test]
    fn descendants_excludes_the_root() {
        let me = std::process::id() as i32;
        let found = descendants(me);
        assert!(found.iter().all(|p| p.pid != me));
    }

    #[test]
    fn verdict_thresholds() {
        assert_eq!(verdict(0, String::new(), false).state, "working");
        assert_eq!(verdict(19_999, String::new(), false).state, "working");
        assert_eq!(verdict(20_000, String::new(), false).state, "quiet");
        let stalled = verdict(180_000, "pacman -Syu".to_string(), true);
        assert_eq!(stalled.state, "stalled");
        assert_eq!(stalled.quiet, 180);
        assert!(stalled.pkg);
        assert_eq!(stalled.current, "pacman -Syu");
    }

    #[test]
    fn command_line_of_self_is_nonempty_and_short() {
        let line = command_line(std::process::id() as i32);
        assert!(!line.is_empty(), "self cmdline should render");
        assert!(line.chars().count() <= 64, "line too long: {line:?}");
        assert_eq!(command_line(0), "");
        assert_eq!(command_line(-1), "");
    }

    #[test]
    fn clip_shortens_with_ellipsis() {
        assert_eq!(clip("short", 64), "short");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abcdef", 1), "abcdef");
    }
}
