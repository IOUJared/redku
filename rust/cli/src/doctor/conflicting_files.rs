//! Conflicting Redku files, mirroring `reconcileConflictingRyokuFiles`
//! in `doctor/doctor.go`: paths the redku-desktop package owns that
//! earlier deploys seeded unowned collide with the package on
//! `pacman -Syu` ("exists in filesystem") and abort the whole atomic
//! transaction. Clearing the copies lets the next update adopt them.
//! The glob list is `updater.RyokuOverwriteGlob` itself, split: one
//! source of truth, no drift.

use std::collections::HashSet;
use std::path::PathBuf;

/// The files matching `globs` that pacman does not own: the
/// deploy-seeded leftovers that block -Syu. Pure over its injected
/// probes, so the selection is unit-testable without a real
/// filesystem or pacman database.
pub(crate) fn stray_redku_files(
    globs: &[String],
    glob: &dyn Fn(&str) -> Vec<String>,
    owned: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pattern in globs {
        for matched in glob(pattern) {
            if seen.contains(&matched) || owned(&matched) {
                continue;
            }
            seen.insert(matched.clone());
            out.push(matched);
        }
    }
    out
}

pub(crate) fn reconcile_conflicting_redku_files(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let (note, applicable) = super::pacman_host("pacman file ownership checks", hooks);
    if !applicable {
        return note.expect("pacmanHost returns a note when not applicable");
    }
    // Only a packaged box hits the conflict. A dev checkout has no
    // redku-desktop, and deploy.sh's unowned helpers there are
    // correct, so leave them be.
    if !(hooks.package_installed)("redku-desktop") {
        return super::ok_res(redku_i18n::t(
            "dev checkout (no redku-desktop); deploy-seeded helpers are expected",
        ));
    }
    let globs: Vec<String> = crate::updater::update::REDKU_OVERWRITE_GLOB
        .split(',')
        .map(|s| s.to_string())
        .collect();
    let stray = stray_redku_files(&globs, &|pattern| glob_paths(pattern), &|path| {
        (hooks.pkg_owns_file)(path)
    });
    if stray.is_empty() {
        return super::ok_res(redku_i18n::t("no unowned Redku files blocking pacman"));
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "%d unowned Redku file(s) block `pacman -Syu` (deploy-seeded): %s",
            &[&stray.len(), &stray.join(", ")],
        ))
        .with_fix(redku_i18n::tf("sudo rm -f %s", &[&stray.join(" ")]));
    }
    for file in &stray {
        if let Err(err) = crate::sys::sudo(&["rm", "-f", file]) {
            return super::fail_res(redku_i18n::tf("could not remove %s: %v", &[&file, &err]))
                .with_fix(redku_i18n::tf("sudo rm -f %s", &[&stray.join(" ")]));
        }
    }
    super::fixed_res(redku_i18n::tf(
        "removed %d unowned Redku file(s) so the next update adopts them: %s",
        &[&stray.len(), &stray.join(", ")],
    ))
}

/// Minimal single-segment glob for the overwrite patterns: `*` and
/// `?` match within one path segment, literal segments descend.
/// Mirrors `filepath.Glob` for the shapes REDKU_OVERWRITE_GLOB uses.
pub(crate) fn glob_paths(pattern: &str) -> Vec<String> {
    let absolute = pattern.starts_with('/');
    let segments: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let mut current: Vec<PathBuf> = vec![if absolute {
        PathBuf::from("/")
    } else {
        PathBuf::from(".")
    }];
    for segment in &segments {
        let mut next: Vec<PathBuf> = Vec::new();
        if segment.contains('*') || segment.contains('?') {
            for dir in &current {
                let Ok(entries) = std::fs::read_dir(dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if wildcard_match(segment, &name) {
                        next.push(dir.join(&name));
                    }
                }
            }
        } else {
            for dir in &current {
                let candidate = dir.join(segment);
                if candidate.exists() || std::fs::symlink_metadata(&candidate).is_ok() {
                    next.push(candidate);
                }
            }
        }
        next.sort();
        current = next;
        if current.is_empty() {
            break;
        }
    }
    current
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    fn inner(pattern: &[char], text: &[char]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        match pattern[0] {
            '*' => (0..=text.len()).any(|skip| inner(&pattern[1..], &text[skip..])),
            '?' => !text.is_empty() && inner(&pattern[1..], &text[1..]),
            literal => !text.is_empty() && text[0] == literal && inner(&pattern[1..], &text[1..]),
        }
    }
    inner(&pattern, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stray_redku_files_selects_unowned_only() {
        let glob = |pattern: &str| -> Vec<String> {
            let owned_names: &[&str] = match pattern {
                "/usr/bin/redku-*" => &["/usr/bin/redku-dns", "/usr/bin/redku-gpu"],
                "/usr/share/polkit-1/rules.d/*redku*.rules" => {
                    &["/usr/share/polkit-1/rules.d/50-redku-dns.rules"]
                }
                "/usr/share/plymouth/themes/redku/*" => &[
                    "/usr/share/plymouth/themes/redku/bullet.png",
                    "/usr/share/plymouth/themes/redku/logo.png",
                ],
                "/usr/lib/systemd/system/redku-*" => {
                    &["/usr/lib/systemd/system/redku-network-kill-guard.service"]
                }
                "/usr/share/redku/boot/*" => &["/usr/share/redku/boot/default.conf"],
                "/etc/systemd/logind.conf.d/10-redku-lid.conf" => {
                    &["/etc/systemd/logind.conf.d/10-redku-lid.conf"]
                }
                "/usr/lib/environment.d/*redku*" => &[
                    "/usr/lib/environment.d/98-redku-dbus.conf",
                    "/usr/lib/environment.d/99-redku-session.conf",
                ],
                "/usr/share/redku/xdg/dbus-1/services/*" => {
                    &["/usr/share/redku/xdg/dbus-1/services/org.freedesktop.secrets.service"]
                }
                _ => &[],
            };
            owned_names.iter().map(|s| s.to_string()).collect()
        };
        let owned = |path: &str| -> bool {
            path == "/usr/bin/redku-gpu"
                || path == "/usr/share/plymouth/themes/redku/logo.png"
                || path == "/usr/lib/environment.d/99-redku-session.conf"
        };
        let globs: Vec<String> = crate::updater::update::REDKU_OVERWRITE_GLOB
            .split(',')
            .map(|s| s.to_string())
            .collect();
        let got = stray_redku_files(&globs, &glob, &owned);
        let want: HashSet<String> = [
            "/usr/bin/redku-dns",
            "/usr/share/polkit-1/rules.d/50-redku-dns.rules",
            "/usr/share/plymouth/themes/redku/bullet.png",
            "/usr/lib/systemd/system/redku-network-kill-guard.service",
            "/usr/share/redku/boot/default.conf",
            "/etc/systemd/logind.conf.d/10-redku-lid.conf",
            "/usr/lib/environment.d/98-redku-dbus.conf",
            "/usr/share/redku/xdg/dbus-1/services/org.freedesktop.secrets.service",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(got.iter().cloned().collect::<HashSet<_>>(), want);
        assert_eq!(got.len(), want.len(), "duplicates leaked: {got:?}");
    }

    #[test]
    fn glob_paths_matches_segments() {
        let dir = crate::sys::testenv::temp_dir("glob-paths");
        std::fs::write(dir.join("redku-dns"), "").unwrap();
        std::fs::write(dir.join("redku-gpu"), "").unwrap();
        std::fs::write(dir.join("other"), "").unwrap();
        let pattern = format!("{}/*redku*", dir.display());
        let mut got = glob_paths(&pattern);
        got.sort();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].ends_with("redku-dns"), "{got:?}");
        assert!(got[1].ends_with("redku-gpu"), "{got:?}");
        assert!(glob_paths(&format!("{}/nope-*", dir.display())).is_empty());
    }
}
