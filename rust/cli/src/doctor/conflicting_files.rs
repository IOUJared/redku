//! Conflicting Redku files, mirroring `reconcileConflictingRyokuFiles`
//! in `doctor/doctor.go`: paths the redku-desktop package owns that
//! earlier deploys seeded unowned collide with the package on
//! `pacman -Syu` ("exists in filesystem") and abort the whole atomic
//! transaction. Clearing the copies lets the next update adopt them.
//! The glob list is `updater.RyokuOverwriteGlob` itself, split: one
//! source of truth, no drift.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Bound one `pacman -Qo` invocation so a huge glob expansion cannot
/// trip ARG_MAX or hold an unbounded argument vector.
const MAX_BATCH_PATHS: usize = 256;
const MAX_BATCH_BYTES: usize = 64 * 1024;

/// The files matching `globs` that pacman does not own: the
/// deploy-seeded leftovers that block -Syu. One batched ownership probe
/// covers every unique candidate: spawning `pacman -Qo` once per matched
/// file dominated `redku doctor` (about a hundred sequential database
/// queries). Pure over its injected probes, so the selection is
/// unit-testable without a real filesystem or pacman database.
pub(crate) fn stray_redku_files_batched(
    globs: &[String],
    glob: &dyn Fn(&str) -> Vec<String>,
    owned: &dyn Fn(&[String]) -> Vec<bool>,
) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pattern in globs {
        for matched in glob(pattern) {
            if seen.insert(matched.clone()) {
                candidates.push(matched);
            }
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let flags = owned(&candidates);
    candidates
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !flags.get(*index).copied().unwrap_or(false))
        .map(|(_, path)| path)
        .collect()
}

/// Answers whether pacman owns each path, in order, with one `pacman -Qo`
/// per bounded chunk. Unresolved paths are unowned, matching the single
/// path exit-code check it replaces.
pub(crate) fn pacman_owns_files(paths: &[String]) -> Vec<bool> {
    pacman_owns_files_with(Path::new("pacman"), paths)
}

/// A `pacman -Qo` query with its message locale pinned to C. The parser
/// reads pacman's English "is owned by" lines, which gettext translates on
/// non-English systems; without the pin a localized box would classify
/// every owned file as unowned and the fix path would delete packaged
/// files. `LANGUAGE` is honoured ahead of `LANG` by gettext, so pin all
/// three; `LC_ALL` wins where it applies.
fn pacman_qo_command(program: &Path, chunk: &[String]) -> Command {
    let mut command = Command::new(program);
    command
        .args(["-Qo", "--"])
        .args(chunk)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("LANGUAGE", "C")
        .stdin(Stdio::null());
    command
}

/// `pacman_owns_files` with an injectable pacman path, so tests can prove
/// the child runs under the C locale end to end.
pub(crate) fn pacman_owns_files_with(program: &Path, paths: &[String]) -> Vec<bool> {
    let mut out = vec![false; paths.len()];
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < paths.len() && end - start < MAX_BATCH_PATHS {
            let next = paths[end].len() + 1;
            if end > start && bytes + next > MAX_BATCH_BYTES {
                break;
            }
            bytes += next;
            end += 1;
        }
        let chunk = &paths[start..end];
        if let Ok(output) = pacman_qo_command(program, chunk).output() {
            let owned = parse_pacman_qo_owned(&output.stdout);
            for (offset, path) in chunk.iter().enumerate() {
                if owned.contains(path) {
                    out[start + offset] = true;
                }
            }
        }
        start = end;
    }
    out
}

/// Paths pacman reported as owned. Each `-Qo` answer line is
/// `<path> is owned by <pkg> <version>` (English, because the child pins
/// the C message locale); unowned errors go to stderr.
pub(crate) fn parse_pacman_qo_owned(stdout: &[u8]) -> HashSet<String> {
    let mut owned = HashSet::new();
    for (path, _) in parse_pacman_qo_owner_pairs(stdout) {
        owned.insert(path.to_string());
    }
    owned
}

fn parse_pacman_qo_owner_pairs(stdout: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        if let Some((path, rest)) = line.rsplit_once(" is owned by ") {
            if let Some(pkg) = rest.split_whitespace().next() {
                if !pkg.is_empty() {
                    pairs.push((path.to_string(), pkg.to_string()));
                }
            }
        }
    }
    pairs
}

/// The package owning `path`, through the same C-locale-pinned `pacman -Qo`
/// command as the batched ownership probe. This is the live fallback when
/// the in-process local database snapshot is missing or corrupt.
pub(crate) fn pacman_owner(path: &str) -> String {
    pacman_owner_with(Path::new("pacman"), path)
}

/// `pacman_owner` with an injectable pacman path for locale/parsing tests.
pub(crate) fn pacman_owner_with(program: &Path, path: &str) -> String {
    let chunk = [path.to_string()];
    let Ok(output) = pacman_qo_command(program, &chunk).output() else {
        return String::new();
    };
    let mut owners: Vec<String> = Vec::new();
    for (_, pkg) in parse_pacman_qo_owner_pairs(&output.stdout) {
        if !owners.contains(&pkg) {
            owners.push(pkg);
        }
    }
    owners.join("\n")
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
    let stray = stray_redku_files_batched(&globs, &|pattern| glob_paths(pattern), &|paths| {
        (hooks.pkg_owns_files)(paths)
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
        let owned = |paths: &[String]| -> Vec<bool> {
            paths
                .iter()
                .map(|path| {
                    path == "/usr/bin/redku-gpu"
                        || path == "/usr/share/plymouth/themes/redku/logo.png"
                        || path == "/usr/lib/environment.d/99-redku-session.conf"
                })
                .collect()
        };
        let globs: Vec<String> = crate::updater::update::REDKU_OVERWRITE_GLOB
            .split(',')
            .map(|s| s.to_string())
            .collect();
        let got = stray_redku_files_batched(&globs, &glob, &owned);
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
    fn stray_redku_files_batched_queries_once() {
        let calls = std::cell::Cell::new(0);
        let glob = |pattern: &str| -> Vec<String> {
            match pattern {
                "a" => vec!["/x".to_string(), "/y".to_string()],
                "b" => vec!["/y".to_string(), "/z".to_string()],
                _ => Vec::new(),
            }
        };
        let got = stray_redku_files_batched(&["a".to_string(), "b".to_string()], &glob, &|paths| {
            calls.set(calls.get() + 1);
            assert_eq!(paths, ["/x", "/y", "/z"]);
            vec![true, false, false]
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(got, vec!["/y".to_string(), "/z".to_string()]);
    }

    #[test]
    fn pacman_owns_files_without_paths_returns_empty() {
        assert!(pacman_owns_files(&[]).is_empty());
    }

    #[test]
    fn pacman_qo_output_maps_each_owned_path() {
        let owned = parse_pacman_qo_owned(
            b"/usr/bin/a is owned by redku-desktop 0.1.0-1\n\
              /usr/share/my app/x is owned by somepkg 1.2-3\n\
              scriptlet output\n",
        );
        assert!(owned.contains("/usr/bin/a"));
        assert!(owned.contains("/usr/share/my app/x"));
        assert!(!owned.contains("scriptlet output"));
        assert_eq!(owned.len(), 2);
    }

    #[test]
    fn pacman_qo_command_pins_the_c_message_locale() {
        let chunk = vec!["/usr/bin/a".to_string()];
        let command = pacman_qo_command(Path::new("pacman"), &chunk);
        for key in ["LC_ALL", "LANG", "LANGUAGE"] {
            let value = command
                .get_envs()
                .find(|(name, _)| *name == std::ffi::OsStr::new(key))
                .and_then(|(_, value)| value);
            assert_eq!(value, Some(std::ffi::OsStr::new("C")), "{key}");
        }
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                std::ffi::OsStr::new("-Qo"),
                std::ffi::OsStr::new("--"),
                std::ffi::OsStr::new("/usr/bin/a"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn pacman_child_runs_in_c_locale_end_to_end() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::sys::testenv::temp_dir("pacman-locale");
        let script = dir.join("pacman");
        // Emulate gettext: pacman translates its "is owned by" line unless
        // the child runs in the C locale.
        std::fs::write(
            &script,
            "#!/bin/sh\nshift 2\nfor path in \"$@\"; do\n  if [ \"${LC_ALL:-}\" = C ]; then\n    printf '%s is owned by redku-desktop 0.1.0-1\\n' \"$path\"\n  else\n    printf '%s ist in redku-desktop 0.1.0-1 enthalten\\n' \"$path\"\n  fi\ndone\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let paths = vec!["/usr/bin/a".to_string(), "/usr/share/my app/x".to_string()];
        assert_eq!(pacman_owns_files_with(&script, &paths), vec![true, true]);
        assert_eq!(pacman_owner_with(&script, "/usr/bin/a"), "redku-desktop");
        // The English-line parser rejects translated output, which is why
        // the locale pin is load-bearing.
        let german = "/usr/bin/a ist in redku-desktop 0.1.0-1 enthalten\n";
        assert!(parse_pacman_qo_owned(german.as_bytes()).is_empty());
        assert_eq!(pacman_owner_with(&script, "/usr/bin/a"), "redku-desktop");
        assert!(parse_pacman_qo_owner_pairs(german.as_bytes()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn mixed_batch_keeps_owned_paths_and_exits_nonzero_like_pacman() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::sys::testenv::temp_dir("pacman-mixed-batch");
        let script = dir.join("pacman");
        // Mixed owned/unowned/nonexistent input: pacman prints the owned
        // lines to stdout, the errors to stderr, and exits 1. The stdout
        // parser must still mark only the owned paths true.
        std::fs::write(
            &script,
            "#!/bin/sh\nshift 2\nrc=0\nfor path in \"$@\"; do\n  case \"$path\" in\n    */owned-a) printf '%s is owned by redku-desktop 0.1.0-1\\n' \"$path\" ;;\n    */owned-b) printf '%s is owned by somepkg 2.0-1\\n' \"$path\" ;;\n    *) echo \"error: No package owns $path\" >&2; rc=1 ;;\n  esac\ndone\nexit $rc\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let paths = vec![
            "/usr/bin/owned-a".to_string(),
            "/nonexistent/redku-missing".to_string(),
            "/usr/bin/owned-b".to_string(),
            "/etc/unowned.conf".to_string(),
        ];
        assert_eq!(
            pacman_owns_files_with(&script, &paths),
            vec![true, false, true, false]
        );
        assert_eq!(
            pacman_owner_with(&script, "/usr/bin/owned-a"),
            "redku-desktop"
        );
        assert_eq!(pacman_owner_with(&script, "/nonexistent/redku-missing"), "");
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
