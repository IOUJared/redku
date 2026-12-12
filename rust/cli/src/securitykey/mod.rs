//! The security key (pam_u2f) policy, mirroring Go's
//! `internal/securitykey`: enroll a FIDO2/U2F key and wire it
//! into sudo, polkit, the SDDM login stack, and the lock screen,
//! in either (key or password) or mfa (key + password) mode.

pub(crate) mod authfile;
pub(crate) mod config;
pub(crate) mod enroll;
pub(crate) mod lock;
pub(crate) mod pam;
pub(crate) mod set;
pub(crate) mod status;

use std::path::PathBuf;

pub fn auth_file_path() -> PathBuf {
    if let Ok(path) = std::env::var("REDKU_SECURITY_KEY_AUTHFILE") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    PathBuf::from(crate::sys::config_home()).join("Yubico/u2f_keys")
}

pub fn self_exe() -> String {
    match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => "redku".to_string(),
    }
}

/// The `redku security-key` entry point.
pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(usage_text());
    }
    match args[0].as_str() {
        "status" => status::run_status(&args[1..]),
        "enroll" => enroll::run_enroll(&args[1..]),
        "remove" => enroll::run_remove(&args[1..]),
        "set" => set::run_set(&args[1..]),
        "apply-pam" => pam::run_apply_pam(&args[1..]),
        "check-lock" => lock::run_check_lock(&args[1..]),
        "-h" | "--help" | "help" => {
            print!("{}", usage_text());
            Ok(())
        }
        other => Err(redku_i18n::tf(
            "unknown security-key command %q\n\n%s",
            &[&other, &usage_text()],
        )),
    }
}

fn usage_text() -> String {
    redku_i18n::t(
        "Usage: redku security-key <command>\n\n  status [--json]                        show security-key status and wiring\n  enroll                                 enroll the inserted FIDO2/U2F key\n  remove <id|all>                        remove one enrolled key (1-based) or all\n  set <sudo|polkit|login> <on|off>       enable or disable pam_u2f for that target\n  set lock <on|off>                      enable or disable the key on the lock screen\n  set mode <either|mfa>                  security key or password vs key + password\n  set touch-required <on|off>            require touching the security key\n  set pin-verification <on|off>          require the authenticator PIN when supported\n  set user-verification <on|off>         require built-in user verification when supported\n  apply-pam <sudo|polkit|login> <on|off> privileged: edit /etc/pam.d for that target\n",
    )
    .to_string()
}
