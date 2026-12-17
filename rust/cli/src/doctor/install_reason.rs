//! Package install reasons, mirroring
//! `doctor/reconcile_install_reason.go`: a desktop part the installer
//! or a hand-typed `pacman -S` marked explicit stays behind when the
//! desktop is removed. Only our own packages that redku-desktop
//! requires change; the desktop packages themselves keep their
//! reason. "Ours" is the `[redku]` repo list when that repo is set
//! up, else the redku-/ryoku- prefixed names required by the desktop.

const DESKTOP_PACKAGE: &str = "redku-desktop";

/// The explicitly installed packages `pacman -Qei` reports that are
/// required by the desktop, are ours, and are not desktop packages
/// themselves.
pub(crate) fn mismarked_parts(info: &str, ours: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut name = String::new();
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key.trim() {
            "Name" => name = value.trim().to_string(),
            "Required By" => {
                let wanted = value
                    .split_whitespace()
                    .any(|by| by.starts_with(DESKTOP_PACKAGE));
                if wanted
                    && ours.iter().any(|our| our == &name)
                    && !name.starts_with(DESKTOP_PACKAGE)
                {
                    out.push(name.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// Our own package names: the `[redku]` repo list when the repo is
/// configured, else every redku-/ryoku- prefixed package name the
/// explicit-install listing reports. The desktop packages are in
/// both lists and are filtered out by `mismarked_parts`.
fn own_packages(info: &str) -> Vec<String> {
    if let Ok(list) = crate::sys::run_out("pacman", &["-Slq", "redku"]) {
        let names: Vec<String> = list
            .split_whitespace()
            .map(|name| name.to_string())
            .collect();
        if !names.is_empty() {
            return names;
        }
    }
    prefixed_names(info)
}

/// The redku-/ryoku- prefixed package names in a `pacman -Qei` listing.
fn prefixed_names(info: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() == "Name" {
            let name = value.trim();
            if name.starts_with("redku-") || name.starts_with("ryoku-") {
                names.push(name.to_string());
            }
        }
    }
    names
}

pub(crate) fn reconcile_install_reason(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    if crate::sys::look_path("pacman").is_none() {
        return super::ok_res(redku_i18n::t("pacman is not available here"));
    }
    let info = match crate::sys::run_out("env", &["LC_ALL=C", "pacman", "-Qei"]) {
        Ok(info) => info,
        Err(err) => {
            return super::note_res(redku_i18n::tf(
                "could not read install reasons: %v",
                &[&err],
            ));
        }
    };
    let ours = own_packages(&info);
    let parts = mismarked_parts(&info, &ours);
    if parts.is_empty() {
        return super::ok_res(redku_i18n::t(
            "the desktop's parts are recorded as dependencies",
        ));
    }
    let names = parts.join(", ");
    if check_only {
        return super::would_res(redku_i18n::tf(
            "recorded as chosen by you, though the desktop brought them: %s",
            &[&names],
        ));
    }
    let mut args: Vec<&str> = vec!["pacman", "-D", "--asdeps"];
    args.extend(parts.iter().map(String::as_str));
    match crate::sys::run("sudo", &args) {
        Ok(()) => super::fixed_res(redku_i18n::tf(
            "recorded as dependencies of the desktop: %s",
            &[&names],
        )),
        Err(err) => super::warn_res(redku_i18n::tf(
            "could not change the install reason of %s: %v",
            &[&names, &err],
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mismarked_parts_cases() {
        let info = "Name            : hyprland\n\
                    Required By     : redku-desktop-hyprland\n\
                    \n\
                    Name            : redku-cursors\n\
                    Required By     : redku-desktop\n\
                    \n\
                    Name            : redku-desktop-niri\n\
                    Required By     : redku-desktop\n\
                    \n\
                    Name            : redku-dictation\n\
                    Required By     : redku-dictation-vulkan\n\
                    \n\
                    Name            : ryotunes\n\
                    Required By     : None\n";
        let ours: Vec<String> = [
            "redku-cursors",
            "redku-desktop-niri",
            "redku-dictation",
            "ryotunes",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            mismarked_parts(info, &ours),
            vec!["redku-cursors".to_string()]
        );
    }

    #[test]
    fn own_packages_fallback_prefixes() {
        let info = "Name            : redku-desktop\n\
                    Required By     : None\n\
                    \n\
                    Name            : ryoku-extra\n\
                    Required By     : redku-desktop\n\
                    \n\
                    Name            : qt6-base\n\
                    Required By     : redku-desktop\n";
        let ours = prefixed_names(info);
        assert_eq!(
            ours,
            vec!["redku-desktop".to_string(), "ryoku-extra".to_string()]
        );
        assert_eq!(
            mismarked_parts(info, &ours),
            vec!["ryoku-extra".to_string()]
        );
    }
}
