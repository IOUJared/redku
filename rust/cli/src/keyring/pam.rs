//! The SDDM PAM stack convergence, mirroring Go's
//! `internal/keyring/pam.go`: the pam_gnome_keyring lines that
//! make unlock-on-login work, inserted after the system-login
//! includes, stripped for the other modes, and duplicate-healing
//! for lines an older Redku wrote beside the stack's own.

use std::io::Write as _;
use std::path::Path;

pub const MODE_UNLOCK_ON_LOGIN: &str = "unlock-on-login";
pub const MODE_NEVER_ASK: &str = "never-ask";
pub const MODE_ASK: &str = "ask";

const PAM_AUTH_LINE: &str = "auth optional pam_gnome_keyring.so";
const PAM_SESSION_LINE: &str = "session optional pam_gnome_keyring.so auto_start";

/// The SDDM PAM stack, or the `$REDKU_PAM_FILE` fixture override.
pub fn pam_file_path() -> String {
    match std::env::var("REDKU_PAM_FILE") {
        Ok(p) if !p.is_empty() => p,
        _ => "/etc/pam.d/sddm".to_string(),
    }
}

/// (kind, dashed, ok) for one PAM line naming pam_gnome_keyring.so.
fn pam_keyring_line(line: &str) -> Option<(&'static str, bool)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() < 3 {
        return None;
    }
    let kind = fields[0].strip_prefix('-').unwrap_or(fields[0]);
    if kind != "auth" && kind != "session" {
        return None;
    }
    let dashed = fields[0].starts_with('-');
    for field in &fields[1..] {
        let base = field.rsplit('/').next().unwrap_or(field);
        if base == "pam_gnome_keyring.so" {
            return Some((if kind == "auth" { "auth" } else { "session" }, dashed));
        }
    }
    None
}

pub fn pam_keyring_counts(content: &str) -> (usize, usize) {
    let (mut auth, mut session) = (0, 0);
    for line in content.split('\n') {
        match pam_keyring_line(line) {
            Some(("auth", _)) => auth += 1,
            Some(("session", _)) => session += 1,
            _ => {}
        }
    }
    (auth, session)
}

pub fn pam_has_keyring(content: &str, kind: &str) -> bool {
    let (auth, session) = pam_keyring_counts(content);
    match kind {
        "auth" => auth > 0,
        "session" => session > 0,
        _ => false,
    }
}

pub fn pam_present(content: &str) -> bool {
    let (auth, session) = pam_keyring_counts(content);
    auth > 0 || session > 0
}

pub fn pam_wired(content: &str) -> bool {
    let (auth, session) = pam_keyring_counts(content);
    auth > 0 && session > 0
}

pub fn pam_has_duplicates(content: &str) -> bool {
    let (auth, session) = pam_keyring_counts(content);
    auth > 1 || session > 1
}

/// Puts `line` immediately after the `<kind> include system-login`
/// anchor. A missing anchor leaves the content untouched.
fn insert_after_include(content: &str, kind: &str, line: &str) -> (String, bool) {
    let lines: Vec<&str> = content.split('\n').collect();
    for (i, l) in lines.iter().enumerate() {
        let fields: Vec<&str> = l.split_whitespace().collect();
        if fields.len() >= 3
            && fields[0] == kind
            && fields[1] == "include"
            && fields[2] == "system-login"
        {
            let mut out: Vec<&str> = lines[..=i].to_vec();
            out.push(line);
            out.extend_from_slice(&lines[i + 1..]);
            return (out.join("\n"), true);
        }
    }
    (content.to_string(), false)
}

fn strip_keyring(content: &str) -> String {
    content
        .split('\n')
        .filter(|line| pam_keyring_line(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}

fn dedupe_keyring(content: &str) -> String {
    let lines: Vec<&str> = content.split('\n').collect();
    let mut keep: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    let mut dashed: std::collections::HashMap<&str, bool> = std::collections::HashMap::new();
    for (i, line) in lines.iter().enumerate() {
        if let Some((kind, is_dashed)) = pam_keyring_line(line) {
            let replace = match keep.get(kind) {
                None => true,
                Some(_) => is_dashed && !dashed.get(kind).copied().unwrap_or(false),
            };
            if replace {
                keep.insert(kind, i);
                dashed.insert(kind, is_dashed);
            }
        }
    }
    lines
        .iter()
        .enumerate()
        .filter(|(i, line)| match pam_keyring_line(line) {
            Some((kind, _)) => keep.get(kind) == Some(i),
            None => true,
        })
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn pam_parsable(content: &str) -> bool {
    for line in content.split('\n') {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() || fields[0].starts_with('#') {
            continue;
        }
        if fields[0].starts_with("@include") {
            if fields.len() != 2 {
                return false;
            }
            continue;
        }
        let kind = fields[0].strip_prefix('-').unwrap_or(fields[0]);
        match kind {
            "auth" | "account" | "password" | "session" => {
                if fields.len() < 3 {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn collapse_fields(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Only the bare lines older setups added beside the stack's own
/// ones go, and only when that is exactly what apply-pam would
/// write: others are the user's to adjudicate.
pub fn pam_heal_duplicates(content: &str) -> Option<String> {
    if !pam_has_duplicates(content) || !pam_parsable(content) {
        return None;
    }
    let ours = [
        ("auth", collapse_fields(PAM_AUTH_LINE)),
        ("session", collapse_fields(PAM_SESSION_LINE)),
    ];
    let lines: Vec<&str> = content.split('\n').collect();
    let mut drop: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (kind, ours_line) in &ours {
        let mut mine: Vec<usize> = Vec::new();
        let mut theirs: Vec<usize> = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if let Some((k, _)) = pam_keyring_line(line) {
                if k != *kind {
                    continue;
                }
                if &collapse_fields(line) == ours_line {
                    mine.push(i);
                } else {
                    theirs.push(i);
                }
            }
        }
        match (theirs.len(), mine.len()) {
            (n, _) if n > 1 => return None,
            (0, n) if n > 0 => drop.extend(&mine[1..]),
            _ => drop.extend(&mine),
        }
    }
    let out = lines
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(i))
        .map(|(_, line)| *line)
        .collect::<Vec<_>>()
        .join("\n");
    let (want, missing) = apply_pam_text(content, true);
    if !missing.is_empty() || want != out {
        return None;
    }
    Some(out)
}

/// Converges the stack for `want` (unlock-on-login wants the lines
/// present, the other modes want them stripped). Idempotent.
/// `missing` reports absent insert anchors.
pub fn apply_pam_text(content: &str, want: bool) -> (String, Vec<&'static str>) {
    if !want {
        return (strip_keyring(content), Vec::new());
    }
    let mut out = dedupe_keyring(content);
    let mut missing: Vec<&'static str> = Vec::new();
    if !pam_has_keyring(&out, "auth") {
        let (next, ok) = insert_after_include(&out, "auth", PAM_AUTH_LINE);
        out = next;
        if !ok {
            missing.push("auth include system-login");
        }
    }
    if !pam_has_keyring(&out, "session") {
        let (next, ok) = insert_after_include(&out, "session", PAM_SESSION_LINE);
        out = next;
        if !ok {
            missing.push("session include system-login");
        }
    }
    (out, missing)
}

/// Reads the PAM file at `path`, converges it for `mode`, and
/// writes it back only when the content actually changes.
pub fn apply_pam_file(path: &str, mode: &str) -> Result<(), String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| redku_i18n::tf("read %s: %v", &[&path, &err.to_string()]))?;
    let want = mode == MODE_UNLOCK_ON_LOGIN;
    let (out, missing) = apply_pam_text(&raw, want);
    if !missing.is_empty() {
        return Err(redku_i18n::tf(
            "%s has no %s anchor to wire pam_gnome_keyring after",
            &[&path, &missing.join(" / ")],
        ));
    }
    if out == raw {
        return Ok(());
    }
    let info = std::fs::metadata(path).map_err(|err| err.to_string())?;
    // tmp+rename in the same directory: a crash mid-write must
    // never leave a truncated PAM stack behind.
    let dir = Path::new(path).parent().unwrap_or(Path::new("."));
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = dir.join(format!(
        ".redku-pam-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let write = (|| -> Result<(), String> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
            options.mode(info.permissions().mode() & 0o7777);
        }
        let mut file = options.open(&tmp).map_err(|err| err.to_string())?;
        file.write_all(out.as_bytes())
            .map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(())
}

/// Whether the current process can write `path` in place.
pub fn pam_writable(path: &str) -> bool {
    std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

/// The privileged half: converge the SDDM stack for a mode.
pub fn run_apply_pam(args: &[String]) -> Result<(), String> {
    if args.len() != 1 || !valid_mode(&args[0]) {
        return Err(redku_i18n::t(
            "usage: redku keyring apply-pam <unlock-on-login|never-ask|ask>",
        )
        .to_string());
    }
    let path = pam_file_path();
    if !crate::sys::exists(&path) {
        return Err(redku_i18n::tf("%s not present; nothing to wire", &[&path]));
    }
    if !pam_writable(&path) {
        return Err(redku_i18n::tf(
            "%s is not writable (run via pkexec/root)",
            &[&path],
        ));
    }
    apply_pam_file(&path, &args[0])
}

pub(crate) fn valid_mode(mode: &str) -> bool {
    matches!(mode, MODE_UNLOCK_ON_LOGIN | MODE_NEVER_ASK | MODE_ASK)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCH_SDDM: &str = "#%PAM-1.0\n\nauth        include     system-login\n-auth       optional    pam_kwallet5.so\n\naccount     include     system-login\n\npassword    include     system-login\n\nsession     optional    pam_keyinit.so          force revoke\nsession     include     system-login\n-session    optional    pam_kwallet5.so         auto_start\n";

    #[test]
    fn pam_has_keyring_accepts_plain_and_dash_types() {
        for (content, kind) in [
            (
                "  auth\toptional\tpam_gnome_keyring.so try_first_pass",
                "auth",
            ),
            (
                "-auth [success=1 default=ignore] /usr/lib/security/pam_gnome_keyring.so ignored",
                "auth",
            ),
            (
                "session optional pam_gnome_keyring.so auto_start only_if=login",
                "session",
            ),
            (
                "\t-session\toptional\tpam_gnome_keyring.so\tauto_start",
                "session",
            ),
        ] {
            assert!(pam_has_keyring(content, kind), "{content:?} as {kind}");
        }
    }

    #[test]
    fn apply_pam_text_insert() {
        let (out, missing) = apply_pam_text(ARCH_SDDM, true);
        assert!(missing.is_empty(), "{missing:?}");
        assert!(pam_has_keyring(&out, "auth") && pam_has_keyring(&out, "session"));
        let lines: Vec<&str> = out.split('\n').collect();
        for (i, l) in lines.iter().enumerate() {
            if l.starts_with("auth") && l.contains("system-login") {
                assert_eq!(lines[i + 1], PAM_AUTH_LINE);
            }
            if l.starts_with("session") && l.contains("system-login") {
                assert_eq!(lines[i + 1], PAM_SESSION_LINE);
            }
        }
        assert!(out.contains("-auth       optional    pam_kwallet5.so"));
        assert!(out.contains("session     optional    pam_keyinit.so          force revoke"));
    }

    #[test]
    fn apply_pam_text_idempotent() {
        let (once, _) = apply_pam_text(ARCH_SDDM, true);
        let (twice, _) = apply_pam_text(&once, true);
        assert_eq!(once, twice);
        assert_eq!(twice.matches("pam_gnome_keyring.so").count(), 2);
    }

    #[test]
    fn apply_pam_text_deduplicates_and_keeps_stock_lines() {
        let duplicate = format!(
            "{ARCH_SDDM}auth optional pam_gnome_keyring.so try_first_pass\n-auth       optional    pam_gnome_keyring.so\nsession optional pam_gnome_keyring.so auto_start\n-session    optional    pam_gnome_keyring.so    auto_start\n"
        );
        let (out, missing) = apply_pam_text(&duplicate, true);
        assert!(missing.is_empty(), "{missing:?}");
        assert_eq!(out.matches("pam_gnome_keyring.so").count(), 2, "{out}");
        for stock in [
            "-auth       optional    pam_gnome_keyring.so",
            "-session    optional    pam_gnome_keyring.so    auto_start",
        ] {
            assert!(out.contains(stock), "stock line {stock:?} not kept:\n{out}");
        }
        let (again, _) = apply_pam_text(&out, true);
        assert_eq!(again, out);
    }

    #[test]
    fn pam_heal_duplicates_only_drops_setup_lines() {
        let fedora = "#%PAM-1.0\n\
            auth     [success=done ignore=ignore default=bad] pam_selinux_permit.so\n\
            auth        substack      password-auth\n\
            -auth       optional      pam_gnome_keyring.so\n\
            auth optional pam_gnome_keyring.so\n\
            session     include       password-auth\n\
            -session    optional      pam_gnome_keyring.so auto_start\n";
        let cases: Vec<(&str, String, Option<String>)> = vec![
            (
                "bracket controls parse",
                fedora.to_string(),
                Some(fedora.replace("auth optional pam_gnome_keyring.so\n", "")),
            ),
            (
                "two setup copies keep one",
                "auth include system-login\nauth optional pam_gnome_keyring.so\nauth   optional   pam_gnome_keyring.so\nsession include system-login\nsession optional pam_gnome_keyring.so auto_start\n".to_string(),
                Some(
                    "auth include system-login\nauth optional pam_gnome_keyring.so\nsession include system-login\nsession optional pam_gnome_keyring.so auto_start\n"
                        .to_string(),
                ),
            ),
            (
                "two stack lines are the user's",
                format!("{ARCH_SDDM}-auth optional pam_gnome_keyring.so\nauth sufficient pam_gnome_keyring.so\n-session optional pam_gnome_keyring.so auto_start\n"),
                None,
            ),
            (
                "unknown rule type",
                format!("{fedora}authx optional pam_foo.so\n"),
                None,
            ),
            ("no duplicates", ARCH_SDDM.to_string(), None),
        ];
        for (name, input, want) in cases {
            assert_eq!(pam_heal_duplicates(&input), want, "{name}");
        }
    }

    #[test]
    fn apply_pam_text_strip_restores_stock() {
        let (wired, _) = apply_pam_text(ARCH_SDDM, true);
        let (stripped, _) = apply_pam_text(&wired, false);
        assert!(!pam_present(&stripped));
        assert_eq!(stripped, ARCH_SDDM);
        let (again, _) = apply_pam_text(&stripped, false);
        assert_eq!(again, stripped);
    }

    #[test]
    fn apply_pam_text_strip_leaves_comments_and_arguments_alone() {
        let content = format!(
            "{ARCH_SDDM}# pam_gnome_keyring.so belongs here when login unlock is enabled\nauth optional pam_other.so remember=pam_gnome_keyring.so\n-auth optional /usr/lib/security/pam_gnome_keyring.so try_first_pass\n"
        );
        let (stripped, _) = apply_pam_text(&content, false);
        assert!(
            stripped.contains("# pam_gnome_keyring.so belongs here"),
            "{stripped}"
        );
        assert!(
            stripped.contains("remember=pam_gnome_keyring.so"),
            "{stripped}"
        );
        assert!(!pam_present(&stripped), "{stripped}");
    }

    #[test]
    fn apply_pam_text_missing_anchor() {
        let no_anchors = "#%PAM-1.0\n\naccount     include     system-login\n";
        let (out, missing) = apply_pam_text(no_anchors, true);
        assert_eq!(out, no_anchors);
        assert_eq!(missing.len(), 2, "{missing:?}");
    }

    #[test]
    fn apply_pam_file_writes_only_on_change() {
        let dir = crate::sys::testenv::temp_dir("pam-file");
        let path = dir.join("sddm");
        std::fs::write(&path, ARCH_SDDM).unwrap();
        let path_str = path.to_string_lossy().into_owned();
        apply_pam_file(&path_str, MODE_UNLOCK_ON_LOGIN).unwrap();
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        apply_pam_file(&path_str, MODE_UNLOCK_ON_LOGIN).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            mtime,
            "idempotent apply rewrote the file"
        );
        let got = std::fs::read_to_string(&path).unwrap();
        assert!(pam_has_keyring(&got, "auth") && pam_has_keyring(&got, "session"));
    }

    #[test]
    fn apply_pam_file_missing_anchor_errors() {
        let dir = crate::sys::testenv::temp_dir("pam-file-anchor");
        let path = dir.join("sddm");
        std::fs::write(&path, "#%PAM-1.0\naccount include system-login\n").unwrap();
        assert!(apply_pam_file(&path.to_string_lossy(), MODE_UNLOCK_ON_LOGIN).is_err());
    }

    #[test]
    fn run_apply_pam_honors_fixture_env() {
        let _lock = crate::sys::testenv::env_lock();
        let dir = crate::sys::testenv::temp_dir("pam-fixture");
        let path = dir.join("sddm");
        std::fs::write(&path, ARCH_SDDM).unwrap();
        let _guard =
            crate::sys::testenv::EnvGuard::set(&[("REDKU_PAM_FILE", &path.to_string_lossy())]);
        run_apply_pam(&[MODE_UNLOCK_ON_LOGIN.to_string()]).unwrap();
        run_apply_pam(&[MODE_ASK.to_string()]).unwrap();
        let got = std::fs::read_to_string(&path).unwrap();
        assert!(
            !pam_present(&got),
            "ask should have stripped the lines:\n{got}"
        );
    }
}
