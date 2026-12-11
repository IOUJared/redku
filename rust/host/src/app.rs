//! The `redku-host` app: configuration, the production defaults, and the
//! small helpers every verb shares. Mirrors `ryoku/cli/internal/host/host.go`
//! (`Config`, `App`, `New`, `Default`, `getenv`, `run`, `query`, `probe`,
//! `failf`, `commandExit`). The remaining `Config` paths (service dirs,
//! package tables, …) land with the slices that read them.

use std::fmt::Write as _;
use std::io::Write as _;

use crate::exit::EXIT_FAILURE;
use crate::runner::{Command, Io, Result, Runner};

/// An environment reader; "" when unset, mirroring `os.Getenv`. Aliased
/// because the boxed closure type reads poorly inline.
pub type Getenv = Box<dyn Fn(&str) -> String>;

/// Production injection points, resolved to concrete values by [`App::new`].
/// The `None`/empty variants select the real process and filesystem, exactly
/// as Go's `New` fills nils from `os` defaults.
pub struct Config {
    pub runner: Option<Box<dyn Runner>>,
    pub stdout: Option<Box<dyn std::io::Write>>,
    pub stderr: Option<Box<dyn std::io::Write>>,
    pub getenv: Option<Getenv>,
    /// `/run/systemd/system`: a directory here means systemd, else runit.
    pub systemd_runtime_dir: String,
    /// `/etc/snapper/configs/root`: the snapper config a snapshot needs.
    pub snapper_root_config: String,
    /// `/proc/cmdline`: the kernel command line a snapshot-look boot names.
    pub proc_cmdline: String,
    /// `/usr/share/zoneinfo`: the zoneinfo database directory the `time`
    /// verb reads and links against.
    pub zoneinfo_dir: String,
    /// `/etc/localtime`: the system timezone symlink `time zone` reads and
    /// `time set-zone` replaces.
    pub localtime_path: String,
    /// `/etc/rc.conf`: the runit console keymap file `keymap set` rewrites.
    pub rc_conf_path: String,
    /// `/etc/X11/xorg.conf.d/00-keyboard.conf`: the login screen keymap file
    /// `keymap set` writes on runit.
    pub x11_keymap_path: String,
    /// `/usr/lib/redku/runit`: the directory `session start` execs
    /// `session-start` from on runit.
    pub init_lib_dir: String,
    /// `/etc/pam.d`: the PAM stack directory `auth fingerprint` edits.
    pub pam_dir: String,
    /// `/usr/lib/pam.d`: the vendor PAM stack directory `auth fingerprint`
    /// seeds `/etc` from.
    pub vendor_pam_dir: String,
    /// The fingerprint PAM module paths checked for presence; empty means the
    /// production default pair.
    pub pam_module_paths: Vec<String>,
    /// `/usr/share/redku/packages/void.tsv`: the default package table;
    /// `capabilities` reports the fedora table instead on a dnf host.
    pub package_table: String,
    /// `/etc/passwd`: the account database `capabilities` reads.
    pub passwd_path: String,
    /// `/etc/group`: the group database `capabilities` reads.
    pub group_path: String,
    /// `/home`: the home root `capabilities` inspects for storage.
    pub home_root: String,
    /// The caller's effective UID, used to decide whether a helper needs
    /// privilege escalation. `uid_set` mirrors Go's `UIDSet` so a test can pin
    /// UID 0 (root) without tripping the `geteuid` default.
    pub uid_set: bool,
    pub uid: u32,
}

impl Config {
    /// The zero config; every injection point falls back to its production
    /// default in [`App::new`], matching Go's `New(Config{})`.
    pub fn empty() -> Config {
        Config {
            runner: None,
            stdout: None,
            stderr: None,
            getenv: None,
            systemd_runtime_dir: String::new(),
            snapper_root_config: String::new(),
            proc_cmdline: String::new(),
            zoneinfo_dir: String::new(),
            localtime_path: String::new(),
            rc_conf_path: String::new(),
            x11_keymap_path: String::new(),
            init_lib_dir: String::new(),
            pam_dir: String::new(),
            vendor_pam_dir: String::new(),
            pam_module_paths: Vec::new(),
            package_table: String::new(),
            passwd_path: String::new(),
            group_path: String::new(),
            home_root: String::new(),
            uid_set: false,
            uid: 0,
        }
    }
}

/// The resolved host seam, mirroring Go's `App`.
pub struct App {
    runner: Box<dyn Runner>,
    stdout: Box<dyn std::io::Write>,
    stderr: Box<dyn std::io::Write>,
    getenv: Getenv,
    systemd_runtime_dir: String,
    snapper_root_config: String,
    proc_cmdline: String,
    zoneinfo_dir: String,
    localtime_path: String,
    rc_conf_path: String,
    x11_keymap_path: String,
    init_lib_dir: String,
    pam_dir: String,
    vendor_pam_dir: String,
    pam_module_paths: Vec<String>,
    package_table: String,
    passwd_path: String,
    group_path: String,
    home_root: String,
    uid: u32,
}

impl App {
    /// Resolves `cfg` against the production defaults and returns the app.
    pub fn new(cfg: Config) -> App {
        App {
            runner: cfg
                .runner
                .unwrap_or_else(|| Box::new(crate::runner::ExecRunner)),
            stdout: cfg.stdout.unwrap_or_else(|| Box::new(std::io::stdout())),
            stderr: cfg.stderr.unwrap_or_else(|| Box::new(std::io::stderr())),
            getenv: cfg.getenv.unwrap_or_else(|| Box::new(env_var)),
            systemd_runtime_dir: defaulted(cfg.systemd_runtime_dir, "/run/systemd/system"),
            snapper_root_config: defaulted(cfg.snapper_root_config, "/etc/snapper/configs/root"),
            proc_cmdline: defaulted(cfg.proc_cmdline, "/proc/cmdline"),
            zoneinfo_dir: defaulted(cfg.zoneinfo_dir, "/usr/share/zoneinfo"),
            localtime_path: defaulted(cfg.localtime_path, "/etc/localtime"),
            rc_conf_path: defaulted(cfg.rc_conf_path, "/etc/rc.conf"),
            x11_keymap_path: defaulted(
                cfg.x11_keymap_path,
                "/etc/X11/xorg.conf.d/00-keyboard.conf",
            ),
            init_lib_dir: defaulted(cfg.init_lib_dir, "/usr/lib/redku/runit"),
            pam_dir: defaulted(cfg.pam_dir, "/etc/pam.d"),
            vendor_pam_dir: defaulted(cfg.vendor_pam_dir, "/usr/lib/pam.d"),
            pam_module_paths: defaulted_vec(
                cfg.pam_module_paths,
                &[
                    "/usr/lib/security/pam_fprintd_grosshack.so",
                    "/usr/lib64/security/pam_fprintd_grosshack.so",
                ],
            ),
            package_table: defaulted(cfg.package_table, "/usr/share/redku/packages/void.tsv"),
            passwd_path: defaulted(cfg.passwd_path, "/etc/passwd"),
            group_path: defaulted(cfg.group_path, "/etc/group"),
            home_root: defaulted(cfg.home_root, "/home"),
            // Go's `New`: an unset UID of zero means "the real euid", so a test
            // pins root with `UIDSet = true, UID = 0`.
            uid: if cfg.uid_set || cfg.uid != 0 {
                cfg.uid
            } else {
                geteuid()
            },
        }
    }

    /// The production seam backed by the current process and filesystem.
    pub fn default_app() -> App {
        App::new(Config::empty())
    }

    /// Reads an environment variable; "" when unset, mirroring `os.Getenv`.
    pub fn getenv(&self, key: &str) -> String {
        (self.getenv)(key)
    }

    /// Reads the systemd runtime dir path.
    pub fn systemd_runtime_dir(&self) -> &str {
        &self.systemd_runtime_dir
    }

    /// Reads the snapper root config path.
    pub fn snapper_root_config(&self) -> &str {
        &self.snapper_root_config
    }

    /// Reads the proc cmdline path.
    pub fn proc_cmdline(&self) -> &str {
        &self.proc_cmdline
    }

    /// Reads the zoneinfo dir path.
    pub fn zoneinfo_dir(&self) -> &str {
        &self.zoneinfo_dir
    }

    /// Reads the localtime symlink path.
    pub fn localtime_path(&self) -> &str {
        &self.localtime_path
    }

    /// Reads the rc.conf path.
    pub fn rc_conf_path(&self) -> &str {
        &self.rc_conf_path
    }

    /// Reads the X11 keymap path.
    pub fn x11_keymap_path(&self) -> &str {
        &self.x11_keymap_path
    }

    /// Reads the runit init lib directory.
    pub fn init_lib_dir(&self) -> &str {
        &self.init_lib_dir
    }

    /// Reads the PAM stack directory.
    pub fn pam_dir(&self) -> &str {
        &self.pam_dir
    }

    /// Reads the vendor PAM stack directory.
    pub fn vendor_pam_dir(&self) -> &str {
        &self.vendor_pam_dir
    }

    /// Reads the fingerprint PAM module paths.
    pub fn pam_module_paths(&self) -> &[String] {
        &self.pam_module_paths
    }

    /// Reads the package table path.
    pub fn package_table(&self) -> &str {
        &self.package_table
    }

    /// Reads the account (passwd) database path.
    pub fn passwd_path(&self) -> &str {
        &self.passwd_path
    }

    /// Reads the group database path.
    pub fn group_path(&self) -> &str {
        &self.group_path
    }

    /// Reads the home root.
    pub fn home_root(&self) -> &str {
        &self.home_root
    }

    /// The caller's effective UID, mirroring Go's `a.cfg.UID`.
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// Runs a command wired to the app's stdout and stderr, returning its
    /// exit code. Mirrors Go's `run`.
    pub fn run(&mut self, name: &str, args: &[&str]) -> Result {
        self.runner.run(&Command::new(name, args))
    }

    /// Runs a command that replaces this process, returning its outcome only
    /// on failure. Mirrors the Go call sites that set `Command.Replace = true`.
    pub fn run_replace(&mut self, name: &str, args: &[&str]) -> Result {
        self.runner.run(&Command::new(name, args).with_replace())
    }

    /// Looks a program up on `$PATH`. Mirrors `Runner.LookPath`.
    pub fn look_path(&self, name: &str) -> bool {
        self.runner.look_path(name)
    }

    /// Runs a command with stdout captured into `Result::output` and stderr
    /// discarded, mirroring Go's `query`.
    pub fn query(&mut self, name: &str, args: &[&str]) -> Result {
        self.runner
            .run(&Command::new(name, args).with_io(Io::Capture))
    }

    /// Runs a command with stdout and stderr discarded, mirroring Go's
    /// `probe`.
    pub fn probe(&mut self, name: &str, args: &[&str]) -> Result {
        self.runner
            .run(&Command::new(name, args).with_io(Io::Discard))
    }

    /// Writes a line to stdout. Mirrors `fmt.Fprintln(a.cfg.Stdout, …)`.
    pub fn write_stdout_line(&mut self, line: &str) {
        let _ = self.stdout.write_all(line.as_bytes());
        let _ = self.stdout.write_all(b"\n");
    }

    /// Writes a line to stderr. Mirrors `fmt.Fprintln(a.cfg.Stderr, …)`.
    pub fn write_stderr_line(&mut self, line: &str) {
        let _ = self.stderr.write_all(line.as_bytes());
        let _ = self.stderr.write_all(b"\n");
    }

    /// Writes raw text to stdout. Mirrors `fmt.Fprint(a.cfg.Stdout, …)`.
    pub fn write_stdout(&mut self, text: &str) {
        let _ = self.stdout.write_all(text.as_bytes());
    }

    /// Writes raw text to stderr. Mirrors `fmt.Fprint(a.cfg.Stderr, …)`.
    pub fn write_stderr(&mut self, text: &str) {
        let _ = self.stderr.write_all(text.as_bytes());
    }

    /// Prints `redku-host: <message>` to stderr and returns exit 1, mirroring
    /// Go's `failf` (`%s`/`%d`/`%v` fill the format, as `fmt.Fprintf`).
    pub fn failf(&mut self, format: &str, args: &[&dyn std::fmt::Display]) -> i32 {
        let message = redku_i18n::tf(format, args);
        self.write_stderr_line(&format!("redku-host: {message}"));
        EXIT_FAILURE
    }
}

#[cfg(test)]
impl App {
    /// Re-points the systemd runtime dir, mirroring a Go test setting
    /// `app.cfg.SystemdRuntimeDir` directly.
    pub(crate) fn set_systemd_runtime_dir(&mut self, path: String) {
        self.systemd_runtime_dir = path;
    }

    /// Re-points the snapper root config, mirroring a Go test setting
    /// `app.cfg.SnapperRootConfig` directly.
    pub(crate) fn set_snapper_root_config(&mut self, path: String) {
        self.snapper_root_config = path;
    }

    /// Re-points the proc cmdline, mirroring a Go test setting
    /// `app.cfg.ProcCmdline` directly.
    pub(crate) fn set_proc_cmdline(&mut self, path: String) {
        self.proc_cmdline = path;
    }

    /// Re-points the zoneinfo dir, mirroring a Go test setting
    /// `app.cfg.ZoneinfoDir` directly.
    pub(crate) fn set_zoneinfo_dir(&mut self, path: String) {
        self.zoneinfo_dir = path;
    }

    /// Re-points the localtime symlink, mirroring a Go test setting
    /// `app.cfg.LocaltimePath` directly.
    pub(crate) fn set_localtime_path(&mut self, path: String) {
        self.localtime_path = path;
    }

    /// Re-points the rc.conf path, mirroring a Go test setting
    /// `app.cfg.RCConfPath` directly.
    pub(crate) fn set_rc_conf_path(&mut self, path: String) {
        self.rc_conf_path = path;
    }

    /// Re-points the X11 keymap path, mirroring a Go test setting
    /// `app.cfg.X11KeymapPath` directly.
    pub(crate) fn set_x11_keymap_path(&mut self, path: String) {
        self.x11_keymap_path = path;
    }

    /// Re-points the runit init lib directory, mirroring a Go test setting
    /// `app.cfg.InitLibDir` directly.
    pub(crate) fn set_init_lib_dir(&mut self, path: String) {
        self.init_lib_dir = path;
    }

    /// Re-points the PAM stack directory, mirroring a Go test setting
    /// `app.cfg.PAMDir` directly.
    pub(crate) fn set_pam_dir(&mut self, path: String) {
        self.pam_dir = path;
    }

    /// Re-points the vendor PAM stack directory, mirroring a Go test setting
    /// `app.cfg.VendorPAMDir` directly.
    pub(crate) fn set_vendor_pam_dir(&mut self, path: String) {
        self.vendor_pam_dir = path;
    }

    /// Re-points the fingerprint PAM module paths, mirroring a Go test setting
    /// `app.cfg.PAMModulePaths` directly.
    pub(crate) fn set_pam_module_paths(&mut self, paths: Vec<String>) {
        self.pam_module_paths = paths;
    }

    /// Re-points the passwd database, mirroring a Go test setting
    /// `app.cfg.PasswdPath` directly.
    pub(crate) fn set_passwd_path(&mut self, path: String) {
        self.passwd_path = path;
    }

    /// Re-points the group database, mirroring a Go test setting
    /// `app.cfg.GroupPath` directly.
    pub(crate) fn set_group_path(&mut self, path: String) {
        self.group_path = path;
    }

    /// Pins the caller's UID, mirroring a Go test setting
    /// `app.cfg.UID, app.cfg.UIDSet` together.
    pub(crate) fn set_uid(&mut self, uid: u32) {
        self.uid = uid;
    }
}

/// Reads `key` from the process environment; "" when unset or not Unicode.
fn env_var(key: &str) -> String {
    std::env::var(key).unwrap_or_default()
}

/// The caller's effective UID, mirroring `os.Geteuid`. `geteuid(2)` never
/// fails on Linux, so this has no error path.
fn geteuid() -> u32 {
    // SAFETY: geteuid(2) is async-signal-safe and infallible.
    unsafe { libc::geteuid() }
}

/// `value` when non-empty, else `fallback`, mirroring Go's `if x == ""` fill.
fn defaulted(value: String, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value
    }
}

/// `values` when non-empty, else `fallback`, mirroring Go's
/// `if len(x) == 0` fill for the PAM module path slice.
fn defaulted_vec(values: Vec<String>, fallback: &[&str]) -> Vec<String> {
    if values.is_empty() {
        fallback.iter().map(|s| (*s).to_string()).collect()
    } else {
        values
    }
}

/// Maps a command result to the process exit code: 0 stays 0, anything else
/// is failure. Mirrors Go's `commandExit`.
pub fn command_exit(result: &Result) -> i32 {
    if result.code == 0 {
        0
    } else {
        EXIT_FAILURE
    }
}

/// Go's `%q` for the string domain this seam sees: a double-quoted literal
/// with `\"`, `\\` and the common control escapes, printable characters
/// otherwise verbatim. Rust's `{:?}` differs on non-ASCII and exotic control
/// bytes; those never appear in an init or package-manager override.
pub fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_exit_preserves_zero_and_folds_nonzero() {
        assert_eq!(
            command_exit(&Result {
                code: 0,
                ..Result::default()
            }),
            0
        );
        assert_eq!(
            command_exit(&Result {
                code: 7,
                ..Result::default()
            }),
            1
        );
        assert_eq!(
            command_exit(&Result {
                code: -1,
                ..Result::default()
            }),
            1
        );
    }

    #[test]
    fn go_quote_matches_go_for_ascii() {
        assert_eq!(go_quote("upstart"), "\"upstart\"");
        assert_eq!(go_quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(go_quote("a\nb"), "\"a\\nb\"");
    }
}
