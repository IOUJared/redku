//! Runs the real `redku-host app-prewarm files` binary against a scripted wm
//! provider stub: proves the warm window is parked, the watcher turns the
//! parked window's navigation (or a second window) into move+focus+close, an
//! early-navigated window is surfaced instead of parked, and the timeout
//! closes the parked window and exits.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "redku-host-prewarm-{tag}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn frame(windows: &[String]) -> String {
    format!(
        r#"{{"kind":"windows","focusedOutput":"DP-1","workspaces":[{{"id":"1","name":"1","output":"DP-1","index":1,"active":true,"windows":0}},{{"id":"special:redku-file-warmup","name":"special:redku-file-warmup","special":true,"windows":1}}],"windows":[{}]}}"#,
        windows.join(",")
    )
}

fn window(id: &str, title: &str, workspace: &str) -> String {
    format!(
        r#"{{"id":"{id}","appId":"org.gnome.Nautilus","title":"{title}","workspace":"{workspace}","focusOrder":1}}"#
    )
}

/// `watch_body` is the shell body of the provider's `watch` arm (it should
/// print frame lines to stdout).
fn setup(tag: &str, watch_body: &str, nautilus_body: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = unique_dir(tag);
    let bin = dir.join("bin");
    let runtime = dir.join("run");
    let home = dir.join("home");
    let config = dir.join("config");
    for path in [&bin, &runtime, &home, &config] {
        fs::create_dir_all(path).unwrap();
    }
    let nautilus_log = dir.join("nautilus.args");
    write_exec(
        &bin.join("nautilus"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n{}\n",
            nautilus_log.display(),
            nautilus_body
        ),
    );
    let act_log = dir.join("acts.log");
    let provider = format!(
        r#"#!/bin/sh
case "$1" in
caps)
  printf '%s\n' '{{"name":"hyprland","supports":["workspaces"],"workspaceModel":"fixed","foreignApis":[],"settingDomains":[]}}'
  ;;
state)
  printf '%s\n' '{{"focusedOutput":"DP-1","workspaces":[{{"id":"1","name":"1","output":"DP-1","active":true,"windows":0}}],"windows":[]}}'
  ;;
watch)
{watch_body}
  ;;
act)
  shift
  printf '%s\n' "$*" >> '{act}'
  ;;
esac
"#,
        watch_body = watch_body,
        act = act_log.display(),
    );
    write_exec(&bin.join("redku-wm-hyprland"), &provider);
    (dir, bin, runtime, act_log)
}

fn run_prewarm(
    dir: &Path,
    bin: &Path,
    runtime: &Path,
    extra_env: &[(&str, &str)],
) -> std::process::Output {
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let mut command = Command::new(env!("CARGO_BIN_EXE_redku-host"));
    command
        .args(["app-prewarm", "files"])
        .env("PATH", path)
        .env("HOME", dir.join("home"))
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("REDKU_WM", "hyprland")
        .env("REDKU_FILE_PREWARM_TIMEOUT", "5");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().unwrap()
}

fn acts(act_log: &Path) -> Vec<String> {
    fs::read_to_string(act_log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn emit(windows: &[String]) -> String {
    format!("printf '%s\\n' '{}'", frame(windows))
}

#[test]
fn prewarm_parks_ruleless_window_and_claims_on_navigation() {
    let steps = [
        emit(&[window("w1", "Redku File Warmup", "1")]),
        "sleep 0.05".to_string(),
        emit(&[window(
            "w1",
            "Redku File Warmup",
            "special:redku-file-warmup",
        )]),
        // The real provider emits an unfiltered ready frame right after the
        // initial snapshot; it must not be mistaken for the warm window
        // vanishing (which would close the parked window and exit).
        "printf '%s\\n' '{\"kind\":\"ready\"}'".to_string(),
        "sleep 0.05".to_string(),
        emit(&[window("w1", "Home", "special:redku-file-warmup")]),
    ]
    .join("\n  ");
    let (dir, bin, runtime, act_log) = setup("reuse", &steps, "");
    let out = run_prewarm(&dir, &bin, &runtime, &[("REDKU_FILE_PREWARM_TIMEOUT", "5")]);
    assert!(
        out.status.success(),
        "watcher failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let spawned = fs::read_to_string(dir.join("nautilus.args")).unwrap_or_default();
    assert!(
        spawned.contains("Redku File Warmup"),
        "warm Nautilus must open the marker folder, got {spawned:?}"
    );
    let lines = acts(&act_log);
    assert!(
        lines.contains(&"window.moveToWorkspace w1 special:redku-file-warmup".to_string()),
        "ruleless warm window must be parked by id: {lines:?}"
    );
    assert!(
        lines.contains(&"window.moveToWorkspace w1 1".to_string()),
        "navigated window must move to active workspace: {lines:?}"
    );
    assert!(
        lines.contains(&"window.focus w1".to_string()),
        "navigated window must be focused: {lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.starts_with("window.close")),
        "reused parked window must stay open: {lines:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prewarm_claims_second_window_and_closes_parked_one() {
    let two = frame(&[
        window("w1", "Redku File Warmup", "special:redku-file-warmup"),
        window("w2", "Chargement…", "1"),
    ]);
    let steps = format!(
        "{}\n  sleep 0.05\n  printf '%s\\n' '{}'",
        emit(&[window(
            "w1",
            "Redku File Warmup",
            "special:redku-file-warmup"
        )]),
        two
    );
    let (dir, bin, runtime, act_log) = setup("second", &steps, "");
    let out = run_prewarm(&dir, &bin, &runtime, &[]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = acts(&act_log);
    assert!(
        lines.contains(&"window.moveToWorkspace w2 1".to_string()),
        "{lines:?}"
    );
    assert!(lines.contains(&"window.focus w2".to_string()), "{lines:?}");
    assert!(lines.contains(&"window.close w1".to_string()), "{lines:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prewarm_timeout_closes_parked_window_and_exits() {
    let steps = format!(
        "{}\n  sleep 5",
        emit(&[window(
            "w1",
            "Redku File Warmup",
            "special:redku-file-warmup"
        )])
    );
    let (dir, bin, runtime, act_log) = setup("timeout", &steps, "");
    let started = Instant::now();
    let out = run_prewarm(&dir, &bin, &runtime, &[("REDKU_FILE_PREWARM_TIMEOUT", "1")]);
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "timeout must end the watcher promptly, took {elapsed:?}"
    );
    let lines = acts(&act_log);
    assert!(
        lines.contains(&"window.close w1".to_string()),
        "timeout must close the parked window: {lines:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prewarm_survives_blank_and_malformed_provider_lines() {
    // Blank/garbage lines must be skipped without blocking past the
    // watcher deadline: after them the provider stalls, so only the
    // 1s timeout can end the watcher (and close the parked window).
    let steps = format!(
        "{}\n  printf '\\n'\n  printf 'not json\\n'\n  sleep 5",
        emit(&[window(
            "w1",
            "Redku File Warmup",
            "special:redku-file-warmup"
        )])
    );
    let (dir, bin, runtime, act_log) = setup("malformed", &steps, "");
    let started = Instant::now();
    let out = run_prewarm(&dir, &bin, &runtime, &[("REDKU_FILE_PREWARM_TIMEOUT", "1")]);
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "malformed lines must not stall past the deadline, took {elapsed:?}"
    );
    let lines = acts(&act_log);
    assert!(
        lines.contains(&"window.close w1".to_string()),
        "timeout must close the parked window: {lines:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prewarm_never_parks_early_navigated_home_window() {
    // The stub Nautilus records its pid; the provider prints the window
    // already titled Home on workspace 1 as the watcher's first frame (the
    // exact race the old watcher hid on the special workspace).
    let pidfile = unique_dir("early-pid").join("pid");
    let watch_body = format!(
        "for i in $(seq 1 200); do [ -s '{p}' ] && break; sleep 0.01; done\n  pid=$(cat '{p}' 2>/dev/null || echo 0)\n  printf '{{\"kind\":\"windows\",\"focusedOutput\":\"DP-1\",\"workspaces\":[{{\"id\":\"1\",\"name\":\"1\",\"output\":\"DP-1\",\"active\":true,\"windows\":0}}],\"windows\":[{{\"id\":\"w1\",\"appId\":\"org.gnome.Nautilus\",\"title\":\"Home\",\"workspace\":\"1\",\"pid\":%s,\"focusOrder\":1}}]}}\\n' \"$pid\"\n  sleep 5",
        p = pidfile.display()
    );
    let nautilus_body = format!("printf '%s' \"$$\" > '{}'\nsleep 2", pidfile.display());
    let (dir, bin, runtime, act_log) = setup("early", &watch_body, &nautilus_body);
    let started = Instant::now();
    let out = run_prewarm(
        &dir,
        &bin,
        &runtime,
        &[
            ("REDKU_FILE_PREWARM_GRACE_MS", "150"),
            ("REDKU_FILE_PREWARM_TIMEOUT", "5"),
        ],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = acts(&act_log);
    assert!(
        lines.is_empty(),
        "an already visible early window must never be moved, focused, closed, or parked after the grace: {lines:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "release must end the watcher instead of lingering: {:?}",
        started.elapsed()
    );
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(pidfile.parent().unwrap());
}
