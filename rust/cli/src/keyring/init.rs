//! The first-login keyring default, mirroring Go's
//! `internal/keyring/init.go`: run by each compositor's autostart
//! (`redku keyring init`) every login. Idempotent and user-side
//! only (it never edits the root PAM stack).

use super::pam::MODE_NEVER_ASK;
use super::probe::{default_keyring_name, keyring_file, probe_format, FMT_ENCRYPTED};
use super::set::SetOpts;

pub fn run_init(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err(redku_i18n::t("usage: redku keyring init").to_string());
    }
    if let (mode, true) = super::read_config() {
        println!(
            "{}",
            redku_i18n::tf("keyring: already configured (%s); leaving it", &[&mode])
        );
        return Ok(());
    }

    let st = super::status::gather_status();
    if st.mode != MODE_NEVER_ASK {
        // Inferred unlock-on-login (PAM wired): record it and
        // leave the files alone.
        super::write_config(&st.mode)
            .map_err(|err| redku_i18n::tf("record keyring mode: %v", &[&err]))?;
        println!(
            "{}",
            redku_i18n::tf("keyring: defaulted to %s", &[&st.mode])
        );
        return Ok(());
    }

    let name = default_keyring_name();
    if probe_format(&keyring_file(&name)) == FMT_ENCRYPTED {
        // A secured keyring already exists: never destroy it
        // silently. Record the policy and point at the fix.
        super::write_config(MODE_NEVER_ASK)
            .map_err(|err| redku_i18n::tf("record keyring mode: %v", &[&err]))?;
        println!(
            "{}",
            redku_i18n::tf(
                "keyring: the %q keyring is password-protected; leaving it intact",
                &[&name]
            )
        );
        println!(
            "{}",
            redku_i18n::t(
                "keyring: run 'redku keyring set never-ask --reset' (or use Redku Settings) to blank it and stop the prompts"
            )
        );
        return Ok(());
    }

    // Absent or already blank: make sure a blank passwordless
    // keyring is the default. Only record once that actually
    // took, so a daemon-not-ready race retries next login.
    //
    // Go calls setNeverAsk directly here (no config write, no PAM
    // half); the recorded mode below is the only write.
    match set_never_ask_init() {
        Ok(()) => {}
        Err(err) => {
            println!(
                "{}",
                redku_i18n::tf(
                    "keyring: secret service not ready yet (%v); will set up on next login",
                    &[&err]
                )
            );
            return Ok(());
        }
    }
    super::write_config(MODE_NEVER_ASK)
        .map_err(|err| redku_i18n::tf("record keyring mode: %v", &[&err]))?;
    println!(
        "{}",
        redku_i18n::t("keyring: defaulted to never-ask (blank keyring, no prompts)")
    );
    Ok(())
}

fn set_never_ask_init() -> Result<(), String> {
    let opts = SetOpts {
        mode: MODE_NEVER_ASK.to_string(),
        ..Default::default()
    };
    let mut stdin = std::io::stdin().lock();
    super::set::set_never_ask(&opts, &super::dbus::LiveSecretOps, &mut stdin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::probe::ENCRYPTED_MAGIC;

    fn sandbox() -> crate::sys::testenv::EnvGuard {
        let data = crate::sys::testenv::temp_dir("keyring-init-data");
        let cfg = crate::sys::testenv::temp_dir("keyring-init-cfg");
        let conf_root = crate::sys::testenv::temp_dir("keyring-init-conf");
        std::fs::create_dir_all(data.join("keyrings")).unwrap();
        let pam = crate::sys::testenv::temp_dir("keyring-init-pam").join("sddm");
        std::fs::write(&pam, "#%PAM-1.0\n").unwrap();
        crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_SDDM_CONF_ROOT", &conf_root.to_string_lossy()),
            ("REDKU_PAM_FILE", &pam.to_string_lossy()),
        ])
    }

    #[test]
    fn init_noop_when_configured() {
        let _lock = crate::sys::testenv::env_lock();
        let _guard = sandbox();
        super::super::write_config("ask").unwrap();
        run_init(&[]).unwrap();
        assert_eq!(super::super::read_config().0, "ask");
    }

    #[test]
    fn init_records_unlock_on_login_when_pam_wired() {
        let _lock = crate::sys::testenv::env_lock();
        let _guard = sandbox();
        let pam = super::super::pam::pam_file_path();
        std::fs::write(
            &pam,
            "auth include system-login\nauth optional pam_gnome_keyring.so\nsession include system-login\nsession optional pam_gnome_keyring.so auto_start\n",
        )
        .unwrap();
        run_init(&[]).unwrap();
        assert_eq!(super::super::read_config().0, "unlock-on-login");
    }

    #[test]
    fn init_leaves_encrypted_keyring_intact() {
        let _lock = crate::sys::testenv::env_lock();
        let _guard = sandbox();
        let mut body = ENCRYPTED_MAGIC.to_vec();
        body.push(0);
        std::fs::write(keyring_file("login"), &body).unwrap();
        run_init(&[]).unwrap();
        assert_eq!(super::super::read_config().0, "never-ask");
        assert_eq!(probe_format(&keyring_file("login")), FMT_ENCRYPTED);
    }
}
