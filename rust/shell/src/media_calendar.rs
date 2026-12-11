//! Holiday calendar (calendar.go): region resolution from env/override,
//! Nager Holidays fetch with a 24h file cache and stale fallback.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::topics::StateTopic;

pub const CALENDAR_API: &str = "https://nagerholidays.com/api/v4/Holidays";

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct NagerHoliday {
    #[serde(rename = "date", default)]
    pub date: String,
    #[serde(rename = "name", default)]
    pub name: String,
    #[serde(rename = "countryCode", default)]
    pub country_code: String,
    #[serde(rename = "subdivisionCodes", default)]
    pub subdivision_codes: Vec<String>,
    #[serde(rename = "nationalHoliday", default)]
    pub national_holiday: bool,
    #[serde(rename = "holidayTypes", default)]
    pub holiday_types: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct CalendarHoliday {
    #[serde(rename = "date")]
    pub date: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "types")]
    pub types: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct CalendarFrame {
    pub status: String,
    pub region: String,
    pub source: String,
    pub error: String,
    pub days: Vec<CalendarHoliday>,
}

impl CalendarFrame {
    pub fn to_value(&self) -> Value {
        let mut m = serde_json::Map::new();
        m.insert("status".into(), json!(self.status));
        m.insert("region".into(), json!(self.region));
        m.insert("source".into(), json!(self.source));
        if !self.error.is_empty() {
            m.insert("error".into(), json!(self.error));
        }
        m.insert("days".into(), json!(self.days));
        Value::Object(m)
    }
}

fn region_pattern_ok(s: &str) -> bool {
    // ^[A-Za-z]{2}(?:-[A-Za-z0-9]{1,8})?$
    let b = s.as_bytes();
    let alpha = |c: u8| c.is_ascii_alphabetic();
    let alnum = |c: u8| c.is_ascii_alphanumeric();
    if b.len() < 2 || !alpha(b[0]) || !alpha(b[1]) {
        return false;
    }
    if b.len() == 2 {
        return true;
    }
    b[2] == b'-' && (3..=10).contains(&b.len()) && b[3..].iter().all(|c| alnum(*c))
}

pub fn resolve_calendar_region_from(
    override_region: &str,
    env: &dyn Fn(&str) -> String,
) -> (String, String, bool) {
    let value = override_region.trim();
    if !value.is_empty() {
        if !region_pattern_ok(value) {
            return (String::new(), String::new(), false);
        }
        let upper = value.to_uppercase();
        if let Some((country, sub)) = upper.split_once('-') {
            return (country.to_string(), format!("{country}-{sub}"), true);
        }
        return (upper, String::new(), true);
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let raw = env(key);
        let locale = raw.split(['.', '@']).next().unwrap_or("");
        if let Some(cut) = locale.find(['_', '-']) {
            let region = &locale[cut + 1..];
            if region.len() == 2 && region_pattern_ok(region) {
                return (region.to_uppercase(), String::new(), true);
            }
        }
    }
    (String::new(), String::new(), false)
}

pub fn resolve_calendar_region(override_region: &str) -> (String, String, bool) {
    resolve_calendar_region_from(override_region, &|k| std::env::var(k).unwrap_or_default())
}

pub fn filter_calendar_holidays(raw: &[NagerHoliday], subdivision: &str) -> Vec<CalendarHoliday> {
    let mut out = Vec::new();
    for h in raw {
        let mut include = h.national_holiday || h.subdivision_codes.is_empty();
        if !include && !subdivision.is_empty() {
            include = h
                .subdivision_codes
                .iter()
                .any(|c| c.eq_ignore_ascii_case(subdivision));
        }
        if include && !h.date.is_empty() && !h.name.is_empty() {
            out.push(CalendarHoliday {
                date: h.date.clone(),
                name: h.name.clone(),
                types: h.holiday_types.clone(),
            });
        }
    }
    out.sort_by(|a, b| a.date.cmp(&b.date).then(a.name.cmp(&b.name)));
    out
}

pub fn calendar_cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::nightlight::home_dir().join(".cache"));
    base.join("redku").join("holidays")
}

pub struct CalendarState {
    topic: Arc<StateTopic>,
    client: reqwest::Client,
    base_url: String,
    cache_dir: PathBuf,
    handle: Option<tokio::runtime::Handle>,
    generation: Mutex<u64>,
}

impl CalendarState {
    pub fn new(topic: Arc<StateTopic>) -> CalendarState {
        CalendarState::with(topic, CALENDAR_API.to_string(), calendar_cache_dir())
    }

    pub fn with(topic: Arc<StateTopic>, base_url: String, cache_dir: PathBuf) -> CalendarState {
        CalendarState {
            topic,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            base_url,
            cache_dir,
            handle: tokio::runtime::Handle::try_current().ok(),
            generation: Mutex::new(0),
        }
    }

    fn cache_path(&self, country: &str, year: i64) -> PathBuf {
        self.cache_dir.join(country).join(format!("{year}.json"))
    }

    pub fn publish(&self, frame: &CalendarFrame) {
        self.topic.publish_json(&frame.to_value());
    }

    pub async fn load_year(
        &self,
        country: &str,
        subdivision: &str,
        year: i64,
    ) -> (Vec<CalendarHoliday>, String, Option<String>) {
        let path = self.cache_path(country, year);
        let cached_body = std::fs::read(&path).ok();
        let cached: Option<Vec<NagerHoliday>> = cached_body
            .as_ref()
            .and_then(|b| serde_json::from_slice(b).ok());
        if let (Some(c), Some(_)) = (&cached, &cached_body) {
            if let Ok(meta) = std::fs::metadata(&path) {
                if let Ok(modified) = meta.modified() {
                    let age = std::time::SystemTime::now()
                        .duration_since(modified)
                        .unwrap_or_default();
                    if age < Duration::from_secs(24 * 3600) {
                        return (
                            filter_calendar_holidays(c, subdivision),
                            "cache".to_string(),
                            None,
                        );
                    }
                }
            }
        }

        let request_url = format!("{}/{country}/{year}", self.base_url.trim_end_matches('/'));
        let err: Option<String>;
        match self.client.get(&request_url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(body) => match serde_json::from_slice::<Vec<NagerHoliday>>(&body) {
                    Ok(parsed) => {
                        if let Some(dir) = path.parent() {
                            let _ = std::fs::create_dir_all(dir);
                            let tmp = crate::nightlight::tmp_path(&path);
                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                if std::fs::write(&tmp, &body).is_ok() {
                                    let _ = std::fs::set_permissions(
                                        &tmp,
                                        std::fs::Permissions::from_mode(0o600),
                                    );
                                    let _ = std::fs::rename(&tmp, &path);
                                }
                            }
                            #[cfg(not(unix))]
                            {
                                if std::fs::write(&tmp, &body).is_ok() {
                                    let _ = std::fs::rename(&tmp, &path);
                                }
                            }
                        }
                        return (
                            filter_calendar_holidays(&parsed, subdivision),
                            "network".to_string(),
                            None,
                        );
                    }
                    Err(e) => err = Some(e.to_string()),
                },
                Err(e) => err = Some(e.to_string()),
            },
            Ok(resp) => {
                err = Some(format!("holiday service returned {}", resp.status()));
            }
            Err(e) => err = Some(e.to_string()),
        }
        if let Some(c) = &cached {
            return (
                filter_calendar_holidays(c, subdivision),
                "stale-cache".to_string(),
                err,
            );
        }
        (Vec::new(), "unavailable".to_string(), err)
    }

    pub fn configure(self: &Arc<Self>, region: &str, years: &[i64]) {
        let (mut country, mut subdivision, mut valid) = resolve_calendar_region(region);
        let mut validation_error = String::new();
        if !valid && !region.trim().is_empty() {
            validation_error = "Invalid holiday region; using system locale".to_string();
            (country, subdivision, valid) = resolve_calendar_region("");
        }
        if !valid {
            self.publish(&CalendarFrame {
                status: "unavailable".into(),
                region: String::new(),
                source: String::new(),
                error: "No supported system locale".into(),
                days: Vec::new(),
            });
            return;
        }
        let mut unique: Vec<i64> = years
            .iter()
            .copied()
            .filter(|y| (1970..=2200).contains(y))
            .collect();
        unique.sort_unstable();
        unique.dedup();
        let generation = {
            let mut g = self.generation.lock().unwrap();
            *g += 1;
            *g
        };
        let Some(handle) = &self.handle else { return };
        let this = Arc::clone(self);
        handle.spawn(async move {
            let mut days: Vec<CalendarHoliday> = Vec::new();
            let mut source = "cache".to_string();
            let mut last_error = validation_error;
            for year in &unique {
                let (loaded, loaded_source, err) =
                    this.load_year(&country, &subdivision, *year).await;
                days.extend(loaded);
                if loaded_source == "network" || source == "cache" {
                    source = loaded_source;
                }
                if let Some(e) = err {
                    last_error = e;
                }
            }
            if *this.generation.lock().unwrap() != generation {
                return;
            }
            let mut status = "loaded".to_string();
            if days.is_empty() && !last_error.is_empty() {
                status = "unavailable".to_string();
            }
            let resolved = if subdivision.is_empty() {
                country
            } else {
                subdivision
            };
            this.publish(&CalendarFrame {
                status,
                region: resolved,
                source,
                error: last_error,
                days,
            });
        });
    }
}

pub fn register_calendar(daemon: &Daemon) {
    let topic = daemon.register_topic("calendar");
    let state = Arc::new(CalendarState::new(topic));
    state.publish(&CalendarFrame {
        status: "loading".into(),
        region: String::new(),
        source: String::new(),
        error: String::new(),
        days: Vec::new(),
    });
    let s = Arc::clone(&state);
    daemon.register_call("calendar.configure", move |args: Value| {
        let region = args
            .get("region")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let years: Vec<i64> = args
            .get("years")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        s.configure(&region, &years);
        Ok(json!({"ok": true}))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> String {
        let m: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| m.get(k).cloned().unwrap_or_default()
    }

    #[test]
    fn region_locale_and_override() {
        let env = env_of(&[("LC_ALL", ""), ("LC_MESSAGES", ""), ("LANG", "en_US.UTF-8")]);
        let (country, sub, valid) = resolve_calendar_region_from("", &env);
        assert!(valid && country == "US" && sub.is_empty());
        let (country, sub, valid) = resolve_calendar_region_from("us-ca", &env);
        assert!(valid && country == "US" && sub == "US-CA");
        let (_, _, valid) = resolve_calendar_region_from("california", &env);
        assert!(!valid);
    }

    fn tempdir(tag: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-cal-test-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn holiday_filtering() {
        let raw = vec![
            NagerHoliday {
                date: "2026-01-01".into(),
                name: "National".into(),
                national_holiday: true,
                holiday_types: vec!["Public".into()],
                ..Default::default()
            },
            NagerHoliday {
                date: "2026-03-31".into(),
                name: "California".into(),
                subdivision_codes: vec!["US-CA".into()],
                ..Default::default()
            },
            NagerHoliday {
                date: "2026-03-31".into(),
                name: "Nevada".into(),
                subdivision_codes: vec!["US-NV".into()],
                ..Default::default()
            },
        ];
        let got = filter_calendar_holidays(&raw, "US-CA");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, "National");
        assert_eq!(got[1].name, "California");
    }

    fn start_server<F>(f: F) -> (String, Arc<std::sync::atomic::AtomicU64>)
    where
        F: Fn(&str) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hits2 = Arc::clone(&hits);
        let f = Arc::new(f);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                hits2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let handler = Arc::clone(&f);
                std::thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, body) = handler(&path);
                    let reason = if status == 200 { "OK" } else { "Error" };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    fn backdate(path: &Path, age_secs: i64) {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        extern "C" {
            fn utimensat(dirfd: i32, path: *const u8, times: *const Timespec, flags: i32) -> i32;
        }
        let target = crate::nightlight::civiltime::now_epoch_secs() - age_secs;
        let times = [
            Timespec {
                tv_sec: target,
                tv_nsec: 0,
            },
            Timespec {
                tv_sec: target,
                tv_nsec: 0,
            },
        ];
        let cpath = std::ffi::CString::new(path.to_string_lossy().to_string()).unwrap();
        let at_fdcwd = -100;
        let r = unsafe { utimensat(at_fdcwd, cpath.as_ptr() as *const u8, times.as_ptr(), 0) };
        assert_eq!(r, 0, "utimensat failed");
    }

    #[tokio::test]
    async fn year_fetch_caches_and_reuses() {
        let (base, hits) = start_server(|_path: &str| {
            (
                200,
                br#"[{"date":"2026-01-01","name":"New Year","countryCode":"US","nationalHoliday":true,"holidayTypes":["Public"]}]"#
                    .to_vec(),
            )
        });
        let s = CalendarState::with(Arc::new(StateTopic::new()), base, tempdir("fetch"));
        let (first, source, err) = s.load_year("US", "", 2026).await;
        assert!(
            err.is_none() && source == "network" && first.len() == 1,
            "{first:?} {source}"
        );
        let (second, source, err) = s.load_year("US", "", 2026).await;
        assert!(
            err.is_none() && source == "cache" && second.len() == 1,
            "{second:?} {source}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_refresh_keeps_stale_cache() {
        let (base, _hits) = start_server(|_path: &str| (503, b"down".to_vec()));
        let dir = tempdir("stale");
        let path = dir.join("US").join("2026.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"[{"date":"2026-01-01","name":"Cached","countryCode":"US","nationalHoliday":true,"holidayTypes":["Public"]}]"#).unwrap();
        backdate(&path, 48 * 3600);
        let s = CalendarState::with(Arc::new(StateTopic::new()), base, dir);
        let (got, source, err) = s.load_year("US", "", 2026).await;
        assert!(err.is_some(), "failed refresh must report the error");
        assert_eq!(source, "stale-cache");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].name, "Cached");
    }

    #[test]
    fn frame_omits_empty_error() {
        let f = CalendarFrame {
            status: "loaded".into(),
            region: "US".into(),
            source: "cache".into(),
            error: String::new(),
            days: vec![],
        };
        let v = f.to_value();
        assert!(v.get("error").is_none());
        assert_eq!(v["days"], json!([]));
    }
}
