//! DNF package verb, mirroring `ryoku/cli/internal/host/dnf.go`.
//!
//! (`clearDNFRepoCache` from the same Go file belongs to the repo verb's
//! channel swap and is not ported here.)

use crate::app::{command_exit, App};
use crate::exit::{EXIT_FAILURE, EXIT_FALSE, EXIT_NOT_PROVIDED, EXIT_OK, EXIT_USAGE};
use crate::overlay::with_overlay;
use crate::package::{package_table, package_why, report_unavailable_packages};
use crate::table::{translate_package, translate_packages, PackageTable};

const FEDORA_PACKAGE_TABLE: &str = "/usr/share/redku/packages/fedora.tsv";
const DNF_NAME_QUERY_FORMAT: &str = "%{name}\n";

pub fn dnf_command(app: &App) -> String {
    select_dnf_command(|name| app.look_path(name))
}

fn select_dnf_command<F: Fn(&str) -> bool>(look_path: F) -> String {
    if look_path("dnf5") {
        "dnf5".to_string()
    } else {
        "dnf".to_string()
    }
}

fn fedora_table_path(app: &App) -> String {
    let env_path = app.getenv("REDKU_HOST_PKG_TABLE");
    if !env_path.is_empty() {
        return env_path;
    }
    let configured = app.package_table();
    if !configured.is_empty() && configured != "/usr/share/redku/packages/void.tsv" {
        return configured.to_string();
    }
    FEDORA_PACKAGE_TABLE.to_string()
}

pub fn fedora_table(app: &mut App) -> Result<PackageTable, String> {
    let path = fedora_table_path(app);
    let table = package_table(app, &path, "fedora")?;
    with_overlay(app, table, "fedora")
}

pub fn dnf_package_why(app: &mut App, name: &str) -> i32 {
    let table = match fedora_table(app) {
        Ok(t) => t,
        Err(err) => return app.failf("%v", &[&err]),
    };
    package_why(app, &table, name, "Not packaged for Fedora.")
}

pub fn dnf_verb(app: &mut App, args: &[String]) -> i32 {
    if args.is_empty() {
        return EXIT_USAGE;
    }
    let verb = args[0].as_str();
    let rest = &args[1..];
    match verb {
        "count" => {
            if rest.len() > 1 || (rest.len() == 1 && rest[0] != "--foreign") {
                return EXIT_USAGE;
            }
            return dnf_count(app, rest.len() == 1);
        }
        "install-file" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
            let mut argv: Vec<&str> = vec!["install", "-y"];
            argv.extend(rest.iter().map(|s| s.as_str()));
            let command = dnf_command(app);
            let result = app.run(&command, &argv);
            return command_exit(&result);
        }
        "owner" => {
            if rest.len() != 1 {
                return EXIT_USAGE;
            }
            let result = app.query("rpm", &["-qf", "--qf", "%{NAME}\n", &rest[0]]);
            if result.code != 0 {
                return EXIT_FALSE;
            }
            app.write_stdout_line(result.output.trim());
            return EXIT_OK;
        }
        "installed" | "available" | "remove" | "local" | "explicit" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
        }
        "version" => {
            if rest.len() != 1 {
                return EXIT_USAGE;
            }
        }
        "install" => {}
        _ => return EXIT_USAGE,
    }

    let mut upgrade = false;
    let mut rest: Vec<String> = rest.to_vec();
    if verb == "install" {
        while !rest.is_empty() && rest[0].starts_with("--") {
            match rest[0].as_str() {
                "--upgrade" => {
                    upgrade = true;
                    rest = rest[1..].to_vec();
                }
                "--aur" => {
                    rest = rest[1..].to_vec();
                }
                "--overwrite" => {
                    if rest.len() < 2 {
                        return EXIT_USAGE;
                    }
                    rest = rest[2..].to_vec();
                }
                _ => return EXIT_USAGE,
            }
        }
        if rest.is_empty() {
            return EXIT_USAGE;
        }
    }
    if verb == "available" && rest[0] == "--aur" {
        rest = rest[1..].to_vec();
        if rest.is_empty() {
            return EXIT_USAGE;
        }
    }

    let table = match fedora_table(app) {
        Ok(t) => t,
        Err(err) => return app.failf("read Fedora package table: %v", &[&err]),
    };
    if verb == "local" {
        for name in &rest {
            let mapping = translate_package(&table, name);
            app.write_stdout_line(&mapping.names.join(" "));
        }
        return EXIT_OK;
    }
    let (translated, unavailable) = translate_packages(&table, &rest);
    if !unavailable.is_empty() {
        match verb {
            "installed" | "version" => return EXIT_FALSE,
            "available" => return EXIT_NOT_PROVIDED,
            _ => {
                report_unavailable_packages(app, &table, &unavailable);
                return EXIT_NOT_PROVIDED;
            }
        }
    }

    match verb {
        "installed" => {
            for name in &translated {
                if !dnf_package_installed(app, name) {
                    return EXIT_FALSE;
                }
            }
            EXIT_OK
        }
        "available" => {
            for name in &translated {
                if !dnf_package_available(app, name) {
                    return EXIT_FALSE;
                }
            }
            EXIT_OK
        }
        "version" => {
            let result = if rpm_arch_qualified(&translated[0]) {
                app.query(
                    "rpm",
                    &[
                        "-q",
                        "--qf",
                        "%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n",
                        &translated[0],
                    ],
                )
            } else {
                app.query(
                    "rpm",
                    &[
                        "-q",
                        "--whatprovides",
                        "--qf",
                        "%{EPOCHNUM}:%{VERSION}-%{RELEASE}\n",
                        &translated[0],
                    ],
                )
            };
            if result.code != 0 {
                return EXIT_FALSE;
            }
            app.write_stdout_line(result.output.trim());
            EXIT_OK
        }
        "install" => {
            let action = if upgrade { "upgrade" } else { "install" };
            let names: Vec<String> = if upgrade {
                translated.clone()
            } else {
                let pending: Vec<String> = translated
                    .iter()
                    .filter(|name| !dnf_package_installed(app, name))
                    .cloned()
                    .collect();
                if pending.is_empty() {
                    return EXIT_OK;
                }
                pending
            };
            let mut argv: Vec<&str> = vec![action, "-y", "--setopt=install_weak_deps=False"];
            argv.extend(names.iter().map(|s| s.as_str()));
            let command = dnf_command(app);
            let result = app.run(&command, &argv);
            command_exit(&result)
        }
        "remove" => {
            let installed: Vec<String> = translated
                .iter()
                .filter(|name| dnf_package_installed(app, name))
                .cloned()
                .collect();
            if installed.is_empty() {
                return EXIT_OK;
            }
            let mut argv: Vec<&str> = vec![
                "remove",
                "-y",
                "--setopt=clean_requirements_on_remove=False",
            ];
            argv.extend(installed.iter().map(|s| s.as_str()));
            let command = dnf_command(app);
            let result = app.run(&command, &argv);
            command_exit(&result)
        }
        "explicit" => {
            let command = dnf_command(app);
            let mark = if command == "dnf" { "install" } else { "user" };
            let mut argv: Vec<&str> = vec!["mark", mark, "-y"];
            argv.extend(translated.iter().map(|s| s.as_str()));
            let result = app.run(&command, &argv);
            command_exit(&result)
        }
        _ => EXIT_USAGE,
    }
}

/// Reports a name spelled with its architecture, the way Fedora names a
/// 32-bit package (mesa-dri-drivers.i686). That is a package spec, not a
/// capability: --whatprovides never matches it, so it is queried as a name.
fn rpm_arch_qualified(name: &str) -> bool {
    match name.rfind('.') {
        Some(dot) if dot > 0 => {
            matches!(&name[dot + 1..], "i686" | "x86_64" | "aarch64" | "noarch")
        }
        _ => false,
    }
}

pub fn dnf_package_installed(app: &mut App, name: &str) -> bool {
    if rpm_arch_qualified(name) {
        app.probe("rpm", &["-q", "--quiet", name]).code == 0
    } else {
        app.probe("rpm", &["-q", "--whatprovides", "--quiet", name])
            .code
            == 0
    }
}

pub fn dnf_package_available(app: &mut App, name: &str) -> bool {
    let command = dnf_command(app);
    let spec = if rpm_arch_qualified(name) {
        name.to_string()
    } else {
        format!("--whatprovides={name}")
    };
    let args: Vec<&str> = if command == "dnf5" {
        vec![
            "repoquery",
            "-y",
            "--available",
            &spec,
            "--qf",
            DNF_NAME_QUERY_FORMAT,
        ]
    } else {
        vec!["repoquery", "-y", &spec, "--qf", DNF_NAME_QUERY_FORMAT]
    };
    let result = app.query(&command, &args);
    result.code == 0 && !result.output.trim().is_empty()
}

fn dnf_count(app: &mut App, foreign: bool) -> i32 {
    if !foreign {
        let result = app.query("rpm", &["-qa", "--qf", "%{NAME}\n"]);
        if result.code != 0 {
            return EXIT_FAILURE;
        }
        app.write_stdout_line(&crate::package::count_lines(&result.output).to_string());
        return EXIT_OK;
    }
    let command = dnf_command(app);
    let args = ["repoquery", "-y", "--extras", "--qf", DNF_NAME_QUERY_FORMAT];
    let result = app.query(&command, &args);
    if result.code == 0 {
        app.write_stdout_line(&nonempty_lines(&result.output).len().to_string());
        return EXIT_OK;
    }
    if command != "dnf" {
        return EXIT_FAILURE;
    }
    let result = app.query(&command, &["list", "-y", "--extras"]);
    if result.code != 0 {
        return EXIT_FAILURE;
    }
    app.write_stdout_line(&count_dnf_list_rows(&result.output).to_string());
    EXIT_OK
}

fn count_dnf_list_rows(output: &str) -> usize {
    let mut count = 0;
    for line in output.split('\n') {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() >= 3 && fields[0].contains('.') && !line.starts_with(' ') {
            count += 1;
        }
    }
    count
}

pub fn dnf_orphans(app: &mut App) -> Result<Vec<String>, String> {
    let command = dnf_command(app);
    let args = vec![
        "repoquery".to_string(),
        "-y".to_string(),
        "--unneeded".to_string(),
        "--qf".to_string(),
        DNF_NAME_QUERY_FORMAT.to_string(),
    ];
    let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let result = app.query(&command, &arg_refs);
    if result.code == 0 {
        return Ok(nonempty_lines(&result.output));
    }
    if command != "dnf" {
        return Err(command_error(&command, &args, &result));
    }
    let fallback: Vec<String> = vec![
        "autoremove".to_string(),
        "-y".to_string(),
        "--assumeno".to_string(),
    ];
    let fb_refs: Vec<&str> = fallback.iter().map(|s| s.as_str()).collect();
    let result = app.query(&command, &fb_refs);
    if result.code != 0 && result.output.trim().is_empty() {
        return Err(command_error(&command, &fallback, &result));
    }
    Ok(parse_dnf_autoremove(&result.output))
}

/// Mirrors Go's `commandError` (repo.go).
pub(crate) fn command_error(name: &str, args: &[String], result: &crate::runner::Result) -> String {
    let detail = result.output.trim();
    let detail = if detail.is_empty() {
        format!("exit {}", result.code)
    } else {
        detail.to_string()
    };
    let joined = std::iter::once(name)
        .chain(args.iter().map(|s| s.as_str()))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{joined}: {detail}")
}

pub fn nonempty_lines(output: &str) -> Vec<String> {
    output
        .split('\n')
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

fn parse_dnf_autoremove(output: &str) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut packages: Vec<String> = Vec::new();
    let mut in_packages = false;
    for raw in output.split('\n') {
        let line = raw.trim();
        match line {
            "Removing:" | "Removing unused dependencies:" => {
                in_packages = true;
                continue;
            }
            "Transaction Summary" => {
                in_packages = false;
            }
            _ => {}
        }
        if !in_packages || line.is_empty() || line.starts_with('=') || line.starts_with("Package ")
        {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 || seen.iter().any(|s| s == fields[0]) {
            continue;
        }
        seen.push(fields[0].to_string());
        packages.push(fields[0].to_string());
    }
    packages.sort();
    packages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{EXIT_FALSE, EXIT_NOT_PROVIDED, EXIT_OK};
    use crate::package::{orphans, package_verb};
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    fn fedora_fixture() -> String {
        let dir = temp_dir("fedora-fixture");
        let path = dir.join("fedora.tsv");
        std::fs::write(
            &path,
            "arch\tfedora\tlanes\tnotes\nfd\tfd-find\tdesktop\t\ngithub-cli\tgh\tdesktop\t\npower-profiles-daemon\tppd-service\tdesktop\tProvided by power-profiles-daemon or tuned-ppd.\nmatugen\tredku-extras\tdesktop\tBundled by the Redku extras RPM.\nmissing\t-\tdesktop\tNot in Fedora.\n",
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    fn verb(app: &mut App, args: &[&str]) -> i32 {
        let mut full: Vec<String> = vec!["pkg".to_string()];
        full.extend(args.iter().map(|s| s.to_string()));
        package_verb(app, &full)
    }

    #[test]
    fn select_dnf_command_prefers_dnf5() {
        assert_eq!(select_dnf_command(|name| name == "dnf5"), "dnf5");
        assert_eq!(select_dnf_command(|_| false), "dnf");
    }

    #[test]
    fn arch_qualified_names() {
        assert!(rpm_arch_qualified("mesa-dri-drivers.i686"));
        assert!(rpm_arch_qualified("foo.x86_64"));
        assert!(!rpm_arch_qualified("foo"));
        assert!(!rpm_arch_qualified("foo.bar"));
        assert!(!rpm_arch_qualified(".i686"));
    }

    #[test]
    fn autoremove_output_parses_packages() {
        let output = "Transaction Summary\nRemoving:\n  oldpkg  1.0  repo  size\n  other  2.0  repo  size\nTransaction Summary\n";
        assert_eq!(parse_dnf_autoremove(output), vec!["oldpkg", "other"]);
    }

    struct DnfCommandsCase {
        paths: Vec<(&'static str, bool)>,
        command: &'static str,
        available_argv: &'static str,
        explicit_argv: &'static str,
        remove_argv: &'static str,
        advice: &'static str,
    }

    #[test]
    fn dnf_package_commands_for_dnf5_and_dnf4() {
        let table = fedora_fixture();
        let cases = [
            DnfCommandsCase {
                paths: vec![("dnf5", true), ("rpm", true)],
                command: "dnf5",
                available_argv:
                    "dnf5 repoquery -y --available --whatprovides=fd-find --qf %{name}\n",
                explicit_argv: "dnf5 mark user -y fd-find",
                remove_argv: "dnf5 remove -y --setopt=clean_requirements_on_remove=False fd-find",
                advice: "sudo dnf5 install fd-find gh",
            },
            DnfCommandsCase {
                paths: vec![("dnf", true), ("rpm", true)],
                command: "dnf",
                available_argv: "dnf repoquery -y --whatprovides=fd-find --qf %{name}\n",
                explicit_argv: "dnf mark install -y fd-find",
                remove_argv: "dnf remove -y --setopt=clean_requirements_on_remove=False fd-find",
                advice: "sudo dnf install fd-find gh",
            },
        ];
        for tc in cases {
            let (paths, command, available_argv, explicit_argv, remove_argv, advice) = (
                tc.paths,
                tc.command,
                tc.available_argv,
                tc.explicit_argv,
                tc.remove_argv,
                tc.advice,
            );
            let installed = Rc::new(RefCell::new(HashMap::<String, bool>::new()));
            let runner = FakeRunner::new();
            for (name, present) in &paths {
                runner.path(name, *present);
            }
            {
                let installed = installed.clone();
                let command = command.to_string();
                runner.set_answer(move |cmd: &crate::runner::Command| {
                    let line = argv(cmd);
                    if line.starts_with(&format!("{command} repoquery")) {
                        return crate::runner::Result {
                            output: "fd-find\n".to_string(),
                            ..Default::default()
                        };
                    }
                    if line.starts_with(&format!("{command} install ")) {
                        installed.borrow_mut().insert("fd-find".to_string(), true);
                        installed.borrow_mut().insert("gh".to_string(), true);
                        return crate::runner::Result::default();
                    }
                    if cmd.name == "rpm" {
                        let last = line.split_whitespace().last().unwrap_or("");
                        return if installed.borrow().contains_key(last) {
                            crate::runner::Result::default()
                        } else {
                            crate::runner::Result {
                                code: 1,
                                ..Default::default()
                            }
                        };
                    }
                    crate::runner::Result::default()
                });
            }
            let runner_clone = runner.clone();
            let (mut app, _, stderr) = test_app(
                runner,
                &[
                    ("REDKU_HOST_PKGMGR", "dnf"),
                    ("REDKU_HOST_PKG_TABLE", &table),
                ],
            );
            assert_eq!(
                crate::advice::install_advice(&mut app, &["fd".into(), "github-cli".into()]),
                advice,
                "{command}"
            );
            assert_eq!(
                verb(&mut app, &["install", "fd", "github-cli"]),
                EXIT_OK,
                "{command}"
            );
            let commands = runner_clone.commands();
            assert_eq!(
                argv(commands.last().unwrap()),
                format!("{command} install -y --setopt=install_weak_deps=False fd-find gh"),
                "{command}"
            );

            runner_clone.clear_commands();
            assert_eq!(verb(&mut app, &["available", "fd"]), EXIT_OK, "{command}");
            assert_eq!(
                argv(&runner_clone.commands()[0]),
                available_argv,
                "{command}"
            );

            runner_clone.clear_commands();
            assert_eq!(
                verb(&mut app, &["available", "--aur", "fd"]),
                EXIT_OK,
                "{command}"
            );
            assert_eq!(
                argv(&runner_clone.commands()[0]),
                available_argv,
                "{command}"
            );

            installed.borrow_mut().remove("gh");
            runner_clone.clear_commands();
            assert_eq!(
                verb(&mut app, &["install", "--aur", "github-cli"]),
                EXIT_OK,
                "{command}"
            );
            let commands = runner_clone.commands();
            assert_eq!(
                argv(commands.last().unwrap()),
                format!("{command} install -y --setopt=install_weak_deps=False gh"),
                "{command}"
            );

            runner_clone.clear_commands();
            assert_eq!(verb(&mut app, &["explicit", "fd"]), EXIT_OK, "{command}");
            assert_eq!(
                argv(&runner_clone.commands()[0]),
                explicit_argv,
                "{command}"
            );

            runner_clone.clear_commands();
            assert_eq!(verb(&mut app, &["remove", "fd"]), EXIT_OK, "{command}");
            let commands = runner_clone.commands();
            assert_eq!(argv(commands.last().unwrap()), remove_argv, "{command}");

            runner_clone.clear_commands();
            stderr.clear();
            assert_eq!(
                verb(&mut app, &["install", "--aur", "missing"]),
                EXIT_NOT_PROVIDED,
                "{command}"
            );
            assert!(runner_clone.commands().is_empty(), "{command}");
            assert_eq!(
                stderr.text(),
                "redku-host: missing is unavailable: Not in Fedora.\n",
                "{command}"
            );
        }
    }

    struct DnfAvailabilityCase {
        name: &'static str,
        paths: Vec<(&'static str, bool)>,
        real: &'static str,
        missing: &'static str,
    }

    #[test]
    fn dnf_availability_uses_bound_provider_filter() {
        let cases = [
            DnfAvailabilityCase {
                name: "dnf5",
                paths: vec![("dnf5", true)],
                real: "dnf5 repoquery -y --available --whatprovides=filesystem --qf %{name}\n",
                missing: "dnf5 repoquery -y --available --whatprovides=redku-definitely-missing --qf %{name}\n",
            },
            DnfAvailabilityCase {
                name: "dnf4",
                paths: vec![("dnf", true)],
                real: "dnf repoquery -y --whatprovides=filesystem --qf %{name}\n",
                missing: "dnf repoquery -y --whatprovides=redku-definitely-missing --qf %{name}\n",
            },
        ];
        for tc in cases {
            let (name, paths, real, missing) = (tc.name, tc.paths, tc.real, tc.missing);
            let runner = FakeRunner::new();
            for (p, present) in &paths {
                runner.path(p, *present);
            }
            let real = real.to_string();
            let real_for_closure = real.clone();
            runner.set_answer(move |command: &crate::runner::Command| {
                if argv(command) == real_for_closure {
                    crate::runner::Result {
                        output: "filesystem\n".to_string(),
                        ..Default::default()
                    }
                } else {
                    crate::runner::Result::default()
                }
            });
            let runner_clone = runner.clone();
            let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "dnf")]);
            assert!(dnf_package_available(&mut app, "filesystem"), "{name}");
            assert!(
                !dnf_package_available(&mut app, "redku-definitely-missing"),
                "{name}"
            );
            let commands = runner_clone.commands();
            assert_eq!(argv(&commands[0]), real, "{name}");
            assert_eq!(argv(&commands[1]), missing, "{name}");
        }
    }

    struct DnfCapabilityCase {
        name: &'static str,
        paths: Vec<(&'static str, bool)>,
        available_argv: &'static str,
    }

    #[test]
    fn dnf_capability_checks_use_providers() {
        let table = fedora_fixture();
        let cases = [
            DnfCapabilityCase {
                name: "dnf5",
                paths: vec![("dnf5", true), ("rpm", true)],
                available_argv:
                    "dnf5 repoquery -y --available --whatprovides=ppd-service --qf %{name}\n",
            },
            DnfCapabilityCase {
                name: "dnf4",
                paths: vec![("dnf", true), ("rpm", true)],
                available_argv: "dnf repoquery -y --whatprovides=ppd-service --qf %{name}\n",
            },
        ];
        for tc in cases {
            let (name, paths, available_argv) = (tc.name, tc.paths, tc.available_argv);
            let runner = FakeRunner::new();
            for (p, present) in &paths {
                runner.path(p, *present);
            }
            runner.set_answer(|command: &crate::runner::Command| {
                let line = argv(command);
                if command.name == "rpm" && line.contains("--qf") {
                    crate::runner::Result {
                        output: "0:2.28.0-1.fc44\n".to_string(),
                        ..Default::default()
                    }
                } else if command.name == "rpm" {
                    crate::runner::Result::default()
                } else if line.contains("repoquery") {
                    crate::runner::Result {
                        output: "tuned-ppd\n".to_string(),
                        ..Default::default()
                    }
                } else {
                    crate::runner::Result::default()
                }
            });
            let runner_clone = runner.clone();
            let (mut app, stdout, _) = test_app(
                runner,
                &[
                    ("REDKU_HOST_PKGMGR", "dnf"),
                    ("REDKU_HOST_PKG_TABLE", &table),
                ],
            );
            assert_eq!(
                verb(&mut app, &["installed", "power-profiles-daemon"]),
                EXIT_OK,
                "{name}"
            );
            assert_eq!(
                argv(&runner_clone.commands()[0]),
                "rpm -q --whatprovides --quiet ppd-service",
                "{name}"
            );

            runner_clone.clear_commands();
            assert_eq!(
                verb(&mut app, &["version", "power-profiles-daemon"]),
                EXIT_OK,
                "{name}"
            );
            assert_eq!(
                argv(&runner_clone.commands()[0]),
                "rpm -q --whatprovides --qf %{EPOCHNUM}:%{VERSION}-%{RELEASE}\n ppd-service",
                "{name}"
            );
            assert_eq!(stdout.text(), "0:2.28.0-1.fc44\n", "{name}");

            runner_clone.clear_commands();
            assert_eq!(
                verb(&mut app, &["available", "power-profiles-daemon"]),
                EXIT_OK,
                "{name}"
            );
            assert_eq!(argv(&runner_clone.commands()[0]), available_argv, "{name}");

            runner_clone.clear_commands();
            assert_eq!(
                verb(&mut app, &["install", "power-profiles-daemon"]),
                EXIT_OK,
                "{name}"
            );
            let commands = runner_clone.commands();
            assert_eq!(commands.len(), 1, "{name}");
            assert_eq!(
                argv(&commands[0]),
                "rpm -q --whatprovides --quiet ppd-service",
                "{name}"
            );
        }
    }

    #[test]
    fn dnf_package_why_and_table_fallback() {
        let table = fedora_fixture();
        let (mut app, stdout, _) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(verb(&mut app, &["why", "missing"]), EXIT_OK);
        assert_eq!(stdout.text(), "Not in Fedora.\n");
        stdout.clear();
        assert_eq!(verb(&mut app, &["why", "matugen"]), EXIT_FALSE);
        assert_eq!(stdout.text(), "");

        let missing_dir = temp_dir("fedora-missing");
        let missing = missing_dir.join("missing.tsv");
        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", missing.to_str().unwrap()),
            ],
        );
        assert_eq!(verb(&mut app, &["local", "unlisted"]), EXIT_OK);
        assert_eq!(stdout.text(), "unlisted\n");
        assert!(stderr.text().contains("using identity package names"));

        let bad_dir = temp_dir("fedora-malformed");
        let bad = bad_dir.join("malformed.tsv");
        std::fs::write(&bad, "arch\tfedora\tlanes\tnotes\nbroken\n").unwrap();
        let (mut app, _, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", bad.to_str().unwrap()),
            ],
        );
        assert_eq!(
            verb(&mut app, &["local", "broken"]),
            crate::exit::EXIT_FAILURE
        );
        assert!(
            stderr.text().contains("malformed package row"),
            "{}",
            stderr.text()
        );
    }

    #[test]
    fn dnf_orphans_for_dnf5_and_dnf4() {
        let cases: [(&str, bool, &str, &str); 2] = [
            (
                "dnf5",
                true,
                "dnf5",
                "dnf5 repoquery -y --unneeded --qf %{name}\n",
            ),
            (
                "dnf4",
                false,
                "dnf",
                "dnf repoquery -y --unneeded --qf %{name}\n",
            ),
        ];
        for (name, is5, command, want_argv) in cases {
            let runner = FakeRunner::new();
            runner.path(command, true);
            let output = if is5 { "jq\n" } else { "jq\n\n" }.to_string();
            runner.set_answer(move |_: &crate::runner::Command| crate::runner::Result {
                output: output.clone(),
                ..Default::default()
            });
            let runner_clone = runner.clone();
            let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "dnf")]);
            assert_eq!(orphans(&mut app).unwrap(), vec!["jq"], "{name}");
            assert_eq!(argv(&runner_clone.commands()[0]), want_argv, "{name}");
        }
    }

    #[test]
    fn dnf_foreign_count_handles_dnf5_and_dnf4_rows() {
        let cases: [(&str, &str, &str); 2] = [
            (
                "dnf5",
                "bash\n",
                "dnf5 repoquery -y --extras --qf %{name}\n",
            ),
            (
                "dnf4",
                "bash\n\n",
                "dnf repoquery -y --extras --qf %{name}\n",
            ),
        ];
        for (name, output, want_argv) in cases {
            let runner = FakeRunner::new();
            runner.path(name, true);
            let output = output.to_string();
            runner.set_answer(move |_: &crate::runner::Command| crate::runner::Result {
                output: output.clone(),
                ..Default::default()
            });
            let runner_clone = runner.clone();
            let (mut app, stdout, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "dnf")]);
            assert_eq!(verb(&mut app, &["count", "--foreign"]), EXIT_OK, "{name}");
            assert_eq!(stdout.text(), "1\n", "{name}");
            assert_eq!(argv(&runner_clone.commands()[0]), want_argv, "{name}");
        }
    }

    #[test]
    fn dnf4_orphans_fallback_parses_autoremove_plan() {
        let listing = "Dependencies resolved.\nRemoving:\n old-app x86_64 1.0-1 @commandline 1 M\nRemoving unused dependencies:\n old-lib noarch 2.0-1 fedora 2 M\nTransaction Summary\nRemove 2 Packages\nOperation aborted.\n";
        let runner = FakeRunner::new();
        runner.path("dnf", true);
        let listing = listing.to_string();
        runner.set_answer(move |command: &crate::runner::Command| {
            if argv(command).starts_with("dnf repoquery") {
                crate::runner::Result {
                    code: 1,
                    ..Default::default()
                }
            } else {
                crate::runner::Result {
                    code: 1,
                    output: listing.clone(),
                    ..Default::default()
                }
            }
        });
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "dnf")]);
        assert_eq!(orphans(&mut app).unwrap(), vec!["old-app", "old-lib"]);
        assert_eq!(
            argv(&runner_clone.commands()[1]),
            "dnf autoremove -y --assumeno"
        );
    }
}
