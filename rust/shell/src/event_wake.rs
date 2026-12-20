//! Kernel-event waiting primitives shared by the daemon watchers:
//! raw inotify, poll(2) and eventfd over plain file descriptors.
//!
//! Std-only on purpose: the offline vendored build cannot take a new
//! dependency for two syscalls, and every caller here needs the same
//! few behaviours (watch a directory, wait on a set of fds until a
//! deadline). Each caller decodes the events it cares about; this
//! module owns only the fd-level mechanics and the errno plumbing.

use std::ffi::CString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

pub(crate) const POLLIN: i16 = 0x0001;
pub(crate) const POLLPRI: i16 = 0x0002;
pub(crate) const POLLERR: i16 = 0x0008;
pub(crate) const POLLHUP: i16 = 0x0010;

pub(crate) const IN_CLOSE_WRITE: u32 = 0x0000_0008;
pub(crate) const IN_MOVED_TO: u32 = 0x0000_0080;
pub(crate) const IN_DELETE: u32 = 0x0000_0200;
pub(crate) const IN_MOVED_FROM: u32 = 0x0000_0040;
pub(crate) const IN_MOVE_SELF: u32 = 0x0000_0800;
pub(crate) const IN_DELETE_SELF: u32 = 0x0000_0400;
pub(crate) const IN_ONLYDIR: u32 = 0x0100_0000;
pub(crate) const IN_CREATE: u32 = 0x0000_0100;
pub(crate) const IN_IGNORED: u32 = 0x0000_8000;
pub(crate) const IN_Q_OVERFLOW: u32 = 0x0000_4000;

#[repr(C)]
pub(crate) struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, pathname: *const u8, mask: u32) -> i32;
    fn inotify_rm_watch(fd: i32, wd: u32) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    fn eventfd(initval: u32, flags: i32) -> i32;
}

pub(crate) const ENOENT: i32 = 2;
pub(crate) const EINTR: i32 = 4;

pub(crate) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// One poll(2) call. Returns the raw poll result (number of ready fds,
/// 0 on timeout, -1 with errno set); callers classify via `revents`
/// and `errno() == EINTR`.
pub(crate) fn poll_fds(fds: &mut [PollFd], timeout: Duration) -> i32 {
    let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: `fds` is a valid pollfd array for the call and every fd
    // in it stays open (callers own them) for the duration.
    unsafe { poll(fds.as_mut_ptr(), fds.len() as u64, millis) }
}

// SAFETY: inotify_init1(IN_CLOEXEC | IN_NONBLOCK) — O_CLOEXEC 0o2000000,
// O_NONBLOCK 0o4000 on Linux. Returns a fresh fd or -1 with errno set.
pub(crate) fn inotify_init() -> Result<i32, String> {
    let fd = unsafe { inotify_init1(0o2000000 | 0o4000) };
    if fd < 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(fd)
    }
}

// SAFETY: `pathname` is NUL-terminated for the call; `fd` is a live inotify
// instance owned by the caller for the duration of the call.
pub(crate) fn add_watch(fd: i32, path: &Path, mask: u32) -> Result<i32, i32> {
    let cstring = CString::new(path.as_os_str().as_bytes()).map_err(|_| ENOENT)?;
    let wd = unsafe { inotify_add_watch(fd, cstring.as_ptr().cast(), mask) };
    if wd < 0 {
        Err(errno())
    } else {
        Ok(wd)
    }
}

// SAFETY: `fd` is a live inotify instance owned by the caller.
pub(crate) fn rm_watch(fd: i32, wd: i32) {
    if wd >= 0 {
        unsafe {
            inotify_rm_watch(fd, wd as u32);
        }
    }
}

/// A decoded inotify event: watch descriptor, mask, and the entry name
/// within the watched directory (empty for self events).
pub(crate) struct InotifyEvent {
    pub wd: i32,
    pub mask: u32,
    pub name: String,
}

/// Decodes one raw inotify read buffer (16-byte header per event).
/// Truncated tails are ignored, matching every watcher's tolerance.
pub(crate) fn decode_events(buffer: &[u8]) -> Vec<InotifyEvent> {
    let mut events = Vec::new();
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
        let name = String::from_utf8_lossy(&buffer[start..end])
            .trim_end_matches('\0')
            .to_string();
        events.push(InotifyEvent { wd, mask, name });
        offset = end;
    }
    events
}

/// Drains currently-queued events from a nonblocking inotify fd.
/// A would-block read is an empty vec, not an error.
pub(crate) fn drain_events(file: &std::fs::File) -> std::io::Result<Vec<InotifyEvent>> {
    let mut buffer = vec![0u8; 4096];
    let mut events = Vec::new();
    let mut borrowed = file;
    loop {
        match borrowed.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => events.extend(decode_events(&buffer[..n])),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(err) => return Err(err),
        }
    }
    Ok(events)
}

/// A fresh eventfd (EFD_CLOEXEC set, blocking writes: the single
/// writer writes once, so it can never stall in practice).
pub(crate) fn new_eventfd() -> Result<std::fs::File, String> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: eventfd(0, EFD_CLOEXEC) returns a fresh fd or -1 with
    // errno set; the returned File owns it from here.
    let fd = unsafe { eventfd(0, 0o2000000) };
    if fd < 0 {
        Err(std::io::Error::last_os_error().to_string())
    } else {
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
}

pub(crate) fn write_event(file: &std::fs::File) {
    use std::io::Write;
    let mut borrowed = file;
    let _ = borrowed.write_all(&1u64.to_ne_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_events_parses_names_and_masks() {
        let mut buf = Vec::new();
        let name = b"locked";
        buf.extend_from_slice(&7i32.to_ne_bytes());
        buf.extend_from_slice(&IN_CREATE.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&(name.len() as u32).to_ne_bytes());
        buf.extend_from_slice(name);
        let events = decode_events(&buf);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].wd, 7);
        assert_eq!(events[0].mask, IN_CREATE);
        assert_eq!(events[0].name, "locked");
        assert!(decode_events(&buf[..8]).is_empty());
    }

    #[test]
    fn drain_events_sees_a_real_create() {
        use std::os::unix::io::FromRawFd;
        let fd = inotify_init().unwrap();
        let watch_file = unsafe { std::fs::File::from_raw_fd(fd) };
        let dir = std::env::temp_dir().join(format!("redku-eventwake-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let wd = add_watch(fd, &dir, IN_CREATE).unwrap();
        std::fs::write(dir.join("marker"), b"x").unwrap();
        let events = drain_events(&watch_file).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            events.iter().any(|e| e.wd == wd && e.name == "marker"),
            "expected create event for marker"
        );
    }
}
