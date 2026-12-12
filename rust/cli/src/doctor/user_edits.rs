//! The user edits overlay, mirroring
//! `doctor/reconcile_useredits.go`: seed the how-to guide and, for
//! boxes upgraded from the retired "adopt" step, move the tool's
//! own user files back OUT of the overlay. Idempotent.

use std::path::PathBuf;

pub(crate) fn reconcile_user_edits(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let edits = PathBuf::from(crate::sys::user_edits_dir());
    let cfg = PathBuf::from(crate::sys::config_home());
    let guide = edits.join("README.md");

    // The guide names the active provider's own files, so refresh it
    // whenever it drifts from what this box should say.
    let active = (hooks.wm_detect)().0;
    let canonical = user_edits_guide(&active);
    let cur = std::fs::read(&guide).unwrap_or_default();
    let need_guide = cur != canonical;
    let mut stale: Vec<String> = Vec::new();
    for rel in crate::sys::live_owned_config() {
        if crate::sys::exists(&edits.join(rel).to_string_lossy()) {
            stale.push(rel.clone());
        }
    }
    if !need_guide && stale.is_empty() {
        return super::ok_res(redku_i18n::t("overlay is set up"));
    }
    if check_only {
        if !stale.is_empty() {
            return super::would_res(redku_i18n::tf(
                "a stale overlay copy of %s overrides your live edits on every update",
                &[&stale.join(", ")],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor moves it back out so the live file is the only copy",
            ));
        }
        let msg = if cur.is_empty() {
            redku_i18n::t("the overlay is missing its how-to guide").to_string()
        } else {
            redku_i18n::t("the overlay how-to is out of date").to_string()
        };
        let hands = hand_edit_files(&active).join(", ");
        if hands.is_empty() {
            return super::would_res(msg).with_fix(redku_i18n::tf(
                "redku doctor writes %s",
                &[&guide.to_string_lossy()],
            ));
        }
        return super::would_res(msg).with_fix(redku_i18n::tf(
            "redku doctor writes %s, the hand-edit guide for this box (%s)",
            &[&guide.to_string_lossy(), &hands],
        ));
    }
    if let Err(err) = std::fs::create_dir_all(&edits) {
        return super::fail_res(redku_i18n::tf(
            "could not create the overlay dir %s: %v",
            &[&edits.to_string_lossy(), &err],
        ));
    }

    let mut did: Vec<String> = Vec::new();
    if need_guide {
        if let Err(err) = std::fs::write(&guide, &canonical) {
            return super::fail_res(redku_i18n::tf(
                "could not write the overlay guide: %v",
                &[&err],
            ))
            .with_fix("redku doctor");
        }
        did.push(redku_i18n::t("wrote the guide").to_string());
    }
    let mut freed: Vec<String> = Vec::new();
    for rel in &stale {
        if let Err(err) = retire_overlay_copy(rel, &cfg, &edits) {
            return super::fail_res(redku_i18n::tf(
                "could not move %s out of the overlay: %v",
                &[&rel, &err],
            ))
            .with_fix(redku_i18n::tf(
                "move ~/.config/redku/user_edits/%s to ~/.config/%s by hand",
                &[&rel, &rel],
            ));
        }
        freed.push(rel.clone());
    }
    if !freed.is_empty() {
        did.push(redku_i18n::tf(
            "stopped the overlay from overriding your live %s",
            &[&freed.join(", ")],
        ));
    }
    if did.is_empty() {
        return super::ok_res(redku_i18n::t("overlay is set up"));
    }
    super::fixed_res(did.join("; "))
}

/// Moves a live-owned file OUT of the overlay, where the retired
/// adopt step used to copy it: identical live file -> drop the dead
/// duplicate; missing live -> restore the overlay copy home;
/// differing live -> back the overlay copy up to
/// <live>.overlay.bak, then drop it (the live file is untouched).
fn retire_overlay_copy(
    rel: &str,
    cfg: &std::path::Path,
    edits: &std::path::Path,
) -> Result<(), String> {
    let src = edits.join(rel);
    let live = cfg.join(rel);
    let overlay_bytes = std::fs::read(&src).map_err(|err| err.to_string())?;
    match std::fs::read(&live) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            crate::sys::copy_file(&src.to_string_lossy(), &live.to_string_lossy())?;
        }
        Err(err) => return Err(err.to_string()),
        Ok(live_bytes) if live_bytes == overlay_bytes => {}
        Ok(_) => {
            let backup = format!("{}.overlay.bak", live.to_string_lossy());
            crate::sys::copy_file(&src.to_string_lossy(), &backup)?;
        }
    }
    std::fs::remove_file(&src).map_err(|err| err.to_string())?;
    // Drop the overlay parent dir if it is now empty (best-effort).
    if let Some(parent) = src.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

/// Builds the overlay's README from the active provider's own file
/// names, so a hand-editor reads the paths that exist on THIS box
/// while the doctor source names no compositor.
pub(crate) fn user_edits_guide(active: &str) -> Vec<u8> {
    let mut out = String::from(
        "# The overlay: ~/.config/redku/user_edits\n\
         \n\
         This folder mirrors ~/.config. A file you put here is laid on top of Redku's own\n\
         copy on every update, so it wins and survives while Redku's base file keeps\n\
         getting fixes underneath. Empty is fine.\n\
         \n\
         Use the overlay to FORK a whole Redku file you want to fully own: copy it here at\n\
         the same path and edit it. redku doctor then warns when an update changes the\n\
         original, and redku reset <path> hands it back.\n",
    );
    let generated = live_generated_files(active);
    if !generated.is_empty() {
        out.push_str(
            "\nRedku Settings (Super + ,) writes these here; change them in the GUI, not by\nhand:\n\n",
        );
        for path in &generated {
            out.push_str(&format!("    ~/.config/{path}\n"));
        }
    }
    out.push_str(
        "\n--- Simple tweaks do NOT go here -----------------------------------------\n\
         \n\
         Edit the tool's own user file at its normal place. Redku never overwrites these,\n\
         so your edits always survive an update:\n\
         \n",
    );
    for path in hand_edit_files(active) {
        out.push_str(&format!("    ~/.config/{path}\n"));
    }
    out.push_str(
        "    ~/.config/kitty/user.conf\n\
         \n\
         Putting one of those in this overlay is the old, broken way: the overlay froze a\n\
         copy and re-laid it over your live file every update, wiping later edits. If you\n\
         find one here, move it back to the path above; redku doctor does this for you.\n\
         \n\
         --- Commands -------------------------------------------------------------\n\
         \n\
         \x20   redku reset <path>   drop one forked file, back to Redku's default\n\
         \x20   redku reset          drop everything here (asks first)\n\
         \x20   redku recovery       last resort: wipe all edits and settings, pure Redku\n\
         \n\
         --- Notes ----------------------------------------------------------------\n\
         \n\
         .md files here (like this one) are never copied into the live config, so keep\n\
         your own notes beside your edits.\n",
    );
    out.into_bytes()
}

/// The provider's generated config a user sees in place (the
/// settings and rebinds the Hub writes), without the user_edits
/// overlay copies the updater keeps out of sight.
fn live_generated_files(active: &str) -> Vec<String> {
    redku_wm::detect::generated_config(active)
        .into_iter()
        .filter(|path| !path.starts_with("redku/user_edits/"))
        .collect()
}

/// The provider's user-owned config files a user edits in place: the
/// escape hatches that are also seeds, so an update never overwrites
/// them. A fork target among the escape hatches is left out.
fn hand_edit_files(active: &str) -> Vec<String> {
    let owned: std::collections::HashSet<String> = redku_wm::detect::config_user_owned(active)
        .into_iter()
        .collect();
    redku_wm::detect::config_files(active)
        .into_iter()
        .filter(|path| owned.contains(path))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::rc::Rc;

    fn edits_home() -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("user-edits-home");
        let config = home.join(".config");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
        ]);
        (lock, guard, config.clone(), config.join("redku/user_edits"))
    }

    fn test_hooks() -> super::super::Hooks {
        super::super::Hooks {
            wm_detect: Rc::new(|| ("hyprland".to_string(), true)),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn user_edits_seeds_guide() {
        let (_lock, _guard, _config, edits) = edits_home();
        let hooks = test_hooks();
        let result = reconcile_user_edits(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(!edits.join("README.md").exists());

        let result = reconcile_user_edits(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let guide = std::fs::read(edits.join("README.md")).unwrap();
        assert_eq!(guide, user_edits_guide("hyprland"));

        let result = reconcile_user_edits(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn user_edits_retires_stale_overlay_copy() {
        let (_lock, _guard, config, edits) = edits_home();
        let hooks = test_hooks();
        // Seed the guide so only the stale copy drives the result.
        std::fs::create_dir_all(&edits).unwrap();
        std::fs::write(edits.join("README.md"), user_edits_guide("hyprland")).unwrap();
        // Pick the first live-owned rel the overlay can carry.
        let rel = crate::sys::live_owned_config()[0].clone();
        let overlay_copy = edits.join(&rel);
        std::fs::create_dir_all(overlay_copy.parent().unwrap()).unwrap();
        std::fs::write(&overlay_copy, "overlay version\n").unwrap();
        let live = config.join(&rel);
        std::fs::create_dir_all(live.parent().unwrap()).unwrap();
        std::fs::write(&live, "live version\n").unwrap();

        let result = reconcile_user_edits(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(!overlay_copy.exists(), "stale overlay copy must be gone");
        // Live file untouched; overlay copy backed up beside it.
        assert_eq!(std::fs::read_to_string(&live).unwrap(), "live version\n");
        let backup = config.join(format!("{rel}.overlay.bak"));
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "overlay version\n"
        );
    }

    #[test]
    fn user_edits_guide_names_active_provider() {
        let guide = String::from_utf8_lossy(&user_edits_guide("hyprland")).into_owned();
        assert!(guide.contains("The overlay:"), "{guide}");
        for path in hand_edit_files("hyprland") {
            assert!(guide.contains(&format!("~/.config/{path}")), "{guide}");
        }
        assert!(guide.contains("~/.config/kitty/user.conf"), "{guide}");
    }
}
