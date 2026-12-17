//! The quickshell runtime, mirroring
//! `doctor/reconcile_quickshell.go`: Quickshell links Qt's private
//! API, which breaks across Qt minor releases. An AUR build
//! (quickshell-git) satisfies the dependency through provides, so
//! the next Qt update turns every Redku surface into a black
//! screen; even a repository package can lag behind a Qt update
//! and pass --version while its surfaces fail to render. A locally
//! built stale QML module breaks the same way and is moved aside.

use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const QT_CORE_LIB: &str = "/usr/lib/libQt6Core.so.6";
const MINIMUM_QUICKSHELL: [i32; 3] = [0, 3, 0];

pub(crate) fn reconcile_quickshell(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let bin = match crate::sys::look_path("qs") {
        Some(found) => found,
        None => {
            if crate::sys::look_path("quickshell").is_none() {
                return super::warn_res(redku_i18n::t(
                    "quickshell is not installed, so no Redku surface can render",
                ))
                .with_fix((hooks.install_advice)(&["quickshell".to_string()]));
            }
            "quickshell".to_string()
        }
    };

    let (out, run_err) = quickshell_probe(&bin, "--version");
    let owner = pkg_owning(hooks, &bin);
    let foreign = !owner.is_empty() && pkg_is_foreign(hooks, &owner);

    if run_err.is_none() {
        if let Some(version) = quickshell_too_old(&out) {
            return super::warn_res(redku_i18n::tf(
                "quickshell %s is too old for Redku; version %s or newer is required",
                &[&version, &"0.3.0"],
            ))
            .with_fix(quickshell_upgrade_advice(hooks));
        }
        // Older releases reject the flag. A nonzero exit alone proves
        // nothing: only the built-against-Qt wording is a mismatch.
        let (compat, compat_err) = quickshell_probe(&bin, "--private-check-compat");
        if compat_err.is_some() && compat.contains("was built against Qt") {
            if foreign {
                return super::note_res(redku_i18n::tf(
                    "quickshell from %s was built against a different Qt version",
                    &[&owner],
                ))
                .with_fix(redku_i18n::t(
                    "rebuild the package against the installed Qt, then run `redku reload`",
                ));
            }
            return super::note_res(redku_i18n::t(
                "quickshell was built against a different Qt version and may crash",
            ))
            .with_fix(redku_i18n::t(
                "install the matching quickshell update when available, then run `redku reload`",
            ));
        }
        if foreign && qt_newer_than(&bin) {
            return super::note_res(redku_i18n::tf(
                "quickshell comes from %s, built before the installed Qt; a Qt update can stop it loading",
                &[&owner],
            ))
            .with_fix(redku_i18n::t(
                "rebuild the package against the installed Qt, then run `redku reload`",
            ));
        }
        if foreign {
            return super::note_res(redku_i18n::tf(
                "quickshell comes from %s; an AUR build has to be rebuilt on every Qt update",
                &[&owner],
            ));
        }
        return super::ok_res(redku_i18n::t("quickshell runs"));
    }

    let reason = loader_failure(&out);
    if reason.is_empty() {
        return super::warn_res(redku_i18n::tf(
            "quickshell will not start: %s",
            &[&first_line(&out)],
        ))
        .with_fix(redku_i18n::t("run `qs --version` to see the error in full"));
    }

    // A QML module built locally breaks the same way, and that one
    // is ours to move.
    if let Some(module) = stale_qml_module(&out) {
        if check_only {
            return super::would_res(redku_i18n::tf(
                "the QML module %s was built against another Qt and stops the desktop loading",
                &[&base_name(&module)],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor moves it aside; `redku deploy` rebuilds it against this Qt",
            ));
        }
        let stale = format!("{module}.stale");
        if let Err(err) = std::fs::rename(&module, &stale) {
            return super::fail_res(redku_i18n::tf(
                "could not move the stale QML module %s aside: %v",
                &[&module, &err],
            ))
            .with_fix(redku_i18n::t("delete it by hand, then run `redku deploy`"));
        }
        return super::fixed_res(redku_i18n::tf(
            "moved the stale QML module %s aside; `redku deploy` rebuilds it",
            &[&base_name(&module)],
        ));
    }

    if !foreign {
        let mut fix = redku_i18n::t(
            "update the system packages so the renderer and Qt come from the same update",
        )
        .to_string();
        if super::dnf_host(hooks) {
            fix = redku_i18n::tf("sudo %s upgrade --refresh", &[&super::dnf_command()]);
        } else if super::has_pacman(hooks) {
            fix =
                redku_i18n::t("sudo pacman -Syu (the renderer and Qt are from different updates)")
                    .to_string();
        }
        return super::warn_res(redku_i18n::tf("quickshell will not start: %s", &[&reason]))
            .with_fix(fix);
    }
    if check_only {
        return super::would_res(redku_i18n::tf(
            "quickshell (%s) was built against another Qt and will not start: %s",
            &[&owner, &reason],
        ))
        .with_fix(redku_i18n::t("redku doctor installs the repository build"));
    }
    if let Err(err) = (hooks.quickshell_install)() {
        return super::fail_res(redku_i18n::tf(
            "could not replace %s with the repository quickshell: %v",
            &[&owner, &err],
        ))
        .with_fix(redku_i18n::tf(
            "%s, then restart the shell",
            &[&(hooks.install_advice)(&["quickshell".to_string()])],
        ));
    }
    if quickshell_probe(&bin, "--version").1.is_some() {
        return super::fail_res(redku_i18n::t(
            "quickshell still will not start after taking the repository build",
        ))
        .with_fix(redku_i18n::t(
            "update system packages, then log out and back in",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "replaced %s with the repository quickshell; restart the shell to get the desktop back",
        &[&owner],
    ))
}

fn base_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// The parsed release version when it is below the minimum.
pub(crate) fn quickshell_too_old(out: &str) -> Option<String> {
    let (version, parts) = parse_quickshell_version(out)?;
    for (index, part) in parts.iter().enumerate() {
        if *part != MINIMUM_QUICKSHELL[index] {
            return (*part < MINIMUM_QUICKSHELL[index]).then_some(version);
        }
    }
    None
}

fn parse_quickshell_version(out: &str) -> Option<(String, [i32; 3])> {
    // (?i)\bquickshell(?:\s+version)?[\s:/-]*v?(\d+)\.(\d+)\.(\d+)
    let lower = out.to_lowercase();
    let start = lower.find("quickshell")?;
    let rest = &lower[start + "quickshell".len()..];
    // Skip an optional "version" then separators, then an optional v.
    let mut rest = rest.trim_start();
    if let Some(after) = rest.strip_prefix("version") {
        rest = after;
    }
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '/' | '-'));
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    let mut numbers = [0i32; 3];
    let mut version = String::new();
    let mut remaining = rest;
    for (index, slot) in numbers.iter_mut().enumerate() {
        let digits: String = remaining
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            return None;
        }
        *slot = digits.parse().ok()?;
        version.push_str(&digits);
        remaining = &remaining[digits.len()..];
        if index < 2 {
            if !remaining.starts_with('.') {
                return None;
            }
            remaining = &remaining[1..];
            version.push('.');
        }
    }
    Some((version, numbers))
}

fn quickshell_upgrade_advice(hooks: &super::Hooks) -> String {
    match (hooks.package_manager)() {
        Ok(manager) if manager == "dnf" => redku_i18n::tf(
            "sudo %s upgrade -y --refresh quickshell",
            &[&super::dnf_command()],
        ),
        Ok(manager) if manager == "xbps" => {
            redku_i18n::t("sudo xbps-install -Su quickshell").to_string()
        }
        _ => redku_i18n::t("sudo pacman -Syu quickshell").to_string(),
    }
}

/// Running it is the only honest test: the break is a link failure,
/// invisible to any version compare. Combined output, killed after
/// 15s.
fn quickshell_probe(bin: &str, arg: &str) -> (String, Option<String>) {
    let mut command = std::process::Command::new(bin);
    command
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return (String::new(), Some(err.to_string())),
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    for pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut pipe = pipe;
            let mut buf = [0u8; 4096];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    drop(tx);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut out: Vec<u8> = Vec::new();
    let mut status_err: Option<String> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(chunk) => out.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    status_err = Some("timed out after 15s".to_string());
                    break;
                }
                if let Ok(Some(status)) = child.try_wait() {
                    // Drain whatever is left, briefly.
                    while let Ok(chunk) = rx.recv_timeout(Duration::from_millis(100)) {
                        out.extend_from_slice(&chunk);
                    }
                    if !status.success() {
                        status_err = Some(crate::sys::exit_status_string(&status));
                    }
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                match child.wait() {
                    Ok(status) if status.success() => {}
                    Ok(status) => {
                        status_err = Some(crate::sys::exit_status_string(&status));
                    }
                    Err(err) => status_err = Some(err.to_string()),
                }
                break;
            }
        }
    }
    let _ = child.wait();
    (String::from_utf8_lossy(&out).into_owned(), status_err)
}

pub(crate) fn loader_failure(out: &str) -> String {
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("symbol lookup error")
            || trimmed.contains("undefined symbol")
            || trimmed.contains("cannot open shared object")
            || trimmed.contains("Qt_6_PRIVATE_API")
        {
            return trimmed.to_string();
        }
    }
    String::new()
}

/// Only modules under the user's own import path: a system one
/// belongs to a package and is not ours to move.
pub(crate) fn stale_qml_module(out: &str) -> Option<String> {
    let home = super::paths::home_dir();
    if home.is_empty() {
        return None;
    }
    let root = PathBuf::from(&home).join(".local/lib");
    let root_text = root.to_string_lossy().into_owned();
    for field in out.split([' ', '\n', '\t', ':', '"', '\'']) {
        if !field.starts_with(&root_text) || !field.ends_with(".so") {
            continue;
        }
        if crate::sys::exists(field) {
            return Some(field.to_string());
        }
    }
    None
}

fn pkg_owning(hooks: &super::Hooks, bin: &str) -> String {
    let Some(path) = crate::sys::look_path(bin) else {
        return String::new();
    };
    (hooks.package_owner)(&path).trim().to_string()
}

fn pkg_is_foreign(hooks: &super::Hooks, name: &str) -> bool {
    if !super::has_pacman(hooks) {
        return false;
    }
    let Ok(out) = crate::sys::run_out("pacman", &["-Qmq"]) else {
        return false;
    };
    out.lines().any(|line| line.trim() == name)
}

/// File times, not versions: an AUR package records no Qt it was
/// compiled with.
fn qt_newer_than(bin: &str) -> bool {
    let Some(path) = crate::sys::look_path(bin) else {
        return false;
    };
    let (Ok(bin_info), Ok(qt_info)) = (std::fs::metadata(&path), std::fs::metadata(QT_CORE_LIB))
    else {
        return false;
    };
    let (Ok(bin_time), Ok(qt_time)) = (bin_info.modified(), qt_info.modified()) else {
        return false;
    };
    qt_time > bin_time
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quickshell_too_old_cases() {
        assert_eq!(
            quickshell_too_old("quickshell 0.2.1"),
            Some("0.2.1".to_string())
        );
        assert_eq!(quickshell_too_old("quickshell 0.3.0"), None);
        assert_eq!(quickshell_too_old("quickshell version v0.4.2"), None);
        assert_eq!(
            quickshell_too_old("Quickshell: 0.2.9"),
            Some("0.2.9".to_string())
        );
        assert_eq!(quickshell_too_old("no version here"), None);
        assert_eq!(quickshell_too_old("quickshell"), None);
    }

    #[test]
    fn pkg_owning_resolves_relative_paths_from_empty_or_relative_path_components() {
        use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
        use std::os::unix::fs::PermissionsExt as _;

        let _env = env_lock();
        let base = temp_dir("quickshell-pkg-owning");
        let local = base.join("local");
        let pkg = local.join("quickshell-synth-1-1");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        let cwd_dir = base.join("cwd");
        std::fs::create_dir_all(cwd_dir.join("relbin")).unwrap();
        let write_exec = |path: &std::path::Path| {
            std::fs::write(path, "").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exec(&cwd_dir.join("qs"));
        write_exec(&cwd_dir.join("relbin").join("qs"));
        let cwd_rel = cwd_dir
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        std::fs::write(
            pkg.join("desc"),
            "%NAME%\nquickshell-synth\n\n%VERSION%\n1-1\n\n%REASON%\n0\n",
        )
        .unwrap();
        std::fs::write(
            pkg.join("files"),
            format!("%FILES%\n{cwd_rel}/qs\n{cwd_rel}/relbin/qs\n"),
        )
        .unwrap();

        let hooks = super::super::Hooks::with_pacman_db_configured(&local, |_| {});
        let _cwd = super::super::ScopedCwd::set(&cwd_dir);
        {
            // Empty PATH component means CWD; look_path returns "./qs".
            let _path = EnvGuard::set(&[("PATH", ":")]);
            assert_eq!(pkg_owning(&hooks, "qs"), "quickshell-synth");
        }
        {
            // Relative PATH component; look_path returns "relbin/qs".
            let _path = EnvGuard::set(&[("PATH", "relbin")]);
            assert_eq!(pkg_owning(&hooks, "qs"), "quickshell-synth");
        }
    }

    #[test]
    fn quickshell_checks_private_qt_compatibility() {
        use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
        use std::os::unix::fs::PermissionsExt as _;

        let _lock = env_lock();
        let bin = temp_dir("quickshell-compat-bin");
        let write_exec = |name: &str, body: &str| {
            let path = bin.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_exec(
            "pacman",
            "#!/bin/sh\nif [ \"$1\" = \"-Qmq\" ]; then echo other-pkg; fi\n",
        );
        let hooks = super::super::Hooks {
            package_manager: std::rc::Rc::new(|| Ok("pacman".to_string())),
            package_owner: std::rc::Rc::new(|_| "quickshell".to_string()),
            quickshell_install: std::rc::Rc::new(|| Ok(())),
            ..super::super::Hooks::default()
        };

        // (compat script tail, want Note?)
        let cases: [(&str, bool); 3] = [
            (
                "echo 'COMPATIBILITY WARNING: Quickshell was built against Qt 6.12.0 but the system has updated to Qt 6.12.1' >&2; exit 1",
                true,
            ),
            ("exit 0", false),
            ("echo 'unknown option --private-check-compat' >&2; exit 1", false),
        ];
        for (tail, want_note) in cases {
            write_exec(
                "qs",
                &format!(
                    "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Quickshell 0.3.2'; exit 0; fi\n{tail}\n"
                ),
            );
            let _path = EnvGuard::set(&[("PATH", &bin.to_string_lossy())]);
            for check_only in [true, false] {
                let result = reconcile_quickshell(check_only, &hooks);
                if want_note {
                    assert_eq!(
                        result.status,
                        super::super::RecStatus::Note,
                        "tail={tail} check_only={check_only}: {result:?}"
                    );
                    assert!(result.detail.contains("Qt"), "{result:?}");
                    assert!(!result.remedy.is_empty(), "{result:?}");
                } else {
                    assert_eq!(
                        result.status,
                        super::super::RecStatus::Ok,
                        "tail={tail} check_only={check_only}: {result:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn loader_failure_cases() {
        assert_eq!(
            loader_failure("qs: undefined symbol: _ZN7QObject\n"),
            "qs: undefined symbol: _ZN7QObject"
        );
        assert!(loader_failure("symbol lookup error\n").contains("symbol lookup"));
        assert_eq!(
            loader_failure("Qt_6_PRIVATE_API mismatch\n"),
            "Qt_6_PRIVATE_API mismatch"
        );
        assert_eq!(loader_failure("all good\n"), "");
        assert_eq!(loader_failure(""), "");
    }
}
