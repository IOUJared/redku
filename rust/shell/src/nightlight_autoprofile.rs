//! Auto Power Saver on battery (autoprofile.go): pure step + signal
//! predicate; the watcher reconciles on UPower/PPD signals with a 5-minute
//! fallback when the event source is unavailable.

use std::sync::Arc;
use std::time::Duration;

use crate::nightlight::powerprofiles::{PowerProfilesState, PP_PATH, PROPS_IFACE};
use crate::nightlight::{perf_flag, read_power_state};

pub const PP_SAVER: &str = "power-saver";
pub const AUTO_PROFILE_RECONCILE: Duration = Duration::from_secs(300);
pub const UPOWER_PATH: &str = "/org/freedesktop/UPower";

#[derive(Default)]
pub struct AutoProfile {
    saved: String,
    active: bool,
}

impl AutoProfile {
    pub fn step(
        &mut self,
        enabled: bool,
        on_battery: bool,
        current: &str,
        avail: &[String],
    ) -> String {
        let has_saver = avail.iter().any(|p| p == PP_SAVER);
        if enabled && has_saver && on_battery {
            if self.active {
                return String::new();
            }
            self.active = true;
            if current != PP_SAVER {
                self.saved = current.to_string();
                return PP_SAVER.to_string();
            }
            self.saved = String::new();
            return String::new();
        }
        if self.active {
            self.active = false;
            let restore = std::mem::take(&mut self.saved);
            if !restore.is_empty() && current == PP_SAVER {
                return restore;
            }
        }
        String::new()
    }
}

/// Go `(*dbus.Signal)` predicate over (path, member); None reads false.
pub fn power_state_signal(sig: Option<(&str, &str)>) -> bool {
    let Some((path, name)) = sig else {
        return false;
    };
    if path == PP_PATH {
        return name == format!("{PROPS_IFACE}.PropertiesChanged");
    }
    path.starts_with(UPOWER_PATH)
        && (name == format!("{PROPS_IFACE}.PropertiesChanged")
            || name == "org.freedesktop.UPower.DeviceAdded"
            || name == "org.freedesktop.UPower.DeviceRemoved")
}

pub async fn watch_auto_power_saver() {
    let Some(pp) = crate::nightlight::powerprofiles::pp_state() else {
        return;
    };
    watch_auto_power_saver_with(pp).await
}

async fn watch_auto_power_saver_with(pp: Arc<PowerProfilesState>) {
    let (sig_tx, mut sig_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
    let mut events_healthy = crate::network::spawn_upower_signal_stream(sig_tx).await;
    let mut a = AutoProfile::default();
    let mut prev_ac = true;
    let mut first = true;

    async fn reconcile(
        pp: &PowerProfilesState,
        a: &mut AutoProfile,
        prev_ac: &mut bool,
        first: &mut bool,
    ) {
        let st = read_power_state();
        let on_battery = st.present && st.discharging;
        let on_ac = !on_battery;
        let active = pp.active_profile().await;
        if !*first && on_ac != *prev_ac {
            pp.note_ac_flip();
        }
        let mut to = a.step(
            perf_flag("autoPowerSaverOnBattery"),
            on_battery,
            &active,
            &pp.profiles().await.unwrap_or_default(),
        );
        if to.is_empty() && !*first && on_ac && !*prev_ac {
            let saved = pp.read_persisted();
            if !saved.is_empty() && saved != active {
                to = saved;
            }
        }
        if pp.game_mode_active() {
            to = String::new();
        }
        if !to.is_empty() {
            if let Err(e) = pp.set_profile(&to).await {
                eprintln!("redku-shell: auto power profile: set {to:?} failed: {e}");
            }
        }
        *prev_ac = on_ac;
        *first = false;
    }

    reconcile(&pp, &mut a, &mut prev_ac, &mut first).await;
    loop {
        match wait_auto_profile_wake(&mut sig_rx, events_healthy, AUTO_PROFILE_RECONCILE).await {
            AutoProfileWake::Signal(sig) => {
                match sig {
                    Some((path, member)) => {
                        if !power_state_signal(Some((&path, &member))) {
                            continue;
                        }
                    }
                    None => {
                        events_healthy = false;
                    }
                }
                reconcile(&pp, &mut a, &mut prev_ac, &mut first).await;
            }
            AutoProfileWake::Timer => {
                if events_healthy {
                    continue;
                }
                reconcile(&pp, &mut a, &mut prev_ac, &mut first).await;
            }
        }
    }
}

enum AutoProfileWake {
    Signal(Option<(String, String)>),
    Timer,
}

/// Waits for the next UPower signal or the reconcile timer, whichever
/// comes first. `events_healthy` gates the signal branch: a closed
/// channel's recv resolves immediately, so an unguarded branch would
/// win every round and starve the timer.
async fn wait_auto_profile_wake(
    sig_rx: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    events_healthy: bool,
    timeout: Duration,
) -> AutoProfileWake {
    tokio::select! {
        sig = sig_rx.recv(), if events_healthy => AutoProfileWake::Signal(sig),
        _ = tokio::time::sleep(timeout) => AutoProfileWake::Timer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_lifecycle() {
        let saver: Vec<String> = ["performance", "balanced", "power-saver"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let seq: &[(&str, bool, bool, &str, &str)] = &[
            ("boot on AC: no switch", true, false, "balanced", ""),
            (
                "unplug: switch to saver, save balanced",
                true,
                true,
                "balanced",
                "power-saver",
            ),
            (
                "still on battery: no re-switch",
                true,
                true,
                "power-saver",
                "",
            ),
            (
                "manual perf on battery: left alone",
                true,
                true,
                "performance",
                "",
            ),
            (
                "plug in after manual change: do not restore",
                true,
                false,
                "performance",
                "",
            ),
            (
                "unplug again: switch, save balanced",
                true,
                true,
                "balanced",
                "power-saver",
            ),
            (
                "plug in, still saver: restore balanced",
                true,
                false,
                "power-saver",
                "balanced",
            ),
            ("on AC idle: nothing", true, false, "balanced", ""),
        ];
        let mut a = AutoProfile::default();
        for (name, enabled, on_bat, current, want) in seq {
            assert_eq!(a.step(*enabled, *on_bat, current, &saver), *want, "{name}");
        }
    }

    #[test]
    fn step_guards() {
        let saver = vec!["balanced".to_string(), "power-saver".to_string()];
        let mut off = AutoProfile::default();
        assert_eq!(off.step(true, true, "balanced", &saver), "power-saver");
        assert_eq!(off.step(false, true, "power-saver", &saver), "balanced");

        let mut no_saver = AutoProfile::default();
        assert_eq!(
            no_saver.step(
                true,
                true,
                "balanced",
                &["balanced".to_string(), "performance".to_string()]
            ),
            ""
        );
        let mut disabled = AutoProfile::default();
        assert_eq!(disabled.step(false, true, "balanced", &saver), "");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn closed_signal_channel_parks_on_reconcile_timer() {
        // No system bus: the sender is dropped before the loop starts.
        // Each wake must come from the timer branch, never from the
        // closed channel resolving immediately.
        let (sig_tx, mut sig_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        drop(sig_tx);
        let mut healthy = false;
        let mut timers = 0;
        let started = std::time::Instant::now();
        for _ in 0..3 {
            match wait_auto_profile_wake(&mut sig_rx, healthy, Duration::from_millis(10)).await {
                AutoProfileWake::Timer => timers += 1,
                AutoProfileWake::Signal(None) => healthy = false,
                AutoProfileWake::Signal(Some(_)) => panic!("unexpected signal on closed channel"),
            }
        }
        assert_eq!(timers, 3, "closed channel won rounds instead of the timer");
        assert!(
            started.elapsed() >= Duration::from_millis(20),
            "three 10 ms timer waits elapsed in {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn signal_predicate() {
        let pc = format!("{PROPS_IFACE}.PropertiesChanged");
        assert!(power_state_signal(Some((PP_PATH, &pc))));
        assert!(power_state_signal(Some((UPOWER_PATH, &pc))));
        assert!(power_state_signal(Some((
            "/org/freedesktop/UPower/devices/battery_BAT0",
            &pc
        ))));
        assert!(power_state_signal(Some((
            UPOWER_PATH,
            "org.freedesktop.UPower.DeviceAdded"
        ))));
        assert!(!power_state_signal(Some(("/org/example", &pc))));
        assert!(!power_state_signal(Some((
            UPOWER_PATH,
            "org.freedesktop.UPower.Sleeping"
        ))));
        assert!(!power_state_signal(None));
    }
}
