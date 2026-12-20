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
        match rx.recv_timeout(Duration::from_secs(1)) {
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
    let _ = std::thread::Builder::new()
        .name("redku-updates".to_string())
        .spawn(move || run_updates_loop(topic2, wake_rx, quit));
}

/// Update-check loop: parks on the wake channel until the computed
/// check deadline (or a manual wake), instead of re-arming a 1 s
/// timeout. Quit is therefore only observed at a wake or deadline;
/// shutdown kills this detached thread with the process either way.
fn run_updates_loop(
    topic: std::sync::Arc<StateTopic>,
    wake_rx: mpsc::Receiver<()>,
    quit: tokio::sync::watch::Receiver<bool>,
) {
    check(&topic);
    loop {
        if *quit.borrow() {
            return;
        }
        match update_check_interval() {
            None => match wake_rx.recv() {
                Ok(()) => check(&topic),
                Err(_) => return,
            },
            Some(d) => {
                let deadline = std::time::Instant::now() + d;
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                match wake_rx.recv_timeout(remaining) {
                    Ok(()) => check(&topic),
                    Err(mpsc::RecvTimeoutError::Timeout) => check(&topic),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn thread_ctxt(name: &str) -> Option<u64> {
        let tasks = std::fs::read_dir("/proc/self/task").ok()?;
        for entry in tasks.flatten() {
            let comm = std::fs::read_to_string(entry.path().join("comm")).ok()?;
            if comm.trim() == name {
                let status = std::fs::read_to_string(entry.path().join("status")).ok()?;
                for line in status.lines() {
                    if let Some(rest) = line.strip_prefix("voluntary_ctxt_switches:") {
                        return rest.trim().parse().ok();
                    }
                }
            }
        }
        None
    }

    #[test]
    fn updates_loop_parks_until_its_deadline() {
        let topic = std::sync::Arc::new(StateTopic::new());
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let (quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        let thread = std::thread::Builder::new()
            .name("redku-updates".to_string())
            .spawn(move || run_updates_loop(topic, wake_rx, quit_rx))
            .unwrap();
        // Let the initial check attempt settle (it forks `redku
        // status` when present, fails fast when absent): wait until
        // the thread's switch count stops moving, then prove the
        // loop parks at most one voluntary switch in 2 s idle,
        // where the old 1 s recv_timeout cycles woke it every second.
        let mut before = None;
        let appear_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while before.is_none() && std::time::Instant::now() < appear_deadline {
            before = thread_ctxt("redku-updates");
            if before.is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let mut before = before.expect("updates thread missing");
        // The initial check waits on its child with a 1 s recv tick,
        // so stability must span longer than that tick to mean the
        // check finished and the loop parked on the wake channel.
        let settle_deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut stable = 0;
        while stable < 5 {
            std::thread::sleep(Duration::from_millis(300));
            let now = thread_ctxt("redku-updates").expect("updates thread missing");
            if now == before {
                stable += 1;
            } else {
                stable = 0;
                before = now;
            }
            assert!(
                std::time::Instant::now() < settle_deadline,
                "updates thread never parked after its initial check"
            );
        }
        std::thread::sleep(Duration::from_secs(2));
        let after = thread_ctxt("redku-updates").expect("updates thread vanished");
        assert!(
            after - before <= 1,
            "updates thread woke {} times in 2s idle (want <=1)",
            after - before
        );
        let _ = quit_tx.send(true);
        let _ = wake_tx.send(());
        thread.join().unwrap();
    }
}
