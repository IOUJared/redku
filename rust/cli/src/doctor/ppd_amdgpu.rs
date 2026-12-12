//! Power-profiles-daemon vs the AMD compositor GPU, mirroring
//! `doctor/reconcile_ppd_amdgpu.go`: ppd's amdgpu_dpm action clamps
//! the GPU rendering the desktop in power-saver, and
//! amdgpu_panel_power washes panel colours via ABM. Report-only:
//! toggling ppd actions is the user's policy.

use std::collections::HashMap;

/// What the verdict needs: whether an amdgpu card drives a
/// connected connector, which provider owns the standard
/// PowerProfiles name, and ppd's optional action state.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PpdAmdgpuState {
    pub amdgpu_drives_panel: bool,
    pub provider: String,
    pub actions: HashMap<String, bool>,
    pub actions_available: bool,
}

fn gather_ppd_amdgpu(hooks: &super::Hooks) -> PpdAmdgpuState {
    let mut state = PpdAmdgpuState::default();
    let cards = super::dgpu_panel::drm_cards();
    for connected in super::dgpu_panel::connected_connector_cards() {
        if cards
            .get(&connected)
            .map(|info| info.driver == "amdgpu")
            .unwrap_or(false)
        {
            state.amdgpu_drives_panel = true;
            break;
        }
    }
    let (provider, actions, available) = (hooks.ppd_power_profiles_state)();
    state.provider = provider;
    state.actions = actions;
    state.actions_available = available;
    if available {
        state.provider = "power-profiles-daemon".to_string();
    }
    state
}

/// (provider name, actions, actions_available) from the system bus:
/// the provider identity from the connection's pid comm, and the
/// ActionsInfo property of org.freedesktop.UPower.PowerProfiles.
pub(crate) fn ppd_power_profiles_state() -> (String, HashMap<String, bool>, bool) {
    let Ok(conn) = zbus::blocking::Connection::system() else {
        return (String::new(), HashMap::new(), false);
    };
    let provider = power_profiles_provider(&conn);
    let (actions, available) = ppd_actions(&conn);
    (provider, actions, available)
}

fn power_profiles_provider(conn: &zbus::blocking::Connection) -> String {
    let reply = conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "GetConnectionUnixProcessID",
        &("org.freedesktop.UPower.PowerProfiles",),
    );
    let Ok(reply) = reply else {
        return String::new();
    };
    let body = reply.body();
    let Ok(pid) = body.deserialize::<u32>() else {
        return String::new();
    };
    let Ok(raw) = std::fs::read_to_string(format!("/proc/{pid}/comm")) else {
        return String::new();
    };
    let name = raw.trim().to_string();
    if name.starts_with("power-profiles-") {
        "power-profiles-daemon".to_string()
    } else {
        name
    }
}

fn ppd_actions(conn: &zbus::blocking::Connection) -> (HashMap<String, bool>, bool) {
    let reply = conn.call_method(
        Some("org.freedesktop.UPower.PowerProfiles"),
        "/org/freedesktop/UPower/PowerProfiles",
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &("org.freedesktop.UPower.PowerProfiles", "ActionsInfo"),
    );
    let Ok(reply) = reply else {
        return (HashMap::new(), false);
    };
    let body = reply.body();
    let Ok(value) = body.deserialize::<zbus::zvariant::OwnedValue>() else {
        return (HashMap::new(), false);
    };
    let (actions, available) = parse_ppd_actions(&value);
    (actions, available)
}

/// Parses an ActionsInfo value (a{o{sv}} style rows of Name/Enabled
/// variants) into the action map.
pub(crate) fn parse_ppd_actions(
    value: &zbus::zvariant::OwnedValue,
) -> (HashMap<String, bool>, bool) {
    use zbus::zvariant::Value;
    let Value::Array(rows) = &**value else {
        return (HashMap::new(), false);
    };
    let mut actions: HashMap<String, bool> = HashMap::new();
    for row in rows.iter() {
        let Value::Dict(dict) = row else {
            continue;
        };
        let mut name: Option<String> = None;
        let mut enabled: Option<bool> = None;
        for (key, val) in dict.iter() {
            let Value::Str(key_str) = key else {
                continue;
            };
            // Dict values arrive Variant-wrapped (a{sv}).
            let inner = match val {
                Value::Value(owned) => &**owned,
                other => other,
            };
            match key_str.as_str() {
                "Name" => {
                    if let Value::Str(text) = inner {
                        name = Some(text.as_str().to_string());
                    }
                }
                "Enabled" => {
                    if let Value::Bool(flag) = inner {
                        enabled = Some(*flag);
                    }
                }
                _ => {}
            }
        }
        if let (Some(name), Some(enabled)) = (name, enabled) {
            actions.insert(name, enabled);
        }
    }
    (actions, true)
}

/// Turns observed state into a result. Pure.
pub(crate) fn plan_ppd_amdgpu(state: &PpdAmdgpuState) -> super::RecResult {
    if state.provider != "power-profiles-daemon" || !state.actions_available {
        return super::ok_res(redku_i18n::t(
            "not applicable: the active power-profile provider does not expose power-profiles-daemon actions",
        ));
    }
    if !state.amdgpu_drives_panel {
        return super::ok_res(redku_i18n::t(
            "no amdgpu-driven panel with power-profiles-daemon actions to audit",
        ));
    }
    let dpm = state.actions.get("amdgpu_dpm").copied().unwrap_or(false);
    let abm = state
        .actions
        .get("amdgpu_panel_power")
        .copied()
        .unwrap_or(false);
    match (dpm, abm) {
        (true, true) => super::warn_res(redku_i18n::t(
            "power-profiles-daemon has amdgpu_dpm and amdgpu_panel_power enabled: power-saver will clamp the GPU rendering the desktop (visible lag) and ABM will wash panel colours. Disable them in the power-profiles-daemon action configuration",
        )),
        (true, false) => super::warn_res(redku_i18n::t(
            "power-profiles-daemon has amdgpu_dpm enabled: the power-saver profile clamps the GPU rendering the desktop, which shows up as whole-desktop lag in saver mode. Disable the action in the power-profiles-daemon configuration",
        )),
        (false, true) => super::warn_res(redku_i18n::t(
            "power-profiles-daemon has amdgpu_panel_power enabled: adaptive backlight (ABM) visibly washes out panel colours. Disable the action in the power-profiles-daemon configuration",
        )),
        (false, false) => super::ok_res(redku_i18n::t(
            "power-profiles-daemon leaves the AMD compositor GPU alone (amdgpu actions disabled)",
        )),
    }
}

pub(crate) fn reconcile_ppd_amdgpu(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    plan_ppd_amdgpu(&gather_ppd_amdgpu(hooks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(
        provider: &str,
        available: bool,
        panel: bool,
        actions: &[(&str, bool)],
    ) -> PpdAmdgpuState {
        PpdAmdgpuState {
            amdgpu_drives_panel: panel,
            provider: provider.to_string(),
            actions: actions.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            actions_available: available,
        }
    }

    #[test]
    fn plan_ppd_amdgpu_cases() {
        // Wrong provider: not applicable.
        let result = plan_ppd_amdgpu(&state("tuned", true, true, &[("amdgpu_dpm", true)]));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // Actions unavailable.
        let result = plan_ppd_amdgpu(&state("power-profiles-daemon", false, true, &[]));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // No amdgpu panel.
        let result = plan_ppd_amdgpu(&state(
            "power-profiles-daemon",
            true,
            false,
            &[("amdgpu_dpm", true)],
        ));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        // Both on.
        let result = plan_ppd_amdgpu(&state(
            "power-profiles-daemon",
            true,
            true,
            &[("amdgpu_dpm", true), ("amdgpu_panel_power", true)],
        ));
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(
            result.detail.contains("amdgpu_dpm and amdgpu_panel_power"),
            "{result:?}"
        );
        // dpm only.
        let result = plan_ppd_amdgpu(&state(
            "power-profiles-daemon",
            true,
            true,
            &[("amdgpu_dpm", true)],
        ));
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("whole-desktop lag"), "{result:?}");
        // abm only.
        let result = plan_ppd_amdgpu(&state(
            "power-profiles-daemon",
            true,
            true,
            &[("amdgpu_panel_power", true)],
        ));
        assert_eq!(result.status, super::super::RecStatus::Warn, "{result:?}");
        assert!(result.detail.contains("washes out"), "{result:?}");
        // Both off: ok.
        let result = plan_ppd_amdgpu(&state(
            "power-profiles-daemon",
            true,
            true,
            &[("amdgpu_dpm", false), ("amdgpu_panel_power", false)],
        ));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn parse_ppd_actions_shape() {
        use zbus::zvariant::{Array, Dict, Signature, Value};
        let mut dict = Dict::new(&Signature::Str, &Signature::Variant);
        dict.add("Name", Value::new("amdgpu_dpm")).unwrap();
        dict.add("Enabled", Value::new(true)).unwrap();
        let mut array = Array::new(dict.signature());
        array.append(Value::Dict(dict)).unwrap();
        let value = zbus::zvariant::OwnedValue::try_from(Value::Array(array)).expect("array value");
        let (actions, available) = parse_ppd_actions(&value);
        assert!(available);
        assert_eq!(
            actions.get("amdgpu_dpm"),
            Some(&true),
            "actions = {actions:?}"
        );
    }
}
