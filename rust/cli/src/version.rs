//! `redku version`: the running Redku version, in three forms. Mirrors
//! `ryoku/cli/internal/updater/version.go` (`Version`, `ReleaseName`,
//! `versionParts`, `packagedVersionParts`) and `art.go` (`releaseArt`).
//!
//! Deliberately fast: it runs on every shell launch, so it never touches the
//! network or `pacman -Sl`. A checkout reads git; a packaged box parses the
//! local pacman version. Any unknown piece degrades gracefully rather than
//! erroring.

use crate::sys;

/// Prints the version and returns the process exit code. `--branch` prints
/// "Local · <sha>" (or "Local"); `--pretty` prepends the line's name and,
/// on a real terminal only, the line's art. The plain form is the bare
/// `v<base>` fastfetch's OS line reads, with a packaged box naming its
/// release instead.
pub fn run(args: &[String]) -> i32 {
    let mut branch = false;
    let mut pretty = false;
    for arg in args {
        match arg.as_str() {
            "--branch" => branch = true,
            "--pretty" => pretty = true,
            _ => {}
        }
    }

    let (base, sha) = version_parts();

    // --pretty: the line's name in front ("Onogoro v0.56.0-beta.19"); on a
    // terminal the line's art above it. fastfetch and scripts read a pipe,
    // so they get the one line.
    if pretty {
        let name = release_name();
        if !name.is_empty() {
            if sys::stdout_is_tty() {
                print!("{}", sys::brand(&release_art(&name)));
                println!();
            }
            print!("{name} ");
        }
    }

    if branch {
        // i18n.T("Local") is the identity here (English only).
        if !sha.is_empty() {
            println!("Local · {sha}");
        } else {
            println!("Local");
        }
        return 0;
    }

    if base.is_empty() {
        println!("dev");
        return 0;
    }

    // A packaged box names the release it runs (/etc/redku-release, written
    // by the redku-desktop package at publish); the bare core version is the
    // fallback for a box installed before releases were named.
    let release = sys::read_release();
    if !release.release.is_empty() && sys::resolve_repo().is_none() {
        println!("{}", release.release);
        return 0;
    }
    println!("v{base}");
    0
}

/// The name of the line this box runs: `/etc/redku-release` on a packaged
/// box, the checkout's `CODENAME` on a dev box, "" when neither says.
fn release_name() -> String {
    match sys::resolve_repo() {
        None => sys::read_release().name,
        Some(repo) => std::fs::read_to_string(format!("{repo}/CODENAME"))
            .map(|content| content.trim().to_string())
            .unwrap_or_default(),
    }
}

/// Returns (base semver, short sha) for the running Redku. On a checkout:
/// the `VERSION` file + git HEAD. On a packaged install: parsed from the
/// pacman version. Any field comes back "" when undeterminable.
fn version_parts() -> (String, String) {
    if let Some(repo) = sys::resolve_repo() {
        let base = std::fs::read_to_string(format!("{repo}/VERSION"))
            .map(|content| content.trim().to_string())
            .unwrap_or_default();
        let sha = sys::run_out("git", &["-C", &repo, "rev-parse", "--short=7", "HEAD"])
            .map(|out| out.trim().to_string())
            .unwrap_or_default();
        return (base, sha);
    }
    packaged_version_parts(&sys::installed_version())
}

/// Splits the pacman version the repo build embeds,
/// "[<epoch>:]<core>.r<count>.g<sha>-<rel>", into the core and the sha; the
/// epoch, the `r<count>` token and the pkgrel are dropped.
fn packaged_version_parts(installed: &str) -> (String, String) {
    let ver = installed.split('-').next().unwrap_or("");
    let ver = match ver.split_once(':') {
        Some((_, rest)) => rest,
        None => ver,
    };
    let mut core: Vec<&str> = Vec::new();
    let mut sha = String::new();
    let mut seen = false;
    for tok in ver.split('.') {
        if tok.len() >= 2 && tok.starts_with('r') && is_digits(&tok[1..]) {
            seen = true;
        } else if tok.len() >= 8 && tok.starts_with('g') && is_hex(&tok[1..]) {
            sha = tok[1..].to_string();
            seen = true;
        } else if !seen {
            core.push(tok);
        }
    }
    (core.join("."), sha)
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The line's ASCII art, baked in at compile time like Go's `embed`. "" for
/// a name with no art.
fn release_art(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "amaterasu" => include_str!("art/amaterasu.txt").to_string(),
        "onogoro" => include_str!("art/onogoro.txt").to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors ryoku/cli/internal/updater/version_test.go: `redku version`
    // falls back to this core on a box without /etc/redku-release; the
    // monorepo packages carry epoch 1 from 1.0.9 on, and "v1:1.0.9" is wrong.
    #[test]
    fn packaged_version_parts_drops_the_epoch() {
        let cases = [
            ("1:1.0.9.r6200.gbbbbbbb-1", "1.0.9", "bbbbbbb"),
            ("1.11.4.r6100.gaaaaaaa-1", "1.11.4", "aaaaaaa"),
            ("1:1.1.0.r6300.gccccccc-5", "1.1.0", "ccccccc"),
        ];
        for (installed, base, sha) in cases {
            let got = packaged_version_parts(installed);
            assert_eq!(
                got,
                (base.to_string(), sha.to_string()),
                "input {installed:?}"
            );
        }
    }

    #[test]
    fn packaged_version_parts_handles_no_sha_or_empty() {
        assert_eq!(packaged_version_parts(""), (String::new(), String::new()));
        // No git token, no epoch: the whole core survives.
        assert_eq!(
            packaged_version_parts("1.2.3-1"),
            ("1.2.3".to_string(), String::new())
        );
    }

    #[test]
    fn release_art_resolves_known_and_unknown_names() {
        assert_eq!(release_art("Amaterasu"), include_str!("art/amaterasu.txt"));
        assert_eq!(release_art("onogoro"), include_str!("art/onogoro.txt"));
        assert_eq!(release_art("never-a-line"), "");
    }
}
