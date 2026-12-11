//! Touchpad-toggle echo suppression: several laptops report the FN
//! touchpad key on two input devices at once, so one press arrives as two
//! toggles. A second toggle inside the echo window is dropped.

use std::io::{Seek, SeekFrom, Write};
use std::time::{Duration, SystemTime};

/// How close two toggle presses must land to count as one.
pub const TOUCHPAD_ECHO: Duration = Duration::from_millis(700);

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

const LOCK_EX: i32 = 2;
const LOCK_UN: i32 = 8;

fn touchpad_stamp_path() -> std::path::PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.join("redku-touchpad-toggle")
}

/// Whether a toggle arriving now is the second half of a double-reported
/// key press, and stamps it when it is not. Check and stamp happen under
/// one flock; on and off never need it.
pub fn touchpad_toggle_is_echo(now: SystemTime) -> bool {
    touchpad_toggle_is_echo_at(now, &touchpad_stamp_path())
}

fn touchpad_toggle_is_echo_at(now: SystemTime, path: &std::path::Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
    else {
        return false;
    };
    // SAFETY: fd is a live file we own for the call.
    let locked = unsafe { flock(file.as_raw_fd(), LOCK_EX) } == 0;
    let result = check_and_stamp(&mut file, now);
    if locked {
        // SAFETY: same owned fd as above.
        unsafe {
            flock(file.as_raw_fd(), LOCK_UN);
        }
    }
    result
}

fn check_and_stamp(file: &mut std::fs::File, now: SystemTime) -> bool {
    if let Ok(metadata) = file.metadata() {
        if metadata.len() > 0 {
            if let Ok(modified) = metadata.modified() {
                if let Ok(elapsed) = now.duration_since(modified) {
                    if elapsed < TOUCHPAD_ECHO {
                        return true;
                    }
                }
            }
        }
    }
    if file.seek(SeekFrom::Start(0)).is_ok() && file.write_all(b"1").is_ok() {
        let times = std::fs::FileTimes::new().set_modified(now);
        let _ = file.set_times(times);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_report_within_window_is_echo() {
        let path =
            std::env::temp_dir().join(format!("redku-touchpad-stamp-test-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let now = SystemTime::now();
        assert!(
            !touchpad_toggle_is_echo_at(now, &path),
            "first press must not be echo"
        );
        assert!(
            touchpad_toggle_is_echo_at(now + Duration::from_millis(40), &path),
            "+40ms same press must be echo"
        );
        assert!(
            !touchpad_toggle_is_echo_at(now + Duration::from_secs(2), &path),
            "+2s must be a real press"
        );
        let _ = std::fs::remove_file(path);
    }
}
