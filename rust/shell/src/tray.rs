//! The system tray: the daemon runs the StatusNotifierWatcher (falling
//! back to host-only when another watcher already holds the name),
//! proxies each StatusNotifierItem, resolves its icon, walks its dbusmenu
//! tree, and streams the lot to QML on the "tray" state topic. Bus names,
//! paths, interfaces, and signals are the StatusNotifier and dbusmenu
//! specs. Port of `tray.go`, including the Redku divergence: an item that
//! asks for attention keeps its ordinary icon upstream, but here the
//! attention icon is preferred while Status is NeedsAttention.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use zbus::export::futures_core::Stream as StreamTrait;
use zbus::message::{Flags, Header, Message};
use zbus::names::UniqueName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{interface, Connection, MatchRule, MessageStream};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
pub const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
pub const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
pub const MENU_IFACE: &str = "com.canonical.dbusmenu";
pub const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const DBUS_NAME: &str = "org.freedesktop.DBus";
pub const MENU_DEBOUNCE: Duration = Duration::from_millis(100);
pub const ICON_TARGET: i32 = 24;

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TrayTooltip {
    #[serde(rename = "iconName", skip_serializing_if = "String::is_empty")]
    pub icon_name: String,
    #[serde(rename = "title", skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(rename = "description", skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrayMenuItem {
    pub id: i32,
    #[serde(rename = "label", skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(rename = "type", skip_serializing_if = "String::is_empty")]
    pub menu_type: String,
    pub enabled: bool,
    pub visible: bool,
    #[serde(rename = "toggleType", skip_serializing_if = "String::is_empty")]
    pub toggle_type: String,
    #[serde(rename = "toggleState", skip_serializing_if = "is_zero_i32")]
    pub toggle_state: i32,
    #[serde(rename = "iconName", skip_serializing_if = "String::is_empty")]
    pub icon_name: String,
    #[serde(rename = "children", skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TrayMenuItem>,
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

/// One tray entry's mutable QML view.
#[derive(Debug, Clone, Default)]
struct ItemInner {
    id: String,
    title: String,
    status: String,
    category: String,
    icon_name: String,
    icon_path: String,
    tooltip: TrayTooltip,
    item_is_menu: bool,
    menu: Option<TrayMenuItem>,
    menu_path: String,
}

#[derive(Debug)]
pub struct TrayItem {
    service: String,
    bus_name: String,
    owner: String,
    alias: String,
    path: String,
    inner: Mutex<ItemInner>,
    menu_gen: Mutex<u64>,
}

impl TrayItem {
    fn view(&self) -> serde_json::Value {
        let inner = self.inner.lock().expect("item lock");
        let mut map = serde_json::Map::new();
        map.insert(
            "service".to_string(),
            serde_json::Value::String(self.service.clone()),
        );
        map.insert(
            "id".to_string(),
            serde_json::Value::String(inner.id.clone()),
        );
        map.insert(
            "title".to_string(),
            serde_json::Value::String(inner.title.clone()),
        );
        map.insert(
            "status".to_string(),
            serde_json::Value::String(inner.status.clone()),
        );
        map.insert(
            "category".to_string(),
            serde_json::Value::String(inner.category.clone()),
        );
        if !inner.icon_name.is_empty() {
            map.insert(
                "iconName".to_string(),
                serde_json::Value::String(inner.icon_name.clone()),
            );
        }
        if !inner.icon_path.is_empty() {
            map.insert(
                "iconPath".to_string(),
                serde_json::Value::String(inner.icon_path.clone()),
            );
        }
        map.insert(
            "tooltip".to_string(),
            serde_json::to_value(&inner.tooltip)
                .unwrap_or(serde_json::Value::Object(Default::default())),
        );
        map.insert(
            "itemIsMenu".to_string(),
            serde_json::Value::Bool(inner.item_is_menu),
        );
        if let Some(menu) = &inner.menu {
            map.insert(
                "menu".to_string(),
                serde_json::to_value(menu).unwrap_or(serde_json::Value::Null),
            );
        }
        serde_json::Value::Object(map)
    }
}

pub type WindowResolver = Arc<dyn Fn(i64) -> Option<String> + Send + Sync>;

pub struct TrayShared {
    conn: OnceLock<Connection>,
    handle: OnceLock<tokio::runtime::Handle>,
    topic: Arc<StateTopic>,
    cache_dir: std::path::PathBuf,
    is_watcher: Mutex<bool>,
    host_reg: Mutex<bool>,
    // Lock order is always order -> items (publish takes both).
    items: Mutex<HashMap<String, Arc<TrayItem>>>,
    order: Mutex<Vec<String>>,
    /// pid -> unfocused window id; None uses the one-shot wm state read.
    window_resolver: Mutex<Option<WindowResolver>>,
}

impl TrayShared {
    pub fn new(topic: Arc<StateTopic>, cache_dir: std::path::PathBuf) -> TrayShared {
        TrayShared {
            conn: OnceLock::new(),
            handle: OnceLock::new(),
            topic,
            cache_dir,
            is_watcher: Mutex::new(false),
            host_reg: Mutex::new(false),
            items: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            window_resolver: Mutex::new(None),
        }
    }

    // Seam behind dbus_services::set_tray_window_resolver; no caller yet.
    #[allow(dead_code)]
    pub fn set_window_resolver(&self, resolver: WindowResolver) {
        *self.window_resolver.lock().expect("resolver lock") = Some(resolver);
    }

    fn connection(&self) -> Option<Connection> {
        self.conn.get().cloned()
    }

    fn install_connection(&self, conn: Connection) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = self.handle.set(handle);
        }
        let _ = self.conn.set(conn);
    }

    pub fn is_watcher(&self) -> bool {
        *self.is_watcher.lock().expect("watcher lock")
    }

    pub fn service_list(&self) -> Vec<String> {
        self.order.lock().expect("order lock").clone()
    }

    pub fn publish(&self) {
        let items: Vec<serde_json::Value> = {
            let order = self.order.lock().expect("order lock");
            let items = self.items.lock().expect("items lock");
            order
                .iter()
                .filter_map(|key| items.get(key))
                .map(|item| item.view())
                .collect()
        };
        let frame = serde_json::json!({ "items": items });
        self.topic.publish_json(&frame);
    }

    async fn emit(&self, member: &str, service: Option<&str>) {
        let Some(conn) = self.connection() else {
            return;
        };
        let result = match service {
            Some(service) => {
                conn.emit_signal(
                    None::<&str>,
                    WATCHER_PATH,
                    WATCHER_IFACE,
                    member,
                    &(service,),
                )
                .await
            }
            None => {
                conn.emit_signal(None::<&str>, WATCHER_PATH, WATCHER_IFACE, member, &())
                    .await
            }
        };
        if let Err(err) = result {
            eprintln!("redku-shell: tray signal {member}: {err}");
        }
    }

    async fn name_owner(&self, name: &str) -> String {
        if name.is_empty() || name.starts_with(':') {
            return name.to_string();
        }
        let Some(conn) = self.connection() else {
            return name.to_string();
        };
        match conn
            .call_method(
                Some(DBUS_NAME),
                "/org/freedesktop/DBus",
                Some(DBUS_NAME),
                "GetNameOwner",
                &(name,),
            )
            .await
        {
            Ok(reply) => reply
                .body()
                .deserialize::<String>()
                .unwrap_or_else(|_| name.to_string()),
            Err(_) => name.to_string(),
        }
    }

    /// Records an item and starts tracking it.
    pub async fn add_item(self: &Arc<Self>, service: &str, sender: &str) {
        let (mut bus_name, path) = parse_tray_service(service, sender);
        if bus_name.is_empty() || !valid_object_path(&path) {
            return;
        }
        let owner = self.name_owner(&bus_name).await;
        let registered_name = bus_name.clone();
        if !sender.is_empty() {
            if owner != sender {
                return;
            }
            bus_name = sender.to_string();
        }
        let key = format!("{bus_name}{path}");
        let item = {
            let mut order = self.order.lock().expect("order lock");
            let mut items = self.items.lock().expect("items lock");
            if items.contains_key(&key) {
                return;
            }
            let item = Arc::new(TrayItem {
                service: key.clone(),
                bus_name: bus_name.clone(),
                owner: owner.clone(),
                alias: registered_name,
                path: path.clone(),
                inner: Mutex::new(ItemInner::default()),
                menu_gen: Mutex::new(0),
            });
            items.insert(key.clone(), Arc::clone(&item));
            order.push(key.clone());
            item
        };
        if self.is_watcher() {
            let shared = Arc::clone(self);
            tokio::spawn(async move {
                shared
                    .emit("StatusNotifierItemRegistered", Some(&key))
                    .await;
            });
        }
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            shared.refresh_item(&item).await;
            shared.refresh_menu(&item).await;
        });
    }

    pub fn remove_by_service(self: &Arc<Self>, service: &str) {
        let (bus_name, path) = parse_tray_service(service, "");
        self.remove_key(&format!("{bus_name}{path}"));
    }

    fn remove_key(self: &Arc<Self>, key: &str) {
        let removed = {
            let mut order = self.order.lock().expect("order lock");
            let mut items = self.items.lock().expect("items lock");
            order.retain(|entry| entry != key);
            items.remove(key).is_some()
        };
        if removed {
            if self.is_watcher() {
                if let Some(handle) = self.handle.get() {
                    let shared = Arc::clone(self);
                    let key = key.to_string();
                    handle.spawn(async move {
                        shared
                            .emit("StatusNotifierItemUnregistered", Some(&key))
                            .await;
                    });
                }
            }
            self.publish();
        }
    }

    /// Drops every item on a bus name that vanished.
    pub fn owner_lost(self: &Arc<Self>, name: &str) {
        let gone: Vec<String> = {
            let items = self.items.lock().expect("items lock");
            items
                .iter()
                .filter(|(_, item)| {
                    item.bus_name == name || item.owner == name || item.alias == name
                })
                .map(|(key, _)| key.clone())
                .collect()
        };
        for key in gone {
            self.remove_key(&key);
        }
    }

    fn item_by_sender(&self, sender: &str) -> Option<Arc<TrayItem>> {
        let items = self.items.lock().expect("items lock");
        items
            .values()
            .find(|item| item.owner == sender || item.bus_name == sender)
            .cloned()
    }

    fn item_by_service(&self, service: &str) -> Option<Arc<TrayItem>> {
        self.items.lock().expect("items lock").get(service).cloned()
    }

    /// Re-reads an item's properties and republishes. The D-Bus read and
    /// icon persistence happen off-lock; only the field swap is guarded.
    pub async fn refresh_item(&self, it: &TrayItem) {
        let Some(conn) = self.connection() else {
            return;
        };
        let reply = conn
            .call_method(
                Some(it.bus_name.as_str()),
                it.path.as_str(),
                Some(PROPS_IFACE),
                "GetAll",
                &(ITEM_IFACE,),
            )
            .await;
        let Ok(reply) = reply else {
            return;
        };
        let props: HashMap<String, OwnedValue> = match reply.body().deserialize() {
            Ok(props) => props,
            Err(_) => return,
        };
        let icon = resolve_tray_icon(
            &TrayIconInput {
                status: prop_string(&props, "Status"),
                icon_name: prop_string(&props, "IconName"),
                icon_theme_path: prop_string(&props, "IconThemePath"),
                icon_pixmaps: props
                    .get("IconPixmap")
                    .map(|value| parse_pixmaps(value))
                    .unwrap_or_default(),
                attention_name: prop_string(&props, "AttentionIconName"),
                attention_pixmaps: props
                    .get("AttentionIconPixmap")
                    .map(|value| parse_pixmaps(value))
                    .unwrap_or_default(),
            },
            &|path| Path::new(path).exists(),
        );
        let mut icon_path = icon.path.clone();
        if let Some(rgba) = &icon.rgba {
            if let Some(png) = rgba_to_png(rgba, icon.w, icon.h) {
                let path = self
                    .cache_dir
                    .join(format!("icon-{}.png", sanitize_key(&it.service)));
                if std::fs::write(&path, png).is_ok() {
                    icon_path = path.to_string_lossy().into_owned();
                }
            }
        }
        let menu_path = props
            .get("Menu")
            .and_then(|value| match unwrap_value(value) {
                Value::ObjectPath(path) => Some(path.as_str().to_string()),
                _ => None,
            })
            .unwrap_or_default();
        {
            let mut inner = it.inner.lock().expect("item lock");
            inner.id = prop_string(&props, "Id");
            inner.title = prop_string(&props, "Title");
            inner.status = prop_string(&props, "Status");
            inner.category = prop_string(&props, "Category");
            inner.item_is_menu = prop_bool(&props, "ItemIsMenu");
            inner.tooltip = props
                .get("ToolTip")
                .map(|value| parse_tooltip(value))
                .unwrap_or_default();
            inner.icon_name = icon.name.clone();
            inner.icon_path = icon_path;
            if !menu_path.is_empty() {
                inner.menu_path = menu_path;
            }
        }
        self.publish();
    }

    /// Fetches the whole dbusmenu layout and republishes.
    pub async fn refresh_menu(&self, it: &TrayItem) {
        let (bus, menu_path) = {
            let inner = it.inner.lock().expect("item lock");
            (it.bus_name.clone(), inner.menu_path.clone())
        };
        if menu_path.is_empty() {
            return;
        }
        let Some(conn) = self.connection() else {
            return;
        };
        let reply = conn
            .call_method(
                Some(bus.as_str()),
                menu_path.as_str(),
                Some(MENU_IFACE),
                "GetLayout",
                &(0i32, -1i32, Vec::<String>::new()),
            )
            .await;
        let Ok(reply) = reply else {
            return;
        };
        let (_revision, layout): (u32, OwnedValue) = match reply.body().deserialize() {
            Ok(pair) => pair,
            Err(_) => return,
        };
        let menu = parse_menu_node(&layout);
        it.inner.lock().expect("item lock").menu = menu;
        self.publish();
    }

    /// Coalesces menu refreshes behind the debounce window.
    pub fn schedule_menu(self: &Arc<Self>, it: Arc<TrayItem>) {
        let generation = {
            let mut gen = it.menu_gen.lock().expect("menu gen lock");
            *gen += 1;
            *gen
        };
        let Some(handle) = self.handle.get().cloned() else {
            return;
        };
        let service = it.service.clone();
        let shared = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(MENU_DEBOUNCE);
            if *it.menu_gen.lock().expect("menu gen lock") != generation {
                return;
            }
            if shared.item_by_service(&service).is_none() {
                return;
            }
            handle.block_on(shared.refresh_menu(&it));
        });
    }

    /// Joins an already-running watcher as a host and pulls its items.
    pub async fn adopt_existing(self: &Arc<Self>) {
        let Some(conn) = self.connection() else {
            return;
        };
        if let Ok(reply) = conn
            .call_method(
                Some(DBUS_NAME),
                "/org/freedesktop/DBus",
                Some(DBUS_NAME),
                "ListNames",
                &(),
            )
            .await
        {
            if let Ok(names) = reply.body().deserialize::<Vec<String>>() {
                if let Some(first) = names.first() {
                    let _ = conn
                        .call_method(
                            Some(WATCHER_NAME),
                            WATCHER_PATH,
                            Some(WATCHER_IFACE),
                            "RegisterStatusNotifierHost",
                            &(first.as_str(),),
                        )
                        .await;
                }
            }
        }
        let services: Vec<String> = match conn
            .call_method(
                Some(WATCHER_NAME),
                WATCHER_PATH,
                Some(PROPS_IFACE),
                "Get",
                &(WATCHER_IFACE, "RegisteredStatusNotifierItems"),
            )
            .await
        {
            Ok(reply) => match reply.body().deserialize::<(OwnedValue,)>() {
                Ok((value,)) => Vec::<String>::try_from(value).unwrap_or_default(),
                Err(_) => Vec::new(),
            },
            Err(_) => Vec::new(),
        };
        for service in services {
            let shared = Arc::clone(self);
            tokio::spawn(async move {
                shared.add_item(&service, "").await;
            });
        }
    }

    // --- control (blocking, for the sync call handlers) ---

    fn run_blocking<F, Fut, T>(&self, make: F) -> Result<T, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
        T: Send + 'static,
    {
        let handle = self
            .handle
            .get()
            .cloned()
            .ok_or_else(|| "tray: no runtime".to_string())?;
        // block_on must not run on a runtime thread; give it its own thread
        // (the socket handler that invoked us only waits, as Go's did).
        std::thread::spawn(move || handle.block_on(make()))
            .join()
            .map_err(|_| "tray call panicked".to_string())?
    }

    fn item_call_points(&self, service: &str, member: &str, x: i32, y: i32) -> Result<(), String> {
        let Some(item) = self.item_by_service(service) else {
            return Err(format!("no tray item {service}"));
        };
        let conn = self
            .connection()
            .ok_or_else(|| "tray: no bus connection".to_string())?;
        let bus = item.bus_name.clone();
        let path = item.path.clone();
        let member = member.to_string();
        self.run_blocking(move || async move {
            conn.call_method(
                Some(bus.as_str()),
                path.as_str(),
                Some(ITEM_IFACE),
                member.as_str(),
                &(x, y),
            )
            .await
            .map(|_| ())
            .map_err(|err| err.to_string())
        })
    }

    fn item_call_scroll(&self, service: &str, delta: i32, orientation: &str) -> Result<(), String> {
        let Some(item) = self.item_by_service(service) else {
            return Err(format!("no tray item {service}"));
        };
        let conn = self
            .connection()
            .ok_or_else(|| "tray: no bus connection".to_string())?;
        let bus = item.bus_name.clone();
        let path = item.path.clone();
        let orientation = orientation.to_string();
        self.run_blocking(move || async move {
            conn.call_method(
                Some(bus.as_str()),
                path.as_str(),
                Some(ITEM_IFACE),
                "Scroll",
                &(delta, orientation.as_str()),
            )
            .await
            .map(|_| ())
            .map_err(|err| err.to_string())
        })
    }

    /// The process owning a tray item's bus name, 0 when unknown.
    pub fn item_pid(&self, service: &str) -> i64 {
        let Some(item) = self.item_by_service(service) else {
            return 0;
        };
        let conn = match self.connection() {
            Some(conn) => conn,
            None => return 0,
        };
        let name = if item.owner.is_empty() {
            item.bus_name.clone()
        } else {
            item.owner.clone()
        };
        self.run_blocking(move || async move {
            let reply = conn
                .call_method(
                    Some(DBUS_NAME),
                    "/org/freedesktop/DBus",
                    Some(DBUS_NAME),
                    "GetConnectionUnixProcessID",
                    &(name.as_str(),),
                )
                .await
                .map_err(|err| err.to_string())?;
            reply
                .body()
                .deserialize::<u32>()
                .map(|pid| pid as i64)
                .map_err(|err| err.to_string())
        })
        .unwrap_or(0)
    }

    /// The unfocused window a tray click should bring forward. An app
    /// cannot raise its own window without an activation token, so a
    /// window on another workspace stayed hidden; a focused window keeps
    /// the app's own toggle.
    pub fn tray_window(&self, pid: i64) -> String {
        if pid <= 0 {
            return String::new();
        }
        if let Some(resolver) = &*self.window_resolver.lock().expect("resolver lock") {
            return resolver(pid).unwrap_or_default();
        }
        match redku_wm::Client::open().state() {
            Ok(snapshot) => tray_window(&snapshot.windows, pid),
            Err(_) => String::new(),
        }
    }

    pub fn menu_event(&self, service: &str, id: i32) -> Result<(), String> {
        let Some(item) = self.item_by_service(service) else {
            return Err(format!("no menu for {service}"));
        };
        let (bus, menu_path) = {
            let inner = item.inner.lock().expect("item lock");
            (item.bus_name.clone(), inner.menu_path.clone())
        };
        if menu_path.is_empty() {
            return Err(format!("no menu for {service}"));
        }
        let conn = self
            .connection()
            .ok_or_else(|| "tray: no bus connection".to_string())?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|dur| dur.as_secs() as u32)
            .unwrap_or(0);
        self.run_blocking(move || async move {
            let message = Message::method_call(menu_path.as_str(), "Event")
                .map_err(|err| err.to_string())?
                .interface(MENU_IFACE)
                .map_err(|err| err.to_string())?
                .destination(bus.as_str())
                .map_err(|err| err.to_string())?
                .with_flags(Flags::NoReplyExpected)
                .map_err(|err| err.to_string())?
                .build(&(id, "clicked", Value::I32(0), timestamp))
                .map_err(|err| err.to_string())?;
            conn.send(&message).await.map_err(|err| err.to_string())
        })
    }

    /// Asks the item's dbusmenu to populate itself, then re-reads the
    /// layout. The AboutToShow error is ignored, as in Go.
    pub fn about_to_show(&self, service: &str) -> Result<(), String> {
        let Some(item) = self.item_by_service(service) else {
            return Err(format!("no menu for {service}"));
        };
        let (bus, menu_path) = {
            let inner = item.inner.lock().expect("item lock");
            (item.bus_name.clone(), inner.menu_path.clone())
        };
        if menu_path.is_empty() {
            return Err(format!("no menu for {service}"));
        }
        let conn = self
            .connection()
            .ok_or_else(|| "tray: no bus connection".to_string())?;
        let bus2 = bus.clone();
        let path2 = menu_path.clone();
        let item2 = Arc::clone(&item);
        self.run_blocking(move || async move {
            let _ = conn
                .call_method(
                    Some(bus2.as_str()),
                    path2.as_str(),
                    Some(MENU_IFACE),
                    "AboutToShow",
                    &(0i32,),
                )
                .await;
            let reply = conn
                .call_method(
                    Some(bus.as_str()),
                    menu_path.as_str(),
                    Some(MENU_IFACE),
                    "GetLayout",
                    &(0i32, -1i32, Vec::<String>::new()),
                )
                .await;
            match reply {
                Ok(reply) => {
                    let (_rev, layout): (u32, OwnedValue) =
                        reply.body().deserialize().map_err(|err| err.to_string())?;
                    let menu = parse_menu_node(&layout);
                    item2.inner.lock().expect("item lock").menu = menu;
                    Ok(())
                }
                Err(err) => Err(err.to_string()),
            }
        })?;
        self.publish();
        Ok(())
    }
}

/// The unfocused window a tray click should bring forward: the
/// lowest-focus-order window of `pid`, or "" when one of its windows is
/// focused (the app's own toggle then applies) or none matches.
pub fn tray_window(windows: &[redku_wm_protocol::Window], pid: i64) -> String {
    if pid <= 0 {
        return String::new();
    }
    let mut best: Option<&redku_wm_protocol::Window> = None;
    for window in windows {
        if window.pid != pid {
            continue;
        }
        if window.focus_order == 0 {
            return String::new();
        }
        if best.is_none_or(|current| window.focus_order < current.focus_order) {
            best = Some(window);
        }
    }
    best.map(|window| window.id.clone()).unwrap_or_default()
}

/// Asks the wm client to focus `id` (the `window.focus` action).
pub fn act_window_focus(id: &str) -> Result<(), String> {
    redku_wm::Client::open()
        .act(redku_wm_protocol::ACTION_WINDOW_FOCUS, &[id])
        .map_err(|err| err.to_string())
}

pub fn tray_cache_dir() -> std::path::PathBuf {
    let base = match std::env::var("XDG_CACHE_HOME") {
        Ok(value) if !value.is_empty() => std::path::PathBuf::from(value),
        _ => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache"),
    };
    base.join("redku").join("tray")
}

// --- exported D-Bus surface (watcher + properties) ---

pub struct TrayService {
    shared: Arc<TrayShared>,
}

impl TrayService {
    pub fn new(shared: Arc<TrayShared>) -> TrayService {
        TrayService { shared }
    }
}

#[interface(name = "org.kde.StatusNotifierWatcher")]
impl TrayService {
    // Records an item and starts tracking it. The heavy work runs off
    // the method handler so a blocking property read cannot stall the
    // bus connection.
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<(), zbus::fdo::Error> {
        let sender = header
            .sender()
            .map(|name: &UniqueName<'_>| name.as_str().to_string())
            .unwrap_or_default();
        let (bus_name, path) = parse_tray_service(&service, &sender);
        if bus_name.is_empty() || !valid_object_path(&path) {
            return Err(zbus::fdo::Error::InvalidArgs(String::new()));
        }
        if bus_name != sender {
            let owner = self.shared.name_owner(&bus_name).await;
            if owner != sender {
                return Err(zbus::fdo::Error::AccessDenied(String::new()));
            }
        }
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            shared.add_item(&service, &sender).await;
        });
        Ok(())
    }

    async fn register_status_notifier_host(
        &self,
        _service: String,
    ) -> Result<(), zbus::fdo::Error> {
        *self.shared.host_reg.lock().expect("host lock") = true;
        self.shared.emit("StatusNotifierHostRegistered", None).await;
        Ok(())
    }

    #[zbus(property, name = "RegisteredStatusNotifierItems")]
    async fn registered_status_notifier_items(&self) -> Vec<String> {
        self.shared.service_list()
    }

    #[zbus(property, name = "IsStatusNotifierHostRegistered")]
    async fn is_status_notifier_host_registered(&self) -> bool {
        *self.shared.host_reg.lock().expect("host lock")
    }

    #[zbus(property, name = "ProtocolVersion")]
    async fn protocol_version(&self) -> i32 {
        0
    }

    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// Brings the tray watcher/host up, registers the topic and control
/// calls, watches signals, and publishes an empty snapshot. A missing
/// session bus disables the tray without failing the daemon.
pub async fn start_tray(daemon: &Daemon) -> Option<Arc<TrayShared>> {
    let cache_dir = tray_cache_dir();
    let _ = std::fs::create_dir_all(&cache_dir);
    // Go registers the topic after the bus connects; a missing session
    // bus leaves no topic behind. The shared state carries a standalone
    // topic until the registry installs it below.
    let shared = Arc::new(TrayShared::new(Arc::new(StateTopic::new()), cache_dir));
    let service = TrayService::new(Arc::clone(&shared));
    let builder = match zbus::connection::Builder::session() {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: system tray disabled: {err}");
            return None;
        }
    };
    let builder = match builder.serve_at(WATCHER_PATH, service) {
        Ok(builder) => builder,
        Err(err) => {
            eprintln!("redku-shell: system tray disabled: {err}");
            return None;
        }
    };
    let conn = match builder.build().await {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("redku-shell: system tray disabled: {err}");
            return None;
        }
    };
    daemon.topics.install("tray", Arc::clone(&shared.topic));
    shared.install_connection(conn.clone());

    let is_watcher = matches!(
        conn.request_name_with_flags(WATCHER_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into(),)
            .await,
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner)
    );
    *shared.is_watcher.lock().expect("watcher lock") = is_watcher;

    let watch_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        watch_signals(watch_shared, conn, is_watcher).await;
    });

    if is_watcher {
        *shared.host_reg.lock().expect("host lock") = true;
        shared.emit("StatusNotifierHostRegistered", None).await;
    } else {
        let adopt = Arc::clone(&shared);
        tokio::spawn(async move {
            adopt.adopt_existing().await;
        });
    }

    register_tray_calls(daemon, &shared);
    shared.publish();
    Some(shared)
}

fn register_tray_calls(daemon: &Daemon, shared: &Arc<TrayShared>) {
    let s = Arc::clone(shared);
    daemon.register_call("tray.activate", move |raw| {
        let args = tray_point(&raw);
        let pid = s.item_pid(&args.service);
        let window = s.tray_window(pid);
        if !window.is_empty() {
            return act_window_focus(&window).map(|_| serde_json::Value::Null);
        }
        s.item_call_points(&args.service, "Activate", args.x, args.y)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("tray.secondaryActivate", move |raw| {
        let args = tray_point(&raw);
        s.item_call_points(&args.service, "SecondaryActivate", args.x, args.y)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("tray.contextMenu", move |raw| {
        let args = tray_point(&raw);
        s.item_call_points(&args.service, "ContextMenu", args.x, args.y)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("tray.scroll", move |raw| {
        let service = raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let delta = raw
            .get("delta")
            .and_then(|value| value.as_i64())
            .unwrap_or(0) as i32;
        let orientation = raw
            .get("orientation")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("vertical")
            .to_string();
        s.item_call_scroll(&service, delta, &orientation)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("tray.menuEvent", move |raw| {
        let service = raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        let item = raw
            .get("item")
            .and_then(|value| value.as_i64())
            .unwrap_or(0) as i32;
        s.menu_event(&service, item)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_call("tray.aboutToShow", move |raw| {
        let service = raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        s.about_to_show(&service).map(|_| serde_json::Value::Null)
    });
}

struct TrayPointArgs {
    service: String,
    x: i32,
    y: i32,
}

fn tray_point(raw: &serde_json::Value) -> TrayPointArgs {
    TrayPointArgs {
        service: raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string(),
        x: raw.get("x").and_then(|value| value.as_i64()).unwrap_or(0) as i32,
        y: raw.get("y").and_then(|value| value.as_i64()).unwrap_or(0) as i32,
    }
}

// --- signals ---

async fn next_message(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(move |cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn watch_signals(shared: Arc<TrayShared>, conn: Connection, is_watcher: bool) {
    fn rule(
        interface: &'static str,
        member: Option<&'static str>,
        sender: Option<&'static str>,
    ) -> Option<MatchRule<'static>> {
        let mut builder = MatchRule::builder().msg_type(zbus::message::Type::Signal);
        if let Some(sender) = sender {
            builder = builder.sender(sender).ok()?;
        }
        builder = builder.interface(interface).ok()?;
        if let Some(member) = member {
            builder = builder.member(member).ok()?;
        }
        Some(builder.build())
    }
    let mut streams: Vec<MessageStream> = Vec::new();
    let mut rules: Vec<MatchRule<'static>> = Vec::new();
    if let Some(rule) = rule(ITEM_IFACE, None, None) {
        rules.push(rule);
    }
    if let Some(rule) = rule(MENU_IFACE, None, None) {
        rules.push(rule);
    }
    if let Some(rule) = rule(DBUS_NAME, Some("NameOwnerChanged"), Some(DBUS_NAME)) {
        rules.push(rule);
    }
    if !is_watcher {
        if let Some(rule) = rule(WATCHER_IFACE, None, None) {
            rules.push(rule);
        }
    }
    for rule in rules {
        if let Ok(stream) = MessageStream::for_match_rule(rule, &conn, Some(128)).await {
            streams.push(stream);
        }
    }
    if streams.is_empty() {
        return;
    }
    // Signals are low-rate; poll each stream with a short timeout in
    // rotation (tokio::select! would need a fixed arity over streams).
    loop {
        let mut handled = false;
        for stream in &mut streams {
            if let Ok(Some(Ok(message))) =
                tokio::time::timeout(Duration::from_millis(5), next_message(stream)).await
            {
                dispatch_signal(&shared, &message).await;
                handled = true;
            }
        }
        if !handled {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

async fn dispatch_signal(shared: &Arc<TrayShared>, message: &Message) {
    let header = message.header();
    let member = header
        .member()
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    let iface = header
        .interface()
        .map(|i| i.as_str().to_string())
        .unwrap_or_default();
    let sender = header
        .sender()
        .map(|name: &UniqueName<'_>| name.as_str().to_string())
        .unwrap_or_default();
    let full = format!("{iface}.{member}");
    if full == "org.freedesktop.DBus.NameOwnerChanged" && sender == DBUS_NAME {
        if let Ok((name, old_owner, new_owner)) =
            message.body().deserialize::<(String, String, String)>()
        {
            if !name.is_empty() && !old_owner.is_empty() && old_owner != new_owner {
                let shared = Arc::clone(shared);
                tokio::spawn(async move {
                    shared.owner_lost(&name);
                });
            }
        }
        return;
    }
    if !shared.is_watcher() && full.starts_with(&format!("{WATCHER_IFACE}.StatusNotifierItem")) {
        let owner = shared.name_owner(WATCHER_NAME).await;
        if sender == owner {
            if let Ok((service,)) = message.body().deserialize::<(String,)>() {
                if full.ends_with("Unregistered") {
                    shared.remove_by_service(&service);
                } else if full.ends_with("Registered") {
                    let shared = Arc::clone(shared);
                    tokio::spawn(async move {
                        shared.add_item(&service, "").await;
                    });
                }
            }
        }
        return;
    }
    if let Some(rest) = full.strip_prefix(&format!("{ITEM_IFACE}.")) {
        if let Some(item) = shared.item_by_sender(&sender) {
            if rest == "NewMenu" {
                shared.schedule_menu(item);
            } else {
                let shared = Arc::clone(shared);
                tokio::spawn(async move {
                    shared.refresh_item(&item).await;
                });
            }
        }
        return;
    }
    if full.starts_with(&format!("{MENU_IFACE}.")) {
        if let Some(item) = shared.item_by_sender(&sender) {
            shared.schedule_menu(item);
        }
    }
}

// --- pure helpers (port of the unit-tested Go helpers) ---

#[derive(Debug, Clone)]
pub struct TrayPixmap {
    pub w: i32,
    pub h: i32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct TrayIconInput {
    pub status: String,
    pub icon_name: String,
    pub icon_theme_path: String,
    pub icon_pixmaps: Vec<TrayPixmap>,
    pub attention_name: String,
    pub attention_pixmaps: Vec<TrayPixmap>,
}

#[derive(Debug, Default, PartialEq)]
pub struct TrayIcon {
    pub name: String,
    pub path: String,
    pub rgba: Option<Vec<u8>>,
    pub w: i32,
    pub h: i32,
}

/// The icon precedence chain. An icon name resolves against the item's
/// own icon_theme_path first (an item-supplied search dir), then the
/// ambient theme; failing a name, the pixmap nearest the target size is
/// converted ARGB to RGBA; failing that, a generic executable icon. When
/// the item needs attention its attention icon is preferred (the Redku
/// divergence).
pub fn resolve_tray_icon(input: &TrayIconInput, exists: &dyn Fn(&str) -> bool) -> TrayIcon {
    let mut name = input.icon_name.clone();
    let mut pixmaps: &[TrayPixmap] = &input.icon_pixmaps;
    if input.status == "NeedsAttention" {
        if !input.attention_name.is_empty() {
            name = input.attention_name.clone();
        }
        if !input.attention_pixmaps.is_empty() {
            pixmaps = &input.attention_pixmaps;
        }
    }
    if !name.is_empty() {
        if !input.icon_theme_path.is_empty() {
            for ext in ["png", "svg", "xpm"] {
                let path = format!(
                    "{}/{name}.{ext}",
                    input.icon_theme_path.trim_end_matches('/')
                );
                if exists(&path) {
                    return TrayIcon {
                        path,
                        ..Default::default()
                    };
                }
            }
        }
        return TrayIcon {
            name,
            ..Default::default()
        };
    }
    if let Some(best) = select_best_pixmap(pixmaps, ICON_TARGET) {
        return TrayIcon {
            rgba: Some(argb_to_rgba(&best.data)),
            w: best.w,
            h: best.h,
            ..Default::default()
        };
    }
    TrayIcon {
        name: "application-x-executable-symbolic".to_string(),
        ..Default::default()
    }
}

/// Picks the pixmap whose dimensions are closest to target, skipping any
/// whose byte length cannot hold its claimed size.
pub fn select_best_pixmap(pixmaps: &[TrayPixmap], target: i32) -> Option<&TrayPixmap> {
    let mut best: Option<&TrayPixmap> = None;
    let mut best_score = 0i32;
    for pixmap in pixmaps {
        if pixmap.w <= 0
            || pixmap.h <= 0
            || (pixmap.data.len() as i64) < pixmap.w as i64 * pixmap.h as i64 * 4
        {
            continue;
        }
        let score = (pixmap.w - target).abs() + (pixmap.h - target).abs();
        if best.is_none() || score < best_score {
            best = Some(pixmap);
            best_score = score;
        }
    }
    best
}

/// Rewrites ARGB32 (network order: A,R,G,B) as RGBA (R,G,B,A).
pub fn argb_to_rgba(argb: &[u8]) -> Vec<u8> {
    let mut rgba = vec![0u8; argb.len()];
    let mut i = 0;
    while i + 3 < argb.len() {
        rgba[i] = argb[i + 1];
        rgba[i + 1] = argb[i + 2];
        rgba[i + 2] = argb[i + 3];
        rgba[i + 3] = argb[i];
        i += 4;
    }
    rgba
}

/// Splits a registration string into a bus name and object path. A bare
/// bus name uses the default item path; a value starting with "/" is a
/// path and the bus name is the caller; "name/path" splits at the first
/// slash.
pub fn parse_tray_service(service: &str, sender: &str) -> (String, String) {
    if service.is_empty() {
        return (sender.to_string(), "/StatusNotifierItem".to_string());
    }
    if service.starts_with('/') {
        return (sender.to_string(), service.to_string());
    }
    if let Some(index) = service.find('/') {
        return (service[..index].to_string(), service[index..].to_string());
    }
    (service.to_string(), "/StatusNotifierItem".to_string())
}

/// D-Bus object-path validity (godbus `ObjectPath.IsValid`): leading
/// slash, non-empty [A-Za-z0-9_] elements, no trailing slash; "/" itself
/// is valid.
pub fn valid_object_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    if !path.starts_with('/') || path.is_empty() {
        return false;
    }
    path[1..].split('/').all(|element| {
        !element.is_empty()
            && element
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

pub fn sanitize_key(key: &str) -> String {
    key.chars()
        .map(|ch| {
            if matches!(ch, '/' | ':' | '.') {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

// --- PNG encoding (no image crate in the dep set) ---

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            let mask = crc.wrapping_neg() & 1;
            crc = (crc >> 1) ^ (0xedb8_8320 & mask.wrapping_neg());
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + *byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// Encodes RGBA pixels as a PNG. Go used image/png (deflate); here the
/// IDAT is a zlib stream of stored (uncompressed) DEFLATE blocks, which
/// every PNG reader accepts. Icons are at most a few hundred pixels, so
/// the size cost is trivial against the dependency it avoids.
pub fn rgba_to_png(rgba: &[u8], w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let mut raw = Vec::with_capacity((w * 4 + 1) * h);
    for row in rgba[..w * h * 4].chunks_exact(w * 4) {
        raw.push(0u8); // filter: none
        raw.extend_from_slice(row);
    }
    // zlib: 0x78 0x01 header, stored DEFLATE blocks, Adler-32 trailer.
    let mut idat = vec![0x78u8, 0x01];
    let mut offset = 0;
    loop {
        let take = (raw.len() - offset).min(0xffff);
        let last = offset + take >= raw.len();
        idat.push(if last { 1 } else { 0 });
        idat.extend_from_slice(&(take as u16).to_le_bytes());
        idat.extend_from_slice(&(!(take as u16)).to_le_bytes());
        idat.extend_from_slice(&raw[offset..offset + take]);
        offset += take;
        if last {
            break;
        }
    }
    idat.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = vec![0x89u8, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &idat);
    png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

// --- D-Bus value parsing ---

fn unwrap_value<'v>(mut value: &'v Value<'static>) -> &'v Value<'static> {
    while let Value::Value(inner) = value {
        value = inner;
    }
    value
}

fn value_string(value: &Value<'static>) -> String {
    match unwrap_value(value) {
        Value::Str(text) => text.as_str().to_string(),
        _ => String::new(),
    }
}

fn value_bool(value: &Value<'static>) -> bool {
    matches!(unwrap_value(value), Value::Bool(true))
}

fn value_bool_default(value: Option<&Value<'static>>, default: bool) -> bool {
    match value {
        Some(value) => match unwrap_value(value) {
            Value::Bool(flag) => *flag,
            _ => default,
        },
        None => default,
    }
}

fn value_int(value: &Value<'static>) -> i32 {
    match unwrap_value(value) {
        Value::I32(number) => *number,
        Value::U32(number) => *number as i32,
        Value::I64(number) => *number as i32,
        Value::U64(number) => *number as i32,
        Value::I16(number) => *number as i32,
        Value::U16(number) => *number as i32,
        _ => 0,
    }
}

fn array_elements(value: &Value<'static>) -> Vec<Value<'static>> {
    value
        .clone()
        .downcast::<Vec<Value<'static>>>()
        .unwrap_or_default()
}

fn value_bytes(value: &Value<'static>) -> Vec<u8> {
    array_elements(value)
        .iter()
        .filter_map(|elem| match unwrap_value(elem) {
            Value::U8(byte) => Some(*byte),
            _ => None,
        })
        .collect()
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    props
        .get(key)
        .map(|value| value_string(value))
        .unwrap_or_default()
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    props
        .get(key)
        .map(|value| value_bool(value))
        .unwrap_or(false)
}

pub fn parse_pixmaps(value: &Value<'static>) -> Vec<TrayPixmap> {
    let mut out = Vec::new();
    for elem in array_elements(value) {
        if let Value::Structure(fields) = unwrap_value(&elem) {
            let fields = fields.fields();
            if fields.len() != 3 {
                continue;
            }
            out.push(TrayPixmap {
                w: value_int(&fields[0]),
                h: value_int(&fields[1]),
                data: value_bytes(&fields[2]),
            });
        }
    }
    out
}

pub fn parse_tooltip(value: &Value<'static>) -> TrayTooltip {
    if let Value::Structure(fields) = unwrap_value(value) {
        let fields = fields.fields();
        if fields.len() == 4 {
            return TrayTooltip {
                icon_name: value_string(&fields[0]),
                title: value_string(&fields[2]),
                description: value_string(&fields[3]),
            };
        }
    }
    TrayTooltip::default()
}

fn dict_get<'v>(value: &'v Value<'static>, key: &str) -> Option<&'v Value<'static>> {
    match unwrap_value(value) {
        Value::Dict(dict) => dict.iter().find_map(|(k, v)| {
            if matches!(unwrap_value(k), Value::Str(text) if text.as_str() == key) {
                Some(v)
            } else {
                None
            }
        }),
        _ => None,
    }
}

pub fn parse_menu_node(value: &Value<'static>) -> Option<TrayMenuItem> {
    let Value::Structure(fields) = unwrap_value(value) else {
        return None;
    };
    let fields = fields.fields();
    if fields.len() != 3 {
        return None;
    }
    let props_value = &fields[1];
    let get_string = |key: &str| -> String {
        dict_get(props_value, key)
            .map(value_string)
            .unwrap_or_default()
    };
    let get_bool = |key: &str, default: bool| -> bool {
        value_bool_default(dict_get(props_value, key), default)
    };
    let mut node = TrayMenuItem {
        id: value_int(&fields[0]),
        label: get_string("label"),
        menu_type: get_string("type"),
        toggle_type: get_string("toggle-type"),
        icon_name: get_string("icon-name"),
        enabled: get_bool("enabled", true),
        visible: get_bool("visible", true),
        toggle_state: dict_get(props_value, "toggle-state")
            .map(value_int)
            .unwrap_or(0),
        children: Vec::new(),
    };
    for child_value in array_elements(&fields[2]) {
        if let Some(child) = parse_menu_node(&child_value) {
            node.children.push(child);
        }
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(w: i32, h: i32) -> TrayPixmap {
        TrayPixmap {
            w,
            h,
            data: vec![0u8; (w * h * 4) as usize],
        }
    }

    // argbToRGBA rewrites each pixel from ARGB (network order) to RGBA.
    #[test]
    fn argb_to_rgba_cases() {
        assert_eq!(
            argb_to_rgba(&[1, 2, 3, 4, 5, 6, 7, 8]),
            vec![2, 3, 4, 1, 6, 7, 8, 5]
        );
        assert!(argb_to_rgba(&[]).is_empty());
    }

    // selectBestPixmap picks the size closest to the target and rejects a
    // pixmap whose byte length cannot hold its claimed dimensions.
    #[test]
    fn select_best_pixmap_cases() {
        let pixmaps = vec![px(16, 16), px(32, 32), px(22, 22), px(48, 48)];
        let best = select_best_pixmap(&pixmaps, 24).expect("best");
        assert_eq!((best.w, best.h), (22, 22));
        let invalid = vec![
            TrayPixmap {
                w: 24,
                h: 24,
                data: vec![1, 2, 3],
            },
            TrayPixmap {
                w: 0,
                h: 0,
                data: Vec::new(),
            },
        ];
        assert!(select_best_pixmap(&invalid, 24).is_none());
        assert!(select_best_pixmap(&[], 24).is_none());
    }

    // resolveTrayIcon is the full precedence chain: per-item themed path,
    // then theme name, then nearest pixmap converted to RGBA, then the
    // generic fallback, with the attention-icon override on top.
    #[test]
    fn resolve_tray_icon_cases() {
        let none = |_: &str| false;

        let got = resolve_tray_icon(
            &TrayIconInput {
                icon_name: "app".to_string(),
                icon_theme_path: "/icons".to_string(),
                ..Default::default()
            },
            &|path| path == "/icons/app.png",
        );
        assert_eq!(got.path, "/icons/app.png");
        assert!(got.name.is_empty());

        let got = resolve_tray_icon(
            &TrayIconInput {
                icon_name: "app".to_string(),
                icon_theme_path: "/icons".to_string(),
                ..Default::default()
            },
            &none,
        );
        assert_eq!(got.name, "app");
        assert!(got.path.is_empty());

        let got = resolve_tray_icon(
            &TrayIconInput {
                icon_name: "app".to_string(),
                ..Default::default()
            },
            &none,
        );
        assert_eq!(got.name, "app");

        let pixmap = TrayPixmap {
            w: 2,
            h: 1,
            data: vec![1, 2, 3, 4, 5, 6, 7, 8],
        };
        let got = resolve_tray_icon(
            &TrayIconInput {
                icon_pixmaps: vec![pixmap],
                ..Default::default()
            },
            &none,
        );
        assert_eq!(got.rgba, Some(vec![2, 3, 4, 1, 6, 7, 8, 5]));
        assert_eq!(got.w, 2);

        let got = resolve_tray_icon(&TrayIconInput::default(), &none);
        assert_eq!(got.name, "application-x-executable-symbolic");

        // Redku divergence: NeedsAttention prefers the attention icon.
        let got = resolve_tray_icon(
            &TrayIconInput {
                status: "NeedsAttention".to_string(),
                icon_name: "app".to_string(),
                attention_name: "urgent".to_string(),
                ..Default::default()
            },
            &none,
        );
        assert_eq!(got.name, "urgent");

        let attention = TrayPixmap {
            w: 1,
            h: 1,
            data: vec![9, 8, 7, 6],
        };
        let got = resolve_tray_icon(
            &TrayIconInput {
                status: "NeedsAttention".to_string(),
                attention_pixmaps: vec![attention],
                ..Default::default()
            },
            &none,
        );
        assert_eq!(got.rgba, Some(vec![8, 7, 6, 9]));
    }

    // parseTrayService splits a registration string into a bus name and
    // object path, defaulting the path and falling back to the caller.
    #[test]
    fn parse_tray_service_cases() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (":1.42", "", ":1.42", "/StatusNotifierItem"),
            ("", ":1.7", ":1.7", "/StatusNotifierItem"),
            ("/org/x/Item", ":1.9", ":1.9", "/org/x/Item"),
            (
                ":1.5/org/ayatana/NotificationItem/x",
                "",
                ":1.5",
                "/org/ayatana/NotificationItem/x",
            ),
        ];
        for (service, sender, want_bus, want_path) in cases {
            let (bus, path) = parse_tray_service(service, sender);
            assert_eq!(
                (bus.as_str(), path.as_str()),
                (*want_bus, *want_path),
                "{service:?}/{sender:?}"
            );
        }
    }

    #[test]
    fn valid_object_path_cases() {
        for good in [
            "/",
            "/StatusNotifierItem",
            "/org/ayatana/NotificationItem/x",
            "/a_b/C9",
        ] {
            assert!(valid_object_path(good), "{good:?} must be valid");
        }
        for bad in [
            "",
            "relative",
            "/bad-path",
            "/bad//path",
            "/bad\npath",
            "/trailing/",
            "/dot.name",
        ] {
            assert!(!valid_object_path(bad), "{bad:?} must be invalid");
        }
    }

    #[test]
    fn sanitize_key_cases() {
        assert_eq!(sanitize_key(":1.5/org/x.y"), "_1_5_org_x_y");
        assert_eq!(sanitize_key("plain"), "plain");
    }

    #[test]
    fn parse_pixmaps_cases() {
        let pixmap = Value::new((16i32, 16i32, vec![1u8, 2, 3, 4]));
        let value = Value::new(vec![pixmap]);
        let parsed = parse_pixmaps(&value);
        assert_eq!(parsed.len(), 1);
        assert_eq!((parsed[0].w, parsed[0].h), (16, 16));
        assert_eq!(parsed[0].data, vec![1, 2, 3, 4]);
        assert!(parse_pixmaps(&Value::U32(3)).is_empty());
    }

    #[test]
    fn parse_tooltip_cases() {
        let value = Value::new((
            "icon-name".to_string(),
            Value::U32(0),
            "Title".to_string(),
            "Body text".to_string(),
        ));
        let tooltip = parse_tooltip(&value);
        assert_eq!(tooltip.icon_name, "icon-name");
        assert_eq!(tooltip.title, "Title");
        assert_eq!(tooltip.description, "Body text");
        assert_eq!(parse_tooltip(&Value::U32(1)), TrayTooltip::default());
    }

    #[test]
    fn parse_menu_node_cases() {
        let mut child_props: HashMap<String, Value<'static>> = HashMap::new();
        child_props.insert("label".to_string(), Value::Str("Child".into()));
        let child = Value::new((2i32, child_props, Vec::<Value>::new()));
        let mut props: HashMap<String, Value<'static>> = HashMap::new();
        props.insert("label".to_string(), Value::Str("Parent".into()));
        props.insert("enabled".to_string(), Value::Bool(false));
        props.insert("toggle-type".to_string(), Value::Str("checkmark".into()));
        props.insert("toggle-state".to_string(), Value::I32(1));
        props.insert("icon-name".to_string(), Value::Str("emblem".into()));
        let value = Value::new((1i32, props, vec![Value::new(child)]));
        let node = parse_menu_node(&value).expect("menu node");
        assert_eq!(node.id, 1);
        assert_eq!(node.label, "Parent");
        assert!(!node.enabled);
        assert!(node.visible, "visible defaults true");
        assert_eq!(node.toggle_type, "checkmark");
        assert_eq!(node.toggle_state, 1);
        assert_eq!(node.icon_name, "emblem");
        assert_eq!(node.children.len(), 1);
        assert_eq!(node.children[0].label, "Child");
        assert!(node.children[0].enabled, "enabled defaults true");
        // JSON spellings of the QML view.
        let json = serde_json::to_value(&node).expect("menu json");
        assert_eq!(json["label"], "Parent");
        assert_eq!(json["toggleType"], "checkmark");
        assert_eq!(json["toggleState"], 1);
        assert!(parse_menu_node(&Value::U32(7)).is_none());
    }

    #[test]
    fn rgba_to_png_structure() {
        let rgba = argb_to_rgba(&[10, 20, 30, 40, 50, 60, 70, 80]);
        let png = rgba_to_png(&rgba, 2, 1).expect("png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // IHDR carries the dimensions.
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 1);
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        // IEND chunk: length 0, type, CRC32("IEND") = 0xAE426082.
        let n = png.len();
        assert_eq!(&png[n - 8..n - 4], b"IEND");
        assert_eq!(&png[n - 4..], &0xae42_6082u32.to_be_bytes());
        assert!(rgba_to_png(&[], 0, 0).is_none());
        assert!(rgba_to_png(&[0u8; 3], 1, 1).is_none());
    }

    #[test]
    fn tray_window_cases() {
        let window = |id: &str, pid: i64, focus_order: i64| redku_wm_protocol::Window {
            id: id.to_string(),
            pid,
            focus_order,
            ..Default::default()
        };
        let windows = vec![window("a", 42, 3), window("b", 42, 1), window("c", 7, 2)];
        assert_eq!(tray_window(&windows, 42), "b", "lowest focus order wins");
        assert_eq!(tray_window(&windows, 7), "c");
        assert_eq!(tray_window(&windows, 99), "", "no window for pid");
        assert_eq!(tray_window(&windows, 0), "", "pid 0 never resolves");
        let focused = vec![window("a", 42, 5), window("b", 42, 0)];
        assert_eq!(
            tray_window(&focused, 42),
            "",
            "focused window keeps the app toggle"
        );
    }

    fn which(program: &str) -> Option<std::path::PathBuf> {
        std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(program))
                .find(|candidate| candidate.is_file())
        })
    }

    // Live registration round trip on a throwaway dbus-daemon, ported from
    // TestTrayRegisteredSignalCarriesBusName: the Registered signal carries
    // bus name + path, duplicates are silent, invalid/foreign registrations
    // are rejected, disconnect unregisters, and a name takeover unregisters.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn registered_signal_carries_bus_name() {
        use std::io::BufRead as _;
        let Some(dbus_daemon) = which("dbus-daemon") else {
            eprintln!("dbus-daemon not installed; skipping tray integration test");
            return;
        };
        let mut daemon = std::process::Command::new(&dbus_daemon)
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn dbus-daemon");
        let mut stdout = std::io::BufReader::new(daemon.stdout.take().expect("piped stdout"));
        let mut addr_line = String::new();
        stdout.read_line(&mut addr_line).expect("bus address");
        let addr = addr_line.trim().to_string();
        struct Reap(std::process::Child);
        impl Drop for Reap {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let _reap = Reap(daemon);

        let connect = |serve: bool, shared: Option<Arc<TrayShared>>| {
            let addr = addr.clone();
            async move {
                let mut builder =
                    zbus::connection::Builder::address(addr.as_str()).expect("builder address");
                if serve {
                    builder = builder
                        .serve_at(
                            WATCHER_PATH,
                            TrayService::new(shared.expect("shared for serving")),
                        )
                        .expect("serve_at");
                }
                builder.build().await.expect("connect")
            }
        };

        let topic = Arc::new(StateTopic::new());
        let shared = Arc::new(TrayShared::new(topic, tray_cache_dir()));
        *shared.is_watcher.lock().expect("watcher lock") = true;
        let watcher_conn = connect(true, Some(Arc::clone(&shared))).await;
        shared.install_connection(watcher_conn.clone());
        let watcher_unique = watcher_conn
            .unique_name()
            .expect("watcher unique name")
            .as_str()
            .to_string();
        let host_conn = connect(false, None).await;
        let app_conn = connect(false, None).await;
        let app_unique = app_conn
            .unique_name()
            .expect("app unique name")
            .as_str()
            .to_string();
        let host_unique = host_conn
            .unique_name()
            .expect("host unique name")
            .as_str()
            .to_string();

        // Signal watching on the watcher connection (NameOwnerChanged).
        let watch_shared = Arc::clone(&shared);
        let watch_conn = watcher_conn.clone();
        tokio::spawn(async move {
            watch_signals(watch_shared, watch_conn, true).await;
        });

        let host_rule = MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .interface(WATCHER_IFACE)
            .expect("rule interface")
            .build();
        let mut signals = MessageStream::for_match_rule(host_rule, &host_conn, Some(16))
            .await
            .expect("host signal stream");

        async fn wait_signal(signals: &mut MessageStream, member: &str, want: &str) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let message = tokio::time::timeout(remaining, next_message(signals))
                    .await
                    .expect("signal timeout")
                    .expect("stream open")
                    .expect("signal message");
                let header = message.header().clone();
                let name = format!(
                    "{}.{}",
                    header.interface().map(|i| i.as_str()).unwrap_or(""),
                    header.member().map(|m| m.as_str()).unwrap_or("")
                );
                if name != format!("{WATCHER_IFACE}.{member}") {
                    continue;
                }
                let body: (String,) = message.body().deserialize().expect("signal body");
                assert_eq!(body.0, want, "{member} body");
                return;
            }
        }

        let register = |conn: &Connection, service: &str| {
            let conn = conn.clone();
            let service = service.to_string();
            let dest = watcher_unique.clone();
            async move {
                conn.call_method(
                    Some(dest.as_str()),
                    WATCHER_PATH,
                    Some(WATCHER_IFACE),
                    "RegisterStatusNotifierItem",
                    &(service.as_str(),),
                )
                .await
            }
        };

        let path = "/org/ayatana/NotificationItem/x";
        let want = format!("{app_unique}{path}");
        register(&app_conn, path).await.expect("register path");
        wait_signal(&mut signals, "StatusNotifierItemRegistered", &want).await;

        register(&app_conn, path).await.expect("duplicate register");
        for bad in [
            "/bad-path",
            "/bad//path",
            "/bad\npath",
            host_unique.as_str(),
        ] {
            assert!(
                register(&app_conn, bad).await.is_err(),
                "accepted invalid or foreign registration {bad:?}"
            );
        }
        shared.add_item("/bad-path", &app_unique).await;
        assert_eq!(shared.service_list(), vec![want.clone()]);

        match tokio::time::timeout(Duration::from_millis(50), next_message(&mut signals)).await {
            Err(_) => {} // duplicate registration emitted nothing
            Ok(_) => panic!("duplicate registration emitted a signal"),
        }

        drop(app_conn);
        wait_signal(&mut signals, "StatusNotifierItemUnregistered", &want).await;
        assert!(
            shared.service_list().is_empty(),
            "disconnected app left items"
        );

        let app2 = connect(false, None).await;
        let app2_unique = app2
            .unique_name()
            .expect("app2 unique name")
            .as_str()
            .to_string();
        let name = "org.example.TrayTest";
        app2.request_name(name).await.expect("request test name");
        register(&app2, name).await.expect("register name");
        let want2 = format!("{app2_unique}/StatusNotifierItem");
        wait_signal(&mut signals, "StatusNotifierItemRegistered", &want2).await;
        host_conn
            .request_name_with_flags(name, zbus::fdo::RequestNameFlags::ReplaceExisting.into())
            .await
            .expect("takeover request");
        wait_signal(&mut signals, "StatusNotifierItemUnregistered", &want2).await;
    }
}
