//! Package verb dispatcher and the pacman/XBPS paths, mirroring
//! `ryoku/cli/internal/host/package.go` (the DNF path lives in `dnf.rs`,
//! batched status in `package_status.rs`, advice in `advice.rs`, install
//! dates in `installedat.rs`, overlay handling in `overlay.rs`).

use std::path::Path;

use crate::app::{command_exit, App};
use crate::detect::{detect_package_manager, PackageManager};
use crate::exit::{EXIT_ABSENT, EXIT_FAILURE, EXIT_FALSE, EXIT_NOT_PROVIDED, EXIT_OK, EXIT_USAGE};
use crate::overlay::package_overlay_args;
use crate::table::{read_package_table, translate_package, translate_packages, PackageTable};
use crate::xbps_enablers::{ensure_xbps_enablers, xbps_enablers, xbps_enablers_for};

/// The `pkg` verb: overlay handling, the advice/installed-at/status/why
/// subverbs, then the manager's own verb set. Mirrors Go's `Package`;
/// like the sibling verbs, `args` includes the verb name at index 0.
pub fn package_verb(app: &mut App, args: &[String]) -> i32 {
    let args = &args[1..];
    let (args, ok) = package_overlay_args(app, args);
    if !ok || args.is_empty() {
        return EXIT_USAGE;
    }
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(err) => return app.failf("%v", &[&err]),
    };
    match args[0].as_str() {
        "advice" => {
            if args.len() < 2 {
                return EXIT_USAGE;
            }
            let advice = crate::advice::install_advice(app, &args[1..]);
            app.write_stdout_line(&advice);
            return EXIT_OK;
        }
        "installed-at" => {
            if args.len() != 2 {
                return EXIT_USAGE;
            }
            return crate::installedat::package_installed_at(app, manager, &args[1]);
        }
        "status" => {
            if args.len() < 2 {
                return EXIT_USAGE;
            }
            return crate::package_status::package_status(app, manager, &args[1..]);
        }
        "why" => {
            if args.len() != 2 {
                return EXIT_USAGE;
            }
            return match manager {
                PackageManager::Pacman => EXIT_FALSE,
                PackageManager::DNF => crate::dnf::dnf_package_why(app, &args[1]),
                _ => xbps_package_why(app, &args[1]),
            };
        }
        _ => {}
    }
    match manager {
        PackageManager::Pacman => pacman(app, &args),
        PackageManager::DNF => crate::dnf::dnf_verb(app, &args),
        PackageManager::XBPS => xbps(app, &args),
    }
}

fn xbps_package_why(app: &mut App, name: &str) -> i32 {
    let table = match xbps_table(app) {
        Ok(t) => t,
        Err(err) => return app.failf("%v", &[&err]),
    };
    package_why(app, &table, name, "Not packaged for Void.")
}

pub(crate) fn package_why(app: &mut App, table: &PackageTable, name: &str, fallback: &str) -> i32 {
    let mapping = match table.get(name) {
        Some(m) if m.special == "-" => m,
        _ => return EXIT_FALSE,
    };
    let note = if mapping.note.is_empty() {
        fallback.to_string()
    } else {
        mapping.note.clone()
    };
    app.write_stdout_line(&note);
    EXIT_OK
}

/// Lists packages installed as dependencies that nothing requires anymore.
/// Mirrors Go's `Orphans`.
pub fn orphans(app: &mut App) -> Result<Vec<String>, String> {
    let manager = detect_package_manager(app)?;
    if manager == PackageManager::DNF {
        return crate::dnf::dnf_orphans(app);
    }
    let (name, args): (&str, Vec<&str>) = if manager == PackageManager::XBPS {
        ("xbps-query", vec!["-O"])
    } else {
        ("pacman", vec!["-Qdtq"])
    };
    let result = app.query(name, &args);
    let output = result.output.trim().to_string();
    if result.code != 0 {
        if result.code == 1 && output.is_empty() {
            return Ok(Vec::new());
        }
        let mut joined: Vec<&str> = vec![name];
        joined.extend(args.iter().copied());
        return Err(format!(
            "{}: exit {}: {}",
            joined.join(" "),
            result.code,
            output
        ));
    }
    if output.is_empty() {
        return Ok(Vec::new());
    }
    Ok(output
        .split('\n')
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .collect())
}

/// The package owning `path`. Mirrors Go's `PackageOwner`.
pub fn package_owner(app: &mut App, path: &str) -> Result<String, String> {
    let manager = detect_package_manager(app)?;
    let (name, args): (&str, Vec<&str>) = match manager {
        PackageManager::Pacman => ("pacman", vec!["-Qoq", path]),
        PackageManager::DNF => ("rpm", vec!["-qf", "--qf", "%{NAME}\n", path]),
        PackageManager::XBPS => ("xbps-query", vec!["-o", path]),
    };
    let result = app.query(name, &args);
    if result.code != 0 {
        let mut joined: Vec<&str> = vec![name];
        joined.extend(args.iter().copied());
        return Err(format!("{}: exit {}", joined.join(" "), result.code));
    }
    let mut value = result.output.trim().to_string();
    if manager == PackageManager::XBPS {
        if let Some((owner, _)) = value.split_once(':') {
            value = owner.trim().to_string();
        }
        if let Some(name) = xbps_name_version(&value) {
            value = name.to_string();
        }
    }
    Ok(value)
}

/// Splits an XBPS pkgver (`name-1.2_3`) into its name, mirroring Go's
/// `xbpsPackagePattern` (`^(.+)-([^-]+_[0-9]+)$`).
pub(crate) fn xbps_name_version(pkgver: &str) -> Option<&str> {
    let dash = pkgver.rfind('-')?;
    let suffix = &pkgver[dash + 1..];
    let (version, release) = suffix.rsplit_once('_')?;
    if version.is_empty() || release.is_empty() || !release.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let name = &pkgver[..dash];
    if name.is_empty() {
        return None;
    }
    Some(name)
}

pub(crate) fn count_lines(value: &str) -> usize {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        0
    } else {
        trimmed.split('\n').count()
    }
}

pub(crate) fn report_unavailable_packages(app: &mut App, table: &PackageTable, names: &[String]) {
    for name in names {
        let note = table.get(name).map(|m| m.note.clone()).unwrap_or_default();
        let note = if note.is_empty() {
            "not packaged for this host".to_string()
        } else {
            note
        };
        app.write_stderr_line(&format!("redku-host: {name} is unavailable: {note}"));
    }
}

/// Reads a package table, warning and falling back to identity names when
/// the file is missing. Mirrors Go's `packageTable`.
pub(crate) fn package_table(
    app: &mut App,
    path: &str,
    distribution: &str,
) -> Result<PackageTable, String> {
    if !Path::new(path).exists() {
        app.write_stderr_line(&format!(
            "redku-host: warning: {path} missing; using identity package names"
        ));
        return Ok(PackageTable::new());
    }
    read_package_table(path, distribution)
}

pub(crate) fn xbps_table(app: &mut App) -> Result<PackageTable, String> {
    let env_path = app.getenv("REDKU_HOST_PKG_TABLE");
    let path = if !env_path.is_empty() {
        env_path
    } else {
        app.package_table().to_string()
    };
    let table = package_table(app, &path, "void")?;
    crate::overlay::with_overlay(app, table, "void")
}

fn pacman(app: &mut App, args: &[String]) -> i32 {
    let verb = args[0].as_str();
    let rest = &args[1..];
    match verb {
        "installed" | "available" | "remove" | "explicit" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
        }
        "version" | "owner" => {
            if rest.len() != 1 {
                return EXIT_USAGE;
            }
        }
        "count" => {
            if rest.len() > 1 || (rest.len() == 1 && rest[0] != "--foreign") {
                return EXIT_USAGE;
            }
        }
        "local" | "install-file" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
        }
        "install" => {}
        _ => return EXIT_USAGE,
    }
    if verb == "available" && rest[0] == "--aur" {
        if rest.len() == 1 {
            return EXIT_USAGE;
        }
        return EXIT_OK;
    }
    if verb == "local" {
        for name in rest {
            app.write_stdout_line(name);
        }
        return EXIT_OK;
    }
    if verb == "install" {
        return pacman_install(app, rest);
    }
    let command: Vec<String> = match verb {
        "installed" => {
            let mut c = vec!["-Q".to_string()];
            c.extend(rest.iter().cloned());
            c
        }
        "available" => pacman_transaction_args(app, "-Si", rest),
        "install-file" => {
            let mut c = vec!["-U".to_string(), "--noconfirm".to_string()];
            c.extend(rest.iter().cloned());
            c
        }
        "remove" => {
            let mut c = vec!["-R".to_string(), "--noconfirm".to_string()];
            c.extend(rest.iter().cloned());
            c
        }
        "explicit" => {
            let mut c = vec![
                "-D".to_string(),
                "--asexplicit".to_string(),
                "--quiet".to_string(),
            ];
            c.extend(rest.iter().cloned());
            c
        }
        "version" => vec!["-Q".to_string(), rest[0].clone()],
        "owner" => vec!["-Qoq".to_string(), rest[0].clone()],
        "count" => {
            let flag = if rest.len() == 1 { "-Qmq" } else { "-Qq" };
            let result = app.query("pacman", &[flag]);
            if result.code != 0 {
                return EXIT_FAILURE;
            }
            app.write_stdout_line(&count_lines(&result.output).to_string());
            return EXIT_OK;
        }
        _ => unreachable!(),
    };
    if verb == "installed" || verb == "available" || verb == "version" {
        let refs: Vec<&str> = command.iter().map(|s| s.as_str()).collect();
        let result = if verb == "version" {
            app.query("pacman", &refs)
        } else {
            app.probe("pacman", &refs)
        };
        if result.code != 0 {
            return EXIT_FALSE;
        }
        if verb == "version" {
            let value = result.output.trim();
            let value = value
                .strip_prefix(&format!("{} ", rest[0]))
                .unwrap_or(value);
            app.write_stdout_line(value);
        }
        return EXIT_OK;
    }
    let refs: Vec<&str> = command.iter().map(|s| s.as_str()).collect();
    let result = app.run("pacman", &refs);
    if result.code == 0 {
        return EXIT_OK;
    }
    if verb == "owner" {
        return EXIT_FALSE;
    }
    EXIT_FAILURE
}

fn pacman_install(app: &mut App, rest: &[String]) -> i32 {
    let mut aur = false;
    let mut upgrade = false;
    let mut overwrite: Vec<String> = Vec::new();
    let mut rest: Vec<String> = rest.to_vec();
    while !rest.is_empty() && rest[0].starts_with("--") {
        match rest[0].as_str() {
            "--aur" => {
                aur = true;
                rest = rest[1..].to_vec();
            }
            "--upgrade" => {
                upgrade = true;
                rest = rest[1..].to_vec();
            }
            "--overwrite" => {
                if rest.len() < 2 {
                    return EXIT_USAGE;
                }
                overwrite.push("--overwrite".to_string());
                overwrite.push(rest[1].clone());
                rest = rest[2..].to_vec();
            }
            _ => return EXIT_USAGE,
        }
    }
    if rest.is_empty() {
        return EXIT_USAGE;
    }
    let action = if upgrade { "-Syu" } else { "-S" };
    let mut install_args: Vec<String> = vec![
        action.to_string(),
        "--needed".to_string(),
        "--noconfirm".to_string(),
    ];
    install_args.extend(overwrite);
    install_args.extend(rest.iter().cloned());
    if aur {
        let helper = if app.look_path("yay") {
            "yay"
        } else if app.look_path("paru") {
            "paru"
        } else {
            return EXIT_ABSENT;
        };
        if app.uid() == 0 {
            if let Some(run) = drop_for_aur(app, helper, &install_args) {
                let refs: Vec<&str> = run[1..].iter().map(|s| s.as_str()).collect();
                let result = app.run(&run[0], &refs);
                return command_exit(&result);
            }
        }
        let refs: Vec<&str> = install_args.iter().map(|s| s.as_str()).collect();
        let result = app.run(helper, &refs);
        return command_exit(&result);
    }
    let full = pacman_transaction_args(app, &install_args[0], &install_args[1..]);
    let refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
    let result = app.run("pacman", &refs);
    command_exit(&result)
}

pub(crate) fn pacman_transaction_args(app: &App, action: &str, rest: &[String]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let path = app.getenv("REDKU_PACMAN_CONF");
    if !path.is_empty() && Path::new(&path).is_file() {
        args.push("--config".to_string());
        args.push(path);
    }
    args.push(action.to_string());
    args.extend(rest.iter().cloned());
    args
}

/// Rebuilds the helper command to run as the invoking user when redku-host
/// was called through sudo: makepkg refuses to run as root, so a root-side
/// AUR build always fails. The helper escalates the final pacman
/// transaction itself. Returns None when no invoking user can be attributed.
/// Mirrors Go's `dropForAUR`.
fn drop_for_aur(app: &App, helper: &str, args: &[String]) -> Option<Vec<String>> {
    let name = app.getenv("SUDO_USER");
    if name.is_empty() || name == "root" {
        return None;
    }
    let (users, _) = crate::users::load_account_db(app.passwd_path(), app.group_path()).ok()?;
    let user = users.iter().find(|u| u.name == name)?;
    let mut run = vec![
        "runuser".to_string(),
        "-u".to_string(),
        name.clone(),
        "--".to_string(),
        "env".to_string(),
        format!("HOME={}", user.home),
        format!("USER={name}"),
        format!("LOGNAME={name}"),
        helper.to_string(),
    ];
    run.extend(args.iter().cloned());
    Some(run)
}

fn xbps(app: &mut App, args: &[String]) -> i32 {
    let verb = args[0].as_str();
    let rest = &args[1..];
    let table = match xbps_table(app) {
        Ok(t) => t,
        Err(err) => return app.failf("%v", &[&err]),
    };
    match verb {
        "installed" | "available" | "remove" | "local" | "explicit" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
        }
        "version" | "owner" => {
            if rest.len() != 1 {
                return EXIT_USAGE;
            }
        }
        "count" => {
            if rest.len() > 1 || (rest.len() == 1 && rest[0] != "--foreign") {
                return EXIT_USAGE;
            }
        }
        "install-file" => {
            if rest.is_empty() {
                return EXIT_USAGE;
            }
            return EXIT_NOT_PROVIDED;
        }
        "install" => {}
        _ => return EXIT_USAGE,
    }
    if verb == "count" {
        if rest.len() == 1 {
            app.write_stdout_line("0");
            return EXIT_OK;
        }
        let result = app.query("xbps-query", &["-l"]);
        if result.code != 0 {
            return EXIT_FAILURE;
        }
        app.write_stdout_line(&count_lines(&result.output).to_string());
        return EXIT_OK;
    }
    if verb == "owner" {
        return match package_owner(app, &rest[0]) {
            Ok(owner) => {
                app.write_stdout_line(&owner);
                EXIT_OK
            }
            Err(_) => EXIT_FALSE,
        };
    }
    let mut rest: Vec<String> = rest.to_vec();
    if verb == "available" && rest[0] == "--aur" {
        rest = rest[1..].to_vec();
        if rest.is_empty() {
            return EXIT_USAGE;
        }
    }
    if verb == "local" {
        for arch in &rest {
            let mapping = translate_package(&table, arch);
            app.write_stdout_line(&mapping.names.join(" "));
        }
        return EXIT_OK;
    }
    let mut upgrade = false;
    if verb == "install" {
        while !rest.is_empty() && rest[0].starts_with("--") {
            match rest[0].as_str() {
                "--aur" => {
                    rest = rest[1..].to_vec();
                }
                "--upgrade" => {
                    upgrade = true;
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
                if app.probe("xbps-query", &[name]).code != 0 {
                    return EXIT_FALSE;
                }
            }
            EXIT_OK
        }
        "available" => {
            for name in &rest {
                let mapping = translate_package(&table, name);
                if !xbps_row_available_probe(app, &mapping) {
                    return EXIT_FALSE;
                }
            }
            EXIT_OK
        }
        "version" => {
            let result = app.query("xbps-query", &["-p", "pkgver", &translated[0]]);
            if result.code != 0 {
                return EXIT_FALSE;
            }
            let value = result.output.trim();
            let value = value
                .strip_prefix(&format!("{}-", translated[0]))
                .unwrap_or(value);
            app.write_stdout_line(value);
            EXIT_OK
        }
        "install" => {
            let enabler_code = ensure_xbps_enablers(app, &xbps_enablers_for(&table, &rest));
            if enabler_code != EXIT_OK {
                return enabler_code;
            }
            if upgrade {
                let mut argv: Vec<&str> = vec!["-Syu"];
                argv.extend(translated.iter().map(|s| s.as_str()));
                let result = app.run("xbps-install", &argv);
                return command_exit(&result);
            }
            let mut missing: Vec<String> = Vec::new();
            for name in &translated {
                if app.probe("xbps-query", &[name]).code != 0 {
                    missing.push(name.clone());
                }
            }
            if missing.is_empty() {
                return EXIT_OK;
            }
            let mut argv: Vec<&str> = vec!["-Sy"];
            argv.extend(missing.iter().map(|s| s.as_str()));
            let result = app.run("xbps-install", &argv);
            command_exit(&result)
        }
        "remove" => {
            let mut installed: Vec<String> = Vec::new();
            for name in &translated {
                if app.probe("xbps-query", &[name]).code == 0 {
                    installed.push(name.clone());
                }
            }
            let mut argv: Vec<&str> = vec!["-y"];
            argv.extend(installed.iter().map(|s| s.as_str()));
            let result = app.run("xbps-remove", &argv);
            command_exit(&result)
        }
        "explicit" => {
            let mut argv: Vec<&str> = vec!["-m", "manual"];
            argv.extend(translated.iter().map(|s| s.as_str()));
            let result = app.run("xbps-pkgdb", &argv);
            command_exit(&result)
        }
        _ => EXIT_USAGE,
    }
}

/// Mirrors Go's `xbpsRowAvailable` with direct probes (the status path in
/// `package_status.rs` inlines the same logic over its cached remote set).
fn xbps_row_available_probe(app: &mut App, mapping: &crate::table::PackageMapping) -> bool {
    let mut pending = false;
    for enabler in xbps_enablers(mapping) {
        if app.probe("xbps-query", &[&enabler]).code == 0 {
            continue;
        }
        if app.probe("xbps-query", &["-R", &enabler]).code != 0 {
            return false;
        }
        pending = true;
    }
    if pending {
        return true;
    }
    mapping
        .names
        .iter()
        .all(|name| app.probe("xbps-query", &["-R", name]).code == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    fn package_fixture() -> String {
        let dir = temp_dir("pkg-fixture");
        let path = dir.join("void.tsv");
        std::fs::write(
            &path,
            "arch\tvoid\tlanes\tnotes\ncombo\tvoid-a void-b\tdesktop\t\nrepo-pkg\t@repo\tdesktop\tbuilt here\nmissing-pkg\t-\tdesktop\tcovered elsewhere\nempty-note\t-\tdesktop\t\n",
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn xbps_translation_and_missing_only_install() {
        let table = package_fixture();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &crate::runner::Command| {
            if argv(command) == "xbps-query void-a" {
                return crate::runner::Result::default();
            }
            if command.name == "xbps-query" {
                return crate::runner::Result {
                    code: 1,
                    ..Default::default()
                };
            }
            crate::runner::Result::default()
        });
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "install".into(),
                    "--aur".into(),
                    "--overwrite".into(),
                    "usr/lib/redku/*".into(),
                    "combo".into(),
                    "identity".into()
                ]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(
            argv(commands.last().unwrap()),
            "xbps-install -Sy void-b identity"
        );

        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "install".into(),
                    "--upgrade".into(),
                    "combo".into()
                ]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(
            argv(commands.last().unwrap()),
            "xbps-install -Syu void-a void-b"
        );
    }

    #[test]
    fn xbps_repo_mappings_and_unavailable_packages() {
        let table = package_fixture();
        let runner = FakeRunner::new();
        runner.set_answer(
            |command: &crate::runner::Command| match argv(command).as_str() {
                "xbps-query repo-pkg" | "xbps-query -R repo-pkg" => {
                    crate::runner::Result::default()
                }
                "xbps-query -p pkgver repo-pkg" => crate::runner::Result {
                    output: "repo-pkg-0.1.0_1\n".to_string(),
                    ..Default::default()
                },
                _ => {
                    if command.name == "xbps-query" {
                        crate::runner::Result {
                            code: 1,
                            ..Default::default()
                        }
                    } else {
                        crate::runner::Result::default()
                    }
                }
            },
        );
        let runner_clone = runner.clone();
        let (mut app, stdout, stderr) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "installed".into(), "repo-pkg".into()]
            ),
            EXIT_OK
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "available".into(), "repo-pkg".into()]
            ),
            EXIT_OK
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "installed".into(), "missing-pkg".into()]
            ),
            EXIT_FALSE
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "available".into(), "missing-pkg".into()]
            ),
            EXIT_NOT_PROVIDED
        );
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "version".into(), "repo-pkg".into()]
            ),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "0.1.0_1\n");
        stdout.clear();

        runner_clone.clear_commands();
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "install".into(), "repo-pkg".into()]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(commands.len(), 1);
        assert_eq!(argv(&commands[0]), "xbps-query repo-pkg");

        runner_clone.clear_commands();
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "remove".into(), "repo-pkg".into()]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(commands.len(), 2);
        assert_eq!(argv(&commands[1]), "xbps-remove -y repo-pkg");

        runner_clone.clear_commands();
        stderr.clear();
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "install".into(),
                    "--aur".into(),
                    "missing-pkg".into()
                ]
            ),
            EXIT_NOT_PROVIDED
        );
        assert!(runner_clone.commands().is_empty());
        assert_eq!(
            stderr.text(),
            "redku-host: missing-pkg is unavailable: covered elsewhere\n"
        );

        let absent_dir = temp_dir("pkg-absent");
        let absent = absent_dir.join("absent");
        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", absent.to_str().unwrap()),
            ],
        );
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "local".into(), "unlisted".into()]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "unlisted\n");
        assert!(!stderr.text().is_empty());
    }

    #[test]
    fn package_why_explains_only_void_dash_mappings() {
        let table = package_fixture();
        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_INIT", "runit"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        let cases: [(&str, i32, &str); 5] = [
            ("missing-pkg", EXIT_OK, "covered elsewhere\n"),
            ("empty-note", EXIT_OK, "Not packaged for Void.\n"),
            ("combo", EXIT_FALSE, ""),
            ("identity", EXIT_FALSE, ""),
            ("repo-pkg", EXIT_FALSE, ""),
        ];
        for (name, want_code, want_out) in cases {
            stdout.clear();
            assert_eq!(
                package_verb(&mut app, &["pkg".into(), "why".into(), name.into()]),
                want_code,
                "{name}"
            );
            assert_eq!(stdout.text(), want_out, "{name}");
        }
        assert_eq!(stderr.text(), "");

        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "pacman"),
                ("REDKU_HOST_INIT", "systemd"),
            ],
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "why".into(), "missing-pkg".into()]
            ),
            EXIT_FALSE
        );
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "why".into()]),
            EXIT_USAGE
        );
    }

    struct AdviceCase<'a> {
        manager: &'a str,
        env: &'a [(&'a str, &'a str)],
        want: &'a str,
    }

    #[test]
    fn package_advice_uses_host_install_command() {
        let table = package_fixture();
        let cases: [AdviceCase; 2] = [
            AdviceCase {
                manager: "pacman",
                env: &[
                    ("REDKU_HOST_PKGMGR", "pacman"),
                    ("REDKU_HOST_INIT", "systemd"),
                ],
                want: "sudo pacman -S combo identity\n",
            },
            AdviceCase {
                manager: "xbps",
                env: &[
                    ("REDKU_HOST_PKGMGR", "xbps"),
                    ("REDKU_HOST_INIT", "runit"),
                    ("REDKU_HOST_PKG_TABLE", &table),
                ],
                want: "sudo xbps-install -S void-a void-b identity\n",
            },
        ];
        for tc in cases {
            let (manager, env, want) = (tc.manager, tc.env, tc.want);
            let (mut app, stdout, _) = test_app(FakeRunner::new(), env);
            assert_eq!(
                package_verb(
                    &mut app,
                    &[
                        "pkg".into(),
                        "advice".into(),
                        "combo".into(),
                        "identity".into()
                    ]
                ),
                EXIT_OK,
                "{manager}"
            );
            assert_eq!(stdout.text(), want, "{manager}");
            assert_eq!(
                package_verb(&mut app, &["pkg".into(), "advice".into()]),
                EXIT_USAGE
            );
        }
    }

    #[test]
    fn package_available_aur_uses_host_policy() {
        let (mut app, _, _) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "pacman"),
                ("REDKU_HOST_INIT", "systemd"),
            ],
        );
        let runner_clone_app = &mut app;
        assert_eq!(
            package_verb(
                runner_clone_app,
                &[
                    "pkg".into(),
                    "available".into(),
                    "--aur".into(),
                    "voxtype".into()
                ]
            ),
            EXIT_OK
        );

        let table = package_fixture();
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_INIT", "runit"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "available".into(),
                    "--aur".into(),
                    "combo".into()
                ]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(commands.len(), 2);
        assert_eq!(argv(&commands[0]), "xbps-query -R void-a");
        assert_eq!(argv(&commands[1]), "xbps-query -R void-b");
        runner_clone.clear_commands();
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "available".into(),
                    "--aur".into(),
                    "missing-pkg".into()
                ]
            ),
            EXIT_NOT_PROVIDED
        );
        assert!(runner_clone.commands().is_empty());
    }

    #[test]
    fn pacman_config_upgrade_and_aur_selection() {
        let conf_dir = temp_dir("pacman-conf");
        let conf = conf_dir.join("pacman.conf");
        std::fs::write(&conf, "").unwrap();
        let conf = conf.to_string_lossy().into_owned();
        let runner = FakeRunner::new();
        runner.path("pacman", true);
        runner.path("yay", true);
        runner.path("paru", true);
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "pacman"),
                ("REDKU_PACMAN_CONF", &conf),
            ],
        );
        let cases: [(Vec<String>, String); 7] = [
            (
                vec!["available".into(), "foo".into()],
                format!("pacman --config {conf} -Si foo"),
            ),
            (
                vec!["installed".into(), "foo".into()],
                "pacman -Q foo".to_string(),
            ),
            (
                vec!["install".into(), "foo".into()],
                format!("pacman --config {conf} -S --needed --noconfirm foo"),
            ),
            (
                vec!["install".into(), "--upgrade".into(), "foo".into()],
                format!("pacman --config {conf} -Syu --needed --noconfirm foo"),
            ),
            (
                vec!["install".into(), "--aur".into(), "foo".into()],
                "yay -S --needed --noconfirm foo".to_string(),
            ),
            (
                vec![
                    "install".into(),
                    "--overwrite".into(),
                    "usr/lib/redku/*".into(),
                    "--overwrite".into(),
                    "etc/redku/*".into(),
                    "foo".into(),
                ],
                format!(
                    "pacman --config {conf} -S --needed --noconfirm --overwrite usr/lib/redku/* --overwrite etc/redku/* foo"
                ),
            ),
            (
                vec![
                    "install".into(),
                    "--aur".into(),
                    "--overwrite".into(),
                    "usr/lib/redku/*".into(),
                    "foo".into(),
                ],
                "yay -S --needed --noconfirm --overwrite usr/lib/redku/* foo".to_string(),
            ),
        ];
        for (args, want) in cases {
            runner_clone.clear_commands();
            let mut full: Vec<String> = vec!["pkg".to_string()];
            full.extend(args.iter().cloned());
            assert_eq!(package_verb(&mut app, &full), EXIT_OK, "{args:?}");
            let commands = runner_clone.commands();
            assert_eq!(argv(&commands[0]), want, "{args:?}");
        }

        let runner = FakeRunner::new();
        runner.path("paru", true);
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "install".into(), "--aur".into(), "foo".into()]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "paru -S --needed --noconfirm foo"
        );

        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "install".into(), "--aur".into(), "foo".into()]
            ),
            EXIT_ABSENT
        );
    }

    #[test]
    fn aur_install_drops_to_invoking_user_under_sudo() {
        let dir = temp_dir("aur-drop");
        let passwd = dir.join("passwd");
        std::fs::write(
            &passwd,
            "root:x:0:0:root:/root:/bin/bash\nhilda:x:1000:1000::/home/hilda:/bin/bash\n",
        )
        .unwrap();
        let group = dir.join("group");
        std::fs::write(&group, "root:x:0:\n").unwrap();
        let runner = FakeRunner::new();
        runner.path("yay", true);
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[("REDKU_HOST_PKGMGR", "pacman"), ("SUDO_USER", "hilda")],
        );
        app.set_passwd_path(passwd.to_string_lossy().into_owned());
        app.set_group_path(group.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "install".into(),
                    "--aur".into(),
                    "apple_cursor".into()
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "runuser -u hilda -- env HOME=/home/hilda USER=hilda LOGNAME=hilda yay -S --needed --noconfirm apple_cursor"
        );

        runner_clone.clear_commands();
        app.set_uid(1000);
        assert_eq!(
            package_verb(
                &mut app,
                &[
                    "pkg".into(),
                    "install".into(),
                    "--aur".into(),
                    "apple_cursor".into()
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "yay -S --needed --noconfirm apple_cursor"
        );
    }

    #[test]
    fn pacman_conditions_are_silent_and_version_is_bare() {
        let runner = FakeRunner::new();
        runner.set_answer(
            |command: &crate::runner::Command| match argv(command).as_str() {
                "pacman -Q htop" => crate::runner::Result {
                    output: "htop 3.3.0-1\n".to_string(),
                    ..Default::default()
                },
                "pacman -Q missing" => crate::runner::Result {
                    code: 1,
                    output: "error output must stay private".to_string(),
                    ..Default::default()
                },
                "pacman -Si htop" => crate::runner::Result {
                    output: "Repository : extra\nName : htop\n".to_string(),
                    ..Default::default()
                },
                _ => crate::runner::Result::default(),
            },
        );
        let runner_clone = runner.clone();
        let (mut app, stdout, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "installed".into(), "htop".into()]),
            EXIT_OK
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "installed".into(), "missing".into()]
            ),
            EXIT_FALSE
        );
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "available".into(), "htop".into()]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "");
        assert_eq!(stderr.text(), "");
        for command in runner_clone.commands() {
            assert_eq!(command.io, crate::runner::Io::Discard, "{}", argv(&command));
        }

        runner_clone.clear_commands();
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "version".into(), "htop".into()]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "3.3.0-1\n");
        assert_eq!(stderr.text(), "");
    }

    #[test]
    fn xbps_version_is_bare() {
        let table = package_fixture();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &crate::runner::Command| {
            if argv(command) == "xbps-query -p pkgver htop" {
                crate::runner::Result {
                    output: "htop-3.3.0_1\n".to_string(),
                    ..Default::default()
                }
            } else {
                crate::runner::Result {
                    code: 1,
                    ..Default::default()
                }
            }
        });
        let (mut app, stdout, stderr) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(
            package_verb(&mut app, &["pkg".into(), "version".into(), "htop".into()]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "3.3.0_1\n");
        assert_eq!(stderr.text(), "");
    }

    #[test]
    fn xbps_ownership_and_explicit_state_use_native_tools() {
        let table = package_fixture();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &crate::runner::Command| {
            if argv(command).starts_with("xbps-query -o ") {
                crate::runner::Result {
                    output: "ryogami-2.4.1_3: /usr/bin/ryogami\n".to_string(),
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
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &table),
            ],
        );
        assert_eq!(
            package_owner(&mut app, "/usr/bin/ryogami").unwrap(),
            "ryogami"
        );
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "owner".into(), "/usr/bin/ryogami".into()]
            ),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "ryogami\n");
        assert_eq!(
            package_verb(
                &mut app,
                &["pkg".into(), "explicit".into(), "identity".into()]
            ),
            EXIT_OK
        );
        let commands = runner_clone.commands();
        assert_eq!(
            argv(commands.last().unwrap()),
            "xbps-pkgdb -m manual identity"
        );
    }

    #[test]
    fn orphans_uses_host_package_manager() {
        let cases: [(&str, &str, &str, Vec<&str>); 2] = [
            (
                "pacman",
                "pacman -Qdtq",
                "old-lib\nunused-tool\n",
                vec!["old-lib", "unused-tool"],
            ),
            (
                "xbps",
                "xbps-query -O",
                "old-lib-1.0_1\nunused-tool-2.0_3\n",
                vec!["old-lib-1.0_1", "unused-tool-2.0_3"],
            ),
        ];
        for (manager, want_cmd, output, want) in cases {
            let runner = FakeRunner::new();
            let output = output.to_string();
            runner.set_answer(move |_: &crate::runner::Command| crate::runner::Result {
                output: output.clone(),
                ..Default::default()
            });
            let runner_clone = runner.clone();
            let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", manager)]);
            let got = orphans(&mut app).unwrap();
            assert_eq!(got, want, "{manager}");
            assert_eq!(argv(&runner_clone.commands()[0]), want_cmd, "{manager}");
        }
    }

    #[test]
    fn orphans_treats_empty_query_as_none() {
        let runner = FakeRunner::new();
        runner.set_answer(|_: &crate::runner::Command| crate::runner::Result {
            code: 1,
            ..Default::default()
        });
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        let got = orphans(&mut app).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn orphans_reports_query_failure() {
        let runner = FakeRunner::new();
        runner.set_answer(|_: &crate::runner::Command| crate::runner::Result {
            code: 2,
            ..Default::default()
        });
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "xbps")]);
        assert!(orphans(&mut app).is_err());
    }
}
