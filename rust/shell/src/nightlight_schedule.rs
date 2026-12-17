//! Night-light schedule (nightlight_schedule.go): mode/margin/clock window,
//! persisted beside the temp file; tick edges compare against the last
//! desire the schedule itself sent.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::nightlight::civiltime::{now_local, CivilTime};
use crate::nightlight::sun;
use crate::nightlight::{NightlightState, ERR_NIGHTLIGHT_SCHEDULE};

pub const SCHED_OFF: &str = "off";
pub const SCHED_SUN: &str = "sun";
pub const SCHED_CLOCK: &str = "clock";

#[allow(dead_code)]
pub const NL_TICK_EVERY: Duration = Duration::from_secs(300);
pub const NL_SUN_DATA_RECONCILE: Duration = Duration::from_secs(300);
pub const NL_SLOW_RECONCILE: Duration = Duration::from_secs(24 * 3600);
pub const NL_DEFAULT_MARGIN_MIN: i64 = 60;
pub const NL_DEFAULT_CLOCK_START: i64 = 22 * 60;
pub const NL_DEFAULT_CLOCK_STOP: i64 = 7 * 60;

#[derive(Default)]
pub struct SchedState {
    pub mode: String,
    pub margin_min: i64,
    pub start_min: i64,
    pub stop_min: i64,
    pub last_desire: bool,
    /// Schedule changes that still owe one reconcile against the
    /// backend's real state (a manual toggle may have moved it).
    pub armed: u64,
}

impl SchedState {
    pub fn new() -> SchedState {
        SchedState {
            mode: SCHED_OFF.to_string(),
            margin_min: NL_DEFAULT_MARGIN_MIN,
            start_min: NL_DEFAULT_CLOCK_START,
            stop_min: NL_DEFAULT_CLOCK_STOP,
            last_desire: false,
            armed: 0,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct NightlightScheduleFile {
    pub mode: String,
    #[serde(rename = "marginMin")]
    pub margin_min: i64,
    #[serde(rename = "startMin")]
    pub start_min: Option<i64>,
    #[serde(rename = "stopMin")]
    pub stop_min: Option<i64>,
}

pub fn in_clock_window(now: CivilTime, start: i64, stop: i64) -> bool {
    let m = now.minute_of_day();
    if start == stop {
        return true;
    }
    if start < stop {
        m >= start && m < stop
    } else {
        m >= start || m < stop
    }
}

pub fn clamp_clock_min(m: i64) -> i64 {
    m.clamp(0, 23 * 60 + 59)
}

pub fn load_schedule(n: &NightlightState) {
    let path = n.sched_file().to_path_buf();
    let Ok(body) = std::fs::read(&path) else {
        return;
    };
    let Ok(mut s) = serde_json::from_slice::<NightlightScheduleFile>(&body) else {
        return;
    };
    if s.mode != SCHED_SUN && s.mode != SCHED_CLOCK {
        s.mode = SCHED_OFF.to_string();
    }
    if s.margin_min < 0 {
        s.margin_min = 0;
    }
    let mut st = n.sched_lock();
    st.mode = s.mode;
    st.margin_min = s.margin_min;
    if let Some(v) = s.start_min {
        st.start_min = clamp_clock_min(v);
    }
    if let Some(v) = s.stop_min {
        st.stop_min = clamp_clock_min(v);
    }
    st.last_desire = false;
    if st.mode != SCHED_OFF {
        st.armed += 1;
    }
}

pub fn set_schedule(
    n: &NightlightState,
    mode: &str,
    margin_min: Option<i64>,
    start_min: Option<i64>,
    stop_min: Option<i64>,
) -> Result<(), String> {
    if mode != SCHED_OFF && mode != SCHED_SUN && mode != SCHED_CLOCK {
        return Err(ERR_NIGHTLIGHT_SCHEDULE.to_string());
    }
    let _action = n.sched_action_lock();
    let out = {
        let mut st = n.sched_lock();
        let new_margin = match margin_min {
            Some(m) if m >= 0 => m,
            _ => st.margin_min,
        };
        let new_start = match start_min {
            Some(v) => clamp_clock_min(v),
            None => st.start_min,
        };
        let new_stop = match stop_min {
            Some(v) => clamp_clock_min(v),
            None => st.stop_min,
        };
        let changed = mode != st.mode
            || new_margin != st.margin_min
            || new_start != st.start_min
            || new_stop != st.stop_min;
        if mode != st.mode {
            st.last_desire = false;
        }
        st.mode = mode.to_string();
        st.margin_min = new_margin;
        st.start_min = new_start;
        st.stop_min = new_stop;
        if changed && mode != SCHED_OFF {
            st.armed += 1;
        }
        NightlightScheduleFile {
            mode: st.mode.clone(),
            margin_min: st.margin_min,
            start_min: Some(st.start_min),
            stop_min: Some(st.stop_min),
        }
    };
    let path = n.sched_file();
    if !path.as_os_str().is_empty() {
        let body = serde_json::to_vec(&out).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, body).map_err(|e| e.to_string())?;
    }
    drop(_action);
    n.kick_schedule();
    Ok(())
}

pub fn next_clock_schedule_edge(now: CivilTime, start: i64, stop: i64) -> Duration {
    if start == stop {
        return NL_SLOW_RECONCILE;
    }
    next_minute_edge(now, &[start, stop])
}

pub fn next_minute_edge(now: CivilTime, minutes: &[i64]) -> Duration {
    let mut best = NL_SLOW_RECONCILE;
    for &minute in minutes {
        for day in 0..=1i64 {
            let date = now.add_days(day);
            let at = CivilTime::new(
                date.year,
                date.month,
                date.day,
                (minute / 60) as u32,
                (minute % 60) as u32,
                0,
            );
            let diff = at.epoch_secs() - now.epoch_secs();
            if diff <= 0 {
                continue;
            }
            let wait = Duration::from_secs(diff as u64);
            if wait < best {
                best = wait;
            }
        }
    }
    best
}

pub fn next_sun_schedule_edge(
    now: CivilTime,
    sunrise: CivilTime,
    sunset: CivilTime,
    margin_secs: i64,
) -> Duration {
    let mut best = NL_SLOW_RECONCILE;
    for day in 0..=1i64 {
        let date = now.add_days(day);
        let rise = CivilTime::new(
            date.year,
            date.month,
            date.day,
            sunrise.hour,
            sunrise.minute,
            0,
        )
        .epoch_secs()
            - margin_secs;
        let set = CivilTime::new(
            date.year,
            date.month,
            date.day,
            sunset.hour,
            sunset.minute,
            0,
        )
        .epoch_secs()
            + margin_secs;
        for at in [rise, set] {
            let diff = at - now.epoch_secs();
            if diff > 0 {
                let wait = Duration::from_secs(diff as u64);
                if wait < best {
                    best = wait;
                }
            }
        }
    }
    best
}

pub fn next_schedule_wait(n: &NightlightState, now: CivilTime) -> Duration {
    let (mode, margin, start, stop) = {
        let st = n.sched_lock();
        (st.mode.clone(), st.margin_min, st.start_min, st.stop_min)
    };
    match mode.as_str() {
        SCHED_CLOCK => next_clock_schedule_edge(now, start, stop),
        SCHED_SUN => match sun::day_sun().window() {
            None => NL_SUN_DATA_RECONCILE,
            Some((sr, ss)) => next_sun_schedule_edge(now, sr, ss, margin * 60),
        },
        _ => NL_SLOW_RECONCILE,
    }
}

pub fn tick_schedule(n: &NightlightState) {
    tick_schedule_at(n, now_local())
}

/// Evaluate the schedule against a supplied wall clock. Tests drive the
/// edge loop through this with the `now` they captured, so a real clock
/// crossing a minute boundary mid-test cannot flip the window.
pub fn tick_schedule_at(n: &NightlightState, now: CivilTime) {
    let _action = n.sched_action_lock();
    let (mode, margin, start, stop, last, armed) = {
        let st = n.sched_lock();
        (
            st.mode.clone(),
            st.margin_min,
            st.start_min,
            st.stop_min,
            st.last_desire,
            st.armed,
        )
    };
    let want = match mode.as_str() {
        SCHED_SUN => {
            let Some((sr, ss)) = sun::day_sun().window() else {
                return;
            };
            sun::in_nocturnal_window(now, sr, ss, margin * 60)
        }
        SCHED_CLOCK => in_clock_window(now, start, stop),
        _ => return,
    };
    if armed != 0 {
        // One reconcile against the backend's real state: a manual
        // toggle (or a boot-restore marker) may have moved it since
        // the schedule last spoke. A stale snapshot acts on nothing.
        {
            let st = n.sched_lock();
            if st.mode != mode || st.armed != armed {
                return;
            }
        }
        if want != n.running() || (!want && n.marker_enabled()) {
            let err = if want {
                n.intent(&["on"])
            } else {
                n.intent(&["off"])
            };
            if err.is_err() {
                // Retry next tick: the arm stays.
                return;
            }
        }
        let mut st = n.sched_lock();
        if st.armed == armed {
            st.armed = 0;
            st.last_desire = want;
        }
        return;
    }
    if want == last {
        return;
    }
    let err = if want {
        n.intent(&["on"])
    } else {
        n.intent(&["off"])
    };
    if err.is_err() {
        // Retry next tick: do not record an action that did not land.
        return;
    }
    n.sched_lock().last_desire = want;
}

pub async fn run_schedule_loop(n: std::sync::Arc<NightlightState>) {
    loop {
        tick_schedule(&n);
        let wait = next_schedule_wait(&n, now_local());
        tokio::select! {
            _ = n.kick_notify().notified() => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nightlight::civiltime::CivilTime;
    use crate::topics::StateTopic;
    use std::sync::Arc;

    fn state_in(dir: &std::path::Path) -> NightlightState {
        NightlightState::with_paths(
            Arc::new(StateTopic::new()),
            dir.to_path_buf(),
            dir.join("redku-nightlight"),
            Arc::new(|| "hyprsunset".to_string()),
            "redku-cmd-nightlight".to_string(),
        )
    }

    #[test]
    fn clock_window_cases() {
        let at = |h: u32, m: u32| CivilTime::new(2026, 1, 1, h, m, 0);
        assert!(in_clock_window(at(22, 0), 22 * 60, 7 * 60));
        assert!(!in_clock_window(at(7, 0), 22 * 60, 7 * 60));
        assert!(in_clock_window(at(3, 30), 22 * 60, 7 * 60));
        assert!(!in_clock_window(at(12, 0), 22 * 60, 7 * 60));
        assert!(
            in_clock_window(at(9, 15), 500, 500),
            "equal bounds mean all day"
        );
        assert!(in_clock_window(at(9, 0), 8 * 60, 10 * 60));
        assert!(!in_clock_window(at(10, 0), 8 * 60, 10 * 60));
    }

    #[test]
    fn next_edges() {
        let now = CivilTime::new(2026, 1, 1, 21, 30, 15);
        assert_eq!(
            next_clock_schedule_edge(now, 22 * 60, 7 * 60),
            Duration::from_secs(29 * 60 + 45)
        );
        assert_eq!(
            next_clock_schedule_edge(now, 22 * 60, 22 * 60),
            NL_SLOW_RECONCILE
        );
        let sunrise = CivilTime::new(2026, 1, 1, 6, 30, 0);
        let sunset = CivilTime::new(2026, 1, 1, 19, 30, 0);
        let sun_now = CivilTime::new(2026, 1, 1, 18, 15, 0);
        assert_eq!(
            next_sun_schedule_edge(sun_now, sunrise, sunset, 3600),
            Duration::from_secs(2 * 3600 + 15 * 60)
        );
    }

    #[test]
    fn schedule_round_trip_and_clamp() {
        let dir = tempfile();
        let n = state_in(&dir);
        assert_eq!(n.schedule_mode(), SCHED_OFF);
        n.set_schedule(SCHED_SUN, Some(30), None, None).unwrap();
        assert_eq!(n.schedule_mode(), SCHED_SUN);
        let m = state_in(&dir);
        assert_eq!(m.schedule_mode(), SCHED_SUN);
        assert_eq!(m.sched_lock().margin_min, 30);
        assert!(n.set_schedule("eclipse", None, None, None).is_err());

        let start = 21 * 60 + 30;
        let stop = 6 * 60 + 45;
        n.set_schedule(SCHED_CLOCK, None, Some(start), Some(stop))
            .unwrap();
        let m2 = state_in(&dir);
        assert_eq!(m2.sched_lock().start_min, start);
        assert_eq!(m2.sched_lock().stop_min, stop);
        n.set_schedule(SCHED_CLOCK, None, Some(9999), None).unwrap();
        assert_eq!(n.sched_lock().start_min, 23 * 60 + 59);
    }

    #[test]
    fn frame_carries_clock() {
        let dir = tempfile();
        let topic = Arc::new(StateTopic::new());
        let n = NightlightState::with_paths(
            topic.clone(),
            dir.clone(),
            dir.join("redku-nightlight"),
            Arc::new(|| "hyprsunset".to_string()),
            "redku-cmd-nightlight".to_string(),
        );
        n.set_schedule(SCHED_CLOCK, None, Some(21 * 60 + 15), Some(6 * 60 + 30))
            .unwrap();
        let v = n.frame_value(false);
        assert_eq!(v["schedule"], "clock");
        assert_eq!(v["startAt"], 21 * 60 + 15);
        assert_eq!(v["stopAt"], 6 * 60 + 30);
        let _ = topic;
    }

    fn logging_state(
        dir: &std::path::Path,
    ) -> (NightlightState, std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let log = dir.join("script.log");
        let marker = dir.join("redku-nightlight-enabled");
        let shim = dir.join("fake-nightlight");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\nif [ \"$1\" = off ]; then rm -f \"{}\"; fi\n",
                log.display(),
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        let n = NightlightState::with_paths(
            Arc::new(StateTopic::new()),
            dir.to_path_buf(),
            dir.join("redku-nightlight"),
            Arc::new(|| "hyprsunset".to_string()),
            shim.to_string_lossy().into_owned(),
        );
        (n, log, marker)
    }

    fn script_calls(log: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(|l| l.to_string())
            .collect()
    }

    #[test]
    fn schedule_load_arms_and_tick_reconciles() {
        let dir = tempfile();
        // A loaded schedule owes one reconcile against the real
        // backend state (off here), even though no edge was crossed.
        std::fs::write(
            dir.join("redku-nightlight-schedule.json"),
            "{\"mode\":\"clock\",\"marginMin\":60,\"startMin\":1320,\"stopMin\":420}",
        )
        .unwrap();
        let (n, log, _marker) = logging_state(&dir);
        assert_eq!(n.sched_lock().armed, 1);
        tick_schedule_at(&n, CivilTime::new(2026, 1, 1, 23, 0, 0));
        assert_eq!(script_calls(&log), ["on"]);
        let st = n.sched_lock();
        assert_eq!(st.armed, 0);
        assert!(st.last_desire);
    }

    #[test]
    fn armed_tick_drops_boot_marker_in_daylight() {
        let dir = tempfile();
        let (n, log, marker) = logging_state(&dir);
        std::fs::write(&marker, "").unwrap();
        n.set_schedule(SCHED_CLOCK, Some(60), Some(22 * 60), Some(7 * 60))
            .unwrap();
        assert_eq!(n.sched_lock().armed, 1);
        tick_schedule_at(&n, CivilTime::new(2026, 1, 1, 12, 0, 0));
        assert_eq!(script_calls(&log), ["off"]);
        assert!(!marker.exists());
        assert_eq!(n.sched_lock().armed, 0);
    }

    #[test]
    fn bounds_only_edit_rearms_but_noop_save_does_not() {
        let dir = tempfile();
        let (n, log, _marker) = logging_state(&dir);
        let night = CivilTime::new(2026, 1, 1, 23, 0, 0);
        n.set_schedule(SCHED_CLOCK, Some(60), Some(22 * 60), Some(7 * 60))
            .unwrap();
        tick_schedule_at(&n, night);
        assert_eq!(script_calls(&log), ["on"]);
        // Steady state: no edge, no arm, no call.
        tick_schedule_at(&n, night);
        assert_eq!(script_calls(&log), ["on"]);
        // A no-op save keeps a manual toggle: still no arm.
        n.set_schedule(SCHED_CLOCK, Some(60), Some(22 * 60), Some(7 * 60))
            .unwrap();
        assert_eq!(n.sched_lock().armed, 0);
        tick_schedule_at(&n, night);
        assert_eq!(script_calls(&log), ["on"]);
        // A bounds-only edit re-arms one reconcile.
        n.set_schedule(SCHED_CLOCK, Some(30), None, None).unwrap();
        assert_eq!(n.sched_lock().armed, 1);
        tick_schedule_at(&n, night);
        assert_eq!(script_calls(&log), ["on", "on"]);
        assert_eq!(n.sched_lock().armed, 0);
    }

    fn tempfile() -> std::path::PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-nl-sched-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
