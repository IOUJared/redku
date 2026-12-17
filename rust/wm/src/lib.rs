//! The seam between the Redku desktop and the window manager under it: a
//! provider binary speaks the contract verbs, and nothing else needs to
//! know which compositor is running. Mirrors `ryoku/wm` (client.go).
//!
//! Consumers ask what the compositor can do, never which one it is.

pub mod binds;
pub mod compat;
pub mod cursor;
pub mod detect;
pub mod greeter;
pub mod numberrow;
pub mod reclaim;
pub mod touchpad;

use std::io::{BufRead, BufReader, Read};
use std::os::unix::io::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub use compat::Compatibility;
pub use detect::Detection;
pub use redku_wm_protocol as protocol;

/// Errors a provider call can return. `NoProvider` is not fatal: callers
/// treat it as "no compositor features". `Unsupported` is a different
/// message to a user than `NoProvider`: the provider is there, the
/// compositor just cannot do that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WmError {
    NoProvider,
    Unsupported(String),
    Provider(String),
}

impl std::fmt::Display for WmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WmError::NoProvider => write!(f, "no window manager provider available"),
            WmError::Unsupported(detail) => {
                write!(f, "window manager does not support this action: {detail}")
            }
            WmError::Provider(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for WmError {}

pub type Result<T> = std::result::Result<T, WmError>;

fn provider_error(message: String) -> WmError {
    WmError::Provider(message)
}

/// Whether `bin` resolves on PATH (an empty name never does).
pub fn look_path(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(bin);
        is_executable(&candidate)
    })
}

pub(crate) fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.mode() & 0o111 != 0,
        Err(_) => false,
    }
}

// The provider runs in its own process group and dies with us: a cancelled
// watch must not leave a compositor query behind. Isolated unsafe; the
// pre-exec closure only calls setpgid/prctl on the child about to exec.
extern "C" {
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn prctl(option: i32, arg2: usize) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

const PR_SET_PDEATHSIG: i32 = 1;
const SIGTERM: i32 = 15;
const SIGKILL: i32 = 9;

fn configure_child(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs in the forked child before exec and calls
    // only async-signal-safe setpgid/prctl.
    unsafe {
        command.pre_exec(|| {
            setpgid(0, 0);
            prctl(PR_SET_PDEATHSIG, SIGTERM as usize);
            Ok(())
        });
    }
}

fn kill_group(child: &Child) {
    // SAFETY: pid is our spawned child (group leader via setpgid); ESRCH
    // (already gone) is ignored by the caller semantics.
    unsafe {
        kill(-(child.id() as i32), SIGKILL);
    }
}

/// Resolves the provider binary once and speaks the verbs to it. Safe for
/// concurrent use; a successful Caps probe is cached for the process
/// lifetime, a failed probe is not, so a daemon that asked before the
/// provider was answering re-probes on the next call.
pub struct Client {
    detection: Detection,
    bin: String,
    caps_cache: Mutex<Option<protocol::Caps>>,
}

impl Client {
    /// Resolves the active provider without running it, so constructing
    /// one in a daemon's init never blocks on a compositor coming up.
    pub fn open() -> Client {
        let detection = detect::detect();
        let bin = if detection.name.is_empty() {
            String::new()
        } else {
            format!("redku-wm-{}", detection.name)
        };
        Client {
            detection,
            bin,
            caps_cache: Mutex::new(None),
        }
    }

    /// Targets a compositor the caller is not in: the installer preparing
    /// a target, and `redku wm use <name>` previewing a switch.
    pub fn open_named(name: &str) -> Client {
        Client {
            detection: Detection {
                name: name.to_string(),
                live: false,
                source: "explicit".to_string(),
            },
            bin: format!("redku-wm-{name}"),
            caps_cache: Mutex::new(None),
        }
    }

    pub fn detection(&self) -> &Detection {
        &self.detection
    }

    pub fn available(&self) -> bool {
        look_path(&self.bin)
    }

    /// Probes until it succeeds once, then serves the cached answer.
    pub fn caps(&self) -> Result<protocol::Caps> {
        let mut cache = self.caps_cache.lock().expect("caps cache poisoned");
        if let Some(caps) = cache.as_ref() {
            return Ok(caps.clone());
        }
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let out = self.run(&["caps"])?;
        let caps: protocol::Caps =
            serde_json::from_slice(&out).map_err(|err| provider_error(err.to_string()))?;
        *cache = Some(caps.clone());
        Ok(caps)
    }

    /// The gate before offering an affordance. False on a missing provider.
    pub fn can(&self, want: &str) -> bool {
        match self.caps() {
            Ok(caps) => caps.has(want),
            Err(_) => false,
        }
    }

    fn gate(&self, action: &str) -> Result<()> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let need = protocol::action_capability(action);
        if !need.is_empty() && !self.caps()?.has(need) {
            return Err(WmError::Unsupported(action.to_string()));
        }
        Ok(())
    }

    pub fn act(&self, action: &str, args: &[&str]) -> Result<()> {
        self.gate(action)?;
        let mut argv: Vec<&str> = vec!["act", action];
        argv.extend_from_slice(args);
        self.run(&argv)?;
        Ok(())
    }

    /// Act for actions that answer with a value (trimmed).
    pub fn act_output(&self, action: &str, args: &[&str]) -> Result<String> {
        self.act_output_timeout(action, args, None)
    }

    /// `act_output` with an optional wall-clock bound, for the idle and lock
    /// paths, which must not hang on a wedged compositor.
    pub fn act_output_timeout(
        &self,
        action: &str,
        args: &[&str],
        timeout: Option<Duration>,
    ) -> Result<String> {
        self.gate(action)?;
        let mut argv: Vec<&str> = vec!["act", action];
        argv.extend_from_slice(args);
        let out = self.run_timeout(&argv, timeout)?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Hands the neutral store over by path, not stdin.
    pub fn apply(&self, store_path: &str) -> Result<protocol::ApplyReport> {
        self.apply_like(&["apply", store_path], "apply")
    }

    /// Asks what apply could not honour, writing nothing. Ungated.
    pub fn dry_run(&self, store_path: &str) -> Result<protocol::ApplyReport> {
        self.apply_like(&["apply", store_path, "--preview"], "dry run")
    }

    /// Pushes the store live without writing config. Gated on
    /// `liveConfigEval`.
    pub fn preview(&self, store_path: &str) -> Result<protocol::ApplyReport> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        if !self.can(protocol::CAP_LIVE_CONFIG_EVAL) {
            return Err(WmError::Unsupported("preview".to_string()));
        }
        self.apply_like(&["apply", store_path, "--preview"], "preview")
    }

    fn apply_like(&self, argv: &[&str], what: &str) -> Result<protocol::ApplyReport> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let out = self.run(argv)?;
        serde_json::from_slice(&out)
            .map_err(|err| provider_error(format!("{} {what}: {err}", self.bin)))
    }

    /// One full read, for callers that ask a single question and exit.
    pub fn state(&self) -> Result<protocol::Snapshot> {
        self.state_timeout(None)
    }

    /// `state` with an optional wall-clock bound, for the idle and lock
    /// paths, which must not hang on a wedged compositor.
    pub fn state_timeout(&self, timeout: Option<Duration>) -> Result<protocol::Snapshot> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let out = self.run_timeout(&["state"], timeout)?;
        serde_json::from_slice(&out)
            .map_err(|err| provider_error(format!("{} state: {err}", self.bin)))
    }

    /// The provider's default subtree of the neutral store, raw JSON.
    pub fn defaults(&self) -> Result<Vec<u8>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        self.run(&["defaults"])
    }

    /// The provider's exclusive settings rows, each row raw; empty when a
    /// provider declares none.
    pub fn schema(&self) -> Result<Vec<serde_json::Value>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let out = self.run(&["schema"])?;
        let text = String::from_utf8_lossy(&out);
        if text.trim().is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_slice(&out).map_err(|err| provider_error(format!("schema: {err}")))
    }

    /// The effective bind legend the active provider reports.
    pub fn binds(&self) -> Result<Vec<protocol::BindRow>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let out = self.run(&["binds"])?;
        binds::decode_binds(&out)
    }

    /// The wayland-session desktop-entry body for this provider, raw.
    pub fn session(&self) -> Result<Vec<u8>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        self.run(&["session"])
    }

    /// Hands provider-owned foreign-config parsing through unchanged.
    pub fn import(&self, args: &[&str]) -> Result<Vec<u8>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let mut argv: Vec<&str> = vec!["import"];
        argv.extend_from_slice(args);
        self.run(&argv)
    }

    /// Raw provider JSON for the plugin subsystem, capability-gated.
    pub fn plugins(&self, args: &[&str]) -> Result<Vec<u8>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        if !self.can(protocol::CAP_PLUGINS) {
            return Err(WmError::Unsupported("plugins".to_string()));
        }
        let mut argv: Vec<&str> = vec!["plugins"];
        argv.extend_from_slice(args);
        self.run(&argv)
    }

    /// The provider's keyboard lock flags as JSON. A provider with no
    /// lock readout returns its ordinary unknown-verb error, and the
    /// caller shows nothing rather than a guess.
    pub fn locks(&self) -> Result<Vec<u8>> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        self.run(&["locks"])
    }

    /// Scans a plugin tree against the active provider's declarations.
    pub fn compatibility(&self, dir: &str) -> Result<Compatibility> {
        let caps = self.caps()?;
        compat::compatibility_for(dir, &caps.foreign_apis).map_err(provider_error)
    }

    /// Hands the provider an output layout by path. Gated on
    /// `monitorConfig`.
    pub fn apply_outputs(&self, layout_path: &str) -> Result<protocol::ApplyReport> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        if !self.can(protocol::CAP_MONITOR_CONFIG) {
            return Err(WmError::Unsupported("output layout".to_string()));
        }
        self.apply_like(&["outputs", layout_path], "outputs")
    }

    /// Streams frames until the watcher is dropped or the provider exits.
    /// The caller owns restart policy.
    pub fn watch(&self, kinds: &[&str]) -> Result<Watcher> {
        if self.bin.is_empty() {
            return Err(WmError::NoProvider);
        }
        let mut argv: Vec<&str> = vec!["watch"];
        argv.extend_from_slice(kinds);
        let mut command = Command::new(&self.bin);
        command
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        configure_child(&mut command);
        let mut child = command
            .spawn()
            .map_err(|err| provider_error(format!("{} {}: {err}", self.bin, argv.join(" "))))?;
        let stdout = child.stdout.take().expect("piped stdout");
        Ok(Watcher {
            child,
            reader: BufReader::new(stdout),
        })
    }

    /// Runs one verb, folding stderr into the error so a provider
    /// diagnostic reaches the caller's log.
    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.run_timeout(args, None)
    }

    /// `run` with an optional wall-clock bound, mirroring Go's
    /// `runContext`/`providerCommandContext`: on a deadline the provider's
    /// whole process group is killed, so a caller that must answer within a
    /// bound (the idle and lock paths) cannot hang on a wedged compositor.
    fn run_timeout(&self, args: &[&str], timeout: Option<Duration>) -> Result<Vec<u8>> {
        let label = format!("{} {}", self.bin, args.join(" "));
        let mut command = Command::new(&self.bin);
        command.args(args).stdin(Stdio::null());
        configure_child(&mut command);
        match timeout {
            None => collect_output(&label, command.output()),
            Some(limit) => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                output_with_timeout(command, &label, limit)
            }
        }
    }
}

/// Folds a provider run's `Output` into a `Result`, mirroring Go's
/// `runContext`: stderr becomes part of the error so a diagnostic reaches
/// the caller's log instead of being swallowed.
fn collect_output(label: &str, output: std::io::Result<std::process::Output>) -> Result<Vec<u8>> {
    match output {
        Ok(output) if output.status.success() => Ok(output.stdout),
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = message.trim();
            if message.is_empty() {
                Err(provider_error(format!("{label}: {}", output.status)))
            } else {
                Err(provider_error(format!(
                    "{label}: {}: {message}",
                    output.status
                )))
            }
        }
        Err(err) => Err(provider_error(format!("{label}: {err}"))),
    }
}

/// Runs an already-configured `command` with a deadline. On expiry the
/// provider's process group is SIGKILLed (the same teardown `watch` uses and
/// Go's `cmd.Cancel` performs) and the call fails as a timeout; a waiter
/// thread reaps the child once the kill lands.
fn output_with_timeout(mut command: Command, label: &str, limit: Duration) -> Result<Vec<u8>> {
    let child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return Err(provider_error(format!("{label}: {err}"))),
    };
    let pid = child.id();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    match receiver.recv_timeout(limit) {
        Ok(output) => collect_output(label, output),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            // SAFETY: pid is our spawned child, a process-group leader via
            // configure_child; the negative pid kills the whole group.
            unsafe { kill(-(pid as i32), SIGKILL) };
            Err(provider_error(format!(
                "{label}: context deadline exceeded"
            )))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(provider_error(format!(
            "{label}: provider exited unexpectedly"
        ))),
    }
}

/// A running `watch` provider. Dropping it kills the provider's whole
/// process group.
pub struct Watcher {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

/// Result of a bounded wait on the watch stream.
pub enum FrameWait {
    Frame(protocol::Frame),
    Closed,
    Timeout,
}

/// Parses one watch line: trims surrounding whitespace only. Stripping all
/// ASCII whitespace corrupted every JSON string containing a space (window
/// titles like "Redku File Warmup" arrived as "RedkuFileWarmup").
fn parse_frame_line(line: &[u8]) -> Option<protocol::Frame> {
    let mut start = 0;
    let mut end = line.len();
    while start < end && line[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && line[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    let trimmed = &line[start..end];
    if trimmed.is_empty() || trimmed.len() > 4 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice::<protocol::Frame>(trimmed).ok()
}

impl Watcher {
    /// The next frame, skipping blank lines and undecodable frames (one
    /// bad frame goes stale for that update only; the next repairs it).
    /// None at end of stream.
    pub fn next_frame(&mut self) -> Option<protocol::Frame> {
        let mut line = Vec::new();
        loop {
            line.clear();
            match self.reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if let Some(frame) = parse_frame_line(&line) {
                        return Some(frame);
                    }
                }
            }
        }
    }

    /// Waits up to `timeout` for the next frame. The watcher loop uses this
    /// instead of blocking forever so a deadline or a termination signal can
    /// still close a parked window and kill the provider group.
    pub fn next_frame_timeout(&mut self, timeout: Duration) -> FrameWait {
        // Consume only complete lines already buffered, polling for the
        // remainder of the deadline between them. Blank/malformed lines
        // are skipped without ever blocking in a read past the deadline:
        // a blocking read_until after a malformed buffered line would
        // hang a stalled provider past timeout and signal checks.
        let deadline = std::time::Instant::now() + timeout;
        loop {
            // A complete buffered line is consumed without polling, so a
            // zero-length timeout can still drain already-buffered frames.
            if let Some(pos) = self.reader.buffer().iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.reader.buffer()[..=pos].to_vec();
                self.reader.consume(pos + 1);
                if let Some(frame) = parse_frame_line(&line) {
                    return FrameWait::Frame(frame);
                }
                continue;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return FrameWait::Timeout;
            }
            let fd = self.reader.get_ref().as_raw_fd();
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let millis = remaining.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: one valid pollfd on the stack; poll is async-signal-safe.
            let ready = unsafe { libc::poll(&mut pfd, 1, millis) };
            if ready <= 0 {
                // EINTR also reports Timeout so the caller re-checks signals.
                return FrameWait::Timeout;
            }
            // Data (or HUP) is ready: one fill_buf read returns what is
            // available now; an empty fill means the provider closed.
            match self.reader.fill_buf() {
                Ok([]) => return FrameWait::Closed,
                Ok(_) => continue,
                Err(_) => return FrameWait::Closed,
            }
        }
    }

    /// Kills the provider group and reaps it, returning its exit status
    /// text for callers that distinguish a clean stop.
    pub fn finish(mut self) -> String {
        kill_group(&self.child);
        match self.child.wait() {
            Ok(status) => status.to_string(),
            Err(err) => err.to_string(),
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        kill_group(&self.child);
        let _ = self.child.wait();
    }
}

impl Read for Watcher {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.reader.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_parser_preserves_spaces_inside_strings() {
        let line = br#"{"kind":"windows","windows":[{"id":"w1","appId":"org.gnome.Nautilus","title":"Redku File Warmup","workspace":"special:x","focusOrder":0}]}"#;
        let frame = parse_frame_line(line).expect("valid frame");
        assert_eq!(frame.windows[0].title, "Redku File Warmup");
        assert_eq!(frame.windows[0].workspace, "special:x");
        assert!(parse_frame_line(b"   \n").is_none());
        let with_outer = b"  {\"kind\":\"windows\",\"windows\":[]}  \n";
        assert!(parse_frame_line(with_outer).is_some());
    }

    #[test]
    fn look_path_rejects_empty_and_missing() {
        assert!(!look_path(""));
        assert!(!look_path("redku-wm-definitely-not-a-real-provider-xyz"));
    }

    #[test]
    fn open_named_without_binary_reports_no_provider() {
        let client = Client::open_named("definitely-not-a-provider-xyz");
        assert!(!client.available());
        // A named-but-missing binary surfaces the exec failure (Go does
        // the same); only an unnamed client reports NoProvider outright.
        assert!(matches!(client.caps(), Err(WmError::Provider(_))));
        assert!(!client.can(protocol::CAP_WORKSPACES));
        assert!(client.act(protocol::ACTION_WINDOW_FOCUS, &["0x1"]).is_err());
    }

    #[test]
    fn locks_without_provider_reports_no_provider() {
        let client = Client {
            detection: Detection::default(),
            bin: String::new(),
            caps_cache: Mutex::new(None),
        };
        assert_eq!(client.locks(), Err(WmError::NoProvider));
        let missing = Client::open_named("definitely-not-a-provider-xyz");
        assert!(matches!(missing.locks(), Err(WmError::Provider(_))));
    }

    #[test]
    fn error_strings_match_go() {
        assert_eq!(
            WmError::NoProvider.to_string(),
            "no window manager provider available"
        );
        assert_eq!(
            WmError::Unsupported("window.float".to_string()).to_string(),
            "window manager does not support this action: window.float"
        );
    }

    #[test]
    fn output_with_timeout_completes_a_fast_child() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "printf hello"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_child(&mut command);
        let result = output_with_timeout(command, "sh -c printf hello", Duration::from_secs(5));
        assert_eq!(result.expect("fast child should succeed"), b"hello");
    }

    #[test]
    fn output_with_timeout_kills_a_hung_child() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_child(&mut command);
        let start = std::time::Instant::now();
        let result = output_with_timeout(command, "sh -c sleep 30", Duration::from_millis(200));
        let elapsed = start.elapsed();
        assert!(
            matches!(result, Err(WmError::Provider(_))),
            "expected a timeout error, got {result:?}"
        );
        assert!(
            elapsed.as_millis() < 5_000,
            "the deadline did not fire; took {elapsed:?}"
        );
    }
}
