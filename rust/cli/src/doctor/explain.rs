//! `redku doctor --explain`, mirroring `doctor/explain.go`: ship the
//! diagnostic report to the user's own cloud model and print back the
//! root-cause analysis. Strictly advisory and read-only — it never runs
//! anything, so a wrong answer can only mislead, not break the box.
//! Provider, key and model are the user's; nothing leaves the box
//! without a key. Any OpenAI-compatible chat endpoint works; defaults
//! aim at Groq, OpenRouter's free models work via the env overrides.

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

const DEFAULT_AI_ENDPOINT: &str = "https://api.groq.com/openai/v1";
const DEFAULT_AI_MODEL: &str = "llama-3.3-70b-versatile";

/// Frames the system for the model, naming the compositor from the
/// detected provider so the advice fits the box actually running.
pub(crate) fn ai_system_prompt(hooks: &super::Hooks) -> String {
    let name = redku_wm::detect::detect().name;
    let comp = if name.is_empty() {
        "a Wayland compositor".to_string()
    } else {
        format!("the {name} Wayland compositor")
    };
    let manager = (hooks.package_manager)().unwrap_or_default();
    if manager == "dnf" {
        return "You are the diagnostic brain for Redku on Fedora Linux with DNF and systemd, running ".to_string()
            + &comp
            + ". Fedora uses GRUB and Redku snapshots are not available on this edition. "
            + "The `redku` CLI manages signed RPM updates and config. You are given a `redku doctor` report: "
            + "deterministic findings plus system state (packages, services, journal errors, and hardware: GPU and backlight). "
            + "Name the single most likely root cause and give the exact, safe Fedora fix, preferring precise shell commands. "
            + "When the cause is hardware, firmware, or BIOS, say so plainly: software cannot fix it, so tell the user what to change. "
            + "Never give a destructive command without a clear warning. Be brief: lead with the cause, then the fix.";
    }
    if manager == "xbps" {
        let init_system = (hooks.init_system)().unwrap_or_default();
        let init_description = if init_system == "runit" {
            "runit and Turnstile".to_string()
        } else {
            init_system.clone()
        };
        return "You are the diagnostic brain for Redku on Void Linux with XBPS, ".to_string()
            + &init_description
            + ", a btrfs root protected by snapper and limine-snapper-sync, with snapshots restored from the Limine boot menu, running "
            + &comp
            + ". The `redku` CLI manages updates and config. "
            + "You are given a `redku doctor` report: deterministic findings plus system state (packages, "
            + "services, journal errors, and hardware: GPU and backlight). Name the single most likely root "
            + "cause and give the exact, safe fix, preferring precise shell commands. When the cause is hardware, "
            + "firmware, or BIOS, say so plainly: software cannot fix it, so tell the user what to change. Never give a "
            + "destructive command without a clear warning. Be brief: lead with the cause, then the fix.";
    }
    "You are the diagnostic brain for Redku, an Arch-based Linux distro running ".to_string()
        + &comp
        + " (btrfs root with snapper; the `redku` CLI manages updates, snapshots, and "
        + "config). You are given a `redku doctor` report: deterministic findings plus system state (btrfs, "
        + "packages, services, journal errors, and hardware: GPU and backlight). Name the single most likely root "
        + "cause and give the exact, safe fix, preferring precise shell commands. When the cause is hardware, "
        + "firmware, or BIOS, say so plainly: software cannot fix it, so tell the user what to change. Never give a "
        + "destructive command without a clear warning. Be brief: lead with the cause, then the fix."
}

pub(crate) fn ai_key() -> String {
    if let Ok(key) = std::env::var("REDKU_AI_KEY") {
        let key = key.trim();
        if !key.is_empty() {
            return key.to_string();
        }
    }
    let path = PathBuf::from(crate::sys::xdg("XDG_CONFIG_HOME", ".config"))
        .join("redku")
        .join("ai-key");
    std::fs::read_to_string(path)
        .map(|body| body.trim().to_string())
        .unwrap_or_default()
}

fn env_or(key: &str, def: &str) -> String {
    if let Ok(value) = std::env::var(key) {
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    def.to_string()
}

fn explain_setup_help() -> String {
    let mut out = String::new();
    out.push('\n');
    out.push_str(&format!(
        "  {} {}\n",
        crate::sys::brand("redku doctor --explain"),
        redku_i18n::t("reasons over the report with a cloud model.")
    ));
    out.push_str(&format!(
        "  {}\n",
        crate::sys::dim("It needs a free API key (your own, opt-in: nothing is sent without it).")
    ));
    out.push('\n');
    out.push_str(&format!(
        "  {} {}\n",
        crate::sys::bold("Groq"),
        crate::sys::dim("(recommended, fast and free)")
    ));
    out.push_str(&redku_i18n::tf(
        "    1. get a key:  %s\n",
        &[&crate::sys::brand("https://console.groq.com/keys")],
    ));
    out.push_str(&format!(
        "    2. export REDKU_AI_KEY=...   {}\n",
        crate::sys::dim("or write it to ~/.config/redku/ai-key")
    ));
    out.push('\n');
    out.push_str(&format!(
        "  {} {}\n",
        crate::sys::bold("OpenRouter"),
        crate::sys::dim("(free models)")
    ));
    out.push_str(&format!(
        "    export REDKU_AI_KEY=...      {}\n",
        crate::sys::dim("from https://openrouter.ai/keys")
    ));
    out.push_str("    export REDKU_AI_URL=https://openrouter.ai/api/v1\n");
    out.push_str("    export REDKU_AI_MODEL=meta-llama/llama-3.3-70b-instruct:free\n");
    out.push('\n');
    out.push_str(&redku_i18n::tf(
        "  %s\n",
        &[&crate::sys::dim(&redku_i18n::tf(
            "Default model: %s (override with REDKU_AI_MODEL).",
            &[&DEFAULT_AI_MODEL],
        ))],
    ));
    out
}

pub(crate) fn explain_findings(
    findings: &[super::Finding],
    hooks: &super::Hooks,
) -> Result<super::DoctorOutput, String> {
    let key = ai_key();
    if key.is_empty() {
        let mut stdout = explain_setup_help();
        if let Ok(path) = super::report::write_report("", findings, hooks) {
            stdout.push_str(&redku_i18n::tf(
                "\nThe full report is at %s; you can also paste it into any assistant yourself.\n",
                &[&path],
            ));
        }
        return Ok(super::DoctorOutput {
            stdout,
            stderr: String::new(),
        });
    }
    let endpoint = env_or("REDKU_AI_URL", DEFAULT_AI_ENDPOINT);
    let model = env_or("REDKU_AI_MODEL", DEFAULT_AI_MODEL);
    let report = super::report::gather_report(findings, hooks);

    // The asking line goes straight to stderr, as Go prints it before the
    // request, so it still shows when the request then fails.
    eprint!(
        "{}",
        redku_i18n::tf(
            "\n  %s asking %s to diagnose %s\n",
            &[
                &crate::sys::brand("➜"),
                &crate::sys::bold(&model),
                &crate::sys::dim("(advisory, read-only; nothing runs)"),
            ],
        )
    );
    match ai_diagnose(&endpoint, &key, &model, &report, hooks) {
        Ok(answer) => Ok(super::DoctorOutput {
            stdout: format!("\n{}\n\n{answer}\n", crate::sys::brand("➜ AI diagnosis")),
            stderr: String::new(),
        }),
        Err(err) => {
            let path = super::report::write_report("", findings, hooks).unwrap_or_default();
            Err(redku_i18n::tf(
                "AI request failed: %v\n    The report is at %s; paste it into any assistant.",
                &[&err, &path],
            ))
        }
    }
}

#[derive(serde::Serialize)]
struct AiMessage {
    role: String,
    content: String,
}

#[derive(serde::Serialize)]
struct AiRequest {
    model: String,
    messages: Vec<AiMessage>,
}

#[derive(serde::Deserialize, Default)]
struct AiResponse {
    #[serde(default)]
    choices: Vec<AiChoice>,
    #[serde(default)]
    error: Option<AiError>,
}

#[derive(serde::Deserialize, Default)]
struct AiChoice {
    #[serde(default)]
    message: AiMessageData,
}

#[derive(serde::Deserialize, Default)]
struct AiMessageData {
    #[serde(default)]
    content: String,
}

#[derive(serde::Deserialize, Default)]
struct AiError {
    #[serde(default)]
    message: String,
}

/// POSTs the report to an OpenAI-compatible chat-completions endpoint and
/// returns the assistant's text. Plain-http endpoints (the test harness,
/// a local gateway) go through a minimal std client; https endpoints —
/// every real provider — go through curl, with Go's error mapping kept
/// where the wire allows it.
pub(crate) fn ai_diagnose(
    endpoint: &str,
    key: &str,
    model: &str,
    report: &str,
    hooks: &super::Hooks,
) -> Result<String, String> {
    let body = serde_json::to_string(&AiRequest {
        model: model.to_string(),
        messages: vec![
            AiMessage {
                role: "system".to_string(),
                content: ai_system_prompt(hooks),
            },
            AiMessage {
                role: "user".to_string(),
                content: format!("Diagnose this machine and tell me how to fix it:\n\n{report}"),
            },
        ],
    })
    .map_err(|err| err.to_string())?;
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let (status, raw) = post_json(&url, key, &body)?;
    // Go reads at most 1 MiB of the response body.
    let raw = &raw[..raw.len().min(1 << 20)];
    let parsed: AiResponse = match serde_json::from_slice(raw) {
        Ok(parsed) => parsed,
        Err(_) => {
            return Err(redku_i18n::tf("unexpected response (HTTP %d)", &[&status]));
        }
    };
    if let Some(error) = &parsed.error {
        if !error.message.is_empty() {
            return Err(error.message.clone());
        }
    }
    let answer = parsed
        .choices
        .first()
        .map(|choice| choice.message.content.trim().to_string())
        .unwrap_or_default();
    if answer.is_empty() {
        return Err(redku_i18n::tf("no answer returned (HTTP %d)", &[&status]));
    }
    Ok(answer)
}

fn post_json(url: &str, key: &str, body: &str) -> Result<(i32, Vec<u8>), String> {
    if let Some(rest) = url.strip_prefix("http://") {
        return post_http(rest, key, body);
    }
    post_https_curl(url, key, body)
}

fn post_http(rest: &str, key: &str, body: &str) -> Result<(i32, Vec<u8>), String> {
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let addr = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    };
    let mut stream = TcpStream::connect(&addr).map_err(|err| err.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(120)))
        .map_err(|err| err.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(120)))
        .map_err(|err| err.to_string())?;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|err| err.to_string())?;
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > (1 << 20) + 65536 {
                    break;
                }
            }
            Err(err) => return Err(err.to_string()),
        }
    }
    let split =
        find_header_end(&raw).ok_or_else(|| " malformed HTTP response".trim().to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status: i32 = head
        .split_whitespace()
        .nth(1)
        .and_then(|token| token.parse().ok())
        .unwrap_or(0);
    let mut payload = raw[split..].to_vec();
    if head.to_lowercase().contains("transfer-encoding: chunked") {
        payload = decode_chunked(&payload);
    }
    Ok((status, payload))
}

fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn decode_chunked(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = payload;
    while let Some(newline) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_text = String::from_utf8_lossy(&rest[..newline]).trim().to_string();
        let Ok(size) = usize::from_str_radix(size_text.split(';').next().unwrap_or(""), 16) else {
            break;
        };
        let start = newline + 2;
        if size == 0 || start + size > rest.len() {
            break;
        }
        out.extend_from_slice(&rest[start..start + size]);
        rest = &rest[(start + size).min(rest.len())..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    out
}

fn post_https_curl(url: &str, key: &str, body: &str) -> Result<(i32, Vec<u8>), String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("curl")
        .args([
            "-sS",
            "--max-time",
            "120",
            "-w",
            "\n%{http_code}",
            "-H",
            "Content-Type: application/json",
            "-H",
            &format!("Authorization: Bearer {key}"),
            "--data-binary",
            "@-",
            url,
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| err.to_string())?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(body.as_bytes());
    }
    let output = child.wait_with_output().map_err(|err| err.to_string())?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if text.is_empty() {
            crate::sys::exit_status_string(&output.status)
        } else {
            text
        });
    }
    let text = output.stdout;
    let Some(newline) = text.iter().rposition(|byte| *byte == b'\n') else {
        return Err("unexpected response (HTTP 0)".to_string());
    };
    let status: i32 = String::from_utf8_lossy(&text[newline + 1..])
        .trim()
        .parse()
        .unwrap_or(0);
    Ok((status, text[..newline].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, EnvGuard};
    use std::rc::Rc;

    fn hooks_for(manager: &str, init: &str) -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new({
                let manager = manager.to_string();
                move || Ok(manager.clone())
            }),
            init_system: Rc::new({
                let init = init.to_string();
                move || Ok(init.clone())
            }),
            ..super::super::Hooks::default()
        }
    }

    struct Captured {
        auth: String,
        path: String,
        model: String,
        first_role: String,
    }

    fn serve_once(
        status: i32,
        body: &str,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Option<Captured>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<std::sync::Mutex<Option<Captured>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let captured_writer = captured.clone();
        let body_owned = body.to_string();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut raw: Vec<u8> = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read until the declared content length has arrived.
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        raw.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&raw);
                        if let Some(split) = text.find("\r\n\r\n") {
                            let len = text[..split]
                                .lines()
                                .find_map(|line| {
                                    line.to_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if raw.len() >= split + 4 + len {
                                break;
                            }
                        }
                    }
                }
            }
            let text = String::from_utf8_lossy(&raw).into_owned();
            let mut lines = text.lines();
            let request_line = lines.next().unwrap_or_default();
            let path = request_line
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_string();
            let mut auth = String::new();
            let mut parsed_model = String::new();
            let mut first_role = String::new();
            for line in &mut lines {
                if line.is_empty() {
                    break;
                }
                if line.to_lowercase().starts_with("authorization:") {
                    auth = line
                        .split_once(':')
                        .map(|(_, value)| value.trim().to_string())
                        .unwrap_or_default();
                }
            }
            if let Some(split) = text.find("\r\n\r\n") {
                if let Ok(request) = serde_json::from_str::<serde_json::Value>(&text[split + 4..]) {
                    parsed_model = request["model"].as_str().unwrap_or_default().to_string();
                    first_role = request["messages"][0]["role"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                }
            }
            *captured_writer.lock().unwrap() = Some(Captured {
                auth,
                path,
                model: parsed_model,
                first_role,
            });
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body_owned.len(),
                body_owned
            );
            let _ = stream.write_all(response.as_bytes());
        });
        (format!("http://{addr}"), captured)
    }

    #[test]
    fn ai_diagnose_round_trip() {
        let (url, captured) = serve_once(
            200,
            "{\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"Root cause: swap in @. Fix: redku doctor.\"}}]}",
        );
        let hooks = hooks_for("pacman", "systemd");
        let out = ai_diagnose(&url, "test-key", "test-model", "the report", &hooks).unwrap();
        assert_eq!(out, "Root cause: swap in @. Fix: redku doctor.");
        let captured = captured.lock().unwrap();
        let captured = captured.as_ref().expect("server saw the request");
        assert_eq!(captured.auth, "Bearer test-key");
        assert_eq!(captured.path, "/chat/completions");
        assert_eq!(captured.model, "test-model");
        assert_eq!(captured.first_role, "system");
    }

    #[test]
    fn ai_diagnose_api_error() {
        let (url, _captured) = serve_once(401, "{\"error\":{\"message\":\"Invalid API Key\"}}");
        let hooks = hooks_for("pacman", "systemd");
        let err = ai_diagnose(&url, "bad", "m", "r", &hooks).unwrap_err();
        assert!(err.contains("Invalid API Key"), "got {err:?}");
    }

    #[test]
    fn ai_system_prompt_matches_host() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[]);
        let comp_name = redku_wm::detect::detect().name;
        let comp = if comp_name.is_empty() {
            "a Wayland compositor".to_string()
        } else {
            format!("the {comp_name} Wayland compositor")
        };

        let hooks = hooks_for("pacman", "systemd");
        let want = format!(
            "You are the diagnostic brain for Redku, an Arch-based Linux distro running {comp} (btrfs root with snapper; the `redku` CLI manages updates, snapshots, and config). You are given a `redku doctor` report: deterministic findings plus system state (btrfs, packages, services, journal errors, and hardware: GPU and backlight). Name the single most likely root cause and give the exact, safe fix, preferring precise shell commands. When the cause is hardware, firmware, or BIOS, say so plainly: software cannot fix it, so tell the user what to change. Never give a destructive command without a clear warning. Be brief: lead with the cause, then the fix."
        );
        assert_eq!(ai_system_prompt(&hooks), want);

        let hooks = hooks_for("xbps", "runit");
        let got = ai_system_prompt(&hooks);
        for expected in [
            "Void Linux with XBPS, runit and Turnstile",
            "btrfs root protected by snapper and limine-snapper-sync",
            "snapshots restored from the Limine boot menu",
        ] {
            assert!(
                got.contains(expected),
                "Void prompt does not mention {expected:?}: {got}"
            );
        }
        assert!(!got.contains("Arch-based") && !got.contains("no snapshot integration"));

        let hooks = hooks_for("dnf", "systemd");
        let got = ai_system_prompt(&hooks);
        for expected in [
            "Fedora Linux with DNF and systemd",
            "Fedora uses GRUB",
            "Redku snapshots are not available",
        ] {
            assert!(
                got.contains(expected),
                "Fedora prompt does not mention {expected:?}: {got}"
            );
        }
        for wrong in ["Arch-based", "XBPS", "Limine"] {
            assert!(
                !got.contains(wrong),
                "Fedora prompt describes the wrong host stack: {got}"
            );
        }
    }

    #[test]
    fn ai_key_from_env() {
        let _lock = env_lock();
        let _guard = EnvGuard::set(&[("REDKU_AI_KEY", "  sk-xyz  ")]);
        assert_eq!(ai_key(), "sk-xyz");
    }

    #[test]
    fn env_or_default_cases() {
        let _lock = env_lock();
        let empty = EnvGuard::set(&[("REDKU_AI_URL", "")]);
        assert_eq!(
            env_or("REDKU_AI_URL", DEFAULT_AI_ENDPOINT),
            DEFAULT_AI_ENDPOINT
        );
        drop(empty);
        let _set = EnvGuard::set(&[("REDKU_AI_URL", "https://openrouter.ai/api/v1")]);
        assert_eq!(
            env_or("REDKU_AI_URL", DEFAULT_AI_ENDPOINT),
            "https://openrouter.ai/api/v1"
        );
    }
}
