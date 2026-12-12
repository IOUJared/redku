//! The recovery hand-off, mirroring `cli/recovery.go`: prefer
//! the copy in a local checkout, otherwise fetch the canonical
//! one. The script does the real work and does not lean on this
//! binary, so it still recovers when the build is broken.

use std::path::PathBuf;

/// Where the recovery script lives on the channel.
const RECOVERY_URL: &str =
    "https://raw.githubusercontent.com/ryoku-dev/ryoku/main/bin/ryoku-recovery";

pub fn run(args: &[String]) -> Result<(), String> {
    if let Some(repo) = crate::sys::resolve_repo() {
        let script = PathBuf::from(repo).join("bin/ryoku-recovery");
        if crate::sys::exists(&script.to_string_lossy()) {
            let script_str = script.to_string_lossy().into_owned();
            let mut argv: Vec<&str> = vec![&script_str];
            argv.extend(args.iter().map(String::as_str));
            return crate::sys::run("bash", &argv);
        }
    }

    if !crate::sys::has("curl") {
        return Err(redku_i18n::tf(
            "no local recovery script and curl is missing; run it by hand:\n  curl -fsSL %s | bash",
            &[&RECOVERY_URL],
        ));
    }
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let tmp = std::env::temp_dir().join(format!(
        "redku-recovery-{}-{}.sh",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&tmp, b"").map_err(|err| err.to_string())?;
    let result = (|| -> Result<(), String> {
        crate::sys::run(
            "curl",
            &["-fsSL", RECOVERY_URL, "-o", &tmp.to_string_lossy()],
        )
        .map_err(|err| {
            redku_i18n::tf("fetch recovery script from %s: %v", &[&RECOVERY_URL, &err])
        })?;
        let tmp_str = tmp.to_string_lossy().into_owned();
        let mut argv: Vec<&str> = vec![&tmp_str];
        argv.extend(args.iter().map(String::as_str));
        crate::sys::run("bash", &argv)
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_runs_local_script() {
        let _lock = crate::sys::testenv::env_lock();
        let repo = crate::sys::testenv::temp_dir("recovery-repo");
        let status = std::process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "init"])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git init");
        assert!(status.success());
        let marker = repo.join("ran");
        let script = repo.join("bin/ryoku-recovery");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        let quoted = format!("'{}'", marker.to_string_lossy());
        std::fs::write(
            &script,
            format!("#!/bin/sh\nprintf '%s' \"$1\" > {quoted}\n"),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _guard = crate::sys::testenv::EnvGuard::set(&[("REDKU_REPO", &repo.to_string_lossy())]);
        run(&["--ping".to_string()]).unwrap();
        let got = std::fs::read_to_string(&marker).expect("local recovery script did not run");
        assert_eq!(got.trim(), "--ping");
    }
}
