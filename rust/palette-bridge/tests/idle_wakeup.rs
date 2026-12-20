//! Regression test: an idle bridge must not wake up on a short slicing
//! timeout. The watchers and the accept loop block in `poll` (on the
//! inotify/listener fd plus the stop self-pipe) until work or shutdown
//! arrives, so voluntary context switches stay at zero while idle.
//! The pre-fix loops polled every 20 ms (accept) and 100 ms (watchers),
//! which measured ~70 voluntary switches/s idle. This test drives the
//! shipped binary, so it runs unchanged against either implementation:
//! it fails on the slicing loops and passes on the self-pipe loops.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

const SIGTERM: i32 = 15;

fn voluntary_switches(pid: u32) -> i64 {
    let mut total: i64 = 0;
    let tasks = std::fs::read_dir(format!("/proc/{pid}/task")).expect("task dir");
    for task in tasks.flatten() {
        let status = std::fs::read_to_string(task.path().join("status")).unwrap_or_default();
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
                total += rest.trim().parse::<i64>().unwrap_or(0);
            }
        }
    }
    total
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn wait_healthy(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let attempt = TcpStream::connect(("127.0.0.1", port)).and_then(|mut stream| {
            stream.set_read_timeout(Some(Duration::from_secs(1)))?;
            write!(stream, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")?;
            let mut response = String::new();
            stream.read_to_string(&mut response)?;
            Ok(response)
        });
        if let Ok(response) = attempt {
            if response.contains("200") && response.contains("ok\n") {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn idle_bridge_does_not_wake_and_exits_zero_on_sigterm() {
    let unique = format!(
        "redku-palette-idle-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    );
    let root: PathBuf = std::env::temp_dir().join(unique);
    let home = root.join("home");
    let palette = root.join("cache").join("redku").join("colors.json");
    std::fs::create_dir_all(&home).expect("temp home");

    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_redku-palette-bridge"))
        .args([
            "-palette",
            palette.to_str().expect("utf8 palette path"),
            "-listen",
            &format!("127.0.0.1:{port}"),
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn bridge");
    let pid = child.id();
    let mut guard = ChildGuard(child);

    assert!(
        wait_healthy(port, Duration::from_secs(5)),
        "bridge never answered /healthz"
    );
    // Let the health-check connection thread finish before measuring.
    std::thread::sleep(Duration::from_millis(500));
    let before = voluntary_switches(pid);
    std::thread::sleep(Duration::from_secs(3));
    let after = voluntary_switches(pid);
    let delta = after - before;
    assert!(
        delta <= 15,
        "idle bridge took {delta} voluntary context switches in 3s \
         (limit 15, about 5/s); loops are slicing on a timeout"
    );

    // SIGTERM must still shut the blocked loops down promptly, exit 0.
    let t0 = Instant::now();
    let rc = unsafe { kill(pid as i32, SIGTERM) };
    assert_eq!(rc, 0, "kill(SIGTERM) failed");
    let status = loop {
        if let Some(status) = guard.0.try_wait().expect("try_wait") {
            break status;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "bridge did not exit within 5s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        status.success(),
        "SIGTERM exit status {status}, want success (0), in {:?}",
        t0.elapsed()
    );
}
