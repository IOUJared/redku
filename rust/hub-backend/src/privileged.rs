//! The one privileged path every Hub page uses: a redku-host verb run as
//! root through pkexec's polkit prompt. Output goes to stderr — stdout
//! is the page's JSON channel. Mirrors `privileged.go`.

use std::process::Command;

/// Kept for parity with Go's helper; no caller remains in-tree today.
#[allow(dead_code)]
pub fn privileged(args: &[&str]) -> Result<(), String> {
    let status = Command::new("pkexec")
        .arg("redku-host")
        .args(args)
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status()
        .map_err(|err| format!("redku-host {}: {err}", args.join(" ")))?;
    if status.success() {
        return Ok(());
    }
    if status.code() == Some(126) || status.code() == Some(127) {
        return Err("the password prompt was dismissed".to_string());
    }
    Err(format!("redku-host {}: {status}", args.join(" "),))
}

/// Runs a host verb and returns trimmed stdout; errors fold stderr in,
/// the way Go's call sites format `redku-host <verb>: <err>: <stderr>`.
pub fn host_output(args: &[&str]) -> Result<String, String> {
    let output = Command::new("redku-host")
        .args(args)
        .output()
        .map_err(|err| format!("redku-host {}: {err}", args.join(" ")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        Err(format!("redku-host {}: {}", args.join(" "), output.status))
    } else {
        Err(format!(
            "redku-host {}: {}: {stderr}",
            args.join(" "),
            output.status
        ))
    }
}

/// Captures a command's output; on failure the error folds stderr in.
pub fn run_capture(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("{program} {}: {err}", args.join(" ")))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        Err(format!("{program} {}: {}", args.join(" "), output.status))
    } else {
        Err(format!(
            "{program} {}: {}: {stderr}",
            args.join(" "),
            output.status
        ))
    }
}
