//! Snapshot cleanup health and the updatedb prune, mirroring
//! `doctor/reconcile_snapshots.go`: keep pruning working (the cleanup
//! timer on, leaked timeline snapshots drained, untagged Redku
//! snapshots retagged for number cleanup), and stop plocate/mlocate
//! indexing every file under /.snapshots.

const SNAPSHOT_DRAIN_BATCH: usize = 20;

/// Keeps pruning working. Pruning normally runs only via
/// snapper-cleanup.timer → snapper-cleanup.service, whose success is
/// coupled to limine-snapper-sync; when that breaks nothing is pruned
/// and every update leaves another unremovable pair. The shared
/// snapper-timeline.timer is never disabled here: it serves every
/// config on the box (#355). Redku owns the root config, so a root
/// that creates timeline snapshots no cleanup reclaims gets timeline
/// creation turned off in that config alone. Draining runs for any
/// root whose timeline leftovers no cleanup reclaims.
pub(crate) fn reconcile_snapper_cleanup(
    check_only: bool,
    hooks: &super::Hooks,
) -> super::RecResult {
    let (supported, reason) = (hooks.snapshots)();
    if !supported {
        return super::note_res(reason);
    }
    if !crate::sys::exists("/etc/snapper/configs/root") {
        return super::ok_res(redku_i18n::t(
            "root snapshots not configured, nothing to prune",
        ));
    }
    if !crate::sys::has("snapper") {
        return super::ok_res(redku_i18n::t(
            "snapper is not installed, so there is nothing to prune",
        ));
    }

    let (cleanup_off, _timeline_on) = snapper_cleanup_service_state(hooks);
    let root = super::snapper::snapper_root_config_contents();
    let number_only = config_timeline_off(&root);
    let leaks = config_timeline_leak(&root);
    let mut leaked: Vec<String> = Vec::new();
    if number_only || leaks {
        leaked = leaked_timeline_snapshots();
    }
    // Untagged Redku snapshots (GPU passthrough, config import) carry
    // no cleanup algorithm, so number cleanup never reclaims them and
    // they pile up. Retag them so the cap applies. Leaks under any
    // config, so computed unconditionally.
    let orphans = untagged_ryoku_snapshots();

    if check_only {
        if cleanup_off {
            return super::would_res(redku_i18n::t(
                "snapper-cleanup.timer is disabled, so snapshots are never pruned on a schedule",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor (enables snapper-cleanup.timer)",
            ));
        }
        if leaks {
            return super::would_res(redku_i18n::t(
                "the root config creates timeline snapshots its own cleanup never reclaims",
            ))
            .with_fix(redku_i18n::t(
                "redku doctor (turns timeline creation off in the root config)",
            ));
        }
        if !leaked.is_empty() {
            return super::would_res(redku_i18n::tf(
                "%d leaked timeline snapshot(s) that number cleanup never reclaims",
                &[&leaked.len()],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor (deletes them in batches, then runs snapper cleanup number)",
            ));
        }
        if !orphans.is_empty() {
            return super::would_res(redku_i18n::tf(
                "%d untagged Redku snapshot(s) that number cleanup never reclaims",
                &[&orphans.len()],
            ))
            .with_fix(redku_i18n::t(
                "redku doctor (tags them for number cleanup, then prunes to NUMBER_LIMIT)",
            ));
        }
        return super::ok_res(redku_i18n::t("snapshot cleanup is healthy"));
    }

    let mut fixes: Vec<String> = Vec::new();
    if cleanup_off
        && super::run_system_service(hooks, &["enable", "--now", "snapper-cleanup.timer"]).is_ok()
    {
        fixes.push(redku_i18n::t("enabled snapper-cleanup.timer").to_string());
    }
    if leaks
        && super::snapper::write_root_file(
            "/etc/snapper/configs/root",
            &disable_timeline_in_config(&root),
            "0640",
        )
        .is_ok()
    {
        fixes.push(redku_i18n::t("turned timeline creation off in the root config").to_string());
    }
    if !leaked.is_empty() {
        let (deleted, failed) = drain_snapshots(&leaked, SNAPSHOT_DRAIN_BATCH);
        if deleted > 0 {
            fixes.push(redku_i18n::tf(
                "deleted %d leaked timeline snapshot(s)",
                &[&deleted],
            ));
        }
        if failed > 0 {
            fixes.push(redku_i18n::tf(
                "%d timeline snapshot(s) could not be deleted (retry: sudo snapper -c root cleanup number)",
                &[&failed],
            ));
        }
    }
    if !orphans.is_empty() {
        let tagged = retag_snapshots_number(&orphans);
        if tagged > 0 {
            fixes.push(redku_i18n::tf(
                "tagged %d untagged Redku snapshot(s) for number cleanup",
                &[&tagged],
            ));
        }
    }
    // Catch the numbered pile up now, not at the next timer tick.
    if !fixes.is_empty() {
        let _ = crate::sys::run("sudo", &["snapper", "-c", "root", "cleanup", "number"]);
    }

    if fixes.is_empty() {
        return super::ok_res(redku_i18n::t("snapshot cleanup is healthy"));
    }
    super::fixed_res(fixes.join("; "))
}

/// The cleanup timer's service state. The timeline timer is reported
/// but no longer acted on: it is box-wide, and only the root config's
/// own schedule is Redku's to change (#355).
fn snapper_cleanup_service_state(hooks: &super::Hooks) -> (bool, bool) {
    let cleanup_off = !super::system_service_enabled(hooks, "snapper-cleanup.timer");
    let timeline_on =
        !super::xbps_host(hooks) && super::system_service_enabled(hooks, "snapper-timeline.timer");
    (cleanup_off, timeline_on)
}

/// Number-only cleanup: Redku's shipped root, where any timeline
/// snapshot can only be a leftover of an earlier config.
fn config_timeline_off(contents: &str) -> bool {
    super::snapper::config_value(contents, "TIMELINE_CREATE") == "no"
}

/// A config that creates timeline snapshots while its own timeline
/// cleanup is off: those numbers pile up past every cleanup Redku
/// runs. The fix belongs in the root config, not in the box-wide
/// timer.
fn config_timeline_leak(contents: &str) -> bool {
    super::snapper::config_value(contents, "TIMELINE_CREATE") == "yes"
        && super::snapper::config_value(contents, "TIMELINE_CLEANUP") != "yes"
}

/// Rewrites TIMELINE_CREATE to "no" in the config text, leaving every
/// other key and comment untouched.
fn disable_timeline_in_config(contents: &str) -> String {
    contents
        .split('\n')
        .map(|line| {
            if line.trim() == "TIMELINE_CREATE=\"yes\"" {
                "TIMELINE_CREATE=\"no\"".to_string()
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Lists Cleanup=timeline numbers, read-only and non-prompting; a
/// machine that cannot answer yields nothing to drain.
fn leaked_timeline_snapshots() -> Vec<String> {
    let Ok(out) = crate::sys::run_out(
        "sudo",
        &[
            "-n",
            "snapper",
            "-c",
            "root",
            "--csvout",
            "list",
            "--columns",
            "number,cleanup",
        ],
    ) else {
        return Vec::new();
    };
    parse_leaked_timeline(&out)
}

/// Timeline-cleanup numbers, skipping the header and the base
/// snapshot 0.
fn parse_leaked_timeline(csv: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let fields: Vec<&str> = line.trim().split(',').collect();
        if fields.len() < 2 {
            continue;
        }
        let (num, cleanup) = (fields[0].trim(), fields[1].trim());
        if num.is_empty() || num == "0" || !all_digits(num) {
            continue;
        }
        if cleanup == "timeline" {
            out.push(num.to_string());
        }
    }
    out
}

/// Redku-made snapshots with no cleanup algorithm (GPU passthrough,
/// config import), read-only and non-prompting. Only Redku's own
/// snapshots are touched, never a user's hand-made ones.
fn untagged_ryoku_snapshots() -> Vec<String> {
    let Ok(out) = crate::sys::run_out(
        "sudo",
        &[
            "-n",
            "snapper",
            "-c",
            "root",
            "--csvout",
            "list",
            "--columns",
            "number,cleanup,description",
        ],
    ) else {
        return Vec::new();
    };
    parse_untagged_ryoku(&out)
}

/// Numbers of Redku snapshots with an empty cleanup algorithm,
/// skipping the header and base snapshot 0. SplitN keeps a comma
/// inside a description in the last field.
fn parse_untagged_ryoku(csv: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let fields: Vec<&str> = line.trim().splitn(3, ',').collect();
        if fields.len() < 3 {
            continue;
        }
        let (num, cleanup, desc) = (fields[0].trim(), fields[1].trim(), fields[2]);
        if num.is_empty() || num == "0" || !all_digits(num) {
            continue;
        }
        if cleanup.is_empty() && desc.contains("redku") {
            out.push(num.to_string());
        }
    }
    out
}

/// Assigns the number cleanup algorithm to each snapshot so the next
/// `snapper cleanup number` prunes it under NUMBER_LIMIT.
fn retag_snapshots_number(numbers: &[String]) -> usize {
    let mut tagged = 0;
    for n in numbers {
        if crate::sys::sudo(&["snapper", "-c", "root", "modify", "-c", "number", n]).is_ok() {
            tagged += 1;
        }
    }
    tagged
}

/// Deletes numbers in batches, tolerating a failed batch so the rest
/// still drain.
fn drain_snapshots(numbers: &[String], size: usize) -> (usize, usize) {
    let (mut deleted, mut failed) = (0, 0);
    for batch in chunk(numbers, size) {
        let mut argv: Vec<&str> = vec!["snapper", "-c", "root", "delete"];
        argv.extend(batch.iter().map(String::as_str));
        if crate::sys::sudo(&argv).is_ok() {
            deleted += batch.len();
        } else {
            failed += batch.len();
        }
    }
    (deleted, failed)
}

fn chunk(s: &[String], size: usize) -> Vec<&[String]> {
    let size = if size == 0 { s.len() } else { size };
    if size == 0 {
        return Vec::new();
    }
    s.chunks(size).collect()
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

// ---- updatedb prune -----------------------------------------------------------

/// Stops plocate/mlocate indexing every file under /.snapshots, which
/// turns updatedb into an hours-long crawl on a snapshot-heavy box. No
/// updatedb.conf means locate is not installed.
pub(crate) fn reconcile_updatedb_prune(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    let (supported, reason) = (hooks.snapshots)();
    if !supported {
        return super::note_res(reason);
    }
    const PATH: &str = "/etc/updatedb.conf";
    if !crate::sys::exists(PATH) {
        return super::ok_res(redku_i18n::t(
            "no /etc/updatedb.conf (locate not installed)",
        ));
    }
    let body = match std::fs::read_to_string(PATH) {
        Ok(body) => body,
        Err(err) => {
            return super::ok_res(redku_i18n::tf(
                "cannot read %s (%v); leaving it alone",
                &[&PATH, &err],
            ));
        }
    };
    let (next, changed) = add_updatedb_prune_path(&body, "/.snapshots");
    if !changed {
        return super::ok_res(redku_i18n::t("updatedb already skips /.snapshots"));
    }
    if check_only {
        return super::would_res(redku_i18n::t(
            "updatedb indexes /.snapshots, so plocate crawls every snapshot",
        ))
        .with_fix(redku_i18n::t(
            "redku doctor (adds /.snapshots to PRUNEPATHS in /etc/updatedb.conf)",
        ));
    }
    if let Err(err) = super::snapper::write_root_file(PATH, &next, "0644") {
        return super::fail_res(redku_i18n::tf("updating %s: %v", &[&PATH, &err]));
    }
    super::fixed_res(redku_i18n::t(
        "added /.snapshots to updatedb PRUNEPATHS so plocate skips snapshots",
    ))
}

/// Splits one `PRUNEPATHS = "..."` line into (prefix, paths, suffix),
/// keeping the package's own spacing and trailing comment. Accepts
/// both the package's spaced spelling and Redku's earlier compact one.
fn parse_prunepaths_line(line: &str) -> Option<(String, String, String)> {
    let trimmed_start = line.len() - line.trim_start().len();
    let rest = &line[trimmed_start..];
    let rest = rest.strip_prefix("PRUNEPATHS")?;
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?;
    let rest = rest.trim_start();
    let prefix_len = line.len() - rest.len();
    let rest = rest.strip_prefix('"')?;
    let close = rest.find('"')?;
    let paths = &rest[..close];
    let suffix = &rest[close + 1..];
    let suffix_trimmed = suffix.trim();
    if !suffix_trimmed.is_empty() && !suffix_trimmed.starts_with('#') {
        return None;
    }
    Some((
        line[..prefix_len].to_string(),
        paths.to_string(),
        suffix.to_string(),
    ))
}

/// Ensures `path` is in the sole PRUNEPATHS assignment. A previous
/// Redku version appended a compact second assignment to stock
/// configs; merge every assignment so an update repairs that invalid
/// configuration.
fn add_updatedb_prune_path(conf: &str, path: &str) -> (String, bool) {
    let lines: Vec<&str> = conf.split('\n').collect();
    let mut first: Option<usize> = None;
    let mut prefix = String::new();
    let mut suffix = String::new();
    let mut paths: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut duplicates: std::collections::HashSet<usize> = std::collections::HashSet::new();

    for (i, line) in lines.iter().enumerate() {
        let Some((line_prefix, line_paths, line_suffix)) = parse_prunepaths_line(line) else {
            continue;
        };
        if first.is_none() {
            first = Some(i);
            prefix = line_prefix;
            suffix = line_suffix;
        } else {
            duplicates.insert(i);
        }
        for existing in line_paths.split_whitespace() {
            if seen.insert(existing.to_string()) {
                paths.push(existing.to_string());
            }
        }
    }

    let Some(first_index) = first else {
        let mut out = conf.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("PRUNEPATHS=\"{path}\"\n"));
        return (out, true);
    };
    if !seen.contains(path) {
        paths.push(path.to_string());
    }
    let next_line = format!("{prefix}\"{}\"{}", paths.join(" "), suffix);
    let mut out_lines: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if duplicates.contains(&i) {
            continue;
        }
        if i == first_index {
            out_lines.push(next_line.clone());
        } else {
            out_lines.push(line.to_string());
        }
    }
    let merged = out_lines.join("\n");
    let changed = merged != conf;
    (merged, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn config_timeline_off_table() {
        for (name, body, want) in [
            (
                "number only",
                "SUBVOLUME=\"/\"\nTIMELINE_CREATE=\"no\"\n",
                true,
            ),
            ("timeline on", "TIMELINE_CREATE=\"yes\"\n", false),
            (
                "missing key",
                "SUBVOLUME=\"/\"\nNUMBER_LIMIT=\"10\"\n",
                false,
            ),
            ("empty", "", false),
        ] {
            assert_eq!(config_timeline_off(body), want, "{name}");
        }
    }

    #[test]
    fn config_timeline_leak_table() {
        for (name, body, want) in [
            (
                "redku root",
                "TIMELINE_CREATE=\"no\"\nTIMELINE_CLEANUP=\"yes\"\n",
                false,
            ),
            (
                "leaks",
                "TIMELINE_CREATE=\"yes\"\nTIMELINE_CLEANUP=\"no\"\n",
                true,
            ),
            (
                "creates and cleans",
                "TIMELINE_CREATE=\"yes\"\nTIMELINE_CLEANUP=\"yes\"\n",
                false,
            ),
            ("cleanup absent", "TIMELINE_CREATE=\"yes\"\n", true),
            (
                "number-only shipped root",
                "SUBVOLUME=\"/\"\nTIMELINE_CREATE=\"no\"\nTIMELINE_CLEANUP=\"yes\"\n",
                false,
            ),
        ] {
            assert_eq!(config_timeline_leak(body), want, "{name}");
        }
    }

    #[test]
    fn disable_timeline_touches_only_the_key() {
        let input = "# comment\nTIMELINE_CREATE=\"yes\"\nTIMELINE_CLEANUP=\"no\"\nTIMELINE_LIMIT_HOURLY=\"10\"\n";
        let want = "# comment\nTIMELINE_CREATE=\"no\"\nTIMELINE_CLEANUP=\"no\"\nTIMELINE_LIMIT_HOURLY=\"10\"\n";
        assert_eq!(disable_timeline_in_config(input), want);
        let number_only = "TIMELINE_CREATE=\"no\"\nTIMELINE_CLEANUP=\"yes\"\n";
        assert_eq!(disable_timeline_in_config(number_only), number_only);
    }

    #[test]
    fn parse_leaked_timeline_cases() {
        let csv = "number,cleanup\n0,\n1,number\n2,timeline\n3,timeline\n4,\n5,number\n";
        assert_eq!(parse_leaked_timeline(csv), ["2", "3"]);
        let csv = "number,cleanup\nfoo,timeline\n,timeline\n7,timeline\n";
        assert_eq!(parse_leaked_timeline(csv), ["7"]);
    }

    #[test]
    fn parse_untagged_ryoku_cases() {
        let csv = "number,cleanup,description\n0,,current\n25,,redku gpu passthrough enable\n44,,redku config import 2026\n90,,my manual keep\n91,number,redku-update\n92,timeline,redku-update\n";
        assert_eq!(parse_untagged_ryoku(csv), ["25", "44"]);
    }

    #[test]
    fn chunk_cases() {
        let nums: Vec<String> = (1..=45).map(|n| n.to_string()).collect();
        let got = chunk(&nums, 20);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].len(), 20);
        assert_eq!(got[1].len(), 20);
        assert_eq!(got[2].len(), 5);
        assert!(chunk(&[], 20).is_empty());
    }

    #[test]
    fn void_snapshot_cleanup_uses_runit_service_only() {
        let calls = Rc::new(std::cell::RefCell::new(Vec::<Vec<String>>::new()));
        let recorded = calls.clone();
        let hooks = super::super::Hooks {
            package_manager: Rc::new(|| Ok("xbps".to_string())),
            service: Rc::new(move |args: &[&str]| {
                recorded
                    .borrow_mut()
                    .push(args.iter().map(|s| s.to_string()).collect());
                super::super::EXIT_FALSE
            }),
            ..super::super::Hooks::default()
        };
        let (cleanup_off, timeline_on) = snapper_cleanup_service_state(&hooks);
        assert!(
            cleanup_off && !timeline_on,
            "cleanupOff={cleanup_off} timelineOn={timeline_on}"
        );
        assert_eq!(
            calls.borrow().clone(),
            [vec!["--system", "is-enabled", "snapper-cleanup.timer"]]
        );
    }

    #[test]
    fn add_updatedb_prune_path_cases() {
        let cases = [
            (
                "append when absent",
                "PRUNENAMES=\".git\"\n",
                "PRUNENAMES=\".git\"\nPRUNEPATHS=\"/.snapshots\"\n",
                true,
            ),
            (
                "extend compact existing assignment",
                "PRUNEPATHS=\"/tmp /var/tmp\"\n",
                "PRUNEPATHS=\"/tmp /var/tmp /.snapshots\"\n",
                true,
            ),
            (
                "extend stock spaced assignment in place",
                "# plocate defaults\nPRUNEPATHS = \"/tmp /var/tmp\"\n",
                "# plocate defaults\nPRUNEPATHS = \"/tmp /var/tmp /.snapshots\"\n",
                true,
            ),
            (
                "repair duplicate assignment without losing configured paths",
                "PRUNEPATHS = \"/tmp\"\nPRUNEPATHS=\"/.snapshots /var/cache\"\n",
                "PRUNEPATHS = \"/tmp /.snapshots /var/cache\"\n",
                true,
            ),
            (
                "already present",
                "PRUNEPATHS=\"/tmp /.snapshots\"\n",
                "PRUNEPATHS=\"/tmp /.snapshots\"\n",
                false,
            ),
        ];
        for (name, input, want, want_changed) in cases {
            let (out, changed) = add_updatedb_prune_path(input, "/.snapshots");
            assert_eq!(changed, want_changed, "{name}: changed");
            assert_eq!(out, want, "{name}: output");
        }
    }

    #[test]
    fn snapshot_reconcilers_neutral_when_unsupported() {
        let hooks = super::super::Hooks {
            snapshots: Rc::new(|| {
                (
                    false,
                    "Snapshots are not available on this system.".to_string(),
                )
            }),
            ..super::super::Hooks::default()
        };
        for (name, run) in [
            (
                "cleanup",
                reconcile_snapper_cleanup
                    as fn(bool, &super::super::Hooks) -> super::super::RecResult,
            ),
            ("updatedb prune", reconcile_updatedb_prune),
        ] {
            let got = run(false, &hooks);
            assert_eq!(got.status, super::super::RecStatus::Note, "{name}");
            assert_eq!(
                got.detail, "Snapshots are not available on this system.",
                "{name}"
            );
        }
    }
}
