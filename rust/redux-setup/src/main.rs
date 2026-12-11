//! Transactional user installation for the Hub's Redux adapter option.
//!
//! Port of `ryoku/hub/backend/assets/redux/setup.py`. The contract is kept
//! exactly: CLI actions `install`/`check-remove`/`remove`, the pinned
//! revisions and model checksum below, the `stage: <step>` / `NN%` progress
//! protocol on stdout, the hard-link publish guarded by signal masking and
//! the JSON receipt, and the error strings the Hub surfaces.
//!
//! Everything the build tools print goes to the install log instead, so the
//! Hub never has to hold a compiler's output.

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::env;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

// Pinned values, verbatim from setup.py.
const NATIVE_REV: &str = "5c9b0fbbd8e611d88e47d7e1ebae9bca9b447e8f";
#[allow(dead_code)] // pinned verbatim; MODEL_URL embeds it (concat! takes literals only)
const MODEL_REV: &str = "68f808a5903a0bf12657bca3a2a669d573abfb58";
const MODEL_SHA: &str = "574614b9a4d9f72ab202877a7ad6a1f4bf819dd1d27b9d42dfe8cd429fcebdd5";
const MODEL_URL: &str = "https://huggingface.co/mudler/parakeet-cpp-gguf/resolve/68f808a5903a0bf12657bca3a2a669d573abfb58/redux-packed.gguf";
const OWNER: &str = "redku-redux-v1";

// Where each step sits on the card's single progress bar, as (start, end).
const STEPS: [(&str, (i32, i32)); 5] = [
    ("fetch", (0, 8)),
    ("configure", (8, 12)),
    ("build", (12, 72)),
    ("download", (72, 97)),
    ("install", (97, 100)),
];

// (tool, label) in setup.py's REQUIRED_TOOLS order.
const REQUIRED_TOOLS: [(&str, &str); 4] = [
    ("git", "git"),
    ("cmake", "cmake"),
    ("c++", "a C++ compiler"),
    ("make", "make"),
];

const PYTHON_GATE_MESSAGE: &str = "Redux needs Python 3.11 or newer";

// ---------------------------------------------------------------------------
// Errors

#[derive(Debug)]
enum InstallError {
    /// A message the user sees verbatim (setup.py's RuntimeError strings).
    Runtime(String),
    Io(io::Error),
    /// A build subprocess exited non-zero; converted by `install_with`.
    Command {
        args: Vec<String>,
        code: i32,
    },
    Cancelled,
}

type Result<T> = std::result::Result<T, InstallError>;

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstallError::Runtime(message) => f.write_str(message),
            InstallError::Io(error) => write!(f, "{error}"),
            InstallError::Command { args, code } => {
                write!(f, "Command {args:?} returned non-zero exit status {code}")
            }
            InstallError::Cancelled => f.write_str("Installation canceled"),
        }
    }
}

impl From<io::Error> for InstallError {
    fn from(error: io::Error) -> Self {
        InstallError::Io(error)
    }
}

fn runtime(message: impl Into<String>) -> InstallError {
    InstallError::Runtime(message.into())
}

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        Err(InstallError::Cancelled)
    } else {
        Ok(())
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    match status.code() {
        Some(code) => code,
        None => status.signal().map_or(-1, |signal| -signal),
    }
}

// ---------------------------------------------------------------------------
// Progress: `stage: <step>` and `NN%` lines, each only when it changes.

struct Progress<W: Write> {
    out: W,
    step: Option<&'static str>,
    percent: i32,
}

impl<W: Write> Progress<W> {
    fn new(out: W) -> Self {
        Progress {
            out,
            step: None,
            percent: -1,
        }
    }

    fn begin(&mut self, step: &'static str) {
        self.step = Some(step);
        let _ = writeln!(self.out, "stage: {step}");
        let _ = self.out.flush();
        self.advance(0.0);
    }

    fn advance(&mut self, fraction: f64) {
        let Some(step) = self.step else { return };
        let (start, end) = STEPS
            .iter()
            .find(|(name, _)| *name == step)
            .map(|(_, range)| *range)
            .unwrap_or((0, 0));
        let clamped = fraction.clamp(0.0, 1.0);
        let percent = (start as f64 + (end - start) as f64 * clamped) as i32;
        if percent > self.percent {
            self.percent = percent;
            let _ = writeln!(self.out, "{percent}%");
            let _ = self.out.flush();
        }
    }
}

/// The share of the build a make or ninja status line reports, or None.
/// Mirrors `^\[\s*(\d+)%\]` and `^\[(\d+)/(\d+)\]` without a regex crate.
fn build_fraction(line: &str) -> Option<f64> {
    let bytes = line.as_bytes();
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let mut i = 1;
    while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
        i += 1;
    }
    let digits_start = i;
    while bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    let first: f64 = line[digits_start..i].parse().ok()?;
    match bytes.get(i) {
        Some(b'%') if bytes.get(i + 1) == Some(&b']') => Some(first / 100.0),
        Some(b'/') => {
            let second_start = i + 1;
            let mut j = second_start;
            while bytes.get(j).is_some_and(|b| b.is_ascii_digit()) {
                j += 1;
            }
            if j == second_start || bytes.get(j) != Some(&b']') {
                return None;
            }
            let total: f64 = line[second_start..j].parse().ok()?;
            if total == 0.0 {
                None
            } else {
                Some(first / total)
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Paths (setup.py's layout()/log_path()).

#[derive(Clone, Debug)]
struct Paths {
    model: PathBuf,
    client: PathBuf,
    worker: PathBuf,
    library: PathBuf,
    license: PathBuf,
    unit: PathBuf,
    receipt: PathBuf,
    log: PathBuf,
}

impl Paths {
    fn by_key(&self, key: &str) -> Option<&Path> {
        match key {
            "model" => Some(&self.model),
            "client" => Some(&self.client),
            "worker" => Some(&self.worker),
            "library" => Some(&self.library),
            "license" => Some(&self.license),
            "unit" => Some(&self.unit),
            "receipt" => Some(&self.receipt),
            _ => None,
        }
    }

    /// layout() values in setup.py's dict order, receipt last.
    fn all(&self) -> Vec<PathBuf> {
        vec![
            self.model.clone(),
            self.client.clone(),
            self.worker.clone(),
            self.library.clone(),
            self.license.clone(),
            self.unit.clone(),
            self.receipt.clone(),
        ]
    }

    /// Receipt files may only name the installed paths, never the receipt
    /// itself or the log (neither is a layout() value other than receipt).
    fn allowed(&self) -> BTreeSet<String> {
        self.all()[..6]
            .iter()
            .map(|path| path_to_string(path))
            .collect()
    }
}

fn path_to_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn home_dir() -> Result<PathBuf> {
    match env::var_os("HOME") {
        Some(value) if !value.is_empty() => Ok(PathBuf::from(value)),
        // Path.home() in Python falls back to the passwd entry; $HOME is
        // set in every real session, and this is the same failure shape.
        _ => Err(runtime("Could not determine home directory.")),
    }
}

fn env_or(name: &str, default: PathBuf) -> PathBuf {
    // Presence, not non-emptiness, like os.environ.get(name, default).
    env::var_os(name).map(PathBuf::from).unwrap_or(default)
}

fn layout() -> Result<Paths> {
    let home = home_dir()?;
    let config = env_or("XDG_CONFIG_HOME", home.join(".config"));
    let data = env_or("XDG_DATA_HOME", home.join(".local/share"));
    let state = env_or("XDG_STATE_HOME", home.join(".local/state"));
    let root = data.join("voxtype-redux");
    Ok(Paths {
        model: data.join("voxtype/models/redux-packed.gguf"),
        client: home.join(".local/bin/voxtype-redux"),
        worker: root.join("adapter.py"),
        library: root.join("runtime/libparakeet.so"),
        license: root.join("NOTICE.md"),
        unit: config.join("systemd/user/voxtype-redux.service"),
        receipt: root.join("hub-install.json"),
        log: state.join("redku/redux-install.log"),
    })
}

fn digest(path: &Path) -> Result<String> {
    let mut stream = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

// ---------------------------------------------------------------------------
// Minimal JSON: string escaping (json.dumps shapes we write) and a parser
// for the receipt (objects/arrays/strings/numbers/bools/null). No serde —
// sha2 is the only external crate.

fn json_escape_into(out: &mut String, text: &str, ensure_ascii: bool) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", ch as u32));
            }
            ch if ensure_ascii && (ch as u32) > 0x7e => {
                let mut pair = [0u16; 2];
                for unit in ch.encode_utf16(&mut pair) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

fn json_string(text: &str, ensure_ascii: bool) -> String {
    let mut out = String::new();
    json_escape_into(&mut out, text, ensure_ascii);
    out
}

/// `json.dumps({'owner': OWNER, 'files': hashes}, indent=2) + '\n'`.
fn receipt_json(files: &[(String, String)]) -> String {
    let mut out = String::from("{\n  \"owner\": ");
    out.push_str(&json_string(OWNER, true));
    out.push_str(",\n  \"files\": ");
    if files.is_empty() {
        out.push_str("{}");
    } else {
        out.push_str("{\n");
        for (index, (path, hash)) in files.iter().enumerate() {
            out.push_str("    ");
            out.push_str(&json_string(path, true));
            out.push_str(": ");
            out.push_str(&json_string(hash, true));
            if index + 1 < files.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  }");
    }
    out.push_str("\n}\n");
    out
}

#[derive(Debug, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Number,
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().find(|(name, _)| name == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(text: &str) -> std::result::Result<Json, String> {
        let mut parser = JsonParser {
            bytes: text.as_bytes(),
            pos: 0,
        };
        parser.skip_ws();
        let value = parser.value()?;
        parser.skip_ws();
        if parser.pos != parser.bytes.len() {
            return Err("trailing characters".into());
        }
        Ok(value)
    }

    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn value(&mut self) -> std::result::Result<Json, String> {
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                let mut pairs = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(Json::Object(pairs));
                }
                loop {
                    self.skip_ws();
                    let Json::Str(key) = self.value()? else {
                        return Err("object key is not a string".into());
                    };
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err("expected ':' in object".into());
                    }
                    self.pos += 1;
                    self.skip_ws();
                    let value = self.value()?;
                    pairs.push((key, value));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(Json::Object(pairs));
                        }
                        _ => return Err("expected ',' or '}' in object".into()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                loop {
                    self.skip_ws();
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(Json::Array(items));
                        }
                        _ => return Err("expected ',' or ']' in array".into()),
                    }
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-') | Some(b'0'..=b'9') => {
                while self
                    .bytes
                    .get(self.pos)
                    .is_some_and(|b| matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'))
                {
                    self.pos += 1;
                }
                Ok(Json::Number)
            }
            _ => Err(format!("unexpected character at {}", self.pos)),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> std::result::Result<Json, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err("invalid literal".into())
        }
    }

    fn hex4(&mut self) -> std::result::Result<u32, String> {
        let digits = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("truncated \\u escape")?;
        let text = std::str::from_utf8(digits).map_err(|_| "bad \\u escape")?;
        let value = u32::from_str_radix(text, 16).map_err(|_| "bad \\u escape")?;
        self.pos += 4;
        Ok(value)
    }

    fn string(&mut self) -> std::result::Result<String, String> {
        // Caller saw the opening quote.
        self.pos += 1;
        let mut out = String::new();
        loop {
            let byte = self.peek().ok_or("unterminated string")?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = self.peek().ok_or("unterminated string")?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xd800..0xdc00).contains(&first)
                                && self.bytes[self.pos..].starts_with(b"\\u")
                            {
                                self.pos += 2;
                                let second = self.hex4()?;
                                let combined =
                                    0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
                                out.push(char::from_u32(combined).unwrap_or('\u{fffd}'));
                            } else {
                                out.push(char::from_u32(first).unwrap_or('\u{fffd}'));
                            }
                        }
                        _ => return Err("invalid escape".into()),
                    }
                }
                _ => {
                    // Re-decode the full UTF-8 sequence starting at pos-1.
                    let start = self.pos - 1;
                    let width = utf8_width(byte);
                    let end = (start + width).min(self.bytes.len());
                    let text = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| "invalid UTF-8 in string")?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
    }
}

fn utf8_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xf0 {
        4
    } else if first >= 0xe0 {
        3
    } else {
        2
    }
}

// ---------------------------------------------------------------------------
// Receipt handling.

#[derive(Debug)]
struct Receipt {
    files: Vec<(String, String)>,
}

fn read_receipt(paths: &Paths) -> Result<Receipt> {
    let text = fs::read_to_string(&paths.receipt)?;
    let doc =
        JsonParser::parse(&text).map_err(|_| runtime("Unrecognized Redux installation receipt"))?;
    let owner_ok = matches!(doc.get("owner"), Some(Json::Str(owner)) if owner == OWNER);
    let Some(Json::Object(pairs)) = doc.get("files") else {
        return Err(runtime("Unrecognized Redux installation receipt"));
    };
    if !owner_ok {
        return Err(runtime("Unrecognized Redux installation receipt"));
    }
    let allowed = paths.allowed();
    if !pairs.iter().all(|(name, _)| allowed.contains(name)) {
        return Err(runtime(
            "Receipt contains files outside the Redux installation",
        ));
    }
    // Non-string hashes can never match a digest; keep them unmatchable
    // rather than rejecting the receipt shape here (setup.py compares the
    // raw JSON value against the hex string later, in validate_remove).
    let files = pairs
        .iter()
        .map(|(name, value)| match value {
            Json::Str(hash) => (name.clone(), hash.clone()),
            _ => (name.clone(), String::new()),
        })
        .collect();
    Ok(Receipt { files })
}

fn validate_remove(paths: &Paths) -> Result<Receipt> {
    if !paths.receipt.exists() {
        return Err(runtime(
            "Redux was not installed from Redku Settings, so there is nothing to remove",
        ));
    }
    let doc = read_receipt(paths)?;
    for (name, expected) in &doc.files {
        let path = Path::new(name);
        let changed = if path.is_symlink() {
            true
        } else if path.exists() {
            digest(path)? != *expected
        } else {
            false
        };
        if changed {
            return Err(runtime(format!(
                "Redux file was changed; leaving installation intact: {name}"
            )));
        }
    }
    Ok(doc)
}

fn unlink_missing_ok(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove(paths: &Paths) -> Result<()> {
    let doc = validate_remove(paths)?;
    for (name, _) in &doc.files {
        unlink_missing_ok(Path::new(name))?;
    }
    unlink_missing_ok(&paths.receipt)?;
    for key in ["library", "worker"] {
        if let Some(path) = paths.by_key(key) {
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tool discovery (shutil.which over an explicit PATH), Python gate.

fn which_in(tool: &str, path_var: &OsStr) -> Option<PathBuf> {
    if tool.contains('/') {
        let candidate = PathBuf::from(tool);
        return is_executable_file(&candidate).then_some(candidate);
    }
    for dir in env::split_paths(path_var) {
        let candidate = dir.join(tool);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

/// A path that Command can spawn directly (a bare name would be searched
/// again in the real PATH, which is wrong under a stubbed PATH).
fn spawn_path(resolved: &Path) -> PathBuf {
    if resolved
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty())
    {
        resolved.to_path_buf()
    } else {
        PathBuf::from(".").join(resolved)
    }
}

fn missing_tools(path_var: &OsStr) -> Result<Option<String>> {
    let missing: Vec<&str> = REQUIRED_TOOLS
        .iter()
        .filter(|(tool, _)| which_in(tool, path_var).is_none())
        .map(|(_, label)| *label)
        .collect();
    if missing.is_empty() {
        return Ok(None);
    }
    let mut message = format!("Building Redux needs {}.", missing.join(", "));
    if let Some(host) = which_in("redku-host", path_var) {
        let output = Command::new(spawn_path(&host))
            .args(["pkg", "advice", "base-devel", "cmake", "git"])
            .env("PATH", path_var)
            .output()?;
        let advice = String::from_utf8_lossy(&output.stdout);
        let advice = advice.trim();
        if !advice.is_empty() {
            message.push_str(&format!(" Install them with: {advice}"));
        }
    }
    Ok(Some(message))
}

/// The installed adapter still runs under python3 (the unit's ExecStart
/// names this interpreter, as sys.executable did), so the >= 3.11 gate
/// setup.py applied to itself becomes this probe of the resolved python3.
fn resolve_python(path_var: &OsStr) -> Result<PathBuf> {
    let Some(python) = which_in("python3", path_var) else {
        return Err(runtime(PYTHON_GATE_MESSAGE));
    };
    let ok = Command::new(spawn_path(&python))
        .arg("-c")
        .arg("import sys; sys.exit(0 if sys.version_info >= (3, 11) else 1)")
        .env("PATH", path_var)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if ok {
        Ok(python)
    } else {
        Err(runtime(PYTHON_GATE_MESSAGE))
    }
}

// ---------------------------------------------------------------------------
// Signals: handler (cancellation flag) and the publish-time mask.

static CANCELLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_signum: i32) {
    CANCELLED.store(true, Ordering::SeqCst);
}

extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
}

fn install_signal_handlers() {
    // SAFETY: on_signal only stores to an atomic. Replaces the default
    // kill for SIGINT/SIGTERM so the installer cancels cleanly, the way
    // setup.py's KeyboardInterrupt handler did.
    unsafe {
        signal(2, on_signal as *const () as usize);
        signal(15, on_signal as *const () as usize);
    }
}

// glibc sigset_t is 128 bytes on the Linux targets Redku ships.
type SigSet = [u64; 16];
const SIG_BLOCK: i32 = 0;
const SIG_UNBLOCK: i32 = 1;

extern "C" {
    fn sigemptyset(set: *mut SigSet) -> i32;
    fn sigaddset(set: *mut SigSet, signum: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const SigSet, oldset: *mut SigSet) -> i32;
}

struct SignalBlock {
    set: SigSet,
}

impl SignalBlock {
    fn new() -> Self {
        let mut set: SigSet = [0; 16];
        // SAFETY: set points to writable, correctly sized storage;
        // pthread_sigmask with SIG_BLOCK only touches it.
        unsafe {
            sigemptyset(&mut set);
            sigaddset(&mut set, 2); // SIGINT
            sigaddset(&mut set, 15); // SIGTERM
            pthread_sigmask(SIG_BLOCK, &set, std::ptr::null_mut());
        }
        SignalBlock { set }
    }
}

impl Drop for SignalBlock {
    fn drop(&mut self) {
        // SAFETY: same set as in new(); unblocking is idempotent.
        unsafe {
            pthread_sigmask(SIG_UNBLOCK, &self.set, std::ptr::null_mut());
        }
    }
}

// ---------------------------------------------------------------------------
// ctypes ABI probe, as a dlopen check over extern "C" (no libloading crate).

const RTLD_NOW: i32 = 2;
type AbiVersionFn = unsafe extern "C" fn() -> i32;

extern "C" {
    fn dlopen(filename: *const std::os::raw::c_char, flag: i32) -> *mut std::ffi::c_void;
    fn dlsym(
        handle: *mut std::ffi::c_void,
        symbol: *const std::os::raw::c_char,
    ) -> *mut std::ffi::c_void;
    fn dlclose(handle: *mut std::ffi::c_void) -> i32;
    fn dlerror() -> *mut std::os::raw::c_char;
}

fn dlopen_probe(path: &Path) -> Result<()> {
    const REQUIRED: &str = "Native runtime does not provide the required adapter ABI";
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| runtime(REQUIRED))?;
    // SAFETY: dlopen/dlsym/dlerror are plain C calls; the handle is closed
    // on every path and the version function is only called while loaded.
    unsafe {
        let handle = dlopen(c_path.as_ptr(), RTLD_NOW);
        if handle.is_null() {
            let error = dlerror();
            if !error.is_null() {
                let message = CStr::from_ptr(error).to_string_lossy().into_owned();
                if !message.is_empty() {
                    return Err(runtime(message));
                }
            }
            return Err(runtime(REQUIRED));
        }
        let version_symbol = CString::new("parakeet_capi_abi_version").unwrap();
        let version_ptr = dlsym(handle, version_symbol.as_ptr());
        if version_ptr.is_null() {
            dlclose(handle);
            return Err(runtime(REQUIRED));
        }
        let abi_version: AbiVersionFn = std::mem::transmute(version_ptr);
        let version = abi_version();
        let concurrency_symbol = CString::new("parakeet_capi_set_concurrency").unwrap();
        let has_concurrency = !dlsym(handle, concurrency_symbol.as_ptr()).is_null();
        dlclose(handle);
        if version < 10 || !has_concurrency {
            return Err(runtime(REQUIRED));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Subprocesses at low priority, output streamed to the log (setup.py's run).

extern "C" {
    fn nice(increment: i32) -> i32;
}

fn lower_priority(command: &mut Command) {
    // SAFETY: nice(10) is async-signal-safe enough for the preexec hook,
    // exactly what setup.py's preexec_fn=os.nice(10) did.
    unsafe {
        command.pre_exec(|| {
            nice(10);
            Ok(())
        });
    }
}

type LineCallback<'a> = dyn FnMut(&[u8]) + 'a;

fn run_command(
    log: &mut dyn Write,
    args: &[String],
    mut on_line: Option<&mut LineCallback<'_>>,
    path_var: &OsStr,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancelled(cancel)?;
    writeln!(log, "$ {}", args.join(" "))?;
    log.flush()?;
    let program = args[0].clone();
    let resolved = which_in(&program, path_var);
    let spawn_target = resolved
        .as_deref()
        .map(spawn_path)
        .unwrap_or_else(|| PathBuf::from(&program));
    let mut command = Command::new(spawn_target);
    // setup.py merges stderr into stdout (subprocess.STDOUT); std cannot
    // share one pipe between the two, so both are drained by reader
    // threads into one channel — same line order per stream, and no child
    // can block on a full stderr pipe.
    command
        .args(&args[1..])
        .env("PATH", path_var)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    lower_priority(&mut command);
    let mut child = command.spawn()?;
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    let out_sender = sender.clone();
    let stdout_reader = thread::spawn(move || {
        pump(stdout, out_sender);
    });
    let stderr_reader = thread::spawn(move || {
        pump(stderr, sender);
    });
    let mut pending: Vec<u8> = Vec::new();
    let outcome: Result<()> = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(InstallError::Cancelled);
        }
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok(chunk) => {
                pending.extend_from_slice(&chunk);
                while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = pending.drain(..=pos).collect();
                    log.write_all(&line)?;
                    if let Some(callback) = &mut on_line {
                        callback(&line);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    if !pending.is_empty() {
        log.write_all(&pending)?;
        if let Some(callback) = &mut on_line {
            callback(&pending);
        }
    }
    let _ = stdout_reader.join();
    let _ = stderr_reader.join();
    outcome?;
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(InstallError::Command {
            args: args.to_vec(),
            code: exit_code(status),
        })
    }
}

/// Drain one child stream into the shared channel until EOF.
fn pump<R: Read>(mut stream: R, sender: mpsc::Sender<Vec<u8>>) {
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                if sender.send(buffer[..count].to_vec()).is_err() {
                    break;
                }
            }
        }
    }
}

fn run_simple(
    log: &mut dyn Write,
    args: &[&str],
    path_var: &OsStr,
    cancel: &AtomicBool,
) -> Result<()> {
    let owned: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    run_command(log, &owned, None, path_var, cancel)
}

// ---------------------------------------------------------------------------
// Model download via curl (std has no TLS; curl is the pragmatic dependency
// setup.py's urllib replaced). Streams to the target as it arrives, reports
// the --progress-bar percentage, then verifies the pinned SHA-256.

/// curl's progress bar opens with a spurious 100.0% segment (total size
/// not yet known) and a redirect can likewise complete at 100% before the
/// real transfer restarts at 0. Holding each fraction back one segment
/// discards those spikes — a held value is only reported once the next
/// segment confirms it did not decrease — while the final segment is
/// flushed at EOF, where a real 100% belongs.
#[derive(Default)]
struct PercentFilter {
    held: Option<f64>,
}

impl PercentFilter {
    fn push(&mut self, fraction: f64, report: &mut dyn FnMut(f64)) {
        if let Some(previous) = self.held.replace(fraction) {
            if fraction >= previous {
                report(previous);
            }
        }
    }

    fn finish(&mut self, report: &mut dyn FnMut(f64)) {
        if let Some(previous) = self.held.take() {
            report(previous);
        }
    }
}

fn curl_percent(segment: &[u8]) -> Option<f64> {
    let percent = segment.iter().rposition(|b| *b == b'%')?;
    let mut start = percent;
    while start > 0 && (segment[start - 1].is_ascii_digit() || segment[start - 1] == b'.') {
        start -= 1;
    }
    if start == percent {
        return None;
    }
    let text = std::str::from_utf8(&segment[start..percent]).ok()?;
    text.parse::<f64>().ok().map(|value| value / 100.0)
}

fn download(
    url: &str,
    target: &Path,
    expected: &str,
    report: &mut dyn FnMut(f64),
    path_var: &OsStr,
    cancel: &AtomicBool,
) -> Result<()> {
    check_cancelled(cancel)?;
    let Some(curl) = which_in("curl", path_var) else {
        return Err(runtime("Downloading the Redux model needs curl"));
    };
    let mut command = Command::new(spawn_path(&curl));
    command
        .args([
            "-fSL",
            "--connect-timeout",
            "30",
            "--speed-limit",
            "1",
            "--speed-time",
            "30",
            "--progress-bar",
            "-o",
        ])
        .arg(target)
        .arg(url)
        .env("PATH", path_var)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stderr = child.stderr.take().expect("stderr piped");
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    let reader = thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    if sender.send(buffer[..count].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let mut pending: Vec<u8> = Vec::new();
    let mut percent_filter = PercentFilter::default();
    let drain_segments =
        |pending: &mut Vec<u8>, filter: &mut PercentFilter, report: &mut dyn FnMut(f64)| {
            while let Some(pos) = pending.iter().position(|b| *b == b'\r' || *b == b'\n') {
                let segment: Vec<u8> = pending.drain(..=pos).collect();
                if let Some(fraction) = curl_percent(&segment) {
                    filter.push(fraction, report);
                }
            }
        };
    let outcome: Result<()> = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            break Err(InstallError::Cancelled);
        }
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok(chunk) => {
                pending.extend_from_slice(&chunk);
                drain_segments(&mut pending, &mut percent_filter, report);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
        }
    };
    if outcome.is_ok() {
        if let Some(fraction) = curl_percent(&pending) {
            percent_filter.push(fraction, report);
        }
        percent_filter.finish(report);
    }
    let _ = reader.join();
    outcome?;
    let status = child.wait()?;
    if !status.success() {
        return Err(runtime(format!(
            "Downloading the Redux model failed (curl exited {})",
            exit_code(status)
        )));
    }
    if digest(target)? != expected {
        return Err(runtime(
            "Redux model checksum mismatch; nothing was installed",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Build.

struct InstallConfig<'a> {
    path_var: OsString,
    model_url: &'a str,
    model_sha: &'a str,
    abi_probe: &'a dyn Fn(&Path) -> Result<()>,
    cancel: &'a AtomicBool,
}

fn build_runtime<W: Write>(
    stage: &Path,
    log: &mut dyn Write,
    progress: &mut Progress<W>,
    config: &InstallConfig<'_>,
) -> Result<(PathBuf, PathBuf)> {
    let source = stage.join("native");
    let build = stage.join("build");
    progress.begin("fetch");
    run_simple(
        log,
        &["git", "init", "-q", &source.to_string_lossy()],
        &config.path_var,
        config.cancel,
    )?;
    progress.advance(0.2);
    run_simple(
        log,
        &[
            "git",
            "-C",
            &source.to_string_lossy(),
            "fetch",
            "--depth",
            "1",
            "https://github.com/mudler/parakeet.cpp.git",
            NATIVE_REV,
        ],
        &config.path_var,
        config.cancel,
    )?;
    progress.advance(0.6);
    run_simple(
        log,
        &[
            "git",
            "-C",
            &source.to_string_lossy(),
            "checkout",
            "--detach",
            "FETCH_HEAD",
        ],
        &config.path_var,
        config.cancel,
    )?;
    run_simple(
        log,
        &[
            "git",
            "-C",
            &source.to_string_lossy(),
            "submodule",
            "update",
            "--init",
            "--depth",
            "1",
            "third_party/ggml",
        ],
        &config.path_var,
        config.cancel,
    )?;
    progress.begin("configure");
    run_simple(
        log,
        &[
            "cmake",
            "-S",
            &source.to_string_lossy(),
            "-B",
            &build.to_string_lossy(),
            "-DCMAKE_BUILD_TYPE=Release",
            "-DPARAKEET_SHARED=ON",
            "-DBUILD_SHARED_LIBS=OFF",
            "-DCMAKE_POSITION_INDEPENDENT_CODE=ON",
            "-DPARAKEET_BUILD_CLI=OFF",
            "-DPARAKEET_BUILD_SERVER=OFF",
            "-DPARAKEET_WITH_CED=OFF",
            "-DPARAKEET_WITH_VOICEDETECT=OFF",
        ],
        &config.path_var,
        config.cancel,
    )?;
    progress.begin("build");
    // Half the cores at most, at low priority, so the desktop stays responsive.
    let cores = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let jobs = (cores / 2).clamp(1, 4).to_string();
    let mut on_line = |line: &[u8]| {
        if let Some(fraction) = build_fraction(&String::from_utf8_lossy(line)) {
            progress.advance(fraction);
        }
    };
    let build_args: Vec<String> = [
        "cmake",
        "--build",
        &build.to_string_lossy(),
        "--target",
        "parakeet",
        "-j",
        &jobs,
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    run_command(
        log,
        &build_args,
        Some(&mut on_line),
        &config.path_var,
        config.cancel,
    )?;
    let library = build.join("libparakeet.so");
    (config.abi_probe)(&library)?;
    Ok((source, library))
}

// ---------------------------------------------------------------------------
// systemd unit and transactional publish.

fn worker_unit(paths: &Paths, python: &Path) -> String {
    // systemd expands percent and dollar even within quoted arguments.
    fn q(text: &str) -> String {
        let doubled = text.replace('%', "%%").replace('$', "$$");
        json_string(&doubled, false)
    }
    format!(
        "[Unit]\n\
Description=Resident Redux adapter for stock Voxtype\n\
[Service]\n\
Type=notify\n\
NotifyAccess=main\n\
ExecStart={} {} serve --backend cpp --model {} --library {} --pool-threads 4 --chunk-seconds 30\n\
RuntimeDirectory=voxtype-redux\n\
RuntimeDirectoryMode=0700\n\
UMask=0077\n\
Restart=on-failure\n\
RestartSec=2\n\
TimeoutStartSec=180\n\
TimeoutStopSec=15\n\
[Install]\n\
WantedBy=default.target\n",
        q(&python.to_string_lossy()),
        q(&paths.worker.to_string_lossy()),
        q(&paths.model.to_string_lossy()),
        q(&paths.library.to_string_lossy()),
    )
}

enum Content<'a> {
    File(&'a Path),
    Bytes(&'a [u8]),
}

fn publish(paths: &Paths, contents: &[(&str, Content<'_>)], cancel: &AtomicBool) -> Result<()> {
    let mut installed: Vec<PathBuf> = Vec::new();
    let mut prepared: Vec<PathBuf> = Vec::new();
    let receipt_tmp = paths.receipt.with_extension("tmp");
    let result = publish_inner(
        paths,
        contents,
        &receipt_tmp,
        &mut installed,
        &mut prepared,
        cancel,
    );
    for tmp in &prepared {
        let _ = fs::remove_file(tmp);
    }
    let _ = fs::remove_file(&receipt_tmp);
    result
}

fn publish_inner(
    paths: &Paths,
    contents: &[(&str, Content<'_>)],
    receipt_tmp: &Path,
    installed: &mut Vec<PathBuf>,
    prepared: &mut Vec<PathBuf>,
    cancel: &AtomicBool,
) -> Result<()> {
    let mut hashes: Vec<(String, String)> = Vec::new();
    for (key, value) in contents {
        // Cancelable while preparing (setup.py's KeyboardInterrupt landed
        // here too, with the finally-block cleaning the .installing temps);
        // only the hard-link window below is masked.
        check_cancelled(cancel)?;
        let dest = paths
            .by_key(key)
            .ok_or_else(|| runtime(format!("unknown Redux file key: {key}")))?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let file_name = dest
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = dest.with_file_name(format!("{file_name}.installing"));
        // Exclusive creation never overwrites user files or follows symlinks.
        let mut stream = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        prepared.push(tmp.clone());
        match value {
            Content::File(source) => {
                let mut input = File::open(source)?;
                io::copy(&mut input, &mut stream)?;
            }
            Content::Bytes(bytes) => stream.write_all(bytes)?,
        }
        drop(stream);
        let mode = if matches!(*key, "client" | "worker" | "library") {
            0o755
        } else {
            0o600
        };
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        hashes.push((path_to_string(dest), digest(&tmp)?));
    }
    fs::write(receipt_tmp, receipt_json(&hashes))?;
    fs::set_permissions(receipt_tmp, fs::Permissions::from_mode(0o600))?;
    // Publish only complete files. Blocking termination here protects the
    // few renames (hard links); rollback of a failed link also runs masked.
    let mut link_result: Result<()> = Ok(());
    {
        let _guard = SignalBlock::new();
        for ((key, _), tmp) in contents.iter().zip(prepared.iter()) {
            let dest = paths.by_key(key).expect("validated above");
            match fs::hard_link(tmp, dest) {
                Ok(()) => installed.push(dest.to_path_buf()),
                Err(error) => {
                    link_result = Err(error.into());
                    break;
                }
            }
        }
        if link_result.is_ok() {
            if let Err(error) = fs::hard_link(receipt_tmp, &paths.receipt) {
                link_result = Err(error.into());
            }
        }
        if link_result.is_err() {
            for path in installed.iter().rev() {
                let _ = fs::remove_file(path);
            }
        }
    }
    link_result
}

// ---------------------------------------------------------------------------
// Install.

fn install_with<W: Write>(
    paths: &Paths,
    stage: &Path,
    progress: &mut Progress<W>,
    config: &InstallConfig<'_>,
) -> Result<()> {
    if let Some(message) = missing_tools(&config.path_var)? {
        return Err(runtime(message));
    }
    // A missing curl fails here rather than after the expensive build;
    // otherwise the preflight order and messages are setup.py's.
    if which_in("curl", &config.path_var).is_none() {
        return Err(runtime("Downloading the Redux model needs curl"));
    }
    let python = resolve_python(&config.path_var)?;
    if paths
        .all()
        .iter()
        .any(|path| path.symlink_metadata().is_ok())
    {
        return Err(runtime(
            "Redux files already exist; remove them before installing it from Redku Settings",
        ));
    }
    if let Some(parent) = paths.log.parent() {
        fs::create_dir_all(parent)?;
    }
    let (source, library) = {
        let mut log = File::create(&paths.log)?;
        match build_runtime(stage, &mut log, progress, config) {
            Ok(pair) => pair,
            Err(InstallError::Command { args, code }) => {
                let program = Path::new(&args[0])
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| args[0].clone());
                return Err(runtime(format!(
                    "The speech runtime did not build ({program} exited {code}). The full log is in {}",
                    paths.log.display()
                )));
            }
            Err(error) => return Err(error),
        }
    };
    progress.begin("download");
    let model = stage.join("redux-packed.gguf");
    let mut report = |fraction: f64| progress.advance(fraction);
    download(
        config.model_url,
        &model,
        config.model_sha,
        &mut report,
        &config.path_var,
        config.cancel,
    )?;
    progress.begin("install");
    let adapter = fs::read(stage.join("adapter.py"))?;
    let mut notice: Vec<u8> = Vec::new();
    for (index, source_path) in [
        stage.join("UPSTREAM.md"),
        stage.join("LICENSE"),
        source.join("LICENSE"),
        source.join("third_party/ggml/LICENSE"),
    ]
    .iter()
    .enumerate()
    {
        if index > 0 {
            notice.push(b'\n');
        }
        notice.extend_from_slice(&fs::read(source_path)?);
    }
    notice.push(b'\n');
    publish(
        paths,
        &[
            ("model", Content::File(&model)),
            ("library", Content::File(&library)),
            ("client", Content::Bytes(&adapter)),
            ("worker", Content::Bytes(&adapter)),
            (
                "unit",
                Content::Bytes(worker_unit(paths, &python).as_bytes()),
            ),
            ("license", Content::Bytes(&notice)),
        ],
        config.cancel,
    )?;
    check_cancelled(config.cancel)?;
    progress.advance(1.0);
    Ok(())
}

/// The stage/asset directory: beside the executable first (setup.py sat
/// next to adapter.py), then a checkout-shaped ancestor of the executable
/// or of the working directory (cargo run from the repo), so a development
/// binary finds `ryoku/hub/backend/assets/redux/` in this tree.
fn resolve_assets_dir() -> PathBuf {
    fn search(start: &Path) -> Option<PathBuf> {
        for ancestor in start.ancestors() {
            let nested = ancestor.join("ryoku/hub/backend/assets/redux");
            if nested.join("adapter.py").is_file() {
                return Some(nested);
            }
            if ancestor.join("adapter.py").is_file() {
                return Some(ancestor.to_path_buf());
            }
        }
        None
    }
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    if let Some(found) = search(&exe_dir) {
        return found;
    }
    if let Ok(cwd) = env::current_dir() {
        if let Some(found) = search(&cwd) {
            return found;
        }
    }
    exe_dir
}

// ---------------------------------------------------------------------------
// CLI (argparse-shaped): help and errors mirror observing setup.py.

const DESCRIPTION: &str = "Transactional user installation for the Hub's Redux adapter option.";
const CHOICES: &str = "install,check-remove,remove";

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Action {
    Install,
    CheckRemove,
    Remove,
}

enum Parsed {
    Run(Action),
    Help,
    Error(String),
}

fn usage_line(program: &str) -> String {
    format!("usage: {program} [-h] {{{CHOICES}}}")
}

fn help_text(program: &str) -> String {
    format!(
        "{}\n\n{DESCRIPTION}\n\npositional arguments:\n  {{{CHOICES}}}\n\noptions:\n  -h, --help            show this help message and exit\n",
        usage_line(program)
    )
}

fn parse_error(program: &str, message: &str) -> String {
    format!("{}\n{program}: error: {message}\n", usage_line(program))
}

fn is_help_token(token: &str) -> bool {
    // argparse also expands short clusters like -xh; the lone -h then still
    // fires help unless an invalid positional precedes it (handled by the
    // caller). A token like -hx is treated the same way here.
    token == "--help"
        || (token.starts_with('-') && !token.starts_with("--") && token[1..].starts_with('h'))
}

fn parse_args(args: &[String], program: &str) -> Parsed {
    let mut action: Option<String> = None;
    let mut extras: Vec<String> = Vec::new();
    let mut positional_only = false;
    let invalid_choice = |value: &str| {
        Parsed::Error(parse_error(
            program,
            &format!(
                "argument action: invalid choice: '{value}' (choose from 'install', 'check-remove', 'remove')"
            ),
        ))
    };
    for token in args {
        if !positional_only && token == "--" {
            positional_only = true;
            continue;
        }
        if !positional_only && is_help_token(token) {
            if let Some(value) = &action {
                if !matches!(value.as_str(), "install" | "check-remove" | "remove") {
                    return invalid_choice(value);
                }
            }
            return Parsed::Help;
        }
        if !positional_only && token.starts_with('-') && token != "-" {
            extras.push(token.clone());
            continue;
        }
        match &action {
            None => action = Some(token.clone()),
            Some(_) => extras.push(token.clone()),
        }
    }
    let Some(value) = action else {
        return Parsed::Error(parse_error(
            program,
            "the following arguments are required: action",
        ));
    };
    let action = match value.as_str() {
        "install" => Action::Install,
        "check-remove" => Action::CheckRemove,
        "remove" => Action::Remove,
        _ => return invalid_choice(&value),
    };
    if !extras.is_empty() {
        return Parsed::Error(parse_error(
            program,
            &format!("unrecognized arguments: {}", extras.join(" ")),
        ));
    }
    Parsed::Run(action)
}

fn program_name(argv0: Option<&OsString>) -> String {
    argv0
        .and_then(|value| Path::new(value).file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "redku-redux-setup".to_string())
}

fn run(action: Action) -> Result<()> {
    let paths = layout()?;
    match action {
        Action::Install => {
            let stage = resolve_assets_dir();
            let path_var = env::var_os("PATH").unwrap_or_default();
            let config = InstallConfig {
                path_var,
                model_url: MODEL_URL,
                model_sha: MODEL_SHA,
                abi_probe: &dlopen_probe,
                cancel: &CANCELLED,
            };
            let stdout = io::stdout();
            let mut progress = Progress::new(stdout.lock());
            install_with(&paths, &stage, &mut progress, &config)
        }
        Action::CheckRemove => validate_remove(&paths).map(|_| ()),
        Action::Remove => remove(&paths),
    }
}

fn real_main() -> i32 {
    let mut argv = env::args_os();
    let argv0 = argv.next();
    let program = program_name(argv0.as_ref());
    let args: Vec<String> = argv.map(|arg| arg.to_string_lossy().into_owned()).collect();
    let action = match parse_args(&args, &program) {
        Parsed::Help => {
            print!("{}", help_text(&program));
            let _ = io::stdout().flush();
            return 0;
        }
        Parsed::Error(text) => {
            eprint!("{text}");
            return 2;
        }
        Parsed::Run(action) => action,
    };
    install_signal_handlers();
    match run(action) {
        Ok(()) => 0,
        Err(error) => {
            let message = error.to_string();
            if message.is_empty() {
                eprintln!("Installation canceled");
            } else {
                eprintln!("{message}");
            }
            1
        }
    }
}

fn main() {
    std::process::exit(real_main());
}

// ---------------------------------------------------------------------------
// Tests: setup_test.py's scenarios, stubbed at the subprocess/filesystem
// level (PATH stub scripts for git/cmake/curl/redku-host, a stub ABI probe,
// fake staged assets) instead of mocking ctypes/unittest internals.

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> TempDir {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = env::temp_dir().join(format!(
                "redku-redux-setup-test-{}-{label}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            TempDir { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn paths_under(root: &Path) -> Paths {
        let home = root.join("home");
        let data = root.join("data");
        let config = root.join("config");
        let state = root.join("state");
        let install_root = data.join("voxtype-redux");
        Paths {
            model: data.join("voxtype/models/redux-packed.gguf"),
            client: home.join(".local/bin/voxtype-redux"),
            worker: install_root.join("adapter.py"),
            library: install_root.join("runtime/libparakeet.so"),
            license: install_root.join("NOTICE.md"),
            unit: config.join("systemd/user/voxtype-redux.service"),
            receipt: install_root.join("hub-install.json"),
            log: state.join("redku/redux-install.log"),
        }
    }

    fn write_stub(bin: &Path, name: &str, body: &str) {
        fs::create_dir_all(bin).unwrap();
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// PATH stubs for a full fake install. The git stub creates the native
    /// tree (with both LICENSE files), cmake emits the make-style lines
    /// setup_test.py feeds through on_line and drops a fake library, curl
    /// writes b"model" and a 100% progress line to stderr.
    fn stub_bin(root: &Path) -> PathBuf {
        let bin = root.join("stub-bin");
        let git_log = root.join("git.log");
        let curl_log = root.join("curl.log");
        write_stub(
            &bin,
            "git",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nlast=\"\"\nfor a in \"$@\"; do last=\"$a\"; done\nif [ \"$1\" = \"init\" ]; then\n  mkdir -p \"$last/third_party/ggml\"\n  printf 'native license' > \"$last/LICENSE\"\n  printf 'ggml license' > \"$last/third_party/ggml/LICENSE\"\nfi\nexit 0\n",
                git_log.display()
            ),
        );
        write_stub(
            &bin,
            "cmake",
            "#!/bin/sh\nif [ \"$1\" = \"--build\" ]; then\n  printf '%s\\n' '[ 10%] Building C object a.o'\n  printf '%s\\n' '[ 60%] Building CXX object b.o'\n  printf '%s\\n' '[100%] Linking'\n  mkdir -p \"$2\"\n  printf 'library' > \"$2/libparakeet.so\"\nfi\nexit 0\n",
        );
        write_stub(
            &bin,
            "curl",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nout=\"\"\nprev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-o\" ]; then out=\"$a\"; fi\n  prev=\"$a\"\ndone\nprintf '#==== 100.0%%\\n' >&2\nprintf 'model' > \"$out\"\nexit 0\n",
                curl_log.display()
            ),
        );
        bin
    }

    fn stage_dir(root: &Path) -> PathBuf {
        let stage = root.join("stage");
        fs::create_dir_all(&stage).unwrap();
        fs::write(stage.join("adapter.py"), b"adapter bytes\n").unwrap();
        fs::write(stage.join("UPSTREAM.md"), b"upstream notice").unwrap();
        fs::write(stage.join("LICENSE"), b"adapter license").unwrap();
        stage
    }

    fn model_sha_of_model() -> String {
        // digest() of b"model", computed through the production helper.
        let dir = TempDir::new("modelsha");
        let file = dir.path.join("model");
        fs::write(&file, b"model").unwrap();
        digest(&file).unwrap()
    }

    struct Fixture {
        root: TempDir,
        paths: Paths,
        stage: PathBuf,
        path_var: OsString,
    }

    fn fixture(label: &str) -> Fixture {
        let root = TempDir::new(label);
        let paths = paths_under(&root.path);
        let stage = stage_dir(&root.path);
        let bin = stub_bin(&root.path);
        let path_var = OsString::from(format!("{}:/usr/bin:/bin", bin.display()));
        Fixture {
            root,
            paths,
            stage,
            path_var,
        }
    }

    fn install(fixture: &Fixture, out: &mut Vec<u8>) -> Result<()> {
        let sha = model_sha_of_model();
        let cancel = AtomicBool::new(false);
        let config = InstallConfig {
            path_var: fixture.path_var.clone(),
            model_url: MODEL_URL,
            model_sha: &sha,
            abi_probe: &(|_| Ok(())),
            cancel: &cancel,
        };
        let mut progress = Progress::new(&mut *out);
        install_with(&fixture.paths, &fixture.stage, &mut progress, &config)
    }

    fn install_ok(fixture: &Fixture) -> Vec<u8> {
        let mut out = Vec::new();
        install(fixture, &mut out).unwrap();
        out
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn pinned_constants_match_setup_py() {
        assert_eq!(NATIVE_REV, "5c9b0fbbd8e611d88e47d7e1ebae9bca9b447e8f");
        assert_eq!(
            MODEL_SHA,
            "574614b9a4d9f72ab202877a7ad6a1f4bf819dd1d27b9d42dfe8cd429fcebdd5"
        );
        assert_eq!(
            MODEL_URL,
            format!(
                "https://huggingface.co/mudler/parakeet-cpp-gguf/resolve/{MODEL_REV}/redux-packed.gguf"
            )
        );
        assert_eq!(OWNER, "redku-redux-v1");
        assert_eq!(
            STEPS,
            [
                ("fetch", (0, 8)),
                ("configure", (8, 12)),
                ("build", (12, 72)),
                ("download", (72, 97)),
                ("install", (97, 100)),
            ]
        );
    }

    #[test]
    fn install_remove_and_reinstall() {
        let fixture = fixture("install");
        let unrelated = fixture.paths.model.parent().unwrap().join("keep.gguf");
        fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
        fs::write(&unrelated, "keep").unwrap();

        install_ok(&fixture);
        for path in fixture.paths.all() {
            assert!(path.is_file(), "{}", path.display());
        }
        assert_eq!(fs::read(&fixture.paths.client).unwrap(), b"adapter bytes\n");
        assert_eq!(fs::read(&fixture.paths.worker).unwrap(), b"adapter bytes\n");
        assert_eq!(fs::read(&fixture.paths.model).unwrap(), b"model");
        assert_eq!(fs::read(&fixture.paths.library).unwrap(), b"library");
        let notice = fs::read(&fixture.paths.license).unwrap();
        assert_eq!(
            notice,
            b"upstream notice\nadapter license\nnative license\nggml license\n"
        );
        assert_eq!(mode(&fixture.paths.client), 0o755);
        assert_eq!(mode(&fixture.paths.worker), 0o755);
        assert_eq!(mode(&fixture.paths.library), 0o755);
        assert_eq!(mode(&fixture.paths.model), 0o600);
        assert_eq!(mode(&fixture.paths.unit), 0o600);
        assert_eq!(mode(&fixture.paths.license), 0o600);
        assert_eq!(mode(&fixture.paths.receipt), 0o600);
        let unit = fs::read_to_string(&fixture.paths.unit).unwrap();
        assert!(
            unit.contains("--pool-threads 4 --chunk-seconds 30"),
            "{unit}"
        );

        // The stubbed subprocesses received the pinned revisions/URL.
        let git_log = fs::read_to_string(fixture.root.path.join("git.log")).unwrap();
        assert!(
            git_log.contains(&format!(
                "-C {} fetch --depth 1 https://github.com/mudler/parakeet.cpp.git {NATIVE_REV}",
                fixture.stage.join("native").display()
            )),
            "{git_log}"
        );
        let curl_log = fs::read_to_string(fixture.root.path.join("curl.log")).unwrap();
        assert!(curl_log.contains(MODEL_URL), "{curl_log}");

        remove(&fixture.paths).unwrap();
        for path in fixture.paths.all() {
            assert!(!path.exists(), "{}", path.display());
        }
        assert!(unrelated.exists());

        fs::remove_dir_all(fixture.stage.join("build")).unwrap();
        fs::remove_dir_all(fixture.stage.join("native")).unwrap();
        install_ok(&fixture);
        assert!(fixture.paths.receipt.exists());
    }

    #[test]
    fn progress_walks_every_step_once_and_never_goes_back() {
        let fixture = fixture("progress");
        let out = install_ok(&fixture);
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let stages: Vec<&str> = lines
            .iter()
            .filter_map(|line| line.strip_prefix("stage: "))
            .collect();
        let expected: Vec<&str> = STEPS.iter().map(|(name, _)| *name).collect();
        assert_eq!(stages, expected);
        let percents: Vec<i32> = lines
            .iter()
            .filter(|line| line.ends_with('%'))
            .map(|line| line.trim_end_matches('%').parse().unwrap())
            .collect();
        let mut unique = percents.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(percents, unique, "percents: {percents:?}");
        assert_eq!(percents.last(), Some(&100));
        let log = fs::read_to_string(&fixture.paths.log).unwrap();
        assert!(log.contains("[ 60%] Building CXX object b.o"), "{log}");
        assert!(log.contains("$ git init -q"), "{log}");
    }

    #[test]
    fn build_status_lines() {
        assert_eq!(build_fraction("[ 45%] Building CXX object x.o"), Some(0.45));
        assert_eq!(build_fraction("[3/12] Building CXX object x.o"), Some(0.25));
        assert_eq!(build_fraction("[100%] Linking"), Some(1.0));
        assert_eq!(build_fraction("[0/0] Nothing"), None);
        assert_eq!(build_fraction("-- Configuring done"), None);
        assert_eq!(build_fraction(" [ 45%] Indented"), None);
    }

    #[test]
    fn progress_clamps_and_only_moves_forward() {
        let mut out: Vec<u8> = Vec::new();
        let mut progress = Progress::new(&mut out);
        progress.begin("fetch");
        progress.advance(0.5); // 4%
        progress.advance(0.25); // would be 2%: suppressed
        progress.advance(7.5); // clamped to 1.0 -> 8%
        progress.begin("install");
        progress.advance(-2.0); // clamped to 0.0 -> 97%
        progress.advance(1.0);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "stage: fetch\n0%\n4%\n8%\nstage: install\n97%\n100%\n"
        );
    }

    #[test]
    fn curl_percent_filter_discards_spurious_spikes() {
        let mut reported: Vec<f64> = Vec::new();
        let mut filter = PercentFilter::default();
        // curl's opening 100.0% (unknown total), then the real climb.
        for fraction in [1.0, 0.0, 0.002, 0.5, 1.0] {
            filter.push(fraction, &mut |f| reported.push(f));
        }
        filter.finish(&mut |f| reported.push(f));
        assert_eq!(reported, vec![0.0, 0.002, 0.5, 1.0]);

        // A lone final segment (the curl stub) still reports at EOF.
        let mut reported: Vec<f64> = Vec::new();
        let mut filter = PercentFilter::default();
        filter.push(1.0, &mut |f| reported.push(f));
        assert!(reported.is_empty());
        filter.finish(&mut |f| reported.push(f));
        assert_eq!(reported, vec![1.0]);
    }

    #[test]
    fn missing_tools_are_named_with_the_install_command() {
        let root = TempDir::new("missing");
        let bin = root.path.join("bin");
        write_stub(&bin, "git", "#!/bin/sh\nexit 0\n");
        write_stub(&bin, "make", "#!/bin/sh\nexit 0\n");
        write_stub(
            &bin,
            "redku-host",
            "#!/bin/sh\nprintf 'sudo pacman -S base-devel cmake git\\n'\n",
        );
        let message = missing_tools(OsStr::new(&bin)).unwrap().unwrap();
        assert!(
            message.contains("Building Redux needs cmake, a C++ compiler."),
            "{message}"
        );
        assert!(
            message.contains("Install them with: sudo pacman -S base-devel cmake git"),
            "{message}"
        );
    }

    #[test]
    fn no_missing_tools_when_all_present() {
        let fixture = fixture("toolspresent");
        // stub bin has git/cmake/curl plus real /usr/bin c++/make.
        assert_eq!(missing_tools(&fixture.path_var).unwrap(), None);
    }

    #[test]
    fn modified_files_are_not_deleted() {
        let fixture = fixture("modified");
        install_ok(&fixture);
        fs::write(&fixture.paths.client, "user edited").unwrap();
        let error = remove(&fixture.paths).unwrap_err().to_string();
        assert!(error.contains("changed"), "{error}");
        assert!(fixture.paths.model.exists());
        assert!(fixture.paths.receipt.exists());
    }

    #[test]
    fn failed_download_publishes_nothing() {
        let fixture = fixture("delfail");
        write_stub(
            &fixture.root.path.join("stub-bin"),
            "curl",
            "#!/bin/sh\nexit 22\n",
        );
        let mut out = Vec::new();
        let error = install(&fixture, &mut out).unwrap_err().to_string();
        assert!(error.contains("curl exited 22"), "{error}");
        for path in fixture.paths.all() {
            assert!(!path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn canceled_download_aborts_and_publishes_nothing() {
        let root = TempDir::new("cancel");
        let bin = root.path.join("bin");
        write_stub(&bin, "curl", "#!/bin/sh\nexec /usr/bin/sleep 30\n");
        let target = root.path.join("model.gguf");
        let cancel = AtomicBool::new(false);
        let path_var = OsString::from(format!("{}:/usr/bin:/bin", bin.display()));
        thread::scope(|scope| {
            let handle = scope.spawn(|| {
                download(
                    MODEL_URL,
                    &target,
                    MODEL_SHA,
                    &mut |_| {},
                    &path_var,
                    &cancel,
                )
            });
            thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
            let error = handle.join().unwrap().unwrap_err().to_string();
            assert_eq!(error, "Installation canceled");
        });
        assert!(!target.exists());
    }

    #[test]
    fn checksum_mismatch_publishes_nothing() {
        let root = TempDir::new("checksum");
        let bin = stub_bin(&root.path);
        let target = root.path.join("model.gguf");
        let cancel = AtomicBool::new(false);
        let path_var = OsString::from(format!("{}:/usr/bin:/bin", bin.display()));
        let error = download(
            MODEL_URL,
            &target,
            &"0".repeat(64),
            &mut |_| {},
            &path_var,
            &cancel,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            error,
            "Redux model checksum mismatch; nothing was installed"
        );
    }

    #[test]
    fn publish_failure_rolls_back() {
        let root = TempDir::new("rollback");
        let paths = paths_under(&root.path);
        let source = root.path.join("source.bin");
        fs::write(&source, b"payload").unwrap();
        // Pre-existing user file at the third destination: the exclusive
        // hard link for it fails after model+library already linked.
        fs::create_dir_all(paths.client.parent().unwrap()).unwrap();
        fs::write(&paths.client, "user file").unwrap();
        let result = publish(
            &paths,
            &[
                ("model", Content::File(&source)),
                ("library", Content::File(&source)),
                ("client", Content::Bytes(b"adapter")),
            ],
            &AtomicBool::new(false),
        );
        assert!(result.is_err());
        assert!(!paths.model.exists());
        assert!(!paths.library.exists());
        assert_eq!(fs::read(&paths.client).unwrap(), b"user file");
        assert!(!paths.receipt.exists());
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with(".installing")
                {
                    found.push(path);
                }
            }
        }
        let mut leftovers = Vec::new();
        walk(&root.path, &mut leftovers);
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn unrecognized_receipt_cannot_delete_other_files() {
        let root = TempDir::new("outside");
        let paths = paths_under(&root.path);
        fs::create_dir_all(paths.receipt.parent().unwrap()).unwrap();
        let external = root.path.join("keep");
        fs::write(&external, "keep").unwrap();
        let doc = format!(
            "{{\"owner\": \"{OWNER}\", \"files\": {{\"{}\": \"{}\"}}}}\n",
            external.display(),
            digest(&external).unwrap()
        );
        fs::write(&paths.receipt, doc).unwrap();
        let error = remove(&paths).unwrap_err().to_string();
        assert!(error.contains("outside"), "{error}");
        assert!(external.exists());
    }

    #[test]
    fn wrong_owner_receipt_is_unrecognized() {
        let root = TempDir::new("owner");
        let paths = paths_under(&root.path);
        fs::create_dir_all(paths.receipt.parent().unwrap()).unwrap();
        fs::write(
            &paths.receipt,
            "{\"owner\": \"someone-else\", \"files\": {}}\n",
        )
        .unwrap();
        let error = validate_remove(&paths).unwrap_err().to_string();
        assert_eq!(error, "Unrecognized Redux installation receipt");
    }

    #[test]
    fn malformed_receipt_is_unrecognized() {
        let root = TempDir::new("malformed");
        let paths = paths_under(&root.path);
        fs::create_dir_all(paths.receipt.parent().unwrap()).unwrap();
        fs::write(&paths.receipt, "not json").unwrap();
        let error = validate_remove(&paths).unwrap_err().to_string();
        assert_eq!(error, "Unrecognized Redux installation receipt");
    }

    #[test]
    fn removal_without_a_receipt_is_refused() {
        let root = TempDir::new("noreceipt");
        let paths = paths_under(&root.path);
        let error = remove(&paths).unwrap_err().to_string();
        assert_eq!(
            error,
            "Redux was not installed from Redku Settings, so there is nothing to remove"
        );
    }

    #[test]
    fn python_too_old_is_refused_before_building() {
        let root = TempDir::new("pyold");
        let bin = root.path.join("bin");
        for tool in ["git", "cmake", "make", "c++", "curl"] {
            write_stub(&bin, tool, "#!/bin/sh\nexit 0\n");
        }
        write_stub(&bin, "python3", "#!/bin/sh\nexit 1\n");
        let paths = paths_under(&root.path);
        let stage = stage_dir(&root.path);
        let cancel = AtomicBool::new(false);
        let sha = model_sha_of_model();
        let config = InstallConfig {
            path_var: OsString::from(bin.as_os_str()),
            model_url: MODEL_URL,
            model_sha: &sha,
            abi_probe: &(|_| Ok(())),
            cancel: &cancel,
        };
        let mut out = Vec::new();
        let mut progress = Progress::new(&mut out);
        let error = install_with(&paths, &stage, &mut progress, &config)
            .unwrap_err()
            .to_string();
        assert_eq!(error, PYTHON_GATE_MESSAGE);
        assert!(!stage.join("native").exists());
    }

    #[test]
    fn existing_files_are_refused() {
        let fixture = fixture("exists");
        fs::create_dir_all(fixture.paths.receipt.parent().unwrap()).unwrap();
        fs::write(&fixture.paths.receipt, b"").unwrap();
        let mut out = Vec::new();
        let error = install(&fixture, &mut out).unwrap_err().to_string();
        assert!(error.contains("already exist"), "{error}");
    }

    #[test]
    fn build_failure_names_the_tool_and_log() {
        let fixture = fixture("buildfail");
        write_stub(
            &fixture.root.path.join("stub-bin"),
            "cmake",
            "#!/bin/sh\nif [ \"$1\" = \"--build\" ]; then exit 3; fi\nexit 0\n",
        );
        let mut out = Vec::new();
        let error = install(&fixture, &mut out).unwrap_err().to_string();
        assert!(
            error.contains("The speech runtime did not build (cmake exited 3)"),
            "{error}"
        );
        assert!(error.contains("redux-install.log"), "{error}");
        assert!(fs::read_to_string(&fixture.paths.log)
            .unwrap()
            .contains("$ cmake --build"));
        for path in fixture.paths.all() {
            assert!(!path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn worker_unit_escapes_percent_dollar_and_quotes() {
        let root = TempDir::new("unit");
        let weird = root.path.join("a%b$c\"d");
        let mut paths = paths_under(&weird);
        paths.worker = weird.join("worker.py");
        paths.model = weird.join("model.gguf");
        paths.library = weird.join("libparakeet.so");
        let unit = worker_unit(&paths, Path::new("/usr/bin/python3"));
        let exec: Vec<&str> = unit
            .lines()
            .filter(|line| line.starts_with("ExecStart="))
            .collect();
        assert_eq!(exec.len(), 1);
        assert!(exec[0].contains("\"/usr/bin/python3\""), "{}", exec[0]);
        assert!(exec[0].contains("a%%b$$c\\\"d/worker.py"), "{}", exec[0]);
        assert!(unit.contains("--pool-threads 4 --chunk-seconds 30"));
        assert!(unit.ends_with("WantedBy=default.target\n"));
    }

    #[test]
    fn receipt_json_matches_python_shape() {
        let files = vec![
            ("/home/x/model".to_string(), "aa".to_string()),
            ("/home/x/lib".to_string(), "bb".to_string()),
        ];
        assert_eq!(
            receipt_json(&files),
            "{\n  \"owner\": \"redku-redux-v1\",\n  \"files\": {\n    \"/home/x/model\": \"aa\",\n    \"/home/x/lib\": \"bb\"\n  }\n}\n"
        );
    }

    #[test]
    fn abi_probe_rejects_non_library() {
        let root = TempDir::new("abifake");
        let file = root.path.join("libparakeet.so");
        fs::write(&file, b"library").unwrap();
        let error = dlopen_probe(&file).unwrap_err().to_string();
        assert!(!error.is_empty());
    }

    #[test]
    fn abi_probe_enforces_the_version_gate_on_a_real_library() {
        // Compile a tiny shared library exporting the two symbols; skip
        // quietly when no C compiler is available in this environment.
        let root = TempDir::new("abireal");
        let source = root.path.join("probe.c");
        let library = root.path.join("libprobe.so");
        fs::write(
            &source,
            "int parakeet_capi_abi_version(void) { return 10; }\n\
             void parakeet_capi_set_concurrency(int n) { (void)n; }\n",
        )
        .unwrap();
        let compiled = Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(&library)
            .arg(&source)
            .status();
        let Ok(status) = compiled else { return };
        if !status.success() {
            return;
        }
        dlopen_probe(&library).unwrap();

        fs::write(
            &source,
            "int parakeet_capi_abi_version(void) { return 9; }\n\
             void parakeet_capi_set_concurrency(int n) { (void)n; }\n",
        )
        .unwrap();
        let status = Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(&library)
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        let error = dlopen_probe(&library).unwrap_err().to_string();
        assert_eq!(
            error,
            "Native runtime does not provide the required adapter ABI"
        );
    }

    // -- CLI parsing, mirroring observed setup.py behaviour --

    fn parse(tokens: &[&str]) -> Parsed {
        let owned: Vec<String> = tokens.iter().map(|token| token.to_string()).collect();
        parse_args(&owned, "setup.py")
    }

    #[test]
    fn cli_help_and_errors_match_argparse() {
        assert!(matches!(parse(&["--help"]), Parsed::Help));
        assert!(matches!(parse(&["-h"]), Parsed::Help));
        assert!(matches!(parse(&["install", "--help"]), Parsed::Help));
        assert!(matches!(parse(&["--bogus", "--help"]), Parsed::Help));
        assert!(matches!(
            parse(&["--", "install"]),
            Parsed::Run(Action::Install)
        ));

        let text = match parse(&[]) {
            Parsed::Error(text) => text,
            _ => panic!("expected required-argument error"),
        };
        assert_eq!(
            text,
            "usage: setup.py [-h] {install,check-remove,remove}\nsetup.py: error: the following arguments are required: action\n"
        );

        // --bogus alone: argparse reports the missing action, not the option.
        assert!(matches!(parse(&["--bogus"]), Parsed::Error(_)));
        let text = match parse(&["bogus"]) {
            Parsed::Error(text) => text,
            _ => panic!("expected invalid-choice error"),
        };
        assert!(text.contains(
            "argument action: invalid choice: 'bogus' (choose from 'install', 'check-remove', 'remove')"
        ));

        // Invalid choice wins over a later --help and over extra arguments.
        assert!(matches!(parse(&["bogus", "--help"]), Parsed::Error(_)));
        assert!(matches!(parse(&["bogus", "extra"]), Parsed::Error(_)));
        assert!(matches!(parse(&["--bogus", "bogus"]), Parsed::Error(_)));
        assert!(matches!(parse(&["--", "--help"]), Parsed::Error(_)));

        let text = match parse(&["install", "extra1", "extra2"]) {
            Parsed::Error(text) => text,
            _ => panic!("expected unrecognized-arguments error"),
        };
        assert!(
            text.contains("unrecognized arguments: extra1 extra2"),
            "{text}"
        );

        let text = match parse(&["install", "--bogus"]) {
            Parsed::Error(text) => text,
            _ => panic!("expected unrecognized-arguments error"),
        };
        assert!(text.contains("unrecognized arguments: --bogus"), "{text}");

        assert!(matches!(
            parse(&["check-remove"]),
            Parsed::Run(Action::CheckRemove)
        ));
        assert!(matches!(parse(&["remove"]), Parsed::Run(Action::Remove)));
    }

    #[test]
    fn cli_help_text_shape() {
        assert_eq!(
            help_text("setup.py"),
            "usage: setup.py [-h] {install,check-remove,remove}\n\nTransactional user installation for the Hub's Redux adapter option.\n\npositional arguments:\n  {install,check-remove,remove}\n\noptions:\n  -h, --help            show this help message and exit\n"
        );
    }
}
