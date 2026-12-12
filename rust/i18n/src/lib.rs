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

use std::fmt;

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
/// argument; `%q` consumes it too, rendered as a Go double-quoted literal;
/// `%%` is a literal percent. A verb with no argument left renders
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
        // Optional Go width syntax: %[-][width]verb, space-padded.
        let mut minus = false;
        let mut width: usize = 0;
        let mut first = chars.next();
        if first == Some('-') {
            minus = true;
            first = chars.next();
        }
        while let Some(c @ ('0'..='9')) = first {
            width = width * 10 + (c as usize - '0' as usize);
            first = chars.next();
        }
        match first {
            None => out.push_str("%!(NOVERB)"),
            Some('%') if !minus && width == 0 => out.push('%'),
            Some(verb @ ('s' | 'd' | 'v' | 'q')) => match next.next() {
                Some(arg) => {
                    let rendered = if verb == 'q' {
                        go_quote(&arg.to_string())
                    } else {
                        arg.to_string()
                    };
                    let len = rendered.chars().count();
                    if width > len {
                        let pad = " ".repeat(width - len);
                        if minus {
                            out.push_str(&rendered);
                            out.push_str(&pad);
                        } else {
                            out.push_str(&pad);
                            out.push_str(&rendered);
                        }
                    } else {
                        out.push_str(&rendered);
                    }
                }
                None => out.push_str(&format!("%!{verb}(MISSING)")),
            },
            Some(other) => {
                out.push('%');
                if minus {
                    out.push('-');
                }
                if width > 0 {
                    out.push_str(&width.to_string());
                }
                out.push(other);
            }
        }
    }
    out
}

/// Go's `%q` for the string domain this CLI sees: a double-quoted
/// literal with `\"`, `\\` and the common control escapes, printable
/// characters otherwise verbatim.
fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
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
    fn tf_q_verb_quotes_like_go() {
        assert_eq!(tf("layout %q", &[&"fr"]), "layout \"fr\"");
        assert_eq!(tf("layout %q", &[&"a\"b\\c"]), "layout \"a\\\"b\\\\c\"");
        assert_eq!(tf("%q", &[&"tab\there"]), "\"tab\\there\"");
        assert_eq!(tf("%q", &[]), "%!q(MISSING)");
    }

    #[test]
    fn tf_width_verb_pads_like_go() {
        assert_eq!(
            tf("keyring %-8s (%s)", &[&"login", &"default"]),
            "keyring login    (default)"
        );
        assert_eq!(tf("[%8s]", &[&"ab"]), "[      ab]");
        assert_eq!(tf("[%-3s]", &[&"abcd"]), "[abcd]");
        assert_eq!(tf("%-8s", &[]), "%!s(MISSING)");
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
