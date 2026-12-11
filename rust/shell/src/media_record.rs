//! Screen-record control surface (record.go): gsr-cli subprocess verbs
//! plus the daemon-owned recording.json settings contract.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use crate::daemon::Daemon;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Int,
    Bool,
    Enum,
    PathKind,
}

#[derive(Clone, Copy)]
pub enum DefVal {
    Int(i64),
    Bool(bool),
    Str(&'static str),
}

impl DefVal {
    pub fn value(&self) -> Value {
        match self {
            DefVal::Int(i) => json!(i),
            DefVal::Bool(b) => json!(b),
            DefVal::Str(s) => json!(s),
        }
    }
}

pub struct RecordSpec {
    pub key: &'static str,
    pub kind: RecordKind,
    pub def: DefVal,
    pub min: i64,
    pub max: i64,
    pub allowed: &'static [&'static str],
}

pub const SPECS: &[RecordSpec] = &[
    RecordSpec {
        key: "fps",
        kind: RecordKind::Int,
        def: DefVal::Int(60),
        min: 1,
        max: 360,
        allowed: &[],
    },
    RecordSpec {
        key: "framerateMode",
        kind: RecordKind::Enum,
        def: DefVal::Str("cfr"),
        min: 0,
        max: 0,
        allowed: &["cfr", "vfr"],
    },
    RecordSpec {
        key: "quality",
        kind: RecordKind::Enum,
        def: DefVal::Str("very_high"),
        min: 0,
        max: 0,
        allowed: &["medium", "high", "very_high", "ultra"],
    },
    RecordSpec {
        key: "bitrateMode",
        kind: RecordKind::Enum,
        def: DefVal::Str("quality"),
        min: 0,
        max: 0,
        allowed: &["quality", "cbr"],
    },
    RecordSpec {
        key: "bitrate",
        kind: RecordKind::Int,
        def: DefVal::Int(20000),
        min: 500,
        max: 200000,
        allowed: &[],
    },
    RecordSpec {
        key: "codec",
        kind: RecordKind::Enum,
        def: DefVal::Str("h264"),
        min: 0,
        max: 0,
        allowed: &["h264", "hevc", "av1"],
    },
    RecordSpec {
        key: "encoder",
        kind: RecordKind::Enum,
        def: DefVal::Str("gpu"),
        min: 0,
        max: 0,
        allowed: &["gpu", "cpu"],
    },
    RecordSpec {
        key: "cursor",
        kind: RecordKind::Bool,
        def: DefVal::Bool(true),
        min: 0,
        max: 0,
        allowed: &[],
    },
    RecordSpec {
        key: "container",
        kind: RecordKind::Enum,
        def: DefVal::Str("mp4"),
        min: 0,
        max: 0,
        allowed: &["mp4", "mkv", "webm"],
    },
    RecordSpec {
        key: "audioCodec",
        kind: RecordKind::Enum,
        def: DefVal::Str("opus"),
        min: 0,
        max: 0,
        allowed: &["opus", "aac"],
    },
    RecordSpec {
        key: "audioBitrate",
        kind: RecordKind::Int,
        def: DefVal::Int(0),
        min: 0,
        max: 1024,
        allowed: &[],
    },
    RecordSpec {
        key: "colorRange",
        kind: RecordKind::Enum,
        def: DefVal::Str("limited"),
        min: 0,
        max: 0,
        allowed: &["limited", "full"],
    },
    RecordSpec {
        key: "keyint",
        kind: RecordKind::Int,
        def: DefVal::Int(2),
        min: 1,
        max: 600,
        allowed: &[],
    },
    RecordSpec {
        key: "maxResolution",
        kind: RecordKind::Enum,
        def: DefVal::Str("native"),
        min: 0,
        max: 0,
        allowed: &["native", "1080p", "1440p", "2160p"],
    },
    RecordSpec {
        key: "directory",
        kind: RecordKind::PathKind,
        def: DefVal::Str(""),
        min: 0,
        max: 0,
        allowed: &[],
    },
];

pub fn spec_for(key: &str) -> Option<&'static RecordSpec> {
    SPECS.iter().find(|s| s.key == key)
}

pub fn recording_config_path() -> PathBuf {
    recording_config_path_from(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        crate::nightlight::home_dir(),
    )
}

pub fn recording_config_path_from(config_home: Option<PathBuf>, home: PathBuf) -> PathBuf {
    let dir = config_home
        .filter(|v| !v.as_os_str().is_empty())
        .unwrap_or_else(|| home.join(".config"));
    dir.join("redku").join("recording.json")
}

pub fn validate_value(spec: &RecordSpec, raw: &Value) -> Result<Value, String> {
    match spec.kind {
        RecordKind::Int => {
            let Some(i) = raw.as_i64().or_else(|| raw.as_u64().map(|u| u as i64)) else {
                return Err(format!("{} must be an integer", spec.key));
            };
            if raw.is_f64() {
                return Err(format!("{} must be an integer", spec.key));
            }
            if i < spec.min || i > spec.max {
                return Err(format!(
                    "{} must be between {} and {}",
                    spec.key, spec.min, spec.max
                ));
            }
            Ok(json!(i))
        }
        RecordKind::Bool => match raw.as_bool() {
            Some(b) => Ok(json!(b)),
            None => Err(format!("{} must be true or false", spec.key)),
        },
        RecordKind::Enum => {
            let Some(s) = raw.as_str() else {
                return Err(format!("{} must be a string", spec.key));
            };
            if spec.allowed.contains(&s) {
                Ok(json!(s))
            } else {
                Err(format!(
                    "{} must be one of {}",
                    spec.key,
                    spec.allowed.join(", ")
                ))
            }
        }
        RecordKind::PathKind => match raw.as_str() {
            Some(s) => Ok(json!(s)),
            None => Err(format!("{} must be a string", spec.key)),
        },
    }
}

static RECORD_SETTINGS_MU: Mutex<()> = Mutex::new(());

pub fn merged_settings_at(path: &Path) -> Map<String, Value> {
    let mut merged = Map::new();
    for s in SPECS {
        merged.insert(s.key.to_string(), s.def.value());
    }
    if let Ok(body) = std::fs::read(path) {
        if let Ok(Value::Object(file)) = serde_json::from_slice::<Value>(&body) {
            for s in SPECS {
                if let Some(raw) = file.get(s.key) {
                    if let Ok(v) = validate_value(s, raw) {
                        merged.insert(s.key.to_string(), v);
                    }
                }
            }
        }
    }
    merged
}

pub fn merged_settings() -> Map<String, Value> {
    merged_settings_at(&recording_config_path())
}

pub fn write_settings_at(path: &Path, updates: &Map<String, Value>) -> Result<(), String> {
    let mut validated: Map<String, Value> = Map::new();
    for (key, raw) in updates {
        let Some(spec) = spec_for(key) else {
            return Err(format!("unknown setting: {key}"));
        };
        validated.insert(key.clone(), validate_value(spec, raw)?);
    }
    let _guard = RECORD_SETTINGS_MU.lock().unwrap();
    let mut merged = merged_settings_at(path);
    for (k, v) in validated {
        merged.insert(k, v);
    }
    let mut body =
        serde_json::to_string_pretty(&Value::Object(merged)).map_err(|e| e.to_string())?;
    body.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = crate::nightlight::tmp_path(path);
    std::fs::write(&tmp, body).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

pub fn write_settings(updates: &Map<String, Value>) -> Result<(), String> {
    write_settings_at(&recording_config_path(), updates)
}

pub fn settings_call(args: &Value) -> Result<Value, String> {
    match args.get("settings") {
        None | Some(Value::Null) => Ok(Value::Object(merged_settings())),
        Some(Value::Object(map)) => {
            write_settings(map)?;
            Ok(Value::Null)
        }
        Some(_) => Err("settings must be an object".to_string()),
    }
}

#[allow(dead_code)]
pub fn settings_call_at(path: &Path, args: &Value) -> Result<Value, String> {
    match args.get("settings") {
        None | Some(Value::Null) => Ok(Value::Object(merged_settings_at(path))),
        Some(Value::Object(map)) => {
            write_settings_at(path, map)?;
            Ok(Value::Null)
        }
        Some(_) => Err("settings must be an object".to_string()),
    }
}

fn parse_go_bool(token: &str) -> Result<bool, String> {
    match token {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Ok(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Ok(false),
        _ => Err("not a bool".to_string()),
    }
}

pub fn cli_value(spec: &RecordSpec, token: &str) -> Result<Value, String> {
    match spec.kind {
        RecordKind::Int => token
            .parse::<i64>()
            .map(|n| json!(n))
            .map_err(|_| format!("{} must be an integer", spec.key)),
        RecordKind::Bool => parse_go_bool(token)
            .map(|b| json!(b))
            .map_err(|_| format!("{} must be true or false", spec.key)),
        _ => Ok(json!(token)),
    }
}

pub fn settings_cli_at(path: &Path, args: &[String]) -> String {
    if args.is_empty() {
        return Value::Object(merged_settings_at(path)).to_string();
    }
    if args.len() != 2 {
        return "err record: settings expects KEY VALUE".to_string();
    }
    let (key, token) = (&args[0], &args[1]);
    let Some(spec) = spec_for(key) else {
        return format!("err record: unknown setting: {key}");
    };
    let raw = match cli_value(spec, token) {
        Ok(v) => v,
        Err(e) => return format!("err record: {e}"),
    };
    let mut updates = Map::new();
    updates.insert(key.clone(), raw);
    match write_settings_at(path, &updates) {
        Ok(()) => "ok".to_string(),
        Err(e) => format!("err record: {e}"),
    }
}

pub fn record_socket_path() -> PathBuf {
    record_socket_path_from(std::env::var_os("XDG_RUNTIME_DIR"))
}

pub fn record_socket_path_from(runtime: Option<std::ffi::OsString>) -> PathBuf {
    let dir = runtime
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join("redku-gsr.sock")
}

#[allow(dead_code)]
pub fn recorder_running_with(sock: &Path, run: &dyn Fn(&str, &[String]) -> bool) -> bool {
    run(
        "gsr-cli",
        &[
            "-ipc".to_string(),
            sock.to_string_lossy().to_string(),
            "status".to_string(),
        ],
    )
}

pub fn recorder_running() -> bool {
    let sock = record_socket_path();
    std::process::Command::new("gsr-cli")
        .args(["-ipc", &sock.to_string_lossy(), "status"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn run_record(args: &[&str]) -> String {
    match std::process::Command::new("redku-cmd-record")
        .args(args)
        .output()
    {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() && text.is_empty() {
                return format!("err record: {}", out.status);
            }
            if text.is_empty() {
                "ok".to_string()
            } else {
                text
            }
        }
        Err(e) => format!("err record: {e}"),
    }
}

pub fn spawn_record(args: &[&str]) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new("redku-cmd-record");
        cmd.args(args);
        unsafe {
            cmd.pre_exec(|| {
                extern "C" {
                    fn setsid() -> i32;
                }
                if setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if let Ok(mut child) = cmd.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
    #[cfg(not(unix))]
    {
        if let Ok(mut child) = std::process::Command::new("redku-cmd-record")
            .args(args)
            .spawn()
        {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

pub const RECORD_START_FLAGS: [&str; 8] = [
    "start",
    "--fullscreen",
    "--region",
    "-r",
    "--monitor",
    "--with-desktop-audio",
    "--with-microphone-audio",
    "--discord",
];

pub fn record_verb(args: &[String]) -> String {
    if args.is_empty() {
        if recorder_running() {
            return run_record(&["stop"]);
        }
        spawn_record(&["start"]);
        return "ok".to_string();
    }
    match args[0].as_str() {
        "stop" | "--stop" => run_record(&["stop"]),
        "status" | "--status" => run_record(&["status"]),
        "info" | "--info" => run_record(&["info"]),
        "pause" => run_record(&["pause"]),
        "resume" => run_record(&["resume"]),
        "settings" => settings_cli_at(&recording_config_path(), &args[1..]),
        first if RECORD_START_FLAGS.contains(&first) => {
            let rest: Vec<&str> = if first == "start" {
                args[1..].iter().map(|s| s.as_str()).collect()
            } else {
                args.iter().map(|s| s.as_str()).collect()
            };
            let mut argv: Vec<&str> = vec!["start"];
            argv.extend(rest);
            spawn_record(&argv);
            "ok".to_string()
        }
        _ => "err record: expected start|stop|status|info|pause|resume|settings".to_string(),
    }
}

pub fn register_record(daemon: &Daemon) {
    daemon.register_call("record.settings", |args: Value| settings_call(&args));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("redku-record-test-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("redku")).unwrap();
        dir.join("redku").join("recording.json")
    }

    #[test]
    fn merged_defaults() {
        let path = temp_path();
        let m = merged_settings_at(&path);
        assert_eq!(m["fps"], 60);
        assert_eq!(m["quality"], "very_high");
        assert_eq!(m["cursor"], true);
        assert_eq!(m["directory"], "");
        assert_eq!(m.len(), SPECS.len());
    }

    #[test]
    fn write_validates_all_or_nothing() {
        let path = temp_path();
        let mut upd = Map::new();
        upd.insert("fps".to_string(), json!(120));
        upd.insert("bogus".to_string(), json!(1));
        assert!(write_settings_at(&path, &upd)
            .unwrap_err()
            .contains("unknown setting"));
        assert!(!path.exists(), "rejected write must not land");
        let mut upd = Map::new();
        upd.insert("fps".to_string(), json!(120));
        upd.insert("quality".to_string(), json!("ultra"));
        write_settings_at(&path, &upd).unwrap();
        let m = merged_settings_at(&path);
        assert_eq!(m["fps"], 120);
        assert_eq!(m["quality"], "ultra");
    }

    #[test]
    fn validate_ranges_and_types() {
        let fps = spec_for("fps").unwrap();
        assert!(validate_value(fps, &json!(0)).is_err());
        assert!(validate_value(fps, &json!(361)).is_err());
        assert!(validate_value(fps, &json!(60.5)).is_err());
        assert!(validate_value(fps, &json!("60")).is_err());
        assert!(validate_value(spec_for("quality").unwrap(), &json!("low")).is_err());
        assert!(validate_value(spec_for("cursor").unwrap(), &json!(1)).is_err());
        assert!(validate_value(spec_for("directory").unwrap(), &json!("/tmp/x")).is_ok());
    }

    #[test]
    fn cli_value_and_settings_cli() {
        let path = temp_path();
        let out = settings_cli_at(&path, &["fps".to_string(), "30".to_string()]);
        assert_eq!(out, "ok");
        assert_eq!(merged_settings_at(&path)["fps"], 30);
        assert_eq!(
            settings_cli_at(&path, &["fps".to_string(), "abc".to_string()]),
            "err record: fps must be an integer"
        );
        assert_eq!(
            settings_cli_at(&path, &["nope".to_string(), "1".to_string()]),
            "err record: unknown setting: nope"
        );
        assert_eq!(
            settings_cli_at(&path, &["cursor".to_string()]),
            "err record: settings expects KEY VALUE"
        );
        let printed = settings_cli_at(&path, &[]);
        let v: Value = serde_json::from_str(&printed).unwrap();
        assert_eq!(v["fps"], 30);
    }

    #[test]
    fn settings_call_read_and_write() {
        let path = temp_path();
        let v = settings_call_at(&path, &json!({})).unwrap();
        assert_eq!(v["fps"], 60);
        settings_call_at(&path, &json!({"settings": {"bitrate": 50000}})).unwrap();
        assert_eq!(merged_settings_at(&path)["bitrate"], 50000);
    }
}
