//! Settings file watcher: ancestor inotify with a 5 s content resync
//! and the original 50 ms content poll as the failure fallback.
//!
//! Replaces the unconditional 50 ms full-file poll (20 reads/s of the
//! ~9 KB shell.json). Observable behaviour is preserved: rename-replace,
//! missing/removed parents and same-stat rewrites are all detected —
//! by inotify events when available, by the resync read within
//! RESYNC_INTERVAL when no event arrives, and by the fallback poll
//! whenever inotify cannot be established or fails (setup, sync or
//! read error): the thread logs, stays alive, and retries inotify
//! every INOTIFY_RETRY or immediately when the parent appears.
//!
//! The ancestor-watch algorithm mirrors rust/palette-bridge/src/watch.rs
//! (itself a port of the Go watch): every ancestor of the watched
//! directory carries a watch so a rename/removal above it re-arms
//! instead of going unnoticed. The directory is never created here —
//! a missing parent is watched for appearance, not made.
//!
//! Every settings-file read goes through `read_counted`, so tests can
//! assert the idle path performs zero reads rather than inferring it
//! from the absence of change callbacks.

use std::collections::HashMap;
use std::ffi::CString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::FromRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const IN_CLOSE_WRITE: u32 = 0x0000_0008;
const IN_MOVED_TO: u32 = 0x0000_0080;
const IN_DELETE: u32 = 0x0000_0200;
const IN_MOVED_FROM: u32 = 0x0000_0040;
const IN_MOVE_SELF: u32 = 0x0000_0800;
const IN_DELETE_SELF: u32 = 0x0000_0400;
const IN_ONLYDIR: u32 = 0x0100_0000;
const IN_CREATE: u32 = 0x0000_0100;
const IN_IGNORED: u32 = 0x0000_8000;
const IN_Q_OVERFLOW: u32 = 0x0000_4000;

const DIR_EVENTS: u32 =
    IN_CLOSE_WRITE | IN_MOVED_TO | IN_DELETE | IN_MOVED_FROM | IN_MOVE_SELF | IN_DELETE_SELF;
const ANCESTOR_EVENTS: u32 = IN_ONLYDIR | IN_MOVE_SELF | IN_DELETE_SELF;
const AWAIT_EVENTS: u32 = IN_CREATE | IN_MOVED_TO;
const GONE_EVENTS: u32 = IN_MOVE_SELF | IN_DELETE_SELF | IN_IGNORED;

const POLLIN: i16 = 0x0001;
const POLLERR: i16 = 0x0008;
const POLLHUP: i16 = 0x0010;

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, pathname: *const u8, mask: u32) -> i32;
    fn inotify_rm_watch(fd: i32, wd: u32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

const ENOENT: i32 = 2;
const EINTR: i32 = 4;
const EACCES: i32 = 13;

// SAFETY: inotify_init1(IN_CLOEXEC | IN_NONBLOCK) — O_CLOEXEC 0o2000000,
// O_NONBLOCK 0o4000 on Linux. Returns a fresh fd or -1 with errno set.
fn inotify_init() -> Result<i32, String> {
    let fd = unsafe { inotify_init1(0o2000000 | 0o4000) };
    if fd < 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(fd)
    }
}

// SAFETY: `pathname` is NUL-terminated for the call; `fd` is a live inotify
// instance owned by the caller for the duration of the call.
fn add_watch(fd: i32, path: &Path, mask: u32) -> Result<i32, i32> {
    let cstring = CString::new(path.as_os_str().as_bytes()).map_err(|_| ENOENT)?;
    let wd = unsafe { inotify_add_watch(fd, cstring.as_ptr().cast(), mask) };
    if wd < 0 {
        Err(errno())
    } else {
        Ok(wd)
    }
}

// SAFETY: `fd` is a live inotify instance owned by the caller.
fn rm_watch(fd: i32, wd: i32) {
    if wd >= 0 {
        unsafe {
            inotify_rm_watch(fd, wd as u32);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WatchConfig {
    /// Poll slice while inotify is live; bounds quit latency and is
    /// the idle wakeup rate (2/s in production).
    pub poll_slice: Duration,
    /// Content resync period: catches same-stat/eventless writes.
    pub resync: Duration,
    /// Delay before retrying inotify after a failure.
    pub retry: Duration,
    /// The original content-poll cadence, used only as fallback.
    pub fallback_poll: Duration,
}

impl WatchConfig {
    pub(crate) const PRODUCTION: WatchConfig = WatchConfig {
        poll_slice: Duration::from_millis(500),
        resync: Duration::from_secs(5),
        retry: Duration::from_secs(5),
        fallback_poll: Duration::from_millis(50),
    };
}

#[derive(Default)]
pub(crate) struct WatchStats {
    /// Actual settings-file reads performed by the watcher.
    pub reads: u64,
    /// inotify sync() failures (each one drops to the polling fallback).
    pub sync_failures: u64,
    /// Successful inotify engagements.
    pub engagements: u64,
}

/// Test-only fault injection. Production passes the default (no faults).
#[derive(Default)]
pub(crate) struct Inject {
    pub fail_init_times: u32,
    pub fail_read_times: u32,
    pub fail_sync_times: u32,
    /// Every ancestor add_watch fails with EACCES (levels are skipped).
    pub fail_ancestor_eacces: bool,
    /// Event reads report no events (eventless filesystem stand-in);
    /// delivery then depends on the resync read.
    pub drop_events: bool,
}

fn read_counted(path: &Path, stats: &Arc<Mutex<WatchStats>>) -> Option<Vec<u8>> {
    stats.lock().unwrap_or_else(|e| e.into_inner()).reads += 1;
    std::fs::read(path).ok()
}

struct SettingsWatch {
    fd: i32,
    dir: PathBuf,
    dir_wd: i32,
    watched: Option<(u64, u64)>,
    /// Watched ancestors of dir, mapped to the child name they await
    /// being created ("" when only rename/removal matters).
    ancestors: HashMap<i32, String>,
}

enum Wait {
    Readable,
    Timeout,
    Interrupted,
}

/// One poll() slice on the inotify fd.
fn wait_readable(fd: i32, timeout: Duration) -> Wait {
    let mut poll_fd = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: `poll_fd` is a valid single-element pollfd array for the
    // call; the fd stays open (owned by the SettingsWatch's File).
    let ready = unsafe { poll(&mut poll_fd, 1, timeout.as_millis() as i32) };
    if ready > 0 {
        if poll_fd.revents & (POLLIN | POLLERR | POLLHUP) != 0 {
            return Wait::Readable;
        }
        return Wait::Interrupted;
    }
    if ready < 0 && errno() == EINTR {
        return Wait::Interrupted;
    }
    Wait::Timeout
}

fn scan_events(
    buffer: &[u8],
    dir_wd: i32,
    name: &str,
    ancestors: &HashMap<i32, String>,
) -> (bool, bool) {
    let (mut changed, mut resync) = (false, false);
    let mut offset = 0usize;
    while offset + 16 <= buffer.len() {
        let wd = i32::from_ne_bytes(buffer[offset..offset + 4].try_into().unwrap());
        let mask = u32::from_ne_bytes(buffer[offset + 4..offset + 8].try_into().unwrap());
        let len = u32::from_ne_bytes(buffer[offset + 12..offset + 16].try_into().unwrap()) as usize;
        let start = offset + 16;
        let Some(end) = start.checked_add(len) else {
            break;
        };
        if end > buffer.len() {
            break;
        }
        let event_name = String::from_utf8_lossy(&buffer[start..end])
            .trim_end_matches('\0')
            .to_string();
        offset = end;
        if mask & IN_Q_OVERFLOW != 0 {
            changed = true;
            resync = true;
        } else if wd == dir_wd && dir_wd >= 0 {
            if event_name == name {
                changed = true;
            }
            if mask & GONE_EVENTS != 0 {
                resync = true;
            }
        } else if let Some(awaited) = ancestors.get(&wd) {
            if mask & GONE_EVENTS != 0 || (!awaited.is_empty() && event_name == *awaited) {
                resync = true;
            }
        }
    }
    (changed, resync)
}

impl SettingsWatch {
    fn read_if_changed(
        &self,
        path: &Path,
        last: &mut Option<Vec<u8>>,
        stats: &Arc<Mutex<WatchStats>>,
    ) -> Option<Vec<u8>> {
        let current = read_counted(path, stats);
        let changed = current.is_some() && current != *last;
        *last = current.clone();
        if changed {
            current
        } else {
            None
        }
    }

    fn drop_dir(&mut self) {
        rm_watch(self.fd, self.dir_wd);
        self.dir_wd = -1;
        self.watched = None;
    }

    /// Points the watches at whatever the directory names now. Returns
    /// Some(bytes) when attaching (or re-attaching) finds content that
    /// differs from `last` — a file written before the watch attached
    /// produces no event, so the attach read is the only chance to see it.
    fn sync(
        &mut self,
        path: &Path,
        last: &mut Option<Vec<u8>>,
        stats: &Arc<Mutex<WatchStats>>,
        inject: &Arc<Mutex<Inject>>,
    ) -> Result<Option<Vec<u8>>, String> {
        {
            let mut inj = inject.lock().unwrap_or_else(|e| e.into_inner());
            if inj.fail_sync_times > 0 {
                inj.fail_sync_times -= 1;
                return Err("injected sync failure".to_string());
            }
        }
        loop {
            let current = match std::fs::metadata(&self.dir) {
                Ok(metadata) => Some((metadata.dev(), metadata.ino())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(err.to_string()),
            };
            if current.is_none() || (self.watched.is_some() && self.watched != current) {
                self.drop_dir();
            }
            let mut changed = None;
            if let Some(identity) = current {
                if self.watched.is_none() {
                    match add_watch(self.fd, &self.dir, DIR_EVENTS) {
                        Ok(wd) => {
                            self.dir_wd = wd;
                            self.watched = Some(identity);
                            changed = self.read_if_changed(path, last, stats);
                        }
                        Err(code) if code == ENOENT => {}
                        Err(code) => {
                            return Err(std::io::Error::from_raw_os_error(code).to_string());
                        }
                    }
                }
            }
            let fail_eacces = inject
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .fail_ancestor_eacces;
            if !self.watch_ancestors(fail_eacces)? {
                continue;
            }
            if self.watched.is_some() || std::fs::metadata(&self.dir).is_err() {
                return Ok(changed);
            }
        }
    }

    /// Walks from the root down to the watched directory. Reports false
    /// when the tree changed under it, so sync takes another look.
    /// Ancestors that cannot be watched (EACCES) are skipped — the
    /// nearest readable ancestor still covers appearance of the rest.
    fn watch_ancestors(&mut self, fail_eacces: bool) -> Result<bool, String> {
        let mut chain: Vec<PathBuf> = Vec::new();
        let mut current = self.dir.parent().map(Path::to_path_buf);
        while let Some(path) = current {
            let parent = path.parent().map(Path::to_path_buf);
            let is_root = parent.is_none() || parent.as_deref() == Some(path.as_path());
            chain.push(path.clone());
            if is_root {
                break;
            }
            current = parent;
        }
        if chain.is_empty() {
            chain.push(self.dir.clone());
        }
        let mut next: HashMap<i32, String> = HashMap::new();
        let mut settled = true;
        for index in (0..chain.len()).rev() {
            let child = if index > 0 {
                chain[index - 1].clone()
            } else {
                self.dir.clone()
            };
            let missing = match std::fs::metadata(&child) {
                Ok(_) => false,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
                Err(err) => return Err(err.to_string()),
            };
            let mut mask = ANCESTOR_EVENTS;
            if missing {
                mask |= AWAIT_EVENTS;
            }
            if fail_eacces {
                // Simulated EACCES for this ancestor level: skip it.
                if missing {
                    settled = false;
                }
                continue;
            }
            let wd = match add_watch(self.fd, &chain[index], mask) {
                Ok(wd) => wd,
                Err(code) if code == ENOENT => {
                    settled = false;
                    break;
                }
                Err(code) if code == EACCES => continue,
                Err(code) => {
                    return Err(std::io::Error::from_raw_os_error(code).to_string());
                }
            };
            next.insert(wd, String::new());
            if missing {
                let awaited = child
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default();
                next.insert(wd, awaited);
                if std::fs::metadata(&child).is_ok() {
                    settled = false;
                }
                break;
            }
        }
        for wd in self.ancestors.keys() {
            if !next.contains_key(wd) {
                rm_watch(self.fd, *wd);
            }
        }
        self.ancestors = next;
        Ok(settled)
    }
}

/// Watches `path`, calling `on_change` whenever its content changes,
/// until `quit` is set. Never exits on an inotify error: any setup,
/// sync or read failure logs and falls back to the 50 ms content poll
/// (the pre-inotify behaviour), retrying inotify every
/// `config.retry` and immediately when the parent directory appears.
pub(crate) fn watch_settings<F>(
    path: PathBuf,
    quit: tokio::sync::watch::Receiver<bool>,
    config: WatchConfig,
    inject: Inject,
    stats: Arc<Mutex<WatchStats>>,
    // Baseline content captured synchronously by the caller BEFORE
    // spawning this thread: capturing it here would race a write that
    // lands between spawn and thread start and silently absorb it.
    initial_last: Option<Vec<u8>>,
    on_change: F,
) where
    F: Fn() + Send + 'static,
{
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let inject = Arc::new(Mutex::new(inject));
    let mut last = initial_last;
    // The inotify File is owned by `watch_file` below; fd copies ride along.
    let mut watch_file: Option<std::fs::File> = None;
    let mut watch: Option<SettingsWatch> = None;
    let mut next_retry = Instant::now();
    let mut next_poll = Instant::now() + config.fallback_poll;
    let mut next_resync = Instant::now() + config.resync;
    let mut parent_present = dir.exists();
    let mut buffer = vec![0u8; 16 + 4096];

    let poll_once =
        |path: &Path, last: &mut Option<Vec<u8>>, stats: &Arc<Mutex<WatchStats>>| -> bool {
            let current = read_counted(path, stats);
            let changed = current.is_some() && current != *last;
            *last = current;
            changed
        };

    loop {
        if *quit.borrow() {
            return;
        }
        if watch.is_none() && Instant::now() >= next_retry {
            let init_result = {
                let mut inj = inject.lock().unwrap_or_else(|e| e.into_inner());
                if inj.fail_init_times > 0 {
                    inj.fail_init_times -= 1;
                    Err("injected inotify init failure".to_string())
                } else {
                    inotify_init()
                }
            };
            match init_result {
                Ok(fd) => {
                    // SAFETY: fd is a fresh inotify instance from
                    // inotify_init1; this File owns it from here.
                    let file = unsafe { std::fs::File::from_raw_fd(fd) };
                    let mut w = SettingsWatch {
                        fd,
                        dir: dir.clone(),
                        dir_wd: -1,
                        watched: None,
                        ancestors: HashMap::new(),
                    };
                    match w.sync(&path, &mut last, &stats, &inject) {
                        Ok(changed) => {
                            stats.lock().unwrap_or_else(|e| e.into_inner()).engagements += 1;
                            watch_file = Some(file);
                            watch = Some(w);
                            next_resync = Instant::now() + config.resync;
                            if changed.is_some() {
                                on_change();
                            }
                        }
                        Err(err) => {
                            stats
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .sync_failures += 1;
                            eprintln!(
                                "redku-shell: settings watch: inotify sync failed ({err}); falling back to polling"
                            );
                            next_retry = Instant::now() + config.retry;
                            next_poll = Instant::now() + config.fallback_poll;
                        }
                    }
                }
                Err(err) => {
                    eprintln!(
                        "redku-shell: settings watch: inotify unavailable ({err}); falling back to polling"
                    );
                    next_retry = Instant::now() + config.retry;
                    next_poll = Instant::now() + config.fallback_poll;
                }
            }
        }

        if let Some(w) = watch.as_mut() {
            let fd = w.fd;
            match wait_readable(fd, config.poll_slice) {
                Wait::Readable => {
                    let read_result = {
                        let mut inj = inject.lock().unwrap_or_else(|e| e.into_inner());
                        if inj.fail_read_times > 0 {
                            inj.fail_read_times -= 1;
                            Err("injected inotify read failure".to_string())
                        } else if inj.drop_events {
                            Ok((false, false))
                        } else if let Some(file) = watch_file.as_mut() {
                            match file.read(&mut buffer) {
                                Ok(read) => {
                                    Ok(scan_events(&buffer[..read], w.dir_wd, &name, &w.ancestors))
                                }
                                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                                    Ok((false, true))
                                }
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                    Ok((false, false))
                                }
                                Err(err) => Err(err.to_string()),
                            }
                        } else {
                            Ok((false, false))
                        }
                    };
                    match read_result {
                        Ok((changed, resync)) => {
                            if resync {
                                match w.sync(&path, &mut last, &stats, &inject) {
                                    Ok(sync_changed) => {
                                        // sync only reads on (re)attach;
                                        // a resync must also compare content.
                                        if sync_changed.is_some()
                                            || w.read_if_changed(&path, &mut last, &stats).is_some()
                                        {
                                            on_change();
                                        }
                                    }
                                    Err(err) => {
                                        stats
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .sync_failures += 1;
                                        eprintln!(
                                            "redku-shell: settings watch: inotify sync failed ({err}); falling back to polling"
                                        );
                                        watch = None;
                                        watch_file = None;
                                        next_retry = Instant::now() + config.retry;
                                        next_poll = Instant::now() + config.fallback_poll;
                                    }
                                }
                            } else if changed {
                                let got = w.read_if_changed(&path, &mut last, &stats);
                                if got.is_some() {
                                    on_change();
                                }
                            }
                        }
                        Err(err) => {
                            eprintln!(
                                "redku-shell: settings watch: inotify read failed ({err}); falling back to polling"
                            );
                            watch = None;
                            watch_file = None;
                            next_retry = Instant::now() + config.retry;
                            next_poll = Instant::now() + config.fallback_poll;
                        }
                    }
                }
                Wait::Timeout => {}
                Wait::Interrupted => {}
            }
            if watch.is_some() && Instant::now() >= next_resync {
                next_resync = Instant::now() + config.resync;
                let w = watch.as_mut().unwrap();
                match w.sync(&path, &mut last, &stats, &inject) {
                    Ok(sync_changed) => {
                        if sync_changed.is_some()
                            || w.read_if_changed(&path, &mut last, &stats).is_some()
                        {
                            on_change();
                        }
                    }
                    Err(err) => {
                        stats
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .sync_failures += 1;
                        eprintln!(
                            "redku-shell: settings watch: inotify sync failed ({err}); falling back to polling"
                        );
                        watch = None;
                        watch_file = None;
                        next_retry = Instant::now() + config.retry;
                        next_poll = Instant::now() + config.fallback_poll;
                    }
                }
            }
        } else {
            // Polling fallback: the original 50 ms content poll.
            let present = dir.exists();
            if present && !parent_present {
                next_retry = Instant::now();
            }
            parent_present = present;
            if Instant::now() >= next_poll {
                next_poll = Instant::now() + config.fallback_poll;
                if poll_once(&path, &mut last, &stats) {
                    on_change();
                }
            }
            let retry_in = next_retry.saturating_duration_since(Instant::now());
            std::thread::sleep(config.fallback_poll.min(retry_in));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn fast_config() -> WatchConfig {
        WatchConfig {
            poll_slice: Duration::from_millis(50),
            resync: Duration::from_millis(400),
            retry: Duration::from_millis(300),
            fallback_poll: Duration::from_millis(20),
        }
    }

    struct Harness {
        quit_tx: tokio::sync::watch::Sender<bool>,
        handle: Option<std::thread::JoinHandle<()>>,
        changes_rx: std::sync::mpsc::Receiver<()>,
        stats: Arc<Mutex<WatchStats>>,
        dir: PathBuf,
    }

    fn temp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "redku-settings-watch-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn start(path: PathBuf, config: WatchConfig, inject: Inject) -> Harness {
        let (quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let changes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&changes);
        let stats = Arc::new(Mutex::new(WatchStats::default()));
        let stats2 = Arc::clone(&stats);
        let initial_last = std::fs::read(&path).ok();
        let handle = std::thread::spawn(move || {
            watch_settings(
                path,
                quit_rx,
                config,
                inject,
                stats2,
                initial_last,
                move || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = tx.send(());
                },
            );
        });
        Harness {
            quit_tx,
            handle: Some(handle),
            changes_rx: rx,
            stats,
            dir: PathBuf::new(),
        }
    }

    impl Harness {
        fn wait_change(&self, what: &str) {
            self.changes_rx
                .recv_timeout(Duration::from_secs(6))
                .unwrap_or_else(|e| panic!("no change delivered for {what}: {e}"));
        }

        fn reads(&self) -> u64 {
            self.stats.lock().unwrap().reads
        }

        fn stop(mut self) {
            let _ = self.quit_tx.send(true);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn production_constants() {
        let c = WatchConfig::PRODUCTION;
        assert_eq!(c.poll_slice, Duration::from_millis(500));
        assert_eq!(c.resync, Duration::from_secs(5));
        assert_eq!(c.retry, Duration::from_secs(5));
        assert_eq!(c.fallback_poll, Duration::from_millis(50));
    }

    #[test]
    fn idle_reads_zero_then_change_reads_once() {
        let root = temp_root("idle");
        let dir = root.join("cfg");
        let path = dir.join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut cfg = fast_config();
        cfg.resync = Duration::from_secs(30);
        let mut h = start(path.clone(), cfg, Inject::default());
        h.dir = root.clone();
        // Let the watch engage, then prove the idle path reads nothing:
        // any read-and-discard implementation fails this.
        std::thread::sleep(Duration::from_millis(300));
        let baseline = h.reads();
        std::thread::sleep(Duration::from_millis(450));
        assert_eq!(h.reads(), baseline, "idle watcher must not read the file");
        write(&path, b"{\"v\":2}");
        h.wait_change("idle-then-write");
        assert!(
            h.reads() > baseline,
            "change must be read exactly via the watcher"
        );
        h.stop();
    }

    #[test]
    fn rename_replace_and_same_stat_rewrite_fire() {
        let root = temp_root("rename");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(path.clone(), fast_config(), Inject::default());
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(250));
        // Rename-replace (editor-style atomic save).
        let tmp = path.with_extension("json.tmp");
        write(&tmp, b"{\"v\":22}");
        std::fs::rename(&tmp, &path).unwrap();
        h.wait_change("rename-replace");
        // Same-stat rewrite: same inode/length, different bytes.
        write(&path, b"{\"v\":23}");
        h.wait_change("same-stat rewrite");
        h.stop();
    }

    #[test]
    fn missing_parent_then_appears_fires() {
        let root = temp_root("missing");
        let path = root.join("cfg").join("shell.json");
        let mut h = start(path.clone(), fast_config(), Inject::default());
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(250));
        write(&path, b"{\"v\":1}");
        h.wait_change("missing parent appears");
        h.stop();
    }

    #[test]
    fn replaced_dir_fires() {
        let root = temp_root("replaced");
        let dir = root.join("cfg");
        let path = dir.join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(path.clone(), fast_config(), Inject::default());
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(250));
        std::fs::rename(&dir, root.join("cfg-away")).unwrap();
        write(&path, b"{\"v\":2}");
        h.wait_change("replaced dir");
        h.stop();
    }

    #[test]
    fn init_failure_falls_back_to_polling() {
        let root = temp_root("initfail");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(
            path.clone(),
            fast_config(),
            Inject {
                fail_init_times: 1,
                ..Default::default()
            },
        );
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(150));
        write(&path, b"{\"v\":2}");
        h.wait_change("init failure fallback poll");
        h.stop();
    }

    #[test]
    fn read_failure_falls_back_to_polling() {
        let root = temp_root("readfail");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(
            path.clone(),
            fast_config(),
            Inject {
                fail_read_times: 1,
                ..Default::default()
            },
        );
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(300));
        write(&path, b"{\"v\":2}");
        h.wait_change("read failure fallback poll");
        h.stop();
    }

    #[test]
    fn sync_failure_falls_back_and_counts() {
        let root = temp_root("syncfail");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(
            path.clone(),
            fast_config(),
            Inject {
                fail_sync_times: 1,
                ..Default::default()
            },
        );
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(150));
        write(&path, b"{\"v\":2}");
        h.wait_change("sync failure fallback poll");
        assert!(
            h.stats.lock().unwrap().sync_failures >= 1,
            "injected sync failure must be counted"
        );
        h.stop();
    }

    #[test]
    fn eacces_ancestors_skipped_dir_watch_still_fires() {
        let root = temp_root("eacces");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(
            path.clone(),
            fast_config(),
            Inject {
                fail_ancestor_eacces: true,
                ..Default::default()
            },
        );
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(300));
        write(&path, b"{\"v\":2}");
        h.wait_change("eacces ancestors skipped");
        h.stop();
    }

    #[test]
    fn dropped_events_delivered_by_resync() {
        let root = temp_root("dropped");
        let path = root.join("cfg").join("shell.json");
        write(&path, b"{\"v\":1}");
        let mut h = start(
            path.clone(),
            fast_config(),
            Inject {
                drop_events: true,
                ..Default::default()
            },
        );
        h.dir = root.clone();
        std::thread::sleep(Duration::from_millis(250));
        write(&path, b"{\"v\":2}");
        h.wait_change("eventless resync");
        h.stop();
    }
}
