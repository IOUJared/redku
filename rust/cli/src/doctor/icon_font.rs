//! The Material Symbols icon font, mirroring `reconcileIconFont` in
//! `doctor/doctor.go`: every shell glyph is a Material Symbols
//! ligature, so without the font each icon renders as its name in
//! plain text ("network_wifi"). The package depend heals packaged
//! boxes on their next full update; this heals git-channel boxes and
//! anyone already broken today.

pub(crate) fn reconcile_icon_font(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if redku_wm::detect::detect().name.is_empty() {
        return super::ok_res(redku_i18n::t("no window manager provider"));
    }
    if (hooks.material_symbols_visible)() {
        return super::ok_res(redku_i18n::t("Material Symbols icon font installed"));
    }
    let advice = (hooks.install_advice)(&["ttf-material-symbols-variable".to_string()]);
    if check_only {
        return super::would_res(redku_i18n::t(
            "Material Symbols font missing; every shell glyph renders as its ligature name",
        ))
        .with_fix(advice);
    }
    let code = (hooks.package_install)(&["ttf-material-symbols-variable".to_string()]);
    if code != super::EXIT_OK {
        return super::fail_res(redku_i18n::tf(
            "could not install ttf-material-symbols-variable (exit %d)",
            &[&code],
        ))
        .with_fix(advice);
    }
    if !(hooks.material_symbols_visible)() {
        return super::warn_res(redku_i18n::t(
            "installed the Material Symbols font, but fontconfig cannot see it",
        ))
        .with_fix("fc-cache -f");
    }
    super::fixed_res(redku_i18n::t(
        "installed the Material Symbols icon font; `redku reload` picks it up",
    ))
}
