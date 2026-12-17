//! End-to-end wire tests for the `workspace` verb: the real binary talks to a
//! fake Hyprland request socket, installed both as the provider and under
//! the neutral `redku-workspace` symlink name. Mutating verbs are exercised
//! here against recorded dispatch bytes without touching a live session.

use std::io::{Read, Write};
use std::os::unix::fs::symlink;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

struct FakeHyprland {
    runtime: PathBuf,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeHyprland {
    fn start(dispatch_reply: &'static str) -> FakeHyprland {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "redku-workspace-socket-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let sig_dir = dir.join("hypr").join("fakesig");
        std::fs::create_dir_all(&sig_dir).unwrap();
        let listener = UnixListener::bind(sig_dir.join(".socket.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_stop = Arc::clone(&stop);
        let server_requests = Arc::clone(&requests);
        let server = std::thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = serve(stream, dispatch_reply, &server_requests);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        FakeHyprland {
            runtime: dir,
            stop,
            server: Some(server),
            requests,
        }
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            (
                "XDG_RUNTIME_DIR".to_string(),
                self.runtime.to_string_lossy().into_owned(),
            ),
            (
                "HYPRLAND_INSTANCE_SIGNATURE".to_string(),
                "fakesig".to_string(),
            ),
        ]
    }

    fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

impl Drop for FakeHyprland {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
        let _ = std::fs::remove_dir_all(&self.runtime);
    }
}

fn serve(
    mut stream: UnixStream,
    dispatch_reply: &str,
    requests: &Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    let mut request = String::new();
    stream.read_to_string(&mut request)?;
    // A liveness probe dials the socket and closes without a request.
    if request.is_empty() {
        return Ok(());
    }
    requests.lock().unwrap().push(request.clone());
    let reply = match request.as_str() {
        "j/activeworkspace" => "{\"id\":11,\"name\":\"11\"}",
        "j/activewindow" => "{\"address\":\"0xabc\",\"workspace\":{\"id\":11,\"name\":\"11\"}}",
        "j/monitors" => "[{\"focused\":true,\"specialWorkspace\":{\"id\":0,\"name\":\"\"}}]",
        "j/clients" => "[{\"address\":\"0xtop\",\"focusHistoryID\":1,\"workspace\":{\"id\":11,\"name\":\"11\"}}]",
        _ if request.starts_with("dispatch ") => dispatch_reply,
        _ => "[]",
    };
    stream.write_all(reply.as_bytes())
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_redku-wm-hyprland"))
}

fn neutral_link(dir: &Path) -> PathBuf {
    let link = dir.join("redku-workspace");
    let exe = std::fs::canonicalize(binary()).unwrap();
    symlink(&exe, &link).unwrap();
    link
}

fn run(fake: &FakeHyprland, program: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(program);
    command.args(args);
    for (key, value) in fake.env() {
        command.env(key, value);
    }
    command.output().unwrap()
}

#[test]
fn neutral_symlink_reads_the_desktop_over_the_request_socket() {
    let fake = FakeHyprland::start("ok");
    let link = neutral_link(&fake.runtime);
    let out = run(&fake, &link, &["desktop"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n");
    assert!(out.stderr.is_empty());
    assert_eq!(fake.take_requests(), ["j/activeworkspace"]);
}

#[test]
fn focus_and_move_dispatch_exact_socket_bytes() {
    let fake = FakeHyprland::start("ok");
    let provider = binary();
    let link = neutral_link(&fake.runtime);

    for (program, verb) in [(&provider, ["workspace"]), (&link, ["focus"])] {
        let focus_args: Vec<&str> = if verb[0] == "workspace" {
            vec!["workspace", "focus", "3"]
        } else {
            vec!["focus", "3"]
        };
        let focus = run(&fake, program, &focus_args);
        assert_eq!(focus.status.code(), Some(0), "{focus:?}");
        assert_eq!(
            fake.take_requests(),
            [
                "j/activeworkspace",
                "dispatch hl.dsp.focus({ workspace = 13 })"
            ]
        );

        let mover_args: Vec<&str> = if verb[0] == "workspace" {
            vec!["workspace", "move", "2"]
        } else {
            vec!["move", "2"]
        };
        let mover = run(&fake, program, &mover_args);
        assert_eq!(mover.status.code(), Some(0), "{mover:?}");
        assert_eq!(
            fake.take_requests(),
            [
                "j/activeworkspace",
                "dispatch hl.dsp.window.move({ workspace = 12 })"
            ]
        );
    }

    let silent = run(&fake, &link, &["movesilent", "7"]);
    assert_eq!(silent.status.code(), Some(0), "{silent:?}");
    assert_eq!(
        fake.take_requests(),
        [
            "j/activeworkspace",
            "j/activewindow",
            "dispatch hl.dsp.window.move({ workspace = \"17\", window = \"address:0xabc\", follow = false })"
        ]
    );
}

#[test]
fn hide_and_scratch_dispatch_exact_socket_bytes() {
    let fake = FakeHyprland::start("ok");
    let link = neutral_link(&fake.runtime);

    let hide = run(&fake, &link, &["hide"]);
    assert_eq!(hide.status.code(), Some(0), "{hide:?}");
    assert_eq!(
        fake.take_requests(),
        [
            "j/activewindow",
            "j/activeworkspace",
            "dispatch hl.dsp.window.move({ workspace = \"special:scratch\", silent = true })",
            "j/monitors",
            "dispatch hl.dsp.focus({ workspace = 11 })"
        ]
    );

    let scratch = run(&fake, &link, &["scratch"]);
    assert_eq!(scratch.status.code(), Some(0), "{scratch:?}");
    assert_eq!(
        fake.take_requests(),
        [
            "j/activeworkspace",
            "dispatch hl.dsp.workspace.toggle_special(\"scratch\")",
            "j/monitors",
            "j/clients",
            "dispatch hl.dsp.focus({ window = \"address:0xtop\" })"
        ]
    );
}

#[test]
fn a_non_ok_dispatch_reply_fails_the_command() {
    let fake = FakeHyprland::start("Invalid dispatcher");
    let link = neutral_link(&fake.runtime);
    let out = run(&fake, &link, &["focus", "3"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("hyprctl dispatch hl.dsp.focus({ workspace = 13 })"),
        "{stderr}"
    );
    assert!(stderr.contains("Invalid dispatcher"), "{stderr}");
}
