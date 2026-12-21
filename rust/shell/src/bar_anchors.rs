//! Live QML bar geometry for the GPUI bar segments: the QML
//! (quickshell) bar lays out dynamically and already computes its
//! slot anchors on every layout change; under `styleOwnsBar` it
//! also forwards the segment rects here (`bar.anchors` call) and
//! this module republishes the merged per-screen geometry on the
//! additive `bar-anchors` topic, which shell-ui consumes to move
//! its layer windows (the tray window follows the notification
//! bell instead of staying at its startup x).
//!
//! The topic and call are registered unconditionally at daemon
//! startup, so an old/new QML or shell-ui mix never errors: an
//! old QML simply never calls, an old shell-ui never subscribes.
//! Only validated, normalised geometry is stored; malformed calls
//! are rejected whole and publish nothing.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const BAR_ANCHORS_TOPIC: &str = "bar-anchors";
pub const BAR_ANCHORS_CALL: &str = "bar.anchors";

/// Segment ids a `bar.anchors` payload may carry (the GPUI-owned
/// slots plus the QML status slot the battery cell derives from).
const SEGMENTS: [&str; 6] = ["workspaces", "media", "clock", "tray", "notif", "status"];

#[derive(Default)]
pub struct BarAnchorsStore {
    screens: Mutex<BTreeMap<String, Value>>,
}

fn num_field(
    args: &Map<String, Value>,
    key: &str,
    lo: f64,
    hi: f64,
) -> Result<Option<f64>, String> {
    match args.get(key) {
        None => Ok(None),
        Some(v) => {
            let n = v
                .as_f64()
                .filter(|n| n.is_finite() && *n >= lo && *n <= hi)
                .ok_or_else(|| format!("bar.anchors: {key} out of range"))?;
            Ok(Some(n))
        }
    }
}

/// Validate one screen's geometry payload and return the
/// normalised `(screen name, stored value)`. Unknown segment ids
/// and out-of-range or mistyped fields reject the whole call.
fn validate_screen(args: &Value) -> Result<(String, Value), String> {
    let obj = args
        .as_object()
        .ok_or_else(|| "bar.anchors: args must be an object".to_string())?;
    let screen = obj
        .get("screen")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or_else(|| "bar.anchors: screen must be a non-empty string".to_string())?
        .to_string();
    let mut out = Map::new();
    for (key, lo, hi) in [
        ("x", -16384.0, 16384.0),
        ("y", -16384.0, 16384.0),
        ("w", 1.0, 16384.0),
        ("h", 1.0, 16384.0),
        ("stripY", -16384.0, 16384.0),
        ("stripH", 0.5, 1024.0),
    ] {
        if let Some(n) = num_field(obj, key, lo, hi)? {
            out.insert(key.to_string(), json!(n));
        }
    }
    if let Some(top) = obj.get("top") {
        let top = top
            .as_bool()
            .ok_or_else(|| "bar.anchors: top must be a bool".to_string())?;
        out.insert("top".to_string(), json!(top));
    }
    if let Some(rects) = obj.get("rects") {
        let rects = rects
            .as_object()
            .ok_or_else(|| "bar.anchors: rects must be an object".to_string())?;
        let mut clean = Map::new();
        for (id, rect) in rects {
            if !SEGMENTS.contains(&id.as_str()) {
                return Err(format!("bar.anchors: unknown segment {id}"));
            }
            let rect = rect
                .as_object()
                .ok_or_else(|| format!("bar.anchors: rect {id} must be an object"))?;
            let x = num_field(rect, "x", -16384.0, 16384.0)?
                .ok_or_else(|| format!("bar.anchors: rect {id} missing x"))?;
            let w = num_field(rect, "w", 0.5, 16384.0)?
                .ok_or_else(|| format!("bar.anchors: rect {id} missing w"))?;
            clean.insert(id.clone(), json!({ "x": x, "w": w }));
        }
        out.insert("rects".to_string(), Value::Object(clean));
    }
    Ok((screen, Value::Object(out)))
}

impl BarAnchorsStore {
    /// Fold one screen's geometry into the store. Publishes the
    /// merged `{screens: {...}}` frame only when the screen's
    /// normalised value changed.
    pub fn apply(&self, args: &Value, topic: &StateTopic) -> Result<Value, String> {
        let (screen, value) = validate_screen(args)?;
        let frame = {
            let mut screens = self.screens.lock().unwrap();
            if screens.get(&screen) == Some(&value) {
                return Ok(json!({ "changed": false }));
            }
            screens.insert(screen, value);
            json!({ "screens": Value::Object(screens.clone().into_iter().collect()) })
        };
        topic.publish_json(&frame);
        Ok(json!({ "changed": true }))
    }
}

/// Registers the `bar-anchors` topic and the `bar.anchors` call
/// (always, independent of the bar gate: the call is inert until
/// QML publishes and shell-ui subscribes).
pub fn register_bar_anchors(daemon: &Daemon) {
    let topic = daemon.register_topic(BAR_ANCHORS_TOPIC);
    let store = Arc::new(BarAnchorsStore::default());
    daemon.register_call(BAR_ANCHORS_CALL, move |args: Value| {
        store.apply(&args, &topic)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(screen: &str, x: i64) -> Value {
        json!({
            "screen": screen, "x": 0, "y": 0, "w": 2560, "h": 1440,
            "top": true, "stripY": 0, "stripH": 33,
            "rects": {
                "tray": { "x": x, "w": 22 },
                "notif": { "x": x + 24, "w": 26 },
                "status": { "x": x - 5, "w": 60 }
            }
        })
    }

    #[test]
    fn publishes_merged_screens_and_suppresses_repeats() {
        let topic = StateTopic::new();
        let store = BarAnchorsStore::default();
        assert_eq!(
            store.apply(&payload("DP-1", 2343), &topic).unwrap(),
            json!({ "changed": true })
        );
        let first = topic.last_frame().expect("frame published");
        assert_eq!(
            store.apply(&payload("DP-1", 2343), &topic).unwrap(),
            json!({ "changed": false })
        );
        assert_eq!(
            topic.last_frame().unwrap(),
            first,
            "repeat must not republish"
        );
        // A second screen merges; the bell moving left 40 on DP-1
        // republishes with the tray following.
        store.apply(&payload("HDMI-A-1", 100), &topic).unwrap();
        store.apply(&payload("DP-1", 2303), &topic).unwrap();
        let frame: Value = serde_json::from_slice(&topic.last_frame().unwrap()).unwrap();
        assert_eq!(
            frame["screens"]["DP-1"]["rects"]["tray"]["x"],
            json!(2303.0)
        );
        assert_eq!(
            frame["screens"]["DP-1"]["rects"]["notif"]["x"],
            json!(2327.0)
        );
        assert!(
            frame["screens"].get("HDMI-A-1").is_some(),
            "merge keeps other screens: {frame}"
        );
    }

    #[test]
    fn rejects_malformed_payloads_without_publishing() {
        let topic = StateTopic::new();
        let store = BarAnchorsStore::default();
        for bad in [
            json!(null),
            json!({ "x": 0 }),
            json!({ "screen": "" }),
            json!({ "screen": 7 }),
            json!({ "screen": "DP-1", "x": "left" }),
            json!({ "screen": "DP-1", "stripH": 0 }),
            json!({ "screen": "DP-1", "top": "yes" }),
            json!({ "screen": "DP-1", "rects": { "tray": { "x": 1, "w": 0 } } }),
            json!({ "screen": "DP-1", "rects": { "tray": { "w": 22 } } }),
            json!({ "screen": "DP-1", "rects": { "bogus": { "x": 1, "w": 2 } } }),
            json!({ "screen": "DP-1", "rects": [] }),
        ] {
            assert!(store.apply(&bad, &topic).is_err(), "must reject: {bad}");
        }
        assert_eq!(topic.last_frame(), None, "malformed calls publish nothing");
    }

    #[test]
    fn registration_installs_topic_and_call() {
        let daemon = Daemon::new_shared();
        register_bar_anchors(&daemon);
        assert!(daemon.topic(BAR_ANCHORS_TOPIC).is_some());
        let handler = daemon
            .calls
            .get(BAR_ANCHORS_CALL)
            .expect("bar.anchors registered");
        let reply = handler(payload("DP-1", 2343)).expect("valid payload applies");
        assert_eq!(reply, json!({ "changed": true }));
        assert!(handler(json!({ "screen": 1 })).is_err());
    }
}
