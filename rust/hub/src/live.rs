//! Live-refresh helpers: the GPUI analogue of QML's file watches,
//! revision subscriptions, and poll timers. Each helper spawns a
//! loop on the entity: it ticks on the foreground executor, does
//! its blocking work on the background executor, and stops when
//! the entity goes away (WeakEntity upgrade fails).

use std::path::PathBuf;
use std::time::Duration;

use gpui::{Context, PathPromptOptions};

/// Opens the platform file chooser (xdg portal on Wayland) and
/// delivers the chosen paths (None when cancelled).
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn prompt_for_files<E>(
    cx: &mut Context<E>,
    options: PathPromptOptions,
    on_done: impl FnOnce(&mut E, &mut Context<E>, Option<Vec<PathBuf>>) + 'static,
) where
    E: 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let receiver = cx.update(|cx| cx.prompt_for_paths(options));
        let picked = receiver.await;
        let paths = match picked {
            Ok(Ok(Some(paths))) => Some(paths),
            _ => None,
        };
        let _ = this.update(cx, |state, cx| on_done(state, cx, paths));
    })
    .detach();
}

/// Opens the save-file prompt.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn prompt_for_save<E>(
    cx: &mut Context<E>,
    directory: PathBuf,
    suggested_name: &str,
    on_done: impl FnOnce(&mut E, &mut Context<E>, Option<PathBuf>) + 'static,
) where
    E: 'static,
{
    let suggested = suggested_name.to_string();
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let receiver = cx.update(|cx| cx.prompt_for_new_path(&directory, Some(&suggested)));
        let picked = receiver.await;
        let path = match picked {
            Ok(Ok(Some(path))) => Some(path),
            _ => None,
        };
        let _ = this.update(cx, |state, cx| on_done(state, cx, path));
    })
    .detach();
}

/// Polls a file's contents on a timer and calls `on_change` with
/// the new bytes whenever they differ from the last read — the
/// `adoptExternal` file watch QML pages use for launcher.json /
/// performance.json. The initial read seeds the baseline without
/// firing.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn watch_file<E>(
    cx: &mut Context<E>,
    path: PathBuf,
    interval: Duration,
    on_change: impl Fn(&mut E, &mut Context<E>, Vec<u8>) + 'static,
) where
    E: 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let executor = cx.background_executor().clone();
        let mut last = executor
            .spawn({
                let path = path.clone();
                async move { std::fs::read(&path).unwrap_or_default() }
            })
            .await;
        loop {
            executor.timer(interval).await;
            let path2 = path.clone();
            let bytes = executor
                .spawn(async move { std::fs::read(&path2).unwrap_or_default() })
                .await;
            if bytes != last {
                last = bytes.clone();
                let delivered = this.update(cx, |state, cx| on_change(state, cx, bytes));
                if delivered.is_err() {
                    break;
                }
            }
        }
    })
    .detach();
}

/// Ticks `on_tick` every interval until the entity goes away —
/// the poll/countdown primitive behind telemetry refreshes and
/// revert countdowns. The tick runs on the foreground thread;
/// keep it cheap or delegate with `backend::spawn_work`.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn poll_ticks<E>(
    cx: &mut Context<E>,
    interval: Duration,
    on_tick: impl Fn(&mut E, &mut Context<E>) + 'static,
) where
    E: 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let executor = cx.background_executor().clone();
        loop {
            executor.timer(interval).await;
            if this.update(cx, |state, cx| on_tick(state, cx)).is_err() {
                let _ = this;
                break;
            }
        }
    })
    .detach();
}

/// Subscribes to a daemon socket topic (`subscribe <topic>`):
/// a background thread owns the stream (reconnecting every 2 s
/// like QML's retry timer), frames arrive over an mpsc channel,
/// and a 120 ms poll tick drains them into `on_frame` on the
/// entity. Mirrors the QML topic singletons (Settings, Network,
/// ...): full-state frame on connect, then one per change.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn subscribe_topic<E>(
    cx: &mut Context<E>,
    topic: &str,
    on_frame: impl Fn(&mut E, &mut Context<E>, serde_json::Value) + 'static,
) where
    E: 'static,
{
    let (tx, rx) = std::sync::mpsc::channel::<serde_json::Value>();
    let topic_owned = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        loop {
            if tx.send(serde_json::Value::Null).is_err() {
                // Receiver dropped before we even connect: stop.
                // (Null is never delivered; the poll below filters
                // by checking channel state via a sentinel send.)
                return;
            }
            let path = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("redku-shell.sock");
            let connected = std::os::unix::net::UnixStream::connect(&path).and_then(|mut conn| {
                conn.write_all(format!("subscribe {topic_owned}\n").as_bytes())?;
                let mut reader = BufReader::new(conn);
                let mut line = String::new();
                loop {
                    line.clear();
                    let read = reader.read_line(&mut line)?;
                    if read == 0 {
                        break;
                    }
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                        continue;
                    };
                    if tx.send(value).is_err() {
                        return Ok::<(), std::io::Error>(());
                    }
                }
                Ok::<(), std::io::Error>(())
            });
            if tx.send(serde_json::Value::Null).is_err() {
                return;
            }
            let _ = connected;
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    // The thread probes liveness with Null sentinels on each
    // reconnect cycle; drop those before delivery.
    let rx = std::sync::Arc::new(std::sync::Mutex::new(rx));
    poll_ticks(cx, Duration::from_millis(120), move |state, cx| {
        let frames: Vec<serde_json::Value> = {
            let rx = rx.lock().unwrap();
            let mut frames = Vec::new();
            while let Ok(value) = rx.try_recv() {
                if value != serde_json::Value::Null {
                    frames.push(value);
                }
            }
            frames
        };
        for frame in frames {
            on_frame(state, cx, frame);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::PathPromptOptions;

    #[test]
    fn prompt_options_construct() {
        // PathPromptOptions is the platform chooser's option bag;
        // constructing it here pins the field names we rely on.
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        };
        assert!(options.files);
    }
}
