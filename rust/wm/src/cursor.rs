//! The cursor store may name a role instead of a concrete theme.
//! "DYNAMIC" is the Hub's wallpaper-following pick; every surface that
//! wears or emits the cursor resolves the sentinel so it never reaches a
//! compositor as a theme name that does not exist on disk.

/// The stored sentinel for the wallpaper-following pick.
pub const CURSOR_THEME_DYNAMIC: &str = "DYNAMIC";
/// The concrete theme behind the sentinel.
pub const CURSOR_THEME_MATERIAL: &str = "Bibata-Material-Redku";

/// Maps the stored theme onto one installed on disk; anything that is not
/// the sentinel passes through untouched.
pub fn resolve_cursor_theme(theme: &str) -> String {
    if theme == CURSOR_THEME_DYNAMIC {
        CURSOR_THEME_MATERIAL.to_string()
    } else {
        theme.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_cursor_theme_cases() {
        assert_eq!(resolve_cursor_theme("DYNAMIC"), "Bibata-Material-Redku");
        assert_eq!(
            resolve_cursor_theme("Bibata-Modern-Ice"),
            "Bibata-Modern-Ice"
        );
        assert_eq!(resolve_cursor_theme(""), "");
    }
}
