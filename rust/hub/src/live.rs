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
    // std-channel twin for the subscription reader threads, which
    // block in recv instead of polling the gate.
    std_senders: Mutex<Vec<std::sync::mpsc::Sender<()>>>,
}

static SHOWN: OnceLock<ShownHub> = OnceLock::new();

fn shown_hub() -> &'static ShownHub {
    SHOWN.get_or_init(|| ShownHub {
        senders: Mutex::new(Vec::new()),
        std_senders: Mutex::new(Vec::new()),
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
    let hub = shown_hub();
    let mut senders = hub.senders.lock().unwrap_or_else(|e| e.into_inner());
    senders.retain(|tx| tx.unbounded_send(()).is_ok());
    drop(senders);
    let mut std_senders = hub.std_senders.lock().unwrap_or_else(|e| e.into_inner());
    std_senders.retain(|tx| tx.send(()).is_ok());
}

fn subscribe_shown_std() -> std::sync::mpsc::Receiver<()> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    shown_hub()
        .std_senders
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(tx);
    rx
}

fn gate_is_open(visible: bool, active: Option<&str>, page_id: &str) -> bool {
    visible && active == Some(page_id)
}

fn gate_open(page_id: &'static str) -> bool {
    // Copy the &'static id out so the lock is not held across the check.
    let active = *ACTIVE_PAGE.lock().unwrap_or_else(|e| e.into_inner());
    gate_is_open(window_visible(), active, page_id)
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
///
/// The subscription is visibility-gated like the poll loops: while
/// the Hub window is hidden or another page is current the thread
/// holds no socket at all (so the daemon side is parked too), and
/// reopening the gate reconnects and replays the full-state frame,
/// so no change made while hidden is missed.
#[allow(dead_code)] // consumed by the page parity slices as they land
pub fn subscribe_topic<E>(
    cx: &mut Context<E>,
    topic: &str,
    page_id: &'static str,
    on_frame: impl Fn(&mut E, &mut Context<E>, serde_json::Value) + 'static,
) where
    E: 'static,
{
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<serde_json::Value>();
    let topic_owned = topic.to_string();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        // Registered before the first gate check so a show/select
        // racing this thread's start is buffered, never lost.
        let shown_rx = subscribe_shown_std();
        loop {
            // Liveness sentinel per connect cycle: futures mpsc has
            // no `.send`; unbounded_send doubles as the liveness probe.
            if tx.unbounded_send(serde_json::Value::Null).is_err() {
                return;
            }
            // Park while the gate is closed: block on the shown
            // broadcast (zero wakeups while hidden) with a 5 s
            // liveness recheck so a dropped entity is noticed even
            // if no gate transition ever comes.
            while !gate_open(page_id) {
                match shown_rx.recv_timeout(Duration::from_secs(5)) {
                    Ok(()) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if tx.unbounded_send(serde_json::Value::Null).is_err() {
                            return;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            if tx.unbounded_send(serde_json::Value::Null).is_err() {
                return;
            }
            let path = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("redku-shell.sock");
            let connected = std::os::unix::net::UnixStream::connect(&path).and_then(|mut conn| {
                // Read timeout so the thread notices the gate closing
                // and drops the socket instead of blocking forever.
                conn.set_read_timeout(Some(Duration::from_millis(500)))?;
                conn.write_all(format!("subscribe {topic_owned}\n").as_bytes())?;
                // Manual line buffer: a timeout mid-frame must not
                // lose the partial line, so reads append to `buf`
                // and only complete lines are parsed out of it.
                let mut buf: Vec<u8> = Vec::new();
                let mut chunk = [0u8; 8192];
                loop {
                    match conn.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            while let Some(pos) = buf.iter().position(|b| *b == b'\n') {
                                let line: Vec<u8> = buf.drain(..=pos).collect();
                                let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line)
                                else {
                                    continue;
                                };
                                if tx.unbounded_send(value).is_err() {
                                    return Ok::<(), std::io::Error>(());
                                }
                            }
                        }
                        Err(err)
                            if err.kind() == std::io::ErrorKind::WouldBlock
                                || err.kind() == std::io::ErrorKind::TimedOut =>
                        {
                            if !gate_open(page_id) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                Ok::<(), std::io::Error>(())
            });
            if tx.unbounded_send(serde_json::Value::Null).is_err() {
                return;
            }
            let _ = connected;
            // Reconnect cadence while the gate stays open; a closed
            // gate parks at the top of the loop instead.
            if gate_open(page_id) {
                std::thread::sleep(Duration::from_secs(2));
            }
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
            // Frames buffered just before the gate closed are stale;
            // the reconnect on reopen replays the full state.
            if !gate_open(page_id) {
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
    use super::{
        gate_is_open, gate_open, set_active_page, set_window_visible, subscribe_shown_std,
        PathPromptOptions,
    };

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

    #[test]
    fn gate_open_only_for_visible_active_page() {
        // The gate every live loop parks on: visible window and this
        // page current, nothing else.
        assert!(gate_is_open(true, Some("gpu"), "gpu"));
        assert!(!gate_is_open(false, Some("gpu"), "gpu"));
        assert!(!gate_is_open(true, Some("input"), "gpu"));
        assert!(!gate_is_open(true, None, "gpu"));
        assert!(!gate_is_open(false, None, "gpu"));
    }

    #[test]
    fn prebuilt_pages_hold_no_socket_until_current_and_visible() {
        // The preload lifecycle against the real gate globals: pages
        // are all built up front, but a subscription thread only
        // connects while its page is current on a visible window, so
        // parked prebuilt pages hold no daemon socket and send
        // nothing; showing the window (or selecting the page) opens
        // exactly that page's gate for its reconnect.
        set_window_visible(false);
        set_active_page("gpu");
        assert!(!gate_open("gpu"), "hidden window: no page connects");

        set_window_visible(true);
        assert!(gate_open("gpu"), "shown + current: gpu reconnects");
        assert!(!gate_open("input"), "prebuilt but not current: parked");

        set_active_page("input");
        assert!(!gate_open("gpu"), "deselected: gpu drops its socket");
        assert!(gate_open("input"), "selected: input reconnects");

        set_window_visible(false);
        assert!(!gate_open("input"), "hidden again: parked");

        // The reader threads park on this broadcast, not a poll:
        // a gate transition must wake a registered receiver.
        let shown_rx = subscribe_shown_std();
        set_window_visible(true);
        assert_eq!(
            shown_rx.recv_timeout(std::time::Duration::from_secs(1)),
            Ok(())
        );
    }
}
