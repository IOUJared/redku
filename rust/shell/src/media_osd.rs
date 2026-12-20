//! Brightness + volume/mic/preview OSD feed on the `osd` topic:
//! watches the primary backlight (osd.go), publishes fraction +
//! rising sequences, persists the user's level. Volume/mic state is
//! read back through wpctl after the daemon's own audio verbs (the
//! GPUI shell-ui OSD consumes it; QML reads PipeWire directly and
//! ignores the extra keys). Brightness changes arrive via poll(2)
//! POLLPRI on the sysfs attribute with a 30 s fallback reread (sysfs
//! POLLPRI delivery is not guaranteed on every driver); sequence
//! bumps on change. A device appearing later is picked up via
//! inotify on the backlight class directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;

use crate::daemon::Daemon;
use crate::event_wake::{poll_fds, PollFd, POLLPRI};
use crate::nightlight::state_dir;
use crate::topics::StateTopic;

pub const BACKLIGHT_BASE: &str = "/sys/class/backlight";
/// Fallback reread bound while waiting on POLLPRI (and while waiting
/// for a device to appear): sysfs notifies most drivers via
/// POLLPRI, but the wait must still expire on its own.
pub const BACKLIGHT_FALLBACK: Duration = Duration::from_secs(30);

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

fn helper_backlight_name() -> Option<String> {
    std::process::Command::new("redku-hw-backlight")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}

pub fn backlight_device() -> String {
    backlight_device_with(Path::new(BACKLIGHT_BASE), helper_backlight_name())
}

/// Resolves the backlight device, preferring the cached path while
/// its brightness attribute exists. The helper fork that produces
/// `helper_out` happens only on a cache miss (callers compute it
/// lazily), so a resolved device costs no fork per retry.
pub fn resolve_backlight_device(
    base: &Path,
    cached: &Option<String>,
    helper_out: Option<String>,
) -> String {
    if let Some(dev) = cached {
        if Path::new(dev).join("brightness").exists() {
            return dev.clone();
        }
    }
    backlight_device_with(base, helper_out)
}

pub struct OsdState {
    topic: std::sync::Arc<StateTopic>,
    confirm_topic: Mutex<Option<std::sync::Arc<StateTopic>>>,
    confirm_seq: Mutex<u64>,
    seq: Mutex<i64>,
    brightness: Mutex<f64>,
    vol_seq: Mutex<i64>,
    volume: Mutex<(f64, bool)>,
    mic_seq: Mutex<i64>,
    mic_request_seq: Mutex<i64>,
    mic: Mutex<(f64, bool)>,
    preview_seq: Mutex<i64>,
    lock_seq: Mutex<i64>,
    lock_key: Mutex<String>,
    lock_on: Mutex<bool>,
}

/// `wpctl get-volume` output ("Volume: 0.45 [MUTED]") as (value, muted).
pub fn parse_wpctl_volume(out: &str) -> Option<(f64, bool)> {
    let mut parts = out.split_whitespace();
    if parts.next() != Some("Volume:") {
        return None;
    }
    let value: f64 = parts.next()?.parse().ok()?;
    let muted = parts.any(|part| part == "[MUTED]");
    Some((value, muted))
}

pub fn read_wpctl_volume(target: &str) -> Option<(f64, bool)> {
    let output = std::process::Command::new("wpctl")
        .args(["get-volume", target])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_wpctl_volume(&String::from_utf8_lossy(&output.stdout))
}

impl OsdState {
    pub fn new(topic: std::sync::Arc<StateTopic>) -> OsdState {
        OsdState {
            topic,
            confirm_topic: Mutex::new(None),
            confirm_seq: Mutex::new(0),
            seq: Mutex::new(0),
            brightness: Mutex::new(0.0),
            vol_seq: Mutex::new(0),
            volume: Mutex::new((0.0, false)),
            mic_seq: Mutex::new(0),
            mic_request_seq: Mutex::new(0),
            mic: Mutex::new((0.0, false)),
            preview_seq: Mutex::new(0),
            lock_seq: Mutex::new(0),
            lock_key: Mutex::new(String::new()),
            lock_on: Mutex::new(false),
        }
    }

    /// The full-state frame every publish rides on, so a late
    /// subscriber learns volume/mic/preview alongside brightness.
    pub fn frame_full(&self) -> serde_json::Value {
        let (volume, volume_muted) = *self.volume.lock().unwrap();
        let (mic, mic_muted) = *self.mic.lock().unwrap();
        json!({
            "brightness": {"seq": *self.seq.lock().unwrap(), "value": *self.brightness.lock().unwrap()},
            "volume": {"seq": *self.vol_seq.lock().unwrap(), "value": volume, "muted": volume_muted},
            "mic": {
                "seq": *self.mic_seq.lock().unwrap(),
                "value": mic,
                "muted": mic_muted,
                "requestSeq": *self.mic_request_seq.lock().unwrap()
            },
            "previewSeq": *self.preview_seq.lock().unwrap(),
            "lock": {
                "seq": *self.lock_seq.lock().unwrap(),
                "key": self.lock_key.lock().unwrap().clone(),
                "on": *self.lock_on.lock().unwrap()
            }
        })
    }

    pub fn publish_full(&self) {
        let frame = self.frame_full();
        self.topic.publish_json(&frame);
    }

    /// A lock-key announcement (caps/num/scroll/win/fn): bumps the
    /// lock sequence the OSD surfaces key on.
    pub fn publish_lock(&self, key: &str, on: bool) {
        *self.lock_seq.lock().unwrap() += 1;
        *self.lock_key.lock().unwrap() = key.to_string();
        *self.lock_on.lock().unwrap() = on;
        self.publish_full();
    }

    pub fn publish(&self, value: f64) {
        *self.brightness.lock().unwrap() = value;
        self.publish_full();
    }

    pub fn bump_seq(&self) {
        *self.seq.lock().unwrap() += 1;
    }

    /// Read sink+source levels back through wpctl and publish both
    /// with bumped sequences (the audio-verbs' change report).
    pub fn refresh_audio(&self) {
        if let Some((value, muted)) = read_wpctl_volume("@DEFAULT_AUDIO_SINK@") {
            *self.volume.lock().unwrap() = (value, muted);
            *self.vol_seq.lock().unwrap() += 1;
        }
        self.refresh_mic();
        self.publish_full();
    }

    /// Publish after the daemon's own `wpctl set-volume` succeeded:
    /// the press already read the sink live before setting it, and a
    /// volume set does not toggle mute, so the sink half of the frame
    /// is seeded from the set result instead of re-forking a read the
    /// press just paid for. The source half is still read live, and
    /// both sequences bump exactly as `refresh_audio` bumps them.
    pub fn refresh_audio_after_sink_set(&self, value: f64, muted: bool) {
        *self.volume.lock().unwrap() = (value, muted);
        *self.vol_seq.lock().unwrap() += 1;
        self.refresh_mic();
        self.publish_full();
    }

    fn refresh_mic(&self) {
        if let Some((value, muted)) = read_wpctl_volume("@DEFAULT_AUDIO_SOURCE@") {
            *self.mic.lock().unwrap() = (value, muted);
            *self.mic_seq.lock().unwrap() += 1;
        }
    }

    pub fn set_confirm_topic(&self, topic: std::sync::Arc<StateTopic>) {
        *self.confirm_topic.lock().unwrap() = Some(topic);
    }

    pub fn confirm_frames(
        &self,
        action: &str,
        monitor: &str,
    ) -> (serde_json::Value, serde_json::Value) {
        let seq = {
            let mut guard = self.confirm_seq.lock().unwrap();
            *guard += 1;
            *guard
        };
        (
            json!({"action": action, "monitor": monitor, "seq": seq}),
            json!({"action": "idle", "seq": seq}),
        )
    }

    /// A session-action confirmation request for the GPUI shell-ui:
    /// the request frame, then an idle frame clearing the retained
    /// toggle so (re)subscribes do not replay it.
    pub fn publish_confirm(&self, action: &str, monitor: &str) {
        let (request, idle) = self.confirm_frames(action, monitor);
        if let Some(topic) = self.confirm_topic.lock().unwrap().as_ref() {
            topic.publish_request_json(&request, &idle);
        }
    }

    /// The QML preview IPC: flash the volume OSD now (reading the
    /// sink back first so the flash shows the live level).
    pub fn publish_preview(&self) {
        self.refresh_audio();
        *self.preview_seq.lock().unwrap() += 1;
        self.publish_full();
    }

    /// The QML mic IPC: refresh the mic reading and flash its OSD.
    pub fn publish_mic_request(&self) {
        if let Some((value, muted)) = read_wpctl_volume("@DEFAULT_AUDIO_SOURCE@") {
            *self.mic.lock().unwrap() = (value, muted);
            *self.mic_seq.lock().unwrap() += 1;
        }
        *self.mic_request_seq.lock().unwrap() += 1;
        self.publish_full();
    }

    /// One bounded wait for a backlight class event: inotify on the
    /// class directory when available, else a plain fallback sleep.
    /// True when an event was seen.
    fn wait_backlight_appear(file: &Option<std::fs::File>, fallback: Duration) -> bool {
        use crate::event_wake::{drain_events, POLLIN};
        use std::os::unix::io::AsRawFd;
        match file {
            Some(f) => {
                let mut pfds = [PollFd {
                    fd: f.as_raw_fd(),
                    events: POLLIN,
                    revents: 0,
                }];
                let ready = poll_fds(&mut pfds, fallback);
                if ready > 0 {
                    let _ = drain_events(f);
                    return true;
                }
                false
            }
            None => {
                std::thread::sleep(fallback);
                false
            }
        }
    }

    /// Waits until a class event arrives. With the inotify watch
    /// installed that is the only wakeup: expiring on the fallback
    /// would just re-fork the helper on a machine with no device,
    /// forever. Without a watch the fallback sleep is the retry
    /// cadence, so a single bounded wait is returned instead.
    fn wait_backlight_until_appear(
        file: &Option<std::fs::File>,
        watch_installed: bool,
        fallback: Duration,
    ) -> bool {
        if !watch_installed || file.is_none() {
            return Self::wait_backlight_appear(file, fallback);
        }
        loop {
            if Self::wait_backlight_appear(file, fallback) {
                return true;
            }
        }
    }

    fn watch_loop(&self, initial_dev: String, base: PathBuf, fallback: Duration) {
        self.watch_loop_with(initial_dev, base, fallback, helper_backlight_name);
    }

    fn watch_loop_with<F: Fn() -> Option<String>>(
        &self,
        initial_dev: String,
        base: PathBuf,
        fallback: Duration,
        helper: F,
    ) {
        use crate::event_wake::{
            add_watch, inotify_init, IN_CREATE, IN_DELETE, IN_MOVED_FROM, IN_MOVED_TO,
        };
        use std::os::unix::io::{AsRawFd, FromRawFd};

        let mut cached: Option<String> = if initial_dev.is_empty() {
            None
        } else {
            Some(initial_dev)
        };
        // Device-appear watch on the class directory; a missing class
        // dir at spawn just means the fallback sleep does the waiting
        // until an appear event or the next retry installs it.
        let appear_file: Option<std::fs::File> = match inotify_init() {
            Ok(fd) => {
                // SAFETY: fd is a fresh inotify instance from
                // inotify_init1; this File owns it from here.
                Some(unsafe { std::fs::File::from_raw_fd(fd) })
            }
            Err(_) => None,
        };
        let appear_mask = IN_CREATE | IN_MOVED_TO | IN_DELETE | IN_MOVED_FROM;
        let mut appear_wd: Option<i32> = appear_file
            .as_ref()
            .and_then(|f| add_watch(f.as_raw_fd(), &base, appear_mask).ok());

        loop {
            if appear_file.is_some() && appear_wd.is_none() {
                if let Some(f) = appear_file.as_ref() {
                    appear_wd = add_watch(f.as_raw_fd(), &base, appear_mask).ok();
                }
            }
            let cache_valid = cached
                .as_ref()
                .is_some_and(|d| Path::new(d).join("brightness").exists());
            let helper_out = if cache_valid { None } else { helper() };
            let dev = resolve_backlight_device(&base, &cached, helper_out);
            let max = if dev.is_empty() {
                0
            } else {
                match read_sys_int(&Path::new(&dev).join("max_brightness")) {
                    Some(m) if m > 0 => {
                        restore_backlight(Path::new(&dev), m);
                        m
                    }
                    _ => 0,
                }
            };
            if dev.is_empty() || max <= 0 {
                cached = None;
                // No usable device: park here until the class
                // reports one (watch installed), so the helper fork
                // above runs once at start and once per appear
                // event, never on a timer.
                Self::wait_backlight_until_appear(&appear_file, appear_wd.is_some(), fallback);
                continue;
            }
            cached = Some(dev.clone());
            let dev_path = PathBuf::from(&dev);
            let Some((frac, raw)) = read_brightness_fraction(&dev_path, max) else {
                cached = None;
                Self::wait_backlight_appear(&appear_file, fallback);
                continue;
            };
            self.publish(frac);
            save_observed_backlight(raw);
            let mut last_raw = raw;
            let bright_file = match std::fs::File::open(dev_path.join("brightness")) {
                Ok(f) => f,
                Err(_) => {
                    Self::wait_backlight_appear(&appear_file, fallback);
                    continue;
                }
            };
            loop {
                let mut pfds = [PollFd {
                    fd: bright_file.as_raw_fd(),
                    events: POLLPRI,
                    revents: 0,
                }];
                let ready = poll_fds(&mut pfds, fallback);
                if ready < 0 && crate::event_wake::errno() == crate::event_wake::EINTR {
                    continue;
                }
                match read_brightness_fraction(&dev_path, max) {
                    Some((frac, raw)) => {
                        if raw != last_raw {
                            self.bump_seq();
                            self.publish(frac);
                            save_observed_backlight(raw);
                            last_raw = raw;
                        }
                    }
                    // Read failed: re-resolve next round. The cache
                    // is kept, so a still-present device costs no
                    // helper fork; a vanished one fails the
                    // cache_valid check and re-resolves once.
                    None => break,
                }
            }
            Self::wait_backlight_appear(&appear_file, fallback);
        }
    }
}

pub fn register_osd(daemon: &Daemon) {
    let topic = daemon.register_topic("osd");
    let state = std::sync::Arc::new(OsdState::new(topic));
    state.set_confirm_topic(daemon.register_event_topic("confirm-ui"));
    let confirm_state = std::sync::Arc::clone(&state);
    daemon.register_call("confirm.request", move |args: serde_json::Value| {
        let action = args
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if !matches!(action, "logout" | "reboot" | "shutdown") {
            return Err(format!("unknown confirm action: {action}"));
        }
        let monitor = args
            .get("monitor")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        confirm_state.publish_confirm(action, monitor);
        Ok(serde_json::Value::Null)
    });
    if let Ok(mut slot) = daemon.osd_state.lock() {
        *slot = Some(std::sync::Arc::clone(&state));
    }
    let lockkeys = std::sync::Arc::new(crate::lockkeys::LockKeys::new(
        std::sync::Arc::clone(&state),
        std::sync::Arc::clone(&daemon.wmc),
    ));
    lockkeys.start();
    if let Ok(mut slot) = daemon.lockkeys_state.lock() {
        *slot = Some(lockkeys);
    }
    state.publish(0.0);
    let dev = backlight_device();
    let s = std::sync::Arc::clone(&state);
    let _ = std::thread::Builder::new()
        .name("redku-backlight".to_string())
        .spawn(move || s.watch_loop(dev, PathBuf::from(BACKLIGHT_BASE), BACKLIGHT_FALLBACK));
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
    #[test]
    fn wpctl_volume_parses() {
        assert_eq!(parse_wpctl_volume("Volume: 0.45"), Some((0.45, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.00 [MUTED]"),
            Some((0.0, true))
        );
        assert_eq!(parse_wpctl_volume("Volume: 1.50"), Some((1.5, false)));
        assert_eq!(parse_wpctl_volume("garbage"), None);
        assert_eq!(parse_wpctl_volume("Volume: x"), None);
    }

    #[test]
    fn full_frame_carries_all_seqs() {
        let topic = std::sync::Arc::new(StateTopic::new());
        let state = OsdState::new(topic);
        state.publish(0.5);
        state.publish_preview();
        state.publish_mic_request();
        let frame = state.frame_full();
        assert_eq!(frame["brightness"]["value"], json!(0.5));
        assert_eq!(frame["previewSeq"], json!(1));
        assert_eq!(frame["mic"]["requestSeq"], json!(1));
        assert!(frame.get("volume").is_some());
    }
    #[test]
    fn resolve_backlight_prefers_valid_cache_without_helper() {
        let base = tempdir("resolve-base");
        let cached_dev = fake_backlight(10000, 5000);
        let cached = Some(cached_dev.to_string_lossy().into_owned());
        // A valid cache wins even when the helper names another
        // device; callers only fork the helper on a cache miss.
        assert_eq!(
            resolve_backlight_device(&base, &cached, Some("other".to_string())),
            cached.clone().unwrap()
        );
        // A vanished cache re-resolves through the helper name.
        let gone = base.join("gone").to_string_lossy().into_owned();
        assert_eq!(
            resolve_backlight_device(&base, &Some(gone), Some("amdgpu_bl0".to_string())),
            String::new()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn backlight_watch_publishes_changes_and_recovers() {
        let base = tempdir("watch-base");
        let dev = fake_backlight(10000, 5000);
        let topic = std::sync::Arc::new(StateTopic::new());
        let state = std::sync::Arc::new(OsdState::new(topic));
        let s2 = std::sync::Arc::clone(&state);
        let base2 = base.clone();
        let dev_initial = dev.to_string_lossy().into_owned();
        std::thread::Builder::new()
            .name("redku-backlight".to_string())
            .spawn(move || s2.watch_loop(dev_initial, base2, Duration::from_millis(50)))
            .unwrap();
        let brightness_of = |state: &OsdState| *state.brightness.lock().unwrap();
        let seq_of = |state: &OsdState| *state.seq.lock().unwrap();
        // Initial publish lands (restore-on-acquire may rewrite the
        // level from saved state, so read the level back rather
        // than assuming the fixture value).
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while brightness_of(&state) == 0.0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(brightness_of(&state) > 0.0, "no initial brightness publish");
        let seq0 = seq_of(&state);
        std::fs::write(dev.join("brightness"), "2500\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while brightness_of(&state) != 0.25 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(brightness_of(&state), 0.25, "change publish missing");
        assert!(seq_of(&state) > seq0, "seq did not bump on change");
        let seq1 = seq_of(&state);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(seq_of(&state), seq1, "unchanged rereads bumped seq");
        // Device vanishes and returns: the loop re-resolves and
        // publishes the new level without a restart.
        std::fs::remove_file(dev.join("brightness")).unwrap();
        std::fs::write(dev.join("brightness"), "7500\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while brightness_of(&state) != 0.75 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(brightness_of(&state), 0.75, "recovery publish missing");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn backlight_helper_forks_once_without_a_device_then_on_appear() {
        // A machine with no backlight device: the helper may run once
        // at loop start, then only again when inotify reports a
        // device appearing in the class directory. The fallback
        // expiry must not re-fork it while the watch is installed.
        let base = tempdir("nodev-base");
        let forks = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = std::sync::Arc::clone(&forks);
        let topic = std::sync::Arc::new(StateTopic::new());
        let state = std::sync::Arc::new(OsdState::new(topic));
        let s2 = std::sync::Arc::clone(&state);
        let base2 = base.clone();
        std::thread::Builder::new()
            .name("redku-backlight-nodev".to_string())
            .spawn(move || {
                s2.watch_loop_with(String::new(), base2, Duration::from_millis(50), move || {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    None
                })
            })
            .unwrap();
        let forks = || forks.load(std::sync::atomic::Ordering::SeqCst);
        // Let the loop run about eight old fallback cycles.
        std::thread::sleep(Duration::from_millis(400));
        let before_appear = forks();
        assert_eq!(
            before_appear, 1,
            "helper forked {before_appear} times with no device and a live inotify watch"
        );
        // A device appears in the class dir: the appear event wakes
        // the wait and the loop resolves and publishes it.
        let dev = base.join("amdgpu_bl0");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("max_brightness"), "10000\n").unwrap();
        std::fs::write(dev.join("brightness"), "5000\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while *state.brightness.lock().unwrap() == 0.0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(300));
        // Restore-on-acquire may rewrite the level from saved
        // state, so assert a publish landed, not the fixture value.
        assert!(
            *state.brightness.lock().unwrap() > 0.0,
            "appeared device level never published"
        );
        assert_eq!(forks(), 2, "helper forks after appear: {}", forks());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn confirm_frames_carry_seq_and_idle() {
        let topic = std::sync::Arc::new(StateTopic::new());
        let state = OsdState::new(topic);
        let (one, idle_one) = state.confirm_frames("shutdown", "DP-1");
        let (two, _idle_two) = state.confirm_frames("logout", "");
        assert_eq!(one["action"], json!("shutdown"));
        assert_eq!(one["monitor"], json!("DP-1"));
        assert_eq!(idle_one["action"], json!("idle"));
        assert_eq!(one["seq"], idle_one["seq"]);
        assert_ne!(one["seq"], two["seq"]);
    }
}
