//! Redku's pacman progress bar, mirroring `doctor/reconcile_pacman.go`:
//! seed the ILoveCandy default into /etc/pacman.conf once, for a box
//! installed before the installer set it. Purely cosmetic: pacman
//! draws the transfer bar as Pac-Man eating pellets instead of a row
//! of hashes. The marker makes the seed one-shot, so deleting the
//! line is a decision that sticks.

use std::path::PathBuf;

const CANDY_DIRECTIVE: &str = "ILoveCandy";
const CANDY_MIGRATION: &str = "pacman-ilovecandy";

fn pacman_candy_marker() -> PathBuf {
    PathBuf::from(crate::sys::state_dir())
        .join("migrations")
        .join(CANDY_MIGRATION)
}

/// A commented-out directive, as CachyOS-derived configs ship it.
fn is_commented_candy(trimmed: &str) -> bool {
    let without_hashes = trimmed.trim_start_matches('#');
    without_hashes.trim_start() == CANDY_DIRECTIVE
        || (trimmed.starts_with('#') && trimmed.trim_start_matches('#').trim() == CANDY_DIRECTIVE)
}

/// Activates the directive inside [options]: it uncomments a
/// commented line in place when the config ships one, else inserts
/// the directive under the [options] header. `ok` is false when there
/// is no [options] section to put it in; guessing a spot in a config
/// pacman is about to parse is worse than reporting it. `changed` is
/// false when the directive is already active.
pub(crate) fn enable_i_love_candy(conf: &[u8]) -> (Vec<u8>, bool, bool) {
    let text = String::from_utf8_lossy(conf).into_owned();
    let mut lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
    let mut section = String::new();
    let mut header: Option<usize> = None;
    let mut commented: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed.to_string();
            if section == "[options]" && header.is_none() {
                header = Some(index);
            }
            continue;
        }
        if section != "[options]" {
            continue;
        }
        if trimmed == CANDY_DIRECTIVE {
            return (conf.to_vec(), false, true);
        }
        if commented.is_none() && is_commented_candy(trimmed) {
            commented = Some(index);
        }
    }
    let Some(header_index) = header else {
        return (Vec::new(), false, false);
    };
    match commented {
        Some(index) => lines[index] = CANDY_DIRECTIVE.to_string(),
        None => lines.insert(header_index + 1, CANDY_DIRECTIVE.to_string()),
    }
    (lines.join("\n").into_bytes(), true, true)
}

pub(crate) fn reconcile_pacman_candy(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if !super::has_pacman(hooks) {
        return super::ok_res(redku_i18n::t(
            "not a pacman host; there is no pacman progress bar to configure",
        ));
    }
    let conf = (hooks.pacman_conf)();
    let marker = pacman_candy_marker();
    if crate::sys::exists(&marker.to_string_lossy()) {
        return super::ok_res(redku_i18n::t(
            "pacman progress bar already seeded (yours to change)",
        ));
    }

    let live = match std::fs::read(&conf) {
        Ok(bytes) => bytes,
        Err(err) => {
            return super::warn_res(redku_i18n::tf("could not read %s: %v", &[&conf, &err]))
                .with_fix(redku_i18n::t(
                    "fix the file permissions, then run `redku doctor`",
                ));
        }
    };
    let (next, changed, ok) = enable_i_love_candy(&live);
    if !ok {
        return super::warn_res(redku_i18n::tf(
            "%s has no [options] section to hold the progress-bar default",
            &[&conf],
        ))
        .with_fix(redku_i18n::tf(
            "repair %s (`pacman-conf` parses it), then run `redku doctor`",
            &[&conf],
        ));
    }
    if !changed {
        if !check_only {
            if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
                return super::fail_res(redku_i18n::tf(
                    "could not record the pacman progress-bar seed: %v",
                    &[&err],
                ));
            }
        }
        return super::ok_res(redku_i18n::t("pacman draws Redku's candy progress bar"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "pacman still draws the stock hash progress bar",
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor  (adds ILoveCandy under [options] in %s)",
            &[&conf],
        ));
    }
    if let Err(err) =
        super::snapper::write_root_file(&conf, &String::from_utf8_lossy(&next), "0644")
    {
        return super::fail_res(redku_i18n::tf(
            "could not add the progress-bar default to %s: %v",
            &[&conf, &err],
        ))
        .with_fix(redku_i18n::tf(
            "sudo sed -i '/^\\[options\\]/a %s' %s",
            &[&CANDY_DIRECTIVE, &conf],
        ));
    }
    if let Err(err) = super::snapper::mark_migration(&marker.to_string_lossy()) {
        return super::fail_res(redku_i18n::tf(
            "set the pacman progress bar, but its seed marker could not be written: %v",
            &[&err],
        ))
        .with_fix(redku_i18n::t("run `redku doctor` again"));
    }
    super::fixed_res(redku_i18n::tf(
        "set pacman's candy progress bar in %s (delete the ILoveCandy line to go back; it is not re-added)",
        &[&conf],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_i_love_candy_cases() {
        const STOCK: &str =
            "[options]\nHoldPkg = pacman glibc\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n";
        for (name, conf, want, want_changed, want_ok) in [
            (
                "inserted under the options header",
                STOCK,
                "[options]\nILoveCandy\nHoldPkg = pacman glibc\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n",
                true,
                true,
            ),
            (
                "commented directive is uncommented in place",
                "[options]\nHoldPkg = pacman glibc\n#ILoveCandy\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n",
                "[options]\nHoldPkg = pacman glibc\nILoveCandy\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n",
                true,
                true,
            ),
            (
                "already active is a no-op",
                "[options]\nILoveCandy\nHoldPkg = pacman glibc\n",
                "[options]\nILoveCandy\nHoldPkg = pacman glibc\n",
                false,
                true,
            ),
            (
                "a directive in a repo section does not count as active",
                "[options]\nHoldPkg = pacman glibc\n\n[redku]\nILoveCandy\n",
                "[options]\nILoveCandy\nHoldPkg = pacman glibc\n\n[redku]\nILoveCandy\n",
                true,
                true,
            ),
            (
                "no options section: nothing is guessed",
                "[core]\nInclude = /etc/pacman.d/mirrorlist\n",
                "",
                false,
                false,
            ),
        ] {
            let (out, changed, ok) = enable_i_love_candy(conf.as_bytes());
            assert_eq!((changed, ok), (want_changed, want_ok), "{name}");
            if !ok {
                continue;
            }
            assert_eq!(String::from_utf8_lossy(&out), want, "{name}");
        }
    }

    #[test]
    fn enable_i_love_candy_idempotent() {
        let (once, _, ok) = enable_i_love_candy(b"[options]\nHoldPkg = pacman glibc\n");
        assert!(ok, "first pass did not apply");
        let (twice, changed, ok) = enable_i_love_candy(&once);
        assert!(ok && !changed, "second pass changed={changed} ok={ok}");
        assert_eq!(twice, once, "second pass rewrote the config");
    }
}
