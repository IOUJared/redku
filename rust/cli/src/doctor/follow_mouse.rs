//! The follow-mouse default, mirroring `reconcileFollowMouseDefault`
//! in `doctor/doctor.go`: focus follows the cursor by default on
//! every compositor. Stores written while the detached experiment
//! shipped keep its 2 baked in; restore 1 once and drop a marker,
//! so re-picking "detached" (2) in Settings afterwards sticks.

use std::path::PathBuf;

fn follow_mouse_marker() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku/migrations/follow-mouse-cursor-default")
}

/// desktop.input.followMouse out of the neutral store.
pub(crate) fn hypr_get_follow_mouse(raw: &str) -> Option<i32> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    parsed
        .get("desktop")?
        .get("input")?
        .get("followMouse")?
        .as_i64()
        .map(|value| value as i32)
}

/// Rewrites desktop.input.followMouse in the neutral store,
/// preserving every other field.
pub(crate) fn hypr_set_follow_mouse(raw: &str, value: i32) -> Result<String, String> {
    let mut doc: serde_json::Map<String, serde_json::Value> =
        super::shell_config::parse_top_object(raw.as_bytes())?;
    let desktop = doc
        .entry("desktop".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !desktop.is_object() {
        *desktop = serde_json::Value::Object(serde_json::Map::new());
    }
    let desktop_map = desktop.as_object_mut().expect("object");
    let input = desktop_map
        .entry("input".to_string())
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if !input.is_object() {
        *input = serde_json::Value::Object(serde_json::Map::new());
    }
    input
        .as_object_mut()
        .expect("object")
        .insert("followMouse".to_string(), serde_json::Value::from(value));
    Ok(super::shell_config::marshal_indent_sorted(
        &serde_json::Value::Object(doc),
    ))
}

pub(crate) fn reconcile_follow_mouse_default(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let marker = follow_mouse_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("follow-mouse default already reconciled"));
    }
    let mark = |check_only: bool| {
        if !check_only {
            let _ = super::snapper::mark_migration(&marker.to_string_lossy());
        }
    };
    let store = format!("{}/redku/desktop.json", crate::sys::config_home());
    if !crate::sys::exists(&store) {
        mark(check_only); // nothing saved to migrate; the base default (1) stands.
        return super::ok_res(redku_i18n::t(
            "no saved desktop input; follow-mouse uses the base default",
        ));
    }
    let raw = super::report::read_file_safe(&store);
    if hypr_get_follow_mouse(&raw) != Some(2) {
        mark(check_only);
        return super::ok_res(redku_i18n::t(
            "follow-mouse is not on the retired detached default",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "follow-mouse is pinned to the retired detached default 2; focus should follow the cursor",
        ))
        .with_fix("redku doctor");
    }
    let fixed = match hypr_set_follow_mouse(&raw, 1) {
        Ok(fixed) => fixed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not update desktop settings: %v",
                &[&err],
            ));
        }
    };
    if let Err(err) = super::desktop_store::write_store(&store, fixed.as_bytes()) {
        return super::fail_res(redku_i18n::tf(
            "could not save the follow-mouse fix: %v",
            &[&err],
        ))
        .with_fix("redku doctor");
    }
    let _ = (hooks.provider_apply)(&store);
    mark(check_only);
    super::fixed_res(redku_i18n::t(
        "restored follow-mouse to 1; keyboard focus follows the cursor",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn follow_mouse_get_set_cases() {
        assert_eq!(
            hypr_get_follow_mouse(r#"{"desktop":{"input":{"followMouse":2}}}"#),
            Some(2)
        );
        assert_eq!(hypr_get_follow_mouse(r#"{}"#), None);
        let out = hypr_set_follow_mouse(r#"{"desktop":{"input":{"kbLayout":"us"}}}"#, 1).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["desktop"]["input"]["followMouse"], 1);
        assert_eq!(parsed["desktop"]["input"]["kbLayout"], "us");
    }

    fn follow_home(
        body: Option<&str>,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("follow-mouse-home");
        let config = home.join(".config");
        let state = home.join(".local/state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        let dir = config.join("redku");
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("desktop.json");
        if let Some(body) = body {
            std::fs::write(&store, body).unwrap();
        }
        (
            lock,
            guard,
            store,
            state.join("redku/migrations/follow-mouse-cursor-default"),
        )
    }

    #[test]
    fn follow_mouse_restores_detached_default_once() {
        let (_lock, _guard, store, marker) =
            follow_home(Some(r#"{"desktop":{"input":{"followMouse":2}}}"#));
        let hooks = super::super::Hooks {
            provider_apply: Rc::new(|_| Ok(redku_wm::protocol::ApplyReport::default())),
            ..super::super::Hooks::default()
        };
        let result = reconcile_follow_mouse_default(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!marker.exists());
        let result = reconcile_follow_mouse_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(
            hypr_get_follow_mouse(&std::fs::read_to_string(&store).unwrap()),
            Some(1)
        );
        assert!(marker.exists());
        // A later deliberate detached pick stands.
        std::fs::write(&store, r#"{"desktop":{"input":{"followMouse":2}}}"#).unwrap();
        let result = reconcile_follow_mouse_default(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            hypr_get_follow_mouse(&std::fs::read_to_string(&store).unwrap()),
            Some(2)
        );
    }
}
