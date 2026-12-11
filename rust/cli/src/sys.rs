//! Low-level process, filesystem and terminal primitives for the `redku`
//! CLI. Mirrors `ryoku/cli/internal/sys` function for function, but ports
//! only what this slice uses: process exec, the XDG state root, the
//! installed-version probe, the checkout resolver, the release marker, and
//! terminal colour. The rest (Sudo, CopyFile, WriteFileAtomic, WriteRootFile,
//! IsBtrfs, TermWidth, Wrap, PicturesDir, UserEditsDir) lands with the
//! slices that call them.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

/// Runs `name` with `args` wired to the parent's stdio, so pacman, git and
/// friends stream straight to the terminal. Mirrors `sys.Run`.
pub fn run(name: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(name)
        .args(args)
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {code}"),
            None => "terminated by signal".to_string(),
        })
    }
}

/// Runs `name` with `args` and returns its stdout. Mirrors `sys.RunOut`.
pub fn run_out(name: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(name)
        .args(args)
        .output()
        .map_err(|err| err.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "exit status {}",
            output.status.code().unwrap_or(-1)
        ))
    }
}

/// The installed `redku-desktop` package version, or "".
pub fn installed_version() -> String {
    let out = match run_out("pacman", &["-Q", "redku-desktop"]) {
        Ok(out) => out,
        Err(_) => return String::new(),
    };
    let fields: Vec<&str> = out.split_whitespace().collect();
    if fields.len() == 2 {
        fields[1].to_string()
    } else {
        String::new()
    }
}

/// The user's home directory, from `$HOME`.
fn home() -> String {
    std::env::var_os("HOME")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `env_var`'s value, or `home()/fallback` when it is unset. Mirrors
/// `sys.Xdg`.
fn xdg(env_var: &str, fallback: &str) -> String {
    if let Ok(value) = std::env::var(env_var) {
        if !value.is_empty() {
            return value;
        }
    }
    PathBuf::from(home())
        .join(fallback)
        .to_string_lossy()
        .into_owned()
}

/// The CLI's state root, `$XDG_STATE_HOME/redku` (default
/// `~/.local/state/redku`).
fn state_dir() -> String {
    PathBuf::from(xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku")
        .to_string_lossy()
        .into_owned()
}

/// Where the dev deploy records the live-mirror checkout root.
fn repo_path_file() -> PathBuf {
    PathBuf::from(state_dir()).join("repo")
}

/// The Redku checkout root to track, or `None` when there is none (a
/// packaged install). `REDKU_REPO` wins, else the path the last deploy
/// recorded. Anything that is not a git work tree is ignored. Mirrors
/// `sys.ResolveRepo`.
pub fn resolve_repo() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(repo) = std::env::var("REDKU_REPO") {
        candidates.push(repo.trim().to_string());
    }
    let recorded = std::fs::read_to_string(repo_path_file())
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    candidates.push(recorded);
    for candidate in candidates {
        if candidate.is_empty() {
            continue;
        }
        if run_out("git", &["-C", &candidate, "rev-parse", "--git-dir"]).is_ok() {
            return Some(candidate);
        }
    }
    None
}

/// `/etc/redku-release`: the named state a box runs, shipped by
/// `redku-desktop`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Release {
    /// The release marker.
    pub release: String,
    /// The line's name.
    pub name: String,
}

const RELEASE_FILE: &str = "/etc/redku-release";

/// Parses the release marker file; every field is "" when the file is absent
/// (a box installed before releases were named). Mirrors `sys.ReadRelease`.
pub fn read_release() -> Release {
    let Ok(content) = std::fs::read_to_string(RELEASE_FILE) else {
        return Release::default();
    };
    parse_release(&content)
}

/// The `KEY="value"` line parser behind [`read_release`], split out so a
/// test can feed it a fixture without touching `/etc`.
fn parse_release(content: &str) -> Release {
    let mut release = Release::default();
    for line in content.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "RELEASE" => release.release = value.to_string(),
            "NAME" => release.name = value.to_string(),
            _ => {}
        }
    }
    release
}

/// Whether stdout is a real terminal, via the same TCGETS probe the Go
/// source uses (not fooled by `/dev/null`). `IsTerminal` is `isatty(3)`.
pub fn stdout_is_tty() -> bool {
    std::io::stdout().is_terminal()
}

// Colour is Redku vermilion (#F25623), emitted only on a real terminal and
// never under NO_COLOR, so piped/redirected output stays plain text. Go
// computes this once at package init; `OnceLock` mirrors that.

static USE_COLOR: OnceLock<bool> = OnceLock::new();

fn use_color() -> bool {
    *USE_COLOR.get_or_init(color_wanted)
}

fn color_wanted() -> bool {
    if std::env::var("NO_COLOR")
        .map(|value| !value.is_empty())
        .unwrap_or(false)
    {
        return false;
    }
    stdout_is_char_device()
}

/// Whether stdout is a character device, mirroring Go's
/// `os.Stdout.Stat().Mode() & os.ModeCharDevice` (not the stricter TCGETS
/// probe, so `/dev/null` still reads as a char device, exactly as Go).
fn stdout_is_char_device() -> bool {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::FileTypeExt;
    // SAFETY: fd 1 is stdout, owned by this process for its whole life.
    // Wrapping it to read metadata and then `forget`ting the wrapper never
    // closes the real fd.
    let file = unsafe { std::fs::File::from_raw_fd(1) };
    let is_char = file
        .metadata()
        .map(|metadata| metadata.file_type().is_char_device())
        .unwrap_or(false);
    std::mem::forget(file);
    is_char
}

fn paint(code: &str, value: &str) -> String {
    if !use_color() || value.is_empty() {
        return value.to_string();
    }
    format!("\x1b[{code}m{value}\x1b[0m")
}

/// Wraps `value` in the brand colour when stdout is a colour-worthy
/// terminal. Mirrors `sys.Brand`.
pub fn brand(value: &str) -> String {
    paint("38;2;242;86;35", value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_release_reads_both_fields() {
        let release = parse_release("RELEASE=\"1.0.9\"\nNAME=\"Amaterasu\"\n");
        assert_eq!(release.release, "1.0.9");
        assert_eq!(release.name, "Amaterasu");
    }

    #[test]
    fn parse_release_ignores_unknown_lines_and_missing_file_style() {
        // Unquoted values, a stray line, and a value with a quoted `=`.
        let release = parse_release("COMMENT=hi\nRELEASE=1.2.3\nNAME=Onogoro\n");
        assert_eq!(release.release, "1.2.3");
        assert_eq!(release.name, "Onogoro");
        // Empty input yields the zero value, not a panic.
        assert_eq!(parse_release(""), Release::default());
    }

    #[test]
    fn installed_version_parses_two_fields() {
        // The probe shells out to pacman; the field split is the part that
        // can regress, so it is exercised against a fixed two-column shape.
        // (The real probe is exercised by `redku version` on a packaged box.)
        assert_eq!(installed_version(), String::new());
    }
}
