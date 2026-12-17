//! Memory diagnostics, mirroring `doctor/memory.go`: parse meminfo,
//! swaps, cgroup events and process status into the report lines the
//! diagnostic bundle and the memory-pressure reconciler share.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MEMORY_PROBE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub(crate) struct MemoryPaths {
    pub meminfo: String,
    pub swaps: String,
    pub swappiness: String,
    pub cgroup_root: String,
    pub proc_root: String,
}

pub(crate) fn production_memory_paths() -> MemoryPaths {
    MemoryPaths {
        meminfo: "/proc/meminfo".to_string(),
        swaps: "/proc/swaps".to_string(),
        swappiness: "/proc/sys/vm/swappiness".to_string(),
        cgroup_root: "/sys/fs/cgroup".to_string(),
        proc_root: "/proc".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SwapDevice {
    pub name: String,
    pub size_kib: u64,
    pub used_kib: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MemoryProcess {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    pub cmdline: String,
    pub rss_kib: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MemoryDiagnostics {
    pub systemd: bool,
    pub ram_total_kib: u64,
    pub ram_available_kib: u64,
    pub swap_total_kib: u64,
    pub swap_free_kib: u64,
    pub zram_total_kib: u64,
    pub zram_used_kib: u64,
    pub zram_devices: i32,
    pub swappiness: String,
    pub oomd: String,
    pub cgroup_found: bool,
    pub cgroup_current: u64,
    pub cgroup_peak: u64,
    pub cgroup_oom_kills: u64,
    pub processes: Vec<MemoryProcess>,
    pub kernel_oom_kills: i32,
    pub kernel_oom_known: bool,
}

pub(crate) fn parse_meminfo(raw: &str) -> HashMap<String, u64> {
    let mut values = HashMap::new();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let mut fields = value.split_whitespace();
        if let Some(first) = fields.next() {
            if let Ok(n) = first.parse::<u64>() {
                values.insert(key.trim().to_string(), n);
            }
        }
    }
    values
}

pub(crate) fn parse_swap_devices(raw: &str) -> Vec<SwapDevice> {
    let mut devices = Vec::new();
    for (index, line) in raw.lines().enumerate() {
        if index == 0 {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        if let (Ok(size), Ok(used)) = (fields[2].parse::<u64>(), fields[3].parse::<u64>()) {
            devices.push(SwapDevice {
                name: fields[0].to_string(),
                size_kib: size,
                used_kib: used,
            });
        }
    }
    devices
}

pub(crate) fn parse_memory_events(raw: &str) -> HashMap<String, u64> {
    let mut values = HashMap::new();
    for line in raw.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        if let Ok(n) = fields[1].parse::<u64>() {
            values.insert(fields[0].to_string(), n);
        }
    }
    values
}

pub(crate) fn parse_process_status(raw: &str) -> Option<MemoryProcess> {
    let mut process = MemoryProcess::default();
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        match key {
            "Name" => process.name = value.trim().to_string(),
            "Pid" => process.pid = value.trim().parse().unwrap_or(0),
            "PPid" => process.ppid = value.trim().parse().unwrap_or(0),
            "VmRSS" => {
                if let Some(first) = value.split_whitespace().next() {
                    process.rss_kib = first.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    (!process.name.is_empty()).then_some(process)
}

pub(crate) fn cgroup_processes(cgroup_dir: &Path, proc_root: &Path) -> Vec<MemoryProcess> {
    let Ok(raw) = std::fs::read_to_string(cgroup_dir.join("cgroup.procs")) else {
        return Vec::new();
    };
    let mut processes = Vec::new();
    for pid in raw.split_whitespace() {
        let Ok(pid_value) = pid.parse::<i32>() else {
            continue;
        };
        let Ok(status) = std::fs::read_to_string(proc_root.join(pid).join("status")) else {
            continue;
        };
        if let Some(mut process) = parse_process_status(&status) {
            process.pid = pid_value;
            process.cmdline =
                std::fs::read_to_string(proc_root.join(pid).join("cmdline")).unwrap_or_default();
            processes.push(process);
        }
    }
    processes.sort_by(|a, b| b.rss_kib.cmp(&a.rss_kib).then_with(|| a.name.cmp(&b.name)));
    processes
}

fn bounded_memory_command(name: &str, args: &[&str]) -> Option<String> {
    let path = crate::sys::look_path(name)?;
    let mut command = std::process::Command::new(path);
    command.args(args);
    let out =
        super::bounded_probe::run_bounded_probe(&mut command, MEMORY_PROBE_WINDOW, &|_| false);
    Some(out.trim().to_string())
}

fn shell_cgroup_path(root: &str) -> String {
    let Some(out) = bounded_memory_command(
        "systemctl",
        &[
            "--user",
            "show",
            "redku-shell.service",
            "--property=ControlGroup",
            "--value",
            "--no-pager",
        ],
    ) else {
        return String::new();
    };
    for line in out.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix('/') {
            return PathBuf::from(root)
                .join(rest)
                .to_string_lossy()
                .into_owned();
        }
    }
    String::new()
}

fn read_uint_file(path: &Path) -> (u64, bool) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (0, false);
    };
    match raw.trim().parse::<u64>() {
        Ok(value) => (value, true),
        Err(_) => (0, false),
    }
}

fn kernel_oom_kill_count() -> (i32, bool) {
    let Some(out) = bounded_memory_command(
        "journalctl",
        &[
            "-k",
            "-b",
            "--no-pager",
            "--output=cat",
            "--grep=Killed process",
        ],
    ) else {
        return (0, false);
    };
    let count = out
        .lines()
        .filter(|line| line.contains("Killed process"))
        .count();
    (count as i32, true)
}

fn systemd_oomd_state() -> String {
    let Some(out) = bounded_memory_command("systemctl", &["is-active", "systemd-oomd.service"])
    else {
        return "unknown".to_string();
    };
    let state = out.lines().next().unwrap_or("").trim();
    if state.is_empty() {
        "unknown".to_string()
    } else {
        state.to_string()
    }
}

pub(crate) fn gather_memory_diagnostics(
    init_system: &str,
    paths: &MemoryPaths,
) -> MemoryDiagnostics {
    let mut diagnostic = MemoryDiagnostics {
        systemd: init_system == "systemd",
        ..MemoryDiagnostics::default()
    };
    if let Ok(raw) = std::fs::read_to_string(&paths.meminfo) {
        let values = parse_meminfo(&raw);
        diagnostic.ram_total_kib = *values.get("MemTotal").unwrap_or(&0);
        diagnostic.ram_available_kib = *values.get("MemAvailable").unwrap_or(&0);
        diagnostic.swap_total_kib = *values.get("SwapTotal").unwrap_or(&0);
        diagnostic.swap_free_kib = *values.get("SwapFree").unwrap_or(&0);
    }
    if let Ok(raw) = std::fs::read_to_string(&paths.swaps) {
        for device in parse_swap_devices(&raw) {
            let base = Path::new(&device.name)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if base.starts_with("zram") {
                diagnostic.zram_devices += 1;
                diagnostic.zram_total_kib += device.size_kib;
                diagnostic.zram_used_kib += device.used_kib;
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string(&paths.swappiness) {
        diagnostic.swappiness = raw.trim().to_string();
    }
    if !diagnostic.systemd {
        return diagnostic;
    }

    diagnostic.oomd = systemd_oomd_state();
    let (kills, known) = kernel_oom_kill_count();
    diagnostic.kernel_oom_kills = kills;
    diagnostic.kernel_oom_known = known;
    let cgroup_dir = shell_cgroup_path(&paths.cgroup_root);
    if cgroup_dir.is_empty() {
        return diagnostic;
    }
    let cgroup_dir = PathBuf::from(&cgroup_dir);
    if std::fs::metadata(&cgroup_dir).is_err() {
        return diagnostic;
    }
    diagnostic.cgroup_found = true;
    diagnostic.cgroup_current = read_uint_file(&cgroup_dir.join("memory.current")).0;
    diagnostic.cgroup_peak = read_uint_file(&cgroup_dir.join("memory.peak")).0;
    if let Ok(raw) = std::fs::read_to_string(cgroup_dir.join("memory.events")) {
        diagnostic.cgroup_oom_kills = *parse_memory_events(&raw).get("oom_kill").unwrap_or(&0);
    }
    diagnostic.processes = cgroup_processes(&cgroup_dir, Path::new(&paths.proc_root));
    diagnostic
}

fn memory_mib(kib: u64) -> u64 {
    (kib + 512) / 1024
}

fn bytes_mib(value: u64) -> u64 {
    (value + 512 * 1024) / (1024 * 1024)
}

pub(crate) fn memory_process_list(processes: &[MemoryProcess], limit: usize) -> String {
    processes
        .iter()
        .take(limit)
        .map(|process| format!("{} {} MiB", process.name, memory_mib(process.rss_kib)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn memory_report_lines(diagnostic: &MemoryDiagnostics) -> Vec<String> {
    let mut lines = Vec::new();
    if diagnostic.ram_total_kib > 0 {
        lines.push(format!(
            "RAM: {} MiB total, {} MiB available",
            memory_mib(diagnostic.ram_total_kib),
            memory_mib(diagnostic.ram_available_kib)
        ));
    } else {
        lines.push("RAM: unavailable".to_string());
    }
    if diagnostic.swap_total_kib > 0 {
        let used = diagnostic
            .swap_total_kib
            .saturating_sub(diagnostic.swap_free_kib.min(diagnostic.swap_total_kib));
        lines.push(format!(
            "swap: {} MiB total, {} MiB used",
            memory_mib(diagnostic.swap_total_kib),
            memory_mib(used)
        ));
    } else {
        lines.push("swap: none".to_string());
    }
    if diagnostic.zram_devices > 0 {
        lines.push(format!(
            "zram: {} MiB total, {} MiB used ({} device(s))",
            memory_mib(diagnostic.zram_total_kib),
            memory_mib(diagnostic.zram_used_kib),
            diagnostic.zram_devices
        ));
    } else {
        lines.push("zram: none".to_string());
    }
    if !diagnostic.swappiness.is_empty() {
        lines.push(format!("vm.swappiness: {}", diagnostic.swappiness));
    }
    if diagnostic.systemd {
        lines.push(format!("systemd-oomd: {}", diagnostic.oomd));
        if diagnostic.cgroup_found {
            lines.push(format!(
                "redku-shell.service: {} MiB current, {} MiB peak, {} OOM kill(s)",
                bytes_mib(diagnostic.cgroup_current),
                bytes_mib(diagnostic.cgroup_peak),
                diagnostic.cgroup_oom_kills
            ));
            if !diagnostic.processes.is_empty() {
                lines.push(format!(
                    "top RSS in redku-shell.service: {}",
                    memory_process_list(&diagnostic.processes, 5)
                ));
            }
        } else {
            lines.push("redku-shell.service memory: unavailable".to_string());
        }
        if diagnostic.kernel_oom_known {
            lines.push(format!(
                "kernel OOM kills this boot: {}",
                diagnostic.kernel_oom_kills
            ));
        }
    }
    lines
}

fn looks_like_user_app(name: &str) -> bool {
    let name = name.to_lowercase();
    match name.as_str() {
        "qs" | "adb" | "cliphist" | "flock" | "bash" | "sh" | "dbus-monitor" | "redku"
        | "lspci" | "grep" => return false,
        _ => {}
    }
    !name.starts_with("redku-") && !name.starts_with("wl-") && !name.starts_with("python3")
}

fn is_shell_memory_helper(cmdline: &str) -> bool {
    let trimmed = cmdline.trim_end_matches('\0');
    let argv: Vec<&str> = trimmed.split('\0').collect();
    if argv.is_empty() || argv[0].is_empty() {
        return false;
    }
    let base = Path::new(argv[0])
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args = &argv[1..];
    match base.as_str() {
        "inotifywait" => args
            .iter()
            .any(|arg| arg.contains("redku-python") || arg.contains("redku/python")),
        "python3" | "python" => args.iter().any(|arg| {
            arg.contains("keyboard_lock_state_daemon.py")
                || arg.contains("redku-python")
                || arg.contains("/sys/class/leds/*capslock*")
        }),
        "bash" => args.iter().any(|arg| arg.contains("kb_locks.sh")),
        "cava" => args.iter().any(|arg| arg.contains("redku-cava")),
        // The daemon's wallpaper painter, run with our state config.
        "hyprpaper" => args.iter().any(|arg| arg.contains("state/hyprpaper.conf")),
        // The QML updater's pacman.log follower.
        "tail" => args.iter().any(|arg| arg.contains("/var/log/pacman.log")),
        // Transient DDC brightness probe, spawned by our own scripts.
        "ddcutil" => true,
        _ => false,
    }
}

fn in_process_tree(
    process: &MemoryProcess,
    root_pid: i32,
    processes: &HashMap<i32, MemoryProcess>,
) -> bool {
    if root_pid <= 0 || process.pid <= 0 {
        return false;
    }
    let mut current = process.clone();
    for _ in 0..=processes.len() {
        if current.pid == root_pid || current.ppid == root_pid {
            return true;
        }
        let Some(parent) = processes.get(&current.ppid) else {
            return false;
        };
        current = parent.clone();
    }
    false
}

pub(crate) fn user_apps_in_shell(
    processes: &[MemoryProcess],
    doctor_pid: i32,
) -> Vec<MemoryProcess> {
    let by_pid: HashMap<i32, MemoryProcess> = processes
        .iter()
        .map(|process| (process.pid, process.clone()))
        .collect();
    processes
        .iter()
        .filter(|process| {
            looks_like_user_app(&process.name)
                && !is_shell_memory_helper(&process.cmdline)
                && !in_process_tree(process, doctor_pid, &by_pid)
        })
        .cloned()
        .collect()
}

pub(crate) fn reconcile_memory_health(_check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let init_system = (hooks.init_system)().unwrap_or_default();
    let diagnostic = gather_memory_diagnostics(&init_system, &super::doctor_memory_paths(hooks));
    let mut problems = Vec::new();
    if diagnostic.kernel_oom_known && diagnostic.kernel_oom_kills > 0 {
        problems.push(redku_i18n::tf(
            "the kernel killed %d process(es) for memory this boot",
            &[&diagnostic.kernel_oom_kills],
        ));
    } else if diagnostic.cgroup_oom_kills > 0 {
        problems.push(redku_i18n::tf(
            "the shell service recorded %d memory kill(s)",
            &[&diagnostic.cgroup_oom_kills],
        ));
    }
    let apps = user_apps_in_shell(&diagnostic.processes, std::process::id() as i32);
    if !apps.is_empty() {
        problems.push(redku_i18n::tf(
            "user apps are still inside the shell service: %s",
            &[&memory_process_list(&apps, 5)],
        ));
    }
    if !problems.is_empty() {
        return super::warn_res(problems.join("; "));
    }
    super::note_res(memory_report_lines(&diagnostic).join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::temp_dir;

    const MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         1200000 kB
MemAvailable:    6291456 kB
Buffers:          100000 kB
Cached:          2400000 kB
SwapCached:        32768 kB
SwapTotal:      12582912 kB
SwapFree:       10485760 kB
";
    const SWAPS: &str = "\
Filename\t\t\tType\t\tSize\t\tUsed\t\tPriority
/dev/zram0                              partition\t8388608\t1048576\t100
/swap/swapfile                          file\t\t4194304\t1048576\t-2
";
    const MEMORY_EVENTS: &str = "\
low 0
high 12
max 3
oom 2
oom_kill 1
oom_group_kill 0
";

    #[test]
    fn parse_meminfo_fixture() {
        let values = parse_meminfo(MEMINFO);
        assert_eq!(values["MemTotal"], 16384000);
        assert_eq!(values["MemAvailable"], 6291456);
        assert_eq!(values["SwapTotal"], 12582912);
        assert_eq!(values["SwapFree"], 10485760);
    }

    #[test]
    fn parse_swap_devices_fixture() {
        let devices = parse_swap_devices(SWAPS);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "/dev/zram0");
        assert_eq!(devices[0].size_kib, 8388608);
        assert_eq!(devices[0].used_kib, 1048576);
    }

    #[test]
    fn parse_memory_events_fixture() {
        let values = parse_memory_events(MEMORY_EVENTS);
        assert_eq!(values["oom"], 2);
        assert_eq!(values["oom_kill"], 1);
        assert_eq!(values["high"], 12);
    }

    fn write_status(proc_root: &Path, pid: &str, name: &str, rss: u64) {
        let dir = proc_root.join(pid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("status"),
            format!("Name:\t{name}\nState:\tS (sleeping)\nVmRSS:\t {rss} kB\n"),
        )
        .unwrap();
    }

    #[test]
    fn cgroup_processes_fixture() {
        let root = temp_dir("memory-fixture");
        let cgroup = root.join("cgroup");
        let proc_root = root.join("proc");
        std::fs::create_dir_all(&cgroup).unwrap();
        std::fs::write(cgroup.join("cgroup.procs"), "101\n202\n303\n404\nmissing\n").unwrap();
        write_status(&proc_root, "101", "qs", 921600);
        write_status(&proc_root, "202", "electron", 524288);
        write_status(&proc_root, "303", "python3", 65536);
        write_status(&proc_root, "404", "redku-shell", 16384);

        let processes = cgroup_processes(&cgroup, &proc_root);
        let want = vec![
            MemoryProcess {
                pid: 101,
                name: "qs".into(),
                rss_kib: 921600,
                ..Default::default()
            },
            MemoryProcess {
                pid: 202,
                name: "electron".into(),
                rss_kib: 524288,
                ..Default::default()
            },
            MemoryProcess {
                pid: 303,
                name: "python3".into(),
                rss_kib: 65536,
                ..Default::default()
            },
            MemoryProcess {
                pid: 404,
                name: "redku-shell".into(),
                rss_kib: 16384,
                ..Default::default()
            },
        ];
        assert_eq!(processes, want);

        let apps = user_apps_in_shell(&processes, 0);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "electron");
        assert_eq!(
            memory_process_list(&processes, 2),
            "qs 900 MiB, electron 512 MiB"
        );
    }

    #[test]
    fn looks_like_user_app_table() {
        for name in [
            "qs",
            "redku-shell",
            "wl-clip-persist",
            "python3",
            "python3.13",
            "adb",
            "cliphist",
            "flock",
            "bash",
            "sh",
            "dbus-monitor",
            "redku",
            "lspci",
            "grep",
        ] {
            assert!(
                !looks_like_user_app(name),
                "{name} must not read as a user app"
            );
        }
        for name in ["cava", "inotifywait", "electron", "firefox"] {
            assert!(looks_like_user_app(name), "{name} must read as a user app");
        }
    }

    fn joined(argv: &[&str]) -> String {
        let mut out = argv.join("\0");
        out.push('\0');
        out
    }

    #[test]
    fn shell_memory_helper_matches_shell_watchers() {
        let helpers: Vec<Vec<&str>> = vec![
            vec![
                "python3",
                "-u",
                "-c",
                "# redku-python kb_locks watcher\nimport sys\n",
            ],
            vec![
                "python3",
                "-u",
                "/home/u/.config/quickshell/inir/scripts/daemon/keyboard_lock_state_daemon.py",
            ],
            vec![
                "python3",
                "-u",
                "-c",
                "import glob\nlast_caps = read_sysfs(\"/sys/class/leds/*capslock*/brightness\")\n",
            ],
            vec![
                "bash",
                "/home/u/.config/quickshell/shell/watchers/kb_locks.sh",
                "watch",
            ],
            vec![
                "inotifywait",
                "-m",
                "-e",
                "modify",
                "/home/u/.cache/redku/python/recording",
            ],
            vec!["cava", "-p", "/run/user/1000/redku-cava-101.conf"],
            vec!["hyprpaper", "-c", "/home/u/.local/state/hyprpaper.conf"],
            vec!["tail", "-n", "0", "-F", "/var/log/pacman.log"],
            vec!["ddcutil", "detect", "--brief"],
        ];
        for argv in &helpers {
            assert!(
                is_shell_memory_helper(&joined(argv)),
                "doctor misses the shell helper {:?}",
                argv[argv.len() - 1]
            );
        }
        let not_helpers: Vec<Vec<&str>> = vec![
            vec!["python3", "-m", "http.server"],
            vec!["bash", "-c", "sleep 1"],
            vec!["inotifywait", "-m", "/home/u/projects"],
            vec!["cava"],
            vec!["hyprpaper", "-c", "/home/u/.config/hypr/hyprpaper.conf"],
            vec!["tail", "-f", "/home/u/notes.log"],
        ];
        for argv in &not_helpers {
            assert!(
                !is_shell_memory_helper(&joined(argv)),
                "doctor ignores an unrelated {:?}",
                argv[argv.len() - 1]
            );
        }
    }

    fn proc(pid: i32, ppid: i32, name: &str, cmdline: &str) -> MemoryProcess {
        MemoryProcess {
            pid,
            ppid,
            name: name.to_string(),
            cmdline: cmdline.to_string(),
            rss_kib: 0,
        }
    }

    #[test]
    fn user_apps_excludes_shell_owned_cava_and_inotify() {
        let processes = vec![
            proc(
                100,
                0,
                "cava",
                "cava\0-p\0/run/user/1000/redku-cava-100.conf\0",
            ),
            proc(
                200,
                0,
                "inotifywait",
                "inotifywait\0-m\0/home/u/.cache/redku/python/recording\0",
            ),
            proc(300, 0, "cava", "cava\0"),
            proc(400, 0, "inotifywait", "inotifywait\0-m\0/home/u/projects\0"),
        ];
        assert_eq!(user_apps_in_shell(&processes, 0), processes[2..]);
    }

    #[test]
    fn user_apps_excludes_doctor_process_tree() {
        let processes = vec![
            proc(100, 10, "redku", ""),
            proc(200, 100, "electron", ""),
            proc(300, 200, "kitty", ""),
            proc(400, 10, "firefox", ""),
        ];
        assert_eq!(user_apps_in_shell(&processes, 999), processes[1..]);
        assert_eq!(user_apps_in_shell(&processes, 100), processes[3..]);
    }

    #[test]
    fn memory_report_lines_cases() {
        let diagnostic = MemoryDiagnostics {
            systemd: true,
            ram_total_kib: 16384000,
            ram_available_kib: 6291456,
            swap_total_kib: 12582912,
            swap_free_kib: 10485760,
            zram_total_kib: 8388608,
            zram_used_kib: 1048576,
            zram_devices: 1,
            swappiness: "150".to_string(),
            oomd: "active".to_string(),
            cgroup_found: true,
            cgroup_current: 1600000000,
            cgroup_peak: 12000000000,
            cgroup_oom_kills: 1,
            processes: vec![MemoryProcess {
                name: "qs".to_string(),
                rss_kib: 921600,
                ..Default::default()
            }],
            kernel_oom_kills: 2,
            kernel_oom_known: true,
        };
        let got = memory_report_lines(&diagnostic).join("\n");
        for want in [
            "RAM: 16000 MiB total, 6144 MiB available",
            "swap: 12288 MiB total, 2048 MiB used",
            "zram: 8192 MiB total, 1024 MiB used (1 device(s))",
            "vm.swappiness: 150",
            "systemd-oomd: active",
            "redku-shell.service: 1526 MiB current, 11444 MiB peak, 1 OOM kill(s)",
            "top RSS in redku-shell.service: qs 900 MiB",
            "kernel OOM kills this boot: 2",
        ] {
            assert!(got.contains(want), "memory report missing {want:?}:\n{got}");
        }
    }

    #[test]
    fn void_memory_diagnostics_skips_systemd() {
        let root = temp_dir("memory-void");
        let meminfo = root.join("meminfo");
        let swaps = root.join("swaps");
        std::fs::write(&meminfo, MEMINFO).unwrap();
        std::fs::write(&swaps, SWAPS).unwrap();
        let paths = MemoryPaths {
            meminfo: meminfo.to_string_lossy().into_owned(),
            swaps: swaps.to_string_lossy().into_owned(),
            swappiness: root.join("missing").to_string_lossy().into_owned(),
            cgroup_root: root.join("cgroup").to_string_lossy().into_owned(),
            proc_root: root.join("proc").to_string_lossy().into_owned(),
        };
        let diagnostic = gather_memory_diagnostics("runit", &paths);
        let lines = memory_report_lines(&diagnostic).join("\n");
        assert!(
            !lines.contains("systemd-oomd") && !lines.contains("redku-shell.service"),
            "Void memory report contains systemd details:\n{lines}"
        );
    }
}
