//! The GPU render pin and its panel risk, mirroring
//! `doctor/reconcile_gpu_pin.go` and
//! `doctor/reconcile_gpu_pin_panel.go`: Aquamarine can lose an iGPU
//! panel when a dGPU-first pin crosses GPUs, and a stale pin keeps
//! the discrete GPU awake at idle. The verdict comes from
//! redku-gpu itself.

use std::path::PathBuf;

const DRM_ROOT: &str = "/sys/class/drm";

fn gpu_pin_supported() -> bool {
    for name in redku_wm::detect::providers() {
        if !redku_wm::detect::gpu_pin_file(name).is_empty()
            && redku_wm::detect::session_gap(name) != "compositor"
        {
            return true;
        }
    }
    false
}

fn gpu_pin_verdict() -> Result<String, String> {
    let out = crate::sys::run_out("redku-gpu", &["check-pin"])?;
    Ok(out.trim().to_string())
}

fn gpu_pin_disable() -> Result<(), String> {
    crate::sys::run_quiet("redku-gpu", &["disable"])
}

fn gpu_pin_persist() -> Result<(), String> {
    crate::sys::run_quiet("redku-gpu", &["persist"])
}

/// Turns the tool's verdict into a result. Pure over its inputs, so
/// every branch is unit-testable without a real config or GPU.
pub(crate) fn plan_gpu_pin(
    verdict: Result<String, String>,
    check_only: bool,
    disable: &dyn Fn() -> Result<(), String>,
    persist: &dyn Fn() -> Result<(), String>,
) -> super::RecResult {
    let verdict = match verdict {
        Ok(verdict) => verdict,
        Err(err) => {
            // No redku-gpu on PATH (partial install) or the probe
            // failed: nothing this check can safely audit.
            return super::ok_res(redku_i18n::tf(
                "redku-gpu is not available to audit the render pin (%v)",
                &[&err],
            ));
        }
    };
    match verdict.as_str() {
        "ok" => super::ok_res(redku_i18n::t(
            "the Hyprland GPU render pin matches redku-gpu policy",
        )),
        "forced" => super::ok_res(redku_i18n::t(
            "the GPU render pin is a deliberate REDKU_GPU_FORCE override; kept",
        )),
        "missing-pin" => {
            if check_only {
                return super::would_res(redku_i18n::t(
                    "gpu.lua carries no render pin, but redku-gpu can safely pin the strongest GPU. `redku-gpu persist` writes the pin (takes effect on the next Hyprland login; keep compositor selection instead with `redku-gpu mode hybrid`)",
                ));
            }
            if let Err(err) = persist() {
                return super::fail_res(redku_i18n::tf(
                    "could not write the GPU render pin: %v (write it by hand with `redku-gpu persist`)",
                    &[&err],
                ));
            }
            super::fixed_res(redku_i18n::t(
                "pinned the strongest panel-safe GPU as the primary renderer for the next Hyprland login (opt out with `redku-gpu mode hybrid`)",
            ))
        }
        _ if verdict.starts_with("unsafe-pin") => {
            let slot = verdict.trim_start_matches("unsafe-pin").trim();
            if check_only {
                return super::would_res(redku_i18n::tf(
                    "gpu.lua puts %s first while the connected internal panel is wired to another GPU. Aquamarine's cross-GPU scanout can leave that panel black at login or after DPMS; `redku-gpu disable` returns selection to the compositor on the next Hyprland login",
                    &[&slot],
                ));
            }
            if let Err(err) = disable() {
                return super::fail_res(redku_i18n::tf(
                    "could not clear the unsafe GPU render pin: %v (clear it by hand with `redku-gpu disable`)",
                    &[&err],
                ));
            }
            super::fixed_res(redku_i18n::tf(
                "cleared the unsafe GPU render pin on %s; Hyprland will choose the panel-safe renderer on the next login",
                &[&slot],
            ))
        }
        _ if verdict.starts_with("stale-pin") => {
            let slot = verdict.trim_start_matches("stale-pin").trim();
            if check_only {
                return super::would_res(redku_i18n::tf(
                    "gpu.lua still pins %s as the primary renderer, but this machine's stored mode says unpinned: the pin keeps the discrete GPU awake at idle. `redku-gpu disable` clears it (takes effect on the next Hyprland login; switch back with `redku-gpu mode performance`)",
                    &[&slot],
                ));
            }
            if let Err(err) = disable() {
                return super::fail_res(redku_i18n::tf(
                    "could not clear the stale GPU render pin: %v (clear it by hand with `redku-gpu disable`)",
                    &[&err],
                ));
            }
            super::fixed_res(redku_i18n::tf(
                "cleared the GPU render pin on %s; the discrete GPU can runtime-suspend after the next Hyprland login (switch back with `redku-gpu mode performance`)",
                &[&slot],
            ))
        }
        other => super::warn_res(redku_i18n::tf(
            "redku-gpu check-pin answered %s, which this redku version does not understand; update redku or run `redku-gpu status`",
            &[&quoted(other)],
        )),
    }
}

fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

pub(crate) fn reconcile_gpu_pin(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    if !gpu_pin_supported() {
        return super::ok_res(redku_i18n::t(
            "the active window manager has no render-pin capability",
        ));
    }
    let verdict = gpu_pin_verdict();
    plan_gpu_pin(verdict, check_only, &gpu_pin_disable, &gpu_pin_persist)
}

// ---- render pin vs panel driver ------------------------------------------------

/// Resolves the leftmost entry of the effective AQ_DRM_DEVICES pin
/// to its kernel driver, "" when there is no pin or it cannot be
/// resolved.
fn pin_first_driver() -> String {
    let Ok(out) = crate::sys::run_out("redku-gpu", &["order", "--effective"]) else {
        return String::new();
    };
    for entry in out.split([':', '\n']) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some(card) = drm_card_of(entry) {
            return card_driver(&card);
        }
    }
    String::new()
}

fn drm_card_of(entry: &str) -> Option<String> {
    let base = PathBuf::from(entry)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if base.starts_with("card") {
        return Some(base);
    }
    if let Ok(target) = std::fs::canonicalize(entry) {
        let base = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if base.starts_with("card") {
            return Some(base);
        }
    }
    None
}

/// The kernel driver bound to a DRM card, "" when unreadable.
fn card_driver(card: &str) -> String {
    let link = PathBuf::from(DRM_ROOT).join(card).join("device/driver");
    match std::fs::read_link(&link) {
        Ok(target) => target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// The driver of the card carrying a connected internal panel
/// (eDP/LVDS/DSI), "" on a desktop or when no panel is connected.
fn panel_driver() -> String {
    panel_driver_at(DRM_ROOT)
}

fn panel_driver_at(drm_root: &str) -> String {
    let pattern = format!("{drm_root}/card[0-9]*");
    for card_path in super::conflicting_files::glob_paths(&pattern) {
        let card = PathBuf::from(&card_path);
        let Ok(entries) = std::fs::read_dir(&card) else {
            continue;
        };
        // Connectors are siblings of the card dir in practice:
        // /sys/class/drm/card0-eDP-1 sits beside card0. Scan the
        // parent listing for this card's connectors.
        let parent = card.parent().unwrap_or(std::path::Path::new(drm_root));
        let card_name = card
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let _ = entries;
        let Ok(siblings) = std::fs::read_dir(parent) else {
            continue;
        };
        for entry in siblings.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&format!("{card_name}-")) {
                continue;
            }
            if !name.contains("-eDP-") && !name.contains("-LVDS-") && !name.contains("-DSI-") {
                continue;
            }
            let status =
                super::report::read_file_safe(&entry.path().join("status").to_string_lossy());
            if status.trim() == "connected" {
                return card_driver_at(drm_root, &card_name);
            }
        }
    }
    String::new()
}

fn card_driver_at(drm_root: &str, card: &str) -> String {
    let link = PathBuf::from(drm_root).join(card).join("device/driver");
    std::fs::read_link(&link)
        .ok()
        .and_then(|target| {
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_default()
}

/// The pure verdict: a laptop whose connected panel sits on a
/// non-NVIDIA card while the render pin puts NVIDIA first is the
/// hazard combination.
pub(crate) fn render_pin_panel_risk(laptop: bool, panel_driver: &str, pin_first: &str) -> bool {
    laptop && !panel_driver.is_empty() && pin_first == "nvidia" && panel_driver != "nvidia"
}

pub(crate) fn reconcile_render_pin_panel(
    _check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    if !gpu_pin_supported() {
        return super::ok_res(redku_i18n::t(
            "the active window manager has no render-pin capability",
        ));
    }
    let pin = pin_first_driver();
    let panel = panel_driver();
    if !render_pin_panel_risk(super::dgpu_panel::is_laptop(), &panel, &pin) {
        return super::ok_res(redku_i18n::t(
            "no NVIDIA-first render pin over a non-NVIDIA panel",
        ));
    }
    super::note_res(redku_i18n::tf(
        "render pin puts NVIDIA first while the panel is driven by %s (reverse PRIME); this can leave the panel black at login or after DPMS (#270)",
        &[&panel],
    ))
    .with_fix(redku_i18n::t(
        "if the panel stays black, `redku-gpu mode hybrid` renders on the panel's GPU; a hardware MUX set to discrete removes the cross-GPU path",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn plan_gpu_pin_cases() {
        let ok_disable = || Ok(());
        let ok_persist = || Ok(());

        // ok / forced: quiet.
        for verdict in ["ok", "forced"] {
            let result = plan_gpu_pin(Ok(verdict.to_string()), false, &ok_disable, &ok_persist);
            assert_eq!(
                result.status,
                super::super::RecStatus::Ok,
                "{verdict}: {result:?}"
            );
        }
        // Probe failure: ok with the reason named.
        let result = plan_gpu_pin(
            Err("exit status 1".to_string()),
            false,
            &ok_disable,
            &ok_persist,
        );
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("exit status 1"), "{result:?}");

        // missing-pin check-only and apply.
        let result = plan_gpu_pin(
            Ok("missing-pin".to_string()),
            true,
            &ok_disable,
            &ok_persist,
        );
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let persisted = Cell::new(false);
        let result = plan_gpu_pin(Ok("missing-pin".to_string()), false, &ok_disable, &|| {
            persisted.set(true);
            Ok(())
        });
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(persisted.get());

        // unsafe-pin with slot.
        let result = plan_gpu_pin(
            Ok("unsafe-pin /dev/dri/card1".to_string()),
            false,
            &ok_disable,
            &ok_persist,
        );
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(result.detail.contains("/dev/dri/card1"), "{result:?}");

        // stale-pin check-only must not disable.
        let disabled = Cell::new(false);
        let result = plan_gpu_pin(
            Ok("stale-pin /dev/dri/card1".to_string()),
            true,
            &|| {
                disabled.set(true);
                Ok(())
            },
            &ok_persist,
        );
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!disabled.get());

        // Unknown verdict warns.
        let result = plan_gpu_pin(Ok("mystery".to_string()), false, &ok_disable, &ok_persist);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");

        // Disable failure surfaces as fail.
        let result = plan_gpu_pin(
            Ok("stale-pin /dev/dri/card0".to_string()),
            false,
            &|| Err("boom".to_string()),
            &ok_persist,
        );
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
    }

    #[test]
    fn render_pin_panel_risk_cases() {
        assert!(render_pin_panel_risk(true, "amdgpu", "nvidia"));
        assert!(!render_pin_panel_risk(false, "amdgpu", "nvidia"));
        assert!(!render_pin_panel_risk(true, "", "nvidia"));
        assert!(!render_pin_panel_risk(true, "nvidia", "nvidia"));
        assert!(!render_pin_panel_risk(true, "amdgpu", "amdgpu"));
    }
}
