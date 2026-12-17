//! locks: the provider's keyboard lock flags. Mirrors
//! `ryoku/wm/hyprland/locks.go` (Go) including its tests: the shell asks
//! on a lock-key press and publishes the keyboard whose flag changed, so
//! mice and other devices stay out of the answer.

use std::io::Write;

use crate::session::Compositor;

/// The keyboards from the compositor's device list, nothing else. A
/// missing or null keyboards field reads as an empty list, like Go.
pub fn lock_keyboards(raw: &[u8]) -> Result<Vec<u8>, String> {
    #[derive(serde::Deserialize)]
    struct Devices {
        keyboards: Option<serde_json::Value>,
    }
    let devs: Devices = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let keyboards = match devs.keyboards {
        Some(v @ serde_json::Value::Array(_)) => v,
        _ => serde_json::json!([]),
    };
    let out = serde_json::json!({ "keyboards": keyboards });
    serde_json::to_vec(&out).map_err(|e| e.to_string())
}

/// Query `devices` and print the keyboards as one JSON line.
pub fn run_locks(c: &dyn Compositor, out: &mut dyn Write) -> Result<(), String> {
    let raw = c.query(&["devices".to_string()])?;
    let mut line = lock_keyboards(&raw)?;
    line.push(b'\n');
    out.write_all(&line).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeCompositor;

    #[test]
    fn lock_keyboards_keeps_flags_and_drops_mice() {
        let raw = br#"{
		"mice": [{"name": "headset"}],
		"keyboards": [
			{"name": "headset", "main": true, "capsLock": false, "numLock": true},
			{"name": "at-translated-set-2-keyboard", "main": false, "capsLock": false, "numLock": false}
		]
	}"#;
        let out = lock_keyboards(raw).unwrap();
        let got: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert!(got.get("mice").is_none(), "mice leaked: {got}");
        let keyboards = got["keyboards"].as_array().unwrap();
        assert_eq!(keyboards.len(), 2);
        assert_eq!(keyboards[0]["main"], serde_json::json!(true));
        assert_eq!(keyboards[0]["numLock"], serde_json::json!(true));
        assert_eq!(
            keyboards[1]["name"],
            serde_json::json!("at-translated-set-2-keyboard")
        );
        assert_eq!(keyboards[1]["numLock"], serde_json::json!(false));
    }

    #[test]
    fn lock_keyboards_empty() {
        for raw in [&br#"{"keyboards":null}"#[..], b"{}", b"{\"keyboards\":[]}"] {
            let out = lock_keyboards(raw).unwrap();
            let got: serde_json::Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(got["keyboards"], serde_json::json!([]), "raw: {raw:?}");
        }
    }

    #[test]
    fn lock_keyboards_rejects_garbage() {
        assert!(lock_keyboards(b"not json").is_err());
    }

    #[test]
    fn run_locks_prints_one_json_line() {
        let fake = FakeCompositor::new(true);
        fake.on_query(
            &["devices"],
            br#"{"keyboards":[{"name":"kb","main":true,"capsLock":true,"numLock":false}],"mice":[]}"#,
        );
        let mut out: Vec<u8> = Vec::new();
        run_locks(&fake, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.ends_with('\n') && text.trim().lines().count() == 1);
        let got: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(got["keyboards"][0]["capsLock"], serde_json::json!(true));
    }
}
