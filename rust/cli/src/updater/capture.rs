//! Points this process's stdout and stderr — and so every child it
//! starts — at the per-update raw log, and tails that log so the console
//! can show what is happening without printing all of it, mirroring
//! `ryoku/cli/internal/updater/capture.go`.
//!
//! The sink is the log file itself, not a pipe: a daemon some step starts
//! can inherit the descriptor and outlive the update, and writing into a
//! file costs it nothing.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::FileExt as _;
use std::os::unix::io::{AsRawFd as _, FromRawFd as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

struct CaptureState {
    offset: i64,
    partial: Vec<u8>,
}

/// A live capture: fds 1 and 2 redirected into the log, tail thread
/// handing complete lines to `on_line`.
pub struct Capture {
    term: Option<Arc<File>>,
    err_fd: i32,
    log: Arc<File>,
    state: Mutex<CaptureState>,
    on_line: Arc<dyn Fn(String) + Send + Sync>,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Redirects fds 1 and 2 into `log` (opened O_APPEND by the caller) and
/// starts the tail. Returns None when the descriptors cannot be moved;
/// the caller then runs uncaptured.
pub fn start_capture(log: File, on_line: Arc<dyn Fn(String) + Send + Sync>) -> Option<Capture> {
    // SAFETY: dup(2) on live fds 1/2; failure is reported, not UB.
    let out_fd = unsafe { libc::dup(1) };
    if out_fd < 0 {
        return None;
    }
    // SAFETY: same.
    let err_fd = unsafe { libc::dup(2) };
    if err_fd < 0 {
        unsafe { libc::close(out_fd) };
        return None;
    }
    set_cloexec(out_fd);
    set_cloexec(err_fd);
    let log_fd = log.as_raw_fd();
    let offset = {
        let mut log = &log;
        log.seek(SeekFrom::End(0)).map(|o| o as i64).unwrap_or(0)
    };
    // SAFETY: dup3 onto 1/2 with validated fds; restore on any failure.
    let first_ok = unsafe { libc::dup3(log_fd, 1, 0) } == 0;
    let second_ok = first_ok && unsafe { libc::dup3(log_fd, 2, 0) } == 0;
    if !first_ok || !second_ok {
        unsafe {
            libc::dup3(out_fd, 1, 0);
            libc::dup3(err_fd, 2, 0);
            libc::close(out_fd);
            libc::close(err_fd);
        }
        return None;
    }
    let log = Arc::new(log);
    let stopped = Arc::new(AtomicBool::new(false));
    let tail_state = Arc::new(Mutex::new(CaptureState {
        offset,
        partial: Vec::new(),
    }));
    let thread = {
        let log = log.clone();
        let state = tail_state.clone();
        let on_line = on_line.clone();
        let stopped = stopped.clone();
        std::thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(120));
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                drain_into(&log, &state, &*on_line);
            }
            drain_into(&log, &state, &*on_line);
        })
    };
    Some(Capture {
        // SAFETY: out_fd came from dup(1) above and is owned here.
        term: Some(Arc::new(unsafe { File::from_raw_fd(out_fd) })),
        err_fd,
        log,
        state: Mutex::new(CaptureState {
            offset,
            partial: Vec::new(),
        }),
        on_line,
        stopped,
        thread: Some(thread),
    })
}

fn set_cloexec(fd: i32) {
    // SAFETY: fd is a live descriptor owned by the caller.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Hands on whatever the log gained since the last pass, now, so a
/// closing card sees the very last lines the run printed.
pub fn capture_flush(capture: &Capture) {
    if capture.term.is_some() {
        drain_into(&capture.log, &capture.state, &*capture.on_line);
    }
}

impl Capture {
    /// The dup'd original stdout, still owned here; the console writes
    /// through its own handle to the same terminal.
    pub fn term_file(&self) -> Option<Arc<File>> {
        self.term.clone()
    }

    /// Puts fds 1 and 2 back on the terminal and stops the tail after one
    /// last pass. Safe to call twice.
    pub fn release(&mut self) {
        let Some(term) = self.term.take() else {
            return;
        };
        // SAFETY: term/err_fd are the dup'd originals; dup3 back onto 1/2.
        unsafe {
            libc::dup3(term.as_raw_fd(), 1, 0);
            libc::dup3(self.err_fd, 2, 0);
        }
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        drop(term);
        // SAFETY: err_fd is the dup'd original stderr.
        unsafe { libc::close(self.err_fd) };
        self.err_fd = -1;
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.release();
    }
}

fn drain_into(log: &File, state: &Mutex<CaptureState>, on_line: &(dyn Fn(String) + Send + Sync)) {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match log.read_at(&mut buf, guard.offset as u64) {
            Ok(n) => n,
            Err(_) => return,
        };
        if n > 0 {
            guard.offset += n as i64;
            guard.partial.extend_from_slice(&buf[..n]);
            while let Some(i) = guard
                .partial
                .iter()
                .position(|b| *b == b'\r' || *b == b'\n')
            {
                let line: Vec<u8> = guard.partial.drain(..=i).collect();
                let line = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
                let cleaned = clean_line(&line);
                if !cleaned.is_empty() {
                    on_line(cleaned);
                }
            }
            if guard.partial.len() > 16 * 1024 {
                // a line with no end in sight
                let rest = String::from_utf8_lossy(&guard.partial).into_owned();
                let cleaned = clean_line(&rest);
                if !cleaned.is_empty() {
                    on_line(cleaned);
                }
                guard.partial.clear();
            }
        }
        if n < buf.len() {
            return;
        }
    }
}

/// Strips terminal escapes and collapses runs of whitespace.
pub fn clean_line(s: &str) -> String {
    let stripped = strip_ansi(s);
    stripped.split_whitespace().collect::<Vec<&str>>().join(" ")
}

fn strip_ansi(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            // CSI: params [0-9;?]*, intermediates [ -/]*, final [@-~].
            let mut j = i + 2;
            while j < bytes.len()
                && (bytes[j].is_ascii_digit() || bytes[j] == b';' || bytes[j] == b'?')
            {
                j += 1;
            }
            while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                j += 1;
            }
            if j < bytes.len() && (0x40..=0x7e).contains(&bytes[j]) {
                i = j + 1;
                continue;
            }
            // incomplete sequence: the regex would not match; keep ESC.
            out.push('\u{1b}');
            i += 1;
            continue;
        }
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b']' {
            // OSC: ESC ] ... BEL. Without the BEL the regex does not match.
            match bytes[i + 2..].iter().position(|b| *b == 0x07) {
                Some(off) => {
                    i += 2 + off + 1;
                    continue;
                }
                None => {
                    out.push('\u{1b}');
                    i += 1;
                    continue;
                }
            }
        }
        // copy one UTF-8 char
        let ch_len = utf8_len(bytes[i]);
        out.push_str(&s[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else {
        2
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::sys::testenv::temp_dir;

    #[test]
    fn clean_line_strips_escapes_and_collapses() {
        assert_eq!(clean_line("plain text"), "plain text");
        assert_eq!(clean_line("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(clean_line("\u{1b}]0;title\u{07}after"), "after");
        assert_eq!(clean_line("a  b\tc"), "a b c");
        assert_eq!(clean_line("  spaced  out  "), "spaced out");
        // an unterminated CSI is left alone (the regex needs its final byte)
        assert_eq!(clean_line("x\u{1b}[31"), "x\u{1b}[31");
        // an OSC with no BEL is left alone
        assert_eq!(clean_line("x\u{1b}]0;title"), "x\u{1b}]0;title");
    }

    // A capture over a plain temp file, no fd redirection: term is
    // /dev/null so flush() passes its guard, the tail thread never runs.
    fn manual_capture(log_path: &std::path::Path) -> (Capture, Arc<Mutex<Vec<String>>>) {
        let log = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(log_path)
            .unwrap();
        let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = lines.clone();
        let on_line: Arc<dyn Fn(String) + Send + Sync> =
            Arc::new(move |line: String| recorded.lock().unwrap().push(line));
        let capture = Capture {
            term: Some(Arc::new(std::fs::File::open("/dev/null").unwrap())),
            err_fd: -1,
            log: Arc::new(log),
            state: Mutex::new(CaptureState {
                offset: 0,
                partial: Vec::new(),
            }),
            on_line,
            stopped: Arc::new(AtomicBool::new(true)),
            thread: None,
        };
        (capture, lines)
    }

    #[test]
    fn drain_hands_on_complete_lines() {
        let dir = temp_dir("capture-drain");
        let log_path = dir.join("raw.log");
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .unwrap();
        log.write_all(b"hello\nwor\x1b[31mld\rpartial").unwrap();
        drop(log);

        let (capture, lines) = manual_capture(&log_path);
        capture_flush(&capture);
        assert_eq!(lines.lock().unwrap().clone(), ["hello", "world"]);

        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&log_path)
            .unwrap();
        log.write_all(b" rest\n").unwrap();
        drop(log);
        capture_flush(&capture);
        assert_eq!(
            lines.lock().unwrap().clone(),
            ["hello", "world", "partial rest"]
        );
        // Keep Drop from dup3-ing /dev/null onto the test process's stdout.
        let mut capture = capture;
        let _ = capture.term.take();
    }
}
