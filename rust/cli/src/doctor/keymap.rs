//! The keyboard layout reconcilers, mirroring
//! `doctor/reconcile_keymap.go`: reporting drift between the
//! desktop, console, greeter, and boot prompt, and adopting the
//! layout the installer was told about into a desktop still on the
//! shipped default.

use std::path::PathBuf;

fn desktop_store_path() -> PathBuf {
    PathBuf::from(crate::sys::config_home()).join("redku/desktop.json")
}

/// Pulls desktop.input.kbLayout out of the neutral store.
pub(crate) fn hypr_get_kb_layout(raw: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(raw).ok()?;
    doc.get("desktop")?
        .get("input")?
        .get("kbLayout")?
        .as_str()
        .map(str::to_string)
}

/// Rewrites desktop.input.kbLayout, leaving every other key intact.
pub(crate) fn hypr_set_kb_layout(raw: &str, layout: &str) -> Result<String, String> {
    let mut doc: serde_json::Value = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let obj = doc.as_object_mut().ok_or("store is not an object")?;
    let desktop = obj
        .entry("desktop")
        .or_insert_with(|| serde_json::json!({}));
    let desktop_obj = desktop.as_object_mut().ok_or("desktop is not an object")?;
    let input = desktop_obj
        .entry("input")
        .or_insert_with(|| serde_json::json!({}));
    let input_obj = input.as_object_mut().ok_or("input is not an object")?;
    input_obj.insert(
        "kbLayout".to_string(),
        serde_json::Value::String(layout.to_string()),
    );
    Ok(super::shell_config::marshal_indent_sorted(&doc))
}

/// The primary layout from the neutral store: the first of a
/// possibly comma-separated kbLayout ("fr,us" -> "fr"), the one a
/// login screen and a boot prompt need since neither can switch.
pub(crate) fn configured_kb_layout_at(store: &std::path::Path) -> String {
    let raw = super::report::read_file_safe(&store.to_string_lossy());
    match hypr_get_kb_layout(&raw) {
        Some(layout) => layout.split(',').next().unwrap_or("").trim().to_string(),
        None => String::new(),
    }
}

pub(crate) fn reconcile_keymap(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let paths = crate::keyboard::Paths::default();
    reconcile_keymap_with(check_only, &paths, &desktop_store_path())
}

fn reconcile_keymap_with(
    check_only: bool,
    paths: &crate::keyboard::Paths,
    store: &std::path::Path,
) -> super::RecResult {
    let layout = configured_kb_layout_at(store);
    if layout.is_empty() {
        return super::ok_res(redku_i18n::t("no session keyboard layout recorded yet"));
    }
    let km = crate::keyboard::console_keymap_at(&paths.vconsole);
    // Compared in xkb terms, so a console keymap that spells the
    // same layout differently (uk for gb) is not drift.
    let console_drifted = !km.is_empty() && crate::keyboard::console_as_xkb(&km) != layout;
    let (stale, img_path) = crate::keyboard::boot_stale(paths);
    if !console_drifted && !stale {
        return super::ok_res(redku_i18n::tf(
            "keyboard layout %q matches on the session, login screen, console, and boot prompt",
            &[&layout],
        ));
    }

    if check_only {
        let img_base = std::path::Path::new(&img_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| img_path.clone());
        return match (console_drifted, stale) {
            (true, true) => super::would_res(redku_i18n::tf(
                "console keymap is %q but the session uses %q, and %s predates %s so the disk passphrase prompt is older still",
                &[&km, &layout, &img_base, &paths.vconsole],
            ))
            .with_fix(redku_i18n::t("redku keyboard apply")),
            (true, false) => super::would_res(redku_i18n::tf(
                "console keymap is %q but the session uses %q, so the login screen and TTYs disagree with the desktop",
                &[&km, &layout],
            ))
            .with_fix(redku_i18n::t("redku keyboard apply")),
            _ => super::would_res(redku_i18n::tf(
                "%s predates %s, so the disk passphrase prompt still uses the keymap baked in when it was built",
                &[&img_base, &paths.vconsole],
            ))
            .with_fix(redku_i18n::t("redku keyboard apply")),
        };
    }

    // Apply mode: make the layout global, then rebuild the boot
    // image so the disk passphrase prompt follows too. One
    // unconditional rebuild covers both the touched case and the
    // already-stale case.
    if console_drifted {
        let mut l = crate::keyboard::cmd::desktop_layout();
        if l.primary().is_empty() {
            l = crate::keyboard::Layout {
                layout: layout.clone(),
                ..Default::default()
            };
        }
        if crate::keyboard::apply_system(&l).is_err() {
            return super::warn_res(redku_i18n::tf(
                "console keymap is %q but the session uses %q",
                &[&km, &layout],
            ))
            .with_fix(redku_i18n::t("redku keyboard apply"));
        }
    }
    if let Err(err) = crate::keyboard::rebuild_boot_image(paths) {
        return super::warn_res(redku_i18n::tf(
            "set the console and greeter to %q, but could not rebuild the boot image so the passphrase prompt still lags: %v",
            &[&layout, &err],
        ))
        .with_fix(redku_i18n::t("redku keyboard apply"));
    }
    super::fixed_res(redku_i18n::tf(
        "set the boot prompt, greeter, console, and desktop to %q",
        &[&layout],
    ))
}

fn keyboard_seed_marker() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku/migrations/keyboard-layout-seed")
}

pub(crate) fn reconcile_keyboard_seed(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let paths = crate::keyboard::Paths::default();
    reconcile_keyboard_seed_with(
        check_only,
        &paths,
        &desktop_store_path(),
        &keyboard_seed_marker(),
    )
}

/// Adopts the layout the machine already records when the desktop
/// is still on the shipped default, once. A keyboard cannot
/// report its own legends, so installing on AZERTY and finding
/// the desktop on QWERTY is the normal first boot.
fn reconcile_keyboard_seed_with(
    check_only: bool,
    paths: &crate::keyboard::Paths,
    store: &std::path::Path,
    marker: &std::path::Path,
) -> super::RecResult {
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t("keyboard layout already adopted once"));
    }
    let mark = |check_only: bool| {
        if check_only {
            return;
        }
        if let Some(parent) = marker.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(marker, b"done\n");
    };
    if !crate::sys::exists(&store.to_string_lossy()) {
        mark(check_only);
        return super::ok_res(redku_i18n::t(
            "no saved desktop input to seed a layout into",
        ));
    }
    let raw = super::report::read_file_safe(&store.to_string_lossy());
    let cur = hypr_get_kb_layout(&raw);
    // Only the untouched shipped default is adopted over. Anything
    // else is a choice, including a deliberate "us".
    if cur.as_deref() != Some("us") {
        mark(check_only);
        return super::ok_res(redku_i18n::t(
            "keyboard layout is a deliberate choice; leaving it",
        ));
    }
    let got = crate::keyboard::detect(
        &crate::keyboard::x11_layout_at(&paths.x11),
        &crate::keyboard::console_keymap_at(&paths.vconsole),
        &crate::keyboard::system_locale(),
    );
    if got.layout.is_empty() || got.layout == "us" {
        mark(check_only);
        return super::ok_res(redku_i18n::t(
            "nothing on this system points at a non-US keyboard",
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%s says this is a %q keyboard but the desktop is still on us",
            &[&got.source, &got.layout],
        ))
        .with_fix(redku_i18n::t("redku doctor"));
    }
    let fixed = match hypr_set_kb_layout(&raw, &got.layout) {
        Ok(fixed) => fixed,
        Err(err) => {
            return super::fail_res(redku_i18n::tf(
                "could not update desktop settings: %v",
                &[&err],
            ))
        }
    };
    if let Err(err) = super::desktop_store::write_store(&store.to_string_lossy(), fixed.as_bytes())
    {
        return super::fail_res(redku_i18n::tf(
            "could not save the detected layout: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("redku doctor"));
    }
    // Re-author the active provider's config from the corrected store.
    let _ = redku_wm::Client::open().apply(&store.to_string_lossy());
    mark(check_only);
    super::fixed_res(redku_i18n::tf(
        "adopted the %q keyboard layout from %s; run `redku keyboard apply` to put it on the login screen and boot prompt too",
        &[&got.layout, &got.source],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_store(dir: &std::path::Path, layout: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let store = dir.join("desktop.json");
        let body = serde_json::json!({
            "desktop": {
                "input": {"kbLayout": layout, "kbVariant": "", "numlockByDefault": false},
                "cursor": {"theme": "Bibata"},
            }
        });
        std::fs::write(&store, body.to_string()).unwrap();
        store
    }

    #[test]
    fn keymap_reads_primary_layout() {
        let dir = crate::sys::testenv::temp_dir("km-home");
        let store = write_store(&dir, "fr,us");
        assert_eq!(configured_kb_layout_at(&store), "fr");
    }

    #[test]
    fn keymap_no_layout_recorded() {
        let dir = crate::sys::testenv::temp_dir("km-empty");
        let store = dir.join("desktop.json");
        let paths = crate::keyboard::Paths::default();
        let result = reconcile_keymap_with(true, &paths, &store);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn kb_layout_round_trip_leaves_other_keys_alone() {
        let raw = r#"{"desktop":{"input":{"kbLayout":"us","kbVariant":"","numlockByDefault":false},"cursor":{"theme":"Bibata"}}}"#;
        assert_eq!(hypr_get_kb_layout(raw).as_deref(), Some("us"));
        let out = hypr_set_kb_layout(raw, "fr").unwrap();
        assert_eq!(hypr_get_kb_layout(&out).as_deref(), Some("fr"));
        for keep in [r#""kbVariant""#, r#""numlockByDefault""#, r#""Bibata""#] {
            assert!(out.contains(keep), "write dropped {keep}: {out}");
        }
    }

    #[test]
    fn seed_only_adopts_over_shipped_default() {
        let dir = crate::sys::testenv::temp_dir("kb-seed");
        let store = write_store(&dir, "de");
        let marker = dir.join("seed-marker");
        let paths = crate::keyboard::Paths::default();
        let result = reconcile_keyboard_seed_with(false, &paths, &store, &marker);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(result.detail.contains("deliberate choice"), "{result:?}");
        assert!(marker.exists(), "the one-time adoption is marked done");

        // A second run sees the marker and stays quiet.
        let result = reconcile_keyboard_seed_with(false, &paths, &store, &marker);
        assert!(result.detail.contains("already adopted"), "{result:?}");
    }

    #[test]
    fn seed_adopts_detected_layout_over_us() {
        let dir = crate::sys::testenv::temp_dir("kb-seed-adopt");
        let store = write_store(&dir, "us");
        let marker = dir.join("seed-marker");
        let paths = crate::keyboard::Paths {
            vconsole: dir.join("vconsole.conf").to_string_lossy().into_owned(),
            x11: dir.join("00-keyboard.conf").to_string_lossy().into_owned(),
            ..Default::default()
        };
        std::fs::write(&paths.vconsole, b"KEYMAP=fr-latin1\n").unwrap();
        std::fs::write(&paths.x11, b"").unwrap();

        let result = reconcile_keyboard_seed_with(true, &paths, &store, &marker);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert!(result.detail.contains("fr"), "{result:?}");
        assert!(!marker.exists(), "check-only must not mark");

        let result = reconcile_keyboard_seed_with(false, &paths, &store, &marker);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let raw = std::fs::read_to_string(&store).unwrap();
        assert_eq!(hypr_get_kb_layout(&raw).as_deref(), Some("fr"));
        assert!(marker.exists());
    }
}
