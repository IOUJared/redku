//! Wi-Fi join via the shell daemon; the passphrase travels on stdin,
//! never argv. Exit 3 when the daemon did not run the join.
//!
//! `redku-hub wifi connect <ssid>`: the shell daemon owns Wi-Fi joins
//! (the bar's popout uses the same call), so the Hub goes through it. The
//! SSID's saved profiles, which the new passphrase replaces, are deleted
//! only once the daemon's socket accepts the connection — the daemon is
//! dialed before any `nmcli` profile delete runs. A join the daemon could
//! not run for any reason other than a rejected passphrase exits with
//! `WIFI_EXIT_DAEMON_DOWN`, so the page can still join through nmcli.
//! Mirrors `wifi.go`.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::Command;
use std::time::Duration;

use crate::daemonclient::{call_on, dial_daemon, DaemonError};

pub const WIFI_EXIT_DAEMON_DOWN: i32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum WifiError {
    DaemonDown,
    JoinNotRun(String),
    Message(String),
}

impl std::fmt::Display for WifiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WifiError::DaemonDown => write!(
                f,
                "the shell daemon is not answering; is the Redku session running?"
            ),
            WifiError::JoinNotRun(detail) => {
                write!(f, "the shell daemon could not run the join: {detail}")
            }
            WifiError::Message(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for WifiError {}

/// The daemon's activation-failed text, the one answer that means
/// NetworkManager refused the passphrase.
const JOIN_REJECTED: &str = "could not connect (check the password)";

/// Outlasts the daemon's own 30-second wait for the activation.
const JOIN_TIMEOUT: Duration = Duration::from_secs(40);

pub fn run_wifi(
    args: &[String],
    stdin: &mut dyn Read,
    _out: &mut dyn Write,
) -> Result<(), WifiError> {
    if args.len() < 2 || args[0] != "connect" || args[1].is_empty() {
        return Err(WifiError::Message(
            "wifi needs connect <ssid> [--eap peap|ttls] [--phase2 <auth>] [--ca-cert <path>] [--domain <suffix>]"
                .to_string(),
        ));
    }
    let ssid = &args[1];
    let (method, phase2, ca_cert, domain) = parse_eap_flags(&args[2..])?;
    let (pw, identity) = read_secrets(stdin)?;
    // Dial first: profile deletes below must not run unless the daemon
    // answered the connection.
    let mut conn = dial_daemon().map_err(|err| match err {
        DaemonError::Down => WifiError::DaemonDown,
        DaemonError::Failed(message) => WifiError::Message(message),
    })?;
    replace_profiles(ssid);
    let mut call_args = serde_json::json!({ "ssid": ssid, "password": pw });
    if !identity.is_empty() {
        call_args["enterprise"] = serde_json::json!({
            "identity": identity,
            "method": method,
            "phase2": phase2,
            "caCert": ca_cert,
            "domain": domain,
        });
    }
    match call_on(
        &mut conn,
        "network.wifiConnect",
        Some(&call_args),
        JOIN_TIMEOUT,
    ) {
        Ok(_) => Ok(()),
        Err(err) => {
            let message = err.to_string();
            if message.contains(JOIN_REJECTED) {
                Err(WifiError::Message(message))
            } else {
                Err(WifiError::JoinNotRun(message))
            }
        }
    }
}

/// The enterprise flags after the SSID: `--eap`, `--phase2`,
/// `--ca-cert`, `--domain`, each `--flag value` or `--flag=value`.
fn parse_eap_flags(args: &[String]) -> Result<(String, String, String, String), WifiError> {
    let (mut method, mut phase2, mut ca_cert, mut domain) =
        (String::new(), String::new(), String::new(), String::new());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let (flag, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let slot = match flag {
            "--eap" => &mut method,
            "--phase2" => &mut phase2,
            "--ca-cert" => &mut ca_cert,
            "--domain" => &mut domain,
            other => return Err(WifiError::Message(format!("unexpected argument {other:?}"))),
        };
        match inline {
            Some(value) => *slot = value,
            None => {
                i += 1;
                let Some(value) = args.get(i) else {
                    return Err(WifiError::Message(format!(
                        "flag needs an argument: {flag}"
                    )));
                };
                *slot = value.clone();
            }
        }
        i += 1;
    }
    Ok((method, phase2, ca_cert, domain))
}

/// Takes the passphrase from the first line of stdin and an enterprise
/// username from the second, where the page writes them before
/// closing it. Only the trailing newlines are stripped, as in Go.
fn read_secrets(stdin: &mut dyn Read) -> Result<(String, String), WifiError> {
    let mut reader = BufReader::new(stdin);
    let read_line = |reader: &mut BufReader<&mut dyn Read>| -> Result<String, WifiError> {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|err| WifiError::Message(err.to_string()))?;
        Ok(line.strip_suffix('\n').unwrap_or(&line).to_string())
    };
    let pw = read_line(&mut reader)?;
    if pw.is_empty() {
        return Err(WifiError::Message("no passphrase on stdin".to_string()));
    }
    let identity = read_line(&mut reader)?;
    Ok((pw, identity))
}

/// Deletes every saved Wi-Fi profile that joins `ssid`, matched by the
/// SSID it joins rather than its name: NetworkManager names a second
/// profile `<ssid> 1`, and an imported one can carry any name. A hotspot
/// (mode ap) is not a saved network, even when it shares the name.
fn replace_profiles(ssid: &str) {
    let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "UUID,TYPE", "connection", "show"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let mut args: Vec<String> = vec!["connection".to_string(), "delete".to_string()];
    let listing = String::from_utf8_lossy(&out.stdout);
    for line in listing.split('\n') {
        let Some((uuid, typ)) = line.split_once(':') else {
            continue;
        };
        if typ != "802-11-wireless" {
            continue;
        }
        let Ok(got) = Command::new("nmcli")
            .args([
                "-e",
                "no",
                "-g",
                "802-11-wireless.mode,802-11-wireless.ssid",
                "connection",
                "show",
                "uuid",
                uuid,
            ])
            .output()
        else {
            continue;
        };
        if !got.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&got.stdout);
        let text = text.strip_suffix('\n').unwrap_or(&text);
        let (mode, joined_ssid) = match text.split_once('\n') {
            Some((mode, rest)) => (mode, rest),
            None => (text, ""),
        };
        if mode != "ap" && joined_ssid == ssid {
            args.push("uuid".to_string());
            args.push(uuid.to_string());
        }
    }
    if args.len() > 2 {
        let _ = Command::new("nmcli").args(&args).status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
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

    /// An nmcli stub that logs every invocation (one line per call) to
    /// `log` and answers the profile listing `replace_profiles` asks for:
    /// one saved wireless profile whose SSID is "Cafe".
    fn nmcli_stub(dir: &crate::test_support::TempDir, log: &std::path::Path) {
        let script = format!(
            "#!/bin/sh\n\
             printf 'nmcli %s\\n' \"$*\" >> '{log}'\n\
             case \"$*\" in\n\
             *\"UUID,TYPE\"*) printf 'uuid-1:802-11-wireless\\n' ;;\n\
             *\"802-11-wireless.mode\"*) printf 'infrastructure\\nCafe\\n' ;;\n\
             esac\n\
             exit 0\n",
            log = log.display()
        );
        let path = dir.write("nmcli", script.as_bytes());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Answers one call on a private control socket, appends `request` to
    /// `events` when the request line arrives, and hands back the line.
    fn fake_daemon(
        dir: &crate::test_support::TempDir,
        reply: &'static str,
        events: Option<std::path::PathBuf>,
    ) -> std::sync::mpsc::Receiver<String> {
        let listener = UnixListener::bind(dir.path().join("redku-shell.sock")).expect("listen");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(events) = &events {
                use std::io::Write as _;
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(events)
                    .unwrap();
                writeln!(file, "request").unwrap();
            }
            let mut writer = &stream;
            writer.write_all(reply.as_bytes()).unwrap();
            writer.write_all(b"\n").unwrap();
            tx.send(line.trim().to_string()).unwrap();
        });
        rx
    }

    fn run(args: &[&str], stdin: &[u8]) -> Result<(), WifiError> {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut input = std::io::Cursor::new(stdin.to_vec());
        let mut out: Vec<u8> = Vec::new();
        run_wifi(&owned, &mut input, &mut out)
    }

    /// A bin dir holding only the nmcli stub, installed on PATH.
    fn nmcli_env(
        dir: &crate::test_support::TempDir,
        log: &std::path::Path,
    ) -> (crate::test_support::TempDir, EnvGuard) {
        let bin = crate::test_support::TempDir::new("wifi-bin");
        nmcli_stub(&bin, log);
        let env = EnvGuard::set(&[
            ("PATH", bin.path().as_os_str().to_os_string()),
            ("XDG_RUNTIME_DIR", dir.path().as_os_str().to_os_string()),
        ]);
        (bin, env)
    }

    #[test]
    fn connect_sends_the_join_to_the_daemon() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-join");
        let log = dir.path().join("nmcli.log");
        let (_bin, _env) = nmcli_env(&dir, &log);
        let got = fake_daemon(&dir, r#"{"ok":true,"result":null}"#, None);

        run(&["connect", "Cafe: Guest"], b"p a\"ss:1\n").unwrap();

        let req = got.recv().unwrap();
        let rest = req.strip_prefix("call ").expect("call prefix");
        let (method, raw) = rest.split_once(' ').expect("args separator");
        assert_eq!(method, "network.wifiConnect");
        let args: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(args["ssid"], "Cafe: Guest");
        assert_eq!(args["password"], "p a\"ss:1");
    }

    #[test]
    fn connect_reads_only_first_stdin_line() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-first-line");
        let log = dir.path().join("nmcli.log");
        let (_bin, _env) = nmcli_env(&dir, &log);
        let got = fake_daemon(&dir, r#"{"ok":true,"result":null}"#, None);

        run(&["connect", "Cafe"], b"pw\nsecond line is not sent\n").unwrap();
        let req = got.recv().unwrap();
        let rest = req.strip_prefix("call ").expect("call prefix");
        let raw = rest.split_once(' ').unwrap().1;
        let args: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(args["password"], "pw");
    }

    #[test]
    fn connect_surfaces_a_rejected_join() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-rejected");
        let log = dir.path().join("nmcli.log");
        let (_bin, _env) = nmcli_env(&dir, &log);
        let _got = fake_daemon(
            &dir,
            r#"{"ok":false,"error":"could not connect (check the password)"}"#,
            None,
        );

        let err = run(&["connect", "Cafe"], b"wrong\n").unwrap_err();
        match &err {
            WifiError::Message(message) => {
                assert!(message.contains("check the password"), "{message}");
            }
            other => panic!("a rejected passphrase must not be JoinNotRun: {other:?}"),
        }
    }

    #[test]
    fn connect_enterprise_sends_username_and_eap_flags() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-eap");
        let log = dir.path().join("nmcli.log");
        let (_bin, _env) = nmcli_env(&dir, &log);
        let got = fake_daemon(&dir, r#"{"ok":true,"result":null}"#, None);

        run(
            &[
                "connect",
                "eduroam",
                "--eap",
                "ttls",
                "--phase2=pap",
                "--ca-cert",
                "/etc/ca.pem",
                "--domain",
                "uni.edu",
            ],
            b"pw\njared@uni.edu\n",
        )
        .unwrap();

        let req = got.recv().unwrap();
        let raw = req
            .strip_prefix("call ")
            .unwrap()
            .split_once(' ')
            .unwrap()
            .1;
        let args: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(args["ssid"], "eduroam");
        assert_eq!(args["password"], "pw");
        assert_eq!(args["enterprise"]["identity"], "jared@uni.edu");
        assert_eq!(args["enterprise"]["method"], "ttls");
        assert_eq!(args["enterprise"]["phase2"], "pap");
        assert_eq!(args["enterprise"]["caCert"], "/etc/ca.pem");
        assert_eq!(args["enterprise"]["domain"], "uni.edu");
        // Unknown flags are refused before anything is sent.
        assert!(matches!(
            run(&["connect", "Cafe", "--bogus", "x"], b"pw\n"),
            Err(WifiError::Message(_))
        ));
    }

    #[test]
    fn connect_needs_a_passphrase() {
        let mut out: Vec<u8> = Vec::new();
        let mut empty: &[u8] = b"";
        let err = run_wifi(
            &["connect".to_string(), "Cafe".to_string()],
            &mut empty,
            &mut out,
        )
        .unwrap_err();
        assert_eq!(
            err,
            WifiError::Message("no passphrase on stdin".to_string())
        );

        assert!(matches!(
            run(&["connect"], b"pw\n"),
            Err(WifiError::Message(_))
        ));
        assert!(matches!(
            run(&["connect", "Cafe", "extra"], b"pw\n"),
            Err(WifiError::Message(_))
        ));
        assert!(matches!(
            run(&["connect", ""], b"pw\n"),
            Err(WifiError::Message(_))
        ));
    }

    #[test]
    fn replaces_profiles_only_with_the_daemon_up() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-order");
        let log = dir.path().join("events.log");
        let (_bin, _env) = nmcli_env(&dir, &log);
        let got = fake_daemon(&dir, r#"{"ok":true,"result":null}"#, Some(log.clone()));

        run(&["connect", "Cafe"], b"pw\n").unwrap();
        got.recv().unwrap();

        // Profile deletes (nmcli calls) precede the daemon request:
        // replace ran after the dial and before the join was sent.
        let events = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = events.lines().collect();
        let request_at = lines.iter().position(|l| *l == "request").unwrap();
        assert!(request_at > 0, "no nmcli ran before the request: {events}");
        assert!(
            lines[..request_at]
                .iter()
                .any(|l| l.contains("connection delete")),
            "no profile delete before the request: {events}"
        );
    }

    #[test]
    fn keeps_profiles_when_the_daemon_is_down() {
        let _lock = crate::test_support::env_lock();
        let dir = crate::test_support::TempDir::new("wifi-down");
        let log = dir.path().join("nmcli.log");
        let (_bin, _env) = nmcli_env(&dir, &log);

        let err = run(&["connect", "Cafe"], b"pw\n").unwrap_err();
        assert_eq!(err, WifiError::DaemonDown);
        assert!(
            !log.exists(),
            "profiles touched with no daemon: {}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
    }

    #[test]
    fn falls_back_when_the_daemon_cannot_join() {
        let _lock = crate::test_support::env_lock();
        for reply in [
            r#"{"ok":false,"error":"unknown method: network.wifiConnect"}"#,
            r#"{"ok":false,"error":"no wifi device"}"#,
            r#"{"ok":false,"error":"connection timed out"}"#,
            r#"{"ok":false,"error":"802-11-wireless-security.psk: property is invalid"}"#,
        ] {
            let dir = crate::test_support::TempDir::new("wifi-fallback");
            let log = dir.path().join("nmcli.log");
            let (_bin, _env) = nmcli_env(&dir, &log);
            let _got = fake_daemon(&dir, reply, None);

            let err = run(&["connect", "Cafe"], b"pw\n").unwrap_err();
            assert!(
                matches!(err, WifiError::JoinNotRun(_)),
                "reply {reply}: err = {err:?}, want JoinNotRun"
            );
            assert_eq!(WIFI_EXIT_DAEMON_DOWN, 3);
        }
    }
}
