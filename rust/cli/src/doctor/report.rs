//! The shareable diagnostic report, mirroring `doctor/report.go`:
//! findings plus the system state a maintainer needs (packages,
//! services, journal errors, hardware), safe to share — no secrets.

use std::collections::HashSet;
use std::path::PathBuf;

pub(crate) const REDKU_ISSUES_URL: &str = "https://github.com/ryoku-dev/ryoku/issues";

const DIAGNOSTIC_PACKAGES: &[&str] = &[
    "redku-desktop",
    "redku",
    "redku-shell",
    "redku-hub",
    "redku-blobs",
    "quickshell",
    "qt6-base",
    "qt6-declarative",
    "qt6-wayland",
    "pipewire",
    "wireplumber",
    "nvidia-utils",
    "mesa",
    "limine",
    "snapper",
];

#[derive(Debug, Clone)]
pub(crate) struct DiagnosticService {
    pub scope: &'static str,
    pub name: &'static str,
}

/// Kernel log pattern searched across recent boots for GPU resets/hangs.
const GPU_HANG_PATTERN: &str =
    "GPU reset begin|device wedged|VRAM is lost|ring .* reset failed|NVRM: Xid|GPU HANG";

const DIAGNOSTIC_SERVICES: &[DiagnosticService] = &[
    DiagnosticService {
        scope: "--system",
        name: "NetworkManager",
    },
    DiagnosticService {
        scope: "--system",
        name: "sddm",
    },
    DiagnosticService {
        scope: "--system",
        name: "bluetooth",
    },
    DiagnosticService {
        scope: "--user",
        name: "pipewire",
    },
    DiagnosticService {
        scope: "--user",
        name: "wireplumber",
    },
    DiagnosticService {
        scope: "--user",
        name: "xdg-desktop-portal",
    },
    DiagnosticService {
        scope: "--user",
        name: "ryotunesd.socket",
    },
    DiagnosticService {
        scope: "--user",
        name: "redku-shell.service",
    },
];

pub(crate) fn report_path(override_path: &str) -> String {
    if !override_path.is_empty() {
        return override_path.to_string();
    }
    PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku")
        .join("doctor-report.txt")
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn write_report(
    override_path: &str,
    findings: &[super::Finding],
    hooks: &super::Hooks,
) -> Result<String, String> {
    let path = report_path(override_path);
    let path_obj = PathBuf::from(&path);
    if let Some(parent) = path_obj.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    std::fs::write(&path_obj, gather_report(findings, hooks)).map_err(|err| err.to_string())?;
    Ok(path)
}

/// The backend-to-package map `portal_frontends` keeps in doctor.go.
pub(crate) fn portal_frontends(backend: &str) -> Vec<String> {
    match backend {
        "hyprland" => vec!["xdg-desktop-portal-hyprland".to_string()],
        "gnome" => vec!["xdg-desktop-portal-gnome".to_string()],
        "kde" => vec!["xdg-desktop-portal-kde".to_string()],
        "wlr" => vec!["xdg-desktop-portal-wlr".to_string()],
        _ => Vec::new(),
    }
}

/// Only the package stack declared by the provider that owns the running
/// session.
fn compositor_diagnostic_packages() -> Vec<String> {
    let detected = redku_wm::detect::detect();
    if detected.name.is_empty() || !detected.live {
        return Vec::new();
    }
    let mut packages = vec![detected.name];
    if let Ok(caps) = redku_wm::Client::open().caps() {
        packages.extend(portal_frontends(&caps.portal_backend));
    }
    packages
}

fn service_active_label(
    hooks: &super::Hooks,
    init_system: &str,
    service: &DiagnosticService,
    enabled: i32,
) -> String {
    let code = (hooks.service)(&[service.scope, "is-active", service.name]);
    // Only a service runit supervises hides behind root's supervise
    // directory; one with no definition or no link really is absent.
    if init_system == "runit"
        && service.scope == "--system"
        && code == super::EXIT_ABSENT
        && enabled == super::EXIT_OK
        // SAFETY: geteuid has no preconditions.
        && unsafe { libc::geteuid() } != 0
    {
        return "unreadable without root".to_string();
    }
    host_state_label(code)
}

pub(crate) fn host_state_label(code: i32) -> String {
    match code {
        super::EXIT_OK => "yes".to_string(),
        super::EXIT_FALSE => "no".to_string(),
        super::EXIT_ABSENT => "absent".to_string(),
        super::EXIT_NOT_PROVIDED => "not provided".to_string(),
        _ => "unknown".to_string(),
    }
}

fn uncommented_config(value: &str) -> String {
    let lines: Vec<&str> = value
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .collect();
    if lines.is_empty() {
        "(none)".to_string()
    } else {
        lines.join("\n")
    }
}

/// Runs a command and returns combined output (or the error text):
/// best-effort diagnostics where a non-zero exit is still informative.
/// Mirrors `captureOut`.
pub(crate) fn capture_out(name: &str, args: &[&str]) -> String {
    match std::process::Command::new(name).args(args).output() {
        Ok(output) => {
            let mut combined = output.stdout;
            combined.extend_from_slice(&output.stderr);
            let text = String::from_utf8_lossy(&combined)
                .trim_end_matches('\n')
                .to_string();
            if text.is_empty() {
                if output.status.success() {
                    "(none)".to_string()
                } else {
                    format!("({})", crate::sys::exit_status_string(&output.status))
                }
            } else {
                text
            }
        }
        Err(err) => format!("({})", go_exec_error(name, &err)),
    }
}

fn go_exec_error(name: &str, err: &std::io::Error) -> String {
    if err.kind() == std::io::ErrorKind::NotFound && !name.contains('/') {
        format!("exec: \"{name}\": executable file not found in $PATH")
    } else {
        err.to_string()
    }
}

pub(crate) fn read_file_safe(path: &str) -> String {
    match std::fs::read_to_string(path) {
        Ok(body) => body.trim_end_matches('\n').to_string(),
        Err(err) => format!("(open {path}: {})", io_error_text(&err)),
    }
}

fn io_error_text(err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => "no such file or directory".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => err.to_string(),
    }
}

pub(crate) fn tail_lines(s: &str, n: usize) -> String {
    let trimmed = s.trim_end_matches('\n');
    let lines: Vec<&str> = trimmed.split('\n').collect();
    if lines.len() > n {
        lines[lines.len() - n..].join("\n")
    } else {
        lines.join("\n")
    }
}

// Backlight enumeration and loaded-GPU drivers, as reconciler helpers in
// Go's reconcile_hardware.go; the report reads both.
fn backlight_devices() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/class/backlight") else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

fn gpu_drivers_loaded() -> Vec<String> {
    ["amdgpu", "nvidia", "i915", "nouveau", "xe"]
        .iter()
        .filter(|m| crate::sys::exists(&format!("/sys/module/{m}")))
        .map(|m| m.to_string())
        .collect()
}

pub(crate) fn gather_report(findings: &[super::Finding], hooks: &super::Hooks) -> String {
    let mut out = String::new();
    let line = |text: String, out: &mut String| {
        out.push_str(&text);
        out.push('\n');
    };
    macro_rules! section {
        ($title:expr) => {
            line(format!("\n## {}", $title), &mut out)
        };
    }
    macro_rules! cmd {
        ($name:expr, $($arg:expr),* $(,)?) => {{
            let args: Vec<&str> = vec![$($arg),*];
            line(format!("$ {} {}", $name, args.join(" ")), &mut out);
            line(capture_out($name, &args), &mut out);
        }};
    }
    macro_rules! cmd_out {
        ($name:expr, $output:expr, $($arg:expr),* $(,)?) => {{
            let args: Vec<&str> = vec![$($arg),*];
            line(format!("$ {} {}", $name, args.join(" ")), &mut out);
            line($output, &mut out);
        }};
    }

    let (package_manager, package_err) = match (hooks.package_manager)() {
        Ok(manager) => (manager, None),
        Err(err) => (String::new(), Some(err)),
    };
    let (init_system, init_err) = match (hooks.init_system)() {
        Ok(init) => (init, None),
        Err(err) => (String::new(), Some(err)),
    };
    let systemd = init_system == "systemd";
    let state_dir = PathBuf::from(crate::sys::xdg("XDG_STATE_HOME", ".local/state"))
        .join("redku")
        .to_string_lossy()
        .into_owned();

    // The report's slow parts are independent child processes; start them
    // together so a diagnostic bundle costs the slowest probe instead of
    // the sum of all of them. Hooks stay on this thread and overlap too.
    std::thread::scope(|scope| {
        let uname = scope.spawn(|| capture_out("uname", &["-srvmo"]));
        let redku_status = scope.spawn(|| capture_out("redku", &["status"]));
        let state_dir_ls = state_dir.clone();
        let state_ls = scope.spawn(move || capture_out("ls", &["-la", &state_dir_ls]));
        let redku_shell_status = scope.spawn(|| capture_out("redku-shell", &["status"]));
        let pgrep = scope
            .spawn(|| capture_out("pgrep", &["-af", r"^(\S*/)?(quickshell|qs)([[:space:]]|$)"]));
        let lspci_k = scope.spawn(|| {
            capture_out(
                "sh",
                &[
                    "-c",
                    "lspci -k 2>/dev/null | grep -iA3 'vga\\|3d controller' || true",
                ],
            )
        });
        let journal_err = scope.spawn(move || {
            if systemd {
                capture_out("journalctl", &["-b", "-p", "err", "--no-pager"])
            } else {
                String::new()
            }
        });
        let kernel_log = scope.spawn(move || {
            if systemd {
                capture_out(
                    "sh",
                    &["-c", "journalctl -k -b --no-pager 2>/dev/null | grep -iE 'backlight|amdgpu|nvidia|i915|drm' | tail -30 || true"],
                )
            } else {
                capture_out(
                    "sh",
                    &["-c", "dmesg 2>/dev/null | grep -iE 'backlight|amdgpu|nvidia|i915|drm' | tail -30 || true"],
                )
            }
        });
        let gpu_count = scope.spawn(move || {
            if systemd {
                capture_out(
                    "sh",
                    &["-c", &format!("journalctl --no-pager --since '-14 days' -g '{GPU_HANG_PATTERN}' 2>/dev/null | grep -cE '{GPU_HANG_PATTERN}'")],
                )
            } else {
                String::new()
            }
        });
        let gpu_lines = scope.spawn(move || {
            if systemd {
                capture_out(
                    "sh",
                    &["-c", &format!("journalctl --no-pager --since '-14 days' -g '{GPU_HANG_PATTERN}' 2>/dev/null || true")],
                )
            } else {
                capture_out(
                    "sh",
                    &[
                        "-c",
                        &format!("dmesg 2>/dev/null | grep -E '{GPU_HANG_PATTERN}' || true"),
                    ],
                )
            }
        });
        let coredumps = scope.spawn(move || {
            if systemd {
                capture_out(
                    "sh",
                    &[
                        "-c",
                        "coredumpctl list --no-pager 2>/dev/null | grep -iE 'Hyprland|Xwayland|quickshell|aquamarine' | tail -10 || true",
                    ],
                )
            } else {
                String::new()
            }
        });

        line(
            redku_i18n::t("Redku diagnostic report").to_string(),
            &mut out,
        );
        line(
            redku_i18n::tf("generated: %s", &[&crate::sys::now_rfc3339_utc()]),
            &mut out,
        );
        line(
            redku_i18n::t(
                "Safe to share with the Redku maintainers: system state and recent error",
            )
            .to_string(),
            &mut out,
        );
        line(
            redku_i18n::tf(
                "logs only, no passwords or keys. Open an issue: %s",
                &[&REDKU_ISSUES_URL],
            ),
            &mut out,
        );
        line("=".repeat(70), &mut out);

        section!("doctor findings");
        for finding in findings {
            line(
                format!(
                    "  {:<5} {}: {}",
                    finding.res.status.label(),
                    finding.name,
                    finding.res.detail
                ),
                &mut out,
            );
            if !finding.res.remedy.is_empty() {
                line(format!("        fix: {}", finding.res.remedy), &mut out);
            }
        }

        section!("system");
        cmd_out!("uname", uname.join().unwrap(), "-srvmo");
        line(
            format!(
                "os-release:\n{}",
                uncommented_config(&read_file_safe("/etc/os-release"))
            ),
            &mut out,
        );

        section!("memory");
        for memory_line in
            super::memory::memory_report_lines(&super::memory::gather_memory_diagnostics(
                &init_system,
                &super::doctor_memory_paths(hooks),
            ))
        {
            line(memory_line, &mut out);
        }

        section!("redku");
        cmd_out!("redku", redku_status.join().unwrap(), "status");
        line(
            format!("state dir:\n{}", state_ls.join().unwrap()),
            &mut out,
        );
        if let Some(err) = &package_err {
            line(format!("package manager: unknown ({err})"), &mut out);
        } else {
            line(
                "package channel: none (local redku-desktop package)".to_string(),
                &mut out,
            );
            line(
                format!(
                    "[redku] repo stanza in /etc/pacman.conf: {}",
                    read_file_safe("/etc/pacman.conf").contains("[redku]")
                ),
                &mut out,
            );
        }

        if crate::sys::is_btrfs("/") {
            section!("storage (btrfs)");
            cmd!("sudo", "-n", "btrfs", "filesystem", "usage", "/");
            cmd!("sudo", "-n", "btrfs", "device", "stats", "/");
            line(
                format!("/proc/swaps:\n{}", read_file_safe("/proc/swaps")),
                &mut out,
            );
            if (hooks.snapshots)().0 && crate::sys::exists("/etc/conf.d/snapper") {
                line(
                    format!(
                        "/etc/conf.d/snapper values:\n{}",
                        uncommented_config(&read_file_safe("/etc/conf.d/snapper"))
                    ),
                    &mut out,
                );
            }
        }

        section!("packages");
        if let Some(err) = &package_err {
            line(format!("package manager: unknown ({err})"), &mut out);
        } else {
            line(format!("package manager: {package_manager}"), &mut out);
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut all_packages: Vec<String> =
            DIAGNOSTIC_PACKAGES.iter().map(|s| s.to_string()).collect();
        all_packages.extend(compositor_diagnostic_packages());
        for name in all_packages {
            if !seen.insert(name.clone()) {
                continue;
            }
            if let Some(version) = (hooks.report_package_version)(&name) {
                line(format!("{name} {version}"), &mut out);
            }
        }
        match (hooks.orphans)() {
            Err(err) => line(format!("orphans: unavailable ({err})"), &mut out),
            Ok(orphans) if orphans.is_empty() => line("orphans: (none)".to_string(), &mut out),
            Ok(orphans) => line(format!("orphans:\n{}", orphans.join("\n")), &mut out),
        }
        let mut pending: Vec<String>;
        match package_manager.as_str() {
            "xbps" => pending = (hooks.find_pending_config)("*.new-*"),
            "dnf" => {
                pending = (hooks.find_pending_config)("*.rpmnew");
                pending.extend((hooks.find_pending_config)("*.rpmsave"));
            }
            _ => pending = (hooks.find_pending_config)("*.pacnew"),
        }
        if pending.is_empty() {
            line("pending config files: (none)".to_string(), &mut out);
        } else {
            line(
                format!("pending config files:\n{}", pending.join("\n")),
                &mut out,
            );
        }
        if package_manager == "pacman" {
            line(
                format!(
                    "pacman.log (tail):\n{}",
                    tail_lines(&read_file_safe("/var/log/pacman.log"), 25)
                ),
                &mut out,
            );
        } else if package_manager == "xbps" && crate::sys::exists("/var/log/xbps.log") {
            line(
                format!(
                    "xbps.log (tail):\n{}",
                    tail_lines(&read_file_safe("/var/log/xbps.log"), 25)
                ),
                &mut out,
            );
        }

        section!("services");
        if let Some(err) = &init_err {
            line(format!("service manager: unknown ({err})"), &mut out);
        } else {
            line(format!("service manager: {init_system}"), &mut out);
            for service in DIAGNOSTIC_SERVICES {
                let enabled_code = (hooks.service)(&[service.scope, "is-enabled", service.name]);
                let active = service_active_label(hooks, &init_system, service, enabled_code);
                line(
                    format!(
                        "{} {}: active={} enabled={}",
                        service.scope.trim_start_matches("--"),
                        service.name,
                        active,
                        host_state_label(enabled_code)
                    ),
                    &mut out,
                );
            }
        }
        if init_system == "systemd" {
            line(
                format!(
                    "journal errors this boot (tail):\n{}",
                    tail_lines(&journal_err.join().unwrap(), 40)
                ),
                &mut out,
            );
        }

        section!("desktop");
        cmd_out!("redku-shell", redku_shell_status.join().unwrap(), "status");
        // The shell runs as `qs -c shell` and only the lockscreen runs as
        // `quickshell`, so a bare "quickshell" pattern reports the shell
        // missing in every bundle and matches this report's own command line
        // besides. Anchor on the executable instead, which catches both
        // spellings and nothing else.
        cmd_out!(
            "pgrep",
            pgrep.join().unwrap(),
            "-af",
            r"^(\S*/)?(quickshell|qs)([[:space:]]|$)"
        );
        for var in ["WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"] {
            line(
                format!("{var}={}", std::env::var(var).unwrap_or_default()),
                &mut out,
            );
        }
        let detected = redku_wm::detect::detect();
        line(
            format!(
                "window manager: name={} live={} source={}",
                detected.name, detected.live, detected.source
            ),
            &mut out,
        );

        section!("hardware");
        let devices = backlight_devices();
        if devices.is_empty() {
            line("backlight: (none found)".to_string(), &mut out);
        }
        for device in &devices {
            let base = format!("/sys/class/backlight/{device}");
            line(
                format!(
                    "backlight {device}: type={} max={} cur={} actual={}",
                    read_file_safe(&format!("{base}/type")),
                    read_file_safe(&format!("{base}/max_brightness")),
                    read_file_safe(&format!("{base}/brightness")),
                    read_file_safe(&format!("{base}/actual_brightness"))
                ),
                &mut out,
            );
        }
        line(
            format!("gpu drivers loaded: {}", gpu_drivers_loaded().join(", ")),
            &mut out,
        );
        cmd_out!(
            "sh",
            lspci_k.join().unwrap(),
            "-c",
            "lspci -k 2>/dev/null | grep -iA3 'vga\\|3d controller' || true"
        );
        line(
            format!("kernel cmdline: {}", read_file_safe("/proc/cmdline")),
            &mut out,
        );
        line(
            format!("kernel display log (tail):\n{}", kernel_log.join().unwrap()),
            &mut out,
        );

        section!("gpu / compositor stability");
        // The journal path searches across boots because a crash may force a
        // reboot. On runit, where there is no journal, the report records
        // the current kernel buffer instead.
        if init_system == "systemd" {
            line(
                format!(
                    "GPU resets/hangs (last 14 days): {}",
                    gpu_count.join().unwrap()
                ),
                &mut out,
            );
            line(
                format!(
                    "recent GPU reset/hang lines:\n{}",
                    tail_lines(&gpu_lines.join().unwrap(), 12)
                ),
                &mut out,
            );
            line(
                format!(
                    "compositor/session coredumps:\n{}",
                    coredumps.join().unwrap()
                ),
                &mut out,
            );
        } else {
            line(
                format!(
                    "recent GPU reset/hang lines:\n{}",
                    tail_lines(&gpu_lines.join().unwrap(), 12)
                ),
                &mut out,
            );
        }
    });

    out
}

/// Prints the shareable diagnostic bundle to stdout so a bug reporter can
/// pipe or paste it straight into an issue. Referenced by the bug issue
/// template. Mirrors `Debug`.
pub(crate) fn doctor_debug(args: &[String], hooks: &super::Hooks) -> Result<(), String> {
    for arg in args {
        if arg == "-h" || arg == "--help" {
            println!(
                "{}",
                redku_i18n::t(
                    "Usage: redku debug   # print a shareable diagnostic bundle for bug reports"
                )
            );
            return Ok(());
        }
    }
    print!(
        "{}",
        gather_report(&super::run_reconcilers(true, hooks), hooks)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn report_hooks() -> super::super::Hooks {
        super::super::Hooks {
            package_manager: Rc::new(|| Ok("pacman".to_string())),
            init_system: Rc::new(|| Ok("runit".to_string())),
            report_package_version: Rc::new(|name| Some(format!("1.0-{name}"))),
            orphans: Rc::new(|| Ok(Vec::new())),
            find_pending_config: Rc::new(|_| Vec::new()),
            service: Rc::new(|args| {
                if args.contains(&"is-active") {
                    super::super::EXIT_OK
                } else {
                    super::super::EXIT_FALSE
                }
            }),
            ..super::super::Hooks::default()
        }
    }

    #[test]
    fn gather_report_sections() {
        let hooks = report_hooks();
        let findings = vec![super::super::Finding {
            name: "snapper configuration".to_string(),
            res: super::super::warn_res("root filesystem is not btrfs").with_fix("see wiki"),
        }];
        let report = gather_report(&findings, &hooks);
        for expected in [
            "Redku diagnostic report",
            "## doctor findings",
            "warn  snapper configuration: root filesystem is not btrfs",
            "        fix: see wiki",
            "## system",
            "os-release:",
            "## memory",
            "RAM:",
            "## redku",
            "package channel: none (local redku-desktop package)",
            "## packages",
            "package manager: pacman",
            "redku-desktop 1.0-redku-desktop",
            "orphans: (none)",
            "pending config files: (none)",
            "pacman.log (tail):",
            "## services",
            "service manager: runit",
            "system NetworkManager: active=yes enabled=no",
            "## desktop",
            "window manager: name=",
            "## hardware",
            "gpu drivers loaded:",
            "## gpu / compositor stability",
        ] {
            assert!(
                report.contains(expected),
                "report missing {expected:?}:\n{report}"
            );
        }
        // runit has no journal: no journal-error tail, dmesg path instead.
        assert!(!report.contains("journal errors this boot"));
    }

    #[test]
    fn uncommented_config_cases() {
        assert_eq!(uncommented_config("# comment\n\nKEY=1\n# x\n"), "KEY=1");
        assert_eq!(uncommented_config("# only\n"), "(none)");
        assert_eq!(uncommented_config(""), "(none)");
    }

    #[test]
    fn tail_lines_cases() {
        assert_eq!(tail_lines("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail_lines("a\nb\n", 5), "a\nb");
        assert_eq!(tail_lines("", 3), "");
    }

    #[test]
    fn host_state_label_cases() {
        assert_eq!(host_state_label(super::super::EXIT_OK), "yes");
        assert_eq!(host_state_label(super::super::EXIT_FALSE), "no");
        assert_eq!(host_state_label(super::super::EXIT_ABSENT), "absent");
        assert_eq!(
            host_state_label(super::super::EXIT_NOT_PROVIDED),
            "not provided"
        );
        assert_eq!(host_state_label(99), "unknown");
    }

    #[test]
    fn report_path_cases() {
        assert_eq!(report_path("/tmp/x.txt"), "/tmp/x.txt");
        assert!(report_path("").ends_with("redku/doctor-report.txt"));
    }

    #[test]
    fn capture_out_missing_binary_reports_like_go() {
        // PATH is process-global: serialize against env-mutating tests.
        let _guard = crate::sys::testenv::env_lock();
        let out = capture_out("redku-no-such-binary-xyz", &[]);
        assert_eq!(
            out,
            "(exec: \"redku-no-such-binary-xyz\": executable file not found in $PATH)"
        );
        assert_eq!(capture_out("true", &[]), "(none)");
    }
}
