//! `redku wm`: the neutral front door to the window-manager provider. Mirrors
//! `ryoku/cli/wm.go` (`cmdWm` and every verb) verb for verb: status,
//! caps, compat, state, watch, outputs, act, session, handles, config,
//! reset-paths, and `use` (the compositor switch).
//!
//! Exit codes are the same contract the Go binary honours: 0 success, 1 die,
//! 2 bare `redku wm` (usage to stdout), 3 `act` with no provider, 4 `act`
//! the provider cannot honour. `REDKU_WM_CALL_TIMEOUT` bounds the `state`
//! and `act` calls (the idle and lock paths must not hang on a wedged
//! compositor); `watch` streams unbounded, exactly as Go.

use std::time::Duration;

use serde::Serialize;

use redku_wm::{detect, Client, WmError};

/// The `redku wm` help text, byte-for-byte the Go `wmUsage()` string. English
/// only, so the i18n wrapper is the identity and the text is a literal.
pub const WM_USAGE: &str = "Usage: redku wm <command>\n\n  status            print the detected provider, its capabilities and workspace model\n  caps              print the active provider's capability manifest (JSON)\n  compat <dir>      check a plugin directory against the active provider (JSON)\n  state             print the active provider's current state (JSON)\n  config [name]     print a provider's config dir and the files it owns (JSON)\n  reset-paths       print the config files a factory reset clears (one path per line)\n  handles           print the session IPC handle variables (one per line)\n  use <name>        preview and switch to another compositor (installs its package)\n  act <id> [args]   dispatch a window-manager action through the provider\n  session           print the provider's wayland-session desktop entry\n  outputs <file>    apply and persist a neutral output layout (JSON)\n  watch <kind>...   stream state frames as JSON when outputs, workspaces, ... change\n  locks             print each keyboard's Caps and Num Lock flags (JSON)\n";

/// Dispatches `redku wm <args...>` and returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some(sub) = args.first() else {
        print!("{WM_USAGE}");
        return 2;
    };
    match sub.as_str() {
        "status" => status(),
        "caps" => caps(),
        "compat" => compat(&args[1..]),
        "state" => state(),
        "watch" => watch(&args[1..]),
        "outputs" => outputs(&args[1..]),
        "act" => act(&args[1..]),
        "session" => session(),
        "handles" => handles(),
        "config" => config(&args[1..]),
        "reset-paths" => reset_paths(),
        "locks" => locks(),
        "use" => wm_use(&args[1..]),
        other => crate::die(&format!("unknown wm command: {other}")),
    }
}

/// Prints the detected provider, its capabilities and workspace model. Reads
/// the whole picture a doctor or a bug report needs in one line-per-field form.
fn status() -> i32 {
    let client = Client::open();
    let detection = client.detection();
    let name = if detection.name.is_empty() {
        "(none)".to_string()
    } else {
        detection.name.clone()
    };
    println!("Provider: {name}");
    println!("Live: {}", detection.live);
    println!("Source: {}", detection.source);
    let caps = match client.caps() {
        Ok(caps) => caps,
        Err(err) => {
            println!("Capabilities: unavailable ({err})");
            return 0;
        }
    };
    if !caps.version.is_empty() {
        println!("Version: {}", caps.version);
    }
    println!("Workspace model: {}", caps.workspace_model);
    let mut supports = caps.supports.clone();
    supports.sort();
    println!("Capabilities: {}", supports.join(", "));
    println!("Setting domains: {}", caps.setting_domains.join(", "));
    0
}

/// Prints the active provider's capability manifest as indented JSON.
fn caps() -> i32 {
    let caps = match Client::open().caps() {
        Ok(caps) => caps,
        Err(err) => return crate::die(&err.to_string()),
    };
    print_pretty(&caps)
}

/// Prints each keyboard's Caps and Num Lock flags as one JSON line, as
/// the provider reports them (no pretty-printing: the lock-key pop-up
/// reads this on every press).
fn locks() -> i32 {
    use std::io::Write as _;
    let mut out = match Client::open().locks() {
        Ok(out) => out,
        Err(err) => return crate::die(&err.to_string()),
    };
    if out.last() != Some(&b'\n') {
        out.push(b'\n');
    }
    match std::io::stdout().write_all(&out) {
        Ok(()) => 0,
        Err(err) => crate::die(&err.to_string()),
    }
}

/// Checks a plugin directory against the active provider, as compact JSON.
fn compat(args: &[String]) -> i32 {
    if args.len() != 1 || args[0].trim().is_empty() {
        return crate::die("usage: redku wm compat <plugin-dir>");
    }
    let result = match Client::open().compatibility(&args[0]) {
        Ok(result) => result,
        Err(err) => return crate::die(&err.to_string()),
    };
    print_compact(&result)
}

/// Prints the active provider's current state as indented JSON, bounded by
/// `REDKU_WM_CALL_TIMEOUT` so a wedged compositor cannot hang the idle path.
fn state() -> i32 {
    let timeout = match wm_call_timeout() {
        Ok(timeout) => timeout,
        Err(code) => return code,
    };
    let snapshot = match Client::open().state_timeout(timeout) {
        Ok(snapshot) => snapshot,
        Err(err) => return crate::die(&err.to_string()),
    };
    print_pretty(&snapshot)
}

/// Streams the provider's state frames as newline-delimited JSON for the
/// kinds named. Blocks until the stream ends, unbounded like Go.
fn watch(args: &[String]) -> i32 {
    let kinds: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut watcher = match Client::open().watch(&kinds) {
        Ok(watcher) => watcher,
        Err(err) => return crate::die(&err.to_string()),
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    use std::io::Write as _;
    while let Some(frame) = watcher.next_frame() {
        match serde_json::to_string(&frame) {
            Ok(line) => {
                if writeln!(out, "{line}").is_err() {
                    return 1;
                }
            }
            Err(_) => return 1,
        }
    }
    0
}

/// Applies a neutral output layout, printing the report as compact JSON.
fn outputs(args: &[String]) -> i32 {
    if args.len() != 1 || args[0].trim().is_empty() {
        return crate::die("usage: redku wm outputs <layout.json>");
    }
    let report = match Client::open().apply_outputs(&args[0]) {
        Ok(report) => report,
        Err(err) => return crate::die(&err.to_string()),
    };
    print_compact(&report)
}

/// Dispatches an action, mapping the two seam errors to distinct exit codes.
/// Quiet on success (it runs on the idle and lock paths); actions that answer
/// with a value reach stdout.
fn act(args: &[String]) -> i32 {
    let Some(action) = args.first() else {
        return crate::die("usage: redku wm act <action> [args...]");
    };
    let rest: Vec<&str> = args[1..].iter().map(String::as_str).collect();
    let timeout = match wm_call_timeout() {
        Ok(timeout) => timeout,
        Err(code) => return code,
    };
    match Client::open().act_output_timeout(action, &rest, timeout) {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            0
        }
        Err(err) => {
            eprintln!("redku: {err}");
            act_exit_code(&err)
        }
    }
}

/// The exit code a failed `act` maps to: 3 for no provider, 4 for an
/// unsupported action, 1 for any other provider failure.
fn act_exit_code(err: &WmError) -> i32 {
    match err {
        WmError::NoProvider => 3,
        WmError::Unsupported(_) => 4,
        WmError::Provider(_) => 1,
    }
}

/// Writes the provider's wayland-session desktop entry verbatim, and nothing
/// else, so sddm/setup can redirect it straight into a file.
fn session() -> i32 {
    let out = match Client::open().session() {
        Ok(out) => out,
        Err(err) => return crate::die(&err.to_string()),
    };
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    0
}

/// Prints the session IPC handle variable names, one per line.
fn handles() -> i32 {
    for name in collect_handles() {
        println!("{name}");
    }
    0
}

/// The session IPC handle names, for the printer and the test.
fn collect_handles() -> Vec<&'static str> {
    detect::session_handles()
}

/// Prints where a provider's config lives and which files belong to whom, as
/// JSON for a script to read.
// `contains(&name.as_str())` would be the literal spelling, but a
// `Vec<&'static str>` cannot accept a `&str` borrowed from the local `name`;
// iterate and compare instead.
#[allow(clippy::manual_contains)]
fn config(args: &[String]) -> i32 {
    let mut name = detect::detect().name;
    if let Some(first) = args.first() {
        let trimmed = first.trim();
        if !trimmed.is_empty() {
            name = trimmed.to_string();
        }
    }
    if name.is_empty() {
        return crate::die(&format!(
            "no window manager detected; name one: {}",
            detect::providers().join(", ")
        ));
    }
    if !detect::providers()
        .iter()
        .any(|&provider| provider == name.as_str())
    {
        return crate::die(&format!(
            "unknown compositor {}; known: {}",
            go_quote(&name),
            detect::providers().join(", ")
        ));
    }
    // Generated files come from the provider, which is the only thing that
    // knows what its apply authors; empty when that provider is not installed.
    let generated = match Client::open_named(&name).caps() {
        Ok(caps) => caps.generated_files,
        Err(_) => Vec::new(),
    };
    let payload = config_payload(&name, generated);
    print_pretty(&payload)
}

/// One provider's config mapping, mirroring the Go payload's JSON shape:
/// `name`, `dir`, `seeds`, `userOwned`, `generated`.
#[derive(Serialize)]
struct ConfigPayload {
    name: String,
    dir: String,
    seeds: Vec<String>,
    #[serde(rename = "userOwned")]
    user_owned: Vec<String>,
    generated: Vec<String>,
}

/// Builds the config payload, split out so the test can assert its shape
/// without a live provider.
fn config_payload(name: &str, generated: Vec<String>) -> ConfigPayload {
    ConfigPayload {
        name: name.to_string(),
        dir: detect::config_dir_of(name),
        seeds: detect::config_seeds(name),
        user_owned: detect::config_user_owned(name),
        generated,
    }
}

/// Prints, one path per line, the config files a factory reset clears for
/// every provider the tree carries: sorted, deduplicated.
fn reset_paths() -> i32 {
    for rel in collect_reset_paths() {
        println!("{rel}");
    }
    0
}

/// The sorted, deduplicated reset paths, for the printer and the test.
fn collect_reset_paths() -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut paths: Vec<String> = Vec::new();
    for name in detect::providers() {
        for rel in detect::reset_paths(name) {
            if rel.is_empty() || !seen.insert(rel.clone()) {
                continue;
            }
            paths.push(rel);
        }
    }
    paths.sort();
    paths
}

/// Prints `value` as 2-space-indented JSON plus a trailing newline, matching
/// Go's `json.Encoder` with `SetIndent("", "  ")`.
fn print_pretty(value: &impl Serialize) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(pretty) => {
            println!("{pretty}");
            0
        }
        Err(err) => crate::die(&err.to_string()),
    }
}

/// Prints `value` as compact JSON plus a trailing newline.
fn print_compact(value: &impl Serialize) -> i32 {
    match serde_json::to_string(value) {
        Ok(compact) => {
            println!("{compact}");
            0
        }
        Err(err) => crate::die(&err.to_string()),
    }
}

/// Reads `REDKU_WM_CALL_TIMEOUT` and returns the bound it names: `Ok(None)`
/// when unset, `Ok(Some(_))` when a positive Go duration, or `Err(exit)`
/// after dying on an invalid or non-positive value (byte-faithful to Go's
/// `invalid REDKU_WM_CALL_TIMEOUT %q`).
fn wm_call_timeout() -> Result<Option<Duration>, i32> {
    let raw = std::env::var("REDKU_WM_CALL_TIMEOUT").unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match parse_duration(raw) {
        Some(ns) if ns > 0 => Ok(Some(Duration::from_nanos(ns as u64))),
        _ => Err(crate::die(&format!(
            "invalid REDKU_WM_CALL_TIMEOUT {}",
            go_quote(raw)
        ))),
    }
}

/// Parses a Go `time.ParseDuration` string into signed nanoseconds, or `None`
/// for anything Go would reject. Grammar: optional sign, then one or more
/// `number+unit` groups (`1h30m`, `500ms`, `2s`, `1.5s`), units
/// `ns`, `us`/`µs`/`μs`, `ms`, `s`, `m`, `h`; `"0"` is zero.
fn parse_duration(input: &str) -> Option<i128> {
    let mut s = input.as_bytes();
    let mut neg = false;
    if let Some((&first, rest)) = s.split_first() {
        if first == b'-' || first == b'+' {
            neg = first == b'-';
            s = rest;
        }
    }
    if s == b"0" {
        return Some(0);
    }
    if s.is_empty() {
        return None;
    }
    let mut total: i128 = 0;
    while !s.is_empty() {
        // The next character must be [0-9.].
        if !(s[0] == b'.' || s[0].is_ascii_digit()) {
            return None;
        }
        // Consume [0-9]*.
        let (int_digits, rest) = leading_digits(s);
        let pre = !int_digits.is_empty();
        s = rest;
        // Consume (\.[0-9]*)?.
        let (frac_digits, rest) = if s.first() == Some(&b'.') {
            let (frac, after) = leading_digits(&s[1..]);
            (frac, after)
        } else {
            (&[][..], s)
        };
        let post = !frac_digits.is_empty();
        s = rest;
        if !pre && !post {
            return None; // no digits (e.g. ".s" or "-.s")
        }
        // Consume the unit: a run of characters that are neither [0-9] nor '.'.
        let mut i = 0;
        while i < s.len() && !(s[i] == b'.' || s[i].is_ascii_digit()) {
            i += 1;
        }
        if i == 0 {
            return None; // missing unit
        }
        let (unit_bytes, after) = s.split_at(i);
        s = after;
        let unit_ns: i128 = match unit_bytes {
            b"ns" => 1,
            b"us" | b"\xC2\xB5s" | b"\xCE\xBCs" => 1_000, // us / µs / μs
            b"ms" => 1_000_000,
            b"s" => 1_000_000_000,
            b"m" => 60 * 1_000_000_000,
            b"h" => 3600 * 1_000_000_000,
            _ => return None, // unknown unit
        };
        let int_value = digits_value(int_digits);
        let mut value = int_value.checked_mul(unit_ns)?;
        if !frac_digits.is_empty() {
            // Fraction, truncated toward zero exactly as Go's float multiply
            // plus uint64 cast lands for realistic fractions.
            let frac = digits_value(frac_digits);
            let scale = 10_i128.checked_pow(frac_digits.len() as u32)?;
            value = value.checked_add(frac.saturating_mul(unit_ns) / scale)?;
        }
        if neg {
            value = value.checked_neg()?;
        }
        total = total.checked_add(value)?;
    }
    if total > i64::MAX as i128 || total < i64::MIN as i128 {
        return None;
    }
    Some(total)
}

/// The run of leading ASCII digits, and the rest of the slice.
fn leading_digits(s: &[u8]) -> (&[u8], &[u8]) {
    let end = s.iter().take_while(|byte| byte.is_ascii_digit()).count();
    s.split_at(end)
}

/// The value of a digit run (no sign), 0 for an empty run.
fn digits_value(digits: &[u8]) -> i128 {
    digits
        .iter()
        .fold(0_i128, |acc, &d| acc * 10 + (d - b'0') as i128)
}

/// Go's `%q` for the string domain this CLI sees: a double-quoted literal
/// with `\"`, `\\` and the common control escapes, printable characters
/// otherwise verbatim. Rust's `{:?}` differs on non-ASCII and exotic control
/// bytes; those never appear in a duration or compositor name.
fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Switches the compositor: preview what the target cannot honour,
/// install its variant package through the host seam (or lay a
/// checkout's leaf scripts), lay its config down, then optionally
/// remove the outgoing compositor's packages.
fn wm_use(args: &[String]) -> i32 {
    let mut keep_previous = true;
    let mut rest: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--remove-previous" => keep_previous = false,
            "--keep-previous" => keep_previous = true,
            other => rest.push(other.to_string()),
        }
    }
    let Some(name) = rest.first() else {
        return crate::die("usage: redku wm use <name> [--keep-previous|--remove-previous]");
    };
    let name = name.clone();
    if !detect::providers().contains(&name.as_str()) {
        return crate::die(&format!(
            "unknown compositor {}; known: {}",
            go_quote(&name),
            detect::providers().join(", ")
        ));
    }
    let active = detect::detect().name;
    if name == active {
        println!(
            "{}",
            redku_i18n::tf("%s is already the compositor.", &[&name])
        );
        return 0;
    }
    let pkg = format!("redku-desktop-{name}");
    if let Err(err) = target_package_availability(&name, &pkg) {
        return crate::die(&err);
    }
    let store = std::path::PathBuf::from(crate::sys::config_home())
        .join("redku/desktop.json")
        .to_string_lossy()
        .into_owned();

    // A dry run, not an apply: asking the target what it cannot
    // honour must not author its config. Best-effort, since the
    // provider may not be installed yet.
    let dry = Client::open_named(&name).dry_run(&store);
    print_wm_switch_preview(&name, &active, &store, &dry);

    print_wm_previous_choice(&active, &name, keep_previous);

    // A checkout box installs nothing; a package box installs the
    // target first through the host package seam.
    if deployed_provider(&name) {
        if let Err(err) = sync_leaf_scripts(&name) {
            return crate::die(&redku_i18n::tf(
                "switched to %s but could not lay its desktop scripts (%v); run `redku deploy` before logging out",
                &[&name, &err],
            ));
        }
        println!(
            "{}",
            redku_i18n::tf(
                "%s is ready. Log out and pick %s at the greeter.",
                &[&name, &name]
            )
        );
    } else {
        let install_args = wm_switch_install_args(&pkg);
        let install_refs: Vec<&str> = install_args.iter().map(String::as_str).collect();
        if let Err(err) = crate::sys::sudo(&install_refs) {
            let out = format!("redku-desktop-{active}");
            if active.is_empty() || active == name || !package_installed(&out) {
                return crate::die(&redku_i18n::tf("could not install %s: %v", &[&pkg, &err]));
            }
            if let Err(err) = crate::sys::sudo(&["redku-host", "pkg", "remove", &out]) {
                return crate::die(&redku_i18n::tf(
                    "could not install %s, and could not remove %s first: %v",
                    &[&pkg, &out, &err],
                ));
            }
            if let Err(err) = crate::sys::sudo(&install_refs) {
                return crate::die(&redku_i18n::tf(
                    "could not install %s after removing %s: %v",
                    &[&pkg, &out, &err],
                ));
            }
        }
        println!(
            "{}",
            redku_i18n::tf(
                "Installed %s; %s is the compositor at the next login.",
                &[&pkg, &name]
            )
        );
    }

    // The switch is not complete until the target's config is
    // laid down, and before any removal, so a refusal there still
    // leaves a working desktop.
    if crate::sys::exists(&crate::sys::base_config_dir()) {
        if let Err(err) = lay_switch_config() {
            return crate::die(&redku_i18n::tf(
                "installed %s but could not lay its config down (%v); run `redku materialize` before logging out",
                &[&pkg, &err],
            ));
        }
        println!(
            "{}",
            redku_i18n::tf(
                "Laid down the %s config; log out and pick %s at the greeter.",
                &[&name, &name]
            )
        );
    }

    if !keep_previous && !active.is_empty() && active != name {
        remove_previous_compositor(&active, &name);
    }
    0
}

/// Materialize lays the shipped tree, doctor reconciles the rest.
/// A reconciler that could not finish is worth saying, not failing.
fn lay_switch_config() -> Result<(), String> {
    crate::updater::materialize::materialize()?;
    if let Err(err) = crate::doctor::run(&[], &crate::doctor::Hooks::default()) {
        println!(
            "{}",
            redku_i18n::tf(
                "  Some post-switch checks did not finish (%v); run `redku doctor` after logging in.",
                &[&err]
            )
        );
    }
    Ok(())
}

/// Whether a provider is usable without its package: caps
/// answers, its config tree exists, and its session is real.
fn deployed_provider(name: &str) -> bool {
    if Client::open_named(name).caps().is_err() {
        return false;
    }
    let dir = detect::config_dir_of(name);
    if dir.is_empty() {
        return false;
    }
    let tree = std::path::PathBuf::from(crate::sys::config_home()).join(&dir);
    if !tree.exists() {
        return false;
    }
    detect::session_ready(name)
}

/// Lays a checkout box's target leaf scripts into ~/.local/bin.
/// Additive on purpose; only on a genuine checkout.
fn sync_leaf_scripts(name: &str) -> Result<(), String> {
    let Some(repo) = crate::sys::resolve_repo() else {
        return Ok(());
    };
    let src = std::path::PathBuf::from(&repo).join(detect::leaf_scripts_dir(name));
    if !src.exists() {
        return Ok(());
    }
    let bindir = std::path::PathBuf::from(crate::sys::home()).join(".local/bin");
    let mut entries: Vec<_> = std::fs::read_dir(&src)
        .map_err(|err| err.to_string())?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
            || !file_name.starts_with("redku-")
        {
            continue;
        }
        crate::sys::copy_file(
            &entry.path().to_string_lossy(),
            &bindir.join(&file_name).to_string_lossy(),
        )
        .map_err(|err| format!("lay {file_name}: {err}"))?;
    }
    Ok(())
}

fn print_wm_previous_choice(active: &str, incoming: &str, keep: bool) {
    if active.is_empty() || active == incoming {
        return;
    }
    match redku_wm::reclaim::reclaim(active, incoming) {
        Ok(rs) if rs.removable => {
            if keep {
                println!(
                    "{}",
                    redku_i18n::tf(
                        "  Keeping %s: switch back with no download, at the cost of %d packages (%s) staying on disk.",
                        &[&active, &rs.count, &human_size(rs.size)]
                    )
                );
            } else {
                println!(
                    "{}",
                    redku_i18n::tf(
                        "  Removing %s: frees %d packages (%s) and drops its session entry; switching back later reinstalls them.",
                        &[&active, &rs.count, &human_size(rs.size)]
                    )
                );
            }
        }
        _ => {
            println!(
                "{}",
                redku_i18n::tf(
                    "  Nothing to remove: no installed %s packages can be reclaimed, so switching back costs nothing.",
                    &[&active]
                )
            );
        }
    }
}

fn remove_previous_compositor(active: &str, incoming: &str) {
    let rs = match redku_wm::reclaim::reclaim(active, incoming) {
        Ok(rs) => rs,
        Err(err) => {
            println!(
                "{}",
                redku_i18n::tf(
                    "Switched, but %s could not be measured for removal: %v",
                    &[&active, &err.to_string()]
                )
            );
            return;
        }
    };
    if !rs.removable {
        return;
    }
    if let Err(err) = redku_wm::reclaim::verify_removal(&rs) {
        println!(
            "{}",
            redku_i18n::tf(
                "Switched, but %s was kept: %v",
                &[&active, &err.to_string()]
            )
        );
        return;
    }
    let mut argv: Vec<&str> = vec!["redku-host", "pkg", "remove"];
    argv.extend(rs.targets.iter().map(String::as_str));
    if let Err(err) = crate::sys::sudo(&argv) {
        println!(
            "{}",
            redku_i18n::tf(
                "Switched, but %s could not be removed: %v",
                &[&active, &err]
            )
        );
        return;
    }
    println!(
        "{}",
        redku_i18n::tf(
            "Removed %s: reclaimed %d packages (%s).",
            &[&active, &rs.count, &human_size(rs.size)]
        )
    );
}

fn human_size(n: i64) -> String {
    if n >= (1 << 30) {
        format!("{:.2} GiB", n as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.2} MiB", n as f64 / (1u64 << 20) as f64)
    }
}

fn print_wm_switch_preview(
    name: &str,
    active: &str,
    store: &str,
    dry: &Result<redku_wm::protocol::ApplyReport, WmError>,
) {
    println!("{}", redku_i18n::tf("Preview: switch to %s", &[&name]));
    let kb = store_keybind_count(store);
    if kb > 0 {
        println!(
            "{}",
            redku_i18n::tf(
                "  Keybinds: %d carry over unchanged (compositor-neutral).",
                &[&kb]
            )
        );
    }
    println!(
        "{}",
        redku_i18n::t(
            "  Settings: every desktop.* setting carries over; the target honours what it can."
        )
    );
    match dry {
        Err(_) => {
            println!(
                "{}",
                redku_i18n::tf(
                    "  Unavailable features: install %s to preview the exact list.",
                    &[&format!("redku-desktop-{name}")]
                )
            );
        }
        Ok(report) if report.unhonored.is_empty() => {
            println!(
                "{}",
                redku_i18n::tf(
                    "  Unavailable features: none; %s honours every current setting.",
                    &[&name]
                )
            );
        }
        Ok(report) => {
            println!("{}", redku_i18n::tf("  Unavailable on %s:", &[&name]));
            for unhonored in &report.unhonored {
                println!("    - {}: {}", unhonored.key, unhonored.reason);
            }
        }
    }
    if !active.is_empty() && active != name {
        println!(
            "{}",
            redku_i18n::tf(
                "  Your wm.%s.* settings stay in the store and return if you switch back.",
                &[&active]
            )
        );
    }
}

fn store_keybind_count(store: &str) -> usize {
    let Ok(bytes) = std::fs::read(store) else {
        return 0;
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return 0;
    };
    let desktop = doc.get("desktop");
    let count = |key: &str| -> usize {
        match desktop.and_then(|d| d.get(key)) {
            Some(serde_json::Value::Array(arr)) => arr.len(),
            Some(serde_json::Value::Object(obj)) => obj.len(),
            _ => 0,
        }
    };
    count("keybinds") + count("keybindRebinds")
}

/// The switch install argv: the host package seam with the
/// switch-safe overwrite glob preserved.
fn wm_switch_install_args(pkg: &str) -> Vec<String> {
    vec![
        "redku-host".to_string(),
        "pkg".to_string(),
        "install".to_string(),
        "--overwrite".to_string(),
        crate::updater::update::REDKU_OVERWRITE_GLOB.to_string(),
        pkg.to_string(),
    ]
}

fn target_package_availability(name: &str, pkg: &str) -> Result<(), String> {
    if package_available(pkg) {
        return Ok(());
    }
    let reason = package_unavailable_reason(pkg);
    if !reason.is_empty() {
        return Err(redku_i18n::tf("cannot switch to %s: %s", &[&name, &reason]));
    }
    Err(redku_i18n::tf(
        "cannot switch to %s yet: %s is unavailable on this host",
        &[&name, &pkg],
    ))
}

fn package_available(pkg: &str) -> bool {
    crate::sys::run_out("redku-host", &["pkg", "available", pkg]).is_ok()
}

fn package_unavailable_reason(pkg: &str) -> String {
    match crate::sys::run_out("redku-host", &["pkg", "why", pkg]) {
        Ok(out) => out.trim().to_string(),
        Err(_) => String::new(),
    }
}

fn package_installed(pkg: &str) -> bool {
    crate::sys::run_out("redku-host", &["pkg", "installed", pkg]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wm_usage_matches_go() {
        assert!(
            WM_USAGE.starts_with("Usage: redku wm <command>\n\n  status"),
            "{WM_USAGE:?}"
        );
        assert!(
            WM_USAGE.ends_with(
                "  locks             print each keyboard's Caps and Num Lock flags (JSON)\n"
            ),
            "{WM_USAGE:?}"
        );
        assert!(WM_USAGE.contains(
            "  act <id> [args]   dispatch a window-manager action through the provider\n"
        ));
        assert!(WM_USAGE
            .contains("  session           print the provider's wayland-session desktop entry\n"));
    }

    #[test]
    fn bare_wm_prints_usage_and_exits_2() {
        assert_eq!(run(&[]), 2);
    }

    #[test]
    fn unknown_wm_command_exits_1() {
        assert_eq!(run(&["bogus".to_string()]), 1);
    }

    #[test]
    fn act_without_an_action_exits_1() {
        assert_eq!(run(&["act".to_string()]), 1);
    }

    #[test]
    fn use_unknown_compositor_exits_1() {
        assert_eq!(run(&["use".to_string(), "boguswm".to_string()]), 1);
        assert_eq!(run(&["use".to_string()]), 1);
    }

    #[test]
    fn collect_reset_paths_is_sorted_dedup_union() {
        assert_eq!(
            collect_reset_paths(),
            vec![
                "hypr/modules",
                "hypr/monitors_user.lua",
                "hypr/rebinds.lua",
                "hypr/settings.lua",
                "hypr/settings_window.lua",
                "hypr/user.lua",
                "redku/user_edits/hypr/rebinds.lua",
                "redku/user_edits/hypr/settings.lua",
                "redku/user_edits/hypr/settings_window.lua",
            ]
        );
    }

    #[test]
    fn handles_forward_the_seam_verbatim() {
        // `redku wm handles` prints exactly what the seam resolves, one
        // variable per line; the handle names themselves are the seam's
        // contract, pinned in rust/wm/detect.rs. The CLI must not re-derive or
        // filter them, so here it only asserts the shape every caller relies
        // on: non-empty, environment-variable-shaped entries.
        let handles = collect_handles();
        assert!(!handles.is_empty(), "the seam resolves at least one handle");
        for name in &handles {
            assert!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "handle {name:?} is not environment-variable shaped"
            );
        }
    }

    #[test]
    fn config_payload_shape_matches_go() {
        let payload = config_payload("hyprland", Vec::new());
        assert_eq!(payload.name, "hyprland");
        assert_eq!(payload.dir, "hypr");
        assert_eq!(payload.seeds.len(), 4);
        assert!(payload
            .user_owned
            .contains(&"hypr/monitors_user.lua".to_string()));
        assert!(payload.generated.is_empty());
        // Field order and names are the JSON contract scripts read.
        let pretty = serde_json::to_string_pretty(&payload).unwrap();
        assert!(
            pretty.starts_with("{\n  \"name\": \"hyprland\",\n  \"dir\": \"hypr\","),
            "{pretty:?}"
        );
        assert!(pretty.contains("\"userOwned\""));
        assert!(pretty.contains("\"generated\": []"));
    }

    #[test]
    fn act_exit_codes_map_the_seam_errors() {
        assert_eq!(act_exit_code(&WmError::NoProvider), 3);
        assert_eq!(act_exit_code(&WmError::Unsupported("x".into())), 4);
        assert_eq!(act_exit_code(&WmError::Provider("boom".into())), 1);
    }

    #[test]
    fn parse_duration_accepts_go_forms() {
        assert_eq!(parse_duration("2s"), Some(2_000_000_000));
        assert_eq!(parse_duration("500ms"), Some(500_000_000));
        assert_eq!(parse_duration("1m"), Some(60_000_000_000));
        assert_eq!(parse_duration("1h30m"), Some(5_400_000_000_000));
        assert_eq!(parse_duration("1.5s"), Some(1_500_000_000));
        assert_eq!(parse_duration("0"), Some(0));
        assert_eq!(parse_duration("250µs"), Some(250_000));
    }

    #[test]
    fn parse_duration_rejects_garbage() {
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("abc"), None);
        assert_eq!(parse_duration("5"), None); // missing unit
        assert_eq!(parse_duration(".s"), None);
        assert_eq!(parse_duration("2x"), None); // unknown unit
        assert_eq!(parse_duration("-1s"), Some(-1_000_000_000)); // parses, caller rejects <= 0
    }

    fn install_fake_wm_host() -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = crate::sys::testenv::temp_dir("fake-wm-host");
        let body = r#"#!/bin/sh
printf '%s\n' "$*" >> "$REDKU_HOST_LOG"
case "$2" in
  available)
    [ "$REDKU_HOST_AVAILABLE" = "1" ]
    ;;
  why)
    if [ -n "$REDKU_HOST_REASON" ]; then
      printf '%s\n' "$REDKU_HOST_REASON"
      exit 0
    fi
    exit 3
    ;;
  installed)
    exit 0
    ;;
  *)
    exit 64
    ;;
esac
"#;
        let host = dir.join("redku-host");
        std::fs::write(&host, body).unwrap();
        std::fs::set_permissions(&host, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    #[test]
    fn target_package_availability_reports_host_reason() {
        let _lock = crate::sys::testenv::env_lock();
        let dir = install_fake_wm_host();
        let log = dir.join("calls");
        let reason = "Redku's Hyprland needs GCC 15 and Void still ships GCC 14.";
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_HOST_LOG", &log.to_string_lossy()),
            ("REDKU_HOST_AVAILABLE", "0"),
            ("REDKU_HOST_REASON", reason),
            (
                "PATH",
                &format!(
                    "{}:{}",
                    dir.to_string_lossy(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
        ]);
        let err = target_package_availability("hyprland", "redku-desktop-hyprland").unwrap_err();
        assert!(err.contains(reason), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls,
            "pkg available redku-desktop-hyprland\npkg why redku-desktop-hyprland\n"
        );
    }

    #[test]
    fn wm_switch_package_checks_and_install_args() {
        let _lock = crate::sys::testenv::env_lock();
        let dir = install_fake_wm_host();
        let log = dir.join("calls");
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_HOST_LOG", &log.to_string_lossy()),
            ("REDKU_HOST_AVAILABLE", "1"),
            (
                "PATH",
                &format!(
                    "{}:{}",
                    dir.to_string_lossy(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
        ]);
        target_package_availability("hyprland", "redku-desktop-hyprland").unwrap();
        assert!(package_installed("redku-desktop-current"));
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls,
            "pkg available redku-desktop-hyprland\npkg installed redku-desktop-current\n"
        );
        assert_eq!(
            wm_switch_install_args("redku-desktop-hyprland"),
            vec![
                "redku-host",
                "pkg",
                "install",
                "--overwrite",
                crate::updater::update::REDKU_OVERWRITE_GLOB,
                "redku-desktop-hyprland",
            ]
        );
    }

    #[test]
    fn store_keybind_count_cases() {
        let dir = crate::sys::testenv::temp_dir("wm-store-count");
        let store = dir.join("desktop.json");
        std::fs::write(
            &store,
            r#"{"desktop":{"keybinds":[1,2],"keybindRebinds":{"a":"b"}}}"#,
        )
        .unwrap();
        assert_eq!(store_keybind_count(&store.to_string_lossy()), 3);
        std::fs::write(&store, r#"{"desktop":{}}"#).unwrap();
        assert_eq!(store_keybind_count(&store.to_string_lossy()), 0);
        assert_eq!(store_keybind_count("/nonexistent/store.json"), 0);
    }

    #[test]
    fn human_size_cases() {
        assert_eq!(human_size(1 << 20), "1.00 MiB");
        assert_eq!(human_size(3 << 30), "3.00 GiB");
    }

    #[test]
    fn go_quote_matches_go_for_ascii() {
        assert_eq!(go_quote("bogus"), "\"bogus\"");
        assert_eq!(go_quote("hyprland"), "\"hyprland\"");
        assert_eq!(go_quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(go_quote("a\nb"), "\"a\\nb\"");
    }
}
