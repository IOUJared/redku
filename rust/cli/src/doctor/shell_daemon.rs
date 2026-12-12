//! The redku shell daemon, mirroring `reconcileShellDaemon` in
//! `doctor/doctor.go`: is the Redku shell control plane alive? The
//! daemon owns the Unix socket every keybind and quickshell
//! component talks to. Inside a live session it restarts a dead,
//! stale, or outdated daemon; from a TTY or ssh there is no shell
//! to manage, so it stays quiet.

use std::io::{Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) fn reconcile_shell_daemon(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let live = live_instance(hooks);
    if live.is_empty() {
        return super::ok_res(redku_i18n::t("not in a live session"));
    }
    if crate::sys::look_path("redku-shell").is_none() {
        return super::warn_res(redku_i18n::t(
            "redku-shell is not installed; the desktop shell cannot run",
        ))
        .with_fix(redku_i18n::t(
            "redeploy the shell: `redku update` (or ryoku/shell/deploy.sh from a checkout)",
        ));
    }
    if shell_daemon_reachable() {
        // A reachable daemon can still be stale (bound to a dead
        // Hyprland instance) or outdated (running a replaced
        // binary); compare and restart a mismatch.
        let (sig, ok) = shell_daemon_signature();
        if !daemon_is_stale(&live, &sig, ok) {
            if !shell_daemon_outdated() {
                return super::ok_res(redku_i18n::t("shell daemon reachable"));
            }
            if check_only {
                return super::would_res(redku_i18n::t(
                    "shell daemon is running a replaced binary; its surfaces load config newer than it",
                ))
                .with_fix(redku_i18n::t(
                    "redku doctor restarts the daemon on the installed binary",
                ));
            }
            if let Err(err) = restart_shell_daemon(hooks) {
                return super::fail_res(redku_i18n::tf(
                    "shell daemon runs a replaced binary and could not be restarted: %v",
                    &[&err],
                ))
                .with_fix(redku_i18n::t(
                    "`redku-shell quit`, then `redku-shell daemon` in a terminal",
                ));
            }
            if wait_daemon_reachable(Duration::from_secs(5)) {
                return super::fixed_res(redku_i18n::t(
                    "shell daemon was running a replaced binary; restarted it on the installed one",
                ));
            }
            return super::fail_res(redku_i18n::t(
                "restarted the outdated shell daemon but it did not come back",
            ))
            .with_fix(redku_i18n::t(
                "run `redku-shell daemon` in a terminal to see why it exits",
            ));
        }
        if check_only {
            return super::would_res(redku_i18n::t(
                "shell daemon is bound to a previous Hyprland instance; workspaces and monitor-aware menus are dead",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor restarts the daemon against the live session",
            ));
        }
        if let Err(err) = restart_shell_daemon(hooks) {
            return super::fail_res(redku_i18n::tf(
                "shell daemon is stale and could not be restarted: %v",
                &[&err],
            ))
            .with_fix(redku_i18n::t(
                "`redku-shell quit`, then `redku-shell daemon` in a terminal",
            ));
        }
        if wait_daemon_reachable(Duration::from_secs(5)) {
            return super::fixed_res(redku_i18n::t(
                "shell daemon was bound to a dead Hyprland instance; restarted it against the live session",
            ));
        }
        return super::fail_res(redku_i18n::t(
            "restarted the stale shell daemon but it did not come back",
        ))
        .with_fix(redku_i18n::t(
            "run `redku-shell daemon` in a terminal to see why it exits",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "shell daemon is down; the shell, keybinds and panels are dead",
        ))
        .with_fix(redku_i18n::t(
            "start it with `redku-shell daemon` (Hyprland autostarts it at login)",
        ));
    }
    if let Err(err) = start_shell_daemon(hooks) {
        return super::fail_res(redku_i18n::tf(
            "shell daemon is down and could not be started: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t(
            "start it in a terminal to see why: `redku-shell daemon`",
        ));
    }
    if wait_daemon_reachable(Duration::from_secs(5)) {
        return super::fixed_res(redku_i18n::t("shell daemon was down; restarted it"));
    }
    super::fail_res(redku_i18n::t(
        "started redku-shell daemon but it did not come up",
    ))
    .with_fix(redku_i18n::t(
        "run `redku-shell daemon` in a terminal to see why it exits",
    ))
}

/// Dials the shell control socket and pings it: same round-trip the
/// keybinds make. A stale socket from a crashed daemon refuses the
/// connection; a hung daemon accepts but never replies, so the
/// read is bounded.
pub(crate) fn shell_daemon_reachable() -> bool {
    daemon_command("ping") == Some("ok".to_string())
}

fn daemon_command(command: &str) -> Option<String> {
    let mut stream = UnixStream::connect(shell_sock_path()).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    writeln!(stream, "{command}").ok()?;
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).trim().to_string())
}

/// Launches `redku-shell daemon` detached from doctor: own session
/// so it outlives this process, stdio to /dev/null. Prefers the
/// unit so a recovered daemon stays supervised; falls through to a
/// bare start where the unit does not exist.
fn start_shell_daemon(hooks: &super::Hooks) -> Result<(), String> {
    crate::updater::update::begin_reload_cover();
    // The env push first: if login's import never reached the user
    // manager, the unit's ConditionEnvironment skips it and restart
    // "succeeds" while starting nothing.
    let init = (hooks.init_system)().unwrap_or_default();
    if init == "systemd" {
        let _ = crate::sys::run_quiet(
            "dbus-update-activation-environment",
            &["--systemd", "--all"],
        );
    } else {
        let _ = crate::sys::run_quiet("dbus-update-activation-environment", &["--all"]);
    }
    let _ = (hooks.service)(&["--user", "daemon-reload"]);
    if (hooks.service)(&["--user", "restart", "redku-shell"]) == super::EXIT_OK {
        return Ok(());
    }
    let mut shell = "redku-shell".to_string();
    if crate::sys::resolve_repo().is_none() && crate::sys::exists("/usr/bin/redku-shell") {
        shell = "/usr/bin/redku-shell".to_string();
    }
    use std::os::unix::process::CommandExt as _;
    let mut command = std::process::Command::new(&shell);
    command
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: setsid has no preconditions.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().map_err(|err| err.to_string())?;
    Ok(())
}

/// Polls until the daemon answers or the deadline passes.
fn wait_daemon_reachable(window: Duration) -> bool {
    let deadline = Instant::now() + window;
    loop {
        if shell_daemon_reachable() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn shell_sock_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let dir = if dir.is_empty() {
        "/tmp".to_string()
    } else {
        dir
    };
    PathBuf::from(dir).join("redku-shell.sock")
}

/// Asks the running daemon which compositor instance it was
/// launched under. None when the query fails or the daemon predates
/// the command, so a "can't tell" is never read as stale.
fn shell_daemon_signature() -> (String, bool) {
    match daemon_command("signature") {
        Some(resp) if !resp.is_empty() && !resp.starts_with("err ") => (resp, true),
        _ => (String::new(), false),
    }
}

/// Whether a reachable daemon is bound to a different compositor
/// instance than this session. "Can't tell" is never stale.
pub(crate) fn daemon_is_stale(live: &str, sig: &str, ok: bool) -> bool {
    ok && !live.is_empty() && sig != live
}

/// The running compositor's opaque per-session handle, or "" when
/// nothing is live.
fn live_instance(hooks: &super::Hooks) -> String {
    (hooks.wm_instance)()
}

/// Is the running daemon's binary gone from disk? Pacman replacing
/// /usr/bin/redku-shell turns the daemon's /proc exe link into
/// "... (deleted)".
fn shell_daemon_outdated() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        let exe = std::fs::read_link(format!("/proc/{pid}/exe"))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        if daemon_binary_replaced(&cmdline, &exe) {
            return true;
        }
    }
    false
}

/// Decides from a /proc cmdline and exe link whether this process
/// is the shell daemon left running on a deleted binary.
pub(crate) fn daemon_binary_replaced(cmdline: &[u8], exe_link: &str) -> bool {
    let text = String::from_utf8_lossy(cmdline);
    let fields: Vec<&str> = text.trim_end_matches('\0').split('\0').collect();
    if fields.len() < 2 || fields[1] != "daemon" {
        return false;
    }
    let base = std::path::Path::new(fields[0])
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    base == "redku-shell" && exe_link.ends_with(" (deleted)")
}

/// Replaces a stale daemon with one bound to the live session: quit
/// the incumbent, then start a fresh daemon.
fn restart_shell_daemon(hooks: &super::Hooks) -> Result<(), String> {
    crate::updater::update::begin_reload_cover();
    quit_shell_daemon();
    start_shell_daemon(hooks)
}

/// Sends the daemon a quit and waits, bounded, for the control
/// socket to go quiet.
fn quit_shell_daemon() {
    if let Ok(mut stream) = UnixStream::connect(shell_sock_path()) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = writeln!(stream, "quit");
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !shell_daemon_reachable() {
            return;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_is_stale_cases() {
        assert!(daemon_is_stale("live", "other", true));
        assert!(!daemon_is_stale("live", "live", true));
        assert!(!daemon_is_stale("live", "other", false));
        assert!(!daemon_is_stale("", "other", true));
    }

    #[test]
    fn daemon_binary_replaced_cases() {
        let cmdline = b"redku-shell\0daemon\0";
        assert!(daemon_binary_replaced(
            cmdline,
            "/usr/bin/redku-shell (deleted)"
        ));
        assert!(!daemon_binary_replaced(cmdline, "/usr/bin/redku-shell"));
        assert!(!daemon_binary_replaced(
            b"redku-shell\0status\0",
            "/usr/bin/redku-shell (deleted)"
        ));
        assert!(!daemon_binary_replaced(b"other\0daemon\0", "/x (deleted)"));
        assert!(!daemon_binary_replaced(b"", "/x (deleted)"));
    }

    #[test]
    fn shell_daemon_quiet_without_session() {
        let hooks = super::super::Hooks {
            wm_instance: std::rc::Rc::new(String::new),
            ..super::super::Hooks::default()
        };
        let result = reconcile_shell_daemon(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            result.detail.contains("not in a live session"),
            "{result:?}"
        );
    }
}
