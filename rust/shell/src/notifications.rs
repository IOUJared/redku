//! Notification server (`org.freedesktop.Notifications`): the daemon
//! owns the well-known name whenever the GPUI shell-ui runs (or
//! `REDKU_NOTIFICATIONS_DAEMON=1` forces it); without either, the
//! Quickshell shell's NotificationServer keeps owning the name. If
//! another server (dunst) already holds it, ownership retries in
//! the background. Tracks notifications in
//! memory, streams `{notifications:[...]}` frames (newest first) on
//! the `notifications` topic, and serves close/invoke intents from
//! the socket calls `notifications.close|clear|invoke|state`.
//! Port of the QS Notifs.qml model: history is every tracked
//! non-transient entry capped at 100 (oldest released), replaces_id
//! updates in place, transient entries leave on close/expire only.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{interface, Connection};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const NOTIF_NAME: &str = "org.freedesktop.Notifications";
pub const NOTIF_PATH: &str = "/org/freedesktop/Notifications";
pub const NOTIF_IFACE: &str = "org.freedesktop.Notifications";
pub const HISTORY_LIMIT: usize = 100;
/// Temporary gate until the GPUI popups land and fold this into the
/// shell-ui enabled check (see lifecycle::shell_ui_enabled).
pub const NOTIFICATIONS_DAEMON_ENV: &str = "REDKU_NOTIFICATIONS_DAEMON";

#[derive(Debug, Clone, Serialize)]
pub struct NotifAction {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotifRecord {
    pub id: u32,
    #[serde(rename = "appName")]
    pub app_name: String,
    #[serde(rename = "appIcon")]
    pub app_icon: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<NotifAction>,
    pub urgency: u8,
    pub category: String,
    #[serde(rename = "desktopEntry")]
    pub desktop_entry: String,
    #[serde(rename = "expireTimeout")]
    pub expire_timeout: i32,
    pub transient: bool,
    #[serde(rename = "imagePath", skip_serializing_if = "String::is_empty")]
    pub image_path: String,
    #[serde(rename = "soundName", skip_serializing_if = "String::is_empty")]
    pub sound_name: String,
    #[serde(rename = "suppressSound", skip_serializing_if = "is_false")]
    pub suppress_sound: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<i32>,
    #[serde(rename = "arrivalMs")]
    pub arrival_ms: u64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn hint_bool(hints: &HashMap<String, OwnedValue>, key: &str, default: bool) -> bool {
    match hints.get(key).map(|v| &**v) {
        Some(Value::Bool(v)) => *v,
        _ => default,
    }
}

fn hint_str(hints: &HashMap<String, OwnedValue>, key: &str) -> String {
    match hints.get(key).map(|v| &**v) {
        Some(Value::Str(v)) => v.to_string(),
        _ => String::new(),
    }
}

fn hint_i32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    match hints.get(key).map(|v| &**v) {
        Some(Value::I32(v)) => Some(*v),
        Some(Value::U32(v)) => i32::try_from(*v).ok(),
        _ => None,
    }
}

fn hint_u8(hints: &HashMap<String, OwnedValue>, key: &str, default: u8) -> u8 {
    match hints.get(key).map(|v| &**v) {
        Some(Value::U8(v)) => *v,
        _ => default,
    }
}

fn parse_actions(raw: &[String]) -> Vec<NotifAction> {
    raw.chunks(2)
        .filter_map(|pair| {
            pair.first().map(|key| NotifAction {
                key: key.clone(),
                label: pair.get(1).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

/// Decodes the `image-data` hint ((iiibiiay)) to a PNG file via the
/// tray's stored-block encoder. Only 8-bit RGB/RGBA payloads decode;
/// anything else leaves the notification imageless.
fn decode_image_data(value: &OwnedValue, dest: &std::path::Path) -> bool {
    let Value::Structure(data) = &**value else {
        return false;
    };
    let fields = data.fields();
    if fields.len() != 7 {
        return false;
    }
    let int_at = |index: usize| -> Option<i32> {
        match fields.get(index) {
            Some(Value::I32(v)) => Some(*v),
            _ => None,
        }
    };
    let (Some(width), Some(height), Some(rowstride), Some(bits), Some(channels)) =
        (int_at(0), int_at(1), int_at(2), int_at(4), int_at(5))
    else {
        return false;
    };
    if bits != 8 || !(channels == 3 || channels == 4) || width <= 0 || height <= 0 {
        return false;
    }
    let Value::Array(bytes) = &fields[6] else {
        return false;
    };
    let mut rgba: Vec<u8> = Vec::with_capacity((width * height * 4) as usize);
    let mut index = 0usize;
    let read_byte = |index: &mut usize| -> Option<u8> {
        let value = bytes.get(*index).ok()?;
        *index += 1;
        match value {
            Some(Value::U8(v)) => Some(v),
            _ => None,
        }
    };
    for _row in 0..height {
        let row_start = rgba.len();
        for _col in 0..width {
            let (Some(r), Some(g), Some(b)) = (
                read_byte(&mut index),
                read_byte(&mut index),
                read_byte(&mut index),
            ) else {
                return false;
            };
            let alpha = if channels == 4 {
                match read_byte(&mut index) {
                    Some(a) => a,
                    None => return false,
                }
            } else {
                255
            };
            rgba.extend_from_slice(&[r, g, b, alpha]);
        }
        let row_len = rgba.len() - row_start;
        if (rowstride as usize) > row_len {
            let pad = (rowstride as usize) - row_len;
            if index + pad > bytes.len() {
                return false;
            }
            index += pad;
        }
    }
    let Some(png) = crate::dbus_services::tray::rgba_to_png(&rgba, width, height) else {
        return false;
    };
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(dest, png).is_ok()
}

fn notifications_cache_dir() -> PathBuf {
    let base = match std::env::var("XDG_CACHE_HOME") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"),
    };
    base.join("redku").join("notifications")
}

struct NotifInner {
    next_id: u32,
    records: Vec<NotifRecord>,
}

pub struct NotifShared {
    topic: Arc<StateTopic>,
    conn: Mutex<Option<Connection>>,
    inner: Mutex<NotifInner>,
    cache_dir: PathBuf,
}

impl NotifShared {
    fn new(topic: Arc<StateTopic>, cache_dir: PathBuf) -> Self {
        NotifShared {
            topic,
            conn: Mutex::new(None),
            inner: Mutex::new(NotifInner {
                next_id: 1,
                records: Vec::new(),
            }),
            cache_dir,
        }
    }

    fn install_connection(&self, conn: Connection) {
        *self.conn.lock().unwrap() = Some(conn);
    }

    fn frame_value(&self) -> Vec<NotifRecord> {
        let mut records = self.inner.lock().unwrap().records.clone();
        records.sort_by(|a, b| {
            b.arrival_ms
                .cmp(&a.arrival_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        records
    }

    fn publish(&self) {
        let frame = serde_json::json!({"notifications": self.frame_value()});
        self.topic.publish_json(&frame);
    }

    async fn emit_closed(&self, id: u32, reason: u32) {
        let conn = { self.conn.lock().unwrap().clone() };
        if let Some(conn) = conn {
            let _ = conn
                .emit_signal(
                    None::<&str>,
                    NOTIF_PATH,
                    NOTIF_IFACE,
                    "NotificationClosed",
                    &(id, reason),
                )
                .await;
        }
    }

    async fn emit_action(&self, id: u32, key: &str) {
        let conn = { self.conn.lock().unwrap().clone() };
        if let Some(conn) = conn {
            let _ = conn
                .emit_signal(
                    None::<&str>,
                    NOTIF_PATH,
                    NOTIF_IFACE,
                    "ActionInvoked",
                    &(id, key),
                )
                .await;
        }
    }

    /// Applies one Notify; returns (id, closed signals to emit).
    #[allow(clippy::too_many_arguments)] // the Notify wire shape
    fn apply_notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[String],
        hints: &HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> (u32, Vec<(u32, u32)>) {
        let transient = hint_bool(hints, "transient", false);
        let mut inner = self.inner.lock().unwrap();
        let id = if replaces_id != 0 && inner.records.iter().any(|r| r.id == replaces_id) {
            replaces_id
        } else {
            let id = inner.next_id;
            inner.next_id += 1;
            id
        };
        // Image data decodes to a cache file the popups can load.
        let mut image_path = hint_str(hints, "image-path");
        if image_path.is_empty() {
            if let Some(data) = hints.get("image-data") {
                let dest = self.cache_dir.join(format!("notif-{id}.png"));
                if decode_image_data(data, &dest) {
                    image_path = dest.to_string_lossy().into_owned();
                }
            }
        }
        let record = NotifRecord {
            id,
            app_name: app_name.to_string(),
            app_icon: app_icon.to_string(),
            summary: summary.to_string(),
            body: body.to_string(),
            actions: parse_actions(actions),
            urgency: hint_u8(hints, "urgency", 1),
            category: hint_str(hints, "category"),
            desktop_entry: hint_str(hints, "desktop-entry"),
            expire_timeout,
            transient,
            image_path,
            sound_name: hint_str(hints, "sound-name"),
            suppress_sound: hint_bool(hints, "suppress-sound", false),
            value: hint_i32(hints, "value"),
            arrival_ms: now_ms(),
        };
        if let Some(existing) = inner.records.iter_mut().find(|r| r.id == id) {
            *existing = record;
        } else {
            inner.records.push(record);
        }
        // History cap (Notifs.qml trimHistory): release the oldest
        // non-transient entries past the limit, oldest first.
        let mut closed = Vec::new();
        loop {
            let history: Vec<u32> = inner
                .records
                .iter()
                .filter(|r| !r.transient)
                .collect::<Vec<_>>()
                .iter()
                .map(|r| r.id)
                .collect();
            if history.len() <= HISTORY_LIMIT {
                break;
            }
            let oldest = inner
                .records
                .iter()
                .filter(|r| !r.transient)
                .min_by_key(|r| (r.arrival_ms, r.id))
                .map(|r| r.id);
            let Some(oldest_id) = oldest else { break };
            inner.records.retain(|r| r.id != oldest_id);
            closed.push((oldest_id, 1u32));
        }
        (id, closed)
    }

    /// Removes one record; returns its image file to unlink.
    fn remove_record(&self, id: u32) -> Option<NotifRecord> {
        let mut inner = self.inner.lock().unwrap();
        let position = inner.records.iter().position(|r| r.id == id)?;
        Some(inner.records.remove(position))
    }

    async fn close_record(&self, id: u32, reason: u32) -> bool {
        let Some(record) = self.remove_record(id) else {
            return false;
        };
        if !record.image_path.is_empty() {
            let _ = std::fs::remove_file(&record.image_path);
        }
        self.publish();
        self.emit_closed(id, reason).await;
        true
    }
}

struct NotificationsService {
    shared: Arc<NotifShared>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    async fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".to_string(),
            "body".to_string(),
            "icon-static".to_string(),
            "icon-theme".to_string(),
            "persistence".to_string(),
            "sound".to_string(),
        ]
    }

    #[allow(clippy::too_many_arguments)] // the Notify wire shape
    async fn notify(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let (id, closed) = self.shared.apply_notify(
            &app_name,
            replaces_id,
            &app_icon,
            &summary,
            &body,
            &actions,
            &hints,
            expire_timeout,
        );
        self.shared.publish();
        for (closed_id, reason) in closed {
            self.shared.emit_closed(closed_id, reason).await;
        }
        id
    }

    async fn close_notification(&self, id: u32) {
        self.shared.close_record(id, 3).await;
    }

    async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Redku Shell".to_string(),
            "Redku".to_string(),
            env!("CARGO_PKG_VERSION").to_string(),
            "1.2".to_string(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        emitter: &SignalEmitter<'_>,
        id: u32,
        action_key: String,
    ) -> zbus::Result<()>;
}

fn register_notification_calls(daemon: &Daemon, shared: &Arc<NotifShared>) {
    let s = Arc::clone(shared);
    daemon.register_call("notifications.close", move |args| {
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let reason = args
            .get("reason")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(2) as u32;
        let shared = Arc::clone(&s);
        spawn_close(shared, id, reason);
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.clear", move |_args| {
        let ids: Vec<u32> = s
            .inner
            .lock()
            .unwrap()
            .records
            .iter()
            .filter(|r| !r.transient)
            .map(|r| r.id)
            .collect();
        let shared = Arc::clone(&s);
        spawn_close_many(shared, ids);
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.invoke", move |args| {
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0) as u32;
        let key = args
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let exists = s.inner.lock().unwrap().records.iter().any(|r| r.id == id);
        if exists {
            let shared = Arc::clone(&s);
            spawn_invoke(shared, id, key);
        }
        Ok(serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("notifications.state", move |_args| {
        Ok(serde_json::json!({"notifications": s.frame_value()}))
    });
}

fn spawn_close(shared: Arc<NotifShared>, id: u32, reason: u32) {
    spawn_future(async move {
        shared.close_record(id, reason).await;
    });
}

fn spawn_close_many(shared: Arc<NotifShared>, ids: Vec<u32>) {
    spawn_future(async move {
        for id in ids {
            shared.close_record(id, 2).await;
        }
    });
}

fn spawn_invoke(shared: Arc<NotifShared>, id: u32, key: String) {
    spawn_future(async move {
        shared.emit_action(id, &key).await;
        shared.close_record(id, 2).await;
    });
}

/// Runs a close/invoke future on the daemon runtime when called from
/// a sync socket-call handler; falls back to a throwaway runtime.
fn spawn_future<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(future);
        }
        Err(_) => {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(future);
        }
    }
}

/// Whether the daemon should own the notification name: the
/// `REDKU_NOTIFICATIONS_DAEMON=1` env override, or whenever the GPUI
/// shell-ui will run (its popups consume this feed).
pub fn notifications_daemon_enabled() -> bool {
    std::env::var(NOTIFICATIONS_DAEMON_ENV)
        .map(|v| v == "1")
        .unwrap_or(false)
        || crate::lifecycle::shell_ui_enabled()
}

/// Brings the notification server up on the session bus (when
/// enabled), registers the `notifications` topic and control calls,
/// and publishes the initial empty frame. A missing bus or a name
/// held elsewhere logs and disables the service, like the tray.
pub async fn start_notifications(daemon: &Daemon) -> Option<Arc<NotifShared>> {
    if !notifications_daemon_enabled() {
        return None;
    }
    let cache_dir = notifications_cache_dir();
    let _ = std::fs::create_dir_all(&cache_dir);
    let shared = Arc::new(NotifShared::new(Arc::new(StateTopic::new()), cache_dir));
    let service = NotificationsService {
        shared: Arc::clone(&shared),
    };
    let builder = match zbus::connection::Builder::session() {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    let builder = match builder.serve_at(NOTIF_PATH, service) {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    let conn = match builder.build().await {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    };
    match conn
        .request_name_with_flags(NOTIF_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {}
        Ok(_) => {
            // Another server (dunst on some boxes) holds the name:
            // keep the object served and retry ownership in the
            // background so it lands cleanly if that holder exits.
            eprintln!("redku-shell: notifications name held elsewhere; retrying in background");
            let retry_shared = Arc::clone(&shared);
            let retry_conn = conn.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(10));
                    match retry_conn
                        .request_name_with_flags(
                            NOTIF_NAME,
                            zbus::fdo::RequestNameFlags::DoNotQueue.into(),
                        )
                        .await
                    {
                        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) => {
                            retry_shared.install_connection(retry_conn);
                            retry_shared.publish();
                            eprintln!("redku-shell: notifications name acquired");
                            break;
                        }
                        _ => {}
                    }
                }
            });
            daemon
                .topics
                .install("notifications", Arc::clone(&shared.topic));
            register_notification_calls(daemon, &shared);
            shared.publish();
            return Some(shared);
        }
        Err(err) => {
            eprintln!("redku-shell: notifications disabled: {err}");
            return None;
        }
    }
    shared.install_connection(conn);
    daemon
        .topics
        .install("notifications", Arc::clone(&shared.topic));
    register_notification_calls(daemon, &shared);
    shared.publish();
    Some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_with_topic() -> Arc<NotifShared> {
        Arc::new(NotifShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-notif-test-cache"),
        ))
    }

    #[test]
    fn notify_assigns_ids_and_replaces() {
        let shared = shared_with_topic();
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let (id1, _) = shared.apply_notify("App", 0, "", "Hi", "Body", &[], &hints, -1);
        assert_eq!(id1, 1);
        let (id2, _) = shared.apply_notify(
            "App",
            id1,
            "",
            "Hi again",
            "Body2",
            &["default".to_string(), "Open".to_string()],
            &hints,
            -1,
        );
        assert_eq!(id2, id1);
        let frame = shared.frame_value();
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].summary, "Hi again");
        assert_eq!(frame[0].actions[0].label, "Open");
    }

    #[test]
    fn history_trim_releases_oldest() {
        let shared = shared_with_topic();
        let hints: HashMap<String, OwnedValue> = HashMap::new();
        let mut last_closed = Vec::new();
        for i in 0..(HISTORY_LIMIT + 5) {
            let (_id, closed) =
                shared.apply_notify("App", 0, "", &format!("n{i}"), "", &[], &hints, -1);
            last_closed = closed;
        }
        assert_eq!(shared.frame_value().len(), HISTORY_LIMIT);
        assert_eq!(last_closed.len(), 1);
        assert_eq!(last_closed[0].1, 1);
    }

    #[test]
    fn hints_parse_urgency_transient_value() {
        let mut hints: HashMap<String, OwnedValue> = HashMap::new();
        hints.insert("urgency".to_string(), OwnedValue::from(2u8));
        hints.insert("transient".to_string(), OwnedValue::from(true));
        hints.insert("value".to_string(), OwnedValue::from(42i32));
        hints.insert(
            "desktop-entry".to_string(),
            OwnedValue::from(zbus::zvariant::Str::from_static("org.example.App")),
        );
        assert_eq!(hint_u8(&hints, "urgency", 1), 2);
        assert!(hint_bool(&hints, "transient", false));
        assert_eq!(hint_i32(&hints, "value"), Some(42));
        assert_eq!(hint_str(&hints, "desktop-entry"), "org.example.App");
    }

    #[test]
    fn parse_actions_chunks_pairs() {
        let actions = parse_actions(&[
            "default".to_string(),
            "Open".to_string(),
            "dismiss".to_string(),
            "Dismiss".to_string(),
            "orphan".to_string(),
        ]);
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[1].key, "dismiss");
        assert_eq!(actions[2].label, "");
    }
}
