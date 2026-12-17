//! Network topic + calls over NetworkManager D-Bus (network*.go).
//! Ported from Go `network.go`, `network_ethernet.go`, `network_ip.go`,
//! `network_vpn.go`. The trait seam (`NmOps`) mirrors Go's function-level
//! stubs: `ZbusNm` is the real client, tests use recording fakes.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::{json, Map, Value};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::Connection;

use crate::daemon::Daemon;
use crate::topics::StateTopic;

#[path = "network_ethernet.rs"]
pub(crate) mod network_ethernet;
#[path = "network_ip.rs"]
pub(crate) mod network_ip;
#[path = "network_vpn.rs"]
pub(crate) mod network_vpn;

pub const NM_BUS: &str = "org.freedesktop.NetworkManager";
pub const NM_PATH: &str = "/org/freedesktop/NetworkManager";
pub const NM_IFACE: &str = "org.freedesktop.NetworkManager";
pub const NM_SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
pub const NM_SETTINGS_IFACE: &str = "org.freedesktop.NetworkManager.Settings";
pub const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
pub const NM_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
pub const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";
pub const NM_ACTIVE_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
pub const NM_SETT_CONN_IFACE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
pub const NM_IP4_IFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
pub const NM_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
pub const NM_DEVICE_ETHERNET: u32 = 1;
pub const NM_DEVICE_WIFI: u32 = 2;
pub const NM_ACTIVE_ACTIVATING: u32 = 1;

pub type NmGroup = HashMap<String, OwnedValue>;
pub type NmSettings = HashMap<String, NmGroup>;

// ---------------------------------------------------------------------------
// sync->async bridge for call handlers (they are plain Fn)

fn spawn_and_recv<T>(
    handle: &tokio::runtime::Handle,
    fut: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String>
where
    T: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.recv().map_err(|_| "runtime stopped".to_string())?
}

pub fn block_on_with<T>(
    handle: &Option<tokio::runtime::Handle>,
    fut: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String>
where
    T: Send + 'static,
{
    if let Some(handle) = handle {
        if tokio::runtime::Handle::try_current().is_ok() {
            // Caller is on a runtime worker: blocking here parks the worker
            // and strands the spawned future in its local queue, so hop to
            // the blocking pool and spawn+recv from there.
            let (tx, rx) = std::sync::mpsc::channel();
            let inner = handle.clone();
            handle.spawn_blocking(move || {
                let _ = tx.send(spawn_and_recv(&inner, fut));
            });
            return rx.recv().map_err(|_| "runtime stopped".to_string())?;
        }
        return spawn_and_recv(handle, fut);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(fut)
}

/// Next Ok item of a zbus stream (futures-core re-export; no futures-util dep).
pub type BoxedMessageStream = std::pin::Pin<
    Box<dyn zbus::export::futures_core::Stream<Item = Result<zbus::Message, zbus::Error>> + Send>,
>;

pub async fn stream_next(stream: &mut BoxedMessageStream) -> Option<zbus::Message> {
    loop {
        let next = std::future::poll_fn(|cx| {
            use std::task::Poll;
            match stream.as_mut().poll_next(cx) {
                Poll::Ready(v) => Poll::Ready(v),
                Poll::Pending => Poll::Pending,
            }
        })
        .await;
        match next {
            Some(Ok(msg)) => return Some(msg),
            Some(Err(_)) => continue,
            None => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// variant helpers (matched on the Value enum; variant-wrapped values are
// unwrapped the way downcast does)

fn unbox<'a>(v: &'a zbus::zvariant::Value<'a>) -> &'a zbus::zvariant::Value<'a> {
    match v {
        zbus::zvariant::Value::Value(inner) => unbox(inner),
        other => other,
    }
}

pub fn variant_string(v: &OwnedValue) -> Option<String> {
    match unbox(v) {
        zbus::zvariant::Value::Str(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}
pub fn variant_bool(v: &OwnedValue) -> Option<bool> {
    match unbox(v) {
        zbus::zvariant::Value::Bool(b) => Some(*b),
        _ => None,
    }
}
pub fn variant_u32(v: &OwnedValue) -> Option<u32> {
    match unbox(v) {
        zbus::zvariant::Value::U32(n) => Some(*n),
        _ => None,
    }
}
pub fn variant_u8(v: &OwnedValue) -> Option<u8> {
    match unbox(v) {
        zbus::zvariant::Value::U8(n) => Some(*n),
        _ => None,
    }
}

pub fn variant_bytes(v: &OwnedValue) -> Option<Vec<u8>> {
    let zbus::zvariant::Value::Array(a) = unbox(v) else {
        return None;
    };
    let mut out = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        out.push(a.get::<u8>(i).ok().flatten()?);
    }
    Some(out)
}
pub fn variant_str_list(v: &OwnedValue) -> Option<Vec<String>> {
    let zbus::zvariant::Value::Array(a) = unbox(v) else {
        return None;
    };
    let mut out = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        out.push(a.get::<String>(i).ok().flatten()?);
    }
    Some(out)
}
pub fn variant_u32_list(v: &OwnedValue) -> Option<Vec<u32>> {
    let zbus::zvariant::Value::Array(a) = unbox(v) else {
        return None;
    };
    let mut out = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        out.push(a.get::<u32>(i).ok().flatten()?);
    }
    Some(out)
}
pub fn variant_path_list(v: &OwnedValue) -> Option<Vec<OwnedObjectPath>> {
    let zbus::zvariant::Value::Array(a) = unbox(v) else {
        return None;
    };
    let mut out = Vec::with_capacity(a.len());
    for i in 0..a.len() {
        let s = a.get::<String>(i).ok().flatten()?;
        out.push(OwnedObjectPath::try_from(s.as_str()).ok()?);
    }
    Some(out)
}
pub fn variant_path(v: &OwnedValue) -> Option<String> {
    match unbox(v) {
        zbus::zvariant::Value::ObjectPath(p) => Some(p.as_str().to_string()),
        _ => None,
    }
}
pub fn variant_dict_list(v: &OwnedValue) -> Option<Vec<NmGroup>> {
    match unbox(v) {
        zbus::zvariant::Value::Array(a) => {
            let mut out = Vec::with_capacity(a.len());
            for i in 0..a.len() {
                let item = a.get::<OwnedValue>(i).ok().flatten()?;
                match unbox(&item) {
                    zbus::zvariant::Value::Dict(d) => {
                        let mut group = NmGroup::new();
                        for (k, val) in d.iter() {
                            let key = match unbox(k) {
                                zbus::zvariant::Value::Str(s) => s.as_str().to_string(),
                                _ => return None,
                            };
                            let owned = OwnedValue::try_from(unbox(val).clone()).ok()?;
                            group.insert(key, owned);
                        }
                        out.push(group);
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}
pub fn variant_str_dict(v: &OwnedValue) -> Option<HashMap<String, String>> {
    match unbox(v) {
        zbus::zvariant::Value::Dict(d) => {
            let mut out = HashMap::new();
            for (k, val) in d.iter() {
                let (key, value) = match (unbox(k), unbox(val)) {
                    (zbus::zvariant::Value::Str(ks), zbus::zvariant::Value::Str(vs)) => {
                        (ks.as_str().to_string(), vs.as_str().to_string())
                    }
                    _ => return None,
                };
                out.insert(key, value);
            }
            Some(out)
        }
        _ => None,
    }
}
pub fn variant_dict(v: &OwnedValue) -> Option<HashMap<String, OwnedValue>> {
    match unbox(v) {
        zbus::zvariant::Value::Dict(d) => {
            let mut out = HashMap::new();
            for (k, val) in d.iter() {
                let key = match unbox(k) {
                    zbus::zvariant::Value::Str(s) => s.as_str().to_string(),
                    _ => return None,
                };
                out.insert(key, OwnedValue::try_from(unbox(val).clone()).ok()?);
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn variant_bytes_list(v: &OwnedValue) -> Option<Vec<Vec<u8>>> {
    match unbox(v) {
        zbus::zvariant::Value::Array(a) => {
            let mut out = Vec::with_capacity(a.len());
            for i in 0..a.len() {
                let inner = a.get::<OwnedValue>(i).ok().flatten()?;
                out.push(variant_bytes(&inner)?);
            }
            Some(out)
        }
        _ => None,
    }
}

pub fn ov_str(s: &str) -> OwnedValue {
    OwnedValue::from(zbus::zvariant::Str::from(s))
}
pub fn ov_bool(b: bool) -> OwnedValue {
    OwnedValue::from(b)
}
pub fn ov_u32(u: u32) -> OwnedValue {
    OwnedValue::from(u)
}
pub fn ov_str_list(v: Vec<String>) -> OwnedValue {
    OwnedValue::try_from(zbus::zvariant::Value::new(v)).expect("string list variant")
}
#[allow(dead_code)]
pub fn ov_path(p: &str) -> OwnedValue {
    let path = zbus::zvariant::ObjectPath::try_from(p).expect("object path");
    OwnedValue::from(path)
}

pub fn group_get<'a>(g: &'a NmGroup, key: &str) -> Option<&'a OwnedValue> {
    g.get(key)
}
pub fn group_str(g: &NmGroup, key: &str) -> String {
    g.get(key).and_then(variant_string).unwrap_or_default()
}
pub fn group_u32(g: &NmGroup, key: &str) -> u32 {
    g.get(key).and_then(variant_u32).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// low-level dbus helpers

pub async fn get_property(
    conn: &Connection,
    dest: &str,
    path: &str,
    prop: &str,
) -> Result<OwnedValue, String> {
    let (iface, member) = prop.rsplit_once('.').unwrap_or((prop, ""));
    let msg = conn
        .call_method(
            Some(dest),
            path,
            Some(NM_PROPS_IFACE),
            "Get",
            &(iface, member),
        )
        .await
        .map_err(err_str)?;
    msg.body().deserialize::<OwnedValue>().map_err(err_str)
}

pub async fn set_property(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    prop: &str,
    value: &OwnedValue,
) -> Result<(), String> {
    conn.call_method(
        Some(dest),
        path,
        Some(NM_PROPS_IFACE),
        "Set",
        &(iface, prop, value),
    )
    .await
    .map_err(err_str)?;
    Ok(())
}

pub async fn call_method<T, A>(
    conn: &Connection,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    args: &A,
) -> Result<T, String>
where
    T: DeserializeOwned + zbus::zvariant::Type,
    A: serde::Serialize + zbus::zvariant::Type,
{
    let msg = conn
        .call_method(Some(dest), path, Some(iface), member, args)
        .await
        .map_err(err_str)?;
    msg.body().deserialize::<T>().map_err(err_str)
}

fn err_str(e: zbus::Error) -> String {
    e.to_string()
}

pub(crate) fn power_match_rule(props_iface_only: bool) -> Result<zbus::MatchRule<'static>, String> {
    let b = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal);
    let b = b
        .path_namespace("/org/freedesktop/UPower")
        .map_err(|e| e.to_string())?;
    let b = if props_iface_only {
        b.interface(NM_PROPS_IFACE).map_err(|e| e.to_string())?
    } else {
        b
    };
    Ok(b.build())
}

/// UPower signal forwarder shared by the power watchers: spawns a task
/// copying (path, member) of every signal under the UPower namespace.
/// False when the system bus or match could not be established.
pub async fn spawn_upower_signal_stream(
    tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
) -> bool {
    let Ok(conn) = Connection::system().await else {
        return false;
    };
    let rule = match power_match_rule(true) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let rule2 = match power_match_rule(false) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let Ok(s1) = zbus::MessageStream::for_match_rule(rule, &conn, Some(16)).await else {
        return false;
    };
    let Ok(s2) = zbus::MessageStream::for_match_rule(rule2, &conn, Some(16)).await else {
        return false;
    };
    let mut s1: BoxedMessageStream = Box::pin(s1);
    let mut s2: BoxedMessageStream = Box::pin(s2);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                m = stream_next(&mut s1) => {
                    let Some(m) = m else { break };
                    let h = m.header();
                    let _ = tx.send((
                        h.path().map(|p| p.to_string()).unwrap_or_default(),
                        h.member().map(|x| format!("{}.{}", h.interface().map(|i| i.as_str()).unwrap_or(""), x.as_str())).unwrap_or_default(),
                    ));
                }
                m = stream_next(&mut s2) => {
                    let Some(m) = m else { break };
                    let h = m.header();
                    let member = h.member().map(|x| x.as_str().to_string()).unwrap_or_default();
                    if member == "DeviceAdded" || member == "DeviceRemoved" {
                        let _ = tx.send((
                            h.path().map(|p| p.to_string()).unwrap_or_default(),
                            format!("org.freedesktop.UPower.{member}"),
                        ));
                    }
                }
            }
        }
    });
    true
}

// ---------------------------------------------------------------------------
// NM domain types + pure helpers

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedConn {
    pub path: String,
    pub uuid: String,
    pub id: String,
    pub typ: String,
    pub ssid: String,
    pub mode: String,
    pub iface: String,
    pub autoconnect: bool,
    pub vpn_service: String,
}

#[derive(Clone, Debug, Default)]
pub struct ApInfo {
    pub ssid: String,
    pub strength: i64,
    pub security: String,
    pub bssid: String,
    pub frequency: i64,
    pub saved: bool,
    pub active: bool,
    pub autoconnect: bool,
}

#[derive(Clone, Debug, Default)]
pub struct VpnLive {
    pub connecting: bool,
    pub ip4: String,
}

#[derive(Clone, Debug)]
pub struct NetworkSnapshot {
    pub frame: Value,
    pub aps: HashMap<String, Value>,
    /// The physical link last published (kind|link|gateway), "" when
    /// no physical route is identifiable. A tunnel coming up or down
    /// leaves it alone.
    pub identity: String,
}

/// The comparable form of a physical link. An empty kind, or a link
/// with neither a name nor a gateway, cannot identify a network.
pub fn physical_identity_key(kind: &str, link: &str, gateway: &str) -> String {
    if kind.is_empty() || (link.is_empty() && gateway.is_empty()) {
        return String::new();
    }
    format!("{kind}|{link}|{gateway}")
}

pub fn connectivity_from_state(state: u32) -> &'static str {
    if state == 100 {
        "Connected"
    } else if (40..100).contains(&state) {
        "Connecting"
    } else {
        "Disconnected"
    }
}

pub fn device_rank(state: u32) -> i64 {
    match connectivity_from_state(state) {
        "Connected" => 3,
        "Connecting" => 2,
        _ if state == 30 => 1,
        _ => 0,
    }
}

pub fn preferred_device(devs: &[(String, u32)]) -> String {
    let mut best = String::new();
    let mut best_rank: i64 = -1;
    for (path, state) in devs {
        let r = device_rank(*state);
        if r > best_rank {
            best = path.clone();
            best_rank = r;
        }
    }
    best
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkConnection {
    pub kind: String,
    pub connectivity: String,
    pub online: bool,
}

pub fn network_manager_connectivity(c: u32) -> &'static str {
    match c {
        1 => "none",
        2 => "portal",
        3 => "limited",
        4 => "full",
        _ => "unknown",
    }
}

pub fn summarize_primary_connection(
    connectivity: u32,
    devices: &[(u32, u32)],
) -> NetworkConnection {
    let mut summary = NetworkConnection {
        connectivity: network_manager_connectivity(connectivity).to_string(),
        ..Default::default()
    };
    if connectivity != 4 {
        return summary;
    }
    for (typ, state) in devices {
        if *state != 100 {
            continue;
        }
        summary.online = true;
        summary.kind = if *typ == NM_DEVICE_WIFI {
            "wifi".to_string()
        } else {
            "ethernet".to_string()
        };
        break;
    }
    summary
}

pub fn decode_ssid(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_string()
}

pub fn band_for_frequency(mhz: i64) -> &'static str {
    match mhz {
        i64::MIN..=0 => "",
        1..=2499 => "2.4",
        2500..=5924 => "5",
        _ => "6",
    }
}

pub fn nm_band_for_frequency(mhz: i64) -> &'static str {
    match band_for_frequency(mhz) {
        "2.4" => "bg",
        "5" => "a",
        _ => "",
    }
}

pub fn ap_security(flags: u32, wpa: u32, rsn: u32) -> &'static str {
    const PRIVACY: u32 = 0x1;
    const KM_8021X: u32 = 0x200;
    const KM_SAE: u32 = 0x400;
    if rsn & KM_SAE != 0 || wpa & KM_SAE != 0 {
        "Wpa3"
    } else if rsn & KM_8021X != 0 || wpa & KM_8021X != 0 {
        "Enterprise"
    } else if rsn != 0 {
        "Wpa2"
    } else if wpa != 0 {
        "Wpa"
    } else if flags & PRIVACY != 0 {
        "Wep"
    } else {
        "None"
    }
}

pub fn key_mgmt_for_security(security: &str) -> &'static str {
    if security == "Wpa3" {
        "sae"
    } else {
        "wpa-psk"
    }
}

pub fn ap_frame(a: &ApInfo) -> Value {
    json!({
        "ssid": a.ssid,
        "strength": a.strength,
        "security": a.security,
        "bssid": a.bssid,
        "frequency": a.frequency,
        "band": band_for_frequency(a.frequency),
        "saved": a.saved,
        "active": a.active,
        "autoconnect": a.autoconnect,
    })
}

pub fn wifi_profiles<'a>(ssid: &str, saved: &'a [SavedConn]) -> Vec<&'a SavedConn> {
    saved
        .iter()
        .filter(|c| c.typ == "802-11-wireless" && c.ssid == ssid && c.mode != "ap")
        .collect()
}

pub fn ssid_saved(ssid: &str, saved: &[SavedConn]) -> bool {
    !wifi_profiles(ssid, saved).is_empty()
}

pub fn ssid_autoconnect(ssid: &str, saved: &[SavedConn]) -> bool {
    wifi_profiles(ssid, saved).iter().any(|c| c.autoconnect)
}

pub fn first_address(data: &[NmGroup]) -> String {
    for entry in data {
        if let Some(a) = group_get(entry, "address").and_then(variant_string) {
            if !a.is_empty() {
                return a;
            }
        }
    }
    String::new()
}

pub fn vpn_service_name(service: &str) -> String {
    match service.rfind('.') {
        Some(i) => service[i + 1..].to_string(),
        None => service.to_string(),
    }
}

pub fn is_vpn_profile(uuid: &str, saved: &[SavedConn]) -> bool {
    saved
        .iter()
        .find(|c| c.uuid == uuid)
        .map(|c| c.typ == "vpn" || c.typ == "wireguard")
        .unwrap_or(false)
}

pub fn vpn_profile_frames(saved: &[SavedConn], live: &HashMap<String, VpnLive>) -> Vec<Value> {
    let mut out = Vec::new();
    for c in saved {
        if c.typ != "vpn" {
            continue;
        }
        let l = live.get(&c.uuid);
        let active = l.is_some();
        out.push(json!({
            "uuid": c.uuid,
            "name": c.id,
            "service": vpn_service_name(&c.vpn_service),
            "active": active,
            "connecting": active && l.map(|x| x.connecting).unwrap_or(false),
            "ip4": l.map(|x| x.ip4.clone()).unwrap_or_default(),
            "autoconnect": c.autoconnect,
        }));
    }
    out
}

pub fn wireguard_tunnels(saved: &[SavedConn], active: &HashMap<String, String>) -> Vec<Value> {
    let mut out = Vec::new();
    for c in saved {
        if c.typ != "wireguard" {
            continue;
        }
        out.push(json!({
            "uuid": c.uuid,
            "name": c.id,
            "active": active.contains_key(&c.uuid),
            "autoconnect": c.autoconnect,
        }));
    }
    out
}

pub const CLOUDFLARE_DNS: [&str; 4] = [
    "1.1.1.1",
    "1.0.0.1",
    "2606:4700:4700::1111",
    "2606:4700:4700::1001",
];
pub const GOOGLE_DNS: [&str; 4] = [
    "8.8.8.8",
    "8.8.4.4",
    "2001:4860:4860::8888",
    "2001:4860:4860::8844",
];

pub fn dns_servers_for_selection(provider: &str, custom: &[String]) -> Result<Vec<String>, String> {
    match provider.trim().to_lowercase().as_str() {
        "dhcp" => Ok(Vec::new()),
        "cloudflare" => Ok(CLOUDFLARE_DNS.iter().map(|s| s.to_string()).collect()),
        "google" => Ok(GOOGLE_DNS.iter().map(|s| s.to_string()).collect()),
        "custom" => {
            let mut servers: Vec<String> = Vec::new();
            let mut seen: Vec<std::net::IpAddr> = Vec::new();
            for raw in custom {
                let addr: std::net::IpAddr = raw
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid DNS server {raw:?}"))?;
                let addr = match addr {
                    std::net::IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                        Some(v4) => std::net::IpAddr::V4(v4),
                        None => std::net::IpAddr::V6(v6),
                    },
                    v4 => v4,
                };
                if seen.contains(&addr) {
                    continue;
                }
                seen.push(addr);
                servers.push(addr.to_string());
            }
            if servers.is_empty() {
                return Err("enter at least one DNS server".to_string());
            }
            Ok(servers)
        }
        other => Err(format!("unknown DNS provider {other:?}")),
    }
}

pub fn dns_helper_args(provider: &str, custom: &[String]) -> Result<Vec<String>, String> {
    let normalized = provider.trim().to_lowercase();
    let servers = dns_servers_for_selection(&normalized, custom)?;
    let mut args = vec![normalized];
    args.extend(servers);
    Ok(args)
}

pub fn dns_provider_for_servers(servers: &[String]) -> String {
    if servers.is_empty() {
        return "dhcp".to_string();
    }
    let same = |want: &[&str]| {
        servers.len() == want.len() && want.iter().all(|w| servers.iter().any(|s| s == w))
    };
    if same(&CLOUDFLARE_DNS) {
        return "cloudflare".to_string();
    }
    if same(&GOOGLE_DNS) {
        return "google".to_string();
    }
    "custom".to_string()
}

pub const DNS_PACKAGED_HELPER: &str = "/usr/bin/redku-dns";

pub fn dns_helper_path_with(packaged: &Path, shell_dir: &str, exe_dir: &Path) -> PathBuf {
    if packaged.exists() {
        return packaged.to_path_buf();
    }
    if !shell_dir.is_empty() {
        return Path::new(shell_dir)
            .join("..")
            .join("..")
            .join("system")
            .join("hardware")
            .join("network")
            .join("redku-dns");
    }
    if !exe_dir.as_os_str().is_empty() {
        return exe_dir.join("redku-dns");
    }
    PathBuf::from("redku-dns")
}

pub fn dns_helper_path() -> PathBuf {
    let shell_dir = std::env::var("REDKU_SHELL_DIR").unwrap_or_default();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    dns_helper_path_with(Path::new(DNS_PACKAGED_HELPER), &shell_dir, &exe_dir)
}

pub fn activation_outcome(state: u32, read_err: bool) -> (bool, bool) {
    // (done, failed)
    if read_err || state == 4 {
        (true, true)
    } else if state == 2 {
        (true, false)
    } else {
        (false, false)
    }
}

pub const ERR_ACTIVATION_FAILED: &str = "could not connect (check the password)";

pub fn drop_legacy_addresses(s: &mut NmSettings) {
    for group in ["ipv4", "ipv6"] {
        if let Some(keys) = s.get_mut(group) {
            keys.remove("addresses");
            keys.remove("routes");
        }
    }
}

/// An 802.1X (WPA-Enterprise) join: the account username, the outer
/// EAP method and inner (phase 2) one, and the optional CA certificate
/// and server domain pinning the RADIUS server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EapConfig {
    pub identity: String,
    pub method: String,
    pub phase2: String,
    pub ca_cert: String,
    pub domain: String,
}

impl EapConfig {
    pub fn from_value(value: &Value) -> EapConfig {
        let get = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        EapConfig {
            identity: get("identity"),
            method: get("method"),
            phase2: get("phase2"),
            ca_cert: get("caCert"),
            domain: get("domain"),
        }
    }
}

pub const ERR_NEEDS_IDENTITY: &str = "this network needs a username: join it from Settings";

/// Builds the 802-1x block for an enterprise join. PEAP with MSCHAPv2
/// is the default (eduroam and most campus networks); only methods a
/// username and password can answer are accepted.
pub fn eap_settings(e: &EapConfig, password: &str) -> Result<NmGroup, String> {
    if e.identity.is_empty() {
        return Err(ERR_NEEDS_IDENTITY.to_string());
    }
    let method = if e.method.is_empty() {
        "peap"
    } else {
        e.method.as_str()
    };
    if method != "peap" && method != "ttls" {
        return Err(format!(
            "unsupported EAP method {method:?} (use peap or ttls)"
        ));
    }
    let phase2 = if e.phase2.is_empty() {
        "mschapv2"
    } else {
        e.phase2.as_str()
    };
    match phase2 {
        "mschapv2" | "mschap" | "pap" | "chap" | "gtc" | "md5" => {}
        other => return Err(format!("unsupported phase 2 method {other:?}")),
    }
    let mut block: NmGroup = HashMap::new();
    block.insert("eap".to_string(), ov_str_list(vec![method.to_string()]));
    block.insert("identity".to_string(), ov_str(&e.identity));
    block.insert("password".to_string(), ov_str(password));
    block.insert("phase2-auth".to_string(), ov_str(phase2));
    if !e.ca_cert.is_empty() {
        if !std::path::Path::new(&e.ca_cert).is_absolute() {
            return Err("CA certificate path must be absolute".to_string());
        }
        // NetworkManager takes a certificate path as a NUL-terminated file:// URI.
        let mut uri = format!("file://{}\0", e.ca_cert).into_bytes();
        uri.pop();
        uri.push(0);
        block.insert(
            "ca-cert".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::new(uri)).map_err(|err| err.to_string())?,
        );
    }
    if !e.domain.is_empty() {
        block.insert("domain-suffix-match".to_string(), ov_str(&e.domain));
    }
    Ok(block)
}

pub fn wifi_connect_settings(
    ssid: &str,
    password: &str,
    bssid: &str,
    ap: Option<&ApInfo>,
    hidden: bool,
    eap: Option<&EapConfig>,
) -> Result<NmSettings, String> {
    let mut wireless: NmGroup = HashMap::new();
    wireless.insert(
        "ssid".to_string(),
        OwnedValue::try_from(zbus::zvariant::Value::new(ssid.as_bytes().to_vec()))
            .expect("ssid variant"),
    );
    wireless.insert("mode".to_string(), ov_str("infrastructure"));
    if hidden {
        wireless.insert("hidden".to_string(), ov_bool(true));
    }
    if !bssid.is_empty() {
        if let Some(ap) = ap {
            let band = nm_band_for_frequency(ap.frequency);
            if !band.is_empty() {
                wireless.insert("band".to_string(), ov_str(band));
            }
        }
    }
    let mut connection: NmGroup = HashMap::new();
    connection.insert("id".to_string(), ov_str(ssid));
    connection.insert("type".to_string(), ov_str("802-11-wireless"));
    let mut settings: NmSettings = HashMap::new();
    settings.insert("connection".to_string(), connection);
    settings.insert("802-11-wireless".to_string(), wireless);
    if eap.is_none() && ap.is_some_and(|ap| ap.security == "Enterprise") {
        return Err(ERR_NEEDS_IDENTITY.to_string());
    }
    if let Some(eap) = eap {
        let block = eap_settings(eap, password)?;
        settings.insert("802-1x".to_string(), block);
        let mut sec: NmGroup = HashMap::new();
        sec.insert("key-mgmt".to_string(), ov_str("wpa-eap"));
        settings.insert("802-11-wireless-security".to_string(), sec);
        return Ok(settings);
    }
    if !password.is_empty() {
        let key_mgmt = match ap {
            Some(ap) => key_mgmt_for_security(&ap.security),
            None => "wpa-psk",
        };
        let mut sec: NmGroup = HashMap::new();
        sec.insert("key-mgmt".to_string(), ov_str(key_mgmt));
        sec.insert("psk".to_string(), ov_str(password));
        settings.insert("802-11-wireless-security".to_string(), sec);
    }
    Ok(settings)
}

/// AP strength patch (network.go applyAPSignalBurst). Signals carry the
/// parsed PropertiesChanged body.
pub struct ApSignal {
    pub path: String,
    pub iface: String,
    pub changed: HashMap<String, OwnedValue>,
    pub invalidated: Vec<String>,
    pub member: String,
}

pub fn apply_ap_signal_burst(snapshot: &mut NetworkSnapshot, sigs: &[ApSignal]) -> (bool, bool) {
    if sigs.is_empty() {
        return (false, false);
    }
    let mut changed = false;
    for sig in sigs {
        if sig.member != "PropertiesChanged"
            || !sig.path.starts_with(&format!("{NM_PATH}/AccessPoint/"))
            || sig.iface != NM_AP_IFACE
            || !sig.invalidated.is_empty()
            || !snapshot.aps.contains_key(&sig.path)
        {
            return (false, false);
        }
        for (name, variant) in &sig.changed {
            match name.as_str() {
                "LastSeen" => continue,
                "Strength" => {
                    let Some(strength) = variant_u8(variant) else {
                        return (false, false);
                    };
                    let value = strength as i64;
                    let ap = snapshot.aps.get_mut(&sig.path).unwrap();
                    if ap.get("strength").and_then(Value::as_i64) == Some(value) {
                        continue;
                    }
                    ap["strength"] = json!(value);
                    changed = true;
                    let is_active = ap.get("active").and_then(Value::as_bool).unwrap_or(false);
                    if is_active {
                        let Some(wifi) = snapshot
                            .frame
                            .get_mut("wifi")
                            .and_then(Value::as_object_mut)
                        else {
                            return (false, false);
                        };
                        wifi.insert("strength".to_string(), json!(value));
                    }
                }
                _ => return (false, false),
            }
        }
    }
    (true, changed)
}

// ---------------------------------------------------------------------------
// NmOps trait (Go function-level stubs become this seam)

#[zbus::export::async_trait::async_trait]
pub trait NmOps: Send + Sync {
    async fn snapshot(&self) -> Result<NetworkSnapshot, String>;
    async fn set_wireless_enabled(&self, enabled: bool) -> Result<(), String>;
    async fn wifi_scan(&self) -> Result<(), String>;
    async fn wifi_connect(
        &self,
        ssid: &str,
        password: &str,
        bssid: &str,
        hidden: bool,
        eap: Option<&EapConfig>,
    ) -> Result<(), String>;
    async fn wifi_disconnect(&self) -> Result<(), String>;
    async fn wifi_forget(&self, ssid: &str) -> Result<(), String>;
    async fn wifi_set_autoconnect(&self, ssid: &str, enabled: bool) -> Result<(), String>;
    async fn dns_set(&self, provider: &str, servers: &[String]) -> Result<(), String>;
    async fn wg_set_active(&self, uuid: &str, active: bool) -> Result<(), String>;
    async fn vpn_set_active(&self, uuid: &str, active: bool) -> Result<(), String>;
    async fn wg_delete(&self, uuid: &str) -> Result<(), String>;
    async fn wg_import(&self, path: &str) -> Result<String, String>;
    async fn ip_get(&self, uuid: &str) -> Result<network_ip::IpConfig, String>;
    async fn ip_set(&self, uuid: &str, cfg: &network_ip::IpConfig) -> Result<Value, String>;
    async fn ip_confirm(&self, uuid: &str) -> Result<(), String>;
    async fn ip_revert(&self, uuid: &str) -> Result<(), String>;
    async fn ethernet_connect(&self, device: &str, uuid: &str) -> Result<(), String>;
    async fn ethernet_disconnect(&self, device: &str) -> Result<(), String>;
    async fn ethernet_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String>;
    async fn vpn_get(&self, uuid: &str) -> Result<Value, String>;
    async fn vpn_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String>;
    async fn wg_edit(&self, args: &network_vpn::WgEditArgs) -> Result<Value, String>;
    async fn wg_export(&self, uuid: &str) -> Result<String, String>;
    async fn wg_replace(&self, uuid: &str, path: &str) -> Result<String, String>;
    /// The address NetworkManager itself checks for a portal.
    async fn connectivity_check_uri(&self) -> String {
        String::new()
    }
}

pub struct ZbusNm {
    conn: std::sync::Mutex<Option<Connection>>,
    pub(crate) ip: Arc<network_ip::IpEdits>,
    handle: Option<tokio::runtime::Handle>,
}

impl ZbusNm {
    pub fn new() -> ZbusNm {
        ZbusNm {
            conn: std::sync::Mutex::new(None),
            ip: Arc::new(network_ip::IpEdits::default()),
            handle: tokio::runtime::Handle::try_current().ok(),
        }
    }

    pub(crate) async fn connection(&self) -> Result<Connection, String> {
        if let Some(c) = self.conn.lock().unwrap().clone() {
            return Ok(c);
        }
        let c = Connection::system().await.map_err(err_str)?;
        *self.conn.lock().unwrap() = Some(c.clone());
        Ok(c)
    }

    pub(crate) async fn prop(&self, path: &str, iface_prop: &str) -> Result<OwnedValue, String> {
        let conn = self.connection().await?;
        get_property(&conn, NM_BUS, path, iface_prop).await
    }
    pub(crate) async fn bool_prop(&self, path: &str, iface_prop: &str) -> bool {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_bool(&v))
            .unwrap_or(false)
    }
    pub(crate) async fn uint_prop(&self, path: &str, iface_prop: &str) -> u32 {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_u32(&v))
            .unwrap_or(0)
    }
    pub(crate) async fn byte_prop(&self, path: &str, iface_prop: &str) -> u8 {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_u8(&v))
            .unwrap_or(0)
    }
    pub(crate) async fn string_prop(&self, path: &str, iface_prop: &str) -> String {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_string(&v))
            .unwrap_or_default()
    }
    pub(crate) async fn path_prop(&self, path: &str, iface_prop: &str) -> String {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_path(&v))
            .unwrap_or_default()
    }
    pub(crate) async fn path_slice_prop(&self, path: &str, iface_prop: &str) -> Vec<String> {
        self.prop(path, iface_prop)
            .await
            .ok()
            .and_then(|v| variant_path_list(&v))
            .map(|ps| ps.iter().map(|p| p.to_string()).collect())
            .unwrap_or_default()
    }

    pub(crate) async fn call_void(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        args: &(impl serde::Serialize + zbus::zvariant::Type),
    ) -> Result<(), String> {
        let conn = self.connection().await?;
        conn.call_method(Some(NM_BUS), path, Some(iface), member, args)
            .await
            .map_err(err_str)?;
        Ok(())
    }

    pub(crate) async fn call_paths(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        args: &(impl serde::Serialize + zbus::zvariant::Type),
    ) -> Result<Vec<String>, String> {
        let conn = self.connection().await?;
        let v: Vec<OwnedObjectPath> = call_method(&conn, NM_BUS, path, iface, member, args).await?;
        Ok(v.iter().map(|p| p.to_string()).collect())
    }

    pub(crate) async fn call_path(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        args: &(impl serde::Serialize + zbus::zvariant::Type),
    ) -> Result<String, String> {
        let conn = self.connection().await?;
        let v: OwnedObjectPath = call_method(&conn, NM_BUS, path, iface, member, args).await?;
        Ok(v.to_string())
    }

    pub(crate) async fn call_settings(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        args: &(impl serde::Serialize + zbus::zvariant::Type),
    ) -> Result<NmSettings, String> {
        let conn = self.connection().await?;
        call_method(&conn, NM_BUS, path, iface, member, args).await
    }

    pub(crate) async fn editable_settings(&self, conn_path: &str) -> Result<NmSettings, String> {
        let mut s = self
            .call_settings(conn_path, NM_SETT_CONN_IFACE, "GetSettings", &())
            .await?;
        drop_legacy_addresses(&mut s);
        Ok(s)
    }

    pub(crate) async fn update_autoconnect(
        &self,
        conn_path: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let mut s = self.editable_settings(conn_path).await?;
        let c = s.entry("connection".to_string()).or_default();
        c.insert("autoconnect".to_string(), ov_bool(enabled));
        self.call_void(conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
            .await
    }

    pub(crate) async fn update_password(
        &self,
        conn_path: &str,
        password: &str,
        key_mgmt: &str,
        eap: Option<&EapConfig>,
    ) -> Result<(), String> {
        let mut s = self.editable_settings(conn_path).await?;
        if let Some(eap) = eap {
            let block = eap_settings(eap, password)?;
            s.insert("802-1x".to_string(), block);
            let sec = s.entry("802-11-wireless-security".to_string()).or_default();
            sec.insert("key-mgmt".to_string(), ov_str("wpa-eap"));
            return self
                .call_void(conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
                .await;
        }
        // An 802.1X profile keeps its block; refreshing the account
        // password must not downgrade it to a PSK profile.
        let is_eap = s
            .get("802-11-wireless-security")
            .and_then(|sec| sec.get("key-mgmt"))
            .and_then(variant_string)
            .is_some_and(|km| km == "wpa-eap")
            && s.contains_key("802-1x");
        if is_eap {
            if let Some(block) = s.get_mut("802-1x") {
                block.insert("password".to_string(), ov_str(password));
            }
            return self
                .call_void(conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
                .await;
        }
        let sec = s.entry("802-11-wireless-security".to_string()).or_default();
        sec.entry("key-mgmt".to_string())
            .or_insert_with(|| ov_str(key_mgmt));
        sec.insert("psk".to_string(), ov_str(password));
        self.call_void(conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
            .await
    }

    pub(crate) async fn update_band(&self, conn_path: &str, band: &str) -> Result<(), String> {
        let mut s = self.editable_settings(conn_path).await?;
        let w = s.entry("802-11-wireless".to_string()).or_default();
        w.insert("band".to_string(), ov_str(band));
        self.call_void(conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
            .await
    }

    pub(crate) async fn saved_connections(&self) -> Vec<SavedConn> {
        let Ok(paths) = self
            .call_paths(NM_SETTINGS_PATH, NM_SETTINGS_IFACE, "ListConnections", &())
            .await
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in paths {
            let Ok(s) = self
                .call_settings(&p, NM_SETT_CONN_IFACE, "GetSettings", &())
                .await
            else {
                continue;
            };
            let mut c = SavedConn {
                path: p,
                autoconnect: true,
                ..Default::default()
            };
            if let Some(conn) = s.get("connection") {
                c.typ = group_str(conn, "type");
                c.id = group_str(conn, "id");
                c.uuid = group_str(conn, "uuid");
                c.iface = group_str(conn, "interface-name");
                if let Some(v) = conn.get("autoconnect") {
                    if let Some(b) = variant_bool(v) {
                        c.autoconnect = b;
                    }
                }
            }
            if let Some(w) = s.get("802-11-wireless") {
                if let Some(b) = w.get("ssid").and_then(variant_bytes) {
                    c.ssid = decode_ssid(&b);
                }
                c.mode = group_str(w, "mode");
            }
            if let Some(v) = s.get("vpn") {
                c.vpn_service = group_str(v, "service-type");
            }
            out.push(c);
        }
        out
    }

    pub(crate) async fn active_connections(&self) -> HashMap<String, String> {
        let paths = match self
            .prop(NM_PATH, &format!("{NM_IFACE}.ActiveConnections"))
            .await
        {
            Ok(v) => variant_path_list(&v)
                .map(|ps| ps.iter().map(|p| p.to_string()).collect::<Vec<_>>())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let mut m = HashMap::new();
        for p in paths {
            if let Ok(uv) = self.prop(&p, &format!("{NM_ACTIVE_IFACE}.Uuid")).await {
                if let Some(u) = variant_string(&uv) {
                    m.insert(u, p);
                }
            }
        }
        m
    }

    pub(crate) async fn device_of_type(&self, dev_type: u32) -> String {
        let Ok(paths) = self
            .call_paths(NM_PATH, NM_IFACE, "GetAllDevices", &())
            .await
        else {
            return String::new();
        };
        let mut devs: Vec<(String, u32)> = Vec::new();
        for p in paths {
            let t = self
                .uint_prop(&p, &format!("{NM_DEVICE_IFACE}.DeviceType"))
                .await;
            if t == dev_type {
                let state = self
                    .uint_prop(&p, &format!("{NM_DEVICE_IFACE}.State"))
                    .await;
                devs.push((p, state));
            }
        }
        preferred_device(&devs)
    }

    pub(crate) async fn ap_paths(&self, wifi_dev: &str) -> Vec<String> {
        self.call_paths(wifi_dev, NM_WIRELESS_IFACE, "GetAllAccessPoints", &())
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn ap_info(&self, ap: &str) -> Option<ApInfo> {
        let ssid_v = self.prop(ap, &format!("{NM_AP_IFACE}.Ssid")).await.ok()?;
        let bytes = variant_bytes(&ssid_v).unwrap_or_default();
        let ssid = decode_ssid(&bytes);
        if ssid.is_empty() {
            return None;
        }
        Some(ApInfo {
            ssid,
            strength: self.byte_prop(ap, &format!("{NM_AP_IFACE}.Strength")).await as i64,
            security: ap_security(
                self.uint_prop(ap, &format!("{NM_AP_IFACE}.Flags")).await,
                self.uint_prop(ap, &format!("{NM_AP_IFACE}.WpaFlags")).await,
                self.uint_prop(ap, &format!("{NM_AP_IFACE}.RsnFlags")).await,
            )
            .to_string(),
            bssid: self
                .string_prop(ap, &format!("{NM_AP_IFACE}.HwAddress"))
                .await,
            frequency: self
                .uint_prop(ap, &format!("{NM_AP_IFACE}.Frequency"))
                .await as i64,
            ..Default::default()
        })
    }

    pub(crate) async fn best_ap_for_ssid(
        &self,
        wifi_dev: &str,
        ssid: &str,
        bssid: &str,
    ) -> (String, Option<ApInfo>) {
        let mut best_path = "/".to_string();
        let mut best: Option<ApInfo> = None;
        for ap in self.ap_paths(wifi_dev).await {
            let Some(info) = self.ap_info(&ap).await else {
                continue;
            };
            if info.ssid != ssid {
                continue;
            }
            if !bssid.is_empty() {
                if info.bssid.eq_ignore_ascii_case(bssid) {
                    return (ap, Some(info));
                }
                continue;
            }
            if best
                .as_ref()
                .map(|b| info.strength > b.strength)
                .unwrap_or(true)
            {
                best_path = ap;
                best = Some(info);
            }
        }
        (best_path, best)
    }

    pub(crate) async fn wait_for_activation(&self, active: &str) -> Result<(), String> {
        if active.is_empty() || active == "/" {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err("connection timed out".to_string());
            }
            let res = self.prop(active, &format!("{NM_ACTIVE_IFACE}.State")).await;
            let (state, err) = match &res {
                Ok(v) => (variant_u32(v).unwrap_or(0), false),
                Err(_) => (0, true),
            };
            let (done, failed) = activation_outcome(state, err);
            if done {
                if failed {
                    return Err(ERR_ACTIVATION_FAILED.to_string());
                }
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub(crate) async fn conn_by_uuid(&self, uuid: &str) -> Result<String, String> {
        if uuid.is_empty() {
            return Err("empty uuid".to_string());
        }
        self.call_path(
            NM_SETTINGS_PATH,
            NM_SETTINGS_IFACE,
            "GetConnectionByUuid",
            &(uuid,),
        )
        .await
        .map_err(|_| format!("no saved connection {uuid}"))
    }

    pub(crate) async fn global_dns_servers(&self) -> Vec<String> {
        let Ok(v) = self
            .prop(NM_PATH, &format!("{NM_IFACE}.GlobalDnsConfiguration"))
            .await
        else {
            return Vec::new();
        };
        let Some(config) = variant_dict(&v) else {
            return Vec::new();
        };
        let Some(domains_v) = config.get("domains") else {
            return Vec::new();
        };
        let Some(domains) = variant_dict(domains_v) else {
            return Vec::new();
        };
        let Some(def) = domains.get("*") else {
            return Vec::new();
        };
        let Some(def_map) = variant_dict(def) else {
            return Vec::new();
        };
        def_map
            .get("servers")
            .and_then(variant_str_list)
            .unwrap_or_default()
    }

    pub(crate) async fn dns_frame(&self) -> Value {
        let servers = self.global_dns_servers().await;
        json!({
            "provider": dns_provider_for_servers(&servers),
            "servers": servers,
        })
    }

    pub(crate) async fn primary_connection(&self) -> NetworkConnection {
        let connectivity = self
            .uint_prop(NM_PATH, &format!("{NM_IFACE}.Connectivity"))
            .await;
        let primary = self
            .path_prop(NM_PATH, &format!("{NM_IFACE}.PrimaryConnection"))
            .await;
        if primary.is_empty() || primary == "/" {
            return summarize_primary_connection(connectivity, &[]);
        }
        let paths = self
            .path_slice_prop(&primary, &format!("{NM_ACTIVE_IFACE}.Devices"))
            .await;
        let mut devices = Vec::new();
        for p in paths {
            devices.push((
                self.uint_prop(&p, &format!("{NM_DEVICE_IFACE}.DeviceType"))
                    .await,
                self.uint_prop(&p, &format!("{NM_DEVICE_IFACE}.State"))
                    .await,
            ));
        }
        summarize_primary_connection(connectivity, &devices)
    }

    /// The default gateway from the device's IPv4 or IPv6 config.
    pub(crate) async fn gateway(&self, device: &str) -> String {
        for (prop, iface) in [
            ("Ip4Config", NM_IP4_IFACE),
            ("Ip6Config", "org.freedesktop.NetworkManager.IP6Config"),
        ] {
            let config = self
                .path_prop(device, &format!("{NM_DEVICE_IFACE}.{prop}"))
                .await;
            if config.is_empty() || config == "/" {
                continue;
            }
            let gw = self.string_prop(&config, &format!("{iface}.Gateway")).await;
            if !gw.is_empty() {
                return gw;
            }
        }
        String::new()
    }

    pub(crate) async fn vpn_live_state(
        &self,
        saved: &[SavedConn],
        active: &HashMap<String, String>,
    ) -> HashMap<String, VpnLive> {
        let mut out = HashMap::new();
        for c in saved {
            if c.typ != "vpn" {
                continue;
            }
            let Some(ac) = active.get(&c.uuid) else {
                continue;
            };
            let mut live = VpnLive {
                connecting: self
                    .uint_prop(ac, &format!("{NM_ACTIVE_IFACE}.State"))
                    .await
                    == NM_ACTIVE_ACTIVATING,
                ip4: String::new(),
            };
            let cfg = self
                .path_prop(ac, &format!("{NM_ACTIVE_IFACE}.Ip4Config"))
                .await;
            if !cfg.is_empty() && cfg != "/" {
                if let Ok(v) = self
                    .prop(&cfg, &format!("{NM_IP4_IFACE}.AddressData"))
                    .await
                {
                    if let Some(data) = variant_dict_list(&v) {
                        live.ip4 = first_address(&data);
                    }
                }
            }
            out.insert(c.uuid.clone(), live);
        }
        out
    }

    pub(crate) async fn snapshot_state(&self) -> NetworkSnapshot {
        let saved = self.saved_connections().await;
        let active = self.active_connections().await;

        let wifi_dev = self.device_of_type(NM_DEVICE_WIFI).await;
        let mut wifi = Map::new();
        wifi.insert("present".to_string(), json!(!wifi_dev.is_empty()));
        wifi.insert(
            "enabled".to_string(),
            json!(
                self.bool_prop(NM_PATH, &format!("{NM_IFACE}.WirelessEnabled"))
                    .await
            ),
        );
        wifi.insert("connectivity".to_string(), json!("Disconnected"));
        wifi.insert("ssid".to_string(), json!(""));
        wifi.insert("strength".to_string(), json!(0));
        let mut aps: Vec<Value> = Vec::new();
        let mut aps_by_path: HashMap<String, Value> = HashMap::new();
        if !wifi_dev.is_empty() {
            wifi.insert(
                "connectivity".to_string(),
                json!(connectivity_from_state(
                    self.uint_prop(&wifi_dev, &format!("{NM_DEVICE_IFACE}.State"))
                        .await
                )),
            );
            let active_ap = self
                .path_prop(&wifi_dev, &format!("{NM_WIRELESS_IFACE}.ActiveAccessPoint"))
                .await;
            for ap in self.ap_paths(&wifi_dev).await {
                let Some(mut info) = self.ap_info(&ap).await else {
                    continue;
                };
                info.active = ap == active_ap && active_ap != "/";
                info.saved = ssid_saved(&info.ssid, &saved);
                info.autoconnect = ssid_autoconnect(&info.ssid, &saved);
                if info.active {
                    wifi.insert("ssid".to_string(), json!(info.ssid));
                    wifi.insert("strength".to_string(), json!(info.strength));
                }
                let frame = ap_frame(&info);
                aps.push(frame.clone());
                aps_by_path.insert(ap, frame);
            }
        }

        let wired_dev = self.device_of_type(NM_DEVICE_ETHERNET).await;
        let mut wired = Map::new();
        wired.insert("present".to_string(), json!(!wired_dev.is_empty()));
        wired.insert("connectivity".to_string(), json!("Disconnected"));
        if !wired_dev.is_empty() {
            wired.insert(
                "connectivity".to_string(),
                json!(connectivity_from_state(
                    self.uint_prop(&wired_dev, &format!("{NM_DEVICE_IFACE}.State"))
                        .await
                )),
            );
        }

        let connection = self.primary_connection().await;
        // The primary route can be a VPN. Identify the physical link
        // from the same active devices that supply the wired and
        // Wi-Fi indicators.
        let identity = if connection.connectivity == "full" {
            if !wired_dev.is_empty() && wired["connectivity"] == "Connected" {
                let iface = self
                    .string_prop(&wired_dev, &format!("{NM_DEVICE_IFACE}.Interface"))
                    .await;
                let gateway = self.gateway(&wired_dev).await;
                physical_identity_key("ethernet", &iface, &gateway)
            } else if !wifi_dev.is_empty() && wifi["connectivity"] == "Connected" {
                let ssid = wifi["ssid"].as_str().unwrap_or_default().to_string();
                let gateway = self.gateway(&wifi_dev).await;
                physical_identity_key("wifi", &ssid, &gateway)
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let frame = json!({
            "wifi": Value::Object(wifi),
            "wired": Value::Object(wired),
            "connection": {
                "kind": connection.kind,
                "connectivity": connection.connectivity,
                "online": connection.online,
            },
            "accessPoints": aps,
            "wireguard": wireguard_tunnels(&saved, &active),
            "vpn": vpn_profile_frames(&saved, &self.vpn_live_state(&saved, &active).await),
            "dns": self.dns_frame().await,
            "ethernet": network_ethernet::ethernet_frames(&self.wired_devices().await),
            "ethernetProfiles": network_ethernet::ethernet_profile_frames(&saved, &active),
        });
        NetworkSnapshot {
            frame,
            aps: aps_by_path,
            identity,
        }
    }
}

pub fn find_imported_uuid(out: &str) -> Option<String> {
    // `([0-9a-f-]{36})` scanned by hand (no regex dep).
    let bytes = out.as_bytes();
    let mut i = 0;
    while i + 38 <= bytes.len() {
        if bytes[i] == b'(' {
            let cand = &out[i + 1..i + 37];
            if bytes[i + 37] == b')'
                && cand
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || b == b'-')
                && cand
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
            {
                return Some(cand.to_string());
            }
        }
        i += 1;
    }
    None
}

pub fn wg_import_file(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("empty path".to_string());
    }
    let out = std::process::Command::new("nmcli")
        .args(["connection", "import", "type", "wireguard", "file", path])
        .output()
        .map_err(|e| format!("wireguard import failed: {e}"))?;
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!("wireguard import failed: {}", text.trim()));
    }
    find_imported_uuid(&text)
        .ok_or_else(|| format!("wireguard import gave no profile: {}", text.trim()))
}

// ---------------------------------------------------------------------------
// NmOps for ZbusNm (network core methods; ip/ethernet/vpn in submodules)

#[zbus::export::async_trait::async_trait]
impl NmOps for ZbusNm {
    async fn snapshot(&self) -> Result<NetworkSnapshot, String> {
        Ok(self.snapshot_state().await)
    }

    async fn connectivity_check_uri(&self) -> String {
        self.string_prop(NM_PATH, &format!("{NM_IFACE}.ConnectivityCheckUri"))
            .await
    }

    async fn set_wireless_enabled(&self, enabled: bool) -> Result<(), String> {
        let conn = self.connection().await?;
        set_property(
            &conn,
            NM_BUS,
            NM_PATH,
            NM_IFACE,
            "WirelessEnabled",
            &ov_bool(enabled),
        )
        .await
    }

    async fn wifi_scan(&self) -> Result<(), String> {
        let dev = self.device_of_type(NM_DEVICE_WIFI).await;
        if dev.is_empty() {
            return Err("no wifi device".to_string());
        }
        self.call_void(&dev, NM_WIRELESS_IFACE, "RequestScan", &())
            .await
    }

    async fn wifi_connect(
        &self,
        ssid: &str,
        password: &str,
        bssid: &str,
        hidden: bool,
        eap: Option<&EapConfig>,
    ) -> Result<(), String> {
        if ssid.is_empty() {
            return Err("empty ssid".to_string());
        }
        let wifi_dev = self.device_of_type(NM_DEVICE_WIFI).await;
        if wifi_dev.is_empty() {
            return Err("no wifi device".to_string());
        }
        let (specific, ap) = self.best_ap_for_ssid(&wifi_dev, ssid, bssid).await;
        let (ap_sec, nm_band) = match &ap {
            Some(ap) => (
                ap.security.clone(),
                nm_band_for_frequency(ap.frequency).to_string(),
            ),
            None => (String::new(), String::new()),
        };
        let saved_now = self.saved_connections().await;
        let profiles = wifi_profiles(ssid, &saved_now);
        if !profiles.is_empty() {
            let c = profiles[0];
            if !password.is_empty() || eap.is_some() {
                self.update_password(&c.path, password, key_mgmt_for_security(&ap_sec), eap)
                    .await?;
            }
            if !bssid.is_empty() && !nm_band.is_empty() {
                self.update_band(&c.path, &nm_band).await?;
            }
            let active = self
                .call_path(
                    NM_PATH,
                    NM_IFACE,
                    "ActivateConnection",
                    &(c.path.clone(), wifi_dev.clone(), specific),
                )
                .await?;
            return self.wait_for_activation(&active).await;
        }
        let settings = wifi_connect_settings(ssid, password, bssid, ap.as_ref(), hidden, eap)?;
        let conn = self.connection().await?;
        let reply: (OwnedObjectPath, OwnedObjectPath) = call_method(
            &conn,
            NM_BUS,
            NM_PATH,
            NM_IFACE,
            "AddAndActivateConnection",
            &(settings, wifi_dev, specific),
        )
        .await?;
        let err = self.wait_for_activation(&reply.1.to_string()).await;
        if matches!(&err, Err(e) if e == ERR_ACTIVATION_FAILED) {
            let _ = self
                .call_void(&reply.0.to_string(), NM_SETT_CONN_IFACE, "Delete", &())
                .await;
        }
        err
    }

    async fn wifi_disconnect(&self) -> Result<(), String> {
        let dev = self.device_of_type(NM_DEVICE_WIFI).await;
        if dev.is_empty() {
            return Err("no wifi device".to_string());
        }
        self.call_void(&dev, NM_DEVICE_IFACE, "Disconnect", &())
            .await
    }

    async fn wifi_forget(&self, ssid: &str) -> Result<(), String> {
        if ssid.is_empty() {
            return Err("empty ssid".to_string());
        }
        let saved = self.saved_connections().await;
        let profiles = wifi_profiles(ssid, &saved);
        if profiles.is_empty() {
            return Err(format!("no saved network: {ssid}"));
        }
        let mut first: Option<String> = None;
        for c in profiles {
            if let Err(e) = self
                .call_void(&c.path, NM_SETT_CONN_IFACE, "Delete", &())
                .await
            {
                if first.is_none() {
                    first = Some(e);
                }
            }
        }
        match first {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    async fn wifi_set_autoconnect(&self, ssid: &str, enabled: bool) -> Result<(), String> {
        if ssid.is_empty() {
            return Err("empty ssid".to_string());
        }
        let saved = self.saved_connections().await;
        let profiles = wifi_profiles(ssid, &saved);
        if profiles.is_empty() {
            return Err(format!("no saved network: {ssid}"));
        }
        let mut first: Option<String> = None;
        for c in profiles {
            if let Err(e) = self.update_autoconnect(&c.path, enabled).await {
                if first.is_none() {
                    first = Some(e);
                }
            }
        }
        match first {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    async fn dns_set(&self, provider: &str, servers: &[String]) -> Result<(), String> {
        let args = dns_helper_args(provider, servers)?;
        let out = std::process::Command::new(dns_helper_path())
            .args(&args)
            .output()
            .map_err(|e| format!("DNS change failed: {e}"))?;
        if !out.status.success() {
            let mut msg = String::from_utf8_lossy(&out.stdout).to_string();
            msg.push_str(&String::from_utf8_lossy(&out.stderr));
            let msg = msg.trim();
            let msg = if msg.is_empty() {
                out.status.to_string()
            } else {
                msg.to_string()
            };
            return Err(format!("DNS change failed: {msg}"));
        }
        Ok(())
    }

    async fn wg_set_active(&self, uuid: &str, active: bool) -> Result<(), String> {
        if uuid.is_empty() {
            return Err("empty uuid".to_string());
        }
        if active {
            let conn_path = self.conn_by_uuid(uuid).await?;
            self.call_path(
                NM_PATH,
                NM_IFACE,
                "ActivateConnection",
                &(conn_path, "/".to_string(), "/".to_string()),
            )
            .await?;
            return Ok(());
        }
        let active_map = self.active_connections().await;
        if let Some(ac) = active_map.get(uuid) {
            return self
                .call_void(NM_PATH, NM_IFACE, "DeactivateConnection", &(ac.clone(),))
                .await;
        }
        Err(format!("tunnel not active: {uuid}"))
    }

    async fn vpn_set_active(&self, uuid: &str, active: bool) -> Result<(), String> {
        if uuid.is_empty() {
            return Err("empty uuid".to_string());
        }
        if !is_vpn_profile(uuid, &self.saved_connections().await) {
            return Err(format!("not a VPN profile: {uuid}"));
        }
        self.wg_set_active(uuid, active).await
    }

    async fn wg_delete(&self, uuid: &str) -> Result<(), String> {
        if uuid.is_empty() {
            return Err("empty uuid".to_string());
        }
        let conn_path = self.conn_by_uuid(uuid).await?;
        self.call_void(&conn_path, NM_SETT_CONN_IFACE, "Delete", &())
            .await
    }

    async fn wg_import(&self, path: &str) -> Result<String, String> {
        let uuid = wg_import_file(path)?;
        let conn_path = self.conn_by_uuid(&uuid).await?;
        self.update_autoconnect(&conn_path, false).await?;
        let active_map = self.active_connections().await;
        if let Some(ac) = active_map.get(&uuid) {
            self.call_void(NM_PATH, NM_IFACE, "DeactivateConnection", &(ac.clone(),))
                .await?;
        }
        Ok(uuid)
    }

    async fn ip_get(&self, uuid: &str) -> Result<network_ip::IpConfig, String> {
        network_ip::ip_get(self, uuid).await
    }
    async fn ip_set(&self, uuid: &str, cfg: &network_ip::IpConfig) -> Result<Value, String> {
        network_ip::ip_set(self, uuid, cfg).await
    }
    async fn ip_confirm(&self, uuid: &str) -> Result<(), String> {
        network_ip::ip_confirm(self, uuid)
    }
    async fn ip_revert(&self, uuid: &str) -> Result<(), String> {
        network_ip::ip_revert(self, uuid).await
    }
    async fn ethernet_connect(&self, device: &str, uuid: &str) -> Result<(), String> {
        network_ethernet::ethernet_connect(self, device, uuid).await
    }
    async fn ethernet_disconnect(&self, device: &str) -> Result<(), String> {
        network_ethernet::ethernet_disconnect(self, device).await
    }
    async fn ethernet_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String> {
        let saved = self.saved_connections().await;
        let c = network_ethernet::ethernet_profile(&saved, uuid)?;
        self.update_autoconnect(&c.path, autoconnect).await
    }
    async fn vpn_get(&self, uuid: &str) -> Result<Value, String> {
        network_vpn::vpn_get(self, uuid).await
    }
    async fn vpn_set_autoconnect(&self, uuid: &str, autoconnect: bool) -> Result<(), String> {
        let saved = self.saved_connections().await;
        let c = network_vpn::vpn_profile(&saved, uuid)?;
        self.update_autoconnect(&c.path, autoconnect).await
    }
    async fn wg_edit(&self, args: &network_vpn::WgEditArgs) -> Result<Value, String> {
        network_vpn::wg_edit(self, args).await
    }
    async fn wg_export(&self, uuid: &str) -> Result<String, String> {
        network_vpn::wg_export(self, uuid).await
    }
    async fn wg_replace(&self, uuid: &str, path: &str) -> Result<String, String> {
        network_vpn::wg_replace(self, uuid, path).await
    }
}

// ---------------------------------------------------------------------------
// watcher + register

/// Opens the sign-in page once per portal session: the wait ends
/// when the network lets the computer online or is left.
#[derive(Debug, Default)]
pub struct PortalWatch {
    waiting: bool,
}

impl PortalWatch {
    pub fn arrived(&mut self, connectivity: &str) -> bool {
        match connectivity {
            "portal" => {
                let first = !self.waiting;
                self.waiting = true;
                first
            }
            "full" | "none" => {
                self.waiting = false;
                false
            }
            _ => false,
        }
    }
}

/// The address NetworkManager checks, so the browser meets the same
/// redirect. Plain http only: a portal cannot answer for an https site.
pub fn portal_url(check_uri: &str) -> String {
    if check_uri.starts_with("http://") {
        check_uri.to_string()
    } else {
        "http://neverssl.com/".to_string()
    }
}

/// Opens the portal page in the default browser, detached.
pub fn spawn_open_portal(url: &str) {
    use std::os::unix::process::CommandExt as _;
    let mut cmd = std::process::Command::new("redku-host");
    cmd.args(["app", "--label", "browser", "--", "xdg-open", url])
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => {
            eprintln!("redku-shell: open portal page: {err}");
        }
    }
}

pub struct NetworkState {
    pub(crate) ops: Arc<dyn NmOps>,
    pub(crate) topic: Arc<StateTopic>,
    pub(crate) cache: std::sync::Mutex<Option<NetworkSnapshot>>,
    /// (identity, seen) of the last publish.
    identity: std::sync::Mutex<(String, bool)>,
    portal_watch: std::sync::Mutex<PortalWatch>,
    on_identity_change: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl NetworkState {
    pub fn new(ops: Arc<dyn NmOps>, topic: Arc<StateTopic>) -> NetworkState {
        NetworkState {
            ops,
            topic,
            cache: std::sync::Mutex::new(None),
            identity: std::sync::Mutex::new((String::new(), false)),
            portal_watch: std::sync::Mutex::new(PortalWatch::default()),
            on_identity_change: None,
        }
    }

    pub fn set_on_identity_change(&mut self, hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
        self.on_identity_change = hook;
    }

    pub async fn publish(&self) {
        if let Ok(snap) = self.ops.snapshot().await {
            let frame = snap.frame.clone();
            let identity = snap.identity.clone();
            *self.cache.lock().unwrap() = Some(snap);
            self.topic.publish_json(&frame);
            // The first publish only records the baseline, so a daemon
            // that starts with the network already up does not fire a
            // redundant re-detect on top of the weather poller's own
            // first fetch. A later empty-to-key transition does fire.
            let fire = {
                let mut slot = self.identity.lock().unwrap();
                let (prev, seen) = (slot.0.clone(), slot.1);
                *slot = (identity.clone(), true);
                seen && !identity.is_empty() && identity != prev
            };
            if fire {
                if let Some(hook) = &self.on_identity_change {
                    hook();
                }
            }
            let connectivity = frame
                .get("connection")
                .and_then(|c| c.get("connectivity"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if self.portal_watch.lock().unwrap().arrived(&connectivity) {
                let uri = self.ops.connectivity_check_uri().await;
                spawn_open_portal(&portal_url(&uri));
            }
        }
    }

    /// Opens the portal sign-in page on demand (`network.openPortal`).
    pub async fn open_portal(&self) {
        let uri = self.ops.connectivity_check_uri().await;
        spawn_open_portal(&portal_url(&uri));
    }
}

pub fn register(daemon: &Daemon) {
    let topic = daemon.register_topic("network");
    let ops: Arc<dyn NmOps> = Arc::new(ZbusNm::new());
    let handle = tokio::runtime::Handle::try_current().ok();
    let mut state = NetworkState::new(Arc::clone(&ops), topic.clone());
    state.set_on_identity_change(Some(std::sync::Arc::new(|| {
        crate::media::weather::weather_network_changed();
    })));
    let state = Arc::new(state);
    register_network_calls(daemon, Arc::clone(&ops), &handle, Some(Arc::clone(&state)));

    if let Some(handle) = handle.clone() {
        handle.spawn(async move {
            run_network_watcher(state).await;
        });
    }
}

fn register_network_calls(
    daemon: &Daemon,
    ops: Arc<dyn NmOps>,
    handle: &Option<tokio::runtime::Handle>,
    state_for_dns: Option<Arc<NetworkState>>,
) {
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wifiSetEnabled", move |args: Value| {
        let enabled = args
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.set_wireless_enabled(enabled).await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wifiScan", move |_args: Value| {
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wifi_scan().await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wifiConnect", move |args: Value| {
        let ssid = args
            .get("ssid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let password = args
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bssid = args
            .get("bssid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let hidden = args.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        let eap = args
            .get("enterprise")
            .filter(|v| !v.is_null())
            .map(EapConfig::from_value);
        let oo = Arc::clone(&o);
        block_on_with(&h, async move {
            oo.wifi_connect(&ssid, &password, &bssid, hidden, eap.as_ref())
                .await
        })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    if let Some(state) = state_for_dns.clone() {
        let h = handle.clone();
        daemon.register_call("network.openPortal", move |_args: Value| {
            let st = Arc::clone(&state);
            block_on_with(&h, async move {
                st.open_portal().await;
                Ok::<(), String>(())
            })?;
            Ok(json!({"ok": true}))
        });
    }
    daemon.register_call("network.wifiDisconnect", move |_args: Value| {
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wifi_disconnect().await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wifiForget", move |args: Value| {
        let ssid = args
            .get("ssid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wifi_forget(&ssid).await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wifiSetAutoconnect", move |args: Value| {
        let ssid = args
            .get("ssid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ac = args
            .get("autoconnect")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wifi_set_autoconnect(&ssid, ac).await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    let st = state_for_dns.clone();
    daemon.register_call("network.dnsSet", move |args: Value| {
        let provider = args
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let servers: Vec<String> = args
            .get("servers")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let target = st.clone();
        let oo = Arc::clone(&o);
        block_on_with(&h, async move {
            oo.dns_set(&provider, &servers).await?;
            if let Some(st) = &target {
                st.publish().await;
            }
            Ok(())
        })?;
        Ok(Value::Null)
    });
    for (method, active) in [("network.wgActivate", true), ("network.vpnActivate", true)] {
        let h = handle.clone();
        let o = Arc::clone(&ops);
        let is_wg = method.contains("wg");
        daemon.register_call(method, move |args: Value| {
            let uuid = args
                .get("uuid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let oo = Arc::clone(&o);
            block_on_with(&h, async move {
                if is_wg {
                    oo.wg_set_active(&uuid, active).await
                } else {
                    oo.vpn_set_active(&uuid, active).await
                }
            })?;
            Ok(Value::Null)
        });
    }
    for (method, active) in [
        ("network.wgDeactivate", false),
        ("network.vpnDeactivate", false),
    ] {
        let h = handle.clone();
        let o = Arc::clone(&ops);
        let is_wg = method.contains("wg");
        daemon.register_call(method, move |args: Value| {
            let uuid = args
                .get("uuid")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let oo = Arc::clone(&o);
            block_on_with(&h, async move {
                if is_wg {
                    oo.wg_set_active(&uuid, active).await
                } else {
                    oo.vpn_set_active(&uuid, active).await
                }
            })?;
            Ok(Value::Null)
        });
    }
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wgImport", move |args: Value| {
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wg_import(&path).await })?;
        Ok(Value::Null)
    });
    let h = handle.clone();
    let o = Arc::clone(&ops);
    daemon.register_call("network.wgDelete", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        block_on_with(&h, async move { oo.wg_delete(&uuid).await })?;
        Ok(Value::Null)
    });

    network_ip::register_ip_calls(daemon, &ops, handle);
    network_ethernet::register_ethernet_calls(daemon, &ops, handle);
    network_vpn::register_vpn_calls(daemon, &ops, handle);
}

async fn run_network_watcher(state: Arc<NetworkState>) {
    // Retry until the bus answers (Go logs and disables the feature when
    // there is no bus at startup; retrying is the recorded deviation).
    loop {
        let conn = match Connection::system().await {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        state.publish().await;
        let cache = state.cache.lock().unwrap().clone();
        match cache {
            Some(snap) => {
                watch_signals(state.clone(), conn, snap).await;
            }
            None => {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

async fn watch_signals(state: Arc<NetworkState>, conn: Connection, mut cache: NetworkSnapshot) {
    let topic = state.topic.clone();
    let ops = state.ops.clone();
    let rule = match zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path_namespace(NM_PATH)
    {
        Ok(b) => b.build(),
        Err(_) => return,
    };
    let Ok(stream) = zbus::MessageStream::for_match_rule(rule, &conn, Some(64)).await else {
        return;
    };
    let mut stream: BoxedMessageStream = Box::pin(stream);
    let mut pending: Vec<ApSignal> = Vec::new();
    let mut timer: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>> = None;
    loop {
        tokio::select! {
            msg = stream_next(&mut stream) => {
                let Some(msg) = msg else { return };
                if timer.is_none() {
                    timer = Some(Box::pin(tokio::time::sleep(Duration::from_millis(150))));
                }
                pending.push(parse_signal(&msg));
            }
            _ = async { match timer.as_mut() { Some(s) => s.await, None => std::future::pending().await } } => {
                timer = None;
                let burst = std::mem::take(&mut pending);
                let (handled, changed) = apply_ap_signal_burst(&mut cache, &parse_burst(&burst));
                if handled {
                    if changed {
                        let f = cache.frame.clone();
                        topic.publish_json(&f);
                    }
                } else {
                    if let Ok(snap) = ops.snapshot().await {
                        let f = snap.frame.clone();
                        cache = snap;
                        topic.publish_json(&f);
                    }
                }
            }
        }
    }
}

fn parse_burst(burst: &[ApSignal]) -> Vec<ApSignal> {
    burst
        .iter()
        .map(|s| ApSignal {
            path: s.path.clone(),
            iface: s.iface.clone(),
            changed: s.changed.clone(),
            invalidated: s.invalidated.clone(),
            member: s.member.clone(),
        })
        .collect()
}

fn parse_signal(msg: &zbus::Message) -> ApSignal {
    let h = msg.header();
    let path = h.path().map(|p| p.to_string()).unwrap_or_default();
    let member = h
        .member()
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    let (iface, changed, invalidated) =
        match msg
            .body()
            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
        {
            Ok((i, c, inv)) => (i, c, inv),
            Err(_) => (String::new(), HashMap::new(), Vec::new()),
        };
    ApSignal {
        path,
        iface,
        changed,
        invalidated,
        member,
    }
}

#[cfg(test)]
mod tests {
    use super::network_ethernet::WiredDevice;
    use super::network_ip::IpConfig;
    use super::*;
    use std::sync::Mutex as StdMutex;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn block_on_with_from_worker_completes() {
        let handle = tokio::runtime::Handle::current();
        let task =
            tokio::spawn(
                async move { block_on_with(&Some(handle), async { Ok::<i32, String>(42) }) },
            );
        let got = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("block_on_with deadlocked when called from a runtime worker")
            .expect("worker task panicked");
        assert_eq!(got, Ok(42));
    }

    #[test]
    fn portal_opens_once_per_sign_in() {
        let mut watch = PortalWatch::default();
        for (connectivity, want) in [
            ("none", false),
            ("limited", false),
            ("portal", true),
            ("portal", false),
            ("limited", false), // a failed check while signing in
            ("portal", false),
            ("full", false),
            ("portal", true), // the session ran out
            ("none", false),
            ("portal", true), // another network
        ] {
            assert_eq!(watch.arrived(connectivity), want, "{connectivity}");
        }
        assert_eq!(
            portal_url("http://ping.archlinux.org/nm-check.txt"),
            "http://ping.archlinux.org/nm-check.txt"
        );
        assert_eq!(
            portal_url("https://example.org/check"),
            "http://neverssl.com/"
        );
        assert_eq!(portal_url(""), "http://neverssl.com/");
    }

    #[test]
    fn physical_identity_key_cases() {
        assert_eq!(
            physical_identity_key("wifi", "Home", "192.168.1.1"),
            "wifi|Home|192.168.1.1"
        );
        assert_eq!(
            physical_identity_key("ethernet", "eth0", ""),
            "ethernet|eth0|"
        );
        assert_eq!(
            physical_identity_key("wifi", "", "10.0.0.1"),
            "wifi||10.0.0.1"
        );
        assert_eq!(physical_identity_key("", "Home", "192.168.1.1"), "");
        assert_eq!(physical_identity_key("wifi", "", ""), "");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn network_publish_fires_hook_only_on_identity_change() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct FlipOps {
            identity: StdMutex<String>,
        }
        #[zbus::export::async_trait::async_trait]
        impl NmOps for FlipOps {
            async fn snapshot(&self) -> Result<NetworkSnapshot, String> {
                Ok(NetworkSnapshot {
                    frame: json!({}),
                    aps: HashMap::new(),
                    identity: self.identity.lock().unwrap().clone(),
                })
            }
            async fn set_wireless_enabled(&self, _enabled: bool) -> Result<(), String> {
                Ok(())
            }
            async fn wifi_scan(&self) -> Result<(), String> {
                Ok(())
            }
            async fn wifi_connect(
                &self,
                _ssid: &str,
                _password: &str,
                _bssid: &str,
                _hidden: bool,
                _eap: Option<&EapConfig>,
            ) -> Result<(), String> {
                Ok(())
            }
            async fn wifi_disconnect(&self) -> Result<(), String> {
                Ok(())
            }
            async fn wifi_forget(&self, _ssid: &str) -> Result<(), String> {
                Ok(())
            }
            async fn wifi_set_autoconnect(
                &self,
                _ssid: &str,
                _enabled: bool,
            ) -> Result<(), String> {
                Ok(())
            }
            async fn dns_set(&self, _provider: &str, _servers: &[String]) -> Result<(), String> {
                Ok(())
            }
            async fn wg_set_active(&self, _uuid: &str, _active: bool) -> Result<(), String> {
                Ok(())
            }
            async fn vpn_set_active(&self, _uuid: &str, _active: bool) -> Result<(), String> {
                Ok(())
            }
            async fn wg_delete(&self, _uuid: &str) -> Result<(), String> {
                Ok(())
            }
            async fn wg_import(&self, _path: &str) -> Result<String, String> {
                Ok(String::new())
            }
            async fn ip_get(&self, _uuid: &str) -> Result<network_ip::IpConfig, String> {
                Ok(network_ip::IpConfig::default())
            }
            async fn ip_set(
                &self,
                _uuid: &str,
                _cfg: &network_ip::IpConfig,
            ) -> Result<Value, String> {
                Ok(json!({}))
            }
            async fn ip_confirm(&self, _uuid: &str) -> Result<(), String> {
                Ok(())
            }
            async fn ip_revert(&self, _uuid: &str) -> Result<(), String> {
                Ok(())
            }
            async fn ethernet_connect(&self, _device: &str, _uuid: &str) -> Result<(), String> {
                Ok(())
            }
            async fn ethernet_disconnect(&self, _device: &str) -> Result<(), String> {
                Ok(())
            }
            async fn ethernet_set_autoconnect(
                &self,
                _uuid: &str,
                _autoconnect: bool,
            ) -> Result<(), String> {
                Ok(())
            }
            async fn vpn_get(&self, _uuid: &str) -> Result<Value, String> {
                Ok(json!({}))
            }
            async fn vpn_set_autoconnect(
                &self,
                _uuid: &str,
                _autoconnect: bool,
            ) -> Result<(), String> {
                Ok(())
            }
            async fn wg_edit(&self, _args: &network_vpn::WgEditArgs) -> Result<Value, String> {
                Ok(json!({}))
            }
            async fn wg_export(&self, _uuid: &str) -> Result<String, String> {
                Ok(String::new())
            }
            async fn wg_replace(&self, _uuid: &str, _path: &str) -> Result<String, String> {
                Ok(String::new())
            }
        }
        let ops = Arc::new(FlipOps {
            identity: StdMutex::new("wifi|Home|192.168.1.1".to_string()),
        });
        let mut state = NetworkState::new(ops.clone(), Arc::new(StateTopic::new()));
        let fires = Arc::new(AtomicUsize::new(0));
        let counter = fires.clone();
        state.set_on_identity_change(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        // Baseline publish records without firing.
        state.publish().await;
        assert_eq!(fires.load(Ordering::SeqCst), 0);
        // Same identity again: no fire.
        state.publish().await;
        assert_eq!(fires.load(Ordering::SeqCst), 0);
        // Travel: new physical link fires once.
        *ops.identity.lock().unwrap() = "wifi|Cafe|10.0.0.1".to_string();
        state.publish().await;
        assert_eq!(fires.load(Ordering::SeqCst), 1);
        // Tunnel-only change (identity empty) never fires.
        *ops.identity.lock().unwrap() = String::new();
        state.publish().await;
        assert_eq!(fires.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn ap_security_cases() {
        const PRIVACY: u32 = 0x1;
        const PSK: u32 = 0x100;
        const KM8021X: u32 = 0x200;
        const SAE: u32 = 0x400;
        for (flags, wpa, rsn, want) in [
            (0, 0, 0, "None"),
            (PRIVACY, 0, 0, "Wep"),
            (PRIVACY, PSK, 0, "Wpa"),
            (PRIVACY, 0, PSK, "Wpa2"),
            (0x1, 392, 392, "Wpa2"),
            (PRIVACY, 0, SAE, "Wpa3"),
            (PRIVACY, SAE, 0, "Wpa3"),
            (PRIVACY, 0, KM8021X, "Enterprise"),
            (PRIVACY, 0, KM8021X | PSK, "Enterprise"),
        ] {
            assert_eq!(
                ap_security(flags, wpa, rsn),
                want,
                "({flags:#x},{wpa:#x},{rsn:#x})"
            );
        }
    }

    #[test]
    fn connectivity_cases() {
        for (state, want) in [
            (100, "Connected"),
            (40, "Connecting"),
            (60, "Connecting"),
            (90, "Connecting"),
            (30, "Disconnected"),
            (20, "Disconnected"),
            (0, "Disconnected"),
            (120, "Disconnected"),
        ] {
            assert_eq!(connectivity_from_state(state), want, "state {state}");
        }
    }

    #[test]
    fn preferred_device_cases() {
        let d = |p: &str, s: u32| (p.to_string(), s);
        assert_eq!(preferred_device(&[]), "");
        assert_eq!(preferred_device(&[d("/d/2", 20)]), "/d/2");
        assert_eq!(preferred_device(&[d("/d/2", 20), d("/d/3", 100)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 10), d("/d/3", 100)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 30), d("/d/3", 70)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 70), d("/d/3", 100)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 100), d("/d/3", 100)]), "/d/2");
        assert_eq!(preferred_device(&[d("/d/2", 20), d("/d/3", 30)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 120), d("/d/3", 30)]), "/d/3");
        assert_eq!(preferred_device(&[d("/d/2", 20), d("/d/3", 10)]), "/d/2");
    }

    #[test]
    fn summarize_primary_cases() {
        let full = 4u32;
        let got = summarize_primary_connection(full, &[(NM_DEVICE_ETHERNET, 100)]);
        assert_eq!(
            got,
            NetworkConnection {
                kind: "ethernet".into(),
                connectivity: "full".into(),
                online: true
            }
        );
        let got = summarize_primary_connection(full, &[(8, 100)]);
        assert_eq!(got.kind, "ethernet");
        assert!(got.online);
        let got = summarize_primary_connection(full, &[(NM_DEVICE_WIFI, 100)]);
        assert_eq!(got.kind, "wifi");
        let got = summarize_primary_connection(1, &[]);
        assert_eq!(got.connectivity, "none");
        assert!(!got.online);
        let got = summarize_primary_connection(full, &[(NM_DEVICE_ETHERNET, 20)]);
        assert_eq!(got.connectivity, "full");
        assert!(!got.online);
        let got = summarize_primary_connection(2, &[(NM_DEVICE_WIFI, 100)]);
        assert_eq!(got.connectivity, "portal");
        assert!(!got.online);
    }

    #[test]
    fn wifi_connect_settings_cases() {
        let wpa2 = ApInfo {
            security: "Wpa2".into(),
            frequency: 5240,
            ..Default::default()
        };
        let wpa3 = ApInfo {
            security: "Wpa3".into(),
            frequency: 5240,
            ..Default::default()
        };
        let check = |ssid: &str,
                     password: &str,
                     bssid: &str,
                     ap: Option<&ApInfo>,
                     hidden: bool,
                     want_sec: bool,
                     want_km: &str,
                     want_band: Option<&str>| {
            let s = wifi_connect_settings(ssid, password, bssid, ap, hidden, None).unwrap();
            let wireless = &s["802-11-wireless"];
            assert_eq!(variant_bytes(&wireless["ssid"]).unwrap(), ssid.as_bytes());
            assert_eq!(group_str(&s["connection"], "type"), "802-11-wireless");
            match want_band {
                Some(band) => assert_eq!(group_str(wireless, "band"), band),
                None => assert!(!wireless.contains_key("band"), "band key present"),
            }
            match s.get("802-11-wireless-security") {
                Some(sec) => {
                    assert!(want_sec);
                    assert_eq!(group_str(sec, "key-mgmt"), want_km);
                    assert_eq!(group_str(sec, "psk"), password);
                }
                None => assert!(!want_sec),
            }
            assert_eq!(
                wireless.get("hidden").and_then(variant_bool),
                if hidden { Some(true) } else { None }
            );
        };
        check("cafe", "", "", None, false, false, "", None);
        check(
            "home",
            "hunter2",
            "AA:BB:CC:DD:EE:FF",
            Some(&wpa2),
            false,
            true,
            "wpa-psk",
            Some("a"),
        );
        check(
            "secure",
            "hunter2",
            "AA:BB:CC:DD:EE:FF",
            Some(&wpa3),
            false,
            true,
            "sae",
            Some("a"),
        );
        check(
            "roam",
            "hunter2",
            "AA:BB:CC:DD:EE:FF",
            None,
            false,
            true,
            "wpa-psk",
            None,
        );
        check(
            "roam",
            "hunter2",
            "",
            Some(&wpa2),
            false,
            true,
            "wpa-psk",
            None,
        );
        check("secret", "", "", None, true, false, "", None);
        check("secret", "hunter2", "", None, true, true, "wpa-psk", None);
    }

    #[test]
    fn wifi_connect_enterprise_cases() {
        let enterprise_ap = ApInfo {
            security: "Enterprise".into(),
            frequency: 5240,
            ..Default::default()
        };
        // An Enterprise AP joined without a username is refused, never
        // saved as a broken passphrase profile.
        let err = wifi_connect_settings("eduroam", "pw", "", Some(&enterprise_ap), false, None)
            .unwrap_err();
        assert_eq!(err, ERR_NEEDS_IDENTITY);

        let eap = EapConfig {
            identity: "jared@uni.edu".to_string(),
            ..EapConfig::default()
        };
        let s = wifi_connect_settings("eduroam", "pw", "", Some(&enterprise_ap), false, Some(&eap))
            .unwrap();
        assert_eq!(
            group_str(&s["802-11-wireless-security"], "key-mgmt"),
            "wpa-eap"
        );
        let block = &s["802-1x"];
        assert_eq!(group_str(block, "identity"), "jared@uni.edu");
        assert_eq!(group_str(block, "password"), "pw");
        assert_eq!(group_str(block, "phase2-auth"), "mschapv2");
        assert!(!s["802-11-wireless-security"].contains_key("psk"));

        // eapSettings validation: identity, methods, phase2, CA path.
        assert_eq!(
            eap_settings(&EapConfig::default(), "pw").unwrap_err(),
            ERR_NEEDS_IDENTITY
        );
        let bad_method = EapConfig {
            identity: "u".to_string(),
            method: "tls".to_string(),
            ..EapConfig::default()
        };
        assert!(eap_settings(&bad_method, "pw")
            .unwrap_err()
            .contains("unsupported EAP method"));
        let bad_phase2 = EapConfig {
            phase2: "gtc-nope".to_string(),
            ..bad_method.clone()
        };
        let bad_phase2 = EapConfig {
            method: "ttls".to_string(),
            ..bad_phase2
        };
        assert!(eap_settings(&bad_phase2, "pw")
            .unwrap_err()
            .contains("unsupported phase 2"));
        let rel_ca = EapConfig {
            ca_cert: "ca.pem".to_string(),
            ..eap.clone()
        };
        assert!(eap_settings(&rel_ca, "pw")
            .unwrap_err()
            .contains("absolute"));
        let full = EapConfig {
            method: "ttls".to_string(),
            phase2: "pap".to_string(),
            ca_cert: "/etc/ca.pem".to_string(),
            domain: "uni.edu".to_string(),
            ..eap.clone()
        };
        let block = eap_settings(&full, "pw").unwrap();
        assert_eq!(group_str(&block, "phase2-auth"), "pap");
        assert_eq!(group_str(&block, "domain-suffix-match"), "uni.edu");
        let ca = variant_bytes(&block["ca-cert"]).unwrap();
        assert_eq!(ca, b"file:///etc/ca.pem\0");
    }

    #[test]
    fn band_and_nm_band_cases() {
        for (mhz, want) in [
            (0, ""),
            (2412, "2.4"),
            (2484, "2.4"),
            (2499, "2.4"),
            (2500, "5"),
            (5240, "5"),
            (5924, "5"),
            (5925, "6"),
            (5955, "6"),
            (7115, "6"),
        ] {
            assert_eq!(band_for_frequency(mhz), want, "{mhz}");
        }
        for (mhz, want) in [
            (0, ""),
            (2412, "bg"),
            (5240, "a"),
            (5924, "a"),
            (5955, ""),
            (7115, ""),
        ] {
            assert_eq!(nm_band_for_frequency(mhz), want, "{mhz}");
        }
    }

    #[test]
    fn activation_outcome_cases() {
        for (state, err, done, failed) in [
            (1, false, false, false),
            (0, false, false, false),
            (2, false, true, false),
            (3, false, false, false),
            (4, false, true, true),
            (0, true, true, true),
        ] {
            assert_eq!(
                activation_outcome(state, err),
                (done, failed),
                "({state},{err})"
            );
        }
    }

    #[test]
    fn key_mgmt_cases() {
        for (sec, want) in [
            ("Wpa3", "sae"),
            ("Wpa2", "wpa-psk"),
            ("Wpa", "wpa-psk"),
            ("None", "wpa-psk"),
            ("", "wpa-psk"),
        ] {
            assert_eq!(key_mgmt_for_security(sec), want, "{sec}");
        }
    }

    fn saved_conn(typ: &str, ssid: &str, mode: &str, autoconnect: bool) -> SavedConn {
        SavedConn {
            typ: typ.into(),
            ssid: ssid.into(),
            mode: mode.into(),
            autoconnect,
            ..Default::default()
        }
    }

    #[test]
    fn ssid_saved_and_autoconnect_cases() {
        let saved = vec![
            saved_conn("802-11-wireless", "home", "", true),
            saved_conn("802-11-wireless", "cafe", "", false),
            saved_conn("802-3-ethernet", "wired", "", true),
        ];
        assert!(ssid_saved("home", &saved));
        assert!(!ssid_saved("wired", &saved));
        assert!(ssid_autoconnect("home", &saved));
        assert!(!ssid_autoconnect("cafe", &saved));
        assert!(!ssid_autoconnect("wired", &saved));

        let mixed = vec![
            saved_conn("802-11-wireless", "home", "", false),
            saved_conn("802-11-wireless", "home", "", true),
        ];
        assert!(ssid_autoconnect("home", &mixed));
        let off = vec![
            saved_conn("802-11-wireless", "home", "", false),
            saved_conn("802-11-wireless", "home", "", false),
        ];
        assert!(!ssid_autoconnect("home", &off));
    }

    #[test]
    fn wifi_profiles_cases() {
        let mk = |path: &str, id: &str, ssid: &str, typ: &str, mode: &str| SavedConn {
            path: path.into(),
            id: id.into(),
            ssid: ssid.into(),
            typ: typ.into(),
            mode: mode.into(),
            autoconnect: true,
            ..Default::default()
        };
        let saved = vec![
            mk("/a", "home", "home", "802-11-wireless", ""),
            mk("/b", "home 1", "home", "802-11-wireless", ""),
            mk(
                "/c",
                "Imported",
                "home",
                "802-11-wireless",
                "infrastructure",
            ),
            mk("/d", "home hotspot", "home", "802-11-wireless", "ap"),
            mk("/e", "cafe", "cafe", "802-11-wireless", ""),
            mk("/f", "home", "home", "802-3-ethernet", ""),
        ];
        let got: Vec<String> = wifi_profiles("home", &saved)
            .iter()
            .map(|c| c.path.clone())
            .collect();
        assert_eq!(got, vec!["/a", "/b", "/c"]);
        assert!(wifi_profiles("unknown", &saved).is_empty());
        assert!(!ssid_saved(
            "guest",
            &[saved_conn("802-11-wireless", "guest", "ap", true)]
        ));
    }

    #[test]
    fn ap_frame_cases() {
        let f = ap_frame(&ApInfo {
            ssid: "M".into(),
            strength: 50,
            security: "Wpa2".into(),
            bssid: "D6:31:27:89:88:78".into(),
            frequency: 5280,
            saved: true,
            active: true,
            autoconnect: true,
        });
        for k in [
            "ssid",
            "strength",
            "security",
            "bssid",
            "frequency",
            "saved",
            "active",
            "autoconnect",
            "band",
        ] {
            assert!(f.get(k).is_some(), "missing {k}");
        }
        assert_eq!(f["ssid"], "M");
        assert_eq!(f["strength"], 50);
        assert_eq!(f["active"], true);
        assert_eq!(f["band"], "5");
    }

    fn test_snapshot() -> NetworkSnapshot {
        let ap = json!({"ssid": "M", "strength": 50, "active": true});
        NetworkSnapshot {
            frame: json!({"wifi": {"ssid": "M", "strength": 50}, "accessPoints": [ap.clone()]}),
            aps: HashMap::from([(format!("{NM_PATH}/AccessPoint/7"), ap)]),
            identity: String::new(),
        }
    }

    fn ap_signal(path: &str, changed: HashMap<String, OwnedValue>) -> ApSignal {
        ApSignal {
            path: path.to_string(),
            iface: NM_AP_IFACE.to_string(),
            changed,
            invalidated: Vec::new(),
            member: "PropertiesChanged".to_string(),
        }
    }

    #[test]
    fn ap_burst_strength_patch() {
        let path = format!("{NM_PATH}/AccessPoint/7");
        let mut snap = test_snapshot();
        let mut changed = HashMap::new();
        changed.insert("Strength".to_string(), OwnedValue::from(63u8));
        let (handled, did) = apply_ap_signal_burst(&mut snap, &[ap_signal(&path, changed.clone())]);
        assert!(handled && did);
        assert_eq!(snap.aps[&path]["strength"], 63);
        assert_eq!(snap.frame["wifi"]["strength"], 63);
        // LastSeen-only burst: handled, not changed.
        let mut seen = HashMap::new();
        seen.insert("LastSeen".to_string(), OwnedValue::from(123i32));
        let (handled, did) = apply_ap_signal_burst(&mut snap, &[ap_signal(&path, seen)]);
        assert!(handled && !did);
    }

    #[test]
    fn ap_burst_fallbacks() {
        let mut added = ap_signal(&format!("{NM_PATH}/Devices/2"), HashMap::new());
        added.member = "AccessPointAdded".to_string();
        assert!(!apply_ap_signal_burst(&mut test_snapshot(), &[added]).0);
        let unknown = format!("{NM_PATH}/AccessPoint/99");
        let mut ch = HashMap::new();
        ch.insert("Strength".to_string(), OwnedValue::from(40u8));
        assert!(!apply_ap_signal_burst(&mut test_snapshot(), &[ap_signal(&unknown, ch)]).0);
    }

    #[test]
    fn drop_legacy_addresses_cases() {
        let mut s: NmSettings = HashMap::new();
        let mut conn = NmGroup::new();
        conn.insert("id".into(), ov_str("M"));
        s.insert("connection".into(), conn);
        let mut ipv4 = NmGroup::new();
        ipv4.insert("method".into(), ov_str("manual"));
        ipv4.insert("addresses".into(), ov_str_list(vec!["x".into()]));
        ipv4.insert("routes".into(), ov_str_list(vec![]));
        ipv4.insert("address-data".into(), ov_str("keep"));
        s.insert("ipv4".into(), ipv4);
        let mut ipv6 = NmGroup::new();
        ipv6.insert("addresses".into(), ov_str_list(vec![]));
        ipv6.insert("routes".into(), ov_str_list(vec![]));
        s.insert("ipv6".into(), ipv6);
        drop_legacy_addresses(&mut s);
        for g in ["ipv4", "ipv6"] {
            assert!(!s[g].contains_key("addresses"), "{g}.addresses survived");
            assert!(!s[g].contains_key("routes"), "{g}.routes survived");
        }
        assert!(s["ipv4"].contains_key("address-data"));
        assert_eq!(group_str(&s["ipv4"], "method"), "manual");
    }

    #[test]
    fn dns_selection_cases() {
        assert_eq!(
            dns_servers_for_selection("dhcp", &[]).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            dns_servers_for_selection("cloudflare", &[]).unwrap().len(),
            4
        );
        assert_eq!(
            dns_servers_for_selection("google", &[]).unwrap()[0],
            "8.8.8.8"
        );
        assert_eq!(
            dns_servers_for_selection(
                "custom",
                &[
                    " 192.0.2.53 ".into(),
                    "2001:db8::53".into(),
                    "192.0.2.53".into()
                ]
            )
            .unwrap(),
            vec!["192.0.2.53", "2001:db8::53"]
        );
        assert!(dns_servers_for_selection("custom", &[]).is_err());
        assert!(dns_servers_for_selection("custom", &["dns.example.com".into()]).is_err());
        assert!(dns_servers_for_selection("quad9", &[]).is_err());
        assert_eq!(
            dns_helper_args("Custom", &["192.0.2.53".into(), "2001:db8::53".into()]).unwrap(),
            vec!["custom", "192.0.2.53", "2001:db8::53"]
        );
    }

    #[test]
    fn dns_provider_cases() {
        assert_eq!(dns_provider_for_servers(&[]), "dhcp");
        assert_eq!(
            dns_provider_for_servers(&[
                "2606:4700:4700::1001".into(),
                "1.0.0.1".into(),
                "2606:4700:4700::1111".into(),
                "1.1.1.1".into()
            ]),
            "cloudflare"
        );
        assert_eq!(
            dns_provider_for_servers(&GOOGLE_DNS.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
            "google"
        );
        assert_eq!(dns_provider_for_servers(&["1.1.1.1".into()]), "custom");
        assert_eq!(dns_provider_for_servers(&["192.0.2.53".into()]), "custom");
    }

    #[test]
    fn dns_helper_path_cases() {
        let dir = std::env::temp_dir().join(format!("redku-dns-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let absent = dir.join("absent-redku-dns");
        let exe_dir = Path::new("/some/bin");
        assert_eq!(
            dns_helper_path_with(&absent, "", exe_dir),
            exe_dir.join("redku-dns")
        );
        let pkg = dir.join("redku-dns");
        std::fs::write(&pkg, "#!/bin/sh\n").unwrap();
        assert_eq!(dns_helper_path_with(&pkg, "", exe_dir), pkg);
    }

    #[test]
    fn vpn_frames_and_service_cases() {
        let mk = |uuid: &str, id: &str, typ: &str, svc: &str| SavedConn {
            path: String::new(),
            uuid: uuid.into(),
            id: id.into(),
            typ: typ.into(),
            ssid: String::new(),
            mode: String::new(),
            iface: String::new(),
            autoconnect: false,
            vpn_service: svc.into(),
        };
        let w = mk("w", "home", "802-11-wireless", "");
        let a = mk(
            "a",
            "Office",
            "vpn",
            "org.freedesktop.NetworkManager.openvpn",
        );
        let g = mk("g", "wg0", "wireguard", "");
        let b = mk(
            "b",
            "Lab",
            "vpn",
            "org.freedesktop.NetworkManager.openconnect",
        );
        let saved = vec![w, a, g, b];
        let mut live = HashMap::new();
        live.insert(
            "b".to_string(),
            VpnLive {
                connecting: true,
                ip4: "10.8.0.6".into(),
            },
        );
        let got = vpn_profile_frames(&saved, &live);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["name"], "Office");
        assert_eq!(got[0]["service"], "openvpn");
        assert_eq!(got[0]["active"], false);
        assert_eq!(got[0]["ip4"], "");
        assert_eq!(got[1]["name"], "Lab");
        assert_eq!(got[1]["service"], "openconnect");
        assert_eq!(got[1]["active"], true);
        assert_eq!(got[1]["connecting"], true);
        assert_eq!(got[1]["ip4"], "10.8.0.6");
        assert!(vpn_profile_frames(&[], &HashMap::new()).is_empty());
        assert_eq!(
            vpn_service_name("org.freedesktop.NetworkManager.openvpn"),
            "openvpn"
        );
        assert_eq!(vpn_service_name("openvpn"), "openvpn");
        assert_eq!(vpn_service_name(""), "");
        assert!(is_vpn_profile("a", &saved));
        assert!(is_vpn_profile("g", &saved));
        assert!(!is_vpn_profile("w", &saved));
        assert!(!is_vpn_profile("missing", &saved));
    }

    #[test]
    fn first_address_cases() {
        let mut e1 = NmGroup::new();
        e1.insert("prefix".into(), ov_u32(24));
        let mut e2 = NmGroup::new();
        e2.insert("address".into(), ov_str("10.8.0.6"));
        e2.insert("prefix".into(), ov_u32(24));
        assert_eq!(first_address(&[e1, e2]), "10.8.0.6");
        assert_eq!(first_address(&[]), "");
    }

    #[test]
    fn imported_uuid_scan() {
        assert_eq!(
            find_imported_uuid("Connection 'x' (12345678-1234-1234-1234-123456789abc) added."),
            Some("12345678-1234-1234-1234-123456789abc".to_string())
        );
        assert!(find_imported_uuid("no uuid here").is_none());
        assert!(find_imported_uuid("(NOT-A-UUID)").is_none());
    }

    // --- handler-level fake test -------------------------------------------

    #[derive(Default)]
    struct FakeNm {
        calls: StdMutex<Vec<String>>,
    }

    impl FakeNm {
        fn rec(&self, s: String) {
            self.calls.lock().unwrap().push(s);
        }
    }

    #[zbus::export::async_trait::async_trait]
    impl NmOps for FakeNm {
        async fn snapshot(&self) -> Result<NetworkSnapshot, String> {
            self.rec("snapshot".into());
            Ok(NetworkSnapshot {
                frame: json!({"wifi": {}, "wired": {}, "connection": {}, "accessPoints": [], "wireguard": [], "vpn": [], "dns": {"provider": "dhcp", "servers": []}, "ethernet": [], "ethernetProfiles": []}),
                aps: HashMap::new(),
                identity: String::new(),
            })
        }
        async fn set_wireless_enabled(&self, enabled: bool) -> Result<(), String> {
            self.rec(format!("setWirelessEnabled:{enabled}"));
            Ok(())
        }
        async fn wifi_scan(&self) -> Result<(), String> {
            self.rec("wifiScan".into());
            Ok(())
        }
        async fn wifi_connect(
            &self,
            ssid: &str,
            _p: &str,
            _b: &str,
            _h: bool,
            _eap: Option<&EapConfig>,
        ) -> Result<(), String> {
            self.rec(format!("wifiConnect:{ssid}"));
            Ok(())
        }
        async fn wifi_disconnect(&self) -> Result<(), String> {
            self.rec("wifiDisconnect".into());
            Ok(())
        }
        async fn wifi_forget(&self, ssid: &str) -> Result<(), String> {
            self.rec(format!("wifiForget:{ssid}"));
            Ok(())
        }
        async fn wifi_set_autoconnect(&self, ssid: &str, ac: bool) -> Result<(), String> {
            self.rec(format!("wifiSetAutoconnect:{ssid}:{ac}"));
            Ok(())
        }
        async fn dns_set(&self, provider: &str, servers: &[String]) -> Result<(), String> {
            self.rec(format!("dnsSet:{provider}:{}", servers.len()));
            Ok(())
        }
        async fn wg_set_active(&self, uuid: &str, active: bool) -> Result<(), String> {
            self.rec(format!("wgSetActive:{uuid}:{active}"));
            Ok(())
        }
        async fn vpn_set_active(&self, uuid: &str, active: bool) -> Result<(), String> {
            self.rec(format!("vpnSetActive:{uuid}:{active}"));
            Ok(())
        }
        async fn wg_delete(&self, uuid: &str) -> Result<(), String> {
            self.rec(format!("wgDelete:{uuid}"));
            Ok(())
        }
        async fn wg_import(&self, path: &str) -> Result<String, String> {
            self.rec(format!("wgImport:{path}"));
            Ok("uuid-1".into())
        }
        async fn ip_get(&self, uuid: &str) -> Result<IpConfig, String> {
            self.rec(format!("ipGet:{uuid}"));
            Ok(IpConfig::default())
        }
        async fn ip_set(&self, uuid: &str, _c: &IpConfig) -> Result<Value, String> {
            self.rec(format!("ipSet:{uuid}"));
            Ok(json!({"revertSeconds": 20}))
        }
        async fn ip_confirm(&self, uuid: &str) -> Result<(), String> {
            self.rec(format!("ipConfirm:{uuid}"));
            Ok(())
        }
        async fn ip_revert(&self, uuid: &str) -> Result<(), String> {
            self.rec(format!("ipRevert:{uuid}"));
            Ok(())
        }
        async fn ethernet_connect(&self, d: &str, u: &str) -> Result<(), String> {
            self.rec(format!("ethernetConnect:{d}:{u}"));
            Ok(())
        }
        async fn ethernet_disconnect(&self, d: &str) -> Result<(), String> {
            self.rec(format!("ethernetDisconnect:{d}"));
            Ok(())
        }
        async fn ethernet_set_autoconnect(&self, u: &str, ac: bool) -> Result<(), String> {
            self.rec(format!("ethernetSetAutoconnect:{u}:{ac}"));
            Ok(())
        }
        async fn vpn_get(&self, uuid: &str) -> Result<Value, String> {
            self.rec(format!("vpnGet:{uuid}"));
            Ok(json!({"uuid": uuid}))
        }
        async fn vpn_set_autoconnect(&self, u: &str, ac: bool) -> Result<(), String> {
            self.rec(format!("vpnSetAutoconnect:{u}:{ac}"));
            Ok(())
        }
        async fn wg_edit(
            &self,
            a: &crate::network::network_vpn::WgEditArgs,
        ) -> Result<Value, String> {
            self.rec(format!("wgEdit:{}", a.uuid));
            Ok(json!({"applied": true}))
        }
        async fn wg_export(&self, uuid: &str) -> Result<String, String> {
            self.rec(format!("wgExport:{uuid}"));
            Ok("/tmp/x.conf".into())
        }
        async fn wg_replace(&self, uuid: &str, _p: &str) -> Result<String, String> {
            self.rec(format!("wgReplace:{uuid}"));
            Ok("new-uuid".into())
        }
    }

    #[test]
    fn handlers_dispatch_to_ops() {
        let daemon = Daemon::new();
        let fake = Arc::new(FakeNm::default());
        let ops: Arc<dyn NmOps> = fake.clone();
        let state = Arc::new(NetworkState::new(
            Arc::clone(&ops),
            Arc::new(StateTopic::new()),
        ));
        register_network_calls(&daemon, Arc::clone(&ops), &None, Some(state));
        let call = |m: &str, v: Value| daemon.calls.get(m).unwrap()(v).unwrap();
        call("network.wifiScan", json!({}));
        call(
            "network.wifiConnect",
            json!({"ssid": "home", "password": "pw", "bssid": "", "hidden": false}),
        );
        call("network.wifiSetEnabled", json!({"enabled": true}));
        call(
            "network.dnsSet",
            json!({"provider": "cloudflare", "servers": []}),
        );
        call("network.wgActivate", json!({"uuid": "u1"}));
        call("network.vpnDeactivate", json!({"uuid": "u2"}));
        call("network.ipGet", json!({"uuid": "u3"}));
        call(
            "network.ethernetConnect",
            json!({"device": "enp1s0", "uuid": ""}),
        );
        call("network.wgExport", json!({"uuid": "u4"}));
        let recorded = fake.calls.lock().unwrap().clone();
        assert!(recorded.contains(&"wifiScan".to_string()), "{recorded:?}");
        assert!(recorded.contains(&"wifiConnect:home".to_string()));
        assert!(recorded.contains(&"setWirelessEnabled:true".to_string()));
        assert!(recorded.contains(&"dnsSet:cloudflare:0".to_string()));
        // dnsSet republishes (snapshot) after a successful set, like Go.
        assert!(recorded.contains(&"snapshot".to_string()), "{recorded:?}");
        assert!(recorded.contains(&"wgSetActive:u1:true".to_string()));
        assert!(recorded.contains(&"vpnSetActive:u2:false".to_string()));
        assert!(recorded.contains(&"ipGet:u3".to_string()));
        assert!(recorded.contains(&"ethernetConnect:enp1s0:".to_string()));
        assert!(recorded.contains(&"wgExport:u4".to_string()));
    }

    #[test]
    fn wired_device_default_shape() {
        let d = WiredDevice::default();
        assert_eq!(d.state, 0);
    }
}
