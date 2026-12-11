//! clipwatch.go: the native Wayland data-control watcher. Speaks just
//! enough wl_display/wl_registry/ext- or wlr-data-control to learn of
//! selection changes, receives the chosen mime type over a passed pipe
//! fd (SCM_RIGHTS), and ingests it into the clipboard history.
//! Password-manager offers and Chromium-private markers never land.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{pick_best_mime, ClipState, CLIP_MAX_ENTRY_BYTES};

const WL_DISPLAY_ID: u32 = 1;
const WL_REGISTRY_ID: u32 = 2;
const WL_CALLBACK_ID: u32 = 3;
const WL_SEAT_ID: u32 = 4;
const WL_MANAGER_ID: u32 = 5;
const WL_DEVICE_ID: u32 = 6;

const WL_DISPLAY_SYNC_REQUEST: u16 = 0;
const WL_DISPLAY_GET_REGISTRY_REQUEST: u16 = 1;
const WL_DISPLAY_ERROR_EVENT: u16 = 0;
const WL_DISPLAY_DELETE_ID_EVENT: u16 = 1;
const WL_REGISTRY_BIND_REQUEST: u16 = 0;
const WL_REGISTRY_GLOBAL_EVENT: u16 = 0;
const WL_CALLBACK_DONE_EVENT: u16 = 0;
const DATA_MANAGER_GET_DEVICE_REQUEST: u16 = 1;
const DATA_DEVICE_DATA_OFFER_EVENT: u16 = 0;
const DATA_DEVICE_SELECTION_EVENT: u16 = 1;
const DATA_DEVICE_FINISHED_EVENT: u16 = 2;
const DATA_DEVICE_PRIMARY_EVENT: u16 = 3;
const DATA_OFFER_RECEIVE_REQUEST: u16 = 0;
const DATA_OFFER_DESTROY_REQUEST: u16 = 1;
const DATA_OFFER_MIME_EVENT: u16 = 0;

const EXT_DATA_CONTROL_MANAGER: &str = "ext_data_control_manager_v1";
const WLR_DATA_CONTROL_MANAGER: &str = "zwlr_data_control_manager_v1";
const PASSWORD_MANAGER_HINT: &str = "x-kde-passwordManagerHint";
const CLIP_TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ClipWatchError {
    NoControl,
    Finished,
    Other(String),
}

impl std::fmt::Display for ClipWatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClipWatchError::NoControl => write!(f, "no data-control global"),
            ClipWatchError::Finished => write!(f, "data-control device finished"),
            ClipWatchError::Other(s) => write!(f, "{s}"),
        }
    }
}

fn err(s: impl Into<String>) -> ClipWatchError {
    ClipWatchError::Other(s.into())
}

#[derive(Debug, Clone)]
pub(crate) struct WlMessage {
    pub object: u32,
    pub opcode: u16,
    pub payload: Vec<u8>,
}

#[derive(Default, Clone, Copy)]
struct WlGlobal {
    name: u32,
    version: u32,
}

// --- socket fd passing (sendmsg/recvmsg + pipe2/poll via FFI) ----------------

mod ffi {
    #![allow(non_camel_case_types, dead_code)]
    pub type c_int = i32;
    pub type socklen_t = u32;

    #[repr(C)]
    pub struct Iovec {
        pub iov_base: *mut u8,
        pub iov_len: usize,
    }

    #[repr(C)]
    pub struct Msghdr {
        pub msg_name: *mut u8,
        pub msg_namelen: socklen_t,
        pub msg_iov: *mut Iovec,
        pub msg_iovlen: usize,
        pub msg_control: *mut u8,
        pub msg_controllen: usize,
        pub msg_flags: c_int,
    }

    #[repr(C)]
    pub struct Cmsghdr {
        pub cmsg_len: usize,
        pub cmsg_level: c_int,
        pub cmsg_type: c_int,
    }

    #[repr(C)]
    pub struct PollFd {
        pub fd: c_int,
        pub events: i16,
        pub revents: i16,
    }

    extern "C" {
        pub fn sendmsg(fd: c_int, msg: *const Msghdr, flags: c_int) -> isize;
        pub fn recvmsg(fd: c_int, msg: *mut Msghdr, flags: c_int) -> isize;
        pub fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
        pub fn poll(fds: *mut PollFd, nfds: u64, timeout: c_int) -> c_int;
        pub fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        pub fn kill(pid: c_int, sig: c_int) -> c_int;
    }
}

const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;

fn cmsg_align(len: usize) -> usize {
    (len + 7) & !7
}

fn send_with_fd(stream: &UnixStream, data: &[u8], fd: i32) -> Result<(), ClipWatchError> {
    let mut sent = 0usize;
    while sent < data.len() {
        let mut iov = ffi::Iovec {
            iov_base: data[sent..].as_ptr() as *mut u8,
            iov_len: data.len() - sent,
        };
        // Control buffer: one SCM_RIGHTS fd.
        let mut control = vec![0u8; cmsg_align(std::mem::size_of::<ffi::Cmsghdr>()) + 4];
        let cmsg_len = cmsg_align(std::mem::size_of::<ffi::Cmsghdr>()) + 4;
        unsafe {
            let hdr = control.as_mut_ptr() as *mut ffi::Cmsghdr;
            (*hdr).cmsg_len = cmsg_len;
            (*hdr).cmsg_level = SOL_SOCKET;
            (*hdr).cmsg_type = SCM_RIGHTS;
            let data_ptr = control
                .as_mut_ptr()
                .add(cmsg_align(std::mem::size_of::<ffi::Cmsghdr>()));
            *(data_ptr as *mut i32) = fd;
        }
        let msghdr = ffi::Msghdr {
            msg_name: std::ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: &mut iov,
            msg_iovlen: 1,
            msg_control: control.as_mut_ptr(),
            msg_controllen: control.len(),
            msg_flags: 0,
        };
        let n = unsafe { ffi::sendmsg(stream.as_raw_fd(), &msghdr, 0) };
        if n <= 0 {
            return Err(err(format!("sendmsg: {}", std::io::Error::last_os_error())));
        }
        sent += n as usize;
    }
    Ok(())
}

/// Receives one chunk plus any passed fds (test server side).
#[cfg(test)]
pub(crate) fn recv_with_fd(stream: &UnixStream) -> Result<(Vec<u8>, Vec<i32>), ClipWatchError> {
    let mut buf = vec![0u8; 65535];
    let mut control = vec![0u8; 256];
    let mut iov = ffi::Iovec {
        iov_base: buf.as_mut_ptr(),
        iov_len: buf.len(),
    };
    let mut msghdr = ffi::Msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: &mut iov,
        msg_iovlen: 1,
        msg_control: control.as_mut_ptr(),
        msg_controllen: control.len(),
        msg_flags: 0,
    };
    let n = unsafe { ffi::recvmsg(stream.as_raw_fd(), &mut msghdr, 0) };
    if n < 0 {
        return Err(err(format!("recvmsg: {}", std::io::Error::last_os_error())));
    }
    let mut fds: Vec<i32> = Vec::new();
    let clen = msghdr.msg_controllen.min(control.len());
    let mut off = 0usize;
    loop {
        if off + std::mem::size_of::<ffi::Cmsghdr>() > clen {
            break;
        }
        let hdr = unsafe { &*(control.as_ptr().add(off) as *const ffi::Cmsghdr) };
        if hdr.cmsg_len < std::mem::size_of::<ffi::Cmsghdr>() {
            break;
        }
        if hdr.cmsg_level == SOL_SOCKET && hdr.cmsg_type == SCM_RIGHTS {
            let data_off = off + cmsg_align(std::mem::size_of::<ffi::Cmsghdr>());
            let data_end = off + hdr.cmsg_len;
            let mut p = data_off;
            while p + 4 <= data_end && p + 4 <= clen {
                let fd = unsafe { *(control.as_ptr().add(p) as *const i32) };
                fds.push(fd);
                p += 4;
            }
        }
        off += cmsg_align(hdr.cmsg_len);
    }
    buf.truncate(n as usize);
    Ok((buf, fds))
}

// --- wire helpers ---------------------------------------------------------------

pub(crate) fn wl_encode_message(object: u32, opcode: u16, payload: &[u8]) -> Vec<u8> {
    let mut msg = vec![0u8; 8 + payload.len()];
    msg[..4].copy_from_slice(&object.to_ne_bytes());
    let word = ((msg.len() as u32) << 16) | u32::from(opcode);
    msg[4..8].copy_from_slice(&word.to_ne_bytes());
    msg[8..].copy_from_slice(payload);
    msg
}

pub(crate) fn wl_uint(value: u32) -> Vec<u8> {
    value.to_ne_bytes().to_vec()
}

pub(crate) fn wl_encode_string(value: &str) -> Vec<u8> {
    let length = value.len() + 1;
    let padded = (length + 3) & !3;
    let mut out = vec![0u8; 4 + padded];
    out[..4].copy_from_slice(&(length as u32).to_ne_bytes());
    out[4..4 + value.len()].copy_from_slice(value.as_bytes());
    out
}

pub(crate) fn wl_pop_uint(payload: &[u8]) -> Result<(u32, &[u8]), ClipWatchError> {
    if payload.len() < 4 {
        return Err(err("unexpected EOF"));
    }
    Ok((
        u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]),
        &payload[4..],
    ))
}

pub(crate) fn wl_first_uint(payload: &[u8]) -> Result<u32, ClipWatchError> {
    Ok(wl_pop_uint(payload)?.0)
}

pub(crate) fn wl_string(payload: &[u8]) -> Result<(String, &[u8]), ClipWatchError> {
    let (len, rest) = wl_pop_uint(payload)?;
    let len = len as usize;
    let padded = (len + 3) & !3;
    if len == 0 || padded > rest.len() || rest[len - 1] != 0 {
        return Err(err("invalid Wayland string"));
    }
    Ok((
        String::from_utf8_lossy(&rest[..len - 1]).to_string(),
        &rest[padded..],
    ))
}

pub(crate) fn read_wl_message(stream: &UnixStream) -> Result<WlMessage, ClipWatchError> {
    let mut header = [0u8; 8];
    let mut reader = stream;
    reader
        .read_exact(&mut header)
        .map_err(|e| err(e.to_string()))?;
    let object = u32::from_ne_bytes([header[0], header[1], header[2], header[3]]);
    let word = u32::from_ne_bytes([header[4], header[5], header[6], header[7]]);
    let size = (word >> 16) as usize;
    if size < 8 || !size.is_multiple_of(4) {
        return Err(err(format!("invalid Wayland message size {size}")));
    }
    let mut payload = vec![0u8; size - 8];
    reader
        .read_exact(&mut payload)
        .map_err(|e| err(e.to_string()))?;
    Ok(WlMessage {
        object,
        opcode: (word & 0xffff) as u16,
        payload,
    })
}

fn handle_display_event(msg: &WlMessage) -> Result<(), ClipWatchError> {
    match msg.opcode {
        WL_DISPLAY_ERROR_EVENT => {
            let (object, rest) = wl_pop_uint(&msg.payload)?;
            let (code, rest) = wl_pop_uint(rest)?;
            let (message, _) = wl_string(rest)?;
            Err(err(format!(
                "Wayland protocol error on object {object} code {code}: {message}"
            )))
        }
        WL_DISPLAY_DELETE_ID_EVENT => {
            wl_first_uint(&msg.payload)?;
            Ok(())
        }
        other => Err(err(format!("unknown wl_display event opcode {other}"))),
    }
}

fn decode_global(payload: &[u8]) -> Result<(u32, String, u32), ClipWatchError> {
    let (name, rest) = wl_pop_uint(payload)?;
    let (iface, rest) = wl_string(rest)?;
    let (version, _) = wl_pop_uint(rest)?;
    Ok((name, iface, version))
}

// --- the watcher -------------------------------------------------------------------

pub(crate) struct ClipWatcher {
    stream: UnixStream,
    offers: HashMap<u32, Vec<String>>,
}

impl ClipWatcher {
    fn send(&self, object: u32, opcode: u16, payload: &[u8]) -> Result<(), ClipWatchError> {
        let msg = wl_encode_message(object, opcode, payload);
        let mut stream = &self.stream;
        stream.write_all(&msg).map_err(|e| err(e.to_string()))?;
        Ok(())
    }

    fn bind(&self, name: u32, iface: &str, version: u32, id: u32) -> Result<(), ClipWatchError> {
        let mut payload = wl_uint(name);
        payload.extend(wl_encode_string(iface));
        payload.extend(wl_uint(version));
        payload.extend(wl_uint(id));
        self.send(WL_REGISTRY_ID, WL_REGISTRY_BIND_REQUEST, &payload)
    }

    fn destroy_offer(&mut self, id: u32) -> Result<(), ClipWatchError> {
        self.offers.remove(&id);
        self.send(id, DATA_OFFER_DESTROY_REQUEST, &[])
    }

    fn handle_device_event(
        &mut self,
        msg: &WlMessage,
        ingest: &dyn Fn(String, Vec<u8>),
    ) -> Result<(), ClipWatchError> {
        match msg.opcode {
            DATA_DEVICE_DATA_OFFER_EVENT => {
                let id = wl_first_uint(&msg.payload)?;
                self.offers.insert(id, Vec::new());
            }
            DATA_DEVICE_SELECTION_EVENT => {
                let id = wl_first_uint(&msg.payload)?;
                if id != 0 {
                    self.receive_selection(id, ingest)?;
                }
            }
            DATA_DEVICE_FINISHED_EVENT => return Err(ClipWatchError::Finished),
            DATA_DEVICE_PRIMARY_EVENT => {
                let id = wl_first_uint(&msg.payload)?;
                if id != 0 {
                    self.destroy_offer(id)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn receive_selection(
        &mut self,
        id: u32,
        ingest: &dyn Fn(String, Vec<u8>),
    ) -> Result<(), ClipWatchError> {
        let Some(offer_types) = self.offers.get(&id).cloned() else {
            return Err(err(format!("selection refers to unknown offer {id}")));
        };
        if offer_types.iter().any(|m| m == PASSWORD_MANAGER_HINT) {
            return self.destroy_offer(id);
        }
        let mime = pick_best_mime(&offer_types);
        if mime.is_empty() {
            return self.destroy_offer(id);
        }
        // Pipe for the payload; the compositor writes into the write end.
        let mut fds = [0i32; 2];
        let rc = unsafe {
            ffi::pipe2(fds.as_mut_ptr(), 524288 /* O_CLOEXEC */)
        };
        if rc != 0 {
            let _ = self.destroy_offer(id);
            return Ok(());
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);
        // Nonblocking reads under poll; failure abandons this offer.
        let flags = unsafe {
            ffi::fcntl(read_fd, 3 /* F_GETFL */, 0)
        };
        if flags < 0
            || unsafe {
                ffi::fcntl(
                    read_fd,
                    4,            /* F_SETFL */
                    flags | 2048, /* O_NONBLOCK */
                )
            } < 0
        {
            close_fd(read_fd);
            close_fd(write_fd);
            let _ = self.destroy_offer(id);
            return Ok(());
        }
        let payload = wl_encode_string(&mime);
        if let Err(e) = self.send_with_fd(id, DATA_OFFER_RECEIVE_REQUEST, &payload, write_fd) {
            close_fd(read_fd);
            close_fd(write_fd);
            return Err(e);
        }
        close_fd(write_fd);
        let read_file = unsafe { std::fs::File::from_raw_fd(read_fd) };
        let data = read_clip_pipe(&read_file, CLIP_MAX_ENTRY_BYTES + 1, CLIP_TRANSFER_TIMEOUT);
        drop(read_file);
        self.destroy_offer(id)?;
        if let Ok(data) = data {
            if !data.is_empty() && data.len() <= CLIP_MAX_ENTRY_BYTES {
                ingest(mime, data);
            }
        }
        Ok(())
    }

    fn send_with_fd(
        &self,
        object: u32,
        opcode: u16,
        payload: &[u8],
        fd: i32,
    ) -> Result<(), ClipWatchError> {
        let msg = wl_encode_message(object, opcode, payload);
        send_with_fd(&self.stream, &msg, fd)
    }
}

fn close_fd(fd: i32) {
    // SAFETY: fd is a pipe end we own.
    unsafe {
        let _ = kill_close(fd);
    }
}

mod close_ffi {
    #[allow(non_camel_case_types)]
    pub type c_int = i32;
    extern "C" {
        pub fn close(fd: c_int) -> c_int;
    }
}

unsafe fn kill_close(fd: i32) -> i32 {
    close_ffi::close(fd)
}

fn read_clip_pipe(
    file: &std::fs::File,
    limit: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    use std::os::unix::io::AsRawFd;
    let deadline = Instant::now() + timeout;
    let mut data: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 32 << 10];
    while data.len() < limit {
        let now = Instant::now();
        if now >= deadline {
            return Err("timed out reading clipboard transfer".to_string());
        }
        let remaining_ms = (deadline - now).as_millis() as i32;
        let mut pfd = ffi::PollFd {
            fd: file.as_raw_fd(),
            events: 1 | 16 | 8, // POLLIN|POLLHUP|POLLERR
            revents: 0,
        };
        let rc = unsafe { ffi::poll(&mut pfd, 1, remaining_ms) };
        if rc < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e.to_string());
        }
        if rc == 0 || pfd.revents == 0 {
            return Err("timed out reading clipboard transfer".to_string());
        }
        let want = buf.len().min(limit - data.len());
        let mut f = file;
        match f.read(&mut buf[..want]) {
            Ok(0) => return Ok(data),
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(data)
}

pub(crate) fn run_clip_watch_session(
    stream: UnixStream,
    ingest: &dyn Fn(String, Vec<u8>),
) -> Result<(), ClipWatchError> {
    let mut watcher = ClipWatcher {
        stream,
        offers: HashMap::new(),
    };
    watcher.send(
        WL_DISPLAY_ID,
        WL_DISPLAY_GET_REGISTRY_REQUEST,
        &wl_uint(WL_REGISTRY_ID),
    )?;
    watcher.send(
        WL_DISPLAY_ID,
        WL_DISPLAY_SYNC_REQUEST,
        &wl_uint(WL_CALLBACK_ID),
    )?;
    let mut seat = WlGlobal::default();
    let mut ext_manager = WlGlobal::default();
    let mut wlr_manager = WlGlobal::default();
    loop {
        let msg = read_wl_message(&watcher.stream)?;
        if msg.object == WL_DISPLAY_ID {
            handle_display_event(&msg)?;
            continue;
        }
        if msg.object == WL_REGISTRY_ID && msg.opcode == WL_REGISTRY_GLOBAL_EVENT {
            let (name, iface, version) = decode_global(&msg.payload)?;
            match iface.as_str() {
                "wl_seat" => {
                    if seat.name == 0 {
                        seat = WlGlobal { name, version };
                    }
                }
                EXT_DATA_CONTROL_MANAGER => {
                    ext_manager = WlGlobal { name, version };
                }
                WLR_DATA_CONTROL_MANAGER => {
                    wlr_manager = WlGlobal { name, version };
                }
                _ => {}
            }
            continue;
        }
        if msg.object == WL_CALLBACK_ID && msg.opcode == WL_CALLBACK_DONE_EVENT {
            break;
        }
    }
    if seat.name == 0 {
        return Err(err("no wl_seat global"));
    }
    let (manager, manager_iface, mut manager_version) = if ext_manager.name != 0 {
        (ext_manager, EXT_DATA_CONTROL_MANAGER, 1u32)
    } else if wlr_manager.name != 0 {
        (
            wlr_manager,
            WLR_DATA_CONTROL_MANAGER,
            wlr_manager.version.min(2),
        )
    } else {
        return Err(ClipWatchError::NoControl);
    };
    watcher.bind(seat.name, "wl_seat", seat.version.min(1), WL_SEAT_ID)?;
    if manager_iface == EXT_DATA_CONTROL_MANAGER {
        manager_version = 1;
    }
    watcher.bind(manager.name, manager_iface, manager_version, WL_MANAGER_ID)?;
    let mut payload = wl_uint(WL_DEVICE_ID);
    payload.extend(wl_uint(WL_SEAT_ID));
    watcher.send(WL_MANAGER_ID, DATA_MANAGER_GET_DEVICE_REQUEST, &payload)?;

    loop {
        let msg = read_wl_message(&watcher.stream)?;
        if msg.object == WL_DISPLAY_ID {
            handle_display_event(&msg)?;
            continue;
        }
        if msg.object == WL_DEVICE_ID {
            watcher.handle_device_event(&msg, ingest)?;
            continue;
        }
        if watcher.offers.contains_key(&msg.object) && msg.opcode == DATA_OFFER_MIME_EVENT {
            let (mime, _) = wl_string(&msg.payload)?;
            if let Some(types) = watcher.offers.get_mut(&msg.object) {
                types.push(mime);
            }
        }
    }
}

pub(crate) fn dial_wayland() -> Result<UnixStream, String> {
    let display =
        std::env::var("WAYLAND_DISPLAY").map_err(|_| "WAYLAND_DISPLAY is not set".to_string())?;
    if display.is_empty() {
        return Err("WAYLAND_DISPLAY is not set".to_string());
    }
    let path = if Path::new(&display).is_absolute() {
        PathBuf::from(&display)
    } else {
        let runtime = std::env::var("XDG_RUNTIME_DIR")
            .map_err(|_| "XDG_RUNTIME_DIR is not set".to_string())?;
        PathBuf::from(runtime).join(&display)
    };
    UnixStream::connect(&path).map_err(|e| e.to_string())
}

pub(crate) fn is_clip_watcher_cmdline(argv: &[String], self_path: &str) -> bool {
    if argv.len() < 4 {
        return false;
    }
    let base = Path::new(&argv[0])
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if base != "wl-paste" {
        return false;
    }
    for i in 1..argv.len().saturating_sub(2) {
        if argv[i] == "--watch" && argv[i + 1] == self_path && argv[i + 2] == "__clip-ingest" {
            return true;
        }
    }
    false
}

fn reap_stray_clip_watchers(self_path: &str) {
    let me = std::process::id() as i32;
    let entries = match std::fs::read_dir("/proc") {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(pid) = name.parse::<i32>() else {
            continue;
        };
        if pid == me {
            continue;
        }
        let Ok(raw) = std::fs::read(format!("/proc/{name}/cmdline")) else {
            continue;
        };
        let argv: Vec<String> = raw
            .split(|b| *b == 0)
            .map(|p| String::from_utf8_lossy(p).to_string())
            .collect();
        if !is_clip_watcher_cmdline(&argv, self_path) {
            continue;
        }
        unsafe {
            ffi::kill(pid, 9);
        }
    }
}

pub(crate) fn start_watch(state: Arc<ClipState>) {
    std::thread::spawn(move || watch_loop(state));
}

fn watch_loop(state: Arc<ClipState>) {
    if let Ok(self_path) = std::env::current_exe() {
        reap_stray_clip_watchers(&self_path.to_string_lossy());
    }
    loop {
        let result = match dial_wayland() {
            Ok(stream) => {
                let state2 = Arc::clone(&state);
                run_clip_watch_session(stream, &move |mime, data| {
                    state2.ingest(&mime, &data);
                })
            }
            Err(e) => Err(err(e)),
        };
        if result == Err(ClipWatchError::NoControl) {
            eprintln!("redku-shell: clipboard history disabled: no data-control global");
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

// __TESTS_APPEND_POINT__
