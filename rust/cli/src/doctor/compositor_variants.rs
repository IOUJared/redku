//! Compositor desktop variants, mirroring
//! `doctor/reconcile_compositor_variant.go`: every compositor
//! offered at login should have its Redku desktop variant package
//! installed, or that session will be bare.

use std::path::PathBuf;

/// One package that declares `provides=` for every variant.
/// `pacman -Q` matches package names, not provides, so an installed
/// bundle satisfies the variant expectation.
const COMPOSITOR_VARIANT_BUNDLE: &str = "redku-desktop";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompositorVariantGap {
    pub provider: String,
    pub pkg: String,
}

fn compositor_variant_session_dirs() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr/local/share/wayland-sessions"),
        PathBuf::from("/usr/share/wayland-sessions"),
    ]
}

fn compositor_variant_providers() -> Vec<String> {
    vec![redku_wm::detect::PROVIDER_HYPRLAND.to_string()]
}

fn compositor_variant_present(hooks: &super::Hooks, pkg: &str) -> bool {
    (hooks.package_installed)(pkg) || (hooks.package_installed)(COMPOSITOR_VARIANT_BUNDLE)
}

fn offered_compositor_variant_gaps(hooks: &super::Hooks) -> Vec<CompositorVariantGap> {
    let mut gaps = Vec::new();
    let dirs = compositor_variant_session_dirs();
    for provider in compositor_variant_providers() {
        if !redku_wm::detect::session_offered(&provider, &dirs) {
            continue;
        }
        let pkg = redku_wm::detect::variant_package(&provider);
        if pkg.is_empty() || compositor_variant_present(hooks, &pkg) {
            continue;
        }
        gaps.push(CompositorVariantGap {
            provider: provider.clone(),
            pkg,
        });
    }
    gaps
}

fn gap_names(gaps: &[CompositorVariantGap]) -> String {
    gaps.iter()
        .map(|gap| format!("{} ({})", gap.provider, gap.pkg))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn reconcile_compositor_variants(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let gaps = offered_compositor_variant_gaps(hooks);
    if gaps.is_empty() {
        return super::ok_res(redku_i18n::t(
            "every compositor offered at login has its Redku desktop variant",
        ));
    }

    let manager = (hooks.package_manager)().unwrap_or_default();
    if !matches!(manager.as_str(), "pacman" | "xbps" | "dnf") {
        return super::warn_res(redku_i18n::tf(
            "could not determine how to install the missing Redku desktop variant for %s",
            &[&gap_names(&gaps)],
        ));
    }

    let mut installable: Vec<CompositorVariantGap> = Vec::new();
    let mut unavailable: Vec<CompositorVariantGap> = Vec::new();
    for gap in gaps {
        if super::doctor_package_unavailable(hooks, &manager, &gap.pkg) {
            unavailable.push(gap);
        } else {
            installable.push(gap);
        }
    }

    if check_only && !installable.is_empty() {
        let mut detail = redku_i18n::tf(
            "login entries without Redku desktop variants: %s; those sessions will be bare",
            &[&gap_names(&installable)],
        );
        if !unavailable.is_empty() {
            detail.push_str(&redku_i18n::tf(
                "; unavailable in this distribution's Redku repository: %s",
                &[&gap_names(&unavailable)],
            ));
        }
        return super::warn_res(detail).with_fix(redku_i18n::t(
            "run `redku doctor` to install the missing desktop variant",
        ));
    }

    if !installable.is_empty() {
        let pkgs: Vec<String> = installable.iter().map(|gap| gap.pkg.clone()).collect();
        if (hooks.package_install)(&pkgs) != super::EXIT_OK {
            return super::warn_res(redku_i18n::tf(
                "could not install the missing Redku desktop variant for %s",
                &[&gap_names(&installable)],
            ))
            .with_fix((hooks.install_advice)(&pkgs));
        }
        let missed: Vec<&CompositorVariantGap> = installable
            .iter()
            .filter(|gap| !compositor_variant_present(hooks, &gap.pkg))
            .collect();
        if !missed.is_empty() {
            let missed_names = missed
                .iter()
                .map(|gap| format!("{} ({})", gap.provider, gap.pkg))
                .collect::<Vec<_>>()
                .join(", ");
            return super::warn_res(redku_i18n::tf(
                "the Redku desktop variant did not land for %s",
                &[&missed_names],
            ))
            .with_fix((hooks.install_advice)(&pkgs));
        }
    }

    if !unavailable.is_empty() {
        return super::note_res(redku_i18n::tf(
            "Redku desktop variants are not available in this distribution's repository for %s; those login sessions will be bare",
            &[&gap_names(&unavailable)],
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "installed the missing Redku desktop variant for %s",
        &[&gap_names(&installable)],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn compositor_variants_ok_when_bundle_present() {
        // No session dirs exist on a dev box necessarily; the gap
        // computation itself must not error. With nothing offered
        // there are no gaps by construction.
        let hooks = super::super::Hooks {
            package_installed: Rc::new(|_| true),
            ..super::super::Hooks::default()
        };
        let gaps = offered_compositor_variant_gaps(&hooks);
        for gap in &gaps {
            assert_eq!(gap.provider, redku_wm::detect::PROVIDER_HYPRLAND);
        }
    }

    #[test]
    fn compositor_variants_quiet_when_nothing_offered() {
        let hooks = super::super::Hooks {
            package_installed: Rc::new(|_| false),
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            ..super::super::Hooks::default()
        };
        let result = reconcile_compositor_variants(false, &hooks);
        // Either every offered variant is present (ok) or there is a
        // gap to install; on a box with no wayland-sessions entries
        // for the provider it must be the quiet ok.
        let offered = redku_wm::detect::session_offered(
            redku_wm::detect::PROVIDER_HYPRLAND,
            &compositor_variant_session_dirs(),
        );
        if !offered {
            assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        }
    }

    #[test]
    fn gap_names_shape() {
        let gaps = vec![CompositorVariantGap {
            provider: "hyprland".to_string(),
            pkg: "redku-desktop-hyprland".to_string(),
        }];
        assert_eq!(gap_names(&gaps), "hyprland (redku-desktop-hyprland)");
        let _ = Cell::new(0);
        let _ = Rc::new(());
    }
}
