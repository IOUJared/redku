//! WireGuard tunnels + VPN profiles (network_vpn.go).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use zbus::zvariant::OwnedValue;

use super::{
    group_str, group_u32, ov_bool, ov_str, ov_str_list, ov_u32, variant_dict_list,
    variant_str_dict, wg_import_file, NmGroup, NmOps, NmSettings, SavedConn, ZbusNm, NM_IFACE,
    NM_PATH, NM_SETT_CONN_IFACE,
};
use crate::daemon::Daemon;

pub const VPN_DATA_SHOWN: [&str; 6] = ["remote", "gateway", "port", "proto", "username", "user"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WgPeer {
    #[serde(rename = "publicKey", default)]
    pub public_key: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(rename = "allowedIps", default)]
    pub allowed_ips: Vec<String>,
    #[serde(default)]
    pub keepalive: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WgEditArgs {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "publicKey", default)]
    pub public_key: String,
    #[serde(default)]
    pub endpoint: String,
    #[serde(rename = "allowedIps", default)]
    pub allowed_ips: Vec<String>,
    #[serde(default)]
    pub keepalive: u32,
}

pub fn vpn_profile(saved: &[SavedConn], uuid: &str) -> Result<SavedConn, String> {
    if uuid.is_empty() {
        return Err("empty uuid".to_string());
    }
    for c in saved {
        if c.uuid == uuid {
            if c.typ != "wireguard" && c.typ != "vpn" {
                return Err(format!("not a VPN profile: {uuid}"));
            }
            return Ok(c.clone());
        }
    }
    Err(format!("no saved connection {uuid}"))
}

pub fn uint_of(v: Option<&OwnedValue>) -> u32 {
    v.and_then(super::variant_u32).unwrap_or(0)
}

pub fn vpn_shown_data(g: Option<&NmGroup>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(g) = g else { return out };
    let Some(data_v) = g.get("data") else {
        return out;
    };
    let Some(data) = variant_str_dict(data_v) else {
        return out;
    };
    for k in VPN_DATA_SHOWN {
        if let Some(v) = data.get(k) {
            if !v.is_empty() {
                out.insert(k.to_string(), json!(v));
            }
        }
    }
    out
}

pub fn wg_peers_from(g: Option<&NmGroup>) -> Vec<WgPeer> {
    let mut out = Vec::new();
    let Some(g) = g else { return out };
    let Some(peers_v) = g.get("peers") else {
        return out;
    };
    let Some(peers) = variant_dict_list(peers_v) else {
        return out;
    };
    for p in peers {
        let mut peer = WgPeer {
            public_key: group_str(&p, "public-key"),
            endpoint: group_str(&p, "endpoint"),
            allowed_ips: p
                .get("allowed-ips")
                .and_then(super::variant_str_list)
                .unwrap_or_default(),
            keepalive: uint_of(p.get("persistent-keepalive")),
        };
        if peer.allowed_ips.is_empty() {
            peer.allowed_ips = Vec::new();
        }
        out.push(peer);
    }
    out
}

fn valid_host_port(s: &str) -> bool {
    let Some(i) = s.rfind(':') else { return false };
    let Ok(port) = s[i + 1..].parse::<i64>() else {
        return false;
    };
    if !(1..=65535).contains(&port) {
        return false;
    }
    for label in s[..i].split('.') {
        if !valid_host_label(label) {
            return false;
        }
    }
    true
}

fn valid_host_label(label: &str) -> bool {
    if label.is_empty() || label.len() > 63 {
        return false;
    }
    let b = label.as_bytes();
    let alnum = |c: u8| c.is_ascii_alphanumeric();
    alnum(b[0]) && alnum(b[b.len() - 1]) && label.bytes().all(|c| alnum(c) || c == b'-')
}

fn parse_prefix(s: &str) -> Option<String> {
    let (addr_s, bits_s) = s.trim().split_once('/')?;
    let addr: IpAddr = addr_s.trim().parse().ok()?;
    let bits: u32 = bits_s.trim().parse().ok()?;
    let max = if addr.is_ipv4() { 32 } else { 128 };
    if bits > max {
        return None;
    }
    Some(format!("{addr}/{bits}"))
}

fn valid_addr_port(endpoint: &str) -> bool {
    // netip.ParseAddrPort equivalent for IP endpoints.
    let Some(rest) = endpoint.strip_prefix('[') else {
        // host:port without brackets: last colon separates port.
        let Some(i) = endpoint.rfind(':') else {
            return false;
        };
        let host = &endpoint[..i];
        if host.parse::<IpAddr>().is_ok() {
            return endpoint[i + 1..].parse::<u16>().is_ok();
        }
        return false;
    };
    let Some(end) = rest.find(']') else {
        return false;
    };
    let host = &rest[..end];
    if host.parse::<Ipv6Addr>().is_err() {
        return false;
    }
    let after = &rest[end + 1..];
    after
        .strip_prefix(':')
        .map(|p| p.parse::<u16>().is_ok())
        .unwrap_or(false)
}

pub fn apply_wg_edit(s: &mut NmSettings, a: &WgEditArgs) -> Result<(), String> {
    let name = a.name.trim();
    if name.is_empty() {
        return Err("the tunnel needs a name".to_string());
    }
    let endpoint = a.endpoint.trim();
    if !endpoint.is_empty() && !valid_addr_port(endpoint) && !valid_host_port(endpoint) {
        return Err("enter the endpoint as host:port, like vpn.example.com:51820".to_string());
    }
    let mut allowed: Vec<String> = Vec::new();
    for raw in &a.allowed_ips {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        match parse_prefix(raw) {
            Some(p) => allowed.push(p),
            None => {
                return Err(format!(
                    "invalid allowed IP {raw:?} (use 10.0.0.0/24 or 0.0.0.0/0)"
                ))
            }
        }
    }
    if allowed.is_empty() {
        return Err("the peer needs at least one allowed IP".to_string());
    }
    let Some(wg) = s.get_mut("wireguard") else {
        return Err("not a WireGuard tunnel".to_string());
    };
    let mut peers = wg
        .get("peers")
        .and_then(variant_dict_list)
        .unwrap_or_default();
    let mut found = false;
    for p in peers.iter_mut() {
        if group_str(p, "public-key") == a.public_key {
            if endpoint.is_empty() {
                p.remove("endpoint");
            } else {
                p.insert("endpoint".to_string(), ov_str(endpoint));
            }
            p.insert("allowed-ips".to_string(), ov_str_list(allowed.clone()));
            p.insert("persistent-keepalive".to_string(), ov_u32(a.keepalive));
            found = true;
        }
    }
    if !found {
        return Err("no peer with that public key".to_string());
    }
    wg.insert(
        "peers".to_string(),
        OwnedValue::try_from(zbus::zvariant::Value::new(peers)).expect("peers variant"),
    );
    let conn = s.entry("connection".to_string()).or_default();
    conn.insert("id".to_string(), ov_str(name));
    Ok(())
}

pub fn read_counter(iface: &str, name: &str) -> u64 {
    let path = format!("/sys/class/net/{iface}/statistics/{name}");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

pub fn wg_export_dir() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    if base.as_os_str().is_empty() {
        return std::path::PathBuf::new();
    }
    base.join("redku-wireguard")
}

pub fn wg_conf_text(s: &NmSettings, secrets: &NmGroup) -> Result<String, String> {
    let key = group_str(secrets, "private-key");
    if key.is_empty() {
        return Err("the tunnel has no private key stored".to_string());
    }
    let mut b = format!("[Interface]\nPrivateKey = {key}\n");
    let mut addrs: Vec<String> = Vec::new();
    let mut dns: Vec<String> = Vec::new();
    for family in ["ipv4", "ipv6"] {
        if let Some(g) = s.get(family) {
            if let Some(data_v) = g.get("address-data") {
                if let Some(data) = variant_dict_list(data_v) {
                    for a in &data {
                        let addr = group_str(a, "address");
                        let prefix = group_u32(a, "prefix");
                        if !addr.is_empty() {
                            addrs.push(format!("{addr}/{prefix}"));
                        }
                    }
                }
            }
            if family == "ipv4" {
                dns.extend(crate::network::network_ip::ipv4_from_settings(s.get("ipv4")).dns);
            } else if let Some(dns_v) = g.get("dns") {
                if let Some(raws) = super::variant_bytes_list(dns_v) {
                    for raw in raws {
                        let addr: Option<IpAddr> = match raw.len() {
                            4 => Some(IpAddr::V4(std::net::Ipv4Addr::from([
                                raw[0], raw[1], raw[2], raw[3],
                            ]))),
                            16 => {
                                let mut buf = [0u8; 16];
                                buf.copy_from_slice(&raw);
                                Some(IpAddr::V6(Ipv6Addr::from(buf)))
                            }
                            _ => None,
                        };
                        if let Some(a) = addr {
                            dns.push(a.to_string());
                        }
                    }
                }
            }
        }
    }
    if !addrs.is_empty() {
        b.push_str(&format!("Address = {}\n", addrs.join(", ")));
    }
    if !dns.is_empty() {
        b.push_str(&format!("DNS = {}\n", dns.join(", ")));
    }
    if let Some(wg) = s.get("wireguard") {
        let port = group_u32(wg, "listen-port");
        if port != 0 {
            b.push_str(&format!("ListenPort = {port}\n"));
        }
        let mtu = group_u32(wg, "mtu");
        if mtu != 0 {
            b.push_str(&format!("MTU = {mtu}\n"));
        }
    }
    let mut psks: HashMap<String, String> = HashMap::new();
    if let Some(peers_v) = secrets.get("peers") {
        if let Some(peers) = variant_dict_list(peers_v) {
            for p in &peers {
                let pubkey = group_str(p, "public-key");
                let psk = group_str(p, "preshared-key");
                if !pubkey.is_empty() && !psk.is_empty() {
                    psks.insert(pubkey, psk);
                }
            }
        }
    }
    for p in wg_peers_from(s.get("wireguard")) {
        b.push_str(&format!("\n[Peer]\nPublicKey = {}\n", p.public_key));
        if let Some(psk) = psks.get(&p.public_key) {
            b.push_str(&format!("PresharedKey = {psk}\n"));
        }
        if !p.allowed_ips.is_empty() {
            b.push_str(&format!("AllowedIPs = {}\n", p.allowed_ips.join(", ")));
        }
        if !p.endpoint.is_empty() {
            b.push_str(&format!("Endpoint = {}\n", p.endpoint));
        }
        if p.keepalive != 0 {
            b.push_str(&format!("PersistentKeepalive = {}\n", p.keepalive));
        }
    }
    Ok(b)
}

impl ZbusNm {
    pub(crate) async fn wg_secrets(&self, path: &str) -> Result<NmGroup, String> {
        let s = self
            .call_settings(path, NM_SETT_CONN_IFACE, "GetSecrets", &("wireguard",))
            .await
            .map_err(|e| format!("could not read the tunnel's keys: {e}"))?;
        Ok(s.get("wireguard").cloned().unwrap_or_default())
    }
}

pub(crate) async fn vpn_get(n: &ZbusNm, uuid: &str) -> Result<Value, String> {
    let saved = n.saved_connections().await;
    let c = vpn_profile(&saved, uuid)?;
    let s = n.editable_settings(&c.path).await?;
    let active = n.active_connections().await.contains_key(uuid);
    let mut out = Map::new();
    out.insert("uuid".to_string(), json!(uuid));
    out.insert("name".to_string(), json!(c.id));
    out.insert("type".to_string(), json!(c.typ));
    out.insert("autoconnect".to_string(), json!(c.autoconnect));
    out.insert("active".to_string(), json!(active));
    out.insert(
        "ip".to_string(),
        serde_json::to_value(crate::network::network_ip::ipv4_from_settings(
            s.get("ipv4"),
        ))
        .unwrap_or(Value::Null),
    );
    if c.typ == "vpn" {
        out.insert(
            "service".to_string(),
            json!(super::vpn_service_name(&c.vpn_service)),
        );
        out.insert(
            "data".to_string(),
            Value::Object(vpn_shown_data(s.get("vpn"))),
        );
        return Ok(Value::Object(out));
    }
    let iface = s
        .get("connection")
        .map(|g| group_str(g, "interface-name"))
        .unwrap_or_default();
    out.insert("interface".to_string(), json!(iface));
    out.insert(
        "listenPort".to_string(),
        json!(s
            .get("wireguard")
            .map(|g| group_u32(g, "listen-port"))
            .unwrap_or(0)),
    );
    out.insert(
        "peers".to_string(),
        serde_json::to_value(wg_peers_from(s.get("wireguard"))).unwrap_or(Value::Null),
    );
    if active && !iface.is_empty() {
        out.insert(
            "rxBytes".to_string(),
            json!(read_counter(&iface, "rx_bytes")),
        );
        out.insert(
            "txBytes".to_string(),
            json!(read_counter(&iface, "tx_bytes")),
        );
    }
    Ok(Value::Object(out))
}

pub(crate) async fn wg_edit(n: &ZbusNm, a: &WgEditArgs) -> Result<Value, String> {
    let saved = n.saved_connections().await;
    let c = vpn_profile(&saved, &a.uuid)?;
    if c.typ != "wireguard" {
        return Err("not a WireGuard tunnel".to_string());
    }
    let mut s = n.editable_settings(&c.path).await?;
    apply_wg_edit(&mut s, a)?;
    n.call_void(&c.path, NM_SETT_CONN_IFACE, "Update", &(s,))
        .await?;
    let dev = n.device_of_connection(&a.uuid).await;
    if dev.is_empty() {
        return Ok(json!({"applied": true}));
    }
    Ok(json!({"applied": n.reapply(&dev).await.is_ok()}))
}

pub(crate) async fn wg_export(n: &ZbusNm, uuid: &str) -> Result<String, String> {
    let saved = n.saved_connections().await;
    let c = vpn_profile(&saved, uuid)?;
    if c.typ != "wireguard" {
        return Err("not a WireGuard tunnel".to_string());
    }
    let s = n.editable_settings(&c.path).await?;
    let secrets = n.wg_secrets(&c.path).await?;
    let text = wg_conf_text(&s, &secrets)?;
    let mut iface = s
        .get("connection")
        .map(|g| group_str(g, "interface-name"))
        .unwrap_or_default();
    if iface.is_empty() {
        iface = "wg0".to_string();
    }
    let dir = wg_export_dir();
    if dir.as_os_str().is_empty() {
        return Err("no private runtime directory to write the tunnel's keys to".to_string());
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("{iface}.conf"));
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(path.to_string_lossy().to_string())
}

pub(crate) async fn wg_replace(n: &ZbusNm, uuid: &str, path: &str) -> Result<String, String> {
    let saved = n.saved_connections().await;
    let old = vpn_profile(&saved, uuid)?;
    if old.typ != "wireguard" {
        return Err("not a WireGuard tunnel".to_string());
    }
    if path.is_empty() {
        return Err("empty path".to_string());
    }
    let active_map = n.active_connections().await;
    let was_active = active_map.get(uuid).cloned();
    if let Some(ac) = &was_active {
        n.call_void(NM_PATH, NM_IFACE, "DeactivateConnection", &(ac.clone(),))
            .await?;
    }
    let new_uuid = match wg_import_file(path) {
        Ok(u) => u,
        Err(e) => {
            if was_active.is_some() {
                let _ = n
                    .call_path(
                        NM_PATH,
                        NM_IFACE,
                        "ActivateConnection",
                        &(old.path.clone(), "/".to_string(), "/".to_string()),
                    )
                    .await;
            }
            return Err(format!("the file was not loaded: {e}"));
        }
    };
    let fresh = n.conn_by_uuid(&new_uuid).await?;
    if was_active.is_none() {
        if let Some(ac) = n.active_connections().await.get(&new_uuid).cloned() {
            let _ = n
                .call_void(NM_PATH, NM_IFACE, "DeactivateConnection", &(ac,))
                .await;
        }
    }
    let mut s = n.editable_settings(&fresh).await?;
    s.entry("connection".to_string())
        .or_default()
        .insert("id".to_string(), ov_str(&old.id));
    s.entry("connection".to_string())
        .or_default()
        .insert("autoconnect".to_string(), ov_bool(old.autoconnect));
    n.call_void(&fresh, NM_SETT_CONN_IFACE, "Update", &(s,))
        .await?;
    n.call_void(&old.path, NM_SETT_CONN_IFACE, "Delete", &())
        .await?;
    let dir = wg_export_dir();
    if !dir.as_os_str().is_empty() {
        if let Some(parent) = std::path::Path::new(path).parent() {
            if parent == dir {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    Ok(new_uuid)
}

pub fn register_vpn_calls(
    daemon: &Daemon,
    ops: &Arc<dyn NmOps>,
    handle: &Option<tokio::runtime::Handle>,
) {
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.vpnGet", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.vpn_get(&uuid).await })
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.vpnSetAutoconnect", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let ac = args
            .get("autoconnect")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.vpn_set_autoconnect(&uuid, ac).await })?;
        Ok(Value::Null)
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.wgEdit", move |args: Value| {
        let parsed: WgEditArgs = serde_json::from_value(args).unwrap_or_default();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.wg_edit(&parsed).await })
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.wgExport", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move {
            let path = oo.wg_export(&uuid).await?;
            Ok(json!({"path": path}))
        })
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.wgReplace", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let path = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move {
            let new_uuid = oo.wg_replace(&uuid, &path).await?;
            Ok(json!({"uuid": new_uuid}))
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::ov_str;

    fn wg_settings() -> NmSettings {
        let mut conn = NmGroup::new();
        conn.insert("id".to_string(), ov_str("work"));
        conn.insert("interface-name".to_string(), ov_str("wg-work"));
        let mut peer = NmGroup::new();
        peer.insert("public-key".to_string(), ov_str("PEERKEY="));
        peer.insert("endpoint".to_string(), ov_str("vpn.example.com:51820"));
        peer.insert(
            "allowed-ips".to_string(),
            super::super::ov_str_list(vec!["10.0.0.0/24".to_string()]),
        );
        peer.insert("persistent-keepalive".to_string(), ov_u32(25));
        let mut wg = NmGroup::new();
        wg.insert("listen-port".to_string(), ov_u32(51820));
        wg.insert(
            "peers".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::new(vec![peer])).unwrap(),
        );
        let mut addr = NmGroup::new();
        addr.insert("address".to_string(), ov_str("10.0.0.2"));
        addr.insert("prefix".to_string(), ov_u32(32));
        let mut ipv4 = NmGroup::new();
        ipv4.insert("method".to_string(), ov_str("manual"));
        ipv4.insert(
            "address-data".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::new(vec![addr])).unwrap(),
        );
        ipv4.insert(
            "dns-data".to_string(),
            super::super::ov_str_list(vec!["10.0.0.1".to_string()]),
        );
        let mut s = NmSettings::new();
        s.insert("connection".to_string(), conn);
        s.insert("wireguard".to_string(), wg);
        s.insert("ipv4".to_string(), ipv4);
        s
    }

    #[test]
    fn vpn_profile_refusals() {
        let mk = |uuid: &str, typ: &str| SavedConn {
            uuid: uuid.into(),
            typ: typ.into(),
            ..Default::default()
        };
        let saved = vec![
            mk("w", "wireguard"),
            mk("v", "vpn"),
            mk("f", "802-11-wireless"),
            mk("e", "802-3-ethernet"),
        ];
        assert!(vpn_profile(&saved, "w").is_ok());
        assert!(vpn_profile(&saved, "v").is_ok());
        for (uuid, want) in [
            ("f", "not a VPN"),
            ("e", "not a VPN"),
            ("x", "no saved"),
            ("", "empty"),
        ] {
            let err = vpn_profile(&saved, uuid).unwrap_err();
            assert!(err.contains(want), "{uuid}: {err}");
        }
    }

    #[test]
    fn shown_data_filters_keys() {
        let mut data = HashMap::new();
        data.insert("remote".to_string(), "vpn.example.com".to_string());
        data.insert("username".to_string(), "me".to_string());
        data.insert("cert".to_string(), "/home/me/c.pem".to_string());
        let mut g = NmGroup::new();
        g.insert("data".to_string(), OwnedValue::from(data));
        let got = vpn_shown_data(Some(&g));
        assert_eq!(got.len(), 2);
        assert_eq!(got["remote"], "vpn.example.com");
        assert_eq!(got["username"], "me");
    }

    #[test]
    fn wg_peers_read_back() {
        let s = wg_settings();
        let got = wg_peers_from(s.get("wireguard"));
        assert_eq!(
            got,
            vec![WgPeer {
                public_key: "PEERKEY=".into(),
                endpoint: "vpn.example.com:51820".into(),
                allowed_ips: vec!["10.0.0.0/24".into()],
                keepalive: 25,
            }]
        );
        assert!(wg_peers_from(None).is_empty());
    }

    #[test]
    fn apply_wg_edit_cases() {
        let mut s = wg_settings();
        let a = WgEditArgs {
            name: " home ".into(),
            public_key: "PEERKEY=".into(),
            endpoint: "[2001:db8::1]:443".into(),
            allowed_ips: vec!["0.0.0.0/0".into(), " ::/0 ".into()],
            keepalive: 0,
            ..Default::default()
        };
        apply_wg_edit(&mut s, &a).unwrap();
        assert_eq!(group_str(&s["connection"], "id"), "home");
        let p = wg_peers_from(s.get("wireguard")).remove(0);
        assert_eq!(p.endpoint, "[2001:db8::1]:443");
        assert_eq!(p.allowed_ips.join(" "), "0.0.0.0/0 ::/0");
        assert_eq!(p.keepalive, 0);

        let mut s = wg_settings();
        let a2 = WgEditArgs {
            name: "w".into(),
            public_key: "PEERKEY=".into(),
            allowed_ips: vec!["10.0.0.0/24".into()],
            ..Default::default()
        };
        apply_wg_edit(&mut s, &a2).unwrap();
        let p = wg_peers_from(s.get("wireguard")).remove(0);
        assert_eq!(p.endpoint, "");
        assert!(s["wireguard"].contains_key("peers"));
    }

    #[test]
    fn apply_wg_edit_refusals() {
        let base = WgEditArgs {
            name: "w".into(),
            public_key: "PEERKEY=".into(),
            endpoint: "vpn.example.com:51820".into(),
            allowed_ips: vec!["10.0.0.0/24".into()],
            ..Default::default()
        };
        let check = |a: &WgEditArgs, want: &str| {
            let err = apply_wg_edit(&mut wg_settings(), a).unwrap_err();
            assert!(err.contains(want), "{err} must mention {want:?}");
        };
        let mut a = base.clone();
        a.name = " ".into();
        check(&a, "needs a name");
        let mut a = base.clone();
        a.endpoint = "vpn.example.com".into();
        check(&a, "host:port");
        let mut a = base.clone();
        a.endpoint = "bad host:51820".into();
        check(&a, "host:port");
        let mut a = base.clone();
        a.endpoint = "vpn.example.com:70000".into();
        check(&a, "host:port");
        let mut a = base.clone();
        a.allowed_ips = vec!["10.0.0.0".into()];
        check(&a, "invalid allowed IP");
        let mut a = base.clone();
        a.allowed_ips = vec![" ".into()];
        check(&a, "at least one");
        let mut a = base.clone();
        a.public_key = "OTHER=".into();
        check(&a, "no peer");
    }

    #[test]
    fn wg_conf_text_exact() {
        let mut secret_peer = NmGroup::new();
        secret_peer.insert("public-key".to_string(), ov_str("PEERKEY="));
        secret_peer.insert("preshared-key".to_string(), ov_str("PSK="));
        let mut secrets = NmGroup::new();
        secrets.insert("private-key".to_string(), ov_str("PRIVKEY="));
        secrets.insert(
            "peers".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::new(vec![secret_peer])).unwrap(),
        );
        let got = wg_conf_text(&wg_settings(), &secrets).unwrap();
        let want = "[Interface]\nPrivateKey = PRIVKEY=\nAddress = 10.0.0.2/32\nDNS = 10.0.0.1\nListenPort = 51820\n\n[Peer]\nPublicKey = PEERKEY=\nPresharedKey = PSK=\nAllowedIPs = 10.0.0.0/24\nEndpoint = vpn.example.com:51820\nPersistentKeepalive = 25\n";
        assert_eq!(got, want);
        assert!(wg_conf_text(&wg_settings(), &NmGroup::new()).is_err());
    }

    #[test]
    fn export_dir_needs_runtime_dir() {
        // wg_export_dir reads the env, like Go; assert the shape only.
        let dir = wg_export_dir();
        if std::env::var_os("XDG_RUNTIME_DIR")
            .map(|v| v.is_empty())
            .unwrap_or(true)
        {
            assert!(dir.as_os_str().is_empty());
        } else {
            assert!(dir.to_string_lossy().ends_with("redku-wireguard"));
        }
    }
}
