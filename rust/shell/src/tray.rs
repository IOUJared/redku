//! The system tray: the daemon runs the StatusNotifierWatcher (falling
//! back to host-only when another watcher already holds the name),
//! proxies each StatusNotifierItem, resolves its icon, walks its dbusmenu
//! tree, and streams the lot to QML on the "tray" state topic. Bus names,
//! paths, interfaces, and signals are the StatusNotifier and dbusmenu
//! specs. Port of `tray.go`, including the Redku divergence: an item that
//! asks for attention keeps its ordinary icon upstream, but here the
//! attention icon is preferred while Status is NeedsAttention.

use std::collections::{HashMap, HashSet};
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
/// Upper bound for a single dbusmenu D-Bus call, so an unresponsive app
/// cannot leave the menu stuck in Loading or stall a tray click.
pub const MENU_CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// AboutToShow is only a hint to populate a lazy menu; do not wait long.
pub const ABOUT_TO_SHOW_TIMEOUT: Duration = Duration::from_millis(800);
/// Upper bound for a StatusNotifierItem property read or item call, so a
/// stuck app cannot pin a refresh task or a socket call handler.
pub const ITEM_CALL_TIMEOUT: Duration = Duration::from_secs(2);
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
    menu_loading: bool,
    menu_error: bool,
    /// Bumped for every menu fetch and Menu path change; stale completions
    /// compare it before writing the tree.
    menu_generation: u64,
    refresh_generation: u64,
    pending_force_menu: bool,
    /// Set only after the first successful GetAll swap: an item whose
    /// properties never arrived does not publish a hollow row.
    ready: bool,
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
        let has_menu = usable_menu_path(&inner.menu_path);
        map.insert("hasMenu".to_string(), serde_json::Value::Bool(has_menu));
        if has_menu {
            map.insert(
                "menuLoading".to_string(),
                serde_json::Value::Bool(inner.menu_loading && inner.menu.is_none()),
            );
            if inner.menu_error && inner.menu.is_none() {
                map.insert("menuError".to_string(), serde_json::Value::Bool(true));
            }
        }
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
    /// Pinned bar items (`Theme.trayPinned` in QML, the GPUI tray
    /// segment's pin list): the single shared source both shells
    /// read from the tray topic frame (`pinned`) and write through
    /// the `tray.pin` call. In memory only, like the watcher state
    /// around it: pins reset when the daemon restarts (they used
    /// to reset when the QML shell restarted instead).
    pinned: Mutex<Vec<String>>,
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
            pinned: Mutex::new(Vec::new()),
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

    /// Deletes cached pixmap icons no live item references any more
    /// (legacy per-registration files and icons of departed items).
    /// A file two items share stays while either item points at it.
    pub fn prune_unreferenced_icons(&self) {
        let keep: HashSet<std::path::PathBuf> = {
            let items = self.items.lock().expect("items lock");
            items
                .values()
                .filter_map(|item| {
                    let inner = item.inner.lock().expect("item lock");
                    if inner.icon_path.is_empty() {
                        None
                    } else {
                        Some(std::path::PathBuf::from(&inner.icon_path))
                    }
                })
                .collect()
        };
        crate::dbus_services::tray_icon_cache::prune_unreferenced(&self.cache_dir, &keep);
    }

    pub fn publish(&self) {
        let frame = self.frame_value();
        self.topic.publish_json(&frame);
    }

    /// The full `tray` topic frame: live items plus the shared
    /// pin list (additive `pinned` field; QML and GPUI both read
    /// their bar-visible set from it). Locks are taken one at a
    /// time (order -> items, then pinned) so no nesting order can
    /// form against `set_pin`.
    fn frame_value(&self) -> serde_json::Value {
        let items: Vec<serde_json::Value> = {
            let order = self.order.lock().expect("order lock");
            let items = self.items.lock().expect("items lock");
            order
                .iter()
                .filter_map(|key| items.get(key))
                .filter(|item| item.inner.lock().expect("item lock").ready)
                .map(|item| item.view())
                .collect()
        };
        let pinned = self.pinned_list();
        serde_json::json!({ "items": items, "pinned": pinned })
    }

    /// Current pin list, in pin order.
    pub fn pinned_list(&self) -> Vec<String> {
        self.pinned.lock().expect("pinned lock").clone()
    }

    /// Pin or unpin one item service (`tray.pin`, the write path
    /// both shells share). Idempotent; returns true only when the
    /// list actually changed, so callers publish on change.
    pub fn set_pin(&self, service: &str, pinned: bool) -> bool {
        if service.is_empty() {
            return false;
        }
        let mut list = self.pinned.lock().expect("pinned lock");
        match (pinned, list.iter().position(|p| p == service)) {
            (true, None) => {
                list.push(service.to_string());
                true
            }
            (false, Some(index)) => {
                list.remove(index);
                true
            }
            _ => false,
        }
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
        });
    }

    pub fn remove_by_service(self: &Arc<Self>, service: &str) {
        let (bus_name, path) = parse_tray_service(service, "");
        self.remove_key(&format!("{bus_name}{path}"));
    }

    fn remove_key(self: &Arc<Self>, key: &str) {
        self.remove_registration(key, None);
    }

    /// Removes the registration only when it is still the item the
    /// caller meant: a late owner-loss for a dead registration must
    /// not delete a replacement that reused the same service/path.
    fn remove_registration(self: &Arc<Self>, key: &str, expected: Option<&Arc<TrayItem>>) {
        let removed = {
            let mut order = self.order.lock().expect("order lock");
            let mut items = self.items.lock().expect("items lock");
            let intended = match items.get(key) {
                Some(current) => match expected {
                    Some(expected) => std::ptr::eq(Arc::as_ptr(current), Arc::as_ptr(expected)),
                    None => true,
                },
                None => false,
            };
            if intended {
                order.retain(|entry| entry != key);
                items.remove(key).is_some()
            } else {
                false
            }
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
            // Publish first so no frame in flight still points at the
            // departed item's icon when its file is pruned.
            self.publish();
            self.prune_unreferenced_icons();
        }
    }

    /// Drops every item on a bus name that vanished.
    pub fn owner_lost(self: &Arc<Self>, name: &str) {
        let gone: Vec<(String, Arc<TrayItem>)> = {
            let items = self.items.lock().expect("items lock");
            items
                .iter()
                .filter(|(_, item)| {
                    item.bus_name == name || item.owner == name || item.alias == name
                })
                .map(|(key, item)| (key.clone(), Arc::clone(item)))
                .collect()
        };
        for (key, item) in gone {
            self.remove_registration(&key, Some(&item));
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
    pub async fn refresh_item(self: &Arc<Self>, it: &Arc<TrayItem>) {
        self.refresh_item_with_menu_refresh(it, false).await;
    }

    async fn refresh_item_with_menu_refresh(
        self: &Arc<Self>,
        it: &Arc<TrayItem>,
        force_menu: bool,
    ) {
        let Some(conn) = self.connection() else {
            return;
        };
        let generation = {
            let mut inner = it.inner.lock().expect("item lock");
            inner.refresh_generation = inner.refresh_generation.wrapping_add(1);
            if force_menu {
                inner.pending_force_menu = true;
            }
            inner.refresh_generation
        };
        let reply = match tokio::time::timeout(
            ITEM_CALL_TIMEOUT,
            conn.call_method(
                Some(it.bus_name.as_str()),
                it.path.as_str(),
                Some(PROPS_IFACE),
                "GetAll",
                &(ITEM_IFACE,),
            ),
        )
        .await
        {
            Ok(Ok(reply)) => reply,
            _ => {
                {
                    let mut inner = it.inner.lock().expect("item lock");
                    if inner.refresh_generation == generation {
                        inner.pending_force_menu = false;
                    }
                }
                self.drop_if_owner_gone(it, &conn).await;
                return;
            }
        };
        let props: HashMap<String, OwnedValue> = match reply.body().deserialize() {
            Ok(props) => props,
            Err(_) => {
                let mut inner = it.inner.lock().expect("item lock");
                if inner.refresh_generation == generation {
                    inner.pending_force_menu = false;
                }
                return;
            }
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
        let raw_menu_path = props
            .get("Menu")
            .and_then(|value| match unwrap_value(value) {
                Value::ObjectPath(path) => Some(path.as_str().to_string()),
                _ => None,
            })
            .unwrap_or_default();
        let menu_path = if usable_menu_path(&raw_menu_path) {
            raw_menu_path
        } else {
            String::new()
        };
        if self
            .item_by_service(&it.service)
            .is_none_or(|current| !std::ptr::eq(Arc::as_ptr(&current), Arc::as_ptr(it)))
        {
            return;
        }
        let refresh_menu = {
            let mut inner = it.inner.lock().expect("item lock");
            // A newer signal already started a refresh: this GetAll snapshot
            // is older and must not overwrite its properties, menu path,
            // pending force, or cached pixmap file.
            if inner.refresh_generation != generation {
                return;
            }
            let mut icon_path = icon.path.clone();
            if let Some(rgba) = &icon.rgba {
                if let Some(path) = crate::dbus_services::tray_icon_cache::store_icon(
                    &self.cache_dir,
                    rgba,
                    icon.w,
                    icon.h,
                ) {
                    icon_path = path.to_string_lossy().into_owned();
                }
            }
            let previous_icon_path = std::mem::replace(&mut inner.icon_path, icon_path);
            let force = inner.pending_force_menu;
            inner.pending_force_menu = false;
            inner.ready = true;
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
            let changed = inner.menu_path != menu_path;
            if changed {
                inner.menu_path = menu_path;
                inner.menu = None;
                inner.menu_generation = inner.menu_generation.wrapping_add(1);
            }
            let needs_fetch =
                !inner.menu_path.is_empty() && (force || changed || inner.menu.is_none());
            if needs_fetch {
                inner.menu_loading = inner.menu.is_none();
                inner.menu_error = false;
            } else if inner.menu_path.is_empty() {
                inner.menu_loading = false;
                inner.menu_error = false;
            }
            let replaced_icon =
                if previous_icon_path.is_empty() || previous_icon_path == inner.icon_path {
                    None
                } else {
                    Some(previous_icon_path)
                };
            (needs_fetch, replaced_icon)
        };
        let (refresh_menu, replaced_icon) = refresh_menu;
        self.publish();
        if replaced_icon.is_some() {
            self.prune_unreferenced_icons();
        }
        if refresh_menu
            && self
                .item_by_service(&it.service)
                .is_some_and(|current| std::ptr::eq(Arc::as_ptr(&current), Arc::as_ptr(it)))
        {
            self.refresh_menu(it).await;
        }
    }

    /// A failed GetAll alone proves nothing (a slow or restarting bus
    /// read is transient); only when the owner really left is the
    /// registration dropped — including one whose disconnect was
    /// consumed before its item was inserted.
    async fn drop_if_owner_gone(self: &Arc<Self>, it: &Arc<TrayItem>, conn: &Connection) {
        let reply = tokio::time::timeout(
            ITEM_CALL_TIMEOUT,
            conn.call_method(
                Some(DBUS_NAME),
                "/org/freedesktop/DBus",
                Some(DBUS_NAME),
                "NameHasOwner",
                &(it.owner.as_str(),),
            ),
        )
        .await;
        if let Ok(Ok(reply)) = reply {
            if let Ok((has_owner,)) = reply.body().deserialize::<(bool,)>() {
                if !has_owner {
                    self.remove_registration(&it.service, Some(it));
                }
            }
        }
    }

    /// Fetches the whole dbusmenu layout and republishes.
    pub async fn refresh_menu(&self, it: &TrayItem) {
        self.refresh_menu_with_timeout(it, MENU_CALL_TIMEOUT).await;
    }

    async fn refresh_menu_with_timeout(&self, it: &TrayItem, timeout: Duration) {
        let (bus, menu_path, generation) = {
            let mut inner = it.inner.lock().expect("item lock");
            inner.menu_generation = inner.menu_generation.wrapping_add(1);
            (
                it.bus_name.clone(),
                inner.menu_path.clone(),
                inner.menu_generation,
            )
        };
        if !usable_menu_path(&menu_path) {
            let mut inner = it.inner.lock().expect("item lock");
            if inner.menu_generation == generation {
                inner.menu_loading = false;
                inner.menu_error = false;
            }
            return;
        }
        let result = match self.connection() {
            Some(conn) if timeout == MENU_CALL_TIMEOUT => {
                fetch_menu_layout(&conn, &bus, &menu_path).await
            }
            Some(conn) => fetch_menu_layout_with_timeout(&conn, &bus, &menu_path, timeout).await,
            None => Err("tray: no bus connection".to_string()),
        };
        let mut inner = it.inner.lock().expect("item lock");
        // A newer Menu path superseded this fetch while it was in flight.
        if inner.menu_path != menu_path || inner.menu_generation != generation {
            return;
        }
        match result {
            Ok(menu) => {
                inner.menu = Some(menu);
                inner.menu_loading = false;
                inner.menu_error = false;
            }
            Err(err) => {
                inner.menu_loading = false;
                if inner.menu.is_none() {
                    inner.menu_error = true;
                    eprintln!("redku-shell: tray menu {menu_path}: {err}");
                }
            }
        }
        drop(inner);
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
            tokio::time::timeout(
                ITEM_CALL_TIMEOUT,
                conn.call_method(
                    Some(bus.as_str()),
                    path.as_str(),
                    Some(ITEM_IFACE),
                    member.as_str(),
                    &(x, y),
                ),
            )
            .await
            .map_err(|_| format!("tray: {member} timed out"))?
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
            tokio::time::timeout(
                ITEM_CALL_TIMEOUT,
                conn.call_method(
                    Some(bus.as_str()),
                    path.as_str(),
                    Some(ITEM_IFACE),
                    "Scroll",
                    &(delta, orientation.as_str()),
                ),
            )
            .await
            .map_err(|_| "tray: Scroll timed out".to_string())?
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
            let reply = tokio::time::timeout(
                ITEM_CALL_TIMEOUT,
                conn.call_method(
                    Some(DBUS_NAME),
                    "/org/freedesktop/DBus",
                    Some(DBUS_NAME),
                    "GetConnectionUnixProcessID",
                    &(name.as_str(),),
                ),
            )
            .await
            .map_err(|_| "tray: pid lookup timed out".to_string())?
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
        if !usable_menu_path(&menu_path) {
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
            tokio::time::timeout(ITEM_CALL_TIMEOUT, conn.send(&message))
                .await
                .map_err(|_| "tray: menu Event timed out".to_string())?
                .map_err(|err| err.to_string())
        })
    }

    /// Asks the item's dbusmenu to populate itself, then re-reads the
    /// layout. The AboutToShow error is ignored, as in Go.
    pub fn about_to_show(&self, service: &str) -> Result<(), String> {
        self.about_to_show_with_timeout(service, MENU_CALL_TIMEOUT, ABOUT_TO_SHOW_TIMEOUT)
    }

    fn about_to_show_with_timeout(
        &self,
        service: &str,
        layout_timeout: Duration,
        show_timeout: Duration,
    ) -> Result<(), String> {
        let Some(conn) = self.connection() else {
            return Err("tray: no bus connection".to_string());
        };
        let Some(item) = self.item_by_service(service) else {
            return Err(format!("no menu for {service}"));
        };
        let (bus, menu_path, generation) = {
            let mut inner = item.inner.lock().expect("item lock");
            if !usable_menu_path(&inner.menu_path) {
                return Err(format!("no menu for {service}"));
            }
            if inner.menu.is_none() {
                inner.menu_loading = true;
                inner.menu_error = false;
            }
            inner.menu_generation = inner.menu_generation.wrapping_add(1);
            (
                item.bus_name.clone(),
                inner.menu_path.clone(),
                inner.menu_generation,
            )
        };
        self.publish();
        let bus2 = bus.clone();
        let path2 = menu_path.clone();
        let layout_path = menu_path.clone();
        let result = self.run_blocking(move || async move {
            let _ = tokio::time::timeout(
                show_timeout,
                conn.call_method(
                    Some(bus2.as_str()),
                    path2.as_str(),
                    Some(MENU_IFACE),
                    "AboutToShow",
                    &(0i32,),
                ),
            )
            .await;
            fetch_menu_layout_with_timeout(&conn, &bus, &layout_path, layout_timeout).await
        });
        let mut inner = item.inner.lock().expect("item lock");
        let still_current = inner.menu_path == menu_path && inner.menu_generation == generation;
        match result {
            Ok(menu) => {
                if still_current {
                    inner.menu = Some(menu);
                    inner.menu_loading = false;
                    inner.menu_error = false;
                }
                drop(inner);
                self.publish();
                Ok(())
            }
            Err(err) => {
                if still_current {
                    inner.menu_loading = false;
                    if inner.menu.is_none() {
                        inner.menu_error = true;
                    }
                }
                drop(inner);
                self.publish();
                Err(err)
            }
        }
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
    // No item references a cached icon yet: drop files left by earlier
    // runs (including the old per-registration naming) before the bus
    // connection decides whether the tray starts at all.
    shared.prune_unreferenced_icons();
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

    // Subscribe before claiming the watcher name: a registration that
    // lands the moment the name is ours must not slip past the matches.
    let mut streams = build_signal_streams(&conn, false).await;

    let is_watcher = matches!(
        conn.request_name_with_flags(WATCHER_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into(),)
            .await,
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner)
    );
    *shared.is_watcher.lock().expect("watcher lock") = is_watcher;
    if !is_watcher {
        streams.extend(build_signal_streams(&conn, true).await);
    }

    let watch_shared = Arc::clone(&shared);
    tokio::spawn(async move {
        watch_signals(watch_shared, streams).await;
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
    // Tray interactions are independent best-effort D-Bus actions, bounded by
    // their own timeouts; a slow item must not stall later tray clicks queued
    // on the same UI control connection. They opt into concurrent execution
    // while state-mutating calls keep their per-connection order.
    let s = Arc::clone(shared);
    daemon.register_concurrent_call("tray.activate", move |raw| {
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
    daemon.register_concurrent_call("tray.secondaryActivate", move |raw| {
        let args = tray_point(&raw);
        s.item_call_points(&args.service, "SecondaryActivate", args.x, args.y)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_concurrent_call("tray.contextMenu", move |raw| {
        let args = tray_point(&raw);
        s.item_call_points(&args.service, "ContextMenu", args.x, args.y)
            .map(|_| serde_json::Value::Null)
    });
    let s = Arc::clone(shared);
    daemon.register_concurrent_call("tray.scroll", move |raw| {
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
    daemon.register_concurrent_call("tray.menuEvent", move |raw| {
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
    daemon.register_concurrent_call("tray.aboutToShow", move |raw| {
        let service = raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_string();
        s.about_to_show(&service).map(|_| serde_json::Value::Null)
    });
    // Pin writes: the one shared pin list both shells read from
    // the tray frame. An instant state write, so it rides the
    // concurrent tray calls like the D-Bus actions above.
    let s = Arc::clone(shared);
    daemon.register_concurrent_call("tray.pin", move |raw| {
        let service = raw
            .get("service")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        let pinned = raw
            .get("pinned")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if s.set_pin(service, pinned) {
            s.publish();
        }
        Ok(serde_json::Value::Null)
    });
    // Panel relay: the GPUI tray segment cannot flip QML state, so
    // its overflow toggle lands here and rides the established
    // shell-surface topic (SurfaceFeed -> VariantRoot tray case),
    // the same path keybinds and rail clicks already use. The
    // daemon stamps the active monitor, so the panel opens on the
    // output being clicked.
    let daemon_arc = daemon.arc();
    daemon.register_concurrent_call("tray.panel", move |_raw| {
        if let Some(d) = &daemon_arc {
            crate::dispatch::publish_shell_surface(d, "tray");
        }
        Ok(serde_json::Value::Null)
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

#[cfg(test)]
async fn next_message(stream: &mut MessageStream) -> Option<zbus::Result<Message>> {
    std::future::poll_fn(move |cx| Pin::new(&mut *stream).poll_next(cx)).await
}

/// Wakes when any stream in `streams` yields a message, polling round-robin
/// from `start`. `None` means that stream has closed and can be dropped.
async fn next_signal(
    streams: &mut [MessageStream],
    start: usize,
) -> (usize, Option<zbus::Result<Message>>) {
    let len = streams.len();
    std::future::poll_fn(|cx| {
        for offset in 0..len {
            let index = (start + offset) % len;
            if let std::task::Poll::Ready(item) = Pin::new(&mut streams[index]).poll_next(cx) {
                return std::task::Poll::Ready((index, item));
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// Builds the signal subscriptions. `watcher_only` selects just the
/// watcher-interface stream a non-watcher needs (added after the name
/// claim decides we are not the watcher).
async fn build_signal_streams(conn: &Connection, watcher_only: bool) -> Vec<MessageStream> {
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
    let mut rules: Vec<MatchRule<'static>> = Vec::new();
    if watcher_only {
        if let Some(rule) = rule(WATCHER_IFACE, None, None) {
            rules.push(rule);
        }
    } else {
        if let Some(rule) = rule(ITEM_IFACE, None, None) {
            rules.push(rule);
        }
        if let Some(rule) = rule(MENU_IFACE, None, None) {
            rules.push(rule);
        }
        if let Some(rule) = rule(PROPS_IFACE, Some("PropertiesChanged"), None) {
            rules.push(rule);
        }
        if let Some(rule) = rule(DBUS_NAME, Some("NameOwnerChanged"), Some(DBUS_NAME)) {
            rules.push(rule);
        }
    }
    let mut streams: Vec<MessageStream> = Vec::new();
    for rule in rules {
        if let Ok(stream) = MessageStream::for_match_rule(rule, conn, Some(128)).await {
            streams.push(stream);
        }
    }
    streams
}

async fn watch_signals(shared: Arc<TrayShared>, mut streams: Vec<MessageStream>) {
    if streams.is_empty() {
        return;
    }
    // Wait on every stream at once instead of timing out each one in turn:
    // an idle tray then sleeps until the bus wakes it (the former 5 ms
    // timeout-plus-sleep loop woke this task ~180 times a second).
    let mut next = 0usize;
    loop {
        let (index, item) = next_signal(&mut streams, next).await;
        match item {
            Some(Ok(message)) => {
                dispatch_signal(&shared, &message).await;
                next = (index + 1) % streams.len();
            }
            Some(Err(_)) => {
                // A single malformed message must not stop later signals.
                next = (index + 1) % streams.len();
            }
            None => {
                drop(streams.remove(index));
                if streams.is_empty() {
                    return;
                }
                next = index % streams.len();
            }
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
    if full == format!("{PROPS_IFACE}.PropertiesChanged") {
        if let Some(item) = shared.item_by_sender(&sender) {
            if let Ok((iface, changed, invalidated)) =
                message
                    .body()
                    .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
            {
                if iface == ITEM_IFACE && (!changed.is_empty() || !invalidated.is_empty()) {
                    let menu_changed =
                        changed.contains_key("Menu") || invalidated.iter().any(|p| p == "Menu");
                    let shared = Arc::clone(shared);
                    tokio::spawn(async move {
                        shared
                            .refresh_item_with_menu_refresh(&item, menu_changed)
                            .await;
                    });
                }
            }
        }
        return;
    }
    if let Some(rest) = full.strip_prefix(&format!("{ITEM_IFACE}.")) {
        // NewMenu and the New* property hints all mean "re-read the item's
        // properties", so route NewMenu through refresh_item too: only
        // refresh_item reparses the Menu path, clears a stale tree, and
        // fetches the new path. refresh_menu alone would use a cached path.
        if let Some(item) = shared.item_by_sender(&sender) {
            let shared = Arc::clone(shared);
            let force_menu = rest == "NewMenu";
            tokio::spawn(async move {
                shared
                    .refresh_item_with_menu_refresh(&item, force_menu)
                    .await;
            });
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

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// Encodes RGBA pixels as a PNG with a real DEFLATE IDAT (flate2,
/// vendored like the rest of the tree). The old stored-block stream
/// wrote every scanline verbatim, so a noisy full-size pixmap cost
/// its whole RGBA size on disk; tray icons are small, but the encoder
/// must not be the reason a large pixmap stays large if a caller ever
/// hands it one.
pub fn rgba_to_png(rgba: &[u8], w: i32, h: i32) -> Option<Vec<u8>> {
    use std::io::Write as _;
    if w <= 0 || h <= 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    let mut raw = Vec::with_capacity((w * 4 + 1) * h);
    for row in rgba[..w * h * 4].chunks_exact(w * 4) {
        raw.push(0u8); // filter: none
        raw.extend_from_slice(row);
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&raw).ok()?;
    let idat = encoder.finish().ok()?;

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

/// A dbusmenu `Menu` path is usable only when it names a real object path;
/// the StatusNotifierItem spec uses `/NO_DBUSMENU` as its "no menu" sentinel.
pub fn usable_menu_path(path: &str) -> bool {
    !path.is_empty() && path != "/NO_DBUSMENU" && valid_object_path(path)
}

type MenuProps = HashMap<String, OwnedValue>;
type MenuNode = (i32, MenuProps, Vec<OwnedValue>);
type MenuLayoutReply = (u32, MenuNode);

/// Fetches and parses `com.canonical.dbusmenu.GetLayout`. The reply signature
/// is `u(ia{sv}av)`; deserializing the layout into `OwnedValue` expects a
/// variant (`v`) and fails with a signature mismatch, leaving every tray menu
/// empty. The typed tuple matches the real signature and parses every node.
pub async fn fetch_menu_layout(
    conn: &Connection,
    bus: &str,
    menu_path: &str,
) -> Result<TrayMenuItem, String> {
    fetch_menu_layout_with_timeout(conn, bus, menu_path, MENU_CALL_TIMEOUT).await
}

async fn fetch_menu_layout_with_timeout(
    conn: &Connection,
    bus: &str,
    menu_path: &str,
    timeout: Duration,
) -> Result<TrayMenuItem, String> {
    let reply = tokio::time::timeout(
        timeout,
        conn.call_method(
            Some(bus),
            menu_path,
            Some(MENU_IFACE),
            "GetLayout",
            &(0i32, -1i32, Vec::<String>::new()),
        ),
    )
    .await
    .map_err(|_| format!("GetLayout timed out after {}ms", timeout.as_millis()))?
    .map_err(|err| err.to_string())?;
    let (_revision, (id, props, children)): MenuLayoutReply = reply
        .body()
        .deserialize()
        .map_err(|err| format!("GetLayout reply: {err}"))?;
    Ok(parse_menu_owned_node(id, &props, &children))
}

fn parse_menu_owned_node(id: i32, props: &MenuProps, children: &[OwnedValue]) -> TrayMenuItem {
    let get_string = |key: &str| -> String {
        props
            .get(key)
            .map(|value| value_string(value))
            .unwrap_or_default()
    };
    let get_bool = |key: &str, default: bool| -> bool {
        props
            .get(key)
            .map(|value| match unwrap_value(value) {
                Value::Bool(flag) => *flag,
                _ => default,
            })
            .unwrap_or(default)
    };
    TrayMenuItem {
        id,
        label: get_string("label"),
        menu_type: get_string("type"),
        toggle_type: get_string("toggle-type"),
        icon_name: get_string("icon-name"),
        enabled: get_bool("enabled", true),
        visible: get_bool("visible", true),
        toggle_state: props
            .get("toggle-state")
            .map(|value| value_int(value))
            .unwrap_or(0),
        children: children
            .iter()
            .filter_map(|child| parse_menu_node(child))
            .collect(),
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

    #[test]
    fn tray_publishes_only_ready_items_and_removes_by_identity() {
        let topic = Arc::new(StateTopic::new());
        let shared = Arc::new(TrayShared::new(
            topic.clone(),
            std::env::temp_dir().join("redku-tray-ready-test"),
        ));
        let make_item = |service: &str| {
            Arc::new(TrayItem {
                service: service.to_string(),
                bus_name: "app.example".to_string(),
                owner: ":1.1".to_string(),
                alias: "app.example".to_string(),
                path: "/StatusNotifierItem".to_string(),
                inner: Mutex::new(ItemInner::default()),
                menu_gen: Mutex::new(0),
            })
        };
        let key = "app.example/StatusNotifierItem".to_string();
        let first = make_item(&key);
        {
            let mut items = shared.items.lock().unwrap();
            let mut order = shared.order.lock().unwrap();
            items.insert(key.clone(), Arc::clone(&first));
            order.push(key.clone());
        }
        // Not ready yet: the frame carries no hollow row.
        shared.publish();
        let frame: serde_json::Value =
            serde_json::from_slice(&topic.last_frame().unwrap()).unwrap();
        assert_eq!(frame["items"], serde_json::json!([]));
        // Ready after the first GetAll swap: it publishes.
        first.inner.lock().unwrap().ready = true;
        shared.publish();
        let frame: serde_json::Value =
            serde_json::from_slice(&topic.last_frame().unwrap()).unwrap();
        assert_eq!(frame["items"].as_array().unwrap().len(), 1);

        // A replacement reusing the service/path survives a stale
        // owner-loss aimed at its predecessor.
        let replacement = make_item(&key);
        replacement.inner.lock().unwrap().ready = true;
        shared
            .items
            .lock()
            .unwrap()
            .insert(key.clone(), Arc::clone(&replacement));
        shared.remove_registration(&key, Some(&first));
        assert!(shared.item_by_service(&key).is_some());
        shared.remove_registration(&key, Some(&replacement));
        assert!(shared.item_by_service(&key).is_none());
    }

    // Pruning follows live references: a stored icon survives while
    // its item is registered and is deleted once that item leaves;
    // an icon no item ever referenced goes at the first prune.
    #[test]
    fn prune_follows_live_item_references() {
        use crate::dbus_services::tray_icon_cache::store_icon;
        let cache_dir =
            std::env::temp_dir().join(format!("redku-tray-prune-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        std::fs::create_dir_all(&cache_dir).expect("cache dir");
        let topic = Arc::new(StateTopic::new());
        let shared = Arc::new(TrayShared::new(topic, cache_dir.clone()));
        let live =
            store_icon(&cache_dir, &[10u8, 20, 30, 255].repeat(16), 4, 4).expect("live icon");
        let orphan =
            store_icon(&cache_dir, &[40u8, 50, 60, 255].repeat(16), 4, 4).expect("orphan icon");
        let key = "app.example/StatusNotifierItem".to_string();
        let item = Arc::new(TrayItem {
            service: key.clone(),
            bus_name: "app.example".to_string(),
            owner: ":1.1".to_string(),
            alias: "app.example".to_string(),
            path: "/StatusNotifierItem".to_string(),
            inner: Mutex::new(ItemInner {
                icon_path: live.to_string_lossy().into_owned(),
                ready: true,
                ..Default::default()
            }),
            menu_gen: Mutex::new(0),
        });
        {
            let mut items = shared.items.lock().unwrap();
            let mut order = shared.order.lock().unwrap();
            items.insert(key.clone(), Arc::clone(&item));
            order.push(key.clone());
        }
        shared.prune_unreferenced_icons();
        assert!(live.exists(), "referenced icon kept");
        assert!(!orphan.exists(), "unreferenced icon pruned");

        shared.remove_registration(&key, Some(&item));
        assert!(!live.exists(), "icon pruned when its item leaves");
        let _ = std::fs::remove_dir_all(&cache_dir);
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
        let shared = Arc::new(TrayShared::new(
            topic,
            std::env::temp_dir().join("redku-tray-register-test"),
        ));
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
        let streams = build_signal_streams(&watcher_conn, false).await;
        tokio::spawn(async move {
            watch_signals(watch_shared, streams).await;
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

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[derive(Default)]
    struct MenuState {
        about_shown: bool,
        events: Vec<(i32, String)>,
    }

    #[derive(Default)]
    struct SniState {
        menu_path: String,
    }

    struct MockItem {
        state: Arc<Mutex<SniState>>,
    }
    #[interface(name = "org.kde.StatusNotifierItem")]
    impl MockItem {
        #[zbus(property)]
        fn id(&self) -> String {
            "mock".into()
        }
        #[zbus(property)]
        fn title(&self) -> String {
            "Mock".into()
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "Active".into()
        }
        #[zbus(property)]
        fn menu(&self) -> zbus::zvariant::OwnedObjectPath {
            let path = self.state.lock().unwrap().menu_path.clone();
            let path = if usable_menu_path(&path) {
                path
            } else {
                "/NO_DBUSMENU".to_string()
            };
            zbus::zvariant::ObjectPath::try_from(path.as_str())
                .unwrap()
                .into()
        }
    }

    struct MockMenu {
        state: Arc<Mutex<MenuState>>,
        label: Option<&'static str>,
    }

    type MockLayoutReply = (u32, (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>));

    #[interface(name = "com.canonical.dbusmenu")]
    impl MockMenu {
        fn get_layout(&self, _parent: i32, _depth: i32, _names: Vec<String>) -> MockLayoutReply {
            let mut root_props: HashMap<String, OwnedValue> = HashMap::new();
            root_props.insert(
                "children-display".into(),
                OwnedValue::try_from(Value::from("submenu")).unwrap(),
            );
            let mut child_props: HashMap<String, OwnedValue> = HashMap::new();
            let label = match self.label {
                Some(label) => label,
                None if self.state.lock().unwrap().about_shown => "Start updated",
                None => "Start",
            };
            child_props.insert(
                "label".into(),
                OwnedValue::try_from(Value::from(label)).unwrap(),
            );
            child_props.insert("enabled".into(), true.into());
            child_props.insert(
                "toggle-type".into(),
                OwnedValue::try_from(Value::from("checkmark")).unwrap(),
            );
            child_props.insert("toggle-state".into(), 1i32.into());
            child_props.insert(
                "icon-name".into(),
                OwnedValue::try_from(Value::from("emblem")).unwrap(),
            );
            let child = (2i32, child_props, Vec::<OwnedValue>::new());
            let child_value = OwnedValue::try_from(Value::new(child)).unwrap();
            let mut sep_props: HashMap<String, OwnedValue> = HashMap::new();
            sep_props.insert(
                "type".into(),
                OwnedValue::try_from(Value::from("separator")).unwrap(),
            );
            let sep = (3i32, sep_props, Vec::<OwnedValue>::new());
            let sep_value = OwnedValue::try_from(Value::new(sep)).unwrap();
            (1u32, (0i32, root_props, vec![child_value, sep_value]))
        }

        fn about_to_show(&self, _id: i32) -> bool {
            self.state.lock().unwrap().about_shown = true;
            false
        }

        fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
            self.state.lock().unwrap().events.push((id, event_id));
        }
    }

    pub(super) struct Reap(std::process::Child);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    pub(super) async fn throwaway_bus() -> (String, Reap) {
        use std::io::BufRead as _;
        let mut daemon = std::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("dbus-daemon");
        let mut stdout = std::io::BufReader::new(daemon.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        (line.trim().to_string(), Reap(daemon))
    }

    #[test]
    fn tray_calls_opt_into_concurrent_execution() {
        let daemon = Daemon::new_shared();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-concurrency-test"),
        ));
        register_tray_calls(&daemon, &shared);
        for method in [
            "tray.activate",
            "tray.secondaryActivate",
            "tray.contextMenu",
            "tray.scroll",
            "tray.menuEvent",
            "tray.aboutToShow",
        ] {
            assert_eq!(
                daemon.calls.order(method),
                crate::topics::CallOrder::Concurrent,
                "{method} must not serialize connection-ordered state calls"
            );
        }
    }

    #[test]
    fn tray_pin_state_is_shared_and_published_in_frame() {
        let shared = TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-pin-test"),
        );
        assert_eq!(
            shared.frame_value(),
            serde_json::json!({"items": [], "pinned": []})
        );
        assert!(shared.set_pin(":1.2/StatusNotifierItem", true));
        assert!(
            !shared.set_pin(":1.2/StatusNotifierItem", true),
            "pinning twice is idempotent"
        );
        assert!(shared.set_pin(":1.3/StatusNotifierItem", true));
        assert_eq!(
            shared.frame_value()["pinned"],
            serde_json::json!([":1.2/StatusNotifierItem", ":1.3/StatusNotifierItem"])
        );
        assert!(shared.set_pin(":1.2/StatusNotifierItem", false));
        assert!(!shared.set_pin(":1.2/StatusNotifierItem", false));
        assert!(!shared.set_pin("", true));
        assert_eq!(
            shared.pinned_list(),
            vec![":1.3/StatusNotifierItem".to_string()]
        );
    }

    #[test]
    fn tray_pin_and_panel_calls_write_and_relay() {
        let daemon = Daemon::new_shared();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-panel-test"),
        ));
        register_tray_calls(&daemon, &shared);
        for method in ["tray.pin", "tray.panel"] {
            assert_eq!(
                daemon.calls.order(method),
                crate::topics::CallOrder::Concurrent,
                "{method} must opt into concurrent execution"
            );
        }
        let pin = daemon.calls.get("tray.pin").expect("tray.pin handler");
        pin(serde_json::json!({"service": "svc", "pinned": true})).unwrap();
        assert_eq!(shared.pinned_list(), vec!["svc".to_string()]);
        pin(serde_json::json!({"service": "svc", "pinned": false})).unwrap();
        assert!(shared.pinned_list().is_empty());
        let panel = daemon.calls.get("tray.panel").expect("tray.panel handler");
        panel(serde_json::json!({})).unwrap();
        assert!(
            daemon.topic("shell-surface").is_some(),
            "tray.panel must relay onto the shell-surface topic"
        );
    }

    #[test]
    fn usable_menu_path_rejects_missing_and_sentinel() {
        assert!(usable_menu_path("/MenuBar"));
        assert!(usable_menu_path("/org/ayatana/NotificationItem/steam/Menu"));
        assert!(!usable_menu_path(""));
        assert!(!usable_menu_path("/NO_DBUSMENU"));
        assert!(!usable_menu_path("relative/path"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tray_menu_layout_loads_about_to_show_refreshes_and_events_dispatch() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray menu regression test");
            return;
        }
        let (addr, _reap) = throwaway_bus().await;
        let state = Arc::new(Mutex::new(MenuState::default()));
        let sni = Arc::new(Mutex::new(SniState {
            menu_path: "/org/example/Menu".into(),
        }));
        let app_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(
                "/StatusNotifierItem",
                MockItem {
                    state: Arc::clone(&sni),
                },
            )
            .unwrap()
            .serve_at(
                "/org/example/Menu",
                MockMenu {
                    state: Arc::clone(&state),
                    label: None,
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let app_name = app_conn.unique_name().unwrap().as_str().to_string();

        let watcher_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-menu-test"),
        ));
        shared.install_connection(watcher_conn);
        let key = format!("{app_name}/StatusNotifierItem");
        shared.add_item(&key, &app_name).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let menu = loop {
            let found = shared
                .item_by_service(&key)
                .and_then(|it| it.inner.lock().unwrap().menu.clone());
            if found.is_some() {
                break found.unwrap();
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "tray menu was never populated from GetLayout"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(menu.children.len(), 2, "both menu rows parsed");
        assert_eq!(menu.children[0].label, "Start");
        assert!(menu.children[0].enabled);
        assert_eq!(menu.children[0].toggle_type, "checkmark");
        assert_eq!(menu.children[0].toggle_state, 1);
        assert_eq!(menu.children[0].icon_name, "emblem");
        assert_eq!(menu.children[1].menu_type, "separator");

        let item = shared.item_by_service(&key).unwrap();
        let view = item.view();
        assert_eq!(view["hasMenu"], true);
        assert_eq!(view["menuLoading"], false);
        assert_eq!(view["menu"]["children"][0]["label"], "Start");

        // AboutToShow refreshes the layout and publishes the new tree.
        shared.about_to_show(&key).expect("about_to_show");
        let menu = shared
            .item_by_service(&key)
            .unwrap()
            .inner
            .lock()
            .unwrap()
            .menu
            .clone()
            .unwrap();
        assert_eq!(menu.children[0].label, "Start updated");

        // Clicking a menu row forwards dbusmenu Event(id, "clicked", ...).
        shared.menu_event(&key, 2).expect("menu_event");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let got = state.lock().unwrap().events.clone();
            if !got.is_empty() {
                assert_eq!(got[0], (2, "clicked".to_string()));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "menu_event did not reach the dbusmenu"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    async fn wait_view(
        shared: &Arc<TrayShared>,
        key: &str,
        what: &str,
        check: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(item) = shared.item_by_service(key) {
                let view = item.view();
                if check(&view) {
                    return view;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for tray view: {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tray_menu_path_changes_via_properties_changed_and_new_menu() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray menu regression test");
            return;
        }
        let (addr, _reap) = throwaway_bus().await;
        let state = Arc::new(Mutex::new(MenuState::default()));
        let sni = Arc::new(Mutex::new(SniState {
            // Starts as the SNI spec "no menu" sentinel.
            menu_path: "/NO_DBUSMENU".into(),
        }));
        let app_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(
                "/StatusNotifierItem",
                MockItem {
                    state: Arc::clone(&sni),
                },
            )
            .unwrap()
            .serve_at(
                "/org/example/MenuA",
                MockMenu {
                    state: Arc::clone(&state),
                    label: Some("First"),
                },
            )
            .unwrap()
            .serve_at(
                "/org/example/MenuB",
                MockMenu {
                    state: Arc::clone(&state),
                    label: Some("Second"),
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let app_name = app_conn.unique_name().unwrap().as_str().to_string();
        let watcher_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-menu-test"),
        ));
        *shared.is_watcher.lock().unwrap() = true;
        shared.install_connection(watcher_conn.clone());
        let watch_shared = Arc::clone(&shared);
        let streams = build_signal_streams(&watcher_conn, false).await;
        tokio::spawn(async move {
            watch_signals(watch_shared, streams).await;
        });
        let key = format!("{app_name}/StatusNotifierItem");
        shared.add_item(&key, &app_name).await;

        let view = wait_view(&shared, &key, "sentinel item", |v| {
            v["title"] == "Mock" && v["hasMenu"] == false
        })
        .await;
        assert!(view.get("menu").is_none(), "sentinel must have no menu");
        assert!(view.get("menuLoading").is_none() || view["menuLoading"] == false);

        // A PropertiesChanged for Menu on an item that previously had no
        // usable path must be picked up and populate the menu.
        sni.lock().unwrap().menu_path = "/org/example/MenuA".into();
        let mut changed: HashMap<String, OwnedValue> = HashMap::new();
        changed.insert(
            "Menu".into(),
            OwnedValue::try_from(Value::from("/org/example/MenuA")).unwrap(),
        );
        app_conn
            .emit_signal(
                None::<&str>,
                "/StatusNotifierItem",
                PROPS_IFACE,
                "PropertiesChanged",
                &(ITEM_IFACE, changed, Vec::<String>::new()),
            )
            .await
            .unwrap();
        let view = wait_view(&shared, &key, "MenuA loaded", |v| {
            v["menu"]["children"][0]["label"] == "First"
        })
        .await;
        assert_eq!(view["hasMenu"], true);
        assert_eq!(view["menuLoading"], false);

        // Changing the Menu path and emitting only NewMenu must re-read the
        // Menu property (refresh_item), clear the old tree, and fetch MenuB.
        sni.lock().unwrap().menu_path = "/org/example/MenuB".into();
        app_conn
            .emit_signal(
                None::<&str>,
                "/StatusNotifierItem",
                ITEM_IFACE,
                "NewMenu",
                &(),
            )
            .await
            .unwrap();
        let view = wait_view(&shared, &key, "MenuB loaded after NewMenu", |v| {
            v["menu"]["children"][0]["label"] == "Second"
        })
        .await;
        assert_eq!(view["hasMenu"], true);
        assert_eq!(view["menuLoading"], false);

        // Dropping back to the sentinel clears hasMenu and the stale tree.
        sni.lock().unwrap().menu_path = "/NO_DBUSMENU".into();
        let mut changed: HashMap<String, OwnedValue> = HashMap::new();
        changed.insert(
            "Menu".into(),
            OwnedValue::try_from(Value::from("/NO_DBUSMENU")).unwrap(),
        );
        app_conn
            .emit_signal(
                None::<&str>,
                "/StatusNotifierItem",
                PROPS_IFACE,
                "PropertiesChanged",
                &(ITEM_IFACE, changed, Vec::<String>::new()),
            )
            .await
            .unwrap();
        let view = wait_view(&shared, &key, "menu cleared", |v| v["hasMenu"] == false).await;
        assert!(view.get("menu").is_none(), "sentinel must clear stale tree");
    }

    struct HangingMenu;

    #[interface(name = "com.canonical.dbusmenu")]
    impl HangingMenu {
        async fn get_layout(
            &self,
            _parent: i32,
            _depth: i32,
            _names: Vec<String>,
        ) -> MockLayoutReply {
            tokio::time::sleep(Duration::from_secs(30)).await;
            (1u32, (0i32, HashMap::new(), Vec::<OwnedValue>::new()))
        }

        async fn about_to_show(&self, _id: i32) -> bool {
            tokio::time::sleep(Duration::from_secs(30)).await;
            false
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tray_menu_timeout_reports_error_and_removed_item_does_not_hang() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray menu regression test");
            return;
        }
        let (addr, _reap) = throwaway_bus().await;
        let sni = Arc::new(Mutex::new(SniState {
            menu_path: "/NO_DBUSMENU".into(),
        }));
        let app_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(
                "/StatusNotifierItem",
                MockItem {
                    state: Arc::clone(&sni),
                },
            )
            .unwrap()
            .serve_at("/Hang", HangingMenu)
            .unwrap()
            .build()
            .await
            .unwrap();
        let app_name = app_conn.unique_name().unwrap().as_str().to_string();
        let watcher_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-menu-test"),
        ));
        shared.install_connection(watcher_conn);
        let key = format!("{app_name}/StatusNotifierItem");
        shared.add_item(&key, &app_name).await;
        wait_view(&shared, &key, "item registered", |v| {
            v["title"] == "Mock" && v["hasMenu"] == false
        })
        .await;
        let item = shared.item_by_service(&key).unwrap();
        {
            let mut inner = item.inner.lock().unwrap();
            inner.menu_path = "/Hang".into();
            inner.menu = None;
            inner.menu_loading = true;
            inner.menu_error = false;
            inner.menu_generation = inner.menu_generation.wrapping_add(1);
        }

        let started = std::time::Instant::now();
        shared
            .refresh_menu_with_timeout(&item, Duration::from_millis(60))
            .await;
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a hanging GetLayout must time out promptly"
        );
        let view = item.view();
        assert_eq!(view["hasMenu"], true);
        assert_eq!(view["menuLoading"], false, "must not stay Loading");
        assert_eq!(view["menuError"], true, "failure is surfaced");
        assert!(view.get("menu").is_none());

        let started = std::time::Instant::now();
        let err = shared
            .about_to_show_with_timeout(&key, Duration::from_millis(60), Duration::from_millis(60))
            .expect_err("hanging menu must return an error");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "aboutToShow must not block the bar: {err}"
        );
        let view = item.view();
        assert_eq!(view["menuLoading"], false);
        assert_eq!(view["menuError"], true);

        // An item disappearing mid-menu releases cleanly: pending debounced
        // work is dropped and calls fail immediately instead of hanging.
        shared.schedule_menu(Arc::clone(&item));
        shared.remove_key(&key);
        assert!(shared.service_list().is_empty());
        assert!(shared.about_to_show(&key).is_err());
        assert!(shared.menu_event(&key, 2).is_err());
        tokio::time::sleep(MENU_DEBOUNCE + Duration::from_millis(80)).await;
        assert!(
            shared.service_list().is_empty(),
            "in-flight menu refresh resurrected a removed tray item"
        );
    }

    struct TimedProps {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        first_started: Arc<tokio::sync::Notify>,
        delay: Duration,
        always_hang: bool,
    }

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl TimedProps {
        #[zbus(property)]
        fn id(&self) -> String {
            "mock".into()
        }
        #[zbus(property)]
        async fn title(&self) -> String {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if call == 1 || self.always_hang {
                self.first_started.notify_one();
                tokio::time::sleep(self.delay).await;
                return "Older".into();
            }
            "Newer".into()
        }
        #[zbus(property)]
        fn status(&self) -> String {
            "Active".into()
        }
        #[zbus(property)]
        fn menu(&self) -> zbus::zvariant::OwnedObjectPath {
            zbus::zvariant::ObjectPath::try_from("/NO_DBUSMENU")
                .expect("sentinel path")
                .into()
        }
    }

    async fn start_timed_item(
        delay: Duration,
        always_hang: bool,
    ) -> (
        Arc<TrayShared>,
        Arc<TrayItem>,
        String,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<tokio::sync::Notify>,
        zbus::Connection,
        Reap,
    ) {
        let (addr, reap) = throwaway_bus().await;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let first_started = Arc::new(tokio::sync::Notify::new());
        let app_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(
                "/StatusNotifierItem",
                TimedProps {
                    calls: Arc::clone(&calls),
                    first_started: Arc::clone(&first_started),
                    delay,
                    always_hang,
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let app_name = app_conn.unique_name().unwrap().as_str().to_string();
        let watcher_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-refresh-test"),
        ));
        shared.install_connection(watcher_conn);
        let key = format!("{app_name}/StatusNotifierItem");
        shared.add_item(&key, &app_name).await;
        let item = shared.item_by_service(&key).expect("item registered");
        (shared, item, key, calls, first_started, app_conn, reap)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_get_all_response_does_not_overwrite_a_newer_refresh() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray refresh regression test");
            return;
        }
        let (shared, item, _key, calls, first_started, _app_conn, _reap) =
            start_timed_item(Duration::from_millis(250), false).await;
        tokio::time::timeout(Duration::from_secs(2), first_started.notified())
            .await
            .expect("first GetAll started");

        // The newer refresh returns immediately with "Newer".
        shared.refresh_item(&item).await;
        assert_eq!(item.view()["title"], "Newer");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "expected two GetAll calls"
        );

        // Let the delayed first snapshot finish; its older properties must be
        // discarded instead of overwriting the newer state.
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert_eq!(
            item.view()["title"],
            "Newer",
            "stale GetAll overwrote newer tray properties"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hanging_get_all_is_bounded_and_removed_item_stays_gone() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray GetAll timeout test");
            return;
        }
        // A mock whose GetAll sleeps forever must not pin refresh_item beyond
        // ITEM_CALL_TIMEOUT (2 s); removing the item mid-flight must also not
        // resurrect it or hang the call.
        let (shared, item, key, calls, _started, _app_conn, _reap) =
            start_timed_item(Duration::from_secs(30), true).await;
        let started = std::time::Instant::now();
        let shared2 = Arc::clone(&shared);
        let item2 = Arc::clone(&item);
        let task = tokio::spawn(async move {
            shared2.refresh_item(&item2).await;
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        shared.remove_key(&key);
        assert!(shared.service_list().is_empty());
        tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .expect("hanging GetAll must be bounded")
            .expect("refresh task");
        assert!(
            started.elapsed() < ITEM_CALL_TIMEOUT + Duration::from_secs(1),
            "hanging GetAll must be bounded: {:?}",
            started.elapsed()
        );
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "refresh must have reached GetAll"
        );
        assert!(
            shared.service_list().is_empty(),
            "in-flight GetAll resurrected a removed tray item"
        );
    }

    struct SlowAboutMenu {
        calls: std::sync::atomic::AtomicUsize,
        started: Arc<tokio::sync::Notify>,
    }

    fn layout_with_label(label: &str) -> MockLayoutReply {
        let mut root_props: HashMap<String, OwnedValue> = HashMap::new();
        root_props.insert(
            "children-display".into(),
            OwnedValue::try_from(Value::from("submenu")).unwrap(),
        );
        let mut child_props: HashMap<String, OwnedValue> = HashMap::new();
        child_props.insert(
            "label".into(),
            OwnedValue::try_from(Value::from(label)).unwrap(),
        );
        child_props.insert("enabled".into(), true.into());
        let child = (2i32, child_props, Vec::<OwnedValue>::new());
        let child_value = OwnedValue::try_from(Value::new(child)).unwrap();
        (1u32, (0i32, root_props, vec![child_value]))
    }

    #[interface(name = "com.canonical.dbusmenu")]
    impl SlowAboutMenu {
        fn get_layout(&self, _parent: i32, _depth: i32, _names: Vec<String>) -> MockLayoutReply {
            let call = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let label = match call {
                1 => "Initial",
                2 => "Fresh",
                _ => "Stale",
            };
            layout_with_label(label)
        }

        async fn about_to_show(&self, _id: i32) -> bool {
            self.started.notify_one();
            tokio::time::sleep(Duration::from_millis(250)).await;
            false
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stale_about_to_show_result_does_not_overwrite_a_newer_fetch() {
        if std::env::var_os("PATH").is_none_or(|paths| {
            !std::env::split_paths(&paths).any(|d| d.join("dbus-daemon").is_file())
        }) {
            eprintln!("dbus-daemon not installed; skipping tray AboutToShow race test");
            return;
        }
        let (addr, _reap) = throwaway_bus().await;
        let started = Arc::new(tokio::sync::Notify::new());
        let sni = Arc::new(Mutex::new(SniState {
            menu_path: "/SlowAbout".into(),
        }));
        let app_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .serve_at(
                "/StatusNotifierItem",
                MockItem {
                    state: Arc::clone(&sni),
                },
            )
            .unwrap()
            .serve_at(
                "/SlowAbout",
                SlowAboutMenu {
                    calls: std::sync::atomic::AtomicUsize::new(0),
                    started: Arc::clone(&started),
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let app_name = app_conn.unique_name().unwrap().as_str().to_string();
        let watcher_conn = zbus::connection::Builder::address(addr.as_str())
            .unwrap()
            .build()
            .await
            .unwrap();
        let shared = Arc::new(TrayShared::new(
            Arc::new(StateTopic::new()),
            std::env::temp_dir().join("redku-tray-about-race-test"),
        ));
        shared.install_connection(watcher_conn);
        let key = format!("{app_name}/StatusNotifierItem");
        shared.add_item(&key, &app_name).await;
        wait_view(&shared, &key, "initial menu loaded", |v| {
            v["menu"]["children"][0]["label"] == "Initial"
        })
        .await;
        let item = shared.item_by_service(&key).unwrap();

        let shared2 = Arc::clone(&shared);
        let key2 = key.clone();
        let about = tokio::task::spawn_blocking(move || shared2.about_to_show(&key2));
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("AboutToShow started");

        // A direct refresh supersedes the in-flight AboutToShow fetch.
        shared.refresh_menu(&item).await;
        let view = item.view();
        assert_eq!(
            view["menu"]["children"][0]["label"], "Fresh",
            "newer GetLayout must apply"
        );

        // When the older AboutToShow fetch finishes it must be discarded.
        tokio::time::timeout(Duration::from_secs(2), about)
            .await
            .expect("AboutToShow task bounded")
            .expect("AboutToShow join")
            .expect("AboutToShow ok");
        assert_eq!(
            item.view()["menu"]["children"][0]["label"],
            "Fresh",
            "stale AboutToShow overwrote a newer menu tree"
        );
    }
}

#[cfg(test)]
#[path = "tray_watch_bench.rs"]
mod tray_watch_bench;
