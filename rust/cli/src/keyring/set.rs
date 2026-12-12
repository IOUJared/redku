//! Mode switching, mirroring Go's `internal/keyring/set.go`:
//! point the default keyring, create/convert/reset keyrings
//! through the daemon, record the mode, then converge the PAM
//! stack (escalating through pkexec when needed).

use std::path::PathBuf;

use super::dbus::SecretOps;
use super::pam::{
    apply_pam_file, apply_pam_text, pam_file_path, pam_writable, valid_mode, MODE_ASK,
    MODE_NEVER_ASK, MODE_UNLOCK_ON_LOGIN,
};
use super::probe::{
    default_keyring_name, keyring_file, probe_format, FMT_ABSENT, FMT_ENCRYPTED, FMT_PLAINTEXT,
};

/// One `redku keyring set` invocation.
#[derive(Debug, Clone, Default)]
pub struct SetOpts {
    pub mode: String,
    pub convert: bool,
    pub reset: bool,
    /// Parsed for parity; Go records it but never branches on it
    /// (passwords always come from stdin).
    pub stdin: bool,
}

pub fn run_set(args: &[String]) -> Result<(), String> {
    let mut passwords = std::io::stdin().lock();
    run_set_with(args, &super::dbus::LiveSecretOps, &mut passwords)
}

pub fn run_set_with(
    args: &[String],
    ops: &dyn SecretOps,
    passwords: &mut dyn std::io::BufRead,
) -> Result<(), String> {
    let opts = parse_set_args(args)?;
    match opts.mode.as_str() {
        MODE_UNLOCK_ON_LOGIN => set_unlock_on_login(&opts, ops, passwords)?,
        MODE_NEVER_ASK => set_never_ask(&opts, ops, passwords)?,
        MODE_ASK => {}
        _ => unreachable!("parse_set_args validates the mode"),
    }
    super::write_config(&opts.mode).map_err(|err| redku_i18n::tf("record mode: %v", &[&err]))?;
    apply_pam_half(&opts.mode).map_err(|err| redku_i18n::tf("wire PAM: %v", &[&err]))?;
    println!(
        "{}",
        redku_i18n::tf("keyring mode set to %s", &[&opts.mode])
    );
    Ok(())
}

const SET_USAGE: &str =
    "usage: redku keyring set <unlock-on-login|never-ask|ask> [--convert|--reset] [--password-stdin]";

fn parse_set_args(args: &[String]) -> Result<SetOpts, String> {
    let mut opts = SetOpts::default();
    for a in args {
        match a.as_str() {
            "--convert" => opts.convert = true,
            "--reset" => opts.reset = true,
            "--password-stdin" => opts.stdin = true,
            _ => {
                if a.starts_with('-') || !opts.mode.is_empty() || !valid_mode(a) {
                    return Err(redku_i18n::t(SET_USAGE).to_string());
                }
                opts.mode = a.clone();
            }
        }
    }
    if opts.mode.is_empty() {
        return Err(redku_i18n::t(SET_USAGE).to_string());
    }
    if opts.convert && opts.reset {
        return Err(redku_i18n::t("--convert and --reset are mutually exclusive").to_string());
    }
    Ok(opts)
}

fn set_unlock_on_login(
    opts: &SetOpts,
    ops: &dyn SecretOps,
    passwords: &mut dyn std::io::BufRead,
) -> Result<(), String> {
    let (prev, changed) = point_default_at("login")
        .map_err(|err| redku_i18n::tf("point default keyring at login: %v", &[&err]))?;
    if changed {
        println!(
            "{}",
            redku_i18n::tf(
                "backup: previous default pointer was %q (saved to keyrings/default.redku-bak)",
                &[&prev.trim()]
            )
        );
    }
    match probe_format(&keyring_file("login")) {
        FMT_ABSENT => {
            println!(
                "{}",
                redku_i18n::t("login keyring absent; PAM will create it at your next login")
            );
        }
        FMT_PLAINTEXT => {
            println!(
                "{}",
                redku_i18n::t("login keyring is blank; it is already unlocked")
            );
        }
        FMT_ENCRYPTED => {
            if opts.reset {
                reset_keyrings(&["login"])?;
            } else if opts.convert {
                let (old, new_pw) = read_two_passwords(passwords)?;
                ops.change_password("login", &old, &new_pw)
                    .map_err(|err| redku_i18n::tf("convert login keyring: %v", &[&err]))?;
                println!(
                    "{}",
                    redku_i18n::t("login keyring re-keyed to the supplied password")
                );
            } else {
                println!(
                    "{}",
                    redku_i18n::t(
                        "login keyring is password-protected; it will unlock silently at next login only if that password is your login password (re-run with --convert to change it, or --reset to start fresh)"
                    )
                );
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn set_never_ask(
    opts: &SetOpts,
    ops: &dyn SecretOps,
    passwords: &mut dyn std::io::BufRead,
) -> Result<(), String> {
    let name = default_keyring_name();
    match probe_format(&keyring_file(&name)) {
        FMT_ABSENT => {
            ops.create_blank(&name)
                .map_err(|err| redku_i18n::tf("create blank %q keyring: %v", &[&name, &err]))?;
            println!(
                "{}",
                redku_i18n::tf(
                    "created a blank %q keyring (no password, never prompts)",
                    &[&name]
                )
            );
        }
        FMT_PLAINTEXT => {
            println!(
                "{}",
                redku_i18n::tf("%q keyring is already blank", &[&name])
            );
        }
        FMT_ENCRYPTED => {
            if opts.reset {
                reset_keyrings(&[&name])?;
                ops.create_blank(&name)
                    .map_err(|err| redku_i18n::tf("create blank %q keyring: %v", &[&name, &err]))?;
                point_default_at(&name).map_err(|err| {
                    redku_i18n::tf("point default keyring at %q: %v", &[&name, &err])
                })?;
                println!(
                    "{}",
                    redku_i18n::tf(
                        "started fresh: blank %q keyring, old one backed up",
                        &[&name]
                    )
                );
            } else if opts.convert {
                let old = read_one_password(passwords)?;
                ops.change_password(&name, &old, "").map_err(|err| {
                    redku_i18n::tf("convert %q keyring to blank: %v", &[&name, &err])
                })?;
                println!(
                    "{}",
                    redku_i18n::tf("%q keyring converted to blank", &[&name])
                );
            } else {
                return Err(redku_i18n::tf(
                    "the %q keyring is password-protected; never-ask needs it blank -- re-run with --convert (supply its current password) or --reset (backs it up and starts fresh)",
                    &[&name],
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Writes keyrings/default = name, backing up any previous
/// pointer to default.redku-bak. Returns the previous content
/// and whether it changed.
pub fn point_default_at(name: &str) -> Result<(String, bool), String> {
    let dir = super::probe::keyrings_dir();
    let path = dir.join("default");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    if old.trim() == name {
        return Ok((old, false));
    }
    write_dir_private(&dir)?;
    if !old.is_empty() {
        let bak = PathBuf::from(format!("{}.redku-bak", path.to_string_lossy()));
        write_file_mode(&bak, old.as_bytes(), 0o600)?;
    }
    write_file_mode(&path, format!("{name}\n").as_bytes(), 0o600)?;
    Ok((old, true))
}

fn write_dir_private(dir: &std::path::Path) -> Result<(), String> {
    let existed = dir.exists();
    std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    if !existed {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn write_file_mode(path: &std::path::Path, body: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    let mut file = options.open(path).map_err(|err| err.to_string())?;
    file.write_all(body).map_err(|err| err.to_string())
}

/// Moves the named keyring files into keyrings/backup-<ts>/ so the
/// daemon (or a fresh create) starts clean. Never deletes.
pub fn reset_keyrings(names: &[&str]) -> Result<(), String> {
    let dir = super::probe::keyrings_dir();
    let backup = dir.join(format!("backup-{}", timestamp_now()));
    write_dir_private(&backup)?;
    for name in names {
        let src = keyring_file(name);
        if !crate::sys::exists(&src.to_string_lossy()) {
            continue;
        }
        std::fs::rename(&src, backup.join(format!("{name}.keyring")))
            .map_err(|err| redku_i18n::tf("back up %q keyring: %v", &[name, &err.to_string()]))?;
    }
    println!(
        "{}",
        redku_i18n::tf(
            "backup: moved keyring files to %s",
            &[&backup.to_string_lossy().into_owned()]
        )
    );
    Ok(())
}

/// Go's `time.Now().Format("20060102-150405")` in local time.
fn timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as libc::time_t)
        .unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: tm is a valid out-param; localtime_r has no other preconditions.
    unsafe {
        libc::localtime_r(&secs, &mut tm);
    }
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// Converges the SDDM PAM stack for mode. Skips silently when the
/// stack already matches, applies in place on the test path
/// (REDKU_PAM_FILE set and writable), otherwise re-runs the
/// privileged half under pkexec.
fn apply_pam_half(mode: &str) -> Result<(), String> {
    let path = pam_file_path();
    let want = mode == MODE_UNLOCK_ON_LOGIN;
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let (out, missing) = apply_pam_text(&raw, want);
        if missing.is_empty() && out == raw {
            return Ok(());
        }
    }
    if std::env::var_os("REDKU_PAM_FILE").is_some_and(|v| !v.is_empty()) && pam_writable(&path) {
        return apply_pam_file(&path, mode);
    }
    escalate_apply_pam(mode)
}

/// Re-runs this binary's privileged half as root via pkexec,
/// preserving the invoking user's id.
fn escalate_apply_pam(mode: &str) -> Result<(), String> {
    let exe = self_exe();
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let mut cmd = std::process::Command::new("pkexec");
    cmd.args([
        "env",
        &format!("PKEXEC_UID={uid}"),
        &exe,
        "keyring",
        "apply-pam",
        mode,
    ])
    .stdout(std::process::Stdio::inherit())
    .stderr(std::process::Stdio::inherit())
    .stdin(std::process::Stdio::inherit());
    let status = cmd.status().map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {code}"),
            None => "signal terminated".to_string(),
        })
    }
}

pub fn self_exe() -> String {
    match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(_) => "redku".to_string(),
    }
}

fn read_password_line(passwords: &mut dyn std::io::BufRead) -> Option<String> {
    let mut line = String::new();
    match passwords.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// A single password line from stdin (the current keyring
/// password), never from argv.
pub fn read_one_password(passwords: &mut dyn std::io::BufRead) -> Result<String, String> {
    read_password_line(passwords)
        .ok_or_else(|| redku_i18n::t("expected the current keyring password on stdin").to_string())
}

/// The current password then the new one, each on its own line.
pub fn read_two_passwords(
    passwords: &mut dyn std::io::BufRead,
) -> Result<(String, String), String> {
    let old = read_password_line(passwords).ok_or_else(|| {
        redku_i18n::t("expected the current keyring password on stdin (line 1)").to_string()
    })?;
    let new_pw = read_password_line(passwords).ok_or_else(|| {
        redku_i18n::t("expected the new keyring password on stdin (line 2)").to_string()
    })?;
    Ok((old, new_pw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::probe::{keyring_file, ENCRYPTED_MAGIC};
    use std::cell::RefCell;
    use std::io::Cursor;

    #[derive(Default)]
    struct FakeOps {
        created: RefCell<Vec<String>>,
        changed: RefCell<Vec<(String, String, String)>>,
    }

    impl SecretOps for FakeOps {
        fn create_blank(&self, name: &str) -> Result<(), String> {
            self.created.borrow_mut().push(name.to_string());
            std::fs::write(keyring_file(name), b"[keyring]\n").map_err(|e| e.to_string())
        }
        fn change_password(&self, name: &str, old: &str, new_pw: &str) -> Result<(), String> {
            self.changed
                .borrow_mut()
                .push((name.into(), old.into(), new_pw.into()));
            let mut body = Vec::new();
            if !new_pw.is_empty() {
                body.extend_from_slice(ENCRYPTED_MAGIC);
                body.push(0);
            } else {
                body.extend_from_slice(b"[keyring]\n");
            }
            std::fs::write(keyring_file(name), &body).map_err(|e| e.to_string())
        }
    }

    const ARCH_SDDM: &str = "#%PAM-1.0\n\nauth        include     system-login\n\naccount     include     system-login\n\npassword    include     system-login\n\nsession     include     system-login\n";

    struct Sandbox {
        pam: PathBuf,
        _guard: crate::sys::testenv::EnvGuard,
    }

    fn sandbox(pam_body: &str) -> Sandbox {
        let data = crate::sys::testenv::temp_dir("keyring-set-data");
        let cfg = crate::sys::testenv::temp_dir("keyring-set-cfg");
        let conf_root = crate::sys::testenv::temp_dir("keyring-set-conf");
        std::fs::create_dir_all(data.join("keyrings")).unwrap();
        let pam = crate::sys::testenv::temp_dir("keyring-set-pam").join("sddm");
        std::fs::write(&pam, pam_body).unwrap();
        let guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_SDDM_CONF_ROOT", &conf_root.to_string_lossy()),
            ("REDKU_PAM_FILE", &pam.to_string_lossy()),
        ]);
        Sandbox { pam, _guard: guard }
    }

    fn seed_default(name: &str) {
        std::fs::write(
            super::super::probe::keyrings_dir().join("default"),
            format!("{name}\n"),
        )
        .unwrap();
    }

    fn write_keyring_fixture(name: &str, encrypted: bool) {
        let body: Vec<u8> = if encrypted {
            let mut b = ENCRYPTED_MAGIC.to_vec();
            b.push(0);
            b
        } else {
            b"[keyring]\n".to_vec()
        };
        std::fs::write(keyring_file(name), &body).unwrap();
    }

    fn empty_stdin() -> Cursor<Vec<u8>> {
        Cursor::new(Vec::new())
    }

    #[test]
    fn set_ask_config_only() {
        let _lock = crate::sys::testenv::env_lock();
        let sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        apply_pam_file(&sb.pam.to_string_lossy(), MODE_UNLOCK_ON_LOGIN).unwrap();
        run_set_with(&[MODE_ASK.into()], &fake, &mut empty_stdin()).unwrap();
        assert_eq!(super::super::read_config(), (MODE_ASK.to_string(), true));
        let got = std::fs::read_to_string(&sb.pam).unwrap();
        assert!(
            !super::super::pam::pam_present(&got),
            "ask must strip:\n{got}"
        );
    }

    #[test]
    fn set_never_ask_creates_blank_when_absent() {
        let _lock = crate::sys::testenv::env_lock();
        let _sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        run_set_with(&[MODE_NEVER_ASK.into()], &fake, &mut empty_stdin()).unwrap();
        assert_eq!(*fake.created.borrow(), vec!["login".to_string()]);
        assert_eq!(super::super::read_config().0, MODE_NEVER_ASK);
    }

    #[test]
    fn set_never_ask_blocked_when_encrypted() {
        let _lock = crate::sys::testenv::env_lock();
        let _sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        seed_default("Default_Keyring");
        write_keyring_fixture("Default_Keyring", true);
        assert!(run_set_with(&[MODE_NEVER_ASK.into()], &fake, &mut empty_stdin()).is_err());
        assert!(
            !super::super::read_config().1,
            "blocked set must not record the mode"
        );
    }

    #[test]
    fn set_never_ask_convert() {
        let _lock = crate::sys::testenv::env_lock();
        let _sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        seed_default("Default_Keyring");
        write_keyring_fixture("Default_Keyring", true);
        let mut stdin = Cursor::new(b"oldpw\n".to_vec());
        run_set_with(
            &[
                MODE_NEVER_ASK.into(),
                "--convert".into(),
                "--password-stdin".into(),
            ],
            &fake,
            &mut stdin,
        )
        .unwrap();
        assert_eq!(
            *fake.changed.borrow(),
            vec![("Default_Keyring".into(), "oldpw".into(), "".into())]
        );
    }

    #[test]
    fn set_never_ask_reset() {
        let _lock = crate::sys::testenv::env_lock();
        let _sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        seed_default("Default_Keyring");
        write_keyring_fixture("Default_Keyring", true);
        run_set_with(
            &[MODE_NEVER_ASK.into(), "--reset".into()],
            &fake,
            &mut empty_stdin(),
        )
        .unwrap();
        let backups: Vec<_> = std::fs::read_dir(super::super::probe::keyrings_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("backup-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(backups[0].path().join("Default_Keyring.keyring").exists());
        assert_eq!(fake.created.borrow().len(), 1);
        assert_eq!(
            probe_format(&keyring_file("Default_Keyring")),
            FMT_PLAINTEXT
        );
    }

    #[test]
    fn set_unlock_on_login_points_default_and_wires() {
        let _lock = crate::sys::testenv::env_lock();
        let sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        seed_default("Default_Keyring");
        run_set_with(&[MODE_UNLOCK_ON_LOGIN.into()], &fake, &mut empty_stdin()).unwrap();
        assert_eq!(default_keyring_name(), "login");
        let bak =
            std::fs::read_to_string(super::super::probe::keyrings_dir().join("default.redku-bak"))
                .unwrap();
        assert_eq!(bak.trim(), "Default_Keyring");
        let got = std::fs::read_to_string(&sb.pam).unwrap();
        assert!(super::super::pam::pam_has_keyring(&got, "auth"));
        assert!(super::super::pam::pam_has_keyring(&got, "session"));
    }

    #[test]
    fn set_unlock_on_login_encrypted_no_flag_succeeds() {
        let _lock = crate::sys::testenv::env_lock();
        let _sb = sandbox(ARCH_SDDM);
        let fake = FakeOps::default();
        write_keyring_fixture("login", true);
        run_set_with(&[MODE_UNLOCK_ON_LOGIN.into()], &fake, &mut empty_stdin()).unwrap();
        assert!(fake.changed.borrow().is_empty() && fake.created.borrow().is_empty());
        assert_eq!(super::super::read_config().0, MODE_UNLOCK_ON_LOGIN);
    }

    #[test]
    fn parse_set_args_rejects_bad_input() {
        assert!(parse_set_args(&[]).is_err());
        assert!(parse_set_args(&["bogus".into()]).is_err());
        assert!(parse_set_args(&["--convert".into(), "--reset".into(), MODE_ASK.into()]).is_err());
    }
}
