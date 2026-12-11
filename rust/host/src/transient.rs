//! The `transient` verb: run a short-lived job as a systemd transient unit or
//! a runit service/detached child, mirroring `ryoku/cli/internal/host/transient.go`
//! (`Transient`, `parseTransient`, `validJobName`, the systemd and runit start/
//! state paths, `shellQuote`). Marker files (`*.pid`, `*.scope`, `*.runsv`) live
//! under `runtimeDir/redku/transient`; supervised runit services live under the
//! per-user service dir.

use std::path::{Path, PathBuf};

use crate::app::{command_exit, App};
use crate::detect::{detect_init, InitSystem};
use crate::environment::env_name;
use crate::exit::{EXIT_ABSENT, EXIT_FAILURE, EXIT_FALSE, EXIT_OK, EXIT_USAGE};
use crate::runner::SignalError;

/// The parsed `transient start` options, mirroring Go's `transientOptions`.
struct TransientOptions {
    scope: bool,
    slice: String,
    props: Vec<String>,
    env: Vec<String>,
    command: Vec<String>,
}

/// Mirrors Go's `validJobName`: non-empty, not `.`/`..`, and no path separators.
fn valid_job_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\')
}

/// Parses the `transient start` options, mirroring Go's `parseTransient`.
fn parse_transient(args: &[String]) -> Option<TransientOptions> {
    let mut out = TransientOptions {
        scope: false,
        slice: String::new(),
        props: Vec::new(),
        env: Vec::new(),
        command: Vec::new(),
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--" => {
                out.command = args[i + 1..].to_vec();
                return if out.command.is_empty() {
                    None
                } else {
                    Some(out)
                };
            }
            "--scope" => {
                out.scope = true;
                i += 1;
            }
            "--slice" => {
                if i + 1 >= args.len() {
                    return None;
                }
                out.slice = args[i + 1].clone();
                i += 2;
            }
            "--prop" => {
                if i + 1 >= args.len() || !args[i + 1].contains('=') {
                    return None;
                }
                out.props.push(args[i + 1].clone());
                i += 2;
            }
            "--env" => {
                if i + 1 >= args.len()
                    || env_name(&args[i + 1]).is_empty()
                    || !args[i + 1].contains('=')
                {
                    return None;
                }
                out.env.push(args[i + 1].clone());
                i += 2;
            }
            _ => return None,
        }
    }
    None
}

/// The `transient` verb. `args[0]` is the verb itself, so the sub-verb is
/// `args[1]` and the job name is `args[2]`, exactly as Go's `Execute` strips
/// the verb and passes `args[1:]` to `Transient`.
pub fn transient_verb(app: &mut App, args: &[String]) -> i32 {
    if args.len() < 3 || !valid_job_name(&args[2]) {
        return EXIT_USAGE;
    }
    let verb = args[1].as_str();
    let name = args[2].as_str();
    let init = match detect_init(app) {
        Ok(init) => init,
        Err(err) => return app.failf("%v", &[&err]),
    };
    match verb {
        "start" => {
            let Some(opts) = parse_transient(&args[3..]) else {
                return EXIT_USAGE;
            };
            if init == InitSystem::Systemd {
                start_systemd_transient(app, name, &opts)
            } else {
                start_runit_transient(app, name, &opts)
            }
        }
        "stop" | "is-active" => {
            if args.len() != 3 {
                return EXIT_USAGE;
            }
            if init == InitSystem::Systemd {
                systemd_transient_state(app, verb, name)
            } else {
                runit_transient_state(app, verb, name)
            }
        }
        _ => EXIT_USAGE,
    }
}

impl App {
    /// `runtimeDir/redku/transient`, the marker dir, mirroring `transientDir`.
    fn transient_dir(&self) -> String {
        Path::new(&self.runtime_dir())
            .join("redku")
            .join("transient")
            .to_string_lossy()
            .into_owned()
    }

    fn pid_path(&self, name: &str) -> String {
        Path::new(&self.transient_dir())
            .join(format!("{name}.pid"))
            .to_string_lossy()
            .into_owned()
    }

    fn scope_path(&self, name: &str) -> String {
        Path::new(&self.transient_dir())
            .join(format!("{name}.scope"))
            .to_string_lossy()
            .into_owned()
    }

    fn runsv_path(&self, name: &str) -> String {
        Path::new(&self.transient_dir())
            .join(format!("{name}.runsv"))
            .to_string_lossy()
            .into_owned()
    }

    /// The supervised service dir, `userServiceDir/<name>`, mirroring
    /// `runitTransientPath`.
    fn runit_transient_path(&self, name: &str) -> String {
        Path::new(&self.user_service_dir())
            .join(name)
            .to_string_lossy()
            .into_owned()
    }
}

/// Writes `contents` to `path` with the given mode, mirroring Go's
/// `os.WriteFile(path, contents, mode)`.
pub(crate) fn write_file(path: &Path, contents: &[u8], mode: u32) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(mode)
        .open(path)?;
    file.write_all(contents)
}

/// Creates `path` and pins its mode, mirroring Go's `os.Mkdir(path, mode)`.
pub(crate) fn make_dir(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Creates `path` recursively and pins the final directory's mode, mirroring
/// Go's `os.MkdirAll(path, mode)`: parents use the default (umask-filtered)
/// mode, the leaf is pinned to `mode`.
pub(crate) fn make_dir_all(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Mirrors Go's `shellQuote`: single-quote and escape embedded `'` as `'\''`.
pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn start_systemd_transient(app: &mut App, name: &str, opts: &TransientOptions) -> i32 {
    let mut args: Vec<String> = vec!["--user".to_string(), format!("--unit={name}")];
    if opts.scope {
        args.push("--scope".to_string());
    }
    if !opts.slice.is_empty() {
        args.push(format!("--slice={}", opts.slice));
    }
    for prop in &opts.props {
        args.push("-p".to_string());
        args.push(prop.clone());
    }
    for env in &opts.env {
        args.push("-E".to_string());
        args.push(env.clone());
    }
    if !opts.scope {
        args.push("--collect".to_string());
    }
    args.push("--quiet".to_string());
    args.push("--".to_string());
    args.extend(opts.command.iter().cloned());
    if opts.scope {
        if make_dir_all(Path::new(&app.transient_dir()), 0o700).is_err() {
            return EXIT_FAILURE;
        }
        if write_file(Path::new(&app.scope_path(name)), b"", 0o600).is_err() {
            return EXIT_FAILURE;
        }
    }
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    command_exit(&app.run_systemd(false, &argv))
}

fn systemd_transient_state(app: &mut App, verb: &str, name: &str) -> i32 {
    let suffix = if Path::new(&app.scope_path(name)).exists() {
        ".scope"
    } else {
        ".service"
    };
    let mut args: Vec<String> = vec!["--user".to_string(), verb.to_string()];
    if verb == "is-active" {
        args.push("--quiet".to_string());
    }
    args.push(format!("{name}{suffix}"));
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = app.run("systemctl", &argv);
    if result.code == 0 {
        if verb == "stop" {
            let _ = std::fs::remove_file(app.scope_path(name));
        }
        return EXIT_OK;
    }
    if result.code == 3 {
        return EXIT_FALSE;
    }
    if result.code == 4 || result.code == 5 {
        return EXIT_ABSENT;
    }
    EXIT_FAILURE
}

fn start_runit_transient(app: &mut App, name: &str, opts: &TransientOptions) -> i32 {
    if opts.scope {
        let args: Vec<&str> = opts.command[1..].iter().map(String::as_str).collect();
        return command_exit(&app.run_with_env(&opts.command[0], &args, &opts.env));
    }
    if !app.look_path("sv") {
        return start_detached_runit_transient(app, name, opts);
    }

    let service = app.runit_transient_path(name);
    if Path::new(&app.runsv_path(name)).exists() {
        let _ = runit_transient_state(app, "stop", name);
    }
    match std::fs::metadata(&service) {
        Ok(_) => return EXIT_FAILURE,
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return EXIT_FAILURE,
        Err(_) => {}
    }
    if make_dir_all(Path::new(&app.transient_dir()), 0o700).is_err() {
        return EXIT_FAILURE;
    }
    if write_runit_transient_service(app, &service, name, opts).is_err() {
        return EXIT_FAILURE;
    }
    if !wait_runit_supervisor(app, &service) {
        let _ = std::fs::remove_dir_all(&service);
        return start_detached_runit_transient(app, name, opts);
    }
    if write_file(Path::new(&app.runsv_path(name)), b"", 0o600).is_err() {
        let _ = std::fs::remove_dir_all(&service);
        return EXIT_FAILURE;
    }
    if let Err(err) = std::fs::remove_file(Path::new(&service).join("down")) {
        if err.kind() != std::io::ErrorKind::NotFound {
            let _ = remove_supervised_runit_transient(app, name);
            return EXIT_FAILURE;
        }
    }
    if app.run("sv", &["-w", "5", "up", service.as_str()]).code != 0 {
        let _ = remove_supervised_runit_transient(app, name);
        return EXIT_FAILURE;
    }
    let (running, code) = runit_status(app, &service);
    if code != EXIT_OK || !running {
        let _ = remove_supervised_runit_transient(app, name);
        return EXIT_FAILURE;
    }
    let (pid, ok) = wait_runit_pid(app, &service);
    if !ok {
        let _ = remove_supervised_runit_transient(app, name);
        return EXIT_FAILURE;
    }
    if write_file(
        Path::new(&app.pid_path(name)),
        pid.to_string().as_bytes(),
        0o600,
    )
    .is_err()
    {
        let _ = remove_supervised_runit_transient(app, name);
        return EXIT_FAILURE;
    }
    EXIT_OK
}

/// Mirrors Go's `runitStatus`: `sv status <path>`; non-zero exit is absent,
/// output prefixed `run:` is running.
fn runit_status(app: &mut App, path: &str) -> (bool, i32) {
    let result = app.query("sv", &["status", path]);
    if result.code != 0 {
        return (false, EXIT_ABSENT);
    }
    (result.output.starts_with("run:"), EXIT_OK)
}

fn stop_detached_runit_transient(app: &mut App, name: &str) -> i32 {
    let (pid, code) = transient_pid(app, name);
    if code != EXIT_OK {
        return code;
    }
    if let Err(err) = app.signal_group(pid, libc::SIGTERM) {
        if err != SignalError::Esrch {
            return EXIT_FAILURE;
        }
    }
    if let Err(err) = std::fs::remove_file(app.pid_path(name)) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return EXIT_FAILURE;
        }
    }
    EXIT_OK
}

fn start_detached_runit_transient(app: &mut App, name: &str, opts: &TransientOptions) -> i32 {
    match stop_detached_runit_transient(app, name) {
        EXIT_OK | EXIT_FALSE | EXIT_ABSENT => {}
        code => return code,
    }
    if make_dir_all(Path::new(&app.transient_dir()), 0o700).is_err() {
        return EXIT_FAILURE;
    }
    let log_path = Path::new(&app.transient_dir())
        .join(format!("{name}.log"))
        .to_string_lossy()
        .into_owned();
    let args: Vec<&str> = opts.command[1..].iter().map(String::as_str).collect();
    let result = app.run_detached(&opts.command[0], &args, &opts.env, &log_path);
    if result.code != 0 || result.pid <= 0 {
        return EXIT_FAILURE;
    }
    if write_file(
        Path::new(&app.pid_path(name)),
        result.pid.to_string().as_bytes(),
        0o600,
    )
    .is_err()
    {
        let _ = app.signal_group(result.pid, libc::SIGTERM);
        return EXIT_FAILURE;
    }
    EXIT_OK
}

fn write_runit_transient_service(
    app: &App,
    service: &str,
    name: &str,
    opts: &TransientOptions,
) -> Result<(), String> {
    let service_path = Path::new(service);
    let root = service_path.parent().unwrap_or_else(|| Path::new("."));
    make_dir_all(root, 0o700).map_err(|err| err.to_string())?;

    let staging = make_temp_dir(root, &format!(".{name}."))?;
    let cleanup = |staging: &Path| {
        let _ = std::fs::remove_dir_all(staging);
    };
    let fail = |staging: &Path, err: std::io::Error| -> Result<(), String> {
        cleanup(staging);
        Err(err.to_string())
    };

    if write_file(&staging.join("down"), b"", 0o600).is_err() {
        return fail(&staging, std::io::Error::other("down"));
    }
    let cwd = std::env::current_dir()
        .map_err(|err| err.to_string())?
        .to_string_lossy()
        .into_owned();
    let mut run = String::new();
    run.push_str("#!/bin/sh\ncd ");
    run.push_str(&shell_quote(&cwd));
    run.push_str(" || exit 111\nexec chpst -P env -i --");
    for (key, value) in std::env::vars_os() {
        let entry = format!("{}={}", key.to_string_lossy(), value.to_string_lossy());
        run.push(' ');
        run.push_str(&shell_quote(&entry));
    }
    for entry in &opts.env {
        run.push(' ');
        run.push_str(&shell_quote(entry));
    }
    for arg in &opts.command {
        run.push(' ');
        run.push_str(&shell_quote(arg));
    }
    run.push_str(" 2>&1\n");
    if let Err(err) = write_file(&staging.join("run"), run.as_bytes(), 0o700) {
        return fail(&staging, err);
    }
    let finish = "#!/bin/sh\n: > ./down\nexec sv down .\n";
    if let Err(err) = write_file(&staging.join("finish"), finish.as_bytes(), 0o700) {
        return fail(&staging, err);
    }
    let log_dir = staging.join("log");
    if let Err(err) = make_dir(&log_dir, 0o700) {
        return fail(&staging, err);
    }
    let log_run = format!(
        "#!/bin/sh\nexec cat >> {} 2>&1\n",
        shell_quote(
            &Path::new(&app.transient_dir())
                .join(format!("{name}.log"))
                .to_string_lossy()
        )
    );
    if let Err(err) = write_file(&log_dir.join("run"), log_run.as_bytes(), 0o700) {
        return fail(&staging, err);
    }
    std::fs::rename(&staging, service_path).map_err(|err| {
        cleanup(&staging);
        err.to_string()
    })
}

/// Mirrors Go's `os.MkdirTemp(root, pattern)`: a fresh directory under `root`,
/// pinned to `0o700` exactly as `MkdirTemp` creates (and the caller re-pins).
pub(crate) fn make_temp_dir(root: &Path, pattern: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt as _;
    for _ in 0..100 {
        let mut suffix = [0u8; 6];
        getrandom::fill(&mut suffix).map_err(|err| err.to_string())?;
        let candidate = root.join(format!("{pattern}{}", hex::encode(suffix)));
        if std::fs::create_dir(&candidate).is_ok() {
            let _ = std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o700));
            return Ok(candidate);
        }
    }
    Err("could not create a unique temporary directory".to_string())
}

fn wait_runit_supervisor(app: &mut App, service: &str) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        if app.probe("sv", &["status", service]).code == 0 {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn wait_runit_pid(app: &App, service: &str) -> (i32, bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        if let Ok(body) = std::fs::read(Path::new(service).join("supervise").join("pid")) {
            let text = String::from_utf8_lossy(&body);
            if let Ok(pid) = text.trim().parse::<i32>() {
                if pid > 0 && app.alive(pid) {
                    return (pid, true);
                }
            }
        }
        if std::time::Instant::now() >= deadline {
            return (0, false);
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn transient_pid(app: &App, name: &str) -> (i32, i32) {
    let body = match std::fs::read(app.pid_path(name)) {
        Ok(body) => body,
        Err(_) => return (0, EXIT_ABSENT),
    };
    let text = String::from_utf8_lossy(&body);
    match text.trim().parse::<i32>() {
        Ok(pid) if pid > 0 => {
            if !app.alive(pid) {
                let _ = std::fs::remove_file(app.pid_path(name));
                return (0, EXIT_FALSE);
            }
            (pid, EXIT_OK)
        }
        _ => {
            let _ = std::fs::remove_file(app.pid_path(name));
            (0, EXIT_FALSE)
        }
    }
}

/// Go's `os.RemoveAll`: removes a file or directory tree, treating a missing
/// path as success (unlike `remove_dir_all`, which errors on a missing path).
pub(crate) fn remove_all(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(_) => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        },
    }
}

/// Mirrors Go's `removeSupervisedRunitTransient`: `os.RemoveAll` on the three
/// marker paths, returning the first real error (missing paths are fine).
fn remove_supervised_runit_transient(app: &App, name: &str) -> std::io::Result<()> {
    let mut first: Option<std::io::Error> = None;
    for path in [
        app.runit_transient_path(name),
        app.runsv_path(name),
        app.pid_path(name),
    ] {
        if let Err(err) = remove_all(Path::new(&path)) {
            if first.is_none() {
                first = Some(err);
            }
        }
    }
    match first {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn runit_transient_state(app: &mut App, verb: &str, name: &str) -> i32 {
    if Path::new(&app.runsv_path(name)).exists() {
        let service = app.runit_transient_path(name);
        if verb == "is-active" {
            let (running, code) = runit_status(app, &service);
            if code != EXIT_OK {
                return code;
            }
            return if running { EXIT_OK } else { EXIT_FALSE };
        }
        let (pid, _) = transient_pid(app, name);
        let mut signal_err: Option<SignalError> = None;
        if pid > 0 {
            if let Err(err) = app.signal_group(pid, libc::SIGTERM) {
                if err != SignalError::Esrch {
                    signal_err = Some(err);
                }
            }
        }
        let result = app.run("sv", &["-w", "5", "down", service.as_str()]);
        if remove_supervised_runit_transient(app, name).is_err() {
            return EXIT_FAILURE;
        }
        if signal_err.is_some() || (result.code != 0 && pid <= 0) {
            return EXIT_FAILURE;
        }
        return EXIT_OK;
    }

    let (_, code) = transient_pid(app, name);
    if code != EXIT_OK {
        return code;
    }
    if verb == "is-active" {
        return EXIT_OK;
    }
    stop_detached_runit_transient(app, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Result;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    /// Prepends the verb, so a test lists the Go `Transient` arguments verbatim.
    fn transient_args(sub: &[&str]) -> Vec<String> {
        std::iter::once("transient")
            .chain(sub.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn systemd_transient_all_flags() {
        let runner = FakeRunner::new();
        let dir = temp_dir("transient-sd");
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "systemd")]);
        app.set_runtime_dir(dir.to_string_lossy().into_owned());

        assert_eq!(
            transient_verb(
                &mut app,
                &transient_args(&[
                    "start",
                    "job",
                    "--slice",
                    "background.slice",
                    "--prop",
                    "Type=exec",
                    "--prop",
                    "TimeoutStopSec=5s",
                    "--env",
                    "A=B",
                    "--",
                    "echo",
                    "ok",
                ])
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[0]),
            "systemd-run --user --unit=job --slice=background.slice -p Type=exec -p TimeoutStopSec=5s -E A=B --collect --quiet -- echo ok"
        );

        assert_eq!(
            transient_verb(
                &mut app,
                &transient_args(&[
                    "start",
                    "foreground",
                    "--scope",
                    "--prop",
                    "P=V",
                    "--",
                    "sleep",
                    "1",
                ])
            ),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[1]),
            "systemd-run --user --unit=foreground --scope -p P=V --quiet -- sleep 1"
        );

        assert_eq!(
            transient_verb(&mut app, &transient_args(&["is-active", "foreground"])),
            EXIT_OK
        );
        assert_eq!(
            argv(&runner.commands()[2]),
            "systemctl --user is-active --quiet foreground.scope"
        );
    }

    #[test]
    fn runit_transient_lifecycle() {
        let _guard = crate::testutil::process_lock().lock().unwrap();
        let dir = temp_dir("transient-runit");
        let runner = FakeRunner::new();
        runner.result(Result {
            pid: 42,
            ..Result::default()
        });
        runner.result(Result {
            pid: 43,
            ..Result::default()
        });
        runner.set_alive(42, true);
        runner.set_alive(43, true);
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_runtime_dir(dir.to_string_lossy().into_owned());

        assert_eq!(
            transient_verb(
                &mut app,
                &transient_args(&["start", "job", "--env", "A=B", "--", "worker", "x"])
            ),
            EXIT_OK
        );
        let first = &runner.commands()[0];
        assert!(first.detached, "job was not detached with a log");
        assert!(!first.append_path.is_empty());

        assert_eq!(
            transient_verb(&mut app, &transient_args(&["is-active", "job"])),
            EXIT_OK
        );
        assert_eq!(
            transient_verb(
                &mut app,
                &transient_args(&["start", "job", "--env", "A=C", "--", "worker", "new"])
            ),
            EXIT_OK
        );
        let signals = runner.signals();
        assert_eq!(
            signals.len(),
            1,
            "replaced job was left running: {signals:?}"
        );
        assert_eq!(signals[0].0, 42);

        assert_eq!(
            transient_verb(&mut app, &transient_args(&["stop", "job"])),
            EXIT_OK
        );
        let signals = runner.signals();
        assert_eq!(signals.len(), 2, "signals = {signals:?}");
        assert_eq!(signals[1].0, 43);
    }

    #[test]
    fn runit_supervised_transient_lifecycle() {
        let _guard = crate::testutil::process_lock().lock().unwrap();
        let dir = temp_dir("transient-sv");
        let service_root = dir.join("service");
        let service = service_root.join("job");
        let running = std::rc::Rc::new(std::cell::RefCell::new(false));
        let running_c = running.clone();
        let service_c = service.clone();
        let runner = FakeRunner::new();
        runner.path("sv", true);
        runner.set_alive(314, true);
        runner.set_answer(move |command| {
            if command.name != "sv" || command.args.is_empty() {
                return Result {
                    code: 1,
                    ..Result::default()
                };
            }
            match command.args[0].as_str() {
                "status" => {
                    if *running_c.borrow() {
                        Result {
                            output: "run: job: (pid 314) 1s\n".to_string(),
                            ..Result::default()
                        }
                    } else {
                        Result {
                            output: "down: job: 1s\n".to_string(),
                            ..Result::default()
                        }
                    }
                }
                "-w" => {
                    if command.args.len() != 4 {
                        return Result {
                            code: 1,
                            ..Result::default()
                        };
                    }
                    match command.args[2].as_str() {
                        "up" => {
                            std::fs::create_dir_all(service_c.join("supervise")).unwrap();
                            std::fs::write(service_c.join("supervise").join("pid"), b"314\n")
                                .unwrap();
                            *running_c.borrow_mut() = true;
                        }
                        "down" => *running_c.borrow_mut() = false,
                        _ => {
                            return Result {
                                code: 1,
                                ..Result::default()
                            }
                        }
                    }
                    Result::default()
                }
                _ => Result {
                    code: 1,
                    ..Result::default()
                },
            }
        });
        let (mut app, _, _) = test_app(runner.clone(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_runtime_dir(dir.join("run").to_string_lossy().into_owned());
        app.set_user_service_dir(service_root.to_string_lossy().into_owned());

        assert_eq!(
            transient_verb(
                &mut app,
                &transient_args(&["start", "job", "--env", "QUOTE=a'b", "--", "worker", "x y"])
            ),
            EXIT_OK
        );

        let run = std::fs::read_to_string(service.join("run")).unwrap();
        let cwd = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for want in [
            format!("cd {}", shell_quote(&cwd)),
            "exec chpst -P env -i --".to_string(),
            "'QUOTE=a'\\''b' 'worker' 'x y' 2>&1".to_string(),
        ] {
            assert!(run.contains(&want), "run script missing {want:?}:\n{run}");
        }
        for path in [
            service.join("finish"),
            service.join("log").join("run"),
            PathBuf::from(app.pid_path("job")),
            PathBuf::from(app.runsv_path("job")),
        ] {
            assert!(path.exists(), "missing transient artifact {path:?}");
        }

        assert_eq!(
            transient_verb(&mut app, &transient_args(&["is-active", "job"])),
            EXIT_OK
        );
        assert_eq!(
            transient_verb(&mut app, &transient_args(&["stop", "job"])),
            EXIT_OK
        );
        assert!(!service.exists(), "service directory remained after stop");

        let signals = runner.signals();
        assert_eq!(signals.len(), 1, "signals = {signals:?}");
        assert_eq!(signals[0], (314, libc::SIGTERM));
    }
}
