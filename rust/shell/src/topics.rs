//! Typed subsystem state streams over the control socket: `subscribe
//! <topic>` sends a full-state JSON frame at once, then a fresh frame on
//! every change (byte-identical frames suppressed); `call <topic>.<method>
//! <json>` is request/response on a long-lived connection. Mirrors
//! `ryoku/shell/ipc/statestream.go`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

pub type CallFn = Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>;

#[derive(Default)]
pub struct CallRegistry {
    map: Mutex<HashMap<String, CallFn>>,
}

impl CallRegistry {
    pub fn register<F>(&self, method: &str, handler: F)
    where
        F: Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
    {
        self.map
            .lock()
            .unwrap()
            .insert(method.to_string(), Arc::new(handler));
    }

    pub fn get(&self, method: &str) -> Option<CallFn> {
        self.map.lock().unwrap().get(method).cloned()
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

enum SubscriptionKind {
    State(tokio::sync::watch::Receiver<Option<Vec<u8>>>),
    Ordered(std::sync::mpsc::Receiver<Vec<u8>>),
}

enum SubEntry {
    State(tokio::sync::watch::Sender<Option<Vec<u8>>>),
    Ordered(std::sync::mpsc::SyncSender<Vec<u8>>),
}

pub struct StateTopic {
    inner: Mutex<TopicInner>,
    ordered: bool,
}

struct TopicInner {
    subs: Vec<(u64, SubEntry)>,
    last: Option<Vec<u8>>,
    next_id: u64,
}

impl StateTopic {
    pub fn new() -> StateTopic {
        StateTopic {
            inner: Mutex::new(TopicInner {
                subs: Vec::new(),
                last: None,
                next_id: 1,
            }),
            ordered: false,
        }
    }

    pub fn new_event() -> StateTopic {
        StateTopic {
            inner: Mutex::new(TopicInner {
                subs: Vec::new(),
                last: None,
                next_id: 1,
            }),
            ordered: true,
        }
    }

    /// Registers a subscriber. The last published frame (if any) is
    /// delivered first.
    pub fn subscribe(&self) -> Subscription {
        let mut inner = self.inner.lock().unwrap();
        let id = inner.next_id;
        inner.next_id += 1;
        if self.ordered {
            let (sender, receiver) = std::sync::mpsc::sync_channel(64);
            if let Some(last) = &inner.last {
                let _ = sender.send(last.clone());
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
        }
    }

    pub fn unsubscribe_id(&self, id: u64) {
        self.inner
            .lock()
            .unwrap()
            .subs
            .retain(|(sub_id, _)| *sub_id != id);
    }

    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().unwrap().subs.len()
    }

    /// Publishes one frame (newline added by the serving loop). Ordinary
    /// topics suppress byte-identical repeats and coalesce unread frames
    /// to the latest; ordered topics deliver every frame in order
    /// (blocking when a subscriber's queue is full, as Go's select does).
    pub fn publish(&self, frame: Vec<u8>) {
        let mut inner = self.inner.lock().unwrap();
        if !self.ordered && inner.last.as_deref() == Some(frame.as_slice()) {
            return;
        }
        inner.last = Some(frame.clone());
        if self.ordered {
            inner.subs.retain(|(_, entry)| match entry {
                SubEntry::Ordered(sender) => sender.send(frame.clone()).is_ok(),
                SubEntry::State(sender) => {
                    let _ = sender.send(Some(frame.clone()));
                    true
                }
            });
        } else {
            inner.subs.retain(|(_, entry)| match entry {
                SubEntry::State(sender) => {
                    let _ = sender.send(Some(frame.clone()));
                    true
                }
                SubEntry::Ordered(sender) => sender.try_send(frame.clone()).is_ok(),
            });
        }
    }

    pub fn publish_json(&self, value: &Value) {
        if let Ok(bytes) = serde_json::to_vec(value) {
            self.publish(bytes);
        }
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

    pub fn get(&self, name: &str) -> Option<Arc<StateTopic>> {
        self.map.lock().unwrap().get(name).cloned()
    }
}

// --- serving ---------------------------------------------------------------

pub async fn serve_subscription(
    topic: Arc<StateTopic>,
    mut writer: tokio::net::unix::OwnedWriteHalf,
    mut reader_half: tokio::net::unix::OwnedReadHalf,
    quit: tokio::sync::watch::Receiver<bool>,
) {
    let subscription = topic.subscribe();
    let subscription_id = subscription.id;
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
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
    loop {
        tokio::select! {
            frame = rx.recv() => {
                match frame {
                    Some(bytes) => {
                        let mut out = bytes;
                        out.push(b'\n');
                        if writer.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                    None => break,
                }
            }
            _ = read_eof(&mut reader_half) => break,
            changed = quit.changed() => {
                if changed.is_ok() && *quit.borrow() {
                    break;
                }
            }
        }
    }
    topic.unsubscribe_id(subscription_id);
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
    let mut line = first_line;
    loop {
        if let Some(rest) = line.strip_prefix("call ") {
            let reply = handle_call(&calls, rest);
            if writer.write_all(reply.as_bytes()).await.is_err()
                || writer.write_all(b"\n").await.is_err()
            {
                return;
            }
        }
        let mut next = String::new();
        match reader.read_line(&mut next).await {
            Ok(0) | Err(_) => return,
            Ok(_) => line = next.trim().to_string(),
        }
    }
}

pub fn handle_call(calls: &CallRegistry, rest: &str) -> String {
    let rest = rest.trim();
    let (method, raw) = match rest.split_once(' ') {
        Some((method, args)) => (method, args.trim().to_string()),
        None => (rest, String::new()),
    };
    let args_value: Value = if raw.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&raw).unwrap_or(Value::Null)
    };
    let id = args_value.get("id").cloned();
    let Some(handler) = calls.get(method) else {
        return call_reply(id, None, Some(format!("unknown method: {method}")));
    };
    let raw_value = if raw.is_empty() {
        Value::Null
    } else {
        args_value.clone()
    };
    match handler(raw_value) {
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
