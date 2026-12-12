//! Hyprland config integrity and the orphaned theme.lua, mirroring
//! the Hyprland section of `doctor/doctor.go`: runtime-generated Lua
//! drop-ins (monitors.lua, gpu.lua, keyboard.lua) get rewritten
//! while the session is live, so a torn write can leave one
//! unparseable and wedge the next reload into emergency mode.
//! Corrupt drop-ins are regenerated (or reseeded), then a live
//! session reloads.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct HyprDropin {
    pub name: &'static str,
    pub regen: Vec<&'static str>,
    pub need_live: bool,
    pub seed: &'static str,
}

pub(crate) fn hypr_dropins() -> Vec<HyprDropin> {
    vec![
        HyprDropin {
            name: "monitors.lua",
            regen: vec!["redku-monitor", "persist"],
            need_live: true,
            seed: "-- Reset by redku doctor after a corrupt write. Brings every output up at a\n-- safe 1x; `redku-monitor autoscale` (runs at the next login) restores scaling.\nhl.monitor({ output = \"\", mode = \"highrr\", position = \"auto\", scale = 1 })\n",
        },
        HyprDropin {
            name: "gpu.lua",
            regen: vec!["redku-gpu", "persist"],
            need_live: false,
            seed: "-- Reset by redku doctor after a corrupt write. Hyprland picks its own GPU;\n-- run `redku-gpu persist` to re-pin the primary on a multi-GPU machine.\n",
        },
        HyprDropin {
            // user-owned and seeded once, so materialize never repairs
            // it. No generator to re-run: reseed the default layout.
            name: "keyboard.lua",
            regen: Vec::new(),
            need_live: false,
            seed: "-- Reset by redku doctor after a corrupt write. Re-pick your layout in\n-- redku settings (input), or edit this file; see the wiki for variants.\nhl.config({\n    input = {\n        kb_layout = \"us\",\n        kb_variant = \"\",\n        kb_options = \"\",\n    },\n})\n",
        },
    ]
}

pub(crate) fn reconcile_hyprland_config(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    // Hyprland's drop-ins are only in play while Hyprland is the
    // live window manager.
    let (name, live) = (hooks.wm_detect)();
    if !name.is_empty() && name != redku_wm::detect::PROVIDER_HYPRLAND {
        return super::ok_res(redku_i18n::t("no Hyprland session"));
    }
    let dir = PathBuf::from(crate::sys::config_home()).join(redku_wm::detect::config_dir_of(
        redku_wm::detect::PROVIDER_HYPRLAND,
    ));
    if !crate::sys::exists(&dir.join("hyprland.lua").to_string_lossy()) {
        return super::ok_res(redku_i18n::t("no Hyprland config present"));
    }

    if check_only {
        let mut broken: Vec<String> = Vec::new();
        for dropin in hypr_dropins() {
            let path = dir.join(dropin.name);
            if crate::sys::exists(&path.to_string_lossy()) && !hypr_lua_parseable(&path) {
                broken.push(dropin.name.to_string());
            }
        }
        if !broken.is_empty() {
            return super::would_res(redku_i18n::tf(
                "corrupt Hyprland drop-in(s) would wedge the next reload into emergency mode: %s",
                &[&broken.join(", ")],
            ))
            .with_fix(redku_i18n::t("run `redku doctor` to regenerate them"));
        }
        return super::ok_res(redku_i18n::t("Hyprland config loads cleanly"));
    }

    let mut repaired: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for dropin in hypr_dropins() {
        let path = dir.join(dropin.name);
        if !crate::sys::exists(&path.to_string_lossy()) || hypr_lua_parseable(&path) {
            continue;
        }
        if repair_hypr_dropin(&dir, &dropin, live) {
            repaired.push(dropin.name.to_string());
        } else {
            failed.push(dropin.name.to_string());
        }
    }

    // A clean reload pulls a live session out of emergency mode
    // right away.
    if live && !repaired.is_empty() {
        let _ = redku_wm::Client::open().act("config.reload", &[]);
    }

    if !failed.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not repair Hyprland drop-in(s): %s",
            &[&failed.join(", ")],
        ))
        .with_fix(redku_i18n::tf(
            "inspect ~/.config/hypr/%s by hand",
            &[&failed[0]],
        ));
    }
    if !repaired.is_empty() {
        return super::fixed_res(redku_i18n::tf(
            "regenerated corrupt Hyprland drop-in(s): %s; the config loads cleanly again",
            &[&repaired.join(", ")],
        ));
    }
    super::ok_res(redku_i18n::t("Hyprland config loads cleanly"))
}

/// Rewrites a corrupt drop-in: regenerate from the live box if the
/// generator is available, else fall back to the safe seed. Both
/// outcomes get re-validated, so even a generator that wrote
/// garbage ends at a parseable file.
fn repair_hypr_dropin(dir: &Path, dropin: &HyprDropin, live: bool) -> bool {
    let path = dir.join(dropin.name);
    if !dropin.regen.is_empty()
        && crate::sys::look_path(dropin.regen[0]).is_some()
        && (!dropin.need_live || live)
        && crate::sys::run_quiet(dropin.regen[0], &dropin.regen[1..]).is_ok()
        && hypr_lua_parseable(&path)
    {
        return true;
    }
    if std::fs::write(&path, dropin.seed).is_err() {
        return false;
    }
    hypr_lua_parseable(&path)
}

/// Will this Lua drop-in load? luac -p is definitive; without it,
/// fall back to catching the truncation failure mode — empty file
/// or unbalanced brackets. An unreadable file is left alone.
pub(crate) fn hypr_lua_parseable(path: &Path) -> bool {
    if crate::sys::look_path("luac").is_some() {
        return std::process::Command::new("luac")
            .args(["-p", &path.to_string_lossy()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
    }
    let Ok(body) = std::fs::read_to_string(path) else {
        return true;
    };
    hypr_lua_sane(&body)
}

fn hypr_lua_sane(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    balanced(text, '(', ')') && balanced(text, '{', '}')
}

fn balanced(text: &str, open: char, shut: char) -> bool {
    let mut depth: i32 = 0;
    for ch in text.chars() {
        if ch == open {
            depth += 1;
        } else if ch == shut {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

/// Prunes an orphaned ~/.config/hypr/theme.lua. The Appearance
/// Themes feature copied a rice's motion Lua there and hyprland.lua
/// loaded it via optional("theme"); both are gone now.
pub(crate) fn reconcile_theme_lua(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let path = PathBuf::from(crate::sys::config_home()).join("hypr/theme.lua");
    if !crate::sys::exists(&path.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("no orphaned theme.lua"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "orphaned theme.lua from the retired Themes feature: %s",
            &[&path.to_string_lossy()],
        ))
        .with_fix(redku_i18n::t("run `redku doctor` to remove it"));
    }
    if let Err(err) = std::fs::remove_file(&path) {
        return super::fail_res(redku_i18n::tf(
            "could not remove orphaned theme.lua: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::tf(
            "remove %s by hand",
            &[&path.to_string_lossy()],
        ));
    }
    super::fixed_res(redku_i18n::t(
        "removed the orphaned theme.lua left by the retired Themes feature",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    #[test]
    fn hypr_lua_sane_cases() {
        assert!(hypr_lua_sane("hl.monitor({})\n"));
        assert!(!hypr_lua_sane(""));
        assert!(!hypr_lua_sane("  \n"));
        assert!(!hypr_lua_sane("hl.monitor({ output = \"\" \n"));
        assert!(!hypr_lua_sane("}\n"));
        assert!(hypr_lua_sane("f(g(x))\n"));
    }

    fn hypr_home() -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("hypr-home");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        let dir = config.join(redku_wm::detect::config_dir_of("hyprland"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hyprland.lua"), "-- main\n").unwrap();
        (lock, guard, home, dir)
    }

    fn test_hooks() -> super::super::Hooks {
        super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), false)),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn hyprland_config_repairs_corrupt_dropin() {
        let (_lock, _guard, _home, dir) = hypr_home();
        std::fs::write(dir.join("monitors.lua"), "hl.monitor({ broken\n").unwrap();
        let hooks = test_hooks();
        let result = reconcile_hyprland_config(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_hyprland_config(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let repaired = std::fs::read_to_string(dir.join("monitors.lua")).unwrap();
        assert!(hypr_lua_sane(&repaired), "{repaired}");
        let result = reconcile_hyprland_config(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn theme_lua_removed() {
        let (_lock, _guard, _home, dir) = hypr_home();
        let theme = dir.join("theme.lua");
        std::fs::write(&theme, "-- rice motion\n").unwrap();
        let hooks = test_hooks();
        let result = reconcile_theme_lua(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(theme.exists());
        let result = reconcile_theme_lua(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(!theme.exists());
        let result = reconcile_theme_lua(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
