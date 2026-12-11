//! Compositor-switch package reclaim: what removing the outgoing
//! compositor's packages would actually free. Package lists are the
//! providers' own (caps); a package the incoming compositor also declares
//! stays, and a package another installed package still needs is kept —
//! on pacman/XBPS from the native manager's dry-run answer, on DNF from
//! the RPM provides/requires graph. Mirrors `ryoku/wm/reclaim.go`.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::{Client, WmError};

/// The removal set for leaving `outgoing` to run `incoming`. `targets` are
/// the declared packages named; `packages` is the full transaction.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReclaimSet {
    pub outgoing: String,
    pub incoming: String,
    pub targets: Vec<String>,
    pub packages: Vec<String>,
    pub count: i64,
    pub size: i64,
    pub removable: bool,
}

pub type RemovalPlanResult = Result<(Vec<String>, Vec<String>), String>;

/// Computes the removal set for leaving `outgoing` to run `incoming`.
pub fn reclaim(outgoing: &str, incoming: &str) -> Result<ReclaimSet, WmError> {
    reclaim_with(
        outgoing,
        incoming,
        &|name| Client::open_named(name).caps().map(|caps| caps.packages),
        &host_package_installed,
        &host_removal_once,
        &host_installed_sizes,
    )
}

fn reclaim_with(
    outgoing: &str,
    incoming: &str,
    provider_packages: &dyn Fn(&str) -> Result<Vec<String>, WmError>,
    installed: &dyn Fn(&str) -> bool,
    removal_once: &dyn Fn(&[String]) -> RemovalPlanResult,
    installed_sizes: &dyn Fn(&[String]) -> Result<i64, String>,
) -> Result<ReclaimSet, WmError> {
    let mut rs = ReclaimSet {
        outgoing: outgoing.to_string(),
        incoming: incoming.to_string(),
        targets: Vec::new(),
        packages: Vec::new(),
        ..ReclaimSet::default()
    };
    let out = provider_packages(outgoing)?;
    // The incoming provider may not be installed yet; its list is read
    // best-effort to spare a shared satellite from removal.
    let incoming_packages = provider_packages(incoming).unwrap_or_default();
    let targets = reclaim_targets(&out, &incoming_packages, installed);
    rs.targets = targets;
    if rs.targets.is_empty() {
        return Ok(rs);
    }
    let (set, kept) = removal_set(&rs.targets, removal_once).map_err(WmError::Provider)?;
    rs.targets = kept;
    if set.is_empty() {
        return Ok(rs);
    }
    rs.size = installed_sizes(&set).map_err(WmError::Provider)?;
    rs.count = set.len() as i64;
    rs.packages = set;
    rs.removable = true;
    Ok(rs)
}

/// Pure target selection: outgoing declarations that are installed, minus
/// any the incoming provider also declares, in declaration order.
fn reclaim_targets(
    outgoing: &[String],
    incoming: &[String],
    installed: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let shared: HashSet<&str> = incoming.iter().map(String::as_str).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for package in outgoing {
        if package.is_empty()
            || seen.contains(package.as_str())
            || shared.contains(package.as_str())
            || !installed(package)
        {
            continue;
        }
        seen.insert(package.as_str());
        out.push(package.clone());
    }
    out
}

/// Drives one manager plan to a stable set: a refused target is dropped
/// and the plan asked again. Returns the removed set (sorted) and the
/// named targets that survived the drops.
fn removal_set(
    targets: &[String],
    plan: &dyn Fn(&[String]) -> RemovalPlanResult,
) -> RemovalPlanResult {
    let mut current: Vec<String> = targets.to_vec();
    while !current.is_empty() {
        let (mut set, blocked) = plan(&current)?;
        if blocked.is_empty() {
            set.sort();
            return Ok((set, current));
        }
        current = drop_names(&current, &blocked);
    }
    Ok((Vec::new(), Vec::new()))
}

fn drop_names(cur: &[String], rm: &[String]) -> Vec<String> {
    let gone: HashSet<&str> = rm.iter().map(String::as_str).collect();
    cur.iter()
        .filter(|name| !gone.contains(name.as_str()))
        .cloned()
        .collect()
}

fn difference(a: &[String], b: &[String]) -> Vec<String> {
    let have: HashSet<&str> = b.iter().map(String::as_str).collect();
    let mut out: Vec<String> = a
        .iter()
        .filter(|name| !have.contains(name.as_str()))
        .cloned()
        .collect();
    out.sort();
    out
}

/// Refuses a removal whose live plan differs from the reviewed set. Run
/// immediately before the destructive removal.
pub fn verify_removal(rs: &ReclaimSet) -> Result<(), WmError> {
    verify_removal_with(rs, &host_removal_once, &removal_planner_name())
}

fn verify_removal_with(
    rs: &ReclaimSet,
    removal_once: &dyn Fn(&[String]) -> RemovalPlanResult,
    planner: &str,
) -> Result<(), WmError> {
    if !rs.removable {
        return Ok(());
    }
    let refuse =
        |detail: String| WmError::Provider(format!("refusing to remove {}: {detail}", rs.outgoing));
    let (set, blocked) = removal_once(&rs.targets)
        .map_err(|err| refuse(format!("{planner} could not plan the removal: {err}")))?;
    if !blocked.is_empty() {
        return Err(refuse(format!(
            "{} is now required by another package",
            blocked.join(" ")
        )));
    }
    let extra = difference(&set, &rs.packages);
    if !extra.is_empty() {
        return Err(refuse(format!(
            "{planner} would also remove {}, outside the reviewed set",
            extra.join(" ")
        )));
    }
    let missing = difference(&rs.packages, &set);
    if !missing.is_empty() {
        return Err(refuse(format!(
            "{planner} would keep {} from the reviewed set",
            missing.join(" ")
        )));
    }
    Ok(())
}

// --- host seams -----------------------------------------------------------

fn run_capture(program: &str, args: &[&str]) -> (bool, String, String) {
    match Command::new(program).args(args).output() {
        Ok(output) => (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ),
        Err(_) => (false, String::new(), String::new()),
    }
}

fn host_package_manager() -> &'static str {
    static MANAGER: OnceLock<String> = OnceLock::new();
    MANAGER.get_or_init(|| {
        let (ok, stdout, _) = run_capture("redku-host", &["pkgmgr"]);
        if ok {
            stdout.trim().to_string()
        } else {
            String::new()
        }
    })
}

fn removal_planner_name() -> String {
    let manager = host_package_manager();
    if manager.is_empty() {
        "package manager".to_string()
    } else {
        manager.to_string()
    }
}

fn host_package_installed(name: &str) -> bool {
    run_capture("redku-host", &["pkg", "installed", name]).0
}

fn host_removal_once(targets: &[String]) -> RemovalPlanResult {
    match host_package_manager() {
        "dnf" => dnf_removal_once(targets),
        "xbps" => xbps_removal_once(targets),
        "pacman" => pacman_removal_once(targets),
        manager => Err(format!("unsupported package manager {manager:?}")),
    }
}

fn host_installed_sizes(names: &[String]) -> Result<i64, String> {
    match host_package_manager() {
        "dnf" => dnf_installed_sizes(names),
        "xbps" => xbps_installed_sizes(names),
        "pacman" => pacman_installed_sizes(names),
        manager => Err(format!("unsupported package manager {manager:?}")),
    }
}

fn run_combined(program: &str, args: &[&str]) -> (bool, i32, String) {
    match Command::new(program).args(args).output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            (
                output.status.success(),
                output.status.code().unwrap_or(-1),
                text,
            )
        }
        Err(_) => (false, -1, String::new()),
    }
}

fn exit_text(code: i32) -> String {
    if code < 0 {
        "exit status: signal".to_string()
    } else {
        format!("exit status: {code}")
    }
}

// --- pacman ---------------------------------------------------------------

const COMPOSITOR_VIRTUAL: &str = "redku-desktop-compositor";

/// Reads a `pacman -Rs --print` transcript. Refusals land on stdout, so
/// both streams are scanned; refused targets come back blocked.
fn parse_removal_plan(
    stdout: &str,
    stderr: &str,
    targets: &[String],
) -> (Vec<String>, Vec<String>) {
    let want: HashSet<&str> = targets.iter().map(String::as_str).collect();
    let combined = format!("{stdout}{stderr}");
    let mut blocked = Vec::new();
    for name in blocked_targets_in(&combined) {
        if want.contains(name.as_str()) {
            blocked.push(name);
        }
    }
    if !blocked.is_empty() {
        return (Vec::new(), blocked);
    }
    (non_empty_lines(stdout), Vec::new())
}

fn blocked_targets_in(transcript: &str) -> Vec<String> {
    // pacman's line: "removing X breaks dependency ..."
    let mut out = Vec::new();
    let mut rest = transcript;
    while let Some(pos) = rest.find("removing ") {
        let after = &rest[pos + "removing ".len()..];
        let token_end = after
            .find(|ch: char| ch.is_whitespace())
            .unwrap_or(after.len());
        let name = &after[..token_end];
        if after[token_end..]
            .trim_start()
            .starts_with("breaks dependency")
        {
            out.push(name.to_string());
        }
        rest = &after[token_end.max(1)..];
    }
    out
}

fn pacman_removal_once(targets: &[String]) -> RemovalPlanResult {
    if targets.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut args: Vec<String> = vec![
        "-Rs".into(),
        "--print".into(),
        "--print-format".into(),
        "%n".into(),
        "--assume-installed".into(),
        format!("{COMPOSITOR_VIRTUAL},1"),
    ];
    args.extend(targets.iter().cloned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = Command::new("pacman").args(&arg_refs).output();
    let (ok, code, stdout, stderr) = match &output {
        Ok(out) => (
            out.status.success(),
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(_) => (false, -1, String::new(), String::new()),
    };
    let (set, blocked) = parse_removal_plan(&stdout, &stderr, targets);
    if !blocked.is_empty() {
        return Ok((Vec::new(), blocked));
    }
    if !ok {
        return Err(format!(
            "pacman -Rs --print: {}: {}",
            exit_text(code),
            format!("{stdout}{stderr}").trim()
        ));
    }
    Ok((set, Vec::new()))
}

fn pacman_installed_sizes(names: &[String]) -> Result<i64, String> {
    if names.is_empty() {
        return Ok(0);
    }
    let mut args: Vec<&str> = vec!["-Qi"];
    args.extend(names.iter().map(String::as_str));
    let (ok, stdout, _) = run_capture("pacman", &args);
    if !ok {
        return Err("pacman -Qi: exit status: 1".to_string());
    }
    let mut total: i64 = 0;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("Installed Size") {
            if let Some(colon) = rest.find(':') {
                total += parse_size(rest[colon + 1..].trim());
            }
        }
    }
    Ok(total)
}

fn non_empty_lines(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Converts a pacman "Installed Size" value ("1234.56 KiB") to bytes.
fn parse_size(val: &str) -> i64 {
    let fields: Vec<&str> = val.split_whitespace().collect();
    if fields.len() < 2 {
        return 0;
    }
    let Ok(mut n) = fields[0].parse::<f64>() else {
        return 0;
    };
    match fields[1] {
        "GiB" => n *= 1024.0 * 1024.0 * 1024.0,
        "MiB" => n *= 1024.0 * 1024.0,
        "KiB" => n *= 1024.0,
        _ => {}
    }
    n as i64
}

// --- dnf ------------------------------------------------------------------

fn dnf_removal_once(targets: &[String]) -> RemovalPlanResult {
    if targets.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut native_by_target: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut set: Vec<String> = Vec::new();
    for target in targets {
        let (ok, code, out) = run_combined("redku-host", &["pkg", "local", target]);
        if !ok {
            return Err(format!(
                "redku-host pkg local {target}: {}: {}",
                exit_text(code),
                out.trim()
            ));
        }
        for name in out.split_whitespace() {
            if run_capture("rpm", &["-q", name]).0 {
                native_by_target
                    .entry(target.clone())
                    .or_default()
                    .push(name.to_string());
                if seen.insert(name.to_string()) {
                    set.push(name.to_string());
                }
            }
        }
    }
    let blocked = dnf_blocked_targets(
        targets,
        &native_by_target,
        &rpm_provided_capabilities,
        &rpm_what_requires,
        &rpm_what_provides,
    )?;
    if !blocked.is_empty() {
        return Ok((Vec::new(), blocked));
    }
    Ok((set, Vec::new()))
}

fn dnf_blocked_targets(
    targets: &[String],
    native_by_target: &HashMap<String, Vec<String>>,
    provides: &dyn Fn(&str) -> Result<Vec<String>, String>,
    what_requires: &dyn Fn(&str) -> Result<Vec<String>, String>,
    what_provides: &dyn Fn(&str) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    let removing: HashSet<&str> = native_by_target
        .values()
        .flat_map(|names| names.iter().map(String::as_str))
        .collect();
    let mut blocked: Vec<String> = Vec::new();
    'targets: for target in targets {
        let Some(native_names) = native_by_target.get(target) else {
            continue;
        };
        for native in native_names {
            let capabilities =
                provides(native).map_err(|err| format!("rpm provides {native}: {err}"))?;
            for capability in &capabilities {
                let dependents = what_requires(capability)
                    .map_err(|err| format!("rpm whatrequires {capability}: {err}"))?;
                if !dependents
                    .iter()
                    .any(|dep| !removing.contains(dep.as_str()))
                {
                    continue;
                }
                let providers = what_provides(capability)
                    .map_err(|err| format!("rpm whatprovides {capability}: {err}"))?;
                let survives = providers.iter().any(|p| !removing.contains(p.as_str()));
                if !survives {
                    blocked.push(target.clone());
                    continue 'targets;
                }
            }
        }
    }
    Ok(blocked)
}

fn rpm_provided_capabilities(name: &str) -> Result<Vec<String>, String> {
    let (ok, _, stdout) = run_capture("rpm", &["-q", "--provides", name]);
    if !ok {
        return Err("exit status: 1".to_string());
    }
    Ok(non_empty_lines(&stdout))
}

fn rpm_capability_packages(mode: &str, capability: &str) -> Result<Vec<String>, String> {
    let (ok, code, out) = run_combined("rpm", &["-q", "--qf", "%{NAME}\n", mode, capability]);
    if !ok {
        if code == 1 {
            return Ok(Vec::new());
        }
        return Err(format!("{}: {}", exit_text(code), out.trim()));
    }
    Ok(non_empty_lines(&out))
}

fn rpm_what_requires(capability: &str) -> Result<Vec<String>, String> {
    rpm_capability_packages("--whatrequires", capability)
}

fn rpm_what_provides(capability: &str) -> Result<Vec<String>, String> {
    rpm_capability_packages("--whatprovides", capability)
}

fn dnf_installed_sizes(names: &[String]) -> Result<i64, String> {
    if names.is_empty() {
        return Ok(0);
    }
    let mut args: Vec<&str> = vec!["-q", "--qf", "%{SIZE}\n"];
    args.extend(names.iter().map(String::as_str));
    let (ok, stdout, _) = run_capture("rpm", &args);
    if !ok {
        return Err("rpm -q: exit status: 1".to_string());
    }
    let mut total: i64 = 0;
    for line in stdout.lines() {
        match line.trim().parse::<i64>() {
            Ok(size) => total += size,
            Err(_) => {
                return Err(format!(
                    "rpm size {:?}: invalid digit found in string",
                    line.trim()
                ));
            }
        }
    }
    Ok(total)
}

// --- xbps -----------------------------------------------------------------

fn xbps_removal_once(targets: &[String]) -> RemovalPlanResult {
    if targets.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut native: Vec<String> = Vec::new();
    let mut native_by_target: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    for target in targets {
        let (ok, code, out) = run_combined("redku-host", &["pkg", "local", target]);
        if !ok {
            return Err(format!(
                "redku-host pkg local {target}: {}: {}",
                exit_text(code),
                out.trim()
            ));
        }
        for name in out.split_whitespace() {
            if run_capture("xbps-query", &[name]).0 {
                native_by_target
                    .entry(target.clone())
                    .or_default()
                    .push(name.to_string());
                if seen.insert(name.to_string()) {
                    native.push(name.to_string());
                }
            }
        }
    }
    if native.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut args: Vec<&str> = vec!["-n", "-R"];
    args.extend(native.iter().map(String::as_str));
    let (ok, code, out) = run_combined("xbps-remove", &args);
    if !ok {
        let mut blocked = Vec::new();
        for target in targets {
            if let Some(names) = native_by_target.get(target) {
                let mut check: Vec<&str> = vec!["-n", "-R"];
                check.extend(names.iter().map(String::as_str));
                if !run_capture("xbps-remove", &check).0 {
                    blocked.push(target.clone());
                }
            }
        }
        if !blocked.is_empty() {
            return Ok((Vec::new(), blocked));
        }
        return Err(format!(
            "xbps-remove -n -R: {}: {}",
            exit_text(code),
            out.trim()
        ));
    }
    let set = parse_xbps_removal_plan(&out, &xbps_package_name)?;
    Ok((set, Vec::new()))
}

fn parse_xbps_removal_plan(
    out: &str,
    package_name: &dyn Fn(&str) -> Result<String, String>,
) -> Result<Vec<String>, String> {
    let mut set: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 2 || fields[1] != "remove" {
            continue;
        }
        let name = package_name(fields[0])?;
        if !name.is_empty() && seen.insert(name.clone()) {
            set.push(name);
        }
    }
    Ok(set)
}

fn xbps_package_name(pkgver: &str) -> Result<String, String> {
    let (ok, code, out) = run_combined("xbps-uhelper", &["getpkgname", pkgver]);
    if !ok {
        return Err(format!(
            "xbps-uhelper getpkgname {pkgver}: {}: {}",
            exit_text(code),
            out.trim()
        ));
    }
    Ok(out.trim().to_string())
}

fn xbps_installed_sizes(names: &[String]) -> Result<i64, String> {
    let mut total: i64 = 0;
    for name in names {
        let (ok, code, out) = run_combined("xbps-query", &["-p", "installed_size", name]);
        if !ok {
            return Err(format!(
                "xbps-query installed_size {name}: {}: {}",
                exit_text(code),
                out.trim()
            ));
        }
        match out.trim().parse::<i64>() {
            Ok(size) => total += size,
            Err(err) => {
                return Err(format!("xbps installed size {:?}: {err}", out.trim()));
            }
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn xbps_plan_only_remove_lines() {
        let out =
            "hyprland-0.56.2_1remove foo\nbar-1.0_1 remove\nbar-1.0_1 remove\nbaz-2_1 install\n";
        let strip = |pkgver: &str| {
            Ok(pkgver
                .rsplit_once('-')
                .map(|(name, _)| name.to_string())
                .unwrap_or_default())
        };
        let set = parse_xbps_removal_plan(out, &strip).unwrap();
        assert_eq!(set, vec!["bar"]);
    }

    #[test]
    fn removal_plan_reads_stdout_refusals() {
        let transcript = ":: removing hyprland breaks dependency 'libfoo'\n:: removing hyprpaper breaks dependency 'x'\n";
        let (set, blocked) = parse_removal_plan(transcript, "", &names(&["hyprland", "hyprpaper"]));
        assert!(set.is_empty());
        assert_eq!(
            blocked,
            vec!["hyprland".to_string(), "hyprpaper".to_string()]
        );
    }

    #[test]
    fn removal_plan_clean_print_list() {
        let (set, blocked) =
            parse_removal_plan("hyprland\nhyprpaper\n\n", "", &names(&["hyprland"]));
        assert_eq!(set, vec!["hyprland".to_string(), "hyprpaper".to_string()]);
        assert!(blocked.is_empty());
    }

    #[test]
    fn parse_size_units() {
        assert_eq!(parse_size("1234.56 KiB"), (1234.56 * 1024.0) as i64);
        assert_eq!(parse_size("2 GiB"), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("100"), 0);
    }

    struct Env {
        declared: HashMap<String, Vec<String>>,
        installed: HashSet<String>,
        plans: RefCell<Vec<(Vec<String>, Vec<String>)>>,
        sizes: HashMap<String, i64>,
    }

    impl Env {
        fn reclaim(&self) -> ReclaimSet {
            let sizes: HashMap<String, i64> = self.sizes.clone();
            reclaim_with(
                "hyprland",
                "mango",
                &|name| Ok(self.declared.get(name).cloned().unwrap_or_default()),
                &|name| self.installed.contains(name),
                &|targets| {
                    let mut plans = self.plans.borrow_mut();
                    if plans.is_empty() {
                        // Clean plan: remove everything asked.
                        return Ok((targets.to_vec(), Vec::new()));
                    }
                    Ok(plans.remove(0))
                },
                &|set| Ok(set.iter().map(|n| sizes.get(n).copied().unwrap_or(0)).sum()),
            )
            .unwrap()
        }
    }

    fn base_env() -> Env {
        Env {
            declared: HashMap::from([
                (
                    "hyprland".to_string(),
                    names(&["redku-desktop-hyprland", "hyprland", "hyprpaper"]),
                ),
                (
                    "mango".to_string(),
                    names(&["redku-desktop-hyprland", "mangowm"]),
                ),
            ]),
            installed: HashSet::from([
                "redku-desktop-hyprland".to_string(),
                "hyprland".to_string(),
                "hyprpaper".to_string(),
            ]),
            plans: RefCell::new(Vec::new()),
            sizes: HashMap::from([
                ("hyprland".to_string(), 200),
                ("hyprpaper".to_string(), 125),
                ("redku-desktop-hyprland".to_string(), 999),
            ]),
        }
    }

    #[test]
    fn keeps_satellite_shared_with_incoming() {
        let env = base_env();
        let rs = env.reclaim();
        assert!(!rs.targets.contains(&"redku-desktop-hyprland".to_string()));
        assert_eq!(
            rs.targets,
            vec!["hyprland".to_string(), "hyprpaper".to_string()]
        );
    }

    #[test]
    fn removes_outgoing_only_with_orphans_and_size() {
        let env = base_env();
        let rs = env.reclaim();
        assert!(rs.removable);
        assert_eq!(rs.count, 2);
        assert_eq!(rs.size, 325);
        assert_eq!(
            rs.packages,
            vec!["hyprland".to_string(), "hyprpaper".to_string()]
        );
    }

    #[test]
    fn keeps_package_a_survivor_needs() {
        let mut env = base_env();
        // First plan refuses hyprpaper (a survivor needs it); second plan
        // for the rest is clean and adds nothing extra.
        env.plans = RefCell::new(vec![(Vec::new(), names(&["hyprpaper"]))]);
        let rs = env.reclaim();
        assert_eq!(rs.targets, vec!["hyprland".to_string()]);
        assert_eq!(rs.packages, vec!["hyprland".to_string()]);
        assert_eq!(rs.size, 200, "kept package size must be excluded");
    }

    #[test]
    fn nothing_installed_is_honestly_empty() {
        let mut env = base_env();
        env.installed.clear();
        let rs = env.reclaim();
        assert!(!rs.removable);
        assert!(rs.targets.is_empty() && rs.packages.is_empty());
        assert_eq!(rs.count, 0);
        assert_eq!(rs.size, 0);
    }

    #[test]
    fn removal_set_drops_each_blocked_target() {
        let plans: RefCell<Vec<(Vec<String>, Vec<String>)>> = RefCell::new(vec![
            (Vec::new(), names(&["a"])),
            (Vec::new(), names(&["b"])),
            (names(&["c", "d"]), Vec::new()),
        ]);
        let (removed, kept) = removal_set(&names(&["a", "b", "c", "d"]), &|_| {
            Ok(plans.borrow_mut().remove(0))
        })
        .unwrap();
        assert_eq!(removed, vec!["c".to_string(), "d".to_string()]);
        assert_eq!(kept, vec!["c".to_string(), "d".to_string()]);
    }

    #[test]
    fn dnf_blocked_targets_capability_graph() {
        // target pkgA (native pkgA) provides capX; survivor needs capX and
        // no other provider survives -> blocked. When the virtual
        // redku-desktop-compositor survives as another provider -> free.
        let native: HashMap<String, Vec<String>> =
            HashMap::from([("pkgA".to_string(), names(&["pkgA"]))]);
        let provides = |name: &str| -> Result<Vec<String>, String> {
            assert_eq!(name, "pkgA");
            Ok(names(&["capX"]))
        };
        let requires = |cap: &str| -> Result<Vec<String>, String> {
            assert_eq!(cap, "capX");
            Ok(names(&["survivor"]))
        };
        let blocked =
            dnf_blocked_targets(&names(&["pkgA"]), &native, &provides, &requires, &|_cap| {
                Ok(names(&["pkgA"]))
            })
            .unwrap();
        assert_eq!(blocked, vec!["pkgA".to_string()]);
        let free = dnf_blocked_targets(&names(&["pkgA"]), &native, &provides, &requires, &|_cap| {
            Ok(names(&["pkgA", "redku-desktop-compositor"]))
        })
        .unwrap();
        assert!(free.is_empty());
    }

    fn reviewed_set() -> ReclaimSet {
        ReclaimSet {
            outgoing: "hyprland".to_string(),
            incoming: "mango".to_string(),
            targets: names(&["hyprland"]),
            packages: names(&["hyprland", "hyprpaper"]),
            count: 2,
            size: 325,
            removable: true,
        }
    }

    #[test]
    fn verify_removal_refuses_on_divergence() {
        let rs = reviewed_set();
        let plan = |_: &[String]| Ok((names(&["hyprland", "hyprpaper", "extra"]), Vec::new()));
        let err = verify_removal_with(&rs, &plan, "pacman").unwrap_err();
        assert!(err.to_string().contains("would also remove extra"), "{err}");
        let plan = |_: &[String]| Ok((names(&["hyprland"]), Vec::new()));
        let err = verify_removal_with(&rs, &plan, "pacman").unwrap_err();
        assert!(
            err.to_string()
                .contains("would keep hyprpaper from the reviewed set"),
            "{err}"
        );
        let plan = |_: &[String]| Ok((Vec::new(), names(&["hyprland"])));
        let err = verify_removal_with(&rs, &plan, "pacman").unwrap_err();
        assert!(
            err.to_string().contains("now required by another package"),
            "{err}"
        );
        let plan = |_: &[String]| Ok((names(&["hyprland", "hyprpaper"]), Vec::new()));
        assert!(verify_removal_with(&rs, &plan, "pacman").is_ok());
    }

    #[test]
    fn verify_removal_skips_empty_set() {
        let rs = ReclaimSet::default();
        assert!(verify_removal_with(&rs, &|_| unreachable!(), "pacman").is_ok());
    }
}
