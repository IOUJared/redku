//! Palette-bridge control: status (contract 2), install, service, doctor and
//! per-app integrations. Mirrors `palettebridge.go`. Child output is echoed
//! raw to stdout on success and becomes the error text on failure.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

pub const PALETTE_BRIDGE_UNIT: &str = "redku-palette-bridge.service";
pub const PALETTE_BRIDGE_ENDPOINT: &str = "http://127.0.0.1:47616";

/// Runs a program, returning its combined output. On failure the error text
/// is the trimmed combined output (or the exit status when it is empty) —
/// the shape `paletteBridgeCommand` surfaces.
pub type BridgeRunner<'a> = dyn Fn(&str, &[&str]) -> Result<Vec<u8>, String> + 'a;

pub fn production_runner() -> Box<BridgeRunner<'static>> {
    Box::new(|program: &str, args: &[&str]| {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|err| err.to_string())?;
        let mut combined = output.stdout.clone();
        combined.extend_from_slice(&output.stderr);
        if output.status.success() {
            return Ok(combined);
        }
        let message = String::from_utf8_lossy(&combined).trim().to_string();
        if message.is_empty() {
            Err(format!(
                "exit status: {}",
                output.status.code().unwrap_or(-1)
            ))
        } else {
            Err(message)
        }
    })
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaletteBridgeIntegration {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub managed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PaletteBridgeStatus {
    pub contract: i32,
    pub available: bool,
    #[serde(rename = "sourceReady")]
    pub source_ready: bool,
    pub installed: bool,
    pub enabled: bool,
    pub active: bool,
    pub healthy: bool,
    pub endpoint: String,
    pub version: String,
    pub integrations: Vec<PaletteBridgeIntegration>,
}

fn bridge_home() -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => home,
        _ => String::new(),
    }
}

fn config_root() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(&bridge_home()).join(".config"),
    }
}

fn data_root() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(&bridge_home()).join(".local/share"),
    }
}

pub fn palette_bridge_source(source: &str, files: &[&str]) -> Result<PathBuf, String> {
    let source = if source.is_empty() {
        "/usr/share/redku/palette-bridge".to_string()
    } else {
        source.to_string()
    };
    let path = Path::new(&source);
    let absolute = if path.is_absolute() {
        crate::reloadcover::clean_path(path)
    } else {
        crate::reloadcover::clean_path(
            &std::env::current_dir()
                .map_err(|err| err.to_string())?
                .join(path),
        )
    };
    match std::fs::metadata(&absolute) {
        Ok(info) if info.is_dir() => {}
        _ => {
            return Err(format!(
                "palette bridge source is not a directory: {}",
                absolute.display()
            ))
        }
    }
    for file in files {
        match std::fs::metadata(absolute.join(file)) {
            Ok(info) if !info.is_dir() => {}
            _ => return Err(format!("palette bridge source is missing {file}")),
        }
    }
    Ok(absolute)
}

pub fn palette_bridge_command_with(
    runner: &BridgeRunner,
    program: &str,
    args: &[&str],
    out: &mut dyn Write,
) -> Result<(), String> {
    match runner(program, args) {
        Ok(bytes) => {
            if !bytes.is_empty() {
                out.write_all(&bytes).map_err(|err| err.to_string())?;
            }
            Ok(())
        }
        Err(message) => Err(message),
    }
}

fn unit_state(runner: &BridgeRunner, verb: &str) -> bool {
    runner("redku-host", &["svc", "--user", verb, PALETTE_BRIDGE_UNIT]).is_ok()
}

fn managed_files() -> std::collections::HashSet<String> {
    let state = match std::env::var_os("XDG_STATE_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(&bridge_home()).join(".local/state"),
    };
    let path = state.join("redku/palette-bridge/owned-files.tsv");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return std::collections::HashSet::new();
    };
    let mut managed = std::collections::HashSet::new();
    for line in body.lines() {
        if let Some((id, rest)) = line.split_once('\t') {
            let cleaned = crate::reloadcover::clean_path(Path::new(rest));
            managed.insert(format!("{id}\t{}", cleaned.display()));
        }
    }
    managed
}

pub fn palette_bridge_status_for(source: &str, runner: &BridgeRunner) -> PaletteBridgeStatus {
    status_for_with(source, runner, healthy())
}

fn status_for_with(source: &str, runner: &BridgeRunner, healthy: bool) -> PaletteBridgeStatus {
    let config = config_root();
    let data = data_root();
    let managed = managed_files();
    let spotify = config.join("spicetify/Extensions/redku-wallpaper-colors.js");
    let vesktop = data.join("redku/palette-bridge/templates/vesktop-colors.css");
    let zen = data.join("redku/palette-bridge/templates/zen.css");
    let bin_ok = redku_wm::look_path("redku-palette-bridge");
    let source_ok =
        palette_bridge_source(source, &["install.sh", "install-integrations.sh"]).is_ok();
    let zen_managed = managed.iter().any(|key| key.starts_with("zen\t"));
    PaletteBridgeStatus {
        contract: 2,
        available: bin_ok && source_ok,
        source_ready: source_ok,
        installed: bin_ok,
        enabled: unit_state(runner, "is-enabled"),
        active: unit_state(runner, "is-active"),
        healthy,
        endpoint: PALETTE_BRIDGE_ENDPOINT.to_string(),
        version: "2".to_string(),
        integrations: vec![
            PaletteBridgeIntegration {
                id: "spotify".to_string(),
                name: "Spotify".to_string(),
                installed: file_exists(&spotify),
                managed: managed.contains(&format!("spotify\t{}", spotify.display())),
            },
            PaletteBridgeIntegration {
                id: "vesktop".to_string(),
                name: "Vesktop".to_string(),
                installed: file_exists(&vesktop),
                managed: managed.contains(&format!("vesktop\t{}", vesktop.display())),
            },
            PaletteBridgeIntegration {
                id: "zen".to_string(),
                name: "Zen Browser".to_string(),
                installed: file_exists(&zen),
                managed: zen_managed,
            },
        ],
    }
}

fn file_exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

/// GET 127.0.0.1:47616/healthz within 350ms; any 2xx is healthy.
pub fn healthy() -> bool {
    healthy_at("127.0.0.1:47616")
}

fn healthy_at(addr: &str) -> bool {
    let Ok(mut stream) = TcpStream::connect(addr) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(350)));
    if stream
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                head.extend_from_slice(&buf[..n]);
                if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 16384 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&head);
    let Some(status_line) = text.lines().next() else {
        return false;
    };
    let Some(code) = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|part| part.parse::<i32>().ok())
    else {
        return false;
    };
    (200..300).contains(&code)
}

fn integration_id(id: &str) -> bool {
    matches!(id, "spotify" | "vesktop" | "zen")
}

pub fn run_palette_bridge(args: &[String], out: &mut dyn Write) -> Result<(), String> {
    run_palette_bridge_with(args, out, &production_runner())
}

pub fn run_palette_bridge_with(
    args: &[String],
    out: &mut dyn Write,
    runner: &BridgeRunner,
) -> Result<(), String> {
    if args.is_empty() || args[0] == "status" {
        let source = args.get(1).map(String::as_str).unwrap_or("");
        let status = palette_bridge_status_for(source, runner);
        return crate::rice::print_json(out, &serde_json::to_value(status).unwrap());
    }
    match args[0].as_str() {
        "install" => {
            if args.len() != 2 {
                return Err("palette-bridge install requires a source directory".to_string());
            }
            let source = palette_bridge_source(&args[1], &["install.sh"])?;
            let program = source.join("install.sh");
            palette_bridge_command_with(runner, &program.display().to_string(), &[], out)
        }
        "service" => {
            if args.len() != 2 || !matches!(args[1].as_str(), "enable" | "disable" | "restart") {
                return Err(
                    "palette-bridge service requires enable, disable, or restart".to_string(),
                );
            }
            if args[1] == "restart" {
                palette_bridge_command_with(
                    runner,
                    "redku-host",
                    &["svc", "--user", "restart", PALETTE_BRIDGE_UNIT],
                    out,
                )
            } else {
                palette_bridge_command_with(
                    runner,
                    "redku-host",
                    &["svc", "--user", &args[1], "--now", PALETTE_BRIDGE_UNIT],
                    out,
                )
            }
        }
        "doctor" => {
            let doctor = if redku_wm::look_path("redku-palette-bridge-doctor") {
                "redku-palette-bridge-doctor".to_string()
            } else {
                let source = args.get(1).map(String::as_str).unwrap_or("");
                let resolved = palette_bridge_source(source, &["doctor.sh"])?;
                resolved.join("doctor.sh").display().to_string()
            };
            palette_bridge_command_with(runner, &doctor, &[], out)
        }
        "integration" => {
            if args.len() != 4
                || !matches!(args[1].as_str(), "install" | "remove")
                || !integration_id(&args[2])
            {
                return Err("palette-bridge integration requires install|remove <spotify|vesktop|zen> <source>".to_string());
            }
            let script = if args[1] == "remove" {
                "remove-integrations.sh"
            } else {
                "install-integrations.sh"
            };
            let source = palette_bridge_source(&args[3], &[script])?;
            let program = source.join(script).display().to_string();
            let flag = format!("--{}", args[2]);
            palette_bridge_command_with(runner, &program, &[&flag], out)
        }
        other => Err(format!("unknown palette-bridge subcommand: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    fn make_source(names: &[&str]) -> crate::test_support::TempDir {
        let dir = crate::test_support::TempDir::new("palette-source");
        for name in names {
            let path = dir.path().join(name);
            std::fs::write(&path, b"#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        dir
    }

    struct EnvSaved {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl EnvSaved {
        fn set(pairs: &[(&'static str, &Path)]) -> EnvSaved {
            let mut saved = Vec::new();
            for (key, value) in pairs {
                saved.push((*key, std::env::var_os(key)));
                std::env::set_var(key, value);
            }
            EnvSaved { saved }
        }
    }

    impl Drop for EnvSaved {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    #[test]
    fn source_requires_recipe() {
        let dir = make_source(&["install.sh"]);
        assert!(palette_bridge_source(dir.path().to_str().unwrap(), &["install.sh"]).is_ok());
        assert!(
            palette_bridge_source(dir.path().to_str().unwrap(), &["remove-integrations.sh"])
                .is_err()
        );
        assert!(palette_bridge_source("/definitely/not/a/dir", &["install.sh"]).is_err());
    }

    #[test]
    fn install_uses_typed_command_and_echoes_output() {
        let dir = make_source(&["install.sh"]);
        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let runner = |program: &str, args: &[&str]| {
            let mut call = vec![program.to_string()];
            call.extend(args.iter().map(|s| s.to_string()));
            calls.borrow_mut().push(call);
            Ok(b"installed ok\n".to_vec())
        };
        let mut out: Vec<u8> = Vec::new();
        run_palette_bridge_with(
            &["install".to_string(), dir.path().display().to_string()],
            &mut out,
            &runner,
        )
        .unwrap();
        let want = dir.path().join("install.sh").display().to_string();
        assert_eq!(calls.borrow().as_slice(), &[vec![want]]);
        assert_eq!(out, b"installed ok\n");
    }

    #[test]
    fn command_failure_becomes_error_text() {
        let runner = |_: &str, _: &[&str]| Err("specific failure".to_string());
        let mut out: Vec<u8> = Vec::new();
        let err = palette_bridge_command_with(&runner, "helper", &[], &mut out).unwrap_err();
        assert_eq!(err, "specific failure");
    }

    #[test]
    fn rejects_unknown_integration() {
        let runner = |_: &str, _: &[&str]| Ok(Vec::new());
        let mut out: Vec<u8> = Vec::new();
        let err = run_palette_bridge_with(
            &[
                "integration".to_string(),
                "install".to_string(),
                "browser".to_string(),
                ".".to_string(),
            ],
            &mut out,
            &runner,
        )
        .unwrap_err();
        assert!(err.contains("spotify|vesktop|zen"), "{err}");
    }

    #[test]
    fn vesktop_status_uses_palette_template() {
        let _lock = crate::test_support::env_lock();
        let root = crate::test_support::TempDir::new("palette-status");
        let config = root.path().join("config");
        let data = root.path().join("data");
        let state = root.path().join("state");
        for dir in [&config, &data, &state] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let _env = EnvSaved::set(&[
            ("XDG_CONFIG_HOME", &config),
            ("XDG_DATA_HOME", &data),
            ("XDG_STATE_HOME", &state),
        ]);
        let source = make_source(&["install.sh", "install-integrations.sh"]);
        let runner = |_: &str, _: &[&str]| Ok(Vec::new());
        let template = data.join("redku/palette-bridge/templates/vesktop-colors.css");
        let midnight = config.join("vesktop/themes/midnight-ryoku.theme.css");
        let ledger = state.join("redku/palette-bridge/owned-files.tsv");
        let write = |path: &Path, content: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        let check = |want_installed: bool, want_managed: bool| {
            let status = status_for_with(source.path().to_str().unwrap(), &runner, false);
            let vesktop = status
                .integrations
                .iter()
                .find(|i| i.id == "vesktop")
                .unwrap();
            assert_eq!(vesktop.installed, want_installed, "{vesktop:?}");
            assert_eq!(vesktop.managed, want_managed, "{vesktop:?}");
        };
        write(&midnight, "old base theme");
        write(&ledger, &format!("vesktop\t{}\n", midnight.display()));
        check(false, false);
        std::fs::remove_file(&midnight).unwrap();
        write(&template, "live palette");
        check(true, false);
        write(&ledger, &format!("vesktop\t{}\n", template.display()));
        check(true, true);
        std::fs::remove_file(&template).unwrap();
        check(false, true);
    }

    #[test]
    fn availability_requires_binary_and_recipes() {
        let _lock = crate::test_support::env_lock();
        let bin = crate::test_support::TempDir::new("palette-bin");
        let _env = EnvSaved::set(&[("PATH", bin.path())]);
        let source = make_source(&["install.sh", "install-integrations.sh"]);
        let runner = |_: &str, _: &[&str]| Err("inactive".to_string());
        let status = status_for_with(source.path().to_str().unwrap(), &runner, false);
        assert!(!status.available && !status.installed, "{status:?}");
        let fake = bin.path().join("redku-palette-bridge");
        std::fs::write(&fake, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status = status_for_with(source.path().to_str().unwrap(), &runner, false);
        assert!(status.available && status.installed, "{status:?}");
        assert_eq!(status.contract, 2);
    }

    #[test]
    fn health_probe_accepts_2xx_only() {
        for (code, want) in [(200, true), (204, true), (500, false), (404, false)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let handle = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    format!("HTTP/1.1 {code} X\r\nContent-Length: 0\r\n\r\n").as_bytes(),
                );
            });
            assert_eq!(healthy_at(&addr), want, "code {code}");
            handle.join().unwrap();
        }
        // Nothing listening: unhealthy, and fast.
        assert!(!healthy_at("127.0.0.1:1"));
    }
}
