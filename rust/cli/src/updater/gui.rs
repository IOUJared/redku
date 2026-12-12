//! A Hub-driven update runs with no terminal window. `redku update --gui`
//! returns at once, leaving a detached host that gives the real run a
//! pseudo terminal: sudo keys its cached credential to a terminal, so
//! one password, typed into the Hub, covers every escalation. Questions
//! and that password come back through the run-state; the password
//! itself travels over a FIFO. Mirrors
//! `ryoku/cli/internal/updater/gui.go`.

use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{FileTypeExt as _, OpenOptionsExt as _};
use std::os::unix::io::AsRawFd as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::sys;
use crate::updater::runstate::{self, PromptSpec, RunState};
use crate::updater::update::{acquire_update_lock, pkg_bin};

const ERR_AUTH_CANCELLED: &str =
    "the update needs your password to install packages; it was not given";

/// `redku update --gui [--system]`: start the run in the background and
/// return. The detached host is `redku update --gui-host` with the Hub
/// UI env, which flips the real run into Hub mode.
#[allow(dead_code)] // dispatched by the update slice
pub fn gui_update(args: &[String]) -> Result<(), String> {
    if lock_held() {
        return Err(redku_i18n::t(
            "another redku update is already running; wait for it to finish",
        )
        .to_string());
    }
    let self_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&self_exe);
    cmd.arg("update").arg("--gui-host").args(args);
    cmd.stdin(Stdio::from(null.try_clone().map_err(|e| e.to_string())?))
        .stdout(Stdio::from(null.try_clone().map_err(|e| e.to_string())?))
        .stderr(Stdio::from(null))
        .env("REDKU_UPDATE_UI", "hub");
    // SAFETY: setsid in the child before exec detaches it from our session.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let _child = cmd
        .spawn()
        .map_err(|err| redku_i18n::tf("could not start the update: %v", &[&err.to_string()]))?;
    // Released unwaited, like Go's Process.Release: the host reparents
    // to init when this short-lived parent exits.
    Ok(())
}

/// Whether a `redku update` holds the run lock right now.
fn lock_held() -> bool {
    match acquire_update_lock() {
        Ok(Some(file)) => {
            drop(file);
            false
        }
        Ok(None) => false,
        Err(_) => true,
    }
}

/// The detached parent of a Hub-driven run: gives the run a pseudo
/// terminal, drains it, and settles the run-state if the run dies
/// without doing so itself.
#[allow(dead_code)] // dispatched by the update slice (--gui-host)
pub fn gui_host(args: &[String]) -> Result<(), String> {
    let (master, slave) = match open_pty() {
        Ok(pair) => pair,
        Err(err) => {
            runstate::write_state(&RunState {
                phase: "error".to_string(),
                pid: std::process::id() as i64,
                ui: "hub".to_string(),
                beat: runstate::now_ms(),
                error: redku_i18n::tf("could not open a terminal for the update: %v", &[&err]),
                ..RunState::default()
            });
            return Err(err);
        }
    };
    let self_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&self_exe);
    cmd.arg("update").args(args);
    let slave_in = slave.try_clone().map_err(|e| e.to_string())?;
    let slave_out = slave.try_clone().map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::from(slave_in))
        .stdout(Stdio::from(slave_out))
        .stderr(Stdio::from(slave.try_clone().map_err(|e| e.to_string())?));
    // SAFETY: setsid + TIOCSCTTY on fd 0 gives the child the pty as its
    // controlling terminal, before exec.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY, 0);
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return Err(err.to_string()),
    };
    drop(slave);
    let child_pid = child.id() as i64;
    // Drain the pty so the run never blocks on a full buffer.
    if let Ok(mut drain) = master.try_clone() {
        std::thread::spawn(move || {
            let mut sink = io::sink();
            let _ = io::copy(&mut drain, &mut sink);
        });
    }
    let wait_err = match child.wait() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(sys::exit_status_string(&status)),
        Err(err) => Some(err.to_string()),
    };
    drop(master);
    if let Some(state) = runstate::read_state() {
        if state.pid == child_pid && matches!(state.phase.as_str(), "running" | "prompt" | "auth") {
            let why = match &wait_err {
                Some(err) => redku_i18n::tf(
                    "The update stopped before it finished (%v).",
                    &[&err.as_str()],
                ),
                None => redku_i18n::t("The update stopped before it finished.").to_string(),
            };
            crate::updater::watch::clear_orphaned_run(state, &why);
        }
    }
    Ok(())
}

fn open_pty() -> Result<(File, File), String> {
    let master = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open("/dev/ptmx")
        .map_err(|e| e.to_string())?;
    let mut unlock: libc::c_int = 0;
    // SAFETY: master is a live ptmx fd; unlock is a valid int slot.
    let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSPTLCK, &mut unlock) };
    if rc != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let mut n: libc::c_uint = 0;
    // SAFETY: same.
    let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGPTN, &mut n) };
    if rc != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    let slave = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(format!("/dev/pts/{n}"))
        .map_err(|e| e.to_string())?;
    let mut ws = libc::winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: ws is sized for the winsize ioctl.
    unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &mut ws) };
    Ok((master, slave))
}

/// Caches the sudo credential for a Hub-driven run: a box that needs no
/// password is let straight through; otherwise the Hub asks, and
/// `sudo -S -v` checks the answer, three tries, as sudo itself allows.
#[allow(dead_code)] // called by the update slice's Hub path
pub fn authorize_gui() -> Result<(), String> {
    if sudo_validate(None) {
        return Ok(());
    }
    let title = redku_i18n::t("Authorize the update").to_string();
    let detail =
        redku_i18n::t("Redku needs your password to take a snapshot and install packages.")
            .to_string();
    let mut refused = String::new();
    for attempt in 0..3 {
        let spec = PromptSpec {
            id: format!("sudo-{}", attempt + 1),
            kind: "secret".to_string(),
            title: title.clone(),
            detail: detail.clone(),
            options: Vec::new(),
            error: refused.clone(),
        };
        let Some(secret) = ask_secret(&spec, 15 * 60 * 1000) else {
            return Err(ERR_AUTH_CANCELLED.to_string());
        };
        if sudo_validate(Some(&secret)) {
            return Ok(());
        }
        refused = redku_i18n::t("That password was not accepted.").to_string();
    }
    Err(redku_i18n::t("the password was not accepted three times").to_string())
}

fn sudo_validate(secret: Option<&str>) -> bool {
    let mut cmd = Command::new("sudo");
    if secret.is_none() {
        cmd.args(["-n", "-v"]);
    } else {
        cmd.args(["-S", "-p", "", "-v"]);
        cmd.stdin(Stdio::piped());
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return false,
    };
    if let Some(secret) = secret {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{secret}");
        }
    }
    child.wait().is_ok_and(|s| s.success())
}

fn secret_path() -> String {
    PathBuf::from(runstate::runtime_dir())
        .join("redku-update-secret")
        .to_string_lossy()
        .into_owned()
}

/// Publishes a secret prompt and waits for the Hub to answer over the
/// FIFO. An empty answer is a cancel; so is the timeout.
fn ask_secret(spec: &PromptSpec, timeout_ms: i64) -> Option<String> {
    let path = secret_path();
    let _ = std::fs::remove_file(&path);
    let c_path = std::ffi::CString::new(path.as_str()).ok()?;
    // SAFETY: mkfifo with a valid C string path.
    if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
        return None;
    }
    runstate::progress().ask(spec.clone());
    let (tx, rx) = mpsc::channel::<String>();
    let reader_path = path.clone();
    std::thread::spawn(move || {
        let Ok(file) = std::fs::File::open(&reader_path) else {
            let _ = tx.send(String::new());
            return;
        };
        let mut buf = Vec::new();
        let _ = file.take(4096).read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        let _ = tx.send(text);
    });
    let answer = match rx.recv_timeout(Duration::from_millis(timeout_ms.max(0) as u64)) {
        Ok(text) => {
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // open the write end ourselves so the reader's blocked open
            // returns
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path);
            let _ = rx.recv();
            None
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
    };
    runstate::progress().resume();
    let _ = std::fs::remove_file(&path);
    answer
}

/// `redku update --auth [--cancel]`: hand the password the Hub read (one
/// line on stdin) to the run waiting for it.
#[allow(dead_code)] // dispatched by the update slice (--auth)
pub fn deliver_secret(cancel: bool) -> Result<(), String> {
    let path = secret_path();
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|_| redku_i18n::t("no update is waiting for a password").to_string())?;
    let is_fifo = metadata.file_type().is_fifo();
    let uid = std::os::unix::fs::MetadataExt::uid(&metadata);
    // SAFETY: getuid is async-signal-safe and infallible.
    let my_uid = unsafe { libc::getuid() };
    if !is_fifo || uid != my_uid {
        return Err(redku_i18n::t("no update is waiting for a password").to_string());
    }
    let secret = if cancel {
        String::new()
    } else {
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(_) => line.trim_end_matches(['\r', '\n']).to_string(),
            Err(err) => return Err(err.to_string()),
        }
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(|_| redku_i18n::t("no update is waiting for a password").to_string())?;
    file.write_all(secret.as_bytes()).map_err(|e| e.to_string())
}

/// Brings the Hub back after the update replaced the desktop under it.
#[allow(dead_code)] // called by the update slice's finish path
pub fn reopen_hub() {
    if runstate::update_ui() != "hub" {
        return;
    }
    let mut cmd = Command::new(pkg_bin("redku-shell"));
    cmd.args(["hub", "open"]);
    // SAFETY: setsid in the child detaches it from our session.
    unsafe {
        use std::os::unix::process::CommandExt as _;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    // Released unwaited: the Hub outlives us.
    let _ = cmd.spawn();
}
