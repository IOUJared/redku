//! The command runner seam, mirroring Go's `Runner` interface and its two
//! implementations. The detection slice exercises [`Runner::run`] (with
//! wired stdio), [`Runner::look_path`], and the [`Io::Capture`] stdio wiring
//! behind `App::query`; the session slice adds the [`Command::replace`] path;
//! the process-helper slice (`app`, `inhibit`, `transient`) adds `Env`,
//! `Detached`, `AppendPath`, `SignalGroup` and `Alive`.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// How a command's stdout and stderr are wired, mirroring the three ways Go
/// builds a `Command`: `run` wires the app's streams, `query` captures stdout
/// for the caller, and `probe` discards both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Io {
    Inherit,
    Capture,
    Discard,
}

/// How a command's stdin is wired, mirroring the three `Command.Stdin`
/// shapes Go builds: the app's stdin passed through (`run`/`query`/`probe`
/// and the users verb's `usersQuery`), a nil reader (the users verb's
/// `usersRun` with no input, which Go connects to the null device), or an
/// explicit byte pipe (the password fed to `chpasswd`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stdin {
    #[default]
    Inherit,
    Null,
    Pipe(Vec<u8>),
}

/// One command to run: the program, its arguments, its stdio wiring, and
/// whether it replaces this process. Mirrors Go's `Command` (`Name`, `Args`,
/// `Replace`, `Env`, `Detached`, `AppendPath`, plus the `Stdout`/`Stderr` the
/// `run`/`query`/`probe` helpers set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub args: Vec<String>,
    /// Extra `KEY=VALUE` entries appended to the environment, mirroring Go's
    /// `Command.Env`.
    pub env: Vec<String>,
    /// Runs the command in a new session detached from this process, with
    /// stdout/stderr sent to `append_path` (or dropped), mirroring Go's
    /// `Command.Detached`.
    pub detached: bool,
    /// The log file a detached command appends stdout/stderr to; empty means
    /// discard both, mirroring Go's `Command.AppendPath`.
    pub append_path: String,
    pub io: Io,
    /// How the child's stdin is fed, mirroring Go's `Command.Stdin`.
    pub stdin: Stdin,
    pub replace: bool,
}

impl Command {
    pub fn new(name: &str, args: &[&str]) -> Command {
        Command {
            name: name.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            env: Vec::new(),
            detached: false,
            append_path: String::new(),
            io: Io::Inherit,
            stdin: Stdin::Inherit,
            replace: false,
        }
    }

    /// Sets the stdio wiring; [`Command::new`] starts as [`Io::Inherit`].
    pub fn with_io(mut self, io: Io) -> Command {
        self.io = io;
        self
    }

    /// Sets how the child's stdin is fed; [`Command::new`] starts as
    /// [`Stdin::Inherit`].
    pub fn with_stdin(mut self, stdin: Stdin) -> Command {
        self.stdin = stdin;
        self
    }

    /// Marks the command to replace this process, mirroring Go's
    /// `Command.Replace`; [`Command::new`] starts non-replacing.
    pub fn with_replace(mut self) -> Command {
        self.replace = true;
        self
    }

    /// Appends `KEY=VALUE` environment entries, mirroring Go's `Command.Env`.
    pub fn with_env(mut self, env: Vec<String>) -> Command {
        self.env = env;
        self
    }

    /// Runs the command detached in a new session, appending stdout/stderr to
    /// `append_path` (empty discards both), mirroring Go's
    /// `Command.Detached` + `Command.AppendPath`.
    pub fn with_detached(mut self, append_path: String) -> Command {
        self.detached = true;
        self.append_path = append_path;
        self
    }
}

/// A command's outcome. The detection slice reads only [`Result::code`]; the
/// `output` and `pid` fields mirror Go's `Result` for the slices (`pkg
/// version`, `svc`, `app`) that capture them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Result {
    pub code: i32,
    pub output: String,
    pub pid: i32,
}

/// Why [`Runner::signal_group`] failed. `Esrch` mirrors `syscall.ESRCH`: the
/// process group is already gone, which the transient stop path treats as a
/// non-error. Anything else is a real failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalError {
    Esrch,
    Other(String),
}

/// Runs commands and answers "is this program on `$PATH`?", mirroring Go's
/// `Runner` interface.
pub trait Runner {
    fn run(&mut self, command: &Command) -> Result;
    fn look_path(&self, name: &str) -> bool;
    /// Sends `signal` to the process group `-pid`, mirroring Go's
    /// `SignalGroup` (`syscall.Kill(-pid, signal)`).
    fn signal_group(&mut self, pid: i32, signal: i32) -> std::result::Result<(), SignalError>;
    /// Whether `pid` names a live process, mirroring Go's `Alive`
    /// (`syscall.Kill(pid, 0) == nil`).
    fn alive(&self, pid: i32) -> bool;
}

/// The production runner: `std::process::Command`, honoring the stdio wiring
/// in [`Command::io`]. Mirrors Go's `ExecRunner` for the non-detached,
/// non-replacing path: `Inherit` streams to the process's own stdio, `Capture`
/// collects stdout and stderr into one buffer exactly as Go's `query`, and
/// `Discard` drops both.
#[derive(Debug, Default)]
pub struct ExecRunner;

impl Runner for ExecRunner {
    fn run(&mut self, command: &Command) -> Result {
        if command.replace {
            // Go's `ExecRunner.Run` resolves the name with `LookPath` and then
            // `syscall.Exec`s it, replacing the process image (the stdio wiring
            // is irrelevant: the replacement inherits this process's). Rust's
            // `CommandExt::exec` is the `execvp` equivalent: it resolves the
            // name down `$PATH` (or runs a `/`-containing path directly),
            // replaces the process on success, and returns an error otherwise.
            use std::os::unix::process::CommandExt as _;
            let mut cmd = std::process::Command::new(&command.name);
            cmd.args(&command.args);
            for entry in &command.env {
                if let Some((key, value)) = entry.split_once('=') {
                    cmd.env(key, value);
                }
            }
            // Go returns `Result{Code: ExitFailure}` on any replace failure
            // (the specific error never surfaces); `exec` replaces this
            // process on success and returns an error only on failure, so
            // reaching here always means failure.
            let _ = cmd.exec();
            return Result {
                code: crate::exit::EXIT_FAILURE,
                ..Result::default()
            };
        }
        if command.detached {
            return run_detached(command);
        }
        let mut cmd = std::process::Command::new(&command.name);
        cmd.args(&command.args);
        for entry in &command.env {
            if let Some((key, value)) = entry.split_once('=') {
                cmd.env(key, value);
            }
        }
        match &command.stdin {
            Stdin::Inherit => {}
            Stdin::Null => {
                cmd.stdin(Stdio::null());
            }
            Stdin::Pipe(bytes) => {
                cmd.stdin(Stdio::piped());
                match command.io {
                    Io::Capture => {
                        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
                    }
                    Io::Discard => {
                        cmd.stdout(Stdio::null()).stderr(Stdio::null());
                    }
                    Io::Inherit => {}
                }
                return run_with_piped_stdin(cmd, bytes, command.io == Io::Capture);
            }
        }
        match command.io {
            // Go's `query` runs `cmd.Output()`, which captures stdout and
            // stderr into one buffer. Consumers (xbps-query, timedatectl) write
            // no stderr on success, so stdout-then-stderr concatenation is
            // equivalent and still folds a non-zero exit into `Result::code`.
            Io::Capture => match cmd
                .stdin(Stdio::inherit())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
            {
                Ok(output) => {
                    let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
                    combined.push_str(&String::from_utf8_lossy(&output.stderr));
                    Result {
                        // Go's `ExitCode()` reports -1 for a signal-killed
                        // process; `command_exit` folds that to failure either
                        // way, but keep the raw value as Go does.
                        code: output.status.code().unwrap_or(-1),
                        output: combined,
                        ..Result::default()
                    }
                }
                Err(_) => Result {
                    code: crate::exit::EXIT_FAILURE,
                    ..Result::default()
                },
            },
            Io::Discard => {
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
                match cmd.status() {
                    Ok(status) => Result {
                        code: status.code().unwrap_or(-1),
                        ..Result::default()
                    },
                    Err(_) => Result {
                        code: crate::exit::EXIT_FAILURE,
                        ..Result::default()
                    },
                }
            }
            Io::Inherit => match cmd.status() {
                Ok(status) => Result {
                    code: status.code().unwrap_or(-1),
                    ..Result::default()
                },
                Err(_) => Result {
                    code: crate::exit::EXIT_FAILURE,
                    ..Result::default()
                },
            },
        }
    }

    fn look_path(&self, name: &str) -> bool {
        find_executable(name).is_some()
    }

    fn signal_group(&mut self, pid: i32, signal: i32) -> std::result::Result<(), SignalError> {
        // SAFETY: kill(2) is async-signal-safe and takes plain integers.
        if unsafe { libc::kill(-pid, signal) } == 0 {
            Ok(())
        } else {
            let errno = std::io::Error::last_os_error().raw_os_error();
            if errno == Some(libc::ESRCH) {
                Err(SignalError::Esrch)
            } else {
                Err(SignalError::Other(
                    std::io::Error::last_os_error().to_string(),
                ))
            }
        }
    }

    fn alive(&self, pid: i32) -> bool {
        // SAFETY: kill(2) with sig 0 only probes, never signals.
        unsafe { libc::kill(pid, 0) == 0 }
    }
}

/// Runs a spawned command whose stdin is fed `bytes`, mirroring Go's
/// `Command{Stdin: reader}`: the bytes are written from a writer thread so a
/// child filling its stdout pipe cannot deadlock against a blocked write.
/// Exit-code folding matches the `Io` paths in [`Runner::run`].
fn run_with_piped_stdin(mut cmd: std::process::Command, bytes: &[u8], capture: bool) -> Result {
    use std::io::Write as _;
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Result {
                code: crate::exit::EXIT_FAILURE,
                ..Result::default()
            };
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    if capture {
        match child.wait_with_output() {
            Ok(output) => {
                let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
                combined.push_str(&String::from_utf8_lossy(&output.stderr));
                Result {
                    code: output.status.code().unwrap_or(-1),
                    output: combined,
                    ..Result::default()
                }
            }
            Err(_) => Result {
                code: crate::exit::EXIT_FAILURE,
                ..Result::default()
            },
        }
    } else {
        match child.wait() {
            Ok(status) => Result {
                code: status.code().unwrap_or(-1),
                ..Result::default()
            },
            Err(_) => Result {
                code: crate::exit::EXIT_FAILURE,
                ..Result::default()
            },
        }
    }
}

/// Runs a detached command, mirroring Go's `ExecRunner.Run` detached branch:
/// a new session (`Setsid`), stdin from `/dev/null`, and stdout/stderr either
/// appended to `append_path` or dropped. On success the child's PID is
/// returned without waiting; any setup failure folds to `EXIT_FAILURE`.
fn run_detached(command: &Command) -> Result {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = std::process::Command::new(&command.name);
    cmd.args(&command.args);
    for entry in &command.env {
        if let Some((key, value)) = entry.split_once('=') {
            cmd.env(key, value);
        }
    }
    // SAFETY: the child calls setsid(2) before exec so it leaves this
    // process's session and terminal; on failure we skip the spawn.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.stdin(Stdio::null());
    if !command.append_path.is_empty() {
        use std::os::unix::fs::OpenOptionsExt as _;
        let path = Path::new(&command.append_path);
        if let Some(parent) = path.parent() {
            // Go's detached branch creates the log's parent with `MkdirAll(..,
            // 0o700)`; pin the mode so a runtime log dir never stays world-
            // readable under a permissive umask.
            use std::os::unix::fs::DirBuilderExt as _;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            if builder.create(parent).is_err() {
                return Result {
                    code: crate::exit::EXIT_FAILURE,
                    ..Result::default()
                };
            }
        }
        let log = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => file,
            Err(_) => {
                return Result {
                    code: crate::exit::EXIT_FAILURE,
                    ..Result::default()
                };
            }
        };
        let stderr = match log.try_clone() {
            Ok(clone) => clone,
            Err(_) => {
                return Result {
                    code: crate::exit::EXIT_FAILURE,
                    ..Result::default()
                };
            }
        };
        cmd.stdout(Stdio::from(log));
        cmd.stderr(Stdio::from(stderr));
    } else {
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
    }
    match cmd.spawn() {
        Ok(child) => Result {
            pid: child.id() as i32,
            ..Result::default()
        },
        Err(_) => Result {
            code: crate::exit::EXIT_FAILURE,
            ..Result::default()
        },
    }
}

/// Go's `exec.LookPath` for a Linux box: a name with a path separator is
/// checked as a literal path; a bare name is searched down `$PATH`. A hit must
/// be a regular, executable file.
fn find_executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return is_executable(path).then(|| path.to_path_buf());
    }
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_executable_rejects_missing_and_directories() {
        assert_eq!(find_executable("/definitely/not/a/program-xyzzy"), None);
        // A directory on PATH (here, the cwd) is never an executable hit.
        assert_eq!(find_executable("."), None);
        assert_eq!(find_executable(""), None);
    }
}
