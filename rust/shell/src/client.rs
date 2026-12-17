//! The client half: forward one command line to the daemon and print any
//! reply that isn't a bare "ok". Mirrors `main.go`'s sendCommand.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::daemon::sock_path;

/// How long a keybind client waits for the daemon socket to appear or start
/// accepting after login. Hyprland can run a keybind before the user service
/// has bound its socket; failing immediately there swallowed the press.
const CONNECT_WAIT: Duration = Duration::from_millis(1500);
const CONNECT_STEP: Duration = Duration::from_millis(20);

pub fn send_command(line: &str) -> Result<(), String> {
    send_command_at(&sock_path(), line, CONNECT_WAIT)
}

pub(crate) fn send_command_at(path: &Path, line: &str, wait: Duration) -> Result<(), String> {
    let deadline = Instant::now() + wait;
    let mut conn = loop {
        match UnixStream::connect(path) {
            Ok(conn) => break conn,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::WouldBlock
                ) && Instant::now() < deadline =>
            {
                std::thread::sleep(CONNECT_STEP);
            }
            Err(_) => {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.first() == Some(&"powerprofiles") {
                    return crate::nightlight::direct_powerprofiles_cli(&fields[1..]);
                }
                return Err(format!(
                    "daemon not reachable at {} (is `redku-shell daemon` running?)",
                    path.display()
                ));
            }
        }
    };
    // Generous: a reload waits for the surface to come back and report.
    let _ = conn.set_read_timeout(Some(Duration::from_secs(45)));
    let _ = conn.set_write_timeout(Some(Duration::from_secs(45)));
    conn.write_all(line.as_bytes())
        .and_then(|_| conn.write_all(b"\n"))
        .map_err(|err| err.to_string())?;
    // The daemon writes one reply line and closes; read to EOF.
    let mut data = Vec::new();
    let read_err = conn.read_to_end(&mut data).err();
    if data.is_empty() {
        if let Some(err) = read_err {
            return Err(format!("no reply from the daemon: {err}"));
        }
    }
    let resp = String::from_utf8_lossy(&data).trim().to_string();
    if let Some(message) = resp.strip_prefix("err ") {
        return Err(message.to_string());
    }
    if !resp.is_empty() && resp != "ok" {
        println!("{resp}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn wait_for_line(stream: &mut UnixStream) -> String {
        let mut line = String::new();
        let mut byte = [0u8; 1];
        while stream.read(&mut byte).unwrap() == 1 {
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0] as char);
        }
        line
    }

    #[test]
    fn connect_waits_for_a_starting_daemon() {
        let dir = std::env::temp_dir().join(format!(
            "redku-client-wait-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("redku-shell.sock");
        let server_path = path.clone();
        let server = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let listener = UnixListener::bind(&server_path).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            assert_eq!(wait_for_line(&mut stream), "launcher");
            stream.write_all(b"ok\n").unwrap();
        });
        let started = Instant::now();
        send_command_at(&path, "launcher", Duration::from_millis(800)).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(100));
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_daemon_reports_error_within_the_wait_budget() {
        let dir = std::env::temp_dir().join(format!(
            "redku-client-none-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("redku-shell.sock");
        let started = Instant::now();
        let err = send_command_at(&path, "launcher", Duration::from_millis(60)).unwrap_err();
        assert!(err.contains("daemon not reachable"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
