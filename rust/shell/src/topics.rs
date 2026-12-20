//! Typed subsystem state streams over the control socket: `subscribe
//! <topic>` sends a full-state JSON frame at once, then a fresh frame on
//! every change (byte-identical frames suppressed); `call <topic>.<method>
//! <json>` is request/response on a long-lived connection. Mirrors
//! `ryoku/shell/ipc/statestream.go`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub type CallFn = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

/// How a registered call relates to its connection's request order.
///
/// Ordered is the default and the original contract: QML services send
/// fire-and-forget state mutations (`settings.patch`, clipboard edits, ...)
/// over a persistent connection and rely on calls applying in the order they
/// were sent. Concurrent is an explicit opt-in for handlers whose work is
/// independent of connection-ordered state (tray interactions, which can
/// wait on an unresponsive app's D-Bus method) so one slow handler cannot
/// delay later calls queued on the same UI connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallOrder {
    Ordered,
    Concurrent,
}

struct RegisteredCall {
    handler: CallFn,
    order: CallOrder,
}

#[derive(Default)]
pub struct CallRegistry {
    map: Mutex<HashMap<String, RegisteredCall>>,
}

impl CallRegistry {
    pub fn register<F>(&self, method: &str, handler: F)
    where
        F: Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        self.insert(method, handler, CallOrder::Ordered);
    }

    /// Registers a handler that may run concurrently with other calls on the
    /// same connection. Only use this for work independent of connection-
    /// ordered state mutations.
    pub fn register_concurrent<F>(&self, method: &str, handler: F)
    where
        F: Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        self.insert(method, handler, CallOrder::Concurrent);
    }

    fn insert<F>(&self, method: &str, handler: F, order: CallOrder)
    where
        F: Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        self.map.lock().unwrap().insert(
            method.to_string(),
            RegisteredCall {
                handler: Arc::new(handler),
                order,
            },
        );
    }

    pub fn get(&self, method: &str) -> Option<CallFn> {
        self.map
            .lock()
            .unwrap()
            .get(method)
            .map(|call| Arc::clone(&call.handler))
    }

    pub fn order(&self, method: &str) -> CallOrder {
        self.map
            .lock()
            .unwrap()
            .get(method)
            .map_or(CallOrder::Ordered, |call| call.order)
    }
}

/// One live subscription. State subscriptions ride a watch channel
/// (latest frame wins, coalescing like Go's depth-1 channel); ordered
/// subscriptions ride a std channel of depth 64 drained by a forwarding
/// thread, matching Go's bounded backpressure for event topics.
pub struct Subscription {
    id: u64,
    kind: SubscriptionKind,
}

type Frame = Arc<[u8]>;

enum SubscriptionKind {
    State(tokio::sync::watch::Receiver<Option<Frame>>),
    Ordered(std::sync::mpsc::Receiver<Frame>),
}

enum SubEntry {
    State(tokio::sync::watch::Sender<Option<Frame>>),
    Ordered(std::sync::mpsc::SyncSender<Frame>),
}

pub struct StateTopic {
    inner: Mutex<TopicInner>,
    ordered: bool,
}

/// A one-shot UI toggle published with no subscriber attached stays queued
/// for this long. The daemon starts supervising shell-ui and Quickshell
/// alongside itself, and a keypress during either handshake must not vanish.
pub const PENDING_EVENT_TTL: Duration = Duration::from_secs(10);

struct TopicInner {
    subs: Vec<(u64, SubEntry)>,
    last: Option<Frame>,
    /// Toggles/requests published while no ordered subscriber was listening.
    /// Each entry is keyed by its surface id so a press for one surface
    /// never cancels a press for another; the first subscriber to attach
    /// takes every fresh entry and clears them. A repeat toggle for the same
    /// key cancels out (two toggles from the same starting state are a
    /// no-op); a non-parity request replaces the previous one.
    pending: Vec<(String, Instant, Frame)>,
    next_id: u64,
    /// Subscriber-count listeners, invoked outside the lock after
    /// every attach/detach with the new count. Lets a publisher park
    /// on an event instead of polling `subscriber_count`.
    sub_listeners: Vec<Arc<dyn Fn(usize) + Send + Sync>>,
}

impl TopicInner {
    fn take_pending(&mut self, now: Instant) -> Vec<Frame> {
        let pending = std::mem::take(&mut self.pending);
        pending
            .into_iter()
            .filter(|(_, at, _)| now.duration_since(*at) <= PENDING_EVENT_TTL)
            .map(|(_, _, frame)| frame)
            .collect()
    }
}

impl StateTopic {
    pub fn new() -> StateTopic {
        StateTopic {
            inner: Mutex::new(TopicInner {
                subs: Vec::new(),
                last: None,
                pending: Vec::new(),
                next_id: 1,
                sub_listeners: Vec::new(),
            }),
            ordered: false,
        }
    }

    pub fn new_event() -> StateTopic {
        StateTopic {
            inner: Mutex::new(TopicInner {
                subs: Vec::new(),
                last: None,
                pending: Vec::new(),
                next_id: 1,
                sub_listeners: Vec::new(),
            }),
            ordered: true,
        }
    }

    /// Registers a listener called with the new subscriber count
    /// after every attach/detach. Listeners run outside the topic
    /// lock, so they may lock their own state freely. Wire behaviour
    /// is unchanged.
    pub fn on_subscriber_change<F>(&self, listener: F)
    where
        F: Fn(usize) + Send + Sync + 'static,
    {
        self.inner
            .lock()
            .unwrap()
            .sub_listeners
            .push(Arc::new(listener));
    }

    fn notify_sub_listeners(listeners: &[Arc<dyn Fn(usize) + Send + Sync>], count: usize) {
        for listener in listeners {
            listener(count);
        }
    }

    /// Registers a subscriber. The last published frame (if any) is
    /// delivered first.
    pub fn subscribe(&self) -> Subscription {
        let (subscription, listeners, count) = {
            let mut inner = self.inner.lock().unwrap();
            let id = inner.next_id;
            inner.next_id += 1;
            let subscription = if self.ordered {
                let (sender, receiver) = std::sync::mpsc::sync_channel(64);
                if let Some(last) = &inner.last {
                    let _ = sender.send(Frame::clone(last));
                }
                for pending in inner.take_pending(Instant::now()) {
                    let _ = sender.send(pending);
                }
                inner.subs.push((id, SubEntry::Ordered(sender)));
                Subscription {
                    id,
                    kind: SubscriptionKind::Ordered(receiver),
                }
            } else {
                let (sender, receiver) = tokio::sync::watch::channel(inner.last.clone());
                inner.subs.push((id, SubEntry::State(sender)));
                Subscription {
                    id,
                    kind: SubscriptionKind::State(receiver),
                }
            };
            (subscription, inner.sub_listeners.clone(), inner.subs.len())
        };
        Self::notify_sub_listeners(&listeners, count);
        subscription
    }

    pub fn unsubscribe_id(&self, id: u64) {
        let (listeners, count) = {
            let mut inner = self.inner.lock().unwrap();
            inner.subs.retain(|(sub_id, _)| *sub_id != id);
            (inner.sub_listeners.clone(), inner.subs.len())
        };
        Self::notify_sub_listeners(&listeners, count);
    }

    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }

    /// The last published frame, if any (tests and late readers).
    #[cfg(test)]
    pub fn last_frame(&self) -> Option<Vec<u8>> {
        self.inner
            .lock()
            .unwrap()
            .last
            .as_ref()
            .map(|frame| frame.to_vec())
    }

    /// Publishes one frame (newline added by the serving loop). Ordinary
    /// topics suppress byte-identical repeats and coalesce unread frames
    /// to the latest; ordered topics deliver every frame in order
    /// (blocking when a subscriber's queue is full, as Go's select does).
    pub fn publish(&self, frame: Vec<u8>) {
        let pruned = {
            let mut inner = self.inner.lock().unwrap();
            // Suppress before converting Vec -> Arc so an identical frame is not copied.
            if !self.ordered && inner.last.as_deref() == Some(frame.as_slice()) {
                return;
            }
            let before = inner.subs.len();
            let frame: Frame = frame.into();
            inner.last = Some(Frame::clone(&frame));
            if self.ordered {
                inner.subs.retain(|(_, entry)| match entry {
                    SubEntry::Ordered(sender) => sender.send(Frame::clone(&frame)).is_ok(),
                    SubEntry::State(sender) => {
                        let _ = sender.send(Some(Frame::clone(&frame)));
                        true
                    }
                });
            } else {
                inner.subs.retain(|(_, entry)| match entry {
                    SubEntry::State(sender) => {
                        let _ = sender.send(Some(Frame::clone(&frame)));
                        true
                    }
                    SubEntry::Ordered(sender) => sender.try_send(Frame::clone(&frame)).is_ok(),
                });
            }
            if inner.subs.len() != before {
                Some((inner.sub_listeners.clone(), inner.subs.len()))
            } else {
                None
            }
        };
        if let Some((listeners, count)) = pruned {
            Self::notify_sub_listeners(&listeners, count);
        }
    }

    pub fn publish_json(&self, value: &Value) {
        if let Ok(bytes) = serde_json::to_vec(value) {
            self.publish(bytes);
        }
    }

    /// Publishes a one-shot toggle followed by its clearing idle frame on an
    /// ordered event topic. Two toggles for the same key published before a
    /// subscriber attaches cancel out (both start from the same surface
    /// state); distinct keys are held independently so one surface press
    /// never swallows another. Returns whether a subscriber received it
    /// immediately.
    pub fn publish_toggle_json(&self, toggle: &Value, idle: &Value) -> bool {
        self.publish_one_shot_json(toggle, idle, true, "")
    }

    /// `publish_toggle_json` keyed by surface id, so the shared shell
    /// surface topic can hold presses for several surfaces at once while the
    /// shell is booting.
    pub fn publish_toggle_keyed_json(&self, key: &str, toggle: &Value, idle: &Value) -> bool {
        self.publish_one_shot_json(toggle, idle, true, key)
    }

    /// Like `publish_toggle_json`, for a non-parity request (session-confirm
    /// dialog): two requests before a subscriber attaches keep the newest
    /// rather than cancelling, and the request is otherwise held the same way.
    pub fn publish_request_json(&self, request: &Value, idle: &Value) -> bool {
        self.publish_one_shot_json(request, idle, false, "")
    }

    /// Keyed non-parity request: the newest request for `key` replaces an
    /// older pending one while requests for other keys are kept.
    pub fn publish_request_keyed_json(&self, key: &str, request: &Value, idle: &Value) -> bool {
        self.publish_one_shot_json(request, idle, false, key)
    }

    fn publish_one_shot_json(
        &self,
        event: &Value,
        idle: &Value,
        cancel_pending: bool,
        key: &str,
    ) -> bool {
        let (Ok(event), Ok(idle)) = (serde_json::to_vec(event), serde_json::to_vec(idle)) else {
            return false;
        };
        if !self.ordered {
            self.publish(event);
            self.publish(idle);
            return true;
        }
        let event: Frame = event.into();
        let idle: Frame = idle.into();
        let mut inner = self.inner.lock().unwrap();
        let mut delivered = false;
        inner.subs.retain(|(_, entry)| match entry {
            SubEntry::Ordered(sender) => {
                if sender.send(Frame::clone(&event)).is_ok() {
                    delivered = true;
                    true
                } else {
                    false
                }
            }
            SubEntry::State(_) => true,
        });
        inner.last = Some(Frame::clone(&idle));
        if delivered {
            for (_, entry) in inner.subs.iter() {
                if let SubEntry::Ordered(sender) = entry {
                    let _ = sender.send(Frame::clone(&idle));
                }
            }
            return true;
        }
        let now = Instant::now();
        inner
            .pending
            .retain(|(_, at, _)| now.duration_since(*at) <= PENDING_EVENT_TTL);
        if let Some(index) = inner
            .pending
            .iter()
            .position(|(entry_key, _, _)| entry_key == key)
        {
            if cancel_pending {
                inner.pending.remove(index);
            } else {
                inner.pending[index].1 = now;
                inner.pending[index].2 = event;
            }
        } else {
            inner.pending.push((key.to_string(), now, event));
        }
        false
    }
}

#[derive(Default)]
pub struct TopicRegistry {
    map: Mutex<HashMap<String, Arc<StateTopic>>>,
}

impl TopicRegistry {
    pub fn install(&self, name: &str, topic: Arc<StateTopic>) -> Arc<StateTopic> {
        self.map
            .lock()
            .unwrap()
            .insert(name.to_string(), topic.clone());
        topic
    }

    pub fn register(&self, name: &str) -> Arc<StateTopic> {
        self.install(name, Arc::new(StateTopic::new()))
    }

    pub fn register_event(&self, name: &str) -> Arc<StateTopic> {
        self.install(name, Arc::new(StateTopic::new_event()))
    }

    /// Returns the existing ordered topic or registers a fresh one, without
    /// ever replacing a topic that already has subscribers or a held event.
    pub fn ensure_event(&self, name: &str) -> Arc<StateTopic> {
        let mut map = self.map.lock().unwrap();
        map.entry(name.to_string())
            .or_insert_with(|| Arc::new(StateTopic::new_event()))
            .clone()
    }

    pub fn get(&self, name: &str) -> Option<Arc<StateTopic>> {
        self.map.lock().unwrap().get(name).cloned()
    }
}

// --- serving ---------------------------------------------------------------

/// Why a subscription serving loop ended, for the rate-limited exit
/// log below. A reconnect loop names its topic and reason here
/// instead of presenting as an anonymous socket close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubExit {
    /// Client closed its write half (read EOF): normal teardown or a
    /// client-side reconnect retry.
    ClientEof,
    /// Writing a frame to the client failed (client gone mid-frame).
    WriterError,
    /// The frame channel closed (topic/watch sender dropped).
    ChannelClosed,
    /// Daemon quit signal.
    Quit,
}

impl SubExit {
    pub fn as_str(&self) -> &'static str {
        match self {
            SubExit::ClientEof => "client-eof",
            SubExit::WriterError => "writer-error",
            SubExit::ChannelClosed => "channel-closed",
            SubExit::Quit => "quit",
        }
    }
}

/// Global budget for exit-log lines per window. The per-key milestone
/// alone still floods when a storm hits many (topic, reason) keys at
/// once (one first-sighting line per key), so total emission is capped
/// too; suppressed milestones are counted and reported in one summary
/// line when the next window opens.
const SUB_EXIT_LOG_WINDOW: Duration = Duration::from_secs(60);
const SUB_EXIT_LOG_MAX_PER_WINDOW: u32 = 20;

struct SubExitLogState {
    counts: HashMap<(String, &'static str), u64>,
    window_start: Instant,
    emitted_in_window: u32,
    suppressed_in_window: u64,
}

impl SubExitLogState {
    fn new(now: Instant) -> Self {
        Self {
            counts: HashMap::new(),
            window_start: now,
            emitted_in_window: 0,
            suppressed_in_window: 0,
        }
    }
}

static SUB_EXIT_LOG: Mutex<Option<SubExitLogState>> = Mutex::new(None);

/// Count one exit in `state` and return the lines it emits: the 1st
/// and every 100th sighting per (topic, reason), subject to the global
/// per-window budget above.
fn sub_exit_log_at(
    state: &mut SubExitLogState,
    name: &str,
    reason: SubExit,
    now: Instant,
) -> (u64, Vec<String>) {
    let mut lines = Vec::new();
    if now.duration_since(state.window_start) >= SUB_EXIT_LOG_WINDOW {
        if state.suppressed_in_window > 0 {
            lines.push(format!(
                "redku-shell: suppressed {} subscription exit logs in the last {}s",
                state.suppressed_in_window,
                SUB_EXIT_LOG_WINDOW.as_secs()
            ));
        }
        state.window_start = now;
        state.emitted_in_window = 0;
        state.suppressed_in_window = 0;
    }
    let (count, milestone) = {
        let entry = state
            .counts
            .entry((name.to_string(), reason.as_str()))
            .or_insert(0);
        *entry += 1;
        (*entry, *entry == 1 || (*entry).is_multiple_of(100))
    };
    if milestone {
        if state.emitted_in_window < SUB_EXIT_LOG_MAX_PER_WINDOW {
            state.emitted_in_window += 1;
            lines.push(format!(
                "redku-shell: subscription {name} closed ({}) #{count}",
                reason.as_str()
            ));
        } else {
            state.suppressed_in_window += 1;
        }
    }
    (count, lines)
}

/// Count one subscription exit for (topic, reason) and log the 1st
/// and every 100th sighting, so a 0.5/s reconnect loop leaves one
/// line per 200 s instead of recreating a log flood. Returns the
/// running count for (topic, reason).
pub fn sub_exit_log(name: &str, reason: SubExit) -> u64 {
    let (count, lines) = {
        let mut guard = SUB_EXIT_LOG.lock().unwrap();
        let state = guard.get_or_insert_with(|| SubExitLogState::new(Instant::now()));
        sub_exit_log_at(state, name, reason, Instant::now())
    };
    for line in &lines {
        eprintln!("{line}");
    }
    count
}

pub async fn serve_subscription_named(
    name: String,
    topic: Arc<StateTopic>,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    mut reader_half: tokio::net::unix::OwnedReadHalf,
    quit: tokio::sync::watch::Receiver<bool>,
) {
    let subscription = topic.subscribe();
    let subscription_id = subscription.id;
    let (tx, mut rx) = mpsc::channel::<Frame>(64);
    match subscription.kind {
        SubscriptionKind::State(mut watch_rx) => {
            let tx = tx.clone();
            tokio::spawn(async move {
                loop {
                    if watch_rx.borrow().is_none() {
                        if watch_rx.changed().await.is_err() {
                            return;
                        }
                        continue;
                    }
                    let frame = (*watch_rx.borrow()).clone().unwrap();
                    if tx.send(frame).await.is_err() {
                        return;
                    }
                    if watch_rx.changed().await.is_err() {
                        return;
                    }
                }
            });
        }
        SubscriptionKind::Ordered(std_rx) => {
            let tx = tx.clone();
            std::thread::spawn(move || {
                while let Ok(frame) = std_rx.recv() {
                    if tx.blocking_send(frame).is_err() {
                        return;
                    }
                }
            });
        }
    }
    let mut quit = quit;
    let mut reason = SubExit::ChannelClosed;
    loop {
        tokio::select! {
            frame = rx.recv() => {
                match frame {
                    Some(frame) => {
                        if writer.write_all(&frame).await.is_err()
                            || writer.write_all(b"\n").await.is_err()
                        {
                            reason = SubExit::WriterError;
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = read_eof(&mut reader_half) => {
                reason = SubExit::ClientEof;
                break;
            }
            changed = quit.changed() => {
                if changed.is_ok() && *quit.borrow() {
                    reason = SubExit::Quit;
                    break;
                }
            }
        }
    }
    topic.unsubscribe_id(subscription_id);
    sub_exit_log(&name, reason);
}

async fn read_eof(reader: &mut tokio::net::unix::OwnedReadHalf) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => continue,
        }
    }
}

pub async fn serve_calls(
    mut writer: tokio::net::unix::OwnedWriteHalf,
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    first_line: String,
    calls: Arc<CallRegistry>,
) {
    // Replies are serialized through one writer task because calls may finish
    // out of order (concurrent handlers); the reader loop decides admission.
    let (reply_tx, mut reply_rx) = mpsc::channel::<String>(64);
    let writer_task = tokio::spawn(async move {
        while let Some(reply) = reply_rx.recv().await {
            if writer.write_all(reply.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
            {
                break;
            }
        }
    });
    let mut line = first_line;
    loop {
        if let Some(rest_str) = line.trim().strip_prefix("call ") {
            // One owned copy per call (the spawn closures need 'static
            // text); the panic fallback shares it via Arc instead of
            // a second full String clone.
            let rest: Arc<str> = Arc::from(rest_str.trim());
            let (method, _) = split_call(&rest);
            let concurrent = calls.order(method) == CallOrder::Concurrent;
            if concurrent {
                // Explicitly independent handlers (tray interactions) run on a
                // blocking task and do not hold up the next line: a slow
                // AboutToShow on an unresponsive app cannot stall a later tray
                // click queued on the same UI connection. Awaiting the join
                // handle in a task still turns a panicking handler into an
                // error reply instead of dropping the caller's reply forever.
                let calls = Arc::clone(&calls);
                let tx = reply_tx.clone();
                let rest_for_panic = Arc::clone(&rest);
                tokio::spawn(async move {
                    let reply = tokio::task::spawn_blocking(move || handle_call(&calls, &rest))
                        .await
                        .unwrap_or_else(|_| panic_reply(&rest_for_panic));
                    let _ = tx.send(reply).await;
                });
            } else {
                // Ordered calls are awaited before reading the next line, so
                // request order is preserved even for fire-and-forget QML
                // state mutations that send no id and ignore replies. Running
                // the handler on the blocking pool keeps a slow ordered
                // handler off the async worker threads.
                let calls = Arc::clone(&calls);
                let rest_for_panic = Arc::clone(&rest);
                let reply = tokio::task::spawn_blocking(move || handle_call(&calls, &rest))
                    .await
                    .unwrap_or_else(|_| panic_reply(&rest_for_panic));
                if reply_tx.send(reply).await.is_err() {
                    break;
                }
            }
        }
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => continue,
        }
    }
    drop(reply_tx);
    let _ = writer_task.await;
}

fn split_call(rest: &str) -> (&str, &str) {
    let rest = rest.trim();
    match rest.split_once(' ') {
        Some((method, args)) => (method, args.trim()),
        None => (rest, ""),
    }
}

fn call_request_id(rest: &str) -> Option<Value> {
    let (_method, raw) = split_call(rest);
    if raw.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(raw).ok()?.get("id").cloned()
}

fn panic_reply(rest: &str) -> String {
    call_reply(
        call_request_id(rest),
        None,
        Some("call handler panicked".to_string()),
    )
}

pub fn handle_call(calls: &CallRegistry, rest: &str) -> String {
    let (method, raw) = split_call(rest);
    let args_value: Value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(raw).unwrap_or(Value::Null)
    };
    let id = args_value.get("id").cloned();
    let Some(handler) = calls.get(method) else {
        return call_reply(id, None, Some(format!("unknown method: {method}")));
    };
    match handler(args_value) {
        Ok(result) => call_reply(id, Some(result), None),
        Err(err) => call_reply(id, None, Some(err)),
    }
}

pub fn call_reply(id: Option<Value>, result: Option<Value>, error: Option<String>) -> String {
    let mut map = serde_json::Map::new();
    map.insert("ok".to_string(), Value::Bool(error.is_none()));
    if let Some(id) = id {
        map.insert("id".to_string(), id);
    }
    if let Some(err) = error {
        map.insert("error".to_string(), Value::String(err));
    } else if let Some(result) = result {
        if !result.is_null() {
            map.insert("result".to_string(), result);
        }
    }
    serde_json::to_string(&Value::Object(map))
        .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"reply marshal failed\"}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ordered_frames(subscription: Subscription) -> Vec<Value> {
        match subscription.kind {
            SubscriptionKind::Ordered(rx) => {
                let mut out = Vec::new();
                while let Ok(frame) = rx.try_recv() {
                    out.push(serde_json::from_slice(&frame).expect("json frame"));
                }
                out
            }
            SubscriptionKind::State(_) => panic!("expected ordered subscription"),
        }
    }

    fn state_frame(subscription: &Subscription) -> Frame {
        match &subscription.kind {
            SubscriptionKind::State(rx) => rx.borrow().clone().expect("state frame published"),
            SubscriptionKind::Ordered(_) => panic!("expected state subscription"),
        }
    }

    fn toggle_seq(seq: u64) -> (Value, Value) {
        (
            json!({"action": "toggle", "seq": seq}),
            json!({"action": "idle", "seq": seq}),
        )
    }

    #[test]
    fn subscriber_change_listener_sees_attach_and_detach_counts() {
        let topic = StateTopic::new();
        let counts = Arc::new(Mutex::new(Vec::new()));
        let counts2 = Arc::clone(&counts);
        topic.on_subscriber_change(move |count| counts2.lock().unwrap().push(count));
        let sub = topic.subscribe();
        topic.publish(br#"{"v":1}"#.to_vec());
        topic.unsubscribe_id(sub.id);
        assert_eq!(*counts.lock().unwrap(), vec![1, 0]);
    }

    #[test]
    fn toggle_with_no_subscriber_waits_for_the_first_one_once() {
        let topic = StateTopic::new_event();
        let (toggle, idle) = toggle_seq(1);
        assert!(!topic.publish_toggle_json(&toggle, &idle));
        let frames = ordered_frames(topic.subscribe());
        // `last` is the clearing idle frame; the held toggle follows it.
        assert_eq!(frames.last(), Some(&toggle), "frames = {frames:?}");
        // The pending toggle was consumed: a reconnect sees only stale-free state.
        let again = ordered_frames(topic.subscribe());
        assert!(
            again.iter().all(|frame| frame != &toggle),
            "toggle replayed on second subscriber: {again:?}"
        );
    }

    #[test]
    fn two_toggles_before_a_subscriber_cancel_out() {
        let topic = StateTopic::new_event();
        let (first, idle1) = toggle_seq(1);
        let (second, idle2) = toggle_seq(2);
        assert!(!topic.publish_toggle_json(&first, &idle1));
        assert!(!topic.publish_toggle_json(&second, &idle2));
        let frames = ordered_frames(topic.subscribe());
        assert!(
            frames
                .iter()
                .all(|frame| frame.get("action") != Some(&json!("toggle"))),
            "two presses from a closed surface must not open it: {frames:?}"
        );
    }

    #[test]
    fn live_subscriber_gets_toggle_then_idle_in_order() {
        let topic = StateTopic::new_event();
        let subscription = topic.subscribe();
        let (toggle, idle) = toggle_seq(7);
        assert!(topic.publish_toggle_json(&toggle, &idle));
        assert_eq!(ordered_frames(subscription), vec![toggle, idle]);
    }

    #[test]
    fn published_state_frame_shares_one_allocation_and_suppresses_identical() {
        let topic = StateTopic::new();
        let early = topic.subscribe();
        topic.publish(br#"{"v":1}"#.to_vec());
        let late = topic.subscribe();

        let stored = topic
            .inner
            .lock()
            .unwrap()
            .last
            .clone()
            .expect("last frame");
        let early_frame = state_frame(&early);
        let late_frame = state_frame(&late);
        assert!(
            Arc::ptr_eq(&stored, &early_frame),
            "stored frame must share the subscriber allocation"
        );
        assert!(
            Arc::ptr_eq(&early_frame, &late_frame),
            "two subscribers must share one frame allocation"
        );
        assert_eq!(&*early_frame, br#"{"v":1}"#);

        // Suppression happens before conversion, so an identical
        // republish leaves the shared allocation untouched.
        topic.publish(br#"{"v":1}"#.to_vec());
        let stored_after = topic
            .inner
            .lock()
            .unwrap()
            .last
            .clone()
            .expect("last frame");
        assert!(Arc::ptr_eq(&stored, &stored_after));
        assert!(Arc::ptr_eq(&stored_after, &state_frame(&early)));

        topic.publish(br#"{"v":2}"#.to_vec());
        let next = state_frame(&early);
        assert!(!Arc::ptr_eq(&early_frame, &next));
        assert!(Arc::ptr_eq(&next, &state_frame(&late)));
        assert_eq!(&*next, br#"{"v":2}"#);
    }

    #[test]
    fn newer_request_replaces_pending_instead_of_cancelling() {
        let topic = StateTopic::new_event();
        let first = json!({"action": "logout", "seq": 1});
        let idle1 = json!({"action": "idle", "seq": 1});
        let second = json!({"action": "shutdown", "seq": 2});
        let idle2 = json!({"action": "idle", "seq": 2});
        assert!(!topic.publish_request_json(&first, &idle1));
        assert!(!topic.publish_request_json(&second, &idle2));
        let frames = ordered_frames(topic.subscribe());
        let requests: Vec<&Value> = frames
            .iter()
            .filter(|frame| frame.get("action") != Some(&json!("idle")))
            .collect();
        assert_eq!(requests, vec![&second], "frames = {frames:?}");
    }

    #[test]
    fn stale_pending_toggle_is_dropped() {
        let topic = StateTopic::new_event();
        let (toggle, _idle) = toggle_seq(9);
        {
            let mut inner = topic.inner.lock().unwrap();
            inner.pending = vec![(
                String::new(),
                Instant::now() - PENDING_EVENT_TTL - Duration::from_millis(1),
                Arc::from(serde_json::to_vec(&toggle).unwrap()),
            )];
        }
        let frames = ordered_frames(topic.subscribe());
        assert!(frames.is_empty(), "stale toggle delivered: {frames:?}");
    }

    #[test]
    fn keyed_pending_toggles_are_independent_and_cancel_per_key() {
        let topic = StateTopic::new_event();
        let (overview, idle1) = toggle_seq(1);
        let (notify, idle2) = toggle_seq(2);
        assert!(!topic.publish_toggle_keyed_json("overview", &overview, &idle1));
        assert!(!topic.publish_toggle_keyed_json("notifications", &notify, &idle2));
        let frames = ordered_frames(topic.subscribe());
        let toggles: Vec<&Value> = frames
            .iter()
            .filter(|frame| frame.get("action") == Some(&json!("toggle")))
            .collect();
        assert_eq!(toggles, vec![&overview, &notify], "frames = {frames:?}");

        // Two presses for one surface cancel only that surface.
        let topic2 = StateTopic::new_event();
        let (a, ai) = toggle_seq(3);
        let (b, bi) = toggle_seq(4);
        let (c, ci) = toggle_seq(5);
        assert!(!topic2.publish_toggle_keyed_json("overview", &a, &ai));
        assert!(!topic2.publish_toggle_keyed_json("overview", &b, &bi));
        assert!(!topic2.publish_toggle_keyed_json("notifications", &c, &ci));
        let frames2 = ordered_frames(topic2.subscribe());
        let toggles2: Vec<&Value> = frames2
            .iter()
            .filter(|frame| frame.get("action") == Some(&json!("toggle")))
            .collect();
        assert_eq!(toggles2, vec![&c], "frames = {frames2:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ordered_calls_preserve_request_order_on_one_connection() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let calls = Arc::new(CallRegistry::default());
        let applied = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let first_log = Arc::clone(&applied);
        calls.register("first", move |_| {
            first_log.lock().unwrap().push("first-start");
            std::thread::sleep(Duration::from_millis(300));
            first_log.lock().unwrap().push("first-end");
            Ok(json!("first"))
        });
        let second_log = Arc::clone(&applied);
        calls.register("second", move |_| {
            second_log.lock().unwrap().push("second");
            Ok(json!("second"))
        });
        // Unregistered methods default to ordered too; concurrent execution
        // is an explicit opt-in for independent handlers.
        assert_eq!(calls.order("first"), CallOrder::Ordered);
        assert_eq!(calls.order("unknown"), CallOrder::Ordered);

        let (client, server) = tokio::net::UnixStream::pair().expect("unix pair");
        let (server_read, server_write) = server.into_split();
        let server_task = tokio::spawn(serve_calls(
            server_write,
            BufReader::new(server_read),
            "call first".to_string(),
            Arc::clone(&calls),
        ));
        let (client_read, mut client_write) = client.into_split();
        client_write
            .write_all(b"call second\n")
            .await
            .expect("write second call");
        let mut lines = BufReader::new(client_read).lines();

        let first = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("first reply arrives")
            .expect("read reply")
            .expect("reply line");
        assert!(
            first.contains("\"first\""),
            "unexpected first reply: {first}"
        );
        let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("second reply arrives")
            .expect("read reply")
            .expect("reply line");
        assert!(
            second.contains("\"second\""),
            "unexpected second reply: {second}"
        );
        assert_eq!(
            &*applied.lock().unwrap(),
            &["first-start", "first-end", "second"],
            "ordered calls must apply in request order"
        );

        drop(client_write);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_tray_call_does_not_block_a_later_call_on_the_same_connection() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let calls = Arc::new(CallRegistry::default());
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        calls.register_concurrent("tray.aboutToShow", move |_| {
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(700));
            Ok(json!("slow"))
        });
        calls.register_concurrent("tray.menuEvent", |_| Ok(json!("fast")));
        assert_eq!(calls.order("tray.aboutToShow"), CallOrder::Concurrent);
        assert_eq!(calls.order("tray.menuEvent"), CallOrder::Concurrent);

        let (client, server) = tokio::net::UnixStream::pair().expect("unix pair");
        let (server_read, server_write) = server.into_split();
        let server_task = tokio::spawn(serve_calls(
            server_write,
            BufReader::new(server_read),
            "call tray.aboutToShow {\"service\":\"app\"}".to_string(),
            Arc::clone(&calls),
        ));
        tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
            .await
            .expect("slow handler started")
            .expect("started signal");

        let (client_read, mut client_write) = client.into_split();
        client_write
            .write_all(b"call tray.menuEvent {\"service\":\"app\",\"item\":2}\n")
            .await
            .expect("write fast call");
        let mut lines = BufReader::new(client_read).lines();

        let started = Instant::now();
        let first = tokio::time::timeout(Duration::from_millis(400), lines.next_line())
            .await
            .expect("fast reply must not wait behind a slow tray handler")
            .expect("read reply")
            .expect("reply line");
        assert!(first.contains("\"fast\""), "unexpected fast reply: {first}");
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "fast tray call was serialized behind slow tray call: {:?}",
            started.elapsed()
        );

        let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("slow reply arrives")
            .expect("read reply")
            .expect("reply line");
        assert!(
            second.contains("\"slow\""),
            "unexpected slow reply: {second}"
        );

        drop(client_write);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_tray_call_does_not_block_an_ordered_call_behind_it() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let calls = Arc::new(CallRegistry::default());
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        calls.register_concurrent("tray.aboutToShow", move |_| {
            let _ = started_tx.send(());
            std::thread::sleep(Duration::from_millis(700));
            Ok(json!("slow"))
        });
        calls.register("settings.patch", |_| Ok(json!("patched")));

        let (client, server) = tokio::net::UnixStream::pair().expect("unix pair");
        let (server_read, server_write) = server.into_split();
        let server_task = tokio::spawn(serve_calls(
            server_write,
            BufReader::new(server_read),
            "call tray.aboutToShow {\"service\":\"app\"}".to_string(),
            Arc::clone(&calls),
        ));
        tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
            .await
            .expect("slow handler started")
            .expect("started signal");

        let (client_read, mut client_write) = client.into_split();
        client_write
            .write_all(b"call settings.patch {\"path\":\"qsbar\"}\n")
            .await
            .expect("write ordered call");
        let mut lines = BufReader::new(client_read).lines();

        let first = tokio::time::timeout(Duration::from_millis(400), lines.next_line())
            .await
            .expect("ordered reply must not wait behind an unrelated concurrent tray call")
            .expect("read reply")
            .expect("reply line");
        assert!(first.contains("\"patched\""), "unexpected reply: {first}");

        let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("slow reply arrives")
            .expect("read reply")
            .expect("reply line");
        assert!(
            second.contains("\"slow\""),
            "unexpected slow reply: {second}"
        );

        drop(client_write);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn panicking_ordered_call_replies_with_error_and_keeps_the_connection() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let calls = Arc::new(CallRegistry::default());
        calls.register("explodes", |_| -> Result<Value, String> {
            panic!("ordered handler panic")
        });
        calls.register("after", |_| Ok(json!("after-ok")));

        let (client, server) = tokio::net::UnixStream::pair().expect("unix pair");
        let (server_read, server_write) = server.into_split();
        let server_task = tokio::spawn(serve_calls(
            server_write,
            BufReader::new(server_read),
            "call explodes {\"id\":7}".to_string(),
            Arc::clone(&calls),
        ));
        let (client_read, mut client_write) = client.into_split();
        client_write
            .write_all(b"call after {\"id\":8}\n")
            .await
            .expect("write later call");
        let mut lines = BufReader::new(client_read).lines();

        let first = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("panic reply must not hang the connection")
            .expect("read reply")
            .expect("reply line");
        let first_value: Value = serde_json::from_str(&first).expect("reply json");
        assert_eq!(
            first_value.get("ok"),
            Some(&json!(false)),
            "panic must become an error reply: {first}"
        );
        assert_eq!(
            first_value.get("id"),
            Some(&json!(7)),
            "panic reply keeps the request id: {first}"
        );
        assert!(
            first_value
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|err| err.contains("call handler panicked")),
            "unexpected panic error: {first}"
        );

        let second = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("connection stays usable after a panic")
            .expect("read reply")
            .expect("reply line");
        assert!(
            second.contains("\"after-ok\""),
            "ordered call after a panic did not run: {second}"
        );

        drop(client_write);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn panicking_concurrent_call_replies_with_error_without_blocking_later_calls() {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

        let calls = Arc::new(CallRegistry::default());
        calls.register_concurrent("tray.aboutToShow", |_| -> Result<Value, String> {
            panic!("concurrent handler panic")
        });
        calls.register_concurrent("tray.menuEvent", |_| Ok(json!("clicked")));

        let (client, server) = tokio::net::UnixStream::pair().expect("unix pair");
        let (server_read, server_write) = server.into_split();
        let server_task = tokio::spawn(serve_calls(
            server_write,
            BufReader::new(server_read),
            "call tray.aboutToShow {\"service\":\"app\",\"id\":11}".to_string(),
            Arc::clone(&calls),
        ));
        let (client_read, mut client_write) = client.into_split();
        client_write
            .write_all(b"call tray.menuEvent {\"service\":\"app\",\"item\":2,\"id\":12}\n")
            .await
            .expect("write later tray call");
        let mut lines = BufReader::new(client_read).lines();

        let mut replies = Vec::new();
        for _ in 0..2 {
            replies.push(
                tokio::time::timeout(Duration::from_secs(2), lines.next_line())
                    .await
                    .expect("both replies arrive without waiting on a socket timeout")
                    .expect("read reply")
                    .expect("reply line"),
            );
        }
        let values: Vec<Value> = replies
            .iter()
            .map(|line| serde_json::from_str(line).expect("reply json"))
            .collect();
        let panic_reply = values
            .iter()
            .find(|value| value.get("id") == Some(&json!(11)))
            .expect("reply for the panicking call");
        assert_eq!(panic_reply.get("ok"), Some(&json!(false)));
        assert!(
            panic_reply
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|err| err.contains("call handler panicked")),
            "unexpected panic reply: {panic_reply}"
        );
        let later = values
            .iter()
            .find(|value| value.get("id") == Some(&json!(12)))
            .expect("reply for the later tray call");
        assert_eq!(later.get("ok"), Some(&json!(true)));
        assert_eq!(later.get("result"), Some(&json!("clicked")));

        drop(client_write);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[test]
    fn sub_exit_log_bounds_total_lines_across_many_keys() {
        // A churn storm across many (topic, reason) keys emits one
        // first-sighting milestone per key; the global budget must cap
        // total lines per window and carry the suppressed count into
        // one summary line when the next window opens.
        let t0 = Instant::now();
        let mut state = SubExitLogState::new(t0);
        let mut total = 0usize;
        for i in 0..30 {
            let (_, lines) = sub_exit_log_at(
                &mut state,
                &format!("test-storm-{i}"),
                SubExit::ClientEof,
                t0,
            );
            total += lines.len();
        }
        assert_eq!(total, SUB_EXIT_LOG_MAX_PER_WINDOW as usize);
        let (_, lines) = sub_exit_log_at(
            &mut state,
            "test-storm-final",
            SubExit::ClientEof,
            t0 + SUB_EXIT_LOG_WINDOW + Duration::from_secs(1),
        );
        assert_eq!(lines.len(), 2, "summary plus the new milestone: {lines:?}");
        assert!(
            lines[0].contains("suppressed 10 subscription exit logs"),
            "summary carries the suppressed count: {lines:?}"
        );
        assert!(lines[1].contains("test-storm-final"), "{lines:?}");
    }

    #[test]
    fn sub_exit_log_counts_per_topic_and_reason() {
        let name = "test-exit-log-topic";
        let a = sub_exit_log(name, SubExit::ClientEof);
        let b = sub_exit_log(name, SubExit::ClientEof);
        let c = sub_exit_log(name, SubExit::WriterError);
        assert_eq!(b, a + 1);
        assert!(c >= 1);
    }

    #[tokio::test]
    async fn serve_subscription_logs_client_eof_by_name() {
        // A deliberate client close must end the serving loop, drop
        // the subscription, and record exactly one client-eof exit
        // under the topic name (the next manual count is therefore 2).
        let name = "test-serve-eof-topic";
        let topic = Arc::new(StateTopic::new());
        topic.publish_json(&json!({"v": 1}));
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (read_half, write_half) = server.into_split();
        let (client_read, client_write) = client.into_split();
        let (_quit_tx, quit_rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(serve_subscription_named(
            name.to_string(),
            Arc::clone(&topic),
            write_half,
            read_half,
            quit_rx,
        ));
        // First frame arrives, then the client goes away.
        let mut lines = BufReader::new(client_read).lines();
        let first = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("first frame in time")
            .expect("read reply")
            .expect("first frame present");
        assert_eq!(
            serde_json::from_str::<Value>(&first).unwrap(),
            json!({"v": 1})
        );
        drop(client_write);
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve loop ends on client EOF")
            .expect("serve task");
        assert_eq!(topic.subscriber_count(), 0);
        assert_eq!(sub_exit_log(name, SubExit::ClientEof), 2);
    }
}
