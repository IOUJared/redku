//! The list of applications a Redku install delivers once and never
//! puts back, mirroring `ryoku/cli/internal/ryokumanifest`: a plain
//! table read by the doctor's shipped-apps reconciler. A packaged
//! install is local-only: there is no release manifest to fetch and
//! no channel to compare against, so nothing here describes a
//! remote release.

/// A package the release delivers once and never puts back: the
/// user's removal stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub pkg: &'static str,
    pub what: &'static str,
}

/// Membership rule: a standalone application or optional surface
/// whose absence can be explained where it is used. Tools required
/// by an unguarded shell surface (grim, playerctl, matugen, cava,
/// and the pill's OCR/capture backends) stay hard dependencies.
pub fn apps() -> Vec<App> {
    [
        (
            "kitty",
            "the default terminal (Settings > App Overrides repoints the terminal role)",
        ),
        ("fish", "the optional interactive shell"),
        ("blesh", "Bash line editor"),
        ("starship", "the shell prompt"),
        ("fastfetch", "system summary the launcher opens"),
        ("yazi", "terminal file manager"),
        ("neovim", "the shipped editor"),
        ("nautilus", "the graphical file manager"),
        (
            "nautilus-python",
            "the Redku stash actions in Nautilus' right-click menu",
        ),
        (
            "waifu2x-ncnn-vulkan",
            "AI upscale behind ryoshot Beautify HD and ryowalls Enhance",
        ),
        ("mpv", "playback for the launcher's radio"),
        ("mpv-mpris", "media controls for the launcher's radio"),
        ("ryomanager", "system monitor and task manager"),
        (
            "pavucontrol",
            "the GUI mixer the bar's Open audio button launches",
        ),
        ("songrec", "Recognize Music in the launcher"),
        (
            "openrgb",
            "keyboard and mouse lighting (Ryogami settings > Lighting)",
        ),
        ("gamescope", "the nested gaming micro-compositor"),
        ("gamemode", "the gaming performance governor Steam invokes"),
        ("mangohud", "the in-game FPS and frametime overlay"),
    ]
    .into_iter()
    .map(|(pkg, what)| App { pkg, what })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apps_table_shape() {
        let apps = apps();
        assert_eq!(apps.len(), 19);
        assert_eq!(apps[0].pkg, "kitty");
        assert!(apps.iter().all(|app| !app.what.is_empty()));
    }
}
