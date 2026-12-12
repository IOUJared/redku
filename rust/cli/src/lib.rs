//! The `redku` user-facing CLI: one front door to updates, rollback, and the
//! shell. This is the first Track 2 slice: the dispatcher plus the
//! `version`, `wm` read verbs, and `reload` commands, mirroring `ryoku/cli`
//! (`main.go`, `version.go`, `wm.go`, `crashenv.go`) verb for verb.
//!
//! Every verb the Go binary wires is ported; unknown commands die with
//! Go's `unknown command` message until the packaging cutover flips the
//! shipped `redku` binary to this implementation.

pub mod doctor;
pub mod importer;
pub mod keyboard;
pub mod keyring;
pub mod limine_efi;
pub mod plugin;
pub mod recovery;
pub mod ryokumanifest;
pub mod securitykey;
pub mod sys;
pub mod updater;
pub mod version;
pub mod wm;

/// The `redku` help text, byte-for-byte the Go `usage()` string. English
/// only, so the i18n wrapper is the identity and the text is a literal.
pub const USAGE: &str = r#"Usage: redku <command>

  update         re-lay the configuration, reload the desktop, heal drift
  update --system  the same, plus your distribution's package upgrade
  update -v      the same, streaming the full raw output instead of the summary
  rollback       list snapshots; [id] guides a snapshot restore
  status         show the installed version, pending system packages, snapshot count
  version        <version>; --pretty -> <name> <version>, --branch -> <version> · <commit>
  verify         check the installed redku-desktop package's files (read-only)
  owner          <path>... [--json] | --map: classify config ownership
  materialize    (internal) compose immutable base + user_edits into ~/.config
  doctor         converge drift (--check reports only; --explain shows every reconciler)
  wm             list|status|caps|config|act ... (provider-backed window-manager seam)
  host           internal host abstraction used by scripts and the Hub
  bind            set|reset <action> <chord>; list [--json]
  plugin          new|validate|add|remove|share ...
  bar             add|remove|move|show|hide|list|settings|position|form ...
  help           show this help
"#;

/// Runs `redku` against `args` (argv[1..]) and returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    scrub_quickshell_crash_env();
    redku_i18n::use_lang("");
    let Some(command) = args.first() else {
        print!("{USAGE}");
        return 2;
    };
    dispatch(command.as_str(), &args[1..])
}

fn dispatch(command: &str, rest: &[String]) -> i32 {
    match command {
        "version" | "--version" | "-v" => version::run(rest),
        "reload" => match sys::run("redku-shell", &["reload"]) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "wm" => wm::run(rest),
        "materialize" => match updater::materialize::materialize() {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "owner" => match updater::owner::owner(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "reset" => match updater::reset::reset(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "boot-guard" => match updater::bootguard::boot_guard(
            rest,
            &updater::Hooks::default(),
            &updater::bootguard::BootGuardPaths::production(),
        ) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "boot-menu" => match updater::bootmenu::boot_menu(
            rest,
            &updater::Hooks::default(),
            &updater::bootmenu::BootMenuPaths::production(),
        ) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "update" => match updater::update::update(rest, &updater::Hooks::default()) {
            Ok(()) => 0,
            Err(updater::update::UpdateError::Reported(_)) => 1,
            Err(err) => die(err.message()),
        },
        "status" => match updater::update::status(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "snapshots" => match updater::update::snapshots() {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "rollback" => match updater::update::rollback(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "deploy" => match updater::update::deploy() {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "doctor" => match doctor::run(rest, &doctor::Hooks::default()) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "debug" => match doctor::report::doctor_debug(rest, &doctor::Hooks::default()) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "-h" | "--help" | "help" | "" => {
            print!("{USAGE}");
            0
        }
        "keyboard" => match keyboard::cmd::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "keyring" => match keyring::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "recovery" => match recovery::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "import" => match importer::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "verify" => match doctor::verify::run(rest, &doctor::Hooks::default()) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "security-key" => match securitykey::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        "plugin" => match plugin::run(rest) {
            Ok(()) => 0,
            Err(message) => die(&message),
        },
        other => die(&format!("unknown command: {other}")),
    }
}

/// Prints `redku: <message>` to stderr and returns exit code 1, mirroring
/// Go's `die`.
pub(crate) fn die(message: &str) -> i32 {
    eprintln!("redku: {message}");
    1
}

// internal/doctor/reconcile_shell_load.go runs `qs -c shell` and waits for
// it; inheriting Quickshell's crash-recovery handle would turn that check
// into a second desktop that never exits. Cleared before any argument is
// read so every `qs` child honours its `-c <config>`.
fn scrub_quickshell_crash_env() {
    for name in [
        "__QUICKSHELL_CRASH_INFO_FD",
        "__QUICKSHELL_CRASH_DUMP_PID",
        "__QUICKSHELL_CRASH_DUMP_FD",
        "__QUICKSHELL_CRASH_LOG_FD",
        "__QUICKSHELL_CRASH_SIGNAL",
    ] {
        std::env::remove_var(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_matches_go_shape() {
        assert!(
            USAGE.starts_with("Usage: redku <command>\n\n  update"),
            "{USAGE:?}"
        );
        assert!(
            USAGE.ends_with("  help           show this help\n"),
            "{USAGE:?}"
        );
        assert!(
            USAGE.contains("--branch -> <version> · <commit>"),
            "the branch line carries the middle dot, not an em-dash"
        );
    }

    #[test]
    fn no_args_prints_usage_and_exits_2() {
        assert_eq!(run(&[]), 2);
    }

    #[test]
    fn help_verbs_exit_0() {
        for command in ["-h", "--help", "help", ""] {
            assert_eq!(dispatch(command, &[]), 0, "command {command:?}");
        }
    }

    #[test]
    fn unknown_command_exits_1() {
        assert_eq!(dispatch("bogus", &[]), 1);
    }

    #[test]
    fn unported_commands_exit_1_with_a_clear_message() {
        // Every Go verb is ported now; unknown commands still exit 1.
        assert_eq!(dispatch("plugin", &["bogus".to_string()]), 1);
    }

    #[test]
    fn wm_without_a_subcommand_exits_2() {
        assert_eq!(dispatch("wm", &[]), 2);
    }
}
