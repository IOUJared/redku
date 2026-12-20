//! The PolicyKit1 authentication agent. Registers on the system bus
//! (gated behind `REDKU_POLKIT_AGENT=1`, as in Go: only one agent may hold
//! a session, so the daemon never silently takes the slot), receives
//! `BeginAuthentication`, runs the PAM conversation through
//! polkit-agent-helper-1, streams prompt state on the "polkit" topic, and
//! takes the typed secret and cancel intent back over control calls.
//! Port of `polkit.go`, including the fingerprint/password race from
//! issue #237.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use zbus::connection::Builder;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection, DBusError};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const AUTHORITY_NAME: &str = "org.freedesktop.PolicyKit1";
pub const AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
pub const AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";
pub const AGENT_PATH: &str = "/org/freedesktop/PolicyKit1/AuthenticationAgent";

pub const MAX_ATTEMPTS: usize = 3;
pub const RETRY_ERROR: &str = "Authentication failed. Try again.";
pub const FAILED: &str = "authentication failed";
pub const CANCELLED: &str = "cancelled by user";
pub const NO_IDENTITY: &str = "no unix-user identity found";

pub const REGISTER_RETRIES: usize = 40;
pub const REGISTER_BACKOFF: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error", impl_display = true)]
pub enum PolkitError {
    Failed(String),
}

fn failed(message: &str) -> PolkitError {
    PolkitError::Failed(message.to_string())
}

/// Where the helper lives. A setuid binary (pre-126 polkit) takes the
/// username as argv and the cookie on stdin; a socket-activated one
/// (`--socket-activated`, or systemd's agent-helper socket) reads both
/// from stdin. Tests point these at a fake script and an absent socket.
#[derive(Clone)]
pub struct HelperConfig {
    pub path: PathBuf,
    pub socket: PathBuf,
}

impl Default for HelperConfig {
    fn default() -> HelperConfig {
        HelperConfig {
            path: PathBuf::from("/usr/lib/polkit-1/polkit-agent-helper-1"),
            socket: PathBuf::from("/run/polkit/agent-helper.socket"),
        }
    }
}

#[derive(Clone, Default, Serialize)]
pub struct Frame {
    pub active: bool,
    pub message: String,
    pub info: String,
    pub error: String,
    pub prompt: String,
    pub echo: bool,
    /// "" none, "scanning" a finger is being read, "fail" no match.
    pub fingerprint: String,
}

/// One BeginAuthentication in flight. The response channel carries the
/// password from QML (capacity 1, like Go); cancel is a one-way flag.
pub struct Prompt {
    pub cookie: String,
    resp_tx: mpsc::SyncSender<String>,
    resp_rx: Mutex<mpsc::Receiver<String>>,
    cancelled: AtomicBool,
}

impl Prompt {
    pub fn new(cookie: String) -> Prompt {
        let (resp_tx, resp_rx) = mpsc::sync_channel(1);
        Prompt {
            cookie,
            resp_tx,
            resp_rx: Mutex::new(resp_rx),
            cancelled: AtomicBool::new(false),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Non-blocking submit, as in Go: a full channel drops the response.
    pub fn submit(&self, password: &str) {
        let _ = self.resp_tx.try_send(password.to_string());
    }

    fn try_recv_response(&self) -> Option<String> {
        self.resp_rx.lock().expect("response lock").try_recv().ok()
    }
}

pub struct AgentShared {
    topic: Arc<StateTopic>,
    state: Mutex<Frame>,
    current: Mutex<Option<Arc<Prompt>>>,
}

impl AgentShared {
    pub fn new(topic: Arc<StateTopic>) -> AgentShared {
        AgentShared {
            topic,
            state: Mutex::new(Frame::default()),
            current: Mutex::new(None),
        }
    }

    pub fn publish(&self) {
        let frame = self.state.lock().expect("state lock").clone();
        if let Ok(bytes) = serde_json::to_vec(&frame) {
            self.topic.publish(bytes);
        }
    }

    // Test-only state accessor; production publishes via the topic.
    #[cfg(test)]
    pub fn frame(&self) -> Frame {
        self.state.lock().expect("state lock").clone()
    }

    fn set_prompt(&self, prompt: &str, echo: bool) {
        {
            let mut state = self.state.lock().expect("state lock");
            state.prompt = prompt.to_string();
            state.echo = echo;
        }
        self.publish();
    }

    fn set_error(&self, message: &str) {
        {
            let mut state = self.state.lock().expect("state lock");
            state.error = message.to_string();
            state.prompt.clear();
        }
        self.publish();
    }

    fn set_info(&self, message: &str) {
        {
            let mut state = self.state.lock().expect("state lock");
            state.info = message.to_string();
        }
        self.publish();
    }

    fn set_fingerprint(&self, fingerprint: &str) {
        {
            let mut state = self.state.lock().expect("state lock");
            state.fingerprint = fingerprint.to_string();
        }
        self.publish();
    }

    pub fn submit(&self, password: &str) {
        let current = self.current.lock().expect("current lock").clone();
        if let Some(prompt) = current {
            prompt.submit(password);
        }
    }

    pub fn cancel_current(&self) {
        let current = self.current.lock().expect("current lock").clone();
        if let Some(prompt) = current {
            prompt.cancel();
        }
    }

    fn cancel_cookie(&self, cookie: &str) {
        let current = self.current.lock().expect("current lock").clone();
        if let Some(prompt) = current {
            if prompt.cookie == cookie {
                prompt.cancel();
            }
        }
    }
}

/// One helper conversation, whichever way it was opened.
trait HelperConn: Send {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    fn take_reader(&mut self) -> Option<Box<dyn BufRead + Send>>;
    fn stop(&mut self);
}

struct ProcessHelper {
    stdin: Option<std::process::ChildStdin>,
    reader: Option<Box<dyn BufRead + Send>>,
    child: std::process::Child,
}

impl HelperConn for ProcessHelper {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.stdin {
            Some(stdin) => stdin.write_all(bytes),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "helper stdin closed",
            )),
        }
    }

    fn take_reader(&mut self) -> Option<Box<dyn BufRead + Send>> {
        self.reader.take()
    }

    fn stop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct SocketHelper {
    read_half: Option<Box<dyn BufRead + Send>>,
    write_half: Option<UnixStream>,
}

impl HelperConn for SocketHelper {
    fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match &mut self.write_half {
            Some(stream) => stream.write_all(bytes),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "helper socket closed",
            )),
        }
    }

    fn take_reader(&mut self) -> Option<Box<dyn BufRead + Send>> {
        self.read_half.take()
    }

    fn stop(&mut self) {
        if let Some(stream) = &self.write_half {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.write_half = None;
    }
}

/// Opens the helper: dials systemd's agent-helper socket when it is
/// listening, else runs the (possibly setuid) binary over pipes. Returns
/// the conversation and the first bytes to write to its stdin.
fn open_helper(
    username: &str,
    cookie: &str,
    cfg: &HelperConfig,
) -> Result<(Box<dyn HelperConn>, String), String> {
    if cfg.socket.exists() {
        if let Ok(stream) = UnixStream::connect(&cfg.socket) {
            let read_stream = stream
                .try_clone()
                .map_err(|err| format!("clone helper socket: {err}"))?;
            let helper = SocketHelper {
                read_half: Some(Box::new(BufReader::new(read_stream))),
                write_half: Some(stream),
            };
            return Ok((Box::new(helper), format!("{username}\n{cookie}\n")));
        }
        // Fall through: a listening socket we cannot reach is no better than none.
    }
    let (argv, initial) = helper_command(username, cookie, &cfg.path);
    let mut child = std::process::Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| err.to_string())?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    // Go captures stderr into a (dead) builder; drain it so a chatty helper
    // cannot block on a full pipe.
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = stderr.read_to_end(&mut sink);
        });
    }
    let helper = ProcessHelper {
        stdin: Some(stdin),
        reader: Some(Box::new(BufReader::new(stdout))),
        child,
    };
    Ok((Box::new(helper), initial))
}

/// The helper argv and first stdin bytes. A setuid helper takes the
/// username as argv[1] and the cookie on stdin; a non-setuid helper takes
/// `--socket-activated` and reads username then cookie from stdin.
pub fn helper_command(username: &str, cookie: &str, helper_path: &Path) -> (Vec<String>, String) {
    let path = helper_path.to_string_lossy().into_owned();
    if helper_is_setuid(helper_path) {
        (vec![path, username.to_string()], format!("{cookie}\n"))
    } else {
        (
            vec![path, "--socket-activated".to_string()],
            format!("{username}\n{cookie}\n"),
        )
    }
}

pub fn helper_is_setuid(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(meta) => meta.permissions().mode() & 0o4000 != 0,
        Err(_) => false,
    }
}

/// Runs one helper attempt. Returns (gained, cancelled, error).
/// The helper's stdout is read on its own thread so a prompt still on
/// screen never stops us from noticing the helper finishing: a
/// prompt-racing PAM module (pam-fprint-grosshack) leaves a password
/// prompt pending while it verifies a fingerprint elsewhere; on a touch
/// the helper exits 0 without reading that prompt.
pub fn converse(
    shared: &AgentShared,
    username: &str,
    cookie: &str,
    prompt: &Prompt,
    cfg: &HelperConfig,
) -> (bool, bool, Option<String>) {
    let (mut helper, initial) = match open_helper(username, cookie, cfg) {
        Ok(opened) => opened,
        Err(err) => return (false, false, Some(err)),
    };
    if let Err(err) = helper.write_all(initial.as_bytes()) {
        helper.stop();
        return (false, false, Some(err.to_string()));
    }
    let Some(reader) = helper.take_reader() else {
        helper.stop();
        return (false, false, Some("helper has no stdout".to_string()));
    };
    let (lines_tx, lines_rx) = mpsc::channel::<std::io::Result<String>>();
    std::thread::spawn(move || {
        let mut reader = reader;
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let line = line.trim_end_matches(['\n', '\r']).to_string();
                    if lines_tx.send(Ok(line)).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = lines_tx.send(Err(err));
                    break;
                }
            }
        }
    });

    let mut gained = false;
    let mut awaiting = false; // a prompt is on screen, waiting for QML
    shared.set_fingerprint("");
    loop {
        if prompt.is_cancelled() {
            helper.stop();
            return (false, true, None);
        }
        // Only accept a QML response while a prompt is pending, so a queued
        // submit is never consumed before its prompt appears.
        if awaiting {
            if let Some(password) = prompt.try_recv_response() {
                awaiting = false;
                // The helper may have exited on a racing fingerprint win; a
                // broken pipe here is harmless, the closed stdout ends us.
                let _ = helper.write_all(format!("{password}\n").as_bytes());
                continue;
            }
        }
        match lines_rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(line)) => classify_line(shared, &line, &mut gained, &mut awaiting),
            Ok(Err(err)) => {
                helper.stop();
                return (gained, false, Some(err.to_string()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                // The helper closed its stdout: exiting 0 after a SUCCESS is
                // a fingerprint (or password) win even with a prompt pending.
                helper.stop();
                return (gained, false, None);
            }
        }
    }
}

fn classify_line(shared: &AgentShared, line: &str, gained: &mut bool, awaiting: &mut bool) {
    if let Some(rest) = line.strip_prefix("PAM_PROMPT_ECHO_OFF ") {
        shared.set_prompt(&unescape_g_str(rest), false);
        *awaiting = true;
    } else if let Some(rest) = line.strip_prefix("PAM_PROMPT_ECHO_ON ") {
        shared.set_prompt(&unescape_g_str(rest), true);
        *awaiting = true;
    } else if let Some(rest) = line.strip_prefix("PAM_TEXT_INFO ") {
        let message = unescape_g_str(rest);
        if mentions_finger(&message) {
            shared.set_fingerprint("scanning");
        }
        shared.set_info(&message);
    } else if let Some(rest) = line.strip_prefix("PAM_ERROR_MSG ") {
        let message = unescape_g_str(rest);
        if mentions_finger(&message) {
            shared.set_fingerprint("fail");
        }
        shared.set_error(&message);
    } else if line == "SUCCESS" {
        *gained = true;
    } else if line == "FAILURE" {
        *gained = false;
    } else {
        eprintln!("redku-shell: polkit helper said {line:?}");
        shared.set_info(&unescape_g_str(line));
    }
}

/// Spots pam_fprintd's narration so the reader animation keys off the
/// live PAM stream rather than guessing whether fprintd is in the stack.
pub fn mentions_finger(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("finger") || lower.contains("swipe")
}

/// Reverses g_strescape: \n \t \r \b \f \v \\ \" and octal \NNN come back
/// to bytes. An out-of-range octal escape (Go's ParseUint(_, 8, 8) error)
/// contributes nothing, and a trailing backslash passes through.
pub fn unescape_g_str(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte != b'\\' || i + 1 >= bytes.len() {
            out.push(byte);
            i += 1;
            continue;
        }
        i += 1;
        match bytes[i] {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            b'\\' => out.push(b'\\'),
            b'"' => out.push(b'"'),
            digit @ b'0'..=b'7' => {
                let mut octal = (digit - b'0') as u32;
                let mut digits = 1;
                while digits < 3 && i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                    i += 1;
                    octal = octal * 8 + (bytes[i] - b'0') as u32;
                    digits += 1;
                }
                if octal <= 0xff {
                    out.push(octal as u8);
                }
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Returns the login name of the first unix-user identity, resolving the
/// uid through `lookup` (the /etc/passwd reader in production).
pub fn pick_user(
    identities: &[(String, HashMap<String, OwnedValue>)],
    lookup: &dyn Fn(u32) -> Option<String>,
) -> Option<String> {
    for (kind, details) in identities {
        if kind != "unix-user" {
            continue;
        }
        let Some(Value::U32(uid)) = details.get("uid").map(|value| &**value) else {
            continue;
        };
        if let Some(name) = lookup(*uid) {
            return Some(name);
        }
    }
    None
}

pub fn passwd_lookup(uid: u32) -> Option<String> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let _password = fields.next()?;
        let file_uid: u32 = fields.next()?.parse().ok()?;
        if file_uid == uid && !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

pub fn polkit_locale() -> String {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            if !value.is_empty() {
                return value;
            }
        }
    }
    "en_US.UTF-8".to_string()
}

fn current_uid() -> u32 {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(first) = rest.split_whitespace().next() {
                    return first.parse().unwrap_or(0);
                }
            }
        }
    }
    0
}

/// The unix-session subject for this process: XDG_SESSION_ID first, then
/// the seated session for this user (under the systemd user manager the
/// daemon sits outside the login session, so GetSessionByPID finds
/// nothing), then logind's GetSessionByPID.
pub async fn session_subject(
    conn: &Connection,
) -> Result<(String, HashMap<String, Value<'static>>), String> {
    let mut id = std::env::var("XDG_SESSION_ID").unwrap_or_default();
    if id.is_empty() {
        id = seat_session_for_user(conn).await;
    }
    if id.is_empty() {
        let reply = conn
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "GetSessionByPID",
                &(std::process::id(),),
            )
            .await
            .map_err(|err| err.to_string())?;
        let path: OwnedObjectPath = reply.body().deserialize().map_err(|err| err.to_string())?;
        let reply = conn
            .call_method(
                Some("org.freedesktop.login1"),
                path.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.freedesktop.login1.Session", "Id"),
            )
            .await
            .map_err(|err| err.to_string())?;
        let (value,): (OwnedValue,) = reply.body().deserialize().map_err(|err| err.to_string())?;
        if let Value::Str(text) = &*value {
            id = text.as_str().to_string();
        }
    }
    if id.is_empty() {
        return Err("no session id".to_string());
    }
    let mut details = HashMap::new();
    details.insert("session-id".to_string(), Value::Str(id.into()));
    Ok(("unix-session".to_string(), details))
}

async fn seat_session_for_user(conn: &Connection) -> String {
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "ListSessions",
            &(),
        )
        .await;
    let Ok(reply) = reply else {
        return String::new();
    };
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> =
        match reply.body().deserialize() {
            Ok(sessions) => sessions,
            Err(_) => return String::new(),
        };
    let uid = current_uid();
    for (id, session_uid, _user, seat, _path) in sessions {
        if session_uid == uid && !seat.is_empty() {
            return id;
        }
    }
    String::new()
}

/// The error polkitd returns when it cannot yet match the caller to the
/// session's display (a fast-boot race that settles on its own). Any other
/// rejection (a slot another agent holds) is not transient.
pub fn transient_rejection(message: &str) -> bool {
    message.contains("differs") && message.contains("must be equal")
}

fn error_text(err: &zbus::Error) -> String {
    match err {
        zbus::Error::MethodError(_, Some(description), _) => description.clone(),
        other => other.to_string(),
    }
}

/// Retries registration until it succeeds, the error stops being
/// transient, retries run out, or `quit` fires. Returns attempts made.
pub fn retry_register<F>(
    mut attempt: F,
    transient: &dyn Fn(&str) -> bool,
    retries: usize,
    backoff: Duration,
    quit: &dyn Fn() -> bool,
) -> usize
where
    F: FnMut() -> Result<(), String>,
{
    let mut made = 0;
    for _ in 0..retries {
        made += 1;
        match attempt() {
            Ok(()) => {
                eprintln!("redku-shell: polkit agent registered");
                return made;
            }
            Err(err) => {
                if !transient(&err) {
                    eprintln!("redku-shell: polkit agent not registered (slot held?): {err}");
                    return made;
                }
                eprintln!("redku-shell: polkit agent not registered yet ({err}), retrying");
                if quit() {
                    return made;
                }
                std::thread::sleep(backoff);
            }
        }
    }
    eprintln!("redku-shell: polkit agent not registered (session never became display)");
    made
}

/// The exported AuthenticationAgent object.
pub struct AgentService {
    shared: Arc<AgentShared>,
    cfg: HelperConfig,
}

impl AgentService {
    pub fn new(shared: Arc<AgentShared>, cfg: HelperConfig) -> AgentService {
        AgentService { shared, cfg }
    }

    // Blocking body of BeginAuthentication: attempts with retry error
    // narration, then cleanup. Runs on a blocking thread; the async
    // method only awaits it. Returns the D-Bus error body on failure.
    fn begin_blocking(
        shared: &AgentShared,
        cfg: &HelperConfig,
        username: &str,
        cookie: &str,
        prompt: &Arc<Prompt>,
        message: &str,
    ) -> Result<(), String> {
        {
            let mut state = shared.state.lock().expect("state lock");
            *state = Frame {
                active: true,
                message: message.to_string(),
                ..Frame::default()
            };
        }
        *shared.current.lock().expect("current lock") = Some(Arc::clone(prompt));
        shared.publish();

        let mut outcome = Err(FAILED.to_string());
        for attempt in 0..MAX_ATTEMPTS {
            let (gained, cancelled, err) = converse(shared, username, cookie, prompt, cfg);
            if cancelled {
                outcome = Err(CANCELLED.to_string());
                break;
            }
            if let Some(err) = err {
                if !err.is_empty() {
                    eprintln!("redku-shell: polkit conversation: {err}");
                }
            }
            if gained {
                outcome = Ok(());
                break;
            }
            if attempt + 1 < MAX_ATTEMPTS {
                shared.set_error(RETRY_ERROR);
            }
        }

        {
            let mut current = shared.current.lock().expect("current lock");
            if let Some(prompt) = &*current {
                if prompt.cookie == cookie {
                    *current = None;
                    let mut state = shared.state.lock().expect("state lock");
                    *state = Frame::default();
                }
            }
        }
        shared.publish();
        outcome
    }
}

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl AgentService {
    // polkitd asking the user to authenticate. Blocks for the whole PAM
    // conversation and returns nil on success or a Failed error.
    async fn begin_authentication(
        &self,
        _action_id: String,
        message: String,
        _icon_name: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PolkitError> {
        let Some(username) = pick_user(&identities, &passwd_lookup) else {
            return Err(failed(NO_IDENTITY));
        };
        let prompt = Arc::new(Prompt::new(cookie.clone()));
        let shared = Arc::clone(&self.shared);
        let cfg = self.cfg.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            AgentService::begin_blocking(&shared, &cfg, &username, &cookie, &prompt, &message)
        })
        .await
        .unwrap_or_else(|_| Err(FAILED.to_string()));
        outcome.map_err(|body| failed(&body))
    }

    // polkitd withdrawing the request for a cookie.
    async fn cancel_authentication(&self, cookie: String) -> Result<(), PolkitError> {
        self.shared.cancel_cookie(&cookie);
        Ok(())
    }
}

/// Registers the polkit topic and control calls unconditionally, then
/// registers the D-Bus agent only when enabled (see module docs). Returns
/// the shared agent state.
pub fn start_polkit(daemon: &Daemon) -> Arc<AgentShared> {
    let enabled = std::env::var("REDKU_POLKIT_AGENT")
        .map(|v| v == "1")
        .unwrap_or(false);
    start_polkit_with(daemon, enabled, HelperConfig::default())
}

pub fn start_polkit_with(daemon: &Daemon, enabled: bool, cfg: HelperConfig) -> Arc<AgentShared> {
    let topic = daemon.register_topic("polkit");
    let shared = Arc::new(AgentShared::new(topic));
    shared.publish();

    let submit_shared = Arc::clone(&shared);
    daemon.register_call("polkit.submit", move |raw| {
        let password = raw
            .get("password")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        submit_shared.submit(&password);
        Ok(serde_json::json!({ "ok": true }))
    });
    let cancel_shared = Arc::clone(&shared);
    daemon.register_call("polkit.cancel", move |_raw| {
        cancel_shared.cancel_current();
        Ok(serde_json::json!({ "ok": true }))
    });

    if !enabled {
        eprintln!("redku-shell: polkit agent not registered (set REDKU_POLKIT_AGENT=1 to enable)");
        return shared;
    }
    if !cfg.path.exists() {
        eprintln!(
            "redku-shell: polkit agent disabled: helper {} missing",
            cfg.path.display()
        );
        return shared;
    }
    // Connect, export, and register off the startup path (Go runs the
    // retry loop in its own goroutine for the same reason).
    let quit_rx = daemon.quit_receiver();
    let service_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        let service = AgentService::new(service_shared, cfg);
        let builder = match Builder::system() {
            Ok(builder) => builder,
            Err(err) => {
                eprintln!("redku-shell: polkit agent disabled: {err}");
                return;
            }
        };
        let builder = match builder.serve_at(AGENT_PATH, service) {
            Ok(builder) => builder,
            Err(err) => {
                eprintln!("redku-shell: polkit agent export failed: {err}");
                return;
            }
        };
        let conn = match builder.build().await {
            Ok(conn) => conn,
            Err(err) => {
                eprintln!("redku-shell: polkit agent disabled: {err}");
                return;
            }
        };
        let subject = match session_subject(&conn).await {
            Ok(subject) => subject,
            Err(err) => {
                eprintln!("redku-shell: polkit agent disabled: no session subject: {err}");
                return;
            }
        };
        let locale = polkit_locale();
        let handle = tokio::runtime::Handle::current();
        let quit_rx = quit_rx;
        let _ = tokio::task::spawn_blocking(move || {
            retry_register(
                || {
                    handle
                        .block_on(conn.call_method(
                            Some(AUTHORITY_NAME),
                            AUTHORITY_PATH,
                            Some(AUTHORITY_IFACE),
                            "RegisterAuthenticationAgent",
                            &(subject.clone(), locale.clone(), AGENT_PATH),
                        ))
                        .map(|_| ())
                        .map_err(|err| error_text(&err))
                },
                &|message| transient_rejection(message),
                REGISTER_RETRIES,
                REGISTER_BACKOFF,
                &|| *quit_rx.borrow(),
            );
        })
        .await;
    });
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("redku-polkit-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn fake_helper_with_body(tag: &str, body: &str) -> (PathBuf, HelperConfig) {
        let dir = temp_dir(tag);
        let path = dir.join("polkit-agent-helper-1");
        let src = dir.join("helper.src");
        std::fs::write(&src, format!("#!/bin/sh\n{body}")).expect("write fake helper");
        // install(1) writes the executable in its own process, so no thread of
        // this test binary holds a write fd to it that a concurrent fork could
        // inherit (the cause of intermittent ETXTBSY "Text file busy").
        let status = std::process::Command::new("install")
            .arg("-m755")
            .arg(&src)
            .arg(&path)
            .status()
            .expect("install fake helper");
        assert!(status.success(), "install fake helper");
        let cfg = HelperConfig {
            path: path.clone(),
            socket: dir.join("absent.socket"),
        };
        (path, cfg)
    }

    fn test_shared() -> (Daemon, Arc<AgentShared>) {
        let daemon = Daemon::new();
        let topic = daemon.register_topic("polkit");
        (daemon, Arc::new(AgentShared::new(topic)))
    }

    fn queued_prompt(cookie: &str, password: Option<&str>, precancel: bool) -> Prompt {
        let prompt = Prompt::new(cookie.to_string());
        if let Some(password) = password {
            prompt.submit(password);
        }
        if precancel {
            prompt.cancel();
        }
        prompt
    }

    #[test]
    fn unescape_g_str_cases() {
        let cases: &[(&str, &str)] = &[
            ("Password: ", "Password: "),
            (r"line1\nline2", "line1\nline2"),
            (r"tab\there", "tab\there"),
            (r"back\\slash", r"back\slash"),
            (r#"quote\"q"#, "quote\"q"),
            (r"octal\101", "octalA"),
            ("plain no escapes", "plain no escapes"),
            (r"cr\rbs\bf\fvt\v", "cr\rbs\u{8}f\u{c}vt\u{b}"),
            (r"unknown\qescape", "unknownqescape"),
            ("trailing\\", "trailing\\"),
        ];
        for (input, want) in cases {
            assert_eq!(unescape_g_str(input), *want, "unescapeGStr({input:?})");
        }
    }

    #[test]
    fn helper_command_socket_mode() {
        let (path, _cfg) = fake_helper_with_body("cmd-socket", "true\n");
        let (argv, initial) = helper_command("alice", "cookie123", &path);
        assert_eq!(
            argv,
            vec![
                path.to_string_lossy().into_owned(),
                "--socket-activated".to_string()
            ]
        );
        assert_eq!(initial, "alice\ncookie123\n");
    }

    #[test]
    fn helper_command_setuid_mode() {
        let dir = temp_dir("cmd-setuid");
        let path = dir.join("polkit-agent-helper-1");
        std::fs::write(&path, "#!/bin/sh\ntrue\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o4755))
            .expect("chmod setuid");
        let (argv, initial) = helper_command("alice", "cookie123", &path);
        assert_eq!(
            argv,
            vec![path.to_string_lossy().into_owned(), "alice".to_string()]
        );
        assert_eq!(initial, "cookie123\n");
    }

    #[test]
    fn converse_success() {
        let (_path, cfg) = fake_helper_with_body(
            "success",
            "read u\nread c\nprintf 'PAM_TEXT_INFO please authenticate\\n'\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nread pw\n[ \"$pw\" = \"hunter2\" ] && printf 'SUCCESS\\n' || printf 'FAILURE\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", Some("hunter2"), false);
        let (gained, cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None);
        assert!(!cancelled);
        assert!(gained, "correct password did not gain authorization");
        let frame = shared.frame();
        assert_eq!(frame.info, "please authenticate");
        assert_eq!(frame.prompt, "Password: ");
        assert!(!frame.echo);
    }

    #[test]
    fn converse_failure() {
        let (_path, cfg) = fake_helper_with_body(
            "failure",
            "read u\nread c\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nread pw\n[ \"$pw\" = \"hunter2\" ] && printf 'SUCCESS\\n' || printf 'FAILURE\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", Some("wrong"), false);
        let (gained, cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None);
        assert!(!cancelled);
        assert!(!gained, "wrong password gained authorization");
    }

    #[test]
    fn converse_cancel() {
        let (_path, cfg) = fake_helper_with_body(
            "cancel",
            "read u\nread c\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nread pw\nprintf 'SUCCESS\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", None, true);
        let (gained, cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None);
        assert!(!gained, "cancelled conversation reported gained");
        assert!(cancelled, "cancel was not reported");
    }

    #[test]
    fn converse_fingerprint_scanning() {
        let (_path, cfg) = fake_helper_with_body(
            "fp-scan",
            "read u\nread c\nprintf 'PAM_TEXT_INFO Place your finger on the fingerprint reader\\n'\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nread pw\nprintf 'SUCCESS\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", Some("pw"), false);
        let (_gained, _cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None);
        assert_eq!(shared.frame().fingerprint, "scanning");
    }

    #[test]
    fn converse_fingerprint_fail() {
        let (_path, cfg) = fake_helper_with_body(
            "fp-fail",
            "read u\nread c\nprintf 'PAM_ERROR_MSG Failed to match fingerprint\\n'\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nread pw\nprintf 'FAILURE\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", Some("x"), false);
        let (_gained, _cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None);
        assert_eq!(shared.frame().fingerprint, "fail");
    }

    // The fingerprint race (issue #237): helper exits SUCCESS with a prompt
    // pending and no response ever sent; converse must complete on exit.
    #[test]
    fn converse_fingerprint_success_without_response() {
        let (_path, cfg) = fake_helper_with_body(
            "fp-race",
            "read u\nread c\nprintf 'PAM_TEXT_INFO Place your finger on the reader\\n'\nprintf 'PAM_PROMPT_ECHO_OFF Password: \\n'\nprintf 'SUCCESS\\n'\n",
        );
        let (_daemon, shared) = test_shared();
        let prompt = queued_prompt("C", None, false);
        let (gained, cancelled, err) = converse(&shared, "me", "C", &prompt, &cfg);
        assert_eq!(err, None, "converse blocked on the pending prompt");
        assert!(!cancelled);
        assert!(
            gained,
            "fingerprint success (helper exit) did not gain authorization"
        );
        assert_eq!(shared.frame().fingerprint, "scanning");
    }

    #[test]
    fn mentions_finger_cases() {
        for text in [
            "Place your finger on the reader",
            "Swipe your finger",
            "Failed to match fingerprint",
        ] {
            assert!(mentions_finger(text), "mentionsFinger({text:?}) = false");
        }
        for text in ["Password: ", "Authentication failure", "Sorry, try again"] {
            assert!(!mentions_finger(text), "mentionsFinger({text:?}) = true");
        }
    }

    #[test]
    fn pick_user_resolves_first_unix_user() {
        fn owned(value: Value<'static>) -> OwnedValue {
            value.try_into_owned().expect("owned value")
        }
        let uid = current_uid();
        let me = passwd_lookup(uid).expect("current user in /etc/passwd");
        let mut group_details = HashMap::new();
        group_details.insert("gid".to_string(), owned(Value::U32(0)));
        let mut user_details = HashMap::new();
        user_details.insert("uid".to_string(), owned(Value::U32(uid)));
        let identities = vec![
            ("unix-group".to_string(), group_details),
            ("unix-user".to_string(), user_details),
        ];
        assert_eq!(pick_user(&identities, &passwd_lookup), Some(me.clone()));
        // No unix-user identity: rejected, matching Go's error path.
        let only_group = vec![("unix-group".to_string(), HashMap::new())];
        assert_eq!(pick_user(&only_group, &passwd_lookup), None);
        // Unknown uid falls through to the next identity.
        let mut unknown = HashMap::new();
        unknown.insert("uid".to_string(), owned(Value::U32(u32::MAX)));
        let identities = vec![
            ("unix-user".to_string(), unknown),
            ("unix-user".to_string(), {
                let mut d = HashMap::new();
                d.insert("uid".to_string(), owned(Value::U32(uid)));
                d
            }),
        ];
        assert_eq!(pick_user(&identities, &passwd_lookup), Some(me));
    }

    #[test]
    fn submit_and_cancel_current() {
        let (_daemon, shared) = test_shared();
        let prompt = Arc::new(Prompt::new("C".to_string()));
        *shared.current.lock().expect("current lock") = Some(Arc::clone(&prompt));

        shared.submit("secret");
        assert_eq!(prompt.try_recv_response(), Some("secret".to_string()));

        shared.cancel_current();
        assert!(
            prompt.is_cancelled(),
            "cancelCurrent did not fire the cancel flag"
        );
        assert!(prompt.cancelled.load(Ordering::SeqCst));

        // Submit with no active prompt is a safe no-op.
        *shared.current.lock().expect("current lock") = None;
        shared.submit("ignored");
        shared.cancel_cookie("C");
    }

    #[test]
    fn start_polkit_registers_calls_and_topic_when_disabled() {
        let daemon = Daemon::new();
        let cfg = HelperConfig::default();
        let _shared = start_polkit_with(&daemon, false, cfg);
        assert!(
            daemon.topic("polkit").is_some(),
            "polkit topic not registered"
        );
        assert!(
            daemon.calls.get("polkit.submit").is_some(),
            "polkit.submit call not registered"
        );
        assert!(
            daemon.calls.get("polkit.cancel").is_some(),
            "polkit.cancel call not registered"
        );
    }

    #[test]
    fn start_polkit_enabled_missing_helper_stays_off_bus() {
        let daemon = Daemon::new();
        let cfg = HelperConfig {
            path: temp_dir("missing-helper").join("no-such-helper"),
            socket: PathBuf::from("/nonexistent/absent.socket"),
        };
        let _shared = start_polkit_with(&daemon, true, cfg);
        assert!(daemon.topic("polkit").is_some());
        assert!(daemon.calls.get("polkit.submit").is_some());
    }

    #[test]
    fn transient_rejection_cases() {
        assert!(transient_rejection(
            "Passed session and the caller is in differs. They must be equal for now."
        ));
        assert!(!transient_rejection(
            "An authentication agent is already registered"
        ));
        assert!(!transient_rejection(""));
    }

    #[test]
    fn retry_register_retries_then_succeeds() {
        let transient = "\u{1}transient";
        let mut calls = 0usize;
        let made = retry_register(
            || {
                calls += 1;
                if calls < 3 {
                    Err(transient.to_string())
                } else {
                    Ok(())
                }
            },
            &|msg| msg == transient,
            5,
            Duration::from_millis(1),
            &|| false,
        );
        assert_eq!(made, 3);
        assert_eq!(calls, 3);
    }

    #[test]
    fn retry_register_stops_on_held_slot_and_on_quit() {
        let made = retry_register(
            || Err("An authentication agent is already registered".to_string()),
            &|msg| transient_rejection(msg),
            5,
            Duration::from_millis(1),
            &|| false,
        );
        assert_eq!(made, 1, "a held slot must stop after one try");

        let made = retry_register(
            || {
                Err(
                    "Passed session and the caller is in differs. They must be equal for now."
                        .to_string(),
                )
            },
            &|msg| transient_rejection(msg),
            5,
            Duration::from_millis(1),
            &|| true,
        );
        assert_eq!(made, 1, "quit must stop the retry loop");

        let made = retry_register(
            || {
                Err(
                    "Passed session and the caller is in differs. They must be equal for now."
                        .to_string(),
                )
            },
            &|msg| transient_rejection(msg),
            5,
            Duration::from_millis(1),
            &|| false,
        );
        assert_eq!(made, 5, "transient failures exhaust the retry budget");
    }
}
