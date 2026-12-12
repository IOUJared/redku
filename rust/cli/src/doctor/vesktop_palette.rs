//! Vesktop palette preservation, mirroring
//! `doctor/reconcile_vesktop_palette.go`: a legacy Vesktop palette
//! registration (the shipped Matugen app roster forked into
//! user_edits) is migrated to the supplemental palette-bridge
//! config by the packaged installer helper.

use std::path::PathBuf;

fn legacy_vesktop_palette(config: &str, state: &str) -> bool {
    let template =
        PathBuf::from(config).join("redku/user_edits/matugen/templates/vesktop-colors.css");
    let Ok(owned) =
        std::fs::read(PathBuf::from(state).join("redku/palette-bridge/owned-files.tsv"))
    else {
        return false;
    };
    let needle = format!("vesktop\t{}\n", template.display());
    if !String::from_utf8_lossy(&owned).contains(&needle) {
        return false;
    }
    let settings_path = PathBuf::from(config).join("vesktop/settings/settings.json");
    let Ok(raw) = std::fs::read_to_string(&settings_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    if parsed.get("useQuickCss").and_then(|v| v.as_bool()) != Some(true) {
        return false;
    }
    let apps_toml = PathBuf::from(config).join("redku/user_edits/matugen/apps.toml");
    let Ok(raw) = std::fs::read_to_string(&apps_toml) else {
        return false;
    };
    raw.lines().any(|line| line.trim() == "[templates.vesktop]")
}

fn preserving_vesktop_palette(hooks: &super::Hooks, config: &str, data: &str, state: &str) -> bool {
    let root = PathBuf::from(state).join("redku/palette-bridge/vesktop");
    let Ok(installed) = std::fs::read(root.join("quickcss.sh")) else {
        return false;
    };
    if installed.is_empty() {
        return false;
    }
    let installer = PathBuf::from((hooks.vesktop_palette_installer)());
    let packaged_root = installer.parent().unwrap_or(std::path::Path::new(""));
    let Ok(packaged) = std::fs::read(packaged_root.join("vesktop/quickcss.sh")) else {
        return false;
    };
    if installed != packaged {
        return false;
    }
    let template = PathBuf::from(data).join("redku/palette-bridge/templates/vesktop-colors.css");
    let packaged_template = packaged_root.join("templates/vesktop-colors.css");
    let (Ok(template_bytes), Ok(packaged_bytes)) =
        (std::fs::read(&template), std::fs::read(&packaged_template))
    else {
        return false;
    };
    if template_bytes != packaged_bytes {
        return false;
    }
    let raw = match std::fs::read_to_string(
        PathBuf::from(config).join("redku/palette-bridge/matugen.toml"),
    ) {
        Ok(raw) => raw,
        Err(_) => return false,
    };
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let hook = format!(
        "bash {} {} {}",
        quote(&root.join("quickcss.sh").to_string_lossy()),
        quote(
            &PathBuf::from(config)
                .join("vesktop/settings/quickCss.css")
                .to_string_lossy()
        ),
        quote(&root.join("palette.css").to_string_lossy())
    );
    let encoded_output =
        serde_json::json!(root.join("palette.css").to_string_lossy().into_owned()).to_string();
    let mut active = false;
    let (mut output_found, mut post_found) = (false, false);
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if active {
                break;
            }
            active = trimmed == "[templates.vesktop]";
            continue;
        }
        if active {
            output_found = output_found || trimmed == format!("output_path = {encoded_output}");
            if let Some(rest) = trimmed.strip_prefix("post_hook = ") {
                if let Ok(decoded) = serde_json::from_str::<String>(rest) {
                    post_found = decoded == hook;
                }
            }
        }
    }
    output_found && post_found
}

pub(crate) fn reconcile_vesktop_palette(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let config = crate::sys::config_home();
    let state = crate::sys::xdg("XDG_STATE_HOME", ".local/state");
    if !legacy_vesktop_palette(&config, &state) {
        return super::ok_res(redku_i18n::t("no legacy Vesktop palette registration"));
    }
    let installer = (hooks.vesktop_palette_installer)();
    if std::fs::metadata(&installer).is_err() {
        return super::warn_res(redku_i18n::t(
            "Vesktop palette setup helper is unavailable; update redku-palette-bridge",
        ));
    }
    let capabilities =
        crate::sys::run_out("bash", &[&installer, "--capabilities"]).unwrap_or_default();
    if capabilities.trim() != "palette-bridge-matugen-v2" {
        return super::warn_res(redku_i18n::t(
            "Vesktop palette setup is outdated; update redku-palette-bridge before repairing its registration",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "Vesktop palette integration forks the shipped Matugen app roster",
        ))
        .with_fix("redku doctor");
    }
    let output = std::process::Command::new("bash")
        .args([&installer, "--vesktop"])
        .stdin(std::process::Stdio::null())
        .output();
    match output {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return super::fail_res(redku_i18n::tf(
                "could not migrate Vesktop palette registration: %v (%s)",
                &[
                    &crate::sys::exit_status_string(&output.status),
                    &combined.trim(),
                ],
            ));
        }
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not migrate Vesktop palette registration: %v (%s)",
                &[&err.to_string(), &""],
            ));
        }
    }
    let data = crate::sys::xdg("XDG_DATA_HOME", ".local/share");
    if !preserving_vesktop_palette(hooks, &config, &data, &state) {
        return super::fail_res(redku_i18n::t(
            "Vesktop palette setup did not move to the supplemental Matugen config; update redku-palette-bridge and rerun redku doctor",
        ));
    }
    super::fixed_res(redku_i18n::t(
        "moved Vesktop palette rendering out of the shipped Matugen app roster",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn vesktop_no_legacy_registration_is_ok() {
        let _lock = env_lock();
        let home = temp_dir("vesktop-home");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &home.join(".config").to_string_lossy()),
            (
                "XDG_STATE_HOME",
                &home.join(".local/state").to_string_lossy(),
            ),
        ]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_vesktop_palette(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn vesktop_legacy_registration_detected() {
        let _lock = env_lock();
        let home = temp_dir("vesktop-legacy");
        let config = home.join(".config");
        let state = home.join(".local/state");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        // owned-files.tsv naming the user_edits template
        let owned_dir = state.join("redku/palette-bridge");
        std::fs::create_dir_all(&owned_dir).unwrap();
        let template = config.join("redku/user_edits/matugen/templates/vesktop-colors.css");
        std::fs::write(
            owned_dir.join("owned-files.tsv"),
            format!("vesktop\t{}\n", template.display()),
        )
        .unwrap();
        // settings.json with useQuickCss
        let settings_dir = config.join("vesktop/settings");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.json"),
            r#"{"useQuickCss":true}"#,
        )
        .unwrap();
        // apps.toml with [templates.vesktop]
        let apps_dir = config.join("redku/user_edits/matugen");
        std::fs::create_dir_all(&apps_dir).unwrap();
        std::fs::write(apps_dir.join("apps.toml"), "[templates.vesktop]\n").unwrap();

        assert!(legacy_vesktop_palette(
            &config.to_string_lossy(),
            &state.to_string_lossy()
        ));

        // Installer missing -> warn.
        let hooks = super::super::Hooks {
            vesktop_palette_installer: Rc::new(|| {
                "/nonexistent/install-integrations.sh".to_string()
            }),
            ..super::super::Hooks::default()
        };
        let result = reconcile_vesktop_palette(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("unavailable"), "{result:?}");
    }
}
