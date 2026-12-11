//! The palette hub: validated snapshots shared between the file watcher,
//! the publisher, and any number of event-stream clients. Mirrors
//! `ryoku/palette-bridge/main.go` (paletteHub).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::json;

/// One validated palette (or preferences) payload and its version. Version
/// starts at 0 for "nothing yet" and increments per accepted change; it is
/// the ETag and the SSE frame id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub data: Vec<u8>,
    pub version: u64,
}

impl Snapshot {
    pub fn empty() -> Snapshot {
        Snapshot {
            data: Vec::new(),
            version: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// A single client's pending update. Capacity 1 with latest-wins
/// replacement, matching the Go `chan snapshot` of buffer 1 whose publisher
/// drains a stale entry before sending the current one: a slow client
/// needs the latest palette, not an outdated queued one.
pub struct ClientQueue {
    state: Mutex<ClientState>,
    ready: Condvar,
}

struct ClientState {
    pending: Option<Snapshot>,
    closed: bool,
}

impl ClientQueue {
    pub fn new() -> ClientQueue {
        ClientQueue {
            state: Mutex::new(ClientState {
                pending: None,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn push_latest(&self, snapshot: Snapshot) {
        let mut state = self.state.lock().expect("client queue poisoned");
        if state.closed {
            return;
        }
        state.pending = Some(snapshot);
        self.ready.notify_one();
    }

    /// The next pending snapshot, or None on timeout or close.
    pub fn next_timeout(&self, timeout: Duration) -> Option<Snapshot> {
        let mut state = self.state.lock().expect("client queue poisoned");
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(snapshot) = state.pending.take() {
                return Some(snapshot);
            }
            if state.closed {
                return None;
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (guard, outcome) = self
                .ready
                .wait_timeout(state, remaining)
                .expect("client queue poisoned");
            state = guard;
            if outcome.timed_out() && state.pending.is_none() && !state.closed {
                return None;
            }
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("client queue poisoned");
        state.closed = true;
        self.ready.notify_all();
    }
}

struct HubInner {
    current: Snapshot,
    clients: HashMap<u64, Arc<ClientQueue>>,
    next_client: u64,
}

/// Validated palette snapshots with fan-out to registered clients.
pub struct PaletteHub {
    inner: Mutex<HubInner>,
}

/// A hub as the HTTP layer sees it: snapshot reads plus client registration.
/// Both the palette hub and the preferences hub serve through this.
pub trait SnapshotSource {
    fn snapshot(&self) -> Snapshot;
    /// Registers a client and returns its id, queue, and the current
    /// snapshot, atomically: no publish can slip between the read and the
    /// registration.
    fn register_client(&self) -> (u64, Arc<ClientQueue>, Snapshot);
    fn unregister_client(&self, id: u64);
}

impl PaletteHub {
    pub fn new() -> PaletteHub {
        PaletteHub {
            inner: Mutex::new(HubInner {
                current: Snapshot::empty(),
                clients: HashMap::new(),
                next_client: 1,
            }),
        }
    }

    /// Validates and publishes a palette document.
    pub fn publish(&self, data: &[u8]) -> Result<(), String> {
        let valid = validate_palette(data)?;
        self.publish_snapshot(valid);
        Ok(())
    }

    /// Publishes an already-validated payload; an unchanged payload is not
    /// a new version.
    pub fn publish_snapshot(&self, valid: Vec<u8>) {
        let mut inner = self.inner.lock().expect("palette hub poisoned");
        if inner.current.data == valid {
            return;
        }
        inner.current = Snapshot {
            data: valid,
            version: inner.current.version + 1,
        };
        for queue in inner.clients.values() {
            queue.push_latest(inner.current.clone());
        }
    }

    /// Reads and publishes the palette at `path`.
    pub fn read_file(&self, path: &Path) -> Result<(), String> {
        let data = std::fs::read(path).map_err(|err| err.to_string())?;
        self.publish(&data)
    }
}

impl SnapshotSource for PaletteHub {
    fn snapshot(&self) -> Snapshot {
        self.inner
            .lock()
            .expect("palette hub poisoned")
            .current
            .clone()
    }

    fn register_client(&self) -> (u64, Arc<ClientQueue>, Snapshot) {
        let mut inner = self.inner.lock().expect("palette hub poisoned");
        let id = inner.next_client;
        inner.next_client += 1;
        let queue = Arc::new(ClientQueue::new());
        inner.clients.insert(id, Arc::clone(&queue));
        (id, queue, inner.current.clone())
    }

    fn unregister_client(&self, id: u64) {
        let mut inner = self.inner.lock().expect("palette hub poisoned");
        if let Some(queue) = inner.clients.remove(&id) {
            queue.close();
        }
    }
}

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|byte| byte.is_ascii_hexdigit())
}

/// Validates a palette document the way the Go bridge does: a JSON object
/// of strings, the roles primary/surface/onSurface present and valid, and
/// every value a `#RRGGBB` colour. Returns the compacted document, key
/// order and string contents preserved.
pub fn validate_palette(data: &[u8]) -> Result<Vec<u8>, String> {
    let parsed = json::parse(data).map_err(|err| format!("decode palette: {err}"))?;
    let members = parsed.as_object().ok_or_else(|| {
        format!(
            "decode palette: json: cannot unmarshal {} into Go value of type map[string]string",
            parsed.kind()
        )
    })?;
    for (role, color) in members {
        if !matches!(color, json::Value::String(_)) {
            return Err(format!(
                "decode palette: json: cannot unmarshal {} into Go value of type string",
                color.kind()
            ));
        }
        let _ = role;
    }
    for role in ["primary", "surface", "onSurface"] {
        let valid =
            matches!(parsed.get(role), Some(json::Value::String(color)) if is_hex_color(color));
        if !valid {
            return Err(format!("palette role {role:?} is missing or invalid"));
        }
    }
    for (role, color) in members {
        if let json::Value::String(text) = color {
            if !is_hex_color(text) {
                return Err(format!("palette role {role:?} has invalid color {text:?}"));
            }
        }
    }
    json::compact(data).map_err(|err| format!("decode palette: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{validate_palette, PaletteHub, SnapshotSource};

    const PALETTE_ONE: &[u8] =
        br##"{"primary":"#111111","surface":"#112233","onSurface":"#ffffff"}"##;
    const PALETTE_TWO: &[u8] =
        br##"{"primary":"#222222","surface":"#112233","onSurface":"#ffffff"}"##;

    #[test]
    fn validates_and_compacts() {
        let compacted = validate_palette(
            b"{ \"primary\" : \"#111111\", \"surface\" : \"#112233\", \"onSurface\" : \"#ffffff\" }",
        )
        .unwrap();
        assert_eq!(compacted, PALETTE_ONE);
    }

    #[test]
    fn rejects_invalid_palettes() {
        for bad in [
            &b"{"[..],
            br##"{"surface":"#112233","onSurface":"#ffffff"}"##,
            br##"{"primary":"#11111","surface":"#112233","onSurface":"#ffffff"}"##,
            br##"{"primary":"111111","surface":"#112233","onSurface":"#ffffff"}"##,
            br##"{"primary":"#111111","surface":"#112233","onSurface":"#ffffff","extra":"red"}"##,
            br##"{"primary":1,"surface":"#112233","onSurface":"#ffffff"}"##,
            br##"["#111111"]"##,
        ] {
            assert!(
                validate_palette(bad).is_err(),
                "accepted {}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn publish_dedupes_and_versions() {
        let hub = PaletteHub::new();
        assert!(hub.snapshot().is_empty());
        hub.publish(PALETTE_ONE).unwrap();
        assert_eq!(hub.snapshot().version, 1);
        hub.publish(PALETTE_ONE).unwrap();
        assert_eq!(
            hub.snapshot().version,
            1,
            "unchanged payload must not bump the version"
        );
        hub.publish(PALETTE_TWO).unwrap();
        assert_eq!(hub.snapshot().version, 2);
        assert_eq!(hub.snapshot().data, PALETTE_TWO);
    }

    #[test]
    fn slow_client_gets_latest_only() {
        let hub = PaletteHub::new();
        hub.publish(PALETTE_ONE).unwrap();
        let (id, queue, initial) = hub.register_client();
        assert_eq!(initial.data, PALETTE_ONE);
        hub.publish(PALETTE_TWO).unwrap();
        hub.publish(br##"{"primary":"#333333","surface":"#112233","onSurface":"#ffffff"}"##)
            .unwrap();
        let latest = queue
            .next_timeout(std::time::Duration::from_secs(1))
            .expect("update");
        assert_eq!(latest.version, 3);
        assert!(queue
            .next_timeout(std::time::Duration::from_millis(50))
            .is_none());
        hub.unregister_client(id);
    }
}
