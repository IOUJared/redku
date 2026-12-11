//! The Hub's window onto the shell daemon's clipboard storage: what the
//! history occupies and the prune that drops everything the user has not
//! starred. Both come from the daemon, which owns the entries and their
//! files. Mirrors `clipboard.go`.

use std::io::Write;

use serde::{Deserialize, Serialize};

use crate::daemonclient::{daemon_call, daemon_call_void};

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
struct ClipboardStats {
    items: i64,
    starred: i64,
    bytes: i64,
    #[serde(rename = "textBytes")]
    text_bytes: i64,
    #[serde(rename = "imageBytes")]
    image_bytes: i64,
    #[serde(rename = "otherBytes")]
    other_bytes: i64,
    /// When the automatic weekly sweep last ran, unix seconds; omitted
    /// when it never has (Go `omitempty`).
    #[serde(rename = "lastPrune", default, skip_serializing_if = "is_zero")]
    last_prune: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

pub fn run_clipboard(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(action) = args.first() else {
        return Err("clipboard needs stats|prune".to_string());
    };
    match action.as_str() {
        "stats" => print_clipboard_stats(out),
        "prune" => {
            // clear is the prune: the daemon drops every unstarred entry
            // and its backing files, and keeps the starred ones.
            daemon_call_void("clipboard.clear", None).map_err(|err| err.to_string())?;
            print_clipboard_stats(out)
        }
        other => Err(format!("clipboard: unknown action {other:?}")),
    }
}

/// Asks the daemon for the storage report and prints it for the page. A
/// daemon that is not answering is an error, never a zeroed report.
fn print_clipboard_stats(out: &mut dyn Write) -> Result<(), String> {
    let result = daemon_call("clipboard.stats", None).map_err(|err| err.to_string())?;
    let stats: ClipboardStats = if result.is_null() {
        ClipboardStats::default()
    } else {
        serde_json::from_value(result)
            .map_err(|_| "clipboard.stats: unreadable daemon result".to_string())?
    };
    let body = serde_json::to_string(&stats).map_err(|err| err.to_string())?;
    out.write_all(body.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn runtime_env(dir: &crate::test_support::TempDir) -> EnvGuard {
        EnvGuard::set(&[("XDG_RUNTIME_DIR", dir.path().as_os_str().to_os_string())])
    }

    fn listen(dir: &crate::test_support::TempDir) -> UnixListener {
        UnixListener::bind(dir.path().join("redku-shell.sock")).expect("listen")
    }

    fn read_request(stream: &std::os::unix::net::UnixStream) -> String {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line.trim().to_string()
    }

    #[test]
    fn daemon_stats_reads_the_report() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("clipboard-daemon");
        let listener = listen(&dir);
        let _env = runtime_env(&dir);

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let request = read_request(&stream);
            let mut writer = &stream;
            writer
                .write_all(b"{\"ok\":true,\"result\":{\"items\":4,\"starred\":1,\"bytes\":300,\"textBytes\":100,\"imageBytes\":200,\"lastPrune\":1700000000}}\n")
                .unwrap();
            tx.send(request).unwrap();
        });

        let mut out: Vec<u8> = Vec::new();
        run_clipboard(&["stats".to_string()], &mut out).unwrap();
        assert_eq!(rx.recv().unwrap(), "call clipboard.stats");

        let stats: ClipboardStats = serde_json::from_slice(out.trim_ascii()).unwrap();
        assert_eq!(
            stats,
            ClipboardStats {
                items: 4,
                starred: 1,
                bytes: 300,
                text_bytes: 100,
                image_bytes: 200,
                other_bytes: 0,
                last_prune: 1700000000,
            }
        );
    }

    #[test]
    fn daemon_error_surfaces_not_a_zeroed_report() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("clipboard-error");
        let listener = listen(&dir);
        let _env = runtime_env(&dir);

        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let _ = read_request(&stream);
            let mut writer = &stream;
            writer
                .write_all(b"{\"ok\":false,\"error\":\"unknown method: clipboard.stats\"}\n")
                .unwrap();
        });

        let mut out: Vec<u8> = Vec::new();
        let err = run_clipboard(&["stats".to_string()], &mut out).unwrap_err();
        assert!(err.contains("unknown method"), "{err}");
        assert!(out.is_empty(), "an error must not print a zeroed report");

        // The decode half of the Go test (already pinned in daemonclient):
        // a valid reply decodes, an error reply surfaces its message.
        let value = crate::daemonclient::decode_call_reply(
            "clipboard",
            r#"{"ok":true,"result":{"items":2,"bytes":10}}"#,
        )
        .unwrap();
        let decoded: ClipboardStats = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.items, 2);
        assert_eq!(decoded.bytes, 10);
    }

    #[test]
    fn daemon_call_without_daemon_errors() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("clipboard-down");
        let _env = runtime_env(&dir);

        let mut out: Vec<u8> = Vec::new();
        let err = run_clipboard(&["stats".to_string()], &mut out).unwrap_err();
        assert!(!err.is_empty());
        assert!(out.is_empty());
    }

    #[test]
    fn prune_prints_post_prune_stats() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("clipboard-prune");
        let listener = listen(&dir);
        let _env = runtime_env(&dir);

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            for i in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                seen.push(read_request(&stream));
                let mut writer = &stream;
                if i == 0 {
                    writer.write_all(b"{\"ok\":true}\n").unwrap();
                } else {
                    writer
                        .write_all(
                            b"{\"ok\":true,\"result\":{\"items\":3,\"starred\":1,\"bytes\":42}}\n",
                        )
                        .unwrap();
                }
            }
            tx.send(seen).unwrap();
        });

        let mut out: Vec<u8> = Vec::new();
        run_clipboard(&["prune".to_string()], &mut out).unwrap();
        let stats: ClipboardStats = serde_json::from_slice(out.trim_ascii()).unwrap();
        assert_eq!(stats.items, 3);
        assert_eq!(stats.bytes, 42);

        let seen = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(seen, vec!["call clipboard.clear", "call clipboard.stats"]);
    }

    #[test]
    fn unknown_and_missing_actions_error() {
        let mut out: Vec<u8> = Vec::new();
        assert_eq!(
            run_clipboard(&[], &mut out).unwrap_err(),
            "clipboard needs stats|prune"
        );
        assert_eq!(
            run_clipboard(&["bogus".to_string()], &mut out).unwrap_err(),
            "clipboard: unknown action \"bogus\""
        );
    }
}
