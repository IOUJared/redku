//! A wedged PipeWire stack, mirroring
//! `doctor/reconcile_audioservice.go`: a pipewire upgrade can leave
//! stale user daemons behind, and a hung USB audio device can park
//! wireplumber in kernel I/O. Fires ONLY when pipewire is actually
//! running yet wpctl cannot talk to it — the unambiguous "wedged"
//! signal. No session, or a healthy graph, is left alone.

pub(crate) fn reconcile_audio_service(check_only: bool, _hooks: &super::Hooks) -> super::RecResult {
    if crate::sys::look_path("wpctl").is_none() {
        return super::ok_res(redku_i18n::t("wpctl absent, nothing to check"));
    }
    if wpctl_responds() {
        return super::ok_res(redku_i18n::t("PipeWire is responding"));
    }
    if !pipewire_running() {
        return super::ok_res(redku_i18n::t("no PipeWire session to recover"));
    }
    // Pipewire is up but unreachable -> wedged.
    if check_only {
        return super::would_res(redku_i18n::t("PipeWire is running but not responding"))
            .with_fix("redku-restart-audio");
    }
    if crate::sys::look_path("redku-restart-audio").is_none() {
        return super::warn_res(redku_i18n::t(
            "PipeWire is wedged and redku-restart-audio is not installed",
        ))
        .with_fix("redku-restart-audio");
    }
    let _ = crate::sys::run_quiet("redku-restart-audio", &[]);
    if wpctl_responds() {
        return super::fixed_res(redku_i18n::t(
            "restarted the audio stack; PipeWire is responding again",
        ));
    }
    super::warn_res(redku_i18n::t(
        "restarted the audio services but PipeWire still is not responding",
    ))
    .with_fix("redku-restart-audio")
}

/// Whether `wpctl status` answers within the timeout. A live
/// PipeWire replies in milliseconds; a wedged one hangs until killed.
fn wpctl_responds() -> bool {
    let (_out, code, err) = crate::sys::run_out_timeout("wpctl", &["status"], 5);
    err.is_none() && code == 0
}

/// Whether this user has a pipewire process, so a headless or
/// logged-out doctor pass (no session) is not mistaken for a wedge.
fn pipewire_running() -> bool {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() }.to_string();
    std::process::Command::new("pgrep")
        .args(["-u", &uid, "-x", "pipewire"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use std::os::unix::fs::PermissionsExt as _;

    fn stub_bin(scripts: &[(&str, &str)]) -> std::path::PathBuf {
        let bin = temp_dir("audio-service-bin");
        for (name, body) in scripts {
            let path = bin.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        bin
    }

    #[test]
    fn audio_service_wedged_recovers() {
        let _lock = env_lock();
        let state = temp_dir("audio-service-state");
        let flag = state.join("restarted");
        // wpctl fails until the restart flag appears.
        let bin = stub_bin(&[
            ("wpctl", &format!("[ -f {} ]\n", flag.display())),
            ("pgrep", "exit 0\n"),
            (
                "redku-restart-audio",
                &format!("touch {}\n", flag.display()),
            ),
        ]);
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _guard = EnvGuard::set(&[("PATH", &format!("{}:{old_path}", bin.display()))]);
        let hooks = super::super::Hooks::default();

        let result = reconcile_audio_service(true, &hooks);
        assert_eq!(
            result.status,
            super::super::RecStatus::WouldFix,
            "{result:?}"
        );

        let result = reconcile_audio_service(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Fixed, "{result:?}");
        assert!(flag.exists());
    }

    #[test]
    fn audio_service_healthy_is_ok() {
        let _lock = env_lock();
        let bin = stub_bin(&[("wpctl", "exit 0\n"), ("pgrep", "exit 1\n")]);
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _guard = EnvGuard::set(&[("PATH", &format!("{}:{old_path}", bin.display()))]);
        let hooks = super::super::Hooks::default();
        let result = reconcile_audio_service(false, &hooks);
        assert_eq!(result.status, super::super::RecStatus::Ok, "{result:?}");
    }
}
