//! The request-socket JSON read: the request `hyprctl -j` sends, written
//! straight to `.socket.sock` so a refresh launches no process. Commands
//! that change state stay on `ctl`. Mirrors
//! `ryoku/wm/hyprland/query.go`.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::session::run_dir;

pub fn socket_query(args: &[String]) -> Result<Vec<u8>, String> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    socket_query_in(&run_dir(), &sig, args)
}

fn socket_query_in(dir: &Path, sig: &str, args: &[String]) -> Result<Vec<u8>, String> {
    if sig.is_empty() {
        return Err("no live Hyprland session".to_string());
    }
    let request = format!("j/{}", args.join(" "));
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
    fn without_session_fails() {
        assert_eq!(
            socket_query_in(Path::new("/tmp"), "", &["monitors".into()]).unwrap_err(),
            "no live Hyprland session"
        );
    }
}
