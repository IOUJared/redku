//! One desktop, not two, mirroring
//! `doctor/reconcile_shell_instances.go`: Quickshell runs a second
//! instance of the same config without complaint, so a surface
//! orphaned by a killed daemon keeps drawing beside the live one.
//! The instance whose parent is the supervising daemon is the
//! desktop; the rest are leftovers and go.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// One live Quickshell process that renders a Redku config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ShellInstance {
    pub pid: i32,
    pub ppid: i32,
    pub config: String,
}

/// The systemd user unit that owns the desktop.
pub(crate) const SHELL_UNIT: &str = "redku-shell.service";

pub(crate) fn reconcile_shell_instances(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let found = (hooks.live_shell_instances)();
    if found.len() < 2 {
        return super::ok_res(redku_i18n::t("one desktop instance is running"));
    }

    let (keep, strays) =
        pick_live_shell(&found, (hooks.portal_main_pid)(SHELL_UNIT), &daemon_pids());
    if strays.is_empty() {
        return super::ok_res(redku_i18n::t("one desktop instance is running"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%d duplicate desktop instance(s) are running beside the live one (pid %d)",
            &[&strays.len(), &keep],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor stops the duplicates; the desktop you are using stays up",
        ));
    }

    let pids: Vec<i32> = strays.iter().map(|instance| instance.pid).collect();
    kill_shell_instances(&pids);
    let left = live_pids(&pids);
    if !left.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not stop duplicate desktop instance(s) %v",
            &[&format!("{left:?}")],
        ))
        .with_fix(redku_i18n::t(
            "log out and back in; a wedged Quickshell cannot be signalled away",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "stopped %d duplicate desktop instance(s); pid %d keeps the desktop",
        &[&pids.len(), &keep],
    ))
}

/// The running Quickshell processes that render a Redku config,
/// with the parent that started each one.
pub(crate) fn live_shell_instances() -> Vec<ShellInstance> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let argv: Vec<String> = String::from_utf8_lossy(&raw)
            .trim_end_matches('\0')
            .split('\0')
            .map(|part| part.to_string())
            .collect();
        let Some(config) = quickshell_config(&argv) else {
            continue;
        };
        if config != "shell" {
            continue;
        }
        out.push(ShellInstance {
            pid,
            ppid: proc_ppid(pid),
            config,
        });
    }
    out
}

/// The config an argv runs, and None for anything that is not a
/// Quickshell instance. Both selector forms name the same desktop:
/// a packaged install runs `qs -c shell` and a checkout runs
/// `qs -p <repo>/ryoku/shell/quickshell/shell`. A selector followed
/// by a subcommand is a client talking to an instance, not an
/// instance.
pub(crate) fn quickshell_config(argv: &[String]) -> Option<String> {
    if argv.len() < 3 {
        return None;
    }
    let base = std::path::Path::new(&argv[0])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base != "qs" && base != "quickshell" {
        return None;
    }
    for index in 1..argv.len() - 1 {
        if matches!(argv[index].as_str(), "-c" | "--config" | "-p" | "--path") {
            if index + 2 != argv.len() {
                return None;
            }
            return Some(
                std::path::Path::new(&argv[index + 1])
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
    }
    None
}

/// Which instance is the desktop and which are leftovers. The
/// keeper is the one started by the supervising daemon: the systemd
/// unit's MainPID first, then any live `redku-shell daemon`, and
/// failing both the oldest instance.
pub(crate) fn pick_live_shell(
    found: &[ShellInstance],
    unit_pid: i32,
    daemons: &HashMap<i32, bool>,
) -> (i32, Vec<ShellInstance>) {
    if found.is_empty() {
        return (0, Vec::new());
    }
    let mut keeper: Option<usize> = None;
    if unit_pid > 0 {
        keeper = found.iter().position(|instance| instance.ppid == unit_pid);
    }
    if keeper.is_none() {
        keeper = found
            .iter()
            .position(|instance| daemons.get(&instance.ppid).copied().unwrap_or(false));
    }
    let keeper = match keeper {
        Some(index) => index,
        None => {
            // No daemon owns any of them: keep the instance that has
            // been up longest.
            let mut best_index = 0;
            let mut best: Option<u64> = None;
            for (index, instance) in found.iter().enumerate() {
                if let Some(ticks) = super::portal_session::proc_start_ticks(instance.pid) {
                    if best.is_none() || ticks < best.unwrap() {
                        best = Some(ticks);
                        best_index = index;
                    }
                }
            }
            best_index
        }
    };
    let strays: Vec<ShellInstance> = found
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != keeper)
        .map(|(_, instance)| instance.clone())
        .collect();
    (found[keeper].pid, strays)
}

/// Every live `redku-shell daemon`, so an instance supervised
/// outside systemd (a dev checkout) is still recognised.
pub(crate) fn daemon_pids() -> HashMap<i32, bool> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let argv: Vec<String> = String::from_utf8_lossy(&raw)
            .trim_end_matches('\0')
            .split('\0')
            .map(|part| part.to_string())
            .collect();
        if argv.len() >= 2
            && std::path::Path::new(&argv[0])
                .file_name()
                .map(|name| name == "redku-shell")
                .unwrap_or(false)
            && argv[1] == "daemon"
        {
            out.insert(pid, true);
        }
    }
    out
}

/// How long `pid` has been running, from its /proc start ticks and the
/// system uptime. None when the process is gone or /proc is unreadable.
pub(crate) fn proc_age(pid: i32) -> Option<Duration> {
    let ticks = super::portal_session::proc_start_ticks(pid)?;
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let uptime_secs: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = if hz > 0 { hz as f64 } else { 100.0 };
    Some(Duration::from_secs_f64(
        (uptime_secs - ticks as f64 / hz).max(0.0),
    ))
}

/// A process's parent from /proc, 0 when it cannot be read. The
/// status file is used rather than stat: a process name can contain
/// spaces and parentheses.
pub(crate) fn proc_ppid(pid: i32) -> i32 {
    let Ok(body) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0;
    };
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("PPid:") {
            return rest.trim().parse().unwrap_or(0);
        }
    }
    0
}

/// Asks the duplicates to quit, then insists.
pub(crate) fn kill_shell_instances(pids: &[i32]) {
    signal_pids(pids, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !live_pids(pids).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let left = live_pids(pids);
    if !left.is_empty() {
        signal_pids(&left, libc::SIGKILL);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !live_pids(&left).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn signal_pids(pids: &[i32], signal: i32) {
    for pid in pids {
        // SAFETY: kill has no preconditions beyond a valid pid.
        unsafe {
            libc::kill(*pid, signal);
        }
    }
}

/// The pids that are still running. A zombie is finished, so it
/// does not count as a live desktop.
pub(crate) fn live_pids(pids: &[i32]) -> Vec<i32> {
    let mut out = Vec::new();
    for pid in pids {
        let Ok(body) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let Some(paren) = body.rfind(')') else {
            continue;
        };
        let fields: Vec<&str> = body[paren + 1..].split_whitespace().collect();
        if fields.first() == Some(&"Z") {
            continue;
        }
        out.push(*pid);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn instance(pid: i32, ppid: i32) -> ShellInstance {
        ShellInstance {
            pid,
            ppid,
            config: "shell".to_string(),
        }
    }

    #[test]
    fn quickshell_config_reads_both_selector_forms() {
        let argv =
            |parts: &[&str]| -> Vec<String> { parts.iter().map(|s| s.to_string()).collect() };
        assert_eq!(
            quickshell_config(&argv(&["qs", "-c", "shell"])).as_deref(),
            Some("shell")
        );
        assert_eq!(
            quickshell_config(&argv(&[
                "/usr/bin/quickshell",
                "-p",
                "/repo/ryoku/shell/quickshell/shell"
            ]))
            .as_deref(),
            Some("shell")
        );
        // A client invocation (selector + subcommand) is no instance.
        assert_eq!(
            quickshell_config(&argv(&["qs", "-c", "shell", "ipc", "call"])),
            None
        );
        assert_eq!(quickshell_config(&argv(&["other", "-c", "shell"])), None);
        assert_eq!(quickshell_config(&argv(&["qs"])), None);
        assert_eq!(
            quickshell_config(&argv(&["qs", "-c", "other"])).as_deref(),
            Some("other")
        );
    }

    #[test]
    fn pick_live_shell_keeps_supervised_instance() {
        let found = vec![instance(10, 99), instance(11, 42), instance(12, 7)];
        let (keep, strays) = pick_live_shell(&found, 42, &HashMap::new());
        assert_eq!(keep, 11);
        assert_eq!(strays.iter().map(|s| s.pid).collect::<Vec<_>>(), [10, 12]);
    }

    #[test]
    fn pick_live_shell_falls_back_to_any_live_daemon() {
        let found = vec![instance(10, 99), instance(11, 55)];
        let daemons = HashMap::from([(55, true)]);
        let (keep, strays) = pick_live_shell(&found, 0, &daemons);
        assert_eq!(keep, 11);
        assert_eq!(strays.len(), 1);
    }

    #[test]
    fn pick_live_shell_single_instance_has_no_strays() {
        let found = vec![instance(10, 99)];
        let (keep, strays) = pick_live_shell(&found, 0, &HashMap::new());
        assert_eq!(keep, 10);
        assert!(strays.is_empty());
        let (keep, strays) = pick_live_shell(&[], 0, &HashMap::new());
        assert_eq!((keep, strays.len()), (0, 0));
    }

    #[test]
    fn pick_live_shell_prefers_older_orphan() {
        // Both pids are not real processes: start ticks unavailable,
        // so the first wins by default (Go falls back to index 0 too
        // when no ticks can be read).
        let found = vec![instance(999999, 1), instance(999998, 1)];
        let (keep, _) = pick_live_shell(&found, 0, &HashMap::new());
        assert_eq!(keep, 999999);
    }

    #[test]
    fn live_pids_ignores_the_dead() {
        let dead = 999999;
        assert!(live_pids(&[dead]).is_empty());
        let me = std::process::id() as i32;
        assert_eq!(live_pids(&[me]), vec![me]);
        let _ = HashSet::<i32>::new();
    }

    #[test]
    fn kill_shell_instances_ends_a_stubborn_duplicate() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        kill_shell_instances(&[pid]);
        let _ = child.wait();
        assert!(live_pids(&[pid]).is_empty(), "duplicate survived the kill");
    }

    #[test]
    fn proc_ppid_reads_the_parent() {
        assert!(proc_ppid(std::process::id() as i32) > 0);
        assert_eq!(proc_ppid(999999), 0);
    }

    #[test]
    fn proc_age_reads_a_live_process_and_rejects_a_missing_one() {
        let age = proc_age(std::process::id() as i32).expect("own process age");
        assert!(age >= Duration::ZERO);
        assert!(age < Duration::from_secs(24 * 3600), "{age:?}");
        assert!(proc_age(999999).is_none());
    }

    #[test]
    fn reconcile_shell_instances_quiet_when_single() {
        let hooks = super::super::Hooks {
            live_shell_instances: std::rc::Rc::new(|| vec![instance(10, 1)]),
            ..super::super::Hooks::default()
        };
        let result = reconcile_shell_instances(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn daemon_pids_finds_nothing_unexpected() {
        // Our own test process tree has no redku-shell daemon.
        let daemons = daemon_pids();
        assert!(!daemons.contains_key(&(std::process::id() as i32)));
    }
}
