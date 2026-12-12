//! `redku owner`: classify config paths — who writes each one, and where
//! a change belongs so an update does not eat it — mirroring
//! `ryoku/cli/internal/updater/owner.go`. It reuses the materialize
//! contract (manifest, seeds, overlay, forkable, the wm seam) so its
//! verdict always matches what an update actually does.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::sys;
use crate::updater::materialize::{forkable, generated_seed_set, is_seed, read_manifest, walk_rel};
use crate::updater::materialize_state_path;

/// One path's verdict. `edit` is where a change belongs: the same path
/// for an in-place edit, an overlay fork or user-override file for a
/// shipped one, or "" when the change must go through a command or GUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ownership {
    pub path: String,
    pub class: String,
    pub writer: String,
    pub advice: String,
    pub edit: String,
}

// shellUserOverrides are the dedicated user files Redku reads but never
// ships, outside a provider's own tree.
const SHELL_USER_OVERRIDES: [&str; 4] = [
    "kitty/user.conf",
    "fish/user.fish",
    "bash/user.bash",
    "zsh/user.zsh",
];

fn shell_override_for_tree(tree: &str) -> Option<&'static str> {
    match tree {
        "kitty" => Some("kitty/user.conf"),
        "fish" => Some("fish/user.fish"),
        "bash" => Some("bash/user.bash"),
        "zsh" => Some("zsh/user.zsh"),
        _ => None,
    }
}

const SHELL_OVERRIDE_TREES: [&str; 4] = ["kitty", "fish", "bash", "zsh"];

/// The machine's ownership facts, gathered once so classifying many paths
/// does not re-read the manifest or re-ask the seam each time.
struct OwnerEnv {
    config_home: String,
    edits_dir: String,
    base: String,
    base_exists: bool,
    manifest: HashSet<String>,
    generated: HashSet<String>,
    user_override: HashSet<String>,
    override_for_tree: HashMap<String, String>,
}

fn new_owner_env() -> OwnerEnv {
    let mut env = OwnerEnv {
        config_home: sys::config_home(),
        edits_dir: sys::user_edits_dir(),
        base: sys::base_config_dir(),
        base_exists: false,
        manifest: HashSet::new(),
        generated: HashSet::new(),
        user_override: HashSet::new(),
        override_for_tree: HashMap::new(),
    };
    if let Ok(info) = fs::metadata(&env.base) {
        if info.is_dir() {
            env.base_exists = true;
        }
    }
    env.manifest = read_manifest(&materialize_state_path())
        .into_iter()
        .collect();
    for name in redku_wm::detect::providers() {
        for rel in redku_wm::detect::generated_config(name) {
            // The overlay copies the provider keeps are forks, not
            // generated state a user should edit through the Hub.
            if rel.starts_with("redku/user_edits/") {
                continue;
            }
            env.generated.insert(rel);
        }
        for rel in redku_wm::detect::config_user_owned(name) {
            env.user_override.insert(rel);
        }
        let dir = redku_wm::detect::config_dir_of(name);
        if !dir.is_empty() {
            let files = redku_wm::detect::config_files(name);
            if !files.is_empty() {
                let first = files[0].clone();
                env.override_for_tree.insert(dir, first);
            }
        }
    }
    for rel in SHELL_USER_OVERRIDES {
        env.user_override.insert(rel.to_string());
    }
    for tree in SHELL_OVERRIDE_TREES {
        if let Some(rel) = shell_override_for_tree(tree) {
            env.override_for_tree
                .insert(tree.to_string(), rel.to_string());
        }
    }
    env
}

impl OwnerEnv {
    // resolve turns a user argument into the absolute path it names.
    fn resolve(&self, arg: &str) -> String {
        if arg == "~" {
            sys::home()
        } else if let Some(rest) = arg.strip_prefix("~/") {
            sys::path_clean(&PathBuf::from(sys::home()).join(rest).to_string_lossy())
        } else if Path::new(arg).is_absolute() {
            sys::path_clean(arg)
        } else {
            sys::path_clean(&PathBuf::from(&self.config_home).join(arg).to_string_lossy())
        }
    }

    fn rel_under_config(&self, named: &str) -> Option<String> {
        lexical_rel(&self.config_home, named).filter(|rel| rel != ".." && !rel.starts_with("../"))
    }

    fn is_ryoku_owned(&self, rel: &str) -> bool {
        if rel == "quickshell" || rel.starts_with("quickshell/") {
            return true;
        }
        if self.manifest.contains(rel) {
            return true;
        }
        self.base_exists && sys::exists(&join_str(&self.base, rel))
    }

    fn classify(&self, arg: &str) -> Ownership {
        let named = self.resolve(arg);
        let mut verdict = Ownership {
            path: named.clone(),
            class: String::new(),
            writer: String::new(),
            advice: String::new(),
            edit: String::new(),
        };

        // overlay: the user's own fork tree.
        if named == self.edits_dir || named.starts_with(&format!("{}/", self.edits_dir)) {
            verdict.class = "overlay".to_string();
            verdict.writer = redku_i18n::t("you, through the user_edits overlay").to_string();
            verdict.advice = redku_i18n::t(
                "This is your overlay copy; it wins over Redku's file at the mirrored ~/.config path on every update. Edit it here.",
            )
            .to_string();
            verdict.edit = named.clone();
            return verdict;
        }

        let rel = self.rel_under_config(&named);

        // forked: a shipped file the user copied into the overlay.
        if let Some(rel) = &rel {
            if forkable(rel) && self.is_ryoku_owned(rel) {
                let fork = join_str(&self.edits_dir, rel);
                if sys::exists(&fork) {
                    verdict.class = "forked".to_string();
                    verdict.writer =
                        redku_i18n::t("you; your overlay fork wins over the shipped copy")
                            .to_string();
                    verdict.advice = redku_i18n::tf(
                        "You have forked this. Edit the overlay copy at %s; `redku reset %s` drops the fork and takes Redku's version again.",
                        &[&fork, &rel.as_str()],
                    );
                    verdict.edit = fork;
                    return verdict;
                }
            }
        }

        // generated: authored by a provider from the neutral store.
        if let Some(rel) = &rel {
            if self.generated.contains(rel) {
                verdict.class = "generated".to_string();
                verdict.writer =
                    redku_i18n::t("Redku Settings or the compositor provider").to_string();
                verdict.advice = redku_i18n::t(
                    "Change it in Redku Hub or the owning command, never by hand: the provider rewrites it from its store.",
                )
                .to_string();
                return verdict;
            }
        }

        // store: a Redku tool's JSON/TOML store under ~/.config/redku.
        if let Some(rel) = &rel {
            if is_store(rel) {
                verdict.class = "store".to_string();
                verdict.writer = store_writer(rel);
                verdict.advice = redku_i18n::t(
                    "A Redku tool's store. Change it through its Redku Hub page or the owning command, not by hand.",
                )
                .to_string();
                return verdict;
            }
        }

        // seed: shipped once on a fresh install, then the machine's own.
        if let Some(rel) = &rel {
            if is_seed(rel) {
                verdict.class = "seed".to_string();
                verdict.writer = redku_i18n::t("seeded once by Redku, then yours").to_string();
                verdict.advice = redku_i18n::t(
                    "Edit it in place. Redku seeds it once on a fresh install and never overwrites it again.",
                )
                .to_string();
                verdict.edit = named.clone();
                return verdict;
            }
        }

        // user-override: a dedicated user file Redku reads but never ships.
        if let Some(rel) = &rel {
            if self.user_override.contains(rel) {
                verdict.class = "user-override".to_string();
                verdict.writer = redku_i18n::t("you").to_string();
                verdict.advice = redku_i18n::t(
                    "Your own override file. Redku reads it but never ships or overwrites it, so this is where a tweak belongs.",
                )
                .to_string();
                verdict.edit = named.clone();
                return verdict;
            }
        }

        // redku: shipped by the package and overwritten on every update.
        if let Some(rel) = &rel {
            if self.is_ryoku_owned(rel) {
                verdict.class = "redku".to_string();
                verdict.writer =
                    redku_i18n::t("the redku-desktop package, through materialize").to_string();
                if rel == "quickshell" || rel.starts_with("quickshell/") {
                    verdict.advice = redku_i18n::t(
                        "Redku ships this and overwrites it on every update. The shell tree cannot be forked (a fork breaks the shell); change it through redku-shell, Redku Hub, or a plugin (`redku plugin`).",
                    )
                    .to_string();
                    return verdict;
                }
                let top = rel.split('/').next().unwrap_or(rel);
                if let Some(ov) = self.override_for_tree.get(top) {
                    verdict.edit = join_str(&self.config_home, ov);
                    verdict.advice = redku_i18n::tf(
                        "Redku ships this and overwrites it on every update. Put your change in %s instead; Redku reads it but never overwrites it.",
                        &[&verdict.edit],
                    );
                } else {
                    verdict.edit = join_str(&self.edits_dir, rel);
                    verdict.advice = redku_i18n::tf(
                        "Redku ships this and overwrites it on every update. Fork it into the overlay at %s to keep a change; `redku reset %s` undoes the fork.",
                        &[&verdict.edit, &rel.as_str()],
                    );
                }
                return verdict;
            }
        }

        // user: under ~/.config, never shipped.
        if rel.is_some() {
            verdict.class = "user".to_string();
            verdict.writer = redku_i18n::t("you, or another app").to_string();
            verdict.advice =
                redku_i18n::t("Your own file under ~/.config. Redku does not manage it.")
                    .to_string();
            verdict.edit = named.clone();
            return verdict;
        }

        // package: outside ~/.config, owned by a distribution package.
        let pkg = package_owner(&named);
        if !pkg.is_empty() {
            verdict.class = "package".to_string();
            verdict.writer = redku_i18n::tf("the %s package", &[&pkg]);
            verdict.advice = redku_i18n::t(
                "Package upgrades overwrite it. Use the program's documented override (for example an /etc drop-in) or ask before touching it.",
            )
            .to_string();
            return verdict;
        }

        // unmanaged: outside ~/.config and owned by nothing Redku knows.
        verdict.class = "unmanaged".to_string();
        verdict.writer = redku_i18n::t("unknown").to_string();
        verdict.advice = redku_i18n::t("Redku does not manage this path.").to_string();
        verdict.edit = named.clone();
        verdict
    }

    fn ownership_map(&self) -> String {
        let mut out = String::new();
        out.push_str(redku_i18n::t("## Where a config change belongs\n\n"));
        out.push_str(redku_i18n::t(
            "Redku ships your desktop as packages, and every `redku update` re-lays the\nshipped files, so a change written straight into one is overwritten. Ask\n`redku owner <path>` before editing anything under ~/.config. In short:\n\n",
        ));
        out.push_str(redku_i18n::t(
            "- Edit a shipped Redku file only through its overlay fork (`redku reset` undoes it).\n- Generated files belong to Redku Hub or a command, never a hand edit.\n- Seeds and your own override files are edited in place and survive updates.\n- The shell tree (quickshell) cannot be forked; change it through redku-shell, the Hub, or a plugin.\n\n",
        ));

        out.push_str(redku_i18n::t("## The overlay\n\n"));
        out.push_str(&redku_i18n::tf(
            "Your fork tree lives at `%s`. A regular file here wins over Redku's copy at\nthe mirrored ~/.config path on every update.\n\n",
            &[&self.edits_dir],
        ));
        let mut forks: Vec<String> = Vec::new();
        if let Ok(rels) = sys::user_edit_files() {
            for rel in rels {
                if !self.generated.contains(&rel) {
                    forks.push(rel);
                }
            }
        }
        if !forks.is_empty() {
            out.push_str(redku_i18n::t("Current forks on this machine:\n\n"));
            for rel in &forks {
                out.push_str(&format!("- `{rel}`\n"));
            }
            out.push('\n');
        } else {
            out.push_str(redku_i18n::t("No forks yet.\n\n"));
        }

        out.push_str(redku_i18n::t("## Your override files\n\n"));
        out.push_str(redku_i18n::t(
            "Dedicated files Redku reads but never ships, so a tweak here always survives:\n\n",
        ));
        for ov in self.override_file_list() {
            let state = if sys::path_present(&join_str(&self.config_home, &ov.rel)) {
                redku_i18n::t("present")
            } else {
                redku_i18n::t("absent")
            };
            out.push_str(&format!("- `{}` ({}) {}\n", ov.rel, state, ov.note));
        }
        out.push('\n');

        let generated = sorted_keys(&self.generated);
        if !generated.is_empty() {
            out.push_str(redku_i18n::t("## Generated files\n\n"));
            out.push_str(redku_i18n::t(
                "Written by Redku Hub or the compositor provider from a store. Change them in\nthe Hub, never by hand:\n\n",
            ));
            for rel in &generated {
                out.push_str(&format!("- `{rel}`\n"));
            }
            out.push('\n');
        }

        let stores = self.store_list();
        if !stores.is_empty() {
            out.push_str(redku_i18n::t("## Tool stores\n\n"));
            out.push_str(redku_i18n::t(
                "A Redku tool's own JSON/TOML state under ~/.config/redku, each with one\nwriter. Change them through their GUI or command, never by hand:\n\n",
            ));
            let mut others: Vec<String> = Vec::new();
            for store in &stores {
                if store.writer == store_writer("") {
                    others.push(format!("`{}`", store.rel));
                    continue;
                }
                out.push_str(&format!("- `{}` written by {}\n", store.rel, store.writer));
            }
            if !others.is_empty() {
                out.push_str(redku_i18n::t("- written by their own Redku tool: "));
                out.push_str(&others.join(", "));
                out.push('\n');
            }
            out.push('\n');
        }

        out.push_str(redku_i18n::t("## Seeds\n\n"));
        out.push_str(redku_i18n::t(
            "Shipped once on a fresh install, then yours. Edit in place; an update never\noverwrites them:\n\n",
        ));
        for rel in self.seed_list() {
            out.push_str(&format!("- `{rel}`\n"));
        }
        out.push_str(redku_i18n::t("- `nvim/` (the whole LazyVim tree)\n\n"));

        out.push_str(redku_i18n::t("## Redku-owned trees\n\n"));
        if !self.base_exists {
            out.push_str(&redku_i18n::tf(
                "The shipped baseline at `%s` was not found (a dev box), so this list is drawn\nfrom the update manifest and the shell tree only.\n\n",
                &[&self.base],
            ));
        }
        out.push_str(redku_i18n::t(
            "Shipped by the package and overwritten on every update. Never edit these; put\nthe change where the last column says.\n\n",
        ));
        out.push_str(redku_i18n::t(
            "| Tree | Files | Change goes to |\n|---|---|---|\n",
        ));
        for group in self.ryoku_tree_groups() {
            out.push_str(&format!(
                "| `{}` | {} | {} |\n",
                group.name,
                group.count,
                self.change_target(&group.name)
            ));
        }
        out.push('\n');
        out
    }

    fn override_file_list(&self) -> Vec<OverrideFile> {
        let mut out: Vec<OverrideFile> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for name in redku_wm::detect::providers() {
            for rel in redku_wm::detect::config_files(name) {
                if seen.contains(&rel) || !sys::path_base(&rel).contains('.') {
                    continue; // skip a directory escape hatch like <wm>/modules
                }
                seen.insert(rel.clone());
                out.push(OverrideFile {
                    rel,
                    note: redku_i18n::t("your own compositor config, read but never shipped")
                        .to_string(),
                });
            }
        }
        for rel in SHELL_USER_OVERRIDES {
            if seen.contains(rel) {
                continue;
            }
            seen.insert(rel.to_string());
            let note = match rel {
                "kitty/user.conf" => "kitty terminal tweaks, included last",
                "fish/user.fish" => "your fish additions",
                "bash/user.bash" => "your bash additions",
                "zsh/user.zsh" => "your zsh additions",
                _ => "",
            };
            out.push(OverrideFile {
                rel: rel.to_string(),
                note: redku_i18n::t(note).to_string(),
            });
        }
        out
    }

    fn store_list(&self) -> Vec<StoreEntry> {
        let Ok(entries) = fs::read_dir(PathBuf::from(&self.config_home).join("redku")) else {
            return Vec::new();
        };
        let mut out: Vec<StoreEntry> = Vec::new();
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let rel = format!("redku/{}", entry.file_name().to_string_lossy());
            if is_store(&rel) {
                let writer = store_writer(&rel);
                out.push(StoreEntry { rel, writer });
            }
        }
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out
    }

    fn seed_list(&self) -> Vec<String> {
        sorted_keys(generated_seed_set())
    }

    fn ryoku_tree_groups(&self) -> Vec<TreeGroup> {
        let mut set: HashSet<String> = self.manifest.clone();
        if self.base_exists {
            if let Ok(rels) = walk_rel(&self.base) {
                set.extend(rels);
            }
        }
        if let Ok(rels) = walk_rel(&join_str(&self.config_home, "quickshell")) {
            for rel in rels {
                set.insert(format!("quickshell/{rel}"));
            }
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for rel in &set {
            if is_seed(rel)
                || self.generated.contains(rel)
                || is_store(rel)
                || self.user_override.contains(rel)
            {
                continue;
            }
            let top = match rel.split_once('/') {
                Some((first, _)) => format!("{first}/"),
                None => rel.clone(),
            };
            *counts.entry(top).or_default() += 1;
        }
        let mut out: Vec<TreeGroup> = counts
            .into_iter()
            .map(|(name, count)| TreeGroup { name, count })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    fn change_target(&self, tree: &str) -> String {
        let top = tree.strip_suffix('/').unwrap_or(tree);
        if top == "quickshell" {
            return redku_i18n::t("redku-shell, Redku Hub, or `redku plugin`").to_string();
        }
        if let Some(ov) = self.override_for_tree.get(top) {
            return format!("`~/.config/{ov}`");
        }
        redku_i18n::t("a fork in the overlay").to_string()
    }
}

struct OverrideFile {
    rel: String,
    note: String,
}

struct StoreEntry {
    rel: String,
    writer: String,
}

struct TreeGroup {
    name: String,
    count: usize,
}

fn join_str(root: &str, rel: &str) -> String {
    PathBuf::from(root).join(rel).to_string_lossy().into_owned()
}

/// Lexical `filepath.Rel`: the slash path of `target` relative to `base`,
/// or None when one is absolute and the other is not.
fn lexical_rel(base: &str, target: &str) -> Option<String> {
    let base_abs = Path::new(base).is_absolute();
    let target_abs = Path::new(target).is_absolute();
    if base_abs != target_abs {
        return None;
    }
    fn parts(path: &str) -> Vec<String> {
        sys::path_clean(path)
            .split('/')
            .filter(|p| !p.is_empty() && *p != ".")
            .map(str::to_string)
            .collect()
    }
    let base_parts = parts(base);
    let target_parts = parts(target);
    let mut common = 0;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
        && base_parts[common] != ".."
    {
        common += 1;
    }
    let mut out: Vec<String> = vec!["..".to_string(); base_parts.len() - common];
    out.extend(target_parts[common..].iter().cloned());
    if out.is_empty() {
        Some(".".to_string())
    } else {
        Some(out.join("/"))
    }
}

fn is_store(rel: &str) -> bool {
    let Some(tail) = rel.strip_prefix("redku/") else {
        return false;
    };
    if tail.contains('/') {
        return false;
    }
    tail.ends_with(".json") || tail.ends_with(".toml")
}

fn store_writer(rel: &str) -> String {
    if rel == "redku/shell.json" {
        redku_i18n::t("redku-shell (its sole writer)").to_string()
    } else {
        redku_i18n::t("a Redku tool; change it through its GUI or command").to_string()
    }
}

/// The native package that owns an absolute path, or "" — asked of the
/// host binary, mirroring Go's `host.Default().PackageOwner`.
fn package_owner(path: &str) -> String {
    match sys::run_out("redku-host", &["pkg", "owner", path]) {
        Ok(out) => out.trim().to_string(),
        Err(_) => String::new(),
    }
}

fn sorted_keys(set: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = set.iter().cloned().collect();
    out.sort();
    out
}

/// `redku owner <path>... [--json] | --map`: classify config paths.
pub fn owner(args: &[String]) -> Result<(), String> {
    let mut json_out = false;
    let mut map_out = false;
    let mut paths: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            "--map" => map_out = true,
            "-h" | "--help" => {
                print_owner_usage();
                return Ok(());
            }
            _ => {
                if arg.starts_with('-') {
                    return Err(redku_i18n::tf(
                        "unknown argument: %s (try --help)",
                        &[&arg.as_str()],
                    ));
                }
                paths.push(arg.clone());
            }
        }
    }

    let env = new_owner_env();
    if map_out {
        print!("{}", env.ownership_map());
        return Ok(());
    }
    if paths.is_empty() {
        print_owner_usage();
        return Ok(());
    }

    let verdicts: Vec<Ownership> = paths.iter().map(|p| env.classify(p)).collect();
    if json_out {
        let body = serde_json::to_string_pretty(&verdicts).map_err(|err| err.to_string())?;
        println!("{body}");
        return Ok(());
    }
    for (i, verdict) in verdicts.iter().enumerate() {
        if i > 0 {
            println!();
        }
        print_ownership(verdict);
    }
    Ok(())
}

fn print_ownership(verdict: &Ownership) {
    println!("{}", sys::bold(&verdict.path));
    if let Ok(resolved) = fs::canonicalize(&verdict.path) {
        let resolved = resolved.to_string_lossy().into_owned();
        if resolved != verdict.path {
            println!("{}", redku_i18n::tf("  resolves to %s", &[&resolved]));
        }
    }
    println!("{}", redku_i18n::tf("  class:   %s", &[&verdict.class]));
    println!("{}", redku_i18n::tf("  writer:  %s", &[&verdict.writer]));
    println!("{}", redku_i18n::tf("  advice:  %s", &[&verdict.advice]));
    if !verdict.edit.is_empty() {
        println!("{}", redku_i18n::tf("  edit:    %s", &[&verdict.edit]));
    } else {
        println!(
            "{}",
            redku_i18n::t("  edit:    go through the command or GUI above, not a file")
        );
    }
}

fn print_owner_usage() {
    print!(
        "{}",
        redku_i18n::t(
            "Usage: redku owner <path>... [--json]\n       redku owner --map\n\n  Classify config paths: who writes each one, and where your change\n  belongs so an update does not overwrite it.\n\n  <path>   absolute, ~/..., or relative to ~/.config\n  --json   print the verdicts as a JSON array\n  --map    print a markdown ownership summary for this machine\n"
        )
    );
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};

    struct OwnerFixture {
        cfg: PathBuf,
        edits_dir: PathBuf,
        prov_shipped: String,
        prov_user_file: String,
        prov_seed: String,
        prov_generated: String,
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn setup_owner() -> OwnerFixture {
        let lock = env_lock();
        let home = temp_dir("owner-home");
        let cfg = home.join(".config");
        let base = temp_dir("owner-base");
        let state = temp_dir("owner-state");
        let guard = EnvGuard::set(&[
            ("HOME", &home.to_string_lossy()),
            ("XDG_CONFIG_HOME", &cfg.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
            ("REDKU_CONFIG_BASE", &base.to_string_lossy()),
        ]);

        let provider = redku_wm::detect::providers()[0];
        let dir = redku_wm::detect::config_dir_of(provider);
        let prov_generated = redku_wm::detect::generated_config(provider)
            .into_iter()
            .find(|rel| !rel.starts_with("redku/user_edits/"))
            .unwrap_or_default();
        let fixture = OwnerFixture {
            cfg: cfg.clone(),
            edits_dir: cfg.join("redku").join("user_edits"),
            prov_shipped: format!("{dir}/extra.conf"),
            prov_user_file: redku_wm::detect::config_files(provider)[0].clone(),
            prov_seed: redku_wm::detect::config_seeds(provider)[0].clone(),
            prov_generated,
            _guard: guard,
            _lock: lock,
        };

        write_file(&base.join(&fixture.prov_shipped), "shipped\n");
        write_file(&base.join(&fixture.prov_user_file), "seed\n");
        write_file(&base.join(&fixture.prov_seed), "seed\n");
        write_file(&base.join("kitty/kitty.conf"), "shipped\n");
        write_file(&base.join("kitty/theme.conf"), "shipped\n");
        write_file(&base.join("quickshell/shell/shell.qml"), "// shell\n");
        write_file(&base.join("foo/bar.conf"), "shipped\n");

        write_file(&cfg.join("redku/shell.json"), "{}\n");
        write_file(&fixture.edits_dir.join("kitty/kitty.conf"), "mine\n");
        write_file(&cfg.join("randomapp/conf.ini"), "mine\n");
        fixture
    }

    #[test]
    fn owner_classify() {
        let fixture = setup_owner();
        let env = new_owner_env();
        let abs = |rel: &str| fixture.cfg.join(rel).to_string_lossy().into_owned();
        let fork = |rel: &str| fixture.edits_dir.join(rel).to_string_lossy().into_owned();

        // (name, arg, want class, want edit); edit None = don't check.
        let cases: Vec<(&str, String, &str, Option<String>)> = vec![
            (
                "overlay",
                abs("redku/user_edits/kitty/kitty.conf"),
                "overlay",
                Some(abs("redku/user_edits/kitty/kitty.conf")),
            ),
            (
                "overlay dir itself",
                fixture.edits_dir.to_string_lossy().into_owned(),
                "overlay",
                Some(fixture.edits_dir.to_string_lossy().into_owned()),
            ),
            (
                "forked shipped file",
                abs("kitty/kitty.conf"),
                "forked",
                Some(fork("kitty/kitty.conf")),
            ),
            (
                "generated",
                abs(&fixture.prov_generated.clone()),
                "generated",
                Some(String::new()),
            ),
            (
                "store",
                abs("redku/shell.json"),
                "store",
                Some(String::new()),
            ),
            (
                "seed hand-edit include",
                abs(&fixture.prov_user_file.clone()),
                "seed",
                Some(abs(&fixture.prov_user_file.clone())),
            ),
            (
                "seed per-machine",
                abs(&fixture.prov_seed.clone()),
                "seed",
                Some(abs(&fixture.prov_seed.clone())),
            ),
            (
                "user-override",
                abs("kitty/user.conf"),
                "user-override",
                Some(abs("kitty/user.conf")),
            ),
            (
                "redku quickshell empty edit",
                abs("quickshell/shell/shell.qml"),
                "redku",
                Some(String::new()),
            ),
            (
                "redku kitty -> user.conf",
                abs("kitty/theme.conf"),
                "redku",
                Some(abs("kitty/user.conf")),
            ),
            (
                "redku provider -> user include",
                abs(&fixture.prov_shipped.clone()),
                "redku",
                Some(abs(&fixture.prov_user_file.clone())),
            ),
            (
                "redku plain tree -> overlay fork",
                abs("foo/bar.conf"),
                "redku",
                Some(fork("foo/bar.conf")),
            ),
            (
                "user",
                abs("randomapp/conf.ini"),
                "user",
                Some(abs("randomapp/conf.ini")),
            ),
            (
                "tilde path",
                "~/.config/kitty/user.conf".to_string(),
                "user-override",
                Some(abs("kitty/user.conf")),
            ),
            (
                "relative path",
                "kitty/user.conf".to_string(),
                "user-override",
                Some(abs("kitty/user.conf")),
            ),
            (
                "unmanaged outside",
                temp_dir("owner-outside")
                    .join("nope.conf")
                    .to_string_lossy()
                    .into_owned(),
                "unmanaged",
                None,
            ),
        ];

        for (name, arg, want_class, want_edit) in cases {
            let got = env.classify(&arg);
            assert_eq!(got.class, want_class, "{name}: class");
            if let Some(want_edit) = want_edit {
                assert_eq!(got.edit, want_edit, "{name}: edit");
            }
        }
    }

    // A plain shipped tree with no override file forks through the overlay,
    // while a shipped file that gains a fork flips from redku to forked.
    #[test]
    fn owner_fork_flips_class() {
        let fixture = setup_owner();
        let env = new_owner_env();
        let theme = fixture.cfg.join("kitty/theme.conf");
        assert_eq!(
            env.classify(theme.to_string_lossy().as_ref()).class,
            "redku"
        );

        write_file(&fixture.edits_dir.join("kitty/theme.conf"), "mine\n");
        let env = new_owner_env();
        let got = env.classify(theme.to_string_lossy().as_ref());
        assert_eq!(got.class, "forked");
        assert_eq!(
            got.edit,
            fixture.edits_dir.join("kitty/theme.conf").to_string_lossy()
        );
    }

    // With no shipped baseline on disk (a dev box) the quickshell tree is
    // still Redku-owned, while an ordinary unshipped path degrades to a
    // plain user file.
    #[test]
    fn owner_no_baseline() {
        let fixture = setup_owner();
        let absent_base = temp_dir("owner-absent-base").join("absent");
        std::env::set_var("REDKU_CONFIG_BASE", absent_base.to_string_lossy().as_ref());
        let env = new_owner_env();
        assert_eq!(
            env.classify(
                fixture
                    .cfg
                    .join("quickshell/shell/shell.qml")
                    .to_string_lossy()
                    .as_ref()
            )
            .class,
            "redku"
        );
        assert_eq!(
            env.classify(
                fixture
                    .cfg
                    .join("kitty/theme.conf")
                    .to_string_lossy()
                    .as_ref()
            )
            .class,
            "user"
        );
    }
}
