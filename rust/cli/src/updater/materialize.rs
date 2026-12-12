//! Laying the Redku-owned base configs into `~/.config`, mirroring
//! `ryoku/cli/internal/updater/materialize.go`: every shipped file is
//! copied over, files dropped from a release are pruned via the recorded
//! manifest, generated seeds land once and are never clobbered, hand
//! edits to shipped files become overlay forks, and the user_edits
//! overlay is laid last.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

use crate::sys;
use crate::updater::account_seed;
use crate::updater::{materialize_state_path, Hooks};

const WIREPLUMBER_POLICY_REL: &str = "wireplumber/wireplumber.conf.d/51-redku-bluetooth.conf";
const WP_DROP_IN_DIR: &str = "wireplumber/wireplumber.conf.d";

struct IniProjection {
    section: &'static str,
    key: &'static str,
}

fn icon_theme_projection(rel: &str) -> Option<IniProjection> {
    match rel {
        "gtk-3.0/settings.ini" | "gtk-4.0/settings.ini" => Some(IniProjection {
            section: "Settings",
            key: "gtk-icon-theme-name",
        }),
        "qt6ct/qt6ct.conf" => Some(IniProjection {
            section: "Appearance",
            key: "icon_theme",
        }),
        _ => None,
    }
}

// The icon-theme projection rels, for tests that iterate the set.
#[cfg(test)]
pub(crate) const ICON_THEME_PROJECTION_RELS: [&str; 3] = [
    "gtk-3.0/settings.ini",
    "gtk-4.0/settings.ini",
    "qt6ct/qt6ct.conf",
];

/// Removes the one line Redku derives from icon-theme state. Comparing the
/// remaining bytes keeps that projection from looking like a whole-file
/// user fork while preserving every unrelated edit. Mirrors Go's
/// `stripINIProjection`.
fn strip_ini_projection(body: &[u8], projection: &IniProjection) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut section = String::new();
    let mut removed = false;
    for line in split_after_newline(body) {
        let trimmed = String::from_utf8_lossy(line).trim().to_string();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
        }
        if !removed
            && section == projection.section
            && !trimmed.starts_with('#')
            && !trimmed.starts_with(';')
        {
            if let Some((key, _)) = trimmed.split_once('=') {
                if key.trim() == projection.key {
                    removed = true;
                    continue;
                }
            }
        }
        out.extend_from_slice(line);
    }
    out
}

fn split_after_newline(body: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, b) in body.iter().enumerate() {
        if *b == b'\n' {
            parts.push(&body[start..=i]);
            start = i + 1;
        }
    }
    if start < body.len() {
        parts.push(&body[start..]);
    }
    parts
}

// generatedSeed: base files seeded once on a fresh install, then never
// clobbered or pruned by an update. The machine owns them after first boot.
pub(crate) fn generated_seed_set() -> &'static HashSet<String> {
    static SEED: OnceLock<HashSet<String>> = OnceLock::new();
    SEED.get_or_init(|| {
        let mut seed: HashSet<String> = [
            "fastfetch/config.jsonc",
            "fastfetch/redku-colors.json",
            "starship.toml",
            "starship/redku-colors.toml",
            "kitty/current-theme.conf",
            "ghostty/config",
            "xfce4/helpers.rc",
            "ghostty/redku-colors",
            "vesktop/settings/settings.json",
            "equibop/settings/settings.json",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // Every provider's per-machine files are seeded and kept regardless
        // of which compositor is running, so an update under one never
        // prunes another's.
        for name in redku_wm::detect::providers() {
            seed.extend(redku_wm::detect::config_seeds(name));
        }
        seed
    })
}

// nvim is seeded like ghostty: Redku lays its LazyVim starting point once,
// then the config is the user's.
pub(crate) fn is_seed(rel: &str) -> bool {
    generated_seed_set().contains(rel) || rel.starts_with("nvim/")
}

// generatedRels are the config files a provider's apply authors, across
// every provider, so the lay never writes them.
fn generated_rel_set() -> &'static HashSet<String> {
    static GENERATED: OnceLock<HashSet<String>> = OnceLock::new();
    GENERATED.get_or_init(|| {
        let mut out = HashSet::new();
        for name in redku_wm::detect::providers() {
            let dir = redku_wm::detect::config_dir_of(name);
            for rel in redku_wm::detect::generated_config(name) {
                if first_segment(&rel).is_some_and(|d| d == dir) {
                    out.insert(rel);
                }
            }
        }
        out
    })
}

fn first_segment(rel: &str) -> Option<&str> {
    rel.split_once('/').map(|(first, _)| first)
}

// providerConfigDirs is the set of ~/.config subdirs the window-manager
// providers own.
fn provider_config_dirs() -> &'static HashSet<String> {
    static DIRS: OnceLock<HashSet<String>> = OnceLock::new();
    DIRS.get_or_init(|| {
        let mut out = HashSet::new();
        for name in redku_wm::detect::providers() {
            let dir = redku_wm::detect::config_dir_of(name);
            if !dir.is_empty() {
                out.insert(dir);
            }
        }
        out
    })
}

fn is_provider_config_dir(dir: &str) -> bool {
    provider_config_dirs().contains(dir)
}

// keepsSwitchedAwayTree reports whether rel belongs to a provider config
// dir this base ships nothing under: that compositor is switched away
// from, and its tree is kept whole.
fn keeps_switched_away_tree(rel: &str, shipped: &HashSet<String>) -> bool {
    let Some(dir) = first_segment(rel) else {
        return false;
    };
    if !is_provider_config_dir(dir) {
        return false;
    }
    !shipped.contains(dir)
}

/// Completes every laid-down provider tree. Provider failures remain best
/// effort, so an unavailable binary leaves its tree untouched. Mirrors
/// Go's `applyGenerated`.
pub fn apply_generated(config_home: &str, hooks: &Hooks) {
    let store = PathBuf::from(config_home)
        .join("redku")
        .join("desktop.json")
        .to_string_lossy()
        .into_owned();
    let has_store = sys::exists(&store);
    for name in redku_wm::detect::providers() {
        let dir = redku_wm::detect::config_dir_of(name);
        if dir.is_empty() || !sys::exists(&PathBuf::from(config_home).join(&dir).to_string_lossy())
        {
            continue; // tree not laid down: nothing to complete
        }
        if !(hooks.provider_installed)(name) {
            continue; // switched-away tree has no renderer
        }
        let mut missing = false;
        let mut authored = false;
        for rel in redku_wm::detect::generated_config(name) {
            let in_tree = first_segment(&rel).is_some_and(|d| d == dir);
            if !in_tree {
                // A provider render in user_edits is its managed mirror,
                // which materialize must not replace.
                if sys::exists(&PathBuf::from(config_home).join(&rel).to_string_lossy()) {
                    authored = true;
                }
                continue;
            }
            if !sys::exists(&PathBuf::from(config_home).join(&rel).to_string_lossy()) {
                missing = true;
            }
        }
        if !missing {
            continue;
        }
        if authored && !has_store {
            continue;
        }
        if let Err(err) = (hooks.apply_provider)(name, &store) {
            println!(
                "{}",
                redku_i18n::tf(
                    "note: could not render %s's generated config (%v); run `redku doctor` inside a %s session",
                    &[&name, &err, &name]
                )
            );
        }
    }
}

/// Lays the Redku-owned base configs into the user's `~/.config`
/// declaratively; see the module doc. Production entry point.
pub fn materialize() -> Result<(), String> {
    materialize_with(&Hooks::default())
}

/// `materialize` with injectable process seams (Go's package variables).
pub fn materialize_with(hooks: &Hooks) -> Result<(), String> {
    let base = sys::base_config_dir();
    let dest = sys::config_home();
    let state = materialize_state_path();
    let wireplumber_before = fs::read(PathBuf::from(&dest).join(WIREPLUMBER_POLICY_REL)).ok();

    let base_info = fs::metadata(&base);
    if base_info.is_err() || !base_info.is_ok_and(|m| m.is_dir()) {
        if std::env::var("REDKU_CONFIG_BASE").is_ok_and(|v| !v.is_empty()) {
            return Err(redku_i18n::tf(
                "base config dir not found: %s (REDKU_CONFIG_BASE points at a missing dir)",
                &[&base],
            ));
        }
        return Err(redku_i18n::tf(
            "base config dir not found: %s\n  `redku materialize` applies a packaged install's config; on a dev checkout run `redku deploy` instead",
            &[&base],
        ));
    }

    // ~/.config/redku is where the shell's JSON stores live; the package
    // ships no file under it, so guarantee it here.
    let _ = sys::make_dir_all_0755(&PathBuf::from(&dest).join("redku"));

    let current = walk_rel(&base).map_err(|err| redku_i18n::tf("scan %s: %v", &[&base, &err]))?;

    let laid_hashes = read_manifest_hashes(&state);
    let icon_theme_state = sys::exists(
        &PathBuf::from(&dest)
            .join("redku")
            .join("icon-theme")
            .to_string_lossy(),
    );
    let mut overlaid: HashSet<String> = HashSet::new();
    if let Ok(rels) = sys::user_edit_files() {
        overlaid.extend(rels);
    }
    let mut managed: Vec<String> = Vec::with_capacity(current.len());
    let mut hashes: HashMap<String, String> = HashMap::new();
    let mut kept: Vec<String> = Vec::new();
    for rel in &current {
        let dst = PathBuf::from(&dest).join(rel);
        let dst_str = dst.to_string_lossy().into_owned();
        if is_seed(rel) {
            // PathPresent, not Exists: a seed slot the user filled with a
            // symlink into their dotfiles is theirs, never to be laid over.
            if !sys::path_present(&dst_str) {
                sys::copy_file(&join_str(&base, rel), &dst_str)
                    .map_err(|err| redku_i18n::tf("seed %s: %v", &[rel, &err]))?;
            }
            continue;
        }
        if generated_rel_set().contains(rel) {
            // The provider's own output, not shipped content.
            continue;
        }
        let shipped = fs::read(PathBuf::from(&base).join(rel))
            .map_err(|err| redku_i18n::tf("read %s: %v", &[rel, &err.to_string()]))?;
        hashes.insert(rel.clone(), hash_bytes(&shipped));
        if forkable(rel) && !overlaid.contains(rel) {
            if let Some(laid) = laid_hashes.get(rel) {
                if let Ok(live) = fs::read(&dst) {
                    let h = hash_bytes(&live);
                    let mut untouched = h == *laid || h == hashes[rel];
                    if !untouched && icon_theme_state {
                        if let Some(projection) = icon_theme_projection(rel) {
                            let stripped_live =
                                hash_bytes(&strip_ini_projection(&live, &projection));
                            let stripped_shipped =
                                hash_bytes(&strip_ini_projection(&shipped, &projection));
                            untouched = stripped_live == *laid || stripped_live == stripped_shipped;
                        }
                    }
                    if !untouched {
                        let fork_dst = PathBuf::from(sys::user_edits_dir()).join(rel);
                        sys::copy_file(&dst_str, &fork_dst.to_string_lossy()).map_err(|err| {
                            redku_i18n::tf("keep your edit of %s: %v", &[rel, &err])
                        })?;
                        kept.push(rel.clone());
                    }
                }
            }
        }
        sys::copy_file(&join_str(&base, rel), &dst_str)
            .map_err(|err| redku_i18n::tf("copy %s: %v", &[rel, &err]))?;
        managed.push(rel.clone());
    }

    // The tree directory itself is part of the lay, so applyGenerated's
    // "needs its render" signal is not read as "no tree laid down".
    for name in redku_wm::detect::providers() {
        let dir = redku_wm::detect::config_dir_of(name);
        if !dir.is_empty() && sys::exists(&join_str(&base, &dir)) {
            sys::make_dir_all_0755(&PathBuf::from(&dest).join(&dir))
                .map_err(|err| redku_i18n::tf("lay the %s config dir: %v", &[&name, &err]))?;
        }
    }

    // Prune files this release no longer ships (in the previous manifest,
    // absent now).
    let previous = read_manifest(&state);
    let cur_set: HashSet<String> = current.iter().cloned().collect();

    // ~/.config/quickshell is wholly Redku-owned: converge it directly.
    if let Ok(local) = walk_rel(&join_str(&dest, "quickshell")) {
        for rel in local {
            let full = format!("quickshell/{rel}");
            if cur_set.contains(&full) || generated_seed_set().contains(&full) {
                continue;
            }
            let _ = fs::remove_file(PathBuf::from(&dest).join(&full));
            prune_empty_parents(&dest, &parent_rel(&full));
        }
    }
    let mut wp_config_pruned = false;

    // Withdrawn policy goes even without a manifest entry.
    if let Ok(local) = walk_rel(&join_str(&dest, WP_DROP_IN_DIR)) {
        for rel in local {
            let full = format!("{WP_DROP_IN_DIR}/{rel}");
            if cur_set.contains(&full) || !is_redku_drop_in(&rel) {
                continue;
            }
            let _ = fs::remove_file(PathBuf::from(&dest).join(&full));
            wp_config_pruned = true;
            prune_empty_parents(&dest, &parent_rel(&full));
        }
    }

    // retiredKeep: paths Redku deliberately stopped shipping whose live
    // copy belongs to the user (mimeapps.list picks).
    let retired_keep: HashSet<String> = ["mimeapps.list".to_string()].into_iter().collect();

    let mut shipped_provider: HashSet<String> = HashSet::new();
    for rel in &current {
        if let Some(dir) = first_segment(rel) {
            if is_provider_config_dir(dir) {
                shipped_provider.insert(dir.to_string());
            }
        }
    }
    for rel in &previous {
        if cur_set.contains(rel)
            || retired_keep.contains(rel)
            || keeps_switched_away_tree(rel, &shipped_provider)
        {
            continue;
        }
        if rel.starts_with("wireplumber/") {
            wp_config_pruned = true;
        }
        let _ = fs::remove_file(PathBuf::from(&dest).join(rel));
        prune_empty_parents(&dest, &parent_rel(rel));
    }

    overlay_user_edits(&dest)?;
    let _ = (hooks.reapply_icon_theme)(&dest);
    for rel in &managed {
        if let Ok(mut live) = fs::read(PathBuf::from(&dest).join(rel)) {
            if let Some(projection) = icon_theme_projection(rel) {
                if icon_theme_state {
                    live = strip_ini_projection(&live, &projection);
                }
            }
            hashes.insert(rel.clone(), hash_bytes(&live));
        }
    }
    write_manifest(&state, &managed, &hashes)
        .map_err(|err| redku_i18n::tf("record manifest: %v", &[&err]))?;
    let wireplumber_after = fs::read(PathBuf::from(&dest).join(WIREPLUMBER_POLICY_REL)).ok();
    if wp_config_pruned || wireplumber_before != wireplumber_after {
        let _ = (hooks.service)(&["--user", "try-restart", "wireplumber.service"]);
    }
    println!(
        "{}",
        redku_i18n::tf("materialized %d files -> %s", &[&managed.len(), &dest])
    );
    if !kept.is_empty() {
        println!(
            "{}",
            redku_i18n::tf(
                "kept your edits to %d shipped file(s) as forks under %s (a fork wins over updates; delete it to take Redku's version again):",
                &[&kept.len(), &sys::user_edits_dir()]
            )
        );
        for rel in &kept {
            println!("  {rel}");
        }
    }
    apply_generated(&dest, hooks);
    account_seed::seed_account(hooks);
    Ok(())
}

fn join_str(root: &str, rel: &str) -> String {
    PathBuf::from(root).join(rel).to_string_lossy().into_owned()
}

/// The quickshell tree is the shell itself; a stale fork there breaks it.
pub(crate) fn forkable(rel: &str) -> bool {
    !rel.starts_with("quickshell/") && !sys::is_live_owned_config(rel)
}

fn hash_bytes(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

/// Every regular file under `root`, slash-separated relative paths,
/// sorted. Mirrors Go's `walkRel`.
pub(crate) fn walk_rel(root: &str) -> Result<Vec<String>, String> {
    let root_path = Path::new(root);
    let mut rels = Vec::new();
    walk_rel_into(root_path, root_path, &mut rels)?;
    rels.sort();
    Ok(rels)
}

fn walk_rel_into(dir: &Path, root: &Path, rels: &mut Vec<String>) -> Result<(), String> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let file_type = entry.file_type().map_err(|e| e.to_string())?;
        if file_type.is_dir() {
            walk_rel_into(&entry.path(), root, rels)?;
        } else if file_type.is_file() {
            let rel = entry
                .path()
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
            rels.push(rel);
        }
    }
    Ok(())
}

pub(crate) fn prune_empty_parents(root: &str, rel: &str) {
    let mut rel = rel.to_string();
    while rel != "." && rel != "/" && !rel.is_empty() {
        let dir = PathBuf::from(root).join(&rel);
        match fs::read_dir(&dir) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return;
                }
            }
            Err(_) => return,
        }
        if fs::remove_dir(&dir).is_err() {
            return;
        }
        rel = parent_rel(&rel);
    }
}

/// `filepath.Dir` for slash-relative paths.
pub(crate) fn parent_rel(rel: &str) -> String {
    match rel.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => rel[..i].to_string(),
        None => ".".to_string(),
    }
}

/// Manifest lines are "path<TAB>sha256"; an older line without a hash
/// still prunes, it just cannot tell a hand edit apart.
pub(crate) fn read_manifest(path: &str) -> Vec<String> {
    let Ok(body) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in body.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out.push(line.split('\t').next().unwrap_or("").to_string());
    }
    out
}

fn read_manifest_hashes(path: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(body) = fs::read_to_string(path) else {
        return out;
    };
    for line in body.split('\n') {
        if let Some((rel, h)) = line.trim().split_once('\t') {
            if !rel.is_empty() && !h.is_empty() {
                out.insert(rel.to_string(), h.to_string());
            }
        }
    }
    out
}

fn write_manifest(
    path: &str,
    rels: &[String],
    hashes: &HashMap<String, String>,
) -> Result<(), String> {
    let path_obj = Path::new(path);
    if let Some(parent) = path_obj.parent() {
        sys::make_dir_all_0755(parent)?;
    }
    let lines: Vec<String> = rels
        .iter()
        .map(|rel| format!("{rel}\t{}", hashes.get(rel).cloned().unwrap_or_default()))
        .collect();
    let mut body = lines.join("\n");
    body.push('\n');
    sys::write_file(path, &body, 0o644)
}

/// Lays the user's override tree over the freshly materialized base. Runs
/// last, after the prune, so a fork is the final word. Mirrors Go's
/// `overlayUserEdits`.
fn overlay_user_edits(dest: &str) -> Result<(), String> {
    let rels = sys::user_edit_files().map_err(|err| redku_i18n::tf("scan overlay: %v", &[&err]))?;
    let root = sys::user_edits_dir();
    for rel in &rels {
        // Live-owned user files are edited in place, never overlaid.
        if sys::is_live_owned_config(rel) {
            continue;
        }
        sys::copy_file(&join_str(&root, rel), &join_str(dest, rel))
            .map_err(|err| redku_i18n::tf("overlay %s: %v", &[rel, &err]))?;
    }
    Ok(())
}

/// `^[0-9]+-redku-[^/]*\.conf$` as a hand check: Redku's wireplumber
/// drop-ins are the `NN-redku-*.conf` ones.
fn is_redku_drop_in(rel: &str) -> bool {
    let Some(rest) = rel.strip_suffix(".conf") else {
        return false;
    };
    match rest.split_once("-redku-") {
        Some((digits, tail)) => {
            !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && !tail.contains('/')
        }
        None => false,
    }
}
#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    use super::*;
    use crate::sys::testenv::{env_lock, temp_dir, EnvGuard};
    use crate::updater::materialize_state_path;

    fn write_file(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    fn want_file(path: &Path, want: &str) {
        let body = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        assert!(
            body.contains(want),
            "{} = {body:?}, want substring {want:?}",
            path.display()
        );
    }

    /// Hooks with no provider binary and a recording service, so tests are
    /// hermetic on any host (Go reaches the same state by stubbing vars).
    fn test_hooks() -> (Hooks, Rc<RefCell<Vec<Vec<String>>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let hooks = Hooks {
            service: Rc::new(move |args: &[&str]| {
                recorded
                    .borrow_mut()
                    .push(args.iter().map(|a| a.to_string()).collect());
                0
            }),
            provider_installed: Rc::new(|_| false),
            ..Hooks::default()
        };
        (hooks, calls)
    }

    #[allow(dead_code)]
    struct Fixture {
        base: PathBuf,
        dest: PathBuf,
        state: PathBuf,
        _guard: EnvGuard,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    fn fixture() -> Fixture {
        let lock = env_lock();
        let base = temp_dir("mat-base");
        let dest = temp_dir("mat-dest");
        let state = temp_dir("mat-state");
        let home = temp_dir("mat-home");
        let share = temp_dir("mat-share-empty");
        let guard = EnvGuard::set(&[
            ("REDKU_CONFIG_BASE", &base.to_string_lossy()),
            ("XDG_CONFIG_HOME", &dest.to_string_lossy()),
            ("XDG_STATE_HOME", &state.to_string_lossy()),
            ("HOME", &home.to_string_lossy()),
            ("REDKU_SHARE_ROOT", &share.to_string_lossy()),
            ("REDKU_REPO", ""),
        ]);
        Fixture {
            base,
            dest,
            state,
            _guard: guard,
            _lock: lock,
        }
    }

    fn run_materialize(fx: &Fixture) -> Result<(), String> {
        let (hooks, _) = test_hooks();
        let _ = fx;
        materialize_with(&hooks)
    }

    #[test]
    fn preserves_generated_and_user_files() {
        let fx = fixture();
        let (base, dest) = (fx.base.clone(), fx.dest.clone());
        write_file(&base.join("hypr/hyprland.lua"), "require(\"monitors\")\n");
        write_file(&base.join("hypr/monitors.lua"), "-- seed\n");
        write_file(&base.join("hypr/gpu.lua"), "-- seed\n");
        write_file(&base.join("hypr/keyboard.lua"), "kb_layout = \"us\"\n");
        write_file(&base.join("hypr/user.lua"), "-- seed header\n");
        write_file(
            &base.join("fastfetch/config.jsonc"),
            "\"source\": \"redku\"\n",
        );
        write_file(
            &base.join("fastfetch/redku-colors.json"),
            "\"keys\": \"1;2;3\"\n",
        );
        write_file(&base.join("starship.toml"), "palette = \"mythos\"\n");
        write_file(
            &base.join("starship/redku-colors.toml"),
            "[palettes.wallpaper]\ndir_fg = \"#111111\"\n",
        );
        write_file(
            &base.join("kitty/current-theme.conf"),
            "background #16110b\n",
        );

        run_materialize(&fx).unwrap();
        want_file(
            &base
                .join("hypr/monitors.lua")
                .with_file_name("monitors.lua"),
            "",
        ); // placeholder no-op guard
        want_file(&dest.join("hypr/monitors.lua"), "-- seed");
        want_file(&dest.join("hypr/gpu.lua"), "-- seed");
        want_file(&dest.join("hypr/keyboard.lua"), "kb_layout = \"us\"");
        want_file(&dest.join("hypr/user.lua"), "seed header");
        want_file(&dest.join("fastfetch/config.jsonc"), "redku");
        want_file(&dest.join("fastfetch/redku-colors.json"), "1;2;3");
        want_file(&dest.join("starship.toml"), "mythos");
        want_file(&dest.join("starship/redku-colors.toml"), "#111111");
        want_file(&dest.join("kitty/current-theme.conf"), "16110b");
        assert!(
            dest.join("redku").is_dir(),
            "materialize did not create the redku config dir"
        );

        write_file(&dest.join("hypr/monitors.lua"), "DISPLAY\n");
        write_file(&dest.join("hypr/gpu.lua"), "GPUPIN\n");
        write_file(
            &dest.join("hypr/keyboard.lua"),
            "kb_layout = \"us,ru,de,fr\"\n",
        );
        write_file(&dest.join("hypr/user.lua"), "USER\n");
        write_file(
            &dest.join("fastfetch/config.jsonc"),
            "\"source\": \"my-custom-logo\"\n",
        );
        write_file(
            &dest.join("fastfetch/redku-colors.json"),
            "\"keys\": \"4;5;6\"\n",
        );
        write_file(&dest.join("starship.toml"), "palette = \"wallpaper\"\n");
        write_file(
            &dest.join("starship/redku-colors.toml"),
            "[palettes.wallpaper]\ndir_fg = \"#abcdef\"\n",
        );
        write_file(
            &dest.join("kitty/current-theme.conf"),
            "background #3a5f8a\n",
        );
        write_file(
            &base.join("hypr/hyprland.lua"),
            "require(\"monitors_user\")\n",
        );
        write_file(
            &base.join("fastfetch/config.jsonc"),
            "\"source\": \"redku-redesigned\"\n",
        );
        write_file(
            &base.join("fastfetch/redku-colors.json"),
            "\"keys\": \"7;8;9\"\n",
        );
        write_file(&base.join("starship.toml"), "palette = \"new-default\"\n");
        write_file(
            &base.join("starship/redku-colors.toml"),
            "[palettes.wallpaper]\ndir_fg = \"#222222\"\n",
        );

        run_materialize(&fx).unwrap();
        want_file(&dest.join("hypr/hyprland.lua"), "monitors_user");
        want_file(&dest.join("hypr/monitors.lua"), "DISPLAY");
        want_file(&dest.join("hypr/gpu.lua"), "GPUPIN");
        want_file(&dest.join("hypr/user.lua"), "USER");
        want_file(&dest.join("hypr/keyboard.lua"), "us,ru,de,fr");
        want_file(&dest.join("fastfetch/config.jsonc"), "my-custom-logo");
        want_file(&dest.join("fastfetch/redku-colors.json"), "4;5;6");
        want_file(&dest.join("starship.toml"), "wallpaper");
        want_file(&dest.join("starship/redku-colors.toml"), "#abcdef");
        want_file(&dest.join("kitty/current-theme.conf"), "3a5f8a");
    }

    #[test]
    fn seeds_exo_preference_once() {
        let fx = fixture();
        let rel = "xfce4/helpers.rc";
        write_file(&fx.base.join(rel), "TerminalEmulator=redku-terminal\n");
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join(rel), "redku-terminal");
        write_file(&fx.dest.join(rel), "TerminalEmulator=custom-terminal\n");
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join(rel), "custom-terminal");
    }

    #[test]
    fn keeps_symlinked_seed() {
        let fx = fixture();
        write_file(
            &fx.base.join("hypr/hyprland.lua"),
            "pcall(require, \"user\")\n",
        );
        write_file(&fx.base.join("hypr/user.lua"), "-- shipped default\n");
        let target = temp_dir("mat-link-target").join("user.lua");
        let link = fx.dest.join("hypr/user.lua");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        run_materialize(&fx).unwrap();
        let metadata = std::fs::symlink_metadata(&link).unwrap();
        assert!(
            metadata.file_type().is_symlink(),
            "materialize clobbered the user's symlinked user.lua"
        );
        assert_eq!(std::fs::read_link(&link).unwrap(), target);

        write_file(&target, "-- my binds\n");
        want_file(&link, "my binds");
    }

    #[test]
    fn seeds_nvim_once() {
        let fx = fixture();
        write_file(&fx.base.join("nvim/init.lua"), "-- redku defaults\n");
        write_file(
            &fx.base.join("nvim/lua/config/options.lua"),
            "opt.wrap = false\n",
        );
        write_file(
            &fx.base.join("nvim/lua/plugins/99-redku-user.lua"),
            "return {}\n",
        );
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("nvim/init.lua"), "redku defaults");

        write_file(
            &fx.dest.join("nvim/lua/config/options.lua"),
            "opt.wrap = true\n",
        );
        write_file(
            &fx.dest.join("nvim/lua/plugins/99-redku-user.lua"),
            "return { \"mine\" }\n",
        );
        write_file(
            &fx.dest.join("nvim/lazyvim.json"),
            "{\"extras\":[\"lang.go\"]}\n",
        );
        write_file(&fx.base.join("nvim/init.lua"), "-- redku defaults v2\n");
        write_file(
            &fx.base.join("nvim/lua/config/options.lua"),
            "opt.wrap = false\nopt.number = true\n",
        );
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("nvim/init.lua"), "redku defaults\n");
        want_file(
            &fx.dest.join("nvim/lua/config/options.lua"),
            "opt.wrap = true",
        );
        want_file(&fx.dest.join("nvim/lua/plugins/99-redku-user.lua"), "mine");
        want_file(&fx.dest.join("nvim/lazyvim.json"), "lang.go");
    }

    #[test]
    fn prunes_managed_not_seeds() {
        let fx = fixture();
        write_file(
            &fx.base.join("hypr/hyprland.lua"),
            "require(\"monitors\")\n",
        );
        write_file(&fx.base.join("kitty/old.conf"), "x\n");
        write_file(&fx.base.join("hypr/monitors.lua"), "-- seed\n");
        run_materialize(&fx).unwrap();
        write_file(&fx.dest.join("hypr/monitors.lua"), "DISPLAY\n");

        std::fs::remove_file(fx.base.join("kitty/old.conf")).unwrap();
        std::fs::remove_file(fx.base.join("hypr/monitors.lua")).unwrap();
        run_materialize(&fx).unwrap();
        assert!(
            !sys::exists(&fx.dest.join("kitty/old.conf").to_string_lossy()),
            "a managed file dropped from the release should be pruned"
        );
        want_file(&fx.dest.join("hypr/monitors.lua"), "DISPLAY");
    }

    #[test]
    fn keeps_retired_mimeapps_list() {
        let fx = fixture();
        write_file(
            &fx.base.join("mimeapps.list"),
            "[Default Applications]\ntext/html=redku-nvim.desktop\n",
        );
        run_materialize(&fx).unwrap();
        write_file(
            &fx.dest.join("mimeapps.list"),
            "[Default Applications]\nx-scheme-handler/http=firefox.desktop\n",
        );
        std::fs::remove_file(fx.base.join("mimeapps.list")).unwrap();
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("mimeapps.list"), "firefox.desktop");
    }

    #[test]
    fn sweeps_stale_quickshell() {
        let fx = fixture();
        write_file(&fx.base.join("quickshell/shell/shell.qml"), "NEW\n");
        write_file(&fx.dest.join("quickshell/shell/Removed.qml"), "OLD\n");
        write_file(&fx.dest.join("quickshell/plugins/shell.qml"), "OLD\n");
        write_file(&fx.dest.join("hypr/user.lua"), "USER\n");
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("quickshell/shell/shell.qml"), "NEW");
        assert!(
            !sys::exists(
                &fx.dest
                    .join("quickshell/shell/Removed.qml")
                    .to_string_lossy()
            ),
            "stale quickshell file should be swept without a manifest entry"
        );
        assert!(
            !sys::exists(&fx.dest.join("quickshell/plugins").to_string_lossy()),
            "emptied stale quickshell dir should be pruned"
        );
        want_file(&fx.dest.join("hypr/user.lua"), "USER");
    }

    #[test]
    fn sweeps_withdrawn_redku_drop_in() {
        let fx = fixture();
        let dir = "wireplumber/wireplumber.conf.d";
        write_file(
            &fx.base.join(dir).join("51-redku-bluetooth.conf"),
            "SHIPPED\n",
        );
        write_file(
            &fx.dest.join(dir).join("50-redku-alsa-soft-mixer.conf"),
            "OLD\n",
        );
        write_file(&fx.dest.join(dir).join("99-my-own.conf"), "MINE\n");

        let (hooks, calls) = test_hooks();
        materialize_with(&hooks).unwrap();
        assert!(
            !sys::exists(
                &fx.dest
                    .join(dir)
                    .join("50-redku-alsa-soft-mixer.conf")
                    .to_string_lossy()
            ),
            "withdrawn Redku drop-in should be swept without a manifest entry"
        );
        want_file(&fx.dest.join(dir).join("99-my-own.conf"), "MINE");
        want_file(
            &fx.dest.join(dir).join("51-redku-bluetooth.conf"),
            "SHIPPED",
        );
        assert_eq!(
            calls.borrow().clone(),
            [vec![
                "--user".to_string(),
                "try-restart".to_string(),
                "wireplumber.service".to_string()
            ]]
        );
    }

    #[test]
    fn user_edits_overlay() {
        let fx = fixture();
        write_file(
            &fx.base.join("hypr/modules/binds.lua"),
            "-- base binds v1\n",
        );
        write_file(
            &fx.base.join("hypr/modules/window_rules.lua"),
            "-- base rules\n",
        );
        write_file(&fx.base.join("hypr/user.lua"), "-- seed header\n");
        write_file(
            &fx.base.join("fastfetch/config.jsonc"),
            "\"source\": \"redku\"\n",
        );
        write_file(
            &fx.dest.join("fastfetch/config.jsonc"),
            "\"source\": \"my-remix\"\n",
        );

        let edits = PathBuf::from(sys::user_edits_dir());
        write_file(&edits.join("hypr/modules/binds.lua"), "-- my binds\n");
        write_file(&edits.join("hypr/settings.lua"), "-- my settings\n");
        write_file(&edits.join("hypr/user.lua"), "-- overlay junk\n");
        write_file(
            &edits.join("fastfetch/config.jsonc"),
            "\"source\": \"frozen-2025\"\n",
        );
        for rel in [
            "fish/conf.d/redku-colors.fish",
            "bash/redku-colors.bash",
            "zsh/redku-colors.zsh",
        ] {
            write_file(&fx.dest.join(rel), "# live palette\n");
            write_file(&edits.join(rel), "# frozen palette\n");
        }

        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("hypr/modules/binds.lua"), "my binds");
        want_file(&fx.dest.join("hypr/settings.lua"), "my settings");
        want_file(&fx.dest.join("hypr/modules/window_rules.lua"), "base rules");
        want_file(&fx.dest.join("hypr/user.lua"), "seed header");
        want_file(&fx.dest.join("fastfetch/config.jsonc"), "my-remix");
        for rel in [
            "fish/conf.d/redku-colors.fish",
            "bash/redku-colors.bash",
            "zsh/redku-colors.zsh",
        ] {
            want_file(&fx.dest.join(rel), "live palette");
        }

        write_file(
            &fx.base.join("hypr/modules/binds.lua"),
            "-- base binds v2 (a fix)\n",
        );
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("hypr/modules/binds.lua"), "my binds");

        std::fs::remove_file(edits.join("hypr/modules/binds.lua")).unwrap();
        run_materialize(&fx).unwrap();
        want_file(&fx.dest.join("hypr/modules/binds.lua"), "base binds v2");
    }

    #[test]
    fn restarts_wireplumber_only_when_policy_changes() {
        let fx = fixture();
        let policy_rel = "wireplumber/wireplumber.conf.d/51-redku-bluetooth.conf";
        write_file(
            &fx.base.join(policy_rel),
            "wireplumber.settings = { bluetooth.autoswitch-to-headset-profile = false }\n",
        );
        let (hooks, calls) = test_hooks();

        materialize_with(&hooks).unwrap();
        assert_eq!(
            calls.borrow().len(),
            1,
            "fresh policy caused wrong restarts"
        );

        materialize_with(&hooks).unwrap();
        assert_eq!(calls.borrow().len(), 1, "unchanged policy restarted again");

        write_file(
            &fx.base.join(policy_rel),
            "# revised\nwireplumber.settings = { bluetooth.autoswitch-to-headset-profile = false }\n",
        );
        materialize_with(&hooks).unwrap();
        assert_eq!(calls.borrow().len(), 2, "policy revision should restart");
    }

    #[test]
    fn delivers_chromium_flags() {
        let fx = fixture();
        let shipped_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ryoku/apps/chromium-flags.conf");
        let shipped = std::fs::read_to_string(&shipped_path).unwrap();
        let active: Vec<&str> = shipped
            .lines()
            .map(str::trim)
            .filter(|ln| !ln.is_empty() && !ln.starts_with('#'))
            .collect();
        assert_eq!(
            active,
            [
                "--password-store=gnome-libsecret",
                "--ozone-platform=wayland"
            ]
        );

        write_file(&fx.base.join("chromium-flags.conf"), &shipped);
        run_materialize(&fx).unwrap();
        let routed = fx.dest.join("chromium-flags.conf");
        assert_eq!(std::fs::read_to_string(&routed).unwrap(), shipped);

        std::fs::remove_file(materialize_state_path()).unwrap();
        write_file(&routed, "--password-store=basic\n");
        run_materialize(&fx).unwrap();
        assert_eq!(std::fs::read_to_string(&routed).unwrap(), shipped);

        write_file(&routed, &format!("{shipped}--my-flag\n"));
        run_materialize(&fx).unwrap();
        want_file(&routed, "--my-flag");
        want_file(
            &PathBuf::from(sys::user_edits_dir()).join("chromium-flags.conf"),
            "--my-flag",
        );
    }

    #[test]
    fn skips_directory_symlinks() {
        let fx = fixture();
        write_file(
            &fx.base.join("quickshell/hub/SettingsSheet.qml"),
            "Item {}\n",
        );
        let target = fx
            .base
            .join("quickshell/lockscreen/imports/QtGraphicalEffects/private-target");
        std::fs::create_dir_all(&target).unwrap();
        let link = fx
            .base
            .join("quickshell/lockscreen/imports/QtGraphicalEffects/private");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        run_materialize(&fx).unwrap();
        assert!(
            std::fs::symlink_metadata(
                fx.dest
                    .join("quickshell/lockscreen/imports/QtGraphicalEffects/private")
            )
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "directory symlink was materialized"
        );
    }

    #[test]
    fn keeps_hand_edits_as_forks() {
        let fx = fixture();
        write_file(
            &fx.base.join("hypr/modules/window_rules.lua"),
            "-- base rules v1\n",
        );
        write_file(
            &fx.base.join("hypr/modules/binds.lua"),
            "-- base binds v1\n",
        );
        write_file(&fx.base.join("quickshell/shell/shell.qml"), "// shell v1\n");
        run_materialize(&fx).unwrap();

        write_file(
            &fx.dest.join("hypr/modules/window_rules.lua"),
            "-- base rules v1\n-- my rule\n",
        );
        write_file(&fx.dest.join("quickshell/shell/shell.qml"), "// hacked\n");
        write_file(
            &fx.base.join("hypr/modules/window_rules.lua"),
            "-- base rules v2\n",
        );
        write_file(
            &fx.base.join("hypr/modules/binds.lua"),
            "-- base binds v2\n",
        );
        run_materialize(&fx).unwrap();

        let edits = PathBuf::from(sys::user_edits_dir());
        want_file(&fx.dest.join("hypr/modules/window_rules.lua"), "my rule");
        want_file(&edits.join("hypr/modules/window_rules.lua"), "my rule");
        want_file(&fx.dest.join("hypr/modules/binds.lua"), "base binds v2");
        want_file(&fx.dest.join("quickshell/shell/shell.qml"), "shell v1");
        assert!(
            std::fs::metadata(edits.join("quickshell/shell/shell.qml")).is_err(),
            "the shell tree must never be forked"
        );

        std::fs::remove_file(edits.join("hypr/modules/window_rules.lua")).unwrap();
        run_materialize(&fx).unwrap();
        want_file(
            &fx.dest.join("hypr/modules/window_rules.lua"),
            "base rules v2",
        );
    }

    #[test]
    fn manifest_without_hashes_still_prunes() {
        let dir = temp_dir("manifest");
        let state = dir.join("manifest");
        std::fs::write(&state, "a/b.lua\nc.conf\n").unwrap();
        let state_str = state.to_string_lossy().into_owned();
        assert_eq!(read_manifest(&state_str), ["a/b.lua", "c.conf"]);
        assert!(read_manifest_hashes(&state_str).is_empty());

        let mut hashes = HashMap::new();
        hashes.insert("x".to_string(), "abc".to_string());
        write_manifest(&state_str, &["x".to_string()], &hashes).unwrap();
        assert_eq!(
            read_manifest_hashes(&state_str)
                .get("x")
                .map(|s| s.as_str()),
            Some("abc")
        );
    }

    #[test]
    fn keeps_the_tree_of_a_switched_away_compositor() {
        let fx = fixture();
        let providers = redku_wm::detect::providers();
        assert!(!providers.is_empty(), "no providers in the seam");
        let dir_name = redku_wm::detect::config_dir_of(providers[0]);
        assert!(!dir_name.is_empty());
        let dir = Path::new(&dir_name);

        write_file(
            &fx.base.join(dir).join("hyprland.lua"),
            "require(\"settings\")\n",
        );
        write_file(&fx.base.join(dir).join("theme.lua"), "-- theme\n");
        write_file(&fx.base.join(dir).join("stale.lua"), "-- dropped later\n");
        run_materialize(&fx).unwrap();
        want_file(
            &fx.dest.join(dir).join("hyprland.lua"),
            "require(\"settings\")",
        );

        for leaf in ["hyprland.lua", "theme.lua", "stale.lua"] {
            std::fs::remove_file(fx.base.join(dir).join(leaf)).unwrap();
        }
        run_materialize(&fx).unwrap();
        want_file(
            &fx.dest.join(dir).join("hyprland.lua"),
            "require(\"settings\")",
        );
        want_file(&fx.dest.join(dir).join("theme.lua"), "theme");

        write_file(
            &fx.base.join(dir).join("hyprland.lua"),
            "require(\"settings\")\n",
        );
        write_file(&fx.base.join(dir).join("other.lua"), "-- dropped later\n");
        run_materialize(&fx).unwrap();
        std::fs::remove_file(fx.base.join(dir).join("other.lua")).unwrap();
        run_materialize(&fx).unwrap();
        assert!(
            std::fs::metadata(fx.dest.join(dir).join("other.lua")).is_err(),
            "a dropped file inside a shipped tree must still prune"
        );
        want_file(
            &fx.dest.join(dir).join("hyprland.lua"),
            "require(\"settings\")",
        );
    }

    fn primary_generated(name: &str) -> Vec<String> {
        let dir = redku_wm::detect::config_dir_of(name);
        redku_wm::detect::generated_config(name)
            .into_iter()
            .filter(|rel| first_segment(rel).is_some_and(|d| d == dir))
            .collect()
    }

    fn lay_tree(with_store: bool, skip_generated: &str) -> PathBuf {
        let home = temp_dir("apply-generated");
        for name in redku_wm::detect::providers() {
            let dir = redku_wm::detect::config_dir_of(name);
            if dir.is_empty() {
                continue;
            }
            std::fs::create_dir_all(home.join(&dir)).unwrap();
            if name == skip_generated {
                continue;
            }
            for rel in primary_generated(name) {
                write_file(&home.join(&rel), "// generated\n");
            }
        }
        if with_store {
            write_file(&home.join("redku/desktop.json"), "{}\n");
        }
        home
    }

    fn run_apply_generated(home: &Path, uninstalled: &str) -> Vec<String> {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let recorded = calls.clone();
        let uninstalled = uninstalled.to_string();
        let hooks = Hooks {
            apply_provider: Rc::new(move |name: &str, _store: &str| {
                recorded.borrow_mut().push(name.to_string());
                Ok(())
            }),
            provider_installed: Rc::new(move |name: &str| name != uninstalled),
            ..Hooks::default()
        };
        apply_generated(&home.to_string_lossy(), &hooks);
        let recorded = calls.borrow().clone();
        recorded
    }

    #[test]
    fn apply_generated_completes_laid_trees() {
        let providers = redku_wm::detect::providers();
        if providers.is_empty() {
            return; // no providers in the seam (Go test skips)
        }
        let incomplete = providers[0];
        assert_eq!(
            run_apply_generated(&lay_tree(true, incomplete), ""),
            [incomplete.to_string()]
        );
        assert_eq!(
            run_apply_generated(&lay_tree(true, ""), ""),
            Vec::<String>::new()
        );
        let home = lay_tree(true, incomplete);
        for name in &providers {
            let dir = redku_wm::detect::config_dir_of(name);
            if !dir.is_empty() {
                std::fs::remove_dir_all(home.join(&dir)).unwrap();
            }
        }
        assert_eq!(run_apply_generated(&home, ""), Vec::<String>::new());
        assert_eq!(
            run_apply_generated(&lay_tree(false, incomplete), ""),
            [incomplete.to_string()]
        );
        assert_eq!(
            run_apply_generated(&lay_tree(true, incomplete), incomplete),
            Vec::<String>::new()
        );
    }

    fn write_icon_projection_base(base: &Path, gtk_theme: &str, qt_style: &str) {
        write_file(
            &base.join("gtk-3.0/settings.ini"),
            &format!("[Settings]\ngtk-theme-name={gtk_theme}\ngtk-icon-theme-name=Default\n"),
        );
        write_file(
            &base.join("gtk-4.0/settings.ini"),
            &format!("[Settings]\ngtk-theme-name={gtk_theme}\ngtk-icon-theme-name=Default\n"),
        );
        write_file(
            &base.join("qt6ct/qt6ct.conf"),
            &format!("[Appearance]\nstyle={qt_style}\nicon_theme=Default\n"),
        );
    }

    fn write_test_icon_projection(config_home: &Path, theme: &str) {
        for rel in ICON_THEME_PROJECTION_RELS {
            let projection = icon_theme_projection(rel).unwrap();
            let path = config_home.join(rel);
            let body = std::fs::read_to_string(&path).unwrap();
            let mut lines: Vec<String> = body.split('\n').map(str::to_string).collect();
            let mut section = String::new();
            let mut changed = false;
            for line in lines.iter_mut() {
                let trimmed = line.trim().to_string();
                if trimmed.starts_with('[') && trimmed.ends_with(']') {
                    section = trimmed[1..trimmed.len() - 1].trim().to_string();
                    continue;
                }
                if section != projection.section {
                    continue;
                }
                let Some((key, _)) = trimmed.split_once('=') else {
                    continue;
                };
                if key.trim() != projection.key {
                    continue;
                }
                let eq = line.find('=').unwrap();
                *line = format!("{}{theme}", &line[..=eq]);
                changed = true;
                break;
            }
            assert!(changed, "{rel} has no {} key", projection.key);
            std::fs::write(&path, lines.join("\n")).unwrap();
        }
    }

    fn icon_stub_hooks() -> Hooks {
        Hooks {
            reapply_icon_theme: Rc::new(|config_home: &str| {
                let state = PathBuf::from(config_home).join("redku").join("icon-theme");
                let Ok(body) = std::fs::read_to_string(&state) else {
                    return Ok(());
                };
                write_test_icon_projection(Path::new(config_home), body.trim());
                Ok(())
            }),
            provider_installed: Rc::new(|_| false),
            ..Hooks::default()
        }
    }

    #[test]
    fn ignores_hub_icon_projection_between_updates() {
        let fx = fixture();
        let hooks = icon_stub_hooks();
        write_icon_projection_base(&fx.base, "First", "Fusion");
        write_file(&fx.dest.join("redku/icon-theme"), "Papirus\n");
        materialize_with(&hooks).unwrap();

        write_file(&fx.dest.join("redku/icon-theme"), "Papirus-Dark\n");
        write_test_icon_projection(&fx.dest, "Papirus-Dark");
        write_icon_projection_base(&fx.base, "Second", "Breeze");
        materialize_with(&hooks).unwrap();

        let edits = PathBuf::from(sys::user_edits_dir());
        for rel in ICON_THEME_PROJECTION_RELS {
            assert!(
                !sys::exists(&edits.join(rel).to_string_lossy()),
                "{rel} icon projection became a user fork"
            );
            want_file(&fx.dest.join(rel), "Papirus-Dark");
        }
        want_file(
            &fx.dest.join("gtk-3.0/settings.ini"),
            "gtk-theme-name=Second",
        );
        want_file(
            &fx.dest.join("gtk-4.0/settings.ini"),
            "gtk-theme-name=Second",
        );
        want_file(&fx.dest.join("qt6ct/qt6ct.conf"), "style=Breeze");
    }

    #[test]
    fn still_forks_other_edits_with_icon_state() {
        let fx = fixture();
        let hooks = icon_stub_hooks();
        write_icon_projection_base(&fx.base, "First", "Fusion");
        write_file(&fx.dest.join("redku/icon-theme"), "Papirus-Dark\n");
        materialize_with(&hooks).unwrap();

        let gtk3 = fx.dest.join("gtk-3.0/settings.ini");
        let body = std::fs::read_to_string(&gtk3)
            .unwrap()
            .replace("gtk-theme-name=First", "gtk-theme-name=HandEdited");
        std::fs::write(&gtk3, body).unwrap();

        materialize_with(&hooks).unwrap();
        let edits = PathBuf::from(sys::user_edits_dir());
        want_file(
            &edits.join("gtk-3.0/settings.ini"),
            "gtk-theme-name=HandEdited",
        );
        want_file(&gtk3, "gtk-theme-name=HandEdited");
        want_file(&gtk3, "gtk-icon-theme-name=Papirus-Dark");
    }

    #[test]
    fn accepts_first_icon_pick_after_raw_manifest() {
        let fx = fixture();
        let hooks = icon_stub_hooks();
        write_icon_projection_base(&fx.base, "First", "Fusion");
        materialize_with(&hooks).unwrap();
        write_file(&fx.dest.join("redku/icon-theme"), "Papirus-Dark\n");
        write_test_icon_projection(&fx.dest, "Papirus-Dark");

        materialize_with(&hooks).unwrap();
        let edits = PathBuf::from(sys::user_edits_dir());
        for rel in ICON_THEME_PROJECTION_RELS {
            assert!(
                !sys::exists(&edits.join(rel).to_string_lossy()),
                "{rel} first icon pick became a user fork"
            );
            want_file(&fx.dest.join(rel), "Papirus-Dark");
        }
    }
}
