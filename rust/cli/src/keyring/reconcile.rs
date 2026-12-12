//! The convergence pass, mirroring Go's
//! `internal/keyring/reconcile.go`: record the inferred mode,
//! repoint the default at login for unlock-on-login, heal
//! duplicate PAM lines Redku itself wrote, and warn (never
//! silently fix) about the root PAM stack and password-protected
//! keyrings, each with the exact command that fixes it.

use super::pam::{
    pam_file_path, pam_heal_duplicates, pam_writable, MODE_NEVER_ASK, MODE_UNLOCK_ON_LOGIN,
};
use super::probe::{default_keyring_name, FMT_ENCRYPTED};

/// What a convergence pass found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drift {
    pub fixes: Vec<String>,
    pub warnings: Vec<String>,
    pub remedy: String,
    pub mode: String,
}

/// Converges the user side of the keyring policy. Safe,
/// idempotent, and scoped to the user's own files. `check_only`
/// reports the intended fixes without applying them.
pub fn reconcile(check_only: bool) -> Drift {
    let st = super::status::gather_status();
    let mut d = Drift {
        mode: st.mode.clone(),
        ..Default::default()
    };

    // Record the inferred mode so the choice is explicit and
    // stable across updates.
    if st.mode_source == "inferred" {
        if check_only {
            d.fixes.push(redku_i18n::tf(
                "record the inferred mode (%s) in keyring.json",
                &[&st.mode],
            ));
        } else {
            match super::write_config(&st.mode) {
                Ok(()) => d.fixes.push(redku_i18n::tf(
                    "recorded the inferred mode (%s) in keyring.json",
                    &[&st.mode],
                )),
                Err(err) => d.warnings.push(redku_i18n::tf(
                    "could not record the keyring mode: %v",
                    &[&err],
                )),
            }
        }
    }

    // unlock-on-login needs the default alias pointing at login.
    if st.mode == MODE_UNLOCK_ON_LOGIN && default_keyring_name() != "login" {
        if check_only {
            d.fixes
                .push(redku_i18n::t("point the default keyring at login").to_string());
        } else {
            match super::set::point_default_at("login") {
                Ok((_, changed)) => {
                    if changed {
                        d.fixes.push(
                            redku_i18n::t("pointed the default keyring at login").to_string(),
                        );
                    }
                }
                Err(err) => d.warnings.push(redku_i18n::tf(
                    "could not point the default keyring at login: %v",
                    &[&err],
                )),
            }
        }
    }

    // PAM drift: the stack is a root file, so doctor only heals
    // duplicates Redku itself wrote and otherwise hands over the
    // exact privileged command.
    let want_pam = st.mode == MODE_UNLOCK_ON_LOGIN;
    let pam_remedy = format!("sudo redku keyring apply-pam {}", st.mode);
    match (
        want_pam && !st.pam_wired,
        want_pam && st.pam_duplicates && pam_duplicates_healable(),
        want_pam && st.pam_duplicates,
        !want_pam && st.pam_present,
    ) {
        (true, _, _, _) => {
            d.warnings.push(redku_i18n::tf(
                "the SDDM PAM stack does not carry both pam_gnome_keyring lines but mode is %s",
                &[&st.mode],
            ));
            d.remedy = pam_remedy;
        }
        (_, true, _, _) => {
            if check_only {
                d.fixes.push(
                    redku_i18n::t(
                        "drop the duplicate pam_gnome_keyring lines from the SDDM PAM stack",
                    )
                    .to_string(),
                );
            } else {
                match heal_pam_duplicates(&st.mode) {
                    Ok(()) => d.fixes.push(
                        redku_i18n::t(
                            "dropped the duplicate pam_gnome_keyring lines from the SDDM PAM stack",
                        )
                        .to_string(),
                    ),
                    Err(err) => {
                        d.warnings.push(redku_i18n::tf(
                            "could not drop the duplicate pam_gnome_keyring lines from the SDDM PAM stack: %v",
                            &[&err],
                        ));
                        d.remedy = pam_remedy;
                    }
                }
            }
        }
        (_, _, true, _) => {
            d.warnings.push(
                redku_i18n::t("the SDDM PAM stack carries duplicate pam_gnome_keyring lines")
                    .to_string(),
            );
            d.remedy = pam_remedy;
        }
        (_, _, _, true) => {
            d.warnings.push(redku_i18n::tf(
                "the SDDM PAM stack still carries pam_gnome_keyring but mode is %s",
                &[&st.mode],
            ));
            d.remedy = pam_remedy;
        }
        _ => {}
    }

    // autologin + unlock-on-login cannot work: there is no login
    // password for PAM to reuse under autologin.
    if st.autologin && st.mode == MODE_UNLOCK_ON_LOGIN {
        d.warnings.push(redku_i18n::t(
            "autologin is configured but mode is unlock-on-login, which has no login password to reuse; switch to never-ask",
        ).to_string());
        if d.remedy.is_empty() {
            d.remedy = "redku keyring set never-ask".to_string();
        }
    }

    // never-ask needs the default-pointed keyring blank; an
    // encrypted one needs a password to convert, which doctor
    // never has.
    if st.mode == MODE_NEVER_ASK {
        for k in &st.keyrings {
            if k.role == "default" && k.format == FMT_ENCRYPTED {
                d.warnings.push(redku_i18n::tf(
                    "the %q keyring is still password-protected but mode is never-ask; convert or reset it",
                    &[&k.name],
                ));
                if d.remedy.is_empty() {
                    d.remedy = "redku keyring set never-ask --convert  (or --reset to start fresh)"
                        .to_string();
                }
            }
        }
    }

    d
}

fn pam_duplicates_healable() -> bool {
    match std::fs::read_to_string(pam_file_path()) {
        Ok(raw) => pam_heal_duplicates(&raw).is_some(),
        Err(_) => false,
    }
}

fn heal_pam_duplicates(mode: &str) -> Result<(), String> {
    let path = pam_file_path();
    let fixture = std::env::var_os("REDKU_PAM_FILE").is_some_and(|v| !v.is_empty());
    if fixture && pam_writable(&path) {
        return super::pam::apply_pam_file(&path, mode);
    }
    crate::sys::sudo(&[&super::set::self_exe(), "keyring", "apply-pam", mode])
}
