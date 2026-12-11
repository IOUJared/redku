//! The Hub's one window onto the shell daemon's control socket. Anything
//! the daemon owns must be read and written through the daemon, never by
//! a second writer beside it. Mirrors `daemonclient.go`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum DaemonError {
    /// The daemon is not answering at all.
    Down,
    Failed(String),
}

impl std::fmt::Display for DaemonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DaemonError::Down => write!(
                f,
                "the shell daemon is not answering; is the Redku session running?"
            ),
            DaemonError::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<String> for DaemonError {
    fn from(message: String) -> DaemonError {
        DaemonError::Failed(message)
    }
}

pub fn daemon_sock_path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("redku-shell.sock")
}

/// Opens the control socket. A caller that must not act unless the daemon
/// is up dials first and sends its call on the open connection.
pub fn dial_daemon() -> Result<UnixStream, DaemonError> {
    UnixStream::connect(daemon_sock_path()).map_err(|_| DaemonError::Down)
}

/// Runs one control method on the shell daemon and returns its result
/// (Null when it carries none).
pub fn daemon_call(
    method: &str,
    args: Option<&serde_json::Value>,
) -> Result<serde_json::Value, DaemonError> {
    let mut conn = dial_daemon()?;
    call_on(&mut conn, method, args, Duration::from_secs(3))
}

pub fn daemon_call_void(method: &str, args: Option<&serde_json::Value>) -> Result<(), DaemonError> {
    daemon_call(method, args)?;
    Ok(())
}

/// Sends one call on an open connection and decodes the one-line reply.
pub fn call_on(
    conn: &mut UnixStream,
    method: &str,
    args: Option<&serde_json::Value>,
    timeout: Duration,
) -> Result<serde_json::Value, DaemonError> {
    let _ = conn.set_read_timeout(Some(timeout));
    let _ = conn.set_write_timeout(Some(timeout));
    let mut line = format!("call {method}");
    if let Some(args) = args {
        let encoded = serde_json::to_string(args)
            .map_err(|err| DaemonError::Failed(format!("{method}: {err}")))?;
        line.push(' ');
        line.push_str(&encoded);
    }
    conn.write_all(line.as_bytes())
        .and_then(|_| conn.write_all(b"\n"))
        .map_err(|err| DaemonError::Failed(format!("{method}: {err}")))?;
    let mut reader = BufReader::new(
        conn.try_clone()
            .map_err(|err| DaemonError::Failed(format!("{method}: {err}")))?,
    );
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|err| DaemonError::Failed(format!("{method}: {err}")))?;
    decode_call_reply(method, &reply)
}

/// Turns one reply line into a result or an error (the wire contract,
/// testable without a live daemon).
pub fn decode_call_reply(method: &str, line: &str) -> Result<serde_json::Value, DaemonError> {
    #[derive(serde::Deserialize)]
    struct Reply {
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        result: Option<serde_json::Value>,
        #[serde(default)]
        error: String,
    }
    let reply: Reply = serde_json::from_str(line.trim())
        .map_err(|_| DaemonError::Failed(format!("{method}: unreadable daemon reply")))?;
    if !reply.ok {
        let message = if reply.error.is_empty() {
            "the daemon refused the request".to_string()
        } else {
            reply.error
        };
        return Err(DaemonError::Failed(format!("{method}: {message}")));
    }
    Ok(reply.result.unwrap_or(serde_json::Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_ok_result_and_errors() {
        let value =
            decode_call_reply("clipboard.stats", r#"{"ok":true,"result":{"items":3}}"#).unwrap();
        assert_eq!(value["items"], 3);
        let err = decode_call_reply("powerprofiles.setProfile", r#"{"ok":false,"error":"nope"}"#)
            .unwrap_err();
        assert_eq!(err.to_string(), "powerprofiles.setProfile: nope");
        let err = decode_call_reply("x.y", r#"{"ok":false}"#).unwrap_err();
        assert_eq!(err.to_string(), "x.y: the daemon refused the request");
        let err = decode_call_reply("x.y", "not json").unwrap_err();
        assert_eq!(err.to_string(), "x.y: unreadable daemon reply");
        assert_eq!(
            decode_call_reply("x.y", r#"{"ok":true}"#).unwrap(),
            serde_json::Value::Null
        );
    }

    #[test]
    fn call_round_trip_over_socket_pair() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(&mut server);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), r#"call clipboard.stats {"clear":true}"#);
            server
                .write_all(b"{\"ok\":true,\"result\":{\"items\":1}}\n")
                .unwrap();
        });
        let mut args = serde_json::Map::new();
        args.insert("clear".into(), serde_json::Value::Bool(true));
        let value = call_on(
            &mut client,
            "clipboard.stats",
            Some(&serde_json::Value::Object(args)),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(value["items"], 1);
        handle.join().unwrap();
    }
}
