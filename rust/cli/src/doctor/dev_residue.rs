//! Stale dev/recovery residue, mirroring
//! `doctor/reconcile_dev_residue.go`: clear home-installed Redku
//! artifacts off a packaged box. deploy.sh (the dev loop, and
//! `redku recovery`) installs binaries into ~/.local/bin and QML
//! modules into ~/.local/lib/qt6/qml; both outrank the packaged
//! copies, so once the box is back on the pacman channel the
//! leftovers pin it to whatever vintage last deployed them. A
//! checkout box (git channel) IS the dev loop: left alone. The user
//! units pointing at ~/.local/bin go back to the packaged ones in
//! the same pass.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The drop-in deploy.sh writes to point a shipped unit's Exec lines
/// at ~/.local/bin.
const DEV_BIN_DROP_IN: &str = "ryoku-dev-bin.conf";

/// Where a box keeps what the dev deploy laid, lifted out so the
/// unit plan runs against a temp tree.
#[derive(Debug, Clone)]
pub(crate) struct ResidueLayout {
    pub local_bin: PathBuf,
    pub config_home: PathBuf,
    pub edits_dir: PathBuf,
    pub base_dir: PathBuf,
    pub usr_units: PathBuf,
}

impl ResidueLayout {
    fn user_units(&self) -> PathBuf {
        self.config_home.join("systemd/user")
    }
}

/// One file to put back: relay set lays the packaged base copy over
/// path; relay empty removes path. wants set repoints the .wants
/// links that named the removed home unit at the packaged one, so
/// the unit stays enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnitHeal {
    pub path: PathBuf,
    pub relay: PathBuf,
    pub wants: PathBuf,
    /// Full replacement body for an in-place Exec rewrite (a drop-in
    /// that is not deploy-generated): its home-exec paths become the
    /// packaged ones and every other setting survives.
    pub rewritten: Option<String>,
}

pub(crate) fn reconcile_dev_residue(check_only: bool, hooks: &super::Hooks) -> super::RecResult {
    if crate::sys::resolve_repo().is_some() {
        return super::ok_res(redku_i18n::t(
            "checkout box; home-deployed artifacts are the live desktop",
        ));
    }
    if !(hooks.package_installed)("redku-desktop") {
        return super::ok_res(redku_i18n::t("not a packaged install"));
    }
    let layout = ResidueLayout {
        local_bin: PathBuf::from(crate::sys::home()).join(".local/bin"),
        config_home: PathBuf::from(crate::sys::config_home()),
        edits_dir: PathBuf::from(crate::sys::user_edits_dir()),
        base_dir: PathBuf::from(crate::sys::base_config_dir()),
        usr_units: PathBuf::from("/usr/lib/systemd/user"),
    };
    let mut seen: HashMap<String, bool> = HashMap::new();
    let twin = |name: &str, seen: &mut HashMap<String, bool>| -> bool {
        if let Some(value) = seen.get(name) {
            return *value;
        }
        let value = packaged_twin(hooks, name);
        seen.insert(name.to_string(), value);
        value
    };

    let mut residue: Vec<PathBuf> = Vec::new();
    let qml = PathBuf::from(crate::sys::home()).join(".local/lib/qt6/qml/Redku");
    if crate::sys::exists(&qml.to_string_lossy()) {
        residue.push(qml);
    }
    // Every ~/.local/bin entry that shadows a Redku-packaged /usr/bin
    // binary. Pacman is the manifest: a home copy of anything a
    // redku package ships is residue. Anything the packages never
    // shipped (a user's own script) has no redku-owned /usr/bin twin
    // and is left alone.
    if let Ok(entries) = std::fs::read_dir(&layout.local_bin) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if twin(&name, &mut seen) {
                residue.push(layout.local_bin.join(&name));
            }
        }
    }
    if let Some(wrapper) = home_redku_wrapper(&layout.config_home) {
        residue.push(wrapper);
    }
    let heals = layout.plan_dev_units(&mut |name| twin(name, &mut seen));
    if residue.is_empty() && heals.is_empty() {
        return super::ok_res(redku_i18n::t(
            "no home-deployed artifacts shadowing the packages",
        ));
    }
    if check_only {
        let mut what: Vec<String> = residue.iter().map(|path| path_string(path)).collect();
        what.extend(heals.iter().map(|heal| path_string(&heal.path)));
        return super::would_res(redku_i18n::tf(
            "stale home-deployed artifacts shadow the packaged install: %s",
            &[&what.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "redku doctor removes them; the packaged copies take over on the next reload",
        ));
    }
    // Heal the units first, and only delete the home binaries once the
    // manager has reloaded past them: deleting first strands any unit
    // whose Exec lines still name a home build that this pass misses
    // (an override drop-in, say) on a binary that no longer exists.
    let (units, failed) = layout.apply_dev_units(&heals);
    let mut kept: Vec<String> = failed.iter().map(|path| path_string(path)).collect();
    let reload_failed = if !units.is_empty() {
        reload_dev_units(hooks, &units)
    } else {
        Vec::new()
    };
    if reload_failed.is_empty() {
        // Report what could not be removed: a survivor keeps shadowing
        // the packaged install, so claiming "removed" while it lives
        // would hide the very drift this heals.
        for path in &residue {
            if remove_all(path).is_err() {
                kept.push(path_string(path));
            }
        }
    } else {
        kept.extend(reload_failed.iter().map(ToString::to_string));
        kept.extend(residue.iter().map(|path| path_string(path)));
    }
    if !kept.is_empty() {
        return super::fail_res(redku_i18n::tf(
            "could not remove home-deployed artifact(s) or reload repaired user units: %s",
            &[&kept.join(", ")],
        ))
        .with_fix(redku_i18n::t(
            "remove them by hand (check ownership/permissions), then `redku reload`",
        ));
    }
    super::fixed_res(redku_i18n::tf(
        "removed %d home-deployed artifact(s) shadowing the packaged install and pointed %d user unit file(s) back at the packaged binaries; `redku reload` switches to the packaged shell",
        &[&residue.len(), &heals.len()],
    ))
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn remove_all(path: &Path) -> Result<(), String> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
    .map_err(|err| err.to_string())
}

/// The binary name a token execs from ~/.local/bin, in any spelling a
/// unit uses: the %h/ specifier, $HOME/, ${HOME}/, or the absolute
/// local bin path. None when the token names anything else.
fn dev_bin_name(token: &str, local_bin: &Path) -> Option<String> {
    let home = local_bin.parent()?.parent()?;
    let bin_owned: String;
    let bin = if let Some(rest) = token
        .strip_prefix("%h/")
        .or_else(|| token.strip_prefix("$HOME/"))
        .or_else(|| token.strip_prefix("${HOME}/"))
    {
        bin_owned = home.join(rest).to_string_lossy().into_owned();
        &bin_owned
    } else {
        token
    };
    let bin_path = Path::new(bin);
    if bin_path.parent() != Some(local_bin) {
        return None;
    }
    bin_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// Rewrites Exec lines naming a home build of a packaged binary to
/// the packaged path, in place. Returns the new body only when a line
/// changed; every other setting in the file survives untouched.
fn rewrite_dev_exec(
    body: &str,
    local_bin: &Path,
    twin: &mut dyn FnMut(&str) -> bool,
) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(body.len());
    for (index, line) in body.lines().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        let Some((key, val)) = trimmed.split_once('=') else {
            out.push_str(line);
            continue;
        };
        if !key.starts_with("Exec") {
            out.push_str(line);
            continue;
        }
        let prefix_len = val.len() - val.trim_start_matches(['-', '@', ':', '+', '!']).len();
        let rest = &val[prefix_len..];
        let Some(token) = rest.split_whitespace().next() else {
            out.push_str(line);
            continue;
        };
        let Some(name) = dev_bin_name(token, local_bin) else {
            out.push_str(line);
            continue;
        };
        if !twin(&name) {
            out.push_str(line);
            continue;
        }
        changed = true;
        out.push_str(indent);
        out.push_str(key);
        out.push('=');
        out.push_str(&val[..prefix_len]);
        out.push_str("/usr/bin/");
        out.push_str(&name);
        out.push_str(&rest[token.len()..]);
    }
    if body.ends_with('\n') {
        out.push('\n');
    }
    changed.then_some(out)
}

/// Whether a ~/.local/bin entry of this name shadows a /usr/bin
/// binary a Redku package ships.
pub(crate) fn packaged_twin(hooks: &super::Hooks, name: &str) -> bool {
    let usr = format!("/usr/bin/{name}");
    if !crate::sys::exists(&usr) {
        return false;
    }
    let owner = (hooks.package_owner)(&usr);
    owner.trim().starts_with("redku")
}

/// Whether a shell function file routes the CLI from ~/.local/bin,
/// not a redku-shell or redku-hub path that merely shares the prefix.
fn home_redku_call(content: &str) -> bool {
    content
        .split(".local/bin/redku")
        .skip(1)
        .any(|rest| rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace()))
}

/// The fish function the retired dev-switch installed to route
/// `redku` to the home build. Once that build is cleared it turns
/// every `redku` command into "Unknown command", update included,
/// so it goes with it.
fn home_redku_wrapper(config_home: &Path) -> Option<PathBuf> {
    let path = config_home.join("fish/functions/redku.fish");
    let body = std::fs::read_to_string(&path).ok()?;
    home_redku_call(&body).then_some(path)
}

impl ResidueLayout {
    /// Lists every user unit file that still runs a home build of a
    /// packaged binary: the deploy's drop-ins, user_edits forks of a
    /// deploy-rewritten unit with the live copy they keep re-laying,
    /// and live units the deploy rewrote or wrote whole. A live unit
    /// with neither a base copy nor a packaged twin is the user's
    /// own and is left alone.
    pub(crate) fn plan_dev_units(&self, twin: &mut dyn FnMut(&str) -> bool) -> Vec<UnitHeal> {
        let mut heals: Vec<UnitHeal> = Vec::new();
        let mut planned: HashSet<PathBuf> = HashSet::new();
        let add = |heal: UnitHeal, heals: &mut Vec<UnitHeal>, planned: &mut HashSet<PathBuf>| {
            if planned.insert(heal.path.clone()) {
                heals.push(heal);
            }
        };

        let drop_in_pattern = format!(
            "{}/{DEV_BIN_DROP_IN}",
            self.user_units().join("*.d").to_string_lossy()
        );
        for path in super::conflicting_files::glob_paths(&drop_in_pattern) {
            add(
                UnitHeal {
                    path: PathBuf::from(path),
                    relay: PathBuf::new(),
                    wants: PathBuf::new(),
                    rewritten: None,
                },
                &mut heals,
                &mut planned,
            );
        }
        // Any other drop-in that repoints an Exec line at a home build
        // (a hand-written override.conf is the standing example) is
        // rewritten to the packaged paths in place rather than
        // removed: its unrelated settings survive, and the unit stops
        // naming a binary this pass deletes.
        let any_drop_in_pattern =
            format!("{}/*.conf", self.user_units().join("*.d").to_string_lossy());
        for path in super::conflicting_files::glob_paths(&any_drop_in_pattern) {
            let path = PathBuf::from(path);
            if planned.contains(&path) {
                continue;
            }
            if let Ok(body) = std::fs::read_to_string(&path) {
                if let Some(rewritten) = rewrite_dev_exec(&body, &self.local_bin, twin) {
                    add(
                        UnitHeal {
                            path,
                            relay: PathBuf::new(),
                            wants: PathBuf::new(),
                            rewritten: Some(rewritten),
                        },
                        &mut heals,
                        &mut planned,
                    );
                }
            }
        }
        let fork_root = self.edits_dir.join("systemd/user");
        for path in walk_regular_files(&fork_root) {
            if !self.execs_dev_bin(&path, twin) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&fork_root) else {
                continue;
            };
            let is_drop_in = rel
                .parent()
                .and_then(|parent| parent.file_name())
                .map(|name| name.to_string_lossy().ends_with(".d"))
                .unwrap_or(false);
            if is_drop_in {
                // A forked drop-in keeps its unrelated settings: rewrite
                // its home Exec paths (and the live copy's) in place
                // instead of deleting the fork outright.
                if let Ok(body) = std::fs::read_to_string(&path) {
                    if let Some(rewritten) = rewrite_dev_exec(&body, &self.local_bin, twin) {
                        add(
                            UnitHeal {
                                path: path.clone(),
                                relay: PathBuf::new(),
                                wants: PathBuf::new(),
                                rewritten: Some(rewritten),
                            },
                            &mut heals,
                            &mut planned,
                        );
                    }
                }
                let live = self.user_units().join(rel);
                if !planned.contains(&live) {
                    if let Ok(body) = std::fs::read_to_string(&live) {
                        if let Some(rewritten) = rewrite_dev_exec(&body, &self.local_bin, twin) {
                            add(
                                UnitHeal {
                                    path: live,
                                    relay: PathBuf::new(),
                                    wants: PathBuf::new(),
                                    rewritten: Some(rewritten),
                                },
                                &mut heals,
                                &mut planned,
                            );
                        }
                    }
                }
                continue;
            }
            add(
                UnitHeal {
                    path: path.clone(),
                    relay: PathBuf::new(),
                    wants: PathBuf::new(),
                    rewritten: None,
                },
                &mut heals,
                &mut planned,
            );
            let base = self.base_dir.join("systemd/user").join(rel);
            if crate::sys::exists(&base.to_string_lossy()) {
                add(
                    UnitHeal {
                        path: self.user_units().join(rel),
                        relay: base,
                        wants: PathBuf::new(),
                        rewritten: None,
                    },
                    &mut heals,
                    &mut planned,
                );
            }
        }
        if let Ok(entries) = std::fs::read_dir(self.user_units()) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let path = self.user_units().join(&name);
                let is_regular = entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false);
                if planned.contains(&path) || !is_regular || !self.execs_dev_bin(&path, twin) {
                    continue;
                }
                let base = self.base_dir.join("systemd/user").join(&name);
                if crate::sys::exists(&base.to_string_lossy()) {
                    add(
                        UnitHeal {
                            path: path.clone(),
                            relay: base,
                            wants: PathBuf::new(),
                            rewritten: None,
                        },
                        &mut heals,
                        &mut planned,
                    );
                } else if crate::sys::exists(&self.usr_units.join(&name).to_string_lossy()) {
                    add(
                        UnitHeal {
                            path: path.clone(),
                            relay: PathBuf::new(),
                            wants: self.usr_units.join(&name),
                            rewritten: None,
                        },
                        &mut heals,
                        &mut planned,
                    );
                }
            }
        }
        heals
    }

    /// Whether a unit file's Exec lines run a ~/.local/bin build of a
    /// packaged binary, present or already cleared.
    fn execs_dev_bin(&self, path: &Path, twin: &mut dyn FnMut(&str) -> bool) -> bool {
        let Ok(body) = std::fs::read_to_string(path) else {
            return false;
        };
        for line in body.lines() {
            let trimmed = line.trim();
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            if !key.starts_with("Exec") {
                continue;
            }
            let value = val.trim_start_matches(['-', '@', ':', '+', '!']);
            let Some(bin) = value.split_whitespace().next() else {
                continue;
            };
            if let Some(base) = dev_bin_name(bin, &self.local_bin) {
                if twin(&base) {
                    return true;
                }
            }
        }
        false
    }

    /// Carries out the plan and returns the live unit names it touched
    /// (for the reload) and the paths it could not fix.
    pub(crate) fn apply_dev_units(&self, heals: &[UnitHeal]) -> (Vec<String>, Vec<PathBuf>) {
        let mut units: Vec<String> = Vec::new();
        let mut failed: Vec<PathBuf> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for heal in heals {
            let mut result: Result<(), String> = if let Some(rewritten) = &heal.rewritten {
                std::fs::write(&heal.path, rewritten).map_err(|err| err.to_string())
            } else if !heal.relay.as_os_str().is_empty() {
                crate::sys::copy_file(&heal.relay.to_string_lossy(), &heal.path.to_string_lossy())
            } else {
                std::fs::remove_file(&heal.path)
                    .map_err(|err| err.to_string())
                    .inspect(|()| {
                        if let Some(parent) = heal.path.parent() {
                            let _ = std::fs::remove_dir(parent);
                        }
                    })
            };
            if result.is_ok() && !heal.wants.as_os_str().is_empty() {
                result = self.repoint_wants(&heal.path, &heal.wants);
            }
            if result.is_err() {
                failed.push(heal.path.clone());
                continue;
            }
            let Ok(rel) = heal.path.strip_prefix(self.user_units()) else {
                continue; // a user_edits fork, not a live unit
            };
            let first = rel
                .components()
                .next()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .unwrap_or_default();
            let unit = first.strip_suffix(".d").unwrap_or(&first).to_string();
            if seen.insert(unit.clone()) {
                units.push(unit);
            }
        }
        (units, failed)
    }

    /// Moves every .wants link that named the removed home unit onto
    /// the packaged unit, keeping it enabled without asking systemctl
    /// to re-enable.
    fn repoint_wants(&self, removed: &Path, pkg: &Path) -> Result<(), String> {
        let base = removed
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for entry_root in [self.user_units()] {
            let Ok(entries) = std::fs::read_dir(&entry_root) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.ends_with(".wants") {
                    continue;
                }
                let link = entry.path().join(&base);
                let Ok(target) = std::fs::read_link(&link) else {
                    continue;
                };
                if target != removed {
                    continue;
                }
                std::fs::remove_file(&link).map_err(|err| err.to_string())?;
                std::os::unix::fs::symlink(pkg, &link).map_err(|err| err.to_string())?;
            }
        }
        Ok(())
    }
}

fn walk_regular_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// Reloads the repaired user units through the service seam; the
/// palette bridge is restarted when enabled or active (it is opt-in
/// and has no later doctor check to start it). Returns the units
/// that could not be reloaded.
pub(crate) fn reload_dev_units(hooks: &super::Hooks, units: &[String]) -> Vec<String> {
    let service = &hooks.service;
    let refs: Vec<&str> = units.iter().map(String::as_str).collect();
    if service(&["--user", "daemon-reload"]) != super::EXIT_OK {
        return units.to_vec();
    }
    let mut reset_argv: Vec<&str> = vec!["--user", "reset-failed"];
    reset_argv.extend(refs.iter().copied());
    if service(&reset_argv) != super::EXIT_OK {
        return units.to_vec();
    }
    for unit in units {
        if unit == "redku-palette-bridge.service"
            && (service(&["--user", "is-enabled", unit]) == super::EXIT_OK
                || service(&["--user", "is-active", unit]) == super::EXIT_OK)
            && service(&["--user", "restart", unit]) != super::EXIT_OK
        {
            return vec![unit.clone()];
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::testenv::temp_dir;
    use std::rc::Rc;

    fn write_file(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn residue_fixture() -> ResidueLayout {
        let root = temp_dir("dev-residue");
        let config_home = root.join("home/.config");
        ResidueLayout {
            local_bin: root.join("home/.local/bin"),
            edits_dir: config_home.join("redku/user_edits"),
            config_home,
            base_dir: root.join("base"),
            usr_units: root.join("usr-units"),
        }
    }

    fn packaged_names(name: &str) -> bool {
        matches!(
            name,
            "redku-shell" | "redku-qylock-activate" | "redku-palette-bridge"
        )
    }

    #[test]
    fn dev_units_fork_and_live_copy_return_to_shipped_unit() {
        let layout = residue_fixture();
        let shipped = "[Service]\nExecStartPre=/usr/bin/redku-qylock-activate\nExecStart=/usr/bin/redku-shell daemon\n";
        let dev = format!(
            "[Service]\nExecStartPre={}/redku-qylock-activate\nExecStart={}/redku-shell daemon\n",
            layout.local_bin.display(),
            layout.local_bin.display()
        );
        write_file(
            &layout.base_dir.join("systemd/user/redku-shell.service"),
            shipped,
        );
        let fork = layout.edits_dir.join("systemd/user/redku-shell.service");
        write_file(&fork, &dev);
        let live = layout.user_units().join("redku-shell.service");
        write_file(&live, &dev);

        let plan = layout.plan_dev_units(&mut packaged_names);
        let (units, failed) = layout.apply_dev_units(&plan);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert!(!fork.exists(), "the fork survived");
        assert_eq!(std::fs::read_to_string(&live).unwrap(), shipped);
        assert_eq!(units, ["redku-shell.service"]);
        assert!(
            layout.plan_dev_units(&mut packaged_names).is_empty(),
            "a healed box still plans"
        );
    }

    #[test]
    fn dev_units_drop_in_is_removed() {
        let layout = residue_fixture();
        let drop_in = layout
            .user_units()
            .join("redku-aux.service.d")
            .join(DEV_BIN_DROP_IN);
        write_file(
            &drop_in,
            &format!(
                "[Service]\nExecStart=\nExecStart={}/redku-aux\n",
                layout.local_bin.display()
            ),
        );
        let keep = layout.user_units().join("redku-shell.service.d/media.conf");
        write_file(&keep, "[Service]\nEnvironment=QT_MEDIA_BACKEND=ffmpeg\n");

        let plan = layout.plan_dev_units(&mut packaged_names);
        let (units, failed) = layout.apply_dev_units(&plan);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert!(!drop_in.exists(), "the dev drop-in survived");
        assert!(keep.exists(), "an unrelated drop-in went too");
        assert_eq!(units, ["redku-aux.service"]);
    }

    #[test]
    fn dev_units_override_drop_in_is_rewritten_in_place() {
        let layout = residue_fixture();
        let drop_in = layout
            .user_units()
            .join("redku-shell.service.d")
            .join("override.conf");
        write_file(
            &drop_in,
            "[Service]\nExecStart=\nExecStart=%h/.local/bin/redku-shell daemon\nKillMode=control-group\nTimeoutStopSec=10s\n",
        );

        let plan = layout.plan_dev_units(&mut packaged_names);
        let (units, failed) = layout.apply_dev_units(&plan);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert_eq!(
            std::fs::read_to_string(&drop_in).unwrap(),
            "[Service]\nExecStart=\nExecStart=/usr/bin/redku-shell daemon\nKillMode=control-group\nTimeoutStopSec=10s\n",
            "the drop-in must survive with packaged Exec paths and its own settings"
        );
        assert_eq!(units, ["redku-shell.service"]);
        assert!(
            layout.plan_dev_units(&mut packaged_names).is_empty(),
            "a rewritten box still plans"
        );
    }

    #[test]
    fn dev_units_fork_drop_in_rewritten_with_live_copy() {
        let layout = residue_fixture();
        let body =
            "[Service]\nExecStart=%h/.local/bin/redku-shell daemon\nKillMode=control-group\n";
        let healed = "[Service]\nExecStart=/usr/bin/redku-shell daemon\nKillMode=control-group\n";
        let fork = layout
            .edits_dir
            .join("systemd/user/redku-shell.service.d/override.conf");
        write_file(&fork, body);
        let live = layout
            .user_units()
            .join("redku-shell.service.d/override.conf");
        write_file(&live, body);

        let plan = layout.plan_dev_units(&mut packaged_names);
        let (units, failed) = layout.apply_dev_units(&plan);
        assert!(failed.is_empty(), "failed: {failed:?}");
        assert_eq!(std::fs::read_to_string(&fork).unwrap(), healed);
        assert_eq!(std::fs::read_to_string(&live).unwrap(), healed);
        assert_eq!(units, ["redku-shell.service"]);
        assert!(
            layout.plan_dev_units(&mut packaged_names).is_empty(),
            "a rewritten box still plans"
        );
    }

    #[test]
    fn dev_units_palette_bridge_home_specifier() {
        for enabled in [false, true] {
            let layout = residue_fixture();
            let unit = "redku-palette-bridge.service";
            let home = layout.user_units().join(unit);
            write_file(
                &home,
                "[Service]\nExecStart=%h/.local/bin/redku-palette-bridge\n",
            );
            let pkg = layout.usr_units.join(unit);
            write_file(&pkg, "[Service]\nExecStart=/usr/bin/redku-palette-bridge\n");
            let link = layout.user_units().join("default.target.wants").join(unit);
            if enabled {
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                std::os::unix::fs::symlink(&home, &link).unwrap();
            }
            let plan = layout.plan_dev_units(&mut packaged_names);
            assert_eq!(plan.len(), 1, "plan = {plan:?}, want the stale bridge unit");
            assert_eq!(
                std::fs::read_to_string(&home).unwrap(),
                "[Service]\nExecStart=%h/.local/bin/redku-palette-bridge\n"
            );
            let (units, failed) = layout.apply_dev_units(&plan);
            assert!(
                failed.is_empty() && units == [unit],
                "units={units:?} failed={failed:?}"
            );
            assert!(!home.exists(), "stale home unit survived");
            if enabled {
                assert_eq!(std::fs::read_link(&link).unwrap(), pkg);
            } else {
                assert!(!link.exists(), "disabled bridge was enabled");
            }
            assert!(
                layout.plan_dev_units(&mut packaged_names).is_empty(),
                "healed bridge still plans"
            );
        }
    }

    #[test]
    fn dev_units_home_specifier_preserves_unrelated_units() {
        let layout = residue_fixture();
        for unit in [
            "mika.service",
            "custom-shell.service",
            "redku-palette-bridge.service",
        ] {
            write_file(
                &layout.user_units().join(unit),
                "[Service]\nExecStart=%h/.local/bin/redku-palette-bridge\n",
            );
        }
        assert!(
            layout.plan_dev_units(&mut packaged_names).is_empty(),
            "planned without a packaged unit to return to"
        );
    }

    #[test]
    fn dev_units_home_specifier_preserves_custom_bridge() {
        let layout = residue_fixture();
        let unit = "redku-palette-bridge.service";
        write_file(
            &layout.user_units().join(unit),
            "[Service]\nExecStart=%h/custom/redku-palette-bridge\n",
        );
        write_file(
            &layout.usr_units.join(unit),
            "[Service]\nExecStart=/usr/bin/redku-palette-bridge\n",
        );
        assert!(layout.plan_dev_units(&mut packaged_names).is_empty());
    }

    #[test]
    fn dev_units_leaves_units_with_nothing_packaged() {
        let layout = residue_fixture();
        write_file(
            &layout.user_units().join("mika.service"),
            &format!("[Service]\nExecStart={}/mika\n", layout.local_bin.display()),
        );
        write_file(
            &layout.user_units().join("custom-shell.service"),
            &format!(
                "[Service]\nExecStart={}/redku-shell daemon\n",
                layout.local_bin.display()
            ),
        );
        assert!(layout.plan_dev_units(&mut packaged_names).is_empty());
    }

    #[test]
    fn reload_dev_units_restarts_only_opted_in_bridge() {
        for state in ["enabled", "active", "disabled"] {
            let restarted = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
            let recorded = restarted.clone();
            let hooks = super::super::Hooks {
                service: Rc::new(move |args: &[&str]| {
                    let mut code = 0;
                    if (args[1] == "is-enabled" && state != "enabled")
                        || (args[1] == "is-active" && state != "active")
                    {
                        code = 1;
                    } else if args[1] == "restart" {
                        recorded
                            .borrow_mut()
                            .extend(args[2..].iter().map(|s| s.to_string()));
                    }
                    code
                }),
                ..super::super::Hooks::default()
            };
            reload_dev_units(
                &hooks,
                &[
                    "redku-shell.service".to_string(),
                    "redku-palette-bridge.service".to_string(),
                ],
            );
            let want: Vec<String> = if state != "disabled" {
                vec!["redku-palette-bridge.service".to_string()]
            } else {
                Vec::new()
            };
            assert_eq!(restarted.borrow().clone(), want, "state {state}");
        }
    }

    #[test]
    fn reload_dev_units_reports_service_failures() {
        for fail_at in ["daemon-reload", "reset-failed", "restart"] {
            let hooks = super::super::Hooks {
                service: Rc::new(move |args: &[&str]| if args[1] == fail_at { 1 } else { 0 }),
                ..super::super::Hooks::default()
            };
            let units = vec!["redku-palette-bridge.service".to_string()];
            assert_eq!(reload_dev_units(&hooks, &units), units, "fail at {fail_at}");
        }
    }

    #[test]
    fn reload_dev_units_uses_user_service_seam() {
        let calls = Rc::new(std::cell::RefCell::new(Vec::<Vec<String>>::new()));
        let recorded = calls.clone();
        let hooks = super::super::Hooks {
            service: Rc::new(move |args: &[&str]| {
                recorded
                    .borrow_mut()
                    .push(args.iter().map(|s| s.to_string()).collect());
                0
            }),
            ..super::super::Hooks::default()
        };
        reload_dev_units(&hooks, &["redku-shell.service".to_string()]);
        let calls = calls.borrow().clone();
        assert_eq!(calls.len(), 2, "service calls = {calls:?}");
        assert_eq!(calls[0], ["--user", "daemon-reload"]);
        assert_eq!(calls[1], ["--user", "reset-failed", "redku-shell.service"]);
    }

    #[test]
    fn home_redku_wrapper_matches_only_home_cli() {
        let cfg = temp_dir("redku-wrapper");
        let path = cfg.join("fish/functions/redku.fish");
        write_file(
            &path,
            "function redku\n    command $HOME/.local/bin/redku-shell $argv\nend\n",
        );
        assert_eq!(home_redku_wrapper(&cfg), None);
        write_file(
            &path,
            "function redku\n    command $HOME/.local/bin/redku $argv\nend\n",
        );
        assert_eq!(home_redku_wrapper(&cfg), Some(path));
    }

    #[test]
    fn packaged_twin_uses_native_ownership() {
        let called = Rc::new(std::cell::RefCell::new(String::new()));
        let recorded = called.clone();
        let hooks = super::super::Hooks {
            package_owner: Rc::new(move |path: &str| {
                *recorded.borrow_mut() = path.to_string();
                "redku-shell".to_string()
            }),
            ..super::super::Hooks::default()
        };
        // /usr/bin/redku-shell exists on a packaged dev box only sometimes;
        // the probe path is what matters, so assert via a name that exists
        // here when present, else skip the twin-positive arm.
        if crate::sys::exists("/usr/bin/redku-shell") {
            assert!(packaged_twin(&hooks, "redku-shell"));
            assert_eq!(called.borrow().clone(), "/usr/bin/redku-shell");
        }
        assert!(!packaged_twin(&hooks, "definitely-not-shipped-binary-xyz"));
    }
}
