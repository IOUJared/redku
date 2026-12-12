//! Talking to `redku-hub`: one subprocess per request, stdout JSON back,
//! the same contract the QML frontend uses. The backend binary resolves
//! from `$REDKU_HUB_BIN` or PATH.

use std::process::Command;

pub fn hub_bin() -> String {
    std::env::var("REDKU_HUB_BIN")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "redku-hub".to_string())
}

/// Runs the backend and returns stdout (trimmed). Backend diagnostics on
/// stderr fold into the error the way the Go client does.
pub fn run(args: &[&str]) -> Result<String, String> {
    let output = Command::new(hub_bin())
        .args(args)
        .output()
        .map_err(|err| format!("{}: {err}", hub_bin()))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        Err(format!(
            "{} {}: {}",
            hub_bin(),
            args.join(" "),
            output.status
        ))
    } else {
        Err(format!(
            "{} {}: {}: {stderr}",
            hub_bin(),
            args.join(" "),
            output.status
        ))
    }
}

#[allow(dead_code)]
pub fn run_json(args: &[&str]) -> Result<serde_json::Value, String> {
    let text = run(args)?;
    serde_json::from_str(&text).map_err(|err| format!("{} {}: {err}", hub_bin(), args.join(" ")))
}

pub fn config_get(key: &str) -> Result<String, String> {
    run(&["config", "get", key])
}

pub fn config_set(key: &str, value: &str) -> Result<(), String> {
    run(&["config", "set", key, value])?;
    Ok(())
}

/// One `call <method> <json>` round trip on the shell daemon socket.
/// Returns the decoded result (Null when the daemon carries none).
pub fn daemon_call(
    method: &str,
    args: Option<&serde_json::Value>,
) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let path = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("redku-shell.sock");
    let mut conn = std::os::unix::net::UnixStream::connect(&path).map_err(|_| {
        "the shell daemon is not answering; is the Redku session running?".to_string()
    })?;
    let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(30)));
    let mut line = format!("call {method}");
    if let Some(args) = args {
        line.push(' ');
        line.push_str(&serde_json::to_string(args).map_err(|err| err.to_string())?);
    }
    conn.write_all(line.as_bytes())
        .and_then(|_| conn.write_all(b"\n"))
        .map_err(|err| err.to_string())?;
    let mut reader = BufReader::new(conn);
    let mut reply = String::new();
    reader
        .read_line(&mut reply)
        .map_err(|err| err.to_string())?;
    let doc: serde_json::Value = serde_json::from_str(reply.trim())
        .map_err(|_| format!("{method}: unreadable daemon reply"))?;
    if doc.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        let message = doc
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("the daemon refused the request");
        return Err(format!("{method}: {message}"));
    }
    Ok(doc
        .get("result")
        .cloned()
        .unwrap_or(serde_json::Value::Null))
}

/// First frame of a `subscribe <topic>` stream (full-state snapshot),
/// then disconnect. For pages that load current daemon state on open.
pub fn daemon_subscribe_snapshot(topic: &str) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, BufReader, Write};
    let path = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("redku-shell.sock");
    let mut conn = std::os::unix::net::UnixStream::connect(&path).map_err(|_| {
        "the shell daemon is not answering; is the Redku session running?".to_string()
    })?;
    let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    conn.write_all(format!("subscribe {topic}\n").as_bytes())
        .map_err(|err| err.to_string())?;
    let mut reader = BufReader::new(conn);
    let mut line = String::new();
    let read = reader.read_line(&mut line).map_err(|err| err.to_string())?;
    if read == 0 {
        return Err(format!("subscribe {topic}: stream closed"));
    }
    let trimmed = line.trim();
    if let Some(message) = trimmed.strip_prefix("err ") {
        return Err(message.to_string());
    }
    serde_json::from_str(trimmed).map_err(|err| format!("subscribe {topic}: {err}"))
}

/// Runs arbitrary blocking work (subprocess, socket, file IO) on
/// the background executor and delivers the result back on the
/// entity, so a click handler never stalls the UI thread — the
/// GPUI analogue of QML's async send with a pending state.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn spawn_work<E, T, F, G>(cx: &mut gpui::Context<E>, work: F, on_done: G)
where
    E: 'static,
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
    G: FnOnce(&mut E, &mut gpui::Context<E>, T) + 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let result = cx.background_executor().spawn(async move { work() }).await;
        let _ = this.update(cx, |state, cx| on_done(state, cx, result));
    })
    .detach();
}

/// An async `redku-hub` subprocess round trip.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn spawn_run<E, G>(cx: &mut gpui::Context<E>, args: Vec<String>, on_done: G)
where
    E: 'static,
    G: FnOnce(&mut E, &mut gpui::Context<E>, Result<String, String>) + 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                run(&refs)
            })
            .await;
        let _ = this.update(cx, |state, cx| on_done(state, cx, result));
    })
    .detach();
}

/// An async daemon-socket `call` round trip.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn spawn_daemon_call<E, G>(
    cx: &mut gpui::Context<E>,
    method: String,
    args: Option<serde_json::Value>,
    on_done: G,
) where
    E: 'static,
    G: FnOnce(&mut E, &mut gpui::Context<E>, Result<serde_json::Value, String>) + 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let result = cx
            .background_executor()
            .spawn(async move { daemon_call(&method, args.as_ref()) })
            .await;
        let _ = this.update(cx, |state, cx| on_done(state, cx, result));
    })
    .detach();
}

/// Detached `redku-shell bar settings` (the Bar Studio page's one action).
pub fn open_bar_settings() {
    let _ = Command::new("redku-shell")
        .args(["bar", "settings"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

// --- bar studio -----------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct BarLayout {
    pub left: Vec<String>,
    pub center: Vec<String>,
    pub right: Vec<String>,
}

/// The QS Bar lane layout, read from shell.json the way BarStudioPage.qml
/// does (the one shell.json read the Hub frontend is allowed).
pub fn bar_layout() -> Result<BarLayout, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join(".config")
        });
    let path = config.join("redku").join("shell.json");
    let body = std::fs::read(path).map_err(|err| err.to_string())?;
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|err| err.to_string())?;
    let lane = |key: &str| -> Vec<String> {
        value
            .get("qsbar")
            .and_then(|qsbar| qsbar.get("layout"))
            .and_then(|layout| layout.get(key))
            .and_then(|lane| lane.as_array())
            .map(|items| {
                items
                    .iter()
                    .map(|item| match item {
                        serde_json::Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(BarLayout {
        left: lane("left"),
        center: lane("center"),
        right: lane("right"),
    })
}

// --- login shell + prompt (shared by Keybinds Apps tab) ---------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ShellChoice {
    pub key: String,
    pub label: String,
    pub installed: bool,
}

/// `redku-hub shell get` → (current, choices, zshPrompt).
pub fn load_shell_choices() -> Result<(String, Vec<ShellChoice>, String), String> {
    let value = run_json(&["shell", "get"])?;
    let choices = value
        .get("choices")
        .and_then(|v| v.as_array())
        .map(|rows| {
            rows.iter()
                .map(|row| ShellChoice {
                    key: row
                        .get("key")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    label: row
                        .get("label")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    installed: row
                        .get("installed")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                })
                .filter(|choice| !choice.key.is_empty())
                .collect()
        })
        .unwrap_or_default();
    Ok((
        value
            .get("current")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        choices,
        value
            .get("zshPrompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    ))
}

const STARSHIP_ORDER: &[&str] = &["pill", "minimal", "two-line", "powerline", "lean"];

pub fn starship_name(id: &str) -> String {
    match id {
        "pill" => "Pill".to_string(),
        "minimal" => "Minimal".to_string(),
        "two-line" => "Two line".to_string(),
        "powerline" => "Powerline".to_string(),
        "lean" => "Lean".to_string(),
        other => other.to_string(),
    }
}

/// Known five layouts first, then the rest (orderedStarshipLayouts).
pub fn ordered_layouts(ids: &[String]) -> Vec<String> {
    let mut out: Vec<String> = STARSHIP_ORDER
        .iter()
        .filter(|id| ids.iter().any(|known| known == **id))
        .map(|id| id.to_string())
        .collect();
    for id in ids {
        if !STARSHIP_ORDER.contains(&id.as_str()) {
            out.push(id.clone());
        }
    }
    out
}

/// `redku-hub starship get|list` → (layout, palette, ordered layouts).
pub fn load_starship() -> Result<(String, String, Vec<String>), String> {
    let state = run_json(&["starship", "get"])?;
    let list = run_json(&["starship", "list"])?;
    let ids: Vec<String> = list
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| row.get("id").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let get = |key: &str| {
        state
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    Ok((get("layout"), get("palette"), ordered_layouts(&ids)))
}
