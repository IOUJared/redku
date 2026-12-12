//! A phantom Wayland output, mirroring
//! `doctor/reconcile_phantom_output.go`: the compositor enables
//! every connector it reports as connected, including one with no
//! display on it. The tell is an enabled, non-internal output
//! whose EDID is empty and whose physical size is zero, while a
//! genuinely real display is present. Report-only.

/// Whether a connector name is a built-in laptop panel
/// (eDP/LVDS/DSI); those are always real, never phantoms.
pub(crate) fn is_internal_panel(name: &str) -> bool {
    ["eDP-", "LVDS-", "DSI-"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Whether an enabled output is almost certainly a ghost:
/// non-internal, no EDID (empty make and model), zero physical
/// size.
pub(crate) fn looks_phantom(output: &redku_wm::protocol::Output) -> bool {
    !output.disabled
        && !is_internal_panel(&output.name)
        && output.make.trim().is_empty()
        && output.model.trim().is_empty()
        && output.physical_width <= 0
}

/// Turns the output list into a result. Pure.
pub(crate) fn plan_phantom_output(monitors: &[redku_wm::protocol::Output]) -> super::RecResult {
    let mut ghosts: Vec<String> = Vec::new();
    let mut real_enabled = 0usize;
    for monitor in monitors {
        if monitor.disabled {
            continue;
        }
        if looks_phantom(monitor) {
            ghosts.push(monitor.name.clone());
        } else {
            real_enabled += 1;
        }
    }
    if ghosts.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no phantom outputs; every enabled display reports a real EDID",
        ));
    }
    // A machine whose only enabled output is EDID-less is running on
    // that panel: its real, if quirky, screen, not a phantom.
    if real_enabled == 0 {
        return super::ok_res(redku_i18n::t(
            "the sole enabled output has no EDID; treating it as a real display, not a phantom",
        ));
    }
    let names = ghosts.join(", ");
    let line = format!(
        "hl.monitor({{ output = \"{}\", disabled = true }})",
        ghosts[0]
    );
    super::warn_res(redku_i18n::tf(
        "a phantom Wayland output is enabled with no display on it: %s (no EDID, zero physical size). Windows can open onto this blank second desktop and get lost; it is usually a dual-GPU, KVM, or dock connector the compositor lit through the catch-all monitor rule",
        &[&names],
    ))
    .with_fix(redku_i18n::tf(
        "turn it off in ~/.config/hypr/monitors_user.lua (one line per output): %s. If it is really a display with a broken EDID, force its mode there instead",
        &[&line],
    ))
}

pub(crate) fn reconcile_phantom_output(
    _check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    if !(hooks.wm_detect)().1 {
        return super::ok_res(redku_i18n::t(
            "no live session; phantom outputs cannot be checked",
        ));
    }
    let monitors = (hooks.gather_monitors)();
    plan_phantom_output(&monitors)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(
        name: &str,
        make: &str,
        model: &str,
        width: i32,
        disabled: bool,
    ) -> redku_wm::protocol::Output {
        redku_wm::protocol::Output {
            name: name.to_string(),
            make: make.to_string(),
            model: model.to_string(),
            physical_width: width as i64,
            disabled,
            ..redku_wm::protocol::Output::default()
        }
    }

    #[test]
    fn plan_phantom_output_cases() {
        let real = output("eDP-1", "BOE", "Panel", 300, false);
        let ghost = output("DP-2", "", "", 0, false);

        // Healthy: real panel only.
        let result = plan_phantom_output(std::slice::from_ref(&real));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Ghost beside a real display: warn with the pin-off line.
        let result = plan_phantom_output(&[real.clone(), ghost.clone()]);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("DP-2"), "{result:?}");
        assert!(result.remedy.contains("disabled = true"), "{result:?}");

        // Ghost alone: treated as the real (quirky) panel.
        let result = plan_phantom_output(std::slice::from_ref(&ghost));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("sole enabled output"), "{result:?}");

        // Disabled ghost: ignored.
        let mut disabled_ghost = ghost.clone();
        disabled_ghost.disabled = true;
        let result = plan_phantom_output(&[real, disabled_ghost]);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn looks_phantom_cases() {
        assert!(looks_phantom(&output("DP-2", "", "", 0, false)));
        assert!(!looks_phantom(&output("eDP-1", "", "", 0, false)));
        assert!(!looks_phantom(&output("DP-2", "Dell", "", 0, false)));
        assert!(!looks_phantom(&output("DP-2", "", "", 520, false)));
        assert!(!looks_phantom(&output("DP-2", "", "", 0, true)));
    }
}
