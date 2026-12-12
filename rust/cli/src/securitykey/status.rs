//! Security-key status, mirroring Go's
//! `internal/securitykey/status.go`.

use serde::Serialize;

use super::authfile::load_auth_file;
use super::config::read_policy;
use super::lock::{lock_asks_pin, lock_enabled, lock_unsupported_reason};
use super::pam::{pam_enabled, TARGET_LOGIN, TARGET_POLKIT, TARGET_SUDO};

#[derive(Debug, Clone, Serialize, Default)]
pub struct Credential {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub compatible: bool,
    #[serde(rename = "residentKey")]
    pub resident_key: bool,
    #[serde(rename = "clientPin")]
    pub client_pin: bool,
    #[serde(rename = "userPresence")]
    pub user_presence: bool,
    #[serde(rename = "userVerification")]
    pub user_verification: bool,
    #[serde(rename = "alwaysUv")]
    pub always_uv: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub supported: bool,
    #[serde(rename = "devicePresent")]
    pub device_present: bool,
    #[serde(rename = "deviceName")]
    pub device_name: String,
    pub capabilities: Capabilities,
    pub enrolled: bool,
    pub credentials: usize,
    #[serde(rename = "credentialIds")]
    pub credential_ids: Vec<Credential>,
    pub sudo: bool,
    pub polkit: bool,
    pub login: bool,
    #[serde(rename = "lock")]
    pub lock: bool,
    #[serde(rename = "lockSupported")]
    pub lock_supported: bool,
    #[serde(rename = "lockReason", skip_serializing_if = "String::is_empty")]
    pub lock_reason: String,
    #[serde(rename = "lockPin")]
    pub lock_pin: bool,
    #[serde(rename = "authMode")]
    pub auth_mode: String,
    #[serde(rename = "touchRequired")]
    pub touch_required: bool,
    #[serde(rename = "pinVerification")]
    pub pin_verification: bool,
    #[serde(rename = "userVerification")]
    pub user_verification: bool,
}

pub fn fake_fido() -> bool {
    matches!(std::env::var("REDKU_FAKE_FIDO"), Ok(v) if matches!(v.as_str(), "1" | "true" | "on" | "yes"))
}

pub fn gather_status() -> Status {
    let auth = load_auth_file().unwrap_or_default();
    let policy = read_policy();
    let (present, name, caps) = probe_device();
    let lock_reason = lock_unsupported_reason(&policy);
    let mut credential_ids = Vec::new();
    for i in 0..auth.creds.len() {
        credential_ids.push(Credential {
            id: format!("{}", i + 1),
            label: redku_i18n::tf("Security key %d", &[&(i + 1)]),
        });
    }
    Status {
        supported: crate::sys::has("pamu2fcfg") || fake_fido(),
        device_present: present,
        device_name: name,
        capabilities: caps,
        enrolled: !auth.creds.is_empty(),
        credentials: auth.creds.len(),
        credential_ids,
        sudo: pam_enabled(TARGET_SUDO),
        polkit: pam_enabled(TARGET_POLKIT),
        login: pam_enabled(TARGET_LOGIN),
        lock: lock_enabled(),
        lock_supported: lock_reason.is_empty(),
        lock_pin: lock_asks_pin(&policy, &auth.creds),
        auth_mode: policy.mode.clone(),
        touch_required: policy.touch_required,
        pin_verification: policy.pin_verification,
        user_verification: policy.user_verification,
        lock_reason,
    }
}

pub fn probe_device() -> (bool, String, Capabilities) {
    if fake_fido() {
        return (
            true,
            "Fake YubiKey 5 NFC".to_string(),
            Capabilities {
                compatible: true,
                resident_key: true,
                client_pin: true,
                user_presence: true,
                user_verification: true,
                always_uv: false,
            },
        );
    }
    for (name, args) in [
        ("systemd-cryptenroll", vec!["--fido2-device=list"]),
        ("fido2-token", vec!["-L"]),
    ] {
        if !crate::sys::has(name) {
            continue;
        }
        let Ok(out) = std::process::Command::new(name)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
        else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        if let Some((name, caps)) = parse_probe_output(&text) {
            return (true, name, caps);
        }
    }
    (false, String::new(), Capabilities::default())
}

pub fn parse_probe_output(out: &str) -> Option<(String, Capabilities)> {
    for raw in out.trim().lines() {
        let line = raw.trim();
        if line.is_empty() || probe_noise(line) {
            continue;
        }
        return Some((line.to_string(), parse_capabilities(line)));
    }
    None
}

fn parse_capabilities(line: &str) -> Capabilities {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 7 {
        return Capabilities::default();
    }
    let vals = &fields[fields.len() - 6..];
    Capabilities {
        compatible: parse_capability(vals[0]),
        resident_key: parse_capability(vals[1]),
        client_pin: parse_capability(vals[2]),
        user_presence: parse_capability(vals[3]),
        user_verification: parse_capability(vals[4]),
        always_uv: parse_capability(vals[5]),
    }
}

fn parse_capability(v: &str) -> bool {
    matches!(
        v.trim().to_lowercase().as_str(),
        "✓" | "yes" | "true" | "1" | "y" | "on"
    )
}

fn probe_noise(line: &str) -> bool {
    let low = line.trim().to_lowercase();
    if low.is_empty() {
        return true;
    }
    if low.contains("no fido2 devices found")
        || low.contains("no fido devices found")
        || low.contains("no devices found")
    {
        return true;
    }
    (low.starts_with("path ") || low.starts_with("path\t"))
        && low.contains("manufacturer")
        && low.contains("product")
}

pub fn run_status(args: &[String]) -> Result<(), String> {
    let mut json_out = false;
    for arg in args {
        if arg == "--json" {
            json_out = true;
        } else {
            return Err(redku_i18n::t("usage: redku security-key status [--json]").to_string());
        }
    }
    let st = gather_status();
    if json_out {
        let body = serde_json::to_string_pretty(&st).map_err(|err| err.to_string())?;
        println!("{body}");
        return Ok(());
    }
    print_status(&st);
    Ok(())
}

fn print_status(st: &Status) {
    println!(
        "{}",
        redku_i18n::tf("supported:   %s", &[&yesno(st.supported)])
    );
    let device = if st.device_present {
        st.device_name.clone()
    } else {
        redku_i18n::t("not detected").to_string()
    };
    println!("{}", redku_i18n::tf("device:      %s", &[&device]));
    println!(
        "{}",
        redku_i18n::tf(
            "enrolled:    %s (%d credential%s)",
            &[
                &yesno(st.enrolled),
                &st.credentials,
                &plural(st.credentials)
            ]
        )
    );
    println!("{}", redku_i18n::tf("mode:        %s", &[&st.auth_mode]));
    println!(
        "{}",
        redku_i18n::tf("touch:       %s", &[&yesno(st.touch_required)])
    );
    println!(
        "{}",
        redku_i18n::tf("pin verify:  %s", &[&yesno(st.pin_verification)])
    );
    println!(
        "{}",
        redku_i18n::tf("user verify: %s", &[&yesno(st.user_verification)])
    );
    println!("{}", redku_i18n::tf("sudo:        %s", &[&yesno(st.sudo)]));
    println!(
        "{}",
        redku_i18n::tf("polkit:      %s", &[&yesno(st.polkit)])
    );
    println!("{}", redku_i18n::tf("login:       %s", &[&yesno(st.login)]));
    println!("{}", redku_i18n::tf("lockscreen:  %s", &[&lock_line(st)]));
}

fn lock_line(st: &Status) -> String {
    if !st.lock_supported {
        return redku_i18n::tf("unavailable (%s)", &[&st.lock_reason]);
    }
    if !st.lock {
        return redku_i18n::t("no").to_string();
    }
    match (st.lock_pin, st.touch_required) {
        (true, true) => redku_i18n::t(
            "yes (PIN, then touch; the PIN needs a lock skin that shows key prompts, such as Orbital)",
        )
        .to_string(),
        (true, false) => redku_i18n::t(
            "yes (PIN; the PIN needs a lock skin that shows key prompts, such as Orbital)",
        )
        .to_string(),
        (false, true) => redku_i18n::t("yes (touch)").to_string(),
        (false, false) => redku_i18n::t("yes").to_string(),
    }
}

fn yesno(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_probe_output_ignores_header_and_no_device() {
        assert_eq!(parse_probe_output(""), None);
        assert_eq!(parse_probe_output("No FIDO2 devices found\n"), None);
        let out = "PATH      MANUFACTURER      PRODUCT\n/dev/hidraw0 Yubico YubiKey 5 yes yes yes yes yes yes\n";
        let (name, caps) = parse_probe_output(out).expect("device line");
        assert!(name.contains("YubiKey"), "{name}");
        assert!(caps.compatible && caps.always_uv);
        // Header-only output from fido2-token.
        assert_eq!(parse_probe_output("Path\tManufacturer\tProduct\n"), None);
    }

    #[test]
    fn status_json_reflects_pam_and_credentials() {
        let _lock = crate::sys::testenv::env_lock();
        let cfg = crate::sys::testenv::temp_dir("u2f-status-json");
        let pam_root = crate::sys::testenv::temp_dir("u2f-status-pam");
        std::fs::write(
            pam_root.join("sudo"),
            "auth sufficient pam_u2f.so origin=pam://x\n",
        )
        .unwrap();
        let auth = cfg.join("u2f_keys");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::write(&auth, "jared:cred1,es256,+presence\n").unwrap();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_SECURITY_KEY_PAM_ROOT", &pam_root.to_string_lossy()),
            ("REDKU_SECURITY_KEY_AUTHFILE", &auth.to_string_lossy()),
            ("USER", "jared"),
        ]);
        let body = serde_json::to_string(&gather_status()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["sudo"], true);
        assert_eq!(value["credentials"], 1);
        assert_eq!(value["credentialIds"][0]["id"], "1");
        assert_eq!(value["authMode"], "either");
        assert!(
            value["lockReason"].is_null(),
            "empty lockReason omitted: {body}"
        );
    }

    #[test]
    fn fake_fido_status_shape() {
        let _lock = crate::sys::testenv::env_lock();
        let cfg = crate::sys::testenv::temp_dir("u2f-fake-cfg");
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_FAKE_FIDO", "1"),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
        ]);
        let st = gather_status();
        assert!(st.supported && st.device_present);
        assert_eq!(st.device_name, "Fake YubiKey 5 NFC");
        assert!(st.capabilities.client_pin);
        assert!(!st.enrolled);
    }
}
