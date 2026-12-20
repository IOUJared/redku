//! Night light, power profiles, battery, idle (nightlight*.go,
//! powerprofiles.go). Ported from Go `nightlight.go`,
//! `nightlight_schedule.go`, `sun.go`, `powersounds.go`,
//! `devicesounds.go`, `autoprofile.go`, `batteryalerts.go`.
//!
//! Deviations from Go, recorded:
//! - The state-dir watcher is event-driven like Go (inotify on the
//!   marker/temp directory plus a pidfd on the backend pid, via
//!   `event_wake` and tokio `AsyncFd`): it parks with no periodic
//!   wakeups and re-reads/re-scans on file events, daemon kicks and
//!   backend death, with the settle-until-agree logic unchanged. A
//!   slow `NL_SAFETY_RECHECK` backstop covers starts that write no
//!   marker and kick nothing (the boot `restore` script path and
//!   direct `wm act nightlight.on` launches); only when no inotify
//!   watch can be installed does it keep the `NL_READ_FALLBACK`
//!   cadence. The backend pid is cached: a wake re-checks only that
//!   pid's comm unless a scan is forced.
//! - The wm-output hotplug hook runs on this module's own provider watch
//!   thread (kind `outputs`) instead of the daemon's shared wm pump.
//! - `kickPalettePark` after a profile change is the palette chunk's hook
//!   and is not called here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::daemon::Daemon;
use crate::topics::StateTopic;

#[path = "nightlight_autoprofile.rs"]
pub(crate) mod autoprofile;
#[path = "nightlight_batteryalerts.rs"]
pub(crate) mod batteryalerts;
#[path = "nightlight_schedule.rs"]
pub(crate) mod nightlight_schedule;
#[path = "nightlight_powerprofiles.rs"]
pub(crate) mod powerprofiles;
#[path = "nightlight_sun.rs"]
pub(crate) mod sun;

pub use powerprofiles::direct_powerprofiles_cli;

// ---------------------------------------------------------------------------
// civil time (std has no calendar; Go used time.Time/time.Local)

pub mod civiltime {
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
    pub struct CivilTime {
        pub year: i32,
        pub month: u32,
        pub day: u32,
        pub hour: u32,
        pub minute: u32,
        pub second: u32,
    }

    pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
        let y = if m <= 2 { y - 1 } else { y } as i64;
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = ((m + 9) % 12) as i64;
        let doy = (153 * mp + 2) / 5 + d as i64 - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146097 + doe - 719468
    }

    pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
        let z = z + 719468;
        let era = if z >= 0 { z } else { z - 146096 } / 146097;
        let doe = z - era * 146097;
        let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
    }

    impl CivilTime {
        pub fn new(
            year: i32,
            month: u32,
            day: u32,
            hour: u32,
            minute: u32,
            second: u32,
        ) -> CivilTime {
            CivilTime {
                year,
                month,
                day,
                hour,
                minute,
                second,
            }
        }
        pub fn days(&self) -> i64 {
            days_from_civil(self.year, self.month, self.day)
        }
        pub fn epoch_secs(&self) -> i64 {
            self.days() * 86400
                + self.hour as i64 * 3600
                + self.minute as i64 * 60
                + self.second as i64
        }
        pub fn from_epoch_secs(secs: i64) -> CivilTime {
            let days = secs.div_euclid(86400);
            let rem = secs.rem_euclid(86400);
            let (year, month, day) = civil_from_days(days);
            CivilTime {
                year,
                month,
                day,
                hour: (rem / 3600) as u32,
                minute: ((rem % 3600) / 60) as u32,
                second: (rem % 60) as u32,
            }
        }
        pub fn add_days(&self, n: i64) -> CivilTime {
            let mut t = *self;
            let (y, m, d) = civil_from_days(self.days() + n);
            t.year = y;
            t.month = m;
            t.day = d;
            t
        }
        /// 0 = Sunday .. 6 = Saturday (1970-01-01 was Thursday).
        pub fn weekday_sun0(&self) -> u32 {
            ((self.days() + 4).rem_euclid(7)) as u32
        }
        pub fn minute_of_day(&self) -> i64 {
            self.hour as i64 * 60 + self.minute as i64
        }
        pub fn format_clock(&self, clock24: bool) -> String {
            if clock24 {
                format!("{:02}:{:02}", self.hour, self.minute)
            } else {
                let (h12, suffix) = match self.hour {
                    0 => (12, "AM"),
                    1..=11 => (self.hour, "AM"),
                    12 => (12, "PM"),
                    h => (h - 12, "PM"),
                };
                format!("{}:{:02} {}", h12, self.minute, suffix)
            }
        }
        #[allow(dead_code)]
        pub fn format_iso(&self) -> String {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}",
                self.year, self.month, self.day, self.hour, self.minute
            )
        }
    }

    pub const WEEKDAY_ABBR: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

    fn digits(s: &str, n: usize) -> Option<u32> {
        if s.len() != n || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }

    /// Go `time.ParseInLocation` with layouts "2006-01-02T15:04" then "15:04".
    /// Returns the wall-clock fields; all shell consumers compare wall clocks.
    pub fn parse_iso_time(iso: &str) -> Option<CivilTime> {
        let iso = iso.trim();
        if let Some((date, time)) = iso.split_once('T') {
            let mut dp = date.split('-');
            let year: i32 = dp.next()?.parse().ok()?;
            let month = digits(dp.next()?, 2)?;
            let day = digits(dp.next()?, 2)?;
            if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return None;
            }
            let (hour, minute, second) = parse_hms(time)?;
            return Some(CivilTime::new(year, month, day, hour, minute, second));
        }
        let (hour, minute, second) = parse_hms(iso)?;
        Some(CivilTime::new(1970, 1, 1, hour, minute, second))
    }

    fn parse_hms(t: &str) -> Option<(u32, u32, u32)> {
        let mut p = t.split(':');
        let hour = digits(p.next()?, 2)?;
        let minute = digits(p.next()?, 2)?;
        let second = match p.next() {
            None => 0,
            Some(s) => digits(s.split('.').next()?, 2)?,
        };
        if p.next().is_some() || hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        Some((hour, minute, second))
    }

    pub fn parse_date(iso: &str) -> Option<CivilTime> {
        let mut dp = iso.trim().split('-');
        let year: i32 = dp.next()?.parse().ok()?;
        let month = digits(dp.next()?, 2)?;
        let day = digits(dp.next()?, 2)?;
        if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        Some(CivilTime::new(year, month, day, 0, 0, 0))
    }

    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: i64,
        tm_zone: *const u8,
    }

    extern "C" {
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    }

    pub fn now_epoch_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    pub fn now_epoch_f64() -> f64 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_secs_f64(),
            Err(_) => 0.0,
        }
    }

    /// Local wall clock via libc `localtime_r` (no libc crate in deps).
    pub fn now_local() -> CivilTime {
        let t = now_epoch_secs();
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        };
        let r = unsafe { localtime_r(&t, &mut tm) };
        if r.is_null() {
            return CivilTime::from_epoch_secs(t);
        }
        CivilTime::new(
            tm.tm_year + 1900,
            (tm.tm_mon + 1) as u32,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
            tm.tm_sec as u32,
        )
    }
}

// ---------------------------------------------------------------------------
// shared filesystem config helpers (perfconfig.go / actions.go)

pub(crate) fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_STATE_HOME") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    home_dir().join(".local").join("state")
}

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

pub(crate) fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_CONFIG_HOME") {
        if !d.is_empty() {
            return PathBuf::from(d).join("redku");
        }
    }
    home_dir().join(".config").join("redku")
}

pub(crate) fn parse_perf_flag(body: &[u8], key: &str) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn perf_flag(key: &str) -> bool {
    let Ok(b) = std::fs::read(config_dir().join("performance.json")) else {
        return false;
    };
    parse_perf_flag(&b, key)
}

#[allow(dead_code)]
pub(crate) fn perf_flag_default(key: &str, def: bool) -> bool {
    let Ok(b) = std::fs::read(config_dir().join("performance.json")) else {
        return def;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&b) else {
        return def;
    };
    v.get(key).and_then(Value::as_bool).unwrap_or(def)
}

pub(crate) fn read_trim(path: &Path) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

pub(crate) fn write_json_file(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    body.push('\n');
    let tmp = tmp_path(path);
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

pub(crate) fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

// Test-only: pins the `qs ipc call` argv shape; production callers use the
// theming/actions ipc helpers.
#[cfg(test)]
pub(crate) fn qs_argv(select: &[String], target: &str, func: &str, args: &[&str]) -> Vec<String> {
    let mut argv: Vec<String> = select.to_vec();
    argv.push("ipc".to_string());
    argv.push("call".to_string());
    argv.push(target.to_string());
    argv.push(func.to_string());
    for a in args {
        argv.push(a.to_string());
    }
    argv
}

// ---------------------------------------------------------------------------
// night light state

pub const NL_DEFAULT_TEMP: i64 = 4000;

/// How long the user-manager probe may take before the script runs
/// unscoped instead.
pub const NL_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

/// Whether a `systemctl --user is-system-running` answer names a
/// manager that is up. Degraded/starting exit nonzero but answered.
fn user_manager_accepts(output: &str) -> bool {
    matches!(output.trim(), "running" | "degraded" | "starting")
}

/// Bounded probe: a wedged user manager must not stall a toggle.
fn nightlight_user_manager() -> bool {
    use std::io::Read as _;
    let Some(systemctl) = crate::media::sounds::look_path("systemctl") else {
        return false;
    };
    let mut child = match std::process::Command::new(systemctl)
        .args(["--user", "is-system-running"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let deadline = std::time::Instant::now() + NL_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    user_manager_accepts(&out)
}

/// The argv the backend script runs under: scoped into app.slice when
/// systemd-run and a live user manager are both there (so oomd may
/// kill the helper, not the desktop), direct otherwise.
fn nightlight_command_with(
    has_systemd_run: bool,
    manager_ok: bool,
    bin: &str,
    args: &[&str],
) -> (String, Vec<String>) {
    if has_systemd_run && manager_ok {
        let mut argv: Vec<String> = [
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--slice=app.slice",
            "--",
            bin,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        argv.extend(args.iter().map(|s| s.to_string()));
        return ("systemd-run".to_string(), argv);
    }
    (
        bin.to_string(),
        args.iter().map(|s| s.to_string()).collect(),
    )
}

fn nightlight_command(bin: &str, args: &[&str]) -> (String, Vec<String>) {
    let has_systemd_run = crate::media::sounds::look_path("systemd-run").is_some();
    let manager_ok = has_systemd_run && nightlight_user_manager();
    nightlight_command_with(has_systemd_run, manager_ok, bin, args)
}
pub const ERR_NIGHTLIGHT_UNAVAILABLE: &str = "night light is not available on this desktop";
pub const ERR_NIGHTLIGHT_SCHEDULE: &str = "night light schedule mode must be off, sun or clock";

pub struct NightlightState {
    topic: Arc<StateTopic>,
    caps_fn: Arc<dyn Fn() -> String + Send + Sync>,
    process_cache: Mutex<String>,
    state_dir: PathBuf,
    temp_file: PathBuf,
    script_bin: String,
    sched: Mutex<nightlight_schedule::SchedState>,
    /// Serializes a whole set/tick pass so a tick cannot act on a
    /// schedule snapshot a concurrent set has already replaced.
    sched_action: Mutex<()>,
    sched_file: PathBuf,
    sched_kick: Arc<Notify>,
    /// Wakes the watcher to re-scan /proc and re-read marker/temp now;
    /// fired by daemon-initiated intents so they stay immediate.
    proc_kick: Arc<Notify>,
    rearm: Mutex<RearmState>,
    rearm_grace_ms: std::sync::atomic::AtomicU64,
}

struct RearmState {
    seen: bool,
    sig: String,
    generation: u64,
}

pub fn nightlight_paths() -> (PathBuf, PathBuf) {
    let base = state_dir();
    let temp = base.join("redku-nightlight");
    (base, temp)
}

impl NightlightState {
    pub fn new(topic: Arc<StateTopic>) -> NightlightState {
        let (dir, temp) = nightlight_paths();
        Self::with_paths(
            topic,
            dir,
            temp,
            Arc::new(default_caps_backend()),
            "redku-cmd-nightlight".to_string(),
        )
    }

    pub fn with_paths(
        topic: Arc<StateTopic>,
        state_dir: PathBuf,
        temp_file: PathBuf,
        caps_fn: Arc<dyn Fn() -> String + Send + Sync>,
        script_bin: String,
    ) -> NightlightState {
        let sched_file = state_dir.join("redku-nightlight-schedule.json");
        let st = NightlightState {
            topic,
            caps_fn,
            process_cache: Mutex::new(String::new()),
            state_dir,
            temp_file,
            script_bin,
            sched: Mutex::new(nightlight_schedule::SchedState::new()),
            sched_action: Mutex::new(()),
            sched_file,
            sched_kick: Arc::new(Notify::new()),
            proc_kick: Arc::new(Notify::new()),
            rearm: Mutex::new(RearmState {
                seen: false,
                sig: String::new(),
                generation: 0,
            }),
            rearm_grace_ms: std::sync::atomic::AtomicU64::new(4000),
        };
        st.load_schedule();
        st
    }

    #[allow(dead_code)]
    pub fn set_rearm_grace(&self, grace: Duration) {
        self.rearm_grace_ms
            .store(grace.as_millis() as u64, Ordering::SeqCst);
    }
    pub fn rearm_grace(&self) -> Duration {
        Duration::from_millis(self.rearm_grace_ms.load(Ordering::SeqCst))
    }

    fn backend(&self) -> String {
        {
            let cache = self.process_cache.lock().unwrap();
            if !cache.is_empty() {
                return cache.clone();
            }
        }
        let name = (self.caps_fn)();
        if !name.is_empty() {
            *self.process_cache.lock().unwrap() = name.clone();
        }
        name
    }

    pub fn intent(&self, args: &[&str]) -> Result<(), String> {
        if self.backend().is_empty() {
            self.publish(false);
            return Err(ERR_NIGHTLIGHT_UNAVAILABLE.to_string());
        }
        let err = self.run_script(args);
        self.proc_kick.notify_one();
        self.publish(self.running());
        err
    }

    fn run_script(&self, args: &[&str]) -> Result<(), String> {
        let (program, argv) = nightlight_command(&self.script_bin, args);
        let mut cmd = std::process::Command::new(&program);
        cmd.args(&argv);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(|| {
                    // PR_SET_PDEATHSIG=1, SIGKILL=9 (Go SysProcAttr.Pdeathsig).
                    extern "C" {
                        fn prctl(option: i32, ...) -> i32;
                    }
                    if prctl(1, 9) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        match cmd.output() {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout).to_string()
                    + &String::from_utf8_lossy(&out.stderr);
                eprintln!(
                    "redku-shell: nightlight {args:?}: exit {}: {}",
                    out.status,
                    text.trim()
                );
                Err(format!("exit status: {}", out.status))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Records a connector set; on a move with the marker set, debounces a
    /// re-claim. Needs `Arc<Self>` for the heal thread — see
    /// `rearm_on_outputs_shared`.
    #[allow(dead_code)]
    pub fn rearm_on_outputs(self: &Arc<Self>, outputs: &[redku_wm_protocol::Output]) {
        rearm_on_outputs_arc(self, outputs);
    }

    pub fn heal_now(&self) {
        if !self.marker_enabled() {
            return;
        }
        if let Err(e) = self.intent(&["on"]) {
            if e != ERR_NIGHTLIGHT_UNAVAILABLE {
                eprintln!("redku-shell: night light: hotplug re-claim failed: {e}");
            }
        }
    }

    pub fn marker_enabled(&self) -> bool {
        !self.state_dir.as_os_str().is_empty()
            && self.state_dir.join("redku-nightlight-enabled").exists()
    }

    pub fn frame_value(&self, on: bool) -> Value {
        let (margin, start, stop) = {
            let s = self.sched.lock().unwrap();
            (s.margin_min, s.start_min, s.stop_min)
        };
        json!({
            "on": on,
            "temperature": self.saved_temp(),
            "schedule": self.schedule_mode(),
            "marginMin": margin,
            "startAt": start,
            "stopAt": stop,
        })
    }

    pub fn publish(&self, on: bool) {
        let frame = self.frame_value(on);
        self.topic.publish_json(&frame);
    }

    pub fn saved_temp(&self) -> i64 {
        saved_temp_at(&self.temp_file)
    }

    pub fn running(&self) -> bool {
        self.running_pid().0
    }

    pub fn running_pid(&self) -> (bool, i64) {
        let proc = self.backend();
        if proc.is_empty() {
            return (false, 0);
        }
        running_pid_scan(&proc)
    }

    pub fn schedule_mode(&self) -> String {
        self.sched.lock().unwrap().mode.clone()
    }

    pub fn set_schedule(
        &self,
        mode: &str,
        margin_min: Option<i64>,
        start_min: Option<i64>,
        stop_min: Option<i64>,
    ) -> Result<(), String> {
        nightlight_schedule::set_schedule(self, mode, margin_min, start_min, stop_min)
    }

    pub fn tick_schedule(&self) {
        nightlight_schedule::tick_schedule(self)
    }

    #[allow(dead_code)]
    pub fn next_schedule_wait(&self, now: civiltime::CivilTime) -> Duration {
        nightlight_schedule::next_schedule_wait(self, now)
    }

    pub fn kick_schedule(&self) {
        self.sched_kick.notify_one();
    }

    pub fn load_schedule(&self) {
        nightlight_schedule::load_schedule(self)
    }

    // Accessors used by the schedule submodule.
    pub(crate) fn sched_lock(&self) -> std::sync::MutexGuard<'_, nightlight_schedule::SchedState> {
        self.sched.lock().unwrap()
    }
    pub(crate) fn sched_action_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.sched_action.lock().unwrap()
    }
    pub(crate) fn sched_file(&self) -> &Path {
        &self.sched_file
    }
    pub(crate) fn kick_notify(&self) -> &Notify {
        &self.sched_kick
    }
}

fn default_caps_backend() -> impl Fn() -> String + Send + Sync {
    let client = Arc::new(redku_wm::Client::open());
    move || match client.caps() {
        Ok(caps) => caps.night_light_process,
        Err(_) => String::new(),
    }
}

pub fn output_set_sig(outputs: &[redku_wm_protocol::Output]) -> String {
    let mut names: Vec<&str> = outputs
        .iter()
        .filter(|o| !o.disabled)
        .map(|o| o.name.as_str())
        .collect();
    names.sort_unstable();
    names.join(",")
}

pub fn saved_temp_at(temp_file: &Path) -> i64 {
    match std::fs::read_to_string(temp_file) {
        Ok(body) => match body.trim().parse::<i64>() {
            Ok(v) if v > 0 => v,
            _ => NL_DEFAULT_TEMP,
        },
        Err(_) => NL_DEFAULT_TEMP,
    }
}

pub fn proc_comm_is(pid: &str, name: &str) -> bool {
    if pid.parse::<i64>().is_err() {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(b) => b.trim() == name,
        Err(_) => false,
    }
}

pub fn running_pid_scan(proc: &str) -> (bool, i64) {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return (false, 0);
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if proc_comm_is(&name, proc) {
            return (true, name.parse().unwrap_or(0));
        }
    }
    (false, 0)
}

/// The earlier of two deadlines (both already in the future for the
/// caller's cadence bookkeeping), or `now` when one has passed.
pub fn next_wake(
    now: tokio::time::Instant,
    next_reads: tokio::time::Instant,
    next_scan: tokio::time::Instant,
) -> tokio::time::Instant {
    let wake = next_reads.min(next_scan);
    if wake < now {
        now
    } else {
        wake
    }
}
/// Full /proc scan fallback when the backend pid is unknown or absent;
/// also the comm-recheck cadence while a known pid has no pidfd.
pub const NL_PID_SCAN_FALLBACK: Duration = Duration::from_secs(2);
/// Marker/temp re-read cadence used only when no inotify watch can be
/// installed (the no-watch fallback path).
pub const NL_READ_FALLBACK: Duration = Duration::from_secs(2);
/// Slow safety recheck: one marker/temp re-read and backend resolve
/// with no event at all. Covers the two start paths that neither
/// write the marker nor kick the watcher: the boot `restore` script
/// (marker pre-existing, backend started seconds after daemon start)
/// and a direct `redku wm act nightlight.on` launch.
pub const NL_SAFETY_RECHECK: Duration = Duration::from_secs(60);
pub const NL_SETTLE: Duration = Duration::from_secs(2);
pub const NL_SETTLE_POLL: Duration = Duration::from_millis(100);

/// What the watcher should do for the backend pid this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PidDecision {
    /// Cached pid verified alive; no scan.
    Running(i64),
    /// Run one full /proc scan (and cache any pid it finds).
    Scan,
    /// Pid unknown and a scan is not due yet; report absent, no scan.
    Absent,
}

/// Pure cache policy: a live cached pid never scans; a dead cached pid
/// scans once (a replacement may already run under a new pid); an
/// unknown pid scans only when due (fallback cadence or a kick).
pub fn pid_decision(known: Option<i64>, cached_alive: bool, scan_due: bool) -> PidDecision {
    match known {
        Some(pid) if cached_alive => PidDecision::Running(pid),
        Some(_) => PidDecision::Scan,
        None if scan_due => PidDecision::Scan,
        None => PidDecision::Absent,
    }
}

/// Resolve "backend running?" for one watcher poll, scanning /proc
/// only when `pid_decision` says so. A dead cached pid is dropped
/// before scanning so a stale pid never survives a miss.
pub fn resolve_running(
    s: &NightlightState,
    known: &mut Option<i64>,
    next_scan: &mut tokio::time::Instant,
    force_scan: bool,
) -> bool {
    let proc = s.backend();
    if proc.is_empty() {
        *known = None;
        return false;
    }
    let cached_alive = known.is_some_and(|pid| proc_comm_is(&pid.to_string(), &proc));
    let scan_due = force_scan || tokio::time::Instant::now() >= *next_scan;
    match pid_decision(*known, cached_alive, scan_due) {
        PidDecision::Running(_) => true,
        PidDecision::Absent => false,
        PidDecision::Scan => {
            *known = None;
            *next_scan = tokio::time::Instant::now() + NL_PID_SCAN_FALLBACK;
            let (found_on, found) = s.running_pid();
            if found_on && found > 0 {
                *known = Some(found);
            }
            found_on
        }
    }
}

// ---------------------------------------------------------------------------
// power sounds + device sounds (powersounds.go, devicesounds.go, inline)

pub const POWER_SUPPLY_ROOT: &str = "/sys/class/power_supply";
pub const BATTERY_LOW_PERCENT: i64 = 4;
pub const BATTERY_LOW_REPEAT: Duration = Duration::from_secs(60);
pub const POWER_RECONCILE: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct PowerState {
    pub have_ac: bool,
    pub online: bool,
    pub present: bool,
    pub discharging: bool,
    pub full: bool,
    pub percent: i64,
}

pub fn read_power_state() -> PowerState {
    read_power_state_from(Path::new(POWER_SUPPLY_ROOT))
}

pub fn read_power_state_from(root: &Path) -> PowerState {
    let mut st = PowerState::default();
    let Ok(entries) = std::fs::read_dir(root) else {
        return st;
    };
    for e in entries.flatten() {
        let base = e.path();
        match read_trim(&base.join("type")).as_str() {
            "Mains" => {
                st.have_ac = true;
                if read_trim(&base.join("online")) == "1" {
                    st.online = true;
                }
            }
            "Battery" => {
                if read_trim(&base.join("scope")).eq_ignore_ascii_case("Device") {
                    continue;
                }
                if read_trim(&base.join("present")) == "1" {
                    st.present = true;
                }
                match read_trim(&base.join("status")).to_lowercase().as_str() {
                    "discharging" => st.discharging = true,
                    "full" => st.full = true,
                    _ => {}
                }
                if let Ok(n) = read_trim(&base.join("capacity")).parse::<i64>() {
                    st.percent = n;
                }
            }
            _ => {}
        }
    }
    st
}

#[derive(Default)]
pub struct PowerCue {
    ac_seen: bool,
    last_ac: bool,
    low_active: bool,
    last_low_secs: i64,
    full_seen: bool,
    last_full: bool,
}

impl PowerCue {
    pub fn step(&mut self, st: &PowerState, now_secs: i64) -> Vec<String> {
        let mut cues = Vec::new();
        if st.have_ac {
            if !self.ac_seen {
                self.ac_seen = true;
                self.last_ac = st.online;
            } else if st.online != self.last_ac {
                self.last_ac = st.online;
                cues.push(
                    if st.online {
                        "power-plug"
                    } else {
                        "power-unplug"
                    }
                    .to_string(),
                );
            }
        }
        if st.present {
            let full = st.full && (st.online || !st.have_ac);
            if !self.full_seen {
                self.full_seen = true;
            } else if full && !self.last_full {
                cues.push("battery-full".to_string());
            }
            self.last_full = full;
        }
        let low = st.present && st.discharging && st.percent < BATTERY_LOW_PERCENT;
        if low {
            if !self.low_active
                || now_secs - self.last_low_secs >= BATTERY_LOW_REPEAT.as_secs() as i64
            {
                cues.push("battery-low".to_string());
                self.last_low_secs = now_secs;
            }
            self.low_active = true;
        } else {
            self.low_active = false;
        }
        cues
    }
}

pub fn power_cue_wait(
    c: &PowerCue,
    bus_events: bool,
    usb_events: bool,
    device_cues: bool,
    now_secs: i64,
) -> Duration {
    if c.low_active {
        let wait = BATTERY_LOW_REPEAT.as_secs() as i64 - (now_secs - c.last_low_secs);
        if wait < 1 {
            return Duration::from_secs(1);
        }
        if (wait as u64) < POWER_RECONCILE.as_secs() {
            return Duration::from_secs(wait as u64);
        }
    }
    if !bus_events || (device_cues && !usb_events) {
        return POWER_RECONCILE;
    }
    Duration::ZERO
}

pub const USB_DEVICES_ROOT: &str = "/sys/bus/usb/devices";

pub fn usb_devices(root: &Path) -> Option<HashSet<String>> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut out = HashSet::new();
    for e in entries.flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if n.starts_with("usb") || n.contains(':') {
            continue;
        }
        out.insert(n);
    }
    Some(out)
}

#[derive(Default)]
pub struct DeviceCue {
    seen: bool,
    last: Option<HashSet<String>>,
    suspend_offset: Duration,
}

impl DeviceCue {
    pub fn step_with_suspend(
        &mut self,
        now: Option<HashSet<String>>,
        suspend_offset: Duration,
    ) -> Vec<String> {
        let reseed = !self.seen || suspend_offset > self.suspend_offset + Duration::from_millis(20);
        self.suspend_offset = suspend_offset;
        self.step_now(now, reseed)
    }
    pub fn step_now(&mut self, now: Option<HashSet<String>>, reseed: bool) -> Vec<String> {
        let Some(now) = now else { return Vec::new() };
        let prev = self.last.take();
        self.seen = true;
        self.last = Some(now.clone());
        if reseed {
            return Vec::new();
        }
        let mut cues = Vec::new();
        if let Some(prev) = &prev {
            if now.iter().any(|n| !prev.contains(n)) {
                cues.push("device-added".to_string());
            }
            if prev.iter().any(|n| !now.contains(n)) {
                cues.push("device-removed".to_string());
            }
        }
        cues
    }
}

/// CLOCK_BOOTTIME - CLOCK_MONOTONIC via clock_gettime (sleepwake.go).
pub fn system_suspend_offset() -> Duration {
    #[repr(C)]
    struct Timespec {
        tv_sec: i64,
        tv_nsec: i64,
    }
    extern "C" {
        fn clock_gettime(clk: i32, ts: *mut Timespec) -> i32;
    }
    let mut boot = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let mut mono = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let r1 = unsafe { clock_gettime(7, &mut boot) };
    let r2 = unsafe { clock_gettime(1, &mut mono) };
    if r1 != 0 || r2 != 0 {
        return Duration::ZERO;
    }
    let diff_ns = (boot.tv_sec - mono.tv_sec) * 1_000_000_000 + (boot.tv_nsec - mono.tv_nsec);
    if diff_ns <= 0 {
        Duration::ZERO
    } else {
        Duration::from_nanos(diff_ns as u64)
    }
}

// ---------------------------------------------------------------------------
// register

pub fn register(daemon: &Daemon) {
    let topic = daemon.register_topic("nightlight");
    let state = Arc::new(NightlightState::new(topic));
    let publish_state = Arc::clone(&state);
    publish_state.publish(publish_state.running());

    // battery-alerts.test is registered by settings (Go registers it
    // from startSettings); not duplicated here.

    {
        let s = Arc::clone(&state);
        daemon.register_call("nightlight.toggle", move |_args: Value| {
            s.intent(&["toggle"])?;
            Ok(Value::Null)
        });
    }
    {
        let s = Arc::clone(&state);
        daemon.register_call("nightlight.set", move |args: Value| {
            nightlight_set(&s, &args)
        });
    }

    // power profiles + battery alerts sounds watchers
    powerprofiles::register_powerprofiles(daemon);
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let s = Arc::clone(&state);
        handle.spawn(async move { watch_nightlight(s).await });
        let s2 = Arc::clone(&state);
        handle.spawn(async move { nightlight_schedule::run_schedule_loop(s2).await });
        handle.spawn(async { autoprofile::watch_auto_power_saver().await });
        handle.spawn(async { watch_power_sounds().await });
        // Output hotplug re-arm rides the daemon's single full wm
        // watch via the on_wm_outputs hook (was: a second provider
        // watch process thread here).
        let s3 = Arc::clone(&state);
        let mut hooks = daemon.hooks.lock().unwrap_or_else(|e| e.into_inner());
        hooks.on_wm_outputs = Some(Arc::new(move |_daemon, outputs| {
            rearm_on_outputs_arc(&s3, outputs);
        }));
    }
}

fn nightlight_set(s: &NightlightState, args: &Value) -> Result<Value, String> {
    let obj = args.as_object().cloned().unwrap_or_default();
    let on = obj.get("on").and_then(Value::as_bool);
    let temperature = obj.get("temperature").and_then(Value::as_i64).unwrap_or(0);
    let schedule = obj
        .get("schedule")
        .and_then(Value::as_str)
        .map(str::to_string);
    let margin_min = obj.get("marginMin").and_then(Value::as_i64);
    let start_at = obj.get("startAt").and_then(Value::as_i64);
    let stop_at = obj.get("stopAt").and_then(Value::as_i64);

    if schedule.is_some() || start_at.is_some() || stop_at.is_some() {
        let mode = schedule.unwrap_or_else(|| s.schedule_mode());
        s.set_schedule(&mode, margin_min, start_at, stop_at)?;
        s.tick_schedule();
        s.publish(s.running());
        if on.is_none() {
            return Ok(json!({"ok": true, "schedule": s.schedule_mode()}));
        }
    }
    if let Some(true) = on {
        if temperature > 0 {
            let temp = temperature.to_string();
            s.intent(&["on", &temp])?;
        } else {
            s.intent(&["on"])?;
        }
        return Ok(Value::Null);
    }
    if on.is_some() {
        s.intent(&["off"])?;
        return Ok(Value::Null);
    }
    Ok(json!({"ok": true, "schedule": s.schedule_mode()}))
}

/// Test instrumentation for the watcher loop.
#[derive(Default)]
pub(crate) struct NightlightWatchOpts {
    /// When true the watcher never installs inotify and keeps the
    /// deadline cadence (the no-watch fallback path).
    pub force_poll: bool,
    /// Slow safety recheck cadence (production `NL_SAFETY_RECHECK`).
    pub safety: Duration,
    /// Counts watcher loop iterations (wakeups handled).
    pub wakeups: Option<Arc<std::sync::atomic::AtomicU64>>,
}

async fn watch_nightlight(s: Arc<NightlightState>) {
    watch_nightlight_inner(s, NightlightWatchOpts::default()).await
}

/// Unified pidfd_open syscall number (x86_64, aarch64 and i386 agree
/// since the 2019 syscall allocation); no libc crate is linked here,
/// matching the hand-declared externs elsewhere in this daemon.
const SYS_PIDFD_OPEN: i64 = 434;
const PIDFD_NONBLOCK: i64 = 0o4000;

extern "C" {
    fn syscall(num: i64, ...) -> i64;
}

/// Opens a nonblocking pidfd for `pid` (10x: `AsyncFd` needs it), or
/// None when the kernel has no pidfd or the process is already gone.
fn pidfd_open(pid: i64) -> Option<std::fs::File> {
    use std::os::unix::io::FromRawFd;
    if pid <= 0 {
        return None;
    }
    // SAFETY: pidfd_open(pid, PIDFD_NONBLOCK) with a positive pid.
    let fd = unsafe { syscall(SYS_PIDFD_OPEN, pid as i32, PIDFD_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    // SAFETY: fd is a fresh pidfd; the returned File owns it.
    Some(unsafe { std::fs::File::from_raw_fd(fd as i32) })
}

type AsyncFdFile = tokio::io::unix::AsyncFd<std::fs::File>;

fn async_fd_file(file: std::fs::File) -> Option<AsyncFdFile> {
    // SAFETY: `file` owns its (nonblocking: inotify_init1 / pidfd_open
    // PIDFD_NONBLOCK) fd for the AsyncFd's whole lifetime, and the fd
    // number never changes while registered.
    unsafe { AsyncFdFile::register(file).ok() }
}

const NL_DIR_MASK: u32 = crate::event_wake::IN_CLOSE_WRITE
    | crate::event_wake::IN_MOVED_TO
    | crate::event_wake::IN_DELETE
    | crate::event_wake::IN_MOVED_FROM
    | crate::event_wake::IN_CREATE
    | crate::event_wake::IN_DELETE_SELF
    | crate::event_wake::IN_MOVE_SELF;

enum DirWatchKind {
    /// Watching this directory itself for marker/temp entry changes.
    Dir(PathBuf),
    /// Directory missing: watching `ancestor` (the wd key's dir) for
    /// its child `name` to appear, at which point `target` installs.
    Await(String, PathBuf),
}

type DirWatches = HashMap<i32, DirWatchKind>;

fn install_dir_watches(af: &AsyncFdFile, watches: &mut DirWatches, targets: &[PathBuf]) {
    use crate::event_wake::add_watch;
    use std::os::unix::io::AsRawFd;
    let fd = af.get_ref().as_raw_fd();
    for target in targets {
        if watches
            .values()
            .any(|w| matches!(w, DirWatchKind::Dir(d) if d == target))
        {
            continue;
        }
        watches.retain(|_, w| !matches!(w, DirWatchKind::Await(_, t) if t == target));
        if target.is_dir() {
            if let Ok(wd) = add_watch(fd, target, NL_DIR_MASK) {
                watches.insert(wd, DirWatchKind::Dir(target.clone()));
            }
            continue;
        }
        // Nearest existing ancestor carries the watch for the missing
        // child's creation; the next install round walks one level in.
        let Some(ancestor) = target.ancestors().skip(1).find(|p| p.is_dir()) else {
            continue;
        };
        let Ok(rel) = target.strip_prefix(ancestor) else {
            continue;
        };
        let Some(first) = rel.components().next() else {
            continue;
        };
        let name = first.as_os_str().to_string_lossy().into_owned();
        if let Ok(wd) = add_watch(fd, ancestor, NL_DIR_MASK) {
            watches.insert(wd, DirWatchKind::Await(name, target.clone()));
        }
    }
}

/// Folds one drained event batch into "marker/temp changed?". Gone
/// directory watches are dropped here; the caller reinstalls before
/// re-reading, so a write racing the reinstall is read, not lost.
fn scan_nightlight_events(
    events: &[crate::event_wake::InotifyEvent],
    watches: &mut DirWatches,
    marker_name: &str,
    temp_name: &str,
) -> bool {
    use crate::event_wake::{
        IN_CREATE, IN_DELETE_SELF, IN_IGNORED, IN_MOVED_TO, IN_MOVE_SELF, IN_Q_OVERFLOW,
    };
    let mut changed = false;
    let mut gone: Vec<i32> = Vec::new();
    for ev in events {
        if ev.mask & IN_Q_OVERFLOW != 0 {
            watches.clear();
            return true;
        }
        match watches.get(&ev.wd) {
            Some(DirWatchKind::Dir(_)) => {
                if ev.mask & (IN_DELETE_SELF | IN_MOVE_SELF | IN_IGNORED) != 0 {
                    gone.push(ev.wd);
                    changed = true;
                } else if ev.name == marker_name || ev.name == temp_name {
                    changed = true;
                }
            }
            Some(DirWatchKind::Await(name, _))
                if ev.mask & (IN_CREATE | IN_MOVED_TO) != 0 && ev.name == *name =>
            {
                changed = true;
            }
            Some(DirWatchKind::Await(_, _)) => {}
            None => {}
        }
    }
    for wd in gone {
        watches.remove(&wd);
    }
    changed
}

/// Event-driven watcher (Go's inotify+pidfd loop): parks on the
/// inotify fd, the backend pidfd and the daemon kick until one fires,
/// a fallback deadline expires (only when no watch is installed, or
/// when a known pid has no pidfd), or the safety recheck is due.
/// The backend pid is cached after a scan: a wake re-checks only that
/// pid, a full /proc scan runs on file events, kicks, pidfd death and
/// the safety recheck. A transition settles for up to `NL_SETTLE` at
/// `NL_SETTLE_POLL`, re-scanning each poll so a helper that is still
/// starting is found as soon as it appears.
async fn watch_nightlight_inner(s: Arc<NightlightState>, opts: NightlightWatchOpts) {
    use crate::event_wake::{drain_events, inotify_init};
    use std::os::unix::io::FromRawFd;

    let safety_every = if opts.safety.is_zero() {
        NL_SAFETY_RECHECK
    } else {
        opts.safety
    };
    let wakeups = opts.wakeups.clone();

    // Watches install before the initial read so a write racing
    // startup queues as an event instead of being lost.
    let mut ino_af: Option<AsyncFdFile> = if opts.force_poll {
        None
    } else {
        match inotify_init() {
            Ok(fd) => {
                // SAFETY: fd is a fresh inotify instance from
                // inotify_init1 (nonblocking); the File owns it.
                let file = unsafe { std::fs::File::from_raw_fd(fd) };
                async_fd_file(file)
            }
            Err(err) => {
                eprintln!(
                    "redku-shell: nightlight inotify unavailable, polling state files: {err}"
                );
                None
            }
        }
    };
    let marker_name = "redku-nightlight-enabled".to_string();
    let temp_name = s
        .temp_file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut targets: Vec<PathBuf> = vec![s.state_dir.clone()];
    if let Some(parent) = s.temp_file.parent() {
        if !targets.iter().any(|t| t == parent) {
            targets.push(parent.to_path_buf());
        }
    }
    let mut watches: DirWatches = HashMap::new();
    if let Some(af) = &ino_af {
        install_dir_watches(af, &mut watches, &targets);
    }

    let (mut on, pid) = s.running_pid();
    let mut known: Option<i64> = if on && pid > 0 { Some(pid) } else { None };
    let mut pidfd_af: Option<AsyncFdFile> = None;
    let mut pidfd_for: Option<i64> = None;
    if let Some(pid) = known {
        if let Some(af) = pidfd_open(pid).and_then(async_fd_file) {
            pidfd_af = Some(af);
            pidfd_for = Some(pid);
        }
    }
    let mut temp = s.saved_temp();
    let mut read_temp = temp;
    let mut marker = s.marker_enabled();
    let mut next_scan = tokio::time::Instant::now() + NL_PID_SCAN_FALLBACK;
    let mut safety_at = tokio::time::Instant::now() + safety_every;
    let mut fallback_at = tokio::time::Instant::now() + NL_READ_FALLBACK;
    let mut pid_check_at = tokio::time::Instant::now() + NL_PID_SCAN_FALLBACK;

    enum Wake {
        Kick,
        /// None: the inotify read failed; drop the watch entirely.
        Inotify(Option<Vec<crate::event_wake::InotifyEvent>>),
        Pidfd,
        Timeout,
    }

    loop {
        if let Some(af) = &ino_af {
            install_dir_watches(af, &mut watches, &targets);
        }
        let has_watch = ino_af.is_some() && !watches.is_empty();
        let now = tokio::time::Instant::now();
        let mut deadline = safety_at;
        if !has_watch {
            deadline = next_wake(now, deadline, fallback_at);
        }
        if known.is_some() && pidfd_af.is_none() {
            deadline = next_wake(now, deadline, pid_check_at);
        }
        let wake = tokio::select! {
            _ = s.proc_kick.notified() => Wake::Kick,
            events = async {
                match &ino_af {
                    Some(af) => match af.readable().await {
                        Ok(mut guard) => {
                            guard.clear_ready();
                            drain_events(af.get_ref()).ok()
                        }
                        Err(_) => Some(Vec::new()),
                    },
                    None => std::future::pending().await,
                }
            } => Wake::Inotify(events),
            _ = async {
                match &pidfd_af {
                    Some(af) => {
                        let _ = af.readable().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => Wake::Pidfd,
            _ = tokio::time::sleep_until(deadline) => Wake::Timeout,
        };
        if let Some(counter) = &wakeups {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let now = tokio::time::Instant::now();
        let mut fs_changed = false;
        let mut kicked = false;
        let mut pidfd_hit = false;
        match wake {
            Wake::Kick => kicked = true,
            Wake::Pidfd => pidfd_hit = true,
            Wake::Inotify(Some(events)) => {
                fs_changed =
                    scan_nightlight_events(&events, &mut watches, &marker_name, &temp_name);
            }
            Wake::Inotify(None) => {
                // A failed inotify read must not re-fire forever:
                // drop to the fallback cadence (presence does the same).
                eprintln!("redku-shell: nightlight inotify read failed; polling state files");
                ino_af = None;
                watches.clear();
                fs_changed = true;
            }
            Wake::Timeout => {}
        }
        let fallback_hit = !has_watch && now >= fallback_at;
        let safety_hit = now >= safety_at;
        if let Some(af) = &ino_af {
            install_dir_watches(af, &mut watches, &targets);
        }
        if pidfd_hit {
            pidfd_af = None;
            pidfd_for = None;
        }
        if kicked || fs_changed || safety_hit || fallback_hit {
            marker = s.marker_enabled();
            read_temp = s.saved_temp();
        }
        let force = kicked || fs_changed || safety_hit || fallback_hit || pidfd_hit;
        let mut next = resolve_running(&s, &mut known, &mut next_scan, force);
        if marker != next {
            // Settle: wait up to NL_SETTLE for /proc truth to agree
            // with intent; a pidfd death cuts a poll short.
            let settle_deadline = tokio::time::Instant::now() + NL_SETTLE;
            loop {
                let got = resolve_running(&s, &mut known, &mut next_scan, true);
                next = got;
                if got == marker || tokio::time::Instant::now() >= settle_deadline {
                    break;
                }
                let mut died = false;
                tokio::select! {
                    _ = async {
                        match &pidfd_af {
                            Some(af) => {
                                let _ = af.readable().await;
                            }
                            None => std::future::pending::<()>().await,
                        }
                    } => died = true,
                    _ = tokio::time::sleep(NL_SETTLE_POLL) => {}
                }
                if died {
                    pidfd_af = None;
                    pidfd_for = None;
                }
            }
        }
        // (Re)arm the pidfd for the known backend pid, if any.
        match known {
            Some(pid) if pidfd_for != Some(pid) => {
                pidfd_af = pidfd_open(pid).and_then(async_fd_file);
                pidfd_for = if pidfd_af.is_some() { Some(pid) } else { None };
            }
            None => {
                pidfd_af = None;
                pidfd_for = None;
            }
            _ => {}
        }
        let settled_now = tokio::time::Instant::now();
        if pidfd_af.is_none() && known.is_some() {
            pid_check_at = settled_now + NL_PID_SCAN_FALLBACK;
        }
        if next_scan <= settled_now {
            next_scan = settled_now + NL_PID_SCAN_FALLBACK;
        }
        if next != on || read_temp != temp {
            on = next;
            temp = read_temp;
            s.publish(on);
        }
        safety_at = tokio::time::Instant::now() + safety_every;
        if !has_watch {
            fallback_at = tokio::time::Instant::now() + NL_READ_FALLBACK;
        }
    }
}

/// Debounced re-claim for the Arc-held state (the &self method cannot spawn
/// a debounced heal without an Arc; the watch thread owns this path).
fn rearm_on_outputs_arc(state: &Arc<NightlightState>, outputs: &[redku_wm_protocol::Output]) {
    let sig = output_set_sig(outputs);
    let changed = {
        let mut r = state.rearm.lock().unwrap();
        let changed = r.seen && sig != r.sig;
        r.seen = true;
        r.sig = sig;
        changed
    };
    if !changed || !state.marker_enabled() {
        return;
    }
    // Only a moved set re-arms the debounce (Go resets its heal timer
    // solely on change); identical frames never push the re-claim back.
    let generation = {
        let mut r = state.rearm.lock().unwrap();
        r.generation += 1;
        r.generation
    };
    let grace = state.rearm_grace();
    let st = Arc::clone(state);
    std::thread::spawn(move || {
        std::thread::sleep(grace);
        if st.rearm.lock().unwrap().generation != generation {
            return;
        }
        st.heal_now();
    });
}

async fn watch_power_sounds() {
    let mut cue = PowerCue::default();
    let mut dc = DeviceCue::default();
    // UPower signal stream (best effort; reconcile timer covers absence).
    let (sig_tx, sig_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
    let bus_events = crate::network::spawn_upower_signal_stream(sig_tx).await;
    // USB uevent netlink thread (best effort).
    let (usb_tx, usb_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let usb_events = spawn_usb_uevent_watcher(usb_tx);

    power_sounds_loop(sig_rx, usb_rx, bus_events, usb_events, |bus, usb| {
        let now = civiltime::now_epoch_secs();
        for c in cue.step(&read_power_state(), now) {
            crate::media::sounds::play_sound(&c);
        }
        let prefs = crate::media::sounds::sound_prefs();
        let device_cues = prefs.events.device_added.enabled || prefs.events.device_removed.enabled;
        if device_cues {
            for c in dc.step_with_suspend(
                usb_devices(Path::new(USB_DEVICES_ROOT)),
                system_suspend_offset(),
            ) {
                crate::media::sounds::play_sound(&c);
            }
        } else {
            dc = DeviceCue::default();
        }
        power_cue_wait(&cue, bus, usb, device_cues, now)
    })
    .await;
}

/// The power-sounds wait loop. `step` runs one reconcile (power and
/// device cues) and returns how long to wait before the next one when
/// no event arrives first; the event flags say whether each channel
/// is still a live source.
async fn power_sounds_loop<F>(
    mut sig_rx: tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
    mut usb_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
    mut bus_events: bool,
    mut usb_events: bool,
    mut step: F,
) where
    F: FnMut(bool, bool) -> Duration,
{
    loop {
        let wait = step(bus_events, usb_events);
        // Wait for the earliest of: signal, usb event, timer. The
        // `if` preconditions matter: a closed channel's recv resolves
        // immediately, so an unguarded branch would win every round
        // and starve the timer, spinning the reconcile step.
        tokio::select! {
            sig = sig_rx.recv(), if bus_events => {
                match sig {
                    Some((path, member)) => {
                        if !autoprofile::power_state_signal(Some((&path, &member))) {
                            // unrelated: loop without stepping is wrong; Go
                            // re-waits. Emulate by continuing to a re-step
                            // only for relevant signals.
                            continue;
                        }
                    }
                    None => { bus_events = false; }
                }
            }
            usb = usb_rx.recv(), if usb_events => {
                if usb.is_none() { usb_events = false; }
            }
            _ = tokio::time::sleep(if wait.is_zero() { POWER_RECONCILE } else { wait }) => {}
        }
    }
}

/// Netlink uevent watcher thread -> channel. Returns false when the socket
/// could not be created (Go's watchUSBChanges error path).
pub(crate) fn spawn_usb_uevent_watcher(tx: tokio::sync::mpsc::UnboundedSender<()>) -> bool {
    #[repr(C)]
    struct SockaddrNl {
        nl_family: u16,
        nl_pad: u16,
        nl_pid: u32,
        nl_groups: u32,
    }
    extern "C" {
        fn socket(domain: i32, ty: i32, protocol: i32) -> i32;
        fn bind(fd: i32, addr: *const SockaddrNl, len: u32) -> i32;
        fn close(fd: i32) -> i32;
        fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    }
    const AF_NETLINK: i32 = 16;
    const SOCK_DGRAM: i32 = 2;
    const SOCK_CLOEXEC: i32 = 0o2000000;
    const NETLINK_KOBJECT_UEVENT: i32 = 15;
    let fd = unsafe {
        socket(
            AF_NETLINK,
            SOCK_DGRAM | SOCK_CLOEXEC,
            NETLINK_KOBJECT_UEVENT,
        )
    };
    if fd < 0 {
        return false;
    }
    let addr = SockaddrNl {
        nl_family: AF_NETLINK as u16,
        nl_pad: 0,
        nl_pid: 0,
        nl_groups: 1,
    };
    if unsafe { bind(fd, &addr, std::mem::size_of::<SockaddrNl>() as u32) } != 0 {
        unsafe { close(fd) };
        return false;
    }
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = unsafe { recv(fd, buf.as_mut_ptr(), buf.len(), 0) };
            if n <= 0 {
                break;
            }
            if parse_usb_uevent(&buf[..n as usize]).is_none() {
                continue;
            }
            if tx.send(()).is_err() {
                break;
            }
        }
        unsafe { close(fd) };
    });
    true
}

pub(crate) fn parse_usb_uevent(buf: &[u8]) -> Option<(&str, &str)> {
    let mut action = "";
    let mut subsystem = "";
    for field in buf.split(|b| *b == 0) {
        if let Some(v) = field.strip_prefix(b"ACTION=") {
            action = std::str::from_utf8(v).unwrap_or("");
        } else if let Some(v) = field.strip_prefix(b"SUBSYSTEM=") {
            subsystem = std::str::from_utf8(v).unwrap_or("");
        }
    }
    if subsystem == "usb" && (action == "add" || action == "remove") {
        Some((action, subsystem))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::nightlight_schedule::{SCHED_CLOCK, SCHED_OFF, SCHED_SUN};
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    fn tempdir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-nl-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_exe(path: &Path, body: &str) {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn next_wake_is_the_earlier_fallback_deadline() {
        let now = tokio::time::Instant::now();
        let reads = now + Duration::from_secs(5);
        let scan = now + Duration::from_secs(2);
        assert_eq!(next_wake(now, reads, scan), scan);
        assert_eq!(next_wake(now, scan, reads), scan);
        // Unkicked and idle, the wake is the fallback bound itself,
        // never a sub-second fixed tick.
        let bound = next_wake(now, now + NL_READ_FALLBACK, now + NL_PID_SCAN_FALLBACK);
        assert_eq!(bound, now + NL_READ_FALLBACK.min(NL_PID_SCAN_FALLBACK));
        assert!(bound - now >= Duration::from_secs(2));
        // A past deadline means "now", so the caller re-derives
        // fresh deadlines instead of busy-looping.
        assert_eq!(next_wake(now, now, now), now);
    }

    struct NlFake {
        state_dir: PathBuf,
        marker: PathBuf,
        temp: PathBuf,
        backend: String,
        fake: PathBuf,
        shim: PathBuf,
    }

    fn build_fake(tag: &str, backend: &str, caps_fail_first: bool) -> NlFake {
        let state = tempdir(tag);
        let bin = tempdir(&format!("{tag}-bin"));
        let fake = bin.join(backend);
        write_exe(&fake, "#!/bin/sh\nsleep \"${1:-600}\" &\nchild=$!\ntrap 'kill \"$child\" 2>/dev/null; exit 0' TERM INT HUP\nwait \"$child\"\n");
        let pid = state.join("fake.pid");
        let marker = state.join("redku-nightlight-enabled");
        let temp = state.join("redku-nightlight");
        let shim = bin.join("redku-cmd-nightlight");
        let script = format!(
            "#!/usr/bin/env bash\nset -u\npid=\"{}\"; marker=\"{}\"; temp=\"{}\"; fake=\"{}\"; name=\"{}\"\nup() {{ pgrep -x \"$name\" >/dev/null 2>&1; }}\ncase \"${{1:-toggle}}\" in\n  on)\n    printf '%s\\n' \"${{2:-$(cat \"$temp\" 2>/dev/null || echo 4000)}}\" >\"$temp\"\n    : >\"$marker\"\n    if [[ -f $pid ]]; then kill \"$(cat \"$pid\")\" 2>/dev/null; fi\n    sleep 0.3\n    setsid \"$fake\" 600 >/dev/null 2>&1 </dev/null & echo $! >\"$pid\"\n    for _ in $(seq 1 200); do up && break; sleep 0.01; done\n    ;;\n  toggle)\n    if up; then \"$0\" off; else \"$0\" on; fi\n    ;;\n  off)\n    [[ -f $pid ]] && kill \"$(cat \"$pid\")\" 2>/dev/null\n    rm -f \"$pid\" \"$marker\"\n    ;;\nesac\nexit 0\n",
            pid.display(), marker.display(), temp.display(), fake.display(), backend
        );
        write_exe(&shim, &script);
        let _ = caps_fail_first;
        NlFake {
            state_dir: state,
            marker,
            temp,
            backend: backend.to_string(),
            fake,
            shim,
        }
    }

    fn fake_state(
        f: &NlFake,
        topic: Arc<StateTopic>,
        caps_fail_counter: Option<Arc<std::sync::atomic::AtomicU64>>,
    ) -> Arc<NightlightState> {
        let backend = f.backend.clone();
        let caps: Arc<dyn Fn() -> String + Send + Sync> = match caps_fail_counter {
            None => Arc::new(move || backend.clone()),
            Some(counter) => Arc::new(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    String::new()
                } else {
                    backend.clone()
                }
            }),
        };
        Arc::new(NightlightState::with_paths(
            topic,
            f.state_dir.clone(),
            f.temp.clone(),
            caps,
            f.shim.to_string_lossy().to_string(),
        ))
    }

    fn cleanup(f: &NlFake) {
        let _ = std::process::Command::new(&f.shim).arg("off").status();
    }

    #[test]
    fn nightlight_command_scopes_only_with_systemd_run_and_manager() {
        let (program, argv) = nightlight_command_with(true, true, "redku-cmd-nightlight", &["on"]);
        assert_eq!(program, "systemd-run");
        assert_eq!(
            argv,
            [
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--slice=app.slice",
                "--",
                "redku-cmd-nightlight",
                "on"
            ]
        );
        for (has_run, manager_ok) in [(false, true), (true, false), (false, false)] {
            let (program, argv) =
                nightlight_command_with(has_run, manager_ok, "redku-cmd-nightlight", &["off"]);
            assert_eq!(program, "redku-cmd-nightlight", "{has_run} {manager_ok}");
            assert_eq!(argv, ["off"]);
        }
        // Degraded/starting managers answer (and exit nonzero) and count.
        assert!(user_manager_accepts("running\n"));
        assert!(user_manager_accepts("degraded"));
        assert!(user_manager_accepts("starting"));
        assert!(!user_manager_accepts("offline"));
        assert!(!user_manager_accepts(""));
    }

    #[test]
    fn saved_temp_cases() {
        let dir = tempdir("temp");
        let temp_file = dir.join("redku-nightlight");
        assert_eq!(saved_temp_at(&temp_file), NL_DEFAULT_TEMP);
        std::fs::write(&temp_file, "3500\n").unwrap();
        assert_eq!(saved_temp_at(&temp_file), 3500);
        std::fs::write(&temp_file, "not-a-temp").unwrap();
        assert_eq!(saved_temp_at(&temp_file), NL_DEFAULT_TEMP);
        std::fs::write(&temp_file, "0").unwrap();
        assert_eq!(saved_temp_at(&temp_file), NL_DEFAULT_TEMP);
    }

    #[test]
    fn proc_comm_is_self() {
        use std::io::Read as _;
        let pid = std::process::id().to_string();
        assert!(!proc_comm_is(&pid, "wlsunset"));
        let mut comm = String::new();
        std::fs::File::open("/proc/self/comm")
            .unwrap()
            .read_to_string(&mut comm)
            .unwrap();
        assert!(proc_comm_is(&pid, comm.trim()));
        assert!(!proc_comm_is("nope", "x"));
    }

    #[test]
    fn pid_decision_caches_alive_and_scans_only_on_death_or_due() {
        // Live cached pid: never scan, due or not (the old always-scan shape).
        for scan_due in [false, true] {
            assert_eq!(
                pid_decision(Some(42), true, scan_due),
                PidDecision::Running(42)
            );
        }
        // Dead cached pid: scan once for a replacement, due or not.
        for scan_due in [false, true] {
            assert_eq!(pid_decision(Some(42), false, scan_due), PidDecision::Scan);
        }
        // Unknown pid: scan only when the fallback (or a kick) is due.
        assert_eq!(pid_decision(None, false, true), PidDecision::Scan);
        assert_eq!(pid_decision(None, true, true), PidDecision::Scan);
        assert_eq!(pid_decision(None, false, false), PidDecision::Absent);
        assert_eq!(pid_decision(None, true, false), PidDecision::Absent);
    }

    #[test]
    fn pid_decision_agrees_with_cached_proc_comm_check() {
        use std::io::Read as _;
        let pid = std::process::id();
        let mut comm = String::new();
        std::fs::File::open("/proc/self/comm")
            .unwrap()
            .read_to_string(&mut comm)
            .unwrap();
        let alive = proc_comm_is(&pid.to_string(), comm.trim());
        assert!(alive);
        assert_eq!(
            pid_decision(Some(pid as i64), alive, false),
            PidDecision::Running(pid as i64)
        );
        // A pid whose comm does not match is dead for this backend.
        let stale = proc_comm_is(&pid.to_string(), "redku-no-such-backend");
        assert!(!stale);
        assert_eq!(
            pid_decision(Some(pid as i64), stale, false),
            PidDecision::Scan
        );
    }

    #[test]
    fn frame_shape_and_schedule_fields() {
        let dir = tempdir("frame");
        let topic = Arc::new(StateTopic::new());
        let mut n = NightlightState::with_paths(
            topic.clone(),
            dir.clone(),
            dir.join("redku-nightlight"),
            Arc::new(|| "hyprsunset".to_string()),
            "redku-cmd-nightlight".to_string(),
        );
        std::fs::write(dir.join("redku-nightlight"), "4200\n").unwrap();
        let v = n.frame_value(true);
        assert_eq!(v["on"], true);
        assert_eq!(v["temperature"], 4200);
        assert_eq!(v["schedule"], SCHED_OFF);
        n.set_schedule(SCHED_SUN, Some(45), None, None).unwrap();
        let v = n.frame_value(true);
        assert_eq!(v["schedule"], "sun");
        assert_eq!(v["marginMin"], 45);
        let _ = &mut n;
    }

    #[test]
    fn intent_publishes_truth_after_spawn() {
        let f = build_fake("intent", "nlfakeintent", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, None);
        n.intent(&["on", "4200"]).expect("intent on");
        assert!(n.running(), "light must read on right after intent");
        assert_eq!(n.frame_value(n.running())["temperature"], 4200);
        cleanup(&f);
    }

    #[test]
    fn lazy_backend_name() {
        let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let f = build_fake("lazy", "nlfakelazy", true);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, Some(counter));
        let err = n.intent(&["on"]).unwrap_err();
        assert_eq!(err, ERR_NIGHTLIGHT_UNAVAILABLE);
        assert!(!n.frame_value(n.running())["on"].as_bool().unwrap());
        n.intent(&["on", "4000"])
            .expect("second intent after caps answers");
        assert!(n.running());
        cleanup(&f);
    }

    #[test]
    fn hotplug_rearms() {
        let f = build_fake("plug", "nlfakeplug", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, None);
        n.set_rearm_grace(Duration::from_millis(200));
        n.intent(&["on", "4100"]).expect("intent on");
        assert!(n.running());
        let pid_file = f.state_dir.join("fake.pid");
        let first = std::fs::read_to_string(&pid_file).expect("pid file");
        let out = |names: &[&str]| -> Vec<redku_wm_protocol::Output> {
            names
                .iter()
                .map(|name| redku_wm_protocol::Output {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect()
        };
        n.rearm_on_outputs(&out(&["eDP-1"]));
        n.rearm_on_outputs(&out(&["eDP-1", "DP-1"]));
        n.rearm_on_outputs(&out(&["eDP-1", "DP-1"]));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let cur = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if cur != first && !cur.is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "hotplug did not re-claim the gamma"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(n.running());
        assert_eq!(n.saved_temp(), 4100);
        cleanup(&f);
    }

    #[test]
    fn hotplug_ignored_when_off() {
        let f = build_fake("plugoff", "nlfakeplugoff", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, None);
        n.set_rearm_grace(Duration::from_millis(200));
        let out = |names: &[&str]| -> Vec<redku_wm_protocol::Output> {
            names
                .iter()
                .map(|name| redku_wm_protocol::Output {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect()
        };
        n.rearm_on_outputs(&out(&["eDP-1"]));
        n.rearm_on_outputs(&out(&["eDP-1", "DP-1"]));
        std::thread::sleep(Duration::from_millis(900));
        assert!(!n.running());
        assert!(!f.marker.exists());
        cleanup(&f);
    }

    #[test]
    fn hotplug_after_off_does_not_revive() {
        let f = build_fake("plugstop", "nlfakeplugstop", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, None);
        n.set_rearm_grace(Duration::from_millis(800));
        n.intent(&["on"]).expect("intent on");
        assert!(n.running());
        let out = |names: &[&str]| -> Vec<redku_wm_protocol::Output> {
            names
                .iter()
                .map(|name| redku_wm_protocol::Output {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect()
        };
        n.rearm_on_outputs(&out(&["eDP-1"]));
        n.intent(&["off"]).expect("intent off");
        n.rearm_on_outputs(&out(&["eDP-1", "DP-1"]));
        std::thread::sleep(Duration::from_millis(1600));
        assert!(!n.running());
        cleanup(&f);
    }

    #[test]
    fn clock_tick_edges() {
        let f = build_fake("clocktick", "nlfakeclock", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic, None);
        let now = civiltime::now_local();
        let cur = now.minute_of_day();
        n.set_schedule(SCHED_CLOCK, None, Some(cur), Some(cur))
            .unwrap();
        nightlight_schedule::tick_schedule_at(&n, now);
        assert!(n.running(), "all-day window must turn the light on");
        let out_start = (cur + 1) % (24 * 60);
        let out_stop = (cur - 1 + 24 * 60) % (24 * 60);
        n.set_schedule(SCHED_CLOCK, None, Some(out_start), Some(out_stop))
            .unwrap();
        nightlight_schedule::tick_schedule_at(&n, now);
        assert!(!n.running(), "window away from now must turn it off");
        cleanup(&f);
    }

    #[test]
    fn tick_fails_safe_without_sun() {
        if sun::day_sun().window().is_some() {
            return; // package window already observed by another test
        }
        let dir = tempdir("failsafe");
        let recorder = dir.join("recorder.sh");
        let log = dir.join("calls.log");
        write_exe(
            &recorder,
            &format!("#!/bin/sh\necho called >> \"{}\"\n", log.display()),
        );
        let topic = Arc::new(StateTopic::new());
        let n = NightlightState::with_paths(
            topic,
            dir.clone(),
            dir.join("redku-nightlight"),
            Arc::new(|| "hyprsunset".to_string()),
            recorder.to_string_lossy().to_string(),
        );
        n.set_schedule(SCHED_SUN, Some(0), None, None).unwrap();
        n.tick_schedule();
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !log.exists(),
            "tick with no sun data must not run the script"
        );
    }

    #[tokio::test]
    async fn watcher_settles_marker_before_backend() {
        let f = build_fake("watchsettle", "nlfakewatch", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        let watcher = Arc::clone(&n);
        tokio::spawn(async move { watch_nightlight(watcher).await });
        std::fs::write(&f.temp, "4600\n").unwrap();
        let marker_at = Instant::now();
        std::fs::write(&f.marker, "").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut back = std::process::Command::new(&f.fake)
            .arg("600")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start late backend");
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            if n.running() && n.saved_temp() == 4600 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(n.running(), "watcher must settle to on");
        assert_eq!(n.saved_temp(), 4600);
        assert!(
            marker_at.elapsed() <= Duration::from_millis(2500),
            "settle took {:?}",
            marker_at.elapsed()
        );
        let _ = back.kill();
        let _ = back.wait();
        cleanup(&f);
        let _ = topic;
        let _ = std::io::stdout().flush();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn power_sounds_loop_parks_when_event_channels_closed() {
        use std::sync::atomic::AtomicU64;
        // Both senders dropped at once: the no-system-bus rig case.
        // The step count is bounded so a spinning loop fails the
        // assert instead of hanging the test.
        let (sig_tx, sig_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        drop(sig_tx);
        let (usb_tx, usb_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        drop(usb_tx);
        let steps = std::sync::Arc::new(AtomicU64::new(0));
        let counted = std::sync::Arc::clone(&steps);
        let cue = PowerCue::default();
        let handle = tokio::spawn(power_sounds_loop(
            sig_rx,
            usb_rx,
            false,
            false,
            move |bus, usb| {
                let n = counted.fetch_add(1, Ordering::SeqCst) + 1;
                if n > 1000 {
                    panic!("power sounds step spun {n} times with closed channels");
                }
                power_cue_wait(&cue, bus, usb, false, 0)
            },
        ));
        tokio::time::sleep(Duration::from_millis(200)).await;
        handle.abort();
        let n = steps.load(Ordering::SeqCst);
        assert!(
            n <= 2,
            "power sounds loop stepped {n} times in 200 ms with closed channels (reconcile is 300 s)"
        );
    }

    fn frame_on_temp(topic: &StateTopic) -> Option<(bool, i64)> {
        let bytes = topic.last_frame()?;
        let v: Value = serde_json::from_slice(&bytes).ok()?;
        Some((
            v.get("on").and_then(Value::as_bool)?,
            v.get("temperature").and_then(Value::as_i64)?,
        ))
    }

    async fn wait_frame<F: Fn((bool, i64)) -> bool>(
        topic: &StateTopic,
        from: Instant,
        budget: Duration,
        what: &str,
        pred: F,
    ) -> Duration {
        loop {
            if let Some(frame) = frame_on_temp(topic) {
                if pred(frame) {
                    return from.elapsed();
                }
            }
            assert!(
                from.elapsed() <= budget,
                "no frame {what} within {budget:?} (last: {:?})",
                frame_on_temp(topic)
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn spawn_fake_backend(f: &NlFake) -> FakeBackend {
        use std::os::unix::process::CommandExt;
        extern "C" {
            fn setsid() -> i32;
        }
        let mut cmd = std::process::Command::new(&f.fake);
        cmd.arg("600")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        // SAFETY: setsid is async-signal-safe and only affects our child.
        unsafe {
            cmd.pre_exec(|| {
                if setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        FakeBackend(cmd.spawn().expect("spawn fake backend"))
    }

    /// Owns a fake backend child; dropping it kills the whole group so a
    /// failed assertion cannot leak a 600 s sleeper into the sandbox.
    struct FakeBackend(std::process::Child);

    impl FakeBackend {
        fn kill(&mut self) {
            kill_process_group(&mut self.0);
        }
    }

    impl Drop for FakeBackend {
        fn drop(&mut self) {
            self.kill();
        }
    }

    fn kill_process_group(child: &mut std::process::Child) {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: child was setsid'd by spawn_fake_backend, so it leads
        // its own group; negative pid targets exactly that group.
        unsafe {
            kill(-(child.id() as i32), 9);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn counted_opts(counter: Arc<std::sync::atomic::AtomicU64>) -> NightlightWatchOpts {
        NightlightWatchOpts {
            wakeups: Some(counter),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn watcher_idle_zero_wakeups_with_night_light_off() {
        let f = build_fake("watchidle", "nlfakeidle", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let watcher = Arc::clone(&n);
        let counter2 = Arc::clone(&counter);
        let handle =
            tokio::spawn(
                async move { watch_nightlight_inner(watcher, counted_opts(counter2)).await },
            );
        // Let the watcher park, then prove the idle path never wakes:
        // any periodic re-read or /proc scan fails this.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = counter.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(3)).await;
        let after = counter.load(Ordering::SeqCst);
        handle.abort();
        assert_eq!(
            after,
            before,
            "idle watcher woke {} times in 3s with night light off",
            after - before
        );
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_marker_inplace_publishes_within_200ms() {
        let f = build_fake("watchmark", "nlfakemark", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        n.publish(n.running());
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(watch_nightlight(watcher));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut backend = spawn_fake_backend(&f);
        assert!(n.running(), "fake backend must be scannable");
        let from = Instant::now();
        std::fs::write(&f.marker, "").unwrap();
        let elapsed = wait_frame(
            &topic,
            from,
            Duration::from_millis(200),
            "on=true",
            |(on, _)| on,
        )
        .await;
        assert!(
            elapsed <= Duration::from_millis(200),
            "in-place marker publish took {elapsed:?}"
        );
        handle.abort();
        backend.kill();
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_marker_atomic_rename_publishes_within_200ms() {
        let f = build_fake("watchren", "nlfakeren", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        n.publish(n.running());
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(watch_nightlight(watcher));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut backend = spawn_fake_backend(&f);
        assert!(n.running(), "fake backend must be scannable");
        let tmp = f.state_dir.join("redku-nightlight-enabled.tmp");
        std::fs::write(&tmp, "").unwrap();
        let from = Instant::now();
        std::fs::rename(&tmp, &f.marker).unwrap();
        let elapsed = wait_frame(
            &topic,
            from,
            Duration::from_millis(200),
            "on=true",
            |(on, _)| on,
        )
        .await;
        assert!(
            elapsed <= Duration::from_millis(200),
            "atomic-rename marker publish took {elapsed:?}"
        );
        handle.abort();
        backend.kill();
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_temp_change_publishes_within_200ms() {
        let f = build_fake("watchtemp", "nlfaketemp", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        n.publish(n.running());
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(watch_nightlight(watcher));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut backend = spawn_fake_backend(&f);
        std::fs::write(&f.marker, "").unwrap();
        wait_frame(
            &topic,
            Instant::now(),
            Duration::from_secs(5),
            "on=true setup",
            |(on, _)| on,
        )
        .await;
        let from = Instant::now();
        std::fs::write(&f.temp, "4100\n").unwrap();
        let elapsed = wait_frame(
            &topic,
            from,
            Duration::from_millis(200),
            "temperature=4100",
            |(_, temp)| temp == 4100,
        )
        .await;
        assert!(
            elapsed <= Duration::from_millis(200),
            "temp publish took {elapsed:?}"
        );
        handle.abort();
        backend.kill();
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_backend_death_publishes_off_within_200ms() {
        let f = build_fake("watchdie", "nlfakedie", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        let mut backend = spawn_fake_backend(&f);
        assert!(n.running(), "fake backend must be scannable");
        n.publish(true);
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(watch_nightlight(watcher));
        // Park the watcher with the backend known-running, then kill it:
        // death must publish off from the pidfd, not a later deadline.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let from = Instant::now();
        backend.kill();
        let elapsed = wait_frame(
            &topic,
            from,
            Duration::from_millis(200),
            "on=false",
            |(on, _)| !on,
        )
        .await;
        assert!(
            elapsed <= Duration::from_millis(200),
            "death publish took {elapsed:?}"
        );
        handle.abort();
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_no_watch_fallback_still_publishes() {
        let f = build_fake("watchpoll", "nlfakepoll", false);
        let topic = Arc::new(StateTopic::new());
        let n = fake_state(&f, topic.clone(), None);
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(async move {
            watch_nightlight_inner(
                watcher,
                NightlightWatchOpts {
                    force_poll: true,
                    ..Default::default()
                },
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let from = Instant::now();
        std::fs::write(&f.temp, "4300\n").unwrap();
        wait_frame(
            &topic,
            from,
            Duration::from_secs(5),
            "temperature=4300 via fallback cadence",
            |(_, temp)| temp == 4300,
        )
        .await;
        handle.abort();
        cleanup(&f);
    }

    #[tokio::test]
    async fn watcher_missing_dir_ancestor_watch_publishes() {
        let root = tempdir("watchmiss");
        let state_dir = root.join("state-sub");
        let topic = Arc::new(StateTopic::new());
        let n = Arc::new(NightlightState::with_paths(
            topic.clone(),
            state_dir.clone(),
            state_dir.join("redku-nightlight"),
            Arc::new(|| "nlfakemiss".to_string()),
            "redku-cmd-nightlight".to_string(),
        ));
        n.publish(n.running());
        let watcher = Arc::clone(&n);
        let handle = tokio::spawn(watch_nightlight(watcher));
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::create_dir_all(&state_dir).unwrap();
        let from = Instant::now();
        std::fs::write(state_dir.join("redku-nightlight"), "4400\n").unwrap();
        wait_frame(
            &topic,
            from,
            Duration::from_millis(500),
            "temperature=4400 after dir appears",
            |(_, temp)| temp == 4400,
        )
        .await;
        handle.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn qs_argv_shape() {
        let argv = qs_argv(
            &["-c".into(), "shell".into()],
            "battery-alerts-native",
            "test",
            &[],
        );
        assert_eq!(
            argv,
            vec![
                "-c",
                "shell",
                "ipc",
                "call",
                "battery-alerts-native",
                "test"
            ]
        );
    }
}
