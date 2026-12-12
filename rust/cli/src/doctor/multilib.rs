//! The multilib repository, mirroring `doctor/reconcile_multilib.go`:
//! heal the update failure a box hits when 32-bit packages are
//! installed but [multilib] is switched off in /etc/pacman.conf —
//! `pacman -Syu` then aborts with "could not satisfy dependencies"
//! naming lib32 packages. Nothing is installed or removed: the
//! section is re-enabled (uncommenting the stock stanza, else
//! appending it) and the database synced. When no lib32 package is
//! installed, an absent section is correct.

const MULTILIB_SYNC_HINT: &str = "sudo pacman -Sy";

pub(crate) fn reconcile_multilib_repo(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let conf = (hooks.pacman_conf)();
    if !super::has_pacman(hooks) {
        return super::ok_res(redku_i18n::t(
            "not a pacman box; the repository set is the installer's business",
        ));
    }
    let lib32 = match installed_lib32() {
        Ok(lib32) => lib32,
        Err(err) => {
            return super::warn_res(redku_i18n::tf(
                "could not read the installed set: %v",
                &[&err],
            ));
        }
    };
    if lib32.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no 32-bit packages installed; [multilib] is not needed",
        ));
    }
    let body = match std::fs::read_to_string(&conf) {
        Ok(body) => body,
        Err(err) => {
            return super::warn_res(redku_i18n::tf("could not read %s: %v", &[&conf, &err]));
        }
    };
    if has_multilib_section(&body) {
        return super::ok_res(redku_i18n::tf(
            "%d 32-bit package(s) update from [multilib]",
            &[&lib32.len()],
        ));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%d 32-bit package(s) are installed but [multilib] is disabled, so `pacman -Syu` fails",
            &[&lib32.len()],
        ))
        .with_fix(redku_i18n::tf(
            "redku doctor re-enables [multilib] in %s",
            &[&conf],
        ));
    }
    let (out, ok) = enable_multilib_section(&body);
    if !ok {
        return super::fail_res(redku_i18n::tf(
            "%s has no [multilib] stanza to enable; add it by hand",
            &[&conf],
        ))
        .with_fix(redku_i18n::t(
            "append a [multilib] section with Include = /etc/pacman.d/mirrorlist",
        ));
    }
    if let Err(err) = super::snapper::write_root_file(&conf, &out, "0644") {
        return super::fail_res(redku_i18n::tf("could not write %s: %v", &[&conf, &err]));
    }
    if let Err(err) = sync_multilib_databases() {
        return super::warn_res(redku_i18n::tf(
            "re-enabled [multilib], but syncing package databases failed: %v",
            &[&err],
        ))
        .with_fix(MULTILIB_SYNC_HINT);
    }
    super::fixed_res(redku_i18n::tf(
        "re-enabled [multilib] in %s so the %d 32-bit package(s) can update",
        &[&conf, &lib32.len()],
    ))
}

fn sync_multilib_databases() -> Result<(), String> {
    crate::sys::run("sudo", &["pacman", "-Sy"])
}

/// Installed packages whose names start with lib32-. The query is
/// read-only and needs no root.
fn installed_lib32() -> Result<Vec<String>, String> {
    let out = crate::sys::run_out("pacman", &["-Qq"])?;
    Ok(out
        .lines()
        .map(|line| line.trim())
        .filter(|name| name.starts_with("lib32-"))
        .map(|name| name.to_string())
        .collect())
}

/// Whether the config carries an active [multilib] repository header.
/// A commented "#[multilib]" does not count: pacman never reads it,
/// which is exactly the broken state this reconciler heals.
pub(crate) fn has_multilib_section(conf: &str) -> bool {
    conf.lines().any(|line| line.trim() == "[multilib]")
}

/// Activates the [multilib] repository: uncomments the stock
/// commented stanza pacman's own config ships, else appends the
/// stanza at the end of the file. `ok` is false only when the config
/// is empty, where guessing a spot in a file pacman is about to parse
/// is worse than reporting.
pub(crate) fn enable_multilib_section(conf: &str) -> (String, bool) {
    let mut lines: Vec<String> = conf.split('\n').map(|s| s.to_string()).collect();
    for index in 0..lines.len() {
        if lines[index].trim() != "#[multilib]" {
            continue;
        }
        lines[index] = "[multilib]".to_string();
        for next in (index + 1)..=(index + 4).min(lines.len().saturating_sub(1)) {
            let trimmed = lines[next].trim().to_string();
            if let Some(rest) = trimmed.strip_prefix("#Include") {
                lines[next] = format!("Include{rest}");
                break;
            }
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                break; // a different section began; appending is safer than editing it
            }
        }
        return (lines.join("\n"), true);
    }
    if conf.trim().is_empty() {
        return (String::new(), false);
    }
    (
        format!("{conf}\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n"),
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_multilib_section_cases() {
        for (name, conf, want) in [
            (
                "active section",
                "[options]\nCheckSpace\n\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n",
                true,
            ),
            (
                "commented stock stanza is not enabled",
                "[options]\n#CacheDir = /var/cache/pacman/pkg/\n\n#[multilib]\n#Include = /etc/pacman.d/mirrorlist\n",
                false,
            ),
            (
                "no section at all",
                "[options]\nILoveCandy\n\n[core]\nServer = x\n",
                false,
            ),
        ] {
            assert_eq!(has_multilib_section(conf), want, "{name}");
        }
    }

    #[test]
    fn enable_multilib_section_cases() {
        // Uncomments the stock stanza in place.
        let conf =
            "[options]\nHoldPkg = pacman\n\n#[multilib]\n#Include = /etc/pacman.d/mirrorlist\n";
        let (out, ok) = enable_multilib_section(conf);
        assert!(ok, "enableMultilibSection refused the stock config");
        assert!(
            out.contains("\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n"),
            "stanza not activated:\n{out}"
        );
        assert!(
            !out.contains("#[multilib]"),
            "commented header survived:\n{out}"
        );
        assert!(out.starts_with("[options]\nHoldPkg = pacman"), "{out}");

        // Appends when no stanza exists.
        let conf = "[options]\n\n[core]\nServer = x\n";
        let (out, ok) = enable_multilib_section(conf);
        assert!(
            ok,
            "enableMultilibSection refused a config without the stanza"
        );
        assert!(
            has_multilib_section(&out),
            "appended config does not parse as enabled"
        );
        assert!(
            out.starts_with("[options]"),
            "original content was not preserved:\n{out}"
        );

        // An empty config is reported, not guessed at.
        let (_, ok) = enable_multilib_section("  \n");
        assert!(!ok, "enableMultilibSection accepted an empty config");
    }
}
