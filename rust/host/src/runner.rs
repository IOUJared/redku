//! The command runner seam, mirroring Go's `Runner` interface and its two
//! implementations. The detection slice exercises only [`Runner::run`] (with
//! wired stdio) and [`Runner::look_path`]; `SignalGroup`, `Alive`, `Detached`
//! and `Replace` land with the service, transient and process-helper slices
//! that need them.

use std::path::{Path, PathBuf};

/// One command to run: the program and its arguments. Stdio wiring lives in
/// the runner, exactly as Go's `Command` carries it and the caller sets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub args: Vec<String>,
}

impl Command {
    pub fn new(name: &str, args: &[&str]) -> Command {
        Command {
            name: name.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
        }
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

/// The production runner: `std::process::Command`, inheriting stdio. Mirrors
/// Go's `ExecRunner` for the non-detached, non-replacing path this slice uses.
#[derive(Debug, Default)]
pub struct ExecRunner;

impl Runner for ExecRunner {
    fn run(&mut self, command: &Command) -> Result {
        match std::process::Command::new(&command.name)
            .args(&command.args)
            .status()
        {
            Ok(status) => Result {
                // Go's `ExitCode()` reports -1 for a signal-killed process;
                // `command_exit` folds that to failure either way, but keep
                // the raw value so later slices can read it as Go does.
                code: status.code().unwrap_or(-1),
                ..Result::default()
            },
            // Spawn failure: Go returns `ExitFailure` (1).
            Err(_) => Result {
                code: crate::exit::EXIT_FAILURE,
                ..Result::default()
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
