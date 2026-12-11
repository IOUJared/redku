//! Package install dates, mirroring `ryoku/cli/internal/host/installedat.go`.

use std::sync::OnceLock;

use regex::Regex;

use crate::app::App;
use crate::detect::PackageManager;
use crate::dnf;
use crate::exit::{EXIT_FALSE, EXIT_NOT_PROVIDED, EXIT_OK};
use crate::package::xbps_table;
use crate::table::translate_package;

fn installed_date_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    // pacman.log stamps read 2026-02-04T05:06:07+0000, so the date may run
    // straight into a letter; only digits on either side mean it is not a date.
    PATTERN.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9])([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[^0-9]|$)").unwrap()
    })
}

pub fn package_installed_at(app: &mut App, manager: PackageManager, arch_name: &str) -> i32 {
    let name = match translated_package_name(app, manager, arch_name) {
        Some(n) => n,
        None => return EXIT_NOT_PROVIDED,
    };
    let mut value = String::new();
    match manager {
        PackageManager::Pacman => {
            let body = match std::fs::read_to_string(app.pacman_log()) {
                Ok(b) => b,
                Err(_) => return EXIT_FALSE,
            };
            let needle = format!("[ALPM] installed {name} (");
            for line in body.lines() {
                if line.contains(&needle) {
                    value = calendar_date(line);
                    break;
                }
            }
        }
        PackageManager::DNF => {
            let result = app.query("rpm", &["-q", "--qf", "%{INSTALLTIME}", &name]);
            if result.code != 0 {
                return EXIT_FALSE;
            }
            if let Ok(seconds) = result.output.trim().parse::<i64>() {
                value = local_date(seconds);
            }
        }
        PackageManager::XBPS => {
            let result = app.query("xbps-query", &["-p", "install-date", &name]);
            if result.code != 0 {
                return EXIT_FALSE;
            }
            value = calendar_date(&result.output);
        }
    }
    if value.is_empty() {
        return EXIT_FALSE;
    }
    app.write_stdout_line(&value);
    EXIT_OK
}

fn translated_package_name(
    app: &mut App,
    manager: PackageManager,
    arch_name: &str,
) -> Option<String> {
    if manager == PackageManager::Pacman {
        if arch_name.is_empty() {
            return None;
        }
        return Some(arch_name.to_string());
    }
    let table = match manager {
        PackageManager::DNF => dnf::fedora_table(app).ok()?,
        _ => xbps_table(app).ok()?,
    };
    let mapping = translate_package(&table, arch_name);
    if mapping.special == "-" || mapping.names.is_empty() {
        return None;
    }
    mapping.names.first().cloned()
}

fn calendar_date(value: &str) -> String {
    match installed_date_pattern().captures(value) {
        Some(caps) => format!(
            "{}{}{}",
            caps.get(1).unwrap().as_str(),
            caps.get(2).unwrap().as_str(),
            caps.get(3).unwrap().as_str()
        ),
        None => String::new(),
    }
}

/// Formats epoch seconds as YYYYMMDD in local time, mirroring Go's
/// `time.Unix(seconds, 0).Format("20060102")`.
fn local_date(seconds: i64) -> String {
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    let t = seconds as libc::time_t;
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    format!(
        "{:04}{:02}{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::package_verb;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    fn verb(app: &mut App, args: &[&str]) -> i32 {
        let mut full: Vec<String> = vec!["pkg".to_string()];
        full.extend(args.iter().map(|s| s.to_string()));
        package_verb(app, &full)
    }

    fn expected_local_date(seconds: i64) -> String {
        let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
        let t = seconds as libc::time_t;
        unsafe {
            libc::localtime_r(&t, &mut tm);
        }
        format!(
            "{:04}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        )
    }

    #[test]
    fn package_installed_at_pacman() {
        let dir = temp_dir("installedat-pacman");
        let log = dir.join("pacman.log");
        std::fs::write(
            &log,
            "[2026-02-03T04:05:06+0000] [ALPM] installed base (1-1)\n[2026-02-04T05:06:07+0000] [ALPM] installed redku-desktop (2-1)\n",
        )
        .unwrap();
        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_pacman_log(log.to_string_lossy().into_owned());
        assert_eq!(verb(&mut app, &["installed-at", "redku-desktop"]), EXIT_OK);
        assert_eq!(stdout.text(), "20260204\n");
    }

    #[test]
    fn package_installed_at_translated_hosts() {
        // Fedora: epoch seconds from rpm INSTALLTIME, formatted local.
        let dir = temp_dir("installedat-fedora");
        let table = dir.join("packages.tsv");
        std::fs::write(
            &table,
            "arch\tfedora\tlanes\tnotes\nredku-desktop\tredku-desktop-fedora\tdesktop\t\n",
        )
        .unwrap();
        let runner = FakeRunner::new();
        runner.result(crate::runner::Result {
            output: "1767268800".to_string(),
            ..Default::default()
        });
        let runner_clone = runner.clone();
        let (mut app, stdout, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", table.to_str().unwrap()),
            ],
        );
        assert_eq!(verb(&mut app, &["installed-at", "redku-desktop"]), EXIT_OK);
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "rpm -q --qf %{INSTALLTIME} redku-desktop-fedora"
        );
        assert_eq!(
            stdout.text(),
            format!("{}\n", expected_local_date(1767268800))
        );

        // Void: install-date string through calendarDate.
        let dir = temp_dir("installedat-void");
        let table = dir.join("packages.tsv");
        std::fs::write(
            &table,
            "arch\tvoid\tlanes\tnotes\nredku-desktop\tredku-desktop-void\tdesktop\t\n",
        )
        .unwrap();
        let runner = FakeRunner::new();
        runner.result(crate::runner::Result {
            output: "2026-03-04 12:34 UTC".to_string(),
            ..Default::default()
        });
        let runner_clone = runner.clone();
        let (mut app, stdout, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", table.to_str().unwrap()),
            ],
        );
        assert_eq!(verb(&mut app, &["installed-at", "redku-desktop"]), EXIT_OK);
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "xbps-query -p install-date redku-desktop-void"
        );
        assert_eq!(stdout.text(), "20260304\n");
    }
}
