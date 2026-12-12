//! Desktop session components, mirroring `reconcileSessionComponents`
//! and `portalFrontendCheck` in `doctor/doctor.go`: the auth agent,
//! portal frontend, audio server and network manager must be present
//! (package or running service) for the session to work.

#[derive(Debug, Clone)]
struct SessionService {
    scope: &'static str,
    name: &'static str,
}

struct SessionComponent {
    role: String,
    fix: String,
    packages: Vec<String>,
    services: Vec<SessionService>,
}

fn session_component_present(
    hooks: &super::Hooks,
    packages: &[String],
    services: &[SessionService],
) -> bool {
    for name in packages {
        if (hooks.package_installed)(name) {
            return true;
        }
    }
    for service in services {
        if (hooks.service)(&[service.scope, "is-active", service.name]) == super::EXIT_OK {
            return true;
        }
    }
    false
}

/// (install advice, packages) for the portal frontend the running
/// provider declares, mirroring `portalFrontendCheck`.
pub(crate) fn portal_frontend_check(hooks: &super::Hooks) -> (String, Vec<String>) {
    let Some((_name, backend)) = (hooks.portal_caps)() else {
        return (String::new(), Vec::new());
    };
    let pkgs = super::report::portal_frontends(&backend);
    if pkgs.is_empty() {
        return (String::new(), Vec::new());
    }
    ((hooks.install_advice)(&pkgs), pkgs)
}

pub(crate) fn reconcile_session_components(
    _check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let (name, live) = (hooks.wm_detect)();
    if name.is_empty() || !live {
        return super::ok_res(redku_i18n::t("no running window manager provider"));
    }
    let (portal_fix, portal_pkgs) = portal_frontend_check(hooks);
    let mut checks: Vec<SessionComponent> = vec![SessionComponent {
        role: redku_i18n::t("authentication agent").to_string(),
        fix: (hooks.install_advice)(&["polkit-gnome".to_string()]),
        packages: [
            "hyprpolkitagent",
            "polkit-gnome",
            "polkit-kde-agent",
            "lxsession",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        services: Vec::new(),
    }];
    if !portal_pkgs.is_empty() {
        checks.push(SessionComponent {
            role: redku_i18n::t("desktop portal").to_string(),
            fix: portal_fix,
            packages: portal_pkgs,
            services: vec![SessionService {
                scope: "--user",
                name: "xdg-desktop-portal",
            }],
        });
    }
    checks.push(SessionComponent {
        role: redku_i18n::t("audio server").to_string(),
        fix: (hooks.install_advice)(&["pipewire".to_string(), "wireplumber".to_string()]),
        packages: vec!["pipewire".to_string()],
        services: vec![
            SessionService {
                scope: "--user",
                name: "pipewire",
            },
            SessionService {
                scope: "--user",
                name: "wireplumber",
            },
        ],
    });
    checks.push(SessionComponent {
        role: redku_i18n::t("network manager").to_string(),
        fix: (hooks.install_advice)(&["networkmanager".to_string()]),
        packages: vec!["networkmanager".to_string()],
        services: vec![SessionService {
            scope: "--system",
            name: "NetworkManager",
        }],
    });

    let mut missing: Vec<String> = Vec::new();
    for check in &checks {
        if session_component_present(hooks, &check.packages, &check.services) {
            continue;
        }
        if check.fix.is_empty() {
            missing.push(check.role.clone());
        } else {
            missing.push(format!("{} [{}]", check.role, check.fix));
        }
    }
    if missing.is_empty() {
        return super::ok_res(redku_i18n::t("desktop session components present"));
    }
    super::warn_res(redku_i18n::tf("missing: %s", &[&missing.join("; ")]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn component_hooks(installed: &[&str], active: &[&str]) -> super::super::Hooks {
        let installed: Vec<String> = installed.iter().map(|s| s.to_string()).collect();
        let active: Vec<String> = active.iter().map(|s| s.to_string()).collect();
        super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), true)),
            portal_caps: Rc::new(|| Some(("hyprland".to_string(), "hyprland".to_string()))),
            package_installed: Rc::new(move |name: &str| installed.iter().any(|n| n == name)),
            service: Rc::new(move |args: &[&str]| {
                if args[1] == "is-active" && active.iter().any(|n| n == args[2]) {
                    super::super::EXIT_OK
                } else {
                    super::super::EXIT_FALSE
                }
            }),
            install_advice: Rc::new(|names: &[String]| format!("sudo install {}", names.join(" "))),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn session_components_all_present_is_ok() {
        let hooks = component_hooks(
            &[
                "hyprpolkitagent",
                "xdg-desktop-portal-hyprland",
                "pipewire",
                "networkmanager",
            ],
            &[],
        );
        let result = reconcile_session_components(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn session_components_missing_warns_with_advice() {
        let hooks = component_hooks(&[], &[]);
        let result = reconcile_session_components(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("authentication agent"), "{result:?}");
        assert!(result.detail.contains("desktop portal"), "{result:?}");
        assert!(result.detail.contains("sudo install"), "{result:?}");
    }

    #[test]
    fn session_components_running_service_counts_as_present() {
        let hooks = component_hooks(&[], &["pipewire", "NetworkManager"]);
        let result = reconcile_session_components(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(!result.detail.contains("audio server"), "{result:?}");
        assert!(!result.detail.contains("network manager"), "{result:?}");
    }

    #[test]
    fn session_components_no_provider_is_ok() {
        let mut hooks = component_hooks(&[], &[]);
        hooks.wm_detect = Rc::new(|| (String::new(), false));
        let result = reconcile_session_components(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
