//! Event sound cues (sounds.go): built-in clips embedded from
//! `ryoku/shell/ipc/assets/*.oga`, custom-file override, one volume,
//! per-cue switches, rate gaps. Settings are read from shell.json
//! (the settings chunk is the writer; the file is the live source).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::nightlight::config_dir;

pub const SOUND_NOTIFICATION: &str = "notification";
pub const SOUND_NOTIFICATION_CRITICAL: &str = "notification-critical";
pub const SOUND_POWER_PLUG: &str = "power-plug";
pub const SOUND_POWER_UNPLUG: &str = "power-unplug";
pub const SOUND_BATTERY_LOW: &str = "battery-low";
pub const SOUND_BATTERY_FULL: &str = "battery-full";
pub const SOUND_DEVICE_ADDED: &str = "device-added";
pub const SOUND_DEVICE_REMOVED: &str = "device-removed";
pub const SOUND_SHUTTER: &str = "shutter";
pub const SOUND_VOLUME_CHANGE: &str = "volume-change";

pub const SOUND_NAMES: [&str; 10] = [
    SOUND_NOTIFICATION,
    SOUND_NOTIFICATION_CRITICAL,
    SOUND_POWER_PLUG,
    SOUND_POWER_UNPLUG,
    SOUND_BATTERY_LOW,
    SOUND_BATTERY_FULL,
    SOUND_DEVICE_ADDED,
    SOUND_DEVICE_REMOVED,
    SOUND_SHUTTER,
    SOUND_VOLUME_CHANGE,
];

pub const SOUND_FILE_EXTS: [&str; 6] = [".oga", ".ogg", ".opus", ".wav", ".flac", ".mp3"];

fn asset(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "battery-full" => include_bytes!("../../../ryoku/shell/ipc/assets/battery-full.oga"),
        "battery-low" => include_bytes!("../../../ryoku/shell/ipc/assets/battery-low.oga"),
        "device-added" => include_bytes!("../../../ryoku/shell/ipc/assets/device-added.oga"),
        "device-removed" => include_bytes!("../../../ryoku/shell/ipc/assets/device-removed.oga"),
        "notification" => include_bytes!("../../../ryoku/shell/ipc/assets/notification.oga"),
        "notification-critical" => {
            include_bytes!("../../../ryoku/shell/ipc/assets/notification-critical.oga")
        }
        "power-plug" => include_bytes!("../../../ryoku/shell/ipc/assets/power-plug.oga"),
        "power-unplug" => include_bytes!("../../../ryoku/shell/ipc/assets/power-unplug.oga"),
        "shutter" => include_bytes!("../../../ryoku/shell/ipc/assets/shutter.oga"),
        "volume-change" => include_bytes!("../../../ryoku/shell/ipc/assets/volume-change.oga"),
        _ => return None,
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SoundEvent {
    pub enabled: bool,
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundEvents {
    pub notification: SoundEvent,
    pub notification_critical: SoundEvent,
    pub power_plug: SoundEvent,
    pub power_unplug: SoundEvent,
    pub battery_low: SoundEvent,
    pub battery_full: SoundEvent,
    pub device_added: SoundEvent,
    pub device_removed: SoundEvent,
    pub shutter: SoundEvent,
    pub volume_change: SoundEvent,
}

impl SoundEvents {
    pub fn event(&self, name: &str) -> Option<&SoundEvent> {
        Some(match name {
            SOUND_NOTIFICATION => &self.notification,
            SOUND_NOTIFICATION_CRITICAL => &self.notification_critical,
            SOUND_POWER_PLUG => &self.power_plug,
            SOUND_POWER_UNPLUG => &self.power_unplug,
            SOUND_BATTERY_LOW => &self.battery_low,
            SOUND_BATTERY_FULL => &self.battery_full,
            SOUND_DEVICE_ADDED => &self.device_added,
            SOUND_DEVICE_REMOVED => &self.device_removed,
            SOUND_SHUTTER => &self.shutter,
            SOUND_VOLUME_CHANGE => &self.volume_change,
            _ => return None,
        })
    }
    pub fn event_mut(&mut self, name: &str) -> Option<&mut SoundEvent> {
        Some(match name {
            SOUND_NOTIFICATION => &mut self.notification,
            SOUND_NOTIFICATION_CRITICAL => &mut self.notification_critical,
            SOUND_POWER_PLUG => &mut self.power_plug,
            SOUND_POWER_UNPLUG => &mut self.power_unplug,
            SOUND_BATTERY_LOW => &mut self.battery_low,
            SOUND_BATTERY_FULL => &mut self.battery_full,
            SOUND_DEVICE_ADDED => &mut self.device_added,
            SOUND_DEVICE_REMOVED => &mut self.device_removed,
            SOUND_SHUTTER => &mut self.shutter,
            SOUND_VOLUME_CHANGE => &mut self.volume_change,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundsSettings {
    pub enabled: bool,
    pub volume: i64,
    pub events: SoundEvents,
}

pub fn default_sounds_settings() -> SoundsSettings {
    let on = SoundEvent {
        enabled: true,
        file: String::new(),
    };
    let off = SoundEvent::default();
    SoundsSettings {
        enabled: true,
        volume: 100,
        events: SoundEvents {
            notification: on.clone(),
            notification_critical: on.clone(),
            power_plug: on.clone(),
            power_unplug: on.clone(),
            battery_low: on.clone(),
            battery_full: on.clone(),
            device_added: off.clone(),
            device_removed: off,
            shutter: on.clone(),
            volume_change: on,
        },
    }
}

fn range_i_strict(v: i64, lo: i64, hi: i64, path: &str) -> Result<i64, String> {
    if (lo..=hi).contains(&v) {
        Ok(v)
    } else {
        Err(format!("{path}: {v} is out of range [{lo}, {hi}]"))
    }
}

/// Go `soundsSettings.normalize`: strict errors, lenient clamps/clears.
pub fn normalize_sounds(s: &mut SoundsSettings, strict: bool) -> Result<(), String> {
    if strict {
        s.volume = range_i_strict(s.volume, 0, 100, "sounds.volume")?;
    } else {
        s.volume = s.volume.clamp(0, 100);
    }
    for name in SOUND_NAMES {
        let Some(ev) = s.events.event_mut(name) else {
            continue;
        };
        ev.file = ev
            .file
            .trim()
            .strip_prefix("file://")
            .unwrap_or(ev.file.trim())
            .to_string();
        if ev.file.is_empty() {
            continue;
        }
        let bad: Option<String> = if !Path::new(&ev.file).is_absolute() {
            Some("must be an absolute path".to_string())
        } else {
            let ext = Path::new(&ev.file)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                .unwrap_or_default();
            if SOUND_FILE_EXTS.contains(&ext.as_str()) {
                None
            } else {
                Some(format!("must be one of {}", SOUND_FILE_EXTS.join(", ")))
            }
        };
        if let Some(bad) = bad {
            if strict {
                return Err(format!("sounds.events.{name}.file: {bad}"));
            }
            ev.file = String::new();
        }
    }
    Ok(())
}

pub fn known_sound(name: &str) -> bool {
    SOUND_NAMES.contains(&name)
}

pub fn sound_gap_ms(name: &str) -> u64 {
    match name {
        SOUND_NOTIFICATION | SOUND_NOTIFICATION_CRITICAL => 400,
        SOUND_DEVICE_ADDED | SOUND_DEVICE_REMOVED => 1000,
        _ => 0,
    }
}

pub fn sound_cache_dir_with(cache_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(d) = cache_home.filter(|s| !s.is_empty()) {
        return Path::new(d).join("redku").join("sounds");
    }
    if let Some(h) = home.filter(|s| !s.is_empty()) {
        return Path::new(h).join(".cache").join("redku").join("sounds");
    }
    PathBuf::new()
}

pub fn sound_cache_dir() -> PathBuf {
    sound_cache_dir_with(
        std::env::var("XDG_CACHE_HOME").ok().as_deref(),
        std::env::var("HOME").ok().as_deref(),
    )
}

pub fn look_path(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = PathBuf::from(bin);
        return if p.exists() { Some(p) } else { None };
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(bin);
        if cand.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(m) = cand.metadata() {
                    if m.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
            }
            return Some(cand);
        }
    }
    None
}

pub fn sound_player_argv(file: &str, volume: i64) -> Option<Vec<String>> {
    if let Some(p) = look_path("pw-play") {
        return Some(vec![
            p.to_string_lossy().to_string(),
            format!("--volume={:.2}", volume as f64 / 100.0),
            file.to_string(),
        ]);
    }
    if let Some(p) = look_path("paplay") {
        return Some(vec![
            p.to_string_lossy().to_string(),
            format!("--volume={}", volume * 65536 / 100),
            file.to_string(),
        ]);
    }
    None
}

pub type PlayerArgvFn = Arc<dyn Fn(&str, i64) -> Option<Vec<String>> + Send + Sync>;
pub type PlayerRunnerFn = Arc<dyn Fn(&[String]) + Send + Sync>;

pub struct SoundPlayer {
    pub cache_dir: PathBuf,
    ready: Mutex<HashMap<String, String>>,
    last: Mutex<HashMap<String, Instant>>,
    pub player_argv: PlayerArgvFn,
    pub runner: PlayerRunnerFn,
}

impl SoundPlayer {
    pub fn new(cache_dir: PathBuf) -> SoundPlayer {
        SoundPlayer {
            cache_dir,
            ready: Mutex::new(HashMap::new()),
            last: Mutex::new(HashMap::new()),
            player_argv: Arc::new(sound_player_argv),
            runner: Arc::new(|argv: &[String]| {
                if let Some((bin, args)) = argv.split_first() {
                    let _ = std::process::Command::new(bin).args(args).status();
                }
            }),
        }
    }

    #[allow(dead_code)]
    pub fn forget(&self) {
        self.ready.lock().unwrap().clear();
        self.last.lock().unwrap().clear();
    }

    pub fn sound_file(&self, name: &str) -> Option<String> {
        {
            let ready = self.ready.lock().unwrap();
            if let Some(p) = ready.get(name) {
                return Some(p.clone());
            }
        }
        if self.cache_dir.as_os_str().is_empty() {
            return None;
        }
        let data = asset(name)?;
        std::fs::create_dir_all(&self.cache_dir).ok()?;
        let dst = self.cache_dir.join(format!("{name}.oga"));
        let stale = std::fs::metadata(&dst)
            .map(|m| m.len() != data.len() as u64)
            .unwrap_or(true);
        if stale {
            std::fs::write(&dst, data).ok()?;
        }
        let path = dst.to_string_lossy().to_string();
        self.ready
            .lock()
            .unwrap()
            .insert(name.to_string(), path.clone());
        Some(path)
    }

    pub fn resolve_sound(&self, name: &str, custom: &str) -> Option<String> {
        if !custom.is_empty() {
            if let Ok(m) = std::fs::metadata(custom) {
                if m.is_file() {
                    return Some(custom.to_string());
                }
            }
        }
        self.sound_file(name)
    }

    pub fn play(&self, name: &str, prefs: &SoundsSettings) {
        let Some(ev) = prefs.events.event(name) else {
            return;
        };
        if !prefs.enabled || !ev.enabled || prefs.volume == 0 {
            return;
        }
        let gap = sound_gap_ms(name);
        if gap > 0 {
            let mut last = self.last.lock().unwrap();
            let now = Instant::now();
            if let Some(prev) = last.get(name) {
                if now.duration_since(*prev) < Duration::from_millis(gap) {
                    return;
                }
            }
            last.insert(name.to_string(), now);
        }
        self.play_file(name, &ev.file.clone(), prefs.volume);
    }

    pub fn play_file(&self, name: &str, custom: &str, volume: i64) {
        let Some(file) = self.resolve_sound(name, custom) else {
            return;
        };
        let Some(argv) = (self.player_argv)(&file, volume) else {
            return;
        };
        if name == SOUND_VOLUME_CHANGE {
            let runner = Arc::clone(&self.runner);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                runner(&argv);
            });
        } else {
            let runner = Arc::clone(&self.runner);
            std::thread::spawn(move || runner(&argv));
        }
    }
}

static PLAYER: OnceLock<SoundPlayer> = OnceLock::new();

pub fn player() -> &'static SoundPlayer {
    PLAYER.get_or_init(|| SoundPlayer::new(sound_cache_dir()))
}

/// Live prefs from shell.json (defaults overlaid field-wise), lenient.
pub fn sound_prefs() -> SoundsSettings {
    sound_prefs_from_file(&config_dir().join("shell.json"))
}

pub fn sound_prefs_from_file(path: &Path) -> SoundsSettings {
    match std::fs::read(path) {
        Ok(b) => sound_prefs_from_bytes(&b),
        Err(_) => default_sounds_settings(),
    }
}

pub fn sound_prefs_from_bytes(body: &[u8]) -> SoundsSettings {
    let mut prefs = default_sounds_settings();
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return prefs;
    };
    let Some(s) = v.get("sounds") else {
        return prefs;
    };
    if let Some(b) = s.get("enabled").and_then(Value::as_bool) {
        prefs.enabled = b;
    }
    if let Some(n) = s.get("volume").and_then(Value::as_i64) {
        prefs.volume = n;
    }
    if let Some(events) = s.get("events").and_then(Value::as_object) {
        for (name, ev) in events {
            let Some(slot) = prefs.events.event_mut(name) else {
                continue;
            };
            if let Some(b) = ev.get("enabled").and_then(Value::as_bool) {
                slot.enabled = b;
            }
            if let Some(f) = ev.get("file").and_then(Value::as_str) {
                slot.file = f.to_string();
            }
        }
    }
    let _ = normalize_sounds(&mut prefs, false);
    prefs
}

pub fn play_sound(name: &str) {
    let prefs = sound_prefs();
    player().play(name, &prefs);
}

// sounds.preview is registered by crate::settings (Go registers it from
// startSettings, reading the live store); no second copy lives here.

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "redku-sounds-test-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn known_sound_cases() {
        for ev in SOUND_NAMES {
            assert!(known_sound(ev), "{ev}");
            assert!(asset(ev).is_some(), "no built-in clip for {ev}");
        }
        for ev in ["", "timer", "shutter ", "unknown"] {
            assert!(!known_sound(ev), "{ev:?}");
        }
    }

    #[test]
    fn load_keeps_defaults_and_clears_bad_file() {
        let prefs = sound_prefs_from_bytes(
            br#"{"sounds":{"events":{"notification":{"file":"relative.ogg"},"device-added":{"enabled":true}}}}"#,
        );
        assert!(prefs.enabled);
        assert_eq!(prefs.volume, 100);
        assert!(prefs.events.notification.enabled);
        assert_eq!(prefs.events.notification.file, "");
        assert!(prefs.events.device_added.enabled);
        assert!(!prefs.events.device_removed.enabled);
        assert!(prefs.events.power_plug.enabled);
    }

    #[test]
    fn normalize_strict_rejects_bad_files() {
        let mut s = default_sounds_settings();
        s.events.power_plug.file = "/home/me/plug.ogg".into();
        normalize_sounds(&mut s, true).unwrap();
        s.events.power_plug.file = "file:///home/me/plug.wav".into();
        normalize_sounds(&mut s, true).unwrap();
        assert_eq!(s.events.power_plug.file, "/home/me/plug.wav");
        for bad in ["plug.ogg", "/home/me/plug.txt"] {
            let mut s = default_sounds_settings();
            s.events.power_plug.file = bad.into();
            assert!(normalize_sounds(&mut s, true).is_err(), "{bad}");
        }
        let mut s = default_sounds_settings();
        s.volume = 150;
        assert!(normalize_sounds(&mut s, true).is_err());
    }

    #[test]
    fn resolve_sound_fallback() {
        let dir = tempdir("resolve");
        let player = SoundPlayer::new(dir.join("cache"));
        let custom = dir.join("mine.ogg");
        std::fs::write(&custom, "x").unwrap();
        assert_eq!(
            player
                .resolve_sound(SOUND_POWER_PLUG, custom.to_str().unwrap())
                .unwrap(),
            custom.to_string_lossy().to_string()
        );
        let got = player
            .resolve_sound(SOUND_POWER_PLUG, dir.join("gone.ogg").to_str().unwrap())
            .unwrap();
        assert!(got.ends_with("power-plug.oga"), "{got}");
    }

    #[test]
    fn verb_honours_switches() {
        let dir = tempdir("verb");
        let played = Arc::new(Mutex::new(Vec::<String>::new()));
        let rec = Arc::clone(&played);
        let player = SoundPlayer {
            cache_dir: dir.join("cache"),
            ready: Mutex::new(HashMap::new()),
            last: Mutex::new(HashMap::new()),
            player_argv: Arc::new(|file: &str, _v: i64| {
                Some(vec!["player".to_string(), file.to_string()])
            }),
            runner: Arc::new(move |argv: &[String]| {
                rec.lock().unwrap().push(
                    Path::new(argv.last().unwrap())
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .to_string(),
                );
            }),
        };
        let plays = |p: &SoundPlayer, prefs: &SoundsSettings, name: &str| {
            p.play(name, prefs);
            std::thread::sleep(Duration::from_millis(80));
        };
        let mut prefs = default_sounds_settings();
        prefs.enabled = false;
        plays(&player, &prefs, SOUND_NOTIFICATION);
        plays(&player, &prefs, SOUND_NOTIFICATION_CRITICAL);
        prefs.enabled = true;
        plays(&player, &prefs, SOUND_SHUTTER);
        assert_eq!(
            played.lock().unwrap().clone(),
            vec!["shutter.oga".to_string()]
        );

        prefs.events.notification.enabled = false;
        plays(&player, &prefs, SOUND_NOTIFICATION);
        plays(&player, &prefs, SOUND_NOTIFICATION_CRITICAL);
        assert_eq!(
            played.lock().unwrap().clone(),
            vec![
                "shutter.oga".to_string(),
                "notification-critical.oga".to_string()
            ]
        );

        prefs.events.notification.enabled = true;
        // notification gap: force clear so the re-enable isn't swallowed.
        player.last.lock().unwrap().clear();
        plays(&player, &prefs, SOUND_NOTIFICATION);
        assert_eq!(played.lock().unwrap().last().unwrap(), "notification.oga");
    }
}
