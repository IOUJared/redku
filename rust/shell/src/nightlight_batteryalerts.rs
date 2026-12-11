//! Battery-alert settings normalization + the Hub's native test call
//! (batteryalerts.go). Persistence/frame plumbing stays with the settings
//! chunk; the call and the validator semantics live here.

#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use serde_json::Value;

#[cfg(test)]
use crate::daemon::Daemon;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatteryAlertsSettings {
    pub warning_enabled: bool,
    pub critical_enabled: bool,
    pub enabled: bool,
    pub warning_percent: i64,
    pub critical_percent: i64,
}

#[allow(dead_code)]
impl BatteryAlertsSettings {
    pub fn defaults() -> Self {
        BatteryAlertsSettings {
            warning_enabled: true,
            critical_enabled: true,
            enabled: true,
            warning_percent: 25,
            critical_percent: 10,
        }
    }

    fn range_i(
        &mut self,
        which: bool,
        lo: i64,
        hi: i64,
        strict: bool,
        path: &str,
    ) -> Result<(), String> {
        let v = if which {
            self.warning_percent
        } else {
            self.critical_percent
        };
        if (lo..=hi).contains(&v) {
            return Ok(());
        }
        if strict {
            return Err(format!("{path}: {v} is out of range [{lo}, {hi}]"));
        }
        let clamped = v.clamp(lo, hi);
        if which {
            self.warning_percent = clamped
        } else {
            self.critical_percent = clamped
        }
        Ok(())
    }

    pub fn normalize(&mut self, strict: bool) -> Result<(), String> {
        self.range_i(true, 5, 50, strict, "batteryAlerts.warningPercent")?;
        self.range_i(false, 1, 49, strict, "batteryAlerts.criticalPercent")?;
        if self.critical_percent >= self.warning_percent {
            if strict {
                return Err(
                    "batteryAlerts.criticalPercent: must be below warningPercent".to_string(),
                );
            }
            self.critical_percent = self.warning_percent - 1;
        }
        Ok(())
    }
}

// battery-alerts.test is registered by crate::settings (Go registers it
// from startSettings); the _with seam below remains the test entry point.

#[cfg(test)]
pub fn register_battery_alerts_calls_with(
    daemon: &Daemon,
    test_ipc: Arc<dyn Fn() -> String + Send + Sync>,
) {
    daemon.register_call("battery-alerts.test", move |_args: Value| {
        let result = test_ipc();
        if result != "ok" {
            return Err(result.strip_prefix("err ").unwrap_or(&result).to_string());
        }
        Ok(Value::Null)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Daemon;

    #[test]
    fn lenient_load_normalizes_thresholds() {
        for (w, c, want_w, want_c) in [
            (0, 90, 5, 4),
            (90, -1, 50, 1),
            (15, 20, 15, 14),
            (5, 1, 5, 1),
            (50, 49, 50, 49),
        ] {
            let mut s = BatteryAlertsSettings::defaults();
            s.warning_percent = w;
            s.critical_percent = c;
            s.normalize(false).unwrap();
            assert_eq!(
                (s.warning_percent, s.critical_percent),
                (want_w, want_c),
                "load ({w},{c})"
            );
            assert!(s.enabled);
        }
    }

    #[test]
    fn strict_rejects_out_of_range_and_crossed_thresholds() {
        for (w, c) in [(4, 10), (51, 10), (25, 0), (25, 50), (25, 25), (10, 25)] {
            let mut s = BatteryAlertsSettings::defaults();
            s.warning_percent = w;
            s.critical_percent = c;
            assert!(s.normalize(true).is_err(), "({w},{c}) accepted");
        }
    }

    #[test]
    fn test_call_forwards() {
        let daemon = Arc::new(Daemon::new());
        let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = Arc::clone(&calls);
        register_battery_alerts_calls_with(
            &daemon,
            Arc::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                "ok".to_string()
            }),
        );
        let handler = daemon.calls.get("battery-alerts.test").expect("registered");
        assert!(handler(Value::Null).is_ok());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        let daemon2 = Arc::new(Daemon::new());
        register_battery_alerts_calls_with(
            &daemon2,
            Arc::new(|| "err qs ipc shell/test: unavailable".to_string()),
        );
        let handler2 = daemon2.calls.get("battery-alerts.test").unwrap();
        let err = handler2(Value::Null).unwrap_err();
        assert!(err.contains("unavailable"), "{err}");
    }
}
