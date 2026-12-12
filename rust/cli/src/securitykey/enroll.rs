//! Enrollment, mirroring Go's `internal/securitykey/enroll.go`.

use super::authfile::{
    contains_cred, current_user, load_auth_file, remove_credential, write_auth_file,
};
use super::config::{read_policy, write_policy};
use super::status::{fake_fido, probe_device, Capabilities};

pub fn run_enroll(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err(redku_i18n::t("usage: redku security-key enroll").to_string());
    }
    let cred = if fake_fido() {
        fake_enrollment()
    } else {
        if !crate::sys::has("pamu2fcfg") {
            return Err(
                redku_i18n::t("pamu2fcfg is not installed; install pam-u2f first").to_string(),
            );
        }
        let origin = super::pam::default_origin();
        let (_, _, caps) = probe_device();
        let out = std::process::Command::new("pamu2fcfg")
            .args(enrollment_args(&origin, &caps))
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|err| err.to_string())?;
        let combined = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            let mut msg = combined.trim().to_string();
            if msg.is_empty() {
                msg = match out.status.code() {
                    Some(code) => format!("exit status {code}"),
                    None => "signal terminated".to_string(),
                };
            }
            return Err(redku_i18n::tf("pamu2fcfg failed: %s", &[&msg]));
        }
        adopt_policy_for(&caps);
        parse_enrollment(&combined)?
    };
    let mut auth = load_auth_file()?;
    if contains_cred(&auth.creds, &cred) {
        println!("{}", redku_i18n::t("that security key is already enrolled"));
        return Ok(());
    }
    auth.creds.push(cred);
    write_auth_file(&auth)?;
    println!(
        "{}",
        redku_i18n::tf(
            "enrolled security key %d for %s",
            &[&auth.creds.len(), &current_user()]
        )
    );
    Ok(())
}

fn enrollment_args(origin: &str, caps: &Capabilities) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-o".into(),
        origin.to_string(),
        "-i".into(),
        origin.to_string(),
    ];
    let policy = read_policy();
    if caps.always_uv || caps.client_pin || policy.pin_verification {
        args.push("-N".to_string());
    }
    if policy.user_verification {
        args.push("-V".to_string());
    }
    args
}

/// A key that always does user verification enforces PIN+touch
/// whatever the PAM line says, so record that policy.
fn adopt_policy_for(caps: &Capabilities) {
    if !caps.always_uv && !caps.client_pin {
        return;
    }
    let mut policy = read_policy();
    policy.pin_verification = true;
    policy.touch_required = true;
    if let Err(err) = write_policy(&policy) {
        println!(
            "{}",
            redku_i18n::tf("warning: couldn't record security-key policy: %v", &[&err])
        );
    }
}

fn fake_enrollment() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("fake-key-handle-{nanos},es256,+presence")
}

fn parse_enrollment(out: &str) -> Result<String, String> {
    for raw in out.replace("\r\n", "\n").lines() {
        let line = raw.trim();
        if line.is_empty() || !line.contains(':') {
            continue;
        }
        let Some((_, rest)) = line.split_once(':') else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        return Ok(rest.to_string());
    }
    Err(redku_i18n::t("pamu2fcfg returned no credential line").to_string())
}

pub fn run_remove(args: &[String]) -> Result<(), String> {
    if args.len() != 1 {
        return Err(redku_i18n::t("usage: redku security-key remove <id|all>").to_string());
    }
    let left = remove_credential(&args[0])?;
    if args[0] == "all" {
        println!("{}", redku_i18n::t("removed all enrolled security keys"));
        return Ok(());
    }
    println!(
        "{}",
        redku_i18n::tf("removed security key %s (%d remaining)", &[&args[0], &left])
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrollment_args_use_pin_for_always_uv_keys() {
        let _lock = crate::sys::testenv::env_lock();
        let cfg = crate::sys::testenv::temp_dir("u2f-enroll-args");
        let _guard =
            crate::sys::testenv::EnvGuard::set(&[("XDG_CONFIG_HOME", &cfg.to_string_lossy())]);
        let caps = Capabilities {
            always_uv: true,
            ..Default::default()
        };
        let args = enrollment_args("pam://host", &caps);
        assert_eq!(args, vec!["-o", "pam://host", "-i", "pam://host", "-N"]);
        let plain = enrollment_args("pam://host", &Capabilities::default());
        assert!(!plain.iter().any(|a| a == "-N"), "{plain:?}");
    }

    #[test]
    fn parse_enrollment_cases() {
        assert_eq!(
            parse_enrollment("jared:credhandle,es256,+presence\n").unwrap(),
            "credhandle,es256,+presence"
        );
        assert!(parse_enrollment("no colon line\n").is_err());
        assert!(parse_enrollment("").is_err());
    }

    #[test]
    fn fake_fido_enroll_and_status() {
        let _lock = crate::sys::testenv::env_lock();
        let cfg = crate::sys::testenv::temp_dir("u2f-fake-enroll");
        let auth_path = cfg.join("u2f_keys");
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_FAKE_FIDO", "1"),
            ("REDKU_SECURITY_KEY_AUTHFILE", &auth_path.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("USER", "jared"),
        ]);
        run_enroll(&[]).unwrap();
        let auth = load_auth_file().unwrap();
        assert_eq!(auth.creds.len(), 1);
        assert!(auth.creds[0].starts_with("fake-key-handle-"));
        // Enrolling again adds a distinct fake credential.
        run_enroll(&[]).unwrap();
        assert_eq!(load_auth_file().unwrap().creds.len(), 2);
    }
}
