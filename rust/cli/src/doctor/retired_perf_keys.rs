//! The retired look switches in performance.json, mirroring
//! `doctor/reconcile_retired_perf_keys.go`: reduce motion and the
//! motion speed moved to shell.json `theme.motion`; a true
//! `disableBlur`/`disableShadows` turned off both Window style
//! (desktop.json) and the panels' switches (shell.json
//! `theme.effects`). A set value is carried to its new home first,
//! then every retired key is dropped. Idempotent.

use serde_json::{Map, Value};

const RETIRED_PERF_KEYS: &[&str] = &[
    "reduceMotion",
    "motionSpeed",
    "disableBlur",
    "disableShadows",
    "liveWallpaper60",
    "pauseLiveWallpaperWhenFullscreen",
];

fn leaf<'a>(store: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = store;
    for key in path {
        cur = cur.get(*key)?;
    }
    Some(cur)
}

fn set_leaf(store: &mut Value, path: &[&str], value: Value) {
    if !store.is_object() {
        *store = Value::Object(Map::new());
    }
    let mut cur = store;
    for key in &path[..path.len() - 1] {
        let obj = cur.as_object_mut().expect("object");
        let next = obj
            .entry((*key).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !next.is_object() {
            *next = Value::Object(Map::new());
        }
        cur = next;
    }
    cur.as_object_mut()
        .expect("object")
        .insert(path[path.len() - 1].to_string(), value);
}

/// Sets each leaf to false, reporting whether anything changed.
fn turn_off(store: &mut Value, leaves: &[&[&str]]) -> bool {
    let mut changed = false;
    for leaf_path in leaves {
        if leaf(store, leaf_path) == Some(&Value::Bool(false)) {
            continue;
        }
        set_leaf(store, leaf_path, Value::Bool(false));
        changed = true;
    }
    changed
}

/// A set motionSpeed clamped into theme.motion.scale's range; the
/// default 1 and anything unusable count as unset.
fn perf_motion_scale(value: Option<&Value>) -> Option<f64> {
    let f = value?.as_f64()?;
    if !f.is_finite() || f <= 0.0 || f == 1.0 {
        return None;
    }
    Some(f.clamp(0.25, 3.0))
}

struct PerfMigration {
    perf: Value,
    shell: Option<Value>,
    desktop: Option<Value>,
    styled: bool,
}

/// Pure carry: perf in, migrated stores out. `shell`/`desktop` are
/// the current store contents when the files exist. A missing
/// shell.json carries nothing (that box never ran the shell); a
/// missing desktop.json is created only when a Window style leaf
/// actually turns off.
fn migrate_perf(perf: &Value, shell: Option<Value>, desktop: Option<Value>) -> PerfMigration {
    let mut shell = shell;
    let mut styled = false;

    let reduce = perf.get("reduceMotion") == Some(&Value::Bool(true));
    let scale = perf_motion_scale(perf.get("motionSpeed"));
    if reduce || scale.is_some() {
        if let Some(store) = shell.as_mut() {
            if reduce && leaf(store, &["theme", "motion", "reduce"]) != Some(&Value::Bool(true)) {
                set_leaf(store, &["theme", "motion", "reduce"], Value::Bool(true));
            }
            if let Some(scale) = scale {
                let cur = leaf(store, &["theme", "motion", "scale"]);
                let unset = match cur {
                    None => true,
                    Some(v) => v.as_f64() == Some(1.0),
                };
                if unset {
                    set_leaf(
                        store,
                        &["theme", "motion", "scale"],
                        serde_json::json!(scale),
                    );
                }
            }
        }
    }

    let mut window_leaves: Vec<&[&str]> = Vec::new();
    let mut effect_leaves: Vec<&[&str]> = Vec::new();
    if perf.get("disableBlur") == Some(&Value::Bool(true)) {
        window_leaves.push(&["desktop", "appearance", "blurEnabled"]);
        effect_leaves.push(&["theme", "effects", "glass"]);
    }
    if perf.get("disableShadows") == Some(&Value::Bool(true)) {
        window_leaves.push(&["desktop", "appearance", "shadowEnabled"]);
        effect_leaves.push(&["theme", "effects", "shadows"]);
    }

    if let Some(store) = shell.as_mut() {
        turn_off(store, &effect_leaves);
    }

    let mut desktop = desktop;
    if !window_leaves.is_empty() {
        let store = desktop
            .get_or_insert_with(|| Value::Object(Map::new()))
            .clone();
        let mut store = store;
        styled = turn_off(&mut store, &window_leaves);
        if styled {
            desktop = Some(store);
        }
    }

    let mut perf_out = perf.clone();
    if let Some(obj) = perf_out.as_object_mut() {
        for key in RETIRED_PERF_KEYS {
            obj.remove(*key);
        }
    }

    PerfMigration {
        perf: perf_out,
        shell,
        desktop,
        styled,
    }
}

fn read_store(path: &str) -> Result<Option<Value>, String> {
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|err| err.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

fn write_store(path: &str, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| err.to_string())?;
    super::desktop_store::write_store(path, &bytes)
}

pub(crate) fn reconcile_retired_perf_keys(
    check_only: bool,
    _hooks: &super::Hooks,
) -> super::RecResult {
    let dir = format!("{}/redku", crate::sys::config_home());
    let perf_path = format!("{dir}/performance.json");
    let perf = match read_store(&perf_path) {
        Ok(Some(perf)) => perf,
        Ok(None) => return super::ok_res(redku_i18n::t("no performance.json yet")),
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "performance.json does not parse (%v); the shell falls back to defaults",
                &[&err],
            ))
            .with_fix(redku_i18n::tf("delete %s to start fresh", &[&perf_path]));
        }
    };
    let present = RETIRED_PERF_KEYS.iter().any(|key| perf.get(*key).is_some());
    if !present {
        return super::ok_res(redku_i18n::t(
            "performance.json carries no retired look switches",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "performance.json still carries retired look switches",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor carries them into Animations and Window style, then drops them",
        ));
    }

    let shell_path = format!("{dir}/shell.json");
    let desktop_path = format!("{dir}/desktop.json");
    let shell = match read_store(&shell_path) {
        Ok(shell) => shell,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not carry the motion settings into shell.json: %v",
                &[&err],
            ));
        }
    };
    let desktop = match read_store(&desktop_path) {
        Ok(desktop) => desktop,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not carry blur and shadows into desktop.json: %v",
                &[&err],
            ));
        }
    };

    let migrated = migrate_perf(&perf, shell.clone(), desktop.clone());
    if let Some(shell_out) = &migrated.shell {
        if shell_out != &shell.unwrap_or(Value::Null) {
            if let Err(err) = write_store(&shell_path, shell_out) {
                return super::warn_res(redku_i18n::tf(
                    "could not carry the motion settings into shell.json: %v",
                    &[&err],
                ));
            }
        }
    }
    if migrated.styled {
        if let Some(desktop_out) = &migrated.desktop {
            if let Err(err) = write_store(&desktop_path, desktop_out) {
                return super::warn_res(redku_i18n::tf(
                    "could not carry blur and shadows into desktop.json: %v",
                    &[&err],
                ));
            }
        }
    }
    if let Err(err) = write_store(&perf_path, &migrated.perf) {
        return super::warn_res(redku_i18n::tf(
            "could not write %s: %v",
            &[&perf_path, &err],
        ));
    }
    if migrated.styled {
        let _ = redku_wm::Client::open().apply(&desktop_path);
    }
    super::fixed_res(redku_i18n::t(
        "moved the retired performance.json look switches into Animations and Window style",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn set_switches_carry_and_retired_keys_drop() {
        let perf = json!({"lowPowerMode":false,"reduceMotion":true,"motionSpeed":1.5,"disableBlur":true,"disableShadows":true,"liveWallpaper60":true,"pauseLiveWallpaperWhenFullscreen":false,"ambientBarMotion":true});
        let shell = json!({"theme":{"theme":"Default","motion":{"scale":1,"reduce":false}},"barStyle":"orpheus"});
        let desktop = json!({"desktop":{"appearance":{"blurEnabled":true,"rounding":8}},"wm":{"niri":{"x":1}}});
        let m = migrate_perf(&perf, Some(shell), Some(desktop));
        for key in RETIRED_PERF_KEYS {
            assert!(m.perf.get(*key).is_none(), "{key} still present");
        }
        assert_eq!(m.perf["ambientBarMotion"], json!(true));
        assert_eq!(m.perf["lowPowerMode"], json!(false));
        let shell = m.shell.expect("shell");
        assert_eq!(shell["theme"]["motion"]["reduce"], json!(true));
        assert_eq!(shell["theme"]["motion"]["scale"], json!(1.5));
        assert_eq!(shell["theme"]["theme"], json!("Default"));
        assert_eq!(shell["barStyle"], json!("orpheus"));
        assert_eq!(shell["theme"]["effects"]["glass"], json!(false));
        assert_eq!(shell["theme"]["effects"]["shadows"], json!(false));
        let desktop = m.desktop.expect("desktop created for styled leaves");
        assert!(m.styled);
        assert_eq!(
            desktop["desktop"]["appearance"]["blurEnabled"],
            json!(false)
        );
        assert_eq!(
            desktop["desktop"]["appearance"]["shadowEnabled"],
            json!(false)
        );
        assert_eq!(desktop["desktop"]["appearance"]["rounding"], json!(8));
        assert_eq!(desktop["wm"]["niri"]["x"], json!(1));
    }

    #[test]
    fn defaults_carry_nothing_and_user_speed_wins() {
        let perf = json!({"reduceMotion":false,"motionSpeed":2,"disableBlur":false,"disableShadows":false});
        let shell = json!({"theme":{"motion":{"scale":0.5,"reduce":false}}});
        let m = migrate_perf(&perf, Some(shell.clone()), None);
        assert_eq!(m.shell, Some(shell), "user speed overwritten");
        assert!(m.desktop.is_none(), "desktop.json created for defaults");
        assert!(!m.styled);
        assert_eq!(m.perf, json!({}));
    }

    #[test]
    fn panel_glass_stays_when_old_flags_false() {
        let perf = json!({"lowPowerMode":false,"disableBlur":false,"disableShadows":false});
        let shell = json!({"theme":{"theme":"Default","motion":{"scale":1,"reduce":false}}});
        let m = migrate_perf(&perf, Some(shell.clone()), None);
        assert_eq!(m.shell, Some(shell));
        assert!(!m.styled);
        assert_eq!(m.perf, json!({"lowPowerMode":false}));
    }

    #[test]
    fn motion_scale_reads() {
        assert_eq!(perf_motion_scale(Some(&json!(1.5))), Some(1.5));
        assert_eq!(perf_motion_scale(Some(&json!(9.0))), Some(3.0));
        assert_eq!(perf_motion_scale(Some(&json!(0.1))), Some(0.25));
        assert_eq!(perf_motion_scale(Some(&json!(1))), None);
        assert_eq!(perf_motion_scale(Some(&json!(-2))), None);
        assert_eq!(perf_motion_scale(Some(&json!("fast"))), None);
        assert_eq!(perf_motion_scale(None), None);
    }
}
