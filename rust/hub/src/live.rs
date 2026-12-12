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
