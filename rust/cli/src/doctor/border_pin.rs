//! The stale window-border pin, mirroring
//! `doctor/reconcile_border_pin.go`: while colours are
//! palette-driven the generated settings.lua must omit
//! col.active_border so the palette wins. A settings.lua generated
//! before that rule carries a hard pin forever, because the file
//! only regenerates when the user changes a Hub setting. The
//! provider re-emits it from the neutral store, then reloads
//! config-only. Silent when colours are user-fixed.

use std::path::PathBuf;

/// What the verdict needs, lifted so [`plan_border_pin`] is pure.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BorderPinState {
    pub palette_driven: bool,
    pub settings_lua: String,
    pub provider_ready: bool,
}

fn gather_border_pin(hooks: &super::Hooks) -> BorderPinState {
    let settings_path = PathBuf::from(crate::sys::config_home()).join("hypr/settings.lua");
    BorderPinState {
        palette_driven: theme_follows_palette() && store_border_follows_palette(),
        settings_lua: std::fs::read_to_string(&settings_path).unwrap_or_default(),
        provider_ready: redku_wm::Client::open().available(),
    }
    .with_hooks(hooks)
}

impl BorderPinState {
    fn with_hooks(self, _hooks: &super::Hooks) -> BorderPinState {
        self
    }
}

/// Colours come from a live palette when theme.json follows the
/// wallpaper (absent file defaults to following) or shell.json locks
/// a named static scheme.
fn theme_follows_palette() -> bool {
    let config = crate::sys::config_home();
    let mut follow = true;
    let theme_path = PathBuf::from(&config).join("redku/theme.json");
    if let Ok(body) = std::fs::read_to_string(&theme_path) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(value) = parsed.get("followWallpaper").and_then(|v| v.as_bool()) {
                follow = value;
            }
        }
    }
    if follow {
        return true;
    }
    let shell_path = PathBuf::from(&config).join("redku/shell.json");
    if let Ok(body) = std::fs::read_to_string(&shell_path) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(theme) = parsed
                .get("theme")
                .and_then(|theme| theme.get("theme"))
                .and_then(|value| value.as_str())
            {
                if !matches!(theme, "" | "Default" | "Wallpaper") {
                    return true;
                }
            }
        }
    }
    false
}

/// desktop.appearance.borderFollowsPalette from the neutral store,
/// defaulting on when the file or key is absent.
fn store_border_follows_palette() -> bool {
    let path = PathBuf::from(crate::sys::config_home()).join("redku/desktop.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return true;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&body) else {
        return true;
    };
    parsed
        .get("desktop")
        .and_then(|desktop| desktop.get("appearance"))
        .and_then(|appearance| appearance.get("borderFollowsPalette"))
        .and_then(|value| value.as_bool())
        .unwrap_or(true)
}

fn repair_border_pin(hooks: &super::Hooks) -> Result<(), String> {
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    (hooks.provider_apply)(&store)?;
    // Best-effort; a headless run has no compositor to reload.
    let _ = redku_wm::Client::open().act("config.reload", &["config-only"]);
    Ok(())
}

pub(crate) fn has_stale_border_pin(settings_lua: &str) -> bool {
    settings_lua
        .lines()
        .any(|line| line.contains("[\"col.active_border\"]") && !line.contains("wc.active"))
}

/// Turns observed state into a result. Pure.
pub(crate) fn plan_border_pin(
    state: &BorderPinState,
    check_only: bool,
    repair: &dyn Fn() -> Result<(), String>,
) -> super::RecResult {
    if !state.palette_driven {
        return super::ok_res(redku_i18n::t(
            "window colours are user-fixed; a pinned border is the chosen look",
        ));
    }
    if !has_stale_border_pin(&state.settings_lua) {
        return super::ok_res(redku_i18n::t(
            "no stale border pin; the palette drives the window border",
        ));
    }
    if !state.provider_ready {
        return super::warn_res(redku_i18n::t("settings.lua pins col.active_border while colours follow the palette, and no window manager provider is installed to regenerate it; the border is stuck on a stale colour"))
            .with_fix("redku update");
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "settings.lua pins col.active_border while colours follow the palette, so the window border is stuck on a stale colour",
        ))
        .with_fix(redku_i18n::t("redku doctor regenerates it via the provider"));
    }
    if let Err(err) = repair() {
        return super::fail_res(redku_i18n::tf(
            "could not regenerate settings.lua: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    super::fixed_res(redku_i18n::t(
        "regenerated settings.lua; the window border follows the palette again",
    ))
}

pub(crate) fn reconcile_border_pin(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let state = gather_border_pin(hooks);
    plan_border_pin(&state, check_only, &|| repair_border_pin(hooks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(palette: bool, lua: &str, ready: bool) -> BorderPinState {
        BorderPinState {
            palette_driven: palette,
            settings_lua: lua.to_string(),
            provider_ready: ready,
        }
    }

    const STALE: &str =
        "hl.config({ general = { [\"col.active_border\"] = \"rgba(255,0,0ff)\" } })\n";
    const FRESH: &str = "hl.config({ general = { [\"col.active_border\"] = \"wc.active\" } })\n";

    #[test]
    fn plan_border_pin_cases() {
        let ok_repair = || Ok(());
        // User-fixed colours: silent even with a pin.
        let result = plan_border_pin(&state(false, STALE, true), false, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // Palette-driven with a palette-following pin: fine.
        let result = plan_border_pin(&state(true, FRESH, true), false, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // Stale pin, no provider: warn.
        let result = plan_border_pin(&state(true, STALE, false), false, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        // Stale pin, check-only: would-fix.
        let result = plan_border_pin(&state(true, STALE, true), true, &ok_repair);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        // Stale pin, repair runs.
        let repaired = std::cell::Cell::new(false);
        let result = plan_border_pin(&state(true, STALE, true), false, &|| {
            repaired.set(true);
            Ok(())
        });
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(repaired.get());
        // Repair failure surfaces.
        let result = plan_border_pin(
            &state(true, STALE, true),
            false,
            &|| Err("boom".to_string()),
        );
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
    }

    #[test]
    fn has_stale_border_pin_cases() {
        assert!(has_stale_border_pin(STALE));
        assert!(!has_stale_border_pin(FRESH));
        assert!(!has_stale_border_pin("hl.config({})\n"));
    }
}
