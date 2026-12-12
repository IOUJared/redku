//! The ghostty theme include, mirroring
//! `doctor/reconcile_ghostty.go`: Ghostty's palette used to render
//! straight into ~/.config/ghostty/config, the file the user owns,
//! so every retint wiped their settings. matugen now writes only
//! the colours to a sibling redku-colors that the config pulls in
//! with `config-file = redku-colors`. A config that is nothing but
//! the old generated palette is replaced with the wrapper (its
//! colours preserved into redku-colors); a config that carries the
//! user's own settings is left intact and only gains the include.

use std::path::PathBuf;

const GHOSTTY_SCALAR_KEYS: &[&str] = &[
    "background",
    "foreground",
    "cursor-color",
    "cursor-text",
    "selection-background",
    "selection-foreground",
];

const GHOSTTY_COLORS_HEADER: &str = "# Redku palette -> ghostty. Rendered by matugen; do not edit. Your own settings\n# live in ~/.config/ghostty/config, which includes this file for the colours.\n";

/// Byte-identical to the shipped ghostty config seed, so a migrated
/// box and a fresh install converge on the same file.
const GHOSTTY_CONFIG_WRAPPER: &str = r#"# Your ghostty config. Redku seeds this once and never overwrites it, so
# anything you add here survives updates.
#
# ghostty applies config-file includes after this file's own keys, so the
# palette below lands on top of any colour set here; put colour overrides in
# user.conf, which loads last and wins.

# theme palette, written by matugen next to this file
config-file = redku-colors

# your overrides; never shipped, loads last. ? = optional, no error if absent
config-file = ?user.conf
"#;

const GHOSTTY_INCLUDE_APPEND: &str = "\n# theme palette, written by matugen next to this file\nconfig-file = redku-colors\n# your overrides; loads last so they win. ? = optional\nconfig-file = ?user.conf\n";

const GHOSTTY_INCLUDE_MIGRATION: &str = "ghostty-palette-include";

fn ghostty_migration_marker() -> PathBuf {
    PathBuf::from(crate::sys::state_dir())
        .join("migrations")
        .join(GHOSTTY_INCLUDE_MIGRATION)
}

pub(crate) fn reconcile_ghostty(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    let dir = PathBuf::from(crate::sys::config_home()).join("ghostty");
    let cfg_path = dir.join("config");
    let colors_path = dir.join("redku-colors");

    let content = match std::fs::read_to_string(&cfg_path) {
        Ok(content) => content,
        Err(_) => {
            // Absent config: the seed lays a fresh wrapper, and a
            // config the user deleted stays deleted. Nothing to
            // migrate either way.
            return super::ok_res(redku_i18n::t("no ghostty config to migrate"));
        }
    };

    if ghostty_has_include(&content, "redku-colors") {
        if !crate::sys::exists(&ghostty_migration_marker().to_string_lossy()) && !check_only {
            let _ = super::snapper::mark_migration(&ghostty_migration_marker().to_string_lossy());
        }
        return super::ok_res(redku_i18n::t("ghostty config includes the Redku palette"));
    }
    // The include is gone. Once the migration has run, that is the
    // user's edit (or an explicit opt-out kept alongside a user.conf
    // include), so theming is never forced back on.
    if crate::sys::exists(&ghostty_migration_marker().to_string_lossy())
        || ghostty_has_include(&content, "user.conf")
    {
        return super::ok_res(redku_i18n::t(
            "ghostty config opted out of the Redku palette; left as is",
        ));
    }

    let render = ghostty_is_render(&content);
    if check_only {
        if render {
            return super::would_res(redku_i18n::t(
                "your ghostty config is a generated palette; an update overwrote it wholesale",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor rewrites it as a wrapper that includes the palette, so your own settings survive",
            ));
        }
        return super::would_res(redku_i18n::t(
            "your ghostty config does not include the Redku palette",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor adds `config-file = redku-colors`, leaving your settings untouched",
        ));
    }

    if let Err(err) = std::fs::create_dir_all(&dir) {
        return super::fail_res(redku_i18n::tf(
            "could not create %s: %v",
            &[&dir.to_string_lossy(), &err],
        ));
    }

    if render {
        // The whole file is the old render, so it holds no user
        // settings: seed redku-colors from it (keeps the current
        // colours until the next retint) and replace the config
        // with the wrapper.
        if !crate::sys::exists(&colors_path.to_string_lossy()) {
            let body = format!("{GHOSTTY_COLORS_HEADER}\n{}\n", content.trim());
            if let Err(err) = std::fs::write(&colors_path, body) {
                return super::fail_res(redku_i18n::tf(
                    "could not write %s: %v",
                    &[&colors_path.to_string_lossy(), &err],
                ));
            }
        }
        if let Err(err) = std::fs::write(&cfg_path, GHOSTTY_CONFIG_WRAPPER) {
            return super::fail_res(redku_i18n::tf(
                "could not rewrite %s: %v",
                &[&cfg_path.to_string_lossy(), &err],
            ));
        }
        let _ = super::snapper::mark_migration(&ghostty_migration_marker().to_string_lossy());
        return super::fixed_res(redku_i18n::t(
            "converted your generated ghostty config to a wrapper; the palette now lives in redku-colors and your future edits survive updates",
        ));
    }

    // A config with the user's own settings: leave every byte and
    // only append the include so the palette reaches ghostty.
    // redku-colors must exist first, or the (non-optional) include
    // warns; seed it from any colour lines already in the config so
    // the current look is kept.
    if !crate::sys::exists(&colors_path.to_string_lossy()) {
        let body = format!("{GHOSTTY_COLORS_HEADER}{}", ghostty_colour_lines(&content));
        if let Err(err) = std::fs::write(&colors_path, body) {
            return super::fail_res(redku_i18n::tf(
                "could not write %s: %v",
                &[&colors_path.to_string_lossy(), &err],
            ));
        }
    }
    let mut appended = content.clone();
    if !appended.ends_with('\n') {
        appended.push('\n');
    }
    appended.push_str(GHOSTTY_INCLUDE_APPEND);
    if let Err(err) = std::fs::write(&cfg_path, appended) {
        return super::fail_res(redku_i18n::tf(
            "could not update %s: %v",
            &[&cfg_path.to_string_lossy(), &err],
        ));
    }
    let _ = super::snapper::mark_migration(&ghostty_migration_marker().to_string_lossy());
    super::fixed_res(redku_i18n::t(
        "added the Redku palette include to your ghostty config; your settings are untouched",
    ))
}

/// Whether content has a `config-file = <target>` line (the optional
/// `?` prefix and surrounding space are ignored).
pub(crate) fn ghostty_has_include(content: &str, target: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "config-file" {
            continue;
        }
        let value = val.trim().trim_start_matches('?').trim();
        if value == target {
            return true;
        }
    }
    false
}

/// Whether content is exactly what the matugen template produces:
/// the six scalar keys in order, then palette 0..15, and nothing
/// else. The exact shape is the proof it is generated, not a user
/// file that happens to set only colours.
pub(crate) fn ghostty_is_render(content: &str) -> bool {
    let lines = ghostty_content_lines(content);
    if lines.len() != GHOSTTY_SCALAR_KEYS.len() + 16 {
        return false;
    }
    for (index, want) in GHOSTTY_SCALAR_KEYS.iter().enumerate() {
        let Some((key, _)) = lines[index].split_once('=') else {
            return false;
        };
        if key.trim() != *want {
            return false;
        }
    }
    for i in 0..16 {
        let Some((key, val)) = lines[GHOSTTY_SCALAR_KEYS.len() + i].split_once('=') else {
            return false;
        };
        if key.trim() != "palette" {
            return false;
        }
        let Some((idx, _)) = val.trim().split_once('=') else {
            return false;
        };
        if idx.trim() != i.to_string() {
            return false;
        }
    }
    true
}

/// The theme-owned lines (the scalar keys and palette entries) from
/// content, so a migration can seed redku-colors with the colours
/// already in a user's config.
pub(crate) fn ghostty_colour_lines(content: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for line in ghostty_content_lines(content) {
        if let Some((key, _)) = line.split_once('=') {
            let key = key.trim();
            if key == "palette" || GHOSTTY_SCALAR_KEYS.contains(&key) {
                out.push(line);
            }
        }
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

/// The non-blank, non-comment lines of content, trimmed.
fn ghostty_content_lines(content: &str) -> Vec<&str> {
    content
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    fn render_fixture() -> String {
        let mut body = String::new();
        for key in GHOSTTY_SCALAR_KEYS {
            body.push_str(&format!("{key} = #aabbcc\n"));
        }
        for i in 0..16 {
            body.push_str(&format!("palette = {i}=#000000\n"));
        }
        body
    }

    #[test]
    fn ghostty_is_render_cases() {
        assert!(ghostty_is_render(&render_fixture()));
        assert!(!ghostty_is_render("font-size = 14\n"));
        let with_user = format!("{}font-size = 14\n", render_fixture());
        assert!(!ghostty_is_render(&with_user));
        let mut wrong_order = render_fixture();
        wrong_order = wrong_order.replace("background", "foreground");
        assert!(!ghostty_is_render(&wrong_order));
    }

    #[test]
    fn ghostty_has_include_cases() {
        assert!(ghostty_has_include(
            "config-file = redku-colors\n",
            "redku-colors"
        ));
        assert!(ghostty_has_include(
            "config-file = ?user.conf\n",
            "user.conf"
        ));
        assert!(!ghostty_has_include(
            "# config-file = redku-colors\n",
            "redku-colors"
        ));
        assert!(!ghostty_has_include("font-size = 14\n", "redku-colors"));
    }

    #[test]
    fn ghostty_colour_lines_cases() {
        let content = "font-size = 14\nbackground = #111111\npalette = 0=#000000\n";
        assert_eq!(
            ghostty_colour_lines(content),
            "background = #111111\npalette = 0=#000000\n"
        );
    }

    fn ghostty_home(
        config_body: Option<&str>,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        PathBuf,
        PathBuf,
    ) {
        let lock = env_lock();
        let home = temp_dir("ghostty-home");
        let config = home.join(".config");
        let state = home.join(".local/state");
        let guard = EnvGuard::set(&[
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        let dir = config.join("ghostty");
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(body) = config_body {
            std::fs::write(dir.join("config"), body).unwrap();
        }
        (
            lock,
            guard,
            dir.join("config"),
            state.join("redku/migrations/ghostty-palette-include"),
        )
    }

    #[test]
    fn ghostty_render_config_becomes_wrapper() {
        let (_lock, _guard, cfg_path, marker) = ghostty_home(Some(&render_fixture()));
        let hooks = super::super::Hooks::default();
        let result = reconcile_ghostty(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let wrapper = std::fs::read_to_string(&cfg_path).unwrap();
        assert_eq!(wrapper, GHOSTTY_CONFIG_WRAPPER);
        let colors = std::fs::read_to_string(cfg_path.with_file_name("redku-colors")).unwrap();
        assert!(colors.contains("background"), "{colors}");
        assert!(marker.exists());
        // Second run: already migrated.
        let result = reconcile_ghostty(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }

    #[test]
    fn ghostty_user_config_gains_include() {
        let (_lock, _guard, cfg_path, _marker) =
            ghostty_home(Some("font-size = 14\nbackground = #111111\n"));
        let hooks = super::super::Hooks::default();
        let result = reconcile_ghostty(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        let result = reconcile_ghostty(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        let body = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            body.starts_with("font-size = 14\nbackground = #111111\n"),
            "{body}"
        );
        assert!(body.contains("config-file = redku-colors"), "{body}");
        let colors = std::fs::read_to_string(cfg_path.with_file_name("redku-colors")).unwrap();
        assert!(colors.contains("background = #111111"), "{colors}");
        assert!(!colors.contains("font-size"), "{colors}");
    }

    #[test]
    fn ghostty_opt_out_left_alone() {
        let (_lock, _guard, cfg_path, marker) =
            ghostty_home(Some("config-file = ?user.conf\nfont-size = 14\n"));
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        std::fs::write(&marker, "done\n").unwrap();
        let hooks = super::super::Hooks::default();
        let result = reconcile_ghostty(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "config-file = ?user.conf\nfont-size = 14\n"
        );
    }
}
