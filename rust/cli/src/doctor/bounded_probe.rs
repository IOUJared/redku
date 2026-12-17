//! Bounded probe runner, mirroring `doctor/bounded_probe.go`: start a
//! command in its own process group, collect its combined output until
//! `answered` says the output settles the question, the program exits, or
//! the window passes; then stop the whole group. A probe that succeeds by
//! staying up (a Quickshell config that loads is a running desktop) would
//! otherwise hold doctor — and the update that runs it — open for good.

use std::io::Read;
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Runs `command` (already built by the caller) in its own process group
/// and returns everything it wrote, per the Go contract above.
pub(crate) fn run_bounded_probe(
    command: &mut Command,
    window: Duration,
    answered: &dyn Fn(&str) -> bool,
) -> String {
    use std::os::unix::process::CommandExt as _;
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return String::new(),
    };
    let pid = child.id() as i32;

    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut readers = 0usize;
    for mut pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let out = out.clone();
        let done = done_tx.clone();
        readers += 1;
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        out.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .extend_from_slice(&chunk[..n]);
                    }
                }
            }
            let _ = done.send(());
        });
    }
    drop(done_tx);

    let (exit_tx, exit_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _ = child.wait();
        let _ = exit_tx.send(());
    });

    let snapshot = |out: &Arc<Mutex<Vec<u8>>>| -> String {
        let bytes = out.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&bytes).into_owned()
    };

    let deadline = Instant::now() + window;
    'wait: loop {
        match exit_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(()) => break 'wait,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if answered(&snapshot(&out)) || Instant::now() >= deadline {
                    break 'wait;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break 'wait,
        }
    }

    // SAFETY: pid is the child's process-group id (it leads its group via
    // process_group(0)); negative targets the whole group, as Go's
    // syscall.Kill(-pgid, sig) does.
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    let _ = exit_rx.recv_timeout(Duration::from_secs(2));
    // Whatever is left of the group, the leader included, goes now.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    let _ = exit_rx.recv();
    // A child that left the group could keep a pipe open; the answer is in.
    // Wait for every pipe reader, not just the first: taking the snapshot as
    // soon as one reader finishes can truncate a fast command's output.
    let drain_deadline = Instant::now() + Duration::from_secs(1);
    for _ in 0..readers {
        let remaining = drain_deadline.saturating_duration_since(Instant::now());
        if done_rx.recv_timeout(remaining).is_err() {
            break;
        }
    }
    snapshot(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn probe(script: &str, window: Duration) -> (String, std::path::PathBuf) {
        let dir = crate::sys::testenv::temp_dir("bounded-probe");
        let pid_file = dir.join("helper.pid");
        let script_path = dir.join("qs");
        std::fs::write(
            &script_path,
            format!("#!/bin/sh\nPIDFILE={}\n{script}", pid_file.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new(&script_path);
        let out = run_bounded_probe(&mut command, window, &|text| {
            text.contains("Configuration Loaded")
        });
        (out, pid_file)
    }

    fn assert_gone(pid_file: &std::path::Path) {
        let body =
            std::fs::read_to_string(pid_file).expect("the fake shell never started its helper");
        let pid: i32 = body.trim().parse().expect("helper pid");
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            // SAFETY: existence probe (signal 0) on the recorded helper pid.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("the probe left process {pid} running");
    }

    #[test]
    fn fast_command_output_is_not_truncated() {
        // Spawns through PATH: serialize against env-mutating tests.
        let _guard = crate::sys::testenv::env_lock();
        for _ in 0..20 {
            let (out, _) = probe(
                "echo \"  INFO: Configuration Loaded\"\n",
                Duration::from_secs(2),
            );
            assert!(out.contains("Configuration Loaded"), "output lost: {out:?}");
        }
    }

    #[test]
    fn loaded_shell_is_answered_and_stopped() {
        let _guard = crate::sys::testenv::env_lock();
        let start = Instant::now();
        let (out, pid_file) = probe(
            "sleep 300 & echo $! > \"$PIDFILE\"\necho \"  INFO: Configuration Loaded\"\nexec sleep 300\n",
            Duration::from_secs(10),
        );
        assert!(
            start.elapsed() <= Duration::from_secs(10),
            "the probe waited {:?} for a running shell",
            start.elapsed()
        );
        assert!(
            out.contains("Configuration Loaded"),
            "probe output = {out:?}"
        );
        assert_gone(&pid_file);
    }

    #[test]
    fn failed_shell_reports_its_cause() {
        let _guard = crate::sys::testenv::env_lock();
        let (out, pid_file) = probe(
            "sleep 300 & echo $! > \"$PIDFILE\"\necho \" ERROR: Failed to load configuration\"\necho \" ERROR:   caused by @shell.qml[13:1]: module \\\"shell.services\\\" is not installed\"\nexit 255\n",
            Duration::from_secs(10),
        );
        assert!(
            out.contains("module \"shell.services\" is not installed"),
            "the failure report lost its cause: {out:?}"
        );
        assert_gone(&pid_file);
    }

    #[test]
    fn silent_shell_is_stopped_at_the_window() {
        let _guard = crate::sys::testenv::env_lock();
        // Wider than Go's 300ms: under parallel test load the fake
        // shell may not get scheduled within 300ms of spawn. A spawn
        // that fails outright under load (the probe returns empty
        // without the script ever running) is retried: the behaviour
        // under test is the kill, not the scheduler.
        let mut attempt = None;
        for _ in 0..3 {
            let (out, pid_file) = probe(
                "echo $$ > \"$PIDFILE\"\nexec sleep 300\n",
                Duration::from_millis(2000),
            );
            if pid_file.exists() {
                attempt = Some((out, pid_file));
                break;
            }
        }
        let (out, pid_file) = attempt.expect("the fake shell never started its helper");
        assert_eq!(out, "");
        assert_gone(&pid_file);
    }
}
