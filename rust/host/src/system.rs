//! The `time` and `keymap` verbs, mirroring `ryoku/cli/internal/host/system.go`
//! (`Time`, `Keymap`, `setKeymap`, `writeKeymap`, `writeX11Keymap`,
//! `validZone`, `zoneNames`, `sortedZoneSet`, `sortedUnique`). The `time` verb
//! reads and sets the system timezone; the `keymap` verb sets the console and
//! login-screen keymap and, on `apply`, rebuilds the initramfs through the
//! initramfs verb.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

use crate::app::{command_exit, go_quote, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_FAILURE, EXIT_OK, EXIT_USAGE};

/// The console keymap name: one `[A-Za-z0-9_+.-]+` token, mirroring Go's
/// `keymapPattern`.
fn keymap_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[A-Za-z0-9_+.-]+$").unwrap())
}

/// An X11 layout: one token, or a comma-joined list of tokens with no empty
/// slot, mirroring Go's `layoutListPattern`.
fn layout_list_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[A-Za-z0-9_+.-]+(,[A-Za-z0-9_+.-]+)*$").unwrap())
}

/// X11 variants and xkb options: positional, comma-separated tokens with a
/// small safe alphabet, mirroring Go's `x11OptionPattern`.
fn x11_option_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"^[A-Za-z0-9_+.,:()-]*$").unwrap())
}

/// Whether a zoneinfo entry is excluded from the walked list: the reserved
/// top-level files plus the `.tab`/`.zi` data tables, mirroring Go's
/// `excludedZoneinfoFiles` and the suffix checks.
fn is_excluded_zoneinfo(name: &str) -> bool {
    matches!(
        name,
        "+VERSION" | "SECURITY" | "leapseconds" | "localtime" | "posixrules"
    ) || name.ends_with(".tab")
        || name.ends_with(".zi")
}

/// The `time` verb body, mirroring Go's `Time` (which receives the sub-args
/// `zones`/`zone`/`set-zone` without the verb name).
pub fn time(app: &mut App, args: &[String]) -> i32 {
    if args.len() == 1 && args[0] == "zones" {
        let init = match detect_init(app) {
            Ok(init) => init,
            Err(err) => return app.failf("%v", &[&err]),
        };
        let zones: Vec<String> = if init == InitSystem::Systemd {
            let result = app.query("timedatectl", &["list-timezones"]);
            if result.code != EXIT_OK {
                return EXIT_FAILURE;
            }
            sorted_unique(result.output.split_whitespace().map(String::from).collect())
        } else {
            match zone_names(app.zoneinfo_dir()) {
                Ok(zones) => zones,
                Err(err) => return app.failf("list time zones: %v", &[&err]),
            }
        };
        for zone in zones {
            app.write_stdout_line(&zone);
        }
        return EXIT_OK;
    }
    if args.len() == 1 && args[0] == "zone" {
        let init = match detect_init(app) {
            Ok(init) => init,
            Err(err) => return app.failf("%v", &[&err]),
        };
        if init == InitSystem::Systemd {
            return command_exit(&app.run("timedatectl", &["show", "-p", "Timezone", "--value"]));
        }
        let target = match std::fs::read_link(app.localtime_path()) {
            Ok(target) => target,
            Err(_) => return EXIT_FAILURE,
        };
        let resolved = if target.is_absolute() {
            target
        } else {
            let parent = Path::new(app.localtime_path())
                .parent()
                .unwrap_or_else(|| Path::new("/"));
            parent.join(&target)
        };
        // `filepath.Rel` semantics: the target must sit strictly inside the
        // zoneinfo tree; Go also accepts the tree root itself, which `Rel`
        // renders as ".".
        let zone = relative_path(app.zoneinfo_dir(), &resolved.to_string_lossy());
        if zone == ".." || zone.starts_with("../") {
            return EXIT_FAILURE;
        }
        app.write_stdout_line(&zone);
        return EXIT_OK;
    }
    if args.len() == 2 && args[0] == "set-zone" {
        let zone = args[1].as_str();
        let init = match detect_init(app) {
            Ok(init) => init,
            Err(err) => return app.failf("%v", &[&err]),
        };
        if init == InitSystem::Systemd {
            return command_exit(&app.run("timedatectl", &["set-timezone", zone]));
        }
        if !valid_zone(app.zoneinfo_dir(), zone) {
            return EXIT_USAGE;
        }
        if app.uid() != 0 {
            return command_exit(&app.run("pkexec", &["redku-host", "time", "set-zone", zone]));
        }
        let target = Path::new(app.zoneinfo_dir()).join(zone);
        match std::fs::remove_file(app.localtime_path()) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return EXIT_FAILURE,
        }
        if std::os::unix::fs::symlink(&target, app.localtime_path()).is_err() {
            return EXIT_FAILURE;
        }
        return EXIT_OK;
    }
    EXIT_USAGE
}

/// The `time` dispatch entry: strips the verb, exactly as Go's `Execute`
/// passes `args[1:]` to `Time`.
pub fn time_verb(app: &mut App, args: &[String]) -> i32 {
    time(app, &args[1..])
}

/// The `keymap` verb body, mirroring Go's `Keymap` (which receives
/// `set|apply` plus layout/variant/options without the verb name).
pub fn keymap(app: &mut App, args: &[String]) -> i32 {
    if args.len() < 2 || args.len() > 4 || (args[0] != "set" && args[0] != "apply") {
        return EXIT_USAGE;
    }
    let action = args[0].as_str();
    let layout = args[1].as_str();
    let variant = if args.len() > 2 { args[2].as_str() } else { "" };
    let options = if args.len() > 3 { args[3].as_str() } else { "" };
    if !layout_list_pattern().is_match(layout) {
        return EXIT_USAGE;
    }
    if action == "apply" && app.uid() != 0 {
        let mut pkexec: Vec<&str> = vec!["redku-host", "keymap"];
        pkexec.extend(args.iter().map(String::as_str));
        return command_exit(&app.run("pkexec", &pkexec));
    }
    let code = set_keymap(app, layout, variant, options, args);
    if code != EXIT_OK {
        return code;
    }
    if action == "apply" {
        return crate::initramfs::initramfs(app, &["rebuild".to_string()]);
    }
    EXIT_OK
}

/// The `keymap` dispatch entry: strips the verb, exactly as Go's `Execute`
/// passes `args[1:]` to `Keymap`.
pub fn keymap_verb(app: &mut App, args: &[String]) -> i32 {
    keymap(app, &args[1..])
}

/// Applies the detected backend's keymap write, mirroring Go's `setKeymap`.
/// `original` is the full sub-arg list (including `set`/`apply`) a pkexec
/// re-invocation must replay.
fn set_keymap(
    app: &mut App,
    layout: &str,
    variant: &str,
    options: &str,
    original: &[String],
) -> i32 {
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    if init == InitSystem::Systemd {
        return command_exit(&app.run(
            "localectl",
            &["set-x11-keymap", layout, "", variant, options],
        ));
    }
    if app.uid() != 0 {
        let mut pkexec: Vec<&str> = vec!["redku-host", "keymap"];
        pkexec.extend(original.iter().map(String::as_str));
        return command_exit(&app.run("pkexec", &pkexec));
    }
    let console = layout.split(',').next().unwrap_or("");
    if let Err(err) = write_keymap(app.rc_conf_path(), console) {
        return app.failf("set the console keymap: %v", &[&err]);
    }
    if let Err(err) = write_x11_keymap(app.x11_keymap_path(), layout, variant, options) {
        return app.failf("set the login screen keymap: %v", &[&err]);
    }
    EXIT_OK
}

/// Whether `zone` is a real, non-directory zone file under `root`, mirroring
/// Go's `validZone`.
fn valid_zone(root: &str, zone: &str) -> bool {
    if zone.is_empty() || zone.starts_with('/') || zone.contains("..") || zone.contains('\0') {
        return false;
    }
    match std::fs::metadata(Path::new(root).join(zone)) {
        Ok(info) => !info.is_dir(),
        Err(_) => false,
    }
}

/// The zone names under `root`: from `tzdata.zi` when present, else by walking
/// the tree for `TZif` files, mirroring Go's `zoneNames`.
fn zone_names(root: &str) -> Result<Vec<String>, String> {
    let tzdata = Path::new(root).join("tzdata.zi");
    if let Ok(data) = std::fs::read(&tzdata) {
        let mut zones: BTreeSet<String> = BTreeSet::new();
        for line in String::from_utf8_lossy(&data).lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() >= 2 && fields[0] == "Z" {
                zones.insert(fields[1].to_string());
            } else if fields.len() >= 3 && fields[0] == "L" {
                zones.insert(fields[2].to_string());
            }
        }
        if !zones.is_empty() {
            return Ok(zones.into_iter().collect());
        }
    }

    let mut zones: BTreeSet<String> = BTreeSet::new();
    walk_zone_dir(Path::new(root), Path::new(root), &mut zones)?;
    Ok(zones.into_iter().collect())
}

/// Recursively collects zone names from the `TZif` files under `dir`, skipping
/// the `posix`/`right` subtrees and the excluded entries, mirroring the
/// `filepath.WalkDir` callback in Go's `zoneNames`.
fn walk_zone_dir(root: &Path, dir: &Path, zones: &mut BTreeSet<String>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|err| err.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let relative = path.strip_prefix(root).map_err(|err| err.to_string())?;
        if entry.file_type().map_err(|err| err.to_string())?.is_dir() {
            if relative == Path::new("posix") || relative == Path::new("right") {
                continue;
            }
            walk_zone_dir(root, &path, zones)?;
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_excluded_zoneinfo(&name) {
            continue;
        }
        let mut file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(err) => return Err(err.to_string()),
        };
        let mut magic = [0u8; 4];
        if file.read_exact(&mut magic).is_err() {
            continue;
        }
        if &magic == b"TZif" {
            zones.insert(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

/// Deduplicates and sorts a list, mirroring Go's `sortedUnique` (which folds
/// into `sortedZoneSet`).
fn sorted_unique(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Rewrites the `KEYMAP=` entry in a runit `rc.conf`, mirroring Go's
/// `writeKeymap`.
fn write_keymap(path: &str, keymap: &str) -> Result<(), String> {
    if !keymap_pattern().is_match(keymap) {
        return Err(format!("invalid console keymap {}", go_quote(keymap)));
    }
    let mut lines: Vec<String> = match std::fs::read_to_string(path) {
        Ok(body) => body.split('\n').map(String::from).collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => vec![String::new()],
        Err(err) => return Err(err.to_string()),
    };
    let entry = format!("KEYMAP={}", go_quote(keymap));
    let mut found = false;
    for line in &mut lines {
        if line.trim().starts_with("KEYMAP=") {
            if !found {
                *line = entry.clone();
                found = true;
            } else {
                line.clear();
            }
        }
    }
    if !found {
        if lines.last().is_some_and(|line| line.is_empty()) {
            *lines.last_mut().expect("non-empty lines") = entry;
            lines.push(String::new());
        } else {
            lines.push(entry);
        }
    }
    std::fs::write(path, lines.join("\n")).map_err(|err| err.to_string())
}

/// Writes the login-screen X11 keyboard config, mirroring Go's
/// `writeX11Keymap`.
fn write_x11_keymap(path: &str, layout: &str, variant: &str, options: &str) -> Result<(), String> {
    if !x11_option_pattern().is_match(variant) || !x11_option_pattern().is_match(options) {
        return Err("invalid variant or options".to_string());
    }
    if let Some(parent) = Path::new(path).parent() {
        // Go's `os.MkdirAll(filepath.Dir(path))` maps a bare filename to
        // `MkdirAll(".")`, a no-op; Rust's `create_dir_all("")` would error,
        // so skip the empty parent the same way.
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
    }
    let body = format!(
        "Section \"InputClass\"\n    Identifier \"system-keyboard\"\n    MatchIsKeyboard \"on\"\n    Option \"XkbLayout\" {}\n    Option \"XkbVariant\" {}\n    Option \"XkbOptions\" {}\nEndSection\n",
        go_quote(layout),
        go_quote(variant),
        go_quote(options),
    );
    std::fs::write(path, body).map_err(|err| err.to_string())
}

/// Lexically normalizes a path like Go's `filepath.Clean`: collapses `//`,
/// drops `.`, and resolves `..` against the preceding component (or the root).
fn clean_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => continue,
            ".." => {
                if out.last().is_some_and(|c| *c != "..") {
                    out.pop();
                } else if !absolute {
                    out.push("..");
                }
            }
            component => out.push(component),
        }
    }
    let joined = out.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// The slash-form path of `target` relative to `base`, mirroring Go's
/// `filepath.Rel` on Unix: walk both up to their common ancestor, then emit
/// `..` for every remaining `base` component and the rest of `target`. The
/// empty result is `.`, exactly as `filepath.Rel(base, base)` returns `.`.
fn relative_path(base: &str, target: &str) -> String {
    let base = clean_path(base);
    let target = clean_path(target);
    let base: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    let target: Vec<&str> = target.split('/').filter(|part| !part.is_empty()).collect();
    let mut common = 0;
    while common < base.len() && common < target.len() && base[common] == target[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..base.len() {
        parts.push("..".to_string());
    }
    parts.extend(target[common..].iter().map(|part| (*part).to_string()));
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    #[test]
    fn time_set_zone_validates_and_writes() {
        let dir = temp_dir("time-set-zone");
        let zone_root = dir.join("zoneinfo");
        std::fs::create_dir_all(zone_root.join("Europe")).unwrap();
        let zone = zone_root.join("Europe").join("Paris");
        std::fs::write(&zone, b"TZif").unwrap();
        let localtime = dir.join("localtime");

        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_zoneinfo_dir(zone_root.to_string_lossy().into_owned());
        app.set_localtime_path(localtime.to_string_lossy().into_owned());
        app.set_uid(0);
        for invalid in [
            "../etc/passwd",
            "/Europe/Paris",
            "Europe/Missing",
            "Europe/../Paris",
        ] {
            assert_eq!(
                time(&mut app, &["set-zone".to_string(), invalid.to_string()]),
                EXIT_USAGE,
                "{invalid:?}"
            );
        }
        assert_eq!(
            time(
                &mut app,
                &["set-zone".to_string(), "Europe/Paris".to_string()]
            ),
            EXIT_OK
        );
        let target = std::fs::read_link(&localtime).unwrap();
        assert_eq!(target, zone, "target = {target:?}");
        assert_eq!(time(&mut app, &["zone".to_string()]), EXIT_OK);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_and_keymap_systemd_argv() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            time(
                &mut app,
                &["set-zone".to_string(), "Europe/Paris".to_string()]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[0]),
            "timedatectl set-timezone Europe/Paris"
        );
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "set".to_string(),
                    "de".to_string(),
                    "nodeadkeys".to_string(),
                    "ctrl:nocaps".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[1]),
            "localectl set-x11-keymap de  nodeadkeys ctrl:nocaps"
        );
    }

    #[test]
    fn keymap_apply_uses_host_initramfs_backend() {
        let runner = FakeRunner::new();
        runner.path("mkinitcpio", true);
        let (mut app, _, _) = test_app(
            runner.clone(),
            &[
                ("REDKU_HOST_INIT", "systemd"),
                ("REDKU_HOST_PKGMGR", "pacman"),
            ],
        );
        app.set_uid(0);
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "apply".to_string(),
                    "de".to_string(),
                    "nodeadkeys".to_string(),
                    "ctrl:nocaps".to_string(),
                ]
            ),
            EXIT_OK
        );
        let commands: Vec<String> = runner.commands().iter().map(argv).collect();
        assert_eq!(
            commands,
            vec![
                "localectl set-x11-keymap de  nodeadkeys ctrl:nocaps",
                "/usr/bin/mkinitcpio -P",
            ]
        );
    }

    #[test]
    fn keymap_apply_escalates_whole_transaction() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[]);
        app.set_uid(1000);
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "apply".to_string(),
                    "fr".to_string(),
                    "".to_string(),
                    "compose:ralt".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[0]),
            "pkexec redku-host keymap apply fr  compose:ralt"
        );
    }

    #[test]
    fn runit_keymap_writes_rc_conf_and_escalates() {
        let dir = temp_dir("runit-keymap");
        let rc = dir.join("rc.conf");
        std::fs::write(&rc, "KEYMAP=\"us\"\n").unwrap();
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_rc_conf_path(rc.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            keymap(&mut app, &["set".to_string(), "fr".to_string()]),
            EXIT_OK
        );
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "KEYMAP=\"fr\"\n");

        app.set_uid(1000);
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "set".to_string(),
                    "gb".to_string(),
                    "".to_string(),
                    "ctrl:nocaps".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[0]),
            "pkexec redku-host keymap set gb  ctrl:nocaps"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keymap_keeps_every_layout_on_systemd_and_only_first_on_runit() {
        let runner = FakeRunner::new();
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "set".to_string(),
                    "ir,us".to_string(),
                    ",winkeys".to_string(),
                    "grp:alt_shift_toggle".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[0]),
            "localectl set-x11-keymap ir,us  ,winkeys grp:alt_shift_toggle"
        );
        assert_eq!(
            keymap(&mut app, &["set".to_string(), "ir,,us".to_string()]),
            EXIT_USAGE
        );

        let dir = temp_dir("keymap-layout");
        let rc = dir.join("rc.conf");
        let x11 = dir.join("xorg.conf.d").join("00-keyboard.conf");
        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_rc_conf_path(rc.to_string_lossy().into_owned());
        app.set_x11_keymap_path(x11.to_string_lossy().into_owned());
        app.set_uid(0);
        assert_eq!(
            keymap(
                &mut app,
                &[
                    "set".to_string(),
                    "ir,us".to_string(),
                    ",winkeys".to_string(),
                    "grp:alt_shift_toggle".to_string(),
                ]
            ),
            EXIT_OK
        );
        assert_eq!(std::fs::read_to_string(&rc).unwrap(), "KEYMAP=\"ir\"\n");
        let body = std::fs::read_to_string(&x11).unwrap();
        for want in [
            "Option \"XkbLayout\" \"ir,us\"",
            "Option \"XkbVariant\" \",winkeys\"",
            "Option \"XkbOptions\" \"grp:alt_shift_toggle\"",
        ] {
            assert!(body.contains(want), "X11 config lacks {want}:\n{body}");
        }
        assert_ne!(
            keymap(
                &mut app,
                &[
                    "set".to_string(),
                    "ir".to_string(),
                    "".to_string(),
                    "x\" \"y".to_string()
                ]
            ),
            EXIT_OK
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_zones_uses_systemd_list() {
        let runner = FakeRunner::new();
        runner.result(Result {
            code: EXIT_OK,
            output: "Europe/Paris\nAmerica/New_York\nEurope/Paris\n".to_string(),
            ..Result::default()
        });
        let (mut app, stdout, _) = test_app(
            runner.clone(),
            &[
                ("REDKU_HOST_INIT", "systemd"),
                ("REDKU_HOST_PKGMGR", "pacman"),
            ],
        );
        assert_eq!(time(&mut app, &["zones".to_string()]), EXIT_OK);
        assert_eq!(stdout.text(), "America/New_York\nEurope/Paris\n");
        assert_eq!(argv(&runner.commands()[0]), "timedatectl list-timezones");
    }

    #[test]
    fn time_zones_reads_tzdata_on_runit() {
        let dir = temp_dir("time-zones-tzdata");
        let body = "# version 2026a\nZ Europe/Paris 0 - CET\nL Europe/Paris Europe/Monaco\nZ America/New_York -5:00 US E%sT\n";
        std::fs::write(dir.join("tzdata.zi"), body).unwrap();
        let (mut app, stdout, _) = test_app(
            FakeRunner::new(),
            &[("REDKU_HOST_INIT", "runit"), ("REDKU_HOST_PKGMGR", "xbps")],
        );
        app.set_zoneinfo_dir(dir.to_string_lossy().into_owned());
        assert_eq!(time(&mut app, &["zones".to_string()]), EXIT_OK);
        assert_eq!(
            stdout.text(),
            "America/New_York\nEurope/Monaco\nEurope/Paris\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_zones_falls_back_to_tzif_tree() {
        let dir = temp_dir("time-zones-tree");
        for name in [
            "Asia/Tokyo",
            "Etc/UTC",
            "posix/Europe/London",
            "right/Europe/London",
            "localtime",
            "zone.tab",
        ] {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "TZif fixture").unwrap();
        }
        std::fs::write(dir.join("README"), "not a zone").unwrap();
        let (mut app, stdout, _) = test_app(
            FakeRunner::new(),
            &[("REDKU_HOST_INIT", "runit"), ("REDKU_HOST_PKGMGR", "xbps")],
        );
        app.set_zoneinfo_dir(dir.to_string_lossy().into_owned());
        assert_eq!(time(&mut app, &["zones".to_string()]), EXIT_OK);
        assert_eq!(stdout.text(), "Asia/Tokyo\nEtc/UTC\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Keeps the clean_path helper exercised directly, since the production
    // `zone` readback only walks the absolute-target branch in tests.
    #[test]
    fn clean_path_resolves_dot_and_dotdot() {
        assert_eq!(
            clean_path("/etc/../usr/share/zoneinfo"),
            "/usr/share/zoneinfo"
        );
        assert_eq!(clean_path("a/../../b"), "../b");
        assert_eq!(clean_path("."), ".");
        assert_eq!(clean_path(""), ".");
    }

    // Locks the `filepath.Rel` shape the `zone` readback relies on: a path
    // inside the tree comes back slash-form, the tree root itself is `.`, and
    // anything outside comes back with a leading `..`.
    #[test]
    fn relative_path_matches_filepath_rel() {
        assert_eq!(
            relative_path("/usr/share/zoneinfo", "/usr/share/zoneinfo/Europe/Paris"),
            "Europe/Paris"
        );
        assert_eq!(
            relative_path("/usr/share/zoneinfo", "/usr/share/zoneinfo"),
            "."
        );
        assert_eq!(
            relative_path("/usr/share/zoneinfo", "/usr/share/zoneinfo/../zoneinfo"),
            "."
        );
        assert_eq!(relative_path("/usr/share/zoneinfo", "/usr/share"), "..");
        assert_eq!(
            relative_path("/usr/share/zoneinfo", "/usr/share/foo"),
            "../foo"
        );
    }
}
