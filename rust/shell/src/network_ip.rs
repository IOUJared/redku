//! Saved-connection IPv4 editing with timed revert (network_ip.go).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zbus::zvariant::OwnedValue;

use super::{
    group_str, ov_bool, ov_str, ov_str_list, ov_u32, variant_dict_list, variant_str_list,
    variant_string, variant_u32, variant_u32_list, NmGroup, NmOps, NmSettings, ZbusNm,
    NM_SETT_CONN_IFACE,
};
use crate::daemon::Daemon;

pub const IP_REVERT_AFTER: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpConfig {
    #[serde(default = "default_method")]
    pub method: String,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub gateway: String,
    #[serde(default)]
    pub dns: Vec<String>,
}

fn default_method() -> String {
    "auto".to_string()
}

#[derive(Default)]
pub struct IpEdits {
    pub pending: Mutex<HashMap<String, IpPending>>,
}

pub struct IpPending {
    pub prev: NmGroup,
    pub cancelled: Arc<std::sync::atomic::AtomicBool>,
}

pub fn usable_ipv4(a: Ipv4Addr) -> bool {
    !a.is_unspecified()
        && !a.is_loopback()
        && !a.is_multicast()
        && a != Ipv4Addr::new(255, 255, 255, 255)
}

fn parse_prefix(s: &str) -> Option<(Ipv4Addr, u32)> {
    let (addr_s, bits_s) = s.trim().split_once('/')?;
    let addr: Ipv4Addr = addr_s.trim().parse().ok()?;
    let bits: u32 = bits_s.trim().parse().ok()?;
    Some((addr, bits))
}

fn masked(addr: Ipv4Addr, bits: u32) -> Ipv4Addr {
    if bits == 0 {
        return Ipv4Addr::new(0, 0, 0, 0);
    }
    let mask = u32::MAX << (32 - bits);
    Ipv4Addr::from(u32::from(addr) & mask)
}

pub fn ipv4_from_settings(g: Option<&NmGroup>) -> IpConfig {
    let mut cfg = IpConfig {
        method: "auto".to_string(),
        ..Default::default()
    };
    let Some(g) = g else { return cfg };
    if let Some(m) = g.get("method").and_then(variant_string) {
        if !m.is_empty() {
            cfg.method = m;
        }
    }
    if let Some(data_v) = g.get("address-data") {
        if let Some(data) = variant_dict_list(data_v) {
            if let Some(first) = data.first() {
                let addr = group_str(first, "address");
                let prefix = first.get("prefix").and_then(variant_u32).unwrap_or(0);
                if !addr.is_empty() {
                    cfg.address = format!("{addr}/{prefix}");
                }
            }
        }
    }
    cfg.gateway = g
        .get("gateway")
        .and_then(variant_string)
        .unwrap_or_default();
    if let Some(dns_v) = g.get("dns-data") {
        if let Some(dns) = variant_str_list(dns_v) {
            cfg.dns = dns;
            return cfg;
        }
    }
    if let Some(dns_v) = g.get("dns") {
        if let Some(raws) = variant_u32_list(dns_v) {
            for raw in raws {
                cfg.dns.push(Ipv4Addr::from(raw.to_le_bytes()).to_string());
            }
        }
    }
    cfg
}

#[allow(dead_code)]
pub fn copy_group(g: &NmGroup) -> NmGroup {
    g.clone()
}

pub fn apply_ipv4(g: Option<&NmGroup>, cfg: &IpConfig) -> Result<NmGroup, String> {
    let mut out = g.cloned().unwrap_or_default();
    for k in [
        "addresses",
        "routes",
        "address-data",
        "gateway",
        "dns",
        "dns-data",
        "ignore-auto-dns",
    ] {
        out.remove(k);
    }
    match cfg.method.as_str() {
        "auto" => {
            out.insert("method".to_string(), ov_str("auto"));
        }
        "manual" => {
            let Some((addr, bits)) = parse_prefix(&cfg.address) else {
                return Err("enter the address as 192.168.1.50/24".to_string());
            };
            if !(1..=32).contains(&bits) {
                return Err("enter the address as 192.168.1.50/24".to_string());
            }
            if !usable_ipv4(addr) {
                return Err(format!("{addr} cannot be this connection's address"));
            }
            out.insert("method".to_string(), ov_str("manual"));
            let mut entry: NmGroup = HashMap::new();
            entry.insert("address".to_string(), ov_str(&addr.to_string()));
            entry.insert("prefix".to_string(), ov_u32(bits));
            out.insert(
                "address-data".to_string(),
                OwnedValue::try_from(zbus::zvariant::Value::new(vec![entry]))
                    .expect("address-data variant"),
            );
            let gw = cfg.gateway.trim();
            if !gw.is_empty() {
                let gw_addr: Ipv4Addr = gw
                    .parse()
                    .ok()
                    .filter(|_| matches!(gw.parse::<IpAddr>(), Ok(IpAddr::V4(_))))
                    .ok_or_else(|| format!("invalid gateway {gw:?}"))?;
                if !usable_ipv4(gw_addr) {
                    return Err(format!("invalid gateway {gw:?}"));
                }
                if masked(gw_addr, bits) != masked(addr, bits) {
                    return Err(format!(
                        "the gateway {} is outside {}",
                        gw_addr,
                        masked(addr, bits)
                    ));
                }
                out.insert("gateway".to_string(), ov_str(&gw_addr.to_string()));
            }
        }
        other => return Err(format!("unknown IP method {other:?}")),
    }
    let mut data: Vec<String> = Vec::new();
    let mut packed: Vec<u32> = Vec::new();
    for raw in &cfg.dns {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let addr: Ipv4Addr = match raw.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => v4,
            _ => return Err(format!("invalid IPv4 DNS server {raw:?}")),
        };
        data.push(addr.to_string());
        packed.push(u32::from_le_bytes(addr.octets()));
    }
    if !data.is_empty() {
        out.insert("dns-data".to_string(), ov_str_list(data));
        out.insert(
            "dns".to_string(),
            OwnedValue::try_from(zbus::zvariant::Value::new(packed)).expect("dns variant"),
        );
        out.insert("ignore-auto-dns".to_string(), ov_bool(true));
    }
    Ok(out)
}

impl ZbusNm {
    pub(crate) async fn device_of_connection(&self, uuid: &str) -> String {
        let active = self.active_connections().await;
        let Some(ac) = active.get(uuid) else {
            return String::new();
        };
        let devs = self
            .path_slice_prop(ac, &format!("{}.Devices", super::NM_ACTIVE_IFACE))
            .await;
        devs.into_iter().next().unwrap_or_default()
    }

    pub(crate) async fn reapply(&self, dev: &str) -> Result<(), String> {
        let empty: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();
        self.call_void(dev, super::NM_DEVICE_IFACE, "Reapply", &(empty, 0u64, 0u32))
            .await
    }

    pub(crate) fn clear_pending(&self, uuid: &str) -> bool {
        clear_pending_in(&self.ip, uuid)
    }

    pub(crate) fn arm_revert(&self, uuid: &str, prev: NmGroup) {
        let conn = self.conn.lock().unwrap().clone();
        let ip = Arc::clone(&self.ip);
        let handle = self.handle.clone();
        let prev_final = {
            let mut map = self.ip.pending.lock().unwrap();
            if let Some(old) = map.remove(uuid) {
                old.cancelled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                // a second change keeps the first known-good state
                let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let keep = old.prev.clone();
                map.insert(
                    uuid.to_string(),
                    IpPending {
                        prev: keep.clone(),
                        cancelled: Arc::clone(&cancelled),
                    },
                );
                (keep, cancelled)
            } else {
                let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
                map.insert(
                    uuid.to_string(),
                    IpPending {
                        prev: prev.clone(),
                        cancelled: Arc::clone(&cancelled),
                    },
                );
                (prev, cancelled)
            }
        };
        let uuid_owned = uuid.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(IP_REVERT_AFTER);
            if prev_final.1.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let Some(conn) = conn else { return };
            let _ = super::block_on_with(&handle, async move {
                restore_with_conn(&conn, &ip, &uuid_owned, prev_final.0).await
            });
        });
    }
}

pub(crate) fn clear_pending_in(ip: &IpEdits, uuid: &str) -> bool {
    let mut map = ip.pending.lock().unwrap();
    match map.remove(uuid) {
        Some(p) => {
            p.cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            true
        }
        None => false,
    }
}

/// Restore from a cloned connection (the revert timer thread's path).
pub(crate) async fn restore_with_conn(
    conn: &zbus::Connection,
    ip: &IpEdits,
    uuid: &str,
    prev: NmGroup,
) -> Result<(), String> {
    clear_pending_in(ip, uuid);
    let conn_path: String = {
        let v: zbus::zvariant::OwnedObjectPath = super::call_method(
            conn,
            super::NM_BUS,
            super::NM_SETTINGS_PATH,
            super::NM_SETTINGS_IFACE,
            "GetConnectionByUuid",
            &(uuid,),
        )
        .await?;
        v.to_string()
    };
    let mut s: NmSettings = super::call_method(
        conn,
        super::NM_BUS,
        &conn_path,
        super::NM_SETT_CONN_IFACE,
        "GetSettings",
        &(),
    )
    .await?;
    super::drop_legacy_addresses(&mut s);
    s.insert("ipv4".to_string(), prev);
    super::call_method::<(), _>(
        conn,
        super::NM_BUS,
        &conn_path,
        super::NM_SETT_CONN_IFACE,
        "Update",
        &(s,),
    )
    .await?;
    // Reapply on the connection's device, when it is up.
    let dev = device_of_uuid_conn(conn, uuid).await;
    if !dev.is_empty() {
        let empty: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();
        super::call_method::<(), _>(
            conn,
            super::NM_BUS,
            &dev,
            super::NM_DEVICE_IFACE,
            "Reapply",
            &(empty, 0u64, 0u32),
        )
        .await?;
    }
    Ok(())
}

async fn device_of_uuid_conn(conn: &zbus::Connection, uuid: &str) -> String {
    let Ok(v) = super::get_property(
        conn,
        super::NM_BUS,
        super::NM_PATH,
        &format!("{}.ActiveConnections", super::NM_IFACE),
    )
    .await
    else {
        return String::new();
    };
    let Some(paths) = super::variant_path_list(&v) else {
        return String::new();
    };
    for p in paths {
        let ps = p.to_string();
        let Ok(uv) = super::get_property(
            conn,
            super::NM_BUS,
            &ps,
            &format!("{}.Uuid", super::NM_ACTIVE_IFACE),
        )
        .await
        else {
            continue;
        };
        if super::variant_string(&uv).as_deref() == Some(uuid) {
            let Ok(dv) = super::get_property(
                conn,
                super::NM_BUS,
                &ps,
                &format!("{}.Devices", super::NM_ACTIVE_IFACE),
            )
            .await
            else {
                return String::new();
            };
            return super::variant_path_list(&dv)
                .and_then(|mut v| {
                    if v.is_empty() {
                        None
                    } else {
                        Some(v.remove(0).to_string())
                    }
                })
                .unwrap_or_default();
        }
    }
    String::new()
}

async fn restore_ipv4(nm: &ZbusNm, uuid: &str, prev: NmGroup) -> Result<(), String> {
    nm.clear_pending(uuid);
    let conn_path = nm.conn_by_uuid(uuid).await?;
    let mut s = nm.editable_settings(&conn_path).await?;
    s.insert("ipv4".to_string(), prev);
    nm.call_void(&conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
        .await?;
    let dev = nm.device_of_connection(uuid).await;
    if !dev.is_empty() {
        return nm.reapply(&dev).await;
    }
    Ok(())
}

pub(crate) async fn ip_get(n: &ZbusNm, uuid: &str) -> Result<IpConfig, String> {
    let conn_path = n.conn_by_uuid(uuid).await?;
    let s = n.editable_settings(&conn_path).await?;
    Ok(ipv4_from_settings(s.get("ipv4")))
}

pub(crate) async fn ip_set(n: &ZbusNm, uuid: &str, cfg: &IpConfig) -> Result<Value, String> {
    let conn_path = n.conn_by_uuid(uuid).await?;
    let mut s = n.editable_settings(&conn_path).await?;
    let prev = s.get("ipv4").cloned().unwrap_or_default();
    let next = apply_ipv4(s.get("ipv4"), cfg)?;
    s.insert("ipv4".to_string(), next);
    n.call_void(&conn_path, NM_SETT_CONN_IFACE, "Update", &(s,))
        .await?;
    let dev = n.device_of_connection(uuid).await;
    if dev.is_empty() {
        n.clear_pending(uuid);
        return Ok(json!({"revertSeconds": 0}));
    }
    if let Err(e) = n.reapply(&dev).await {
        let _ = restore_ipv4(n, uuid, prev).await;
        return Err(format!("could not apply the new settings: {e}"));
    }
    n.arm_revert(uuid, prev);
    Ok(json!({"revertSeconds": IP_REVERT_AFTER.as_secs()}))
}

pub(crate) fn ip_confirm(n: &ZbusNm, uuid: &str) -> Result<(), String> {
    if !n.clear_pending(uuid) {
        return Err("nothing is waiting to be kept".to_string());
    }
    Ok(())
}

pub(crate) async fn ip_revert(n: &ZbusNm, uuid: &str) -> Result<(), String> {
    let prev = {
        let map = n.ip.pending.lock().unwrap();
        map.get(uuid).map(|p| p.prev.clone())
    };
    let Some(prev) = prev else {
        return Err("nothing is waiting to be undone".to_string());
    };
    restore_ipv4(n, uuid, prev).await
}

pub fn register_ip_calls(
    daemon: &Daemon,
    ops: &Arc<dyn NmOps>,
    handle: &Option<tokio::runtime::Handle>,
) {
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ipGet", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        let cfg = super::block_on_with(&h, async move { oo.ip_get(&uuid).await })?;
        serde_json::to_value(&cfg).map_err(|e| e.to_string())
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ipSet", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let cfg: IpConfig = serde_json::from_value(args.clone()).unwrap_or_default();
        let _ = &args;
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.ip_set(&uuid, &cfg).await })
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ipConfirm", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.ip_confirm(&uuid).await })?;
        Ok(Value::Null)
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ipRevert", move |args: Value| {
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.ip_revert(&uuid).await })?;
        Ok(Value::Null)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group_from(pairs: &[(&str, OwnedValue)]) -> NmGroup {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn ipv4_from_settings_manual() {
        let mut addr_entry = NmGroup::new();
        addr_entry.insert("address".to_string(), ov_str("10.250.0.5"));
        addr_entry.insert("prefix".to_string(), ov_u32(24));
        let g = group_from(&[
            ("method", ov_str("manual")),
            (
                "address-data",
                OwnedValue::try_from(zbus::zvariant::Value::new(vec![addr_entry])).unwrap(),
            ),
            ("gateway", ov_str("10.250.0.1")),
            ("dns-data", ov_str_list(vec!["9.9.9.9".to_string()])),
            (
                "dns",
                OwnedValue::try_from(zbus::zvariant::Value::new(vec![151587081u32])).unwrap(),
            ),
        ]);
        let got = ipv4_from_settings(Some(&g));
        assert_eq!(
            got,
            IpConfig {
                method: "manual".into(),
                address: "10.250.0.5/24".into(),
                gateway: "10.250.0.1".into(),
                dns: vec!["9.9.9.9".to_string()],
            }
        );
    }

    #[test]
    fn ipv4_from_settings_auto_and_legacy_dns() {
        let got = ipv4_from_settings(None);
        assert_eq!(got.method, "auto");
        assert!(got.address.is_empty() && got.dns.is_empty());
        let g = group_from(&[
            ("method", ov_str("auto")),
            (
                "dns",
                OwnedValue::try_from(zbus::zvariant::Value::new(vec![151587081u32, 16843009u32]))
                    .unwrap(),
            ),
        ]);
        let got = ipv4_from_settings(Some(&g));
        assert_eq!(got.method, "auto");
        assert_eq!(got.dns.join(" "), "9.9.9.9 1.1.1.1");
    }

    #[test]
    fn apply_ipv4_manual() {
        let g = group_from(&[("method", ov_str("auto")), ("may-fail", ov_bool(true))]);
        let cfg = IpConfig {
            method: "manual".into(),
            address: "192.168.1.50/24".into(),
            gateway: "192.168.1.1".into(),
            dns: vec!["9.9.9.9".into(), " 1.1.1.1 ".into()],
        };
        let out = apply_ipv4(Some(&g), &cfg).unwrap();
        assert_eq!(variant_string(&out["method"]).unwrap(), "manual");
        assert_eq!(variant_string(&out["gateway"]).unwrap(), "192.168.1.1");
        let data = variant_dict_list(&out["address-data"]).unwrap();
        assert_eq!(group_str(&data[0], "address"), "192.168.1.50");
        assert_eq!(data[0]["prefix"], ov_u32(24));
        assert_eq!(
            variant_str_list(&out["dns-data"]).unwrap(),
            vec!["9.9.9.9", "1.1.1.1"]
        );
        assert_eq!(
            variant_u32_list(&out["dns"]).unwrap(),
            vec![151587081, 16843009]
        );
        assert_eq!(out["ignore-auto-dns"], ov_bool(true));
        assert!(out.contains_key("may-fail"));
        assert!(
            !g.contains_key("address-data"),
            "input group must not be modified"
        );
    }

    #[test]
    fn apply_ipv4_back_to_auto() {
        let manual = apply_ipv4(
            None,
            &IpConfig {
                method: "manual".into(),
                address: "10.0.0.2/8".into(),
                gateway: "10.0.0.1".into(),
                dns: vec!["9.9.9.9".into()],
            },
        )
        .unwrap();
        let out = apply_ipv4(
            Some(&manual),
            &IpConfig {
                method: "auto".into(),
                ..Default::default()
            },
        )
        .unwrap();
        for k in [
            "address-data",
            "gateway",
            "dns",
            "dns-data",
            "ignore-auto-dns",
        ] {
            assert!(!out.contains_key(k), "{k} survived");
        }
        assert_eq!(variant_string(&out["method"]).unwrap(), "auto");
    }

    #[test]
    fn apply_ipv4_refuses() {
        let cases: Vec<(IpConfig, &str)> = vec![
            (
                IpConfig {
                    method: "manual".into(),
                    address: "192.168.1.50".into(),
                    ..Default::default()
                },
                "192.168.1.50/24",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "fe80::1/64".into(),
                    ..Default::default()
                },
                "192.168.1.50/24",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "0.0.0.0/24".into(),
                    ..Default::default()
                },
                "cannot be",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "127.0.0.1/8".into(),
                    ..Default::default()
                },
                "cannot be",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "224.0.0.5/24".into(),
                    ..Default::default()
                },
                "cannot be",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "192.168.1.50/24".into(),
                    gateway: "0.0.0.0".into(),
                    ..Default::default()
                },
                "invalid gateway",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "192.168.1.50/24".into(),
                    gateway: "10.0.0.1".into(),
                    ..Default::default()
                },
                "outside",
            ),
            (
                IpConfig {
                    method: "manual".into(),
                    address: "192.168.1.50/24".into(),
                    gateway: "nope".into(),
                    ..Default::default()
                },
                "invalid gateway",
            ),
            (
                IpConfig {
                    method: "auto".into(),
                    dns: vec!["2620:fe::fe".into()],
                    ..Default::default()
                },
                "IPv4 DNS",
            ),
            (
                IpConfig {
                    method: "link-local".into(),
                    ..Default::default()
                },
                "unknown IP method",
            ),
        ];
        for (cfg, want) in cases {
            let err = apply_ipv4(None, &cfg).unwrap_err();
            assert!(err.contains(want), "{cfg:?}: {err} must mention {want:?}");
        }
    }
}
