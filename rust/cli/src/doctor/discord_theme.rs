//! The Redku Discord theme, mirroring
//! `doctor/reconcile_discord_theme.go`: Redku ships its Discord
//! theme for Vesktop and Equibop beside Matugen's Midnight, and a
//! profile from before that is switched once — a theme Redku
//! provided (Midnight or the palette bridge's Midnight base) or no
//! theme at all becomes the shipped one, and a theme picked from
//! elsewhere stays. The switch is recorded per client, so a later
//! choice made in the client stands. Flathub Vesktop gets the same
//! switch, with a copy of the shipped theme kept current.

use std::path::PathBuf;

pub(crate) const RYOKU_DISCORD_THEME: &str = "ryoku-discord.theme.css";
const DISCORD_MIDNIGHT: &str = "matugen.css";
const BRIDGE_MIDNIGHT_THEME: &str = "midnight-ryoku.theme.css";
const VESKTOP_FLATPAK_ID: &str = "dev.vencord.Vesktop";

#[derive(Debug, Clone)]
pub(crate) struct DiscordProfile {
    pub name: &'static str,
    pub marker: &'static str,
    pub dir: PathBuf,
    pub client: &'static str,
    pub app: &'static str,
}

/// Native Vesktop and Equibop under ~/.config and the Flathub
/// Vesktop.
pub(crate) fn discord_profiles() -> Vec<DiscordProfile> {
    let config = crate::sys::config_home();
    vec![
        DiscordProfile {
            name: "Vesktop",
            marker: "vesktop",
            dir: PathBuf::from(&config).join("vesktop"),
            client: "vesktop",
            app: "",
        },
        DiscordProfile {
            name: "Equibop",
            marker: "equibop",
            dir: PathBuf::from(&config).join("equibop"),
            client: "equibop",
            app: "",
        },
        DiscordProfile {
            name: "Flathub Vesktop",
            marker: "vesktop-flathub",
            dir: PathBuf::from(crate::sys::home())
                .join(".var/app")
                .join(VESKTOP_FLATPAK_ID)
                .join("config/vesktop"),
            client: "",
            app: VESKTOP_FLATPAK_ID,
        },
    ]
}

fn discord_theme_marker(client: &str) -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku/migrations")
        .join(format!("{client}-ryoku-discord-theme"))
}

/// The one-time switch of a profile's enabled themes. The themes
/// Redku provided (Midnight and the bridge's Midnight base) give
/// way to the shipped theme, which takes the first one's place, and
/// an empty list gains it. A list that already shows the Redku
/// theme, or only themes from elsewhere, is left as it is.
pub(crate) fn switched_discord_themes(themes: &[String]) -> (Vec<String>, bool) {
    if shows_ryoku_theme(themes) {
        return (themes.to_vec(), false);
    }
    if themes.is_empty() {
        return (vec![RYOKU_DISCORD_THEME.to_string()], true);
    }
    let mut out: Vec<String> = Vec::new();
    let mut placed = false;
    for theme in themes {
        if theme != DISCORD_MIDNIGHT && theme != BRIDGE_MIDNIGHT_THEME {
            out.push(theme.clone());
        } else if !placed {
            out.push(RYOKU_DISCORD_THEME.to_string());
            placed = true;
        }
    }
    (out, placed)
}

/// Whether the enabled themes include the Redku theme: the shipped
/// copy, or one installed under its upstream name.
pub(crate) fn shows_ryoku_theme(themes: &[String]) -> bool {
    themes
        .iter()
        .any(|theme| theme == RYOKU_DISCORD_THEME || theme.eq_ignore_ascii_case("ryoku.theme.css"))
}

pub(crate) struct DiscordSettings {
    pub path: PathBuf,
    pub fields: serde_json::Map<String, serde_json::Value>,
    pub themes: Vec<String>,
}

pub(crate) fn read_discord_settings(path: &std::path::Path) -> Result<DiscordSettings, String> {
    let raw = std::fs::read(path).map_err(|err| err.to_string())?;
    let fields = super::shell_config::parse_top_object(&raw)
        .map_err(|_| format!("{} is not a settings object", path.display()))?;
    let mut themes: Vec<String> = Vec::new();
    if let Some(field) = fields.get("enabledThemes") {
        match field {
            serde_json::Value::Array(items) => {
                for item in items {
                    match item.as_str() {
                        Some(theme) => themes.push(theme.to_string()),
                        None => {
                            return Err(format!(
                                "{} lists its themes in an unknown form",
                                path.display()
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(format!(
                    "{} lists its themes in an unknown form",
                    path.display()
                ));
            }
        }
    }
    Ok(DiscordSettings {
        path: path.to_path_buf(),
        fields,
        themes,
    })
}

impl DiscordSettings {
    pub(crate) fn save(&mut self, themes: &[String]) -> Result<(), String> {
        self.fields.insert(
            "enabledThemes".to_string(),
            serde_json::Value::Array(
                themes
                    .iter()
                    .map(|theme| serde_json::Value::String(theme.clone()))
                    .collect(),
            ),
        );
        let bytes = marshal_discord_settings(&self.fields);
        super::desktop_store::write_store(&self.path.to_string_lossy(), &bytes)?;
        self.themes = themes.to_vec();
        Ok(())
    }
}

/// Go's settings encoder: 4-space indent, no HTML escaping, trailing
/// newline from Encode.
fn marshal_discord_settings(fields: &serde_json::Map<String, serde_json::Value>) -> Vec<u8> {
    let pretty =
        super::shell_config::marshal_indent_sorted(&serde_json::Value::Object(fields.clone()));
    let unescaped = pretty
        .replace("\\u003c", "<")
        .replace("\\u003e", ">")
        .replace("\\u0026", "&");
    let mut out = String::new();
    for line in unescaped.lines() {
        let leading = line.len() - line.trim_start_matches(' ').len();
        for _ in 0..leading {
            out.push_str("  ");
        }
        out.push_str(&line[leading..]);
        out.push('\n');
    }
    out.into_bytes()
}

pub(crate) fn reconcile_discord_theme(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let mut did: Vec<String> = Vec::new();
    for profile in discord_profiles() {
        let (changes, stop) = reconcile_discord_profile(&profile, check_only, hooks);
        did.extend(changes);
        if let Some(result) = stop {
            return result;
        }
    }
    if did.is_empty() {
        return super::ok_res(redku_i18n::t(
            "Discord clients show the Redku theme or one you picked",
        ));
    }
    if check_only {
        return super::would_res(did.join("; ")).with_fix("redku doctor");
    }
    super::fixed_res(did.join("; "))
}

/// Converges one profile and reports what it changed, or would
/// change under checkOnly.
fn reconcile_discord_profile(
    profile: &DiscordProfile,
    check_only: bool,
    hooks: &super::Hooks,
) -> (Vec<String>, Option<super::RecResult>) {
    let mut did: Vec<String> = Vec::new();
    let path = profile.dir.join("settings/settings.json");
    let Ok(info) = std::fs::symlink_metadata(&path) else {
        return (did, None); // no profile yet: the seed covers a native one
    };
    if info.file_type().is_symlink() {
        return (did, None); // linked in from elsewhere: it and the theme it shows are the user's
    }
    if !profile.app.is_empty() {
        match lay_discord_theme(&profile.dir, check_only) {
            Ok((ready, changed)) => {
                if !ready {
                    return (did, None); // nothing to copy until materialize lays the theme
                }
                if changed && check_only {
                    did.push(redku_i18n::tf(
                        "%s would get the Redku Discord theme in its own folder",
                        &[&profile.name],
                    ));
                } else if changed {
                    did.push(redku_i18n::tf(
                        "%s has the Redku Discord theme in its own folder",
                        &[&profile.name],
                    ));
                }
            }
            Err(err) => {
                let result = super::fail_res(redku_i18n::tf(
                    "could not copy the Redku Discord theme for %s: %v",
                    &[&profile.name, &err],
                ))
                .with_fix("redku doctor");
                return (did, Some(result));
            }
        }
    } else if !crate::sys::exists(
        &profile
            .dir
            .join("themes")
            .join(RYOKU_DISCORD_THEME)
            .to_string_lossy(),
    ) {
        return (did, None); // not laid yet: switching now would enable a missing file
    }
    let mut settings = match read_discord_settings(&path) {
        Ok(settings) => settings,
        Err(err) => {
            let result = super::warn_res(redku_i18n::tf(
                "could not read the %s settings: %v",
                &[&profile.name, &err],
            ));
            return (did, Some(result));
        }
    };
    let instance = if !profile.app.is_empty() {
        (hooks.flatpak_app_instance)(profile.app)
    } else {
        (hooks.discord_client_instance)(&profile.dir.to_string_lossy(), profile.client)
    };
    let marker = discord_theme_marker(profile.marker);
    let mut state = std::fs::read_to_string(&marker)
        .map(|raw| raw.trim().to_string())
        .unwrap_or_default();
    let mark = |value: &str, state: &mut String, check_only: bool| {
        *state = value.to_string();
        if !check_only {
            if let Some(parent) = marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker, format!("{value}\n"));
        }
    };

    let first = state.is_empty();
    let pending_here = !instance.is_empty() && state == format!("pending {instance}");
    if first || pending_here {
        let (next, changed) = switched_discord_themes(&settings.themes.clone());
        if changed {
            let done = if instance.is_empty() {
                redku_i18n::tf("%s now uses the Redku Discord theme", &[&profile.name])
            } else {
                redku_i18n::tf(
                    "%s switches to the Redku Discord theme when it next starts",
                    &[&profile.name],
                )
            };
            let would = redku_i18n::tf(
                "%s would switch to the Redku Discord theme",
                &[&profile.name],
            );
            if let Some(stop) = apply_themes(
                &mut settings,
                &next,
                &done,
                &would,
                check_only,
                profile.name,
                &mut did,
            ) {
                return (did, Some(stop));
            }
        }
        if changed && !instance.is_empty() {
            mark(&format!("pending {instance}"), &mut state, check_only);
        } else if first {
            mark("done", &mut state, check_only);
        }
    } else if state.starts_with("pending ") {
        // The instance open at the switch has closed, so the client
        // has read the file since: what it shows now is the user's.
        mark("done", &mut state, check_only);
    }

    // The palette bridge's Midnight base is only ever enabled by a
    // bridge setup, and layered under the Redku theme it changes
    // the theme's layout.
    if let Some(position) = settings
        .themes
        .iter()
        .position(|theme| theme == BRIDGE_MIDNIGHT_THEME)
    {
        if shows_ryoku_theme(&settings.themes) {
            let mut next = settings.themes.clone();
            next.remove(position);
            let done = redku_i18n::tf(
                "%s stops layering the palette bridge's Midnight under the Redku Discord theme",
                &[&profile.name],
            );
            let would = redku_i18n::tf(
                "%s would stop layering the palette bridge's Midnight under the Redku Discord theme",
                &[&profile.name],
            );
            if let Some(stop) = apply_themes(
                &mut settings,
                &next,
                &done,
                &would,
                check_only,
                profile.name,
                &mut did,
            ) {
                return (did, Some(stop));
            }
        }
    }
    (did, None)
}

fn apply_themes(
    settings: &mut DiscordSettings,
    themes: &[String],
    done: &str,
    would: &str,
    check_only: bool,
    profile_name: &str,
    did: &mut Vec<String>,
) -> Option<super::RecResult> {
    if check_only {
        settings.themes = themes.to_vec();
        did.push(would.to_string());
        return None;
    }
    if let Err(err) = settings.save(themes) {
        return Some(
            super::fail_res(redku_i18n::tf(
                "could not save the %s settings: %v",
                &[&profile_name, &err],
            ))
            .with_fix("redku doctor"),
        );
    }
    did.push(done.to_string());
    None
}

/// Keeps the shipped theme in a profile materialize does not reach,
/// copied from the one it laid for native Vesktop. The file name is
/// Redku's own, so an older copy is replaced. ready is false while
/// there is nothing to copy yet; changed reports a copy written, or
/// one checkOnly would write.
fn lay_discord_theme(dir: &std::path::Path, check_only: bool) -> Result<(bool, bool), String> {
    let shipped_path = PathBuf::from(crate::sys::config_home())
        .join("vesktop/themes")
        .join(RYOKU_DISCORD_THEME);
    let shipped = match std::fs::read(&shipped_path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok((false, false)),
    };
    let dst = dir.join("themes").join(RYOKU_DISCORD_THEME);
    if let Ok(have) = std::fs::read(&dst) {
        if have == shipped {
            return Ok((true, false));
        }
    }
    if check_only {
        return Ok((true, true));
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    super::desktop_store::write_store(&dst.to_string_lossy(), &shipped)?;
    Ok((true, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn switched_discord_themes_cases() {
        let ours = RYOKU_DISCORD_THEME;
        for (name, themes, want, change) in [
            (
                "no theme gains the default",
                vec![],
                vec![ours.to_string()],
                true,
            ),
            (
                "Midnight gives way",
                vec!["matugen.css".to_string()],
                vec![ours.to_string()],
                true,
            ),
            (
                "the first Redku theme's place is kept",
                vec![
                    "tweak.css".to_string(),
                    "matugen.css".to_string(),
                    "midnight-ryoku.theme.css".to_string(),
                ],
                vec!["tweak.css".to_string(), ours.to_string()],
                true,
            ),
            (
                "a theme from elsewhere stays",
                vec!["ClearVision.theme.css".to_string()],
                vec!["ClearVision.theme.css".to_string()],
                false,
            ),
            (
                "a hand-installed upstream theme stays",
                vec!["Ryoku.theme.css".to_string()],
                vec!["Ryoku.theme.css".to_string()],
                false,
            ),
            (
                "the shipped theme stays beside Midnight",
                vec![ours.to_string(), "matugen.css".to_string()],
                vec![ours.to_string(), "matugen.css".to_string()],
                false,
            ),
        ] {
            let (got, changed) = switched_discord_themes(&themes);
            assert_eq!((got, changed), (want, change), "{name}");
        }
    }

    struct DiscordFixture {
        home: PathBuf,
        settings: PathBuf,
        marker: PathBuf,
        flatpak_settings: PathBuf,
        flatpak_theme: PathBuf,
        flatpak_marker: PathBuf,
        instance: Rc<RefCell<String>>,
    }

    fn fixture(
        settings_body: &str,
    ) -> (
        std::sync::MutexGuard<'static, ()>,
        EnvGuard,
        DiscordFixture,
        super::super::Hooks,
    ) {
        let lock = env_lock();
        let home = temp_dir("discord-home");
        let config = temp_dir("discord-config");
        let state = temp_dir("discord-state");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &config.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
        ]);
        let shipped = config.join("vesktop/themes").join(RYOKU_DISCORD_THEME);
        std::fs::create_dir_all(shipped.parent().unwrap()).unwrap();
        std::fs::write(&shipped, "/* shipped */\n").unwrap();
        let settings = config.join("vesktop/settings/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, settings_body).unwrap();
        let flatpak_dir = home.join(".var/app/dev.vencord.Vesktop/config/vesktop");
        let flatpak_settings = flatpak_dir.join("settings/settings.json");
        std::fs::create_dir_all(flatpak_settings.parent().unwrap()).unwrap();
        std::fs::write(&flatpak_settings, settings_body).unwrap();
        let instance = Rc::new(RefCell::new(String::new()));
        let flatpak_instance = Rc::new(RefCell::new(String::new()));
        let instance_read = instance.clone();
        let flatpak_read = flatpak_instance.clone();
        let hooks = super::super::Hooks {
            discord_client_instance: Rc::new(move |_, _| instance_read.borrow().clone()),
            flatpak_app_instance: Rc::new(move |_| flatpak_read.borrow().clone()),
            ..super::super::Hooks::default()
        };
        (
            lock,
            guard,
            DiscordFixture {
                home: home.clone(),
                settings,
                marker: state.join("redku/migrations/vesktop-ryoku-discord-theme"),
                flatpak_settings: flatpak_settings.clone(),
                flatpak_theme: flatpak_dir.join("themes").join(RYOKU_DISCORD_THEME),
                flatpak_marker: state.join("redku/migrations/vesktop-flathub-ryoku-discord-theme"),
                instance,
            },
            hooks,
        )
    }

    fn themes_at(path: &std::path::Path) -> Vec<String> {
        let raw = std::fs::read_to_string(path).unwrap_or_default();
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        parsed["enabledThemes"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn discord_theme_switches_once_and_waits_for_open_client() {
        let (_lock, _guard, fixture, hooks) = fixture(
            r#"{"useQuickCss": false, "enabledThemes": ["matugen.css"], "plugins": {"NoTrack": {"enabled": true}}, "note": "<b>"}"#,
        );
        *fixture.instance.borrow_mut() = "41:900".to_string();

        let result = reconcile_discord_theme(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );
        assert_eq!(themes_at(&fixture.settings), ["matugen.css"]);

        let result = reconcile_discord_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(result.detail.contains("next starts"), "{result:?}");
        assert_eq!(themes_at(&fixture.settings), [RYOKU_DISCORD_THEME]);
        // The note survives unescaped, other keys intact.
        let raw = std::fs::read_to_string(&fixture.settings).unwrap();
        assert!(raw.contains("\"<b>\""), "{raw}");
        assert_eq!(
            std::fs::read_to_string(&fixture.marker).unwrap().trim(),
            "pending 41:900"
        );

        // Client still open: a rewrite dropping the switch is answered again.
        let mut settings = read_discord_settings(&fixture.settings).unwrap();
        settings.save(&["matugen.css".to_string()]).unwrap();
        let result = reconcile_discord_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(themes_at(&fixture.settings), [RYOKU_DISCORD_THEME]);

        // Client closed: its choice stands.
        *fixture.instance.borrow_mut() = String::new();
        let result = reconcile_discord_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(&fixture.marker).unwrap().trim(),
            "done"
        );
    }

    #[test]
    fn discord_theme_stops_layering_bridge_midnight() {
        let (_lock, _guard, fixture, hooks) = fixture(
            r#"{"enabledThemes": ["ryoku-discord.theme.css", "midnight-ryoku.theme.css"]}"#,
        );
        std::fs::create_dir_all(fixture.marker.parent().unwrap()).unwrap();
        std::fs::write(&fixture.marker, "done\n").unwrap();
        // also mark flathub done so only native profile acts
        std::fs::create_dir_all(fixture.flatpak_marker.parent().unwrap()).unwrap();
        std::fs::write(&fixture.flatpak_marker, "done\n").unwrap();
        std::fs::create_dir_all(fixture.flatpak_theme.parent().unwrap()).unwrap();
        std::fs::write(&fixture.flatpak_theme, "x").unwrap();
        let result = reconcile_discord_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert_eq!(themes_at(&fixture.settings), [RYOKU_DISCORD_THEME]);
    }

    #[test]
    fn discord_theme_leaves_linked_settings_alone() {
        let (_lock, _guard, fixture, hooks) = fixture(r#"{"enabledThemes": ["matugen.css"]}"#);
        // Replace settings with a symlink: never touched.
        let target = fixture.home.join("elsewhere.json");
        std::fs::write(&target, r#"{"enabledThemes": ["matugen.css"]}"#).unwrap();
        std::fs::remove_file(&fixture.settings).unwrap();
        std::os::unix::fs::symlink(&target, &fixture.settings).unwrap();
        let result = reconcile_discord_theme(false, &hooks);
        // Native profile skipped; flathub profile has plain settings and
        // no shipped theme copy yet in its folder but layDiscordTheme copies.
        assert_ne!(result.status, super::super::RecStatus::Failed, "{result:?}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            r#"{"enabledThemes": ["matugen.css"]}"#
        );
    }

    #[test]
    fn discord_theme_reaches_flathub_vesktop() {
        let (_lock, _guard, fixture, hooks) = fixture(r#"{"enabledThemes": ["matugen.css"]}"#);
        // Native profile: mark done so only flathub acts.
        std::fs::create_dir_all(fixture.marker.parent().unwrap()).unwrap();
        std::fs::write(&fixture.marker, "done\n").unwrap();
        let result = reconcile_discord_theme(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(
            fixture.flatpak_theme.exists(),
            "theme copied into flathub folder"
        );
        assert_eq!(themes_at(&fixture.flatpak_settings), [RYOKU_DISCORD_THEME]);
    }
}
