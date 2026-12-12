//! The `redku-host` CLI: the init-system and package-manager abstraction
//! Redku's runtime components script against. This is the second Track 2
//! slice: the dispatcher plus the ported verbs (`init`, `pkgmgr`, `snapshots`,
//! `repo`, `power`, `network`, `initramfs`, `time`, `keymap`, `auth`,
//! `session`, `capabilities`), mirroring
//! `ryoku/cli/internal/host` (`command.go`, `host.go`, `detect.go`,
//! `snapshots.go`, `repo.go`, `power.go`, `network.go`, `initramfs.go`,
//! `system.go`, `auth.go`, `session.go`, `capabilities.go`, `users.go`)
//! verb for verb.
//!
//! Verbs the Go binary wires but this slice does not port yet die with a
//! clear "not yet ported" message; the shipped Go `redku-host` still provides
//! them until each lands its parity gate and the packaging cutover flips.

pub mod advice;
pub mod app;
pub mod auth;
pub mod capabilities;
pub mod detect;
pub mod dnf;
pub mod environment;
pub mod exit;
pub mod initramfs;
pub mod installedat;
pub mod network;
pub mod overlay;
pub mod package;
pub mod package_status;
pub mod phone;
pub mod power;
pub mod repo;
pub mod runner;
pub mod service;
pub mod service_manifest;
pub mod session;
pub mod snapshots;
pub mod system;
pub mod table;
#[cfg(test)]
mod testutil;
pub mod transient;
pub mod users;
pub mod xbps_enablers;

use crate::app::App;
use crate::exit::{EXIT_OK, EXIT_USAGE};

/// The `redku-host` help text, byte-for-byte the Go `Usage` string. English
/// only, so the i18n wrapper is the identity and the text is a literal.
pub const USAGE: &str = r#"Usage: redku-host <verb> [arguments]
       redku-host --help

Host detection:
  init
  pkgmgr
  snapshots [create <description>]
  capabilities
  repo channel
  repo set-channel <stable|testing|TAG>
  repo sync

Services:
  svc reconcile <--system|--user> [--check]
  svc [--user|--system] <start|stop|restart|try-restart|reload|is-active|is-enabled|enable|disable|kill> [--now] <name>...
  svc [--user|--system] reset-failed <name>...
  svc [--user|--system] failed
  svc env [--all | NAME | NAME=VALUE ...]

Process helpers:
  app [--cwd DIR] [--label DESKTOP_ID] -- ARGV...
  inhibit <systemd-inhibit arguments...>
  transient start <name> [--scope] [--slice S] [--prop KEY=VALUE]... [--env KEY=VALUE]... -- <command> [args...]
  transient stop <name>
  transient is-active <name>
  session start [extra-portal-unit...]
  session ensure --system
  session ensure --user
  session check
  session fix-wrappers [--backup-dir DIR]

Authentication:
  auth fingerprint status
  auth fingerprint set <sudo|sddm|polkit-1> <on|off>

Network:
  network kill <status|on|off>
  network wifi-backend get
  network wifi-backend set <iwd|wpa_supplicant>
Phone:
  phone status
  phone enable|disable
  phone plan-enable|plan-disable

Users:
  users list
  users caps
  users add <name> --full-name <s> --role <admin|standard> [--perm id]... [--limit bytes]
  users delete <name> <--keep-files|--erase-files>
  users set-role <name> <admin|standard>
  users set-perms <name> <id,id,...>
  users set-password <name>
  users set-limit <name> <bytes|0>

Packages (names use the Arch/Redku catalogue):
  pkg [--overlay TABLE] <verb> ...   TABLE (or REDKU_HOST_PKG_OVERLAY) maps names
                                     Redku's edition table does not list
  pkg installed <name>...
  pkg installed-at <name>
  pkg available [--aur] <name>...
  pkg status <name>...               name<TAB>installed|available|unavailable<TAB>repo|aur<TAB>reason
  pkg install [--upgrade] [--aur] [--overwrite GLOB]... <name>...
  pkg install-file <path>...
  pkg remove <name>...
  pkg explicit <name>...
  pkg version <name>
  pkg owner <path>
  pkg count [--foreign]
  pkg local <name>...
  pkg why <name>
  pkg advice <name>...

System settings:
  power <poweroff|reboot|suspend|hibernate>
  power <capabilities|profile|idle|charge-limit|aspm> [arguments...]
  time zone
  time zones
  time set-zone <Area/City>
  keymap <set|apply> <layout> [variant] [options]
  initramfs rebuild

Exit codes: 0 success/true, 1 failure, 2 usage, 3 false, 4 absent, 5 not provided, 127 command not found.
"#;

/// Runs `redku-host` against `args` (argv[1..]) and returns the process exit
/// code.
pub fn run(args: &[String]) -> i32 {
    let mut app = App::default_app();
    dispatch(&mut app, args)
}

/// Mirrors Go's `(*App).Execute`: no args prints usage to stderr (exit 2);
/// `--help`/`-h`/`help` prints usage to stdout (exit 0); a known verb
/// dispatches; an unknown verb prints usage to stderr (exit 2).
fn dispatch(app: &mut App, args: &[String]) -> i32 {
    let Some(verb) = args.first() else {
        app.write_stderr(USAGE);
        return EXIT_USAGE;
    };
    match verb.as_str() {
        "--help" | "-h" | "help" => {
            app.write_stdout(USAGE);
            EXIT_OK
        }
        "init" => detect::init_verb(app, args),
        "pkgmgr" => detect::pkgmgr_verb(app, args),
        "snapshots" => snapshots::snapshot_verb(app, args),
        "repo" => repo::repo_verb(app, args),
        "power" => power::power_verb(app, args),
        "network" => network::network_verb(app, args),
        "initramfs" => initramfs::initramfs_verb(app, args),
        "time" => system::time_verb(app, args),
        "keymap" => system::keymap_verb(app, args),
        "auth" => auth::auth_verb(app, args),
        "session" => session::session_verb(app, args),
        "capabilities" => capabilities::capabilities_verb(app, args),
        "app" => app::app_verb(app, args),
        "inhibit" => environment::inhibit_verb(app, args),
        "transient" => transient::transient_verb(app, args),
        "pkg" => package::package_verb(app, args),
        "svc" => service::svc_verb(app, args),
        // Verbs the Go binary wires but this slice does not port yet.
        "users" => app.failf(
            &format!("the {verb} command is not yet ported to the Rust host"),
            &[],
        ),
        "phone" => phone::phone_verb(app, args),
        _ => {
            app.write_stderr(USAGE);
            EXIT_USAGE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::EXIT_ABSENT;
    use crate::testutil::{test_app, FakeRunner};

    #[test]
    fn usage_matches_go_shape() {
        assert!(
            USAGE.starts_with("Usage: redku-host <verb> [arguments]\n       redku-host --help\n"),
            "{USAGE:?}"
        );
        assert!(
            USAGE.ends_with(
                "Exit codes: 0 success/true, 1 failure, 2 usage, 3 false, 4 absent, 5 not provided, 127 command not found.\n"
            ),
            "{USAGE:?}"
        );
        assert!(
            USAGE.contains("name<TAB>installed|available|unavailable<TAB>repo|aur<TAB>reason"),
            "the pkg status line keeps the literal <TAB> markers"
        );
    }

    #[test]
    fn no_args_prints_usage_to_stderr_and_exits_2() {
        let (mut app, stdout, stderr) = test_app(FakeRunner::new(), &[]);
        assert_eq!(dispatch(&mut app, &[]), EXIT_USAGE);
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), USAGE);
    }

    #[test]
    fn help_verbs_print_to_stdout_and_exit_0() {
        for verb in ["--help", "-h", "help"] {
            let (mut app, stdout, stderr) = test_app(FakeRunner::new(), &[]);
            assert_eq!(dispatch(&mut app, &[verb.to_string()]), EXIT_OK, "{verb}");
            assert_eq!(stdout.text(), USAGE, "{verb}");
            assert_eq!(stderr.text(), "", "{verb}");
        }
    }

    #[test]
    fn unknown_verb_prints_usage_to_stderr_and_exits_2() {
        let (mut app, stdout, stderr) = test_app(FakeRunner::new(), &[]);
        assert_eq!(dispatch(&mut app, &["bogus".to_string()]), EXIT_USAGE);
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), USAGE);
    }

    #[test]
    fn unported_verbs_exit_1_with_a_clear_message() {
        let verb = "users";
        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[]);
        assert_eq!(dispatch(&mut app, &[verb.to_string()]), 1, "{verb}");
        assert_eq!(
            stderr.text(),
            format!("redku-host: the {verb} command is not yet ported to the Rust host\n"),
            "{verb}"
        );
    }

    #[test]
    fn repo_channel_dispatches_to_absent() {
        let (mut app, _, _) = test_app(FakeRunner::new(), &[]);
        assert_eq!(
            dispatch(&mut app, &["repo".to_string(), "channel".to_string()]),
            EXIT_ABSENT
        );
    }
}
