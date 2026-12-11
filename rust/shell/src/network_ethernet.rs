//! Wired adapters + saved Ethernet profiles (network_ethernet.go).

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::{
    variant_dict_list, NmOps, SavedConn, ZbusNm, NM_ACTIVE_IFACE, NM_DEVICE_ETHERNET,
    NM_DEVICE_IFACE, NM_IFACE, NM_IP4_IFACE, NM_PATH,
};
use crate::daemon::Daemon;

pub const NM_WIRED_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wired";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WiredDevice {
    pub iface: String,
    pub mac: String,
    pub state: u32,
    pub managed: bool,
    pub speed: u32,
    pub active_uuid: String,
    pub active_name: String,
    pub ip4: String,
}

pub fn wired_state(state: u32, managed: bool) -> &'static str {
    if !managed || state == 10 {
        "unmanaged"
    } else if state == 20 {
        "unplugged"
    } else if state == 100 {
        "connected"
    } else if (40..100).contains(&state) {
        "connecting"
    } else {
        "disconnected"
    }
}

pub fn ethernet_frames(devs: &[WiredDevice]) -> Vec<Value> {
    devs.iter()
        .map(|d| {
            let speed = if d.state == 100 { d.speed } else { 0 };
            json!({
                "device": d.iface,
                "mac": d.mac,
                "state": wired_state(d.state, d.managed),
                "speed": speed,
                "ip4": d.ip4,
                "activeUuid": d.active_uuid,
                "activeName": d.active_name,
            })
        })
        .collect()
}

pub fn ethernet_profile_frames(
    saved: &[SavedConn],
    active: &HashMap<String, String>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for c in saved {
        if c.typ != "802-3-ethernet" {
            continue;
        }
        out.push(json!({
            "uuid": c.uuid,
            "name": c.id,
            "device": c.iface,
            "autoconnect": c.autoconnect,
            "active": active.contains_key(&c.uuid),
        }));
    }
    out
}

pub fn ethernet_profile(saved: &[SavedConn], uuid: &str) -> Result<SavedConn, String> {
    if uuid.is_empty() {
        return Err("empty uuid".to_string());
    }
    for c in saved {
        if c.uuid == uuid {
            if c.typ != "802-3-ethernet" {
                return Err(format!("not an Ethernet profile: {uuid}"));
            }
            return Ok(c.clone());
        }
    }
    Err(format!("no saved connection {uuid}"))
}

impl ZbusNm {
    pub(crate) async fn wired_devices(&self) -> Vec<WiredDevice> {
        let Ok(paths) = self
            .call_paths(NM_PATH, NM_IFACE, "GetAllDevices", &())
            .await
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in paths {
            if self
                .uint_prop(&p, &format!("{NM_DEVICE_IFACE}.DeviceType"))
                .await
                != NM_DEVICE_ETHERNET
            {
                continue;
            }
            let mut dev = WiredDevice {
                iface: self
                    .string_prop(&p, &format!("{NM_DEVICE_IFACE}.Interface"))
                    .await,
                mac: self
                    .string_prop(&p, &format!("{NM_DEVICE_IFACE}.HwAddress"))
                    .await,
                state: self
                    .uint_prop(&p, &format!("{NM_DEVICE_IFACE}.State"))
                    .await,
                managed: self
                    .bool_prop(&p, &format!("{NM_DEVICE_IFACE}.Managed"))
                    .await,
                speed: self.uint_prop(&p, &format!("{NM_WIRED_IFACE}.Speed")).await,
                ..Default::default()
            };
            let ac = self
                .path_prop(&p, &format!("{NM_DEVICE_IFACE}.ActiveConnection"))
                .await;
            if !ac.is_empty() && ac != "/" {
                dev.active_uuid = self
                    .string_prop(&ac, &format!("{NM_ACTIVE_IFACE}.Uuid"))
                    .await;
                dev.active_name = self
                    .string_prop(&ac, &format!("{NM_ACTIVE_IFACE}.Id"))
                    .await;
            }
            let cfg = self
                .path_prop(&p, &format!("{NM_DEVICE_IFACE}.Ip4Config"))
                .await;
            if !cfg.is_empty() && cfg != "/" && dev.state == 100 {
                if let Ok(v) = self
                    .prop(&cfg, &format!("{NM_IP4_IFACE}.AddressData"))
                    .await
                {
                    if let Some(data) = variant_dict_list(&v) {
                        dev.ip4 = super::first_address(&data);
                    }
                }
            }
            out.push(dev);
        }
        out
    }

    pub(crate) async fn wired_device_by_iface(&self, iface: &str) -> Result<String, String> {
        if iface.is_empty() {
            return Err("empty device".to_string());
        }
        let dev = self
            .call_path(NM_PATH, NM_IFACE, "GetDeviceByIpIface", &(iface,))
            .await
            .map_err(|_| format!("no device {iface}"))?;
        if self
            .uint_prop(&dev, &format!("{NM_DEVICE_IFACE}.DeviceType"))
            .await
            != NM_DEVICE_ETHERNET
        {
            return Err(format!("not a wired adapter: {iface}"));
        }
        Ok(dev)
    }
}

pub(crate) async fn ethernet_connect(n: &ZbusNm, iface: &str, uuid: &str) -> Result<(), String> {
    let dev = n.wired_device_by_iface(iface).await?;
    let mut conn_path = "/".to_string();
    if !uuid.is_empty() {
        let saved = n.saved_connections().await;
        let c = ethernet_profile(&saved, uuid)?;
        if !c.iface.is_empty() && c.iface != iface {
            return Err(format!("{} is bound to {}", c.id, c.iface));
        }
        conn_path = c.path;
    }
    n.call_path(
        NM_PATH,
        NM_IFACE,
        "ActivateConnection",
        &(conn_path, dev, "/".to_string()),
    )
    .await?;
    Ok(())
}

pub(crate) async fn ethernet_disconnect(n: &ZbusNm, iface: &str) -> Result<(), String> {
    let dev = n.wired_device_by_iface(iface).await?;
    n.call_void(&dev, NM_DEVICE_IFACE, "Disconnect", &()).await
}

pub fn register_ethernet_calls(
    daemon: &Daemon,
    ops: &Arc<dyn NmOps>,
    handle: &Option<tokio::runtime::Handle>,
) {
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ethernetConnect", move |args: Value| {
        let device = args
            .get("device")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let uuid = args
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.ethernet_connect(&device, &uuid).await })?;
        Ok(Value::Null)
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ethernetDisconnect", move |args: Value| {
        let device = args
            .get("device")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let oo = Arc::clone(&o);
        super::block_on_with(&h, async move { oo.ethernet_disconnect(&device).await })?;
        Ok(Value::Null)
    });
    let o = Arc::clone(ops);
    let h = handle.clone();
    daemon.register_call("network.ethernetSetAutoconnect", move |args: Value| {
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
        super::block_on_with(
            &h,
            async move { oo.ethernet_set_autoconnect(&uuid, ac).await },
        )?;
        Ok(Value::Null)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(uuid: &str, typ: &str) -> SavedConn {
        SavedConn {
            uuid: uuid.into(),
            typ: typ.into(),
            ..Default::default()
        }
    }

    #[test]
    fn wired_state_cases() {
        for (state, managed, want) in [
            (100, true, "connected"),
            (70, true, "connecting"),
            (30, true, "disconnected"),
            (120, true, "disconnected"),
            (20, true, "unplugged"),
            (10, false, "unmanaged"),
            (30, false, "unmanaged"),
        ] {
            assert_eq!(wired_state(state, managed), want, "({state},{managed})");
        }
    }

    #[test]
    fn ethernet_frames_cases() {
        let got = ethernet_frames(&[
            WiredDevice {
                iface: "enp1s0".into(),
                mac: "AA:BB".into(),
                state: 100,
                managed: true,
                speed: 1000,
                active_uuid: "u1".into(),
                active_name: "Wired".into(),
                ip4: "192.168.1.20".into(),
            },
            WiredDevice {
                iface: "enp2s0".into(),
                state: 20,
                managed: true,
                speed: 100,
                ..Default::default()
            },
        ]);
        assert_eq!(got.len(), 2);
        let up = &got[0];
        assert_eq!(up["device"], "enp1s0");
        assert_eq!(up["state"], "connected");
        assert_eq!(up["speed"], 1000);
        assert_eq!(up["ip4"], "192.168.1.20");
        assert_eq!(up["activeUuid"], "u1");
        assert_eq!(up["activeName"], "Wired");
        assert_eq!(up["mac"], "AA:BB");
        assert_eq!(got[1]["state"], "unplugged");
        assert_eq!(got[1]["speed"], 0);
        assert!(ethernet_frames(&[]).is_empty());
    }

    #[test]
    fn profile_frames_and_refusals() {
        let mut e1 = saved("e1", "802-3-ethernet");
        e1.id = "Wired".into();
        e1.autoconnect = true;
        let mut e2 = saved("e2", "802-3-ethernet");
        e2.id = "Lab".into();
        e2.iface = "enp2s0".into();
        let mut w1 = saved("w1", "802-11-wireless");
        w1.id = "Home".into();
        w1.ssid = "Home".into();
        let saved_list = vec![e1.clone(), e2.clone(), w1.clone()];
        let mut active = HashMap::new();
        active.insert("e1".to_string(), "/a/1".to_string());
        let got = ethernet_profile_frames(&saved_list, &active);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0]["uuid"], "e1");
        assert_eq!(got[0]["active"], true);
        assert_eq!(got[0]["autoconnect"], true);
        assert_eq!(got[0]["device"], "");
        assert_eq!(got[1]["uuid"], "e2");
        assert_eq!(got[1]["active"], false);
        assert_eq!(got[1]["device"], "enp2s0");

        assert!(ethernet_profile(&saved_list, "e1").is_ok());
        for (uuid, want) in [("w1", "not an Ethernet"), ("x", "no saved"), ("", "empty")] {
            let err = ethernet_profile(&saved_list, uuid).unwrap_err();
            assert!(err.contains(want), "{uuid}: {err}");
        }
    }
}
