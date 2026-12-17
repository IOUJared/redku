//! Window-manager plugin builds, mirroring
//! `doctor/reconcile_wm_plugins.go`: a compositor plugin is
//! ABI-locked to the exact compositor build, so a distro bumping a
//! dependency leaves an enabled plugin no longer loading. The
//! provider owns the plugin tier (inspect and rebuild); this converges
//! the enabled plugins whose receipts no longer match, and warns
//! (without rebuilding) about plugins incompatible at runtime.
//! Gated on CapPlugins.

use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct WmPluginState {
    pub capable: bool,
    pub listed: bool,
    pub stale: Vec<String>,
    /// Incompatible at runtime; no local rebuild would help.
    pub mismatch: Vec<String>,
    pub enabled: i32,
    pub toolchain: bool,
    pub missing: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct PluginRoster {
    #[serde(default)]
    toolchain: PluginToolchain,
    #[serde(default)]
    plugins: Vec<PluginEntry>,
}

#[derive(Debug, Deserialize, Default)]
struct PluginToolchain {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    missing: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct PluginEntry {
    #[serde(default)]
    id: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    installed: bool,
    #[serde(default)]
    current: bool,
    #[serde(default)]
    rebuildable: bool,
    #[serde(default)]
    status: String,
}

fn gather_wm_plugins(hooks: &super::Hooks) -> WmPluginState {
    let mut state = WmPluginState::default();
    if !(hooks.provider_can_plugins)() {
        return state;
    }
    state.capable = true;
    // The interactive list can load enabled plugins. A check must not.
    let Ok(out) = (hooks.provider_plugins)(&["inspect"]) else {
        return state;
    };
    parse_wm_plugin_roster(&out)
}

fn parse_wm_plugin_roster(out: &[u8]) -> WmPluginState {
    let mut state = WmPluginState {
        capable: true,
        ..WmPluginState::default()
    };
    let Ok(roster) = serde_json::from_slice::<PluginRoster>(out) else {
        return state;
    };
    state.listed = true;
    state.toolchain = roster.toolchain.ok;
    state.missing = roster.toolchain.missing;
    for plugin in &roster.plugins {
        if !plugin.enabled {
            continue;
        }
        state.enabled += 1;
        if plugin.installed && !plugin.current && plugin.rebuildable {
            state.stale.push(plugin.id.clone());
        } else if plugin.installed && plugin.status == "stale" {
            state.mismatch.push(plugin.id.clone());
        }
    }
    state.stale.sort();
    state.mismatch.sort();
    state
}

fn repair_wm_plugins(
    hooks: &super::Hooks,
    ids: &[String],
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut argv: Vec<&str> = vec!["rebuild", "--stale"];
    argv.extend(ids.iter().map(String::as_str));
    let out = (hooks.provider_plugins)(&argv)?;
    #[derive(Deserialize, Default)]
    struct RepairResult {
        #[serde(default)]
        failed: std::collections::HashMap<String, String>,
    }
    let parsed: RepairResult = serde_json::from_slice(&out)
        .map_err(|err| redku_i18n::tf("unreadable builder result: %v", &[&err]))?;
    Ok(parsed.failed)
}

/// Turns observed state into a result. Pure apart from the repair
/// callback.
pub(crate) type PluginRepairFn<'a> =
    dyn Fn(&[String]) -> Result<std::collections::HashMap<String, String>, String> + 'a;

pub(crate) fn plan_wm_plugins(
    state: &WmPluginState,
    check_only: bool,
    hooks: &super::Hooks,
    repair: &PluginRepairFn<'_>,
) -> super::RecResult {
    let mut res = plan_plugin_rebuild(state, check_only, hooks, repair);
    if state.mismatch.is_empty() {
        return res;
    }
    let detail = redku_i18n::tf(
        "plugins incompatible with the running compositor: %s",
        &[&state.mismatch.join(", ")],
    );
    if res.status == super::RecStatus::Ok || res.status == super::RecStatus::Fixed {
        if res.status == super::RecStatus::Fixed {
            let detail = format!("{}. {}", res.detail, detail);
            return super::warn_res(detail).with_fix(redku_i18n::t(
                "update the compositor and plugins together, then log out and back in",
            ));
        }
        return super::warn_res(detail).with_fix(redku_i18n::t(
            "update the compositor and plugins together, then log out and back in",
        ));
    }
    res.detail = format!("{}. {}", res.detail, detail);
    res
}

fn plan_plugin_rebuild(
    state: &WmPluginState,
    check_only: bool,
    hooks: &super::Hooks,
    repair: &PluginRepairFn<'_>,
) -> super::RecResult {
    if !state.capable {
        return super::ok_res(redku_i18n::t("the window manager has no plugin support"));
    }
    if !state.listed {
        return super::note_res(redku_i18n::t(
            "plugin builds not checked (no headers or the provider did not answer)",
        ));
    }
    if state.stale.is_empty() {
        if state.enabled == 0 {
            return super::ok_res(redku_i18n::t("no plugin enabled"));
        }
        return super::ok_res(redku_i18n::tf(
            "%d enabled plugin(s) built for the installed compositor",
            &[&state.enabled],
        ));
    }
    let list = state.stale.join(", ");
    let toolchain_advice = if super::has_pacman(hooks) {
        redku_i18n::t(
            "sudo pacman -S --needed base-devel cmake git, then Settings > Plugins > Rebuild",
        )
        .to_string()
    } else {
        redku_i18n::tf(
            "%s, then Settings > Plugins > Rebuild",
            &[&(hooks.install_advice)(&[
                "base-devel".to_string(),
                "cmake".to_string(),
                "git".to_string(),
            ])],
        )
    };
    if !state.toolchain {
        return super::warn_res(redku_i18n::tf(
            "enabled plugin(s) built for another compositor build and this box cannot rebuild them (missing %s): %s",
            &[&state.missing.join(", "), &list],
        ))
        .with_fix(toolchain_advice);
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "enabled plugin(s) built for another compositor build: %s",
            &[&list],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor rebuilds them through the provider",
        ));
    }
    let failed = match repair(&state.stale) {
        Ok(failed) => failed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not rebuild plugins (%s): %v",
                &[&list, &err],
            ))
            .with_fix(redku_i18n::t(
                "open Settings > Plugins and use Rebuild, which shows the build log",
            ));
        }
    };
    if !failed.is_empty() {
        let mut names: Vec<String> = failed
            .iter()
            .map(|(id, why)| format!("{id}: {why}"))
            .collect();
        names.sort();
        return super::fail_res(redku_i18n::tf(
            "rebuilt plugins, except %s",
            &[&names.join("; ")],
        ))
        .with_fix(redku_i18n::t(
            "open Settings > Plugins and use Rebuild, which shows the build log",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "rebuilt plugin(s) for the installed compositor: %s",
        &[&list],
    ))
}

pub(crate) fn reconcile_wm_plugins(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let state = gather_wm_plugins(hooks);
    plan_wm_plugins(&state, check_only, hooks, &|ids| {
        repair_wm_plugins(hooks, ids)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::rc::Rc;

    fn hooks_for(capable: bool) -> super::super::Hooks {
        super::super::Hooks {
            provider_can_plugins: Rc::new(move || capable),
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            ..super::super::Hooks::default()
        }
    }

    fn stale_state() -> WmPluginState {
        WmPluginState {
            capable: true,
            listed: true,
            stale: vec!["hyprbars".to_string()],
            mismatch: Vec::new(),
            enabled: 1,
            toolchain: true,
            missing: Vec::new(),
        }
    }

    #[test]
    fn roster_splits_stale_from_runtime_mismatch() {
        let roster = br#"{
            "toolchain": {"ok": true, "missing": []},
            "plugins": [
                {"id":"headers-ready","enabled":true,"installed":true,"current":true,"rebuildable":true,"status":"stale"},
                {"id":"no-source","enabled":true,"installed":true,"current":false,"rebuildable":false,"status":"stale"},
                {"id":"off","enabled":false,"installed":true,"current":false,"rebuildable":true,"status":"stale"},
                {"id":"works","enabled":true,"installed":true,"current":true,"rebuildable":true,"status":"running"},
                {"id":"rebuildable","enabled":true,"installed":true,"current":false,"rebuildable":true,"status":"stale"}
            ]}"#;
        let state = parse_wm_plugin_roster(roster);
        assert_eq!(state.mismatch.join(","), "headers-ready,no-source");
        assert_eq!(state.stale, vec!["rebuildable".to_string()]);
        assert_eq!(state.enabled, 4);

        let hooks = hooks_for(true);
        // Mismatch alone is a warning in both modes: nothing to rebuild.
        let mut mismatch_only = state.clone();
        mismatch_only.stale.clear();
        for check_only in [true, false] {
            let result = plan_wm_plugins(&mismatch_only, check_only, &hooks, &|_ids| {
                Ok(HashMap::new())
            });
            assert_eq!(
                result.status,
                super::super::RecStatus::Warn,
                "check_only={check_only}: {result:?}"
            );
            assert!(
                result.detail.contains("headers-ready"),
                "check_only={check_only}: {result:?}"
            );
            assert!(!result.remedy.is_empty(), "check_only={check_only}");
        }
        // Rebuilding the stale one does not clear the mismatch warning,
        // and the repair is only ever handed the stale ids.
        let repaired = std::cell::RefCell::new(Vec::new());
        let result = plan_wm_plugins(&state, false, &hooks, &|ids| {
            repaired.borrow_mut().extend(ids.iter().cloned());
            Ok(HashMap::new())
        });
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("rebuildable"), "{result:?}");
        assert!(result.detail.contains("no-source"), "{result:?}");
        assert_eq!(repaired.borrow().clone(), vec!["rebuildable".to_string()]);
    }

    #[test]
    fn plan_wm_plugins_cases() {
        let hooks = hooks_for(true);
        let ok_repair = |_ids: &[String]| Ok(HashMap::new());

        // Not capable.
        let result = plan_wm_plugins(&WmPluginState::default(), false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Not listed.
        let state = WmPluginState {
            capable: true,
            ..WmPluginState::default()
        };
        let result = plan_wm_plugins(&state, false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Note, "{result:?}");

        // Nothing enabled.
        let mut state = stale_state();
        state.stale.clear();
        state.enabled = 0;
        let result = plan_wm_plugins(&state, false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("no plugin enabled"), "{result:?}");

        // Current builds.
        let mut state = stale_state();
        state.stale.clear();
        let result = plan_wm_plugins(&state, false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");

        // Stale + check-only.
        let result = plan_wm_plugins(&stale_state(), true, &hooks, &ok_repair);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        // Stale + toolchain missing.
        let mut state = stale_state();
        state.toolchain = false;
        state.missing = vec!["cmake".to_string()];
        let result = plan_wm_plugins(&state, false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(
            result
                .remedy
                .contains("pacman -S --needed base-devel cmake git"),
            "{result:?}"
        );

        // Stale + repair succeeds.
        let result = plan_wm_plugins(&stale_state(), false, &hooks, &ok_repair);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");

        // Stale + repair errors.
        let result = plan_wm_plugins(&stale_state(), false, &hooks, &|_ids| {
            Err("boom".to_string())
        });
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");

        // Stale + partial failure.
        let result = plan_wm_plugins(&stale_state(), false, &hooks, &|_ids| {
            Ok(HashMap::from([(
                "hyprbars".to_string(),
                "no headers".to_string(),
            )]))
        });
        assert_eq!(result.status, super::super::RecStatus::Failed, "{result:?}");
        assert!(result.detail.contains("hyprbars: no headers"), "{result:?}");
    }
}
