//! The login-shell picker: which shell the account runs, the rc loaders
//! that wire the Redku snippets into it, and the zsh prompt choice.
//! Mirrors `shellpref.go`.

use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

const BASH_LOADER: &str =
    r#"[ -r "$HOME/.config/bash/redku.bash" ] && . "$HOME/.config/bash/redku.bash""#;

// go:embed zshrc — src/../../../ryoku/hub/backend/zshrc.
const ZSH_LOADER_TEMPLATE: &str = include_str!("../../../ryoku/hub/backend/zshrc");

const ACCOUNT_SHELLS: &[(&str, &str)] = &[
    ("fish", "/usr/bin/fish"),
    ("bash", "/usr/bin/bash"),
    ("zsh", "/usr/bin/zsh"),
];

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ShellChoice {
    key: String,
    label: String,
    path: String,
    installed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ShellState {
    current: String,
    choices: Vec<ShellChoice>,
    #[serde(rename = "zshPrompt")]
    zsh_prompt: String,
}

fn validate_shell_choice(
    key: &str,
    choices: &[(&str, &str)],
    shells_file: &Path,
) -> Result<String, String> {
    let Some((_, path)) = choices.iter().find(|(candidate, _)| *candidate == key) else {
        return Err("shell must be fish, bash, or zsh".to_string());
    };
    let path = *path;
    let installed = std::fs::metadata(path)
        .map(|st| !st.is_dir() && st.mode() & 0o111 != 0)
        .unwrap_or(false);
    if !installed {
        return Err(format!("{key} is not installed"));
    }
    let body =
        std::fs::read_to_string(shells_file).map_err(|err| format!("read /etc/shells: {err}"))?;
    for line in body.split('\n') {
        if line.trim() == path {
            return Ok(path.to_string());
        }
    }
    Err(format!("{path} is not listed in /etc/shells"))
}

/// Wires the shell's Redku loader into its rc files in order. Returns
/// the files it rewrote as they were, so a caller whose next step
/// fails can put them back; a failure here already put them back.
fn ensure_shell_loaders(home: &Path, key: &str) -> Result<crate::desktop::FileSnapshot, String> {
    let files: Vec<(PathBuf, String)> = match key {
        "fish" => return Ok(crate::desktop::FileSnapshot(Vec::new())),
        "bash" => vec![
            (home.join(".bashrc"), BASH_LOADER.to_string()),
            (home.join(".bash_profile"), BASH_LOADER.to_string()),
        ],
        "zsh" => vec![(home.join(".zshrc"), ZSH_LOADER_TEMPLATE.trim().to_string())],
        other => return Err(format!("unknown shell {other:?}")),
    };
    let mut rewrote: Vec<crate::desktop::SavedFile> = Vec::new();
    for (path, line) in &files {
        // Snapshot only what gets rewritten: a refused symlink must
        // stay a symlink.
        let result = crate::desktop::snapshot_files(std::slice::from_ref(path))
            .and_then(|snap| ensure_loader_last(path, line).map(|changed| (changed, snap)));
        match result {
            Ok((true, snap)) => rewrote.extend(snap.0),
            Ok((false, _)) => {}
            Err(err) => {
                let snap = crate::desktop::FileSnapshot(rewrote);
                return match snap.restore() {
                    Ok(()) => Err(err),
                    Err(rerr) => Err(format!("{err}; restore rc files: {rerr}")),
                };
            }
        }
    }
    Ok(crate::desktop::FileSnapshot(rewrote))
}

fn ensure_loader_last(path: &Path, line: &str) -> Result<bool, String> {
    let mut old: Vec<u8> = Vec::new();
    let mut mode: u32 = 0o644;
    match std::fs::symlink_metadata(path) {
        Ok(st) => {
            if st.file_type().is_symlink() {
                return Err(format!("refusing to replace symlink {}", path.display()));
            }
            mode = st.mode() & 0o777;
            old = std::fs::read(path).map_err(|err| err.to_string())?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.to_string()),
    }

    let mut body: Vec<u8> = Vec::new();
    for part in split_after_newline(&old) {
        let stripped = part.strip_suffix(b"\n").unwrap_or(part);
        if stripped != line.as_bytes() {
            body.extend_from_slice(part);
        }
    }
    if !body.is_empty() && !body.ends_with(b"\n") {
        body.push(b'\n');
    }
    body.extend_from_slice(line.as_bytes());
    body.push(b'\n');
    if body == old {
        return Ok(false);
    }
    let tmp = tmp_sibling(path);
    if let Err(err) = write_file_with_mode(&tmp, &body, mode) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        err.to_string()
    })?;
    Ok(true)
}

fn split_after_newline(old: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, byte) in old.iter().enumerate() {
        if *byte == b'\n' {
            parts.push(&old[start..=i]);
            start = i + 1;
        }
    }
    if start < old.len() {
        parts.push(&old[start..]);
    } else if old.is_empty() {
        // Go strings.SplitAfter("", "\n") yields [""], one empty part
        // whose strip does not equal the loader, so it writes nothing.
    }
    parts
}

fn tmp_sibling(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".redku-tmp");
    PathBuf::from(tmp)
}

/// Creates/truncates `path` with `mode` on creation (the Go
/// `os.WriteFile` shape), subject to the process umask.
fn write_file_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(mode);
    let mut file = options.open(path).map_err(|err| err.to_string())?;
    file.write_all(bytes).map_err(|err| err.to_string())
}

fn shell_key(path: &str) -> String {
    for (key, candidate) in ACCOUNT_SHELLS {
        if path == *candidate {
            return key.to_string();
        }
    }
    // filepath.Base
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() {
            ".".to_string()
        } else {
            "/".to_string()
        };
    }
    match trimmed.rfind('/') {
        Some(index) => trimmed[index + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

fn zsh_prompt_path(home: &Path) -> PathBuf {
    home.join(".config").join("zsh").join("redku-prompt")
}

fn zsh_prompt(home: &Path) -> Result<String, String> {
    let body = match std::fs::read_to_string(zsh_prompt_path(home)) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok("starship".to_string());
        }
        Err(err) => return Err(err.to_string()),
    };
    let prompt = body.trim();
    if prompt == "starship" || prompt == "oh-my-zsh" {
        Ok(prompt.to_string())
    } else {
        Ok("starship".to_string())
    }
}

fn set_zsh_prompt(home: &Path, prompt: &str) -> Result<(), String> {
    if prompt != "starship" && prompt != "oh-my-zsh" {
        return Err("zsh prompt must be starship or oh-my-zsh".to_string());
    }
    let path = zsh_prompt_path(home);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let tmp = tmp_sibling(&path);
    write_file_with_mode(&tmp, format!("{prompt}\n").as_bytes(), 0o644)?;
    std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
}

fn passwd_shell(path: &Path, username: &str) -> Result<String, String> {
    let body = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
    passwd_field(&body, |parts| parts.first() == Some(&username), 6)
        .ok_or_else(|| format!("user {username} not found"))
}

/// The `index`-th colon field of the first passwd line matching `matches`.
fn passwd_field(body: &str, matches: impl Fn(&[&str]) -> bool, index: usize) -> Option<String> {
    for line in body.split('\n') {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() == 7 && matches(&parts) {
            return Some(parts[index].to_string());
        }
    }
    None
}

fn lookup_username_by_uid(uid: &str) -> Option<String> {
    let body = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_field(&body, |parts| parts.get(2) == Some(&uid), 0)
}

/// The current user's (username, home). Go's pure-Go `user.Current`
/// reads `$USER`/`$HOME`; the home falls back to the passwd entry.
fn current_user() -> Result<(String, PathBuf), String> {
    // Go's os/user.Current() resolves by uid through /etc/passwd; $HOME
    // is not consulted when the entry exists (cgo and pure builds alike).
    if let Ok(passwd) = std::fs::read_to_string("/etc/passwd") {
        if let Some(uid) = effective_uid() {
            if let Some(entry) = passwd_entry_by_uid(&passwd, uid) {
                return Ok(entry);
            }
        }
    }
    let username = std::env::var("USER").unwrap_or_default();
    if username.is_empty() {
        return Err("no current user".to_string());
    }
    let home = match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => {
            let body = std::fs::read_to_string("/etc/passwd").map_err(|err| err.to_string())?;
            let field = passwd_field(&body, |parts| parts.first() == Some(&username.as_str()), 5)
                .ok_or_else(|| format!("user {username} not found"))?;
            PathBuf::from(field)
        }
    };
    Ok((username, home))
}

fn passwd_entry_by_uid(passwd: &str, uid: u32) -> Option<(String, PathBuf)> {
    for line in passwd.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() == 7 && parts[2].parse::<u32>().ok() == Some(uid) {
            return Some((parts[0].to_string(), PathBuf::from(parts[5])));
        }
    }
    None
}

fn effective_uid() -> Option<u32> {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if let Some(effective) = fields.get(1) {
                    if let Ok(uid) = effective.parse::<u32>() {
                        return Some(uid);
                    }
                }
            }
        }
    }
    std::env::var("UID").ok().and_then(|v| v.parse().ok())
}

type SessionRunner<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

fn run_session_command(name: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(name)
        .args(args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}

fn sync_session_shell(path: &str) {
    sync_session_shell_with(path, &run_session_command);
}

fn sync_session_shell_with(path: &str, run: SessionRunner) {
    std::env::set_var("SHELL", path);
    let env_arg = format!("SHELL={path}");
    let _ = run("redku-host", &["svc", "env", &env_arg]);
    // SHELL is a persisted setting: the provider emits it into the
    // compositor's env config and a reload makes newly spawned
    // processes read it.
    persist_shell_env(path);
    let _ = crate::desktop::apply_desktop();
    let _ = run("redku", &["reload"]);
}

/// Upserts SHELL into desktop.env under the store lock.
fn persist_shell_env(path: &str) {
    let store = crate::desktop::desktop_store_path();
    let _ = crate::desktop::with_desktop_lock(|| {
        let mut ns = crate::desktop::read_json_map(&store);
        let mut d = crate::desktop::child_map(&ns, "desktop");
        let mut env: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
        if let Some(raw) = d.get("env") {
            if let Ok(decoded) = serde_json::from_value::<
                Vec<serde_json::Map<String, serde_json::Value>>,
            >(raw.clone())
            {
                env = decoded;
            }
        }
        let mut found = false;
        for entry in env.iter_mut() {
            if entry.get("key") == Some(&serde_json::Value::String("SHELL".to_string())) {
                entry.insert(
                    "value".to_string(),
                    serde_json::Value::String(path.to_string()),
                );
                found = true;
            }
        }
        if !found {
            let mut entry = serde_json::Map::new();
            entry.insert(
                "key".to_string(),
                serde_json::Value::String("SHELL".to_string()),
            );
            entry.insert(
                "value".to_string(),
                serde_json::Value::String(path.to_string()),
            );
            env.push(entry);
        }
        d.insert(
            "env".to_string(),
            serde_json::Value::Array(env.into_iter().map(serde_json::Value::Object).collect()),
        );
        ns.insert("desktop".to_string(), serde_json::Value::Object(d));
        crate::desktop::atomic_write_json(&store, &serde_json::Value::Object(ns), 0o644)
    });
}

pub fn run_shell_pref(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err("shell needs get|set".to_string());
    };
    let (username, passwd_home) = current_user()?;
    // $HOME, not passwd: a private HOME must keep every write inside it.
    let home = match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home),
        _ => passwd_home,
    };
    match action {
        "get" => {
            let path = passwd_shell(Path::new("/etc/passwd"), &username)?;
            let prompt = zsh_prompt(&home)?;
            let mut choices = Vec::new();
            for (key, candidate) in ACCOUNT_SHELLS {
                choices.push(ShellChoice {
                    key: key.to_string(),
                    label: title_word(key),
                    path: candidate.to_string(),
                    installed: std::fs::metadata(candidate).is_ok(),
                });
            }
            let state = ShellState {
                current: shell_key(&path),
                choices,
                zsh_prompt: prompt,
            };
            let body = serde_json::to_string(&state).map_err(|err| err.to_string())?;
            out.write_all(body.as_bytes())
                .and_then(|_| out.write_all(b"\n"))
                .map_err(|err| err.to_string())
        }
        "set" => {
            if args.len() != 2 {
                return Err("shell set needs fish, bash, or zsh".to_string());
            }
            let path = validate_shell_choice(&args[1], ACCOUNT_SHELLS, Path::new("/etc/shells"))?;
            // Wires the loaders, then sets the login shell as root; a
            // dismissed prompt or failed usermod puts the rc files back.
            let rewrote = ensure_shell_loaders(&home, &args[1])?;
            if let Err(err) = crate::desktop::escalate_self(&["shell", "apply", &args[1]]) {
                return match rewrote.restore() {
                    Ok(()) => Err(err),
                    Err(rerr) => Err(format!("{err}; restore rc files: {rerr}")),
                };
            }
            sync_session_shell(&path);
            Ok(())
        }
        "loaders" => {
            // The installer's login-shell step: wire the Redku rc loader
            // without the escalation and live-session sync that the Hub
            // picker does, since the installer runs from a terminal
            // before any session exists.
            if args.len() != 2 {
                return Err("shell loaders needs fish, bash, or zsh".to_string());
            }
            ensure_shell_loaders(&home, &args[1])?;
            Ok(())
        }
        "prompt" => {
            if args.len() != 2 {
                return Err("shell prompt needs starship or oh-my-zsh".to_string());
            }
            set_zsh_prompt(&home, &args[1])
        }
        "apply" => {
            if args.len() != 2 || effective_uid() != Some(0) {
                return Err("shell apply requires privileged fish, bash, or zsh".to_string());
            }
            let path = validate_shell_choice(&args[1], ACCOUNT_SHELLS, Path::new("/etc/shells"))?;
            let uid = std::env::var("PKEXEC_UID").unwrap_or_default();
            let invoking = lookup_username_by_uid(&uid).unwrap_or_default();
            if invoking.is_empty() || uid == "0" {
                return Err("cannot resolve invoking user".to_string());
            }
            let output = Command::new("usermod")
                .args(["-s", &path, &invoking])
                .output()
                .map_err(|err| format!("set login shell: {err}: "))?;
            if output.status.success() {
                return Ok(());
            }
            let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
            let detail = match output.status.code() {
                Some(code) => format!("exit status {code}"),
                None => output.status.to_string(),
            };
            Err(format!("set login shell: {detail}: {}", combined.trim()))
        }
        _ => Err("shell needs get|set".to_string()),
    }
}

/// `strings.Title` for the one-word lowercase shell keys.
fn title_word(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvGuard {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> EnvGuard {
            let mut saved = Vec::new();
            for (key, value) in vars {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvGuard { saved }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn ensure_shell_loaders_preserves_user_content() {
        let home = crate::test_support::TempDir::new("shellpref-home");
        let bashrc = home.path().join(".bashrc");
        let profile = home.path().join(".bash_profile");
        std::fs::write(&bashrc, b"alias mine='yes'\n").unwrap();
        std::fs::write(&profile, b"export MINE=1\n").unwrap();
        // Modes the Go test sets (0o640 / 0o600) must survive.
        std::fs::set_permissions(&bashrc, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::fs::set_permissions(&profile, std::fs::Permissions::from_mode(0o600)).unwrap();

        let changed = ensure_shell_loaders(home.path(), "bash").unwrap();
        assert!(!changed.0.is_empty(), "first ensure must change the files");

        for path in [&bashrc, &profile] {
            let text = std::fs::read_to_string(path).unwrap();
            assert!(
                text.ends_with(&format!("{BASH_LOADER}\n")),
                "loader not last in {}: {text:?}",
                path.display()
            );
        }
        let bashrc_text = std::fs::read_to_string(&bashrc).unwrap();
        assert!(bashrc_text.contains("alias mine='yes'"));

        let changed = ensure_shell_loaders(home.path(), "bash").unwrap();
        assert!(changed.0.is_empty(), "second ensure must be unchanged");
    }

    #[test]
    fn ensure_shell_loaders_zsh_and_fish_and_unknown() {
        let home = crate::test_support::TempDir::new("shellpref-zsh");
        assert!(ensure_shell_loaders(home.path(), "fish")
            .unwrap()
            .0
            .is_empty());
        assert!(!ensure_shell_loaders(home.path(), "zsh")
            .unwrap()
            .0
            .is_empty());
        let zshrc = std::fs::read_to_string(home.path().join(".zshrc")).unwrap();
        assert_eq!(zshrc, format!("{}\n", ZSH_LOADER_TEMPLATE.trim()));
        assert!(ensure_shell_loaders(home.path(), "zsh")
            .unwrap()
            .0
            .is_empty());
        assert_eq!(
            ensure_shell_loaders(home.path(), "tcsh").unwrap_err(),
            "unknown shell \"tcsh\""
        );
    }

    #[test]
    fn ensure_shell_loaders_restores_rewrote_files_on_failure() {
        let home = crate::test_support::TempDir::new("shellpref-rollback");
        let bashrc = home.path().join(".bashrc");
        std::fs::write(&bashrc, "alias mine='yes'\n").unwrap();
        let target = home.path().join("target");
        std::fs::write(&target, "export MINE=1\n").unwrap();
        let profile = home.path().join(".bash_profile");
        std::os::unix::fs::symlink(&target, &profile).unwrap();

        let err = ensure_shell_loaders(home.path(), "bash").unwrap_err();
        assert!(err.starts_with("refusing to replace symlink "), "{err}");
        assert_eq!(
            std::fs::read_to_string(&bashrc).unwrap(),
            "alias mine='yes'\n",
            "the first rc file was left rewritten"
        );
        assert!(profile.symlink_metadata().unwrap().file_type().is_symlink());
    }

    #[test]
    fn ensure_loader_last_refuses_symlink() {
        let home = crate::test_support::TempDir::new("shellpref-symlink");
        let target = home.path().join("target");
        std::fs::write(&target, b"x\n").unwrap();
        let link = home.path().join(".bashrc");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let err = ensure_loader_last(&link, BASH_LOADER).unwrap_err();
        assert!(err.starts_with("refusing to replace symlink "), "{err}");
    }

    #[test]
    fn shell_choice_validation() {
        let dir = crate::test_support::TempDir::new("shellpref-choice");
        let fish = dir.path().join("fish");
        std::fs::write(&fish, b"").unwrap();
        std::fs::set_permissions(&fish, std::fs::Permissions::from_mode(0o755)).unwrap();
        let shells = dir.path().join("shells");
        std::fs::write(&shells, format!("{}\n", fish.display())).unwrap();

        let fish_s = fish.to_str().unwrap().to_string();
        let bash_s = dir.path().join("bash").to_str().unwrap().to_string();
        let choices: [(&str, &str); 2] = [("fish", &fish_s), ("bash", &bash_s)];

        assert_eq!(
            validate_shell_choice("fish", &choices, &shells).unwrap(),
            fish_s
        );
        // bash file does not exist: not installed.
        assert_eq!(
            validate_shell_choice("bash", &choices, &shells).unwrap_err(),
            "bash is not installed"
        );
        assert_eq!(
            validate_shell_choice("sh", &choices, &shells).unwrap_err(),
            "shell must be fish, bash, or zsh"
        );
        // Installed but unlisted.
        std::fs::write(&bash_s, b"").unwrap();
        std::fs::set_permissions(&bash_s, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            validate_shell_choice("bash", &choices, &shells).unwrap_err(),
            format!("{bash_s} is not listed in /etc/shells")
        );
    }

    #[test]
    fn zsh_prompt_defaults_and_persists() {
        let home = crate::test_support::TempDir::new("shellpref-prompt");
        assert_eq!(zsh_prompt(home.path()).unwrap(), "starship");
        set_zsh_prompt(home.path(), "oh-my-zsh").unwrap();
        assert_eq!(zsh_prompt(home.path()).unwrap(), "oh-my-zsh");
        assert_eq!(
            set_zsh_prompt(home.path(), "invalid").unwrap_err(),
            "zsh prompt must be starship or oh-my-zsh"
        );
    }

    #[test]
    fn passwd_shell_reads_seventh_field() {
        let dir = crate::test_support::TempDir::new("shellpref-passwd");
        let passwd = dir.path().join("passwd");
        std::fs::write(
            &passwd,
            "root:x:0:0:root:/root:/usr/bin/bash\n\
             jared:x:1000:1000:Jared:/home/jared:/usr/bin/fish\n",
        )
        .unwrap();
        assert_eq!(passwd_shell(&passwd, "jared").unwrap(), "/usr/bin/fish");
        assert_eq!(
            passwd_shell(&passwd, "nobody2").unwrap_err(),
            "user nobody2 not found"
        );
        assert_eq!(shell_key("/usr/bin/fish"), "fish");
        assert_eq!(shell_key("/bin/nu"), "nu");
    }

    #[test]
    fn sync_session_shell_updates_launch_environments() {
        let _lock = crate::test_support::env_lock();
        let config = crate::test_support::TempDir::new("shellpref-sync-config");
        let _env = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", config.path().as_os_str().to_os_string()),
            ("REDKU_WM", std::ffi::OsString::from("missing")),
            ("PATH", config.path().as_os_str().to_os_string()),
        ]);

        let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let runner = move |name: &str, args: &[&str]| -> Result<(), String> {
            recorded
                .lock()
                .unwrap()
                .push(format!("{} {}", name, args.join(" ")));
            Ok(())
        };
        sync_session_shell_with("/usr/bin/zsh", &runner);

        let joined = calls.lock().unwrap().join("\n");
        for want in ["redku-host svc env SHELL=/usr/bin/zsh", "redku reload"] {
            assert!(
                joined.contains(want),
                "session calls missing {want:?}:\n{joined}"
            );
        }

        // SHELL is persisted into desktop.env for the provider to emit
        // into env config.
        let store = std::fs::read_to_string(crate::desktop::desktop_store_path()).unwrap();
        let store: serde_json::Value = serde_json::from_str(&store).unwrap();
        let env = store["desktop"]["env"]
            .as_array()
            .expect("desktop.env array");
        assert!(
            env.iter()
                .any(|e| e["key"] == "SHELL" && e["value"] == "/usr/bin/zsh"),
            "SHELL not persisted into desktop.env: {env:?}"
        );
    }
}
