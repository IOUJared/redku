//! The observed sunrise/sunset window (sun.go): the weather poll records
//! the pair; night-light schedule and sun-driven consumers read it.

use std::sync::{Mutex, OnceLock};

use crate::nightlight::civiltime::{parse_iso_time, CivilTime};

pub struct SunState {
    inner: Mutex<Option<(CivilTime, CivilTime)>>,
}

impl SunState {
    pub fn new() -> SunState {
        SunState {
            inner: Mutex::new(None),
        }
    }
    #[allow(dead_code)]
    pub fn window_observed(&self) -> bool {
        self.window().is_some()
    }
    pub fn observe(&self, sunrise_iso: &str, sunset_iso: &str) {
        let (Some(sr), Some(ss)) = (parse_iso_time(sunrise_iso), parse_iso_time(sunset_iso)) else {
            return;
        };
        *self.inner.lock().unwrap() = Some((sr, ss));
    }
    pub fn window(&self) -> Option<(CivilTime, CivilTime)> {
        *self.inner.lock().unwrap()
    }
}

static DAY_SUN: OnceLock<SunState> = OnceLock::new();

pub fn day_sun() -> &'static SunState {
    DAY_SUN.get_or_init(SunState::new)
}

#[allow(dead_code)]
pub fn is_daytime(now: CivilTime, sunrise: CivilTime, sunset: CivilTime) -> bool {
    now.epoch_secs() >= sunrise.epoch_secs() && now.epoch_secs() < sunset.epoch_secs()
}

/// Warm window: sunset+margin until next sunrise-margin, spanning midnight.
pub fn in_nocturnal_window(
    now: CivilTime,
    sunrise_today: CivilTime,
    sunset_today: CivilTime,
    margin_secs: i64,
) -> bool {
    let margin = margin_secs.max(0);
    let at = |base: CivilTime, t: CivilTime| {
        let mut v = base;
        v.hour = t.hour;
        v.minute = t.minute;
        v.second = 0;
        v.epoch_secs()
    };
    let now_s = now.epoch_secs();
    let yesterday = now.add_days(-1);
    let tomorrow = now.add_days(1);
    // Night that started yesterday ends at this morning's sunrise.
    let (start, end) = (
        at(yesterday, sunset_today) + margin,
        at(now, sunrise_today) - margin,
    );
    if end >= start && now_s >= start && now_s < end {
        return true;
    }
    // Night that starts tonight ends at tomorrow's sunrise.
    let (start, end) = (
        at(now, sunset_today) + margin,
        at(tomorrow, sunrise_today) - margin,
    );
    end >= start && now_s >= start && now_s < end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nightlight::civiltime::CivilTime;

    fn day_window() -> (CivilTime, CivilTime) {
        (
            CivilTime::new(2026, 6, 1, 6, 30, 0),
            CivilTime::new(2026, 6, 1, 19, 30, 0),
        )
    }

    #[test]
    fn daytime_cases() {
        let (sr, ss) = day_window();
        let cases = [
            (5, false),
            (9, true),
            (12, true),
            (16, true),
            (18, true),
            (20, false),
            (0, false),
        ];
        for (hour, want) in cases {
            let at = CivilTime::new(2026, 6, 1, hour, 45, 0);
            assert_eq!(is_daytime(at, sr, ss), want, "hour {hour}");
        }
    }

    #[test]
    fn nocturnal_window_spans_midnight() {
        let (sr, ss) = day_window();
        let at = |h: u32| CivilTime::new(2026, 6, 1, h, 45, 0);
        assert!(in_nocturnal_window(at(20), sr, ss, 3600));
        assert!(!in_nocturnal_window(at(20), sr, ss, 5400));
        assert!(in_nocturnal_window(at(2), sr, ss, 3600));
        assert!(in_nocturnal_window(at(4), sr, ss, 3600));
        assert!(!in_nocturnal_window(at(5), sr, ss, 3600));
        assert!(!in_nocturnal_window(at(12), sr, ss, 3600));
        assert!(!in_nocturnal_window(at(2), sr, ss, 13 * 3600));
    }

    #[test]
    fn observe_skips_unparsable_day() {
        let s = SunState::new();
        s.observe("2026-06-01T06:30", "junk");
        assert!(!s.window_observed());
        s.observe("2026-06-01T06:30", "2026-06-01T19:30");
        assert!(s.window_observed());
    }
}
