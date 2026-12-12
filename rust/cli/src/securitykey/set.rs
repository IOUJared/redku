//! Mode/target switching, mirroring Go's
//! `internal/securitykey/set.go`.

use super::authfile::load_auth_file;
use super::config::{parse_mode, read_policy, write_policy};
use super::lock::{rewrite_lock, set_lock};
use super::pam::{apply_pam_half, rewrite_enabled_targets, target_name};

pub fn parse_on_off(s: &str) -> Result<bool, String> {
    match s.trim().to_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(redku_i18n::tf("expected on or off, got %q", &[&s])),
    }
}

pub fn require_enrollment(target: &str) -> Result<(), String> {
    if !crate::sys::has("pamu2fcfg") {
        return Err(redku_i18n::t("pamu2fcfg is not installed; install pam-u2f first").to_string());
    }
    let auth = load_auth_file()?;
    if auth.creds.is_empty() {
        return Err(redku_i18n::tf(
            "enroll a security key before enabling %s",
            &[&target],
        ));
    }
    Ok(())
}

fn enabled_disabled(on: bool) -> &'static str {
    if on {
        "enabled"
    } else {
        "disabled"
    }
}

pub fn run_set(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err(redku_i18n::t(
            "usage: redku security-key set <sudo|polkit|login|lock> <on|off>|mode <either|mfa>|touch-required <on|off>|pin-verification <on|off>|user-verification <on|off>",
        )
        .to_string());
    }
    let subject = args[0].as_str();

    if subject == "mode" {
        let mode = parse_mode(&args[1])?;
        let mut policy = read_policy();
        policy.mode = mode.clone();
        write_policy(&policy)?;
        note_rewrite_results();
        println!(
            "{}",
            redku_i18n::tf("security key mode set to %s", &[&mode])
        );
        return Ok(());
    }

    if matches!(
        subject,
        "touch-required" | "pin-verification" | "user-verification"
    ) {
        let on = parse_on_off(&args[1])?;
        let mut policy = read_policy();
        match subject {
            "touch-required" => policy.touch_required = on,
            "pin-verification" => policy.pin_verification = on,
            _ => policy.user_verification = on,
        }
        write_policy(&policy)?;
        note_rewrite_results();
        let state = if on {
            redku_i18n::t("enabled")
        } else {
            redku_i18n::t("disabled")
        };
        println!(
            "{}",
            redku_i18n::tf("security key %s %s", &[&subject, &state])
        );
        return Ok(());
    }

    let target = subject;
    let on = parse_on_off(&args[1])?;
    if target == "lock" {
        set_lock(on)?;
        println!(
            "{}",
            redku_i18n::tf("security key %s for %s", &[&enabled_disabled(on), &target])
        );
        return Ok(());
    }
    target_name(target)?;
    if on {
        require_enrollment(target)?;
    }
    apply_pam_half(target, on).map_err(|err| redku_i18n::tf("wire PAM: %v", &[&err]))?;
    println!(
        "{}",
        redku_i18n::tf("security key %s for %s", &[&enabled_disabled(on), &target])
    );
    Ok(())
}

fn note_rewrite_results() {
    if let Err(err) = rewrite_enabled_targets() {
        println!(
            "{}",
            redku_i18n::tf(
                "note: policy saved; re-apply enabled PAM targets with sudo (%v)",
                &[&err]
            )
        );
    }
    if let Err(err) = rewrite_lock() {
        println!(
            "{}",
            redku_i18n::tf(
                "note: policy saved; could not update the lock screen (%v)",
                &[&err]
            )
        );
    }
}
