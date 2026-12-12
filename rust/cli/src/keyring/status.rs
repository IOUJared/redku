//! The read-only keyring picture, mirroring Go's
//! `internal/keyring/status.go`: the configured mode and where it
//! came from, the system wiring (PAM, autologin, daemon), and the
//! keyring files that matter.

use serde::Serialize;

use super::pam::{
    pam_file_path, pam_has_duplicates, pam_present, pam_wired, MODE_NEVER_ASK, MODE_UNLOCK_ON_LOGIN,
};
use super::probe::{default_keyring_name, keyring_file, probe_format, FMT_ABSENT, FMT_ENCRYPTED};

/// The state of one on-disk keyring, as the Hub renders it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KeyringFile {
    pub name: String,
    /// "default" or "login".
    pub role: String,
    pub exists: bool,
    /// encrypted, plaintext, or absent.
    pub format: String,
}

/// The full read-only picture. The Hub decides from this whether
/// a mode switch is blocked.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Status {
    pub mode: String,
    /// "configured" or "inferred".
    pub mode_source: String,
    pub pam_present: bool,
    pub pam_wired: bool,
    pub pam_duplicates: bool,
    pub autologin: bool,
    pub daemon_alive: bool,
    pub keyrings: Vec<KeyringFile>,
    pub notes: Vec<String>,
}

fn sddm_conf_root() -> String {
    match std::env::var("REDKU_SDDM_CONF_ROOT") {
        Ok(r) if !r.is_empty() => r,
        _ => "/etc".to_string(),
    }
}

/// Whether an SDDM ini file sets User= to a non-empty value inside
/// the [Autologin] section.
fn autologin_user_set(path: &std::path::Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let mut in_section = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_section = t.eq_ignore_ascii_case("[Autologin]");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            if k.trim().eq_ignore_ascii_case("User") && !v.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

/// Scans the SDDM config for a non-empty [Autologin] User. Drop-ins
/// under sddm.conf.d count too.
pub fn autologin_configured(root: &std::path::Path) -> bool {
    let mut files = vec![root.join("sddm.conf")];
    if let Ok(entries) = std::fs::read_dir(root.join("sddm.conf.d")) {
        for entry in entries.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                files.push(entry.path());
            }
        }
    }
    files.iter().any(|f| autologin_user_set(f))
}

pub fn gather_status() -> Status {
    let pam_content = std::fs::read_to_string(pam_file_path()).unwrap_or_default();
    let pam = pam_present(&pam_content);

    let (mode, configured) = super::read_config();
    let (mode, source) = if configured {
        (mode, "configured".to_string())
    } else {
        // Redku's default is never prompt: an unconfigured box with
        // no PAM wiring defaults to never-ask. A PAM-wired box
        // means the user chose unlock-on-login, so honour that.
        let inferred = if pam {
            MODE_UNLOCK_ON_LOGIN
        } else {
            MODE_NEVER_ASK
        };
        (inferred.to_string(), "inferred".to_string())
    };

    let def_name = default_keyring_name();
    let def_fmt = probe_format(&keyring_file(&def_name));
    let mut keyrings = vec![KeyringFile {
        exists: def_fmt != FMT_ABSENT,
        name: def_name.clone(),
        role: "default".to_string(),
        format: def_fmt.to_string(),
    }];
    if def_name != "login" {
        let login_fmt = probe_format(&keyring_file("login"));
        keyrings.push(KeyringFile {
            exists: login_fmt != FMT_ABSENT,
            name: "login".to_string(),
            role: "login".to_string(),
            format: login_fmt.to_string(),
        });
    }

    let mut st = Status {
        pam_wired: pam_wired(&pam_content),
        pam_duplicates: pam_has_duplicates(&pam_content),
        autologin: autologin_configured(std::path::Path::new(&sddm_conf_root())),
        daemon_alive: super::dbus::daemon_alive(),
        pam_present: pam,
        keyrings,
        mode,
        mode_source: source,
        notes: Vec::new(),
    };
    st.notes = status_notes(&st);
    st
}

/// The caveats a bare state cannot spell out: whether an encrypted
/// keyring will actually unlock, and the autologin conflict.
fn status_notes(st: &Status) -> Vec<String> {
    let mut notes = Vec::new();
    if st.mode == MODE_UNLOCK_ON_LOGIN {
        for k in &st.keyrings {
            if k.role == "default" && k.format == FMT_ENCRYPTED {
                notes.push(redku_i18n::tf(
                    "the %q keyring is password-protected; it will unlock silently at next login only if its password is your login password",
                    &[&k.name],
                ));
            }
        }
        if st.autologin {
            notes.push(redku_i18n::t(
                "autologin is configured; unlock-on-login has no login password to reuse, so it cannot unlock silently -- use never-ask under autologin",
            ).to_string());
        }
    }
    if st.mode == MODE_NEVER_ASK {
        for k in &st.keyrings {
            if k.role == "default" && k.format == FMT_ENCRYPTED {
                notes.push(redku_i18n::tf(
                    "the %q keyring is still password-protected; never-ask needs it blank -- convert it (with your current password) or start fresh",
                    &[&k.name],
                ));
            }
        }
    }
    notes
}

pub fn run_status(args: &[String]) -> Result<(), String> {
    let mut json_out = false;
    for a in args {
        if a == "--json" {
            json_out = true;
        } else {
            return Err(redku_i18n::t("usage: redku keyring status [--json]").to_string());
        }
    }
    let st = gather_status();
    if json_out {
        // Go's json.Encoder escapes HTML in strings; serde_json does
        // not. The status fields carry no <>& in practice.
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
        redku_i18n::tf("mode:      %s (%s)", &[&st.mode, &st.mode_source])
    );
    println!(
        "{}",
        redku_i18n::tf("pam lines: %s", &[&yesno(st.pam_present)])
    );
    println!(
        "{}",
        redku_i18n::tf("autologin: %s", &[&yesno(st.autologin)])
    );
    let daemon_state = if st.daemon_alive {
        redku_i18n::t("running")
    } else {
        redku_i18n::t("not running")
    };
    println!("{}", redku_i18n::tf("daemon:    %s", &[&daemon_state]));
    for k in &st.keyrings {
        let state = if k.exists {
            k.format.as_str()
        } else {
            "absent"
        };
        println!(
            "{}",
            redku_i18n::tf("keyring %-8s (%s): %s", &[&k.name, &k.role, &state])
        );
    }
    for n in &st.notes {
        println!("{}", redku_i18n::tf("note: %s", &[n]));
    }
}

fn yesno(b: bool) -> &'static str {
    if b {
        "yes"
    } else {
        "no"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::probe::ENCRYPTED_MAGIC;
    use std::io::Write as _;

    const ARCH_SDDM: &str = "#%PAM-1.0\n\nauth        include     system-login\n\naccount     include     system-login\n\npassword    include     system-login\n\nsession     include     system-login\n";

    fn sandbox(
        pam_body: &str,
    ) -> (
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        crate::sys::testenv::EnvGuard,
    ) {
        let data = crate::sys::testenv::temp_dir("keyring-status-data");
        let cfg = crate::sys::testenv::temp_dir("keyring-status-cfg");
        let conf_root = crate::sys::testenv::temp_dir("keyring-status-conf");
        std::fs::create_dir_all(data.join("keyrings")).unwrap();
        let pam = crate::sys::testenv::temp_dir("keyring-status-pam").join("sddm");
        std::fs::write(&pam, pam_body).unwrap();
        let guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_SDDM_CONF_ROOT", &conf_root.to_string_lossy()),
            ("REDKU_PAM_FILE", &pam.to_string_lossy()),
        ]);
        (data, cfg, pam, guard)
    }

    #[test]
    fn autologin_configured_cases() {
        let root = crate::sys::testenv::temp_dir("sddm-conf");
        assert!(!autologin_configured(&root));
        let confd = root.join("sddm.conf.d");
        std::fs::create_dir_all(&confd).unwrap();
        std::fs::write(
            confd.join("kde_settings.conf"),
            b"[Autologin]\nSession=hyprland\nUser=\n",
        )
        .unwrap();
        assert!(!autologin_configured(&root));
        std::fs::write(confd.join("autologin.conf"), b"[Autologin]\nUser=nero\n").unwrap();
        assert!(autologin_configured(&root));
    }

    #[test]
    fn autologin_ignores_other_sections() {
        let root = crate::sys::testenv::temp_dir("sddm-conf2");
        std::fs::write(root.join("sddm.conf"), b"[General]\nUser=nero\n").unwrap();
        assert!(!autologin_configured(&root));
    }

    #[test]
    fn status_mode_inference() {
        let _lock = crate::sys::testenv::env_lock();
        let (_data, _cfg, pam, _guard) = sandbox(ARCH_SDDM);
        let st = gather_status();
        assert_eq!(
            (st.mode.as_str(), st.mode_source.as_str()),
            (MODE_NEVER_ASK, "inferred")
        );
        assert!(!st.pam_present);

        let (wired, _) = super::super::pam::apply_pam_text(ARCH_SDDM, true);
        std::fs::write(&pam, &wired).unwrap();
        let st = gather_status();
        assert_eq!(st.mode, MODE_UNLOCK_ON_LOGIN);
        assert!(st.pam_present);

        super::super::write_config(MODE_NEVER_ASK).unwrap();
        let st = gather_status();
        assert_eq!(
            (st.mode.as_str(), st.mode_source.as_str()),
            (MODE_NEVER_ASK, "configured")
        );
    }

    #[test]
    fn status_encrypted_caveat_notes() {
        let _lock = crate::sys::testenv::env_lock();
        let (data, _cfg, _pam, _guard) = sandbox(ARCH_SDDM);
        let mut body = ENCRYPTED_MAGIC.to_vec();
        body.push(0);
        std::fs::write(data.join("keyrings/login.keyring"), &body).unwrap();
        super::super::write_config(MODE_UNLOCK_ON_LOGIN).unwrap();
        let st = gather_status();
        assert!(
            !st.notes.is_empty(),
            "encrypted default under unlock-on-login must carry the caveat"
        );
        let _ = std::io::stdout().flush();
    }
}
