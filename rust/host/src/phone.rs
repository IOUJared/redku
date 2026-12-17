//! Phone integration: enable/disable scrcpy and v4l2loopback for Android
//! phone mirroring, mirroring `ryoku/cli/internal/host/phone.go`.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;

use crate::app::App;
use crate::detect::{detect_package_manager, PackageManager};
use crate::dnf::{dnf_command, fedora_table};
use crate::exit::{EXIT_OK, EXIT_USAGE};
use crate::package::{package_verb, xbps_table};
use crate::table::translate_packages;

const PHONE_BASE_PACKAGES: &[&str] = &[
    "kdeconnect",
    "scrcpy",
    "android-tools",
    "python-gobject",
    "python-dbus",
    "avahi",
    "python-pillow",
    "v4l2loopback-dkms",
];

const PHONE_MODULES_LOAD: &str = "v4l2loopback\n";
const PHONE_MODPROBE: &str =
    "options v4l2loopback devices=1 video_nr=10 card_label=\"Redku Phone\" exclusive_caps=1\n";

#[derive(Serialize)]
struct PhoneStatus {
    manager: PackageManager,
    installed: bool,
    configured: bool,
    supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize)]
struct PhonePlan {
    manager: PackageManager,
    action: String,
    // Go marshals a nil []string as null; an empty translation stays nil
    // there, so empty means None here.
    packages: Option<Vec<String>>,
    commands: Vec<Vec<String>>,
    // BTreeMap: Go's json.Marshal sorts map keys.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    writes: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    removes: Vec<String>,
}

/// The `phone` verb. `args[0]` is the verb itself, so the subcommand is
/// `args[1]`, mirroring Go's `Execute` routing.
pub fn phone_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() != 2 {
        return EXIT_USAGE;
    }
    match args[1].as_str() {
        "status" => phone_status(app),
        "enable" => phone_enable(app),
        "disable" => phone_disable(app),
        "plan-enable" => phone_plan(app, "enable"),
        "plan-disable" => phone_plan(app, "disable"),
        _ => EXIT_USAGE,
    }
}

fn phone_legacy_config_paths(app: &App) -> Vec<String> {
    vec![
        Path::new(
            Path::new(app.phone_modules_load_path())
                .parent()
                .unwrap_or(Path::new("")),
        )
        .join("ryoku-phone.conf")
        .to_string_lossy()
        .into_owned(),
        Path::new(
            Path::new(app.phone_modprobe_path())
                .parent()
                .unwrap_or(Path::new("")),
        )
        .join("ryoku-phone.conf")
        .to_string_lossy()
        .into_owned(),
    ]
}

fn remove_phone_legacy_config(app: &App) -> Result<(), String> {
    for path in phone_legacy_config_paths(app) {
        if path == app.phone_modules_load_path() || path == app.phone_modprobe_path() {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove {path}: {e}")),
        }
    }
    Ok(())
}

fn phone_packages(app: &App, manager: PackageManager) -> Vec<String> {
    let mut packages: Vec<String> = PHONE_BASE_PACKAGES.iter().map(|s| s.to_string()).collect();
    if manager == PackageManager::Pacman {
        if let Ok(entries) = fs::read_dir(app.kernel_modules_dir()) {
            // Go's os.ReadDir returns entries sorted by name; match it so the
            // header order is deterministic, exactly as Go's phonePackages.
            let mut modules: Vec<_> = entries.flatten().collect();
            modules.sort_by_key(|e| e.file_name());
            for entry in modules {
                let pkgbase_path = entry.path().join("pkgbase");
                if let Ok(pkgbase) = fs::read_to_string(&pkgbase_path) {
                    let kernel = pkgbase.trim();
                    if kernel.starts_with("linux") && !kernel.contains([' ', '\t', '\r', '\n', '/'])
                    {
                        packages.push(format!("{kernel}-headers"));
                    }
                }
            }
        }
    } else {
        packages.push("linux-headers".to_string());
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in packages {
        if seen.insert(name.clone()) {
            out.push(name);
        }
    }
    out
}

fn phone_native_packages(
    app: &mut App,
    manager: PackageManager,
    packages: &[String],
) -> Result<Vec<String>, String> {
    if manager == PackageManager::Pacman {
        return Ok(packages.to_vec());
    }
    let table = if manager == PackageManager::DNF {
        fedora_table(app)?
    } else {
        xbps_table(app)?
    };
    let (native, unavailable) = translate_packages(&table, packages);
    if !unavailable.is_empty() {
        return Err(format!("unavailable: {}", unavailable.join(", ")));
    }
    Ok(native)
}

fn phone_package_installed(app: &mut App, manager: PackageManager, name: &str) -> bool {
    let native = match phone_native_packages(app, manager, &[name.to_string()]) {
        Ok(n) if !n.is_empty() => n,
        _ => return false,
    };
    for package_name in &native {
        let result = match manager {
            PackageManager::DNF => {
                app.probe("rpm", &["-q", "--whatprovides", "--quiet", package_name])
            }
            PackageManager::XBPS => app.probe("xbps-query", &["-e", package_name]),
            PackageManager::Pacman => app.probe("pacman", &["-Q", "--quiet", package_name]),
        };
        if result.code != 0 {
            return false;
        }
    }
    true
}

fn phone_scrcpy_compatible(app: &mut App) -> (bool, String) {
    let result = app.query("scrcpy", &["--version"]);
    if result.code != 0 {
        return (false, String::new());
    }
    for field in result.output.split_whitespace() {
        let field = field.trim_start_matches(['v', 'V']);
        if let Some(version) = parse_scrcpy_version(field) {
            return version;
        }
    }
    (false, result.output.trim().to_string())
}

/// Parses "<major>.<minor>..." like Go's `fmt.Sscanf(field, "%d.%d", ...)`,
/// returning Some((compatible, field)) on a successful parse.
fn parse_scrcpy_version(field: &str) -> Option<(bool, String)> {
    let (major_str, rest) = field.split_once('.')?;
    if major_str.is_empty() || !major_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let minor_digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if minor_digits.is_empty() {
        return None;
    }
    let major: i64 = major_str.parse().ok()?;
    let minor: i64 = minor_digits.parse().ok()?;
    Some((major > 2 || (major == 2 && minor >= 2), field.to_string()))
}

fn phone_status(app: &mut App) -> i32 {
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let packages = phone_packages(app, manager);
    let mut installed = true;
    for name in &packages {
        if !phone_package_installed(app, manager, name) {
            installed = false;
            break;
        }
        if name == "scrcpy" {
            let (compatible, _) = phone_scrcpy_compatible(app);
            if !compatible {
                installed = false;
                break;
            }
        }
    }
    let modules_ok = Path::new(app.phone_modules_load_path()).exists();
    let modprobe_ok = Path::new(app.phone_modprobe_path()).exists();
    let status = PhoneStatus {
        manager,
        installed,
        configured: modules_ok && modprobe_ok,
        supported: true,
        reason: None,
    };
    let body = match serde_json::to_string(&status) {
        Ok(b) => b,
        Err(err) => return app.failf("encode phone status: %v", &[&err]),
    };
    app.write_stdout_line(&body);
    EXIT_OK
}

fn phone_enable(app: &mut App) -> i32 {
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let packages = phone_packages(app, manager);
    let mut missing: Vec<String> = Vec::new();
    let mut install_packages: Vec<String> = Vec::new();
    for name in &packages {
        let present = phone_package_installed(app, manager, name);
        let mut needs_install = !present;
        if name == "scrcpy" && present {
            let (compatible, _) = phone_scrcpy_compatible(app);
            needs_install = !compatible;
        }
        if !needs_install {
            continue;
        }
        if !present {
            missing.push(name.clone());
        }
        install_packages.push(name.clone());
    }
    let mut touched: Vec<String> = vec![
        app.phone_state_path().to_string(),
        app.phone_modules_load_path().to_string(),
        app.phone_modprobe_path().to_string(),
    ];
    touched.extend(phone_legacy_config_paths(app));
    if manager == PackageManager::DNF {
        touched.extend(phone_copr_paths(app));
    }
    let before = match read_phone_files(&touched) {
        Ok(files) => files,
        Err(err) => return app.failf("read phone configuration: %v", &[&err]),
    };
    let mut installed = false;
    // phone_fail puts back every file this run touched and removes the
    // packages it installed, so a failed enable leaves the machine as
    // it found it. A package that will not go stays in the record, so
    // turning the phone off removes it.
    macro_rules! fail {
        ($cause:expr) => {
            phone_fail(app, $cause, &before, &missing, installed)
        };
    }
    if manager == PackageManager::DNF {
        if let Err(err) = write_phone_copr_files(app) {
            return fail!(format!("configure phone repositories: {err}"));
        }
    }
    if let Err(err) = write_phone_state(app, &missing) {
        return fail!(format!("record phone packages: {err}"));
    }
    if !install_packages.is_empty() {
        let mut pkg_args: Vec<String> = vec!["pkg".to_string(), "install".to_string()];
        pkg_args.extend(install_packages.iter().cloned());
        let code = package_verb(app, &pkg_args);
        if code != EXIT_OK {
            return fail!(format!("install phone packages: exit {code}"));
        }
        installed = true;
    }
    let (compatible, version) = phone_scrcpy_compatible(app);
    if !compatible {
        if version.is_empty() {
            return fail!("scrcpy 2.2 or newer is required".to_string());
        }
        return fail!(format!("scrcpy 2.2 or newer is required; found {version}"));
    }
    if let Err(err) = remove_phone_legacy_config(app) {
        return fail!(format!("remove legacy phone module config: {err}"));
    }
    if let Err(err) = write_phone_file(app.phone_modules_load_path(), PHONE_MODULES_LOAD) {
        return fail!(format!(
            "write {}: {err}",
            app.phone_modules_load_path().to_string()
        ));
    }
    if let Err(err) = write_phone_file(app.phone_modprobe_path(), PHONE_MODPROBE) {
        return fail!(format!(
            "write {}: {err}",
            app.phone_modprobe_path().to_string()
        ));
    }
    let result = app.run("modprobe", &["v4l2loopback"]);
    if result.code != 0 {
        return fail!(format!("load v4l2loopback: exit {}", result.code));
    }
    EXIT_OK
}

/// Undoes a failed enable: removes the packages this run installed
/// (a refusal keeps the state record that names them), then puts every
/// touched file back as it was.
fn phone_fail(
    app: &mut App,
    cause: String,
    before: &[PhoneFile],
    missing: &[String],
    installed: bool,
) -> i32 {
    let mut left: Vec<String> = Vec::new();
    let mut restore: &[PhoneFile] = before;
    if installed && !missing.is_empty() {
        let mut pkg_args: Vec<String> = vec!["pkg".to_string(), "remove".to_string()];
        pkg_args.extend(missing.iter().cloned());
        if package_verb(app, &pkg_args) != EXIT_OK {
            left.push(format!(
                "{} stay installed; turning the phone off removes them",
                missing.join(", ")
            ));
            // Keep the record that names them (state file is first).
            restore = &before[1..];
        }
    }
    for file in restore {
        if let Err(err) = file.restore() {
            left.push(err);
        }
    }
    if left.is_empty() {
        app.failf("%s; nothing was changed", &[&cause])
    } else {
        app.failf("%s; left behind: %s", &[&cause, &left.join("; ")])
    }
}

/// One file phone enable may write or remove, as it was before.
struct PhoneFile {
    path: String,
    body: String,
    exists: bool,
}

fn read_phone_files(paths: &[String]) -> Result<Vec<PhoneFile>, String> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        match fs::read_to_string(path) {
            Ok(body) => files.push(PhoneFile {
                path: path.clone(),
                body,
                exists: true,
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => files.push(PhoneFile {
                path: path.clone(),
                body: String::new(),
                exists: false,
            }),
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(files)
}

impl PhoneFile {
    fn restore(&self) -> Result<(), String> {
        let result = if self.exists {
            write_phone_file(&self.path, &self.body)
        } else {
            match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.to_string()),
            }
        };
        result.map_err(|err| format!("{} could not be put back: {err}", self.path))
    }
}

/// Removes the recorded packages before any configuration, so a
/// refused removal leaves the phone set up exactly as it was.
fn phone_disable(app: &mut App) -> i32 {
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let packages = match read_phone_state(app) {
        Ok(p) => p,
        Err(err) => return app.failf("read phone package record: %v", &[&err]),
    };
    let unloaded = app.run("modprobe", &["-r", "v4l2loopback"]).code == 0;
    if !packages.is_empty() {
        let mut pkg_args: Vec<String> = vec!["pkg".to_string(), "remove".to_string()];
        pkg_args.extend(packages.iter().cloned());
        let code = package_verb(app, &pkg_args);
        if code != EXIT_OK {
            if unloaded && app.run("modprobe", &["v4l2loopback"]).code != 0 {
                return app.failf(
                    "remove phone packages: exit %d; the phone stays set up, but its virtual camera is unloaded until the next restart",
                    &[&code],
                );
            }
            return app.failf(
                "remove phone packages: exit %d; the phone stays set up as before",
                &[&code],
            );
        }
    }
    let mut paths: Vec<String> = vec![
        app.phone_modules_load_path().to_string(),
        app.phone_modprobe_path().to_string(),
    ];
    paths.extend(phone_legacy_config_paths(app));
    paths.push(app.phone_state_path().to_string());
    if manager == PackageManager::DNF {
        paths.extend(phone_copr_paths(app));
    }
    for path in &paths {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return app.failf(
                    "the phone packages are removed, but %s could not be removed: %v",
                    &[path, &e.to_string()],
                );
            }
        }
    }
    EXIT_OK
}

fn phone_plan(app: &mut App, action: &str) -> i32 {
    let manager = match detect_package_manager(app) {
        Ok(m) => m,
        Err(err) => return app.failf("%v", &[&err]),
    };
    let mut packages = phone_packages(app, manager);
    if action == "disable" {
        if let Ok(recorded) = read_phone_state(app) {
            packages = recorded;
        }
    }
    let native = match phone_native_packages(app, manager, &packages) {
        Ok(n) => n,
        Err(err) => return app.failf("resolve phone package plan: %v", &[&err]),
    };
    let mut plan = PhonePlan {
        manager,
        action: action.to_string(),
        packages: if native.is_empty() {
            None
        } else {
            Some(native.clone())
        },
        commands: Vec::new(),
        writes: std::collections::BTreeMap::new(),
        removes: Vec::new(),
    };
    if action == "enable" {
        plan.writes.insert(
            app.phone_modules_load_path().to_string(),
            PHONE_MODULES_LOAD.to_string(),
        );
        plan.writes.insert(
            app.phone_modprobe_path().to_string(),
            PHONE_MODPROBE.to_string(),
        );
        plan.removes = phone_legacy_config_paths(app);
        if manager == PackageManager::DNF {
            for path in phone_copr_paths(app) {
                plan.commands.push(vec![
                    "install".to_string(),
                    "-Dm644".to_string(),
                    "<generated>".to_string(),
                    path,
                ]);
            }
        }
        if !native.is_empty() {
            plan.commands
                .push(phone_install_command(manager, &dnf_command(app), &native));
        }
        plan.commands
            .push(vec!["modprobe".to_string(), "v4l2loopback".to_string()]);
    } else {
        plan.removes = vec![
            app.phone_modules_load_path().to_string(),
            app.phone_modprobe_path().to_string(),
            app.phone_state_path().to_string(),
        ];
        plan.removes.extend(phone_legacy_config_paths(app));
        if manager == PackageManager::DNF {
            plan.removes.extend(phone_copr_paths(app));
        }
        plan.commands.push(vec![
            "modprobe".to_string(),
            "-r".to_string(),
            "v4l2loopback".to_string(),
        ]);
        if !native.is_empty() {
            plan.commands
                .push(phone_remove_command(manager, &dnf_command(app), &native));
        }
    }
    let body = match serde_json::to_string(&plan) {
        Ok(b) => b,
        Err(err) => return app.failf("encode phone plan: %v", &[&err]),
    };
    app.write_stdout_line(&body);
    EXIT_OK
}

fn phone_install_command(manager: PackageManager, dnf: &str, packages: &[String]) -> Vec<String> {
    match manager {
        PackageManager::DNF => {
            let mut cmd = vec![
                dnf.to_string(),
                "install".to_string(),
                "-y".to_string(),
                "--setopt=install_weak_deps=False".to_string(),
            ];
            cmd.extend(packages.iter().cloned());
            cmd
        }
        PackageManager::XBPS => {
            let mut cmd = vec!["xbps-install".to_string(), "-Sy".to_string()];
            cmd.extend(packages.iter().cloned());
            cmd
        }
        PackageManager::Pacman => {
            let mut cmd = vec![
                "pacman".to_string(),
                "-S".to_string(),
                "--needed".to_string(),
                "--noconfirm".to_string(),
            ];
            cmd.extend(packages.iter().cloned());
            cmd
        }
    }
}

fn phone_remove_command(manager: PackageManager, dnf: &str, packages: &[String]) -> Vec<String> {
    match manager {
        PackageManager::DNF => {
            let mut cmd = vec![
                dnf.to_string(),
                "remove".to_string(),
                "-y".to_string(),
                "--setopt=clean_requirements_on_remove=False".to_string(),
            ];
            cmd.extend(packages.iter().cloned());
            cmd
        }
        PackageManager::XBPS => {
            let mut cmd = vec!["xbps-remove".to_string(), "-y".to_string()];
            cmd.extend(packages.iter().cloned());
            cmd
        }
        PackageManager::Pacman => {
            let mut cmd = vec![
                "pacman".to_string(),
                "-R".to_string(),
                "--noconfirm".to_string(),
            ];
            cmd.extend(packages.iter().cloned());
            cmd
        }
    }
}

fn write_phone_file(path: &str, body: &str) -> Result<(), String> {
    let path_obj = Path::new(path);
    let dir = path_obj.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    // Atomic write via a temp file in the same directory, mirroring Go's
    // CreateTemp + Chmod(0644) + Rename.
    let tmp_path = {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        dir.join(format!(".ryoku-phone-{}-{}", std::process::id(), n))
    };
    let result = (|| -> Result<(), String> {
        fs::write(&tmp_path, body).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o644))
                .map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn write_phone_state(app: &App, packages: &[String]) -> Result<(), String> {
    let prior = read_phone_state(app)?;
    let mut seen = HashSet::new();
    for name in prior.iter().chain(packages.iter()) {
        seen.insert(name.clone());
    }
    let mut all: Vec<String> = seen.into_iter().collect();
    all.sort();
    let body = if all.is_empty() {
        String::new()
    } else {
        all.join("\n") + "\n"
    };
    write_phone_file(app.phone_state_path(), &body)
}

fn read_phone_state(app: &App) -> Result<Vec<String>, String> {
    let body = match fs::read_to_string(app.phone_state_path()) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut packages = Vec::new();
    for name in body.split_whitespace() {
        if name.contains(['/', '\\', '\0']) {
            return Err(format!("invalid package name {name:?}"));
        }
        packages.push(name.to_string());
    }
    Ok(packages)
}

fn phone_copr_paths(app: &App) -> Vec<String> {
    vec![
        Path::new(app.phone_copr_dir())
            .join("redku-copr-boobaa-scrcpy.repo")
            .to_string_lossy()
            .into_owned(),
        Path::new(app.phone_copr_dir())
            .join("redku-copr-kuya-carlo-v4l2loopback.repo")
            .to_string_lossy()
            .into_owned(),
    ]
}

fn write_phone_copr_files(app: &App) -> Result<(), String> {
    let repos: [(&str, &str, &str); 2] = [
        ("boobaa", "scrcpy", "scrcpy"),
        (
            "kuya-carlo",
            "v4l2loopback",
            "v4l2loopback v4l2loopback-dkms",
        ),
    ];
    for (owner, project, packages) in repos {
        let path = Path::new(app.phone_copr_dir())
            .join(format!("redku-copr-{owner}-{project}.repo"))
            .to_string_lossy()
            .into_owned();
        let body = format!(
            "[redku-copr-{owner}-{project}]\nname=Redku dependency: {owner}/{project}\nbaseurl=https://download.copr.fedorainfracloud.org/results/{owner}/{project}/fedora-$releasever-$basearch/\nenabled=1\ngpgcheck=1\nrepo_gpgcheck=0\ngpgkey=https://download.copr.fedorainfracloud.org/results/{owner}/{project}/pubkey.gpg\nincludepkgs={packages}\nskip_if_unavailable=1\n"
        );
        write_phone_file(&path, &body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;

    use serde::Deserialize;

    use super::*;
    use crate::exit::EXIT_OK;
    use crate::runner::{Command, Result};
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct PhonePlanOut {
        manager: String,
        action: String,
        // Go marshals a nil packages slice as null.
        packages: Option<Vec<String>>,
        commands: Vec<Vec<String>>,
        #[serde(default)]
        writes: HashMap<String, String>,
        #[serde(default)]
        removes: Vec<String>,
    }

    fn phone_kernel_modules(kernels: &[(&str, &str)]) -> PathBuf {
        let root = temp_dir("phone-kernels");
        for &(version, pkgbase) in kernels {
            let dir = root.join(version);
            fs::create_dir_all(&dir).unwrap();
            if !pkgbase.is_empty() {
                fs::write(dir.join("pkgbase"), format!("{pkgbase}\n")).unwrap();
            }
        }
        root
    }

    fn phone_package_table(edition: &str) -> PathBuf {
        let path = temp_dir("phone-table").join(format!("{edition}.tsv"));
        let header = format!("arch\t{edition}\tlanes\tnotes\n");
        let v4l2 = if edition == "fedora" {
            "v4l2-native v4l2-dkms-native"
        } else {
            "v4l2-native"
        };
        let rows = [
            "kdeconnect\tkde-native\toptional\t".to_string(),
            "scrcpy\tscrcpy-native\toptional\t".to_string(),
            "android-tools\tadb-native\toptional\t".to_string(),
            "python-gobject\tgobject-native\toptional\t".to_string(),
            "python-dbus\tdbus-native\toptional\t".to_string(),
            "avahi\tavahi-native\toptional\t".to_string(),
            "python-pillow\tpillow-native\toptional\t".to_string(),
            format!("v4l2loopback-dkms\t{v4l2}\toptional\t"),
            "linux-headers\theaders-a headers-b\toptional\t".to_string(),
        ];
        fs::write(&path, header + &rows.join("\n") + "\n").unwrap();
        path
    }

    fn decode_plan(body: &str) -> PhonePlanOut {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("decode plan {body:?}: {e}"))
    }

    #[test]
    fn pacman_kernel_headers() {
        struct Case {
            name: &'static str,
            kernels: &'static [(&'static str, &'static str)],
            headers: &'static [&'static str],
        }
        let cases = [
            Case {
                name: "cachyos with nvidia modules",
                kernels: &[
                    ("7.3.0-4-cachyos", "linux-cachyos"),
                    ("nvidia-open-7.3.0-4", ""),
                    ("zfs-7.3.0-4", ""),
                ],
                headers: &["linux-cachyos-headers"],
            },
            Case {
                name: "stock kernel",
                kernels: &[("7.2.11-arch1-1", "linux")],
                headers: &["linux-headers"],
            },
            Case {
                name: "two kernels",
                kernels: &[("6.12.1-1-lts", "linux-lts"), ("7.3.0-4-zen", "linux-zen")],
                headers: &["linux-lts-headers", "linux-zen-headers"],
            },
        ];
        let base = [
            "kdeconnect",
            "scrcpy",
            "android-tools",
            "python-gobject",
            "python-dbus",
            "avahi",
            "python-pillow",
            "v4l2loopback-dkms",
        ];
        for tc in &cases {
            let (mut app, stdout, stderr) =
                test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
            let kernels_dir = phone_kernel_modules(tc.kernels);
            app.set_kernel_modules_dir(kernels_dir.to_string_lossy().into_owned());
            assert_eq!(
                phone_verb(&mut app, &["phone".to_string(), "plan-enable".to_string()]),
                EXIT_OK,
                "{}: {}",
                tc.name,
                stderr.text()
            );
            let plan = decode_plan(&stdout.text());
            let mut want: Vec<String> = base.iter().map(|s| s.to_string()).collect();
            want.extend(tc.headers.iter().map(|s| s.to_string()));
            assert_eq!(plan.packages, Some(want), "{}", tc.name);
        }
    }

    #[test]
    fn enable_plans_exact_transaction_per_edition() {
        struct Case {
            name: &'static str,
            manager: &'static str,
            dnf5: bool,
            want_commands: Vec<Vec<String>>,
        }
        let cases = [
            Case {
                name: "arch",
                manager: "pacman",
                dnf5: false,
                want_commands: vec![
                    vec![
                        "pacman".into(),
                        "-S".into(),
                        "--needed".into(),
                        "--noconfirm".into(),
                        "kdeconnect".into(),
                        "scrcpy".into(),
                        "android-tools".into(),
                        "python-gobject".into(),
                        "python-dbus".into(),
                        "avahi".into(),
                        "python-pillow".into(),
                        "v4l2loopback-dkms".into(),
                        "linux-cachyos-headers".into(),
                    ],
                    vec!["modprobe".into(), "v4l2loopback".into()],
                ],
            },
            Case {
                name: "fedora",
                manager: "dnf",
                dnf5: true,
                want_commands: vec![
                    vec![
                        "install".into(),
                        "-Dm644".into(),
                        "<generated>".into(),
                        "COPR/redku-copr-boobaa-scrcpy.repo".into(),
                    ],
                    vec![
                        "install".into(),
                        "-Dm644".into(),
                        "<generated>".into(),
                        "COPR/redku-copr-kuya-carlo-v4l2loopback.repo".into(),
                    ],
                    vec![
                        "dnf5".into(),
                        "install".into(),
                        "-y".into(),
                        "--setopt=install_weak_deps=False".into(),
                        "kde-native".into(),
                        "scrcpy-native".into(),
                        "adb-native".into(),
                        "gobject-native".into(),
                        "dbus-native".into(),
                        "avahi-native".into(),
                        "pillow-native".into(),
                        "v4l2-native".into(),
                        "v4l2-dkms-native".into(),
                        "headers-a".into(),
                        "headers-b".into(),
                    ],
                    vec!["modprobe".into(), "v4l2loopback".into()],
                ],
            },
            Case {
                name: "void",
                manager: "xbps",
                dnf5: false,
                want_commands: vec![
                    vec![
                        "xbps-install".into(),
                        "-Sy".into(),
                        "kde-native".into(),
                        "scrcpy-native".into(),
                        "adb-native".into(),
                        "gobject-native".into(),
                        "dbus-native".into(),
                        "avahi-native".into(),
                        "pillow-native".into(),
                        "v4l2-native".into(),
                        "headers-a".into(),
                        "headers-b".into(),
                    ],
                    vec!["modprobe".into(), "v4l2loopback".into()],
                ],
            },
        ];
        for tc in &cases {
            let runner = FakeRunner::new();
            if tc.dnf5 {
                runner.path("dnf5", true);
            }
            let table_path;
            let mut env: Vec<(&str, &str)> = vec![("REDKU_HOST_PKGMGR", tc.manager)];
            let table_str;
            if tc.manager != "pacman" {
                table_path = phone_package_table(tc.name);
                table_str = table_path.to_string_lossy().into_owned();
                env.push((
                    "REDKU_HOST_PKG_TABLE",
                    Box::leak(table_str.into_boxed_str()),
                ));
            }
            let (mut app, stdout, stderr) = test_app(runner, &env);
            let kernels_dir =
                phone_kernel_modules(&[("7.3.0-4-cachyos", "linux-cachyos"), ("nvidia-open", "")]);
            app.set_kernel_modules_dir(kernels_dir.to_string_lossy().into_owned());
            app.set_phone_modules_load_path(
                "ETC/modules-load.d/phone-v4l2loopback.conf".to_string(),
            );
            app.set_phone_modprobe_path("ETC/modprobe.d/phone-v4l2loopback.conf".to_string());
            let state_path = temp_dir("phone-state").join("missing-state");
            app.set_phone_state_path(state_path.to_string_lossy().into_owned());
            app.set_phone_copr_dir("COPR".to_string());
            assert_eq!(
                phone_verb(&mut app, &["phone".to_string(), "plan-enable".to_string()]),
                EXIT_OK,
                "{}: {}",
                tc.name,
                stderr.text()
            );
            let plan = decode_plan(&stdout.text());
            assert_eq!(plan.commands, tc.want_commands, "{}", tc.name);
            assert_eq!(
                plan.writes
                    .get("ETC/modules-load.d/phone-v4l2loopback.conf")
                    .map(|s| s.as_str()),
                Some(PHONE_MODULES_LOAD),
                "{}",
                tc.name
            );
            assert_eq!(
                plan.writes
                    .get("ETC/modprobe.d/phone-v4l2loopback.conf")
                    .map(|s| s.as_str()),
                Some(PHONE_MODPROBE),
                "{}",
                tc.name
            );
            assert_eq!(
                plan.removes,
                vec![
                    "ETC/modules-load.d/ryoku-phone.conf".to_string(),
                    "ETC/modprobe.d/ryoku-phone.conf".to_string(),
                ],
                "{}",
                tc.name
            );
        }
    }

    #[test]
    fn disable_plan_without_install_record_removes_no_packages() {
        let runner = FakeRunner::new();
        runner.path("yay", true);
        let (mut app, stdout, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        let state_path = temp_dir("phone-disable").join("absent");
        app.set_phone_state_path(state_path.to_string_lossy().into_owned());
        app.set_phone_modules_load_path("ETC/modules-load.d/phone-v4l2loopback.conf".to_string());
        app.set_phone_modprobe_path("ETC/modprobe.d/phone-v4l2loopback.conf".to_string());
        assert_eq!(
            phone_verb(&mut app, &["phone".to_string(), "plan-disable".to_string()]),
            EXIT_OK,
            "{}",
            stderr.text()
        );
        let plan = decode_plan(&stdout.text());
        // No install record: Go's nil packages slice marshals as null.
        assert_eq!(plan.packages, None);
        assert_eq!(
            plan.commands,
            vec![vec![
                "modprobe".to_string(),
                "-r".to_string(),
                "v4l2loopback".to_string()
            ]]
        );
        assert_eq!(
            plan.removes,
            vec![
                "ETC/modules-load.d/phone-v4l2loopback.conf".to_string(),
                "ETC/modprobe.d/phone-v4l2loopback.conf".to_string(),
                state_path.to_string_lossy().into_owned(),
                "ETC/modules-load.d/ryoku-phone.conf".to_string(),
                "ETC/modprobe.d/ryoku-phone.conf".to_string(),
            ]
        );
    }

    #[test]
    fn package_state_preserves_preexisting_packages() {
        let root = temp_dir("phone-state-preserve");
        let state_path = root.join("phone-packages");
        fs::write(&state_path, "scrcpy\nkdeconnect\n").unwrap();

        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| match argv(command).as_str() {
            "scrcpy --version" => Result {
                code: 0,
                output: "scrcpy 3.3\n".to_string(),
                ..Result::default()
            },
            "pacman -Q --quiet android-tools" => Result {
                code: 1,
                output: String::new(),
                ..Result::default()
            },
            _ => Result::default(),
        });
        let (mut app, _, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        let root2 = temp_dir("phone-state-preserve2");
        app.set_phone_modules_load_path(
            root2
                .join("modules-load.d/phone-v4l2loopback.conf")
                .to_string_lossy()
                .into_owned(),
        );
        app.set_phone_modprobe_path(
            root2
                .join("modprobe.d/phone-v4l2loopback.conf")
                .to_string_lossy()
                .into_owned(),
        );
        app.set_phone_state_path(state_path.to_string_lossy().into_owned());
        app.set_kernel_modules_dir(phone_kernel_modules(&[]).to_string_lossy().into_owned());
        assert_eq!(
            phone_verb(&mut app, &["phone".to_string(), "enable".to_string()]),
            EXIT_OK,
            "{}",
            stderr.text()
        );
        let body = fs::read_to_string(&state_path).unwrap();
        assert_eq!(body, "android-tools\nkdeconnect\nscrcpy\n");
    }

    #[test]
    fn enable_migrates_legacy_config_and_preserves_package_record() {
        let root = temp_dir("phone-migrate");
        let modules_dir = root.join("modules-load.d");
        let modprobe_dir = root.join("modprobe.d");
        fs::create_dir_all(&modules_dir).unwrap();
        fs::create_dir_all(&modprobe_dir).unwrap();
        let legacy_modules = modules_dir.join("ryoku-phone.conf");
        let legacy_modprobe = modprobe_dir.join("ryoku-phone.conf");
        fs::write(&legacy_modules, PHONE_MODULES_LOAD).unwrap();
        fs::write(&legacy_modprobe, PHONE_MODPROBE).unwrap();
        let state_path = root.join("phone-packages");
        fs::write(&state_path, "scrcpy\nkdeconnect\n").unwrap();

        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| match argv(command).as_str() {
            "scrcpy --version" => Result {
                code: 0,
                output: "scrcpy 3.3\n".to_string(),
                ..Result::default()
            },
            "pacman -Q --quiet android-tools" => Result {
                code: 1,
                output: String::new(),
                ..Result::default()
            },
            _ => Result::default(),
        });
        let (mut app, _, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_phone_modules_load_path(
            modules_dir
                .join("phone-v4l2loopback.conf")
                .to_string_lossy()
                .into_owned(),
        );
        app.set_phone_modprobe_path(
            modprobe_dir
                .join("phone-v4l2loopback.conf")
                .to_string_lossy()
                .into_owned(),
        );
        app.set_phone_state_path(state_path.to_string_lossy().into_owned());
        app.set_kernel_modules_dir(phone_kernel_modules(&[]).to_string_lossy().into_owned());

        assert_eq!(
            phone_verb(&mut app, &["phone".to_string(), "enable".to_string()]),
            EXIT_OK,
            "{}",
            stderr.text()
        );
        assert!(
            !legacy_modules.exists(),
            "legacy modules config still exists"
        );
        assert!(
            !legacy_modprobe.exists(),
            "legacy modprobe config still exists"
        );
        assert_eq!(
            fs::read_to_string(modules_dir.join("phone-v4l2loopback.conf")).unwrap(),
            PHONE_MODULES_LOAD
        );
        assert_eq!(
            fs::read_to_string(modprobe_dir.join("phone-v4l2loopback.conf")).unwrap(),
            PHONE_MODPROBE
        );
        assert_eq!(
            fs::read_to_string(&state_path).unwrap(),
            "android-tools\nkdeconnect\nscrcpy\n"
        );
    }

    #[test]
    fn failed_enable_restores_only_what_it_touched() {
        let root = temp_dir("phone-enable-rollback");
        let modules_dir = root.join("modules-load.d");
        let modprobe_dir = root.join("modprobe.d");
        fs::create_dir_all(&modules_dir).unwrap();
        fs::create_dir_all(&modprobe_dir).unwrap();
        let modules = modules_dir.join("phone-v4l2loopback.conf");
        let modprobe = modprobe_dir.join("phone-v4l2loopback.conf");
        fs::write(&modules, "OLD-MODULES\n").unwrap();
        // An earlier setup's record: must survive someone else's failure.
        let state_path = root.join("phone-packages");
        fs::write(&state_path, "scrcpy\nkdeconnect\n").unwrap();

        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| match argv(command).as_str() {
            "scrcpy --version" => Result {
                code: 0,
                output: "scrcpy 3.3\n".to_string(),
                ..Result::default()
            },
            "modprobe v4l2loopback" => Result {
                code: 1,
                ..Result::default()
            },
            _ => Result::default(),
        });
        let (mut app, _, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_phone_modules_load_path(modules.to_string_lossy().into_owned());
        app.set_phone_modprobe_path(modprobe.to_string_lossy().into_owned());
        app.set_phone_state_path(state_path.to_string_lossy().into_owned());
        app.set_kernel_modules_dir(phone_kernel_modules(&[]).to_string_lossy().into_owned());

        let code = phone_verb(&mut app, &["phone".to_string(), "enable".to_string()]);
        assert_ne!(code, EXIT_OK, "{}", stderr.text());
        assert!(
            stderr.text().contains("nothing was changed"),
            "{}",
            stderr.text()
        );
        assert_eq!(fs::read_to_string(&modules).unwrap(), "OLD-MODULES\n");
        assert!(!modprobe.exists(), "failed enable left its modprobe file");
        assert_eq!(
            fs::read_to_string(&state_path).unwrap(),
            "scrcpy\nkdeconnect\n",
            "failed enable rewrote an earlier setup's package record"
        );
    }

    #[test]
    fn disable_refused_package_removal_keeps_the_setup() {
        let root = temp_dir("phone-disable-refused");
        let modules_dir = root.join("modules-load.d");
        let modprobe_dir = root.join("modprobe.d");
        let modules = modules_dir.join("phone-v4l2loopback.conf");
        let modprobe = modprobe_dir.join("phone-v4l2loopback.conf");
        fs::create_dir_all(&modules_dir).unwrap();
        fs::create_dir_all(&modprobe_dir).unwrap();
        fs::write(&modules, "phone\n").unwrap();
        fs::write(&modprobe, "phone\n").unwrap();
        let state_path = root.join("phone-packages");
        fs::write(&state_path, "scrcpy\n").unwrap();

        let runner = FakeRunner::new();
        runner.set_answer(|command: &Command| {
            if argv(command).starts_with("pacman -R") {
                Result {
                    code: 1,
                    ..Result::default()
                }
            } else {
                Result::default()
            }
        });
        let (mut app, _, stderr) = test_app(runner, &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_phone_modules_load_path(modules.to_string_lossy().into_owned());
        app.set_phone_modprobe_path(modprobe.to_string_lossy().into_owned());
        app.set_phone_state_path(state_path.to_string_lossy().into_owned());

        let code = phone_verb(&mut app, &["phone".to_string(), "disable".to_string()]);
        assert_ne!(code, EXIT_OK, "{}", stderr.text());
        assert!(
            stderr.text().contains("stays set up as before"),
            "{}",
            stderr.text()
        );
        assert!(modules.exists(), "refused removal took the modules config");
        assert!(
            modprobe.exists(),
            "refused removal took the modprobe config"
        );
        assert!(state_path.exists(), "refused removal took the record");
    }

    #[test]
    fn disable_removes_current_and_legacy_config() {
        let root = temp_dir("phone-disable-config");
        let modules_dir = root.join("modules-load.d");
        let modprobe_dir = root.join("modprobe.d");
        let paths = [
            modules_dir.join("phone-v4l2loopback.conf"),
            modprobe_dir.join("phone-v4l2loopback.conf"),
            modules_dir.join("ryoku-phone.conf"),
            modprobe_dir.join("ryoku-phone.conf"),
        ];
        for path in &paths {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "phone\n").unwrap();
        }

        let (mut app, _, stderr) = test_app(FakeRunner::new(), &[("REDKU_HOST_PKGMGR", "pacman")]);
        app.set_phone_modules_load_path(paths[0].to_string_lossy().into_owned());
        app.set_phone_modprobe_path(paths[1].to_string_lossy().into_owned());
        app.set_phone_state_path(root.join("missing-state").to_string_lossy().into_owned());
        assert_eq!(
            phone_verb(&mut app, &["phone".to_string(), "disable".to_string()]),
            EXIT_OK,
            "{}",
            stderr.text()
        );
        for path in &paths {
            assert!(
                !path.exists(),
                "phone config {} still exists",
                path.display()
            );
        }
    }
}
