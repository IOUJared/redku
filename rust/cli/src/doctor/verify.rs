//! `redku verify`, mirroring `Verify` in
//! `doctor/reconcile_manifest.go`: does the installed
//! redku-desktop package still match the files its package
//! manager wrote?

use serde::Serialize;

#[derive(Debug, Default, Clone, Serialize, PartialEq, Eq)]
struct PackageIntegrity {
    package: String,
    version: String,
    checked: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    missing: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    altered: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
}

impl PackageIntegrity {
    fn clean(&self) -> bool {
        self.checked && self.missing.is_empty() && self.altered.is_empty()
    }
}

/// Runs a command capturing stdout even on nonzero exit (pacman
/// -Qkk exits 1 exactly when it found mismatches). Returns
/// (output, ok).
fn run_out_capture(name: &str, args: &[&str]) -> (String, bool) {
    match std::process::Command::new(name)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) => (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            out.status.success(),
        ),
        Err(_) => (String::new(), false),
    }
}

type RunOutFn = dyn Fn(&str, &[&str]) -> (String, bool);

fn verify_package(
    hooks: &super::Hooks,
    name: &str,
    run_out: &RunOutFn,
) -> Result<PackageIntegrity, String> {
    let manager = (hooks.package_manager)()?;
    let mut report = PackageIntegrity {
        package: name.to_string(),
        ..Default::default()
    };
    if let Some(version) = (hooks.report_package_version)(name) {
        report.version = version;
    }
    match manager.as_str() {
        "pacman" => {
            let (out, ok) = run_out("pacman", &["-Qkk", name]);
            let (missing, altered, detail) = parse_pacman_verify(&out);
            report.checked = ok || !(missing.is_empty() && altered.is_empty());
            report.missing = missing;
            report.altered = altered;
            report.detail = detail;
        }
        "dnf" => {
            let (out, ok) = run_out("rpm", &["-V", name]);
            let (missing, altered, detail) = parse_rpm_verify(&out);
            report.checked = ok || !(missing.is_empty() && altered.is_empty());
            report.missing = missing;
            report.altered = altered;
            report.detail = detail;
        }
        "xbps" => {
            let (out, ok) = run_out("xbps-pkgdb", &["-m", "files", name]);
            let (missing, altered, detail) = parse_xbps_verify(&out);
            report.checked = ok || !(missing.is_empty() && altered.is_empty());
            report.missing = missing;
            report.altered = altered;
            report.detail = detail;
        }
        _ => {
            report.detail =
                redku_i18n::t("this package manager cannot verify installed files").to_string();
        }
    }
    if !report.checked && report.detail.is_empty() {
        report.detail = redku_i18n::t("the file check could not run").to_string();
    }
    Ok(report)
}

/// Reads `pacman -Qkk` output. A mismatch row is
/// "<name>: <path> (<what>)"; the summary row names the totals.
fn parse_pacman_verify(out: &str) -> (Vec<String>, Vec<String>, String) {
    let (mut missing, mut altered, mut detail) = (Vec::new(), Vec::new(), String::new());
    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Some((path, reason)) = line.split_once(" (") else {
            if line.contains("total files") {
                detail = line.to_string();
            }
            continue;
        };
        let mut path = path.trim();
        if let Some(idx) = path.find(": ") {
            path = &path[idx + 2..];
        }
        let reason = reason.trim().trim_end_matches(')');
        if reason.contains("No such file") {
            missing.push(path.to_string());
        } else {
            altered.push(redku_i18n::tf("%s (%s)", &[&path, &reason]));
        }
    }
    (missing, altered, detail)
}

/// Reads `rpm -V` output: one row per disagreement, with a
/// leading attribute string and "missing" for a vanished file.
fn parse_rpm_verify(out: &str) -> (Vec<String>, Vec<String>, String) {
    let (mut missing, mut altered) = (Vec::new(), Vec::new());
    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("missing") {
            missing.push(rest.trim().to_string());
            continue;
        }
        altered.push(line.to_string());
    }
    (missing, altered, String::new())
}

/// Reads `xbps-pkgdb -m files` output: "<pkg>: <path>: <what>".
fn parse_xbps_verify(out: &str) -> (Vec<String>, Vec<String>, String) {
    let (mut missing, mut altered, mut detail) = (Vec::new(), Vec::new(), String::new());
    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.splitn(3, ": ").collect();
        if fields.len() < 3 {
            detail = line.to_string();
            continue;
        }
        let path = fields[1].trim();
        let what = fields[2].trim();
        let lower = what.to_lowercase();
        if lower.contains("missing") || lower.contains("not found") {
            missing.push(path.to_string());
            continue;
        }
        altered.push(redku_i18n::tf("%s (%s)", &[&path, &what]));
    }
    (missing, altered, detail)
}

/// `redku verify`: check the installed redku-desktop package's
/// files against the package database. Changes nothing.
/// --json emits the same report for scripts and the Hub.
pub(crate) fn run(args: &[String], hooks: &super::Hooks) -> Result<(), String> {
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                println!(
                    "{}",
                    redku_i18n::t(
                        "Usage: redku verify [--json]\n\n  Check the installed redku-desktop package's files against the package database."
                    )
                );
                return Ok(());
            }
            other => {
                return Err(redku_i18n::tf(
                    "unknown argument: %s (try --help)",
                    &[&other],
                ))
            }
        }
    }
    let report = verify_package(hooks, "redku-desktop", &run_out_capture)?;
    if as_json {
        let body = serde_json::to_string_pretty(&report).map_err(|err| err.to_string())?;
        println!("{body}");
        return Ok(());
    }
    if report.version.is_empty() && !report.checked {
        println!(
            "  {}",
            crate::sys::dim(redku_i18n::t(
                "redku-desktop is not installed here (the desktop runs from a checkout)"
            ))
        );
        return Ok(());
    }
    let version = if report.version.is_empty() {
        redku_i18n::t("unknown version").to_string()
    } else {
        report.version.clone()
    };
    println!(
        "  {} {}",
        crate::sys::bold(redku_i18n::t("package")),
        crate::sys::dim(&redku_i18n::tf("%s %s", &[&report.package, &version]))
    );
    if !report.missing.is_empty() {
        println!(
            "  {} {}",
            crate::sys::amber("!"),
            redku_i18n::tf("missing (%d)", &[&report.missing.len()])
        );
        print_names(&report.missing);
    }
    if !report.altered.is_empty() {
        println!(
            "  {} {}",
            crate::sys::amber("!"),
            redku_i18n::tf("altered (%d)", &[&report.altered.len()])
        );
        print_names(&report.altered);
    }
    if !report.checked {
        println!(
            "  {}",
            crate::sys::dim(&redku_i18n::tf(
                "%s: %s",
                &[&redku_i18n::t("not checked").to_string(), &report.detail]
            ))
        );
    } else if report.clean() {
        println!(
            "  {} {}",
            crate::sys::green("✓"),
            redku_i18n::t("every installed file matches the package database")
        );
    } else {
        println!(
            "      {}",
            crate::sys::brand(&format!(
                "↳ {}",
                redku_i18n::t("reinstall redku-desktop to restore its files")
            ))
        );
    }
    Ok(())
}

/// Prints a package list as wrapped, dimmed continuation rows,
/// capped at 12; --json carries the whole set.
fn print_names(pkgs: &[String]) {
    let shown = &pkgs[..pkgs.len().min(12)];
    let mut line = shown.join(", ");
    let extra = pkgs.len() - shown.len();
    if extra > 0 {
        line.push_str(&redku_i18n::tf(", and %d more", &[&extra]));
    }
    println!(
        "{}",
        crate::sys::dim(&crate::sys::wrap(&line, crate::sys::term_width(), "      "))
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn parse_pacman_verify_cases() {
        let out = "redku-desktop: /usr/lib/redku/x.so (No such file or directory)\nredku-desktop: /etc/redku.conf (MD5 sum is incorrect)\nredku-desktop: 123 total files, 1 missing file, 1 altered file\n";
        let (missing, altered, detail) = parse_pacman_verify(out);
        assert_eq!(missing, vec!["/usr/lib/redku/x.so"]);
        assert_eq!(altered, vec!["/etc/redku.conf (MD5 sum is incorrect)"]);
        assert!(detail.contains("total files"), "{detail}");
    }

    #[test]
    fn parse_rpm_verify_cases() {
        let out = "S.5....T.  /usr/lib/x.so\nmissing     /usr/lib/y.so\n";
        let (missing, altered, _) = parse_rpm_verify(out);
        assert_eq!(missing, vec!["/usr/lib/y.so"]);
        assert_eq!(altered.len(), 1);
    }

    #[test]
    fn parse_xbps_verify_cases() {
        let out = "redku-desktop: /usr/lib/x.so: missing\nredku-desktop: /etc/redku.conf: checksum mismatch\nweird line\n";
        let (missing, altered, detail) = parse_xbps_verify(out);
        assert_eq!(missing, vec!["/usr/lib/x.so"]);
        assert_eq!(altered, vec!["/etc/redku.conf (checksum mismatch)"]);
        assert_eq!(detail, "weird line");
    }

    fn hooks(manager: &str) -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            report_package_version: Rc::new(|_| Some("1.2.3".to_string())),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn verify_package_checked_states() {
        let hooks = hooks("pacman");
        // Clean run, exit ok.
        let report = verify_package(&hooks, "redku-desktop", &|_, _| {
            ("redku-desktop: 10 total files\n".to_string(), true)
        })
        .unwrap();
        assert!(report.checked && report.clean());
        assert_eq!(report.version, "1.2.3");

        // Mismatches with nonzero exit still count as checked.
        let report = verify_package(&hooks, "redku-desktop", &|_, _| {
            (
                "redku-desktop: /usr/lib/x.so (No such file or directory)\n".to_string(),
                false,
            )
        })
        .unwrap();
        assert!(report.checked && !report.clean());
        assert_eq!(report.missing.len(), 1);

        // Zero output, nonzero exit: not checked, detail filled.
        let report =
            verify_package(&hooks, "redku-desktop", &|_, _| (String::new(), false)).unwrap();
        assert!(!report.checked);
        assert!(report.detail.contains("could not run"), "{}", report.detail);
    }

    #[test]
    fn verify_package_unknown_manager() {
        let hooks = hooks("apt");
        let report =
            verify_package(&hooks, "redku-desktop", &|_, _| (String::new(), true)).unwrap();
        assert!(!report.checked);
        assert!(report.detail.contains("cannot verify"), "{}", report.detail);
    }
}
