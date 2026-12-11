//! The client half: forward one command line to the daemon and print any
//! reply that isn't a bare "ok". Mirrors `main.go`'s sendCommand.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::daemon::sock_path;

pub fn send_command(line: &str) -> Result<(), String> {
    let conn = UnixStream::connect(sock_path());
    let mut conn = match conn {
        Ok(conn) => conn,
        Err(_) => {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.first() == Some(&"powerprofiles") {
                return crate::nightlight::direct_powerprofiles_cli(&fields[1..]);
            }
            return Err(format!(
                "daemon not reachable at {} (is `redku-shell daemon` running?)",
                sock_path().display()
            ));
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
