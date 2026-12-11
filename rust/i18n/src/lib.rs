//! Redku's UI string helper. Redku ships English only: there is no language
//! table and no catalog on disk, so [`t`] returns the string it was given
//! and [`tf`] fills it.
//!
//! Every Redku surface still wraps the text it displays, which keeps the
//! English source string as the key:
//!
//! ```text
//! let title = redku_i18n::t("Pick a disk");
//! let line = redku_i18n::tf("formatting {} as btrfs", &[&dev]);
//! ```
//!
//! The wrappers cost nothing at runtime and keep every call site ready for a
//! localized build, without carrying the catalog to get there. This crate
//! mirrors `ryoku/i18n` function for function.

use std::fmt::{self, Write as _};

/// The active language code. Redku ships English only.
pub fn lang() -> &'static str {
    "en"
}

/// Whether the active language is written right to left. English is left to
/// right, so it is always false and a surface that roots its layout on it
/// stays unmirrored.
pub fn rtl() -> bool {
    false
}

/// A displayed string. English is the only language shipped, so the source
/// string is the return value.
pub fn t(text: &str) -> &str {
    text
}

/// Fills a format string with its arguments, after the same pass through
/// [`t`] a plain string takes. `%s`, `%d` and `%v` each consume the next
/// argument; `%%` is a literal percent. A verb with no argument left renders
/// as `%!verb(MISSING)`, matching the Go `fmt.Sprintf` behaviour callers
/// were written against.
pub fn tf(format: &str, args: &[&dyn fmt::Display]) -> String {
    let format = t(format);
    let mut out = String::with_capacity(format.len());
    let mut chars = format.chars();
    let mut next = args.iter();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            None => out.push_str("%!(NOVERB)"),
            Some('%') => out.push('%'),
            Some(verb @ ('s' | 'd' | 'v')) => match next.next() {
                Some(arg) => {
                    let _ = write!(out, "{arg}");
                }
                None => out.push_str(&format!("%!{verb}(MISSING)")),
            },
            Some(other) => {
                out.push('%');
                out.push(other);
            }
        }
    }
    out
}

/// Where a build with catalogs would activate one. Redku ships English
/// only, so any code is accepted and ignored, and English stays in force.
/// It returns the code in force.
pub fn use_lang(_code: &str) -> &'static str {
    "en"
}

#[cfg(test)]
mod tests {
    use super::{lang, rtl, t, tf, use_lang};

    // English is the only language: a lookup returns its string and a format
    // fills in place, so a wrapped string reads exactly as it was written.
    // Mirrors ryoku/i18n/i18n_test.go.
    #[test]
    fn t_and_tf_are_english() {
        assert_eq!(t("Power limit"), "Power limit");
        assert_eq!(
            tf("formatting %s as %s", &[&"/dev/sda1", &"btrfs"]),
            "formatting /dev/sda1 as btrfs"
        );
        assert_eq!(
            tf("%d stream(s) on the default sink %s", &[&2, &"alsa"]),
            "2 stream(s) on the default sink alsa"
        );
    }

    #[test]
    fn tf_edge_cases_match_go_sprintf() {
        assert_eq!(tf("100%%", &[]), "100%");
        assert_eq!(tf("%s", &[]), "%!s(MISSING)");
        assert_eq!(tf("trailing %", &[]), "trailing %!(NOVERB)");
        assert_eq!(tf("%x", &[&7]), "%x");
    }

    // Selecting a language leaves English in force and says so, so a caller
    // that still passes a code gets a truthful answer rather than a silent
    // switch.
    #[test]
    fn use_keeps_english() {
        for code in ["", "auto", "Auto", "en", "pl", "Español"] {
            assert_eq!(use_lang(code), "en", "Use({code:?})");
        }
        assert_eq!(lang(), "en");
        assert!(!rtl(), "English is left to right, so RTL must be false");
    }
}
