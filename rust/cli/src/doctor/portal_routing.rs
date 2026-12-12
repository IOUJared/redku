//! Desktop portal routing, mirroring `reconcilePortalRouting` in
//! `doctor/doctor.go`: keep xdg-desktop-portal pointed at the
//! provider's backend. A migrated box can carry a leftover user or
//! /etc portals.conf that outranks the packaged one and names the
//! gnome backend, which hangs under a non-GNOME session — every app
//! that reads the settings portal at startup waits out a ~25s D-Bus
//! timeout ("apps are slow to open").

use std::path::PathBuf;

/// The name xdg-desktop-portal prefixes its desktop config with: the
/// first XDG_CURRENT_DESKTOP entry, lowercased. Outside a session
/// that variable is empty, so fall back to the detected provider
/// name. An empty token means no desktop-specific file to look for.
pub(crate) fn portal_desktop_token(desktop_env: &str, provider: &str) -> String {
    let value = desktop_env.trim();
    if !value.is_empty() {
        let first = value.split(':').next().unwrap_or("");
        return first.trim().to_lowercase();
    }
    provider.trim().to_lowercase()
}

/// Every file xdg-desktop-portal consults on a <desktop> session,
/// highest precedence first (portals.conf(5)): user config,
/// XDG_CONFIG_DIRS, /etc, user data, XDG_DATA_DIRS. In each location
/// the desktop-specific name is read before the generic one, and the
/// first file that exists wins outright, nothing merges. That order
/// is the trap: a user-level generic portals.conf beats the packaged
/// <desktop>-portals.conf.
pub(crate) fn portal_config_candidates(home: &str, desktop: &str) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    let config_home = std::env::var("XDG_CONFIG_HOME").unwrap_or_default();
    if !config_home.is_empty() {
        dirs.push(config_home);
    } else {
        dirs.push(
            PathBuf::from(home)
                .join(".config")
                .to_string_lossy()
                .into_owned(),
        );
    }
    let config_dirs = std::env::var("XDG_CONFIG_DIRS").unwrap_or_default();
    let config_dirs = if config_dirs.is_empty() {
        "/etc/xdg".to_string()
    } else {
        config_dirs
    };
    dirs.extend(config_dirs.split(':').map(|s| s.to_string()));
    dirs.push("/etc".to_string());
    let data_home = std::env::var("XDG_DATA_HOME").unwrap_or_default();
    if !data_home.is_empty() {
        dirs.push(data_home);
    } else {
        dirs.push(
            PathBuf::from(home)
                .join(".local/share")
                .to_string_lossy()
                .into_owned(),
        );
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let data_dirs = if data_dirs.is_empty() {
        "/usr/local/share:/usr/share".to_string()
    } else {
        data_dirs
    };
    dirs.extend(data_dirs.split(':').map(|s| s.to_string()));
    dirs.push("/usr/share".to_string());

    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for dir in dirs {
        if dir.is_empty() || !seen.insert(dir.clone()) {
            continue;
        }
        if !desktop.is_empty() {
            out.push(format!("{dir}/xdg-desktop-portal/{desktop}-portals.conf"));
        }
        out.push(format!("{dir}/xdg-desktop-portal/portals.conf"));
    }
    out
}

/// Whether this config hands the default portal role to `backend`.
/// Per-interface overrides next to a sane default are a deliberate
/// user tweak and stay untouched.
pub(crate) fn portal_routes_backend(content: &str, backend: &str) -> bool {
    let mut section = "";
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed;
            continue;
        }
        if section != "[preferred]" {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "default" {
            continue;
        }
        if value.split(';').any(|part| part.trim() == backend) {
            return true;
        }
    }
    false
}

pub(crate) fn reconcile_portal_routing(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let backend = (hooks.portal_caps)()
        .map(|(_name, backend)| backend)
        .unwrap_or_default();
    if backend.is_empty() {
        // No provider, or a compositor that declares no preferred
        // portal backend.
        return super::ok_res(redku_i18n::t("no preferred portal backend to enforce"));
    }
    // The portal reads <desktop>-portals.conf for the running
    // desktop, so that is the file to look for; the provider name is
    // the fallback when the session has not exported
    // XDG_CURRENT_DESKTOP yet. The first existing candidate is the
    // one the portal loads, so every misrouted file ahead of a
    // healthy one has to move aside.
    let caps_name = (hooks.portal_caps)()
        .map(|(name, _backend)| name)
        .unwrap_or_default();
    let desktop_env = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let desktop = portal_desktop_token(&desktop_env, &caps_name);
    let home = crate::sys::home();
    let mut offenders: Vec<String> = Vec::new();
    let mut healthy = String::new();
    for path in portal_config_candidates(&home, &desktop) {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        if portal_routes_backend(&body, &backend) {
            healthy = path;
            break;
        }
        offenders.push(path);
    }
    if offenders.is_empty() {
        if healthy.is_empty() {
            return super::ok_res(redku_i18n::t("no portal routing config found"));
        }
        return super::ok_res(redku_i18n::tf("portal routing follows %s", &[&healthy]));
    }
    if healthy.is_empty() {
        let advice = (hooks.install_advice)(&super::report::portal_frontends(&backend));
        let mut result = super::warn_res(redku_i18n::tf(
            "no config routes portals to the %s backend; screenshare and portal dialogs cannot work",
            &[&backend],
        ));
        if !advice.is_empty() {
            result = result.with_fix(advice);
        }
        return result;
    }
    let list = offenders.join(", ");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%s routes portals away from the %s backend; apps stall ~25s at launch and screenshare breaks",
            &[&list, &backend],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor moves the file(s) aside and restarts the portal",
        ));
    }
    for path in &offenders {
        let bak = format!("{path}.redku-bak");
        let result: Result<(), String> = if path.starts_with(&format!("{}/", crate::sys::home())) {
            std::fs::rename(path, &bak).map_err(|err| err.to_string())
        } else {
            crate::sys::sudo(&["mv", path, &bak])
        };
        if let Err(err) = result {
            return super::fail_res(redku_i18n::tf(
                "could not move %s aside: %v",
                &[&path, &err],
            ))
            .with_fix(redku_i18n::tf("mv %s %s", &[&path, &bak]));
        }
    }
    // A hung foreign backend keeps its stall alive until it dies.
    // Best-effort and quiet: outside a session the next login picks
    // the routing up anyway.
    for service in [
        "xdg-desktop-portal-gnome.service",
        "xdg-desktop-portal-kde.service",
        "xdg-desktop-portal-wlr.service",
        "xdg-desktop-portal-lxqt.service",
    ] {
        let _ = (hooks.service)(&["--user", "stop", service]);
    }
    let _ = (hooks.service)(&["--user", "try-restart", "xdg-desktop-portal.service"]);
    super::fixed_res(redku_i18n::tf(
        "moved %s aside; the portal now follows %s",
        &[&list, &healthy],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn portal_routes_backend_cases() {
        for (name, input, want) in [
            (
                "packaged hyprland config",
                "[preferred]\ndefault=hyprland;gtk\n",
                true,
            ),
            (
                "generic gnome default",
                "[preferred]\ndefault=gnome;gtk;\n",
                false,
            ),
            (
                "spaces around the key",
                "[preferred]\ndefault = hyprland\n",
                true,
            ),
            (
                "hyprland last still counts",
                "[preferred]\ndefault=gtk;hyprland\n",
                true,
            ),
            (
                "per-interface tweak without default",
                "[preferred]\norg.freedesktop.impl.portal.FileChooser=gtk\n",
                false,
            ),
            ("wildcard is not a route", "[preferred]\ndefault=*\n", false),
            (
                "default outside preferred",
                "[other]\ndefault=hyprland\n",
                false,
            ),
            (
                "substring must not match",
                "[preferred]\ndefault=hyprland-fork\n",
                false,
            ),
            ("empty file", "", false),
        ] {
            assert_eq!(portal_routes_backend(input, "hyprland"), want, "{name}");
        }
    }

    #[test]
    fn portal_desktop_token_cases() {
        for (env, provider, want) in [
            ("Hyprland:wayland", "hyprland", "hyprland"),
            ("GNOME", "gnome", "gnome"),
            ("", "Hyprland", "hyprland"),
            ("", "", ""),
        ] {
            assert_eq!(
                portal_desktop_token(env, provider),
                want,
                "{env:?}/{provider:?}"
            );
        }
    }

    #[test]
    fn portal_config_candidates_order() {
        let _lock = env_lock();
        let home = temp_dir("portal-candidates");
        let _guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", ""),
            ("XDG_CONFIG_DIRS", ""),
            ("XDG_DATA_HOME", ""),
            ("XDG_DATA_DIRS", ""),
        ]);
        let got = portal_config_candidates(&home.to_string_lossy(), "hyprland");
        let idx = |probe: &str| -> usize {
            got.iter()
                .position(|candidate| candidate == probe)
                .unwrap_or(usize::MAX)
        };
        let user_specific = format!(
            "{}/.config/xdg-desktop-portal/hyprland-portals.conf",
            home.display()
        );
        let user_generic = format!("{}/.config/xdg-desktop-portal/portals.conf", home.display());
        assert_eq!(idx(&user_specific), 0, "user config must lead: {got:?}");
        assert_eq!(idx(&user_generic), 1, "{got:?}");
        assert!(
            idx(&user_generic) < idx("/usr/share/xdg-desktop-portal/hyprland-portals.conf"),
            "a user-level generic portals.conf must outrank the packaged hyprland one"
        );
        assert!(
            idx("/etc/xdg-desktop-portal/portals.conf")
                < idx("/usr/share/xdg-desktop-portal/hyprland-portals.conf"),
            "an /etc-level portals.conf must outrank the packaged hyprland one"
        );
    }

    #[test]
    fn portal_config_candidates_empty_token() {
        let _lock = env_lock();
        let home = temp_dir("portal-candidates-empty");
        let _guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", ""),
            ("XDG_CONFIG_DIRS", ""),
            ("XDG_DATA_HOME", ""),
            ("XDG_DATA_DIRS", ""),
        ]);
        for candidate in portal_config_candidates(&home.to_string_lossy(), "") {
            assert!(
                !candidate.ends_with("/-portals.conf"),
                "empty token produced {candidate}"
            );
        }
    }

    #[test]
    fn reconcile_portal_routing_heals_user_hijack() {
        let _lock = env_lock();
        let home = temp_dir("portal-routing-home");
        let config_home = home.join(".config");
        let empty_etc = home.join("empty-etc-xdg");
        let data_home = home.join(".local/share");
        let data = home.join("data");
        let _guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config_home.to_string_lossy()),
            ("XDG_CONFIG_DIRS", &empty_etc.to_string_lossy()),
            ("XDG_DATA_HOME", &data_home.to_string_lossy()),
            ("XDG_DATA_DIRS", &data.to_string_lossy()),
            ("XDG_CURRENT_DESKTOP", ""),
        ]);
        let user_dir = config_home.join("xdg-desktop-portal");
        std::fs::create_dir_all(&user_dir).unwrap();
        let hijack = user_dir.join("portals.conf");
        std::fs::write(&hijack, "[preferred]\ndefault=gnome;gtk;\n").unwrap();
        let packaged = data.join("xdg-desktop-portal");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::write(
            packaged.join("hyprland-portals.conf"),
            "[preferred]\ndefault=hyprland;gtk\n",
        )
        .unwrap();
        let hooks = super::super::Hooks {
            portal_caps: Rc::new(|| Some(("hyprland".to_string(), "hyprland".to_string()))),
            service: Rc::new(|_| super::super::EXIT_FALSE),
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            ..super::super::Hooks::default()
        };

        let result = reconcile_portal_routing(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_portal_routing(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            !hijack.exists(),
            "hijacking portals.conf still in place after the fix"
        );
        assert!(
            std::path::Path::new(&format!("{}.redku-bak", hijack.display())).exists(),
            "hijacking portals.conf must be kept as .redku-bak, not deleted"
        );
        let result = reconcile_portal_routing(true, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
