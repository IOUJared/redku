//! Live-refresh helpers: the GPUI analogue of QML's file watches,
//! revision subscriptions, and poll timers. Each helper spawns a
//! loop on the entity: it ticks on the foreground executor, does
//! its blocking work on the background executor, and stops when
//! the entity goes away (WeakEntity upgrade fails).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use futures::StreamExt;
use gpui::{Context, PathPromptOptions};

/// Window-visibility + active-page gate for the preloaded pages'
/// poll loops. The Hub sets these on show/hide/select; gated loops
/// park on the shown broadcast with zero wakeups while hidden or
/// inactive, and tick immediately when their page becomes current.
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);
static ACTIVE_PAGE: Mutex<Option<&'static str>> = Mutex::new(None);

struct ShownHub {
    senders: Mutex<Vec<futures::channel::mpsc::UnboundedSender<()>>>,
}

static SHOWN: OnceLock<ShownHub> = OnceLock::new();

fn shown_hub() -> &'static ShownHub {
    SHOWN.get_or_init(|| ShownHub {
        senders: Mutex::new(Vec::new()),
    })
}

pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::SeqCst);
    notify_shown();
}

pub fn window_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::SeqCst)
}

pub fn set_active_page(page_id: &'static str) {
    *ACTIVE_PAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(page_id);
    notify_shown();
}

fn notify_shown() {
    let mut senders = shown_hub()
        .senders
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    senders.retain(|tx| tx.unbounded_send(()).is_ok());
}

fn gate_open(page_id: &'static str) -> bool {
    window_visible()
        && ACTIVE_PAGE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            == Some(page_id)
}

fn subscribe_shown() -> futures::channel::mpsc::UnboundedReceiver<()> {
    let (tx, rx) = futures::channel::mpsc::unbounded::<()>();
    shown_hub()
        .senders
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(tx);
    rx
}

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
    page_id: &'static str,
    on_change: impl Fn(&mut E, &mut Context<E>, Vec<u8>) + 'static,
) where
    E: 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let executor = cx.background_executor().clone();
        let mut shown = subscribe_shown();
        let mut last = executor
            .spawn({
                let path = path.clone();
                async move { std::fs::read(&path).unwrap_or_default() }
            })
            .await;
        loop {
            while !gate_open(page_id) {
                if shown.next().await.is_none() {
                    return;
                }
            }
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

/// Ticks `on_tick` every interval while this page is the active
/// section of a visible Hub window; parks with zero wakeups while
/// hidden or inactive, and ticks immediately when the page becomes
/// current. Stops when the entity goes away.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn poll_ticks_gated<E>(
    cx: &mut Context<E>,
    interval: Duration,
    page_id: &'static str,
    on_tick: impl Fn(&mut E, &mut Context<E>) + 'static,
) where
    E: 'static,
{
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        let executor = cx.background_executor().clone();
        let mut shown = subscribe_shown();
        loop {
            while !gate_open(page_id) {
                if shown.next().await.is_none() {
                    return;
                }
            }
            if this.update(cx, |state, cx| on_tick(state, cx)).is_err() {
                break;
            }
            executor.timer(interval).await;
        }
    })
    .detach();
}

/// Subscribes to a daemon socket topic (`subscribe <topic>`):
/// a background thread owns the stream (reconnecting every 2 s
/// like QML's retry timer), frames arrive over a futures channel,
/// and each frame is delivered to `on_frame` on the entity as it
/// lands (no polling). Mirrors the QML topic singletons (Settings,
/// Network, ...): full-state frame on connect, then one per change.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn subscribe_topic<E>(
    cx: &mut Context<E>,
    topic: &str,
    on_frame: impl Fn(&mut E, &mut Context<E>, serde_json::Value) + 'static,
) where
    E: 'static,
{
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<serde_json::Value>();
    let topic_owned = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        loop {
            // Liveness sentinel per connect cycle: futures mpsc has
            // no `.send`; unbounded_send doubles as the liveness probe.
            if tx.unbounded_send(serde_json::Value::Null).is_err() {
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
                    if tx.unbounded_send(value).is_err() {
                        return Ok::<(), std::io::Error>(());
                    }
                }
                Ok::<(), std::io::Error>(())
            });
            if tx.unbounded_send(serde_json::Value::Null).is_err() {
                return;
            }
            let _ = connected;
            std::thread::sleep(Duration::from_secs(2));
        }
    });
    cx.spawn(async move |this: gpui::WeakEntity<E>, cx| {
        while let Some(frame) = rx.next().await {
            // Drop the thread's Null liveness sentinels: they must
            // never reach on_frame windows (page state would become
            // Null on every reconnect).
            if frame.is_null() {
                continue;
            }
            if this
                .update(cx, |state, cx| on_frame(state, cx, frame))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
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
