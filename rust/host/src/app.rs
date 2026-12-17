//! The `redku-host` app: configuration, the production defaults, and the
//! small helpers every verb shares, plus the `app` verb. Mirrors
//! `ryoku/cli/internal/host/host.go` (`Config`, `App`, `New`, `Default`,
//! `getenv`, `run`, `query`, `probe`, `failf`, `commandExit`) and
//! `app.go` (`App`, `parseApp`, `sanitizeAppLabel`, `appScopeLabel`,
//! `appScopeSuffix`, `systemdAppArgs`, the crash-environment scrub/restore,
//! `runRunitApp`). The remaining `Config` paths (service dirs, package
//! tables, …) land with the slices that read them.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_FAILURE, EXIT_USAGE};
use crate::runner::{Command, Io, Result, Runner, SignalError};

/// The exit code the `app` verb returns when the requested program is not on
/// `$PATH`, mirroring Go's `appCommandNotFound`.
pub const APP_COMMAND_NOT_FOUND: i32 = 127;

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
    /// `/var/log/pacman.log`: the pacman log `pkg installed-at` reads.
    pub pacman_log: String,
    /// `/etc/sv`: runit system service definitions `svc` links from.
    pub system_service_dir: String,
    /// `/etc/runit/runsvdir/default`: the boot symlink dir for runit services.
    pub system_boot_dir: String,
    /// `/var/service`: the live runit service dir.
    pub system_live_dir: String,
    /// `/usr/share/redku/services.tsv`: the service activation manifest
    /// `svc reconcile` reads.
    pub service_manifest: String,
    /// `/usr/lib/systemd/system`: where system unit files live.
    pub systemd_system_dir: String,
    /// `/usr/lib/systemd/user`: where user unit files live.
    pub systemd_user_dir: String,
    /// `/var/lib/redku/service-manifest`: system-scope activation markers.
    pub service_state_dir: String,
    /// `/etc/passwd`: the account database `capabilities` reads.
    pub passwd_path: String,
    /// `/etc/group`: the group database `capabilities` reads.
    pub group_path: String,
    /// `/home`: the home root `capabilities` inspects for storage.
    pub home_root: String,
    /// The XDG runtime dir `transient` writes its pid/scope markers under;
    /// empty means the `XDG_RUNTIME_DIR` or `/tmp/redku-<uid>` fallback.
    pub runtime_dir: String,
    /// The runit per-user service dir `transient` writes supervised services
    /// under; empty means `REDKU_USER_SERVICE_DIR` or `~/.config/service`.
    pub user_service_dir: String,
    /// The per-user service-environment dir `svc env` writes key files under;
    /// empty means `TURNSTILE_ENV_DIR` or `~/.config/service-env`.
    pub turnstile_env_dir: String,
    /// The caller's effective UID, used to decide whether a helper needs
    /// privilege escalation. `uid_set` mirrors Go's `UIDSet` so a test can pin
    /// UID 0 (root) without tripping the `geteuid` default.
    pub uid_set: bool,
    pub uid: u32,
    /// Asks a prewarmed Nautilus GApplication service to open its window.
    /// None uses the session-bus implementation; tests inject a stub so a
    /// unit test never pops a window on the developer's desktop.
    pub role_activate: Option<Box<dyn Fn() -> bool>>,
    /// Claims the parked Nautilus warm window (moves/focuses it) before a
    /// files-role launch; tests inject a stub.
    pub role_claim_parked: Option<Box<dyn Fn() -> bool>>,
    pub phone_modules_load_path: String,
    pub phone_modprobe_path: String,
    pub phone_state_path: String,
    pub phone_copr_dir: String,
    pub kernel_modules_dir: String,
    /// The password source for the `users` verb; `None` means process stdin,
    /// mirroring Go's `Config.Stdin` defaulting to `os.Stdin`.
    pub stdin: Option<Box<dyn std::io::Read>>,
    /// `/etc/skel`: the skeleton directory `users add` copies into a new
    /// Btrfs home subvolume.
    pub skeleton_dir: String,
    /// Today's date (`YYYY-MM-DD`) for `users delete --keep-files` archive
    /// names; empty computes it from the system clock, mirroring Go's
    /// `Config.Now` defaulting to `time.Now` (only the date is ever read).
    pub today: String,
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
            role_activate: None,
            role_claim_parked: None,
            phone_modules_load_path: String::new(),
            phone_modprobe_path: String::new(),
            phone_state_path: String::new(),
            phone_copr_dir: String::new(),
            kernel_modules_dir: String::new(),
            stdin: None,
            skeleton_dir: String::new(),
            today: String::new(),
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
    pacman_log: String,
    system_service_dir: String,
    system_boot_dir: String,
    system_live_dir: String,
    service_manifest: String,
    systemd_system_dir: String,
    systemd_user_dir: String,
    service_state_dir: String,
    /// The `pkg --overlay` table layered under the edition table for this
    /// invocation; empty means none. Mirrors Go's `App.overlay`.
    overlay: String,
    passwd_path: String,
    group_path: String,
    home_root: String,
    runtime_dir: String,
    user_service_dir: String,
    turnstile_env_dir: String,
    uid: u32,
    role_activate: Box<dyn Fn() -> bool>,
    role_claim_parked: Box<dyn Fn() -> bool>,
    phone_modules_load_path: String,
    phone_modprobe_path: String,
    phone_state_path: String,
    phone_copr_dir: String,
    kernel_modules_dir: String,
    stdin: Box<dyn std::io::Read>,
    skeleton_dir: String,
    today: String,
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
            pacman_log: defaulted(cfg.pacman_log, "/var/log/pacman.log"),
            system_service_dir: defaulted(cfg.system_service_dir, "/etc/sv"),
            system_boot_dir: defaulted(cfg.system_boot_dir, "/etc/runit/runsvdir/default"),
            system_live_dir: defaulted(cfg.system_live_dir, "/var/service"),
            service_manifest: defaulted(cfg.service_manifest, "/usr/share/redku/services.tsv"),
            systemd_system_dir: defaulted(cfg.systemd_system_dir, "/usr/lib/systemd/system"),
            systemd_user_dir: defaulted(cfg.systemd_user_dir, "/usr/lib/systemd/user"),
            service_state_dir: defaulted(cfg.service_state_dir, "/var/lib/redku/service-manifest"),
            overlay: String::new(),
            passwd_path: defaulted(cfg.passwd_path, "/etc/passwd"),
            group_path: defaulted(cfg.group_path, "/etc/group"),
            home_root: defaulted(cfg.home_root, "/home"),
            // `runtime_dir`/`user_service_dir` stay empty when unset so the
            // lazy `runtime_dir()`/`user_service_dir()` accessors apply their
            // env and filesystem fallbacks, exactly as Go's methods do.
            runtime_dir: cfg.runtime_dir,
            user_service_dir: cfg.user_service_dir,
            turnstile_env_dir: cfg.turnstile_env_dir,
            // Go's `New`: an unset UID of zero means "the real euid", so a test
            // pins root with `UIDSet = true, UID = 0`.
            uid: if cfg.uid_set || cfg.uid != 0 {
                cfg.uid
            } else {
                geteuid()
            },
            role_activate: cfg
                .role_activate
                .unwrap_or_else(|| Box::new(crate::role::activate_nautilus_service)),
            role_claim_parked: cfg
                .role_claim_parked
                .unwrap_or_else(|| Box::new(crate::prewarm::claim_parked_nautilus)),
            phone_modules_load_path: defaulted(
                cfg.phone_modules_load_path,
                "/etc/modules-load.d/phone-v4l2loopback.conf",
            ),
            phone_modprobe_path: defaulted(
                cfg.phone_modprobe_path,
                "/etc/modprobe.d/phone-v4l2loopback.conf",
            ),
            phone_state_path: defaulted(cfg.phone_state_path, "/var/lib/redku/phone-packages"),
            phone_copr_dir: defaulted(cfg.phone_copr_dir, "/etc/yum.repos.d"),
            kernel_modules_dir: defaulted(cfg.kernel_modules_dir, "/usr/lib/modules"),
            stdin: cfg.stdin.unwrap_or_else(|| Box::new(std::io::stdin())),
            skeleton_dir: defaulted(cfg.skeleton_dir, "/etc/skel"),
            today: if cfg.today.is_empty() {
                today_string()
            } else {
                cfg.today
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

    /// Asks the prewarmed file-manager service to open a window.
    pub fn role_activate(&self) -> bool {
        (self.role_activate)()
    }

    #[cfg(test)]
    pub fn set_role_activate(&mut self, activate: impl Fn() -> bool + 'static) {
        self.role_activate = Box::new(activate);
    }

    /// Moves and focuses the parked file-manager warm window, if any.
    pub fn role_claim_parked(&self) -> bool {
        (self.role_claim_parked)()
    }

    #[cfg(test)]
    pub fn set_role_claim_parked(&mut self, claim: impl Fn() -> bool + 'static) {
        self.role_claim_parked = Box::new(claim);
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

    pub fn pacman_log(&self) -> &str {
        &self.pacman_log
    }

    pub fn system_service_dir(&self) -> &str {
        &self.system_service_dir
    }

    pub fn system_boot_dir(&self) -> &str {
        &self.system_boot_dir
    }

    pub fn system_live_dir(&self) -> &str {
        &self.system_live_dir
    }

    pub fn service_manifest(&self) -> &str {
        &self.service_manifest
    }

    pub fn systemd_system_dir(&self) -> &str {
        &self.systemd_system_dir
    }

    pub fn systemd_user_dir(&self) -> &str {
        &self.systemd_user_dir
    }

    pub fn service_state_dir(&self) -> &str {
        &self.service_state_dir
    }

    pub(crate) fn overlay(&self) -> &str {
        &self.overlay
    }

    pub(crate) fn set_overlay(&mut self, overlay: String) {
        self.overlay = overlay;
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

    /// Reads the phone modules-load path.
    pub fn phone_modules_load_path(&self) -> &str {
        &self.phone_modules_load_path
    }

    /// Reads the phone modprobe path.
    pub fn phone_modprobe_path(&self) -> &str {
        &self.phone_modprobe_path
    }

    /// Reads the phone state path.
    pub fn phone_state_path(&self) -> &str {
        &self.phone_state_path
    }

    /// Reads the phone COPR directory.
    pub fn phone_copr_dir(&self) -> &str {
        &self.phone_copr_dir
    }

    /// Reads the kernel modules directory.
    pub fn kernel_modules_dir(&self) -> &str {
        &self.kernel_modules_dir
    }

    /// Reads the skeleton directory `users add` populates new homes from.
    pub fn skeleton_dir(&self) -> &str {
        &self.skeleton_dir
    }

    /// Today's date as `YYYY-MM-DD`, mirroring Go's
    /// `a.cfg.Now().Format("2006-01-02")`.
    pub fn today(&self) -> &str {
        &self.today
    }

    /// The app's stdin reader, mirroring Go's `a.cfg.Stdin`: the `users` verb
    /// reads passwords from it one line at a time.
    pub fn stdin(&mut self) -> &mut dyn std::io::Read {
        &mut *self.stdin
    }

    /// The `$HOME` directory, mirroring Go's `home`: the configured getenv's
    /// `HOME`, else the process `$HOME`. Go falls back to `os.UserHomeDir`,
    /// which on Linux also reads `$HOME`, so an unset `$HOME` yields "" here.
    pub fn home(&self) -> String {
        let home = self.getenv("HOME");
        if !home.is_empty() {
            return home;
        }
        std::env::var("HOME").unwrap_or_default()
    }

    /// The runit per-user service directory, mirroring Go's `userServiceDir`:
    /// the configured path, else `REDKU_USER_SERVICE_DIR`, else
    /// `~/.config/service`.
    pub fn user_service_dir(&self) -> String {
        if !self.user_service_dir.is_empty() {
            return self.user_service_dir.clone();
        }
        let dir = self.getenv("REDKU_USER_SERVICE_DIR");
        if !dir.is_empty() {
            return dir;
        }
        std::path::Path::new(&self.home())
            .join(".config")
            .join("service")
            .to_string_lossy()
            .into_owned()
    }

    /// The per-user service-environment directory, mirroring Go's `envDir`:
    /// the configured path, else `TURNSTILE_ENV_DIR`, else
    /// `~/.config/service-env`.
    pub fn env_dir(&self) -> String {
        if !self.turnstile_env_dir.is_empty() {
            return self.turnstile_env_dir.clone();
        }
        let dir = self.getenv("TURNSTILE_ENV_DIR");
        if !dir.is_empty() {
            return dir;
        }
        std::path::Path::new(&self.home())
            .join(".config")
            .join("service-env")
            .to_string_lossy()
            .into_owned()
    }

    /// The XDG runtime directory, mirroring Go's `runtimeDir`: the configured
    /// path, else `XDG_RUNTIME_DIR`, else `/tmp/redku-<uid>` (the real uid,
    /// `os.Getuid`).
    pub fn runtime_dir(&self) -> String {
        if !self.runtime_dir.is_empty() {
            return self.runtime_dir.clone();
        }
        let dir = self.getenv("XDG_RUNTIME_DIR");
        if !dir.is_empty() {
            return dir;
        }
        format!("/tmp/redku-{}", getuid())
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

    /// Runs `systemd-run` wired to the app's streams, optionally replacing
    /// this process. Mirrors Go's `runSystemd(replace bool, args ...string)`.
    pub fn run_systemd(&mut self, replace: bool, args: &[&str]) -> Result {
        if replace {
            self.run_replace("systemd-run", args)
        } else {
            self.run("systemd-run", args)
        }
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

    /// Runs a command with extra `KEY=VALUE` environment entries, wired to the
    /// app's streams, mirroring the Go call sites that set `Command.Env` with
    /// inherit stdio.
    pub fn run_with_env(&mut self, name: &str, args: &[&str], env: &[String]) -> Result {
        self.runner
            .run(&Command::new(name, args).with_env(env.to_vec()))
    }

    /// Runs a command detached in a new session, appending stdout/stderr to
    /// `append_path` (empty discards both), mirroring the Go call sites that
    /// set `Command.Detached` + `Command.AppendPath`.
    pub fn run_detached(
        &mut self,
        name: &str,
        args: &[&str],
        env: &[String],
        append_path: &str,
    ) -> Result {
        self.runner.run(
            &Command::new(name, args)
                .with_env(env.to_vec())
                .with_detached(append_path.to_string()),
        )
    }

    /// Runs a command with stdout and stderr discarded and the given stdin
    /// wiring, mirroring Go's `Command{Stdout: io.Discard, Stderr: io.Discard,
    /// Stdin: ...}` as the users verb's `usersRun` builds it.
    pub fn run_discarding(
        &mut self,
        name: &str,
        args: &[&str],
        stdin: crate::runner::Stdin,
    ) -> Result {
        self.runner.run(
            &Command::new(name, args)
                .with_io(Io::Discard)
                .with_stdin(stdin),
        )
    }

    /// Sends `signal` to the process group `-pid`, mirroring
    /// `Runner.SignalGroup`.
    pub fn signal_group(&mut self, pid: i32, signal: i32) -> std::result::Result<(), SignalError> {
        self.runner.signal_group(pid, signal)
    }

    /// Whether `pid` names a live process, mirroring `Runner.Alive`.
    pub fn alive(&self, pid: i32) -> bool {
        self.runner.alive(pid)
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

    /// Re-points the pacman log `pkg installed-at` reads, mirroring a Go
    /// test setting `app.cfg.PacmanLog` directly.
    pub(crate) fn set_pacman_log(&mut self, path: String) {
        self.pacman_log = path;
    }

    pub(crate) fn set_system_service_dir(&mut self, path: String) {
        self.system_service_dir = path;
    }

    pub(crate) fn set_system_boot_dir(&mut self, path: String) {
        self.system_boot_dir = path;
    }

    pub(crate) fn set_system_live_dir(&mut self, path: String) {
        self.system_live_dir = path;
    }

    pub(crate) fn set_service_manifest(&mut self, path: String) {
        self.service_manifest = path;
    }

    pub(crate) fn set_systemd_system_dir(&mut self, path: String) {
        self.systemd_system_dir = path;
    }

    pub(crate) fn set_systemd_user_dir(&mut self, path: String) {
        self.systemd_user_dir = path;
    }

    pub(crate) fn set_service_state_dir(&mut self, path: String) {
        self.service_state_dir = path;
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

    /// Re-points the runtime dir, mirroring a Go test setting
    /// `app.cfg.RuntimeDir` directly.
    pub(crate) fn set_runtime_dir(&mut self, path: String) {
        self.runtime_dir = path;
    }

    /// Re-points the per-user service dir, mirroring a Go test setting
    /// `app.cfg.UserServiceDir` directly.
    pub(crate) fn set_user_service_dir(&mut self, path: String) {
        self.user_service_dir = path;
    }

    /// Re-points the phone modules-load path.
    pub(crate) fn set_phone_modules_load_path(&mut self, path: String) {
        self.phone_modules_load_path = path;
    }

    /// Re-points the phone modprobe path.
    pub(crate) fn set_phone_modprobe_path(&mut self, path: String) {
        self.phone_modprobe_path = path;
    }

    /// Re-points the phone state path.
    pub(crate) fn set_phone_state_path(&mut self, path: String) {
        self.phone_state_path = path;
    }

    /// Re-points the phone COPR directory.
    pub(crate) fn set_phone_copr_dir(&mut self, path: String) {
        self.phone_copr_dir = path;
    }

    /// Re-points the kernel modules directory.
    pub(crate) fn set_kernel_modules_dir(&mut self, path: String) {
        self.kernel_modules_dir = path;
    }

    /// Re-points the home root, mirroring a Go test setting
    /// `app.cfg.HomeRoot` directly.
    pub(crate) fn set_home_root(&mut self, path: String) {
        self.home_root = path;
    }

    /// Re-points the skeleton directory.
    pub(crate) fn set_skeleton_dir(&mut self, path: String) {
        self.skeleton_dir = path;
    }

    /// Pins today's date, mirroring a Go test pinning `app.cfg.Now`.
    pub(crate) fn set_today(&mut self, date: String) {
        self.today = date;
    }

    /// Replaces the stdin reader, mirroring a Go test setting
    /// `app.cfg.Stdin` directly.
    pub(crate) fn set_stdin(&mut self, reader: Box<dyn std::io::Read>) {
        self.stdin = reader;
    }
}

/// The parsed `app` verb options, mirroring Go's `appOptions`.
struct AppOptions {
    cwd: String,
    label: String,
    command: Vec<String>,
}

/// The environment entries the `app` verb scrubs before launching a program:
/// the `__QUICKSHELL_CRASH_*` handles are inherited by the app launcher but
/// must never leak into the launched desktop program, mirroring Go's
/// `quickshellCrashEnvironment`.
pub(crate) const QUICKSHELL_CRASH_ENVIRONMENT: [&str; 5] = [
    "__QUICKSHELL_CRASH_INFO_FD",
    "__QUICKSHELL_CRASH_DUMP_PID",
    "__QUICKSHELL_CRASH_DUMP_FD",
    "__QUICKSHELL_CRASH_LOG_FD",
    "__QUICKSHELL_CRASH_SIGNAL",
];

/// The `app` verb: launch a program as a systemd scope (systemd) or a
/// detached child in the requested directory (runit). `args[0]` is the verb
/// itself, so options start at `args[1]`, mirroring Go's `Execute` calling
/// `App` with `args[1:]`.
pub fn app_verb(app: &mut App, args: &[String]) -> i32 {
    let Some(opts) = parse_app(&args[1..]) else {
        return EXIT_USAGE;
    };
    if !app.look_path(&opts.command[0]) {
        app.write_stderr(&format!(
            "redku-host: {}: command not found\n",
            opts.command[0]
        ));
        return APP_COMMAND_NOT_FOUND;
    }
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let saved = scrub_app_environment();
    if init == InitSystem::Systemd {
        let suffix = match app_scope_suffix() {
            Ok(suffix) => suffix,
            Err(err) => {
                restore_app_environment(saved);
                return app.failf("create application scope name: %v", &[&err]);
            }
        };
        let argv = systemd_app_args(&opts, &suffix);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let result = app.run_systemd(true, &argv);
        restore_app_environment(saved);
        command_exit(&result)
    } else {
        let code = run_runit_app(app, &opts);
        restore_app_environment(saved);
        code
    }
}

/// Parses the `app` verb options from `args[1..]`, mirroring Go's `parseApp`.
fn parse_app(args: &[String]) -> Option<AppOptions> {
    let mut cwd = String::new();
    let mut label = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                let command = args[i + 1..].to_vec();
                return if command.is_empty() {
                    None
                } else {
                    Some(AppOptions {
                        cwd,
                        label,
                        command,
                    })
                };
            }
            "--cwd" => {
                if i + 1 >= args.len() || args[i + 1].is_empty() {
                    return None;
                }
                cwd = args[i + 1].clone();
                i += 2;
            }
            "--label" => {
                if i + 1 >= args.len() || args[i + 1].is_empty() {
                    return None;
                }
                label = args[i + 1].clone();
                i += 2;
            }
            _ => return None,
        }
    }
    None
}

/// Lowercases a desktop-id label into a systemd-unit-safe token, mirroring
/// Go's `sanitizeAppLabel`: ASCII letters lowercased, digits kept, runs of any
/// other rune collapsed to one `-` (only once output has begun), trimmed of
/// `-`, capped at 80 bytes, empty mapped to `app`.
fn sanitize_app_label(label: &str) -> String {
    let mut out = String::new();
    let mut separator = false;
    for ch in label.chars() {
        let value: u8 = match ch {
            'A'..='Z' => ch as u8 + (b'a' - b'A'),
            'a'..='z' | '0'..='9' => ch as u8,
            _ => {
                if !out.is_empty() {
                    separator = true;
                }
                continue;
            }
        };
        if separator && out.len() < 80 {
            out.push('-');
        }
        if out.len() == 80 {
            break;
        }
        out.push(value as char);
        separator = false;
        if out.len() == 80 {
            break;
        }
    }
    let label = out.trim_matches('-').to_string();
    if label.is_empty() {
        "app".to_string()
    } else {
        label
    }
}

/// The scope label for an app launch: the explicit label, else the base name
/// of the command, sanitized, mirroring Go's `appScopeLabel`.
fn app_scope_label(opts: &AppOptions) -> String {
    let mut label = opts.label.clone();
    if label.is_empty() {
        label = Path::new(&opts.command[0])
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    sanitize_app_label(&label)
}

/// Six random bytes hex-encoded into the 12-character scope-name suffix,
/// mirroring Go's `appScopeSuffix`.
fn app_scope_suffix() -> std::result::Result<String, String> {
    let mut value = [0u8; 6];
    getrandom::fill(&mut value).map_err(|err| err.to_string())?;
    Ok(hex::encode(value))
}

/// The `systemd-run` argv for an app launch, mirroring Go's `systemdAppArgs`.
fn systemd_app_args(opts: &AppOptions, suffix: &str) -> Vec<String> {
    let unit = format!("app-redku-{}-{}.scope", app_scope_label(opts), suffix);
    let mut args = vec![
        "--user".to_string(),
        "--scope".to_string(),
        "--collect".to_string(),
        "--quiet".to_string(),
        "--slice=app.slice".to_string(),
        format!("--unit={unit}"),
    ];
    if !opts.cwd.is_empty() {
        args.push(format!("--working-directory={}", opts.cwd));
    }
    args.push("--".to_string());
    args.extend(opts.command.iter().cloned());
    args
}

/// Removes the `__QUICKSHELL_CRASH_*` environment entries, returning their
/// prior values for [`restore_app_environment`], mirroring Go's
/// `scrubAppEnvironment`.
pub(crate) fn scrub_app_environment() -> [Option<String>; 5] {
    let mut saved = [None, None, None, None, None];
    for (i, name) in QUICKSHELL_CRASH_ENVIRONMENT.iter().enumerate() {
        saved[i] = std::env::var(name).ok();
        std::env::remove_var(name);
    }
    saved
}

/// Restores the `__QUICKSHELL_CRASH_*` environment entries, mirroring Go's
/// `restoreAppEnvironment`.
pub(crate) fn restore_app_environment(saved: [Option<String>; 5]) {
    for (i, name) in QUICKSHELL_CRASH_ENVIRONMENT.iter().enumerate() {
        match &saved[i] {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        }
    }
}

/// Launches an app detached on runit, `chdir`-ing into the requested directory
/// first, mirroring Go's `runRunitApp`.
fn run_runit_app(app: &mut App, opts: &AppOptions) -> i32 {
    let mut previous_dir = String::new();
    if !opts.cwd.is_empty() {
        match std::env::current_dir() {
            Ok(dir) => previous_dir = dir.to_string_lossy().into_owned(),
            Err(err) => return app.failf("get current directory: %v", &[&err.to_string()]),
        }
        if let Err(err) = std::env::set_current_dir(&opts.cwd) {
            return app.failf("change directory to %s: %v", &[&opts.cwd, &err.to_string()]);
        }
    }
    let args: Vec<&str> = opts.command[1..].iter().map(String::as_str).collect();
    let result = app
        .runner
        .run(&Command::new(&opts.command[0], &args).with_detached(String::new()));
    if !previous_dir.is_empty() {
        let _ = std::env::set_current_dir(&previous_dir);
    }
    command_exit(&result)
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

/// The caller's real UID, mirroring `os.Getuid`. `getuid(2)` never fails on
/// Linux, so this has no error path.
fn getuid() -> u32 {
    // SAFETY: getuid(2) is async-signal-safe and infallible.
    unsafe { libc::getuid() }
}

/// Today's date as `YYYY-MM-DD` from the system clock, mirroring Go's
/// `time.Now().Format("2006-01-02")` (local time in Go; the users verb only
/// needs the calendar day for archive names). Civil-from-days conversion.
fn today_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}")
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
    use crate::exit::EXIT_OK;
    use crate::runner::{Command, Result};
    use crate::testutil::{temp_dir, test_app, FakeRunner};
    use std::cell::RefCell;
    use std::rc::Rc;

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

    #[test]
    fn systemd_app_args_matches_go() {
        let opts = AppOptions {
            cwd: "/home/ryoku/My Files".to_string(),
            label: "Org.Example / Strange_App.desktop".to_string(),
            command: vec![
                "demo-app".to_string(),
                "--open".to_string(),
                "two words".to_string(),
            ],
        };
        let got = systemd_app_args(&opts, "001122aabbcc");
        let want = vec![
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--slice=app.slice",
            "--unit=app-redku-org-example-strange-app-desktop-001122aabbcc.scope",
            "--working-directory=/home/ryoku/My Files",
            "--",
            "demo-app",
            "--open",
            "two words",
        ];
        assert_eq!(got, want);
    }

    #[test]
    fn systemd_app_execs_unique_scopes() {
        let _guard = crate::testutil::process_lock().lock().unwrap();
        let runner = FakeRunner::new();
        runner.path("demo-app", true);
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        for _ in 0..2 {
            assert_eq!(
                app_verb(
                    &mut app,
                    &[
                        "app".to_string(),
                        "--label".to_string(),
                        "Demo.desktop".to_string(),
                        "--".to_string(),
                        "demo-app".to_string(),
                    ]
                ),
                EXIT_OK
            );
        }
        let commands = runner.commands();
        assert_eq!(commands.len(), 2, "commands = {commands:?}");
        let mut units: Vec<String> = Vec::new();
        for (i, command) in commands.iter().enumerate() {
            assert_eq!(command.name, "systemd-run", "command {i}");
            assert!(command.replace, "command {i} must replace");
            assert!(!command.detached, "command {i} must not detach");
            for arg in &command.args {
                if arg.starts_with("--unit=") {
                    units.push(arg.clone());
                }
            }
            let unit = units.last().expect("command has a --unit arg");
            assert!(
                unit.starts_with("--unit=app-redku-demo-desktop-"),
                "unit {i} = {unit:?}"
            );
            assert!(unit.ends_with(".scope"), "unit {i} = {unit:?}");
        }
        assert_ne!(units[0], units[1], "scope units are not unique");
    }

    #[test]
    fn app_scrubs_only_quickshell_crash_environment() {
        let _guard = crate::testutil::process_lock().lock().unwrap();
        for name in QUICKSHELL_CRASH_ENVIRONMENT {
            std::env::set_var(name, "private-handle");
        }
        std::env::set_var("XDG_ACTIVATION_TOKEN", "activation-token");
        std::env::set_var("DESKTOP_STARTUP_ID", "startup-id");

        let checked = Rc::new(RefCell::new(false));
        let checked_c = checked.clone();
        let runner = FakeRunner::new();
        runner.path("demo-app", true);
        runner.set_answer(move |_command: &Command| {
            *checked_c.borrow_mut() = true;
            for name in QUICKSHELL_CRASH_ENVIRONMENT {
                assert!(
                    std::env::var(name).is_err(),
                    "{name} was passed to the application launcher"
                );
            }
            assert_eq!(
                std::env::var("XDG_ACTIVATION_TOKEN").unwrap(),
                "activation-token"
            );
            assert_eq!(std::env::var("DESKTOP_STARTUP_ID").unwrap(), "startup-id");
            Result::default()
        });
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            app_verb(
                &mut app,
                &["app".to_string(), "--".to_string(), "demo-app".to_string()]
            ),
            EXIT_OK
        );
        assert!(*checked.borrow(), "application launcher did not execute");
        for name in QUICKSHELL_CRASH_ENVIRONMENT {
            assert_eq!(
                std::env::var(name).unwrap(),
                "private-handle",
                "{name} was not restored"
            );
        }
        for name in QUICKSHELL_CRASH_ENVIRONMENT {
            std::env::remove_var(name);
        }
        std::env::remove_var("XDG_ACTIVATION_TOKEN");
        std::env::remove_var("DESKTOP_STARTUP_ID");
    }

    #[test]
    fn runit_app_starts_detached_in_working_directory() {
        let _guard = crate::testutil::process_lock().lock().unwrap();
        let cwd = temp_dir("app-cwd");
        let original = std::env::current_dir().unwrap();
        let observed = Rc::new(RefCell::new(String::new()));
        let observed_c = observed.clone();
        let runner = FakeRunner::new();
        runner.path("demo-app", true);
        runner.set_answer(move |_command: &Command| {
            *observed_c.borrow_mut() = std::env::current_dir()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            Result {
                pid: 42,
                ..Result::default()
            }
        });
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "runit")]);
        assert_eq!(
            app_verb(
                &mut app,
                &[
                    "app".to_string(),
                    "--cwd".to_string(),
                    cwd.to_string_lossy().into_owned(),
                    "--".to_string(),
                    "demo-app".to_string(),
                    "--flag".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(observed.borrow().as_str(), cwd.to_string_lossy());
        assert_eq!(std::env::current_dir().unwrap(), original);
        let commands = runner.commands();
        assert_eq!(commands.len(), 1, "commands = {commands:?}");
        let command = &commands[0];
        assert_eq!(command.name, "demo-app");
        assert_eq!(command.args, vec!["--flag".to_string()]);
        assert!(command.detached, "runit app must detach");
        assert!(!command.replace, "runit app must not replace");
    }

    #[test]
    fn app_command_not_found() {
        let runner = FakeRunner::new();
        let (mut app, stdout, stderr) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            app_verb(
                &mut app,
                &[
                    "app".to_string(),
                    "--".to_string(),
                    "missing-app".to_string()
                ]
            ),
            APP_COMMAND_NOT_FOUND
        );
        assert_eq!(
            stderr.text(),
            "redku-host: missing-app: command not found\n"
        );
        assert_eq!(stdout.text(), "");
        assert!(runner.commands().is_empty());
    }
}
