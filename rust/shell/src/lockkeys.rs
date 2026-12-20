//! Lock-key readouts, porting the QML `LockKeys` singleton: Caps and
//! Num are xkb locks read through `redku-wm-hyprland locks` (the
//! keyboard whose flag flipped is the one the key toggled); Scroll,
//! Win and Fn Lock are LED-class sysfs entries read directly. A press
//! publishes through the OSD topic's lock frame; the LED poller only
//! announces changes after seeding, so a mid-session start never pops
//! a readout for a state nobody changed.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

use crate::media::osd::OsdState;

const LEDS_DIR: &str = "/sys/class/leds";
const PROBE_DELAY: Duration = Duration::from_millis(80);
const MAX_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, Default)]
struct BoardSnap {
    caps: bool,
    num: bool,
}

#[derive(Debug, Clone)]
pub struct Board {
    name: String,
    caps: Option<bool>,
    num: Option<bool>,
    main: bool,
}

#[derive(Debug, Clone, Copy)]
struct Hit {
    on: bool,
    main: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollOutcome {
    Publish(bool),
    Retry,
    Quiet,
}

#[derive(Default)]
struct LockState {
    boards: HashMap<String, BoardSnap>,
    boards_primed: bool,
    scroll: HashMap<String, bool>,
    scroll_primed: bool,
    queued_scroll: bool,
    leds: HashMap<(String, String), bool>,
}

/// A compositor lock flag as the providers render it: bool, 1/0, or
/// "true"/"false"; anything else is no reading.
fn flag(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Number(n) if n.as_i64() == Some(1) => Some(true),
        Value::Number(n) if n.as_i64() == Some(0) => Some(false),
        Value::String(s) if s == "true" => Some(true),
        Value::String(s) if s == "false" => Some(false),
        _ => None,
    }
}

fn parse_boards(raw: &[u8]) -> Vec<Board> {
    let Ok(doc) = serde_json::from_slice::<Value>(raw) else {
        return Vec::new();
    };
    let Some(keyboards) = doc.get("keyboards").and_then(Value::as_array) else {
        return Vec::new();
    };
    keyboards
        .iter()
        .filter_map(|board| {
            let name = board.get("name")?.as_str()?.to_string();
            if name.is_empty() {
                return None;
            }
            Some(Board {
                name,
                caps: board.get("capsLock").and_then(flag),
                num: board.get("numLock").and_then(flag),
                main: board.get("main") == Some(&Value::Bool(true)),
            })
        })
        .collect()
}

impl LockState {
    /// Snapshot the boards. `only` restricts which flag updates for
    /// known boards; a board with no snapshot is left out of a
    /// non-adopting retry, so a press keeps its baseline.
    fn remember(&mut self, boards: &[Board], only: Option<&str>, adopt: bool) {
        let mut next: HashMap<String, BoardSnap> = HashMap::new();
        for board in boards {
            match self.boards.get(&board.name) {
                None => {
                    if only.is_some() && !adopt {
                        continue;
                    }
                    next.insert(
                        board.name.clone(),
                        BoardSnap {
                            caps: board.caps == Some(true),
                            num: board.num == Some(true),
                        },
                    );
                }
                Some(prev) => {
                    next.insert(
                        board.name.clone(),
                        BoardSnap {
                            caps: if only == Some("num") {
                                prev.caps
                            } else {
                                board.caps == Some(true)
                            },
                            num: if only == Some("caps") {
                                prev.num
                            } else {
                                board.num == Some(true)
                            },
                        },
                    );
                }
            }
        }
        self.boards = next;
    }

    fn toggled(&self, boards: &[Board], key: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for board in boards {
            let Some(prev) = self.boards.get(&board.name) else {
                continue;
            };
            let Some(now) = board_flag(board, key) else {
                continue;
            };
            let was = if key == "caps" { prev.caps } else { prev.num };
            if was != now {
                hits.push(Hit {
                    on: now,
                    main: board.main,
                });
            }
        }
        hits
    }

    fn unseen(&self, boards: &[Board], key: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for board in boards {
            if self.boards.contains_key(&board.name) {
                continue;
            }
            let Some(now) = board_flag(board, key) else {
                continue;
            };
            hits.push(Hit {
                on: now,
                main: board.main,
            });
        }
        hits
    }

    fn on_scroll_read(&mut self, now: HashMap<String, bool>, attempts: u32) -> ScrollOutcome {
        if !self.scroll_primed {
            self.scroll = now;
            self.scroll_primed = true;
            if self.queued_scroll {
                self.queued_scroll = false;
                return ScrollOutcome::Retry;
            }
            return ScrollOutcome::Quiet;
        }
        let changed: Vec<bool> = now
            .iter()
            .filter_map(|(dev, on)| self.scroll.get(dev).filter(|prev| *prev != on).map(|_| *on))
            .collect();
        let seeded = !self.scroll.is_empty();
        let names = now.len();
        let sole = now.values().next().copied();
        self.scroll = now;
        if let Some(last) = changed.last() {
            return ScrollOutcome::Publish(*last);
        }
        if !seeded && names == 1 {
            if let Some(on) = sole {
                return ScrollOutcome::Publish(on);
            }
        }
        if attempts < MAX_ATTEMPTS && names > 0 {
            return ScrollOutcome::Retry;
        }
        if names == 1 {
            if let Some(on) = sole {
                return ScrollOutcome::Publish(on);
            }
        }
        ScrollOutcome::Quiet
    }

    /// One LED sighting: `Some(on)` when this changes a known LED,
    /// silence on the seeding sighting.
    fn apply_led(&mut self, dev: &str, key: &str, on: bool) -> Option<bool> {
        let id = (dev.to_string(), key.to_string());
        if self.leds.get(&id) == Some(&on) {
            return None;
        }
        let known = self.leds.contains_key(&id);
        self.leds.insert(id, on);
        known.then_some(on)
    }
}

fn board_flag(board: &Board, key: &str) -> Option<bool> {
    if key == "caps" {
        board.caps
    } else {
        board.num
    }
}

fn choose(hits: &[Hit]) -> Hit {
    let mut chosen = hits[0];
    for hit in &hits[1..] {
        if hit.main {
            chosen = *hit;
        }
    }
    chosen
}

/// LEDS_DIR honouring the test seam env override (the brightness
/// script's REDKU_DRM_PATH pattern); production reads /sys/class/leds.
fn leds_dir() -> std::path::PathBuf {
    std::env::var_os("REDKU_LOCKKEYS_LEDS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(LEDS_DIR))
}

/// `/sys/class/leds/*::<suffix>` brightness entries as (device, on).
fn scan_class(suffix: &str) -> Vec<(String, bool)> {
    let marker = format!("::{suffix}");
    let base = leds_dir();
    let Ok(entries) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(dev) = name.strip_suffix(&marker) else {
            continue;
        };
        let path = base.join(&name).join("brightness");
        let Ok(raw) = std::fs::read_to_string(path) else {
            continue;
        };
        out.push((dev.to_string(), raw.trim() == "1"));
    }
    out
}

fn scan_scroll() -> HashMap<String, bool> {
    scan_class("scrolllock").into_iter().collect()
}

pub struct LockKeys {
    state: Mutex<LockState>,
    probe_lock: Mutex<()>,
    osd: Arc<OsdState>,
    wmc: Arc<redku_wm::Client>,
}

impl LockKeys {
    pub fn new(osd: Arc<OsdState>, wmc: Arc<redku_wm::Client>) -> LockKeys {
        LockKeys {
            state: Mutex::new(LockState::default()),
            probe_lock: Mutex::new(()),
            osd,
            wmc,
        }
    }

    /// Seed the snapshots, then watch the Fn/Win LEDs: 1 s while any
    /// such LED exists, 30 s while none does (a keyboard may still
    /// connect later). Runs on its own thread for the daemon's life.
    pub fn start(self: &Arc<LockKeys>) {
        let keys = Arc::clone(self);
        std::thread::spawn(move || {
            let boards = keys.read_boards();
            if !boards.is_empty() {
                let mut state = keys.state.lock().unwrap();
                state.remember(&boards, None, true);
                state.boards_primed = true;
            }
            {
                let mut state = keys.state.lock().unwrap();
                let now = scan_scroll();
                if !now.is_empty() {
                    state.scroll = now;
                }
                state.scroll_primed = true;
                // Seed Caps/Num LED baselines silently (apply_led's
                // first sighting), so a press-time flip is detectable.
                for (suffix, key) in [("capslock", "caps"), ("numlock", "num")] {
                    for (dev, on) in scan_class(suffix) {
                        state.apply_led(&dev, key, on);
                    }
                }
            }
            loop {
                let found = keys.poll_fn_win();
                std::thread::sleep(if found {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(30)
                });
            }
        });
    }

    fn poll_fn_win(&self) -> bool {
        let mut found = false;
        for (suffix, key) in [("fnlock", "fn"), ("winlock", "win")] {
            for (dev, on) in scan_class(suffix) {
                found = true;
                let announce = {
                    let mut state = self.state.lock().unwrap();
                    state.apply_led(&dev, key, on)
                };
                if let Some(on) = announce {
                    self.osd.publish_lock(key, on);
                }
            }
        }
        found
    }

    fn read_boards(&self) -> Vec<Board> {
        match self.wmc.locks() {
            Ok(raw) => parse_boards(&raw),
            Err(_) => Vec::new(),
        }
    }

    /// One press asks for one readout. Spawns the probe so the verb
    /// answers at once; probes serialize on `probe_lock`.
    pub fn request(self: &Arc<LockKeys>, key: &str) {
        let key = key.to_string();
        let keys = Arc::clone(self);
        std::thread::spawn(move || {
            let _guard = keys.probe_lock.lock().unwrap();
            std::thread::sleep(PROBE_DELAY);
            match key.as_str() {
                "scroll" => keys.probe_scroll(),
                "caps" | "num" => keys.probe_boards(&key),
                _ => {}
            }
        });
    }

    /// Caps/Num press probe. A Caps/Num toggle emits no compositor
    /// event a watch stream could refresh a cache from (the provider
    /// refreshes keyboard state only on `activelayout`), so any
    /// cache-first read here returns pre-press flags and the OSD
    /// never fires. A fresh press-time read is therefore required:
    /// sysfs LED brightness where the board exposes it (seeded at
    /// start, re-read on every attempt — no fork), with the provider
    /// fork below as the fallback for boards without LED nodes and
    /// for presses no LED flip explains.
    fn probe_boards(&self, key: &str) {
        if self.probe_boards_led(key) {
            return;
        }
        self.probe_boards_fork(key)
    }

    /// True only when an LED flip was published. Seeds unseen devices
    /// and reports false so the fork fallback re-primes from a fresh
    /// provider read instead of trusting a post-press first sighting.
    fn probe_boards_led(&self, key: &str) -> bool {
        let suffix = match key {
            "caps" => "capslock",
            "num" => "numlock",
            _ => return false,
        };
        if scan_class(suffix).is_empty() {
            return false;
        }
        {
            let mut state = self.state.lock().unwrap();
            let known = state.leds.keys().any(|(_, k)| k == key);
            if !known {
                for (dev, on) in scan_class(suffix) {
                    state.apply_led(&dev, key, on);
                }
                return false;
            }
        }
        let mut attempts: u32 = 0;
        loop {
            let mut flipped: Option<bool> = None;
            {
                let mut state = self.state.lock().unwrap();
                for (dev, on) in scan_class(suffix) {
                    if let Some(on) = state.apply_led(&dev, key, on) {
                        flipped = Some(on);
                    }
                }
                if flipped.is_some() {
                    // The fork-path board baseline no longer matches
                    // reality; force a fresh prime on its next use.
                    state.boards_primed = false;
                }
            }
            if let Some(on) = flipped {
                self.osd.publish_lock(key, on);
                return true;
            }
            if attempts >= MAX_ATTEMPTS {
                return false;
            }
            attempts += 1;
            std::thread::sleep(PROBE_DELAY);
        }
    }

    fn probe_boards_fork(&self, key: &str) {
        {
            let mut state = self.state.lock().unwrap();
            if !state.boards_primed {
                let boards = self.read_boards();
                if !boards.is_empty() {
                    state.remember(&boards, None, true);
                    state.boards_primed = true;
                }
            }
        }
        let mut attempts: u32 = 0;
        loop {
            let boards = self.read_boards();
            if !boards.is_empty() {
                let hits = {
                    let state = self.state.lock().unwrap();
                    state.toggled(&boards, key)
                };
                if !hits.is_empty() {
                    let mut state = self.state.lock().unwrap();
                    state.remember(&boards, Some(key), true);
                    let on = choose(&hits).on;
                    drop(state);
                    self.osd.publish_lock(key, on);
                    return;
                }
                if attempts < MAX_ATTEMPTS {
                    let mut state = self.state.lock().unwrap();
                    state.remember(&boards, Some(key), false);
                    drop(state);
                    attempts += 1;
                    std::thread::sleep(PROBE_DELAY);
                    continue;
                }
                let fresh = {
                    let state = self.state.lock().unwrap();
                    state.unseen(&boards, key)
                };
                {
                    let mut state = self.state.lock().unwrap();
                    state.remember(&boards, Some(key), true);
                }
                if !fresh.is_empty() {
                    self.osd.publish_lock(key, choose(&fresh).on);
                }
                return;
            }
            return;
        }
    }

    fn probe_scroll(&self) {
        let mut attempts: u32 = 0;
        loop {
            let now = scan_scroll();
            let outcome = {
                let mut state = self.state.lock().unwrap();
                state.on_scroll_read(now, attempts)
            };
            match outcome {
                ScrollOutcome::Publish(on) => {
                    self.osd.publish_lock("scroll", on);
                    return;
                }
                ScrollOutcome::Retry => {
                    attempts += 1;
                    std::thread::sleep(PROBE_DELAY);
                    if attempts > MAX_ATTEMPTS + 2 {
                        return;
                    }
                }
                ScrollOutcome::Quiet => return,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn board(name: &str, caps: Option<bool>, num: Option<bool>, main: bool) -> Board {
        Board {
            name: name.to_string(),
            caps,
            num,
            main,
        }
    }

    #[test]
    fn flag_reads_provider_spellings() {
        assert_eq!(flag(&json!(true)), Some(true));
        assert_eq!(flag(&json!(1)), Some(true));
        assert_eq!(flag(&json!("true")), Some(true));
        assert_eq!(flag(&json!(false)), Some(false));
        assert_eq!(flag(&json!(0)), Some(false));
        assert_eq!(flag(&json!("false")), Some(false));
        assert_eq!(flag(&json!(2)), None);
        assert_eq!(flag(&json!(null)), None);
    }

    #[test]
    fn parse_boards_reads_keyboards() {
        let raw = br#"{"keyboards":[{"name":"kbd-a","capsLock":true,"numLock":1,"main":true},{"name":"kbd-b","capsLock":"false","numLock":0},{"capsLock":true}]}"#;
        let boards = parse_boards(raw);
        assert_eq!(boards.len(), 2);
        assert_eq!(boards[0].name, "kbd-a");
        assert_eq!(boards[0].caps, Some(true));
        assert_eq!(boards[0].num, Some(true));
        assert!(boards[0].main);
        assert_eq!(boards[1].caps, Some(false));
        assert!(!boards[1].main);
        assert!(parse_boards(b"garbage").is_empty());
    }

    #[test]
    fn toggled_and_unseen_pick_the_flipped_board() {
        let mut state = LockState::default();
        state.remember(
            &[
                board("kbd-a", Some(false), Some(true), true),
                board("kbd-b", Some(false), Some(false), false),
            ],
            None,
            true,
        );
        let hits = state.toggled(
            &[
                board("kbd-a", Some(false), Some(true), true),
                board("kbd-b", Some(true), Some(false), false),
                board("kbd-c", Some(true), Some(false), true),
            ],
            "caps",
        );
        assert_eq!(hits.len(), 1);
        assert!(hits[0].on);
        let fresh = state.unseen(&[board("kbd-c", Some(true), Some(false), true)], "caps");
        assert_eq!(fresh.len(), 1);
        assert!(choose(&fresh).on);
    }

    #[test]
    fn retry_remember_keeps_new_board_out() {
        let mut state = LockState::default();
        state.remember(&[board("kbd-a", Some(false), None, true)], None, true);
        // Non-adopting retry: the unseen board stays out of the snapshot.
        state.remember(
            &[
                board("kbd-a", Some(true), None, true),
                board("kbd-b", Some(true), None, false),
            ],
            Some("caps"),
            false,
        );
        assert!(state.boards.contains_key("kbd-a"));
        assert!(!state.boards.contains_key("kbd-b"));
        assert!(state.boards["kbd-a"].caps);
    }

    #[test]
    fn scroll_seeds_then_publishes_changes() {
        let mut state = LockState::default();
        let first = state.on_scroll_read(HashMap::from([("kbd".into(), false)]), 0);
        assert_eq!(first, ScrollOutcome::Quiet);
        let same = state.on_scroll_read(HashMap::from([("kbd".into(), false)]), 0);
        assert_eq!(same, ScrollOutcome::Retry);
        let flipped = state.on_scroll_read(HashMap::from([("kbd".into(), true)]), 1);
        assert_eq!(flipped, ScrollOutcome::Publish(true));
    }

    #[test]
    fn led_seeds_silently_then_announces() {
        let mut state = LockState::default();
        assert_eq!(state.apply_led("kbd", "fn", true), None);
        assert_eq!(state.apply_led("kbd", "fn", true), None);
        assert_eq!(state.apply_led("kbd", "fn", false), Some(false));
        assert_eq!(state.apply_led("kbd", "win", true), None);
    }

    #[test]
    fn caps_press_publishes_from_led_without_provider_fork() {
        // Behavioural fail-before (transplants onto HEAD): a fake
        // sysfs LED flips 0->1 while a stub provider reports caps
        // still off. Patched probe publishes from the press-time LED
        // read and never forks the provider; HEAD forks it (count>=1),
        // sees no flip, and publishes nothing.
        let _guard = crate::settings::test_support::env_lock();
        let base = std::env::temp_dir().join(format!("redku-lockled-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let led = base.join("input99::capslock");
        std::fs::create_dir_all(&led).unwrap();
        std::fs::write(led.join("brightness"), "0\n").unwrap();
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let count = base.join("provider-count");
        let stub = bin.join("redku-wm-stubtest");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/bash\necho x >>\"{}\"\necho '{{\"keyboards\":[{{\"name\":\"fake-kbd\",\"capsLock\":false,\"numLock\":false,\"main\":true}}]}}'\n",
                count.display()
            ),
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let saved_path = std::env::var_os("PATH").unwrap_or_default();
        let saved_leds = std::env::var_os("REDKU_LOCKKEYS_LEDS_DIR");
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(&saved_path));
        std::env::set_var("PATH", std::env::join_paths(&paths).unwrap());
        // scan joins <base>/<dev>::capslock/brightness, so the fake
        // leds root is the temp base itself.
        std::env::set_var("REDKU_LOCKKEYS_LEDS_DIR", &base);

        let osd = Arc::new(OsdState::new(Arc::new(crate::topics::StateTopic::new())));
        let keys = LockKeys::new(
            Arc::clone(&osd),
            Arc::new(redku_wm::Client::open_named("stubtest")),
        );
        {
            let mut state = keys.state.lock().unwrap();
            for (dev, on) in scan_class("capslock") {
                state.apply_led(&dev, "caps", on);
            }
            state.remember(
                &[board("fake-kbd", Some(false), Some(false), true)],
                None,
                true,
            );
            state.boards_primed = true;
        }
        std::fs::write(led.join("brightness"), "1\n").unwrap();
        keys.probe_boards("caps");

        let frame = osd.frame_full();
        let forks = std::fs::read_to_string(&count).unwrap_or_default();
        std::env::set_var("PATH", &saved_path);
        match saved_leds {
            Some(v) => std::env::set_var("REDKU_LOCKKEYS_LEDS_DIR", v),
            None => std::env::remove_var("REDKU_LOCKKEYS_LEDS_DIR"),
        }
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(frame["lock"]["key"], json!("caps"), "frame: {frame}");
        assert_eq!(frame["lock"]["on"], json!(true), "frame: {frame}");
        assert!(forks.is_empty(), "provider forked {forks:?}");
    }
}
