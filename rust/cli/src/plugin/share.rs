//! Plugin export and tree copying, mirroring
//! `cli/plugin_share.go`.

use std::path::{Path, PathBuf};

/// Where exports land: the user's Documents dir when the desktop
/// names one, else the home dir, under redku-plugins/.
pub fn export_root() -> PathBuf {
    if let Ok(out) = crate::sys::run_out("xdg-user-dir", &["DOCUMENTS"]) {
        let trimmed = out.trim();
        if !trimmed.is_empty() && trimmed != crate::sys::home() && crate::sys::exists(trimmed) {
            return PathBuf::from(trimmed).join("redku-plugins");
        }
    }
    PathBuf::from(crate::sys::home()).join("redku-plugins")
}

/// The directory an installed plugin loads from: a dev override
/// first (as discover.sh resolves it), else the install root.
pub fn installed_plugin_dir(id: &str) -> Result<PathBuf, String> {
    for row in super::plugin_list_rows() {
        if row.id == id {
            return Ok(PathBuf::from(row.dir));
        }
    }
    Err(redku_i18n::tf(
        "plugin %q is not installed (redku plugin list)",
        &[&id],
    ))
}

pub fn cmd_plugin_export(args: &[String]) -> Result<(), String> {
    let (mut id, mut to) = (String::new(), String::new());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--to" {
            i += 1;
            if i >= args.len() {
                return Err(redku_i18n::t("--to needs a directory").to_string());
            }
            to = args[i].clone();
        } else if arg.starts_with('-') {
            return Err(redku_i18n::tf("unknown flag %q", &[&arg]));
        } else {
            if !id.is_empty() {
                return Err(redku_i18n::t("give one plugin id").to_string());
            }
            id = arg.clone();
        }
        i += 1;
    }
    if id.is_empty() {
        return Err(redku_i18n::t("usage: redku plugin export <id> [--to <dir>]").to_string());
    }
    let dest = export_plugin(&id, &to)?;
    println!(
        "{} {} -> {}",
        crate::sys::green(redku_i18n::t("exported")),
        id,
        dest.to_string_lossy()
    );
    Ok(())
}

/// Copies an installed plugin to dest (default under exportRoot).
pub fn export_plugin(id: &str, dest: &str) -> Result<PathBuf, String> {
    let src = installed_plugin_dir(id)?;
    super::validate_manifest(&src, &Default::default())
        .map_err(|err| redku_i18n::tf("installed plugin %q: %v", &[&id, &err]))?;
    let dest = if dest.is_empty() {
        export_root().join(id)
    } else {
        PathBuf::from(dest)
    };
    if crate::sys::exists(&dest.join("manifest.json").to_string_lossy()) {
        return Err(redku_i18n::tf(
            "%s already holds a plugin; export to another folder",
            &[&dest.to_string_lossy().into_owned()],
        ));
    }
    copy_plugin_tree(&src, &dest)?;
    Ok(dest)
}

/// Copies every regular file under src to dest, skipping git
/// metadata. Symlinks are refused.
pub fn copy_plugin_tree(src: &Path, dest: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest).map_err(|err| err.to_string())?;
    copy_walk(src, src, dest)
}

fn copy_walk(dir: &Path, root: &Path, dest_root: &Path) -> Result<(), String> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map_err(|err| err.to_string())?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let file_type = entry.file_type().map_err(|err| err.to_string())?;
        if file_type.is_dir() {
            if entry.file_name() == ".git" {
                continue;
            }
            std::fs::create_dir_all(dest_root.join(&rel)).map_err(|err| err.to_string())?;
            copy_walk(&path, root, dest_root)?;
            continue;
        }
        if file_type.is_symlink() {
            return Err(redku_i18n::tf(
                "symlink in plugin tree: %s",
                &[&rel.to_string_lossy().into_owned()],
            ));
        }
        crate::sys::copy_file(
            &path.to_string_lossy(),
            &dest_root.join(&rel).to_string_lossy(),
        )?;
    }
    Ok(())
}

/// Commits with the plugin author as the identity when git has
/// none configured; a configured identity wins.
pub fn git_commit_as(dir: &Path, author: &str, subject: &str) -> Result<(), String> {
    let mut args: Vec<String> = Vec::new();
    if git_out(dir, &["config", "user.name"]).is_err() {
        let (name, mail) = split_author(author);
        args.push("-c".to_string());
        args.push(format!("user.name={name}"));
        args.push("-c".to_string());
        args.push(format!("user.email={mail}"));
    }
    args.push("commit".to_string());
    args.push("-q".to_string());
    args.push("-m".to_string());
    args.push(subject.to_string());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    git_in(dir, &refs)
}

/// Reads the `Name <mail>` form; either half may be missing.
pub fn split_author(author: &str) -> (String, String) {
    let mut name = author.trim().to_string();
    let mut mail = String::new();
    if let Some(idx) = name.find('<') {
        mail = name[idx..]
            .trim()
            .trim_matches(['<', '>'])
            .trim()
            .to_string();
        name = name[..idx].trim().to_string();
    }
    if name.is_empty() {
        name = "redku".to_string();
    }
    if mail.is_empty() {
        mail = format!(
            "{}@users.noreply.github.com",
            name.to_lowercase().replace(' ', "-")
        );
    }
    (name, mail)
}

pub fn git_in(dir: &Path, args: &[&str]) -> Result<(), String> {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .map_err(|err| err.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(match status.code() {
            Some(code) => format!("exit status {code}"),
            None => "signal terminated".to_string(),
        })
    }
}

pub fn git_out(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(text)
    } else {
        Err(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_author_cases() {
        for (input, want) in [
            (
                "neur0map <hello@ryoku.dev>",
                ("neur0map", "hello@ryoku.dev"),
            ),
            (
                "Jane Doe",
                ("Jane Doe", "jane-doe@users.noreply.github.com"),
            ),
            ("", ("redku", "redku@users.noreply.github.com")),
            ("<x@y.z>", ("redku", "x@y.z")),
        ] {
            assert_eq!(
                split_author(input),
                (want.0.to_string(), want.1.to_string()),
                "{input}"
            );
        }
    }
}
