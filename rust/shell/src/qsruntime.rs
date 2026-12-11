//! Quickshell runtime janitor (Go `qsruntime.go`): prune dead instance
//! directories under `$XDG_RUNTIME_DIR/quickshell/by-id` and cap live
//! instances' logs. Quickshell never removes a directory when an instance
//! ends, and one warning storm once filled 4 GiB of tmpfs here.
//!
//! `instance_alive` probes both lock families: quickshell takes a POSIX
//! record lock, which a plain flock probe cannot see. A stale directory
//! costs tmpfs; deleting a live one's `ipc.sock` costs the session.

use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::daemon::Daemon;
use crate::lifecycle::actions;

pub const QS_LOG_CAP: u64 = 32 << 20;
pub const QS_PRUNE_EVERY: Duration = Duration::from_secs(5 * 60);
pub const QS_INSTANCE_LOCK: &str = "instance.lock";

const F_SETLK: i32 = 6;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;
const SEEK_SET: i16 = 0;

#[repr(C)]
struct Flock {
    l_type: i16,
    l_whence: i16,
    l_start: i64,
    l_end: i64,
    l_pid: i32,
}

extern "C" {
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn flock(fd: i32, operation: i32) -> i32;
}

pub fn quickshell_runtime_dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("quickshell").join("by-id"),
        _ => PathBuf::new(),
    }
}

fn runtime_root() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join("quickshell"),
        _ => PathBuf::new(),
    }
}

/// Prunes dead instances and caps live logs under this session's runtime
/// dir. The `_in` form takes the roots explicitly for tests.
pub fn prune_quickshell_runtime() {
    let root = quickshell_runtime_dir();
    if root.as_os_str().is_empty() {
        return;
    }
    prune_quickshell_runtime_in(&root, &runtime_root());
}

pub fn prune_quickshell_runtime_in(by_id_root: &Path, runtime_dir: &Path) {
    let entries = match std::fs::read_dir(by_id_root) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }
        let dir = entry.path();
        if instance_alive(&dir.join(QS_INSTANCE_LOCK), runtime_dir) {
            for name in ["log.log", "log.qslog"] {
                cap_file(&dir.join(name));
            }
            continue;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    prune_quickshell_links_in(runtime_dir);
}

#[allow(dead_code)]
pub fn prune_quickshell_links() {
    let root = runtime_root();
    if root.as_os_str().is_empty() {
        return;
    }
    prune_quickshell_links_in(&root);
}

/// Quickshell indexes instances under by-pid/by-path/by-shell/vfs as links
/// into by-id and clears none of them; a link whose target is gone is
/// removed.
pub fn prune_quickshell_links_in(runtime_dir: &Path) {
    for index in ["by-pid", "by-path", "by-shell", "vfs"] {
        let dir = runtime_dir.join(index);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if std::fs::metadata(&path).is_err() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Whether a quickshell instance holding `lock` is still running.
pub fn instance_alive(lock: &Path, runtime_dir: &Path) -> bool {
    let file = match OpenOptions::new().read(true).write(true).open(lock) {
        Ok(file) => file,
        Err(_) => {
            // No lock to read: an instance mid-startup has not written one
            // yet, so a live process claiming the directory is proof.
            let dir = lock.parent().unwrap_or(Path::new(""));
            return pid_claims(dir, runtime_dir);
        }
    };
    // POSIX record lock first (quickshell's family).
    let mut rec = Flock {
        l_type: F_WRLCK,
        l_whence: SEEK_SET,
        l_start: 0,
        l_end: 0,
        l_pid: 0,
    };
    // SAFETY: flock is a plain kernel struct; fcntl writes only through the
    // pointer for the call's duration.
    let rc = unsafe { fcntl(file.as_raw_fd(), F_SETLK, &mut rec) };
    if rc != 0 {
        return true;
    }
    rec.l_type = F_UNLCK;
    // SAFETY: as above.
    unsafe {
        fcntl(file.as_raw_fd(), F_SETLK, &mut rec);
    }
    // BSD flock second, for instances that hold only that.
    // SAFETY: fd is the open lock file.
    let rc = unsafe { flock(file.as_raw_fd(), actions::LOCK_EX | actions::LOCK_NB) };
    if rc != 0 {
        return true;
    }
    // SAFETY: as above.
    unsafe {
        flock(file.as_raw_fd(), actions::LOCK_UN);
    }
    let dir = lock.parent().unwrap_or(Path::new(""));
    pid_claims(dir, runtime_dir)
}

/// Quickshell records each instance under by-pid as a symlink to its
/// directory, so a live process pointing here is proof of life even when
/// the lock cannot be read.
pub fn pid_claims(dir: &Path, runtime_dir: &Path) -> bool {
    let by_pid = runtime_dir.join("by-pid");
    let entries = match std::fs::read_dir(&by_pid) {
        Ok(entries) => entries,
        Err(_) => return false,
    };
    for entry in entries.flatten() {
        let pid: i32 = match entry.file_name().to_string_lossy().parse() {
            Ok(pid) => pid,
            Err(_) => continue,
        };
        let target = match std::fs::canonicalize(entry.path()) {
            Ok(target) => target,
            Err(_) => continue,
        };
        let wanted = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if target != wanted {
            continue;
        }
        if actions::signal_pid(pid as u32, 0) || process_exists(pid) {
            return true;
        }
    }
    false
}

fn process_exists(pid: i32) -> bool {
    // signal 0 via kill already covers EPERM as success in libc semantics
    // only when it returns 0; a foreign-owned pid returns EPERM (-1). Fall
    // back to /proc presence so an other-user claimant still counts.
    Path::new(&format!("/proc/{pid}")).exists()
}

pub fn cap_file(path: &Path) {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(_) => return,
    };
    if meta.len() <= QS_LOG_CAP {
        return;
    }
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_len(0);
    }
}

/// The janitor loop: prune once at startup, then every `QS_PRUNE_EVERY`.
pub fn spawn_runtime_janitor(daemon: &Daemon) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let mut quit = daemon.quit_receiver();
    tokio::spawn(async move {
        prune_quickshell_runtime();
        let mut ticker = tokio::time::interval(QS_PRUNE_EVERY);
        ticker.tick().await;
        loop {
            tokio::select! {
                changed = quit.changed() => {
                    if changed.is_ok() && *quit.borrow() {
                        return;
                    }
                }
                _ = ticker.tick() => prune_quickshell_runtime(),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    fn temp_runtime(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("redku-qs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Child-process lock holder, mirroring qsruntime_test.go's TestMain
    /// trick: re-exec the test binary with REDKU_TEST_HOLD_QS_LOCK set (and
    /// skip this test in the parent, where the env is unset). The holder
    /// takes a POSIX record lock — the family quickshell uses — which a
    /// same-process probe can never observe.
    #[test]
    fn lock_holder_child() {
        let path = match std::env::var("REDKU_TEST_HOLD_QS_LOCK") {
            Ok(path) if !path.is_empty() => path,
            _ => return,
        };
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .expect("open lock file");
        let mut rec = Flock {
            l_type: F_WRLCK,
            l_whence: SEEK_SET,
            l_start: 0,
            l_end: 0,
            l_pid: 0,
        };
        // SAFETY: kernel flock struct, call-duration pointer.
        let rc = unsafe { fcntl(file.as_raw_fd(), F_SETLK, &mut rec) };
        assert_eq!(rc, 0, "child could not take the record lock");
        println!("locked");
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_secs(60));
    }

    fn start_lock_holder(path: &Path) -> std::process::Child {
        let exe = std::env::current_exe().expect("test binary path");
        let mut child = std::process::Command::new(exe)
            .args(["lock_holder_child", "--nocapture"])
            .env("REDKU_TEST_HOLD_QS_LOCK", path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .expect("spawn lock holder");
        let stdout = child.stdout.take().expect("holder stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // The libtest harness prints its own lines first; read until
            // the holder announces the lock (or EOF).
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if line.contains("locked") {
                            break;
                        }
                    }
                }
            }
            let _ = tx.send(line);
        });
        let announced = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("lock holder never took the lock");
        assert!(announced.contains("locked"), "holder said: {announced}");
        child
    }

    fn kill_child(child: &mut std::process::Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn prune_keeps_instance_holding_record_lock() {
        let rt = temp_runtime("live");
        let root = rt.join("quickshell").join("by-id");
        let live = root.join("live");
        std::fs::create_dir_all(&live).unwrap();
        let mut holder = start_lock_holder(&live.join(QS_INSTANCE_LOCK));
        std::fs::write(live.join("ipc.sock"), b"").unwrap();
        std::fs::write(live.join("log.log"), vec![0u8; (QS_LOG_CAP + 1) as usize]).unwrap();
        std::fs::write(live.join("log.qslog"), b"keep").unwrap();

        prune_quickshell_runtime_in(&root, &rt.join("quickshell"));

        assert!(
            live.join("ipc.sock").exists(),
            "a live instance keeps its socket"
        );
        assert_eq!(std::fs::metadata(live.join("log.log")).unwrap().len(), 0);
        assert_eq!(std::fs::read(live.join("log.qslog")).unwrap(), b"keep");
        kill_child(&mut holder);
        let _ = std::fs::remove_dir_all(&rt);
    }

    #[test]
    fn prune_removes_instance_nobody_holds() {
        let rt = temp_runtime("dead");
        let root = rt.join("quickshell").join("by-id");
        let dead = root.join("dead");
        std::fs::create_dir_all(&dead).unwrap();
        std::fs::write(dead.join(QS_INSTANCE_LOCK), b"").unwrap();
        std::fs::write(dead.join("log.log"), b"x").unwrap();

        prune_quickshell_runtime_in(&root, &rt.join("quickshell"));

        assert!(!dead.exists(), "a dead instance dir must be removed");
        let _ = std::fs::remove_dir_all(&rt);
    }

    #[test]
    fn prune_keeps_starting_instance_a_live_pid_claims() {
        let rt = temp_runtime("starting");
        let qs = rt.join("quickshell");
        let starting = qs.join("by-id").join("starting");
        let by_pid = qs.join("by-pid");
        std::fs::create_dir_all(&starting).unwrap();
        std::fs::create_dir_all(&by_pid).unwrap();
        std::os::unix::fs::symlink(&starting, by_pid.join(std::process::id().to_string())).unwrap();

        prune_quickshell_runtime_in(&qs.join("by-id"), &qs);

        assert!(
            starting.exists(),
            "a claimed instance must survive a missing lock file"
        );
        let _ = std::fs::remove_dir_all(&rt);
    }

    #[test]
    fn prune_clears_dangling_index_links() {
        let rt = temp_runtime("links");
        let qs = rt.join("quickshell");
        let root = qs.join("by-id");
        let live = root.join("live");
        std::fs::create_dir_all(&live).unwrap();
        let mut holder = start_lock_holder(&live.join(QS_INSTANCE_LOCK));
        let by_pid = qs.join("by-pid");
        std::fs::create_dir_all(&by_pid).unwrap();
        let stale = by_pid.join("4242");
        std::os::unix::fs::symlink(root.join("gone"), &stale).unwrap();
        let kept = by_pid.join("4243");
        std::os::unix::fs::symlink(&live, &kept).unwrap();

        prune_quickshell_runtime_in(&root, &qs);

        assert!(
            !stale.symlink_metadata().is_ok(),
            "a link to a gone instance must be removed"
        );
        assert!(
            kept.symlink_metadata().is_ok(),
            "a link to a live instance must be left alone"
        );
        kill_child(&mut holder);
        let _ = std::fs::remove_dir_all(&rt);
    }
}
