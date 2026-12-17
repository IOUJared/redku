//! Test doubles shared by the host crate's tests, mirroring
//! `ryoku/cli/internal/host/testutil_test.go` (`fakeRunner`, `testApp`,
//! `argv`): a recording runner, a captured-output pair, and the command
//! renderer. Compiled only under `cargo test`.

#![cfg(test)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use crate::app::Config;
use crate::runner::{Command, Result, Runner, SignalError};

/// A per-command answerer, mirroring Go's `fakeRunner.answer` closure: it
/// sees a command and returns its outcome instead of the canned `results`
/// queue. Named so the `FakeRunner` field stays readable.
pub type AnswerFn = Box<dyn Fn(&Command) -> Result>;

/// A recording runner: remembers every command, reports which programs exist
/// on `$PATH`, and replays canned results in order. Its state is shared
/// (`Rc<RefCell<..>>`) and it is `Clone`, so a test clones it into the app
/// and keeps a handle to inspect the commands afterwards, exactly as Go
/// tests read `fakeRunner.commands`.
#[derive(Clone)]
pub struct FakeRunner {
    commands: Rc<RefCell<Vec<Command>>>,
    paths: Rc<RefCell<HashMap<String, bool>>>,
    results: Rc<RefCell<VecDeque<Result>>>,
    answer: Rc<RefCell<Option<AnswerFn>>>,
    alive: Rc<RefCell<HashMap<i32, bool>>>,
    signals: Rc<RefCell<Vec<(i32, i32)>>>,
}

impl FakeRunner {
    pub fn new() -> FakeRunner {
        FakeRunner {
            commands: Rc::new(RefCell::new(Vec::new())),
            paths: Rc::new(RefCell::new(HashMap::new())),
            results: Rc::new(RefCell::new(VecDeque::new())),
            answer: Rc::new(RefCell::new(None)),
            alive: Rc::new(RefCell::new(HashMap::new())),
            signals: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn path(&self, name: &str, present: bool) {
        self.paths.borrow_mut().insert(name.to_string(), present);
    }

    pub fn result(&self, result: Result) {
        self.results.borrow_mut().push_back(result);
    }

    /// Installs a per-command answerer, mirroring Go's `fakeRunner.answer`:
    /// it sees every command and returns its outcome instead of the canned
    /// `results` queue. Captured state uses `Rc<RefCell<..>>` interior
    /// mutability, exactly as Go closures mutate their captured locals.
    pub fn set_answer<F: Fn(&Command) -> Result + 'static>(&self, f: F) {
        *self.answer.borrow_mut() = Some(Box::new(f));
    }

    /// Marks `pid` as alive (or dead), mirroring Go's `fakeRunner.alive` map.
    pub fn set_alive(&self, pid: i32, alive: bool) {
        self.alive.borrow_mut().insert(pid, alive);
    }

    pub fn commands(&self) -> Vec<Command> {
        self.commands.borrow().clone()
    }

    /// Forgets every recorded command, mirroring Go tests assigning
    /// `runner.commands = nil` between phases.
    pub fn clear_commands(&self) {
        self.commands.borrow_mut().clear();
    }

    /// The `(pid, signal)` pairs [`Runner::signal_group`] recorded, mirroring
    /// Go's `fakeRunner.signals`.
    pub fn signals(&self) -> Vec<(i32, i32)> {
        self.signals.borrow().clone()
    }
}

impl Default for FakeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner for FakeRunner {
    fn run(&mut self, command: &Command) -> Result {
        self.commands.borrow_mut().push(command.clone());
        if let Some(answer) = self.answer.borrow().as_ref() {
            return answer(command);
        }
        self.results.borrow_mut().pop_front().unwrap_or_default()
    }

    fn look_path(&self, name: &str) -> bool {
        self.paths.borrow().get(name).copied().unwrap_or(false)
    }

    fn signal_group(&mut self, pid: i32, signal: i32) -> std::result::Result<(), SignalError> {
        self.signals.borrow_mut().push((pid, signal));
        Ok(())
    }

    fn alive(&self, pid: i32) -> bool {
        self.alive.borrow().get(&pid).copied().unwrap_or(false)
    }
}

/// A `Write` sink whose bytes tests can read back, mirroring Go's
/// `bytes.Buffer`.
#[derive(Clone)]
pub struct Capture(Rc<RefCell<Vec<u8>>>);

impl Capture {
    pub fn new() -> Capture {
        Capture(Rc::new(RefCell::new(Vec::new())))
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).unwrap()
    }

    /// Empties the buffer, mirroring Go's `bytes.Buffer.Reset()` so a test can
    /// reuse one capture across several verb calls.
    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Builds a host `App` wired to a recording runner, the given env map, and
/// captured stdout/stderr. `snapper_root_config` and `proc_cmdline` default
/// to `/dev/null` so a verb never reads the host; tests mutate them via the
/// `#[cfg(test)]` setters, exactly as Go tests set `app.cfg.*` directly.
pub fn test_app(runner: FakeRunner, env: &[(&str, &str)]) -> (crate::app::App, Capture, Capture) {
    let stdout = Capture::new();
    let stderr = Capture::new();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect();
    let app = crate::app::App::new(Config {
        runner: Some(Box::new(runner)),
        stdout: Some(Box::new(stdout.clone())),
        stderr: Some(Box::new(stderr.clone())),
        getenv: Some(Box::new(move |key: &str| {
            env.get(key).cloned().unwrap_or_default()
        })),
        systemd_runtime_dir: String::new(),
        snapper_root_config: "/dev/null".to_string(),
        proc_cmdline: "/dev/null".to_string(),
        zoneinfo_dir: String::new(),
        localtime_path: String::new(),
        rc_conf_path: String::new(),
        // Go's testApp points X11KeymapPath at os.DevNull so the runit write
        // succeeds without a real xorg.conf.d tree; a test that cares about
        // the X11 file overrides it via `set_x11_keymap_path`.
        x11_keymap_path: "/dev/null".to_string(),
        init_lib_dir: String::new(),
        pam_dir: String::new(),
        vendor_pam_dir: String::new(),
        pam_module_paths: Vec::new(),
        package_table: String::new(),
        pacman_log: String::new(),
        system_service_dir: String::new(),
        system_boot_dir: String::new(),
        system_live_dir: String::new(),
        service_manifest: String::new(),
        systemd_system_dir: String::new(),
        systemd_user_dir: String::new(),
        service_state_dir: String::new(),
        passwd_path: String::new(),
        group_path: String::new(),
        home_root: String::new(),
        runtime_dir: String::new(),
        user_service_dir: String::new(),
        turnstile_env_dir: String::new(),
        uid_set: false,
        uid: 0,
        // Never touch the developer's live session bus from a unit test.
        role_activate: Some(Box::new(|| false)),
        role_claim_parked: Some(Box::new(|| false)),
        phone_modules_load_path: String::new(),
        phone_modprobe_path: String::new(),
        phone_state_path: String::new(),
        phone_copr_dir: String::new(),
        kernel_modules_dir: String::new(),
        stdin: None,
        skeleton_dir: String::new(),
        today: String::new(),
    });
    (app, stdout, stderr)
}

/// Renders a command the way the Go tests compare it: name + space-joined
/// args, mirroring the Go `argv` helper.
pub fn argv(command: &Command) -> String {
    let mut out = command.name.clone();
    for arg in &command.args {
        out.push(' ');
        out.push_str(arg);
    }
    out
}

/// Creates a fresh, process-unique directory under the system temp dir and
/// returns its path, mirroring Go's `t.TempDir()`. The caller cleans it up;
/// uniqueness keeps parallel tests from colliding.
pub fn temp_dir(label: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("redku-host-{label}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// A process-global lock for tests that mutate or read process-global state
/// (the working directory or the environment). `set_current_dir`, `set_var`
/// and `remove_var` are process-wide, so tests that do any of them — or that
/// read `current_dir()`/`vars_os()` and could observe a concurrent mutation —
/// hold this so they never overlap.
pub(crate) fn process_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}
