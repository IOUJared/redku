//! Weather (weather.go): Open-Meteo forecast + geocoding + IP fallback +
//! air quality, 15-minute poll with recovery ticker, retry ladder, WMO
//! condition/icon tables, frames field-for-field as Go's wxFrame.
//!
//! Deviations: wall-clock handling uses the civil-time module (local
//! time via libc localtime_r); the sun-change kick to the theming chunk
//! is replaced by observing into the shared sun state.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};

use crate::daemon::Daemon;
use crate::nightlight::civiltime::{
    now_epoch_f64, now_local, parse_iso_time, CivilTime, WEEKDAY_ABBR,
};
use crate::nightlight::sun;
use crate::topics::StateTopic;

pub const WX_FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
pub const WX_GEOCODING_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
pub const WX_IP_URL: &str = "https://ipwho.is/";
pub const WX_AIR_URL: &str = "https://air-quality-api.open-meteo.com/v1/air-quality";

pub const WX_HOURLY_PARAMS: &str = "temperature_2m,relative_humidity_2m,apparent_temperature,precipitation_probability,precipitation,weather_code,cloud_cover,pressure_msl,visibility,wind_speed_10m,wind_direction_10m,wind_gusts_10m,dew_point_2m,uv_index,is_day";
pub const WX_DAILY_PARAMS: &str = "weather_code,temperature_2m_max,temperature_2m_min,relative_humidity_2m_mean,sunrise,sunset,uv_index_max,precipitation_sum,precipitation_probability_max,wind_speed_10m_max";
pub const WX_AIR_PARAMS: &str = "pm10,pm2_5,ozone,european_aqi";

pub const WX_POLL_INTERVAL: Duration = Duration::from_secs(15 * 60);
pub const WX_RECOVER_INTERVAL: Duration = Duration::from_secs(30);
pub const WX_MAX_RETRIES: u32 = 3;
pub const WX_RETRY_BASE: Duration = Duration::from_secs(5);
pub const WX_RATE_WAIT: Duration = Duration::from_secs(60);
pub const WX_DAILY_ROWS: usize = 3;

pub const ERR_NETWORK: &str = "network";
pub const ERR_API_KEY_MISSING: &str = "apiKeyMissing";
pub const ERR_LOCATION_NOT_FOUND: &str = "locationNotFound";
pub const ERR_RATE_LIMITED: &str = "rateLimited";
pub const ERR_OTHER: &str = "other";

pub fn weather_error_message(kind: &str) -> &'static str {
    match kind {
        ERR_NETWORK => "Error loading weather. Check network.",
        ERR_API_KEY_MISSING => "Error loading weather. Api key missing.",
        ERR_LOCATION_NOT_FOUND => "Error loading weather. Location not found.",
        ERR_RATE_LIMITED => "Error loading weather. Too many requests.",
        _ => "Error loading weather.",
    }
}

pub fn wx_retryable(kind: &str) -> bool {
    kind == ERR_NETWORK || kind == ERR_RATE_LIMITED
}

pub fn wmo_condition(code: i64) -> &'static str {
    match code {
        0 => "Clear",
        1 | 2 => "PartlyCloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Sleet",
        61 => "LightRain",
        63 => "Rain",
        65 => "HeavyRain",
        66 | 67 => "Sleet",
        71 => "LightSnow",
        73 => "Snow",
        75 => "HeavySnow",
        77 => "Snow",
        80..=82 => "Rain",
        85 | 86 => "Snow",
        95 | 96 | 99 => "Thunderstorm",
        _ => "Unknown",
    }
}

pub fn condition_label(code: i64) -> &'static str {
    if code == 0 {
        return "Clear";
    }
    if code <= 3 {
        return "Cloudy";
    }
    if code == 45 || code == 48 {
        return "Fog";
    }
    if code >= 95 {
        return "Thunder";
    }
    if (71..=77).contains(&code) || code == 85 || code == 86 {
        return "Snow";
    }
    if (51..=67).contains(&code) || (80..=82).contains(&code) {
        return "Rain";
    }
    "Cloudy"
}

pub fn weather_icon(condition: &str, is_day: bool) -> &'static str {
    match condition {
        "Clear" => {
            if is_day {
                "wx-clear-day"
            } else {
                "wx-clear-night"
            }
        }
        "PartlyCloudy" => {
            if is_day {
                "wx-partly-cloudy-day"
            } else {
                "wx-partly-cloudy-night"
            }
        }
        "Cloudy" => "wx-cloudy",
        "Overcast" => "wx-overcast",
        "Mist" => "wx-mist",
        "Fog" => "wx-fog",
        "LightRain" => "wx-rain-light",
        "Rain" => "wx-rain",
        "HeavyRain" => "wx-rain-heavy",
        "Drizzle" => "wx-drizzle",
        "LightSnow" => "wx-snow-light",
        "Snow" => "wx-snow",
        "HeavySnow" => "wx-snow-heavy",
        "Sleet" => "wx-sleet",
        "Thunderstorm" => "wx-thunderstorm",
        "Windy" => "wx-windy",
        "Hail" => "wx-hail",
        _ => "wx-unknown",
    }
}

fn imperial_locale_match(env: &str) -> bool {
    // (^|[_.@-])(US|LR|MM)([_.@-]|$)
    let b = env.as_bytes();
    let seps = |c: u8| matches!(c, b'_' | b'.' | b'@' | b'-');
    let mut i = 0;
    while i + 1 < b.len() {
        let start_ok = i == 0 || seps(b[i - 1]);
        let code = &env[i..i + 2];
        if start_ok && ["US", "LR", "MM"].contains(&code) {
            let after = i + 2;
            if after >= b.len() || seps(b[after]) {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub fn resolve_unit_from(unit: &str, env: &dyn Fn(&str) -> String) -> String {
    match unit {
        "celsius" | "fahrenheit" => unit.to_string(),
        _ => {
            let mut e = env("LC_MEASUREMENT");
            if e.is_empty() {
                e = env("LANG");
            }
            if imperial_locale_match(&e) {
                "fahrenheit".to_string()
            } else {
                "celsius".to_string()
            }
        }
    }
}

pub fn resolve_unit(unit: &str) -> String {
    resolve_unit_from(unit, &|k| std::env::var(k).unwrap_or_default())
}

fn wx_short(v: f64) -> String {
    format!("{}", v.round() as i64)
}

pub fn fmt_temp(celsius: f64, unit: &str) -> String {
    if unit == "fahrenheit" {
        format!("{}°F", wx_short(celsius * 9.0 / 5.0 + 32.0))
    } else {
        format!("{}°C", wx_short(celsius))
    }
}

pub fn wind_value(kmh: f64, unit: &str) -> String {
    if unit == "fahrenheit" {
        wx_short(kmh * 0.621371)
    } else {
        wx_short(kmh)
    }
}

pub fn wind_units(unit: &str) -> &'static str {
    if unit == "fahrenheit" {
        " mph winds"
    } else {
        " kmh winds"
    }
}

pub fn wind_cardinal(deg: f64) -> &'static str {
    const DIRS: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    let mut i = (deg / 22.5).round() as i64 % 16;
    if i < 0 {
        i += 16;
    }
    DIRS[i as usize]
}

pub fn fmt_visibility(meters: f64, unit: &str) -> String {
    if unit == "fahrenheit" {
        format!("{} mi", (meters / 1609.344).round() as i64)
    } else {
        format!("{} km", (meters / 1000.0).round() as i64)
    }
}

pub fn fmt_pressure(hpa: f64) -> String {
    format!("{} hPa", hpa.round() as i64)
}

fn fmt_f64_trim(v: f64) -> String {
    // Go strconv.FormatFloat(v,'f',-1,64)
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v}");
        s
    }
}

pub fn fmt_precip(mm: f64, unit: &str) -> String {
    if unit == "fahrenheit" {
        format!("{} in", fmt_f64_trim((mm / 25.4 * 100.0).round() / 100.0))
    } else {
        format!("{} mm", fmt_f64_trim((mm * 10.0).round() / 10.0))
    }
}

pub fn temp_int(celsius: f64, unit: &str) -> i64 {
    if unit == "fahrenheit" {
        (celsius * 9.0 / 5.0 + 32.0).round() as i64
    } else {
        celsius.round() as i64
    }
}

pub fn fmt_clock(iso: &str, clock24: bool) -> String {
    match parse_iso_time(iso) {
        Some(t) => t.format_clock(clock24),
        None => String::new(),
    }
}

pub fn fmt_hour(iso: &str, clock24: bool) -> String {
    match parse_iso_time(iso) {
        Some(t) => {
            if clock24 {
                format!("{:02}", t.hour)
            } else {
                let (h12, suffix) = match t.hour {
                    0 => (12, "AM"),
                    1..=11 => (t.hour, "AM"),
                    12 => (12, "PM"),
                    h => (h - 12, "PM"),
                };
                format!("{h12:02} {suffix}")
            }
        }
        None => String::new(),
    }
}

pub fn fmt_weekday(iso: &str) -> String {
    match crate::nightlight::civiltime::parse_date(iso) {
        Some(t) => WEEKDAY_ABBR[t.weekday_sun0() as usize].to_string(),
        None => String::new(),
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WxHourlyData {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, rename = "temperature_2m")]
    pub temperature_2m: Vec<f64>,
    #[serde(default, rename = "relative_humidity_2m")]
    pub relative_humidity_2m: Vec<f64>,
    #[serde(default, rename = "apparent_temperature")]
    pub apparent_temperature: Vec<f64>,
    #[serde(default, rename = "precipitation_probability")]
    pub precipitation_probability: Vec<f64>,
    #[serde(default, rename = "weather_code")]
    pub weather_code: Vec<f64>,
    #[serde(default, rename = "wind_speed_10m")]
    pub wind_speed_10m: Vec<f64>,
    #[serde(default, rename = "uv_index")]
    pub uv_index: Vec<f64>,
    #[serde(default, rename = "wind_direction_10m")]
    pub wind_direction_10m: Vec<f64>,
    #[serde(default, rename = "precipitation")]
    pub precipitation: Vec<f64>,
    #[serde(default, rename = "pressure_msl")]
    pub pressure_msl: Vec<f64>,
    #[serde(default, rename = "visibility")]
    pub visibility: Vec<f64>,
    #[serde(default, rename = "is_day")]
    pub is_day: Vec<f64>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Default, Deserialize)]
pub struct WxDailyData {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, rename = "weather_code")]
    pub weather_code: Vec<f64>,
    #[serde(default, rename = "temperature_2m_max")]
    pub temperature_2m_max: Vec<f64>,
    #[serde(default, rename = "temperature_2m_min")]
    pub temperature_2m_min: Vec<f64>,
    #[serde(default)]
    pub sunrise: Vec<String>,
    #[serde(default)]
    pub sunset: Vec<String>,
    #[serde(default, rename = "uv_index_max")]
    pub uv_index_max: Vec<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WxForecastResponse {
    #[serde(default)]
    pub hourly: WxHourlyData,
    #[serde(default)]
    pub daily: WxDailyData,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WxAirData {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, rename = "pm10")]
    pub pm10: Vec<f64>,
    #[serde(default, rename = "pm2_5")]
    pub pm25: Vec<f64>,
    #[serde(default)]
    pub ozone: Vec<f64>,
    #[serde(default, rename = "european_aqi")]
    pub european_aqi: Vec<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct WxAirResponse {
    #[serde(default)]
    pub hourly: WxAirData,
}

#[derive(Clone, Debug, Default)]
pub struct WxLocation {
    pub city: String,
    pub region: String,
    pub country: String,
    pub lat: f64,
    pub lon: f64,
}

impl WxLocation {
    pub fn location_line(&self) -> String {
        if self.city.is_empty() {
            return format!("{}, {}", fmt_f64_trim(self.lat), fmt_f64_trim(self.lon));
        }
        let tail = if !self.region.is_empty() {
            &self.region
        } else {
            &self.country
        };
        if tail.is_empty() {
            self.city.clone()
        } else {
            format!("{}, {tail}", self.city)
        }
    }
}

pub fn current_hour_index_at(times: &[String], now: CivilTime) -> usize {
    let now_s = now.epoch_secs();
    for (i, t) in times.iter().enumerate() {
        if let Some(parsed) = parse_iso_time(t) {
            if parsed.epoch_secs() > now_s {
                return if i == 0 { 0 } else { i - 1 };
            }
        }
    }
    0
}

fn at(arr: &[f64], i: usize) -> f64 {
    arr.get(i).copied().unwrap_or(0.0)
}

fn clamp_int(v: f64, lo: i64, hi: i64) -> i64 {
    (v.round() as i64).clamp(lo, hi)
}

pub fn clamp_frac(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

const MOON_NAMES: [&str; 8] = [
    "New Moon",
    "Waxing Crescent",
    "First Quarter",
    "Waxing Gibbous",
    "Full Moon",
    "Waning Gibbous",
    "Last Quarter",
    "Waning Crescent",
];

/// (index, phase fraction, illumination) from a UTC epoch640.
pub fn moon_phase(epoch_secs: f64) -> (usize, f64, f64) {
    const SYNODIC: f64 = 29.53058867;
    // 2000-01-06 18:14 UTC
    let ref_epoch = 947182440.0f64;
    let days = (epoch_secs - ref_epoch) / 86400.0;
    let mut phase = (days % SYNODIC) / SYNODIC;
    if phase < 0.0 {
        phase += 1.0;
    }
    let illum = (1.0 - (2.0 * std::f64::consts::PI * phase).cos()) / 2.0;
    let idx = ((phase * 8.0).round() as i64).rem_euclid(8) as usize;
    (idx, phase, illum)
}

pub fn build_moon_value(epoch_secs: f64) -> Value {
    let (idx, phase, illum) = moon_phase(epoch_secs);
    json!({
        "phase": idx,
        "name": MOON_NAMES[idx],
        "illumination": illum.round() as i64,
        "fraction": illum,
        "waxing": phase < 0.5,
    })
}

pub fn aqi_verdict(eaqi: f64) -> (&'static str, f64) {
    let frac = clamp_frac(eaqi / 100.0);
    let verdict = if eaqi < 20.0 {
        "Good"
    } else if eaqi < 40.0 {
        "Fair"
    } else if eaqi < 60.0 {
        "Moderate"
    } else if eaqi < 80.0 {
        "Poor"
    } else if eaqi < 100.0 {
        "Very Poor"
    } else {
        "Extremely Poor"
    };
    (verdict, frac)
}

pub fn daily_range(d: &WxDailyData, n: usize, unit: &str) -> Option<(i64, i64)> {
    let rows = WX_DAILY_ROWS.min(n);
    if rows == 0 {
        return None;
    }
    let mut lo = temp_int(at(&d.temperature_2m_min, 0), unit);
    let mut hi = temp_int(at(&d.temperature_2m_max, 0), unit);
    for i in 1..rows {
        lo = lo.min(temp_int(at(&d.temperature_2m_min, i), unit));
        hi = hi.max(temp_int(at(&d.temperature_2m_max, i), unit));
    }
    Some((lo, hi))
}

fn wind_kmh_in_unit(kmh: f64, unit: &str) -> f64 {
    if unit == "fahrenheit" {
        kmh * 0.621371
    } else {
        kmh
    }
}

fn hour_field(iso: &str) -> String {
    if iso.len() >= 13 {
        iso[11..13].to_string()
    } else {
        String::new()
    }
}

fn build_air_value(air: Option<&WxAirResponse>, now: CivilTime) -> Value {
    let Some(air) = air.filter(|a| !a.hourly.time.is_empty()) else {
        return json!({
            "available": false, "eaqi": 0, "verdict": "", "frac": 0.0,
            "pm25": "", "pm10": "", "ozone": "",
        });
    };
    let idx = current_hour_index_at(&air.hourly.time, now);
    let eaqi = at(&air.hourly.european_aqi, idx);
    let (verdict, frac) = aqi_verdict(eaqi);
    json!({
        "available": true,
        "eaqi": eaqi.round() as i64,
        "verdict": verdict,
        "frac": frac,
        "pm25": format!("{}", at(&air.hourly.pm25, idx).round() as i64),
        "pm10": format!("{}", at(&air.hourly.pm10, idx).round() as i64),
        "ozone": format!("{}", at(&air.hourly.ozone, idx).round() as i64),
    })
}

pub fn build_frame_value(
    data: &WxForecastResponse,
    air: Option<&WxAirResponse>,
    loc: &WxLocation,
    unit: &str,
    clock24: bool,
    now: CivilTime,
    now_epoch: f64,
) -> Value {
    let h = &data.hourly;
    let idx = current_hour_index_at(&h.time, now);
    let sunrise = data
        .daily
        .sunrise
        .first()
        .map(|s| fmt_clock(s, clock24))
        .unwrap_or_default();
    let sunset = data
        .daily
        .sunset
        .first()
        .map(|s| fmt_clock(s, clock24))
        .unwrap_or_default();
    let (today_hi, today_high) = if !data.daily.temperature_2m_max.is_empty() {
        (
            temp_int(data.daily.temperature_2m_max[0], unit),
            fmt_temp(data.daily.temperature_2m_max[0], unit),
        )
    } else {
        (0, String::new())
    };
    let (today_lo, today_low) = if !data.daily.temperature_2m_min.is_empty() {
        (
            temp_int(data.daily.temperature_2m_min[0], unit),
            fmt_temp(data.daily.temperature_2m_min[0], unit),
        )
    } else {
        (0, String::new())
    };

    let current = if idx < h.time.len() && !h.time.is_empty() {
        let code = at(&h.weather_code, idx) as i64;
        let is_day = at(&h.is_day, idx) > 0.5;
        let cond = wmo_condition(code);
        let celsius = at(&h.temperature_2m, idx);
        let feels = at(&h.apparent_temperature, idx);
        let wind_kmh = at(&h.wind_speed_10m, idx);
        let wind_deg = at(&h.wind_direction_10m, idx);
        json!({
            "icon": weather_icon(cond, is_day),
            "code": code,
            "condition": condition_label(code),
            "isDay": is_day,
            "temperature": fmt_temp(celsius, unit),
            "feelsLike": fmt_temp(feels, unit),
            "humidity": clamp_int(at(&h.relative_humidity_2m, idx), 0, 100),
            "uvIndex": clamp_int(at(&h.uv_index, idx), 0, 15),
            "wind": wind_value(wind_kmh, unit),
            "windUnits": wind_units(unit),
            "sunrise": sunrise,
            "sunset": sunset,
            "windDir": wind_cardinal(wind_deg),
            "windDeg": clamp_int(wind_deg, 0, 360),
            "precip": fmt_precip(at(&h.precipitation, idx), unit),
            "precipProb": clamp_int(at(&h.precipitation_probability, idx), 0, 100),
            "visibility": fmt_visibility(at(&h.visibility, idx), unit),
            "pressure": fmt_pressure(at(&h.pressure_msl, idx)),
            "hi": today_hi,
            "lo": today_lo,
            "high": today_high,
            "low": today_low,
            "temp": temp_int(celsius, unit),
            // The reading in celsius to a tenth, so a surface showing
            // the other scale converts the measurement, not a rounded number.
            "tempC": (celsius * 10.0).round() / 10.0,
            "feels": temp_int(feels, unit),
            "windValue": wind_kmh_in_unit(wind_kmh, unit).round() as i64,
        })
    } else {
        Value::Null
    };

    let end = (idx + 24).min(h.time.len());
    let mut hourly = Vec::new();
    for i in idx..end {
        let code = at(&h.weather_code, i) as i64;
        let is_day = at(&h.is_day, i) > 0.5;
        let celsius = at(&h.temperature_2m, i);
        hourly.push(json!({
            "time": fmt_hour(&h.time[i], clock24),
            "hour": hour_field(&h.time[i]),
            "icon": weather_icon(wmo_condition(code), is_day),
            "code": code,
            "isDay": is_day,
            "temp": temp_int(celsius, unit),
            "temperature": fmt_temp(celsius, unit),
            "uv": format!("{} UV", clamp_int(at(&h.uv_index, i), 0, 15)),
            "precip": clamp_int(at(&h.precipitation_probability, i), 0, 100),
        }));
    }

    let d = &data.daily;
    let dend = 7.min(d.time.len());
    let range = daily_range(d, dend, unit);
    let mut daily = Vec::new();
    for i in 0..dend {
        let code = at(&d.weather_code, i) as i64;
        let hi_c = at(&d.temperature_2m_max, i);
        let lo_c = at(&d.temperature_2m_min, i);
        let hi_i = temp_int(hi_c, unit);
        let lo_i = temp_int(lo_c, unit);
        let weekday = fmt_weekday(&d.time[i]);
        let (mut lo_frac, mut hi_frac) = (0.0, 1.0);
        if let Some((rlo, rhi)) = range {
            if rhi > rlo {
                let span = (rhi - rlo) as f64;
                lo_frac = clamp_frac((lo_i - rlo) as f64 / span);
                hi_frac = clamp_frac((hi_i - rlo) as f64 / span);
            }
        }
        daily.push(json!({
            "weekday": weekday.clone(),
            "day": weekday,
            "icon": weather_icon(wmo_condition(code), true),
            "code": code,
            "hi": hi_i,
            "lo": lo_i,
            "high": fmt_temp(hi_c, unit),
            "low": fmt_temp(lo_c, unit),
            "loFrac": lo_frac,
            "hiFrac": hi_frac,
        }));
    }

    json!({
        "status": "loaded",
        "errorKind": "",
        "error": "",
        "location": loc.location_line(),
        "city": loc.city,
        "hasData": true,
        "current": current,
        "hourly": hourly,
        "daily": daily,
        "moon": build_moon_value(now_epoch),
        "air": build_air_value(air, now),
        "updatedAt": now.format_clock(clock24),
    })
}

pub fn empty_frame_value(status: &str) -> Value {
    json!({
        "status": status,
        "errorKind": "",
        "error": "",
        "location": "",
        "city": "",
        "hasData": false,
        "current": Value::Null,
        "hourly": [],
        "daily": [],
        "moon": Value::Null,
        "air": Value::Null,
        "updatedAt": "",
    })
}

pub fn error_frame_value(kind: &str) -> Value {
    let mut v = empty_frame_value("error");
    if let Value::Object(m) = &mut v {
        m.insert("errorKind".into(), json!(kind));
        m.insert("error".into(), json!(weather_error_message(kind)));
    }
    v
}

// ---------------------------------------------------------------------------
// state + poll loop

#[derive(Clone, Debug, PartialEq)]
pub struct WxConfig {
    pub query: String,
    pub lat: f64,
    pub lon: f64,
    pub unit: String,
    pub clock24: bool,
}

impl Default for WxConfig {
    fn default() -> Self {
        WxConfig {
            query: String::new(),
            lat: 0.0,
            lon: 0.0,
            unit: "auto".into(),
            clock24: true,
        }
    }
}

pub struct WxEndpoints {
    pub forecast: String,
    pub geocoding: String,
    pub ip: String,
    pub air: String,
}

impl Default for WxEndpoints {
    fn default() -> Self {
        WxEndpoints {
            forecast: WX_FORECAST_URL.into(),
            geocoding: WX_GEOCODING_URL.into(),
            ip: WX_IP_URL.into(),
            air: WX_AIR_URL.into(),
        }
    }
}

pub struct WxState {
    topic: Arc<StateTopic>,
    client: reqwest::Client,
    endpoints: WxEndpoints,
    cfg: Mutex<WxConfig>,
    loc: Mutex<Option<WxLocation>>,
    /// Recheck the automatic location on the next fetch (travel /
    /// resume invalidated the cached place without waking an
    /// unused service).
    relocate: Mutex<bool>,
    wake: Arc<tokio::sync::Notify>,
}

/// The registered weather state, for the network/resume hooks.
static WX_STATE: Mutex<Option<std::sync::Arc<WxState>>> = Mutex::new(None);

/// A physical network change asks an automatic place to re-detect.
pub fn weather_network_changed() {
    let state = WX_STATE.lock().unwrap().clone();
    if let Some(state) = state {
        state.recheck_place(false);
    }
}

/// Same-place grace for a recheck: within this many km (and the same
/// city/country labels when both have them) is provider jitter, not a move.
pub const WX_PLACE_GRACE_KM: f64 = 25.0;

pub fn wx_distance_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    const EARTH_KM: f64 = 6371.0;
    let rad = std::f64::consts::PI / 180.0;
    let d_lat = (lat2 - lat1) * rad;
    let d_lon = (lon2 - lon1) * rad;
    let a = (d_lat / 2.0).sin().powi(2)
        + (lat1 * rad).cos() * (lat2 * rad).cos() * (d_lon / 2.0).sin().powi(2);
    2.0 * EARTH_KM * a.sqrt().min(1.0).asin()
}

pub fn same_place(a: &WxLocation, b: &WxLocation) -> bool {
    if !a.city.is_empty() && !b.city.is_empty() && (a.city != b.city || a.country != b.country) {
        return false;
    }
    wx_distance_km(a.lat, a.lon, b.lat, b.lon) <= WX_PLACE_GRACE_KM
}

impl WxState {
    pub fn new(topic: Arc<StateTopic>) -> WxState {
        WxState::with(topic, WxEndpoints::default())
    }

    pub fn with(topic: Arc<StateTopic>, endpoints: WxEndpoints) -> WxState {
        WxState {
            topic,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default(),
            endpoints,
            cfg: Mutex::new(WxConfig::default()),
            loc: Mutex::new(None),
            relocate: Mutex::new(false),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub fn publish_frame(&self, frame: &Value) {
        self.topic.publish_json(frame);
    }

    pub fn publish_error(&self, kind: &str) {
        self.publish_frame(&error_frame_value(kind));
    }

    pub fn configure(&self, next: WxConfig) {
        let changed = {
            let mut cfg = self.cfg.lock().unwrap();
            let changed = *cfg != next;
            let loc_changed = next.query != cfg.query || next.lat != cfg.lat || next.lon != cfg.lon;
            *cfg = next;
            if loc_changed {
                *self.loc.lock().unwrap() = None;
                *self.relocate.lock().unwrap() = false;
            }
            changed
        };
        if changed {
            self.signal_wake();
        }
    }

    /// A manual refresh always wakes the poller and re-detects.
    pub fn request_relocate(&self) {
        self.recheck_place(true);
    }

    /// Travel only invalidates an automatic place and never wakes an
    /// unused weather service.
    pub fn recheck_place(&self, manual: bool) {
        let auto = {
            let cfg = self.cfg.lock().unwrap();
            cfg.query.is_empty() && cfg.lat == 0.0 && cfg.lon == 0.0
        };
        if auto {
            *self.relocate.lock().unwrap() = true;
        }
        let wake = manual
            || (auto
                && (self.topic.subscriber_count() > 0
                    || (self.loc.lock().unwrap().is_some() && sun::day_sun().window_observed())));
        if wake {
            self.signal_wake();
        }
    }

    pub fn signal_wake(&self) {
        self.wake.notify_one();
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, (String, String)> {
        let resp = match self.client.get(url).send().await {
            Ok(r) => r,
            Err(e) => return Err((ERR_NETWORK.to_string(), e.to_string())),
        };
        let status = resp.status().as_u16();
        if status == 429 {
            return Err((ERR_RATE_LIMITED.to_string(), "rate limited".to_string()));
        }
        if !(200..300).contains(&status) {
            return Err((ERR_OTHER.to_string(), format!("provider status {status}")));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| (ERR_OTHER.to_string(), e.to_string()))?;
        serde_json::from_slice(&bytes).map_err(|e| (ERR_OTHER.to_string(), e.to_string()))
    }

    async fn resolve_location(&self, cfg: &WxConfig) -> Result<WxLocation, (String, String)> {
        if !cfg.query.is_empty() {
            return self.geocode(&cfg.query).await;
        }
        if cfg.lat != 0.0 || cfg.lon != 0.0 {
            return Ok(WxLocation {
                lat: cfg.lat,
                lon: cfg.lon,
                ..Default::default()
            });
        }
        self.ip_locate().await
    }

    async fn geocode(&self, name: &str) -> Result<WxLocation, (String, String)> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            results: Vec<R>,
        }
        #[derive(Deserialize)]
        struct R {
            #[serde(default)]
            latitude: f64,
            #[serde(default)]
            longitude: f64,
            #[serde(default)]
            name: String,
            #[serde(default)]
            admin1: String,
            #[serde(default)]
            country: String,
        }
        let url = format!(
            "{}?name={}&count=1",
            self.endpoints.geocoding,
            crate::media::music::urlenc(name)
        );
        let resp: Resp = self.get_json(&url).await?;
        let Some(r) = resp.results.into_iter().next() else {
            return Err((
                ERR_LOCATION_NOT_FOUND.to_string(),
                format!("location not found: {name}"),
            ));
        };
        Ok(WxLocation {
            city: r.name,
            region: r.admin1,
            country: r.country,
            lat: r.latitude,
            lon: r.longitude,
        })
    }

    async fn ip_locate(&self) -> Result<WxLocation, (String, String)> {
        #[derive(Deserialize)]
        struct Resp {
            #[serde(default)]
            success: bool,
            #[serde(default)]
            city: String,
            #[serde(default)]
            region: String,
            #[serde(default)]
            country: String,
            #[serde(default)]
            latitude: f64,
            #[serde(default)]
            longitude: f64,
        }
        let resp: Resp = self.get_json(&self.endpoints.ip).await?;
        if !resp.success {
            return Err((ERR_NETWORK.to_string(), "ip lookup failed".to_string()));
        }
        Ok(WxLocation {
            city: resp.city,
            region: resp.region,
            country: resp.country,
            lat: resp.latitude,
            lon: resp.longitude,
        })
    }

    async fn fetch_forecast(
        &self,
        lat: f64,
        lon: f64,
    ) -> Result<WxForecastResponse, (String, String)> {
        let url = format!(
            "{}?latitude={}&longitude={}&hourly={}&daily={}&temperature_unit=celsius&wind_speed_unit=kmh&timezone=auto&forecast_days=7",
            self.endpoints.forecast,
            fmt_f64_trim(lat),
            fmt_f64_trim(lon),
            WX_HOURLY_PARAMS,
            WX_DAILY_PARAMS
        );
        self.get_json(&url).await
    }

    async fn fetch_air(&self, lat: f64, lon: f64) -> Option<WxAirResponse> {
        let url = format!(
            "{}?latitude={}&longitude={}&hourly={}&timezone=auto&forecast_days=1",
            self.endpoints.air,
            fmt_f64_trim(lat),
            fmt_f64_trim(lon),
            WX_AIR_PARAMS
        );
        self.get_json(&url).await.ok()
    }

    pub async fn fetch_once(&self) -> bool {
        let (cfg, cached_loc, relocate) = {
            let cfg = self.cfg.lock().unwrap().clone();
            let loc = self.loc.lock().unwrap().clone();
            let relocate = {
                let mut flag = self.relocate.lock().unwrap();
                let was = *flag;
                *flag = false;
                was
            };
            (cfg, loc, relocate)
        };
        let unit = resolve_unit(&cfg.unit);
        let loc = if cached_loc.is_none() || relocate {
            let prev = cached_loc.clone();
            match self.resolve_location(&cfg).await {
                Ok(resolved) => {
                    // A configure landed while the lookup ran: its wake
                    // resolves the new place; writing this one back
                    // would make the next fetch skip that resolve.
                    let current = self.cfg.lock().unwrap().clone();
                    if current.query != cfg.query
                        || current.lat != cfg.lat
                        || current.lon != cfg.lon
                    {
                        return false;
                    }
                    let chosen = match &prev {
                        Some(prev) if same_place(prev, &resolved) => prev.clone(),
                        _ => resolved,
                    };
                    *self.loc.lock().unwrap() = Some(chosen.clone());
                    chosen
                }
                Err((kind, _)) => {
                    match prev {
                        // A recheck that cannot reach the provider
                        // keeps the place it already has and stays
                        // pending for the next poll.
                        Some(prev) => {
                            *self.relocate.lock().unwrap() = true;
                            prev
                        }
                        None => {
                            self.publish_error(&kind);
                            return false;
                        }
                    }
                }
            }
        } else {
            match cached_loc {
                Some(l) => l,
                None => unreachable!("needs_resolve false implies a cached location"),
            }
        };
        let mut attempt: u32 = 1;
        loop {
            match self.fetch_forecast(loc.lat, loc.lon).await {
                Ok(data) => {
                    let air = self.fetch_air(loc.lat, loc.lon).await;
                    let frame = build_frame_value(
                        &data,
                        air.as_ref(),
                        &loc,
                        &unit,
                        cfg.clock24,
                        now_local(),
                        now_epoch_f64(),
                    );
                    self.publish_frame(&frame);
                    if let (Some(sr), Some(ss)) =
                        (data.daily.sunrise.first(), data.daily.sunset.first())
                    {
                        sun::day_sun().observe(sr, ss);
                    }
                    return true;
                }
                Err((kind, _)) => {
                    if !wx_retryable(&kind) || attempt >= WX_MAX_RETRIES {
                        self.publish_error(&kind);
                        return false;
                    }
                    let delay = if kind == ERR_RATE_LIMITED {
                        WX_RATE_WAIT
                    } else {
                        WX_RETRY_BASE * (1u32 << (attempt - 1))
                    };
                    attempt += 1;
                    tokio::select! {
                        _ = self.wake.notified() => {
                            self.signal_wake();
                            return false;
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }

    pub async fn run(self: Arc<Self>) {
        let mut loaded = self.fetch_once().await;
        loop {
            let wait = if loaded {
                WX_POLL_INTERVAL
            } else {
                WX_RECOVER_INTERVAL
            };
            tokio::select! {
                _ = self.wake.notified() => {
                    loaded = self.fetch_once().await;
                }
                _ = tokio::time::sleep(wait) => {
                    if wait == WX_POLL_INTERVAL && self.topic.subscriber_count() == 0 {
                        continue;
                    }
                    loaded = self.fetch_once().await;
                }
            }
        }
    }
}

pub fn register_weather(daemon: &Daemon) {
    let topic = daemon.register_topic("weather");
    let state = Arc::new(WxState::new(topic.clone()));
    *WX_STATE.lock().unwrap() = Some(Arc::clone(&state));
    state.publish_frame(&empty_frame_value("loading"));
    {
        let s = Arc::clone(&state);
        daemon.register_call("weather.configure", move |args: Value| {
            let mut next = WxConfig {
                query: args
                    .get("location")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                lat: args.get("lat").and_then(Value::as_f64).unwrap_or(0.0),
                lon: args.get("lon").and_then(Value::as_f64).unwrap_or(0.0),
                unit: args
                    .get("unit")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                clock24: true,
            };
            if next.unit.is_empty() {
                next.unit = "auto".to_string();
            }
            if let Some(c) = args.get("clock24").and_then(Value::as_bool) {
                next.clock24 = c;
            }
            s.configure(next);
            Ok(json!({"ok": true}))
        });
    }
    {
        let s = Arc::clone(&state);
        daemon.register_call("weather.retry", move |_args: Value| {
            s.request_relocate();
            Ok(json!({"ok": true}))
        });
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move { state.run().await });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_place_grace_and_distance() {
        let here = WxLocation {
            city: "Springfield".to_string(),
            country: "US".to_string(),
            lat: 40.0,
            lon: -89.0,
            ..Default::default()
        };
        // Provider jitter inside the grace radius keeps the place.
        let jitter = WxLocation {
            lat: 40.1,
            lon: -89.1,
            ..here.clone()
        };
        assert!(same_place(&here, &jitter));
        // A different city is a move however close.
        let other_city = WxLocation {
            city: "Shelbyville".to_string(),
            ..here.clone()
        };
        assert!(!same_place(&here, &other_city));
        // The same label far away is a different town: adopt it.
        let far = WxLocation {
            lat: 41.0,
            lon: -89.0,
            ..here.clone()
        };
        assert!(!same_place(&here, &far));
        // Unlabeled fixes compare by distance alone.
        let unlabeled = WxLocation {
            lat: 40.05,
            lon: -89.0,
            ..WxLocation::default()
        };
        assert!(same_place(&here, &unlabeled));
        assert!((wx_distance_km(0.0, 0.0, 0.0, 1.0) - 111.19).abs() < 0.5);
    }

    #[test]
    fn wmo_condition_table() {
        let cases: Vec<(i64, &str)> = vec![
            (0, "Clear"),
            (1, "PartlyCloudy"),
            (2, "PartlyCloudy"),
            (3, "Overcast"),
            (45, "Fog"),
            (48, "Fog"),
            (51, "Drizzle"),
            (53, "Drizzle"),
            (55, "Drizzle"),
            (56, "Sleet"),
            (57, "Sleet"),
            (61, "LightRain"),
            (63, "Rain"),
            (65, "HeavyRain"),
            (66, "Sleet"),
            (67, "Sleet"),
            (71, "LightSnow"),
            (73, "Snow"),
            (75, "HeavySnow"),
            (77, "Snow"),
            (80, "Rain"),
            (81, "Rain"),
            (82, "Rain"),
            (85, "Snow"),
            (86, "Snow"),
            (95, "Thunderstorm"),
            (96, "Thunderstorm"),
            (99, "Thunderstorm"),
            (4, "Unknown"),
            (78, "Unknown"),
            (100, "Unknown"),
            (-1, "Unknown"),
        ];
        for (code, want) in cases {
            assert_eq!(wmo_condition(code), want, "code {code}");
        }
    }

    #[test]
    fn weather_icon_table() {
        let table: Vec<(&str, &str, &str)> = vec![
            ("Clear", "wx-clear-day", "wx-clear-night"),
            (
                "PartlyCloudy",
                "wx-partly-cloudy-day",
                "wx-partly-cloudy-night",
            ),
            ("Cloudy", "wx-cloudy", "wx-cloudy"),
            ("Overcast", "wx-overcast", "wx-overcast"),
            ("Mist", "wx-mist", "wx-mist"),
            ("Fog", "wx-fog", "wx-fog"),
            ("LightRain", "wx-rain-light", "wx-rain-light"),
            ("Rain", "wx-rain", "wx-rain"),
            ("HeavyRain", "wx-rain-heavy", "wx-rain-heavy"),
            ("Drizzle", "wx-drizzle", "wx-drizzle"),
            ("LightSnow", "wx-snow-light", "wx-snow-light"),
            ("Snow", "wx-snow", "wx-snow"),
            ("HeavySnow", "wx-snow-heavy", "wx-snow-heavy"),
            ("Sleet", "wx-sleet", "wx-sleet"),
            ("Thunderstorm", "wx-thunderstorm", "wx-thunderstorm"),
            ("Windy", "wx-windy", "wx-windy"),
            ("Hail", "wx-hail", "wx-hail"),
            ("Unknown", "wx-unknown", "wx-unknown"),
        ];
        assert_eq!(table.len(), 18);
        for (cond, day, night) in table {
            assert_eq!(weather_icon(cond, true), day, "{cond} day");
            assert_eq!(weather_icon(cond, false), night, "{cond} night");
        }
    }

    #[test]
    fn unit_conversions() {
        assert_eq!(fmt_temp(0.0, "celsius"), "0°C");
        assert_eq!(fmt_temp(0.0, "fahrenheit"), "32°F");
        assert_eq!(fmt_temp(100.0, "fahrenheit"), "212°F");
        assert_eq!(fmt_temp(20.0, "celsius"), "20°C");
        assert_eq!(wind_value(100.0, "fahrenheit"), "62");
        assert_eq!(wind_value(10.0, "celsius"), "10");
        assert_eq!(wind_units("celsius"), " kmh winds");
        assert_eq!(wind_units("fahrenheit"), " mph winds");
        assert_eq!(temp_int(23.4, "celsius"), 23);
        assert_eq!(temp_int(23.4, "fahrenheit"), 74);
    }

    #[test]
    fn error_messages_and_retryable() {
        assert_eq!(
            weather_error_message(ERR_NETWORK),
            "Error loading weather. Check network."
        );
        assert_eq!(
            weather_error_message(ERR_API_KEY_MISSING),
            "Error loading weather. Api key missing."
        );
        assert_eq!(
            weather_error_message(ERR_LOCATION_NOT_FOUND),
            "Error loading weather. Location not found."
        );
        assert_eq!(
            weather_error_message(ERR_RATE_LIMITED),
            "Error loading weather. Too many requests."
        );
        assert_eq!(weather_error_message(ERR_OTHER), "Error loading weather.");
        assert!(wx_retryable(ERR_NETWORK) && wx_retryable(ERR_RATE_LIMITED));
        assert!(!wx_retryable(ERR_LOCATION_NOT_FOUND));
        assert!(!wx_retryable(ERR_API_KEY_MISSING));
        assert!(!wx_retryable(ERR_OTHER));
    }

    #[test]
    fn location_line_cases() {
        assert_eq!(
            WxLocation {
                city: "Berlin".into(),
                region: "Berlin".into(),
                country: "Germany".into(),
                ..Default::default()
            }
            .location_line(),
            "Berlin, Berlin"
        );
        assert_eq!(
            WxLocation {
                city: "Berlin".into(),
                country: "Germany".into(),
                ..Default::default()
            }
            .location_line(),
            "Berlin, Germany"
        );
        assert_eq!(
            WxLocation {
                lat: 52.5,
                lon: 13.4,
                ..Default::default()
            }
            .location_line(),
            "52.5, 13.4"
        );
    }

    #[test]
    fn current_hour_index_cases() {
        let now = CivilTime::new(2026, 6, 1, 10, 30, 0);
        let mk = |h: i64| CivilTime::from_epoch_secs(now.epoch_secs() + h * 3600).format_iso();
        let times = vec![mk(-2), mk(-1), mk(1), mk(2)];
        assert_eq!(current_hour_index_at(&times, now), 1);
        assert_eq!(current_hour_index_at(&[mk(-3), mk(-2)], now), 0);
    }

    #[test]
    fn condition_label_cases() {
        for (code, want) in [
            (0, "Clear"),
            (2, "Cloudy"),
            (3, "Cloudy"),
            (45, "Fog"),
            (48, "Fog"),
            (61, "Rain"),
            (80, "Rain"),
            (71, "Snow"),
            (86, "Snow"),
            (95, "Thunder"),
            (99, "Thunder"),
        ] {
            assert_eq!(condition_label(code), want, "code {code}");
        }
    }

    #[test]
    fn wind_cardinal_cases() {
        for (deg, want) in [
            (0.0, "N"),
            (45.0, "NE"),
            (90.0, "E"),
            (135.0, "SE"),
            (180.0, "S"),
            (225.0, "SW"),
            (270.0, "W"),
            (315.0, "NW"),
            (359.0, "N"),
        ] {
            assert_eq!(wind_cardinal(deg), want, "deg {deg}");
        }
    }

    #[test]
    fn aqi_verdict_cases() {
        for (v, want) in [
            (10.0, "Good"),
            (30.0, "Fair"),
            (50.0, "Moderate"),
            (70.0, "Poor"),
            (90.0, "Very Poor"),
            (120.0, "Extremely Poor"),
        ] {
            assert_eq!(aqi_verdict(v).0, want, "eaqi {v}");
        }
        assert_eq!(aqi_verdict(50.0).1, 0.5);
        assert_eq!(aqi_verdict(150.0).1, 1.0);
        assert_eq!(aqi_verdict(-5.0).1, 0.0);
    }

    #[test]
    fn moon_phase_cases() {
        let ref_epoch = 947182440.0f64; // 2000-01-06 18:14 UTC
        let quarter = 29.53058867 / 4.0 * 86400.0;
        for (off, idx, lo, hi) in [
            (0.0, 0usize, 0.0, 0.02),
            (quarter, 2, 0.45, 0.55),
            (2.0 * quarter, 4, 0.98, 1.0),
            (3.0 * quarter, 6, 0.45, 0.55),
        ] {
            let (got_idx, _, illum) = moon_phase(ref_epoch + off);
            assert_eq!(got_idx, idx, "off {off}");
            assert!((lo..=hi).contains(&illum), "illum {illum} in [{lo},{hi}]");
        }
        let bm = build_moon_value(ref_epoch + quarter);
        assert_eq!(bm["waxing"], true);
        assert_eq!(bm["name"], "First Quarter");
        let bm = build_moon_value(ref_epoch + 3.0 * quarter);
        assert_eq!(bm["waxing"], false);
        assert_eq!(bm["name"], "Last Quarter");
    }

    #[test]
    fn resolve_unit_cases() {
        let env_us = |k: &str| {
            if k == "LANG" {
                "en_US.UTF-8".to_string()
            } else {
                String::new()
            }
        };
        assert_eq!(resolve_unit_from("auto", &env_us), "fahrenheit");
        let env_de = |k: &str| {
            if k == "LANG" {
                "de_DE.UTF-8".to_string()
            } else {
                String::new()
            }
        };
        assert_eq!(resolve_unit_from("auto", &env_de), "celsius");
        assert_eq!(resolve_unit_from("fahrenheit", &env_de), "fahrenheit");
    }

    #[test]
    fn build_frame_cases() {
        let now = CivilTime::new(2026, 6, 1, 10, 0, 0);
        let hour_time = |h: i64| {
            let t = CivilTime::from_epoch_secs(now.epoch_secs() + h * 3600 - 1800);
            // truncate to hour
            CivilTime::new(t.year, t.month, t.day, t.hour, 0, 0).format_iso()
        };
        let n: usize = 30;
        let mut data = WxForecastResponse::default();
        for i in 0..n {
            data.hourly.time.push(hour_time(i as i64 - 5));
            data.hourly.temperature_2m.push(20.0);
            data.hourly.weather_code.push(0.0);
            data.hourly
                .is_day
                .push(if (6..18).contains(&((i as i64 - 5).rem_euclid(24))) {
                    1.0
                } else {
                    0.0
                });
            data.hourly.uv_index.push(3.0);
            data.hourly.relative_humidity_2m.push(55.0);
            data.hourly.apparent_temperature.push(19.0);
            data.hourly.wind_speed_10m.push(10.0);
            data.hourly.precipitation_probability.push(40.0);
            data.hourly.wind_direction_10m.push(270.0);
            data.hourly.visibility.push(24000.0);
            data.hourly.pressure_msl.push(1013.0);
            data.hourly.precipitation.push(0.2);
        }
        for i in 0..10 {
            let day = CivilTime::from_epoch_secs(now.epoch_secs() + i * 86400);
            let date = format!("{:04}-{:02}-{:02}", day.year, day.month, day.day);
            data.daily.time.push(date.clone());
            data.daily.sunrise.push(format!("{date}T05:30"));
            data.daily.sunset.push(format!("{date}T21:15"));
            data.daily.weather_code.push(0.0);
            data.daily.temperature_2m_max.push(25.0);
            data.daily.temperature_2m_min.push(12.0);
        }
        let mut air = WxAirResponse::default();
        air.hourly.time = data.hourly.time.clone();
        air.hourly.european_aqi = vec![42.0; n];
        air.hourly.pm25 = vec![8.0; n];
        air.hourly.pm10 = vec![15.0; n];
        air.hourly.ozone = vec![60.0; n];
        let loc = WxLocation {
            city: "Testville".into(),
            region: "Testshire".into(),
            lat: 1.0,
            lon: 2.0,
            ..Default::default()
        };
        let frame = build_frame_value(
            &data,
            Some(&air),
            &loc,
            "celsius",
            true,
            now,
            now.epoch_secs() as f64,
        );
        assert_eq!(frame["status"], "loaded");
        assert_eq!(frame["hasData"], true);
        assert_eq!(frame["location"], "Testville, Testshire");
        let cur = &frame["current"];
        assert_eq!(cur["temperature"], "20°C");
        assert_eq!(cur["humidity"], 55);
        assert_eq!(cur["uvIndex"], 3);
        assert_eq!(cur["wind"], "10");
        assert_eq!(cur["windUnits"], " kmh winds");
        assert_eq!(cur["sunrise"], "05:30");
        assert_eq!(cur["sunset"], "21:15");
        assert_eq!(cur["condition"], "Clear");
        assert_eq!(cur["windDir"], "W");
        assert_eq!(cur["windDeg"], 270);
        assert_eq!(cur["visibility"], "24 km");
        assert_eq!(cur["pressure"], "1013 hPa");
        assert_eq!(cur["precip"], "0.2 mm");
        assert_eq!(cur["precipProb"], 40);
        assert_eq!(cur["hi"], 25);
        assert_eq!(cur["lo"], 12);
        assert_eq!(frame["hourly"].as_array().unwrap().len(), 24);
        assert_eq!(frame["daily"].as_array().unwrap().len(), 7);
        assert_eq!(frame["daily"][0]["icon"], "wx-clear-day");
        assert_eq!(frame["daily"][0]["high"], "25°C");
        assert_eq!(frame["daily"][0]["low"], "12°C");
        assert_eq!(frame["hourly"][0]["uv"], "3 UV");
        assert_eq!(frame["daily"][0]["loFrac"], 0.0);
        assert_eq!(frame["daily"][0]["hiFrac"], 1.0);
        let moon = &frame["moon"];
        assert!(!moon["name"].as_str().unwrap().is_empty());
        let illum = moon["illumination"].as_i64().unwrap();
        assert!((0..=100).contains(&illum));
        let airv = &frame["air"];
        assert_eq!(airv["available"], true);
        assert_eq!(airv["eaqi"], 42);
        assert_eq!(airv["verdict"], "Moderate");
        assert_eq!(airv["pm25"], "8");
        assert_eq!(airv["pm10"], "15");
        assert_eq!(airv["ozone"], "60");
        assert!(!frame["updatedAt"].as_str().unwrap().is_empty());
    }
}
