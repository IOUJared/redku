//! The command runner seam, mirroring Go's `Runner` interface and its two
//! implementations. The detection slice exercises [`Runner::run`] (with
//! wired stdio), [`Runner::look_path`], and the [`Io::Capture`] stdio wiring
//! behind `App::query`; the session slice adds the [`Command::replace`] path.
//! `SignalGroup`, `Alive`, `Detached`, `Env` and `AppendPath` land with the
//! service, transient and process-helper slices that need them.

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

/// One command to run: the program, its arguments, its stdio wiring, and
/// whether it replaces this process. Mirrors Go's `Command` (`Name`, `Args`,
/// `Replace`, plus the `Stdout`/`Stderr` the `run`/`query`/`probe` helpers
/// set); `Env`, `Detached` and `AppendPath` land with the process-helper and
/// transient slices that need them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub args: Vec<String>,
    pub io: Io,
    pub replace: bool,
}

impl Command {
    pub fn new(name: &str, args: &[&str]) -> Command {
        Command {
            name: name.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            io: Io::Inherit,
            replace: false,
        }
    }

    /// Sets the stdio wiring; [`Command::new`] starts as [`Io::Inherit`].
    pub fn with_io(mut self, io: Io) -> Command {
        self.io = io;
        self
    }

    /// Marks the command to replace this process, mirroring Go's
    /// `Command.Replace`; [`Command::new`] starts non-replacing.
    pub fn with_replace(mut self) -> Command {
        self.replace = true;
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

/// Runs commands and answers "is this program on `$PATH`?", mirroring Go's
/// `Runner` interface.
pub trait Runner {
    fn run(&mut self, command: &Command) -> Result;
    fn look_path(&self, name: &str) -> bool;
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
        let mut cmd = std::process::Command::new(&command.name);
        cmd.args(&command.args);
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
