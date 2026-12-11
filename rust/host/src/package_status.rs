//! Batched package status, mirroring `ryoku/cli/internal/host/package_status.go`.

use std::collections::{HashMap, HashSet};

use crate::app::App;
use crate::detect::PackageManager;
use crate::dnf;
use crate::exit::{EXIT_FAILURE, EXIT_OK};
use crate::package::{xbps_name_version, xbps_table};
use crate::table::{translate_package, PackageMapping};
use crate::xbps_enablers::xbps_enablers;

/// Prints one `name<TAB>state<TAB>source<TAB>reason` line per requested
/// catalogue name, in request order. Mirrors Go's `packageStatus`.
pub fn package_status(app: &mut App, manager: PackageManager, names: &[String]) -> i32 {
    let rows = match manager {
        PackageManager::Pacman => pacman_status(app, names),
        PackageManager::DNF => dnf_status(app, names),
        PackageManager::XBPS => xbps_status(app, names),
    };
    let rows = match rows {
        Some(rows) => rows,
        None => return EXIT_FAILURE,
    };
    for row in rows {
        app.write_stdout_line(&format!(
            "{}\t{}\t{}\t{}",
            row.name, row.state, row.source, row.reason
        ));
    }
    EXIT_OK
}

struct PackageState {
    name: String,
    state: String,
    source: String,
    reason: String,
}

fn installed_state(name: &str) -> PackageState {
    PackageState {
        name: name.to_string(),
        state: "installed".to_string(),
        source: "repo".to_string(),
        reason: String::new(),
    }
}

fn available_state(name: &str, source: &str) -> PackageState {
    PackageState {
        name: name.to_string(),
        state: "available".to_string(),
        source: source.to_string(),
        reason: String::new(),
    }
}

fn unavailable_state(name: &str, reason: &str) -> PackageState {
    PackageState {
        name: name.to_string(),
        state: "unavailable".to_string(),
        source: String::new(),
        reason: reason.to_string(),
    }
}

/// The table's note for a row the edition does not package.
fn dash_reason(mapping: &PackageMapping, fallback: &str) -> String {
    if mapping.note.is_empty() {
        fallback.to_string()
    } else {
        mapping.note.clone()
    }
}

fn line_set(output: &str) -> HashSet<String> {
    dnf::nonempty_lines(output).into_iter().collect()
}

fn all_in(names: &[String], set: &HashSet<String>) -> bool {
    !names.is_empty() && names.iter().all(|n| set.contains(n))
}

fn all_in_either(names: &[String], first: &HashSet<String>, second: &HashSet<String>) -> bool {
    !names.is_empty()
        && names
            .iter()
            .all(|n| first.contains(n) || second.contains(n))
}

// Pacman names need no translation. Anything outside the sync databases comes
// from the AUR, which every pacman host can build from.
fn pacman_status(app: &mut App, names: &[String]) -> Option<Vec<PackageState>> {
    let local = app.query("pacman", &["-Qq"]);
    if local.code != 0 {
        return None;
    }
    let sync_args = crate::package::pacman_transaction_args(app, "-Slq", &[]);
    let sync_refs: Vec<&str> = sync_args.iter().map(|s| s.as_str()).collect();
    let sync = app.query("pacman", &sync_refs);
    if sync.code != 0 {
        return None;
    }
    let installed = line_set(&local.output);
    let official = line_set(&sync.output);
    let mut rows = Vec::new();
    for name in names {
        if installed.contains(name) {
            rows.push(installed_state(name));
        } else if official.contains(name) {
            rows.push(available_state(name, "repo"));
        } else {
            rows.push(available_state(name, "aur"));
        }
    }
    Some(rows)
}

fn xbps_status(app: &mut App, names: &[String]) -> Option<Vec<PackageState>> {
    let table = match xbps_table(app) {
        Ok(t) => t,
        Err(err) => {
            app.failf("%v", &[&err]);
            return None;
        }
    };
    let list = app.query("xbps-query", &["-l"]);
    if list.code != 0 {
        return None;
    }
    let mut installed: HashSet<String> = HashSet::new();
    for line in dnf::nonempty_lines(&list.output) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 {
            continue;
        }
        if let Some(name) = xbps_name_version(fields[1]) {
            installed.insert(name.to_string());
        }
    }
    let mut remote_cache: HashMap<String, bool> = HashMap::new();
    let mut rows = Vec::new();
    for name in names {
        let mapping = translate_package(&table, name);
        if !mapping.special.is_empty() {
            rows.push(unavailable_state(
                name,
                &dash_reason(&mapping, "Not packaged for Void."),
            ));
        } else if all_in(&mapping.names, &installed) {
            rows.push(installed_state(name));
        } else if xbps_row_available(app, &mapping, &installed, &mut remote_cache) {
            rows.push(available_state(name, "repo"));
        } else {
            rows.push(unavailable_state(name, "Not in the Void repositories."));
        }
    }
    Some(rows)
}

/// Mirrors Go's `xbpsRowAvailable` with the status path's cached remote
/// probes: enablers still to install count as available (the table vouches
/// for the rest), otherwise every name must answer in the repositories.
fn xbps_row_available(
    app: &mut App,
    mapping: &PackageMapping,
    installed: &HashSet<String>,
    remote_cache: &mut HashMap<String, bool>,
) -> bool {
    let mut remote = |app: &mut App, name: &str| -> bool {
        if let Some(found) = remote_cache.get(name) {
            return *found;
        }
        let found = app.probe("xbps-query", &["-R", name]).code == 0;
        remote_cache.insert(name.to_string(), found);
        found
    };
    let mut pending = false;
    for enabler in xbps_enablers(mapping) {
        if installed.contains(&enabler) {
            continue;
        }
        if !remote(app, &enabler) {
            return false;
        }
        pending = true;
    }
    if pending {
        return true;
    }
    for name in &mapping.names {
        if !remote(app, name) {
            return false;
        }
    }
    true
}

fn dnf_status(app: &mut App, names: &[String]) -> Option<Vec<PackageState>> {
    let table = match dnf::fedora_table(app) {
        Ok(t) => t,
        Err(err) => {
            app.failf("%v", &[&err]);
            return None;
        }
    };
    let list = app.query("rpm", &["-qa", "--qf", "%{NAME}\n"]);
    if list.code != 0 {
        return None;
    }
    let mut installed = line_set(&list.output);
    // Names the installed set misses may still be provided by another package
    // (rpm answers provides); the repositories are asked once for all of them.
    let mut pending: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for name in names {
        let mapping = translate_package(&table, name);
        if !mapping.special.is_empty() {
            continue;
        }
        for native in &mapping.names {
            if installed.contains(native) || seen.contains(native) {
                continue;
            }
            seen.insert(native.clone());
            if dnf::dnf_package_installed(app, native) {
                installed.insert(native.clone());
                continue;
            }
            pending.push(native.clone());
        }
    }
    let mut available: HashSet<String> = HashSet::new();
    if !pending.is_empty() {
        let command = dnf::dnf_command(app);
        let mut args: Vec<String> = vec!["repoquery".to_string(), "-y".to_string()];
        if command == "dnf5" {
            args.push("--available".to_string());
        }
        args.push("--qf".to_string());
        args.push("%{name}\n".to_string());
        args.extend(pending.iter().cloned());
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let result = app.query(&command, &arg_refs);
        if result.code != 0 {
            return None;
        }
        available = line_set(&result.output);
        for native in &pending {
            if !available.contains(native) && dnf::dnf_package_available(app, native) {
                available.insert(native.clone());
            }
        }
    }
    let mut rows = Vec::new();
    for name in names {
        let mapping = translate_package(&table, name);
        if !mapping.special.is_empty() {
            rows.push(unavailable_state(
                name,
                &dash_reason(&mapping, "Not packaged for Fedora."),
            ));
        } else if all_in(&mapping.names, &installed) {
            rows.push(installed_state(name));
        } else if all_in_either(&mapping.names, &installed, &available) {
            rows.push(available_state(name, "repo"));
        } else {
            rows.push(unavailable_state(name, "Not in the Fedora repositories."));
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};
    use crate::package::package_verb;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};
    use std::cell::RefCell;
    use std::rc::Rc;

    fn write_table(distribution: &str, rows: &str) -> String {
        let dir = temp_dir("pkg-status-table");
        let path = dir.join(format!("{distribution}.tsv"));
        std::fs::write(&path, format!("arch\t{distribution}\tlanes\tnotes\n{rows}")).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn verb(app: &mut App, args: &[&str]) -> i32 {
        let mut full: Vec<String> = vec!["pkg".to_string()];
        full.extend(args.iter().map(|s| s.to_string()));
        package_verb(app, &full)
    }

    #[test]
    fn overlay_fills_under_the_edition_table() {
        let edition = write_table("void", "shared\tvoid-shared\tdesktop\t\n");
        let overlay = write_table(
            "void",
            "obs-studio\tobs\tmedia\t\nshared\twrong-name\tmedia\t\nheroic\t-\tgaming\tHeroic is not packaged for Void.\n",
        );
        let (mut app, stdout, _) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &edition),
            ],
        );
        assert_eq!(
            verb(
                &mut app,
                &[
                    "--overlay",
                    &overlay,
                    "local",
                    "obs-studio",
                    "shared",
                    "plain"
                ]
            ),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "obs\nvoid-shared\nplain\n");

        stdout.clear();
        assert_eq!(
            verb(&mut app, &["--overlay", &overlay, "why", "heroic"]),
            EXIT_OK
        );
        assert_eq!(stdout.text(), "Heroic is not packaged for Void.\n");

        stdout.clear();
        assert_eq!(verb(&mut app, &["local", "obs-studio"]), EXIT_OK);
        assert_eq!(stdout.text(), "obs-studio\n");
    }

    #[test]
    fn overlay_from_environment_missing_and_malformed() {
        let edition = write_table("void", "");
        let overlay = write_table("void", "obs-studio\tobs\tmedia\t\n");
        let (mut app, stdout, _) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &edition),
                ("REDKU_HOST_PKG_OVERLAY", &overlay),
            ],
        );
        assert_eq!(verb(&mut app, &["local", "obs-studio"]), EXIT_OK);
        assert_eq!(stdout.text(), "obs\n");

        let gone_dir = temp_dir("overlay-gone");
        let gone = gone_dir.join("gone.tsv");
        let (mut app, stdout, stderr) = test_app(
            FakeRunner::new(),
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &edition),
                ("REDKU_HOST_PKG_OVERLAY", gone.to_str().unwrap()),
            ],
        );
        assert_eq!(verb(&mut app, &["local", "obs-studio"]), EXIT_OK);
        assert_eq!(stdout.text(), "obs-studio\n");
        assert!(stderr.text().contains("is missing"), "{}", stderr.text());

        let bad_dir = temp_dir("overlay-bad");
        let bad = bad_dir.join("bad.tsv");
        std::fs::write(&bad, "arch\tfedora\tlanes\tnotes\n").unwrap();
        assert_eq!(
            verb(
                &mut app,
                &["--overlay", bad.to_str().unwrap(), "local", "obs-studio"]
            ),
            EXIT_FAILURE
        );
        assert_eq!(verb(&mut app, &["--overlay"]), EXIT_USAGE);
    }

    #[test]
    fn xbps_status_and_install_enable_the_repositories_a_row_needs() {
        let edition = write_table("void", "firefox\tfirefox\tdesktop\t\n");
        let overlay = write_table(
            "void",
            "steam\tsteam libgcc-32bit\tgaming\trepo=nonfree,multilib\nobs-studio\tobs\tmedia\t\nheroic\t-\tgaming\tHeroic is not packaged for Void.\npair\tpart-a part-b\tgaming\t\n",
        );
        let installed = Rc::new(RefCell::new({
            let mut m = HashMap::new();
            m.insert("firefox".to_string(), true);
            m.insert("part-a".to_string(), true);
            m
        }));
        let remote = Rc::new(RefCell::new({
            let mut m = HashMap::new();
            for name in [
                "firefox",
                "obs",
                "part-a",
                "part-b",
                "void-repo-nonfree",
                "void-repo-multilib",
            ] {
                m.insert(name.to_string(), true);
            }
            m
        }));
        let runner = FakeRunner::new();
        {
            let installed = installed.clone();
            let remote = remote.clone();
            runner.set_answer(move |command: &crate::runner::Command| {
                let line = argv(command);
                if line == "xbps-query -l" {
                    let lines: Vec<String> = installed
                        .borrow()
                        .keys()
                        .map(|name| format!("ii {name}-1.0_1 desc"))
                        .collect();
                    return crate::runner::Result {
                        output: lines.join("\n") + "\n",
                        ..Default::default()
                    };
                }
                if command.name == "xbps-query"
                    && command.args.len() == 2
                    && command.args[0] == "-R"
                {
                    return if remote.borrow().contains_key(&command.args[1]) {
                        crate::runner::Result::default()
                    } else {
                        crate::runner::Result {
                            code: 2,
                            ..Default::default()
                        }
                    };
                }
                if command.name == "xbps-query" && command.args.len() == 1 {
                    return if installed.borrow().contains_key(&command.args[0]) {
                        crate::runner::Result::default()
                    } else {
                        crate::runner::Result {
                            code: 2,
                            ..Default::default()
                        }
                    };
                }
                crate::runner::Result::default()
            });
        }
        let runner_clone = runner.clone();
        let (mut app, stdout, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "xbps"),
                ("REDKU_HOST_PKG_TABLE", &edition),
            ],
        );
        assert_eq!(
            verb(
                &mut app,
                &[
                    "--overlay",
                    &overlay,
                    "status",
                    "steam",
                    "firefox",
                    "obs-studio",
                    "heroic",
                    "pair",
                    "nothing-here"
                ]
            ),
            EXIT_OK
        );
        let want = "steam\tavailable\trepo\t\nfirefox\tinstalled\trepo\t\nobs-studio\tavailable\trepo\t\nheroic\tunavailable\t\tHeroic is not packaged for Void.\npair\tavailable\trepo\t\nnothing-here\tunavailable\t\tNot in the Void repositories.\n";
        assert_eq!(stdout.text(), want);
        assert_eq!(
            verb(&mut app, &["--overlay", &overlay, "available", "steam"]),
            EXIT_OK
        );

        runner_clone.clear_commands();
        assert_eq!(
            verb(&mut app, &["--overlay", &overlay, "install", "steam"]),
            EXIT_OK
        );
        let transactions: Vec<String> = runner_clone
            .commands()
            .iter()
            .filter(|c| c.name == "xbps-install")
            .map(argv)
            .collect();
        assert_eq!(
            transactions.join(" | "),
            "xbps-install -Sy void-repo-nonfree void-repo-multilib | xbps-install -Sy steam libgcc-32bit"
        );

        installed
            .borrow_mut()
            .insert("void-repo-nonfree".to_string(), true);
        installed
            .borrow_mut()
            .insert("void-repo-multilib".to_string(), true);
        stdout.clear();
        assert_eq!(
            verb(&mut app, &["--overlay", &overlay, "status", "steam"]),
            EXIT_OK
        );
        assert_eq!(
            stdout.text(),
            "steam\tunavailable\t\tNot in the Void repositories.\n"
        );
    }

    #[test]
    fn dnf_status_batches_the_repository_query() {
        let edition = write_table("fedora", "");
        let overlay = write_table(
            "fedora",
            "obs-studio\tobs-studio\tmedia\t\nsteam\t-\tgaming\tSteam needs RPM Fusion, which Redku does not enable.\nprovided\tvirtual-name\tmedia\t\n",
        );
        let batches = Rc::new(RefCell::new(Vec::<String>::new()));
        let providers = Rc::new(RefCell::new(Vec::<String>::new()));
        let runner = FakeRunner::new();
        runner.path("dnf5", true);
        runner.path("rpm", true);
        {
            let batches = batches.clone();
            let providers = providers.clone();
            runner.set_answer(move |command: &crate::runner::Command| {
                let line = argv(command);
                if line == "rpm -qa --qf %{NAME}\n" {
                    return crate::runner::Result {
                        output: "bash\n".to_string(),
                        ..Default::default()
                    };
                }
                if command.name == "rpm" {
                    return crate::runner::Result {
                        code: 1,
                        ..Default::default()
                    };
                }
                if command.name == "dnf5" && line.contains("--whatprovides=") {
                    providers.borrow_mut().push(line.clone());
                    if line.contains("--whatprovides=virtual-name") {
                        return crate::runner::Result {
                            output: "real-provider\n".to_string(),
                            ..Default::default()
                        };
                    }
                    return crate::runner::Result::default();
                }
                if command.name == "dnf5" {
                    batches.borrow_mut().push(line.clone());
                    return crate::runner::Result {
                        output: "obs-studio\n\n".to_string(),
                        ..Default::default()
                    };
                }
                crate::runner::Result::default()
            });
        }
        let (mut app, stdout, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", &edition),
            ],
        );
        assert_eq!(
            verb(
                &mut app,
                &[
                    "--overlay",
                    &overlay,
                    "status",
                    "obs-studio",
                    "steam",
                    "bash",
                    "provided",
                    "missing"
                ]
            ),
            EXIT_OK
        );
        let want = "obs-studio\tavailable\trepo\t\nsteam\tunavailable\t\tSteam needs RPM Fusion, which Redku does not enable.\nbash\tinstalled\trepo\t\nprovided\tavailable\trepo\t\nmissing\tunavailable\t\tNot in the Fedora repositories.\n";
        assert_eq!(stdout.text(), want);
        let batches = batches.borrow();
        assert_eq!(batches.len(), 1);
        assert!(
            batches[0].ends_with("obs-studio virtual-name missing"),
            "{}",
            batches[0]
        );
        assert_eq!(providers.borrow().len(), 2);
    }

    #[test]
    fn dnf_status_matches_architecture_qualified_names() {
        let edition = write_table(
            "fedora",
            "lib32-mesa\tmesa-dri-drivers.i686 mesa-libGL.i686\toptional\t\nlib32-gamemode\tgamemode.i686\tgaming\t\n",
        );
        let runner = FakeRunner::new();
        runner.path("dnf5", true);
        runner.path("rpm", true);
        runner.set_answer(|command: &crate::runner::Command| {
            let line = argv(command);
            if line == "rpm -qa --qf %{NAME}\n" {
                return crate::runner::Result {
                    output: "mesa-dri-drivers\nmesa-libGL\n".to_string(),
                    ..Default::default()
                };
            }
            if line.starts_with("rpm -q --quiet ") {
                let name = line.strip_prefix("rpm -q --quiet ").unwrap();
                return if ["mesa-dri-drivers.i686", "mesa-libGL.i686"].contains(&name) {
                    crate::runner::Result::default()
                } else {
                    crate::runner::Result {
                        code: 1,
                        ..Default::default()
                    }
                };
            }
            if line.contains("--whatprovides") {
                return crate::runner::Result {
                    code: 1,
                    ..Default::default()
                };
            }
            if line == "dnf5 repoquery -y --available gamemode.i686 --qf %{name}\n" {
                return crate::runner::Result {
                    output: "gamemode\n".to_string(),
                    ..Default::default()
                };
            }
            if command.name == "dnf5" {
                return crate::runner::Result {
                    output: "gamemode\n".to_string(),
                    ..Default::default()
                };
            }
            crate::runner::Result {
                code: 1,
                ..Default::default()
            }
        });
        let (mut app, stdout, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_PKGMGR", "dnf"),
                ("REDKU_HOST_PKG_TABLE", &edition),
            ],
        );
        assert_eq!(
            verb(&mut app, &["status", "lib32-mesa", "lib32-gamemode"]),
            EXIT_OK
        );
        assert_eq!(
            stdout.text(),
            "lib32-mesa\tinstalled\trepo\t\nlib32-gamemode\tavailable\trepo\t\n"
        );
    }

    #[test]
    fn pacman_status_splits_repositories_from_the_aur() {
        let runner = FakeRunner::new();
        runner.set_answer(
            |command: &crate::runner::Command| match argv(command).as_str() {
                "pacman -Qq" => crate::runner::Result {
                    output: "steam\n".to_string(),
                    ..Default::default()
                },
                "pacman -Slq" => crate::runner::Result {
                    output: "steam\nlutris\n".to_string(),
                    ..Default::default()
                },
                _ => crate::runner::Result::default(),
            },
        );
        let (mut app, stdout, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(
            verb(
                &mut app,
                &["status", "steam", "lutris", "heroic-games-launcher-bin"]
            ),
            EXIT_OK
        );
        assert_eq!(
            stdout.text(),
            "steam\tinstalled\trepo\t\nlutris\tavailable\trepo\t\nheroic-games-launcher-bin\tavailable\taur\t\n"
        );
    }

    #[test]
    fn package_status_fails_when_the_manager_cannot_be_queried() {
        let runner = FakeRunner::new();
        runner.set_answer(|_: &crate::runner::Command| crate::runner::Result {
            code: 1,
            ..Default::default()
        });
        let (mut app, stdout, _) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        assert_eq!(verb(&mut app, &["status", "steam"]), EXIT_FAILURE);
        assert_eq!(stdout.text(), "");
    }
}
