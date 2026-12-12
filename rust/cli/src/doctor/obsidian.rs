//! The Obsidian palette snippet, mirroring
//! `doctor/reconcile_obsidian.go`: link the Redku palette snippet
//! into every Obsidian vault and enable it. matugen renders the
//! snippet to one file; Obsidian only loads snippets that live
//! under <vault>/.obsidian/snippets, so each vault gets a symlink
//! to that one file plus "redku" in its enabled list. No-op when
//! Obsidian is absent; idempotent, and it never drops a user's
//! other snippets.

use std::path::{Path, PathBuf};

pub(crate) fn reconcile_obsidian_snippet(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let cfg = PathBuf::from(super::paths::config_home()).join("obsidian/obsidian.json");
    if crate::sys::look_path("obsidian").is_none() && !crate::sys::exists(&cfg.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("Obsidian not installed"));
    }
    let vaults = match obsidian_vault_paths(&cfg) {
        Ok(vaults) if !vaults.is_empty() => vaults,
        _ => return super::ok_res(redku_i18n::t("no Obsidian vaults registered yet")),
    };
    let generated =
        PathBuf::from(super::paths::config_home()).join("matugen/generated/obsidian.css");

    let mut did: Vec<String> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    for vault in &vaults {
        if !crate::sys::exists(vault) {
            continue; // stale entry: the vault was moved or deleted.
        }
        let dot = Path::new(vault).join(".obsidian");
        let link = dot.join("snippets/redku.css");

        if !symlink_points_at(&link, &generated) {
            if check_only {
                pending.push(redku_i18n::tf(
                    "link palette snippet into %s",
                    &[&super::paths::tilde_of(vault)],
                ));
            } else {
                if let Some(parent) = link.parent() {
                    if let Err(err) = std::fs::create_dir_all(parent) {
                        return super::fail_res(redku_i18n::tf(
                            "could not create %s: %v",
                            &[&super::paths::tilde_of(&parent.to_string_lossy()), &err],
                        ));
                    }
                }
                let _ = std::fs::remove_file(&link);
                if let Err(err) = std::os::unix::fs::symlink(&generated, &link) {
                    return super::fail_res(redku_i18n::tf(
                        "could not link the palette snippet in %s: %v",
                        &[&super::paths::tilde_of(vault), &err],
                    ));
                }
                did.push(redku_i18n::tf(
                    "linked %s",
                    &[&super::paths::tilde_of(vault)],
                ));
            }
        }

        let appearance = dot.join("appearance.json");
        match enable_obsidian_snippet(&appearance, !check_only) {
            Ok(changed) => {
                if changed {
                    if check_only {
                        pending.push(redku_i18n::tf(
                            "enable the snippet in %s",
                            &[&super::paths::tilde_of(vault)],
                        ));
                    } else {
                        did.push(redku_i18n::tf(
                            "enabled in %s",
                            &[&super::paths::tilde_of(vault)],
                        ));
                    }
                }
            }
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not enable the snippet in %s: %v",
                    &[&super::paths::tilde_of(vault), &err],
                ));
            }
        }
    }

    if check_only && !pending.is_empty() {
        return super::would_res(pending.join("; "));
    }
    if !did.is_empty() {
        return super::fixed_res(did.join("; "));
    }
    super::ok_res(redku_i18n::t(
        "palette snippet is linked and enabled in every vault",
    ))
}

/// The absolute vault paths from Obsidian's registry
/// (~/.config/obsidian/obsidian.json:
/// {"vaults":{"<id>":{"path":"/abs"}}}).
pub(crate) fn obsidian_vault_paths(cfg_path: &Path) -> Result<Vec<String>, String> {
    let body = std::fs::read_to_string(cfg_path).map_err(|err| err.to_string())?;
    let parsed: serde_json::Value = serde_json::from_str(&body).map_err(|err| err.to_string())?;
    let mut out = Vec::new();
    if let Some(vaults) = parsed.get("vaults").and_then(|v| v.as_object()) {
        for entry in vaults.values() {
            if let Some(path) = entry.get("path").and_then(|p| p.as_str()) {
                let path = path.trim();
                if !path.is_empty() {
                    out.push(path.to_string());
                }
            }
        }
    }
    Ok(out)
}

/// Whether path is already a symlink to target.
fn symlink_points_at(path: &Path, target: &Path) -> bool {
    let Ok(info) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !info.file_type().is_symlink() {
        return false;
    }
    std::fs::read_link(path)
        .map(|dst| dst == target)
        .unwrap_or(false)
}

/// Adds "redku" to a vault's enabledCssSnippets, creating
/// appearance.json when absent and preserving every other snippet
/// and setting. Reports whether a change was needed; the change is
/// written only when `apply` is true, so the check-only pass can
/// report without touching the file. An unparseable
/// appearance.json is left untouched rather than clobbered.
pub(crate) fn enable_obsidian_snippet(path: &Path, apply: bool) -> Result<bool, String> {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if !apply {
                return Ok(true);
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            std::fs::write(path, "{\"enabledCssSnippets\":[\"redku\"]}\n")
                .map_err(|err| err.to_string())?;
            return Ok(true);
        }
        Err(err) => return Err(err.to_string()),
    };
    let mut doc: serde_json::Map<String, serde_json::Value> = match serde_json::from_str(&body) {
        Ok(doc) => doc,
        Err(_) => return Ok(false),
    };
    let already = doc
        .get("enabledCssSnippets")
        .and_then(|value| value.as_array())
        .map(|list| list.iter().any(|item| item.as_str() == Some("redku")))
        .unwrap_or(false);
    if already {
        return Ok(false);
    }
    if !apply {
        return Ok(true);
    }
    let mut list = doc
        .get("enabledCssSnippets")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    list.push(serde_json::Value::String("redku".to_string()));
    doc.insert(
        "enabledCssSnippets".to_string(),
        serde_json::Value::Array(list),
    );
    let mut text = super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(doc));
    text.push('\n');
    std::fs::write(path, text).map_err(|err| err.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    fn obsidian_home() -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("obsidian-home");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        let vault = home.join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let obsidian_dir = config.join("obsidian");
        std::fs::create_dir_all(&obsidian_dir).unwrap();
        std::fs::write(
            obsidian_dir.join("obsidian.json"),
            format!(
                "{{\"vaults\":{{\"deadbeef\":{{\"path\":\"{}\"}}}}}}",
                vault.display()
            ),
        )
        .unwrap();
        (lock, guard, home, vault)
    }

    #[test]
    fn obsidian_snippet_links_and_enables() {
        let (_lock, _guard, home, vault) = obsidian_home();
        let hooks = super::super::Hooks::default();
        let result = reconcile_obsidian_snippet(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!vault.join(".obsidian/snippets/redku.css").exists());

        let result = reconcile_obsidian_snippet(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let link = vault.join(".obsidian/snippets/redku.css");
        let target = std::fs::read_link(&link).unwrap();
        assert_eq!(target, home.join(".config/matugen/generated/obsidian.css"));
        let appearance: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(vault.join(".obsidian/appearance.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            appearance["enabledCssSnippets"],
            serde_json::json!(["redku"])
        );

        let result = reconcile_obsidian_snippet(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn obsidian_snippet_preserves_other_snippets() {
        let (_lock, _guard, _home, vault) = obsidian_home();
        let dot = vault.join(".obsidian");
        std::fs::create_dir_all(&dot).unwrap();
        std::fs::write(
            dot.join("appearance.json"),
            r#"{"enabledCssSnippets":["mine"],"accentColor":"blue"}"#,
        )
        .unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_obsidian_snippet(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let appearance: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dot.join("appearance.json")).unwrap())
                .unwrap();
        assert_eq!(
            appearance["enabledCssSnippets"],
            serde_json::json!(["mine", "redku"])
        );
        assert_eq!(appearance["accentColor"], "blue");
    }

    #[test]
    fn obsidian_vault_paths_cases() {
        let dir = temp_dir("obsidian-vaults");
        let cfg = dir.join("obsidian.json");
        std::fs::write(
            &cfg,
            r#"{"vaults":{"a":{"path":"/one"},"b":{"path":"  "},"c":{"path":"/two"}}}"#,
        )
        .unwrap();
        let mut got = obsidian_vault_paths(&cfg).unwrap();
        got.sort();
        assert_eq!(got, ["/one", "/two"]);
    }
}
