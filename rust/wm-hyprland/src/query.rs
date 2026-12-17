//! Hyprland request-socket traffic: the JSON read `hyprctl -j` sends and the
//! `dispatch` command keybinds send, written straight to `.socket.sock` so a
//! refresh or dispatcher launches no process. Commands that are not a JSON
//! query or a dispatch stay on `ctl`. Mirrors `ryoku/wm/hyprland/query.go`
//! for the JSON read and extends it with the dispatcher path.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::session::run_dir;

pub fn socket_query(args: &[String]) -> Result<Vec<u8>, String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    socket_query_in(&run_dir(), &sig, args)
}

/// Writes one request to the instance's request socket and reads the whole
/// reply. A missing signature or socket is an error labelled with `request`
/// so a caller's diagnostic names the command that failed.
fn socket_request_in(dir: &Path, sig: &str, request: &str) -> Result<Vec<u8>, String> {
    if sig.is_empty() {
        return Err("no live Hyprland session".to_string());
    }
    let path = dir.join(sig).join(".socket.sock");
    let mut conn = std::os::unix::net::UnixStream::connect(&path)
        .map_err(|err| format!("{request}: {err}"))?;
    let timeout = Some(Duration::from_millis(500));
    let _ = conn.set_read_timeout(timeout);
    let _ = conn.set_write_timeout(timeout);
    conn.write_all(request.as_bytes())
        .map_err(|err| format!("{request}: {err}"))?;
    let _ = conn.shutdown(std::net::Shutdown::Write);
    let mut out = Vec::new();
    conn.read_to_end(&mut out)
        .map_err(|err| format!("{request}: {err}"))?;
    Ok(out)
}

fn socket_query_in(dir: &Path, sig: &str, args: &[String]) -> Result<Vec<u8>, String> {
    if sig.is_empty() {
        return Err("no live Hyprland session".to_string());
    }
    socket_request_in(dir, sig, &format!("j/{}", args.join(" ")))
}

/// Sends a Hyprland state-changing command (the `hyprctl <args...>` wire
/// form, e.g. `dispatch hl.dsp.focus(...)`) over the request socket. Hyprland
/// reports success as exactly `ok`; any other reply (an `error:` line, an
/// invalid-dispatcher message, an empty close) is a failure, so a failure
/// cannot hide behind wording or a locale that lacks the `error` prefix.
pub fn socket_ctl_in(dir: &Path, sig: &str, args: &[String]) -> Result<Vec<u8>, String> {
    if sig.is_empty() {
        return Err("no live Hyprland session".to_string());
    }
    let request = args.join(" ");
    let out = socket_request_in(dir, sig, &request)?;
    let reply = String::from_utf8_lossy(&out).into_owned();
    let trimmed = reply.trim();
    if trimmed != "ok" {
        let detail = if trimmed.is_empty() {
            "empty reply"
        } else {
            trimmed
        };
        return Err(format!("hyprctl {request}: {detail}"));
    }
    Ok(out)
}

pub fn socket_ctl(args: &[String]) -> Result<Vec<u8>, String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    socket_ctl_in(&run_dir(), &sig, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_exact_json_request_bytes() {
        let dir = std::env::temp_dir().join(format!("redku-wm-query-test-{}", std::process::id()));
        let sig_dir = dir.join("testsig");
        std::fs::create_dir_all(&sig_dir).unwrap();
        let socket_path = sig_dir.join(".socket.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            conn.read_to_end(&mut request).unwrap();
            conn.write_all(b"[{\"name\":\"DP-1\"}]").unwrap();
            request
        });
        let out = socket_query_in(&dir, "testsig", &["monitors".into(), "all".into()]).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "[{\"name\":\"DP-1\"}]");
        assert_eq!(server.join().unwrap(), b"j/monitors all");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_sends_plain_command_bytes_and_accepts_ok() {
        let dir = std::env::temp_dir().join(format!(
            "redku-wm-query-dispatch-test-{}",
            std::process::id()
        ));
        let sig_dir = dir.join("testsig");
        std::fs::create_dir_all(&sig_dir).unwrap();
        let socket_path = sig_dir.join(".socket.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            conn.read_to_end(&mut request).unwrap();
            conn.write_all(b"ok\n").unwrap();
            request
        });
        let args = vec![
            "dispatch".to_string(),
            "hl.dsp.focus({ workspace = 1 })".to_string(),
        ];
        let out = socket_ctl_in(&dir, "testsig", &args).unwrap();
        assert_eq!(String::from_utf8_lossy(&out), "ok\n");
        assert_eq!(
            server.join().unwrap(),
            b"dispatch hl.dsp.focus({ workspace = 1 })"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_error_reply_becomes_an_error() {
        let dir = std::env::temp_dir().join(format!(
            "redku-wm-query-dispatch-error-test-{}",
            std::process::id()
        ));
        let sig_dir = dir.join("testsig");
        std::fs::create_dir_all(&sig_dir).unwrap();
        let socket_path = sig_dir.join(".socket.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            conn.read_to_end(&mut request).unwrap();
            conn.write_all(b"error: bad dispatcher").unwrap();
        });
        let args = vec!["dispatch".to_string(), "nonsense".to_string()];
        let err = socket_ctl_in(&dir, "testsig", &args).unwrap_err();
        assert!(err.contains("hyprctl dispatch nonsense"), "{err}");
        assert!(err.contains("error: bad dispatcher"), "{err}");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_reply_without_the_error_prefix_is_still_a_failure() {
        for reply in [&b"Invalid dispatcher"[..], &b""[..]] {
            let dir = std::env::temp_dir().join(format!(
                "redku-wm-query-dispatch-reply-test-{}-{}",
                std::process::id(),
                reply.len()
            ));
            let sig_dir = dir.join("testsig");
            std::fs::create_dir_all(&sig_dir).unwrap();
            let socket_path = sig_dir.join(".socket.sock");
            let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
            let reply = reply.to_vec();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                conn.read_to_end(&mut request).unwrap();
                conn.write_all(&reply).unwrap();
            });
            let args = vec!["dispatch".to_string(), "nonsense".to_string()];
            let err = socket_ctl_in(&dir, "testsig", &args).unwrap_err();
            assert!(err.contains("hyprctl dispatch nonsense"), "{err}");
            server.join().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn without_session_fails() {
        assert_eq!(
            socket_query_in(Path::new("/tmp"), "", &["monitors".into()]).unwrap_err(),
            "no live Hyprland session"
        );
    }
}
