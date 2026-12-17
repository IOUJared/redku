//! Hyprland's runtime layout: the instance signature, the two sockets, and
//! the one way this provider talks to the compositor. Mirrors
//! `ryoku/wm/hyprland/session.go`; `dispatch` goes over the request socket
//! directly because it is the keybind hot path, while the remaining commands
//! keep using hyprctl.
//!
//! The signature rebind matters because the shell daemon restarts
//! mid-session from an environment that can still name a compositor that
//! exited days ago. Resolving the live signature into this process fixes
//! every later fork.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The compositor operations every verb shares. Production is
/// `HyprctlCompositor`; tests substitute a recording fake (the role Go's
/// swapped `ctl`/`query`/`aliveCheck` vars played).
pub trait Compositor: Send + Sync {
    /// Runs any hyprctl command (state-changing or top-level reads).
    fn ctl(&self, args: &[String]) -> Result<Vec<u8>, String>;
    /// A `hyprctl -j` state read over the request socket.
    fn query(&self, args: &[String]) -> Result<Vec<u8>, String>;
    /// Whether a Hyprland session answers.
    fn alive(&self) -> bool;
}

pub fn run_dir() -> PathBuf {
    run_dir_from(std::env::var("XDG_RUNTIME_DIR").ok())
}

fn run_dir_from(runtime: Option<String>) -> PathBuf {
    match runtime {
        Some(dir) if !dir.is_empty() => Path::new(&dir).join("hypr"),
        _ => Path::new("/tmp").join("hypr"),
    }
}

pub fn socket_alive(sig: &str) -> bool {
    socket_alive_in(&run_dir(), sig)
}

fn socket_alive_in(dir: &Path, sig: &str) -> bool {
    if sig.is_empty() {
        return false;
    }
    std::os::unix::net::UnixStream::connect(dir.join(sig).join(".socket.sock")).is_ok()
}

/// Picks the newest instance by socket mtime, so the current login wins
/// over stale leftovers. Empty when none answer.
fn live_signature_in(dir: &Path, alive: &dyn Fn(&str) -> bool) -> String {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut best = String::new();
    let mut best_mod: Option<SystemTime> = None;
    for entry in entries.flatten() {
        if entry.file_type().map(|ft| !ft.is_dir()).unwrap_or(true) {
            continue;
        }
        let sig = entry.file_name().to_string_lossy().into_owned();
        let Ok(fi) = std::fs::metadata(dir.join(&sig).join(".socket.sock")) else {
            continue;
        };
        if !alive(&sig) {
            continue;
        }
        let modified = fi.modified().ok();
        let newer = match (modified, best_mod) {
            (Some(mod_time), Some(best_time)) => mod_time > best_time,
            _ => best.is_empty(),
        };
        if newer {
            best = sig;
            best_mod = modified;
        }
    }
    best
}

/// Idempotent and cheap: the alive case is one local dial.
pub fn ensure_live_signature() {
    let current = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    if socket_alive(&current) {
        return;
    }
    let dir = run_dir();
    let live = live_signature_in(&dir, &|sig| socket_alive_in(&dir, sig));
    if !live.is_empty() {
        std::env::set_var("HYPRLAND_INSTANCE_SIGNATURE", live);
    }
}

/// Prefers whichever socket layout exists, so a login-time race retries
/// the right place. Empty when no signature is set.
pub fn event_socket_path() -> PathBuf {
    event_socket_path_in(
        &std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default(),
        std::env::var("XDG_RUNTIME_DIR").ok(),
    )
}

fn event_socket_path_in(sig: &str, runtime: Option<String>) -> PathBuf {
    if sig.is_empty() {
        return PathBuf::new();
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(dir) = runtime.filter(|value| !value.is_empty()) {
        candidates.push(Path::new(&dir).join("hypr").join(sig).join(".socket2.sock"));
    }
    candidates.push(
        Path::new("/tmp")
            .join("hypr")
            .join(sig)
            .join(".socket2.sock"),
    );
    for candidate in &candidates {
        if candidate.exists() {
            return candidate.clone();
        }
    }
    candidates.into_iter().next().unwrap_or_default()
}

/// The production compositor: the request socket (`query.rs`) for JSON reads
/// and dispatch, hyprctl for every other command.
pub struct HyprctlCompositor;

impl Compositor for HyprctlCompositor {
    fn ctl(&self, args: &[String]) -> Result<Vec<u8>, String> {
        if args.first().map(String::as_str) == Some("dispatch") {
            ensure_live_signature();
            return crate::query::socket_ctl(args);
        }
        run_ctl(args)
    }

    fn query(&self, args: &[String]) -> Result<Vec<u8>, String> {
        crate::query::socket_query(args)
    }

    fn alive(&self) -> bool {
        live()
    }
}

/// The single choke point for every compositor command.
pub fn run_ctl(args: &[String]) -> Result<Vec<u8>, String> {
    ensure_live_signature();
    let output = std::process::Command::new("hyprctl")
        .args(args)
        .output()
        .map_err(|err| format!("hyprctl {}: {err}", args.join(" ")))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let message = String::from_utf8_lossy(&output.stderr);
    let message = message.trim();
    if message.is_empty() {
        Err(format!("hyprctl {}: {}", args.join(" "), output.status))
    } else {
        Err(format!(
            "hyprctl {}: {}: {message}",
            args.join(" "),
            output.status
        ))
    }
}

/// One Lua dispatcher expression (`hyprctl dispatch` wraps it as
/// `hl.dispatch(<expr>)`).
pub fn dispatch(c: &dyn Compositor, expr: &str) -> Result<(), String> {
    c.ctl(&["dispatch".to_string(), expr.to_string()])?;
    Ok(())
}

/// A live config change via `hyprctl eval` (the Lua parser rejects the
/// `keyword` command).
pub fn eval_lua(c: &dyn Compositor, expr: &str) -> Result<(), String> {
    c.ctl(&["eval".to_string(), expr.to_string()])?;
    Ok(())
}

/// Lets verbs fail fast instead of hanging on a dead socket.
pub fn live() -> bool {
    ensure_live_signature();
    socket_alive(&std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default())
}

pub fn process_environment_value(data: &[u8], key: &str) -> String {
    let prefix = format!("{key}=");
    for field in data.split(|byte| *byte == 0) {
        if let Some(value) = field.strip_prefix(prefix.as_bytes()) {
            return String::from_utf8_lossy(value).into_owned();
        }
    }
    String::new()
}

/// The `environment` verb: exports only this provider's opaque session
/// handle from another process's environment.
pub fn run_environment(args: &[String], root: &Path, out: &mut dyn Write) -> Result<(), String> {
    if args.len() != 1 {
        return Err("environment: expected one process id".to_string());
    }
    let pid: i64 = args[0]
        .parse()
        .map_err(|_| format!("environment: invalid process id {:?}", args[0]))?;
    if pid <= 0 {
        return Err(format!("environment: invalid process id {:?}", args[0]));
    }
    let mut data = Vec::new();
    std::fs::File::open(root.join(pid.to_string()).join("environ"))
        .and_then(|mut file| file.read_to_end(&mut data))
        .map_err(|err| format!("environment: read process {pid}: {err}"))?;
    let value = process_environment_value(&data, "HYPRLAND_INSTANCE_SIGNATURE");
    if !value.is_empty() {
        out.write_all(format!("HYPRLAND_INSTANCE_SIGNATURE={value}").as_bytes())
            .and_then(|_| out.write_all(&[0]))
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_exports_only_the_provider_handle() {
        let dir = std::env::temp_dir().join(format!("redku-wm-env-test-{}", std::process::id()));
        let proc_dir = dir.join("4242");
        std::fs::create_dir_all(&proc_dir).unwrap();
        let mut data = Vec::new();
        data.extend_from_slice(b"PATH=/usr/bin\0XDG_SESSION_ID=3\0SECRET=hunter2\0");
        data.extend_from_slice(b"HYPRLAND_INSTANCE_SIGNATURE=session-nine\0");
        std::fs::write(proc_dir.join("environ"), &data).unwrap();
        let mut out: Vec<u8> = Vec::new();
        run_environment(&["4242".to_string()], &dir, &mut out).unwrap();
        assert_eq!(out, b"HYPRLAND_INSTANCE_SIGNATURE=session-nine\0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environment_rejects_bad_pid_shapes() {
        let root = Path::new("/nonexistent-proc-root");
        let mut sink: Vec<u8> = Vec::new();
        assert!(run_environment(&[], root, &mut sink).is_err());
        assert!(run_environment(&["x".into()], root, &mut sink).is_err());
        assert!(run_environment(&["0".into()], root, &mut sink).is_err());
        assert!(run_environment(&["-3".into()], root, &mut sink).is_err());
        assert!(run_environment(&["999999999".into()], root, &mut sink).is_err());
    }

    #[test]
    fn run_dir_fallbacks() {
        assert_eq!(
            run_dir_from(Some("/run/user/1000".into())),
            Path::new("/run/user/1000/hypr")
        );
        assert_eq!(run_dir_from(None), Path::new("/tmp/hypr"));
        assert_eq!(run_dir_from(Some(String::new())), Path::new("/tmp/hypr"));
    }
}
