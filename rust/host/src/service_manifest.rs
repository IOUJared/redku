//! Service activation manifest and reconcile, mirroring
//! `ryoku/cli/internal/host/service_manifest.go`.

use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::app::{command_exit, go_quote, App};
use crate::detect::{detect_init, InitSystem};
use crate::exit::{EXIT_FAILURE, EXIT_FALSE, EXIT_OK, EXIT_USAGE};
use crate::service::{
    ensure_link, exact_link, file_exists, is_dir, is_supervised, systemd_scope_args,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceManifestEntry {
    pub id: String,
    pub scope: String,
    pub activation: String,
    pub systemd_unit: String,
    pub runit_name: String,
    pub disable_rule: String,
}

/// Formats an io error the way Go's os errors read (`open {path}: ...`).
pub(crate) fn go_io_error(op: &str, path: &str, err: &std::io::Error) -> String {
    let detail = match err.kind() {
        std::io::ErrorKind::NotFound => "no such file or directory".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => err.to_string(),
    };
    format!("{op} {path}: {detail}")
}

fn read_service_manifest(path: &str) -> Result<Vec<ServiceManifestEntry>, String> {
    let file = std::fs::File::open(path).map_err(|e| go_io_error("open", path, &e))?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (idx, line_result) in reader.lines().enumerate() {
        let line_no = idx + 1;
        let text = line_result.map_err(|e| e.to_string())?;
        if text.is_empty()
            || text.starts_with('#')
            || text == "id\tscope\tactivation\tsystemd_unit\trunit_service\tuser_disable_rule"
        {
            continue;
        }
        let fields: Vec<&str> = text.split('\t').collect();
        if fields.len() != 6 {
            return Err(format!("{path}:{line_no}: want 6 tab-separated fields"));
        }
        let entry = ServiceManifestEntry {
            id: fields[0].to_string(),
            scope: fields[1].to_string(),
            activation: fields[2].to_string(),
            systemd_unit: fields[3].to_string(),
            runit_name: fields[4].to_string(),
            disable_rule: fields[5].to_string(),
        };
        if let Err(err) = validate_service_manifest_entry(&entry) {
            return Err(format!("{path}:{line_no}: {err}"));
        }
        if seen.contains(&entry.id) {
            return Err(format!(
                "{path}:{line_no}: duplicate service id {}",
                entry.id
            ));
        }
        seen.push(entry.id.clone());
        entries.push(entry);
    }
    Ok(entries)
}

fn validate_service_manifest_entry(entry: &ServiceManifestEntry) -> Result<(), String> {
    if entry.id.is_empty() || entry.id.contains('/') || entry.id.contains('\\') {
        return Err(format!("invalid service id {}", go_quote(&entry.id)));
    }
    if entry.scope != "system" && entry.scope != "user" {
        return Err(format!(
            "invalid scope {} for {}",
            go_quote(&entry.scope),
            entry.id
        ));
    }
    match entry.activation.as_str() {
        "boot" | "enable-once" | "conditional" => {
            if entry.scope != "system" {
                return Err(format!(
                    "activation {} requires system scope",
                    go_quote(&entry.activation)
                ));
            }
        }
        "session" | "session-core" | "session-global" => {
            if entry.scope != "user" {
                return Err(format!(
                    "activation {} requires user scope",
                    go_quote(&entry.activation)
                ));
            }
        }
        "on-demand" => {}
        _ => {
            return Err(format!(
                "invalid activation {} for {}",
                go_quote(&entry.activation),
                entry.id
            ))
        }
    }
    if entry.systemd_unit.is_empty() || entry.runit_name.is_empty() {
        return Err(format!(
            "empty implementation for {}; use - when absent",
            entry.id
        ));
    }
    if entry.runit_name != "-"
        && (entry.runit_name.contains('/') || entry.runit_name.contains('\\'))
    {
        return Err(format!(
            "invalid runit service {}",
            go_quote(&entry.runit_name)
        ));
    }
    let rule = entry.disable_rule.as_str();
    let rule_ok = rule == "none"
        || rule == "preserve"
        || rule.starts_with("preserve:/")
        || rule.starts_with("condition:/");
    if !rule_ok {
        return Err(format!(
            "invalid user-disable rule {} for {}",
            go_quote(rule),
            entry.id
        ));
    }
    if entry.activation == "conditional" && !rule.starts_with("condition:/") {
        return Err(format!(
            "conditional service {} needs a condition rule",
            entry.id
        ));
    }
    Ok(())
}

/// Mirrors Go's `ServiceReconcile`.
pub fn service_reconcile(app: &mut App, scope: &str, check_only: bool) -> i32 {
    let user = scope == "--user";
    if !user && scope != "--system" {
        return EXIT_USAGE;
    }
    if !user && !check_only && app.uid() != 0 {
        return app.failf(
            "%s",
            &[&"svc reconcile --system must run as root unless --check is used"],
        );
    }
    let manifest = app.service_manifest().to_string();
    let entries = match read_service_manifest(&manifest) {
        Ok(e) => e,
        Err(err) => return app.failf("read service manifest: %v", &[&err]),
    };
    let init = match detect_init(app) {
        Ok(i) => i,
        Err(err) => return app.failf("%v", &[&err]),
    };
    match init {
        InitSystem::Systemd => reconcile_systemd_services(app, &entries, user, check_only),
        InitSystem::Runit => {
            if user {
                reconcile_runit_user_services(app, &entries, check_only)
            } else {
                reconcile_runit_system_services(app, &entries, check_only)
            }
        }
    }
}

fn reconcile_systemd_services(
    app: &mut App,
    entries: &[ServiceManifestEntry],
    user: bool,
    check_only: bool,
) -> i32 {
    let scope = if user { "user" } else { "system" };
    let mut changed = false;
    if user {
        match adopt_systemd_user_baseline(app, entries, check_only) {
            Ok(adopted) => changed = adopted,
            Err(err) => return app.failf("record existing user service choices: %v", &[&err]),
        }
    }
    for entry in entries {
        if !user && entry.scope == "user" && entry.activation == "session-global" {
            if entry.systemd_unit == "-"
                || !file_exists(&Path::new(app.systemd_user_dir()).join(&entry.systemd_unit))
            {
                continue;
            }
            let enabled = app
                .probe(
                    "systemctl",
                    &["--global", "is-enabled", "--quiet", &entry.systemd_unit],
                )
                .code
                == 0;
            if enabled {
                continue;
            }
            changed = true;
            if !check_only
                && command_exit(&app.run("systemctl", &["--global", "enable", &entry.systemd_unit]))
                    != EXIT_OK
            {
                return EXIT_FAILURE;
            }
            continue;
        }
        if !user && is_systemd_global_user_entry(app, entry) {
            let marker = service_activation_marker(app, entry, false);
            if file_exists(Path::new(&marker)) {
                continue;
            }
            changed = true;
            if check_only {
                continue;
            }
            if command_exit(&app.run("systemctl", &["--global", "enable", &entry.systemd_unit]))
                != EXIT_OK
            {
                return EXIT_FAILURE;
            }
            if let Err(err) = write_service_marker(&marker) {
                return app.failf(
                    &format!("record service activation {}: %v", entry.id),
                    &[&err],
                );
            }
            continue;
        }
        if entry.scope != scope
            || entry.systemd_unit == "-"
            || !systemd_manifest_unit_exists(app, user, &entry.systemd_unit)
        {
            continue;
        }
        match entry.activation.as_str() {
            "boot" => {
                if systemd_manifest_unit_enabled(app, user, &entry.systemd_unit) {
                    continue;
                }
                changed = true;
                if !check_only
                    && enable_systemd_manifest_unit(app, user, false, &entry.systemd_unit)
                        != EXIT_OK
                {
                    return EXIT_FAILURE;
                }
            }
            "enable-once" | "session" | "session-global" => {
                let marker = service_activation_marker(app, entry, user);
                if entry.activation == "session-global"
                    && systemd_manifest_unit_enabled(app, user, &entry.systemd_unit)
                {
                    continue;
                }
                if service_activation_recorded(entry, user, &marker) {
                    continue;
                }
                changed = true;
                if check_only {
                    continue;
                }
                let start_now = systemd_manifest_should_start_now(app, user);
                if enable_systemd_manifest_unit(app, user, start_now, &entry.systemd_unit)
                    != EXIT_OK
                {
                    return EXIT_FAILURE;
                }
                if let Err(err) = write_service_marker(&marker) {
                    return app.failf(
                        &format!("record service activation {}: %v", entry.id),
                        &[&err],
                    );
                }
            }
            "conditional" => {
                let condition_path = entry.disable_rule.trim_start_matches("condition:");
                let want = file_exists(Path::new(condition_path));
                let enabled = systemd_manifest_unit_enabled(app, user, &entry.systemd_unit);
                if want == enabled {
                    continue;
                }
                changed = true;
                if check_only {
                    continue;
                }
                let code = if want {
                    enable_systemd_manifest_unit(app, user, false, &entry.systemd_unit)
                } else {
                    disable_systemd_manifest_unit(app, user, false, &entry.systemd_unit)
                };
                if code != EXIT_OK {
                    return EXIT_FAILURE;
                }
            }
            _ => {}
        }
    }
    if check_only && changed {
        return EXIT_FALSE;
    }
    EXIT_OK
}

fn is_systemd_global_user_entry(app: &App, entry: &ServiceManifestEntry) -> bool {
    entry.scope == "user"
        && entry.systemd_unit != "-"
        && entry.disable_rule.starts_with("preserve:/")
        && file_exists(&Path::new(app.systemd_user_dir()).join(&entry.systemd_unit))
}

fn systemd_manifest_unit_exists(app: &App, user: bool, unit: &str) -> bool {
    if !user {
        return file_exists(&Path::new(app.systemd_system_dir()).join(unit));
    }
    if file_exists(&Path::new(app.systemd_user_dir()).join(unit)) {
        return true;
    }
    let mut config = app.getenv("XDG_CONFIG_HOME");
    if config.is_empty() {
        config = Path::new(&app.home())
            .join(".config")
            .to_string_lossy()
            .into_owned();
    }
    file_exists(&Path::new(&config).join("systemd").join("user").join(unit))
}

fn systemd_manifest_unit_enabled(app: &mut App, user: bool, unit: &str) -> bool {
    let args = systemd_scope_args(app, user, &["is-enabled", "--quiet", unit]);
    let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    app.probe("systemctl", &refs).code == 0
}

fn systemd_manifest_should_start_now(app: &App, user: bool) -> bool {
    if user {
        !app.getenv("WAYLAND_DISPLAY").is_empty()
    } else {
        is_dir(Path::new(app.systemd_runtime_dir()))
    }
}

fn enable_systemd_manifest_unit(app: &mut App, user: bool, start_now: bool, unit: &str) -> i32 {
    let mut args: Vec<String> = vec!["enable".to_string()];
    if start_now {
        args.push("--now".to_string());
    }
    args.push(unit.to_string());
    let full = systemd_scope_args(
        app,
        user,
        &args.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
    );
    let refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
    let result = app.run("systemctl", &refs);
    command_exit(&result)
}

fn disable_systemd_manifest_unit(app: &mut App, user: bool, stop_now: bool, unit: &str) -> i32 {
    let mut args: Vec<String> = vec!["disable".to_string()];
    if stop_now {
        args.push("--now".to_string());
    }
    args.push(unit.to_string());
    let full = systemd_scope_args(
        app,
        user,
        &args.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
    );
    let refs: Vec<&str> = full.iter().map(|s| s.as_str()).collect();
    let result = app.run("systemctl", &refs);
    command_exit(&result)
}

fn user_service_manifest_state_dir(app: &App) -> String {
    let mut state = app.getenv("XDG_STATE_HOME");
    if state.is_empty() {
        state = Path::new(&app.home())
            .join(".local")
            .join("state")
            .to_string_lossy()
            .into_owned();
    }
    Path::new(&state)
        .join("redku")
        .join("service-manifest")
        .to_string_lossy()
        .into_owned()
}

fn adopt_systemd_user_baseline(
    app: &mut App,
    entries: &[ServiceManifestEntry],
    check_only: bool,
) -> Result<bool, String> {
    let state_dir = user_service_manifest_state_dir(app);
    match std::fs::symlink_metadata(&state_dir) {
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(go_io_error("stat", &state_dir, &e)),
    }
    let welcome_seen = Path::new(&state_dir)
        .parent()
        .map(|p| p.join("welcome-seen"))
        .unwrap_or_default();
    if !file_exists(&welcome_seen) {
        return Ok(false);
    }
    if check_only {
        return Ok(true);
    }
    std::fs::create_dir_all(&state_dir).map_err(|e| go_io_error("mkdir", &state_dir, &e))?;
    for entry in entries {
        if entry.scope != "user" || entry.activation != "session" {
            continue;
        }
        let marker = service_activation_marker(app, entry, true);
        write_service_marker(&marker)?;
    }
    Ok(true)
}

fn service_activation_marker(app: &App, entry: &ServiceManifestEntry, user: bool) -> String {
    if !user {
        if let Some(rest) = entry.disable_rule.strip_prefix("preserve:/") {
            return format!("/{rest}");
        }
        return Path::new(app.service_state_dir())
            .join(format!("{}-enabled", entry.id))
            .to_string_lossy()
            .into_owned();
    }
    Path::new(&user_service_manifest_state_dir(app))
        .join(format!("{}-enabled", entry.id))
        .to_string_lossy()
        .into_owned()
}

fn service_activation_recorded(entry: &ServiceManifestEntry, user: bool, marker: &str) -> bool {
    if file_exists(Path::new(marker)) {
        return true;
    }
    user && entry.disable_rule.starts_with("preserve:/")
        && file_exists(Path::new(
            entry.disable_rule.trim_start_matches("preserve:"),
        ))
}

fn write_service_marker(path: &str) -> Result<(), String> {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| go_io_error("mkdir", &parent.to_string_lossy(), &e))?;
    }
    std::fs::write(path, "").map_err(|e| go_io_error("open", path, &e))
}

fn reconcile_runit_system_services(
    app: &mut App,
    entries: &[ServiceManifestEntry],
    check_only: bool,
) -> i32 {
    let mut changed = false;
    for entry in entries {
        if entry.scope != "system" || entry.runit_name == "-" {
            continue;
        }
        let definition = Path::new(app.system_service_dir()).join(&entry.runit_name);
        if !is_dir(&definition) {
            continue;
        }
        let definition_s = definition.to_string_lossy().into_owned();
        let link = Path::new(app.system_boot_dir()).join(&entry.runit_name);
        match entry.activation.as_str() {
            "boot" => {
                if exact_link(&definition_s, &link) {
                    continue;
                }
                changed = true;
                if !check_only {
                    if let Err(err) = ensure_link(&definition_s, &link) {
                        return app.failf(&format!("enable {}: %v", entry.id), &[&err]);
                    }
                }
            }
            "enable-once" => {
                let marker = service_activation_marker(app, entry, false);
                if file_exists(Path::new(&marker)) {
                    continue;
                }
                changed = true;
                if check_only {
                    continue;
                }
                if !exact_link(&definition_s, &link) {
                    if let Err(err) = ensure_link(&definition_s, &link) {
                        return app.failf(&format!("enable {}: %v", entry.id), &[&err]);
                    }
                }
                if let Err(err) = write_service_marker(&marker) {
                    return app.failf(
                        &format!("record service activation {}: %v", entry.id),
                        &[&err],
                    );
                }
            }
            "conditional" => {
                let condition_path = entry.disable_rule.trim_start_matches("condition:");
                let want = file_exists(Path::new(condition_path));
                let enabled = exact_link(&definition_s, &link);
                if want == enabled {
                    continue;
                }
                changed = true;
                if check_only {
                    continue;
                }
                if want {
                    if let Err(err) = ensure_link(&definition_s, &link) {
                        return app.failf(&format!("enable {}: %v", entry.id), &[&err]);
                    }
                    continue;
                }
                let live = Path::new(app.system_live_dir()).join(&entry.runit_name);
                for path in [&link, &live] {
                    match std::fs::remove_file(path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return app
                                .failf(&format!("disable {}: %v", entry.id), &[&e.to_string()])
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if check_only && changed {
        return EXIT_FALSE;
    }
    EXIT_OK
}

fn reconcile_runit_user_services(
    app: &mut App,
    entries: &[ServiceManifestEntry],
    check_only: bool,
) -> i32 {
    let roster_path = Path::new(&app.user_service_dir())
        .join(".redku-session-services")
        .to_string_lossy()
        .into_owned();
    let current: Vec<u8> = match std::fs::read(&roster_path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            let err = go_io_error("open", &roster_path, &e);
            return app.failf("read runit session roster: %v", &[&err]);
        }
    };
    let current_text = String::from_utf8_lossy(&current);
    let known: Vec<String> = current_text
        .split_whitespace()
        .map(|s| s.to_string())
        .collect();
    let mut desired: Vec<String> = Vec::new();
    for entry in entries {
        if entry.scope != "user"
            || (entry.activation != "session" && entry.activation != "session-global")
            || entry.runit_name == "-"
        {
            continue;
        }
        let service = Path::new(&app.user_service_dir()).join(&entry.runit_name);
        if !is_dir(&service) {
            continue;
        }
        if entry.activation == "session"
            && file_exists(&service.join(crate::service::RUNIT_USER_DISABLED_MARKER))
        {
            continue;
        }
        desired.push(entry.runit_name.clone());
    }
    let body = format!("{}\n", desired.join("\n"));
    let changed = current != body.as_bytes();
    if check_only {
        return if changed { EXIT_FALSE } else { EXIT_OK };
    }
    if changed {
        if let Err(err) = write_file_atomic(&roster_path, &body) {
            return app.failf("write runit session roster: %v", &[&err]);
        }
    }
    for name in &desired {
        if known.contains(name) {
            continue;
        }
        let service = Path::new(&app.user_service_dir()).join(name);
        let down = service.join("down");
        match std::fs::remove_file(&down) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                let err = go_io_error("remove", &down.to_string_lossy(), &e);
                return app.failf(&format!("unpark {name}: %v"), &[&err]);
            }
        }
        if is_supervised(&service) {
            let result = app.run("sv", &["up", &service.to_string_lossy()]);
            if result.code != 0 {
                return command_exit(&result);
            }
        }
    }
    EXIT_OK
}

/// Atomic whole-file write mirroring Go's `sys.WriteFileAtomic` at mode 0644:
/// temp file in the same directory, then rename over the destination.
fn write_file_atomic(path: &str, contents: &str) -> Result<(), String> {
    let target = Path::new(path);
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| go_io_error("mkdir", &dir.to_string_lossy(), &e))?;
    let tmp = dir.join(format!(
        ".redku-tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let write_result = (|| -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o644)
            .open(&tmp)
            .map_err(|e| go_io_error("open", &tmp.to_string_lossy(), &e))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| go_io_error("write", &tmp.to_string_lossy(), &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
        }
        Ok(())
    })();
    if let Err(e) = write_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, target).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        go_io_error("rename", path, &e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{EXIT_FALSE, EXIT_OK};
    use crate::service::RUNIT_USER_DISABLED_MARKER;
    use crate::testutil::{argv, temp_dir, test_app, FakeRunner};

    fn write_manifest_fixture(body: &str) -> String {
        let dir = temp_dir("svc-manifest");
        let path = dir.join("services.tsv");
        std::fs::write(
            &path,
            format!(
                "id\tscope\tactivation\tsystemd_unit\trunit_service\tuser_disable_rule\n{body}"
            ),
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    fn touch_fixture(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    struct Fixture {
        app: App,
        runner: FakeRunner,
        #[allow(dead_code)]
        root: std::path::PathBuf,
        state: std::path::PathBuf,
        system_units: std::path::PathBuf,
        user_units: std::path::PathBuf,
        runtime: std::path::PathBuf,
    }

    fn new_systemd_fixture(rows: &str, extra_env: &[(&str, &str)]) -> Fixture {
        let root = temp_dir("svc-manifest-fixture");
        let home = root.join("home");
        let state = root.join("state");
        let mut env: Vec<(&str, &str)> = vec![
            ("REDKU_HOST_INIT", "systemd"),
            ("HOME", home.to_str().unwrap()),
            ("XDG_STATE_HOME", state.to_str().unwrap()),
        ];
        env.extend(extra_env.iter().copied());
        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let (mut app, _, _) = test_app(runner, &env);
        app.set_uid(0);
        app.set_service_manifest(write_manifest_fixture(rows));
        let system_units = root.join("system");
        let user_units = root.join("user");
        let runtime = root.join("run").join("systemd").join("system");
        app.set_systemd_system_dir(system_units.to_string_lossy().into_owned());
        app.set_systemd_user_dir(user_units.to_string_lossy().into_owned());
        app.set_systemd_runtime_dir(runtime.to_string_lossy().into_owned());
        Fixture {
            app,
            runner: runner_clone,
            root,
            state,
            system_units,
            user_units,
            runtime,
        }
    }

    fn command_lines(runner: &FakeRunner) -> String {
        runner
            .commands()
            .iter()
            .map(argv)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn svc(app: &mut App, args: &[&str]) -> i32 {
        let mut full: Vec<String> = vec!["svc".to_string()];
        full.extend(args.iter().map(|s| s.to_string()));
        crate::service::svc_verb(app, &full)
    }

    #[test]
    fn systemd_system_reconcile_restores_global_enable() {
        let global_dir = temp_dir("svc-global-marker");
        let global_marker = global_dir.join("global-enabled");
        let armed_dir = temp_dir("svc-armed");
        let armed = armed_dir.join("armed");
        let disarmed_dir = temp_dir("svc-disarmed");
        let disarmed = disarmed_dir.join("disarmed");
        let rows = format!(
            "boot\tsystem\tboot\tboot.service\t-\tnone\nconditional-on\tsystem\tconditional\tconditional-on.service\t-\tcondition:{}\nconditional-off\tsystem\tconditional\tconditional-off.service\t-\tcondition:{}\nrequired-global\tuser\tsession-global\trequired-global.service\t-\tnone\nglobal\tuser\tsession\tglobal.service\t-\tpreserve:{}\n",
            armed.display(),
            disarmed.display(),
            global_marker.display()
        );
        let mut fixture = new_systemd_fixture(&rows, &[]);
        for path in [
            fixture.system_units.join("boot.service"),
            fixture.system_units.join("conditional-on.service"),
            fixture.system_units.join("conditional-off.service"),
            fixture.user_units.join("required-global.service"),
            fixture.user_units.join("global.service"),
        ] {
            touch_fixture(&path);
        }
        touch_fixture(&armed);
        std::fs::create_dir_all(&fixture.runtime).unwrap();
        fixture
            .runner
            .set_answer(|command: &crate::runner::Command| {
                let line = argv(command);
                if line == "systemctl is-enabled --quiet conditional-off.service" {
                    return crate::runner::Result::default();
                }
                if line.contains(" is-enabled ") {
                    return crate::runner::Result {
                        code: 1,
                        ..Default::default()
                    };
                }
                crate::runner::Result::default()
            });

        assert_eq!(svc(&mut fixture.app, &["reconcile", "--system"]), EXIT_OK);
        let got = command_lines(&fixture.runner);
        for want in [
            "systemctl enable boot.service",
            "systemctl enable conditional-on.service",
            "systemctl disable conditional-off.service",
            "systemctl --global is-enabled --quiet required-global.service",
            "systemctl --global enable required-global.service",
            "systemctl --global enable global.service",
        ] {
            assert!(got.contains(want), "missing {want} in {got}");
        }
        assert!(!got.contains("--now"), "boot/conditional started: {got}");
        assert!(
            global_marker.exists(),
            "global activation marker not written"
        );
    }

    #[test]
    fn systemd_system_check_does_not_require_root() {
        let mut fixture =
            new_systemd_fixture("shell\tuser\tsession-global\tshell.service\t-\tnone\n", &[]);
        fixture.app.set_uid(1000);
        touch_fixture(&fixture.user_units.join("shell.service"));
        fixture
            .runner
            .set_answer(|command: &crate::runner::Command| {
                if argv(command).contains("is-enabled") {
                    crate::runner::Result {
                        code: 1,
                        ..Default::default()
                    }
                } else {
                    crate::runner::Result::default()
                }
            });
        assert_eq!(
            svc(&mut fixture.app, &["reconcile", "--system", "--check"]),
            EXIT_FALSE
        );
        let got = command_lines(&fixture.runner);
        assert!(!got.contains(" enable "), "check-only changed state: {got}");
    }

    #[test]
    fn systemd_boot_enabled_needs_no_action() {
        let mut fixture = new_systemd_fixture("boot\tsystem\tboot\tboot.service\t-\tnone\n", &[]);
        touch_fixture(&fixture.system_units.join("boot.service"));
        std::fs::create_dir_all(&fixture.runtime).unwrap();
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--system"]), EXIT_OK);
        assert_eq!(
            command_lines(&fixture.runner),
            "systemctl is-enabled --quiet boot.service"
        );
    }

    #[test]
    fn systemd_existing_user_baseline_preserves_choices() {
        let mut fixture = new_systemd_fixture(
            "idle\tuser\tsession\tidle.service\t-\tpreserve\nbt-agent\tuser\tsession\tbt-agent.service\t-\tpreserve\n",
            &[("WAYLAND_DISPLAY", "wayland-1")],
        );
        touch_fixture(&fixture.state.join("redku").join("welcome-seen"));
        touch_fixture(&fixture.user_units.join("idle.service"));
        touch_fixture(&fixture.user_units.join("bt-agent.service"));

        assert_eq!(
            svc(&mut fixture.app, &["reconcile", "--user", "--check"]),
            EXIT_FALSE
        );
        assert!(!fixture
            .state
            .join("redku")
            .join("service-manifest")
            .exists());

        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);
        assert!(fixture.runner.commands().is_empty());
        for id in ["idle", "bt-agent"] {
            assert!(fixture
                .state
                .join("redku")
                .join("service-manifest")
                .join(format!("{id}-enabled"))
                .exists());
        }
    }

    #[test]
    fn systemd_fresh_user_enables_without_wayland() {
        let mut fixture =
            new_systemd_fixture("shell\tuser\tsession\tshell.service\t-\tpreserve\n", &[]);
        touch_fixture(&fixture.user_units.join("shell.service"));
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);
        assert_eq!(
            command_lines(&fixture.runner),
            "systemctl --user enable shell.service"
        );
    }

    #[test]
    fn systemd_baseline_without_session_rows_settles() {
        let mut fixture =
            new_systemd_fixture("shell\tuser\tsession-global\tshell.service\t-\tnone\n", &[]);
        touch_fixture(&fixture.state.join("redku").join("welcome-seen"));
        touch_fixture(&fixture.user_units.join("shell.service"));
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);
        assert_eq!(
            svc(&mut fixture.app, &["reconcile", "--user", "--check"]),
            EXIT_OK
        );
    }

    #[test]
    fn systemd_existing_baseline_enables_later_rows() {
        let mut fixture =
            new_systemd_fixture("idle\tuser\tsession\tidle.service\t-\tpreserve\n", &[]);
        touch_fixture(&fixture.state.join("redku").join("welcome-seen"));
        touch_fixture(&fixture.user_units.join("idle.service"));
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);

        fixture.app.set_service_manifest(write_manifest_fixture(
            "idle\tuser\tsession\tidle.service\t-\tpreserve\nadded\tuser\tsession\tadded.service\t-\tpreserve\n",
        ));
        touch_fixture(&fixture.user_units.join("added.service"));
        fixture.runner.clear_commands();
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);
        assert_eq!(
            command_lines(&fixture.runner),
            "systemctl --user enable added.service"
        );
    }

    #[test]
    fn systemd_user_starts_only_with_wayland() {
        let mut fixture = new_systemd_fixture(
            "shell\tuser\tsession\tshell.service\t-\tpreserve\n",
            &[("WAYLAND_DISPLAY", "wayland-1")],
        );
        touch_fixture(&fixture.user_units.join("shell.service"));
        assert_eq!(svc(&mut fixture.app, &["reconcile", "--user"]), EXIT_OK);
        assert_eq!(
            command_lines(&fixture.runner),
            "systemctl --user enable --now shell.service"
        );
    }

    #[test]
    fn runit_user_roster_writes_and_starts_only_new_session_services() {
        let root = temp_dir("svc-runit-roster");
        let manifest = write_manifest_fixture(
            "existing\tuser\tsession\t-\texisting\tpreserve\nadded\tuser\tsession-global\t-\tadded\tnone\nrequired\tuser\tsession-global\t-\trequired\tnone\ndisabled\tuser\tsession\t-\tdisabled\tpreserve\nmanual\tuser\ton-demand\t-\tmanual\tpreserve\n",
        );
        let service_root = root.join("service");
        for name in ["existing", "added", "required", "disabled", "manual"] {
            touch_fixture(&service_root.join(name).join("down"));
            touch_fixture(&service_root.join(name).join("supervise").join("stat"));
        }
        touch_fixture(
            &service_root
                .join("disabled")
                .join(RUNIT_USER_DISABLED_MARKER),
        );
        touch_fixture(
            &service_root
                .join("required")
                .join(RUNIT_USER_DISABLED_MARKER),
        );
        std::fs::write(service_root.join(".redku-session-services"), "existing\n").unwrap();

        let runner = FakeRunner::new();
        let runner_clone = runner.clone();
        let home = root.join("home");
        let (mut app, _, _) = test_app(
            runner,
            &[
                ("REDKU_HOST_INIT", "runit"),
                ("HOME", home.to_str().unwrap()),
            ],
        );
        app.set_service_manifest(manifest);
        app.set_user_service_dir(service_root.to_string_lossy().into_owned());
        assert_eq!(svc(&mut app, &["reconcile", "--user"]), EXIT_OK);
        let body = std::fs::read_to_string(service_root.join(".redku-session-services")).unwrap();
        assert_eq!(body, "existing\nadded\nrequired\n");
        assert_eq!(
            command_lines(&runner_clone),
            format!(
                "sv up {}\nsv up {}",
                service_root.join("added").display(),
                service_root.join("required").display()
            )
        );
        for name in ["added", "required"] {
            assert!(
                !service_root.join(name).join("down").exists(),
                "{name} stayed parked"
            );
        }
        for name in ["disabled", "manual"] {
            assert!(
                service_root.join(name).join("down").exists(),
                "{name} was enabled"
            );
        }
    }

    #[test]
    fn runit_system_reconcile_links_boot_services_once() {
        let root = temp_dir("svc-runit-system");
        let manifest = write_manifest_fixture(
            "always\tsystem\tboot\t-\talways\tnone\nonce\tsystem\tenable-once\t-\tonce\tpreserve\nmanual\tsystem\ton-demand\t-\tmanual\tpreserve\n",
        );
        let definitions = root.join("sv");
        for name in ["always", "once", "manual"] {
            std::fs::create_dir_all(definitions.join(name)).unwrap();
        }
        let (mut app, _, _) = test_app(FakeRunner::new(), &[("REDKU_HOST_INIT", "runit")]);
        app.set_uid(0);
        app.set_service_manifest(manifest);
        app.set_system_service_dir(definitions.to_string_lossy().into_owned());
        app.set_system_boot_dir(root.join("boot").to_string_lossy().into_owned());
        app.set_system_live_dir(root.join("live").to_string_lossy().into_owned());
        app.set_service_state_dir(root.join("state").to_string_lossy().into_owned());

        assert_eq!(svc(&mut app, &["reconcile", "--system"]), EXIT_OK);
        for name in ["always", "once"] {
            let target = std::fs::read_link(root.join("boot").join(name)).unwrap();
            assert_eq!(target, definitions.join(name), "{name}");
        }
        assert!(root.join("boot").join("manual").symlink_metadata().is_err());
    }
}
