//! The u2f_keys auth file, mirroring Go's
//! `internal/securitykey/authfile.go`: other users' lines and
//! non-credential lines are preserved verbatim; only the current
//! user's credentials are managed.

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AuthFile {
    other: Vec<String>,
    pub creds: Vec<String>,
}

pub fn current_user() -> String {
    for key in ["USER", "USERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return value.to_string();
            }
        }
    }
    "traveler".to_string()
}

/// Parses one auth line into (user, credentials).
fn parse_user_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') || !line.contains(':') {
        return None;
    }
    let mut parts = line.split(':');
    let user = parts.next()?.trim();
    if user.is_empty() {
        return None;
    }
    let creds: Vec<String> = parts
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    Some((user.to_string(), creds))
}

pub fn load_auth_file() -> Result<AuthFile, String> {
    let raw = match std::fs::read(super::auth_file_path()) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(AuthFile::default()),
        Err(err) => return Err(err.to_string()),
    };
    let text = String::from_utf8_lossy(&raw).replace("\r\n", "\n");
    let user = current_user();
    let mut out = AuthFile::default();
    for line in text.split('\n') {
        match parse_user_line(line) {
            Some((u, creds)) if u == user => {
                for cred in creds {
                    if !out.creds.contains(&cred) {
                        out.creds.push(cred);
                    }
                }
            }
            _ => {
                if !line.trim().is_empty() {
                    out.other.push(line.trim().to_string());
                }
            }
        }
    }
    Ok(out)
}

pub fn write_auth_file(auth: &AuthFile) -> Result<(), String> {
    let path = super::auth_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut lines = auth.other.clone();
    if !auth.creds.is_empty() {
        lines.push(format!("{}:{}", current_user(), auth.creds.join(":")));
    }
    let mut content = lines.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    let tmp = format!("{}.redku-tmp", path.to_string_lossy());
    write_mode(&tmp, content.as_bytes(), 0o600)?;
    std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
}

fn write_mode(path: &str, body: &[u8], mode: u32) -> Result<(), String> {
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

pub fn contains_cred(creds: &[String], want: &str) -> bool {
    creds.iter().any(|cred| cred == want)
}

pub fn remove_credential(id: &str) -> Result<usize, String> {
    let mut auth = load_auth_file()?;
    if auth.creds.is_empty() {
        return Err(redku_i18n::tf(
            "no enrolled security keys for %s",
            &[&current_user()],
        ));
    }
    if id == "all" {
        auth.creds = Vec::new();
        write_auth_file(&auth)?;
        return Ok(0);
    }
    let n: i64 = id.parse().unwrap_or(0);
    if n < 1 || n as usize > auth.creds.len() {
        return Err(redku_i18n::tf(
            "credential id must be 1..%d or 'all'",
            &[&auth.creds.len()],
        ));
    }
    auth.creds.remove((n - 1) as usize);
    let left = auth.creds.len();
    write_auth_file(&auth)?;
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_user_line_cases() {
        assert_eq!(
            parse_user_line("jared:cred1:cred2"),
            Some(("jared".to_string(), vec!["cred1".into(), "cred2".into()]))
        );
        assert_eq!(parse_user_line("# comment"), None);
        assert_eq!(parse_user_line(""), None);
        assert_eq!(parse_user_line("no-colon-here"), None);
        assert_eq!(parse_user_line(":cred"), None);
        assert_eq!(
            parse_user_line(" jared : cred1 : cred2 "),
            Some(("jared".to_string(), vec!["cred1".into(), "cred2".into()]))
        );
    }

    #[test]
    fn load_merges_only_current_user() {
        let _lock = crate::sys::testenv::env_lock();
        let dir = crate::sys::testenv::temp_dir("u2f-authfile");
        let path = dir.join("u2f_keys");
        std::fs::write(
            &path,
            "# header\nother:othercred\njared:cred1\njared:cred2:cred1\n",
        )
        .unwrap();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_SECURITY_KEY_AUTHFILE", &path.to_string_lossy()),
            ("USER", "jared"),
        ]);
        let auth = load_auth_file().unwrap();
        assert_eq!(auth.creds, vec!["cred1", "cred2"]);
        assert_eq!(auth.other.len(), 2);

        // Round-trip preserves other lines verbatim.
        write_auth_file(&auth).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("other:othercred"), "{raw}");
        assert!(raw.contains("jared:cred1:cred2"), "{raw}");
    }

    #[test]
    fn remove_by_id_and_all() {
        let _lock = crate::sys::testenv::env_lock();
        let dir = crate::sys::testenv::temp_dir("u2f-remove");
        let path = dir.join("u2f_keys");
        std::fs::write(&path, "jared:c1:c2:c3\n").unwrap();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_SECURITY_KEY_AUTHFILE", &path.to_string_lossy()),
            ("USER", "jared"),
        ]);
        assert_eq!(remove_credential("2").unwrap(), 2);
        assert_eq!(load_auth_file().unwrap().creds, vec!["c1", "c3"]);
        assert!(remove_credential("9").is_err());
        assert!(remove_credential("nope").is_err());
        assert_eq!(remove_credential("all").unwrap(), 0);
        assert!(remove_credential("all").is_err(), "empty after all");
    }
}
