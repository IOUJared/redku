//! One launcher entry per app, mirroring
//! `doctor/reconcile_launcher_duplicates.go`: Redku ships
//! redku-nvim.desktop while the neovim package ships nvim.desktop
//! under the same name, so every launcher listed Neovim twice. A
//! user-level copy of the package's entry with NoDisplay=true hides
//! it everywhere. The copy is written once and ledgered: a user who
//! deletes it gets the package's entry back for good.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SupersededLauncher {
    pub upstream: &'static str,
    pub redku: &'static str,
}

pub(crate) const SUPERSEDED_LAUNCHERS: &[SupersededLauncher] = &[SupersededLauncher {
    upstream: "nvim.desktop",
    redku: "redku-nvim.desktop",
}];

fn launcher_override_ledger() -> PathBuf {
    PathBuf::from(crate::sys::state_dir()).join("launcher-overrides")
}

/// The XDG application directories, highest precedence first: the
/// user's, then every XDG_DATA_DIRS entry.
pub(crate) fn application_dirs() -> (PathBuf, Vec<PathBuf>) {
    let user = PathBuf::from(crate::sys::xdg("XDG_DATA_HOME", ".local/share")).join("applications");
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let data_dirs = if data_dirs.is_empty() {
        "/usr/local/share:/usr/share".to_string()
    } else {
        data_dirs
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut system = Vec::new();
    for dir in data_dirs.split(':') {
        if dir.is_empty() || !seen.insert(dir.to_string()) {
            continue;
        }
        system.push(PathBuf::from(dir).join("applications"));
    }
    (user, system)
}

fn first_entry(dirs: &[PathBuf], id: &str) -> String {
    for dir in dirs {
        let path = dir.join(id);
        if crate::sys::exists(&path.to_string_lossy()) {
            return path.to_string_lossy().into_owned();
        }
    }
    String::new()
}

fn read_ledger(path: &std::path::Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(body) = std::fs::read_to_string(path) else {
        return ids;
    };
    for line in body.lines() {
        let line = line.trim();
        if !line.is_empty() {
            ids.insert(line.to_string());
        }
    }
    ids
}

/// The desktop entry with NoDisplay=true set in its [Desktop Entry]
/// group and every other line kept.
pub(crate) fn hidden_entry(src: &[u8]) -> Vec<u8> {
    let mut out = String::new();
    let mut group = String::new();
    for line in String::from_utf8_lossy(src).lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            group = trimmed.to_string();
            out.push_str(line);
            out.push('\n');
            if group == "[Desktop Entry]" {
                out.push_str("NoDisplay=true\n");
            }
            continue;
        }
        if group == "[Desktop Entry]" && trimmed.starts_with("NoDisplay=") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.into_bytes()
}

pub(crate) fn reconcile_launcher_duplicates(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let (user, system) = application_dirs();
    let ledger_path = launcher_override_ledger();
    let ledger = read_ledger(&ledger_path);
    let mut all_dirs: Vec<PathBuf> = vec![user.clone()];
    all_dirs.extend(system.clone());
    let mut pending: Vec<&SupersededLauncher> = Vec::new();
    for superseded in SUPERSEDED_LAUNCHERS {
        if first_entry(&all_dirs, superseded.redku).is_empty() {
            continue;
        }
        if first_entry(&system, superseded.upstream).is_empty()
            || crate::sys::exists(&user.join(superseded.upstream).to_string_lossy())
            || ledger.contains(superseded.upstream)
        {
            continue;
        }
        pending.push(superseded);
    }
    if pending.is_empty() {
        return super::ok_res(redku_i18n::t("every app has one launcher entry"));
    }
    let names: Vec<String> = pending.iter().map(|s| s.upstream.to_string()).collect();
    if check_only {
        return super::would_res(redku_i18n::tf(
            "launchers list these apps twice: %s",
            &[&names.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor hides the package's duplicate entry",
        ));
    }
    if let Err(err) = std::fs::create_dir_all(&user) {
        return super::fail_res(redku_i18n::tf(
            "could not create %s: %v",
            &[&super::paths::tilde_of(&user.to_string_lossy()), &err],
        ));
    }
    let mut lines: Vec<String> = Vec::new();
    for superseded in &pending {
        let src_path = first_entry(&system, superseded.upstream);
        let src = match std::fs::read(&src_path) {
            Ok(src) => src,
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not read %s: %v",
                    &[&superseded.upstream, &err],
                ));
            }
        };
        let dst = user.join(superseded.upstream);
        if let Err(err) = std::fs::write(&dst, hidden_entry(&src)) {
            return super::fail_res(redku_i18n::tf(
                "could not write %s: %v",
                &[&super::paths::tilde_of(&dst.to_string_lossy()), &err],
            ));
        }
        lines.push(superseded.upstream.to_string());
    }
    if let Some(parent) = ledger_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            return super::fail_res(redku_i18n::tf(
                "could not create %s: %v",
                &[&super::paths::tilde_of(&parent.to_string_lossy()), &err],
            ));
        }
    }
    let append_result = (|| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&ledger_path)
            .map_err(|err| err.to_string())?;
        for id in &lines {
            writeln!(file, "{id}").map_err(|err| err.to_string())?;
        }
        Ok(())
    })();
    if let Err(err) = append_result {
        return super::fail_res(redku_i18n::tf(
            "could not record %s: %v",
            &[
                &super::paths::tilde_of(&ledger_path.to_string_lossy()),
                &err,
            ],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "hid the duplicate launcher entries: %s",
        &[&names.join(", ")],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    #[test]
    fn hidden_entry_cases() {
        let src = b"[Desktop Entry]\nName=Neovim\nExec=nvim\nNoDisplay=false\n[Other]\nKey=1\n";
        let out = String::from_utf8_lossy(&hidden_entry(src)).into_owned();
        assert!(out.contains("NoDisplay=true\n"), "{out}");
        assert!(!out.contains("NoDisplay=false"), "{out}");
        assert!(out.contains("[Other]\nKey=1\n"), "{out}");
        assert!(out.contains("Name=Neovim\n"), "{out}");
    }

    #[test]
    fn launcher_duplicates_hides_and_ledgers() {
        let _lock = env_lock();
        let root = temp_dir("launcher-dups");
        let data_home = root.join("data-home");
        let sysroot = root.join("sysroot");
        let state_home = root.join("state");
        let user_apps = data_home.join("applications");
        let system_apps = sysroot.join("applications");
        std::fs::create_dir_all(&user_apps).unwrap();
        std::fs::create_dir_all(&system_apps).unwrap();
        std::fs::write(
            system_apps.join("nvim.desktop"),
            "[Desktop Entry]\nName=Neovim\nExec=nvim\n",
        )
        .unwrap();
        std::fs::write(
            user_apps.join("redku-nvim.desktop"),
            "[Desktop Entry]\nName=Redku Neovim\n",
        )
        .unwrap();
        let _guard = EnvGuard::set(&[
            ("XDG_DATA_HOME", &data_home.to_string_lossy()),
            ("XDG_DATA_DIRS", &sysroot.to_string_lossy()),
            ("XDG_STATE_HOME", &state_home.to_string_lossy()),
        ]);
        let hooks = super::super::Hooks::default();

        let result = reconcile_launcher_duplicates(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!user_apps.join("nvim.desktop").exists());

        let result = reconcile_launcher_duplicates(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let hidden = std::fs::read_to_string(user_apps.join("nvim.desktop")).unwrap();
        assert!(hidden.contains("NoDisplay=true"), "{hidden}");
        let ledger = std::fs::read_to_string(state_home.join("redku/launcher-overrides")).unwrap();
        assert!(ledger.contains("nvim.desktop"), "{ledger}");

        let result = reconcile_launcher_duplicates(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
