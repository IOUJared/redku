//! Battery topic for the GPUI bar (WP10 slice c-battery): an
//! additive `battery` topic whose frame mirrors the QML
//! `Battery.qml` singleton fields, fed by the existing UPower
//! signal forwarder (`network::spawn_upower_signal_stream`, the
//! same one the nightlight power watchers ride; no new D-Bus
//! client here). Each relevant signal re-reads the sysfs power
//! supply, the same source `nightlight::read_power_state` uses,
//! and publishes on change only (`StateTopic` suppresses
//! identical frames).
//!
//! Gating: the topic is registered unconditionally beside the
//! other topics, but the watcher task spawns only under the one
//! bar predicate (`lifecycle::bar_enabled`, captured at
//! registration like the bar-media publisher). Gate off => no
//! forwarder task, no frames, QML owns the bar exactly as today.
//!
//! Field mapping notes (sysfs vs UPower, `Battery.qml` parity):
//! the level pack is the first charging/discharging battery,
//! else the first present one (the singleton's physical-pack
//! fallback; single-pack machines are exact either way).
//! Peripheral batteries (`scope=Device`, e.g. a mouse) are
//! skipped, matching `isLaptopBattery`. `rateW` signs power_now
//! by direction like `changeRate` handling in QML; `capacityWh`
//! is `energy_full_design`; `health` is full/design percent.
//! `low` mirrors the singleton literally (`!charging && pct
//! <= 20`, so an absent battery reports low with pct 0; the
//! segment gates rendering on `present` first).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const BATTERY_TOPIC: &str = "battery";
/// Signal-quiet reconcile cadence: UPower signals normally wake
/// the loop long before this; the bound only covers a missed or
/// absent signal stream.
const FALLBACK_RECONCILE: Duration = Duration::from_secs(60);

/// One sysfs power-supply read, reduced to the `Battery.qml`
/// frame inputs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SupplySnapshot {
    pub present: bool,
    /// Level-pack charge percent, clamped 0..=100.
    pub pct: i32,
    /// Level-pack status, lowercased (`discharging`, ...).
    pub status: String,
    /// AC adapter online, or no adapter at all (QML reads AC).
    pub on_ac: bool,
    /// Signed rate in watts (negative discharging), per QML.
    pub rate_w: f64,
    pub capacity_wh: f64,
    pub health: i32,
    pub health_supported: bool,
    /// Seconds to full (charging) or empty (discharging); 0 when
    /// unknown, matching QML's `> 0` has-time checks.
    pub seconds: i64,
}

struct Pack {
    pct: i32,
    status: String,
    power_now_uw: i64,
    energy_full_uw_h: i64,
    energy_design_uw_h: i64,
    time_to_full_min: i64,
    time_to_empty_min: i64,
}

fn parse_i64(text: &str) -> i64 {
    text.trim().parse().unwrap_or(0)
}

/// Read every supply under `root` (`nightlight::read_trim` is
/// the shared file reader). Entries are visited in name order
/// so the pack pick is deterministic.
pub fn snapshot_from_root(root: &Path) -> SupplySnapshot {
    let mut snap = SupplySnapshot::default();
    let Ok(read) = std::fs::read_dir(root) else {
        snap.on_ac = true;
        return snap;
    };
    let mut dirs: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
    dirs.sort();
    let mut have_ac = false;
    let mut ac_online = false;
    let mut packs: Vec<Pack> = Vec::new();
    for dir in dirs {
        let read = |name: &str| crate::nightlight::read_trim(&dir.join(name));
        match read("type").as_str() {
            "Mains" => {
                have_ac = true;
                if read("online") == "1" {
                    ac_online = true;
                }
            }
            "Battery" => {
                if read("scope").eq_ignore_ascii_case("Device") {
                    continue;
                }
                if read("present") != "1" {
                    continue;
                }
                packs.push(Pack {
                    pct: parse_i64(&read("capacity")).clamp(0, 100) as i32,
                    status: read("status").to_lowercase(),
                    power_now_uw: parse_i64(&read("power_now")),
                    energy_full_uw_h: parse_i64(&read("energy_full")),
                    energy_design_uw_h: parse_i64(&read("energy_full_design")),
                    time_to_full_min: parse_i64(&read("time_to_full_now")),
                    time_to_empty_min: parse_i64(&read("time_to_empty_now")),
                });
            }
            _ => {}
        }
    }
    snap.on_ac = !have_ac || ac_online;
    let Some(pack) = packs
        .iter()
        .find(|p| p.status == "charging" || p.status == "discharging")
        .or_else(|| packs.first())
    else {
        return snap;
    };
    snap.present = true;
    snap.pct = pack.pct;
    snap.status = pack.status.clone();
    let rate = pack.power_now_uw as f64 / 1_000_000.0;
    snap.rate_w = match pack.status.as_str() {
        "discharging" => -rate,
        "charging" => rate,
        _ => 0.0,
    };
    let design_wh = pack.energy_design_uw_h as f64 / 1_000_000.0;
    let full_wh = pack.energy_full_uw_h as f64 / 1_000_000.0;
    snap.capacity_wh = if design_wh > 0.0 { design_wh } else { full_wh };
    snap.health_supported = design_wh > 0.0 && full_wh > 0.0;
    if snap.health_supported {
        snap.health = (full_wh * 100.0 / design_wh).round() as i32;
    }
    snap.seconds = match pack.status.as_str() {
        "charging" => pack.time_to_full_min.saturating_mul(60),
        "discharging" => pack.time_to_empty_min.saturating_mul(60),
        _ => 0,
    };
    snap
}

/// The `battery` topic frame, mirroring `Battery.qml` fields
/// one for one. `stateLabel` carries the singleton's English
/// source strings (QML wraps them in `I18n.tr` at render; the
/// GPUI segment reads only pct/present/low today).
pub fn frame_from_snapshot(snap: &SupplySnapshot) -> Value {
    let charging = snap.status == "charging";
    let full = snap.status == "full" || snap.pct >= 100;
    let discharging = snap.status == "discharging";
    let low = !charging && snap.pct <= 20;
    let has_time = snap.seconds > 0 && (charging || discharging);
    let state_label = if charging {
        "Charging"
    } else if full {
        if snap.on_ac {
            "On AC · Full"
        } else {
            "Full"
        }
    } else if discharging {
        "Discharging"
    } else if snap.on_ac {
        "On AC"
    } else {
        "Not charging"
    };
    json!({
        "present": snap.present,
        "pct": snap.pct,
        "frac": snap.pct as f64 / 100.0,
        "charging": charging,
        "full": full,
        "discharging": discharging,
        "low": low,
        "onAc": snap.on_ac,
        "rateW": snap.rate_w,
        "capacityWh": snap.capacity_wh,
        "healthSupported": snap.health_supported,
        "health": snap.health,
        "hasTime": has_time,
        "seconds": snap.seconds,
        "stateLabel": state_label,
    })
}

/// Watch loop: publish, then wait for the next UPower signal or
/// the fallback reconcile. The `if events` guard is load-bearing
/// (the nightlight spin fix): a closed channel's `recv`
/// resolves `None` immediately, so an unguarded select branch
/// would win every round and re-read sysfs in a hot loop. On
/// close the branch disables itself and the loop parks on the
/// fallback timer. `step` is the sysfs re-read + frame build,
/// injected so the closed-channel behaviour is testable.
async fn battery_loop<F>(
    mut sig_rx: tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    mut events: bool,
    topic: Arc<StateTopic>,
    mut step: F,
) where
    F: FnMut() -> Value,
{
    loop {
        topic.publish_json(&step());
        tokio::select! {
            sig = sig_rx.recv(), if events => {
                match sig {
                    Some(_) => {}
                    None => { events = false; }
                }
            }
            _ = tokio::time::sleep(FALLBACK_RECONCILE) => {}
        }
    }
}

async fn watch_battery(topic: Arc<StateTopic>) {
    let (sig_tx, sig_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
    let events = crate::network::spawn_upower_signal_stream(sig_tx).await;
    let root = PathBuf::from(crate::nightlight::POWER_SUPPLY_ROOT);
    battery_loop(sig_rx, events, topic, move || {
        frame_from_snapshot(&snapshot_from_root(&root))
    })
    .await;
}

/// Register the `battery` topic; spawn its watcher only under
/// the bar predicate (captured at registration, restart-to-toggle
/// like the other `REDKU_SHELL_UI_*` gates).
pub fn register_bar_battery(daemon: &Daemon) {
    let topic = daemon.register_topic(BATTERY_TOPIC);
    if crate::lifecycle::bar_enabled() {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(watch_battery(topic));
            }
            Err(_) => {
                eprintln!(
                    "redku-shell: battery topic registered without a runtime; \
                     the GPUI bar battery segment stays dark"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn write_supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, body) in files {
            std::fs::write(dir.join(file), format!("{body}\n")).unwrap();
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "redku-battery-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn golden_frame_discharging() {
        let root = temp_root("discharging");
        write_supply(
            &root,
            "BAT0",
            &[
                ("type", "Battery"),
                ("present", "1"),
                ("status", "Discharging"),
                ("capacity", "82"),
                ("power_now", "15000000"),
                ("energy_full", "40000000"),
                ("energy_full_design", "50000000"),
                ("time_to_empty_now", "120"),
            ],
        );
        write_supply(&root, "AC0", &[("type", "Mains"), ("online", "0")]);
        let frame = frame_from_snapshot(&snapshot_from_root(&root));
        assert_eq!(frame["present"], true);
        assert_eq!(frame["pct"], 82);
        assert_eq!(frame["frac"], 0.82);
        assert_eq!(frame["charging"], false);
        assert_eq!(frame["discharging"], true);
        assert_eq!(frame["full"], false);
        assert_eq!(frame["low"], false);
        assert_eq!(frame["onAc"], false);
        assert_eq!(frame["rateW"], -15.0);
        assert_eq!(frame["capacityWh"], 50.0);
        assert_eq!(frame["healthSupported"], true);
        assert_eq!(frame["health"], 80);
        assert_eq!(frame["hasTime"], true);
        assert_eq!(frame["seconds"], 7200);
        assert_eq!(frame["stateLabel"], "Discharging");
    }

    #[test]
    fn golden_frame_no_battery_is_ac_and_absent() {
        // Desktop: only a peripheral (Device-scope) battery plus
        // mains. QML reads present=false and onAc=true.
        let root = temp_root("absent");
        write_supply(
            &root,
            "hidpp_battery_0",
            &[
                ("type", "Battery"),
                ("scope", "Device"),
                ("present", "1"),
                ("status", "Discharging"),
                ("capacity", "55"),
            ],
        );
        write_supply(&root, "AC0", &[("type", "Mains"), ("online", "1")]);
        let frame = frame_from_snapshot(&snapshot_from_root(&root));
        assert_eq!(frame["present"], false);
        assert_eq!(frame["pct"], 0);
        assert_eq!(frame["onAc"], true);
        assert_eq!(frame["discharging"], false);
        assert_eq!(frame["stateLabel"], "On AC");
    }

    #[test]
    fn golden_frame_charging_low_and_full_rules() {
        // Charging at 10%: not low (QML low requires !charging).
        let root = temp_root("charging");
        write_supply(
            &root,
            "BAT0",
            &[
                ("type", "Battery"),
                ("present", "1"),
                ("status", "Charging"),
                ("capacity", "10"),
                ("power_now", "20000000"),
                ("time_to_full_now", "90"),
            ],
        );
        let frame = frame_from_snapshot(&snapshot_from_root(&root));
        assert_eq!(frame["charging"], true);
        assert_eq!(frame["low"], false);
        assert_eq!(frame["rateW"], 20.0);
        assert_eq!(frame["hasTime"], true);
        assert_eq!(frame["seconds"], 5400);
        assert_eq!(frame["stateLabel"], "Charging");

        // Full on AC: the singleton's combined label.
        let root = temp_root("full");
        write_supply(
            &root,
            "BAT0",
            &[
                ("type", "Battery"),
                ("present", "1"),
                ("status", "Full"),
                ("capacity", "100"),
            ],
        );
        write_supply(&root, "AC0", &[("type", "Mains"), ("online", "1")]);
        let frame = frame_from_snapshot(&snapshot_from_root(&root));
        assert_eq!(frame["full"], true);
        assert_eq!(frame["low"], false);
        assert_eq!(frame["stateLabel"], "On AC · Full");
    }

    #[tokio::test]
    async fn loop_closed_signal_channel_does_not_spin() {
        // The forwarder died before the loop started (sender
        // dropped): the gated recv resolves None once, disables
        // itself, and the loop parks on the fallback timer. An
        // unguarded loop would re-step thousands of times here.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        drop(tx);
        let steps = Arc::new(Mutex::new(0usize));
        let counting = Arc::clone(&steps);
        let topic = Arc::new(StateTopic::new());
        let mut handle = tokio::spawn(battery_loop(rx, true, topic, move || {
            *counting.lock().unwrap() += 1;
            json!({"present": false})
        }));
        let outcome = tokio::time::timeout(Duration::from_millis(400), &mut handle).await;
        assert!(
            outcome.is_err(),
            "loop must park on the fallback timer, not exit or spin"
        );
        let runs = *steps.lock().unwrap();
        assert!(
            runs <= 3,
            "closed channel re-stepped {runs} times in 400ms (spin)"
        );
    }
}
