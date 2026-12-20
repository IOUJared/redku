//! inotify watching of the palette and preferences files, ported from
//! `ryoku/palette-bridge/watch.go` including its ancestor-watch recovery:
//! every ancestor of the watched directory carries a watch, so a rename or
//! removal anywhere above it raises an event instead of going unnoticed.
//!
//! The syscall surface is declared directly (the Go module is stdlib-only
//! and leans on `syscall.Inotify*`); there is no safe std inotify, so the
//! raw calls are isolated in this file behind the same `sync` logic.

use std::collections::HashMap;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
/// Events cover every path change; the timeout only bounds a missed one.
const RESYNC_INTERVAL: Duration = Duration::from_secs(60);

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
    fn pipe2(fds: *mut i32, flags: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn write(fd: i32, buf: *const std::ffi::c_void, len: usize) -> isize;
}

/// Shutdown signal shared by the watcher and accept loops: an atomic flag
/// for state checks plus a self-pipe so a blocked `poll` wakes at once
/// instead of on a short slicing timeout. `request` only stores the flag
/// and writes one byte, so it is safe to call from a signal handler.
pub struct Stop {
    flag: AtomicBool,
    wake_read: i32,
    wake_write: i32,
}

impl Stop {
    pub fn new() -> std::io::Result<Stop> {
        // SAFETY: `fds` is a valid two-element array for the call.
        // O_CLOEXEC (0o2000000) keeps both ends out of any exec'd child;
        // O_NONBLOCK (0o4000) makes the signal-handler write fail instead
        // of blocking if the pipe is ever full. The read end is only
        // ever polled, never read, so nonblocking reads change nothing.
        let mut fds = [-1i32; 2];
        if unsafe { pipe2(fds.as_mut_ptr(), 0o2004000) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Stop {
            flag: AtomicBool::new(false),
            wake_read: fds[0],
            wake_write: fds[1],
        })
    }

    pub fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
        // SAFETY: `wake_write` is a live pipe fd owned by this Stop and
        // is O_NONBLOCK, so even a full pipe only makes the write fail
        // (EAGAIN) instead of blocking the signal handler. The flag is
        // set and every loop also checks it at the top.
        let byte = [1u8; 1];
        unsafe {
            write(self.wake_write, byte.as_ptr().cast::<std::ffi::c_void>(), 1);
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Read end of the wake pipe, for inclusion in a `poll` set.
    pub(crate) fn wake_fd(&self) -> i32 {
        self.wake_read
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: both fds are owned by this Stop and closed exactly once.
        unsafe {
            close(self.wake_read);
            close(self.wake_write);
        }
    }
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
    let cstring = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::from_raw_os_error(2)
            .raw_os_error()
            .unwrap_or(2)
    })?;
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

struct PaletteWatch<R> {
    fd: i32,
    dir: PathBuf,
    dir_wd: i32,
    watched: Option<(u64, u64)>,
    /// Watched ancestors of dir, each mapped to the child name it waits to
    /// see created, or "" when only its own rename/removal matters.
    ancestors: HashMap<i32, String>,
    reload: R,
}

/// Watches `path`, calling `reload` whenever it may have changed, until
/// `stop` is set. Reload errors are logged and the last valid value stands.
pub fn watch_palette<R>(path: &Path, stop: &Stop, reload: R) -> Result<(), String>
where
    R: FnMut() -> Result<(), String>,
{
    let fd = inotify_init()?;
    // Owns the fd from here; closed on drop.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let dir = path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));
    std::fs::DirBuilder::new()
        .mode(0o755)
        .recursive(true)
        .create(&dir)
        .map_err(|err| err.to_string())?;
    let mut watch = PaletteWatch {
        fd,
        dir,
        dir_wd: -1,
        watched: None,
        ancestors: HashMap::new(),
        reload,
    };
    watch.sync()?;
    let mut buffer = vec![0u8; 16 + 4096];
    'outer: loop {
        if stop.is_stopped() {
            return Ok(());
        }
        match wait_readable(&file, stop, RESYNC_INTERVAL) {
            WaitOutcome::Stopped => return Ok(()),
            WaitOutcome::Timeout | WaitOutcome::Interrupted => {
                watch.sync()?;
                continue;
            }
            WaitOutcome::Readable => {}
        }
        let read = match file.read(&mut buffer) {
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                watch.sync()?;
                continue;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(err) => return Err(err.to_string()),
        };
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (changed, resync) = scan_events(&buffer[..read], watch.dir_wd, &name, &watch.ancestors);
        if resync {
            watch.sync()?;
        }
        if changed {
            watch.read();
        }
        if stop.is_stopped() {
            break 'outer;
        }
    }
    Ok(())
}

enum WaitOutcome {
    Readable,
    Timeout,
    Interrupted,
    Stopped,
}

/// Polls the inotify fd until the resync deadline or a stop request; the
/// stop self-pipe is in the poll set, so one poll blocks for the whole
/// interval instead of waking every slice to re-check the flag.
fn wait_readable(file: &std::fs::File, stop: &Stop, timeout: Duration) -> WaitOutcome {
    let deadline = Instant::now() + timeout;
    let mut poll_fds = [
        PollFd {
            fd: file.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: stop.wake_fd(),
            events: POLLIN,
            revents: 0,
        },
    ];
    loop {
        if stop.is_stopped() {
            return WaitOutcome::Stopped;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return WaitOutcome::Timeout;
        }
        poll_fds[0].revents = 0;
        poll_fds[1].revents = 0;
        // SAFETY: `poll_fds` is a valid two-element pollfd array for the
        // call; both fds stay open (owned by `file` and `stop`) throughout.
        let ready = unsafe { poll(poll_fds.as_mut_ptr(), 2, remaining.as_millis() as i32) };
        if ready > 0 {
            if poll_fds[1].revents & (POLLIN | POLLERR | POLLHUP) != 0 {
                return WaitOutcome::Stopped;
            }
            if poll_fds[0].revents & (POLLIN | POLLERR | POLLHUP) != 0 {
                return WaitOutcome::Readable;
            }
            continue;
        }
        if ready < 0 {
            let err = errno();
            if err == EINTR {
                return WaitOutcome::Interrupted;
            }
            if err != 0 {
                // Nothing sensible to do but resync, as on a read deadline.
                return WaitOutcome::Interrupted;
            }
        }
    }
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
        } else if wd == dir_wd {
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

impl<R> PaletteWatch<R>
where
    R: FnMut() -> Result<(), String>,
{
    fn read(&mut self) {
        if let Err(err) = (self.reload)() {
            let _ = writeln!(std::io::stderr(), "palette update ignored: {err}");
        }
    }

    /// Points the watches at whatever the path names now: the watched
    /// directory when it exists, and every ancestor so a rename or removal
    /// anywhere above it raises an event instead of going unnoticed.
    fn sync(&mut self) -> Result<(), String> {
        loop {
            let current = match std::fs::metadata(&self.dir) {
                Ok(metadata) => Some((metadata.dev(), metadata.ino())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(err.to_string()),
            };
            if current.is_none() || (self.watched.is_some() && self.watched != current) {
                self.drop_dir();
            }
            if let Some(identity) = current {
                if self.watched.is_none() {
                    match add_watch(self.fd, &self.dir, DIR_EVENTS) {
                        Ok(wd) => {
                            self.dir_wd = wd;
                            self.watched = Some(identity);
                            // A file written before the watch attached
                            // produces no event.
                            self.read();
                        }
                        Err(code) if code == ENOENT => {}
                        Err(code) => {
                            return Err(std::io::Error::from_raw_os_error(code).to_string())
                        }
                    }
                }
            }
            if !self.watch_ancestors()? {
                continue;
            }
            // The directory may have appeared after the stat above but
            // before the ancestors were walked, which left nothing waiting
            // for it.
            if self.watched.is_some() || std::fs::metadata(&self.dir).is_err() {
                return Ok(());
            }
        }
    }

    fn drop_dir(&mut self) {
        rm_watch(self.fd, self.dir_wd);
        self.dir_wd = -1;
        self.watched = None;
    }

    /// Walks from the root down to the watched directory. Reports false
    /// when the tree changed under it, so sync takes another look.
    fn watch_ancestors(&mut self) -> Result<bool, String> {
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
                // Created between the stat and the watch: no event will
                // say so.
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

#[cfg(test)]
mod tests {
    use super::{watch_palette, Stop};
    use crate::hub::{PaletteHub, SnapshotSource};
    use crate::test_support;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const PALETTE_ONE: &[u8] =
        br##"{"primary":"#111111","surface":"#112233","onSurface":"#ffffff"}"##;
    const PALETTE_TWO: &[u8] =
        br##"{"primary":"#222222","surface":"#112233","onSurface":"#ffffff"}"##;
    const PALETTE_THREE: &[u8] =
        br##"{"primary":"#333333","surface":"#112233","onSurface":"#ffffff"}"##;

    struct Watcher {
        stop: Arc<Stop>,
        handle: Option<std::thread::JoinHandle<Result<(), String>>>,
    }

    fn start_watcher(path: &Path, hub: Arc<PaletteHub>) -> Watcher {
        let stop = Arc::new(Stop::new().expect("stop pipe"));
        let flag = Arc::clone(&stop);
        let owned = path.to_path_buf();
        let reloaded = owned.clone();
        let handle = std::thread::spawn(move || {
            watch_palette(&owned, &flag, move || hub.read_file(&reloaded))
        });
        Watcher {
            stop,
            handle: Some(handle),
        }
    }

    impl Watcher {
        fn finish(mut self) {
            self.stop.request();
            let handle = self.handle.take().expect("watcher handle");
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => panic!("watcher stopped: {err}"),
                Err(_) => panic!("watcher thread panicked"),
            }
        }
    }

    fn wait_palette(hub: &PaletteHub, want: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if hub.snapshot().data == want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "palette = {:?}, want {:?}",
                String::from_utf8_lossy(&hub.snapshot().data),
                String::from_utf8_lossy(want)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn stop_request_wakes_a_blocked_poll_promptly() {
        use super::{PollFd, POLLIN};
        let stop = Arc::new(Stop::new().expect("stop pipe"));
        let (tx, rx) = std::sync::mpsc::channel();
        let flag = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut poll_fd = PollFd {
                fd: flag.wake_fd(),
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: single-element pollfd array; the fd is owned by the
            // Stop kept alive in `flag` for the duration of the call.
            let ready = unsafe { super::poll(&mut poll_fd, 1, 60_000) };
            let _ = tx.send((ready, poll_fd.revents));
        });
        std::thread::sleep(Duration::from_millis(50));
        stop.request();
        let (ready, revents) = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("blocked poll did not wake on stop request");
        assert_eq!(ready, 1, "poll ready count");
        assert_ne!(revents & POLLIN, 0, "wake fd revents");
        assert!(stop.is_stopped(), "flag after request");
    }

    #[test]
    fn stop_wake_pipe_is_nonblocking_so_request_never_blocks() {
        extern "C" {
            fn fcntl(fd: i32, cmd: i32, arg: i32) -> i32;
        }
        const F_GETFL: i32 = 3;
        const O_NONBLOCK: i32 = 0o4000;
        let stop = Stop::new().expect("stop pipe");
        for fd in [stop.wake_read, stop.wake_write] {
            // SAFETY: `fd` is a live pipe end owned by `stop`.
            let flags = unsafe { fcntl(fd, F_GETFL, 0) };
            assert!(flags >= 0, "fcntl F_GETFL on wake fd {fd}");
            assert_ne!(flags & O_NONBLOCK, 0, "wake fd {fd} must be O_NONBLOCK");
        }
        // The read end is never drained, so a full pipe must make further
        // requests fail fast (EAGAIN), never block the caller; the signal
        // handler is a caller. 200k requests overflow any pipe capacity.
        for _ in 0..200_000 {
            stop.request();
        }
        assert!(stop.is_stopped());
    }

    // Mirrors TestBridgeWaitsForAPaletteWrittenAfterStart (snapshot half).
    #[test]
    fn waits_for_palette_written_after_start() {
        let dir = test_support::TempDir::new("wait-after-start");
        let path: PathBuf = dir.path().join("cache/redku/colors.json");
        let hub = Arc::new(PaletteHub::new());
        let watcher = start_watcher(&path, Arc::clone(&hub));
        assert!(hub.snapshot().is_empty());
        test_support::write_file(&path, PALETTE_ONE);
        wait_palette(&hub, PALETTE_ONE);
        watcher.finish();
    }

    // Mirrors TestPaletteWatcherReadsPaletteAlreadyPresentWhenAttaching.
    #[test]
    fn reads_palette_already_present_when_attaching() {
        let dir = test_support::TempDir::new("already-present");
        let path: PathBuf = dir.path().join("cache/redku/colors.json");
        let hub = Arc::new(PaletteHub::new());
        assert!(
            hub.read_file(&path).is_err(),
            "initial read of missing palette"
        );
        test_support::write_file(&path, PALETTE_ONE);
        let watcher = start_watcher(&path, Arc::clone(&hub));
        wait_palette(&hub, PALETTE_ONE);
        watcher.finish();
    }

    // Mirrors TestPaletteWatcherKeepsValidPaletteAndAcceptsAtomicReplacement.
    #[test]
    fn keeps_valid_palette_and_accepts_atomic_replacement() {
        let dir = test_support::TempDir::new("atomic");
        let path: PathBuf = dir.path().join("colors.json");
        let hub = Arc::new(PaletteHub::new());
        let watcher = start_watcher(&path, Arc::clone(&hub));
        test_support::write_file(&path, PALETTE_ONE);
        wait_palette(&hub, PALETTE_ONE);
        test_support::write_file(&path, b"{");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            hub.snapshot().data,
            PALETTE_ONE,
            "invalid write replaced palette"
        );
        let tmp = path.with_extension("json.new");
        test_support::write_file(&tmp, PALETTE_TWO);
        std::fs::rename(&tmp, &path).unwrap();
        wait_palette(&hub, PALETTE_TWO);
        watcher.finish();
    }

    // Mirrors TestPaletteWatcherRecoversReplacedDirectories.
    #[test]
    fn recovers_replaced_directories() {
        for mode in ["rename", "delete", "ancestor"] {
            let dir = test_support::TempDir::new(&format!("replaced-{mode}"));
            let palette_dir: PathBuf = dir.path().join("cache/redku");
            let path: PathBuf = palette_dir.join("colors.json");
            let hub = Arc::new(PaletteHub::new());
            let watcher = start_watcher(&path, Arc::clone(&hub));
            test_support::write_file(&path, PALETTE_ONE);
            wait_palette(&hub, PALETTE_ONE);
            match mode {
                "rename" => {
                    let old = palette_dir.with_extension("redku-old");
                    std::fs::rename(&palette_dir, &old).unwrap();
                }
                "delete" => {
                    std::fs::remove_dir_all(&palette_dir).unwrap();
                    // Recreation happens after a recovery check has seen
                    // the path absent.
                    std::thread::sleep(Duration::from_millis(1200));
                }
                _ => {
                    let parent = palette_dir.parent().unwrap().to_path_buf();
                    let old = parent.with_extension("cache-old");
                    std::fs::rename(&parent, &old).unwrap();
                }
            }
            // A single write before reattachment must suffice.
            test_support::write_file(&path, PALETTE_TWO);
            wait_palette(&hub, PALETTE_TWO);
            test_support::write_file(&path, PALETTE_THREE);
            wait_palette(&hub, PALETTE_THREE);
            watcher.finish();
        }
    }
}
