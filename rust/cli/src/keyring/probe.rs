//! Keyring file probing, mirroring Go's `internal/keyring/probe.go`.

use std::path::PathBuf;

pub const FMT_ENCRYPTED: &str = "encrypted";
pub const FMT_PLAINTEXT: &str = "plaintext";
pub const FMT_ABSENT: &str = "absent";

/// The first bytes gnome-keyring writes to a password-protected
/// keyring file. A blank (unlocked) keyring is a plaintext
/// "[keyring]" INI file with no such magic.
pub const ENCRYPTED_MAGIC: &[u8] = b"GnomeKeyring\n\r\x00\n";

/// `$XDG_DATA_HOME/keyrings` (default `~/.local/share/keyrings`).
pub fn keyrings_dir() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_DATA_HOME", ".local/share")).join("keyrings")
}

/// The name the "default" alias resolves to: the content of
/// keyrings/default, or "login" when absent or empty.
pub fn default_keyring_name() -> String {
    match std::fs::read_to_string(keyrings_dir().join("default")) {
        Ok(raw) => {
            let name = raw.trim();
            if name.is_empty() {
                "login".to_string()
            } else {
                name.to_string()
            }
        }
        Err(_) => "login".to_string(),
    }
}

/// The on-disk path of a named keyring.
pub fn keyring_file(name: &str) -> PathBuf {
    keyrings_dir().join(format!("{name}.keyring"))
}

/// Classifies a keyring file by its leading bytes: absent,
/// encrypted (passworded, magic present), or plaintext (blank).
pub fn probe_format(path: &std::path::Path) -> &'static str {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return FMT_ABSENT;
    };
    let mut head = vec![0u8; ENCRYPTED_MAGIC.len()];
    let Ok(n) = file.read(&mut head) else {
        return FMT_PLAINTEXT;
    };
    if head[..n].starts_with(ENCRYPTED_MAGIC) {
        FMT_ENCRYPTED
    } else {
        FMT_PLAINTEXT
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn probe_format_cases() {
        let dir = crate::sys::testenv::temp_dir("keyring-probe");
        let path = dir.join("login.keyring");
        assert_eq!(probe_format(&path), FMT_ABSENT);
        std::fs::write(&path, b"[keyring]\n").unwrap();
        assert_eq!(probe_format(&path), FMT_PLAINTEXT);
        let mut body = ENCRYPTED_MAGIC.to_vec();
        body.push(0);
        std::fs::write(&path, &body).unwrap();
        assert_eq!(probe_format(&path), FMT_ENCRYPTED);
        // A truncated magic prefix is not the magic.
        std::fs::write(&path, &ENCRYPTED_MAGIC[..4]).unwrap();
        assert_eq!(probe_format(&path), FMT_PLAINTEXT);
    }

    #[test]
    fn default_keyring_name_cases() {
        let _lock = crate::sys::testenv::env_lock();
        let data = crate::sys::testenv::temp_dir("keyring-names");
        let _guard =
            crate::sys::testenv::EnvGuard::set(&[("XDG_DATA_HOME", &data.to_string_lossy())]);
        assert_eq!(default_keyring_name(), "login");
        let dir = keyrings_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("default"), b"Default_Keyring\n").unwrap();
        assert_eq!(default_keyring_name(), "Default_Keyring");
        std::fs::write(dir.join("default"), b"  \n").unwrap();
        assert_eq!(default_keyring_name(), "login");
        let _ = std::io::stdout().flush();
    }
}
