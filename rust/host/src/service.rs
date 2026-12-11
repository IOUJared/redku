//! The `svc` verb: service control on systemd and runit, failed-service
//! detection, and systemd property reads, mirroring
//! `ryoku/cli/internal/host/service.go`. Reconcile lives in
//! `service_manifest.rs`; `svc env` lives in `environment.rs`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::app::{command_exit, go_quote, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_ABSENT, EXIT_FAILURE, EXIT_FALSE, EXIT_NOT_PROVIDED, EXIT_OK, EXIT_USAGE};
use crate::service_manifest::go_io_error;

const SERVICE_VERBS: [&str; 14] = [
    "start",
    "stop",
    "restart",
    "try-restart",
    "reload",
    "is-active",
    "is-enabled",
    "is-failed",
    "enable",
    "disable",
    "kill",
    "reset-failed",
    "daemon-reload",
    "failed",
];

pub(crate) const RUNIT_USER_DISABLED_MARKER: &str = ".redku-disabled";

const RUNIT_TAI64_OFFSET: u64 = 0x4000_0000_0000_000a;
const RUNIT_RESTART_WINDOW_NANOS: i128 = 10_000_000_000;
const RUNIT_SAMPLE_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceFailure {
    pub scope: String,
    pub name: String,
}

struct RunitServiceSource {
    scope: String,
    dir: String,
}

#[derive(Clone)]
struct RunitSuperviseState {
    running: bool,
    down: bool,
    want_up: bool,
    changed: [u8; 12],
    change_nanos: i128,
}

struct RunitRestartCandidate {
    failure: ServiceFailure,
    path: String,
    state: RunitSuperviseState,
}

pub fn svc_verb(app: &mut App, args: &[String]) -> i32 {
    let mut args = &args[1..];
    if args.len() >= 2 && args[0] == "reconcile" {
        let check_only = args.len() == 3 && args[2] == "--check";
        if (args.len() != 2 && !check_only) || (args[1] != "--user" && args[1] != "--system") {
            return EXIT_USAGE;
        }
        return crate::service_manifest::service_reconcile(app, &args[1], check_only);
    }
    let mut user = true;
    while !args.is_empty() && (args[0] == "--user" || args[0] == "--system") {
        user = args[0] == "--user";
        args = &args[1..];
    }
    if args.is_empty() {
        return EXIT_USAGE;
    }
    let verb = args[0].as_str();
    args = &args[1..];
    if verb == "env" {
        return crate::environment::service_env(app, args);
    }
    if !SERVICE_VERBS.contains(&verb) {
        return EXIT_USAGE;
    }
    let mut now = false;
    if !args.is_empty() && args[0] == "--now" {
        now = true;
        args = &args[1..];
    }
    if verb == "failed" || verb == "daemon-reload" {
        if now || !args.is_empty() {
            return EXIT_USAGE;
        }
    } else if args.is_empty() {
        return EXIT_USAGE;
    }
    let init = match detect_init(app) {
        Ok(i) => i,
        Err(err) => return app.failf("%v", &[&err]),
    };
    if init == InitSystem::Systemd {
        if verb == "failed" {
            return EXIT_NOT_PROVIDED;
        }
        return systemd_service(app, user, verb, now, args);
    }
    if verb == "failed" {
        let scope = if user { "--user" } else { "--system" };
        match failed_services_for(app, scope) {
            Ok(failures) => {
                for failure in failures {
                    app.write_stdout_line(&failure.name);
                }
                return EXIT_OK;
            }
            Err(err) => return app.failf("%v", &[&err]),
        }
    }
    runit_service(app, user, verb, now, args)
}

pub(crate) fn systemd_scope_args(app: &App, user: bool, args: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if user {
        if app.uid() == 0 {
            let target = app.getenv("SUDO_USER");
            if !target.is_empty() && target != "root" {
                out.push(format!("--machine={target}@.host"));
            }
        }
        out.push("--user".to_string());
    }
    out.extend(args.iter().map(|s| s.to_string()));
    out
}

/// Reads one systemd unit property. Mirrors Go's `ServiceProperty`.
pub fn service_property(
    app: &mut App,
    scope: &str,
    unit: &str,
    property: &str,
) -> Result<String, String> {
    let user = match scope {
        "--system" => false,
        "--user" => true,
        other => return Err(format!("invalid service scope {}", go_quote(other))),
    };
    let init = detect_init(app)?;
    if init != InitSystem::Systemd {
        return Err(format!(
            "service properties are unavailable with {}",
            init.as_str()
        ));
    }
    let args = systemd_scope_args(
        app,
        user,
        &["show", "-p", property, "--value", &unit_name(unit)],
    );
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let result = app.query("systemctl", &refs);
    if result.code != 0 {
        return Err(format!(
            "read {property} for {unit}: systemctl exited {}",
            result.code
        ));
    }
    Ok(result.output.trim().to_string())
}

/// Lists failed services for a scope. Mirrors Go's `FailedServicesFor`.
pub fn failed_services_for(app: &mut App, scope: &str) -> Result<Vec<ServiceFailure>, String> {
    let (user, dir) = match scope {
        "--system" => (false, app.system_live_dir().to_string()),
        "--user" => (true, app.user_service_dir()),
        other => return Err(format!("invalid service scope {}", go_quote(other))),
    };
    let init = detect_init(app)?;
    if init == InitSystem::Systemd {
        let args = systemd_scope_args(app, user, &["--failed", "--no-legend", "--plain"]);
        let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let result = app.query("systemctl", &refs);
        if result.code != 0 {
            return Err(format!(
                "list failed {} services: systemctl exited {}",
                scope.trim_start_matches("--"),
                result.code
            ));
        }
        let mut failed = Vec::new();
        for line in result.output.split('\n') {
            if let Some(first) = line.split_whitespace().next() {
                failed.push(ServiceFailure {
                    scope: scope.to_string(),
                    name: first.to_string(),
                });
            }
        }
        return Ok(failed);
    }
    runit_failed_services_in(
        &[RunitServiceSource {
            scope: scope.to_string(),
            dir,
        }],
        now_nanos(),
        &|| std::thread::sleep(RUNIT_SAMPLE_DELAY),
    )
}

fn now_nanos() -> i128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

fn runit_failed_services_in(
    sources: &[RunitServiceSource],
    observed_at: i128,
    sleep: &dyn Fn(),
) -> Result<Vec<ServiceFailure>, String> {
    let mut failed: Vec<ServiceFailure> = Vec::new();
    let mut candidates: Vec<RunitRestartCandidate> = Vec::new();
    for source in sources {
        let entries = match std::fs::read_dir(&source.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "read service directory {}: {}",
                    source.dir,
                    go_io_error("open", &source.dir, &e)
                ))
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => return Err(go_io_error("read", &source.dir, &e)),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let path_s = path.to_string_lossy().into_owned();
            let info = match std::fs::metadata(&path) {
                Ok(i) => i,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(format!(
                        "inspect service {}: {}",
                        path_s,
                        go_io_error("stat", &path_s, &e)
                    ))
                }
            };
            if !info.is_dir() {
                continue;
            }
            if source.scope == "--user" {
                let marker = path.join(RUNIT_USER_DISABLED_MARKER);
                if file_exists(&marker) {
                    continue;
                }
                if let Err(e) = std::fs::metadata(&marker) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(format!(
                            "inspect service {}: {}",
                            path_s,
                            go_io_error("stat", &path_s, &e)
                        ));
                    }
                }
            }
            let state = match read_runit_supervise_state(&path) {
                Ok(s) => s,
                Err(err) => {
                    if err == NOT_FOUND_MARKER && file_exists(&path.join("down")) {
                        continue;
                    }
                    return Err(format!("read supervise state for {path_s}: {err}"));
                }
            };
            if !state.want_up {
                continue;
            }
            let failure = ServiceFailure {
                scope: source.scope.clone(),
                name: name.clone(),
            };
            if state.down {
                failed.push(failure);
                continue;
            }
            if !state.running {
                continue;
            }
            let age = observed_at - state.change_nanos;
            if (-1_000_000_000..=RUNIT_RESTART_WINDOW_NANOS).contains(&age) {
                candidates.push(RunitRestartCandidate {
                    failure,
                    path: path_s,
                    state,
                });
            }
        }
    }
    if candidates.is_empty() {
        return Ok(failed);
    }
    sleep();
    for candidate in candidates {
        let state = match read_runit_supervise_state(Path::new(&candidate.path)) {
            Ok(s) => s,
            Err(err) => {
                if err == NOT_FOUND_MARKER {
                    continue;
                }
                return Err(format!(
                    "resample supervise state for {}: {err}",
                    candidate.path
                ));
            }
        };
        if !state.want_up {
            continue;
        }
        if state.down || (state.running && state.changed != candidate.state.changed) {
            failed.push(candidate.failure);
        }
    }
    Ok(failed)
}

const NOT_FOUND_MARKER: &str = "\u{1}not-found";

fn read_runit_supervise_state(path: &Path) -> Result<RunitSuperviseState, String> {
    let status_path = path.join("supervise").join("status");
    let status = std::fs::read(&status_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            NOT_FOUND_MARKER.to_string()
        } else {
            go_io_error("open", &status_path.to_string_lossy(), &e)
        }
    })?;
    if status.len() < 20 {
        return Err("short supervise/status".to_string());
    }
    let mut changed = [0u8; 12];
    changed.copy_from_slice(&status[..12]);
    let seconds = u64::from_be_bytes(status[..8].try_into().unwrap());
    let nanoseconds = u32::from_be_bytes(status[8..12].try_into().unwrap());
    if seconds < RUNIT_TAI64_OFFSET || nanoseconds >= 1_000_000_000 {
        return Err("invalid supervise timestamp".to_string());
    }
    let want_up = match status[17] {
        b'u' => true,
        b'd' => false,
        _ => return Err("invalid supervise want state".to_string()),
    };
    let (running, down) = match status[19] {
        0 => (false, true),
        1 => (true, false),
        2 => (false, false),
        _ => return Err("invalid supervise service state".to_string()),
    };
    Ok(RunitSuperviseState {
        running,
        down,
        want_up,
        changed,
        change_nanos: ((seconds - RUNIT_TAI64_OFFSET) as i128) * 1_000_000_000
            + nanoseconds as i128,
    })
}

pub(crate) fn file_exists(path: &Path) -> bool {
    path.exists()
}

pub(crate) fn is_dir(path: &Path) -> bool {
    path.is_dir()
}

pub(crate) fn is_supervised(path: &Path) -> bool {
    if !is_dir(path) {
        return false;
    }
    let stat = path.join("supervise").join("stat");
    std::fs::metadata(&stat)
        .map(|i| !i.is_dir())
        .unwrap_or(false)
}

pub(crate) fn ensure_link(target: &str, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| go_io_error("mkdir", &parent.to_string_lossy(), &e))?;
    }
    if let Ok(existing) = std::fs::read_link(path) {
        if existing.to_string_lossy() == target {
            return Ok(());
        }
    }
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(go_io_error("remove", &path.to_string_lossy(), &e)),
    }
    std::os::unix::fs::symlink(target, path)
        .map_err(|e| go_io_error(&format!("symlink {target}"), &path.to_string_lossy(), &e))
}

pub(crate) fn exact_link(target: &str, path: &Path) -> bool {
    std::fs::read_link(path)
        .map(|current| current.to_string_lossy() == target)
        .unwrap_or(false)
}

fn unit_name(name: &str) -> String {
    if name.contains('.') {
        name.to_string()
    } else {
        format!("{name}.service")
    }
}

fn runit_name(name: &str) -> String {
    let base = name.split('.').next().unwrap_or(name);
    if base == "bluetooth" {
        "bluetoothd".to_string()
    } else {
        base.to_string()
    }
}

fn systemd_service(app: &mut App, user: bool, verb: &str, now: bool, names: &[String]) -> i32 {
    let mut args: Vec<String> = vec![verb.to_string()];
    if now {
        args.push("--now".to_string());
    }
    if verb == "is-active" || verb == "is-enabled" || verb == "is-failed" {
        args.push("--quiet".to_string());
    }
    for name in names {
        args.push(unit_name(name));
    }
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let full = systemd_scope_args(app, user, &refs);
    let full_refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
    let result = app.run("systemctl", &full_refs);
    if result.code == 0 {
        return EXIT_OK;
    }
    if result.code == 4 || result.code == 5 {
        return EXIT_ABSENT;
    }
    if verb == "is-active" && result.code == 3 {
        return EXIT_FALSE;
    }
    if verb == "is-enabled" && result.code == 1 {
        return EXIT_FALSE;
    }
    if verb == "is-failed" && (result.code == 1 || result.code == 3) {
        return EXIT_FALSE;
    }
    EXIT_FAILURE
}

fn runit_service(app: &mut App, user: bool, verb: &str, now: bool, names: &[String]) -> i32 {
    if verb == "daemon-reload" || verb == "reset-failed" {
        return EXIT_OK;
    }
    for original in names {
        let name = runit_name(original);
        if user {
            let path = Path::new(&app.user_service_dir()).join(&name);
            if !is_dir(&path) || !is_supervised(&path) {
                return EXIT_ABSENT;
            }
            let code = runit_user_one(app, &path, verb, now);
            if code != EXIT_OK {
                return code;
            }
            continue;
        }
        let definition = Path::new(app.system_service_dir()).join(&name);
        if !is_dir(&definition) {
            return EXIT_ABSENT;
        }
        let code = runit_system_one(app, &name, &definition, verb, now);
        if code != EXIT_OK {
            return code;
        }
    }
    EXIT_OK
}

fn runit_status(app: &mut App, path: &Path) -> (bool, i32) {
    let result = app.query("sv", &["status", &path.to_string_lossy()]);
    if result.code != 0 {
        return (false, EXIT_ABSENT);
    }
    (result.output.starts_with("run:"), EXIT_OK)
}

fn sv_command(verb: &str) -> Option<&'static str> {
    match verb {
        "start" => Some("up"),
        "stop" => Some("down"),
        "restart" => Some("restart"),
        "reload" => Some("hup"),
        "kill" => Some("kill"),
        _ => None,
    }
}

fn runit_user_one(app: &mut App, path: &Path, verb: &str, now: bool) -> i32 {
    match verb {
        "is-active" => {
            let (running, code) = runit_status(app, path);
            if code != EXIT_OK {
                return code;
            }
            if !running {
                return EXIT_FALSE;
            }
            return EXIT_OK;
        }
        "is-enabled" => {
            if file_exists(&path.join(RUNIT_USER_DISABLED_MARKER)) {
                return EXIT_FALSE;
            }
            return EXIT_OK;
        }
        "enable" => {
            for name in [RUNIT_USER_DISABLED_MARKER, "down"] {
                match std::fs::remove_file(path.join(name)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return EXIT_FAILURE,
                }
            }
            if !now {
                return EXIT_OK;
            }
            let result = app.run("sv", &["up", &path.to_string_lossy()]);
            return command_exit(&result);
        }
        "disable" => {
            if std::fs::write(path.join("down"), "").is_err() {
                return EXIT_FAILURE;
            }
            if std::fs::write(path.join(RUNIT_USER_DISABLED_MARKER), "").is_err() {
                return EXIT_FAILURE;
            }
            if !now {
                return EXIT_OK;
            }
            let result = app.run("sv", &["down", &path.to_string_lossy()]);
            return command_exit(&result);
        }
        "try-restart" => {
            let (running, code) = runit_status(app, path);
            if code != EXIT_OK {
                return code;
            }
            if !running {
                return EXIT_OK;
            }
            let result = app.run("sv", &["restart", &path.to_string_lossy()]);
            return command_exit(&result);
        }
        _ => {}
    }
    match sv_command(verb) {
        Some(command) => {
            let result = app.run("sv", &[command, &path.to_string_lossy()]);
            command_exit(&result)
        }
        None => EXIT_USAGE,
    }
}

fn runit_system_one(app: &mut App, name: &str, definition: &Path, verb: &str, now: bool) -> i32 {
    let definition_s = definition.to_string_lossy().into_owned();
    let boot = Path::new(app.system_boot_dir()).join(name);
    let live = Path::new(app.system_live_dir()).join(name);
    match verb {
        "is-enabled" => {
            if std::fs::symlink_metadata(&boot).is_err() {
                return EXIT_FALSE;
            }
            return EXIT_OK;
        }
        "enable" => {
            if ensure_link(&definition_s, &boot).is_err() {
                return EXIT_FAILURE;
            }
            if !now {
                return EXIT_OK;
            }
            if ensure_link(&definition_s, &live).is_err() {
                return EXIT_FAILURE;
            }
            let result = app.run("sv", &["up", &live.to_string_lossy()]);
            return command_exit(&result);
        }
        "disable" => {
            if now && is_supervised(&live) {
                let result = app.run("sv", &["down", &live.to_string_lossy()]);
                if command_exit(&result) != EXIT_OK {
                    return command_exit(&result);
                }
            }
            for path in [&boot, &live] {
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return EXIT_FAILURE,
                }
            }
            return EXIT_OK;
        }
        _ => {}
    }
    if !is_supervised(&live) {
        return EXIT_ABSENT;
    }
    if verb == "is-active" {
        let (running, code) = runit_status(app, &live);
        if code != EXIT_OK {
            return code;
        }
        if !running {
            return EXIT_FALSE;
        }
        return EXIT_OK;
    }
    if verb == "try-restart" {
        let (running, code) = runit_status(app, &live);
        if code != EXIT_OK {
            return code;
        }
        if !running {
            return EXIT_OK;
        }
        let result = app.run("sv", &["restart", &live.to_string_lossy()]);
        return command_exit(&result);
    }
    match sv_command(verb) {
        Some(command) => {
            let result = app.run("sv", &[command, &live.to_string_lossy()]);
            command_exit(&result)
        }
        None => EXIT_USAGE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{EXIT_ABSENT, EXIT_FALSE, EXIT_OK, EXIT_USAGE};
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    fn svc(app: &mut App, args: &[&str]) -> i32 {
        let mut full: Vec<String> = vec!["svc".to_string()];
        full.extend(args.iter().map(|s| s.to_string()));
        svc_verb(app, &full)
    }

    fn result(code: i32, output: &str) -> crate::runner::Result {
        crate::runner::Result {
            code,
            output: output.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn systemd_service_argv() {
        let verbs = [
            "start",
            "stop",
            "restart",
            "try-restart",
            "reload",
            "is-active",
            "is-enabled",
            "is-failed",
            "enable",
            "disable",
            "kill",
            "reset-failed",
        ];
        for verb in verbs {
            let runner = FakeRunner::new();
            let runner_clone = runner.clone();
            let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
            let mut args: Vec<String> = vec!["--user".into(), verb.into()];
            if verb == "enable" {
                args.push("--now".into());
            }
            args.push("pipewire".into());
            args.push("libvirtd.socket".into());
            let mut full: Vec<String> = vec!["svc".to_string()];
            full.extend(args);
            assert_eq!(svc_verb(&mut app, &full), EXIT_OK, "{verb}");
            let mut want = format!("systemctl --user {verb}");
            if verb == "enable" {
                want += " --now";
            }
            if verb == "is-active" || verb == "is-enabled" || verb == "is-failed" {
                want += " --quiet";
            }
            want += " pipewire.service libvirtd.socket";
            assert_eq!(argv(&runner_clone.commands()[0]), want, "{verb}");
        }

        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(svc(&mut app, &["--system", "daemon-reload"]), EXIT_OK);
        assert_eq!(argv(&runner_clone.commands()[0]), "systemctl daemon-reload");
    }

    #[test]
    fn systemd_is_failed_exit_codes() {
        let runner = FakeRunner::new();
        runner.result(result(1, ""));
        runner.result(result(4, ""));
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(svc(&mut app, &["--user", "is-failed", "idle"]), EXIT_FALSE);
        assert_eq!(
            svc(&mut app, &["--user", "is-failed", "missing"]),
            EXIT_ABSENT
        );
    }

    fn write_supervise_state(service: &Path, state: &str, want: u8, changed_nanos: i128, pid: u32) {
        let supervise = service.join("supervise");
        std::fs::create_dir_all(&supervise).unwrap();
        let mut status = vec![0u8; 20];
        let secs = (changed_nanos / 1_000_000_000) as u64 + RUNIT_TAI64_OFFSET;
        status[..8].copy_from_slice(&secs.to_be_bytes());
        status[8..12].copy_from_slice(&((changed_nanos % 1_000_000_000) as u32).to_be_bytes());
        status[12..16].copy_from_slice(&pid.to_le_bytes());
        status[17] = want;
        if state == "run" {
            status[19] = 1;
        }
        std::fs::write(supervise.join("stat"), format!("{state}\n")).unwrap();
        std::fs::write(supervise.join("status"), &status).unwrap();
    }

    #[test]
    fn runit_user_service_state_and_reload() {
        let dir = temp_dir("runit-user-svc");
        let service = dir.join("service").join("bluetoothd");
        std::fs::create_dir_all(service.join("supervise")).unwrap();
        std::fs::write(service.join("supervise").join("stat"), "run\n").unwrap();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &crate::runner::Command| {
            if !command.args.is_empty() && command.args[0] == "status" {
                result(0, "run: bluetoothd: (pid 12) 10s\n")
            } else {
                result(0, "")
            }
        });
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "runit")]);
        app.set_user_service_dir(dir.join("service").to_string_lossy().into_owned());

        assert_eq!(
            svc(&mut app, &["--user", "is-active", "bluetooth"]),
            EXIT_OK
        );
        assert_eq!(
            svc(&mut app, &["--user", "disable", "--now", "bluetooth"]),
            EXIT_OK
        );
        assert!(service.join("down").exists());
        assert!(service.join(RUNIT_USER_DISABLED_MARKER).exists());
        assert_eq!(
            svc(&mut app, &["--user", "is-enabled", "bluetooth"]),
            EXIT_FALSE
        );
        assert_eq!(svc(&mut app, &["--user", "enable", "bluetooth"]), EXIT_OK);
        assert!(!service.join("down").exists());
        assert!(!service.join(RUNIT_USER_DISABLED_MARKER).exists());
        assert_eq!(
            svc(&mut app, &["--user", "is-enabled", "bluetooth"]),
            EXIT_OK
        );
        std::fs::write(service.join("down"), "").unwrap();
        assert_eq!(
            svc(&mut app, &["--user", "is-enabled", "bluetooth"]),
            EXIT_OK
        );
        assert_eq!(svc(&mut app, &["--user", "reload", "bluetooth"]), EXIT_OK);
        let commands = runner_clone.commands();
        assert_eq!(
            argv(commands.last().unwrap()),
            format!("sv hup {}", service.display())
        );
        assert_eq!(svc(&mut app, &["--user", "start", "missing"]), EXIT_ABSENT);
    }

    #[test]
    fn runit_system_enable_and_inactive() {
        let dir = temp_dir("runit-system-svc");
        let definitions = dir.join("sv");
        let definition = definitions.join("docker");
        std::fs::create_dir_all(definition.join("supervise")).unwrap();
        std::fs::write(definition.join("supervise").join("stat"), "down\n").unwrap();
        let runner = FakeRunner::new();
        runner.set_answer(|command: &crate::runner::Command| {
            if !command.args.is_empty() && command.args[0] == "status" {
                result(0, "down: docker: 1s\n")
            } else {
                result(0, "")
            }
        });
        let (mut app, _, _) = test_app(runner, &[("REDKU_HOST_INIT", "runit")]);
        app.set_system_service_dir(definitions.to_string_lossy().into_owned());
        app.set_system_boot_dir(dir.join("boot").to_string_lossy().into_owned());
        app.set_system_live_dir(dir.join("live").to_string_lossy().into_owned());

        assert_eq!(
            svc(&mut app, &["--system", "enable", "--now", "docker"]),
            EXIT_OK
        );
        assert!(dir.join("boot").join("docker").symlink_metadata().is_ok());
        assert_eq!(
            svc(&mut app, &["--system", "is-active", "docker"]),
            EXIT_FALSE
        );
        assert_eq!(
            svc(&mut app, &["--system", "start", "missing"]),
            EXIT_ABSENT
        );
    }

    #[test]
    fn runit_failed_services_from_supervise_state() {
        let root = temp_dir("runit-failed");
        let system = root.join("system");
        let user = root.join("user");
        let now: i128 = 1_800_000_000_000_000_000;
        let minute: i128 = 60_000_000_000;
        write_supervise_state(&system.join("healthy"), "run", b'u', now - minute, 10);
        write_supervise_state(
            &system.join("recent-healthy"),
            "run",
            b'u',
            now - 1_000_000_000,
            11,
        );
        write_supervise_state(&system.join("wants-up-down"), "down", b'u', now - minute, 0);
        write_supervise_state(&system.join("parked"), "down", b'd', now - minute, 0);
        let crashing = user.join("crashing");
        write_supervise_state(&crashing, "run", b'u', now - 1_000_000_000, 20);
        std::fs::write(crashing.join("down"), "").unwrap();
        let never_started = user.join("never-started");
        std::fs::create_dir_all(&never_started).unwrap();
        std::fs::write(never_started.join("down"), "").unwrap();

        let crashing_s = crashing.to_string_lossy().into_owned();
        let failures = runit_failed_services_in(
            &[
                RunitServiceSource {
                    scope: "--system".to_string(),
                    dir: system.to_string_lossy().into_owned(),
                },
                RunitServiceSource {
                    scope: "--user".to_string(),
                    dir: user.to_string_lossy().into_owned(),
                },
            ],
            now,
            &move || {
                write_supervise_state(Path::new(&crashing_s), "run", b'u', now + 1_000_000_000, 21);
            },
        )
        .unwrap();
        assert_eq!(
            failures,
            vec![
                ServiceFailure {
                    scope: "--system".to_string(),
                    name: "wants-up-down".to_string(),
                },
                ServiceFailure {
                    scope: "--user".to_string(),
                    name: "crashing".to_string(),
                },
            ]
        );
    }

    #[test]
    fn runit_failed_service_verb_keeps_scopes_separate() {
        let root = temp_dir("runit-failed-scopes");
        let system = root.join("system");
        let user = root.join("user");
        let now = now_nanos() - 60_000_000_000;
        write_supervise_state(&system.join("system-broken"), "down", b'u', now, 0);
        write_supervise_state(&user.join("user-broken"), "down", b'u', now, 0);

        let (mut app, stdout, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_system_live_dir(system.to_string_lossy().into_owned());
        app.set_user_service_dir(user.to_string_lossy().into_owned());
        assert_eq!(svc(&mut app, &["--system", "failed"]), EXIT_OK);
        assert_eq!(stdout.text(), "system-broken\n");
        stdout.clear();
        assert_eq!(svc(&mut app, &["--user", "failed"]), EXIT_OK);
        assert_eq!(stdout.text(), "user-broken\n");
        assert_eq!(svc(&mut app, &["--system", "failed", "extra"]), EXIT_USAGE);

        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "systemd")]);
        assert_eq!(svc(&mut app, &["--system", "failed"]), EXIT_NOT_PROVIDED);
    }

    #[test]
    fn systemd_user_service_targets_current_user_normally() {
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[("REDKU_HOST_INIT", "systemd"), ("SUDO_USER", "desktop")],
        );
        app.set_uid(1000);
        assert_eq!(
            svc(&mut app, &["--user", "restart", "redku-shell"]),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "systemctl --user restart redku-shell.service"
        );
    }

    #[test]
    fn systemd_user_service_targets_resolved_sudo_user() {
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[("REDKU_HOST_INIT", "systemd"), ("SUDO_USER", "desktop")],
        );
        app.set_uid(0);
        assert_eq!(
            svc(&mut app, &["--user", "restart", "redku-shell"]),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner_clone.commands()[0]),
            "systemctl --machine=desktop@.host --user restart redku-shell.service"
        );
    }

    #[test]
    fn systemd_user_queries_use_targeted_scope() {
        let runner = FakeRunner::new();
        runner.result(result(0, "loaded\n"));
        runner.result(result(0, "app-demo-1.scope loaded failed failed Demo\n"));
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(
            runner,
            &[("REDKU_HOST_INIT", "systemd"), ("SUDO_USER", "desktop")],
        );
        app.set_uid(0);
        let state = service_property(&mut app, "--user", "app-demo-1.scope", "LoadState").unwrap();
        assert_eq!(state, "loaded");
        let failures = failed_services_for(&mut app, "--user").unwrap();
        assert_eq!(
            failures,
            vec![ServiceFailure {
                scope: "--user".to_string(),
                name: "app-demo-1.scope".to_string(),
            }]
        );
        let commands = runner_clone.commands();
        assert_eq!(
            argv(&commands[0]),
            "systemctl --machine=desktop@.host --user show -p LoadState --value app-demo-1.scope"
        );
        assert_eq!(
            argv(&commands[1]),
            "systemctl --machine=desktop@.host --user --failed --no-legend --plain"
        );
    }

    #[test]
    fn systemd_manifest_user_args_use_same_scope() {
        let cases: [(&str, u32, Vec<String>); 2] = [
            (
                "current user",
                1000,
                vec!["--user".into(), "is-enabled".into(), "demo.service".into()],
            ),
            (
                "sudo user",
                0,
                vec![
                    "--machine=desktop@.host".into(),
                    "--user".into(),
                    "is-enabled".into(),
                    "demo.service".into(),
                ],
            ),
        ];
        for (name, uid, want) in cases {
            let (mut app, _, _) = test_app(FakeRunner::new(), &[("SUDO_USER", "desktop")]);
            app.set_uid(uid);
            assert_eq!(
                systemd_scope_args(&app, true, &["is-enabled", "demo.service"]),
                want,
                "{name}"
            );
        }
    }
}
