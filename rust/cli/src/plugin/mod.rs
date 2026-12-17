//! The `redku plugin` CLI, mirroring `cli/plugin.go` (+ audit,
//! new, share): install a shell plugin from a git repo or a
//! local folder, remove it, list what is installed, validate a
//! local plugin tree, or export an installed plugin. Install
//! stages a copy, validates the manifest against the shared
//! rules, audits it, then moves it into
//! ~/.local/share/redku/plugins/<id>. It never executes
//! anything from the plugin.

pub(crate) mod audit;
pub(crate) mod new;
pub(crate) mod share;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Hosts a manifest may declare. Any other host is rejected.
const KNOWN_HOSTS: &[&str] = &["framePopout", "topbarGlyph"];

/// Reserved built-in widget ids, the fallback when the widget
/// catalogue cannot be found.
const BUILTIN_WIDGET_IDS: &[&str] = &[
    "launcher",
    "workspaces",
    "status",
    "memory",
    "cpu",
    "volume",
    "ai",
    "clock",
    "media",
    "quick",
    "network",
    "battery",
    "brightness",
    "power",
    "bluetooth",
    "cputemp",
    "gpu",
    "storage",
    "layout",
];

/// The id grammar: lowercase alphanumerics and dashes, not
/// starting with a dash.
pub fn valid_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The validated subset of a plugin manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub hosts: Vec<String>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return plugin_usage();
    }
    match args[0].as_str() {
        "new" => new::cmd_plugin_new(&args[1..]),
        "add" => cmd_plugin_add(&args[1..]),
        "remove" => cmd_plugin_remove(&args[1..]),
        "list" => cmd_plugin_list(&args[1..]),
        "validate" => cmd_plugin_validate(&args[1..]),
        "export" => share::cmd_plugin_export(&args[1..]),
        "-h" | "--help" | "help" => plugin_usage(),
        other => Err(redku_i18n::tf(
            "unknown plugin command %q (use: new, add, remove, list, validate, export)",
            &[&other],
        )),
    }
}

fn plugin_usage() -> Result<(), String> {
    print!(
        "{}",
        redku_i18n::t(
            "Usage: redku plugin <command>\n\n  new <id> [--bar|--desktop|--popout|--sidebar] [--name N] [--author \"N <m>\"] [--to <dir>]\n                                     scaffold a new plugin folder and git-init it\n                                     (--bar is the default host; adds a panel)\n  add <git-url|dir> [--bar] [--yes] [--allow-findings]\n                                     fetch, validate, audit, and install a plugin;\n                                     --bar puts it on the QS Bar;\n                                     --allow-findings installs despite blocking audit findings\n  remove <id>                        uninstall a plugin and drop its placement\n  list [--json]                      installed plugins (--json adds capabilities)\n  validate <dir> [--allow <rule,..>] validate manifest and run the R1-R11 audit\n  export <id> [--to <path>]          copy an installed plugin to a shareable folder\n"
        )
    );
    Ok(())
}

/// Where `add` installs: ~/.local/share/redku/plugins.
pub fn plugins_install_root() -> PathBuf {
    PathBuf::from(crate::sys::xdg("XDG_DATA_HOME", ".local/share")).join("redku/plugins")
}

/// The widget catalogue: the packaged base first, then a dev
/// checkout via ResolveRepo.
fn catalog_path() -> PathBuf {
    let rel = "quickshell/shell/modules/bar/barstyles/qsbar/core/widgets.json";
    let packaged = PathBuf::from(crate::sys::base_config_dir()).join(rel);
    if crate::sys::exists(&packaged.to_string_lossy()) {
        return packaged;
    }
    if let Some(repo) = crate::sys::resolve_repo() {
        let candidate = PathBuf::from(repo).join("ryoku/shell").join(rel);
        if crate::sys::exists(&candidate.to_string_lossy()) {
            return candidate;
        }
    }
    packaged
}

/// Ids a plugin may not claim: the built-in widgets from the
/// catalogue, or the fixed built-in set when absent.
pub fn reserved_ids() -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    if let Ok(bytes) = std::fs::read(catalog_path()) {
        if let Ok(entries) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) {
            for entry in &entries {
                if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                    if !id.is_empty() {
                        out.insert(id.to_string());
                    }
                }
            }
        }
    }
    if out.is_empty() {
        out.extend(BUILTIN_WIDGET_IDS.iter().map(|s| s.to_string()));
    }
    out
}

/// redku-plugins-place: the checkout copy, else the packaged
/// name on PATH.
fn place_tool() -> String {
    if let Some(repo) = crate::sys::resolve_repo() {
        let candidate =
            PathBuf::from(repo).join("ryoku/shell/quickshell/plugins/redku-plugins-place");
        if crate::sys::exists(&candidate.to_string_lossy()) {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "redku-plugins-place".to_string()
}

/// Whether p is a relative path that stays inside its root.
fn safe_rel(p: &str) -> bool {
    if p.is_empty() || Path::new(p).is_absolute() {
        return false;
    }
    let clean = clean_posix_path(p);
    clean != ".." && !clean.starts_with("../")
}

fn clean_posix_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if matches!(out.last(), Some(&"..")) || out.is_empty() {
                    if !absolute {
                        out.push("..");
                    }
                } else {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    let joined = out.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".to_string()
    } else {
        joined
    }
}

/// The first symlink under dir (relative path), if any. Walked
/// in lexical order like Go's WalkDir.
pub fn first_symlink(dir: &Path) -> Option<String> {
    fn walk(dir: &Path, root: &Path) -> Option<String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let is_link = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
            if is_link {
                return Some(
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if let Some(found) = walk(&path, root) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(dir, dir)
}

/// Reads and checks <dir>/manifest.json against the install
/// rules. Never runs plugin code.
pub fn validate_manifest(dir: &Path, reserved: &HashSet<String>) -> Result<Manifest, String> {
    let bytes = std::fs::read(dir.join("manifest.json")).map_err(|_| {
        redku_i18n::tf(
            "no manifest.json in %s",
            &[&dir.to_string_lossy().into_owned()],
        )
    })?;
    let doc: serde_json::Value = serde_json::from_slice(&bytes).map_err(|err| {
        redku_i18n::tf("manifest.json is not valid JSON: %v", &[&err.to_string()])
    })?;
    let get_str = |key: &str| {
        doc.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let id = get_str("id");
    if !valid_plugin_id(&id) {
        return Err(redku_i18n::tf(
            "manifest id %q must be lowercase letters, digits and dashes",
            &[&id],
        ));
    }
    if reserved.contains(&id) {
        return Err(redku_i18n::tf(
            "%q is a reserved built-in widget id",
            &[&id],
        ));
    }
    let name = get_str("name");
    if name.trim().is_empty() {
        return Err(redku_i18n::t("manifest is missing a name").to_string());
    }
    let version = get_str("version");
    if version.trim().is_empty() {
        return Err(redku_i18n::t("manifest is missing a version").to_string());
    }
    let hosts: Vec<String> = doc
        .get("hosts")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if hosts.is_empty() {
        return Err(redku_i18n::t("manifest declares no hosts").to_string());
    }
    for host in &hosts {
        if !KNOWN_HOSTS.contains(&host.as_str()) {
            return Err(redku_i18n::tf(
                "unknown host %q (allowed: framePopout, topbarGlyph)",
                &[&host],
            ));
        }
    }
    let entry_main = doc
        .pointer("/entryPoints/main")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let entry_content = doc
        .pointer("/entryPoints/content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    for (label, entry) in [
        ("entryPoints.main", &entry_main),
        ("entryPoints.content", &entry_content),
    ] {
        if !safe_rel(entry) {
            return Err(redku_i18n::tf(
                "%s %q must be a relative path with no ..",
                &[&label, &entry],
            ));
        }
        if !crate::sys::exists(&dir.join(entry).to_string_lossy()) {
            return Err(redku_i18n::tf(
                "%s %q does not exist in the plugin",
                &[&label, &entry],
            ));
        }
    }
    if let Some(link) = first_symlink(dir) {
        return Err(redku_i18n::tf(
            "plugin contains a symlink (%s); symlinks are not allowed",
            &[&link],
        ));
    }
    Ok(Manifest {
        id,
        name,
        version,
        hosts,
    })
}

fn cmd_plugin_add(args: &[String]) -> Result<(), String> {
    let (mut url, mut bar, mut yes, mut allow_findings) = (String::new(), false, false, false);
    for arg in args {
        match arg.as_str() {
            "--bar" => bar = true,
            "--yes" | "-y" => yes = true,
            "--allow-findings" => allow_findings = true,
            _ if arg.starts_with('-') => return Err(redku_i18n::tf("unknown flag %q", &[&arg])),
            _ => {
                if !url.is_empty() {
                    return Err(redku_i18n::t("give one git url").to_string());
                }
                url = arg.clone();
            }
        }
    }
    if url.is_empty() {
        return Err(redku_i18n::t(
            "usage: redku plugin add <git-url|dir> [--bar] [--yes] [--allow-findings]",
        )
        .to_string());
    }
    // A local folder is copied; anything else is a git URL.
    let local = crate::sys::exists(&Path::new(&url).join("manifest.json").to_string_lossy());
    if !local && !crate::sys::has("git") {
        return Err(redku_i18n::t("git is required to add a plugin from a URL").to_string());
    }

    println!(
        "{}",
        crate::sys::amber(redku_i18n::t(
            "Warning: a plugin runs unsandboxed inside your shell, with your"
        ))
    );
    println!(
        "{}",
        crate::sys::amber(redku_i18n::t(
            "permissions. Only install plugins you trust."
        ))
    );
    let verb = if local {
        redku_i18n::t("Copy")
    } else {
        redku_i18n::t("Clone")
    };
    if !yes && !confirm(&redku_i18n::tf("%s and install %s?", &[&verb, &url])) {
        return Err(redku_i18n::t("aborted").to_string());
    }

    // Stage a copy in a temp dir and validate it there.
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let staging = std::env::temp_dir().join(format!(
        "redku-plugin-staging-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let src = staging.join("src");
    let result = (|| -> Result<Manifest, String> {
        if local {
            share::copy_plugin_tree(Path::new(&url), &src)
                .map_err(|err| redku_i18n::tf("copy failed: %v", &[&err]))?;
        } else {
            crate::sys::run(
                "git",
                &["clone", "--depth", "1", &url, &src.to_string_lossy()],
            )
            .map_err(|err| redku_i18n::tf("clone failed: %v", &[&err]))?;
            let _ = std::fs::remove_dir_all(src.join(".git"));
        }
        let manifest = validate_manifest(&src, &reserved_ids())?;
        let res = audit::audit_plugin(&src, &HashSet::new());
        if !res.blocking.is_empty() || !res.warnings.is_empty() {
            audit::print_audit(&res, false);
        }
        if !res.blocking.is_empty() && !allow_findings {
            return Err(redku_i18n::tf(
                "%d blocking audit finding(s); fix them or re-run with --allow-findings",
                &[&res.blocking.len()],
            ));
        }
        if crate::sys::exists(&plugins_install_root().join(&manifest.id).to_string_lossy()) {
            return Err(redku_i18n::tf(
                "plugin %q is already installed (remove it first)",
                &[&manifest.id],
            ));
        }
        install_plugin_tree(&src, &manifest.id)
            .map_err(|err| redku_i18n::tf("install %q: %v", &[&manifest.id, &err]))?;
        Ok(manifest)
    })();
    let manifest = match result {
        Ok(manifest) => manifest,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(err);
        }
    };
    // installPluginTree moved src out; remove the (empty) staging root.
    let _ = std::fs::remove_dir_all(&staging);
    println!(
        "{} {} ({})",
        crate::sys::green(redku_i18n::t("installed")),
        manifest.name,
        manifest.version
    );

    if bar {
        crate::sys::run(&place_tool(), &[&manifest.id, "enabled", "true"])
            .map_err(|err| redku_i18n::tf("enable on bar: %v", &[&err]))?;
        crate::sys::run(&place_tool(), &[&manifest.id, "host", "topbarGlyph"])
            .map_err(|err| redku_i18n::tf("place on bar: %v", &[&err]))?;
        println!(
            "{}{}",
            crate::sys::green(redku_i18n::t("enabled")),
            redku_i18n::t(" on the bar")
        );
    }
    Ok(())
}

fn cmd_plugin_remove(args: &[String]) -> Result<(), String> {
    if args.len() != 1 {
        return Err(redku_i18n::t("usage: redku plugin remove <id>").to_string());
    }
    let id = &args[0];
    let dir = plugins_install_root().join(id);
    if !crate::sys::exists(&dir.to_string_lossy()) {
        return Err(redku_i18n::tf("plugin %q is not installed", &[&id]));
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|err| redku_i18n::tf("remove %q: %v", &[&id, &err.to_string()]))?;
    let _ = crate::sys::run(&place_tool(), &[id, "forget"]);
    println!("{} {}", crate::sys::green(redku_i18n::t("removed")), id);
    Ok(())
}

fn cmd_plugin_validate(args: &[String]) -> Result<(), String> {
    let (mut dir, mut as_json) = (String::new(), false);
    let mut allow: HashSet<String> = HashSet::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--json" {
            as_json = true;
        } else if a == "--allow" {
            i += 1;
            if i >= args.len() {
                return Err(redku_i18n::t("--allow needs a rule list").to_string());
            }
            add_allowed(&mut allow, &args[i]);
        } else if let Some(list) = a.strip_prefix("--allow=") {
            add_allowed(&mut allow, list);
        } else if a.starts_with('-') {
            return Err(redku_i18n::tf("unknown flag %q", &[&a]));
        } else {
            if !dir.is_empty() {
                return Err(redku_i18n::t("give one directory").to_string());
            }
            dir = a.clone();
        }
        i += 1;
    }
    if dir.is_empty() {
        return Err(redku_i18n::t(
            "usage: redku plugin validate <dir> [--json] [--allow <rule>,...]",
        )
        .to_string());
    }
    let manifest_err = validate_manifest(Path::new(&dir), &reserved_ids()).err();
    let res = audit::audit_plugin(Path::new(&dir), &allow);
    audit::print_audit(&res, as_json);
    if let Some(err) = manifest_err {
        return Err(err);
    }
    if !res.blocking.is_empty() {
        return Err(redku_i18n::tf(
            "%d blocking finding(s); fix them or re-run with --allow",
            &[&res.blocking.len()],
        ));
    }
    Ok(())
}

fn add_allowed(allow: &mut HashSet<String>, list: &str) {
    for rule in list.split(',') {
        let rule = rule.trim();
        if !rule.is_empty() {
            allow.insert(rule.to_string());
        }
    }
}

/// One `plugin list` element.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PluginRow {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "version")]
    pub version: String,
    #[serde(rename = "hosts")]
    pub hosts: Vec<String>,
    #[serde(rename = "dir")]
    pub dir: String,
    #[serde(rename = "enabled")]
    pub enabled: bool,
    #[serde(rename = "host")]
    pub host: String,
    #[serde(rename = "source")]
    pub source: String,
    #[serde(rename = "capabilities", skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
}

fn cmd_plugin_list(args: &[String]) -> Result<(), String> {
    let as_json = args.iter().any(|a| a == "--json");
    let rows = plugin_list_rows();
    if as_json {
        let body = serde_json::to_string(&rows).map_err(|err| err.to_string())?;
        println!("{body}");
        return Ok(());
    }
    if rows.is_empty() {
        println!("{}", redku_i18n::t("no plugins installed"));
        return Ok(());
    }
    for row in &rows {
        let state = if row.enabled {
            format!("{}:{}", redku_i18n::t("on:"), row.host)
        } else {
            redku_i18n::t("off").to_string()
        };
        println!(
            "{}",
            redku_i18n::tf(
                "%-20s %-10s %-6s %-12s %s",
                &[
                    &row.id,
                    &row.version,
                    &row.source,
                    &state,
                    &row.hosts.join(",")
                ]
            )
        );
    }
    Ok(())
}

/// Merges the install root with dev override dirs and the
/// plugins.json placement. Dev overrides shadow the install root.
pub fn plugin_list_rows() -> Vec<PluginRow> {
    let state = read_plugins_state();
    let mut rows: Vec<PluginRow> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let add = |id: &str,
               dir: &Path,
               source: &str,
               rows: &mut Vec<PluginRow>,
               seen: &mut HashSet<String>| {
        if id.is_empty() || seen.contains(id) {
            return;
        }
        seen.insert(id.to_string());
        let manifest = read_manifest_map(&dir.join("manifest.json"));
        let st = state.get(id);
        let capabilities = manifest.get("capabilities").cloned();
        rows.push(PluginRow {
            id: id.to_string(),
            name: manifest_name(&manifest, id),
            version: manifest_string(&manifest, "version"),
            hosts: manifest_hosts(&manifest),
            dir: dir.to_string_lossy().into_owned(),
            enabled: st.map(|s| s.enabled).unwrap_or(false),
            host: st.map(|s| s.host.clone()).unwrap_or_default(),
            source: source.to_string(),
            capabilities,
        });
    };

    for dir in dev_plugin_dirs() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let pdir = entry.path();
                let id = manifest_string(&read_manifest_map(&pdir.join("manifest.json")), "id");
                add(&id, &pdir, "dev", &mut rows, &mut seen);
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(plugins_install_root()) {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let dir = entry.path();
            let id = manifest_string(&read_manifest_map(&dir.join("manifest.json")), "id");
            add(&id, &dir, "installed", &mut rows, &mut seen);
        }
    }
    rows
}

/// REDKU_PLUGINS_DIR override dirs, colon-separated.
fn dev_plugin_dirs() -> Vec<PathBuf> {
    match std::env::var("REDKU_PLUGINS_DIR") {
        Ok(value) if !value.is_empty() => value
            .split(':')
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .collect(),
        _ => Vec::new(),
    }
}

fn read_manifest_map(path: &Path) -> serde_json::Value {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
        Err(_) => serde_json::json!({}),
    }
}

#[derive(Debug, Default)]
struct PluginState {
    enabled: bool,
    host: String,
}

fn read_plugins_state() -> HashMap<String, PluginState> {
    let mut out: HashMap<String, PluginState> = HashMap::new();
    let path = PathBuf::from(crate::sys::config_home()).join("redku/plugins.json");
    let Ok(bytes) = std::fs::read(path) else {
        return out;
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return out;
    };
    let Some(obj) = doc.as_object() else {
        return out;
    };
    for (id, value) in obj {
        let Some(entry) = value.as_object() else {
            continue;
        };
        out.insert(
            id.clone(),
            PluginState {
                enabled: entry
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                host: entry
                    .get("host")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            },
        );
    }
    out
}

fn manifest_string(manifest: &serde_json::Value, key: &str) -> String {
    manifest
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn manifest_name(manifest: &serde_json::Value, id: &str) -> String {
    let name = manifest_string(manifest, "name");
    if name.is_empty() {
        id.to_string()
    } else {
        name
    }
}

fn manifest_hosts(manifest: &serde_json::Value) -> Vec<String> {
    manifest
        .get("hosts")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Moves the validated staging copy into the install root in one
/// rename.
pub fn install_plugin_tree(src: &Path, id: &str) -> Result<(), String> {
    let root = plugins_install_root();
    std::fs::create_dir_all(&root).map_err(|err| err.to_string())?;
    std::fs::rename(src, root.join(id)).map_err(|err| err.to_string())
}

/// Asks a y/N question, declining when stdin is not a terminal.
fn confirm(prompt: &str) -> bool {
    if !crate::sys::stdin_is_tty() {
        return false;
    }
    print!("{} [y/N] ", redku_i18n::t(prompt));
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let mut resp = String::new();
    let _ = std::io::stdin().read_line(&mut resp);
    let resp = resp.trim().to_lowercase();
    resp == "y" || resp == "yes"
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD_MANIFEST: &str = r#"{
  "id": "weathercard",
  "name": "Weather Card",
  "version": "1.2.0",
  "hosts": ["topbarGlyph", "framePopout"],
  "entryPoints": { "main": "service/Main.qml", "content": "content/Widget.qml" }
}"#;

    fn write_plugin(manifest: &str, files: &[&str]) -> PathBuf {
        let dir = crate::sys::testenv::temp_dir("plugin-fixture");
        std::fs::write(dir.join("manifest.json"), manifest).unwrap();
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "// placeholder\n").unwrap();
        }
        dir
    }

    fn reserved() -> HashSet<String> {
        ["clock".to_string(), "launcher".to_string()]
            .into_iter()
            .collect()
    }

    #[test]
    fn validate_good() {
        let dir = write_plugin(GOOD_MANIFEST, &["service/Main.qml", "content/Widget.qml"]);
        let m = validate_manifest(&dir, &reserved()).unwrap();
        assert_eq!(m.id, "weathercard");
        assert_eq!(m.version, "1.2.0");
    }

    #[test]
    fn validate_rejections() {
        let cases: Vec<(&str, &str, Vec<&str>, &str)> = vec![
            (
                "reserved id",
                r#"{"id":"clock","name":"Impostor","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "reserved",
            ),
            (
                "missing entry point file",
                r#"{"id":"noentry","name":"No Entry","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml"],
                "does not exist",
            ),
            (
                "escaping entry point",
                r#"{"id":"escape","name":"Escape","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"../outside.qml","content":"content/Widget.qml"}}"#,
                vec!["content/Widget.qml"],
                "relative path",
            ),
            (
                "bad host",
                r#"{"id":"badhost","name":"Bad Host","version":"1.0.0","hosts":["islandGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "unknown host",
            ),
            (
                "retired host",
                r#"{"id":"retiredhost","name":"Retired Host","version":"1.0.0","hosts":["desktopWidget"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "unknown host",
            ),
            (
                "no hosts",
                r#"{"id":"nohost","name":"No Host","version":"1.0.0","hosts":[],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "no hosts",
            ),
            (
                "bad id",
                r#"{"id":"Bad Id","name":"Bad","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "lowercase",
            ),
            (
                "missing version",
                r#"{"id":"nover","name":"No Ver","hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
                vec!["service/Main.qml", "content/Widget.qml"],
                "version",
            ),
        ];
        for (name, manifest, files, want) in cases {
            let dir = write_plugin(manifest, &files);
            let err = validate_manifest(&dir, &reserved()).unwrap_err();
            assert!(
                err.contains(want),
                "{name}: error {err:?} want substring {want:?}"
            );
        }
    }

    #[test]
    fn validate_symlink_rejected() {
        let dir = write_plugin(GOOD_MANIFEST, &["service/Main.qml", "content/Widget.qml"]);
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", dir.join("content/sneaky.qml")).unwrap();
        let err = validate_manifest(&dir, &HashSet::new()).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
    }

    #[test]
    fn safe_rel_cases() {
        for p in ["a.qml", "service/Main.qml", "./x/y.qml"] {
            assert!(safe_rel(p), "{p}");
        }
        for p in ["", "/abs/path.qml", "../escape.qml", "a/../../b.qml"] {
            assert!(!safe_rel(p), "{p}");
        }
    }

    #[test]
    fn reserved_ids_fallback() {
        let _lock = crate::sys::testenv::env_lock();
        let empty = crate::sys::testenv::temp_dir("plugin-catalog-empty");
        // Pin HOME/state too: on a dev box the recorded repo pointer
        // would find the real catalogue, and this must exercise the
        // fallback set instead.
        let home = empty.to_string_lossy().into_owned();
        let state = empty.join("state").to_string_lossy().into_owned();
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("REDKU_CONFIG_BASE", &empty.to_string_lossy()),
            ("HOME", &home),
            ("XDG_STATE_HOME", &state),
            ("REDKU_REPO", ""),
        ]);
        let r = reserved_ids();
        for id in ["clock", "launcher", "cputemp", "ai"] {
            assert!(r.contains(id), "{id} reserved");
        }
        assert!(!r.contains("totally-made-up"));
    }

    fn list_sandbox(with_dev: bool) -> (PathBuf, PathBuf, PathBuf) {
        let data = crate::sys::testenv::temp_dir("plugin-list-data");
        let cfg = crate::sys::testenv::temp_dir("plugin-list-cfg");
        let dev_root = crate::sys::testenv::temp_dir("plugin-list-dev");
        let _ = with_dev;
        (data, cfg, dev_root)
    }

    #[test]
    fn list_rows_merge_and_shadow() {
        let _lock = crate::sys::testenv::env_lock();
        let (data, cfg, dev_root) = list_sandbox(true);
        let guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_PLUGINS_DIR", &dev_root.to_string_lossy()),
        ]);
        let pdir = data.join("redku/plugins/weathercard");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("manifest.json"), GOOD_MANIFEST).unwrap();
        let ddir = dev_root.join("devcard");
        std::fs::create_dir_all(&ddir).unwrap();
        std::fs::write(
            ddir.join("manifest.json"),
            r#"{"id":"devcard","name":"Dev Card","version":"9.9.9","hosts":["topbarGlyph"],"entryPoints":{"main":"service/Main.qml","content":"content/Widget.qml"}}"#,
        )
        .unwrap();
        let redku_cfg = cfg.join("redku");
        std::fs::create_dir_all(&redku_cfg).unwrap();
        std::fs::write(
            redku_cfg.join("plugins.json"),
            r#"{"weathercard":{"enabled":true,"host":"topbarGlyph"}}"#,
        )
        .unwrap();

        let rows = plugin_list_rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        let installed = rows.iter().find(|r| r.id == "weathercard").unwrap();
        assert_eq!(installed.source, "installed");
        assert_eq!(installed.version, "1.2.0");
        assert!(installed.enabled && installed.host == "topbarGlyph");
        assert_eq!(installed.dir, pdir.to_string_lossy().into_owned());
        let dev = rows.iter().find(|r| r.id == "devcard").unwrap();
        assert_eq!(dev.source, "dev");
        assert_eq!(dev.version, "9.9.9");
        drop(guard);

        // Dev shadows installed for a duplicate id.
        let dup_installed = data.join("redku/plugins/dup");
        std::fs::create_dir_all(&dup_installed).unwrap();
        std::fs::write(
            dup_installed.join("manifest.json"),
            r#"{"id":"dup","name":"Dup","version":"1.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"a","content":"b"}}"#,
        )
        .unwrap();
        let dup_dev = dev_root.join("dup");
        std::fs::create_dir_all(&dup_dev).unwrap();
        std::fs::write(
            dup_dev.join("manifest.json"),
            r#"{"id":"dup","name":"Dup","version":"2.0.0","hosts":["topbarGlyph"],"entryPoints":{"main":"a","content":"b"}}"#,
        )
        .unwrap();
        let _guard2 = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_PLUGINS_DIR", &dev_root.to_string_lossy()),
        ]);
        let rows = plugin_list_rows();
        let dups: Vec<_> = rows.iter().filter(|r| r.id == "dup").collect();
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].source, "dev");
        assert_eq!(dups[0].version, "2.0.0");
    }

    #[test]
    fn install_and_remove_round_trip() {
        let _lock = crate::sys::testenv::env_lock();
        let data = crate::sys::testenv::temp_dir("plugin-install-data");
        let cfg = crate::sys::testenv::temp_dir("plugin-install-cfg");
        let _guard = crate::sys::testenv::EnvGuard::set(&[
            ("XDG_DATA_HOME", &data.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("REDKU_PLUGINS_DIR", ""),
        ]);
        let src = write_plugin(GOOD_MANIFEST, &["service/Main.qml", "content/Widget.qml"]);
        install_plugin_tree(&src, "weathercard").unwrap();
        let dir = data.join("redku/plugins/weathercard");
        assert!(dir.join("manifest.json").exists());
        let rows = plugin_list_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source, "installed");
        cmd_plugin_remove(&["weathercard".to_string()]).unwrap();
        assert!(!dir.exists());
    }
}
