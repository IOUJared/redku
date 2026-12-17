//! Whether the desktop loads, mirroring
//! `doctor/reconcile_shell_load.go`: a shell config that fails to
//! load is a black screen. The current supervised attempt's log is
//! authoritative; without its success marker, a live shell child
//! must survive the daemon's three-second crash window. Repair
//! puts shipped files back and moves breaking user overrides
//! aside, then restarts the shell.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) fn reconcile_shell_load(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    // A process in /proc is not proof that the desktop loaded: the
    // supervisor publishes a Quickshell child while it is parsing
    // QML, then respawns it after an immediate load failure.
    let mut report = String::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut live_since: Option<Instant> = None;
    let mut live_pid = 0i32;
    loop {
        let log = (hooks.shell_load_log)();
        if is_load_failure(&log) {
            report = log;
            break;
        }
        let now = Instant::now();
        let shells = (hooks.live_shell_instances)();
        if !shells.is_empty() {
            if log.contains("Configuration Loaded") {
                return super::ok_res(redku_i18n::t("the desktop is loaded"));
            }
            if live_pid != shells[0].pid {
                live_pid = shells[0].pid;
                // Measure the crash window from the process's own start,
                // not from when doctor first noticed it: a shell already
                // older than the window has survived it.
                live_since = Some(observed_since(now, (hooks.shell_proc_age)(shells[0].pid)));
            }
            if now.duration_since(live_since.unwrap_or(now)) >= (hooks.shell_load_stable_window)() {
                return super::ok_res(redku_i18n::t("the desktop is loaded"));
            }
        } else {
            live_pid = 0;
            live_since = None;
        }
        if now >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    if report.is_empty() {
        report = probe_config(hooks);
    }
    if report.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no desktop is running and no load error was reported",
        ));
    }
    // A compiled module built against a newer Qt than the one
    // running is refused by Qt itself: only the system update fixes
    // that.
    if let Some((plugin, built)) = qt_plugin_mismatch(&report) {
        return super::warn_res(redku_i18n::tf(
            "the desktop cannot load: %s was built against Qt %s but this system runs Qt %s",
            &[&plugin, &built, &running_qt(hooks)],
        ))
        .with_fix(system_package_upgrade_advice(hooks));
    }

    // "quickshell/shell/services" when the loader named the module,
    // the whole config tree when it named nothing.
    let scope = failing_scope(&report);
    let blamed = blamed_file(&report);

    let overrides = broken_overrides(&scope);
    let stale = stale_managed(&scope);
    if overrides.is_empty() && stale.is_empty() {
        return super::warn_res(redku_i18n::tf(
            "the desktop cannot load%s, and every file under %s matches the shipped one",
            &[&blamed, &scope],
        ))
        .with_fix(redku_i18n::t(
            "redku update takes a release with the fix; redku rollback returns to the last working snapshot",
        ));
    }

    if check_only {
        return super::would_res(redku_i18n::tf(
            "the desktop cannot load%s: %s",
            &[&blamed, &change_summary(&overrides, &stale)],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor puts the shipped files back and restarts the shell",
        ));
    }
    for path in &overrides {
        let broken = format!("{}.broken", path.to_string_lossy());
        if let Err(err) = std::fs::rename(path, &broken) {
            return super::fail_res(redku_i18n::tf(
                "could not move the override %s aside: %v",
                &[&path.to_string_lossy(), &err],
            ));
        }
    }
    let restored = match restore_shipped(&stale) {
        Ok(restored) => restored,
        Err(err) => {
            return super::fail_res(redku_i18n::tf("could not restore %s: %v", &[&scope, &err]))
                .with_fix(redku_i18n::t("redku materialize, then restart the shell"));
        }
    };
    let _ = (hooks.service)(&["--user", "restart", "redku-shell"]);
    super::fixed_res(redku_i18n::tf(
        "the desktop could not load; %s and restarted the shell",
        &[&repair_summary(&overrides, &restored)],
    ))
}

/// When this doctor run first observed the shell: adjusted back to the
/// process's own start when its age is known.
fn observed_since(now: Instant, age: Option<Duration>) -> Instant {
    age.and_then(|age| now.checked_sub(age)).unwrap_or(now)
}

/// The current supervised attempt's combined output. The daemon
/// truncates it on every start, so a stale failure cannot outlive
/// its attempt.
pub(crate) fn shell_load_log() -> String {
    let log = PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku/surfaces/shell.log");
    std::fs::read_to_string(log).unwrap_or_default()
}

/// Loads the config once, for a box whose daemon kept no log. A
/// failed load exits with its full report, but a config that loads
/// stays up as a desktop, so the probe stops once it says so.
pub(crate) fn probe_config(hooks: &super::Hooks) -> String {
    if crate::sys::look_path("qs").is_none() {
        return String::new();
    }
    let mut command = std::process::Command::new("qs");
    command.args(["-c", "shell"]);
    let out = super::bounded_probe::run_bounded_probe(
        &mut command,
        (hooks.shell_probe_window)(),
        &|text| text.contains("Configuration Loaded"),
    );
    if is_load_failure(&out) {
        out
    } else {
        String::new()
    }
}

pub(crate) fn is_load_failure(text: &str) -> bool {
    text.contains("Failed to load configuration") || text.contains("Unrecognized pragma")
}

/// The plugin Qt refused for being built against a newer Qt minor,
/// and that minor, or None when the report holds no such refusal.
pub(crate) fn qt_plugin_mismatch(report: &str) -> Option<(String, String)> {
    // The plugin '<path>' uses incompatible Qt library. (<major.minor>...)
    let marker = "The plugin '";
    let start = report.find(marker)?;
    let rest = &report[start + marker.len()..];
    let end = rest.find('\'')?;
    let plugin = &rest[..end];
    let after = &rest[end..];
    let version_start = after.find("incompatible Qt library. (")?;
    let numbers = &after[version_start + "incompatible Qt library. (".len()..];
    let minor: String = numbers
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let version: String = minor.split('.').take(2).collect::<Vec<_>>().join(".");
    if version.is_empty() {
        return None;
    }
    Some((plugin.to_string(), version))
}

fn system_package_upgrade_advice(hooks: &super::Hooks) -> String {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "dnf" => redku_i18n::tf(
            "sudo %s upgrade --refresh brings Qt up to date, then the shell loads again",
            &[&super::dnf_command()],
        ),
        Ok(manager) if manager == "xbps" => {
            redku_i18n::t("sudo xbps-install -Su brings Qt up to date, then the shell loads again")
                .to_string()
        }
        _ => redku_i18n::t("sudo pacman -Syu brings Qt up to date, then the shell loads again")
            .to_string(),
    }
}

/// The installed qt6-base version, or "an older one" when the
/// native package database cannot say.
fn running_qt(hooks: &super::Hooks) -> String {
    if let Some(version) = (hooks.report_package_version)("qt6-base") {
        let version = version.trim();
        if !version.is_empty() {
            return version.split('-').next().unwrap_or(version).to_string();
        }
    }
    redku_i18n::t("an older one").to_string()
}

/// The config-relative directory to repair.
pub(crate) fn failing_scope(report: &str) -> String {
    const TREE: &str = "quickshell";
    if let Some(module) = qml_module_error(report) {
        let mut path = PathBuf::from(TREE);
        for part in module.split('.') {
            path.push(part);
        }
        return path.to_string_lossy().into_owned();
    }
    if let Some((file, _line, _reason)) = parse_qml_error(report) {
        if let Some(rel) = shell_config_rel(Path::new(&file).parent().unwrap_or(Path::new(""))) {
            return rel;
        }
    }
    TREE.to_string()
}

fn blamed_file(report: &str) -> String {
    if let Some((file, line, reason)) = parse_qml_error(report) {
        if !line.is_empty() {
            return redku_i18n::tf(" (%s line %s: %s)", &[&file, &line, &reason]);
        }
        return format!(" ({file}: {reason})");
    }
    if let Some(module) = qml_module_error(report) {
        return redku_i18n::tf(" (%s did not load)", &[&module]);
    }
    String::new()
}

fn qml_module_error(report: &str) -> Option<String> {
    // module "<id>" is not installed
    let marker = "module \"";
    let start = report.find(marker)?;
    let rest = &report[start + marker.len()..];
    let end = rest.find('"')?;
    let module = &rest[..end];
    if rest[end..].starts_with("\" is not installed") {
        Some(module.to_string())
    } else {
        None
    }
}

/// The last cause is the file that broke; the ones above it are the
/// imports that could not resolve because of it.
pub(crate) fn parse_qml_error(report: &str) -> Option<(String, String, String)> {
    let mut found: Option<(String, String, String)> = None;
    for line in report.lines() {
        let trimmed = line.trim();
        let Some(cause_start) = trimmed.find("caused by file://") else {
            continue;
        };
        let cause = &trimmed[cause_start + "caused by file://".len()..];
        // file[:line:col]: reason  — file ends at '[' or at ": ".
        let (file, line_no, reason) = if let Some(bracket) = cause.find('[') {
            let file = &cause[..bracket];
            let after = &cause[bracket + 1..];
            let line_digits: String = after
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            let reason = after
                .split_once("]: ")
                .map(|(_, rest)| rest.trim().to_string())
                .unwrap_or_default();
            let line_no = if line_digits == "-1" {
                String::new()
            } else {
                line_digits
            };
            (file.to_string(), line_no, reason)
        } else if let Some(colon) = cause.find(": ") {
            (
                cause[..colon].to_string(),
                String::new(),
                cause[colon + 2..].trim().to_string(),
            )
        } else {
            continue;
        };
        found = Some((file, line_no, reason));
    }
    found
}

/// The user's own files under the failing scope. They win over the
/// shipped tree, so one of them can hold the desktop down on its own.
fn broken_overrides(scope: &str) -> Vec<PathBuf> {
    let root = PathBuf::from(crate::sys::user_edits_dir()).join(scope);
    walk_files(&root)
}

/// Shipped files the live tree no longer matches: an old release
/// left behind, or a hand edit made in place.
fn stale_managed(scope: &str) -> Vec<String> {
    let base = PathBuf::from(crate::sys::base_config_dir());
    let cfg = PathBuf::from(crate::sys::config_home());
    let mut out = Vec::new();
    for path in walk_files(&base.join(scope)) {
        let Ok(rel) = path.strip_prefix(&base) else {
            continue;
        };
        let want = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        match std::fs::read(cfg.join(rel)) {
            Ok(have) if have == want => {}
            _ => out.push(rel.to_string_lossy().into_owned()),
        }
    }
    out
}

fn restore_shipped(rels: &[String]) -> Result<Vec<String>, String> {
    let base = PathBuf::from(crate::sys::base_config_dir());
    let cfg = PathBuf::from(crate::sys::config_home());
    let mut done = Vec::new();
    for rel in rels {
        let dst = cfg.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        crate::sys::copy_file(&base.join(rel).to_string_lossy(), &dst.to_string_lossy())?;
        done.push(rel.clone());
    }
    Ok(done)
}

fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// An absolute path's path under ~/.config, or "" when it lives
/// elsewhere (a checkout, a system module).
fn shell_config_rel(path: &Path) -> Option<String> {
    let cfg = PathBuf::from(crate::sys::config_home());
    let rel = path.strip_prefix(&cfg).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    Some(rel.to_string_lossy().into_owned())
}

fn change_summary(overrides: &[PathBuf], stale: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !overrides.is_empty() {
        let n = overrides.len();
        parts.push(redku_i18n::tf(
            "%s %s the shipped desktop",
            &[&plural(n, "file"), &pick(n, "overrides", "override")],
        ));
    }
    if !stale.is_empty() {
        let n = stale.len();
        parts.push(redku_i18n::tf(
            "%s %s the shipped desktop",
            &[
                &plural(n, "file"),
                &pick(n, "does not match", "do not match"),
            ],
        ));
    }
    parts.join(" and ")
}

fn repair_summary(overrides: &[PathBuf], restored: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !overrides.is_empty() {
        parts.push(redku_i18n::tf(
            "moved %s of yours aside (kept as .broken)",
            &[&plural(overrides.len(), "override")],
        ));
    }
    if !restored.is_empty() {
        parts.push(redku_i18n::tf(
            "put %s back",
            &[&plural(restored.len(), "shipped file")],
        ));
    }
    if parts.is_empty() {
        return redku_i18n::t("found nothing to put back").to_string();
    }
    parts.join(", ")
}

fn pick(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        one.to_string()
    } else {
        many.to_string()
    }
}

fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qml_error_takes_the_real_cause() {
        let report = "ERROR: caused by file:///home/u/.config/quickshell/shell/services/Media.qml[76:1]: Syntax error\nERROR: caused by file:///home/u/.config/quickshell/shell/shell.qml[13:1]: module \"shell.services\" is not installed\n";
        let (file, line, reason) = parse_qml_error(report).unwrap();
        // The LAST cause wins in Go's loop, which here is shell.qml; but
        // the blamed cause is the last match overall.
        assert!(file.ends_with("shell.qml"), "{file}");
        assert_eq!(line, "13");
        assert!(reason.contains("not installed"), "{reason}");
    }

    #[test]
    fn failing_scope_narrows_to_the_module() {
        let scope = failing_scope("module \"shell.services\" is not installed");
        assert_eq!(scope, "quickshell/shell/services");
        assert_eq!(failing_scope(""), "quickshell");
    }

    #[test]
    fn qt_plugin_mismatch_cases() {
        let report = "The plugin '/usr/lib/qt6/qml/Ryoku/Blobs/libryoku-blobsplugin.so' uses incompatible Qt library. (6.12.0) [release]";
        let (plugin, built) = qt_plugin_mismatch(report).unwrap();
        assert!(plugin.ends_with("libryoku-blobsplugin.so"), "{plugin}");
        assert_eq!(built, "6.12");
        assert!(qt_plugin_mismatch("nothing here").is_none());
    }

    #[test]
    fn is_load_failure_cases() {
        assert!(is_load_failure("Failed to load configuration"));
        assert!(is_load_failure("Unrecognized pragma"));
        assert!(!is_load_failure("Configuration Loaded"));
    }

    #[test]
    fn crash_window_counts_from_process_start() {
        let now = Instant::now();
        let earlier = observed_since(now, Some(Duration::from_secs(10)));
        assert!(now.duration_since(earlier) >= Duration::from_secs(10));
        assert_eq!(observed_since(now, None), now);
    }

    fn shell_hooks(window: Duration, age: Option<Duration>) -> super::super::Hooks {
        super::super::Hooks {
            shell_load_log: std::rc::Rc::new(String::new),
            live_shell_instances: std::rc::Rc::new(|| {
                vec![super::super::shell_instances::ShellInstance {
                    pid: 4242,
                    ppid: 1,
                    config: "shell".to_string(),
                }]
            }),
            shell_proc_age: std::rc::Rc::new(move |_| age),
            shell_load_stable_window: std::rc::Rc::new(move || window),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn old_shell_clears_the_crash_window_without_sleeping() {
        // Would fail under the old behaviour: a shell started long before
        // this doctor run used to wait out the full window (10 s here).
        let started = Instant::now();
        let result = reconcile_shell_load(
            true,
            &shell_hooks(Duration::from_secs(10), Some(Duration::from_secs(60))),
        );
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "waited {:?} for an old shell",
            started.elapsed()
        );
    }

    #[test]
    fn young_shell_still_waits_out_the_crash_window() {
        let started = Instant::now();
        let result = reconcile_shell_load(
            true,
            &shell_hooks(Duration::from_millis(150), Some(Duration::ZERO)),
        );
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(150),
            "returned too early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "waited too long: {elapsed:?}"
        );
    }

    #[test]
    fn unknown_shell_age_falls_back_to_the_full_window() {
        let started = Instant::now();
        let result = reconcile_shell_load(true, &shell_hooks(Duration::from_millis(150), None));
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
        assert!(
            started.elapsed() >= Duration::from_millis(150),
            "unreadable /proc skipped the crash window"
        );
    }
}
