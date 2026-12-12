//! The GTK session theme, mirroring `reconcileGtkSession` in
//! `doctor/doctor.go`: gsettings gtk-theme should be the C3 name
//! resolved for the current light/dark mode, and the two
//! settings.ini baselines should exist. Idempotent, and quiet off a
//! desktop session or when no settings bus answers.

use std::path::PathBuf;

/// Maps the theme.json GTK choice and the session's light or dark
/// mode to the gsettings gtk-theme name, the exact C3 mapping the
/// daemon uses so doctor never converges to a variant the next
/// repaint flips: adw uses adw-gtk3, adwaita the stock GNOME look,
/// and system means Redku never owns gtk-theme.
pub(crate) fn resolve_gtk_theme_name(pref: &str, dark: bool) -> String {
    match pref {
        "adwaita" => {
            if dark {
                "Adwaita-dark".to_string()
            } else {
                "Adwaita".to_string()
            }
        }
        "system" => String::new(),
        _ => {
            if dark {
                "adw-gtk3-dark".to_string()
            } else {
                "adw-gtk3".to_string()
            }
        }
    }
}

/// The GTK base-theme choice out of theme.json. Absent (an older
/// file, or none) reads as "adw", matching the hub's default.
fn gtk_theme_pref() -> String {
    let path = PathBuf::from(crate::sys::config_home()).join("redku/theme.json");
    let Ok(body) = std::fs::read(&path) else {
        return "adw".to_string();
    };
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return "adw".to_string();
    };
    let value = parsed
        .get("gtkTheme")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if value.is_empty() {
        "adw".to_string()
    } else {
        value.to_string()
    }
}

/// One org.gnome.desktop.interface key, unquoted. None when gsettings
/// is absent or no settings bus answers, so a TTY or a non-desktop
/// box reads as "can't tell" and the reconciler stands down instead
/// of inventing drift.
fn gsettings_interface(key: &str) -> Option<String> {
    let out =
        crate::sys::run_out("gsettings", &["get", "org.gnome.desktop.interface", key]).ok()?;
    Some(out.trim().trim_matches('\'').to_string())
}

/// Copies the missing settings.ini baselines from the packaged base
/// config tree materialize lays. False when the packaged copy is
/// itself absent (a box still on the pre-fix package), where the
/// cure is to pull the update first.
fn restore_gtk_settings_ini(missing_rel: &[String]) -> Result<bool, String> {
    for rel in missing_rel {
        let src = PathBuf::from(crate::sys::base_config_dir()).join(rel);
        if !crate::sys::exists(&src.to_string_lossy()) {
            return Ok(false);
        }
        let dst = PathBuf::from(crate::sys::config_home()).join(rel);
        crate::sys::copy_file(&src.to_string_lossy(), &dst.to_string_lossy())?;
    }
    Ok(true)
}

pub(crate) fn reconcile_gtk_session(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let pref = gtk_theme_pref();
    if pref == "system" {
        return super::ok_res(redku_i18n::t(
            "GTK theme left to the system (gtkTheme=system); gtk-theme not managed",
        ));
    }
    if !crate::sys::has("gsettings") {
        return super::ok_res(redku_i18n::t(
            "gsettings unavailable; GTK theme not managed here",
        ));
    }
    let Some(scheme) = gsettings_interface("color-scheme") else {
        return super::ok_res(redku_i18n::t(
            "no reachable settings bus; GTK theme reconciled at next login",
        ));
    };
    let want = resolve_gtk_theme_name(&pref, !scheme.contains("light"));
    let Some(cur) = gsettings_interface("gtk-theme") else {
        return super::ok_res(redku_i18n::t(
            "no reachable settings bus; GTK theme reconciled at next login",
        ));
    };

    let mut missing: Vec<String> = Vec::new();
    for rel in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
        let path = PathBuf::from(crate::sys::config_home()).join(rel);
        if !crate::sys::exists(&path.to_string_lossy()) {
            missing.push(rel.to_string());
        }
    }
    let theme_drift = cur != want;
    if !theme_drift && missing.is_empty() {
        return super::ok_res(redku_i18n::tf(
            "GTK session theme is %s and the settings.ini baselines are present",
            &[&want],
        ));
    }

    if check_only {
        if theme_drift && !missing.is_empty() {
            return super::would_res(redku_i18n::tf(
                "GTK theme is %s, want %s, and %s missing",
                &[&quoted(&cur), &quoted(&want), &missing.join(", ")],
            ))
            .with_fix("redku doctor");
        }
        if theme_drift {
            return super::would_res(redku_i18n::tf(
                "GTK theme is %s, want %s for the current mode",
                &[&quoted(&cur), &quoted(&want)],
            ))
            .with_fix("redku doctor");
        }
        return super::would_res(redku_i18n::tf(
            "GTK settings.ini baseline(s) missing: %s",
            &[&missing.join(", ")],
        ))
        .with_fix("redku doctor");
    }

    let mut did: Vec<String> = Vec::new();
    if theme_drift {
        if let Err(err) = crate::sys::run(
            "gsettings",
            &["set", "org.gnome.desktop.interface", "gtk-theme", &want],
        ) {
            return super::fail_res(redku_i18n::tf(
                "could not set gtk-theme to %s: %v",
                &[&want, &err],
            ))
            .with_fix("redku doctor");
        }
        did.push(redku_i18n::tf("set gtk-theme to %s", &[&want]));
    }
    if !missing.is_empty() {
        match restore_gtk_settings_ini(&missing) {
            Err(err) => {
                return super::fail_res(redku_i18n::tf(
                    "could not restore GTK settings.ini: %v",
                    &[&err],
                ))
                .with_fix("redku materialize");
            }
            Ok(false) => {
                return super::warn_res(redku_i18n::tf(
                    "GTK settings.ini missing (%s) and no packaged baseline to restore",
                    &[&missing.join(", ")],
                ))
                .with_fix("redku update");
            }
            Ok(true) => {
                did.push(redku_i18n::tf("restored %s", &[&missing.join(", ")]));
            }
        }
    }
    super::fixed_res(redku_i18n::tf(
        "GTK session reconciled: %s",
        &[&did.join("; ")],
    ))
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_gtk_theme_name_cases() {
        assert_eq!(resolve_gtk_theme_name("adwaita", true), "Adwaita-dark");
        assert_eq!(resolve_gtk_theme_name("adwaita", false), "Adwaita");
        assert_eq!(resolve_gtk_theme_name("system", true), "");
        assert_eq!(resolve_gtk_theme_name("adw", true), "adw-gtk3-dark");
        assert_eq!(resolve_gtk_theme_name("adw", false), "adw-gtk3");
        assert_eq!(resolve_gtk_theme_name("", false), "adw-gtk3");
    }
}
