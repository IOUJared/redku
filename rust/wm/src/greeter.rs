//! Greeter numlock hand-off: the login greeter runs as another user
//! before any session exists, so the session records its effective
//! numlock state where the greeter can read it. Best effort.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

/// Records the session's effective numlock state for the login greeter.
pub fn publish_greeter_numlock(on: bool) {
    let value = if on { "on\n" } else { "off\n" };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o666)
        .open(greeter_numlock_path())
    {
        let _ = file.write_all(value.as_bytes());
    }
}

/// The hand-off file: REDKU_GREETER_NUMLOCK_FILE for tests and nested
/// sessions, the shared state dir otherwise.
pub fn greeter_numlock_path() -> PathBuf {
    if let Ok(path) = std::env::var("REDKU_GREETER_NUMLOCK_FILE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    greeter_state_dir().join("greeter-numlock")
}

fn greeter_state_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("REDKU_GREETER_STATE_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    PathBuf::from("/var/lib/redku")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_writes_on_and_off() {
        let path =
            std::env::temp_dir().join(format!("redku-greeter-numlock-test-{}", std::process::id()));
        std::env::set_var("REDKU_GREETER_NUMLOCK_FILE", &path);
        publish_greeter_numlock(false);
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "off");
        publish_greeter_numlock(true);
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "on");
        std::env::remove_var("REDKU_GREETER_NUMLOCK_FILE");
        let _ = std::fs::remove_file(path);
    }
}
