//! updates.go: the background update check. Polls `redku status --json`
//! on the hub.toml cadence, publishes the frame on the "updates" topic,
//! and caches it beside the other redku cache files.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub(crate) fn hub_config_path() -> PathBuf {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config"),
    };
    base.join("redku").join("hub.toml")
}

pub(crate) fn read_update_interval() -> String {
    let bytes = match std::fs::read(hub_config_path()) {
        Ok(b) => b,
        Err(_) => return "daily".to_string(),
    };
    for ln in String::from_utf8_lossy(&bytes).lines() {
        if !ln.contains("update_interval") {
            continue;
        }
        if let Some(i) = ln.find('"') {
            if let Some(j) = ln[i + 1..].find('"') {
                return ln[i + 1..i + 1 + j].to_string();
            }
        }
    }
    "daily".to_string()
}

pub(crate) fn update_check_interval() -> Option<Duration> {
    match read_update_interval().as_str() {
        "off" => None,
        "hourly" => Some(Duration::from_secs(3600)),
        "weekly" => Some(Duration::from_secs(7 * 24 * 3600)),
        _ => Some(Duration::from_secs(24 * 3600)),
    }
}

fn write_update_cache(b: &[u8]) {
    let dir = super::matugen_svc::matugen_cache_home().join("redku");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let tmp = dir.join("update-status.json.tmp");
    if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join("update-status.json"));
    }
}

pub(crate) fn check(topic: &StateTopic) {
    // Run `redku status --json` with the Go 5-minute timeout.
    let mut child = match std::process::Command::new("redku")
        .args(["status", "--json"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return,
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            let _ = tx.send(buf);
        });
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(out) => {
                if out.is_empty() {
                    return;
                }
                write_update_cache(&out);
                topic.publish(out);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

pub(crate) fn register(daemon: &Daemon) {
    let topic = daemon.register_topic("updates");
    let (wake_tx, wake_rx) = mpsc::channel::<()>();
    let wake_tx = std::sync::Mutex::new(Some(wake_tx));
    daemon.register_call("updates.check", move |_args: serde_json::Value| {
        if let Ok(g) = wake_tx.lock() {
            if let Some(tx) = g.as_ref() {
                let _ = tx.send(());
            }
        }
        Ok(serde_json::json!({ "ok": true }))
    });
    let quit = daemon.quit_receiver();
    let topic2 = topic.clone();
    std::thread::spawn(move || {
        check(&topic2);
        loop {
            if *quit.borrow() {
                return;
            }
            match update_check_interval() {
                None => match wake_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(()) => check(&topic2),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                Some(d) => {
                    let deadline = std::time::Instant::now() + d;
                    let mut due = false;
                    loop {
                        if *quit.borrow() {
                            return;
                        }
                        let remaining =
                            deadline.saturating_duration_since(std::time::Instant::now());
                        if remaining.is_zero() {
                            due = true;
                            break;
                        }
                        match wake_rx.recv_timeout(remaining.min(Duration::from_millis(250))) {
                            Ok(()) => break, // woken: check now, reset the timer
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    let _ = due;
                    check(&topic2);
                }
            }
        }
    });
}
