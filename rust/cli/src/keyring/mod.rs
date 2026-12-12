//! The GNOME keyring unlock policy, mirroring Go's
//! `internal/keyring`: how the login/default secret store is
//! unlocked so browsers and apps stop prompting on every launch.
//! The user half (status, set, init, reconcile) reads and
//! converges the per-user keyring files and talks to
//! gnome-keyring-daemon over the session bus; the privileged
//! half (apply-pam) edits /etc/pam.d/sddm as root via pkexec.
//!
//! Three modes:
//!
//!   unlock-on-login  PAM unlocks (or creates) the login keyring
//!                    with the login password at sign-in.
//!   never-ask        the default keyring is blank (plaintext),
//!                    already unlocked; the only silent option
//!                    under SDDM autologin.
//!   ask              status quo: locked until an app asks.

pub(crate) mod dbus;
pub(crate) mod init;
pub(crate) mod pam;
pub(crate) mod probe;
pub(crate) mod reconcile;
pub(crate) mod set;
pub(crate) mod status;

use std::path::PathBuf;

/// The recorded mode file (`~/.config/redku/keyring.json`), the
/// one place the chosen mode survives reboots and updates.
fn config_path() -> PathBuf {
    PathBuf::from(crate::sys::config_home()).join("redku/keyring.json")
}

/// The recorded mode and whether keyring.json exists. A missing
/// or unparseable file reports ("", false) so the caller infers.
pub fn read_config() -> (String, bool) {
    let Ok(raw) = std::fs::read_to_string(config_path()) else {
        return (String::new(), false);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return (String::new(), false);
    };
    let mode = value
        .get("mode")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    if !pam::valid_mode(&mode) {
        return (String::new(), false);
    }
    (mode, true)
}

pub fn write_config(mode: &str) -> Result<(), String> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let body = serde_json::json!({ "mode": mode });
    let mut raw = body.to_string();
    raw.push('\n');
    let tmp = format!("{}.redku-tmp", path.to_string_lossy());
    std::fs::write(&tmp, raw).map_err(|err| err.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
}

/// The `redku keyring` entry point.
pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(usage_text());
    }
    match args[0].as_str() {
        "status" => status::run_status(&args[1..]),
        "set" => set::run_set(&args[1..]),
        "init" => init::run_init(&args[1..]),
        "apply-pam" => pam::run_apply_pam(&args[1..]),
        "-h" | "--help" | "help" => {
            print!("{}", usage_text());
            Ok(())
        }
        other => Err(redku_i18n::tf(
            "unknown keyring command %q\n\n%s",
            &[&other, &usage_text()],
        )),
    }
}

fn usage_text() -> String {
    redku_i18n::t(
        "Usage: redku keyring <command>\n\n  status [--json]              show the configured mode and keyring state\n  init                         first-login default: record the mode and seed the\n                               blank keyring never-ask needs (no-op once set)\n  set <mode> [flags]           switch mode (unlock-on-login | never-ask | ask)\n      --convert                convert an encrypted keyring (reads passwords on stdin)\n      --reset                  back up the keyring files and start fresh\n      --password-stdin         read password(s) from stdin, one per line\n  apply-pam <mode>             privileged: wire /etc/pam.d/sddm for the mode\n",
    )
    .to_string()
}
