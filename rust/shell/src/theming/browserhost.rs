//! browserhost.go: WebExtension native-messaging host ("ryoku_theme").
//! Streams the live palette (colors.json) as {mode, colors} on connect
//! and on every change, framed as a 4-byte native-endian length prefix
//! plus UTF-8 JSON, until the browser closes stdin.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use super::matugen_svc::{matugen_colors_path, static_palette_mode, MATUGEN_ROLE_KEYS};

pub(crate) fn browser_palette() -> Option<serde_json::Value> {
    let bytes = std::fs::read(matugen_colors_path()).ok()?;
    let raw: BTreeMap<String, String> = serde_json::from_slice(&bytes).ok()?;
    let mut colors: BTreeMap<String, String> = BTreeMap::new();
    for (snake, camel) in MATUGEN_ROLE_KEYS {
        if let Some(v) = raw.get(*camel) {
            if !v.is_empty() {
                colors.insert(snake.to_string(), v.clone());
            }
        }
    }
    for (k, v) in &raw {
        if k.starts_with("color") || k == "background" || k == "foreground" || k == "cursor" {
            colors.insert(k.clone(), v.clone());
        }
    }
    if colors.is_empty() {
        return None;
    }
    let mode = static_palette_mode(&colors);
    Some(serde_json::json!({ "mode": mode, "colors": colors }))
}

pub(crate) fn run_browser_host() -> i32 {
    let (done_tx, done_rx) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut hdr = [0u8; 4];
        loop {
            if stdin.read_exact(&mut hdr).is_err() {
                break;
            }
            let n = u32::from_le_bytes(hdr) as usize;
            if n == 0 || n > (1 << 20) {
                break;
            }
            let mut discarded = vec![0u8; n];
            if stdin.read_exact(&mut discarded).is_err() {
                break;
            }
        }
        let _ = done_tx.send(());
    });

    let send = |stdout: &mut std::io::Stdout| {
        let Some(msg) = browser_palette() else {
            return;
        };
        let body = match serde_json::to_vec(&msg) {
            Ok(b) => b,
            Err(_) => return,
        };
        let _ = stdout.write_all(&(body.len() as u32).to_le_bytes());
        let _ = stdout.write_all(&body);
        let _ = stdout.flush();
    };

    let mut stdout = std::io::stdout();
    send(&mut stdout);
    let mut last: Option<SystemTime> = std::fs::metadata(matugen_colors_path())
        .ok()
        .and_then(|m| m.modified().ok());
    loop {
        match done_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return 0,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Ok(meta) = std::fs::metadata(matugen_colors_path()) {
            if let Ok(modified) = meta.modified() {
                let newer = match last {
                    Some(prev) => modified > prev,
                    None => true,
                };
                if newer {
                    last = Some(modified);
                    send(&mut stdout);
                }
            }
        }
    }
}
