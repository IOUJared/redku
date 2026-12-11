//! Building a compositor plugin on this box. One builder serves deploy,
//! the Plugins page Rebuild, the doctor's converge, and Add from any git
//! repository. The recipe is the upstream hyprpm.toml; the result lands
//! under the user tier with its .abi and a receipt. Mirrors
//! `ryoku/wm/hyprland/config_plugins_build.go`.
//!
//! The build steps run `sh -c` exactly as the manifest declares — the
//! trust surface is the plugin repository's own, unchanged by the port.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use toml::Value as TomlValue;

use crate::config_plugins_tier::{
    abi_sidecar, bundled_by_id, detect_settings, headers_abi, load_enabled_plugins, local_receipts,
    plugin_copies, read_receipt, receipt_def, short_commit, toolchain, unload_plugin_copies,
    user_plugin_dir, write_receipt, HyprAbi, PluginDef, PluginReceipt, SHARED_RECIPE_DIR,
};
use crate::config_store::{
    atomic_write, border_follows_palette, desktop_store_path, load_store, write_overlay_lua,
};
use crate::session::Compositor;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HyprpmPlugin {
    pub description: String,
    pub output: String,
    pub build: Vec<String>,
    /// Redku extension: a directory the build fills beside the .so.
    pub assets: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HyprpmManifest {
    pub name: String,
    /// [hyprland commit, plugin commit] pairs.
    pub pins: Vec<Vec<String>>,
    pub plugins: HashMap<String, HyprpmPlugin>,
    /// Plugin tables in document order.
    pub order: Vec<String>,
}

impl HyprpmManifest {
    pub fn pin_for(&self, hyprland_commit: &str) -> String {
        for pair in &self.pins {
            if pair.len() == 2 && pair[0] == hyprland_commit {
                return pair[1].clone();
            }
        }
        String::new()
    }
}

pub fn parse_hyprpm_manifest(text: &str) -> Result<HyprpmManifest, String> {
    let table: toml::Table = text.parse().map_err(|err| format!("hyprpm.toml: {err}"))?;
    let mut manifest = HyprpmManifest::default();
    for (name, value) in &table {
        let TomlValue::Table(repo_table) = value else {
            continue;
        };
        if name == "repository" {
            manifest.name = repo_table
                .get("name")
                .and_then(TomlValue::as_str)
                .unwrap_or_default()
                .to_string();
            if let Some(pins) = repo_table.get("commit_pins") {
                manifest.pins =
                    parse_pins(pins).map_err(|err| format!("hyprpm.toml [repository]: {err}"))?;
            }
            continue;
        }
        let plugin = parse_plugin_table(name, repo_table)?;
        if plugin.output.is_empty() {
            continue;
        }
        manifest.order.push(name.clone());
        manifest.plugins.insert(name.clone(), plugin);
    }
    if manifest.plugins.is_empty() {
        return Err("hyprpm.toml declares no plugin (no table with an output)".to_string());
    }
    Ok(manifest)
}

fn parse_pins(value: &TomlValue) -> Result<Vec<Vec<String>>, String> {
    let Some(items) = value.as_array() else {
        return Err("commit_pins must be an array".to_string());
    };
    let mut pins = Vec::new();
    for item in items {
        let Some(pair) = item.as_array() else {
            return Err("commit pin must be a pair".to_string());
        };
        let mut strings = Vec::new();
        for part in pair {
            strings.push(
                part.as_str()
                    .ok_or_else(|| "commit pin entries must be strings".to_string())?
                    .to_string(),
            );
        }
        pins.push(strings);
    }
    Ok(pins)
}

fn parse_plugin_table(name: &str, table: &toml::Table) -> Result<HyprpmPlugin, String> {
    let wrap = |err: String| format!("hyprpm.toml [{name}]: {err}");
    let string_field = |key: &str| -> Result<String, String> {
        match table.get(key) {
            None => Ok(String::new()),
            Some(TomlValue::String(text)) => Ok(text.clone()),
            Some(_) => Err(wrap(format!("{key} must be a string"))),
        }
    };
    let build = match table.get("build") {
        None => Vec::new(),
        Some(TomlValue::Array(items)) => {
            let mut steps = Vec::new();
            for item in items {
                match item.as_str() {
                    Some(step) => steps.push(step.to_string()),
                    None => return Err(wrap("build steps must be strings".to_string())),
                }
            }
            steps
        }
        Some(_) => return Err(wrap("build must be an array".to_string())),
    };
    Ok(HyprpmPlugin {
        description: string_field("description")?,
        output: string_field("output")?,
        build,
        assets: string_field("assets")?,
    })
}

pub fn read_manifest(dir: &Path) -> Result<HyprpmManifest, String> {
    match std::fs::read_to_string(dir.join("hyprpm.toml")) {
        Ok(text) => parse_hyprpm_manifest(&text),
        Err(_) => Err(format!(
            "no hyprpm.toml in {}: a Hyprland plugin repository declares its builds there",
            dir.display()
        )),
    }
}

fn tip_manifest(dir: &Path) -> Result<HyprpmManifest, String> {
    let text = git_out(dir, &["show", "origin/HEAD:hyprpm.toml"]);
    if text.is_empty() {
        return read_manifest(dir);
    }
    parse_hyprpm_manifest(&text)
}

pub fn src_cache_dir() -> PathBuf {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(base) if !base.is_empty() => {
            PathBuf::from(base).join("redku").join("hypr-plugins-src")
        }
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".cache")
            .join("redku")
            .join("hypr-plugins-src"),
    }
}

/// Names a clone dir after its URL: host and path, nothing else.
pub fn repo_slug(url: &str) -> String {
    let mut slug = url.trim().to_string();
    if let Some(stripped) = slug.strip_suffix('/') {
        slug = stripped.to_string();
    }
    if let Some(stripped) = slug.strip_suffix(".git") {
        slug = stripped.to_string();
    }
    for prefix in ["https://", "http://", "ssh://", "git@", "git://"] {
        if let Some(stripped) = slug.strip_prefix(prefix) {
            slug = stripped.to_string();
        }
    }
    slug.replace(['/', ':', '@'], "-")
        .trim_matches('-')
        .to_string()
}

fn run_logged(
    dir: Option<&Path>,
    log: &mut dyn Write,
    program: &str,
    args: &[&str],
    extra_env: &[(&str, String)],
) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    if let Some(dir) = dir {
        if !dir.as_os_str().is_empty() {
            command.current_dir(dir);
        }
    }
    command.env("GIT_TERMINAL_PROMPT", "0");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.output().map_err(|err| err.to_string())?;
    let _ = log.write_all(&output.stdout);
    let _ = log.write_all(&output.stderr);
    if output.status.success() {
        Ok(())
    } else {
        Err(output.status.to_string())
    }
}

fn git_run(dir: &Path, log: &mut dyn Write, args: &[&str]) -> Result<(), String> {
    run_logged(Some(dir), log, "git", args, &[])
}

fn git_out(dir: &Path, args: &[&str]) -> String {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if !dir.as_os_str().is_empty() {
        command.current_dir(dir);
    }
    match command.output() {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => String::new(),
    }
}

/// Clones a plugin repository into the source cache or fetches an
/// existing clone. Full history, since a pin may point behind tip.
pub fn fetch_repo(url: &str, log: &mut dyn Write) -> Result<PathBuf, String> {
    let slug = repo_slug(url);
    if slug.is_empty() {
        return Err(format!("not a git URL: {url:?}"));
    }
    let dir = src_cache_dir().join(&slug);
    if dir.join(".git").exists() {
        let _ = writeln!(log, "fetching {url}");
        git_run(
            &dir,
            log,
            &["fetch", "--tags", "--prune", "--quiet", "origin"],
        )
        .map_err(|err| format!("git fetch {url}: {err}"))?;
        return Ok(dir);
    }
    std::fs::create_dir_all(src_cache_dir()).map_err(|err| err.to_string())?;
    let _ = writeln!(log, "cloning {url}");
    if let Err(err) = run_logged(
        None,
        log,
        "git",
        &["clone", "--quiet", url, &dir.to_string_lossy()],
        &[],
    ) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("git clone {url}: {err}"));
    }
    Ok(dir)
}

fn checkout_for(
    dir: &Path,
    manifest: &HyprpmManifest,
    hyprland_commit: &str,
    log: &mut dyn Write,
) -> Result<String, String> {
    let pinned = manifest.pin_for(hyprland_commit);
    let reference = if pinned.is_empty() {
        let mut head = git_out(
            dir,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        );
        if head.is_empty() {
            head = "origin/HEAD".to_string();
        }
        let _ = writeln!(
            log,
            "no pin for Hyprland {} in hyprpm.toml; building {head}",
            short_commit(hyprland_commit)
        );
        head
    } else {
        let _ = writeln!(
            log,
            "pinned to {} for Hyprland {}",
            short_commit(&pinned),
            short_commit(hyprland_commit)
        );
        pinned
    };
    git_run(
        dir,
        log,
        &["checkout", "--quiet", "--force", "--detach", &reference],
    )
    .map_err(|err| format!("git checkout {reference}: {err}"))?;
    Ok(git_out(dir, &["rev-parse", "HEAD"]))
}

/// The repository a dev box deploys from: flag, env, then deploy.sh's
/// recorded pointer.
pub fn checkout_root(flag: &str) -> String {
    if !flag.is_empty() {
        return flag.to_string();
    }
    if let Ok(repo) = std::env::var("REDKU_REPO") {
        if !repo.is_empty() {
            return repo;
        }
    }
    let state = match std::env::var_os("XDG_STATE_HOME") {
        Some(base) if !base.is_empty() => PathBuf::from(base),
        _ => Path::new(&std::env::var("HOME").unwrap_or_default())
            .join(".local")
            .join("state"),
    };
    match std::fs::read_to_string(state.join("redku").join("repo")) {
        Ok(body) => body.trim().to_string(),
        Err(_) => String::new(),
    }
}

/// The source of a Redku-authored plugin: the checkout when this box
/// deploys from one, else the copy the package ships.
pub fn local_source_dir(def: &PluginDef, checkout: &str) -> (PathBuf, bool) {
    if !checkout.is_empty() {
        let candidate = Path::new(checkout).join(&def.local);
        if candidate.join("hyprpm.toml").exists() {
            return (candidate, true);
        }
    }
    let candidate = Path::new(SHARED_RECIPE_DIR).join(&def.id);
    if candidate.join("hyprpm.toml").exists() {
        return (candidate, true);
    }
    (PathBuf::new(), false)
}

fn newest_mtime(dir: &Path) -> SystemTime {
    fn walk(path: &Path, newest: &mut SystemTime) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                let name = entry.file_name();
                if name == ".git" || name == "build" || name == "out" {
                    continue;
                }
                walk(&entry_path, newest);
            } else if let Ok(metadata) = entry.metadata() {
                if let Ok(modified) = metadata.modified() {
                    if modified > *newest {
                        *newest = modified;
                    }
                }
            }
        }
    }
    let mut newest = SystemTime::UNIX_EPOCH;
    walk(dir, &mut newest);
    newest
}

fn run_build_steps(dir: &Path, steps: &[String], log: &mut dyn Write) -> Result<(), String> {
    if steps.is_empty() {
        return Err("hyprpm.toml lists no build steps".to_string());
    }
    let jobs = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);
    for step in steps {
        let _ = writeln!(log, "$ {step}");
        run_logged(
            Some(dir),
            log,
            "sh",
            &["-c", step],
            &[
                ("MAKEFLAGS", format!("-j{jobs}")),
                ("CMAKE_BUILD_PARALLEL_LEVEL", jobs.to_string()),
            ],
        )
        .map_err(|_| format!("build step failed: {step}"))?;
    }
    Ok(())
}

/// Drops what an earlier build left in a plugin's tree.
fn pristine_source(dir: &Path, output: &str, log: &mut dyn Write) -> Result<(), String> {
    if dir.join(".git").exists() {
        git_run(dir, log, &["clean", "-ffdxq"])
            .map_err(|err| format!("git clean {}: {err}", dir.display()))?;
        if dir.join(".gitmodules").exists() {
            let _ = git_run(
                dir,
                log,
                &[
                    "submodule",
                    "foreach",
                    "--quiet",
                    "--recursive",
                    "git",
                    "clean",
                    "-ffdxq",
                ],
            );
        }
        return Ok(());
    }
    if !output.is_empty() {
        match std::fs::remove_file(dir.join(output)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    fn remove_objects(dir: &Path) -> Result<(), String> {
        for entry in std::fs::read_dir(dir)
            .map_err(|err| err.to_string())?
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                remove_objects(&path)?;
            } else if path.extension().is_some_and(|ext| ext == "o") {
                std::fs::remove_file(&path).map_err(|err| err.to_string())?;
            }
        }
        Ok(())
    }
    remove_objects(dir)
}

/// The Hyprland commit baked into a .so when it is not `commit` ("" when
/// it matches or names no commit).
pub fn foreign_hyprland(so: &Path, commit: &str) -> String {
    let Ok(bytes) = std::fs::read(so) else {
        return String::new();
    };
    if commit.is_empty() || contains_bytes(&bytes, commit.as_bytes()) {
        return String::new();
    }
    commit_literal_regex()
        .captures(&bytes)
        .map(|captures| String::from_utf8_lossy(&captures[1]).into_owned())
        .unwrap_or_default()
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn commit_literal_regex() -> &'static regex::bytes::Regex {
    static RE: std::sync::OnceLock<regex::bytes::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::bytes::Regex::new(r"(?:^|[^0-9a-f])([0-9a-f]{40})(?:[^0-9a-f]|$)").unwrap()
    })
}

/// Lays a built .so into the user tier with its .abi receipt, to a fresh
/// inode: truncating a mapped .so crashes the compositor.
fn install_so(built: &Path, id: &str, abi: &HyprAbi) -> Result<PathBuf, String> {
    let _ = std::process::Command::new("strip")
        .args(["--strip-unneeded", &built.to_string_lossy()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let body = std::fs::read(built).map_err(|err| {
        format!(
            "build produced no {}: {err}",
            built.file_name().unwrap_or_default().to_string_lossy()
        )
    })?;
    let dst = user_plugin_dir().join(format!("{id}.so"));
    atomic_write(&dst, &body, 0o755)?;
    atomic_write(
        &abi_sidecar(&dst),
        format!("{}\n", abi.string()).as_bytes(),
        0o644,
    )?;
    Ok(dst)
}

/// Replaces dst with a copy of src (.git and build outputs skipped).
pub fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let _ = std::fs::remove_dir_all(dst);
    fn copy_into(src: &Path, dst: &Path, root: &Path) -> Result<(), String> {
        for entry in std::fs::read_dir(src)
            .map_err(|err| err.to_string())?
            .flatten()
        {
            let path = entry.path();
            let name = entry.file_name();
            let is_dir = path.is_dir();
            if is_dir && (name == ".git" || name == "build" || name == "out") && path != root {
                continue;
            }
            let target = dst.join(&name);
            if is_dir {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .mode(0o755)
                    .create(&target)
                    .map_err(|err| err.to_string())?;
                copy_into(&path, &target, root)?;
            } else {
                let metadata = entry.metadata().map_err(|err| err.to_string())?;
                if !metadata.is_file() {
                    continue;
                }
                let body = std::fs::read(&path).map_err(|err| err.to_string())?;
                std::fs::write(&target, body).map_err(|err| err.to_string())?;
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &target,
                    std::fs::Permissions::from_mode(metadata.mode() & 0o777),
                );
            }
        }
        Ok(())
    }
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .mode(0o755)
        .recursive(true)
        .create(dst)
        .map_err(|err| err.to_string())?;
    copy_into(src, dst, src)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BuildResult {
    pub built: Vec<String>,
    pub skipped: Vec<String>,
    pub failed: std::collections::BTreeMap<String, String>,
}

struct BuildJob {
    def: PluginDef,
    reason: String,
}

/// Runs a set of build jobs, sharing one fetch per repository.
fn build_plugins(
    c: &dyn Compositor,
    jobs: &[BuildJob],
    checkout: &str,
    log: &mut dyn Write,
) -> BuildResult {
    let mut result = BuildResult {
        built: Vec::new(),
        skipped: Vec::new(),
        failed: std::collections::BTreeMap::new(),
    };
    let (hdr, hdr_tag) = headers_abi();
    if !hdr.ok() {
        for job in jobs {
            result.failed.insert(
                job.def.id.clone(),
                "Hyprland headers not found (install the hyprland package)".to_string(),
            );
        }
        return result;
    }
    let mut fetched: HashMap<String, PathBuf> = HashMap::new();
    for job in jobs {
        let def = &job.def;
        let _ = writeln!(log, "== {} ({})", def.id, job.reason);
        let mut commit = String::new();
        if !def.repo.is_empty() {
            match repo_dir_for(&def.repo, &mut fetched, log) {
                Ok(_) => {}
                Err(err) => {
                    result.failed.insert(def.id.clone(), err);
                    continue;
                }
            }
        }
        let dir = if !def.repo.is_empty() {
            fetched.get(&def.repo).cloned().unwrap_or_default()
        } else if !def.local.is_empty() {
            let (src, found) = local_source_dir(def, checkout);
            if !found {
                result.failed.insert(
                    def.id.clone(),
                    format!("source not found (no checkout and nothing under {SHARED_RECIPE_DIR})"),
                );
                continue;
            }
            let target = src_cache_dir().join(format!("local-{}", def.id));
            if let Err(err) = copy_tree(&src, &target) {
                result.failed.insert(def.id.clone(), err);
                continue;
            }
            commit = git_out(&src, &["rev-parse", "HEAD"]);
            target
        } else {
            result
                .failed
                .insert(def.id.clone(), "no source to build from".to_string());
            continue;
        };
        let mut manifest = match tip_manifest(&dir) {
            Ok(manifest) => manifest,
            Err(err) => {
                result.failed.insert(def.id.clone(), err);
                continue;
            }
        };
        if !def.repo.is_empty() {
            match checkout_for(&dir, &manifest, &hdr.commit, log) {
                Ok(checked_out) => commit = checked_out,
                Err(err) => {
                    result.failed.insert(def.id.clone(), err);
                    continue;
                }
            }
            manifest = match read_manifest(&dir) {
                Ok(manifest) => manifest,
                Err(err) => {
                    result.failed.insert(def.id.clone(), err);
                    continue;
                }
            };
        }
        let Some(plugin) = manifest.plugins.get(&def.plugin).cloned() else {
            result.failed.insert(
                def.id.clone(),
                format!("hyprpm.toml has no [{}]", def.plugin),
            );
            continue;
        };
        if let Err(err) = pristine_source(&dir, &plugin.output, log) {
            result.failed.insert(def.id.clone(), err);
            continue;
        }
        if let Err(err) = run_build_steps(&dir, &plugin.build, log) {
            result.failed.insert(def.id.clone(), err);
            continue;
        }
        let built_path = dir.join(&plugin.output);
        if let Some(other) = foreign_marker(&built_path, &hdr.commit) {
            result.failed.insert(
                def.id.clone(),
                format!(
                    "the build came out for Hyprland {}, not the installed {}; kept the old copy",
                    short_commit(&other),
                    short_commit(&hdr.commit)
                ),
            );
            continue;
        }
        let so = match install_so(&built_path, &def.id, &hdr) {
            Ok(so) => so,
            Err(err) => {
                result.failed.insert(def.id.clone(), err);
                continue;
            }
        };
        if !plugin.assets.is_empty() {
            if let Err(err) = copy_tree(&dir.join(&plugin.assets), &user_plugin_dir().join(&def.id))
            {
                result.failed.insert(def.id.clone(), err);
                continue;
            }
        }
        let prior = read_receipt(&def.id);
        let mut receipt = PluginReceipt {
            id: def.id.clone(),
            name: def.name.clone(),
            desc: def.desc.clone(),
            repo: def.repo.clone(),
            local: def.local.clone(),
            plugin: def.plugin.clone(),
            commit: commit.clone(),
            hyprland: hdr_tag.clone(),
            built_at: rfc3339_now(),
            loaded: prior.as_ref().map(|p| p.loaded.clone()).unwrap_or_default(),
            settings: prior
                .as_ref()
                .map(|p| p.settings.clone())
                .unwrap_or_default(),
        };
        if receipt.desc.is_empty() {
            receipt.desc = plugin.description.clone();
        }
        if bundled_by_id(&def.id).is_none() {
            receipt.settings =
                detect_settings(c, &so, false, &receipt.settings).unwrap_or_default();
        }
        if let Err(err) = write_receipt(&receipt) {
            result.failed.insert(def.id.clone(), err);
            continue;
        }
        let _ = writeln!(log, "installed {}", so.display());
        result.built.push(def.id.clone());
    }
    result
}

fn foreign_marker(built: &Path, commit: &str) -> Option<String> {
    let found = foreign_hyprland(built, commit);
    if found.is_empty() {
        None
    } else {
        Some(found)
    }
}

fn rfc3339_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    format_rfc3339_utc(seconds)
}

fn format_rfc3339_utc(epoch_seconds: i64) -> String {
    // Civil-from-days (Howard Hinnant's algorithm), UTC.
    let days = epoch_seconds.div_euclid(86400);
    let secs = epoch_seconds.rem_euclid(86400);
    let (hour, minute, second) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn repo_dir_for(
    url: &str,
    fetched: &mut HashMap<String, PathBuf>,
    log: &mut dyn Write,
) -> Result<PathBuf, String> {
    if let Some(dir) = fetched.get(url) {
        return Ok(dir.clone());
    }
    let dir = fetch_repo(url, log)?;
    fetched.insert(url.to_string(), dir.clone());
    Ok(dir)
}

/// Whether a plugin has no copy matching the installed headers.
pub fn needs_build(def: &PluginDef, hdr: &HyprAbi, checkout: &str) -> (bool, String) {
    let copies = plugin_copies(&def.id);
    for copy in &copies {
        if copy.tier == "hyprpm" || !copy.abi.ok() || &copy.abi != hdr {
            continue;
        }
        if !foreign_hyprland(&copy.path, &hdr.commit).is_empty() {
            continue;
        }
        if !def.local.is_empty() && copy.tier == "built" {
            let (src, found) = local_source_dir(def, checkout);
            if found {
                if let Ok(metadata) = std::fs::metadata(&copy.path) {
                    if let Ok(modified) = metadata.modified() {
                        if newest_mtime(&src) > modified {
                            return (true, "source changed".to_string());
                        }
                    }
                }
            }
        }
        return (false, String::new());
    }
    if copies.is_empty() {
        return (true, "not installed".to_string());
    }
    (true, "built for another Hyprland".to_string())
}

pub fn run_plugin_rebuild(
    c: &dyn Compositor,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut ids: Vec<String> = Vec::new();
    let mut all = false;
    let mut stale = false;
    let mut checkout = String::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--all" => all = true,
            "--stale" => stale = true,
            "--checkout" => {
                index += 1;
                if index >= args.len() {
                    return Err("--checkout needs a directory".to_string());
                }
                checkout = args[index].clone();
            }
            other => ids.push(other.to_string()),
        }
        index += 1;
    }
    if !all && !stale && ids.is_empty() {
        return Err("plugins rebuild needs --all, --stale or plugin ids".to_string());
    }
    let tc = toolchain();
    if !tc.ok {
        return Err(format!(
            "cannot build plugins here: missing {}",
            tc.missing.join(", ")
        ));
    }
    let checkout = checkout_root(&checkout);
    let (hdr, _) = headers_abi();
    let mut defs: HashMap<String, PluginDef> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for def in crate::config_plugins_tier::bundled_plugins() {
        defs.insert(def.id.clone(), def.clone());
        order.push(def.id.clone());
    }
    for receipt in local_receipts() {
        if !defs.contains_key(&receipt.id) {
            defs.insert(receipt.id.clone(), receipt_def(&receipt));
            order.push(receipt.id.clone());
        }
    }
    if ids.is_empty() {
        ids = order.clone();
    }
    let mut jobs: Vec<BuildJob> = Vec::new();
    let mut result = BuildResult {
        built: Vec::new(),
        skipped: Vec::new(),
        failed: std::collections::BTreeMap::new(),
    };
    for id in &ids {
        let Some(def) = defs.get(id) else {
            result
                .failed
                .insert(id.clone(), "unknown plugin".to_string());
            continue;
        };
        if def.repo.is_empty() && def.local.is_empty() {
            result
                .failed
                .insert(id.clone(), "no source to build from".to_string());
            continue;
        }
        let mut reason = "requested".to_string();
        if stale && !all {
            let (need, why) = needs_build(def, &hdr, &checkout);
            if !need {
                result.skipped.push(id.clone());
                continue;
            }
            reason = why;
        }
        jobs.push(BuildJob {
            def: def.clone(),
            reason,
        });
    }
    let built = {
        let mut stderr = std::io::stderr();
        build_plugins(c, &jobs, &checkout, &mut stderr)
    };
    result.built.extend(built.built.iter().cloned());
    result.skipped.extend(built.skipped.iter().cloned());
    for (key, value) in built.failed {
        result.failed.insert(key, value);
    }
    if !result.built.is_empty() {
        let overrides = load_store(&desktop_store_path());
        let _ = write_overlay_lua(
            "settings.lua",
            crate::config_settings::gen_lua(c, &overrides, border_follows_palette(&overrides))
                .as_bytes(),
        );
        let loaded = crate::config_plugins_tier::loaded_plugins(c);
        let mut swapped = false;
        for id in &result.built {
            let Some(def) = defs.get(id) else { continue };
            if !loaded.contains_key(&def.loaded) {
                continue;
            }
            unload_plugin_copies(c, id);
            swapped = true;
        }
        if swapped && load_enabled_plugins(c, &overrides) {
            crate::config_plugins::push_eval(
                c,
                &crate::config_plugins::gen_plugin_config(c, &overrides),
            );
        }
    }
    crate::config_plugins::print_json(&result, out)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepoInspection {
    pub repo: String,
    pub name: String,
    pub plugins: Vec<InspectedManifest>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InspectedManifest {
    pub id: String,
    pub desc: String,
    pub bundled: bool,
    pub installed: bool,
}

/// `plugins add [--inspect] <git-url> [<plugin>...]`. Builds only; the
/// store entry is created when the user enables it through a normal save.
pub fn run_plugin_add(
    c: &dyn Compositor,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    let mut inspect = false;
    let mut rest: Vec<String> = Vec::new();
    for arg in args {
        if arg == "--inspect" {
            inspect = true;
        } else {
            rest.push(arg.clone());
        }
    }
    let Some(url) = rest.first().cloned() else {
        return Err("plugins add needs a git URL".to_string());
    };
    let tc = toolchain();
    if !tc.ok {
        return Err(format!(
            "cannot build plugins here: missing {}",
            tc.missing.join(", ")
        ));
    }
    let dir = {
        let mut stderr = std::io::stderr();
        fetch_repo(&url, &mut stderr)?
    };
    let manifest = tip_manifest(&dir)?;
    if inspect {
        let mut inspection = RepoInspection {
            repo: url.clone(),
            name: manifest.name.clone(),
            plugins: Vec::new(),
        };
        for id in &manifest.order {
            inspection.plugins.push(InspectedManifest {
                id: id.clone(),
                desc: manifest
                    .plugins
                    .get(id)
                    .map(|p| p.description.clone())
                    .unwrap_or_default(),
                bundled: bundled_by_id(id).is_some(),
                installed: read_receipt(id).is_some(),
            });
        }
        return crate::config_plugins::print_json(&inspection, out);
    }
    let mut want: Vec<String> = rest[1..].to_vec();
    if want.is_empty() {
        if manifest.order.len() != 1 {
            return Err(format!(
                "{} offers {} plugins ({}): name the ones to add",
                manifest.name,
                manifest.order.len(),
                manifest.order.join(", ")
            ));
        }
        want = manifest.order.clone();
    }
    let mut jobs: Vec<BuildJob> = Vec::new();
    let mut result = BuildResult {
        built: Vec::new(),
        skipped: Vec::new(),
        failed: std::collections::BTreeMap::new(),
    };
    for id in &want {
        let Some(plugin) = manifest.plugins.get(id) else {
            result.failed.insert(
                id.clone(),
                format!("{} has no plugin named {id}", manifest.name),
            );
            continue;
        };
        if bundled_by_id(id).is_some() {
            result.failed.insert(
                id.clone(),
                "already bundled with Redku; rebuild it from its own row instead".to_string(),
            );
            continue;
        }
        jobs.push(BuildJob {
            def: PluginDef {
                id: id.clone(),
                name: id.clone(),
                desc: plugin.description.clone(),
                repo: url.clone(),
                plugin: id.clone(),
                docs: url.clone(),
                loaded: id.clone(),
                ..PluginDef::default()
            },
            reason: "add".to_string(),
        });
    }
    let built = {
        let mut stderr = std::io::stderr();
        build_plugins(c, &jobs, "", &mut stderr)
    };
    result.built.extend(built.built.iter().cloned());
    for (key, value) in built.failed {
        result.failed.insert(key, value);
    }
    crate::config_plugins::print_json(&result, out)
}

/// `plugins remove <id>`: drops the local copy and files. The store entry
/// is the Hub's to drop, so this reports the key rather than writing it.
pub fn run_plugin_remove(
    c: &dyn Compositor,
    args: &[String],
    out: &mut dyn Write,
) -> Result<(), String> {
    if args.len() != 1 {
        return Err("plugins remove needs one plugin id".to_string());
    }
    let id = &args[0];
    if bundled_by_id(id).is_some() {
        return Err(format!(
            "{id} is bundled with Redku: turn it off instead of removing it"
        ));
    }
    unload_plugin_copies(c, id);
    let so = user_plugin_dir().join(format!("{id}.so"));
    for path in [
        so.clone(),
        abi_sidecar(&so),
        crate::config_plugins_tier::receipt_path(id),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.to_string()),
        }
    }
    crate::config_plugins::print_json(
        &serde_json::json!({
            "removed": id,
            "storeKey": format!("wm.hyprland.plugins.extra.{id}"),
        }),
        out,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{env_lock, FakeCompositor, TempDir};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn repo_slug_goldens() {
        assert_eq!(
            repo_slug("https://github.com/hyprwm/hyprland-plugins"),
            "github.com-hyprwm-hyprland-plugins"
        );
        assert_eq!(
            repo_slug("https://github.com/hyprwm/hyprland-plugins.git"),
            "github.com-hyprwm-hyprland-plugins"
        );
        assert_eq!(
            repo_slug("git@github.com:horriblename/hyprgrass.git"),
            "github.com-horriblename-hyprgrass"
        );
        assert_eq!(
            repo_slug("https://codeberg.org/zacoons/imgborders/"),
            "codeberg.org-zacoons-imgborders"
        );
        assert_eq!(repo_slug(""), "");
    }

    #[test]
    fn parse_manifest_order_pins_and_reject_empty() {
        let text = r##"
[repository]
name = "testrepo"
commit_pins = [ [ "aaa111", "bbb222" ], [ "ccc333", "ddd444" ] ]
[second]
output = "second.so"
build = [ "make" ]
[first]
description = "First plugin"
output = "first.so"
build = [ "make -j4" ]
[helper]
description = "no output here"
"##;
        let manifest = parse_hyprpm_manifest(text).unwrap();
        assert_eq!(manifest.name, "testrepo");
        assert_eq!(
            manifest.order,
            vec!["second".to_string(), "first".to_string()]
        );
        assert_eq!(manifest.pin_for("aaa111"), "bbb222");
        assert_eq!(manifest.pin_for("nope"), "");
        assert_eq!(manifest.plugins["first"].description, "First plugin");
        assert!(parse_hyprpm_manifest("[repository]\nname=\"x\"\n").is_err());
        assert!(parse_hyprpm_manifest("not toml = =").is_err());
    }

    #[test]
    fn rfc3339_format_matches_known_epochs() {
        assert_eq!(format_rfc3339_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339_utc(1700000000), "2023-11-14T22:13:20Z");
    }

    fn git_available() -> bool {
        std::process::Command::new("git")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
            && std::process::Command::new("make")
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
    }

    fn run_program(dir: &Path, program: &str, args: &[&str]) {
        let status = std::process::Command::new(program)
            .args(args)
            .current_dir(dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "{program} {args:?} failed in {}",
            dir.display()
        );
    }

    fn version_header(commit: &str, aquamarine: &str) -> String {
        format!(
            "#define GIT_COMMIT_HASH \"{commit}\"\n#define GIT_TAG \"v0.56.2\"\n#define AQUAMARINE_VERSION \"{aquamarine}\"\n#define HYPRUTILS_VERSION \"0.2.0\"\n#define HYPRGRAPHICS_VERSION \"0.1.0\"\n#define HYPRCURSOR_VERSION \"0.1.0\"\n#define HYPRLANG_VERSION \"0.13.0\"\n"
        )
    }

    #[test]
    fn rebuild_after_hyprland_bump_compiles_fresh() {
        let _guard = env_lock();
        if !git_available() {
            eprintln!("skipping: git/make unavailable");
            return;
        }
        let root = TempDir::new("plugin-rebuild");
        let home = root.path().join("home");
        let cache = root.path().join("cache");
        let headers = root.path().join("headers");
        std::fs::create_dir_all(home.join(".local")).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        let commit_a = "a".repeat(40);
        let commit_b = "b".repeat(40);
        let version_h = headers.join("hyprland/src/version.h");
        std::fs::create_dir_all(version_h.parent().unwrap()).unwrap();
        std::fs::write(&version_h, version_header(&commit_a, "0.15.0")).unwrap();
        // pkg-config stub pointing at the fake headers prefix.
        let bin_dir = root.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let stub = bin_dir.join("pkg-config");
        std::fs::write(
            &stub,
            format!("#!/bin/sh\nif [ \"$1\" = \"--variable=prefix\" ]; then echo {}; exit 0; fi\nif [ \"$1\" = \"--exists\" ]; then exit 0; fi\nexit 1\n", headers.display()),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("HOME", &home);
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::remove_var("XDG_DATA_HOME");
        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", bin_dir.display(), old_path));

        // Fake plugin repo: the build copies version.h into the .so, so
        // the baked commit is literally in the binary (as headers do).
        let repo = root.path().join("plugrepo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("hyprpm.toml"),
            "[repository]\nname = \"testplug\"\n\n[testplug]\ndescription = \"Test\"\noutput = \"testplug.so\"\nbuild = [ \"make\" ]\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("Makefile"),
            "testplug.so:\n\tcp `pkg-config --variable=prefix hyprland`/hyprland/src/version.h testplug.so\n",
        )
        .unwrap();
        std::fs::write(repo.join("main.cpp"), "// test plugin\n").unwrap();
        run_program(&repo, "git", &["init", "-q"]);
        run_program(&repo, "git", &["add", "-A"]);
        run_program(
            &repo,
            "git",
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "init",
            ],
        );

        let fake = FakeCompositor::new(false);
        let def = PluginDef {
            id: "testplug".into(),
            name: "testplug".into(),
            plugin: "testplug".into(),
            repo: repo.to_string_lossy().into_owned(),
            loaded: "testplug".into(),
            ..PluginDef::default()
        };
        let job = BuildJob {
            def: def.clone(),
            reason: "requested".into(),
        };
        let mut log: Vec<u8> = Vec::new();
        let result = build_plugins(&fake, &[job], "", &mut log);
        assert!(
            result.failed.is_empty(),
            "build failed: {:?} log={}",
            result.failed,
            String::from_utf8_lossy(&log)
        );
        assert_eq!(result.built, vec!["testplug".to_string()]);
        let so = user_plugin_dir().join("testplug.so");
        let body = std::fs::read(&so).unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains(&commit_a),
            "so must carry commit A"
        );
        let sidecar = std::fs::read_to_string(abi_sidecar(&so)).unwrap();
        assert!(sidecar.contains("aq_0.15"), "{sidecar}");

        // Bump headers: A stale, rebuild must produce commit B, not A.
        std::fs::write(&version_h, version_header(&commit_b, "0.16.0")).unwrap();
        let (hdr_b, _) = headers_abi();
        assert!(hdr_b.ok());
        let (need, _why) = needs_build(&def, &hdr_b, "");
        assert!(need, "bumped headers must need a rebuild");
        let job = BuildJob {
            def,
            reason: "requested".into(),
        };
        let mut log2: Vec<u8> = Vec::new();
        let result = build_plugins(&fake, &[job], "", &mut log2);
        assert!(result.failed.is_empty(), "{:?}", result.failed);
        let body = std::fs::read(&so).unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains(&commit_b), "so must carry commit B");
        assert!(
            !text.contains(&commit_a),
            "pristine rebuild must not relink stale objects"
        );
        let sidecar = std::fs::read_to_string(abi_sidecar(&so)).unwrap();
        assert!(sidecar.contains("aq_0.16"), "{sidecar}");

        std::env::set_var("PATH", &old_path);
        std::env::remove_var("HOME");
        std::env::remove_var("XDG_CACHE_HOME");
    }

    #[test]
    fn needs_build_distrusts_sidecar_over_binary() {
        let _guard = env_lock();
        let dir = TempDir::new("needs-build");
        let home = dir.path();
        std::env::set_var("HOME", home);
        let plugin_dir = home.join(".local/lib/hyprland/plugins");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        let so = plugin_dir.join("sidecarplug.so");
        let current = HyprAbi {
            commit: "c".repeat(40),
            aquamarine: "0.16".into(),
            hyprutils: "0.2".into(),
            hyprgraphics: "0.1".into(),
            hyprcursor: "0.1".into(),
            hyprlang: "0.13".into(),
        };
        let def = PluginDef {
            id: "sidecarplug".into(),
            ..PluginDef::default()
        };
        // Binary baked for the old commit, sidecar claims current ABI.
        std::fs::write(&so, format!("binary {}", "a".repeat(40))).unwrap();
        std::fs::write(
            plugin_dir.join("sidecarplug.abi"),
            format!("{}\n", current.string()),
        )
        .unwrap();
        assert!(
            needs_build(&def, &current, "").0,
            "binary wins over sidecar"
        );
        // Binary carries no commit at all: trusted.
        std::fs::write(&so, b"no commit here").unwrap();
        assert!(!needs_build(&def, &current, "").0);
        // Matching binary: no rebuild.
        std::fs::write(&so, format!("binary {}", "c".repeat(40))).unwrap();
        assert!(!needs_build(&def, &current, "").0);
        std::env::remove_var("HOME");
    }
}
