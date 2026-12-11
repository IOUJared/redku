//! Brightness OSD (osd.go): watches the primary backlight, publishes a
//! fraction + rising sequence on `osd`, persists the user's level.
//! Deviation: polls the sysfs attribute (250 ms) instead of poll(2)
//! POLLPRI; sequence bumps on value change.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use crate::daemon::Daemon;
use crate::nightlight::state_dir;
use crate::topics::StateTopic;

pub const BACKLIGHT_BASE: &str = "/sys/class/backlight";
pub const BACKLIGHT_RETRY_MIN: Duration = Duration::from_secs(1);
pub const BACKLIGHT_RETRY_MAX: Duration = Duration::from_secs(30);

pub fn backlight_level_path_in(state: &Path) -> PathBuf {
    state.join("redku").join("backlight")
}

#[allow(dead_code)]
pub fn backlight_level_path() -> PathBuf {
    backlight_level_path_in(&state_dir())
}

pub fn idle_brightness_active_from(dir_override: &str, runtime_dir: &str, temp_dir: &Path) -> bool {
    let dir: PathBuf = if !dir_override.is_empty() {
        PathBuf::from(dir_override)
    } else {
        let base = if runtime_dir.is_empty() {
            temp_dir.to_path_buf()
        } else {
            PathBuf::from(runtime_dir)
        };
        base.join("redku-idle-brightness")
    };
    dir.join("state").exists()
}

pub fn idle_brightness_active() -> bool {
    idle_brightness_active_from(
        &std::env::var("REDKU_IDLE_BRIGHTNESS_STATE_DIR").unwrap_or_default(),
        &std::env::var("XDG_RUNTIME_DIR").unwrap_or_default(),
        &std::env::temp_dir(),
    )
}

pub fn save_backlight_in(state: &Path, level: i64) {
    let dir = state.join("redku");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(backlight_level_path_in(state), level.to_string());
}

pub fn save_backlight(level: i64) {
    save_backlight_in(&state_dir(), level);
}

#[allow(dead_code)]
pub fn save_observed_backlight_in(state: &Path, level: i64, idle_active: bool) {
    if idle_active {
        return;
    }
    save_backlight_in(state, level);
}

pub fn save_observed_backlight(level: i64) {
    if idle_brightness_active() {
        return;
    }
    save_backlight(level);
}

pub fn restore_backlight_in(dev: &Path, max: i64, state: &Path, idle_active: bool) {
    if max <= 0 || idle_active {
        return;
    }
    let Ok(body) = std::fs::read_to_string(backlight_level_path_in(state)) else {
        return;
    };
    let Ok(want) = body.trim().parse::<i64>() else {
        return;
    };
    if want < 1 || want > max {
        return;
    }
    if read_sys_int(&dev.join("brightness")) == Some(want) {
        return;
    }
    let _ = std::fs::write(dev.join("brightness"), want.to_string());
}

pub fn restore_backlight(dev: &Path, max: i64) {
    restore_backlight_in(dev, max, &state_dir(), idle_brightness_active());
}

pub fn read_sys_int(path: &Path) -> Option<i64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub fn read_brightness_fraction(dev: &Path, max: i64) -> Option<(f64, i64)> {
    if max <= 0 {
        return None;
    }
    let raw = read_sys_int(&dev.join("brightness"))?;
    Some((raw as f64 / max as f64, raw))
}

pub fn backlight_device_with(base: &Path, helper_out: Option<String>) -> String {
    if let Some(name) = helper_out {
        let name = name.trim();
        if !name.is_empty() && base.join(name).exists() {
            return base.join(name).to_string_lossy().to_string();
        }
    }
    let Ok(entries) = std::fs::read_dir(base) else {
        return String::new();
    };
    let names: Vec<_> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    match names.first() {
        Some(n) => base.join(n).to_string_lossy().to_string(),
        None => String::new(),
    }
}

pub fn backlight_device() -> String {
    let base = Path::new(BACKLIGHT_BASE);
    let helper_out = std::process::Command::new("redku-hw-backlight")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    backlight_device_with(base, helper_out)
}

pub struct OsdState {
    topic: std::sync::Arc<StateTopic>,
    seq: Mutex<i64>,
}

impl OsdState {
    pub fn new(topic: std::sync::Arc<StateTopic>) -> OsdState {
        OsdState {
            topic,
            seq: Mutex::new(0),
        }
    }

    pub fn frame_value(&self, value: f64) -> serde_json::Value {
        json!({"brightness": {"seq": *self.seq.lock().unwrap(), "value": value}})
    }

    pub fn publish(&self, value: f64) {
        let frame = self.frame_value(value);
        self.topic.publish_json(&frame);
    }

    pub fn bump_seq(&self) {
        *self.seq.lock().unwrap() += 1;
    }

    fn watch_loop(&self, initial_dev: String) {
        let mut want = initial_dev;
        let mut delay = BACKLIGHT_RETRY_MIN;
        loop {
            let mut dev = want.clone();
            let mut max = 0i64;
            if !dev.is_empty() {
                match read_sys_int(&Path::new(&dev).join("max_brightness")) {
                    Some(m) if m > 0 => {
                        max = m;
                        restore_backlight(Path::new(&dev), max);
                    }
                    _ => dev = String::new(),
                }
            }
            if dev.is_empty() {
                std::thread::sleep(delay);
                delay = (delay * 2).min(BACKLIGHT_RETRY_MAX);
                want = backlight_device();
                continue;
            }
            // Poll the linear `brightness` attribute.
            let mut last_raw: Option<i64> = None;
            let mut read_ok = false;
            while let Some((frac, raw)) = read_brightness_fraction(Path::new(&dev), max) {
                read_ok = true;
                if last_raw != Some(raw) {
                    if last_raw.is_some() {
                        self.bump_seq();
                    }
                    self.publish(frac);
                    save_observed_backlight(raw);
                    last_raw = Some(raw);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if read_ok {
                delay = BACKLIGHT_RETRY_MIN;
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(BACKLIGHT_RETRY_MAX);
            if want.is_empty() || delay == BACKLIGHT_RETRY_MAX {
                want = backlight_device();
            }
            if want.is_empty() {
                want = dev;
            }
        }
    }
}

pub fn register_osd(daemon: &Daemon) {
    let topic = daemon.register_topic("osd");
    let state = std::sync::Arc::new(OsdState::new(topic));
    state.publish(0.0);
    let dev = backlight_device();
    if !dev.is_empty() {
        let s = std::sync::Arc::clone(&state);
        std::thread::spawn(move || s.watch_loop(dev));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-osd-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fake_backlight(max: i64, live: i64) -> PathBuf {
        let dev = tempdir("dev").join("amdgpu_bl0");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("max_brightness"), format!("{max}\n")).unwrap();
        std::fs::write(dev.join("brightness"), format!("{live}\n")).unwrap();
        std::fs::write(dev.join("actual_brightness"), format!("{live}\n")).unwrap();
        dev
    }

    #[test]
    fn brightness_fraction_is_linear() {
        let dev = fake_backlight(65535, 65535);
        std::fs::write(dev.join("actual_brightness"), "41936\n").unwrap();
        let (frac, raw) = read_brightness_fraction(&dev, 65535).unwrap();
        assert_eq!(raw, 65535);
        assert_eq!(frac, 1.0);
        assert!(read_brightness_fraction(&dev, 0).is_none());
    }

    #[test]
    fn backlight_level_round_trip() {
        let state = tempdir("state");
        save_backlight_in(&state, 4200);
        assert_eq!(
            std::fs::read_to_string(backlight_level_path_in(&state))
                .unwrap()
                .trim(),
            "4200"
        );
        let dev = fake_backlight(65535, 65535);
        restore_backlight_in(&dev, 65535, &state, false);
        assert_eq!(read_sys_int(&dev.join("brightness")), Some(4200));
    }

    #[test]
    fn restore_ignores_unusable_state() {
        for (file, _level_max) in [("", 0), ("not-a-number", 0), ("0", 0), ("70000", 65535)] {
            let state = tempdir("unusable");
            if !file.is_empty() {
                std::fs::create_dir_all(state.join("redku")).unwrap();
                std::fs::write(backlight_level_path_in(&state), file).unwrap();
            }
            let max = if _level_max > 0 { _level_max } else { 65535 };
            let dev = fake_backlight(max, max);
            restore_backlight_in(&dev, max, &state, false);
            assert_eq!(
                read_sys_int(&dev.join("brightness")),
                Some(max),
                "file {file:?}"
            );
        }
    }

    #[test]
    fn restore_skips_when_already_applied() {
        let state = tempdir("applied");
        save_backlight_in(&state, 3000);
        let dev = fake_backlight(65535, 3000);
        restore_backlight_in(&dev, 65535, &state, false);
        assert_eq!(read_sys_int(&dev.join("brightness")), Some(3000));
    }

    #[test]
    fn idle_dim_does_not_replace_or_restore() {
        let state = tempdir("idle");
        save_backlight_in(&state, 8000);
        let runtime = tempdir("runtime");
        let idle_dir = runtime.join("redku-idle-brightness");
        std::fs::create_dir_all(&idle_dir).unwrap();
        std::fs::write(idle_dir.join("state"), "intel_backlight\t8000\n").unwrap();
        assert!(idle_brightness_active_from(
            "",
            runtime.to_str().unwrap(),
            &state
        ));
        let dev = fake_backlight(10000, 2000);
        restore_backlight_in(&dev, 10000, &state, true);
        assert_eq!(read_sys_int(&dev.join("brightness")), Some(2000));
        save_observed_backlight_in(&state, 2000, true);
        assert_eq!(
            std::fs::read_to_string(backlight_level_path_in(&state))
                .unwrap()
                .trim(),
            "8000"
        );
    }

    #[test]
    fn read_trim_helper() {
        let p = tempdir("trim").join("x");
        std::fs::write(&p, "  hi \n").unwrap();
        assert_eq!(crate::nightlight::read_trim(&p), "hi");
    }
}
